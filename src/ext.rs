//! Virtual predicates: lazy pull from files or commands, frozen per query for replay.

use crate::engine::{Syms, V};
use crate::ir::{ExternalDecl, TypeKind, Value};
use crate::kb::Kb;
use crate::util::{now_rfc3339, run_limited};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use schemars::JsonSchema;
use crate::contract::Code;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct FetchRecord {
    pub predicate: String,
    /// bound arguments of the lookup; null = unbound
    pub args: Vec<Option<Value>>,
    pub rows: Vec<Vec<Value>>,
    pub via: String,
    pub at: String,
}

/// `exec:` runs a shell command, so it is off unless the caller opts in.
#[derive(Clone, Debug)]
pub struct ExecPolicy {
    pub allow: bool,
    pub timeout_ms: u64,
    pub max_output: usize,
}

impl Default for ExecPolicy {
    fn default() -> Self {
        ExecPolicy { allow: false, timeout_ms: 10_000, max_output: 16 << 20 }
    }
}

impl ExecPolicy {
    /// Runs `sh -c cmd` with JSON on stdin; returns stdout.
    pub fn run(&self, what: &str, cmd: &str, input: &[u8], env: &[(&str, &str)]) -> Result<Vec<u8>> {
        if !self.allow {
            bail_code!(Code::ExecDenied, "{what}: exec: commands are disabled (pass --allow-exec if this knowledge base may run commands)" / "{what}: exec: のコマンド実行は無効です（実行してよい知識ベースなら --allow-exec を付けてください）");
        }
        #[cfg(windows)]
        let mut c = {
            let mut c = std::process::Command::new("cmd");
            c.args(["/C", cmd]);
            c
        };
        #[cfg(not(windows))]
        let mut c = {
            let mut c = std::process::Command::new("sh");
            c.arg("-c").arg(cmd);
            c
        };
        for (k, v) in env {
            c.env(k, v);
        }
        let out = run_limited(c, input, Some(std::time::Duration::from_millis(self.timeout_ms)), self.max_output)
            .map_err(|e| err_code!(Code::ExternalError, "{what}: cannot run the command: {e}" / "{what}: コマンドを実行できません: {e}"))?
            .ok_or_else(|| err_code!(Code::ExternalError, "{what}: the command did not finish within {} ms" / "{what}: コマンドが {} ms で終わりませんでした", self.timeout_ms))?;
        if !out.status.success() {
            bail_code!(Code::ExternalError, "{what}: the command failed ({}): {}" / "{what}: コマンドが失敗しました（{}）: {}", out.status, String::from_utf8_lossy(&out.stderr).trim());
        }
        Ok(out.stdout)
    }
}

struct Inner {
    cache: HashMap<(String, Vec<Option<V>>), Vec<u32>>,
    rows: Vec<(String, Box<[V]>, u32)>,
    fetches: Vec<FetchRecord>,
    files: HashMap<String, serde_json::Value>,
    error: Option<(Code, String)>,
}

pub struct Ext {
    decls: HashMap<String, (ExternalDecl, Vec<TypeKind>)>,
    syms: Arc<Syms>,
    frozen: Option<Vec<FetchRecord>>,
    pub exec: ExecPolicy,
    inner: Mutex<Inner>,
}

fn json_to_value(j: &serde_json::Value, ty: &TypeKind) -> Result<Value> {
    Ok(match (j, ty) {
        (serde_json::Value::Bool(b), _) => Value::Bool(*b),
        (serde_json::Value::Number(n), _) => Value::Int(n.as_i64().ok_or_else(|| tanyhow!("not an integer: {n}" / "整数ではありません: {n}"))?),
        (serde_json::Value::String(s), TypeKind::Date) => Value::Date(s.clone()),
        (serde_json::Value::String(s), _) => Value::Str(s.clone()),
        _ => tbail!("cannot read a value in external data: {j}" / "外部データの値が読めません: {j}"),
    })
}

fn value_to_json(v: &Value) -> serde_json::Value {
    match v {
        Value::Int(i) => serde_json::json!(i),
        Value::Str(s) | Value::Date(s) => serde_json::json!(s),
        Value::Bool(b) => serde_json::json!(b),
    }
}

impl Ext {
    pub fn new(kb: &Kb, syms: Arc<Syms>, frozen: Option<Vec<FetchRecord>>) -> Ext {
        let decls = kb
            .externals
            .iter()
            .map(|(k, d)| {
                let tys = kb.sigs.get(k).map(|s| s.params.iter().map(|p| p.2.clone()).collect()).unwrap_or_default();
                (k.clone(), (d.clone(), tys))
            })
            .collect();
        Ext {
            decls,
            syms,
            frozen,
            exec: ExecPolicy::default(),
            inner: Mutex::new(Inner { cache: HashMap::new(), rows: vec![], fetches: vec![], files: HashMap::new(), error: None }),
        }
    }

    pub fn fetches(&self) -> Vec<FetchRecord> {
        self.inner.lock().unwrap().fetches.clone()
    }

    pub fn take_error(&self) -> Option<anyhow::Error> {
        self.inner.lock().unwrap().error.take().map(|(c, m)| crate::contract::coded(c, m))
    }

    pub fn row(&self, id: u32) -> (String, Box<[V]>, FetchRecord) {
        let g = self.inner.lock().unwrap();
        let (p, t, f) = &g.rows[id as usize];
        (p.clone(), t.clone(), g.fetches[*f as usize].clone())
    }

    /// Rows matching the pattern; errors are kept and reported after evaluation.
    pub fn fetch(&self, pred: &str, pattern: &[Option<V>]) -> Vec<(u32, Box<[V]>)> {
        match self.fetch_inner(pred, pattern) {
            Ok(v) => v,
            Err(e) => {
                let mut g = self.inner.lock().unwrap();
                if g.error.is_none() {
                    let (c, m) = crate::contract::classify(&e);
                    // failures to read external data are runtime errors unless already more specific
                    g.error = Some((if matches!(c, Code::InvalidInput | Code::InternalError) { Code::ExternalError } else { c }, m));
                }
                vec![]
            }
        }
    }

    fn fetch_inner(&self, pred: &str, pattern: &[Option<V>]) -> Result<Vec<(u32, Box<[V]>)>> {
        let key = (pred.to_string(), pattern.to_vec());
        {
            let g = self.inner.lock().unwrap();
            if let Some(ids) = g.cache.get(&key) {
                return Ok(ids.iter().map(|i| (*i, g.rows[*i as usize].1.clone())).collect());
            }
        }
        let (decl, tys) = self.decls.get(pred).ok_or_else(|| tanyhow!("{pred} is not external" / "{pred} は external ではありません"))?;
        let args: Vec<Option<Value>> = pattern.iter().map(|o| o.map(|v| self.syms.value(v))).collect();
        let (rows, at): (Vec<Vec<Value>>, String) = if let Some(fz) = &self.frozen {
            fz.iter()
                .find(|f| f.predicate == pred && f.args == args)
                .map(|f| (f.rows.clone(), f.at.clone()))
                .ok_or_else(|| tanyhow!("replay: the external fetch of {pred} {args:?} is not recorded" / "再生: {pred} の外部取得 {args:?} は記録にありません"))?
        } else {
            let raw = self.pull(decl, tys, &args)?;
            let rows = raw.into_iter().filter(|r| r.len() == tys.len() && args.iter().zip(r).all(|(a, v)| a.as_ref().map_or(true, |a| a == v))).collect();
            (rows, now_rfc3339())
        };
        let mut conv = vec![];
        for r in &rows {
            if r.len() != tys.len() {
                tbail!("{pred}: external data has a different number of columns than declared" / "{pred}: 外部データの列の数が宣言と違います");
            }
            let t: Vec<V> = r.iter().map(|v| self.syms.to_v(v)).collect::<Result<_>>()?;
            conv.push(t.into_boxed_slice());
        }
        let mut g = self.inner.lock().unwrap();
        let fi = g.fetches.len() as u32;
        g.fetches.push(FetchRecord { predicate: pred.to_string(), args, rows, via: decl.via.clone(), at });
        let mut ids = vec![];
        for t in conv {
            let id = g.rows.len() as u32;
            g.rows.push((pred.to_string(), t.clone(), fi));
            ids.push(id);
        }
        g.cache.insert(key, ids.clone());
        Ok(ids.into_iter().map(|i| (i, g.rows[i as usize].1.clone())).collect())
    }

    fn pull(&self, decl: &ExternalDecl, tys: &[TypeKind], args: &[Option<Value>]) -> Result<Vec<Vec<Value>>> {
        let parse_rows = |j: &serde_json::Value| -> Result<Vec<Vec<Value>>> {
            let arr = match j {
                serde_json::Value::Array(a) => a.clone(),
                serde_json::Value::Object(o) => match o.get(&decl.name).or_else(|| o.get(decl.name.rsplit('.').next().unwrap())).or_else(|| o.get("rows")) {
                    Some(serde_json::Value::Array(a)) => a.clone(),
                    _ => vec![],
                },
                _ => tbail!("external data must be an array of rows" / "外部データは行の配列にしてください"),
            };
            let mut out = vec![];
            for row in arr {
                let cells = match row {
                    serde_json::Value::Array(c) => c,
                    other => vec![other],
                };
                if cells.len() != tys.len() {
                    tbail!("{}: external data has a different number of columns than declared" / "{}: 外部データの列の数が宣言と違います", decl.name);
                }
                out.push(cells.iter().zip(tys).map(|(c, t)| json_to_value(c, t)).collect::<Result<_>>()?);
            }
            Ok(out)
        };
        if let Some(path) = decl.via.strip_prefix("file:") {
            let j = {
                let mut g = self.inner.lock().unwrap();
                if let Some(j) = g.files.get(path) {
                    j.clone()
                } else {
                    let text = std::fs::read_to_string(path).map_err(|e| tanyhow!("{}: cannot read {path}: {e}" / "{}: {path} を読めません: {e}", decl.name))?;
                    let j: serde_json::Value = serde_json::from_str(&text)?;
                    g.files.insert(path.to_string(), j.clone());
                    j
                }
            };
            return parse_rows(&j);
        }
        if let Some(cmd) = decl.via.strip_prefix("exec:") {
            let req = serde_json::json!({
                "predicate": decl.name,
                "args": args.iter().map(|a| a.as_ref().map(value_to_json).unwrap_or(serde_json::Value::Null)).collect::<Vec<_>>(),
            });
            let stdout = self.exec.run(&decl.name, cmd, req.to_string().as_bytes(), &[])?;
            let j: serde_json::Value = serde_json::from_slice(&stdout).map_err(|e| tanyhow!("{}: the command output is not JSON: {e}" / "{}: コマンドの出力が JSON ではありません: {e}", decl.name))?;
            return parse_rows(&j);
        }
        tbail!("{}: write @via as file:<path> or exec:<command>" / "{}: @via は file:パス か exec:コマンド で書いてください", decl.name)
    }
}

/// Hole resolvers: `file:answers.json` (object keyed by hole name) or `exec:command` (prints a JSON value).
pub fn resolve_hole(resolver: &str, hole: &str, ty: &TypeKind, exec: &ExecPolicy) -> Result<Option<Value>> {
    let short = hole.rsplit('.').next().unwrap();
    let j = if let Some(path) = resolver.strip_prefix("file:") {
        let text = std::fs::read_to_string(path).map_err(|e| tanyhow!("?{short}: cannot read {path}: {e}" / "?{short}: {path} を読めません: {e}"))?;
        let j: serde_json::Value = serde_json::from_str(&text)?;
        match j.get(hole).or_else(|| j.get(short)) {
            Some(v) => v.clone(),
            None => return Ok(None),
        }
    } else if let Some(cmd) = resolver.strip_prefix("exec:") {
        let stdout = exec.run(&format!("?{short}"), cmd, b"", &[("DAIGO_HOLE", hole)])?;
        serde_json::from_slice(&stdout).map_err(|e| tanyhow!("?{short}: the resolver output is not JSON: {e}" / "?{short}: resolver の出力が JSON ではありません: {e}"))?
    } else {
        tbail!("?{short}: write @resolver as file:<path> or exec:<command>" / "?{short}: @resolver は file:パス か exec:コマンド で書いてください");
    };
    if j.is_null() {
        return Ok(None);
    }
    Ok(Some(json_to_value(&j, ty)?))
}

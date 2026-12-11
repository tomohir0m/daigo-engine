//! ASP backend (clingo subprocess): non-stratified programs and minimal correction sets.

use crate::engine::*;
use crate::util::{quote, run_limited};
use anyhow::{Result};
use std::collections::{BTreeSet, HashMap};
use std::process::Command;
use crate::contract::Code;

pub fn clingo_bin() -> String {
    std::env::var("DAIGO_CLINGO").unwrap_or_else(|_| "clingo".into())
}

pub fn clingo_version() -> Option<String> {
    let out = Command::new(clingo_bin()).arg("--version").output().ok()?;
    let s = String::from_utf8_lossy(&out.stdout);
    s.lines().next().map(|l| l.trim().replace("clingo version ", "clingo-"))
}

fn pname(p: PredId) -> String {
    format!("p{p}")
}

fn vtext(c: &Compiled, v: V) -> String {
    match v {
        V::Int(i) => i.to_string(),
        V::Date(d) => d.to_string(),
        V::Bool(b) => b.to_string(),
        V::Str(s) => quote(&c.syms.str(s)),
    }
}

fn ttext(c: &Compiled, t: &CTerm, holes: &[Option<V>]) -> Option<String> {
    Some(match t {
        CTerm::Var(v) => format!("V{v}"),
        CTerm::Const(x) => vtext(c, *x),
        CTerm::Hole(h) => vtext(c, holes.get(*h as usize).copied().flatten()?),
        CTerm::Arith(op, l, r) => format!("({}{}{})", ttext(c, l, holes)?, op.symbol(), ttext(c, r, holes)?),
    })
}

fn atext(c: &Compiled, a: &CAtom, holes: &[Option<V>]) -> Option<String> {
    if a.args.is_empty() {
        return Some(pname(a.pred));
    }
    let args: Option<Vec<String>> = a.args.iter().map(|t| ttext(c, t, holes)).collect();
    Some(format!("{}({})", pname(a.pred), args?.join(",")))
}

fn cmp_sym(op: crate::ir::CmpOp) -> &'static str {
    use crate::ir::CmpOp::*;
    match op {
        Eq => "=",
        Ne => "!=",
        Lt => "<",
        Le => "<=",
        Gt => ">",
        Ge => ">=",
    }
}

/// Relaxable items for diagnose: (item id, cost, priority).
pub struct Relax {
    pub items: Vec<(String, i64, i64)>,
}

/// Optimisation levels, highest first: repair cost, soft constraints by (authority, priority),
/// then the priority of removed rules as a tie-break.
const RELAX_LEVEL: i64 = 1 << 30;

pub fn soft_level(authority: u8, priority: i64) -> i64 {
    1 + authority as i64 * 1000 + priority.clamp(0, 999)
}

/// Writes the program. Rules whose comparisons mention unanswered holes are left out (treated as false).
fn program(c: &Compiled, cfg: &EvalCfg, relax: Option<&Relax>) -> Result<String> {
    let mut s = String::new();
    let rid: HashMap<&str, usize> = relax.map(|r| r.items.iter().enumerate().map(|(i, (id, ..))| (id.as_str(), i)).collect()).unwrap_or_default();
    if let Some(r) = relax {
        for (i, (_, cost, prio)) in r.items.iter().enumerate() {
            s.push_str(&format!("{{ keep({i}) }}.\nrelax_cost({i},{cost}).\nrelax_prio({i},{}).\n", (*prio).max(0)));
        }
        s.push_str(&format!("#minimize {{ C@{RELAX_LEVEL},I : relax_cost(I,C), not keep(I) }}.\n"));
        s.push_str("#minimize { P@0,I : relax_prio(I,P), not keep(I) }.\n");
    }
    for b in &c.base {
        if cfg.disabled.contains(&b.item) {
            continue;
        }
        let args: Vec<String> = b.tuple.iter().map(|v| vtext(c, *v)).collect();
        let head = if args.is_empty() { pname(b.pred) } else { format!("{}({})", pname(b.pred), args.join(",")) };
        match rid.get(b.item.as_str()) {
            Some(i) => s.push_str(&format!("{head} :- keep({i}).\n")),
            None => s.push_str(&format!("{head}.\n")),
        }
    }
    // externals: whole tables
    let mut ext_preds = BTreeSet::new();
    for r in &c.rules {
        for l in &r.body {
            if let CLit::Pos(a) | CLit::Neg(a) = l {
                if c.preds[a.pred as usize].external {
                    ext_preds.insert(a.pred);
                }
            }
        }
    }
    for p in ext_preds {
        let info = &c.preds[p as usize];
        let pattern = vec![None; info.arity];
        for (_, t) in cfg.ext.fetch(&info.name, &pattern) {
            let args: Vec<String> = t.iter().map(|v| vtext(c, *v)).collect();
            s.push_str(&format!("{}({}).\n", pname(p), args.join(",")));
        }
    }
    'rules: for r in &c.rules {
        if r.item.as_ref().map_or(false, |it| cfg.disabled.contains(it)) {
            continue;
        }
        let Some(head) = atext(c, &r.head, cfg.holes) else { continue };
        let mut body = vec![];
        for l in &r.body {
            let part = match l {
                CLit::Pos(a) => atext(c, a, cfg.holes),
                CLit::Neg(a) => atext(c, a, cfg.holes).map(|t| format!("not {t}")),
                CLit::Cmp(op, x, y) => match (ttext(c, x, cfg.holes), ttext(c, y, cfg.holes)) {
                    (Some(a), Some(b)) => Some(format!("{a}{}{b}", cmp_sym(*op))),
                    _ => None,
                },
                CLit::Bind(v, t) => ttext(c, t, cfg.holes).map(|t| format!("V{v}={t}")),
            };
            match part {
                Some(p) => body.push(p),
                None => continue 'rules,
            }
        }
        if let Some(it) = &r.item {
            if let Some(i) = rid.get(it.as_str()) {
                body.push(format!("keep({i})"));
            }
        }
        if body.is_empty() {
            s.push_str(&format!("{head}.\n"));
        } else {
            s.push_str(&format!("{head} :- {}.\n", body.join(", ")));
        }
    }
    Ok(s)
}

/// None: the deadline passed before clingo answered (the process is killed).
/// With a second or more left, clingo's own limit lets it report the best answer so far.
fn run(prog: &str, args: &[&str], timeout_ms: Option<u64>) -> Result<Option<serde_json::Value>> {
    let mut cmd = Command::new(clingo_bin());
    cmd.arg("--outf=2").args(args);
    if let Some(t) = timeout_ms {
        if t == 0 {
            return Ok(None);
        }
        if t >= 1000 {
            cmd.arg(format!("--time-limit={}", t / 1000));
        }
    }
    let hard = timeout_ms.map(|t| std::time::Duration::from_millis(t + if t >= 1000 { 500 } else { 0 }));
    let Some(out) = run_limited(cmd, prog.as_bytes(), hard, 256 << 20).map_err(|e| err_code!(Code::SolverError, "cannot run clingo ({}): {e}" / "clingo を実行できません（{}）: {e}", clingo_bin()))? else {
        return Ok(None);
    };
    let j: serde_json::Value = serde_json::from_slice(&out.stdout).map_err(|_| err_code!(Code::SolverError, "cannot read clingo output: {}" / "clingo の出力を読めません: {}", String::from_utf8_lossy(&out.stderr)))?;
    Ok(Some(j))
}

/// The search stopped early (time limit), so the answer may be incomplete.
fn interrupted(j: &serde_json::Value) -> bool {
    j.get("Result").and_then(|r| r.as_str()) == Some("UNKNOWN") || j.get("Models").and_then(|m| m.get("More")).and_then(|m| m.as_str()) == Some("yes")
}

fn witnesses(j: &serde_json::Value) -> Vec<(Vec<String>, Vec<i64>)> {
    let mut out = vec![];
    if let Some(calls) = j.get("Call").and_then(|c| c.as_array()) {
        for call in calls {
            if let Some(ws) = call.get("Witnesses").and_then(|w| w.as_array()) {
                for w in ws {
                    let vals = w.get("Value").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
                    let costs = w.get("Costs").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|x| x.as_i64()).collect()).unwrap_or_default();
                    out.push((vals, costs));
                }
            }
        }
    }
    out
}

/// Parses `p12(1,"a",true)` into a predicate id and values.
fn parse_atom(c: &Compiled, s: &str, date_cols: &HashMap<PredId, Vec<bool>>) -> Result<(PredId, Vec<V>)> {
    let (name, rest) = match s.find('(') {
        Some(i) => (&s[..i], &s[i + 1..s.len() - 1]),
        None => (s, ""),
    };
    let pid: PredId = name.strip_prefix('p').and_then(|x| x.parse().ok()).ok_or_else(|| err_code!(Code::SolverError, "cannot read clingo output: {s}" / "clingo の出力が読めません: {s}"))?;
    let mut vals = vec![];
    let chars: Vec<char> = rest.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '"' {
            let mut t = String::new();
            i += 1;
            while i < chars.len() && chars[i] != '"' {
                if chars[i] == '\\' && i + 1 < chars.len() {
                    i += 1;
                    t.push(match chars[i] {
                        'n' => '\n',
                        't' => '\t',
                        o => o,
                    });
                } else {
                    t.push(chars[i]);
                }
                i += 1;
            }
            i += 1;
            vals.push(V::Str(c.syms.intern(&t)));
        } else {
            let mut t = String::new();
            while i < chars.len() && chars[i] != ',' {
                t.push(chars[i]);
                i += 1;
            }
            let col = vals.len();
            let is_date = date_cols.get(&pid).and_then(|v| v.get(col)).copied().unwrap_or(false);
            vals.push(match t.as_str() {
                "true" => V::Bool(true),
                "false" => V::Bool(false),
                n => {
                    let x: i64 = n.parse().map_err(|_| err_code!(Code::SolverError, "cannot read a value in clingo output: {n}" / "clingo の出力の値が読めません: {n}"))?;
                    if is_date {
                        V::Date(x as i32)
                    } else {
                        V::Int(x)
                    }
                }
            });
        }
        if i < chars.len() && chars[i] == ',' {
            i += 1;
        }
    }
    Ok((pid, vals))
}

/// Columns that hold dates, learned from facts (numbers in clingo lose their type).
fn date_columns(c: &Compiled) -> HashMap<PredId, Vec<bool>> {
    let mut m: HashMap<PredId, Vec<bool>> = HashMap::new();
    for b in &c.base {
        let e = m.entry(b.pred).or_insert_with(|| vec![false; b.tuple.len()]);
        for (i, v) in b.tuple.iter().enumerate() {
            if matches!(v, V::Date(_)) {
                e[i] = true;
            }
        }
    }
    m
}

/// Stable-model semantics for programs whose `unless` is cyclic:
/// certain = true in every stable model (cautious), possible = in some (brave).
pub fn stable_into(c: &Compiled, cfg: &EvalCfg, model: &mut Model) -> Result<()> {
    let prog = program(c, cfg, None)?;
    let dates = date_columns(c);
    let timeout = || cfg.limits.deadline.map(|d| d.saturating_duration_since(std::time::Instant::now()).as_millis() as u64);
    let mut sets = vec![];
    for mode in ["cautious", "brave"] {
        let j = run(&prog, &["--enum-mode", mode, "0"], timeout())?.ok_or_else(|| err_code!(Code::SolverError, "time limit reached before a stable model was found" / "時間の上限に達したため、安定モデルを求められませんでした"))?;
        if interrupted(&j) {
            bail_code!(Code::SolverError, "time limit reached before all stable models were examined" / "時間の上限に達したため、安定モデルを最後まで調べられませんでした");
        }
        if j.get("Result").and_then(|r| r.as_str()) == Some("UNSATISFIABLE") {
            bail_code!(Code::InvalidKb, "the unless cycle leaves no consistent set of conclusions (no stable model)" / "unless の循環のため、矛盾のない結論の組（安定モデル）がありません");
        }
        let w = witnesses(&j);
        let last = w.last().map(|x| x.0.clone()).unwrap_or_default();
        sets.push(last);
    }
    let mut p = Db { rels: (0..c.preds.len()).map(|_| Rel::default()).collect() };
    for (k, set) in sets.iter().enumerate() {
        for a in set {
            let (pid, vals) = parse_atom(c, a, &dates)?;
            if (pid as usize) < c.preds.len() {
                let db = if k == 0 { &mut model.c } else { &mut p };
                db.rels[pid as usize].insert_pub(vals.into(), Deriv::Asp);
            }
        }
    }
    model.p = Some(p);
    Ok(())
}

pub struct McsResult {
    pub sets: Vec<(Vec<String>, i64, Vec<i64>)>,
    pub unsat: bool,
    pub partial: bool,
}

/// Minimum-cost sets of items to remove so that `extra` integrity constraints hold.
pub fn mcs(c: &Compiled, cfg: &EvalCfg, relax: &Relax, extra: &str, soft: &[(PredId, i64, i64)], limit: usize, timeout_ms: Option<u64>) -> Result<McsResult> {
    let mut prog = program(c, cfg, Some(relax))?;
    prog.push_str(extra);
    for (p, w, prio) in soft {
        let arity = c.preds[*p as usize].arity;
        let vars: Vec<String> = (0..arity).map(|i| format!("X{i}")).collect();
        let atom = if arity == 0 { pname(*p) } else { format!("{}({})", pname(*p), vars.join(",")) };
        let tuple = std::iter::once(format!("s{p}")).chain(vars.iter().cloned()).collect::<Vec<_>>().join(",");
        prog.push_str(&format!("#minimize {{ {w}@{prio},{tuple} : {atom} }}.\n"));
    }
    prog.push_str("#show keep/1.\n");
    let Some(j) = run(&prog, &["--opt-mode=optN", "0"], timeout_ms)? else {
        return Ok(McsResult { sets: vec![], unsat: false, partial: true });
    };
    let result = j.get("Result").and_then(|r| r.as_str()).unwrap_or("");
    if result == "UNSATISFIABLE" {
        return Ok(McsResult { sets: vec![], unsat: true, partial: false });
    }
    let partial = j.get("Models").and_then(|m| m.get("Optimal")).and_then(|o| o.as_i64()).unwrap_or(0) == 0;
    let ws = witnesses(&j);
    let best = ws.iter().map(|w| w.1.clone()).min();
    let mut seen = BTreeSet::new();
    let mut sets = vec![];
    for (vals, costs) in ws {
        if Some(&costs) != best.as_ref() {
            continue;
        }
        let kept: BTreeSet<usize> = vals.iter().filter_map(|v| v.strip_prefix("keep(").and_then(|x| x.strip_suffix(')')).and_then(|x| x.parse().ok())).collect();
        let removed: Vec<usize> = (0..relax.items.len()).filter(|i| !kept.contains(i)).collect();
        if !seen.insert(removed.clone()) {
            continue;
        }
        let cost = removed.iter().map(|i| relax.items[*i].1).sum();
        sets.push((removed.iter().map(|i| relax.items[*i].0.clone()).collect(), cost, costs));
        if sets.len() >= limit {
            break;
        }
    }
    Ok(McsResult { sets, unsat: false, partial })
}

pub fn atom_pattern(c: &Compiled, pred: PredId, pattern: &[Option<V>]) -> String {
    if pattern.is_empty() {
        return pname(pred);
    }
    let args: Vec<String> = pattern.iter().enumerate().map(|(i, p)| p.map(|v| vtext(c, v)).unwrap_or_else(|| format!("_A{i}"))).collect();
    format!("{}({})", pname(pred), args.join(","))
}

pub fn integrity_for(pred: PredId, arity: usize) -> String {
    if arity == 0 {
        return format!(":- {}.\n", pname(pred));
    }
    let vars: Vec<String> = (0..arity).map(|i| format!("X{i}")).collect();
    format!(":- {}({}).\n", pname(pred), vars.join(","))
}


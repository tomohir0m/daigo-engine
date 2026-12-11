//! L0 store (SQLite): append-only statements with recording time and retraction time.
//! Valid time lives in the statements themselves (@valid); this store adds transaction time.

use crate::ir::*;
use crate::util::{hash_json, normalize_time, now_rfc3339};
use anyhow::{anyhow, bail, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use std::collections::BTreeMap;

pub struct Store {
    conn: Connection,
}

#[derive(Serialize)]
pub struct LogRow {
    pub id: i64,
    pub tx: i64,
    pub module: String,
    pub kind: String,
    pub text: String,
    pub recorded_at: String,
    pub retracted_at: Option<String>,
}

#[derive(Serialize, Default)]
pub struct LoadReport {
    pub tx: i64,
    pub at: String,
    pub added: usize,
    pub retracted: usize,
    pub kept: usize,
}

fn kind_of(it: &Item) -> &'static str {
    match it {
        Item::Type(_) => "type",
        Item::Pred(_) => "pred",
        Item::External(_) => "external",
        Item::Fact(_) => "fact",
        Item::Rule(_) => "rule",
        Item::Constraint(_) => "constraint",
        Item::Assume(_) => "assume",
        Item::Hole(_) => "hole",
        Item::Bridge(_) => "bridge",
        Item::Query(_) => "query",
    }
}

fn strip_times(it: &Item) -> Item {
    let mut it = it.clone();
    let m = match &mut it {
        Item::Fact(f) => Some(&mut f.meta),
        Item::Rule(r) => Some(&mut r.meta),
        Item::Assume(a) => Some(&mut a.meta),
        Item::Constraint(c) => Some(&mut c.meta),
        _ => None,
    };
    if let Some(m) = m {
        m.recorded_at = None;
        m.retracted_at = None;
    }
    it
}

impl Store {
    pub fn open(path: &str) -> Result<Store> {
        let conn = Connection::open(path).map_err(|e| anyhow!("{path} を開けません: {e}"))?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS txs (tx INTEGER PRIMARY KEY AUTOINCREMENT, at TEXT NOT NULL, note TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS statements (
               id INTEGER PRIMARY KEY AUTOINCREMENT,
               module TEXT NOT NULL, kind TEXT NOT NULL, body TEXT NOT NULL, digest TEXT NOT NULL,
               recorded_at TEXT NOT NULL, retracted_at TEXT, tx INTEGER NOT NULL);
             CREATE INDEX IF NOT EXISTS st_module ON statements(module, retracted_at);",
        )?;
        Ok(Store { conn })
    }

    fn begin(&mut self, at: Option<&str>, note: &str) -> Result<(i64, String)> {
        let at = match at {
            Some(a) => normalize_time(a)?,
            None => now_rfc3339(),
        };
        let last: Option<String> = self.conn.query_row("SELECT max(at) FROM txs", [], |r| r.get(0)).optional()?.flatten();
        if let Some(l) = last {
            if at < l {
                bail!("記録時刻 {at} は最後の記録 {l} より前です（記録は追記のみです）");
            }
        }
        self.conn.execute("INSERT INTO txs(at, note) VALUES (?1, ?2)", params![at, note])?;
        Ok((self.conn.last_insert_rowid(), at))
    }

    /// Makes the module's active statements equal to `m` (unchanged statements are kept).
    pub fn load(&mut self, m: &Module, at: Option<&str>) -> Result<LoadReport> {
        let (tx, at) = self.begin(at, &format!("load {}", m.name))?;
        let mut rep = LoadReport { tx, at: at.clone(), ..Default::default() };
        let mut header = m.clone();
        header.items.clear();
        let mut want: Vec<(String, String, String)> = vec![("header".into(), serde_json::to_string(&header)?, hash_json(&header))];
        for it in &m.items {
            let it = strip_times(it);
            want.push((kind_of(&it).into(), serde_json::to_string(&it)?, hash_json(&it)));
        }
        let mut stmt = self.conn.prepare("SELECT id, digest FROM statements WHERE module = ?1 AND retracted_at IS NULL ORDER BY id")?;
        let have: Vec<(i64, String)> = stmt.query_map(params![m.name], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
        drop(stmt);
        let mut pool: BTreeMap<String, usize> = BTreeMap::new();
        for (_, _, d) in &want {
            *pool.entry(d.clone()).or_default() += 1;
        }
        for (id, d) in &have {
            match pool.get_mut(d) {
                Some(n) if *n > 0 => {
                    *n -= 1;
                    rep.kept += 1;
                }
                _ => {
                    self.conn.execute("UPDATE statements SET retracted_at = ?1 WHERE id = ?2", params![at, id])?;
                    rep.retracted += 1;
                }
            }
        }
        for (kind, body, d) in want {
            if let Some(n) = pool.get_mut(&d) {
                if *n > 0 {
                    *n -= 1;
                    self.conn.execute(
                        "INSERT INTO statements(module, kind, body, digest, recorded_at, tx) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                        params![m.name, kind, body, d, at, tx],
                    )?;
                    rep.added += 1;
                }
            }
        }
        Ok(rep)
    }

    pub fn assert_item(&mut self, module: &str, it: &Item, at: Option<&str>) -> Result<LoadReport> {
        let n: i64 = self.conn.query_row("SELECT count(*) FROM statements WHERE module = ?1 AND kind = 'header' AND retracted_at IS NULL", params![module], |r| r.get(0))?;
        if n == 0 {
            bail!("モジュール {module} はストアにありません（先に load してください）");
        }
        let (tx, at) = self.begin(at, &format!("assert {module}"))?;
        let it = strip_times(it);
        self.conn.execute(
            "INSERT INTO statements(module, kind, body, digest, recorded_at, tx) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![module, kind_of(&it), serde_json::to_string(&it)?, hash_json(&it), at, tx],
        )?;
        Ok(LoadReport { tx, at, added: 1, ..Default::default() })
    }

    pub fn retract(&mut self, id: i64, at: Option<&str>) -> Result<LoadReport> {
        let kind: Option<String> = self.conn.query_row("SELECT kind FROM statements WHERE id = ?1 AND retracted_at IS NULL", params![id], |r| r.get(0)).optional()?;
        match kind.as_deref() {
            None => bail!("有効な記録 {id} はありません"),
            Some("header") => bail!("モジュールの見出しは撤回できません"),
            _ => {}
        }
        let (tx, at) = self.begin(at, &format!("retract {id}"))?;
        self.conn.execute("UPDATE statements SET retracted_at = ?1 WHERE id = ?2", params![at, id])?;
        Ok(LoadReport { tx, at, retracted: 1, ..Default::default() })
    }

    /// The knowledge base as it was known at `known_at` (default: now).
    pub fn snapshot(&self, known_at: Option<&str>) -> Result<(Program, String)> {
        let k = match known_at {
            Some(t) => normalize_time(t)?,
            None => "9999-12-31T23:59:59Z".to_string(),
        };
        let mut stmt = self.conn.prepare("SELECT module, kind, body, recorded_at FROM statements WHERE recorded_at <= ?1 AND (retracted_at IS NULL OR retracted_at > ?1) ORDER BY id")?;
        let rows: Vec<(String, String, String, String)> = stmt.query_map(params![k], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect::<rusqlite::Result<_>>()?;
        let mut mods: BTreeMap<String, Module> = BTreeMap::new();
        let mut items: BTreeMap<String, Vec<Item>> = BTreeMap::new();
        for (module, kind, body, rec) in rows {
            if kind == "header" {
                mods.insert(module, serde_json::from_str(&body)?);
                continue;
            }
            let mut it: Item = serde_json::from_str(&body)?;
            let m = match &mut it {
                Item::Fact(f) => Some(&mut f.meta),
                Item::Rule(r) => Some(&mut r.meta),
                Item::Assume(a) => Some(&mut a.meta),
                Item::Constraint(c) => Some(&mut c.meta),
                _ => None,
            };
            if let Some(m) = m {
                m.recorded_at = Some(rec);
            }
            items.entry(module).or_default().push(it);
        }
        let mut prog = Program::default();
        for (name, mut m) in mods {
            m.items = items.remove(&name).unwrap_or_default();
            prog.modules.push(m);
        }
        prog.normalize();
        Ok((prog, k))
    }

    pub fn log(&self, module: Option<&str>) -> Result<Vec<LogRow>> {
        let mut stmt = self.conn.prepare("SELECT id, tx, module, kind, body, recorded_at, retracted_at FROM statements WHERE (?1 IS NULL OR module = ?1) ORDER BY id")?;
        let rows = stmt.query_map(params![module], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, String>(4)?, r.get::<_, String>(5)?, r.get::<_, Option<String>>(6)?))
        })?;
        let mut out = vec![];
        for row in rows {
            let (id, tx, module, kind, body, rec, ret) = row?;
            let text = if kind == "header" {
                let m: Module = serde_json::from_str(&body)?;
                format!("module {}{}", m.name, m.version.map(|v| format!(" @version(\"{v}\")")).unwrap_or_default())
            } else {
                let it: Item = serde_json::from_str(&body)?;
                crate::syntax::item_text(&it).replace('\n', " ")
            };
            out.push(LogRow { id, tx, module, kind, text, recorded_at: rec, retracted_at: ret });
        }
        Ok(out)
    }
}

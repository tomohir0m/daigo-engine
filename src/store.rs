//! L0 store (SQLite): append-only statements with recording time and retraction time.
//! Valid time lives in the statements themselves (@valid); this store adds transaction time.

use crate::contract::Code;
use crate::ir::*;
use crate::util::{hash_json, normalize_time, now_rfc3339};
use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::Serialize;
use std::collections::BTreeMap;
use schemars::JsonSchema;

pub struct Store {
    conn: Connection,
}

#[derive(Serialize, JsonSchema)]
pub struct LogRow {
    pub id: i64,
    pub tx: i64,
    pub module: String,
    pub kind: String,
    pub text: String,
    pub recorded_at: String,
    pub retracted_at: Option<String>,
}

#[derive(Serialize, Default, JsonSchema)]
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
        Item::Action(_) => "action",
        Item::Query(_) => "query",
    }
}

pub fn strip_times(it: &Item) -> Item {
    let mut it = it.clone();
    let m = match &mut it {
        Item::Fact(f) => Some(&mut f.meta),
        Item::Rule(r) => Some(&mut r.meta),
        Item::Assume(a) => Some(&mut a.meta),
        Item::Constraint(c) => Some(&mut c.meta),
        Item::Action(a) => Some(&mut a.meta),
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
        let conn = Connection::open(path).map_err(|e| err_code!(Code::StoreError, "cannot open {path}: {e}" / "{path} を開けません: {e}"))?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS txs (tx INTEGER PRIMARY KEY AUTOINCREMENT, at TEXT NOT NULL, note TEXT NOT NULL);\n             CREATE TABLE IF NOT EXISTS statements (\n               id INTEGER PRIMARY KEY AUTOINCREMENT,\n               module TEXT NOT NULL, kind TEXT NOT NULL, body TEXT NOT NULL, digest TEXT NOT NULL,\n               recorded_at TEXT NOT NULL, retracted_at TEXT, tx INTEGER NOT NULL);\n             CREATE INDEX IF NOT EXISTS st_module ON statements(module, retracted_at);",
        )?;
        Ok(Store { conn })
    }

    /// Every change runs in one IMMEDIATE transaction: a failure leaves the store as it was,
    /// and the append-only time check cannot race with another writer.
    fn write<T>(&mut self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let out = f(&tx)?;
        tx.commit()?;
        Ok(out)
    }

    /// Loads several modules as one transaction (one recording time).
    pub fn load_many(&mut self, ms: &[Module], at: Option<&str>) -> Result<Vec<LoadReport>> {
        let note = format!("load {}", ms.iter().map(|m| m.name.as_str()).collect::<Vec<_>>().join(", "));
        self.write(|c| {
            let (tx, at) = begin(c, at, &note)?;
            ms.iter().map(|m| load_module(c, m, tx, &at)).collect()
        })
    }

    pub fn assert_item(&mut self, module: &str, it: &Item, at: Option<&str>) -> Result<LoadReport> {
        self.write(|c| {
            let n: i64 = c.query_row("SELECT count(*) FROM statements WHERE module = ?1 AND kind = 'header' AND retracted_at IS NULL", params![module], |r| r.get(0))?;
            if n == 0 {
                bail_code!(Code::InvalidInput, "module {module} is not in the store (load it first)" / "モジュール {module} はストアにありません（先に load してください）");
            }
            let (tx, at) = begin(c, at, &format!("assert {module}"))?;
            let it = strip_times(it);
            c.execute(
                "INSERT INTO statements(module, kind, body, digest, recorded_at, tx) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![module, kind_of(&it), serde_json::to_string(&it)?, hash_json(&it), at, tx],
            )?;
            Ok(LoadReport { tx, at, added: 1, ..Default::default() })
        })
    }

    pub fn retract(&mut self, id: i64, at: Option<&str>) -> Result<LoadReport> {
        self.write(|c| {
            let kind: Option<String> = c.query_row("SELECT kind FROM statements WHERE id = ?1 AND retracted_at IS NULL", params![id], |r| r.get(0)).optional()?;
            match kind.as_deref() {
                None => bail_code!(Code::InvalidInput, "no active record {id}" / "有効な記録 {id} はありません"),
                Some("header") => bail_code!(Code::InvalidInput, "a module header cannot be retracted" / "モジュールの見出しは撤回できません"),
                _ => {}
            }
            let (tx, at) = begin(c, at, &format!("retract {id}"))?;
            c.execute("UPDATE statements SET retracted_at = ?1 WHERE id = ?2", params![at, id])?;
            Ok(LoadReport { tx, at, retracted: 1, ..Default::default() })
        })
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
                Item::Action(a) => Some(&mut a.meta),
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

fn begin(c: &Connection, at: Option<&str>, note: &str) -> Result<(i64, String)> {
    let at = match at {
        Some(a) => normalize_time(a)?,
        None => now_rfc3339(),
    };
    let last: Option<String> = c.query_row("SELECT max(at) FROM txs", [], |r| r.get(0)).optional()?.flatten();
    if let Some(l) = last {
        if at < l {
            bail_code!(Code::InvalidInput, "recording time {at} is before the last record {l} (the store is append-only)" / "記録時刻 {at} は最後の記録 {l} より前です（記録は追記のみです）");
        }
    }
    c.execute("INSERT INTO txs(at, note) VALUES (?1, ?2)", params![at, note])?;
    Ok((c.last_insert_rowid(), at))
}

/// Makes the module's active statements equal to `m` (unchanged statements are kept).
fn load_module(c: &Connection, m: &Module, tx: i64, at: &str) -> Result<LoadReport> {
    let mut rep = LoadReport { tx, at: at.to_string(), ..Default::default() };
    let mut header = m.clone();
    header.items.clear();
    let mut want: Vec<(String, String, String)> = vec![("header".into(), serde_json::to_string(&header)?, hash_json(&header))];
    for it in &m.items {
        let it = strip_times(it);
        want.push((kind_of(&it).into(), serde_json::to_string(&it)?, hash_json(&it)));
    }
    let mut stmt = c.prepare("SELECT id, digest FROM statements WHERE module = ?1 AND retracted_at IS NULL ORDER BY id")?;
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
                c.execute("UPDATE statements SET retracted_at = ?1 WHERE id = ?2", params![at, id])?;
                rep.retracted += 1;
            }
        }
    }
    for (kind, body, d) in want {
        if let Some(n) = pool.get_mut(&d) {
            if *n > 0 {
                *n -= 1;
                c.execute("INSERT INTO statements(module, kind, body, digest, recorded_at, tx) VALUES (?1, ?2, ?3, ?4, ?5, ?6)", params![m.name, kind, body, d, at, tx])?;
                rep.added += 1;
            }
        }
    }
    Ok(rep)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::syntax::parse_module;

    fn count(st: &Store, sql: &str) -> i64 {
        st.conn.query_row(sql, [], |r| r.get(0)).unwrap()
    }

    #[test]
    fn failed_load_changes_nothing() {
        let mut st = Store::open(":memory:").unwrap();
        st.load_many(&[parse_module("module m\nfact p(1)\nfact p(2)\n").unwrap()], Some("2026-01-01T00:00:00Z")).unwrap();
        // make the second insert of the next load fail
        st.conn.execute_batch("CREATE TRIGGER boom BEFORE INSERT ON statements WHEN NEW.body LIKE '%999%' BEGIN SELECT RAISE(ABORT, 'boom'); END;").unwrap();
        let bad = parse_module("module m\nfact p(3)\nfact p(999)\n").unwrap();
        assert!(st.load_many(&[bad], Some("2026-02-01T00:00:00Z")).is_err());
        assert_eq!(count(&st, "SELECT count(*) FROM statements WHERE retracted_at IS NULL"), 3);
        assert_eq!(count(&st, "SELECT count(*) FROM statements"), 3);
        assert_eq!(count(&st, "SELECT count(*) FROM txs"), 1);
        let (prog, _) = st.snapshot(None).unwrap();
        assert_eq!(prog.modules[0].items.len(), 2);
    }

    #[test]
    fn back_dated_write_is_rejected() {
        let mut st = Store::open(":memory:").unwrap();
        st.load_many(&[parse_module("module m\nfact p(1)\n").unwrap()], Some("2026-03-01T00:00:00Z")).unwrap();
        assert!(st.retract(2, Some("2026-02-01T00:00:00Z")).is_err());
        assert_eq!(count(&st, "SELECT count(*) FROM txs"), 1);
    }
}

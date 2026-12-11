//! Module resolution: turns a Program into one flat knowledge base with qualified names.

use crate::ir::*;
use crate::syntax::atom_text;
use anyhow::Result;
use std::collections::{BTreeMap, BTreeSet, HashMap};

pub const DEFAULT_AUTHORITIES: [&str; 4] = ["llm_assumed", "team_rule", "corporate_policy", "statutory"];
pub const BUILTIN_TYPES: [&str; 6] = ["bool", "int", "str", "date", "money", "id"];

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct KFact {
    pub id: String,
    pub module: String,
    pub fact: Fact,
    pub level: u8,
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct KRule {
    pub id: String,
    pub module: String,
    pub rule: Rule,
    pub level: u8,
    /// generated from a bridge
    pub bridge: bool,
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct KConstraint {
    pub id: String,
    pub module: String,
    pub c: Constraint,
    pub level: u8,
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct KAssume {
    pub id: String,
    pub module: String,
    pub a: Assume,
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct KHole {
    pub name: String,
    pub module: String,
    pub decl: HoleDecl,
    pub ty: TypeKind,
}

#[derive(Clone, Debug)]
pub struct Sig {
    pub params: Vec<(String, String, TypeKind)>,
}

/// An action; its precondition is compiled as the rule `<id>.pre` deriving `__pre.<id>(params)`.
#[derive(Clone, Debug)]
pub struct KAction {
    pub id: String,
    pub module: String,
    pub a: Action,
    pub pre_pred: String,
}

pub const PRE_PREFIX: &str = "__pre.";

#[derive(Clone, Debug)]
pub struct Kb {
    pub authorities: Vec<String>,
    pub types: BTreeMap<String, TypeKind>,
    pub sigs: BTreeMap<String, Sig>,
    pub externals: BTreeMap<String, ExternalDecl>,
    pub facts: Vec<KFact>,
    pub rules: Vec<KRule>,
    pub constraints: Vec<KConstraint>,
    pub assumes: Vec<KAssume>,
    pub holes: BTreeMap<String, KHole>,
    pub queries: Vec<(String, Query)>,
    pub modules: Vec<(String, Option<String>)>,
    pub actions: Vec<KAction>,
    /// item id -> position in facts / assumes / rules
    pub index: HashMap<String, ItemIdx>,
}

#[derive(Clone, Copy, Debug)]
pub enum ItemIdx {
    Fact(usize),
    Assume(usize),
    Rule(usize),
}

impl Kb {
    pub fn top_level(&self) -> u8 {
        self.authorities.len() as u8
    }
    pub fn level(&self, name: &str) -> Result<u8> {
        self.authorities
            .iter()
            .position(|a| a == name)
            .map(|p| p as u8)
            .ok_or_else(|| tanyhow!("authority {name} is not defined ({})" / "権限 {name} は定義されていません（{}）", self.authorities.join(" < ")))
    }
    pub fn level_name(&self, l: u8) -> String {
        self.authorities.get(l as usize).cloned().unwrap_or_else(|| "fact".into())
    }
    /// Finds a hole by qualified name, or by its short name when unique.
    pub fn find_hole(&self, name: &str) -> Result<String> {
        let name = name.trim_start_matches('?');
        if self.holes.contains_key(name) {
            return Ok(name.to_string());
        }
        let hits: Vec<&String> = self.holes.keys().filter(|k| k.rsplit('.').next() == Some(name)).collect();
        match hits.len() {
            1 => Ok(hits[0].clone()),
            0 => tbail!("there is no hole ?{name}" / "?{name} という hole はありません"),
            _ => tbail!("?{name} exists in several modules; qualify it with the module name" / "?{name} は複数のモジュールにあります。モジュール名を付けてください"),
        }
    }
    /// Qualifies a goal written by a user: unqualified names resolve when exactly one module defines them.
    pub fn reindex(&mut self) {
        let mut index = HashMap::new();
        for (i, f) in self.facts.iter().enumerate() {
            index.insert(f.id.clone(), ItemIdx::Fact(i));
        }
        for (i, a) in self.assumes.iter().enumerate() {
            index.insert(a.id.clone(), ItemIdx::Assume(i));
        }
        for (i, r) in self.rules.iter().enumerate() {
            index.insert(r.id.clone(), ItemIdx::Rule(i));
        }
        self.index = index;
    }

    /// An action by qualified name or unique short name.
    pub fn find_action(&self, name: &str) -> Result<&KAction> {
        if let Some(a) = self.actions.iter().find(|a| a.id == name) {
            return Ok(a);
        }
        let hits: Vec<&KAction> = self.actions.iter().filter(|a| a.id.ends_with(&format!(".{name}"))).collect();
        match hits.len() {
            1 => Ok(hits[0]),
            0 => tbail!("there is no action {name} ({})" / "行動 {name} はありません（{}）", self.actions.iter().map(|a| a.id.as_str()).collect::<Vec<_>>().join(", ")),
            _ => tbail!("action {name} exists in several modules; qualify it with the module name" / "行動 {name} は複数のモジュールにあります。モジュール名を付けてください"),
        }
    }

    pub fn qualify_goal(&self, a: &Atom) -> Result<Atom> {
        let preds = self.defined_preds();
        let name = if preds.contains(&a.pred) {
            a.pred.clone()
        } else {
            let mut hits: Vec<&String> = preds.iter().filter(|p| p.ends_with(&format!(".{}", a.pred))).collect();
            if hits.is_empty() {
                // an alias such as sec.admin: match on the last name
                let last = a.pred.rsplit('.').next().unwrap_or(&a.pred);
                hits = preds.iter().filter(|p| p.ends_with(&format!(".{last}"))).collect();
            }
            match hits.len() {
                1 => hits[0].clone(),
                0 => tbail!("predicate {} is not in any module" / "述語 {} はどのモジュールにもありません", a.pred),
                _ => tbail!("predicate {} exists in several modules ({}); qualify it with the module name" / "述語 {} は複数のモジュールにあります（{}）。モジュール名を付けてください", a.pred, hits.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")),
            }
        };
        for t in &a.args {
            if matches!(t, Term::Hole { .. } | Term::Arith { .. }) {
                tbail!("goal arguments must be values or variables" / "ゴールの引数には値か変数だけを書いてください");
            }
        }
        Ok(Atom { pred: name, args: a.args.clone() })
    }
    pub fn defined_preds(&self) -> BTreeSet<String> {
        let mut s = self.defined_preds_all();
        s.retain(|p| !p.starts_with(PRE_PREFIX));
        s
    }
    fn defined_preds_all(&self) -> BTreeSet<String> {
        let mut s = BTreeSet::new();
        for f in &self.facts {
            s.insert(f.fact.atom.pred.clone());
        }
        for r in &self.rules {
            s.insert(r.rule.head.pred.clone());
        }
        for a in &self.assumes {
            s.insert(a.a.atom.pred.clone());
        }
        s.extend(self.externals.keys().cloned());
        s.extend(self.sigs.keys().cloned());
        s
    }
}

fn version_ok(have: &str, req: &str) -> bool {
    let parse = |s: &str| -> Vec<u64> { s.split('.').map(|x| x.trim().parse().unwrap_or(0)).collect() };
    let pad = |mut v: Vec<u64>| {
        v.resize(3, 0);
        v
    };
    let h = pad(parse(have));
    if let Some(r) = req.strip_prefix('^') {
        let r = pad(parse(r));
        return h[0] == r[0] && h >= r;
    }
    if let Some(r) = req.strip_prefix(">=") {
        return h >= pad(parse(r));
    }
    let r = req.strip_prefix('=').unwrap_or(req);
    h == pad(parse(r))
}

struct Ctx<'a> {
    module: &'a Module,
    by_name: &'a BTreeMap<String, &'a Module>,
}

impl<'a> Ctx<'a> {
    fn target_module(&self, prefix: &str) -> Option<&'a Module> {
        if prefix == self.module.name {
            return Some(self.module);
        }
        for im in &self.module.imports {
            if im.alias == prefix || im.module == prefix {
                return self.by_name.get(&im.module).copied();
            }
        }
        None
    }

    fn pred(&self, name: &str) -> Result<String> {
        match name.rsplit_once('.') {
            None => Ok(format!("{}.{}", self.module.name, name)),
            Some((prefix, base)) => {
                let m = self.target_module(prefix).ok_or_else(|| tanyhow!("module {}: {prefix} is not imported ({name})" / "モジュール {}: {prefix} は import されていません（{name}）", self.module.name))?;
                if m.name != self.module.name && !m.exports.iter().any(|e| e == base) {
                    tbail!("module {}: {} does not export {base}" / "モジュール {}: {} は {base} を export していません", self.module.name, m.name);
                }
                Ok(format!("{}.{}", m.name, base))
            }
        }
    }

    fn type_name(&self, name: &str) -> Result<String> {
        if BUILTIN_TYPES.contains(&name) {
            return Ok(name.to_string());
        }
        match name.rsplit_once('.') {
            None => Ok(format!("{}.{}", self.module.name, name)),
            Some((prefix, base)) => {
                let m = self.target_module(prefix).ok_or_else(|| tanyhow!("module {}: {prefix} in type {name} is not imported" / "モジュール {}: 型 {name} の {prefix} は import されていません", self.module.name))?;
                Ok(format!("{}.{}", m.name, base))
            }
        }
    }

    fn term(&self, t: &Term) -> Result<Term> {
        Ok(match t {
            Term::Hole { name } => {
                if name.contains('.') {
                    tbail!("a module can only use its own holes: ?{name}" / "hole は自分のモジュールのものだけ使えます: ?{name}");
                }
                Term::Hole { name: format!("{}.{}", self.module.name, name) }
            }
            Term::Arith { op, l, r } => Term::Arith { op: *op, l: Box::new(self.term(l)?), r: Box::new(self.term(r)?) },
            other => other.clone(),
        })
    }

    fn atom(&self, a: &Atom) -> Result<Atom> {
        Ok(Atom { pred: self.pred(&a.pred)?, args: a.args.iter().map(|t| self.term(t)).collect::<Result<_>>()? })
    }

    fn lit(&self, l: &Lit) -> Result<Lit> {
        Ok(match l {
            Lit::Atom { atom } => Lit::Atom { atom: self.atom(atom)? },
            Lit::Cmp { op, l, r } => Lit::Cmp { op: *op, l: self.term(l)?, r: self.term(r)? },
        })
    }

    fn lits(&self, v: &[Lit]) -> Result<Vec<Lit>> {
        v.iter().map(|l| self.lit(l)).collect()
    }
}

fn check_validity(m: &Meta, what: &str) -> Result<()> {
    if let Some(v) = &m.valid {
        if let (Some(f), Some(t)) = (&v.from, &v.to) {
            if f > t {
                tbail!("{what}: validity starts at {f}, after it ends at {t}" / "{what}: 有効期間の始まり {f} が終わり {t} より後です");
            }
        }
    }
    Ok(())
}

pub fn resolve(prog: &Program) -> Result<Kb> {
    let mut by_name: BTreeMap<String, &Module> = BTreeMap::new();
    for m in &prog.modules {
        if by_name.insert(m.name.clone(), m).is_some() {
            tbail!("module {} is defined twice" / "モジュール {} が 2 回定義されています", m.name);
        }
    }
    // authority order: every module that declares one must agree
    let mut authorities: Option<Vec<String>> = None;
    for m in &prog.modules {
        if m.authorities.is_empty() {
            continue;
        }
        match &authorities {
            None => authorities = Some(m.authorities.clone()),
            Some(a) if *a != m.authorities => tbail!("module {} orders authorities differently from other modules" / "モジュール {} の authority の順序が他のモジュールと違います", m.name),
            _ => {}
        }
    }
    let authorities = authorities.unwrap_or_else(|| DEFAULT_AUTHORITIES.iter().map(|s| s.to_string()).collect());
    let mut kb = Kb {
        authorities,
        types: BTreeMap::new(),
        sigs: BTreeMap::new(),
        externals: BTreeMap::new(),
        facts: vec![],
        rules: vec![],
        constraints: vec![],
        assumes: vec![],
        holes: BTreeMap::new(),
        queries: vec![],
        modules: prog.modules.iter().map(|m| (m.name.clone(), m.version.clone())).collect(),
        actions: vec![],
        index: HashMap::new(),
    };
    // imports and types first
    for m in &prog.modules {
        for im in &m.imports {
            let t = by_name.get(&im.module).ok_or_else(|| tanyhow!("module {}: imported module {} is not loaded" / "モジュール {}: import する {} が読み込まれていません", m.name, im.module))?;
            if let Some(req) = &im.version {
                let have = t.version.clone().unwrap_or_else(|| "0.0.0".into());
                if !version_ok(&have, req) {
                    tbail!("module {}: requires {} {req}, but {have} is loaded" / "モジュール {}: {} {req} が必要ですが、読み込まれたのは {have} です", m.name, im.module);
                }
            }
        }
        for it in &m.items {
            if let Item::Type(t) = it {
                let q = format!("{}.{}", m.name, t.name);
                if kb.types.insert(q.clone(), t.def.clone()).is_some() {
                    tbail!("type {q} is defined twice" / "型 {q} が 2 回定義されています");
                }
            }
        }
    }
    let lookup_type = |kb: &Kb, q: &str| -> Result<TypeKind> {
        Ok(match q {
            "bool" => TypeKind::Bool,
            "int" => TypeKind::Int { min: None, max: None },
            "money" => TypeKind::Money { min: None, max: None },
            "str" => TypeKind::Str,
            "id" => TypeKind::Id,
            "date" => TypeKind::Date,
            _ => kb.types.get(q).cloned().ok_or_else(|| tanyhow!("type {q} is not defined" / "型 {q} は定義されていません"))?,
        })
    };
    let mut rule_ids = BTreeSet::new();
    let mut fact_ids: BTreeMap<String, usize> = BTreeMap::new();
    for m in &prog.modules {
        let cx = Ctx { module: m, by_name: &by_name };
        for it in &m.items {
            match it {
                Item::Type(_) => {}
                Item::Pred(p) => {
                    let q = cx.pred(&p.name)?;
                    let mut params = vec![];
                    for pa in &p.params {
                        let tn = cx.type_name(&pa.ty)?;
                        params.push((pa.name.clone(), tn.clone(), lookup_type(&kb, &tn)?));
                    }
                    if kb.sigs.insert(q.clone(), Sig { params }).is_some() {
                        tbail!("predicate {q} is declared twice" / "述語 {q} の宣言が 2 回あります");
                    }
                }
                Item::External(e) => {
                    let q = cx.pred(&e.name)?;
                    let mut params = vec![];
                    for pa in &e.params {
                        let tn = cx.type_name(&pa.ty)?;
                        params.push((pa.name.clone(), tn.clone(), lookup_type(&kb, &tn)?));
                    }
                    kb.sigs.insert(q.clone(), Sig { params });
                    let mut e2 = e.clone();
                    e2.name = q.clone();
                    kb.externals.insert(q, e2);
                }
                Item::Fact(f) => {
                    check_validity(&f.meta, "fact")?;
                    let atom = cx.atom(&f.atom)?;
                    for t in &atom.args {
                        if !matches!(t, Term::Const { .. }) {
                            tbail!("fact {}: arguments must be values" / "fact {} の引数は値だけにしてください", atom_text(&atom));
                        }
                    }
                    let level = match &f.authority {
                        Some(a) => kb.level(a)?,
                        None => kb.top_level(),
                    };
                    let base = format!("fact:{}", atom_text(&atom));
                    let n = fact_ids.entry(base.clone()).or_insert(0);
                    *n += 1;
                    let id = if *n == 1 { base } else { format!("{base}#{n}") };
                    kb.facts.push(KFact { id, module: m.name.clone(), fact: Fact { atom, authority: f.authority.clone(), meta: f.meta.clone() }, level });
                }
                Item::Rule(r) => {
                    check_validity(&r.meta, &format!("rule {}", r.id))?;
                    let id = format!("{}.{}", m.name, r.id);
                    if !rule_ids.insert(id.clone()) {
                        tbail!("duplicate rule ID {id}" / "ルール ID {id} が重複しています");
                    }
                    let level = kb.level(&r.authority)?;
                    let rule = Rule {
                        id: id.clone(),
                        sealed: r.sealed,
                        authority: r.authority.clone(),
                        priority: r.priority,
                        head: cx.atom(&r.head)?,
                        when: cx.lits(&r.when)?,
                        unless: r.unless.iter().map(|u| cx.lits(u)).collect::<Result<_>>()?,
                        meta: r.meta.clone(),
                    };
                    kb.rules.push(KRule { id, module: m.name.clone(), rule, level, bridge: false });
                }
                Item::Constraint(c) => {
                    check_validity(&c.meta, &format!("constraint {}", c.id))?;
                    let id = format!("{}.{}", m.name, c.id);
                    if !rule_ids.insert(id.clone()) {
                        tbail!("duplicate ID {id}" / "ID {id} が重複しています");
                    }
                    let level = match &c.authority {
                        Some(a) => kb.level(a)?,
                        None => kb.level("team_rule").unwrap_or(0),
                    };
                    let check = match &c.check {
                        Check::Forbid { body } => Check::Forbid { body: cx.lits(body)? },
                        Check::Require { atom, for_each } => Check::Require { atom: cx.atom(atom)?, for_each: cx.lits(for_each)? },
                    };
                    let mut c2 = c.clone();
                    c2.id = id.clone();
                    c2.check = check;
                    kb.constraints.push(KConstraint { id, module: m.name.clone(), c: c2, level });
                }
                Item::Assume(a) => {
                    check_validity(&a.meta, "assume")?;
                    let atom = cx.atom(&a.atom)?;
                    for t in &atom.args {
                        if !matches!(t, Term::Const { .. }) {
                            tbail!("assume {}: arguments must be values" / "assume {} の引数は値だけにしてください", atom_text(&atom));
                        }
                    }
                    let id = match &a.id {
                        Some(i) => format!("{}.{}", m.name, i),
                        None => format!("assume:{}", atom_text(&atom)),
                    };
                    if kb.assumes.iter().any(|x| x.id == id) {
                        tbail!("duplicate assume {id}" / "assume {id} が重複しています");
                    }
                    let mut a2 = a.clone();
                    a2.atom = atom;
                    kb.assumes.push(KAssume { id, module: m.name.clone(), a: a2 });
                }
                Item::Hole(h) => {
                    let q = format!("{}.{}", m.name, h.name);
                    let tn = cx.type_name(&h.ty)?;
                    let ty = lookup_type(&kb, &tn)?;
                    let mut d = h.clone();
                    d.ty = tn;
                    if kb.holes.insert(q.clone(), KHole { name: q.clone(), module: m.name.clone(), decl: d, ty }).is_some() {
                        tbail!("hole ?{q} is declared twice" / "hole ?{q} が 2 回宣言されています");
                    }
                }
                Item::Bridge(b) => {
                    let l = cx.atom(&b.left)?;
                    let r = cx.atom(&b.right)?;
                    let top = kb.authorities.last().cloned().unwrap_or_default();
                    let level = kb.authorities.len().saturating_sub(1) as u8;
                    let n = kb.rules.iter().filter(|r| r.bridge).count() / 2 + 1;
                    for (dir, head, body) in [("l2r", r.clone(), l.clone()), ("r2l", l.clone(), r.clone())] {
                        let id = format!("{}.bridge{}_{}", m.name, n, dir);
                        let rule = Rule { id: id.clone(), sealed: false, authority: top.clone(), priority: 0, head, when: vec![Lit::Atom { atom: body }], unless: vec![], meta: Meta::default() };
                        kb.rules.push(KRule { id, module: m.name.clone(), rule, level, bridge: true });
                    }
                }
                Item::Action(a) => {
                    check_validity(&a.meta, &format!("action {}", a.name))?;
                    let id = format!("{}.{}", m.name, a.name);
                    if !rule_ids.insert(id.clone()) {
                        tbail!("duplicate ID {id}" / "ID {id} が重複しています");
                    }
                    let mut q = a.clone();
                    q.pre = cx.lits(&a.pre)?;
                    q.unless = a.unless.iter().map(|u| cx.lits(u)).collect::<Result<_>>()?;
                    q.add = a.add.iter().map(|x| cx.atom(x)).collect::<Result<_>>()?;
                    q.del = a.del.iter().map(|x| cx.atom(x)).collect::<Result<_>>()?;
                    for x in q.add.iter().chain(&q.del) {
                        let mut vs = vec![];
                        x.args.iter().for_each(|t| term_vars(t, &mut vs));
                        if let Some(v) = vs.iter().find(|v| !a.params.contains(v)) {
                            tbail!("action {id}: {}: variable {v} is not a parameter (add / del may only use parameters)" / "action {id}: {} の変数 {v} は引数にありません（add / del の変数は引数だけにしてください）", atom_text(x));
                        }
                        if x.args.iter().any(|t| matches!(t, Term::Hole { .. } | Term::Arith { .. })) {
                            tbail!("action {id}: {} may only contain values or parameters" / "action {id}: {} には値か引数だけを書いてください", atom_text(x));
                        }
                    }
                    kb.level(a.authority.as_deref().unwrap_or("team_rule"))?;
                    let pre_pred = format!("{PRE_PREFIX}{id}");
                    let top = kb.authorities.last().cloned().unwrap_or_default();
                    let level = kb.authorities.len().saturating_sub(1) as u8;
                    let head = Atom { pred: pre_pred.clone(), args: a.params.iter().map(|p| Term::Var { name: p.clone() }).collect() };
                    let rid = format!("{id}.pre");
                    let rule = Rule { id: rid.clone(), sealed: false, authority: top, priority: 0, head, when: q.pre.clone(), unless: q.unless.clone(), meta: a.meta.clone() };
                    kb.rules.push(KRule { id: rid, module: m.name.clone(), rule, level, bridge: false });
                    kb.actions.push(KAction { id, module: m.name.clone(), a: q, pre_pred });
                }
                Item::Query(q) => {
                    let mut q2 = q.clone();
                    if let Some(t) = &q.target {
                        q2.target = Some(cx.atom(t)?);
                    }
                    kb.queries.push((m.name.clone(), q2));
                }
            }
        }
    }
    // holes used must be declared
    let mut used = vec![];
    for r in &kb.rules {
        for l in r.rule.when.iter().chain(r.rule.unless.iter().flatten()) {
            lit_holes(l, &mut used);
        }
    }
    for c in &kb.constraints {
        match &c.c.check {
            Check::Forbid { body } => body.iter().for_each(|l| lit_holes(l, &mut used)),
            Check::Require { for_each, .. } => for_each.iter().for_each(|l| lit_holes(l, &mut used)),
        }
    }
    for h in used {
        if !kb.holes.contains_key(&h) {
            tbail!("?{h} is not declared as a hole" / "?{h} は hole として宣言されていません");
        }
    }
    kb.reindex();
    Ok(kb)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn versions() {
        assert!(version_ok("1.2.3", "^1.0"));
        assert!(!version_ok("2.0.0", "^1.0"));
        assert!(version_ok("1.0.0", ">=0.9"));
        assert!(version_ok("1.0.0", "1.0.0"));
    }
}

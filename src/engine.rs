//! Native Datalog kernel: stratified negation (`unless`), three-valued holes,
//! authority-restricted copies for sealed rules, semi-naive evaluation and proofs.

use crate::lang::ls;
use crate::contract::Code;
use crate::ext::Ext;
use crate::ir::*;
use crate::kb::*;
use crate::syntax::value_text;
use crate::util::{format_date, parse_date};
use anyhow::Result;
use serde::Serialize;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Arc, RwLock};
use std::time::Instant;
use schemars::JsonSchema;

pub type PredId = u32;
pub type HoleId = u32;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
pub enum V {
    Int(i64),
    Str(u32),
    Bool(bool),
    Date(i32),
}

#[derive(Default)]
struct SymInner {
    map: HashMap<String, u32>,
    strs: Vec<String>,
}

#[derive(Default)]
pub struct Syms {
    inner: RwLock<SymInner>,
}

/// Ids from here up stand for strings outside the symbol table ("some other value"),
/// so the shared table never grows with solver witnesses.
pub const OTHER_BASE: u32 = u32::MAX - (1 << 20);

impl Syms {
    pub fn other(k: u32) -> u32 {
        u32::MAX - k.min(1 << 20)
    }
    pub fn intern(&self, s: &str) -> u32 {
        if let Some(&i) = self.inner.read().unwrap().map.get(s) {
            return i;
        }
        let mut w = self.inner.write().unwrap();
        if let Some(&i) = w.map.get(s) {
            return i;
        }
        let i = w.strs.len() as u32;
        w.strs.push(s.to_string());
        w.map.insert(s.to_string(), i);
        i
    }
    pub fn len(&self) -> usize {
        self.inner.read().unwrap().strs.len()
    }
    pub fn str(&self, i: u32) -> String {
        match self.inner.read().unwrap().strs.get(i as usize) {
            Some(s) => s.clone(),
            None if i > OTHER_BASE => l!("(other value {})" / "（他の値 {}）", u32::MAX - i),
            None => l!("(unknown symbol {i})" / "（不明な記号 {i}）"),
        }
    }
    pub fn to_v(&self, v: &Value) -> Result<V> {
        Ok(match v {
            Value::Int(i) => V::Int(*i),
            Value::Str(s) => V::Str(self.intern(s)),
            Value::Bool(b) => V::Bool(*b),
            Value::Date(d) => V::Date(parse_date(d)?),
        })
    }
    pub fn value(&self, v: V) -> Value {
        match v {
            V::Int(i) => Value::Int(i),
            V::Str(s) => Value::Str(self.str(s)),
            V::Bool(b) => Value::Bool(b),
            V::Date(d) => Value::Date(format_date(d)),
        }
    }
    pub fn show(&self, v: V) -> String {
        value_text(&self.value(v))
    }
    fn cmp_str(&self, a: u32, b: u32) -> std::cmp::Ordering {
        let g = self.inner.read().unwrap();
        match (g.strs.get(a as usize), g.strs.get(b as usize)) {
            (Some(x), Some(y)) => x.cmp(y),
            _ => a.cmp(&b),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum CTerm {
    Var(u16),
    Const(V),
    Hole(HoleId),
    Arith(ArithOp, Box<CTerm>, Box<CTerm>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct CAtom {
    pub pred: PredId,
    pub args: Vec<CTerm>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum CLit {
    Pos(CAtom),
    Neg(CAtom),
    Cmp(CmpOp, CTerm, CTerm),
    Bind(u16, CTerm),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Origin {
    Rule(usize),
    /// helper predicate for a multi-literal `unless` clause of a rule (kb rule index, clause)
    Unless(usize, usize),
    /// violation detector of a constraint (kb constraint index)
    Viol(usize),
    /// helper of a constraint's require clause
    ViolUnless(usize),
}

#[derive(Clone, Debug)]
pub struct CRule {
    pub id: String,
    pub origin: Origin,
    pub head: CAtom,
    pub body: Vec<CLit>,
    pub var_names: Vec<String>,
    pub level: u8,
    pub sealed: bool,
    /// authority-restricted or assumption-free copy of another rule
    pub copy: bool,
    /// item id used to switch the rule off (diagnose)
    pub item: Option<String>,
    /// index masks for each body literal (0 for non-Pos)
    pub masks: Vec<u64>,
}

#[derive(Clone, Debug)]
pub struct PredInfo {
    pub name: String,
    /// user-facing name (copies and helpers map back to their source)
    pub display: String,
    pub arity: usize,
    pub external: bool,
}

#[derive(Clone, Debug)]
pub enum BaseOrigin {
    Fact(usize),
    Assume(usize),
}

#[derive(Clone, Debug)]
pub struct Base {
    pub pred: PredId,
    pub tuple: Box<[V]>,
    pub origin: BaseOrigin,
    pub item: String,
    pub level: u8,
    pub unconfirmed: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum CopyKind {
    Level(u8),
    Free,
}

pub struct Compiled {
    pub syms: Arc<Syms>,
    pub preds: Vec<PredInfo>,
    pub pred_ids: HashMap<String, PredId>,
    pub holes: Vec<String>,
    pub hole_ids: HashMap<String, HoleId>,
    pub hole_types: Vec<TypeKind>,
    pub rules: Vec<CRule>,
    pub base: Vec<Base>,
    /// SCCs in evaluation order: (rule indices, preds)
    pub strata: Vec<(Vec<usize>, Vec<PredId>)>,
    pub stratified: bool,
    pub nonstrat: Vec<String>,
    /// constraint index -> violation predicate and its variable names
    pub viol: BTreeMap<usize, (PredId, Vec<String>)>,
    /// predicate -> copy derived without unconfirmed assumptions
    pub free: HashMap<PredId, PredId>,
    pub excluded_by_time: Vec<String>,
    pub holes_used: BTreeSet<HoleId>,
    copies: HashMap<(PredId, CopyKind), PredId>,
    pub unless_text: HashMap<PredId, (usize, Vec<Lit>, Vec<String>)>,
}

pub struct CompileOpts {
    pub valid_at: i32,
    /// qualified predicate names the query needs; None = everything
    pub targets: Option<Vec<String>>,
    pub with_constraints: bool,
}

fn in_valid(m: &Meta, day: i32) -> Result<bool> {
    if let Some(v) = &m.valid {
        if let Some(f) = &v.from {
            if day < parse_date(f)? {
                return Ok(false);
            }
        }
        if let Some(t) = &v.to {
            if day > parse_date(t)? {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

struct VarMap {
    names: Vec<String>,
}

impl VarMap {
    fn get(&mut self, n: &str) -> u16 {
        if let Some(p) = self.names.iter().position(|x| x == n) {
            return p as u16;
        }
        self.names.push(n.to_string());
        (self.names.len() - 1) as u16
    }
}

enum Pending {
    Cmp(CmpOp, Term, Term),
    Neg(Atom),
}

fn term_var_set(t: &Term) -> Vec<String> {
    let mut v = vec![];
    term_vars(t, &mut v);
    v
}

impl Compiled {
    fn pred(&mut self, name: &str, arity: usize) -> Result<PredId> {
        if let Some(&p) = self.pred_ids.get(name) {
            let have = self.preds[p as usize].arity;
            if have != arity {
                bail_code!(Code::InvalidKb, "predicate {name} has inconsistent arity ({have} and {arity})" / "述語 {name} の引数の数が合いません（{have} と {arity}）");
            }
            return Ok(p);
        }
        let id = self.preds.len() as PredId;
        self.preds.push(PredInfo { name: name.to_string(), display: name.to_string(), arity, external: false });
        self.pred_ids.insert(name.to_string(), id);
        Ok(id)
    }

    fn cterm(&mut self, t: &Term, vm: &mut VarMap) -> Result<CTerm> {
        Ok(match t {
            Term::Var { name } => CTerm::Var(vm.get(name)),
            Term::Const { value } => CTerm::Const(self.syms.to_v(value)?),
            Term::Hole { name } => {
                let h = *self.hole_ids.get(name).ok_or_else(|| err_code!(Code::InvalidKb, "?{name} is not declared" / "?{name} は宣言されていません"))?;
                self.holes_used.insert(h);
                CTerm::Hole(h)
            }
            Term::Arith { op, l, r } => CTerm::Arith(*op, Box::new(self.cterm(l, vm)?), Box::new(self.cterm(r, vm)?)),
        })
    }

    fn catom(&mut self, a: &Atom, vm: &mut VarMap) -> Result<CAtom> {
        let pred = self.pred(&a.pred, a.args.len())?;
        let mut args = vec![];
        for t in &a.args {
            let mut hs = vec![];
            term_holes(t, &mut hs);
            if !hs.is_empty() {
                bail_code!(Code::InvalidKb, "a hole can only be used inside a comparison ({})" / "hole は比較の中だけで使えます（{}）", a.pred);
            }
            args.push(self.cterm(t, vm)?);
        }
        Ok(CAtom { pred, args })
    }

    /// Orders a body: positive atoms as written, other literals as soon as their variables are bound.
    fn order_body(&mut self, pos: &[Atom], mut pending: Vec<Pending>, vm: &mut VarMap, what: &str) -> Result<(Vec<CLit>, HashSet<String>)> {
        let mut out = vec![];
        let mut bound: HashSet<String> = HashSet::new();
        let flush = |me: &mut Compiled, pending: &mut Vec<Pending>, bound: &mut HashSet<String>, out: &mut Vec<CLit>, vm: &mut VarMap| -> Result<()> {
            loop {
                let mut hit = None;
                for (i, p) in pending.iter().enumerate() {
                    match p {
                        Pending::Neg(a) => {
                            let mut vs = vec![];
                            a.args.iter().for_each(|t| term_vars(t, &mut vs));
                            if vs.iter().all(|v| bound.contains(v)) {
                                hit = Some(i);
                                break;
                            }
                        }
                        Pending::Cmp(op, l, r) => {
                            let (lv, rv) = (term_var_set(l), term_var_set(r));
                            if lv.iter().chain(rv.iter()).all(|v| bound.contains(v)) {
                                hit = Some(i);
                                break;
                            }
                            if *op == CmpOp::Eq {
                                let mut hs = vec![];
                                term_holes(l, &mut hs);
                                term_holes(r, &mut hs);
                                let single = |t: &Term, other: &[String]| matches!(t, Term::Var{name} if !bound.contains(name)) && other.iter().all(|v| bound.contains(v));
                                if hs.is_empty() && (single(l, &rv) || single(r, &lv)) {
                                    hit = Some(i);
                                    break;
                                }
                            }
                        }
                    }
                }
                let Some(i) = hit else { break };
                match pending.remove(i) {
                    Pending::Neg(a) => {
                        let ca = me.catom(&a, vm)?;
                        out.push(CLit::Neg(ca));
                    }
                    Pending::Cmp(op, l, r) => {
                        let (lv, rv) = (term_var_set(&l), term_var_set(&r));
                        if lv.iter().chain(rv.iter()).all(|v| bound.contains(v)) {
                            let (a, b) = (me.cterm(&l, vm)?, me.cterm(&r, vm)?);
                            out.push(CLit::Cmp(op, a, b));
                        } else if let (Term::Var { name }, true) = (&l, rv.iter().all(|v| bound.contains(v))) {
                            let t = me.cterm(&r, vm)?;
                            out.push(CLit::Bind(vm.get(name), t));
                            bound.insert(name.clone());
                        } else if let Term::Var { name } = &r {
                            let t = me.cterm(&l, vm)?;
                            out.push(CLit::Bind(vm.get(name), t));
                            bound.insert(name.clone());
                        }
                    }
                }
            }
            Ok(())
        };
        flush(self, &mut pending, &mut bound, &mut out, vm)?;
        for a in pos {
            let ca = self.catom(a, vm)?;
            out.push(CLit::Pos(ca));
            a.args.iter().for_each(|t| {
                if let Term::Var { name } = t {
                    bound.insert(name.clone());
                }
            });
            flush(self, &mut pending, &mut bound, &mut out, vm)?;
        }
        if let Some(p) = pending.first() {
            let vs: Vec<String> = match p {
                Pending::Neg(a) => {
                    let mut v = vec![];
                    a.args.iter().for_each(|t| term_vars(t, &mut v));
                    v
                }
                Pending::Cmp(_, l, r) => {
                    let mut v = term_var_set(l);
                    v.extend(term_var_set(r));
                    v
                }
            };
            let free: Vec<String> = vs.into_iter().filter(|v| !bound.contains(v)).collect();
            bail_code!(Code::InvalidKb, "{what}: variable {} is not bound by the conditions (unsafe rule)" / "{what}: 変数 {} の値が条件から決まりません（安全でないルール）", free.join(", "));
        }
        Ok((out, bound))
    }

    #[allow(clippy::too_many_arguments)]
    fn add_rule(&mut self, id: &str, head: &Atom, when: &[Lit], unless: &[Vec<Lit>], level: u8, sealed: bool, origin: Origin, item: Option<String>, kb_idx: usize) -> Result<()> {
        let mut pos = vec![];
        let mut pending = vec![];
        let mut when_vars = vec![];
        for l in when {
            lit_vars(l, &mut when_vars);
            match l {
                Lit::Atom { atom } => pos.push(atom.clone()),
                Lit::Cmp { op, l, r } => pending.push(Pending::Cmp(*op, l.clone(), r.clone())),
            }
        }
        for (k, clause) in unless.iter().enumerate() {
            let mut cv = vec![];
            clause.iter().for_each(|l| lit_vars(l, &mut cv));
            let local = cv.iter().any(|v| !when_vars.contains(v));
            if clause.len() == 1 && !local {
                match &clause[0] {
                    Lit::Atom { atom } => pending.push(Pending::Neg(atom.clone())),
                    Lit::Cmp { op, l, r } => pending.push(Pending::Cmp(op.negate(), l.clone(), r.clone())),
                }
                continue;
            }
            // helper: __unless.<id>.<k>(shared) when <hole-free when literals>, <clause>
            let shared: Vec<String> = cv.iter().filter(|v| when_vars.contains(v)).cloned().collect();
            let name = format!("__unless.{id}.{k}");
            let haux = Atom { pred: name.clone(), args: shared.iter().map(|n| Term::Var { name: n.clone() }).collect() };
            let mut body: Vec<Lit> = when
                .iter()
                .filter(|l| {
                    let mut hs = vec![];
                    lit_holes(l, &mut hs);
                    hs.is_empty()
                })
                .cloned()
                .collect();
            body.extend(clause.iter().cloned());
            let o = match origin {
                Origin::Viol(ci) => Origin::ViolUnless(ci),
                _ => Origin::Unless(kb_idx, k),
            };
            self.add_rule(&format!("{id}#unless{k}"), &haux, &body, &[], level, false, o, item.clone(), kb_idx)?;
            let pid = self.pred_ids[&name];
            self.preds[pid as usize].display = l!("unless condition of {id}" / "{id} の unless 条件");
            self.unless_text.insert(pid, (kb_idx, clause.clone(), shared.clone()));
            pending.push(Pending::Neg(haux));
        }
        let mut vm = VarMap { names: vec![] };
        let (body, bound) = self.order_body(&pos, pending, &mut vm, id)?;
        let mut hv = vec![];
        head.args.iter().for_each(|t| term_vars(t, &mut hv));
        if let Some(v) = hv.iter().find(|v| !bound.contains(*v)) {
            bail_code!(Code::InvalidKb, "{id}: head variable {v} is not bound by the conditions (unsafe rule)" / "{id}: 結論の変数 {v} が条件で決まりません（安全でないルール）");
        }
        let h = self.catom(head, &mut vm)?;
        if self.preds[h.pred as usize].external {
            bail_code!(Code::InvalidKb, "{id}: external predicate {} cannot be a rule head" / "{id}: external 述語 {} は結論にできません", head.pred);
        }
        self.rules.push(CRule { id: id.to_string(), origin, head: h, body, var_names: vm.names, level, sealed, copy: false, item, masks: vec![] });
        Ok(())
    }

    fn copy(&mut self, pred: PredId, kind: CopyKind) -> PredId {
        if self.preds[pred as usize].external {
            return pred;
        }
        if let Some(&p) = self.copies.get(&(pred, kind)) {
            return p;
        }
        let tag = match kind {
            CopyKind::Level(l) => format!("@L{l}"),
            CopyKind::Free => "@free".to_string(),
        };
        let info = self.preds[pred as usize].clone();
        let nid = self.preds.len() as PredId;
        self.preds.push(PredInfo { name: format!("{}{tag}", info.name), display: info.display.clone(), arity: info.arity, external: false });
        self.pred_ids.insert(format!("{}{tag}", info.name), nid);
        self.copies.insert((pred, kind), nid);
        if let Some(u) = self.unless_text.get(&pred).cloned() {
            self.unless_text.insert(nid, u);
        }
        let n_base = self.base.len();
        for i in 0..n_base {
            let b = &self.base[i];
            if b.pred != pred {
                continue;
            }
            let ok = match kind {
                CopyKind::Level(l) => b.level >= l,
                CopyKind::Free => !b.unconfirmed,
            };
            if ok {
                let mut nb = b.clone();
                nb.pred = nid;
                self.base.push(nb);
            }
        }
        let n_rules = self.rules.len();
        for i in 0..n_rules {
            if self.rules[i].head.pred != pred || self.rules[i].copy {
                continue;
            }
            let ok = match kind {
                CopyKind::Level(l) => self.rules[i].level >= l,
                CopyKind::Free => true,
            };
            if !ok {
                continue;
            }
            let mut r = self.rules[i].clone();
            r.head.pred = nid;
            r.copy = true;
            for lit in r.body.iter_mut() {
                match lit {
                    CLit::Pos(a) => a.pred = self.copy(a.pred, kind),
                    // the assumption-free world also decides what is absent
                    CLit::Neg(a) if kind == CopyKind::Free => a.pred = self.copy(a.pred, kind),
                    _ => {}
                }
            }
            self.rules.push(r);
        }
        nid
    }

    pub fn display_pred(&self, p: PredId) -> &str {
        &self.preds[p as usize].display
    }

    pub fn atom_text(&self, p: PredId, t: &[V]) -> String {
        let name = self.display_pred(p);
        if t.is_empty() {
            return name.to_string();
        }
        format!("{}({})", name, t.iter().map(|v| self.syms.show(*v)).collect::<Vec<_>>().join(", "))
    }

    pub fn hole_short(&self, h: HoleId) -> String {
        let n = &self.holes[h as usize];
        let short = n.rsplit('.').next().unwrap();
        let unique = self.holes.iter().filter(|x| x.rsplit('.').next() == Some(short)).count() == 1;
        format!("?{}", if unique { short } else { n })
    }
}

pub fn compile(kb: &Kb, opts: &CompileOpts, syms: Arc<Syms>) -> Result<Compiled> {
    let mut c = Compiled {
        syms,
        preds: vec![],
        pred_ids: HashMap::new(),
        holes: vec![],
        hole_ids: HashMap::new(),
        hole_types: vec![],
        rules: vec![],
        base: vec![],
        strata: vec![],
        stratified: true,
        nonstrat: vec![],
        viol: BTreeMap::new(),
        free: HashMap::new(),
        excluded_by_time: vec![],
        holes_used: BTreeSet::new(),
        copies: HashMap::new(),
        unless_text: HashMap::new(),
    };
    for (name, h) in &kb.holes {
        c.hole_ids.insert(name.clone(), c.holes.len() as HoleId);
        c.holes.push(name.clone());
        c.hole_types.push(h.ty.clone());
        if let TypeKind::Enum { values } = &h.ty {
            values.iter().for_each(|v| {
                c.syms.intern(v);
            });
        }
    }
    for (name, _) in &kb.externals {
        let arity = kb.sigs.get(name).map(|s| s.params.len()).unwrap_or(0);
        let p = c.pred(name, arity)?;
        c.preds[p as usize].external = true;
    }
    let top = kb.top_level();
    for (i, f) in kb.facts.iter().enumerate() {
        if !in_valid(&f.fact.meta, opts.valid_at)? {
            c.excluded_by_time.push(f.id.clone());
            continue;
        }
        let p = c.pred(&f.fact.atom.pred, f.fact.atom.args.len())?;
        if c.preds[p as usize].external {
            bail_code!(Code::InvalidKb, "external predicate {} cannot have facts" / "external 述語 {} に fact は書けません", f.fact.atom.pred);
        }
        let tuple = f.fact.atom.args.iter().map(|t| match t {
            Term::Const { value } => c.syms.to_v(value),
            _ => Err(err_code!(Code::InvalidKb, "fact arguments must be values" / "fact の引数は値だけです")),
        });
        let tuple: Vec<V> = tuple.collect::<Result<_>>()?;
        c.base.push(Base { pred: p, tuple: tuple.into(), origin: BaseOrigin::Fact(i), item: f.id.clone(), level: f.level, unconfirmed: false });
    }
    for (i, a) in kb.assumes.iter().enumerate() {
        if !in_valid(&a.a.meta, opts.valid_at)? {
            c.excluded_by_time.push(a.id.clone());
            continue;
        }
        let p = c.pred(&a.a.atom.pred, a.a.atom.args.len())?;
        let tuple: Vec<V> = a
            .a
            .atom
            .args
            .iter()
            .map(|t| match t {
                Term::Const { value } => c.syms.to_v(value),
                _ => Err(err_code!(Code::InvalidKb, "assume arguments must be values" / "assume の引数は値だけです")),
            })
            .collect::<Result<_>>()?;
        let level = if a.a.confirmed { top } else { 0 };
        c.base.push(Base { pred: p, tuple: tuple.into(), origin: BaseOrigin::Assume(i), item: a.id.clone(), level, unconfirmed: !a.a.confirmed });
    }
    for (i, r) in kb.rules.iter().enumerate() {
        if !in_valid(&r.rule.meta, opts.valid_at)? {
            c.excluded_by_time.push(r.id.clone());
            continue;
        }
        let item = if r.bridge { None } else { Some(r.id.clone()) };
        c.add_rule(&r.id, &r.rule.head, &r.rule.when, &r.rule.unless, r.level, r.rule.sealed, Origin::Rule(i), item, i)?;
    }
    for (ci, k) in kb.constraints.iter().enumerate() {
        if !in_valid(&k.c.meta, opts.valid_at)? {
            c.excluded_by_time.push(k.id.clone());
            continue;
        }
        let name = format!("__viol.{}", k.id);
        let (vars, when, unless) = match &k.c.check {
            Check::Forbid { body } => {
                let mut vs = vec![];
                body.iter().for_each(|l| lit_vars(l, &mut vs));
                (vs, body.clone(), vec![])
            }
            Check::Require { atom, for_each } => {
                let mut vs = vec![];
                for_each.iter().for_each(|l| lit_vars(l, &mut vs));
                (vs, for_each.clone(), vec![vec![Lit::Atom { atom: atom.clone() }]])
            }
        };
        let vars: Vec<String> = vars.into_iter().filter(|v| !v.starts_with("_G")).collect();
        let head = Atom { pred: name.clone(), args: vars.iter().map(|n| Term::Var { name: n.clone() }).collect() };
        c.add_rule(&k.id, &head, &when, &unless, k.level, false, Origin::Viol(ci), None, ci)?;
        let pid = c.pred_ids[&name];
        c.preds[pid as usize].display = l!("violation {}" / "違反 {}", k.id);
        c.viol.insert(ci, (pid, vars));
    }
    // sealed rules: an `unless` only counts what can be derived at or above the rule's authority
    for i in 0..c.rules.len() {
        if !c.rules[i].sealed {
            continue;
        }
        let level = c.rules[i].level;
        for j in 0..c.rules[i].body.len() {
            if let CLit::Neg(a) = &c.rules[i].body[j] {
                let np = c.copy(a.pred, CopyKind::Level(level));
                if let CLit::Neg(a) = &mut c.rules[i].body[j] {
                    a.pred = np;
                }
            }
        }
    }
    // targets
    let mut targets: Vec<PredId> = match &opts.targets {
        Some(t) => t.iter().filter_map(|n| c.pred_ids.get(n).copied()).collect(),
        None => (0..c.preds.len() as PredId).collect(),
    };
    if opts.with_constraints || opts.targets.is_none() {
        targets.extend(c.viol.values().map(|v| v.0));
    }
    if c.base.iter().any(|b| b.unconfirmed) {
        let wanted: Vec<PredId> = match &opts.targets {
            Some(_) => targets.clone(),
            None => c.viol.values().map(|v| v.0).collect(),
        };
        for p in wanted {
            if !c.preds[p as usize].external {
                let f = c.copy(p, CopyKind::Free);
                c.free.insert(p, f);
                targets.push(f);
            }
        }
    }
    // relevance slicing
    let mut by_head: HashMap<PredId, Vec<usize>> = HashMap::new();
    for (i, r) in c.rules.iter().enumerate() {
        by_head.entry(r.head.pred).or_default().push(i);
    }
    let mut reach: HashSet<PredId> = HashSet::new();
    let mut work = targets.clone();
    while let Some(p) = work.pop() {
        if !reach.insert(p) {
            continue;
        }
        for &ri in by_head.get(&p).map(|v| v.as_slice()).unwrap_or(&[]) {
            for l in &c.rules[ri].body {
                if let CLit::Pos(a) | CLit::Neg(a) = l {
                    work.push(a.pred);
                }
            }
        }
    }
    c.rules.retain(|r| reach.contains(&r.head.pred));
    c.base.retain(|b| reach.contains(&b.pred));
    c.holes_used.clear();
    for r in &c.rules {
        for l in &r.body {
            let mut hs = vec![];
            collect_holes_lit(l, &mut hs);
            c.holes_used.extend(hs);
        }
    }
    stratify(&mut c);
    plan_masks(&mut c);
    Ok(c)
}

fn collect_holes_term(t: &CTerm, out: &mut Vec<HoleId>) {
    match t {
        CTerm::Hole(h) => out.push(*h),
        CTerm::Arith(_, l, r) => {
            collect_holes_term(l, out);
            collect_holes_term(r, out);
        }
        _ => {}
    }
}

fn collect_holes_lit(l: &CLit, out: &mut Vec<HoleId>) {
    match l {
        CLit::Cmp(_, a, b) => {
            collect_holes_term(a, out);
            collect_holes_term(b, out);
        }
        CLit::Bind(_, t) => collect_holes_term(t, out),
        _ => {}
    }
}

fn stratify(c: &mut Compiled) {
    let n = c.preds.len();
    let mut edges: Vec<Vec<(usize, bool)>> = vec![vec![]; n];
    for r in &c.rules {
        for l in &r.body {
            match l {
                CLit::Pos(a) => edges[r.head.pred as usize].push((a.pred as usize, false)),
                CLit::Neg(a) => edges[r.head.pred as usize].push((a.pred as usize, true)),
                _ => {}
            }
        }
    }
    // iterative Tarjan; emits SCCs dependencies-first
    let mut index = vec![usize::MAX; n];
    let mut low = vec![0usize; n];
    let mut on = vec![false; n];
    let mut stack = vec![];
    let mut sccs: Vec<Vec<usize>> = vec![];
    let mut counter = 0;
    for s in 0..n {
        if index[s] != usize::MAX {
            continue;
        }
        let mut call: Vec<(usize, usize)> = vec![(s, 0)];
        index[s] = counter;
        low[s] = counter;
        counter += 1;
        stack.push(s);
        on[s] = true;
        while let Some(&mut (v, ref mut ei)) = call.last_mut() {
            if *ei < edges[v].len() {
                let w = edges[v][*ei].0;
                *ei += 1;
                if index[w] == usize::MAX {
                    index[w] = counter;
                    low[w] = counter;
                    counter += 1;
                    stack.push(w);
                    on[w] = true;
                    call.push((w, 0));
                } else if on[w] {
                    low[v] = low[v].min(index[w]);
                }
            } else {
                call.pop();
                if let Some(&(u, _)) = call.last() {
                    low[u] = low[u].min(low[v]);
                }
                if low[v] == index[v] {
                    let mut comp = vec![];
                    loop {
                        let w = stack.pop().unwrap();
                        on[w] = false;
                        comp.push(w);
                        if w == v {
                            break;
                        }
                    }
                    comp.sort();
                    sccs.push(comp);
                }
            }
        }
    }
    let mut scc_of = vec![0usize; n];
    for (i, comp) in sccs.iter().enumerate() {
        for &p in comp {
            scc_of[p] = i;
        }
    }
    let mut rules_of: Vec<Vec<usize>> = vec![vec![]; sccs.len()];
    for (ri, r) in c.rules.iter().enumerate() {
        rules_of[scc_of[r.head.pred as usize]].push(ri);
    }
    for (v, es) in edges.iter().enumerate() {
        for &(w, neg) in es {
            if neg && scc_of[v] == scc_of[w] {
                c.stratified = false;
                let msg = l!("{} and {} form a cycle through unless" / "{} と {} が unless を通して循環しています", c.preds[v].display, c.preds[w].display);
                if !c.nonstrat.contains(&msg) {
                    c.nonstrat.push(msg);
                }
            }
        }
    }
    c.strata = sccs
        .into_iter()
        .zip(rules_of)
        .filter(|(_, r)| !r.is_empty())
        .map(|(p, r)| (r, p.into_iter().map(|x| x as PredId).collect()))
        .collect();
}

fn term_bound(t: &CTerm, bound: &HashSet<u16>) -> bool {
    match t {
        CTerm::Var(v) => bound.contains(v),
        CTerm::Const(_) => true,
        CTerm::Hole(_) => false,
        CTerm::Arith(_, l, r) => term_bound(l, bound) && term_bound(r, bound),
    }
}

fn plan_masks(c: &mut Compiled) {
    for r in c.rules.iter_mut() {
        let mut bound = HashSet::new();
        let mut masks = vec![];
        for l in &r.body {
            match l {
                CLit::Pos(a) => {
                    let mut m = 0u64;
                    for (i, t) in a.args.iter().enumerate() {
                        if i < 64 && term_bound(t, &bound) {
                            m |= 1 << i;
                        }
                    }
                    masks.push(m);
                    for t in &a.args {
                        if let CTerm::Var(v) = t {
                            bound.insert(*v);
                        }
                    }
                }
                CLit::Bind(v, _) => {
                    masks.push(0);
                    bound.insert(*v);
                }
                _ => masks.push(0),
            }
        }
        r.masks = masks;
    }
}

// ---------------------------------------------------------------- evaluation

#[derive(Clone, Debug)]
pub enum Deriv {
    Base(u32),
    Rule { rule: u32, binds: Box<[V]>, pos: Box<[u32]> },
    Asp,
}

#[derive(Default)]
pub struct Rel {
    pub tuples: Vec<Box<[V]>>,
    pub deriv: Vec<Deriv>,
    map: HashMap<Box<[V]>, u32>,
    idx: HashMap<u64, HashMap<Box<[V]>, Vec<u32>>>,
}

fn project(t: &[V], mask: u64) -> Box<[V]> {
    t.iter().enumerate().filter(|(i, _)| *i < 64 && mask & (1 << i) != 0).map(|(_, v)| *v).collect()
}

impl Rel {
    pub fn get(&self, t: &[V]) -> Option<u32> {
        self.map.get(t).copied()
    }
    fn insert(&mut self, t: Box<[V]>, d: Deriv) -> Option<u32> {
        if self.map.contains_key(&t) {
            return None;
        }
        let i = self.tuples.len() as u32;
        for (m, ix) in self.idx.iter_mut() {
            ix.entry(project(&t, *m)).or_default().push(i);
        }
        self.map.insert(t.clone(), i);
        self.tuples.push(t);
        self.deriv.push(d);
        Some(i)
    }
    pub fn insert_pub(&mut self, t: Box<[V]>, d: Deriv) -> Option<u32> {
        self.insert(t, d)
    }
    fn ensure_index(&mut self, mask: u64) {
        if mask == 0 || self.idx.contains_key(&mask) {
            return;
        }
        let mut ix: HashMap<Box<[V]>, Vec<u32>> = HashMap::new();
        for (i, t) in self.tuples.iter().enumerate() {
            ix.entry(project(t, mask)).or_default().push(i as u32);
        }
        self.idx.insert(mask, ix);
    }
}

pub struct Db {
    pub rels: Vec<Rel>,
}

impl Db {
    fn new(n: usize) -> Db {
        Db { rels: (0..n).map(|_| Rel::default()).collect() }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum GTerm {
    Const(V),
    Hole(HoleId),
    Arith(ArithOp, Box<GTerm>, Box<GTerm>),
}

/// A ground comparison that still mentions unanswered holes.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct GCmp {
    pub op: CmpOp,
    pub l: GTerm,
    pub r: GTerm,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    Exact,
    Certain,
    Possible,
}

pub struct Limits {
    pub deadline: Option<Instant>,
    pub max_tuples: u64,
}

pub struct Model {
    pub c: Db,
    /// possible model; None when every used hole is answered (then it equals `c`)
    pub p: Option<Db>,
    pub conds: BTreeSet<GCmp>,
    pub partial: Option<String>,
    pub tuples: u64,
    pub unknown_holes: BTreeSet<HoleId>,
}

impl Model {
    pub fn possible(&self) -> &Db {
        self.p.as_ref().unwrap_or(&self.c)
    }
}

struct Ctx<'a> {
    comp: &'a Compiled,
    holes: &'a [Option<V>],
    ext: &'a Ext,
    mode: Mode,
    pos_db: &'a Db,
    neg_db: &'a Db,
    conds: &'a RefCell<BTreeSet<GCmp>>,
    steps: &'a Cell<u64>,
    stop: &'a RefCell<Option<String>>,
    limits: &'a Limits,
}

enum Ev {
    K(V),
    U(GTerm),
}

fn arith(op: ArithOp, a: V, b: V) -> Option<V> {
    Some(match (op, a, b) {
        (ArithOp::Add, V::Int(x), V::Int(y)) => V::Int(x.checked_add(y)?),
        (ArithOp::Sub, V::Int(x), V::Int(y)) => V::Int(x.checked_sub(y)?),
        (ArithOp::Mul, V::Int(x), V::Int(y)) => V::Int(x.checked_mul(y)?),
        (ArithOp::Add, V::Date(d), V::Int(n)) | (ArithOp::Add, V::Int(n), V::Date(d)) => V::Date(d.checked_add(i32::try_from(n).ok()?)?),
        (ArithOp::Sub, V::Date(d), V::Int(n)) => V::Date(d.checked_sub(i32::try_from(n).ok()?)?),
        (ArithOp::Sub, V::Date(a), V::Date(b)) => V::Int(a as i64 - b as i64),
        _ => return None,
    })
}

pub fn arith_pub(op: ArithOp, a: V, b: V) -> Option<V> {
    arith(op, a, b)
}

pub fn compare(syms: &Syms, op: CmpOp, a: V, b: V) -> bool {
    use std::cmp::Ordering;
    let ord: Option<Ordering> = match (a, b) {
        (V::Int(x), V::Int(y)) => Some(x.cmp(&y)),
        (V::Date(x), V::Date(y)) => Some(x.cmp(&y)),
        (V::Str(x), V::Str(y)) => Some(if x == y { Ordering::Equal } else { syms.cmp_str(x, y) }),
        (V::Bool(x), V::Bool(y)) => {
            if matches!(op, CmpOp::Eq | CmpOp::Ne) {
                Some(x.cmp(&y))
            } else {
                None
            }
        }
        _ => None,
    };
    match (op, ord) {
        (CmpOp::Eq, Some(o)) => o == Ordering::Equal,
        (CmpOp::Ne, Some(o)) => o != Ordering::Equal,
        (CmpOp::Ne, None) => true,
        (_, None) => false,
        (CmpOp::Lt, Some(o)) => o == Ordering::Less,
        (CmpOp::Le, Some(o)) => o != Ordering::Greater,
        (CmpOp::Gt, Some(o)) => o == Ordering::Greater,
        (CmpOp::Ge, Some(o)) => o != Ordering::Less,
    }
}

impl<'a> Ctx<'a> {
    fn eval(&self, t: &CTerm, b: &[Option<V>]) -> Option<Ev> {
        match t {
            CTerm::Var(v) => b[*v as usize].map(Ev::K),
            CTerm::Const(c) => Some(Ev::K(*c)),
            CTerm::Hole(h) => Some(match self.holes.get(*h as usize).copied().flatten() {
                Some(v) => Ev::K(v),
                None => Ev::U(GTerm::Hole(*h)),
            }),
            CTerm::Arith(op, l, r) => {
                let (x, y) = (self.eval(l, b)?, self.eval(r, b)?);
                match (x, y) {
                    (Ev::K(x), Ev::K(y)) => arith(*op, x, y).map(Ev::K),
                    (x, y) => {
                        let g = |e: Ev| match e {
                            Ev::K(v) => GTerm::Const(v),
                            Ev::U(g) => g,
                        };
                        Some(Ev::U(GTerm::Arith(*op, Box::new(g(x)), Box::new(g(y)))))
                    }
                }
            }
        }
    }

    fn known(&self, t: &CTerm, b: &[Option<V>]) -> Option<V> {
        match self.eval(t, b)? {
            Ev::K(v) => Some(v),
            Ev::U(_) => None,
        }
    }

    fn unify(&self, args: &[CTerm], tuple: &[V], b: &mut [Option<V>], newly: &mut Vec<u16>) -> bool {
        for (t, v) in args.iter().zip(tuple.iter()) {
            match t {
                CTerm::Var(x) => match b[*x as usize] {
                    Some(cur) => {
                        if cur != *v {
                            return false;
                        }
                    }
                    None => {
                        b[*x as usize] = Some(*v);
                        newly.push(*x);
                    }
                },
                CTerm::Const(c) => {
                    if c != v {
                        return false;
                    }
                }
                other => {
                    if self.known(other, b) != Some(*v) {
                        return false;
                    }
                }
            }
        }
        true
    }

    fn tick(&self) -> bool {
        let s = self.steps.get() + 1;
        self.steps.set(s);
        if s % 4096 == 0 {
            if let Some(d) = self.limits.deadline {
                if Instant::now() > d {
                    *self.stop.borrow_mut() = Some(ls("time limit reached", "時間の上限に達しました").into());
                }
            }
        }
        self.stop.borrow().is_none()
    }

    #[allow(clippy::too_many_arguments)]
    fn join(&self, ri: usize, li: usize, b: &mut Vec<Option<V>>, pos: &mut Vec<u32>, delta: Option<(usize, &[u32])>, out: &mut Vec<(PredId, Box<[V]>, Deriv)>) {
        if !self.tick() {
            return;
        }
        let r = &self.comp.rules[ri];
        if li == r.body.len() {
            let mut t = Vec::with_capacity(r.head.args.len());
            for a in &r.head.args {
                match self.known(a, b) {
                    Some(v) => t.push(v),
                    None => return,
                }
            }
            let binds: Box<[V]> = b.iter().map(|x| x.unwrap_or(V::Bool(false))).collect();
            out.push((r.head.pred, t.into(), Deriv::Rule { rule: ri as u32, binds, pos: pos.clone().into() }));
            return;
        }
        match &r.body[li] {
            CLit::Pos(a) => {
                let info = &self.comp.preds[a.pred as usize];
                let mut newly = vec![];
                if info.external {
                    let pattern: Vec<Option<V>> = a.args.iter().map(|t| self.known(t, b)).collect();
                    for (row, tup) in self.ext.fetch(&info.name, &pattern) {
                        newly.clear();
                        if self.unify(&a.args, &tup, b, &mut newly) {
                            pos.push(row);
                            self.join(ri, li + 1, b, pos, delta, out);
                            pos.pop();
                        }
                        for v in &newly {
                            b[*v as usize] = None;
                        }
                    }
                    return;
                }
                let rel = &self.pos_db.rels[a.pred as usize];
                let mut visit = |i: u32, b: &mut Vec<Option<V>>| {
                    let tup = &rel.tuples[i as usize];
                    let mut newly = vec![];
                    if self.unify(&a.args, tup, b, &mut newly) {
                        pos.push(i);
                        self.join(ri, li + 1, b, pos, delta, out);
                        pos.pop();
                    }
                    for v in &newly {
                        b[*v as usize] = None;
                    }
                };
                if let Some((dl, idxs)) = delta {
                    if dl == li {
                        for &i in idxs {
                            visit(i, b);
                        }
                        return;
                    }
                }
                let mask = r.masks[li];
                if mask == 0 {
                    let n = rel.tuples.len() as u32;
                    for i in 0..n {
                        visit(i, b);
                    }
                } else {
                    let mut key = vec![];
                    for (i, t) in a.args.iter().enumerate() {
                        if i < 64 && mask & (1 << i) != 0 {
                            match self.known(t, b) {
                                Some(v) => key.push(v),
                                None => return,
                            }
                        }
                    }
                    if let Some(list) = rel.idx.get(&mask).and_then(|ix| ix.get(key.as_slice())) {
                        for &i in list {
                            visit(i, b);
                        }
                    }
                }
            }
            CLit::Neg(a) => {
                let mut t = vec![];
                for x in &a.args {
                    match self.known(x, b) {
                        Some(v) => t.push(v),
                        None => return,
                    }
                }
                let info = &self.comp.preds[a.pred as usize];
                let present = if info.external {
                    let pattern: Vec<Option<V>> = t.iter().map(|v| Some(*v)).collect();
                    !self.ext.fetch(&info.name, &pattern).is_empty()
                } else {
                    self.neg_db.rels[a.pred as usize].get(&t).is_some()
                };
                if !present {
                    self.join(ri, li + 1, b, pos, delta, out);
                }
            }
            CLit::Cmp(op, l, rr) => {
                let (Some(x), Some(y)) = (self.eval(l, b), self.eval(rr, b)) else { return };
                match (x, y) {
                    (Ev::K(x), Ev::K(y)) => {
                        if compare(&self.comp.syms, *op, x, y) {
                            self.join(ri, li + 1, b, pos, delta, out);
                        }
                    }
                    (x, y) => {
                        if self.mode == Mode::Possible {
                            let g = |e: Ev| match e {
                                Ev::K(v) => GTerm::Const(v),
                                Ev::U(g) => g,
                            };
                            self.conds.borrow_mut().insert(GCmp { op: *op, l: g(x), r: g(y) });
                            self.join(ri, li + 1, b, pos, delta, out);
                        }
                    }
                }
            }
            CLit::Bind(v, t) => {
                let Some(x) = self.known(t, b) else { return };
                match b[*v as usize] {
                    Some(cur) => {
                        if cur == x {
                            self.join(ri, li + 1, b, pos, delta, out);
                        }
                    }
                    None => {
                        b[*v as usize] = Some(x);
                        self.join(ri, li + 1, b, pos, delta, out);
                        b[*v as usize] = None;
                    }
                }
            }
        }
    }
}

pub struct EvalCfg<'a> {
    pub holes: &'a [Option<V>],
    pub disabled: &'a HashSet<String>,
    pub ext: &'a Ext,
    pub limits: &'a Limits,
}

impl Compiled {
    pub fn hole_values(&self, kb_answers: &BTreeMap<String, Value>) -> Result<Vec<Option<V>>> {
        let mut v = vec![None; self.holes.len()];
        for (k, val) in kb_answers {
            if let Some(&h) = self.hole_ids.get(k) {
                v[h as usize] = Some(self.syms.to_v(val)?);
            }
        }
        Ok(v)
    }

    fn new_db(&self, cfg: &EvalCfg) -> Db {
        let mut db = Db::new(self.preds.len());
        for r in &self.rules {
            for (l, m) in r.body.iter().zip(&r.masks) {
                if let CLit::Pos(a) = l {
                    db.rels[a.pred as usize].ensure_index(*m);
                }
            }
        }
        for (i, b) in self.base.iter().enumerate() {
            if cfg.disabled.contains(&b.item) {
                continue;
            }
            db.rels[b.pred as usize].insert(b.tuple.clone(), Deriv::Base(i as u32));
        }
        db
    }

    pub fn eval(&self, cfg: &EvalCfg) -> Result<Model> {
        let unknown: BTreeSet<HoleId> = self.holes_used.iter().copied().filter(|h| cfg.holes.get(*h as usize).copied().flatten().is_none()).collect();
        let two = !unknown.is_empty();
        let mut model = Model { c: self.new_db(cfg), p: if two { Some(self.new_db(cfg)) } else { None }, conds: BTreeSet::new(), partial: None, tuples: 0, unknown_holes: unknown };
        if !self.stratified {
            if two {
                bail_code!(Code::SolverError, "unless forms a cycle, so ASP is used, which cannot handle unanswered holes ({})" / "unless の循環があるため ASP で解きますが、未回答の hole（{}）があると解けません", model.unknown_holes.iter().map(|h| self.hole_short(*h)).collect::<Vec<_>>().join(", "));
            }
            crate::asp::stable_into(self, cfg, &mut model)?;
            self.justify_asp(cfg, &mut model);
            return Ok(model);
        }
        let conds = RefCell::new(BTreeSet::new());
        let steps = Cell::new(0u64);
        let stop = RefCell::new(None);
        for (rules, preds) in &self.strata {
            if two {
                let (c, p) = (&mut model.c, model.p.as_mut().unwrap());
                self.run_scc(rules, preds, c, Some(&*p), Mode::Certain, cfg, &conds, &steps, &stop);
                self.run_scc(rules, preds, p, Some(&*c), Mode::Possible, cfg, &conds, &steps, &stop);
            } else {
                self.run_scc(rules, preds, &mut model.c, None, Mode::Exact, cfg, &conds, &steps, &stop);
            }
            if stop.borrow().is_some() {
                break;
            }
        }
        if let Some(e) = cfg.ext.take_error() {
            return Err(crate::contract::prefixed(e, ls("external data", "外部データ")));
        }
        model.conds = conds.into_inner();
        model.partial = stop.into_inner();
        model.tuples = model.c.rels.iter().map(|r| r.tuples.len() as u64).sum();
        Ok(model)
    }

    /// Rule derivations for the certain tuples the ASP solver reported: a tuple gets a firing whose positive
    /// body is already justified and whose `unless` holds in no stable model; anything left stays `Asp`.
    fn justify_asp(&self, cfg: &EvalCfg, model: &mut Model) {
        let conds = RefCell::new(BTreeSet::new());
        let steps = Cell::new(0u64);
        let stop = RefCell::new(None);
        loop {
            let mut out = vec![];
            {
                let ctx = Ctx { comp: self, holes: cfg.holes, ext: cfg.ext, mode: Mode::Exact, pos_db: &model.c, neg_db: model.possible(), conds: &conds, steps: &steps, stop: &stop, limits: cfg.limits };
                for (ri, r) in self.rules.iter().enumerate() {
                    if r.item.as_ref().map_or(false, |it| cfg.disabled.contains(it)) {
                        continue;
                    }
                    ctx.join(ri, 0, &mut vec![None; r.var_names.len()], &mut vec![], None, &mut out);
                }
            }
            if stop.borrow().is_some() {
                return;
            }
            let mut changed = false;
            for (hp, t, d) in out {
                let Deriv::Rule { rule, pos, .. } = &d else { continue };
                let Some(i) = model.c.rels[hp as usize].get(&t) else { continue };
                if !matches!(model.c.rels[hp as usize].deriv[i as usize], Deriv::Asp) {
                    continue;
                }
                let body = self.rules[*rule as usize].body.iter().filter_map(|l| match l {
                    CLit::Pos(a) => Some(a.pred),
                    _ => None,
                });
                let ready = body.zip(pos.iter()).all(|(bp, &row)| self.preds[bp as usize].external || !matches!(model.c.rels[bp as usize].deriv[row as usize], Deriv::Asp));
                if ready {
                    model.c.rels[hp as usize].deriv[i as usize] = d;
                    changed = true;
                }
            }
            if !changed {
                return;
            }
        }
    }

    /// Hole conditions that can change whether any of `roots` (tuples of the possible model) holds:
    /// the ground cone of influence through uncertain tuples, over every derivation.
    pub fn relevant_conds(&self, cfg: &EvalCfg, model: &Model, roots: &[(PredId, u32)]) -> BTreeSet<GCmp> {
        let Some(p) = model.p.as_ref() else { return BTreeSet::new() };
        let c = &model.c;
        let uncertain = |pred: PredId, t: &[V]| c.rels[pred as usize].get(t).is_none();
        let conds = RefCell::new(BTreeSet::new());
        let steps = Cell::new(0u64);
        let stop = RefCell::new(None);
        let limits = Limits { deadline: None, max_tuples: 0 };
        let ctx = Ctx { comp: self, holes: cfg.holes, ext: cfg.ext, mode: Mode::Possible, pos_db: p, neg_db: c, conds: &conds, steps: &steps, stop: &stop, limits: &limits };
        type Firing = (Vec<GCmp>, Vec<(PredId, u32)>);
        let mut edges: HashMap<(PredId, u32), Vec<Firing>> = HashMap::new();
        for (ri, r) in self.rules.iter().enumerate() {
            if r.item.as_ref().map_or(false, |it| cfg.disabled.contains(it)) {
                continue;
            }
            let mut out = vec![];
            ctx.join(ri, 0, &mut vec![None; r.var_names.len()], &mut vec![], None, &mut out);
            for (hp, t, d) in out {
                if !uncertain(hp, &t) {
                    continue;
                }
                let (Some(hi), Deriv::Rule { binds, pos, .. }) = (p.rels[hp as usize].get(&t), d) else { continue };
                let b: Vec<Option<V>> = binds.iter().map(|v| Some(*v)).collect();
                let (mut gc, mut deps, mut k) = (vec![], vec![], 0);
                for l in &r.body {
                    match l {
                        CLit::Pos(a) => {
                            let row = pos[k];
                            k += 1;
                            if !self.preds[a.pred as usize].external && uncertain(a.pred, &p.rels[a.pred as usize].tuples[row as usize]) {
                                deps.push((a.pred, row));
                            }
                        }
                        CLit::Neg(a) => {
                            if self.preds[a.pred as usize].external {
                                continue;
                            }
                            let t: Option<Vec<V>> = a.args.iter().map(|x| ctx.known(x, &b)).collect();
                            if let Some(i) = t.and_then(|t| p.rels[a.pred as usize].get(&t)) {
                                deps.push((a.pred, i));
                            }
                        }
                        CLit::Cmp(op, l, rr) => {
                            if let (Some(x), Some(y)) = (ctx.eval(l, &b), ctx.eval(rr, &b)) {
                                if matches!(x, Ev::U(_)) || matches!(y, Ev::U(_)) {
                                    let g = |e: Ev| match e {
                                        Ev::K(v) => GTerm::Const(v),
                                        Ev::U(g) => g,
                                    };
                                    gc.push(GCmp { op: *op, l: g(x), r: g(y) });
                                }
                            }
                        }
                        CLit::Bind(..) => {}
                    }
                }
                edges.entry((hp, hi)).or_default().push((gc, deps));
            }
        }
        let mut out = BTreeSet::new();
        let mut seen: HashSet<(PredId, u32)> = HashSet::new();
        let mut stack: Vec<(PredId, u32)> = roots.iter().copied().filter(|(pr, i)| uncertain(*pr, &p.rels[*pr as usize].tuples[*i as usize])).collect();
        while let Some(n) = stack.pop() {
            if !seen.insert(n) {
                continue;
            }
            for (gc, deps) in edges.get(&n).map(|v| v.as_slice()).unwrap_or(&[]) {
                out.extend(gc.iter().cloned());
                stack.extend(deps.iter().copied());
            }
        }
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn run_scc(&self, rules: &[usize], preds: &[PredId], target: &mut Db, other: Option<&Db>, mode: Mode, cfg: &EvalCfg, conds: &RefCell<BTreeSet<GCmp>>, steps: &Cell<u64>, stop: &RefCell<Option<String>>) {
        let rules: Vec<usize> = rules.iter().copied().filter(|&ri| self.rules[ri].item.as_ref().map_or(true, |it| !cfg.disabled.contains(it))).collect();
        let in_scc: HashSet<PredId> = preds.iter().copied().collect();
        let mut delta: HashMap<PredId, Vec<u32>> = HashMap::new();
        let mut first = true;
        loop {
            let mut out = vec![];
            {
                let t: &Db = &*target;
                let ctx = Ctx { comp: self, holes: cfg.holes, ext: cfg.ext, mode, pos_db: t, neg_db: other.unwrap_or(t), conds, steps, stop, limits: cfg.limits };
                for &ri in &rules {
                    let r = &self.rules[ri];
                    let mut b = vec![None; r.var_names.len()];
                    let mut pos = vec![];
                    if first {
                        ctx.join(ri, 0, &mut b, &mut pos, None, &mut out);
                        continue;
                    }
                    for (li, l) in r.body.iter().enumerate() {
                        if let CLit::Pos(a) = l {
                            if !in_scc.contains(&a.pred) {
                                continue;
                            }
                            if let Some(d) = delta.get(&a.pred) {
                                if !d.is_empty() {
                                    ctx.join(ri, 0, &mut b, &mut pos, Some((li, d.as_slice())), &mut out);
                                }
                            }
                        }
                    }
                }
            }
            first = false;
            delta.clear();
            let mut any = false;
            for (p, t, d) in out {
                if let Some(i) = target.rels[p as usize].insert(t, d) {
                    delta.entry(p).or_default().push(i);
                    any = true;
                }
            }
            let total: u64 = steps.get();
            if cfg.limits.max_tuples > 0 && target.rels.iter().map(|r| r.tuples.len() as u64).sum::<u64>() > cfg.limits.max_tuples {
                *stop.borrow_mut() = Some(l!("derivation limit {} reached" / "導出数の上限 {} に達しました", cfg.limits.max_tuples));
            }
            let _ = total;
            if !any || stop.borrow().is_some() {
                break;
            }
        }
    }

    /// Tuples of `pred` matching a goal pattern (constants and variables).
    pub fn matches(&self, db: &Db, pred: PredId, pattern: &[Option<V>]) -> Vec<u32> {
        let rel = &db.rels[pred as usize];
        (0..rel.tuples.len() as u32).filter(|&i| rel.tuples[i as usize].iter().zip(pattern).all(|(v, p)| p.map_or(true, |p| p == *v))).collect()
    }

    pub fn gterm_text(&self, g: &GTerm) -> String {
        match g {
            GTerm::Const(v) => self.syms.show(*v),
            GTerm::Hole(h) => self.hole_short(*h),
            GTerm::Arith(op, l, r) => format!("({} {} {})", self.gterm_text(l), op.symbol(), self.gterm_text(r)),
        }
    }

    /// Writes the hole on the left when the other side is a plain value: `?x >= 7`.
    pub fn gcmp_text(&self, c: &GCmp) -> String {
        if matches!(c.l, GTerm::Const(_)) && !matches!(c.r, GTerm::Const(_)) {
            let op = match c.op {
                CmpOp::Lt => CmpOp::Gt,
                CmpOp::Le => CmpOp::Ge,
                CmpOp::Gt => CmpOp::Lt,
                CmpOp::Ge => CmpOp::Le,
                o => o,
            };
            return format!("{} {} {}", self.gterm_text(&c.r), op.symbol(), self.gterm_text(&c.l));
        }
        format!("{} {} {}", self.gterm_text(&c.l), c.op.symbol(), self.gterm_text(&c.r))
    }
}

// ---------------------------------------------------------------- proofs

#[derive(Clone, Debug, Serialize, PartialEq, JsonSchema)]
pub struct ProofNode {
    pub atom: String,
    pub by: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub authority: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priority: Option<i64>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub sealed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub src: Option<Source>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub valid: Option<Validity>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recorded_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confirmed: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fetched_at: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub conditions: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unless_absent: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<ProofNode>,
}

impl ProofNode {
    fn new(atom: String, by: &str) -> ProofNode {
        ProofNode {
            atom,
            by: by.into(),
            id: None,
            authority: None,
            priority: None,
            sealed: false,
            src: None,
            valid: None,
            recorded_at: None,
            confirmed: None,
            reason: None,
            via: None,
            fetched_at: None,
            conditions: vec![],
            unless_absent: vec![],
            children: vec![],
        }
    }

    /// Every fact, assumption and rule id this proof uses.
    pub fn items(&self, out: &mut BTreeSet<String>) {
        if let Some(id) = &self.id {
            if matches!(self.by.as_str(), "fact" | "assume" | "rule") {
                out.insert(id.clone());
            }
        }
        for c in &self.children {
            c.items(out);
        }
    }

}

pub struct ProofCtx<'a> {
    pub comp: &'a Compiled,
    pub kb: &'a Kb,
    pub ext: &'a Ext,
    pub holes: &'a [Option<V>],
}

impl<'a> ProofCtx<'a> {
    pub fn proof(&self, db: &Db, pred: PredId, idx: u32) -> ProofNode {
        let mut seen = HashSet::new();
        self.node(db, pred, idx, 0, &mut seen)
    }

    fn lit_inst(&self, l: &CLit, r: &CRule, b: &[V]) -> String {
        let term = |t: &CTerm| -> String { self.term_inst(t, b) };
        match l {
            CLit::Neg(a) => {
                if let Some((_, clause, shared)) = self.comp.unless_text.get(&a.pred) {
                    // show the original clause with the shared variables filled in
                    let mut subst: HashMap<String, String> = HashMap::new();
                    for (n, t) in shared.iter().zip(&a.args) {
                        subst.insert(n.clone(), term(t));
                    }
                    return clause.iter().map(|l| subst_lit(l, &subst)).collect::<Vec<_>>().join(", ");
                }
                let _ = r;
                let t: Vec<String> = a.args.iter().map(term).collect();
                let base = if t.is_empty() { self.comp.display_pred(a.pred).to_string() } else { format!("{}({})", self.comp.display_pred(a.pred), t.join(", ")) };
                match self.comp.preds[a.pred as usize].name.rsplit_once("@L").and_then(|(_, l)| l.parse::<u8>().ok()) {
                    Some(l) => l!("{base} (counting only evidence at {} or above)" / "{base}（{} 以上の根拠では）", self.kb.level_name(l)),
                    None => base,
                }
            }
            CLit::Cmp(op, x, y) => format!("{} {} {}", term(x), op.symbol(), term(y)),
            CLit::Bind(v, t) => format!("{} = {}", self.comp.syms.show(b[*v as usize]), term(t)),
            CLit::Pos(_) => String::new(),
        }
    }

    fn term_inst(&self, t: &CTerm, b: &[V]) -> String {
        match t {
            CTerm::Var(v) => self.comp.syms.show(b[*v as usize]),
            CTerm::Const(c) => self.comp.syms.show(*c),
            CTerm::Hole(h) => match self.holes.get(*h as usize).copied().flatten() {
                Some(v) => l!("{} (answered {})" / "{}（回答 {}）", self.comp.hole_short(*h), self.comp.syms.show(v)),
                None => l!("{} (unanswered)" / "{}（未回答）", self.comp.hole_short(*h)),
            },
            CTerm::Arith(op, l, r) => format!("({} {} {})", self.term_inst(l, b), op.symbol(), self.term_inst(r, b)),
        }
    }

    fn node(&self, db: &Db, pred: PredId, idx: u32, depth: usize, seen: &mut HashSet<(PredId, u32)>) -> ProofNode {
        let tuple = db.rels[pred as usize].tuples[idx as usize].clone();
        let text = self.comp.atom_text(pred, &tuple);
        if depth > 64 {
            return ProofNode::new(text, "truncated");
        }
        if !seen.insert((pred, idx)) {
            return ProofNode::new(text, "cycle");
        }
        let node = match &db.rels[pred as usize].deriv[idx as usize] {
            Deriv::Asp => ProofNode::new(text, "asp"),
            Deriv::Base(bi) => {
                let b = &self.comp.base[*bi as usize];
                match b.origin {
                    BaseOrigin::Fact(fi) => {
                        let f = &self.kb.facts[fi];
                        let mut n = ProofNode::new(text, "fact");
                        n.id = Some(f.id.clone());
                        n.authority = Some(self.kb.level_name(f.level));
                        n.src = f.fact.meta.src.clone();
                        n.valid = f.fact.meta.valid.clone();
                        n.recorded_at = f.fact.meta.recorded_at.clone();
                        n
                    }
                    BaseOrigin::Assume(ai) => {
                        let a = &self.kb.assumes[ai];
                        let mut n = ProofNode::new(text, "assume");
                        n.id = Some(a.id.clone());
                        n.confirmed = Some(a.a.confirmed);
                        n.reason = a.a.reason.clone();
                        n.src = a.a.meta.src.clone();
                        n.via = Some(format!("by {}", a.a.by));
                        n.recorded_at = a.a.meta.recorded_at.clone();
                        n
                    }
                }
            }
            Deriv::Rule { rule, binds, pos } => {
                let ri = *rule as usize;
                let r = &self.comp.rules[ri];
                let mut n = ProofNode::new(text, "rule");
                match &r.origin {
                    Origin::Rule(k) => {
                        let kr = &self.kb.rules[*k];
                        n.id = Some(kr.id.clone());
                        n.authority = Some(kr.rule.authority.clone());
                        n.priority = Some(kr.rule.priority);
                        n.sealed = kr.rule.sealed;
                        n.src = kr.rule.meta.src.clone();
                        n.valid = kr.rule.meta.valid.clone();
                        n.recorded_at = kr.rule.meta.recorded_at.clone();
                        if kr.bridge {
                            n.by = "bridge".into();
                        }
                    }
                    Origin::Viol(k) | Origin::ViolUnless(k) => {
                        let kc = &self.kb.constraints[*k];
                        n.by = "constraint".into();
                        n.id = Some(kc.id.clone());
                        n.src = kc.c.meta.src.clone();
                    }
                    Origin::Unless(k, _) => {
                        n.by = "unless".into();
                        n.id = Some(self.kb.rules[*k].id.clone());
                    }
                }
                let mut pi = 0;
                for l in &r.body {
                    match l {
                        CLit::Pos(a) => {
                            let ti = pos[pi];
                            pi += 1;
                            if self.comp.preds[a.pred as usize].external {
                                let (_, t, f) = self.ext.row(ti);
                                let mut c = ProofNode::new(self.comp.atom_text(a.pred, &t), "external");
                                c.via = Some(f.via.clone());
                                c.fetched_at = if f.at.is_empty() { None } else { Some(f.at.clone()) };
                                n.children.push(c);
                            } else {
                                n.children.push(self.node(db, a.pred, ti, depth + 1, seen));
                            }
                        }
                        CLit::Neg(_) => n.unless_absent.push(self.lit_inst(l, r, binds)),
                        CLit::Cmp(..) => n.conditions.push(self.lit_inst(l, r, binds)),
                        CLit::Bind(..) => {}
                    }
                }
                n
            }
        };
        seen.remove(&(pred, idx));
        node
    }
}

fn subst_term(t: &Term, s: &HashMap<String, String>) -> String {
    match t {
        Term::Var { name } => s.get(name).cloned().unwrap_or_else(|| if name.starts_with("_G") { "_".into() } else { name.clone() }),
        Term::Hole { name } => format!("?{}", name.rsplit('.').next().unwrap()),
        Term::Const { value } => value_text(value),
        Term::Arith { op, l, r } => format!("({} {} {})", subst_term(l, s), op.symbol(), subst_term(r, s)),
    }
}

fn subst_lit(l: &Lit, s: &HashMap<String, String>) -> String {
    match l {
        Lit::Atom { atom } => {
            if atom.args.is_empty() {
                atom.pred.clone()
            } else {
                format!("{}({})", atom.pred, atom.args.iter().map(|t| subst_term(t, s)).collect::<Vec<_>>().join(", "))
            }
        }
        Lit::Cmp { op, l, r } => format!("{} {} {}", subst_term(l, s), op.symbol(), subst_term(r, s)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kb::resolve;
    use crate::syntax::parse_module;

    fn run(src: &str, answers: &[(&str, Value)]) -> (Kb, Compiled, Model, Ext) {
        let prog = Program { modules: vec![parse_module(src).unwrap()] };
        let kb = resolve(&prog).unwrap();
        let syms = Arc::new(Syms::default());
        let comp = compile(&kb, &CompileOpts { valid_at: parse_date("2026-05-01").unwrap(), targets: None, with_constraints: true }, syms.clone()).unwrap();
        let ext = Ext::new(&kb, syms, None);
        let mut a = BTreeMap::new();
        for (k, v) in answers {
            a.insert(format!("main.{k}"), v.clone());
        }
        let holes = comp.hole_values(&a).unwrap();
        let limits = Limits { deadline: None, max_tuples: 0 };
        let m = comp.eval(&EvalCfg { holes: &holes, disabled: &HashSet::new(), ext: &ext, limits: &limits }).unwrap();
        (kb, comp, m, ext)
    }

    fn has(comp: &Compiled, db: &Db, atom: &str) -> bool {
        let p = comp.pred_ids[&format!("main.{}", atom.split('(').next().unwrap())];
        db.rels[p as usize].tuples.iter().any(|t| comp.atom_text(p, t) == format!("main.{atom}"))
    }

    #[test]
    fn negation_and_exceptions() {
        let src = "fact req(\"a\")\nfact req(\"b\")\nfact urgent(\"b\")\nrule r1: deny(X) when req(X) unless urgent(X)\nrule r2: ok(X) when req(X) unless deny(X)\n";
        let (_, c, m, _) = run(src, &[]);
        assert!(has(&c, &m.c, "deny(\"a\")"));
        assert!(!has(&c, &m.c, "deny(\"b\")"));
        assert!(has(&c, &m.c, "ok(\"b\")"));
        assert!(m.p.is_none());
    }

    #[test]
    fn three_valued_holes() {
        let src = "hole ?h : bool\nfact req(\"a\")\nrule r1: ok(X) when req(X), ?h == true\nrule r2: no(X) when req(X) unless ok(X)\n";
        let (_, c, m, _) = run(src, &[]);
        assert!(!has(&c, &m.c, "ok(\"a\")") && has(&c, m.possible(), "ok(\"a\")"));
        assert!(!has(&c, &m.c, "no(\"a\")") && has(&c, m.possible(), "no(\"a\")"));
        let (_, c, m, _) = run(src, &[("h", Value::Bool(false))]);
        assert!(has(&c, &m.c, "no(\"a\")") && m.p.is_none());
    }

    #[test]
    fn sealed_ignores_lower_authority() {
        let src = "fact req(\"a\")\nsealed rule r1 [authority: statutory]: deny(X) when req(X) unless release(X)\nrule r2 [authority: team_rule]: release(X) when req(X)\n";
        let (_, c, m, _) = run(src, &[]);
        assert!(has(&c, &m.c, "release(\"a\")"));
        assert!(has(&c, &m.c, "deny(\"a\")"));
        let src2 = format!("{src}fact release(\"a\")\n");
        let (_, c, m, _) = run(&src2, &[]);
        assert!(!has(&c, &m.c, "deny(\"a\")"));
    }

    #[test]
    fn other_strings_stay_outside_the_table() {
        let syms = Syms::default();
        let a = syms.intern("a");
        let (x, y) = (Syms::other(1), Syms::other(2));
        assert_eq!(syms.len(), 1);
        assert_eq!(syms.str(x), "(other value 1)");
        assert!(compare(&syms, CmpOp::Ne, V::Str(x), V::Str(a)) && compare(&syms, CmpOp::Ne, V::Str(x), V::Str(y)));
        assert!(compare(&syms, CmpOp::Eq, V::Str(x), V::Str(Syms::other(1))));
    }

    #[test]
    fn time_validity() {
        let src = "fact p(1) @valid(\"2026-01-01\", \"2026-03-31\")\nfact p(2) @valid(\"2026-04-01\", _)\n";
        let (_, c, m, _) = run(src, &[]);
        assert!(!has(&c, &m.c, "p(1)") && has(&c, &m.c, "p(2)"));
        assert_eq!(c.excluded_by_time.len(), 1);
    }
}

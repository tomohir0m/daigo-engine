//! `abduce`: which unanswered holes decide the goal, and the cheapest order to ask them.
//!
//! 1. Evaluate with every unanswered hole unknown; the possible model collects each ground
//!    comparison that mentions a hole (no other comparison can matter in any answer).
//! 2. z3 enumerates the consistent truth patterns of those comparisons and gives witness values.
//! 3. Each pattern is evaluated concretely (in parallel); its outcome is two-valued.
//! 4. A decision tree over holes minimises the worst-case question cost.

use crate::lang::ls;
use crate::contract::Code;
use crate::engine::*;
use crate::ext::resolve_hole;
use crate::ir::*;
use crate::ops::*;
use crate::smt::{int_lit, parse_int, Z3};
use anyhow::Result;
use rayon::prelude::*;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use schemars::JsonSchema;

#[derive(Serialize, Clone, JsonSchema)]
pub struct Question {
    pub hole: String,
    pub prompt: String,
    pub cost: i64,
    pub ty: String,
    /// how many distinct answers matter
    pub classes: Vec<String>,
}

#[derive(Serialize, Clone, JsonSchema)]
#[serde(tag = "node", rename_all = "snake_case")]
pub enum Tree {
    Ask { hole: String, cost: i64, branches: Vec<TreeBranch> },
    Outcome { outcome: Outcome },
    /// answers of these holes alone do not decide (outcome depends on exact combined values)
    Mixed { outcomes: Vec<Outcome> },
}

#[derive(Serialize, Clone, JsonSchema)]
pub struct TreeBranch {
    pub answer: String,
    pub example: String,
    pub next: Tree,
}

#[derive(Serialize, JsonSchema)]
pub struct Branch {
    pub answers: BTreeMap<String, String>,
    pub outcome: Outcome,
}

#[derive(Serialize, JsonSchema)]
pub struct AbduceOut {
    pub status: String,
    pub goal: String,
    pub determined: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<Outcome>,
    pub questions: Vec<Question>,
    pub unneeded: Vec<String>,
    pub resolved: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tree: Option<Tree>,
    pub branches: Vec<Branch>,
    pub worst_case_cost: i64,
    /// true when more than 10 holes matter: the question order is then chosen greedily
    /// (outcome-entropy reduction per cost) and worst_case_cost may not be the minimum
    pub heuristic: bool,
    pub smt_checks: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub partial_reason: Option<String>,
}

#[derive(Clone, Copy, PartialEq)]
enum Sort {
    Bool,
    Int,
}

fn sort_of_v(v: V) -> Sort {
    match v {
        V::Bool(_) => Sort::Bool,
        _ => Sort::Int,
    }
}

fn hole_sort(t: &TypeKind) -> Sort {
    match t {
        TypeKind::Bool => Sort::Bool,
        _ => Sort::Int,
    }
}

fn v_smt(v: V) -> String {
    match v {
        V::Int(i) => int_lit(i),
        V::Date(d) => int_lit(d as i64),
        V::Str(s) => int_lit(s as i64),
        V::Bool(b) => b.to_string(),
    }
}

fn g_smt(comp: &Compiled, g: &GTerm) -> Result<(String, Sort, bool)> {
    Ok(match g {
        GTerm::Const(v) => (v_smt(*v), sort_of_v(*v), matches!(v, V::Str(_))),
        GTerm::Hole(h) => {
            let ty = &comp.hole_types[*h as usize];
            (format!("h{h}"), hole_sort(ty), matches!(ty, TypeKind::Str | TypeKind::Id | TypeKind::Enum { .. }))
        }
        GTerm::Arith(op, l, r) => {
            let (a, sa, _) = g_smt(comp, l)?;
            let (b, sb, _) = g_smt(comp, r)?;
            if sa != Sort::Int || sb != Sort::Int {
                bail_code!(Code::InvalidKb, "a boolean hole cannot be used in arithmetic" / "真偽値の hole は計算に使えません");
            }
            (format!("({} {a} {b})", op.symbol()), Sort::Int, false)
        }
    })
}

fn cmp_smt(comp: &Compiled, c: &GCmp) -> Result<String> {
    let (l, sl, strl) = g_smt(comp, &c.l)?;
    let (r, sr, strr) = g_smt(comp, &c.r)?;
    if sl != sr {
        return Ok(if c.op == CmpOp::Ne { "true".into() } else { "false".into() });
    }
    if (strl || strr) && !matches!(c.op, CmpOp::Eq | CmpOp::Ne) {
        bail_code!(Code::InvalidKb, "a hole cannot be used in a string ordering comparison: {}" / "文字列の大小比較に hole は使えません: {}", comp.gcmp_text(c));
    }
    if sl == Sort::Bool && !matches!(c.op, CmpOp::Eq | CmpOp::Ne) {
        return Ok("false".into());
    }
    Ok(match c.op {
        CmpOp::Eq => format!("(= {l} {r})"),
        CmpOp::Ne => format!("(not (= {l} {r}))"),
        CmpOp::Lt => format!("(< {l} {r})"),
        CmpOp::Le => format!("(<= {l} {r})"),
        CmpOp::Gt => format!("(> {l} {r})"),
        CmpOp::Ge => format!("(>= {l} {r})"),
    })
}

fn holes_of(c: &GCmp) -> BTreeSet<HoleId> {
    let mut s = BTreeSet::new();
    collect_g(&c.l, &mut s);
    collect_g(&c.r, &mut s);
    s
}

struct Leaf {
    pattern: Vec<bool>,
    witness: BTreeMap<HoleId, V>,
}

fn decode(comp: &Compiled, h: HoleId, raw: &str, others: &mut HashMap<i64, u32>) -> Option<V> {
    let ty = &comp.hole_types[h as usize];
    match ty {
        TypeKind::Bool => match raw.trim() {
            "true" => Some(V::Bool(true)),
            "false" => Some(V::Bool(false)),
            _ => None,
        },
        TypeKind::Int { .. } | TypeKind::Money { .. } => parse_int(raw).map(V::Int),
        TypeKind::Date => parse_int(raw).map(|d| V::Date(d as i32)),
        TypeKind::Str | TypeKind::Id | TypeKind::Enum { .. } => {
            let n = parse_int(raw)?;
            if n >= 0 && (n as usize) < comp.syms.len() {
                Some(V::Str(n as u32))
            } else {
                // an unseen string; equal raw values stay equal across holes
                let next = others.len() as u32 + 1;
                Some(V::Str(Syms::other(*others.entry(n).or_insert(next))))
            }
        }
    }
}

fn enumerate(comp: &Compiled, conds: &[GCmp], holes: &[HoleId], max_leaves: usize, z3: &mut Z3) -> Result<(Vec<Leaf>, bool)> {
    for &h in holes {
        let ty = &comp.hole_types[h as usize];
        let sort = if hole_sort(ty) == Sort::Bool { "Bool" } else { "Int" };
        z3.send(&format!("(declare-const h{h} {sort})"))?;
        match ty {
            TypeKind::Int { min, max } | TypeKind::Money { min, max } => {
                if let Some(m) = min {
                    z3.send(&format!("(assert (>= h{h} {}))", int_lit(*m)))?;
                }
                if let Some(m) = max {
                    z3.send(&format!("(assert (<= h{h} {}))", int_lit(*m)))?;
                }
            }
            TypeKind::Enum { values } => {
                let opts: Vec<String> = values.iter().map(|v| format!("(= h{h} {})", comp.syms.intern(v))).collect();
                z3.send(&format!("(assert (or {}))", opts.join(" ")))?;
            }
            TypeKind::Str | TypeKind::Id => {
                // other strings are numbered beyond the known symbols
                z3.send(&format!("(assert (>= h{h} 0))"))?;
            }
            _ => {}
        }
    }
    let exprs: Vec<String> = conds.iter().map(|c| cmp_smt(comp, c)).collect::<Result<_>>()?;
    for (i, e) in exprs.iter().enumerate() {
        z3.send(&format!("(define-fun c{i} () Bool {e})"))?;
    }
    let names: Vec<String> = holes.iter().map(|h| format!("h{h}")).collect();
    let mut leaves = vec![];
    let mut truncated = false;
    let mut pattern = vec![];
    fn dfs(z3: &mut Z3, n: usize, pattern: &mut Vec<bool>, leaves: &mut Vec<Leaf>, max: usize, truncated: &mut bool, names: &[String], holes: &[HoleId], comp: &Compiled) -> Result<()> {
        if leaves.len() >= max || z3.expired() {
            *truncated = true;
            return Ok(());
        }
        let i = pattern.len();
        if i == n {
            let vals = z3.values(names)?;
            let mut other = HashMap::new();
            let mut witness = BTreeMap::new();
            for (h, raw) in holes.iter().zip(vals) {
                if let Some(v) = decode(comp, *h, &raw, &mut other) {
                    witness.insert(*h, v);
                }
            }
            leaves.push(Leaf { pattern: pattern.clone(), witness });
            return Ok(());
        }
        for val in [true, false] {
            z3.push()?;
            z3.send(&format!("(assert {})", if val { format!("c{i}") } else { format!("(not c{i})") }))?;
            if z3.check()? {
                pattern.push(val);
                dfs(z3, n, pattern, leaves, max, truncated, names, holes, comp)?;
                pattern.pop();
            }
            z3.pop()?;
        }
        Ok(())
    }
    if z3.check()? {
        dfs(z3, conds.len(), &mut pattern, &mut leaves, max_leaves, &mut truncated, &names, holes, comp)?;
    }
    Ok((leaves, truncated))
}

struct Ctx<'a> {
    rows: Vec<(Vec<usize>, usize)>,
    holes: Vec<HoleId>,
    costs: Vec<i64>,
    names: Vec<String>,
    memo: HashMap<Vec<usize>, (i64, i64, Node)>,
    exhaustive: bool,
    _p: std::marker::PhantomData<&'a ()>,
}

#[derive(Clone)]
enum Node {
    Ask(usize, Vec<(usize, Node)>),
    Leaf(usize),
    Mixed(Vec<usize>),
}

impl<'a> Ctx<'a> {
    fn solve(&mut self, rows: &[usize]) -> (i64, i64, Node) {
        let key = rows.to_vec();
        if let Some(r) = self.memo.get(&key) {
            return r.clone();
        }
        let outs: BTreeSet<usize> = rows.iter().map(|&r| self.rows[r].1).collect();
        let res = if outs.len() == 1 {
            (0, 0, Node::Leaf(*outs.iter().next().unwrap()))
        } else {
            let mut cands = vec![];
            for (k, _) in self.holes.iter().enumerate() {
                let cls: BTreeSet<usize> = rows.iter().map(|&r| self.rows[r].0[k]).collect();
                if cls.len() > 1 {
                    cands.push(k);
                }
            }
            if cands.is_empty() {
                (0, 0, Node::Mixed(outs.into_iter().collect()))
            } else {
                if !self.exhaustive {
                    // greedy: largest outcome-entropy reduction per cost
                    let score = |k: usize, me: &Self| -> f64 {
                        let mut parts: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
                        for &r in rows {
                            parts.entry(me.rows[r].0[k]).or_default().push(r);
                        }
                        let ent = |rs: &[usize]| -> f64 {
                            let mut c: BTreeMap<usize, f64> = BTreeMap::new();
                            for &r in rs {
                                *c.entry(me.rows[r].1).or_default() += 1.0;
                            }
                            let n = rs.len() as f64;
                            c.values().map(|x| -(x / n) * (x / n).log2()).sum()
                        };
                        let after: f64 = parts.values().map(|p| p.len() as f64 / rows.len() as f64 * ent(p)).sum();
                        (ent(rows) - after) / me.costs[k].max(1) as f64
                    };
                    let mut best = cands[0];
                    let mut bs = f64::MIN;
                    for &k in &cands {
                        let s = score(k, self);
                        if s > bs + 1e-12 {
                            bs = s;
                            best = k;
                        }
                    }
                    cands = vec![best];
                }
                let mut best: Option<(i64, i64, Node, String)> = None;
                for k in cands {
                    let mut parts: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
                    for &r in rows {
                        parts.entry(self.rows[r].0[k]).or_default().push(r);
                    }
                    let mut worst = 0;
                    let mut total = self.costs[k] * rows.len() as i64;
                    let mut kids = vec![];
                    for (cls, part) in parts {
                        let (w, t, n) = self.solve(&part);
                        worst = worst.max(w);
                        total += t;
                        kids.push((cls, n));
                    }
                    let w = worst + self.costs[k];
                    let cand = (w, total, Node::Ask(k, kids), self.names[k].clone());
                    let better = match &best {
                        None => true,
                        Some(b) => (cand.0, cand.1, &cand.3) < (b.0, b.1, &b.3),
                    };
                    if better {
                        best = Some(cand);
                    }
                }
                let b = best.unwrap();
                (b.0, b.1, b.2)
            }
        };
        self.memo.insert(key, res.clone());
        res
    }
}

/// Tuples of `preds` that are true in at least one consistent answer to the unanswered holes.
/// The possible model over-approximates (it may join conclusions of different answers);
/// this enumerates the answers with z3 and keeps only what some answer really produces.
/// None when there is nothing to refine or too many answers to enumerate.
/// Conditions that matter for `roots`, in a stable order.
fn cone(s: &Session, comp: &Compiled, base: &[Option<V>], env: &Model, roots: &[(PredId, u32)]) -> Vec<GCmp> {
    let none = HashSet::new();
    let limits = s.limits();
    comp.relevant_conds(&EvalCfg { holes: base, disabled: &none, ext: &s.ext, limits: &limits }, env, roots).into_iter().collect()
}

fn all_rows(env: &Model, preds: &[PredId]) -> Vec<(PredId, u32)> {
    let p = env.possible();
    preds.iter().flat_map(|&pr| (0..p.rels[pr as usize].tuples.len() as u32).map(move |i| (pr, i))).collect()
}

pub fn refine(s: &Session, comp: &Compiled, base: &[Option<V>], env: &Model, preds: &[PredId]) -> Option<Refined> {
    env.p.as_ref()?;
    if !comp.stratified {
        return None;
    }
    let conds = cone(s, comp, base, env, &all_rows(env, preds));
    let mut vars: BTreeSet<HoleId> = BTreeSet::new();
    conds.iter().for_each(|c| vars.extend(holes_of(c)));
    let vars: Vec<HoleId> = vars.into_iter().collect();
    let mut z3 = Z3::start(s.limits().deadline).ok()?;
    let (leaves, truncated) = enumerate(comp, &conds, &vars, 512, &mut z3).ok()?;
    drop(z3);
    if truncated {
        return None;
    }
    let none = HashSet::new();
    let parts: Vec<Option<Refined>> = leaves
        .par_iter()
        .map(|leaf| {
            let mut hv = base.to_vec();
            for (h, v) in &leaf.witness {
                hv[*h as usize] = Some(*v);
            }
            let m = s.eval(comp, &hv, &none).ok()?;
            let mut r: Refined = HashMap::new();
            for &p in preds {
                r.entry(p).or_default().extend(m.c.rels[p as usize].tuples.iter().cloned());
            }
            Some(r)
        })
        .collect();
    let mut out: Refined = HashMap::new();
    for p in parts {
        for (k, v) in p? {
            out.entry(k).or_default().extend(v);
        }
    }
    Some(out)
}

pub fn abduce(s: &Session, target: &Atom) -> Result<AbduceOut> {
    let comp = s.compile(Some(target), true)?;
    let g = goal(&comp, target)?;
    // resolvers first
    let mut answers = s.answers.clone();
    let mut resolved = BTreeMap::new();
    for &h in &comp.holes_used {
        let name = &comp.holes[h as usize];
        if answers.contains_key(name) {
            continue;
        }
        let kh = &s.kb.holes[name];
        if let Some(r) = &kh.decl.resolver {
            let got = match &s.frozen_resolved {
                Some(fz) => fz.get(name).cloned(),
                None => resolve_hole(r, name, &kh.ty, &s.ext.exec)?,
            };
            if let Some(v) = got {
                s.resolved.lock().unwrap().insert(name.clone(), v.clone());
                check_value(&kh.ty, &v)?;
                resolved.insert(comp.hole_short(h), crate::syntax::value_text(&v));
                answers.insert(name.clone(), v);
            }
        }
    }
    let base_holes = comp.hole_values(&answers)?;
    let none = HashSet::new();
    let env = s.eval(&comp, &base_holes, &none)?;
    let mut partial = env.partial.clone();
    let unknown: Vec<HoleId> = env.unknown_holes.iter().copied().collect();
    // only conditions that can change the outcome: goal instances, their confirmation copies, hard violations
    let conds: Vec<GCmp> = if unknown.is_empty() || !comp.stratified {
        env.conds.iter().cloned().collect()
    } else {
        let mut roots: Vec<(PredId, u32)> = g.matches(&comp, env.possible()).into_iter().map(|i| (g.pred, i)).collect();
        let mut preds: Vec<PredId> = comp.free.get(&g.pred).into_iter().copied().collect();
        preds.extend(comp.viol.iter().filter(|(ci, _)| s.kb.constraints[**ci].c.hard).map(|(_, v)| v.0));
        roots.extend(all_rows(&env, &preds));
        cone(s, &comp, &base_holes, &env, &roots)
    };
    let mut out = AbduceOut {
        status: "ok".into(),
        goal: g.text.clone(),
        determined: false,
        outcome: None,
        questions: vec![],
        unneeded: vec![],
        resolved,
        tree: None,
        branches: vec![],
        worst_case_cost: 0,
        heuristic: false,
        smt_checks: 0,
        partial_reason: None,
    };
    if unknown.is_empty() || conds.is_empty() {
        out.determined = true;
        out.unneeded = unknown.iter().map(|h| comp.hole_short(*h)).collect();
        out.outcome = Some(outcome(s.kb, &comp, &env, &g));
        out.status = if partial.is_some() { "partial".into() } else { "ok".into() };
        out.partial_reason = partial;
        return Ok(out);
    }
    let mut in_conds: BTreeSet<HoleId> = BTreeSet::new();
    for c in &conds {
        in_conds.extend(holes_of(c));
    }
    let vars: Vec<HoleId> = in_conds.iter().copied().collect();
    let max_leaves = s.budget.max_nodes.unwrap_or(4096) as usize;
    let mut z3 = Z3::start(s.limits().deadline)?;
    let (leaves, truncated) = enumerate(&comp, &conds, &vars, max_leaves, &mut z3)?;
    out.smt_checks = z3.checks;
    let expired = z3.expired();
    drop(z3);
    if truncated {
        partial = Some(if expired { ls("time limit reached; only part of the branches were explored", "時間の上限に達したため、分岐を途中までしか調べていません").to_string() } else { l!("too many branches; stopped at {max_leaves}" / "分岐が多すぎるため {max_leaves} 通りで打ち切りました") });
    }
    // evaluate every pattern
    let results: Vec<Result<Outcome>> = leaves
        .par_iter()
        .map(|leaf| {
            let mut hv = base_holes.clone();
            for (h, v) in &leaf.witness {
                hv[*h as usize] = Some(*v);
            }
            let m = s.eval(&comp, &hv, &none)?;
            Ok(outcome(s.kb, &comp, &m, &g))
        })
        .collect();
    let outs: Vec<Outcome> = results.into_iter().collect::<Result<_>>()?;
    let mut outcome_ids: Vec<Outcome> = vec![];
    let mut leaf_out = vec![];
    for o in &outs {
        let id = match outcome_ids.iter().position(|x| x == o) {
            Some(i) => i,
            None => {
                outcome_ids.push(o.clone());
                outcome_ids.len() - 1
            }
        };
        leaf_out.push(id);
    }
    // raw classes per hole: truth of the comparisons that mention only that hole
    let mut own_of: Vec<Vec<usize>> = vec![];
    let mut raw_keys: Vec<Vec<Vec<bool>>> = vec![];
    let mut leaf_raw: Vec<Vec<usize>> = vec![vec![]; leaves.len()];
    for &h in &vars {
        let own: Vec<usize> = conds.iter().enumerate().filter(|(_, c)| holes_of(c) == BTreeSet::from([h])).map(|(i, _)| i).collect();
        let mut keys: Vec<Vec<bool>> = vec![];
        for (li, leaf) in leaves.iter().enumerate() {
            let key: Vec<bool> = own.iter().map(|&i| leaf.pattern[i]).collect();
            let idx = match keys.iter().position(|k| *k == key) {
                Some(i) => i,
                None => {
                    keys.push(key);
                    keys.len() - 1
                }
            };
            leaf_raw[li].push(idx);
        }
        own_of.push(own);
        raw_keys.push(keys);
    }
    // merge answers of a hole that lead to the same outcomes whatever the other holes are
    let nh = vars.len();
    let mut group: Vec<Vec<usize>> = raw_keys.iter().map(|k| (0..k.len()).collect()).collect();
    loop {
        let mut changed = false;
        for k in 0..nh {
            let mut sig: BTreeMap<usize, BTreeSet<(Vec<usize>, usize)>> = BTreeMap::new();
            for (li, cls) in leaf_raw.iter().enumerate() {
                let others: Vec<usize> = (0..nh).filter(|&j| j != k).map(|j| group[j][cls[j]]).collect();
                sig.entry(group[k][cls[k]]).or_default().insert((others, leaf_out[li]));
            }
            let mut rep: BTreeMap<&BTreeSet<(Vec<usize>, usize)>, usize> = BTreeMap::new();
            let mut remap: HashMap<usize, usize> = HashMap::new();
            for (g, sg) in &sig {
                let r = *rep.entry(sg).or_insert(*g);
                if r != *g {
                    changed = true;
                }
                remap.insert(*g, r);
            }
            for x in group[k].iter_mut() {
                if let Some(r) = remap.get(x) {
                    *x = *r;
                }
            }
        }
        if !changed {
            break;
        }
    }
    // dense numbering and descriptions
    let mut cls_desc: Vec<Vec<(Vec<bool>, String, String)>> = vec![];
    let mut leaf_cls: Vec<Vec<usize>> = vec![vec![]; leaves.len()];
    for (k, &h) in vars.iter().enumerate() {
        let mut ids: Vec<usize> = vec![];
        for cls in &leaf_raw {
            let g = group[k][cls[k]];
            if !ids.contains(&g) {
                ids.push(g);
            }
        }
        let own = &own_of[k];
        let common = |g: usize| -> Vec<Option<bool>> {
            (0..own.len())
                .map(|i| {
                    let vals: BTreeSet<bool> = raw_keys[k].iter().enumerate().filter(|(r, _)| group[k][*r] == g).map(|(_, key)| key[i]).collect();
                    if vals.len() == 1 {
                        vals.into_iter().next()
                    } else {
                        None
                    }
                })
                .collect()
        };
        let commons: Vec<Vec<Option<bool>>> = ids.iter().map(|&g| common(g)).collect();
        let lit = |i: usize, t: bool| -> String {
            let c = &conds[own[i]];
            let c2 = if t { c.clone() } else { GCmp { op: c.op.negate(), l: c.l.clone(), r: c.r.clone() } };
            comp.gcmp_text(&c2)
        };
        let mut classes = vec![];
        for (gi, &g) in ids.iter().enumerate() {
            let mine = &commons[gi];
            let disc: Vec<String> = (0..own.len())
                .filter_map(|i| {
                    let v = mine[i]?;
                    let differs = commons.iter().enumerate().any(|(gj, o)| gj != gi && o[i] == Some(!v));
                    differs.then(|| lit(i, v))
                })
                .collect();
            let all: Vec<String> = (0..own.len()).filter_map(|i| mine[i].map(|v| lit(i, v))).collect();
            let li = leaf_raw.iter().position(|c| group[k][c[k]] == g).unwrap();
            let ex = leaves[li].witness.get(&h).map(|v| comp.syms.show(*v)).unwrap_or_default();
            let desc = if matches!(comp.hole_types[h as usize], TypeKind::Bool) && ids.len() == 2 {
                ex.clone()
            } else if !disc.is_empty() {
                disc.join(ls(" and ", " かつ "))
            } else if !all.is_empty() {
                all.join(ls(" and ", " かつ "))
            } else {
                ls("other", "その他").into()
            };
            classes.push((vec![], desc, ex));
        }
        for (li, cls) in leaf_raw.iter().enumerate() {
            let g = group[k][cls[k]];
            leaf_cls[li].push(ids.iter().position(|x| *x == g).unwrap());
        }
        cls_desc.push(classes);
    }
    let relevant: Vec<usize> = (0..vars.len()).filter(|&k| cls_desc[k].len() > 1).collect();
    let rows: Vec<(Vec<usize>, usize)> = leaf_cls.iter().zip(&leaf_out).map(|(c, o)| (relevant.iter().map(|&k| c[k]).collect(), *o)).collect();
    let costs: Vec<i64> = relevant.iter().map(|&k| s.kb.holes[&comp.holes[vars[k] as usize]].decl.cost).collect();
    let names: Vec<String> = relevant.iter().map(|&k| comp.hole_short(vars[k])).collect();
    let mut ctx = Ctx { rows, holes: relevant.iter().map(|&k| vars[k]).collect(), costs: costs.clone(), names: names.clone(), memo: HashMap::new(), exhaustive: relevant.len() <= 10, _p: Default::default() };
    let all: Vec<usize> = (0..leaves.len()).collect();
    let (worst, _, root) = if leaves.is_empty() { (0, 0, Node::Mixed(vec![])) } else { ctx.solve(&all) };
    out.worst_case_cost = worst;
    out.heuristic = !ctx.exhaustive && !leaves.is_empty();
    fn build(n: &Node, rel: &[usize], cls: &[Vec<(Vec<bool>, String, String)>], names: &[String], costs: &[i64], outs: &[Outcome], order: &mut Vec<usize>) -> Tree {
        match n {
            Node::Leaf(o) => Tree::Outcome { outcome: outs[*o].clone() },
            Node::Mixed(os) => Tree::Mixed { outcomes: os.iter().map(|o| outs[*o].clone()).collect() },
            Node::Ask(k, kids) => {
                if !order.contains(k) {
                    order.push(*k);
                }
                Tree::Ask {
                    hole: names[*k].clone(),
                    cost: costs[*k],
                    branches: kids
                        .iter()
                        .map(|(c, nn)| {
                            let (_, d, ex) = &cls[rel[*k]][*c];
                            TreeBranch { answer: d.clone(), example: ex.clone(), next: build(nn, rel, cls, names, costs, outs, order) }
                        })
                        .collect(),
                }
            }
        }
    }
    let mut order = vec![];
    let tree = build(&root, &relevant, &cls_desc, &names, &costs, &outcome_ids, &mut order);
    // breadth-first order of first appearance
    let mut bfs = vec![];
    let mut q = std::collections::VecDeque::from([&root]);
    while let Some(n) = q.pop_front() {
        if let Node::Ask(k, kids) = n {
            if !bfs.contains(k) {
                bfs.push(*k);
            }
            kids.iter().for_each(|(_, c)| q.push_back(c));
        }
    }
    for k in bfs {
        let h = vars[relevant[k]];
        let kh = &s.kb.holes[&comp.holes[h as usize]];
        out.questions.push(Question {
            hole: names[k].clone(),
            prompt: kh.decl.ask.clone().unwrap_or_default(),
            cost: kh.decl.cost,
            ty: kh.decl.ty.clone(),
            classes: cls_desc[relevant[k]].iter().map(|c| c.1.clone()).collect(),
        });
    }
    let asked: BTreeSet<String> = out.questions.iter().map(|q| q.hole.clone()).collect();
    out.unneeded = unknown.iter().map(|h| comp.hole_short(*h)).filter(|n| !asked.contains(n)).collect();
    out.determined = outcome_ids.len() == 1;
    if out.determined {
        out.outcome = Some(outcome_ids[0].clone());
    } else {
        out.tree = Some(tree);
    }
    for (li, leaf) in leaves.iter().enumerate() {
        let mut answers = BTreeMap::new();
        for (k, &h) in vars.iter().enumerate() {
            if cls_desc[k].len() > 1 {
                answers.insert(comp.hole_short(h), cls_desc[k][leaf_cls[li][k]].1.clone());
            }
        }
        let _ = &leaf.witness;
        out.branches.push(Branch { answers, outcome: outs[li].clone() });
    }
    out.branches.sort_by(|a, b| a.answers.cmp(&b.answers));
    out.branches.dedup_by(|a, b| a.answers == b.answers && a.outcome == b.outcome);
    if partial.is_some() {
        out.status = "partial".into();
    }
    out.partial_reason = partial;
    Ok(out)
}

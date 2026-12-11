//! `diagnose`: minimal conflict sets (MUS, deletion filter on the native kernel),
//! minimal corrections (MCS, clingo optimisation) and why-not explanations.

use crate::lang::ls;
use crate::asp::{self, Relax};
use crate::engine::*;
use crate::ir::*;
use crate::kb::{ItemIdx, Kb};
use crate::ops::*;
use crate::syntax::atom_text;
use anyhow::Result;
use serde::Serialize;
use std::collections::{BTreeSet, HashSet};
use std::time::Instant;
use schemars::JsonSchema;

#[derive(Serialize, Clone, JsonSchema)]
pub struct ItemRef {
    pub id: String,
    pub kind: String,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub authority: Option<String>,
    pub relaxable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub src: Option<Source>,
}

#[derive(Serialize, JsonSchema)]
pub struct Conflict {
    pub violation: String,
    pub constraint: String,
    pub mus: Vec<ItemRef>,
    pub proof: ProofNode,
}

#[derive(Serialize, JsonSchema)]
pub struct Correction {
    pub remove: Vec<ItemRef>,
    pub cost: i64,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub soft_penalty: Vec<i64>,
}

#[derive(Serialize, JsonSchema)]
pub struct Attempt {
    pub rule: String,
    pub stopped_at: String,
    pub reason: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub blockers: Vec<ProofNode>,
}

#[derive(Serialize, JsonSchema)]
pub struct GoalDiag {
    pub goal: String,
    pub holds: String,
    pub why_not: Vec<Attempt>,
    pub corrections: Vec<Correction>,
    pub removal_insufficient: bool,
}

#[derive(Serialize, JsonSchema)]
pub struct DiagnoseOut {
    pub status: String,
    pub consistent: bool,
    pub conflicts: Vec<Conflict>,
    pub corrections: Vec<Correction>,
    pub soft_violations: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub goal: Option<GoalDiag>,
    pub unanswered_holes: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub partial_reason: Option<String>,
}

fn item_ref(kb: &Kb, id: &str) -> ItemRef {
    match kb.index.get(id) {
        Some(ItemIdx::Fact(i)) => {
            let f = &kb.facts[*i];
            ItemRef { id: id.into(), kind: "fact".into(), text: atom_text(&f.fact.atom), authority: Some(kb.level_name(f.level)), relaxable: true, src: f.fact.meta.src.clone() }
        }
        Some(ItemIdx::Assume(i)) => {
            let a = &kb.assumes[*i];
            ItemRef { id: id.into(), kind: "assume".into(), text: atom_text(&a.a.atom), authority: Some(format!("by {}", a.a.by)), relaxable: true, src: a.a.meta.src.clone() }
        }
        Some(ItemIdx::Rule(i)) => {
            let r = &kb.rules[*i];
            ItemRef {
            id: id.into(),
            kind: "rule".into(),
            text: l!("{}{} ({})" / "{}{}（{}）", if r.rule.sealed { "sealed " } else { "" }, r.id, atom_text(&r.rule.head)),
            authority: Some(r.rule.authority.clone()),
                relaxable: !r.rule.sealed && !r.bridge,
                src: r.rule.meta.src.clone(),
            }
        }
        None => ItemRef { id: id.into(), kind: "other".into(), text: id.into(), authority: None, relaxable: false, src: None },
    }
}

fn cost(kb: &Kb, id: &str) -> i64 {
    match kb.index.get(id) {
        Some(ItemIdx::Assume(i)) => {
            if kb.assumes[*i].a.confirmed {
                3
            } else {
                1
            }
        }
        Some(ItemIdx::Fact(_)) => 5,
        Some(ItemIdx::Rule(i)) => 10 + 10 * kb.rules[*i].level as i64,
        None => 100,
    }
}

fn universe(comp: &Compiled) -> Vec<String> {
    let mut u: BTreeSet<String> = comp.base.iter().map(|b| b.item.clone()).collect();
    u.extend(comp.rules.iter().filter_map(|r| r.item.clone()));
    u.into_iter().collect()
}

fn corrections(kb: &Kb, sets: Vec<(Vec<String>, i64, Vec<i64>)>) -> Vec<Correction> {
    sets.into_iter()
        .map(|(ids, cost, pen)| {
            // costs: [repair, soft levels..., priority tie-break]
            let n = pen.len().saturating_sub(1);
            Correction { remove: ids.iter().map(|i| item_ref(kb, i)).collect(), cost, soft_penalty: pen.into_iter().take(n).skip(1).collect() }
        })
        .collect()
}

pub fn diagnose(s: &Session, target: Option<&Atom>) -> Result<DiagnoseOut> {
    let comp = s.compile(target, true)?;
    let holes = comp.hole_values(&s.answers)?;
    let none = HashSet::new();
    let model = s.eval(&comp, &holes, &none)?;
    let pc = s.proofs(&comp, &holes);
    let uni = universe(&comp);
    let deadline = s.budget.timeout_ms.map(|t| s.started + std::time::Duration::from_millis(t));
    let mut partial = model.partial.clone();
    let timed_out = |p: &mut Option<String>| -> bool {
        if deadline.map_or(false, |d| Instant::now() > d) {
            *p = Some(ls("time limit reached; the result is partial", "時間の上限に達したため、途中までの結果です").into());
            true
        } else {
            false
        }
    };
    let mut out = DiagnoseOut { status: "ok".into(), consistent: true, conflicts: vec![], corrections: vec![], soft_violations: vec![], goal: None, unanswered_holes: unanswered(&comp, &model), partial_reason: None };
    // conflicts: certain hard violations
    let holds_without = |disabled: &HashSet<String>, p: PredId, t: &[V]| -> Result<bool> {
        let m = s.eval(&comp, &holes, disabled)?;
        Ok(m.c.rels[p as usize].get(t).is_some())
    };
    for (ci, (p, _)) in &comp.viol {
        let k = &s.kb.constraints[*ci];
        let rel = &model.c.rels[*p as usize];
        for (i, t) in rel.tuples.iter().enumerate() {
            let text = viol_text(s.kb, &comp, *ci, t);
            if !k.c.hard {
                out.soft_violations.push(text);
                continue;
            }
            out.consistent = false;
            if out.conflicts.len() >= 20 || timed_out(&mut partial) {
                continue;
            }
            let proof = pc.proof(&model.c, *p, i as u32);
            let mut support = BTreeSet::new();
            proof.items(&mut support);
            // start from the proof's support when it alone still conflicts, else from everything
            let only = |keep: &BTreeSet<String>| -> HashSet<String> { uni.iter().filter(|x| !keep.contains(*x)).cloned().collect() };
            let mut set: Vec<String> = if holds_without(&only(&support), *p, t)? { support.into_iter().collect() } else { uni.clone() };
            let mut j = 0;
            while j < set.len() {
                if timed_out(&mut partial) {
                    break;
                }
                let mut trial: BTreeSet<String> = set.iter().cloned().collect();
                trial.remove(&set[j]);
                if holds_without(&only(&trial), *p, t)? {
                    set.remove(j);
                } else {
                    j += 1;
                }
            }
            out.conflicts.push(Conflict { violation: text, constraint: k.id.clone(), mus: set.iter().map(|x| item_ref(s.kb, x)).collect(), proof });
        }
    }
    let prio = |x: &str| match s.kb.index.get(x) {
        Some(ItemIdx::Rule(i)) => s.kb.rules[*i].rule.priority,
        _ => 0,
    };
    let relax = Relax { items: uni.iter().filter(|x| item_ref(s.kb, x).relaxable).map(|x| (x.clone(), cost(s.kb, x), prio(x))).collect() };
    let mut hard = String::new();
    let mut soft = vec![];
    for (ci, (p, vars)) in &comp.viol {
        let k = &s.kb.constraints[*ci];
        if k.c.hard {
            hard.push_str(&asp::integrity_for(*p, vars.len()));
        } else {
            soft.push((*p, k.c.weight, asp::soft_level(k.level, k.c.priority)));
        }
    }
    let remaining = deadline.map(|d| d.saturating_duration_since(Instant::now()).as_millis() as u64);
    if !out.consistent {
        let lim = s.limits();
        let r = asp::mcs(&comp, &EvalCfg { holes: &holes, disabled: &none, ext: &s.ext, limits: &lim }, &relax, &hard, &soft, 5, remaining)?;
        if r.partial {
            partial.get_or_insert_with(|| ls("could not confirm that the repairs are minimal", "最小の修正案かどうかを確かめきれませんでした").into());
        }
        out.corrections = corrections(s.kb, r.sets);
    }
    if let Some(t) = target {
        let g = goal(&comp, t)?;
        let certain = !g.matches(&comp, &model.c).is_empty();
        let possible = !g.matches(&comp, model.possible()).is_empty();
        let mut gd = GoalDiag { goal: g.text.clone(), holds: if certain { "true".into() } else if possible { "unknown".into() } else { "false".into() }, why_not: vec![], corrections: vec![], removal_insufficient: false };
        if !certain {
            gd.why_not = why_not(s, &comp, &model, &g, &holes);
            let lim = s.limits();
            let extra = format!("__goal :- {}.\n:- not __goal.\n{hard}", asp::atom_pattern(&comp, g.pred, &g.pattern));
            let r = asp::mcs(&comp, &EvalCfg { holes: &holes, disabled: &none, ext: &s.ext, limits: &lim }, &relax, &extra, &soft, 5, remaining)?;
            gd.removal_insufficient = r.unsat;
            gd.corrections = corrections(s.kb, r.sets);
        }
        out.goal = Some(gd);
    }
    if partial.is_some() {
        out.status = "partial".into();
    }
    out.partial_reason = partial;
    Ok(out)
}

fn eval_term(comp: &Compiled, t: &CTerm, b: &[Option<V>], holes: &[Option<V>]) -> Result<Option<V>, HoleId> {
    match t {
        CTerm::Var(v) => Ok(b[*v as usize]),
        CTerm::Const(c) => Ok(Some(*c)),
        CTerm::Hole(h) => holes.get(*h as usize).copied().flatten().map(Some).ok_or(*h),
        CTerm::Arith(op, l, r) => {
            let (x, y) = (eval_term(comp, l, b, holes)?, eval_term(comp, r, b, holes)?);
            Ok(match (x, y) {
                (Some(x), Some(y)) => arith_pub(*op, x, y),
                _ => None,
            })
        }
    }
}

fn pattern_text(comp: &Compiled, a: &CAtom, b: &[Option<V>], names: &[String]) -> String {
    let args: Vec<String> = a
        .args
        .iter()
        .map(|t| match t {
            CTerm::Var(v) => b[*v as usize].map(|x| comp.syms.show(x)).unwrap_or_else(|| {
                let n = &names[*v as usize];
                if n.starts_with("_G") {
                    "_".into()
                } else {
                    n.clone()
                }
            }),
            CTerm::Const(c) => comp.syms.show(*c),
            _ => "…".into(),
        })
        .collect();
    if args.is_empty() {
        comp.display_pred(a.pred).to_string()
    } else {
        format!("{}({})", comp.display_pred(a.pred), args.join(", "))
    }
}

/// For each rule that could conclude the goal: the first condition no binding gets past.
pub fn why_not(s: &Session, comp: &Compiled, model: &Model, g: &Goal, holes: &[Option<V>]) -> Vec<Attempt> {
    let pc = s.proofs(comp, holes);
    let db = &model.c;
    let mut out = vec![];
    for r in comp.rules.iter().filter(|r| r.head.pred == g.pred && !r.copy) {
        let mut b0 = vec![None; r.var_names.len()];
        let mut ok = true;
        for (t, p) in r.head.args.iter().zip(&g.pattern) {
            if let (CTerm::Var(v), Some(x)) = (t, p) {
                match b0[*v as usize] {
                    Some(cur) if cur != *x => ok = false,
                    _ => b0[*v as usize] = Some(*x),
                }
            } else if let (CTerm::Const(c), Some(x)) = (t, p) {
                if c != x {
                    ok = false;
                }
            }
        }
        if !ok {
            continue;
        }
        let mut binds = vec![b0];
        let mut stop: Option<Attempt> = None;
        for l in &r.body {
            let mut next = vec![];
            let mut blockers = vec![];
            let mut unknown = BTreeSet::new();
            for b in &binds {
                match l {
                    CLit::Pos(a) => {
                        if comp.preds[a.pred as usize].external {
                            let pattern: Vec<Option<V>> = a.args.iter().map(|t| eval_term(comp, t, b, holes).ok().flatten()).collect();
                            for (_, t) in s.ext.fetch(&comp.preds[a.pred as usize].name, &pattern) {
                                if let Some(nb) = unify(a, &t, b) {
                                    next.push(nb);
                                }
                            }
                        } else {
                            for t in &db.rels[a.pred as usize].tuples {
                                if let Some(nb) = unify(a, t, b) {
                                    next.push(nb);
                                }
                            }
                        }
                    }
                    CLit::Neg(a) => {
                        let t: Option<Vec<V>> = a.args.iter().map(|x| eval_term(comp, x, b, holes).ok().flatten()).collect();
                        let Some(t) = t else { continue };
                        match db.rels[a.pred as usize].get(&t) {
                            Some(i) => {
                                if blockers.len() < 3 {
                                    blockers.push(pc.proof(db, a.pred, i));
                                }
                            }
                            None => next.push(b.clone()),
                        }
                    }
                    CLit::Cmp(op, x, y) => match (eval_term(comp, x, b, holes), eval_term(comp, y, b, holes)) {
                        (Ok(Some(x)), Ok(Some(y))) => {
                            if compare(&comp.syms, *op, x, y) {
                                next.push(b.clone());
                            }
                        }
                        (Err(h), _) | (_, Err(h)) => {
                            unknown.insert(h);
                        }
                        _ => {}
                    },
                    CLit::Bind(v, t) => {
                        if let Ok(Some(x)) = eval_term(comp, t, b, holes) {
                            let mut nb = b.clone();
                            nb[*v as usize] = Some(x);
                            next.push(nb);
                        }
                    }
                }
                if next.len() > 10_000 {
                    break;
                }
            }
            if next.is_empty() {
                let b = binds.first().cloned().unwrap_or_default();
                let (at, reason) = match l {
                    CLit::Pos(a) => {
                        let at = pattern_text(comp, a, &b, &r.var_names);
                        let name = &comp.preds[a.pred as usize].name;
                        let expired: Vec<String> = s
                            .kb
                            .facts
                            .iter()
                            .filter(|f| &f.fact.atom.pred == name && comp.excluded_by_time.contains(&f.id))
                            .filter(|f| {
                                f.fact.atom.args.iter().zip(&a.args).all(|(t, ct)| match (t, ct) {
                                    (Term::Const { value }, CTerm::Var(v)) => b[*v as usize].map_or(true, |x| comp.syms.to_v(value).ok() == Some(x)),
                                    (Term::Const { value }, CTerm::Const(c)) => comp.syms.to_v(value).ok() == Some(*c),
                                    _ => true,
                                })
                            })
                            .map(|f| {
                                let v = f.fact.meta.valid.clone().unwrap_or_default();
                                l!("{} (valid {}..{})" / "{}（有効 {}〜{}）", atom_text(&f.fact.atom), v.from.unwrap_or_default(), v.to.unwrap_or_default())
                            })
                            .collect();
                        let reason = if expired.is_empty() { ls("no matching fact or conclusion", "当てはまる事実・結論がありません").to_string() } else { l!("matching facts are outside their validity period: {}" / "当てはまる事実は有効期間外です: {}", expired.join(ls(", ", "、"))) };
                        (at, reason)
                    }
                    CLit::Neg(a) => (format!("unless {}", pattern_text(comp, a, &b, &r.var_names)), ls("an exception (unless) holds", "例外（unless）が成り立っています").to_string()),
                    CLit::Cmp(op, x, y) => {
                        let tt = |t: &CTerm| match t {
                            CTerm::Hole(h) => comp.hole_short(*h),
                            other => eval_term(comp, other, &b, holes).ok().flatten().map(|v| comp.syms.show(v)).unwrap_or_else(|| "…".into()),
                        };
                        let txt = format!("{} {} {}", tt(x), op.symbol(), tt(y));
                        if unknown.is_empty() {
                            (txt, ls("the condition does not hold", "条件が成り立ちません").into())
                        } else {
                            (txt, l!("{} is unanswered" / "{} が未回答です", unknown.iter().map(|h| comp.hole_short(*h)).collect::<Vec<_>>().join(", ")))
                        }
                    }
                    CLit::Bind(..) => (ls("computation", "計算").into(), ls("the value cannot be computed", "値を計算できません").into()),
                };
                stop = Some(Attempt { rule: r.id.clone(), stopped_at: at, reason, blockers });
                break;
            }
            binds = next;
        }
        if let Some(a) = stop {
            out.push(a);
        }
    }
    out
}

fn unify(a: &CAtom, t: &[V], b: &[Option<V>]) -> Option<Vec<Option<V>>> {
    let mut nb = b.to_vec();
    for (x, v) in a.args.iter().zip(t) {
        match x {
            CTerm::Var(i) => match nb[*i as usize] {
                Some(cur) if cur != *v => return None,
                Some(_) => {}
                None => nb[*i as usize] = Some(*v),
            },
            CTerm::Const(c) => {
                if c != v {
                    return None;
                }
            }
            _ => return None,
        }
    }
    Some(nb)
}

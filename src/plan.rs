//! Actions: verify_plan (check a proposed sequence step by step) and plan (least-cost sequence to a goal).
//! A state is the set of facts; an action removes `del` and adds `add`, then everything is re-derived.
//! Hard constraints are invariants: a step may not introduce a violation that the start state did not have.

use crate::lang::ls;
use crate::contract::{Code, CodeExt};
use crate::diagnose::{why_not, Attempt};
use crate::engine::*;
use crate::ir::*;
use crate::kb::{KAction, KFact, Kb};
use crate::ops::*;
use crate::syntax::atom_text;
use anyhow::Result;
use serde::Serialize;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashSet};
use schemars::JsonSchema;

#[derive(Serialize, Clone, JsonSchema)]
pub struct ViolOut {
    pub instance: String,
    pub constraint: String,
    /// true / unknown
    pub truth: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proof: Option<ProofNode>,
}

#[derive(Serialize, JsonSchema)]
pub struct StepOut {
    pub step: usize,
    pub call: String,
    pub action: String,
    pub cost: i64,
    /// true / false / unknown
    pub pre: String,
    pub requires_confirmation: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proof: Option<ProofNode>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub why_not: Vec<Attempt>,
    pub added: Vec<String>,
    pub removed: Vec<String>,
    pub new_violations: Vec<ViolOut>,
    pub resolved_violations: Vec<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct GoalOut {
    pub goal: String,
    pub holds: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proof: Option<ProofNode>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub why_not: Vec<Attempt>,
}

#[derive(Serialize, JsonSchema)]
pub struct VerifyOut {
    pub status: String,
    /// ok / ng / unknown
    pub verdict: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failed_at: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub steps: Vec<StepOut>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub goal: Option<GoalOut>,
    pub initial_violations: Vec<String>,
    pub total_cost: i64,
    pub requires_confirmation: bool,
    pub unanswered_holes: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub partial_reason: Option<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct PlanOut {
    pub status: String,
    pub goal: String,
    pub found: bool,
    pub steps: Vec<String>,
    pub cost: i64,
    pub explored: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trace: Option<VerifyOut>,
}

/// A ground action call.
struct Call {
    act: KAction,
    args: Vec<Value>,
    text: String,
}

fn call(kb: &Kb, a: &Atom) -> Result<Call> {
    let act = kb.find_action(&a.pred).code(Code::InvalidGoal)?.clone();
    if a.args.len() != act.a.params.len() {
        bail_code!(Code::InvalidGoal, "{} takes {} argument(s) ({})" / "{} の引数は {} 個です（{}）", act.id, act.a.params.len(), act.a.params.join(", "));
    }
    let mut args = vec![];
    for t in &a.args {
        match t {
            Term::Const { value } => args.push(value.clone()),
            _ => bail_code!(Code::InvalidGoal, "{}: action arguments must be values" / "{}: 行動の引数には値を書いてください", atom_text(a)),
        }
    }
    let text = atom_text(&Atom { pred: act.id.clone(), args: a.args.clone() });
    Ok(Call { act, args, text })
}

fn ground(a: &Atom, params: &[String], args: &[Value]) -> Atom {
    Atom {
        pred: a.pred.clone(),
        args: a
            .args
            .iter()
            .map(|t| match t {
                Term::Var { name } => Term::Const { value: params.iter().position(|p| p == name).map(|i| args[i].clone()).unwrap_or(Value::Bool(false)) },
                other => other.clone(),
            })
            .collect(),
    }
}

/// Applies the effects; returns (added, removed) as text.
fn apply(kb: &mut Kb, c: &Call, step: usize) -> (Vec<String>, Vec<String>) {
    let (mut added, mut removed) = (vec![], vec![]);
    for d in &c.act.a.del {
        let t = atom_text(&ground(d, &c.act.a.params, &c.args));
        let before = kb.facts.len() + kb.assumes.len();
        kb.facts.retain(|f| atom_text(&f.fact.atom) != t);
        kb.assumes.retain(|a| atom_text(&a.a.atom) != t);
        if kb.facts.len() + kb.assumes.len() < before {
            removed.push(t);
        }
    }
    for x in &c.act.a.add {
        let atom = ground(x, &c.act.a.params, &c.args);
        let t = atom_text(&atom);
        let auth = c.act.a.authority.clone().unwrap_or_else(|| "team_rule".into());
        let level = kb.level(&auth).unwrap_or(0);
        // already there with at least this authority: nothing changes; otherwise the stronger copy replaces it
        if kb.facts.iter().any(|f| atom_text(&f.fact.atom) == t && f.level >= level) {
            continue;
        }
        kb.facts.retain(|f| atom_text(&f.fact.atom) != t);
        let meta = Meta { src: Some(Source { source_id: "plan".into(), location: Some(format!("step{step} {}", c.text)), license: None }), ..Default::default() };
        kb.facts.push(KFact { id: format!("plan:{step}:{t}"), module: c.act.module.clone(), fact: Fact { atom, authority: Some(auth), meta }, level });
        added.push(t);
    }
    kb.reindex();
    (added, removed)
}

fn state_key(kb: &Kb) -> Vec<String> {
    let mut v: Vec<String> = kb.facts.iter().map(|f| format!("{}@{}", atom_text(&f.fact.atom), f.level)).chain(kb.assumes.iter().map(|a| format!("?{}", atom_text(&a.a.atom)))).collect();
    v.sort();
    v
}

/// One evaluated state.
struct State<'s> {
    s: Session<'s>,
    comp: Compiled,
    holes: Vec<Option<V>>,
    model: Model,
}

fn eval<'s>(s0: &Session, kb: &'s Kb, goal: Option<&Atom>) -> Result<State<'s>> {
    let s = s0.with_kb(kb);
    let mut targets: Vec<String> = kb.actions.iter().map(|a| a.pre_pred.clone()).collect();
    if let Some(g) = goal {
        targets.push(g.pred.clone());
    }
    let comp = compile(kb, &CompileOpts { valid_at: s.valid_day, targets: Some(targets), with_constraints: true }, s.syms.clone())?;
    let holes = comp.hole_values(&s.answers)?;
    let model = s.eval(&comp, &holes, &HashSet::new())?;
    Ok(State { s, comp, holes, model })
}

impl State<'_> {
    /// Hard violations: certain ones (with where to find them) and ones that depend on unanswered holes.
    /// `maybe` is refined with z3 when `exact` (skipped while searching).
    fn hard(&self, exact: bool) -> (BTreeMap<String, (PredId, u32, String)>, BTreeMap<String, String>) {
        let (mut sure, mut maybe) = (BTreeMap::new(), BTreeMap::new());
        let refined = if exact && self.model.p.is_some() {
            let preds: Vec<PredId> = self.comp.viol.values().map(|v| v.0).collect();
            crate::abduce::refine(&self.s, &self.comp, &self.holes, &self.model, &preds)
        } else {
            None
        };
        for (ci, (p, _)) in &self.comp.viol {
            let k = &self.s.kb.constraints[*ci];
            if !k.c.hard {
                continue;
            }
            for (i, t) in self.model.c.rels[*p as usize].tuples.iter().enumerate() {
                sure.insert(viol_text(self.s.kb, &self.comp, *ci, t), (*p, i as u32, k.id.clone()));
            }
            if self.model.p.is_some() {
                for t in &self.model.possible().rels[*p as usize].tuples {
                    if self.model.c.rels[*p as usize].get(t).is_none() && refined.as_ref().map_or(true, |r| r.get(p).map_or(false, |set| set.contains(t))) {
                        maybe.insert(viol_text(self.s.kb, &self.comp, *ci, t), k.id.clone());
                    }
                }
            }
        }
        (sure, maybe)
    }

    fn pre(&self, c: &Call) -> Result<(String, bool, Option<ProofNode>, Vec<Attempt>)> {
        let Some(&pid) = self.comp.pred_ids.get(&c.act.pre_pred) else {
            return Ok(("false".into(), false, None, vec![Attempt { rule: c.act.id.clone(), stopped_at: String::new(), reason: ls("the action is not valid at this time", "この時点で有効な行動ではありません").into(), blockers: vec![] }]));
        };
        let t: Vec<V> = c.args.iter().map(|v| self.comp.syms.to_v(v)).collect::<Result<_>>()?;
        if let Some(i) = self.model.c.rels[pid as usize].get(&t) {
            let rc = self.comp.free.get(&pid).map_or(false, |f| self.model.c.rels[*f as usize].get(&t).is_none());
            return Ok(("true".into(), rc, Some(self.s.proofs(&self.comp, &self.holes).proof(&self.model.c, pid, i)), vec![]));
        }
        if self.model.possible().rels[pid as usize].get(&t).is_some() {
            return Ok(("unknown".into(), false, None, vec![]));
        }
        let atom = Atom { pred: c.act.pre_pred.clone(), args: c.args.iter().map(|v| Term::Const { value: v.clone() }).collect() };
        let g = goal(&self.comp, &atom)?;
        let mut wn = why_not(&self.s, &self.comp, &self.model, &g, &self.holes);
        // one level deeper for conditions fixed by the arguments that are themselves conclusions
        let derived: BTreeSet<&str> = self.s.kb.rules.iter().map(|r| r.rule.head.pred.as_str()).collect();
        for l in &c.act.a.pre {
            let Lit::Atom { atom: x } = l else { continue };
            if !derived.contains(x.pred.as_str()) || x.args.iter().any(|t| !matches!(t, Term::Var { name } if c.act.a.params.contains(name)) && !matches!(t, Term::Const { .. })) {
                continue;
            }
            let ga = ground(x, &c.act.a.params, &c.args);
            if let Ok(g2) = goal(&self.comp, &ga) {
                if g2.matches(&self.comp, &self.model.c).is_empty() {
                    wn.extend(why_not(&self.s, &self.comp, &self.model, &g2, &self.holes));
                }
            }
        }
        Ok(("false".into(), false, None, wn))
    }

    fn goal(&self, a: &Atom) -> Result<GoalOut> {
        let text = atom_text(a);
        let Ok(g) = goal(&self.comp, a) else { return Ok(GoalOut { goal: text, holds: "false".into(), proof: None, why_not: vec![] }) };
        if let Some(&i) = g.matches(&self.comp, &self.model.c).first() {
            return Ok(GoalOut { goal: text, holds: "true".into(), proof: Some(self.s.proofs(&self.comp, &self.holes).proof(&self.model.c, g.pred, i)), why_not: vec![] });
        }
        if !g.matches(&self.comp, self.model.possible()).is_empty() {
            return Ok(GoalOut { goal: text, holds: "unknown".into(), proof: None, why_not: vec![] });
        }
        Ok(GoalOut { goal: text, holds: "false".into(), proof: None, why_not: why_not(&self.s, &self.comp, &self.model, &g, &self.holes) })
    }
}

pub fn verify_plan(s: &Session, steps: &[Atom], goal_atom: Option<&Atom>) -> Result<VerifyOut> {
    let mut kb = s.kb.clone();
    let mut out = VerifyOut {
        status: "ok".into(),
        verdict: "ok".into(),
        failed_at: None,
        reason: None,
        steps: vec![],
        goal: None,
        initial_violations: vec![],
        total_cost: 0,
        requires_confirmation: false,
        unanswered_holes: vec![],
        partial_reason: None,
    };
    let mut holes: BTreeSet<String> = BTreeSet::new();
    let mut partial: Vec<String> = vec![];
    let unknown = |out: &mut VerifyOut, why: String| {
        if out.verdict == "ok" {
            out.verdict = "unknown".into();
            out.reason = Some(why);
        }
    };
    let (initial, mut prev_sure) = {
        let st = eval(s, &kb, goal_atom)?;
        let (sure, maybe) = st.hard(true);
        let mut all: BTreeSet<String> = sure.keys().cloned().collect();
        all.extend(maybe.into_keys());
        (all, sure.keys().cloned().collect::<BTreeSet<String>>())
    };
    out.initial_violations = prev_sure.iter().cloned().collect();
    for (i, a) in steps.iter().enumerate() {
        let n = i + 1;
        let c = call(&kb, a)?;
        let (pre, rc, proof, wn) = {
            let st = eval(s, &kb, goal_atom)?;
            holes.extend(unanswered(&st.comp, &st.model));
            partial.extend(st.model.partial.clone());
            st.pre(&c)?
        };
        let mut so = StepOut { step: n, call: c.text.clone(), action: c.act.id.clone(), cost: c.act.a.cost, pre: pre.clone(), requires_confirmation: rc, proof, why_not: wn, added: vec![], removed: vec![], new_violations: vec![], resolved_violations: vec![] };
        out.requires_confirmation |= rc;
        if pre == "false" {
            out.verdict = "ng".into();
            out.failed_at = Some(n);
            out.reason = Some(l!("step {n}: the precondition of {} does not hold" / "手順 {n} の {} の前提が成り立ちません", c.text));
            out.steps.push(so);
            break;
        }
        if pre == "unknown" {
            unknown(&mut out, l!("step {n}: the precondition of {} depends on unanswered holes" / "手順 {n} の {} の前提は未回答の hole しだいです", c.text));
        }
        let (added, removed) = apply(&mut kb, &c, n);
        so.added = added;
        so.removed = removed;
        out.total_cost += c.act.a.cost;
        let st = eval(s, &kb, goal_atom)?;
        holes.extend(unanswered(&st.comp, &st.model));
        partial.extend(st.model.partial.clone());
        let (sure, maybe) = st.hard(true);
        let pc = st.s.proofs(&st.comp, &st.holes);
        for (text, (p, idx, cid)) in &sure {
            if !prev_sure.contains(text) && !initial.contains(text) {
                so.new_violations.push(ViolOut { instance: text.clone(), constraint: cid.clone(), truth: "true".into(), proof: Some(pc.proof(&st.model.c, *p, *idx)) });
            }
        }
        for (text, cid) in &maybe {
            if !initial.contains(text) {
                so.new_violations.push(ViolOut { instance: text.clone(), constraint: cid.clone(), truth: "unknown".into(), proof: None });
            }
        }
        so.resolved_violations = prev_sure.iter().filter(|t| !sure.contains_key(*t)).cloned().collect();
        prev_sure = sure.keys().cloned().collect();
        let bad = so.new_violations.iter().any(|v| v.truth == "true");
        let maybe_bad = so.new_violations.iter().any(|v| v.truth == "unknown");
        out.steps.push(so);
        if bad {
            out.verdict = "ng".into();
            out.failed_at = Some(n);
            out.reason = Some(l!("step {n}: {} violates a hard constraint" / "手順 {n} の {} で絶対制約に違反します", c.text));
            break;
        }
        if maybe_bad {
            unknown(&mut out, l!("step {n}: {} may violate a hard constraint, depending on answers" / "手順 {n} の {} で、回答しだいで絶対制約に違反します", c.text));
        }
    }
    if let (Some(g), None) = (goal_atom, out.failed_at) {
        let st = eval(s, &kb, goal_atom)?;
        let go = st.goal(g)?;
        match go.holds.as_str() {
            "false" => {
                out.verdict = "ng".into();
                out.reason = Some(l!("{} does not hold after all steps" / "すべての手順のあとでも {} が成り立ちません", go.goal));
            }
            "unknown" => unknown(&mut out, l!("whether {} holds depends on unanswered holes" / "{} が成り立つかは未回答の hole しだいです", go.goal)),
            _ => {}
        }
        out.goal = Some(go);
    }
    if out.verdict == "ok" && out.requires_confirmation {
        out.reason = Some(ls("a precondition depends on unconfirmed assumptions; confirm them before running", "未確認の仮定に依存する前提があります。確認してから実行してください").into());
    }
    out.unanswered_holes = holes.into_iter().collect();
    if !partial.is_empty() {
        out.status = "partial".into();
        out.partial_reason = Some(partial.join("; "));
    }
    Ok(out)
}

pub fn plan(s: &Session, goal_atom: &Atom, max_steps: usize) -> Result<PlanOut> {
    let max_nodes = s.budget.max_nodes.unwrap_or(2000) as usize;
    let mut out = PlanOut { status: "ok".into(), goal: atom_text(goal_atom), found: false, steps: vec![], cost: 0, explored: 0, reason: None, trace: None };
    let initial: BTreeSet<String> = eval(s, s.kb, Some(goal_atom))?.hard(false).0.into_keys().collect();
    struct Node {
        kb: Kb,
        steps: Vec<Atom>,
    }
    let mut nodes = vec![Node { kb: s.kb.clone(), steps: vec![] }];
    let mut heap = BinaryHeap::new();
    heap.push(Reverse((0i64, 0usize, 0usize)));
    let mut seen: BTreeMap<Vec<String>, i64> = BTreeMap::new();
    seen.insert(state_key(s.kb), 0);
    let limits = s.limits();
    while let Some(Reverse((cost, depth, id))) = heap.pop() {
        if out.explored >= max_nodes || limits.deadline.map_or(false, |d| std::time::Instant::now() > d) {
            out.status = "partial".into();
            out.reason = Some(l!("search limit reached ({} states)" / "探索の上限（{} 状態）に達しました", out.explored));
            return Ok(out);
        }
        out.explored += 1;
        let (calls, done) = {
            let node = &nodes[id];
            let st = eval(s, &node.kb, Some(goal_atom))?;
            let reached = goal(&st.comp, goal_atom).map_or(false, |g| !g.matches(&st.comp, &st.model.c).is_empty());
            if st.hard(false).0.keys().any(|v| !initial.contains(v)) {
                // a state that breaks an invariant is never part of a plan
                (vec![], false)
            } else if reached {
                (vec![], true)
            } else if depth >= max_steps {
                (vec![], false)
            } else {
                // every action whose precondition certainly holds, in a stable order
                let mut calls: Vec<Atom> = vec![];
                for act in &node.kb.actions {
                    let Some(&pid) = st.comp.pred_ids.get(&act.pre_pred) else { continue };
                    let mut ts: Vec<Vec<Value>> = st.model.c.rels[pid as usize].tuples.iter().map(|t| t.iter().map(|v| st.comp.syms.value(*v)).collect()).collect();
                    ts.sort_by_key(|t| format!("{t:?}"));
                    for t in ts {
                        calls.push(Atom { pred: act.id.clone(), args: t.into_iter().map(|value| Term::Const { value }).collect() });
                    }
                }
                (calls, false)
            }
        };
        if done {
            let node = &nodes[id];
            out.found = true;
            out.cost = cost;
            out.steps = node.steps.iter().map(atom_text).collect();
            out.trace = Some(verify_plan(s, &node.steps, Some(goal_atom))?);
            return Ok(out);
        }
        for a in calls {
            let mut kb = nodes[id].kb.clone();
            let c = call(&nodes[id].kb, &a)?;
            let step_cost = c.act.a.cost;
            apply(&mut kb, &c, depth + 1);
            let key = state_key(&kb);
            let nc = cost + step_cost;
            if seen.get(&key).map_or(false, |&old| old <= nc) {
                continue;
            }
            seen.insert(key, nc);
            let mut steps = nodes[id].steps.clone();
            steps.push(a);
            nodes.push(Node { kb, steps });
            heap.push(Reverse((nc, depth + 1, nodes.len() - 1)));
        }
    }
    out.reason = Some(l!("no sequence of at most {max_steps} actions reaches the goal without violating hard constraints" / "{max_steps} 手以内で、絶対制約に違反せずにゴールへ届く行動列はありません"));
    Ok(out)
}

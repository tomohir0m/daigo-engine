//! Query session shared by the operations, and `infer`.

use crate::contract::Code;
use crate::engine::*;
use crate::ext::{Ext, FetchRecord};
use crate::ir::*;
use crate::kb::Kb;
use crate::util::{format_date, parse_date, today};
use anyhow::{anyhow, Result};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};
use schemars::JsonSchema;

pub type Refined = std::collections::HashMap<PredId, std::collections::HashSet<Box<[V]>>>;

pub struct Session<'a> {
    pub kb: &'a Kb,
    pub syms: Arc<Syms>,
    /// shared by the sessions of one query (plan states), so fetches are recorded once
    pub ext: Arc<Ext>,
    pub answers: BTreeMap<String, Value>,
    pub valid_day: i32,
    pub budget: Budget,
    pub started: Instant,
    /// hole values obtained from resolvers (recorded for replay)
    pub resolved: std::sync::Mutex<BTreeMap<String, Value>>,
    /// replay: use these instead of calling resolvers
    pub frozen_resolved: Option<BTreeMap<String, Value>>,
}

pub fn parse_answer(kb: &Kb, key: &str, raw: &str) -> Result<(String, Value)> {
    let name = kb.find_hole(key)?;
    let ty = &kb.holes[&name].ty;
    let v = match ty {
        TypeKind::Bool => match raw {
            "true" | "yes" | "はい" => Value::Bool(true),
            "false" | "no" | "いいえ" => Value::Bool(false),
            _ => tbail!("answer ?{key} with true or false" / "?{key} は true / false で答えてください"),
        },
        TypeKind::Int { .. } | TypeKind::Money { .. } => Value::Int(raw.replace('_', "").parse().map_err(|_| tanyhow!("answer ?{key} with an integer" / "?{key} は整数で答えてください"))?),
        TypeKind::Date => {
            parse_date(raw)?;
            Value::Date(raw.to_string())
        }
        _ => Value::Str(raw.to_string()),
    };
    check_value(ty, &v).map_err(|e| anyhow!("?{key}: {e}"))?;
    Ok((name, v))
}

pub fn check_value(ty: &TypeKind, v: &Value) -> Result<()> {
    match (ty, v) {
        (TypeKind::Bool, Value::Bool(_)) => Ok(()),
        (TypeKind::Int { min, max }, Value::Int(i)) | (TypeKind::Money { min, max }, Value::Int(i)) => {
            if min.map_or(false, |m| *i < m) || max.map_or(false, |m| *i > m) {
                tbail!("{i} is outside the range {}..{}" / "{i} は範囲 {}..{} の外です", min.map(|x| x.to_string()).unwrap_or_default(), max.map(|x| x.to_string()).unwrap_or_default());
            }
            Ok(())
        }
        (TypeKind::Date, Value::Date(_)) => Ok(()),
        (TypeKind::Enum { values }, Value::Str(s)) => {
            if values.contains(s) {
                Ok(())
            } else {
                tbail!("\"{s}\" is not one of {}" / "\"{s}\" は {} のどれでもありません", values.join(" / "))
            }
        }
        (TypeKind::Str, Value::Str(_)) | (TypeKind::Id, Value::Str(_)) => Ok(()),
        _ => tbail!("type mismatch" / "型が合いません"),
    }
}

impl<'a> Session<'a> {
    pub fn new(kb: &'a Kb, answers: BTreeMap<String, Value>, valid_at: Option<&str>, frozen: Option<Vec<FetchRecord>>, budget: Budget) -> Result<Session<'a>> {
        let syms = Arc::new(Syms::default());
        let ext = Arc::new(Ext::new(kb, syms.clone(), frozen));
        let valid = valid_at.map(|s| s.to_string()).unwrap_or_else(today);
        Ok(Session { kb, syms, ext, answers, valid_day: parse_date(&valid)?, budget, started: Instant::now(), resolved: Default::default(), frozen_resolved: None })
    }

    pub fn set_exec(&mut self, p: crate::ext::ExecPolicy) {
        Arc::get_mut(&mut self.ext).expect("set before use").exec = p;
    }

    /// The same query (symbols, external data, answers, deadline) over another state of the knowledge base.
    pub fn with_kb<'b>(&self, kb: &'b Kb) -> Session<'b> {
        Session {
            kb,
            syms: self.syms.clone(),
            ext: self.ext.clone(),
            answers: self.answers.clone(),
            valid_day: self.valid_day,
            budget: self.budget.clone(),
            started: self.started,
            resolved: Default::default(),
            frozen_resolved: self.frozen_resolved.clone(),
        }
    }

    pub fn valid_at(&self) -> String {
        format_date(self.valid_day)
    }

    pub fn limits(&self) -> Limits {
        Limits { deadline: self.budget.timeout_ms.map(|t| self.started + Duration::from_millis(t)), max_tuples: self.budget.max_nodes.map(|n| n * 1000).unwrap_or(0) }
    }

    pub fn compile(&self, goal: Option<&Atom>, with_constraints: bool) -> Result<Compiled> {
        let targets = goal.map(|g| vec![g.pred.clone()]);
        compile(self.kb, &CompileOpts { valid_at: self.valid_day, targets, with_constraints }, self.syms.clone())
    }

    pub fn eval(&self, comp: &Compiled, holes: &[Option<V>], disabled: &HashSet<String>) -> Result<Model> {
        let limits = self.limits();
        comp.eval(&EvalCfg { holes, disabled, ext: &self.ext, limits: &limits })
    }

    pub fn proofs<'b>(&'b self, comp: &'b Compiled, holes: &'b [Option<V>]) -> ProofCtx<'b> {
        ProofCtx { comp, kb: self.kb, ext: &self.ext, holes }
    }
}

pub struct Goal {
    pub pred: PredId,
    pub pattern: Vec<Option<V>>,
    pub same: Vec<(usize, usize)>,
    pub text: String,
}

pub fn goal(comp: &Compiled, a: &Atom) -> Result<Goal> {
    let pred = *comp.pred_ids.get(&a.pred).ok_or_else(|| err_code!(Code::InvalidGoal, "predicate {} has no rules or facts valid at this time" / "述語 {} はこの時点で有効なルールや事実にありません", a.pred))?;
    if comp.preds[pred as usize].arity != a.args.len() {
        bail_code!(Code::InvalidGoal, "{} takes {} argument(s)" / "{} の引数は {} 個です", a.pred, comp.preds[pred as usize].arity);
    }
    let mut pattern = vec![];
    let mut vars: Vec<(String, usize)> = vec![];
    let mut same = vec![];
    for (i, t) in a.args.iter().enumerate() {
        match t {
            Term::Const { value } => pattern.push(Some(comp.syms.to_v(value)?)),
            Term::Var { name } => {
                pattern.push(None);
                if !name.starts_with("_G") {
                    if let Some((_, j)) = vars.iter().find(|(n, _)| n == name) {
                        same.push((*j, i));
                    } else {
                        vars.push((name.clone(), i));
                    }
                }
            }
            _ => bail_code!(Code::InvalidGoal, "goal arguments must be values or variables" / "ゴールの引数には値か変数だけを書いてください"),
        }
    }
    Ok(Goal { pred, pattern, same, text: crate::syntax::atom_text(a) })
}

impl Goal {
    pub fn matches(&self, comp: &Compiled, db: &Db) -> Vec<u32> {
        comp.matches(db, self.pred, &self.pattern)
            .into_iter()
            .filter(|&i| {
                let t = &db.rels[self.pred as usize].tuples[i as usize];
                self.same.iter().all(|(a, b)| t[*a] == t[*b])
            })
            .collect()
    }
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq, PartialOrd, Ord, Hash, JsonSchema)]
pub struct Outcome {
    pub goal_holds: bool,
    pub instances: Vec<String>,
    pub violations: Vec<String>,
    pub requires_confirmation: bool,
}

pub fn viol_text(kb: &Kb, comp: &Compiled, ci: usize, t: &[V]) -> String {
    let (_, vars) = &comp.viol[&ci];
    let id = &kb.constraints[ci].id;
    if vars.is_empty() {
        return id.clone();
    }
    let parts: Vec<String> = vars.iter().zip(t.iter()).map(|(n, v)| format!("{n}={}", comp.syms.show(*v))).collect();
    format!("{id}({})", parts.join(", "))
}

/// Two-valued outcome of a model whose relevant holes are all answered.
pub fn outcome(kb: &Kb, comp: &Compiled, model: &Model, g: &Goal) -> Outcome {
    let db = &model.c;
    let mut inst: Vec<String> = g.matches(comp, db).iter().map(|&i| comp.atom_text(g.pred, &db.rels[g.pred as usize].tuples[i as usize])).collect();
    inst.sort();
    let free = comp.free.get(&g.pred).copied();
    let requires_confirmation = g.matches(comp, db).iter().any(|&i| {
        let t = &db.rels[g.pred as usize].tuples[i as usize];
        free.map_or(false, |f| db.rels[f as usize].get(t).is_none())
    });
    let mut violations = vec![];
    for (ci, (p, _)) in &comp.viol {
        if !kb.constraints[*ci].c.hard {
            continue;
        }
        for t in &db.rels[*p as usize].tuples {
            violations.push(viol_text(kb, comp, *ci, t));
        }
    }
    violations.sort();
    Outcome { goal_holds: !inst.is_empty(), instances: inst, violations, requires_confirmation }
}

// ---------------------------------------------------------------- infer

#[derive(Serialize, JsonSchema)]
pub struct InferRow {
    pub instance: String,
    /// "true" or "unknown" (depends on unanswered holes)
    pub truth: String,
    pub requires_confirmation: bool,
    pub proof: ProofNode,
}

#[derive(Serialize, JsonSchema)]
pub struct ViolRow {
    pub constraint: String,
    pub hard: bool,
    pub weight: i64,
    pub truth: String,
    pub instance: String,
    pub requires_confirmation: bool,
    pub proof: ProofNode,
}

#[derive(Serialize, JsonSchema)]
pub struct InferOut {
    pub status: String,
    pub goal: String,
    pub holds: String,
    pub rows: Vec<InferRow>,
    pub violations: Vec<ViolRow>,
    pub unanswered_holes: Vec<String>,
    pub excluded_by_time: Vec<String>,
    pub backend: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub partial_reason: Option<String>,
}

pub fn violations(s: &Session, comp: &Compiled, model: &Model, holes: &[Option<V>], refined: Option<&Refined>) -> Vec<ViolRow> {
    let pc = s.proofs(comp, holes);
    let mut out = vec![];
    for (ci, (p, _)) in &comp.viol {
        let k = &s.kb.constraints[*ci];
        let free = comp.free.get(p).copied();
        for (which, db) in [("true", &model.c), ("unknown", model.possible())] {
            for (i, t) in db.rels[*p as usize].tuples.iter().enumerate() {
                if which == "unknown" && model.c.rels[*p as usize].get(t).is_some() {
                    continue;
                }
                if which == "unknown" && refined.map_or(false, |r| !r.get(p).map_or(false, |set| set.contains(t))) {
                    continue;
                }
                let rc = which == "true" && free.map_or(false, |f| model.c.rels[f as usize].get(t).is_none());
                out.push(ViolRow {
                    constraint: k.id.clone(),
                    hard: k.c.hard,
                    weight: k.c.weight,
                    truth: which.into(),
                    instance: viol_text(s.kb, comp, *ci, t),
                    requires_confirmation: rc,
                    proof: pc.proof(db, *p, i as u32),
                });
            }
            if model.p.is_none() {
                break;
            }
        }
    }
    out
}

pub fn unanswered(comp: &Compiled, model: &Model) -> Vec<String> {
    let mut hs = BTreeSet::new();
    for c in &model.conds {
        collect_g(&c.l, &mut hs);
        collect_g(&c.r, &mut hs);
    }
    hs.into_iter().map(|h| comp.hole_short(h)).collect()
}

pub fn collect_g(g: &GTerm, out: &mut BTreeSet<HoleId>) {
    match g {
        GTerm::Hole(h) => {
            out.insert(*h);
        }
        GTerm::Arith(_, l, r) => {
            collect_g(l, out);
            collect_g(r, out);
        }
        _ => {}
    }
}

pub fn infer(s: &Session, target: &Atom) -> Result<InferOut> {
    let comp = s.compile(Some(target), true)?;
    let g = goal(&comp, target)?;
    let holes = comp.hole_values(&s.answers)?;
    let model = s.eval(&comp, &holes, &HashSet::new())?;
    let mut watch: Vec<PredId> = comp.viol.values().map(|v| v.0).collect();
    watch.push(g.pred);
    let refined = crate::abduce::refine(s, &comp, &holes, &model, &watch);
    let pc = s.proofs(&comp, &holes);
    let free = comp.free.get(&g.pred).copied();
    let mut rows = vec![];
    for i in g.matches(&comp, &model.c) {
        let t = &model.c.rels[g.pred as usize].tuples[i as usize];
        rows.push(InferRow {
            instance: comp.atom_text(g.pred, t),
            truth: "true".into(),
            requires_confirmation: free.map_or(false, |f| model.c.rels[f as usize].get(t).is_none()),
            proof: pc.proof(&model.c, g.pred, i),
        });
    }
    let certain = rows.len();
    if model.p.is_some() {
        for i in g.matches(&comp, model.possible()) {
            let t = &model.possible().rels[g.pred as usize].tuples[i as usize];
            if model.c.rels[g.pred as usize].get(t).is_some() {
                continue;
            }
            if refined.as_ref().map_or(false, |r| !r.get(&g.pred).map_or(false, |set| set.contains(t))) {
                continue;
            }
            let truth = if comp.stratified { "unknown" } else { "some_models" };
            rows.push(InferRow { instance: comp.atom_text(g.pred, t), truth: truth.into(), requires_confirmation: false, proof: pc.proof(model.possible(), g.pred, i) });
        }
    }
    rows.sort_by(|a, b| (a.truth != "true", &a.instance).cmp(&(b.truth != "true", &b.instance)));
    let holds = if certain > 0 {
        "true"
    } else if rows.is_empty() {
        "false"
    } else if comp.stratified {
        "unknown"
    } else {
        "some_models"
    };
    Ok(InferOut {
        status: if model.partial.is_some() { "partial".into() } else { "ok".into() },
        goal: g.text.clone(),
        holds: holds.into(),
        rows,
        violations: violations(s, &comp, &model, &holes, refined.as_ref()),
        unanswered_holes: unanswered(&comp, &model),
        excluded_by_time: comp.excluded_by_time.clone(),
        backend: if comp.stratified { "datalog".into() } else { "asp".into() },
        partial_reason: model.partial.clone(),
    })
}

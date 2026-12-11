//! Impact Diff: every conclusion and violation whose truth differs between two versions
//! of the knowledge base (files, store recording times or valid dates).

use crate::abduce::refine;
use crate::engine::*;
use crate::ir::*;
use crate::ops::*;
use crate::syntax::item_text;
use anyhow::Result;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use schemars::JsonSchema;

#[derive(Serialize, JsonSchema)]
pub struct SideInfo {
    pub valid_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub known_at: Option<String>,
    pub modules: Vec<String>,
}

#[derive(Serialize, Default, JsonSchema)]
pub struct Statements {
    pub added: Vec<String>,
    pub removed: Vec<String>,
}

#[derive(Serialize, Default, JsonSchema)]
pub struct TimeChanges {
    /// in force on the new side only
    pub now_effective: Vec<String>,
    /// in force on the old side only
    pub no_longer_effective: Vec<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct Change {
    /// conclusion | violation
    pub kind: String,
    pub instance: String,
    /// true / false / unknown (depends on unanswered holes) / some_models
    pub old: String,
    pub new: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub constraint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hard: Option<bool>,
    /// why it held before (when it no longer holds)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proof_old: Option<ProofNode>,
    /// why it holds now
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proof_new: Option<ProofNode>,
}

#[derive(Serialize, JsonSchema)]
pub struct DiffOut {
    pub status: String,
    pub old: SideInfo,
    pub new: SideInfo,
    pub statements: Statements,
    pub time: TimeChanges,
    pub changes: Vec<Change>,
    /// "true→false" and so on
    pub counts: BTreeMap<String, usize>,
    pub unchanged: usize,
    pub unanswered_holes: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub partial_reason: Option<String>,
}

pub struct Side<'a> {
    pub s: &'a Session<'a>,
    pub prog: &'a Program,
    pub known_at: Option<String>,
}

struct Entry {
    truth: &'static str,
    pred: PredId,
    idx: u32,
    /// constraint index for violations
    ci: Option<usize>,
}

struct Snap {
    comp: Compiled,
    holes: Vec<Option<V>>,
    model: Model,
    entries: BTreeMap<String, Entry>,
}

fn snap(s: &Session, goals: &[Atom]) -> Result<Snap> {
    let comp = s.compile(None, true)?;
    let holes = comp.hole_values(&s.answers)?;
    let model = s.eval(&comp, &holes, &HashSet::new())?;
    // what to compare: the goals, or every derived predicate
    let mut wanted: Vec<(PredId, Option<Goal>)> = vec![];
    if goals.is_empty() {
        let heads: BTreeSet<&str> = s.kb.rules.iter().map(|r| r.rule.head.pred.as_str()).filter(|p| !p.starts_with(crate::kb::PRE_PREFIX)).collect();
        for (p, info) in comp.preds.iter().enumerate() {
            if heads.contains(info.name.as_str()) {
                wanted.push((p as PredId, None));
            }
        }
    } else {
        for a in goals {
            // a goal missing on this side simply has no instances here
            if let Ok(g) = goal(&comp, a) {
                wanted.push((g.pred, Some(g)));
            }
        }
    }
    let mut watch: Vec<PredId> = wanted.iter().map(|w| w.0).collect();
    watch.extend(comp.viol.values().map(|v| v.0));
    let refined = refine(s, &comp, &holes, &model, &watch);
    let unknown = if comp.stratified { "unknown" } else { "some_models" };
    let keep = |p: PredId, t: &[V]| refined.as_ref().map_or(true, |r| r.get(&p).map_or(false, |set| set.contains(t)));
    let mut entries = BTreeMap::new();
    let mut add = |text: String, truth: &'static str, pred: PredId, idx: u32, ci: Option<usize>| {
        entries.entry(text).or_insert(Entry { truth, pred, idx, ci });
    };
    for (p, g) in &wanted {
        let pick = |db: &Db| -> Vec<u32> {
            match g {
                Some(g) => g.matches(&comp, db),
                None => (0..db.rels[*p as usize].tuples.len() as u32).collect(),
            }
        };
        for i in pick(&model.c) {
            add(comp.atom_text(*p, &model.c.rels[*p as usize].tuples[i as usize]), "true", *p, i, None);
        }
        if model.p.is_some() {
            for i in pick(model.possible()) {
                let t = &model.possible().rels[*p as usize].tuples[i as usize];
                if model.c.rels[*p as usize].get(t).is_none() && keep(*p, t) {
                    add(comp.atom_text(*p, t), unknown, *p, i, None);
                }
            }
        }
    }
    for (ci, (p, _)) in &comp.viol {
        for (i, t) in model.c.rels[*p as usize].tuples.iter().enumerate() {
            add(viol_text(s.kb, &comp, *ci, t), "true", *p, i as u32, Some(*ci));
        }
        if model.p.is_some() {
            for (i, t) in model.possible().rels[*p as usize].tuples.iter().enumerate() {
                if model.c.rels[*p as usize].get(t).is_none() && keep(*p, t) {
                    add(viol_text(s.kb, &comp, *ci, t), unknown, *p, i as u32, Some(*ci));
                }
            }
        }
    }
    Ok(Snap { comp, holes, model, entries })
}

/// `module: statement` for every statement, recording times left out.
fn statements(p: &Program) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for m in &p.modules {
        out.insert(format!("{}: module {}{}", m.name, m.name, m.version.as_ref().map(|v| format!(" @version(\"{v}\")")).unwrap_or_default()));
        for it in &m.items {
            out.insert(format!("{}: {}", m.name, item_text(&crate::store::strip_times(it))));
        }
    }
    out
}

fn info(side: &Side) -> SideInfo {
    SideInfo {
        valid_at: side.s.valid_at(),
        known_at: side.known_at.clone(),
        modules: side.prog.modules.iter().map(|m| format!("{}{}", m.name, m.version.as_ref().map(|v| format!("@{v}")).unwrap_or_default())).collect(),
    }
}

pub fn diff(old: &Side, new: &Side, goals_old: &[Atom], goals_new: &[Atom]) -> Result<DiffOut> {
    let a = snap(old.s, goals_old)?;
    let b = snap(new.s, goals_new)?;
    let (so, sn) = (statements(old.prog), statements(new.prog));
    let excl = |x: &Snap| -> BTreeSet<String> { x.comp.excluded_by_time.iter().cloned().collect() };
    let (ea, eb) = (excl(&a), excl(&b));
    let in_old: BTreeSet<String> = a.comp.base.iter().map(|x| x.item.clone()).chain(a.comp.rules.iter().filter_map(|r| r.item.clone())).collect();
    let in_new: BTreeSet<String> = b.comp.base.iter().map(|x| x.item.clone()).chain(b.comp.rules.iter().filter_map(|r| r.item.clone())).collect();
    let time = TimeChanges {
        now_effective: ea.iter().filter(|x| !eb.contains(*x) && in_new.contains(*x)).cloned().collect(),
        no_longer_effective: eb.iter().filter(|x| !ea.contains(*x) && in_old.contains(*x)).cloned().collect(),
    };
    let pa = old.s.proofs(&a.comp, &a.holes);
    let pb = new.s.proofs(&b.comp, &b.holes);
    let keys: BTreeSet<&String> = a.entries.keys().chain(b.entries.keys()).collect();
    let mut changes = vec![];
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut unchanged = 0;
    for k in keys {
        let (ea, eb) = (a.entries.get(k), b.entries.get(k));
        let (to, tn) = (ea.map_or("false", |e| e.truth), eb.map_or("false", |e| e.truth));
        if to == tn {
            unchanged += 1;
            continue;
        }
        *counts.entry(format!("{to}→{tn}")).or_default() += 1;
        let ci = ea.and_then(|e| e.ci).map(|c| (old.s.kb, c)).or_else(|| eb.and_then(|e| e.ci).map(|c| (new.s.kb, c)));
        changes.push(Change {
            kind: if ci.is_some() { "violation" } else { "conclusion" }.into(),
            instance: k.clone(),
            old: to.into(),
            new: tn.into(),
            constraint: ci.map(|(kb, c)| kb.constraints[c].id.clone()),
            hard: ci.map(|(kb, c)| kb.constraints[c].c.hard),
            proof_old: ea.filter(|e| e.truth == "true").map(|e| pa.proof(&a.model.c, e.pred, e.idx)),
            proof_new: eb.filter(|e| e.truth == "true").map(|e| pb.proof(&b.model.c, e.pred, e.idx)),
        });
    }
    let mut holes: BTreeSet<String> = unanswered(&a.comp, &a.model).into_iter().collect();
    holes.extend(unanswered(&b.comp, &b.model));
    let partial: Vec<String> = [&a.model.partial, &b.model.partial].into_iter().flatten().cloned().collect();
    Ok(DiffOut {
        status: if partial.is_empty() { "ok" } else { "partial" }.into(),
        old: info(old),
        new: info(new),
        statements: Statements { added: sn.difference(&so).cloned().collect(), removed: so.difference(&sn).cloned().collect() },
        time,
        changes,
        counts,
        unchanged,
        unanswered_holes: holes.into_iter().collect(),
        partial_reason: if partial.is_empty() { None } else { Some(partial.join("; ")) },
    })
}

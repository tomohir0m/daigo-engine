//! `audit`: static and logical checks of the whole knowledge base.

use crate::lang::ls;
use crate::ir::*;
use crate::kb::Kb;
use crate::ops::*;
use crate::syntax::{atom_text, lit_text, value_text};
use anyhow::Result;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use schemars::JsonSchema;

#[derive(Serialize, Clone, JsonSchema)]
pub struct Finding {
    pub severity: String,
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct Stats {
    pub modules: usize,
    pub facts: usize,
    pub rules: usize,
    pub constraints: usize,
    pub assumes: usize,
    pub holes: usize,
}

#[derive(Serialize, JsonSchema)]
pub struct AuditOut {
    pub status: String,
    pub ok: bool,
    pub errors: usize,
    pub warnings: usize,
    pub findings: Vec<Finding>,
    pub stats: Stats,
    pub valid_at: String,
}

fn f(sev: &str, code: &str, msg: String, items: Vec<String>) -> Finding {
    Finding { severity: sev.into(), code: code.into(), message: msg, items }
}

fn value_fits(ty: &TypeKind, v: &Value) -> Option<String> {
    let bad = |what: &str| Some(l!("{} is not {what}" / "{} は {what} ではありません", value_text(v)));
    match (ty, v) {
        (TypeKind::Bool, Value::Bool(_)) => None,
        (TypeKind::Bool, _) => bad(ls("a boolean", "真偽値")),
        (TypeKind::Date, Value::Date(_)) => None,
        (TypeKind::Date, _) => bad(ls("a date", "日付")),
        (TypeKind::Int { .. } | TypeKind::Money { .. }, Value::Int(_)) => check_value(ty, v).err().map(|e| e.to_string()),
        (TypeKind::Int { .. } | TypeKind::Money { .. }, _) => bad(ls("an integer", "整数")),
        (TypeKind::Enum { values }, Value::Str(s)) => {
            if values.contains(s) {
                None
            } else {
                Some(l!("\"{s}\" is not one of {}" / "\"{s}\" は {} のどれでもありません", values.join(" / ")))
            }
        }
        (TypeKind::Enum { .. }, _) => bad(ls("an enum value", "列挙値")),
        (TypeKind::Str | TypeKind::Id, Value::Str(_)) => None,
        (TypeKind::Str | TypeKind::Id, _) => bad(ls("a string", "文字列")),
    }
}

fn check_atom_types(kb: &Kb, a: &Atom, what: &str, out: &mut Vec<Finding>) {
    let Some(sig) = kb.sigs.get(&a.pred) else { return };
    if sig.params.len() != a.args.len() {
        out.push(f("error", "arity", l!("{what}: {} takes {} argument(s) ({} given)" / "{what}: {} の引数は {} 個のはずです（{} 個）", a.pred, sig.params.len(), a.args.len()), vec![]));
        return;
    }
    for (t, (pn, tn, ty)) in a.args.iter().zip(&sig.params) {
        if let Term::Const { value } = t {
            if let Some(e) = value_fits(ty, value) {
                out.push(f("error", "type", l!("{what}: {} argument {pn} ({tn}): {e}" / "{what}: {} の {pn}（{tn}）: {e}", atom_text(a)), vec![]));
            }
        }
    }
}

fn hole_cmp_types(kb: &Kb, l: &Lit, what: &str, out: &mut Vec<Finding>) {
    if let Lit::Cmp { l, r, .. } = l {
        for (a, b) in [(l, r), (r, l)] {
            if let (Term::Hole { name }, Term::Const { value }) = (a, b) {
                if let Some(h) = kb.holes.get(name) {
                    if let Some(e) = value_fits(&h.ty, value) {
                        out.push(f("error", "type", l!("{what}: value compared with ?{}: {e}" / "{what}: ?{} と比べている値: {e}", name.rsplit('.').next().unwrap()), vec![]));
                    }
                }
            }
        }
    }
}

pub fn audit(s: &Session, prog: &Program) -> Result<AuditOut> {
    let kb = s.kb;
    let mut out: Vec<Finding> = vec![];
    // types
    for fa in &kb.facts {
        check_atom_types(kb, &fa.fact.atom, &fa.id, &mut out);
    }
    for a in &kb.assumes {
        check_atom_types(kb, &a.a.atom, &a.id, &mut out);
    }
    for r in &kb.rules {
        check_atom_types(kb, &r.rule.head, &r.id, &mut out);
        for l in r.rule.when.iter().chain(r.rule.unless.iter().flatten()) {
            if let Lit::Atom { atom } = l {
                check_atom_types(kb, atom, &r.id, &mut out);
            }
            hole_cmp_types(kb, l, &r.id, &mut out);
        }
    }
    // derivability (ignores time and negation)
    let mut derivable: HashSet<String> = HashSet::new();
    derivable.extend(kb.facts.iter().map(|x| x.fact.atom.pred.clone()));
    derivable.extend(kb.assumes.iter().map(|x| x.a.atom.pred.clone()));
    derivable.extend(kb.externals.keys().cloned());
    loop {
        let mut changed = false;
        for r in &kb.rules {
            if derivable.contains(&r.rule.head.pred) {
                continue;
            }
            let ok = r.rule.when.iter().all(|l| match l {
                Lit::Atom { atom } => derivable.contains(&atom.pred),
                _ => true,
            });
            if ok {
                derivable.insert(r.rule.head.pred.clone());
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    let mut missing: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for r in &kb.rules {
        for l in &r.rule.when {
            if let Lit::Atom { atom } = l {
                if !derivable.contains(&atom.pred) {
                    missing.entry(atom.pred.clone()).or_default().push(r.id.clone());
                }
            }
        }
    }
    for (p, rules) in missing {
        let declared = kb.sigs.contains_key(&p);
        out.push(f(
            "warning",
            "unreachable",
            l!("{p} {}has no facts or rules, so rules that use it as a condition never fire" / "{p} は{}事実もルールもないため、これを条件にするルールは発火しません", if declared { ls("is declared but ", "宣言されていますが") } else { "" }),
            rules,
        ));
    }
    // authority
    let heads = |q: &str| -> Vec<&crate::kb::KRule> { kb.rules.iter().filter(|r| r.rule.head.pred == q).collect() };
    for r in &kb.rules {
        for clause in &r.rule.unless {
            for l in clause {
                let Lit::Atom { atom } = l else { continue };
                for d in heads(&atom.pred) {
                    if d.level >= r.level {
                        continue;
                    }
                    if r.rule.sealed {
                        out.push(f(
                            "error",
                            "sealed_override",
                            l!("{0} ({1}) tries to derive {4}, an exception of sealed rule {2} ({3}); this derivation does not count at run time" / "{}（{}）が sealed ルール {}（{}）の例外 {} を導こうとしています。実行時はこの導出を数えません", d.id, d.rule.authority, r.id, r.rule.authority, atom.pred),
                            vec![d.id.clone(), r.id.clone()],
                        ));
                    } else {
                        out.push(f(
                            "info",
                            "lower_authority_exception",
                            l!("{} ({}) is an exception to the higher-ranked {} ({})" / "{}（{}）は上位の {}（{}）の例外になっています", d.id, d.rule.authority, r.id, r.rule.authority),
                            vec![d.id.clone(), r.id.clone()],
                        ));
                    }
                }
            }
        }
    }
    // priority: an exception is written with a higher priority than the rule it overrides
    for r in &kb.rules {
        let mut seen = BTreeSet::new();
        for atom in r.rule.unless.iter().flatten().filter_map(|l| if let Lit::Atom { atom } = l { Some(atom) } else { None }) {
            for d in heads(&atom.pred) {
                if d.rule.priority < r.rule.priority && seen.insert(d.id.clone()) {
                    out.push(f(
                        "warning",
                        "priority_inversion",
                        l!("{} (priority {}) is an exception to {} (priority {}) but has a lower priority than the rule it overrides" / "{}（優先度 {}）は {}（優先度 {}）の例外ですが、優先度が原則より低くなっています", d.id, d.rule.priority, r.id, r.rule.priority),
                        vec![d.id.clone(), r.id.clone()],
                    ));
                }
            }
        }
    }
    // actions that write what rules derive: the rule result changes, the stored fact may hide it
    let derived: HashSet<&str> = kb.rules.iter().filter(|r| !r.id.ends_with(".pre")).map(|r| r.rule.head.pred.as_str()).collect();
    for a in &kb.actions {
        for x in a.a.add.iter().chain(&a.a.del) {
            if derived.contains(x.pred.as_str()) {
                out.push(f("warning", "action_writes_derived", l!("action {} writes the derived predicate {} directly (a conclusion added as a fact is not removed by rule exceptions)" / "行動 {} がルールで導かれる述語 {} を直接書き換えます（事実として加えた結論はルールの例外では消えません）", a.id, x.pred), vec![a.id.clone()]));
            }
        }
    }
    // holes
    let mut used = vec![];
    for r in &kb.rules {
        for l in r.rule.when.iter().chain(r.rule.unless.iter().flatten()) {
            lit_holes(l, &mut used);
        }
    }
    for k in &kb.constraints {
        if let Check::Forbid { body } = &k.c.check {
            body.iter().for_each(|l| lit_holes(l, &mut used));
        }
    }
    for h in kb.holes.keys() {
        if !used.contains(h) {
            out.push(f("warning", "unused_hole", l!("?{h} is not used by any rule" / "?{h} はどのルールでも使われていません"), vec![]));
        }
    }
    // exports
    for m in &prog.modules {
        for e in &m.exports {
            let q = format!("{}.{}", m.name, e);
            if !kb.defined_preds().contains(&q) {
                out.push(f("warning", "export", l!("{} exports {e}, which is not defined" / "{} は {e} を export していますが、定義がありません", m.name), vec![]));
            }
        }
    }
    // duplicates
    for fa in &kb.facts {
        if fa.id.contains('#') {
            out.push(f("info", "duplicate_fact", l!("duplicate fact: {}" / "同じ事実が複数あります: {}", fa.id), vec![fa.id.clone()]));
        }
    }
    for a in &kb.assumes {
        if !a.a.confirmed {
            out.push(f("info", "unconfirmed", l!("unconfirmed assumption: {} (by {}{})" / "未確認の仮定: {}（by {}{}）", atom_text(&a.a.atom), a.a.by, a.a.reason.as_ref().map(|r| l!(", {r}" / "、{r}")).unwrap_or_default()), vec![a.id.clone()]));
        }
    }
    // logic: compile and evaluate everything
    match s.compile(None, true) {
        Err(e) => out.push(f("error", "compile", e.to_string(), vec![])),
        Ok(comp) => {
            if !comp.stratified {
                out.push(f("info", "non_stratified", l!("unless forms a cycle, so ASP (stable models) is used: {}" / "unless が循環しているので ASP（安定モデル）で解きます: {}", comp.nonstrat.join(" / ")), vec![]));
            }
            if !comp.excluded_by_time.is_empty() {
                out.push(f("info", "time", l!("at {}, items outside their validity period: {}" / "{} の時点で有効期間外の項目が {} 件あります", s.valid_at(), comp.excluded_by_time.len()), comp.excluded_by_time.clone()));
            }
            let holes = comp.hole_values(&s.answers)?;
            match s.eval(&comp, &holes, &HashSet::new()) {
                Err(e) => out.push(f("error", "eval", e.to_string(), vec![])),
                Ok(model) => {
                    let watch: Vec<_> = comp.viol.values().map(|v| v.0).collect();
                    let refined = crate::abduce::refine(s, &comp, &holes, &model, &watch);
                    for v in violations(s, &comp, &model, &holes, refined.as_ref()) {
                        let mut items = BTreeSet::new();
                        v.proof.items(&mut items);
                        let (sev, code, msg) = match (v.hard, v.truth.as_str()) {
                            (true, "true") => ("error", "contradiction", l!("hard constraint {} is violated: {}" / "絶対制約 {} に違反しています: {}", v.constraint, v.instance)),
                            (true, _) => ("warning", "possible_contradiction", l!("hard constraint {} may be violated, depending on answers: {}" / "回答しだいで絶対制約 {} に違反します: {}", v.constraint, v.instance)),
                            (false, "true") => ("info", "soft_violation", l!("soft constraint {} (weight {}) is not satisfied: {}" / "優先制約 {}（重み {}）を満たしていません: {}", v.constraint, v.weight, v.instance)),
                            _ => ("info", "possible_soft_violation", l!("soft constraint {} may be unsatisfied, depending on answers: {}" / "回答しだいで優先制約 {} を満たしません: {}", v.constraint, v.instance)),
                        };
                        out.push(f(sev, code, msg, items.into_iter().collect()));
                    }
                    if let Some(p) = &model.partial {
                        out.push(f("warning", "partial", p.clone(), vec![]));
                    }
                }
            }
        }
    }
    let _ = lit_text;
    let order = |s: &str| match s {
        "error" => 0,
        "warning" => 1,
        _ => 2,
    };
    out.sort_by(|a, b| (order(&a.severity), &a.code, &a.message).cmp(&(order(&b.severity), &b.code, &b.message)));
    let errors = out.iter().filter(|x| x.severity == "error").count();
    let warnings = out.iter().filter(|x| x.severity == "warning").count();
    Ok(AuditOut {
        status: "ok".into(),
        ok: errors == 0,
        errors,
        warnings,
        findings: out,
        stats: Stats { modules: kb.modules.len(), facts: kb.facts.len(), rules: kb.rules.iter().filter(|r| !r.bridge).count(), constraints: kb.constraints.len(), assumes: kb.assumes.len(), holes: kb.holes.len() },
        valid_at: s.valid_at(),
    })
}

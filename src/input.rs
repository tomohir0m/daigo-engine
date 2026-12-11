//! Structured input: facts, assumptions and answers given as JSON for one query (`--input-json`).
//!
//! The facts become a module of their own, so receipts carry them and replay needs no input file.

use crate::contract::Code;
use crate::ir::*;
use crate::kb::Kb;
use crate::ops::check_value;
use anyhow::Result;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value as J;
use std::collections::{BTreeMap, BTreeSet};

pub const INPUT_MODULE: &str = "daigo.input";

/// `{"facts": [...], "assumptions": [...], "answers": {...}, "source": "..."}`
#[derive(Clone, Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Input {
    /// Facts known to be true.
    #[serde(default)]
    pub facts: Vec<InputAtom>,
    /// Unconfirmed assumptions: conclusions that depend on them require confirmation.
    #[serde(default)]
    pub assumptions: Vec<InputAtom>,
    /// Answers to holes: {"hole": value}.
    #[serde(default)]
    pub answers: BTreeMap<String, J>,
    /// Recorded as the source of each fact (default "input").
    #[serde(default)]
    pub source: Option<String>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InputAtom {
    /// Predicate; the module may be left out when the name is unique.
    pub pred: String,
    /// Strings, integers or booleans; dates as "YYYY-MM-DD".
    pub args: Vec<J>,
    /// Where the fact came from (recorded in proofs).
    #[serde(default)]
    pub location: Option<String>,
    /// Why it is assumed (assumptions only).
    #[serde(default)]
    pub reason: Option<String>,
}

pub fn parse(text: &str) -> Result<Input> {
    serde_json::from_str(text).map_err(|e| err_code!(Code::InvalidInput, "cannot read the input JSON: {e}" / "入力の JSON が読めません: {e}"))
}

/// Answers as `name=value` pairs, the form the command line takes.
pub fn answer_args(input: &Input) -> Vec<String> {
    input
        .answers
        .iter()
        .map(|(k, v)| match v {
            J::String(s) => format!("{k}={s}"),
            other => format!("{k}={other}"),
        })
        .collect()
}

/// Builds the input module. Only base predicates may be given: derived and external ones are refused,
/// so input can state circumstances but never conclusions.
pub fn module(kb: &Kb, input: &Input) -> Result<Module> {
    let derived: BTreeSet<&str> = kb.rules.iter().map(|r| r.rule.head.pred.as_str()).collect();
    let source = input.source.clone().unwrap_or_else(|| "input".into());
    let mut m = Module::new(INPUT_MODULE);
    let mut used = BTreeSet::new();
    let all = input.facts.iter().map(|f| (f, false)).chain(input.assumptions.iter().map(|f| (f, true)));
    for (k, (f, assumed)) in all.enumerate() {
        let at = if assumed { format!("assumptions[{}]", k - input.facts.len()) } else { format!("facts[{k}]") };
        let q = kb
            .qualify_goal(&Atom { pred: f.pred.clone(), args: vec![] })
            .map_err(|e| err_code!(Code::InvalidInput, "{at}: {e}"))?;
        let pred = q.pred;
        if derived.contains(pred.as_str()) {
            bail_code!(Code::InvalidInput, "{at}: {pred} is derived by rules and cannot be given as input" / "{at}: {pred} はルールで導かれる述語なので、入力には書けません");
        }
        if kb.externals.contains_key(&pred) {
            bail_code!(Code::InvalidInput, "{at}: {pred} is an external data predicate and cannot be given as input" / "{at}: {pred} は外部データの述語なので、入力には書けません");
        }
        let types: Option<Vec<&TypeKind>> = kb.sigs.get(&pred).map(|s| s.params.iter().map(|p| &p.2).collect());
        if let Some(t) = &types {
            if t.len() != f.args.len() {
                bail_code!(Code::InvalidInput, "{at}: {pred} takes {} argument(s) ({} given)" / "{at}: {pred} の引数は {} 個です（{} 個あります）", t.len(), f.args.len());
            }
        }
        let mut args = vec![];
        for (j, a) in f.args.iter().enumerate() {
            let ty = types.as_ref().map(|t| t[j]);
            let v = value(a, ty).map_err(|e| err_code!(Code::InvalidInput, "{at}.args[{j}]: {e}"))?;
            args.push(Term::Const { value: v });
        }
        let atom = Atom { pred: pred.clone(), args };
        let meta = Meta { src: Some(Source { source_id: source.clone(), location: Some(f.location.clone().unwrap_or_else(|| format!("#{}", k + 1))), license: None }), ..Default::default() };
        if let Some((md, _)) = pred.rsplit_once('.') {
            used.insert(md.to_string());
        }
        if assumed {
            m.items.push(Item::Assume(Assume { id: Some(format!("in{}", k + 1)), atom, confirmed: false, by: source.clone(), reason: f.reason.clone(), meta }));
        } else {
            if f.reason.is_some() {
                bail_code!(Code::InvalidInput, "{at}: reason is only allowed in assumptions" / "{at}: reason は assumptions にだけ書けます");
            }
            m.items.push(Item::Fact(Fact { atom, authority: None, meta }));
        }
    }
    m.imports = used.into_iter().map(|md| Import { alias: md.replace('.', "_"), module: md, version: None }).collect();
    Ok(m)
}

/// The program with the input module added (replacing an earlier one).
pub fn apply(prog: &Program, kb: &Kb, input: &Input) -> Result<Program> {
    if prog.modules.iter().any(|m| m.name == INPUT_MODULE) {
        bail_code!(Code::InvalidInput, "the knowledge base already has a module {INPUT_MODULE}" / "知識ベースにすでに {INPUT_MODULE} モジュールがあります");
    }
    let mut p = prog.clone();
    p.modules.push(module(kb, input)?);
    p.normalize();
    Ok(p)
}

fn value(j: &J, ty: Option<&TypeKind>) -> Result<Value> {
    let v = match (j, ty) {
        (J::Bool(b), _) => Value::Bool(*b),
        (J::Number(n), _) => Value::Int(n.as_i64().ok_or_else(|| tanyhow!("{n} is not an integer" / "{n} は整数ではありません"))?),
        (J::String(s), Some(TypeKind::Date)) => {
            crate::util::parse_date(s)?;
            Value::Date(s.clone())
        }
        (J::String(s), _) => Value::Str(s.clone()),
        (other, _) => tbail!("{other} cannot be used as a value (use a string, integer or boolean)" / "{other} は値として使えません（文字列、整数、真偽値）"),
    };
    if let Some(t) = ty {
        check_value(t, &v)?;
    }
    Ok(v)
}

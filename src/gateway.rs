//! L3 gateway: natural language -> Daigo IR through an LLM, checked by the kernel.
//! The LLM only translates. Its output is decoded against a JSON Schema built from the knowledge base,
//! then checked again here; errors go back to the LLM with candidates (CEGIS) until it is right,
//! `max_retries` runs out, or it repeats itself. Values not found in the input become unconfirmed
//! assumptions, and answers are applied only when the input states them literally.

use crate::lang::ls;
use crate::contract::{Code, CodeExt};
use crate::ext::ExecPolicy;
use crate::ir::*;
use crate::kb::Kb;
use crate::ops::check_value;
use crate::syntax::{atom_text, value_text};
use anyhow::Result;
use serde::Serialize;
use serde_json::{json, Value as J};
use std::collections::BTreeSet;
use std::time::Duration;
use schemars::JsonSchema;

pub const INPUT_MODULE: &str = "l3.input";
const OPS: [&str; 5] = ["infer", "abduce", "diagnose", "verify_plan", "plan"];

// ------------------------------------------------------------------ LLM backends

pub struct Llm {
    /// ollama:MODEL / openai:MODEL / exec:COMMAND
    pub spec: String,
    pub url: Option<String>,
    pub timeout: Duration,
    pub exec: ExecPolicy,
}

impl Llm {
    pub fn id(&self) -> String {
        if self.spec.starts_with("exec:") {
            "exec".into()
        } else {
            self.spec.clone()
        }
    }

    /// One chat completion. With a schema the reply is constrained to it where the backend can do that.
    pub fn complete(&self, messages: &[(String, String)], schema: Option<&J>) -> Result<String> {
        let msgs: Vec<J> = messages.iter().map(|(r, c)| json!({ "role": r, "content": c })).collect();
        let (backend, rest) = self.spec.split_once(':').ok_or_else(|| err_code!(Code::Usage, "--llm must be ollama:<model>, openai:<model> or exec:<command>" / "--llm は ollama:モデル、openai:モデル、exec:コマンド のどれかで指定してください"))?;
        match backend {
            "ollama" => {
                let url = self.url.clone().unwrap_or_else(|| std::env::var("OLLAMA_HOST").map(|h| if h.starts_with("http") { h } else { format!("http://{h}") }).unwrap_or_else(|_| "http://127.0.0.1:11434".into()));
                let mut body = json!({ "model": rest, "messages": msgs, "stream": false, "options": { "temperature": 0, "seed": 0 } });
                if let Some(s) = schema {
                    body["format"] = s.clone();
                }
                let r = self.post(&format!("{}/api/chat", url.trim_end_matches('/')), &body, None)?;
                r.pointer("/message/content").and_then(|c| c.as_str()).map(String::from).ok_or_else(|| err_code!(Code::LlmError, "the LLM response has no message.content" / "LLM の応答に message.content がありません"))
            }
            "openai" => {
                let url = self.url.clone().unwrap_or_else(|| "https://api.openai.com/v1".into());
                let key = std::env::var("DAIGO_LLM_API_KEY").or_else(|_| std::env::var("OPENAI_API_KEY")).ok();
                let mut body = json!({ "model": rest, "messages": msgs, "temperature": 0, "seed": 0 });
                if let Some(s) = schema {
                    body["response_format"] = json!({ "type": "json_schema", "json_schema": { "name": "daigo_translation", "schema": s } });
                }
                let r = self.post(&format!("{}/chat/completions", url.trim_end_matches('/')), &body, key.as_deref())?;
                r.pointer("/choices/0/message/content").and_then(|c| c.as_str()).map(String::from).ok_or_else(|| err_code!(Code::LlmError, "the LLM response has no choices[0].message.content" / "LLM の応答に choices[0].message.content がありません"))
            }
            "exec" => {
                let input = serde_json::to_vec(&json!({ "messages": msgs, "schema": schema }))?;
                let out = self.exec.run("LLM", rest, &input, &[])?;
                Ok(String::from_utf8_lossy(&out).into_owned())
            }
            other => bail_code!(Code::Usage, "unknown LLM kind {other} (ollama / openai / exec)" / "LLM の種類 {other} は使えません（ollama / openai / exec）"),
        }
    }

    fn post(&self, url: &str, body: &J, key: Option<&str>) -> Result<J> {
        let agent = ureq::AgentBuilder::new().timeout(self.timeout).build();
        let mut req = agent.post(url).set("Content-Type", "application/json");
        if let Some(k) = key {
            req = req.set("Authorization", &format!("Bearer {k}"));
        }
        match req.send_string(&body.to_string()) {
            Ok(r) => Ok(serde_json::from_str(&r.into_string()?)?),
            Err(ureq::Error::Status(code, r)) => bail_code!(Code::LlmError, "the LLM returned HTTP {code}: {}" / "LLM が HTTP {code} を返しました: {}", r.into_string().unwrap_or_default().chars().take(300).collect::<String>()),
            Err(e) => bail_code!(Code::LlmError, "cannot connect to the LLM ({url}): {e}" / "LLM（{url}）に接続できません: {e}"),
        }
    }
}

// ------------------------------------------------------------------ vocabulary and schema

struct PredV {
    name: String,
    /// type is unknown for derived predicates without a `pred` declaration
    params: Vec<(String, Option<TypeKind>)>,
    known: Vec<Vec<String>>,
}

struct Vocab {
    inputs: Vec<PredV>,
    goals: Vec<PredV>,
    holes: Vec<(String, TypeKind, Option<String>)>,
    actions: Vec<(String, Vec<(String, Option<TypeKind>)>, i64)>,
    /// every string the knowledge base already uses
    consts: BTreeSet<String>,
    /// facts already in the knowledge base, as text
    known_facts: BTreeSet<String>,
}

/// The public interface: exported predicates (all of a module's when it exports nothing).
/// Inputs are the ones no rule derives and no external source fills.
fn vocab(prog: &Program, kb: &Kb) -> Vocab {
    let defined = kb.defined_preds();
    let exported: BTreeSet<String> = prog
        .modules
        .iter()
        .flat_map(|m| {
            let all = m.exports.is_empty();
            defined.iter().filter(move |p| p.rsplit_once('.').map_or(false, |(mm, base)| mm == m.name && (all || m.exports.iter().any(|e| e == base)))).cloned()
        })
        .collect();
    let derived: BTreeSet<&str> = kb.rules.iter().map(|r| r.rule.head.pred.as_str()).collect();
    let mk = |p: &String| {
        let params: Vec<(String, Option<TypeKind>)> = match kb.sigs.get(p) {
            Some(sig) => sig.params.iter().map(|(n, _, t)| (n.clone(), Some(t.clone()))).collect(),
            None => {
                let head = kb.rules.iter().find(|r| &r.rule.head.pred == p).map(|r| r.rule.head.args.clone()).unwrap_or_default();
                head.iter()
                    .enumerate()
                    .map(|(i, t)| match t {
                        Term::Var { name } => (name.to_lowercase(), None),
                        _ => (format!("arg{}", i + 1), None),
                    })
                    .collect()
            }
        };
        let mut known = vec![BTreeSet::new(); params.len()];
        for f in kb.facts.iter().filter(|f| &f.fact.atom.pred == p) {
            for (i, t) in f.fact.atom.args.iter().enumerate() {
                if let (Term::Const { value: Value::Str(s) }, Some(k)) = (t, known.get_mut(i)) {
                    if k.len() < 8 {
                        k.insert(s.clone());
                    }
                }
            }
        }
        PredV { name: p.clone(), params, known: known.into_iter().map(|k| k.into_iter().collect()).collect() }
    };
    let inputs = exported.iter().filter(|p| !derived.contains(p.as_str()) && !kb.externals.contains_key(*p) && kb.sigs.contains_key(*p)).map(mk).collect();
    // conclusions first: they are what questions are usually about
    let mut goals: Vec<PredV> = exported.iter().filter(|p| derived.contains(p.as_str())).map(mk).collect();
    goals.extend(exported.iter().filter(|p| !derived.contains(p.as_str())).map(mk));
    let mut consts = BTreeSet::new();
    for a in kb.facts.iter().map(|f| &f.fact.atom).chain(kb.assumes.iter().map(|a| &a.a.atom)) {
        for t in &a.args {
            if let Term::Const { value: Value::Str(s) } = t {
                consts.insert(s.clone());
            }
        }
    }
    for t in kb.types.values() {
        if let TypeKind::Enum { values } = t {
            consts.extend(values.iter().cloned());
        }
    }
    let holes = kb.holes.values().map(|h| (h.name.clone(), h.ty.clone(), h.decl.ask.clone())).collect();
    let actions = kb
        .actions
        .iter()
        .map(|a| {
            let ps = a
                .a
                .params
                .iter()
                .map(|p| {
                    let ty = a.a.pre.iter().find_map(|l| match l {
                        Lit::Atom { atom } => atom.args.iter().position(|t| matches!(t, Term::Var { name } if name == p)).and_then(|i| kb.sigs.get(&atom.pred).map(|s| s.params[i].2.clone())),
                        _ => None,
                    });
                    (p.clone(), ty)
                })
                .collect();
            (a.id.clone(), ps, a.a.cost)
        })
        .collect();
    let known_facts = kb.facts.iter().map(|f| atom_text(&f.fact.atom)).collect();
    Vocab { inputs, goals, holes, actions, consts, known_facts }
}

fn ty_text(t: &TypeKind) -> String {
    match t {
        TypeKind::Bool => "bool".into(),
        TypeKind::Str => "str".into(),
        TypeKind::Id => "id".into(),
        TypeKind::Date => ls("date (YYYY-MM-DD)", "date（YYYY-MM-DD）").into(),
        TypeKind::Int { min, max } | TypeKind::Money { min, max } => match (min, max) {
            (None, None) => "int".into(),
            _ => format!("int({}..{})", min.map(|x| x.to_string()).unwrap_or_default(), max.map(|x| x.to_string()).unwrap_or_default()),
        },
        TypeKind::Enum { values } => values.iter().map(|v| format!("\"{v}\"")).collect::<Vec<_>>().join(" | "),
    }
}

fn val_schema(t: Option<&TypeKind>) -> J {
    match t {
        None => json!({ "type": ["string", "integer", "boolean"] }),
        Some(TypeKind::Bool) => json!({ "type": "boolean" }),
        Some(TypeKind::Str) | Some(TypeKind::Id) => json!({ "type": "string" }),
        Some(TypeKind::Date) => json!({ "type": "string", "pattern": "^[0-9]{4}-[0-9]{2}-[0-9]{2}$" }),
        Some(TypeKind::Int { min, max }) | Some(TypeKind::Money { min, max }) => {
            let mut s = json!({ "type": "integer" });
            if let Some(m) = min {
                s["minimum"] = json!(m);
            }
            if let Some(m) = max {
                s["maximum"] = json!(m);
            }
            s
        }
        Some(TypeKind::Enum { values }) => json!({ "type": "string", "enum": values }),
    }
}

fn tuple(items: Vec<J>) -> J {
    let n = items.len();
    json!({ "type": "array", "prefixItems": items, "minItems": n, "maxItems": n })
}

fn one_of(v: Vec<J>) -> J {
    if v.is_empty() {
        json!({ "type": "null" })
    } else {
        json!({ "anyOf": v })
    }
}

fn schema(v: &Vocab) -> J {
    let var = json!({ "type": "object", "properties": { "var": { "type": "string", "pattern": "^[A-Z][A-Za-z0-9_]*$" } }, "required": ["var"] });
    let goal = one_of(
        v.goals
            .iter()
            .map(|p| json!({ "type": "object", "properties": { "pred": { "enum": [p.name] }, "args": tuple(p.params.iter().map(|(_, t)| json!({ "anyOf": [val_schema(t.as_ref()), var] })).collect()) }, "required": ["pred", "args"] }))
            .collect(),
    );
    let fact = one_of(
        v.inputs
            .iter()
            .map(|p| json!({ "type": "object", "properties": { "pred": { "enum": [p.name] }, "args": tuple(p.params.iter().map(|(_, t)| val_schema(t.as_ref())).collect()), "quote": { "type": "string" } }, "required": ["pred", "args", "quote"] }))
            .collect(),
    );
    let answer = one_of(v.holes.iter().map(|(n, t, _)| json!({ "type": "object", "properties": { "hole": { "enum": [n] }, "value": val_schema(Some(t)), "quote": { "type": "string" } }, "required": ["hole", "value", "quote"] })).collect());
    let step = one_of(v.actions.iter().map(|(n, ps, _)| json!({ "type": "object", "properties": { "action": { "enum": [n] }, "args": tuple(ps.iter().map(|(_, t)| val_schema(t.as_ref())).collect()) }, "required": ["action", "args"] })).collect());
    json!({
        "type": "object",
        "properties": {
            "kind": { "enum": ["query", "unanswerable"] },
            "reason": { "type": "string" },
            "op": { "enum": OPS },
            "goal": { "anyOf": [goal, { "type": "null" }] },
            "facts": { "type": "array", "items": fact },
            "answers": { "type": "array", "items": answer },
            "steps": { "type": "array", "items": step }
        },
        "required": ["kind", "reason", "op", "goal", "facts", "answers", "steps"]
    })
}

fn system_prompt(v: &Vocab) -> String {
    let mut s = String::from(
        ls("You are a translator. Translate the user's text into JSON that uses only the vocabulary below. Do not judge or reason (the kernel does that).\n\
\n\
JSON to output:\n\
- kind: normally \"query\". If the question cannot be expressed in the vocabulary or is outside the knowledge base, use \"unanswerable\" and give the reason in reason. Do not answer a different question instead.\n\
- op: infer (does it hold) / abduce (does it hold, and what information is missing to decide) / diagnose (contradictions, or why it does not hold) / verify_plan (may this sequence of actions run) / plan (a sequence of actions that reaches the goal). If unsure, abduce.\n\
- goal: {\"pred\": predicate, \"args\": [...]}. Use {\"var\": \"X\"} for an unknown argument. null for verify_plan without a goal.\n\
- facts: only facts stated in the text. {\"pred\", \"args\", \"quote\"}. quote copies the supporting part of the input word for word.\n\
- answers: only when the text clearly answers a question (hole). {\"hole\", \"value\", \"quote\"}. Leave it out otherwise.\n\
- steps: the actions to check with verify_plan. {\"action\", \"args\"}. [] for other ops.\n\
- Do not fill in values by guessing. Leave out what cannot be determined.\n\
\n\
Vocabulary:\n", "あなたは翻訳器です。利用者の文章を、下の語彙だけを使った JSON に翻訳します。判断や推論はしません（判断はカーネルがします）。\n\
\n\
出力する JSON:\n\
- kind: ふつうは \"query\"。語彙で表せない質問や、知識ベースの範囲外の質問なら \"unanswerable\" にして、reason に理由を書く。別のものに言い換えて答えようとしない。\n\
- op: infer（成り立つか）/ abduce（成り立つかと、決めるのに足りない情報）/ diagnose（矛盾や、成り立たない理由）/ verify_plan（行動の列を実行してよいか）/ plan（ゴールに届く行動の列）。迷ったら abduce。\n\
- goal: {\"pred\": 述語, \"args\": [...]}。値がわからない引数は {\"var\": \"X\"}。verify_plan でゴールがなければ null。\n\
- facts: 文章に書かれている事実だけ。{\"pred\", \"args\", \"quote\"}。quote には根拠になった入力の一部を一字一句そのまま写す。\n\
- answers: 質問（hole）への答えが文章にはっきり書かれているときだけ。{\"hole\", \"value\", \"quote\"}。書かれていなければ入れない。\n\
- steps: verify_plan で検証する行動の列。{\"action\", \"args\"}。ほかの op では []。\n\
- 推測で値を補わない。値を決められないものは入れない。\n\
\n\
語彙:\n"),
    );
    s.push_str(ls("Fact predicates (for facts):\n", "事実の述語（facts に使う）:\n"));
    for p in &v.inputs {
        s.push_str(&pred_line(p));
    }
    s.push_str(ls("Goal predicates:\n", "ゴールの述語:\n"));
    for p in &v.goals {
        s.push_str(&pred_line(p));
    }
    if !v.holes.is_empty() {
        s.push_str(ls("Questions (holes, for answers):\n", "質問（hole、answers に使う）:\n"));
        for (n, t, ask) in &v.holes {
            s.push_str(&format!("  {n}: {}{}\n", ty_text(t), ask.as_ref().map(|a| l!("  \"{a}\"" / "  「{a}」")).unwrap_or_default()));
        }
    }
    if !v.actions.is_empty() {
        s.push_str(ls("Actions (for steps):\n", "行動（steps に使う）:\n"));
        for (n, ps, cost) in &v.actions {
            s.push_str(&l!("  {n}({})  cost {cost}\n" / "  {n}({})  コスト {cost}\n", ps.iter().map(|(p, t)| format!("{p}{}", t.as_ref().map(|t| format!(": {}", ty_text(t))).unwrap_or_default())).collect::<Vec<_>>().join(", ")));
        }
    }
    s
}

fn pred_line(p: &PredV) -> String {
    let params = p.params.iter().map(|(n, t)| format!("{n}{}", t.as_ref().map(|t| format!(": {}", ty_text(t))).unwrap_or_default())).collect::<Vec<_>>().join(", ");
    let known: Vec<String> = p.params.iter().zip(&p.known).filter(|(_, k)| !k.is_empty()).map(|((n, _), k)| format!("{n} = {}", k.join(", "))).collect();
    format!("  {}({params}){}\n", p.name, if known.is_empty() { String::new() } else { l!("  known values: {}" / "  既知の値: {}", known.join("; ")) })
}

// ------------------------------------------------------------------ checking a draft

#[derive(Serialize, Clone, JsonSchema)]
pub struct TErr {
    pub at: String,
    pub message: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub candidates: Vec<String>,
}

#[derive(Serialize, Clone, JsonSchema)]
pub struct FactOut {
    pub atom: String,
    /// fact / assume
    pub kind: String,
    pub quote: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Serialize, Clone, JsonSchema)]
pub struct AnswerOut {
    pub hole: String,
    pub value: J,
    pub quote: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub why_not_applied: Option<String>,
}

#[derive(Serialize, Clone, JsonSchema)]
pub struct Translation {
    pub op: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub goal: Option<String>,
    pub facts: Vec<FactOut>,
    pub answers: Vec<AnswerOut>,
    pub suggested_answers: Vec<AnswerOut>,
    pub steps: Vec<String>,
    /// the generated module, as text
    pub module: String,
}

struct Checked {
    tr: Translation,
    module: Module,
    goal: Option<Atom>,
    steps: Vec<Atom>,
    answers: Vec<(String, Value)>,
}

fn lev(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for i in 1..=a.len() {
        let mut cur = vec![i; b.len() + 1];
        for j in 1..=b.len() {
            cur[j] = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + usize::from(a[i - 1] != b[j - 1]));
        }
        prev = cur;
    }
    prev[b.len()]
}

fn nearest<'a>(name: &str, all: impl Iterator<Item = &'a String>) -> Vec<String> {
    let last = |s: &str| s.rsplit('.').next().unwrap_or(s).to_string();
    let mut v: Vec<(usize, String)> = all.map(|c| (lev(&last(name), &last(c)).min(lev(name, c)), c.clone())).collect();
    v.sort();
    v.into_iter().take(3).map(|x| x.1).collect()
}

/// Full-width ASCII to ASCII, lower case, spaces collapsed.
fn norm(s: &str) -> String {
    let mapped: String = s
        .chars()
        .map(|c| match c {
            '\u{FF01}'..='\u{FF5E}' => char::from_u32(c as u32 - 0xFEE0).unwrap_or(c),
            '\u{3000}' => ' ',
            _ => c,
        })
        .collect::<String>()
        .to_lowercase();
    mapped.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn numbers(text: &str) -> BTreeSet<i64> {
    let mut out = BTreeSet::new();
    let mut cur = String::new();
    let cs: Vec<char> = text.chars().collect();
    for (i, c) in cs.iter().enumerate() {
        if c.is_ascii_digit() {
            cur.push(*c);
        } else if *c == ',' && !cur.is_empty() && cs.get(i + 1).map_or(false, |n| n.is_ascii_digit()) {
            continue;
        } else if !cur.is_empty() {
            out.extend(cur.parse::<i64>().ok());
            cur.clear();
        }
    }
    out.extend(cur.parse::<i64>().ok());
    out
}

/// `needle` occurs in `text`, and an ASCII alphanumeric edge of it is not glued to more ASCII letters, digits or `_`.
fn contains_token(text: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let word = |c: Option<char>| c.map_or(false, |c| c.is_ascii_alphanumeric() || c == '_');
    let (first, last) = (needle.chars().next(), needle.chars().last());
    text.match_indices(needle).any(|(i, _)| {
        let before = text[..i].chars().next_back();
        let after = text[i + needle.len()..].chars().next();
        !(word(first) && word(before)) && !(word(last) && word(after))
    })
}

fn grounded(v: &Value, text: &str, nums: &BTreeSet<i64>) -> bool {
    match v {
        Value::Str(s) => !s.trim().is_empty() && contains_token(text, &norm(s)),
        Value::Int(i) => nums.contains(i),
        Value::Date(d) => contains_token(text, d) || contains_token(text, &d.replace('-', "/")),
        Value::Bool(_) => false,
    }
}

fn to_value(j: &J, ty: Option<&TypeKind>) -> Result<Value> {
    let v = match (j, ty) {
        (J::Bool(b), _) => Value::Bool(*b),
        (J::Number(n), _) => Value::Int(n.as_i64().ok_or_else(|| err_code!(Code::InvalidInput, "{n} is not an integer" / "{n} は整数ではありません"))?),
        (J::String(s), Some(TypeKind::Date)) => {
            crate::util::parse_date(s)?;
            Value::Date(s.clone())
        }
        (J::String(s), Some(TypeKind::Int { .. } | TypeKind::Money { .. })) => Value::Int(s.replace([',', '_'], "").parse().map_err(|_| err_code!(Code::InvalidInput, "\"{s}\" is not an integer" / "\"{s}\" は整数ではありません"))?),
        (J::String(s), _) => Value::Str(s.clone()),
        (other, _) => bail_code!(Code::InvalidInput, "{other} cannot be used as a value" / "{other} は値として使えません"),
    };
    if let Some(t) = ty {
        check_value(t, &v)?;
    }
    Ok(v)
}

fn type_candidates(t: &TypeKind) -> Vec<String> {
    match t {
        TypeKind::Enum { values } => values.clone(),
        other => vec![ty_text(other)],
    }
}

fn arr<'a>(j: &'a J, k: &str) -> &'a [J] {
    j.get(k).and_then(|x| x.as_array()).map(|v| v.as_slice()).unwrap_or(&[])
}

fn check(prog: &Program, v: &Vocab, draft: &J, input: &str, llm_id: &str) -> std::result::Result<Checked, Vec<TErr>> {
    let mut errs = vec![];
    let err = |errs: &mut Vec<TErr>, at: String, message: String, candidates: Vec<String>| errs.push(TErr { at, message, candidates });
    let text = norm(input);
    let nums = numbers(&text);
    let op = draft.get("op").and_then(|o| o.as_str()).unwrap_or("");
    if !OPS.contains(&op) {
        err(&mut errs, "op".into(), l!("op \"{op}\" is not allowed" / "op \"{op}\" は使えません"), OPS.iter().map(|s| s.to_string()).collect());
    }
    // args of one atom against a signature
    let args_of = |errs: &mut Vec<TErr>, at: &str, j: &J, types: &[Option<TypeKind>], vars: bool| -> Option<Vec<Term>> {
        let a = j.as_array()?;
        if a.len() != types.len() {
            errs.push(TErr { at: at.into(), message: l!("expected {} argument(s) ({} given)" / "引数は {} 個です（{} 個あります）", types.len(), a.len()), candidates: vec![] });
            return None;
        }
        let mut out = vec![];
        for (i, (x, t)) in a.iter().zip(types).enumerate() {
            if let (true, Some(name)) = (vars, x.get("var").and_then(|n| n.as_str())) {
                out.push(Term::Var { name: name.to_string() });
                continue;
            }
            match to_value(x, t.as_ref()) {
                Ok(value) => out.push(Term::Const { value }),
                Err(e) => errs.push(TErr { at: format!("{at}.args[{i}]"), message: e.to_string(), candidates: t.as_ref().map(type_candidates).unwrap_or_default() }),
            }
        }
        (out.len() == a.len()).then_some(out)
    };
    let find = |list: &[PredV], name: &str| list.iter().position(|p| p.name == name);
    // a string in a question or a step must come from the input or the knowledge base; anything else is a placeholder
    let placeholder = |errs: &mut Vec<TErr>, at: &str, args: &[Term]| {
        for (i, t) in args.iter().enumerate() {
            if let Term::Const { value: Value::Str(x) } = t {
                if !grounded(&Value::Str(x.clone()), &text, &nums) && !v.consts.contains(x) {
                    errs.push(TErr { at: format!("{at}.args[{i}]"), message: l!("\"{x}\" is neither in the input nor in the knowledge base. Use {{\"var\": \"X\"}} for unknown values" / "\"{x}\" は入力にも知識ベースにもない値です。わからない値は {{\"var\": \"X\"}} にしてください"), candidates: vec![] });
                }
            }
        }
    };
    // goal
    let mut goal = None;
    match draft.get("goal") {
        Some(J::Null) | None => {
            if matches!(op, "infer" | "abduce" | "plan") {
                err(&mut errs, "goal".into(), l!("{op} needs a goal" / "{op} にはゴールが必要です"), vec![]);
            }
        }
        Some(g) => {
            let name = g.get("pred").and_then(|p| p.as_str()).unwrap_or("");
            match find(&v.goals, name) {
                None => err(&mut errs, "goal.pred".into(), l!("there is no goal predicate {name}" / "ゴールの述語 {name} はありません"), nearest(name, v.goals.iter().map(|p| &p.name))),
                Some(i) => {
                    let types: Vec<Option<TypeKind>> = v.goals[i].params.iter().map(|p| p.1.clone()).collect();
                    if let Some(args) = args_of(&mut errs, "goal", g.get("args").unwrap_or(&J::Null), &types, true) {
                        placeholder(&mut errs, "goal", &args);
                        goal = Some(Atom { pred: name.to_string(), args });
                    }
                }
            }
        }
    }
    // facts
    let mut module = Module::new(INPUT_MODULE);
    let mut facts = vec![];
    let mut seen = BTreeSet::new();
    for (k, f) in arr(draft, "facts").iter().enumerate() {
        let at = format!("facts[{k}]");
        let name = f.get("pred").and_then(|p| p.as_str()).unwrap_or("");
        let Some(i) = find(&v.inputs, name) else {
            let msg = if v.goals.iter().any(|g| g.name == name) { l!("{name} is derived by rules and cannot be stated as a fact" / "{name} はルールで導かれる述語なので、事実としては書けません") } else { l!("there is no fact predicate {name}" / "事実の述語 {name} はありません") };
            err(&mut errs, format!("{at}.pred"), msg, nearest(name, v.inputs.iter().map(|p| &p.name)));
            continue;
        };
        let types: Vec<Option<TypeKind>> = v.inputs[i].params.iter().map(|p| p.1.clone()).collect();
        let Some(args) = args_of(&mut errs, &at, f.get("args").unwrap_or(&J::Null), &types, false) else { continue };
        let atom = Atom { pred: name.to_string(), args };
        let t = atom_text(&atom);
        if !seen.insert(t.clone()) {
            continue;
        }
        if v.known_facts.contains(&t) {
            facts.push(FactOut { atom: t, kind: "known".into(), quote: String::new(), reason: Some(ls("already in the knowledge base", "知識ベースにすでにあります").into()) });
            continue;
        }
        // stating the goal itself as input would answer the question by assertion
        if let Some(g) = &goal {
            if g.pred == atom.pred && g.args.iter().zip(&atom.args).all(|(a, b)| matches!(a, Term::Var { .. }) || a == b) {
                err(&mut errs, format!("{at}"), ls("this states the goal being asked as a fact. Remove it from facts unless the input states it as a fact", "質問しているゴールそのものを事実として書いています。入力に事実として書かれていなければ facts から外してください").into(), vec![]);
                continue;
            }
        }
        // a value known only in another position is most likely in the wrong place
        let known = &v.inputs[i].known;
        let mut misplaced = false;
        for (j, t) in atom.args.iter().enumerate() {
            if let Term::Const { value: Value::Str(x) } = t {
                if !known[j].is_empty() && !known[j].contains(x) {
                    if let Some(o) = known.iter().position(|k| k.contains(x)) {
                        err(&mut errs, format!("{at}.args[{j}]"), l!("\"{x}\" is a value of {}. Is it in the position of {}?" / "\"{x}\" は {} の値です。{} の位置に置いていませんか", v.inputs[i].params[o].0, v.inputs[i].params[j].0), known[j].clone());
                        misplaced = true;
                    }
                }
            }
        }
        if misplaced {
            continue;
        }
        let quote = f.get("quote").and_then(|q| q.as_str()).unwrap_or("").to_string();
        let quote_ok = !quote.trim().is_empty() && text.contains(&norm(&quote));
        // each value must appear in the quoted evidence itself, not just somewhere in the input
        let (qt, qn) = (norm(&quote), numbers(&norm(&quote)));
        let missing: Vec<String> = atom
            .args
            .iter()
            .zip(&v.inputs[i].params)
            .filter_map(|(t, (pn, _))| match t {
                Term::Const { value } if !grounded(value, &qt, &qn) => Some(format!("{pn}={}", value_text(value))),
                _ => None,
            })
            .collect();
        let src = Some(Source { source_id: "l3:input".into(), location: Some(quote.clone()), license: None });
        if quote_ok && missing.is_empty() {
            module.items.push(Item::Fact(Fact { atom, authority: None, meta: Meta { src, ..Default::default() } }));
            facts.push(FactOut { atom: t, kind: "fact".into(), quote, reason: None });
        } else {
            let reason = if quote_ok { l!("inferred from \"{quote}\" (values not in the input: {})" / "「{quote}」から推定（入力にない値: {}）", missing.join(", ")) } else { ls("the quoted evidence is not in the input", "根拠の引用が入力にありません").to_string() };
            module.items.push(Item::Assume(Assume { id: Some(format!("in{}", facts.len() + 1)), atom, confirmed: false, by: format!("llm:{llm_id}"), reason: Some(reason.clone()), meta: Meta { src, ..Default::default() } }));
            facts.push(FactOut { atom: t, kind: "assume".into(), quote, reason: Some(reason) });
        }
    }
    // answers
    let (mut applied, mut suggested, mut answers) = (vec![], vec![], vec![]);
    for (k, a) in arr(draft, "answers").iter().enumerate() {
        let at = format!("answers[{k}]");
        let name = a.get("hole").and_then(|h| h.as_str()).unwrap_or("").trim_start_matches('?').to_string();
        let Some((hn, ty, _)) = v.holes.iter().find(|(n, _, _)| *n == name || n.rsplit('.').next() == Some(&name)) else {
            err(&mut errs, format!("{at}.hole"), l!("there is no hole ?{name}" / "hole ?{name} はありません"), nearest(&name, v.holes.iter().map(|h| &h.0)));
            continue;
        };
        let value = match to_value(a.get("value").unwrap_or(&J::Null), Some(ty)) {
            Ok(x) => x,
            Err(e) => {
                err(&mut errs, format!("{at}.value"), e.to_string(), type_candidates(ty));
                continue;
            }
        };
        let quote = a.get("quote").and_then(|q| q.as_str()).unwrap_or("").to_string();
        let quote_ok = !quote.trim().is_empty() && text.contains(&norm(&quote));
        let why = if !quote_ok {
            Some(ls("the quoted evidence is not in the input", "根拠の引用が入力にありません").to_string())
        } else if matches!(value, Value::Bool(_)) {
            Some(ls("a true/false answer inferred from text needs confirmation", "真偽の答えは文章からの推定になるため、確認が必要です").to_string())
        } else if !grounded(&value, &norm(&quote), &numbers(&norm(&quote))) {
            Some(l!("value {} is not in the input" / "値 {} が入力にありません", value_text(&value)))
        } else {
            None
        };
        let plain = match &value {
            Value::Int(i) => json!(i),
            Value::Bool(b) => json!(b),
            Value::Str(x) | Value::Date(x) => json!(x),
        };
        let out = AnswerOut { hole: hn.clone(), value: plain, quote, why_not_applied: why.clone() };
        if why.is_none() {
            answers.push((hn.clone(), value));
            applied.push(out);
        } else {
            suggested.push(out);
        }
    }
    // steps
    let mut steps = vec![];
    for (k, s) in arr(draft, "steps").iter().enumerate() {
        let at = format!("steps[{k}]");
        let name = s.get("action").and_then(|a| a.as_str()).unwrap_or("");
        let Some((an, ps, _)) = v.actions.iter().find(|(n, _, _)| n == name) else {
            err(&mut errs, format!("{at}.action"), l!("there is no action {name}" / "行動 {name} はありません"), nearest(name, v.actions.iter().map(|a| &a.0)));
            continue;
        };
        let types: Vec<Option<TypeKind>> = ps.iter().map(|p| p.1.clone()).collect();
        if let Some(args) = args_of(&mut errs, &at, s.get("args").unwrap_or(&J::Null), &types, false) {
            placeholder(&mut errs, &at, &args);
            steps.push(Atom { pred: an.clone(), args });
        }
    }
    if op == "verify_plan" && steps.is_empty() && errs.is_empty() {
        err(&mut errs, "steps".into(), ls("verify_plan needs a sequence of actions", "verify_plan には行動の列が必要です").into(), v.actions.iter().map(|a| a.0.clone()).take(5).collect());
    }
    if op != "verify_plan" && !arr(draft, "steps").is_empty() {
        err(&mut errs, "steps".into(), l!("steps are only for verify_plan (op is {op}). To check a sequence of actions set op to verify_plan; otherwise set steps to []" / "steps は verify_plan のときだけ書きます（op は {op}）。行動の列を検証したいなら op を verify_plan に、そうでなければ steps を [] にしてください"), vec![]);
    }
    if !errs.is_empty() {
        return Err(errs);
    }
    // the module must resolve with the rest of the knowledge base
    let used: BTreeSet<String> = module
        .items
        .iter()
        .map(|it| match it {
            Item::Fact(f) => f.atom.pred.clone(),
            Item::Assume(a) => a.atom.pred.clone(),
            _ => String::new(),
        })
        .filter_map(|p| p.rsplit_once('.').map(|(m, _)| m.to_string()))
        .collect();
    module.imports = used.into_iter().map(|m| Import { alias: m.replace('.', "_"), module: m, version: None }).collect();
    let mut p2 = prog.clone();
    p2.modules.retain(|m| m.name != INPUT_MODULE);
    p2.modules.push(module.clone());
    if let Err(e) = crate::kb::resolve(&p2) {
        return Err(vec![TErr { at: "facts".into(), message: e.to_string(), candidates: vec![] }]);
    }
    let tr = Translation {
        op: op.to_string(),
        goal: goal.as_ref().map(atom_text),
        facts,
        answers: applied,
        suggested_answers: suggested,
        steps: steps.iter().map(atom_text).collect(),
        module: crate::syntax::module_text(&module),
    };
    Ok(Checked { tr, module, goal, steps, answers })
}

// ------------------------------------------------------------------ the loop

#[derive(Serialize, JsonSchema)]
pub struct Attempt {
    pub n: usize,
    pub output: J,
    pub errors: Vec<TErr>,
}

#[derive(Serialize, JsonSchema)]
pub struct Explanation {
    pub text: String,
    pub by: String,
    pub accepted: bool,
    /// names and numbers in the text that the kernel output does not contain
    pub unsupported: Vec<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct AskOut {
    /// answered / unanswerable / translation_failed
    pub status: String,
    pub input: String,
    pub llm: String,
    pub attempts: Vec<Attempt>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub translation: Option<Translation>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<J>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub receipt_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub explanation: Option<Explanation>,
}

pub struct Translated {
    pub out: AskOut,
    pub module: Option<Module>,
    pub op: Option<QueryOp>,
    pub goal: Option<Atom>,
    pub steps: Vec<Atom>,
    pub answers: Vec<(String, Value)>,
}

fn feedback(errs: &[TErr]) -> String {
    let mut s = String::from(ls("The output has errors. Fix the following and output the whole JSON again.\n", "出力に誤りがあります。次の点を直して、JSON 全体をもう一度出力してください。\n"));
    for e in errs {
        s.push_str(&format!("- {}: {}", e.at, e.message));
        if !e.candidates.is_empty() {
            s.push_str(&l!(" (candidates: {})" / "（候補: {}）", e.candidates.join(", ")));
        }
        s.push('\n');
    }
    s
}

/// Few-shot examples, one JSON object per line: {"input": "...", "output": {...}}.
/// Each one must pass the same checks as a real translation, so examples cannot drift from the knowledge base.
pub fn load_examples(prog: &Program, kb: &Kb, path: &std::path::Path) -> Result<Vec<(String, J)>> {
    let v = vocab(prog, kb);
    let text = std::fs::read_to_string(path).map_err(|e| err_code!(Code::InvalidInput, "cannot read {}: {e}" / "{} を読めません: {e}", path.display()))?;
    let mut out = vec![];
    for (i, line) in text.lines().enumerate().filter(|(_, l)| !l.trim().is_empty() && !l.trim_start().starts_with('#')) {
        let j: J = serde_json::from_str(line).map_err(|e| err_code!(Code::InvalidInput, "{}:{}: {e}", path.display(), i + 1))?;
        let input = j.get("input").and_then(|x| x.as_str()).ok_or_else(|| err_code!(Code::InvalidInput, "{}:{}: missing input" / "{}:{}: input がありません", path.display(), i + 1))?.to_string();
        let output = j.get("output").cloned().ok_or_else(|| err_code!(Code::InvalidInput, "{}:{}: missing output" / "{}:{}: output がありません", path.display(), i + 1))?;
        if output.get("kind").and_then(|k| k.as_str()) != Some("unanswerable") {
            if let Err(errs) = check(prog, &v, &output, &input, "example") {
                bail_code!(Code::InvalidInput, "{}:{}: the example does not match the knowledge base: {}" / "{}:{}: 例が知識ベースと合いません: {}", path.display(), i + 1, errs.iter().map(|e| format!("{} {}", e.at, e.message)).collect::<Vec<_>>().join("; "));
            }
        }
        out.push((input, output));
    }
    Ok(out)
}

/// Translates `input`; never runs the query.
pub fn translate(prog: &Program, kb: &Kb, llm: &Llm, input: &str, max_retries: usize, examples: &[(String, J)]) -> Result<Translated> {
    let v = vocab(prog, kb);
    let sch = schema(&v);
    let mut msgs = vec![("system".to_string(), system_prompt(&v))];
    for (i, o) in examples {
        msgs.push(("user".into(), i.clone()));
        msgs.push(("assistant".into(), o.to_string()));
    }
    msgs.push(("user".to_string(), input.to_string()));
    let mut out = AskOut { status: "translation_failed".into(), input: input.into(), llm: llm.id(), attempts: vec![], reason: None, translation: None, result: None, receipt_id: None, explanation: None };
    let mut outputs: Vec<J> = vec![];
    for n in 1..=max_retries + 1 {
        let raw = llm.complete(&msgs, Some(&sch)).code(Code::LlmError)?;
        let draft: J = match serde_json::from_str(raw.trim()) {
            Ok(j) => j,
            Err(e) => {
                let errs = vec![TErr { at: "$".into(), message: l!("not valid JSON: {e}" / "JSON として読めません: {e}"), candidates: vec![] }];
                msgs.push(("assistant".into(), raw.clone()));
                msgs.push(("user".into(), feedback(&errs)));
                out.attempts.push(Attempt { n, output: J::String(raw), errors: errs });
                continue;
            }
        };
        if outputs.contains(&draft) {
            out.attempts.push(Attempt { n, output: draft, errors: vec![] });
            out.reason = Some(ls("the LLM returned the same output again; stopped retrying", "LLM が前と同じ出力を返したため、差し戻しを打ち切りました").into());
            return Ok(Translated { out, module: None, op: None, goal: None, steps: vec![], answers: vec![] });
        }
        outputs.push(draft.clone());
        // out of scope: return at once, never send back
        if draft.get("kind").and_then(|k| k.as_str()) == Some("unanswerable") {
            out.status = "unanswerable".into();
            out.reason = Some(draft.get("reason").and_then(|r| r.as_str()).filter(|r| !r.is_empty()).unwrap_or(ls("outside the knowledge base", "知識ベースの範囲外です")).to_string());
            out.attempts.push(Attempt { n, output: draft, errors: vec![] });
            return Ok(Translated { out, module: None, op: None, goal: None, steps: vec![], answers: vec![] });
        }
        match check(prog, &v, &draft, input, &llm.id()) {
            Ok(c) => {
                out.attempts.push(Attempt { n, output: draft, errors: vec![] });
                out.status = "answered".into();
                let op = match c.tr.op.as_str() {
                    "infer" => QueryOp::Infer,
                    "abduce" => QueryOp::Abduce,
                    "diagnose" => QueryOp::Diagnose,
                    "verify_plan" => QueryOp::VerifyPlan,
                    _ => QueryOp::Plan,
                };
                out.translation = Some(c.tr);
                return Ok(Translated { out, module: Some(c.module), op: Some(op), goal: c.goal, steps: c.steps, answers: c.answers });
            }
            Err(errs) => {
                msgs.push(("assistant".into(), draft.to_string()));
                msgs.push(("user".into(), feedback(&errs)));
                out.attempts.push(Attempt { n, output: draft, errors: errs });
            }
        }
    }
    out.reason = Some(l!("translation still invalid after {} retry(ies)" / "{} 回差し戻しても正しい翻訳になりませんでした", max_retries));
    Ok(Translated { out, module: None, op: None, goal: None, steps: vec![], answers: vec![] })
}

/// Optional wording layer: the LLM summarizes the kernel's report; any name or number it uses
/// that the report does not contain makes the summary rejected (in English, names are tokens with
/// a digit, `_`, `?` or `.`).
pub fn explain(llm: &Llm, report: &str) -> Result<Explanation> {
    let sys = ls("Summarize the following result for the user in at most three sentences in English. Use only what the result says; do not add new facts, numbers or names.", "次の判定結果を、利用者向けに 3 文以内の日本語で要約してください。結果に書かれていることだけを使い、新しい事実・数値・名前を加えないでください。");
    let text = llm.complete(&[("system".into(), sys.into()), ("user".into(), report.into())], None).code(Code::LlmError)?.trim().to_string();
    let rep = norm(report);
    let mut unsupported = vec![];
    let mut cur = String::new();
    for c in norm(&text).chars().chain(std::iter::once(' ')) {
        if c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-' | '?') {
            cur.push(c);
        } else if !cur.is_empty() {
            let t = cur.trim_matches(|c: char| c == '.' || c == '-').to_string();
            // in English, ordinary words are not names: check only tokens with a digit or _ ? . inside
            let named = crate::lang::is_ja() || t.chars().any(|c| c.is_ascii_digit() || matches!(c, '_' | '?' | '.'));
            if named && t.chars().any(|c| c.is_ascii_alphanumeric()) && !rep.contains(&t) && !unsupported.contains(&t) {
                unsupported.push(t);
            }
            cur.clear();
        }
    }
    Ok(Explanation { text, by: llm.id(), accepted: unsupported.is_empty(), unsupported })
}

/// The answers as name=value for the CLI answer parser.
pub fn answer_args(a: &[(String, Value)]) -> Vec<String> {
    a.iter()
        .map(|(k, v)| {
            let raw = match v {
                Value::Str(s) | Value::Date(s) => s.clone(),
                Value::Int(i) => i.to_string(),
                Value::Bool(b) => b.to_string(),
            };
            format!("{k}={raw}")
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grounding_helpers() {
        let t = norm("依頼 ＲＥＱ６：変更は　1,200 行");
        assert!(t.contains("req6"));
        assert!(numbers(&t).contains(&1200));
        assert!(grounded(&Value::Str("REQ6".into()), &t, &numbers(&t)));
        assert!(!grounded(&Value::Bool(true), &t, &numbers(&t)));
        let t = norm("product の req10 と 依頼req7、2026-05-01");
        assert!(!grounded(&Value::Str("prod".into()), &t, &numbers(&t)));
        assert!(!grounded(&Value::Str("req1".into()), &t, &numbers(&t)));
        assert!(grounded(&Value::Str("req10".into()), &t, &numbers(&t)));
        assert!(grounded(&Value::Str("req7".into()), &t, &numbers(&t)));
        assert!(grounded(&Value::Str("依頼".into()), &t, &numbers(&t)));
        assert!(!grounded(&Value::Date("2026-05-0".into()), &t, &numbers(&t)));
        assert_eq!(nearest("ops.alow", ["ops.allow".to_string(), "ops.deny".to_string()].iter())[0], "ops.allow");
    }
}

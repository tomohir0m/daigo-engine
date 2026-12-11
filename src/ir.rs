//! Daigo IR v1: canonical AST (JSON) shared by the text syntax and the kernel.

use serde::{Deserialize, Serialize};
use schemars::JsonSchema;

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Value {
    Int(i64),
    Str(String),
    Bool(bool),
    /// ISO date `YYYY-MM-DD`
    Date(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ArithOp {
    Add,
    Sub,
    Mul,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CmpOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

impl CmpOp {
    pub fn negate(self) -> CmpOp {
        match self {
            CmpOp::Eq => CmpOp::Ne,
            CmpOp::Ne => CmpOp::Eq,
            CmpOp::Lt => CmpOp::Ge,
            CmpOp::Le => CmpOp::Gt,
            CmpOp::Gt => CmpOp::Le,
            CmpOp::Ge => CmpOp::Lt,
        }
    }
    pub fn symbol(self) -> &'static str {
        match self {
            CmpOp::Eq => "==",
            CmpOp::Ne => "!=",
            CmpOp::Lt => "<",
            CmpOp::Le => "<=",
            CmpOp::Gt => ">",
            CmpOp::Ge => ">=",
        }
    }
}

impl ArithOp {
    pub fn symbol(self) -> &'static str {
        match self {
            ArithOp::Add => "+",
            ArithOp::Sub => "-",
            ArithOp::Mul => "*",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum Term {
    Var { name: String },
    Hole { name: String },
    Const { value: Value },
    Arith { op: ArithOp, l: Box<Term>, r: Box<Term> },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Atom {
    pub pred: String,
    pub args: Vec<Term>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum Lit {
    Atom { atom: Atom },
    Cmp { op: CmpOp, l: Term, r: Term },
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Source {
    pub source_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub license: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Validity {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
}

/// Provenance and time attached to facts, rules, constraints and assumptions.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Meta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub src: Option<Source>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub valid: Option<Validity>,
    /// Set by the store, never written in source text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retracted_at: Option<String>,
}

impl Meta {
    pub fn is_empty(&self) -> bool {
        self.src.is_none() && self.valid.is_none() && self.recorded_at.is_none() && self.retracted_at.is_none()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TypeKind {
    Bool,
    Str,
    Id,
    Date,
    Int {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        min: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max: Option<i64>,
    },
    Money {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        min: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max: Option<i64>,
    },
    Enum { values: Vec<String> },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TypeDecl {
    pub name: String,
    pub def: TypeKind,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Param {
    pub name: String,
    pub ty: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PredDecl {
    pub name: String,
    pub params: Vec<Param>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ExternalDecl {
    pub name: String,
    pub params: Vec<Param>,
    pub via: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Fact {
    pub atom: Atom,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authority: Option<String>,
    #[serde(default, skip_serializing_if = "Meta::is_empty")]
    pub meta: Meta,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Rule {
    pub id: String,
    #[serde(default)]
    pub sealed: bool,
    pub authority: String,
    #[serde(default)]
    pub priority: i64,
    pub head: Atom,
    #[serde(default)]
    pub when: Vec<Lit>,
    /// Each entry is one `unless` clause: the rule is blocked when the whole conjunction holds.
    #[serde(default)]
    pub unless: Vec<Vec<Lit>>,
    #[serde(default, skip_serializing_if = "Meta::is_empty")]
    pub meta: Meta,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum Check {
    Forbid { body: Vec<Lit> },
    Require {
        atom: Atom,
        #[serde(default)]
        for_each: Vec<Lit>,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Constraint {
    pub id: String,
    pub hard: bool,
    #[serde(default)]
    pub weight: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authority: Option<String>,
    #[serde(default)]
    pub priority: i64,
    pub check: Check,
    #[serde(default, skip_serializing_if = "Meta::is_empty")]
    pub meta: Meta,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Assume {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub atom: Atom,
    pub confirmed: bool,
    pub by: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Meta::is_empty")]
    pub meta: Meta,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct HoleDecl {
    pub name: String,
    pub ty: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask: Option<String>,
    #[serde(default = "one")]
    pub cost: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolver: Option<String>,
}

fn one() -> i64 {
    1
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Bridge {
    pub left: Atom,
    pub right: Atom,
}

/// State transition: when `pre` holds (and no `unless` clause does), remove `del` and add `add`.
/// Every variable of `add` / `del` must be a parameter; every parameter must appear in `pre`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Action {
    pub name: String,
    #[serde(default)]
    pub params: Vec<String>,
    #[serde(default)]
    pub cost: i64,
    /// authority of the facts the action adds (default team_rule): an action cannot assert
    /// something with more authority than it has, so it cannot override sealed rules
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authority: Option<String>,
    #[serde(default)]
    pub pre: Vec<Lit>,
    #[serde(default)]
    pub unless: Vec<Vec<Lit>>,
    #[serde(default)]
    pub add: Vec<Atom>,
    #[serde(default)]
    pub del: Vec<Atom>,
    #[serde(default, skip_serializing_if = "Meta::is_empty")]
    pub meta: Meta,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum QueryOp {
    Audit,
    Infer,
    Abduce,
    Diagnose,
    Plan,
    VerifyPlan,
}

impl QueryOp {
    pub fn name(self) -> &'static str {
        match self {
            QueryOp::Audit => "audit",
            QueryOp::Infer => "infer",
            QueryOp::Abduce => "abduce",
            QueryOp::Diagnose => "diagnose",
            QueryOp::Plan => "plan",
            QueryOp::VerifyPlan => "verify_plan",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Budget {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_nodes: Option<u64>,
    /// plan: longest action sequence to try
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_steps: Option<u64>,
}

impl Budget {
    pub fn is_empty(&self) -> bool {
        self.timeout_ms.is_none() && self.max_nodes.is_none() && self.max_steps.is_none()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AsOf {
    /// valid time (date)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub valid: Option<String>,
    /// transaction time (RFC 3339)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub known: Option<String>,
}

impl AsOf {
    pub fn is_empty(&self) -> bool {
        self.valid.is_none() && self.known.is_none()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Query {
    pub op: QueryOp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<Atom>,
    #[serde(default, skip_serializing_if = "AsOf::is_empty")]
    pub as_of: AsOf,
    #[serde(default, skip_serializing_if = "Budget::is_empty")]
    pub budget: Budget,
    /// verify_plan: the proposed action calls
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<Atom>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "item", rename_all = "snake_case")]
pub enum Item {
    Type(TypeDecl),
    Pred(PredDecl),
    External(ExternalDecl),
    Fact(Fact),
    Rule(Rule),
    Constraint(Constraint),
    Assume(Assume),
    Hole(HoleDecl),
    Bridge(Bridge),
    Action(Action),
    Query(Query),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Import {
    pub module: String,
    pub alias: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Module {
    /// IR format version (written by this engine: `IR_VERSION`)
    #[serde(default = "ir_version_1")]
    pub ir_version: u32,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default)]
    pub imports: Vec<Import>,
    #[serde(default)]
    pub exports: Vec<String>,
    /// Authority order, lowest first. Empty means the default order.
    #[serde(default)]
    pub authorities: Vec<String>,
    #[serde(default)]
    pub items: Vec<Item>,
}

pub const IR_VERSION: u32 = 1;

fn ir_version_1() -> u32 {
    1
}

impl Module {
    pub fn new(name: &str) -> Module {
        Module {
            ir_version: IR_VERSION,
            name: name.to_string(),
            version: None,
            imports: vec![],
            exports: vec![],
            authorities: vec![],
            items: vec![],
        }
    }
}

/// A whole knowledge base: modules sorted by name.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Program {
    pub modules: Vec<Module>,
}

impl Program {
    /// Refuses IR written by a newer engine.
    pub fn check_version(&self) -> anyhow::Result<()> {
        for m in &self.modules {
            if m.ir_version > IR_VERSION {
                return Err(crate::contract::coded(crate::contract::Code::UnsupportedVersion, l!("module {} uses IR version {} (this engine supports up to {})" / "モジュール {} の IR は版 {} です（このエンジンは {} まで）", m.name, m.ir_version, IR_VERSION)));
            }
        }
        Ok(())
    }

    pub fn normalize(&mut self) {
        self.modules.sort_by(|a, b| a.name.cmp(&b.name));
    }
}

pub fn term_vars(t: &Term, out: &mut Vec<String>) {
    match t {
        Term::Var { name } => {
            if !out.contains(name) {
                out.push(name.clone())
            }
        }
        Term::Arith { l, r, .. } => {
            term_vars(l, out);
            term_vars(r, out);
        }
        _ => {}
    }
}

pub fn lit_vars(l: &Lit, out: &mut Vec<String>) {
    match l {
        Lit::Atom { atom } => atom.args.iter().for_each(|t| term_vars(t, out)),
        Lit::Cmp { l, r, .. } => {
            term_vars(l, out);
            term_vars(r, out);
        }
    }
}

pub fn term_holes(t: &Term, out: &mut Vec<String>) {
    match t {
        Term::Hole { name } => {
            if !out.contains(name) {
                out.push(name.clone())
            }
        }
        Term::Arith { l, r, .. } => {
            term_holes(l, out);
            term_holes(r, out);
        }
        _ => {}
    }
}

pub fn lit_holes(l: &Lit, out: &mut Vec<String>) {
    match l {
        Lit::Atom { atom } => atom.args.iter().for_each(|t| term_holes(t, out)),
        Lit::Cmp { l, r, .. } => {
            term_holes(l, out);
            term_holes(r, out);
        }
    }
}

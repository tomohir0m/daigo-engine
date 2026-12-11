//! Public contract: versioned JSON envelopes, error codes and exit codes, and the JSON Schemas
//! published in `schemas/`. Anything here changes only with a version bump.

use schemars::{JsonSchema, Schema};
use serde::Serialize;
use serde_json::{json, Value as J};
use std::collections::BTreeMap;

/// Version of every `daigo.<name>/<n>` output schema.
pub const SCHEMA_VERSION: u32 = 1;

pub fn schema_id(name: &str) -> String {
    format!("daigo.{name}/{SCHEMA_VERSION}")
}

/// `{"schema", "op"?, "result"}`; receipts are added by the caller.
pub fn envelope(name: &str, op: Option<&str>, result: J) -> J {
    let mut j = json!({ "schema": schema_id(name), "result": result });
    if let Some(o) = op {
        j["op"] = json!(o);
    }
    j
}

// ------------------------------------------------------------------ exit and error codes

pub const EXIT_OK: i32 = 0;
/// logical NG: violation, verification failed, change found (only for commands that report a verdict)
pub const EXIT_NG: i32 = 1;
/// usage or input error
pub const EXIT_INPUT: i32 = 2;
/// runtime error: solver, LLM, store, I/O, internal
pub const EXIT_RUNTIME: i32 = 3;
/// undecided: needs confirmation or answers
pub const EXIT_UNDECIDED: i32 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Code {
    Usage,
    InvalidInput,
    SyntaxError,
    UnsupportedVersion,
    InvalidKb,
    InvalidGoal,
    InvalidAnswer,
    ExecDenied,
    SolverError,
    LlmError,
    ExternalError,
    StoreError,
    IoError,
    InternalError,
}

impl Code {
    pub fn exit(self) -> i32 {
        match self {
            Code::SolverError | Code::LlmError | Code::ExternalError | Code::StoreError | Code::IoError | Code::InternalError => EXIT_RUNTIME,
            _ => EXIT_INPUT,
        }
    }
}

/// An error with a code; its message is the whole chain it replaced.
#[derive(Debug)]
pub struct Coded {
    pub code: Code,
    pub message: String,
}

impl std::fmt::Display for Coded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Coded {}

/// `return Err(...)` with a code.
#[macro_export]
macro_rules! bail_code {
    ($c:expr, $en:literal / $ja:literal $(, $a:expr)* $(,)?) => {
        return Err($crate::contract::coded($c, $crate::l!($en / $ja $(, $a)*)))
    };
    ($c:expr, $($t:tt)*) => {
        return Err($crate::contract::coded($c, format!($($t)*)))
    };
}

/// An error with a code.
#[macro_export]
macro_rules! err_code {
    ($c:expr, $en:literal / $ja:literal $(, $a:expr)* $(,)?) => {
        $crate::contract::coded($c, $crate::l!($en / $ja $(, $a)*))
    };
    ($c:expr, $($t:tt)*) => {
        $crate::contract::coded($c, format!($($t)*))
    };
}

pub fn coded(code: Code, message: impl Into<String>) -> anyhow::Error {
    anyhow::Error::new(Coded { code, message: message.into() })
}

pub trait CodeExt<T> {
    /// Gives the error a code unless it already has a more specific one.
    fn code(self, code: Code) -> anyhow::Result<T>;
}

impl<T, E: Into<anyhow::Error>> CodeExt<T> for Result<T, E> {
    fn code(self, code: Code) -> anyhow::Result<T> {
        self.map_err(|e| {
            let e: anyhow::Error = e.into();
            if e.chain().any(|c| c.downcast_ref::<Coded>().is_some()) {
                e
            } else {
                coded(code, format!("{e:#}"))
            }
        })
    }
}

/// Keeps the code of `e` while adding a prefix to its message.
pub fn prefixed(e: anyhow::Error, prefix: &str) -> anyhow::Error {
    let (code, message) = classify(&e);
    coded(code, format!("{prefix}: {message}"))
}

/// The code of an error: an explicit one, else by the kind of the underlying error.
pub fn classify(e: &anyhow::Error) -> (Code, String) {
    for c in e.chain() {
        if let Some(x) = c.downcast_ref::<Coded>() {
            return (x.code, format!("{e:#}"));
        }
    }
    let code = if e.chain().any(|c| c.downcast_ref::<rusqlite::Error>().is_some()) {
        Code::StoreError
    } else if e.chain().any(|c| c.downcast_ref::<std::io::Error>().is_some()) {
        Code::IoError
    } else {
        // anything not classified where it arose is a defect, not the caller's mistake
        Code::InternalError
    };
    (code, format!("{e:#}"))
}

#[derive(Serialize, JsonSchema)]
pub struct ErrorBody {
    pub code: Code,
    /// human-readable (Japanese); not part of the contract
    pub message: String,
    pub exit_code: i32,
}

#[derive(Serialize, JsonSchema)]
pub struct ErrorEnvelope {
    pub schema: String,
    pub error: ErrorBody,
}

pub fn error_json(code: Code, message: &str) -> J {
    serde_json::to_value(ErrorEnvelope { schema: schema_id("error"), error: ErrorBody { code, message: message.to_string(), exit_code: code.exit() } }).unwrap_or(J::Null)
}

// ------------------------------------------------------------------ results of commands without a module of their own

#[derive(Serialize, JsonSchema)]
pub struct StoreWrite {
    pub module: String,
    pub added: usize,
    pub retracted: usize,
    pub kept: usize,
    /// recording time
    pub at: String,
    pub tx: i64,
}

#[derive(Serialize, JsonSchema)]
pub struct KeygenOut {
    pub secret_key_path: String,
    pub public_key_path: String,
    pub public_key: String,
}

// ------------------------------------------------------------------ schemas

#[derive(JsonSchema)]
#[allow(dead_code)]
struct Envelope<T> {
    schema: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    op: Option<String>,
    result: T,
    #[serde(skip_serializing_if = "Option::is_none")]
    receipt: Option<crate::receipt::Receipt>,
    #[serde(skip_serializing_if = "Option::is_none")]
    receipt_path: Option<String>,
}

#[derive(JsonSchema)]
#[allow(dead_code)]
struct RunResult {
    /// one envelope per query (infer, abduce, ...), in order
    results: Vec<J>,
}

const QUERY_OPS: [&str; 6] = ["infer", "abduce", "diagnose", "audit", "verify_plan", "plan"];

/// Pins `schema` (and `op` for query operations) to constants; other commands carry no `op`.
fn pin(s: Schema, name: &str) -> J {
    let mut j = s.as_value().clone();
    j["$id"] = json!(format!("{name}.schema.json"));
    if let Some(props) = j.get_mut("properties").and_then(|p| p.as_object_mut()) {
        props.insert("schema".into(), json!({ "const": schema_id(name) }));
        if QUERY_OPS.contains(&name) {
            props.insert("op".into(), json!({ "const": name }));
        } else {
            props.remove("op");
        }
    }
    if QUERY_OPS.contains(&name) {
        if let Some(r) = j.get_mut("required").and_then(|r| r.as_array_mut()) {
            r.push(json!("op"));
        }
    }
    j
}

/// Output schemas describe what the engine writes (fields left out when empty are optional).
fn output_schema<T: JsonSchema>() -> Schema {
    schemars::generate::SchemaSettings::default().for_serialize().into_generator().into_root_schema_for::<T>()
}

macro_rules! envelope_schema {
    ($m:ident, $name:expr, $t:ty) => {
        $m.insert($name.to_string(), pin(output_schema::<Envelope<$t>>(), $name));
    };
}

/// Every published schema, by file name without `.schema.json`.
pub fn schemas() -> BTreeMap<String, J> {
    let mut m = BTreeMap::new();
    envelope_schema!(m, "infer", crate::ops::InferOut);
    envelope_schema!(m, "abduce", crate::abduce::AbduceOut);
    envelope_schema!(m, "diagnose", crate::diagnose::DiagnoseOut);
    envelope_schema!(m, "audit", crate::audit::AuditOut);
    envelope_schema!(m, "verify_plan", crate::plan::VerifyOut);
    envelope_schema!(m, "plan", crate::plan::PlanOut);
    envelope_schema!(m, "diff", crate::diff::DiffOut);
    envelope_schema!(m, "replay", crate::receipt::ReplayOut);
    envelope_schema!(m, "run", RunResult);
    envelope_schema!(m, "store.log", Vec<crate::store::LogRow>);
    envelope_schema!(m, "store.load", Vec<StoreWrite>);
    envelope_schema!(m, "store.assert", StoreWrite);
    envelope_schema!(m, "store.retract", StoreWrite);
    envelope_schema!(m, "keygen", KeygenOut);
    envelope_schema!(m, "verdict", crate::verdict::VerdictOut);
    #[cfg(feature = "l3")]
    envelope_schema!(m, "ask", crate::gateway::AskOut);
    m.insert("error".into(), pin(output_schema::<ErrorEnvelope>(), "error"));
    for (name, s) in [("ir", schemars::schema_for!(crate::ir::Program)), ("receipt", schemars::schema_for!(crate::receipt::Receipt)), ("input", schemars::schema_for!(crate::input::Input))] {
        let mut j = s.as_value().clone();
        j["$id"] = json!(format!("{name}.schema.json"));
        m.insert(name.into(), j);
    }
    m
}

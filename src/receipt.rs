//! Running a query, Decision Receipts, signing and offline replay.

use crate::lang::{self, ls};
use crate::ext::FetchRecord;
use crate::ir::*;
use crate::kb::{resolve, Kb};
use crate::ops::Session;
use crate::util::{hash_json, now_rfc3339, sha256_hex};
use anyhow::Result;
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use schemars::JsonSchema;
use crate::contract::{coded, Code, CodeExt};

pub const ENGINE_VERSION: &str = concat!("daigo-", env!("CARGO_PKG_VERSION"));

pub fn execute(s: &Session, prog: &Program, op: QueryOp, target: Option<&Atom>, steps: &[Atom]) -> Result<serde_json::Value> {
    Ok(match op {
        QueryOp::Audit => serde_json::to_value(crate::audit::audit(s, prog)?)?,
        QueryOp::Infer => serde_json::to_value(crate::ops::infer(s, target.ok_or_else(|| err_code!(Code::InvalidGoal, "infer needs a goal" / "infer にはゴールが必要です"))?)?)?,
        QueryOp::Abduce => serde_json::to_value(crate::abduce::abduce(s, target.ok_or_else(|| err_code!(Code::InvalidGoal, "abduce needs a goal" / "abduce にはゴールが必要です"))?)?)?,
        QueryOp::Diagnose => serde_json::to_value(crate::diagnose::diagnose(s, target)?)?,
        QueryOp::VerifyPlan => {
            if steps.is_empty() {
                bail_code!(Code::InvalidGoal, "verify_plan needs steps (a sequence of actions)" / "verify_plan には手順（行動の列）が必要です");
            }
            serde_json::to_value(crate::plan::verify_plan(s, steps, target)?)?
        }
        QueryOp::Plan => serde_json::to_value(crate::plan::plan(s, target.ok_or_else(|| err_code!(Code::InvalidGoal, "plan needs a goal" / "plan にはゴールが必要です"))?, s.budget.max_steps.unwrap_or(6) as usize)?)?,
    })
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, JsonSchema)]
pub struct QueryRecord {
    pub op: QueryOp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<Atom>,
    pub valid_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub known_at: Option<String>,
    #[serde(default, skip_serializing_if = "Budget::is_empty")]
    pub budget: Budget,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<Atom>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, JsonSchema)]
pub struct ResultSummary {
    pub status: String,
    pub decision: String,
    pub depends_on_unconfirmed_assumptions: bool,
}

pub const RECEIPT_VERSION: u32 = 1;

fn receipt_version_1() -> u32 {
    1
}

#[derive(Serialize, Deserialize, Clone, Debug, JsonSchema)]
pub struct Receipt {
    /// Receipt format version (`RECEIPT_VERSION`)
    #[serde(default = "receipt_version_1")]
    pub receipt_version: u32,
    pub receipt_id: String,
    pub engine_version: String,
    pub solver_versions: BTreeMap<String, String>,
    pub snapshot_hash: String,
    pub query: QueryRecord,
    pub query_ir_hash: String,
    pub answers: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub resolved_holes: BTreeMap<String, Value>,
    pub external_fetches: Vec<FetchRecord>,
    pub result: ResultSummary,
    pub result_hash: String,
    pub proof_tree_hash: String,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
}

fn collect_proofs(v: &serde_json::Value, out: &mut Vec<serde_json::Value>) {
    match v {
        serde_json::Value::Object(m) => {
            for (k, x) in m {
                if k == "proof" || k == "blockers" {
                    out.push(x.clone());
                } else {
                    collect_proofs(x, out);
                }
            }
        }
        serde_json::Value::Array(a) => a.iter().for_each(|x| collect_proofs(x, out)),
        _ => {}
    }
}

fn any_true(v: &serde_json::Value, key: &str) -> bool {
    match v {
        serde_json::Value::Object(m) => m.iter().any(|(k, x)| (k == key && x == &serde_json::Value::Bool(true)) || any_true(x, key)),
        serde_json::Value::Array(a) => a.iter().any(|x| any_true(x, key)),
        _ => false,
    }
}

pub fn summary(op: QueryOp, r: &serde_json::Value) -> ResultSummary {
    let s = |k: &str| r.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
    let decision = match op {
        QueryOp::Infer => s("holds"),
        QueryOp::Abduce => {
            if r.get("determined") == Some(&serde_json::Value::Bool(true)) {
                match r.pointer("/outcome/goal_holds") {
                    Some(serde_json::Value::Bool(true)) => "holds".into(),
                    _ => "does_not_hold".into(),
                }
            } else {
                "needs_answers".into()
            }
        }
        QueryOp::Diagnose => {
            if r.get("consistent") == Some(&serde_json::Value::Bool(true)) {
                "consistent".into()
            } else {
                "inconsistent".into()
            }
        }
        QueryOp::Audit => {
            if r.get("ok") == Some(&serde_json::Value::Bool(true)) {
                "ok".into()
            } else {
                "errors".into()
            }
        }
        QueryOp::VerifyPlan => s("verdict"),
        QueryOp::Plan => {
            if r.get("found") == Some(&serde_json::Value::Bool(true)) {
                "found".into()
            } else {
                "not_found".into()
            }
        }
    };
    ResultSummary { status: s("status"), decision, depends_on_unconfirmed_assumptions: any_true(r, "requires_confirmation") }
}

pub fn proof_hash(r: &serde_json::Value) -> String {
    let mut v = vec![];
    collect_proofs(r, &mut v);
    hash_json(&v)
}

fn body_bytes(r: &Receipt) -> Vec<u8> {
    let mut c = r.clone();
    c.signature = None;
    c.public_key = None;
    serde_json::to_vec(&c).expect("serializable")
}

pub fn load_key(path: &Path) -> Result<SigningKey> {
    let hexs = std::fs::read_to_string(path).map_err(|e| err_code!(Code::InvalidInput, "cannot read key {}: {e}" / "鍵 {} を読めません: {e}", path.display()))?;
    let bytes = hex::decode(hexs.trim()).map_err(|_| err_code!(Code::InvalidInput, "the key is not valid hex" / "鍵の形式が違います"))?;
    let arr: [u8; 32] = bytes.try_into().map_err(|_| err_code!(Code::InvalidInput, "the key has the wrong length" / "鍵の長さが違います"))?;
    Ok(SigningKey::from_bytes(&arr))
}

/// Writes the secret key to `path` and the public key to `path.pub`.
pub fn keygen(path: &Path) -> Result<(String, PathBuf)> {
    let key = SigningKey::generate(&mut rand::rngs::OsRng);
    write_secret(path, hex::encode(key.to_bytes()).as_bytes())?;
    let pk = hex::encode(key.verifying_key().to_bytes());
    let mut pub_path = path.as_os_str().to_owned();
    pub_path.push(".pub");
    let pub_path = PathBuf::from(pub_path);
    std::fs::write(&pub_path, &pk)?;
    Ok((pk, pub_path))
}

/// Writes a file readable and writable by the owner only (0600 on Unix), also when it already exists.
fn write_secret(path: &Path, data: &[u8]) -> Result<()> {
    use std::io::Write;
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    let mut f = o.open(path)?;
    #[cfg(unix)]
    f.set_permissions(<std::fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o600))?;
    f.write_all(data)?;
    Ok(())
}

/// A trusted public key: hex, or a file holding hex.
pub fn parse_pubkey(s: &str) -> Result<VerifyingKey> {
    let text = if Path::new(s).is_file() { std::fs::read_to_string(s)? } else { s.to_string() };
    let b: [u8; 32] = hex::decode(text.trim()).map_err(|_| err_code!(Code::InvalidInput, "public key {s} is not valid hex" / "公開鍵 {s} の形式が違います"))?.try_into().map_err(|_| err_code!(Code::InvalidInput, "public key {s} has the wrong length" / "公開鍵 {s} の長さが違います"))?;
    Ok(VerifyingKey::from_bytes(&b)?)
}

pub struct Trust {
    /// accept only signatures by these keys
    pub keys: Vec<VerifyingKey>,
    pub require_signed: bool,
}

pub struct StateDir {
    pub root: PathBuf,
}

impl StateDir {
    pub fn snapshot_path(&self, hash: &str) -> PathBuf {
        self.root.join("snapshots").join(format!("{}.json", hash.trim_start_matches("sha256:")))
    }
    fn check_hash(hash: &str) -> Result<()> {
        let h = hash.strip_prefix("sha256:").unwrap_or("");
        if h.len() != 64 || !h.bytes().all(|b| b.is_ascii_hexdigit()) {
            bail_code!(Code::InvalidInput, "malformed snapshot hash: {hash}" / "スナップショットのハッシュの形式が違います: {hash}");
        }
        Ok(())
    }
    pub fn save_snapshot(&self, prog: &Program) -> Result<String> {
        let h = hash_json(prog);
        let p = self.snapshot_path(&h);
        if !p.exists() {
            std::fs::create_dir_all(p.parent().unwrap())?;
            std::fs::write(&p, serde_json::to_vec(prog)?)?;
        }
        Ok(h)
    }
    pub fn load_snapshot(&self, hash: &str) -> Result<Program> {
        Self::check_hash(hash)?;
        let p = self.snapshot_path(hash);
        let bytes = std::fs::read(&p).map_err(|e| err_code!(Code::InvalidInput, "cannot read snapshot {}: {e}" / "スナップショット {} を読めません: {e}", p.display()))?;
        let prog: Program = serde_json::from_slice(&bytes).code(Code::InvalidInput)?;
        prog.check_version()?;
        if hash_json(&prog) != hash {
            bail_code!(Code::InvalidInput, "snapshot hash mismatch (possible tampering)" / "スナップショットのハッシュが一致しません（改ざんの可能性）");
        }
        Ok(prog)
    }
    pub fn save_receipt(&self, r: &Receipt) -> Result<PathBuf> {
        let dir = self.root.join("receipts");
        std::fs::create_dir_all(&dir)?;
        let p = dir.join(format!("{}.json", r.receipt_id));
        std::fs::write(&p, serde_json::to_string_pretty(r)?)?;
        Ok(p)
    }
}

#[allow(clippy::too_many_arguments)]
pub fn make_receipt(state: &StateDir, prog: &Program, s: &Session, q: QueryRecord, result: &serde_json::Value, key: Option<&SigningKey>) -> Result<Receipt> {
    let snapshot_hash = state.save_snapshot(prog)?;
    let mut solvers = BTreeMap::new();
    solvers.insert("datalog".to_string(), ENGINE_VERSION.to_string());
    if let Some(v) = crate::asp::clingo_version() {
        solvers.insert("asp".into(), v);
    }
    if let Some(v) = crate::smt::z3_version() {
        solvers.insert("smt".into(), v);
    }
    let fetches = s.ext.fetches();
    let result_hash = hash_json(result);
    let query_ir_hash = hash_json(&q);
    let id_src = format!("{snapshot_hash}|{query_ir_hash}|{}|{}|{result_hash}", hash_json(&s.answers), hash_json(&fetches));
    let mut r = Receipt {
        receipt_version: RECEIPT_VERSION,
        receipt_id: format!("rcpt_{}", &sha256_hex(id_src.as_bytes())[..24]),
        engine_version: ENGINE_VERSION.into(),
        solver_versions: solvers,
        snapshot_hash,
        query: q.clone(),
        query_ir_hash,
        answers: s.answers.clone(),
        resolved_holes: s.resolved.lock().unwrap().clone(),
        external_fetches: fetches,
        result: summary(q.op, result),
        result_hash,
        proof_tree_hash: proof_hash(result),
        created_at: now_rfc3339(),
        public_key: None,
        signature: None,
    };
    if let Some(k) = key {
        let sig = k.sign(&body_bytes(&r));
        r.public_key = Some(hex::encode(k.verifying_key().to_bytes()));
        r.signature = Some(format!("ed25519:{}", hex::encode(sig.to_bytes())));
    }
    Ok(r)
}

#[derive(Serialize, JsonSchema)]
pub struct ReplayOut {
    pub receipt_id: String,
    pub snapshot_ok: bool,
    /// valid: by a trusted key / untrusted: consistent, but the key is only the receipt's own /
    /// invalid / unsigned
    pub signature: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub result_match: bool,
    pub proof_match: bool,
    pub ok: bool,
    pub result: ResultSummary,
}

fn check_signature(r: &Receipt, trust: &Trust) -> String {
    let (Some(sig), Some(pk)) = (&r.signature, &r.public_key) else { return "unsigned".into() };
    let parsed = (|| -> Option<(VerifyingKey, Signature)> {
        let pkb: [u8; 32] = hex::decode(pk).ok()?.try_into().ok()?;
        let sb: [u8; 64] = hex::decode(sig.trim_start_matches("ed25519:")).ok()?.try_into().ok()?;
        Some((VerifyingKey::from_bytes(&pkb).ok()?, Signature::from_bytes(&sb)))
    })();
    let Some((vk, sig)) = parsed else { return "invalid".into() };
    if vk.verify_strict(&body_bytes(r), &sig).is_err() {
        return "invalid".into();
    }
    // the embedded key proves nothing by itself: anyone can re-sign with their own key
    if trust.keys.iter().any(|k| k.as_bytes() == vk.as_bytes()) {
        "valid".into()
    } else {
        "untrusted".into()
    }
}

pub fn replay(state: &StateDir, path: &Path, trust: &Trust) -> Result<(ReplayOut, serde_json::Value)> {
    let r: Receipt = serde_json::from_slice(&std::fs::read(path).map_err(|e| tanyhow!("cannot read {}: {e}" / "{} を読めません: {e}", path.display()))?).code(Code::InvalidInput)?;
    if r.receipt_version > RECEIPT_VERSION {
        return Err(coded(Code::UnsupportedVersion, l!("receipt format version {} (this engine supports up to {})" / "Receipt の形式は版 {} です（このエンジンは {} まで）", r.receipt_version, RECEIPT_VERSION)));
    }
    let signature = check_signature(&r, trust);
    let reason = match signature.as_str() {
        "invalid" => Some(ls("the signature does not match the content", "署名が内容と一致しません").to_string()),
        "untrusted" if !trust.keys.is_empty() => Some(ls("not signed by a trusted public key", "信頼済みの公開鍵による署名ではありません").to_string()),
        "unsigned" if trust.require_signed || !trust.keys.is_empty() => Some(ls("not signed", "署名がありません").to_string()),
        _ => None,
    };
    let prog = state.load_snapshot(&r.snapshot_hash)?;
    let kb: Kb = resolve(&prog).code(Code::InvalidKb)?;
    let run = || -> Result<(serde_json::Value, bool, bool)> {
        let mut s = Session::new(&kb, r.answers.clone(), Some(&r.query.valid_at), Some(r.external_fetches.clone()), r.query.budget.clone())?;
        s.frozen_resolved = Some(r.resolved_holes.clone());
        let result = execute(&s, &prog, r.query.op, r.query.target.as_ref(), &r.query.steps)?;
        let (rm, pm) = (hash_json(&result) == r.result_hash, proof_hash(&result) == r.proof_tree_hash);
        Ok((result, rm, pm))
    };
    // the result holds human-facing text: a receipt issued in another language matches there
    let mut first = run()?;
    if !(first.1 && first.2) {
        for l in lang::ALL.into_iter().filter(|l| *l != lang::get()) {
            let (_, rm, pm) = lang::with(l, run)?;
            if rm && pm {
                (first.1, first.2) = (true, true);
                break;
            }
        }
    }
    let (result, result_match, proof_match) = first;
    let out = ReplayOut {
        receipt_id: r.receipt_id.clone(),
        snapshot_ok: true,
        ok: result_match && proof_match && reason.is_none(),
        signature,
        signer: r.public_key.clone(),
        reason,
        result_match,
        proof_match,
        result: summary(r.query.op, &result),
    };
    Ok((out, result))
}

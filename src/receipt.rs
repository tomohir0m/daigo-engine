//! Running a query, Decision Receipts, signing and offline replay.

use crate::ext::FetchRecord;
use crate::ir::*;
use crate::kb::{resolve, Kb};
use crate::ops::Session;
use crate::util::{hash_json, now_rfc3339, sha256_hex};
use anyhow::{anyhow, bail, Result};
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const ENGINE_VERSION: &str = concat!("daigo-", env!("CARGO_PKG_VERSION"));

pub fn execute(s: &Session, prog: &Program, op: QueryOp, target: Option<&Atom>) -> Result<serde_json::Value> {
    Ok(match op {
        QueryOp::Audit => serde_json::to_value(crate::audit::audit(s, prog)?)?,
        QueryOp::Infer => serde_json::to_value(crate::ops::infer(s, target.ok_or_else(|| anyhow!("infer にはゴールが必要です"))?)?)?,
        QueryOp::Abduce => serde_json::to_value(crate::abduce::abduce(s, target.ok_or_else(|| anyhow!("abduce にはゴールが必要です"))?)?)?,
        QueryOp::Diagnose => serde_json::to_value(crate::diagnose::diagnose(s, target)?)?,
    })
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct QueryRecord {
    pub op: QueryOp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<Atom>,
    pub valid_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub known_at: Option<String>,
    #[serde(default, skip_serializing_if = "Budget::is_empty")]
    pub budget: Budget,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ResultSummary {
    pub status: String,
    pub decision: String,
    pub depends_on_unconfirmed_assumptions: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Receipt {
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
    let hexs = std::fs::read_to_string(path).map_err(|e| anyhow!("鍵 {} を読めません: {e}", path.display()))?;
    let bytes = hex::decode(hexs.trim()).map_err(|_| anyhow!("鍵の形式が違います"))?;
    let arr: [u8; 32] = bytes.try_into().map_err(|_| anyhow!("鍵の長さが違います"))?;
    Ok(SigningKey::from_bytes(&arr))
}

pub fn keygen(path: &Path) -> Result<String> {
    let key = SigningKey::generate(&mut rand::rngs::OsRng);
    std::fs::write(path, hex::encode(key.to_bytes()))?;
    Ok(hex::encode(key.verifying_key().to_bytes()))
}

pub struct StateDir {
    pub root: PathBuf,
}

impl StateDir {
    pub fn snapshot_path(&self, hash: &str) -> PathBuf {
        self.root.join("snapshots").join(format!("{}.json", hash.trim_start_matches("sha256:")))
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
        let p = self.snapshot_path(hash);
        let bytes = std::fs::read(&p).map_err(|e| anyhow!("スナップショット {} を読めません: {e}", p.display()))?;
        let prog: Program = serde_json::from_slice(&bytes)?;
        if hash_json(&prog) != hash {
            bail!("スナップショットのハッシュが一致しません（改ざんの可能性）");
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

#[derive(Serialize)]
pub struct ReplayOut {
    pub receipt_id: String,
    pub snapshot_ok: bool,
    pub signature: String,
    pub result_match: bool,
    pub proof_match: bool,
    pub ok: bool,
    pub result: ResultSummary,
}

pub fn replay(state: &StateDir, path: &Path) -> Result<(ReplayOut, serde_json::Value)> {
    let r: Receipt = serde_json::from_slice(&std::fs::read(path).map_err(|e| anyhow!("{} を読めません: {e}", path.display()))?)?;
    let signature = match (&r.signature, &r.public_key) {
        (Some(sig), Some(pk)) => {
            let pkb: [u8; 32] = hex::decode(pk)?.try_into().map_err(|_| anyhow!("公開鍵の長さが違います"))?;
            let vk = VerifyingKey::from_bytes(&pkb)?;
            let sb: [u8; 64] = hex::decode(sig.trim_start_matches("ed25519:"))?.try_into().map_err(|_| anyhow!("署名の長さが違います"))?;
            match vk.verify(&body_bytes(&r), &Signature::from_bytes(&sb)) {
                Ok(_) => "valid".to_string(),
                Err(_) => "invalid".to_string(),
            }
        }
        _ => "unsigned".to_string(),
    };
    let prog = state.load_snapshot(&r.snapshot_hash)?;
    let kb: Kb = resolve(&prog)?;
    let mut s = Session::new(&kb, r.answers.clone(), Some(&r.query.valid_at), Some(r.external_fetches.clone()), r.query.budget.clone())?;
    s.frozen_resolved = Some(r.resolved_holes.clone());
    let result = execute(&s, &prog, r.query.op, r.query.target.as_ref())?;
    let result_match = hash_json(&result) == r.result_hash;
    let proof_match = proof_hash(&result) == r.proof_tree_hash;
    let out = ReplayOut {
        receipt_id: r.receipt_id.clone(),
        snapshot_ok: true,
        ok: result_match && proof_match && signature != "invalid",
        signature,
        result_match,
        proof_match,
        result: summary(r.query.op, &result),
    };
    Ok((out, result))
}

//! Verdicts for guards: allow, deny or needs_confirmation from an infer or verify_plan result.

use crate::lang::ls;
use crate::contract::{EXIT_NG, EXIT_OK, EXIT_UNDECIDED};
use crate::ir::QueryOp;
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::Value as J;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Allow,
    Deny,
    NeedsConfirmation,
}

impl Decision {
    pub fn exit(self) -> i32 {
        match self {
            Decision::Allow => EXIT_OK,
            Decision::Deny => EXIT_NG,
            Decision::NeedsConfirmation => EXIT_UNDECIDED,
        }
    }
}

#[derive(Serialize, JsonSchema)]
pub struct VerdictOut {
    pub verdict: Decision,
    /// infer or verify_plan
    pub op: String,
    /// Why, in Japanese (display only, not part of the contract).
    pub reason: String,
    /// The goal of infer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub goal: Option<String>,
    /// verify_plan: the 1-based step that failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failed_at: Option<usize>,
    /// Constraints the steps newly violate (verify_plan).
    pub violations: Vec<String>,
    /// needs_confirmation only: holes still unanswered (`abduce` gives the fewest questions to ask).
    pub unanswered_holes: Vec<String>,
    /// The result depends on unconfirmed assumptions.
    pub requires_confirmation: bool,
    /// The search stopped at a budget limit.
    pub partial: bool,
}

fn strs(j: &J, k: &str) -> Vec<String> {
    j.get(k).and_then(|x| x.as_array()).map(|a| a.iter().filter_map(|s| s.as_str().map(String::from)).collect()).unwrap_or_default()
}

/// The verdict for an infer or verify_plan result; none for the other operations.
/// A result cut short by the budget never allows or denies.
pub fn verdict(op: QueryOp, r: &J) -> Option<VerdictOut> {
    let partial = r.get("status").and_then(|s| s.as_str()) == Some("partial");
    let holes = strs(r, "unanswered_holes");
    let (mut d, mut reason, goal, failed_at, violations, rc) = match op {
        QueryOp::Infer => {
            let goal = r.get("goal").and_then(|g| g.as_str()).unwrap_or("").to_string();
            let rows = r.get("rows").and_then(|x| x.as_array()).cloned().unwrap_or_default();
            let firm = rows.iter().any(|x| x["truth"] == "true" && x["requires_confirmation"] != J::Bool(true));
            let rc = rows.iter().any(|x| x["requires_confirmation"] == J::Bool(true));
            let (d, why) = match r.get("holds").and_then(|h| h.as_str()) {
                Some("true") if firm => (Decision::Allow, l!("{goal} holds" / "{goal} が成り立ちます")),
                Some("true") => (Decision::NeedsConfirmation, l!("{goal} holds only by unconfirmed assumptions" / "{goal} は未確認の仮定に依存して成り立ちます")),
                Some("false") => (Decision::Deny, l!("{goal} does not hold" / "{goal} は成り立ちません")),
                _ => (Decision::NeedsConfirmation, l!("{goal} depends on unanswered holes" / "{goal} は未回答の hole しだいです")),
            };
            (d, why, Some(goal), None, vec![], rc)
        }
        QueryOp::VerifyPlan => {
            let mut viol: Vec<String> = vec![];
            for st in r.get("steps").and_then(|x| x.as_array()).into_iter().flatten() {
                for v in st.get("new_violations").and_then(|x| x.as_array()).into_iter().flatten() {
                    if let Some(c) = v.get("constraint").and_then(|c| c.as_str()) {
                        if !viol.iter().any(|x| x == c) {
                            viol.push(c.to_string());
                        }
                    }
                }
            }
            let rc = r.get("requires_confirmation") == Some(&J::Bool(true));
            let failed = r.get("failed_at").and_then(|x| x.as_u64()).map(|x| x as usize);
            let why = r.get("reason").and_then(|x| x.as_str()).map(String::from);
            let (d, why) = match r.get("verdict").and_then(|v| v.as_str()) {
                Some("ng") => (Decision::Deny, why.unwrap_or_else(|| ls("a step fails", "手順が通りません").into())),
                Some("ok") if rc => (Decision::NeedsConfirmation, ls("all steps pass, but they depend on unconfirmed assumptions", "手順は通りますが、未確認の仮定に依存します").into()),
                Some("ok") => (Decision::Allow, ls("all steps pass", "すべての手順が通ります").into()),
                _ => (Decision::NeedsConfirmation, why.unwrap_or_else(|| ls("depends on unanswered holes", "未回答の hole しだいです").into())),
            };
            (d, why, None, failed, viol, rc)
        }
        _ => return None,
    };
    if partial && d != Decision::NeedsConfirmation {
        d = Decision::NeedsConfirmation;
        reason = l!("undecided: the search stopped at the budget limit ({reason})" / "予算の上限で探索を打ち切ったため確定できません（{reason}）");
    }
    let unanswered_holes = if d == Decision::NeedsConfirmation { holes } else { vec![] };
    Some(VerdictOut { verdict: d, op: op.name().to_string(), reason, goal, failed_at, violations, unanswered_holes, requires_confirmation: rc, partial })
}

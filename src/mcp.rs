//! MCP server (JSON-RPC 2.0 over stdio, one message per line). Read-only: the tools query the
//! knowledge base and verify proposals; nothing here changes facts, rules or the store.
//! The knowledge base is loaded again for every call, so edits to the files take effect at once.

use daigo_engine::lang::ls;
use daigo_engine::l;
use crate::ir::*;
use crate::{report_text, run_query, syntax, Common};
use anyhow::Result;
use crate::contract::{Code, CodeExt};
use daigo_engine::err_code;
use serde_json::{json, Value as J};
use std::io::{BufRead, Write};

const PROTOCOL_VERSIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];

fn answers_schema() -> J {
    json!({
        "type": "object",
        "description": ls("answers to holes, e.g. {\"has_incident\": true, \"change_rows\": 50}; names without ?", "hole への回答 {\"has_incident\": true, \"change_rows\": 50}。名前は ? を付けずに書く"),
        "additionalProperties": { "type": ["string", "number", "boolean"] }
    })
}

fn input_schema() -> J {
    let atom = json!({
        "type": "object",
        "properties": {
            "pred": { "type": "string", "description": ls("a base predicate (not derived by rules, not external)", "基本の述語（ルールで導かれる述語や外部データの述語は不可）") },
            "args": { "type": "array", "items": { "type": ["string", "integer", "boolean"] } },
            "location": { "type": "string", "description": ls("where it came from (recorded in proof trees)", "出どころ（証明木に記録）") },
            "reason": { "type": "string", "description": ls("why it is assumed (assumptions only)", "仮定の理由（assumptions のみ）") }
        },
        "required": ["pred", "args"],
        "additionalProperties": false
    });
    json!({
        "type": "object",
        "description": ls("facts, assumptions and answers for this call only (same shape as the CLI's --input-json, schemas/input.schema.json)", "この呼び出しだけに使う事実・仮定・回答（CLI の --input-json と同じ形、schemas/input.schema.json）"),
        "properties": {
            "facts": { "type": "array", "items": atom.clone() },
            "assumptions": { "type": "array", "items": atom, "description": ls("unconfirmed assumptions; conclusions that depend on them need confirmation", "未確認の仮定。これに依存する結論は要確認になる") },
            "answers": answers_schema(),
            "source": { "type": "string" }
        },
        "additionalProperties": false
    })
}

fn verdict_schema() -> J {
    json!({ "type": "boolean", "description": ls("if true, return only allow / deny / needs_confirmation (structuredContent is daigo.verdict/1)", "true なら allow / deny / needs_confirmation だけを返す（structuredContent は daigo.verdict/1）") })
}

fn common_props() -> serde_json::Map<String, J> {
    let mut m = serde_json::Map::new();
    m.insert("answers".into(), answers_schema());
    m.insert("input".into(), input_schema());
    m.insert("valid_at".into(), json!({ "type": "string", "description": ls("valid-at date YYYY-MM-DD (default: the server's)", "有効時点 YYYY-MM-DD（省略時はサーバーの既定）") }));
    m
}

fn tool(name: &str, description: &str, props: &[(&str, J)], required: &[&str]) -> J {
    let mut p = common_props();
    for (k, v) in props {
        p.insert(k.to_string(), v.clone());
    }
    json!({ "name": name, "description": description, "inputSchema": { "type": "object", "properties": p, "required": required } })
}

fn tools() -> J {
    let goal = json!({ "type": "string", "description": ls("goal, e.g. allow(\"req4\") or allow(R)", "ゴールの述語 例 allow(\"req4\")、allow(R)") });
    json!([
        tool("describe", ls("Returns the knowledge base vocabulary: predicates, actions and their parameters, holes (questions), constraints. Call this first.", "知識ベースの語彙を返す: 述語、行動（action）と引数、hole（質問）、制約。最初に呼ぶ"), &[], &[]),
        tool("infer", ls("Returns whether the goal holds, with proof trees (holds / does not hold / depends on answers).", "ゴールが成り立つかを証明木つきで返す（成り立つ／成り立たない／回答しだい）"), &[("goal", goal.clone()), ("verdict", verdict_schema())], &["goal"]),
        tool("abduce", ls("Returns the missing information (holes) needed to decide the goal, with the order to ask and the branches.", "ゴールを決めるのに足りない情報（hole）を、聞く順番と分岐つきで返す"), &[("goal", goal.clone())], &["goal"]),
        tool("diagnose", ls("Returns the causes of constraint violations (minimal unsatisfiable subsets), minimal repairs, and why a goal does not hold.", "制約違反の原因（最小矛盾集合）と最小の修正案、ゴールが成り立たない理由を返す"), &[("goal", goal.clone())], &[]),
        tool("audit", ls("Audits the whole knowledge base (types, contradictions, overrides of sealed rules, unconfirmed assumptions and more).", "知識ベース全体の監査（型、矛盾、sealed の上書き、未確認の仮定など）"), &[], &[]),
        tool(
            "verify_plan",
            ls("Checks a sequence of actions step by step before it runs: each step's preconditions, new violations of hard constraints, and the final goal. Returns ok / ng / unknown with counterexamples (proof trees).", "実行しようとしている行動列を、実行前に手順ごとに検証する。各手順の前提、絶対制約への新たな違反、最後のゴールを調べ、ok / ng / unknown と反例（証明木）を返す"),
            &[
                ("steps", json!({ "type": "array", "items": { "type": "string" }, "description": ls("actions, e.g. [\"deploy(\\\"svc1\\\", \\\"prod\\\")\"]", "行動の列 例 [\"deploy(\\\"svc1\\\", \\\"prod\\\")\"]") })),
                ("goal", json!({ "type": "string", "description": ls("goal that must hold at the end (optional)", "最後に成り立つべきゴール（省略可）") })),
                ("verdict", verdict_schema()),
            ],
            &["steps"],
        ),
        tool(
            "plan",
            ls("Finds the lowest-cost sequence of actions that reaches the goal without violating hard constraints.", "絶対制約に違反せずにゴールへ届く、最小コストの行動列を探す"),
            &[("goal", goal), ("max_steps", json!({ "type": "integer", "minimum": 1, "maximum": 20, "description": ls("maximum number of actions (default 6)", "行動列の長さの上限（既定 6）") }))],
            &["goal"],
        ),
    ])
}

fn describe(c: &Common) -> Result<J> {
    let (prog, _) = crate::program_for(c)?;
    let kb = crate::resolve(&prog)?;
    let preds: Vec<J> = kb
        .sigs
        .iter()
        .map(|(n, s)| json!({ "pred": n, "params": s.params.iter().map(|p| format!("{}: {}", p.0, p.1)).collect::<Vec<_>>(), "external": kb.externals.contains_key(n) }))
        .collect();
    let derived: Vec<String> = kb.defined_preds().into_iter().filter(|p| kb.rules.iter().any(|r| &r.rule.head.pred == p)).collect();
    let actions: Vec<J> = kb
        .actions
        .iter()
        .map(|a| {
            json!({
                "action": a.id,
                "params": a.a.params,
                "cost": a.a.cost,
                "pre": a.a.pre.iter().map(syntax::lit_text).collect::<Vec<_>>(),
                "unless": a.a.unless.iter().map(|u| u.iter().map(syntax::lit_text).collect::<Vec<_>>().join(", ")).collect::<Vec<_>>(),
                "add": a.a.add.iter().map(syntax::atom_text).collect::<Vec<_>>(),
                "del": a.a.del.iter().map(syntax::atom_text).collect::<Vec<_>>(),
            })
        })
        .collect();
    let holes: Vec<J> = kb.holes.values().map(|h| json!({ "hole": h.decl.name, "type": h.decl.ty, "ask": h.decl.ask, "cost": h.decl.cost })).collect();
    let constraints: Vec<J> = kb.constraints.iter().map(|k| json!({ "constraint": k.id, "hard": k.c.hard, "authority": kb.level_name(k.level) })).collect();
    Ok(json!({ "modules": kb.modules, "declared_preds": preds, "derived_preds": derived, "actions": actions, "holes": holes, "constraints": constraints }))
}

fn arg_str(args: &J, k: &str) -> Option<String> {
    args.get(k).and_then(|v| v.as_str()).map(String::from)
}

fn call_tool(base: &Common, name: &str, args: &J) -> Result<(String, J)> {
    let mut c = base.clone();
    if let Some(i) = args.get("input") {
        c.input_doc = Some(std::sync::Arc::new(daigo_engine::input::parse(&i.to_string())?));
    }
    if name == "describe" {
        let d = describe(&c)?;
        return Ok((serde_json::to_string_pretty(&d)?, d));
    }
    let op = match name {
        "infer" => QueryOp::Infer,
        "abduce" => QueryOp::Abduce,
        "diagnose" => QueryOp::Diagnose,
        "audit" => QueryOp::Audit,
        "verify_plan" => QueryOp::VerifyPlan,
        "plan" => QueryOp::Plan,
        other => return Err(err_code!(Code::InvalidInput, "unknown tool {other}" / "知らないツール {other}")),
    };
    c.json = false;
    if let Some(v) = arg_str(args, "valid_at") {
        c.valid_at = Some(v);
    }
    if let Some(obj) = args.get("answers").and_then(|a| a.as_object()) {
        for (k, v) in obj {
            let raw = match v {
                J::String(s) => s.clone(),
                other => other.to_string(),
            };
            c.answers.push(format!("{}={raw}", k.trim_start_matches('?')));
        }
    }
    let goal = arg_str(args, "goal");
    let steps: Vec<Atom> = match args.get("steps").and_then(|s| s.as_array()) {
        Some(a) => a.iter().map(|x| x.as_str().ok_or_else(|| err_code!(Code::InvalidGoal, "steps must be an array of strings" / "steps は文字列の配列にしてください")).and_then(syntax::parse_atom_text)).collect::<Result<_>>().code(Code::InvalidGoal)?,
        None => vec![],
    };
    let budget = Budget { max_steps: args.get("max_steps").and_then(|v| v.as_u64()).map(|v| v.clamp(1, 20)), ..Default::default() };
    let (result, rcpt) = run_query(&c, op, goal.as_deref(), &steps, &AsOf::default(), &budget, None)?;
    let verdict = match args.get("verdict").and_then(|v| v.as_bool()).unwrap_or(false) {
        true => Some(daigo_engine::verdict::verdict(op, &result).ok_or_else(|| err_code!(Code::InvalidInput, "verdict is only available for infer and verify_plan" / "verdict は infer と verify_plan だけで使えます"))?),
        false => None,
    };
    let (mut text, mut structured) = match verdict {
        Some(v) => {
            let v = serde_json::to_value(&v)?;
            (crate::report::verdict(&v), crate::contract::envelope("verdict", None, v))
        }
        None => (report_text(op, &result), crate::contract::envelope(op.name(), Some(op.name()), result)),
    };
    if let Some((r, _)) = rcpt {
        text.push_str(&l!("receipt: {}\n" / "証跡: {}\n", r.receipt_id));
        structured["receipt_id"] = json!(r.receipt_id);
    }
    Ok((text, structured))
}

fn handle(c: &Common, msg: &J) -> Option<J> {
    if !msg.is_object() {
        return Some(json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32600, "message": "invalid request" } }));
    }
    let id = msg.get("id").cloned();
    let method = msg.get("method").and_then(|m| m.as_str()).unwrap_or("");
    let params = msg.get("params").cloned().unwrap_or(J::Null);
    // notifications get no answer
    let id = id?;
    let result = match method {
        "initialize" => {
            let asked = params.get("protocolVersion").and_then(|v| v.as_str()).unwrap_or("");
            let version = if PROTOCOL_VERSIONS.contains(&asked) { asked } else { PROTOCOL_VERSIONS[0] };
            json!({
                "protocolVersion": version,
                "capabilities": { "tools": { "listChanged": false } },
                "serverInfo": { "name": "daigo", "version": env!("CARGO_PKG_VERSION") },
                "instructions": ls("A deterministic reasoning kernel. Check production operations and the like with verify_plan before running them, and do not run them if the result is ng. Use describe to see the vocabulary. When a conclusion depends on answers, abduce returns the questions to ask.", "決定論的な推論カーネルです。本番操作などを実行する前に verify_plan で検証し、ng なら実行しないでください。語彙は describe で確かめられます。結論が「回答しだい」のときは abduce が聞くべき質問を返します。")
            })
        }
        "ping" => json!({}),
        "tools/list" => json!({ "tools": tools() }),
        "tools/call" => {
            let name = params.get("name").and_then(|n| n.as_str()).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or(json!({}));
            match call_tool(c, name, &args) {
                Ok((text, structured)) => json!({ "content": [{ "type": "text", "text": text }], "structuredContent": structured, "isError": false }),
                Err(e) => {
                    let (code, msg) = crate::contract::classify(&e);
                    json!({ "content": [{ "type": "text", "text": l!("error: {msg}" / "エラー: {msg}") }], "structuredContent": crate::contract::error_json(code, &msg), "isError": true })
                }
            }
        }
        _ => return Some(json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": format!("method not found: {method}") } })),
    };
    Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
}

pub fn serve(c: &Common) -> Result<()> {
    // fail early if the knowledge base does not load
    crate::resolve(&crate::program_for(c)?.0)?;
    eprintln!("{}", l!("daigo MCP server: listening on stdin/stdout" / "daigo MCP サーバー: 標準入出力で待ち受けます"));
    let stdin = std::io::stdin();
    let mut out = std::io::stdout().lock();
    for line in stdin.lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<J>(&line) {
            Ok(msg) => handle(c, &msg),
            Err(e) => Some(json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": format!("parse error: {e}") } })),
        };
        if let Some(r) = reply {
            writeln!(out, "{r}")?;
            out.flush()?;
        }
    }
    Ok(())
}

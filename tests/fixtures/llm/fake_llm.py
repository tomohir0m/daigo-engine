"""Scripted LLM for tests: reads {"messages", "schema"} on stdin, answers by the scenario tag in the input."""
import json
import sys

req = json.load(sys.stdin)
msgs = req["messages"]
REQ = "ops.prod_guard.request"
ALLOW = "ops.prod_guard.allow"


def out(o):
    base = {"kind": "query", "reason": "", "op": "abduce", "goal": None, "facts": [], "answers": [], "steps": []}
    base.update(o)
    print(json.dumps(base, ensure_ascii=False))


if req["schema"] is None:
    # explanation layer: a faithful summary, or one that adds a number the report does not have
    report = msgs[1]["content"]
    if "req7" in report or "grant_role" in report:
        print("req7 は 999 行の変更なので許可されます。")
    else:
        print("ops.prod_guard.allow(\"req6\") は成り立ちます。")
    sys.exit(0)

start = max(i for i, m in enumerate(msgs) if m["role"] == "user" and m["content"].startswith("["))
user = msgs[start]["content"]
tries = sum(1 for m in msgs[start:] if m["role"] == "assistant")

if "[cegis]" in user:
    if tries == 0:
        out({"goal": {"pred": "ops.prod_guard.alow", "args": ["req6"]},
             "facts": [{"pred": "ops.prod_guard.requst", "args": ["req6", "bob", "write", "prod", "orders"], "quote": "req6"},
                       {"pred": REQ, "args": ["req6", "bob", "write", "production", "orders"], "quote": "req6"}]})
    else:
        out({"goal": {"pred": ALLOW, "args": ["req6"]},
             "facts": [{"pred": REQ, "args": ["req6", "bob", "write", "prod", "orders"], "quote": "req6: bob が prod の orders に write"}],
             "answers": [{"hole": "ops.prod_guard.change_rows", "value": 50, "quote": "変更は 50 行"}]})
elif "[same]" in user:
    out({"goal": {"pred": "ops.prod_guard.nope", "args": ["x"]}})
elif "[outside]" in user:
    out({"kind": "unanswerable", "reason": "天気は知識ベースの範囲外です"})
elif "[ja]" in user:
    out({"goal": {"pred": ALLOW, "args": ["req6"]},
         "facts": [{"pred": REQ, "args": ["req6", "bob", "write", "prod", "orders"], "quote": "本番の注文テーブル"}],
         "answers": [{"hole": "ops.prod_guard.change_rows", "value": 50, "quote": "50 行"},
                     {"hole": "ops.prod_guard.has_incident", "value": True, "quote": "障害対応中"},
                     {"hole": "ops.prod_guard.oncall_ok", "value": True, "quote": "承認済み"}]})
elif "[misplaced]" in user:
    if tries == 0:
        out({"goal": {"pred": ALLOW, "args": ["req6"]}, "facts": [{"pred": REQ, "args": ["bob", "req6", "write", "prod", "orders"], "quote": "req6"}]})
    else:
        out({"goal": {"pred": ALLOW, "args": ["req6"]}, "facts": [{"pred": REQ, "args": ["req6", "bob", "write", "prod", "orders"], "quote": "req6"}]})
elif "[steps]" in user:
    out({"goal": {"pred": ALLOW, "args": ["req2"]}, "steps": [{"action": "ops.runbook.execute", "args": ["req2"]}]})
elif "[fake-quote]" in user:
    out({"goal": {"pred": ALLOW, "args": ["req6"]}, "facts": [{"pred": REQ, "args": ["req6", "bob", "write", "prod", "orders"], "quote": "bob が prod の orders に write"}]})
elif "[circular]" in user:
    if tries == 0:
        out({"op": "infer", "goal": {"pred": "sec.core.role", "args": ["bob", "admin"]},
             "facts": [{"pred": "sec.core.role", "args": ["bob", "admin"], "quote": "bob"}, {"pred": "sec.core.role", "args": ["bob", "operator"], "quote": "bob"}]})
    else:
        out({"op": "infer", "goal": {"pred": "sec.core.role", "args": ["bob", "admin"]}, "facts": [{"pred": "sec.core.role", "args": ["bob", "operator"], "quote": "bob"}]})
elif "[plan]" in user:
    out({"op": "verify_plan", "steps": [{"action": "ops.runbook.grant_role", "args": ["bob", "admin"]}]})
elif "[json]" in user:
    if tries == 0:
        print("allow req6 please")
    else:
        out({"goal": {"pred": ALLOW, "args": [{"var": "R"}]}, "op": "infer"})
else:
    out({"kind": "unanswerable", "reason": "unknown scenario"})

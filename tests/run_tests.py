"""End-to-end tests for the daigo CLI. Run from the repository root: python3 tests/run_tests.py"""

import glob
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time

D = os.environ.get("DAIGO") or os.path.join(os.environ.get("CARGO_TARGET_DIR", "target"), "release", "daigo")
K = "packs/iam_guard/kb"
S = "packs/iam_guard/scenarios"
V = ["--valid-at", "2026-05-01"]
results = []

# every --json output is checked against the published schema it names
try:
    from jsonschema import Draft202012Validator
    SCHEMAS = {os.path.basename(f)[: -len(".schema.json")]: Draft202012Validator(json.load(open(f, encoding="utf-8"))) for f in glob.glob("schemas/*.schema.json")}
except ImportError:
    SCHEMAS = None
schema_checked, schema_errors = [0], []


def validate(doc, args):
    if SCHEMAS is None or not isinstance(doc, dict):
        return
    if args and args[0] == "parse":
        name = "ir"
    elif "schema" in doc:
        name = doc["schema"].removeprefix("daigo.").rsplit("/", 1)[0]
    else:
        schema_errors.append((args, "schema の欄がありません"))
        return
    v = SCHEMAS.get(name)
    if v is None:
        schema_errors.append((args, f"スキーマ {name} がありません"))
        return
    errs = sorted(v.iter_errors(doc), key=lambda e: list(e.path))
    schema_checked[0] += 1
    if errs:
        schema_errors.append((args, f"{name}: {list(errs[0].path)} {errs[0].message[:200]}"))
    if name == "run":
        for x in doc["result"]["results"]:
            validate(x, args[1:])


def run(*args, ok_codes=(0,), stdin=None, env=None):
    p = subprocess.run([D, *args], capture_output=True, text=True, input=stdin, env=None if env is None else {**os.environ, **env})
    if p.returncode not in ok_codes:
        raise AssertionError(f"exit {p.returncode}: {' '.join(args)}\n{p.stderr}")
    if "--json" in args or (args and args[0] == "parse"):
        try:
            doc = json.loads(p.stdout)
        except ValueError:
            doc = None
            schema_errors.append((args, "JSON として読めません"))
        validate(doc, list(args))
    return p


def j(*args):
    """The result of a command; exit codes 1 (NG) and 4 (undecided) are verdicts, not failures."""
    return json.loads(run(*args, "--json", ok_codes=(0, 1, 4)).stdout)["result"]


def check(name, cond, detail=""):
    results.append((name, bool(cond)))
    print(("ok   " if cond else "FAIL ") + name + ("" if cond else f"  -- {detail}"))


def proof_ids(node, out):
    if node.get("id"):
        out.add(node["id"])
    for c in node.get("children", []):
        proof_ids(c, out)
    return out


def proof_by(node, by, out):
    if node.get("by") == by:
        out.append(node)
    for c in node.get("children", []):
        proof_by(c, by, out)
    return out


# ---------------------------------------------------------------- IAM pack
r = j("audit", K, *V)
codes = [f["code"] for f in r["findings"]]
check("audit: エラーなし", r["ok"] and r["errors"] == 0, r["findings"])
check("audit: 下位権限の例外を 2 件報告", codes.count("lower_authority_exception") == 2, codes)
check("audit: 未確認の仮定を報告", "unconfirmed" in codes, codes)
check("audit: 近似による偽の矛盾を出さない", "possible_contradiction" not in codes, codes)

r = j("infer", 'deny("req1")', K, *V)
check("infer deny(req1): 成り立つ", r["holds"] == "true", r["holds"])
check("infer deny(req1): 根拠は r_prod_deny と依頼の事実", {"ops.prod_guard.r_prod_deny", 'fact:ops.prod_guard.request("req1", "bob", "write", "prod", "users_tbl")'} <= proof_ids(r["rows"][0]["proof"], set()))

r = j("infer", "allow(R)", K, *V)
truth = {x["instance"]: x["truth"] for x in r["rows"]}
check("infer allow(R): req2 は成り立つ、req4 は回答しだい", truth == {'ops.prod_guard.allow("req2")': "true", 'ops.prod_guard.allow("req4")': "unknown"}, truth)
check("infer allow(R): 絶対制約の違反なし", not [v for v in r["violations"] if v["hard"]], r["violations"])

r = j("infer", "hard_block(R)", K, *V)
ext = proof_by(r["rows"][0]["proof"], "external", [])
check("infer hard_block: 外部取得（file）が根拠に入る", len(r["rows"]) == 1 and ext and ext[0]["via"].startswith("file:"), r["rows"])

r = j("abduce", 'allow("req4")', K, *V)
qs = [q["hole"] for q in r["questions"]]
check("abduce req4: 質問の順は change_rows → has_incident → oncall_ok", qs == ["?change_rows", "?has_incident", "?oncall_ok"], qs)
check("abduce req4: 最悪の質問コスト 4", r["worst_case_cost"] == 4, r["worst_case_cost"])
first = r["tree"]["branches"][0]["next"]["outcome"]
check("abduce req4: 成り立つ枝は未確認の仮定に依存", first["goal_holds"] and first["requires_confirmation"], first)

r = j("abduce", 'allow("req4")', K, "--valid-at", "2026-03-01")
qs = [q["hole"] for q in r["questions"]]
check("abduce req4（施行前）: change_rows は聞かない", qs == ["?has_incident", "?oncall_ok"], qs)

r = j("abduce", 'allow("req1")', K, *V)
check("abduce req1: 質問なしで不成立と決まる", r["determined"] and not r["outcome"]["goal_holds"] and len(r["unneeded"]) == 3, r)

r = j("abduce", 'allow("req4")', K, *V, "-a", "change_rows=500", "-a", "has_incident=true")
check("abduce req4（一部回答済み）: 残りは oncall_ok だけ", [q["hole"] for q in r["questions"]] == ["?oncall_ok"], r["questions"])

r = j("abduce", 'allow("req4")', K, *V, "-a", "change_rows=50")
check("abduce req4（50 行）: 成り立つと決まる", r["determined"] and r["outcome"]["goal_holds"], r)

r = j("diagnose", K, f"{S}/conflict", *V)
mus = {c["violation"]: sorted(i["id"] for i in c["mus"]) for c in r["conflicts"]}
check("diagnose: 違反は erin と frank", not r["consistent"] and len(r["conflicts"]) == 2, mus)
check("diagnose: erin の最小矛盾集合は事実とルール", mus.get('sec.core.c_admin_mfa(U="erin")') == ['fact:sec.core.role("erin", "admin")', "sec.core.r_admin"], mus)
fix = r["corrections"][0]
check("diagnose: 最小の修正は仮定と事実を 1 つずつ外す（コスト 6）", fix["cost"] == 6 and len(fix["remove"]) == 2, fix)
check("diagnose: 優先制約の違反を報告", any("c_auditor_separation" in x for x in r["soft_violations"]), r["soft_violations"])

r = j("audit", K, f"{S}/override", *V)
check("audit override: sealed の上書きをエラーにする", [f["code"] for f in r["findings"] if f["severity"] == "error"] == ["sealed_override"], r["findings"])
r = j("infer", 'deny("req3")', K, f"{S}/override", *V)
check("infer override: 下位権限の解除は効かない", r["holds"] == "true", r["holds"])

r = j("diagnose", "--goal", 'allow("req5")', K, *V)
why = r["goal"]["why_not"]
check("diagnose why-not: carol の役割は有効期間外と説明", r["goal"]["holds"] == "false" and any("outside their validity period" in w["reason"] for w in why), why)

# ---------------------------------------------------------------- impact diff
NEW = "packs/iam_guard/changes/prod_guard_2_2.daigo"
r = j("diff", K, "--new", NEW, *V)
ch = {(c["instance"], c["old"], c["new"]) for c in r["changes"]}
check("diff: 改定で req2 の許可が禁止に変わる", ch == {('ops.prod_guard.allow("req2")', "true", "false"), ('ops.prod_guard.deny("req2")', "false", "true")}, ch)
by = {c["instance"]: c for c in r["changes"]}
check("diff: 新しい根拠と以前の根拠を付ける", "ops.prod_guard.r_pii_read" in proof_ids(by['ops.prod_guard.deny("req2")']["proof_new"], set()) and "ops.prod_guard.r_allow" in proof_ids(by['ops.prod_guard.allow("req2")']["proof_old"], set()), by)
check("diff: 追加された文を挙げる", any("r_pii_read" in x for x in r["statements"]["added"]) and len(r["statements"]["removed"]) == 1, r["statements"])
p = run("diff", K, "--new", NEW, *V, "--fail-on-change", ok_codes=(1,))
q = run("diff", K, *V, "--fail-on-change")
check("diff: --fail-on-change は変化があるときだけ終了コード 1", p.returncode == 1 and q.returncode == 0)
r = j("diff", K, "--old-valid-at", "2026-03-01", "--new-valid-at", "2026-05-01", "--goal", "allow(R)")
ch = {(c["instance"], c["old"], c["new"]) for c in r["changes"] if c["kind"] == "conclusion"}
check("diff 有効日: carol の役割の失効で req5 が不成立に", ch == {('ops.prod_guard.allow("req5")', "unknown", "false")}, ch)
check("diff 有効日: 施行と失効を挙げる", r["time"] == {"now_effective": ["ops.prod_guard.r_small_change"], "no_longer_effective": ['fact:sec.core.role("carol", "operator")']}, r["time"])

# ---------------------------------------------------------------- actions, verify_plan, plan
r = j("verify-plan", K, *V, "--step", 'grant_role("bob", "admin")')
st = r["steps"][0]
check("verify_plan: MFA なしの管理者付与は NG（違反の反例つき）", r["verdict"] == "ng" and r["failed_at"] == 1 and [v["instance"] for v in st["new_violations"]] == ['sec.core.c_admin_mfa(U="bob")'] and "sec.core.r_admin" in proof_ids(st["new_violations"][0]["proof"], set()), r)
r = j("verify-plan", K, *V, "--step", 'enable_mfa("bob")', "--step", 'grant_role("bob", "admin")', "--goal", 'sec.admin("bob")')
check("verify_plan: MFA を先に有効にすれば OK、ゴールも成り立つ", r["verdict"] == "ok" and r["goal"]["holds"] == "true" and r["total_cost"] == 4, (r["verdict"], r.get("reason")))
r = j("verify-plan", K, *V, "--step", 'release_hold("dave")', "--step", 'execute("req3")')
reasons = [a["reason"] for a in r["steps"][1]["why_not"]]
check("verify_plan: 部署権限の凍結解除では sealed の禁止は外れない", r["verdict"] == "ng" and r["failed_at"] == 2 and any("exception" in x for x in reasons), reasons)
r = j("verify-plan", K, *V, "--step", 'execute("req4")')
check("verify_plan: 前提が hole しだいなら未確定", r["verdict"] == "unknown" and r["steps"][0]["pre"] == "unknown", r["verdict"])
r = j("verify-plan", K, *V, "--step", 'execute("req4")', "-a", "change_rows=50")
check("verify_plan: 回答すれば OK、ただし未確認の仮定に依存", r["verdict"] == "ok" and r["requires_confirmation"], r)
p = run("verify-plan", K, *V, "--step", 'execute("req1", "x")', ok_codes=(2,))
check("verify_plan: 引数の数の誤りはエラー", "takes 1 argument" in p.stderr, p.stderr)
r = j("plan", 'sec.admin("bob")', K, *V)
check("plan: 違反を避けて MFA → 管理者付与（コスト 4）", r["found"] and r["steps"] == ['ops.runbook.enable_mfa("bob")', 'ops.runbook.grant_role("bob", "admin")'] and r["cost"] == 4 and r["trace"]["verdict"] == "ok", r.get("steps"))
r = j("plan", 'allow("req3")', K, *V, "--max-steps", "2")
check("plan: 凍結された依頼は許可にできない", not r["found"], r.get("steps"))
AP = "tests/fixtures/authplan"
r = j("verify-plan", AP, "--step", 'soft_release("a")', "--step", 'legal_release("a")', "--goal", 'done("a")')
check("verify_plan: 同じ事実を上位権限の行動で追加し直すと sealed が外れる", r["verdict"] == "ok" and r["steps"][1]["added"] == ['authplan.release("a")'], (r["verdict"], r["steps"][1]["added"]))
r = j("plan", 'done("a")', AP)
check("plan: 権限の違う同じ状態を同一視しない", r["found"] and r["steps"] == ['authplan.legal_release("a")'] and r["cost"] == 5, r.get("steps"))

# ---------------------------------------------------------------- MCP server
def mcp_session(msgs):
    p = subprocess.run([D, "serve", "--mcp", K, *V], input="\n".join(m if isinstance(m, str) else json.dumps(m) for m in msgs) + "\n", capture_output=True, text=True, timeout=120)
    return [json.loads(x) for x in p.stdout.splitlines() if x.strip()]

out = mcp_session([
    {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "0"}}},
    {"jsonrpc": "2.0", "method": "notifications/initialized"},
    {"jsonrpc": "2.0", "id": 2, "method": "tools/list"},
    {"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "verify_plan", "arguments": {"steps": ['grant_role("bob", "admin")']}}},
    {"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "infer", "arguments": {"goal": 'allow("req4")', "answers": {"change_rows": 50}}}},
    {"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {"name": "infer", "arguments": {"goal": "no_such_pred(X)"}}},
    {"jsonrpc": "2.0", "id": 6, "method": "tools/call", "params": {"name": "describe", "arguments": {}}},
    {"jsonrpc": "2.0", "id": 7, "method": "resources/list"},
    "not json",
])
by_id = {m.get("id"): m for m in out}
check("MCP: 通知には応答せず、要求にだけ応答する", len(out) == 8 and set(by_id) == {1, 2, 3, 4, 5, 6, 7, None}, [m.get("id") for m in out])
check("MCP: initialize でツール機能を宣言", by_id[1]["result"]["protocolVersion"] == "2025-06-18" and "tools" in by_id[1]["result"]["capabilities"], by_id[1])
names = [t["name"] for t in by_id[2]["result"]["tools"]]
check("MCP: 照会と検証のツールだけを出す", names == ["describe", "infer", "abduce", "diagnose", "audit", "verify_plan", "plan"], names)
res = by_id[3]["result"]
check("MCP: verify_plan は NG と反例を返す", not res["isError"] and res["structuredContent"]["result"]["verdict"] == "ng" and "NG" in res["content"][0]["text"], res)
res = by_id[4]["result"]
check("MCP: answers で hole に回答できる", res["structuredContent"]["result"]["holds"] == "true", res["structuredContent"]["result"]["holds"])
check("MCP: 誤ったゴールは isError で返す", by_id[5]["result"]["isError"] and by_id[5]["result"]["structuredContent"]["error"]["code"] == "invalid_goal", by_id[5])
check("MCP: structuredContent は CLI と同じ版つきの形", by_id[3]["result"]["structuredContent"]["schema"] == "daigo.verify_plan/1", by_id[3]["result"]["structuredContent"].keys())
for i in (3, 4, 6):
    if "schema" in by_id[i]["result"]["structuredContent"]:
        validate(by_id[i]["result"]["structuredContent"], ["mcp"])
acts = [a["action"] for a in by_id[6]["result"]["structuredContent"]["actions"]]
check("MCP: describe で行動を一覧できる", "ops.runbook.grant_role" in acts and len(acts) == 5, acts)
check("MCP: 知らないメソッドと壊れた入力はエラー", by_id[7]["error"]["code"] == -32601 and by_id[None]["error"]["code"] == -32700, (by_id[7], by_id[None]))

req_h = lambda rid, who, act="read": {"pred": "request", "args": [rid, who, act, "prod", "orders"]}
out = mcp_session([
    {"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "infer", "arguments": {"goal": 'allow("h1")', "input": {"facts": [req_h("h1", "alice")]}, "verdict": True}}},
    {"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "infer", "arguments": {"goal": 'allow("h1")', "verdict": True}}},
    {"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "verify_plan", "arguments": {"steps": ['grant_role("bob", "admin")'], "verdict": True}}},
    {"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "infer", "arguments": {"goal": 'allow("h9")', "input": {"facts": [{"pred": "allow", "args": ["h9"]}]}}}},
    {"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {"name": "infer", "arguments": {"goal": 'allow("h3")', "input": {"facts": [req_h("h3", "bob", "write")], "answers": {"has_incident": True, "oncall_ok": True}}, "verdict": True}}},
])
by_id = {m.get("id"): m for m in out}
sc = lambda i: by_id[i]["result"]["structuredContent"]
check("MCP: input の事実で判定できる（verdict）", sc(1)["schema"] == "daigo.verdict/1" and sc(1)["result"]["verdict"] == "allow", sc(1))
check("MCP: input はその呼び出しだけに効く", sc(2)["result"]["verdict"] == "deny", sc(2))
check("MCP: verify_plan の verdict は deny", sc(3)["result"]["verdict"] == "deny" and sc(3)["result"]["violations"] == ["sec.core.c_admin_mfa"], sc(3))
check("MCP: input に結論の述語は書けない（invalid_input）", by_id[4]["result"]["isError"] and sc(4)["error"]["code"] == "invalid_input", sc(4))
check("MCP: input の answers も使える", sc(5)["result"]["verdict"] == "allow", sc(5))
for i in (1, 3, 4):
    validate(sc(i), ["mcp"])

# ---------------------------------------------------------------- L3: translation and CEGIS (scripted LLM)
# builds without the l3 feature have no `ask`
HAS_L3 = subprocess.run([D, "ask", "--help"], capture_output=True).returncode == 0
if HAS_L3:
    LLM = ["--llm", "exec:python3 " + os.path.abspath("tests/fixtures/llm/fake_llm.py"), "--allow-exec", *V]


    def ask(text, *extra):
        # a failed translation exits 3 but still prints the ask result
        return json.loads(run("ask", text, K, *LLM, *extra, "--json", ok_codes=(0, 1, 3, 4)).stdout)["result"]


    r = ask("[cegis] req6: bob が prod の orders に write したい。変更は 50 行")
    e1 = {e["at"]: e for e in r["attempts"][0]["errors"]}
    check("L3: 誤りを候補つきで差し戻し、2 回目で確定", r["status"] == "answered" and len(r["attempts"]) == 2 and "ops.prod_guard.allow" in e1["goal.pred"]["candidates"] and "ops.prod_guard.request" in e1["facts[0].pred"]["candidates"] and e1["facts[1].args[3]"]["candidates"] == ["dev", "staging", "prod"], r["attempts"])
    t = r["translation"]
    check("L3: 入力にそのまま書かれた値は事実、数の回答は適用", [f["kind"] for f in t["facts"]] == ["fact"] and t["answers"][0]["value"] == 50 and r["result"]["determined"] and r["result"]["outcome"]["goal_holds"], t)
    r = ask("[same] x")
    check("L3: 同じ出力が返ったら打ち切る", r["status"] == "translation_failed" and len(r["attempts"]) == 2 and "result" not in r, r.get("reason"))
    r = ask("[outside] 明日の天気は？")
    check("L3: 範囲外は差し戻さずにすぐ返す", r["status"] == "unanswerable" and len(r["attempts"]) == 1 and "result" not in r and "天気" in r["reason"], r)
    r = ask("[ja] 依頼 req6: bob が本番の注文テーブルを書き換えたい。50 行。障害対応中で承認済み")
    t = r["translation"]
    check("L3: 言い換えた値は未確認の仮定に降格", t["facts"][0]["kind"] == "assume" and "本番の注文テーブル" in t["facts"][0]["reason"] and 'table="orders"' in t["facts"][0]["reason"], t["facts"])
    check("L3: 真偽の答えは推定なので適用しない", [a["hole"] for a in t["answers"]] == ["ops.prod_guard.change_rows"] and len(t["suggested_answers"]) == 2, t)
    check("L3: 仮定に依存する結論は確認が必要", '"requires_confirmation": true' in json.dumps(r["result"]), r["result"])
    r = ask("[fake-quote] 依頼 req6 を通したい")
    check("L3: 入力にない引用は仮定に降格", r["translation"]["facts"][0]["kind"] == "assume" and "quoted" in r["translation"]["facts"][0]["reason"], r["translation"])
    r = ask("[misplaced] req6: bob が prod の orders に write")
    msgs = [e["message"] for e in r["attempts"][0]["errors"]]
    check("L3: 既知の値の位置の誤りを差し戻す", r["status"] == "answered" and any("a value of actor" in m for m in msgs), msgs)
    r = ask("[circular] bob は admin ですか？")
    e = r["attempts"][0]["errors"]
    check("L3: ゴールを事実として書いた翻訳は差し戻し、既知の事実は加えない", r["status"] == "answered" and e[0]["at"] == "facts[0]" and [f["kind"] for f in r["translation"]["facts"]] == ["known"] and r["result"]["holds"] == "false", (e, r.get("translation")))
    r = ask("[steps] req2 は？")
    check("L3: verify_plan 以外の手順は差し戻す", r["status"] == "translation_failed" and "verify_plan" in r["attempts"][0]["errors"][0]["message"], r["attempts"])
    r = ask("[plan] bob を管理者にしたい", "--explain")
    check("L3: 行動列の検証に翻訳される", r["translation"]["op"] == "verify_plan" and r["result"]["verdict"] == "ng", r.get("translation"))
    check("L3: 判定結果にない数を使った要約は採用しない", r["explanation"]["accepted"] is False and "999" in r["explanation"]["unsupported"], r.get("explanation"))
    r = ask("[cegis] req6: bob が prod の orders に write したい。変更は 50 行", "--explain")
    check("L3: 判定結果と照合できる要約は採用", r["explanation"]["accepted"], r.get("explanation"))
    r = ask("[json] 許可される依頼は？")
    check("L3: JSON でない出力も差し戻す。ゴールの変数も使える", r["status"] == "answered" and "JSON" in r["attempts"][0]["errors"][0]["message"] and r["translation"]["goal"] == "ops.prod_guard.allow(R)", r["attempts"])
    r = ask("[cegis] req6: bob が prod の orders に write したい。変更は 50 行", "--translate-only")
    check("L3: --translate-only は実行しない", r["status"] == "answered" and "result" not in r, r.keys())
    r = ask("[cegis] req6: bob が prod の orders に write したい。変更は 50 行", "--examples", "packs/iam_guard/l3_examples.jsonl")
    check("L3: パックの翻訳例はカーネルの検査を通る", r["status"] == "answered", r.get("reason"))
    with tempfile.TemporaryDirectory() as td:
        bad = os.path.join(td, "ex.jsonl")
        with open(bad, "w", encoding="utf-8") as f:
            f.write(json.dumps({"input": "x", "output": {"kind": "query", "op": "infer", "goal": {"pred": "ops.prod_guard.alow", "args": ["a"]}}}) + "\n")
        p = run("ask", "[cegis] x", K, *LLM, "--examples", bad, ok_codes=(2,))
        check("L3: 知識ベースと合わない翻訳例は読み込まない", "does not match the knowledge base" in p.stderr, p.stderr)
        saved = os.path.join(td, "in.daigo")
        out = json.loads(run("ask", "[ja] 依頼 req6: bob が本番の注文テーブルを書き換えたい。50 行", K, *LLM, "--save-input", saved, "--receipt", "--state", td, "--json").stdout)
        text = open(saved, encoding="utf-8").read()
        check("L3: 翻訳したモジュールを保存できる", "module l3.input" in text and "assume in1: ops.prod_guard.request" in text and run("fmt", saved).returncode == 0, text)
        rep = json.loads(run("replay", out["receipt_path"], "--state", td, "--json").stdout)["result"]
        check("L3: Receipt は LLM なしで再生が一致", rep["ok"] and rep["result_match"] and rep["proof_match"], rep)
    p = run("ask", "[cegis] x", K, "--llm", "exec:python3 tests/fixtures/llm/fake_llm.py", ok_codes=(2,))
    check("L3: exec: の LLM は --allow-exec がないと動かない", "--allow-exec" in p.stderr, p.stderr)

# ---------------------------------------------------------------- engine features
r = j("infer", "win(X)", "tests/fixtures/game")
truth = {x["instance"]: x["truth"] for x in r["rows"]}
check("ASP: win(c) はすべての安定モデルで成り立つ", r["backend"] == "asp" and truth.get('game.win("c")') == "true", truth)
pf = next(x["proof"] for x in r["rows"] if x["instance"] == 'game.win("c")')
check("ASP: 確定した結論はルールと事実の証明木を持つ", pf["by"] == "rule" and pf["id"] == "game.r_win" and pf["unless_absent"] == ['game.win("d")'] and 'fact:game.move("c", "d")' in proof_ids(pf, set()), pf)
check("ASP: win(a), win(b) は一部のモデルだけ、win(d) はなし", truth.get('game.win("a")') == "some_models" and truth.get('game.win("b")') == "some_models" and 'game.win("d")' not in truth, truth)

G = "tests/fixtures/graph"
r = j("infer", 'reach("n1", Y, C)', G)
got = sorted(x["instance"] for x in r["rows"])
check("再帰: n1 から n2(3), n3(7) に届き、封鎖された n4 には届かない", got == ['graph.reach("n1", "n2", 3)', 'graph.reach("n1", "n3", 7)'], got)
r = j("infer", "isolated(X)", G)
check("複数リテラルの unless: 孤立は n5 だけ", [x["instance"] for x in r["rows"]] == ['graph.isolated("n5")'], r["rows"])
r = j("infer", "overdue(T)", G)
r2 = j("infer", "soon(T)", G)
check("日付: 期限切れは t1、7 日以内は t2", [x["instance"] for x in r["rows"]] == ['graph.overdue("t1")'] and [x["instance"] for x in r2["rows"]] == ['graph.soon("t2")'], (r["rows"], r2["rows"]))
r = j("abduce", 'cheap("n1", "n3")', G)
q = r["questions"]
check("abduce 整数: ?limit を 1 回聞けば決まる", [x["hole"] for x in q] == ["?limit"] and r["worst_case_cost"] == 1 and len(q[0]["classes"]) == 2, q)
check("abduce: ゴールに効く条件だけを z3 に渡す", r["smt_checks"] <= 3, r["smt_checks"])
check("abduce: hole が 10 個以下なら近似ではない", r["heuristic"] is False, r["heuristic"])
r = j("abduce", 'ok("x")', "tests/fixtures/manyholes")
check("abduce: 関係する hole が 10 個を超えると近似（heuristic）と明示", r["heuristic"] is True and len(r["questions"]) == 11, (r["heuristic"], len(r["questions"])))
p = run("abduce", 'ok("x")', "tests/fixtures/manyholes")
check("abduce: 近似であることを人向け表示にも出す", "greedy approximation" in p.stdout, p.stdout)

r = j("abduce", 'ok("d1")', "tests/fixtures/resolver")
check("resolver: ?approved はファイルから取得", r["resolved"] == {"?approved": "true"}, r["resolved"])
tree = r.get("tree") or {}
ans = {b["answer"]: b["next"]["outcome"]["goal_holds"] for b in tree.get("branches", [])}
check("列挙型: ?region が us なら不成立", [x["hole"] for x in r["questions"]] == ["?region"] and list(ans.values()).count(False) == 1, ans)

p = run("infer", "over(T)", "tests/fixtures/ext", ok_codes=(2,))
check("exec: --allow-exec なしでは実行しない", "--allow-exec" in p.stderr, p.stderr)
r = j("infer", "over(T)", "tests/fixtures/ext", "--allow-exec")
ext = proof_by(r["rows"][0]["proof"], "external", []) if r["rows"] else []
check("exec 外部取得: 超過は t2 だけ", [x["instance"] for x in r["rows"]] == ['q.over("t2")'] and ext and ext[0]["via"].startswith("exec:"), r["rows"])
t0 = time.time()
p = run("infer", "up(X)", "tests/fixtures/slow", "--allow-exec", "--exec-timeout-ms", "300", ok_codes=(3,))
dt = time.time() - t0
check(f"exec: 制限時間で止める（{dt:.2f} 秒）", dt < 2 and "did not finish within 300 ms" in p.stderr, p.stderr)

r = j("abduce", 'mine("svc1")', "tests/fixtures/strhole")
cls = r["questions"][0]["classes"] if r["questions"] else []
check("文字列の hole: 一致とそれ以外に分かれる", [x["answer"] for x in r["tree"]["branches"]] == ['?team == "core"', '?team != "core"'], r.get("tree"))

r = j("diagnose", "tests/fixtures/prio")
fixes = [[i["id"] for i in c["remove"]] for c in r["corrections"]]
check("優先度: 同じコストなら優先度の低いルールを外す", fixes == [["prio.r_lo"]], fixes)
r = j("audit", "tests/fixtures/prio")
inv = [f for f in r["findings"] if f["code"] == "priority_inversion"]
check("優先度: 原則より低い優先度の例外を警告", len(inv) == 1 and "r_waive" in inv[0]["message"], r["findings"])

# ---------------------------------------------------------------- receipts, store, determinism
tmp = tempfile.mkdtemp()
try:
    st = os.path.join(tmp, "state")
    key = os.path.join(tmp, "key.hex")
    open(key, "w").close()
    os.chmod(key, 0o644)
    run("keygen", key)
    if os.name == "posix":
        check("keygen: 秘密鍵は所有者だけが読み書きできる（既存のファイルも 0600 に）", os.stat(key).st_mode & 0o777 == 0o600, oct(os.stat(key).st_mode))
    pub = key + ".pub"
    out = json.loads(run("abduce", 'allow("req4")', K, *V, "--sign", key, "--state", st, "--json").stdout)
    rp = out["receipt_path"]
    rep = json.loads(run("replay", rp, "--state", st, "--json", "--pubkey", pub).stdout)["result"]
    check("Receipt: 信頼済みの鍵で署名・再生が一致", rep["ok"] and rep["signature"] == "valid" and rep["result_match"] and rep["proof_match"], rep)
    rep = json.loads(run("replay", rp, "--state", st, "--json").stdout)["result"]
    check("Receipt: 鍵を指定しないと「未確認の鍵」", rep["ok"] and rep["signature"] == "untrusted", rep)
    rc = json.load(open(rp))
    rc["result"]["decision"] = "holds"
    bad = os.path.join(tmp, "bad.json")
    json.dump(rc, open(bad, "w"))
    rep = json.loads(run("replay", bad, "--state", st, "--json", ok_codes=(1,)).stdout)["result"]
    check("Receipt: 書き換えると署名が無効", not rep["ok"] and rep["signature"] == "invalid", rep)
    # an attacker re-signs a forged receipt with their own key
    evil = os.path.join(tmp, "evil.hex")
    run("keygen", evil)
    out2 = json.loads(run("abduce", 'allow("req1")', K, *V, "--sign", evil, "--state", st, "--json").stdout)
    rep = json.loads(run("replay", out2["receipt_path"], "--state", st, "--json", "--pubkey", pub, ok_codes=(1,)).stdout)["result"]
    check("Receipt: 別の鍵で署名し直したものは信頼しない", not rep["ok"] and rep["signature"] == "untrusted", rep)
    out3 = json.loads(run("infer", 'deny("req1")', K, *V, "--receipt", "--state", st, "--json").stdout)
    rep = json.loads(run("replay", out3["receipt_path"], "--state", st, "--json", "--require-signed", ok_codes=(1,)).stdout)["result"]
    check("Receipt: --require-signed で署名なしを拒否", not rep["ok"] and rep["signature"] == "unsigned", rep)

    db = os.path.join(tmp, "kb.db")
    run("store", "load", db, K, "--at", "2026-01-10T09:00:00Z")
    run("store", "load", db, f"{S}/override", "--at", "2026-02-01T09:00:00Z")
    run("store", "assert", db, "--module", "data.ctx", 'fact ops.legal_hold_release("dave") @src("legal", "release/2026-011")', "--at", "2026-03-01T09:00:00Z")
    before = j("infer", 'deny("req3")', "--db", db, "--known-at", "2026-02-15T00:00:00Z", *V)["holds"]
    after = j("infer", 'deny("req3")', "--db", db, "--known-at", "2026-03-02T00:00:00Z", *V)["holds"]
    check("二軸時間: 解除の記録前は禁止、記録後は禁止でない", before == "true" and after == "false", (before, after))
    rows = json.loads(run("store", "log", db, "--json").stdout)["result"]
    rid = [x["id"] for x in rows if "legal_hold_release" in x["text"] and x["kind"] == "fact"][0]
    run("store", "retract", db, str(rid), "--at", "2026-04-01T00:00:00Z")
    again = j("infer", 'deny("req3")', "--db", db, "--known-at", "2026-04-02T00:00:00Z", *V)["holds"]
    past = j("infer", 'deny("req3")', "--db", db, "--known-at", "2026-03-15T00:00:00Z", *V)["holds"]
    check("二軸時間: 撤回後は禁止に戻り、過去の時点は変わらない", again == "true" and past == "false", (again, past))
    r = j("diff", "--db", db, "--old-known-at", "2026-02-15T00:00:00Z", "--new-known-at", "2026-03-02T00:00:00Z", *V, "--goal", "deny(R)")
    ch = [(c["instance"], c["old"], c["new"]) for c in r["changes"] if c["kind"] == "conclusion"]
    check("diff 記録時刻: 解除の記録で req3 の禁止が外れる", ch == [('ops.prod_guard.deny("req3")', "true", "false")] and any("legal_hold_release" in x for x in r["statements"]["added"]), (ch, r["statements"]))
    p = subprocess.run([D, "store", "assert", db, "--module", "data.ctx", 'fact ops.legal_hold_release("x")', "--at", "2026-01-01T00:00:00Z"], capture_output=True, text=True)
    check("二軸時間: 過去の時刻での記録は拒否", p.returncode != 0, p.stderr)

    out = json.loads(run("verify-plan", K, *V, "--step", 'enable_mfa("bob")', "--step", 'grant_role("bob", "admin")', "--receipt", "--state", st, "--json").stdout)
    rep = json.loads(run("replay", out["receipt_path"], "--state", st, "--json").stdout)["result"]
    check("Receipt: verify_plan も再生が一致", rep["ok"] and rep["result_match"] and rep["proof_match"] and rep["result"]["decision"] == "ok", rep)
    a1 = run("abduce", 'allow("req4")', K, *V, "--json").stdout
    a2 = run("abduce", 'allow("req4")', K, *V, "--json").stdout
    check("決定性: 同じ問い合わせは同じ出力", a1 == a2)

    ir = os.path.join(tmp, "ir.json")
    open(ir, "w").write(run("parse", K).stdout)
    back = os.path.join(tmp, "back")
    os.mkdir(back)
    prog = json.load(open(ir))
    for i, m in enumerate(prog["modules"]):
        mj = os.path.join(tmp, f"m{i}.json")
        json.dump(m, open(mj, "w"))
        open(os.path.join(back, f"m{i}.daigo"), "w").write(run("unparse", mj).stdout)
    check("IR: テキスト → JSON → テキスト → JSON が一致", json.loads(run("parse", back).stdout) == prog)
    f1 = run("fmt", K).stdout
    fm = os.path.join(tmp, "fmt")
    os.mkdir(fm)
    for i, chunk in enumerate(f1.split("\n\nmodule ")):
        open(os.path.join(fm, f"{i}.daigo"), "w").write(chunk if i == 0 else "module " + chunk)
    check("fmt: 整形は冪等", run("fmt", fm).stdout == f1)

    # scale and budget
    n = int(os.environ.get("DAIGO_CHAIN", "1000"))
    big = os.path.join(tmp, "big")
    os.mkdir(big)
    with open(os.path.join(big, "chain.daigo"), "w") as f:
        f.write("module chain\n")
        for i in range(n):
            f.write(f'fact e({i}, {i + 1})\n')
        f.write("rule r1: path(X, Y) when e(X, Y)\nrule r2: path(X, Z) when path(X, Y), e(Y, Z)\n")
    t0 = time.time()
    r = j("infer", f"path(0, {n})", big)
    dt = time.time() - t0
    check(f"規模: {n} 段の推移閉包（{n * (n + 1) // 2} 件）を {dt:.1f} 秒で導出", r["holds"] == "true", r["holds"])
    r = j("infer", f"path(0, {n})", big, "--max-nodes", "10")
    check("予算: 上限に達すると partial で返す", r["status"] == "partial" and r.get("partial_reason"), r.get("status"))
finally:
    shutil.rmtree(tmp)

# ---------------------------------------------------------------- public contract
with tempfile.TemporaryDirectory() as td:
    run("schema", "--out", td)
    # compared as JSON so line endings of the checkout do not matter
    gen = {f: json.load(open(os.path.join(td, f), encoding="utf-8")) for f in sorted(os.listdir(td))}
    pub = {os.path.basename(f): json.load(open(f, encoding="utf-8")) for f in sorted(glob.glob("schemas/*.schema.json"))}
    if not HAS_L3:
        pub.pop("ask.schema.json", None)
    check("契約: schemas/ は実装から生成したものと一致（変えたら版を上げて再生成）", gen == pub, sorted(set(gen) ^ set(pub)) or [k for k in gen if gen[k] != pub.get(k)])


def code_of(*args, expect):
    p = run(*args, "--json", ok_codes=(expect,))
    return json.loads(p.stdout)["error"]["code"]


with tempfile.TemporaryDirectory() as td:
    bad = os.path.join(td, "bad.daigo")
    with open(bad, "w", encoding="utf-8") as f:
        f.write("module m\nrule r [authority: team_rule]: p(X) when\n")
    check("契約: 構文の誤りは syntax_error / 終了コード 2", code_of("audit", bad, expect=2) == "syntax_error")
    with open(bad, "w", encoding="utf-8") as f:
        f.write("module m\nimport nosuch.mod as n\n")
    check("契約: 知識ベースの誤りは invalid_kb / 2", code_of("audit", bad, expect=2) == "invalid_kb")
    check("契約: ゴールの誤りは invalid_goal / 2", code_of("infer", "nope(X)", K, expect=2) == "invalid_goal")
    check("契約: 回答の誤りは invalid_answer / 2", code_of("abduce", 'allow("req4")', K, "-a", "change_rows=many", expect=2) == "invalid_answer")
    check("契約: 引数の誤りは usage / 2", code_of("infer", "--bogus", expect=2) == "usage")
    check("契約: exec の拒否は exec_denied / 2", code_of("infer", "over(T)", "tests/fixtures/ext", expect=2) == "exec_denied")
    check("契約: 外部コマンドの時間切れは external_error / 3", code_of("infer", "up(X)", "tests/fixtures/slow", "--allow-exec", "--exec-timeout-ms", "300", expect=3) == "external_error")
    ir = json.loads(run("parse", "packs/iam_guard/kb/sec_core.daigo").stdout)
    check("契約: IR のモジュールは ir_version を持つ", all(m["ir_version"] == 1 for m in ir["modules"]), ir["modules"][0].keys())
    ir["modules"][0]["ir_version"] = 99
    newer = os.path.join(td, "newer.json")
    with open(newer, "w", encoding="utf-8") as f:
        json.dump(ir, f)
    p = run("unparse", newer, ok_codes=(2,))
    check("契約: 新しい版の IR は unsupported_version / 2", "unsupported_version" in p.stderr, p.stderr)
    out = json.loads(run("infer", 'deny("req1")', K, *V, "--receipt", "--state", td, "--json").stdout)
    check("契約: Receipt は receipt_version を持つ", out["receipt"]["receipt_version"] == 1, out["receipt"].keys())
    rc = json.load(open(out["receipt_path"], encoding="utf-8"))
    rc["receipt_version"] = 99
    with open(out["receipt_path"], "w", encoding="utf-8") as f:
        json.dump(rc, f)
    check("契約: 新しい版の Receipt は unsupported_version / 2", code_of("replay", out["receipt_path"], "--state", td, expect=2) == "unsupported_version")

# mistakes in input must not be reported as internal errors
with tempfile.TemporaryDirectory() as td:
    db = os.path.join(td, "s.db")
    run("store", "load", db, K)
    for name, args, code in [
        ("存在しない日付", ["infer", 'deny("req1")', K, "--valid-at", "2026-02-30"], "invalid_input"),
        ("ないファイル", ["audit", os.path.join(td, "none.daigo")], "invalid_input"),
        ("--known-at だけ", ["audit", K, "--known-at", "2026-01-01T00:00:00Z"], "invalid_input"),
        ("ない行動", ["verify-plan", K, *V, "--step", 'nosuch("x")'], "invalid_goal"),
        ("行動の引数の数", ["verify-plan", K, *V, "--step", 'grant_role("bob")'], "invalid_goal"),
        ("ゴールの引数の数", ["infer", 'deny("a", "b")', K, *V], "invalid_goal"),
        ("ない鍵", ["infer", 'deny("req1")', K, *V, "--sign", os.path.join(td, "none.hex")], "invalid_input"),
        ("ない記録の撤回", ["store", "retract", db, "99999"], "invalid_input"),
    ]:
        p = subprocess.run([D, *args, "--json"], capture_output=True, text=True)
        got = json.loads(p.stdout)["error"]["code"] if p.stdout.strip().startswith("{") else None
        check(f"契約: {name} は {code}（内部エラーにしない）", got == code and p.returncode == 2, (p.returncode, got, p.stderr[-150:]))

exits = {
    "verify_plan NG → 1": (["verify-plan", K, *V, "--step", 'grant_role("bob", "admin")'], 1),
    "verify_plan 回答しだい → 4": (["verify-plan", K, *V, "--step", 'execute("req4")'], 4),
    "verify_plan 未確認の仮定に依存 → 4": (["verify-plan", K, *V, "--step", 'execute("req4")', "-a", "change_rows=50"], 4),
    "verify_plan OK → 0": (["verify-plan", K, *V, "--step", 'enable_mfa("bob")'], 0),
    "audit のエラー → 1": (["audit", K, f"{S}/override", *V], 1),
    "infer が不成立でも → 0": (["infer", 'allow("req1")', K, *V], 0),
}
for name, (args, code) in exits.items():
    p = subprocess.run([D, *args], capture_output=True, text=True)
    check(f"契約: 終了コード {name}", p.returncode == code, (p.returncode, p.stderr[-200:]))

# ---------------------------------------------------------------- structured input and verdicts
def req(rid, who, act="read", env="prod", table="orders"):
    return {"pred": "request", "args": [rid, who, act, env, table]}


def verdict(goal, inp, *extra, expect):
    p = run("infer", goal, K, *V, "--input-json", "-", "--verdict", "--json", *extra, ok_codes=(expect,), stdin=json.dumps(inp))
    return json.loads(p.stdout)["result"]


inputs = {
    "allow": {"facts": [req("h1", "alice")], "source": "hook"},
    "deny": {"facts": [req("h2", "dave")]},
    "holes": {"facts": [req("h3", "bob", "write")]},
    "answered": {"facts": [req("h3", "bob", "write")], "answers": {"has_incident": True, "oncall_ok": True}},
    "assumed": {"assumptions": [{**req("h4", "alice"), "reason": "推定"}]},
}
r = verdict('allow("h1")', inputs["allow"], expect=0)
check("入力: 標準入力の事実で判定 allow / 終了コード 0", r["verdict"] == "allow" and r["unanswered_holes"] == [], r)
r = verdict('allow("h2")', inputs["deny"], expect=1)
check("入力: 凍結アカウントの依頼は deny / 1", r["verdict"] == "deny", r)
r = verdict('allow("h3")', inputs["holes"], expect=4)
check("入力: hole しだいなら needs_confirmation / 4（未回答の hole つき）", r["verdict"] == "needs_confirmation" and "?has_incident" in r["unanswered_holes"], r)
r = verdict('allow("h3")', inputs["answered"], expect=0)
check("入力: answers で hole に答えると allow", r["verdict"] == "allow", r)
r = verdict('allow("h4")', inputs["assumed"], expect=4)
check("入力: 未確認の仮定に依存すると needs_confirmation", r["verdict"] == "needs_confirmation" and r["requires_confirmation"], r)
r = verdict('allow("h3")', inputs["holes"], "-a", "has_incident=true", "-a", "oncall_ok=true", expect=0)
check("入力: コマンドラインの回答も併用できる", r["verdict"] == "allow", r)
with tempfile.TemporaryDirectory() as td:
    neg = os.path.join(td, "neg.daigo")
    with open(neg, "w", encoding="utf-8") as f:
        f.write("module t.neg @version(\"1.0.0\")\nexport ok, known, item\npred item(x: str)\npred known(x: str)\n"
                "rule r_unknown [authority: team_rule]: unknown(X) when item(X) unless known(X)\n"
                "rule r_ok [authority: team_rule]: ok(X) when item(X) unless unknown(X)\n")
    p = run("infer", 'ok("a")', neg, "--input-json", "-", "--verdict", "--json", ok_codes=(4,),
            stdin=json.dumps({"facts": [{"pred": "item", "args": ["a"]}], "assumptions": [{"pred": "known", "args": ["a"]}]}))
    r = json.loads(p.stdout)["result"]
    check("入力: 仮定が unless を打ち消すだけでも needs_confirmation", r["verdict"] == "needs_confirmation" and r["requires_confirmation"], r)
if SCHEMAS:
    bad = [k for k, v in inputs.items() if not SCHEMAS["input"].is_valid(v)]
    check("入力: 入力の例は input.schema.json に合う", not bad, bad)
v = json.loads(run("verify-plan", K, *V, "--step", 'grant_role("bob", "admin")', "--verdict", "--json", ok_codes=(1,)).stdout)["result"]
check("判定: verify-plan --verdict は違反した制約を返す", v["verdict"] == "deny" and v["violations"] == ["sec.core.c_admin_mfa"] and v["failed_at"] == 1, v)
p = run("infer", 'allow("h1")', K, *V, "--input-json", "-", "--verdict", ok_codes=(0,), stdin=json.dumps(inputs["allow"]))
check("判定: 人向けの表示", p.stdout.startswith("verdict: allow (allowed)"), p.stdout)

for name, inp, code in [
    ("ルールで導かれる述語は書けない", {"facts": [{"pred": "allow", "args": ["h9"]}]}, "invalid_input"),
    ("外部データの述語は書けない", {"facts": [{"pred": "batch_running", "args": ["orders"]}]}, "invalid_input"),
    ("型に合わない値は誤り", {"facts": [req("h9", "alice", "delete")]}, "invalid_input"),
    ("引数の数の誤り", {"facts": [{"pred": "request", "args": ["h9"]}]}, "invalid_input"),
    ("知らない欄は誤り", {"fact": []}, "invalid_input"),
    ("hole への回答の誤り", {"answers": {"change_rows": "many"}}, "invalid_answer"),
]:
    p = run("infer", 'allow("h9")', K, *V, "--input-json", "-", "--json", ok_codes=(2,), stdin=json.dumps(inp))
    check(f"入力: {name}（{code}）", json.loads(p.stdout)["error"]["code"] == code, p.stdout)
check("入力: diff では使えない（usage）", code_of("diff", K, "--new", NEW, *V, "--input-json", "x.json", expect=2) == "usage")

with tempfile.TemporaryDirectory() as td:
    f = os.path.join(td, "in.json")
    with open(f, "w", encoding="utf-8") as fh:
        json.dump(inputs["deny"], fh)
    out = json.loads(run("infer", 'allow("h2")', K, *V, "--input-json", f, "--verdict", "--receipt", "--state", td, "--json", ok_codes=(1,)).stdout)
    check("入力: ファイルからも読める", out["result"]["verdict"] == "deny", out["result"])
    os.remove(f)
    rp = run("replay", out["receipt_path"], "--state", td, "--json")
    check("入力: Receipt は入力ファイルなしで再生できる", json.loads(rp.stdout)["result"]["ok"], rp.stdout)
    p = run("run", K, "packs/iam_guard/queries.daigo", *V, "--input-json", "-", "--json", ok_codes=(0, 1, 4), stdin=json.dumps(inputs["allow"]))
    check("入力: run でも全照会に同じ入力を使う", len(json.loads(p.stdout)["result"]["results"]) > 1)

# ---------------------------------------------------------------- language of human-facing output
def same_shape(a, b):
    """Equal except for string values: the language changes text, never structure."""
    if isinstance(a, dict):
        return isinstance(b, dict) and a.keys() == b.keys() and all(same_shape(a[k], b[k]) for k in a)
    if isinstance(a, list):
        return isinstance(b, list) and len(a) == len(b) and all(same_shape(x, y) for x, y in zip(a, b))
    return isinstance(b, str) if isinstance(a, str) else a == b


JA = {"DAIGO_LANG": "ja"}
p = run("infer", 'allow("h1")', K, *V, "--input-json", "-", "--verdict", "--lang", "ja", stdin=json.dumps(inputs["allow"]))
check("言語: --lang ja で日本語の表示", p.stdout.startswith("判定: allow（許可）"), p.stdout)
p = run("infer", 'allow("h1")', K, *V, "--input-json", "-", "--verdict", stdin=json.dumps(inputs["allow"]), env=JA)
check("言語: DAIGO_LANG=ja でも日本語", p.stdout.startswith("判定: allow（許可）"), p.stdout)
p = run("infer", 'allow("h1")', K, *V, "--input-json", "-", "--verdict", "--lang=en", stdin=json.dumps(inputs["allow"]), env=JA)
check("言語: --lang は DAIGO_LANG より優先", p.stdout.startswith("verdict: allow (allowed)"), p.stdout)
p = run("infer", 'allow("h1")', K, *V, "--input-json", "-", "--verdict", stdin=json.dumps(inputs["allow"]), env={"DAIGO_LANG": ""})
check("言語: 既定は英語", p.stdout.startswith("verdict: allow (allowed)"), p.stdout)
p = run("verify-plan", K, *V, "--step", 'execute("req1", "x")', "--lang", "ja", ok_codes=(2,))
check("言語: エラーも日本語（コードは同じ）", "エラー（invalid_goal）" in p.stderr and "引数は 1 個" in p.stderr, p.stderr)
p = run("--lang", "ja", "infer", "--help")
check("言語: --help も日本語", "演繹" in p.stdout and "--lang" in p.stdout, p.stdout[:300])
p = run("infer", "--help")
check("言語: --help は既定で英語", "deduction" in p.stdout and "--lang" in p.stdout, p.stdout[:300])
p = subprocess.run([D, "infer", "x", K, "--lang", "de"], capture_output=True, text=True)
check("言語: 知らない言語は usage エラー", p.returncode == 2, (p.returncode, p.stderr))
for name, args in [
    ("infer", ["infer", 'deny("req1")', K, *V]),
    ("abduce", ["abduce", 'allow("req4")', K, *V]),
    ("diagnose", ["diagnose", K, f"{S}/conflict", *V]),
    ("diagnose why-not", ["diagnose", "--goal", 'allow("req5")', K, *V]),
    ("audit", ["audit", K, *V]),
    ("verify_plan", ["verify-plan", K, *V, "--step", 'release_hold("dave")', "--step", 'execute("req3")']),
    ("plan", ["plan", 'sec.admin("bob")', K, *V]),
    ("diff", ["diff", K, "--new", NEW, *V]),
    ("run", ["run", K, "packs/iam_guard/queries.daigo", *V]),
    ("verdict", ["verify-plan", K, *V, "--step", 'grant_role("bob", "admin")', "--verdict"]),
    ("error", ["infer", "nope(X)", K]),
]:
    pe = run(*args, "--json", ok_codes=(0, 1, 2, 4))
    pj = run(*args, "--json", "--lang", "ja", ok_codes=(0, 1, 2, 4))
    te, tj = run(*args, ok_codes=(0, 1, 2, 4)), run(*args, "--lang", "ja", ok_codes=(0, 1, 2, 4))
    jp = any("\u3040" <= c <= "\u30ff" for c in tj.stdout + tj.stderr)
    check(f"言語: {name} の JSON は言語で形が変わらない（ja も schemas に合う）", same_shape(json.loads(pe.stdout), json.loads(pj.stdout)) and pe.returncode == pj.returncode, name)
    check(f"言語: {name} の人向け表示は en / ja とも出る", te.returncode == tj.returncode == pe.returncode and (te.stdout or te.stderr) and jp, (te.stdout[:200], tj.stdout[:200]))
with tempfile.TemporaryDirectory() as td:
    out = json.loads(run("verify-plan", K, *V, "--step", 'grant_role("bob", "admin")', "--receipt", "--state", td, "--json", "--lang", "ja", ok_codes=(1,)).stdout)
    rp = json.loads(run("replay", out["receipt_path"], "--state", td, "--json").stdout)["result"]
    check("言語: 日本語で発行した Receipt を英語で再生できる", rp["ok"] and rp["result_match"] and rp["proof_match"], rp)
    out = json.loads(run("verify-plan", K, *V, "--step", 'grant_role("bob", "admin")', "--receipt", "--state", td, "--json", ok_codes=(1,)).stdout)
    rp = json.loads(run("replay", out["receipt_path"], "--state", td, "--json", "--lang", "ja").stdout)["result"]
    check("言語: 英語で発行した Receipt を日本語で再生できる", rp["ok"] and rp["result_match"] and rp["proof_match"], rp)
init = {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "0"}}}
for lang, word in [("en", "deterministic reasoning kernel"), ("ja", "決定論的な推論カーネル")]:
    p = subprocess.run([D, "serve", "--mcp", K, *V, "--lang", lang], input=json.dumps(init) + "\n" + json.dumps({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}) + "\n", capture_output=True, text=True, timeout=120)
    msgs = [json.loads(x) for x in p.stdout.splitlines() if x.strip()]
    tools = next(m for m in msgs if m.get("id") == 2)["result"]["tools"]
    check(f"言語: MCP の instructions と説明も {lang}", word in msgs[0]["result"].get("instructions", "") and all(t["description"] for t in tools), msgs[0]["result"].get("instructions"))

# snapshots: the JSON of these commands must not change unless the schema version changes
SNAP = "tests/snapshots"
snaps = {
    "infer": ["infer", 'deny("req1")', K, *V],
    "abduce": ["abduce", 'allow("req4")', K, *V],
    "diagnose": ["diagnose", K, f"{S}/conflict", *V],
    "audit": ["audit", K, *V],
    "verify_plan": ["verify-plan", K, *V, "--step", 'grant_role("bob", "admin")'],
    "plan": ["plan", 'sec.admin("bob")', K, *V],
    "diff": ["diff", K, "--new", NEW, *V],
    "run": ["run", K, "packs/iam_guard/queries.daigo", *V],
    "verdict": ["verify-plan", K, *V, "--step", 'grant_role("bob", "admin")', "--verdict"],
    "error": ["infer", "nope(X)", K],
}
os.makedirs(SNAP, exist_ok=True)
for name, args in snaps.items():
    p = subprocess.run([D, *args, "--json"], capture_output=True, text=True)
    got = json.loads(p.stdout)
    path = os.path.join(SNAP, f"{name}.json")
    if os.environ.get("UPDATE_SNAPSHOTS") or not os.path.exists(path):
        with open(path, "w", encoding="utf-8") as f:
            f.write(json.dumps(got, ensure_ascii=False, indent=2, sort_keys=True) + "\n")
    want = json.load(open(path, encoding="utf-8"))
    check(f"契約: スナップショット {name} が一致", got == want, f"UPDATE_SNAPSHOTS=1 で更新できます（{path}）")
    validate(got, args)

if SCHEMAS is None:
    check("契約: jsonschema（Python）があること", False, "pip install jsonschema")
else:
    check(f"契約: --json の出力 {schema_checked[0]} 件がすべてスキーマに合う", not schema_errors, schema_errors[:5])

failed = [n for n, ok in results if not ok]
print(f"\n{len(results) - len(failed)}/{len(results)} 件成功")
sys.exit(1 if failed else 0)

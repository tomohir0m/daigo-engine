//! Human-readable rendering of operation results, in the language of `--lang`.

use daigo_engine::lang::ls;
use daigo_engine::l;
use serde_json::Value as J;

fn s<'a>(v: &'a J, k: &str) -> &'a str {
    v.get(k).and_then(|x| x.as_str()).unwrap_or("")
}

fn arr<'a>(v: &'a J, k: &str) -> Vec<&'a J> {
    v.get(k).and_then(|x| x.as_array()).map(|a| a.iter().collect()).unwrap_or_default()
}

fn strs(v: &J, k: &str) -> Vec<String> {
    arr(v, k).iter().filter_map(|x| x.as_str().map(String::from)).collect()
}

fn src_text(n: &J) -> String {
    match n.get("src") {
        Some(src) => {
            let mut t = l!(" source {}" / " 出典 {}", s(src, "source_id"));
            let loc = s(src, "location");
            if !loc.is_empty() {
                t.push_str(&format!("{}{loc}", if loc.starts_with('#') { "" } else { "#" }));
            }
            t
        }
        None => String::new(),
    }
}

pub fn proof(n: &J, indent: usize, out: &mut String) {
    let pad = "  ".repeat(indent);
    let atom = s(n, "atom").replace("__pre.", ls("precondition ", "前提 "));
    let line = match s(n, "by") {
        "fact" => l!("{atom}  <- fact{}{}" / "{atom}  ← 事実{}{}", src_text(n), n.get("valid").map(|v| l!(" valid {}..{}" / " 有効 {}〜{}", s(v, "from"), s(v, "to"))).unwrap_or_default()),
        "assume" => l!(
            "{atom}  <- assumption ({}{}){}" / "{atom}  ← 仮定（{}{}）{}",
            if n.get("confirmed") == Some(&J::Bool(true)) { ls("confirmed", "確認済み") } else { ls("unconfirmed", "未確認") },
            if s(n, "reason").is_empty() { String::new() } else { l!(", {}" / "、{}", s(n, "reason")) },
            src_text(n)
        ),
        "external" => l!("{atom}  <- external {}{}" / "{atom}  ← 外部取得 {}{}", s(n, "via"), if s(n, "fetched_at").is_empty() { String::new() } else { l!(" ({})" / "（{}）", s(n, "fetched_at")) }),
        "rule" if s(n, "atom").starts_with("__pre.") => l!("{atom}  <- precondition of action {}{}" / "{atom}  ← 行動 {} の前提{}", s(n, "id").trim_end_matches(".pre"), src_text(n)),
        "rule" | "bridge" => l!(
            "{atom}  <- {}rule {} [{}{}]{}" / "{atom}  ← {}ルール {} [{}{}]{}",
            if n.get("sealed") == Some(&J::Bool(true)) { "sealed " } else { "" },
            s(n, "id"),
            s(n, "authority"),
            n.get("priority").and_then(|p| p.as_i64()).map(|p| l!(", priority {p}" / ", 優先度 {p}")).unwrap_or_default(),
            src_text(n)
        ),
        "constraint" => l!("{atom}  <- constraint {}{}" / "{atom}  ← 制約 {}{}", s(n, "id"), src_text(n)),
        "unless" => format!("{atom}"),
        "asp" => l!("{atom}  <- stable model (ASP)" / "{atom}  ← 安定モデル（ASP）"),
        "cycle" => l!("{atom}  (cycle, omitted)" / "{atom}  （循環のため省略）"),
        "truncated" => l!("{atom}  (too deep, omitted)" / "{atom}  （深いため省略）"),
        other => format!("{atom} ({other})"),
    };
    out.push_str(&format!("{pad}{line}\n"));
    for c in strs(n, "conditions") {
        out.push_str(&l!("{pad}  - condition {c}\n" / "{pad}  ・条件 {c}\n"));
    }
    for u in strs(n, "unless_absent") {
        out.push_str(&l!("{pad}  - no exception: {u} does not hold\n" / "{pad}  ・例外なし: {u} は成り立たない\n"));
    }
    for c in arr(n, "children") {
        proof(c, indent + 1, out);
    }
}

fn outcome(o: &J) -> String {
    let holds = o.get("goal_holds") == Some(&J::Bool(true));
    let mut t = if holds { l!("holds ({})" / "成り立つ（{}）", strs(o, "instances").join(", ")) } else { ls("does not hold", "成り立たない").to_string() };
    if o.get("requires_confirmation") == Some(&J::Bool(true)) {
        t.push_str(ls(" (depends on unconfirmed assumptions)", " ※未確認の仮定に依存"));
    }
    let v = strs(o, "violations");
    if !v.is_empty() {
        t.push_str(&l!(" / hard constraint violations: {}" / " ／ 絶対制約違反: {}", v.join(", ")));
    }
    t
}

fn tree(n: &J, indent: usize, out: &mut String) {
    let pad = "  ".repeat(indent);
    match s(n, "node") {
        "ask" => {
            out.push_str(&l!("{pad}ask {}\n" / "{pad}{} を聞く\n", s(n, "hole")));
            for b in arr(n, "branches") {
                let ex = s(b, "example");
                let ans = s(b, "answer");
                let shown = if ex.is_empty() || ex == ans { ans.to_string() } else { l!("{ans} (e.g. {ex})" / "{ans}（例 {ex}）") };
                let next = b.get("next").unwrap();
                if s(next, "node") == "outcome" {
                    out.push_str(&format!("{pad}  {shown} → {}\n", outcome(next.get("outcome").unwrap())));
                } else {
                    out.push_str(&format!("{pad}  {shown} →\n"));
                    tree(next, indent + 2, out);
                }
            }
        }
        "outcome" => out.push_str(&format!("{pad}{}\n", outcome(n.get("outcome").unwrap()))),
        "mixed" => {
            out.push_str(&l!("{pad}depends on the combined answers:\n" / "{pad}答えの組み合わせの値しだい:\n"));
            for o in arr(n, "outcomes") {
                out.push_str(&format!("{pad}  - {}\n", outcome(o)));
            }
        }
        _ => {}
    }
}

pub fn infer(r: &J) -> String {
    let mut o = String::new();
    let holds = match s(r, "holds") {
        "true" => ls("holds", "成り立つ"),
        "false" => ls("does not hold", "成り立たない"),
        "some_models" => ls("holds only in some stable models", "一部の安定モデルでだけ成り立つ"),
        _ => ls("unknown (depends on unanswered holes)", "不明（未回答の hole しだい）"),
    };
    o.push_str(&l!("goal {}: {holds}\n" / "ゴール {} は {holds}\n", s(r, "goal")));
    for row in arr(r, "rows") {
        let tag = match s(row, "truth") {
            "true" => ls("holds", "成り立つ"),
            "some_models" => ls("holds in some stable models", "一部の安定モデルで成り立つ"),
            _ => ls("depends on answers", "回答しだい"),
        };
        let conf = if row.get("requires_confirmation") == Some(&J::Bool(true)) { ls(" (needs confirmation: depends on unconfirmed assumptions)", "（未確認の仮定に依存するため要確認）") } else { "" };
        o.push_str(&format!("\n[{tag}] {}{conf}\n", s(row, "instance")));
        proof(row.get("proof").unwrap(), 1, &mut o);
    }
    let v = arr(r, "violations");
    if v.is_empty() {
        o.push_str(ls("\nconstraint violations: none\n", "\n制約違反: なし\n"));
    } else {
        o.push_str(ls("\nconstraint violations:\n", "\n制約違反:\n"));
        for x in v {
            let kind = if x.get("hard") == Some(&J::Bool(true)) { ls("hard", "絶対") } else { ls("soft", "優先") };
            let truth = if s(x, "truth") == "true" { "" } else { ls(" (depends on answers)", "（回答しだい）") };
            o.push_str(&format!("  [{kind}] {}{truth}\n", s(x, "instance")));
            proof(x.get("proof").unwrap(), 2, &mut o);
        }
    }
    let u = strs(r, "unanswered_holes");
    if !u.is_empty() {
        o.push_str(&l!("unanswered holes: {}\n" / "未回答の hole: {}\n", u.join(", ")));
    }
    if !s(r, "partial_reason").is_empty() {
        o.push_str(&l!("partial result: {}\n" / "途中結果: {}\n", s(r, "partial_reason")));
    }
    o
}

pub fn abduce(r: &J) -> String {
    let mut o = l!("goal {}\n" / "ゴール {}\n", s(r, "goal"));
    if let Some(m) = r.get("resolved").and_then(|x| x.as_object()) {
        for (k, v) in m {
            o.push_str(&l!("from resolver: {k} = {}\n" / "resolver で取得: {k} = {}\n", v.as_str().unwrap_or("")));
        }
    }
    if r.get("determined") == Some(&J::Bool(true)) {
        o.push_str(&l!("decided without questions: {}\n" / "質問なしで決まります: {}\n", outcome(r.get("outcome").unwrap())));
    } else {
        o.push_str(&l!("not decided yet. Ask in this order (worst-case question cost {}):\n" / "結論はまだ決まりません。次の順に聞いてください（最悪の場合の質問コスト {}）:\n", r.get("worst_case_cost").and_then(|x| x.as_i64()).unwrap_or(0)));
        if r.get("heuristic") == Some(&J::Bool(true)) {
            o.push_str(ls("  (more than 10 holes matter, so this order is a greedy approximation and its cost may not be minimal)\n", "  （関係する hole が 10 個を超えるため、この順序は貪欲法による近似で、コストが最小とは限りません）\n"));
        }
        for (i, q) in arr(r, "questions").iter().enumerate() {
            o.push_str(&l!("  {}. {} ({}, cost {}) {}\n" / "  {}. {}（{}、コスト {}）{}\n", i + 1, s(q, "hole"), s(q, "ty"), q.get("cost").and_then(|x| x.as_i64()).unwrap_or(1), s(q, "prompt")));
        }
        o.push_str(ls("branches:\n", "分岐:\n"));
        if let Some(t) = r.get("tree") {
            tree(t, 1, &mut o);
        }
    }
    let un = strs(r, "unneeded");
    if !un.is_empty() {
        o.push_str(&l!("not needed (they do not affect the conclusion): {}\n" / "結論に影響しないので聞かなくてよい: {}\n", un.join(", ")));
    }
    if !s(r, "partial_reason").is_empty() {
        o.push_str(&l!("partial result: {}\n" / "途中結果: {}\n", s(r, "partial_reason")));
    }
    o
}

fn items(v: &[&J]) -> String {
    v.iter().map(|i| format!("{} {}", s(i, "kind"), s(i, "text"))).collect::<Vec<_>>().join(ls(" + ", " ＋ "))
}

fn corrections(v: &[&J], o: &mut String, pad: &str) {
    for (i, c) in v.iter().enumerate() {
        let rm = arr(c, "remove");
        let what = if rm.is_empty() { ls("nothing to remove", "何も取り除かなくてよい").to_string() } else { l!("remove: {}" / "取り除く: {}", rm.iter().map(|x| format!("{} [{}]", s(x, "text"), s(x, "id"))).collect::<Vec<_>>().join(ls(", ", "、"))) };
        o.push_str(&l!("{pad}{}. {what} (cost {})\n" / "{pad}{}. {what}（コスト {}）\n", i + 1, c.get("cost").and_then(|x| x.as_i64()).unwrap_or(0)));
    }
}

pub fn diagnose(r: &J) -> String {
    let mut o = String::new();
    if r.get("consistent") == Some(&J::Bool(true)) {
        o.push_str(ls("no hard constraint violations\n", "絶対制約の違反はありません\n"));
    } else {
        o.push_str(ls("hard constraint violations found\n", "絶対制約の違反があります\n"));
        for c in arr(r, "conflicts") {
            o.push_str(&l!("\nviolation {}\n  minimal unsatisfiable subset: {}\n  proof:\n" / "\n違反 {}\n  最小矛盾集合: {}\n  証明:\n", s(c, "violation"), items(&arr(c, "mus"))));
            proof(c.get("proof").unwrap(), 2, &mut o);
        }
        o.push_str(ls("\nminimal repairs:\n", "\n最小の修正案:\n"));
        corrections(&arr(r, "corrections"), &mut o, "  ");
    }
    let soft = strs(r, "soft_violations");
    if !soft.is_empty() {
        o.push_str(&l!("unsatisfied soft constraints: {}\n" / "満たしていない優先制約: {}\n", soft.join(", ")));
    }
    if let Some(g) = r.get("goal") {
        let h = match s(g, "holds") {
            "true" => ls("holds", "成り立つ"),
            "false" => ls("does not hold", "成り立たない"),
            _ => ls("unknown (depends on unanswered holes)", "不明（未回答の hole しだい）"),
        };
        o.push_str(&l!("\ngoal {}: {h}\n" / "\nゴール {} は {h}\n", s(g, "goal")));
        for a in arr(g, "why_not") {
            o.push_str(&l!("  {}: stops at {} — {}\n" / "  {}: {} で止まる — {}\n", s(a, "rule"), s(a, "stopped_at"), s(a, "reason")));
            for b in arr(a, "blockers") {
                proof(b, 3, &mut o);
            }
        }
        let cs = arr(g, "corrections");
        if g.get("removal_insufficient") == Some(&J::Bool(true)) {
            o.push_str(ls("  removing items is not enough (facts or answers are missing)\n", "  取り除くだけでは成り立ちません（足りない事実や回答があります）\n"));
        } else if !cs.is_empty() {
            o.push_str(ls("  minimal repairs that make it hold:\n", "  成り立たせる最小の修正案:\n"));
            corrections(&cs, &mut o, "    ");
        }
    }
    let u = strs(r, "unanswered_holes");
    if !u.is_empty() {
        o.push_str(&l!("unanswered holes: {}\n" / "未回答の hole: {}\n", u.join(", ")));
    }
    if !s(r, "partial_reason").is_empty() {
        o.push_str(&l!("partial result: {}\n" / "途中結果: {}\n", s(r, "partial_reason")));
    }
    o
}

pub fn audit(r: &J) -> String {
    let mut o = String::new();
    let st = r.get("stats").unwrap();
    let n = |k: &str| st.get(k).and_then(|x| x.as_u64()).unwrap_or(0);
    o.push_str(&l!(
        "audit (valid at {}): modules {}, facts {}, rules {}, constraints {}, assumptions {}, holes {}\n" / "監査（有効時点 {}）: モジュール {}、事実 {}、ルール {}、制約 {}、仮定 {}、hole {}\n",
        s(r, "valid_at"),
        n("modules"),
        n("facts"),
        n("rules"),
        n("constraints"),
        n("assumes"),
        n("holes")
    ));
    for f in arr(r, "findings") {
        let mark = match s(f, "severity") {
            "error" => ls("error", "エラー"),
            "warning" => ls("warning", "警告"),
            _ => ls("info", "情報"),
        };
        o.push_str(&format!("  [{mark}] {}\n", s(f, "message")));
    }
    o.push_str(&l!("errors: {}, warnings: {}\n" / "エラー {} 件、警告 {} 件\n", r.get("errors").and_then(|x| x.as_u64()).unwrap_or(0), r.get("warnings").and_then(|x| x.as_u64()).unwrap_or(0)));
    o
}

pub fn diff(r: &J) -> String {
    let mut o = String::new();
    let side = |k: &str| -> String {
        let v = &r[k];
        let mut t = l!("valid at {}" / "有効時点 {}", s(v, "valid_at"));
        if !s(v, "known_at").is_empty() {
            t.push_str(&l!(", known at {}" / "、記録時刻 {}", s(v, "known_at")));
        }
        t
    };
    o.push_str(&l!("Impact Diff\n  old: {}\n  new: {}\n" / "Impact Diff\n  旧: {}\n  新: {}\n", side("old"), side("new")));
    let added = strs(&r["statements"], "added");
    let removed = strs(&r["statements"], "removed");
    if !added.is_empty() || !removed.is_empty() {
        o.push_str(&l!("\nchanged statements ({} added, {} removed):\n" / "\n変わった文（追加 {}、削除 {}）:\n", added.len(), removed.len()));
        for x in &removed {
            o.push_str(&format!("  - {}\n", x.replace('\n', "\n    ")));
        }
        for x in &added {
            o.push_str(&format!("  + {}\n", x.replace('\n', "\n    ")));
        }
    }
    let now = strs(&r["time"], "now_effective");
    let gone = strs(&r["time"], "no_longer_effective");
    if !now.is_empty() || !gone.is_empty() {
        o.push_str(ls("\ndifferences by validity period:\n", "\n有効期間による違い:\n"));
        for x in &now {
            o.push_str(&l!("  takes effect: {x}\n" / "  施行 {x}\n"));
        }
        for x in &gone {
            o.push_str(&l!("  expires: {x}\n" / "  失効 {x}\n"));
        }
    }
    let conc = |t: &str| match t {
        "true" => ls("holds", "成り立つ"),
        "false" => ls("does not hold", "成り立たない"),
        "some_models" => ls("some stable models", "一部の安定モデル"),
        _ => ls("depends on answers", "回答しだい"),
    };
    let viol = |t: &str| match t {
        "true" => ls("violated", "違反"),
        "false" => ls("not violated", "違反なし"),
        "some_models" => ls("violated in some stable models", "一部の安定モデルで違反"),
        _ => ls("violated depending on answers", "回答しだいで違反"),
    };
    let changes = arr(r, "changes");
    if changes.is_empty() {
        o.push_str(&l!("\nno change in conclusions or constraint violations ({} compared)\n" / "\n結論と制約違反に変化はありません（{} 件を比較）\n", r["unchanged"].as_u64().unwrap_or(0)));
    } else {
        o.push_str(&l!("\nchanges: {} (unchanged: {}):\n" / "\n変化 {} 件（変わらなかったもの {} 件）:\n", changes.len(), r["unchanged"].as_u64().unwrap_or(0)));
        for c in changes {
            let is_v = s(c, "kind") == "violation";
            let label = |t: &str| if is_v { viol(t) } else { conc(t) };
            let kind = if is_v { if c["hard"].as_bool() == Some(true) { ls("[hard constraint] ", "[絶対制約] ") } else { ls("[soft constraint] ", "[優先制約] ") } } else { "" };
            o.push_str(&format!("  [{} → {}] {kind}{}\n", label(s(c, "old")), label(s(c, "new")), s(c, "instance")));
            if let Some(p) = c.get("proof_new") {
                o.push_str(ls("    new proof:\n", "    新しい根拠:\n"));
                proof(p, 3, &mut o);
            }
            if let Some(p) = c.get("proof_old") {
                o.push_str(ls("    old proof:\n", "    以前の根拠:\n"));
                proof(p, 3, &mut o);
            }
        }
    }
    let holes = strs(r, "unanswered_holes");
    if !holes.is_empty() {
        o.push_str(&l!("unanswered holes: {}\n" / "未回答の hole: {}\n", holes.join(", ")));
    }
    if !s(r, "partial_reason").is_empty() {
        o.push_str(&l!("stopped early: {}\n" / "途中で打ち切りました: {}\n", s(r, "partial_reason")));
    }
    o
}

fn why_not_lines(v: &[&J], pad: &str, o: &mut String) {
    for a in v {
        let at = s(a, "stopped_at");
        if at.is_empty() {
            o.push_str(&format!("{pad}{}: {}\n", s(a, "rule"), s(a, "reason")));
        } else {
            o.push_str(&l!("{pad}{}: stops at {} — {}\n" / "{pad}{}: {} で止まる — {}\n", s(a, "rule"), at.replace("__pre.", ls("precondition ", "前提 ")), s(a, "reason")));
        }
        for b in arr(a, "blockers") {
            proof(b, pad.len() / 2 + 1, o);
        }
    }
}

pub fn verify_plan(r: &J) -> String {
    let mut o = String::new();
    let verdict = match s(r, "verdict") {
        "ok" => ls("OK (safe to run)", "OK（実行してよい）"),
        "ng" => ls("NG (do not run)", "NG（実行してはいけない）"),
        _ => ls("undecided (depends on answers)", "未確定（回答しだい）"),
    };
    o.push_str(&l!("plan check: {verdict}\n" / "行動列の検証: {verdict}\n"));
    if !s(r, "reason").is_empty() {
        o.push_str(&l!("  reason: {}\n" / "  理由: {}\n", s(r, "reason")));
    }
    let init = strs(r, "initial_violations");
    if !init.is_empty() {
        o.push_str(&l!("  (violations already present at the start: {})\n" / "  （開始時点ですでにある違反: {}）\n", init.join(ls(", ", "、"))));
    }
    for st in arr(r, "steps") {
        let pre = match s(st, "pre") {
            "true" => ls("precondition holds", "前提 成り立つ"),
            "false" => ls("precondition does not hold", "前提 成り立たない"),
            _ => ls("precondition depends on answers", "前提 回答しだい"),
        };
        o.push_str(&l!("\nstep {}: {} (cost {}) — {pre}{}\n" / "\n手順 {}: {}（コスト {}） — {pre}{}\n", st["step"], s(st, "call"), st["cost"], if st["requires_confirmation"] == J::Bool(true) { ls(" (depends on unconfirmed assumptions)", " ※未確認の仮定に依存") } else { "" }));
        if let Some(p) = st.get("proof") {
            proof(p, 2, &mut o);
        }
        why_not_lines(&arr(st, "why_not"), "    ", &mut o);
        for x in strs(st, "removed") {
            o.push_str(&format!("    - {x}\n"));
        }
        for x in strs(st, "added") {
            o.push_str(&format!("    + {x}\n"));
        }
        for v in arr(st, "new_violations") {
            let tag = if s(v, "truth") == "true" { ls("new violation", "新たな違反") } else { ls("violated depending on answers", "回答しだいで違反") };
            o.push_str(&format!("    [{tag}] {}\n", s(v, "instance")));
            if let Some(p) = v.get("proof") {
                proof(p, 3, &mut o);
            }
        }
        for x in strs(st, "resolved_violations") {
            o.push_str(&l!("    [resolved] {x}\n" / "    [解消] {x}\n"));
        }
    }
    if let Some(g) = r.get("goal") {
        let h = match s(g, "holds") {
            "true" => ls("holds", "成り立つ"),
            "false" => ls("does not hold", "成り立たない"),
            _ => ls("depends on answers", "回答しだい"),
        };
        o.push_str(&l!("\ngoal {}: {h}\n" / "\nゴール {}: {h}\n", s(g, "goal")));
        if let Some(p) = g.get("proof") {
            proof(p, 1, &mut o);
        }
        why_not_lines(&arr(g, "why_not"), "  ", &mut o);
    }
    o.push_str(&l!("total cost {}\n" / "合計コスト {}\n", r["total_cost"]));
    let holes = strs(r, "unanswered_holes");
    if !holes.is_empty() {
        o.push_str(&l!("unanswered holes: {}\n" / "未回答の hole: {}\n", holes.join(", ")));
    }
    o
}

pub fn plan(r: &J) -> String {
    let mut o = String::new();
    if r["found"] == J::Bool(true) {
        let steps = strs(r, "steps");
        if steps.is_empty() {
            o.push_str(&l!("goal {} already holds\n" / "ゴール {} はすでに成り立っています\n", s(r, "goal")));
        } else {
            o.push_str(&l!("actions to reach goal {} (cost {}, {} states explored):\n" / "ゴール {} への行動列（コスト {}、{} 状態を調査）:\n", s(r, "goal"), r["cost"], r["explored"]));
            for (i, x) in steps.iter().enumerate() {
                o.push_str(&format!("  {}. {x}\n", i + 1));
            }
        }
        if let Some(t) = r.get("trace") {
            o.push_str("\n");
            o.push_str(&verify_plan(t));
        }
    } else {
        o.push_str(&l!("no actions reach goal {} ({} states explored)\n" / "ゴール {} への行動列は見つかりません（{} 状態を調査）\n", s(r, "goal"), r["explored"]));
        if !s(r, "reason").is_empty() {
            o.push_str(&format!("  {}\n", s(r, "reason")));
        }
    }
    o
}

pub fn verdict(v: &J) -> String {
    let label = match v["verdict"].as_str().unwrap_or("") {
        "allow" => ls("allowed", "許可"),
        "deny" => ls("denied", "拒否"),
        _ => ls("needs confirmation", "要確認"),
    };
    let mut o = l!("verdict: {} ({label})\nreason: {}\n" / "判定: {}（{label}）\n理由: {}\n", v["verdict"].as_str().unwrap_or(""), v["reason"].as_str().unwrap_or(""));
    let list = |k: &str| v[k].as_array().map(|a| a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(", ")).unwrap_or_default();
    if !list("violations").is_empty() {
        o.push_str(&l!("violated constraints: {}\n" / "違反する制約: {}\n", list("violations")));
    }
    if v["requires_confirmation"] != J::Bool(true) && !list("unanswered_holes").is_empty() {
        o.push_str(&l!("unanswered holes: {}\n" / "未回答の hole: {}\n", list("unanswered_holes")));
    }
    o
}

#[cfg(feature = "l3")]
pub fn ask(r: &J) -> String {
    let mut o = String::new();
    let tries = arr(r, "attempts");
    o.push_str(&l!("translation ({}, try {}: {})\n" / "翻訳（{}、{} 回目で{}）\n", s(r, "llm"), tries.len(), match s(r, "status") {
        "answered" => ls("done", "確定"),
        "unanswerable" => ls("judged out of scope", "範囲外と判定"),
        _ => ls("failed", "失敗"),
    }));
    for t in &tries {
        let errs = arr(t, "errors");
        if errs.is_empty() {
            continue;
        }
        o.push_str(&l!("  try {}: sent back\n" / "  {} 回目: 差し戻し\n", t["n"]));
        for e in errs {
            let c = strs(e, "candidates");
            o.push_str(&format!("    {}: {}{}\n", s(e, "at"), s(e, "message"), if c.is_empty() { String::new() } else { l!(" (candidates: {})" / "（候補: {}）", c.join(", ")) }));
        }
    }
    match s(r, "status") {
        "unanswerable" => o.push_str(&l!("cannot answer: {}\n" / "答えられません: {}\n", s(r, "reason"))),
        "translation_failed" => o.push_str(&l!("translation failed: {}\n" / "翻訳できませんでした: {}\n", s(r, "reason"))),
        _ => {}
    }
    if let Some(t) = r.get("translation") {
        o.push_str(&l!("  op: {} {}\n" / "  操作: {} {}\n", s(t, "op"), s(t, "goal")));
        for x in strs(t, "steps") {
            o.push_str(&l!("  step: {x}\n" / "  手順: {x}\n"));
        }
        for f in arr(t, "facts") {
            if s(f, "kind") == "known" {
                o.push_str(&l!("  fact (already known, not added): {}\n" / "  事実（既知のため追加せず）: {}\n", s(f, "atom")));
            } else if s(f, "kind") == "fact" {
                o.push_str(&l!("  fact: {}  evidence \"{}\"\n" / "  事実: {}  根拠「{}」\n", s(f, "atom"), s(f, "quote")));
            } else {
                o.push_str(&l!("  assumption (unconfirmed): {} — {}\n" / "  仮定（未確認）: {} — {}\n", s(f, "atom"), s(f, "reason")));
            }
        }
        for a in arr(t, "answers") {
            o.push_str(&l!("  answer: ?{} = {}  evidence \"{}\"\n" / "  回答: ?{} = {}  根拠「{}」\n", s(a, "hole"), a["value"], s(a, "quote")));
        }
        for a in arr(t, "suggested_answers") {
            o.push_str(&l!("  candidate answer (not used): ?{} = {} — {}\n" / "  回答の候補（使っていません）: ?{} = {} — {}\n", s(a, "hole"), a["value"], s(a, "why_not_applied")));
        }
    }
    o
}

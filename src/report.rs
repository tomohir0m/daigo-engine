//! Human-readable (Japanese) rendering of operation results.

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
            let mut t = format!(" 出典 {}", s(src, "source_id"));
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
    let atom = s(n, "atom");
    let line = match s(n, "by") {
        "fact" => format!("{atom}  ← 事実{}{}", src_text(n), n.get("valid").map(|v| format!(" 有効 {}〜{}", s(v, "from"), s(v, "to"))).unwrap_or_default()),
        "assume" => format!(
            "{atom}  ← 仮定（{}{}）{}",
            if n.get("confirmed") == Some(&J::Bool(true)) { "確認済み" } else { "未確認" },
            if s(n, "reason").is_empty() { String::new() } else { format!("、{}", s(n, "reason")) },
            src_text(n)
        ),
        "external" => format!("{atom}  ← 外部取得 {}{}", s(n, "via"), if s(n, "fetched_at").is_empty() { String::new() } else { format!("（{}）", s(n, "fetched_at")) }),
        "rule" | "bridge" => format!(
            "{atom}  ← {}ルール {} [{}{}]{}",
            if n.get("sealed") == Some(&J::Bool(true)) { "sealed " } else { "" },
            s(n, "id"),
            s(n, "authority"),
            n.get("priority").and_then(|p| p.as_i64()).map(|p| format!(", 優先度 {p}")).unwrap_or_default(),
            src_text(n)
        ),
        "constraint" => format!("{atom}  ← 制約 {}{}", s(n, "id"), src_text(n)),
        "unless" => format!("{atom}"),
        "asp" => format!("{atom}  ← 安定モデル（ASP）"),
        "cycle" => format!("{atom}  （循環のため省略）"),
        "truncated" => format!("{atom}  （深いため省略）"),
        other => format!("{atom} ({other})"),
    };
    out.push_str(&format!("{pad}{line}\n"));
    for c in strs(n, "conditions") {
        out.push_str(&format!("{pad}  ・条件 {c}\n"));
    }
    for u in strs(n, "unless_absent") {
        out.push_str(&format!("{pad}  ・例外なし: {u} は成り立たない\n"));
    }
    for c in arr(n, "children") {
        proof(c, indent + 1, out);
    }
}

fn outcome(o: &J) -> String {
    let holds = o.get("goal_holds") == Some(&J::Bool(true));
    let mut t = if holds { format!("成り立つ（{}）", strs(o, "instances").join(", ")) } else { "成り立たない".to_string() };
    if o.get("requires_confirmation") == Some(&J::Bool(true)) {
        t.push_str(" ※未確認の仮定に依存");
    }
    let v = strs(o, "violations");
    if !v.is_empty() {
        t.push_str(&format!(" ／ 絶対制約違反: {}", v.join(", ")));
    }
    t
}

fn tree(n: &J, indent: usize, out: &mut String) {
    let pad = "  ".repeat(indent);
    match s(n, "node") {
        "ask" => {
            out.push_str(&format!("{pad}{} を聞く\n", s(n, "hole")));
            for b in arr(n, "branches") {
                let ex = s(b, "example");
                let ans = s(b, "answer");
                let shown = if ex.is_empty() || ex == ans { ans.to_string() } else { format!("{ans}（例 {ex}）") };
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
            out.push_str(&format!("{pad}答えの組み合わせの値しだい:\n"));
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
        "true" => "成り立つ",
        "false" => "成り立たない",
        "some_models" => "一部の安定モデルでだけ成り立つ",
        _ => "不明（未回答の hole しだい）",
    };
    o.push_str(&format!("ゴール {} は {holds}\n", s(r, "goal")));
    for row in arr(r, "rows") {
        let tag = match s(row, "truth") {
            "true" => "成り立つ",
            "some_models" => "一部の安定モデルで成り立つ",
            _ => "回答しだい",
        };
        let conf = if row.get("requires_confirmation") == Some(&J::Bool(true)) { "（未確認の仮定に依存するため要確認）" } else { "" };
        o.push_str(&format!("\n[{tag}] {}{conf}\n", s(row, "instance")));
        proof(row.get("proof").unwrap(), 1, &mut o);
    }
    let v = arr(r, "violations");
    if v.is_empty() {
        o.push_str("\n制約違反: なし\n");
    } else {
        o.push_str("\n制約違反:\n");
        for x in v {
            let kind = if x.get("hard") == Some(&J::Bool(true)) { "絶対" } else { "優先" };
            let truth = if s(x, "truth") == "true" { "" } else { "（回答しだい）" };
            o.push_str(&format!("  [{kind}] {}{truth}\n", s(x, "instance")));
            proof(x.get("proof").unwrap(), 2, &mut o);
        }
    }
    let u = strs(r, "unanswered_holes");
    if !u.is_empty() {
        o.push_str(&format!("未回答の hole: {}\n", u.join(", ")));
    }
    if !s(r, "partial_reason").is_empty() {
        o.push_str(&format!("途中結果: {}\n", s(r, "partial_reason")));
    }
    o
}

pub fn abduce(r: &J) -> String {
    let mut o = format!("ゴール {}\n", s(r, "goal"));
    if let Some(m) = r.get("resolved").and_then(|x| x.as_object()) {
        for (k, v) in m {
            o.push_str(&format!("resolver で取得: {k} = {}\n", v.as_str().unwrap_or("")));
        }
    }
    if r.get("determined") == Some(&J::Bool(true)) {
        o.push_str(&format!("質問なしで決まります: {}\n", outcome(r.get("outcome").unwrap())));
    } else {
        o.push_str(&format!("結論はまだ決まりません。次の順に聞いてください（最悪の場合の質問コスト {}）:\n", r.get("worst_case_cost").and_then(|x| x.as_i64()).unwrap_or(0)));
        for (i, q) in arr(r, "questions").iter().enumerate() {
            o.push_str(&format!("  {}. {}（{}、コスト {}）{}\n", i + 1, s(q, "hole"), s(q, "ty"), q.get("cost").and_then(|x| x.as_i64()).unwrap_or(1), s(q, "prompt")));
        }
        o.push_str("分岐:\n");
        if let Some(t) = r.get("tree") {
            tree(t, 1, &mut o);
        }
    }
    let un = strs(r, "unneeded");
    if !un.is_empty() {
        o.push_str(&format!("結論に影響しないので聞かなくてよい: {}\n", un.join(", ")));
    }
    if !s(r, "partial_reason").is_empty() {
        o.push_str(&format!("途中結果: {}\n", s(r, "partial_reason")));
    }
    o
}

fn items(v: &[&J]) -> String {
    v.iter().map(|i| format!("{} {}", s(i, "kind"), s(i, "text"))).collect::<Vec<_>>().join(" ＋ ")
}

fn corrections(v: &[&J], o: &mut String, pad: &str) {
    for (i, c) in v.iter().enumerate() {
        let rm = arr(c, "remove");
        let what = if rm.is_empty() { "何も取り除かなくてよい".to_string() } else { format!("取り除く: {}", rm.iter().map(|x| format!("{} [{}]", s(x, "text"), s(x, "id"))).collect::<Vec<_>>().join("、")) };
        o.push_str(&format!("{pad}{}. {what}（コスト {}）\n", i + 1, c.get("cost").and_then(|x| x.as_i64()).unwrap_or(0)));
    }
}

pub fn diagnose(r: &J) -> String {
    let mut o = String::new();
    if r.get("consistent") == Some(&J::Bool(true)) {
        o.push_str("絶対制約の違反はありません\n");
    } else {
        o.push_str("絶対制約の違反があります\n");
        for c in arr(r, "conflicts") {
            o.push_str(&format!("\n違反 {}\n  最小矛盾集合: {}\n  証明:\n", s(c, "violation"), items(&arr(c, "mus"))));
            proof(c.get("proof").unwrap(), 2, &mut o);
        }
        o.push_str("\n最小の修正案:\n");
        corrections(&arr(r, "corrections"), &mut o, "  ");
    }
    let soft = strs(r, "soft_violations");
    if !soft.is_empty() {
        o.push_str(&format!("満たしていない優先制約: {}\n", soft.join(", ")));
    }
    if let Some(g) = r.get("goal") {
        let h = match s(g, "holds") {
            "true" => "成り立つ",
            "false" => "成り立たない",
            _ => "不明（未回答の hole しだい）",
        };
        o.push_str(&format!("\nゴール {} は {h}\n", s(g, "goal")));
        for a in arr(g, "why_not") {
            o.push_str(&format!("  {}: {} で止まる — {}\n", s(a, "rule"), s(a, "stopped_at"), s(a, "reason")));
            for b in arr(a, "blockers") {
                proof(b, 3, &mut o);
            }
        }
        let cs = arr(g, "corrections");
        if g.get("removal_insufficient") == Some(&J::Bool(true)) {
            o.push_str("  取り除くだけでは成り立ちません（足りない事実や回答があります）\n");
        } else if !cs.is_empty() {
            o.push_str("  成り立たせる最小の修正案:\n");
            corrections(&cs, &mut o, "    ");
        }
    }
    let u = strs(r, "unanswered_holes");
    if !u.is_empty() {
        o.push_str(&format!("未回答の hole: {}\n", u.join(", ")));
    }
    if !s(r, "partial_reason").is_empty() {
        o.push_str(&format!("途中結果: {}\n", s(r, "partial_reason")));
    }
    o
}

pub fn audit(r: &J) -> String {
    let mut o = String::new();
    let st = r.get("stats").unwrap();
    let n = |k: &str| st.get(k).and_then(|x| x.as_u64()).unwrap_or(0);
    o.push_str(&format!(
        "監査（有効時点 {}）: モジュール {}、事実 {}、ルール {}、制約 {}、仮定 {}、hole {}\n",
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
            "error" => "エラー",
            "warning" => "警告",
            _ => "情報",
        };
        o.push_str(&format!("  [{mark}] {}\n", s(f, "message")));
    }
    o.push_str(&format!("エラー {} 件、警告 {} 件\n", r.get("errors").and_then(|x| x.as_u64()).unwrap_or(0), r.get("warnings").and_then(|x| x.as_u64()).unwrap_or(0)));
    o
}

pub fn diff(r: &J) -> String {
    let mut o = String::new();
    let side = |k: &str| -> String {
        let v = &r[k];
        let mut t = format!("有効時点 {}", s(v, "valid_at"));
        if !s(v, "known_at").is_empty() {
            t.push_str(&format!("、記録時刻 {}", s(v, "known_at")));
        }
        t
    };
    o.push_str(&format!("Impact Diff\n  旧: {}\n  新: {}\n", side("old"), side("new")));
    let added = strs(&r["statements"], "added");
    let removed = strs(&r["statements"], "removed");
    if !added.is_empty() || !removed.is_empty() {
        o.push_str(&format!("\n変わった文（追加 {}、削除 {}）:\n", added.len(), removed.len()));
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
        o.push_str("\n有効期間による違い:\n");
        for x in &now {
            o.push_str(&format!("  施行 {x}\n"));
        }
        for x in &gone {
            o.push_str(&format!("  失効 {x}\n"));
        }
    }
    let conc = |t: &str| match t {
        "true" => "成り立つ",
        "false" => "成り立たない",
        "some_models" => "一部の安定モデル",
        _ => "回答しだい",
    };
    let viol = |t: &str| match t {
        "true" => "違反",
        "false" => "違反なし",
        "some_models" => "一部の安定モデルで違反",
        _ => "回答しだいで違反",
    };
    let changes = arr(r, "changes");
    if changes.is_empty() {
        o.push_str(&format!("\n結論と制約違反に変化はありません（{} 件を比較）\n", r["unchanged"].as_u64().unwrap_or(0)));
    } else {
        o.push_str(&format!("\n変化 {} 件（変わらなかったもの {} 件）:\n", changes.len(), r["unchanged"].as_u64().unwrap_or(0)));
        for c in changes {
            let is_v = s(c, "kind") == "violation";
            let label = |t: &str| if is_v { viol(t) } else { conc(t) };
            let kind = if is_v { if c["hard"].as_bool() == Some(true) { "[絶対制約] " } else { "[優先制約] " } } else { "" };
            o.push_str(&format!("  [{} → {}] {kind}{}\n", label(s(c, "old")), label(s(c, "new")), s(c, "instance")));
            if let Some(p) = c.get("proof_new") {
                o.push_str("    新しい根拠:\n");
                proof(p, 3, &mut o);
            }
            if let Some(p) = c.get("proof_old") {
                o.push_str("    以前の根拠:\n");
                proof(p, 3, &mut o);
            }
        }
    }
    let holes = strs(r, "unanswered_holes");
    if !holes.is_empty() {
        o.push_str(&format!("未回答の hole: {}\n", holes.join(", ")));
    }
    if !s(r, "partial_reason").is_empty() {
        o.push_str(&format!("途中で打ち切りました: {}\n", s(r, "partial_reason")));
    }
    o
}

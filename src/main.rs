//! The `daigo` command: CLI, MCP server and the Japanese text reports on top of the library.

mod mcp;
mod report;

#[cfg(feature = "l3")]
use daigo_engine::gateway;
use daigo_engine::{bail_code, contract, diff, err_code, ext, input, ir, kb, ops, receipt, store, syntax, verdict};

use contract::{Code, CodeExt};
use anyhow::Result;
use clap::{Args, Parser, Subcommand};
use ir::*;
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = "daigo", version, about = "DaigoEngine: 決定論的な推論カーネル")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Args, Clone)]
struct Common {
    /// .daigo ファイルまたはフォルダ
    paths: Vec<PathBuf>,
    /// 知識をストア（SQLite）から読む
    #[arg(long)]
    db: Option<String>,
    /// ストアの記録時刻（この時点でエンジンが知っていたこと）
    #[arg(long)]
    known_at: Option<String>,
    /// 有効時点（現実世界の日付、既定は今日）
    #[arg(long)]
    valid_at: Option<String>,
    /// hole への回答 name=value（くり返し可）
    #[arg(long = "answer", short = 'a')]
    answers: Vec<String>,
    /// 回答の JSON ファイル {"name": value}
    #[arg(long)]
    answers_file: Option<PathBuf>,
    /// 事実・仮定・回答の JSON（- なら標準入力）。形式は schemas/input.schema.json
    #[arg(long)]
    input_json: Option<PathBuf>,
    /// input given in another way (an MCP call); wins over --input-json
    #[arg(skip)]
    input_doc: Option<std::sync::Arc<input::Input>>,
    #[arg(long)]
    timeout_ms: Option<u64>,
    #[arg(long)]
    max_nodes: Option<u64>,
    /// 結果を JSON で出す
    #[arg(long)]
    json: bool,
    /// Decision Receipt を発行する
    #[arg(long)]
    receipt: bool,
    /// Receipt に署名する鍵（daigo keygen で作る）
    #[arg(long)]
    sign: Option<PathBuf>,
    /// スナップショットと Receipt の置き場所
    #[arg(long, default_value = ".daigo")]
    state: PathBuf,
    /// external / resolver の exec:（シェルコマンド）の実行を許す
    #[arg(long)]
    allow_exec: bool,
    /// exec: 1 回あたりの制限時間
    #[arg(long, default_value_t = 10_000)]
    exec_timeout_ms: u64,
}

#[derive(Subcommand)]
enum Cmd {
    /// テキスト構文を IR（JSON）に変換する
    Parse { paths: Vec<PathBuf> },
    /// 正規のテキスト構文に整形する
    Fmt { paths: Vec<PathBuf> },
    /// IR（JSON）をテキスト構文に戻す
    Unparse { path: PathBuf },
    /// 知識ベース全体の監査
    Audit(Common),
    /// 演繹（ゴールと証明木）
    Infer {
        goal: String,
        /// allow（成り立つ）/ deny（成り立たない）/ needs_confirmation だけを返す（終了コード 0 / 1 / 4）
        #[arg(long)]
        verdict: bool,
        #[command(flatten)]
        c: Common,
    },
    /// 不足情報の逆算（最小質問リスト）
    Abduce {
        goal: String,
        #[command(flatten)]
        c: Common,
    },
    /// 矛盾の原因（MUS）と修正案（MCS）、ゴールが成り立たない理由
    Diagnose {
        #[arg(long)]
        goal: Option<String>,
        #[command(flatten)]
        c: Common,
    },
    /// 提案された行動列を手順ごとに検証する（前提、絶対制約、ゴール）
    VerifyPlan {
        /// 行動（くり返し可、順に実行） 例: --step 'deploy("svc1", "prod")'
        #[arg(long = "step", required = true)]
        steps: Vec<String>,
        /// 最後に成り立つべきゴール
        #[arg(long)]
        goal: Option<String>,
        /// allow / deny / needs_confirmation だけを返す（終了コード 0 / 1 / 4）
        #[arg(long)]
        verdict: bool,
        #[command(flatten)]
        c: Common,
    },
    /// ゴールに届く最小コストの行動列を探す
    Plan {
        goal: String,
        /// 行動列の長さの上限（既定 6）
        #[arg(long)]
        max_steps: Option<u64>,
        #[command(flatten)]
        c: Common,
    },
    /// 自然言語の質問を LLM で IR に翻訳し、カーネルで確かめてから実行する（L3）
    #[cfg(feature = "l3")]
    Ask {
        /// 質問や依頼の文章（- なら標準入力から読む）
        text: String,
        /// LLM: ollama:モデル / openai:モデル / exec:コマンド（既定は環境変数 DAIGO_LLM）
        #[arg(long)]
        llm: Option<String>,
        /// LLM の URL（ollama の既定は http://127.0.0.1:11434）
        #[arg(long)]
        llm_url: Option<String>,
        #[arg(long, default_value_t = 120_000)]
        llm_timeout_ms: u64,
        /// 翻訳の誤りを LLM に差し戻す最大回数
        #[arg(long, default_value_t = 3)]
        max_retries: usize,
        /// 翻訳と検証だけをして、実行しない
        #[arg(long)]
        translate_only: bool,
        /// 結果を LLM で要約する（判定結果にない名前や数を使った要約は採用しない）
        #[arg(long)]
        explain: bool,
        /// 翻訳したモジュールを .daigo として保存する
        #[arg(long)]
        save_input: Option<PathBuf>,
        /// 翻訳の例（1 行に 1 つ {"input", "output"}）。読み込むときにカーネルで検査する
        #[arg(long)]
        examples: Option<PathBuf>,
        #[command(flatten)]
        c: Common,
    },
    /// MCP サーバー（標準入出力、照会専用）
    Serve {
        /// MCP（JSON-RPC 2.0 over stdio）で待ち受ける
        #[arg(long, required = true)]
        mcp: bool,
        #[command(flatten)]
        c: Common,
    },
    /// ファイル中の query 文を実行する
    Run(Common),
    /// Impact Diff: 2 つの版で結論や制約違反が変わるものをすべて挙げる
    ///
    /// 位置引数のファイルは両方の版に共通です。--old / --new のモジュールは、同じ名前の共通モジュールを置き換えます。
    /// --db のときは記録時刻（--old-known-at / --new-known-at）で版を選びます。
    Diff {
        /// 旧版だけのファイルまたはフォルダ
        #[arg(long)]
        old: Vec<PathBuf>,
        /// 新版だけのファイルまたはフォルダ
        #[arg(long)]
        new: Vec<PathBuf>,
        /// 比べるゴール（くり返し可。省略するとルールで導くすべての述語）
        #[arg(long)]
        goal: Vec<String>,
        #[arg(long)]
        old_known_at: Option<String>,
        #[arg(long)]
        new_known_at: Option<String>,
        #[arg(long)]
        old_valid_at: Option<String>,
        #[arg(long)]
        new_valid_at: Option<String>,
        /// 変化があれば終了コード 1 にする（CI 用）
        #[arg(long)]
        fail_on_change: bool,
        #[command(flatten)]
        c: Common,
    },
    /// Receipt を再生して検証する
    Replay {
        receipt: PathBuf,
        #[arg(long, default_value = ".daigo")]
        state: PathBuf,
        #[arg(long)]
        json: bool,
        /// 信頼する公開鍵（16 進か、それを書いたファイル。くり返し可）。指定するとこの鍵の署名だけを有効とする
        #[arg(long)]
        pubkey: Vec<String>,
        /// 署名のない Receipt を NG にする
        #[arg(long)]
        require_signed: bool,
    },
    /// 署名鍵を作る
    Keygen {
        out: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// 公開している JSON Schema を書き出す（--out なしなら一覧）
    Schema {
        /// スキーマ名（infer、ir、receipt など）。省略するとすべて
        name: Option<String>,
        /// このフォルダに <名前>.schema.json として書く
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// 二軸時間ストア
    Store {
        #[command(subcommand)]
        cmd: StoreCmd,
    },
}

#[derive(Subcommand)]
enum StoreCmd {
    /// モジュールを読み込む（変わった文だけを追加・撤回する）
    Load {
        db: String,
        paths: Vec<PathBuf>,
        #[arg(long)]
        at: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// 文を 1 つ追加する
    Assert {
        db: String,
        #[arg(long)]
        module: String,
        statement: String,
        #[arg(long)]
        at: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// 記録を撤回する
    Retract {
        db: String,
        id: i64,
        #[arg(long)]
        at: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// 記録の一覧
    Log {
        db: String,
        #[arg(long)]
        module: Option<String>,
        #[arg(long)]
        json: bool,
    },
}

fn collect_files(paths: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let mut out = vec![];
    for p in paths {
        if p.is_dir() {
            let mut stack = vec![p.clone()];
            while let Some(d) = stack.pop() {
                for e in std::fs::read_dir(&d)? {
                    let e = e?.path();
                    if e.is_dir() {
                        stack.push(e);
                    } else if e.extension().map_or(false, |x| x == "daigo") {
                        out.push(e);
                    }
                }
            }
        } else if p.exists() {
            out.push(p.clone());
        } else {
            bail_code!(Code::InvalidInput, "{} がありません", p.display());
        }
    }
    out.sort();
    Ok(out)
}

fn load_program(paths: &[PathBuf]) -> Result<Program> {
    let mut prog = Program::default();
    for f in collect_files(paths)? {
        let text = std::fs::read_to_string(&f).map_err(|e| err_code!(Code::InvalidInput, "{} を読めません: {e}", f.display()))?;
        let m = syntax::parse_module(&text).map_err(|e| err_code!(Code::SyntaxError, "{}: {e}", f.display()))?;
        prog.modules.push(m);
    }
    prog.normalize();
    Ok(prog)
}

/// The `--input-json` document, read once (stdin can be read only once).
fn input_of(c: &Common) -> Result<Option<std::sync::Arc<input::Input>>> {
    static INPUT: std::sync::OnceLock<std::sync::Arc<input::Input>> = std::sync::OnceLock::new();
    if let Some(i) = &c.input_doc {
        return Ok(Some(i.clone()));
    }
    let Some(p) = &c.input_json else { return Ok(None) };
    if let Some(i) = INPUT.get() {
        return Ok(Some(i.clone()));
    }
    let text = if p.as_os_str() == "-" {
        let mut s = String::new();
        std::io::Read::read_to_string(&mut std::io::stdin(), &mut s).code(Code::IoError)?;
        s
    } else {
        std::fs::read_to_string(p).map_err(|e| err_code!(Code::InvalidInput, "{} を読めません: {e}", p.display()))?
    };
    let parsed = std::sync::Arc::new(input::parse(&text)?);
    Ok(Some(INPUT.get_or_init(|| parsed).clone()))
}

fn program_for(c: &Common) -> Result<(Program, Option<String>)> {
    let (prog, known) = base_program(c)?;
    match input_of(c)? {
        Some(i) => {
            let kb = resolve(&prog)?;
            Ok((input::apply(&prog, &kb, &i)?, known))
        }
        None => Ok((prog, known)),
    }
}

fn base_program(c: &Common) -> Result<(Program, Option<String>)> {
    match &c.db {
        Some(db) => {
            let st = store::Store::open(db).code(Code::StoreError)?;
            let (p, k) = st.snapshot(c.known_at.as_deref()).code(Code::StoreError)?;
            Ok((p, Some(k)))
        }
        None => {
            if c.known_at.is_some() {
                bail_code!(Code::InvalidInput, "--known-at は --db と一緒に使ってください");
            }
            if c.paths.is_empty() {
                bail_code!(Code::InvalidInput, ".daigo ファイルかフォルダを指定してください");
            }
            Ok((load_program(&c.paths)?, None))
        }
    }
}

/// One side of a diff: the store at a recording time, or the shared files with this side's modules on top.
fn side_program(c: &Common, own: &[PathBuf], known: Option<&str>) -> Result<(Program, Option<String>)> {
    if c.input_json.is_some() {
        bail_code!(Code::Usage, "--input-json は diff では使えません");
    }
    if let Some(db) = &c.db {
        if !own.is_empty() {
            bail_code!(Code::InvalidInput, "--db と --old / --new は一緒に使えません");
        }
        let (p, k) = store::Store::open(db)?.snapshot(known)?;
        return Ok((p, Some(k)));
    }
    if known.is_some() {
        bail_code!(Code::InvalidInput, "記録時刻は --db と一緒に使ってください");
    }
    let mut prog = if c.paths.is_empty() { Program::default() } else { load_program(&c.paths)? };
    if !own.is_empty() {
        for m in load_program(own)?.modules {
            prog.modules.retain(|x| x.name != m.name);
            prog.modules.push(m);
        }
    }
    if prog.modules.is_empty() {
        bail_code!(Code::InvalidInput, ".daigo ファイルかフォルダを指定してください");
    }
    prog.normalize();
    Ok((prog, None))
}

fn answers_for(kb: &kb::Kb, c: &Common) -> Result<BTreeMap<String, Value>> {
    let mut out = BTreeMap::new();
    if let Some(f) = &c.answers_file {
        let j: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(f)?)?;
        let obj = j.as_object().ok_or_else(|| err_code!(Code::InvalidAnswer, "回答ファイルは {{\"name\": 値}} の形にしてください"))?;
        for (k, v) in obj {
            let raw = match v {
                serde_json::Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            let (n, val) = ops::parse_answer(kb, k, &raw)?;
            out.insert(n, val);
        }
    }
    let from_input = match input_of(c)? {
        Some(i) => input::answer_args(&i),
        None => vec![],
    };
    for a in from_input.iter().chain(&c.answers) {
        let (k, v) = a.split_once('=').ok_or_else(|| err_code!(Code::InvalidAnswer, "回答は name=value で書いてください: {a}"))?;
        let (n, val) = ops::parse_answer(kb, k.trim(), v.trim())?;
        out.insert(n, val);
    }
    Ok(out)
}

type Issued = Option<(receipt::Receipt, PathBuf)>;

/// Runs one operation and issues a receipt when asked.
#[allow(clippy::too_many_arguments)]
fn run_query(c: &Common, op: QueryOp, goal: Option<&str>, steps: &[Atom], as_of: &AsOf, budget: &Budget, prog_known: Option<(Program, Option<String>)>) -> Result<(serde_json::Value, Issued)> {
    let (prog, known) = match prog_known {
        Some(p) => p,
        None => program_for(c)?,
    };
    let kb = resolve(&prog)?;
    let answers = answers_for(&kb, c).code(Code::InvalidAnswer)?;
    let valid = c.valid_at.clone().or_else(|| as_of.valid.clone());
    let mut b = budget.clone();
    if c.timeout_ms.is_some() {
        b.timeout_ms = c.timeout_ms;
    }
    if c.max_nodes.is_some() {
        b.max_nodes = c.max_nodes;
    }
    let mut s = ops::Session::new(&kb, answers, valid.as_deref(), None, b.clone())?;
    s.set_exec(ext::ExecPolicy { allow: c.allow_exec, timeout_ms: c.exec_timeout_ms.min(b.timeout_ms.unwrap_or(u64::MAX)), ..Default::default() });
    let target = match goal {
        Some(g) => Some(syntax::parse_atom_text(g).and_then(|a| kb.qualify_goal(&a)).code(Code::InvalidGoal)?),
        None => None,
    };
    let result = receipt::execute(&s, &prog, op, target.as_ref(), steps)?;
    let mut rcpt = None;
    if c.receipt || c.sign.is_some() {
        let key = match &c.sign {
            Some(p) => Some(receipt::load_key(p)?),
            None => None,
        };
        let q = receipt::QueryRecord { op, target: target.clone(), valid_at: s.valid_at(), known_at: known.clone(), budget: b, steps: steps.to_vec() };
        let state = receipt::StateDir { root: c.state.clone() };
        let r = receipt::make_receipt(&state, &prog, &s, q, &result, key.as_ref())?;
        let path = state.save_receipt(&r)?;
        rcpt = Some((r, path));
    }
    Ok((result, rcpt))
}

#[cfg(feature = "l3")]
#[allow(clippy::too_many_arguments)]
fn run_ask(c: &Common, llm: &gateway::Llm, text: &str, max_retries: usize, translate_only: bool, explain: bool, save: Option<&std::path::Path>, examples: Option<&std::path::Path>) -> Result<i32> {
    if text.is_empty() {
        bail_code!(Code::InvalidInput, "文章が空です");
    }
    let (prog, known) = program_for(c)?;
    let kb = resolve(&prog)?;
    let examples = match examples {
        Some(p) => gateway::load_examples(&prog, &kb, p).code(Code::InvalidInput)?,
        None => vec![],
    };
    let mut tr = gateway::translate(&prog, &kb, llm, text, max_retries, &examples)?;
    if let (Some(m), Some(p)) = (&tr.module, save) {
        std::fs::write(p, syntax::module_text(m)).map_err(|e| err_code!(Code::IoError, "{} に書けません: {e}", p.display()))?;
    }
    let mut kernel_text = String::new();
    let mut rcpt = None;
    let mut exit = if tr.out.status == "translation_failed" { contract::EXIT_RUNTIME } else { contract::EXIT_OK };
    if let (Some(m), Some(op), false) = (tr.module.clone(), tr.op, translate_only) {
        let mut p2 = prog.clone();
        p2.modules.retain(|x| x.name != gateway::INPUT_MODULE);
        p2.modules.push(m);
        let mut c2 = c.clone();
        c2.answers.extend(gateway::answer_args(&tr.answers));
        let goal = tr.goal.as_ref().map(syntax::atom_text);
        let (result, r) = run_query(&c2, op, goal.as_deref(), &tr.steps, &AsOf::default(), &Budget::default(), Some((p2, known)))?;
        kernel_text = report_text(op, &result);
        exit = verdict_exit(op, &result);
        tr.out.result = Some(result);
        if let Some((r, p)) = r {
            tr.out.receipt_id = Some(r.receipt_id.clone());
            rcpt = Some(p);
        }
        if explain {
            tr.out.explanation = Some(gateway::explain(llm, &kernel_text)?);
        }
    }
    if c.json {
        let mut j = contract::envelope("ask", None, serde_json::to_value(&tr.out)?);
        if let Some(p) = &rcpt {
            j["receipt_path"] = serde_json::json!(p.display().to_string());
        }
        println!("{}", serde_json::to_string_pretty(&j)?);
    } else {
        print!("{}", report::ask(&serde_json::to_value(&tr.out)?));
        if !kernel_text.is_empty() {
            println!();
            print!("{kernel_text}");
        }
        if let Some(e) = &tr.out.explanation {
            println!();
            if e.accepted {
                println!("要約（{} による。判定は上のとおり）: {}", e.by, e.text);
            } else {
                println!("要約は判定結果にない語（{}）を含むため採用しませんでした", e.unsupported.join(", "));
            }
        }
        if let (Some(p), Some(id)) = (&rcpt, &tr.out.receipt_id) {
            println!("証跡: {}（{id}）", p.display());
        }
    }
    Ok(exit)
}

fn resolve(p: &Program) -> Result<kb::Kb> {
    p.check_version()?;
    kb::resolve(p).code(Code::InvalidKb)
}

/// Exit code for an operation's verdict: only verification-type results carry one.
fn verdict_exit(op: QueryOp, r: &serde_json::Value) -> i32 {
    match op {
        QueryOp::VerifyPlan => verdict::verdict(op, r).map_or(contract::EXIT_OK, |v| v.verdict.exit()),
        QueryOp::Audit if r.get("ok") == Some(&serde_json::Value::Bool(false)) => contract::EXIT_NG,
        _ => contract::EXIT_OK,
    }
}

/// NG outranks undecided, undecided outranks OK.
fn worst(a: i32, b: i32) -> i32 {
    let rank = |x: i32| match x {
        contract::EXIT_NG => 2,
        contract::EXIT_UNDECIDED => 1,
        _ => 0,
    };
    if rank(b) > rank(a) {
        b
    } else {
        a
    }
}

fn print_json(j: &serde_json::Value) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(j)?);
    Ok(())
}

fn report_text(op: QueryOp, result: &serde_json::Value) -> String {
    match op {
        QueryOp::Infer => report::infer(result),
        QueryOp::Abduce => report::abduce(result),
        QueryOp::Diagnose => report::diagnose(result),
        QueryOp::Audit => report::audit(result),
        QueryOp::VerifyPlan => report::verify_plan(result),
        QueryOp::Plan => report::plan(result),
    }
}

/// Runs one operation; prints the text report, or returns the JSON envelope when `c.json`.
#[allow(clippy::too_many_arguments)]
fn run_op(c: &Common, op: QueryOp, goal: Option<&str>, steps: &[Atom], as_of: &AsOf, budget: &Budget, prog_known: Option<(Program, Option<String>)>) -> Result<(serde_json::Value, i32)> {
    let (result, rcpt) = run_query(c, op, goal, steps, as_of, budget, prog_known)?;
    let exit = verdict_exit(op, &result);
    if c.json {
        let mut j = contract::envelope(op.name(), Some(op.name()), result);
        if let Some((r, p)) = &rcpt {
            j["receipt"] = serde_json::to_value(r)?;
            j["receipt_path"] = serde_json::json!(p.display().to_string());
        }
        return Ok((j, exit));
    }
    print!("{}", report_text(op, &result));
    if let Some((r, p)) = &rcpt {
        println!("証跡: {}（{}{}）", p.display(), r.receipt_id, if r.signature.is_some() { "、署名あり" } else { "" });
    }
    Ok((serde_json::Value::Null, exit))
}

/// `--verdict`: only allow / deny / needs_confirmation.
fn verdict_op(c: &Common, op: QueryOp, goal: Option<&str>, steps: &[Atom]) -> Result<i32> {
    let (result, rcpt) = run_query(c, op, goal, steps, &AsOf::default(), &Budget::default(), None)?;
    let v = verdict::verdict(op, &result).ok_or_else(|| err_code!(Code::InternalError, "{} には判定がありません", op.name()))?;
    let exit = v.verdict.exit();
    if c.json {
        let mut j = contract::envelope("verdict", None, serde_json::to_value(&v)?);
        if let Some((r, p)) = &rcpt {
            j["receipt"] = serde_json::to_value(r)?;
            j["receipt_path"] = serde_json::json!(p.display().to_string());
        }
        print_json(&j)?;
    } else {
        print!("{}", report::verdict(&serde_json::to_value(&v)?));
        if let Some((r, p)) = &rcpt {
            println!("証跡: {}（{}{}）", p.display(), r.receipt_id, if r.signature.is_some() { "、署名あり" } else { "" });
        }
    }
    Ok(exit)
}

/// A single operation from the command line.
#[allow(clippy::too_many_arguments)]
fn one_op(c: &Common, op: QueryOp, goal: Option<&str>, steps: &[Atom], budget: &Budget) -> Result<i32> {
    let (j, exit) = run_op(c, op, goal, steps, &AsOf::default(), budget, None)?;
    if c.json {
        print_json(&j)?;
    }
    Ok(exit)
}

fn real_main() -> Result<i32> {
    let cli = match Cli::try_parse() {
        Ok(c) => c,
        Err(e) if matches!(e.kind(), clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion | clap::error::ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand) => {
            print!("{}", e.render());
            return Ok(if e.kind() == clap::error::ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand { contract::EXIT_INPUT } else { contract::EXIT_OK });
        }
        Err(e) => return Err(contract::coded(Code::Usage, e.render().to_string().trim().trim_start_matches("error: ").to_string())),
    };
    match cli.cmd {
        Cmd::Parse { paths } => {
            let prog = load_program(&paths)?;
            println!("{}", serde_json::to_string_pretty(&prog)?);
        }
        Cmd::Fmt { paths } => {
            let prog = load_program(&paths)?;
            for (i, m) in prog.modules.iter().enumerate() {
                if i > 0 {
                    println!();
                }
                print!("{}", syntax::module_text(m));
            }
        }
        Cmd::Unparse { path } => {
            let text = std::fs::read_to_string(&path).map_err(|e| err_code!(Code::InvalidInput, "{} を読めません: {e}", path.display()))?;
            let j: serde_json::Value = serde_json::from_str(&text).code(Code::SyntaxError)?;
            let prog: Program = if j.get("modules").is_some() { serde_json::from_value(j) } else { serde_json::from_value(j).map(|m| Program { modules: vec![m] }) }.code(Code::SyntaxError)?;
            prog.check_version()?;
            for m in &prog.modules {
                print!("{}", syntax::module_text(m));
            }
        }
        Cmd::Audit(c) => return one_op(&c, QueryOp::Audit, None, &[], &Budget::default()),
        Cmd::Infer { goal, verdict: true, c } => return verdict_op(&c, QueryOp::Infer, Some(&goal), &[]),
        Cmd::Infer { goal, c, .. } => return one_op(&c, QueryOp::Infer, Some(&goal), &[], &Budget::default()),
        Cmd::Abduce { goal, c } => return one_op(&c, QueryOp::Abduce, Some(&goal), &[], &Budget::default()),
        Cmd::Diagnose { goal, c } => return one_op(&c, QueryOp::Diagnose, goal.as_deref(), &[], &Budget::default()),
        Cmd::VerifyPlan { steps, goal, verdict, c } => {
            let steps = steps.iter().map(|x| syntax::parse_atom_text(x)).collect::<Result<Vec<_>>>().code(Code::InvalidGoal)?;
            if verdict {
                return verdict_op(&c, QueryOp::VerifyPlan, goal.as_deref(), &steps);
            }
            return one_op(&c, QueryOp::VerifyPlan, goal.as_deref(), &steps, &Budget::default());
        }
        Cmd::Plan { goal, max_steps, c } => return one_op(&c, QueryOp::Plan, Some(&goal), &[], &Budget { max_steps, ..Default::default() }),
        Cmd::Serve { mcp: _, c } => {
            if c.input_json.as_deref().is_some_and(|p| p.as_os_str() == "-") {
                bail_code!(Code::Usage, "serve では標準入力を MCP に使うため、--input-json - は使えません");
            }
            mcp::serve(&c)?
        }
        #[cfg(feature = "l3")]
        Cmd::Ask { text, llm, llm_url, llm_timeout_ms, max_retries, translate_only, explain, save_input, examples, c } => {
            let text = if text == "-" {
                let mut s = String::new();
                std::io::Read::read_to_string(&mut std::io::stdin(), &mut s)?;
                s
            } else {
                text
            };
            let spec = llm.or_else(|| std::env::var("DAIGO_LLM").ok()).ok_or_else(|| err_code!(Code::Usage, "--llm か環境変数 DAIGO_LLM で LLM を指定してください（例: ollama:qwen2.5:3b）"))?;
            let llm = gateway::Llm {
                spec,
                url: llm_url,
                timeout: std::time::Duration::from_millis(llm_timeout_ms),
                exec: ext::ExecPolicy { allow: c.allow_exec, timeout_ms: llm_timeout_ms, ..Default::default() },
            };
            return run_ask(&c, &llm, text.trim(), max_retries, translate_only, explain, save_input.as_deref(), examples.as_deref());
        }
        Cmd::Diff { old, new, goal, old_known_at, new_known_at, old_valid_at, new_valid_at, fail_on_change, c } => {
            let (po, ko) = side_program(&c, &old, old_known_at.as_deref().or(c.known_at.as_deref()))?;
            let (pn, kn) = side_program(&c, &new, new_known_at.as_deref().or(c.known_at.as_deref()))?;
            let (kbo, kbn) = (resolve(&po).map_err(|e| contract::prefixed(e, "旧版"))?, resolve(&pn).map_err(|e| contract::prefixed(e, "新版"))?);
            // answers apply to each side where the hole exists
            let lenient = |kb: &kb::Kb| -> Result<BTreeMap<String, Value>> {
                let mut c2 = c.clone();
                c2.answers.retain(|a| a.split_once('=').map_or(true, |(k, v)| ops::parse_answer(kb, k.trim(), v.trim()).is_ok()));
                answers_for(kb, &c2)
            };
            for a in &c.answers {
                if let Some((k, v)) = a.split_once('=') {
                    if ops::parse_answer(&kbo, k.trim(), v.trim()).is_err() {
                        ops::parse_answer(&kbn, k.trim(), v.trim()).code(Code::InvalidAnswer)?;
                    }
                }
            }
            let budget = Budget { timeout_ms: c.timeout_ms, max_nodes: c.max_nodes, max_steps: None };
            let exec = ext::ExecPolicy { allow: c.allow_exec, timeout_ms: c.exec_timeout_ms.min(c.timeout_ms.unwrap_or(u64::MAX)), ..Default::default() };
            let mut so = ops::Session::new(&kbo, lenient(&kbo)?, old_valid_at.as_deref().or(c.valid_at.as_deref()), None, budget.clone())?;
            let mut sn = ops::Session::new(&kbn, lenient(&kbn)?, new_valid_at.as_deref().or(c.valid_at.as_deref()), None, budget)?;
            so.set_exec(exec.clone());
            sn.set_exec(exec);
            let goals = |kb: &kb::Kb| -> Result<Vec<Atom>> { goal.iter().map(|g| syntax::parse_atom_text(g).and_then(|a| kb.qualify_goal(&a).or(Ok(a)))).collect::<Result<Vec<_>>>().code(Code::InvalidGoal) };
            let out = diff::diff(&diff::Side { s: &so, prog: &po, known_at: ko }, &diff::Side { s: &sn, prog: &pn, known_at: kn }, &goals(&kbo)?, &goals(&kbn)?)?;
            if c.json {
                print_json(&contract::envelope("diff", None, serde_json::to_value(&out)?))?;
            } else {
                print!("{}", report::diff(&serde_json::to_value(&out)?));
            }
            return Ok(if fail_on_change && !out.changes.is_empty() { contract::EXIT_NG } else { contract::EXIT_OK });
        }
        Cmd::Run(c) => {
            let (prog, known) = program_for(&c)?;
            let kb = resolve(&prog)?;
            if kb.queries.is_empty() {
                bail_code!(Code::InvalidInput, "query 文がありません");
            }
            let (mut exit, mut results) = (contract::EXIT_OK, vec![]);
            for (i, (_, q)) in kb.queries.clone().into_iter().enumerate() {
                let goal = q.target.as_ref().map(syntax::atom_text);
                if !c.json {
                    if i > 0 {
                        println!();
                    }
                    println!("== query {}({}) ==", q.op.name(), goal.clone().unwrap_or_default());
                }
                let pk = match &q.as_of.known {
                    Some(k) if c.db.is_some() => {
                        let st = store::Store::open(c.db.as_ref().unwrap())?;
                        let (p, kk) = st.snapshot(Some(k))?;
                        (p, Some(kk))
                    }
                    _ => (prog.clone(), known.clone()),
                };
                let (j, e) = run_op(&c, q.op, goal.as_deref(), &q.steps, &q.as_of, &q.budget, Some(pk))?;
                exit = worst(exit, e);
                results.push(j);
            }
            if c.json {
                print_json(&contract::envelope("run", None, serde_json::json!({ "results": results })))?;
            }
            return Ok(exit);
        }
        Cmd::Replay { receipt: path, state, json, pubkey, require_signed } => {
            let st = receipt::StateDir { root: state };
            let keys = pubkey.iter().map(|k| receipt::parse_pubkey(k)).collect::<Result<Vec<_>>>()?;
            let (out, _) = receipt::replay(&st, &path, &receipt::Trust { keys, require_signed })?;
            if json {
                print_json(&contract::envelope("replay", None, serde_json::to_value(&out)?))?;
            } else {
                println!(
                    "再生 {}: 結果 {}、証明木 {}、署名 {} → {}",
                    out.receipt_id,
                    if out.result_match { "一致" } else { "不一致" },
                    if out.proof_match { "一致" } else { "不一致" },
                    match out.signature.as_str() {
                        "valid" => "有効（信頼済みの鍵）",
                        "untrusted" => "整合（鍵は未確認）",
                        "invalid" => "無効",
                        _ => "なし",
                    },
                    if out.ok { "OK" } else { "NG" }
                );
                if let Some(r) = &out.reason {
                    println!("  理由: {r}");
                }
                if out.signature == "untrusted" && out.reason.is_none() {
                    println!("  注意: Receipt 自身に書かれた公開鍵で確かめただけです。--pubkey で信頼する鍵を指定してください");
                }
            }
            return Ok(if out.ok { contract::EXIT_OK } else { contract::EXIT_NG });
        }
        Cmd::Keygen { out, json } => {
            let (pk, pub_path) = receipt::keygen(&out).code(Code::IoError)?;
            if json {
                let k = contract::KeygenOut { secret_key_path: out.display().to_string(), public_key_path: pub_path.display().to_string(), public_key: pk };
                print_json(&contract::envelope("keygen", None, serde_json::to_value(k)?))?;
            } else {
                println!("秘密鍵を {} に、公開鍵を {} に書きました。公開鍵: {pk}", out.display(), pub_path.display());
            }
        }
        Cmd::Schema { name, out } => {
            let all = contract::schemas();
            let pick: Vec<(&String, &serde_json::Value)> = match &name {
                Some(n) => vec![all.get_key_value(n).ok_or_else(|| err_code!(Code::InvalidInput, "スキーマ {n} はありません（{}）", all.keys().cloned().collect::<Vec<_>>().join(", ")))?],
                None => all.iter().collect(),
            };
            match out {
                Some(dir) => {
                    std::fs::create_dir_all(&dir).code(Code::IoError)?;
                    for (n, s) in pick {
                        std::fs::write(dir.join(format!("{n}.schema.json")), serde_json::to_string_pretty(s)? + "\n").code(Code::IoError)?;
                    }
                }
                None if name.is_some() => print_json(pick[0].1)?,
                None => {
                    for (n, _) in pick {
                        println!("{n}");
                    }
                }
            }
        }
        Cmd::Store { cmd } => match cmd {
            StoreCmd::Load { db, paths, at, json } => {
                let prog = load_program(&paths)?;
                let mut st = store::Store::open(&db).code(Code::StoreError)?;
                // check the store as it will be after loading
                let (mut cur, _) = st.snapshot(None).code(Code::StoreError)?;
                for m in &prog.modules {
                    cur.modules.retain(|x| x.name != m.name);
                    cur.modules.push(m.clone());
                }
                cur.normalize();
                resolve(&cur).map_err(|e| contract::prefixed(e, "読み込む前の検査で止めました"))?;
                let reports = st.load_many(&prog.modules, at.as_deref()).code(Code::StoreError)?;
                let w: Vec<contract::StoreWrite> = prog.modules.iter().zip(reports).map(|(m, r)| contract::StoreWrite { module: m.name.clone(), added: r.added, retracted: r.retracted, kept: r.kept, at: r.at, tx: r.tx }).collect();
                if json {
                    print_json(&contract::envelope("store.load", None, serde_json::to_value(&w)?))?;
                } else {
                    for r in w {
                        println!("{}: 追加 {}、撤回 {}、変更なし {}（記録 {}、tx{}）", r.module, r.added, r.retracted, r.kept, r.at, r.tx);
                    }
                }
            }
            StoreCmd::Assert { db, module, statement, at, json } => {
                let it = syntax::parse_item(&statement).code(Code::SyntaxError)?;
                let mut st = store::Store::open(&db).code(Code::StoreError)?;
                // the store must still resolve with the statement added: check before writing
                let (mut cur, _) = st.snapshot(None).code(Code::StoreError)?;
                if let Some(m) = cur.modules.iter_mut().find(|m| m.name == module) {
                    m.items.push(it.clone());
                    resolve(&cur).map_err(|e| contract::prefixed(e, "追加する前の検査で止めました"))?;
                }
                let r = st.assert_item(&module, &it, at.as_deref()).code(Code::StoreError)?;
                if json {
                    print_json(&contract::envelope("store.assert", None, serde_json::to_value(contract::StoreWrite { module, added: r.added, retracted: r.retracted, kept: r.kept, at: r.at, tx: r.tx })?))?;
                } else {
                    println!("追加しました（記録 {}）", r.at);
                }
            }
            StoreCmd::Retract { db, id, at, json } => {
                let mut st = store::Store::open(&db).code(Code::StoreError)?;
                let r = st.retract(id, at.as_deref()).code(Code::StoreError)?;
                if json {
                    print_json(&contract::envelope("store.retract", None, serde_json::to_value(contract::StoreWrite { module: String::new(), added: r.added, retracted: r.retracted, kept: r.kept, at: r.at, tx: r.tx })?))?;
                } else {
                    println!("撤回しました（記録 {}）", r.at);
                }
            }
            StoreCmd::Log { db, module, json } => {
                let st = store::Store::open(&db).code(Code::StoreError)?;
                let rows = st.log(module.as_deref()).code(Code::StoreError)?;
                if json {
                    print_json(&contract::envelope("store.log", None, serde_json::to_value(&rows)?))?;
                } else {
                    for r in rows {
                        println!("{:>4} tx{:<3} {} {}{}  {}", r.id, r.tx, r.recorded_at, r.retracted_at.map(|x| format!("撤回 {x} ")).unwrap_or_default(), r.module, r.text);
                    }
                }
            }
        },
    }
    Ok(0)
}

fn main() {
    let json = std::env::args().any(|a| a == "--json");
    std::panic::set_hook(Box::new(move |info| {
        let msg = format!("内部エラー: {info}");
        eprintln!("エラー（internal_error）: {msg}");
        if json {
            println!("{}", contract::error_json(Code::InternalError, &msg));
        }
        std::process::exit(contract::EXIT_RUNTIME);
    }));
    let r = real_main();
    daigo_engine::smt::shutdown_pool();
    match r {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            let (code, msg) = contract::classify(&e);
            let j = contract::error_json(code, &msg);
            eprintln!("エラー（{}）: {msg}", j["error"]["code"].as_str().unwrap_or(""));
            if json {
                println!("{}", serde_json::to_string_pretty(&j).unwrap_or_default());
            }
            std::process::exit(code.exit());
        }
    }
}


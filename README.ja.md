[English](README.md) | 日本語

# DaigoEngine

[![CI](https://github.com/tomohir0m/daigo-engine/actions/workflows/ci.yml/badge.svg)](https://github.com/tomohir0m/daigo-engine/actions/workflows/ci.yml)
[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)

LLM（自然言語の翻訳）と現実のデータのあいだに置く、決定論的な推論カーネルです。

- IR とテキスト構文: JSON の IR（Daigo IR）とテキスト構文（`.daigo`、`when ... unless ...`）。互いに変換できます。
- 4 つの操作: `infer`（演繹と証明木）、`abduce`（不足情報の逆算）、`diagnose`（MUS、MCS、成り立たない理由）、`audit`（監査）。
- Impact Diff: `daigo diff` で、2 つの版のあいだで結論や制約違反が変わるものをすべて挙げます。
- 行動の検証と合成: `action` で状態を変える操作を書き、`verify_plan`（提案された行動列の事前検証と反例）と `plan`（最小コストの行動列）を使えます。
- MCP サーバー: `daigo serve --mcp` で、AI エージェントから照会と検証のツールとして呼べます。
- 自然言語ゲートウェイ（L3）: `daigo ask` で、文章を LLM が IR に翻訳し、カーネルが確かめてから実行します。誤りは候補を添えて LLM に差し戻します（CEGIS）。
- 知識の扱い: 来歴、有効時間と記録時間（二軸時間）、権限の階梯と `sealed`、モジュールと名前空間、外部データの遅延取得。
- 証跡: Decision Receipt（署名つき）と、オフラインでの完全再生。

ルールは `.daigo` の 1 言語だけで書きます。Datalog・`clingo`・`z3` のどれを使うかはカーネルが自動で振り分けるため、ソルバごとに書き分ける必要はありません。

## OPA / Cedar との違い

単純な 2 値（許可／拒否）の認可判定だけなら、実績のある OPA や AWS Cedar を選ぶのが適切です。DaigoEngine は 2 値判定だけでは足りない次の場面を対象にしています。

| やりたいこと | OPA / Cedar | DaigoEngine |
| --- | --- | --- |
| 入力が足りないとき | エラーまたは部分評価 | 最悪コスト最小の質問木を逆算（`abduce`） |
| 推定値の扱い | 通常の入力と同じ | 未確認の `assume` として汚染追跡 |
| 矛盾・不成立時 | 拒否を返す | MUS と重みつき最小修正案（`diagnose`） |
| 複数手順の検証・計画 | 対象外 | `verify-plan` と `plan` |
| 時間軸と監査 | 外部ツールで対応 | 二軸時間ストアと署名つきオフライン再生 |

## 構成

| 層 | 実装 |
| --- | --- |
| L0 ストア | SQLite（`daigo store`）。追記のみで、記録時刻と撤回時刻を持つ |
| L1 IR | `src/ir.rs`（JSON）、`src/syntax.rs`（テキスト構文）、`src/kb.rs`（モジュール解決） |
| L2 カーネル | `src/engine.rs`（Datalog）、`src/asp.rs`（clingo）、`src/smt.rs`（z3）、`src/abduce.rs`、`src/diagnose.rs`、`src/audit.rs`、`src/diff.rs`、`src/plan.rs` |
| 証跡 | `src/receipt.rs`（Receipt、ed25519 署名、再生） |
| CLI | `src/main.rs`、`src/report.rs`（人向けの表示。英語か日本語） |
| 言語 | `src/lang.rs`（人向けの文言の `--lang` / `DAIGO_LANG`） |
| MCP | `src/mcp.rs`（JSON-RPC 2.0、標準入出力） |
| L3 | `src/gateway.rs`（翻訳、グラウンディング、CEGIS、要約の照合）。cargo feature `l3` |
| 契約 | `src/contract.rs`（JSON の版、エラーコード、終了コード、JSON Schema）、`schemas/` |

カーネル（L0〜L2）は LLM を使いません。同じ入力からは、同じ出力（JSON）が 1 バイトも違わずに出ます。

クレート `daigo-engine` は、ライブラリ（`src/lib.rs`、`daigo_engine`）とコマンド `daigo`（`src/main.rs`）からなります。CLI、MCP サーバー、人向けの表示はコマンドの側にあり、そのほかはライブラリにあります。

- `cargo install --git https://github.com/tomohir0m/daigo-engine` で `daigo` コマンドが入ります。
- ライブラリの API は、当面 0.x の不安定な扱いです。ほかのリポジトリからは、CLI の `--json`、MCP、IR、Receipt を使ってください（「互換性の方針」を参照）。

### cargo feature

| feature | 既定 | 内容 |
| --- | --- | --- |
| `l3` | 有効 | `daigo ask`（自然言語ゲートウェイ）と、LLM を呼ぶ HTTP クライアント（ureq、TLS） |

`--no-default-features` でビルドすると、HTTP と TLS の依存がない軽いコアになります（`daigo` の大きさは 11.3 MB → 8.3 MB）。このとき `daigo ask` はなく、呼ぶと `usage` のエラーになります。

## インストール

[GitHub Releases](https://github.com/tomohir0m/daigo-engine/releases) のアーカイブには `daigo`・`clingo`・`z3` が同梱されています（Linux `x86_64`、macOS `arm64` / `x86_64`、Windows `x86_64`）。ソルバを別途入れる必要はありません。

Linux / macOS:

```sh
curl -fsSL https://raw.githubusercontent.com/tomohir0m/daigo-engine/main/scripts/install.sh | sh
```

Windows（PowerShell）:

```powershell
irm https://raw.githubusercontent.com/tomohir0m/daigo-engine/main/scripts/install.ps1 | iex
```

ソースからビルドする場合（Rust、`clingo` 5.6 以降、`z3` 4.8 以降が必要）:

```sh
cargo install --git https://github.com/tomohir0m/daigo-engine
```

## ビルド

必要なもの:

- Rust（stable）
- clingo 5.6 以降
- z3 4.8 以降
- Python 3 と `jsonschema`（エンドツーエンドテストだけ）

```sh
cargo build --release   # target/release/daigo
sh scripts/test.sh      # 単体テストとエンドツーエンドテスト（cargo の引数を渡せる。例: --no-default-features）
```

`clingo` と `z3` は `DAIGO_CLINGO` / `DAIGO_Z3`、`daigo` と同じディレクトリのバイナリ、`PATH` の順に探します。

### Docker

`daigo`・`clingo`・`z3` と検証パックをまとめたコンテナイメージです。ローカルにソルバを入れずに試せます。

```sh
docker build -t daigo-engine .
docker run --rm daigo-engine abduce 'allow("req4")' packs/iam_guard/kb --valid-at 2026-05-01
docker run --rm -v "$PWD:/data" daigo-engine audit /data/kb
```

## 使い方

```sh
K=packs/iam_guard/kb
daigo audit $K --valid-at 2026-05-01
daigo infer 'deny("req1")' $K --valid-at 2026-05-01
daigo abduce 'allow("req4")' $K --valid-at 2026-05-01
daigo abduce 'allow("req4")' $K --valid-at 2026-05-01 -a change_rows=500 -a has_incident=true
daigo diagnose $K packs/iam_guard/scenarios/conflict --valid-at 2026-05-01
daigo diagnose --goal 'allow("req5")' $K --valid-at 2026-05-01
daigo run $K packs/iam_guard/queries.daigo        # ファイルの中の query 文を実行
```

- `--json` を付けると、機械向けの JSON を出します（形式は「互換性の方針」を参照）。
- `--receipt` を付けると、Receipt を発行します（`--sign 鍵` で署名つき）。
- ゴールの述語名は、一意ならモジュール名を省略できます。
- 人向けの文言（表示、標準エラーのエラー、`--help`、MCP の `content` / `description` / `instructions`、JSON の中の `message` / `reason`）は、既定で英語です。日本語にするには `--lang ja` を付けるか、環境変数 `DAIGO_LANG=ja` を設定します。両方あれば `--lang` が優先です。JSON の形、フィールド名、スキーマの版、エラーコード、終了コードは言語によって変わりません。知識ベースに書かれた文言（`@ask` の質問、仮定の理由）は書かれたまま出します。

### Impact Diff

ルールや事実を変えたとき、どの判定がどう変わるかを、根拠つきで一覧にします。比べる版は次の 3 通りで選べます。

```sh
# ファイル: 位置引数は両方に共通。--new のモジュールが同じ名前のモジュールを置き換える
daigo diff $K --new packs/iam_guard/changes/prod_guard_2_2.daigo --valid-at 2026-05-01

# 有効日: 施行・失効の前後
daigo diff $K --old-valid-at 2026-03-01 --new-valid-at 2026-05-01 --goal 'allow(R)'

# ストアの記録時刻: 記録の前後
daigo diff --db kb.db --old-known-at 2026-02-15T00:00:00Z --new-known-at 2026-03-02T00:00:00Z --valid-at 2026-05-01
```

- 比べる対象: `--goal` を省略すると、ルールで導くすべての述語と、すべての制約違反を比べます。
- 値の種類: 結論は「成り立つ」「成り立たない」「回答しだい」の 3 つで比べます。回答しだいのものは、z3 で実際に起きうるものだけを残します。
- 根拠: 新たに成り立つものには新しい根拠を、成り立たなくなったものには以前の根拠を付けます。
- 変わった文: 追加・削除された文と、有効期間による施行・失効も挙げます。
- CI: `--fail-on-change` を付けると、変化があるときに終了コード 1 を返します。

例（パックの改定案 `changes/prod_guard_2_2.daigo`、本番の注文テーブルの読み取りを監査役に限る）:

```text
変化 2 件（変わらなかったもの 18 件）:
  [成り立つ → 成り立たない] ops.prod_guard.allow("req2")
  [成り立たない → 成り立つ] ops.prod_guard.deny("req2")
```

### 行動の検証（verify_plan）と合成（plan）

`action` は状態を変える操作です。前提（`pre` と `unless`）が成り立つときだけ実行でき、`del` の事実を消して `add` の事実を加えます。結論はそのたびに導き直します。

```text
action grant_role(U, Role) [cost: 3, authority: corporate_policy]:
  pre sec.user(U), role_kind(Role)
    unless sec.role(U, Role)
  add sec.role(U, Role)
```

```sh
# 実行前の検証: 各手順の前提、絶対制約への新たな違反、最後のゴール
daigo verify-plan packs/iam_guard/kb --valid-at 2026-05-01 --step 'grant_role("bob", "admin")'
# 行動列の検証: NG（実行してはいけない）
#   理由: 手順 1 の ops.runbook.grant_role("bob", "admin") で絶対制約に違反します
#   [新たな違反] sec.core.c_admin_mfa(U="bob")  ← 証明木つき

# ゴールに届く最小コストの行動列
daigo plan 'sec.admin("bob")' packs/iam_guard/kb --valid-at 2026-05-01
#   1. ops.runbook.enable_mfa("bob")
#   2. ops.runbook.grant_role("bob", "admin")
```

- 判定:
  - `ng`: 前提が成り立たない、絶対制約に新たに違反する、またはゴールが成り立たない。最初の `ng` の手順で止まり、反例（違反の証明木、前提が成り立たない理由）を返します。
  - `unknown`: 未回答の hole しだいです。
  - `ok`: 実行してよい。未確認の仮定に依存するときは `requires_confirmation` が付きます。
- 不変条件: 開始時点ですでにある違反は、手順の失敗とはみなしません。新たに生じた違反だけを数えます。
- 権限: 行動が加える事実は、その行動の `authority`（省略時は `team_rule`）を持ちます。そのため、下位権限の行動で sealed ルールは外せません。既にある事実を上位権限の行動で加え直すと権限が上がり、`plan` は権限だけが違う状態も別の状態として扱います。
- plan の探索: 均一コスト探索です。前提が確実に成り立つ行動だけを展開し、絶対制約に違反する状態は通りません。`--max-steps`（既定 6）と `max_nodes` で打ち切ります。見つかった行動列には verify_plan の検証結果を付けます。
- 証跡: `--receipt` で Receipt を出し、`replay` で再生できます（手順も記録します）。

### MCP サーバー

```sh
daigo serve --mcp packs/iam_guard/kb [--db store.db] [--receipt --sign key]
```

標準入出力で JSON-RPC 2.0（1 行 1 メッセージ）を受け付けます。ツールは照会と検証だけで、知識ベースやストアを変えるものはありません。知識ベースは呼び出しごとに読み直します。

| ツール | 内容 |
| --- | --- |
| `describe` | 述語、行動、hole、制約の一覧 |
| `infer` / `abduce` / `diagnose` / `audit` | 4 つの操作 |
| `verify_plan` | 行動列の事前検証（`steps`、`goal`） |
| `plan` | 最小コストの行動列（`goal`、`max_steps`） |

各ツールは `answers`（hole への回答）、`valid_at`、`input`（`--input-json` と同じ形の事実・仮定・回答。その呼び出しだけに効く）を受け取ります。`infer` と `verify_plan` は `verdict: true` で判定だけを返します（`structuredContent` は `daigo.verdict/1`）。結果は、人向けの説明（`content`、`--lang` の言語）と JSON（`structuredContent`）の両方で返します。誤った入力は `isError: true` で返します。

MCP クライアントの設定例（`mcpServers` の形式で設定するクライアントの場合）:

```json
{ "mcpServers": { "daigo": { "command": "daigo", "args": ["serve", "--mcp", "/path/to/kb"] } } }
```

### 自然言語からの照会（L3）

```sh
daigo ask '依頼 req6: bob が本番の orders テーブルに write したい。変更は 50 行。' packs/iam_guard/kb \
  --llm ollama:qwen2.5:3b --examples packs/iam_guard/l3_examples.jsonl --valid-at 2026-05-01
# 翻訳（ollama:qwen2.5:3b、1 回目で確定）
#   操作: abduce ops.prod_guard.allow("req6")
#   仮定（未確認）: ops.prod_guard.request("req6", "bob", "write", "prod", "orders") — 「…」から推定（入力にない値: env="prod"）
#   回答: ?ops.prod_guard.change_rows = 50  根拠「変更は 50 行」
# （以下、カーネルの判定と証明木）
```

LLM は翻訳だけをします。判定、数値、証明木はすべてカーネルが出します。

- LLM:
  - `--llm` は `ollama:モデル`、`openai:モデル`（OpenAI 互換 API）、`exec:コマンド` のどれかです。環境変数 `DAIGO_LLM` でも指定できます。
  - API キーは環境変数 `DAIGO_LLM_API_KEY`（なければ `OPENAI_API_KEY`）から読みます。
  - `exec:` は `--allow-exec` が必要です。標準入力に `{"messages", "schema"}` を受け取ります。
- スキーマ強制:
  - 知識ベースの公開の語彙（export された述語、hole、行動）から JSON Schema を作り、LLM の出力をそれに制約します。
  - 述語名、引数の数、enum の値、整数の範囲は、出力の時点で外れません。
- カーネルでの検査: スキーマを強制できない LLM もあるので、同じ内容をカーネルでも確かめます。誤りは `TranslationError` として、候補（近い名前、enum の値）を添えて差し戻します。差し戻しは `--max-retries`（既定 3）回までです。LLM が前と同じ出力を返したら、その時点で打ち切ります。
  - 名前、引数の数、型
  - 既知の値の位置の取り違え（例: 依頼 ID の位置に利用者名）
  - 入力にも知識ベースにもないゴールの値（わからない値は変数にさせる）
  - 質問しているゴールそのものを事実として書くこと
  - verify_plan 以外での手順
- 範囲外（`Unanswerable`）: LLM が範囲外と答えたら、差し戻さずにそのまま返します。
- グラウンディング:
  - 事実は、根拠の引用（`quote`）が入力にそのまま含まれ、すべての値がその引用の中に書かれているときだけ `fact` になります。英数字の値は語として一致する必要があります（`product` の中の `prod` は数えません）。言い換えた値（「本番」→ `prod`）や、引用が入力にないものは `assume(confirmed: false)` に降格し、理由を残します。
  - hole への回答は、数や文字列が入力に書かれているときだけ使います。真偽の答えは推定になるので使わず、候補として示します（abduce がその質問を聞きます）。
  - 知識ベースにすでにある事実は加えません。
- 翻訳例: `--examples`（1 行に 1 つ `{"input", "output"}`）で few-shot の例を渡せます。例は読み込むときにカーネルで検査するので、知識ベースと食い違った例は使えません。パックには `packs/iam_guard/l3_examples.jsonl` があります。
- 要約: `--explain` で、LLM が判定結果を要約します。判定結果にない名前や数を使った要約は採用しません。
- 再生: 翻訳結果は `l3.input` モジュールとして知識ベースに加えてから実行します。そのため Receipt は LLM なしで再生できます。`--save-input` でモジュールを保存でき、`--translate-only` で翻訳と検査だけをします。

qwen2.5:3b では、例を渡すと、依頼の判定、行動列の検証、事実の照会、範囲外の判定を 1 回目で正しく翻訳できました。「許可されない依頼はどれ？」を、変数でなく既知の依頼 ID に翻訳するような誤りは残ります。カーネルの検査で防げるのは、入力や知識ベースと食い違う誤りだけです。

### 構造化された入力（--input-json）と判定（--verdict）

フックやほかのプログラムから、その場の状況を事実として渡して判定させるための機能です。

```sh
echo '{"facts": [{"pred": "request", "args": ["h1", "alice", "read", "prod", "orders"]}], "source": "hook"}' \
  | daigo infer 'allow("h1")' packs/iam_guard/kb --input-json - --verdict --json
```

- 入力の形: `{"facts": [...], "assumptions": [...], "answers": {...}, "source": "..."}` です（`schemas/input.schema.json`）。
  - `facts`: 事実。各要素は `{"pred", "args", "location"?}` です。述語名は、一意ならモジュール名を省略できます。
  - `assumptions`: 未確認の仮定。これに依存する結論は要確認になります。`reason` を書けます。
  - `answers`: hole への回答。`-a` と併用でき、`-a` が優先されます。
  - `source`: 証明木に記録する出どころ（既定は `input`）。
- 書けない述語: ルールで導かれる述語（`allow` など）と外部データの述語は `invalid_input` で拒否します。入力から結論そのものを差し込めないようにするためです。型や引数の数も検査します。
- 受け取り方: `-` なら標準入力から読みます。照会の操作と `run` で使えます。`diff` では使えません。
- Receipt: 入力は `daigo.input` モジュールとして Receipt のスナップショットに入るので、入力ファイルがなくても再生できます。
- 判定（`--verdict`）: `infer` と `verify-plan` に付けると、`allow` / `deny` / `needs_confirmation` だけを返します（JSON は `daigo.verdict/1`）。終了コードは 0 / 1 / 4 です。

| 操作 | allow | deny | needs_confirmation |
| --- | --- | --- | --- |
| `infer` | ゴールが確定して成り立つ | 成り立たない | 未回答の hole しだい、または未確認の仮定に依存 |
| `verify-plan` | すべての手順が通る | 手順が通らない（違反した制約を `violations` に） | 未回答の hole しだい、または未確認の仮定に依存 |

- 予算の上限で探索を打ち切ったときは、allow や deny を返さず、必ず `needs_confirmation` にします。
- `needs_confirmation` のときは `unanswered_holes` に未回答の hole を入れます。聞く順番は `abduce` で求められます。

遅延の目安: iam_guard パックで 1 回ずつ起動したときの中央値です（Linux）。

| 呼び出し | 中央値 |
| --- | --- |
| `infer --verdict --input-json -` | 約 29 ms |
| `verify-plan --verdict` | 約 50 ms |

- 大半は z3 の起動（1 回約 14 ms）です。1 回の実行の中では、z3 のプロセスを使い回します。
- 呼び出しごとに起動する使い方で足ります。もっと速くしたいときは、`daigo serve --mcp` で常駐させてください。

### 外部コマンド（exec:）

`external ... @via("exec:コマンド")` と `@resolver("exec:コマンド")` はシェルコマンドを実行します。外から受け取った `.daigo` や LLM が書いた IR で任意のコマンドが動かないよう、既定では実行しません。

- `--allow-exec`: 実行を許します（中身を確かめた知識ベースにだけ付けてください）。
- `--exec-timeout-ms`（既定 10000）: 1 回の制限時間です。超えるとプロセスグループごと止めます。`--timeout-ms` のほうが短ければ、そちらを使います。
- 出力は 16 MiB までです。
- `file:` での取得と、Receipt の再生（記録済みの値を使う）には関係しません。

### ソルバの制限時間

- clingo: 残り時間をミリ秒単位で守ります。1 秒以上残っていれば clingo 自身の制限で途中の最善解を返し、足りなければプロセスを止めます。
- z3: 1 回の判定を残り時間（予算がなければ 10 秒）に制限します。予算を超えると z3 自体も終了します。abduce は時間切れになると `partial` を返します。

### 二軸時間ストア

```sh
daigo store load kb.db $K --at 2026-01-10T09:00:00Z
daigo store assert kb.db --module data.ctx 'fact ops.legal_hold_release("dave")' --at 2026-03-01T09:00:00Z
daigo store retract kb.db 49 --at 2026-04-01T00:00:00Z
daigo store log kb.db
daigo infer 'deny("req3")' --db kb.db --known-at 2026-02-15T00:00:00Z --valid-at 2026-05-01
```

- `--valid-at` は現実世界の日付です。各文の `@valid(from, to)` と照らします。
- `--known-at` は、エンジンがその時点で知っていたことです。ストアの記録時刻と撤回時刻で決まります。
- 記録は追記だけです。最後の記録より前の時刻では書けません。
- `load` は、ファイルと同じ内容になるように、変わった文だけを追加・撤回します。複数のモジュールを 1 回の記録として読み込みます。
- 書き込みはすべて SQLite の `BEGIN IMMEDIATE` 〜 `COMMIT` の中で行います。途中で失敗すると何も変わらず、時刻の検査が他の書き込みと競合することもありません。

### Receipt と再生

```sh
daigo keygen key.hex                     # key.hex（秘密鍵）と key.hex.pub（公開鍵）
daigo abduce 'allow("req4")' $K --valid-at 2026-05-01 --sign key.hex
daigo replay .daigo/receipts/rcpt_....json --pubkey key.hex.pub
```

- Receipt には次のものが入ります。再生は外部に一切アクセスせず、結果と証明木のハッシュを比べます。
  - スナップショットのハッシュ（本体は `.daigo/snapshots/`）
  - 問い合わせ、hole への回答、resolver で取った値
  - 外部取得の記録
  - 結果のハッシュと証明木のハッシュ
- 結果には人向けの文言が含まれるため、再生は今の言語で計算し、合わなければもう一方の言語でも確かめます。`--lang ja` で発行した Receipt は `en` でも再生でき、その逆もできます。
- 署名は ed25519 です。Receipt を書き換えると、署名が無効になります。
- Receipt に書かれた公開鍵は、それだけでは何も証明しません（改ざんした人が自分の鍵で署名し直せます）。信頼する鍵を `--pubkey`（16 進かファイル、くり返し可）で渡してください。
  - `valid`: 信頼済みの鍵の署名です。
  - `untrusted`: 署名と内容は合っていますが、鍵は Receipt 自身のものです。`--pubkey` を付けたときは NG になります。
  - `invalid`: 署名が内容と合いません（NG）。
  - `unsigned`: 署名がありません。`--require-signed` か `--pubkey` を付けたときは NG になります。

## 互換性の方針

ほかのリポジトリから安定して呼び出せるよう、次のものを公開の契約として扱います。互換性を壊す変更をするときは、該当する版を上げます。

| 契約 | 版 | 内容 |
| --- | --- | --- |
| CLI の `--json` 出力 | 各出力の `schema`（例: `daigo.infer/1`） | 形式は `schemas/<名前>.schema.json` |
| エラー | `daigo.error/1` | エラーコードと終了コード |
| 構造化された入力 | — | `--input-json` と MCP の `input`。`schemas/input.schema.json` |
| 終了コード | — | 下の表 |
| MCP | 同上 | ツール定義と、`structuredContent`（CLI の `--json` と同じ形） |
| Daigo IR | 各モジュールの `ir_version`（今は 1） | `schemas/ir.schema.json` と `.daigo` 構文 |
| Decision Receipt | `receipt_version`（今は 1） | `schemas/receipt.schema.json` |

契約に含まないもの:

- 人向けの表示（英語・日本語とも）。JSON の中の `message` や `reason` などの文言も含みます。
- Rust のライブラリ API。当面は 0.x の不安定な扱いです。

### JSON の形

```json
{ "schema": "daigo.infer/1", "op": "infer", "result": { ... }, "receipt": { ... }, "receipt_path": "..." }
```

- `op` は照会の操作（infer、abduce、diagnose、audit、verify_plan、plan）だけに付きます。
- `receipt` と `receipt_path` は `--receipt` のときだけ付きます。
- `run` は `{"schema": "daigo.run/1", "result": {"results": [各照会の JSON, ...]}}` です。
- 版つきの JSON を出すコマンドは、照会の操作のほか `--verdict`（`daigo.verdict/1`）、`ask`（`l3` のとき）、`diff`、`replay`、`run`、`store load / assert / retract / log`、`keygen` です。`parse` は IR そのもの（`ir_version` つき）を出します。
- `daigo schema` でスキーマの一覧を、`daigo schema infer` で 1 つを、`daigo schema --out schemas` ですべてを書き出せます。
- 新しい版の IR や Receipt を古いエンジンに渡すと、`unsupported_version` で止まります。

### 終了コード

| コード | 意味 | 返すとき |
| --- | --- | --- |
| 0 | 正常・許可 | 成功した。`--verdict` で allow。判定を終了コードに反映しないコマンドでは、判定によらず 0（`--verdict` なしの `infer` は、成り立たないときも 0） |
| 1 | 論理的な NG・拒否 | `--verdict` で deny、`verify-plan` が NG、`audit` にエラー、`diff --fail-on-change` で変化あり、`replay` が不一致・署名 NG |
| 2 | 引数・入力のエラー | 下の表のエラーコードのうち、入力に関するもの |
| 3 | 実行時のエラー | ソルバ、LLM、外部データ、ストア、入出力、内部のエラー。`ask` の翻訳が失敗したとき（結果の JSON は出す） |
| 4 | 未確定・要確認 | `--verdict` で needs_confirmation。`verify-plan` が未回答の hole しだい（`unknown`）、`ok` でも未確認の仮定に依存するとき、予算の上限で打ち切ったとき |

- `run` は、照会のうち最も重いもの（1 > 4 > 0）を返します。
- `ask` は、翻訳できたときは実行した照会の終了コードを返します。

### エラー

エラーのときは、標準エラーに人向けのメッセージ（`--lang` の言語）を出します。`--json` を付けたときは、標準出力にも次の JSON を出します。

```json
{ "schema": "daigo.error/1", "error": { "code": "invalid_goal", "message": "…", "exit_code": 2 } }
```

| コード | 終了コード | 内容 |
| --- | --- | --- |
| `usage` | 2 | コマンドや引数の誤り |
| `invalid_input` | 2 | そのほかの入力の誤り（ファイルがない、値が不正など） |
| `syntax_error` | 2 | `.daigo` 構文や IR の JSON の誤り |
| `unsupported_version` | 2 | このエンジンより新しい版の IR や Receipt |
| `invalid_kb` | 2 | 知識ベースとして解決できない（import、型、重複など） |
| `invalid_goal` | 2 | ゴールや手順の誤り |
| `invalid_answer` | 2 | hole への回答の誤り |
| `exec_denied` | 2 | `--allow-exec` なしで `exec:` を使おうとした |
| `solver_error` | 3 | clingo や z3 の失敗・時間切れ |
| `llm_error` | 3 | LLM に接続できない、応答が読めない |
| `external_error` | 3 | 外部データの取得の失敗・時間切れ |
| `store_error` | 3 | ストア（SQLite）の失敗 |
| `io_error` | 3 | ファイルの書き込みなどの失敗 |
| `internal_error` | 3 | エンジンの不具合。分類されていないエラーもここに入れ、入力の誤りとは扱いません |

### 契約を変えるとき

- `tests/run_tests.py` は、`schemas/` が実装から生成したものと一致することを確かめます。また、テスト中に出たすべての `--json` 出力をスキーマで検査し、代表的な出力を `tests/snapshots/` と比べます。
- 出力の型を変えたら、`daigo schema --out schemas` で再生成します。代表的な出力が変わったら、`UPDATE_SNAPSHOTS=1 python3 tests/run_tests.py` で更新します。互換性を壊す変更なら版を上げます（`SCHEMA_VERSION` は `src/contract.rs`、`IR_VERSION` は `src/ir.rs`、`RECEIPT_VERSION` は `src/receipt.rs`）。

## テキスト構文

文は行の先頭から書き、字下げした行は前の文の続きです。`#` からその行の終わりまではコメントです。

```text
module ops.prod_guard @version("2.1.0")
import sec.core as sec @version("^1.0")
export allow, deny
authority statutory > corporate_policy > team_rule > llm_assumed   # 省略時はこの順

type env = enum("dev", "staging", "prod")
type row_count = int(0, 1000000)
pred request(id: id, actor: id, action: str, env: env, table: str)
external batch_running(table: str) @via("file:fixtures/k8s.json") @ttl("10s")

fact request("req1", "bob", "write", "prod", "users_tbl") @src("ctx:request", "#1") @valid("2026-01-01", _)
hole ?oncall_ok : bool @ask("オンコール責任者の承認は得ていますか？") @cost(2) @resolver("file:answers.json")
assume request("req4", "bob", "write", "prod", "orders") @by("llm") @confirmed(false) @reason("…")

sealed rule r_frozen [authority: statutory, priority: 40] @src("ISMS.md", "A.9.2.6"):
  deny(R) when request(R, U, _, _, _), sec.frozen_account(U)
    unless legal_hold_release(U)

constraint c_no_conflict [hard, authority: statutory]: forbid allow(R), deny(R)
constraint c_mfa [hard]: require mfa_enabled(U) for admin(U)
constraint c_few [soft, weight: 2]: forbid allow(R), request(R, _, "write", "prod", _)

bridge principal(U) = sec.user(U)
action execute(R) [cost: 1]: pre allow(R) unless executed(R) add executed(R)
query abduce(allow("req4")) @as_of(valid: "2026-05-01") @budget(timeout_ms: 500, max_nodes: 4096)
query verify_plan(allow("req4")) @steps("execute(\"req4\")")
query plan(executed("req4")) @budget(max_steps: 3)
```

書き方の約束:

- 値: 大文字か `_` で始まる名前は変数です。`?name` は hole です。小文字の名前は文字列として扱います。
- 日付と計算: 日付は `date("2026-04-01")` と書きます。計算は `+ - *` で、日付どうしの差は日数になります。
- 比較と束縛: 比較は `== != < <= > >=` です。`X == A + B` は、X が未束縛なら値を入れます。
- unless: `unless A, B` は「A かつ B なら発火しない」です。`unless` を 2 つ書くと、それぞれが例外になります。

`daigo parse`（テキスト → IR）、`daigo unparse`（IR → テキスト）、`daigo fmt`（整形）で、2 つの形を行き来できます。

## 意味論（実装で決めたこと）

- 未回答の hole（三値）: 未回答の hole を含む比較は「不明」です。
  - 結論は「成り立つ」「成り立たない」「回答しだい」に分かれ、勝手に補完しません。
  - 「回答しだい」は、z3 で回答を数え上げて、実際に起きるものだけを残します。
- sealed: sealed ルールの `unless` は、そのルール以上の権限の根拠（事実と、上位ルールだけの導出）でしか成り立ちません。
  - 下位権限のルールが例外を導いても、数えません。
  - audit はこれをエラーとして報告します。
- 未確認の仮定: 未確認の仮定に依存する結論には `requires_confirmation` が付きます。
  - 依存するかどうかは、仮定を除いた導出でも成り立つかで判定します。
- 層化できないプログラム: `unless` が循環するプログラムは clingo で安定モデルを求めます。
  - すべてのモデルで成り立つ結論は「成り立つ」、一部だけなら「一部の安定モデル」です。
  - 成り立つ結論の証明は、`unless` がどの安定モデルでも成り立たない導出からルールの木として組み直します。そうした導出が 1 つに決まらない結論は `by: "asp"` のままです。
- abduce: hole を含む比較の真偽の組み合わせを z3 で列挙し、それぞれを評価します。
  - z3 に渡す前に、結論（ゴール、確認が必要かどうか、絶対制約の違反）に影響しうる条件だけを、導出をさかのぼって選びます。ほかのインスタンスのための条件は聞きません。
  - 文字列の hole に知らない値が入る場合は「他の値」として扱い、記号表には足しません。
  - 結論が同じになる答えはまとめます（例: `?limit >= 7` と `?limit < 7`）。
  - そのうえで、最悪の場合の質問コストが最小になる質問の木を作ります。関係する hole が 10 個を超えると、順序は貪欲法（コストあたりのエントロピー減少）で決め、出力に `heuristic: true` を付けます。
  - 結論を左右しない hole は聞きません。
- diagnose:
  - MUS: 削除フィルタで求めます（カーネルで再評価）。
  - MCS: clingo の最適化で求めます。
    - 費用は、未確認の仮定 1、確認済みの仮定 3、事実 5、ルール 10+10×権限、です。
    - sealed ルールとブリッジは外しません。
    - 優先制約は、下位の目的として最小化します。
- priority: 結論どうしの上書きは `unless` と権限（sealed）で決まり、`priority` は次の 3 か所で使います。
  - diagnose: 同じコストの修正案が複数あるときは、優先度の低いルールを外す案を選びます。
  - 優先制約: 権限が上の制約を先に満たし、権限が同じなら優先度の高い制約を先に満たします（その次が weight）。
  - audit: 例外を導くルールの優先度が、それを例外とするルールより低いと `priority_inversion` を警告します（例外は原則より高い優先度で書く、という約束です）。
- budget: `timeout_ms` か `max_nodes` に達すると、`status: "partial"` と理由を返します。

## 検証パック: クラウド IAM・運用ガード

`packs/iam_guard/` には 4 つのモジュールがあります。

- `sec.core`: アカウントと権限
- `ops.prod_guard`: 本番環境への操作ガード
- `data.ctx`: 人事 DB、IdP、依頼の文脈（データ）
- `ops.runbook`: 運用の行動（依頼の実行、MFA の有効化、役割の付与と剥奪、凍結解除の記録）

このほかに、シナリオが 2 つあります。

- `conflict`: 多要素認証のない管理者
- `override`: 部署ルールで凍結を解除しようとする

| 機能 | 確かめる例 |
| --- | --- |
| 例外の上書き | `r_prod_deny` に、下位権限の `r_emergency` と `r_small_change` が例外を作る |
| sealed | `r_frozen` の解除を `team_rule` からは導けない |
| hole と質問の順 | `allow("req4")` は change_rows → has_incident → oncall_ok の順に聞く（最悪コスト 4） |
| 時間軸 | `r_small_change` は 2026-04-01 施行。carol の役割は 2026-03-31 まで |
| 外部データ | `batch_running` を JSON から遅延取得し、Receipt に凍結する |
| MUS / MCS | erin と frank の管理者 MFA 違反。最小修正は、仮定と事実を 1 つずつ外す |
| verify_plan | MFA なしで bob を管理者にすると NG（反例つき）。凍結解除を記録しても req3 は実行できない |
| plan | bob を管理者にするには、MFA の有効化 → 役割の付与（コスト 4） |

## テスト

- 単体テスト: `cargo test`、14 件（`l3` なしでは 13 件）。
  - 構文の往復（action、plan、verify_plan を含む）、バージョン、日付
  - 否定、三値、sealed、有効期間、「他の値」の記号
  - ストアの失敗時の巻き戻し、過去の時刻での書き込みの拒否
- エンドツーエンド: `tests/run_tests.py`、200 件。Python の `jsonschema` を使います。`l3` なしでビルドした `daigo` では、L3 の検査を飛ばして 179 件です（`DAIGO=パス python3 tests/run_tests.py`）。
  - パックの全シナリオ
  - Impact Diff（ファイル、有効日、記録時刻の 3 通りと、終了コード）
  - verify_plan（OK、NG と反例、未確定、未確認の仮定）、plan（最小コストの行動列、到達できないゴール）
  - MCP（initialize、通知、tools/list、tools/call、エラー、input、verdict）
  - 構造化された入力と判定（標準入力・ファイル、拒否する述語、型の検査、回答、仮定、Receipt の再生）
  - 契約（スキーマの一致、全 `--json` 出力のスキーマ検査、スナップショット（英語）、エラーコード、入力の誤りが内部エラーにならないこと、終了コード、版の検査）
  - L3（台本どおりに答える偽の LLM `tests/fixtures/llm/fake_llm.py` で、差し戻し、打ち切り、範囲外、降格、回答の扱い、循環の検出、要約の照合、翻訳例の検査、Receipt の再生）
  - 安定モデル、再帰、日付計算、複数リテラルの unless、resolver
  - exec の許可・制限時間、優先度（修正案の選択と警告）、文字列の hole
  - Receipt の再生、改ざん・別の鍵での再署名・署名なしの検出、二軸時間ストア、決定性、IR の往復、整形の冪等性
  - 言語（`--lang` と `DAIGO_LANG` の優先順位、`en` / `ja` で JSON の形と終了コードが同じこと、`--help`、MCP、言語をまたいだ Receipt の再生）
  - 1000 段の推移閉包（50 万件、約 0.5 秒）、予算の打ち切り

## 未実装のもの

- トランザクションと並行性: `begin_tx` / `commit` / `rollback`、複数エージェントの並行制御
- インターフェース: LSP、gRPC、HTTP の各サーバー。MCP は標準入出力だけです（HTTP トランスポートはありません）
- 行動: 前提が hole しだいの行動を plan で展開すること。行動の効果に条件分岐を書くこと
- 開発ツール: `daigo test`（期待値テスト）
- データ連携: 増分 Datalog（Differential Dataflow）、イベントストリーム、クエリをまたぐ TTL キャッシュ
- LLM 連携:
  - 規則（rule、constraint）の自然言語からの翻訳。今の L3 は、照会と入力事実の翻訳だけです
  - 人間による `assume` の承認と `fact` への昇格（承認者、時刻、署名の記録）
  - GBNF での文法制約（JSON Schema だけに対応）
- 運用: マルチテナント、RBAC、PostgreSQL と RocksDB のストア
- その他:
  - MUS を z3 で抽出すること（今はカーネルでの削除フィルタ）
  - 文字列の大小比較に hole を使うこと

並列化は、abduce の分岐の評価（rayon）だけです。

## ライセンス

Apache License 2.0 です。全文は `LICENSE`、著作権表示は `NOTICE` にあります。

Copyright 2026 Tomohiro MIYAMAE

English | [日本語](README.ja.md)

# DaigoEngine

[![CI](https://github.com/tomohir0m/daigo-engine/actions/workflows/ci.yml/badge.svg)](https://github.com/tomohir0m/daigo-engine/actions/workflows/ci.yml)
[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)

A deterministic reasoning kernel written in Rust, designed to sit between an LLM (or application layer) and live data.

The name comes from the 1980s Fifth Generation Computer Systems project (*daigo* = fifth): instead of letting a statistical model guess through policies and exceptions, the kernel handles deduction, abduction, conflict diagnosis, and planning deterministically, and returns proof trees for every answer.

- IR and text syntax: JSON IR (`Daigo IR`) and a `.daigo` text format (`when ... unless ...`), round-trippable via `parse`, `unparse`, and `fmt`.
- Core queries: `infer` (deduction with proof trees), `abduce` (minimal-cost question trees for missing inputs), `diagnose` (MUS, weighted MCS, and why-not explanations), and `audit` (static and logical checks).
- Impact diff: `daigo diff` lists every conclusion and constraint violation that changes between two module versions, effective dates, or store timestamps.
- Actions and planning: `action` rules with `verify-plan` (pre-execution check with counterexamples) and `plan` (minimum-cost valid action sequence).
- MCP server: `daigo serve --mcp` exposes read-only query and verification tools over stdio JSON-RPC 2.0.
- Natural-language gateway (L3): `daigo ask` translates free text into IR using schema-constrained LLM output, grounds values against the input, and runs a CEGIS retry loop (`l3` cargo feature).
- Knowledge model: provenance, bi-temporal validity (`@valid` + append-only recording/retraction times), authority hierarchies with `sealed` rules, versioned modules, and lazy external predicates.
- Audit trail: ed25519-signed Decision Receipts with offline deterministic replay.

Rules are written in one `.daigo` syntax (`when ... unless ...`). The kernel routes automatically to Datalog, `clingo`, or `z3` as needed; policy authors do not write solver-specific code.

## When to use it (vs OPA / Cedar)

For straightforward binary allow/deny authorization, mature engines like OPA or AWS Cedar are the better choice. DaigoEngine targets cases where binary evaluation is not enough:

| Need | OPA / Cedar | DaigoEngine |
| --- | --- | --- |
| Missing inputs | error or partial residual | minimum-cost question tree (`abduce`) |
| Unconfirmed guesses | treated as regular input | tracked as `assume` (`requires_confirmation`) |
| Conflicts / failures | deny verdict | MUS + weighted minimal repair (`diagnose`) |
| Multi-step actions | out of scope | `verify-plan` and `plan` |
| Time & audit | external tooling | built-in bi-temporal store & signed replay |

## Architecture

| Layer | Implementation |
| --- | --- |
| L0 store | `src/store.rs` (append-only SQLite with recording/retraction times) |
| L1 IR | `src/ir.rs`, `src/syntax.rs`, `src/kb.rs` (module & version resolution) |
| L2 kernel | `src/engine.rs` (Datalog), `src/asp.rs` (clingo), `src/smt.rs` (z3), `src/abduce.rs`, `src/diagnose.rs`, `src/audit.rs`, `src/diff.rs`, `src/plan.rs` |
| Receipts | `src/receipt.rs` (snapshots, ed25519 signing, offline replay) |
| CLI | `src/main.rs`, `src/report.rs` (human-readable text output, English or Japanese) |
| Language | `src/lang.rs` (`--lang` / `DAIGO_LANG` for human-facing text) |
| MCP | `src/mcp.rs` (JSON-RPC 2.0 over stdio) |
| L3 gateway | `src/gateway.rs` (schema translation, grounding, CEGIS; `l3` feature) |
| Contract | `src/contract.rs` (versioned JSON, error/exit codes, JSON Schema), `schemas/` |

Layers L0-L2 never call an LLM. Given identical inputs, the JSON output is byte-for-byte identical.

The `daigo-engine` crate ships both a library (`src/lib.rs`, `daigo_engine`) and the `daigo` binary (`src/main.rs`). CLI parsing, MCP, and text formatting live in the binary; the rest is in the library.

```sh
cargo install --git https://github.com/tomohir0m/daigo-engine
```

The Rust library API is unstable while `0.x`. External tools and separate repositories should target the CLI (`--json`), MCP, IR, and Receipt formats (see [Compatibility contract](#compatibility-contract)).

### Cargo features

| Feature | Default | Scope |
| --- | --- | --- |
| `l3` | on | `daigo ask` and HTTP/TLS client (`ureq`) |

Building with `--no-default-features` strips HTTP and TLS dependencies (`daigo` binary shrinks from 11.3 MB to 8.3 MB). Without `l3`, `daigo ask` is omitted and returns `usage`.

## Install

Prebuilt archives on [GitHub Releases](https://github.com/tomohir0m/daigo-engine/releases) bundle `daigo`, `clingo`, and `z3` for Linux (`x86_64`), macOS (`arm64` / `x86_64`), and Windows (`x86_64`), so no separate solver installation is required.

Linux / macOS:

```sh
curl -fsSL https://raw.githubusercontent.com/tomohir0m/daigo-engine/main/scripts/install.sh | sh
```

Windows (PowerShell):

```powershell
irm https://raw.githubusercontent.com/tomohir0m/daigo-engine/main/scripts/install.ps1 | iex
```

From source (requires Rust, `clingo` 5.6+, and `z3` 4.8+):

```sh
cargo install --git https://github.com/tomohir0m/daigo-engine
```

## Building

Requirements:

- Rust (stable)
- `clingo` 5.6+
- `z3` 4.8+
- Python 3 + `jsonschema` (end-to-end test suite only)

```sh
cargo build --release   # target/release/daigo
sh scripts/test.sh      # unit + e2e tests (forwards cargo flags, e.g. --no-default-features)
```

`clingo` and `z3` are resolved in order: `DAIGO_CLINGO` / `DAIGO_Z3`, sibling binaries placed next to `daigo`, then `PATH`.

### Docker

The container image bundles `daigo`, `clingo`, `z3`, and the reference packs so you can run it without installing solvers locally:

```sh
docker build -t daigo-engine .
docker run --rm daigo-engine abduce 'allow("req4")' packs/iam_guard/kb --valid-at 2026-05-01
docker run --rm -v "$PWD:/data" daigo-engine audit /data/kb
```

## Usage

```sh
K=packs/iam_guard/kb
daigo audit $K --valid-at 2026-05-01
daigo infer 'deny("req1")' $K --valid-at 2026-05-01
daigo abduce 'allow("req4")' $K --valid-at 2026-05-01
daigo abduce 'allow("req4")' $K --valid-at 2026-05-01 -a change_rows=500 -a has_incident=true
daigo diagnose $K packs/iam_guard/scenarios/conflict --valid-at 2026-05-01
daigo diagnose --goal 'allow("req5")' $K --valid-at 2026-05-01
daigo run $K packs/iam_guard/queries.daigo
```

- Pass `--json` for machine-readable output (versioned schemas in `schemas/`).
- Pass `--receipt` (optionally `--sign key.hex`) to emit a Decision Receipt.
- Module prefixes on goal predicates can be omitted when unambiguous.
- Human-facing text (reports, stderr errors, `--help`, MCP `content` / `description` / `instructions`, and the free-text `message` / `reason` in JSON) is English by default. Pass `--lang ja` or set `DAIGO_LANG=ja` for Japanese; `--lang` wins over `DAIGO_LANG`. The JSON structure, field names, schema versions, error codes, and exit codes do not depend on the language. Text from the knowledge base (`@ask` prompts, assumption reasons) is shown as written.

### Impact diff

Compare conclusions and constraint violations across files, effective dates, or store timestamps:

```sh
# Module file replacement
daigo diff $K --new packs/iam_guard/changes/prod_guard_2_2.daigo --valid-at 2026-05-01

# Across an effective date boundary
daigo diff $K --old-valid-at 2026-03-01 --new-valid-at 2026-05-01 --goal 'allow(R)'

# Across store recording timestamps
daigo diff --db kb.db --old-known-at 2026-02-15T00:00:00Z --new-known-at 2026-03-02T00:00:00Z --valid-at 2026-05-01
```

- Without `--goal`, every derived predicate and constraint violation is compared.
- Truth values are three-valued (`true`, `false`, `unknown`), pruned with `z3` so impossible branches do not show up as diffs.
- Newly true facts carry their new proof; newly false facts carry the old proof. Added/removed/expired statements are listed alongside.
- Pass `--fail-on-change` for CI (exits with `1` if any conclusion changes).

### Action verification (`verify-plan`) and planning (`plan`)

`action` declares a state transition: it runs only when `pre` holds and no `unless` fires, deletes `del`, adds `add`, and re-derives the model.

```text
action grant_role(U, Role) [cost: 3, authority: corporate_policy]:
  pre sec.user(U), role_kind(Role)
    unless sec.role(U, Role)
  add sec.role(U, Role)
```

```sh
# Pre-execution check (preconditions, newly introduced hard violations, optional final goal)
daigo verify-plan packs/iam_guard/kb --valid-at 2026-05-01 --step 'grant_role("bob", "admin")'
# -> ng: step 1 introduces hard violation sec.core.c_admin_mfa(U="bob") with proof tree

# Minimum-cost valid action sequence
daigo plan 'sec.admin("bob")' packs/iam_guard/kb --valid-at 2026-05-01
# -> 1. ops.runbook.enable_mfa("bob")
#    2. ops.runbook.grant_role("bob", "admin")
```

- Verdicts: `ng` stops at the first failing step with a counterexample (proof of the new violation or unmet precondition); `unknown` means an unanswered hole decides the step; `ok` sets `requires_confirmation` if any step depends on unconfirmed assumptions.
- Pre-existing violations: only violations newly introduced by the plan fail verification.
- Authority: facts added by an action inherit the action's `authority` (default `team_rule`), so lower-authority actions cannot bypass `sealed` rules. Re-adding an existing fact with higher authority raises its authority, and `plan` treats states that differ only in authority as different.
- Search: `plan` runs uniform-cost search over states with no hard violations, bounded by `--max-steps` (default `6`) and `--max-nodes`. Returned plans include their `verify-plan` output.
- Replay: `--receipt` records the steps as well, so `replay` reproduces `verify-plan` offline.

### Structured input (`--input-json`) and verdict mode (`--verdict`)

For hooks and external callers that supply runtime context without going through an LLM:

```sh
echo '{"facts": [{"pred": "request", "args": ["h1", "alice", "read", "prod", "orders"]}], "source": "hook"}' \
  | daigo infer 'allow("h1")' packs/iam_guard/kb --input-json - --verdict --json
```

- Input shape (`schemas/input.schema.json`): `{"facts": [...], "assumptions": [...], "answers": {...}, "source": "..."}`.
  - `facts`: base facts (`{"pred", "args", "location"?}`).
  - `assumptions`: unconfirmed assumptions (`reason` allowed); conclusions depending on them become `needs_confirmation`.
  - `answers`: hole answers (CLI `-a` overrides these).
  - `source`: provenance label recorded in proof trees (default `"input"`).
- Injection guard: derived predicates (such as `allow`) and `external` predicates are rejected with `invalid_input`. Callers can supply circumstances, not conclusions.
- Pass `-` to read from stdin. Supported by query commands and `run` (not `diff`). Input is snapshotted as module `daigo.input`, so receipts replay without the original input file.
- `--verdict` on `infer` and `verify-plan` collapses the response to `allow` / `deny` / `needs_confirmation` (`daigo.verdict/1`, exit codes `0` / `1` / `4`).

| Command | `allow` (0) | `deny` (1) | `needs_confirmation` (4) |
| --- | --- | --- | --- |
| `infer` | goal holds firmly | goal is false | depends on holes or unconfirmed assumptions |
| `verify-plan` | all steps pass firmly | step fails (`violations` listed) | depends on holes or unconfirmed assumptions |

Budget-truncated runs (`partial`) never return `allow` or `deny`; they always fall back to `needs_confirmation`.

Measured single-process latency on `packs/iam_guard/kb` (Linux median):

| Invocation | Median |
| --- | --- |
| `infer --verdict --input-json -` | ~29 ms |
| `verify-plan --verdict` | ~50 ms |

Most of the time is `z3` startup (~14 ms per spawn); within a single invocation, `z3` processes are reset and reused. For lower latency, keep `daigo serve --mcp` running.

### MCP server

```sh
daigo serve --mcp packs/iam_guard/kb [--db store.db] [--receipt --sign key]
```

Speaks JSON-RPC 2.0 (one message per line) over stdio. Read-only by design: no tool mutates the knowledge base or store. Files are reloaded on each call.

| Tool | Purpose |
| --- | --- |
| `describe` | Lists predicates, actions, holes, and constraints |
| `infer` / `abduce` / `diagnose` / `audit` | Four core operations |
| `verify_plan` | Pre-execution check (`steps`, optional `goal`) |
| `plan` | Minimum-cost action sequence (`goal`, `max_steps`) |

Every tool accepts `answers`, `valid_at`, and `input` (same schema as `--input-json`, scoped to that call). `infer` and `verify_plan` also accept `verdict: true` (`daigo.verdict/1`). Responses include both text (`content`) and schema-checked JSON (`structuredContent`).

Example client config:

```json
{ "mcpServers": { "daigo": { "command": "daigo", "args": ["serve", "--mcp", "/path/to/kb"] } } }
```

### Natural-language gateway (L3, `daigo ask`)

```sh
daigo ask 'Request req6: bob wants to write to prod orders, 50 rows.' packs/iam_guard/kb \
  --llm ollama:qwen2.5:3b --examples packs/iam_guard/l3_examples.jsonl --valid-at 2026-05-01
```

The LLM only translates. Decisions, arithmetic, and proof trees come solely from the kernel.

- Backends: `--llm` accepts `ollama:<model>`, `openai:<model>` (any OpenAI-compatible API), or `exec:<cmd>` (requires `--allow-exec`). Can also be set via `DAIGO_LLM`; API keys are read from `DAIGO_LLM_API_KEY` or `OPENAI_API_KEY`.
- Schema generation: builds a JSON Schema directly from the knowledge base's exported predicates, holes, and actions, constraining predicate names, arities, enum values, and integer bounds at decode time.
- Kernel verification and CEGIS: re-checks every field (names, arities, types, swapped known arguments, invented constants in goals, circular facts restating the goal, steps on non-`verify_plan` ops). Errors are returned to the LLM with closest candidates up to `--max-retries` (default `3`), stopping early if the LLM repeats itself.
- Out-of-scope (`unanswerable`): returned immediately without retrying, so small models do not substitute a nearby entity.
- Grounding: a translated fact is accepted as a `fact` only when its `quote` appears verbatim in the user text and every argument appears in that quote (ASCII alphanumeric values must match a whole token, so `prod` is not found in `product`). Paraphrases or missing quotes are downgraded to `assume(confirmed: false)`. Hole answers are applied only for literal numbers/strings; booleans are left to `abduce`.
- Examples (`--examples`): JSONL few-shot examples are validated by the kernel on load so stale examples fail fast.
- Summary (`--explain`): optional LLM summary of the kernel output; rejected if it mentions names or numbers absent from the result.
- Replay: translated input is attached as module `l3.input`, so receipts replay offline without calling the LLM. `--save-input` exports the module; `--translate-only` skips execution.

With `qwen2.5:3b` and `packs/iam_guard/l3_examples.jsonl`, 4 of 5 test queries translated correctly on the first try (request check, `verify_plan`, fact lookup, out-of-scope). One error remained: translating "which request is denied?" to a known request ID instead of a variable. Kernel checks can catch mismatches against the input or KB, not semantically plausible mistranslations.

### External predicates (`exec:`) and solver budgets

- `external ... @via("exec:...")` and `@resolver("exec:...")` are disabled by default to prevent arbitrary command execution from untrusted `.daigo` files or LLM output. Enable explicitly with `--allow-exec`.
- `--exec-timeout-ms` (default `10000`) kills the entire process group on timeout; stdout is capped at 16 MiB. `file:` lookups and receipt replay do not require `--allow-exec`.
- `clingo` and `z3` both enforce remaining `--timeout-ms` budgets (and kill the subprocess on expiry), returning `status: "partial"` when cut short.

### Bi-temporal store

```sh
daigo store load kb.db $K --at 2026-01-10T09:00:00Z
daigo store assert kb.db --module data.ctx 'fact ops.legal_hold_release("dave")' --at 2026-03-01T09:00:00Z
daigo store retract kb.db 49 --at 2026-04-01T00:00:00Z
daigo store log kb.db
daigo infer 'deny("req3")' --db kb.db --known-at 2026-02-15T00:00:00Z --valid-at 2026-05-01
```

- `--valid-at`: real-world effective date matched against `@valid(from, to)`.
- `--known-at`: transaction timestamp (what the engine knew at that moment).
- Append-only: writes earlier than the latest recorded timestamp are rejected. All writes run inside `BEGIN IMMEDIATE` ... `COMMIT`.

### Receipts and offline replay

```sh
daigo keygen key.hex                     # writes key.hex (secret) and key.hex.pub (public)
daigo abduce 'allow("req4")' $K --valid-at 2026-05-01 --sign key.hex
daigo replay .daigo/receipts/rcpt_....json --pubkey key.hex.pub
```

Receipts record the snapshot hash (stored under `.daigo/snapshots/`), query, hole answers, resolver values, frozen external fetches, result hash, and proof-tree hash, signed with ed25519. Replay makes zero external calls and verifies both hashes. Results carry human-facing text, so replay recomputes in the current language and, on a mismatch, in the other one: a receipt issued under `--lang ja` verifies under `en` and vice versa.

An embedded public key alone proves nothing (an attacker can re-sign with their own key). Pass trusted keys via `--pubkey` (hex or path, repeatable):

- `valid`: signature matches a trusted key.
- `untrusted`: signature matches the embedded key only (fails when `--pubkey` is set).
- `invalid`: signature does not match content (fails).
- `unsigned`: no signature (fails with `--require-signed` or `--pubkey`).

## Compatibility contract

The following interfaces are versioned and tested as public contracts. Breaking changes bump the corresponding version:

| Surface | Version | Spec |
| --- | --- | --- |
| CLI `--json` | `schema` (e.g. `daigo.infer/1`) | `schemas/<name>.schema.json` |
| Error JSON | `daigo.error/1` | error codes and exit codes |
| Structured input | — | `schemas/input.schema.json` |
| Exit codes | — | table below |
| MCP | same as CLI | tool schemas and `structuredContent` |
| Daigo IR | `ir_version` (1) | `schemas/ir.schema.json` and `.daigo` |
| Decision Receipt | `receipt_version` (1) | `schemas/receipt.schema.json` |

Not part of the contract:

- Human-readable CLI text and free-text `message` / `reason` strings in JSON, in either language.
- The Rust library API while `0.x`.

Run `daigo schema` to list schemas or `daigo schema --out schemas` to regenerate them. Newer `ir_version` or `receipt_version` files fail with `unsupported_version`.

### Exit codes

| Code | Meaning | Returned when |
| --- | --- | --- |
| `0` | ok / allow | command succeeded; `--verdict` is `allow`; non-verdict `infer` (even if false) |
| `1` | logical NG / deny | `--verdict` is `deny`, `verify-plan` fails, `audit` has errors, `diff --fail-on-change` finds changes, `replay` fails |
| `2` | input / usage error | CLI usage, syntax, KB, goal, answer, version, or `exec_denied` |
| `3` | runtime error | solver, LLM, external fetch, store, I/O, internal error, or failed `ask` translation |
| `4` | undecided | `--verdict` is `needs_confirmation`, `verify-plan` is `unknown`/unconfirmed/partial |

### Error codes

Errors write a human-readable line to stderr and, with `--json`, a structured object to stdout:

```json
{ "schema": "daigo.error/1", "error": { "code": "invalid_goal", "message": "...", "exit_code": 2 } }
```

| Code | Exit | Meaning |
| --- | --- | --- |
| `usage` | 2 | invalid CLI arguments |
| `invalid_input` | 2 | missing file or invalid input value |
| `syntax_error` | 2 | `.daigo` syntax or IR JSON error |
| `unsupported_version` | 2 | IR or Receipt newer than this engine |
| `invalid_kb` | 2 | unresolved import, type mismatch, duplicate |
| `invalid_goal` | 2 | invalid goal or action step |
| `invalid_answer` | 2 | invalid hole answer |
| `exec_denied` | 2 | `exec:` used without `--allow-exec` |
| `solver_error` | 3 | `clingo` or `z3` failure / timeout |
| `llm_error` | 3 | LLM connection or response failure |
| `external_error` | 3 | external fetch failure / timeout |
| `store_error` | 3 | SQLite store failure |
| `io_error` | 3 | filesystem I/O failure |
| `internal_error` | 3 | engine bug (unclassified errors land here, never `invalid_input`) |

## Text syntax

Statements begin at column 0; indented lines continue the previous statement. `#` starts a line comment.

```text
module ops.prod_guard @version("2.1.0")
import sec.core as sec @version("^1.0")
export allow, deny
authority statutory > corporate_policy > team_rule > llm_assumed

type env = enum("dev", "staging", "prod")
type row_count = int(0, 1000000)
pred request(id: id, actor: id, action: str, env: env, table: str)
external batch_running(table: str) @via("file:fixtures/k8s.json") @ttl("10s")

fact request("req1", "bob", "write", "prod", "users_tbl") @src("ctx:request", "#1") @valid("2026-01-01", _)
hole ?oncall_ok : bool @ask("Has the on-call lead approved?") @cost(2) @resolver("file:answers.json")
assume request("req4", "bob", "write", "prod", "orders") @by("llm") @confirmed(false) @reason("inferred")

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

- Uppercase / `_` identifiers are variables; `?name` is a hole; lowercase identifiers are string constants.
- Dates are `date("YYYY-MM-DD")`. Arithmetic supports `+ - *`; subtracting two dates yields days.
- Comparisons are `== != < <= > >=`. `X == A + B` binds `X` when unbound.
- `unless A, B` blocks the rule when both `A` and `B` hold. Multiple `unless` lines are separate exceptions.

## Semantics

- Three-valued holes: comparisons mentioning unanswered holes evaluate to unknown. Conclusions are `true`, `false`, or `unknown` (pruned with `z3` so impossible branches are dropped).
- `sealed` rules: an `unless` on a `sealed` rule only fires on derivations backed by facts and rules at or above its authority level. Lower-authority attempts are ignored at runtime and flagged as errors by `audit`.
- Unconfirmed assumptions: a conclusion sets `requires_confirmation` when removing unconfirmed assumptions breaks its derivation.
- Non-stratified negation: cyclic `unless` programs are delegated to `clingo` under stable-model semantics (cautious = `true`, brave-only = `unknown`). Proofs of `true` conclusions are rebuilt as rule trees from a firing whose `unless` holds in no stable model; a conclusion with no such single firing keeps `by: "asp"`.
- `abduce`: slices ground hole comparisons to those relevant to the goal/constraints, enumerates consistent truth patterns with `z3`, evaluates branches in parallel (`rayon`), merges equivalent answers, and builds a decision tree minimizing worst-case question cost. With more than 10 relevant holes the order is chosen greedily (entropy reduction per cost) and the output sets `heuristic: true`. Irrelevant holes are never asked.
- `diagnose`: MUS is computed via deletion filtering on the native kernel. MCS uses `clingo` optimization with costs: unconfirmed assumption `1`, confirmed assumption `3`, fact `5`, rule `10 + 10 * authority`. `sealed` rules and bridges are never removed; soft constraints are minimized at lower priority.
- `priority`: tie-breaks equal-cost MCS solutions (drops lower priority first), orders soft constraints within the same authority, and warns on `priority_inversion` in `audit` when an exception rule has lower priority than the rule it overrides.
- Budgets: hitting `timeout_ms` or `max_nodes` stops cleanly with `status: "partial"`.

## Reference pack: `packs/iam_guard`

Four modules (`sec.core`, `ops.prod_guard`, `data.ctx`, `ops.runbook`) plus two conflict/override scenarios covering exception hierarchies, `sealed` protection, minimal-cost hole ordering (`change_rows -> has_incident -> oncall_ok`, worst-case cost 4), effective dates, lazy JSON external fetches, MUS/MCS, `verify-plan`, and `plan` (`enable_mfa -> grant_role`, cost 4).

## Tests

- Unit tests (`cargo test`): 14 tests (13 without `l3`).
- End-to-end tests (`tests/run_tests.py`): 200 tests (179 without `l3`). Checks schema parity with `schemas/`, validates every `--json` output (170 outputs) against its JSON Schema, verifies snapshots in `tests/snapshots/` (English), checks that `--lang en` and `--lang ja` give the same JSON shape and exit codes, and runs a 1,000-node transitive closure benchmark (500,500 derived tuples in ~0.5 s).

## Not yet implemented

- Interactive transactions (`begin_tx` / `commit` / `rollback`) and multi-agent concurrency control
- LSP, gRPC, and HTTP servers (MCP is stdio only)
- Actions whose preconditions depend on holes during `plan`, and conditional action effects
- `daigo test` (declarative expectation test runner)
- Incremental Datalog (Differential Dataflow), event streams, cross-query TTL cache
- L3: translating `rule` / `constraint` from natural language, human approval workflow promoting `assume` to signed `fact`, GBNF grammar constraints
- Multi-tenancy, RBAC, PostgreSQL / RocksDB store backends
- `z3`-native MUS extraction, ordering comparisons (`<`, `>`) on string holes

Parallelism is currently limited to `abduce` branch evaluation (`rayon`).

## License

Apache License 2.0. See [LICENSE](LICENSE) and [NOTICE](NOTICE).

Copyright 2026 Tomohiro MIYAMAE

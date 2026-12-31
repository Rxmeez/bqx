# Architecture of `bqx`

`bqx` is a single-binary BigQuery terminal client (interactive TUI + agent-first CLI) built in Rust (zero `unsafe`). Its core design principle is **a strictly non-blocking UI loop backed by deterministic state transitions, cost-safe BigQuery execution, and reusable pure engines shared between the TUI and CLI**.

## High-Level Module Map

```mermaid
flowchart LR
    Main["main.rs (Two-pass CLI / TUI / $EDITOR / CLI Login)"] --> Cli["cli.rs + cli_ops.rs + cli_doctor.rs + check.rs"]
    Main --> App["app/ (State & Update Loop)"]
    Main --> Ui["ui/ (Ratatui Views, AI Studio, Logos & FX)"]

    App --> Keys["app/keys/ (global, editor, grid, overlay)"]
    App --> DashApp["app/dashboard/ (mod, studio, filters) + app/ai_dash.rs"]
    App --> Features["app/ (work, slice, saver, chart, compare, versus, materialize, script, settings, tutorial)"]
    App --> State["app/state.rs (Layout, AiSession, Timers, Macros, Pointer, Tabs)"]

    Features --> Bq["bq/ (auth, client REST + resumable upload, decode streaming, schema_diff, storage Arrow gRPC)"]
    Features --> Grid["grid/ (frame, sheet, ops, expr, regex, diff, join, chart, remote)"]
    Features --> Sql["sql/ (lexer, scope, complete, format, diag, dict)"]
    Features --> Ed["editor/ (buffer, vim)"]
    Features --> Ai["ai/ (mod, agent, talk, cost, providers, blueprint) + values.rs + context.rs"]
    Features --> Store["store.rs (SQLite WAL + migrations)"]
    Features --> Queries["queries.rs (Saved .sql folder)"]
    Features --> Export["export.rs (CSV / JSONL / Arrow Parquet)"]
    Cli --> Bq
    Cli --> Grid
    Cli --> Sql
    Cli --> Export
    Cli --> Store
```

## Threading & Message-Passing Model

- **UI Thread (`main.rs` + `app/mod.rs`)**: Owns `App` exclusively. Never blocks on network, disk exports, large sorts (>100k rows), or model inference. Renders frames via `ratatui` with synchronized updates only when `app.redraw` is true, and dynamically toggles terminal mouse capture (`Alt+M` / `cfg.mouse`).
- **Input & Config Watcher Threads (`main.rs`)**: Crossterm input polling (pausable for `$EDITOR` / AI CLI login handoff while preserving all completed background `Msg`s) and a lightweight metadata watcher for `~/.config/bqx/config.toml` send `Msg` values into an `mpsc` channel.
- **Tokio Runtime (`app/work.rs`)**: Runs all BigQuery REST/gRPC requests, dry runs, background row paging, catalog indexing, table lineage, exports/uploads, AI streaming (`tokio::process::Command` with `kill_on_drop(true)` and idle timeouts for CLIs), and `spawn_blocking` CPU work (Arrow/Parquet I/O, JSON row decoding, large grid sorts/aggregations with bounded worker pools). Every task replies with a `Msg` tagged with a staleness guard (`tab`, `dry_key`, `run_id`, `gen_id`, `export_id`, or `version`).

## Key Domain Subsystems

| Module | Responsibility |
|---|---|
| `src/app/state.rs` | Plain UI-thread structs: `Layout`, `AiSession`, `Timers`, `Macros`, `Pointer`, `Tab`/`QueryTab`/`TableTab`/`Grid` |
| `src/app/keys/` | Pane-scoped input handling split into `mod.rs`, `global.rs`, `editor.rs`, `grid.rs`, `overlay.rs` |
| `src/app/dashboard/` | Mini-dashboard tab runtime (`mod.rs`), Widget Studio preview workbench (`studio.rs`), and shared `@param` filters (`filters.rs`) |
| `src/app/ai_dash.rs` | Two-pane AI Connection Studio (truthful CLI auth probes, in-terminal login, live verification) + Stage 1/Stage 2 parallel AI Mini-Dashboard Blueprint builder |
| `src/app/materialize.rs` | Materialize query results/slices or upload local Parquet/CSV/TSV/JSONL files to a BigQuery table |
| `src/app/cell_view.rs` & `facet.rs` | Interactive JSON/STRUCT cell path SQL extractor (`Enter`), checkbox facet filter (`I`), and Copy-As menu (`Y`) |
| `src/app/workspace.rs` | Named Workspaces / tab groups (`Space t w`) persisted in SQLite v2 (`workspaces` + `workspace_tabs`) |
| `src/app/script.rs` | Browse child statements of multi-statement BigQuery `SCRIPT` jobs |
| `src/app/tutorial.rs` | Non-blocking 5-step onboarding walkthrough on a public dataset (`tutorial = false` on completion) |
| `src/bq/` | ADC OAuth2 refresh + `X-Goog-User-Project` + GCE/GKE Metadata fallback, short-lived token shared between the app and CLI commands (`auth.rs`), REST client with job labels, 429/jitter retries, `ARRAY<T>`/typed-`NULL` params, idempotent `materialize`, token-aware lineage, and streaming resumable uploads (`client.rs`), streaming `DeserializeSeed` row decoder (`decode.rs`), recursive `STRUCT` + `view_sql` schema diff (`schema_diff.rs`), and Arrow IPC Storage Read API gRPC client with HTTP/2 trailer inspection (`storage.rs`) |
| `src/sql/` | GoogleSQL lexer (with Jinja `{{}}`/`{%%}`/`{##}`), scope/table resolver, pipe (`|>`) & column autocomplete, formatter, keyword dictionary, `classify_write` read-only guard, and typo diagnostics + `OR`-safe partition filter injector (`diag.rs`) |
| `src/grid/` | Columnar arena `Frame` (`frame.rs`), sheet views with bounded 32-step undo (`sheet.rs`), bounded-worker `ops::describe`, computed column expressions and a lazy-DFA regex engine (`expr.rs`), remote SQL compilation (`remote.rs`), in-place and BigQuery diffs (`diff.rs`, `join.rs`), and terminal charts with log scale & hover tooltips (`chart.rs`) |
| `src/ai/` | Multi-provider AI client & async `kill_on_drop` CLI streaming (`mod.rs`), truthful CLI auth probes & SSE/NDJSON stream parsers (`providers.rs`), the loop that lets a model look at data (`agent.rs`) over one conversation (`talk.rs`), what answers cost (`cost.rs`), and Blueprint contract/axis binding (`blueprint.rs`), grounded by `values.rs` and `context.rs` |
| `src/check.rs` | `bqx check` data quality & freshness assertion runner (`checks.toml`, dbt-style 0-row `expect_zero`, `--dry-run`, `--max-usd`, `--allow-write`, `--json`) |
| `src/context.rs` | Repo-local (`.bqx/context.md`) and global (`~/.config/bqx/context.md`) semantic memory loader & initializer |
| `src/knowledge.rs`, `src/app/notes.rs` | Notes about tables and terms in the Open Knowledge Format: reading, choosing the few that fit a question, saving after a yes; proposals and the list |
| `src/dashboard.rs` | Portable TOML dashboard schema, parameter binding, KPI extraction, `warn_below`/`warn_above` alert evaluation, and Markdown snapshot export |
| `src/cli.rs`, `cli_ops.rs`, `cli_doctor.rs` | Agent-first CLI subcommands (`query`, `dry-run --audit`, `diff`, `schema-diff`, `check`, `doctor`, `ls`, `head`, `show`, `schema`, `search`, `profile`, `lineage`, `spend`, `load`, `cancel`, `wait`, `dashboard`, `context`, `skill`, `completions`) |
| `src/ui/` | Ratatui renderers including theme-adapted 20×20 half-block provider logos (`logos.rs`), AI Connection Studio & Blueprint builder (`ai_studio.rs`), dashboard bento layout & Widget Studio (`dashboard.rs`), table schema/preview/details/lineage (`table.rs`), Which-Key chord guides, `RO` badge, and hover shortcut tips (`mod.rs`) |
| `src/export.rs` & `src/store.rs` | Streaming CSV/JSONL/Parquet writers, `Decimal256`/nested Arrow JSON formatting, and SQLite WAL persistence with forward-version guard, 30-day TTL cache pruning, `PRAGMA user_version` migrations, and FNV-1a fingerprints |

## Core Invariants

1. **Cost & Write Guardrails**: No query executes before a free dry run answers. Dynamic SQL (`EXECUTE IMMEDIATE`, scripts) and unset parameters never display as `$0`. With `read_only_guard = true` (default, shown as `RO` in the top bar), non-`SELECT` writes are blocked across Editor, Dashboards, Widget Studio, Filter `options_sql`, Verify Refactor, `bqx load`, and `bqx check` until explicitly approved (`--allow-write` in CLI).
2. **Job Discovery Metadata**: Every BigQuery job submitted by `bqx` attaches `labels: { client: "bqx", app: "bqx", app_version: "<semver>" }`.
3. **Stale-Reply Rejection**: Async replies always carry a generation/key (`dry_key`, `run_id`, `gen_id`, `export_id`, `version`) and are silently discarded if the user moved on.
4. **Zero Silent Data Exfiltration**: SQL, schemas, `.bqx/context.md`, matching notes of the knowledge folder, and low-cardinality sampled column values only talk to BigQuery and the configured AI provider. Hosted AI providers require explicit session approval (evaluated against the resolved endpoint). No provider receives query result rows unless `ai.read_results` is on (default off), and then a hosted one needs an approval of its own for them.
5. **Bounded Grid Undo**: Every local or remote filter, sort, group, frequency, or drill-down pushes onto `Sheet::back` (capped at 32 entries) / `Grid::parent` / `Grid::trail` so `q` always walks back step by step without unbounded memory growth.
6. **Semantic Versioning on `main`**: User-facing code/feature/fix PRs bump the minor version (`0.X.0`) in `Cargo.toml`, `Cargo.lock`, and `CHANGELOG.md`; CI-only and docs-only PRs do not bump versions or create release tags.

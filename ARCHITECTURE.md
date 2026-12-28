# Architecture of `bqx`

`bqx` is a single-binary BigQuery terminal client (TUI + headless CLI) built in Rust. Its core design principle is **a strictly non-blocking UI loop backed by deterministic state transitions and cost-safe BigQuery execution**.

## High-Level Module Map

```mermaid
flowchart LR
    Main["main.rs (CLI / TUI / $EDITOR)"] --> Cli["cli.rs (Headless pipe mode)"]
    Main --> App["app/ (State & Update Loop)"]
    Main --> Ui["ui/ (Ratatui Views & FX)"]

    App --> Keys["app/keys/ (global, editor, grid, overlay)"]
    App --> Features["app/ (work, slice, saver, chart, compare, versus, materialize, script, settings)"]
    App --> State["app/state.rs (Layout, AiSession, Timers, Macros, Pointer, Tabs)"]

    Features --> Bq["bq/ (auth, client REST, decode, storage Arrow gRPC)"]
    Features --> Grid["grid/ (frame, sheet, ops, diff, join, chart, remote)"]
    Features --> Sql["sql/ (lexer, scope, complete, format, dict)"]
    Features --> Ed["editor/ (buffer, vim)"]
    Features --> Ai["ai.rs + values.rs (Ollama & OpenAI-compatible)"]
    Features --> Store["store.rs (SQLite WAL + migrations)"]
    Features --> Queries["queries.rs (Saved .sql folder)"]
    Features --> Export["export.rs (CSV / JSONL / Arrow Parquet)"]
    Cli --> Bq
    Cli --> Export
```

## Threading & Message-Passing Model

- **UI Thread (`main.rs` + `app/mod.rs`)**: Owns `App` exclusively. Never blocks on network, disk exports, large sorts (>100k rows), or model inference. Renders frames via `ratatui` with synchronized updates (`BeginSynchronizedUpdate`) only when `app.redraw` is true.
- **Input & Config Watcher Threads (`main.rs`)**: Crossterm input polling (pausable for `$EDITOR` handoff) and a lightweight 500ms metadata watcher for `~/.config/bqx/config.toml` send `Msg` values into an `mpsc` channel.
- **Tokio Runtime (`app/work.rs`)**: Runs all BigQuery REST/gRPC requests, dry runs, background row paging, catalog indexing, exports, AI streaming, and `spawn_blocking` CPU work (Arrow/Parquet I/O, JSON row decoding, large grid sorts/aggregations). Every task replies with a `Msg` tagged with a staleness guard (`tab`, `dry_key`, `run_id`, `gen_id`, or `version`).

## Key Domain Subsystems

| Module | Responsibility |
|---|---|
| `src/app/state.rs` | Plain UI-thread structs: `Layout`, `AiSession`, `Timers`, `Macros`, `Pointer`, `Tab`/`QueryTab`/`Grid` |
| `src/app/keys/` | Pane-scoped input handling split into `mod.rs`, `global.rs`, `editor.rs`, `grid.rs`, `overlay.rs` |
| `src/app/materialize.rs` | Materialize query results or filtered/sorted slices into a destination BigQuery table |
| `src/app/script.rs` | Browse child statements of multi-statement BigQuery `SCRIPT` jobs and inspect their results |
| `src/bq/` | ADC OAuth2 token refresh (`auth.rs`), REST client (`client.rs`), zero-alloc row decoder (`decode.rs`), and optional Arrow IPC Storage Read API gRPC client (`storage.rs`) |
| `src/grid/` | Columnar arena `Frame` (`frame.rs`), sheet views with full undo (`sheet.rs`), remote SQL compilation (`remote.rs`), in-place and BigQuery diffs (`diff.rs`, `join.rs`), and terminal charts (`chart.rs`) |
| `src/export.rs` | Streaming CSV/JSONL/Parquet writers and Arrow `RecordBatch` Parquet reader |
| `src/store.rs` | Local SQLite persistence (WAL mode, `PRAGMA user_version` migrations, stable 64-bit FNV-1a SQL fingerprints) |
| `src/queries.rs` | Recursive `.sql` snippet folder scanner/saver for git-managed query libraries |
| `src/dashboard.rs` + `src/app/dashboard.rs` + `src/ui/dashboard.rs` | Disposable mini-dashboards stored as TOML files, live Widget Studio preview (KPI tiles, long & wide multi-series charts, tables), shared `@param` filters, and responsive layout |
| `src/ai.rs` + `src/values.rs` | Ollama (local default) and OpenAI-compatible SSE client with free table-value sampling, dry-run repair loops, and explicit remote-endpoint privacy confirmation |
| `src/cli.rs` | Headless execution (`bqx -e`, stdin piping, `--format`, `--dry-run`, `--yes`, `--param`, `--storage-api`) |

## Core Invariants

1. **Cost Guard**: No query executes before a free dry run answers. Dynamic SQL (`EXECUTE IMMEDIATE`, scripts) and unset parameters never display as `$0`. Headless mode refuses runs above `confirm_above_usd` unless `--yes` is supplied.
2. **Stale-Reply Rejection**: Async replies always carry a generation/key (`dry_key`, `run_id`, `gen_id`, `version`) and are silently discarded if the user moved on.
3. **Zero Silent Data Exfiltration**: SQL, schemas, and sampled values only talk to BigQuery and `ai.url`. Non-localhost AI endpoints require explicit session approval before sending anything.
4. **Full Grid Undo**: Every local or remote filter, sort, group, frequency, or drill-down pushes onto `Sheet::back` / `Grid::parent` / `Grid::trail` so `q` always walks back step by step.

## Adding a New Feature

1. **Command**: Add a variant to `Action` and an entry (with leader sequence) in `SPECS` inside `src/app/action.rs` (`leader_keys_are_unambiguous` verifies no conflicts).
2. **Dispatch**: Handle it in `App::act` (`src/app/keys/global.rs`), delegating logic to a focused `src/app/<feature>.rs` module.
3. **Async work**: Spawn onto `self.rt` via `self.spawn(...)` and send a `Msg` carrying a staleness key.
4. **Tests**: Add unit tests in the module and whole-app keyboard/render tests in `src/app/e2e.rs`.

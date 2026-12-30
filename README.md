# bqx

[![Release](https://img.shields.io/github/v/release/Rxmeez/bqx?style=flat-square&color=58a6ff)](https://github.com/Rxmeez/bqx/releases/latest)
[![CI](https://img.shields.io/github/actions/workflow/status/Rxmeez/bqx/ci.yml?branch=main&style=flat-square&label=CI)](https://github.com/Rxmeez/bqx/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-green?style=flat-square)](LICENSE)
[![Rust](https://img.shields.io/badge/built%20with-Rust-orange?style=flat-square)](https://www.rust-lang.org/)

**A fast, cost-guarded BigQuery terminal client — interactive TUI + agent-first CLI — built in Rust.**

Write SQL with live BigQuery dry-run costs always in view, slice/filter/chart/diff results locally or in BigQuery, inspect nested `JSON`/`STRUCT` payloads, build disposable mini-dashboards with Widget Studio or AI, and run structured, cost-capped CLI workflows for both humans and AI agents.

![bqx Mini-Dashboard](docs/screenshots/dashboard.png)

---

## Why `bqx`?

| Capability | `bqx` | BigQuery Web UI | Legacy `bq` CLI |
|---|---|---|---|
| **Startup & responsiveness** | Instant native Rust binary | Browser tabs & slow reloads | Python startup per command |
| **Live cost & partition guard** | Every edit dry-runs free + 1-click `+ Filter` | Manual dry-run badge | None (must pass flags manually) |
| **Explore & slice results** | Facet filters, JSON/STRUCT extractor, computed cols, charts, Copy As… | Basic pagination | Raw text/JSON dump |
| **Disposable mini-dashboards** | TOML boards in terminal (KPI tiles, charts, shared filters, AI builder) | Separate Looker Studio setup | None |
| **Compare refactors & schemas** | Parallel `Verify Refactor` (`Space v`), `bqx diff`, recursive `bqx schema-diff` | Manual queries | None |
| **AI & Agent-first workflows** | Multi-provider AI Studio + JSON CLI + built-in `SKILL.md` | Proprietary Gemini only | Unstructured text output |
| **Local files & offline** | Open `.parquet` / `.csv` / `.tsv` / `.jsonl` directly + Arrow Storage Read API | Upload first | `bq load` only |

---

## Install

### Homebrew (macOS & Linux — Recommended)

```sh
brew trust --tap rxmeez/tap
brew install rxmeez/tap/bqx
```

*(Or `brew tap rxmeez/tap && brew install bqx`.)*

### Pre-Built Binaries

Download the latest tarball for macOS (Apple Silicon / Intel) or Linux (`x86_64`) from [GitHub Releases](https://github.com/Rxmeez/bqx/releases/latest), extract `bqx`, and place it on your `PATH`.

### From Source (Cargo)

```sh
cargo install --locked --git https://github.com/Rxmeez/bqx
```

### Authenticate with Google Cloud & Launch

`bqx` uses standard Application Default Credentials (ADC), supports `quota_project_id` (`X-Goog-User-Project`), and automatically falls back to the GCE/GKE/Cloud Run Metadata Server in headless environments — zero custom OAuth apps or keys:

```sh
gcloud auth application-default login
bqx doctor --live   # verify ADC auth, BigQuery reachability & Storage Read API ($0)
bqx                 # launch the interactive TUI
```

> **Auto light/dark themes:** `theme = "auto"` detects terminal background via `COLORFGBG` or by asking the terminal (OSC 11), and remembers the answer so that starting never waits for it (`daylight` on light terminals, `midnight` on dark terminals), with WCAG-tuned `daylight` contrast and 256-color fallback.
>
> **First-run setup:** First launch opens a 3-step setup (BigQuery & guardrails, AI provider, editor & theme) that you can skip and open again with `bqx --setup`.
>
> **What stays on disk:** `bqx` never copies your Google login. It keeps the short-lived access token made from it for the next start and the next CLI command (`bqx/google-token.json` in your cache directory, readable only by you, valid for less than an hour), so that not each of them asks Google for a new one. It is deleted when the login changes, and you can delete it at any time.
>
> **Offline local files:** You can open local files without GCP credentials at all: `bqx data.parquet` or `bqx report.csv`.

### Self-Update & Shell Completions

```sh
bqx update          # download latest SHA-256 verified binary from GitHub Releases (~2s)
bqx update --check  # check if a newer release is available
bqx update --source # force building from main with cargo

bqx completions zsh  > ~/.zfunc/_bqx
bqx completions bash > ~/.local/share/bash-completion/completions/bqx
bqx completions fish > ~/.config/fish/completions/bqx.fish
```

---

## Feature Showcase

### 1. Interactive SQL Workbench & Live Cost Guard

![SQL Workbench with Color-Coded Vim Modes](docs/screenshots/editor-vim.png)

- **Live Dry-Run Cost Bar & Inline Cost X-Ray**: every edit runs a `$0` dry run showing bytes scanned and estimated USD, with inline per-table sizes and Emerald Shimmer on cost drops. Queries above `confirm_above_usd` or dynamic SQL prompt before execution.
- **Default Read-Only SQL Guardrail (`read_only_guard = true`, `RO` top-bar badge)**: only pure `SELECT` queries run automatically. `DELETE`, `TRUNCATE`, `ALTER`, `INSERT`, `UPDATE`, `MERGE`, `DROP`, `CREATE`, scripts, `--dest` writes, `bqx load`, `bqx check` SQL checks, Dashboards, Widget Studio, Filter dropdowns, and Verify Refactor are all guarded until explicitly approved (`ApproveWrite` modal in TUI; `--allow-write` in CLI).
- **On-Demand Schema Sidebar (Off by Default)**: click `Schema (N)` in the Editor header to toggle collapsible table cards showing `↔` shared join keys, `●` in-query columns, `◷` partition keys, and `◈` cluster keys.
- **Partition Warning + `OR`-Safe 1-Click `+ Filter` (`Alt+P`)**: detects unfiltered partitioned tables and injects a type-aware 7-day partition filter (parenthesizing top-level `OR` predicates safely).
- **GoogleSQL Pipe Syntax (`|>`) & Live `@param` Bar**: autocompletes BigQuery pipe operators after `|>`, supports `ARRAY<T>` and typed `NULL` parameters, and renders clickable `@param` pills directly under the editor header.
- **CTE Step-Through (`Ctrl+]` / `Space q C` / `↳ CTE` pill) & Sticky CTE Header**: place your cursor inside any `WITH` CTE to preview `SELECT * FROM <cte> LIMIT 1000` through the normal cost guard; scrolling deep inside a CTE pins a clickable `↳ WITH <cte> AS (` context bar.
- **Actionable Error Diagnostics & 1-Click `Fix with AI` (`F`)**: failed queries highlight typo matches (`Did you mean: revenue?`) with clickable **` F Fix with AI `** and **` y Copy error `** pills.
- **Color-Coded Vim or Standard Editing + Quit Safety**: distinct colors & cursor shapes across **Normal** (blue, block), **Insert** (green, bar), and **Visual** (amber, block); dirty `●` indicators on modified `.sql` files; quit confirmation if unsaved files, active exports, or running BigQuery queries exist; `Ctrl+X Ctrl+E` hands off to `$EDITOR` without dropping background query messages.

---

### 2. Deep Results Analysis, Nested JSON/STRUCT & Diffs

Explore up to 100k+ rows at 60 FPS with keyboard or mouse:

| Interactive JSON / `STRUCT` Path Extractor (`Enter`) | Checkbox Facet Filter (`I`) |
|---|---|
| ![JSON and STRUCT Path Inspector](docs/screenshots/json-inspector.png) | ![Checkbox Facet Filter](docs/screenshots/facet-filter.png) |

- **Unified Results Header & Zero-Jitter HUD**: inline `Filter f`, `Chart t`, `Heat H`, `Profile i`, `Export e`, `⋯ More`, and `↗ Full z` sit on one clean row, backed by a fixed 1-row cell preview footer so navigating onto long/JSON cells never bounces rows vertically.
- **Interactive On-Demand Profile Panel (`i`, Off by Default)**: displays `p50 / p95`, a 1-row inline numeric box-plot (`min ├────●◆────┤ max`), 6-bucket numeric histograms, and **1-click cross-filtering** directly from distribution bars (compilable to BigQuery SQL via `↳ SQL` / `Q`).
- **JSON / BigQuery `STRUCT` Path Extractor (`Enter`)**: inspect any nested cell as a searchable key-value tree and press `c` to copy ready-to-run `JSON_VALUE(...)`, `JSON_QUERY(...)`, dotted `STRUCT`, or `UNNEST(...)` BigQuery SQL.
- **Checkbox Facet Filter (`I`) & Heatmaps (`H`)**: instant distinct value counts + horizontal bar chart + multi-select `IN (...)` filter (local or BigQuery), plus inline numeric heatmap shading and header distribution sparklines.
- **Copy Results As… (`Y`)**: copy the active result slice as a **Markdown table** (Slack/GitHub/Notion), **SQL `IN (...)` list**, **pasteable BigQuery `UNNEST` CTE**, **CSV**, **JSON**, or **TSV**.
- **Slice, Profile & Visualize**: `s`/`S` sort, `f` filter (including `~`/`!~` regex), `+` computed columns (e.g. `margin = (rev - cost) / rev`), `=`/`-` keep/exclude, `F` frequency, `A` group, `D` describe (bounded parallel worker pool), `t` interactive Braille charts with **mouse hover tooltips** & `L` log scale, `P` pin.
- **Compare & Verify Refactors**: `C` compare with previous run, `Space d j` server-side dimension diff (`Versus`), and `Space v` **Verify Refactor** (dry-runs both old & new SQL first, enforces `read_only_guard`, then runs both in parallel with `no_cache` to diff rows, cost, and latency).
- **Query Plan, Script Browser & `bqx only` Jobs (`F3`)**: `p` inspects stage skew, disk spill, and row explosions with 1-click `O` **Optimize with AI**; `J` steps through multi-statement BigQuery script child jobs; `F3` & `Ctrl+R` support persistent `bqx only` filtering via BigQuery job labels.
- **Table Inspector & Schema Diff**: `1 Schema`, `2 Preview` (`$0`), `3 Details`, `4 Lineage` (token-aware upstream/downstream views & top queries), and `Space t d` recursive `STRUCT` + `view_sql` **Schema Diff**.
- **Materialize, Upload & Hardened Arrow Storage Read API**: `W` writes results (or local `.parquet`/`.csv`/`.tsv`/`.jsonl` files) to BigQuery with idempotent `jobId` retries; `e` exports CSV/Parquet/JSONL via BigQuery Storage Read API with HTTP/2 gRPC trailer verification, `BIGNUMERIC`/`Decimal256` & nested temporal/decimal JSON formatting, and dedicated streaming timeouts.

---

### 3. Disposable Mini-Dashboards & AI Blueprint Builder

Build lightweight, git-friendly TOML dashboards (`~/.config/bqx/dashboards`) for launch monitoring, incident triage, or weekly reviews — no BI tool setup required:

- **Four Widget Types**: `Tile` (KPI + period delta + sparkline + `warn_below`/`warn_above` alert thresholds preserved across edits), `Line`, `Bar` (long or wide multi-series, `L` log scale), and `Table`.
- **Responsive Layout & Filter-Aware Caching**: adapts as you resize your terminal, caches widget snapshots in SQLite keyed by `(path, date_range, filters)`, enforces `read_only_guard`, and confirms destructive widget deletion (`d`).
- **Shared Filters & Cross-Filtering**: clickable `Date` and `@param` dropdowns (supporting `STRING`, typed `NULL` `"All"` on `INT64`/`DATE`/`BOOL`, and `ARRAY<T>`) apply across all widgets; clicking a chart point or table row cross-filters sibling cards.
- **Widget Studio (`+` / `e` / `Space d P`)**: live SQL + chart preview with Vim & clipboard support before saving to the board.
- **AI Mini-Dashboard Builder (`Space a d` / `✦ AI`)**: describe what you want to monitor → review/edit the **Blueprint Preview** → parallel (`3×`) per-widget SQL generation grounded with `.bqx/context.md` + free BigQuery dry-run verification & auto-repair → open a cost-guarded draft board.
- **Snapshots & Alerts**: press `M` (`⎘ MD`) to copy a GitHub-Flavored Markdown report, or run `bqx dashboard snapshot board.toml --check` in CI/cron.

---

### 4. Multi-Provider AI Studio & Smart Paste Chips

Press `Space a p` (or click the AI badge in the bottom-right status bar) to configure AI — or turn it completely off:

| AI Connection Studio (`Space a p`) | Collapsed `[[ query1 ]]` Paste Chip Hover Preview |
|---|---|
| ![AI Connection Studio](docs/screenshots/ai-studio.png) | ![Collapsed SQL Paste Chip Hover Preview](docs/screenshots/ai-paste-chip.png) |

- **Providers & Subprocess Safety**: **No AI (Off)**, **Ollama (Local)** (zero-config local default), **Claude Code (`claude` CLI)**, **OpenAI Codex (`codex` CLI)**, **Google Antigravity (`agy` CLI)**, **Anthropic API**, and **OpenAI-Compatible API** (OpenAI including reasoning models `o1`/`o3`/`o4`/`gpt-5`, LM Studio, llama.cpp, vLLM). CLI providers run via async `tokio::process::Command` with `kill_on_drop(true)` and 120s idle timeout.
- **Truthful Auth & Live Verification**: real 3-state auth probes (`✓ Ready` / `! login` / `✗ Setup`), in-terminal OAuth sign-in (`s`), live end-to-end test (`t`), model picker, and reasoning effort (`Low` / `Medium` / `High` / `Max`).
- **What is left of your plan**: the bottom bar and `Space a p` show how much of the 5-hour, weekly or monthly limit of Claude Code, Codex and Antigravity is left and when it resets. When a limit is reached, bqx offers to go on with the signed-in provider that has most left (`Enter` switches and continues your request), else with Ollama. The numbers come from the CLIs' own usage commands: free, and without touching your credentials.
- **Privacy-First**: non-local providers always require explicit session confirmation and receive only schemas, prompts, `.bqx/context.md`, and low-cardinality sampled column values — **never query result rows**.
- **Multi-Turn Bottom AI Chat (`Ctrl+L` / `RESULTS | ✦ AI | PLAN`)**: switch the full-width bottom pane to `✦ AI` for persistent, per-tab multi-turn BigQuery conversations stored in SQLite — elevated `YOU` strips & turn dividers, rich Markdown (headings, paragraphs, nested lists, inline code, Q&A fenced code blocks), drag-to-select transcript copy, `$0` schema accumulation with active `@params`, live dry-run cost deltas (`312 MB → 18.0 MB (-94%)`), collapsible per-turn `▸ ◈ Thought` traces & inline `▸ Diff d`, safe `Auto ✓` apply (never overwrites SQL on failed dry-run or cursor drift), `Apply`/`Revert`/`Verify v`, confirmed `+ New` reset, and fullscreen zoom (`Alt+Z`).
- **Smart Prompt Box & `[[ query1 ]]` Chips**: auto-expanding multi-line prompts (`Shift+Enter` for newlines) in the AI Chat bottom pane (`Ctrl+L`) and AI Dashboard Builder automatically collapse large pasted SQL/text blocks into compact **`[[ query1 ]]`** / **`[[ paste1 ]]`** pills. Hover any pill to preview the formatted, syntax-highlighted SQL; click to copy; `Backspace` removes atomically.
- **AI Thinking Drawer (`Space a t`) & Team Context**: inspect live AI reasoning and drop a `.bqx/context.md` (`bqx context init`) or `~/.config/bqx/context.md` to share canonical table names, metric definitions, and SQL gotchas across both TUI AI and CLI agents.

---

### 5. Named Workspaces, Full Mouse Parity & Fullscreen

![Named Workspaces Switcher](docs/screenshots/workspaces.png)

- **Named Workspaces / Tab Groups (`Space W`)**: juggle separate threads (`default`, `q4-board`, `checkout-bug`) stored in SQLite — switching cancels outgoing running jobs and swaps your entire tab strip, open dashboards, and billing project instantaneously.
- **Command Palette (`Ctrl+K` or `:`)**: fuzzy-find commands, tables (`@`), columns (`.`), saved `.sql` files (`/`), dashboards, tabs, and history (`#`).
- **Which-Key & Leader Menus (`Space`, `Ctrl+W`, `Ctrl+X`)**: discoverable one-key-at-a-time chord cards — no need to memorize shortcuts up front.
- **Full Mouse + Keyboard Parity**: click tabs, pane buttons, column headers, filter pills, Widget Studio rows, Blueprint cards, and right-click context menus.
- **Fullscreen (`Alt+Z` / `z` / double-click pane title)**: zoom Editor or Results to fullscreen (`Esc` returns to split screen).
- **Native Text Selection (`Alt+M` / `Mouse: App` pill)**: toggle `Mouse: Select` anytime to drag-highlight and copy text directly from the terminal.

---

## Agent-First & Headless CLI

Every CLI subcommand supports `--json`, accepts both `project.dataset.table` and legacy `project:dataset.table` syntax, allows flags before or after the subcommand, and tags all BigQuery jobs with `labels: { client: "bqx", app: "bqx", app_version: "..." }` for job discovery.

```sh
# 0. Verify GCP auth, BigQuery reachability, Storage Read API, AI providers & SKILL.md freshness ($0)
bqx doctor [--live] [--json]

# 1. Discover tables, schemas, schema-diffs, lineage, profiles, and team context ($0 scan)
bqx context [init] [--json]                         # show or scaffold .bqx/context.md
bqx ls [project | project.dataset] [--jobs] [--json]
bqx search "orders" [--project my-proj] [--json]    # fuzzy search cached tables & columns
bqx schema proj.ds.orders --sample 5 --json         # full schema + free preview rows
bqx schema-diff prod.ds.orders stg.ds.orders --fail-on-diff --json  # recursive STRUCT diff ($0)
bqx head   proj.ds.orders -n 20 --json              # free tabledata.list preview
bqx show   proj.ds.orders --ddl                     # print view SQL (or --job <id>)
bqx profile proj.ds.orders --sample 500 --json      # nulls, distinct, min/max, top values
bqx lineage proj.ds.orders --days 14 --json         # upstream tables, downstream views, top queries

# 2. Dry-run & cost/partition audit ($0 scan)
bqx dry-run -e "SELECT * FROM proj.ds.orders" --audit --max-usd 0.25 --json

# 3. Execute cost-guarded queries, diffs, quality checks, FinOps spend, and local uploads
bqx query -e "SELECT ..." --max-usd 0.25 --limit 100 --profile --json
bqx query -e "SELECT ..." --format=parquet -o out.parquet --max-usd 0.50  # auto Arrow Storage Read API
bqx query -e "SELECT ..." --no-cache --dest proj.ds.out --replace --max-usd 0.50 --json
bqx diff old.sql new.sql --by day,status --max-usd 0.50 --fail-on-diff --json
bqx check init checks.toml && bqx check checks.toml --max-usd 0.25 --json  # data quality & freshness CI
bqx spend --days 7 --by shape --json                # spend grouped by query shape / user / table
bqx load data.parquet proj.ds.staging --replace --allow-write  # multipart (<=4 MB) or streaming resumable (>4 MB)
bqx cancel <job_id> | bqx wait <job_id>

# 4. Mini-dashboards & AI Agent Skill (version-stamped SKILL.md)
bqx dashboard validate board.toml --max-usd 0.50 --json
bqx dashboard snapshot board.toml --check           # run widgets, output Markdown, exit non-zero on alerts
bqx dashboard open board.toml                       # open straight in the TUI
bqx skill install --target=all                      # install SKILL.md for Claude, Codex, Antigravity & ~/.agents
bqx skill install --target=workspace                # or install into ./.agents/skills/bqx/SKILL.md for your repo
```

Run `bqx <subcommand> --help` for full flags on any command.

---

<details>
<summary><strong>Keybinding Quick Reference</strong> (click to expand)</summary>

| Context | Shortcut | Action |
|---|---|---|
| **Global** | `Ctrl+K` / `:` | Command palette (commands, `@tables`, `.cols`, `/queries`, `#history`) |
| **Global** | `Space` | Leader menu (all actions discoverable one key at a time) |
| **Global** | `Space W` | Named Workspaces / Tab Groups switcher |
| **Global** | `Space D` | Open or create Mini-Dashboard |
| **Global** | `Space a p` | AI Connection Studio (provider, auth, model, effort) |
| **Global** | `Space a d` | AI Mini-Dashboard Builder |
| **Global** | `Space ,` | Live Settings |
| **Global** | `Alt+Z` / `z` | Toggle fullscreen on Editor or Results (`Esc` exits) |
| **Global** | `Alt+M` | Toggle `Mouse: App` ↔ `Mouse: Select` (native terminal copy) |
| **Editor** | `Ctrl+Enter` | Run statement under cursor |
| **Editor** | `Ctrl+]` | Run CTE under cursor (`LIMIT 1000`, cost-guarded) |
| **Editor** | `Ctrl+L` | Ask AI (with `[[ query1 ]]` paste chips & hover preview) |
| **Editor** | `Alt+P` | Insert 7-day partition filter |
| **Editor** | `Ctrl+X Ctrl+E` | Edit query in `$EDITOR` |
| **Results** | `f` / `I` | Filter expression / Checkbox Facet Filter |
| **Results** | `Enter` | JSON / `STRUCT` Path Extractor (`c` copies BigQuery SQL) |
| **Results** | `Y` | Copy results as Markdown / SQL `IN` / `UNNEST` CTE / CSV / JSON / TSV |
| **Results** | `t` / `i` / `p` / `J` | Chart / Column profile / Query plan / Script child jobs |
| **Results** | `e` / `W` | Export (CSV/Parquet/JSONL) / Save to BigQuery table |

</details>

---

## Configuration & Docs

- **Settings**: press `Space ,` inside `bqx` to edit `~/.config/bqx/config.toml` live (comments preserved, hot-reloaded), or run `bqx --config` to scaffold a documented config.
- **Architecture**: [ARCHITECTURE.md](ARCHITECTURE.md) — module map, async concurrency model, and design principles.
- **Changelog**: [CHANGELOG.md](CHANGELOG.md) — release history.
- **License**: [MIT](LICENSE).

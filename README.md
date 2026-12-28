# bqx

A fast, cost-guarded BigQuery terminal client (TUI + agent-first CLI) built in Rust.
Write SQL with live cost estimates always in view, slice/chart/diff results locally or inside
BigQuery, build disposable mini-dashboards with AI or Widget Studio, and run safe structured
CLI workflows for humans and AI agents.

## Install

On macOS you need four things once (skip what you already have):

```sh
xcode-select --install                                            # C compiler and git
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh    # Rust; open a new terminal afterwards
brew install gh && brew install --cask gcloud-cli                 # GitHub and Google Cloud
gh auth login && gh auth setup-git                                # this repository is private
```

Then sign in to Google Cloud, install, and launch:

```sh
gcloud auth application-default login
CARGO_NET_GIT_FETCH_WITH_CLI=true cargo install --locked --git https://github.com/Rxmeez/bqx
bqx
```

First launch includes an interactive 5-step walkthrough on a public dataset (`bigquery-public-data.thelook_ecommerce.orders`) that automatically turns itself off once finished or skipped (`tutorial = false` in `~/.config/bqx/config.toml`).

### Update & Pre-Built Releases

```sh
bqx update          # download latest SHA-256 verified binary from GitHub Releases (~2s)
bqx update --check  # check if a newer release is available
bqx update --source # force building from main with cargo
```

### Shell Completions

```sh
bqx completions zsh  > ~/.zfunc/_bqx
bqx completions bash > ~/.local/share/bash-completion/completions/bqx
bqx completions fish > ~/.config/fish/completions/bqx.fish
```

---

## Agent-First & Headless CLI

Every CLI subcommand supports `--json`, accepts both `project.dataset.table` and legacy
`project:dataset.table` syntax, allows flags before or after the subcommand, and tags all
BigQuery jobs with `labels: { client: "bqx", app: "bqx", app_version: "..." }` for job discovery.

```sh
# 0. Verify GCP auth, BigQuery reachability, Storage Read API & AI providers ($0)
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
bqx load data.parquet proj.ds.staging --replace     # multipart (<=4 MB) or streaming resumable (>4 MB)
bqx cancel <job_id> | bqx wait <job_id>

# 4. Mini-dashboards & AI Agent Skill (version-stamped SKILL.md)
bqx dashboard validate board.toml --max-usd 0.50 --json
bqx dashboard snapshot board.toml --check           # run widgets, output Markdown, exit non-zero on alerts
bqx dashboard open board.toml                       # open straight in the TUI
bqx skill install --target=all                      # install SKILL.md for Claude, Codex, Antigravity & ~/.agents
bqx skill install --target=workspace                # or install into ./.agents/skills/bqx/SKILL.md for your repo
```

`bqx doctor` also checks whether your installed `SKILL.md` files match the running `bqx` binary version and flags stale skills automatically. Run `bqx <subcommand> --help` for detailed flags on any command.

---

## Multi-Provider AI Studio & Semantic Context

Press `Space a p` (or click the AI badge in the bottom-right status bar) to open the two-pane
**AI Connection Studio** with crisp 20×20 provider logos, truthful 3-state auth probes (`✓ Ready` / `! login` / `✗ Setup`), in-terminal OAuth sign-in (`s`), live end-to-end verification (`t`), model selector, and reasoning effort (`Low` / `Medium` / `High` / `Max`):

- **No AI (Off)** — 100% manual BigQuery with zero AI probes or calls.
- **Ollama (Local)** — zero-config local default (`qwen2.5-coder:1.5b` ghost text, `7b` for drafts).
- **Claude Code (`claude` CLI)** — verifies `claude auth status`, with in-terminal `claude auth login`.
- **OpenAI Codex (`codex` CLI)** — verifies `codex login status`, with in-terminal `codex login`.
- **Google Antigravity (`agy` CLI)** — verifies `agy login --status`, with in-terminal `agy login` (Neon, Helium, Carbon).
- **Anthropic API / OpenAI-Compatible API** — direct HTTPS (Anthropic, OpenAI, LM Studio, llama.cpp, vLLM).

Non-local providers always require explicit session confirmation and **only receive schemas/prompt — never query result rows**. Both `Ask AI` (`Ctrl+L`) and the AI Mini-Dashboard Builder (`Space a d`) feature auto-expanding multi-line prompts (`Shift+Enter` for newlines) and collapse large pasted SQL/text blocks into compact **`[[ query1 ]]`** / **`[[ paste1 ]]`** pills (hover any pill to inspect the formatted, syntax-highlighted SQL; click to copy; Backspace removes atomically). Watch live AI reasoning inline or expand the full **AI Thinking Drawer** (`Space a t`). Drop a `.bqx/context.md` in your repo (`bqx context init`) or `~/.config/bqx/context.md` to share canonical table names, metric definitions, and SQL gotchas across both TUI AI and CLI agents.

---

## Interactive TUI Highlights

### Navigation, Mouse & Fullscreen
- **`Ctrl+K`** (or `:`): fuzzy-find commands, tables (`@`), columns (`.`), saved `.sql` files (`/`), dashboards, tabs, and history (`#`).
- **`Space W` (Named Workspaces / Tab Groups)**: group separate investigations (`default`, `q4-board`, `checkout-bug`) in SQLite — switching swaps your entire tab strip, open dashboards, and billing project instantaneously without closing anything (zero-clutter top bar pill appears only when using multiple workspaces).
- **`Space`**: discoverable leader key menu, one key at a time.
- **Full Mouse + Keyboard Parity**: click tabs, pane buttons, column headers, filter pills, Widget Studio rows, Blueprint cards, and right-click context menus.
- **`Alt+Z` / `z` / double-click pane title**: toggle fullscreen on Editor or Results (`Esc` returns to split screen).
- **`Alt+M` / `Mouse: App` pill**: toggle native terminal text selection (`Mouse: Select`) anytime to drag-highlight and copy anywhere on screen.

### Editor & Smart Guardrails
- **Live Cost Guard**: every edit runs a free dry run; queries above `confirm_above_usd` or dynamic SQL ask before running.
- **Live `@param` Bar**: parameterized queries render clickable `@param` pills directly below the editor header.
- **Live Partition Warning + 1-Click `+ Filter` (`Alt+P`)**: detects unfiltered partitioned tables and injects a type-aware 7-day filter in one click.
- **Actionable Error Diagnostics & 1-Click `Fix with AI` (`F`)**: failed queries highlight typo matches (`Did you mean: revenue?`) with clickable **` F Fix with AI `** and **` y Copy error `** pills.
- **CTE Step-Through (`Ctrl+Shift+Enter` / `Space q C` / `↳ CTE` pill)**: place your cursor inside any `WITH` CTE to preview `SELECT * FROM <cte> LIMIT 1000` through the normal cost guard without mutating your query.
- **Vim or Standard Editing**: starts in insert mode; `Space u v` toggles vim mode; `Ctrl+X Ctrl+E` hands off to `$EDITOR`.
- **Saved `.sql` Library**: `queries_dir` (`~/.config/bqx/queries`) integrates with git and `Ctrl+K`.

### Results, Charts, Diffs & Local Files
- In results: `s`/`S` sort, `f` filter (including `~`/`!~` zero-dependency regex), `I` **Checkbox Facet Filter** (instant value counts + multi-select `IN (...)` filter), `+` computed columns (e.g. `margin = (rev - cost) / rev`), `=`/`-` keep/exclude, `Y` **Copy As…** menu (Markdown table, SQL `IN (...)`, pasteable `UNNEST` CTE, CSV, JSON, TSV), `Enter` **JSON / STRUCT Path Inspector** (search nested keys + `c` copy `JSON_VALUE` / dotted `STRUCT` / `UNNEST` SQL), `F` frequency, `A` group, `D` describe, `t` chart (with `L` log scale), `i` column profile, `P` pin, `C` compare with previous run, `Space d j` server-side dimension diff (`Versus`), `Space v` **Verify Refactor** (parallel old vs. new query diff + cost delta), `p` query plan (with automatic skew/spill/row-explosion diagnosis and `O` **Optimize with AI**), `J` script child statements, `W` materialize to BigQuery table (or upload a local `.parquet`/`.csv`/`.tsv`/`.jsonl` file opened via `bqx data.parquet`!), `e` export CSV/Parquet/JSONL (with Arrow Storage Read API fast path).
- **Table Inspector**: `1 Schema`, `2 Preview` (free), `3 Details`, `4 Lineage` (upstream tables, downstream views, and frequent queries), and `Space t d` recursive `STRUCT` **Schema Diff** between two tables.

### Mini-Dashboards & AI Blueprint Builder
- **`Space D`** (or click **` ◫ Boards `**): open, create, or generate a disposable TOML dashboard (`~/.config/bqx/dashboards`).
- **AI Mini-Dashboard Builder (`Space a d` / `✦ AI`)**: describe what to monitor → edit the **Blueprint Preview** (including `e` inline widget title/goal edit) → parallel (`3×`) per-widget SQL generation + free BigQuery dry-run verification & repair → open a cost-guarded draft dashboard.
- **Widget Studio (`+` / `e` / `Space d P`)**: live preview for `Tile` (KPI + delta + sparkline), `Line`, `Bar` (long or wide multi-series, `L` log scale), and `Table`.
- **Shared Filters, Cross-Filtering & Card Actions**: clickable `Date` and `@param` dropdowns, 1-click chart/table cross-filtering across cards, hover/focus card quick-actions (`◀`, `▶`, `↻`, `✎`, `⤢`), `H`/`L` reordering, `warn_below` / `warn_above` KPI alert thresholds, and **` ⎘ MD `** (`M`) GitHub-Flavored Markdown snapshot export.

---

## Configuration

`Space ,` opens live settings written to `~/.config/bqx/config.toml` (preserving comments and hot-reloading edits). Run `bqx --config` to write a documented default config file. See [ARCHITECTURE.md](ARCHITECTURE.md) for the full module map and [CHANGELOG.md](CHANGELOG.md) for release history.

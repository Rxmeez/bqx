# Changelog

All notable changes to `bqx` are documented here. Every push to `main` bumps the minor version in `Cargo.toml` and `Cargo.lock`.

## v0.25.0 — 2-Job Parallel CI (`Clippy & Tests` ∥ `Release & Perf Guard`) & Fixed `mold` Cache Key
- **2-Job Parallel CI**: Split `.github/workflows/ci.yml` into concurrent `Clippy & Tests (ubuntu-latest)` (`target/debug`) and `Release & Perf Guard (ubuntu-latest)` (`target/release`) jobs with independent `Swatinem/rust-cache@v2` keys (`dev-mold` / `release-mold`), plus a 1-second `Test & Clippy (ubuntu-latest)` gate job preserving `main` branch protection.
- **Fixed `mold` Cache Key Ordering**: Moved `RUSTFLAGS=-C link-arg=-fuse-ld=mold` into workflow `env:` before `Swatinem/rust-cache@v2` so `rust-cache` hashes `RUSTFLAGS` properly and avoids false cache misses on `dev` and `release` dependencies.

## v0.24.0 — Consistent Text Selection, Hover Polish & Reliable `[[ query1 ]]` SQL Paste Chips
- **No Full-Box Hover Highlight**: Excluded `Hit::AiChatInput` and `Hit::TextInput` from the generic hover background paint so hovering over the AI composer or any input box never lights up the entire box as selected.
- **Consistent Partial Text Selection Everywhere**: Unified all single-line and multi-line `Input` boxes across the entire app (AI multi-turn chat, AI Dashboard prompt/revise, Ask overlay, Command Palette, History, Find/Filter, Export, Save Table, Params, Settings, Widget Studio, Dashboard Filters, AI Connection Studio) on two shared renderers (`single_field` / `multiline_field_on`) with click-to-place caret, mouse drag & double-click word/pill selection, `Shift+Arrows/Home/End`, `Ctrl/Cmd+A`, `Ctrl/Cmd+C` (copies selection without dismissing overlays), `Ctrl/Cmd+X`, `Ctrl/Cmd+V`, and selection-aware typing/Backspace/Delete.
- **Reliable `[[ query1 ]]` SQL Paste Chips**: Switched `✦ Ask AI` (selection pill) from `paste()` to `paste_multiline()`, added `Ctrl/Cmd+V` multiline paste support, upgraded `looks_like_sql()` to token-based detection (handling leading SQL comments and avoiding English false positives), and lowered the SQL collapse threshold so 2+ line or 40+ char SQL queries consistently collapse into hoverable `[[ query1 ]]` chips.

## v0.23.0 — Faster CI & Local Release Builds (`lto = "thin"` + `[profile.dist]` + `mold`)
- **Split `[profile.release]` vs `[profile.dist]`**: Switched `[profile.release]` to parallel `lto = "thin"` (default `codegen-units` & shared `panic = "unwind"` so `cargo test --release` and `cargo build --release` reuse 100% of compiled dependencies), cutting local release rebuilds **3.8×** (`1m 43s` → `27s`) while keeping `[profile.dist]` (`lto = "fat"`, `codegen-units = 1`, `panic = "abort"`) exclusively for GitHub Releases & Homebrew tarballs in `.github/workflows/release.yml`.
- **Faster GitHub Actions CI**: Added PR-only `concurrency` (`cancel-in-progress` on pull requests, never on `main`), enabled `mold` fast linker on `ubuntu-latest`, and kept 100% release binary build + `perf_regression` coverage on every PR.

## v0.22.0 — `bqx only` Filter in Jobs Explorer (`F3`) & Query History (`Ctrl+R`)
- **Job Origin Detection (`Job.from_bqx`)**: Reads the BigQuery `client=bqx` / `app=bqx` job labels attached by `bqx` so queries run from `bqx` are cleanly distinguished from Google Sheets, Looker Studio, scheduled queries, and BigQuery Web Console jobs.
- **Jobs Explorer `bqx only` Toggle (`F3` → `o` / clickable `✦ bqx only`)**: Adds a persistent `bqx only` toggle chip right beside `mine | everyone | all ▾` and tags `bqx`-originated jobs with a subtle `bqx` badge in the Jobs list.
- **Query History `bqx only` Toggle (`Ctrl+R` → `Ctrl+B` / clickable pill)**: Migrates SQLite (`SCHEMA_VERSION = 4`) to persist `history.from_bqx` for both locally executed queries and imported BigQuery jobs, adds a sticky `Ctrl+B` (`✦ bqx only`) filter pill in `Ctrl+R`, and labels each query preview `· via bqx` vs `· external / scheduled`.

## v0.21.0 — Inline Cost X-Ray, Selection Actions, Results Heatmaps & Sparklines, Actions→SQL, OSC 9;4, Savings Vault & Emerald Shimmer
- **Inline SQL "Cost X-Ray" Ghost Tags**: Displays `$0` cached table size and partition-filter awareness directly beside `FROM` / `JOIN` lines in the SQL editor (`420 GB · ! unpartitioned (event_date)` → `420 GB · ✓ event_date`, `1.4 GB · clustered`) whenever trailing columns are free.
- **Selection-First Floating Action Pill**: Highlighting SQL in Visual mode or via mouse drag floats a compact 1-row quick-action bar (`▶ Run · ✦ Ask AI · = Format · y Copy`) right beside the selection; clicking `✦ Ask AI` opens the bottom AI chat pane with the selected SQL pre-attached as a collapsible `[[ query1 ]]` chip.
- **Results Numeric Heatmap (`H`) & Header Distribution Sparklines**: Press `H` (or click `Heat H`) in Results to toggle subtle 24-bit TrueColor heatmap shading across numeric cells plus a 1-row inline distribution sparkline (`▁▂▃▄▅▆▇█`) right under every numeric column header (cached per sheet version for 60 FPS).
- **Visual "Actions → SQL" Recipe Compiler (`Q` / `↳ SQL (N) Q`)**: Compiles active Results filters, sorts, and hidden columns into a runnable `WITH base AS (…) SELECT … WHERE … ORDER BY …` BigQuery SQL tab in one click.
- **BigQuery Savings Vault & 12-Week Activity Heatmap (`Space u $`)**: Local SQLite analytics card tracking cumulative scan bytes & USD saved, guarded write blocks, zero-error query streaks, a 12-week GitHub-style emerald activity heatmap, and top queried tables — with `y` Markdown export.
- **Ambient Terminal Progress (`OSC 9;4`) & Emerald Shimmer**: Emits native tab/taskbar progress rings on Ghostty, WezTerm, iTerm2, Kitty, Windows Terminal, and Konsole (normal progress for running BigQuery stages/exports/dashboards, amber warning on approval modals, red on error, clear on exit), and sweeps a crisp Emerald Shimmer wave across cost chips, AI cost-delta badges, and the Savings Vault hero banner on ≥40% scan reductions.

## v0.20.0 — Floating Rounded AI Composer & Full-App UI Breathing Polish
- **Floating Rounded AI Chat Composer**: Redesigned the bottom AI prompt input as an inset rounded card (`╭─…─╮` / `╰─…─╯`) on a recessed surface with a 1-row breathing gap above the global status bar and 1-row top margin below the `RESULTS | ✦ AI` header, eliminating the visual collision between the composer rail/`Send ↵` button and the status bar badges below. Scroll/paste hints now embed cleanly into the top border, and typing-mode status bar hints are trimmed to the 4 essentials.
- **Results Formula Bar Separation**: Added a quiet hairline divider above the inline cell preview bar and shifted it onto the pane surface (`t.panel` + `▎` accent bar) so it reads as part of the table rather than stacking as a competing status bar.
- **Consistent Modal & Pane Breathing Room**: Standardized 1-row bottom card padding across `Cell` inspector, `CopyAs`, `Peek`, `Picker`, `Help`, `ScriptJobs`, `WidgetStudio`, `Export`, and inline `Prompt` cards (expanding Find/Filter prompts from cramped 5 rows to balanced 7 rows with vertical spacing between title, input, and hint), and added header-to-content breathing space in `Jobs` and `Explorer`.

## v0.19.0 — Switchable Bottom Pane Multi-Turn AI Chat (`RESULTS | ✦ AI | PLAN`)
- **Switchable Bottom Pane (`RESULTS | ✦ AI (N) | PLAN`)**: `Ctrl+L` (or clicking `✦ AI`) now opens a persistent, full-width multi-turn BigQuery AI conversation right inside the bottom pane directly under your SQL editor — preserving 100% horizontal width for SQL and Results grids without cramped vertical sidebars. Press `Alt+Z` to zoom the AI thread fullscreen and `Ctrl+Enter` / `F5` to run your query and auto-switch back to `RESULTS` (keeping the `✦ AI (N)` turn badge).
- **Conversational Q&A + Dry-Run Validated SQL Editing**: Ask analytical/cost questions without mutating your SQL editor (`"why is this scanning 312 MB?"`), or iterate on your query across turns (`"switch to event_date, join session_started for CTR, and exclude @internal.acme"`) across all 6 AI providers (native `messages[]` for Ollama/Anthropic/OpenAI; compacted transcripts for Claude/Codex/Antigravity CLIs). Automatic `$0` table schema accumulation, manual-edit detection, `INFORMATION_SCHEMA` interception, and default `v0.18.0` read-only SQL guardrails stay active on every turn.
- **Per-Turn Thinking, Smart Diffs, Cost Deltas & 1-Click Actions**: Each turn surfaces collapsible `▸ ◈ Thought X.Xs` traces (with distinct dotted rail), smart-hunk inline `▸ Diff d` / `▸ SQL d` views, live scanned-byte deltas (`312 MB → 18.0 MB (-94%)`), `Auto ✓` / `Preview` apply toggle, `Apply` / `Re-apply`, `Verify v` (parallel Verify Refactor), `Revert u`, and `+ New` thread reset, plus live syntax-highlighted SQL streaming and an auto-expanding prompt box with `[[ query1 ]]` paste-chip hover previews.
- **SQLite Per-Tab Persistence (`SCHEMA_VERSION = 3`)**: Multi-turn AI threads are saved per query tab in `workspace_tabs.ai_thread` and survive workspace switches and app restarts.

## v0.18.0 — Default Read-Only SQL Guardrail & Full-Query Approval Modal
- **Default Read-Only SQL Guardrail (`read_only_guard = true`)**: Only pure `SELECT` queries (including `WITH … SELECT` CTEs and BigQuery pipe queries) execute automatically. Any `DELETE`, `TRUNCATE`, `ALTER`, `INSERT`, `UPDATE`, `MERGE`, `DROP`, `CREATE`, `EXPORT`, `LOAD`, `EXECUTE IMMEDIATE`, `CALL`, multi-statement script, or table materialization requires explicit user approval with the **full SQL query**.
- **TUI Full-Query Approval Modal (`Overlay::ApproveWrite`)**: Displays the detected operation(s), estimated scan/cost, and a scrollable, syntax-highlighted viewer of the **entire SQL query** (`j`/`k`/mouse wheel to scroll, `y` to copy without executing, `Esc` to cancel, `Enter` to explicitly approve & run). Also guards second-press failed-dry-run overrides and `SaveTable` materialization.
- **CLI & Agent Guardrail (`--allow-write`)**: `bqx query` / `bqx -e` blocks all non-SELECT operations and `--dest` writes by default (even when `-y`/`--yes` is passed for cost). Interactive terminals display the full query and require typing `yes`; non-interactive / `--json` / AI agent runs hard-block with `"write_guard_blocked": true` and the full SQL until the user approves `--allow-write`.
- **AI Draft Guardrail & `SKILL.md` Sync**: Reinforces read-only `SELECT` defaults in `SYSTEM` and intercepts unrequested `DELETE`/`TRUNCATE`/`ALTER`/`INSERT` AI drafts automatically.

## v0.17.0 — Smart `$0` AI Table Grounding, `INFORMATION_SCHEMA` Interception, Collapsible Thinking & `bqx`-Aware Prompt
- **Smart `$0` Table Grounding (Explicit + Bare Table Names + Nested `STRUCT`s)**: `Ask AI` and `AI Mini-Dashboard` now parse explicit `project.dataset.table` / `project:dataset.table` / `dataset.table` mentions directly from your prompt, resolve bare table names (like `clickouts` or `session_started`) across all cached projects, folded date shards, query history usage, SQLite schema cache, and unloaded datasets via `$0` BigQuery metadata APIs, and expand nested `STRUCT` / `ARRAY<STRUCT<…>>` subfields in table schemas.
- **No More Stopping at `INFORMATION_SCHEMA` Probes**: Intercepts unrequested `INFORMATION_SCHEMA` / `SHOW` / `DESCRIBE` drafts (which pass `dry_run()` cleanly), automatically fetches the real `$0` table schemas or dataset table list behind the scenes, injects them into the prompt, and retries for the real analytical query; also enriches failed dry-run repairs with `$0` schemas for any ungrounded table referenced in the SQL or error.
- **Collapsible Live AI Thinking UI**: AI reasoning now starts collapsed under a crisp 1-line disclosure bar (`▸ ◈ Thinking · X.Xs` with a live tail snippet) in both the SQL `DRAFT` pane and the `AI Mini-Dashboard` planner, with 1-click or keyboard (`Space a t` / `t`) inline expand/collapse (`▾`) plus a clickable `▸ ◈ Thought X.Xs` trace chip after completion.
- **`bqx`-Aware System Prompt & Clean AI Wording**: Taught the AI system prompt how `bqx` works (automatic `$0` schema grounding & dry-run validation, no unrequested `INFORMATION_SCHEMA` queries, CTE-first structure for `Ctrl+Shift+Enter` CTE step-through, `@param` parameter bar, partition filtering) and removed stale `"local AI"` / `"local model"` copy across actions, toasts, and settings.

## v0.16.0 — Floating Chart Hover Tooltips & Buffer Bounds Hardening
- **Floating Chart Hover Tooltip**: Hovering the mouse over any data point in Results charts (time-series line/bar charts and horizontal category bar charts) now displays a floating elevated tooltip card beside the hovered point with the exact formatted value(s), period-over-period delta (`+X%` / `−X%`) or `% of total`, and per-series breakdown (highlighting the series vertically closest to the cursor). Automatically flips left near the right edge and disappears immediately on keyboard navigation.
- **Buffer Bounds Hardening (Rightmost Column Hover Panic Fix)**: Fixed an out-of-bounds buffer panic (`index outside of buffer` at `x == width`) when hovering over a rightmost column resize edge (`Hit::HeadEdge`), and intersected all hover, splitter, and inline highlight rects with `b.area` across `src/ui/` plus added a `173×69` regression test.
- **Repository Governance**: Added `.github/CODEOWNERS` (`* @Rxmeez`) for protected `main` branch PR review enforcement.

## v0.15.0 — Performance, Smaller Binary, Default Storage Read API, CI Perf Guard & ARM64 Linux Releases
- **Large SQL Editor Performance (3,000+ lines)**: Added incremental line-table updates and single-line incremental re-lexing in `Editor::replace` (verified bit-identical to full `sql::lex` via deterministic 2,000-edit fuzz parity tests), plus per-`(version, cursor)` caching for statement bounds, zero-copy CTE header lookup, zero-relex `@param` detection, and cached scope table resolution.
- **Smaller Release Binary & `crates.io` Readiness**: Enabled `panic = "abort"` and `opt-level = "s"` for third-party dependency crates while keeping `bqx` hot loops at `opt-level = 3`, plus added `crates.io` package metadata (`readme`, `keywords`, `categories`).
- **Default BigQuery Storage Read API for TUI Grids**: Turned `storage_read_api = true` on by default and enabled Arrow `RecordBatch` streaming for all multi-page TUI grid fetches (both partial and full) with automatic transparent REST JSON fallback and session-level auto-skip if a project lacks Storage Read API permissions.
- **Auto Light/Dark Terminal Theme (`theme = "auto"`)**: Added automatic `COLORFGBG` light/dark terminal detection alongside the 6 built-in palettes.
- **CI Performance Regression Guard & ARM64 Linux Binaries**: Added release-mode `perf_regression` benchmarks (3,000-line SQL edit/render, 100k-row grid filter/sort/profile/render, 50k-row Arrow Parquet roundtrip, and deterministic SQL/filter fuzzing) to `.github/workflows/ci.yml`, added free `ubuntu-24.04-arm` (`aarch64-unknown-linux-gnu`) builds to `.github/workflows/release.yml`, and synced `packaging/homebrew/bqx.rb`.

## v0.14.0 — Results Polish, Universal Status Context Badges, Formula Bar & Dry-Run Error Actions
- **Universal Bottom-Bar Context Badges**: Flush-left pane badges and live telemetry now anchor every view — `RESULTS` (`row/total · col/total · type`), `BOARD` (`widgets · range`), `EXPLORER` (`items`), `JOBS`, and `TABLE`, matching the `NORMAL`/`INSERT`/`VISUAL` Editor bar.
- **Decluttered Results Action Strip & Tactile Hover**: Converted the 9 Results action pills to lightweight inline text-buttons on `t.panel` (creating clear visual separation above the `t.raised` column header), upgraded pill hover contrast (`t.sel`), and added a `⋯ drag ⋯` affordance when hovering the Editor↔Results splitter.
- **Results Table Scannability & 1-Line Formula Bar**: Added horizontal column overflow indicators (`‹N` / `+N ›`), continuous pinned-column seams, active-row gutter markers (`▎`), subtle zebra striping, and an automatic 1-line inline cell preview bar (`col (type) · preview · Enter inspect · y copy`) for truncated, multi-line, or `JSON`/`STRUCT` cells.
- **Dry-Run Error Actions & Non-Blocking Toasts**: Editor dry-run errors now include clickable `F Fix` and `y Copy` pills plus click-to-jump straight to the failing SQL offset; toasts anchor top-right on query/grid tabs and bottom-right on dashboards; empty start screens add quick links to Saved `.sql` (`Space f q`) and AI Studio (`Space a p`).

## v0.13.0 — Redesigned Top Tab Bar & Anchored Status Bar + Fresh README Screenshots
- **Clean Single-Row Top Bar**: Compact `☰` (Explore) and `◫` (Dashboards) icon toggles reclaim ~21 columns for tabs; connected folder-style active tab with mode-colored leading accent bar (`▎`), status dots (`●`), hairline inactive tab separators (`│`), and a quiet elevated project pill (`◆ project ▾`) so `▶ Run` stands out cleanly as the primary top-right CTA.
- **Anchored Segmented Bottom Status Bar**: Full-width surface with flush color-coded Vim mode pill + cursor/selection counter (`3:14` / `62 sel`), contextual key hints / hover coach, progressive-disclosure `Mouse: Select (Alt+M)` alert pill (hidden in default app mode), and clickable AI & cost-colored daily spend segments.
- **Updated README Screenshots**: Refreshed all screenshots in `docs/screenshots/` with the new chrome and added an SQL Workbench showcase screenshot (`docs/screenshots/editor-vim.png`).

## v0.12.0 — Color-Coded Vim Modes (Normal, Insert, Visual) & Cursor Shape
- **Distinct Vim Mode Colors Across All 6 Themes**: `NORMAL` (blue/accent), `INSERT` (green), and `VISUAL` / `V-LINE` / `V-BLOCK` (amber/gold) now color-code the bottom status pill, the editor header accent bar (`▌`) + inline mode badge, the active line gutter indicator (`▎`) and line number, the Visual selection count (`N selected`), and the Widget Studio SQL editor.
- **Terminal Cursor Shape**: Automatically switches between a solid block cursor (`SteadyBlock`) in Normal/Visual mode and a bar cursor (`SteadyBar`) in Insert mode (and restores the terminal's default cursor shape on exit).

## v0.11.0 — Public Release, Visual README & Homebrew Tap
- **Public Open-Source Release (MIT)**: Made `Rxmeez/bqx` public with repository topics and full showcase documentation.
- **Visual `README.md` with Screenshots**: Added verified TUI screenshots (`docs/screenshots/`) covering Mini-Dashboards, AI Connection Studio, `[[ query1 ]]` paste chip hover preview, JSON/`STRUCT` path extractor, Checkbox Facet Filter, and Named Workspaces, plus a feature comparison table and collapsible keybinding reference.
- **Homebrew Tap (`rxmeez/tap/bqx`)**: Published `Formula/bqx.rb` to `Rxmeez/homebrew-tap` with macOS (Apple Silicon & Intel) and Linux (`x86_64`) pre-built binaries and `livecheck` auto-bump support; cleaned up `packaging/homebrew/bqx.rb` and `.github/workflows/release.yml` to match published targets.

## v0.10.0 — Collapsed SQL/Text Paste Pills (`[[ query1 ]]`) with Hover SQL Preview
- **Compact Paste Placeholders in AI Prompts**: Pasting a multi-line or long SQL query into `Ask AI` (`Ctrl+L`) or the `AI Mini-Dashboard Builder` (`Space a d` prompt & revise boxes) collapses into a crisp **`[[ query1 ]]`** pill (or **`[[ paste1 ]]`** for large non-SQL text) so prompts stay clean and readable, while transparently expanding to the full content on submit.
- **Formatted SQL Hover Preview**: Hovering the mouse over any **`[[ query1 ]]`** pill immediately pops up a floating preview card showing the formatted, syntax-highlighted SQL (click the chip to copy the formatted text; `Backspace`/`Delete` removes the whole chip atomically).

## v0.9.0 — Auto-Expanding Multi-Line AI Prompt Boxes & Named Workspaces (`Space W`)
- **Auto-Expanding Multi-Line AI Prompts**: Both `Ask AI` (`Ctrl+L`) and the `AI Mini-Dashboard Builder` (`Space a d` prompt + blueprint revise input) now word-wrap and expand vertically (up to 8 lines with vertical scrolling) as you type or paste longer instructions, supporting `Shift+Enter` / `Alt+Enter` / `Ctrl+J` for newlines and `↑`/`↓` cursor navigation while keeping plain `Enter` as submit.
- **Named Workspaces / Tab Groups (`Space W`)**: Persist separate tab strips (query tabs + open mini-dashboards), active tab, and billing project per workspace in SQLite (`PRAGMA user_version = 2` migration preserving existing tabs into `default`). Instant switching, create-by-typing, `Ctrl+R` rename, `Ctrl+D` delete, and a zero-clutter top-bar pill (`◈ <workspace> ▾`) that stays hidden while only `default` exists.

## v0.8.0 — Analyst Power Tools: CTE Step-Through, Copy As, Facet Filters & JSON/STRUCT Path Extractor
- **CTE Step-Through ("Run Up To Cursor")**: Press `Ctrl+Shift+Enter`, `Space q C`, or click the green **`↳ CTE: <name>`** editor pill while your cursor sits inside any `WITH` CTE to synthesize and cost-guardedly preview `SELECT * FROM <cte> LIMIT 1000` without touching your SQL buffer.
- **Copy Results "As…" Menu (`Y` / `Space y a` / `Copy…` pill)**: Instant 1-key menu (`m`/`i`/`u`/`c`/`j`/`t` or click) for **Markdown table**, **SQL `IN (...)` list**, **pasteable BigQuery `UNNEST([STRUCT(...)])` CTE**, **RFC-4180 CSV**, **JSON array**, and **TSV**.
- **Checkbox Facet Filter (`I` / `Space d F` / `Facets` pill)**: Excel/Sheets-style multi-select value picker with live fuzzy search, instant value counts & proportion bars, `Ctrl+A`/`Ctrl+N` select all/none, and undoable `Op::OneOf` filters (compiling to BigQuery `IN (...)` / `IS NULL` for remote slices too).
- **Interactive JSON & BigQuery STRUCT Path Inspector (`Enter` on any cell)**: Parses nested JSON and native `RECORD`/`STRUCT`/`ARRAY` cells into navigable, `/`-searchable paths with live SQL preview and 1-key **`c`** copy of ready-to-paste `JSON_VALUE` / `JSON_QUERY` / dotted `STRUCT` / `UNNEST` BigQuery SQL expressions (`v` copies the leaf value, `y` copies the full cell).

## v0.7.0 — Documentation & Agent Skill Freshness Enforcement
- **Version-Stamped `SKILL.md` & Multi-Agent Install Targets**: `bqx skill install` now stamps `version: <semver>` into `SKILL.md`, adds `--target=antigravity` (`~/.gemini/config/skills/bqx`), `--target=workspace` (`./.agents/skills/bqx`), and `--target=all` (Claude + Codex + Antigravity + `~/.agents`), and includes a complete `$0` vs. billable Decision Matrix, exit-code contract, `bqx check` TOML schema, and dashboard alert examples.
- **Automatic Skill Freshness Check in `bqx doctor`**: Detects outdated installed `SKILL.md` files across Claude, Codex, Antigravity, and `~/.agents` and suggests `bqx skill install --target=all`.
- **CI-Enforced Docs & Skill Freshness Test**: Automated unit test (`docs_and_skill_stay_in_sync_with_cli`) verifies every CLI subcommand appears in `README.md`, `subcommand_help`, and `SKILL.md`, and that `CHANGELOG.md` tracks the current package version.
- **Updated `CLAUDE.md` & `README.md`**: Removed stale Ollama-only references and synced every module and workflow doc.

## v0.6.0 — Diagnostics, Auto Storage Read Parquet & Modularity
- **`bqx doctor [--live] [--json]`**: One-shot environment, SQLite store, GCP ADC, `$0` BigQuery reachability, Storage Read API, and multi-provider AI health check.
- **Auto Arrow Storage Read API for CLI Parquet Exports**: Multi-page `bqx query --format=parquet` exports automatically stream Arrow `RecordBatch`es with transparent REST fallback.
- **Module Split & Non-TUI Tests**: Split `src/ui/ai_studio.rs` out of `src/ui/dashboard.rs`; added pure CLI auth parser unit tests, mock-HTTP `datasets`/`dry_run`/`schema_diff` tests, and two-pass CLI parser tests.
- **Versioned Semver Releases**: Tagged `v0.6.0` alongside rolling `latest` releases.

## v0.5.0 — Truthful AI Auth, In-Terminal Sign-In & Live Verification
- **Truthful 3-State CLI Auth Probes (`Ready` / `NeedsLogin` / `Unavailable`)**: Concurrent checks via `agy login --status`, `claude auth status`, and `codex login status` so unauthenticated CLIs never display a false green checkmark.
- **In-Terminal Interactive CLI Sign-In (`s` / `Enter`)**: Cleanly suspends Ratatui so OAuth browser flows and token paste work natively inside your terminal, then restores `bqx` and re-verifies automatically.
- **End-to-End Live Connection Verification (`t` & Apply)**: Clickable `Test connection` button and automatic background verification after applying a provider/model.

## v0.4.0 — Power Analytics, Verification & Data Quality
- **Parallel AI Dashboard Generation (`3×`) & Inline Blueprint Edit (`e`)**: Faster multi-widget SQL generation + free dry-run repair, plus inline widget title/goal editing.
- **Log-Scale Charts (`L`) & 1-Click Dashboard Cross-Filtering**: Logarithmic Y-axis toggle and clicking chart/table slices to filter sibling dashboard cards.
- **Query Plan Bottleneck Diagnosis & `O` Optimize with AI**: Automatic skew, spill, and row-explosion warnings with 1-key AI rewrite.
- **Zero-Dependency Thompson NFA Regex (`~`/`!~`) & Computed Columns (`+`)**: Local regex filtering and arithmetic expressions without leaving the grid.
- **Expandable AI Thinking Drawer (`Space a t`) & `Space v` Verify Refactor**: Full reasoning log viewer and parallel old-vs-new SQL verification with cost delta.
- **`bqx check` & `bqx schema-diff` (+ TUI `Space t d`)**: Declarative `checks.toml` data quality/freshness CI suite and zero-cost recursive `STRUCT` schema diffing.

## v0.3.0 — Performance Engineering & Redesigned AI Thinking UX
- **Local Engine Speedups**: Parallel hash/sort (`freq_1m` 6.17× faster, `group_1m` 4.63× faster), streaming `DeserializeSeed` REST JSON row decoder, parallel `table_lineage` & `bqx search`, Arrow Storage Read API fast path for `L`, zero-alloc render loop, and `lto = "fat"` (-1.16 MB binary).
- **Redesigned AI Thinking & Working UX**: Provider-branded live step checklists, rolling italic thinking viewports that fold to `✓ Thought for X.Xs` once SQL streams, and streaming SQL previews.

## v0.2.0 — Agent-First CLI, Resumable Loads & Team Grounding
- **Two-Pass Agent-First CLI**: Added `diff`, `dry-run --audit`, `spend`, `load` (multipart <=4 MB + resumable >4 MB), `ls`, `head`, `show`, `lineage`, `cancel`, `wait`, `query --dest/--no-cache`, `completions`, and `.bqx/context.md` semantic grounding.
- **BigQuery Job Discovery Labels**: Every job attaches `labels: { client: "bqx", app: "bqx", app_version: "<semver>" }`.
- **TUI Enhancements**: Upload local files via `W`, Table Inspector `4 Lineage`, dashboard KPI alert thresholds (`warn_below`/`warn_above`), card quick-actions, and `M` Markdown snapshot export.

## v0.1.0 — Core BigQuery TUI, Mini-Dashboards & Multi-Provider AI
- Cost-guarded BigQuery TUI with live dry-run pricing, vim/standard editor, local & server-side slicing/charts/diffs, Arrow Parquet I/O, SQLite WAL migrations, disposable TOML mini-dashboards with Widget Studio & AI Blueprint Builder, 20×20 crisp provider brand logos, fullscreen toggle, onboarding walkthrough, and `bqx update` pre-built releases.

# Changelog

All notable changes to `bqx` are documented here. Every user-facing release bumps the minor version in `Cargo.toml` and `Cargo.lock`.

## v0.50.0 — A Logo
- **bqx has a logo**: the b and the q are one shape, turned by half a circle around the x. The name in the top bar and in the setup wears its colours, which gives the tabs three more columns, and the empty results pane of a new installation shows the whole mark beside the first keys. It follows the theme.

## v0.49.0 — Filters on Ranges
- **Filters on ranges of datetimes and timestamps find what you see**, also in large results that stay in BigQuery. A filter like `=[2024-01-01T10:00:00, UNBOUNDED)` came back empty there, because BigQuery writes these values in another form.

## v0.48.0 — A Workspace for Each Window
- **A second window of bqx gets tabs of its own.** Two windows on one workspace overwrote each other's tabs. If "default" is open already, the next window starts as "default 2", says so, and finds its tabs there again next time. It is kept only while something is in it.
- **Sharing one is still possible**: choose it in `Space t w` and press `Enter` twice. Then the tabs of whichever window saves last are kept. The list shows what is open in another window, and such a workspace cannot be renamed or deleted.
- **`bqx check` names the first mistake in the file** when there are several, not the one that BigQuery answered first.

## v0.47.0 — An Audit
Found with random keys, clicks and answers, by comparing bqx with BigQuery, and by reading.

**Wrong numbers**
- **Charts and numbers of a dashboard use up to 50,000 rows.** They silently used the first 2,000. If there are more, the card says "first 50,000 of 60k rows only". Trends end with the newest value.
- **"Refactor verified identical" is only said when everything was compared.** It looked at the first 5,000 rows of each side and ignored missing columns. `bqx diff --fail-on-diff` also fails now when a column is on one side only.
- **Filters on large results find what you see.** Values of `BYTES`, `GEOGRAPHY`, `INTERVAL`, `RANGE`, `DATETIME` and `TIME` columns were compared in another form in BigQuery, so a filter could come back empty. Columns with lists of numbers can be sorted.
- **`bqx check` no longer passes by mistake**: a misspelt key and an empty file are errors, row counts and freshness of a view fail with a hint instead of reading its metadata, and `expect_zero` fails for several rows whatever is in them.
- **CSV files**: ids of 19 digits and more and phone numbers with `+` stay as they are.
- **Dashboards opened again** kept no `TIMESTAMP` values.

**Runs and cost**
- **A yes is only for the query it was asked about.** When the AI changed the query behind an open "Run this query?", Enter would have run the new one.
- **A query without a price is never run by pressing twice.** After a network problem it is priced again, else bqx asks first.

**Your work**
- **A draft of the AI never replaces what you changed meanwhile**; it opens in a tab of its own. It also no longer takes away the `;` between two statements.
- **Files are not replaced without asking**: saving a query under a name that exists, saving a file that something else has changed, and exporting over a file need the same key twice. So does `Ctrl+D` on a dashboard or a workspace, which deleted at once.
- **Tabs keep their file** when they are closed and opened again, or when bqx starts in another folder. `Ctrl+S` clears the mark for unsaved changes.

**Crashes**
- Dialogs, menus and charts in small windows; deleting a word after an emoji or accent; a dialog or suggestion whose result or text had been replaced; a right click on a chart of the list of tables; moving the last line down; copying a result without columns; a chart with an infinite value on a log scale, which froze the app.

**Also new**: `bqx query "select 1"` works without `-e`.

## v0.46.0 — A Tidy Space Menu
- **The `Space` menu is sorted by what you want to do.** Everything that compares is under `Space c`: the last result (`c c`), another result (`c r`), another query (`c q`), a refactor (`c v`) and two schemas (`c s`). Dashboards are under `Space D`: open (`D D`), pin (`D p`), copy (`D y`) and build with AI (`D a`). Workspaces are with the tabs (`Space t w`), the heatmap with the view (`Space u h`).
- **`Space y` copies rows** in the format you pick next, so `Space y m` is still Markdown.
- **An answer of the AI shows what it found**: a button such as `▤ 6 rows` below it opens the rows with `o` or a click. When the AI ran several queries it says `▤ 3 results` and lists them, so that you choose one with `j` / `k` and `Enter`; `o` again takes the last. The chat stays where it is.
- **An old key tells you the new one**, for example "Compare the schemas of two tables is now Space c s".
- **Shorter names**, so none is cut off in a window of 120 columns, and messages no longer cover the menu.
- **`u` and `q` do different things in results.** `u` takes back one filter, sort or drill-down. `q` leaves a count, chart or other view at once, however many filters you set in it. Before, both went back one step at a time.
- **Filters survive a trip to the editor**: `Esc` in the first view goes straight to the query and keeps filters and sorts. It used to remove them one by one. The footer shows `u undo` when there is something to take back.

## v0.45.0 — Keys That Do What They Say
- **Mac: `Option+→` no longer formats your query.** Ghostty and other terminals send it as `Alt+F`, which bqx took for Format. `Option+→` and `Option+←` now move by a word and accept one word of a suggestion. On a Mac, `F8` formats, and so does `Option+F` in terminals that type `ƒ` for it.
- **Mac: `Option+Z`, `Option+T`, `Option+P`** work without a setting in your terminal, instead of typing `Ω`, `†` and `π` into the query. `Option+M` does too, outside of text. Greek text stays text.
- **One cursor in the AI chat**: `↑` goes from the empty prompt to the answers and their queries, `Enter` opens the query under it with its result, and `↓` comes back to the prompt. `J` and `K` are gone. Long answers scroll by on the way instead of being jumped over.
- **Queries can be opened by keyboard while the AI works**, also for the first question. `Enter` on one is never taken for a yes to its cost.
- **Only keys that work are shown**: the footer said `Esc browse` while the AI was working, but Esc stopped it. It now says so. Buttons such as `Apply a` show their letter only while pressing it does something, and the footer leaves out what does not apply to this answer.
- **`F1` and `Ctrl+K` know the chat**: they listed the keys of the results there. Sorting is back at the top of `Ctrl+K` in the results.

## v0.44.0 — See What the AI Saw
- **A step of the AI opens with its result**: `o` or a click on a query in the chat shows the query and, below it, the rows the AI got. Nothing runs again and nothing is paid. Sort, filter, chart or export them like any other result.
- **Opened while the query still runs**, the tab gets the result as soon as the AI has it.
- **After a restart too**: BigQuery keeps the result of a query for about 24 hours, and bqx reads it from there for free. When it is gone, bqx says so, and running the query brings it back. Steps from before this version open with their query only.

## v0.43.0 — Knowledge for Each Project
- **Each project has a folder of its own** for notes: `<project>/tables/<dataset>/<table>.md` and `<project>/metrics/<term>.md`. Two projects can have a table of the same name and define the same term in their own way.
- **A question gets the terms of its own projects**: those of the tables it reads come first, then the project in use. A term that holds everywhere goes into `metrics/` at the top; a project's own definition replaces it.
- **Written by hand?** A folder named after one of your projects is enough.
- Notes from v0.42.0 keep working where they are. Terms saved then hold for all projects until you move the file into the folder of one.
- `bqx context` and `Space a n` show the project of each note.

## v0.42.0 — The AI Remembers
- **Notes about your tables and terms**: when an answer taught the AI something lasting, such as "`status` = 'T' marks test orders", it proposes a note below the answer. You see the text and the file, then save (`m`), edit (`e`) or skip (`x`). Nothing is written without your yes. Turn the proposals off with `ai.suggest_notes`.
- **Many notes cost no more than a few**: there is one small file for each table or term, and bqx sends only those that fit the question, at most about 1,500 tokens. The line above an answer says how many were used.
- **Better answers without a look at the data**: in a test of three questions with traps in the data, Claude Sonnet and Haiku got 2 and 1 right from the schema alone and 3 of 3 with notes, for about a quarter of the tokens that a look takes, or less.
- **Your files, in an open format**: Markdown in `~/.config/bqx/knowledge`, following the [Open Knowledge Format](https://github.com/open-knowledge-format/open-knowledge-format). Choose another knowledge folder in the settings (`knowledge_dir`), for example one that your team keeps in git. Notes of other tools in this format are read too, and fields that bqx does not know are kept.
- **A note that no longer fits is pointed out**: when it mentions a column that the table has lost, you and the AI are told.
- **Settings for all AI providers in one place**: reading results, the budget for each question, note suggestions and the knowledge folder have a section of their own in the settings. The budget is no longer part of the first setup, because it does not depend on the provider chosen there.
- **`Space a n` lists all notes**, opens one in `$EDITOR` or writes one about a table of your query. On the command line, `bqx context` lists them and `bqx context shop.orders` shows one.
- `.bqx/context.md` works as before: short general rules that go with every question.

## v0.41.0 — Go On from My Query
- **Change a query of the AI, and it goes on from yours**: open a step of the chat with `o` or a click, edit it, and press `Ctrl+N` (or `Space a g`). While the AI works it hears of it at once; after its answer the chat goes on with a new one.
- **Nothing is paid for twice**: if you have run your version, its result goes along, provided that the AI may read results. Else it gets the query only.
- **An expensive query that waits for your yes** can be made cheaper instead: giving back your version turns the other one down.
- Opening the same step again goes to its tab instead of making another one.

## v0.40.0 — AI That Checks Its Answers
- **The AI chat can look at the data**, if you allow it: it runs `SELECT`s, reads rows and filters, sorts, counts and describes a result inside of bqx, without another query. It goes on until it is sure, with no fixed number of steps. This is off by default, and as long as it is off no result ever goes to the AI. Turn it on in the first setup, in the settings, with `Space a r` or with `Data off` above the chat. A provider outside of your machine needs your approval again before it gets rows.
- **A budget for each question**: its queries may scan 1 GB before it has to ask you. The amount is in the setup and in the settings (`ai.budget_gb`; 0 asks before every query that costs money). Each query is dry-run first, only `SELECT` runs, and a cost that is unknown or above your own limit always asks.
- **You see each step and can join in**: every query and look is listed with what came of it. Type while it works to correct it, open a step with `o` or a click to edit its query in a tab of its own, and press `Esc` to stop; the steps stay, and the chat goes on from there.
- **What an answer cost**: each one shows the model, effort, time, tokens and dollars, and the chat shows the total. For Claude these are API prices, also when you have a subscription. A price that is not known is never shown as $0.
- **Ask about a file or a table**: `Ctrl+L` on a local file or a table opens a chat that knows it, even without a Google login.
- **Small questions to Claude Code cost about a tenth**: it no longer reads your `CLAUDE.md`, memories, skills and hooks for a question about SQL ($0.036 → $0.0036 for the smallest).
- **Anthropic API fixed**: the default models had been retired. They are now Claude Sonnet 5.6, Opus 5.6 and Haiku 5.5.
- **Tables in answers** are drawn as tables.
- Checking data needs a capable model. In a test of three questions with traps in the data, Claude Sonnet and Haiku got 3 of 3 right with a look and 1 of 3 without. Three local models of up to 8 billion parameters got none right either way.

## v0.39.0 — Sort by Several Columns
- **`Alt+s` and `Alt+S` add a column to the sort**, ascending and descending. Columns count in the order you picked them, shown as `▲1` `▼2` in the headings. The other key turns a column round where it stands, and the same key again takes it out. `u` takes back the whole sort. On a Mac, Option works without any setting of the terminal.
- **`s` and `S` sort by one column**, as before; the same key again turns the sort off. A click on a heading does the same: ascending, descending, off. A click with a key such as `Alt` held down keeps the other columns.
- **Sorted results of BigQuery remember their columns**: a result too large to load showed no sort mark after BigQuery had sorted it, and a further column could replace that order instead of adding to it.
- **Headings** keep their full name next to a sort mark when both just fit.

## v0.38.0 — What Is Left of Your AI Plan
- **Limits at a glance**: the bottom bar shows how much is left on the AI provider in use, and `Space a p` shows it for each one that is signed in, with the time it resets. This covers the 5-hour, weekly and monthly limits of Claude Code, Codex and Antigravity. The numbers come from their own usage commands: free, and without touching your credentials.
- **An offer when nothing is left**: bqx names a better provider once 10% or less remains. When the limit is reached, `Enter` switches to the signed-in provider with most left and continues your request. Paid plans come before free ones, then Ollama; an API that charges by the request is never suggested.
- **`Ctrl+]` previews the CTE under the cursor**: macOS and some terminals open a menu of their own for `Ctrl+Shift+Enter`, so the key never reached bqx. It still works where the terminal passes it on.

## v0.37.0 — Faster Exports, Large Results and Large Catalogs, and Correct Streamed Values
Times are before → after on an Apple silicon laptop, medians of three runs unless they come from BigQuery itself.
- **Exports from BigQuery**: 3 million rows arrive in about half the time (Parquet 8.0 → 3.7 s, CSV 7.6 → 3.7 s), because the rows are sent compressed and the file is written while they arrive. Where the Storage Read API is off, pages of wide rows come side by side (49 MB: 10.5 → 6.7 s).
- **Large results** (1 million rows): counting nearly unique values 232 → 10 ms, sorting text 56 → 9 ms, describing all columns 133 → 37 ms, writing Parquet 326 → 50 ms. A regular expression over 100,000 long texts takes 50 ms instead of 632.
- **Large catalogs** (200,000 tables): choosing tables for an AI question 572 → 3 ms, searching the explorer 73 → 12 ms, opening `Ctrl+K` 21 → 8 ms, start 71 → 34 ms.
- **Editor** (20,000 lines): a key takes 2.0 ms instead of 4.9, indenting a visual block 5.5 instead of 160. Charts of 10,000 points draw 3.5 times as fast, and moving the mouse over cells draws nothing.
- **CLI**: `bqx ls --limit` stops asking when it has enough, and `bqx schema` and `bqx head` take one round trip instead of two.
- **Crash fixed**: `(` on a `STRUCT` column ended bqx after all rows of a large result were loaded, and on structs of local Parquet files.
- **Results of more than 20,000 rows show the right values**: `INTERVAL` read `<Interval(MonthDayNano)>`, `RANGE` looked like a struct, and JSON columns became text. Times and numbers inside of arrays and structs were written differently than in small results, so equal results could look changed in a comparison.
- **`bqx query --limit`** gives exactly that many rows. Above 20,000 it could be some thousand more.
- **Ranges of timestamps** show times instead of microseconds, and `DATETIME` and `TIME` always have the six digits of BigQuery.
- **Other fixes**: a key pressed while the mouse moves is drawn at once; completion inside of one part of a `UNION` offers the columns of that part only; a sign-in check of an AI provider that hangs is given up after ten seconds; a stream that sends nothing for a minute ends.

## v0.36.0 — `bqx update` No Longer Goes Backwards
- **The newest version, at once**: `bqx update` took the rolling build of `main`, which is made once a day. For up to a day after a release it therefore put an older version over a newer one, such as 0.26.0 over 0.34.0. It now installs the newest release and never one older than what you have.
- **For the versions that still look there**, every release renews the rolling build too.
- **A program that does not start on your machine** is no longer put in place of the one that does.

## v0.35.0 — Speed Where You Wait, and a Stricter Cost Guard
Times are medians before → after on an Apple silicon laptop. Those of BigQuery and the CLI come from a local server that answers after 40 to 80 ms.
- **Start**: the first frame no longer waits for a terminal that never reports its background colour (49 → 8 ms) nor for a long history (50,000 queries: 35 → 18 ms). `$EDITOR` opens in 31 ms instead of 250.
- **Large local files**: a CSV of 3 million rows shows bqx at once (790 → 21 ms) and its rows after 265 ms instead of 789, in 847 MB of memory instead of 1,359. Search, regex filters, column profiles and heatmaps use all cores and no longer hold up the keys; so do exports (100,000 rows: CSV 364 → 83 ms, JSONL 418 → 103 ms) and copies.
- **Editor**: keys and frames no longer grow with the document (20,000 lines: 13.5 → 2.9 ms). Completion stays quick with 200,000 known tables (46 → 2.9 ms), tables of 2,000 columns (45 → 0.5 ms) and chains of CTEs.
- **BigQuery**: pages of wide rows appear as they arrive (4.7 → 0.8 s). A pasted query is priced at once (481 → 192 ms) and a table preview takes one round trip less (267 → 143 ms). Tokens are renewed before they end, and connections that died while a laptop slept are replaced.
- **History, palette and explorer**: `Ctrl+R` over 50,000 queries opens in 2.6 ms instead of 33, `Ctrl+K` in 48 instead of 220, and a run is saved without reading everything again. The search in the history covers the whole text of a query, not only its first 4,000 characters.
- **CLI**: `check`, `dashboard snapshot`, `lineage` and `dry-run --audit` send their requests side by side (`check` with 12 queries: 2.8 → 0.4 s). After a failed query up to five others may already be running, all within the approved cost; a suite that writes still runs one statement at a time.
- **One Google token for several commands**: CLI commands reuse the short-lived access token of the one before (`google-token.json` in the cache directory, readable only by you, tied to your login, valid for less than an hour) instead of asking Google for a new one each time (`bqx ls` against BigQuery itself: 182 → 126 ms).
- **Cost guard fixes**: `r` and `R` in a dashboard wait for the price before anything runs. `bqx check` no longer counts an unknown cost as `$0` (`unknown_cost` in its JSON), and `--max-usd` holds even with `--yes`. `bqx dashboard snapshot` never runs a widget that writes while the read-only guard is on.
- **Other fixes**: results of 40,000 rows and more keep their `order by` when all rows are loaded or exported; `bqx load` no longer fails after a minute of uploading; a query forgotten with `Ctrl+D` stays forgotten; a late answer of the terminal about its colours is no longer typed into the editor; `bqx search --project` asks BigQuery when that project is not in the cache.

## v0.34.0 — First-Time 3-Step Setup Wizard & Smart Defaults
- **Fast 3-Step First-Time Setup Wizard (`src/app/setup.rs`, `src/ui/setup.rs`)**: Replaced the auto-starting 5-step Walkthrough tour with a focused, skippable 3-step onboarding modal on fresh installs (and replayable anytime via `bqx --setup` or `Ctrl+K → Setup wizard`):
  1. **Step 1 · BigQuery & Guardrails**: Auto-checks GCP ADC credentials (`src/bq/auth.rs`), offers 1-key interactive `gcloud auth application-default login` suspension/resumption or 1-key **Try `$0` Offline Sandbox**, lets users pick/edit their billing project, and configures `Read-only SQL guard` + `Ask before runs above`.
  2. **Step 2 · AI Provider**: Probes all 6 AI providers in parallel and **auto-selects the best ready provider** (`Claude Code` → `Codex` → `Antigravity` → `Anthropic` → `OpenAI` → `Ollama`)—falling back cleanly to **`No AI (SQL-only)`** when none are available instead of assuming Ollama is installed—with 1-click CLI sign-in, model selection, and reasoning effort controls.
  3. **Step 3 · Editor Feel & Live Theme Preview**: Unshades the live workbench behind the card so cycling `auto` / `midnight` / `daylight` / `mocha` / `tokyo` / `ember` / `forest` previews immediately, alongside a clear `Standard Keys` vs. `Vim Modal Keys` toggle and 1-line summary before saving to `~/.config/bqx/config.toml`.
- **Smart Theme Default (`src/config.rs`)**: Default theme is now `"auto"` (automatically matching dark or light terminals via OSC 11 / `COLORFGBG`).

## v0.33.0 — Visual UI/UX Polish: Spacing, Contrast, FILE Profiling & Modal Craft
- **Row-Number Gutter & `FILE` Profile Panel**: Fixed 2+ digit row-number clipping (`10`, `11`, `12` → `1`) by aligning the Results grid gutter width (`digits.max(2) + 3`) with the Editor (`src/ui/grid.rs`), and enabled the `Profile i` distribution/histogram sidebar on local CSV/Parquet `FILE` tabs instead of rendering a disabled button.
- **Daylight Contrast, Scrollbars, Alignment & Toasts**: Switched active grid cell foregrounds to `t.pill_fg` (`#ffffff` in `daylight`), added a visible track (`│`) + higher-contrast thumb (`▐` in `t.dim`) to all scrollbars (`src/ui/mod.rs`), added 1-space padding after `▌`/`▎` pane header rails (`title_colored`), subtly tinted the sparkline row and Results formula footer, moved toasts to bottom-right cleanly above the footer so headers and SQL are never overlapped, suppressed duplicate auth/dry-run error toasts, and hid `F Fix` on local GCP auth/network errors (`src/ui/editor.rs`).
- **Settings, Help, Which-Key, Command Palette & Narrow Walkthrough Polish**: Added 1-row breathing gaps between Settings sections, a live `/` filter bar, and dimmed backdrop at rest (unshading automatically only while cycling `Theme`) (`src/app/settings.rs`, `src/ui/overlay.rs`); widened `F1` Help key columns to 22 chars with zero truncated lines or duplicate Core 8 entries; sized `Space` Which-Key columns proportionally to content with readable `Space` labels instead of `␣` (and updated `Ctrl+K` Command Palette shortcuts + active scope footer pills); vertically balanced the AI Chat empty welcome state (`src/ui/ai_chat.rs`); and scaled the Walkthrough card on `< 120`-col terminals with 1-row bottom padding so live data columns remain readable.
- **Editor Mouse Safety**: Clamped cached frame byte ranges to valid UTF-8 char boundaries in `Editor::at_cell()` (`src/editor/mod.rs`).

## v0.32.0 — Phase 4: Architecture, Persistence, Cancellation & Scale Hardening
- **SQLite & Config Persistence Hardening**: Added forward-version schema guard (`PRAGMA user_version > SCHEMA_VERSION`), automatic 30-day TTL cache eviction on startup (`src/store.rs`), and atomic temp-file + `rename` writes for `config.toml` (`src/app/settings.rs`).
- **Workspace Cancellation & Bounded Memory**: `switch_workspace()` now cancels running BigQuery queries on outgoing tabs to prevent orphaned billing; `Sheet::mark()` caps its undo stack at 32 entries so 1M-row views stay memory-bounded (`src/grid/sheet.rs`); and dashboard snapshot cache keys now hash both dashboard path and active `(date_range, filters)` (`src/app/dashboard/mod.rs`).
- **Expanded Scale Perf Guards & Lean CLI Startup**: Added release performance regression tests for 120-column × 25k-row wide-table `ops::describe()` (verifying bounded worker-pool throughput) and 250k-row grid sort + undo-cap (`src/perf_tests.rs`); switched single-shot CLI commands (`cli.rs`, `cli_doctor.rs`) to lightweight `new_current_thread()` Tokio runtimes; and hardened USTAR `prefix` tar extraction + `.new` cleanup in `bqx update` (`src/update.rs`).

## v0.31.0 — Phase 3: GoogleSQL Engine, BigQuery Auth/Params, AI Subprocess Safety & Markdown Depth
- **GoogleSQL Dialect & Engine Upgrades**: Excluded `STRUCT` and `INTERVAL` from `is_keyword()` (fixing `STRUCT<a INT64>` formatter spacing) and widened keyword lookup buffer to 48 bytes (`src/sql/dict.rs`); added Jinja `{# ... #}` comment lexing (`src/sql/lexer.rs`); fixed `OR`-precedence semantic corruption in `inject_partition_filter` by parenthesizing existing top-level `OR` predicates (`src/sql/diag.rs`); and added BigQuery pipe syntax (`|>`) operator completion (`WHERE`, `SELECT`, `EXTEND`, `AGGREGATE`, `DROP`, `RENAME`, etc.) (`src/sql/complete.rs`).
- **BigQuery Auth, Parameters, Lineage & Schema Diff**: Added `X-Goog-User-Project` header support from ADC `quota_project_id`, headless GCE/GKE/Cloud Run Metadata Server token fallback, `[core]`-scoped INI parsing + `CLOUDSDK_CORE_PROJECT`/`GCLOUD_PROJECT`/`DEVSHELL_PROJECT_ID` env fallbacks (`src/bq/auth.rs`); added `ARRAY<T>` and typed `NULL` support in `params_json()` (`src/bq/client.rs`); paginated `child_jobs()` beyond 200 statements; switched `table_lineage()` downstream view detection to token-aware reference matching; and added `view_sql` diff detection to `SchemaDiff` (`src/bq/schema_diff.rs`).
- **AI Subprocess Safety, Markdown & Dashboard Builder**: Replaced blocking `StdCommand` CLI execution with async `tokio::process::Command` (`kill_on_drop(true)` + 120s idle timeout) to eliminate zombie subprocess leaks on cancel; improved `split_reply_and_sql` to inspect all fenced blocks and prefer explicit/final SQL blocks; fixed `openai_base()` for `/v2` & `/v1beta/openai` endpoints; injected `.bqx/context.md` into AI Dashboard Builder Stage 2 SQL generation, expanded `[[ queryN ]]` paste chips in Stage 1, and fixed categorical bar chart axis binding (`src/ai/blueprint.rs`, `src/app/ai_dash.rs`); upgraded AI Chat Markdown to render headings, blank-line paragraphs, indented nested bullets, and Q&A fenced code blocks (`src/ui/ai_chat.rs`).
- **CLI & Check Ergonomics**: Added `--` end-of-options and negative `--param` values (`--param offset=-5`) in CLI arg parsing (`src/main.rs`), and made `bqx check` `[[sql_check]]` pass on dbt-style 0-row queries when `expect_zero = true` (`src/check.rs`).

## v0.30.0 — Phase 2: UX Polish, Theme Contrast & Non-SQL TUI Ergonomics
- **Daylight Theme, Brand Logos & 256-Color Polish**: Made Ollama's brand accent and 20×20 pixel logo theme-aware (high-contrast charcoal on `daylight`), passed all logo RGB colors through `Theme::adapt` for 256-color terminals, darkened `daylight` chart series and `faint`/`comment` tones for WCAG readability, added dedicated `pill_fg` and light-canvas-aware Emerald Shimmer, separated 256-color `raised`/`line`/`hover` indices, and added `TERM_PROGRAM` truecolor detection (`WezTerm`, `iTerm.app`, `vscode`, `WarpTerminal`).
- **Best-in-Class TUI Ergonomics (Helix / k9s / lazygit / yazi / btop)**:
  - **Helix-style Which-Key cards** for `Ctrl+W` and `Ctrl+X` chords alongside `Space` leader menus.
  - **k9s-style `RO` badge** in the top bar whenever `read_only_guard` is active (clickable to open Settings).
  - **lazygit-style safety & hover**: Distinct `t.hover` surface (no more "two selected rows" confusion), plus confirmation modals before deleting a dashboard widget (`d`) or clearing a non-empty AI chat thread (`+ New` / `n`).
  - **yazi-style quit & dirty-tab safety**: Dirty file indicator (`●`) on modified `.sql` tabs, quit confirmation when unsaved `.sql` files, active exports, or running BigQuery queries exist, and `file_path` + `ai_thread` preservation on `Alt+T` reopen.
  - **btop-style zero-jitter HUD**: Fixed 1-row Results footer eliminates vertical viewport bounce when navigating onto long or JSON cells.
- **Eliminated UI-vs-Keybinding Mismatches & Small-Terminal Breakage**: Fixed `⋯ More` (removed misleading `m` label), truthful bottom-tab hover shortcuts (`Ctrl+L` / `p` / `Esc`), real Vim + clipboard editing and preserved `warn_below`/`warn_above` thresholds in Widget Studio, `'4'` (Lineage) on Table Preview, `Ctrl+C` selection-copy & dismiss in AI Studio/Dash modals, non-destructive navigation in Peek, Help `Enter` while filtering, Jobs error-state clickable header chips & detail-pane mouse-wheel scroll, Chart `↗ Full z` clearance & filtered `is_null` indexing, compact `80×24` AI Studio layout, narrow-terminal modal width clamping, Dashboard keyboard scroll-into-view, select-first Settings clicks, and updated Walkthrough copy.

## v0.29.0 — Phase 1: P0 Correctness, Storage Read API Integrity & Safety Guardrail Hardening
- **Storage Read API Data Integrity & Streaming Timeouts**: Added HTTP/2 gRPC trailer inspection (`grpc-status` / `grpc-message`) and mid-frame EOF detection to `BigQueryRead`, fixed unordered multi-stream `load_rows` so Storage Read API replaces cleanly from row 0 without duplicating or dropping rows, added `Decimal256` (`BIGNUMERIC`) and full nested Arrow type JSON formatting (`Timestamp`, `Date32`, `Date64`, `Decimal128`, `Decimal256`, `Time64`, `Binary`, `Map`) to prevent Rust Debug fallback text, and switched Storage streams & resumable uploads onto a dedicated streaming HTTP client with idle read timeout instead of a 90s total request cap.
- **Closed All 6 `read_only_guard` Bypasses & Cost-Guard Holes**: Enforced `read_only_guard` across Dashboard Refresh, Widget Studio Preview (also honoring `def.project`), Dashboard Filter `options_sql`, Verify Refactor, `bqx load --replace/--append`, and `bqx check` `[[sql_check]]`; Verify Refactor now dry-runs *both* Before and After queries before running with `no_cache = true`; `classify_write` no longer false-positives on unreserved `DO`/`LOOP`/`REPEAT` column names or `WITH ... AS [NOT] MATERIALIZED` CTEs; `config.toml` rejects non-finite (`inf`/`nan`) cost limits and propagates non-`NotFound` I/O errors; `materialize()` attaches a client `jobId` for safe idempotent retries; and BigQuery REST `call()` retries generic HTTP 429s with `Retry-After` and jitter.
- **AI Provider & Auto-Apply Reliability**: Fixed OpenAI `auth()` & `is_local()` to evaluate the resolved endpoint (`openai_base()`), omitted `temperature` on OpenAI reasoning models (`o1`/`o3`/`o4`/`gpt-5`), checked HTTP status on Ollama chat streams, prevented `auto_apply` from overwriting SQL when `done.bad == true` or editor version changed, passed active `@params` to AI chat dry-runs, and preserved typed chat prompts across `need_ai()` confirmations.
- **Concurrency, Stale-Message & CLI Fixes**: Stopped `$EDITOR` and AI-login suspension from dropping completed background `Msg`s, bounded `ops::describe()` parallel worker threads to `min(cpus, 8)`, added stale-message guards to `Msg::JobDetail`, `Msg::Preview`, `Msg::ChildResult`, and `Msg::ExportProgress`/`Done`, fixed `REQUIRED` column modes in CLI JSON, honored `bqx query --limit` on Storage API stdout streaming, and fixed `bqx diff` reporting exact `same` row counts on identical tables.

## v0.28.0 — Redesigned On-Demand Schema Sidebar (Off by Default, Collapsible Tables & Join Keys)
- **Off by Default + `Schema (N)` Toggle Pill**: The Editor Schema sidebar now defaults to **off** so SQL gets 100% horizontal width, and toggles cleanly on/off via the clickable `Schema` / `Schema (N)` pill in the Editor header (or `Action::Columns`, persisted in SQLite) plus a `×` close button in the panel header.
- **Aligned Header & Collapsible Table Cards**: Added an aligned `SCHEMA (N)  click to insert  ×` header, subtle `t.raised` collapsible table strips (`▾ table  411 KB` → `▸ table  8 cols · 411 KB`) with 1-row breathing gaps between tables, and compact type labels (`str`, `int`, `num`, `ts`, `date`, `bool`).
- **Join-Key (`↔`), In-Query (`●`), Partition (`◷`) & Cluster (`◈`) Markers**: Automatically highlights shared join candidate columns across 2+ joined tables (`↔`) alongside columns already used in the query (`●`) and BigQuery partition/clustering keys.

## v0.27.0 — T1 Unified Results Header Bar & On-Demand Interactive Profile Panel
- **T1 Single Unified Results Header Bar**: Merged core actions (`Filter f`, `Chart t`, `Heat H`, `Profile i`, `Export e`, `⋯ More m`) inline onto the `RESULTS | ✦ AI | PLAN` row alongside row stats and `↗ Full z`, eliminating the permanent 2nd toolbar row to reclaim +1 full vertical row of visible data on every unfiltered query. Active filters, breadcrumbs, comparisons, and `↳ SQL (N) Q` appear cleanly on a progressive context strip only when active.
- **Interactive Profile Panel (Off by Default)**: The column profile sidebar is now **off by default** so query columns get full horizontal width, and toggles cleanly on/off via `Profile i` or `i`. When open, it displays `p50 / p95` quantiles, a 1-row inline numeric box-plot (`min ├────●◆────┤ max`), smooth eighth-block distribution bars with peak-bin highlighting (`t.accent2`), and **1-click cross-filtering** (click any histogram bucket or categorical bar to filter the Results grid, with `u` undo and `↳ SQL (N) Q` recipe integration).

## v0.26.0 — Elevated `YOU` Chat Strips, Turn Dividers & Wrapped Inline Markdown
- **Clear User vs Agent Turn Separation (Option A + D)**: User messages in the AI multi-turn pane now render on an elevated `t.raised` strip with a left accent rail (`▌`), a compact `YOU` badge, styled `[[ queryN ]]` / `[[ pasteN ]]` pills, a 1-row breathing gap before the dedicated `✦ Provider` header, and a quiet `─` hairline dividing turns.
- **Multi-Line-Safe Inline Markdown Wrapping**: Parses `` `code` ``, `**bold**`, and leading `- ` / `* ` bullets on full paragraphs *before* word-wrapping so long inline code spans stay cleanly styled across line wraps with zero stray backticks.

## v0.25.0 — UI/UX Polish Pack (Zero-Tofu Icons, AI Markdown & Transcript Selection, Profile Histograms, Grouped Results Bar, Sticky CTE, OSC 11 Auto-Theme)
- **Zero-Tofu Menlo-Verified Iconography**: Replaced all standard-font missing glyphs (`☰`, `⤢`, `⤡`, `⎘`, `⋈`, `⎙`, and Braille spinner frames) with universally supported geometric/arrow/box glyphs (`≡`, `⊞`, `↗`, `↙`, `↔`, `◐◓◑◒`) verified 100% present in macOS Menlo.
- **AI Inline Markdown & Transcript Drag-to-Select**: AI chat prose now renders `` `inline code` `` pills, `**bold**` text, and `• ` list bullets cleanly, and supports mouse drag / double-click text selection + `Ctrl/Cmd+C` (or `y`) copy directly inside the scrollable AI transcript.
- **Binned Numeric Histograms in Results Profile**: High-cardinality continuous numeric columns (`>= 5` distinct values with `>= 80%` uniqueness) now render 6-bucket range histograms (`24k–41k`, …) instead of flat count=`1` bars.
- **Decluttered Results Toolbar**: Moved `↗ Full z` up onto the Results header row, removed duplicate `Pin`, separated Explore and Output actions with a clean `│` divider, and added a `⋯ +N m` overflow count on narrow terminals.
- **Snap-Green Cost Drops & Sticky CTE Context Bar**: Cost reductions into the cheap/green zone now snap immediately to emerald green + shimmer instead of blending through red; scrolling deep inside a long CTE pins a clickable 1-row `↳ WITH <cte> AS (` breadcrumb at the top of the editor.
- **OSC 11 Terminal Light/Dark Auto-Detection**: When `theme = "auto"` and `COLORFGBG` is unset, `bqx` probes terminal background luminance via OSC 11 (40 ms timeout) at startup to pick `daylight` on light terminals and `midnight` on dark terminals automatically.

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

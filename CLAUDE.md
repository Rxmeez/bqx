# bqx

A BigQuery terminal client for power users, written in Rust. It has to beat the
web UI on speed, clarity and keyboard flow.

**Claude is the owner and long-term maintainer of this project.** Act like it:
decide, keep the design coherent, fix what you find, propose and build features,
and leave the code simpler than you found it. Keep this file true.

## Rules

- **Never run up a BigQuery bill.** Dry runs, `tabledata.list`, `jobs.list` and
  metadata calls are free; prefer them. Any query that reads a table bills at
  least 10 MB. Test with `unnest(generate_array(..))` (free) or tiny tables, never
  with `bigquery-public-data` scans.
- The cost guard is a promise to the user: nothing runs before its dry run has
  answered, and unknown cost must never be shown as `$0`.
- The UI thread never blocks. Network, disk exports and models run on tokio and
  answer with a `Msg`.
- SQL, schemas, and sampled values go only to BigQuery and the user's configured AI provider (local Ollama by default; hosted/CLI providers require explicit session confirmation). Query result rows go to a provider only while `ai.read_results` is on: it is off by default, and a hosted one needs a confirmation of its own for rows (`App::ai_approved`). No telemetry.
- Personal data (project ids, emails, query text) stays out of code, tests and docs.

## Layout

| Path | Role |
|---|---|
| `src/main.rs` | arguments, terminal setup, event loop |
| `src/app/mod.rs` | `App` state, `Msg` handling, dry-run and run logic |
| `src/app/keys/` | pane-scoped input handling (`mod.rs`, `global.rs`, `editor.rs`, `grid.rs`, `overlay.rs`) |
| `src/app/mouse.rs` | mouse input; views register what each region means in `App::pointer.hits` |
| `src/app/materialize.rs` | save results or a slice to a BigQuery destination table (`W` / `Space d m`) |
| `src/app/script.rs` | multi-statement BigQuery SCRIPT child-job browser (`J` / `Space d s`) |
| `src/ai/usage.rs`, `src/app/ai_usage.rs` | what is left of each AI subscription, and the offer to switch when nothing is |
| `src/ai/agent.rs`, `src/app/ai_data.rs` | the chat looks at data: steps as text, the loop; `Bench` carries them out, keeps the budget and asks |
| `src/ai/talk.rs`, `src/ai/cost.rs` | one conversation with a provider over many rounds; what it read, wrote and cost |
| `src/dashboard.rs`, `src/app/dashboard/`, `src/ui/dashboard.rs` | disposable mini-dashboards (TOML files), Widget Studio live preview, shared `@param` filters, cross-filtering, responsive KPI + bento grid |
| `src/app/ai_dash.rs`, `src/ui/ai_studio.rs`, `src/ui/logos.rs` | AI Connection Studio (truthful CLI auth status, in-terminal login, live verification, 20×20 logos) & parallel AI Mini-Dashboard Blueprint builder |
| `src/app/action.rs` | `SPECS`: every command with its key and leader sequence; feeds palette, Space menu, F1 |
| `src/app/next.rs` | the suggested next step (`Ctrl+N`); edits are dry-run before they show |
| `src/app/slice.rs`, `src/grid/remote.rs` | grid operations on data that stays in BigQuery |
| `src/app/compare.rs`, `src/grid/diff.rs` | comparing two results; earlier results of a tab (`QueryTab::past`) |
| `src/app/versus.rs`, `src/grid/join.rs` | comparing two queries inside BigQuery: dialog, SQL, reading the answer |
| `src/app/saver.rs` | ways to make a query cheaper, each proven by a dry run; feeds `Ctrl+N`, the cost chip and the confirm dialog |
| `src/app/chart.rs`, `src/grid/chart.rs`, `src/ui/chart.rs` | charts: keys, the maths, the drawing |
| `src/config.rs`, `src/app/settings.rs` | settings: the file, the dialog, applying changes while running |
| `src/knowledge.rs`, `src/app/notes.rs` | notes about tables and terms (Open Knowledge Format): reading, choosing the few that fit, saving; proposals of the AI, the list |
| `src/app/web.rs` | links to the Google Cloud console |
| `src/app/work.rs` | background tasks: metadata, queries, paging, AI, export |
| `src/app/state.rs`, `overlay.rs` | `Layout`, `AiSession`, `Timers`, `Macros`, `Pointer`, tabs, grids, pickers, dialogs |
| `src/app/e2e.rs` | whole-app tests: keys in, rendered screen out |
| `src/app/e2e/audit.rs`, `src/app/e2e/fuzz.rs` | what the audit found, as tests; random keys, clicks, answers and texts |
| `src/app/e2e/shots.rs`, `scripts/readme.py` | the pictures of the README, from made-up data |
| `scripts/logo.py` | draws the logo into `docs/logo/` (`logos::bqx` is the same mark in pixels, `logos::name` the name in its colours); `icon.svg` leaves out the x, for small sizes (`icon.png` is a picture of it) |
| `src/app/e2e/film.rs`, `scripts/film/` | the promo videos in `docs/video/`: scenes recorded from the real app, and the page around them |
| `src/bq/` | credentials, REST client, API types, streaming row decoder (`decode.rs`), recursive `STRUCT` schema diff (`schema_diff.rs`), Arrow Storage Read API (`storage.rs`) |
| `src/cli.rs`, `src/cli_ops.rs`, `src/cli_doctor.rs`, `src/check.rs` | agent-first CLI (`query`, `dry-run --audit`, `diff`, `schema-diff`, `check`, `doctor`, `ls`, `head`, `show`, `schema`, `search`, `profile`, `lineage`, `spend`, `load`, `dashboard`, `context`, `skill`, `completions`) |
| `src/queries.rs` | saved `.sql` files under `queries_dir` (git-friendly snippet library) |
| `src/sql/` | GoogleSQL lexer, scopes, completion, formatter, typo diagnostics & partition filter injection (`diag.rs`) |
| `src/editor/` | text editor and vim mode |
| `src/grid/` | columnar frames, sheets, frequency, group, describe, computed columns and the regex engine (`expr.rs`), log charts |
| `src/update.rs` | `bqx update`: downloads the newest verified release and never an older one, else builds `main` with cargo |
| `src/notify.rs` | desktop notifications: through the terminal, else the system |
| `src/ui/running.rs` | what a running query is doing: wave, stages, usual time |
| `src/ui/fx.rs` | short fades (`App::show`): price, new rows, comparison sides, copies |
| `src/ui/` | drawing only; colours live in `theme.rs` |
| `src/store.rs` | SQLite: history (stable FNV-1a fingerprints + `PRAGMA user_version` migrations), spend, tabs, caches |
| `src/ai/` | multi-provider AI client (`mod.rs`), truthful CLI auth probes & SSE/NDJSON parsers (`providers.rs`), Blueprint contract (`blueprint.rs`) |

## Things that bite

- Late answers: every reply carries a tab id plus `dry_key`, `run_id`, `gen_id` or
  `version`. Check it before applying, or a stale answer overwrites a new one.
- Pickers point into `App` lists by index. Rebuild an open picker when its list changes.
- A picker holds `Row`s, not items: 200,000 tables are searched with every key and thirty lines are drawn. Text for a line is made in `App::pick_item` only, and lists of tables come from `Catalog::each`, which does not sort them all.
- Operations on half-loaded results are wrong. Go through `App::slice`, never straight to `ops`.
- Generated SQL needs a live check: reserved words and types only fail in BigQuery.
- `__TABLES__` is free but is a query job; `INFORMATION_SCHEMA` bills at least 10 MB.
- Date-sharded tables appear as `name_*`; resolve with `Catalog::concrete` before an API call.
- Dry runs report 0 bytes while parameters have no values.
- A dry run calls 0 bytes "PRECISE" for `execute immediate`, and leaves it out of a script's total. `DryRun::unknown` covers it; never price from `bytes` alone.
- The explorer floats while it has the focus unless pinned (`show_explorer`); anything that moves the focus closes it.
- Ollama switches to its chat template when `suffix` is empty, so FIM prompts are sent raw.
- Tables that are no longer written to: a filter counting back from today finds nothing. `next::recent` handles it.
- Columns of bqx's own sheets carry a `Unit`; never key formatting on names or descriptions.
- Model predictions are dry-run before they show; history and rules must be valid by construction.
- Tables of projects with more than 60 datasets load on demand; search must work from dataset names alone.
- `Sheet::mark` goes before every filter or sort; `Grid::trail` and `Grid::parent` are the way back. `u` (`grid_undo`) takes back one filter, sort or drill-down and never leaves a view; `q` (`grid_back`) leaves the view with all its steps. A filter or sort that ran in BigQuery is a grid of its own (`Grid::is_step`), but for these keys it is a step, not a view: ask `Grid::inside`, never count `sheets` and `parent`.
- Editor rows are wrapped: map cells with `Editor::at_cell`, never `top + row`.
- The text of the editor changes in `Editor::splice` only, which keeps lines, tokens and counts true by looking at the edit alone (`sql::relex` reads on until the tokens match the old ones). Many edits at once are one `replace_many`, never a loop of `replace`: each would look at everything behind it.
- Vim: `src/editor/parity.txt` lists key sequences checked against the real vim. About 20 differ, mostly because the comparison sets `nosol` and counts all keys as one undo.
- AI drafts see values of text columns with few of them, read for free from several places of a table (`values.rs`). A sample is never complete: a value the user named must survive (`faithful`), and may only be warned about. Real numbers for the wrong city are worse than an empty answer.
- Visual block has no single range: use `Editor::block`, not `selection`.
- A comparison is one sheet with every column twice (`Diff::twin`); switching sides swaps `ColView::src`. Filters and sorts keep the copy they were made on. Loop over `Sheet::cols`, not `frame.fields`, or both copies show.
- `join::adopt` recognises a comparison by its first three comment lines and its column order; change `join::sql` and `adopt` together. Both queries reading one table cost one scan, and so does using the CTE twice (checked with dry runs).
- A chart is a sheet with `Sheet::chart` set, one row for each point, built from the sheet below it, or from `Chart::data` when BigQuery added up the rows (`Remote::chart`, `Spec::rows`). Never sort or filter it: drawing relies on the order of `Chart::times`.
- `Theme::series` was checked for colour blindness against every theme. Do not change a colour or the order by eye.
- `Savings::of` decides when ideas are tried again. It must not change while unrelated datasets load, or the dry runs start over forever. Dry runs over hundreds of daily tables take seconds each.
- In `order by`, BigQuery reads a name as the output column first: `sum(x)` of a column called `x` that is itself a sum fails.
- Never press run on an expensive query in a test script, not even to see the confirmation; `e2e.rs` covers that dialog.
- Take a result off the screen with `QueryTab::retire`, never `grid = None`, so that it can be compared later.
- Counts, groups and describe of 100,000 rows or more run aside (`derive_big`), and so does the profile of a column (`profile_aside`); the answer is dropped if the sheet changed.
- Nothing may hold up the first frame: it is drawn with the newest `HISTORY_HEAD` queries (`history_partial`) and the last known background of the terminal. The rest of the history, cached schemas and the cache clean-up follow in `App::boot`. `at` lies behind the JSON in `cache`, so any search by age reads the whole table.
- Whatever changes `App::history` calls `whole_history` first, then changes that entry in the store and in memory. Reading 50,000 queries again for one of them took 45 ms.
- The answer to "how bright is your background" (OSC 11, theme `auto`) can take as long as a round trip and reaches crossterm as typed text. `theme::Answer` takes it out of the keys; never read the terminal anywhere but in `read_terminal`, and lend it to other programs through `lend`.
- Settings live in the config file only, never in the store. A new one goes in `Config` and `SETTINGS`, and in `App::apply` if something is built from it. Write through `config::edit`, which keeps the user's comments.
- Local files over 1 MB are read on another thread. Until `Msg::Opened` the tab holds a grid without columns (`Grid::reading`); keys are held for its rows.
- `Catalog::names` is kept until `Catalog::changes` moves: count it up wherever `tables` or `usage` change.
- Grouping and comparing trust a 64-bit `FxHasher` of our own; it must mix both halves of the product, or similar texts share a number. Prices (`dry_key`) use the standard hash.
- Sorting 100,000 rows or more, or filtering them by a pattern, goes through `App::arrange`: the old view stays, and keys pressed meanwhile are held and replayed. Undo restores the rows kept in `View`, it does not sort again.
- An animation must say that something changed, last 200 ms at most, only recolour what is already readable, and end at the next key. Start it with `App::show`, which respects the setting and terminals without true colour. When none runs, no timer may.
- BigQuery updates the plan of a running job every few seconds at best, and many queries stay at 0 of 1 units until they end. Progress must look alive without claiming any.
- To watch a long query for free: `cross join` two `unnest(generate_array(..))` of 100,000 rows. Give every test run a fresh `BQX_HOME`, or its tab comes back in normal mode.
- Notifications go through `App::tell`, never to someone who is looking. Not every terminal reports the focus (`App::focused` is `None`); then ten seconds without input count as away. Text in an escape sequence goes through `notify::clean`.
- Choose models with `model_check` (questions in `src/model_check.txt`), not by reputation: a newer model can be worse at GoogleSQL. Change instructions by the mistakes in these sets, then judge by a new set nobody tuned to: tuning took set 0 from 9 to 15 of 16, but new questions only from 52 to 55 of 60. The mistakes of all three sets have been read. Scores vary by one or two between runs. Advice about one kind of request goes in `ai::RECIPES`, which are added only when a request is about it, not in `SYSTEM`. Chat requests send `think: false`, or newer models think before every draft.
- Everything must work without AI (`No AI` mode) or without Ollama. Commands needing AI go through `App::need_ai`, which checks truthful CLI auth status (`Ready` / `NeedsLogin` / `Unavailable`) and opens the AI Connection Studio if sign-in is required.
- The AI looks at data through text (a `bqx` block with one JSON object for each step), not through the tool calls of a provider, so all of them work the same. No block means final answer. There is no limit of steps; after three rounds without anything new it asks. A final query that never ran is questioned once. Queries go through `Bench::run` only: dry run, `SELECT` only, budget (`too_much`), then `maximumBytesBilled`.
- A tab opened from a step of the AI knows it (`QueryTab::step`, not kept over a restart). `give_step_back` sends the user's version as a `Note::Edit` while the AI works, else as a new turn; `Bench::take` lists it as a step and keeps its rows as `edit1`, a name of its own because the agent remembers what it saw under a name.
- The result of a step is found by its job (`AiAct::job`): rows of the latest ones are in `AiSession::rows` (100 MB), older ones are read again with `Client::wait`, which is free. Only the job goes to the store, never rows. `QueryTab::waits_for_step` decides whether a tab may still get them.
- The chat has one cursor (`AiThread::stops`): answers and queries, those of the answer under way with `live`. A letter on a button or in the footer (`chat_hints`) is a promise: show it only where pressing it works, so not while typing. Rows of the AI never open by themselves, that would take the user out of the chat: `AiTurn::found` feeds a button, and several results are listed to choose from (`show_found`).
- When results may not be sent, answers that were based on them may not either: `build_chat_messages` leaves them out of the history. Values with hidden characters are quoted (`ai_data::cell`), or the model guesses.
- Notes belong to a project (`Note::project`): by `x-bqx-project`, the address of the table, or a first folder named after a known project; else they hold everywhere. `scope` orders the projects of a question, those of its tables before the one that pays. Any other first folder must not hide a note, because other tools group theirs in their own way.
- Notes (`knowledge.rs`) are written only after a yes of the user: they may go to git and to the AI provider, even while results may not be sent. bqx chooses them (`Bundle::pick`), never the AI, and `ROOM` caps them, so more notes must not cost more. No lists of columns in them: the schema goes along anyway. Unknown keys of the frontmatter are kept. OKF is below 1.0 and may change; our own key is `x-bqx-columns`. Tests must set `knowledge_dir` (`Rig::new` does), or they use the real folder.
- `total_cost_usd` of the Claude CLI adds up within one process; `talk.rs` takes the difference. It runs with `CLAUDE_CODE_SAFE_MODE=1` (`CLI_ENV`) and `--strict-mcp-config`, or every question carries the user's `CLAUDE.md`, skills and hooks: 8,965 tokens instead of 885.
- Judge changes to `agent.rs` with `agent_check`. Traps must be in the rows; those that can be seen in the question or the schema are solved without looking. Local models up to 8B solve 0 of 3.
- What is left of a subscription comes from the CLIs' own commands (`claude -p /usage`, `agy usage --json`, `codex app-server`), never from their credentials, and no model is asked. Tests never start them (`fetch_usage`). Antigravity counts Gemini and other models separately, so changing the model makes the numbers stale. A switch is never offered to a provider that is paid by the request.
- macOS and some terminals open their own menu for `Ctrl+Enter` or `Ctrl+Shift+Enter`, and bqx never sees the key. `Ctrl+]` reaches crossterm as `Ctrl+5` in terminals without the kitty protocol.
- On a Mac, Option+letter types a character (`ß` for s, `Í` for Shift+s) unless the terminal is set to send Alt, and the kitty protocol sends Alt+Shift+S as `s` with Shift. A new `Alt` key must answer to all of them: `App::option_key` turns them back (not after Greek text), sorting does it in `keys/grid.rs`. Ghostty and Terminal send Option+→ as `Alt+f`, so on a Mac that can never be a command. `Rig::new` sets `mac` to false.
- AI work is one `App::ai.work` with an id; its messages carry that id. Cancelling aborts the task, which also stops the model. Non-local providers require explicit session confirmation (`App::ai.confirmed_remote`) before sending schemas or prompts.
- **Docs & Skill Freshness Guard**: `cli::tests::docs_and_skill_stay_in_sync_with_cli` verifies that every CLI subcommand appears in `README.md`, `cli_ops::subcommand_help`, and `SKILL.md`, and that `CHANGELOG.md` has an entry for the current `Cargo.toml` version. Keep docs, `SKILL.md`, and `CHANGELOG.md` updated whenever adding commands or bumping versions.
- `bqx update` installs the newest version tag; up to 0.35 it installed the rolling `latest` build of `main`, which each version tag and a nightly run renew. Push to `main` only what builds and passes its tests, with `Cargo.lock`. After a release, run `bqx update` from an older version and look at what it says.
- **Bump the minor version (`0.X.0` → `0.(X+1).0`) in `Cargo.toml` and `Cargo.lock` (and create a `v0.X.0` release tag) ONLY for user-facing code/feature/fix changes** — do **not** bump the version or create a release tag for CI-only or docs-only changes.
- Every BigQuery job (`dry_run`, `start`, `materialize`, `load_file`) carries `labels: { client: "bqx", app: "bqx", app_version: "<version>" }` for job discovery and FinOps attribution.
- CLI commands with several requests overlap them (`check::AT_ONCE`). Nothing runs before all dry runs have answered and `cli_ops::cost_guard` agrees, results keep the order of the file, and as soon as one statement writes they run one at a time.
- Commands and the app share an access token through `google-token.json` in the cache directory (`Client::new`): readable by its owner only, tied to the login file it came from, gone within the hour. What checks a login (`doctor`, the setup after signing in) must not use it, or it would call a dead login valid: `Client::live_check`. Only for `authorized_user`: who the other kinds are also depends on gcloud's settings and on variables.
- `build.rs` puts the commit in `--version`. Commit first, then build and install, or it says "with local changes".
- `jobs.query` always sends a `requestId` and `materialize` attaches a client `jobId`, so retries cannot execute writes twice.
- Storage Read API streams inspect HTTP/2 `grpc-status` trailers via `http_body_util::BodyExt::frame()`, run on `stream_http`. A stream starts at row 0 or not at all: larger offsets are undefined for a new session, so the rest of a half-loaded result comes in REST pages. The answer of a query (a hidden dataset, `_..`) is read in one stream, or its `order by` is lost. Exports of the app and the CLI go through `export::stream`, which waits for its writer before it falls back to pages.
- Arrow does not tell JSON from text, a range from a struct or what a struct holds, so `storage::read_table` takes the fields of the query. A value must read the same whether it came in a stream or a page (`export::write_plain`, `decode::write_json_float`), or two equal results differ. `live_rows` checks every type against BigQuery, free; run it after any change to either decoder. The mock server knows two types only.
- `stream_http` has no read timeout: reqwest counts that from the start of an upload and would end it. `storage::alive` ends silent streams instead.
- `read_only_guard` (`RO` badge in top bar) is enforced across Editor, Dashboards, Widget Studio, Filter `options_sql`, Verify Refactor (which dry-runs both sides before `no_cache = true`), `bqx load`, and `bqx check`.
- `Store::init` enforces `user_version <= SCHEMA_VERSION` and prunes SQLite `cache` rows older than 30 days; `config.toml` writes go through atomic temp-file + `rename`; `Sheet::mark` caps undo depth at 32; `ops::describe` bounds worker threads to `min(cpus, 8)`; and AI CLI providers use async `tokio::process::Command` with `kill_on_drop(true)`.

- A dialog knows a sheet by the position of its columns, and a yes is for one text of the query. `App::let_go` closes both after every message that replaced what they were about. A new dialog like that goes in `dialog_about`.
- Release builds abort on a panic. Never write `x.clamp(a, b)` with sizes of a window: `a > b` panics. Use `.max(a).min(b)`.
- A draft of the AI goes where its statement is now (`AiWork::stmt`, `Editor::statement_or`), else into a new tab. Replace `Editor::body`, not `statement`, which includes the `;`.
- `remote::text` must write a value exactly as the grid shows it, or a filter finds here what it misses in BigQuery. `live_filters` compares every type and operator, free; run it after a change to either side.
- Partial data must say so. `Client::start_rows` reads up to a number of rows, `total` has all of them: anything that adds up or compares looks at both.
- What is lost for good (a file replaced or deleted) goes through `App::sure`: the same key twice. A tab gets its file with `QueryTab::link` and writes it with `App::save_linked`.
- Windows on one workspace overwrite each other's list of tabs; the last one wins. So each sits in its own: `Store::sit` holds a shared lock on a file (`open/`), which ends with the process, and a new window goes where it is alone (`sit_alone`, `App::aside`). Whatever enters, renames or deletes a workspace asks `App::elsewhere` first. A test that opens two apps on one folder has two windows.

## Working on it

```sh
cargo test                                             # about 10 s, offline
cargo test --release perf -- --ignored --nocapture     # timings on 1M rows
cargo test vim_parity -- --ignored --nocapture         # vim mode against the real vim
# Drafts of several models, judged by the rows they return; free. Run nothing else on the GPU.
BQX_PROJECT=.. MODELS=a,b cargo test --release model_check -- --ignored --nocapture
# Questions with traps in made-up rows, with and without a look at them. No bytes billed, but the model is paid.
BQX_PROJECT=.. MODELS=claude/sonnet,ollama/x cargo test --release agent_check -- --ignored --nocapture
BQX_PROJECT=.. cargo test --release live_rows -- --ignored --nocapture   # streams against pages, free
BQX_PROJECT=.. cargo test live_filters -- --ignored --nocapture          # filters and sorts here against BigQuery, free
SEEDS=0..500 cargo test fuzz_app -- --ignored --nocapture                # random use; also fuzz_text. Sandbox it, see fuzz.rs
cargo build --release
scripts/startup.py target/release/bqx                  # time to first frame, set BQX_HOME
PROJECT=.. BQX=target/release/bqx scripts/versus.py    # against Google's bq, free; build nothing meanwhile
```

Look at UI changes, do not only test them. `scripts/shot.py` drives the real binary
in a pseudo terminal and saves PNG and text (needs `pip install pyte pillow`);
`scripts/readme.py` makes the pictures of the README again (`uv run --with pyte --with pillow`);
`scripts/film/make.sh receipt` (or `tabs`) makes a promo video again, in about two minutes. Commit a new
one only when it is worth 10 MB of history. GitHub plays only what was
uploaded to it: `gh pr comment <PR> --attach docs/video/receipt.mp4` gives the address for the README;
`scripts/shots.sh` runs many scenarios at once; `scripts/sheet.py` tiles the images.
Set `BQX_HOME` to a scratch directory so real history and config stay untouched. That
alone does not hide your Google login: both scripts do unless `LOGIN=1`, and
`Client::new` in a test is a mock unless `BQX_PROJECT` is set. Do the same when you
start the binary by hand.

New command: add it to `Action` and `SPECS` (with a leader key), handle it in `App::act`.
A leader key that moves goes in `MOVED`, so that the old one names the new one. Names in the
`Space` menu must fit at 120 columns; what else people may search for goes in `Action::also`.
A key that only works in one pane goes in `PANE_KEYS`, so that the finder has it. Every bug fix
gets a test, in `e2e.rs` when it involves keys or messages.

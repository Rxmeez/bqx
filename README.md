<h1>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/logo/logo-dark.svg">
    <img src="docs/logo/logo-light.svg" alt="bqx" height="96">
  </picture>
</h1>

[![Release](https://img.shields.io/github/v/release/Rxmeez/bqx?style=flat-square&color=58a6ff)](https://github.com/Rxmeez/bqx/releases/latest)
[![CI](https://img.shields.io/github/actions/workflow/status/Rxmeez/bqx/ci.yml?branch=main&style=flat-square&label=CI)](https://github.com/Rxmeez/bqx/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-green?style=flat-square)](LICENSE)
[![Rust](https://img.shields.io/badge/built%20with-Rust-orange?style=flat-square)](https://www.rust-lang.org/)

**A fast BigQuery client for the terminal that shows what a query costs before it runs.**

Write SQL with the price always in view, then filter, chart and compare the results without leaving the keyboard. `bqx` is also a command line tool with JSON output for scripts and AI agents.

[![Watch bqx in 1 minute 44 seconds: one SELECT * costs $312.50, everything shown in the video costs $0.063](docs/video/receipt.png)](https://cdn.jsdelivr.net/gh/Rxmeez/bqx@main/docs/video/receipt.mp4)

<sub>▶ 1:44, with sound. The real app with made-up data.</sub>

![A query with its price, and its results with a heatmap and a column profile](docs/screenshots/workbench.png)

[Install](#install) · [Features](#features) · [Speed](#speed) · [Command line](#command-line) · [Keys](#keys) · [Settings](#settings-and-docs)

---

## Why `bqx`?

| | `bqx` | BigQuery web UI | `bq` |
|---|---|---|---|
| **Cost** | Every edit is dry-run for free; expensive queries ask first | A badge with bytes | A flag you have to remember |
| **Writes** | Only `SELECT` runs without asking | Run at once | Run at once |
| **Results** | Filter, group, chart, profile, compare, copy as SQL | Pages of rows, basic charts | Text or JSON |
| **Export** | CSV, Parquet or JSONL to your disk, of any size | [CSV up to 10 MB](https://docs.cloud.google.com/bigquery/docs/export-file), more through Drive or Cloud Storage | Text or JSON |
| **Refactoring** | Runs old and new SQL and compares rows, cost and time | By hand | By hand |
| **Dashboards** | Small TOML files, open in the terminal | Looker Studio | None |
| **AI** | Claude, Codex, Antigravity, Ollama or an API, or none | Gemini | None |
| **Local files** | Opens `.parquet`, `.csv`, `.tsv` and `.jsonl` | Upload first | Upload first |

---

## Install

**Homebrew** (macOS and Linux)

```sh
brew trust --tap rxmeez/tap
brew install rxmeez/tap/bqx
```

**Binaries** for macOS and Linux, each for ARM and x86-64: [latest release](https://github.com/Rxmeez/bqx/releases/latest). Extract `bqx` and put it on your `PATH`.

**From source**: `cargo install --locked --git https://github.com/Rxmeez/bqx`

### Sign in and start

```sh
gcloud auth application-default login
bqx doctor --live   # checks the login, BigQuery and the Storage Read API, for free
bqx                 # starts the app
```

The first start opens a short setup in three steps: BigQuery and cost limits, AI provider, keys and theme. It finds the AI tools you already have. You can skip it and open it again with `bqx --setup`. No Google login yet? `bqx data.parquet` opens a local file without one.

`bqx` uses your Application Default Credentials, including `quota_project_id`, and the metadata server on GCE, GKE and Cloud Run.

<details>
<summary><strong>What stays on your disk</strong></summary>

`bqx` never copies your Google login. It keeps the short-lived access token made from it for the next start and the next command (`bqx/google-token.json` in your cache directory, readable only by you, valid for less than an hour). It is deleted when the login changes, and you can delete it at any time. There is no telemetry.

</details>

### Update and shell completions

```sh
bqx update          # installs the newest release, SHA-256 verified
bqx update --check  # only looks
bqx update --source # builds main with cargo

bqx completions zsh  > ~/.zfunc/_bqx
bqx completions bash > ~/.local/share/bash-completion/completions/bqx
bqx completions fish > ~/.config/fish/completions/bqx.fish
```

---

## Features

### Know the price before you run

![An unfiltered partition is flagged, and one key adds the filter](docs/screenshots/cost-guard.png)

- **The price is always there.** Each edit is dry-run for free. You see the bytes and the dollars, and the size of each table next to its name.
- **Expensive queries ask first.** The limit is $0.50 unless you change it. A cost that BigQuery cannot tell is shown as unknown, never as $0.
- **Only `SELECT` runs by itself** (`RO` in the top bar). Everything that writes, scripts included, needs your approval, in dashboards and on the command line too.
- **Missing partition filter?** `Alt+P` adds one for the last seven days. `Ctrl+N` suggests cheaper versions of a query, each proven by a dry run.
- **Preview one step of a query**: `Ctrl+]` runs the CTE under the cursor, with the same cost guard.
- **An editor that knows your tables**: completion for tables, columns and pipe syntax (`|>`), a formatter, `@param` fields, a schema sidebar, "did you mean" for typos, and `F` to let AI repair a failed query.
- **Vim or standard keys.** `Ctrl+X Ctrl+E` opens the query in your `$EDITOR`.

### Take results apart

| Chart (`t`), split by a column (`s`) | Compare with the last run (`C`) |
|---|---|
| ![Revenue by day, one line for each country](docs/screenshots/chart.png) | ![Only the rows that changed between two runs](docs/screenshots/compare.png) |
| **Pick values (`I`)** | **Look into JSON and `STRUCT` (`Enter`)** |
| ![A list of values with their counts](docs/screenshots/facet-filter.png) | ![A JSON value as a tree, with the SQL that reads the selected path](docs/screenshots/json-inspector.png) |

- **Filter, sort, group**: `f` filters by an expression or a regular expression, `s` and `S` sort up and down, `Alt+s` and `Alt+S` (`Option` on a Mac) add further columns in the order you pick them, `F` counts values, `A` groups, `D` describes all columns, `+` adds a computed column. `q` goes back one step.
- **Large results stay in BigQuery.** The same keys then write SQL for you, priced before it runs. `Q` turns what you did in the grid into SQL.
- **Column profile (`i`) and heatmap (`H`)**: distribution, percentiles and nulls. Click a bar to filter by it.
- **Copy as (`Y`)** Markdown, a SQL `IN` list, an `UNNEST` CTE, CSV, JSON or TSV. In a JSON value, `c` copies the `JSON_VALUE(...)` that reads it.
- **Verify a refactor (`Space c v`)**: runs the old and the new query side by side and compares rows, cost and time. `Space c q` compares two queries inside BigQuery.
- **Query plan (`p`)** with skew and spills, **script steps (`J`)** and **jobs (`F3`)**.
- **Export (`e`)** to CSV, Parquet or JSONL, or **save to a table (`W`)**. Local files can be uploaded the same way. Values such as `INTERVAL`, `RANGE` and nested JSON come out the same in ten rows or ten million.
- **Tables**: schema, free preview, details, lineage, and a schema comparison down to nested fields (`Space c s`).

### Dashboards in a text file

![A dashboard with three figures, a chart and a table](docs/screenshots/dashboard.png)

- **Figures, lines, bars and tables** in one TOML file that fits into git. `Space D D` opens or creates one; `+` adds a widget with a live preview.
- **Shared filters** for the date and any `@param`. Click a point or a row to filter the other widgets.
- **Described in words** (`Space D a`): AI proposes a plan you can edit, writes a query for each widget and checks them with free dry runs.
- **For reports and alerts**: `M` copies the board as Markdown, and `bqx dashboard snapshot board.toml --check` fails when a figure crosses its limit.

### AI, if you want it

![A chat that made a query 99% cheaper](docs/screenshots/ai-chat.png)

`Ctrl+L` opens a chat that knows your schemas. Every query it writes is dry-run before you see it, and you can apply, compare, verify or revert it.

| Providers and what is left (`Space a p`) | When one is used up |
|---|---|
| ![Providers with what is left of each plan](docs/screenshots/ai-studio.png) | ![An offer to go on with another provider](docs/screenshots/ai-switch.png) |

- **Use what you have**: Claude Code, OpenAI Codex, Google Antigravity, Ollama on your machine, the Anthropic API or any OpenAI-compatible one. Or turn AI off; everything else works without it.
- **What is left of your plan**: the 5-hour, weekly and monthly limits of Claude Code, Codex and Antigravity, and when they reset. When one is used up, `Enter` goes on with the signed-in provider that has most left, else with Ollama. An API that charges by the request is never suggested. The numbers come from the tools' own usage commands: free, and without touching your credentials.
- **What is sent**: your prompt, table names, schemas, `.bqx/context.md`, the notes that fit your question and a few sample values of columns. Never your query results, unless you turn that on (see below). Providers outside of your machine ask for your approval once per session.
- **What it costs**: every answer shows the model, effort, time, tokens and dollars. For Claude these are API prices, also when you have a subscription.
- **Long SQL stays out of the way**: pasted queries fold into a `[[ query1 ]]` chip; hover it to read them.
- **Rules for every question**: `bqx context init` creates `.bqx/context.md` for the few things that always hold. Facts about one table or term belong in a note, see below.

#### Let it look at the data

![The chat finds orders that are in the table twice, step by step](docs/screenshots/ai-data.png)

| It asks before it spends more | Shared by all providers, in the settings |
|---|---|
| ![A question to the user when a query is over the budget](docs/screenshots/ai-budget.png) | ![Reading results, the budget and the knowledge folder in the settings](docs/screenshots/ai-settings.png) |

| Open a query of the AI with its rows, change it, then `Ctrl+N` | It goes on from your version |
|---|---|
| ![A query of the AI above the rows it got, with a filter added by the user](docs/screenshots/ai-step.png) | ![The AI corrects its answer with the rows of that query](docs/screenshots/ai-goes-on.png) |

Off by default. Turn it on with `Data off` above the chat, `Space a r`, in the settings or in the first setup. The AI then sends queries, reads rows and corrects itself before it answers.

- **Looking is free.** It filters, sorts, counts and describes a result inside of bqx instead of asking BigQuery again.
- **It has a budget.** Queries for one question may scan 1 GB, then it asks you. You choose the amount. Each query is dry-run first, and only `SELECT` runs.
- **Work on it together.** Type while it works to correct it. `↑` goes to the answers and their queries, also while it works, and `Enter` opens the one under the cursor in a tab: the query, and below it the rows the AI got. Nothing runs again, also not the next day, because BigQuery keeps results for about 24 hours. Change the query and press `Ctrl+N`: the AI goes on from your version, at once if it is still working. If you have run it, its rows go along and nothing is paid for twice.
- **Files too**: `Ctrl+L` on a local CSV, TSV or Parquet file asks about that file, without a Google login.
- **Use a capable model.** Claude Sonnet and Haiku solved all three of our test questions with traps in the data. Local models of up to 8 billion parameters solved none.

#### It remembers what you agree to

Some things are in no schema: that status `T` marks test orders, that a date is text, how finance defines revenue. When an answer brings up such a fact, the AI proposes a note, and with your yes every later question about that table or term has it.

| It proposes a note, you decide | All notes (`Space a n`) |
|---|---|
| ![A proposed note about a table below an answer](docs/screenshots/ai-notes.png) | ![The list of notes about tables and terms](docs/screenshots/ai-notes-list.png) |

- **Nothing is kept without your yes.** Save a note with `m`, change it first with `e`, skip it with `x`.
- **Hundreds of tables stay cheap.** Each table and each term has a small file of its own, and a question gets only the ones that fit, at most about 1,500 tokens.
- **It is worth it.** With notes, Claude Sonnet and Haiku solved all three of our test questions without seeing any rows, for about a quarter of the tokens or less. From the schema alone they solved two and one.
- **Each project has its own folder.** The same table or term can mean something else in another project, and a question gets the notes of the projects it is about. What holds everywhere goes into `metrics/` at the top.
- **They are your files.** Markdown in the [Open Knowledge Format](https://github.com/open-knowledge-format/open-knowledge-format), which other tools can read and write too. The **Knowledge folder** in the settings says where: `~/.config/bqx/knowledge`, or one that your team keeps in git.
- **Old notes are caught.** When a note mentions a column that the table no longer has, bqx says so.
- **Write your own**: `Space a n` lists all notes, opens one in `$EDITOR` and starts one about a table of your query. `bqx context shop.orders` prints it for scripts and other agents.

```
~/.config/bqx/knowledge
├── index.md
├── acme-europe/
│   ├── tables/shop/orders.md      `status` = 'T' marks test orders. Leave them out.
│   └── metrics/net-revenue.md     Sum of `amount` without refunded orders.
├── acme-america/
│   ├── tables/shop/orders.md      Loaded once a day at 6:00 UTC.
│   └── metrics/net-revenue.md     Without refunds and sales tax.
└── metrics/fiscal-year.md         Starts in April. Holds in every project.
```

### Find anything, in any light

| Everything in one search (`Ctrl+K`) | Follows your terminal: dark or light |
|---|---|
| ![Search over commands, tables, columns, files and history](docs/screenshots/palette.png) | ![The light theme](docs/screenshots/daylight.png) |

- **`Ctrl+K`** searches commands, `@` tables, `.` columns, `/` saved files and `#` past queries. **`Space`** shows every command one key at a time.
- **Workspaces (`Space t w`)** keep tabs, dashboards and the project of each piece of work apart. A second window gets one of its own.
- **Mouse and keyboard** both reach everything. `Alt+Z` fills the screen with one pane; `Alt+M` gives the mouse back to the terminal for selecting text.
- **Six themes**: `midnight`, `mocha`, `tokyo`, `ember`, `forest` and `daylight`; `auto` picks a dark or a light one.

---

## Speed

The same tasks with Google's `bq` command and with `bqx`:

| | `bq` | `bqx` | |
|---|---|---|---|
| List the tables of a dataset | 1.1 s | **0.2 s** | 4× faster |
| Show the schema of a table | 1.1 s | **0.4 s** | 3× faster |
| Preview 20 rows | 1.4 s | **0.3 s** | 4× faster |
| Price a query | 1.3 s | **0.5 s** | 2.5× faster |
| Price 12 queries | 14.8 s | **1.0 s** | 15× faster |
| Run a small query | 1.7 s | **0.8 s** | 2× faster |
| Save 1 million rows as CSV | 69.7 s | **6.7 s** | 10× faster |

Medians of 3 to 7 runs that took turns, on an Apple M3 Pro against BigQuery itself, with `bq` 2.1.43 and `bqx` 0.42. `bq` priced the 12 queries one after the other, `bqx check` does so at once. Measure it on your machine, for free: `PROJECT=my-project scripts/versus.py`.

**And the web UI?** It has no command to time, but these are the waits that `bqx` saves you:

| | BigQuery web UI | `bqx` |
|---|---|---|
| **Get a large result as a file** | [Up to 10 MB](https://docs.cloud.google.com/bigquery/docs/export-file) as CSV on your disk, up to 1 GB through Google Drive | Straight to your disk, of any size: 1 million rows in 7 seconds |
| **Sort a result** | [A menu on each column](https://docs.cloud.google.com/bigquery/docs/running-queries), which shows the bytes if sorting has to process any | One key: 1 million loaded rows in about 10 ms, for free |

---

## Command line

All commands take `--json`, both `project.dataset.table` and `project:dataset.table`, and flags in any place. BigQuery jobs carry the label `client: bqx`, so you can find them again.

```sh
# Check the login, BigQuery, the Storage Read API, AI providers and the skill (free)
bqx doctor [--live] [--json]

# Look around (no table is scanned)
bqx context [init | <table or term>] [--json]       # rules and notes, or the notes about one thing
bqx ls [project | project.dataset] [--jobs] [--json]
bqx search "orders" [--project my-proj] [--json]    # fuzzy search cached tables & columns
bqx schema proj.ds.orders --sample 5 --json         # full schema + free preview rows
bqx schema-diff prod.ds.orders stg.ds.orders --fail-on-diff --json  # recursive STRUCT diff ($0)
bqx head   proj.ds.orders -n 20 --json              # free tabledata.list preview
bqx show   proj.ds.orders --ddl                     # print view SQL (or --job <id>)
bqx profile proj.ds.orders --sample 500 --json      # nulls, distinct, min/max, top values
bqx lineage proj.ds.orders --days 14 --json         # upstream tables, downstream views, top queries

# Price a query and look for missing partition filters (free)
bqx dry-run -e "SELECT * FROM proj.ds.orders" --audit --max-usd 0.25 --json

# Run queries, comparisons, checks and uploads, all with a limit on the cost
bqx query -e "SELECT ..." --max-usd 0.25 --limit 100 --profile --json
bqx query -e "SELECT ..." --format=parquet -o out.parquet --max-usd 0.50  # auto Arrow Storage Read API
bqx query -e "SELECT ..." --no-cache --dest proj.ds.out --replace --max-usd 0.50 --json
bqx diff old.sql new.sql --by day,status --max-usd 0.50 --fail-on-diff --json
bqx check init checks.toml && bqx check checks.toml --max-usd 0.25 --json  # data quality & freshness CI
bqx spend --days 7 --by shape --json                # spend grouped by query shape / user / table
bqx load data.parquet proj.ds.staging --replace --allow-write  # multipart (<=4 MB) or streaming resumable (>4 MB)
bqx cancel <job_id> | bqx wait <job_id>

# Dashboards, and the skill that teaches AI agents to use bqx
bqx dashboard validate board.toml --max-usd 0.50 --json
bqx dashboard snapshot board.toml --check           # run widgets, output Markdown, exit non-zero on alerts
bqx dashboard open board.toml                       # open straight in the TUI
bqx skill install --target=all                      # install SKILL.md for Claude, Codex, Antigravity & ~/.agents
bqx skill install --target=workspace                # or install into ./.agents/skills/bqx/SKILL.md for your repo
```

Run `bqx <subcommand> --help` for all flags.

---

## Keys

`Space` or `F1` shows them inside of the app. The ones worth knowing first:

<details>
<summary><strong>Show the keys</strong></summary>

| Context | Shortcut | Action |
|---|---|---|
| **Global** | `Ctrl+K` / `:` | Command palette (commands, `@tables`, `.cols`, `/queries`, `#history`) |
| **Global** | `Space` | Leader menu (all actions discoverable one key at a time) |
| **Global** | `Ctrl+O` / `Ctrl+R` | Jump to a table / search past queries |
| **Global** | `Ctrl+N` | Take the suggested next step |
| **Global** | `Space t w` | Named Workspaces / Tab Groups switcher |
| **Global** | `Space D D` | Open or create Mini-Dashboard |
| **Global** | `Space a p` | AI provider, model, sign-in and what is left of your plan |
| **Global** | `Space a r` | Let the AI read query results (on / off) |
| **Global** | `Space a n` | Notes about tables and terms: open one or write one |
| **Global** | `Space D a` | AI Mini-Dashboard Builder |
| **Global** | `Space ,` | Live Settings |
| **Global** | `Alt+Z` (Mac: `Option`) / `z` | Toggle fullscreen on Editor or Results (`Esc` exits) |
| **Global** | `Alt+M` | Toggle `Mouse: App` ↔ `Mouse: Select` (native terminal copy) |
| **Editor** | `Ctrl+Enter` | Run statement under cursor |
| **Editor** | `Ctrl+]` | Run CTE under cursor (`LIMIT 1000`, cost-guarded) |
| **Editor** | `Ctrl+L` | Ask AI (with `[[ query1 ]]` paste chips & hover preview) |
| **AI chat** | `Enter` / `Esc` | Send, also while it works / stop the AI |
| **AI chat** | `↑` / `↓` | From the empty prompt to the answers and queries / back to it |
| **AI chat** | `o` / `s` | Open the rows behind an answer, or choose from several queries / show its steps |
| **AI chat** | `Ctrl+N` / `Space a g` | In a step you changed: the AI goes on from it |
| **AI chat** | `m` / `e` / `x` | Save, edit or skip a note the AI proposes |
| **Editor** | `Alt+P` | Insert 7-day partition filter |
| **Editor** | `Ctrl+X Ctrl+E` | Edit query in `$EDITOR` |
| **Results** | `f` / `I` | Filter expression / Checkbox Facet Filter |
| **Results** | `s` / `S` | Sort by this column, ascending / descending (again: off) |
| **Results** | `Alt+s` / `Alt+S` (Mac: `Option`) | Add this column to the sort (again: take it out) |
| **Results** | `u` / `q` | Undo the last filter or sort / leave a count, chart or other view |
| **Results** | `Enter` | JSON / `STRUCT` Path Extractor (`c` copies BigQuery SQL) |
| **Results** | `Y` | Copy results as Markdown / SQL `IN` / `UNNEST` CTE / CSV / JSON / TSV |
| **Results** | `C` / `Space c v` | Compare with the last run / verify a refactor |
| **Results** | `t` / `i` / `p` / `J` | Chart / Column profile / Query plan / Script child jobs |
| **Results** | `e` / `W` | Export (CSV/Parquet/JSONL) / Save to BigQuery table |

</details>

---

## Settings and docs

- **Settings**: `Space ,` inside of the app, or `~/.config/bqx/config.toml`. Changes apply at once and your comments stay. `bqx --config` writes a file with every setting explained.
- **[Architecture](ARCHITECTURE.md)**: how the parts fit together.
- **[Changelog](CHANGELOG.md)**: every release.
- **[License](LICENSE)**: MIT.

# bqx

A fast BigQuery client for the terminal. Write queries with the cost always in
view, find any query you have run, and slice results without leaving the keyboard.

## Install

On a Mac you need four things once. Skip what you have.

```sh
xcode-select --install                                            # C compiler and git
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh    # Rust; open a new terminal afterwards
brew install gh && brew install --cask gcloud-cli                 # GitHub and Google Cloud, with https://brew.sh
gh auth login && gh auth setup-git                                # this repository is private
```

Then sign in to Google Cloud, install and start:

```sh
gcloud auth application-default login
CARGO_NET_GIT_FETCH_WITH_CLI=true cargo install --locked --git https://github.com/Rxmeez/bqx
bqx
```

The first build takes a few minutes. bqx ends up in `~/.cargo/bin`. If it is not found, open a new
terminal, or add that directory to your `PATH`.

Settings, open tabs and saved queries stay on each machine. To take your settings along, copy
`~/.config/bqx/config.toml`. Your recent queries come back by themselves, as bqx reads them from
BigQuery's job history.

### Update & Pre-built Releases

```sh
bqx update
```

`bqx update` checks GitHub Releases for a SHA-256 verified binary matching your platform first (taking
a couple of seconds), and falls back to building the latest commit of `main` with `cargo` (or pass
`bqx update --source` to force a source build). When a release is published via the Homebrew tap:

```sh
brew install Rxmeez/tap/bqx
```

From a clone, `git pull && cargo install --locked --path .` does the same.

### Options & Headless CLI / Pipe Mode

`bqx --project=my-project` (or `-p my-project`) opens in that Google Cloud project: at a tab you have
there, or a new one. Tabs of other projects stay as they are. `bqx data.parquet` opens a local CSV, TSV
or Parquet file in the same grid (Parquet files load directly through Arrow `RecordBatch`es).

Run queries non-interactively with the same ADC credentials and cost guard:

```sh
bqx -e "SELECT 1 AS n" --format=jsonl
cat query.sql | bqx -p my-project --format=csv > out.csv
bqx -e "SELECT * FROM shop.orders" --dry-run
bqx -e "SELECT * FROM shop.orders" --param=day:DATE=2026-01-01 -o out.parquet --yes --storage-api
```

### AI (Ollama or OpenAI-compatible)

For local AI features, run [Ollama](https://ollama.com) (default, zero config):

```sh
ollama pull qwen2.5-coder:1.5b   # ghost text
ollama pull qwen2.5-coder:7b     # ask, fix, explain
```

You can also point `ai.provider = "openai"` and `ai.url` (plus `ai.api_key_env`, e.g. `OPENAI_API_KEY`)
at any OpenAI-compatible server (llama.cpp server, LM Studio, vLLM, or a hosted API). Non-local endpoints
always ask for explicit confirmation before sending SQL or schemas. Everything else works without AI.

## Finding your way

Three things are enough to start:

- `Ctrl+K` (or `Ctrl+Shift+P`, or `:`) opens one box that finds everything: commands,
  tables, columns, saved `.sql` files (`/`), projects, tabs and past queries. `>`, `@`, `.`, `/` and `#` narrow it down.
- `Space`, outside text entry, shows a menu of every command, one key at a time.
- Right-click anything to see what it can do. Tabs, dividers, columns, scrollbars,
  filters and the hints at the bottom all respond to the mouse.

Editing is vim: motions, operators, text objects, block selection (`Ctrl+V`), `.`, marks, macros, `:42`, `:%s/a/b`.
New tabs start in insert mode, so you can also just type. `Space u v` turns vim off.

| Key | Does |
|---|---|
| `Ctrl+Enter` / `F5` | run the statement under the cursor, or the selection |
| `Ctrl+N` | take the suggested next step, shown under the query; bqx learns locally which ones you use |
| `Ctrl+R` | search past queries, including those run in the web UI |
| `Tab` in normal mode | hop between the values in a query, then `ciw` or `ci'` |
| `Ctrl+O` / `Ctrl+P` | jump to a table / switch project |
| `Ctrl+E` | explore projects, datasets and tables over the page; `/` filters, `Esc` closes, `Ctrl+B` pins it as a sidebar |
| `Space b` | all tables as a sheet: size, age, how often you use them |
| `K` / `gd` | peek at / open the table under the cursor |
| `gx` | open the job, query or table in the Google Cloud console |
| `gt` `gT` / `Ctrl+W hjkl` | switch tab / move between panes |
| `F3` | job history, yours or everyone's (`m`); `b` adds the jobs bqx runs itself |
| `Ctrl+L` | describe a query or a change in plain words |

In results: `s`/`S` sort, `f` filter, `=`/`-` keep or drop a value, `F` frequency,
`A` group, `D` describe, `t` chart, `i` column profile, `P` pin, `V` select rows, `C` compare with the last run, `Enter` inspect
or drill in, `q` undoes the last step, `p` query plan, `J` script child statements, `W` save results to a BigQuery table, `e` export to CSV, Parquet or JSON lines.

Saved SQL files in `queries_dir` (`~/.config/bqx/queries` by default, great for a git repo) are searchable via `Ctrl+K` (`/`) or `Space f q`; `Space q S` saves a query to disk, and `Space q x` (or `Ctrl+X Ctrl+E` in normal mode) edits it in `$EDITOR`. Enabling `storage_read_api` streams large exports as Arrow batches via the BigQuery Storage Read API. See [ARCHITECTURE.md](ARCHITECTURE.md) for the codebase layout.

Wide windows show the columns of the tables in your query beside it: click one to
insert it, `Space u s` hides them. Long lines wrap; `gj` and `gk` move by screen row.

## Cheaper queries

The cost of a query is under it as you type. When there is a way to scan less, it is there too:
`Only the last 30 days of orders  12.0 GB → 400 MB`, and `Ctrl+N` applies it. Every idea has been
tried with a free dry run, so the saving is real. A click on the cost, or `Space q $`, lists all
of them:

- only the newest partitions or daily tables, also behind a view;
- leaving out the columns that make up most of the table;
- the free preview, for a plain look at a table.

These change what the query returns, so nothing is applied unasked. The question before an
expensive query shows the best idea as well: `c` opens the list.

## Charts

`t` in a result draws it: a line over time, or bars by category. The cursor and the pinned columns
decide what is drawn; without them it is the first date and the first number. The pointer or `h`
and `l` read the values.

| Key | Does |
|---|---|
| `m` / `a` | next measure / sum, average, lowest, highest |
| `x` / `s` | another column along the axis / split into colours |
| `<` / `>` | finer / coarser time, from minutes to years |
| `t` / `v` | line or bars / the numbers as a table |
| `Enter` / `q` | the rows behind a point / back |

Averages and rates are averaged rather than added up. A first or last period that the data only
partly covers is faint. Rows that are not all loaded are added up in BigQuery, after showing the price.

## What changed?

Run a query, edit it, run it again and press `C`. Rows are lined up by the columns that
name them, and only what was added, removed or changed is shown.

- `C` again switches between before and after in place: same row, same column, so the
  values change under your eyes. A click on `Before` or `After` does the same.
- `n` and `N` go to the next and previous change; the heading shows `75 → 81 (+6, +8.0%)`.
- `d` brings back the equal rows, `v` shows a row with both sides, `Enter` both values in full.
- `+3 −1 ~17` are the added, removed and changed rows; click one to see only those.
- `Space d V` compares with an older run, or with a result, table preview or file in another tab.

The heading says what rows are matched by. To choose yourself, pin the key columns with `P`
before pressing `C`. Decimals (FLOAT64) that differ only after the ninth digit count as equal,
because BigQuery's own sums do. It costs nothing: up to 300,000 rows are loaded for free, and
of larger results the loaded part is compared, with a warning. Earlier results are kept until
you close the tab: at most eight, and about 100 MB.

### Two queries, joined on their dimensions

`Space d j` compares the query under the cursor with another one: an earlier run, a query in
another tab, or one from your history. BigQuery does the work, so the size does not matter.

Every dimension (text, dates, ids, flags) becomes part of the key, and numbers are summed and
compared. A dialog shows what each column is used for and what the comparison costs; `Space`
changes a column, `e` opens the SQL instead of running it. The times rows were loaded
(`updated_at`, `loaded_at`) are left out at first, because they would make every row look new.

The answer opens in a tab of its own with the same keys as above: `C` switches sides, `n` goes to
the next change. Nulls match nulls. When the dimensions do not name a row uniquely, a
`row_count` column appears, and rows with a different count are changed. The first 100,000
differences are listed; the counts in the heading cover all of them.

## Mini-dashboards

`Space D` (or `Ctrl+K`) opens, creates or deletes disposable mini-dashboards stored as plain TOML files
in `dashboards_dir` (`~/.config/bqx/dashboards`). Pin any query or chart with `Space d P`, or press `+`
inside a dashboard to open the **Widget Studio**: pick `Tile` (hero KPI + delta + sparkline), `Line`,
`Bar` or `Table`, choose `X`, single or multiple `Y` columns (wide multi-series) or a `Series split`
column (long multi-series), and preview the rendered widget live before saving.

Shared filters (a built-in date range injecting `@start_date`, `@end_date`, `@start_ts`, `@end_ts`,
`@days`, plus custom `@param` filters with static, auto-harvested or SQL-backed dropdowns) re-dry-run
all widgets for free and wait for you to click `↻ Refresh` (`r`) — respecting the cost guard before
spending anything. The layout reflows automatically across narrow splits and ultrawide terminals.

## Results of any size

Large results are never downloaded in full. Filters, sorts, counts and groups on rows
that are not all here run in BigQuery against the stored result, after showing what
that scans and costs. You can also keep to the loaded rows for free, or press `e` to
edit the step as a query. Hidden columns are not read.

## Cost

Every edit triggers a free dry run. Queries estimated above $0.50 ask first, and so
does work BigQuery cannot price ahead, such as `execute immediate` (shown as `$ ?`).
Change the amount with `confirm_above_usd`, or set a hard limit with `max_gb_billed`. Table
previews, schemas, table sizes and job history use free APIs. Estimates use the on-demand price
in `usd_per_tib`.

## Configuration

`Space ,` opens the settings: theme, vim keys, mouse, cost limits, models and the rest. Changes
apply at once and are written to `~/.config/bqx/config.toml`, next to your own comments. Editing
that file works too: bqx follows it while it runs. A mistake in it is reported and changes nothing.
While a query runs you see its stages at work, the rows going through each of them, and how long
it usually takes. Short fades point at what changed: the price, new rows, differing cells, copied text. Any key ends
them, and the setting "Animations" turns them off.
A query that takes 10 seconds or longer sends a desktop notification when it ends while you are in
another window: rows, cost and time, or the error. "Notify after seconds" changes or stops that.
`bqx --config` writes the file with every default and what it does. `bqx --version` names the
commit it was built from.
History and open tabs live in `~/.local/share/bqx`. Search covers the
latest 100,000 queries and every starred one.

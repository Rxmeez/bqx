# bqx

A fast BigQuery client for the terminal. Write queries with the cost always in
view, find any query you have run, and slice results without leaving the keyboard.

## Install

```sh
gcloud auth application-default login
cargo install --path .
bqx
```

`bqx -p my-project` starts in a project. `bqx data.parquet` opens a local CSV, TSV
or Parquet file in the same grid. For AI features, run [Ollama](https://ollama.com):

```sh
ollama pull qwen2.5-coder:1.5b   # ghost text
ollama pull qwen2.5-coder:7b     # ask, fix, explain
```

Everything else works without it. Queries and schemas are never sent to a hosted model.

## Keys

| Key | Does |
|---|---|
| `Ctrl+Enter` / `F5` | run the statement under the cursor, or the selection |
| `Ctrl+R` | search past queries, including those run in the web UI |
| `Ctrl+P` | switch project |
| `Ctrl+O` | jump to a table |
| `Ctrl+K` | every command |
| `Ctrl+T` / `Ctrl+W` / `Ctrl+G` | new, close, switch tab |
| `F3` | job history, yours or everyone's (`m`) |
| `Ctrl+L` | describe a query or a change in plain words |
| `Tab` / `→` | accept a completion / ghost text |
| `F8` / `F9` / `F4` | format, expand `*`, open the table under the cursor |
| `Esc` | move to the results |
| `F1` | all shortcuts |

In results: `s`/`S` sort, `f` filter, `=`/`-` keep or drop a value, `F` frequency,
`A` group, `D` describe, `i` column profile, `P` pin, `Enter` inspect or drill in,
`q` back, `p` query plan, `e` export to CSV, Parquet or JSON lines.

## Cost

Every edit triggers a free dry run. Queries estimated above $0.50 ask first; change
that with `confirm_above_usd`, or set a hard limit with `max_gb_billed`. Table
previews, schemas and job history use free APIs. Estimates use the on-demand price
in `usd_per_tib`.

## Configuration

`bqx --config` writes `~/.config/bqx/config.toml` with all defaults: themes
(midnight, mocha, tokyo, ember, forest, daylight), vim mode, extra projects, models.
History and open tabs live in `~/.local/share/bqx`.

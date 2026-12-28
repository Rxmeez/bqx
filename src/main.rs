//! bqx: a BigQuery terminal client.
mod ai;
mod app;
mod bq;
mod catalog;
mod cli;
mod cli_ops;
mod config;
mod context;
mod dashboard;
mod editor;
mod export;
mod grid;
mod notify;
mod queries;
mod sql;
mod store;
mod ui;
mod update;
mod util;
mod values;

use anyhow::Result;
use app::{App, Msg};
use ratatui::crossterm::{event, execute, terminal};
use std::io::{IsTerminal, Read, Write, stdout};
use std::sync::mpsc;
use std::time::Instant;

#[global_allocator]
static ALLOC: mimalloc::MiMalloc = mimalloc::MiMalloc;

const USAGE: &str = "bqx: a BigQuery terminal client & agent-first CLI

Usage: bqx [options] [file.csv|file.tsv|file.parquet|file.sql|board.toml]
       bqx query   -e \"SELECT ...\" [--dest=p.d.t --replace|--append] [--no-cache] [--max-usd=0.25] [--limit=100] [--profile] [--json]
       bqx dry-run -e \"SELECT ...\" [--audit] [--max-usd=0.25] [--json]
       bqx diff    <a.sql|tableA> <b.sql|tableB> [--by=col1,col2] [--max-usd=0.50] [--fail-on-diff] [--sql-only] [--json]
       bqx ls      [project | project.dataset] [--jobs [--all] [--status=running|failed]] [--json]
       bqx head    <table> [-n 20] [--start-row=0] [--format=csv|tsv|jsonl|json] [--json]
       bqx show    <table | dataset | --job <id>> [--ddl] [--json]
       bqx schema  <table> [--sample=5] [--json]
       bqx search  <term> [--project=<id>] [--limit=20] [--json]
       bqx profile <table> [--sample=500] [--json]
       bqx spend   [--days=7] [--by=shape|user|table] [--all] [--json]
       bqx load    <local.parquet|csv|tsv|jsonl> <table> [--replace|--append] [--skip-rows=1] [--json]
       bqx cancel  <job_id> | wait <job_id>
       bqx dashboard validate <board.toml> [--json] | list [--json] | open <board.toml>
       bqx context [init] [--json]
       bqx skill   [install [--target=claude|codex|agents|--dir=<path>]]
       bqx update  [--check|--source]

  -p, --project=<id>       Google Cloud billing project
  -e, --exec=<sql>         run SQL headlessly (use '-' to read stdin)
      --format=<fmt>       headless output: csv (default), tsv, jsonl, json, parquet
  -o, --output=<path>      write headless output to a file
      --dry-run            print estimated bytes/cost and exit without running
      --audit              flag unfiltered partitions, SELECT *, and scan risks on dry-run
      --dest=<table>       materialize query output into a BigQuery table
      --replace / --append destination write mode (default: create new / WRITE_EMPTY)
      --no-cache           disable BigQuery's 24h query result cache
      --json               structured machine-readable JSON output
      --max-usd=<n>        hard cost limit in USD (blocks expensive runs)
      --limit=<n>          cap returned rows in headless mode
      --profile            compute column statistics (nulls, distinct, min/max, top values)
  -y, --yes                allow headless runs above confirm_above_usd
      --max-gb=<n>         override maximumBytesBilled (GB) for this run
      --location=<loc>     override job location (e.g. US, EU)
      --param=<k[:T]=v>    named query parameter (repeatable)
      --storage-api        use BigQuery Storage Read API Arrow stream
      --config             write a default config file and print its path
  -h, --help               show this help
  -V, --version            show the version and the commit it was built from

Both project.dataset.table and project:dataset.table syntax are supported.
Credentials come from: gcloud auth application-default login
Press F1 inside the app for keyboard shortcuts.";

enum SubCmd {
    None,
    Query,
    DryRun,
    Diff { a: String, b: String },
    Ls(Option<String>),
    Head(String),
    Show(String),
    Cancel(String),
    Wait(String),
    Spend,
    Load { file: std::path::PathBuf, dest: String },
    Context { init: bool },
    Schema(String),
    Search(String),
    Profile(String),
    DashValidate(std::path::PathBuf),
    DashList,
    DashOpen(std::path::PathBuf),
    Skill { install: bool, target: Option<String>, dir: Option<std::path::PathBuf> },
}

struct Args {
    cmd: SubCmd,
    project: Option<String>,
    file: Option<std::path::PathBuf>,
    exec: Option<String>,
    format: Option<cli::OutFormat>,
    output: Option<std::path::PathBuf>,
    dry_run: bool,
    audit: bool,
    yes: bool,
    json: bool,
    profile: bool,
    max_gb: Option<f64>,
    max_usd: Option<f64>,
    limit: Option<u64>,
    sample: Option<u64>,
    location: Option<String>,
    params: Vec<bq::types::Param>,
    storage_api: bool,
    dest: Option<String>,
    write_disp: bq::client::WriteDisposition,
    no_cache: bool,
    by: Vec<String>,
    sql_only: bool,
    fail_on_diff: bool,
    jobs: bool,
    all_users: bool,
    status: Option<String>,
    start_row: u64,
    is_job: bool,
    ddl: bool,
    days: u64,
    skip_rows: Option<u32>,
}

fn args(mut it: impl Iterator<Item = String>) -> Result<Option<Args>> {
    let mut a = Args {
        cmd: SubCmd::None,
        project: None,
        file: None,
        exec: None,
        format: None,
        output: None,
        dry_run: false,
        audit: false,
        yes: false,
        json: false,
        profile: false,
        max_gb: None,
        max_usd: None,
        limit: None,
        sample: None,
        location: None,
        params: vec![],
        storage_api: false,
        dest: None,
        write_disp: bq::client::WriteDisposition::Empty,
        no_cache: false,
        by: vec![],
        sql_only: false,
        fail_on_diff: false,
        jobs: false,
        all_users: false,
        status: None,
        start_row: 0,
        is_job: false,
        ddl: false,
        days: 7,
        skip_rows: None,
    };
    let val = |flag: &str, v: Option<&str>| {
        v.map(str::trim)
            .filter(|v| !v.is_empty() && !v.starts_with('-'))
            .map(String::from)
            .ok_or_else(|| anyhow::anyhow!("{flag} needs a value"))
    };
    let mut first = true;
    while let Some(s) = it.next() {
        if first {
            first = false;
            match s.as_str() {
                "update" => {
                    let flags: Vec<String> = it.collect();
                    let source = flags.iter().any(|x| x == "--source");
                    let check = flags.iter().any(|x| x == "--check");
                    update::run(source, check)?;
                    return Ok(None);
                }
                "query" => {
                    a.cmd = SubCmd::Query;
                    continue;
                }
                "dry-run" => {
                    a.cmd = SubCmd::DryRun;
                    a.dry_run = true;
                    continue;
                }
                "diff" => {
                    let left = it.next().ok_or_else(|| anyhow::anyhow!("Usage: bqx diff <a.sql|tableA> <b.sql|tableB> [options]"))?;
                    let right = it.next().ok_or_else(|| anyhow::anyhow!("Usage: bqx diff <a.sql|tableA> <b.sql|tableB> [options]"))?;
                    a.cmd = SubCmd::Diff { a: left, b: right };
                    continue;
                }
                "ls" => {
                    a.cmd = SubCmd::Ls(None);
                    continue;
                }
                "head" => {
                    let tbl = it.next().ok_or_else(|| anyhow::anyhow!("bqx head needs <table> (e.g. project.dataset.table)"))?;
                    a.cmd = SubCmd::Head(tbl);
                    continue;
                }
                "show" => {
                    a.cmd = SubCmd::Show(String::new());
                    continue;
                }
                "cancel" => {
                    let j = it.next().ok_or_else(|| anyhow::anyhow!("bqx cancel needs <job_id>"))?;
                    a.cmd = SubCmd::Cancel(j);
                    continue;
                }
                "wait" => {
                    let j = it.next().ok_or_else(|| anyhow::anyhow!("bqx wait needs <job_id>"))?;
                    a.cmd = SubCmd::Wait(j);
                    continue;
                }
                "spend" => {
                    a.cmd = SubCmd::Spend;
                    continue;
                }
                "load" => {
                    let file = it.next().ok_or_else(|| anyhow::anyhow!("Usage: bqx load <local.parquet|csv|jsonl> <table> [--replace|--append]"))?;
                    let dest = it.next().ok_or_else(|| anyhow::anyhow!("Usage: bqx load <local.parquet|csv|jsonl> <table> [--replace|--append]"))?;
                    a.cmd = SubCmd::Load { file: file.into(), dest };
                    continue;
                }
                "context" => {
                    a.cmd = SubCmd::Context { init: false };
                    continue;
                }
                "schema" => {
                    let tbl = it.next().ok_or_else(|| anyhow::anyhow!("bqx schema needs <table> (e.g. project.dataset.table)"))?;
                    a.cmd = SubCmd::Schema(tbl);
                    continue;
                }
                "search" => {
                    let term = it.next().ok_or_else(|| anyhow::anyhow!("bqx search needs a search term"))?;
                    a.cmd = SubCmd::Search(term);
                    continue;
                }
                "profile" => {
                    let tbl = it.next().ok_or_else(|| anyhow::anyhow!("bqx profile needs <table> (e.g. project.dataset.table)"))?;
                    a.cmd = SubCmd::Profile(tbl);
                    continue;
                }
                "dashboard" => {
                    let sub = it.next().ok_or_else(|| anyhow::anyhow!("Usage: bqx dashboard <validate|list|open> [path.toml]"))?;
                    match sub.as_str() {
                        "validate" => {
                            let p = it.next().ok_or_else(|| anyhow::anyhow!("bqx dashboard validate needs <path.toml>"))?;
                            a.cmd = SubCmd::DashValidate(p.into());
                        }
                        "list" => a.cmd = SubCmd::DashList,
                        "open" => {
                            let p = it.next().ok_or_else(|| anyhow::anyhow!("bqx dashboard open needs <path.toml>"))?;
                            a.cmd = SubCmd::DashOpen(p.into());
                        }
                        other => anyhow::bail!("Unknown dashboard subcommand '{other}'. Use validate, list, or open"),
                    }
                    continue;
                }
                "skill" => {
                    let mut install = false;
                    let mut target = None;
                    let mut dir = None;
                    while let Some(arg) = it.next() {
                        match arg.as_str() {
                            "install" => install = true,
                            "--target" => target = Some(val("--target", it.next().as_deref())?),
                            s if s.starts_with("--target=") => target = Some(val("--target", s.split_once('=').map(|x| x.1))?),
                            "--dir" => dir = Some(val("--dir", it.next().as_deref())?.into()),
                            s if s.starts_with("--dir=") => dir = Some(val("--dir", s.split_once('=').map(|x| x.1))?.into()),
                            "-h" | "--help" => {
                                println!("Usage: bqx skill [install [--target=claude|codex|agents|--dir=<path>]]");
                                return Ok(None);
                            }
                            other => anyhow::bail!("Unknown skill argument '{other}'"),
                        }
                    }
                    a.cmd = SubCmd::Skill { install, target, dir };
                    return Ok(Some(a));
                }
                _ => {}
            }
        }
        match s.as_str() {
            "-h" | "--help" => {
                println!("{USAGE}");
                return Ok(None);
            }
            "-V" | "--version" => {
                println!("bqx {}", env!("BQX_VERSION"));
                return Ok(None);
            }
            "--config" => {
                println!("{}", config::Config::write_default()?.display());
                return Ok(None);
            }
            "-p" | "--project" => a.project = Some(val("--project", it.next().as_deref())?),
            s if s.starts_with("--project=") || s.starts_with("-p=") => a.project = Some(val("--project", s.split_once('=').map(|x| x.1))?),
            "-e" | "--exec" => a.exec = Some(it.next().ok_or_else(|| anyhow::anyhow!("--exec needs SQL (or '-' for stdin)"))?),
            s if s.starts_with("--exec=") || s.starts_with("-e=") => a.exec = Some(s.split_once('=').map(|x| x.1.to_string()).unwrap_or_default()),
            "--format" => a.format = Some(cli::OutFormat::parse(&val("--format", it.next().as_deref())?)?),
            s if s.starts_with("--format=") => a.format = Some(cli::OutFormat::parse(s.split_once('=').map_or("", |x| x.1))?),
            "-o" | "--output" => a.output = Some(val("--output", it.next().as_deref())?.into()),
            s if s.starts_with("--output=") || s.starts_with("-o=") => a.output = Some(val("--output", s.split_once('=').map(|x| x.1))?.into()),
            "--dry-run" => a.dry_run = true,
            "--audit" => a.audit = true,
            "-y" | "--yes" => a.yes = true,
            "--json" => a.json = true,
            "--profile" => a.profile = true,
            "--storage-api" => a.storage_api = true,
            "--no-cache" => a.no_cache = true,
            "--replace" => a.write_disp = bq::client::WriteDisposition::Truncate,
            "--append" => a.write_disp = bq::client::WriteDisposition::Append,
            "--create" => a.write_disp = bq::client::WriteDisposition::Empty,
            "--dest" => a.dest = Some(val("--dest", it.next().as_deref())?),
            s if s.starts_with("--dest=") => a.dest = Some(val("--dest", s.split_once('=').map(|x| x.1))?),
            "--by" => {
                let raw = val("--by", it.next().as_deref())?;
                a.by.extend(raw.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()));
            }
            s if s.starts_with("--by=") => {
                let raw = val("--by", s.split_once('=').map(|x| x.1))?;
                a.by.extend(raw.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()));
            }
            "--sql-only" => a.sql_only = true,
            "--fail-on-diff" => a.fail_on_diff = true,
            "-j" | "--jobs" => a.jobs = true,
            "-a" | "--all" => a.all_users = true,
            "--ddl" | "--view-sql" => a.ddl = true,
            "--job" => {
                a.is_job = true;
                if let SubCmd::Show(ref mut t) = a.cmd
                    && t.is_empty()
                {
                    *t = val("--job", it.next().as_deref())?;
                }
            }
            s if s.starts_with("--job=") => {
                a.is_job = true;
                if let SubCmd::Show(ref mut t) = a.cmd {
                    *t = val("--job", s.split_once('=').map(|x| x.1))?;
                }
            }
            "--status" => a.status = Some(val("--status", it.next().as_deref())?),
            s if s.starts_with("--status=") => a.status = Some(val("--status", s.split_once('=').map(|x| x.1))?),
            "--start-row" => a.start_row = val("--start-row", it.next().as_deref())?.parse::<u64>().map_err(|_| anyhow::anyhow!("--start-row needs an integer"))?,
            s if s.starts_with("--start-row=") => a.start_row = s.split_once('=').map_or("", |x| x.1).parse::<u64>().map_err(|_| anyhow::anyhow!("--start-row needs an integer"))?,
            "--days" => a.days = val("--days", it.next().as_deref())?.parse::<u64>().map_err(|_| anyhow::anyhow!("--days needs an integer"))?,
            s if s.starts_with("--days=") => a.days = s.split_once('=').map_or("", |x| x.1).parse::<u64>().map_err(|_| anyhow::anyhow!("--days needs an integer"))?,
            "--skip-rows" => a.skip_rows = Some(val("--skip-rows", it.next().as_deref())?.parse::<u32>().map_err(|_| anyhow::anyhow!("--skip-rows needs an integer"))?),
            s if s.starts_with("--skip-rows=") => a.skip_rows = Some(s.split_once('=').map_or("", |x| x.1).parse::<u32>().map_err(|_| anyhow::anyhow!("--skip-rows needs an integer"))?),
            "-n" | "--limit" => a.limit = Some(val("--limit", it.next().as_deref())?.parse::<u64>().map_err(|_| anyhow::anyhow!("--limit needs an integer"))?),
            s if s.starts_with("--limit=") || s.starts_with("-n=") => a.limit = Some(s.split_once('=').map_or("", |x| x.1).parse::<u64>().map_err(|_| anyhow::anyhow!("--limit needs an integer"))?),
            "--max-gb" => a.max_gb = Some(val("--max-gb", it.next().as_deref())?.parse::<f64>().map_err(|_| anyhow::anyhow!("--max-gb needs a number"))?),
            s if s.starts_with("--max-gb=") => a.max_gb = Some(s.split_once('=').map_or("", |x| x.1).parse::<f64>().map_err(|_| anyhow::anyhow!("--max-gb needs a number"))?),
            "--max-usd" => a.max_usd = Some(val("--max-usd", it.next().as_deref())?.parse::<f64>().map_err(|_| anyhow::anyhow!("--max-usd needs a number"))?),
            s if s.starts_with("--max-usd=") => a.max_usd = Some(s.split_once('=').map_or("", |x| x.1).parse::<f64>().map_err(|_| anyhow::anyhow!("--max-usd needs a number"))?),
            "--sample" => a.sample = Some(val("--sample", it.next().as_deref())?.parse::<u64>().map_err(|_| anyhow::anyhow!("--sample needs an integer"))?),
            s if s.starts_with("--sample=") => a.sample = Some(s.split_once('=').map_or("", |x| x.1).parse::<u64>().map_err(|_| anyhow::anyhow!("--sample needs an integer"))?),
            "--location" => a.location = Some(val("--location", it.next().as_deref())?),
            s if s.starts_with("--location=") => a.location = Some(val("--location", s.split_once('=').map(|x| x.1))?),
            "--param" => a.params.push(cli::parse_param(&val("--param", it.next().as_deref())?)?),
            s if s.starts_with("--param=") => a.params.push(cli::parse_param(s.split_once('=').map_or("", |x| x.1))?),
            s if s.starts_with('-') => anyhow::bail!("Unknown option {s}\n\n{USAGE}"),
            s => match &mut a.cmd {
                SubCmd::Ls(slot) if slot.is_none() => *slot = Some(s.to_string()),
                SubCmd::Show(slot) if slot.is_empty() => *slot = s.to_string(),
                SubCmd::Context { init } if s == "init" => *init = true,
                _ => a.file = Some(s.into()),
            },
        }
    }
    Ok(Some(a))
}

fn main() -> Result<()> {
    let Some(args) = args(std::env::args().skip(1))? else { return Ok(()) };
    let cfg = config::Config::load()?;

    match args.cmd {
        SubCmd::Skill { install, target, dir } => return cli::run_skill(install, target.as_deref(), dir.as_deref()),
        SubCmd::Context { init } => return cli_ops::run_context(init, args.json),
        SubCmd::Diff { a, b } => {
            return cli_ops::run_diff(
                &cfg,
                cli_ops::DiffOpts {
                    a,
                    b,
                    by: args.by,
                    project: args.project,
                    location: args.location,
                    max_usd: args.max_usd,
                    limit: args.limit.unwrap_or(100),
                    sql_only: args.sql_only,
                    fail_on_diff: args.fail_on_diff,
                    yes: args.yes,
                    json: args.json,
                },
            );
        }
        SubCmd::Ls(target) => {
            return cli_ops::run_ls(
                &cfg,
                target.as_deref(),
                args.jobs,
                args.all_users,
                args.status.as_deref(),
                args.project,
                args.limit.unwrap_or(100) as usize,
                args.json,
            );
        }
        SubCmd::Head(tbl) => {
            let fmt = args.format.unwrap_or(if args.json { cli::OutFormat::Json } else { cli::OutFormat::Csv });
            return cli_ops::run_head(&cfg, &tbl, args.project, args.limit.unwrap_or(20), args.start_row, fmt, args.json);
        }
        SubCmd::Show(target) => {
            anyhow::ensure!(!target.is_empty(), "Usage: bqx show <table | dataset | --job <job_id>> [--ddl] [--json]");
            return cli_ops::run_show(&cfg, &target, args.is_job, args.ddl, args.project, args.location, args.json);
        }
        SubCmd::Cancel(j) => return cli_ops::run_cancel(&cfg, &j, args.project, args.location, args.json),
        SubCmd::Wait(j) => return cli_ops::run_wait(&cfg, &j, args.project, args.location, args.json),
        SubCmd::Spend => {
            let by = args.by.first().map_or("shape", String::as_str);
            return cli_ops::run_spend(&cfg, args.project, args.days, by, args.all_users, args.limit.unwrap_or(20) as usize, args.json);
        }
        SubCmd::Load { file, dest } => {
            return cli_ops::run_load(&cfg, &file, &dest, args.project, args.location, args.write_disp, args.skip_rows, args.json);
        }
        SubCmd::Schema(tbl) => return cli::run_schema(&cfg, &tbl, args.project, args.sample.unwrap_or(5), args.json),
        SubCmd::Search(term) => return cli::run_search(&cfg, &term, args.project, args.limit.unwrap_or(20) as usize, args.json),
        SubCmd::Profile(tbl) => return cli::run_profile(&cfg, &tbl, args.project, args.sample.unwrap_or(500), args.json),
        SubCmd::DashValidate(p) => return cli::run_dashboard_validate(&cfg, &p, args.project, args.max_usd, args.json),
        SubCmd::DashList => return cli::run_dashboard_list(&cfg, args.json),
        SubCmd::DashOpen(_) | SubCmd::Query | SubCmd::DryRun | SubCmd::None => {}
    }

    // Headless CLI / pipe mode: `query`, `dry-run`, `-e`, `--dry-run`, `--format`, `--output`, `--json`, `--profile`, `--dest`, or piped stdin.
    let open_dash = match &args.cmd {
        SubCmd::DashOpen(p) => Some(p.clone()),
        _ => args.file.as_ref().filter(|f| f.extension().is_some_and(|e| e == "toml")).cloned(),
    };
    let piped = !std::io::stdin().is_terminal() && args.file.is_none() && open_dash.is_none();
    let headless = open_dash.is_none()
        && (matches!(args.cmd, SubCmd::Query | SubCmd::DryRun)
            || args.exec.is_some()
            || args.dry_run
            || args.dest.is_some()
            || args.format.is_some()
            || args.output.is_some()
            || args.json
            || args.profile
            || piped);
    if headless {
        let sql = match args.exec.as_deref() {
            Some("-") | None => {
                if let Some(f) = &args.file {
                    std::fs::read_to_string(f)?
                } else {
                    let mut buf = String::new();
                    std::io::stdin().read_to_string(&mut buf)?;
                    buf
                }
            }
            Some(s) => s.to_string(),
        };
        anyhow::ensure!(!sql.trim().is_empty(), "No SQL provided. Pass -e \"SELECT ...\" or pipe SQL on stdin");
        let format = args
            .format
            .or_else(|| args.json.then_some(cli::OutFormat::Json))
            .or_else(|| args.output.as_deref().and_then(cli::OutFormat::from_path))
            .unwrap_or(cli::OutFormat::Csv);
        return cli::run(
            &cfg,
            cli::ExecOpts {
                sql,
                project: args.project,
                location: args.location,
                format,
                output: args.output,
                dry_run: args.dry_run,
                audit: args.audit,
                yes: args.yes,
                max_gb: args.max_gb,
                max_usd: args.max_usd,
                limit: args.limit,
                profile: args.profile,
                json: args.json,
                params: args.params,
                storage_api: args.storage_api,
                dest: args.dest,
                write_disp: args.write_disp,
                no_cache: args.no_cache,
            },
        );
    }

    let store = store::Store::open(&config::data_dir())?;
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build()?;
    let (tx, rx) = mpsc::channel();
    let mut app = App::new(cfg, store, rt.handle().clone(), tx.clone())?;
    app.use_config_file(config::config_path());
    if let Some(p) = &args.project {
        app.open_in(p);
    }
    if let Some(d) = open_dash {
        app.open_dashboard_path(d);
    } else if let Some(f) = &args.file {
        if f.extension().is_some_and(|e| e == "sql") {
            let name = f.file_stem().map(|s| s.to_string_lossy().into_owned());
            app.new_query(&std::fs::read_to_string(f)?, name);
            if let Some(q) = app.q() {
                q.file_path = Some(f.clone());
                q.named = true;
            }
        } else {
            app.open_file(f)?;
        }
    } else {
        app.maybe_start_tutorial();
    }
    let mut term = ratatui::init();
    enter(app.cfg.mouse)?;
    let res = run(&mut term, &mut app, rx, tx);
    leave();
    ratatui::restore();
    app.save_tabs();
    // Do not wait for requests that are still in flight.
    rt.shutdown_background();
    res
}

fn enter(mouse: bool) -> Result<()> {
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |i| {
        leave();
        hook(i);
    }));
    execute!(stdout(), event::EnableBracketedPaste, event::EnableFocusChange, terminal::SetTitle("bqx"))?;
    if mouse {
        execute!(stdout(), event::EnableMouseCapture)?;
    }
    // Tells Ctrl+Enter apart from Enter where the terminal supports it. Others
    // ignore the sequence; asking first can stall startup for two seconds.
    execute!(stdout(), event::PushKeyboardEnhancementFlags(event::KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES))?;
    Ok(())
}

fn leave() {
    let _ = execute!(stdout(), event::PopKeyboardEnhancementFlags, event::DisableMouseCapture, event::DisableFocusChange, event::DisableBracketedPaste);
}

/// Says so when the config file changed. Looking every 1.5s is cheap, needs
/// no system service, and works however an editor replaces the file.
fn watch(path: std::path::PathBuf, tx: mpsc::Sender<Msg>) {
    let look = |p: &std::path::Path| std::fs::metadata(p).ok().map(|m| (m.modified().ok(), m.len()));
    let mut seen = look(&path);
    let nap = |ms| std::thread::sleep(std::time::Duration::from_millis(ms));
    std::thread::spawn(move || {
        loop {
            nap(1500);
            let now = look(&path);
            if now == seen {
                continue;
            }
            // Half a file is worse than a moment's wait.
            nap(100);
            if look(&path) == now {
                seen = now;
                if seen.is_some() && tx.send(Msg::ConfigChanged).is_err() {
                    return;
                }
            }
        }
    });
}

fn run(term: &mut ratatui::DefaultTerminal, app: &mut App, rx: mpsc::Receiver<Msg>, tx: mpsc::Sender<Msg>) -> Result<()> {
    draw(term, app)?;
    app.boot();
    watch(config::config_path(), tx.clone());
    let mut mouse = app.cfg.mouse;
    let paused = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let paused_r = paused.clone();
    std::thread::spawn(move || {
        loop {
            if paused_r.load(std::sync::atomic::Ordering::Relaxed) {
                std::thread::sleep(std::time::Duration::from_millis(30));
                continue;
            }
            if !event::poll(std::time::Duration::from_millis(200)).unwrap_or(false) {
                continue;
            }
            if paused_r.load(std::sync::atomic::Ordering::Relaxed) {
                continue;
            }
            match event::read() {
                Ok(e) => {
                    if tx.send(app::keys::wrap(e)).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });
    while !app.quit {
        // Block until something happens or a timer is due: idle costs nothing.
        let first = match app.next_deadline() {
            Some(d) => rx.recv_timeout(d.saturating_duration_since(Instant::now())).ok(),
            None => Some(rx.recv()?),
        };
        // A timer fired: spinners and toasts need a frame.
        app.redraw |= first.is_none();
        // Drain the queue so bursts of input or pages cost one redraw.
        for m in first.into_iter().chain(rx.try_iter().take(256)) {
            app.update(m);
        }
        app.tick();
        if std::mem::take(&mut app.edit_external) {
            paused.store(true, std::sync::atomic::Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_millis(210));
            let err = open_external_editor(term, app);
            paused.store(false, std::sync::atomic::Ordering::SeqCst);
            // Drain any stray events that arrived right around suspension.
            while rx.try_recv().is_ok() {}
            if let Err(e) = err {
                app.toast(app::state::Tone::Bad, format!("$EDITOR failed: {e}"));
            }
            app.redraw = true;
        }
        if mouse != app.cfg.mouse {
            mouse = app.cfg.mouse;
            if mouse { execute!(stdout(), event::EnableMouseCapture)? } else { execute!(stdout(), event::DisableMouseCapture)? }
        }
        if app.redraw {
            draw(term, app)?;
            app.redraw = false;
        }
        for (title, body) in app.notices.drain(..) {
            notify::send(&title, &body);
        }
    }
    Ok(())
}

/// Suspends the TUI, opens the current query in `$VISUAL` / `$EDITOR` / `vi`,
/// reads any edits back into the editor buffer, and restores the terminal.
fn open_external_editor(term: &mut ratatui::DefaultTerminal, app: &mut App) -> Result<()> {
    let (sql, linked) = match app.q() {
        Some(q) => (q.ed.text().to_string(), q.file_path.clone()),
        None => return Ok(()),
    };
    let (path, temp) = match linked {
        Some(p) => {
            std::fs::write(&p, &sql)?;
            (p, false)
        }
        None => {
            let p = std::env::temp_dir().join(format!("bqx-edit-{}.sql", std::process::id()));
            std::fs::write(&p, &sql)?;
            (p, true)
        }
    };
    leave();
    ratatui::restore();
    let editor_cmd = std::env::var("VISUAL").or_else(|_| std::env::var("EDITOR")).unwrap_or_else(|_| "vi".into());
    let parts: Vec<&str> = editor_cmd.split_whitespace().collect();
    let (prog, extra) = parts.split_first().map_or(("vi", &[][..]), |(p, r)| (*p, r));
    let status = std::process::Command::new(prog).args(extra).arg(&path).status();
    *term = ratatui::init();
    enter(app.cfg.mouse)?;
    let res = match status {
        Ok(s) if s.success() => {
            let updated = std::fs::read_to_string(&path)?;
            if updated != sql
                && let Some(q) = app.q()
            {
                let len = q.ed.text().len();
                q.ed.replace(0..len, &updated);
                q.popup = None;
                q.ghost = None;
            }
            Ok(())
        }
        Ok(s) => Err(anyhow::anyhow!("{prog} exited with {s}")),
        Err(e) => Err(anyhow::anyhow!("Cannot start {prog}: {e}")),
    };
    if temp {
        let _ = std::fs::remove_file(&path);
    }
    res
}

fn draw(term: &mut ratatui::DefaultTerminal, app: &mut App) -> Result<()> {
    let mut out = stdout().lock();
    execute!(out, terminal::BeginSynchronizedUpdate)?;
    drop(out);
    term.draw(|f| ui::draw(f, app))?;
    let mut out = stdout().lock();
    execute!(out, terminal::EndSynchronizedUpdate)?;
    out.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::args;

    #[test]
    fn a_project_can_be_given_in_every_usual_way() {
        let of = |s: &str| args(s.split_whitespace().map(String::from));
        for s in ["--project=my-project", "--project my-project", "-p my-project", "-p=my-project"] {
            assert_eq!(of(s).unwrap().unwrap().project.as_deref(), Some("my-project"), "{s}");
        }
        let a = of("--project=my-project data.csv").unwrap().unwrap();
        assert!(a.project.is_some() && a.file.is_some());
        for s in ["--project=", "--project", "-p --config", "--projects=x"] {
            assert!(of(s).is_err(), "{s}");
        }
        let h = of("-e select_1 --format=jsonl --dry-run --yes --max-gb=5 --param=a=1 --storage-api").unwrap().unwrap();
        assert_eq!(h.exec.as_deref(), Some("select_1"));
        assert_eq!(h.format, Some(crate::cli::OutFormat::Jsonl));
        assert!(h.dry_run && h.yes && h.storage_api);
        assert_eq!(h.max_gb, Some(5.0));
        assert_eq!(h.params.len(), 1);
    }
}

//! bqx: a BigQuery terminal client.
mod ai;
mod app;
mod bq;
mod catalog;
mod check;
mod cli;
mod cli_doctor;
mod cli_ops;
mod config;
mod context;
mod dashboard;
mod editor;
mod export;
mod grid;
mod knowledge;
mod notify;
#[cfg(test)]
mod perf_tests;
mod queries;
mod sql;
mod store;
mod ui;
mod update;
mod util;
mod values;

use anyhow::Result;
use app::{App, Msg};
use ratatui::crossterm::{cursor, event, execute, terminal};
use std::io::{IsTerminal, Read, Write, stdout};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::time::{Duration, Instant};

#[global_allocator]
static ALLOC: mimalloc::MiMalloc = mimalloc::MiMalloc;

const USAGE: &str = "bqx: a BigQuery terminal client & agent-first CLI

Usage: bqx [options] [--setup] [file.csv|file.tsv|file.parquet|file.sql|board.toml]
       bqx query       -e \"SELECT ...\" [--dest=p.d.t --replace|--append] [--allow-write] [--no-cache] [--max-usd=0.25] [--json]
       bqx dry-run     -e \"SELECT ...\" [--audit] [--max-usd=0.25] [--json]
       bqx diff        <a.sql|tableA> <b.sql|tableB> [--by=col1,col2] [--max-usd=0.50] [--fail-on-diff] [--json]
       bqx schema-diff <tableA> <tableB> [--fail-on-diff] [--json]
       bqx check       <checks.toml | init [path]> [--dry-run] [--max-usd=0.25] [--yes] [--json]
       bqx ls          [project | project.dataset] [--jobs [--all] [--status=running|failed]] [--json]
       bqx head        <table> [-n 20] [--start-row=0] [--format=csv|tsv|jsonl|json] [--json]
       bqx show        <table | dataset | --job <id>> [--ddl] [--json]
       bqx schema      <table> [--sample=5] [--json]
       bqx search      <term> [--project=<id>] [-n 20] [--json]
       bqx profile     <table> [--sample=500] [--json]
       bqx lineage     <table> [--days=14] [--json]
       bqx spend       [--days=7] [--by=shape|user|table] [--all] [--json]
       bqx load        <local.parquet|csv|tsv|jsonl> <table> [--replace|--append] [--skip-rows=1] [--json]
       bqx cancel      <job_id> | wait <job_id>
       bqx dashboard   validate|snapshot|list|open [board.toml] [--check] [--json]
       bqx context     [init] [--json]
       bqx skill       [install [--target=claude|codex|antigravity|agents|workspace|all|--dir=<path>]]
       bqx doctor      [--live] [--project=<id>] [--json]
       bqx completions <zsh|bash|fish>
       bqx update      [--check|--source]

Run `bqx <subcommand> --help` for detailed flags. Flags may appear before or after the subcommand.
Both project.dataset.table and project:dataset.table syntax are supported.
Credentials come from: gcloud auth application-default login";

enum SubCmd {
    None,
    Query,
    DryRun,
    Diff { a: String, b: String },
    SchemaDiff { a: String, b: String },
    Check { path: Option<std::path::PathBuf>, init: bool },
    Ls(Option<String>),
    Head(String),
    Show(String),
    Cancel(String),
    Wait(String),
    Lineage(String),
    Spend,
    Load { file: std::path::PathBuf, dest: String },
    /// Without a topic: everything there is.
    Context { init: bool, about: Option<String> },
    Schema(String),
    Search(String),
    Profile(String),
    DashValidate(std::path::PathBuf),
    DashSnapshot(std::path::PathBuf),
    DashList,
    DashOpen(std::path::PathBuf),
    Skill { install: bool, target: Option<String>, dir: Option<std::path::PathBuf> },
    Doctor { live: bool },
    Completions(String),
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
    allow_write: bool,
    json: bool,
    profile: bool,
    check: bool,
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
    job_target: Option<String>,
    ddl: bool,
    days: Option<u64>,
    skip_rows: Option<u32>,
    skill_target: Option<String>,
    skill_dir: Option<std::path::PathBuf>,
    live: bool,
    update_source: bool,
    setup: bool,
}

/// Two-pass CLI parser: parses flags regardless of position (before or after the
/// subcommand), handles per-subcommand `--help`, and dispatches positional arguments cleanly.
fn args(it: impl Iterator<Item = String>) -> Result<Option<Args>> {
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
        allow_write: false,
        json: false,
        profile: false,
        check: false,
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
        job_target: None,
        ddl: false,
        days: None,
        skip_rows: None,
        skill_target: None,
        skill_dir: None,
        live: false,
        update_source: false,
        setup: false,
    };
    let val = |flag: &str, v: Option<&str>| {
        v.map(str::trim)
            .filter(|v| !v.is_empty() && !v.starts_with('-'))
            .map(String::from)
            .ok_or_else(|| anyhow::anyhow!("{flag} needs a value"))
    };
    let any_val = |flag: &str, v: Option<&str>| {
        v.map(str::trim)
            .filter(|v| !v.is_empty())
            .map(String::from)
            .ok_or_else(|| anyhow::anyhow!("{flag} needs a value"))
    };

    let mut want_help = false;
    let mut want_version = false;
    let mut want_config = false;
    let mut pos: Vec<String> = vec![];
    let mut raw = it.peekable();

    while let Some(s) = raw.next() {
        match s.as_str() {
            "--" => {
                pos.extend(raw.by_ref());
                break;
            }
            "-h" | "--help" => want_help = true,
            "-V" | "--version" => want_version = true,
            "--config" => want_config = true,
            "-p" | "--project" => a.project = Some(val("--project", raw.next().as_deref())?),
            s if s.starts_with("--project=") || s.starts_with("-p=") => a.project = Some(val("--project", s.split_once('=').map(|x| x.1))?),
            "-e" | "--exec" => a.exec = Some(raw.next().ok_or_else(|| anyhow::anyhow!("--exec needs SQL (or '-' for stdin)"))?),
            s if s.starts_with("--exec=") || s.starts_with("-e=") => a.exec = Some(s.split_once('=').map(|x| x.1.to_string()).unwrap_or_default()),
            "--format" => a.format = Some(cli::OutFormat::parse(&val("--format", raw.next().as_deref())?)?),
            s if s.starts_with("--format=") => a.format = Some(cli::OutFormat::parse(s.split_once('=').map_or("", |x| x.1))?),
            "-o" | "--output" => a.output = Some(val("--output", raw.next().as_deref())?.into()),
            s if s.starts_with("--output=") || s.starts_with("-o=") => a.output = Some(val("--output", s.split_once('=').map(|x| x.1))?.into()),
            "--dry-run" => a.dry_run = true,
            "--audit" => a.audit = true,
            "-y" | "--yes" => a.yes = true,
            "--allow-write" => a.allow_write = true,
            "--json" => a.json = true,
            "--profile" => a.profile = true,
            "--check" => a.check = true,
            "--live" => a.live = true,
            "--source" => a.update_source = true,
            "--storage-api" => a.storage_api = true,
            "--no-cache" => a.no_cache = true,
            "--replace" => a.write_disp = bq::client::WriteDisposition::Truncate,
            "--append" => a.write_disp = bq::client::WriteDisposition::Append,
            "--create" => a.write_disp = bq::client::WriteDisposition::Empty,
            "--dest" => a.dest = Some(val("--dest", raw.next().as_deref())?),
            s if s.starts_with("--dest=") => a.dest = Some(val("--dest", s.split_once('=').map(|x| x.1))?),
            "--by" => {
                let r = val("--by", raw.next().as_deref())?;
                a.by.extend(r.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()));
            }
            s if s.starts_with("--by=") => {
                let r = val("--by", s.split_once('=').map(|x| x.1))?;
                a.by.extend(r.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()));
            }
            "--sql-only" => a.sql_only = true,
            "--setup" => a.setup = true,
            "--fail-on-diff" => a.fail_on_diff = true,
            "-j" | "--jobs" => a.jobs = true,
            "-a" | "--all" => a.all_users = true,
            "--ddl" | "--view-sql" => a.ddl = true,
            "--job" => {
                a.is_job = true;
                a.job_target = Some(val("--job", raw.next().as_deref())?);
            }
            s if s.starts_with("--job=") => {
                a.is_job = true;
                a.job_target = Some(val("--job", s.split_once('=').map(|x| x.1))?);
            }
            "--status" => a.status = Some(val("--status", raw.next().as_deref())?),
            s if s.starts_with("--status=") => a.status = Some(val("--status", s.split_once('=').map(|x| x.1))?),
            "--start-row" => a.start_row = val("--start-row", raw.next().as_deref())?.parse::<u64>().map_err(|_| anyhow::anyhow!("--start-row needs an integer"))?,
            s if s.starts_with("--start-row=") => a.start_row = s.split_once('=').map_or("", |x| x.1).parse::<u64>().map_err(|_| anyhow::anyhow!("--start-row needs an integer"))?,
            "--days" => a.days = Some(val("--days", raw.next().as_deref())?.parse::<u64>().map_err(|_| anyhow::anyhow!("--days needs an integer"))?),
            s if s.starts_with("--days=") => a.days = Some(s.split_once('=').map_or("", |x| x.1).parse::<u64>().map_err(|_| anyhow::anyhow!("--days needs an integer"))?),
            "--skip-rows" => a.skip_rows = Some(val("--skip-rows", raw.next().as_deref())?.parse::<u32>().map_err(|_| anyhow::anyhow!("--skip-rows needs an integer"))?),
            s if s.starts_with("--skip-rows=") => a.skip_rows = Some(s.split_once('=').map_or("", |x| x.1).parse::<u32>().map_err(|_| anyhow::anyhow!("--skip-rows needs an integer"))?),
            "-n" | "--limit" => a.limit = Some(val("--limit", raw.next().as_deref())?.parse::<u64>().map_err(|_| anyhow::anyhow!("--limit needs an integer"))?),
            s if s.starts_with("--limit=") || s.starts_with("-n=") => a.limit = Some(s.split_once('=').map_or("", |x| x.1).parse::<u64>().map_err(|_| anyhow::anyhow!("--limit needs an integer"))?),
            "--max-gb" => a.max_gb = Some(val("--max-gb", raw.next().as_deref())?.parse::<f64>().map_err(|_| anyhow::anyhow!("--max-gb needs a number"))?),
            s if s.starts_with("--max-gb=") => a.max_gb = Some(s.split_once('=').map_or("", |x| x.1).parse::<f64>().map_err(|_| anyhow::anyhow!("--max-gb needs a number"))?),
            "--max-usd" => a.max_usd = Some(val("--max-usd", raw.next().as_deref())?.parse::<f64>().map_err(|_| anyhow::anyhow!("--max-usd needs a number"))?),
            s if s.starts_with("--max-usd=") => a.max_usd = Some(s.split_once('=').map_or("", |x| x.1).parse::<f64>().map_err(|_| anyhow::anyhow!("--max-usd needs a number"))?),
            "--sample" => a.sample = Some(val("--sample", raw.next().as_deref())?.parse::<u64>().map_err(|_| anyhow::anyhow!("--sample needs an integer"))?),
            s if s.starts_with("--sample=") => a.sample = Some(s.split_once('=').map_or("", |x| x.1).parse::<u64>().map_err(|_| anyhow::anyhow!("--sample needs an integer"))?),
            "--location" => a.location = Some(val("--location", raw.next().as_deref())?),
            s if s.starts_with("--location=") => a.location = Some(val("--location", s.split_once('=').map(|x| x.1))?),
            "--param" => a.params.push(cli::parse_param(&any_val("--param", raw.next().as_deref())?)?),
            s if s.starts_with("--param=") => a.params.push(cli::parse_param(s.split_once('=').map_or("", |x| x.1))?),
            "--target" => a.skill_target = Some(val("--target", raw.next().as_deref())?),
            s if s.starts_with("--target=") => a.skill_target = Some(val("--target", s.split_once('=').map(|x| x.1))?),
            "--dir" => a.skill_dir = Some(val("--dir", raw.next().as_deref())?.into()),
            s if s.starts_with("--dir=") => a.skill_dir = Some(val("--dir", s.split_once('=').map(|x| x.1))?.into()),
            s if s.starts_with('-') => anyhow::bail!("Unknown option {s}\n\n{USAGE}"),
            s => pos.push(s.to_string()),
        }
    }

    if want_version {
        println!("bqx {}", env!("BQX_VERSION"));
        return Ok(None);
    }
    if want_config {
        println!("{}", config::Config::write_default()?.display());
        return Ok(None);
    }
    if want_help {
        if let Some(sub) = pos.first().and_then(|s| cli_ops::subcommand_help(s)) {
            println!("{sub}");
        } else {
            println!("{USAGE}");
        }
        return Ok(None);
    }

    // Pass 2: Match subcommand & positional arguments.
    let mut pit = pos.into_iter();
    if let Some(first) = pit.next() {
        match first.as_str() {
            "update" => {
                update::run(a.update_source, a.check)?;
                return Ok(None);
            }
            "query" => {
                a.cmd = SubCmd::Query;
                a.file = pit.next().map(Into::into);
            }
            "dry-run" => {
                a.cmd = SubCmd::DryRun;
                a.dry_run = true;
                a.file = pit.next().map(Into::into);
            }
            "diff" => {
                let left = pit.next().ok_or_else(|| anyhow::anyhow!("Usage: bqx diff <a.sql|tableA> <b.sql|tableB> [options]"))?;
                let right = pit.next().ok_or_else(|| anyhow::anyhow!("Usage: bqx diff <a.sql|tableA> <b.sql|tableB> [options]"))?;
                a.cmd = SubCmd::Diff { a: left, b: right };
            }
            "schema-diff" => {
                let left = pit.next().ok_or_else(|| anyhow::anyhow!("Usage: bqx schema-diff <tableA> <tableB> [--fail-on-diff] [--json]"))?;
                let right = pit.next().ok_or_else(|| anyhow::anyhow!("Usage: bqx schema-diff <tableA> <tableB> [--fail-on-diff] [--json]"))?;
                a.cmd = SubCmd::SchemaDiff { a: left, b: right };
            }
            "check" => {
                let first_arg = pit.next();
                if first_arg.as_deref() == Some("init") {
                    a.cmd = SubCmd::Check { path: pit.next().map(Into::into), init: true };
                } else {
                    let p = first_arg.ok_or_else(|| anyhow::anyhow!("Usage: bqx check <checks.toml | init [path]> [--dry-run] [--json]"))?;
                    a.cmd = SubCmd::Check { path: Some(p.into()), init: false };
                }
            }
            "ls" => a.cmd = SubCmd::Ls(pit.next()),
            "head" => {
                let tbl = pit.next().ok_or_else(|| anyhow::anyhow!("bqx head needs <table> (e.g. project.dataset.table)"))?;
                a.cmd = SubCmd::Head(tbl);
            }
            "show" => {
                let target = a.job_target.take().or_else(|| pit.next()).ok_or_else(|| anyhow::anyhow!("Usage: bqx show <table | dataset | --job <job_id>>"))?;
                a.cmd = SubCmd::Show(target);
            }
            "cancel" => {
                let j = pit.next().ok_or_else(|| anyhow::anyhow!("bqx cancel needs <job_id>"))?;
                a.cmd = SubCmd::Cancel(j);
            }
            "wait" => {
                let j = pit.next().ok_or_else(|| anyhow::anyhow!("bqx wait needs <job_id>"))?;
                a.cmd = SubCmd::Wait(j);
            }
            "lineage" => {
                let tbl = pit.next().ok_or_else(|| anyhow::anyhow!("bqx lineage needs <table> (e.g. project.dataset.table)"))?;
                a.cmd = SubCmd::Lineage(tbl);
            }
            "spend" => a.cmd = SubCmd::Spend,
            "load" => {
                let file = pit.next().ok_or_else(|| anyhow::anyhow!("Usage: bqx load <local.parquet|csv|jsonl> <table> [--replace|--append]"))?;
                let dest = pit.next().ok_or_else(|| anyhow::anyhow!("Usage: bqx load <local.parquet|csv|jsonl> <table> [--replace|--append]"))?;
                a.cmd = SubCmd::Load { file: file.into(), dest };
            }
            "context" => {
                let about = pit.by_ref().collect::<Vec<_>>().join(" ");
                let init = about == "init";
                a.cmd = SubCmd::Context { init, about: (!init && !about.is_empty()).then_some(about) };
            }
            "schema" => {
                let tbl = pit.next().ok_or_else(|| anyhow::anyhow!("bqx schema needs <table> (e.g. project.dataset.table)"))?;
                a.cmd = SubCmd::Schema(tbl);
            }
            "search" => {
                let term = pit.next().ok_or_else(|| anyhow::anyhow!("bqx search needs a search term"))?;
                a.cmd = SubCmd::Search(term);
            }
            "profile" => {
                let tbl = pit.next().ok_or_else(|| anyhow::anyhow!("bqx profile needs <table> (e.g. project.dataset.table)"))?;
                a.cmd = SubCmd::Profile(tbl);
            }
            "dashboard" => {
                let sub = pit.next().ok_or_else(|| anyhow::anyhow!("Usage: bqx dashboard <validate|snapshot|list|open> [board.toml]"))?;
                match sub.as_str() {
                    "validate" => {
                        let p = pit.next().ok_or_else(|| anyhow::anyhow!("bqx dashboard validate needs <path.toml>"))?;
                        a.cmd = SubCmd::DashValidate(p.into());
                    }
                    "snapshot" => {
                        let p = pit.next().ok_or_else(|| anyhow::anyhow!("bqx dashboard snapshot needs <path.toml>"))?;
                        a.cmd = SubCmd::DashSnapshot(p.into());
                    }
                    "list" => a.cmd = SubCmd::DashList,
                    "open" => {
                        let p = pit.next().ok_or_else(|| anyhow::anyhow!("bqx dashboard open needs <path.toml>"))?;
                        a.cmd = SubCmd::DashOpen(p.into());
                    }
                    other => anyhow::bail!("Unknown dashboard subcommand '{other}'. Use validate, snapshot, list, or open"),
                }
            }
            "skill" => {
                let install = pit.next().is_some_and(|x| x == "install");
                a.cmd = SubCmd::Skill { install, target: a.skill_target.take(), dir: a.skill_dir.take() };
            }
            "doctor" => a.cmd = SubCmd::Doctor { live: a.live },
            "completions" => {
                let sh = pit.next().ok_or_else(|| anyhow::anyhow!("Usage: bqx completions <zsh|bash|fish>"))?;
                a.cmd = SubCmd::Completions(sh);
            }
            _ => a.file = Some(first.into()),
        }
    }
    Ok(Some(a))
}

fn main() -> Result<()> {
    let Some(args) = args(std::env::args().skip(1))? else { return Ok(()) };
    let cfg = config::Config::load()?;

    match args.cmd {
        SubCmd::Skill { install, target, dir } => return cli::run_skill(install, target.as_deref(), dir.as_deref()),
        SubCmd::Doctor { live } => return cli_doctor::run(&cfg, args.project, live, args.json),
        SubCmd::Completions(sh) => return cli_ops::run_completions(&sh),
        SubCmd::Context { init, about } => return cli_ops::run_context(&cfg, init, about.as_deref(), args.json),
        SubCmd::Lineage(tbl) => return cli_ops::run_lineage(&cfg, &tbl, args.project, args.days.unwrap_or(14), args.json),
        SubCmd::DashSnapshot(p) => {
            return cli_ops::run_dashboard_snapshot(&cfg, &p, args.project, args.max_usd, args.yes, args.check, args.json);
        }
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
        SubCmd::SchemaDiff { a, b } => {
            return cli_ops::run_schema_diff(&cfg, &a, &b, args.project, args.fail_on_diff, args.json);
        }
        SubCmd::Check { path, init } => {
            if init {
                return check::run_check_init(path.as_deref());
            }
            let p = path.ok_or_else(|| anyhow::anyhow!("Usage: bqx check <checks.toml>"))?;
            return check::run_check(&cfg, &p, args.project, args.location, args.max_usd, args.dry_run, args.yes, args.allow_write, args.json);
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
            return cli_ops::run_spend(&cfg, args.project, args.days.unwrap_or(7), by, args.all_users, args.limit.unwrap_or(20) as usize, args.json);
        }
        SubCmd::Load { file, dest } => {
            return cli_ops::run_load(&cfg, &file, &dest, args.project, args.location, args.write_disp, args.skip_rows, args.allow_write, args.json);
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
                    cli::sql_of(f)?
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
                allow_write: args.allow_write,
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
    if args.setup {
        app.open_setup_wizard(false);
    } else if let Some(d) = open_dash {
        app.open_dashboard_path(d);
    } else if let Some(f) = &args.file {
        if f.extension().is_some_and(|e| e == "sql") {
            let name = f.file_stem().map(|s| s.to_string_lossy().into_owned());
            let sql = std::fs::read_to_string(f)?;
            app.new_query(&sql, name);
            if let Some(q) = app.q() {
                q.link(f.clone(), sql);
            }
        } else {
            app.open_file(f)?;
        }
    } else {
        app.maybe_start_setup();
    }
    let mut term = ratatui::init();
    let asked = app.cfg.theme == "auto" && ui::theme::ask_background();
    let gate = read_terminal(tx.clone(), asked);
    enter(app.cfg.mouse)?;
    let early = if asked { first_colours(&mut app, &rx) } else { vec![] };
    let res = run(&mut term, &mut app, early, rx, tx, &gate);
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
    notify::progress(notify::Progress::Clear);
    let _ = execute!(
        stdout(),
        cursor::SetCursorStyle::DefaultUserShape,
        event::PopKeyboardEnhancementFlags,
        event::DisableMouseCapture,
        event::DisableFocusChange,
        event::DisableBracketedPaste
    );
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

/// Keeps the thread that reads the terminal away from it while another program
/// has it.
#[derive(Default)]
struct Gate {
    /// Whether the gate is closed, and whether the reader waits before it.
    state: Mutex<(bool, bool)>,
    turn: Condvar,
}

impl Gate {
    /// The reader waits here for as long as the gate is closed.
    fn pass(&self) {
        let mut s = self.state.lock().unwrap();
        while s.0 {
            s.1 = true;
            self.turn.notify_all();
            s = self.turn.wait(s).unwrap();
        }
        s.1 = false;
    }

    /// Returns when nobody reads the terminal any more.
    fn close(&self) {
        let mut s = self.state.lock().unwrap();
        s.0 = true;
        // The reader sleeps until something happens, and a change of size is
        // something. Without the signal it looks up after `LOOK_UP`.
        #[cfg(unix)]
        let _ = signal_hook::low_level::raise(signal_hook::consts::SIGWINCH);
        drop(self.turn.wait_timeout_while(s, LOOK_UP + Duration::from_millis(10), |s| !s.1));
    }

    fn open(&self) {
        self.state.lock().unwrap().0 = false;
        self.turn.notify_all();
    }
}

const LOOK_UP: Duration = Duration::from_millis(200);

/// Reads the terminal on a thread of its own. With `asked`, the terminal still
/// owes an answer about its background, which must not be taken for keys.
fn read_terminal(tx: mpsc::Sender<Msg>, asked: bool) -> Arc<Gate> {
    let gate = Arc::new(Gate::default());
    let g = gate.clone();
    std::thread::spawn(move || {
        let mut answer = asked.then(ui::theme::Answer::default);
        // Whatever takes longer than this is not going to come.
        let give_up = Instant::now() + Duration::from_secs(10);
        let mut keys = vec![];
        loop {
            g.pass();
            let holds = answer.as_ref().is_some_and(|a| a.holds());
            // The parts of an answer arrive together.
            if event::poll(if holds { Duration::from_millis(50) } else { LOOK_UP }).unwrap_or(false) {
                if g.state.lock().unwrap().0 {
                    continue;
                }
                let Ok(e) = event::read() else { return };
                match &mut answer {
                    Some(a) => {
                        if let Some(light) = a.take(e, &mut keys) {
                            answer = None;
                            _ = tx.send(Msg::Background(Some(light)));
                        }
                    }
                    None => keys.push(e),
                }
            } else if let Some(a) = &mut answer {
                keys = a.release();
                if Instant::now() > give_up {
                    answer = None;
                }
            }
            for e in keys.drain(..) {
                if tx.send(app::keys::wrap(e)).is_err() {
                    return;
                }
            }
        }
    });
    gate
}

/// The first start in a terminal waits a moment for its answer, so that the
/// colours are right at once. Every later one draws straight away in what the
/// terminal had last time, and changes when the answer differs.
/// Returns what else arrived meanwhile.
fn first_colours(app: &mut App, rx: &mpsc::Receiver<Msg>) -> Vec<Msg> {
    let mut early = vec![];
    if app.background_known() {
        return early;
    }
    let until = Instant::now() + Duration::from_millis(40);
    let answer = loop {
        match rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
            Ok(m @ Msg::Background(_)) => break m,
            Ok(m) => early.push(m),
            Err(_) => break Msg::Background(None),
        }
    };
    app.update(answer);
    early
}

/// Hands the terminal to another program and takes it back afterwards.
fn lend<T>(app: &mut App, rx: &mpsc::Receiver<Msg>, gate: &Gate, f: impl FnOnce(&mut App) -> T) -> T {
    gate.close();
    let res = f(app);
    gate.open();
    // Discard stray terminal input from suspension, but preserve all completed background messages!
    while let Ok(m) = rx.try_recv() {
        if !matches!(m, Msg::Input(_)) {
            app.update(m);
        }
    }
    app.redraw = true;
    res
}

fn run(term: &mut ratatui::DefaultTerminal, app: &mut App, early: Vec<Msg>, rx: mpsc::Receiver<Msg>, tx: mpsc::Sender<Msg>, gate: &Gate) -> Result<()> {
    draw(term, app)?;
    app.boot();
    watch(config::config_path(), tx);
    let mut mouse = app.cfg.mouse;
    early.into_iter().for_each(|m| app.update(m));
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
        if std::mem::take(&mut app.edit_external)
            && let Err(e) = lend(app, &rx, gate, |app| open_external_editor(term, app))
        {
            app.toast(app::state::Tone::Bad, format!("$EDITOR failed: {e}"));
        }
        if let Some(p) = app.edit_file.take() {
            let res = lend(app, &rx, gate, |app| run_editor(term, app, &p));
            match res {
                Ok(()) => app.toast(app::state::Tone::Info, "The AI uses the note as it is now"),
                Err(e) => app.toast(app::state::Tone::Bad, format!("$EDITOR failed: {e}")),
            }
        }
        if let Some((prov, cmd)) = app.ai_login_cmd.take() {
            let ok = lend(app, &rx, gate, |app| run_interactive_ai_login(term, app, prov, &cmd));
            app.after_ai_login(prov, ok);
        }
        if std::mem::take(&mut app.gcloud_login_cmd) {
            let ok = lend(app, &rx, gate, |app| run_interactive_gcloud_login(term, app));
            app.after_gcloud_login(ok);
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

/// Suspends the TUI, runs an interactive AI CLI login (`agy login`, `claude auth login`,
/// `codex login`) with full terminal stdin/stdout so the user can complete browser OAuth
/// and paste any token right in their terminal, then cleanly restores `bqx`.
fn run_interactive_ai_login(
    term: &mut ratatui::DefaultTerminal,
    app: &mut App,
    prov: ai::Provider,
    cmd: &[String],
) -> Result<()> {
    let Some((prog, extra)) = cmd.split_first() else {
        anyhow::bail!("Empty login command");
    };
    leave();
    ratatui::restore();
    println!("\n=== bqx: Sign in to {} (`{}`) ===", prov.label(), cmd.join(" "));
    println!("Complete authentication in your browser and paste any code/token below if prompted.\n");
    let _ = stdout().flush();
    let status = std::process::Command::new(prog).args(extra).status();
    let ok = match &status {
        Ok(s) if s.success() => true,
        Ok(s) => {
            eprintln!("\n`{}` exited with {s}.", cmd.join(" "));
            false
        }
        Err(e) => {
            eprintln!("\nCould not run `{prog}`: {e}");
            false
        }
    };
    if ok {
        println!("\nSign-in complete — returning to bqx…");
        let _ = stdout().flush();
        std::thread::sleep(std::time::Duration::from_millis(500));
    } else {
        eprint!("Press Enter to return to bqx… ");
        let _ = std::io::stderr().flush();
        let mut _line = String::new();
        let _ = std::io::stdin().read_line(&mut _line);
    }
    *term = ratatui::init();
    enter(app.cfg.mouse)?;
    match status {
        Ok(s) if s.success() => Ok(()),
        Ok(s) => Err(anyhow::anyhow!("`{}` exited with {s}", cmd.join(" "))),
        Err(e) => Err(anyhow::anyhow!("Could not launch `{prog}`: {e}")),
    }
}

/// Suspends the TUI, runs `gcloud auth application-default login` with full terminal
/// stdin/stdout, and cleanly restores `bqx` right back to the Setup Wizard.
fn run_interactive_gcloud_login(term: &mut ratatui::DefaultTerminal, app: &mut App) -> Result<()> {
    let cmd = ["gcloud", "auth", "application-default", "login"];
    leave();
    ratatui::restore();
    println!("\n=== bqx: Sign in to Google Cloud (`{}`) ===", cmd.join(" "));
    println!("Complete authentication in your browser to enable BigQuery access.\n");
    let _ = stdout().flush();
    let status = std::process::Command::new(cmd[0]).args(&cmd[1..]).status();
    let ok = match &status {
        Ok(s) if s.success() => true,
        Ok(s) => {
            eprintln!("\n`{}` exited with {s}.", cmd.join(" "));
            false
        }
        Err(e) => {
            eprintln!("\nCould not run `gcloud`: {e}");
            false
        }
    };
    if ok {
        println!("\nGoogle Cloud sign-in complete — returning to bqx…");
        let _ = stdout().flush();
        std::thread::sleep(std::time::Duration::from_millis(500));
    } else {
        eprint!("Press Enter to return to bqx… ");
        let _ = std::io::stderr().flush();
        let mut _line = String::new();
        let _ = std::io::stdin().read_line(&mut _line);
    }
    *term = ratatui::init();
    enter(app.cfg.mouse)?;
    match status {
        Ok(s) if s.success() => Ok(()),
        Ok(s) => Err(anyhow::anyhow!("`{}` exited with {s}", cmd.join(" "))),
        Err(e) => Err(anyhow::anyhow!("Could not launch `gcloud`: {e}")),
    }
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
            // Asks first when the file was changed elsewhere.
            if app.save_linked("The same key")?.is_none() {
                return Ok(());
            }
            (p, false)
        }
        None => {
            let p = std::env::temp_dir().join(format!("bqx-edit-{}.sql", std::process::id()));
            std::fs::write(&p, &sql)?;
            (p, true)
        }
    };
    let res = run_editor(term, app, &path).and_then(|()| {
        let updated = std::fs::read_to_string(&path)?;
        if updated != sql
            && let Some(q) = app.q()
        {
            let len = q.ed.text().len();
            q.ed.replace(0..len, &updated);
            q.popup = None;
            q.ghost = None;
        }
        if let Some(q) = app.q().filter(|q| !temp && q.file_path.is_some()) {
            q.link(path.clone(), updated);
        }
        Ok(())
    });
    if temp {
        let _ = std::fs::remove_file(&path);
    }
    res
}

/// Lends the terminal to `$VISUAL`, `$EDITOR` or `vi` until it is done with a file.
fn run_editor(term: &mut ratatui::DefaultTerminal, app: &mut App, path: &std::path::Path) -> Result<()> {
    leave();
    ratatui::restore();
    let editor_cmd = std::env::var("VISUAL").or_else(|_| std::env::var("EDITOR")).unwrap_or_else(|_| "vi".into());
    let parts: Vec<&str> = editor_cmd.split_whitespace().collect();
    let (prog, extra) = parts.split_first().map_or(("vi", &[][..]), |(p, r)| (*p, r));
    let status = std::process::Command::new(prog).args(extra).arg(path).status();
    *term = ratatui::init();
    enter(app.cfg.mouse)?;
    match status {
        Ok(s) if s.success() => Ok(()),
        Ok(s) => Err(anyhow::anyhow!("{prog} exited with {s}")),
        Err(e) => Err(anyhow::anyhow!("Cannot start {prog}: {e}")),
    }
}

fn cursor_style_for(app: &mut App) -> cursor::SetCursorStyle {
    let block = app.overlay.is_none()
        && app.focus == app::state::Focus::Editor
        && app.q().is_some_and(|q| q.ed.vim.on && !q.ed.vim.typing());
    if block { cursor::SetCursorStyle::SteadyBlock } else { cursor::SetCursorStyle::SteadyBar }
}

fn draw(term: &mut ratatui::DefaultTerminal, app: &mut App) -> Result<()> {
    let mut out = stdout().lock();
    execute!(out, terminal::BeginSynchronizedUpdate)?;
    drop(out);
    term.draw(|f| ui::draw(f, app))?;
    let mut out = stdout().lock();
    execute!(out, cursor_style_for(app), terminal::EndSynchronizedUpdate)?;
    out.flush()?;
    drop(out);
    notify::progress(app.terminal_progress());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Gate, args};

    #[test]
    fn nobody_reads_the_terminal_while_another_program_has_it() {
        use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
        let (gate, reads) = (Gate::default(), AtomicU64::new(0));
        let mut leaks = 0;
        std::thread::scope(|s| {
            s.spawn(|| {
                while reads.load(SeqCst) < 1 << 40 {
                    gate.pass();
                    reads.fetch_add(1, SeqCst);
                    std::thread::yield_now();
                }
            });
            for _ in 0..50 {
                gate.close();
                let n = reads.load(SeqCst);
                std::thread::sleep(std::time::Duration::from_micros(200));
                leaks += u64::from(reads.load(SeqCst) != n);
                gate.open();
                while reads.load(SeqCst) == n {
                    std::thread::yield_now();
                }
            }
            reads.store(1 << 40, SeqCst);
        });
        assert_eq!(leaks, 0, "still reading behind a closed gate");
    }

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

    #[test]
    fn parses_two_pass_subcommands_before_and_after_flags() {
        let of = |s: &str| args(s.split_whitespace().map(String::from)).unwrap().unwrap();

        let d = of("--json doctor --live -p prod").cmd;
        assert!(matches!(d, super::SubCmd::Doctor { live: true }));

        let sd = of("schema-diff prod.ds.a stg.ds.a --fail-on-diff --json");
        assert!(matches!(sd.cmd, super::SubCmd::SchemaDiff { .. }));
        assert!(sd.fail_on_diff && sd.json);

        let chk = of("--max-usd=0.25 check checks.toml --dry-run --json");
        assert!(matches!(chk.cmd, super::SubCmd::Check { init: false, .. }));
        assert_eq!(chk.max_usd, Some(0.25));
        assert!(chk.dry_run && chk.json);

        let chk_init = of("check init custom.toml");
        assert!(matches!(chk_init.cmd, super::SubCmd::Check { init: true, path: Some(_) }));

        let q = of("query -e SELECT_1 --dest=p.d.t --replace --no-cache --json");
        assert!(matches!(q.cmd, super::SubCmd::Query));
        assert_eq!(q.dest.as_deref(), Some("p.d.t"));
        assert_eq!(q.write_disp, crate::bq::client::WriteDisposition::Truncate);
        assert!(q.no_cache && q.json);
    }
}

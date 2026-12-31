//! High-leverage BigQuery CLI workflows that go beyond legacy `bq`:
//! - `bqx diff`: dimension-matched server-side SQL/table regression diffing (reusing `grid::join`)
//! - `bqx dry-run --audit`: automated cost/partition/`SELECT *` audit
//! - `bqx spend`: FinOps spend attribution grouped by normalized SQL shape, user, or table
//! - `bqx load`: smart local Parquet/CSV/TSV/JSONL upload into BigQuery
//! - `bqx ls` / `bqx head` / `bqx show` / `bqx cancel` / `bqx wait`: thin wrappers over existing `Client` endpoints
//! - `bqx context [init]`: inspect or scaffold `.bqx/context.md` semantic memory
use crate::bq::client::{Client, RunOpts, WriteDisposition};
use crate::bq::types::{DryRun, Job, JobId, TableInfo, TableRef};
use crate::check::AT_ONCE;
use crate::cli::{OutFormat, parse_table_ref, resolve_project, write_stream_rows};
use crate::config::{self, Config};
use crate::grid::join::{self, Role};
use crate::sql::{Kind, diag, lex};
use crate::store::Store;
use crate::util;
use anyhow::{Context, Result, bail};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::Write;
use std::path::Path;

// ---- Query Cost / Partition Audit (`bqx dry-run --audit`) --------------

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct AuditFinding {
    pub severity: &'static str, // "warn" | "info"
    pub code: &'static str,
    pub message: String,
    pub suggestion: String,
}

/// Pure static + metadata audit of a dry-run query for CI and AI agents.
pub fn audit_findings(
    sql: &str,
    dry: &DryRun,
    infos: &HashMap<String, TableInfo>,
    usd_per_tib: f64,
    max_usd: f64,
) -> Vec<AuditFinding> {
    let mut out = vec![];
    let sql_lo = sql.to_ascii_lowercase();
    let after_where = sql_lo.split_once("where").map_or("", |x| x.1);
    let cost = util::cost(dry.bytes, usd_per_tib);

    // 1. Unfiltered partition column on referenced tables.
    if dry.statement == "SELECT" {
        for tr in &dry.tables {
            if let Some(info) = infos.get(&tr.full())
                && let Some((col, grain)) = &info.partition
                && info.bytes > 0
                && !after_where.contains(&col.to_ascii_lowercase())
            {
                let ty = info
                    .fields
                    .iter()
                    .find(|f| f.name.eq_ignore_ascii_case(col))
                    .map_or(crate::bq::types::Ty::Date, |f| f.ty);
                out.push(AuditFinding {
                    severity: "warn",
                    code: "unfiltered_partition",
                    message: format!("{} is partitioned by {col} ({grain}) without a WHERE filter", tr.full()),
                    suggestion: format!("Add: {}", diag::partition_predicate(col, ty)),
                });
            }
        }
    }

    // 2. SELECT * on wide/large scans.
    let toks = lex(sql);
    let code: Vec<&crate::sql::Token> = toks.iter().filter(|t| t.kind != Kind::Comment).collect();
    let has_select_star = code.windows(2).any(|w| {
        w[0].kind == Kind::Keyword
            && w[0].text(sql).eq_ignore_ascii_case("SELECT")
            && w[1].text(sql) == "*"
    });
    if has_select_star && dry.bytes > (100 << 20) && dry.fields.len() > 5 {
        out.push(AuditFinding {
            severity: "warn",
            code: "select_star",
            message: format!(
                "SELECT * reads all {} columns ({}) — BigQuery is columnar and bills per referenced column",
                dry.fields.len(),
                util::bytes(dry.bytes)
            ),
            suggestion: "Project only the columns you need instead of SELECT *".into(),
        });
    }

    // 3. Large un-aggregated scan without LIMIT.
    let has_group = code.iter().any(|t| t.kind == Kind::Keyword && t.text(sql).eq_ignore_ascii_case("GROUP"));
    let has_limit = code.iter().any(|t| t.kind == Kind::Keyword && t.text(sql).eq_ignore_ascii_case("LIMIT"));
    if dry.statement == "SELECT" && dry.bytes > (1 << 30) && !has_group && !has_limit {
        out.push(AuditFinding {
            severity: "info",
            code: "large_unbounded_scan",
            message: format!("Un-aggregated scan of {} without LIMIT", util::bytes(dry.bytes)),
            suggestion: "Add a partition filter or aggregate/limit if exploring interactively".into(),
        });
    }

    // 4. Cost above threshold or unknown cost.
    if dry.unknown {
        out.push(AuditFinding {
            severity: "warn",
            code: "unknown_cost",
            message: "BigQuery cannot determine exact scan bytes ahead of time (script or dynamic SQL)".into(),
            suggestion: "Ensure max_gb_billed is configured before running".into(),
        });
    } else if cost > max_usd {
        out.push(AuditFinding {
            severity: "warn",
            code: "over_cost_limit",
            message: format!("Estimated cost {} exceeds limit {}", util::usd(cost), util::usd(max_usd)),
            suggestion: "Filter partition columns, prune selected columns, or raise --max-usd".into(),
        });
    }

    out
}

/// Fetches table metadata (SQLite cache first, live BigQuery fallback) and audits `dry`.
pub async fn audit_query(
    sql: &str,
    dry: &DryRun,
    bq: &Client,
    usd_per_tib: f64,
    max_usd: f64,
) -> Vec<AuditFinding> {
    let store = Store::open_readonly(&config::data_dir()).ok();
    let (mut infos, mut asked) = (HashMap::new(), vec![]);
    for tr in dry.tables.iter().take(6) {
        match store.as_ref().and_then(|s| s.cache_get::<TableInfo>(&format!("ti/{}", tr.full()))) {
            Some(info) => _ = infos.insert(tr.full(), info),
            None => asked.push(async { Some((tr.full(), bq.table(tr).await.ok()?)) }),
        }
    }
    infos.extend(futures::future::join_all(asked).await.into_iter().flatten());
    audit_findings(sql, dry, &infos, usd_per_tib, max_usd)
}

// ---- `bqx diff` (Server-Side SQL/Table Regression Diffing) -------------

#[derive(Default)]
pub struct DiffOpts {
    pub a: String,
    pub b: String,
    pub by: Vec<String>,
    pub project: Option<String>,
    pub location: Option<String>,
    pub max_usd: Option<f64>,
    pub limit: u64,
    pub sql_only: bool,
    pub fail_on_diff: bool,
    pub yes: bool,
    pub json: bool,
}

/// Resolves a `bqx diff` operand: `.sql` file path -> file SQL, raw SELECT/WITH -> SQL,
/// or BigQuery table reference (`proj.ds.tbl` / `proj:ds.tbl`) -> `SELECT * FROM \`...\``.
pub fn resolve_diff_operand(raw: &str, fallback_project: Option<&str>) -> Result<(String, String)> {
    let trimmed = raw.trim();
    let p = Path::new(trimmed);
    if p.is_file() {
        let sql = std::fs::read_to_string(p).with_context(|| format!("Could not read {}", p.display()))?;
        let cleaned = sql.trim().trim_end_matches(';').to_string();
        anyhow::ensure!(!cleaned.is_empty(), "SQL file is empty: {}", p.display());
        return Ok((p.display().to_string(), cleaned));
    }
    let up = trimmed.to_ascii_uppercase();
    if up.starts_with("SELECT ") || up.starts_with("SELECT\n") || up.starts_with("WITH ") || up.starts_with("WITH\n") || trimmed.starts_with('(') {
        return Ok((util::one_line(trimmed, 42), trimmed.trim_end_matches(';').to_string()));
    }
    let tr = parse_table_ref(trimmed, fallback_project)?;
    let full = tr.full();
    Ok((full.clone(), format!("SELECT * FROM `{full}`")))
}

/// Applies explicit `--by col1,col2` key overrides to `join::Shared` columns.
pub fn apply_by_keys(cols: &mut [join::Shared], by: &[String]) -> Result<()> {
    if by.is_empty() {
        return Ok(());
    }
    let want: Vec<String> = by.iter().map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty()).collect();
    for w in &want {
        if !cols.iter().any(|c| c.b.name.eq_ignore_ascii_case(w)) {
            let avail: Vec<&str> = cols.iter().map(|c| c.b.name.as_str()).collect();
            bail!("--by column '{w}' not found in both queries (shared columns: {})", avail.join(", "));
        }
    }
    for c in cols.iter_mut() {
        if want.iter().any(|w| c.b.name.eq_ignore_ascii_case(w)) {
            c.role = Role::Match;
        } else if c.role == Role::Match {
            c.role = Role::Compare;
        }
    }
    Ok(())
}

pub fn run_diff(cfg: &Config, d: DiffOpts) -> Result<()> {
    let project = resolve_project(d.project.clone(), cfg)?;
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build()?;
    rt.block_on(async { diff(&Client::new()?, cfg, &project, d).await })
}

async fn diff(bq: &Client, cfg: &Config, project: &str, d: DiffOpts) -> Result<()> {
    let (name_a, sql_a) = resolve_diff_operand(&d.a, Some(project))?;
    let (name_b, sql_b) = resolve_diff_operand(&d.b, Some(project))?;

    let opts = RunOpts {
        params: vec![],
        location: d.location.or_else(|| cfg.location.clone()),
        max_bytes: (cfg.max_gb_billed > 0.0).then_some((cfg.max_gb_billed * (1u64 << 30) as f64) as u64),
        slice: false,
        no_cache: false,
    };
    // Step 1: Parallel free $0 dry-runs to read schemas of both sides.
    let (dry_a, dry_b) = tokio::try_join!(
        bq.dry_run(project, &sql_a, &opts),
        bq.dry_run(project, &sql_b, &opts)
    )?;
    let (mut shared, notes) = join::columns(&dry_a.fields, &dry_b.fields);
    anyhow::ensure!(!shared.is_empty(), "No shared named columns between A and B to compare");
    apply_by_keys(&mut shared, &d.by)?;

    let base_diff_sql = join::sql((&name_a, &sql_a), (&name_b, &sql_b), &shared);
    if d.sql_only {
        println!("{base_diff_sql}");
        return Ok(());
    }
    // Always emit `totals` even when 0 rows differ (identical tables) by left-joining
    // the 1-row summary CTE onto the differing rows, with zero extra BigQuery scans.
    let diff_sql = base_diff_sql.replace(
        "\nselect\n  *,\n  (\n    select as struct\n      countif(change = 'added') as added,\n      countif(change = 'removed') as removed,\n      countif(change = 'changed') as changed,\n      countif(change = 'same') as same\n    from marked\n  ) as totals\nfrom marked\nwhere change != 'same'",
        "\n, __totals as (\n  select\n    1 as __k,\n    struct(\n      countif(change = 'added') as added,\n      countif(change = 'removed') as removed,\n      countif(change = 'changed') as changed,\n      countif(change = 'same') as same\n    ) as totals\n  from marked\n)\n, __diffs as (\n  select 1 as __k, * from marked where change != 'same'",
    );
    let diff_sql = if diff_sql != base_diff_sql {
        format!("{diff_sql}\n)\nselect __diffs.* except(__k), __totals.totals\nfrom __totals left join __diffs using(__k)")
    } else {
        base_diff_sql
    };

    // Step 2: Dry-run generated comparison query & enforce cost guard.
    let dry_cmp = bq.dry_run(project, &diff_sql, &opts).await?;
    let cost = util::cost(dry_cmp.bytes, cfg.usd_per_tib);
    cost_guard("Diff query", dry_cmp.bytes, dry_cmp.unknown, cfg, d.max_usd, d.yes)?;

    // Step 3: Run diff query and collect totals + top diff rows.
    let want = d.limit.clamp(1, 5_000);
    let (_, first) = bq.start_wait(project, &diff_sql, &opts, want).await?;
    let f = first.frame;
    let (mut added, mut removed, mut changed, mut same) = (0u64, 0u64, 0u64, 0u64);
    if f.len > 0
        && let Some(ti) = f.fields.iter().position(|c| c.name == "totals")
        && let Ok(v) = serde_json::from_str::<Value>(&f.text(ti, 0))
    {
        let get = |k: &str| v[k].as_u64().or_else(|| v[k].as_str().and_then(|s| s.parse().ok())).unwrap_or(0);
        added = get("added");
        removed = get("removed");
        changed = get("changed");
        same = get("same");
    }
    let change_col = f.fields.iter().position(|c| c.name == "change");
    let real_rows: Vec<u32> = (0..f.len)
        .filter(|&r| change_col.is_none_or(|ci| !f.cols[ci].is_null(r)))
        .take(want as usize)
        .map(|r| r as u32)
        .collect();
    let rows_equal = added == 0 && removed == 0 && changed == 0 && real_rows.is_empty();
    // A column that only one side has, or that could not be compared, is a difference.
    let equal = rows_equal && notes.is_empty();
    let keys: Vec<String> = shared.iter().filter(|c| c.role == Role::Match).map(|c| c.b.name.clone()).collect();

    // Build compact diff rows excluding internal `totals` struct column.
    let keep_cols: Vec<usize> = (0..f.fields.len()).filter(|&i| f.fields[i].name != "totals").collect();
    let slim = f.take(&keep_cols, &real_rows);

    if d.json {
        let a_usd = util::cost(dry_a.bytes, cfg.usd_per_tib);
        let b_usd = util::cost(dry_b.bytes, cfg.usd_per_tib);
        let cost_delta_pct = if dry_a.bytes > 0 {
            Some(((dry_b.bytes as f64 - dry_a.bytes as f64) / dry_a.bytes as f64 * 1000.0).round() / 10.0)
        } else {
            None
        };
        #[derive(Serialize)]
        struct DiffJsonOut<'a> {
            ok: bool,
            equal: bool,
            a: &'a str,
            b: &'a str,
            a_bytes: u64,
            b_bytes: u64,
            a_estimated_usd: f64,
            b_estimated_usd: f64,
            cost_delta_pct: Option<f64>,
            keys: &'a [String],
            added: u64,
            removed: u64,
            changed: u64,
            same: u64,
            bytes: u64,
            estimated_usd: f64,
            notes: &'a [String],
            diffs: crate::cli::FrameJsonRows<'a>,
        }
        let payload = DiffJsonOut {
            ok: true,
            equal,
            a: &name_a,
            b: &name_b,
            a_bytes: dry_a.bytes,
            b_bytes: dry_b.bytes,
            a_estimated_usd: (a_usd * 1_000_000.0).round() / 1_000_000.0,
            b_estimated_usd: (b_usd * 1_000_000.0).round() / 1_000_000.0,
            cost_delta_pct,
            keys: &keys,
            added,
            removed,
            changed,
            same,
            bytes: dry_cmp.bytes,
            estimated_usd: (cost * 1_000_000.0).round() / 1_000_000.0,
            notes: &notes,
            diffs: crate::cli::FrameJsonRows::new(&slim, None),
        };
        let mut w = std::io::BufWriter::new(std::io::stdout().lock());
        serde_json::to_writer_pretty(&mut w, &payload)?;
        w.write_all(b"\n")?;
        w.flush()?;
    } else {
        let a_usd = util::cost(dry_a.bytes, cfg.usd_per_tib);
        let b_usd = util::cost(dry_b.bytes, cfg.usd_per_tib);
        let pct_s = if dry_a.bytes > 0 {
            format!(" ({:+.1}%)", (dry_b.bytes as f64 - dry_a.bytes as f64) / dry_a.bytes as f64 * 100.0)
        } else {
            String::new()
        };
        println!("Diff: {name_a}  →  {name_b}");
        println!(
            "Cost: {} ({})  →  {} ({}){pct_s}",
            util::usd(a_usd),
            util::bytes(dry_a.bytes),
            util::usd(b_usd),
            util::bytes(dry_b.bytes)
        );
        println!("Keys: {}", if keys.is_empty() { "(totals only)".into() } else { keys.join(", ") });
        println!(
            "Summary: +{added} added  -{removed} removed  ~{changed} changed  ={same} same  ({} · ~{})",
            util::bytes(dry_cmp.bytes),
            util::usd(cost)
        );
        for n in &notes {
            println!("Note: {n}");
        }
        if equal {
            println!("\n✓ Identical — no differences found.");
        } else if rows_equal {
            println!("\nThe rows are the same in the columns that were compared, but not all were.");
        } else {
            println!();
            let mut out = std::io::stdout().lock();
            let hdr: Vec<&str> = slim.fields.iter().map(|c| c.name.as_str()).collect();
            writeln!(out, "{}", hdr.join("\t"))?;
            write_stream_rows(&mut out, &slim, OutFormat::Tsv)?;
        }
    }
    if d.fail_on_diff && !equal {
        bail!("Differences found (+{added} -{removed} ~{changed}{})", if notes.is_empty() { "" } else { ", and in the columns" });
    }
    Ok(())
}

// ---- `bqx ls` (Live Projects / Datasets / Tables / Jobs) ---------------

#[allow(clippy::too_many_arguments)]
pub fn run_ls(
    cfg: &Config,
    target: Option<&str>,
    jobs: bool,
    all_users: bool,
    status: Option<&str>,
    project: Option<String>,
    limit: usize,
    as_json: bool,
) -> Result<()> {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    rt.block_on(async move {
        let bq = Client::new()?;
        if jobs {
            let proj = resolve_project(project.or_else(|| target.map(String::from)), cfg)?;
            let (mut list, _) = bq.jobs(&proj, all_users, None, limit.clamp(1, 500) as u32).await?;
            if let Some(st) = status {
                let st_lo = st.to_ascii_lowercase();
                list.retain(|j| match st_lo.as_str() {
                    "running" | "pending" => j.running(),
                    "failed" | "error" => j.error.is_some(),
                    "done" | "ok" => !j.running() && j.error.is_none(),
                    _ => true,
                });
            }
            list.truncate(limit.max(1));
            if as_json {
                let items: Vec<Value> = list
                    .iter()
                    .map(|j| {
                        json!({
                            "id": j.id.id,
                            "project": j.id.project,
                            "location": j.id.location,
                            "state": j.state,
                            "user": j.user,
                            "statement": j.statement,
                            "bytes_billed": j.billed,
                            "estimated_usd": util::cost(j.billed.max(0) as u64, cfg.usd_per_tib),
                            "cache_hit": j.cache_hit,
                            "error": j.error,
                            "sql": util::one_line(&j.sql, 200),
                        })
                    })
                    .collect();
                println!("{}", serde_json::to_string_pretty(&json!({ "ok": true, "project": proj, "jobs": items }))?);
            } else {
                for j in &list {
                    let st = if j.error.is_some() { "FAIL" } else if j.running() { "RUN " } else { "DONE" };
                    let sz = util::bytes(j.billed.max(0) as u64);
                    println!("{st}  {:<36}  {:>9}  {}", util::fit(&j.id.id, 36), sz, util::one_line(&j.sql, 68));
                }
            }
            return Ok(());
        }

        // No target & no --project -> list projects; single segment -> datasets; proj.ds -> tables.
        let clean = target.map(|s| s.trim().trim_matches('`').replace(':', "."));
        match clean.as_deref() {
            None if project.is_none() => {
                let projs = bq.projects().await?;
                if as_json {
                    println!("{}", serde_json::to_string_pretty(&json!({ "ok": true, "projects": projs }))?);
                } else {
                    for p in projs {
                        println!("{p}");
                    }
                }
            }
            Some(s) if s.contains('.') => {
                let (p, d) = s.split_once('.').unwrap();
                let ts = bq.tables_limit(p, d, Some(limit.max(1))).await?;
                if as_json {
                    let items: Vec<Value> = ts
                        .iter()
                        .map(|t| json!({"table": format!("{p}.{d}.{}", t.id), "id": t.id, "kind": t.kind, "rows": t.rows, "bytes": t.bytes}))
                        .collect();
                    println!("{}", serde_json::to_string_pretty(&json!({ "ok": true, "dataset": format!("{p}.{d}"), "tables": items }))?);
                } else {
                    for t in ts {
                        println!("{:<48} {:<10}", t.id, t.kind);
                    }
                }
            }
            other => {
                let proj = other.map(String::from).or(project).unwrap();
                let dss = bq.datasets_limit(&proj, Some(limit.max(1))).await?;
                if as_json {
                    let items: Vec<Value> = dss.iter().map(|d| json!({"dataset": format!("{proj}.{}", d.id), "id": d.id, "location": d.location})).collect();
                    println!("{}", serde_json::to_string_pretty(&json!({ "ok": true, "project": proj, "datasets": items }))?);
                } else {
                    for d in dss {
                        println!("{:<40} {}", d.id, d.location);
                    }
                }
            }
        }
        Ok(())
    })
}

// ---- `bqx head` (Zero-Cost Free Table Preview) -------------------------

pub fn run_head(
    cfg: &Config,
    table: &str,
    project: Option<String>,
    rows: u64,
    start_row: u64,
    format: OutFormat,
    as_json: bool,
) -> Result<()> {
    let fallback = resolve_project(project, cfg).ok();
    let tr = parse_table_ref(table, fallback.as_deref())?;
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    rt.block_on(async move {
        let bq = Client::new()?;
        let want = rows.clamp(1, 10_000);
        let (info, rows) = bq.table_with_rows(&tr, start_row, want).await?;
        let (frame, total) = rows?;
        if as_json || format == OutFormat::Json {
            #[derive(Serialize)]
            struct HeadJsonOut<'a> {
                ok: bool,
                table: String,
                start_row: u64,
                returned_rows: usize,
                total_rows: u64,
                rows: crate::cli::FrameJsonRows<'a>,
            }
            let payload = HeadJsonOut {
                ok: true,
                table: tr.full(),
                start_row,
                returned_rows: frame.len,
                total_rows: total.max(info.rows),
                rows: crate::cli::FrameJsonRows::new(&frame, None),
            };
            let mut w = std::io::BufWriter::new(std::io::stdout().lock());
            serde_json::to_writer_pretty(&mut w, &payload)?;
            w.write_all(b"\n")?;
            w.flush()?;
        } else {
            let mut out = std::io::BufWriter::new(std::io::stdout().lock());
            if format == OutFormat::Csv {
                let mut w = csv::WriterBuilder::new().from_writer(vec![]);
                w.write_record(frame.fields.iter().map(|f| f.name.as_str()))?;
                out.write_all(&w.into_inner()?)?;
            } else if format == OutFormat::Tsv {
                let names: Vec<&str> = frame.fields.iter().map(|f| f.name.as_str()).collect();
                writeln!(out, "{}", names.join("\t"))?;
            }
            write_stream_rows(&mut out, &frame, format)?;
            out.flush()?;
        }
        Ok(())
    })
}

// ---- `bqx show` / `bqx cancel` / `bqx wait` ----------------------------

/// Parses a BigQuery job identifier: `project:location.job_id`, `location:job_id`, or plain `job_id`.
pub fn parse_job_id(raw: &str, fallback_project: &str, fallback_location: Option<&str>) -> JobId {
    let s = raw.trim();
    if let Some((proj, rest)) = s.split_once(':') {
        if let Some((loc, id)) = rest.split_once('.') {
            return JobId { project: proj.into(), location: loc.into(), id: id.into() };
        }
        return JobId { project: fallback_project.into(), location: proj.into(), id: rest.into() };
    }
    JobId {
        project: fallback_project.into(),
        location: fallback_location.unwrap_or("US").into(),
        id: s.into(),
    }
}

pub fn run_show(
    cfg: &Config,
    target: &str,
    is_job: bool,
    ddl_only: bool,
    project: Option<String>,
    location: Option<String>,
    as_json: bool,
) -> Result<()> {
    let fallback_proj = resolve_project(project.clone(), cfg).ok();
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    rt.block_on(async move {
        let bq = Client::new()?;
        if is_job {
            let proj = fallback_proj.context("Job inspection needs --project or configured gcloud project")?;
            let jid = parse_job_id(target, &proj, location.as_deref().or(cfg.location.as_deref()));
            let j = bq.job(&jid).await?;
            let children = if j.statement == "SCRIPT" {
                bq.child_jobs(&jid.project, &jid.id).await.unwrap_or_default()
            } else {
                vec![]
            };
            if as_json {
                let stages: Vec<Value> = j
                    .stages
                    .iter()
                    .map(|s| json!({"name": s.name, "status": s.status, "read_rows": s.read, "written_rows": s.written, "slot_ms": s.slot_ms}))
                    .collect();
                let kids: Vec<Value> = children
                    .iter()
                    .map(|c| json!({"id": c.id.id, "statement": c.statement, "bytes_billed": c.billed, "error": c.error, "sql": util::one_line(&c.sql, 200)}))
                    .collect();
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "ok": j.error.is_none(),
                        "id": j.id.id,
                        "project": j.id.project,
                        "location": j.id.location,
                        "state": j.state,
                        "user": j.user,
                        "statement": j.statement,
                        "bytes_processed": j.bytes,
                        "bytes_billed": j.billed,
                        "estimated_usd": util::cost(j.billed.max(0) as u64, cfg.usd_per_tib),
                        "slot_ms": j.slot_ms,
                        "cache_hit": j.cache_hit,
                        "dest": j.dest.as_ref().map(TableRef::full),
                        "error": j.error,
                        "sql": j.sql,
                        "stages": stages,
                        "child_jobs": kids,
                    }))?
                );
            } else {
                println!("Job:       {}:{}.{}", j.id.project, j.id.location, j.id.id);
                println!("State:     {}  (user: {})", j.state, j.user);
                println!(
                    "Billed:    {} (~{})  ·  slot_ms: {}  ·  cache: {}",
                    util::bytes(j.billed.max(0) as u64),
                    util::usd(util::cost(j.billed.max(0) as u64, cfg.usd_per_tib)),
                    j.slot_ms,
                    j.cache_hit
                );
                if let Some(dest) = &j.dest {
                    println!("Dest:      {}", dest.full());
                }
                if let Some(err) = &j.error {
                    println!("Error:     {err}");
                }
                if !j.sql.is_empty() {
                    println!("\nSQL:\n{}", j.sql);
                }
                if !children.is_empty() {
                    println!("\nChild statements ({}):", children.len());
                    for c in &children {
                        println!("  - [{}] {} ({})", c.statement, util::one_line(&c.sql, 72), util::bytes(c.billed.max(0) as u64));
                    }
                }
            }
            return Ok(());
        }

        // Dataset vs Table: `project:dataset` or `project.dataset` (2 segments) -> try dataset
        // and fallback table concurrently so `dataset.table` never pays a sequential 404 RTT.
        let norm = target.trim().trim_matches('`').replace(':', ".");
        let segs: Vec<&str> = norm.split('.').filter(|s| !s.is_empty()).collect();
        let mut prefetched_table: Option<(TableRef, Result<TableInfo>)> = None;
        if segs.len() == 2 && project.is_none() && !ddl_only {
            let tr_guess = parse_table_ref(target, fallback_proj.as_deref()).ok();
            let (ds_res, tbl_res) = match &tr_guess {
                Some(tr) => {
                    let (d, t) = tokio::join!(bq.dataset(segs[0], segs[1]), bq.table(tr));
                    (d, Some(t))
                }
                None => (bq.dataset(segs[0], segs[1]).await, None),
            };
            if let Ok(ds) = ds_res {
                if as_json {
                    println!("{}", serde_json::to_string_pretty(&ds)?);
                } else {
                    println!("Dataset:  {}.{}", segs[0], segs[1]);
                    println!("Location: {}", ds["location"].as_str().unwrap_or("–"));
                    if let Some(desc) = ds["description"].as_str().filter(|s| !s.is_empty()) {
                        println!("Notes:    {desc}");
                    }
                    if let Some(exp) = ds["defaultTableExpirationMs"].as_str() {
                        println!("Default table TTL (ms): {exp}");
                    }
                }
                return Ok(());
            }
            if let (Some(tr), Some(res)) = (tr_guess, tbl_res) {
                prefetched_table = Some((tr, res));
            }
        }

        let (tr, info) = match prefetched_table {
            Some((tr, res)) => (tr, res?),
            None => {
                let tr = parse_table_ref(target, fallback_proj.as_deref())?;
                let info = bq.table(&tr).await?;
                (tr, info)
            }
        };
        if ddl_only {
            if let Some(vsql) = &info.view_sql {
                println!("{vsql}");
                return Ok(());
            }
            bail!("{} ({}) does not have a view SQL definition", tr.full(), info.kind);
        }
        if as_json {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "ok": true,
                    "table": tr.full(),
                    "kind": info.kind,
                    "rows": info.rows,
                    "bytes": info.bytes,
                    "location": info.location,
                    "description": info.description,
                    "partition": info.partition,
                    "clustering": info.clustering,
                    "view_sql": info.view_sql,
                    "fields": info.fields.iter().map(|f| json!({"name": f.name, "type": f.type_label()})).collect::<Vec<_>>(),
                }))?
            );
        } else {
            println!("{} ({}) · {} rows · {}", tr.full(), info.kind, util::count(info.rows), util::bytes(info.bytes));
            if let Some((col, g)) = &info.partition {
                println!("Partition:  {col} ({g})");
            }
            if !info.clustering.is_empty() {
                println!("Clustering: {}", info.clustering.join(", "));
            }
            if let Some(vsql) = &info.view_sql {
                println!("\nVIEW SQL:\n{vsql}");
            }
            println!("\nCOLUMNS ({}):", info.fields.len());
            for f in &info.fields {
                println!("  {:<32} {}", f.name, f.type_label());
            }
        }
        Ok(())
    })
}

pub fn run_cancel(cfg: &Config, raw_job: &str, project: Option<String>, location: Option<String>, as_json: bool) -> Result<()> {
    let proj = resolve_project(project, cfg)?;
    let jid = parse_job_id(raw_job, &proj, location.as_deref().or(cfg.location.as_deref()));
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    rt.block_on(async move {
        let bq = Client::new()?;
        bq.cancel(&jid).await?;
        if as_json {
            println!("{}", serde_json::to_string_pretty(&json!({"ok": true, "cancelled": jid.id, "project": jid.project, "location": jid.location}))?);
        } else {
            println!("Cancelled job {}:{}.{}", jid.project, jid.location, jid.id);
        }
        Ok(())
    })
}

pub fn run_wait(cfg: &Config, raw_job: &str, project: Option<String>, location: Option<String>, as_json: bool) -> Result<()> {
    let proj = resolve_project(project, cfg)?;
    let jid = parse_job_id(raw_job, &proj, location.as_deref().or(cfg.location.as_deref()));
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    rt.block_on(async move {
        let bq = Client::new()?;
        let mut job = bq.job(&jid).await?;
        if job.running() && job.kind == "QUERY" {
            let _ = bq.wait_done(&jid).await;
            job = bq.job(&jid).await?;
        }
        let mut wait_ms = 200u64;
        while job.running() {
            tokio::time::sleep(std::time::Duration::from_millis(wait_ms)).await;
            wait_ms = (wait_ms * 2).min(1500);
            job = bq.job(&jid).await?;
        }
        let cost = util::cost(job.billed.max(0) as u64, cfg.usd_per_tib);
        if as_json {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "ok": job.error.is_none(),
                    "id": job.id.id,
                    "state": job.state,
                    "bytes_billed": job.billed,
                    "estimated_usd": cost,
                    "error": job.error,
                }))?
            );
        } else {
            println!("Job {} finished: {} · {} (~{})", job.id.id, job.state, util::bytes(job.billed.max(0) as u64), util::usd(cost));
        }
        if let Some(e) = job.error {
            bail!("{e}");
        }
        Ok(())
    })
}

// ---- `bqx spend` (FinOps Spend Grouped by Shape / User / Table) --------

#[derive(Clone, Debug, Serialize)]
pub struct SpendBucket {
    pub key: String,
    pub runs: usize,
    pub bytes_billed: u64,
    pub estimated_usd: f64,
    pub slot_sec: f64,
    pub sample_sql: String,
}

/// Pure FinOps aggregator over BigQuery job records, grouped by `shape`, `user`, or `table`.
pub fn aggregate_spend(jobs: &[Job], by: &str, usd_per_tib: f64) -> Vec<SpendBucket> {
    let mut map: HashMap<String, SpendBucket> = HashMap::new();
    for j in jobs {
        if j.billed <= 0 {
            continue;
        }
        let billed = j.billed as u64;
        let slot_sec = j.slot_ms.max(0) as f64 / 1000.0;
        let keys: Vec<(String, String)> = match by {
            "user" => vec![(if j.user.is_empty() { "(unknown)".into() } else { j.user.clone() }, util::one_line(&j.sql, 100))],
            "table" => {
                if j.tables.is_empty() {
                    vec![("(no table)".into(), util::one_line(&j.sql, 100))]
                } else {
                    j.tables.iter().map(|t| (t.full(), util::one_line(&j.sql, 100))).collect()
                }
            }
            _ => {
                let fp = format!("{:016x}", crate::sql::shape(&j.sql));
                vec![(fp, util::one_line(crate::sql::skip_comments(&j.sql), 100))]
            }
        };
        for (k, sample) in keys {
            let e = map.entry(k.clone()).or_insert_with(|| SpendBucket {
                key: if by == "shape" { sample.clone() } else { k },
                runs: 0,
                bytes_billed: 0,
                estimated_usd: 0.0,
                slot_sec: 0.0,
                sample_sql: sample,
            });
            e.runs += 1;
            e.bytes_billed += billed;
            e.slot_sec += slot_sec;
        }
    }
    let mut out: Vec<SpendBucket> = map
        .into_values()
        .map(|mut b| {
            let c = util::cost(b.bytes_billed, usd_per_tib);
            b.estimated_usd = (c * 10_000.0).round() / 10_000.0;
            b.slot_sec = (b.slot_sec * 10.0).round() / 10.0;
            b
        })
        .collect();
    out.sort_by(|a, b| b.bytes_billed.cmp(&a.bytes_billed).then_with(|| b.runs.cmp(&a.runs)));
    out
}

pub fn run_spend(
    cfg: &Config,
    project: Option<String>,
    days: u64,
    by: &str,
    all_users: bool,
    limit: usize,
    as_json: bool,
) -> Result<()> {
    let proj = resolve_project(project, cfg)?;
    let by_norm = match by.to_ascii_lowercase().as_str() {
        "user" | "users" => "user",
        "table" | "tables" => "table",
        "shape" | "query" | "queries" => "shape",
        other => bail!("Unknown --by '{other}'. Use shape, user, or table"),
    };
    let since_ms = util::now_ms().saturating_sub((days.max(1) as i64) * 86_400_000);
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    rt.block_on(async move {
        let bq = Client::new()?;
        let mut all_jobs = vec![];
        let mut page = None;
        for _ in 0..8 {
            let (batch, next) = bq.jobs_since(&proj, all_users, page, 500, since_ms).await?;
            all_jobs.extend(batch);
            page = next;
            if page.is_none() || all_jobs.len() >= 3_000 {
                break;
            }
        }
        let total_bytes: u64 = all_jobs.iter().map(|j| j.billed.max(0) as u64).sum();
        let total_usd = util::cost(total_bytes, cfg.usd_per_tib);
        let mut buckets = aggregate_spend(&all_jobs, by_norm, cfg.usd_per_tib);
        buckets.truncate(limit.max(1));

        if as_json {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "ok": true,
                    "project": proj,
                    "days": days,
                    "grouped_by": by_norm,
                    "jobs_scanned": all_jobs.len(),
                    "total_bytes_billed": total_bytes,
                    "total_estimated_usd": (total_usd * 10_000.0).round() / 10_000.0,
                    "buckets": buckets,
                }))?
            );
        } else {
            println!(
                "BigQuery spend for {proj} (last {days}d · {} jobs · {} · ~{}) grouped by {by_norm}:\n",
                all_jobs.len(),
                util::bytes(total_bytes),
                util::usd(total_usd)
            );
            println!("{:>9}  {:>9}  {:>5}  GROUP", "EST USD", "BILLED", "RUNS");
            for b in &buckets {
                println!("{:>9}  {:>9}  {:>5}  {}", util::usd(b.estimated_usd), util::bytes(b.bytes_billed), b.runs, util::fit(&b.key, 84));
            }
        }
        Ok(())
    })
}

// ---- `bqx load` (Smart Local Parquet/CSV/TSV/JSONL Upload) -------------

#[allow(clippy::too_many_arguments)]
pub fn run_load(
    cfg: &Config,
    file: &Path,
    dest_raw: &str,
    project: Option<String>,
    location: Option<String>,
    disp: WriteDisposition,
    skip_rows: Option<u32>,
    allow_write: bool,
    as_json: bool,
) -> Result<()> {
    anyhow::ensure!(file.is_file(), "Local file not found: {}", file.display());
    let proj = resolve_project(project, cfg)?;
    let dest = parse_table_ref(dest_raw, Some(&proj))?;
    if cfg.read_only_guard && !allow_write {
        let msg = format!(
            "Blocked by read_only_guard: loading {} into {} ({}) writes data. Pass --allow-write to permit.",
            file.display(),
            dest.full(),
            disp.api()
        );
        if as_json {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "ok": false,
                    "blocked": "read_only_guard",
                    "destination": dest.full(),
                    "write_disposition": disp.api(),
                    "error": msg,
                }))?
            );
        }
        anyhow::bail!("{msg}");
    }
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
    rt.block_on(async move {
        let bq = Client::new()?;
        let job = bq
            .load_file(&proj, &dest, file, disp, skip_rows, location.as_deref().or(cfg.location.as_deref()))
            .await?;
        let info = bq.table(&dest).await.ok();
        if as_json {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "ok": true,
                    "job_id": job.id.id,
                    "source": file,
                    "destination": dest.full(),
                    "write_disposition": disp.api(),
                    "table_rows": info.as_ref().map(|i| i.rows),
                    "table_bytes": info.as_ref().map(|i| i.bytes),
                }))?
            );
        } else {
            let extra = info
                .map(|i| format!(" ({} total rows · {})", util::count(i.rows), util::bytes(i.bytes)))
                .unwrap_or_default();
            println!("Loaded {} → {} [{}]{extra}", file.display(), dest.full(), disp.label());
        }
        Ok(())
    })
}

// ---- `bqx context [init]` ----------------------------------------------

pub fn run_context(cfg: &Config, init: bool, about: Option<&str>, as_json: bool) -> Result<()> {
    if init {
        let cwd = std::env::current_dir()?;
        let path = crate::context::init(&cwd)?;
        if as_json {
            println!("{}", serde_json::to_string_pretty(&json!({"ok": true, "path": path}))?);
        } else {
            println!("Initialized team context at {}", path.display());
        }
        return Ok(());
    }
    let notes = crate::knowledge::Bundle::load(&crate::util::expand_home(&cfg.knowledge_dir), &cfg.projects());
    if let Some(about) = about {
        let found = notes.find(about);
        if as_json {
            let all: Vec<_> = found.iter().map(|n| json!({"path": n.path, "type": n.kind, "title": n.title, "project": n.project, "description": n.description, "resource": n.resource, "tags": n.tags, "text": n.body})).collect();
            println!("{}", serde_json::to_string_pretty(&json!({"ok": true, "about": about, "notes": all}))?);
        } else if found.is_empty() {
            println!("No note about {about} in {}", notes.dir.display());
        }
        for n in found.iter().filter(|_| !as_json) {
            let what = if n.description.is_empty() { String::new() } else { format!("{}\n\n", n.description) };
            println!("# {} ({})\n\n{what}{}\n", n.title, n.path.display(), n.body);
        }
        return Ok(());
    }
    let loaded = crate::context::load();
    if as_json {
        let all: Vec<_> = notes.notes.iter().map(|n| json!({"title": n.title, "type": n.kind, "project": n.project, "about": n.line()})).collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "ok": true,
                "sources": loaded.sources,
                "context": loaded.text,
                "knowledge_dir": notes.dir,
                "notes": all,
            }))?
        );
        return Ok(());
    }
    if loaded.sources.is_empty() {
        println!("No .bqx/context.md or ~/.config/bqx/context.md found.\nRun `bqx context init` to create one for this repo.");
    } else {
        for s in &loaded.sources {
            println!("# source: {}", s.display());
        }
        println!("\n{}", loaded.text);
    }
    if !notes.notes.is_empty() {
        println!("\nNOTES in {} (`bqx context <table or term>` shows one):", notes.dir.display());
        let w = notes.notes.iter().map(|n| n.title.chars().count()).max().unwrap_or(0).min(40);
        let p = notes.notes.iter().map(|n| n.project.chars().count()).max().unwrap_or(0).min(30);
        for n in &notes.notes {
            println!("  {:<p$}  {:<w$}  {}", n.project, n.title, n.line());
        }
    }
    Ok(())
}

// ---- `bqx lineage` (Table Upstream/Downstream Dependencies) ------------

pub fn run_lineage(cfg: &Config, table: &str, project: Option<String>, days: u64, as_json: bool) -> Result<()> {
    let proj = resolve_project(project, cfg)?;
    let tr = parse_table_ref(table, Some(&proj))?;
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    rt.block_on(async move {
        let bq = Client::new()?;
        let lin = bq.table_lineage(&proj, &tr, days).await?;
        if as_json {
            println!("{}", serde_json::to_string_pretty(&json!({"ok": true, "lineage": lin}))?);
        } else {
            println!("Lineage for {} ({})\n", lin.table, lin.kind);
            if !lin.upstream_tables.is_empty() {
                println!("UPSTREAM TABLES ({}):", lin.upstream_tables.len());
                for u in &lin.upstream_tables {
                    println!("  ← {u}");
                }
                println!();
            }
            println!("DOWNSTREAM VIEWS IN DATASET ({}):", lin.downstream_views.len());
            if lin.downstream_views.is_empty() {
                println!("  (none found)");
            } else {
                for v in &lin.downstream_views {
                    println!("  → {}", v.table);
                }
            }
            println!("\nFREQUENT QUERIES (LAST {days}d · {}):", lin.frequent_queries.len());
            if lin.frequent_queries.is_empty() {
                println!("  (none found)");
            } else {
                for q in &lin.frequent_queries {
                    println!("  {:>3}×  {:>9}  {}", q.runs, util::bytes(q.bytes_billed), util::fit(&q.sample_sql, 80));
                }
            }
        }
        Ok(())
    })
}

// ---- `bqx dashboard snapshot` (Headless Execution + Alert Checks) ------

/// Lets a command run that nobody is asked about. `--max-usd` always holds; the
/// limit of the settings gives way to `--yes`. An unknown cost is above any limit.
pub fn cost_guard(what: &str, bytes: u64, unknown: bool, cfg: &Config, max_usd: Option<f64>, yes: bool) -> Result<()> {
    let limit = max_usd.unwrap_or(cfg.confirm_above_usd);
    let usd = util::cost(bytes, cfg.usd_per_tib);
    if (yes && max_usd.is_none()) || (!unknown && usd <= limit) {
        return Ok(());
    }
    if unknown {
        bail!("{what} has an unknown cost (scripts or dynamic SQL). Pass --yes, without --max-usd, to run it anyway");
    }
    bail!("{what} scans {} (~{}), above limit ({}). Pass --max-usd or --yes to run", util::bytes(bytes), util::usd(usd), util::usd(limit))
}

/// Rows, and how many the whole answer has.
type Answer = (crate::grid::frame::Frame, u64);

/// What the widgets of a dashboard answered.
struct Snapshot {
    /// One for each widget, `None` where there is nothing to show.
    frames: Vec<Option<Answer>>,
    alerts: Vec<Value>,
    bytes: u64,
    unknown: bool,
    errors: Vec<Value>,
}

async fn snapshot(bq: &Client, cfg: &Config, def: &crate::dashboard::DashboardDef, proj: &str, max_usd: Option<f64>, yes: bool) -> Result<Snapshot> {
    use futures::{StreamExt, TryStreamExt};
    let today = chrono::Utc::now().date_naive();
    let options = |w: &crate::dashboard::WidgetDef, max_bytes| RunOpts {
        params: crate::dashboard::bind_params(&w.sql, &def.date_range, &def.filters, today),
        location: cfg.location.clone(),
        max_bytes,
        slice: false,
        no_cache: false,
    };
    let mut writes = false;
    for w in &def.widgets {
        if let crate::sql::WriteKind::Mutating(ops) = crate::sql::classify_write(&w.sql, "") {
            if cfg.read_only_guard {
                bail!("Widget '{}' blocked by read_only_guard ({}). Dashboards only execute read-only SELECT queries.", w.title, ops.join(", "));
            }
            writes = true;
        }
    }

    // 1. Dry-run all widgets first for cost guard (buffer_unordered avoids HoL blocking).
    let plans: Vec<(u64, bool)> = futures::stream::iter(&def.widgets)
        .map(async |w| {
            if w.sql.trim().is_empty() {
                return Ok((0, false));
            }
            let dry = bq.dry_run(proj, &w.sql, &options(w, None)).await?;
            anyhow::Ok((dry.bytes, dry.unknown))
        })
        .buffer_unordered(AT_ONCE)
        .try_collect()
        .await?;
    let bytes: u64 = plans.iter().map(|p| p.0).sum();
    let unknown = plans.iter().any(|p| p.1);
    cost_guard("Dashboard snapshot", bytes, unknown, cfg, max_usd, yes)?;

    // 2. Run widgets and evaluate optional alert thresholds. One that writes
    // may be what the next one reads: then one at a time.
    let at_once = if writes { 1 } else { AT_ONCE };
    let max_bytes = (cfg.max_gb_billed > 0.0).then_some((cfg.max_gb_billed * (1u64 << 30) as f64) as u64);
    let mut ran: Vec<(usize, &crate::dashboard::WidgetDef, Result<Option<Answer>>)> = futures::stream::iter(def.widgets.iter().enumerate())
        .map(async |(idx, w)| {
            if w.sql.trim().is_empty() {
                return (idx, w, Ok(None));
            }
            let res = bq.start_rows(proj, &w.sql, &options(w, max_bytes), crate::dashboard::rows_for(w.kind)).await.map(|(_, p)| Some((p.frame, p.total)));
            (idx, w, res)
        })
        .buffer_unordered(at_once)
        .collect()
        .await;
    ran.sort_by_key(|x| x.0);
    let mut out = Snapshot { frames: Vec::with_capacity(def.widgets.len()), alerts: vec![], bytes, unknown, errors: vec![] };
    for (_, w, res) in ran {
        match &res {
            Ok(Some((frame, _))) => {
                if let Some(msg) = crate::dashboard::evaluate_alert(w, frame) {
                    out.alerts.push(json!({"id": w.id, "title": w.title, "reason": msg}));
                }
            }
            Ok(None) => {}
            Err(e) => out.errors.push(json!({"id": w.id, "title": w.title, "error": e.to_string()})),
        }
        out.frames.push(res.ok().flatten());
    }
    Ok(out)
}

pub fn run_dashboard_snapshot(
    cfg: &Config,
    path: &Path,
    project: Option<String>,
    max_usd: Option<f64>,
    yes: bool,
    check_alerts: bool,
    as_json: bool,
) -> Result<()> {
    let def = crate::dashboard::load(path)?;
    let proj = project
        .or_else(|| (!def.project.is_empty()).then(|| def.project.clone()))
        .or_else(|| cfg.project.clone())
        .or_else(crate::bq::auth::gcloud_project)
        .filter(|p| !p.is_empty())
        .context("No Google Cloud project set in dashboard TOML, --project, or config")?;

    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build()?;
    let Snapshot { frames, alerts, bytes: total_bytes, unknown, errors } = rt.block_on(async { snapshot(&Client::new()?, cfg, &def, &proj, max_usd, yes).await })?;

    let refs: Vec<_> = frames.iter().map(|f| f.as_ref().map(|(f, total)| (f, *total))).collect();
    let md = crate::dashboard::snapshot_markdown(&def, &refs);
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "ok": errors.is_empty() && (!check_alerts || alerts.is_empty()),
                "name": def.name,
                "path": path,
                "total_bytes": total_bytes,
                "estimated_usd": util::cost(total_bytes, cfg.usd_per_tib),
                "unknown_cost": unknown,
                "alerts": alerts,
                "errors": errors,
                "markdown": md,
            }))?
        );
    } else {
        print!("{md}");
        if !alerts.is_empty() {
            eprintln!("\nALERTS TRIGGERED ({}):", alerts.len());
            for a in &alerts {
                eprintln!("  ! {}: {}", a["title"].as_str().unwrap_or(""), a["reason"].as_str().unwrap_or(""));
            }
        }
    }
    if !errors.is_empty() {
        bail!("{} widget(s) failed during snapshot", errors.len());
    }
    if check_alerts && !alerts.is_empty() {
        bail!("{} dashboard alert(s) breached threshold", alerts.len());
    }
    Ok(())
}

// ---- `bqx schema-diff` ($0 Recursive Schema & DDL Diff) ----------------

pub fn run_schema_diff(
    cfg: &Config,
    a: &str,
    b: &str,
    project: Option<String>,
    fail_on_diff: bool,
    as_json: bool,
) -> Result<()> {
    let fallback = resolve_project(project, cfg).ok();
    let ta = parse_table_ref(a, fallback.as_deref())?;
    let tb = parse_table_ref(b, fallback.as_deref())?;
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
    rt.block_on(async move {
        let bq = Client::new()?;
        let (ia, ib) = tokio::try_join!(bq.table(&ta), bq.table(&tb))?;
        let diff = crate::bq::schema_diff::diff_tables(&ia, &ib);
        let equal = diff.is_schema_equal();
        if as_json {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "ok": true,
                    "equal": equal,
                    "diff": diff,
                }))?
            );
        } else {
            print!("{}", diff.format_text());
        }
        if fail_on_diff && !equal {
            bail!("Schema differences detected ({} field change(s))", diff.field_changes.len());
        }
        Ok(())
    })
}

// ---- Per-Subcommand Help & Shell Completions ---------------------------

pub fn subcommand_help(cmd: &str) -> Option<&'static str> {
    Some(match cmd {
        "query" => "Usage: bqx query -e \"SELECT ...\" [file.sql] [options]\n\n  --allow-write        approve non-SELECT operations (DELETE, TRUNCATE, ALTER, INSERT, etc.) or --dest writes\n  --dest=<table>       materialize output into a BigQuery table\n  --replace/--append   destination write mode (default: create new)\n  --no-cache           disable BigQuery's 24h query result cache\n  --max-usd=<n>        hard cost guard in USD\n  --limit=<n>          cap returned rows\n  --profile            include column statistics (nulls, distinct, min/max, top values)\n  --format=<fmt>       csv | tsv | jsonl | json | parquet\n  -o, --output=<path>  write output to a file\n  --param=<k[:T]=v>    named query parameter (repeatable)\n  --json               structured JSON envelope",
        "dry-run" => "Usage: bqx dry-run -e \"SELECT ...\" [file.sql] [options]\n\n  --audit              flag unfiltered partitions, SELECT *, unbounded scans, and cost risks\n  --max-usd=<n>        cost limit to check against\n  --param=<k[:T]=v>    named query parameter (repeatable)\n  --json               structured JSON output",
        "diff" => "Usage: bqx diff <a.sql|tableA> <b.sql|tableB> [options]\n\n  --by=col1,col2       dimension key columns to match rows by\n  --max-usd=<n>        hard cost guard in USD\n  -n, --limit=<n>      max diff rows to return (default: 100)\n  --sql-only           print generated BigQuery comparison SQL and exit\n  --fail-on-diff       exit non-zero if any rows differ (CI regression mode)\n  -y, --yes            allow diff query above confirm_above_usd\n  --json               structured JSON diff summary, cost delta & rows",
        "schema-diff" => "Usage: bqx schema-diff <tableA> <tableB> [options]\n\n  --fail-on-diff       exit non-zero if schemas, partitions, or clustering differ\n  -p, --project=<id>   fallback GCP project for dataset.table shorthand\n  --json               structured JSON diff including nested STRUCT fields\n\nUses only free BigQuery metadata APIs ($0 scan).",
        "check" => "Usage: bqx check <checks.toml | init [path]> [options]\n\n  init [path]          scaffold a starter checks.toml data quality suite\n  --dry-run            estimate total scan bytes & cost without running assertions\n  --max-usd=<n>        cost guard limit in USD\n  -y, --yes            allow checks above confirm_above_usd\n  --json               structured JSON assertion report (exits non-zero on failure)",
        "ls" => "Usage: bqx ls [project | project.dataset] [options]\n\n  -j, --jobs           list recent BigQuery jobs instead of datasets/tables\n  -a, --all            include all users' jobs\n  --status=<st>        filter jobs: running | failed | done\n  -n, --limit=<n>      max items (default: 100)\n  --json               structured JSON output",
        "head" => "Usage: bqx head <table> [options]\n\n  -n, --limit=<n>      number of free preview rows (default: 20)\n  --start-row=<n>      0-based starting row offset\n  --format=<fmt>       csv | tsv | jsonl | json\n  --json               structured JSON output",
        "show" => "Usage: bqx show <table | dataset | --job <job_id>> [options]\n\n  --job=<id>           inspect job SQL, stages, slot_ms, child jobs, and destination\n  --ddl / --view-sql   print only the view SQL definition\n  --location=<loc>     job location (default: US or config.location)\n  --json               structured JSON output",
        "schema" => "Usage: bqx schema <table> [--sample=5] [--project=<id>] [--json]",
        "search" => "Usage: bqx search <term> [--project=<id>] [-n 20] [--json]",
        "profile" => "Usage: bqx profile <table> [--sample=500] [--project=<id>] [--json]",
        "lineage" => "Usage: bqx lineage <table> [--days=14] [--project=<id>] [--json]",
        "spend" => "Usage: bqx spend [--days=7] [--by=shape|user|table] [--all] [-n 20] [--json]",
        "load" => "Usage: bqx load <local.parquet|csv|tsv|jsonl> <table> [options]\n\n  --replace / --append / --create   write disposition (default: create new)\n  --skip-rows=<n>                   header rows to skip for CSV/TSV\n  --location=<loc>                  job location\n  --json                            structured JSON output\n\nFiles <= 4 MB use multipart upload; larger files stream via resumable upload.",
        "dashboard" => "Usage: bqx dashboard <validate|snapshot|list|open> [board.toml] [options]\n\n  validate <board.toml> [--max-usd=0.50] [--json]   $0 dry-run + chart column check\n  snapshot <board.toml> [--check] [--json]          run widgets, print Markdown/JSON, check warn_below/warn_above\n  list [--json]                                     list saved dashboards\n  open <board.toml>                                 open directly in the TUI",
        "context" => "Usage: bqx context [init | <table or term>] [--json]\n\nShows .bqx/context.md and lists the notes about tables and terms.\n\n  init             scaffold .bqx/context.md in the current directory\n  <table or term>  show the notes about it, e.g. shop.orders or revenue",
        "skill" => "Usage: bqx skill [install [--target=claude|codex|antigravity|agents|workspace|all|--dir=<path>]]\n\nPrints or installs the version-stamped SKILL.md playbook for AI coding agents.\nUse --target=all to install for Claude, Codex, Antigravity, and ~/.agents in one command.",
        "doctor" => "Usage: bqx doctor [--live] [--project=<id>] [--json]\n\nChecks binary version, config, SQLite cache, GCP ADC auth, $0 BigQuery reachability,\nStorage Read API readiness, and all AI provider auth states (add --live to ping active AI).",
        "completions" => "Usage: bqx completions <zsh|bash|fish>",
        "cancel" => "Usage: bqx cancel <job_id> [--project=<id>] [--location=<loc>] [--json]",
        "wait" => "Usage: bqx wait <job_id> [--project=<id>] [--location=<loc>] [--json]",
        _ => return None,
    })
}

pub fn run_completions(shell: &str) -> Result<()> {
    let subs = "query dry-run diff schema-diff check ls head show schema search profile lineage spend load cancel wait dashboard context skill doctor completions update";
    match shell.trim().to_ascii_lowercase().as_str() {
        "zsh" => print!(
            r#"#compdef bqx
_bqx() {{
  local -a commands
  commands=(
    'query:Run cost-guarded SQL query'
    'dry-run:Free dry-run cost estimate and audit'
    'diff:Server-side SQL or table regression diff'
    'schema-diff:Zero-cost recursive table & STRUCT schema diff'
    'check:Run data quality & freshness assertions from checks.toml'
    'ls:List projects, datasets, tables, or jobs'
    'head:Free table preview rows'
    'show:Inspect table, dataset, view DDL, or job'
    'schema:Show table schema and free sample rows'
    'search:Fuzzy search cached tables and columns'
    'profile:Profile table columns for free'
    'lineage:Show upstream tables, downstream views, and frequent queries'
    'spend:FinOps spend grouped by query shape, user, or table'
    'load:Upload local Parquet/CSV/TSV/JSONL into BigQuery'
    'cancel:Cancel a running BigQuery job'
    'wait:Wait for a BigQuery job to finish'
    'dashboard:Validate, snapshot, list, or open mini-dashboards'
    'context:Show or init .bqx/context.md team grounding'
    'skill:Print or install agent SKILL.md'
    'doctor:Diagnose GCP auth, BigQuery, storage API, and AI providers'
    'completions:Generate shell completions'
    'update:Download latest pre-built bqx release'
  )
  _arguments -C \
    '(-p --project)'{{-p,--project}}'[GCP billing project]:project:' \
    '--json[Structured JSON output]' \
    '--max-usd[Hard cost limit in USD]:usd:' \
    '--location[BigQuery location]:location:' \
    '1: :->cmds' \
    '*::arg:->args'
  case "$state" in
    cmds) _describe -t commands 'bqx command' commands ;;
    args) _files ;;
  esac
}}
compdef _bqx bqx
"#
        ),
        "bash" => print!(
            r#"_bqx_completions() {{
  local cur="${{COMP_WORDS[COMP_CWORD]}}"
  if [[ $COMP_CWORD -eq 1 ]]; then
    COMPREPLY=( $(compgen -W "{subs} --help --version --config" -- "$cur") )
  else
    COMPREPLY=( $(compgen -W "--project --json --max-usd --limit --format --audit --by --dest --replace --append --no-cache --profile --check --help" -- "$cur") )
  fi
}}
complete -F _bqx_completions bqx
"#
        ),
        "fish" => {
            for s in subs.split_whitespace() {
                println!("complete -c bqx -n '__fish_use_subcommand' -a '{s}'");
            }
            for f in ["project", "json", "max-usd", "limit", "format", "audit", "by", "dest", "replace", "append", "no-cache", "profile", "check", "help"] {
                println!("complete -c bqx -l '{f}'");
            }
        }
        other => bail!("Unsupported shell '{other}'. Use zsh, bash, or fish"),
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::Arc;
    use crate::bq::types::{Field, Ty};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    /// Stands for BigQuery, `delay` away. It answers any number of requests at
    /// once and notes when each came and was answered, and the most at a time.
    #[derive(Default)]
    pub(crate) struct Slow {
        pub log: Mutex<Vec<String>>,
        now: AtomicUsize,
        most: AtomicUsize,
    }

    impl Slow {
        /// `answer` gets the request line and the body.
        pub(crate) async fn start(delay: Duration, answer: impl Fn(&str, &str) -> Value + Send + Sync + 'static) -> (Client, Arc<Self>) {
            use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let bq = Client::with_mock(&format!("http://{}", listener.local_addr().unwrap()), vec![], u64::MAX);
            let (me, answer) = (Arc::new(Self::default()), Arc::new(answer));
            let slow = me.clone();
            tokio::spawn(async move {
                while let Ok((sock, _)) = listener.accept().await {
                    let (slow, answer) = (slow.clone(), answer.clone());
                    tokio::spawn(async move {
                        let mut sock = BufReader::new(sock);
                        let (mut first, mut len) = (String::new(), 0);
                        sock.read_line(&mut first).await.unwrap();
                        loop {
                            let mut l = String::new();
                            sock.read_line(&mut l).await.unwrap();
                            if let Some(n) = l.to_ascii_lowercase().strip_prefix("content-length:") {
                                len = n.trim().parse().unwrap();
                            }
                            if l.trim().is_empty() {
                                break;
                            }
                        }
                        let mut body = vec![0; len];
                        sock.read_exact(&mut body).await.unwrap();
                        let body = String::from_utf8(body).unwrap();
                        let what = |s: &str| format!("{s} {} {body}", first.split(" HTTP").next().unwrap().replace("/bigquery/v2/projects/", ""));
                        slow.log.lock().unwrap().push(what("ask"));
                        slow.most.fetch_max(slow.now.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                        tokio::time::sleep(delay).await;
                        slow.now.fetch_sub(1, Ordering::SeqCst);
                        slow.log.lock().unwrap().push(what("got"));
                        let (code, v) = match answer(&first, &body) {
                            Value::String(e) => (400, json!({"error": {"message": e}})),
                            v => (200, v),
                        };
                        let v = v.to_string();
                        sock.write_all(format!("HTTP/1.1 {code} x\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{v}", v.len()).as_bytes()).await.unwrap();
                    });
                }
            });
            (bq, me)
        }
        pub(crate) fn most(&self) -> usize {
            self.most.load(Ordering::SeqCst)
        }
        /// Positions of log entries with all of these words.
        pub(crate) fn at(&self, words: &[&str]) -> Vec<usize> {
            self.log.lock().unwrap().iter().enumerate().filter(|(_, l)| words.iter().all(|w| l.contains(w))).map(|(i, _)| i).collect()
        }
    }

    /// The answer to a dry run or a query of one number, `n`.
    pub(crate) fn one_number(line: &str, bytes: u64, n: i64) -> Value {
        if line.contains("/jobs") {
            return json!({"statistics": {"query": {"totalBytesProcessed": bytes.to_string(), "statementType": "SELECT"}}});
        }
        json!({
            "jobComplete": true, "totalRows": "1", "jobReference": {"projectId": "p", "jobId": "j"},
            "schema": {"fields": [{"name": "n", "type": "INTEGER"}]}, "rows": [{"f": [{"v": n.to_string()}]}],
        })
    }

    fn board(sqls: &[&str]) -> crate::dashboard::DashboardDef {
        let widgets = sqls.iter().enumerate().map(|(i, s)| crate::dashboard::WidgetDef { id: format!("w{i}"), title: format!("Widget {i}"), sql: (*s).into(), ..Default::default() }).collect();
        crate::dashboard::DashboardDef { widgets, ..Default::default() }
    }

    #[tokio::test]
    async fn snapshots_overlap_but_nothing_runs_before_all_dry_runs_answered() {
        let (bq, slow) = Slow::start(Duration::from_millis(20), |l, b| {
            let n = b.split("select ").nth(1).and_then(|s| s[..1].parse().ok()).unwrap_or(0);
            if n == 3 && l.contains("/queries") { json!("no such column") } else { one_number(l, 100, n) }
        })
        .await;
        let cfg = Config { read_only_guard: true, ..Default::default() };
        let b = board(&["select 1", "", "select 2", "select 3", "select 4", "select 5"]);
        let s = snapshot(&bq, &cfg, &b, "p", None, false).await.unwrap();
        let shown: Vec<_> = s.frames.iter().map(|f| f.as_ref().map(|f| f.0.cols[0].num(0).unwrap())).collect();
        assert_eq!(shown, [Some(1.0), None, Some(2.0), None, Some(4.0), Some(5.0)], "in the order of the widgets");
        assert_eq!((s.bytes, s.errors.len(), s.errors[0]["id"].as_str()), (500, 1, Some("w3")));
        assert!(slow.at(&["got", "/jobs"]).iter().max() < slow.at(&["ask", "/queries"]).iter().min(), "the cost guard comes first");
        assert_eq!(slow.most(), 5);

        // Too expensive, or of unknown cost: nothing runs.
        assert!(snapshot(&bq, &cfg, &b, "p", Some(0.0), true).await.is_err());
        assert_eq!(slow.at(&["ask", "/queries"]).len(), 5);
        // A widget that writes is not even dry-run while the guard is on, and without it nothing overlaps.
        let b = board(&["select 1", "delete from d.t where true", "select 2"]);
        let e = snapshot(&bq, &cfg, &b, "p", None, true).await.err().unwrap().to_string();
        assert!(e.contains("Widget 1") && e.contains("DELETE") && slow.at(&["delete"]).is_empty(), "{e}");
        let from = slow.log.lock().unwrap().len();
        snapshot(&bq, &Config { read_only_guard: false, ..Default::default() }, &b, "p", None, true).await.unwrap();
        let ran: Vec<String> = slow.log.lock().unwrap()[from..].iter().filter(|l| l.contains("/queries")).map(|l| l[..3].into()).collect();
        assert_eq!(ran, ["ask", "got", "ask", "got", "ask", "got"]);
    }

    #[tokio::test]
    async fn a_column_on_one_side_only_is_a_difference() {
        // No row differs, whatever the columns are.
        let (bq, _) = Slow::start(Duration::ZERO, |l, b| {
            let int = |n: &str| json!({"name": n, "type": "INTEGER"});
            if l.contains("/jobs") {
                let fields = if b.contains("as extra") && !b.contains("marked") { vec![int("id"), int("extra")] } else { vec![int("id")] };
                return json!({"statistics": {"query": {"totalBytesProcessed": "0", "statementType": "SELECT", "schema": {"fields": fields}}}});
            }
            let totals = json!({"name": "totals", "type": "RECORD", "fields": [int("added"), int("removed"), int("changed"), int("same")]});
            json!({
                "jobComplete": true, "totalRows": "1", "jobReference": {"projectId": "p", "jobId": "j"},
                "schema": {"fields": [{"name": "change", "type": "STRING"}, int("id"), totals]},
                "rows": [{"f": [{"v": null}, {"v": null}, {"v": {"f": [{"v": "0"}, {"v": "0"}, {"v": "0"}, {"v": "3"}]}}]}],
            })
        })
        .await;
        let cfg = Config::default();
        let run = async |a: &str, b: &str, fail_on_diff| {
            let d = DiffOpts { a: a.into(), b: b.into(), fail_on_diff, limit: 10, ..Default::default() };
            diff(&bq, &cfg, "p", d).await.map_err(|e| e.to_string())
        };
        let (plain, more) = ("select 1 as id", "select 1 as id, 2 as extra");
        assert_eq!(run(plain, plain, true).await, Ok(()));
        for (a, b) in [(plain, more), (more, plain)] {
            assert_eq!(run(a, b, true).await, Err("Differences found (+0 -0 ~0, and in the columns)".into()));
            assert_eq!(run(a, b, false).await, Ok(()), "only a note, unless it was asked to fail");
        }
    }

    #[tokio::test]
    async fn lineage_asks_for_its_parts_at_once() {
        let (bq, slow) = Slow::start(Duration::from_millis(20), |l, _| {
            let path = l.split([' ', '?']).nth(1).unwrap();
            if path.ends_with("/jobs") {
                json!({"jobs": [{"jobReference": {"projectId": "p", "jobId": "a"}, "configuration": {"jobType": "QUERY", "query": {"query": "select 1 from d.t"}}, "statistics": {"query": {"referencedTables": [{"projectId": "p", "datasetId": "d", "tableId": "t"}]}}}]})
            } else if path.ends_with("/tables") {
                json!({"tables": [{"tableReference": {"projectId": "p", "datasetId": "d", "tableId": "v"}, "type": "VIEW"}, {"tableReference": {"projectId": "p", "datasetId": "d", "tableId": "t"}, "type": "TABLE"}]})
            } else if path.ends_with("/v") {
                json!({"type": "VIEW", "view": {"query": "select * from `p.d.t`"}})
            } else if path.ends_with("/t") {
                json!({"type": "TABLE"})
            } else {
                json!("Not found: Table")
            }
        })
        .await;
        let l = bq.table_lineage("p", &TableRef::new("p", "d", "t"), 7).await.unwrap();
        assert_eq!((l.kind.as_str(), l.downstream_views[0].table.as_str(), l.frequent_queries[0].runs), ("TABLE", "p.d.v", 1));
        assert_eq!(slow.most(), 3);
        let e = bq.table_lineage("p", &TableRef::new("p", "d", "gone"), 7).await.unwrap_err().to_string();
        assert!(e.contains("Not found"), "{e}");
    }

    /// `cargo test --release perf_round_trips -- --ignored --nocapture`
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn perf_round_trips() {
        let (bq, slow) = Slow::start(Duration::from_millis(80), |l, _| {
            let path = l.split([' ', '?']).nth(1).unwrap();
            let table = |t: &str, kind: &str| json!({"tableReference": {"projectId": "p", "datasetId": "d", "tableId": t}, "type": kind});
            if l.starts_with("POST") {
                one_number(l, 100, 1)
            } else if path.ends_with("/jobs") {
                json!({"jobs": [], "nextPageToken": "more"})
            } else if path.ends_with("/tables") {
                json!({"tables": (0..12).map(|i| table(&format!("v{i}"), "VIEW")).collect::<Vec<_>>()})
            } else {
                json!({"type": "TABLE", "numRows": "5", "lastModifiedTime": util::now_ms().to_string()})
            }
        })
        .await;
        let cfg = Config::default();
        let dry = DryRun { tables: (0..6).map(|i| TableRef::new("p", "nowhere", &format!("t{i}"))).collect(), ..Default::default() };
        let b = board(&["select 1"; 8]);
        let t = TableRef::new("p", "d", "t");
        let suite = |tables, sqls| crate::check::tests::suite(tables, sqls);
        let (small, large) = (suite(1, 1), suite(6, 6));
        macro_rules! time {
            ($what:expr, $run:expr) => {{
                let mut ms = vec![];
                for _ in 0..5 {
                    let t = std::time::Instant::now();
                    let _ = $run.await;
                    ms.push(t.elapsed().as_millis());
                }
                ms.sort_unstable();
                eprintln!("{:<44} {:>5} ms   {:>3} requests", $what, ms[2], slow.at(&["ask"]).len() / 5);
                slow.log.lock().unwrap().clear();
            }};
        }
        time!("dashboard snapshot, 8 widgets", snapshot(&bq, &cfg, &b, "p", None, true));
        time!("check, 1 table and 1 query", crate::check::tests::run(&bq, &cfg, &small));
        time!("check, 6 tables and 6 queries", crate::check::tests::run(&bq, &cfg, &large));
        time!("lineage, 12 views", bq.table_lineage("p", &t, 7));
        time!("dry-run --audit, 6 tables not cached", audit_query("select 1", &dry, &bq, 6.25, 1.0));
    }

    /// Comprehensive v0.37 before/after network & CLI round-trip benchmark.
    ///   cargo test --release perf_v37_net -- --ignored --nocapture
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "prints timings"]
    async fn perf_v37_net() {
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

        // 1. Bimodal server: query 0 takes 400ms, others take 60ms -> exposes .buffered(6) HoL blocking
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((sock, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut sock = BufReader::new(sock);
                    let (mut first, mut len) = (String::new(), 0);
                    if sock.read_line(&mut first).await.unwrap_or(0) == 0 {
                        return;
                    }
                    loop {
                        let mut l = String::new();
                        if sock.read_line(&mut l).await.unwrap_or(0) == 0 || l.trim().is_empty() {
                            break;
                        }
                        if let Some(n) = l.to_ascii_lowercase().strip_prefix("content-length:") {
                            len = n.trim().parse().unwrap_or(0);
                        }
                    }
                    let mut body = vec![0; len];
                    let _ = sock.read_exact(&mut body).await;
                    let body = String::from_utf8_lossy(&body);
                    let delay = if body.contains("slow_0") { Duration::from_millis(400) } else { Duration::from_millis(60) };
                    tokio::time::sleep(delay).await;
                    let v = one_number(&first, 100, 1).to_string();
                    let _ = sock
                        .write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{v}", v.len()).as_bytes())
                        .await;
                });
            }
        });
        let bq_bimodal = Client::with_mock(&format!("http://{addr}"), vec![], u64::MAX);
        let cfg = Config::default();
        let mut sqls = vec!["select 0 as slow_0"];
        sqls.extend(["select 1"; 11]);
        let b_bimodal = board(&sqls);
        let mut ms = vec![];
        for _ in 0..3 {
            let t = std::time::Instant::now();
            let _ = snapshot(&bq_bimodal, &cfg, &b_bimodal, "p", None, true).await.unwrap();
            ms.push(t.elapsed().as_secs_f64() * 1000.0);
        }
        ms.sort_by(f64::total_cmp);
        eprintln!("BENCH|bimodal_dashboard_12_widgets|{:.3}", ms[1]);

        // 2. Paginated ls (20 pages x 100 tables), sequential rows (6 pages), schema+head RTTs
        let reqs = Arc::new(AtomicUsize::new(0));
        let reqs_c = reqs.clone();
        let (bq, _slow) = Slow::start(Duration::from_millis(60), move |l, _| {
            reqs_c.fetch_add(1, Ordering::SeqCst);
            let path = l.split([' ', '?']).nth(1).unwrap();
            if path.ends_with("/tables") {
                let page: usize = l.split("pageToken=p").nth(1).and_then(|s| s.split(['&', ' ']).next()?.parse().ok()).unwrap_or(0);
                let tables: Vec<Value> = (0..100)
                    .map(|i| json!({"tableReference": {"projectId": "p", "datasetId": "d", "tableId": format!("t_{page}_{i}")}, "type": "TABLE"}))
                    .collect();
                if page < 19 {
                    json!({"tables": tables, "nextPageToken": format!("p{}", page + 1)})
                } else {
                    json!({"tables": tables})
                }
            } else if path.ends_with("/data") {
                let number = |name: &str| l.split(name).nth(1).and_then(|s| s.split(['&', ' ']).next()?.parse::<u64>().ok());
                let start = number("startIndex=").unwrap_or(0);
                let rows: Vec<Value> = (0..number("maxResults=").unwrap_or(100).min(100)).map(|i| json!({"f": [{"v": (start + i).to_string()}]})).collect();
                json!({"totalRows": "600", "rows": rows})
            } else {
                json!({"type": "TABLE", "numRows": "600", "schema": {"fields": [{"name": "id", "type": "INT64"}]}})
            }
        })
        .await;

        let t = std::time::Instant::now();
        reqs.store(0, Ordering::SeqCst);
        let ts = bq.tables_limit("p", "d", Some(100)).await.unwrap();
        assert_eq!(ts.len(), 100);
        eprintln!("BENCH|ls_20_pages_limit_100_ms|{:.3}", t.elapsed().as_secs_f64() * 1000.0);
        eprintln!("BENCH|ls_20_pages_limit_100_reqs|{}", reqs.load(Ordering::SeqCst));

        let tr = TableRef::new("p", "d", "t");
        let fields = Arc::new(vec![Field::new("id", Ty::Int)]);
        let t = std::time::Instant::now();
        let (f, _) = bq.rows(&crate::bq::client::Source::Table(tr.clone()), &fields, 0, 600).await.unwrap();
        assert_eq!(f.len, 600);
        eprintln!("BENCH|client_rows_6_pages_ms|{:.3}", t.elapsed().as_secs_f64() * 1000.0);

        // Schema + sample RTT (real codepath used by run_schema / run_head / run_profile)
        let t = std::time::Instant::now();
        let (_info, rows) = bq.table_with_rows(&tr, 0, 5).await.unwrap();
        assert_eq!(rows.unwrap().0.len, 5);
        eprintln!("BENCH|schema_plus_sample_ms|{:.3}", t.elapsed().as_secs_f64() * 1000.0);
    }

    #[test]
    fn audits_unfiltered_partition_and_select_star() {
        let tr = TableRef::new("p", "shop", "orders");
        let mut infos = HashMap::new();
        infos.insert(
            tr.full(),
            TableInfo {
                r: tr.clone(),
                bytes: 5 << 30,
                partition: Some(("created_at".into(), "DAY".into())),
                fields: (0..8).map(|i| Field::new(&format!("c{i}"), Ty::String)).chain([Field::new("created_at", Ty::Timestamp)]).collect(),
                ..Default::default()
            },
        );
        let dry = DryRun {
            bytes: 2 << 30,
            precise: true,
            statement: "SELECT".into(),
            tables: vec![tr],
            fields: (0..8).map(|i| Field::new(&format!("c{i}"), Ty::String)).collect(),
            ..Default::default()
        };
        let findings = audit_findings("SELECT * FROM `p.shop.orders`", &dry, &infos, 6.25, 0.5);
        let codes: Vec<&str> = findings.iter().map(|f| f.code).collect();
        assert!(codes.contains(&"unfiltered_partition"), "{codes:?}");
        assert!(codes.contains(&"select_star"), "{codes:?}");
        assert!(codes.contains(&"large_unbounded_scan"), "{codes:?}");
    }

    #[test]
    fn resolves_diff_operands_and_by_keys() {
        let (n, sql) = resolve_diff_operand("proj:ds.tbl", None).unwrap();
        assert_eq!(n, "proj.ds.tbl");
        assert_eq!(sql, "SELECT * FROM `proj.ds.tbl`");

        let (_n2, sql2) = resolve_diff_operand("SELECT 1 AS a;", Some("p")).unwrap();
        assert_eq!(sql2, "SELECT 1 AS a");

        let fields = vec![Field::new("city", Ty::String), Field::new("rev", Ty::Float)];
        let (mut shared, _) = join::columns(&fields, &fields);
        apply_by_keys(&mut shared, &["city".into()]).unwrap();
        assert_eq!(shared[0].role, Role::Match);
        assert_eq!(shared[1].role, Role::Compare);
        assert!(apply_by_keys(&mut shared, &["missing".into()]).is_err());
    }

    #[test]
    fn aggregates_spend_by_shape_and_user() {
        let jobs = vec![
            Job { user: "alice@ex.com".into(), billed: 1 << 30, sql: "SELECT * FROM t WHERE id = 1".into(), ..Default::default() },
            Job { user: "alice@ex.com".into(), billed: 2 << 30, sql: "SELECT * FROM t WHERE id = 99".into(), ..Default::default() },
            Job { user: "bob@ex.com".into(), billed: 512 << 20, sql: "SELECT COUNT(*) FROM u".into(), ..Default::default() },
        ];
        let by_shape = aggregate_spend(&jobs, "shape", 6.25);
        assert_eq!(by_shape.len(), 2);
        assert_eq!(by_shape[0].runs, 2);
        assert_eq!(by_shape[0].bytes_billed, 3 << 30);

        let by_user = aggregate_spend(&jobs, "user", 6.25);
        assert_eq!(by_user[0].key, "alice@ex.com");
        assert_eq!(by_user[0].runs, 2);
    }

    #[test]
    fn parses_job_ids() {
        let j1 = parse_job_id("my-p:EU.job_123", "fallback", Some("US"));
        assert_eq!((j1.project.as_str(), j1.location.as_str(), j1.id.as_str()), ("my-p", "EU", "job_123"));
        let j2 = parse_job_id("job_456", "fallback", Some("US"));
        assert_eq!((j2.project.as_str(), j2.location.as_str(), j2.id.as_str()), ("fallback", "US", "job_456"));
    }
}

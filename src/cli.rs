//! Headless & Agent-First CLI:
//! - `bqx query` / `bqx -e` (cost-guarded SQL execution, `--max-usd`, `--limit`, `--profile`, `--json`)
//! - `bqx dry-run` (free validation, cost estimate, referenced tables, output schema)
//! - `bqx schema <table>` (columns, partition/cluster keys, free preview rows)
//! - `bqx search <term>` (fuzzy table/column search across local SQLite catalog cache)
//! - `bqx profile <table>` (free sampled column statistics & top values)
//! - `bqx dashboard validate|list|open` (parallel $0 dry-run + chart column verification)
//! - `bqx skill [install]` (prints or installs the bundled `SKILL.md` for AI agents)
use crate::bq::client::{Client, RunOpts, Source};
use crate::bq::types::{Field, Param, TableInfo, TableItem, TableRef, Ty};
use crate::config::{self, Config};
use crate::dashboard;
use crate::export::{Format, Writer};
use crate::grid::frame::Frame;
use crate::grid::ops;
use crate::store::Store;
use crate::util;
use anyhow::{Context, Result, bail};
use futures::stream::StreamExt;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutFormat {
    Csv,
    Tsv,
    Jsonl,
    Json,
    Parquet,
}

impl OutFormat {
    pub fn parse(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "csv" => Ok(Self::Csv),
            "tsv" => Ok(Self::Tsv),
            "jsonl" | "ndjson" => Ok(Self::Jsonl),
            "json" => Ok(Self::Json),
            "parquet" => Ok(Self::Parquet),
            other => bail!("Unknown format '{other}'. Use csv, tsv, jsonl, json or parquet"),
        }
    }

    pub fn from_path(p: &Path) -> Option<Self> {
        p.extension().and_then(|e| e.to_str()).and_then(|e| Self::parse(e).ok())
    }
}

pub struct ExecOpts {
    pub sql: String,
    pub project: Option<String>,
    pub location: Option<String>,
    pub format: OutFormat,
    pub output: Option<PathBuf>,
    pub dry_run: bool,
    pub audit: bool,
    pub yes: bool,
    pub allow_write: bool,
    pub max_gb: Option<f64>,
    pub max_usd: Option<f64>,
    pub limit: Option<u64>,
    pub profile: bool,
    pub json: bool,
    pub params: Vec<Param>,
    pub storage_api: bool,
    pub dest: Option<String>,
    pub write_disp: crate::bq::client::WriteDisposition,
    pub no_cache: bool,
}

/// Parses `name=value` or `name:TYPE=value` into a named BigQuery `Param`.
pub fn parse_param(s: &str) -> Result<Param> {
    let (lhs, val) = s.split_once('=').ok_or_else(|| anyhow::anyhow!("Parameter must be name=value or name:TYPE=value: {s}"))?;
    let (name, ty) = match lhs.split_once(':') {
        Some((n, t)) => (n.trim(), Ty::parse(&t.trim().to_ascii_uppercase())),
        None => (lhs.trim(), infer_ty(val)),
    };
    anyhow::ensure!(!name.is_empty(), "Parameter name cannot be empty: {s}");
    Ok(Param { name: name.into(), ty, value: val.into() })
}

fn infer_ty(v: &str) -> Ty {
    if v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("false") {
        Ty::Bool
    } else if v.parse::<i64>().is_ok() && (v.len() < 2 || !v.starts_with('0')) {
        Ty::Int
    } else if v.parse::<f64>().is_ok() && v.contains('.') {
        Ty::Float
    } else if chrono::NaiveDate::parse_from_str(v, "%Y-%m-%d").is_ok() {
        Ty::Date
    } else {
        Ty::String
    }
}

pub(crate) fn resolve_project(explicit: Option<String>, cfg: &Config) -> Result<String> {
    explicit
        .or_else(|| cfg.project.clone())
        .or_else(crate::bq::auth::gcloud_project)
        .filter(|p| !p.is_empty())
        .context("No Google Cloud project set. Pass --project=<id> or configure gcloud")
}

/// Parses `project.dataset.table`, legacy `project:dataset.table`, or `dataset.table`
/// (using fallback `project`).
pub fn parse_table_ref(raw: &str, fallback_project: Option<&str>) -> Result<TableRef> {
    let clean = raw.trim().trim_matches('`');
    if let Some((proj, rest)) = clean.rsplit_once(':')
        && let Some((ds, tbl)) = rest.split_once('.')
        && !proj.is_empty()
        && !ds.is_empty()
        && !tbl.is_empty()
    {
        return Ok(TableRef::new(proj, ds, tbl));
    }
    let parts: Vec<&str> = clean.split('.').filter(|s| !s.is_empty()).collect();
    match parts.as_slice() {
        [p, d, t] => Ok(TableRef::new(p, d, t)),
        [d, t] => {
            let p = fallback_project.filter(|p| !p.is_empty()).context("Table needs a project (use project.dataset.table or --project=<id>)")?;
            Ok(TableRef::new(p, d, t))
        }
        _ => bail!("Expected project.dataset.table (or project:dataset.table / dataset.table with --project), got: {raw}"),
    }
}

#[derive(Serialize)]
struct FieldJson {
    name: String,
    #[serde(rename = "type")]
    ty: String,
    mode: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    fields: Vec<FieldJson>,
}

fn field_json(f: &Field) -> FieldJson {
    FieldJson {
        name: f.name.clone(),
        ty: f.ty.sql().into(),
        mode: if f.repeated {
            "REPEATED".into()
        } else if f.required {
            "REQUIRED".into()
        } else {
            "NULLABLE".into()
        },
        fields: f.fields.iter().map(field_json).collect(),
    }
}

#[derive(Serialize)]
pub struct ColumnProfileJson {
    pub name: String,
    #[serde(rename = "type")]
    pub ty: String,
    pub rows: usize,
    pub nulls: usize,
    pub null_pct: f64,
    pub distinct: usize,
    pub min: String,
    pub max: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sum: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mean: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub median: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stddev: Option<f64>,
    pub top_values: Vec<(String, usize)>,
}

/// Profiles every column of `frame` using `crate::grid::ops::profile` in parallel.
pub fn profile_frame(frame: &Frame) -> Vec<ColumnProfileJson> {
    let rows: Vec<u32> = (0..frame.len as u32).collect();
    let cols: Vec<usize> = (0..frame.fields.len()).collect();
    crate::grid::par_map(cols, |c| {
        let field = &frame.fields[c];
        let p = ops::profile(frame, c, &rows);
        let null_pct = if p.rows == 0 { 0.0 } else { (p.nulls as f64 / p.rows as f64 * 1000.0).round() / 10.0 };
        ColumnProfileJson {
            name: field.name.clone(),
            ty: field.type_label(),
            rows: p.rows,
            nulls: p.nulls,
            null_pct,
            distinct: p.distinct,
            min: p.min,
            max: p.max,
            sum: p.sum,
            mean: p.mean,
            median: p.median,
            stddev: p.stddev,
            top_values: p.bins.into_iter().take(10).collect(),
        }
    })
}

/// Zero-DOM `serde::Serialize` wrapper streaming a `Frame`'s rows directly as a JSON array
/// of objects without building intermediate `String`s or `serde_json::Value` trees.
pub struct FrameJsonRows<'a> {
    frame: &'a Frame,
    limit: usize,
}

impl<'a> FrameJsonRows<'a> {
    pub fn new(frame: &'a Frame, limit: Option<usize>) -> Self {
        Self { frame, limit: limit.map_or(frame.len, |l| frame.len.min(l)) }
    }
}

struct FrameJsonRow<'a>(&'a Frame, usize);

impl serde::Serialize for FrameJsonRow<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use crate::grid::frame::Data;
        use serde::ser::SerializeMap;
        let (f, r) = (self.0, self.1);
        let mut map = serializer.serialize_map(Some(f.cols.len()))?;
        let mut ts_buf = String::new();
        for (field, c) in f.fields.iter().zip(&f.cols) {
            if c.is_null(r) {
                map.serialize_entry(&field.name, &None::<()>)?;
                continue;
            }
            match &c.data {
                Data::Int(v) => map.serialize_entry(&field.name, &v[r])?,
                Data::Float(v) => {
                    if v[r].is_finite() {
                        map.serialize_entry(&field.name, &v[r])?;
                    } else {
                        map.serialize_entry(&field.name, &None::<()>)?;
                    }
                }
                Data::Bool(v) => map.serialize_entry(&field.name, &v[r])?,
                Data::Ts(v) => {
                    ts_buf.clear();
                    crate::grid::frame::write_ts(v[r], &mut ts_buf);
                    map.serialize_entry(&field.name, &ts_buf)?;
                }
                Data::Text(t) if field.repeated || matches!(field.ty, Ty::Record | Ty::Json) => {
                    let raw = t.get(r);
                    if let Ok(v) = serde_json::from_str::<serde_json::Value>(raw) {
                        map.serialize_entry(&field.name, &v)?;
                    } else {
                        map.serialize_entry(&field.name, raw)?;
                    }
                }
                Data::Text(t) => map.serialize_entry(&field.name, t.get(r))?,
            }
        }
        map.end()
    }
}

impl serde::Serialize for FrameJsonRows<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeSeq;
        let mut seq = serializer.serialize_seq(Some(self.limit))?;
        for r in 0..self.limit {
            seq.serialize_element(&FrameJsonRow(self.frame, r))?;
        }
        seq.end()
    }
}

/// Fetches candidate column names for tables referenced in `sql` (from local SQLite cache
/// first, then live BQ metadata) and computes typo suggestions for `err`.
async fn error_suggestions(err: &str, sql: &str, project: &str, bq: &Client) -> Vec<String> {
    if crate::sql::diag::missing_identifier(err).is_none() {
        return vec![];
    }
    let toks = crate::sql::lex(sql);
    let tables = crate::sql::scope::Ctx::new(sql, &toks, (0, sql.len()), project).tables();
    if tables.is_empty() {
        return vec![];
    }
    let store = Store::open_readonly(&config::data_dir()).ok();
    let known: Vec<(TableRef, Option<TableInfo>)> = tables.into_iter().take(4).map(|t| (t.clone(), store.as_ref().and_then(|s| s.cache_get(&format!("ti/{}", t.full()))))).collect();
    let infos = futures::future::join_all(known.into_iter().map(async |(t, info)| match info {
        Some(i) => Some(i),
        None => bq.table(&t).await.ok(),
    }));
    let cands: Vec<_> = infos.await.iter().flatten().flat_map(|i| crate::sql::diag::collect_field_names(i.fields.iter())).collect();
    crate::sql::diag::suggest_columns(err, &cands)
}

fn emit_sql_error(err: &str, suggestions: &[String], as_json: bool) -> anyhow::Error {
    if as_json {
        let payload = json!({
            "ok": false,
            "error": err,
            "suggestions": suggestions,
        });
        println!("{}", serde_json::to_string_pretty(&payload).unwrap_or_default());
        anyhow::anyhow!("Query failed (see JSON error output)")
    } else if suggestions.is_empty() {
        anyhow::anyhow!("{err}")
    } else {
        anyhow::anyhow!("{err}\nHint: Did you mean: {}?", suggestions.join(", "))
    }
}

pub fn run(cfg: &Config, exec: ExecOpts) -> Result<()> {
    let project = resolve_project(exec.project, cfg)?;
    if exec.format == OutFormat::Parquet && exec.output.is_none() {
        bail!("--format=parquet requires --output=<file.parquet>");
    }

    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build()?;
    rt.block_on(async move {
        let bq = Client::for_command()?;
        let max_gb = exec.max_gb.unwrap_or(cfg.max_gb_billed);
        let opts = RunOpts {
            params: exec.params,
            location: exec.location.or_else(|| cfg.location.clone()),
            max_bytes: (max_gb > 0.0).then_some((max_gb * (1u64 << 30) as f64) as u64),
            slice: false,
            no_cache: exec.no_cache,
        };
        let dry = match bq.dry_run(&project, &exec.sql, &opts).await {
            Ok(d) => d,
            Err(e) => {
                let msg = e.to_string();
                let sugg = error_suggestions(&msg, &exec.sql, &project, &bq).await;
                return Err(emit_sql_error(&msg, &sugg, exec.json || exec.format == OutFormat::Json));
            }
        };
        let cost = util::cost(dry.bytes, cfg.usd_per_tib);
        let max_usd = exec.max_usd.unwrap_or(cfg.confirm_above_usd);
        let guard_ok = !dry.unknown && cost <= max_usd;

        if exec.dry_run {
            let findings = if exec.audit {
                crate::cli_ops::audit_query(&exec.sql, &dry, &bq, cfg.usd_per_tib, max_usd).await
            } else {
                vec![]
            };
            if exec.json || exec.format == OutFormat::Json {
                let mut payload = json!({
                    "ok": true,
                    "statement_type": dry.statement,
                    "bytes": dry.bytes,
                    "bytes_human": util::bytes(dry.bytes),
                    "estimated_usd": (cost * 1_000_000.0).round() / 1_000_000.0,
                    "unknown_cost": dry.unknown,
                    "precise": dry.precise,
                    "cost_guard_ok": guard_ok,
                    "max_usd": max_usd,
                    "referenced_tables": dry.tables.iter().map(TableRef::full).collect::<Vec<_>>(),
                    "schema": dry.fields.iter().map(field_json).collect::<Vec<_>>(),
                    "parameters": dry.params.iter().map(|(n, ty)| json!({"name": n, "type": ty.sql()})).collect::<Vec<_>>(),
                });
                if exec.audit {
                    payload["audit"] = serde_json::to_value(&findings)?;
                }
                println!("{}", serde_json::to_string_pretty(&payload)?);
            } else {
                let price = if dry.unknown { "$ ? (unknown)".into() } else { util::usd(cost) };
                println!("statement: {}", dry.statement);
                println!("bytes:     {} ({})", util::bytes(dry.bytes), dry.bytes);
                println!("estimate:  {price}");
                println!("guard_ok:  {} (limit {})", guard_ok, util::usd(max_usd));
                if !dry.tables.is_empty() {
                    let ts: Vec<String> = dry.tables.iter().map(TableRef::full).collect();
                    println!("tables:    {}", ts.join(", "));
                }
                if !dry.fields.is_empty() {
                    let cs: Vec<String> = dry.fields.iter().map(|f| format!("{}:{}", f.name, f.type_label())).collect();
                    println!("schema:    {}", cs.join(", "));
                }
                if exec.audit {
                    if findings.is_empty() {
                        println!("audit:     ✓ no cost or partition issues found");
                    } else {
                        println!("\nAUDIT FINDINGS ({}):", findings.len());
                        for f in &findings {
                            println!("  [{}] {}: {}", f.severity.to_uppercase(), f.code, f.message);
                            println!("         → {}", f.suggestion);
                        }
                    }
                }
            }
            return Ok(());
        }

        // Read-only SQL guardrail (on by default): only pure SELECT runs automatically.
        // Any DELETE, TRUNCATE, ALTER, INSERT, UPDATE, MERGE, DROP, CREATE, script, or
        // `--dest` table write requires explicit user approval with the full query
        // (interactive confirmation on TTY, or `--allow-write` after user approval).
        let as_json = exec.json || exec.format == OutFormat::Json;
        if let Some((ops, reason)) = write_guard_violation(cfg, &exec.sql, &dry.statement, exec.dest.as_deref(), exec.allow_write) {
            let interactive = !as_json && std::io::stdin().is_terminal() && std::io::stderr().is_terminal();
            if interactive {
                let mut err_out = std::io::stderr();
                let _ = writeln!(err_out, "\n⚠  READ-ONLY GUARDRAIL — Approval Required ({})", ops.join(", "));
                let _ = writeln!(err_out, "   {reason}");
                if let Some(dest) = &exec.dest {
                    let _ = writeln!(err_out, "   Destination: {dest} [{}]", exec.write_disp.label());
                }
                let price = if dry.unknown { "unknown cost".into() } else { format!("{} (~{})", util::bytes(dry.bytes), util::usd(cost)) };
                let _ = writeln!(err_out, "   Estimated scan: {price}\n");
                let _ = writeln!(err_out, "--- FULL QUERY ---");
                let _ = writeln!(err_out, "{}", exec.sql.trim());
                let _ = writeln!(err_out, "------------------");
                let _ = write!(err_out, "Approve and execute this non-SELECT operation? Type 'yes' to continue [N]: ");
                let _ = err_out.flush();
                let mut reply = String::new();
                let _ = std::io::stdin().read_line(&mut reply);
                if reply.trim() != "yes" {
                    bail!("Aborted: non-SELECT query was not approved");
                }
            } else {
                if as_json {
                    let payload = json!({
                        "ok": false,
                        "write_guard_blocked": true,
                        "operations": ops,
                        "destination": exec.dest,
                        "statement_type": dry.statement,
                        "sql": exec.sql,
                        "error": format!("{reason}. Present the full query to the user for explicit approval, then re-run with --allow-write."),
                    });
                    println!("{}", serde_json::to_string_pretty(&payload)?);
                    bail!("Blocked by read-only SQL guardrail");
                }
                bail!(
                    "Blocked by read-only SQL guardrail ({}): {reason}.\n\n--- FULL QUERY ---\n{}\n------------------\nOnly SELECT runs automatically. Review the full query and re-run with --allow-write to approve.",
                    ops.join(", "),
                    exec.sql.trim()
                );
            }
        }

        // Hard cost guard: `--max-usd` ALWAYS blocks above the cap; otherwise `confirm_above_usd`
        // blocks unless `--yes` is passed.
        let hard_block = exec.max_usd.is_some() && !guard_ok;
        let soft_block = !exec.yes && !guard_ok;
        if hard_block || soft_block {
            let reason = if dry.unknown {
                "Refusing to run query with unknown cost in headless mode (pass --yes to override)".to_string()
            } else {
                format!(
                    "Query scans {} (~{}), above max limit ({})",
                    util::bytes(dry.bytes),
                    util::usd(cost),
                    util::usd(max_usd)
                )
            };
            if exec.json || exec.format == OutFormat::Json {
                let payload = json!({
                    "ok": false,
                    "error": reason,
                    "bytes": dry.bytes,
                    "estimated_usd": cost,
                    "max_usd": max_usd,
                    "cost_guard_blocked": true,
                });
                println!("{}", serde_json::to_string_pretty(&payload)?);
                bail!("Blocked by cost guard");
            }
            bail!("{reason}");
        }

        // Materialize directly to destination BigQuery table when `--dest` is set.
        if let Some(dest_raw) = exec.dest {
            let dest = parse_table_ref(&dest_raw, Some(&project))?;
            let job = match bq.materialize(&project, &exec.sql, &dest, exec.write_disp, &opts).await {
                Ok(j) => j,
                Err(e) => {
                    let msg = e.to_string();
                    let sugg = error_suggestions(&msg, &exec.sql, &project, &bq).await;
                    return Err(emit_sql_error(&msg, &sugg, exec.json || exec.format == OutFormat::Json));
                }
            };
            let billed = job.billed.max(0) as u64;
            let actual_usd = util::cost(billed, cfg.usd_per_tib);
            if exec.json || exec.format == OutFormat::Json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "ok": true,
                        "job_id": job.id.id,
                        "destination": dest.full(),
                        "write_disposition": exec.write_disp.api(),
                        "bytes_billed": billed,
                        "estimated_usd": (actual_usd * 1_000_000.0).round() / 1_000_000.0,
                        "cache_hit": job.cache_hit,
                    }))?
                );
            } else {
                println!(
                    "Saved query result → {} [{}] ({} · ~{})",
                    dest.full(),
                    exec.write_disp.label(),
                    util::bytes(billed),
                    util::usd(actual_usd)
                );
            }
            return Ok(());
        }

        // Avoid downloading & decoding up to 10 MB of JSON rows only to discard them when
        // exporting Parquet via Storage Read API (or explicit `--storage-api` file export).
        let skip_first_rows = (exec.format == OutFormat::Parquet || (exec.storage_api && exec.output.is_some()))
            && exec.limit.is_none_or(|l| l > 20_000)
            && !exec.json
            && !exec.profile;
        let page_size = if skip_first_rows { 0 } else { exec.limit.map_or(20_000, |l| l.clamp(1, 20_000)) };
        let (job, first) = match bq.start_wait(&project, &exec.sql, &opts, page_size).await {
            Ok(x) => x,
            Err(e) => {
                let msg = e.to_string();
                let sugg = error_suggestions(&msg, &exec.sql, &project, &bq).await;
                return Err(emit_sql_error(&msg, &sugg, exec.json || exec.format == OutFormat::Json));
            }
        };

        let fields = Arc::new(first.frame.fields.clone());
        let total = first.total;
        let cap = exec.limit.map_or(total, |l| l.min(total));
        let ordered = has_outer_order_by(&exec.sql);

        // Structured JSON mode (`--json` or `--format=json` or `--profile`).
        if exec.json || exec.format == OutFormat::Json || exec.profile {
            let mut full = first.frame;
            if let Some(lim) = exec.limit
                && full.len as u64 > lim
            {
                let cols: Vec<usize> = (0..full.cols.len()).collect();
                let rows: Vec<u32> = (0..lim as u32).collect();
                full = full.take(&cols, &rows);
            }
            let src = Source::Job(job);
            if (full.len as u64) < cap {
                let want_storage = (exec.storage_api || cfg.storage_read_api) && (cap - full.len as u64) >= 40_000;
                let mut loaded_storage = false;
                if want_storage
                    && let Ok(Some(dest)) = bq.stored(&src).await
                {
                    let mut sf = Frame::new((*fields).clone());
                    let res = bq
                        .read_table_storage_opts(&project, &dest, &[], exec.limit, 0, ordered, |batch| {
                            sf.append(batch);
                            Ok(())
                        })
                        .await;
                    if res.is_ok() {
                        full = sf;
                        loaded_storage = true;
                    }
                }
                if !loaded_storage {
                    let mut stream = bq.rows_stream(src, fields.clone(), full.len as u64, cap);
                    while let Some((_, res, _)) = stream.next().await {
                        let (f, _) = res?;
                        if f.len == 0 {
                            break;
                        }
                        full.append(f);
                    }
                }
            }
            let prof = exec.profile.then(|| profile_frame(&full));
            if exec.json || exec.format == OutFormat::Json {
                #[derive(Serialize)]
                struct QueryJsonOut<'a> {
                    ok: bool,
                    total_rows: u64,
                    returned_rows: usize,
                    affected_rows: Option<i64>,
                    bytes_estimated: u64,
                    estimated_usd: f64,
                    schema: Vec<FieldJson>,
                    rows: FrameJsonRows<'a>,
                    #[serde(skip_serializing_if = "Option::is_none")]
                    profile: Option<Vec<ColumnProfileJson>>,
                }
                let payload = QueryJsonOut {
                    ok: true,
                    total_rows: total,
                    returned_rows: full.len,
                    affected_rows: first.affected,
                    bytes_estimated: dry.bytes,
                    estimated_usd: (cost * 1_000_000.0).round() / 1_000_000.0,
                    schema: fields.iter().map(field_json).collect(),
                    rows: FrameJsonRows::new(&full, None),
                    profile: prof,
                };
                match exec.output {
                    Some(p) => {
                        let mut w = std::io::BufWriter::with_capacity(64 * 1024, std::fs::File::create(p)?);
                        serde_json::to_writer_pretty(&mut w, &payload)?;
                        w.write_all(b"\n")?;
                        w.flush()?;
                    }
                    None => {
                        let mut w = std::io::BufWriter::with_capacity(64 * 1024, std::io::stdout().lock());
                        serde_json::to_writer_pretty(&mut w, &payload)?;
                        w.write_all(b"\n")?;
                        w.flush()?;
                    }
                }
            } else if let Some(p) = prof {
                print_profile_text("query result", full.len, total, &p);
            }
            return Ok(());
        }

        if fields.is_empty() {
            if let Some(n) = first.affected {
                eprintln!("{n} rows affected");
            }
            return Ok(());
        }

        let use_storage = ((exec.storage_api || cfg.storage_read_api) || exec.format == OutFormat::Parquet) && total > first.frame.len as u64;
        let src = Source::Job(job);

        match exec.output {
            Some(path) if exec.format != OutFormat::Tsv => {
                let fmt = match exec.format {
                    OutFormat::Csv => Format::Csv,
                    OutFormat::Jsonl => Format::Jsonl,
                    OutFormat::Parquet => Format::Parquet,
                    OutFormat::Tsv | OutFormat::Json => unreachable!(),
                };
                if use_storage && let Ok(Some(dest)) = bq.stored(&src).await {
                    if fmt == Format::Parquet {
                        // Pipeline Arrow RecordBatch streaming with Snappy Parquet encoding on a blocking thread.
                        let (btx, brx) = std::sync::mpsc::sync_channel::<(Arc<arrow_schema::Schema>, arrow_array::RecordBatch)>(8);
                        let p2 = path.clone();
                        let writer_task = tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
                            let mut pw: Option<Writer> = None;
                            while let Ok((schema, batch)) = brx.recv() {
                                let w = match pw.as_mut() {
                                    Some(w) => w,
                                    None => pw.insert(Writer::create_parquet_arrow(&p2, schema)?),
                                };
                                w.write_arrow_batch(&batch)?;
                            }
                            if let Some(w) = pw {
                                w.finish()?;
                            }
                            Ok(())
                        });
                        let res = bq
                            .read_table_storage_batches_opts(&project, &dest, &[], exec.limit, 0, ordered, |schema, batch| {
                                btx.send((schema, batch)).map_err(|_| anyhow::anyhow!("Parquet writer stopped"))
                            })
                            .await;
                        drop(btx);
                        if res.is_ok() {
                            writer_task.await??;
                            return Ok(());
                        }
                    } else {
                        let (ftx, frx) = std::sync::mpsc::sync_channel::<Frame>(8);
                        let p2 = path.clone();
                        let fields2 = fields.clone();
                        let writer_task = tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
                            let mut w = Writer::create(&p2, fmt, &fields2)?;
                            while let Ok(f) = frx.recv() {
                                w.write(&f)?;
                            }
                            w.finish()
                        });
                        let res = bq
                            .read_table_storage_opts(&project, &dest, &[], exec.limit, 0, ordered, |f| {
                                ftx.send(f).map_err(|_| anyhow::anyhow!("Writer stopped"))
                            })
                            .await;
                        drop(ftx);
                        if res.is_ok() {
                            writer_task.await??;
                            return Ok(());
                        }
                    }
                }
                let mut w = Writer::create(&path, fmt, &fields)?;
                let mut have = first.frame.len as u64;
                if have > cap {
                    let cols: Vec<usize> = (0..first.frame.cols.len()).collect();
                    let rows: Vec<u32> = (0..cap as u32).collect();
                    w.write(&first.frame.take(&cols, &rows))?;
                    have = cap;
                } else if have > 0 {
                    w.write(&first.frame)?;
                }
                if have < cap {
                    let mut stream = bq.rows_stream(src, fields.clone(), have, cap);
                    while let Some((_, res, _)) = stream.next().await {
                        let (f, _) = res?;
                        if f.len == 0 {
                            break;
                        }
                        w = tokio::task::spawn_blocking(move || w.write(&f).map(|()| w)).await??;
                    }
                }
                w.finish()?;
            }
            other => {
                let mut out: Box<dyn Write> = match other {
                    Some(p) => Box::new(std::io::BufWriter::with_capacity(64 * 1024, std::fs::File::create(p)?)),
                    None => Box::new(std::io::BufWriter::with_capacity(64 * 1024, std::io::stdout().lock())),
                };
                write_header(&mut out, &fields, exec.format)?;
                if use_storage && let Ok(Some(dest)) = bq.stored(&src).await {
                    let res = bq
                        .read_table_storage_opts(&project, &dest, &[], exec.limit, 0, ordered, |f| write_stream_rows(&mut out, &f, exec.format))
                        .await;
                    if res.is_ok() {
                        out.flush()?;
                        return Ok(());
                    }
                }
                let mut have = first.frame.len as u64;
                if have > cap {
                    let cols: Vec<usize> = (0..first.frame.cols.len()).collect();
                    let rows: Vec<u32> = (0..cap as u32).collect();
                    write_stream_rows(&mut out, &first.frame.take(&cols, &rows), exec.format)?;
                    have = cap;
                } else if have > 0 {
                    write_stream_rows(&mut out, &first.frame, exec.format)?;
                }
                if have < cap {
                    let mut stream = bq.rows_stream(src, fields.clone(), have, cap);
                    while let Some((_, res, _)) = stream.next().await {
                        let (f, _) = res?;
                        if f.len == 0 {
                            break;
                        }
                        write_stream_rows(&mut out, &f, exec.format)?;
                    }
                }
                out.flush()?;
            }
        }
        Ok(())
    })
}

/// True when `sql` has a top-level `ORDER BY` clause (outside parentheses).
pub fn has_outer_order_by(sql: &str) -> bool {
    let toks = crate::sql::lex(sql);
    let mut depth = 0i32;
    let mut prev_order = false;
    for t in &toks {
        if t.kind == crate::sql::Kind::Comment {
            continue;
        }
        let w = t.text(sql);
        match w {
            "(" | "[" => {
                depth += 1;
                prev_order = false;
            }
            ")" | "]" => {
                depth = (depth - 1).max(0);
                prev_order = false;
            }
            _ if depth == 0 => {
                if prev_order && w.eq_ignore_ascii_case("BY") {
                    return true;
                }
                prev_order = w.eq_ignore_ascii_case("ORDER");
            }
            _ => prev_order = false,
        }
    }
    false
}

// ---- `bqx schema` ------------------------------------------------------

pub fn run_schema(cfg: &Config, table: &str, project: Option<String>, sample: u64, as_json: bool) -> Result<()> {
    let fallback = resolve_project(project, cfg).ok();
    let tr = parse_table_ref(table, fallback.as_deref())?;
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    rt.block_on(async move {
        let bq = Client::for_command()?;
        let (info, sample_frame) = if sample > 0 {
            match bq.table_with_rows(&tr, 0, sample.min(500)).await {
                Ok((info, frame, _)) => (info, Some(frame)),
                Err(_) => (bq.table(&tr).await?, None),
            }
        } else {
            (bq.table(&tr).await?, None)
        };
        if as_json {
            let empty_frame = Frame::new(vec![]);
            let sf = sample_frame.as_ref().unwrap_or(&empty_frame);
            #[derive(Serialize)]
            struct SchemaJsonOut<'a> {
                ok: bool,
                table: String,
                kind: &'a str,
                rows: u64,
                bytes: u64,
                bytes_human: String,
                location: &'a str,
                description: &'a str,
                partition: Option<Value>,
                clustering: &'a [String],
                fields: Vec<FieldJson>,
                sample: FrameJsonRows<'a>,
            }
            let payload = SchemaJsonOut {
                ok: true,
                table: tr.full(),
                kind: &info.kind,
                rows: info.rows,
                bytes: info.bytes,
                bytes_human: util::bytes(info.bytes),
                location: &info.location,
                description: &info.description,
                partition: info.partition.as_ref().map(|(c, g)| json!({"column": c, "grain": g})),
                clustering: &info.clustering,
                fields: info.fields.iter().map(field_json).collect(),
                sample: FrameJsonRows::new(sf, Some(sample as usize)),
            };
            let mut w = std::io::BufWriter::new(std::io::stdout().lock());
            serde_json::to_writer_pretty(&mut w, &payload)?;
            w.write_all(b"\n")?;
            w.flush()?;
        } else {
            println!("{} ({}) · {} rows · {}", tr.full(), info.kind, util::count(info.rows), util::bytes(info.bytes));
            if let Some((col, grain)) = &info.partition {
                println!("partition:  {col} ({grain})");
            }
            if !info.clustering.is_empty() {
                println!("clustering: {}", info.clustering.join(", "));
            }
            if !info.description.is_empty() {
                println!("notes:      {}", util::one_line(&info.description, 120));
            }
            println!("\nCOLUMNS ({}):", info.fields.len());
            for f in &info.fields {
                println!("  {:<32} {}", f.name, f.type_label());
            }
            if let Some(f) = &sample_frame
                && f.len > 0
            {
                println!("\nFREE SAMPLE ({} rows):", f.len);
                let mut buf = String::new();
                for r in 0..f.len {
                    buf.clear();
                    crate::export::write_json_row(f, r, &mut buf);
                    println!("  {buf}");
                }
            }
        }
        Ok(())
    })
}

// ---- `bqx profile` -----------------------------------------------------

pub fn run_profile(cfg: &Config, table: &str, project: Option<String>, sample: u64, as_json: bool) -> Result<()> {
    let fallback = resolve_project(project, cfg).ok();
    let tr = parse_table_ref(table, fallback.as_deref())?;
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    rt.block_on(async move {
        let bq = Client::for_command()?;
        let want = sample.clamp(1, 5_000);
        let (info, frame, total) = bq.table_with_rows(&tr, 0, want).await?;
        let cols = profile_frame(&frame);
        if as_json {
            let payload = json!({
                "ok": true,
                "table": tr.full(),
                "sample_rows": frame.len,
                "total_rows": total.max(info.rows),
                "columns": cols,
            });
            println!("{}", serde_json::to_string_pretty(&payload)?);
        } else {
            print_profile_text(&tr.full(), frame.len, total.max(info.rows), &cols);
        }
        Ok(())
    })
}

fn print_profile_text(name: &str, sample_rows: usize, total_rows: u64, cols: &[ColumnProfileJson]) {
    println!("Profile: {name} (sampled {sample_rows} of {} rows)\n", util::count(total_rows));
    println!("{:<28} {:<12} {:>7} {:>9}  RANGE / TOP VALUES", "COLUMN", "TYPE", "NULL%", "DISTINCT");
    for c in cols {
        let extra = if !c.top_values.is_empty() && c.mean.is_none() {
            c.top_values
                .iter()
                .take(4)
                .map(|(v, n)| format!("{} ({n})", util::fit(v, 18)))
                .collect::<Vec<_>>()
                .join(", ")
        } else if !c.min.is_empty() || !c.max.is_empty() {
            let mut s = format!("{} .. {}", util::fit(&c.min, 16), util::fit(&c.max, 16));
            if let Some(m) = c.mean {
                s += &format!(" (avg {:.2})", m);
            }
            s
        } else {
            String::new()
        };
        println!("{:<28} {:<12} {:>6.1}% {:>9}  {}", util::fit(&c.name, 28), util::fit(&c.ty, 12), c.null_pct, c.distinct, extra);
    }
}

// ---- `bqx search` ------------------------------------------------------

#[derive(Serialize)]
struct SearchHit {
    table: String,
    project: String,
    dataset: String,
    name: String,
    kind: String,
    rows: u64,
    bytes: u64,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    matched_columns: Vec<String>,
}

pub fn run_search(cfg: &Config, term: &str, project: Option<String>, limit: usize, as_json: bool) -> Result<()> {
    #[derive(serde::Deserialize)]
    struct FieldName {
        name: String,
    }
    #[derive(serde::Deserialize)]
    struct LightInfo {
        r: TableRef,
        #[serde(default)]
        fields: Vec<FieldName>,
    }

    let store = Store::open_readonly(&config::data_dir()).ok();
    // Project ids are in lower case. The keys tell the project, so nothing of others is read.
    let filter_proj = project.or_else(|| cfg.project.clone()).map(|p| p.to_ascii_lowercase());
    let of = |kind: &str| filter_proj.as_ref().map_or(format!("{kind}/"), |p| format!("{kind}/{p}."));
    let mut tables: Vec<(String, String, Vec<TableItem>)> = store.as_ref().map_or_else(Vec::new, |s| s.cache_prefix(&of("tb")));
    let infos: Vec<LightInfo> = store.as_ref().map_or_else(Vec::new, |s| s.cache_prefix(&of("ti")));
    let info_map: HashMap<String, Vec<String>> = infos
        .into_iter()
        .map(|i| (i.r.full(), i.fields.into_iter().map(|f| f.name).collect()))
        .collect();

    // If local cache is empty for the requested project, try fetching dataset/table lists live.
    if tables.is_empty()
        && let Some(p) = filter_proj.clone().or_else(crate::bq::auth::gcloud_project)
    {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
        if let Ok(live) = rt.block_on(async {
            use futures::stream::{self, StreamExt};
            let bq = Client::for_command()?;
            let dss = bq.datasets_limit(&p, Some(20)).await?;
            let fetched: Vec<_> = stream::iter(dss.into_iter().map(|d| {
                let bq = bq.clone();
                let p = p.clone();
                async move {
                    let ts = bq.tables(&p, &d.id).await.ok()?;
                    Some((p, d.id, ts))
                }
            }))
            .buffer_unordered(8)
            .collect()
            .await;
            anyhow::Ok(fetched.into_iter().flatten().collect::<Vec<_>>())
        }) {
            tables = live;
        }
    }

    let q = term.trim().to_ascii_lowercase();
    let words: Vec<&str> = q.split_whitespace().collect();
    let mut scored: Vec<(i32, SearchHit)> = vec![];
    let mut full_buf = String::new();

    for (p, d, ts) in tables {
        if let Some(fp) = &filter_proj
            && !p.eq_ignore_ascii_case(fp)
        {
            continue;
        }
        for t in ts {
            full_buf.clear();
            full_buf.push_str(&p);
            full_buf.push('.');
            full_buf.push_str(&d);
            full_buf.push('.');
            full_buf.push_str(&t.id);
            let mut matched_columns = vec![];
            if !words.is_empty()
                && let Some(fields) = info_map.get(&full_buf)
            {
                for f in fields {
                    if words.iter().all(|w| util::contains_ci(f, w)) {
                        matched_columns.push(f.clone());
                    }
                }
            }
            let table_hit = words.is_empty() || words.iter().all(|w| util::contains_ci(&full_buf, w));
            if !table_hit && matched_columns.is_empty() {
                continue;
            }
            let mut score = 0i32;
            if t.id.eq_ignore_ascii_case(&q) {
                score += 1000;
            } else if util::contains_ci(&t.id, &q) {
                score += 400;
            } else if table_hit {
                score += 200;
            }
            score += (matched_columns.len() as i32 * 60).min(240);
            if t.bytes > 0 {
                score += 10;
            }
            scored.push((
                score,
                SearchHit {
                    table: full_buf.clone(),
                    project: p.clone(),
                    dataset: d.clone(),
                    name: t.id,
                    kind: t.kind,
                    rows: t.rows.max(0) as u64,
                    bytes: t.bytes.max(0) as u64,
                    matched_columns,
                },
            ));
        }
    }
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.table.cmp(&b.1.table)));
    let hits: Vec<SearchHit> = scored.into_iter().take(limit.max(1)).map(|x| x.1).collect();

    if as_json {
        println!("{}", serde_json::to_string_pretty(&json!({ "ok": true, "query": term, "count": hits.len(), "results": hits }))?);
    } else if hits.is_empty() {
        println!("No tables or cached columns matched '{term}'.");
    } else {
        for h in &hits {
            let cols = if h.matched_columns.is_empty() {
                String::new()
            } else {
                format!("  cols: {}", h.matched_columns.iter().take(5).cloned().collect::<Vec<_>>().join(", "))
            };
            println!("{:<58} {:<8} {:>9}{cols}", h.table, h.kind, util::bytes(h.bytes));
        }
    }
    Ok(())
}

// ---- `bqx dashboard` ---------------------------------------------------

#[derive(Serialize)]
struct WidgetValidation {
    id: String,
    title: String,
    kind: String,
    ok: bool,
    bytes: u64,
    estimated_usd: f64,
    columns: Vec<String>,
    errors: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    suggestions: Vec<String>,
}

/// Validates a dashboard TOML file by dry-running every widget in parallel for $0
/// and verifying every chart axis (`x`, `y`, `split`) exists in the output schema.
pub fn run_dashboard_validate(cfg: &Config, path: &Path, project: Option<String>, max_usd: Option<f64>, as_json: bool) -> Result<()> {
    let def = dashboard::load(path)?;
    let proj = project
        .or_else(|| (!def.project.is_empty()).then(|| def.project.clone()))
        .or_else(|| cfg.project.clone())
        .or_else(crate::bq::auth::gcloud_project)
        .filter(|p| !p.is_empty())
        .context("No Google Cloud project set in dashboard TOML, --project, or config")?;

    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build()?;
    let report = rt.block_on(async move {
        let bq = Client::for_command()?;
        let today = chrono::Utc::now().date_naive();
        let usd = cfg.usd_per_tib;
        let loc = cfg.location.clone();
        let range = def.date_range.clone();
        let filters = def.filters.clone();

        let checks = def.widgets.iter().enumerate().map(|(idx, w)| {
            let bq = bq.clone();
            let proj = proj.clone();
            let loc = loc.clone();
            let range = range.clone();
            let filters = filters.clone();
            let w = w.clone();
            async move {
                let mut errors = vec![];
                let mut suggestions = vec![];
                let mut bytes = 0u64;
                let mut columns = vec![];
                if w.sql.trim().is_empty() {
                    errors.push("Widget SQL is empty".into());
                } else {
                    let params = dashboard::bind_params(&w.sql, &range, &filters, today);
                    let opts = RunOpts { params, location: loc, max_bytes: None, slice: false, no_cache: false };
                    match bq.dry_run(&proj, &w.sql, &opts).await {
                        Ok(dry) => {
                            bytes = dry.bytes;
                            columns = dry.fields.iter().map(|f| f.name.clone()).collect();
                            let col_set: HashSet<String> = columns.iter().map(|c| c.to_ascii_lowercase()).collect();
                            if let Some(chart) = &w.chart {
                                if !chart.x.is_empty() && !col_set.contains(&chart.x.to_ascii_lowercase()) {
                                    errors.push(format!("chart.x column '{}' not in query output ({})", chart.x, columns.join(", ")));
                                }
                                for y in &chart.y {
                                    if !col_set.contains(&y.to_ascii_lowercase()) {
                                        errors.push(format!("chart.y column '{}' not in query output ({})", y, columns.join(", ")));
                                    }
                                }
                                if let Some(sp) = &chart.split
                                    && !sp.is_empty()
                                    && !col_set.contains(&sp.to_ascii_lowercase())
                                {
                                    errors.push(format!("chart.split column '{}' not in query output ({})", sp, columns.join(", ")));
                                }
                            }
                        }
                        Err(e) => {
                            let msg = e.to_string();
                            suggestions = error_suggestions(&msg, &w.sql, &proj, &bq).await;
                            errors.push(msg);
                        }
                    }
                }
                let cost = util::cost(bytes, usd);
                (
                    idx,
                    WidgetValidation {
                        id: w.id,
                        title: w.title,
                        kind: format!("{:?}", w.kind).to_lowercase(),
                        ok: errors.is_empty(),
                        bytes,
                        estimated_usd: (cost * 1_000_000.0).round() / 1_000_000.0,
                        columns,
                        errors,
                        suggestions,
                    },
                )
            }
        });
        let mut indexed: Vec<(usize, WidgetValidation)> = futures::stream::iter(checks).buffer_unordered(6).collect().await;
        indexed.sort_by_key(|x| x.0);
        let results: Vec<WidgetValidation> = indexed.into_iter().map(|x| x.1).collect();
        anyhow::Ok((def.name, results))
    })?;

    let (name, widgets) = report;
    let total_bytes: u64 = widgets.iter().map(|w| w.bytes).sum();
    let total_usd = util::cost(total_bytes, cfg.usd_per_tib);
    let limit = max_usd.unwrap_or(cfg.confirm_above_usd);
    let all_ok = widgets.iter().all(|w| w.ok) && total_usd <= limit;

    if as_json {
        let payload = json!({
            "ok": all_ok,
            "name": name,
            "path": path,
            "total_bytes": total_bytes,
            "total_bytes_human": util::bytes(total_bytes),
            "estimated_usd": (total_usd * 1_000_000.0).round() / 1_000_000.0,
            "max_usd": limit,
            "widgets": widgets,
        });
        println!("{}", serde_json::to_string_pretty(&payload)?);
    } else {
        println!("Dashboard: {name} ({}) · {} · ~{}", path.display(), util::bytes(total_bytes), util::usd(total_usd));
        for w in &widgets {
            let mark = if w.ok { "✓" } else { "✗" };
            println!("  {mark} [{}] {} — {} (~{})", w.kind, w.title, util::bytes(w.bytes), util::usd(w.estimated_usd));
            for e in &w.errors {
                println!("      error: {e}");
            }
            if !w.suggestions.is_empty() {
                println!("      hint:  Did you mean {}?", w.suggestions.join(", "));
            }
        }
        if total_usd > limit {
            println!("  ! Total refresh cost ({}) exceeds limit ({})", util::usd(total_usd), util::usd(limit));
        }
    }
    if !all_ok {
        bail!("Dashboard validation failed");
    }
    Ok(())
}

pub fn run_dashboard_list(cfg: &Config, as_json: bool) -> Result<()> {
    let dir = util::expand_home(&cfg.dashboards_dir);
    let list = dashboard::list(&dir);
    if as_json {
        let items: Vec<Value> = list
            .iter()
            .map(|d| {
                json!({
                    "name": d.def.name,
                    "path": d.path,
                    "project": d.def.project,
                    "date_range": d.def.date_range,
                    "widgets": d.def.widgets.len(),
                    "filters": d.def.filters.iter().map(|f| &f.name).collect::<Vec<_>>(),
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&json!({ "ok": true, "dir": dir, "dashboards": items }))?);
    } else if list.is_empty() {
        println!("No dashboards in {}", dir.display());
    } else {
        for d in &list {
            println!("{:<28} {:>2}w  {:<10} {}", d.def.name, d.def.widgets.len(), d.def.date_range, d.path.display());
        }
    }
    Ok(())
}

// ---- `bqx skill` -------------------------------------------------------

const SKILL_BODY_MD: &str = r#"# Using `bqx` for BigQuery (Agent Playbook)

Always prefer `bqx` over the legacy Python `bq` CLI: `bqx` enforces hard cost guards, returns structured `--json`, reads free samples without scanning billable bytes, and validates dashboards before opening.

## Decision Matrix & Exit Codes
| Goal | Command | BigQuery Cost |
|---|---|---|
| Verify auth, project & AI providers | `bqx doctor [--live] --json` | **$0** |
| Read team semantic definitions | `bqx context --json` | **$0** |
| List projects, datasets, tables, jobs | `bqx ls [project[.dataset]] [--jobs] --json` | **$0** |
| Search cached tables & columns | `bqx search "<term>" --json` | **$0** |
| Inspect schema + sample / preview rows | `bqx schema <table> --sample 5 --json`, `bqx head <table> -n 20 --json` | **$0** |
| View DDL or inspect a past job | `bqx show <table> --ddl`, `bqx show --job <id> --json` | **$0** |
| Recursive table & `STRUCT` schema diff | `bqx schema-diff <A> <B> --fail-on-diff --json` | **$0** |
| Column profile (nulls, min/max, top values) | `bqx profile <table> --sample 500 --json` | **$0** |
| Validate SQL, cost & partition audit | `bqx dry-run -e "..." --audit --max-usd 0.25 --json` | **$0** |
| Validate dashboard SQL & chart bindings | `bqx dashboard validate <board.toml> --json` | **$0** |
| Table lineage & FinOps spend | `bqx lineage <table> --days 14 --json`, `bqx spend --days 7 --by shape --json` | Metadata scan |
| Execute query / export Parquet / materialize | `bqx query -e "..." --max-usd 0.25 [--format=parquet -o f.parquet] [--dest p.d.t] --json` | Cost-guarded |
| Dimension-matched SQL/table diff | `bqx diff <a.sql\|A> <b.sql\|B> --by k1,k2 --max-usd 0.50 --fail-on-diff --json` | Cost-guarded |
| Data quality & freshness assertions | `bqx check <checks.toml> --max-usd 0.25 --json` | Batched / $0 metadata |
| Load local Parquet/CSV/TSV/JSONL | `bqx load <file> <table> [--replace\|--append] --json` | **$0** load job |
| Job lifecycle control | `bqx wait <job_id> --json`, `bqx cancel <job_id> --json` | **$0** |

- **Exit codes**: `0` = success (`"ok": true`); non-zero = blocked by cost guard, SQL/API error, `--fail-on-diff` mismatch, failed `bqx check` assertion, or breached `--check` dashboard alert.
- Both `project.dataset.table` and legacy `project:dataset.table` syntax are accepted everywhere; flags may appear before or after the subcommand.

## 0. Verify GCP auth, BigQuery reachability & AI providers ($0)
```bash
bqx doctor --json
bqx doctor --live --json   # also runs an end-to-end ping on the active AI provider
```

## 1. Discover tables, context & schemas ($0)
```bash
# Read team/repo semantic definitions (.bqx/context.md) first if present
bqx context --json

# Live list of projects, datasets, tables, or recent jobs
bqx ls --json
bqx ls project.dataset --json
bqx ls --jobs --status failed --json

# Search cached datasets, tables, and column names
bqx search "orders" --json

# Inspect full schema, partition/cluster keys, and 5 free sample rows ($0 scan)
bqx schema project.dataset.table --sample 5 --json
bqx show project.dataset.table --ddl        # print view SQL
bqx show --job <job_id> --json              # inspect job stages, slot_ms, SQL
bqx head project.dataset.table -n 20 --json # zero-cost preview rows

# Zero-cost recursive schema & STRUCT diff between staging and prod ($0 scan):
bqx schema-diff prod.shop.orders stg.shop.orders --fail-on-diff --json

# Inspect upstream tables, downstream views, and frequent queries:
bqx lineage project.dataset.table --days 14 --json
# Profile column nulls, distinct counts, min/max, and top enum values ($0 scan):
bqx profile project.dataset.table --sample 500 --json
```

## 2. Dry-run & audit before running ($0)
```bash
bqx dry-run -e "SELECT status, COUNT(*) AS n FROM \`project.dataset.table\` WHERE created_at >= TIMESTAMP_SUB(CURRENT_TIMESTAMP(), INTERVAL 7 DAY) GROUP BY 1" --audit --max-usd 0.25 --json
```
- Check `cost_guard_ok`, `audit` findings (unfiltered partitions, `SELECT *`), `bytes`, `estimated_usd`, and `schema`.
- On typo errors, `bqx` includes `suggestions` ("Did you mean ...") from the referenced table schemas.

## 3. Execute cost-guarded queries, diffs, quality checks, spend & loads
```bash
bqx query -e "SELECT ..." --max-usd 0.25 --limit 100 --json
# Fast zero-copy Arrow Parquet export (auto-uses Storage Read API for multi-page exports):
bqx query -e "SELECT ..." --format=parquet -o out.parquet --max-usd 0.50
# Benchmark without BigQuery cache or materialize to a table:
bqx query -e "SELECT ..." --no-cache --dest project.dataset.out --replace --max-usd 0.50 --json
# Dimension-matched SQL / table regression diffing (verifies refactors!):
bqx diff old.sql new.sql --by day,status --max-usd 0.50 --fail-on-diff --json
# FinOps spend grouped by normalized query shape, user, or table:
bqx spend --days 7 --by shape --json
# Load local Parquet/CSV/TSV/JSONL into BigQuery (multipart <=4MB, resumable >4MB):
bqx load data.parquet project.dataset.staging --replace --json
# Wait on or cancel a running BigQuery job:
bqx wait <job_id> --json
bqx cancel <job_id> --json
```
- Always set `--max-usd` (e.g. `0.25`) so an accidental full-table scan is blocked before execution.
- **Read-only guardrail (on by default)**: Only pure `SELECT` queries run automatically. `DELETE`, `TRUNCATE`, `ALTER`, `INSERT`, `UPDATE`, `MERGE`, `DROP`, `CREATE`, procedural scripts, and `--dest` writes are **blocked by default** (even with `--yes`). NEVER pass `--allow-write` without first showing the user the **full SQL query** and receiving their explicit approval.
- Use `--param name=value` or `--param day:DATE=2026-01-01` for parameterized SQL.

## 4. Data Quality & Freshness Checks (`bqx check`)
Scaffold or author a `checks.toml` file (pure metadata checks cost **$0**; column rules batch into one scan per table):
```toml
project = "my-gcp-project"

[[table]]
ref = "my-gcp-project.analytics.orders"
where = "DATE(created_at) >= CURRENT_DATE() - 7"
min_rows = 100
max_age_minutes = 120
freshness_column = "created_at"
not_null = ["order_id", "status"]
unique = ["order_id"]
max_null_pct = { coupon_code = 80.0 }

[[table.rule]]
name = "cancel_rate_pct"
expr = "100.0 * COUNTIF(status = 'Cancelled') / COUNT(*)"
max = 15.0
```
```bash
bqx check init checks.toml
bqx check checks.toml --dry-run --json
bqx check checks.toml --max-usd 0.25 --json
```

## 5. Author, validate & snapshot mini-dashboards
Dashboards live in `~/.config/bqx/dashboards/*.toml`:
```toml
name = "Orders Monitor"
project = "my-gcp-project"
date_range = "14d" # 1d | 7d | 14d | 30d | 90d | YYYY-MM-DD..YYYY-MM-DD

[[filters]]
name = "status"
ty = "STRING"
value = ""
options = ["Complete", "Processing", "Shipped"]

[[widgets]]
id = "w_total"
title = "Total Orders"
kind = "tile"      # tile | chart | table
width = "half"     # half | full
warn_below = 100.0 # optional KPI alert threshold (also warn_above)
sql = """
SELECT COUNT(*) AS orders
FROM `project.dataset.orders`
WHERE DATE(created_at) BETWEEN @start_date AND @end_date
  AND (@status = '' OR status = @status)
"""

[[widgets]]
id = "w_daily"
title = "Daily Orders by Status"
kind = "chart"
width = "full"
sql = """
SELECT DATE(created_at) AS day, status, COUNT(*) AS orders
FROM `project.dataset.orders`
WHERE DATE(created_at) BETWEEN @start_date AND @end_date
GROUP BY 1, 2 ORDER BY 1
"""
[widgets.chart]
x = "day"
y = ["orders"]
split = "status"
agg = "sum"
bars = false
```
Validate for $0, snapshot to Markdown/JSON (with alert exit codes), list, or open in the TUI:
```bash
bqx dashboard list --json
bqx dashboard validate ~/.config/bqx/dashboards/orders-monitor.toml --json
bqx dashboard snapshot ~/.config/bqx/dashboards/orders-monitor.toml --check --json
bqx dashboard open ~/.config/bqx/dashboards/orders-monitor.toml
```
"#;

/// Generates the version-stamped `SKILL.md` matching the running `bqx` binary.
pub fn skill_markdown() -> String {
    format!(
        "---\nname: bqx\nversion: {}\ndescription: Safe, cost-guarded BigQuery exploration, profiling, querying, schema-diff, quality checks, and dashboard authoring via the `bqx` CLI. Prefer `bqx` over legacy `bq`.\n---\n\n<!-- bqx-skill-version: {} -->\n\n{}",
        env!("CARGO_PKG_VERSION"),
        env!("CARGO_PKG_VERSION"),
        SKILL_BODY_MD
    )
}

/// Extracts the stamped version from an installed `SKILL.md`, if present.
pub fn parse_skill_version(md: &str) -> Option<String> {
    for line in md.lines().take(12) {
        if let Some(rest) = line.strip_prefix("version:") {
            let v = rest.trim().trim_matches('"').trim_matches('\'');
            if !v.is_empty() {
                return Some(v.to_string());
            }
        }
        if let Some(rest) = line.strip_prefix("<!-- bqx-skill-version:")
            && let Some(v) = rest.strip_suffix("-->")
        {
            let v = v.trim();
            if !v.is_empty() {
                return Some(v.to_string());
            }
        }
    }
    None
}

/// Known global agent skill install locations `(label, path)`.
pub fn skill_target_paths() -> Vec<(&'static str, PathBuf)> {
    let Some(home) = dirs::home_dir() else { return vec![] };
    vec![
        ("claude", home.join(".claude").join("skills").join("bqx").join("SKILL.md")),
        ("codex", home.join(".codex").join("skills").join("bqx").join("SKILL.md")),
        ("antigravity", home.join(".gemini").join("config").join("skills").join("bqx").join("SKILL.md")),
        ("agents", home.join(".agents").join("skills").join("bqx").join("SKILL.md")),
    ]
}

/// Reports installed global `SKILL.md` files and whether each matches the current binary version.
/// Returns `(label, path, installed_version_or_none, up_to_date)`.
pub fn installed_skill_states() -> Vec<(&'static str, PathBuf, Option<String>, bool)> {
    let want = env!("CARGO_PKG_VERSION");
    skill_target_paths()
        .into_iter()
        .filter(|(_, p)| p.is_file())
        .map(|(label, path)| {
            let ver = std::fs::read_to_string(&path).ok().and_then(|s| parse_skill_version(&s));
            let fresh = ver.as_deref() == Some(want);
            (label, path, ver, fresh)
        })
        .collect()
}

pub fn run_skill(install: bool, target: Option<&str>, dir: Option<&Path>) -> Result<()> {
    let content = skill_markdown();
    if !install {
        print!("{content}");
        return Ok(());
    }
    let dest_dirs: Vec<PathBuf> = if let Some(d) = dir {
        vec![d.to_path_buf()]
    } else {
        let home = dirs::home_dir().context("Could not determine home directory")?;
        match target.unwrap_or("claude").to_ascii_lowercase().as_str() {
            "claude" => vec![home.join(".claude").join("skills").join("bqx")],
            "codex" => vec![home.join(".codex").join("skills").join("bqx")],
            "antigravity" | "agy" => vec![home.join(".gemini").join("config").join("skills").join("bqx")],
            "agents" => vec![home.join(".agents").join("skills").join("bqx")],
            "workspace" | "project" => vec![std::env::current_dir()?.join(".agents").join("skills").join("bqx")],
            "all" => vec![
                home.join(".claude").join("skills").join("bqx"),
                home.join(".codex").join("skills").join("bqx"),
                home.join(".gemini").join("config").join("skills").join("bqx"),
                home.join(".agents").join("skills").join("bqx"),
            ],
            other => bail!("Unknown skill target '{other}'. Use claude, codex, antigravity, agents, workspace, all, or --dir <PATH>"),
        }
    };
    for dest_dir in dest_dirs {
        std::fs::create_dir_all(&dest_dir)?;
        let path = dest_dir.join("SKILL.md");
        std::fs::write(&path, &content)?;
        println!("Installed bqx v{} agent skill to {}", env!("CARGO_PKG_VERSION"), path.display());
    }
    Ok(())
}

// ---- Row Writers -------------------------------------------------------

fn write_header(out: &mut dyn Write, fields: &[Field], fmt: OutFormat) -> Result<()> {
    match fmt {
        OutFormat::Csv => {
            let mut w = csv::WriterBuilder::new().from_writer(vec![]);
            w.write_record(fields.iter().map(|f| f.name.as_str()))?;
            out.write_all(&w.into_inner()?)?;
        }
        OutFormat::Tsv => {
            let names: Vec<&str> = fields.iter().map(|f| f.name.as_str()).collect();
            writeln!(out, "{}", names.join("\t"))?;
        }
        OutFormat::Jsonl | OutFormat::Json | OutFormat::Parquet => {}
    }
    Ok(())
}

pub fn write_stream_rows(out: &mut dyn Write, f: &Frame, fmt: OutFormat) -> Result<()> {
    match fmt {
        OutFormat::Csv => crate::export::write_csv_rows(out, f),
        OutFormat::Tsv => {
            let mut buf = String::with_capacity(f.cols.len() * 16);
            for r in 0..f.len {
                for (i, c) in f.cols.iter().enumerate() {
                    if i > 0 {
                        out.write_all(b"\t")?;
                    }
                    buf.clear();
                    c.write(r, &mut buf);
                    if buf.bytes().any(|b| matches!(b, b'\t' | b'\n' | b'\r')) {
                        let clean = buf.replace(['\t', '\n', '\r'], " ");
                        out.write_all(clean.as_bytes())?;
                    } else {
                        out.write_all(buf.as_bytes())?;
                    }
                }
                out.write_all(b"\n")?;
            }
            Ok(())
        }
        OutFormat::Jsonl => crate::export::write_jsonl_rows(out, f),
        OutFormat::Json | OutFormat::Parquet => bail!("Format cannot stream row-by-row"),
    }
}

/// Returns `Some((ops, reason))` when `cfg.read_only_guard` blocks a non-SELECT
/// query or `--dest` write without `--allow-write`.
pub fn write_guard_violation(
    cfg: &Config,
    sql: &str,
    dry_statement: &str,
    dest: Option<&str>,
    allow_write: bool,
) -> Option<(Vec<String>, String)> {
    if !cfg.read_only_guard || allow_write {
        return None;
    }
    let mut ops = crate::sql::classify_write(sql, dry_statement).ops().to_vec();
    if dest.is_some() && !ops.iter().any(|o| o == "MATERIALIZE") {
        ops.push("MATERIALIZE".into());
    }
    if ops.is_empty() {
        return None;
    }
    let reason = if let Some(d) = dest {
        format!("Writing query results to `{d}` requires explicit approval")
    } else {
        format!("Non-SELECT operation ({}) requires explicit approval", ops.join(", "))
    };
    Some((ops, reason))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_formats_params_and_table_refs() {
        assert_eq!(OutFormat::parse("CSV").unwrap(), OutFormat::Csv);
        assert_eq!(OutFormat::parse("ndjson").unwrap(), OutFormat::Jsonl);
        assert_eq!(OutFormat::parse("json").unwrap(), OutFormat::Json);
        assert_eq!(OutFormat::parse("tsv").unwrap(), OutFormat::Tsv);
        assert_eq!(OutFormat::parse("parquet").unwrap(), OutFormat::Parquet);
        assert!(OutFormat::parse("xml").is_err());

        let p = parse_param("limit=10").unwrap();
        assert_eq!((p.name.as_str(), p.ty, p.value.as_str()), ("limit", Ty::Int, "10"));
        let p = parse_param("day:DATE=2026-01-01").unwrap();
        assert_eq!((p.name.as_str(), p.ty, p.value.as_str()), ("day", Ty::Date, "2026-01-01"));
        let p = parse_param("zip=00123").unwrap();
        assert_eq!((p.name.as_str(), p.ty, p.value.as_str()), ("zip", Ty::String, "00123"));

        let tr = parse_table_ref("`my-proj.shop.orders`", None).unwrap();
        assert_eq!(tr.full(), "my-proj.shop.orders");
        let tr_colon = parse_table_ref("my-proj:shop.orders", None).unwrap();
        assert_eq!(tr_colon.full(), "my-proj.shop.orders");
        let tr_legacy = parse_table_ref("google.com:my-proj:shop.orders", None).unwrap();
        assert_eq!(tr_legacy.full(), "google.com:my-proj.shop.orders");
        let tr2 = parse_table_ref("shop.orders", Some("my-proj")).unwrap();
        assert_eq!(tr2.full(), "my-proj.shop.orders");
        assert!(parse_table_ref("shop.orders", None).is_err());
    }

    #[test]
    fn write_guard_blocks_non_select_and_dest_until_allowed() {
        let mut cfg = Config::default();
        assert!(cfg.read_only_guard, "read_only_guard should be enabled by default");

        // Pure SELECT is allowed automatically.
        assert!(write_guard_violation(&cfg, "SELECT 1", "SELECT", None, false).is_none());

        // Non-SELECT writes are blocked by default.
        for (sql, stmt, want_op) in [
            ("DELETE FROM `p.d.t` WHERE id = 1", "DELETE", "DELETE"),
            ("TRUNCATE TABLE `p.d.t`", "TRUNCATE_TABLE", "TRUNCATE"),
            ("ALTER TABLE `p.d.t` ADD COLUMN x STRING", "ALTER_TABLE", "ALTER"),
            ("INSERT INTO `p.d.t` SELECT 1", "INSERT", "INSERT"),
            ("UPDATE `p.d.t` SET x = 1 WHERE true", "UPDATE", "UPDATE"),
            ("DROP TABLE `p.d.t`", "DROP_TABLE", "DROP"),
            ("CREATE TABLE `p.d.t2` AS SELECT 1", "CREATE_TABLE_AS_SELECT", "CREATE"),
        ] {
            let (ops, _) = write_guard_violation(&cfg, sql, stmt, None, false).expect(sql);
            assert!(ops.iter().any(|o| o == want_op), "{sql} -> {ops:?}");
            // Passing `--allow-write` explicitly permits it.
            assert!(write_guard_violation(&cfg, sql, stmt, None, true).is_none());
        }

        // `--dest` materialization of a SELECT also requires explicit approval.
        let (ops, reason) = write_guard_violation(&cfg, "SELECT 1", "SELECT", Some("p.d.out"), false).unwrap();
        assert_eq!(ops, vec!["MATERIALIZE"]);
        assert!(reason.contains("p.d.out"));
        assert!(write_guard_violation(&cfg, "SELECT 1", "SELECT", Some("p.d.out"), true).is_none());

        // Turning `read_only_guard = false` disables the guard.
        cfg.read_only_guard = false;
        assert!(write_guard_violation(&cfg, "DELETE FROM `p.d.t` WHERE true", "DELETE", None, false).is_none());
    }

    #[test]
    fn streams_csv_tsv_jsonl_and_profiles_frames() {
        let mut f = Frame::new(vec![Field::new("city", Ty::String), Field::new("n", Ty::Int)]);
        f.cols[0].push_str("Oslo, NO");
        f.cols[1].push_int(42);
        f.cols[0].push_str("Rome");
        f.cols[1].push_int(18);
        f.len = 2;

        let mut csv = vec![];
        write_header(&mut csv, &f.fields, OutFormat::Csv).unwrap();
        write_stream_rows(&mut csv, &f, OutFormat::Csv).unwrap();
        assert_eq!(String::from_utf8(csv).unwrap(), "city,n\n\"Oslo, NO\",42\nRome,18\n");

        let mut jsonl = vec![];
        write_stream_rows(&mut jsonl, &f, OutFormat::Jsonl).unwrap();
        assert!(String::from_utf8(jsonl).unwrap().contains(r#"{"city":"Oslo, NO","n":42}"#));

        let prof = profile_frame(&f);
        assert_eq!(prof.len(), 2);
        assert_eq!(prof[0].distinct, 2);
        assert_eq!(prof[1].mean, Some(30.0));
    }

    #[test]
    fn skill_installs_with_version_stamp_and_parses_back() {
        let dir = tempfile::tempdir().unwrap();
        run_skill(true, None, Some(dir.path())).unwrap();
        let md = std::fs::read_to_string(dir.path().join("SKILL.md")).unwrap();
        assert_eq!(parse_skill_version(&md).as_deref(), Some(env!("CARGO_PKG_VERSION")));
        assert!(md.contains("bqx dry-run") && md.contains("bqx dashboard validate") && md.contains("bqx doctor") && md.contains("bqx check") && md.contains("bqx schema-diff"));
    }

    /// CI freshness guard: fails immediately if a CLI subcommand, version entry,
    /// or architecture rule drifts out of README.md, CHANGELOG.md, CLAUDE.md, or SKILL.md.
    #[test]
    fn docs_and_skill_stay_in_sync_with_cli() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let readme = std::fs::read_to_string(root.join("README.md")).unwrap();
        let claude = std::fs::read_to_string(root.join("CLAUDE.md")).unwrap();
        let arch = std::fs::read_to_string(root.join("ARCHITECTURE.md")).unwrap();
        let changelog = std::fs::read_to_string(root.join("CHANGELOG.md")).unwrap();
        let skill = skill_markdown();

        let all_cmds = [
            "query",
            "dry-run",
            "diff",
            "schema-diff",
            "check",
            "doctor",
            "ls",
            "head",
            "show",
            "schema",
            "search",
            "profile",
            "lineage",
            "spend",
            "load",
            "cancel",
            "wait",
            "dashboard",
            "context",
            "skill",
            "completions",
        ];
        for cmd in all_cmds {
            assert!(
                crate::cli_ops::subcommand_help(cmd).is_some(),
                "subcommand `{cmd}` missing from cli_ops::subcommand_help"
            );
            assert!(
                readme.contains(&format!("bqx {cmd}")),
                "subcommand `{cmd}` missing from README.md"
            );
        }

        let agent_cmds = [
            "doctor",
            "context",
            "ls",
            "search",
            "schema",
            "show",
            "head",
            "schema-diff",
            "lineage",
            "profile",
            "dry-run",
            "query",
            "diff",
            "check",
            "spend",
            "load",
            "wait",
            "cancel",
            "dashboard",
        ];
        for cmd in agent_cmds {
            assert!(
                skill.contains(&format!("bqx {cmd}")),
                "agent subcommand `{cmd}` missing from SKILL.md"
            );
        }

        // Current package version must appear in CHANGELOG.md and SKILL.md.
        let ver = env!("CARGO_PKG_VERSION");
        assert!(changelog.contains(&format!("v{ver}")), "CHANGELOG.md missing entry for v{ver}");
        assert_eq!(parse_skill_version(&skill).as_deref(), Some(ver));

        // Guard against known stale references returning to docs.
        assert!(!claude.contains("confirmed_url"), "CLAUDE.md has stale confirmed_url reference");
        assert!(!claude.contains("`src/ai.rs`"), "CLAUDE.md has stale single-file src/ai.rs reference");
        assert!(arch.contains("ai_studio.rs") && arch.contains("cli_doctor.rs"));
    }
}

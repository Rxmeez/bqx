//! Data Quality & Freshness Assertions (`bqx check checks.toml`).
//! Batches column assertions into a single BigQuery scan per table while
//! executing pure row-count / modification-time freshness checks for $0 via
//! table metadata. Exits non-zero on assertion failure for CI & cron alerts.
use crate::bq::client::{Client, RunOpts};
use crate::bq::types::TableRef;
use crate::cli::parse_table_ref;
use crate::config::Config;
use crate::util;
use anyhow::{Context, Result, bail};
use futures::{FutureExt, StreamExt, TryStreamExt};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::Path;

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
// A misspelt key would be a check that never runs and never fails.
#[serde(deny_unknown_fields)]
pub struct CheckSuite {
    #[serde(default)]
    pub project: String,
    #[serde(default)]
    pub location: Option<String>,
    #[serde(default, rename = "table")]
    pub tables: Vec<TableCheck>,
    #[serde(default, rename = "sql_check")]
    pub sql_checks: Vec<SqlCheck>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TableCheck {
    #[serde(rename = "ref")]
    pub table_ref: String,
    #[serde(default, rename = "where")]
    pub where_sql: String,
    /// Free $0 metadata check (or post-WHERE count if `where` is set).
    #[serde(default)]
    pub min_rows: Option<u64>,
    #[serde(default)]
    pub max_rows: Option<u64>,
    /// Maximum allowed age in minutes (uses free `lastModifiedTime` unless `freshness_column` is set).
    #[serde(default)]
    pub max_age_minutes: Option<u64>,
    /// Optional TIMESTAMP/DATETIME/DATE column for SQL freshness (`MAX(col)`).
    #[serde(default)]
    pub freshness_column: Option<String>,
    /// Columns that must contain 0 NULLs.
    #[serde(default)]
    pub not_null: Vec<String>,
    /// Columns whose non-null values must be 100% unique.
    #[serde(default)]
    pub unique: Vec<String>,
    /// Maximum allowed NULL percentage per column: `{ col = 1.0 }`.
    #[serde(default)]
    pub max_null_pct: std::collections::BTreeMap<String, f64>,
    /// Custom aggregate SQL expressions evaluated inside the same single table scan.
    #[serde(default, rename = "rule")]
    pub rules: Vec<RuleCheck>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RuleCheck {
    pub name: String,
    /// Aggregate SQL expression returning a single number (e.g. `100.0 * COUNTIF(status='Cancelled') / COUNT(*)`).
    pub expr: String,
    #[serde(default)]
    pub min: Option<f64>,
    #[serde(default)]
    pub max: Option<f64>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SqlCheck {
    pub name: String,
    pub sql: String,
    #[serde(default)]
    pub expect_zero: bool,
    #[serde(default)]
    pub min: Option<f64>,
    #[serde(default)]
    pub max: Option<f64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct AssertionResult {
    pub target: String,
    pub name: String,
    pub ok: bool,
    pub detail: String,
    pub bytes: u64,
}

pub const STARTER_CHECKS_TOML: &str = r#"# bqx Data Quality & Freshness Checks
# Run with: bqx check checks.toml [--dry-run] [--json]
project = ""

[[table]]
ref = "bigquery-public-data.thelook_ecommerce.orders"
# Filter partition column so checks stay fast and cheap:
where = "created_at >= TIMESTAMP_SUB(CURRENT_TIMESTAMP(), INTERVAL 30 DAY)"
min_rows = 100
not_null = ["order_id", "user_id", "status"]
unique = ["order_id"]

[table.max_null_pct]
shipped_at = 60.0

[[table.rule]]
name = "cancel_rate_under_25pct"
expr = "100.0 * COUNTIF(status = 'Cancelled') / NULLIF(COUNT(*), 0)"
max = 25.0

[[sql_check]]
name = "no_negative_order_ids"
sql = """
SELECT COUNT(*) AS bad_rows
FROM `bigquery-public-data.thelook_ecommerce.orders`
WHERE order_id < 0
"""
expect_zero = true
"#;

pub fn load_suite(path: &Path) -> Result<CheckSuite> {
    let raw = std::fs::read_to_string(path).with_context(|| format!("Could not read {}", path.display()))?;
    let suite: CheckSuite = toml::from_str(&raw).with_context(|| format!("Invalid checks TOML in {}", path.display()))?;
    anyhow::ensure!(!suite.tables.is_empty() || !suite.sql_checks.is_empty(), "No checks in {}: it needs a [[table]] or a [[sql_check]]", path.display());
    Ok(suite)
}

/// Builds a single batched SQL query for all SQL-level assertions on `tc`,
/// or `None` if all assertions on `tc` can be answered for $0 via table metadata.
pub fn build_table_sql(full_table: &str, tc: &TableCheck) -> Option<(String, Vec<String>)> {
    let mut selects: Vec<(String, String)> = vec![];
    let need_count = !tc.where_sql.trim().is_empty() && (tc.min_rows.is_some() || tc.max_rows.is_some())
        || !tc.not_null.is_empty()
        || !tc.unique.is_empty()
        || !tc.max_null_pct.is_empty();
    if need_count {
        selects.push(("__row_count".into(), "COUNT(*)".into()));
    }
    if let Some(col) = &tc.freshness_column
        && tc.max_age_minutes.is_some()
    {
        selects.push((
            "__age_minutes".into(),
            format!("TIMESTAMP_DIFF(CURRENT_TIMESTAMP(), CAST(MAX(`{col}`) AS TIMESTAMP), MINUTE)"),
        ));
    }
    for col in &tc.not_null {
        selects.push((format!("__nulls_{col}"), format!("COUNTIF(`{col}` IS NULL)")));
    }
    for col in &tc.unique {
        selects.push((
            format!("__dups_{col}"),
            format!("COUNT(`{col}`) - COUNT(DISTINCT `{col}`)"),
        ));
    }
    for col in tc.max_null_pct.keys() {
        selects.push((
            format!("__nullpct_{col}"),
            format!("100.0 * COUNTIF(`{col}` IS NULL) / NULLIF(COUNT(*), 0)"),
        ));
    }
    for (i, r) in tc.rules.iter().enumerate() {
        selects.push((format!("__rule_{i}"), format!("CAST(({}) AS FLOAT64)", r.expr)));
    }
    if selects.is_empty() {
        return None;
    }
    let cols_sql = selects
        .iter()
        .map(|(alias, expr)| format!("  {expr} AS `{alias}`"))
        .collect::<Vec<_>>()
        .join(",\n");
    let where_clause = if tc.where_sql.trim().is_empty() {
        String::new()
    } else {
        format!("\nWHERE {}", tc.where_sql.trim())
    };
    let sql = format!("SELECT\n{cols_sql}\nFROM `{full_table}`{where_clause}");
    let aliases = selects.into_iter().map(|(a, _)| a).collect();
    Some((sql, aliases))
}

pub fn run_check_init(path: Option<&Path>) -> Result<()> {
    let dest = path.unwrap_or_else(|| Path::new("checks.toml"));
    if dest.exists() {
        bail!("{} already exists", dest.display());
    }
    std::fs::write(dest, STARTER_CHECKS_TOML)?;
    println!("Created starter data quality suite at {}", dest.display());
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn run_check(
    cfg: &Config,
    path: &Path,
    project: Option<String>,
    location: Option<String>,
    max_usd: Option<f64>,
    dry_run_only: bool,
    yes: bool,
    allow_write: bool,
    as_json: bool,
) -> Result<()> {
    let suite = load_suite(path)?;
    let proj = project
        .or_else(|| (!suite.project.is_empty()).then(|| suite.project.clone()))
        .or_else(|| cfg.project.clone())
        .or_else(crate::bq::auth::gcloud_project)
        .filter(|p| !p.is_empty())
        .context("No Google Cloud project set in checks.toml, --project, or config")?;
    let loc = location.or(suite.location.clone()).or_else(|| cfg.location.clone());

    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build()?;
    rt.block_on(async move { check(&Client::new()?, cfg, &suite, &proj, loc, max_usd, dry_run_only, yes, allow_write, as_json).await })
}

/// A table, its assertions as SQL with the names of its columns, and what that reads.
type TablePlan<'a> = (&'a TableCheck, TableRef, Option<(String, Vec<String>)>, u64);

/// Requests under way at once.
pub const AT_ONCE: usize = 6;

#[allow(clippy::too_many_arguments)]
async fn check(
    bq: &Client,
    cfg: &Config,
    suite: &CheckSuite,
    proj: &str,
    loc: Option<String>,
    max_usd: Option<f64>,
    dry_run_only: bool,
    yes: bool,
    allow_write: bool,
    as_json: bool,
) -> Result<()> {
    let usd = cfg.usd_per_tib;
    let base_opts = RunOpts {
        params: vec![],
        location: loc,
        max_bytes: (cfg.max_gb_billed > 0.0).then_some((cfg.max_gb_billed * (1u64 << 30) as f64) as u64),
        slice: false,
        no_cache: false,
    };

    // Plan all SQL queries & dry-run them first to enforce cost guard.
    // Use `buffer_unordered` with indices so a single slow dry-run doesn't head-of-line block slots.
    let table_plans = async {
        let mut out: Vec<(usize, _)> = futures::stream::iter(suite.tables.iter().enumerate())
            .map(async |(idx, tc)| {
                let plan = async {
                    let tr = parse_table_ref(&tc.table_ref, Some(proj))?;
                    let sql_opt = build_table_sql(&tr.full(), tc);
                    let dry = match &sql_opt {
                        Some((sql, _)) => bq.dry_run(proj, sql, &base_opts).await?,
                        None => Default::default(),
                    };
                    anyhow::Ok(((tc, tr, sql_opt, dry.bytes), dry.unknown))
                };
                (idx, plan.await)
            })
            .buffer_unordered(AT_ONCE)
            .collect()
            .await;
        // Of several mistakes, the first in the file is named, not the first to answer.
        out.sort_by_key(|x| x.0);
        out.into_iter().map(|x| x.1).collect::<Result<Vec<_>>>()
    };
    let guard = |sc: &SqlCheck, statement: &str| {
        let crate::sql::WriteKind::Mutating(ops) = crate::sql::classify_write(&sc.sql, statement) else { return Ok(false) };
        if cfg.read_only_guard && !allow_write {
            bail!(
                "sql_check '{}' blocked by read_only_guard ({}). Pass --allow-write to permit non-SELECT checks.",
                sc.name,
                ops.join(", ")
            );
        }
        Ok(true)
    };
    let sql_plans = async {
        let mut out: Vec<(usize, _)> = futures::stream::iter(suite.sql_checks.iter().enumerate())
            .map(async |(idx, sc)| {
                let plan = async {
                    guard(sc, "")?;
                    let dry = bq.dry_run(proj, &sc.sql, &base_opts).await?;
                    anyhow::Ok(((sc, dry.bytes, guard(sc, &dry.statement)?), dry.unknown))
                };
                (idx, plan.await)
            })
            .buffer_unordered(AT_ONCE)
            .collect()
            .await;
        // Of several mistakes, the first in the file is named, not the first to answer.
        out.sort_by_key(|x| x.0);
        out.into_iter().map(|x| x.1).collect::<Result<Vec<_>>>()
    };
    let (table_plans, sql_plans) = futures::join!(table_plans, sql_plans);
    let (table_plans, sql_plans) = (table_plans?, sql_plans?);
    let unknown = table_plans.iter().any(|x| x.1) || sql_plans.iter().any(|x| x.1);
    let table_plans: Vec<TablePlan> = table_plans.into_iter().map(|x| x.0).collect();
    let sql_plans: Vec<_> = sql_plans.into_iter().map(|x| x.0).collect();

    let total_bytes: u64 = table_plans.iter().map(|x| x.3).sum::<u64>() + sql_plans.iter().map(|x| x.1).sum::<u64>();
    let total_usd = util::cost(total_bytes, usd);
    // Never show what nobody knows as `$0`.
    let price = if unknown { "unknown cost".into() } else { format!("{} · ~{}", util::bytes(total_bytes), util::usd(total_usd)) };

    if dry_run_only {
        if as_json {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "ok": true,
                    "dry_run": true,
                    "tables": table_plans.len(),
                    "sql_checks": sql_plans.len(),
                    "total_bytes": total_bytes,
                    "estimated_usd": (total_usd * 1_000_000.0).round() / 1_000_000.0,
                    "unknown_cost": unknown,
                    "within_limit": !unknown && total_usd <= max_usd.unwrap_or(cfg.confirm_above_usd),
                }))?
            );
        } else {
            println!(
                "Dry-run OK: {} table suite(s), {} SQL check(s) · {price}",
                table_plans.len(),
                sql_plans.len()
            );
        }
        return Ok(());
    }

    crate::cli_ops::cost_guard("Check suite", total_bytes, unknown, cfg, max_usd, yes)?;

    // A check that writes may be what the next one reads: then one at a time.
    let at_once = if sql_plans.iter().any(|x| x.2) { 1 } else { AT_ONCE };
    let run = async |sql: &str| bq.start_wait(proj, sql, &base_opts, 10).await.map(|(_, p)| p);

    // Execute table checks (metadata $0 checks + batched SQL scan if needed).
    let of_table = async |(tc, tr, sql_opt, bytes): TablePlan<'_>| {
        let mut results = vec![];
        let target = tr.full();
        let need_meta = (tc.where_sql.trim().is_empty() && (tc.min_rows.is_some() || tc.max_rows.is_some()))
            || (tc.freshness_column.is_none() && tc.max_age_minutes.is_some());
        let (info, frame) = futures::join!(
            async { if need_meta { bq.table(&tr).await.map(Some) } else { Ok(None) } },
            async { if let Some((sql, _)) = &sql_opt { run(sql).await.map(Some) } else { Ok(None) } }
        );
        if let Some(info) = info? {
            // Their metadata says nothing about rows, or when these changed.
            let blind = matches!(info.kind.as_str(), "VIEW" | "EXTERNAL");
            let what = if info.kind == "VIEW" { "a view" } else { "an external table" };
            let rows = || if blind { format!("the rows of {what} have to be counted: add where = \"true\"") } else { format!("{} rows (metadata $0)", util::count(info.rows)) };
            if tc.where_sql.trim().is_empty() {
                if let Some(min_r) = tc.min_rows {
                    let ok = !blind && info.rows >= min_r;
                    results.push(AssertionResult {
                        target: target.clone(),
                        name: format!("min_rows >= {min_r}"),
                        ok,
                        detail: rows(),
                        bytes: 0,
                    });
                }
                if let Some(max_r) = tc.max_rows {
                    let ok = !blind && info.rows <= max_r;
                    results.push(AssertionResult {
                        target: target.clone(),
                        name: format!("max_rows <= {max_r}"),
                        ok,
                        detail: rows(),
                        bytes: 0,
                    });
                }
            }
            if tc.freshness_column.is_none()
                && let Some(max_age) = tc.max_age_minutes
            {
                let age_min = ((util::now_ms() - info.modified).max(0) / 60_000) as u64;
                results.push(AssertionResult {
                    target: target.clone(),
                    name: format!("freshness <= {max_age}m"),
                    ok: !blind && age_min <= max_age,
                    detail: if blind { format!("nobody knows when {what} got new rows: set freshness_column") } else { format!("modified {age_min}m ago (metadata $0)") },
                    bytes: 0,
                });
            }
        }

        if let Some(f) = frame?.map(|p| p.frame) {
            let get_num = |alias: &str| -> Option<f64> {
                let ci = f.fields.iter().position(|c| c.name == alias)?;
                (f.len > 0).then(|| f.cols[ci].num(0)).flatten()
            };
            if !tc.where_sql.trim().is_empty() {
                let rows = get_num("__row_count").unwrap_or(0.0) as u64;
                if let Some(min_r) = tc.min_rows {
                    results.push(AssertionResult {
                        target: target.clone(),
                        name: format!("min_rows >= {min_r}"),
                        ok: rows >= min_r,
                        detail: format!("{} rows", util::count(rows)),
                        bytes,
                    });
                }
                if let Some(max_r) = tc.max_rows {
                    results.push(AssertionResult {
                        target: target.clone(),
                        name: format!("max_rows <= {max_r}"),
                        ok: rows <= max_r,
                        detail: format!("{} rows", util::count(rows)),
                        bytes,
                    });
                }
            }
            if let Some(col) = &tc.freshness_column
                && let Some(max_age) = tc.max_age_minutes
            {
                let age = get_num("__age_minutes");
                let ok = age.is_some_and(|a| a <= max_age as f64);
                results.push(AssertionResult {
                    target: target.clone(),
                    name: format!("freshness({col}) <= {max_age}m"),
                    ok,
                    detail: age.map_or("NULL max timestamp".into(), |a| format!("{a:.0}m old")),
                    bytes,
                });
            }
            for col in &tc.not_null {
                let nulls = get_num(&format!("__nulls_{col}")).unwrap_or(0.0) as u64;
                results.push(AssertionResult {
                    target: target.clone(),
                    name: format!("not_null({col})"),
                    ok: nulls == 0,
                    detail: format!("{} nulls", util::count(nulls)),
                    bytes,
                });
            }
            for col in &tc.unique {
                let dups = get_num(&format!("__dups_{col}")).unwrap_or(0.0) as u64;
                results.push(AssertionResult {
                    target: target.clone(),
                    name: format!("unique({col})"),
                    ok: dups == 0,
                    detail: format!("{} duplicates", util::count(dups)),
                    bytes,
                });
            }
            for (col, max_pct) in &tc.max_null_pct {
                let pct = get_num(&format!("__nullpct_{col}")).unwrap_or(0.0);
                results.push(AssertionResult {
                    target: target.clone(),
                    name: format!("null_pct({col}) <= {max_pct:.1}%"),
                    ok: pct <= *max_pct,
                    detail: format!("{pct:.2}% null"),
                    bytes,
                });
            }
            for (i, r) in tc.rules.iter().enumerate() {
                let val = get_num(&format!("__rule_{i}"));
                let ok = val.is_some_and(|v| r.min.is_none_or(|lo| v >= lo) && r.max.is_none_or(|hi| v <= hi));
                results.push(AssertionResult {
                    target: target.clone(),
                    name: r.name.clone(),
                    ok,
                    detail: val.map_or("NULL".into(), |v| format!("{v:.4}")),
                    bytes,
                });
            }
        }
        anyhow::Ok(results)
    };

    // Execute standalone SQL checks.
    let of_sql = async |(sc, bytes, _): (&SqlCheck, u64, bool)| {
        let page = run(&sc.sql).await?;
        let f = &page.frame;
        let val = (f.len > 0 && !f.cols.is_empty())
            .then(|| f.cols[0].num(0))
            .flatten();
        let (ok, detail) = if sc.expect_zero {
            if f.len == 0 {
                // Standard dbt-style data tests return 0 failing rows when healthy.
                (true, "0 rows".into())
            } else {
                // One number is a count. Several rows are the bad ones, whatever is in them.
                (page.total == 1 && val == Some(0.0), if page.total == 1 { val.map_or("1 row".into(), |v| format!("{v}")) } else { format!("{} rows", util::count(page.total)) })
            }
        } else {
            (
                val.is_some_and(|v| sc.min.is_none_or(|lo| v >= lo) && sc.max.is_none_or(|hi| v <= hi)),
                val.map_or("no numeric value".into(), |v| format!("{v}")),
            )
        };
        anyhow::Ok(vec![AssertionResult {
            target: "sql_check".into(),
            name: sc.name.clone(),
            ok,
            detail,
            bytes,
        }])
    };

    let all = table_plans
        .into_iter()
        .map(|x| of_table(x).boxed_local())
        .chain(sql_plans.into_iter().map(|x| of_sql(x).boxed_local()))
        .enumerate()
        .map(|(idx, fut)| async move { fut.await.map(|v| (idx, v)) });
    let mut indexed: Vec<(usize, Vec<AssertionResult>)> = futures::stream::iter(all).buffer_unordered(at_once).try_collect().await?;
    indexed.sort_by_key(|x| x.0);
    let results: Vec<AssertionResult> = indexed.into_iter().flat_map(|x| x.1).collect();

    let failed = results.iter().filter(|r| !r.ok).count();
    let passed = results.len() - failed;
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "ok": failed == 0,
                "passed": passed,
                "failed": failed,
                "total_bytes": total_bytes,
                "estimated_usd": (total_usd * 1_000_000.0).round() / 1_000_000.0,
                "unknown_cost": unknown,
                "assertions": results,
            }))?
        );
    } else {
        println!(
            "bqx check: {passed}/{} passed ({price})\n",
            results.len()
        );
        for r in &results {
            let mark = if r.ok { "✓" } else { "✗" };
            println!("  {mark} {:<44} {:<26} {}", r.target, r.name, r.detail);
        }
    }
    if failed > 0 {
        bail!("{failed} data quality assertion(s) failed");
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::cli_ops::tests::{Slow, one_number};
    use std::time::Duration;

    pub(crate) fn suite(tables: usize, queries: usize) -> CheckSuite {
        CheckSuite {
            tables: (0..tables).map(|i| TableCheck { table_ref: format!("p.d.t{i}"), min_rows: Some(1), not_null: vec!["id".into()], ..Default::default() }).collect(),
            sql_checks: (0..queries).map(|i| SqlCheck { name: format!("q{i}"), sql: format!("select {i}"), min: Some(0.0), ..Default::default() }).collect(),
            ..Default::default()
        }
    }

    pub(crate) async fn run(bq: &Client, cfg: &Config, s: &CheckSuite) -> Result<()> {
        check(bq, cfg, s, "p", None, None, false, false, false, true).await
    }

    #[test]
    fn a_suite_with_a_misspelt_key_or_nothing_in_it_is_an_error() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("c.toml");
        for bad in ["", "[[tables]]\nref = 'd.t'", "[[table]]\nref = 'd.t'\nnot_nul = ['id']", "[[sql_check]]\nname = 'a'\nsql = 'select 1'\nexpect_zeros = true"] {
            std::fs::write(&p, bad).unwrap();
            assert!(load_suite(&p).is_err(), "{bad}");
        }
        std::fs::write(&p, STARTER_CHECKS_TOML).unwrap();
        load_suite(&p).unwrap();
    }

    #[tokio::test]
    async fn a_check_that_cannot_know_fails() {
        let (bq, _) = Slow::start(Duration::ZERO, |l, b| {
            if l.starts_with("GET") {
                return json!({"type": if l.contains("/tables/v") { "VIEW" } else { "TABLE" }, "numRows": "0", "lastModifiedTime": util::now_ms().to_string()});
            }
            let mut v = one_number(l, 0, 0);
            if b.contains("bad rows") {
                (v["totalRows"], v["rows"]) = (json!("2"), json!([{"f": [{"v": "0"}]}, {"f": [{"v": "7"}]}]));
            }
            v
        })
        .await;
        let cfg = Config::default();
        let of = |table: &str| CheckSuite { tables: vec![TableCheck { table_ref: format!("p.d.{table}"), max_rows: Some(5), max_age_minutes: Some(5), ..Default::default() }], ..Default::default() };
        run(&bq, &cfg, &of("t")).await.unwrap();
        assert!(run(&bq, &cfg, &of("v")).await.unwrap_err().to_string().starts_with("2 data quality"));
        let zero = |sql: &str| CheckSuite { sql_checks: vec![SqlCheck { name: "z".into(), sql: sql.into(), expect_zero: true, ..Default::default() }], ..Default::default() };
        run(&bq, &cfg, &zero("select count(*)")).await.unwrap();
        assert!(run(&bq, &cfg, &zero("select id -- the bad rows")).await.is_err());
    }

    #[tokio::test]
    async fn checks_overlap_but_nothing_runs_before_all_dry_runs_answered() {
        let (bq, slow) = Slow::start(Duration::from_millis(20), |l, b| {
            if b.contains("select 7") && l.contains("/jobs") {
                return json!("first of the bad ones");
            }
            if b.contains("select 8") {
                return json!("second of the bad ones");
            }
            if l.starts_with("GET") { json!({"type": "TABLE", "numRows": "5"}) } else { one_number(l, 100, 0) }
        })
        .await;
        let cfg = Config { read_only_guard: true, ..Default::default() };
        run(&bq, &cfg, &suite(2, 4)).await.unwrap();
        assert!(slow.at(&["got", "/jobs"]).iter().max() < slow.at(&["ask", "/queries"]).iter().min(), "the cost guard comes first");
        assert_eq!((slow.at(&["ask", "/jobs"]).len(), slow.at(&["ask", "/queries"]).len(), slow.at(&["ask", "GET"]).len()), (6, 6, 2));
        assert!(slow.most() >= 6);

        // The first error in the order of the file, and then nothing runs.
        let e = run(&bq, &cfg, &suite(2, 9)).await.unwrap_err().to_string();
        assert!(e.contains("first of the bad ones"), "{e}");
        assert!(check(&bq, &cfg, &suite(1, 1), "p", None, Some(0.0), false, false, false, true).await.unwrap_err().to_string().contains("above limit"));
        assert_eq!(slow.at(&["ask", "/queries"]).len(), 6);

        // One that writes is refused, or, when that is allowed, has BigQuery for itself.
        let mut s = suite(1, 3);
        s.sql_checks[1].sql = "delete from d.t where true".into();
        assert!(run(&bq, &cfg, &s).await.unwrap_err().to_string().contains("read_only_guard"));
        assert!(slow.at(&["delete"]).is_empty());
        let from = slow.log.lock().unwrap().len();
        check(&bq, &cfg, &s, "p", None, None, false, false, true, true).await.unwrap();
        let ran: Vec<String> = slow.log.lock().unwrap()[from..].iter().filter(|l| l.contains("/queries")).map(|l| l[..3].into()).collect();
        assert_eq!(ran, ["ask", "got"].repeat(4));
    }

    #[tokio::test]
    async fn an_unknown_cost_is_not_free() {
        let (bq, slow) = Slow::start(Duration::ZERO, |l, b| {
            let mut v = one_number(l, 0, 0);
            if b.contains("select 1") && l.contains("/jobs") {
                v["statistics"]["query"]["totalBytesProcessedAccuracy"] = json!("UNKNOWN");
            }
            v
        })
        .await;
        let cfg = Config::default();
        let go = |max, yes| {
            let (bq, cfg) = (&bq, &cfg);
            async move { check(bq, cfg, &suite(0, 2), "p", None, max, false, yes, false, true).await.map_err(|e| e.to_string()) }
        };
        for (max, yes) in [(None, false), (Some(5.0), false), (Some(5.0), true)] {
            assert!(go(max, yes).await.unwrap_err().contains("unknown cost"), "{max:?} {yes}");
        }
        assert!(slow.at(&["/queries"]).is_empty(), "nothing ran");
        go(None, true).await.unwrap();
        assert_eq!(slow.at(&["ask", "/queries"]).len(), 2);
    }

    #[test]
    fn parses_starter_suite_and_batches_table_sql() {
        let suite: CheckSuite = toml::from_str(STARTER_CHECKS_TOML).unwrap();
        assert_eq!(suite.tables.len(), 1);
        assert_eq!(suite.sql_checks.len(), 1);
        let tc = &suite.tables[0];
        let (sql, aliases) = build_table_sql("bigquery-public-data.thelook_ecommerce.orders", tc).unwrap();
        assert!(sql.contains("COUNTIF(`order_id` IS NULL)"), "{sql}");
        assert!(sql.contains("COUNT(`order_id`) - COUNT(DISTINCT `order_id`)"), "{sql}");
        assert!(sql.contains("__nullpct_shipped_at"), "{sql}");
        assert!(sql.contains("__rule_0"), "{sql}");
        assert!(sql.contains("WHERE created_at >="), "{sql}");
        assert!(aliases.contains(&"__row_count".to_string()));

        // Metadata-only table check produces no SQL query ($0).
        let meta_only = TableCheck {
            table_ref: "p.d.t".into(),
            min_rows: Some(10),
            max_age_minutes: Some(60),
            ..Default::default()
        };
        assert!(build_table_sql("p.d.t", &meta_only).is_none());
    }
}

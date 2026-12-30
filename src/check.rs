//! Data Quality & Freshness Assertions (`bqx check checks.toml`).
//! Batches column assertions into a single BigQuery scan per table while
//! executing pure row-count / modification-time freshness checks for $0 via
//! table metadata. Exits non-zero on assertion failure for CI & cron alerts.
use crate::bq::client::{Client, RunOpts};
use crate::cli::parse_table_ref;
use crate::config::Config;
use crate::util;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::Path;

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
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
    toml::from_str(&raw).with_context(|| format!("Invalid checks TOML in {}", path.display()))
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
    let usd = cfg.usd_per_tib;
    let limit = max_usd.unwrap_or(cfg.confirm_above_usd);

    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build()?;
    rt.block_on(async move {
        let bq = Client::new()?;
        let base_opts = RunOpts {
            params: vec![],
            location: loc,
            max_bytes: (cfg.max_gb_billed > 0.0).then_some((cfg.max_gb_billed * (1u64 << 30) as f64) as u64),
            slice: false,
            no_cache: false,
        };

        // Plan all SQL queries & dry-run them first to enforce cost guard.
        let mut table_plans = vec![];
        for tc in &suite.tables {
            let tr = parse_table_ref(&tc.table_ref, Some(&proj))?;
            let sql_opt = build_table_sql(&tr.full(), tc);
            let bytes = if let Some((sql, _)) = &sql_opt {
                bq.dry_run(&proj, sql, &base_opts).await?.bytes
            } else {
                0
            };
            table_plans.push((tc, tr, sql_opt, bytes));
        }
        let mut sql_plans = vec![];
        for sc in &suite.sql_checks {
            if cfg.read_only_guard && !allow_write
                && let crate::sql::WriteKind::Mutating(ops) = crate::sql::classify_write(&sc.sql, "")
            {
                bail!(
                    "sql_check '{}' blocked by read_only_guard ({}). Pass --allow-write to permit non-SELECT checks.",
                    sc.name,
                    ops.join(", ")
                );
            }
            let dry = bq.dry_run(&proj, &sc.sql, &base_opts).await?;
            if cfg.read_only_guard && !allow_write
                && let crate::sql::WriteKind::Mutating(ops) = crate::sql::classify_write(&sc.sql, &dry.statement)
            {
                bail!(
                    "sql_check '{}' blocked by read_only_guard ({}). Pass --allow-write to permit non-SELECT checks.",
                    sc.name,
                    ops.join(", ")
                );
            }
            sql_plans.push((sc, dry.bytes));
        }

        let total_bytes: u64 = table_plans.iter().map(|x| x.3).sum::<u64>() + sql_plans.iter().map(|x| x.1).sum::<u64>();
        let total_usd = util::cost(total_bytes, usd);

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
                        "within_limit": total_usd <= limit,
                    }))?
                );
            } else {
                println!(
                    "Dry-run OK: {} table suite(s), {} SQL check(s) · total scan {} (~{})",
                    table_plans.len(),
                    sql_plans.len(),
                    util::bytes(total_bytes),
                    util::usd(total_usd)
                );
            }
            return Ok(());
        }

        if !yes && total_usd > limit {
            bail!(
                "Check suite scans {} (~{}), above limit {}. Pass --max-usd or --yes to run",
                util::bytes(total_bytes),
                util::usd(total_usd),
                util::usd(limit)
            );
        }

        let mut results: Vec<AssertionResult> = vec![];

        // Execute table checks (metadata $0 checks + batched SQL scan if needed).
        for (tc, tr, sql_opt, bytes) in table_plans {
            let target = tr.full();
            let need_meta = (tc.where_sql.trim().is_empty() && (tc.min_rows.is_some() || tc.max_rows.is_some()))
                || (tc.freshness_column.is_none() && tc.max_age_minutes.is_some());
            if need_meta {
                let info = bq.table(&tr).await?;
                if tc.where_sql.trim().is_empty() {
                    if let Some(min_r) = tc.min_rows {
                        let ok = info.rows >= min_r;
                        results.push(AssertionResult {
                            target: target.clone(),
                            name: format!("min_rows >= {min_r}"),
                            ok,
                            detail: format!("{} rows (metadata $0)", util::count(info.rows)),
                            bytes: 0,
                        });
                    }
                    if let Some(max_r) = tc.max_rows {
                        let ok = info.rows <= max_r;
                        results.push(AssertionResult {
                            target: target.clone(),
                            name: format!("max_rows <= {max_r}"),
                            ok,
                            detail: format!("{} rows (metadata $0)", util::count(info.rows)),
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
                        ok: age_min <= max_age,
                        detail: format!("modified {age_min}m ago (metadata $0)"),
                        bytes: 0,
                    });
                }
            }

            if let Some((sql, _)) = sql_opt {
                let started = bq.start(&proj, &sql, &base_opts, 10).await?;
                let first = match started.first {
                    Some(p) => p,
                    None => bq.wait(&started.job, 10).await?,
                };
                let f = first.frame;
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
        }

        // Execute standalone SQL checks.
        for (sc, bytes) in sql_plans {
            let started = bq.start(&proj, &sc.sql, &base_opts, 10).await?;
            let first = match started.first {
                Some(p) => p,
                None => bq.wait(&started.job, 10).await?,
            };
            let val = (first.frame.len > 0 && !first.frame.cols.is_empty())
                .then(|| first.frame.cols[0].num(0))
                .flatten();
            let (ok, detail) = if sc.expect_zero {
                if first.frame.len == 0 {
                    // Standard dbt-style data tests return 0 failing rows when healthy.
                    (true, "0 rows".into())
                } else {
                    (val.is_some_and(|v| v == 0.0), val.map_or("non-zero rows".into(), |v| format!("{v}")))
                }
            } else {
                (
                    val.is_some_and(|v| sc.min.is_none_or(|lo| v >= lo) && sc.max.is_none_or(|hi| v <= hi)),
                    val.map_or("no numeric value".into(), |v| format!("{v}")),
                )
            };
            results.push(AssertionResult {
                target: "sql_check".into(),
                name: sc.name.clone(),
                ok,
                detail,
                bytes,
            });
        }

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
                    "assertions": results,
                }))?
            );
        } else {
            println!(
                "bqx check: {passed}/{} passed ({} · ~{})\n",
                results.len(),
                util::bytes(total_bytes),
                util::usd(total_usd)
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
    })
}

#[cfg(test)]
mod tests {
    use super::*;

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

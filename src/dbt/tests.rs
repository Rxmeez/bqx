//! Exhaustive edge-case tests for single-file dbt compilation.

use super::*;
use crate::bq::types::{Field, TableInfo, TableRef, Ty};
use std::fs;
use std::path::Path;
use std::sync::Arc;
use tempfile::TempDir;

fn write(base: &Path, rel: &str, content: &str) -> PathBuf {
    let p = base.join(rel);
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(&p, content).unwrap();
    p
}

fn make_sample_project() -> TempDir {
    let dir = TempDir::new().unwrap();
    let r = dir.path();

    write(
        r,
        "dbt_project.yml",
        r#"
name: 'acme_analytics'
profile: 'acme'
model-paths: ['models']
macro-paths: ['macros']
seed-paths: ['seeds']

vars:
  start_date: '2025-01-01'
  acme_analytics:
    region: 'EU'
  pkg_override_var: 'from_root'

dispatch:
  - macro_namespace: custom_pkg
    search_order: ['acme_analytics', 'custom_pkg']

models:
  acme_analytics:
    +materialized: view
    staging:
      +schema: stg
    marts:
      +materialized: table
      +schema: marts
      finance:
        +schema: finance
"#,
    );

    // profiles.yml with YAML anchors, merge keys, env_var with default, and an UNSET prod env_var!
    write(
        r,
        "profiles.yml",
        r#"
acme:
  target: dev
  outputs:
    base_bq: &base_bq
      type: bigquery
      location: EU
      threads: 4
    dev:
      <<: *base_bq
      project: "{{ env_var('BQX_TEST_DEV_PROJ_UNSET', 'dev-gcp-proj') }}"
      dataset: dbt_alice
    prod:
      <<: *base_bq
      project: prod-gcp-proj
      dataset: analytics
    ci_secret:
      <<: *base_bq
      project: "{{ env_var('BQX_DEFINITELY_UNSET_SECRET_999') }}"
      dataset: ci
"#,
    );

    write(
        r,
        "packages.yml",
        r#"
packages:
  - package: dbt-labs/audit_helper
    version: 0.12.0
  - local: ../custom_pkg
"#,
    );

    // Sources YAML with env_var, custom identifier, and schema defaults.
    write(
        r,
        "models/staging/sources.yml",
        r#"
version: 2
sources:
  - name: raw_shop
    database: "{{ env_var('BQX_TEST_RAW_DB_UNSET', 'raw-gcp-proj') }}"
    schema: shop_raw
    tables:
      - name: orders
        identifier: orders_v3
      - name: users
"#,
    );

    // schema.yml with model config override & versioned latest_version.
    write(
        r,
        "models/marts/schema.yml",
        r#"
version: 2
models:
  - name: fct_payments
    config:
      schema: payments_yml
      alias: payments_fact
  - name: dim_orders
    latest_version: 2
    versions:
      - v: 1
      - v: 2
"#,
    );

    // Broken sibling model + broken YAML elsewhere in repo (must NOT block single-file compile!).
    write(r, "models/broken_sibling.sql", "{% if unclosed_broken_jinja SELECT 1");
    write(r, "models/broken_meta.yml", "sources: [not: valid: yaml: {{{");

    // Seed CSV
    write(r, "seeds/country_codes.csv", "code,name\nGB,United Kingdom\n");

    // Referenced staging model whose SQL body is broken, but whose `{{ config(...) }}` header must still be peeked!
    write(
        r,
        "models/staging/stg_orders.sql",
        "{{ config(alias='orders_clean') }}\nSELECT {{{ BROKEN_BODY_NEVER_COMPILED",
    );

    // Versioned models
    write(r, "models/marts/dim_orders_v1.sql", "SELECT 1 AS v");
    write(r, "models/marts/dim_orders_v2.sql", "SELECT 2 AS v");
    write(r, "models/marts/fct_payments.sql", "SELECT 1 AS p");

    // Ephemeral models (including nested & cyclic ones)
    write(
        r,
        "models/staging/eph_base.sql",
        "{{ config(materialized='ephemeral') }}\nSELECT id, amount FROM {{ source('raw_shop', 'orders') }};",
    );
    write(
        r,
        "models/staging/eph_enriched.sql",
        "{{ config(materialized='ephemeral') }}\nSELECT id, amount * 100 AS cents FROM {{ ref('eph_base') }}",
    );
    write(
        r,
        "models/staging/eph_cycle_a.sql",
        "{{ config(materialized='ephemeral') }}\nSELECT * FROM {{ ref('eph_cycle_b') }}",
    );
    write(
        r,
        "models/staging/eph_cycle_b.sql",
        "{{ config(materialized='ephemeral') }}\nSELECT * FROM {{ ref('eph_cycle_a') }}",
    );

    // Project custom macros: return() list, {% do %}, dispatch override
    write(
        r,
        "macros/helpers.sql",
        r#"
{% macro collect_cols(prefix) %}
  {% set out = [] %}
  {% do out.append(prefix ~ '_id') %}
  {% do out.extend([prefix ~ '_at', prefix ~ '_status']) %}
  {{ return(out) }}
{% endmacro %}

{% macro bigquery__pkg_money(col) %}
  ROUND(CAST({{ col }} AS NUMERIC), 2)
{% endmacro %}
"#,
    );

    // Installed third-party package in `dbt_packages/custom_pkg/` with custom `macro-paths`,
    // package default `vars`, intra-package unqualified helper call, and `adapter.dispatch`!
    write(
        r,
        "dbt_packages/custom_pkg/dbt_project.yml",
        r#"
name: 'custom_pkg'
macro-paths: ['custom_macros']
vars:
  pkg_only_var: 'from_pkg_default'
  pkg_override_var: 'from_pkg_should_be_overridden'
"#,
    );
    write(
        r,
        "dbt_packages/custom_pkg/custom_macros/pkg_macros.sql",
        r#"
{% macro _internal_wrap(expr) -%}
  COALESCE({{ expr }}, 0)
{%- endmacro %}

{% macro safe_metric(col) -%}
  {{ _internal_wrap(col) }} -- {{ var('pkg_only_var') }} / {{ var('pkg_override_var') }}
{%- endmacro %}

{% macro pkg_money(col) -%}
  {{ return(adapter.dispatch('pkg_money', 'custom_pkg')(col)) }}
{%- endmacro %}

{% macro default__pkg_money(col) -%}
  CAST({{ col }} AS FLOAT64)
{%- endmacro %}
"#,
    );

    dir
}

#[test]
fn compiles_refs_sources_vars_config_precedence_and_isolation() {
    let dir = make_sample_project();
    let model_path = write(
        dir.path(),
        "models/marts/finance/fct_revenue.sql",
        r#"
{# Commented out broken ref: {{ ref('does_not_exist') }} #}
{{ config(materialized='incremental', unique_key='order_id') }}
SELECT
  o.order_id,
  c.name AS country
FROM {{ ref('stg_orders') }} AS o
JOIN {{ source('raw_shop', 'users') }} AS u ON o.user_id = u.id
JOIN {{ ref('country_codes') }} AS c ON u.country = c.code
JOIN {{ ref('fct_payments') }} AS p ON o.order_id = p.order_id
JOIN {{ ref('dim_orders') }} AS d2 ON o.order_id = d2.id
JOIN {{ ref('dim_orders', v=1) }} AS d1 ON o.order_id = d1.id
WHERE o.created_at >= '{{ var("start_date") }}'
  AND u.region = '{{ var("region") }}'
{% if is_incremental() %}
  AND o.updated_at > (SELECT MAX(updated_at) FROM {{ this }})
{% endif %}
"#,
    );

    let sql = fs::read_to_string(&model_path).unwrap();
    let mut opts = DbtOptions {
        file_path: Some(model_path.clone()),
        fallback_project: "fallback".into(),
        ..Default::default()
    };

    // Full refresh (`is_incremental() == false`)
    let compiled = compile(&sql, &opts).unwrap();
    assert_eq!(compiled.target_name, "dev");
    assert!(compiled.compiled_sql.contains("`dev-gcp-proj`.`dbt_alice_stg`.`orders_clean`"), "{}", compiled.compiled_sql);
    assert!(compiled.compiled_sql.contains("`raw-gcp-proj`.`shop_raw`.`users`"), "{}", compiled.compiled_sql);
    assert!(compiled.compiled_sql.contains("`dev-gcp-proj`.`dbt_alice`.`country_codes`"), "{}", compiled.compiled_sql);
    assert!(compiled.compiled_sql.contains("`dev-gcp-proj`.`dbt_alice_payments_yml`.`payments_fact`"), "{}", compiled.compiled_sql);
    assert!(compiled.compiled_sql.contains("`dev-gcp-proj`.`dbt_alice_marts`.`dim_orders_v2`"), "{}", compiled.compiled_sql);
    assert!(compiled.compiled_sql.contains("`dev-gcp-proj`.`dbt_alice_marts`.`dim_orders_v1`"), "{}", compiled.compiled_sql);
    assert!(compiled.compiled_sql.contains("'2025-01-01'"));
    assert!(compiled.compiled_sql.contains("'EU'"));
    assert!(!compiled.compiled_sql.contains("MAX(updated_at)"));
    assert_eq!(
        compiled.this_relation,
        Some(TableRef::new("dev-gcp-proj", "dbt_alice_finance", "fct_revenue"))
    );
    assert_eq!(
        compiled.prod_this_relation,
        Some(TableRef::new("prod-gcp-proj", "analytics_finance", "fct_revenue"))
    );

    // Incremental mode (`is_incremental() == true`)
    opts.is_incremental = true;
    let inc = compile(&sql, &opts).unwrap();
    assert!(
        inc.compiled_sql.contains("FROM `dev-gcp-proj`.`dbt_alice_finance`.`fct_revenue`"),
        "{}",
        inc.compiled_sql
    );
}

#[test]
fn unset_env_var_only_fails_when_active_target_uses_it() {
    let dir = make_sample_project();
    let model = dir.path().join("models/marts/fct_payments.sql");
    let opts = DbtOptions {
        file_path: Some(model),
        target_override: Some("ci_secret".into()),
        fallback_project: "fb".into(),
        ..Default::default()
    };
    let err = compile("SELECT {{ target.project }}", &opts).unwrap_err();
    assert!(
        err.message.contains("BQX_DEFINITELY_UNSET_SECRET_999"),
        "expected missing env var name, got: {}",
        err.message
    );
}

#[test]
fn custom_generate_schema_name_macro_runs_for_dev_and_prod() {
    let dir = make_sample_project();
    write(
        dir.path(),
        "macros/generate_schema_name.sql",
        r#"
{% macro generate_schema_name(custom_schema_name, node) -%}
  {%- if target.name == 'prod' and custom_schema_name is not none -%}
    {{ custom_schema_name | trim }}
  {%- elif custom_schema_name is not none -%}
    {{ target.schema }}_{{ custom_schema_name | trim }}
  {%- else -%}
    {{ target.schema }}
  {%- endif -%}
{%- endmacro %}
"#,
    );
    let model = dir.path().join("models/marts/finance/m.sql");
    let sql = "SELECT * FROM {{ ref('stg_orders') }}";
    let dev = compile(
        sql,
        &DbtOptions { file_path: Some(model.clone()), target_override: Some("dev".into()), ..Default::default() },
    )
    .unwrap();
    assert!(dev.compiled_sql.contains("`dev-gcp-proj`.`dbt_alice_stg`.`orders_clean`"), "{}", dev.compiled_sql);

    let prod = compile(
        sql,
        &DbtOptions { file_path: Some(model), target_override: Some("prod".into()), ..Default::default() },
    )
    .unwrap();
    assert!(prod.compiled_sql.contains("`prod-gcp-proj`.`stg`.`orders_clean`"), "{}", prod.compiled_sql);
}

#[test]
fn ephemeral_cte_splicing_with_merge_dedup_and_cycle_detection() {
    let dir = make_sample_project();
    let model = dir.path().join("models/marts/ephemeral_consumer.sql");

    // 1. Existing WITH + leading comment + nested + duplicate ephemeral reference
    let sql = r#"
-- Leading SQL comment
WITH local_cte AS (
  SELECT * FROM {{ ref('eph_enriched') }}
)
SELECT a.id, b.cents
FROM local_cte a
JOIN {{ ref('eph_base') }} b ON a.id = b.id
"#;
    let c = compile(sql, &DbtOptions { file_path: Some(model.clone()), ..Default::default() }).unwrap();
    // Must produce ONE `WITH` and emit `__dbt__cte__eph_base` BEFORE `__dbt__cte__eph_enriched` and only ONCE!
    assert_eq!(c.compiled_sql.matches("__dbt__cte__eph_base AS (").count(), 1, "{}", c.compiled_sql);
    assert_eq!(c.compiled_sql.matches("__dbt__cte__eph_enriched AS (").count(), 1, "{}", c.compiled_sql);
    let pos_base = c.compiled_sql.find("__dbt__cte__eph_base AS (").unwrap();
    let pos_enr = c.compiled_sql.find("__dbt__cte__eph_enriched AS (").unwrap();
    let pos_loc = c.compiled_sql.find("local_cte AS (").unwrap();
    assert!(pos_base < pos_enr && pos_enr < pos_loc, "{}", c.compiled_sql);
    assert!(!c.compiled_sql.contains("WITH\n__dbt__cte__eph_base AS (\n  SELECT id, amount FROM `raw-gcp-proj`.`shop_raw`.`orders_v3`;"), "trailing semicolon must be stripped");

    // 2. Cycle detection
    let cyc = compile(
        "SELECT * FROM {{ ref('eph_cycle_a') }}",
        &DbtOptions { file_path: Some(model), ..Default::default() },
    )
    .unwrap_err();
    assert!(cyc.message.contains("cycle"), "expected cycle error, got: {}", cyc.message);
}

#[test]
fn package_macros_dispatch_order_intra_pkg_calls_vars_and_uninstalled_hint() {
    let dir = make_sample_project();
    let model = dir.path().join("models/marts/pkg_test.sql");

    // 1. Package macro with custom macro-paths, intra-pkg unqualified call `_internal_wrap`,
    //    package default var vs root override, and `dispatch:` search_order override!
    let sql = r#"
SELECT
  {{ custom_pkg.safe_metric('rev') }} AS rev,
  {{ custom_pkg.pkg_money('amount') }} AS amt,
  {% for col in collect_cols('ord') %}{{ col }}{% if not loop.last %}, {% endif %}{% endfor %},
  {{ dbt_date.n_days_ago(7) }} AS week_ago,
  {{ dbt_utils.generate_surrogate_key(['a', 'b']) }} AS sk
FROM {{ ref('stg_orders') }}
"#;
    let c = compile(sql, &DbtOptions { file_path: Some(model.clone()), ..Default::default() }).unwrap();
    assert!(c.compiled_sql.contains("COALESCE(rev, 0)"), "{}", c.compiled_sql);
    assert!(c.compiled_sql.contains("from_pkg_default / from_root"), "{}", c.compiled_sql);
    // `dispatch:` search_order puts `acme_analytics` first -> `ROUND(CAST(amount AS NUMERIC), 2)` instead of `FLOAT64`!
    assert!(c.compiled_sql.contains("ROUND(CAST(amount AS NUMERIC), 2)"), "{}", c.compiled_sql);
    assert!(c.compiled_sql.contains("ord_id, ord_at, ord_status"), "{}", c.compiled_sql);
    assert!(c.compiled_sql.contains("DATE_SUB(CAST(CURRENT_DATE() AS DATE), INTERVAL 7 DAY)"), "{}", c.compiled_sql);
    assert!(c.compiled_sql.contains("TO_HEX(MD5(CONCAT("), "{}", c.compiled_sql);

    // 2. Uninstalled package declared in `packages.yml` gives actionable `dbt deps` message!
    let err = compile(
        "SELECT {{ audit_helper.compare_relations(a, b) }}",
        &DbtOptions { file_path: Some(model), ..Default::default() },
    )
    .unwrap_err();
    assert!(err.message.contains("dbt deps"), "expected dbt deps hint, got: {}", err.message);
}

#[test]
fn metadata_backed_dbt_utils_star_defer_target_and_run_query_gate() {
    let dir = make_sample_project();
    let model = dir.path().join("models/marts/star_test.sql");
    let stg_ref = TableRef::new("dev-gcp-proj", "dbt_alice_stg", "orders_clean");

    let sql = "SELECT {{ dbt_utils.star(from=ref('stg_orders'), except=['_etl_loaded_at']) }} FROM {{ ref('stg_orders') }}";

    // Pass 1: empty cache -> requests schema in `needed_schemas` and falls back to `* EXCEPT (...)`
    let first = compile(sql, &DbtOptions { file_path: Some(model.clone()), ..Default::default() }).unwrap();
    assert!(first.needed_schemas.contains(&stg_ref), "{:?}", first.needed_schemas);
    assert!(first.compiled_sql.contains("* EXCEPT (`_etl_loaded_at`)"), "{}", first.compiled_sql);

    // Pass 2: cached `$0` BigQuery metadata -> expands exact columns!
    let mut existing = HashMap::new();
    existing.insert(
        stg_ref.clone(),
        Arc::new(TableInfo {
            r: stg_ref.clone(),
            fields: vec![
                Field::new("order_id", Ty::Int),
                Field::new("amount", Ty::Float),
                Field::new("_etl_loaded_at", Ty::Timestamp),
            ],
            ..Default::default()
        }),
    );
    let second = compile(
        sql,
        &DbtOptions { file_path: Some(model.clone()), existing_tables: existing, ..Default::default() },
    )
    .unwrap();
    assert!(second.compiled_sql.contains("`order_id`") && second.compiled_sql.contains("`amount`"), "{}", second.compiled_sql);
    assert!(!second.compiled_sql.contains("_etl_loaded_at"), "{}", second.compiled_sql);

    // Defer to prod when dev table is confirmed missing!
    let mut missing = HashSet::new();
    missing.insert(stg_ref);
    let deferred = compile(
        "SELECT * FROM {{ ref('stg_orders') }}",
        &DbtOptions {
            file_path: Some(model.clone()),
            defer_target: Some("prod".into()),
            missing_tables: missing,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(deferred.compiled_sql.contains("`prod-gcp-proj`.`analytics_stg`.`orders_clean`"), "{}", deferred.compiled_sql);
    assert!(deferred.refs.iter().any(|r| r.deferred));

    // Cost-safe `run_query()` gate
    let rq_sql = r#"
{% set res = run_query("SELECT DISTINCT status FROM raw.orders") %}
{% set vals = res.columns[0].values() %}
SELECT 1 AS ok
"#;
    let rq = compile(rq_sql, &DbtOptions { file_path: Some(model), ..Default::default() }).unwrap();
    assert!(rq.uses_run_query);
    assert!(rq.warnings.iter().any(|w| w.contains("run_query")));
}

#[test]
fn date_timedelta_arithmetic_mut_dict_line_mapping_and_fuel_guard() {
    let dir = make_sample_project();
    let model = dir.path().join("models/marts/py_compat.sql");

    // 1. Date +/- timedelta + mutable dict + Python string methods
    let sql = r#"
{% set d = {} %}
{% do d.update({'env': '  PROD_EU  '}) %}
{% set dt = modules.datetime.date(2025, 3, 15) - modules.datetime.timedelta(days=7) %}
{% set next_dt = modules.datetime.date(2025, 3, 15) + modules.datetime.timedelta(days=5) %}
SELECT '{{ dt.strftime("%Y-%m-%d") }}' AS d1, '{{ next_dt }}' AS d2, '{{ d.get("env").strip().lower().replace("_", "-") }}' AS env
"#;
    let c = compile(sql, &DbtOptions { file_path: Some(model.clone()), ..Default::default() }).unwrap();
    assert!(c.compiled_sql.contains("'2025-03-08'"), "{}", c.compiled_sql);
    assert!(c.compiled_sql.contains("'2025-03-20'"), "{}", c.compiled_sql);
    assert!(c.compiled_sql.contains("'prod-eu'"), "{}", c.compiled_sql);

    // 2. Exact 1-based line number preserved across `{% do ... %}` tags on Jinja error!
    let bad_sql = "SELECT 1\n{% set a = [] %}\n{% do a.append(1) %}\n{{ var('missing_required_var') }}\n";
    let err = compile(bad_sql, &DbtOptions { file_path: Some(model.clone()), ..Default::default() }).unwrap_err();
    assert_eq!(err.line, Some(4), "expected error on line 4, got: {err:?}");

    // 3. Fuel limit stops runaway loop cleanly instead of hanging!
    let loop_sql = "{% for i in range(10000) %}{% for j in range(10000) %}{{ i }}{% endfor %}{% endfor %}";
    let ferr = compile(loop_sql, &DbtOptions { file_path: Some(model), ..Default::default() }).unwrap_err();
    assert!(ferr.message.to_lowercase().contains("fuel") || ferr.message.to_lowercase().contains("exhausted"), "{ferr:?}");
}

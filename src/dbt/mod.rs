//! Single-file dbt integration: live Jinja compilation, `ref()` / `source()`
//! resolution, custom naming macros, ephemeral CTE inlining, BigQuery
//! metadata-backed `adapter` macros, and explicit `dbt compile` CLI fallback.
//!
//! Zero overhead when inactive: `has_jinja()` short-circuits in O(n) byte scan
//! with zero allocations when a SQL buffer contains no Jinja delimiters.

pub mod cli_fallback;
pub mod preprocess;
pub mod project;
pub mod relation;
pub mod render;
#[cfg(test)]
mod tests;

use crate::bq::types::{TableInfo, TableRef};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

/// Fast zero-allocation check for Jinja delimiters (`{{`, `{%`, `{#`).
#[inline]
pub fn has_jinja(sql: &str) -> bool {
    let b = sql.as_bytes();
    let mut i = 0;
    while i + 1 < b.len() {
        if b[i] == b'{' && matches!(b[i + 1], b'{' | b'%' | b'#') {
            return true;
        }
        i += 1;
    }
    false
}

/// Model-level configuration resolved across `{{ config(...) }}`, `schema.yml`,
/// and `dbt_project.yml`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModelConfig {
    pub materialized: Option<String>,
    pub schema: Option<String>,
    pub database: Option<String>,
    pub alias: Option<String>,
    pub enabled: Option<bool>,
    pub tags: Vec<String>,
    pub unique_key: Option<String>,
}

impl ModelConfig {
    /// Applies higher-precedence overrides on top of `self`.
    pub fn merge_from(&mut self, other: &ModelConfig) {
        if other.materialized.is_some() {
            self.materialized = other.materialized.clone();
        }
        if other.schema.is_some() {
            self.schema = other.schema.clone();
        }
        if other.database.is_some() {
            self.database = other.database.clone();
        }
        if other.alias.is_some() {
            self.alias = other.alias.clone();
        }
        if other.enabled.is_some() {
            self.enabled = other.enabled;
        }
        if !other.tags.is_empty() {
            for t in &other.tags {
                if !self.tags.contains(t) {
                    self.tags.push(t.clone());
                }
            }
        }
        if other.unique_key.is_some() {
            self.unique_key = other.unique_key.clone();
        }
    }
}

/// A resolved `ref()` or `source()` reference collected during compilation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedRef {
    pub label: String,
    pub table: TableRef,
    pub is_source: bool,
    pub deferred: bool,
    pub ephemeral: bool,
}

/// Compilation inputs for a single SQL buffer.
#[derive(Clone, Debug, Default)]
pub struct DbtOptions {
    /// Path to the open `.sql` model file on disk (if any).
    pub file_path: Option<PathBuf>,
    /// Working directory fallback when `file_path` is `None`.
    pub cwd: Option<PathBuf>,
    /// Active BigQuery billing project in `bqx` (fallback when no `profiles.yml`).
    pub fallback_project: String,
    /// Optional target override (e.g. `"dev"`, `"prod"`).
    pub target_override: Option<String>,
    /// Optional defer target (e.g. `"prod"`) when dev tables do not exist yet.
    pub defer_target: Option<String>,
    /// Optional explicit directory containing `profiles.yml`.
    pub profiles_dir: Option<PathBuf>,
    /// Value returned by `is_incremental()` (default `false` for full preview).
    pub is_incremental: bool,
    /// Value of `flags.FULL_REFRESH`.
    pub full_refresh: bool,
    /// User-supplied `var()` overrides for this tab / invocation.
    pub vars: BTreeMap<String, serde_json::Value>,
    /// Cached BigQuery table schemas from `bqx`'s catalog (powers `$0` `adapter.get_columns_in_relation` / `get_relation`).
    pub existing_tables: HashMap<TableRef, Arc<TableInfo>>,
    /// Tables confirmed NOT to exist in BigQuery (powers `defer_target` and `adapter.get_relation` returning `None`).
    pub missing_tables: HashSet<TableRef>,
}

/// Successful single-file dbt compilation output.
#[derive(Clone, Debug)]
pub struct CompiledModel {
    pub project_root: Option<PathBuf>,
    pub project_name: String,
    pub target_name: String,
    pub available_targets: Vec<String>,
    pub this_relation: Option<TableRef>,
    /// Resolved `{{ this }}` under the `defer_target` / `prod` target if available (for Versus diffing).
    pub prod_this_relation: Option<TableRef>,
    pub compiled_sql: String,
    pub refs: Vec<ResolvedRef>,
    /// Tables whose schemas were requested by `adapter.get_columns_in_relation` /
    /// `adapter.get_relation` / `defer_target` but were not yet in `existing_tables`.
    pub needed_schemas: Vec<TableRef>,
    pub config: ModelConfig,
    pub uses_run_query: bool,
    pub warnings: Vec<String>,
    pub ephemerals: Vec<String>,
}

/// Structured compilation error with exact line mapping when available.
#[derive(Clone, Debug)]
pub struct DbtError {
    pub message: String,
    /// 1-based line number inside the open model buffer (when the error originates there).
    pub line: Option<usize>,
    /// External file path if the error originated inside a macro or ephemeral model.
    pub file: Option<PathBuf>,
    pub detail: Option<String>,
}

impl std::fmt::Display for DbtError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(file) = &self.file {
            write!(f, "{}: ", file.file_name().and_then(|n| n.to_str()).unwrap_or("macro"))?;
        }
        write!(f, "{}", self.message)?;
        if let Some(line) = self.line {
            write!(f, " (line {line})")?;
        }
        Ok(())
    }
}

impl std::error::Error for DbtError {}

/// Compiles a single dbt SQL buffer with full single-file isolation.
pub fn compile(sql: &str, opts: &DbtOptions) -> Result<CompiledModel, DbtError> {
    render::compile_model(sql, opts)
}

/// Attempts to locate the nearest `dbt_project.yml` starting from `file_path` or `cwd`.
pub fn find_project_root(file_path: Option<&std::path::Path>, cwd: Option<&std::path::Path>) -> Option<PathBuf> {
    project::find_project_root(file_path, cwd)
}

/// Parses dbt `var()` overrides from either a JSON object (`{"a": 1, "b": "x"}`)
/// or comma-separated `key=value` pairs (`start_date=2025-01-01, limit=100`).
pub fn parse_vars_input(raw: &str) -> BTreeMap<String, serde_json::Value> {
    let s = raw.trim();
    if s.is_empty() {
        return Default::default();
    }
    if s.starts_with('{')
        && let Ok(serde_json::Value::Object(map)) = serde_json::from_str::<serde_json::Value>(s)
    {
        return map.into_iter().collect();
    }
    let mut out = BTreeMap::new();
    for part in s.split(',') {
        let Some((k, v)) = part.split_once('=') else { continue };
        let key = k.trim();
        let val = v.trim();
        if key.is_empty() {
            continue;
        }
        let jv = if val.eq_ignore_ascii_case("true") {
            serde_json::Value::Bool(true)
        } else if val.eq_ignore_ascii_case("false") {
            serde_json::Value::Bool(false)
        } else if let Ok(i) = val.parse::<i64>() {
            serde_json::Value::Number(i.into())
        } else if let Ok(f) = val.parse::<f64>()
            && let Some(n) = serde_json::Number::from_f64(f)
        {
            serde_json::Value::Number(n)
        } else {
            serde_json::Value::String(val.trim_matches(|c| c == '\'' || c == '"').to_string())
        };
        out.insert(key.to_string(), jv);
    }
    out
}

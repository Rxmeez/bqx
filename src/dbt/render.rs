//! Single-file dbt Jinja compiler backed by MiniJinja 3.x.
//!
//! Supports:
//! - `ref('m')`, `ref('pkg', 'm')`, versioned `ref('m', v=2)` / `version=2`
//! - `source('src', 'tbl')`
//! - `config(...)`, `var(...)`, `env_var(...)`, `is_incremental()`, `this`, `target`, `model`
//! - Custom `generate_schema_name` / `generate_database_name` / `generate_alias_name` macros
//! - Ephemeral models (`materialized='ephemeral'`) spliced into `__dbt__cte__<name>` with cycle detection & deduplication
//! - BigQuery `adapter` (`dispatch`, `get_relation`, `get_columns_in_relation`, `quote`, `type`) backed by `$0` BigQuery metadata
//! - `macros/**/*.sql` & `dbt_packages/*/macros/**/*.sql` with `return()` and `{% do ... %}`
//! - Built-in BigQuery fallbacks for `dbt.*` & `dbt_utils.*` (always overridden by installed macros)
//! - Cost-safe `run_query()` interception + fuel limit against infinite loops

use super::preprocess::{install_python_compat, preprocess_jinja};
use super::project::{
    DbtProject, MacroEntry, TargetProfile, find_project_root, load_project, missing_env_var, peek_model_config,
};
use super::relation::{ApiNamespace, DbtColumn, DbtRelation};
use super::{CompiledModel, DbtError, DbtOptions, ModelConfig, ResolvedRef};
use crate::bq::types::TableRef;
use chrono::{Datelike, Duration as ChronoDuration, NaiveDate, NaiveDateTime, Timelike, Utc};
use minijinja::value::{Enumerator, Kwargs, Object, ObjectRepr, Rest, Value};
use minijinja::{Environment, Error, ErrorKind, State};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

const RETURN_SENTINEL: &str = "__BQX_DBT_RETURN__";
const FUEL_LIMIT: u64 = 500_000;
const MAX_MACRO_DEPTH: usize = 32;

thread_local! {
    static RETURN_SLOT: RefCell<Option<Value>> = const { RefCell::new(None) };
    static LAST_MACRO_ERR: RefCell<Option<(PathBuf, usize)>> = const { RefCell::new(None) };
}

struct RenderCtx {
    project: Option<Arc<DbtProject>>,
    opts: DbtOptions,
    target: TargetProfile,
    defer_profile: Option<TargetProfile>,
    model_name: String,
    model_rel_path: String,
    this_rel: DbtRelation,
    collected_config: Mutex<ModelConfig>,
    refs: Mutex<Vec<ResolvedRef>>,
    needed_schemas: Mutex<Vec<TableRef>>,
    ephemerals: Mutex<Vec<(String, String)>>,
    ephemeral_stack: Mutex<Vec<String>>,
    uses_run_query: AtomicBool,
    warnings: Mutex<Vec<String>>,
    macro_depth: AtomicUsize,
}

impl RenderCtx {
    fn record_needed(&self, t: TableRef) {
        let mut g = self.needed_schemas.lock().unwrap();
        if !g.contains(&t) {
            g.push(t);
        }
    }

    fn record_ref(&self, r: ResolvedRef) {
        let mut g = self.refs.lock().unwrap();
        if !g.iter().any(|x| x.table == r.table && x.ephemeral == r.ephemeral) {
            g.push(r);
        }
    }

    fn record_warning(&self, w: impl Into<String>) {
        let w = w.into();
        let mut g = self.warnings.lock().unwrap();
        if !g.contains(&w) {
            g.push(w);
        }
    }

    fn find_macro(&self, pkg: Option<&str>, name: &str) -> Option<MacroEntry> {
        let proj = self.project.as_ref()?;
        if let Some(p) = pkg {
            if p == proj.name
                && let Some(m) = proj.macros.iter().find(|m| m.package.is_none() && m.name == name)
            {
                return Some(m.clone());
            }
            if let Some(m) = proj.macros.iter().find(|m| m.package.as_deref() == Some(p) && m.name == name) {
                return Some(m.clone());
            }
            return None;
        }
        // Unqualified lookup: local project macros take precedence over package macros.
        proj.macros
            .iter()
            .find(|m| m.package.is_none() && m.name == name)
            .or_else(|| proj.macros.iter().find(|m| m.name == name))
            .cloned()
    }

    fn dispatch_macro(&self, name: &str, namespace: Option<&str>) -> Option<MacroEntry> {
        let bq_name = format!("bigquery__{name}");
        let def_name = format!("default__{name}");
        if let Some(proj) = &self.project {
            // 0. Explicit `dispatch:` `search_order` in root `dbt_project.yml`.
            if let Some(ns) = namespace
                && let Some(order) = proj.dispatch_order.get(ns)
            {
                for pkg in order {
                    if let Some(m) = self.find_macro(Some(pkg), &bq_name) {
                        return Some(m);
                    }
                    if let Some(m) = self.find_macro(Some(pkg), &def_name) {
                        return Some(m);
                    }
                }
            }
            // 1. Project override `bigquery__<name>`
            if let Some(m) = proj.macros.iter().find(|m| m.package.is_none() && m.name == bq_name) {
                return Some(m.clone());
            }
            // 2. Requested namespace `bigquery__<name>` then `default__<name>`
            if let Some(ns) = namespace {
                if let Some(m) = self.find_macro(Some(ns), &bq_name) {
                    return Some(m);
                }
                if let Some(m) = self.find_macro(Some(ns), &def_name) {
                    return Some(m);
                }
            }
            // 3. Project `default__<name>`
            if let Some(m) = proj.macros.iter().find(|m| m.package.is_none() && m.name == def_name) {
                return Some(m.clone());
            }
            // 4. Any package `bigquery__<name>` then `default__<name>`
            if let Some(m) = proj.macros.iter().find(|m| m.name == bq_name) {
                return Some(m.clone());
            }
            if let Some(m) = proj.macros.iter().find(|m| m.name == def_name) {
                return Some(m.clone());
            }
        }
        None
    }

    fn resolve_var(&self, name: &str) -> Option<serde_json::Value> {
        if let Some(v) = self.opts.vars.get(name) {
            return Some(v.clone());
        }
        if let Some(proj) = &self.project {
            if let Some(v) = proj.vars.get(name) {
                return Some(v.clone());
            }
            if let Some(v) = proj.package_vars.get(name) {
                return Some(v.clone());
            }
        }
        None
    }

    fn uninstalled_pkg_hint(&self, pkg: &str) -> Option<String> {
        let proj = self.project.as_ref()?;
        if proj.declared_packages.iter().any(|p| p == pkg) && !proj.installed_packages.contains(pkg) {
            return Some(format!(
                "Package `{pkg}` is declared in packages.yml but not installed in dbt_packages/ — run `dbt deps`"
            ));
        }
        None
    }
}

fn json_to_mj(v: &serde_json::Value) -> Value {
    match v {
        serde_json::Value::Null => Value::from(()),
        serde_json::Value::Bool(b) => Value::from(*b),
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Value::from(i)
            } else if let Some(u) = n.as_u64() {
                Value::from(u as i64)
            } else {
                Value::from(n.as_f64().unwrap_or(0.0))
            }
        }
        serde_json::Value::String(s) => Value::from(s.clone()),
        serde_json::Value::Array(a) => Value::from(a.iter().map(json_to_mj).collect::<Vec<_>>()),
        serde_json::Value::Object(m) => {
            let map: BTreeMap<String, Value> = m.iter().map(|(k, v)| (k.clone(), json_to_mj(v))).collect();
            Value::from(map)
        }
    }
}

/// Entry point: compiles a single dbt model SQL buffer.
pub fn compile_model(sql: &str, opts: &DbtOptions) -> Result<CompiledModel, DbtError> {
    LAST_MACRO_ERR.with(|c| *c.borrow_mut() = None);
    RETURN_SLOT.with(|c| *c.borrow_mut() = None);

    let root = find_project_root(opts.file_path.as_deref(), opts.cwd.as_deref());
    let project = match &root {
        Some(r) => Some(load_project(r, opts.profiles_dir.as_deref()).map_err(|e| DbtError {
            message: format!("dbt project load failed: {e}"),
            line: None,
            file: Some(r.join("dbt_project.yml")),
            detail: None,
        })?),
        None => None,
    };

    let (target, available_targets, defer_profile) = resolve_targets(project.as_deref(), opts)?;

    // Determine active model name, relative path, and baseline config.
    let model_name = opts
        .file_path
        .as_deref()
        .and_then(|p| p.file_stem())
        .and_then(|s| s.to_str())
        .unwrap_or("inline_model")
        .to_string();
    let model_rel_path = match (&project, &opts.file_path) {
        (Some(p), Some(fp)) => p.relative_model_path(fp).to_string_lossy().to_string(),
        (_, Some(fp)) => fp.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(),
        _ => format!("{model_name}.sql"),
    };

    let mut base_cfg = ModelConfig::default();
    if let Some(proj) = &project {
        let rel = opts
            .file_path
            .as_deref()
            .map(|p| proj.relative_model_path(p))
            .unwrap_or_else(|| PathBuf::from(&model_name));
        base_cfg.merge_from(&proj.folder_model_config(&rel, None, false));
        if let Some(sc) = proj.schema_configs.get(&model_name) {
            base_cfg.merge_from(sc);
        }
    }
    base_cfg.merge_from(&peek_model_config(sql));

    let prelim_this = make_relation_standard(&target, &model_name, &base_cfg);
    let ctx = Arc::new(RenderCtx {
        project: project.clone(),
        opts: opts.clone(),
        target: target.clone(),
        defer_profile: defer_profile.clone(),
        model_name: model_name.clone(),
        model_rel_path,
        this_rel: prelim_this.clone(),
        collected_config: Mutex::new(base_cfg.clone()),
        refs: Mutex::new(vec![]),
        needed_schemas: Mutex::new(vec![]),
        ephemerals: Mutex::new(vec![]),
        ephemeral_stack: Mutex::new(vec![]),
        uses_run_query: AtomicBool::new(false),
        warnings: Mutex::new(vec![]),
        macro_depth: AtomicUsize::new(0),
    });

    // If the project defines custom naming macros, compute `this` with them!
    let mut resolved_this = resolve_relation_with_macros(&ctx, &target, &model_name, &base_cfg);
    let mut needed_init = Vec::new();
    if opts.is_incremental
        && let Some(defer_tp) = &defer_profile
        && let Some(dev_tr) = resolved_this.to_table_ref()
    {
        if opts.missing_tables.contains(&dev_tr) {
            resolved_this = resolve_relation_with_macros(&ctx, defer_tp, &model_name, &base_cfg);
        } else if !opts.existing_tables.contains_key(&dev_tr) {
            needed_init.push(dev_tr);
        }
    }
    let ctx = Arc::new(RenderCtx {
        project: project.clone(),
        opts: opts.clone(),
        target: target.clone(),
        defer_profile: defer_profile.clone(),
        model_name: model_name.clone(),
        model_rel_path: ctx.model_rel_path.clone(),
        this_rel: resolved_this.clone(),
        collected_config: Mutex::new(base_cfg.clone()),
        refs: Mutex::new(vec![]),
        needed_schemas: Mutex::new(needed_init),
        ephemerals: Mutex::new(vec![]),
        ephemeral_stack: Mutex::new(vec![]),
        uses_run_query: AtomicBool::new(false),
        warnings: Mutex::new(vec![]),
        macro_depth: AtomicUsize::new(0),
    });

    let rendered_body = render_template_str(&ctx, sql, "__bqx_model__")?;

    // Splice any ephemeral CTEs collected during rendering.
    let eph_list = ctx.ephemerals.lock().unwrap().clone();
    let compiled_sql = if eph_list.is_empty() {
        rendered_body
    } else {
        splice_ephemeral_ctes(&rendered_body, &eph_list)
    };

    let final_cfg = ctx.collected_config.lock().unwrap().clone();
    let final_this = resolve_relation_with_macros(&ctx, &target, &model_name, &final_cfg);
    let prod_target = defer_profile.clone().or_else(|| {
        project
            .as_ref()
            .and_then(|p| p.targets.get("prod").or_else(|| p.targets.get("production")).cloned())
    });
    let prod_this_relation = prod_target
        .filter(|pt| pt.name != target.name)
        .and_then(|pt| resolve_relation_with_macros(&ctx, &pt, &model_name, &final_cfg).to_table_ref());

    let project_name = project
        .as_ref()
        .map(|p| p.name.clone())
        .unwrap_or_else(|| "dbt".into());

    Ok(CompiledModel {
        project_root: root,
        project_name,
        target_name: target.name,
        available_targets,
        this_relation: final_this.to_table_ref(),
        prod_this_relation,
        compiled_sql: compiled_sql.trim().to_string(),
        refs: ctx.refs.lock().unwrap().clone(),
        needed_schemas: ctx.needed_schemas.lock().unwrap().clone(),
        config: final_cfg,
        uses_run_query: ctx.uses_run_query.load(Ordering::Relaxed),
        warnings: ctx.warnings.lock().unwrap().clone(),
        ephemerals: eph_list.into_iter().map(|(n, _)| n).collect(),
    })
}

fn resolve_targets(
    project: Option<&DbtProject>,
    opts: &DbtOptions,
) -> Result<(TargetProfile, Vec<String>, Option<TargetProfile>), DbtError> {
    let available: Vec<String> = project
        .map(|p| p.targets.keys().cloned().collect())
        .unwrap_or_default();

    let desired_name = opts
        .target_override
        .as_deref()
        .filter(|s| !s.is_empty())
        .or_else(|| project.map(|p| p.default_target.as_str()).filter(|s| !s.is_empty()))
        .unwrap_or("dev");

    let mut target = if let Some(proj) = project {
        proj.targets
            .get(desired_name)
            .or_else(|| proj.targets.values().next())
            .cloned()
            .unwrap_or_else(|| TargetProfile {
                name: desired_name.to_string(),
                target_type: "bigquery".into(),
                project: opts.fallback_project.clone(),
                dataset: "dbt_dev".into(),
                location: None,
                threads: 4,
            })
    } else {
        TargetProfile {
            name: desired_name.to_string(),
            target_type: "bigquery".into(),
            project: opts.fallback_project.clone(),
            dataset: "dbt_dev".into(),
            location: None,
            threads: 4,
        }
    };

    // Validate that the *active* target has no unset `env_var()` sentinels.
    for field in [&target.project, &target.dataset] {
        if let Some(key) = missing_env_var(field) {
            return Err(DbtError {
                message: format!("profiles.yml target `{}` requires environment variable `{key}`", target.name),
                line: None,
                file: None,
                detail: Some(format!("Export {key} in your shell or add a default in profiles.yml")),
            });
        }
    }
    if target.project.is_empty() {
        target.project = opts.fallback_project.clone();
    }
    if target.dataset.is_empty() {
        target.dataset = "dbt_dev".into();
    }

    let defer_profile = opts
        .defer_target
        .as_deref()
        .filter(|s| !s.is_empty())
        .and_then(|dt| project.and_then(|p| p.targets.get(dt)).cloned())
        .filter(|tp| missing_env_var(&tp.project).is_none() && missing_env_var(&tp.dataset).is_none());

    Ok((target, available, defer_profile))
}

fn make_relation_standard(target: &TargetProfile, model_name: &str, cfg: &ModelConfig) -> DbtRelation {
    let db = cfg.database.as_deref().filter(|s| !s.is_empty()).unwrap_or(&target.project);
    let schema = match cfg.schema.as_deref().filter(|s| !s.is_empty()) {
        Some(custom) => format!("{}_{}", target.dataset, custom.trim()),
        None => target.dataset.clone(),
    };
    let ident = cfg.alias.as_deref().filter(|s| !s.is_empty()).unwrap_or(model_name);
    DbtRelation::bigquery(db, schema, ident)
}

fn resolve_relation_with_macros(ctx: &Arc<RenderCtx>, target: &TargetProfile, model_name: &str, cfg: &ModelConfig) -> DbtRelation {
    let std_rel = make_relation_standard(target, model_name, cfg);
    let Some(proj) = &ctx.project else {
        return std_rel;
    };
    let has_custom = proj.macros.iter().any(|m| {
        m.package.is_none()
            && matches!(
                m.name.as_str(),
                "generate_schema_name" | "generate_database_name" | "generate_alias_name"
            )
    });
    if !has_custom {
        return std_rel;
    }

    // Build a temporary RenderCtx with the requested target so `target.name` / `target.schema`
    // inside `generate_schema_name` matches the target being resolved (e.g. prod vs dev!).
    let sub_ctx = Arc::new(RenderCtx {
        project: ctx.project.clone(),
        opts: ctx.opts.clone(),
        target: target.clone(),
        defer_profile: ctx.defer_profile.clone(),
        model_name: model_name.to_string(),
        model_rel_path: format!("{model_name}.sql"),
        this_rel: std_rel.clone(),
        collected_config: Mutex::new(cfg.clone()),
        refs: Mutex::new(vec![]),
        needed_schemas: Mutex::new(vec![]),
        ephemerals: Mutex::new(vec![]),
        ephemeral_stack: Mutex::new(vec![]),
        uses_run_query: AtomicBool::new(false),
        warnings: Mutex::new(vec![]),
        macro_depth: AtomicUsize::new(ctx.macro_depth.load(Ordering::Relaxed)),
    });

    let node_val = make_node_value(&sub_ctx, model_name, cfg);
    let mut db = std_rel.database.clone().unwrap_or_default();
    let mut schema = std_rel.schema.clone().unwrap_or_default();
    let mut ident = std_rel.identifier.clone().unwrap_or_default();

    if let Some(m) = sub_ctx.find_macro(None, "generate_database_name") {
        let arg = cfg.database.as_deref().map(Value::from).unwrap_or_else(|| Value::from(()));
        if let Ok(v) = invoke_macro(&sub_ctx, &m, &[arg, node_val.clone()]) {
            let s = v.to_string().trim().to_string();
            if !s.is_empty() && s != "none" && s != "None" {
                db = s;
            }
        }
    }
    if let Some(m) = sub_ctx.find_macro(None, "generate_schema_name") {
        let arg = cfg.schema.as_deref().map(Value::from).unwrap_or_else(|| Value::from(()));
        if let Ok(v) = invoke_macro(&sub_ctx, &m, &[arg, node_val.clone()]) {
            let s = v.to_string().trim().to_string();
            if !s.is_empty() && s != "none" && s != "None" {
                schema = s;
            }
        }
    }
    if let Some(m) = sub_ctx.find_macro(None, "generate_alias_name") {
        let arg = cfg.alias.as_deref().map(Value::from).unwrap_or_else(|| Value::from(()));
        if let Ok(v) = invoke_macro(&sub_ctx, &m, &[arg, node_val]) {
            let s = v.to_string().trim().to_string();
            if !s.is_empty() && s != "none" && s != "None" {
                ident = s;
            }
        }
    }
    DbtRelation::bigquery(db, schema, ident)
}

fn make_node_value(ctx: &RenderCtx, name: &str, cfg: &ModelConfig) -> Value {
    let mut cfg_map = BTreeMap::new();
    if let Some(m) = &cfg.materialized {
        cfg_map.insert("materialized", Value::from(m.clone()));
    }
    if let Some(s) = &cfg.schema {
        cfg_map.insert("schema", Value::from(s.clone()));
    }
    if let Some(d) = &cfg.database {
        cfg_map.insert("database", Value::from(d.clone()));
    }
    if let Some(a) = &cfg.alias {
        cfg_map.insert("alias", Value::from(a.clone()));
    }
    cfg_map.insert("tags", Value::from(cfg.tags.clone()));

    let pkg = ctx.project.as_ref().map_or("dbt", |p| p.name.as_str());
    Value::from(BTreeMap::from([
        ("name", Value::from(name.to_string())),
        ("alias", Value::from(cfg.alias.clone().unwrap_or_else(|| name.to_string()))),
        ("schema", Value::from(cfg.schema.clone().unwrap_or_else(|| ctx.target.dataset.clone()))),
        ("database", Value::from(cfg.database.clone().unwrap_or_else(|| ctx.target.project.clone()))),
        ("package_name", Value::from(pkg.to_string())),
        ("resource_type", Value::from("model")),
        ("path", Value::from(ctx.model_rel_path.clone())),
        ("original_file_path", Value::from(format!("models/{}", ctx.model_rel_path))),
        ("unique_id", Value::from(format!("model.{pkg}.{name}"))),
        ("fqn", Value::from(vec![Value::from(pkg.to_string()), Value::from(name.to_string())])),
        ("config", Value::from(cfg_map)),
    ]))
}

fn render_template_str(ctx: &Arc<RenderCtx>, raw_sql: &str, tmpl_name: &str) -> Result<String, DbtError> {
    let pre = preprocess_jinja(raw_sql);
    let mut env = build_env(ctx, None);
    env.add_template(tmpl_name, &pre).map_err(|e| map_jinja_error(e, None))?;
    let tmpl = env.get_template(tmpl_name).map_err(|e| map_jinja_error(e, None))?;
    tmpl.render(minijinja::context!()).map_err(|e| map_jinja_error(e, None))
}

fn map_jinja_error(e: Error, external_file: Option<(PathBuf, usize)>) -> DbtError {
    if let Some((mfile, mline)) = LAST_MACRO_ERR.with(|c| c.borrow_mut().take()) {
        return DbtError {
            message: clean_err_msg(&e),
            line: Some(mline),
            file: Some(mfile),
            detail: e.detail().map(String::from),
        };
    }
    let line = e.line();
    match external_file {
        Some((file, base_line)) => DbtError {
            message: clean_err_msg(&e),
            line: line.map(|l| base_line + l.saturating_sub(1)),
            file: Some(file),
            detail: e.detail().map(String::from),
        },
        None => DbtError {
            message: clean_err_msg(&e),
            line,
            file: None,
            detail: e.detail().map(String::from),
        },
    }
}

fn clean_err_msg(e: &Error) -> String {
    if let Some(d) = e.detail() {
        format!("{}: {d}", e.kind())
    } else {
        e.to_string()
    }
}

fn build_env(ctx: &Arc<RenderCtx>, current_pkg: Option<&str>) -> Environment<'static> {
    let mut env = Environment::new();
    env.set_fuel(Some(FUEL_LIMIT));
    install_python_compat(&mut env);

    // Date +/- timedelta arithmetic helpers used by `rewrite_timedelta_arith`.
    env.add_function("_bqx_date_add", |a: Value, b: Value| -> Result<Value, Error> {
        apply_date_arith(a, b, 1)
    });
    env.add_function("_bqx_date_sub", |a: Value, b: Value| -> Result<Value, Error> {
        apply_date_arith(a, b, -1)
    });

    // ---- Globals -----------------------------------------------------------
    let target_val = Value::from(BTreeMap::from([
        ("name", Value::from(ctx.target.name.clone())),
        ("target_name", Value::from(ctx.target.name.clone())),
        ("type", Value::from(ctx.target.target_type.clone())),
        ("project", Value::from(ctx.target.project.clone())),
        ("database", Value::from(ctx.target.project.clone())),
        ("dataset", Value::from(ctx.target.dataset.clone())),
        ("schema", Value::from(ctx.target.dataset.clone())),
        ("location", ctx.target.location.as_deref().map(Value::from).unwrap_or(Value::from(()))),
        ("threads", Value::from(ctx.target.threads as i64)),
        (
            "profile_name",
            Value::from(ctx.project.as_ref().map_or("dbt", |p| p.profile_name.as_str()).to_string()),
        ),
    ]));
    env.add_global("target", target_val);
    env.add_global("this", Value::from_object(ctx.this_rel.clone()));
    env.add_global("execute", Value::from(true));
    env.add_global("dbt_version", Value::from("1.9.0"));
    env.add_global("invocation_id", Value::from("bqx-single-file"));
    env.add_global("run_started_at", Value::from_object(PyDateTime(Utc::now().naive_utc())));
    env.add_global(
        "project_name",
        Value::from(ctx.project.as_ref().map_or("dbt", |p| p.name.as_str()).to_string()),
    );
    env.add_global(
        "flags",
        Value::from(BTreeMap::from([
            ("FULL_REFRESH", Value::from(ctx.opts.full_refresh)),
            ("WHICH", Value::from("compile")),
            ("STRICT_MODE", Value::from(false)),
        ])),
    );
    env.add_global(
        "model",
        make_node_value(ctx, &ctx.model_name, &ctx.collected_config.lock().unwrap()),
    );
    env.add_global("api", Value::from_object(ApiNamespace));
    env.add_global("modules", Value::from_object(ModulesNamespace));
    env.add_global("exceptions", Value::from_object(ExceptionsNamespace { ctx: ctx.clone() }));
    env.add_global("adapter", Value::from_object(AdapterObject { ctx: ctx.clone() }));
    env.add_global("builtins", Value::from_object(BuiltinsNamespace { ctx: ctx.clone() }));
    env.add_global(
        "graph",
        Value::from(BTreeMap::from([
            ("nodes", Value::from(BTreeMap::<String, Value>::new())),
            ("sources", Value::from(BTreeMap::<String, Value>::new())),
        ])),
    );

    // ---- Core dbt Functions ------------------------------------------------
    let c = ctx.clone();
    env.add_function("ref", move |pos: Rest<Value>, kw: Kwargs| -> Result<Value, Error> {
        let mut all = pos.0;
        all.push(Value::from(kw));
        resolve_ref_call(&c, &all)
    });

    let c = ctx.clone();
    env.add_function("source", move |src: String, tbl: String| -> Result<Value, Error> {
        resolve_source_call(&c, &src, &tbl)
    });

    let c = ctx.clone();
    env.add_function("config", move |pos: Rest<Value>, kw: Kwargs| -> Value {
        let mut all = pos.0;
        all.push(Value::from(kw));
        apply_runtime_config(&c, &all);
        Value::from("")
    });

    let c = ctx.clone();
    env.add_function("var", move |name: String, default: Option<Value>| -> Result<Value, Error> {
        if let Some(v) = c.resolve_var(&name) {
            return Ok(json_to_mj(&v));
        }
        if let Some(def) = default {
            return Ok(def);
        }
        Err(Error::new(
            ErrorKind::InvalidOperation,
            format!("Required dbt var('{name}') is not set. Press Space q V to set it"),
        ))
    });

    env.add_function("env_var", |name: String, default: Option<String>| -> Result<Value, Error> {
        if let Ok(v) = std::env::var(&name) {
            return Ok(Value::from(v));
        }
        if let Some(def) = default {
            return Ok(Value::from(def));
        }
        Err(Error::new(
            ErrorKind::InvalidOperation,
            format!("Environment variable `{name}` is not set"),
        ))
    });

    let inc = ctx.opts.is_incremental && !ctx.opts.full_refresh;
    env.add_function("is_incremental", move || -> bool { inc });

    env.add_function("return", |val: Option<Value>| -> Result<Value, Error> {
        RETURN_SLOT.with(|slot| *slot.borrow_mut() = Some(val.unwrap_or_else(|| Value::from(()))));
        Err(Error::new(ErrorKind::InvalidOperation, RETURN_SENTINEL))
    });

    let c = ctx.clone();
    env.add_function("run_query", move |_sql: String| -> Value {
        c.uses_run_query.store(true, Ordering::Relaxed);
        c.record_warning("Uses run_query() — press Space q d to compile via dbt CLI");
        Value::from_object(EmptyAgateTable)
    });

    let c = ctx.clone();
    env.add_function("log", move |msg: Value, _kw: Kwargs| -> Value {
        let s = msg.to_string();
        if !s.is_empty() {
            c.record_warning(s);
        }
        Value::from("")
    });
    env.add_function("print", |_msg: Value| -> Value { Value::from("") });

    let c = ctx.clone();
    env.add_function("render", move |tmpl: String| -> Result<Value, Error> {
        render_template_str(&c, &tmpl, "__bqx_render__")
            .map(Value::from)
            .map_err(|e| Error::new(ErrorKind::InvalidOperation, e.message))
    });

    env.add_function("set", |seq: Value| -> Value {
        let mut seen = Vec::new();
        if let Ok(it) = seq.try_iter() {
            for v in it {
                if !seen.contains(&v) {
                    seen.push(v);
                }
            }
        }
        Value::from(seen)
    });
    env.add_function("set_strict", |seq: Value| -> Result<Value, Error> {
        let mut seen = Vec::new();
        for v in seq.try_iter()? {
            if !seen.contains(&v) {
                seen.push(v);
            }
        }
        Ok(Value::from(seen))
    });
    env.add_function("zip", |args: &[Value]| -> Value {
        let seqs: Vec<Vec<Value>> = args
            .iter()
            .map(|a| a.try_iter().map(|it| it.collect()).unwrap_or_default())
            .collect();
        let min_len = seqs.iter().map(Vec::len).min().unwrap_or(0);
        let mut out = Vec::with_capacity(min_len);
        for i in 0..min_len {
            out.push(Value::from(seqs.iter().map(|s| s[i].clone()).collect::<Vec<_>>()));
        }
        Value::from(out)
    });
    env.add_function("zip_strict", |args: &[Value]| -> Value {
        let seqs: Vec<Vec<Value>> = args
            .iter()
            .map(|a| a.try_iter().map(|it| it.collect()).unwrap_or_default())
            .collect();
        let min_len = seqs.iter().map(Vec::len).min().unwrap_or(0);
        let mut out = Vec::with_capacity(min_len);
        for i in 0..min_len {
            out.push(Value::from(seqs.iter().map(|s| s[i].clone()).collect::<Vec<_>>()));
        }
        Value::from(out)
    });

    // ---- dbt Filters -------------------------------------------------------
    env.add_filter("as_text", |v: Value| -> String { v.to_string() });
    env.add_filter("as_bool", |v: Value| -> bool { v.is_true() });
    env.add_filter("as_number", |v: Value| -> Value {
        if let Some(i) = v.as_i64() {
            return Value::from(i);
        }
        let s = v.to_string();
        if let Ok(i) = s.trim().parse::<i64>() {
            Value::from(i)
        } else if let Ok(f) = s.trim().parse::<f64>() {
            Value::from(f)
        } else {
            v
        }
    });
    env.add_filter("as_native", |v: Value| -> Value { v });
    env.add_filter("fromjson", |s: String, default: Option<Value>| -> Value {
        serde_json::from_str::<serde_json::Value>(&s)
            .map(|v| json_to_mj(&v))
            .unwrap_or_else(|_| default.unwrap_or_else(|| Value::from(())))
    });
    env.add_filter("fromyaml", |s: String, default: Option<Value>| -> Value {
        serde_saphyr::from_str::<serde_json::Value>(&s)
            .map(|v| json_to_mj(&v))
            .unwrap_or_else(|_| default.unwrap_or_else(|| Value::from(())))
    });
    env.add_filter("toyaml", |v: Value| -> String {
        serde_json::to_string(&v).unwrap_or_else(|_| v.to_string())
    });

    // ---- Indexed Project & Package Macros + Built-in Namespaces ------------
    let mut pkgs: HashSet<String> = HashSet::from(["dbt".into(), "dbt_utils".into(), "dbt_date".into()]);
    let mut top_names: HashSet<String> = HashSet::new();
    if let Some(proj) = &ctx.project {
        pkgs.insert(proj.name.clone());
        for dp in &proj.declared_packages {
            pkgs.insert(dp.clone());
        }
        for m in &proj.macros {
            if let Some(p) = &m.package {
                pkgs.insert(p.clone());
            } else {
                top_names.insert(m.name.clone());
            }
        }
    }

    // Register local macros as top-level callable globals.
    for name in top_names {
        let c = ctx.clone();
        let n = name.clone();
        env.add_global(
            name,
            Value::from_object(MacroCallable { ctx: c, pkg: None, name: n }),
        );
    }
    // Inside a package macro, bring that package's own macros into unqualified scope
    // so intra-package helper calls like `_is_relation(...)` resolve directly.
    if let Some(active_pkg) = current_pkg
        && let Some(proj) = &ctx.project
    {
        for m in proj.macros.iter().filter(|m| m.package.as_deref() == Some(active_pkg)) {
            env.add_global(
                m.name.clone(),
                Value::from_object(MacroCallable {
                    ctx: ctx.clone(),
                    pkg: Some(active_pkg.to_string()),
                    name: m.name.clone(),
                }),
            );
        }
    }
    // Register package namespaces (`dbt`, `dbt_utils`, `dbt_date`, `<project>`, installed & declared packages).
    for pkg in pkgs {
        let c = ctx.clone();
        let p = pkg.clone();
        env.add_global(pkg, Value::from_object(PackageNamespace { ctx: c, pkg: p }));
    }

    env
}

// ---- `ref()` and `source()` Resolution ------------------------------------

fn resolve_ref_call(ctx: &Arc<RenderCtx>, args: &[Value]) -> Result<Value, Error> {
    let mut kw_version: Option<String> = None;
    let mut pos: Vec<&Value> = Vec::new();
    for a in args {
        if let Ok(kw) = Kwargs::try_from(a.clone()) {
            if let Ok(Some(v)) = kw.get::<Option<Value>>("v").or_else(|_| kw.get::<Option<Value>>("version"))
                && !v.is_none()
                && !v.is_undefined()
            {
                kw_version = Some(v.to_string());
            }
        } else {
            pos.push(a);
        }
    }

    let (pkg, model_name) = match pos.as_slice() {
        [m] => (None, m.as_str().unwrap_or("").to_string()),
        [p, m] => (Some(p.as_str().unwrap_or("").to_string()), m.as_str().unwrap_or("").to_string()),
        _ => return Err(Error::new(ErrorKind::InvalidOperation, "ref() expects 1 or 2 arguments")),
    };
    if model_name.is_empty() {
        return Err(Error::new(ErrorKind::InvalidOperation, "ref() model name cannot be empty"));
    }

    let mut cfg = ModelConfig::default();
    let mut found_path: Option<PathBuf> = None;
    let mut effective_name = model_name.clone();

    if let Some(proj) = &ctx.project {
        if let Some((entry, path)) = proj.find_model(pkg.as_deref(), &model_name, kw_version.as_deref()) {
            // For versioned models (`orders_v2.sql`), identifier defaults to `<model>_v<ver>` unless aliased.
            if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                effective_name = stem.to_string();
            }
            cfg = proj.resolve_model_config(&model_name, &path, &entry.rel_path, entry.package.as_deref(), entry.is_seed);
            found_path = Some(path);
        } else {
            let label = match (&pkg, &kw_version) {
                (Some(p), Some(v)) => format!("ref('{p}', '{model_name}', v={v})"),
                (Some(p), None) => format!("ref('{p}', '{model_name}')"),
                (None, Some(v)) => format!("ref('{model_name}', v={v})"),
                (None, None) => format!("ref('{model_name}')"),
            };
            ctx.record_warning(format!("Model not found on disk for {label}; using target default schema"));
        }
    }

    // Handle ephemeral models (`materialized='ephemeral'`) recursively with cycle detection!
    if cfg.materialized.as_deref() == Some("ephemeral") {
        let cte_name = format!("__dbt__cte__{effective_name}");
        {
            let stack = ctx.ephemeral_stack.lock().unwrap();
            if let Some(pos) = stack.iter().position(|s| s == &effective_name) {
                let mut chain: Vec<&str> = stack[pos..].iter().map(String::as_str).collect();
                chain.push(&effective_name);
                return Err(Error::new(
                    ErrorKind::InvalidOperation,
                    format!("Ephemeral model cycle detected: {}", chain.join(" -> ")),
                ));
            }
        }
        let already = ctx.ephemerals.lock().unwrap().iter().any(|(n, _)| n == &cte_name);
        if !already {
            let eph_path = found_path.ok_or_else(|| {
                Error::new(
                    ErrorKind::InvalidOperation,
                    format!("Ephemeral model `{effective_name}` file not found"),
                )
            })?;
            let raw = std::fs::read_to_string(&eph_path).map_err(|e| {
                Error::new(
                    ErrorKind::InvalidOperation,
                    format!("Failed to read ephemeral model `{}`: {e}", eph_path.display()),
                )
            })?;
            ctx.ephemeral_stack.lock().unwrap().push(effective_name.clone());
            let compiled_eph = render_template_str(ctx, &raw, &format!("__eph_{effective_name}__"));
            ctx.ephemeral_stack.lock().unwrap().pop();
            let body = compiled_eph.map_err(|e| Error::new(ErrorKind::InvalidOperation, format!("In ephemeral `{effective_name}`: {}", e.message)))?;
            let clean_body = body.trim().trim_end_matches(';').trim().to_string();
            ctx.ephemerals.lock().unwrap().push((cte_name.clone(), clean_body));
        }
        ctx.record_ref(ResolvedRef {
            label: format!("ref('{model_name}')"),
            table: TableRef::new(&ctx.target.project, &ctx.target.dataset, &cte_name),
            is_source: false,
            deferred: false,
            ephemeral: true,
        });
        return Ok(Value::from_object(DbtRelation::ephemeral(cte_name)));
    }

    let mut rel = resolve_relation_with_macros(ctx, &ctx.target, &effective_name, &cfg);
    let mut deferred = false;

    // Dev deferral (`defer_target`): if dev table is known missing, fall back to prod target.
    if let Some(defer_tp) = &ctx.defer_profile
        && let Some(dev_tr) = rel.to_table_ref()
    {
        if ctx.opts.missing_tables.contains(&dev_tr) {
            rel = resolve_relation_with_macros(ctx, defer_tp, &effective_name, &cfg);
            deferred = true;
        } else if !ctx.opts.existing_tables.contains_key(&dev_tr) {
            // Ask bqx to check whether the dev table exists via $0 metadata.
            ctx.record_needed(dev_tr);
        }
    }

    if let Some(tr) = rel.to_table_ref() {
        ctx.record_ref(ResolvedRef {
            label: format!("ref('{model_name}')"),
            table: tr,
            is_source: false,
            deferred,
            ephemeral: false,
        });
    }

    Ok(Value::from_object(rel))
}

fn resolve_source_call(ctx: &Arc<RenderCtx>, src: &str, tbl: &str) -> Result<Value, Error> {
    let mut rel = if let Some(proj) = &ctx.project
        && let Some(entry) = proj.sources.get(&(src.to_string(), tbl.to_string()))
    {
        let db = entry
            .database
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(&ctx.target.project);
        let sc = entry
            .schema
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(&entry.source_name);
        let id = entry
            .identifier
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(&entry.table_name);
        for f in [db, sc, id] {
            if let Some(key) = missing_env_var(f) {
                return Err(Error::new(
                    ErrorKind::InvalidOperation,
                    format!("source('{src}', '{tbl}') requires environment variable `{key}`"),
                ));
            }
        }
        let mut r = DbtRelation::bigquery(db, sc, id);
        if let Some(q) = entry.quote_database {
            r.quote_database = q;
        }
        if let Some(q) = entry.quote_schema {
            r.quote_schema = q;
        }
        if let Some(q) = entry.quote_identifier {
            r.quote_identifier = q;
        }
        r
    } else {
        ctx.record_warning(format!("Source `{src}.{tbl}` not found in sources YAML; using `{}.{src}.{tbl}`", ctx.target.project));
        DbtRelation::bigquery(&ctx.target.project, src, tbl)
    };
    rel.rel_type = Some("table".into());
    if let Some(tr) = rel.to_table_ref() {
        ctx.record_ref(ResolvedRef {
            label: format!("source('{src}', '{tbl}')"),
            table: tr,
            is_source: true,
            deferred: false,
            ephemeral: false,
        });
    }
    Ok(Value::from_object(rel))
}

fn apply_runtime_config(ctx: &RenderCtx, args: &[Value]) {
    let mut guard = ctx.collected_config.lock().unwrap();
    for a in args {
        if let Ok(kw) = Kwargs::try_from(a.clone()) {
            if let Ok(Some(s)) = kw.get::<Option<String>>("materialized") {
                guard.materialized = Some(s);
            }
            if let Ok(Some(s)) = kw.get::<Option<String>>("schema") {
                guard.schema = Some(s);
            }
            if let Ok(Some(s)) = kw.get::<Option<String>>("database") {
                guard.database = Some(s);
            }
            if let Ok(Some(s)) = kw.get::<Option<String>>("alias") {
                guard.alias = Some(s);
            }
            if let Ok(Some(b)) = kw.get::<Option<bool>>("enabled") {
                guard.enabled = Some(b);
            }
            if let Ok(Some(s)) = kw.get::<Option<String>>("unique_key") {
                guard.unique_key = Some(s);
            }
        }
    }
}

// ---- Ephemeral CTE Splicing -----------------------------------------------

/// Splices compiled ephemeral models (`__dbt__cte__<name>`) into the outer query,
/// safely handling leading SQL comments and merging with existing `WITH [RECURSIVE]`.
pub fn splice_ephemeral_ctes(sql: &str, ctes: &[(String, String)]) -> String {
    if ctes.is_empty() {
        return sql.to_string();
    }
    let defs: Vec<String> = ctes
        .iter()
        .map(|(name, body)| format!("{name} AS (\n{}\n)", indent_lines(body, "  ")))
        .collect();
    let joined = defs.join(",\n");

    let start = skip_leading_ws_and_comments(sql);
    let rest = &sql[start..];
    let prefix = &sql[..start];

    // Check if the query already starts with `WITH [RECURSIVE]`.
    if let Some(after_with) = strip_sql_word_ci(rest, "WITH") {
        let ws_len = after_with.len() - after_with.trim_start().len();
        let after_ws = &after_with[ws_len..];
        if let Some(after_rec) = strip_sql_word_ci(after_ws, "RECURSIVE") {
            let tail = after_rec.trim_start();
            return format!("{prefix}WITH RECURSIVE\n{joined},\n{tail}");
        }
        return format!("{prefix}WITH\n{joined},\n{after_ws}");
    }
    format!("{prefix}WITH\n{joined}\n{rest}")
}

fn indent_lines(s: &str, pad: &str) -> String {
    s.lines().map(|l| format!("{pad}{l}")).collect::<Vec<_>>().join("\n")
}

fn skip_leading_ws_and_comments(s: &str) -> usize {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if i + 1 < b.len() && b[i] == b'-' && b[i + 1] == b'-' {
            i = b[i..].iter().position(|&c| c == b'\n').map_or(b.len(), |n| i + n + 1);
        } else if i < b.len() && b[i] == b'#' {
            i = b[i..].iter().position(|&c| c == b'\n').map_or(b.len(), |n| i + n + 1);
        } else if i + 1 < b.len() && b[i] == b'/' && b[i + 1] == b'*' {
            i = s[i + 2..].find("*/").map_or(b.len(), |n| i + 2 + n + 2);
        } else {
            break;
        }
    }
    i
}

fn strip_sql_word_ci<'a>(s: &'a str, word: &str) -> Option<&'a str> {
    if s.len() < word.len() {
        return None;
    }
    if !s[..word.len()].eq_ignore_ascii_case(word) {
        return None;
    }
    let next = s.as_bytes().get(word.len()).copied();
    if next.is_some_and(|c| c.is_ascii_alphanumeric() || c == b'_') {
        return None;
    }
    Some(&s[word.len()..])
}

// ---- Macro Engine & Built-in `dbt` / `dbt_utils` Fallbacks ----------------

struct MacroCallable {
    ctx: Arc<RenderCtx>,
    pkg: Option<String>,
    name: String,
}

impl fmt::Debug for MacroCallable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "MacroCallable({:?}, {})", self.pkg, self.name)
    }
}

impl Object for MacroCallable {
    fn call(self: &Arc<Self>, _state: &mut State, args: &[Value]) -> Result<Value, Error> {
        if let Some(m) = self.ctx.find_macro(self.pkg.as_deref(), &self.name) {
            return invoke_macro(&self.ctx, &m, args);
        }
        if let Some(res) = call_builtin_macro(&self.ctx, self.pkg.as_deref(), &self.name, args)? {
            return Ok(res);
        }
        Err(Error::new(
            ErrorKind::InvalidOperation,
            format!("Macro `{}` not found", self.name),
        ))
    }
}

struct PackageNamespace {
    ctx: Arc<RenderCtx>,
    pkg: String,
}

impl fmt::Debug for PackageNamespace {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PackageNamespace({})", self.pkg)
    }
}

impl Object for PackageNamespace {
    fn get_value(self: &Arc<Self>, key: &Value) -> Option<Value> {
        let name = key.as_str()?.to_string();
        Some(Value::from_object(MacroCallable {
            ctx: self.ctx.clone(),
            pkg: Some(self.pkg.clone()),
            name,
        }))
    }

    fn call_method(self: &Arc<Self>, _state: &mut State, name: &str, args: &[Value]) -> Result<Value, Error> {
        if let Some(m) = self.ctx.find_macro(Some(&self.pkg), name) {
            return invoke_macro(&self.ctx, &m, args);
        }
        if let Some(res) = call_builtin_macro(&self.ctx, Some(&self.pkg), name, args)? {
            return Ok(res);
        }
        if let Some(hint) = self.ctx.uninstalled_pkg_hint(&self.pkg) {
            return Err(Error::new(ErrorKind::InvalidOperation, format!("{hint} (called `{}.{name}`)", self.pkg)));
        }
        Err(Error::new(
            ErrorKind::UnknownMethod,
            format!("Package `{}` has no macro `{name}`", self.pkg),
        ))
    }
}

fn invoke_macro(ctx: &Arc<RenderCtx>, m: &MacroEntry, args: &[Value]) -> Result<Value, Error> {
    let depth = ctx.macro_depth.fetch_add(1, Ordering::Relaxed) + 1;
    if depth > MAX_MACRO_DEPTH {
        ctx.macro_depth.fetch_sub(1, Ordering::Relaxed);
        return Err(Error::new(
            ErrorKind::InvalidOperation,
            format!("Macro recursion limit exceeded while calling `{}`", m.name),
        ));
    }
    let res = invoke_macro_inner(ctx, m, args);
    ctx.macro_depth.fetch_sub(1, Ordering::Relaxed);
    res
}

fn invoke_macro_inner(ctx: &Arc<RenderCtx>, m: &MacroEntry, args: &[Value]) -> Result<Value, Error> {
    let mut env = build_env(ctx, m.package.as_deref());

    // Split positional vs keyword arguments.
    let mut pos: Vec<Value> = Vec::new();
    let mut kw_map: BTreeMap<String, Value> = BTreeMap::new();
    for a in args {
        if let Ok(kw) = Kwargs::try_from(a.clone()) {
            for k in kw.args() {
                if let Ok(v) = kw.get::<Value>(k) {
                    kw_map.insert(k.to_string(), v);
                }
            }
        } else {
            pos.push(a.clone());
        }
    }

    // Bind formal parameters + defaults.
    let mut locals: BTreeMap<String, Value> = BTreeMap::new();
    let mut pos_idx = 0usize;
    let mut used_kw: HashSet<String> = HashSet::new();

    for param in &m.params {
        if param.is_varargs {
            let rest: Vec<Value> = pos[pos_idx..].to_vec();
            pos_idx = pos.len();
            locals.insert(param.name.clone(), Value::from(rest));
            continue;
        }
        if param.is_kwargs {
            let mut extra = BTreeMap::new();
            for (k, v) in &kw_map {
                if !used_kw.contains(k) {
                    extra.insert(k.clone(), v.clone());
                }
            }
            locals.insert(param.name.clone(), Value::from(extra));
            continue;
        }
        if let Some(v) = kw_map.get(&param.name) {
            used_kw.insert(param.name.clone());
            locals.insert(param.name.clone(), v.clone());
        } else if pos_idx < pos.len() {
            locals.insert(param.name.clone(), pos[pos_idx].clone());
            pos_idx += 1;
        } else if let Some(def_expr) = &param.default_expr {
            let val = eval_default_expr(&env, def_expr, &locals);
            locals.insert(param.name.clone(), val);
        } else {
            locals.insert(param.name.clone(), Value::from(()));
        }
    }
    locals.insert("varargs".into(), Value::from(pos[pos_idx..].to_vec()));
    let rem_kw: BTreeMap<String, Value> = kw_map.into_iter().filter(|(k, _)| !used_kw.contains(k)).collect();
    locals.insert("kwargs".into(), Value::from(rem_kw));

    let pre = preprocess_jinja(&m.body);
    let tmpl_name = format!("__macro_{}__", m.name);
    env.add_template(&tmpl_name, &pre).inspect_err(|e| {
        if let Some(l) = e.line() {
            LAST_MACRO_ERR.with(|c| *c.borrow_mut() = Some((m.file.clone(), m.body_line + l.saturating_sub(1))));
        }
    })?;
    let tmpl = env.get_template(&tmpl_name)?;
    match tmpl.render(Value::from(locals)) {
        Ok(rendered) => Ok(Value::from(rendered)),
        Err(e) => {
            if e.to_string().contains(RETURN_SENTINEL)
                && let Some(ret) = RETURN_SLOT.with(|s| s.borrow_mut().take())
            {
                return Ok(ret);
            }
            if let Some(l) = e.line() {
                LAST_MACRO_ERR.with(|c| {
                    if c.borrow().is_none() {
                        *c.borrow_mut() = Some((m.file.clone(), m.body_line + l.saturating_sub(1)));
                    }
                });
            }
            Err(e)
        }
    }
}

fn eval_default_expr(env: &Environment<'_>, expr: &str, locals: &BTreeMap<String, Value>) -> Value {
    let e = expr.trim();
    if e.eq_ignore_ascii_case("none") {
        return Value::from(());
    }
    if e.eq_ignore_ascii_case("true") {
        return Value::from(true);
    }
    if e.eq_ignore_ascii_case("false") {
        return Value::from(false);
    }
    if let Ok(i) = e.parse::<i64>() {
        return Value::from(i);
    }
    if let Ok(expr_obj) = env.compile_expression(e)
        && let Ok(v) = expr_obj.eval(Value::from(locals.clone()))
    {
        return v;
    }
    Value::from(())
}

/// Built-in BigQuery implementations for the most widely used `dbt.*` and `dbt_utils.*`
/// macros, used only when the macro is not already provided by `macros/` or `dbt_packages/`.
fn call_builtin_macro(ctx: &Arc<RenderCtx>, pkg: Option<&str>, name: &str, args: &[Value]) -> Result<Option<Value>, Error> {
    let bare = name
        .strip_prefix("bigquery__")
        .or_else(|| name.strip_prefix("default__"))
        .unwrap_or(name);

    let (pos, kw) = split_pos_kw(args);
    let arg_s = |i: usize| pos.get(i).map(ToString::to_string).unwrap_or_default();

    // `dbt.*` cross-database macros (BigQuery SQL dialect)
    if matches!(pkg, None | Some("dbt")) {
        match bare {
            "safe_cast" | "cast" => {
                let expr = kw.get("field").or_else(|| pos.first()).map(ToString::to_string).unwrap_or_default();
                let ty = kw.get("type").or_else(|| pos.get(1)).map(ToString::to_string).unwrap_or_default();
                let func = if bare == "safe_cast" { "SAFE_CAST" } else { "CAST" };
                return Ok(Some(Value::from(format!("{func}({expr} AS {ty})"))));
            }
            "dateadd" => {
                let part = kw.get("datepart").or_else(|| pos.first()).map(ToString::to_string).unwrap_or_default().to_ascii_uppercase();
                let interval = kw.get("interval").or_else(|| pos.get(1)).map(ToString::to_string).unwrap_or_default();
                let dt = kw.get("from_date_or_timestamp").or_else(|| pos.get(2)).map(ToString::to_string).unwrap_or_default();
                return Ok(Some(Value::from(format!(
                    "DATETIME_ADD(CAST({dt} AS DATETIME), INTERVAL {interval} {part})"
                ))));
            }
            "datediff" => {
                let first = kw.get("first_date").or_else(|| pos.first()).map(ToString::to_string).unwrap_or_default();
                let second = kw.get("second_date").or_else(|| pos.get(1)).map(ToString::to_string).unwrap_or_default();
                let part = kw.get("datepart").or_else(|| pos.get(2)).map(ToString::to_string).unwrap_or_default().to_ascii_uppercase();
                return Ok(Some(Value::from(format!(
                    "DATETIME_DIFF(CAST({second} AS DATETIME), CAST({first} AS DATETIME), {part})"
                ))));
            }
            "date_trunc" => {
                let part = kw.get("datepart").or_else(|| pos.first()).map(ToString::to_string).unwrap_or_default().to_ascii_uppercase();
                let dt = kw.get("date").or_else(|| pos.get(1)).map(ToString::to_string).unwrap_or_default();
                return Ok(Some(Value::from(format!("DATE_TRUNC({dt}, {part})"))));
            }
            "last_day" => {
                let dt = kw.get("date").or_else(|| pos.first()).map(ToString::to_string).unwrap_or_default();
                let part = kw.get("datepart").or_else(|| pos.get(1)).map(ToString::to_string).unwrap_or_else(|| "MONTH".into()).to_ascii_uppercase();
                return Ok(Some(Value::from(format!("LAST_DAY(CAST({dt} AS DATE), {part})"))));
            }
            "date" => {
                return Ok(Some(Value::from(format!("DATE({}, {}, {})", arg_s(0), arg_s(1), arg_s(2)))));
            }
            "current_timestamp" | "current_timestamp_backcompat" | "current_timestamp_in_utc_backcompat" => {
                return Ok(Some(Value::from("CURRENT_TIMESTAMP()")));
            }
            "concat" => {
                let items: Vec<String> = kw
                    .get("fields")
                    .or_else(|| pos.first())
                    .and_then(|v| v.try_iter().ok())
                    .map(|it| it.map(|x| x.to_string()).collect())
                    .unwrap_or_default();
                return Ok(Some(Value::from(format!("CONCAT({})", items.join(", ")))));
            }
            "hash" => return Ok(Some(Value::from(format!("TO_HEX(MD5(CAST({} AS STRING)))", arg_s(0))))),
            "split_part" => {
                let s = kw.get("string_text").or_else(|| pos.first()).map(ToString::to_string).unwrap_or_default();
                let sep = kw.get("delimiter_text").or_else(|| pos.get(1)).map(ToString::to_string).unwrap_or_default();
                let idx = kw.get("part_number").or_else(|| pos.get(2)).map(ToString::to_string).unwrap_or_default();
                return Ok(Some(Value::from(format!("SPLIT({s}, {sep})[SAFE_ORDINAL({idx})]"))));
            }
            "string_literal" => return Ok(Some(Value::from(format!("'{}'", arg_s(0).replace('\'', "\\'"))))),
            "escape_single_quotes" => return Ok(Some(Value::from(arg_s(0).replace('\'', "\\'")))),
            "cast_bool_to_text" => return Ok(Some(Value::from(format!("CAST({} AS STRING)", arg_s(0))))),
            "type_string" => return Ok(Some(Value::from("STRING"))),
            "type_int" | "type_bigint" => return Ok(Some(Value::from("INT64"))),
            "type_float" => return Ok(Some(Value::from("FLOAT64"))),
            "type_numeric" => return Ok(Some(Value::from("NUMERIC"))),
            "type_timestamp" => return Ok(Some(Value::from("TIMESTAMP"))),
            "type_boolean" => return Ok(Some(Value::from("BOOL"))),
            "type_json" => return Ok(Some(Value::from("JSON"))),
            "intersect" => return Ok(Some(Value::from("INTERSECT DISTINCT"))),
            "except" => return Ok(Some(Value::from("EXCEPT DISTINCT"))),
            "right" => return Ok(Some(Value::from(format!("RIGHT({}, {})", arg_s(0), arg_s(1))))),
            "position" => return Ok(Some(Value::from(format!("STRPOS({}, {})", arg_s(1), arg_s(0))))),
            "replace" => return Ok(Some(Value::from(format!("REPLACE({}, {}, {})", arg_s(0), arg_s(1), arg_s(2))))),
            "length" => return Ok(Some(Value::from(format!("LENGTH({})", arg_s(0))))),
            "any_value" => return Ok(Some(Value::from(format!("ANY_VALUE({})", arg_s(0))))),
            "bool_or" => return Ok(Some(Value::from(format!("LOGICAL_OR({})", arg_s(0))))),
            "listagg" => {
                let measure = kw.get("measure").or_else(|| pos.first()).map(ToString::to_string).unwrap_or_default();
                let delim = kw.get("delimiter_text").or_else(|| pos.get(1)).map(ToString::to_string).unwrap_or_else(|| "','".into());
                return Ok(Some(Value::from(format!("STRING_AGG({measure}, {delim})"))));
            }
            "get_powers_of_two" => {
                let upper = pos.first().and_then(|v| v.as_i64()).unwrap_or(1).max(1);
                let mut n = 1i64;
                let mut out = Vec::new();
                while n <= upper {
                    out.push(Value::from(n));
                    n = n.saturating_mul(2);
                    if n <= 0 {
                        break;
                    }
                }
                return Ok(Some(Value::from(out)));
            }
            _ => {}
        }
    }

    // `dbt_utils.*` macros
    if matches!(pkg, None | Some("dbt_utils")) {
        match bare {
            "star" => {
                let from_val = kw.get("from").or_else(|| pos.first()).cloned();
                let relation_alias = kw.get("relation_alias").and_then(|v| v.as_str()).map(String::from);
                let prefix = kw.get("prefix").and_then(|v| v.as_str()).unwrap_or("");
                let suffix = kw.get("suffix").and_then(|v| v.as_str()).unwrap_or("");
                let except: HashSet<String> = kw
                    .get("except")
                    .and_then(|v| v.try_iter().ok())
                    .map(|it| it.map(|x| x.to_string().to_lowercase()).collect())
                    .unwrap_or_default();
                let quote_identifiers = kw.get("quote_identifiers").map(|v| v.is_true()).unwrap_or(true);
                let cols = from_val
                    .as_ref()
                    .and_then(|v| get_columns_for_value(ctx, v))
                    .unwrap_or_default();
                if cols.is_empty() {
                    // Fallback while metadata is still being fetched (or unknown relation).
                    let star = match &relation_alias {
                        Some(a) if !a.is_empty() => format!("{a}.*"),
                        _ => "*".into(),
                    };
                    if except.is_empty() {
                        return Ok(Some(Value::from(star)));
                    }
                    let ex: Vec<String> = except.into_iter().map(|c| format!("`{c}`")).collect();
                    return Ok(Some(Value::from(format!("{star} EXCEPT ({})", ex.join(", ")))));
                }
                let mut out_cols = Vec::new();
                for c in cols {
                    if except.contains(&c.name.to_lowercase()) {
                        continue;
                    }
                    let qname = if quote_identifiers { format!("`{}`", c.name) } else { c.name.clone() };
                    let lhs = match &relation_alias {
                        Some(a) if !a.is_empty() => format!("{a}.{qname}"),
                        _ => qname,
                    };
                    if !prefix.is_empty() || !suffix.is_empty() {
                        let alias = format!("{prefix}{}{suffix}", c.name);
                        let qalias = if quote_identifiers { format!("`{alias}`") } else { alias };
                        out_cols.push(format!("{lhs} AS {qalias}"));
                    } else {
                        out_cols.push(lhs);
                    }
                }
                return Ok(Some(Value::from(out_cols.join(",\n    "))));
            }
            "generate_surrogate_key" | "surrogate_key" => {
                let list_val = kw.get("field_list").or_else(|| pos.first());
                let cols: Vec<String> = list_val
                    .and_then(|v| v.try_iter().ok())
                    .map(|it| {
                        it.map(|x| format!("COALESCE(CAST({} AS STRING), '_dbt_utils_surrogate_key_null_')", x))
                            .collect()
                    })
                    .unwrap_or_default();
                if cols.is_empty() {
                    return Ok(Some(Value::from("TO_HEX(MD5(''))")));
                }
                return Ok(Some(Value::from(format!(
                    "TO_HEX(MD5(CONCAT({})))",
                    cols.join(", '-', ")
                ))));
            }
            "safe_divide" => {
                let num = kw.get("numerator").or_else(|| pos.first()).map(ToString::to_string).unwrap_or_default();
                let den = kw.get("denominator").or_else(|| pos.get(1)).map(ToString::to_string).unwrap_or_default();
                return Ok(Some(Value::from(format!("SAFE_DIVIDE({num}, {den})"))));
            }
            "date_spine" => {
                let datepart = kw.get("datepart").or_else(|| pos.first()).map(ToString::to_string).unwrap_or_else(|| "day".into());
                let start = kw.get("start_date").or_else(|| pos.get(1)).map(ToString::to_string).unwrap_or_else(|| "DATE '2020-01-01'".into());
                let end = kw.get("end_date").or_else(|| pos.get(2)).map(ToString::to_string).unwrap_or_else(|| "CURRENT_DATE()".into());
                let part = datepart.trim_matches('\'').to_ascii_uppercase();
                let col = format!("date_{}", datepart.trim_matches('\'').to_lowercase());
                return Ok(Some(Value::from(format!(
                    "SELECT {col} FROM UNNEST(GENERATE_DATE_ARRAY(CAST({start} AS DATE), DATE_SUB(CAST({end} AS DATE), INTERVAL 1 {part}), INTERVAL 1 {part})) AS {col}"
                ))));
            }
            "slugify" => {
                let s = arg_s(0).to_lowercase();
                let slug: String = s
                    .chars()
                    .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
                    .collect();
                return Ok(Some(Value::from(slug)));
            }
            "pretty_time" => {
                let fmt_s = pos.first().and_then(|v| v.as_str()).unwrap_or("%H:%M:%S");
                return Ok(Some(Value::from(Utc::now().format(fmt_s).to_string())));
            }
            "get_relations_by_prefix" => {
                let schema = kw.get("schema").or_else(|| pos.first()).and_then(|v| v.as_str()).unwrap_or("");
                let prefix = kw.get("prefix").or_else(|| pos.get(1)).and_then(|v| v.as_str()).unwrap_or("");
                let exclude = kw.get("exclude").or_else(|| pos.get(2)).and_then(|v| v.as_str()).unwrap_or("");
                let db = kw.get("database").or_else(|| pos.get(3)).and_then(|v| v.as_str()).unwrap_or(&ctx.target.project);
                let mut rels: Vec<Value> = ctx
                    .opts
                    .existing_tables
                    .keys()
                    .filter(|t| {
                        t.project.eq_ignore_ascii_case(db)
                            && t.dataset.eq_ignore_ascii_case(schema)
                            && t.table.starts_with(prefix)
                            && (exclude.is_empty() || !t.table.contains(exclude))
                    })
                    .map(|t| Value::from_object(DbtRelation::bigquery(&t.project, &t.dataset, &t.table)))
                    .collect();
                rels.sort_by_key(|a| a.to_string());
                return Ok(Some(Value::from(rels)));
            }
            "_is_relation" | "_is_ephemeral" => {
                return Ok(Some(Value::from("")));
            }
            _ => {}
        }
    }

    // `dbt_date.*` BigQuery fallbacks (always overridden when `dbt_packages/dbt_date` is installed)
    if pkg == Some("dbt_date") {
        match bare {
            "today" => return Ok(Some(Value::from("CURRENT_DATE()"))),
            "yesterday" => return Ok(Some(Value::from("DATE_SUB(CURRENT_DATE(), INTERVAL 1 DAY)"))),
            "tomorrow" => return Ok(Some(Value::from("DATE_ADD(CURRENT_DATE(), INTERVAL 1 DAY)"))),
            "now" => return Ok(Some(Value::from("CURRENT_TIMESTAMP()"))),
            "n_days_ago" => {
                let n = kw.get("n").or_else(|| pos.first()).map(ToString::to_string).unwrap_or_else(|| "1".into());
                let dt = kw.get("date").or_else(|| pos.get(1)).map(ToString::to_string).unwrap_or_else(|| "CURRENT_DATE()".into());
                return Ok(Some(Value::from(format!("DATE_SUB(CAST({dt} AS DATE), INTERVAL {n} DAY)"))));
            }
            "n_weeks_ago" => {
                let n = kw.get("n").or_else(|| pos.first()).map(ToString::to_string).unwrap_or_else(|| "1".into());
                let dt = kw.get("date").or_else(|| pos.get(1)).map(ToString::to_string).unwrap_or_else(|| "CURRENT_DATE()".into());
                return Ok(Some(Value::from(format!("DATE_SUB(CAST({dt} AS DATE), INTERVAL {n} WEEK)"))));
            }
            "n_months_ago" => {
                let n = kw.get("n").or_else(|| pos.first()).map(ToString::to_string).unwrap_or_else(|| "1".into());
                let dt = kw.get("date").or_else(|| pos.get(1)).map(ToString::to_string).unwrap_or_else(|| "CURRENT_DATE()".into());
                return Ok(Some(Value::from(format!("DATE_SUB(CAST({dt} AS DATE), INTERVAL {n} MONTH)"))));
            }
            "date_part" => {
                let part = kw.get("datepart").or_else(|| pos.first()).map(ToString::to_string).unwrap_or_default().to_ascii_uppercase();
                let dt = kw.get("date").or_else(|| pos.get(1)).map(ToString::to_string).unwrap_or_default();
                return Ok(Some(Value::from(format!("EXTRACT({part} FROM {dt})"))));
            }
            "day_name" => {
                let dt = kw.get("date").or_else(|| pos.first()).map(ToString::to_string).unwrap_or_default();
                let short = kw.get("short").map(Value::is_true).unwrap_or(true);
                let fmt = if short { "%a" } else { "%A" };
                return Ok(Some(Value::from(format!("FORMAT_DATE('{fmt}', CAST({dt} AS DATE))"))));
            }
            "month_name" => {
                let dt = kw.get("date").or_else(|| pos.first()).map(ToString::to_string).unwrap_or_default();
                let short = kw.get("short").map(Value::is_true).unwrap_or(true);
                let fmt = if short { "%b" } else { "%B" };
                return Ok(Some(Value::from(format!("FORMAT_DATE('{fmt}', CAST({dt} AS DATE))"))));
            }
            "week_start" => {
                let dt = kw.get("date").or_else(|| pos.first()).map(ToString::to_string).unwrap_or_default();
                return Ok(Some(Value::from(format!("DATE_TRUNC(CAST({dt} AS DATE), WEEK(SUNDAY))"))));
            }
            "iso_week_start" => {
                let dt = kw.get("date").or_else(|| pos.first()).map(ToString::to_string).unwrap_or_default();
                return Ok(Some(Value::from(format!("DATE_TRUNC(CAST({dt} AS DATE), ISOWEEK)"))));
            }
            "from_unixtimestamp" => {
                let epochs = kw.get("epochs").or_else(|| pos.first()).map(ToString::to_string).unwrap_or_default();
                return Ok(Some(Value::from(format!("TIMESTAMP_SECONDS(CAST({epochs} AS INT64))"))));
            }
            "to_unixtimestamp" => {
                let ts = kw.get("timestamp").or_else(|| pos.first()).map(ToString::to_string).unwrap_or_default();
                return Ok(Some(Value::from(format!("UNIX_SECONDS(CAST({ts} AS TIMESTAMP))"))));
            }
            "convert_timezone" => {
                let col = kw.get("column").or_else(|| pos.first()).map(ToString::to_string).unwrap_or_default();
                let target_tz = kw.get("target_tz").or_else(|| pos.get(1)).map(ToString::to_string).unwrap_or_else(|| "'UTC'".into());
                return Ok(Some(Value::from(format!("DATETIME(TIMESTAMP({col}), '{target_tz}')"))));
            }
            _ => {}
        }
    }

    Ok(None)
}

fn apply_date_arith(a: Value, b: Value, sign: i64) -> Result<Value, Error> {
    if let (Some(d), Some(td)) = (a.downcast_object_ref::<PyDate>(), b.downcast_object_ref::<PyTimeDelta>()) {
        let delta = if sign >= 0 { td.0 } else { -td.0 };
        let res = d.0 + delta;
        return Ok(Value::from_object(PyDate(res)));
    }
    if let (Some(dt), Some(td)) = (a.downcast_object_ref::<PyDateTime>(), b.downcast_object_ref::<PyTimeDelta>()) {
        let delta = if sign >= 0 { td.0 } else { -td.0 };
        let res = dt.0 + delta;
        return Ok(Value::from_object(PyDateTime(res)));
    }
    if sign < 0
        && let (Some(d1), Some(d2)) = (a.downcast_object_ref::<PyDate>(), b.downcast_object_ref::<PyDate>())
    {
        return Ok(Value::from_object(PyTimeDelta(d1.0 - d2.0)));
    }
    if let (Some(x), Some(y)) = (a.as_i64(), b.as_i64()) {
        return Ok(Value::from(if sign >= 0 { x + y } else { x - y }));
    }
    Err(Error::new(
        ErrorKind::InvalidOperation,
        format!("Unsupported date/timedelta arithmetic: {a} and {b}"),
    ))
}

fn split_pos_kw(args: &[Value]) -> (Vec<Value>, BTreeMap<String, Value>) {
    let mut pos = Vec::new();
    let mut kw_map = BTreeMap::new();
    for a in args {
        if let Ok(kw) = Kwargs::try_from(a.clone()) {
            for k in kw.args() {
                if let Ok(v) = kw.get::<Value>(k) {
                    kw_map.insert(k.to_string(), v);
                }
            }
        } else {
            pos.push(a.clone());
        }
    }
    (pos, kw_map)
}

fn get_columns_for_value(ctx: &Arc<RenderCtx>, rel_val: &Value) -> Option<Vec<DbtColumn>> {
    let tr = relation_value_to_table_ref(rel_val)?;
    if let Some(info) = ctx.opts.existing_tables.get(&tr) {
        return Some(info.fields.iter().map(DbtColumn::from_field).collect());
    }
    // Not in local cache yet: record so bqx fetches `$0` metadata asynchronously and re-renders.
    ctx.record_needed(tr);
    None
}

fn relation_value_to_table_ref(v: &Value) -> Option<TableRef> {
    if let Some(rel) = v.downcast_object_ref::<DbtRelation>() {
        return rel.to_table_ref();
    }
    let db = v.get_attr("database").ok().and_then(|x| x.as_str().map(String::from))?;
    let sc = v.get_attr("schema").ok().and_then(|x| x.as_str().map(String::from))?;
    let id = v.get_attr("identifier").ok().and_then(|x| x.as_str().map(String::from))?;
    (!db.is_empty() && !sc.is_empty() && !id.is_empty()).then(|| TableRef::new(&db, &sc, &id))
}

// ---- `adapter` Object -----------------------------------------------------

struct AdapterObject {
    ctx: Arc<RenderCtx>,
}

impl fmt::Debug for AdapterObject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AdapterObject(bigquery)")
    }
}

impl Object for AdapterObject {
    fn call_method(self: &Arc<Self>, _state: &mut State, name: &str, args: &[Value]) -> Result<Value, Error> {
        let (pos, kw) = split_pos_kw(args);
        match name {
            "type" => Ok(Value::from("bigquery")),
            "quote" => {
                let ident = pos.first().map(ToString::to_string).unwrap_or_default();
                Ok(Value::from(format!("`{}`", ident.trim_matches('`'))))
            }
            "dispatch" => {
                let mname = kw
                    .get("macro_name")
                    .or_else(|| pos.first())
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let mns = kw
                    .get("macro_namespace")
                    .or_else(|| pos.get(1))
                    .and_then(|v| v.as_str())
                    .map(String::from);
                Ok(Value::from_object(DispatchedMacro {
                    ctx: self.ctx.clone(),
                    name: mname,
                    namespace: mns,
                }))
            }
            "get_relation" => {
                let db = kw.get("database").or_else(|| pos.first()).and_then(|v| v.as_str()).unwrap_or("").to_string();
                let sc = kw.get("schema").or_else(|| pos.get(1)).and_then(|v| v.as_str()).unwrap_or("").to_string();
                let id = kw.get("identifier").or_else(|| pos.get(2)).and_then(|v| v.as_str()).unwrap_or("").to_string();
                let tr = TableRef::new(&db, &sc, &id);
                if self.ctx.opts.missing_tables.contains(&tr) {
                    return Ok(Value::from(()));
                }
                if !self.ctx.opts.existing_tables.contains_key(&tr) {
                    self.ctx.record_needed(tr);
                }
                Ok(Value::from_object(DbtRelation::bigquery(db, sc, id)))
            }
            "get_columns_in_relation" => {
                let rel = kw.get("relation").or_else(|| pos.first());
                let cols = rel
                    .and_then(|r| get_columns_for_value(&self.ctx, r))
                    .unwrap_or_default();
                Ok(Value::from(cols.into_iter().map(Value::from_object).collect::<Vec<_>>()))
            }
            "already_exists" => {
                let sc = pos.first().and_then(|v| v.as_str()).unwrap_or("");
                let id = pos.get(1).and_then(|v| v.as_str()).unwrap_or("");
                let tr = TableRef::new(&self.ctx.target.project, sc, id);
                Ok(Value::from(self.ctx.opts.existing_tables.contains_key(&tr)))
            }
            _ => Err(Error::new(ErrorKind::UnknownMethod, format!("adapter has no method `{name}`"))),
        }
    }
}

struct DispatchedMacro {
    ctx: Arc<RenderCtx>,
    name: String,
    namespace: Option<String>,
}

impl fmt::Debug for DispatchedMacro {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "DispatchedMacro({}, {:?})", self.name, self.namespace)
    }
}

impl Object for DispatchedMacro {
    fn call(self: &Arc<Self>, _state: &mut State, args: &[Value]) -> Result<Value, Error> {
        if let Some(m) = self.ctx.dispatch_macro(&self.name, self.namespace.as_deref()) {
            return invoke_macro(&self.ctx, &m, args);
        }
        if let Some(res) = call_builtin_macro(&self.ctx, self.namespace.as_deref(), &self.name, args)? {
            return Ok(res);
        }
        Err(Error::new(
            ErrorKind::InvalidOperation,
            format!(
                "adapter.dispatch('{}'{}) could not find bigquery__{} or default__{}",
                self.name,
                self.namespace.as_deref().map_or(String::new(), |n| format!(", '{n}'")),
                self.name,
                self.name
            ),
        ))
    }
}

// ---- `builtins`, `exceptions`, `run_query` Agate Stub ---------------------

struct BuiltinsNamespace {
    ctx: Arc<RenderCtx>,
}

impl fmt::Debug for BuiltinsNamespace {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("BuiltinsNamespace")
    }
}

impl Object for BuiltinsNamespace {
    fn call_method(self: &Arc<Self>, _state: &mut State, name: &str, args: &[Value]) -> Result<Value, Error> {
        match name {
            "ref" => resolve_ref_call(&self.ctx, args),
            "source" => {
                let s = args.first().and_then(|v| v.as_str()).unwrap_or("");
                let t = args.get(1).and_then(|v| v.as_str()).unwrap_or("");
                resolve_source_call(&self.ctx, s, t)
            }
            "config" => {
                apply_runtime_config(&self.ctx, args);
                Ok(Value::from(""))
            }
            _ => Err(Error::new(ErrorKind::UnknownMethod, format!("builtins has no `{name}`"))),
        }
    }
}

struct ExceptionsNamespace {
    ctx: Arc<RenderCtx>,
}

impl fmt::Debug for ExceptionsNamespace {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ExceptionsNamespace")
    }
}

impl Object for ExceptionsNamespace {
    fn call_method(self: &Arc<Self>, _state: &mut State, name: &str, args: &[Value]) -> Result<Value, Error> {
        let msg = args.first().map(ToString::to_string).unwrap_or_default();
        match name {
            "raise_compiler_error" => Err(Error::new(ErrorKind::InvalidOperation, msg)),
            "warn" => {
                self.ctx.record_warning(msg);
                Ok(Value::from(""))
            }
            _ => Err(Error::new(ErrorKind::UnknownMethod, format!("exceptions has no `{name}`"))),
        }
    }
}

#[derive(Debug)]
struct EmptyAgateTable;

impl Object for EmptyAgateTable {
    fn get_value(self: &Arc<Self>, key: &Value) -> Option<Value> {
        match key.as_str()? {
            "columns" => Some(Value::from_object(EmptyAgateColumns)),
            "rows" => Some(Value::from(Vec::<Value>::new())),
            "column_names" => Some(Value::from(Vec::<Value>::new())),
            _ => None,
        }
    }
}

#[derive(Debug)]
struct EmptyAgateColumns;

impl Object for EmptyAgateColumns {
    fn repr(self: &Arc<Self>) -> ObjectRepr {
        ObjectRepr::Seq
    }
    fn get_value(self: &Arc<Self>, _key: &Value) -> Option<Value> {
        Some(Value::from_object(EmptyAgateCol))
    }
    fn enumerate(self: &Arc<Self>) -> Enumerator {
        Enumerator::Seq(0)
    }
}

#[derive(Debug)]
struct EmptyAgateCol;

impl Object for EmptyAgateCol {
    fn call_method(self: &Arc<Self>, _state: &mut State, name: &str, _args: &[Value]) -> Result<Value, Error> {
        if name == "values" {
            Ok(Value::from(Vec::<Value>::new()))
        } else {
            Ok(Value::from(()))
        }
    }
}

// ---- `modules.datetime`, `modules.pytz`, `modules.re` ---------------------

#[derive(Debug)]
struct ModulesNamespace;

impl Object for ModulesNamespace {
    fn get_value(self: &Arc<Self>, key: &Value) -> Option<Value> {
        match key.as_str()? {
            "datetime" => Some(Value::from_object(DatetimeModule)),
            "pytz" => Some(Value::from_object(PytzModule)),
            "re" => Some(Value::from_object(ReModule)),
            _ => None,
        }
    }
}

#[derive(Debug)]
struct DatetimeModule;

impl Object for DatetimeModule {
    fn get_value(self: &Arc<Self>, key: &Value) -> Option<Value> {
        match key.as_str()? {
            "date" => Some(Value::from_object(PyDateClass)),
            "datetime" => Some(Value::from_object(PyDateTimeClass)),
            "timedelta" => Some(Value::from_object(PyTimeDeltaClass)),
            _ => None,
        }
    }

    fn call_method(self: &Arc<Self>, _state: &mut State, name: &str, args: &[Value]) -> Result<Value, Error> {
        match name {
            "timedelta" => build_timedelta(args),
            "date" => build_date(args),
            "datetime" => build_datetime(args),
            _ => Err(Error::new(ErrorKind::UnknownMethod, format!("datetime has no `{name}`"))),
        }
    }
}

#[derive(Debug)]
struct PyDateClass;
impl Object for PyDateClass {
    fn call(self: &Arc<Self>, _state: &mut State, args: &[Value]) -> Result<Value, Error> {
        build_date(args)
    }
    fn call_method(self: &Arc<Self>, _state: &mut State, name: &str, args: &[Value]) -> Result<Value, Error> {
        match name {
            "today" => Ok(Value::from_object(PyDate(Utc::now().date_naive()))),
            "fromisoformat" => {
                let s = args.first().and_then(|v| v.as_str()).unwrap_or("");
                let d = NaiveDate::parse_from_str(s, "%Y-%m-%d")
                    .map_err(|e| Error::new(ErrorKind::InvalidOperation, e.to_string()))?;
                Ok(Value::from_object(PyDate(d)))
            }
            _ => Err(Error::new(ErrorKind::UnknownMethod, format!("date has no `{name}`"))),
        }
    }
}

#[derive(Debug)]
struct PyDateTimeClass;
impl Object for PyDateTimeClass {
    fn call(self: &Arc<Self>, _state: &mut State, args: &[Value]) -> Result<Value, Error> {
        build_datetime(args)
    }
    fn call_method(self: &Arc<Self>, _state: &mut State, name: &str, args: &[Value]) -> Result<Value, Error> {
        match name {
            "now" | "utcnow" => Ok(Value::from_object(PyDateTime(Utc::now().naive_utc()))),
            "strptime" => {
                let s = args.first().and_then(|v| v.as_str()).unwrap_or("");
                let fmt = args.get(1).and_then(|v| v.as_str()).unwrap_or("%Y-%m-%d");
                let dt = NaiveDateTime::parse_from_str(s, fmt)
                    .or_else(|_| NaiveDate::parse_from_str(s, fmt).map(|d| d.and_hms_opt(0, 0, 0).unwrap()))
                    .map_err(|e| Error::new(ErrorKind::InvalidOperation, e.to_string()))?;
                Ok(Value::from_object(PyDateTime(dt)))
            }
            "fromisoformat" => {
                let s = args.first().and_then(|v| v.as_str()).unwrap_or("");
                let dt = NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S")
                    .or_else(|_| NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S"))
                    .or_else(|_| NaiveDate::parse_from_str(s, "%Y-%m-%d").map(|d| d.and_hms_opt(0, 0, 0).unwrap()))
                    .map_err(|e| Error::new(ErrorKind::InvalidOperation, e.to_string()))?;
                Ok(Value::from_object(PyDateTime(dt)))
            }
            _ => Err(Error::new(ErrorKind::UnknownMethod, format!("datetime has no `{name}`"))),
        }
    }
}

#[derive(Debug)]
struct PyTimeDeltaClass;
impl Object for PyTimeDeltaClass {
    fn call(self: &Arc<Self>, _state: &mut State, args: &[Value]) -> Result<Value, Error> {
        build_timedelta(args)
    }
}

fn build_date(args: &[Value]) -> Result<Value, Error> {
    let y = args.first().and_then(|v| v.as_i64()).unwrap_or(2025) as i32;
    let m = args.get(1).and_then(|v| v.as_i64()).unwrap_or(1) as u32;
    let d = args.get(2).and_then(|v| v.as_i64()).unwrap_or(1) as u32;
    let nd = NaiveDate::from_ymd_opt(y, m, d).ok_or_else(|| Error::new(ErrorKind::InvalidOperation, "invalid date"))?;
    Ok(Value::from_object(PyDate(nd)))
}

fn build_datetime(args: &[Value]) -> Result<Value, Error> {
    let y = args.first().and_then(|v| v.as_i64()).unwrap_or(2025) as i32;
    let m = args.get(1).and_then(|v| v.as_i64()).unwrap_or(1) as u32;
    let d = args.get(2).and_then(|v| v.as_i64()).unwrap_or(1) as u32;
    let hh = args.get(3).and_then(|v| v.as_i64()).unwrap_or(0) as u32;
    let mm = args.get(4).and_then(|v| v.as_i64()).unwrap_or(0) as u32;
    let ss = args.get(5).and_then(|v| v.as_i64()).unwrap_or(0) as u32;
    let nd = NaiveDate::from_ymd_opt(y, m, d)
        .and_then(|dt| dt.and_hms_opt(hh, mm, ss))
        .ok_or_else(|| Error::new(ErrorKind::InvalidOperation, "invalid datetime"))?;
    Ok(Value::from_object(PyDateTime(nd)))
}

fn build_timedelta(args: &[Value]) -> Result<Value, Error> {
    let (pos, kw) = split_pos_kw(args);
    let days = kw.get("days").or_else(|| pos.first()).and_then(|v| v.as_i64()).unwrap_or(0);
    let seconds = kw.get("seconds").or_else(|| pos.get(1)).and_then(|v| v.as_i64()).unwrap_or(0);
    let hours = kw.get("hours").and_then(|v| v.as_i64()).unwrap_or(0);
    let minutes = kw.get("minutes").and_then(|v| v.as_i64()).unwrap_or(0);
    let weeks = kw.get("weeks").and_then(|v| v.as_i64()).unwrap_or(0);
    let dur = ChronoDuration::weeks(weeks)
        + ChronoDuration::days(days)
        + ChronoDuration::hours(hours)
        + ChronoDuration::minutes(minutes)
        + ChronoDuration::seconds(seconds);
    Ok(Value::from_object(PyTimeDelta(dur)))
}

#[derive(Clone, Debug)]
struct PyDate(NaiveDate);
impl fmt::Display for PyDate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0.format("%Y-%m-%d"))
    }
}
impl Object for PyDate {
    fn repr(self: &Arc<Self>) -> ObjectRepr {
        ObjectRepr::Plain
    }
    fn render(self: &Arc<Self>, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0.format("%Y-%m-%d"))
    }
    fn get_value(self: &Arc<Self>, key: &Value) -> Option<Value> {
        match key.as_str()? {
            "year" => Some(Value::from(self.0.year() as i64)),
            "month" => Some(Value::from(self.0.month() as i64)),
            "day" => Some(Value::from(self.0.day() as i64)),
            _ => None,
        }
    }
    fn call_method(self: &Arc<Self>, _state: &mut State, name: &str, args: &[Value]) -> Result<Value, Error> {
        match name {
            "strftime" => {
                let fmt = args.first().and_then(|v| v.as_str()).unwrap_or("%Y-%m-%d");
                Ok(Value::from(self.0.format(fmt).to_string()))
            }
            "isoformat" => Ok(Value::from(self.0.format("%Y-%m-%d").to_string())),
            "replace" => {
                let (_, kw) = split_pos_kw(args);
                let y = kw.get("year").and_then(|v| v.as_i64()).map(|n| n as i32).unwrap_or(self.0.year());
                let m = kw.get("month").and_then(|v| v.as_i64()).map(|n| n as u32).unwrap_or(self.0.month());
                let d = kw.get("day").and_then(|v| v.as_i64()).map(|n| n as u32).unwrap_or(self.0.day());
                let nd = NaiveDate::from_ymd_opt(y, m, d).ok_or_else(|| Error::new(ErrorKind::InvalidOperation, "invalid date"))?;
                Ok(Value::from_object(PyDate(nd)))
            }
            _ => Err(Error::new(ErrorKind::UnknownMethod, format!("date has no `{name}`"))),
        }
    }
}

#[derive(Clone, Debug)]
struct PyDateTime(NaiveDateTime);
impl fmt::Display for PyDateTime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0.format("%Y-%m-%d %H:%M:%S"))
    }
}
impl Object for PyDateTime {
    fn repr(self: &Arc<Self>) -> ObjectRepr {
        ObjectRepr::Plain
    }
    fn render(self: &Arc<Self>, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0.format("%Y-%m-%d %H:%M:%S"))
    }
    fn get_value(self: &Arc<Self>, key: &Value) -> Option<Value> {
        match key.as_str()? {
            "year" => Some(Value::from(self.0.year() as i64)),
            "month" => Some(Value::from(self.0.month() as i64)),
            "day" => Some(Value::from(self.0.day() as i64)),
            "hour" => Some(Value::from(self.0.hour() as i64)),
            "minute" => Some(Value::from(self.0.minute() as i64)),
            "second" => Some(Value::from(self.0.second() as i64)),
            _ => None,
        }
    }
    fn call_method(self: &Arc<Self>, _state: &mut State, name: &str, args: &[Value]) -> Result<Value, Error> {
        match name {
            "strftime" => {
                let fmt = args.first().and_then(|v| v.as_str()).unwrap_or("%Y-%m-%d %H:%M:%S");
                Ok(Value::from(self.0.format(fmt).to_string()))
            }
            "isoformat" => Ok(Value::from(self.0.format("%Y-%m-%dT%H:%M:%S").to_string())),
            "date" => Ok(Value::from_object(PyDate(self.0.date()))),
            "astimezone" => Ok(Value::from_object(self.as_ref().clone())),
            _ => Err(Error::new(ErrorKind::UnknownMethod, format!("datetime has no `{name}`"))),
        }
    }
}

#[derive(Clone, Debug)]
struct PyTimeDelta(ChronoDuration);
impl fmt::Display for PyTimeDelta {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} days, {} seconds", self.0.num_days(), self.0.num_seconds() % 86400)
    }
}
impl Object for PyTimeDelta {
    fn repr(self: &Arc<Self>) -> ObjectRepr {
        ObjectRepr::Plain
    }
    fn render(self: &Arc<Self>, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} days, {} seconds", self.0.num_days(), self.0.num_seconds() % 86400)
    }
    fn get_value(self: &Arc<Self>, key: &Value) -> Option<Value> {
        match key.as_str()? {
            "days" => Some(Value::from(self.0.num_days())),
            "seconds" => Some(Value::from(self.0.num_seconds() % 86400)),
            _ => None,
        }
    }
    fn call_method(self: &Arc<Self>, _state: &mut State, name: &str, _args: &[Value]) -> Result<Value, Error> {
        if name == "total_seconds" {
            Ok(Value::from(self.0.num_seconds() as f64))
        } else {
            Err(Error::new(ErrorKind::UnknownMethod, format!("timedelta has no `{name}`")))
        }
    }
}

#[derive(Debug)]
struct PytzModule;
impl Object for PytzModule {
    fn get_value(self: &Arc<Self>, key: &Value) -> Option<Value> {
        (key.as_str() == Some("UTC")).then(|| Value::from("UTC"))
    }
    fn call_method(self: &Arc<Self>, _state: &mut State, name: &str, args: &[Value]) -> Result<Value, Error> {
        if name == "timezone" {
            Ok(args.first().cloned().unwrap_or_else(|| Value::from("UTC")))
        } else {
            Err(Error::new(ErrorKind::UnknownMethod, format!("pytz has no `{name}`")))
        }
    }
}

#[derive(Debug)]
struct ReModule;
impl Object for ReModule {
    fn call_method(self: &Arc<Self>, _state: &mut State, name: &str, args: &[Value]) -> Result<Value, Error> {
        let pat = args.first().and_then(|v| v.as_str()).unwrap_or("");
        match name {
            "sub" => {
                let repl = args.get(1).and_then(|v| v.as_str()).unwrap_or("");
                let s = args.get(2).and_then(|v| v.as_str()).unwrap_or("");
                Ok(Value::from(s.replace(pat, repl)))
            }
            "search" | "match" => {
                let s = args.get(1).and_then(|v| v.as_str()).unwrap_or("");
                let hit = if name == "match" { s.starts_with(pat) } else { s.contains(pat) };
                Ok(Value::from(hit))
            }
            _ => Err(Error::new(ErrorKind::UnknownMethod, format!("re has no `{name}`"))),
        }
    }
}

//! dbt project discovery, `profiles.yml` parsing with `env_var()` & YAML merge
//! keys, `mtime`-cached model/source/macro indexing, and lightweight
//! `{{ config(...) }}` header peeking for single-file isolation.

use super::ModelConfig;
use anyhow::{Context, Result};
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

/// Sentinel embedded when an `env_var('KEY')` without default is unset during YAML
/// parsing, so an unset prod secret in `profiles.yml` never breaks a dev target.
pub const MISSING_ENV_PREFIX: &str = "__BQX_MISSING_ENV_VAR__:";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TargetProfile {
    pub name: String,
    pub target_type: String,
    pub project: String,
    pub dataset: String,
    pub location: Option<String>,
    pub threads: u32,
}

#[derive(Clone, Debug)]
pub struct ModelIndexEntry {
    pub package: Option<String>,
    pub path: PathBuf,
    pub rel_path: PathBuf,
    pub versions: BTreeMap<String, PathBuf>,
    pub latest_version: Option<String>,
    pub is_seed: bool,
}

#[derive(Clone, Debug, Default)]
pub struct SourceEntry {
    pub source_name: String,
    pub table_name: String,
    pub database: Option<String>,
    pub schema: Option<String>,
    pub identifier: Option<String>,
    pub quote_database: Option<bool>,
    pub quote_schema: Option<bool>,
    pub quote_identifier: Option<bool>,
}

#[derive(Clone, Debug)]
pub struct MacroEntry {
    pub name: String,
    pub package: Option<String>,
    pub file: PathBuf,
    pub params: Vec<MacroParam>,
    pub body: String,
    /// 1-based line number of the first line of `body` in `file`.
    pub body_line: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MacroParam {
    pub name: String,
    pub default_expr: Option<String>,
    pub is_varargs: bool,
    pub is_kwargs: bool,
}

#[derive(Clone, Debug)]
pub struct DbtProject {
    pub name: String,
    pub profile_name: String,
    pub model_paths: Vec<PathBuf>,
    pub seed_paths: Vec<PathBuf>,
    pub snapshot_paths: Vec<PathBuf>,
    pub vars: serde_json::Map<String, serde_json::Value>,
    /// Lower-precedence default `vars:` collected from installed `dbt_packages/*/dbt_project.yml`.
    pub package_vars: serde_json::Map<String, serde_json::Value>,
    /// Custom `dispatch:` search orders from root `dbt_project.yml` (`macro_namespace -> [pkg1, pkg2, ...]`).
    pub dispatch_order: HashMap<String, Vec<String>>,
    /// Package names declared in `packages.yml` / `dependencies.yml`.
    pub declared_packages: Vec<String>,
    /// Package names actually installed on disk in `dbt_packages/`.
    pub installed_packages: HashSet<String>,
    pub model_configs: serde_json::Value,
    pub seed_configs: serde_json::Value,
    pub targets: BTreeMap<String, TargetProfile>,
    pub default_target: String,
    /// Indexed by `(package_name, model_name)` AND `(None, model_name)` for unqualified lookup.
    pub models: HashMap<(Option<String>, String), ModelIndexEntry>,
    /// Indexed by `(source_name, table_name)`.
    pub sources: HashMap<(String, String), SourceEntry>,
    /// Model configs declared in `schema.yml` (`models[].config`), keyed by model name.
    pub schema_configs: HashMap<String, ModelConfig>,
    /// All macros discovered in `macro-paths` and `dbt_packages/*/macros`.
    pub macros: Vec<MacroEntry>,
    /// Lightweight `mtime` fingerprint of tracked project files for cache invalidation.
    fingerprint: u64,
}

type ProjectCacheKey = (PathBuf, Option<PathBuf>);
type ProjectCacheMap = HashMap<ProjectCacheKey, Arc<DbtProject>>;
static PROJECT_CACHE: OnceLock<Mutex<ProjectCacheMap>> = OnceLock::new();

/// Walks upward from `file_path` (or `cwd`) looking for `dbt_project.yml`.
pub fn find_project_root(file_path: Option<&Path>, cwd: Option<&Path>) -> Option<PathBuf> {
    let start = match file_path {
        Some(p) => {
            if p.is_dir() {
                p.to_path_buf()
            } else {
                p.parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("."))
            }
        }
        None => cwd.map(Path::to_path_buf).or_else(|| std::env::current_dir().ok())?,
    };
    let mut cur = start.as_path();
    for _ in 0..32 {
        if cur.join("dbt_project.yml").is_file() {
            return Some(cur.to_path_buf());
        }
        cur = cur.parent()?;
    }
    None
}

/// Loads (or returns a `mtime`-validated cached) `DbtProject` for `root`.
pub fn load_project(root: &Path, profiles_dir: Option<&Path>) -> Result<Arc<DbtProject>> {
    let canon_root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let profiles_key = profiles_dir.map(Path::to_path_buf);
    let key = (canon_root.clone(), profiles_key.clone());
    let fp = project_fingerprint(&canon_root, profiles_dir);
    let cache = PROJECT_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock()
        && let Some(cached) = guard.get(&key)
        && cached.fingerprint == fp
    {
        return Ok(cached.clone());
    }
    let built = Arc::new(build_project(&canon_root, profiles_dir, fp)?);
    if let Ok(mut guard) = cache.lock() {
        guard.insert(key, built.clone());
    }
    Ok(built)
}

/// Fast `mtime` + file-count fingerprint across `dbt_project.yml`, `profiles.yml`,
/// YAML schema/source files, and macro files.
fn project_fingerprint(root: &Path, profiles_dir: Option<&Path>) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let hash_file = |p: &Path, h: &mut std::collections::hash_map::DefaultHasher| {
        if let Ok(m) = std::fs::metadata(p) {
            p.hash(h);
            m.len().hash(h);
            if let Ok(t) = m.modified()
                && let Ok(d) = t.duration_since(SystemTime::UNIX_EPOCH)
            {
                d.as_nanos().hash(h);
            }
        }
    };
    hash_file(&root.join("dbt_project.yml"), &mut h);
    if let Some(p) = locate_profiles_yml(root, profiles_dir) {
        hash_file(&p, &mut h);
    }
    for sub in ["models", "macros", "seeds", "snapshots", "dbt_packages"] {
        let dir = root.join(sub);
        if dir.is_dir() {
            hash_dir_meta(&dir, 0, &mut h);
        }
    }
    h.finish()
}

fn hash_dir_meta(dir: &Path, depth: usize, h: &mut std::collections::hash_map::DefaultHasher) {
    use std::hash::Hash;
    if depth > 8 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let p = e.path();
        let name = e.file_name();
        let Some(ns) = name.to_str() else { continue };
        if ns.starts_with('.') || ns == "target" || ns == "logs" || ns == "node_modules" {
            continue;
        }
        if let Ok(ft) = e.file_type() {
            if ft.is_dir() {
                hash_dir_meta(&p, depth + 1, h);
            } else if ft.is_file() && matches!(p.extension().and_then(|x| x.to_str()), Some("sql" | "yml" | "yaml" | "csv")) {
                p.hash(h);
                if let Ok(m) = e.metadata() {
                    m.len().hash(h);
                    if let Ok(t) = m.modified()
                        && let Ok(d) = t.duration_since(SystemTime::UNIX_EPOCH)
                    {
                        d.as_nanos().hash(h);
                    }
                }
            }
        }
    }
}

/// Locates `profiles.yml` following dbt's official precedence:
/// 1. Explicit `profiles_dir` (from `bqx` config)
/// 2. `$DBT_PROFILES_DIR/profiles.yml`
/// 3. `<project_root>/profiles.yml`
/// 4. `~/.dbt/profiles.yml`
pub fn locate_profiles_yml(root: &Path, explicit_dir: Option<&Path>) -> Option<PathBuf> {
    if let Some(d) = explicit_dir {
        let p = expand_tilde(d).join("profiles.yml");
        if p.is_file() {
            return Some(p);
        }
    }
    if let Ok(env_dir) = std::env::var("DBT_PROFILES_DIR")
        && !env_dir.trim().is_empty()
    {
        let p = expand_tilde(Path::new(env_dir.trim())).join("profiles.yml");
        if p.is_file() {
            return Some(p);
        }
    }
    let local = root.join("profiles.yml");
    if local.is_file() {
        return Some(local);
    }
    if let Some(home) = dirs::home_dir() {
        let p = home.join(".dbt").join("profiles.yml");
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

fn expand_tilde(p: &Path) -> PathBuf {
    if let Some(s) = p.to_str()
        && let Some(rest) = s.strip_prefix("~/")
        && let Some(h) = dirs::home_dir()
    {
        return h.join(rest);
    }
    p.to_path_buf()
}

/// Evaluates `{{ env_var('KEY', 'default') }}` and simple `{{ target.* }}`
/// expressions inside YAML text before YAML parsing.
///
/// Missing env vars without a default are replaced by `MISSING_ENV_PREFIX + KEY`
/// so an unset secret in an *unused* profile target never breaks parsing.
pub fn render_yaml_jinja(raw: &str, target_hint: Option<&TargetProfile>) -> String {
    if !raw.contains("{{") {
        return raw.to_string();
    }
    let mut out = String::with_capacity(raw.len());
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if i + 1 < bytes.len()
            && bytes[i] == b'{'
            && bytes[i + 1] == b'{'
            && let Some(rel_end) = raw[i + 2..].find("}}")
        {
            let inner = raw[i + 2..i + 2 + rel_end].trim();
            let inner = inner.trim_start_matches('-').trim_end_matches('-').trim();
            if let Some(val) = eval_yaml_expr(inner, target_hint) {
                out.push_str(&val);
                i = i + 2 + rel_end + 2;
                continue;
            }
        }
        let ch = raw[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn eval_yaml_expr(expr: &str, target: Option<&TargetProfile>) -> Option<String> {
    if let Some(rest) = expr.strip_prefix("env_var(").and_then(|s| s.strip_suffix(')')) {
        let args = split_top_level_args(rest);
        let key = unquote_str(args.first()?.trim())?;
        if let Ok(v) = std::env::var(&key) {
            return Some(v);
        }
        if let Some(def) = args.get(1) {
            return Some(unquote_str(def.trim()).unwrap_or_else(|| def.trim().to_string()));
        }
        return Some(format!("{MISSING_ENV_PREFIX}{key}"));
    }
    if let Some(t) = target {
        match expr {
            "target.name" => return Some(t.name.clone()),
            "target.project" | "target.database" => return Some(t.project.clone()),
            "target.dataset" | "target.schema" => return Some(t.dataset.clone()),
            "target.type" => return Some(t.target_type.clone()),
            _ => {}
        }
    }
    None
}

/// Checks if a resolved string contains an unset `env_var()` sentinel.
pub fn missing_env_var(s: &str) -> Option<&str> {
    let idx = s.find(MISSING_ENV_PREFIX)?;
    let rest = &s[idx + MISSING_ENV_PREFIX.len()..];
    let end = rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).unwrap_or(rest.len());
    Some(&rest[..end])
}

#[derive(Deserialize, Default)]
struct RawDbtProject {
    #[serde(default)]
    name: String,
    #[serde(default)]
    profile: String,
    #[serde(rename = "model-paths", default)]
    model_paths: Vec<String>,
    #[serde(rename = "source-paths", default)]
    source_paths: Vec<String>,
    #[serde(rename = "macro-paths", default)]
    macro_paths: Vec<String>,
    #[serde(rename = "seed-paths", default)]
    seed_paths: Vec<String>,
    #[serde(rename = "snapshot-paths", default)]
    snapshot_paths: Vec<String>,
    #[serde(rename = "packages-install-path", default)]
    packages_install_path: Option<String>,
    #[serde(default)]
    vars: serde_json::Value,
    #[serde(default)]
    dispatch: Vec<RawDispatch>,
    #[serde(default)]
    models: serde_json::Value,
    #[serde(default)]
    seeds: serde_json::Value,
}

#[derive(Deserialize, Default)]
struct RawDispatch {
    #[serde(default)]
    macro_namespace: String,
    #[serde(default)]
    search_order: Vec<String>,
}

fn build_project(root: &Path, profiles_dir: Option<&Path>, fingerprint: u64) -> Result<DbtProject> {
    let proj_file = root.join("dbt_project.yml");
    let raw_proj = std::fs::read_to_string(&proj_file).with_context(|| format!("Failed to read {}", proj_file.display()))?;
    let rendered_proj = render_yaml_jinja(&raw_proj, None);
    let parsed: RawDbtProject = serde_saphyr::from_str(&rendered_proj).with_context(|| format!("Failed to parse {}", proj_file.display()))?;

    let name = if parsed.name.is_empty() {
        root.file_name().and_then(|n| n.to_str()).unwrap_or("dbt_project").to_string()
    } else {
        parsed.name
    };
    let profile_name = if parsed.profile.is_empty() { name.clone() } else { parsed.profile };

    let raw_models = if !parsed.model_paths.is_empty() {
        parsed.model_paths
    } else if !parsed.source_paths.is_empty() {
        parsed.source_paths
    } else {
        vec!["models".into()]
    };
    let model_paths: Vec<PathBuf> = raw_models.into_iter().map(|p| root.join(p)).collect();
    let macro_paths: Vec<PathBuf> = if parsed.macro_paths.is_empty() {
        vec![root.join("macros")]
    } else {
        parsed.macro_paths.into_iter().map(|p| root.join(p)).collect()
    };
    let seed_paths: Vec<PathBuf> = if parsed.seed_paths.is_empty() {
        vec![root.join("seeds")]
    } else {
        parsed.seed_paths.into_iter().map(|p| root.join(p)).collect()
    };
    let snapshot_paths: Vec<PathBuf> = if parsed.snapshot_paths.is_empty() {
        vec![root.join("snapshots")]
    } else {
        parsed.snapshot_paths.into_iter().map(|p| root.join(p)).collect()
    };
    let packages_path = parsed
        .packages_install_path
        .map(|p| root.join(p))
        .unwrap_or_else(|| {
            let p = root.join("dbt_packages");
            if p.is_dir() { p } else { root.join("dbt_modules") }
        });

    // Flatten project-scoped vars (`vars: { my_proj: { k: v } }`) together with top-level vars.
    let mut vars = serde_json::Map::new();
    if let Some(m) = parsed.vars.as_object() {
        for (k, v) in m {
            if k == &name
                && let Some(inner) = v.as_object()
            {
                for (ik, iv) in inner {
                    vars.insert(ik.clone(), iv.clone());
                }
            } else {
                vars.insert(k.clone(), v.clone());
            }
        }
    }

    // Parse `dispatch:` search orders from root `dbt_project.yml`.
    let mut dispatch_order: HashMap<String, Vec<String>> = HashMap::new();
    for d in parsed.dispatch {
        if !d.macro_namespace.is_empty() && !d.search_order.is_empty() {
            dispatch_order.insert(d.macro_namespace, d.search_order);
        }
    }

    // Parse declared package names from `packages.yml` / `dependencies.yml`.
    let declared_packages = parse_declared_packages(root);
    let mut installed_packages: HashSet<String> = HashSet::new();
    let mut package_vars = serde_json::Map::new();

    // Parse profiles.yml (if present).
    let (targets, default_target) = parse_profiles(root, profiles_dir, &profile_name);
    let active_target_hint = targets.get(&default_target).or_else(|| targets.values().next());

    let mut models: HashMap<(Option<String>, String), ModelIndexEntry> = HashMap::new();
    let mut sources: HashMap<(String, String), SourceEntry> = HashMap::new();
    let mut schema_configs: HashMap<String, ModelConfig> = HashMap::new();
    let mut version_meta: HashMap<String, Option<String>> = HashMap::new();
    let mut macros: Vec<MacroEntry> = Vec::new();

    // Index local models, sources, schema configs.
    for mp in &model_paths {
        if mp.is_dir() {
            index_sql_dir(mp, mp, Some(&name), false, &mut models);
            index_yaml_dir(mp, active_target_hint, &mut sources, &mut schema_configs, &mut version_meta);
        }
    }
    // Index seeds & snapshots (so `ref('seed')` and `ref('snap')` work!).
    for sp in &seed_paths {
        if sp.is_dir() {
            index_seed_dir(sp, sp, Some(&name), &mut models);
            index_yaml_dir(sp, active_target_hint, &mut sources, &mut schema_configs, &mut version_meta);
        }
    }
    for snp in &snapshot_paths {
        if snp.is_dir() {
            index_sql_dir(snp, snp, Some(&name), false, &mut models);
        }
    }

    // Index local macros.
    for mp in &macro_paths {
        if mp.is_dir() {
            index_macro_dir(mp, None, &mut macros);
        }
    }

    // Index installed dbt packages (`dbt_packages/<pkg>/`), honoring each package's
    // own `dbt_project.yml` (`name`, `macro-paths`, `model-paths`, and default `vars`).
    if packages_path.is_dir()
        && let Ok(rd) = std::fs::read_dir(&packages_path)
    {
        let mut pkgs: Vec<_> = rd.flatten().collect();
        pkgs.sort_by_key(|e| e.file_name());
        for pkg in pkgs {
            let pkg_root = pkg.path();
            if !pkg_root.is_dir() {
                continue;
            }
            let dir_name = pkg.file_name().to_string_lossy().to_string();
            let pkg_meta = parse_pkg_project(&pkg_root);
            let pkg_name = pkg_meta
                .as_ref()
                .filter(|m| !m.name.is_empty())
                .map(|m| m.name.clone())
                .unwrap_or_else(|| dir_name.clone());
            installed_packages.insert(pkg_name.clone());
            installed_packages.insert(dir_name);

            if let Some(meta) = &pkg_meta
                && let Some(vm) = meta.vars.as_object()
            {
                for (k, v) in vm {
                    if k == &pkg_name
                        && let Some(inner) = v.as_object()
                    {
                        for (ik, iv) in inner {
                            package_vars.entry(ik.clone()).or_insert_with(|| iv.clone());
                        }
                    } else {
                        package_vars.entry(k.clone()).or_insert_with(|| v.clone());
                    }
                }
            }

            let pkg_macro_paths: Vec<PathBuf> = pkg_meta
                .as_ref()
                .filter(|m| !m.macro_paths.is_empty())
                .map(|m| m.macro_paths.iter().map(|p| pkg_root.join(p)).collect())
                .unwrap_or_else(|| vec![pkg_root.join("macros")]);
            for pm in pkg_macro_paths {
                if pm.is_dir() {
                    index_macro_dir(&pm, Some(&pkg_name), &mut macros);
                }
            }

            let pkg_model_paths: Vec<PathBuf> = pkg_meta
                .as_ref()
                .map(|m| {
                    if !m.model_paths.is_empty() {
                        m.model_paths.iter().map(|p| pkg_root.join(p)).collect()
                    } else if !m.source_paths.is_empty() {
                        m.source_paths.iter().map(|p| pkg_root.join(p)).collect()
                    } else {
                        vec![pkg_root.join("models")]
                    }
                })
                .unwrap_or_else(|| vec![pkg_root.join("models")]);
            for pm in pkg_model_paths {
                if pm.is_dir() {
                    index_sql_dir(&pm, &pm, Some(&pkg_name), false, &mut models);
                    index_yaml_dir(&pm, active_target_hint, &mut sources, &mut schema_configs, &mut version_meta);
                }
            }
        }
    }

    // Attach latest_version metadata from schema.yml to indexed versioned models.
    for (mname, latest) in version_meta {
        if let Some(entry) = models.get_mut(&(None, mname.clone()))
            && latest.is_some()
        {
            entry.latest_version = latest.clone();
        }
        if let Some(entry) = models.get_mut(&(Some(name.clone()), mname))
            && latest.is_some()
        {
            entry.latest_version = latest;
        }
    }

    Ok(DbtProject {
        name,
        profile_name,
        model_paths,
        seed_paths,
        snapshot_paths,
        vars,
        package_vars,
        dispatch_order,
        declared_packages,
        installed_packages,
        model_configs: parsed.models,
        seed_configs: parsed.seeds,
        targets,
        default_target,
        models,
        sources,
        schema_configs,
        macros,
        fingerprint,
    })
}

fn parse_pkg_project(pkg_root: &Path) -> Option<RawDbtProject> {
    let raw = std::fs::read_to_string(pkg_root.join("dbt_project.yml")).ok()?;
    let rendered = render_yaml_jinja(&raw, None);
    serde_saphyr::from_str(&rendered).ok()
}

/// Parses package names declared in `packages.yml` or `dependencies.yml` so
/// uninstalled packages produce a clear `"run dbt deps"` diagnostic.
fn parse_declared_packages(root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    for fname in ["packages.yml", "dependencies.yml"] {
        let p = root.join(fname);
        let Ok(raw) = std::fs::read_to_string(&p) else { continue };
        let rendered = render_yaml_jinja(&raw, None);
        let Ok(val) = serde_saphyr::from_str::<serde_json::Value>(&rendered) else { continue };
        let Some(arr) = val.get("packages").and_then(|v| v.as_array()) else { continue };
        for item in arr {
            let name = item
                .get("package")
                .and_then(|v| v.as_str())
                .map(|s| s.rsplit('/').next().unwrap_or(s).to_string())
                .or_else(|| {
                    item.get("git").and_then(|v| v.as_str()).map(|s| {
                        let tail = s.trim_end_matches('/').rsplit('/').next().unwrap_or(s);
                        tail.strip_suffix(".git").unwrap_or(tail).replace('-', "_")
                    })
                })
                .or_else(|| {
                    item.get("local").and_then(|v| v.as_str()).map(|s| {
                        let tail = s.trim_end_matches('/').rsplit('/').next().unwrap_or(s);
                        tail.replace('-', "_")
                    })
                });
            if let Some(n) = name
                && !n.is_empty()
                && !out.contains(&n)
            {
                out.push(n);
            }
        }
    }
    out
}

fn parse_profiles(root: &Path, profiles_dir: Option<&Path>, profile_name: &str) -> (BTreeMap<String, TargetProfile>, String) {
    let Some(path) = locate_profiles_yml(root, profiles_dir) else {
        return (BTreeMap::new(), "dev".into());
    };
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return (BTreeMap::new(), "dev".into());
    };
    let rendered = render_yaml_jinja(&raw, None);
    let Ok(val) = serde_saphyr::from_str::<serde_json::Value>(&rendered) else {
        return (BTreeMap::new(), "dev".into());
    };
    let Some(root_map) = val.as_object() else {
        return (BTreeMap::new(), "dev".into());
    };
    let prof = root_map
        .get(profile_name)
        .or_else(|| root_map.iter().find(|(k, v)| !k.starts_with("config") && v.get("outputs").is_some()).map(|(_, v)| v));
    let Some(prof_obj) = prof.and_then(|v| v.as_object()) else {
        return (BTreeMap::new(), "dev".into());
    };
    let default_target = prof_obj
        .get("target")
        .and_then(|v| v.as_str())
        .unwrap_or("dev")
        .to_string();
    let mut targets = BTreeMap::new();
    if let Some(outputs) = prof_obj.get("outputs").and_then(|v| v.as_object()) {
        for (tname, tval) in outputs {
            let Some(tobj) = tval.as_object() else { continue };
            let project = tobj
                .get("project")
                .or_else(|| tobj.get("database"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let dataset = tobj
                .get("dataset")
                .or_else(|| tobj.get("schema"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let target_type = tobj.get("type").and_then(|v| v.as_str()).unwrap_or("bigquery").to_string();
            let location = tobj.get("location").and_then(|v| v.as_str()).map(String::from);
            let threads = tobj.get("threads").and_then(|v| v.as_u64()).unwrap_or(4) as u32;
            targets.insert(
                tname.clone(),
                TargetProfile { name: tname.clone(), target_type, project, dataset, location, threads },
            );
        }
    }
    (targets, default_target)
}

fn index_sql_dir(
    base: &Path,
    dir: &Path,
    pkg: Option<&str>,
    is_seed: bool,
    models: &mut HashMap<(Option<String>, String), ModelIndexEntry>,
) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let p = e.path();
        if p.is_dir() {
            index_sql_dir(base, &p, pkg, is_seed, models);
        } else if p.extension().and_then(|x| x.to_str()) == Some("sql") {
            let Some(stem) = p.file_stem().and_then(|s| s.to_str()) else { continue };
            let rel_path = p.strip_prefix(base).unwrap_or(&p).to_path_buf();
            // Detect versioned model files like `orders_v2.sql`.
            if let Some((base_name, ver)) = split_version_suffix(stem) {
                for key_pkg in [None, pkg.map(String::from)] {
                    let entry = models.entry((key_pkg.clone(), base_name.to_string())).or_insert_with(|| ModelIndexEntry {
                        package: pkg.map(String::from),
                        path: p.clone(),
                        rel_path: rel_path.clone(),
                        versions: BTreeMap::new(),
                        latest_version: None,
                        is_seed,
                    });
                    entry.versions.insert(ver.to_string(), p.clone());
                    // Default latest version to highest numeric version unless schema.yml overrides it.
                    let pick_latest = entry
                        .versions
                        .keys()
                        .max_by_key(|k| k.parse::<u64>().unwrap_or(0))
                        .cloned();
                    if let Some(lv) = pick_latest {
                        if let Some(lp) = entry.versions.get(&lv).cloned() {
                            entry.path = lp;
                        }
                        entry.latest_version = Some(lv);
                    }
                }
            }
            // Always register exact stem too (so `ref('orders_v2')` works if referenced literally).
            let entry = ModelIndexEntry {
                package: pkg.map(String::from),
                path: p.clone(),
                rel_path,
                versions: BTreeMap::new(),
                latest_version: None,
                is_seed,
            };
            if let Some(pkg_name) = pkg {
                models.insert((Some(pkg_name.to_string()), stem.to_string()), entry.clone());
            }
            // Local project models take precedence over package models for unqualified `ref()`.
            models.entry((None, stem.to_string())).or_insert(entry);
        }
    }
}

fn index_seed_dir(base: &Path, dir: &Path, pkg: Option<&str>, models: &mut HashMap<(Option<String>, String), ModelIndexEntry>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            index_seed_dir(base, &p, pkg, models);
        } else if p.extension().and_then(|x| x.to_str()) == Some("csv") {
            let Some(stem) = p.file_stem().and_then(|s| s.to_str()) else { continue };
            let rel_path = p.strip_prefix(base).unwrap_or(&p).to_path_buf();
            let entry = ModelIndexEntry {
                package: pkg.map(String::from),
                path: p.clone(),
                rel_path,
                versions: BTreeMap::new(),
                latest_version: None,
                is_seed: true,
            };
            if let Some(pkg_name) = pkg {
                models.insert((Some(pkg_name.to_string()), stem.to_string()), entry.clone());
            }
            models.entry((None, stem.to_string())).or_insert(entry);
        }
    }
}

fn split_version_suffix(stem: &str) -> Option<(&str, &str)> {
    let idx = stem.rfind("_v")?;
    let base = &stem[..idx];
    let ver = &stem[idx + 2..];
    (!base.is_empty() && !ver.is_empty() && ver.bytes().all(|b| b.is_ascii_digit())).then_some((base, ver))
}

fn index_yaml_dir(
    dir: &Path,
    target_hint: Option<&TargetProfile>,
    sources: &mut HashMap<(String, String), SourceEntry>,
    schema_configs: &mut HashMap<String, ModelConfig>,
    version_meta: &mut HashMap<String, Option<String>>,
) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let p = e.path();
        if p.is_dir() {
            index_yaml_dir(&p, target_hint, sources, schema_configs, version_meta);
        } else if matches!(p.extension().and_then(|x| x.to_str()), Some("yml" | "yaml")) {
            let Ok(raw) = std::fs::read_to_string(&p) else { continue };
            // Skip unrelated YAML files quickly.
            if !raw.contains("sources:") && !raw.contains("models:") {
                continue;
            }
            let rendered = render_yaml_jinja(&raw, target_hint);
            // Ignore malformed YAML files elsewhere in the repo (single-file isolation).
            let Ok(val) = serde_saphyr::from_str::<serde_json::Value>(&rendered) else { continue };
            if let Some(srcs) = val.get("sources").and_then(|v| v.as_array()) {
                for src in srcs {
                    let Some(sname) = src.get("name").and_then(|v| v.as_str()) else { continue };
                    let sdb = src.get("database").and_then(|v| v.as_str()).map(String::from);
                    let sschema = src.get("schema").and_then(|v| v.as_str()).map(String::from);
                    let squote = src.get("quoting").and_then(|v| v.as_object());
                    let q_db = squote.and_then(|q| q.get("database")).and_then(|v| v.as_bool());
                    let q_sc = squote.and_then(|q| q.get("schema")).and_then(|v| v.as_bool());
                    let q_id = squote.and_then(|q| q.get("identifier")).and_then(|v| v.as_bool());
                    if let Some(tables) = src.get("tables").and_then(|v| v.as_array()) {
                        for tbl in tables {
                            let Some(tname) = tbl.get("name").and_then(|v| v.as_str()) else { continue };
                            let tquote = tbl.get("quoting").and_then(|v| v.as_object());
                            sources.insert(
                                (sname.to_string(), tname.to_string()),
                                SourceEntry {
                                    source_name: sname.to_string(),
                                    table_name: tname.to_string(),
                                    database: sdb.clone(),
                                    schema: sschema.clone(),
                                    identifier: tbl.get("identifier").and_then(|v| v.as_str()).map(String::from),
                                    quote_database: tquote.and_then(|q| q.get("database")).and_then(|v| v.as_bool()).or(q_db),
                                    quote_schema: tquote.and_then(|q| q.get("schema")).and_then(|v| v.as_bool()).or(q_sc),
                                    quote_identifier: tquote.and_then(|q| q.get("identifier")).and_then(|v| v.as_bool()).or(q_id),
                                },
                            );
                        }
                    }
                }
            }
            if let Some(mods) = val.get("models").and_then(|v| v.as_array()) {
                for m in mods {
                    let Some(mname) = m.get("name").and_then(|v| v.as_str()) else { continue };
                    if let Some(cfg) = m.get("config").and_then(|v| v.as_object()) {
                        let mc = config_from_json_map(cfg);
                        schema_configs.entry(mname.to_string()).or_default().merge_from(&mc);
                    }
                    if let Some(lv) = m.get("latest_version") {
                        let lv_s = lv.as_str().map(String::from).or_else(|| lv.as_u64().map(|n| n.to_string()));
                        version_meta.insert(mname.to_string(), lv_s);
                    }
                }
            }
        }
    }
}

fn index_macro_dir(dir: &Path, pkg: Option<&str>, out: &mut Vec<MacroEntry>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let p = e.path();
        if p.is_dir() {
            index_macro_dir(&p, pkg, out);
        } else if p.extension().and_then(|x| x.to_str()) == Some("sql")
            && let Ok(raw) = std::fs::read_to_string(&p)
        {
            extract_macros(&raw, &p, pkg, out);
        }
    }
}

/// Scans a macro `.sql` file for `{% macro name(params) %}...{% endmacro %}` blocks.
pub fn extract_macros(raw: &str, file: &Path, pkg: Option<&str>, out: &mut Vec<MacroEntry>) {
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i + 1 < bytes.len() {
        // Skip Jinja comments `{# ... #}` so commented-out macros are ignored.
        if bytes[i] == b'{' && bytes[i + 1] == b'#' {
            i = raw[i + 2..].find("#}").map_or(bytes.len(), |n| i + 2 + n + 2);
            continue;
        }
        if bytes[i] == b'{' && bytes[i + 1] == b'%' {
            let Some(rel_end) = raw[i + 2..].find("%}") else { break };
            let tag_end = i + 2 + rel_end + 2;
            let inner = raw[i + 2..i + 2 + rel_end].trim();
            let inner = inner.trim_start_matches('-').trim_end_matches('-').trim();
            if let Some(after_kw) = inner.strip_prefix("macro").filter(|r| r.starts_with(char::is_whitespace)) {
                let sig = after_kw.trim();
                if let Some((name, rest)) = sig.split_once('(') {
                    let name = name.trim();
                    let params_str = rest.rsplit_once(')').map_or(rest, |x| x.0);
                    let body_start = tag_end;
                    let body_line = raw[..body_start].bytes().filter(|&b| b == b'\n').count() + 1;
                    // Find matching `{% endmacro %}` (respecting nested macro/raw/comments).
                    if let Some((body_end, next_pos)) = find_endmacro(raw, body_start) {
                        out.push(MacroEntry {
                            name: name.to_string(),
                            package: pkg.map(String::from),
                            file: file.to_path_buf(),
                            params: parse_macro_params(params_str),
                            body: raw[body_start..body_end].to_string(),
                            body_line,
                        });
                        i = next_pos;
                        continue;
                    }
                }
            }
            i = tag_end;
            continue;
        }
        i += 1;
    }
}

fn find_endmacro(raw: &str, start: usize) -> Option<(usize, usize)> {
    let bytes = raw.as_bytes();
    let mut i = start;
    let mut depth = 1usize;
    while i + 1 < bytes.len() {
        if bytes[i] == b'{' && bytes[i + 1] == b'#' {
            i = raw[i + 2..].find("#}").map_or(bytes.len(), |n| i + 2 + n + 2);
            continue;
        }
        if bytes[i] == b'{' && bytes[i + 1] == b'%' {
            let rel_end = raw[i + 2..].find("%}")?;
            let tag_end = i + 2 + rel_end + 2;
            let inner = raw[i + 2..i + 2 + rel_end].trim();
            let inner = inner.trim_start_matches('-').trim_end_matches('-').trim();
            if inner.starts_with("macro") && inner[5..].starts_with(char::is_whitespace) {
                depth += 1;
            } else if inner == "endmacro" {
                depth -= 1;
                if depth == 0 {
                    return Some((i, tag_end));
                }
            }
            i = tag_end;
            continue;
        }
        i += 1;
    }
    None
}

fn parse_macro_params(s: &str) -> Vec<MacroParam> {
    let mut out = Vec::new();
    for part in split_top_level_args(s) {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        if let Some(rest) = p.strip_prefix("**") {
            out.push(MacroParam { name: rest.trim().into(), default_expr: None, is_varargs: false, is_kwargs: true });
        } else if let Some(rest) = p.strip_prefix('*') {
            out.push(MacroParam { name: rest.trim().into(), default_expr: None, is_varargs: true, is_kwargs: false });
        } else if let Some((n, def)) = p.split_once('=') {
            out.push(MacroParam { name: n.trim().into(), default_expr: Some(def.trim().into()), is_varargs: false, is_kwargs: false });
        } else {
            out.push(MacroParam { name: p.into(), default_expr: None, is_varargs: false, is_kwargs: false });
        }
    }
    out
}

impl DbtProject {
    /// Resolves folder-level model config from `dbt_project.yml` `models:` tree,
    /// walking from least-specific to most-specific path component.
    pub fn folder_model_config(&self, rel_path: &Path, pkg: Option<&str>, is_seed: bool) -> ModelConfig {
        let mut cfg = ModelConfig::default();
        let tree = if is_seed { &self.seed_configs } else { &self.model_configs };
        let Some(root_obj) = tree.as_object() else { return cfg };
        let pkg_key = pkg.unwrap_or(&self.name);
        // Apply top-level config directly under `models:` if any.
        cfg.merge_from(&config_from_json_map(root_obj));
        // Walk into `models.<pkg_name>` if present, else stay at `models:`.
        let mut cur = root_obj.get(pkg_key).and_then(|v| v.as_object()).unwrap_or(root_obj);
        cfg.merge_from(&config_from_json_map(cur));
        let comps: Vec<String> = rel_path
            .components()
            .filter_map(|c| c.as_os_str().to_str())
            .map(|s| s.strip_suffix(".sql").or_else(|| s.strip_suffix(".csv")).unwrap_or(s).to_string())
            .collect();
        for comp in comps {
            if let Some(next) = cur.get(&comp).and_then(|v| v.as_object()) {
                cfg.merge_from(&config_from_json_map(next));
                cur = next;
            } else {
                break;
            }
        }
        cfg
    }

    /// Resolves full effective config for a model file (folder config < `schema.yml` < `{{ config(...) }}`).
    pub fn resolve_model_config(&self, model_name: &str, path: &Path, rel_path: &Path, pkg: Option<&str>, is_seed: bool) -> ModelConfig {
        let mut cfg = self.folder_model_config(rel_path, pkg, is_seed);
        if let Some(sc) = self.schema_configs.get(model_name) {
            cfg.merge_from(sc);
        }
        if !is_seed
            && let Ok(src) = std::fs::read_to_string(path)
        {
            cfg.merge_from(&peek_model_config(&src));
        }
        cfg
    }

    /// Looks up a model entry by optional package, name, and optional version (`v=2`).
    pub fn find_model(&self, pkg: Option<&str>, name: &str, version: Option<&str>) -> Option<(&ModelIndexEntry, PathBuf)> {
        let key = (pkg.map(String::from), name.to_string());
        let entry = self.models.get(&key).or_else(|| pkg.and_then(|_| self.models.get(&(None, name.to_string()))))?;
        let path = if let Some(v) = version {
            entry.versions.get(v).cloned()?
        } else if let Some(lv) = &entry.latest_version {
            entry.versions.get(lv).cloned().unwrap_or_else(|| entry.path.clone())
        } else {
            entry.path.clone()
        };
        Some((entry, path))
    }

    /// Computes a model's relative path against `model_paths` / `seed_paths` / `snapshot_paths`.
    pub fn relative_model_path(&self, path: &Path) -> PathBuf {
        let canon = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        for base in self.model_paths.iter().chain(&self.seed_paths).chain(&self.snapshot_paths) {
            let cbase = std::fs::canonicalize(base).unwrap_or_else(|_| base.clone());
            if let Ok(rel) = canon.strip_prefix(&cbase) {
                return rel.to_path_buf();
            }
            if let Ok(rel) = path.strip_prefix(base) {
                return rel.to_path_buf();
            }
        }
        path.file_name().map(PathBuf::from).unwrap_or_default()
    }
}

fn config_from_json_map(map: &serde_json::Map<String, serde_json::Value>) -> ModelConfig {
    let get_str = |k: &str| {
        map.get(&format!("+{k}"))
            .or_else(|| map.get(k))
            .and_then(|v| v.as_str())
            .map(String::from)
    };
    let enabled = map
        .get("+enabled")
        .or_else(|| map.get("enabled"))
        .and_then(|v| v.as_bool());
    let tags = map
        .get("+tags")
        .or_else(|| map.get("tags"))
        .map(|v| match v {
            serde_json::Value::String(s) => vec![s.clone()],
            serde_json::Value::Array(a) => a.iter().filter_map(|x| x.as_str().map(String::from)).collect(),
            _ => vec![],
        })
        .unwrap_or_default();
    ModelConfig {
        materialized: get_str("materialized"),
        schema: get_str("schema"),
        database: get_str("database"),
        alias: get_str("alias"),
        enabled,
        tags,
        unique_key: get_str("unique_key"),
    }
}

/// Lightweight `{{ config(...) }}` header extractor.
///
/// Peeks ONLY the `config(...)` calls in a model `.sql` file without parsing or
/// compiling the SQL body — so broken SQL in a referenced model never blocks `ref()`.
pub fn peek_model_config(src: &str) -> ModelConfig {
    let mut cfg = ModelConfig::default();
    let bytes = src.as_bytes();
    let mut i = 0;
    while i + 1 < bytes.len() {
        if bytes[i] == b'{' && bytes[i + 1] == b'#' {
            i = src[i + 2..].find("#}").map_or(bytes.len(), |n| i + 2 + n + 2);
            continue;
        }
        if bytes[i] == b'{'
            && bytes[i + 1] == b'{'
            && let Some(rel_end) = src[i + 2..].find("}}")
        {
            let inner = src[i + 2..i + 2 + rel_end].trim();
            let inner = inner.trim_start_matches('-').trim_end_matches('-').trim();
            if let Some(args) = inner.strip_prefix("config(").and_then(|s| s.strip_suffix(')')) {
                apply_config_args(args, &mut cfg);
            }
            i = i + 2 + rel_end + 2;
            continue;
        }
        i += 1;
    }
    cfg
}

fn apply_config_args(args: &str, cfg: &mut ModelConfig) {
    for part in split_top_level_args(args) {
        let Some((k, v)) = part.split_once('=') else { continue };
        let key = k.trim();
        let val = v.trim();
        match key {
            "materialized" => {
                if let Some(s) = unquote_str(val) {
                    cfg.materialized = Some(s);
                }
            }
            "schema" => {
                if let Some(s) = unquote_str(val) {
                    cfg.schema = Some(s);
                }
            }
            "database" => {
                if let Some(s) = unquote_str(val) {
                    cfg.database = Some(s);
                }
            }
            "alias" => {
                if let Some(s) = unquote_str(val) {
                    cfg.alias = Some(s);
                }
            }
            "enabled" => {
                if val.eq_ignore_ascii_case("true") {
                    cfg.enabled = Some(true);
                } else if val.eq_ignore_ascii_case("false") {
                    cfg.enabled = Some(false);
                }
            }
            "unique_key" => {
                if let Some(s) = unquote_str(val) {
                    cfg.unique_key = Some(s);
                }
            }
            _ => {}
        }
    }
}

/// Splits comma-separated arguments respecting quotes and nested `(...)`, `[...]`, `{...}`.
pub fn split_top_level_args(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = s.as_bytes();
    let mut depth = 0usize;
    let mut quote: Option<u8> = None;
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
        } else {
            match b {
                b'\'' | b'"' => quote = Some(b),
                b'(' | b'[' | b'{' => depth += 1,
                b')' | b']' | b'}' => depth = depth.saturating_sub(1),
                b',' if depth == 0 => {
                    out.push(&s[start..i]);
                    start = i + 1;
                }
                _ => {}
            }
        }
        i += 1;
    }
    if start < s.len() {
        out.push(&s[start..]);
    }
    out
}

pub fn unquote_str(s: &str) -> Option<String> {
    let s = s.trim();
    if s.len() >= 2 && ((s.starts_with('\'') && s.ends_with('\'')) || (s.starts_with('"') && s.ends_with('"'))) {
        Some(s[1..s.len() - 1].to_string())
    } else {
        None
    }
}

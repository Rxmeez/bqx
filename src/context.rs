//! Git-tracked & user-level semantic context (`.bqx/context.md` + `~/.config/bqx/context.md`).
//! Automatically grounded into AI SQL drafting, AI Dashboard Builder, and `bqx context`.
use crate::config;
use anyhow::Result;
use std::path::{Path, PathBuf};

const MAX_BYTES: usize = 6_000;

pub const STARTER_TEMPLATE: &str = r#"# bqx Team & Project Context

Add canonical tables, business metric definitions, and SQL gotchas here.
`bqx` automatically injects this into AI SQL drafting, AI Mini-Dashboard Builder, and `bqx context`.

## Canonical Tables
- Orders: `my-project.analytics.mart_orders` (partitioned by `created_at` TIMESTAMP)
- Users: `my-project.analytics.dim_users`

## Business Definitions
- **Revenue**: `SUM(net_amount_usd)` where `status = 'Complete'` (exclude `'Cancelled'` and `'Returned'`).
- **Active User**: distinct `user_id` with at least one completed order in the period.

## Gotchas
- Always filter `created_at` using `TIMESTAMP_SUB(CURRENT_TIMESTAMP(), INTERVAL ...)` to avoid full table scans.
- Prefer `mart_*` tables over `raw_*` staging tables.
"#;

#[derive(Clone, Debug, Default)]
pub struct LoadedContext {
    pub sources: Vec<PathBuf>,
    pub text: String,
}

/// Discovers `.bqx/context.md` (walking up from `cwd`) and `~/.config/bqx/context.md`,
/// returning both paths and their combined content (capped at ~6 KB).
pub fn load_from(cwd: &Path, global_dir: &Path) -> LoadedContext {
    let mut paths = vec![];
    // 1. Walk upward from cwd looking for `.bqx/context.md` or `bqx.context.md`.
    let mut cur = Some(cwd);
    while let Some(dir) = cur {
        let a = dir.join(".bqx").join("context.md");
        if a.is_file() {
            paths.push(a);
            break;
        }
        let b = dir.join("bqx.context.md");
        if b.is_file() {
            paths.push(b);
            break;
        }
        cur = dir.parent();
    }
    // 2. Global user context (`~/.config/bqx/context.md`).
    let global = global_dir.join("context.md");
    if global.is_file() && !paths.contains(&global) {
        paths.push(global);
    }

    let mut combined = String::new();
    let mut used = vec![];
    for p in paths {
        let Ok(raw) = std::fs::read_to_string(&p) else { continue };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !combined.is_empty() {
            combined.push_str("\n\n");
        }
        combined.push_str(trimmed);
        used.push(p);
        if combined.len() >= MAX_BYTES {
            break;
        }
    }
    if combined.len() > MAX_BYTES {
        let mut end = MAX_BYTES;
        while !combined.is_char_boundary(end) {
            end -= 1;
        }
        combined.truncate(end);
        combined.push_str("\n…(truncated)");
    }
    LoadedContext { sources: used, text: combined }
}

/// Loads semantic context for the current process working directory and user config dir.
pub fn load() -> LoadedContext {
    let cwd = std::env::current_dir().unwrap_or_default();
    let global_dir = config::config_path().parent().map(Path::to_path_buf).unwrap_or_default();
    load_from(&cwd, &global_dir)
}

/// Returns a prompt-ready block (`""` when no context files exist).
pub fn prompt_block() -> String {
    let ctx = load();
    if ctx.text.is_empty() {
        String::new()
    } else {
        format!("Team & project context:\n{}\n\n", ctx.text)
    }
}

/// Scaffolds `.bqx/context.md` in `dir` (unless it already exists).
pub fn init(dir: &Path) -> Result<PathBuf> {
    let target_dir = dir.join(".bqx");
    std::fs::create_dir_all(&target_dir)?;
    let path = target_dir.join("context.md");
    if !path.exists() {
        std::fs::write(&path, STARTER_TEMPLATE)?;
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovers_repo_and_global_context_and_inits_cleanly() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let nested = repo.join("a").join("b");
        let global = tmp.path().join("global");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::create_dir_all(&global).unwrap();

        let created = init(&repo).unwrap();
        assert!(created.is_file());
        std::fs::write(global.join("context.md"), "Global rule: prefer UTC.").unwrap();

        let loaded = load_from(&nested, &global);
        assert_eq!(loaded.sources.len(), 2);
        assert!(loaded.text.contains("Canonical Tables") && loaded.text.contains("prefer UTC"));
    }
}

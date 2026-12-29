//! Explicit, user-triggered fallback to the external `dbt` CLI (`dbt compile --inline`)
//! for models that rely on `run_query()` or custom Python plugins.
//! Never invoked automatically while typing.

use anyhow::{Context, Result, bail};
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

/// Runs `<dbt_cmd> compile --inline <sql> --output json` inside `project_root`
/// and extracts the compiled SQL string.
pub fn compile_via_dbt_cli(
    dbt_cmd: &str,
    project_root: &Path,
    sql: &str,
    target: Option<&str>,
    profiles_dir: Option<&Path>,
    vars: &BTreeMap<String, serde_json::Value>,
) -> Result<String> {
    let mut parts = split_cmd(dbt_cmd);
    if parts.is_empty() {
        parts.push("dbt".into());
    }
    let bin = parts.remove(0);
    let mut cmd = Command::new(&bin);
    cmd.args(&parts);
    cmd.current_dir(project_root);
    cmd.args(["compile", "--inline", sql, "--output", "json", "--quiet"]);
    if let Some(t) = target.filter(|s| !s.is_empty()) {
        cmd.args(["--target", t]);
    }
    if let Some(pd) = profiles_dir {
        cmd.args(["--profiles-dir", &pd.to_string_lossy()]);
    }
    if !vars.is_empty() {
        let json_vars = serde_json::to_string(vars)?;
        cmd.args(["--vars", &json_vars]);
    }

    let out = cmd
        .output()
        .with_context(|| format!("Could not run `{dbt_cmd}`. Install dbt-bigquery or set `dbt.dbt_cmd` in config.toml"))?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    if !out.status.success() {
        let detail = if !stderr.trim().is_empty() { stderr.trim() } else { stdout.trim() };
        bail!("dbt compile failed: {}", crate::util::one_line(detail, 260));
    }
    // dbt `--output json` emits JSON lines; find the line containing `"compiled_code"` or `"node"`
    for line in stdout.lines().rev() {
        let line = line.trim();
        if !line.starts_with('{') {
            continue;
        }
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(line) {
            if let Some(code) = v.get("compiled_code").and_then(|s| s.as_str()) {
                return Ok(code.to_string());
            }
            if let Some(code) = v.pointer("/data/compiled").and_then(|s| s.as_str()) {
                return Ok(code.to_string());
            }
            if let Some(code) = v.pointer("/data/compiled_code").and_then(|s| s.as_str()) {
                return Ok(code.to_string());
            }
        }
    }
    // Fallback: strip dbt log lines if `--output json` wasn't supported by an older dbt-core.
    let cleaned = stdout
        .lines()
        .filter(|l| !l.trim_start().starts_with(|c: char| c.is_ascii_digit() && l.contains(':')))
        .collect::<Vec<_>>()
        .join("\n");
    if cleaned.trim().is_empty() {
        bail!("dbt compile produced no SQL output");
    }
    Ok(cleaned)
}

fn split_cmd(s: &str) -> Vec<String> {
    s.split_whitespace().map(String::from).collect()
}

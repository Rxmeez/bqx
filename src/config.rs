//! User configuration: `~/.config/bqx/config.toml`. Every field has a default.
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Project used on first launch. Later launches reopen the last one used.
    pub project: Option<String>,
    /// Extra projects to browse even though `projects.list` does not return them.
    pub extra_projects: Vec<String>,
    /// Fixed job location. Leave unset to let BigQuery infer it from the tables.
    pub location: Option<String>,
    /// On-demand price used for every estimate.
    pub usd_per_tib: f64,
    /// Ask before running anything estimated above this many dollars.
    pub confirm_above_usd: f64,
    /// Hard server-side limit (`maximumBytesBilled`) in GB. 0 turns it off.
    pub max_gb_billed: f64,
    /// Rows fetched automatically; scrolling or `L` loads more.
    pub autoload_rows: u64,
    pub theme: String,
    /// Modal editing. New tabs start in insert mode either way.
    pub vim: bool,
    pub mouse: bool,
    /// Where exports are written.
    pub export_dir: String,
    pub ai: Ai,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Ai {
    pub enabled: bool,
    pub url: String,
    /// Fill-in-the-middle model for ghost text. Smaller is better here.
    pub complete_model: String,
    /// Instruct model for "ask" and "fix".
    pub ask_model: String,
    pub debounce_ms: u64,
}

impl Default for Ai {
    fn default() -> Self {
        Self {
            enabled: true,
            url: "http://localhost:11434".into(),
            complete_model: "qwen2.5-coder:1.5b".into(),
            ask_model: "qwen2.5-coder:7b".into(),
            debounce_ms: 220,
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            project: None,
            extra_projects: vec!["bigquery-public-data".into()],
            location: None,
            usd_per_tib: 6.25,
            confirm_above_usd: 0.50,
            max_gb_billed: 0.0,
            autoload_rows: 20_000,
            theme: "midnight".into(),
            vim: true,
            mouse: true,
            export_dir: "~/Downloads".into(),
            ai: Ai::default(),
        }
    }
}

/// `BQX_HOME` keeps config and data together in one directory (used by tests).
fn home(kind: &str, default: Option<PathBuf>) -> PathBuf {
    match std::env::var_os("BQX_HOME") {
        Some(h) => PathBuf::from(h).join(kind),
        None => default.unwrap_or_else(|| ".".into()).join("bqx"),
    }
}

pub fn config_path() -> PathBuf {
    home("config", dirs::home_dir().map(|h| h.join(".config"))).join("config.toml")
}

pub fn data_dir() -> PathBuf {
    home("data", dirs::home_dir().map(|h| h.join(".local/share")))
}

impl Config {
    pub fn load() -> anyhow::Result<Self> {
        match std::fs::read_to_string(config_path()) {
            Ok(s) => toml::from_str(&s).map_err(|e| anyhow::anyhow!("{}: {e}", config_path().display())),
            Err(_) => Ok(Self::default()),
        }
    }

    /// The settings in effect, as the file would hold them.
    pub fn text(&self) -> String {
        toml::to_string_pretty(self).unwrap_or_default()
    }

    pub fn write_default() -> anyhow::Result<PathBuf> {
        let p = config_path();
        if !p.exists() {
            std::fs::create_dir_all(p.parent().unwrap())?;
            std::fs::write(&p, toml::to_string_pretty(&Self::default())?)?;
        }
        Ok(p)
    }
}

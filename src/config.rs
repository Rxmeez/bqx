//! User configuration: `~/.config/bqx/config.toml`. Every field has a default.
//! The file is the only place settings live: the app writes changes into it and
//! follows it when something else does.
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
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
    /// Only SELECT runs automatically; DELETE, TRUNCATE, ALTER, INSERT, and other
    /// non-SELECT operations require explicit approval with the full query.
    pub read_only_guard: bool,
    /// Hard server-side limit (`maximumBytesBilled`) in GB. 0 turns it off.
    pub max_gb_billed: f64,
    /// Rows fetched automatically; scrolling or `L` loads more.
    pub autoload_rows: u64,
    pub theme: String,
    /// Modal editing. New tabs start in insert mode either way.
    pub vim: bool,
    pub mouse: bool,
    /// Short fades that point at what changed.
    pub animations: bool,
    /// Show the first-run walkthrough tutorial (automatically set to false once completed or skipped).
    pub tutorial: bool,
    /// Where exports are written.
    pub export_dir: String,
    /// Folder of `.sql` files searchable in Ctrl+K and suitable for git.
    pub queries_dir: String,
    /// Folder of disposable mini-dashboard `.toml` files.
    pub dashboards_dir: String,
    /// Folder of notes about tables and business terms, one Markdown file for each.
    pub knowledge_dir: String,
    /// Use the BigQuery Storage Read API (Arrow stream) for large exports.
    pub storage_read_api: bool,
    /// Seconds a query has to take to be worth a notification. 0 turns them off.
    pub notify_after_s: u32,
    pub ai: Ai,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Ai {
    /// Nothing talks to a model when this is off.
    pub enabled: bool,
    /// Suggestions while typing.
    pub ghost: bool,
    /// Active AI provider: `"ollama"`, `"claude"`, `"codex"`, `"antigravity"`, `"anthropic"`, or `"openai"`.
    pub provider: String,
    pub url: String,
    /// Environment variable holding a Bearer token for OpenAI-compatible servers.
    pub api_key_env: String,
    /// Fill-in-the-middle model for ghost text. Smaller is better here.
    pub complete_model: String,
    /// Instruct model for "ask" and "fix".
    pub ask_model: String,
    /// Reasoning effort: `"low"`, `"medium"`, `"high"`, or `"max"`.
    pub effort: String,
    pub debounce_ms: u64,
    /// Lets the AI chat run SELECTs and read rows of results. Off never sends any.
    pub read_results: bool,
    /// What its queries may scan for one question before it has to ask, in GB.
    pub budget_gb: f64,
    /// The chat proposes notes about what it learned. Nothing is kept without a yes.
    pub suggest_notes: bool,
}

impl Default for Ai {
    fn default() -> Self {
        Self {
            enabled: true,
            ghost: true,
            provider: "ollama".into(),
            url: "http://localhost:11434".into(),
            api_key_env: String::new(),
            complete_model: "qwen2.5-coder:1.5b".into(),
            ask_model: "qwen2.5-coder:7b".into(),
            effort: "medium".into(),
            debounce_ms: 220,
            read_results: false,
            budget_gb: 1.0,
            suggest_notes: true,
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
            read_only_guard: true,
            max_gb_billed: 0.0,
            autoload_rows: 20_000,
            theme: "auto".into(),
            vim: true,
            mouse: true,
            animations: true,
            tutorial: true,
            export_dir: "~/Downloads".into(),
            queries_dir: "~/.config/bqx/queries".into(),
            dashboards_dir: "~/.config/bqx/dashboards".into(),
            knowledge_dir: "~/.config/bqx/knowledge".into(),
            storage_read_api: true,
            notify_after_s: 10,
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

/// For what may be deleted at any time and does not belong in a backup.
pub fn cache_dir() -> PathBuf {
    home("cache", dirs::cache_dir())
}

/// How a setting is entered.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Bool,
    Choice(&'static [&'static str]),
    /// An amount, with what is written before and after it.
    Number(&'static str, &'static str),
    Count,
    Text,
    Url,
    List,
    /// A model name for the active AI provider.
    Model,
}

pub struct Setting {
    /// Place in the file; `ai.url` is `url` below `[ai]`.
    pub key: &'static str,
    pub name: &'static str,
    pub section: &'static str,
    pub help: &'static str,
    pub kind: Kind,
}

const fn s(key: &'static str, name: &'static str, section: &'static str, kind: Kind, help: &'static str) -> Setting {
    Setting { key, name, section, help, kind }
}

/// Everything the settings dialog offers. `project` is left out: it only
/// matters on the very first start.
pub const SETTINGS: &[Setting] = &[
    s("theme", "Theme", "Appearance & Editor", Kind::Choice(crate::ui::theme::NAMES), "Colours of the whole app"),
    s("vim", "Vim keys", "Appearance & Editor", Kind::Bool, "Modal editing. New tabs start in insert mode either way"),
    s("mouse", "Mouse", "Appearance & Editor", Kind::Bool, "Off leaves the pointer to the terminal, for selecting text"),
    s("animations", "Animations", "Appearance & Editor", Kind::Bool, "Short fades that point at what changed. Off suits slow connections"),
    s("tutorial", "Show walkthrough", "Appearance & Editor", Kind::Bool, "Interactive first-run walkthrough; turns off automatically once finished or skipped"),
    s("confirm_above_usd", "Ask before runs above", "BigQuery & Cost Guard", Kind::Number("$", ""), "Queries estimated to cost more than this need a confirmation"),
    s("read_only_guard", "Read-only SQL guard", "BigQuery & Cost Guard", Kind::Bool, "Only SELECT runs automatically; DELETE, TRUNCATE, ALTER, INSERT and other writes need approval with the full query"),
    s("max_gb_billed", "Hard limit per query", "BigQuery & Cost Guard", Kind::Number("", " GB"), "BigQuery refuses anything that would bill more. 0 means no limit"),
    s("usd_per_tib", "Price per TiB", "BigQuery & Cost Guard", Kind::Number("$", ""), "Used for every estimate. On-demand price of your region"),
    s("location", "Job location", "BigQuery & Cost Guard", Kind::Text, "Such as EU. Empty lets BigQuery take it from the tables"),
    s("extra_projects", "Extra projects", "BigQuery & Cost Guard", Kind::List, "Projects to browse that your account does not list, separated by commas"),
    s("autoload_rows", "Rows loaded at once", "BigQuery & Cost Guard", Kind::Count, "Scrolling or L loads more"),
    s("storage_read_api", "Storage Read API", "BigQuery & Cost Guard", Kind::Bool, "Stream large exports as Arrow batches via BigQuery Storage Read API"),
    s("notify_after_s", "Notify after seconds", "BigQuery & Cost Guard", Kind::Count, "Tells you when a query that took this long ends while you are elsewhere. 0 turns it off"),
    s("export_dir", "Export folder", "Folders & Files", Kind::Text, "Where exports are written"),
    s("queries_dir", "Saved SQL folder", "Folders & Files", Kind::Text, "Folder of .sql files searchable in Ctrl+K (great for a git repo)"),
    s("dashboards_dir", "Dashboards folder", "Folders & Files", Kind::Text, "Folder of mini-dashboard .toml files"),
    s("ai.enabled", "AI enabled", "AI Assistant", Kind::Bool, "Off disables all AI features"),
    s("ai.ghost", "AI ghost text", "AI Assistant", Kind::Bool, "Inline AI completions while typing (Ollama / OpenAI-compatible)"),
    s("ai.provider", "AI provider", "AI Assistant", Kind::Choice(&["ollama", "claude", "codex", "antigravity", "anthropic", "openai"]), "ollama (local), claude/codex/antigravity (CLI), anthropic, or openai"),
    s("ai.url", "AI server address", "AI Assistant", Kind::Url, "Endpoint URL for Ollama or OpenAI-compatible servers"),
    s("ai.api_key_env", "AI API key env var", "AI Assistant", Kind::Text, "Name of the env var holding the Bearer token (e.g. OPENAI_API_KEY)"),
    s("ai.complete_model", "Model for ghost text", "AI Assistant", Kind::Model, "Small and fast is better here"),
    s("ai.ask_model", "Model for drafts", "AI Assistant", Kind::Model, "Writes, fixes and explains queries. Larger is better here"),
    s("ai.effort", "Reasoning effort", "AI Assistant", Kind::Choice(&["low", "medium", "high", "max"]), "Reasoning depth for Claude, Codex, Ollama thinking, and reasoning models"),
    s("ai.debounce_ms", "Pause before ghost text", "AI Assistant", Kind::Count, "Milliseconds without typing before the model is asked"),
    s("ai.read_results", "AI may read results", "AI Data & Knowledge", Kind::Bool, "The chat runs SELECTs and reads rows to check its answers. Off never sends result rows to the AI"),
    s("ai.budget_gb", "AI budget per question", "AI Data & Knowledge", Kind::Number("", " GB"), "What its queries may scan before it asks you. 0 asks before every query that costs money"),
    s("ai.suggest_notes", "AI suggests notes", "AI Data & Knowledge", Kind::Bool, "After an answer it may propose a note about a table or term. Nothing is saved without your yes"),
    s("knowledge_dir", "Knowledge folder", "AI Data & Knowledge", Kind::Text, "Notes about tables and terms for the AI, one .md file each. Existing notes are not moved"),
];

impl Setting {
    /// The entered text as a value of the file; nothing for "the default".
    fn read(&self, s: &str) -> Result<Option<toml_edit::Value>, String> {
        let s = s.trim();
        if s.is_empty() {
            return Ok(None);
        }
        let bare = |a: &str, z: &str| s.trim_start_matches(a).trim_end_matches(z.trim()).trim().replace([',', '_'], "");
        Ok(Some(match self.kind {
            Kind::Bool => s.parse::<bool>().map_err(|_| "true or false")?.into(),
            Kind::Choice(v) => v.iter().find(|x| **x == s).copied().ok_or_else(|| format!("One of: {}", v.join(", ")))?.into(),
            Kind::Number(a, z) => bare(a, z).parse::<f64>().ok().filter(|n| n.is_finite() && *n >= 0.0).ok_or("A number, 0 or more")?.into(),
            Kind::Count => i64::from(bare("", "").parse::<u32>().map_err(|_| "A whole number, 0 or more")?).into(),
            Kind::Url => reqwest::Url::parse(s).ok().filter(|u| matches!(u.scheme(), "http" | "https") && u.has_host()).map(|_| s).ok_or("An address such as http://localhost:11434")?.into(),
            Kind::Text | Kind::Model => s.into(),
            Kind::List => s.split([',', ' ']).filter(|x| !x.is_empty()).collect::<toml_edit::Array>().into(),
        }))
    }
}

/// Changes one setting in the text of a file and leaves the rest of it alone,
/// comments included. An empty value goes back to the default.
pub fn edit(text: &str, key: &str, value: &str) -> Result<String, String> {
    let set = SETTINGS.iter().find(|s| s.key == key).ok_or("No such setting")?;
    let v = set.read(value)?;
    let mut doc: toml_edit::DocumentMut = text.parse().map_err(|e: toml_edit::TomlError| format!("The file has an error: {}", e.message()))?;
    let (table, name) = match key.split_once('.') {
        Some((t, n)) => {
            let t = doc.entry(t).or_insert_with(toml_edit::table).as_table_like_mut().ok_or("The file has a value where a section belongs")?;
            (t, n)
        }
        None => (doc.as_table_mut() as &mut dyn toml_edit::TableLike, key),
    };
    match (v, table.get_mut(name).and_then(|i| i.as_value_mut())) {
        (None, _) => _ = table.remove(name),
        (Some(mut v), Some(old)) => {
            *v.decor_mut() = old.decor().clone();
            *old = v;
        }
        (Some(v), None) => _ = table.insert(name, toml_edit::Item::Value(v)),
    }
    Ok(doc.to_string())
}

impl Config {
    /// The projects it names.
    pub fn projects(&self) -> Vec<String> {
        self.project.iter().chain(&self.extra_projects).cloned().collect()
    }

    pub fn load() -> anyhow::Result<Self> {
        let path = config_path();
        match std::fs::read_to_string(&path) {
            Ok(s) => Self::parse(&s).map_err(|e| anyhow::anyhow!("{}: {e}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(anyhow::anyhow!("Could not read {}: {e}", path.display())),
        }
    }

    pub fn parse(s: &str) -> Result<Self, String> {
        let c: Self = toml::from_str(s).map_err(|e| {
            let line = e.span().map(|r| s[..r.start.min(s.len())].matches('\n').count() + 1);
            format!("{}{}", line.map_or(String::new(), |n| format!("line {n}: ")), e.message())
        })?;
        // `nan` and `inf` would silently disable cost guards.
        for (n, v) in [("usd_per_tib", c.usd_per_tib), ("confirm_above_usd", c.confirm_above_usd), ("max_gb_billed", c.max_gb_billed), ("ai.budget_gb", c.ai.budget_gb)] {
            if !v.is_finite() || v < 0.0 {
                return Err(format!("{n} has to be a finite number 0 or more"));
            }
        }
        Ok(c)
    }

    /// A setting as the dialog shows and edits it.
    pub fn get(&self, key: &str) -> String {
        let v = toml::Value::try_from(self).ok();
        let v = key.split('.').try_fold(v.as_ref(), |v, k| Some(v?.get(k))).flatten();
        match v {
            None => String::new(),
            Some(toml::Value::String(s)) => s.clone(),
            Some(toml::Value::Array(a)) => a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(", "),
            Some(v) => v.to_string().trim_end_matches(".0").to_string(),
        }
    }

    /// Every default with what it does, to start a file from.
    fn template() -> String {
        let (d, mut out, mut section) = (Self::default(), String::from("# bqx follows this file: changes apply as soon as it is saved.\n"), "");
        // What stands below `[ai]` belongs to it, wherever the dialog shows it.
        let (ai, top): (Vec<_>, Vec<_>) = SETTINGS.iter().partition(|s| s.key.contains('.'));
        for s in top.into_iter().chain(ai) {
            let (t, k) = s.key.split_once('.').unwrap_or(("", s.key));
            if t != section {
                out += &format!("\n[{t}]\n");
                section = t;
            }
            let v = s.read(&d.get(s.key)).ok().flatten();
            let line = v.map_or_else(|| format!("# {k} = \"\""), |v| format!("{k} = {}", v.to_string().trim()));
            out += &format!("\n# {}\n{line}\n", s.help);
        }
        out
    }

    pub fn write_default() -> anyhow::Result<PathBuf> {
        let p = config_path();
        if !p.exists() {
            std::fs::create_dir_all(p.parent().unwrap())?;
            std::fs::write(&p, Self::template())?;
        }
        Ok(p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_leaves_the_rest_of_the_file_alone() {
        let file = "# mine\ntheme = \"ember\" # warm\n\n[ai]\n# local\nurl = \"http://box:11434\"\n";
        let t = edit(file, "theme", "tokyo").unwrap();
        assert_eq!(t, file.replace("ember", "tokyo"));
        let t = edit(&t, "confirm_above_usd", "$1,000.50").unwrap();
        let t = edit(&t, "ai.ghost", "false").unwrap();
        let c = Config::parse(&t).unwrap();
        assert_eq!((c.confirm_above_usd, c.ai.ghost, c.ai.url.as_str(), c.theme.as_str()), (1000.5, false, "http://box:11434", "tokyo"));
        assert!(t.contains("# mine") && t.contains("# warm") && t.contains("# local"));
        // Empty means the default, and an empty file is fine.
        assert_eq!(Config::parse(&edit(&t, "ai.url", "").unwrap()).unwrap().ai.url, "http://localhost:11434");
        let t = edit("", "extra_projects", "a, b c").unwrap();
        assert_eq!(Config::parse(&t).unwrap().extra_projects, ["a", "b", "c"]);
        let t = edit("", "ai.enabled", "false").unwrap();
        assert!(!Config::parse(&edit(&t, "vim", "false").unwrap()).unwrap().ai.enabled);
    }

    #[test]
    fn wrong_values_are_refused() {
        for (k, v) in [("confirm_above_usd", "nan"), ("confirm_above_usd", "-1"), ("confirm_above_usd", "inf"), ("usd_per_tib", "x"), ("theme", "pink"), ("ai.url", "localhost"), ("autoload_rows", "1.5")] {
            assert!(edit("", k, v).is_err(), "{k} = {v}");
        }
        // The guard must not be switched off by hand either.
        assert!(Config::parse("confirm_above_usd = nan").is_err());
        assert!(Config::parse("confirm_above_usd = inf").is_err());
        assert!(Config::parse("max_gb_billed = inf").is_err());
        assert!(Config::parse("theme = \"a\"\nvim = 3").unwrap_err().starts_with("line 2"));
    }

    #[test]
    fn the_written_defaults_are_the_defaults() {
        assert_eq!(Config::parse(&Config::template()).unwrap(), Config::default(), "{}", Config::template());
        for s in SETTINGS {
            let v = Config::default().get(s.key);
            assert!(!v.is_empty() || matches!(s.key, "location" | "ai.api_key_env"), "{} is not in the config", s.key);
        }
    }
}

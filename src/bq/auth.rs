//! Application Default Credentials.
//!
//! User credentials (`gcloud auth application-default login`) are refreshed
//! natively. Every other kind (service account, impersonation, workload
//! identity) is delegated to `gcloud`, which already implements them all.
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};
use tokio::sync::RwLock;

#[derive(Deserialize)]
struct Adc {
    #[serde(rename = "type")]
    kind: String,
    client_id: Option<String>,
    client_secret: Option<String>,
    refresh_token: Option<String>,
    quota_project_id: Option<String>,
}

#[derive(Deserialize)]
struct Token {
    access_token: String,
    expires_in: u64,
}

pub struct Auth {
    http: reqwest::Client,
    /// The token and when it ends, by the clock on the wall: others stand
    /// still while a laptop sleeps.
    cached: RwLock<Option<(String, SystemTime)>>,
    renewing: AtomicBool,
    quota_project: Option<String>,
    #[cfg(test)]
    test_tokens: Option<std::sync::Mutex<std::collections::VecDeque<String>>>,
}

fn adc_path() -> PathBuf {
    if let Some(p) = std::env::var_os("GOOGLE_APPLICATION_CREDENTIALS") {
        return p.into();
    }
    let dir = std::env::var_os("CLOUDSDK_CONFIG").map(PathBuf::from);
    dir.unwrap_or_else(|| dirs::home_dir().unwrap_or_default().join(".config/gcloud"))
        .join("application_default_credentials.json")
}

/// Fast local check (no subprocess/network) for whether GCP Application Default Credentials exist on disk.
pub fn has_adc() -> bool {
    adc_path().is_file()
}

/// Pretty path to the ADC credentials file for onboarding display.
pub fn adc_display_path() -> String {
    let p = adc_path();
    p.strip_prefix(dirs::home_dir().unwrap_or_default())
        .map_or_else(|_| p.display().to_string(), |rel| format!("~/{}", rel.display()))
}

/// The project gcloud is configured for, read from env or disk (no subprocess).
pub fn gcloud_project() -> Option<String> {
    for var in ["GOOGLE_CLOUD_PROJECT", "CLOUDSDK_CORE_PROJECT", "GCLOUD_PROJECT", "DEVSHELL_PROJECT_ID"] {
        if let Ok(p) = std::env::var(var)
            && !p.trim().is_empty()
        {
            return Some(p.trim().to_string());
        }
    }
    let dir = std::env::var_os("CLOUDSDK_CONFIG")
        .map(PathBuf::from)
        .unwrap_or_else(|| dirs::home_dir().unwrap_or_default().join(".config/gcloud"));
    let active = std::fs::read_to_string(dir.join("active_config")).unwrap_or_else(|_| "default".into());
    let text = std::fs::read_to_string(dir.join(format!("configurations/config_{}", active.trim()))).ok()?;
    let mut section = String::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(sec) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            section = sec.trim().to_ascii_lowercase();
            continue;
        }
        if (section.is_empty() || section == "core")
            && let Some((k, v)) = trimmed.split_once('=')
            && k.trim() == "project"
            && !v.trim().is_empty()
        {
            return Some(v.trim().to_string());
        }
    }
    None
}

pub fn quota_project() -> Option<String> {
    read_quota_project()
}

fn read_quota_project() -> Option<String> {
    let text = std::fs::read_to_string(adc_path()).ok()?;
    let adc: Adc = serde_json::from_str(&text).ok()?;
    adc.quota_project_id.filter(|s| !s.trim().is_empty())
}

impl Auth {
    pub fn new(http: reqwest::Client) -> Self {
        Self {
            http,
            cached: RwLock::new(None),
            renewing: AtomicBool::new(false),
            quota_project: read_quota_project(),
            #[cfg(test)]
            test_tokens: None,
        }
    }

    pub fn quota_project(&self) -> Option<&str> {
        self.quota_project.as_deref()
    }

    #[cfg(test)]
    pub fn mock(http: reqwest::Client, tokens: Vec<&str>) -> Self {
        Self {
            http,
            cached: RwLock::new(None),
            renewing: AtomicBool::new(false),
            quota_project: None,
            test_tokens: Some(std::sync::Mutex::new(tokens.into_iter().map(String::from).collect())),
        }
    }

    /// Returns a valid token. Concurrent callers share a read lock on the
    /// cached fast path; a write lock serializes refreshes so a startup burst
    /// triggers at most one OAuth exchange. A token about to end is renewed
    /// while it is still in use, so that nobody waits for the next one.
    pub async fn token(self: &Arc<Self>) -> Result<String> {
        const SOON: Duration = Duration::from_secs(300);
        let valid = |c: &Option<(String, SystemTime)>| c.as_ref().and_then(|(t, end)| Some((t.clone(), end.duration_since(SystemTime::now()).ok()?)));
        let now = valid(&*self.cached.read().await);
        if let Some((t, left)) = now {
            if left < SOON && !self.renewing.swap(true, Ordering::Relaxed) {
                let me = self.clone();
                tokio::spawn(async move {
                    if let Ok(new) = me.fetch().await {
                        *me.cached.write().await = Some(new);
                    }
                    me.renewing.store(false, Ordering::Relaxed);
                });
            }
            return Ok(t);
        }
        let mut c = self.cached.write().await;
        if let Some((t, _)) = valid(&c) {
            return Ok(t);
        }
        Ok(c.insert(self.fetch().await?).0.clone())
    }

    /// Drops a token that BigQuery refused, unless another request already has
    /// a new one.
    pub async fn invalidate(&self, refused: &str) {
        self.cached.write().await.take_if(|(t, _)| t == refused);
    }

    /// A new token and when to stop using it.
    async fn fetch(&self) -> Result<(String, SystemTime)> {
        let t = self.exchange().await?;
        Ok((t.access_token, SystemTime::now() + Duration::from_secs(t.expires_in.saturating_sub(120).max(30))))
    }

    async fn exchange(&self) -> Result<Token> {
        #[cfg(test)]
        if let Some(q) = &self.test_tokens {
            let tok = q
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| "test-token".into());
            return Ok(Token { access_token: tok, expires_in: 3600 });
        }
        let path = adc_path();
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(_) => {
                // Headless GCE / GKE / Cloud Run fallback via Metadata Server.
                if let Ok(tok) = self.metadata_token().await {
                    return Ok(tok);
                }
                bail!("No Google credentials found. Run: gcloud auth application-default login");
            }
        };
        let adc: Adc = serde_json::from_str(&text).with_context(|| format!("Unreadable credentials: {}", path.display()))?;
        // The connection to BigQuery opens meanwhile, to be ready when the token is.
        let hello = self.http.head("https://bigquery.googleapis.com/").send();
        tokio::spawn(async move { _ = hello.await });
        if adc.kind != "authorized_user" {
            return gcloud_token().await;
        }
        let form = [
            ("client_id", adc.client_id.unwrap_or_default()),
            ("client_secret", adc.client_secret.unwrap_or_default()),
            ("refresh_token", adc.refresh_token.unwrap_or_default()),
            ("grant_type", "refresh_token".into()),
        ];
        let r = self.http.post("https://oauth2.googleapis.com/token").form(&form).send().await.context("Cannot reach Google")?;
        if !r.status().is_success() {
            let st = r.status();
            let body = r.text().await.unwrap_or_default();
            bail!("Google login expired ({st}). Run: gcloud auth application-default login ({})", body.trim());
        }
        Ok(r.json().await?)
    }

    async fn metadata_token(&self) -> Result<Token> {
        let r = self
            .http
            .get("http://metadata.google.internal/computeMetadata/v1/instance/service-accounts/default/token")
            .header("Metadata-Flavor", "Google")
            .timeout(Duration::from_secs(2))
            .send()
            .await?;
        if !r.status().is_success() {
            bail!("metadata server returned {}", r.status());
        }
        Ok(r.json().await?)
    }
}

async fn gcloud_token() -> Result<Token> {
    let out = tokio::task::spawn_blocking(|| {
        std::process::Command::new("gcloud").args(["auth", "application-default", "print-access-token"]).output()
    })
    .await?
    .context("These credentials need the gcloud CLI, which was not found")?;
    if !out.status.success() {
        bail!("gcloud: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(Token { access_token: String::from_utf8(out.stdout)?.trim().into(), expires_in: 1800 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn renews_a_token_before_it_ends() {
        let auth = Arc::new(Auth::mock(reqwest::Client::new(), vec!["new", "third"]));
        let ends = |s: u64| SystemTime::now() + Duration::from_secs(s);
        *auth.cached.write().await = Some(("old".into(), ends(200)));
        assert_eq!(auth.token().await.unwrap(), "old", "nobody waits for the new one");
        while auth.token().await.unwrap() == "old" {
            tokio::task::yield_now().await;
        }
        assert_eq!(auth.token().await.unwrap(), "new");
        // A laptop slept past the end.
        *auth.cached.write().await = Some(("old".into(), SystemTime::now() - Duration::from_secs(1)));
        assert_eq!(auth.token().await.unwrap(), "third");
    }
}

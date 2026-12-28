//! Application Default Credentials.
//!
//! User credentials (`gcloud auth application-default login`) are refreshed
//! natively. Every other kind (service account, impersonation, workload
//! identity) is delegated to `gcloud`, which already implements them all.
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tokio::sync::RwLock;

#[derive(Deserialize)]
struct Adc {
    #[serde(rename = "type")]
    kind: String,
    client_id: Option<String>,
    client_secret: Option<String>,
    refresh_token: Option<String>,
}

#[derive(Deserialize)]
struct Token {
    access_token: String,
    expires_in: u64,
}

pub struct Auth {
    http: reqwest::Client,
    cached: RwLock<Option<(String, Instant)>>,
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

/// The project gcloud is configured for, read from disk (no subprocess).
pub fn gcloud_project() -> Option<String> {
    if let Ok(p) = std::env::var("GOOGLE_CLOUD_PROJECT") {
        return Some(p);
    }
    let dir = std::env::var_os("CLOUDSDK_CONFIG")
        .map(PathBuf::from)
        .unwrap_or_else(|| dirs::home_dir().unwrap_or_default().join(".config/gcloud"));
    let active = std::fs::read_to_string(dir.join("active_config")).unwrap_or_else(|_| "default".into());
    let text = std::fs::read_to_string(dir.join(format!("configurations/config_{}", active.trim()))).ok()?;
    text.lines()
        .filter_map(|l| l.split_once('='))
        .find(|(k, _)| k.trim() == "project")
        .map(|(_, v)| v.trim().to_string())
}

impl Auth {
    pub fn new(http: reqwest::Client) -> Self {
        Self {
            http,
            cached: RwLock::new(None),
            #[cfg(test)]
            test_tokens: None,
        }
    }

    #[cfg(test)]
    pub fn mock(http: reqwest::Client, tokens: Vec<&str>) -> Self {
        Self {
            http,
            cached: RwLock::new(None),
            test_tokens: Some(std::sync::Mutex::new(tokens.into_iter().map(String::from).collect())),
        }
    }

    /// Returns a valid token. Concurrent callers share a read lock on the
    /// cached fast path; a write lock serializes refreshes so a startup burst
    /// triggers at most one OAuth exchange.
    pub async fn token(&self) -> Result<String> {
        {
            let c = self.cached.read().await;
            if let Some((t, exp)) = &*c
                && Instant::now() < *exp
            {
                return Ok(t.clone());
            }
        }
        let mut c = self.cached.write().await;
        if let Some((t, exp)) = &*c
            && Instant::now() < *exp
        {
            return Ok(t.clone());
        }
        let t = self.fetch().await?;
        let ttl = Duration::from_secs(t.expires_in.saturating_sub(120).max(30));
        *c = Some((t.access_token.clone(), Instant::now() + ttl));
        Ok(t.access_token)
    }

    pub async fn invalidate(&self) {
        *self.cached.write().await = None;
    }

    async fn fetch(&self) -> Result<Token> {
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
        let text = std::fs::read_to_string(&path)
            .context("No Google credentials found. Run: gcloud auth application-default login")?;
        let adc: Adc = serde_json::from_str(&text).with_context(|| format!("Unreadable credentials: {}", path.display()))?;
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
            bail!("Google login expired. Run: gcloud auth application-default login");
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

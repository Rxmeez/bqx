//! Application Default Credentials.
//!
//! User credentials (`gcloud auth application-default login`) are refreshed
//! natively. Every other kind (service account, impersonation, workload
//! identity) is delegated to `gcloud`, which already implements them all.
//!
//! Commands that run once leave their token to the next one (`Kept`).
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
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

/// The token a command leaves on disk for the next one, so that not each of
/// them has to ask Google first. It ends within the hour, and lies beside the
/// login of gcloud, which can make new ones for ever.
#[derive(Serialize, Deserialize)]
struct Kept {
    /// Fingerprint of the login it belongs to.
    login: String,
    token: String,
    /// When to stop using it, in seconds since 1970.
    ends: u64,
}

impl Kept {
    /// The token in `path` if it belongs to this login and is still good. Any
    /// other is deleted.
    fn read(path: &Path, login: Option<&str>) -> Option<(String, SystemTime)> {
        let k: Option<Kept> = serde_json::from_slice(&std::fs::read(path).ok()?).ok();
        let now = SystemTime::now();
        let good = k.filter(|k| Some(k.login.as_str()) == login).and_then(|k| Some((k.token, UNIX_EPOCH.checked_add(Duration::from_secs(k.ends))?)));
        // None lasts longer than an hour: then the clock was wrong.
        let good = good.filter(|(_, end)| end.duration_since(now).is_ok_and(|left| left <= Duration::from_secs(3600)));
        if good.is_none() {
            _ = std::fs::remove_file(path);
        }
        good
    }

    /// Readable by its owner only from the start, and never seen half written.
    fn write(&self, path: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(path.parent().unwrap_or(Path::new(".")))?;
        let tmp = path.with_extension(format!("{}.new", std::process::id()));
        _ = std::fs::remove_file(&tmp);
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
        let done = o.open(&tmp).and_then(|mut f| f.write_all(&serde_json::to_vec(self)?)).and_then(|()| std::fs::rename(&tmp, path));
        if done.is_err() {
            _ = std::fs::remove_file(&tmp);
        }
        done
    }
}

/// Tells logins apart. Only for credentials whose entire identity lives in the
/// JSON file (`authorized_user` and `service_account`): other kinds depend on
/// gcloud config, env vars, or host metadata, so their tokens are never shared.
fn fingerprint(adc: &Path) -> Option<String> {
    let text = std::fs::read(adc).ok()?;
    let kind = serde_json::from_slice::<Adc>(&text).ok()?.kind;
    matches!(kind.as_str(), "authorized_user" | "service_account").then(|| format!("{:x}", Sha256::digest(&text)))
}

pub struct Auth {
    http: reqwest::Client,
    /// The file of the login, and where commands leave their token.
    kept: Option<(PathBuf, PathBuf)>,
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
            kept: None,
            cached: RwLock::new(None),
            renewing: AtomicBool::new(false),
            quota_project: read_quota_project(),
            #[cfg(test)]
            test_tokens: None,
        }
    }

    /// Starts with the token that an earlier command left, and leaves its own.
    pub fn sharing(self) -> Self {
        self.sharing_at(adc_path(), crate::config::cache_dir().join("google-token.json"))
    }

    fn sharing_at(mut self, adc: PathBuf, path: PathBuf) -> Self {
        self.cached = RwLock::new(Kept::read(&path, fingerprint(&adc).as_deref()));
        self.kept = Some((adc, path));
        self
    }

    pub fn quota_project(&self) -> Option<&str> {
        self.quota_project.as_deref()
    }

    #[cfg(test)]
    pub fn mock(http: reqwest::Client, tokens: Vec<&str>) -> Self {
        Self {
            http,
            kept: None,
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
        if let Some((adc, path)) = &self.kept
            && Kept::read(path, fingerprint(adc).as_deref()).is_some_and(|(t, _)| t == refused)
        {
            _ = std::fs::remove_file(path);
        }
    }

    /// A new token and when to stop using it.
    async fn fetch(&self) -> Result<(String, SystemTime)> {
        // Before the exchange, which may outlast a change of login.
        let login = self.kept.as_ref().and_then(|(adc, _)| fingerprint(adc));
        let t = self.exchange().await?;
        let end = SystemTime::now() + Duration::from_secs(t.expires_in.saturating_sub(120).max(30));
        if let (Some((_, path)), Some(login)) = (&self.kept, login) {
            let ends = end.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
            // Without it the next command only waits as long as this one did.
            _ = Kept { login, token: t.access_token.clone(), ends }.write(path);
        }
        Ok((t.access_token, end))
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

    #[tokio::test]
    async fn commands_share_a_token_of_the_same_login_only() {
        let dir = tempfile::tempdir().unwrap();
        let (adc, path) = (dir.path().join("adc.json"), dir.path().join("cache/token.json"));
        let login = |kind: &str, who: &str| std::fs::write(&adc, format!(r#"{{"type": "{kind}", "refresh_token": "{who}"}}"#)).unwrap();
        // Each call is a command of its own, which would get `new` from Google.
        let command = |new: &str| Arc::new(Auth::mock(reqwest::Client::new(), vec![new]).sharing_at(adc.clone(), path.clone()));

        login("authorized_user", "ann");
        assert_eq!(command("a").token().await.unwrap(), "a");
        assert_eq!(command("b").token().await.unwrap(), "a", "left by the first");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        assert_eq!(std::fs::read_dir(path.parent().unwrap()).unwrap().count(), 1, "no other file stays");
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("ann"), "{text}");

        // Google refuses it: this command and the next need a new one.
        let c = command("c");
        c.invalidate("a").await;
        assert!(!path.exists());
        assert_eq!(c.token().await.unwrap(), "c");
        // An old refusal does not throw away what another command left since.
        c.invalidate("a").await;
        assert_eq!(command("d").token().await.unwrap(), "c");

        // Somebody else signs in, or signs out.
        login("authorized_user", "bob");
        assert_eq!(command("e").token().await.unwrap(), "e");
        std::fs::remove_file(&adc).unwrap();
        command("f");
        assert!(!path.exists());
        // Service accounts share cached tokens keyed to the credential file hash.
        login("service_account", "sa-key-1");
        assert_eq!(command("sa1").token().await.unwrap(), "sa1");
        assert_eq!(command("sa2").token().await.unwrap(), "sa1");

        // Who this is depends on more than the file.
        login("external_account", "");
        assert_eq!(command("g").token().await.unwrap(), "g");
        assert!(!path.exists());

        // Too old, from a clock that was wrong, or not ours.
        login("authorized_user", "ann");
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
        for ends in [now - 1, now + 9000, u64::MAX] {
            Kept { login: fingerprint(&adc).unwrap(), token: "bad".into(), ends }.write(&path).unwrap();
            assert_eq!(command("h").token().await.unwrap(), "h");
        }
        std::fs::write(&path, "{").unwrap();
        assert_eq!(command("i").token().await.unwrap(), "i");
    }
}

//! `bqx update`: checks for a newer pre-built binary on GitHub Releases
//! (supporting private repositories via `gh auth token` / `GH_TOKEN`),
//! verifies its SHA-256 checksum, and atomically swaps the executable.
use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::Path;
use std::process::Command;

const REPO: &str = env!("CARGO_PKG_REPOSITORY");
/// Empty when it is unknown, or when the source had uncommitted changes.
const COMMIT: &str = env!("BQX_COMMIT");

/// Target triple matching `.github/workflows/release.yml` asset naming.
fn target_triple() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => Some("aarch64-apple-darwin"),
        ("macos", "x86_64") => Some("x86_64-apple-darwin"),
        ("linux", "x86_64") => Some("x86_64-unknown-linux-gnu"),
        ("linux", "aarch64") => Some("aarch64-unknown-linux-gnu"),
        _ => None,
    }
}

/// Extracts `owner/repo` from `https://github.com/owner/repo`.
fn slug(repo: &str) -> Option<&str> {
    repo.trim_end_matches('/').trim_end_matches(".git").strip_prefix("https://github.com/")
}

/// The commit in the answer of `git ls-remote` or `COMMIT.txt`.
fn head(out: &str) -> Option<&str> {
    out.split_whitespace().next().filter(|c| c.len() >= 40 && c.chars().all(|c| c.is_ascii_hexdigit()))
}

/// Whether a version was built from exactly this commit.
fn is_at(version: &str, commit: &str) -> bool {
    version.contains(&format!("({}", &commit[..7])) && !version.contains("local changes")
}

/// Whether the currently running binary already matches `remote_commit`.
fn already_at(installed_commit: &str, remote_commit: Option<&str>) -> bool {
    !installed_commit.is_empty() && remote_commit.is_some_and(|c| c.eq_ignore_ascii_case(installed_commit))
}

fn version(of: &Path) -> Option<String> {
    let o = Command::new(of).arg("--version").output().ok()?;
    Some(String::from_utf8_lossy(&o.stdout).trim().to_string())
}

/// Parses a standard `sha256sum` file (`<hex>  <filename>`) for `asset`.
fn find_checksum(sums: &str, asset: &str) -> Option<String> {
    sums.lines().find_map(|l| {
        let mut it = l.split_whitespace();
        let hex = it.next()?;
        let name = it.next()?.trim_start_matches('*');
        (name == asset && hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit())).then(|| hex.to_ascii_lowercase())
    })
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// Extracts the `bqx` binary from a `.tar.gz` archive in memory using `flate2`
/// and a minimal USTAR tar header reader (no external `tar` dependency).
fn extract_tar_gz_bin(gz: &[u8]) -> Result<Vec<u8>> {
    let mut dec = flate2::read::GzDecoder::new(gz);
    let mut tar = Vec::new();
    dec.read_to_end(&mut tar).context("Corrupted gzip archive")?;
    let mut pos = 0;
    while pos + 512 <= tar.len() {
        let hdr = &tar[pos..pos + 512];
        if hdr.iter().all(|&b| b == 0) {
            break;
        }
        let name_end = hdr[..100].iter().position(|&b| b == 0).unwrap_or(100);
        let raw_name = std::str::from_utf8(&hdr[..name_end]).unwrap_or("");
        let pref_end = hdr[345..500].iter().position(|&b| b == 0).unwrap_or(155);
        let prefix = std::str::from_utf8(&hdr[345..345 + pref_end]).unwrap_or("");
        let full_name = if prefix.is_empty() { raw_name.to_string() } else { format!("{prefix}/{raw_name}") };
        let size_end = hdr[124..136].iter().position(|&b| b == 0 || b == b' ').unwrap_or(12);
        let size_str = std::str::from_utf8(&hdr[124..124 + size_end]).unwrap_or("0").trim();
        let size = usize::from_str_radix(size_str, 8).unwrap_or(0);
        let data_start = pos + 512;
        let data_end = data_start.saturating_add(size).min(tar.len());
        if full_name == "bqx" || full_name.ends_with("/bqx") {
            return Ok(tar[data_start..data_end].to_vec());
        }
        pos = data_start + size.div_ceil(512) * 512;
    }
    bail!("Archive does not contain a `bqx` binary")
}

fn github_token() -> Option<String> {
    for var in ["GH_TOKEN", "GITHUB_TOKEN"] {
        if let Ok(v) = std::env::var(var)
            && !v.trim().is_empty()
        {
            return Some(v.trim().to_string());
        }
    }
    Command::new("gh")
        .args(["auth", "token"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|t| !t.is_empty())
}

enum ReleaseOutcome {
    UpToDate,
    Available { tag: String, commit: Option<String> },
    Updated { tag: String, commit: Option<String> },
    Unavailable { had_token: bool },
}

/// Checks GitHub Releases (`tags/latest` rolling build first, then `releases/latest`)
/// for a matching pre-built binary. When `check_only` is true, stops after checking.
fn try_release(check_only: bool) -> Result<ReleaseOutcome> {
    let Some(target) = target_triple() else { return Ok(ReleaseOutcome::Unavailable { had_token: true }) };
    let Some(repo) = slug(REPO) else { return Ok(ReleaseOutcome::Unavailable { had_token: true }) };
    let asset = format!("bqx-{target}.tar.gz");
    let token = github_token();
    let had_token = token.is_some();

    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let info = rt.block_on(async {
        let http = reqwest::Client::builder().user_agent(concat!("bqx/", env!("CARGO_PKG_VERSION"))).build().ok()?;
        let mut release: Option<serde_json::Value> = None;
        for endpoint in [format!("https://api.github.com/repos/{repo}/releases/tags/latest"), format!("https://api.github.com/repos/{repo}/releases/latest")] {
            let mut rq = http.get(&endpoint).header("Accept", "application/vnd.github+json");
            if let Some(t) = &token {
                rq = rq.bearer_auth(t);
            }
            if let Ok(r) = rq.send().await
                && r.status().is_success()
                && let Ok(v) = r.json::<serde_json::Value>().await
            {
                release = Some(v);
                break;
            }
        }
        let v = release?;
        let tag = v["tag_name"].as_str()?.to_string();
        let assets = v["assets"].as_array()?;
        let url_of = |name: &str| {
            assets
                .iter()
                .find(|a| a["name"].as_str() == Some(name))
                .and_then(|a| a["url"].as_str().or_else(|| a["browser_download_url"].as_str()))
                .map(String::from)
        };
        let bin_url = url_of(&asset)?;
        let sum_url = url_of("SHA256SUMS.txt")?;
        let commit_url = url_of("COMMIT.txt");

        let fetch = |u: String| {
            let (http, token) = (http.clone(), token.clone());
            async move {
                let mut rq = http.get(&u).header("Accept", "application/octet-stream");
                if let Some(t) = &token {
                    rq = rq.bearer_auth(t);
                }
                let r = rq.send().await.ok()?;
                if !r.status().is_success() {
                    return None;
                }
                r.bytes().await.ok().map(|b| b.to_vec())
            }
        };

        // Check COMMIT.txt first so up-to-date installs skip downloading the tarball.
        let mut remote_commit = v["target_commitish"].as_str().and_then(head).map(String::from);
        if let Some(cu) = commit_url
            && let Some(bytes) = fetch(cu).await
            && let Ok(txt) = String::from_utf8(bytes)
            && let Some(c) = head(&txt)
        {
            remote_commit = Some(c.to_string());
        }

        if already_at(COMMIT, remote_commit.as_deref()) {
            return Some((tag, remote_commit, None));
        }
        if check_only {
            return Some((tag, remote_commit, Some(None)));
        }

        let (archive, sums) = tokio::join!(fetch(bin_url), fetch(sum_url));
        let payload = Some((archive?, String::from_utf8(sums?).ok()?));
        Some((tag, remote_commit, Some(payload)))
    });

    let Some((tag, commit, download)) = info else {
        return Ok(ReleaseOutcome::Unavailable { had_token });
    };
    let Some(download) = download else {
        return Ok(ReleaseOutcome::UpToDate);
    };
    let Some((archive, sums)) = download else {
        return Ok(ReleaseOutcome::Available { tag, commit });
    };

    let want = find_checksum(&sums, &asset).context("Release SHA256SUMS.txt does not list this platform asset")?;
    let got = sha256_hex(&archive);
    if got != want {
        bail!("SHA-256 mismatch for {asset}: expected {want}, got {got}");
    }
    let bin = extract_tar_gz_bin(&archive)?;
    let me = std::env::current_exe()?;
    let tmp = me.with_extension("new");
    std::fs::write(&tmp, bin)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))?;
    }
    if let Err(e) = std::fs::rename(&tmp, &me) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e).context("Could not replace the installed bqx binary");
    }
    Ok(ReleaseOutcome::Updated { tag, commit })
}

pub fn run(force_source: bool, check_only: bool) -> Result<()> {
    println!("Installed: bqx {}", env!("BQX_VERSION"));
    if !force_source {
        match try_release(check_only) {
            Ok(ReleaseOutcome::UpToDate) => {
                println!("Already up to date.");
                return Ok(());
            }
            Ok(ReleaseOutcome::Available { tag, commit }) => {
                let rev = commit.as_deref().map(|c| format!(" ({})", &c[..7])).unwrap_or_default();
                println!("Update available: release {tag}{rev}. Run `bqx update` to install.");
                return Ok(());
            }
            Ok(ReleaseOutcome::Updated { tag, commit }) => {
                let me = std::env::current_exe()?;
                let ver = version(&me).unwrap_or_else(|| {
                    let rev = commit.as_deref().map(|c| format!(" ({})", &c[..7])).unwrap_or_default();
                    format!("bqx {tag}{rev}")
                });
                println!("Updated to {ver} (SHA-256 verified). Restart any bqx that is open.");
                return Ok(());
            }
            Ok(ReleaseOutcome::Unavailable { had_token }) => {
                if !had_token {
                    println!("No GitHub token found for private releases (run `gh auth login` or set GH_TOKEN).");
                }
                if check_only {
                    println!("No pre-built release matched this platform.");
                    return Ok(());
                }
                println!("No pre-built release matched this platform; building from main…");
            }
            Err(e) => {
                if check_only {
                    return Err(e);
                }
                println!("Release download skipped ({e}); falling back to building from main…");
            }
        }
    }
    let o = Command::new("git").args(["ls-remote", REPO, "refs/heads/main"]).output().context("Updating needs git, which could not be started")?;
    let out = String::from_utf8_lossy(&o.stdout);
    let Some(new) = head(&out).filter(|_| o.status.success()) else {
        bail!("Could not read {REPO}\n{}\nThe repository is private. To sign in: gh auth login && gh auth setup-git", String::from_utf8_lossy(&o.stderr).trim());
    };
    if new == COMMIT {
        println!("That is the latest version.");
        return Ok(());
    }
    if check_only {
        println!("Update available on main ({}). Run `bqx update` to install.", &new[..7]);
        return Ok(());
    }
    println!("Building {}. The version you have stays until this is done.\n", &new[..7]);
    // The exact commit, so that what is announced is what gets installed. Git
    // itself fetches it, as cargo cannot use every way of signing in.
    let done = Command::new("cargo")
        .args(["install", "--locked", "--force", "--git", REPO, "--rev", new, "bqx"])
        .env("CARGO_NET_GIT_FETCH_WITH_CLI", "true")
        .status()
        .context("Updating needs Rust, and cargo could not be started. See https://rustup.rs")?;
    if !done.success() {
        bail!("The update failed, so the version you have is unchanged");
    }
    // Trust the program, not the plan.
    let me = std::env::current_exe()?;
    match version(&me).filter(|v| is_at(v, new)) {
        Some(v) => println!("\nUpdated to {v}. Restart any bqx that is open."),
        None => println!("\nInstalled, but not over the copy you started, {}. Check which bqx comes first in your PATH.", me.display()),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_commit_is_taken_for_one() {
        let c = "0123456789abcdef0123456789abcdef01234567";
        assert_eq!(head(&format!("{c}\trefs/heads/main\n")), Some(c));
        assert_eq!(head(&format!("{c}\n")), Some(c));
        assert_eq!(head(""), None);
        assert_eq!(head("--upload-pack=x refs/heads/main"), None);
        assert!(is_at("bqx 0.1.0 (0123456, 2026-01-01)", c));
        assert!(!is_at("bqx 0.1.0 (0123456, 2026-01-01, with local changes)", c));
        assert!(!is_at("bqx 0.1.0 (6543210, 2026-01-01)", c));
        assert!(already_at(c, Some(c)));
        assert!(!already_at("", Some(c)));
        assert!(!already_at(c, Some("ffffffffffffffffffffffffffffffffffffffff")));
        assert!(REPO.starts_with("https://"));
        assert!(COMMIT.is_empty() || head(COMMIT).is_some());
    }

    #[test]
    fn verifies_checksum_and_extracts_tar_gz() {
        let hex = sha256_hex(b"hello");
        assert_eq!(hex, "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824");
        let sums = format!("{hex}  bqx-aarch64-apple-darwin.tar.gz\n");
        assert_eq!(find_checksum(&sums, "bqx-aarch64-apple-darwin.tar.gz"), Some(hex));
        assert_eq!(find_checksum(&sums, "other.tar.gz"), None);
        assert_eq!(slug("https://github.com/Rxmeez/bqx"), Some("Rxmeez/bqx"));

        // Construct a minimal valid USTAR archive containing `bqx`.
        let payload = b"FAKE_BIN";
        let mut tar = vec![0u8; 1024 + 1024];
        tar[..3].copy_from_slice(b"bqx");
        let sz = format!("{:011o}\0", payload.len());
        tar[124..136].copy_from_slice(sz.as_bytes());
        tar[512..512 + payload.len()].copy_from_slice(payload);
        let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        std::io::Write::write_all(&mut enc, &tar).unwrap();
        let gz = enc.finish().unwrap();
        assert_eq!(extract_tar_gz_bin(&gz).unwrap(), payload);
    }
}

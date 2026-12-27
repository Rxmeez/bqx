//! `bqx update`: downloads a verified pre-built binary from GitHub Releases
//! when one matches this platform, falling back to building `main` with cargo.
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

/// The commit in the answer of `git ls-remote`.
fn head(out: &str) -> Option<&str> {
    out.split_whitespace().next().filter(|c| c.len() >= 40 && c.chars().all(|c| c.is_ascii_hexdigit()))
}

/// Whether a version was built from exactly this commit.
fn is_at(version: &str, commit: &str) -> bool {
    version.contains(&format!("({}", &commit[..7])) && !version.contains("local changes")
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
        let name = std::str::from_utf8(&hdr[..name_end]).unwrap_or("");
        let size_end = hdr[124..136].iter().position(|&b| b == 0 || b == b' ').unwrap_or(12);
        let size_str = std::str::from_utf8(&hdr[124..124 + size_end]).unwrap_or("0").trim();
        let size = usize::from_str_radix(size_str, 8).unwrap_or(0);
        let data_start = pos + 512;
        let data_end = data_start.saturating_add(size).min(tar.len());
        if name == "bqx" || name.ends_with("/bqx") {
            return Ok(tar[data_start..data_end].to_vec());
        }
        pos = data_start + size.div_ceil(512) * 512;
    }
    bail!("Archive does not contain a `bqx` binary")
}

/// Attempts fast pre-built binary install from the latest GitHub Release.
/// Returns `Ok(true)` if updated, `Ok(false)` if no matching release is available.
fn try_release() -> Result<bool> {
    let Some(target) = target_triple() else { return Ok(false) };
    let Some(repo) = slug(REPO) else { return Ok(false) };
    let asset = format!("bqx-{target}.tar.gz");
    let token = Command::new("gh")
        .args(["auth", "token"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|t| !t.is_empty());

    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let dl: Option<(String, Vec<u8>, String)> = rt.block_on(async {
        let http = reqwest::Client::builder().user_agent(concat!("bqx/", env!("CARGO_PKG_VERSION"))).build().ok()?;
        let mut rq = http.get(format!("https://api.github.com/repos/{repo}/releases/latest")).header("Accept", "application/vnd.github+json");
        if let Some(t) = &token {
            rq = rq.bearer_auth(t);
        }
        let r = rq.send().await.ok()?;
        if !r.status().is_success() {
            return None;
        }
        let v: serde_json::Value = r.json().await.ok()?;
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
        let (archive, sums) = tokio::join!(fetch(bin_url), fetch(sum_url));
        Some((tag, archive?, String::from_utf8(sums?).ok()?))
    });
    let Some((tag, archive, sums)) = dl else { return Ok(false) };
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
    std::fs::rename(&tmp, &me).context("Could not replace the installed bqx binary")?;
    println!("Updated to release {tag} (SHA-256 verified). Restart any bqx that is open.");
    Ok(true)
}

pub fn run(force_source: bool) -> Result<()> {
    println!("Installed: bqx {}", env!("BQX_VERSION"));
    if !force_source {
        match try_release() {
            Ok(true) => return Ok(()),
            Ok(false) => println!("No pre-built release matched this platform; building from main…"),
            Err(e) => println!("Release download skipped ({e}); falling back to building from main…"),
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
        assert_eq!(head(""), None);
        assert_eq!(head("--upload-pack=x refs/heads/main"), None);
        assert!(is_at("bqx 0.1.0 (0123456, 2026-01-01)", c));
        assert!(!is_at("bqx 0.1.0 (0123456, 2026-01-01, with local changes)", c));
        assert!(!is_at("bqx 0.1.0 (6543210, 2026-01-01)", c));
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

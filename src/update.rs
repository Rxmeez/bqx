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
    // A file just written is busy for a moment if another program starts meanwhile.
    let o = (0..10).find_map(|_| match Command::new(of).arg("--version").output() {
        Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy => {
            std::thread::sleep(std::time::Duration::from_millis(20));
            None
        }
        r => Some(r),
    });
    Some(String::from_utf8_lossy(&o?.ok()?.stdout).trim().to_string())
}

/// The number in `v0.35.0` or `bqx 0.35.0 (d906866, 2026-12-30)`.
fn number(version: &str) -> Option<[u32; 3]> {
    version.split_whitespace().find_map(|w| {
        let mut n = w.trim_start_matches('v').split('.').map(|n| n.parse().ok());
        let v = [n.next()??, n.next()??, n.next()??];
        n.next().is_none().then_some(v)
    })
}

/// Whether installing `offered` would be a step back from this version.
fn is_older(offered: &str) -> bool {
    number(offered).is_some_and(|n| Some(n) < number(env!("CARGO_PKG_VERSION")))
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

#[derive(Debug, PartialEq)]
enum ReleaseOutcome {
    UpToDate,
    /// The newest release is older than this version.
    Ahead { release: String },
    Available { tag: String, commit: Option<String> },
    Updated { tag: String, commit: Option<String> },
    Unavailable { had_token: bool },
}

/// Checks GitHub Releases for a pre-built binary for this machine and puts it in
/// the place of `me`: the newest version, else the rolling build of `main`,
/// which can be a day behind. Never installs an older version than this one.
/// When `check_only` is true, stops after checking.
fn try_release(api: &str, token: Option<String>, me: &Path, check_only: bool) -> Result<ReleaseOutcome> {
    let Some(target) = target_triple() else { return Ok(ReleaseOutcome::Unavailable { had_token: true }) };
    let Some(repo) = slug(REPO) else { return Ok(ReleaseOutcome::Unavailable { had_token: true }) };
    let asset = format!("bqx-{target}.tar.gz");
    let had_token = token.is_some();

    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let info = rt.block_on(async {
        let http = reqwest::Client::builder().user_agent(concat!("bqx/", env!("CARGO_PKG_VERSION"))).build().ok()?;
        let mut release: Option<serde_json::Value> = None;
        for endpoint in [format!("{api}/repos/{repo}/releases/latest"), format!("{api}/repos/{repo}/releases/tags/latest")] {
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

        if already_at(COMMIT, remote_commit.as_deref()) || is_older(&tag) {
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
        return Ok(if is_older(&tag) { ReleaseOutcome::Ahead { release: tag } } else { ReleaseOutcome::UpToDate });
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
    let tmp = me.with_extension("new");
    std::fs::write(&tmp, bin)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))?;
    }
    // Trust the program, not its tag. One that does not start here is no update either.
    let offered = version(&tmp).filter(|v| number(v).is_some());
    if offered.as_deref().is_none_or(is_older) {
        let _ = std::fs::remove_file(&tmp);
        return offered.map(|release| ReleaseOutcome::Ahead { release }).context("The program of the release does not start on this machine");
    }
    if let Err(e) = std::fs::rename(&tmp, me) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e).context("Could not replace the installed bqx binary");
    }
    Ok(ReleaseOutcome::Updated { tag, commit })
}

pub fn run(force_source: bool, check_only: bool) -> Result<()> {
    println!("Installed: bqx {}", env!("BQX_VERSION"));
    if !force_source {
        match try_release("https://api.github.com", github_token(), &std::env::current_exe()?, check_only) {
            Ok(ReleaseOutcome::UpToDate) => {
                println!("Already up to date.");
                return Ok(());
            }
            Ok(ReleaseOutcome::Ahead { release }) => {
                println!("This version is newer than the latest release, {release}.");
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

    /// A `.tar.gz` with a `bqx` that only knows its version.
    #[cfg(unix)]
    fn release_of(says: &str) -> Vec<u8> {
        let bin = format!("#!/bin/sh\necho '{says}'\n");
        let mut tar = vec![0u8; 512];
        tar[..3].copy_from_slice(b"bqx");
        tar[124..136].copy_from_slice(format!("{:011o}\0", bin.len()).as_bytes());
        tar.extend(bin.as_bytes());
        tar.resize(2048, 0);
        let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        std::io::Write::write_all(&mut enc, &tar).unwrap();
        enc.finish().unwrap()
    }

    /// GitHub with these releases: path below `releases/`, tag, what its `bqx` says.
    #[cfg(unix)]
    fn github(releases: &[(&str, &str, &str)]) -> String {
        use std::io::Write;
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        let asset = format!("bqx-{}.tar.gz", target_triple().unwrap());
        let mut pages = vec![];
        for (path, tag, says) in releases {
            let gz = release_of(says);
            let names = [asset.as_str(), "SHA256SUMS.txt", "COMMIT.txt"].map(|n| serde_json::json!({"name": n, "url": format!("{base}/{tag}/{n}")}));
            pages.push((format!("/repos/{}/releases/{path}", slug(REPO).unwrap()), serde_json::json!({"tag_name": tag, "assets": names}).to_string().into_bytes()));
            pages.push((format!("/{tag}/SHA256SUMS.txt"), format!("{}  {asset}\n", sha256_hex(&gz)).into_bytes()));
            pages.push((format!("/{tag}/COMMIT.txt"), "f".repeat(40).into_bytes()));
            pages.push((format!("/{tag}/{asset}"), gz));
        }
        std::thread::spawn(move || {
            for s in l.incoming() {
                let mut s = s.unwrap();
                let (mut head, mut b) = (vec![], [0u8; 1]);
                while !head.ends_with(b"\r\n\r\n") && s.read(&mut b).is_ok_and(|n| n == 1) {
                    head.push(b[0]);
                }
                let head = String::from_utf8_lossy(&head).into_owned();
                let page = pages.iter().find(|(p, _)| head.split(' ').nth(1) == Some(p));
                let (status, body) = page.map_or(("404 Not Found", &[][..]), |(_, b)| ("200 OK", b));
                _ = write!(s, "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                _ = s.write_all(body);
            }
        });
        base
    }

    #[test]
    #[cfg(unix)]
    fn an_update_never_goes_back_to_an_older_version() {
        let dir = tempfile::tempdir().unwrap();
        let me = dir.path().join("bqx");
        // What it says, and the text of the installed program after it.
        let update = |releases: &[(&str, &str, &str)], check_only: bool| {
            std::fs::write(&me, "mine").unwrap();
            let r = try_release(&github(releases), None, &me, check_only);
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1, "nothing stays behind");
            (r, std::fs::read_to_string(&me).unwrap())
        };
        let (old, new) = (("tags/latest", "latest", "bqx 0.26.0 (1e8e548, 2026-12-29)"), ("latest", "v999.0.0", "bqx 999.0.0 (fffffff, 2030-01-01)"));

        // The rolling build is of yesterday, and a version came out since.
        let (r, bin) = update(&[old, new], false);
        assert!(matches!(r.unwrap(), ReleaseOutcome::Updated { tag, .. } if tag == "v999.0.0"));
        assert!(bin.contains("999.0.0"));
        let (r, bin) = update(&[old, new], true);
        assert!(matches!(r.unwrap(), ReleaseOutcome::Available { tag, .. } if tag == "v999.0.0"));
        assert_eq!(bin, "mine");

        // Only older ones, known by the tag or by the program alone.
        for check_only in [false, true] {
            let (r, bin) = update(&[("latest", "v0.9.0", "bqx 0.9.0")], check_only);
            assert_eq!(r.unwrap(), ReleaseOutcome::Ahead { release: "v0.9.0".into() });
            assert_eq!(bin, "mine");
        }
        let (r, bin) = update(&[old], false);
        assert_eq!(r.unwrap(), ReleaseOutcome::Ahead { release: old.2.into() });
        assert_eq!(bin, "mine");

        // One that does not run here must not replace one that does.
        let (r, bin) = update(&[("latest", "v999.0.0", "Exec format error")], false);
        assert!(r.is_err());
        assert_eq!(bin, "mine");
    }

    #[test]
    fn versions_are_compared_as_numbers() {
        assert_eq!(number("v0.35.0"), Some([0, 35, 0]));
        assert_eq!(number("bqx 0.35.0 (d906866, 2026-12-30)"), Some([0, 35, 0]));
        assert_eq!(number("latest"), None);
        assert_eq!(number("bqx"), None);
        assert!(number("0.9.0") < number("0.10.0"));
        assert!(!is_older(env!("CARGO_PKG_VERSION")));
        assert!(!is_older("latest"));
    }
}

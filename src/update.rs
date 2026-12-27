//! `bqx update`: builds and installs what is on the main branch.
use anyhow::{Context, Result, bail};
use std::process::Command;

const REPO: &str = env!("CARGO_PKG_REPOSITORY");
/// Empty when it is unknown, or when the source had uncommitted changes.
const COMMIT: &str = env!("BQX_COMMIT");

/// The commit in the answer of `git ls-remote`.
fn head(out: &str) -> Option<&str> {
    out.split_whitespace().next().filter(|c| c.len() >= 40 && c.chars().all(|c| c.is_ascii_hexdigit()))
}

/// Whether a version was built from exactly this commit.
fn is_at(version: &str, commit: &str) -> bool {
    version.contains(&format!("({}", &commit[..7])) && !version.contains("local changes")
}

fn version(of: &std::path::Path) -> Option<String> {
    let o = Command::new(of).arg("--version").output().ok()?;
    Some(String::from_utf8_lossy(&o.stdout).trim().to_string())
}

pub fn run() -> Result<()> {
    println!("Installed: bqx {}", env!("BQX_VERSION"));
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
}

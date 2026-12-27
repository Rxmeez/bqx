//! Puts the commit into `bqx --version`. Without git, only the version is left.
use std::process::Command;

fn git(args: &[&str]) -> Option<String> {
    let o = Command::new("git").args(args).output().ok().filter(|o| o.status.success())?;
    Some(String::from_utf8_lossy(&o.stdout).trim().to_string())
}

fn main() {
    let mut commit = String::new();
    let mut v = std::env::var("CARGO_PKG_VERSION").unwrap_or_default();
    if let Some(c) = git(&["log", "-1", "--date=short", "--format=%h, %cd"]).filter(|c| !c.is_empty()) {
        let changed = git(&["status", "--porcelain", "--", "src", "Cargo.toml", "Cargo.lock", "build.rs"]).is_some_and(|s| !s.is_empty());
        if !changed {
            commit = git(&["rev-parse", "HEAD"]).unwrap_or_default();
        }
        v += &format!(" ({c}{})", if changed { ", with local changes" } else { "" });
    }
    println!("cargo:rustc-env=BQX_VERSION={v}");
    println!("cargo:rustc-env=BQX_COMMIT={commit}");
    // The log grows with every commit, checkout and pull.
    let log = git(&["rev-parse", "--git-path", "logs/HEAD"]).filter(|p| std::path::Path::new(p).exists());
    for p in ["src", "Cargo.toml", "Cargo.lock", "build.rs"].into_iter().map(String::from).chain(log) {
        println!("cargo:rerun-if-changed={p}");
    }
}

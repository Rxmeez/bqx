//! First-class saved `.sql` files in a user-configured folder (`queries_dir`),
//! suitable for version control in git alongside personal or team snippets.
use anyhow::{Context, Result};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct SavedFile {
    /// Path relative to `queries_dir`, without leading slash (e.g. `revenue/daily.sql`).
    pub rel: String,
    pub path: PathBuf,
    /// First non-comment line for quick preview in pickers.
    pub preview: String,
    /// Modified timestamp in epoch milliseconds.
    pub modified: i64,
    pub size: u64,
}

/// Recursively lists `*.sql` files under `dir`, skipping hidden directories (like `.git`).
/// Only files that are not in `known`, or changed since, are opened: the list
/// is read again whenever a picker opens.
pub fn list(dir: &Path, known: Vec<SavedFile>) -> Vec<SavedFile> {
    let mut out = vec![];
    if !dir.is_dir() {
        return out;
    }
    let mut files = vec![];
    walk(dir, &mut files);
    let known: HashMap<PathBuf, SavedFile> = known.into_iter().map(|f| (f.path.clone(), f)).collect();
    // Asking for the age of 2,000 files one by one takes 20 ms.
    let look = |part: &[PathBuf]| part.iter().map(|p| read(dir, p, &known)).collect::<Vec<_>>();
    let size = if files.len() < 200 { files.len() } else { files.len().div_ceil(16) };
    out.extend(crate::grid::par_map(files.chunks(size.max(1)).collect(), look).into_iter().flatten());
    out.sort_by(|a, b| b.modified.cmp(&a.modified).then_with(|| a.rel.cmp(&b.rel)));
    out
}

fn walk(cur: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(cur) else { return };
    for entry in rd.flatten() {
        let path = entry.path();
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        // Only a link has to be followed to know what it is.
        let dir = entry.file_type().map_or(true, |t| if t.is_symlink() { path.is_dir() } else { t.is_dir() });
        if dir {
            walk(&path, out);
        } else if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("sql")) {
            out.push(path);
        }
    }
}

fn read(root: &Path, path: &Path, known: &HashMap<PathBuf, SavedFile>) -> SavedFile {
    let meta = std::fs::metadata(path).ok();
    let size = meta.as_ref().map_or(0, std::fs::Metadata::len);
    let modified = meta
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_millis() as i64);
    if let Some(f) = known.get(path).filter(|f| (f.modified, f.size) == (modified, size)) {
        return f.clone();
    }
    let text = std::fs::read_to_string(path).unwrap_or_default();
    SavedFile {
        rel: path.strip_prefix(root).unwrap_or(path).to_string_lossy().replace('\\', "/"),
        path: path.into(),
        preview: crate::util::one_line(crate::sql::skip_comments(&text), 100),
        modified,
        size,
    }
}

/// Where a query of this name goes: `<dir>/<name>.sql`.
/// Rejects path traversal (`..`) so writes always stay within `dir`.
pub fn place(dir: &Path, name: &str) -> Result<PathBuf> {
    let mut clean = name.trim().replace('\\', "/");
    while clean.starts_with('/') {
        clean.remove(0);
    }
    anyhow::ensure!(!clean.is_empty(), "File name cannot be empty");
    let rel = Path::new(&clean);
    for c in rel.components() {
        if matches!(c, std::path::Component::ParentDir | std::path::Component::RootDir | std::path::Component::Prefix(_)) {
            anyhow::bail!("File name must stay inside {}", dir.display());
        }
    }
    let mut path = dir.join(rel);
    if path.extension().is_none() {
        path.set_extension("sql");
    }
    Ok(path)
}

/// Writes `sql` there, creating nested directories as needed.
pub fn save(dir: &Path, name: &str, sql: &str) -> Result<PathBuf> {
    let path = place(dir, name)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).with_context(|| format!("Cannot create {}", parent.display()))?;
    }
    let body = if sql.ends_with('\n') { sql.to_string() } else { format!("{sql}\n") };
    std::fs::write(&path, body).with_context(|| format!("Cannot write {}", path.display()))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saves_lists_and_rejects_traversal() {
        let d = tempfile::tempdir().unwrap();
        let p = save(d.path(), "team/daily_rev", "select 1").unwrap();
        assert!(p.ends_with("team/daily_rev.sql"));
        // Hidden dirs like .git are ignored.
        std::fs::create_dir_all(d.path().join(".git")).unwrap();
        std::fs::write(d.path().join(".git/ignored.sql"), "select 0").unwrap();
        let files = list(d.path(), vec![]);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].rel, "team/daily_rev.sql");
        assert_eq!(files[0].preview, "select 1");
        assert!(save(d.path(), "../escape", "select 1").is_err());

        // A second look sees what was added, changed and removed.
        save(d.path(), "b", "select 'b'").unwrap();
        let files = list(d.path(), files);
        assert_eq!(files.len(), 2);
        save(d.path(), "b", "select 'changed'").unwrap();
        std::fs::remove_file(&p).unwrap();
        let files = list(d.path(), files);
        assert_eq!(files.iter().map(|f| (f.rel.as_str(), f.preview.as_str())).collect::<Vec<_>>(), [("b.sql", "select 'changed'")]);
    }
}

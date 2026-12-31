//! Local persistence (SQLite): query history, saved tabs, catalog cache, prefs.
//! History is mirrored in memory by the app, so search never touches the disk.
use anyhow::Result;
use rusqlite::{Connection, params};
use std::fs::{File, TryLockError};

const SCHEMA_VERSION: i64 = 4;

#[derive(Clone, Debug, Default)]
pub struct HistoryItem {
    pub id: i64,
    pub sql: String,
    pub project: String,
    pub at: i64,
    pub ms: i64,
    pub bytes: i64,
    pub rows: i64,
    pub error: Option<String>,
    pub runs: i64,
    pub starred: bool,
    pub name: Option<String>,
    /// True when executed from `bqx` (locally or imported with `labels.client/app == "bqx"`).
    pub from_bqx: bool,
}

#[derive(Clone, Debug, Default)]
pub struct SavedTab {
    pub title: String,
    pub sql: String,
    pub cursor: usize,
    pub project: String,
    /// `"query"` (default) or `"dashboard"`.
    pub kind: String,
    /// Dashboard `.toml` path or linked `.sql` file path (optional).
    pub path: String,
    /// Serialized per-tab multi-turn AI conversation thread (JSON, empty when none).
    pub ai_thread: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkspaceInfo {
    pub name: String,
    pub project: String,
    pub active_tab: usize,
    pub query_tabs: usize,
    pub dashboard_tabs: usize,
    pub updated_at: i64,
}

pub struct Store {
    db: Connection,
    path: Option<std::path::PathBuf>,
}

/// The place of this window in a workspace. A lock on a file says that somebody
/// is there: it ends with the process, however that ends.
pub struct Seat(Option<File>);

impl Seat {
    /// Whether no other window is in the same workspace.
    pub fn alone(&self) -> bool {
        self.0.as_ref().is_none_or(|f| {
            let _ = f.unlock();
            Self::take(f)
        })
    }

    /// Sits down, and says whether nobody else was there. All windows of a
    /// workspace share its lock, so only the first can have it alone. Where
    /// files cannot be locked, everybody is alone.
    fn take(f: &File) -> bool {
        let alone = !matches!(f.try_lock(), Err(TryLockError::WouldBlock));
        let _ = f.unlock();
        let _ = f.lock_shared();
        alone
    }
}

/// Queries that differ only in whitespace share one history entry.
/// Uses deterministic 64-bit FNV-1a so fingerprints stay stable across Rust versions.
pub fn fingerprint(sql: &str) -> i64 {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut h = OFFSET;
    let mut first = true;
    for w in sql.trim().trim_end_matches(';').split_whitespace() {
        if !first {
            h ^= u64::from(b' ');
            h = h.wrapping_mul(PRIME);
        }
        first = false;
        for &b in w.as_bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(PRIME);
        }
    }
    h as i64
}

/// Cached entries from before this time are too old to use.
fn cache_cutoff() -> i64 {
    crate::util::now_ms().saturating_sub(30 * 24 * 60 * 60 * 1000)
}

const COLUMNS: &str = "id,sql,project,at,ms,bytes,rows,error,runs,starred,name,from_bqx";

/// Reads a row of `COLUMNS`.
fn read_item(r: &rusqlite::Row) -> rusqlite::Result<HistoryItem> {
    Ok(HistoryItem {
        id: r.get(0)?,
        sql: r.get(1)?,
        project: r.get(2)?,
        at: r.get(3)?,
        ms: r.get::<_, Option<i64>>(4)?.unwrap_or(-1),
        bytes: r.get::<_, Option<i64>>(5)?.unwrap_or(0),
        rows: r.get::<_, Option<i64>>(6)?.unwrap_or(-1),
        error: r.get(7)?,
        runs: r.get(8)?,
        starred: r.get(9)?,
        name: r.get(10)?,
        from_bqx: r.get::<_, i64>(11).unwrap_or(0) != 0,
    })
}

impl Store {
    pub fn open(dir: &std::path::Path) -> Result<Self> {
        std::fs::create_dir_all(dir)?;
        let path = dir.join("bqx.db");
        let mut s = Self::init(Connection::open(&path)?)?;
        s.path = Some(path);
        Ok(s)
    }

    pub fn path(&self) -> Option<&std::path::Path> {
        self.path.as_deref()
    }

    fn readonly(path: &std::path::Path) -> Result<Connection> {
        let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let db = Connection::open_with_flags(path, flags)?;
        db.busy_timeout(std::time::Duration::from_millis(500))?;
        Ok(db)
    }

    /// Opens an existing `bqx.db` read-only without running WAL/DDL statements
    /// (for read-only CLI commands like `search`, `doctor`, and `--audit`).
    pub fn open_readonly(dir: &std::path::Path) -> Result<Self> {
        let path = dir.join("bqx.db");
        let db = Self::readonly(&path)?;
        Ok(Self { db, path: Some(path) })
    }

    /// Reads cached entries for `prefix` on a separate read-only connection
    /// (used by background startup preloading so the UI thread never blocks).
    pub fn cache_prefix_readonly<T: serde::de::DeserializeOwned + Send>(path: &std::path::Path, prefix: &str) -> Vec<T> {
        let Ok(db) = Self::readonly(path) else { return vec![] };
        Self { db, path: None }.cache_prefix(prefix)
    }

    /// Deletes cached entries that nobody renewed for 30 days, to keep the file
    /// small. Uses the `cache_at` index so the lookup is O(log N) instead of a
    /// full-table scan, and batches deletes in transactions with `synchronous=NORMAL`.
    pub fn prune_cache(path: &std::path::Path) -> Result<usize> {
        let mut db = Connection::open(path)?;
        db.busy_timeout(std::time::Duration::from_millis(500))?;
        db.execute_batch("PRAGMA synchronous=NORMAL;")?;
        let cutoff = cache_cutoff();
        let old: Vec<String> = db.prepare("SELECT k FROM cache WHERE at < ?1")?.query_map([cutoff], |r| r.get(0))?.collect::<Result<_, _>>()?;
        if old.is_empty() {
            return Ok(0);
        }
        let mut deleted = 0usize;
        for chunk in old.chunks(500) {
            let tx = db.transaction()?;
            {
                let mut st = tx.prepare_cached("DELETE FROM cache WHERE k = ?1 AND at < ?2")?;
                for k in chunk {
                    deleted += st.execute(params![k, cutoff])?;
                }
            }
            tx.commit()?;
        }
        Ok(deleted)
    }

    #[cfg(test)]
    pub fn memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(db: Connection) -> Result<Self> {
        db.busy_timeout(std::time::Duration::from_millis(500))?;
        db.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;
             CREATE TABLE IF NOT EXISTS history(
               id INTEGER PRIMARY KEY, fp INTEGER NOT NULL, project TEXT NOT NULL, sql TEXT NOT NULL,
               at INTEGER NOT NULL, ms INTEGER, bytes INTEGER, rows INTEGER, error TEXT,
               runs INTEGER NOT NULL DEFAULT 1, starred INTEGER NOT NULL DEFAULT 0, name TEXT,
               UNIQUE(fp, project));
             CREATE INDEX IF NOT EXISTS history_at ON history(at DESC);
             CREATE INDEX IF NOT EXISTS history_starred ON history(starred, at DESC);
             CREATE TABLE IF NOT EXISTS spend(job TEXT PRIMARY KEY, at INTEGER NOT NULL, bytes INTEGER NOT NULL);
             CREATE INDEX IF NOT EXISTS spend_at ON spend(at);
             CREATE TABLE IF NOT EXISTS tabs(pos INTEGER PRIMARY KEY, title TEXT, sql TEXT, cursor INTEGER, project TEXT);
             CREATE TABLE IF NOT EXISTS kv(k TEXT PRIMARY KEY, v TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS cache(k TEXT PRIMARY KEY, v TEXT NOT NULL, at INTEGER NOT NULL);
             CREATE INDEX IF NOT EXISTS cache_at ON cache(at);",
        )?;
        let mut s = Self { db, path: None };
        s.migrate()?;
        Ok(s)
    }

    /// Applies ordered schema migrations tracked by SQLite's `PRAGMA user_version`.
    fn migrate(&mut self) -> Result<()> {
        let mut ver: i64 = self.db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if ver > SCHEMA_VERSION {
            anyhow::bail!(
                "bqx.db schema version ({ver}) is newer than this binary supports ({SCHEMA_VERSION}). Run `bqx update`."
            );
        }
        if ver < 1 {
            // Recompute history fingerprints from legacy DefaultHasher to stable FNV-1a,
            // merging any entries that now collide on (fp, project).
            let rows: Vec<HistoryItem> = {
                let mut st = self.db.prepare(
                    "SELECT id,sql,project,at,ms,bytes,rows,error,runs,starred,name FROM history ORDER BY at ASC",
                )?;
                let mapped = st.query_map([], |r| {
                    Ok(HistoryItem {
                        id: r.get(0)?,
                        sql: r.get(1)?,
                        project: r.get(2)?,
                        at: r.get(3)?,
                        ms: r.get::<_, Option<i64>>(4)?.unwrap_or(-1),
                        bytes: r.get::<_, Option<i64>>(5)?.unwrap_or(0),
                        rows: r.get::<_, Option<i64>>(6)?.unwrap_or(-1),
                        error: r.get(7)?,
                        runs: r.get(8)?,
                        starred: r.get(9)?,
                        name: r.get(10)?,
                        from_bqx: false,
                    })
                })?;
                mapped.collect::<Result<_, _>>()?
            };
            let tx = self.db.transaction()?;
            if !rows.is_empty() {
                tx.execute("DELETE FROM history", [])?;
                for h in &rows {
                    tx.execute(
                        "INSERT INTO history(fp,project,sql,at,ms,bytes,rows,error,runs,starred,name)
                         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)
                         ON CONFLICT(fp,project) DO UPDATE SET
                           sql=CASE WHEN excluded.at >= history.at THEN excluded.sql ELSE history.sql END,
                           at=MAX(history.at, excluded.at),
                           ms=CASE WHEN excluded.at >= history.at THEN excluded.ms ELSE history.ms END,
                           bytes=CASE WHEN excluded.at >= history.at THEN excluded.bytes ELSE history.bytes END,
                           rows=CASE WHEN excluded.at >= history.at THEN excluded.rows ELSE history.rows END,
                           error=CASE WHEN excluded.at >= history.at THEN excluded.error ELSE history.error END,
                           runs=history.runs + excluded.runs,
                           starred=MAX(history.starred, excluded.starred),
                           name=COALESCE(excluded.name, history.name)",
                        params![
                            fingerprint(&h.sql),
                            h.project,
                            h.sql.trim(),
                            h.at,
                            h.ms,
                            h.bytes,
                            h.rows,
                            h.error,
                            h.runs,
                            h.starred,
                            h.name
                        ],
                    )?;
                }
            }
            tx.execute("PRAGMA user_version = 1", [])?;
            tx.commit()?;
            ver = 1;
        }
        if ver < 2 {
            let tx = self.db.transaction()?;
            tx.execute_batch(
                "CREATE TABLE IF NOT EXISTS workspaces(
                   name TEXT PRIMARY KEY,
                   project TEXT NOT NULL DEFAULT '',
                   active_tab INTEGER NOT NULL DEFAULT 0,
                   updated_at INTEGER NOT NULL DEFAULT 0
                 );
                 CREATE TABLE IF NOT EXISTS workspace_tabs(
                   workspace TEXT NOT NULL,
                   pos INTEGER NOT NULL,
                   kind TEXT NOT NULL DEFAULT 'query',
                   title TEXT NOT NULL,
                   sql TEXT NOT NULL DEFAULT '',
                   cursor INTEGER NOT NULL DEFAULT 0,
                   project TEXT NOT NULL DEFAULT '',
                   path TEXT NOT NULL DEFAULT '',
                   PRIMARY KEY (workspace, pos)
                 );",
            )?;
            // Seed the `"default"` workspace from any existing v1 `tabs` rows so
            // upgrading users keep every open tab seamlessly.
            let legacy_count: i64 = tx.query_row("SELECT COUNT(*) FROM tabs", [], |r| r.get(0)).unwrap_or(0);
            if legacy_count > 0 {
                let active_tab: i64 = tx
                    .query_row("SELECT v FROM kv WHERE k='active_tab'", [], |r| r.get::<_, String>(0))
                    .ok()
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0);
                let first_proj: String = tx
                    .query_row("SELECT COALESCE(project, '') FROM tabs ORDER BY pos LIMIT 1", [], |r| r.get(0))
                    .unwrap_or_default();
                tx.execute(
                    "INSERT OR IGNORE INTO workspaces(name, project, active_tab, updated_at) VALUES('default', ?1, ?2, ?3)",
                    params![first_proj, active_tab, crate::util::now_ms()],
                )?;
                tx.execute(
                    "INSERT OR IGNORE INTO workspace_tabs(workspace, pos, kind, title, sql, cursor, project, path)
                     SELECT 'default', pos, 'query', COALESCE(title, ''), COALESCE(sql, ''), COALESCE(cursor, 0), COALESCE(project, ''), ''
                     FROM tabs ORDER BY pos",
                    [],
                )?;
            }
            tx.execute("PRAGMA user_version = 2", [])?;
            tx.commit()?;
            ver = 2;
        }
        if ver < 3 {
            let tx = self.db.transaction()?;
            // Persist per-tab multi-turn AI threads alongside workspace tabs.
            let has_col: bool = tx
                .prepare("PRAGMA table_info(workspace_tabs)")
                .and_then(|mut st| {
                    let cols = st.query_map([], |r| r.get::<_, String>(1))?.collect::<Result<Vec<_>, _>>()?;
                    Ok(cols.iter().any(|c| c == "ai_thread"))
                })
                .unwrap_or(false);
            if !has_col {
                tx.execute("ALTER TABLE workspace_tabs ADD COLUMN ai_thread TEXT NOT NULL DEFAULT ''", [])?;
            }
            tx.execute("PRAGMA user_version = 3", [])?;
            tx.commit()?;
            ver = 3;
        }
        if ver < 4 {
            let tx = self.db.transaction()?;
            // Track whether each history entry originated from `bqx` vs external
            // sources (Google Sheets, scheduled queries, BigQuery web console).
            let has_col: bool = tx
                .prepare("PRAGMA table_info(history)")
                .and_then(|mut st| {
                    let cols = st.query_map([], |r| r.get::<_, String>(1))?.collect::<Result<Vec<_>, _>>()?;
                    Ok(cols.iter().any(|c| c == "from_bqx"))
                })
                .unwrap_or(false);
            if !has_col {
                tx.execute("ALTER TABLE history ADD COLUMN from_bqx INTEGER NOT NULL DEFAULT 0", [])?;
                // Existing locally run entries with rows >= 0 or starred/named came from bqx.
                tx.execute("UPDATE history SET from_bqx = 1 WHERE rows >= 0 OR starred = 1 OR name IS NOT NULL", [])?;
            }
            tx.execute(&format!("PRAGMA user_version = {SCHEMA_VERSION}"), [])?;
            tx.commit()?;
            ver = SCHEMA_VERSION;
        }
        let _ = ver;
        Ok(())
    }

    /// Records a run and returns its history row id. `imported` rows come from
    /// BigQuery's own job list: they must not overwrite a newer local entry or
    /// inflate its run count.
    pub fn record(&self, h: &HistoryItem, imported: bool) -> Result<i64> {
        let from_bqx = if imported { i64::from(h.from_bqx) } else { 1 };
        let fp = fingerprint(&h.sql);
        if imported {
            let sql = "INSERT INTO history(fp,project,sql,at,ms,bytes,rows,error,from_bqx) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)
             ON CONFLICT(fp,project) DO UPDATE SET
               at=CASE WHEN excluded.at > history.at THEN excluded.at ELSE history.at END,
               ms=CASE WHEN excluded.at > history.at THEN excluded.ms ELSE history.ms END,
               bytes=CASE WHEN excluded.at > history.at THEN excluded.bytes ELSE history.bytes END,
               error=CASE WHEN excluded.at > history.at THEN excluded.error ELSE history.error END,
               from_bqx=MAX(history.from_bqx, excluded.from_bqx)";
            self.db
                .prepare_cached(sql)?
                .execute(params![fp, h.project, h.sql.trim(), h.at, h.ms, h.bytes, h.rows, h.error, from_bqx])?;
            return Ok(0);
        }
        let sql = "INSERT INTO history(fp,project,sql,at,ms,bytes,rows,error,from_bqx) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)
             ON CONFLICT(fp,project) DO UPDATE SET sql=excluded.sql, at=excluded.at, ms=excluded.ms, bytes=excluded.bytes,
             rows=excluded.rows, error=excluded.error, runs=history.runs+1, from_bqx=1
             RETURNING id";
        let id = self
            .db
            .prepare_cached(sql)?
            .query_row(params![fp, h.project, h.sql.trim(), h.at, h.ms, h.bytes, h.rows, h.error, from_bqx], |r| r.get(0))?;
        Ok(id)
    }

    /// Adds jobs from BigQuery's own list, and `(job, at, bytes)` that they
    /// cost, all at once. Returns how the queries are stored now.
    pub fn import(&mut self, items: &[HistoryItem], spend: &[(String, i64, i64)]) -> Result<Vec<HistoryItem>> {
        let tx = self.db.unchecked_transaction()?;
        for (job, at, bytes) in spend {
            self.add_spend(job, *at, *bytes)?;
        }
        let mut out = Vec::with_capacity(items.len());
        let mut upsert = self.db.prepare_cached(&format!(
            "INSERT INTO history(fp,project,sql,at,ms,bytes,rows,error,from_bqx) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)
             ON CONFLICT(fp,project) DO UPDATE SET
               at=CASE WHEN excluded.at > history.at THEN excluded.at ELSE history.at END,
               ms=CASE WHEN excluded.at > history.at THEN excluded.ms ELSE history.ms END,
               bytes=CASE WHEN excluded.at > history.at THEN excluded.bytes ELSE history.bytes END,
               error=CASE WHEN excluded.at > history.at THEN excluded.error ELSE history.error END,
               from_bqx=MAX(history.from_bqx, excluded.from_bqx)
             RETURNING {COLUMNS}"
        ))?;
        for i in items {
            let fp = fingerprint(&i.sql);
            let from_bqx = i64::from(i.from_bqx);
            out.push(upsert.query_row(
                params![fp, i.project, i.sql.trim(), i.at, i.ms, i.bytes, i.rows, i.error, from_bqx],
                read_item,
            )?);
        }
        drop(upsert);
        tx.commit()?;
        Ok(out)
    }

    pub fn history(&self) -> Result<Vec<HistoryItem>> {
        Self::read_history(
            &self.db,
            "starred=1 OR at >= ifnull((SELECT at FROM history ORDER BY at DESC LIMIT 1 OFFSET ?1), 0)",
            99_999,
        )
    }

    /// The newest `n` entries and all starred ones, without looking at the rest.
    pub fn history_head(&self, n: usize) -> Result<Vec<HistoryItem>> {
        Self::read_history(
            &self.db,
            "id IN (SELECT id FROM history WHERE starred=1 UNION SELECT id FROM (SELECT id FROM history ORDER BY at DESC LIMIT ?1))",
            n as i64,
        )
    }

    /// `history` on a connection of its own, for a background thread.
    pub fn history_readonly(path: &std::path::Path) -> Result<Vec<HistoryItem>> {
        Self { db: Self::readonly(path)?, path: None }.history()
    }

    fn read_history(db: &Connection, which: &str, n: i64) -> Result<Vec<HistoryItem>> {
        let mut st = db.prepare_cached(&format!(
            "SELECT {COLUMNS} FROM history WHERE {which} ORDER BY at DESC"
        ))?;
        let rows = st.query_map([n], read_item)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn star(&self, id: i64, on: bool) -> Result<()> {
        self.db.prepare_cached("UPDATE history SET starred=?2 WHERE id=?1")?.execute(params![id, on])?;
        Ok(())
    }

    /// How many queries are remembered, without reading them.
    pub fn history_len(&self) -> i64 {
        self.db.query_row("SELECT count(*) FROM history", [], |r| r.get(0)).unwrap_or(0)
    }

    pub fn delete(&self, id: i64) -> Result<()> {
        self.db.prepare_cached("DELETE FROM history WHERE id=?1")?.execute([id])?;
        Ok(())
    }

    /// Saves a query under a name (starred), creating the entry if it never ran.
    /// Names a query, and gives back what is known about it.
    pub fn save_named(&self, project: &str, sql: &str, name: &str) -> Result<HistoryItem> {
        let mut st = self.db.prepare_cached(&format!(
            "INSERT INTO history(fp,project,sql,at,runs,starred,name,from_bqx) VALUES(?1,?2,?3,?4,0,1,?5,1)
             ON CONFLICT(fp,project) DO UPDATE SET name=excluded.name, starred=1, from_bqx=1 RETURNING {COLUMNS}"
        ))?;
        Ok(st.query_row(params![fingerprint(sql), project, sql.trim(), crate::util::now_ms(), name], read_item)?)
    }

    pub fn add_spend(&self, job: &str, at: i64, bytes: i64) -> Result<()> {
        self.db.prepare_cached("INSERT OR REPLACE INTO spend VALUES(?1,?2,?3)")?.execute(params![job, at, bytes])?;
        Ok(())
    }

    pub fn spend_since(&self, at: i64) -> i64 {
        self.db
            .prepare_cached("SELECT COALESCE(SUM(bytes),0) FROM spend WHERE at>=?1")
            .and_then(|mut st| st.query_row([at], |r| r.get(0)))
            .unwrap_or(0)
    }

    #[cfg(test)]
    pub fn save_tabs(&mut self, tabs: &[SavedTab], active: usize) -> Result<()> {
        let tx = self.db.transaction()?;
        tx.execute("DELETE FROM tabs", [])?;
        for (i, t) in tabs.iter().enumerate() {
            tx.execute(
                "INSERT INTO tabs VALUES(?1,?2,?3,?4,?5)",
                params![i as i64, t.title, t.sql, t.cursor as i64, t.project],
            )?;
        }
        tx.execute("INSERT OR REPLACE INTO kv VALUES('active_tab',?1)", [active.to_string()])?;
        tx.commit()?;
        Ok(())
    }

    pub fn tabs(&self) -> Result<(Vec<SavedTab>, usize)> {
        let mut st = self.db.prepare("SELECT title,sql,cursor,project FROM tabs ORDER BY pos")?;
        let v = st
            .query_map([], |r| {
                Ok(SavedTab {
                    title: r.get(0)?,
                    sql: r.get(1)?,
                    cursor: r.get::<_, i64>(2)? as usize,
                    project: r.get(3)?,
                    kind: "query".into(),
                    path: String::new(),
                    ai_thread: String::new(),
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let a = self.get("active_tab").and_then(|s| s.parse().ok()).unwrap_or(0);
        Ok((v, a))
    }

    // ---- Named Workspaces / Tab Groups ---------------------------------

    pub fn active_workspace(&self) -> String {
        self.get("active_workspace").filter(|s| !s.trim().is_empty()).unwrap_or_else(|| "default".into())
    }

    pub fn set_active_workspace(&self, name: &str) {
        self.set("active_workspace", name);
    }

    /// One file for each workspace, named so that any name will do.
    fn seat_file(&self, name: &str) -> Option<std::path::PathBuf> {
        let hex: String = name.bytes().map(|b| format!("{b:02x}")).collect();
        // File names end at 255 bytes.
        let hex = if hex.len() > 200 { format!("{:x}", fingerprint(name)) } else { hex };
        Some(self.path()?.with_file_name("open").join(hex))
    }

    /// Sits down in a workspace, and says whether no other window is there.
    pub fn sit(&self, name: &str) -> (Seat, bool) {
        let file = self.seat_file(name).and_then(|p| {
            std::fs::create_dir_all(p.parent()?).ok()?;
            File::options().create(true).append(true).open(p).ok()
        });
        let alone = file.as_ref().is_none_or(Seat::take);
        (Seat(file), alone)
    }

    /// Whether a window is in this workspace, this one included.
    pub fn taken(&self, name: &str) -> bool {
        self.seat_file(name).and_then(|p| File::open(p).ok()).is_some_and(|f| matches!(f.try_lock(), Err(TryLockError::WouldBlock)))
    }

    /// The workspace for a new window: `wanted`, or if another window is there,
    /// the first free one of "wanted 2", "wanted 3" and so on.
    pub fn sit_alone(&self, wanted: &str) -> (String, Seat) {
        if let (seat, true) = self.sit(wanted) {
            return (wanted.into(), seat);
        }
        // "default 2" is followed by "default 3", but "report 2026" is a name.
        let base = wanted.rsplit_once(' ').filter(|(_, n)| n.parse().is_ok_and(|n: u32| n < 100)).map_or(wanted, |(b, _)| b);
        let free = |n| {
            let name = format!("{base} {n}");
            let (seat, alone) = self.sit(&name);
            alone.then_some((name, seat))
        };
        (2..).find_map(free).expect("numbers do not end")
    }

    pub fn list_workspaces(&self) -> Result<Vec<WorkspaceInfo>> {
        let mut st = self.db.prepare(
            "SELECT w.name, w.project, w.active_tab, w.updated_at,
                    COALESCE(SUM(CASE WHEN t.kind = 'dashboard' THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN t.kind != 'dashboard' THEN 1 ELSE 0 END), 0)
             FROM workspaces w
             LEFT JOIN workspace_tabs t ON t.workspace = w.name
             GROUP BY w.name, w.project, w.active_tab, w.updated_at
             ORDER BY CASE WHEN w.name = 'default' THEN 0 ELSE 1 END, w.updated_at DESC, w.name ASC",
        )?;
        let rows = st
            .query_map([], |r| {
                Ok(WorkspaceInfo {
                    name: r.get(0)?,
                    project: r.get(1)?,
                    active_tab: r.get::<_, i64>(2)?.max(0) as usize,
                    updated_at: r.get(3)?,
                    dashboard_tabs: r.get::<_, i64>(4)?.max(0) as usize,
                    query_tabs: r.get::<_, i64>(5)?.max(0) as usize,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// With `remember`, the next window starts in this workspace.
    pub fn save_workspace(&mut self, name: &str, project: &str, tabs: &[SavedTab], active: usize, remember: bool) -> Result<()> {
        let tx = self.db.transaction()?;
        let now = crate::util::now_ms();
        tx.execute(
            "INSERT INTO workspaces(name, project, active_tab, updated_at) VALUES(?1, ?2, ?3, ?4)
             ON CONFLICT(name) DO UPDATE SET project=excluded.project, active_tab=excluded.active_tab, updated_at=excluded.updated_at",
            params![name, project, active as i64, now],
        )?;
        // Runs a second after every edit, so tabs that did not change are left
        // alone: 40 long ones would be megabytes to write each time.
        {
            let mut put = tx.prepare_cached(
                "INSERT INTO workspace_tabs(workspace, pos, kind, title, sql, cursor, project, path, ai_thread)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT(workspace, pos) DO UPDATE SET kind=excluded.kind, title=excluded.title, sql=excluded.sql,
                   cursor=excluded.cursor, project=excluded.project, path=excluded.path, ai_thread=excluded.ai_thread
                 WHERE (kind, title, sql, cursor, project, path, ai_thread) IS NOT
                   (excluded.kind, excluded.title, excluded.sql, excluded.cursor, excluded.project, excluded.path, excluded.ai_thread)",
            )?;
            for (i, t) in tabs.iter().enumerate() {
                let kind = if t.kind.is_empty() { "query" } else { t.kind.as_str() };
                put.execute(params![name, i as i64, kind, t.title, t.sql, t.cursor as i64, t.project, t.path, t.ai_thread])?;
            }
        }
        tx.execute("DELETE FROM workspace_tabs WHERE workspace=?1 AND pos>=?2", params![name, tabs.len() as i64])?;
        if remember {
            tx.execute("INSERT OR REPLACE INTO kv VALUES('active_workspace', ?1)", [name])?;
        }
        if name == "default" {
            let queries: Vec<&SavedTab> = tabs.iter().filter(|t| t.kind != "dashboard").collect();
            {
                let mut put = tx.prepare_cached(
                    "INSERT INTO tabs(pos, title, sql, cursor, project) VALUES(?1,?2,?3,?4,?5)
                     ON CONFLICT(pos) DO UPDATE SET title=excluded.title, sql=excluded.sql, cursor=excluded.cursor, project=excluded.project
                     WHERE (title, sql, cursor, project) IS NOT (excluded.title, excluded.sql, excluded.cursor, excluded.project)",
                )?;
                for (i, t) in queries.iter().enumerate() {
                    put.execute(params![i as i64, t.title, t.sql, t.cursor as i64, t.project])?;
                }
            }
            tx.execute("DELETE FROM tabs WHERE pos>=?1", [queries.len() as i64])?;
            tx.execute("INSERT OR REPLACE INTO kv VALUES('active_tab', ?1)", [active.to_string()])?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn load_workspace(&self, name: &str) -> Result<(String, Vec<SavedTab>, usize)> {
        let meta: Option<(String, usize)> = self
            .db
            .query_row("SELECT project, active_tab FROM workspaces WHERE name=?1", [name], |r| {
                Ok((r.get(0)?, r.get::<_, i64>(1)?.max(0) as usize))
            })
            .ok();
        let Some((project, active)) = meta else {
            return Ok((String::new(), vec![], 0));
        };
        let mut st = self
            .db
            .prepare("SELECT kind, title, sql, cursor, project, path, ai_thread FROM workspace_tabs WHERE workspace=?1 ORDER BY pos")?;
        let tabs = st
            .query_map([name], |r| {
                Ok(SavedTab {
                    kind: r.get(0)?,
                    title: r.get(1)?,
                    sql: r.get(2)?,
                    cursor: r.get::<_, i64>(3)?.max(0) as usize,
                    project: r.get(4)?,
                    path: r.get(5)?,
                    ai_thread: r.get(6)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok((project, tabs, active))
    }

    pub fn rename_workspace(&mut self, old: &str, new: &str) -> Result<()> {
        if old == new || new.trim().is_empty() {
            return Ok(());
        }
        let tx = self.db.transaction()?;
        tx.execute("UPDATE workspaces SET name=?2, updated_at=?3 WHERE name=?1", params![old, new, crate::util::now_ms()])?;
        tx.execute("UPDATE workspace_tabs SET workspace=?2 WHERE workspace=?1", params![old, new])?;
        let cur: Option<String> = tx.query_row("SELECT v FROM kv WHERE k='active_workspace'", [], |r| r.get(0)).ok();
        if cur.as_deref() == Some(old) {
            tx.execute("INSERT OR REPLACE INTO kv VALUES('active_workspace', ?1)", [new])?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn delete_workspace(&mut self, name: &str) -> Result<()> {
        let tx = self.db.transaction()?;
        tx.execute("DELETE FROM workspace_tabs WHERE workspace=?1", [name])?;
        tx.execute("DELETE FROM workspaces WHERE name=?1", [name])?;
        tx.commit()?;
        Ok(())
    }

    pub fn get(&self, k: &str) -> Option<String> {
        self.db.prepare_cached("SELECT v FROM kv WHERE k=?1").ok()?.query_row([k], |r| r.get(0)).ok()
    }

    pub fn set(&self, k: &str, v: &str) {
        if let Ok(mut st) = self.db.prepare_cached("INSERT OR REPLACE INTO kv VALUES(?1,?2)") {
            let _ = st.execute([k, v]);
        }
    }

    pub fn cache_get<T: serde::de::DeserializeOwned>(&self, k: &str) -> Option<T> {
        let s: String = self.db.prepare_cached("SELECT v FROM cache WHERE k=?1 AND at >= ?2").ok()?.query_row(params![k, cache_cutoff()], |r| r.get(0)).ok()?;
        serde_json::from_str(&s).ok()
    }

    pub fn cache_prefix<T: serde::de::DeserializeOwned + Send>(&self, prefix: &str) -> Vec<T> {
        let Ok(mut st) = self.db.prepare_cached("SELECT v FROM cache WHERE k >= ?1 AND k < ?2 AND at >= ?3") else { return vec![] };
        let hi = format!("{prefix}\u{10FFFF}");
        let Ok(rows) = st.query_map(params![prefix, hi, cache_cutoff()], |r| r.get::<_, String>(0)) else { return vec![] };
        let rows: Vec<String> = rows.flatten().collect();
        // The first frame waits for the tables, and some people have 200,000.
        let size = if rows.iter().map(String::len).sum::<usize>() < 1 << 20 { rows.len() } else { rows.len().div_ceil(64) };
        let read = |part: &[String]| part.iter().filter_map(|s| serde_json::from_str(s).ok()).collect::<Vec<T>>();
        crate::grid::par_map(rows.chunks(size.max(1)).collect(), read).into_iter().flatten().collect()
    }

    pub fn cache_put<T: serde::Serialize>(&self, k: &str, v: &T) {
        if let Ok(s) = serde_json::to_string(v)
            && let Ok(mut st) = self.db.prepare_cached("INSERT OR REPLACE INTO cache VALUES(?1,?2,?3)")
        {
            let _ = st.execute(params![k, s, crate::util::now_ms()]);
        }
    }

    /// Accumulates saved scan bytes (from partition filters, AI optimizations, etc.) into `kv`.
    pub fn record_saving(&self, bytes: u64) -> Result<()> {
        if bytes == 0 {
            return Ok(());
        }
        let cur_b: u64 = self.get("vault_saved_bytes").and_then(|s| s.parse().ok()).unwrap_or(0);
        let cur_n: u64 = self.get("vault_saved_events").and_then(|s| s.parse().ok()).unwrap_or(0);
        self.set("vault_saved_bytes", &cur_b.saturating_add(bytes).to_string());
        self.set("vault_saved_events", &cur_n.saturating_add(1).to_string());
        Ok(())
    }

    /// Increments the count of non-SELECT write operations caught by the read-only guardrail.
    pub fn record_blocked_write(&self) {
        let cur: u64 = self.get("vault_blocked_writes").and_then(|s| s.parse().ok()).unwrap_or(0);
        self.set("vault_blocked_writes", &cur.saturating_add(1).to_string());
    }

    /// Computes local BigQuery Savings Vault & 12-week activity heatmap metrics (`$0` API calls).
    pub fn vault_stats(&self, history: &[HistoryItem], usage: &std::collections::HashMap<crate::bq::types::TableRef, u32>) -> VaultStats {
        let saved_bytes = self.get("vault_saved_bytes").and_then(|s| s.parse().ok()).unwrap_or(0);
        let saved_events = self.get("vault_saved_events").and_then(|s| s.parse().ok()).unwrap_or(0);
        let blocked_writes = self.get("vault_blocked_writes").and_then(|s| s.parse().ok()).unwrap_or(0);

        let mut total_runs = 0u64;
        let mut ok_runs = 0u64;
        let mut scanned_bytes = 0u64;
        let mut streak = 0u64;
        let mut cur_streak = 0u64;
        let mut by_day: std::collections::HashMap<chrono::NaiveDate, u32> = std::collections::HashMap::new();

        // History is newest-first; walk oldest-first for zero-error streak accuracy.
        // Only invoke `localtime_r` (`with_timezone(&Local)`) for entries within the
        // 84-day heatmap window (+2-day timezone margin) instead of all 50k+ rows.
        let today = chrono::Local::now().date_naive();
        let cutoff_84d = crate::util::now_ms().saturating_sub(86 * 86_400_000);
        for h in history.iter().rev() {
            let runs = h.runs.max(1) as u64;
            total_runs += runs;
            if h.error.is_none() {
                ok_runs += runs;
                cur_streak += 1;
                streak = streak.max(cur_streak);
            } else {
                cur_streak = 0;
            }
            if h.bytes > 0 {
                scanned_bytes = scanned_bytes.saturating_add(h.bytes as u64);
            }
            if h.at >= cutoff_84d
                && let Some(dt) = chrono::DateTime::from_timestamp_millis(h.at)
            {
                let d = dt.with_timezone(&chrono::Local).date_naive();
                *by_day.entry(d).or_insert(0) += runs as u32;
            }
        }

        // Build 12-week (84-day) daily counts ending today.
        let mut days = Vec::with_capacity(84);
        for offset in (0..84i64).rev() {
            let d = today - chrono::Duration::days(offset);
            days.push(*by_day.get(&d).unwrap_or(&0));
        }

        let mut top_tables: Vec<(String, usize)> = usage.iter().map(|(k, &v)| (k.full(), v as usize)).collect();
        top_tables.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        top_tables.truncate(4);

        VaultStats {
            saved_bytes,
            saved_events,
            blocked_writes,
            total_runs,
            ok_runs,
            scanned_bytes,
            zero_error_streak: streak,
            days,
            top_tables,
        }
    }
}

/// Local SQLite summary rendered in the BigQuery Savings Vault (`Space u $`).
#[derive(Clone, Debug, Default)]
pub struct VaultStats {
    pub saved_bytes: u64,
    pub saved_events: u64,
    pub blocked_writes: u64,
    pub total_runs: u64,
    pub ok_runs: u64,
    pub scanned_bytes: u64,
    pub zero_error_streak: u64,
    /// Daily query counts for the last 84 days (oldest -> today).
    pub days: Vec<u32>,
    /// Most-queried tables `(table_name, count)`.
    pub top_tables: Vec<(String, usize)>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(sql: &str, at: i64) -> HistoryItem {
        HistoryItem { sql: sql.into(), project: "p".into(), at, ..Default::default() }
    }

    #[test]
    fn history_dedupes_on_whitespace_and_counts_runs() {
        let s = Store::memory().unwrap();
        s.record(&item("select 1", 10), false).unwrap();
        s.record(&item("select\n  1;", 20), false).unwrap();
        s.record(&item("select 2", 15), false).unwrap();
        let h = s.history().unwrap();
        assert_eq!(h.len(), 2);
        assert_eq!((h[0].at, h[0].runs), (20, 2));
    }

    #[test]
    fn old_cache_entries_are_not_used_and_go_away() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path()).unwrap();
        for k in ["tb/old", "tb/new"] {
            s.cache_put(k, &k);
        }
        s.db.execute("UPDATE cache SET at = ?1 WHERE k = 'tb/old'", [cache_cutoff() - 1000]).unwrap();
        // Opening again reads nothing of the cache, so the old entry is still there, but not to be seen.
        let s = Store::open(dir.path()).unwrap();
        let count = || s.db.query_row("SELECT count(*) FROM cache", [], |r| r.get::<_, i64>(0)).unwrap();
        assert_eq!((count(), s.cache_get::<String>("tb/old")), (2, None));
        assert_eq!(s.cache_prefix::<String>("tb/"), ["tb/new"]);
        assert_eq!(Store::cache_prefix_readonly::<String>(s.path().unwrap(), "tb/"), ["tb/new"]);
        assert_eq!(Store::prune_cache(s.path().unwrap()).unwrap(), 1);
        assert_eq!((count(), s.cache_get::<String>("tb/new").as_deref()), (1, Some("tb/new")));
    }

    #[test]
    fn import_never_overwrites_newer_local_runs() {
        let mut s = Store::memory().unwrap();
        s.record(&item("select 1", 50), false).unwrap();
        let v = s.import(&[item("select 1", 40), item("select 3", 5)], &[("j".into(), 7, 3)]).unwrap();
        assert_eq!((v[0].at, v[1].at, s.spend_since(0)), (50, 5, 3), "hands back what is stored");
        let h = s.history().unwrap();
        assert_eq!(h.len(), 2);
        assert_eq!((h[0].at, h[0].runs), (50, 1));
    }

    #[test]
    fn tabs_round_trip() {
        let mut s = Store::memory().unwrap();
        let t = SavedTab { title: "a".into(), sql: "select 1".into(), cursor: 3, project: "p".into(), ..Default::default() };
        s.save_tabs(&[t.clone(), t], 1).unwrap();
        let (v, a) = s.tabs().unwrap();
        assert_eq!((v.len(), a, v[0].cursor), (2, 1, 3));
    }

    #[test]
    fn workspaces_save_load_rename_delete_and_migrate_legacy_tabs() {
        let mut s = Store::memory().unwrap();
        let q1 = SavedTab { title: "orders".into(), sql: "SELECT 1".into(), cursor: 4, project: "prod".into(), kind: "query".into(), path: String::new(), ai_thread: String::new() };
        let d1 = SavedTab { title: "Q4 Board".into(), sql: String::new(), cursor: 0, project: "prod".into(), kind: "dashboard".into(), path: "/tmp/q4.toml".into(), ai_thread: String::new() };
        s.save_workspace("q4-board", "prod", &[q1, d1], 1, true).unwrap();
        s.save_workspace("checkout-bug", "stg", &[SavedTab { title: "repro".into(), sql: "SELECT 2".into(), cursor: 0, project: "stg".into(), kind: "query".into(), path: String::new(), ai_thread: String::new() }], 0, true).unwrap();

        let list = s.list_workspaces().unwrap();
        assert_eq!(list.len(), 2);
        let q4 = list.iter().find(|w| w.name == "q4-board").unwrap();
        assert_eq!((q4.project.as_str(), q4.query_tabs, q4.dashboard_tabs, q4.active_tab), ("prod", 1, 1, 1));

        let (proj, tabs, act) = s.load_workspace("q4-board").unwrap();
        assert_eq!((proj.as_str(), tabs.len(), act), ("prod", 2, 1));
        assert_eq!((tabs[1].kind.as_str(), tabs[1].path.as_str()), ("dashboard", "/tmp/q4.toml"));

        s.rename_workspace("checkout-bug", "checkout-fix").unwrap();
        assert_eq!(s.active_workspace(), "checkout-fix");
        s.delete_workspace("checkout-fix").unwrap();
        assert_eq!(s.list_workspaces().unwrap().len(), 1);
    }

    #[test]
    fn saving_tabs_again_writes_only_what_changed() {
        let mut s = Store::memory().unwrap();
        let tab = |sql: &str, kind: &str| SavedTab { title: "t".into(), sql: sql.into(), project: "p".into(), kind: kind.into(), ..Default::default() };
        let mut save = |tabs: &[SavedTab]| {
            let was = s.db.total_changes();
            s.save_workspace("default", "p", tabs, 0, true).unwrap();
            let sql = |v: Vec<SavedTab>| v.into_iter().map(|t| t.sql).collect::<Vec<_>>();
            (s.db.total_changes() - was, sql(s.load_workspace("default").unwrap().1), sql(s.tabs().unwrap().0))
        };
        // The workspace itself and which tab is active are three more rows.
        assert_eq!(save(&[tab("a", "query"), tab("", "dashboard"), tab("b", "query")]).0, 3 + 5);
        assert_eq!(save(&[tab("a", "query"), tab("", "dashboard"), tab("b", "query")]).0, 3);
        let v = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(save(&[tab("a", "query"), tab("", "dashboard"), tab("c", "query")]), (3 + 2, v(&["a", "", "c"]), v(&["a", "c"])));
        assert_eq!(save(&[tab("c", "query")]), (3 + 2 + 2 + 1, v(&["c"]), v(&["c"])), "closed tabs go");
    }

    #[test]
    fn fingerprint_is_deterministic_and_v0_migrates_to_v1() {
        assert_eq!(fingerprint("select 1"), fingerprint("select\n  1;"));
        // Constant FNV-1a vector so future toolchains never drift silently.
        assert_eq!(fingerprint("select 1"), 214_897_735_614_764_786);
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE history(
               id INTEGER PRIMARY KEY, fp INTEGER NOT NULL, project TEXT NOT NULL, sql TEXT NOT NULL,
               at INTEGER NOT NULL, ms INTEGER, bytes INTEGER, rows INTEGER, error TEXT,
               runs INTEGER NOT NULL DEFAULT 1, starred INTEGER NOT NULL DEFAULT 0, name TEXT,
               UNIQUE(fp, project));
             INSERT INTO history(fp,project,sql,at,runs,starred,name) VALUES(111,'p','select 1',10,2,1,'keep');
             INSERT INTO history(fp,project,sql,at,runs,starred,name) VALUES(222,'p','select  1;',20,3,0,NULL);",
        )
        .unwrap();
        let s = Store::init(db).unwrap();
        let ver: i64 = s.db.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(ver, SCHEMA_VERSION);
        let h = s.history().unwrap();
        assert_eq!(h.len(), 1);
        assert_eq!((h[0].at, h[0].runs, h[0].starred, h[0].name.as_deref()), (20, 5, true, Some("keep")));
    }
}

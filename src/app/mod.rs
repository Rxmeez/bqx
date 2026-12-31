//! Application state and the single-threaded update loop. Background tasks run
//! on tokio and report back through `Msg`; nothing here ever blocks on I/O.
pub mod action;
pub mod ai_chat;
pub mod ai_dash;
pub mod ai_data;
pub mod ai_usage;
pub mod cell_view;
pub mod chart;
pub mod compare;
pub mod dashboard;
pub mod facet;
pub mod keys;
pub mod materialize;
pub mod mouse;
pub mod next;
pub mod notes;
pub mod overlay;
pub mod saver;
pub mod script;
pub mod settings;
pub mod setup;
pub mod slice;
pub mod state;
pub mod tutorial;
pub mod versus;
pub mod web;
mod work;
pub mod workspace;
#[cfg(test)]
mod e2e;

use crate::ai::Ai;
use crate::bq::client::{FirstPage, Source};
use crate::bq::Client;
use crate::bq::types::*;
use crate::catalog::{self, Catalog};
use crate::config::Config;
use crate::editor::{Editor, vim};
use crate::grid::frame::Frame;
use crate::grid::sheet::{Kind, Sheet};
use crate::sql;
use crate::store::{HistoryItem, SavedTab, Store};
use crate::ui::fx::{Fx, What};
use crate::ui::theme::{self, Theme};
use crate::util;
pub use action::Action;
use anyhow::Result;
use overlay::Overlay;
use ratatui::crossterm::event::Event;
use state::*;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

pub enum Msg {
    Input(Event),
    Projects(Result<Vec<String>>),
    Datasets(String, Result<Vec<Dataset>>),
    Tables(String, String, Result<Vec<TableItem>>),
    Table(TableRef, Result<TableInfo>),
    Dry { tab: u64, key: u64, offset: usize, res: Result<DryRun> },
    Started { tab: u64, run: u64, job: JobId },
    Progress { tab: u64, run: u64, job: Job },
    First { tab: u64, run: u64, job: JobId, res: Result<FirstPage> },
    Rows { tab: u64, gen_id: u64, start: u64, reset: bool, res: Result<(Frame, u64)>, last: bool },
    JobInfo { tab: u64, run: u64, job: Job },
    Jobs { tab: u64, gen_id: u64, append: bool, res: Result<(Vec<Job>, Option<String>)> },
    JobDetail { tab: u64, job: Job },
    Imported(String, Vec<Job>),
    ImportDone(String, i64),
    Ghost { tab: u64, version: u64, cur: usize, text: String },
    /// Names of the models at an address.
    /// What the server at this address has, or `None` when none answers.
    Models(String, Option<Vec<String>>),
    /// The config file was saved.
    ConfigChanged,
    /// The next piece of what the model is writing.
    AiText { id: u64, text: String },
    /// Live thinking/reasoning delta streamed by the model.
    AiThink { id: u64, text: String },
    /// Grounded tables & `.bqx/context.md` indicator ready for the AI prompt.
    AiGrounded { id: u64, tables: Vec<String>, has_context: bool, notes: usize },
    /// A note was written, or could not be. `from` is the proposal it came from.
    NoteSaved { from: Option<(u64, crate::knowledge::Fact)>, note: String, res: Result<std::path::PathBuf> },
    /// All notes, to be listed.
    Notes(Arc<crate::knowledge::Bundle>),
    /// What a draft has got to, with the error it is about.
    AiStep { id: u64, step: String, why: Option<String> },
    Derived { tab: u64, id: u64, sheet: Option<Box<crate::grid::sheet::Sheet>> },
    /// A step of the AI with data, first as it starts and then as it went.
    AiAct { id: u64, at: usize, act: AiAct },
    /// The rows of a query of the AI, before the step says that it is done.
    AiRows(AiRows),
    /// The same, read again for the tab of a step; `run` is what the tab had run.
    AiStepRows { tab: u64, run: u64, act: Box<AiAct>, res: Result<FirstPage> },
    AiAllow { id: u64, ask: ai_data::Ask },
    /// The query the AI runs in BigQuery.
    AiJob { id: u64, job: Option<JobId> },
    AiBill(Box<Job>),
    /// The profile of a column with many rows. `id` is the grid's `gen_id`.
    Profiled { tab: u64, id: u64, key: ProfileKey, profile: crate::grid::ops::Profile },
    /// The rows of a local file.
    Opened { tab: u64, res: Result<Box<crate::grid::sheet::Sheet>> },
    /// Ideas for a cheaper query that dry runs confirmed.
    Savings { of: (u64, usize), list: Vec<saver::Saving>, sizes: HashMap<TableRef, Vec<(String, u64)>> },
    /// Columns or price of a comparison made by BigQuery.
    Versus { key: u64, res: versus::VersusMsg },
    /// Two results compared, and whether loading the rest of one failed.
    Compared { tab: u64, id: u64, res: Result<Box<crate::grid::sheet::Sheet>, String>, failed: bool },
    /// `note` says what a draft assumes about the data.
    AiUsage { list: Vec<(crate::ai::Provider, Option<crate::ai::Usage>)>, all: bool },
    AiDone { id: u64, res: Result<String>, sql: bool, bad: bool, note: (String, bool) },
    /// Completed turn in a query tab's multi-turn AI bottom pane.
    AiChatDone { id: u64, res: Result<Box<ai_chat::AiChatResult>> },
    /// Values that short text columns hold, from the free preview.
    Samples(TableRef, Vec<crate::values::Column>),
    Preview { r: TableRef, res: Result<(Frame, u64)>, gen_id: u64 },
    ExportProgress(u64, u64, u64),
    Toast(Tone, String),
    /// Bytes the suggested edit would scan, or `None` when it is invalid.
    NextProof { key: u64, bytes: Option<u64> },
    /// The statement for a grid operation and the bytes it would scan.
    Priced { tab: u64, key: u64, res: Result<(String, u64)> },
    SliceJob { tab: u64, key: u64, job: JobId },
    Sliced { tab: u64, key: u64, res: Result<(JobId, FirstPage)> },
    /// Sizes of a project's tables, and its datasets when they were unknown.
    Sizes { project: String, datasets: Option<Vec<Dataset>>, rows: Vec<(String, TableItem)> },
    ExportDone(u64, Result<(std::path::PathBuf, u64)>),
    /// Dry run result for materializing a query/slice into a BigQuery table.
    SaveTablePriced { key: u64, res: Result<(String, u64)> },
    /// Materialize-to-table job completed.
    Materialized { dest: TableRef, res: Result<Job> },
    /// Child jobs of a multi-statement BigQuery SCRIPT.
    ChildJobs { tab: u64, run: u64, res: Result<Vec<Job>> },
    /// First page of a selected script child job.
    ChildResult { tab: u64, run: u64, idx: usize, job: Job, res: Result<FirstPage> },
    /// Dry run for one widget on a dashboard.
    DashDry { tab: u64, key: u64, res: Result<DryRun> },
    /// Execution result for one widget on a dashboard.
    DashResult { tab: u64, run_id: u64, took: i64, res: Result<(JobId, FirstPage)> },
    /// Live preview result inside the Widget Studio.
    StudioPreview { run_id: u64, res: Result<FirstPage> },
    /// Dropdown choices fetched by `options_sql` for a dashboard filter.
    DashFilterOptions { tab: u64, idx: usize, res: Result<Vec<String>> },
    /// Cached table schemas loaded asynchronously after the first frame draws.
    CachedSchemas(Vec<TableInfo>),
    /// The whole history, when the first frame was drawn with a part of it.
    History(Result<Vec<HistoryItem>>),
    /// Whether the background of the terminal is light. `None`: it does not say.
    Background(Option<bool>),
    /// Auto-detected AI providers on this machine.
    Providers(Vec<crate::ai::DetectedProvider>),
    /// Live end-to-end AI provider health check result (elapsed ms on success).
    AiTestDone { id: u64, provider: crate::ai::Provider, model: String, res: Result<u64> },
    /// Stage 1 result of the AI Mini-Dashboard Blueprint Planner.
    AiDashBlueprint { id: u64, res: Result<Box<ai_dash::BlueprintReady>> },
    /// Live per-widget progress during AI Mini-Dashboard generation.
    AiDashStep { id: u64, idx: usize, step: String, bytes: Option<u64>, err: Option<String> },
    /// Live thinking/reasoning delta during AI Mini-Dashboard planning.
    AiDashThink { id: u64, text: String },
    /// Live streamed text/SQL delta during AI Mini-Dashboard planning or widget generation.
    AiDashText { id: u64, idx: usize, text: String },
    /// Final generated AI Mini-Dashboard definition + dry-run estimates.
    AiDashDone { id: u64, res: Result<(crate::dashboard::DashboardDef, Vec<Option<DryRun>>)> },
    /// Parallel dry-run cost check before executing VerifyRefactor (`no_cache = true`).
    VerifyRefactorPriced { tab: u64, res: Result<(versus::Operand, versus::Operand, u64, u64, bool)> },
    /// Completed parallel VerifyRefactor run (Before vs After cost, latency & row diff).
    VerifyRefactorDone { tab: u64, res: Result<Box<crate::grid::sheet::Sheet>> },
    /// Completed $0 table schema diff between two BigQuery tables.
    SchemaDiffDone(Result<crate::bq::schema_diff::SchemaDiff>),
    /// Upstream/downstream table lineage loaded for a `TabKind::Table` tab.
    TableLineage(TableRef, Result<crate::bq::client::TableLineage>),
}

/// Rows in the first response. Small enough to feel instant, larger than any screen.
pub const FIRST_PAGE: u64 = 500;
/// BigQuery caps each REST response at 10 MB, so requesting 20k rows fetches
/// 4x fewer round trips on narrow tables while wide tables self-throttle cleanly.
pub const PAGE: u64 = 20_000;

/// Entries of the history that the first frame waits for.
const HISTORY_HEAD: usize = 2000;

/// Lines of them that are kept to predict from.
const MAX_LINES: usize = 20_000;

/// Lines of a query worth predicting.
fn lines_of(sql: &str) -> impl Iterator<Item = &str> {
    sql.lines().map(str::trim).filter(|l| l.len() > 8 && l.len() < 300)
}

struct ScopeCache {
    tab_id: u64,
    ed_ver: u64,
    stmt: (usize, usize),
    project: String,
    infos_len: usize,
    tables: Vec<TableRef>,
}

pub struct App {
    pub cfg: Config,
    pub fx: Fx,
    /// Title and text of notifications that are due.
    pub notices: Vec<(String, String)>,
    ended: Vec<Ended>,
    /// Whether the terminal has the focus, once it has said so.
    focused: Option<bool>,
    touched: Instant,
    /// Where changed settings are written. Tests have none.
    config_file: Option<std::path::PathBuf>,
    pub theme: Theme,
    pub store: Store,
    pub cat: Catalog,
    pub bq: Client,
    pub ai: AiSession,
    rt: tokio::runtime::Handle,
    tx: Sender<Msg>,
    pub project: String,
    pub tabs: Vec<Tab>,
    pub active: usize,
    closed: Vec<SavedTab>,
    next_id: u64,
    pub focus: Focus,
    pub layout: Layout,
    /// Ways to make the current query cheaper, and what single columns weigh.
    pub savings: saver::Savings,
    col_bytes: HashMap<TableRef, Vec<(String, u64)>>,
    pub pointer: Pointer,
    /// Keys typed so far of a sequence such as `Space f`.
    pub prefix: Option<String>,
    pub macros: Macros,
    /// Cursor of the start screen: in the tables or the queries, and the row.
    pub start_sel: (bool, usize),
    pub next: Option<next::Next>,
    next_key: u64,
    /// False when the last message changed nothing on screen.
    pub redraw: bool,
    pub explorer: Explorer,
    pub overlay: Option<Overlay>,
    pub toast: Option<Toast>,
    /// What the same key would do for good if it is pressed again (`sure`).
    asked: Option<String>,
    pub history: Vec<HistoryItem>,
    /// Older entries than those in `history` are still being read.
    history_partial: bool,
    /// Distinct trimmed lines from past queries, newest first.
    hist_lines: Vec<String>,
    /// `sql::shape` of queries on the start screen, by their id. A query with an
    /// id never changes.
    shapes: std::cell::RefCell<HashMap<i64, u64>>,
    pub exporting: Option<(u64, u64)>,
    /// A column with many rows is being profiled.
    profiling: bool,
    export_id: u64,
    pub spend_today: i64,
    pub hist_all: bool,
    /// Filter `Ctrl+R` query history to queries executed from `bqx` (hides Sheets/scheduled/console).
    pub hist_bqx_only: bool,
    /// Queries offered to compare with, by position in the open picker.
    pub versus_with: Vec<versus::Operand>,
    /// Pending `(before, after)` pair awaiting cost confirmation for `VerifyRefactor`.
    pub pending_refactor: Option<(versus::Operand, versus::Operand)>,
    requested: HashSet<TableRef>,
    /// Text version and cursor of a completion that lacked data.
    waiting: Option<(u64, usize)>,
    /// Projects whose most used schemas were asked for.
    learned: HashSet<String>,
    imported: HashSet<String>,
    pub timers: Timers,
    /// Saved `.sql` files discovered under `cfg.queries_dir` (indexed by picker).
    pub saved_files: Vec<crate::queries::SavedFile>,
    /// Saved mini-dashboards discovered under `cfg.dashboards_dir` (indexed by picker).
    pub dashboards: Vec<crate::dashboard::DashEntry>,
    /// Active named workspace (tab group) persisted in SQLite.
    pub workspace: String,
    /// Tells other windows that this one is in the workspace.
    pub(super) seat: crate::store::Seat,
    /// bqx chose this workspace, because another window is in the usual one.
    pub(super) aside: bool,
    /// Number of saved workspaces (top bar stays uncluttered when only `"default"` exists).
    pub workspace_count: usize,
    /// Workspace names indexed by the open `Workspaces` picker.
    pub workspace_names: Vec<String>,
    /// Workspace name currently being renamed via `PromptKind::RenameWorkspace`.
    pub workspace_renaming: Option<String>,
    /// Most recently run commands (MRU, up to 4) surfaced at the top of `Ctrl+K`.
    pub recent_actions: Vec<Action>,
    /// Active interactive first-run walkthrough (if open).
    pub tutorial: Option<tutorial::Tutorial>,
    /// The keyboard has an Option key instead of Alt.
    pub mac: bool,
    /// Greek letters have been typed, so none of them is an Option key.
    pub greek: bool,
    /// Set by `Action::ExternalEditor` so the main event loop suspends the TUI for `$EDITOR`.
    pub edit_external: bool,
    /// The same for a file, such as a note.
    pub edit_file: Option<std::path::PathBuf>,
    /// Notes in the open picker, and the tables it offers to write about.
    pub knowledge: Arc<crate::knowledge::Bundle>,
    pub note_tables: Vec<TableRef>,
    /// What the open prompt writes a note about.
    pub writing: Option<notes::Writing>,
    /// Set by AI Connection Studio to suspend the TUI and run an interactive CLI login (`agy login`, etc.).
    pub ai_login_cmd: Option<(crate::ai::Provider, Vec<String>)>,
    /// Set by the Setup Wizard to suspend the TUI and run `gcloud auth application-default login`.
    pub gcloud_login_cmd: bool,
    /// Cached `scope_tables` for the active query tab so unchanged frames are O(1).
    scope_cache: Option<ScopeCache>,
    /// Set once per session if BigQuery Storage Read API returns an unrecoverable error
    /// (e.g. API disabled / missing IAM), so subsequent fetches go straight to REST JSON.
    pub(super) storage_api_disabled: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub frame_no: u64,
    pub quit: bool,
}

impl App {
    pub fn new(cfg: Config, store: Store, rt: tokio::runtime::Handle, tx: Sender<Msg>) -> Result<Self> {
        let wanted = store.active_workspace();
        let (active_ws, seat) = store.sit_alone(&wanted);
        let aside = active_ws != wanted;
        let ws_count = store.list_workspaces().map_or(1, |v| v.len().max(1));
        let (ws_proj, ws_tabs, ws_active) = store.load_workspace(&active_ws).unwrap_or_default();
        let ws_proj = if aside && ws_proj.is_empty() { store.load_workspace(&wanted).unwrap_or_default().0 } else { ws_proj };
        let project = if !ws_proj.is_empty() {
            ws_proj
        } else {
            store.get("project").or(cfg.project.clone()).or_else(crate::bq::auth::gcloud_project).unwrap_or_default()
        };
        if let Some(b) = store.get(&background_key()).filter(|b| b != "none") {
            theme::set_background(b == "light");
        }
        let theme = Theme::named(&cfg.theme);
        let ai = Ai::configured(&cfg.ai.url, &cfg.ai.provider, &cfg.ai.api_key_env, &cfg.ai.effort);
        let mut cat = Catalog { projects: store.cache_get("projects").unwrap_or_default(), extra: cfg.extra_projects.clone(), ..Default::default() };
        for (p, d) in store.cache_prefix::<(String, Vec<Dataset>)>("ds/") {
            cat.datasets.insert(p, d);
        }
        for (p, d, t) in store.cache_prefix::<(String, String, Vec<TableItem>)>("tb/") {
            cat.tables.insert((p, d), t);
        }
        // On-disk stores defer deserializing potentially thousands of cached table
        // schemas (`ti/`) to `boot()` on a background thread so frame 1 is instant.
        if store.path().is_none() {
            for i in store.cache_prefix::<TableInfo>("ti/") {
                cat.infos.insert(i.r.clone(), Arc::new(i));
            }
        }
        let hist_bqx_only = store.get("hist_bqx_only").as_deref() == Some("1");
        let mut app = Self {
            theme,
            fx: Fx::default(),
            notices: vec![],
            ended: vec![],
            focused: None,
            touched: Instant::now(),
            store,
            cat,
            bq: Client::new()?,
            ai: AiSession::new(ai),
            config_file: None,
            rt,
            tx,
            project,
            tabs: vec![],
            active: 0,
            closed: vec![],
            next_id: 1,
            focus: Focus::Editor,
            layout: Layout::default(),
            savings: Default::default(),
            col_bytes: HashMap::new(),
            pointer: Pointer::default(),
            prefix: None,
            macros: Macros::default(),
            start_sel: (false, 0),
            next: None,
            next_key: 0,
            redraw: true,
            explorer: Explorer::default(),
            overlay: None,
            toast: None,
            asked: None,
            history: vec![],
            history_partial: false,
            hist_lines: vec![],
            shapes: Default::default(),
            exporting: None,
            profiling: false,
            export_id: 0,
            spend_today: 0,
            hist_all: false,
            hist_bqx_only,
            versus_with: vec![],
            pending_refactor: None,
            requested: HashSet::new(),
            waiting: None,
            learned: HashSet::new(),
            imported: HashSet::new(),
            timers: Timers::default(),
            saved_files: vec![],
            dashboards: vec![],
            workspace: active_ws,
            seat,
            aside,
            workspace_count: ws_count,
            workspace_names: vec![],
            workspace_renaming: None,
            recent_actions: vec![],
            tutorial: None,
            mac: cfg!(target_os = "macos"),
            greek: false,
            edit_external: false,
            edit_file: None,
            knowledge: Default::default(),
            note_tables: vec![],
            writing: None,
            ai_login_cmd: None,
            gcloud_login_cmd: false,
            scope_cache: None,
            storage_api_disabled: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            frame_no: 0,
            quit: false,
            cfg,
        };
        app.layout.show_explorer = app.store.get("explorer_pinned").is_some_and(|v| v == "1");
        app.layout.show_columns = app.store.get("columns").as_deref() == Some("1");
        let (saved, active) = if !ws_tabs.is_empty() || app.workspace != "default" {
            (ws_tabs, ws_active)
        } else {
            app.store.tabs().unwrap_or_default()
        };
        for t in saved {
            app.restore_workspace_tab(t);
        }
        if app.tabs.is_empty() {
            app.new_query("", None);
        }
        app.active = active.min(app.tabs.len() - 1);
        app.sync_project();
        app.history = app.store.history_head(HISTORY_HEAD).unwrap_or_default();
        app.history_partial = app.history.len() >= HISTORY_HEAD;
        app.learn_history();
        app.explorer.open.insert(app.project.clone());
        app.rebuild_nodes();
        if aside {
            app.toast(Tone::Info, format!("\"{wanted}\" is open in another window. This one has tabs of its own, as \"{}\"", app.workspace));
        }
        Ok(app)
    }

    /// Starts background refreshes. Called after the first frame is on screen.
    pub fn boot(&mut self) {
        if let Some(path) = self.store.path().map(std::path::Path::to_path_buf) {
            let tx = self.tx.clone();
            self.rt.spawn_blocking(move || {
                let infos = Store::cache_prefix_readonly::<TableInfo>(&path, "ti/");
                if !infos.is_empty() {
                    let _ = tx.send(Msg::CachedSchemas(infos));
                }
                let _ = Store::prune_cache(&path);
            });
        }
        if self.history_partial {
            match self.store.path().map(std::path::Path::to_path_buf) {
                Some(path) => {
                    let tx = self.tx.clone();
                    self.rt.spawn_blocking(move || _ = tx.send(Msg::History(Store::history_readonly(&path))));
                }
                None => self.reload_history(),
            }
        }
        self.fetch_projects();
        self.open_project(&self.project.clone(), true);
        // Asks other programs whether they are signed in, for nothing without AI.
        if self.cfg.ai.enabled {
            self.fetch_providers();
            self.fetch_models();
        }
        self.after_input();
    }

    /// Whether this terminal was asked for its background before.
    pub fn background_known(&self) -> bool {
        self.store.get(&background_key()).is_some()
    }

    fn id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    /// False only when the active project clearly cannot be used.
    pub fn known_project(&self) -> bool {
        self.cat.projects.contains(&self.project) || self.cat.datasets.contains_key(&self.project)
    }

    // ---- tabs ----------------------------------------------------------

    pub fn tab(&mut self) -> &mut Tab {
        &mut self.tabs[self.active]
    }
    pub fn q(&mut self) -> Option<&mut QueryTab> {
        match &mut self.tabs[self.active].kind {
            TabKind::Query(q) => Some(q),
            _ => None,
        }
    }
    fn q_by(&mut self, id: u64) -> Option<&mut QueryTab> {
        self.tabs.iter_mut().find(|t| t.id == id).and_then(|t| match &mut t.kind {
            TabKind::Query(q) => Some(&mut **q),
            _ => None,
        })
    }
    /// The grid on screen, whichever kind of tab holds it.
    pub fn grid(&mut self) -> Option<&mut Grid> {
        match &mut self.tabs[self.active].kind {
            TabKind::Query(q) if q.bottom == BottomView::Results => q.grid.as_mut(),
            TabKind::Table(t) if t.page == TablePage::Preview => t.grid.as_mut(),
            TabKind::File(g) | TabKind::Catalog(g) => Some(g),
            TabKind::Dashboard(d) => d.zoom_grid.as_mut(),
            _ => None,
        }
    }

    fn restore(&mut self, t: SavedTab) {
        let id = self.id();
        let mut ed = Editor::new(&t.sql);
        ed.cur = t.cursor.min(t.sql.len());
        while !ed.text().is_char_boundary(ed.cur) {
            ed.cur -= 1;
        }
        ed.vim.on = self.cfg.vim;
        // An empty tab is for typing, so it never swallows the first keys.
        ed.vim.mode = if self.cfg.vim && !t.sql.trim().is_empty() { vim::Mode::Normal } else { vim::Mode::Insert };
        let named = !t.title.starts_with("query ");
        let project = if t.project.is_empty() { self.project.clone() } else { t.project };
        let ai_thread = ai_chat::AiThread::from_store_json(&t.ai_thread);
        let q = QueryTab { ed, project, named, ai_thread, ..Default::default() };
        self.tabs.push(Tab { id, title: t.title, kind: TabKind::Query(Box::new(q)) });
    }

    pub fn new_query(&mut self, sql: &str, title: Option<String>) {
        let n = (1..).find(|n| !self.tabs.iter().any(|t| t.title == format!("query {n}"))).unwrap();
        let title = title.unwrap_or_else(|| format!("query {n}"));
        self.restore(SavedTab { title, sql: sql.into(), cursor: sql.len(), project: self.project.clone(), ..Default::default() });
        self.active = self.tabs.len() - 1;
        self.focus = Focus::Editor;
        self.layout.zoom = false;
        self.queue_save();
    }

    pub fn switch(&mut self, i: usize) {
        if i < self.tabs.len() && i != self.active {
            self.active = i;
            self.sync_project();
            self.layout.zoom = false;
            self.focus = match self.tabs[i].kind {
                TabKind::Query(_) => Focus::Editor,
                _ => Focus::Results,
            };
            self.queue_save();
        }
    }

    pub fn close_tab(&mut self) {
        if let TabKind::Query(q) = &self.tabs[self.active].kind
            && (!q.ed.text().trim().is_empty() || !q.ai_thread.turns.is_empty())
        {
            let t = &self.tabs[self.active];
            let ai_thread = serde_json::to_string(&q.ai_thread).unwrap_or_default();
            self.closed.push(SavedTab {
                title: t.title.clone(),
                sql: q.ed.text().into(),
                cursor: q.ed.cur,
                project: q.project.clone(),
                path: q.file_path.as_ref().map(|p| p.display().to_string()).unwrap_or_default(),
                ai_thread,
                ..Default::default()
            });
        }
        self.do_cancel();
        let id = self.tab().id;
        if self.ai.work.as_ref().is_some_and(|w| w.tab == id) {
            self.stop_ai();
        }
        self.tabs.remove(self.active);
        if self.tabs.is_empty() {
            self.new_query("", None);
        }
        let i = self.active.min(self.tabs.len() - 1);
        self.active = usize::MAX;
        self.switch(i);
    }

    pub fn reopen(&mut self) {
        if let Some(t) = self.closed.pop() {
            self.restore_workspace_tab(t);
            self.switch(self.tabs.len() - 1);
        }
    }

    /// The active query tab decides which project is billed.
    pub(super) fn sync_project(&mut self) {
        if let Some(p) = self.q().map(|q| q.project.clone())
            && p != self.project
            && !p.is_empty()
        {
            self.project = p;
            self.explorer.open.insert(self.project.clone());
            self.rebuild_nodes();
            self.open_project(&self.project.clone(), false);
        }
    }

    /// Starts in a project. Queries written for another one stay there: a tab
    /// of this project comes to the front, else an empty one.
    pub fn open_in(&mut self, p: &str) {
        let mine = |t: &Tab| matches!(&t.kind, TabKind::Query(q) if q.project == p);
        let empty = |t: &Tab| matches!(&t.kind, TabKind::Query(q) if q.ed.text().trim().is_empty());
        if !mine(&self.tabs[self.active]) {
            match self.tabs.iter().rposition(mine).or_else(|| self.tabs.iter().rposition(empty)) {
                Some(i) => self.active = i,
                None => self.new_query("", None),
            }
        }
        self.set_project(p);
        self.toast = None;
    }

    pub fn set_project(&mut self, p: &str) {
        self.project = p.to_string();
        if let Some(q) = self.q() {
            q.project = p.to_string();
        }
        self.store.set("project", p);
        self.explorer.open.insert(p.into());
        self.explorer.sel = 0;
        self.open_project(p, true);
        self.rebuild_nodes();
        self.toast(Tone::Good, format!("Billing to {p}"));
        if let TabKind::Jobs(_) = self.tab().kind {
            self.reload_jobs();
        }
        self.queue_save();
    }

    pub fn open_table(&mut self, r: TableRef, page: TablePage) {
        let r = self.cat.concrete(&r);
        let found = self.tabs.iter().position(|t| matches!(&t.kind, TabKind::Table(x) if x.r == r));
        let i = found.unwrap_or_else(|| {
            let id = self.id();
            let t = TableTab {
                r: r.clone(),
                page,
                grid: None,
                preview_gen_id: 0,
                error: None,
                lineage: None,
                lineage_loading: false,
                sel: 0,
                top: 0,
                filter: String::new(),
                filtering: false,
            };
            self.tabs.push(Tab { id, title: r.table.clone(), kind: TabKind::Table(Box::new(t)) });
            self.tabs.len() - 1
        });
        self.fetch_table(&r, true);
        self.switch(i);
        self.focus = Focus::Results;
        self.set_page(page);
    }

    pub fn set_page(&mut self, page: TablePage) {
        let TabKind::Table(t) = &mut self.tab().kind else { return };
        t.page = page;
        let r = t.r.clone();
        if page == TablePage::Preview && t.grid.is_none() && t.error.is_none() {
            self.fetch_preview(r);
        } else if page == TablePage::Lineage && t.lineage.is_none() && !t.lineage_loading {
            t.lineage_loading = true;
            let (bq, billing) = (self.bq.clone(), self.bill_to());
            self.spawn(|tx| async move {
                let res = bq.table_lineage(&billing, &r, 14).await;
                _ = tx.send(Msg::TableLineage(r, res));
            });
        }
    }

    pub fn open_jobs(&mut self) {
        if let Some(i) = self.tabs.iter().position(|t| matches!(t.kind, TabKind::Jobs(_))) {
            self.switch(i);
        } else {
            let id = self.id();
            let bqx_only = self.store.get("jobs_bqx_only").as_deref() == Some("1");
            let j = JobsTab {
                project: self.project.clone(),
                internal: false,
                bqx_only,
                everyone: false,
                only: JobFilter::All,
                jobs: vec![],
                view: vec![],
                next: None,
                loading: false,
                error: None,
                gen_id: 0,
                sel: 0,
                top: 0,
                page: 20,
                filter: String::new(),
                filtering: false,
                detail: None,
                scroll: 0,
            };
            self.tabs.push(Tab { id, title: "jobs".into(), kind: TabKind::Jobs(Box::new(j)) });
            self.switch(self.tabs.len() - 1);
        }
        self.focus = Focus::Results;
        self.reload_jobs();
    }

    /// Opens a local file in a tab. One that takes a moment is read on another
    /// thread; keys pressed until then are kept for its rows.
    pub fn open_file(&mut self, path: &std::path::Path) -> Result<()> {
        const AT_ONCE: u64 = 1 << 20;
        let size = crate::export::readable(path)?;
        let name = path.file_name().map_or("file".into(), |n| n.to_string_lossy().into_owned());
        let id = self.id();
        let read = |path: &std::path::Path| crate::export::read_file(path).map(|f| Box::new(Sheet::new("data", Kind::Data, Arc::new(f))));
        let mut g = if size <= AT_ONCE {
            let s = *read(path)?;
            let rows = s.frame.len as u64;
            Grid::new(s, None, rows, id)
        } else {
            let mut g = Grid::new(Sheet::new("data", Kind::Data, Arc::new(Frame::new(vec![]))), None, 0, id);
            g.counting = Some(Aside { id, depth: 1, version: None, what: format!("reading {}", util::bytes(size)), step: Some((Arc::new(|_| {}), vec![])) });
            let (tx, path) = (self.tx.clone(), path.to_path_buf());
            self.rt.spawn_blocking(move || {
                _ = tx.send(Msg::Opened { tab: id, res: read(&path) });
                // The file and its parts took more memory than the rows do. Give
                // it back now: an idle app never gets around to it.
                unsafe { mimalloc::sys::mi_collect(true) };
            });
            g
        };
        g.source_file = Some(path.to_path_buf());
        self.tabs.push(Tab { id, title: name, kind: TabKind::File(Box::new(g)) });
        self.switch(self.tabs.len() - 1);
        Ok(())
    }

    fn opened(&mut self, tab: u64, res: Result<Box<Sheet>>) {
        let Some(at) = self.tabs.iter().position(|t| t.id == tab) else { return };
        let Some(g) = self.tabs[at].grid().filter(|g| g.reading()) else { return };
        match res {
            Ok(s) => {
                let keys = g.counting.take().and_then(|a| a.step).map_or(vec![], |s| s.1);
                let (rows, path) = (s.frame.len as u64, g.source_file.take());
                *g = Grid::new(*s, None, rows, tab);
                g.source_file = path;
                if at == self.active && self.focus == Focus::Results {
                    keys.into_iter().for_each(|k| self.grid_key(k));
                }
            }
            Err(e) => {
                if at == self.active {
                    self.close_tab();
                } else {
                    self.tabs.remove(at);
                    self.active -= usize::from(at < self.active);
                }
                self.toast(Tone::Bad, format!("{e:#}"));
            }
        }
    }

    /// Computes the ambient terminal tab / taskbar progress ring (`OSC 9;4`)
    /// for Ghostty, WezTerm, iTerm2, Windows Terminal, Konsole, and VTE.
    pub fn terminal_progress(&self) -> crate::notify::Progress {
        use crate::notify::Progress;
        if matches!(self.overlay, Some(Overlay::ApproveWrite { .. } | Overlay::Confirm { .. })) {
            return Progress::Warning;
        }
        if let Some((done, total)) = self.exporting
            && total > 0
        {
            return Progress::Normal(((done * 100) / total).min(100) as u8);
        }
        if let Some(q) = self.tabs.get(self.active).and_then(|t| match &t.kind {
            TabKind::Query(q) => Some(q),
            _ => None,
        }) && let RunState::Running { live, .. } = &q.state
        {
            if let Some(lv) = live {
                let done = lv.job.stages.iter().filter(|s| s.status == "COMPLETE").count();
                if let Some(pct) = (done * 100).checked_div(lv.job.stages.len()) {
                    return Progress::Normal(pct.clamp(5, 95) as u8);
                }
            }
            return Progress::Indeterminate;
        }
        if self.ai.work.is_some()
            || matches!(
                self.overlay,
                Some(Overlay::AiDash(ref st))
                    if matches!(st.phase, ai_dash::AiDashPhase::Planning | ai_dash::AiDashPhase::Generating)
            )
        {
            return Progress::Indeterminate;
        }
        if let Some(TabKind::Dashboard(d)) = self.tabs.get(self.active).map(|t| &t.kind)
            && d.any_running()
        {
            let total = d.widgets.len().max(1);
            let done = d.widgets.iter().filter(|w| !w.running).count();
            return Progress::Normal(((done * 100) / total).clamp(5, 95) as u8);
        }
        if self.toast.as_ref().is_some_and(|t| t.tone == Tone::Bad) {
            return Progress::Error;
        }
        Progress::Clear
    }

    pub fn save_tabs(&mut self) {
        let (v, active) = self.collect_workspace_tabs();
        // A workspace that bqx had to choose is kept only while something is in it.
        let blank = |t: &SavedTab| t.kind == "query" && t.sql.trim().is_empty() && t.ai_thread.is_empty();
        let _ = if self.aside && v.iter().all(blank) && self.seat.alone() {
            self.store.delete_workspace(&self.workspace)
        } else {
            self.store.save_workspace(&self.workspace, &self.project, &v, active, !self.aside)
        };
        self.sync_workspace_count();
    }

    fn queue_save(&mut self) {
        self.timers.save_at.get_or_insert(Instant::now() + Duration::from_millis(1200));
    }

    pub fn toast(&mut self, tone: Tone, text: impl Into<String>) {
        // Long enough to read, about 15 characters a second.
        let text = text.into();
        let secs = (text.chars().count() as u64 / 15).clamp(if matches!(tone, Tone::Bad | Tone::Warn) { 7 } else { 3 }, 20);
        self.toast = Some(Toast { text, tone, until: Instant::now() + Duration::from_secs(secs) });
    }

    /// Returns the `PasteAttachment` corresponding to `Hit::PasteChip(idx)` in the active AI prompt overlay or bottom AI pane.
    pub fn active_paste_attachment(&self, idx: usize) -> Option<&overlay::PasteAttachment> {
        match &self.overlay {
            Some(Overlay::Prompt { input, .. }) => input.pastes.get(idx),
            Some(Overlay::AiDash(st)) => match st.phase {
                ai_dash::AiDashPhase::Prompt => st.prompt.pastes.get(idx),
                ai_dash::AiDashPhase::Revising => st.revise.pastes.get(idx),
                _ => None,
            },
            None => match &self.tabs[self.active].kind {
                TabKind::Query(q) if q.bottom == BottomView::Ai => q.ai_thread.input.pastes.get(idx),
                _ => None,
            },
            _ => None,
        }
    }

    // ---- history -------------------------------------------------------

    pub fn reload_history(&mut self) {
        self.set_history(self.store.history().unwrap_or_default());
        self.learn_history();
    }

    fn set_history(&mut self, new: Vec<HistoryItem>) {
        let chosen = self.chosen_past();
        self.history_partial = false;
        self.history = new;
        self.repick(chosen);
    }

    /// Before anything changes an entry: the one it means may not have been
    /// read yet, and the answer on its way would undo the change.
    fn whole_history(&mut self) {
        if self.history_partial {
            self.reload_history();
        }
    }

    /// The query on the cursor of an open picker, by its id in the store.
    fn chosen_past(&self) -> Option<i64> {
        let Some(Overlay::Picker(p)) = &self.overlay else { return None };
        match p.current() {
            Some(overlay::Row::Past(i)) => self.history.get(i).map(|h| h.id),
            _ => None,
        }
    }

    /// An open picker refers to history by position, so it starts over when
    /// that changes. The search and the cursor stay.
    fn repick(&mut self, chosen: Option<i64>) {
        let Some(Overlay::Picker(p)) = &self.overlay else { return };
        let (query, sel, ex) = (p.input.clone(), p.sel, p.ex);
        match p.kind {
            overlay::PickKind::Anything => self.omni(&query.text, ex),
            overlay::PickKind::History => self.history_picker(&query.text),
            _ => return,
        }
        if let Some(Overlay::Picker(p)) = &mut self.overlay {
            p.input = query;
            if chosen.is_none() {
                p.sel = sel.min(p.view.len().saturating_sub(1));
            }
            let same = |r: &overlay::Row| matches!(r, overlay::Row::Past(i) if Some(self.history[*i].id) == chosen);
            if let Some(at) = p.view.iter().position(same) {
                p.sel = at;
            }
        }
    }

    /// Tables and lines used lately, for suggestions. `HISTORY_HEAD` entries are enough.
    fn learn_history(&mut self) {
        self.cat.usage.clear();
        self.cat.changes += 1;
        let mut seen = HashSet::new();
        self.hist_lines.clear();
        let good: Vec<&HistoryItem> = self.history.iter().take(HISTORY_HEAD).filter(|h| h.error.is_none()).collect();
        // The first frame waits for this.
        let read = |part: &[&HistoryItem]| part.iter().map(|h| catalog::tables_in(&h.sql, &h.project)).collect::<Vec<_>>();
        let tables = crate::grid::par_map(good.chunks(100).collect(), read);
        for (h, tables) in good.into_iter().zip(tables.into_iter().flatten()) {
            self.cat.note_tables(tables, h.runs.max(1) as u32);
            for l in lines_of(&h.sql) {
                if self.hist_lines.len() < MAX_LINES && seen.insert(l.to_lowercase()) {
                    self.hist_lines.push(l.to_string());
                }
            }
        }
        self.spend_today = self.store.spend_since(util::midnight_ms());
    }

    /// What was run within half an hour after `sql`, the last time it ran.
    fn follow(&self, sql: &str) -> Option<String> {
        let print = crate::store::fingerprint(sql);
        let i = self.history.iter().take(3000).position(|h| crate::store::fingerprint(&h.sql) == print)?;
        let next = &self.history[i.checked_sub(1)?];
        let near = next.at - self.history[i].at < 30 * 60_000 && next.error.is_none() && next.project == self.history[i].project;
        // Only a step in the same work, not whatever happened to come next.
        let tables = |s: &str| catalog::tables_in(s, &self.project);
        let mine = tables(sql);
        (near && next.sql != sql && tables(&next.sql).iter().any(|t| mine.contains(t))).then(|| next.sql.clone())
    }

    /// Instant prediction from past queries: first the whole query, then the line.
    fn history_ghost(&self, text: &str, stmt_start: usize, cur: usize) -> Option<String> {
        let typed = text[stmt_start..cur].trim_start();
        let rest = &text[cur..];
        if !rest.split('\n').next().unwrap_or("").trim().is_empty() {
            return None;
        }
        if typed.len() >= 8 && rest.trim().is_empty() {
            for h in self.history.iter().filter(|h| h.error.is_none() && h.sql.len() > typed.len()) {
                if let Some(i) = prefix_end(&h.sql, typed) {
                    let g = h.sql[i..].trim_end();
                    if !g.trim().is_empty() {
                        return Some(g.to_string());
                    }
                }
            }
        }
        let line = text[..cur].rsplit('\n').next().unwrap_or("").trim_start();
        if line.len() < 5 {
            return None;
        }
        self.hist_lines.iter().find_map(|l| prefix_end(l, line).map(|i| l[i..].to_string()).filter(|g| !g.trim().is_empty()))
    }

    // ---- reacting to edits ---------------------------------------------

    /// Runs after every input: schedules the dry run and predictions when the
    /// statement under the cursor changed.
    pub(super) fn after_input(&mut self) {
        let tid = self.tab().id;
        let sandbox = self.tutorial.as_ref().is_some_and(|t| t.sandbox_tab == tid);
        let Some(q) = self.q() else { return };
        let seen = (q.ed.version, q.ed.cur);
        if seen == q.seen {
            return;
        }
        let edited = seen.0 != q.seen.0;
        q.seen = seen;
        if sandbox {
            return;
        }
        if edited {
            q.cte_override = None;
        }
        let key = dry_key(q);
        if key != q.dry_key {
            q.dry_key = if q.cte_override.take().is_some() { dry_key(q) } else { key };
            q.run_after_dry = false;
            let empty = q.statement_text().trim().trim_end_matches(';').is_empty();
            q.dry = if empty { Dry::Idle } else { Dry::Pending };
            // The first change after a pause is often the only one, such as a
            // paste, so it is priced at once. Typing is priced when it stops.
            let (now, pause) = (Instant::now(), Duration::from_millis(280));
            let alone = self.timers.changed.replace(now).is_none_or(|t| now - t > pause);
            self.timers.dry_at = (!empty).then(|| if alone { now } else { now + pause });
        }
        if edited {
            self.queue_save();
        }
    }

    /// Recomputes ghost text after typing.
    pub fn predict(&mut self) {
        self.timers.ghost_at = None;
        let Some(q) = self.q() else { return };
        q.ghost = None;
        if q.ed.selection().is_some() || !q.ed.vim.typing() || !q.at_line_end() {
            return;
        }
        let TabKind::Query(q) = &self.tabs[self.active].kind else { return };
        let (text, stmt, cur) = (q.ed.text(), q.ed.statement(), q.ed.cur);
        if let Some(g) = self.history_ghost(text, stmt.0.min(cur), cur) {
            self.q().unwrap().ghost = Some((g, true));
        } else if self.ai.ready
            && self.cfg.ai.enabled
            && self.cfg.ai.ghost
            && self.ai.client.provider().supports_ghost()
            && self.ai_approved(false)
            && text[..cur].trim().len() > 5
            && starts_sane(&text[stmt.0.min(cur)..cur])
        {
            self.timers.ghost_at = Some(Instant::now() + Duration::from_millis(self.cfg.ai.debounce_ms));
        }
    }

    pub fn suggest(&mut self, manual: bool) {
        let project = self.project.clone();
        let Self { tabs, active, cat, .. } = self;
        let TabKind::Query(q) = &mut tabs[*active].kind else { return };
        q.popup = None;
        if !q.ed.vim.typing() || q.ed.selection().is_some() {
            return;
        }
        let Some(c) = sql::complete::complete(q.ed.text(), q.ed.toks(), q.ed.cur, q.ed.statement(), cat, &project, manual) else {
            return;
        };
        let (needs, ds) = (c.needs.clone(), c.needs_tables.clone());
        let waits = (!needs.is_empty() || !ds.is_empty()).then_some((q.ed.version, q.ed.cur));
        // After a complete operand only a keyword can follow: `unnest(a) x`
        // names an alias, it does not call a function.
        let mut c = c;
        let before = q.ed.toks().iter().rev().find(|k| k.end <= c.range.0).copied();
        if let Some(k) = before.filter(|k| k.end < c.range.0)
            && (matches!(k.kind, sql::Kind::Ident | sql::Kind::Quoted | sql::Kind::Number | sql::Kind::Str) || k.text(q.ed.text()) == ")")
        {
            c.items.retain(|i| i.kind == sql::complete::ItemKind::Keyword);
        }
        // Nothing left to complete once the only match is already typed.
        let typed = &q.ed.text()[c.range.0..q.ed.cur];
        let done = c.items.first().is_some_and(|i| i.insert.eq_ignore_ascii_case(typed) || i.label.eq_ignore_ascii_case(typed));
        if !c.items.is_empty() && (manual || !done) {
            q.popup = Some(Popup { at: (q.ed.version, q.ed.cur), c, sel: 0, top: 0, touched: false });
        }
        for r in needs {
            self.fetch_table(&r, false);
        }
        for (p, d) in ds {
            if d.is_empty() { self.open_project(&p, false) } else { self.fetch_tables(&p, &d) }
        }
        self.waiting = waits;
    }

    /// Completes again once a schema or listing it was missing has arrived.
    fn resume_popup(&mut self) {
        let Some(at) = self.waiting else { return };
        let here = self.focus == Focus::Editor && self.overlay.is_none();
        if here && self.q().is_some_and(|q| (q.ed.version, q.ed.cur) == at && q.popup.as_ref().is_none_or(|p| !p.touched)) {
            self.suggest(false);
        }
    }

    // ---- timers --------------------------------------------------------

    pub fn next_deadline(&self) -> Option<Instant> {
        let pricing = match &self.overlay {
            Some(overlay::Overlay::Scope(s)) => s.price.is_none(),
            Some(overlay::Overlay::Versus(v)) => v.price.is_none(),
            Some(overlay::Overlay::Cheaper { .. }) => self.savings.list.is_none(),
            Some(overlay::Overlay::SaveTable(s)) => s.price.is_none(),
            Some(overlay::Overlay::ScriptJobs(s)) => s.loading,
            Some(overlay::Overlay::WidgetStudio(s)) => s.running,
            Some(overlay::Overlay::DashFilter(f)) => f.loading_choices,
            Some(overlay::Overlay::AiDash(a)) => matches!(a.phase, ai_dash::AiDashPhase::Planning | ai_dash::AiDashPhase::Generating),
            Some(overlay::Overlay::AiSetup(s)) => matches!(s.test_state, ai_dash::AiTestState::Running(..)) || self.ai.detected.is_empty(),
            Some(overlay::Overlay::Setup(_)) => self.ai.detected.is_empty(),
            _ => false,
        };
        let listing = !self.explorer.loading.is_empty() && (self.layout.show_explorer || self.focus == Focus::Explorer);
        let busy = pricing || listing || self.ai.work.is_some() || self.exporting.is_some() || self.tabs.iter().any(tab_busy);
        // Spinners need steady frames; an idle app wakes only for timers.
        let wave = self.cfg.animations && matches!(&self.tabs[self.active].kind, TabKind::Query(q) if matches!(q.state, RunState::Running { .. }));
        let anim = busy.then(|| Instant::now() + Duration::from_millis(if wave { 50 } else { 80 }));
        let fade = self.fx.running().then(|| Instant::now() + crate::ui::fx::FRAME);
        let ended = self.ended.iter().map(|e| e.until).min();
        [fade, ended, self.timers.dry_at, self.timers.ghost_at, self.timers.peek_at, self.timers.save_at, self.timers.detail_at, self.timers.catalog_at, self.toast.as_ref().map(|t| t.until), anim].into_iter().flatten().min()
    }

    /// Shows a short effect, unless the user or the terminal is against it.
    fn show(&mut self, w: What) {
        if self.cfg.animations && self.theme.blends() {
            self.fx.start(w);
        }
    }

    pub fn tick(&mut self) {
        let now = Instant::now();
        self.fx.tick(now);
        while let Some(i) = self.ended.iter().position(|e| e.until <= now) {
            let e = self.ended.remove(i);
            self.tell(e.tab, true, e.facts.join(" · "));
        }
        let due = |t: &mut Option<Instant>| t.is_some_and(|x| x <= now) && t.take().is_some();
        if due(&mut self.timers.dry_at) {
            self.start_dry();
        }
        if due(&mut self.timers.ghost_at) {
            self.start_ghost();
        }
        if due(&mut self.timers.peek_at)
            && let Some(Node::Table(r, ..)) = self.explorer.nodes.get(self.explorer.sel).cloned()
        {
            let r = self.cat.concrete(&r);
            self.fetch_table(&r, false);
        }
        if due(&mut self.timers.catalog_at) {
            self.rebuild_nodes();
            self.refresh_browse();
        }
        if due(&mut self.timers.save_at) {
            self.save_tabs();
        }
        if due(&mut self.timers.detail_at) {
            self.fetch_job_detail();
        }
        if self.toast.as_ref().is_some_and(|t| t.until <= now) {
            self.toast = None;
        }
    }

    // ---- messages ------------------------------------------------------

    pub fn update(&mut self, m: Msg) {
        // Pointer movement decides for itself; it arrives in floods.
        // The pieces of a draft come with the frames of its spinner.
        self.redraw |= !matches!(&m, Msg::AiText { .. } | Msg::AiThink { .. } | Msg::AiDashThink { .. } | Msg::AiDashText { .. })
            && !matches!(&m, Msg::Input(Event::Mouse(e)) if e.kind == ratatui::crossterm::event::MouseEventKind::Moved);
        let (over, ghost) = (self.dialog_about(), self.ghosted());
        let asked = self.asked.clone().filter(|_| matches!(&m, Msg::Input(Event::Key(_) | Event::Paste(_))));
        self.handle(m);
        self.asked.take_if(|a| asked.is_some_and(|b| *a == b));
        self.let_go(over, ghost);
        self.tutorial_observe();
        self.think();
        self.profile_aside();
    }

    /// Asks before something is lost for good. The same key again is the answer,
    /// any other key a no.
    pub(super) fn sure(&mut self, what: &str, ask: String) -> bool {
        if self.asked.take().is_some_and(|w| w == what) {
            return true;
        }
        self.asked = Some(what.into());
        self.toast(Tone::Warn, ask);
        false
    }

    /// Writes the query to the file it belongs to, and says where. `None` when
    /// something else has changed the file since: then `key` has to be pressed again.
    pub fn save_linked(&mut self, key: &str) -> Result<Option<std::path::PathBuf>> {
        let Some((path, was, text)) = self.q().and_then(|q| Some((q.file_path.clone()?, q.file_was.clone(), q.ed.text().to_string()))) else { return Ok(None) };
        let body = if text.ends_with('\n') { text } else { format!("{text}\n") };
        let now = std::fs::read_to_string(&path).ok();
        let same = |a: &str, b: &str| a.trim_end() == b.trim_end();
        if now.is_some_and(|n| !was.is_some_and(|w| same(&n, &w)) && !same(&n, &body))
            && !self.sure(&format!("save {}", path.display()), format!("{} has other changes on disk. {key} again overwrites them", path.display()))
        {
            return Ok(None);
        }
        std::fs::write(&path, &body)?;
        if let Some(q) = self.q() {
            (q.saved_version, q.file_was) = (Some(q.ed.version), Some(body));
        }
        Ok(Some(path))
    }

    /// The query or the sheet that the open dialog is about, if it is about one.
    /// The dialog knows columns and filters of a sheet by their position.
    fn dialog_about(&mut self) -> Option<(u64, u64, usize)> {
        use overlay::{MenuDo, PickKind, PromptKind};
        let about = match self.overlay.as_ref()? {
            // A yes is for the query it was asked about.
            Overlay::ApproveWrite { yes: Action::ForceRun, .. } | Overlay::Confirm { yes: Action::ForceRun, .. } | Overlay::Params { .. } => {
                let tab = self.tab().id;
                return Some((tab, self.q().map_or(0, |q| dry_key(q)), usize::MAX));
            }
            Overlay::Scope(_) | Overlay::Facet(_) | Overlay::CopyAs { .. } | Overlay::Export { .. } => true,
            Overlay::Prompt { kind, .. } => matches!(kind, PromptKind::Filter | PromptKind::ComputeCol | PromptKind::SearchGrid),
            Overlay::Picker(p) => p.kind == PickKind::Columns,
            Overlay::Menu { items, .. } => items.iter().any(|i| matches!(i.what, MenuDo::Drop(_))),
            _ => false,
        };
        let tab = self.tab().id;
        // No grid is a place of its own: the old result is gone, the new one not here yet.
        about.then(|| self.grid().map_or((tab, 0, 0), |g| (tab, g.gen_id, g.sheets.len())))
    }

    fn ghosted(&mut self) -> Option<(u64, usize, String)> {
        let q = self.q()?;
        Some((q.ed.version, q.ed.cur, q.ghost.as_ref()?.0.clone()))
    }

    /// Closes what belonged to a result or a text that has been replaced
    /// meanwhile. Its Enter would filter another column or complete another word.
    fn let_go(&mut self, over: Option<(u64, u64, usize)>, ghost: Option<(u64, usize, String)>) {
        if over.is_some() && self.dialog_about().is_some_and(|now| Some(now) != over) {
            self.overlay = None;
            let query = over.is_some_and(|o| o.2 == usize::MAX);
            self.toast(Tone::Info, if query { "The query has changed, so nothing was run. Run it again" } else { "The result has changed, so its dialog was closed" });
        }
        if let Some(q) = self.q() {
            let at = (q.ed.version, q.ed.cur);
            q.popup.take_if(|p| p.at != at);
            q.ghost.take_if(|g| ghost.is_some_and(|(v, cur, text)| (v, cur) != at && g.0 == text));
        }
    }

    /// Profiles the column under the cursor on another thread when it has many
    /// rows. One at a time: whoever runs through the columns, or loads pages,
    /// gets the profile of where they end up.
    fn profile_aside(&mut self) {
        if self.profiling || self.layout.show_profile != Some(true) {
            return;
        }
        let tab = self.tab().id;
        let Some(g) = self.grid() else { return };
        let (id, key) = (g.gen_id, g.profile_key());
        let stale = g.profile.as_ref().map(|p| p.0) != key;
        let s = g.top();
        let Some(key) = key.filter(|_| stale && s.kind == Kind::Data && s.rows.len() >= crate::grid::BIG) else { return };
        let (frame, mut rows, picked) = (s.frame.clone(), s.rows.clone(), s.selected.clone());
        let tx = self.tx.clone();
        self.profiling = true;
        self.rt.spawn_blocking(move || {
            if !picked.is_empty() {
                rows.retain(|r| picked.contains(r));
            }
            _ = tx.send(Msg::Profiled { tab, id, key, profile: crate::grid::ops::profile(&frame, key.2, &rows) });
        });
    }

    fn handle(&mut self, m: Msg) {
        match m {
            Msg::Input(e) => {
                self.input(e);
                self.after_input();
            }
            Msg::Projects(Ok(mut v)) => {
                v.sort();
                self.store.cache_put("projects", &v);
                self.cat.projects = v;
                self.explorer.loading.remove("projects");
                self.rebuild_nodes();
                // gcloud may still point at a project that was deleted.
                if self.overlay.is_none() && !self.cat.projects.is_empty() && !self.known_project() {
                    self.act(Action::Projects);
                    if !self.project.is_empty() {
                        self.toast(Tone::Warn, format!("Your account does not list a project {}. Choose one here", self.project));
                    }
                }
            }
            Msg::Projects(Err(e)) => {
                self.explorer.loading.remove("projects");
                self.toast(Tone::Bad, e.to_string());
            }
            Msg::Datasets(p, res) => {
                self.explorer.loading.remove(&p);
                match res {
                    Ok(v) => {
                        self.explorer.errors.remove(&p);
                        self.store.cache_put(&format!("ds/{p}"), &(&p, &v));
                        // Listing tables is free; very large projects load on demand.
                        let eager = v.len() <= 60;
                        let ids: Vec<String> = v.iter().map(|d| d.id.clone()).collect();
                        self.cat.tables.retain(|(tp, td), _| *tp != p || ids.contains(td));
                        self.cat.changes += 1;
                        self.cat.datasets.insert(p.clone(), v);
                        if p == self.project {
                            self.index(vec![p.clone()], false);
                        }
                        for d in ids {
                            if eager || self.explorer.open.contains(&format!("{p}.{d}")) {
                                self.fetch_tables(&p, &d);
                            }
                        }
                    }
                    Err(e) => {
                        self.cat.datasets.remove(&p);
                        self.explorer.errors.insert(p, e.to_string());
                    }
                }
                self.rebuild_nodes();
                self.resume_popup();
            }
            Msg::Tables(p, d, res) => {
                let key = format!("{p}.{d}");
                self.explorer.loading.remove(&key);
                match res {
                    Ok(v) => {
                        self.cat.put_tables(&p, &d, v);
                        let v = &self.cat.tables[&(p.clone(), d.clone())];
                        self.store.cache_put(&format!("tb/{key}"), &(&p, &d, v));
                    }
                    Err(e) => _ = self.explorer.errors.insert(key, e.to_string()),
                }
                self.catalog_changed();
                self.resume_popup();
            }
            Msg::Sizes { project, datasets, rows } => {
                self.explorer.loading.remove(&format!("sizes/{project}"));
                if let Some(d) = datasets {
                    self.store.cache_put(&format!("ds/{project}"), &(&project, &d));
                    self.cat.datasets.entry(project.clone()).or_insert(d);
                }
                let read = !rows.is_empty();
                let mut by: HashMap<String, Vec<TableItem>> = HashMap::new();
                rows.into_iter().for_each(|(d, t)| by.entry(d).or_default().push(t));
                for (d, v) in by {
                    self.cat.put_tables(&project, &d, v);
                    let v = &self.cat.tables[&(project.clone(), d.clone())];
                    self.store.cache_put(&format!("tb/{project}.{d}"), &(&project, &d, v));
                }
                // An empty answer may be a failure, so ask again next time.
                if read {
                    self.store.set(&format!("sized:{project}"), &util::now_ms().to_string());
                }
                self.catalog_changed();
            }
            Msg::Table(r, res) => {
                self.requested.remove(&r);
                match res {
                    Ok(i) => {
                        self.store.cache_put(&format!("ti/{}", r.full()), &i);
                        self.cat.infos.insert(r.clone(), Arc::new(i));
                        self.resume_popup();
                    }
                    Err(e) => {
                        for t in &mut self.tabs {
                            if let TabKind::Table(t) = &mut t.kind
                                && t.r == r
                            {
                                t.error = Some(e.to_string());
                            }
                        }
                    }
                }
            }
            Msg::Dry { tab, key, offset, res } => {
                // Behind a view lie tables whose partitions matter for the cost.
                if let Ok(d) = &res
                    && d.bytes > next::MIN_BILL
                {
                    d.tables.iter().take(10).for_each(|t| self.fetch_table(t, false));
                }
                let prev_bytes = self.q_by(tab).and_then(|q| q.last_dry_bytes);
                let new_bytes = res.as_ref().ok().map(|d| d.bytes);
                let Some(q) = self.q_by(tab).filter(|q| q.dry_key == key) else { return };
                q.dry = match res {
                    Ok(d) => {
                        for (n, t) in &d.params {
                            q.params.entry(n.clone()).or_insert((*t, String::new())).0 = *t;
                        }
                        q.last_dry_bytes = Some(d.bytes);
                        Dry::Ok(Arc::new(d))
                    }
                    Err(e) => {
                        let m = e.to_string();
                        let stmt = &q.ed.text()[offset.min(q.ed.text().len())..];
                        let at = sql::error_pos(&m, stmt).map(|p| p + offset);
                        Dry::Err(m, at)
                    }
                };
                // Celebrate big scan reductions (>=40% and >=10 MB saved) with Emerald Shimmer!
                if let (Some(was), Some(now)) = (prev_bytes, new_bytes)
                    && was >= 20 << 20
                    && now < was
                    && (was - now) >= (10 << 20)
                    && now.saturating_mul(10) <= was.saturating_mul(6)
                {
                    let _ = self.store.record_saving(was - now);
                    if self.cfg.animations {
                        self.fx.start(crate::ui::fx::What::Shimmer(tab));
                    }
                }
                if let Some(q) = self.q_by(tab)
                    && std::mem::take(&mut q.run_after_dry)
                    && self.tab().id == tab
                {
                    self.run(false);
                }
            }
            Msg::Started { tab, run, job } => {
                let cancel = match self.q_by(tab).filter(|q| q.run_id == run).map(|q| &mut q.state) {
                    Some(RunState::Running { job: j, cancel, .. }) => {
                        *j = Some(job.clone());
                        *cancel
                    }
                    _ => false,
                };
                if let Some(q) = self.q_by(tab).filter(|q| q.run_id == run) {
                    q.job_id = Some(job.clone());
                }
                if cancel {
                    self.cancel_run(tab, run, job);
                }
            }
            Msg::Progress { tab, run, job } => {
                if let Some(RunState::Running { live, .. }) = self.q_by(tab).filter(|q| q.run_id == run).map(|q| &mut q.state) {
                    *live = Some(Live::new(job, live.as_ref()));
                }
            }
            Msg::First { tab, run, job, res } => self.finish_run(tab, run, job, res),
            Msg::JobInfo { tab, run, job } => {
                if let Some(i) = self.ended.iter().position(|e| (e.tab, e.run) == (tab, run)) {
                    let mut e = self.ended.remove(i);
                    e.facts.insert(1, if job.cache_hit { "cached, free".into() } else { util::usd(util::cost(job.billed.max(0) as u64, self.cfg.usd_per_tib)) });
                    self.tell(tab, true, e.facts.join(" · "));
                }
                self.note_spend(&job);
                if let Some(g) = self.grid_by(tab, run).filter(|g| g.parent.is_some()) {
                    g.bill = Some((job.billed, job.cache_hit));
                } else if let Some(q) = self.q_by(tab).filter(|q| q.run_id == run) {
                    let is_script = job.statement == "SCRIPT" || job.num_child_jobs > 0;
                    let jid = job.id.clone();
                    q.job = Some(job);
                    if is_script {
                        self.fetch_child_jobs(tab, run, &jid);
                    }
                }
            }
            Msg::Rows { tab, gen_id, start, reset, res, last } => {
                let Some(g) = self.grid_by(tab, gen_id) else { return };
                match res {
                    Ok((f, total)) => {
                        if reset {
                            g.total = g.total.max(total);
                            let title = g.sheets[0].title.clone();
                            let kind = g.sheets[0].kind.clone();
                            g.sheets[0] = Sheet::new(title, kind, Arc::new(f));
                        } else if g.loaded() == start {
                            g.total = g.total.max(total);
                            g.sheets[0].append(f);
                        }
                        g.loading = !last;
                        if last && g.pending.is_some() && !g.complete() {
                            // An earlier, smaller load just ended; get the rest.
                            return self.load_rows(tab, u64::MAX);
                        }
                        let pending = if last { g.pending.take() } else { None };
                        // Whoever opened another sheet meanwhile has moved on.
                        if let Some((op, col)) = pending.filter(|_| g.sheets.len() == 1) {
                            g.top().col = col;
                            if self.tab().id == tab {
                                self.slice_here(op);
                            }
                        }
                    }
                    Err(e) => {
                        g.loading = false;
                        g.pending = None;
                        self.toast(Tone::Bad, format!("Loading rows failed: {e}"));
                    }
                }
            }
            Msg::Preview { r, res, gen_id } => {
                let here = matches!(&self.tabs[self.active].kind, TabKind::Table(x) if x.r == r && x.preview_gen_id == gen_id) && res.is_ok();
                let Some(t) = self.tabs.iter_mut().find_map(|t| match &mut t.kind {
                    TabKind::Table(x) if x.r == r && x.preview_gen_id == gen_id => Some(x),
                    _ => None,
                }) else {
                    return;
                };
                match res {
                    Ok((f, total)) => t.grid = Some(Grid::new(Sheet::new("preview", Kind::Data, Arc::new(f)), Some(Source::Table(r)), total, gen_id)),
                    Err(e) => t.error = Some(e.to_string()),
                }
                if here {
                    let id = self.tab().id;
                    self.show(What::Rows(id));
                }
            }
            Msg::Jobs { tab, gen_id, append, res } => {
                let Some(j) = self.tabs.iter_mut().find(|t| t.id == tab).and_then(|t| match &mut t.kind {
                    TabKind::Jobs(j) if j.gen_id == gen_id => Some(j),
                    _ => None,
                }) else {
                    return;
                };
                j.loading = false;
                match res {
                    Ok((v, next)) => {
                        if !append {
                            j.jobs.clear();
                        }
                        j.jobs.extend(v);
                        j.next = next;
                        j.error = None;
                        j.refilter();
                        // A page of nothing but hidden jobs is no answer.
                        let short = j.view.len() < 20 && j.hidden() > 0 && j.next.is_some() && j.jobs.len() < 2000;
                        self.timers.detail_at = Some(Instant::now());
                        if short && self.tab().id == tab {
                            self.jobs_page(true);
                        }
                    }
                    Err(e) => j.error = Some(e.to_string()),
                }
            }
            Msg::JobDetail { tab, job } => {
                if let Some(TabKind::Jobs(j)) = self.tabs.iter_mut().find(|t| t.id == tab).map(|t| &mut t.kind)
                    && j.current().is_some_and(|c| c.id == job.id)
                {
                    j.detail = Some(job);
                }
            }
            Msg::Imported(project, jobs) => self.import(&project, jobs),
            Msg::ImportDone(project, newest) => self.store.set(&format!("imported:{project}"), &newest.to_string()),
            Msg::Ghost { tab, version, cur, text } => {
                let q = self.tabs.iter_mut().find(|t| t.id == tab).and_then(|t| match &mut t.kind {
                    TabKind::Query(q) => Some(q),
                    _ => None,
                });
                if let Some(q) = q
                    && q.ed.version == version
                    && q.ed.cur == cur
                    && q.ghost.is_none()
                    && q.ed.vim.typing()
                    && q.at_line_end()
                    && !text.trim().is_empty()
                    && plausible(&q.ed, &text, &q.project, &self.cat)
                {
                    q.ghost = Some((text, false));
                }
            }
            Msg::Background(light) => {
                let (k, v) = (background_key(), light.map_or("none", |l| if l { "light" } else { "dark" }));
                if self.store.get(&k).as_deref() != Some(v) {
                    self.store.set(&k, v);
                }
                if let Some(l) = light {
                    theme::set_background(l);
                    if self.cfg.theme == "auto" {
                        self.theme = Theme::named("auto");
                    }
                }
            }
            Msg::ConfigChanged => self.reload_config(),
            Msg::Providers(list) => {
                self.ai.detected = list;
                let active_prov = self.ai.client.provider();
                let cfg_model = self.cfg.ai.ask_model.clone();
                if let Some(Overlay::AiSetup(st)) = &mut self.overlay
                    && !st.editing_model
                {
                    let cur = st.custom_model.text.clone();
                    st.sync_model_for(if cur.is_empty() { &cfg_model } else { &cur }, &self.ai.detected, &self.ai.models, active_prov);
                } else if matches!(self.overlay, Some(Overlay::Setup(_))) {
                    self.on_setup_providers_ready();
                }
                self.fetch_usage(matches!(self.overlay, Some(Overlay::AiSetup(_))));
            }
            Msg::AiUsage { list, all } => self.on_usage(list, all),
            Msg::AiTestDone { id, provider, model, res } => self.on_ai_test_done(id, provider, model, res),
            Msg::AiDashBlueprint { id, res } => self.on_ai_dash_blueprint(id, res),
            Msg::AiDashStep { id, idx, step, bytes, err } => self.on_ai_dash_step(id, idx, step, bytes, err),
            Msg::AiDashThink { id, text } => self.on_ai_dash_think(id, text),
            Msg::AiDashText { id, idx, text } => self.on_ai_dash_text(id, idx, text),
            Msg::AiDashDone { id, res } => self.on_ai_dash_done(id, res),
            Msg::VerifyRefactorPriced { tab, res } => self.on_verify_refactor_priced(tab, res),
            Msg::VerifyRefactorDone { tab, res } => self.on_verify_refactor_done(tab, res),
            Msg::SchemaDiffDone(res) => match res {
                Ok(diff) => {
                    let title = format!("Schema Diff · {} → {}", diff.table_a, diff.table_b);
                    self.overlay = Some(Overlay::Cell(Box::new(cell_view::CellView::plain(title, diff.format_text(), false))));
                }
                Err(e) => self.toast(Tone::Bad, format!("Schema diff failed: {e}")),
            },
            Msg::TableLineage(r, res) => {
                let res = res.map_err(|e| e.to_string());
                for tab in &mut self.tabs {
                    if let TabKind::Table(t) = &mut tab.kind
                        && t.r == r
                    {
                        t.lineage_loading = false;
                        t.lineage = Some(res.clone());
                    }
                }
            }
            // An answer of the server used before says nothing about this one.
            Msg::Models(url, _) if url != self.cfg.ai.url || !self.cfg.ai.enabled => {}
            Msg::Models(url, m) => {
                let found = m.is_some();
                let m = m.unwrap_or_default();
                let has = |n: &str| m.iter().any(|x| x == n || x.split(':').next() == Some(n));
                let prov = self.ai.client.provider();
                let openai = prov == crate::ai::Provider::OpenAi;
                let managed = matches!(prov, crate::ai::Provider::ClaudeCli | crate::ai::Provider::CodexCli | crate::ai::Provider::Antigravity | crate::ai::Provider::Anthropic);
                self.ai.ready = prov.supports_ghost() && (has(&self.cfg.ai.complete_model) || (openai && found && !self.cfg.ai.complete_model.is_empty()));
                self.ai.ask_ready = (managed && found) || has(&self.cfg.ai.ask_model) || (openai && found && !self.cfg.ai.ask_model.is_empty());
                if self.ai.ready && self.cfg.ai.ghost {
                    self.warm_model();
                }
                self.ai.models = m;
                if let Some(a) = self.ai.want.take() {
                    let m = &self.cfg.ai.ask_model;
                    match (self.ai.ask_ready, found) {
                        (true, _) => self.act(a),
                        (_, true) => self.toast(
                            Tone::Bad,
                            if prov == crate::ai::Provider::Ollama {
                                format!("Ollama does not have {m} yet. Run: ollama pull {m}")
                            } else {
                                format!("{} does not list {m} yet. Switch model in Space a p", prov.badge())
                            },
                        ),
                        _ if prov.cli_bin().is_some() => {
                            let bin = prov.cli_bin().unwrap();
                            if crate::ai::which_bin(bin).is_some() {
                                let login = prov.login_cmd().map(|c| c.join(" ")).unwrap_or_default();
                                self.open_ai_provider_picker();
                                self.toast(Tone::Warn, format!("{} is not signed in — press Enter or s to run `{login}`", prov.badge()));
                            } else {
                                self.toast(Tone::Bad, format!("`{bin}` CLI not found on PATH. Switch provider via Space a p"));
                            }
                        }
                        _ if prov == crate::ai::Provider::Anthropic => self.toast(Tone::Bad, "Set ANTHROPIC_API_KEY in your shell or switch provider (Ctrl+K → AI: Switch provider)"),
                        _ if openai => self.toast(Tone::Bad, format!("No OpenAI-compatible server answered at {url}. Check ai.url and ai.api_key_env in Space ,")),
                        _ => self.toast(Tone::Bad, format!("No Ollama at {url} (ollama.com), or click ✦ Ollama / Ctrl+K → AI: Switch provider for Claude/Codex")),
                    }
                }
            }
            Msg::AiText { id, text } => {
                let Some(w) = self.ai.work.as_mut().filter(|w| w.id == id) else { return };
                if w.sql {
                    w.push_text(&text);
                } else if let Some(Overlay::Cell(cv)) = &mut self.overlay {
                    cv.text.push_str(&text);
                }
            }
            Msg::AiThink { id, text } => {
                if let Some(w) = self.ai.work.as_mut().filter(|w| w.id == id) {
                    w.push_think(&text);
                }
            }
            Msg::AiGrounded { id, tables, has_context, notes } => {
                if let Some(w) = self.ai.work.as_mut().filter(|w| w.id == id) {
                    (w.grounded, w.has_context, w.used) = (tables, has_context, notes);
                }
            }
            Msg::NoteSaved { from, note, res } => self.note_saved(from, &note, res),
            Msg::Notes(b) => self.list_notes(b),
            Msg::AiStep { id, step, why } => {
                if let Some(w) = self.ai.work.as_mut().filter(|w| w.id == id) {
                    w.push_step(step, why);
                }
            }
            Msg::AiAct { id, at, act } => {
                if let Some(w) = self.ai.work.as_mut().filter(|w| w.id == id) {
                    let chat = w.tab;
                    w.put_act(at, act.clone());
                    self.fill_steps(chat, &act);
                }
            }
            Msg::AiRows(r) => self.ai.keep_rows(r),
            Msg::AiStepRows { tab, run, act, res } => self.got_step_rows(tab, run, &act, res),
            Msg::AiAllow { id, ask } => self.ai_asks(id, ask),
            Msg::AiJob { id, job } => match self.ai.work.as_mut().filter(|w| w.id == id) {
                Some(w) => w.job = job,
                // It was stopped while the query started.
                None => job.into_iter().for_each(|j| self.send_cancel(j)),
            },
            Msg::AiBill(job) => self.note_spend(&job),
            Msg::Samples(t, s) => _ = self.cat.samples.insert(t, s),
            Msg::AiDone { id, res, sql, bad, note } => {
                let Some(w) = self.ai.work.take_if(|w| w.id == id) else { return };
                let tab = w.tab;
                let thought_rec = (!w.full_thinking.trim().is_empty()).then(|| {
                    let ms = w.thought_ms.unwrap_or_else(|| w.think_since.map_or(0, |t0| t0.elapsed().as_millis() as u64));
                    (ms, self.ai.client.provider().badge().to_string(), w.full_thinking)
                });
                match res {
                    Ok(s) if sql && self.q_by(tab).is_none_or(|q| q.ed.statement_or(&w.stmt).is_none()) => {
                        // What it was about has been edited or closed meanwhile.
                        let here = self.active;
                        self.new_query(&s, None);
                        let title = self.tab().title.clone();
                        self.switch(here);
                        self.toast(Tone::Info, format!("Your query has changed since, so the draft is in the tab \"{title}\""));
                    }
                    Ok(s) if sql => {
                        if let Some(q) = self.q_by(tab) {
                            let r = q.ed.statement_or(&w.stmt).unwrap_or(q.ed.body());
                            // Replaces the statement as one undoable edit.
                            q.ed.replace(r.0..r.1, &s);
                            q.popup = None;
                            q.ghost = None;
                            if thought_rec.is_some() {
                                q.last_thought = thought_rec;
                            }
                        }
                        self.after_input();
                        if bad {
                            self.toast(Tone::Bad, format!("{}'s draft still has an error, shown below it. Ctrl+Z restores yours", self.ai.client.provider().badge()));
                        } else {
                            self.toast(if note.1 { Tone::Warn } else { Tone::Good }, format!("BigQuery accepts this draft. {}Check that it answers your question", note.0));
                        }
                    }
                    Ok(_) => {}
                    Err(e) => {
                        self.toast(Tone::Bad, format!("{} error: {e}", self.ai.client.provider().badge()));
                        self.ai_failed(&e.to_string());
                    }
                }
                self.fetch_usage(false);
            }
            Msg::AiChatDone { id, res } => self.finish_ai_chat_turn(id, res),
            Msg::ExportProgress(id, a, b) => {
                if id == self.export_id {
                    self.exporting = Some((a, b));
                }
            }
            Msg::ExportDone(id, res) => {
                if id != self.export_id {
                    return;
                }
                self.exporting = None;
                match res {
                    Ok((p, n)) => {
                        let home = dirs::home_dir().unwrap_or_default();
                        let shown = p.strip_prefix(&home).map_or_else(|_| p.display().to_string(), |r| format!("~/{}", r.display()));
                        self.toast(Tone::Good, format!("Wrote {} rows to {shown}", util::count(n)));
                    }
                    Err(e) => self.toast(Tone::Bad, format!("Export failed: {e}")),
                }
            }
            Msg::Toast(t, s) => self.toast(t, s),
            Msg::Priced { tab, key, res } if self.tab().id == tab => self.priced(key, res),
            Msg::Priced { .. } => {}
            Msg::SliceJob { tab, key, job } => self.slice_job(tab, key, job),
            Msg::Sliced { tab, key, res } => self.sliced(tab, key, res),
            Msg::Derived { tab, id, sheet } => self.derived(tab, id, sheet),
            Msg::Opened { tab, res } => self.opened(tab, res),
            Msg::Profiled { tab, id, key, profile } => {
                self.profiling = false;
                if let Some(g) = self.tab_grid(tab).filter(|g| g.gen_id == id && g.profile_key() == Some(key)) {
                    g.profile = Some((key, profile));
                }
            }
            Msg::Savings { of, list, sizes } => self.saved(of, list, sizes),
            Msg::Versus { key, res } => self.versus_answer(key, res),
            Msg::Compared { tab, id, res, failed } => self.compared(tab, id, res, failed),
            Msg::NextProof { key, bytes } => self.next_proof(key, bytes),
            Msg::SaveTablePriced { key, res } => self.save_table_priced(key, res),
            Msg::Materialized { dest, res } => self.materialized(dest, res),
            Msg::ChildJobs { tab, run, res } => self.got_child_jobs(tab, run, res),
            Msg::ChildResult { tab, run, idx, job, res } => self.got_child_result(tab, run, idx, job, res),
            Msg::DashDry { tab, key, res } => self.got_dash_dry(tab, key, res),
            Msg::DashResult { tab, run_id, took, res } => self.got_dash_result(tab, run_id, took, res),
            Msg::StudioPreview { run_id, res } => self.got_studio_preview(run_id, res),
            Msg::DashFilterOptions { tab, idx, res } => self.got_dash_filter_options(tab, idx, res),
            // Anything that changed the history meanwhile has read all of it.
            Msg::History(res) => {
                if self.history_partial {
                    match res {
                        Ok(v) => self.set_history(v),
                        Err(_) => self.reload_history(),
                    }
                }
            }
            Msg::CachedSchemas(infos) => {
                for i in infos {
                    self.cat.infos.entry(i.r.clone()).or_insert_with(|| Arc::new(i));
                }
            }
        }
    }

    pub(super) fn tab_grid(&mut self, tab: u64) -> Option<&mut Grid> {
        self.tabs.iter_mut().find(|t| t.id == tab)?.grid()
    }

    /// The grid with this id, which may be waiting under a slice of it.
    fn grid_by(&mut self, tab: u64, gen_id: u64) -> Option<&mut Grid> {
        let mut g = self.tab_grid(tab)?;
        while g.gen_id != gen_id {
            g = g.parent.as_deref_mut()?;
        }
        Some(g)
    }

    fn finish_run(&mut self, tab: u64, run: u64, job: JobId, res: Result<FirstPage>) {
        let ran = self.q_by(tab).map(|q| q.sql.clone());
        let follow = ran.and_then(|s| self.follow(&s));
        let Some(q) = self.q_by(tab).filter(|q| q.run_id == run) else { return };
        let RunState::Running { since, cancel, .. } = q.state else { return };
        q.follow = follow;
        if !job.id.is_empty() {
            q.job_id = Some(job.clone());
        }
        q.took = since.elapsed().as_millis() as i64;
        let mut h = HistoryItem { sql: q.sql.clone(), project: q.project.clone(), at: util::now_ms(), ms: q.took, rows: -1, ..Default::default() };
        if let Dry::Ok(d) = &q.dry {
            h.bytes = d.bytes as i64;
        }
        match res {
            Ok(p) => {
                q.affected = p.affected;
                h.rows = p.affected.unwrap_or(p.total as i64);
                q.state = RunState::Done;
                q.at = h.at;
                q.grid = (!p.frame.fields.is_empty())
                    .then(|| Grid::new(Sheet::new("results", Kind::Data, Arc::new(p.frame)), Some(Source::Job(job.clone())), p.total, run));
                let verdict = q.grid.as_mut().and_then(|g| {
                    let s = &mut g.sheets[0];
                    crate::grid::join::adopt(s, &q.sql).then(|| s.diff.as_ref().and_then(|d| d.part[1]))
                });
                let none = verdict.is_some() && p.total == 0;
                let ddl = q.grid.is_none();
                if !ddl && self.tab().id == tab {
                    self.show(What::Rows(tab));
                }
                let facts = match p.affected {
                    Some(n) => format!("{} rows changed", util::short_count(n.max(0) as u64)),
                    None if ddl => "done".into(),
                    None => format!("{} row{}", util::short_count(p.total), if p.total == 1 { "" } else { "s" }),
                };
                self.ended_well(tab, run, facts, h.ms);
                self.fetch_job_info(tab, run, job);
                self.load_rows(tab, self.cfg.autoload_rows);
                if ddl {
                    self.refresh_catalog();
                }
                // The answer matters here, not the SQL that found it.
                if verdict.is_some() && self.tab().id == tab && self.focus == Focus::Results {
                    self.layout.zoom = true;
                }
                if none {
                    self.toast(Tone::Good, "No differences: every row has an equal partner");
                } else if let Some(Some((n, all))) = verdict {
                    self.toast(Tone::Warn, format!("Showing the first {} of {} differences. The counts in the heading cover all of them", util::count(n), util::count(all)));
                }
            }
            Err(e) => {
                let m = e.to_string();
                h.error = Some(m.clone());
                q.state = RunState::Failed(m.clone());
                q.grid = None;
                if self.long(h.ms) && !cancel && !m.contains("was cancelled") {
                    self.tell(tab, false, util::one_line(&m, 160));
                }
            }
        }
        self.record_run(h);
    }

    /// Records a completed query in SQLite and in what is kept in memory,
    /// without reading or hashing the whole history again.
    fn record_run(&mut self, mut h: HistoryItem) {
        self.whole_history();
        let chosen = self.chosen_past();
        h.sql = h.sql.trim().to_string();
        h.id = self.store.record(&h, false).unwrap_or(0);
        h.from_bqx = true;
        h.runs = 1;
        // Without a store the text has to tell whether it ran before.
        let same = |x: &HistoryItem| if h.id > 0 { x.id == h.id } else { x.project == h.project && x.sql == h.sql };
        if let Some(pos) = self.history.iter().position(same) {
            let old = self.history.remove(pos);
            h = HistoryItem { id: old.id, runs: old.runs + 1, starred: old.starred, name: old.name, ..h };
        }
        if h.error.is_none() {
            self.cat.note_usage(&h.sql, &h.project, 1);
            self.learn_lines(&[&h.sql], true);
        }
        self.history.insert(0, h);
        self.repick(chosen);
    }

    /// Keeps a query under a name.
    pub(super) fn save_named(&mut self, project: &str, sql: &str, name: &str) -> Result<()> {
        self.whole_history();
        let h = self.store.save_named(project, sql, name)?;
        match self.history.iter_mut().find(|x| x.id == h.id) {
            Some(old) => *old = h,
            None => {
                self.cat.note_usage(&h.sql, &h.project, 1);
                self.learn_lines(&[&h.sql], true);
                self.history.insert(0, h);
            }
        }
        Ok(())
    }

    /// Adds the lines of these queries to those that predictions come from.
    fn learn_lines(&mut self, sqls: &[&str], newest: bool) {
        let mut new: Vec<String> = vec![];
        for l in sqls.iter().flat_map(|s| lines_of(s)) {
            if !new.iter().rev().chain(&self.hist_lines).take(64).any(|x| x.eq_ignore_ascii_case(l)) {
                new.push(l.to_string());
            }
        }
        let at = if newest { 0 } else { self.hist_lines.len() };
        self.hist_lines.splice(at..at, new);
        self.hist_lines.truncate(MAX_LINES);
    }

    /// What earlier runs of a query took, whatever its literals were. Quick
    /// ones say nothing: they came from the cache or are not worth a word.
    fn usual(&self, sql: &str, project: &str) -> Option<Usual> {
        let near = |h: &&HistoryItem| h.ms >= 1000 && h.error.is_none() && h.project == project && h.sql.len().abs_diff(sql.len()) <= 40;
        let shape = sql::shape(sql);
        let like = self.history.iter().take(5000).filter(near).take(200).filter(|h| sql::shape(&h.sql) == shape);
        let mut ms: Vec<i64> = like.take(5).map(|h| h.ms).collect();
        ms.sort_unstable();
        Some(Usual { ms: *ms.get(ms.len() / 2)?, runs: ms.len() })
    }

    /// Whether something that took this long is worth telling.
    fn long(&self, ms: i64) -> bool {
        self.cfg.notify_after_s > 0 && ms >= i64::from(self.cfg.notify_after_s) * 1000
    }

    /// A long query ended well. Its cost arrives a moment later.
    fn ended_well(&mut self, tab: u64, run: u64, facts: String, ms: i64) {
        if self.long(ms) {
            self.ended.push(Ended { tab, run, facts: vec![facts, util::duration(ms)], until: Instant::now() + Duration::from_secs(3) });
        }
    }

    /// Says how a query ended: on the desktop to someone who is elsewhere, in
    /// the app to someone in another tab, and not at all to who is looking.
    /// Not every terminal reports the focus; then silence has to do.
    fn away(&self) -> bool {
        self.focused.map_or_else(|| self.touched.elapsed() >= Duration::from_secs(10), |f| !f)
    }

    fn tell(&mut self, tab: u64, good: bool, facts: String) {
        let Some(name) = self.tabs.iter().find(|t| t.id == tab).map(|t| t.title.clone()) else { return };
        let away = self.away();
        let title = format!("{name} {}", if good { "finished" } else { "failed" });
        if away {
            self.notices.push((title, facts));
        } else if self.tab().id != tab {
            self.toast(if good { Tone::Good } else { Tone::Bad }, format!("{title}: {facts}"));
        }
    }

    fn note_spend(&mut self, job: &Job) {
        if job.billed > 0 {
            let _ = self.store.add_spend(&job.id.id, job.created, job.billed);
            self.spend_today = self.store.spend_since(util::midnight_ms());
        }
    }

    /// Adds jobs run outside bqx (web UI, bq CLI) to the searchable history.
    fn import(&mut self, project: &str, jobs: Vec<Job>) {
        let mut items = vec![];
        let mut spend = vec![];
        for j in jobs {
            if j.billed > 0 {
                spend.push((j.id.id.clone(), j.created, j.billed));
            }
            if !j.generated() {
                items.push(HistoryItem {
                    ms: j.elapsed(),
                    sql: j.sql,
                    project: project.into(),
                    at: j.created,
                    bytes: j.bytes,
                    rows: -1,
                    error: j.error,
                    from_bqx: j.from_bqx,
                    ..Default::default()
                });
            }
        }
        if items.is_empty() && spend.is_empty() {
            return;
        }
        self.whole_history();
        let chosen = self.chosen_past();
        let Ok(stored) = self.store.import(&items, &spend) else { return };
        self.spend_today = self.store.spend_since(util::midnight_ms());
        if stored.is_empty() {
            return;
        }
        // Pages of 500 jobs arrive one after another: only their rows change.
        let mut stored: HashMap<i64, HistoryItem> = stored.into_iter().map(|h| (h.id, h)).collect();
        for h in &mut self.history {
            if let Some(new) = stored.remove(&h.id) {
                *h = new;
            }
        }
        let mut new: Vec<HistoryItem> = stored.into_values().collect();
        new.sort_by_key(|h| std::cmp::Reverse(h.at));
        // As in `learn_history`, only the newest queries say what is in use.
        let since = self.history.get(HISTORY_HEAD).map_or(i64::MIN, |h| h.at);
        let good: Vec<&HistoryItem> = new.iter().filter(|h| h.error.is_none() && h.at > since).collect();
        good.iter().for_each(|h| self.cat.note_usage(&h.sql, &h.project, h.runs.max(1) as u32));
        let newest = self.history.first().is_none_or(|h| new.first().is_some_and(|n| n.at > h.at));
        self.learn_lines(&good.iter().map(|h| h.sql.as_str()).collect::<Vec<_>>(), newest);
        self.history.extend(new);
        self.history.sort_by_key(|h| std::cmp::Reverse(h.at));
        self.repick(chosen);
    }

    // ---- explorer ------------------------------------------------------

    /// Listings arrive by the hundred, so the views catch up in batches.
    fn catalog_changed(&mut self) {
        self.learn_schemas();
        let at = Instant::now() + Duration::from_millis(if self.explorer.nodes.len() < 200 && !self.browsing() { 0 } else { 150 });
        self.timers.catalog_at.get_or_insert(at);
        if at <= Instant::now() {
            self.timers.catalog_at = None;
            self.rebuild_nodes();
        }
    }

    /// Fetches the columns of the tables used most, once per project, so that
    /// completion and column search know them from the start.
    fn learn_schemas(&mut self) {
        let p = &self.project;
        if self.learned.contains(p) || !self.cat.tables.keys().any(|k| k.0 == *p) {
            return;
        }
        self.learned.insert(p.clone());
        let mut top: Vec<_> = self.cat.usage.iter().filter(|(r, _)| r.project == self.project && !r.table.ends_with('*')).map(|(r, n)| (std::cmp::Reverse(*n), r.full(), r.clone())).collect();
        top.sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
        for (_, _, r) in top.into_iter().take(24) {
            // Queries may name tables that no longer exist.
            if self.cat.tables.get(&(r.project.clone(), r.dataset.clone())).is_some_and(|v| v.iter().any(|t| t.id == r.table)) {
                self.fetch_table(&r, false);
            }
        }
    }

    fn browsing(&self) -> bool {
        self.tabs.iter().any(|t| matches!(t.kind, TabKind::Catalog(_)))
    }

    /// The current project, then those used most, then by name. Many projects
    /// sharing a first word fold into one entry.
    fn project_nodes(&self) -> Vec<Node> {
        let mut used: HashMap<&str, u32> = HashMap::new();
        self.cat.usage.iter().for_each(|(r, n)| *used.entry(&r.project).or_default() += n);
        let mut all: Vec<&String> = self.cat.projects.iter().chain(&self.cfg.extra_projects).filter(|p| **p != self.project && !p.is_empty()).collect();
        all.sort_by_key(|p| (std::cmp::Reverse(used.get(p.as_str()).copied().unwrap_or(0)), p.as_str() == "bigquery-public-data", p.as_str()));
        all.dedup();
        let word = |p: &str| p.split(['-', '_']).next().unwrap_or(p).to_string();
        let mut sizes: HashMap<String, usize> = HashMap::new();
        let fold = all.len() > 15;
        // Projects in use stay in plain sight.
        // An open one leaves a closed group, but stays where it is in an open one.
        let loose = |p: &str| used.contains_key(p) || (self.explorer.open.contains(p) && !self.explorer.open.contains(&format!("group/{}", word(p))));
        all.iter().filter(|p| fold && !loose(p)).for_each(|p| *sizes.entry(word(p)).or_default() += 1);
        let mut out: Vec<Node> = Some(self.project.clone()).filter(|p| !p.is_empty()).map(Node::Project).into_iter().collect();
        let mut done = HashSet::new();
        for p in &all {
            let w = word(p);
            let n = sizes.get(&w).copied().unwrap_or(0);
            if n < 3 || loose(p) {
                out.push(Node::Project((*p).clone()));
            } else if done.insert(w.clone()) {
                let key = format!("group/{w}");
                let open = self.explorer.open.contains(&key);
                out.push(Node::Group(key, format!("{w}-*"), n));
                if open {
                    out.extend(all.iter().filter(|p| !loose(p) && word(p) == w).map(|p| Node::Project((*p).clone())));
                }
            }
        }
        out
    }

    /// Tables the user actually queries in this project.
    pub fn favourites(&self) -> Vec<(TableRef, TableItem)> {
        let mut v: Vec<_> = self.cat.usage.iter().filter(|(r, n)| r.project == self.project && **n > 1).collect();
        v.sort_unstable_by(|a, b| b.1.cmp(a.1).then_with(|| (&a.0.dataset, &a.0.table).cmp(&(&b.0.dataset, &b.0.table))));
        v.into_iter().filter_map(|(r, _)| Some((r.clone(), self.cat.listed(r)?.into_owned()))).take(12).collect()
    }

    pub fn rebuild_nodes(&mut self) {
        let keep = self.explorer.nodes.get(self.explorer.sel).cloned();
        let mut out = vec![];
        let e = &self.explorer;
        if e.filter.is_empty() {
            let mut top = self.favourites();
            top.truncate(6);
            if !top.is_empty() {
                out.push(Node::Group("used".into(), "most used".into(), top.len()));
                if !e.open.contains("used") {
                    out.extend(top.into_iter().map(|(r, t)| Node::Table(r, t, true)));
                }
            }
            for n in self.project_nodes() {
                let Node::Project(p) = &n else {
                    out.push(n);
                    continue;
                };
                let p = p.clone();
                out.push(n);
                if !e.open.contains(&p) {
                    continue;
                }
                if let Some(m) = e.errors.get(&p) {
                    out.push(Node::Note(m.clone()));
                }
                let Some(v) = self.cat.datasets.get(&p) else { continue };
                if v.is_empty() {
                    out.push(Node::Note("no datasets".into()));
                }
                for d in v {
                    out.push(Node::Dataset(p.clone(), d.id.clone()));
                    if !e.open.contains(&format!("{p}.{}", d.id)) {
                        continue;
                    }
                    match self.cat.tables.get(&(p.clone(), d.id.clone())) {
                        Some(t) if t.is_empty() => out.push(Node::Note("empty".into())),
                        Some(t) => out.extend(catalog::fold_shards(t).into_iter().map(|t| Node::Table(TableRef::new(&p, &d.id, &t.id), t.into_owned(), false))),
                        None => {}
                    }
                }
            }
        } else {
            let lower = e.filter.to_lowercase();
            out.extend(self.cat.projects.iter().chain(&self.cfg.extra_projects).filter(|p| util::contains_ci(p, &lower)).take(20).map(|p| Node::Project(p.clone())));
            // Datasets match by name, also when their tables are not known yet.
            let mut ds: Vec<(&String, &String)> = self.cat.datasets.iter().flat_map(|(p, v)| v.iter().map(move |d| (p, &d.id))).filter(|(_, d)| util::contains_ci(d, &lower)).collect();
            ds.sort_by_key(|(p, d)| (**p != self.project, d.len() != lower.len(), *p, *d));
            let mut nested = std::collections::HashSet::new();
            for (p, d) in ds.into_iter().take(100) {
                out.push(Node::Dataset(p.clone(), d.clone()));
                if e.open.contains(&format!("{p}.{d}")) {
                    nested.insert((p, d));
                    let ts = self.cat.tables.get(&(p.clone(), d.clone()));
                    out.extend(ts.into_iter().flat_map(|t| catalog::fold_shards(t)).map(|t| Node::Table(TableRef::new(p, d, &t.id), t.into_owned(), false)));
                }
            }
            let names = self.cat.names(&self.project, false);
            let found = self.explorer.fuzzy.rank(&self.explorer.filter, names.len(), |i| names.short(i));
            let found = found.into_iter().map(|i| names.get(i)).filter(|r| !nested.contains(&(&r.project, &r.dataset)));
            out.extend(found.take(500).filter_map(|r| Some(Node::Table(r.clone(), self.cat.listed(&r)?.into_owned(), true))));
        }
        let e = &mut self.explorer;
        e.nodes = out;
        e.sel = keep.and_then(|k| e.nodes.iter().position(|n| n.same(&k))).unwrap_or(e.sel).min(e.nodes.len().saturating_sub(1));
    }

    // ---- browse --------------------------------------------------------

    /// Opens every known table as a sheet, and fills in what is missing.
    pub(super) fn browse(&mut self) {
        let at = self.tabs.iter().position(|t| matches!(t.kind, TabKind::Catalog(_)));
        let i = at.unwrap_or_else(|| {
            let id = self.id();
            let f = self.catalog_frame();
            let total = f.len as u64;
            let s = Sheet::new("tables", Kind::Data, Arc::new(f));
            self.tabs.push(Tab { id, title: "tables".into(), kind: TabKind::Catalog(Box::new(Grid::new(s, None, total, id))) });
            self.tabs.len() - 1
        });
        self.switch(i);
        self.focus = Focus::Results;
        if at.is_some() {
            self.refresh_browse();
        }
        let mut all = vec![self.project.clone()];
        all.extend(self.cat.projects.iter().chain(&self.cfg.extra_projects).filter(|p| **p != self.project && *p != "bigquery-public-data").cloned());
        self.index(all, false);
    }

    fn catalog_frame(&self) -> crate::grid::frame::Frame {
        // What people ask first comes first: how big, how fresh, how used.
        let tys = [("table", Ty::String, Unit::Plain), ("dataset", Ty::String, Unit::Plain), ("size", Ty::Int, Unit::Bytes), ("rows", Ty::Int, Unit::Count), ("modified", Ty::Timestamp, Unit::Ago), ("used", Ty::Int, Unit::Count), ("project", Ty::String, Unit::Plain), ("type", Ty::String, Unit::Plain), ("partition", Ty::String, Unit::Plain)];
        let mut f = crate::grid::frame::Frame::new(tys.map(|(n, t, unit)| Field { unit, ..Field::new(n, t) }).into());
        let mut kind = (String::new(), String::new());
        self.cat.each(&self.project, false, |l| {
            if l.project == "bigquery-public-data" {
                return;
            }
            let t = &l.item;
            f.cols[0].push_str(&t.id);
            f.cols[1].push_str(l.dataset);
            if t.modified == 0 {
                (2..5).for_each(|c| f.cols[c].push_null());
            } else {
                f.cols[2].push_int(t.bytes);
                f.cols[3].push_int(t.rows);
                f.cols[4].push_int(t.modified * 1000);
            }
            f.cols[5].push_int(i64::from(l.used));
            f.cols[6].push_str(l.project);
            if kind.0 != t.kind {
                kind = (t.kind.clone(), t.kind.to_lowercase().replace('_', " "));
            }
            f.cols[7].push_str(&kind.1);
            match &t.partition {
                Some(p) => f.cols[8].push_str(&p.to_lowercase()),
                None => f.cols[8].push_str("–"),
            }
            f.len += 1;
        });
        f
    }

    /// New listings flow into the open sheet; filters and sorts stay.
    fn refresh_browse(&mut self) {
        if !self.browsing() {
            return;
        }
        let f = Arc::new(self.catalog_frame());
        for t in &mut self.tabs {
            if let TabKind::Catalog(g) = &mut t.kind {
                g.total = f.len as u64;
                let s = &mut g.sheets[0];
                let row = s.cur().map(|r| (s.frame.text(6, r), s.frame.text(1, r), s.frame.text(0, r)));
                s.selected.clear();
                s.frame = f.clone();
                s.rebuild();
                s.refit();
                if let Some(k) = row {
                    let same = |r: &u32| (f.text(6, *r as usize), f.text(1, *r as usize), f.text(0, *r as usize)) == k;
                    s.row = s.rows.iter().position(same).unwrap_or(0);
                }
            }
        }
    }

    /// Tables with known columns in the statement under the cursor (cached per
    /// `(tab, version, statement, project, schema count)` so unchanged frames are O(1)).
    pub fn scope_tables(&mut self) -> Vec<TableRef> {
        let project = self.project.clone();
        let tab_id = self.tabs[self.active].id;
        let infos_len = self.cat.infos.len();
        let (ver, stmt) = match &mut self.tabs[self.active].kind {
            TabKind::Query(q) => (q.ed.version, q.ed.statement()),
            _ => return vec![],
        };
        if let Some(c) = &self.scope_cache
            && c.tab_id == tab_id
            && c.ed_ver == ver
            && c.stmt == stmt
            && c.project == project
            && c.infos_len == infos_len
        {
            return c.tables.clone();
        }
        let TabKind::Query(q) = &self.tabs[self.active].kind else { return vec![] };
        let mut v = sql::scope::Ctx::new(q.ed.text(), q.ed.toks(), stmt, &project).tables();
        v.retain(|t| self.cat.infos.contains_key(&self.cat.concrete(t)));
        let mut seen = HashSet::new();
        v.retain(|t| seen.insert(t.clone()));
        v.truncate(3);
        self.scope_cache = Some(ScopeCache { tab_id, ed_ver: ver, stmt, project, infos_len, tables: v.clone() });
        v
    }

    /// The table on the current row of the browse sheet.
    pub(super) fn browsed(&mut self) -> Option<TableRef> {
        let TabKind::Catalog(g) = &mut self.tabs[self.active].kind else { return None };
        let s = g.top();
        // A chart of the list, or the numbers behind it, has no tables.
        let named = |c: usize, n: &str| s.frame.fields.get(c).is_some_and(|f| f.name == n);
        let r = s.cur().filter(|_| s.kind == Kind::Data && named(0, "table") && named(6, "project"))?;
        Some(TableRef::new(&s.frame.text(6, r), &s.frame.text(1, r), &s.frame.text(0, r)))
    }

    pub fn toggle_node(&mut self, open: Option<bool>) {
        let (key, p, d) = match self.explorer.nodes.get(self.explorer.sel).cloned() {
            Some(Node::Project(p)) => (p.clone(), p, None),
            Some(Node::Dataset(p, d)) => (format!("{p}.{d}"), p, Some(d)),
            Some(Node::Group(key, ..)) => {
                if !self.explorer.open.remove(&key) {
                    self.explorer.open.insert(key);
                }
                return self.rebuild_nodes();
            }
            _ => return,
        };
        let want = open.unwrap_or(!self.explorer.open.contains(&key));
        if !want {
            self.explorer.open.remove(&key);
        } else if self.explorer.open.insert(key) {
            match d {
                None => self.open_project(&p, false),
                Some(d) if !self.cat.tables.contains_key(&(p.clone(), d.clone())) => self.fetch_tables(&p, &d),
                _ => {}
            }
        }
        self.rebuild_nodes();
    }

    /// Shows a dataset in the explorer, with its tables.
    pub(super) fn reveal(&mut self, p: &str, d: &str) {
        self.focus = Focus::Explorer;
        let e = &mut self.explorer;
        e.filtering = false;
        e.filter.clear();
        e.open.insert(p.into());
        e.open.insert(format!("{p}.{d}"));
        if !self.cat.tables.contains_key(&(p.into(), d.into())) {
            self.fetch_tables(p, d);
        }
        self.rebuild_nodes();
        let find = |e: &Explorer| e.nodes.iter().position(|n| matches!(n, Node::Dataset(a, b) if a == p && b == d));
        if find(&self.explorer).is_none() {
            // Its project is folded into a group.
            self.explorer.filter = d.into();
            self.rebuild_nodes();
        }
        // Near the top, so that its tables are in view.
        self.explorer.sel = find(&self.explorer).unwrap_or(0);
        self.explorer.top = self.explorer.sel.saturating_sub(2);
    }

    /// The name of a table's columns at the cursor: `o.` in a query that joins
    /// `orders o` with something else, nothing when one table is read.
    pub(super) fn qualifier(&mut self, r: &TableRef) -> Option<String> {
        use sql::scope::{Ctx, Target};
        let project = self.project.clone();
        let TabKind::Query(q) = &self.tabs[self.active].kind else { return None };
        let c = Ctx::new(q.ed.text(), q.ed.toks(), q.ed.statement(), &project);
        let n = c.toks.len();
        let mut blocks: Vec<_> = std::iter::once(0..n).chain((0..n).filter(|&i| c.is(i, "(")).map(|i| i + 1..c.close(i))).collect();
        // Innermost block around the cursor that reads the table, else any.
        blocks.sort_by_key(|b| {
            let holds = c.toks.get(b.start).is_some_and(|t| t.start <= q.ed.cur) && c.toks.get(b.end).is_none_or(|t| q.ed.cur <= t.start);
            (!holds, b.len())
        });
        blocks.into_iter().find_map(|b| {
            let rels = c.rels(b);
            let own = rels.iter().find(|x| matches!(&x.target, Target::Table(t) if t == r || self.cat.concrete(t) == *r))?;
            Some((rels.len() > 1 && !own.alias.is_empty()).then(|| own.alias.clone()))
        })?
    }

    /// Resolves the table name under the editor cursor.
    pub fn table_at_cursor(&mut self) -> Option<TableRef> {
        let project = self.project.clone();
        let q = self.q()?;
        let c = sql::scope::Ctx::new(q.ed.text(), q.ed.toks(), q.ed.statement(), &project);
        let cur = q.ed.cur;
        let word: String = q.ed.toks().iter().filter(|t| t.start <= cur && cur <= t.end).map(|t| t.text(q.ed.text()).replace('`', "")).collect();
        let tables = c.tables();
        let rels = c.rels(0..c.toks.len());
        let by_alias = rels.iter().find(|r| r.alias.eq_ignore_ascii_case(&word)).and_then(|r| match &r.target {
            sql::scope::Target::Table(t) => Some(t.clone()),
            _ => None,
        });
        by_alias.or_else(|| tables.iter().find(|t| !word.is_empty() && t.full().contains(word.trim_matches('.'))).cloned()).or_else(|| tables.first().cloned())
    }

    /// Advice from cached schemas: partitioned tables read without a filter.
    pub fn lint(&self, target: Option<&(String, String, Ty)>) -> Option<String> {
        let TabKind::Query(q) = &self.tabs[self.active].kind else { return None };
        let Dry::Ok(d) = &q.dry else { return None };
        if d.statement != "SELECT" || d.bytes <= next::MIN_BILL {
            return None;
        }
        let (table, col, _) = target?;
        Some(format!("{table} is partitioned by {col}: filter on it to scan less"))
    }

    /// Returns `(table_name, partition_col, col_ty)` when the current SELECT
    /// references a partitioned table without filtering on its partition column.
    pub fn lint_target(&self) -> Option<(String, String, Ty)> {
        let TabKind::Query(q) = &self.tabs[self.active].kind else { return None };
        let sql = q.statement_text();
        let tables: Vec<TableRef> = match &q.dry {
            Dry::Ok(d) if d.statement == "SELECT" => d.tables.clone(),
            _ => {
                let first = sql.trim_start().as_bytes();
                if !["select", "with"].iter().any(|w| first.get(..w.len()).is_some_and(|f| f.eq_ignore_ascii_case(w.as_bytes()))) {
                    return None;
                }
                sql::scope::Ctx::new(q.ed.text(), q.ed.toks(), q.ed.statement(), &self.project).tables()
            }
        };
        tables.iter().find_map(|t| {
            let i = self.cat.infos.get(&self.cat.concrete(t))?;
            let (c, _) = i.partition.as_ref()?;
            if i.bytes == 0 || util::find_ci(sql, "where").is_some_and(|at| util::contains_ci(&sql[at..], &c.to_lowercase())) {
                return None;
            }
            let ty = i
                .fields
                .iter()
                .find(|f| f.name.eq_ignore_ascii_case(c))
                .map_or(Ty::Date, |f| f.ty);
            Some((t.table.clone(), c.clone(), ty))
        })
    }

    /// Injects a default 7-day partition filter into the active SELECT statement.
    pub fn add_partition_filter(&mut self) {
        let Some((table, col, ty)) = self.lint_target() else {
            return self.toast(Tone::Info, "No unfiltered partitioned table detected");
        };
        let Some(q) = self.q() else { return };
        let (a, b) = q.target();
        let stmt = q.ed.text()[a..b].to_string();
        let updated = sql::diag::inject_partition_filter(&stmt, &col, ty);
        if updated == stmt {
            return;
        }
        q.ed.replace(a..b, &updated);
        self.after_input();
        self.toast(Tone::Good, format!("Added partition filter on {table}.{col}"));
    }

    /// Suggests likely column names for BigQuery "Unrecognized name" errors
    /// using cached schemas of the tables referenced in the current query.
    pub fn error_suggestions(&self, err: &str) -> Vec<String> {
        if sql::diag::missing_identifier(err).is_none() {
            return vec![];
        }
        let TabKind::Query(q) = &self.tabs[self.active].kind else { return vec![] };
        let tables = sql::scope::Ctx::new(q.ed.text(), q.ed.toks(), q.ed.statement(), &self.project).tables();
        let mut cands = vec![];
        for t in tables {
            if let Some(info) = self.cat.infos.get(&self.cat.concrete(&t)) {
                cands.extend(sql::diag::collect_field_names(info.fields.iter()));
            }
        }
        sql::diag::suggest_columns(err, &cands)
    }

    /// Opens the `@param` editor overlay, optionally pre-selecting `focus_param`.
    pub fn open_params_overlay(&mut self, focus_param: Option<&str>) {
        let Some(q) = self.q() else { return };
        let all = q.detected_params();
        if all.is_empty() {
            return self.toast(Tone::Info, "No @parameters in this query");
        }
        let sel = focus_param
            .and_then(|name| all.iter().position(|p| p.name.eq_ignore_ascii_case(name)))
            .unwrap_or(0);
        let items = all
            .into_iter()
            .map(|p| {
                let v = if p.value.is_empty() {
                    self.store.get(&format!("param/{}", p.name)).unwrap_or_default()
                } else {
                    p.value.clone()
                };
                (p, overlay::Input::new(v))
            })
            .collect();
        self.overlay = Some(overlay::Overlay::Params { items, sel });
    }
}

/// Where the background of this terminal is remembered: several may be in use.
fn background_key() -> String {
    let var = |n: &str| std::env::var(n).unwrap_or_default();
    format!("background/{}/{}", var("TERM_PROGRAM"), var("TERM"))
}

fn tab_busy(t: &Tab) -> bool {
    match &t.kind {
        TabKind::Query(q) => matches!(q.state, RunState::Running { .. }) || matches!(q.dry, Dry::Pending) || q.grid.as_ref().is_some_and(Grid::busy),
        TabKind::Table(t) => t.grid.as_ref().map_or(t.page == TablePage::Preview && t.error.is_none(), Grid::busy),
        TabKind::Jobs(j) => j.loading,
        TabKind::Dashboard(d) => d.any_running() || d.total_dry().2,
        TabKind::File(g) => g.busy(),
        TabKind::Catalog(_) => false,
    }
}

impl QueryTab {
    /// Belongs to this file from now on, which holds `text`.
    pub fn link(&mut self, path: std::path::PathBuf, text: String) {
        // Started from another folder, a relative path would be another file.
        self.file_path = Some(std::path::absolute(&path).unwrap_or(path));
        // A text of an earlier session may be ahead of its file.
        let same = text.trim_end() == self.ed.text().trim_end();
        self.saved_version = Some(if same { self.ed.version } else { u64::MAX });
        self.file_was = same.then_some(text);
        self.named = true;
    }

    /// Nothing but closing brackets or quotes between the cursor and the end.
    pub fn at_line_end(&self) -> bool {
        let l = self.ed.line(self.ed.line_of(self.ed.cur));
        self.ed.text()[self.ed.cur..l.end].chars().all(|c| ")]'\"` ".contains(c))
    }
    /// The selection if it can run by itself, else the statement under the cursor.
    pub fn target(&self) -> (usize, usize) {
        self.ed.selection().filter(|_| !self.ed.in_block()).filter(|r| sql::runnable(&self.ed.text()[r.clone()])).map_or_else(|| self.ed.statement(), |r| (r.start, r.end))
    }
    pub fn statement_text(&self) -> &str {
        let (a, b) = self.target();
        &self.ed.text()[a..b]
    }
    /// SQL used for dry-run and execution: the temporary CTE preview if active,
    /// otherwise the active statement or selection.
    pub fn exec_sql(&self) -> &str {
        self.cte_override.as_ref().map(|(_, s)| s.as_str()).unwrap_or_else(|| self.statement_text())
    }
    /// Returns `(cte_name, preview_sql)` if the editor cursor currently sits inside a CTE.
    pub fn cte_at_cursor(&self) -> Option<(String, String)> {
        sql::cte_preview_sql(self.ed.text(), self.ed.toks(), self.ed.cur, 1000)
    }
    pub fn param_list(&self) -> Vec<Param> {
        if !self.ed.has_params() || self.params.is_empty() {
            return vec![];
        }
        let (s0, s1) = self.ed.statement();
        let sql = self.ed.text();
        let toks = self.ed.toks();
        let lo = toks.partition_point(|t| t.start < s0);
        let used: HashSet<String> = toks[lo..]
            .iter()
            .take_while(|t| t.end <= s1)
            .filter(|t| t.kind == sql::Kind::Param && !t.text(sql).starts_with("@@"))
            .map(|t| t.text(sql)[1..].to_lowercase())
            .collect();
        let mut v: Vec<Param> = self
            .params
            .iter()
            .filter(|(n, _)| used.contains(&n.to_lowercase()))
            .map(|(n, (ty, v))| Param { name: n.clone(), ty: *ty, value: v.clone() })
            .collect();
        v.sort_by(|a, b| a.name.cmp(&b.name));
        v
    }

    /// Returns all `@param` placeholders in the current statement, merging known
    /// dry-run types/values with newly typed `@param` tokens before dry-run finishes.
    pub fn detected_params(&self) -> Vec<Param> {
        // O(1) fast path: 95%+ of queries have no `@param` tokens at all.
        if !self.ed.has_params() {
            return vec![];
        }
        let (s0, s1) = self.ed.statement();
        let sql = self.ed.text();
        let toks = self.ed.toks();
        let lo = toks.partition_point(|t| t.start < s0);
        let mut by_lo: HashMap<String, Param> = HashMap::new();
        for (n, (ty, v)) in &self.params {
            by_lo.insert(n.to_lowercase(), Param { name: n.clone(), ty: *ty, value: v.clone() });
        }
        let mut out: Vec<Param> = vec![];
        let mut seen: HashSet<String> = HashSet::new();
        for t in toks[lo..].iter().take_while(|t| t.end <= s1) {
            if t.kind != sql::Kind::Param {
                continue;
            }
            let raw = t.text(sql);
            if raw.starts_with("@@") || raw.len() < 2 {
                continue;
            }
            let name = &raw[1..];
            let lo_name = name.to_lowercase();
            if !seen.insert(lo_name.clone()) {
                continue;
            }
            let p = by_lo.remove(&lo_name).unwrap_or_else(|| Param { name: name.into(), ty: Ty::String, value: String::new() });
            out.push(p);
        }
        out
    }
}

/// A statement begins with a keyword; anything else is a typo in progress, and
/// a model would only build on it.
fn starts_sane(stmt: &str) -> bool {
    // The first word is enough; the rest may be thousands of lines.
    let stmt = sql::skip_comments(stmt);
    let stmt = &stmt[..stmt.floor_char_boundary(100)];
    sql::lex(stmt).iter().find(|t| t.kind != sql::Kind::Comment).is_some_and(|t| t.kind == sql::Kind::Keyword || t.text(stmt) == "(")
}

/// Whether a model's continuation uses only names that exist: columns of the
/// tables in scope, aliases, or names already in the query.
fn plausible(ed: &Editor, ghost: &str, project: &str, cat: &Catalog) -> bool {
    let text = format!("{}{ghost}", &ed.text()[ed.statement().0.min(ed.cur)..ed.cur]);
    let at = text.len() - ghost.len();
    let toks = sql::lex(&text);
    let c = sql::scope::Ctx::new(&text, &toks, (0, text.len()), project);
    let mut known: HashSet<String> = c.ctes.iter().map(|c| c.0.to_lowercase()).collect();
    for t in c.tables() {
        known.extend([&t.project, &t.dataset, &t.table].map(|s| s.to_lowercase()));
        let real = cat.tables.get(&(t.project.clone(), t.dataset.clone())).is_none_or(|v| v.iter().any(|x| x.id == t.table));
        if !real {
            return false;
        }
        let Some(f) = cat.fields(&t) else { continue };
        known.extend(f.iter().flat_map(|f| std::iter::once(&f.name).chain(f.fields.iter().map(|s| &s.name))).map(|s| s.to_lowercase()));
    }
    known.extend((0..toks.len()).filter(|&i| toks[i].start < at).map(|i| toks[i].text(&text).to_lowercase()));
    let t = |i: usize| toks.get(i).map_or("", |k| k.text(&text));
    // Aliases introduced by the suggestion itself.
    known.extend((1..toks.len()).filter(|&i| t(i - 1).eq_ignore_ascii_case("as")).map(|i| t(i).to_lowercase()));
    (0..toks.len()).filter(|&i| toks[i].end > at && toks[i].kind == sql::Kind::Ident).all(|i| t(i + 1) == "(" || known.contains(&t(i).to_lowercase()))
}

pub fn dry_key(q: &QueryTab) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (&q.project, q.exec_sql()).hash(&mut h);
    h.finish()
}

/// Where `typed` ends inside `full`, ignoring case and whitespace differences.
fn prefix_end(full: &str, typed: &str) -> Option<usize> {
    let mut f = full.char_indices().peekable();
    let mut t = typed.chars().peekable();
    let mut end = 0;
    while let Some(c) = t.next() {
        if c.is_whitespace() {
            while t.peek().is_some_and(|c| c.is_whitespace()) {
                t.next();
            }
            if !f.peek().is_some_and(|(_, c)| c.is_whitespace()) {
                return None;
            }
            while let Some((i, w)) = f.next_if(|(_, c)| c.is_whitespace()) {
                end = i + w.len_utf8();
            }
            continue;
        }
        let (i, x) = f.next()?;
        if !x.eq_ignore_ascii_case(&c) {
            return None;
        }
        end = i + x.len_utf8();
    }
    Some(end)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_draft_needs_a_statement_to_continue() {
        let long = format!("-- {}\n/* {} */\n", "note ".repeat(60), "more\n".repeat(60));
        for (s, yes) in [("select a", true), ("(select a", true), ("selec", false), ("", false), ("-- select", false), ("  \n with a as", true)] {
            assert_eq!(starts_sane(s), yes, "{s}");
            assert_eq!(starts_sane(&format!("{long}{s}")), yes, "{s} after comments");
        }
        assert!(starts_sane(&format!("select '{}'", "é".repeat(300))));
    }

    #[test]
    fn prefix_matching_ignores_layout() {
        let q = "SELECT  a\nFROM t WHERE x";
        assert_eq!(&q[prefix_end(q, "select a from").unwrap()..], " t WHERE x");
        assert_eq!(&q[prefix_end(q, "select a ").unwrap()..], "FROM t WHERE x");
        assert_eq!(prefix_end(q, "select b"), None);
        assert_eq!(prefix_end("ab", "abc"), None);
    }
}

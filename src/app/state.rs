//! Plain data owned by the UI thread.
use crate::bq::client::Source;
use crate::bq::types::*;
use crate::editor::Editor;
use crate::grid::ops::Profile;
use crate::grid::sheet::Sheet;
use crate::sql::complete::Completion;
use super::compare::Past;
use super::slice::{Slice, Slicing};
use crate::grid::remote::Remote;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::Instant;

/// Pane geometry, visibility and split settings owned by the UI thread.
pub struct Layout {
    pub zoom: bool,
    /// The explorer is a sidebar. Otherwise it floats while it has the focus.
    pub show_explorer: bool,
    /// `None` keeps the column profile panel off by default until toggled (`i` / `Profile i`).
    pub show_profile: Option<bool>,
    /// Whether the last frame had a profile.
    pub profiling: bool,
    pub show_columns: bool,
    /// Full table names (`project.dataset.table`) currently collapsed in the Schema sidebar.
    pub collapsed_tables: HashSet<String>,
    /// Share of the height given to the editor, in percent.
    pub split: u16,
    /// The user dragged the divider, so automatic sizing stays out of the way.
    pub split_set: bool,
    pub explorer_w: Option<u16>,
    pub area: Rect,
    /// Cached lowercased editor tokens for the columns sidebar: `(tab_id, ed_version, set)`.
    pub cols_used: (u64, u64, crate::grid::FxHashSet<u64>),
}

impl Default for Layout {
    fn default() -> Self {
        Self {
            zoom: false,
            show_explorer: false,
            show_profile: None,
            profiling: false,
            show_columns: false,
            collapsed_tables: HashSet::new(),
            split: 45,
            split_set: false,
            explorer_w: None,
            area: Rect::default(),
            cols_used: (0, 0, Default::default()),
        }
    }
}

/// Model client, capability flags and in-flight AI task.
pub struct AiSession {
    pub client: crate::ai::Ai,
    pub ready: bool,
    pub ask_ready: bool,
    /// What to do once the server says that the model is there.
    pub want: Option<super::Action>,
    /// Models the server reports.
    pub models: Vec<String>,
    /// Auto-detected AI providers available on this machine.
    pub detected: Vec<crate::ai::DetectedProvider>,
    /// What is left of the subscriptions.
    pub limits: super::ai_usage::Limits,
    pub work: Option<AiWork>,
    /// Results of its latest queries, newest first.
    pub rows: VecDeque<AiRows>,
    /// Hosted provider key (`provider:url`) the user explicitly approved sending schemas to.
    pub confirmed_remote: Option<String>,
    /// Dashboard prompt preserved across one-time privacy confirmation / model probe.
    pub pending_dash_prompt: Option<(String, bool)>,
}

impl AiSession {
    pub fn new(client: crate::ai::Ai) -> Self {
        Self { client, ready: false, ask_ready: false, want: None, models: vec![], detected: vec![], limits: Default::default(), work: None, rows: VecDeque::new(), confirmed_remote: None, pending_dash_prompt: None }
    }

    /// Keeps a result as long as there is room. The newest always stays.
    pub fn keep_rows(&mut self, new: AiRows) {
        const ROOM: usize = 100 << 20;
        self.rows.push_front(new);
        let mut bytes = 0;
        let fit = self.rows.iter().take_while(|r| {
            bytes += r.frame.bytes();
            bytes <= ROOM
        });
        let n = fit.count().max(1);
        self.rows.truncate(n);
    }
}

/// Debounce and background-refresh deadlines.
#[derive(Default)]
pub struct Timers {
    pub dry_at: Option<Instant>,
    /// When the statement under the cursor last became another one.
    pub changed: Option<Instant>,
    pub ghost_at: Option<Instant>,
    pub peek_at: Option<Instant>,
    pub save_at: Option<Instant>,
    pub detail_at: Option<Instant>,
    pub catalog_at: Option<Instant>,
}

/// Vim macro registers and active recording/playback state.
pub struct Macros {
    pub regs: HashMap<char, Vec<KeyEvent>>,
    pub recording: Option<(char, Vec<KeyEvent>)>,
    pub last: char,
    pub playing: bool,
}

impl Default for Macros {
    fn default() -> Self {
        Self { regs: HashMap::new(), recording: None, last: '@', playing: false }
    }
}

/// Pointer hover, drag, double-click tracking and the last frame's hit map.
#[derive(Default)]
pub struct Pointer {
    pub hover: Option<(u16, u16)>,
    pub drag: Option<super::mouse::Drag>,
    pub click: Option<(Instant, u16, u16)>,
    pub hits: Vec<(Rect, Hit)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Focus {
    Explorer,
    Editor,
    Results,
}

/// Outcome of the background dry run for the statement under the cursor.
#[derive(Clone, Default)]
pub enum Dry {
    #[default]
    Idle,
    Pending,
    Ok(Arc<DryRun>),
    /// Message, and the byte offset in the editor it refers to.
    Err(String, Option<usize>),
}

#[derive(Default)]
pub enum RunState {
    #[default]
    Idle,
    Running {
        since: Instant,
        job: Option<JobId>,
        cancel: bool,
        /// The job as BigQuery last described it.
        live: Option<Live>,
        usual: Option<Usual>,
    },
    Done,
    Failed(String),
}

/// A running job. The share that is done moves there instead of jumping.
pub struct Live {
    pub job: Box<Job>,
    from: f32,
    at: Instant,
}

impl Live {
    pub fn new(job: Job, before: Option<&Self>) -> Self {
        Self { job: Box::new(job), from: before.map_or(0.0, Self::shown), at: Instant::now() }
    }

    /// Finished and planned units of work, over all stages.
    pub fn units(j: &Job) -> (i64, i64) {
        j.stages.iter().fold((0, 0), |a, s| (a.0 + s.done, a.1 + s.total))
    }

    pub fn shown(&self) -> f32 {
        let (done, total) = Self::units(&self.job);
        let to = done as f32 / total.max(1) as f32;
        self.from + (to - self.from) * (self.at.elapsed().as_secs_f32() / 0.8).min(1.0)
    }
}

/// A long query that ended, until its cost is known as well.
pub struct Ended {
    pub tab: u64,
    pub run: u64,
    pub facts: Vec<String>,
    /// Without an answer by then the cost is left out.
    pub until: Instant,
}

/// How long runs of a query took before.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Usual {
    pub ms: i64,
    pub runs: usize,
}

/// A stack of sheets plus where further rows come from.
pub struct Grid {
    pub sheets: Vec<Sheet>,
    pub source: Option<Source>,
    pub fields: Arc<Vec<Field>>,
    pub total: u64,
    pub loading: bool,
    /// Identifies the load, so pages from an older one are dropped.
    pub gen_id: u64,
    pub profile: Option<(ProfileKey, Profile)>,
    /// Aggregation asked for while rows were still arriving.
    /// With the column it was asked for.
    pub pending: Option<(Slice, usize)>,
    /// The rows this one was cut from; `q` returns to them.
    pub parent: Option<Box<Grid>>,
    /// What a drill-down left, until its slice has arrived.
    pub drilled: Option<Drilled>,
    /// Counts that led to the filters on screen, each with the number of
    /// steps in its sheet it stands for and the depth of that sheet; `q`
    /// walks back through them.
    pub trail: Vec<(Drilled, usize, usize)>,
    /// How to reach the complete data when it differs from `source`.
    pub remote: Option<Remote>,
    /// The source itself was limited, so even all its rows are not everything.
    pub truncated: bool,
    /// The user chose to work with the loaded rows only.
    pub loaded_only: bool,
    pub slicing: Option<Slicing>,
    /// A count, group or comparison under way.
    pub counting: Option<Aside>,
    /// For a slice: milliseconds taken, then bytes billed and cache use.
    pub took: i64,
    pub bill: Option<(i64, bool)>,
    /// When opened from a local file (`bqx data.parquet`), stores its path for `W` upload.
    pub source_file: Option<std::path::PathBuf>,
}
/// What the active AI model is doing for the user, including live step timeline
/// and streamed reasoning/thinking text.
pub struct AiWork {
    pub id: u64,
    pub tab: u64,
    /// Writes a query, rather than an explanation.
    pub sql: bool,
    pub since: std::time::Instant,
    pub step: String,
    /// Ordered step timeline: `(label, completed)`.
    pub steps: Vec<(String, bool)>,
    /// Live streamed thinking/reasoning text (rolling tail, capped at ~2.4 KB).
    pub thinking: String,
    /// Full thinking trace preserved for the expandable Thinking Drawer (capped at 64 KB).
    pub full_thinking: String,
    /// Whether the inline collapsible thinking section is expanded.
    pub show_thinking: bool,
    pub think_since: Option<std::time::Instant>,
    /// Total time spent thinking once answer tokens start arriving.
    pub thought_ms: Option<u64>,
    /// Characters streamed in the current draft attempt.
    pub chars: usize,
    /// Current draft / repair attempt (1-based).
    pub attempt: u8,
    /// Short names of grounded tables injected into the prompt.
    pub grounded: Vec<String>,
    /// True when `.bqx/context.md` team context was included.
    pub has_context: bool,
    /// How many notes about tables and terms went with the question.
    pub used: usize,
    /// The error being repaired.
    pub why: Option<String>,
    pub draft: String,
    /// `draft` is from the step before.
    pub waiting: bool,
    /// The statement a draft is for, as it was at the start.
    pub stmt: String,
    /// Text version at the start. Whoever typed since needs Esc for vim.
    pub version: u64,
    pub stop: tokio::task::AbortHandle,
    /// The client that counts what this work costs.
    pub meter: Option<crate::ai::Ai>,
    /// What it did with data, and where to leave words for it meanwhile.
    pub acts: Vec<AiAct>,
    pub notes: Option<Arc<std::sync::Mutex<Vec<super::ai_data::Note>>>>,
    /// Everything the user has added since it began.
    pub said: Vec<String>,
    pub ask: Option<super::ai_data::Ask>,
    /// A query of its own that BigQuery is running.
    pub job: Option<JobId>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Outcome {
    Going,
    #[default]
    Good,
    Bad,
}

/// One step of the AI with the user's data, as the user sees it. No rows.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct AiAct {
    pub what: String,
    pub sql: Option<String>,
    /// What came of it, in a few words.
    pub out: String,
    pub bytes: Option<u64>,
    pub state: Outcome,
    /// The query as BigQuery knows it, and how long it took. Its result can be
    /// read again for free, for about a day.
    pub job: Option<JobId>,
    pub ms: u64,
}

/// The rows of a query of the AI, kept to show them without asking again.
#[derive(Clone)]
pub struct AiRows {
    pub job: JobId,
    pub frame: Arc<crate::grid::frame::Frame>,
    pub total: u64,
}

/// Where the query of a tab came from, so that it can go back there.
#[derive(Clone, Debug)]
pub struct StepOf {
    /// The tab of the chat.
    pub chat: u64,
    /// What the step was for.
    pub why: String,
    /// The query as the AI knows it: its own, or the last one it was given.
    pub sql: String,
}

impl AiWork {
    pub fn new(id: u64, tab: u64, sql: bool, step: impl Into<String>, version: u64, stop: tokio::task::AbortHandle) -> Self {
        let step = step.into();
        Self {
            id,
            tab,
            sql,
            since: std::time::Instant::now(),
            steps: vec![(step.clone(), false)],
            step,
            thinking: String::new(),
            full_thinking: String::new(),
            show_thinking: false,
            think_since: None,
            thought_ms: None,
            chars: 0,
            attempt: 1,
            grounded: vec![],
            has_context: false,
            used: 0,
            why: None,
            draft: String::new(),
            waiting: true,
            stmt: String::new(),
            version,
            stop,
            meter: None,
            acts: vec![],
            notes: None,
            said: vec![],
            ask: None,
            job: None,
        }
    }

    pub fn spent(&self) -> crate::ai::Spent {
        self.meter.as_ref().map(|m| m.spent()).unwrap_or_default()
    }

    /// Notes a step, or how the one at `at` went.
    pub fn put_act(&mut self, at: usize, act: AiAct) {
        match self.acts.get_mut(at) {
            Some(a) => *a = act,
            None => self.acts.push(act),
        }
    }

    pub fn push_step(&mut self, step: String, why: Option<String>) {
        if let Some(last) = self.steps.last_mut() {
            last.1 = true;
        }
        if step.contains("attempt") || step.starts_with("repairing") || step.starts_with("starting over") {
            self.attempt = self.attempt.saturating_add(1);
            // Reset thinking state for the new repair pass.
            self.thinking.clear();
            self.full_thinking.push_str("\n\n--- Retry ---\n");
            self.think_since = None;
            self.thought_ms = None;
            self.chars = 0;
        }
        self.steps.push((step.clone(), false));
        if self.steps.len() > 8 {
            self.steps.remove(0);
        }
        self.step = step;
        self.why = why;
        self.waiting = true;
    }

    pub fn push_think(&mut self, delta: &str) {
        if self.think_since.is_none() {
            self.think_since = Some(std::time::Instant::now());
        }
        self.thought_ms = None;
        self.thinking.push_str(delta);
        if self.full_thinking.len() < 65_536 {
            self.full_thinking.push_str(delta);
        }
        if self.thinking.len() > 2400 {
            let cut = self.thinking.len() - 1800;
            let at = self.thinking.ceil_char_boundary(cut);
            self.thinking.drain(..at);
        }
    }

    pub fn push_text(&mut self, delta: &str) {
        if self.thought_ms.is_none()
            && let Some(t0) = self.think_since
        {
            self.thought_ms = Some(t0.elapsed().as_millis() as u64);
        }
        if std::mem::take(&mut self.waiting) {
            self.draft.clear();
            self.chars = 0;
        }
        self.draft.push_str(delta);
        self.chars += delta.chars().count();
    }
}

/// A change to the order or the filters of a sheet.
pub type Step = std::sync::Arc<dyn Fn(&mut Sheet) + Send + Sync>;

/// Work on the rows that another thread does.
pub struct Aside {
    pub id: u64,
    /// Where the answer goes. It is dropped when the sheet is no longer on top,
    /// or has changed since, if that matters.
    pub depth: usize,
    pub version: Option<u64>,
    pub what: String,
    /// Set when the answer rearranges the sheet: the change, and the keys
    /// pressed since, which are meant for the new order.
    pub step: Option<(Step, Vec<ratatui::crossterm::event::KeyEvent>)>,
}
/// The count or group a drill-down started from.
pub enum Drilled {
    Sheet(Box<Sheet>),
    Grid(Box<Grid>),
}

/// Sheet depth, version, source column and selection size.
pub type ProfileKey = (usize, u64, usize, usize);

impl Grid {
    pub fn new(sheet: Sheet, source: Option<Source>, total: u64, gen_id: u64) -> Self {
        Self { fields: Arc::new(sheet.frame.fields.clone()), sheets: vec![sheet], source, total, loading: false, gen_id, profile: None, pending: None, parent: None, drilled: None, trail: vec![], remote: None, truncated: false, loaded_only: false, slicing: None, counting: None, took: 0, bill: None, source_file: None }
    }
    pub fn top(&mut self) -> &mut Sheet {
        self.sheets.last_mut().expect("the root sheet is never popped")
    }
    pub fn loaded(&self) -> u64 {
        self.sheets[0].frame.len as u64
    }
    /// Whether these are rows, rather than a count, a chart or a record.
    pub fn is_rows(&self) -> bool {
        self.sheets.len() == 1 && self.sheets[0].kind == crate::grid::sheet::Kind::Data && self.sheets[0].chart.is_none()
    }

    /// Whether BigQuery made this from its parent by a filter or a sort.
    pub fn is_step(&self) -> bool {
        self.parent.is_some() && self.is_rows()
    }

    /// For the rows behind a count: how many steps they had before.
    pub fn drilled_to(&self) -> Option<usize> {
        self.trail.last().filter(|t| t.2 == self.sheets.len()).map(|t| t.1)
    }

    /// Whether this view was opened from another one, so that `q` leads there.
    /// Filters and sorts alone do not make a view.
    pub fn inside(&self) -> bool {
        let mut g = self;
        loop {
            if g.sheets.len() > 1 || g.drilled_to().is_some() {
                return true;
            }
            match &g.parent {
                Some(p) if g.is_step() && p.is_rows() => g = p,
                p => return p.is_some(),
            }
        }
    }

    /// Whether `u` has a filter, a sort or a drill-down to take back.
    pub fn can_undo(&self) -> bool {
        self.sheets.last().is_some_and(|s| s.steps() > 0) || self.is_step()
    }

    pub fn busy(&self) -> bool {
        self.loading || self.slicing.is_some() || self.counting.is_some()
    }
    /// A local file whose rows are not here yet.
    pub fn reading(&self) -> bool {
        self.source_file.is_some() && self.counting.is_some() && self.fields.is_empty()
    }
    /// What a profile of the column under the cursor belongs to.
    pub fn profile_key(&self) -> Option<ProfileKey> {
        let s = self.sheets.last()?;
        Some((self.sheets.len(), s.version, s.src()?, s.selected.len()))
    }
    /// Every row of the data in question is here.
    pub fn whole(&self) -> bool {
        self.complete() && !self.truncated
    }
    pub fn complete(&self) -> bool {
        self.loaded() >= self.total
    }
}

pub struct Popup {
    /// Version of the text and place of the cursor it completes.
    pub at: (u64, usize),
    pub c: Completion,
    pub sel: usize,
    pub top: usize,
    /// The user moved the selection, so Enter accepts it.
    pub touched: bool,
}

/// Which view is currently active in a query tab's switchable bottom pane.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BottomView {
    #[default]
    Results,
    Ai,
    Plan,
}

#[derive(Default)]
pub struct QueryTab {
    pub ed: Editor,
    pub project: String,
    pub named: bool,
    pub dry: Dry,
    /// Hash of (project, statement, params) the dry run belongs to.
    pub dry_key: u64,
    pub run_after_dry: bool,
    /// Temporary CTE preview `(cte_name, synthesized_sql)` — never mutates `ed`.
    pub cte_override: Option<(String, String)>,
    /// Label of the CTE currently shown in `grid`, if launched via `RunCte`.
    pub cte_label: Option<String>,
    pub params: HashMap<String, (Ty, String)>,
    /// Set when the parameter dialog was just submitted.
    pub params_ok: bool,
    pub run_id: u64,
    pub state: RunState,
    pub sql: String,
    pub grid: Option<Grid>,
    /// When the result on screen arrived, and those before it, newest first.
    pub at: i64,
    pub past: VecDeque<Past>,
    pub affected: Option<i64>,
    pub took: i64,
    pub job: Option<Job>,
    pub job_id: Option<JobId>,
    /// Child jobs of a multi-statement SCRIPT, in execution order.
    pub children: Vec<Job>,
    /// Currently viewed child statement index, if any.
    pub active_child: Option<usize>,
    /// Linked `.sql` file on disk, when opened from or saved to `queries_dir`.
    pub file_path: Option<std::path::PathBuf>,
    /// Editor `version` at last save/load of `file_path` (for dirty `●` indicator & quit guard).
    pub saved_version: Option<u64>,
    /// What the file held when it was last read or written here. `None` when that
    /// is not known, as for a tab of an earlier session that differs from it.
    pub file_was: Option<String>,
    /// The query that followed this one last time.
    pub follow: Option<String>,
    /// Active bottom-pane view: `Results` (grid/chart/error), `Ai` (multi-turn thread), or `Plan`.
    pub bottom: BottomView,
    pub plan_top: usize,
    /// The tab the chat was opened from, when that was a file or a table.
    pub about: Option<u64>,
    /// The step of the AI this tab was opened from.
    pub step: Option<StepOf>,
    /// Per-tab multi-turn conversational AI thread (persisted in SQLite).
    pub ai_thread: super::ai_chat::AiThread,
    pub popup: Option<Popup>,
    /// Text, and whether it came from history rather than the model.
    pub ghost: Option<(String, bool)>,
    /// Last AI thinking trace on this tab: `(elapsed_ms, provider_badge, full_thinking)`.
    pub last_thought: Option<(u64, String, String)>,
    /// Previous successful dry-run scan bytes on this tab (survives `Dry::Pending` during edits
    /// so Emerald Shimmer & Savings Vault detect real scan reductions).
    pub last_dry_bytes: Option<u64>,
    pub seen: (u64, usize),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TablePage {
    Schema,
    Preview,
    Details,
    Lineage,
}

pub struct TableTab {
    pub r: TableRef,
    pub page: TablePage,
    pub grid: Option<Grid>,
    pub preview_gen_id: u64,
    pub error: Option<String>,
    pub lineage: Option<Result<crate::bq::client::TableLineage, String>>,
    pub lineage_loading: bool,
    pub sel: usize,
    pub top: usize,
    pub filter: String,
    pub filtering: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum JobFilter {
    All,
    Failed,
    Running,
}

pub struct JobsTab {
    /// Also list the jobs bqx runs for sizes and slices.
    pub internal: bool,
    /// Only list jobs executed by `bqx` (`labels.client/app == "bqx"`), hiding Sheets/scheduled noise.
    pub bqx_only: bool,
    pub project: String,
    pub everyone: bool,
    pub only: JobFilter,
    pub jobs: Vec<Job>,
    pub view: Vec<usize>,
    pub next: Option<String>,
    pub loading: bool,
    pub error: Option<String>,
    pub gen_id: u64,
    pub sel: usize,
    pub top: usize,
    pub page: usize,
    pub filter: String,
    pub filtering: bool,
    /// Full job with its query plan, fetched when selected.
    pub detail: Option<Job>,
    pub scroll: usize,
}

impl JobsTab {
    /// Jobs left out because bqx ran them for itself.
    pub fn hidden(&self) -> usize {
        if self.internal { 0 } else { self.jobs.iter().filter(|j| j.slice).count() }
    }
    pub fn refilter(&mut self) {
        let f = self.filter.to_lowercase();
        let hit = |j: &Job| {
            let ok = match self.only {
                JobFilter::All => true,
                JobFilter::Failed => j.error.is_some(),
                JobFilter::Running => j.running(),
            };
            (self.internal || !j.slice)
                && (!self.bqx_only || j.from_bqx)
                && ok
                && (f.is_empty() || [&j.sql, &j.user, &j.id.id].iter().any(|s| crate::util::contains_ci(s, &f)))
        };
        self.view = (0..self.jobs.len()).filter(|&i| hit(&self.jobs[i])).collect();
        self.sel = self.sel.min(self.view.len().saturating_sub(1));
    }
    pub fn current(&self) -> Option<&Job> {
        self.view.get(self.sel).map(|&i| &self.jobs[i])
    }
}

pub enum TabKind {
    Query(Box<QueryTab>),
    Table(Box<TableTab>),
    Jobs(Box<JobsTab>),
    File(Box<Grid>),
    /// Every table of every project, as a sheet.
    Catalog(Box<Grid>),
    /// Disposable mini-dashboard with KPI tiles, charts, tables and shared filters.
    Dashboard(Box<super::dashboard::DashboardTab>),
}

pub struct Tab {
    pub id: u64,
    pub title: String,
    pub kind: TabKind,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Node {
    Project(String),
    Dataset(String, String),
    /// The flag marks an entry outside its dataset, which shows the full name.
    Table(TableRef, TableItem, bool),
    /// A foldable heading: key, label, members.
    Group(String, String, usize),
    Note(String),
}

#[derive(Default)]
pub struct Explorer {
    pub open: HashSet<String>,
    pub nodes: Vec<Node>,
    pub sel: usize,
    pub top: usize,
    pub page: usize,
    pub filter: String,
    pub filtering: bool,
    /// Where the cursor was before a filter was typed.
    pub home: Option<Node>,
    pub loading: HashSet<String>,
    pub errors: HashMap<String, String>,
    /// Persistent matcher so explorer filtering avoids reallocating DP matrices per keystroke.
    pub fuzzy: crate::util::Fuzzy,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tone {
    Info,
    Good,
    Warn,
    Bad,
}

pub struct Toast {
    pub text: String,
    pub tone: Tone,
    pub until: Instant,
}

/// What a click at some screen position means.
#[derive(Clone, Debug, PartialEq)]
pub enum Hit {
    Tab(usize),
    NewTab,
    Project,
    Explorer(usize),
    ExplorerPane,
    /// Around the floating explorer: a click closes it.
    Outside,
    /// A table on the start screen.
    Used(TableRef),
    /// The filters that did not fit.
    Filters,
    EditorPane,
    ResultsPane,
    GridCell(usize, usize),
    GridHead(usize),
    /// A point of a chart.
    Point(usize),
    /// Right edge of a column heading.
    HeadEdge(usize),
    /// Shows only the rows that were added, removed or changed.
    Changes(&'static str),
    /// A filter chip; clicking removes it.
    Filter(usize),
    Job(usize),
    TablePage(TablePage),
    PickItem(usize),
    Splitter,
    ExplorerEdge,
    CloseTab(usize),
    Toast,
    TableCol(usize, String),
    CopyText(String),
    /// Jumps the editor cursor to a byte offset (e.g. clicking a dry-run error).
    JumpToOffset(usize),
    Bar(Pane),
    /// A query on the start screen, by history position.
    Recent(usize),
    /// A key in the leader guide.
    Leader(char),
    /// A name to insert at the cursor.
    Insert(TableRef, String),
    /// Runs a command.
    Do(super::Action),
    /// Expands or collapses the AI thinking disclosure item.
    ToggleThinking,
    /// Switches the query tab's bottom pane between `Results`, `Ai`, and `Plan`.
    BottomTab(BottomView),
    /// Focuses the prompt input box inside the bottom AI pane.
    AiChatInput,
    /// Selectable AI conversation transcript viewport (`top` is the first visible row index).
    AiTranscript { top: usize },
    /// Interactive text input surface (click to place caret, drag/double-click to select).
    TextInput(TextInputGeo),
    /// Clears / starts a new AI conversation thread for the active tab.
    AiThreadClear,
    /// Toggles auto-apply vs preview-first in the bottom AI pane.
    AiAutoApply,
    /// Lets the AI read results, or stops it.
    AiData,
    /// The steps of a finished turn, shown or hidden.
    AiTurnSteps(usize),
    /// The rows behind a finished turn.
    AiTurnFound(usize),
    /// One step: of a turn, or of the work going on.
    AiAct(Option<usize>, usize),
    AiAllow(super::ai_data::Allow),
    /// A proposed note: its turn, its place there and the key that does the same.
    AiNote(usize, usize, char),
    /// Sends the current prompt text inside the bottom AI pane.
    AiChatSend,
    /// Sends a clickable starter prompt chip inside an empty AI pane.
    AiStarter(&'static str),
    /// Expands/collapses thinking trace on AI turn `idx`.
    AiTurnThought(usize),
    /// Expands/collapses SQL/diff preview on AI turn `idx`.
    AiTurnSql(usize),
    /// Applies AI turn `idx`'s SQL into the editor.
    AiTurnApply(usize),
    /// Reverts editor back to the SQL before AI turn `idx`.
    AiTurnRevert(usize),
    /// Launches `Verify Refactor` comparing before/after SQL of AI turn `idx`.
    AiTurnVerify(usize),
    /// Acts like a key press.
    Press(KeyCode, KeyModifiers),
    /// Inside a dialog, but on nothing in particular.
    Card,
    /// A column in the dialog that compares two queries.
    Role(usize),
    /// Export format and row choice.
    Format(usize),
    Rows(bool),
    /// Dashboard controls and widget cards.
    DashRefresh,
    DashDate,
    DashFilter(usize),
    DashAddFilter,
    DashWidget(usize),
    /// Focuses the pane and sends a key or opens its context menu.
    PaneKey(Focus, char),
    PaneMenu(Focus),
    /// Toggles fullscreen on a specific pane (focuses it first if needed).
    ZoomPane(Focus),
    /// Pane title bar: single-click focuses, double-click toggles fullscreen.
    PaneHeader(Focus),
    /// Walkthrough coach card navigation buttons.
    TutPrev,
    TutNext,
    TutSkip,
    /// Bottom-right AI provider pill (opens provider switcher).
    AiBadge,
    /// Click targets inside the two-pane AI Connection Studio overlay.
    AiSetupProvider(usize),
    AiSetupModel(usize),
    AiSetupEffort(usize),
    AiSetupGhost,
    AiSetupSignIn,
    AiSetupTest,
    /// Click targets inside the 3-step First-Time Setup Wizard overlay.
    SetupStep(usize),
    SetupGcloudLogin,
    SetupSandbox,
    SetupProject,
    SetupReadOnly,
    SetupConfirm(usize),
    SetupAiData,
    SetupTheme(usize),
    SetupVim(bool),
    SetupNext,
    SetupBack,
    SetupSkip,
    /// Click targets inside Dashboard Filter, Widget Studio, and AI Blueprint overlays.
    DashFilterRow(usize),
    StudioRow(usize),
    AiDashWidget(usize),
    /// Quick-action button inside a dashboard widget card header.
    DashCardAct(usize, DashCardAct),
    /// Clickable bar/table cell on a dashboard widget that cross-filters a shared `@filter`.
    DashCrossFilter(usize, String, String),
    /// Clickable `@param` pill in the query editor parameter bar.
    QueryParam(String),
    /// Click targets inside Copy-As, Facet Filter, and JSON/STRUCT Cell Inspector overlays.
    CopyAsItem(usize),
    FacetItem(usize),
    FacetAll,
    FacetNone,
    CellRow(usize),
    CellCopySql,
    CellCopyVal,
    CellCopyAll,
    CellSearch,
    /// Pasted SQL/text placeholder pill (e.g. `[[ query1 ]]`) inside an AI prompt box.
    PasteChip(usize),
    /// Floating selection quick-action: opens bottom AI pane with selected SQL pre-attached.
    AskSelection,
    /// Clickable histogram bucket or top-value bar in the Results Profile panel `(src_col, bin_idx)`.
    ProfileBin(usize, usize),
    /// Clickable table section header in the Editor Schema sidebar (`project.dataset.table`) to collapse/expand.
    SchemaTable(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextInputTarget {
    AiChat,
    Overlay,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextInputGeo {
    Multiline { target: TextInputTarget, wrap_w: usize, skip_rows: usize },
    Single { skip_cols: usize },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DashCardAct {
    MoveLeft,
    MoveRight,
    Refresh,
    Edit,
    Zoom,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Pane {
    Explorer,
    Editor,
    Grid,
}

impl TabKind {
    pub fn grid(&self) -> Option<&Grid> {
        match self {
            Self::Query(q) => q.grid.as_ref(),
            Self::Table(t) => t.grid.as_ref(),
            Self::File(g) | Self::Catalog(g) => Some(g),
            Self::Dashboard(d) => d.zoom_grid.as_ref(),
            Self::Jobs(_) => None,
        }
    }
    #[cfg(test)]
    pub fn query(&self) -> Option<&QueryTab> {
        match self {
            Self::Query(q) => Some(q),
            _ => None,
        }
    }
}

impl Tab {
    pub fn grid(&mut self) -> Option<&mut Grid> {
        match &mut self.kind {
            TabKind::Query(q) => q.grid.as_mut(),
            TabKind::Table(t) => t.grid.as_mut(),
            TabKind::File(g) | TabKind::Catalog(g) => Some(g),
            TabKind::Dashboard(d) => d.zoom_grid.as_mut(),
            TabKind::Jobs(_) => None,
        }
    }
}

impl Node {
    /// The same entry, even if its size or age has changed since.
    pub fn same(&self, o: &Node) -> bool {
        match (self, o) {
            (Node::Table(a, _, x), Node::Table(b, _, y)) => (a, x) == (b, y),
            (Node::Group(a, ..), Node::Group(b, ..)) => a == b,
            _ => self == o,
        }
    }
}

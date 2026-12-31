//! Multi-turn conversational AI thread docked inside each query tab's
//! switchable bottom pane (`RESULTS | ✦ AI | PLAN`).
//! Supports both iterative SQL editing (with `$0` dry-run validation, cost
//! delta badges, inline diff, 1-click Apply/Revert/Verify Refactor) and
//! pure Q&A without touching the SQL editor.
use super::action::Action;
use super::ai_data::{Allow, Ask, Bench, Edit, Note};
use super::notes::{self, Learned};
use super::overlay::Input;
use super::state::*;
use super::{App, Msg, Tone};
use crate::ai::{self, ChatMsg};
use crate::bq::client::{FirstPage, Source};
use crate::bq::types::*;
use crate::grid::frame::Frame;
use crate::grid::sheet::{Kind, Sheet};
use crate::util;
use crate::values::Column;
use futures::{FutureExt, StreamExt};
use ratatui::crossterm::event::{KeyCode as K, KeyEvent, KeyModifiers as M};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

fn default_auto_apply() -> bool {
    true
}

/// One completed user → assistant exchange in a query tab's AI thread.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AiTurn {
    /// What the user asked (display form).
    pub user: String,
    /// Concise prose explanation/summary from the model (or full Q&A answer).
    pub reply: String,
    /// Validated SQL generated in this turn, if any (`None` for pure Q&A).
    #[serde(default)]
    pub sql: Option<String>,
    /// Editor SQL immediately before this turn (enables 1-click Revert & Verify Refactor).
    #[serde(default)]
    pub prev_sql: Option<String>,
    /// Dry-run scan bytes of `prev_sql` vs `sql` for cost-delta badges.
    #[serde(default)]
    pub prev_bytes: Option<u64>,
    #[serde(default)]
    pub new_bytes: Option<u64>,
    /// True when BigQuery dry-run still reported an error on `sql`.
    #[serde(default)]
    pub bad: bool,
    /// True when `sql` has been applied to the editor.
    #[serde(default)]
    pub applied: bool,
    /// Thinking trace `(elapsed_ms, provider_badge, full_thinking)` if emitted.
    #[serde(default)]
    pub thought: Option<(u64, String, String)>,
    /// Provider badge (`Claude`, `Codex`, `Antigravity`, `Ollama`, etc.).
    #[serde(default)]
    pub provider: String,
    /// Short table names grounded in this turn.
    #[serde(default)]
    pub grounded: Vec<String>,
    /// Optional assumption/warning note from `values::assumes`.
    #[serde(default)]
    pub note: Option<String>,
    /// What the AI did with data for this answer. Never any rows.
    #[serde(default)]
    pub steps: Vec<AiAct>,
    /// Model and effort, and what the answer took.
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub spent: ai::Spent,
    #[serde(default)]
    pub took_ms: u64,
    /// Notes that went with the question, by title.
    #[serde(default)]
    pub used: Vec<String>,
    /// Notes it proposes.
    #[serde(default)]
    pub learned: Vec<Learned>,
    #[serde(skip)]
    pub show_steps: bool,
    /// Transient UI state: whether this turn's thinking trace is expanded inline.
    #[serde(skip)]
    pub show_thought: bool,
    /// Transient UI state: whether this turn's SQL / diff block is expanded inline.
    #[serde(skip)]
    pub show_sql: bool,
}

/// A place the cursor of the chat can stand on: an answer (without a step), a
/// query among its steps, or one of the answer under way (without a turn).
pub type Stop = (Option<usize>, Option<usize>);

/// Per-tab multi-turn conversational AI state (persisted in SQLite per workspace tab).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AiThread {
    #[serde(default)]
    pub turns: Vec<AiTurn>,
    /// Tables grounded in prior turns so follow-ups reuse `$0` schemas immediately.
    #[serde(default)]
    pub grounded_refs: Vec<TableRef>,
    /// Auto-apply valid SQL drafts to the editor (with 1-click Revert & Verify Refactor).
    #[serde(default = "default_auto_apply")]
    pub auto_apply: bool,
    /// Prompt input box docked at the bottom of the AI pane.
    #[serde(skip)]
    pub input: Input,
    /// True when typing in the prompt box; false when browsing/scrolling turns.
    #[serde(skip)]
    pub typing: bool,
    /// Selected turn index when browsing (`None` = pinned to latest).
    #[serde(skip)]
    pub sel: Option<usize>,
    /// The query of a step the cursor is on: of the selected turn or, when
    /// `live`, of the answer under way.
    #[serde(skip)]
    pub act: Option<usize>,
    #[serde(skip)]
    pub live: bool,
    /// Where the last frame drew each stop, and which rows it showed.
    #[serde(skip)]
    pub stops_at: Vec<(Stop, usize)>,
    #[serde(skip)]
    pub shown: std::ops::Range<usize>,
    /// Lines scrolled up from the bottom (`0` = anchored to latest message / stream).
    #[serde(skip)]
    pub scroll_up: usize,
    /// User prompt currently in flight (shown immediately while streaming).
    #[serde(skip)]
    pub pending_user: Option<String>,
    /// Mouse drag selection inside the AI transcript: `((anchor_row, anchor_col), (cur_row, cur_col))`.
    #[serde(skip)]
    pub transcript_sel: Option<((usize, usize), (usize, usize))>,
    /// Rendered plain text per transcript row (populated on draw for exact drag-copy).
    #[serde(skip)]
    pub transcript_lines: Vec<String>,
}

impl Default for AiThread {
    fn default() -> Self {
        Self {
            turns: vec![],
            grounded_refs: vec![],
            auto_apply: true,
            input: Input::default(),
            typing: true,
            sel: None,
            act: None,
            live: false,
            stops_at: vec![],
            shown: 0..0,
            scroll_up: 0,
            pending_user: None,
            transcript_sel: None,
            transcript_lines: vec![],
        }
    }
}

impl AiTurn {
    /// The queries whose rows can be shown.
    pub fn found(&self) -> impl Iterator<Item = usize> + '_ {
        self.steps.iter().enumerate().filter(|(_, a)| a.sql.is_some() && a.job.is_some() && a.state == Outcome::Good).map(|x| x.0)
    }
}

impl AiThread {
    /// Serializes a compact copy for SQLite (capped at last 20 turns & 4 KB thinking/turn).
    pub fn to_store_json(&self) -> String {
        if self.turns.is_empty() && self.auto_apply {
            return String::new();
        }
        let skip = self.turns.len().saturating_sub(20);
        let compact_turns: Vec<AiTurn> = self
            .turns
            .iter()
            .skip(skip)
            .cloned()
            .map(|mut t| {
                if let Some((ms, badge, mut th)) = t.thought.take() {
                    if th.len() > 4096 {
                        let cut = th.floor_char_boundary(4096);
                        th.truncate(cut);
                    }
                    t.thought = Some((ms, badge, th));
                }
                t
            })
            .collect();
        let slim = AiThread {
            turns: compact_turns,
            grounded_refs: self.grounded_refs.iter().take(16).cloned().collect(),
            auto_apply: self.auto_apply,
            ..Default::default()
        };
        serde_json::to_string(&slim).unwrap_or_default()
    }

    pub fn from_store_json(raw: &str) -> Self {
        if raw.trim().is_empty() {
            return Self::default();
        }
        let mut t: Self = serde_json::from_str(raw).unwrap_or_default();
        t.typing = true;
        t.scroll_up = 0;
        t.sel = t.turns.len().checked_sub(1);
        t
    }

    /// Adds a turn at the end and goes there.
    fn add(&mut self, mut t: AiTurn) {
        // Whoever is at a step of the answer under way stays there.
        let stay = std::mem::take(&mut self.live) && t.steps.len() <= 60;
        t.show_steps |= stay;
        // The last ones led to the answer.
        t.steps.drain(..t.steps.len().saturating_sub(60));
        self.turns.push(t);
        if self.turns.len() > 24 {
            self.turns.remove(0);
        }
        self.sel = Some(self.turns.len() - 1);
        self.act = self.act.filter(|_| stay);
        self.scroll_up = 0;
    }

    /// The answer that keys such as `a` are about.
    pub fn on_turn(&self) -> Option<usize> {
        self.selected_idx().filter(|_| !self.live)
    }

    /// Everything the cursor can stand on, from top to bottom.
    fn stops(&self, work: Option<&AiWork>) -> Vec<Stop> {
        let queries = |steps: &[AiAct]| steps.iter().enumerate().filter(|(_, a)| a.sql.is_some()).map(|(i, _)| Some(i)).collect::<Vec<_>>();
        let mut all = vec![];
        for (i, t) in self.turns.iter().enumerate() {
            all.push((Some(i), None));
            if t.show_steps {
                all.extend(queries(&t.steps).into_iter().map(|a| (Some(i), a)));
            }
        }
        all.extend(work.map_or(vec![], |w| queries(&w.acts)).into_iter().map(|a| (None, a)));
        all
    }

    fn stand_on(&mut self, (turn, act): Stop) {
        (self.live, self.act) = (turn.is_none(), act);
        self.sel = turn.or(self.sel);
    }

    /// What all answers have cost so far.
    pub fn spent(&self) -> ai::Spent {
        let mut all = ai::Spent::default();
        self.turns.iter().for_each(|t| all.add(t.spent));
        all
    }

    pub fn selected_idx(&self) -> Option<usize> {
        if self.turns.is_empty() {
            return None;
        }
        Some(self.sel.unwrap_or(self.turns.len() - 1).min(self.turns.len() - 1))
    }

    /// Normalized `(start_row, start_col), (end_row, end_col)` when a non-empty transcript selection exists.
    pub fn normalized_transcript_sel(&self) -> Option<((usize, usize), (usize, usize))> {
        let (a, b) = self.transcript_sel?;
        if a == b {
            return None;
        }
        if a <= b { Some((a, b)) } else { Some((b, a)) }
    }

    /// Extracts the exact selected substring from rendered transcript rows.
    pub fn selected_transcript_text(&self) -> Option<String> {
        let ((r0, c0), (r1, c1)) = self.normalized_transcript_sel()?;
        let mut out = Vec::new();
        for r in r0..=r1 {
            let Some(line) = self.transcript_lines.get(r) else { continue };
            let chars: Vec<char> = line.chars().collect();
            let lo = if r == r0 { c0.min(chars.len()) } else { 0 };
            let hi = if r == r1 { c1.min(chars.len()) } else { chars.len() };
            if lo < hi {
                let seg: String = chars[lo..hi].iter().collect();
                out.push(seg.trim_end().to_string());
            } else if r != r0 && r != r1 {
                out.push(String::new());
            }
        }
        let joined = out.join("\n").trim().to_string();
        (!joined.is_empty()).then_some(joined)
    }
}

fn with_notes(user: String, said: &[String]) -> String {
    said.iter().fold(user, |u, n| format!("{u}\n+ {n}"))
}

/// The query of a step as it looks in a tab.
fn step_sql(sql: &str) -> String {
    crate::sql::format::format(sql).trim_end_matches([';', ' ', '\n']).to_string()
}

/// `1 GB`, or `nothing` for a budget of zero.
fn gb(n: f64) -> String {
    if n > 0.0 { format!("{n} GB") } else { "nothing".into() }
}

/// Completed multi-turn chat payload delivered from the async worker back to the UI thread.
#[derive(Default)]
pub struct AiChatResult {
    pub user: String,
    pub reply: String,
    pub sql: Option<String>,
    pub prev_sql: Option<String>,
    pub prev_bytes: Option<u64>,
    pub new_bytes: Option<u64>,
    pub grounded: Vec<String>,
    pub grounded_refs: Vec<TableRef>,
    pub bad: bool,
    pub note: (String, bool),
    pub used: Vec<String>,
    /// What may be wrong with the notes that were used.
    pub doubts: Vec<String>,
    pub learned: Vec<Learned>,
}

/// Builds compacted provider-agnostic conversation history + current turn prompt.
/// - Last 4 turns keep user prompt + assistant summary (never duplicating huge SQL blocks).
/// - Earlier turns beyond 4 are compressed into 1-line summary bullets.
/// - Answers that came from the user's data stay here unless `data` may be sent.
/// - Current editor SQL (plus manual-edit note if changed since last turn), live
///   dry-run cost/error, `$0` grounded schemas, and `.bqx/context.md` go into the current prompt.
#[allow(clippy::too_many_arguments)]
pub fn build_chat_messages(
    thread: &AiThread,
    current_sql: &str,
    dry_summary: &str,
    tables_notes: &str,
    value_notes: &str,
    team_ctx: &str,
    request: &str,
    data: bool,
) -> (Vec<ChatMsg>, String) {
    let mut history: Vec<ChatMsg> = Vec::new();
    let kept = |t: &AiTurn| !data && !t.steps.is_empty();
    let total = thread.turns.len();
    let full_from = total.saturating_sub(4);

    if full_from > 0 {
        let mut summary = String::from("Earlier conversation summary:\n");
        for (i, t) in thread.turns[..full_from].iter().enumerate() {
            let what = if let Some(b) = t.new_bytes {
                format!("SQL ({})", util::bytes(b))
            } else if t.sql.is_some() {
                "SQL".into()
            } else if kept(t) {
                "[answered from data]".into()
            } else {
                util::one_line(&t.reply, 60)
            };
            summary.push_str(&format!("- Turn {}: \"{}\" → {what}\n", i + 1, util::one_line(&t.user, 64)));
        }
        history.push(ChatMsg::user(summary));
        history.push(ChatMsg::assistant("Understood — continuing from that context."));
    }

    for t in &thread.turns[full_from..] {
        history.push(ChatMsg::user(t.user.clone()));
        let mut asst = String::new();
        if kept(t) {
            asst.push_str("[Answered from data that is not shown here]");
        } else if !t.reply.trim().is_empty() {
            asst.push_str(t.reply.trim());
        }
        if let Some(sql) = &t.sql {
            if !asst.is_empty() {
                asst.push('\n');
            }
            let cost_s = t.new_bytes.map(|b| format!(" ({})", util::bytes(b))).unwrap_or_default();
            let status = if t.bad { " [had dry-run error]" } else { "" };
            // Include compact SQL only for the most recent prior turn if editor was cleared;
            // otherwise current editor SQL is supplied in full below.
            asst.push_str(&format!("[Produced SQL{cost_s}{status}: {} lines]", sql.lines().count()));
        }
        if asst.is_empty() {
            asst.push_str("[Updated SQL]");
        }
        // The last queries are what a follow-up builds on.
        if data && std::ptr::eq(t, &thread.turns[total - 1]) {
            for s in t.steps.iter().rev().filter(|s| s.state == Outcome::Good).filter_map(|s| s.sql.as_ref()).take(3) {
                asst.push_str(&format!("\n[Ran for this answer:\n{}]", &s[..s.floor_char_boundary(1500)]));
            }
        }
        history.push(ChatMsg::assistant(asst));
    }

    let mut prompt = String::new();
    if !team_ctx.is_empty() {
        prompt.push_str(team_ctx);
    }
    if !current_sql.trim().is_empty() {
        let manual_edit = thread
            .turns
            .last()
            .and_then(|t| t.sql.as_deref())
            .is_some_and(|last_sql| last_sql.trim() != current_sql.trim());
        let hdr = if manual_edit {
            "Current editor SQL (edited by user since last turn):"
        } else {
            "Current editor SQL:"
        };
        prompt.push_str(&format!("{hdr}\n```sql\n{}\n```\n", current_sql.trim()));
    }
    if !dry_summary.is_empty() {
        prompt.push_str(&format!("Latest BigQuery status: {dry_summary}\n\n"));
    }
    if !tables_notes.is_empty() {
        prompt.push_str("Tables:\n");
        prompt.push_str(tables_notes);
        prompt.push_str(value_notes);
        prompt.push('\n');
    }
    let rec = ai::recipes(request);
    if !rec.is_empty() {
        prompt.push_str(&rec);
    }
    prompt.push_str(&format!("Request: {request}"));
    (history, prompt)
}

/// Compact line-level diff between `prev` and `next` SQL (`' '`, `'-'`, `'+'`)
/// using LCS so inline turn diffs are clear and concise.
pub fn compute_sql_diff(prev: &str, next: &str) -> Vec<(char, String)> {
    let a: Vec<&str> = prev.lines().collect();
    let b: Vec<&str> = next.lines().collect();
    let (n, m) = (a.len(), b.len());
    // Guard against huge quadratic DP on 500+ line queries.
    if n * m > 40_000 {
        let mut out = Vec::new();
        for l in a.iter().take(12) {
            out.push(('-', (*l).to_string()));
        }
        for l in b.iter().take(24) {
            out.push(('+', (*l).to_string()));
        }
        return out;
    }
    let mut dp = vec![vec![0u16; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[i][j] = if a[i] == b[j] {
                dp[i + 1][j + 1] + 1
            } else {
                dp[i + 1][j].max(dp[i][j + 1])
            };
        }
    }
    let mut out = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if a[i] == b[j] {
            out.push((' ', a[i].to_string()));
            i += 1;
            j += 1;
        } else if dp[i + 1][j] >= dp[i][j + 1] {
            out.push(('-', a[i].to_string()));
            i += 1;
        } else {
            out.push(('+', b[j].to_string()));
            j += 1;
        }
    }
    while i < n {
        out.push(('-', a[i].to_string()));
        i += 1;
    }
    while j < m {
        out.push(('+', b[j].to_string()));
        j += 1;
    }
    out
}

/// Formats a compact cost delta string like `"312 MB → 18 MB (-94%)"` or `"42 MB"`.
pub fn format_cost_delta(prev: Option<u64>, next: Option<u64>) -> Option<String> {
    let nb = next?;
    match prev {
        Some(pb) if pb > 0 && pb != nb => {
            let pct = ((nb as f64 - pb as f64) / pb as f64 * 100.0).round() as i64;
            let sign = if pct > 0 { "+" } else { "" };
            Some(format!("{} → {} ({sign}{pct}%)", util::bytes(pb), util::bytes(nb)))
        }
        _ => Some(util::bytes(nb)),
    }
}

impl App {
    /// Opens/focuses the switchable bottom `✦ AI` pane for the active query tab.
    /// If already focused in the AI pane and typing with an empty input, returns
    /// focus to the Editor (fast `Ctrl+L` toggle).
    pub fn open_ai_pane(&mut self) {
        if self.q().is_none() {
            let (id, title) = (self.tab().id, format!("AI: {}", self.tab().title));
            self.new_query("", Some(title));
            if let Some(q) = self.q() {
                q.about = Some(id);
            }
        }
        let already_ai = self.focus == Focus::Results && self.q().is_some_and(|q| q.bottom == BottomView::Ai);
        if already_ai {
            let empty_typing = self.q().is_some_and(|q| q.ai_thread.typing && q.ai_thread.input.text.is_empty());
            if empty_typing {
                self.focus = Focus::Editor;
                return;
            }
            if let Some(q) = self.q() {
                q.ai_thread.typing = true;
                q.ai_thread.scroll_up = 0;
            }
            return;
        }
        if !self.need_ai(Action::Ask) {
            return;
        }
        if let Some(q) = self.q() {
            q.bottom = BottomView::Ai;
            q.ai_thread.typing = true;
            q.ai_thread.scroll_up = 0;
        }
        self.focus = Focus::Results;
    }

    /// Switches the active query tab's bottom pane (`Results`, `Ai`, or `Plan`).
    pub fn set_bottom_view(&mut self, view: BottomView) {
        if view == BottomView::Ai && !self.cfg.ai.enabled {
            self.open_ai_provider_picker();
            return;
        }
        if let Some(q) = self.q() {
            q.bottom = view;
            if view == BottomView::Ai {
                q.ai_thread.typing = true;
                q.ai_thread.scroll_up = 0;
            } else if view == BottomView::Plan {
                q.plan_top = 0;
            }
        }
        self.focus = Focus::Results;
    }

    /// Submits a multi-turn prompt on the active query tab. Reuses accumulated `$0`
    /// grounded tables, includes current editor SQL + dry-run cost/error + prior
    /// conversation turns, and streams live progress right inside the `✦ AI` pane.
    pub fn ask_thread(&mut self, display_prompt: &str, expanded_prompt: &str) {
        self.ask_with(display_prompt, expanded_prompt, None);
    }

    /// `edit` is a query of the AI that the user has changed.
    fn ask_with(&mut self, display_prompt: &str, expanded_prompt: &str, edit: Option<Edit>) {
        if expanded_prompt.trim().is_empty() {
            return;
        }
        if !self.need_ai(Action::Ask) {
            return;
        }
        let project = self.project.clone();
        let tab = self.tab().id;
        let usd_per_tib = self.cfg.usd_per_tib;
        let (mut tables, current, dry_summary, prev_bytes, thread_snap, version, params) = {
            let Some(q) = self.q() else { return };
            q.bottom = BottomView::Ai;
            q.ai_thread.pending_user = Some(display_prompt.to_string());
            q.ai_thread.scroll_up = 0;
            let cur = q.statement_text().trim().to_string();
            let mut tbls = crate::sql::scope::Ctx::new(q.ed.text(), q.ed.toks(), q.ed.statement(), &project).tables();
            // Reuse tables already grounded in earlier turns of this thread!
            for r in &q.ai_thread.grounded_refs {
                if !tbls.contains(r) {
                    tbls.push(r.clone());
                }
            }
            let (ds, pb) = match (&q.state, &q.dry) {
                (RunState::Failed(m), _) => (format!("Last run failed: {}", util::one_line(m, 220)), None),
                (_, Dry::Err(m, _)) => (format!("Dry-run error: {}", util::one_line(m, 220)), None),
                (_, Dry::Ok(d)) if d.unknown => ("Dry-run cost unknown (script / dynamic SQL)".into(), None),
                (_, Dry::Ok(d)) => (
                    format!("Dry-run scans {} (~{})", util::bytes(d.bytes), util::usd(util::cost(d.bytes, usd_per_tib))),
                    Some(d.bytes),
                ),
                _ => (String::new(), None),
            };
            let ps: Vec<Param> = q.param_list().into_iter().filter(|p| !p.value.is_empty()).collect();
            (tbls, cur, ds, pb, q.ai_thread.clone(), q.ed.version, ps)
        };
        self.focus = Focus::Results;

        // Pin any tables explicitly named in the user's request (`p.d.t`, `p:d.t`, `d.t`).
        for r in super::work::extract_prompt_table_refs(expanded_prompt, &project) {
            let r = self.cat.concrete(&r);
            if !tables.contains(&r) {
                tables.push(r);
            }
        }
        let (mut ranked, intact_tokens, words) = super::work::rank_catalog_tables(&self.cat, expanded_prompt, &project, &tables);
        let unloaded_datasets = super::work::unloaded_datasets_for(&self.cat, &project, &intact_tokens, &words);

        let mut infos: HashMap<TableRef, Arc<TableInfo>> = tables
            .iter()
            .chain(ranked.iter().map(|x| &x.1))
            .filter_map(|t| Some((t.clone(), self.cat.infos.get(t)?.clone())))
            .collect();
        let mut sampled: HashMap<TableRef, Vec<Column>> = self.cat.samples.clone();
        let id = self.id();
        let (ai_client, bq, m, o) = (self.ai.client.metered(), self.bq.clone(), self.cfg.ai.ask_model.clone(), self.opts(params));
        let meter = ai_client.clone();
        let data = self.cfg.ai.read_results;
        let mut desk = data.then(|| Bench::new(id, self.tx.clone(), (bq.clone(), project.clone(), o.clone()), &self.cfg, ai_client.is_local()));
        let notes = desk.as_ref().map(|d| d.notes.clone());
        let screen = desk.as_mut().map_or(String::new(), |d| self.show_to(d));
        let display_user = display_prompt.to_string();
        let request = match (&mut desk, edit) {
            (Some(d), Some(e)) => d.take(e),
            _ => expanded_prompt.to_string(),
        };
        let sample = if current.is_empty() { self.history.first().map(|h| h.sql.clone()).unwrap_or_default() } else { current.clone() };
        let lower = crate::sql::writes_lower(&sample);
        let (dir, learn) = (self.notes_folder(), self.cfg.ai.suggest_notes);
        // "Now by month" is still about the revenue of the question before.
        let topics = thread_snap.turns.iter().rev().take(3).fold(request.clone(), |s, t| s + "\n" + &t.user);

        let stop = self.spawn(|tx| async move {
            let step = |s: &str, why: Option<String>| _ = tx.send(Msg::AiStep { id, step: s.into(), why });
            let write = |s: &str| _ = tx.send(Msg::AiText { id, text: s.into() });
            let think = |s: &str| _ = tx.send(Msg::AiThink { id, text: s.into() });

            let bundle = notes::load(dir).await;
            bundle.hint(&topics, &project, &mut tables, &mut ranked);
            if ranked.first().map_or(0, |x| x.0) < 1000 && !unloaded_datasets.is_empty() && !intact_tokens.is_empty() {
                let extra = super::work::discover_in_unloaded_datasets(&bq, &tx, &project, &unloaded_datasets, &intact_tokens, &words, &tables).await;
                if !extra.is_empty() {
                    let mut seen: HashSet<TableRef> = ranked.iter().map(|x| x.1.clone()).collect();
                    for (sc, tr) in extra {
                        if seen.insert(tr.clone()) {
                            ranked.push((sc, tr));
                        }
                    }
                    ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.full().cmp(&b.1.full())));
                    ranked.truncate(24);
                }
            }

            let missing: Vec<TableRef> = tables.iter().chain(ranked.iter().map(|x| &x.1)).filter(|t| !infos.contains_key(t)).cloned().collect();
            let mut found = futures::stream::iter(missing.into_iter().map(|t| {
                let bq = bq.clone();
                async move { super::work::fetch_table_or_shard(&bq, t).await }
            }))
            .buffer_unordered(24);
            while let Some((i, orig, resolved)) = found.next().await {
                if let Ok(i) = i {
                    let arc = Arc::new(i.clone());
                    infos.insert(orig.clone(), arc.clone());
                    if resolved != orig {
                        infos.insert(resolved.clone(), arc);
                    }
                    _ = tx.send(Msg::Table(resolved, Ok(i)));
                }
            }

            let every: Vec<TableRef> = tables.iter().chain(ranked.iter().map(|x| &x.1)).filter(|t| infos.contains_key(t)).cloned().collect();
            let reads: Vec<_> = every
                .iter()
                .filter(|t| !sampled.contains_key(t) && infos[*t].view_sql.is_none() && !crate::values::string_fields(&infos[*t]).is_empty())
                .take(8)
                .map(|t| super::work::sample_values(bq.clone(), t.clone(), infos[t].clone(), t.sql(&project), 5))
                .collect();
            let mut reads = futures::stream::iter(reads).buffer_unordered(8);
            while let Some(r) = reads.next().await {
                if let Some((t, c)) = r {
                    sampled.insert(t.clone(), c.clone());
                    _ = tx.send(Msg::Samples(t, c));
                }
            }

            let texts: Vec<String> = ranked
                .iter()
                .map(|(_, t)| {
                    let cols = infos.get(t).into_iter().flat_map(|i| i.fields.iter().map(|f| f.name.to_lowercase()));
                    let vals = sampled.get(t).into_iter().flatten().flat_map(|c| c.values.iter().map(|v| v.to_lowercase()));
                    cols.chain(vals).collect::<Vec<_>>().join(" ")
                })
                .collect();
            for w in &words {
                let has: Vec<usize> = (0..texts.len()).filter(|&i| texts[i].contains(w.as_str())).collect();
                has.iter().for_each(|&i| ranked[i].0 += 120 / has.len() as u32);
            }
            ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.full().cmp(&b.1.full())));
            let sure = tables.iter().filter(|t| infos.contains_key(t)).count();
            for (_, tr) in ranked.into_iter().take(6) {
                if !tables.contains(&tr) {
                    tables.push(tr);
                }
            }
            tables.retain(|t| infos.contains_key(t));
            let mut values: Vec<Column> = sampled.into_values().flatten().collect();
            values.sort_by(|a, b| (&a.table, &a.name).cmp(&(&b.table, &b.name)));
            let used: Vec<String> = tables.iter().map(|t| t.sql(&project)).collect();
            let mut notes = String::new();
            for t in &tables {
                notes += &super::work::schema_note_pub(t, &infos[t], &project);
            }
            let value_notes = crate::values::notes(&values, &used);
            let picked = bundle.pick(&tables, sure, &topics, &project, &infos, crate::knowledge::ROOM);
            let team_ctx = crate::context::prompt_block();
            let grounded_names: Vec<String> = tables.iter().map(|t| t.table.clone()).collect();
            let _ = tx.send(Msg::AiGrounded { id, tables: grounded_names.clone(), has_context: !team_ctx.is_empty(), notes: picked.names.len() });
            let team_ctx = team_ctx + &crate::knowledge::block(&picked);

            let (history, prompt) = build_chat_messages(&thread_snap, &current, &dry_summary, &notes, &value_notes, &team_ctx, &request, data);
            let mut asked = request.clone();
            if !current.is_empty() {
                asked += &format!("\n{current}");
            }
            let known: Arc<tokio::sync::Mutex<HashSet<TableRef>>> = Arc::new(tokio::sync::Mutex::new(tables.iter().cloned().collect()));

            let res = async {
                let check = |s: String| {
                    let (bq, project, o) = (bq.clone(), project.clone(), o.clone());
                    async move { bq.dry_run(&project, &s, &o).await.map(|d| d.bytes) }.boxed()
                };
                let lookup = super::work::make_schema_lookup(bq.clone(), tx.clone(), project.clone(), known.clone(), bundle.clone());
                let tr = match desk {
                    Some(mut d) => {
                        d.asked = request.clone();
                        d.lookup = Box::new(lookup);
                        ai::agent::agent_turn(&ai_client, &m, &history, &format!("{screen}{prompt}"), &asked, learn, &values, &mut d, check, step, write, think).await?
                    }
                    None => ai::chat_turn(&ai_client, &m, &history, &prompt, &asked, learn, &values, check, lookup, step, write, think).await?,
                };
                let bad = tr.wrong.is_some();
                let (sql, note) = match tr.sql {
                    Some(raw_sql) => {
                        let note = if !bad { crate::values::assumes(&asked, &raw_sql, &values) } else { Default::default() };
                        let s = raw_sql.trim().trim_end_matches(';').trim_end();
                        let s = if lower { crate::sql::lower_keywords(s) } else { s.to_string() };
                        (Some(crate::sql::format::format(&s).trim_end().to_string()), note)
                    }
                    None => (None, Default::default()),
                };
                let grounded_refs: Vec<TableRef> = known.lock().await.iter().cloned().collect();
                let learned = if learn { notes::proposals(&bundle, tr.facts, &project, &grounded_refs, sql.as_deref()) } else { vec![] };
                anyhow::Ok(Box::new(AiChatResult {
                    user: display_user,
                    reply: tr.reply,
                    sql,
                    prev_sql: (!current.is_empty()).then_some(current),
                    prev_bytes,
                    new_bytes: tr.bytes,
                    grounded: grounded_names,
                    grounded_refs,
                    bad,
                    note,
                    used: picked.names,
                    doubts: picked.doubts,
                    learned,
                }))
            }
            .await;
            _ = tx.send(Msg::AiChatDone { id, res });
        });
        let mut w = AiWork::new(id, tab, true, "reading tables", version, stop);
        (w.meter, w.notes) = (Some(meter), notes);
        w.stmt = self.q().map_or(String::new(), |q| q.ed.around().to_string());
        self.ai.work = Some(w);
    }

    /// Hands the AI the rows the user is looking at, which is where most
    /// questions start, and says what they are.
    fn show_to(&mut self, d: &mut Bench) -> String {
        const NONE: &str = "There is no result yet. Run a query to get one.\n\n";
        let (own, about) = self.q().map_or((None, None), |q| (q.grid.is_some().then_some(()), q.about));
        let tab = if own.is_some() { Some(self.tab().id) } else { about };
        let from = tab.and_then(|t| self.tabs.iter().find(|x| x.id == t)).map(|t| match &t.kind {
            TabKind::File(_) => format!("It is the local file {}, which BigQuery cannot read: use rows, count and describe.\n\n", t.title),
            TabKind::Table(_) => format!("It is a part of the table {}.\n\n", t.title),
            _ => String::new(),
        });
        let Some((frame, total)) = tab.and_then(|t| self.rows_of(t)) else { return NONE.into() };
        d.show(frame, total) + &from.unwrap_or_default()
    }

    /// The result of a tab below all filters and groups, and how many rows it has.
    fn rows_of(&mut self, tab: u64) -> Option<(Arc<Frame>, u64)> {
        let mut g = self.tab_grid(tab).map(|g| &*g).filter(|g| !g.fields.is_empty() || !g.sheets[0].frame.fields.is_empty())?;
        while let Some(p) = &g.parent {
            g = p;
        }
        // A result that was cut off has more rows than anyone can say.
        let total = if g.truncated { g.total.max(g.loaded() + 1) } else { g.total };
        Some((g.sheets[0].frame.clone(), total))
    }

    /// `sonnet · medium`
    pub fn ai_model_label(&self) -> String {
        let (m, e) = (&self.cfg.ai.ask_model, self.ai.client.effort().id());
        if m.is_empty() || m == "default" { e.into() } else { format!("{} · {e}", util::fit(m, 16)) }
    }

    /// The AI waits for the user.
    pub(super) fn ai_asks(&mut self, id: u64, ask: Ask) {
        let Some(w) = self.ai.work.as_mut().filter(|w| w.id == id) else { return };
        let (tab, text) = (w.tab, ask.text.clone());
        w.ask = Some(ask);
        if let Some(q) = self.q_by(tab) {
            q.ai_thread.scroll_up = 0;
        }
        let seen = self.tab().id == tab && self.q().is_some_and(|q| q.bottom == BottomView::Ai);
        if self.away() {
            self.notices.push(("The AI needs an answer".into(), text));
        } else if !seen {
            self.toast(Tone::Warn, format!("The AI asks: {text}"));
        }
    }

    pub(super) fn answer_ai(&mut self, a: Allow) {
        if let Some(k) = self.ai.work.as_mut().and_then(|w| w.ask.take()) {
            _ = k.reply.send(if a == Allow::Budget && !k.budget { Allow::Once } else { a });
        }
    }

    /// Says something to the AI while it works. False when it cannot listen.
    fn tell_ai(&mut self, text: &str) -> bool {
        let Some(w) = self.ai.work.as_mut() else { return false };
        let Some(n) = &w.notes else { return false };
        n.lock().unwrap().push(Note::Said(text.into()));
        w.said.push(text.into());
        true
    }

    /// Whether the user has changed the query of a step in this tab, so that
    /// the AI can go on from it.
    pub(super) fn step_changed(&self) -> bool {
        let TabKind::Query(q) = &self.tabs[self.active].kind else { return false };
        q.step.as_ref().is_some_and(|s| q.statement_text().trim_end_matches([';', ' ', '\n']) != s.sql && self.tabs.iter().any(|t| t.id == s.chat))
    }

    /// Gives a query that the user has changed back to the AI, which goes on
    /// from there: at once while it works, else with a new answer.
    pub(super) fn give_step_back(&mut self) {
        let id = self.tab().id;
        let Some((s, sql)) = self.q().and_then(|q| Some((q.step.clone()?, q.statement_text().trim_end_matches([';', ' ', '\n']).to_string()))) else {
            return self.toast(Tone::Info, "Open a step of the AI first: o in the chat");
        };
        if !self.tabs.iter().any(|t| t.id == s.chat) {
            return self.toast(Tone::Info, "The chat of this step is closed");
        }
        if sql.is_empty() || sql == s.sql {
            return self.toast(Tone::Info, "Change the query first, then the AI goes on from it");
        }
        if crate::sql::classify_write(&sql, "").is_mutating() {
            return self.toast(Tone::Warn, "The AI goes on from a SELECT only");
        }
        if self.q().is_some_and(|q| matches!(q.dry, Dry::Err(..))) {
            return self.toast(Tone::Warn, "BigQuery does not accept this query yet");
        }
        let busy = self.ai.work.as_ref().filter(|w| w.tab == s.chat).map(|w| w.notes.clone());
        if busy.is_none() && !self.need_ai(Action::AiStepBack) {
            return;
        }
        let ran = self.cfg.ai.read_results && self.q().is_some_and(|q| q.sql == q.statement_text() && !matches!(q.state, RunState::Failed(_)) && q.grid.as_ref().is_some_and(|g| !g.loading));
        let rows = if ran { self.rows_of(id) } else { None };
        let (job, ms) = self.q().filter(|_| rows.is_some()).map_or((None, 0), |q| (q.job_id.clone(), q.took.max(0) as u64));
        let edit = Edit { why: s.why.clone(), sql: sql.clone(), rows, job, ms };
        let said = format!("Go on from my version of \"{}\"", s.why);
        match busy {
            Some(None) => return self.toast(Tone::Info, "AI is still answering. Give it back when it is done"),
            Some(Some(notes)) => {
                notes.lock().unwrap().push(Note::Edit(edit));
                let mut waits = false;
                if let Some(w) = self.ai.work.as_mut() {
                    w.said.push(said);
                    // Its own version waits for a yes that has become pointless.
                    waits = w.ask.is_some() && w.acts.iter().any(|a| a.state == Outcome::Going && a.sql.as_deref().is_some_and(|x| step_sql(x) == s.sql));
                }
                if waits {
                    self.answer_ai(Allow::No);
                }
                self.go_to_chat(s.chat);
            }
            None => {
                self.go_to_chat(s.chat);
                let text = edit.text();
                self.ask_with(&said, &text, Some(edit));
            }
        }
        if let Some(q) = self.q_by(id) {
            q.step = Some(StepOf { sql, ..s });
        }
        self.next_key = 0;
    }

    fn go_to_chat(&mut self, tab: u64) {
        if let Some(i) = self.tabs.iter().position(|t| t.id == tab) {
            self.switch(i);
        }
        if let Some(q) = self.q() {
            q.bottom = BottomView::Ai;
            q.ai_thread.typing = true;
            q.ai_thread.scroll_up = 0;
        }
        self.focus = Focus::Results;
    }

    pub(super) fn toggle_ai_data(&mut self) {
        if self.cfg.ai.read_results {
            return self.set_ai_data(false);
        }
        if self.ai.client.is_local() {
            return self.set_ai_data(true);
        }
        let p = self.ai.client.provider().badge();
        self.overlay = Some(super::Overlay::Confirm {
            title: format!("Let {p} read query results?"),
            body: vec![
                "The chat will run SELECTs, look at their rows and correct itself. You see every step.".into(),
                format!("Rows of results go to {p}. Its queries may scan {} per question, then it asks.", gb(self.cfg.ai.budget_gb)),
            ],
            yes: Action::ConfirmAiData,
        });
    }

    /// Turns it on or off. Saying yes to the dialog approves the provider too.
    pub(super) fn set_ai_data(&mut self, on: bool) {
        let said = if on { format!("AI reads results, up to {} per question", gb(self.cfg.ai.budget_gb)) } else { "AI no longer reads results".into() };
        self.change("ai.read_results", if on { "true" } else { "false" }, &said);
        if on {
            self.ai.confirmed_remote = self.ai_remote_key();
        }
    }

    /// Opens the query of a step in a tab of its own, with its result, to look at
    /// it or to change it.
    pub(super) fn open_ai_act(&mut self, turn: Option<usize>, i: usize) {
        let act = match turn {
            Some(t) => self.q().and_then(|q| q.ai_thread.turns.get(t)?.steps.get(i).cloned()),
            None => self.ai.work.as_ref().and_then(|w| w.acts.get(i).cloned()),
        };
        let chat = if turn.is_some() { Some(self.tab().id) } else { self.ai.work.as_ref().map(|w| w.tab) };
        let Some((act, sql)) = act.and_then(|a| Some((a.clone(), step_sql(a.sql.as_ref()?)))) else {
            return self.toast(Tone::Info, "This step looked at a result, it has no query");
        };
        // Opened before and not changed since.
        let same = |t: &super::Tab| matches!(&t.kind, TabKind::Query(q) if q.step.as_ref().is_some_and(|s| Some(s.chat) == chat && s.sql == sql));
        if let Some(i) = self.tabs.iter().position(same) {
            let tab = self.tabs[i].id;
            self.switch(i);
            self.fill_step(tab, &act);
            return;
        }
        self.new_query(&sql, Some(format!("AI step {}", i + 1)));
        let why = act.what.rsplit_once(" · ").map_or(act.what.as_str(), |x| x.0).to_string();
        if let (Some(q), Some(chat)) = (self.q(), chat) {
            q.step = Some(StepOf { chat, why, sql });
        }
        self.after_input();
        let tab = self.tab().id;
        let text = if self.fill_step(tab, &act) {
            "The AI's result, nothing ran again. Change the query, then Ctrl+N gives it back"
        } else if act.state == Outcome::Going {
            "The result comes here as soon as the AI has it"
        } else {
            "Change it, then Ctrl+N gives it back to the AI"
        };
        self.toast(Tone::Info, text);
    }

    /// Shows the result of a step in its tab, if that has none. The rows are here
    /// or BigQuery still has them: nothing runs, nothing is paid. False when
    /// there is nothing to show.
    fn fill_step(&mut self, tab: u64, act: &AiAct) -> bool {
        let Some(job) = act.job.clone() else { return false };
        let Some(run) = self.q_by(tab).filter(|q| q.waits_for_step()).map(|q| q.run_id) else { return false };
        if let Some(r) = self.ai.rows.iter().find(|r| r.job == job).cloned() {
            self.put_step_rows(tab, act, job, r.frame, r.total);
            return true;
        }
        let (bq, act) = (self.bq.clone(), Box::new(act.clone()));
        self.spawn(|tx| async move {
            let res = bq.wait(&job, super::FIRST_PAGE).await;
            _ = tx.send(Msg::AiStepRows { tab, run, act, res });
        });
        true
    }

    /// A step has ended: its tab may have been opened before.
    pub(super) fn fill_steps(&mut self, chat: u64, act: &AiAct) {
        let Some(sql) = act.sql.as_ref().filter(|_| act.job.is_some()) else { return };
        let of_chat = |t: &super::Tab| matches!(&t.kind, TabKind::Query(q) if q.step.as_ref().is_some_and(|s| s.chat == chat));
        if !self.tabs.iter().any(of_chat) {
            return;
        }
        let sql = step_sql(sql);
        let same = |t: &&super::Tab| matches!(&t.kind, TabKind::Query(q) if q.step.as_ref().is_some_and(|s| s.chat == chat && s.sql == sql));
        if let Some(tab) = self.tabs.iter().find(same).map(|t| t.id) {
            self.fill_step(tab, act);
        }
    }

    pub(super) fn got_step_rows(&mut self, tab: u64, run: u64, act: &AiAct, res: anyhow::Result<FirstPage>) {
        // Whoever ran or changed the query meanwhile wants that instead.
        if !self.q_by(tab).is_some_and(|q| q.run_id == run && q.waits_for_step()) {
            return;
        }
        match (res, act.job.clone()) {
            (Ok(p), Some(job)) => self.put_step_rows(tab, act, job, Arc::new(p.frame), p.total),
            (Err(e), _) => self.toast(Tone::Warn, format!("BigQuery did not return the AI's result, run the query to see it: {}", util::one_line(&e.to_string(), 120))),
            _ => {}
        }
    }

    fn put_step_rows(&mut self, tab: u64, act: &AiAct, job: JobId, frame: Arc<Frame>, total: u64) {
        let run = self.id();
        let Some(q) = self.q_by(tab) else { return };
        q.run_id = run;
        q.sql = q.statement_text().to_string();
        q.at = util::now_ms();
        q.took = act.ms as i64;
        q.job_id = Some(job.clone());
        q.state = RunState::Done;
        q.bottom = BottomView::Results;
        q.grid = Some(Grid::new(Sheet::new("results", Kind::Data, frame), Some(Source::Job(job.clone())), total, run));
        if self.tab().id == tab {
            self.show(crate::ui::fx::What::Rows(tab));
        }
        self.fetch_job_info(tab, run, job);
        self.load_rows(tab, self.cfg.autoload_rows);
    }

    /// Keeps what the AI has done when it ends without an answer.
    pub(super) fn keep_steps(&mut self, w: AiWork, reply: &str) {
        if w.acts.is_empty() {
            return;
        }
        let turn = self.turn_of(&w);
        if let Some(q) = self.q_by(w.tab) {
            let user = q.ai_thread.pending_user.take().unwrap_or_default();
            q.ai_thread.add(AiTurn { user: with_notes(user, &w.said), reply: reply.into(), show_steps: true, ..turn });
        }
        self.queue_save();
    }

    /// What a turn says about how it was made.
    fn turn_of(&self, w: &AiWork) -> AiTurn {
        let mut steps = w.acts.clone();
        for s in steps.iter_mut().filter(|s| s.state == Outcome::Going) {
            (s.state, s.out) = (Outcome::Bad, "stopped".into());
        }
        AiTurn { steps, provider: self.ai.client.provider().badge().into(), model: self.ai_model_label(), spent: w.spent(), took_ms: w.since.elapsed().as_millis() as u64, ..Default::default() }
    }

    /// Handles completion of a multi-turn AI chat turn.
    pub(super) fn finish_ai_chat_turn(&mut self, id: u64, res: anyhow::Result<Box<AiChatResult>>) {
        let Some(mut w) = self.ai.work.take_if(|w| w.id == id) else { return };
        let tab = w.tab;
        let base = self.turn_of(&w);
        // Written too late for this answer, so it waits in the prompt.
        let late: Vec<String> = w.notes.as_ref().map(|n| std::mem::take(&mut *n.lock().unwrap())).unwrap_or_default().iter().map(Note::text).collect();
        w.said.truncate(w.said.len() - late.len());
        if let Some(q) = self.q_by(tab).filter(|_| !late.is_empty()) {
            let typed = q.ai_thread.input.expanded();
            q.ai_thread.input = Input::new([late.join("\n"), typed].join("\n").trim_end());
        }
        let expected_ver = w.version;
        let prov_badge = self.ai.client.provider().badge().to_string();
        let thought_rec = (!w.full_thinking.trim().is_empty()).then(|| {
            let ms = w.thought_ms.unwrap_or_else(|| w.think_since.map_or(0, |t0| t0.elapsed().as_millis() as u64));
            (ms, prov_badge.clone(), w.full_thinking.clone())
        });
        match res {
            Ok(done) => {
                if let Some(q) = self.q_by(tab) {
                    q.ai_thread.pending_user = None;
                }
                let mut applied_now = false;
                let mut note_msg = done.note.clone();
                let has_sql = done.sql.is_some();
                let bad = done.bad;
                if let Some(q) = self.q_by(tab) {
                    if let Some(sql) = &done.sql
                        && q.ai_thread.auto_apply
                        && !done.bad
                        && q.ed.version == expected_ver
                        && let Some(r) = q.ed.statement_or(&w.stmt)
                    {
                        q.ed.replace(r.0..r.1, sql);
                        q.popup = None;
                        q.ghost = None;
                        applied_now = true;
                    }
                    if let Some(th) = &thought_rec {
                        q.last_thought = Some(th.clone());
                    }
                    for tr in done.grounded_refs {
                        if !q.ai_thread.grounded_refs.contains(&tr) {
                            q.ai_thread.grounded_refs.push(tr);
                        }
                    }
                    let said = [done.note.0.trim().to_string()].into_iter().chain(done.doubts.iter().map(|d| format!("{d}. Space a n lists the notes."))).filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ");
                    let note_text = (!said.is_empty()).then_some(said);
                    let turn = AiTurn {
                        user: with_notes(done.user, &w.said),
                        reply: done.reply,
                        sql: done.sql,
                        prev_sql: done.prev_sql,
                        prev_bytes: done.prev_bytes,
                        new_bytes: done.new_bytes,
                        bad,
                        applied: applied_now,
                        thought: thought_rec,
                        grounded: done.grounded,
                        note: note_text,
                        used: done.used,
                        learned: done.learned,
                        show_sql: !applied_now && has_sql,
                        ..base
                    };
                    q.ai_thread.add(turn);
                }
                let saved_bytes = match (done.prev_bytes, done.new_bytes) {
                    (Some(was), Some(now)) if !bad && was >= (20 << 20) && now < was && (was - now) >= (10 << 20) && now.saturating_mul(10) <= was.saturating_mul(6) => Some(was - now),
                    _ => None,
                };
                if let Some(saved) = saved_bytes {
                    let _ = self.store.record_saving(saved);
                    if self.cfg.animations {
                        self.fx.start(crate::ui::fx::What::Shimmer(tab));
                    }
                }
                if applied_now {
                    self.after_input();
                }
                self.queue_save();
                if has_sql {
                    if bad {
                        self.toast(Tone::Bad, format!("{prov_badge}'s draft still has a dry-run error. Check SQL or ask a follow-up"));
                    } else if applied_now {
                        let extra = std::mem::take(&mut note_msg.0);
                        self.toast(if note_msg.1 { Tone::Warn } else { Tone::Good }, format!("Applied validated SQL. {extra}Ctrl+Enter runs it"));
                    } else {
                        self.toast(Tone::Good, "SQL ready in AI pane — press a or click Apply");
                    }
                }
            }
            Err(e) => {
                self.keep_steps(w, &format!("Ended without an answer: {e}"));
                if let Some(q) = self.q_by(tab) {
                    q.ai_thread.pending_user = None;
                }
                self.toast(Tone::Bad, format!("{prov_badge} error: {e}"));
                self.ai_failed(&e.to_string());
            }
        }
        self.fetch_usage(false);
    }

    /// Applies turn `idx`'s generated SQL into the active query editor.
    pub fn apply_turn_sql(&mut self, idx: usize) {
        let sql = self.q().and_then(|q| q.ai_thread.turns.get(idx)?.sql.clone());
        let Some(sql) = sql else {
            return self.toast(Tone::Info, "This turn has no SQL to apply");
        };
        if let Some(q) = self.q() {
            let r = q.ed.body();
            q.ed.replace(r.0..r.1, sql.trim_end_matches([';', ' ', '\n']));
            q.popup = None;
            q.ghost = None;
            for (i, t) in q.ai_thread.turns.iter_mut().enumerate() {
                t.applied = i == idx;
            }
        }
        self.after_input();
        self.queue_save();
        self.toast(Tone::Good, format!("Applied SQL from turn {} · Ctrl+Enter to run", idx + 1));
    }

    /// Reverts the active query editor back to the SQL from before turn `idx`.
    pub fn revert_turn_sql(&mut self, idx: usize) {
        let prev = self.q().and_then(|q| q.ai_thread.turns.get(idx)?.prev_sql.clone());
        let Some(prev) = prev else {
            return self.toast(Tone::Info, "No previous SQL saved for this turn");
        };
        if let Some(q) = self.q() {
            let r = q.ed.body();
            q.ed.replace(r.0..r.1, prev.trim_end_matches([';', ' ', '\n']));
            q.popup = None;
            q.ghost = None;
            if let Some(t) = q.ai_thread.turns.get_mut(idx) {
                t.applied = false;
            }
        }
        self.after_input();
        self.queue_save();
        self.toast(Tone::Info, format!("Reverted editor to SQL before turn {}", idx + 1));
    }

    /// Runs `Verify Refactor` comparing turn `idx`'s `prev_sql` vs its new `sql`.
    pub fn verify_turn_sql(&mut self, idx: usize) {
        let pair = self.q().and_then(|q| {
            let t = q.ai_thread.turns.get(idx)?;
            Some((t.prev_sql.clone()?, t.sql.clone()?))
        });
        let Some((before, after)) = pair else {
            return self.toast(Tone::Info, "Need both previous and revised SQL to verify refactor");
        };
        if let Some(q) = self.q() {
            q.bottom = BottomView::Results;
        }
        self.verify_refactor_pair(format!("Before turn {}", idx + 1), before, format!("Turn {}", idx + 1), after);
    }

    /// Prompts for confirmation before wiping a non-empty AI conversation.
    pub fn request_clear_ai_thread(&mut self) {
        let turns = self.q().map_or(0, |q| q.ai_thread.turns.len());
        if turns == 0 {
            self.clear_ai_thread();
        } else {
            self.overlay = Some(super::Overlay::Confirm {
                title: "Start a new AI thread?".into(),
                body: vec![format!("Clears {turns} existing turn{} in this tab's conversation.", if turns == 1 { "" } else { "s" })],
                yes: Action::ConfirmClearAiChat,
            });
        }
    }

    /// Clears the active tab's AI thread and starts a fresh conversation.
    pub fn clear_ai_thread(&mut self) {
        let tid = self.tab().id;
        if self.ai.work.as_ref().is_some_and(|w| w.tab == tid) {
            self.stop_ai();
        }
        if let Some(q) = self.q() {
            let keep_auto = q.ai_thread.auto_apply;
            q.ai_thread = AiThread { auto_apply: keep_auto, typing: true, ..Default::default() };
        }
        self.queue_save();
        self.toast(Tone::Info, "Started a new AI thread for this tab");
    }

    fn chat_stops(&mut self) -> Vec<Stop> {
        let tab = self.tab().id;
        let TabKind::Query(q) = &self.tabs[self.active].kind else { return vec![] };
        q.ai_thread.stops(self.ai.work.as_ref().filter(|w| w.tab == tab))
    }

    /// Leaves the prompt for the last answer or query. False when there is none.
    fn browse_chat(&mut self) -> bool {
        let Some(&last) = self.chat_stops().last() else { return false };
        if let Some(q) = self.q() {
            q.ai_thread.typing = false;
            q.ai_thread.stand_on(last);
        }
        true
    }

    /// Opens the rows behind an answer. After several queries they are listed
    /// with the cursor on the last one, which mostly led to the answer.
    pub(super) fn show_found(&mut self, turn: usize) {
        let Some(q) = self.q() else { return };
        let Some(t) = q.ai_thread.turns.get_mut(turn) else { return };
        let mut found: Vec<usize> = t.found().collect();
        if found.is_empty() {
            // Failed ones, and those from before their results were kept.
            found = (0..t.steps.len()).filter(|&i| t.steps[i].sql.is_some()).collect();
        }
        match found[..] {
            [] => self.toast(Tone::Info, "The AI ran no query for this answer"),
            [one] => self.open_ai_act(Some(turn), one),
            [.., last] => {
                t.show_steps = true;
                q.ai_thread.typing = false;
                q.ai_thread.stand_on((Some(turn), Some(last)));
                self.focus = Focus::Results;
            }
        }
    }

    /// Moves the cursor to the next answer or query. What is out of sight is
    /// scrolled to first, so that a long answer can be read on the way. Below
    /// the last one is the prompt; `j` stops above it, or it would be typed.
    fn move_in_chat(&mut self, down: bool, into_prompt: bool) {
        const LINES: usize = 3;
        let stops = self.chat_stops();
        let Some(q) = self.q() else { return };
        let th = &mut q.ai_thread;
        let here = if th.live { (None, th.act) } else { (th.selected_idx(), th.act) };
        let at = stops.iter().position(|s| *s == here).or_else(|| stops.iter().position(|s| *s == (here.0, None))).unwrap_or(stops.len());
        let next = if down { stops.get(at + 1) } else { at.checked_sub(1).and_then(|i| stops.get(i)) };
        let hidden = |s: &Stop| th.stops_at.iter().find(|x| x.0 == *s).is_some_and(|x| !th.shown.contains(&x.1));
        match next {
            Some(s) if !hidden(s) => th.stand_on(*s),
            None if down && th.scroll_up == 0 => th.typing |= into_prompt,
            _ if down => th.scroll_up = th.scroll_up.saturating_sub(LINES),
            // The next frame stops it at the top.
            _ => th.scroll_up += LINES,
        }
    }

    /// Keyboard controller when `focus == Focus::Results` and `q.bottom == BottomView::Ai`.
    pub(super) fn ai_chat_key(&mut self, k: KeyEvent) {
        let ctrl = k.modifiers.contains(M::CONTROL);
        let cmd = ctrl || k.modifiers.contains(M::SUPER);
        let shift = k.modifiers.contains(M::SHIFT);
        let alt = k.modifiers.contains(M::ALT);
        let tab = self.tab().id;
        let busy = self.ai.work.as_ref().is_some_and(|w| w.tab == tab);

        let typing = self.q().is_some_and(|q| q.ai_thread.typing);
        // Whoever is in the middle of a word when the AI asks did not answer it.
        let asks = busy && !cmd && !alt && self.ai.work.as_ref().and_then(|w| w.ask.as_ref()).is_some_and(|a| a.since.elapsed().as_millis() >= 700);
        if asks && (!typing || self.q().is_some_and(|q| q.ai_thread.input.text.is_empty())) {
            match k.code {
                K::Char('y') => return self.answer_ai(Allow::Once),
                // While browsing it opens what the cursor is on.
                K::Enter if typing => return self.answer_ai(Allow::Once),
                K::Char('a') => return self.answer_ai(Allow::Budget),
                K::Char('n') => return self.answer_ai(Allow::No),
                _ => {}
            }
        }
        if typing {
            let newline = (k.code == K::Enter && (shift || alt)) || (ctrl && k.code == K::Char('j'));
            if newline {
                if let Some(q) = self.q() {
                    q.ai_thread.input.insert_newline();
                }
                return;
            }
            match k.code {
                K::Esc => {
                    if let Some(q) = self.q() {
                        if q.ai_thread.input.selection().is_some() {
                            q.ai_thread.input.clear_selection();
                            return;
                        }
                        if q.ai_thread.transcript_sel.is_some() {
                            q.ai_thread.transcript_sel = None;
                            return;
                        }
                    }
                    if busy {
                        self.stop_ai();
                        if let Some(q) = self.q() {
                            q.ai_thread.pending_user = None;
                        }
                        self.toast(Tone::Info, "Cancelled AI turn");
                        return;
                    }
                    let has_turns = self.q().is_some_and(|q| !q.ai_thread.turns.is_empty());
                    if has_turns {
                        self.browse_chat();
                    } else if self.layout.zoom {
                        self.layout.zoom = false;
                    } else {
                        if let Some(q) = self.q()
                            && q.ai_thread.input.text.is_empty()
                        {
                            q.bottom = BottomView::Results;
                        }
                        self.focus = Focus::Editor;
                    }
                }
                K::Enter => {
                    let (disp, exp) = match self.q() {
                        Some(q) => (
                            q.ai_thread.input.text.trim().to_string(),
                            q.ai_thread.input.expanded().trim().to_string(),
                        ),
                        None => return,
                    };
                    if busy {
                        if exp.is_empty() || !self.tell_ai(&exp) {
                            return self.toast(Tone::Info, "AI is still answering — Esc cancels");
                        }
                        if let Some(q) = self.q() {
                            q.ai_thread.input = Input::default();
                            q.ai_thread.scroll_up = 0;
                        }
                        return;
                    }
                    if !exp.is_empty() {
                        if !self.need_ai(Action::Ask) {
                            return;
                        }
                        if let Some(q) = self.q() {
                            q.ai_thread.input = Input::default();
                        }
                        self.ask_thread(&disp, &exp);
                    }
                }
                K::Up => {
                    let empty = !shift && self.q().is_some_and(|q| q.ai_thread.input.text.is_empty());
                    if !(empty && self.browse_chat())
                        && let Some(q) = self.q()
                    {
                        q.ai_thread.input.move_vert(-1, 84, shift);
                    }
                }
                K::Down => {
                    if let Some(q) = self.q() {
                        q.ai_thread.input.move_vert(1, 84, shift);
                    }
                }
                K::Char('c') if cmd => {
                    if let Some(sel) = self.q().and_then(|q| {
                        q.ai_thread
                            .input
                            .selected_text()
                            .or_else(|| q.ai_thread.selected_transcript_text())
                    }) {
                        util::copy(&sel);
                        self.toast(Tone::Info, "Copied selection");
                    }
                }
                K::Char('x') if cmd => {
                    if let Some(q) = self.q()
                        && let Some(sel) = q.ai_thread.input.selected_text()
                    {
                        util::copy(&sel);
                        q.ai_thread.input.delete_selection();
                        self.toast(Tone::Info, "Cut selection");
                    }
                }
                K::PageUp => {
                    if let Some(q) = self.q() {
                        q.ai_thread.scroll_up = q.ai_thread.scroll_up.saturating_add(6);
                    }
                }
                K::PageDown => {
                    if let Some(q) = self.q() {
                        q.ai_thread.scroll_up = q.ai_thread.scroll_up.saturating_sub(6);
                    }
                }
                _ => {
                    if let Some(q) = self.q() {
                        q.ai_thread.input.key_multiline(k);
                    }
                }
            }
            return;
        }

        // Browsing: one cursor for answers and queries, and a key for each button.
        if let Some(q) = self.q().filter(|q| q.ai_thread.live && !busy) {
            (q.ai_thread.live, q.ai_thread.act) = (false, None);
        }
        match k.code {
            K::Char('c') if cmd => {
                if let Some(sel) = self.q().and_then(|q| q.ai_thread.selected_transcript_text()) {
                    util::copy(&sel);
                    self.toast(Tone::Info, "Copied selection");
                }
            }
            K::Esc => {
                if let Some(q) = self.q()
                    && q.ai_thread.transcript_sel.is_some()
                {
                    q.ai_thread.transcript_sel = None;
                    return;
                }
                if busy {
                    self.stop_ai();
                    if let Some(q) = self.q() {
                        q.ai_thread.pending_user = None;
                    }
                    self.toast(Tone::Info, "Cancelled AI turn");
                } else if self.layout.zoom {
                    self.layout.zoom = false;
                } else {
                    self.focus = Focus::Editor;
                }
            }
            K::Enter | K::Char('o') if self.q().is_some_and(|q| q.ai_thread.act.is_some()) => {
                let Some((turn, i)) = self.q().and_then(|q| Some((q.ai_thread.on_turn(), q.ai_thread.act?))) else { return };
                self.open_ai_act(turn, i);
            }
            K::Char('i') | K::Enter => {
                if let Some(q) = self.q() {
                    q.ai_thread.typing = true;
                    q.ai_thread.scroll_up = 0;
                }
            }
            K::Char('j') | K::Down => self.move_in_chat(true, k.code == K::Down),
            K::Char('k') | K::Up => self.move_in_chat(false, true),
            K::PageUp => {
                if let Some(q) = self.q() {
                    q.ai_thread.scroll_up = q.ai_thread.scroll_up.saturating_add(8);
                }
            }
            K::PageDown => {
                if let Some(q) = self.q() {
                    q.ai_thread.scroll_up = q.ai_thread.scroll_up.saturating_sub(8);
                }
            }
            K::Char('G') | K::End => {
                if let Some(q) = self.q() {
                    q.ai_thread.scroll_up = 0;
                    q.ai_thread.sel = q.ai_thread.turns.len().checked_sub(1);
                    (q.ai_thread.live, q.ai_thread.act) = (false, None);
                }
            }
            K::Char('g') | K::Home => {
                if let Some(q) = self.q() {
                    q.ai_thread.scroll_up = 10_000;
                    if !q.ai_thread.turns.is_empty() {
                        q.ai_thread.sel = Some(0);
                    }
                    (q.ai_thread.live, q.ai_thread.act) = (false, None);
                }
            }
            K::Char('t') => {
                if let Some(w) = self.ai.work.as_mut().filter(|w| w.tab == tab) {
                    w.show_thinking = !w.show_thinking;
                } else if let Some(q) = self.q()
                    && let Some(idx) = q.ai_thread.on_turn()
                    && let Some(t) = q.ai_thread.turns.get_mut(idx)
                    && t.thought.is_some()
                {
                    t.show_thought = !t.show_thought;
                }
            }
            K::Char('s') => {
                if let Some(q) = self.q()
                    && let Some(idx) = q.ai_thread.on_turn()
                    && let Some(t) = q.ai_thread.turns.get_mut(idx)
                    && !t.steps.is_empty()
                {
                    t.show_steps = !t.show_steps;
                    q.ai_thread.act = None;
                }
            }
            K::Char('o') => match self.q().and_then(|q| q.ai_thread.on_turn()) {
                Some(turn) => self.show_found(turn),
                None => self.toast(Tone::Info, "The AI ran no query for this answer"),
            },
            K::Char('d') => {
                if let Some(q) = self.q()
                    && let Some(idx) = q.ai_thread.on_turn()
                    && let Some(t) = q.ai_thread.turns.get_mut(idx)
                    && t.sql.is_some()
                {
                    t.show_sql = !t.show_sql;
                }
            }
            K::Char('a') => {
                if let Some(idx) = self.q().and_then(|q| q.ai_thread.on_turn()) {
                    self.apply_turn_sql(idx);
                }
            }
            K::Char('u') => {
                if let Some(idx) = self.q().and_then(|q| q.ai_thread.on_turn()) {
                    self.revert_turn_sql(idx);
                }
            }
            K::Char('v') => {
                if let Some(idx) = self.q().and_then(|q| q.ai_thread.on_turn()) {
                    self.verify_turn_sql(idx);
                }
            }
            K::Char('y') => {
                if let Some(sel) = self.q().and_then(|q| q.ai_thread.selected_transcript_text()) {
                    util::copy(&sel);
                    self.toast(Tone::Good, "Copied selection");
                    return;
                }
                let copy_str = self.q().and_then(|q| {
                    let idx = q.ai_thread.on_turn()?;
                    let t = q.ai_thread.turns.get(idx)?;
                    t.sql.clone().or_else(|| (!t.reply.is_empty()).then(|| t.reply.clone()))
                });
                if let Some(s) = copy_str {
                    util::copy(&s);
                    self.toast(Tone::Good, "Copied turn SQL / reply");
                }
            }
            K::Char(c @ ('m' | 'e' | 'x')) if !cmd => self.note_key(c),
            K::Char('n') => self.request_clear_ai_thread(),
            K::Char('1') => self.set_bottom_view(BottomView::Results),
            K::Char('2') => self.set_bottom_view(BottomView::Ai),
            K::Char('3') | K::Char('p') => self.set_bottom_view(BottomView::Plan),
            K::Char('z') => self.act(Action::Zoom),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compacts_multi_turn_history_and_tracks_manual_edits() {
        let mut thread = AiThread::default();
        for i in 1..=6 {
            thread.turns.push(AiTurn {
                user: format!("turn {i} request"),
                reply: format!("summary {i}"),
                sql: Some(format!("SELECT {i} AS n")),
                prev_sql: None,
                prev_bytes: Some(100 << 20),
                new_bytes: Some((100 - i * 10) << 20),
                bad: false,
                applied: true,
                thought: None,
                provider: "Claude".into(),
                grounded: vec!["orders".into()],
                note: None,
                show_thought: false,
                show_sql: false, ..Default::default() });
        }
        let (hist, prompt) = build_chat_messages(
            &thread,
            "SELECT 6 AS n, 'edited' AS flag",
            "Dry-run scans 20.0 MB (~$0.00)",
            "-- `p.d.orders` (id INT64)\n",
            "",
            "",
            "now group by flag",
            false,
        );
        // First 2 turns compacted into 1 summary exchange + 4 recent turns = 10 messages.
        assert_eq!(hist.len(), 10);
        assert!(hist[0].content.contains("Turn 1:") && hist[0].content.contains("Turn 2:"));
        assert!(prompt.contains("edited by user since last turn"));
        assert!(prompt.contains("Dry-run scans 20.0 MB"));
        assert!(prompt.contains("Request: now group by flag"));
    }

    #[test]
    fn computes_clean_sql_diff_and_cost_deltas() {
        let d = compute_sql_diff("SELECT a,\n  b\nFROM t", "SELECT a,\n  c,\n  b\nFROM t\nWHERE d = 1");
        assert!(d.contains(&('+', "  c,".into())));
        assert!(d.contains(&('+', "WHERE d = 1".into())));
        assert_eq!(format_cost_delta(Some(100 << 20), Some(25 << 20)).as_deref(), Some("100 MB → 25.0 MB (-75%)"));
        assert_eq!(format_cost_delta(None, Some(42 << 20)).as_deref(), Some("42.0 MB"));
    }

    #[test]
    fn thread_round_trips_through_store_json() {
        let mut th = AiThread { auto_apply: false, ..Default::default() };
        th.grounded_refs.push(TableRef::new("p", "d", "clickouts"));
        th.turns.push(AiTurn {
            user: "last 7 days".into(),
            reply: "Built CTE".into(),
            sql: Some("SELECT 1".into()),
            prev_sql: Some("SELECT 0".into()),
            prev_bytes: Some(10),
            new_bytes: Some(5),
            bad: false,
            applied: true,
            thought: Some((1200, "Claude".into(), "x".repeat(6000))),
            provider: "Claude".into(),
            grounded: vec!["clickouts".into()],
            note: None,
            show_thought: true,
            show_sql: true, ..Default::default() });
        let raw = th.to_store_json();
        let back = AiThread::from_store_json(&raw);
        assert_eq!(back.turns.len(), 1);
        assert!(!back.auto_apply);
        assert_eq!(back.grounded_refs.len(), 1);
        assert!(back.turns[0].thought.as_ref().unwrap().2.len() <= 4096);
        assert!(!back.turns[0].show_thought, "transient UI flags reset on load");
    }
}

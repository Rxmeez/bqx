//! BigQuery multi-statement script child-job browser.
use super::overlay::Overlay;
use super::state::*;
use super::{App, FIRST_PAGE, Msg, Tone};
use crate::bq::client::{FirstPage, Source};
use crate::bq::types::*;
use crate::grid::sheet::{Kind, Sheet};
use crate::ui::fx::What;
use crate::util;
use ratatui::crossterm::event::{KeyCode as K, KeyEvent};
use std::sync::Arc;

/// Overlay state for stepping through a BigQuery SCRIPT's child statements.
pub struct ScriptJobs {
    pub title: String,
    pub jobs: Vec<Job>,
    pub sel: usize,
    pub top: usize,
    pub loading: bool,
    pub tab: u64,
}

impl App {
    /// Fetches child jobs for a completed SCRIPT job (free API).
    pub(super) fn fetch_child_jobs(&self, tab: u64, run: u64, job: &JobId) {
        let (bq, project, parent_id) = (self.bq.clone(), job.project.clone(), job.id.clone());
        self.spawn(|tx| async move {
            let res = bq.child_jobs(&project, &parent_id).await;
            _ = tx.send(Msg::ChildJobs { tab, run, res });
        });
    }

    pub(super) fn got_child_jobs(&mut self, tab: u64, run: u64, res: anyhow::Result<Vec<Job>>) {
        match res {
            Ok(jobs) => {
                if let Some(q) = self.q_by(tab).filter(|q| q.run_id == run) {
                    q.children = jobs.clone();
                }
                if let Some(Overlay::ScriptJobs(s)) = &mut self.overlay
                    && s.tab == tab
                {
                    s.jobs = jobs;
                    s.loading = false;
                    s.sel = s.sel.min(s.jobs.len().saturating_sub(1));
                }
            }
            Err(e) => {
                if let Some(Overlay::ScriptJobs(s)) = &mut self.overlay
                    && s.tab == tab
                {
                    s.loading = false;
                }
                self.toast(Tone::Bad, format!("Could not list script statements: {e}"));
            }
        }
    }

    /// Opens the child-statement browser for the active query tab or selected job in JobsTab.
    pub(super) fn open_script_jobs(&mut self) {
        let tab = self.tab().id;
        match &self.tabs[self.active].kind {
            TabKind::Query(q) => {
                if !q.children.is_empty() {
                    let jobs = q.children.clone();
                    let sel = q.active_child.unwrap_or(0).min(jobs.len().saturating_sub(1));
                    self.overlay = Some(Overlay::ScriptJobs(Box::new(ScriptJobs {
                        title: format!("Script statements ({})", jobs.len()),
                        jobs,
                        sel,
                        top: 0,
                        loading: false,
                        tab,
                    })));
                    return;
                }
                if let Some(id) = q.job_id.clone() {
                    let run = q.run_id;
                    self.overlay = Some(Overlay::ScriptJobs(Box::new(ScriptJobs {
                        title: "Script statements".into(),
                        jobs: vec![],
                        sel: 0,
                        top: 0,
                        loading: true,
                        tab,
                    })));
                    self.fetch_child_jobs(tab, run, &id);
                } else {
                    self.toast(Tone::Info, "Run a multi-statement script first");
                }
            }
            TabKind::Jobs(j) => {
                let Some(cur) = j.current().cloned() else { return };
                self.overlay = Some(Overlay::ScriptJobs(Box::new(ScriptJobs {
                    title: format!("Script statements · {}", cur.id.id),
                    jobs: vec![],
                    sel: 0,
                    top: 0,
                    loading: true,
                    tab,
                })));
                self.fetch_child_jobs(tab, 0, &cur.id);
            }
            _ => self.toast(Tone::Info, "Script statements are available on query and job tabs"),
        }
    }

    pub(super) fn script_jobs_key(&mut self, k: KeyEvent) {
        let Some(Overlay::ScriptJobs(mut s)) = self.overlay.take() else { return };
        let n = s.jobs.len();
        match k.code {
            K::Down | K::Char('j') if n > 0 => s.sel = (s.sel + 1).min(n - 1),
            K::Up | K::Char('k') => s.sel = s.sel.saturating_sub(1),
            K::PageDown if n > 0 => s.sel = (s.sel + 10).min(n - 1),
            K::PageUp => s.sel = s.sel.saturating_sub(10),
            K::Home | K::Char('g') => s.sel = 0,
            K::End | K::Char('G') if n > 0 => s.sel = n - 1,
            K::Char('q') => return,
            K::Char('y') => {
                if let Some(j) = s.jobs.get(s.sel) {
                    util::copy(&j.sql);
                    self.toast(Tone::Good, "Copied statement SQL");
                }
            }
            K::Char('i') => {
                if let Some(j) = s.jobs.get(s.sel) {
                    util::copy(&j.id.id);
                    self.toast(Tone::Good, "Copied child job ID");
                }
            }
            K::Char('e') => {
                if let Some(j) = s.jobs.get(s.sel).cloned() {
                    self.new_query(&j.sql, Some(format!("step {}", s.sel + 1)));
                    return;
                }
            }
            K::Enter => {
                if let Some(j) = s.jobs.get(s.sel).cloned() {
                    let idx = s.sel;
                    self.load_child_result(s.tab, idx, j);
                    return;
                }
            }
            _ => {}
        }
        self.overlay = Some(Overlay::ScriptJobs(s));
    }

    /// Loads the stored result rows of a script's child job (free `jobs.getQueryResults`).
    fn load_child_result(&mut self, tab: u64, idx: usize, child: Job) {
        if let Some(err) = &child.error {
            self.toast(Tone::Bad, util::one_line(err, 120));
            return;
        }
        let bq = self.bq.clone();
        let run = self.q_by(tab).map_or(0, |q| q.run_id);
        let job_id = child.id.clone();
        self.toast(Tone::Info, format!("Loading statement #{}…", idx + 1));
        self.spawn(|tx| async move {
            let res = bq.wait(&job_id, FIRST_PAGE).await;
            _ = tx.send(Msg::ChildResult { tab, run, idx, job: child, res });
        });
    }

    pub(super) fn got_child_result(&mut self, tab: u64, run: u64, idx: usize, job: Job, res: anyhow::Result<FirstPage>) {
        if let Some(q) = self.q_by(tab)
            && q.run_id != run
        {
            return;
        }
        match res {
            Ok(p) if !p.frame.fields.is_empty() => {
                let run = self.id();
                let title = format!("step {} · {}", idx + 1, job.statement.to_lowercase());
                let grid = Grid::new(Sheet::new(title, Kind::Data, Arc::new(p.frame)), Some(Source::Job(job.id.clone())), p.total, run);
                if let Some(q) = self.q_by(tab) {
                    q.retire();
                    q.grid = Some(grid);
                    q.active_child = Some(idx);
                    q.state = RunState::Done;
                    q.took = job.elapsed();
                } else {
                    self.new_query(&job.sql, Some(format!("step {}", idx + 1)));
                    if let Some(q) = self.q() {
                        q.grid = Some(grid);
                        q.state = RunState::Done;
                        q.took = job.elapsed();
                        q.job = Some(job);
                    }
                }
                self.focus = Focus::Results;
                let cur_tab = self.tab().id;
                self.show(What::Rows(cur_tab));
                self.load_rows(cur_tab, self.cfg.autoload_rows);
            }
            Ok(_) => {
                self.toast(Tone::Info, format!("Statement #{} ({}) returned no rows", idx + 1, job.statement.to_lowercase()));
            }
            Err(e) => self.toast(Tone::Bad, format!("Could not load child result: {e}")),
        }
    }
}

//! Comparing two queries inside BigQuery: choose the other query, say what the
//! columns are, see the price, run. `grid::join` writes and reads the SQL.
use super::overlay::{Overlay, PickItem, PickKind};
use super::state::*;
use super::{App, Focus, Msg, Tone};
use crate::bq::types::{DryRun, Field};
use crate::grid::join::{self, Role, Shared};
use crate::util;
use anyhow::Result;

/// Rows of each side that a refactor is verified with.
const VERIFY_ROWS: u64 = 100_000;

/// One of the two queries.
#[derive(Clone, Default)]
pub struct Operand {
    pub name: String,
    pub sql: String,
}

/// The dialog between choosing two queries and running the comparison.
pub struct Versus {
    pub a: Operand,
    pub b: Operand,
    /// Of the newest request; older answers are dropped.
    pub key: u64,
    /// `None` while BigQuery is asked for the columns.
    pub cols: Option<Vec<Shared>>,
    pub notes: Vec<String>,
    pub sel: usize,
    pub top: usize,
    pub sql: String,
    pub price: Option<Result<DryRun, String>>,
}

pub enum VersusMsg {
    Columns(Result<(Vec<Field>, Vec<Field>)>),
    Price(Result<DryRun>),
}

fn clean(sql: &str) -> &str {
    sql.trim().trim_end_matches(|c: char| c == ';' || c.is_whitespace())
}

impl App {
    /// Lists the queries to compare the current one with.
    pub(super) fn versus(&mut self) {
        let here = self.tab().id;
        let now = self.q().map(|q| clean(q.statement_text()).to_string()).unwrap_or_default();
        if now.is_empty() {
            return self.toast(Tone::Info, "Write or open a query first. It is compared with one you choose next");
        }
        let one = |s: &str| util::one_line(crate::sql::skip_comments(s), 4000);
        let mut seen = std::collections::HashSet::from([now.clone()]);
        let mut items = vec![];
        // The result on screen may be older than the text, like the runs before it.
        let q = self.q().expect("checked above");
        let shown = q.grid.as_ref().map(|_| (q.sql.as_str(), q.at));
        for (sql, at) in shown.into_iter().chain(q.past.iter().map(|p| (p.sql.as_str(), p.at))) {
            if seen.insert(clean(sql).into()) {
                items.push((Operand { name: "Before".into(), sql: clean(sql).into() }, PickItem { label: one(sql), right: format!("this tab · {}", util::ago(at)), icon: "↺", ..Default::default() }));
            }
        }
        for t in self.tabs.iter().filter(|t| t.id != here) {
            let TabKind::Query(q) = &t.kind else { continue };
            let sql = clean(q.statement_text());
            if !sql.is_empty() && seen.insert(sql.into()) {
                items.push((Operand { name: t.title.clone(), sql: sql.into() }, PickItem { label: format!("{} · {}", t.title, one(sql)), right: "tab".into(), icon: "▪", ..Default::default() }));
            }
        }
        for h in self.history.iter().filter(|h| h.error.is_none() && h.project == self.project && !h.sql.starts_with(join::MARK)).take(3000) {
            let sql = clean(&h.sql);
            if seen.insert(sql.into()) {
                let name = h.name.clone();
                let label = name.as_ref().map_or_else(|| one(sql), |n| format!("{n} · {}", one(sql)));
                items.push((Operand { name: name.unwrap_or_else(|| "Before".into()), sql: sql.into() }, PickItem { label, right: util::ago(h.at), icon: "·", ..Default::default() }));
            }
        }
        if items.is_empty() {
            return self.toast(Tone::Info, "There is no other query yet. Open one in a second tab, or run this one and change it");
        }
        let (with, mut items): (Vec<_>, Vec<_>) = items.into_iter().unzip();
        items.iter_mut().enumerate().for_each(|(i, p)| (p.id, p.kind) = (i, PickKind::Versus));
        self.versus_with = with;
        self.pick(PickKind::Versus, items);
    }

    /// Opens the dialog, and asks BigQuery what columns both queries have.
    pub(super) fn versus_with(&mut self, i: usize) {
        let list = std::mem::take(&mut self.versus_with);
        let Some(a) = list.into_iter().nth(i) else { return };
        let title = self.tab().title.clone();
        let Some(q) = self.q() else { return };
        let name = if a.name == "Before" { "After".into() } else { title };
        let b = Operand { name, sql: clean(q.statement_text()).into() };
        let (key, project, bq, o) = (self.id(), self.bill_to(), self.bq.clone(), self.opts(vec![]));
        let (x, y) = (a.sql.clone(), b.sql.clone());
        self.overlay = Some(Overlay::Versus(Box::new(Versus { a, b, key, cols: None, notes: vec![], sel: 0, top: 0, sql: String::new(), price: None })));
        self.spawn(|tx| async move {
            let (p, q) = futures::join!(bq.dry_run(&project, &x, &o), bq.dry_run(&project, &y, &o));
            let fields = |r: Result<DryRun>, which: &str| match r {
                Ok(d) if d.statement == "SELECT" => Ok(d.fields),
                Ok(_) => Err(anyhow::anyhow!("The {which} query is not a single SELECT")),
                Err(e) => Err(anyhow::anyhow!("The {which} query: {e}")),
            };
            let res = fields(p, "first").and_then(|a| Ok((a, fields(q, "second")?)));
            _ = tx.send(Msg::Versus { key, res: VersusMsg::Columns(res) });
        });
    }

    pub(super) fn versus_answer(&mut self, key: u64, res: VersusMsg) {
        let Some(Overlay::Versus(v)) = self.overlay.as_mut().filter(|o| matches!(o, Overlay::Versus(v) if v.key == key)) else { return };
        match res {
            VersusMsg::Columns(Ok((a, b))) => {
                let (cols, notes) = join::columns(&a, &b);
                if cols.is_empty() {
                    v.price = Some(Err("These two queries have no column in common".into()));
                }
                (v.cols, v.notes) = (Some(cols), notes);
                self.versus_price();
            }
            VersusMsg::Columns(Err(e)) => (v.cols, v.price) = (Some(vec![]), Some(Err(e.to_string()))),
            VersusMsg::Price(r) => v.price = Some(r.map_err(|e| e.to_string())),
        }
    }

    /// Writes the SQL for the roles on screen and asks what it scans.
    fn versus_price(&mut self) {
        let (key, project, o) = (self.id(), self.bill_to(), self.opts(vec![]));
        let bq = self.bq.clone();
        let Some(Overlay::Versus(v)) = &mut self.overlay else { return };
        let Some(cols) = v.cols.as_ref().filter(|c| !c.is_empty()) else { return };
        v.sql = join::sql((&v.a.name, &v.a.sql), (&v.b.name, &v.b.sql), cols);
        (v.key, v.price) = (key, None);
        let sql = v.sql.clone();
        self.spawn(|tx| async move {
            let res = bq.dry_run(&project, &sql, &o).await;
            _ = tx.send(Msg::Versus { key, res: VersusMsg::Price(res) });
        });
    }

    /// Gives a column its next role, or the one asked for.
    pub(super) fn versus_role(&mut self, i: usize, role: Option<Role>) {
        let Some(Overlay::Versus(v)) = &mut self.overlay else { return };
        let Some(c) = v.cols.as_mut().and_then(|c| c.get_mut(i)) else { return };
        c.role = role.unwrap_or(c.role.next());
        v.sel = i;
        self.versus_price();
    }

    pub(super) fn versus_swap(&mut self) {
        let Some(Overlay::Versus(v)) = &mut self.overlay else { return };
        if v.cols.as_ref().is_none_or(|c| c.is_empty()) {
            return;
        }
        std::mem::swap(&mut v.a, &mut v.b);
        v.cols.iter_mut().flatten().for_each(|c| std::mem::swap(&mut c.a, &mut c.b));
        for n in &mut v.notes {
            *n = match n.strip_prefix("Only in the first") {
                Some(r) => format!("Only in the second{r}"),
                None => n.replacen("Only in the second", "Only in the first", 1),
            };
        }
        self.versus_price();
    }

    /// Puts the comparison into a tab of its own. Running it goes the usual way:
    /// dry run first, then the question whether it may cost that much.
    pub(super) fn versus_go(&mut self, run: bool) {
        let Some(Overlay::Versus(v)) = &self.overlay else { return };
        // A query BigQuery refused can still be opened and looked at.
        if v.sql.is_empty() || (run && matches!(v.price, Some(Err(_)))) {
            return;
        }
        let title = if v.a.name == "Before" { format!("{} changes", self.tabs[self.active].title) } else { format!("{} vs {}", v.a.name, v.b.name) };
        let (sql, project) = (v.sql.clone(), self.bill_to());
        self.overlay = None;
        self.new_query(&sql, Some(title));
        if let Some(q) = self.q() {
            q.project = project;
            q.ed.go(0, false);
        }
        self.after_input();
        if run {
            self.run(false);
            self.focus = Focus::Results;
        }
    }

    // ---- Verify Refactor (`Space c v`): parallel Before vs After run + cost/time/row diff ----

    /// Lists other open query tabs, prior runs on this tab, and history to verify a refactor against.
    pub(super) fn verify_refactor(&mut self) {
        self.versus();
        if let Some(Overlay::Picker(p)) = &mut self.overlay
            && p.kind == PickKind::Versus
        {
            p.kind = PickKind::VerifyRefactor;
            for item in &mut p.offer.items {
                item.kind = PickKind::VerifyRefactor;
            }
        }
    }

    /// Directly launches a cost-guarded Verify Refactor comparing two explicit SQL strings
    /// (used by 1-click `Verify` inside the multi-turn AI bottom pane).
    pub(super) fn verify_refactor_pair(&mut self, name_a: String, sql_a: String, name_b: String, sql_b: String) {
        let a = Operand { name: name_a, sql: clean(&sql_a).into() };
        let b = Operand { name: name_b, sql: clean(&sql_b).into() };
        self.price_verify_refactor(a, b);
    }

    /// Runs a free parallel dry-run on Before and After, enforces `read_only_guard`,
    /// asks for confirmation if combined cost exceeds `confirm_above_usd`, and otherwise launches.
    pub(super) fn verify_refactor_with(&mut self, i: usize) {
        let list = std::mem::take(&mut self.versus_with);
        let Some(a) = list.into_iter().nth(i) else { return };
        let title = self.tab().title.clone();
        let Some(q) = self.q() else { return };
        let name = if a.name == "Before" { "After".into() } else { title };
        let b = Operand { name, sql: clean(q.statement_text()).into() };
        self.price_verify_refactor(a, b);
    }

    fn price_verify_refactor(&mut self, a: Operand, b: Operand) {
        if self.cfg.read_only_guard {
            for (label, sql) in [(&a.name, &a.sql), (&b.name, &b.sql)] {
                if let crate::sql::WriteKind::Mutating(ops) = crate::sql::classify_write(sql, "") {
                    self.toast(
                        Tone::Warn,
                        format!("Verify Refactor blocked by read_only_guard: '{label}' contains {}", ops.join(", ")),
                    );
                    return;
                }
            }
        }
        let tab = self.tab().id;
        let project = self.bill_to();
        let bq = self.bq.clone();
        let params: Vec<crate::bq::types::Param> = self
            .q()
            .map(|q| q.param_list().into_iter().filter(|p| !p.value.is_empty()).collect())
            .unwrap_or_default();
        let opts = self.opts(params);
        let read_only = self.cfg.read_only_guard;
        self.toast(Tone::Info, format!("Dry-running '{}' and '{}' ($0) before Verify Refactor…", a.name, b.name));
        self.spawn(|tx| async move {
            let res = async {
                let (da, db) = tokio::try_join!(bq.dry_run(&project, &a.sql, &opts), bq.dry_run(&project, &b.sql, &opts))?;
                if read_only {
                    for (label, sql, stmt) in [(&a.name, &a.sql, &da.statement), (&b.name, &b.sql, &db.statement)] {
                        if let crate::sql::WriteKind::Mutating(ops) = crate::sql::classify_write(sql, stmt) {
                            anyhow::bail!("Verify Refactor blocked by read_only_guard: '{label}' is {}", ops.join(", "));
                        }
                    }
                }
                anyhow::Ok((a, b, da.bytes, db.bytes, da.unknown || db.unknown))
            }
            .await;
            _ = tx.send(Msg::VerifyRefactorPriced { tab, res });
        });
    }

    pub(super) fn on_verify_refactor_priced(
        &mut self,
        tab: u64,
        res: anyhow::Result<(Operand, Operand, u64, u64, bool)>,
    ) {
        if self.tab().id != tab {
            return;
        }
        match res {
            Ok((a, b, bytes_a, bytes_b, unknown)) => {
                let usd = self.cfg.usd_per_tib;
                let limit = self.cfg.confirm_above_usd;
                let total_bytes = bytes_a.saturating_add(bytes_b);
                let total_cost = util::cost(total_bytes, usd);
                self.pending_refactor = Some((a.clone(), b.clone()));
                if unknown || total_cost > limit {
                    let mut body = vec![
                        "Runs both queries in parallel with BigQuery query cache disabled to measure exact cost, latency, and row-level equivalence.".into(),
                        format!(
                            "'{}': {} (~{}) · '{}': {} (~{})",
                            a.name,
                            util::bytes(bytes_a),
                            util::usd(util::cost(bytes_a, usd)),
                            b.name,
                            util::bytes(bytes_b),
                            util::usd(util::cost(bytes_b, usd)),
                        ),
                        format!("Combined scan: {} (~{}).", util::bytes(total_bytes), util::usd(total_cost)),
                    ];
                    if unknown {
                        body.push("One or both queries have unknown cost (script/dynamic SQL).".into());
                    }
                    self.overlay = Some(Overlay::Confirm {
                        title: "Verify refactor in parallel?".into(),
                        body,
                        yes: super::Action::ForceVerifyRefactor,
                    });
                    return;
                }
                self.launch_verify_refactor();
            }
            Err(e) => self.toast(Tone::Bad, format!("Verify refactor preflight failed: {e}")),
        }
    }

    pub(super) fn launch_verify_refactor(&mut self) {
        let Some((a, b)) = self.pending_refactor.take() else { return };
        let tab = self.tab().id;
        let project = self.bill_to();
        let bq = self.bq.clone();
        let params: Vec<crate::bq::types::Param> = self
            .q()
            .map(|q| q.param_list().into_iter().filter(|p| !p.value.is_empty()).collect())
            .unwrap_or_default();
        let mut opts = self.opts(params);
        opts.no_cache = true;
        self.toast(Tone::Info, format!("Running '{}' and '{}' in parallel to verify refactor…", a.name, b.name));
        self.spawn(|tx| async move {
            let run_one = |sql: String| {
                let (bq, project, opts) = (bq.clone(), project.clone(), opts.clone());
                async move {
                    let t0 = std::time::Instant::now();
                    let (job, first) = bq.start_rows(&project, &sql, &opts, VERIFY_ROWS).await?;
                    let ms = t0.elapsed().as_millis() as i64;
                    let billed = bq
                        .job(&job)
                        .await
                        .ok()
                        .map(|j| j.billed.max(0) as u64)
                        .unwrap_or(0);
                    anyhow::Ok((first.frame, first.total, billed, ms))
                }
            };
            let res = async {
                let (ra, rb) = tokio::try_join!(run_one(a.sql.clone()), run_one(b.sql.clone()))?;
                let old_side = crate::grid::diff::Side { name: a.name.clone(), frame: std::sync::Arc::new(ra.0), total: ra.1 };
                let new_side = crate::grid::diff::Side { name: b.name.clone(), frame: std::sync::Arc::new(rb.0), total: rb.1 };
                let mut sheet = crate::grid::diff::compare(&old_side, &new_side, &[])
                    .map_err(|e| anyhow::anyhow!(e))?;
                if let Some(d) = &mut sheet.diff {
                    d.refactor = Some(crate::grid::diff::RefactorDelta {
                        old_bytes: ra.2,
                        new_bytes: rb.2,
                        old_ms: ra.3,
                        new_ms: rb.3,
                    });
                }
                anyhow::Ok(Box::new(sheet))
            }
            .await;
            _ = tx.send(Msg::VerifyRefactorDone { tab, res });
        });
    }

    pub(super) fn on_verify_refactor_done(&mut self, tab: u64, res: Result<Box<crate::grid::sheet::Sheet>>) {
        match res {
            Ok(sheet) => {
                let summary = sheet.diff.as_ref().map(|d| {
                    let delta = d.refactor.map(|r| r.summary(self.cfg.usd_per_tib)).unwrap_or_default();
                    let same = !d.differs() && d.lost + d.gained == 0;
                    let [before, after] = d.part.map(|p| p.map(|(_, all)| all));
                    if same && (before.is_some() || after.is_some()) {
                        // What was not looked at is not verified.
                        let n = |all: Option<u64>| util::count(all.unwrap_or(d.same as u64));
                        if before != after {
                            format!("Not the same: {} rows before and {} after. {delta}", n(before), n(after))
                        } else {
                            format!("The first {} of {} rows are the same. Space c q compares all of them in BigQuery. {delta}", util::count(d.same as u64), n(before))
                        }
                    } else if same {
                        format!("✓ Refactor verified identical! {delta}")
                    } else {
                        let part = if before.is_some() || after.is_some() { " in the first rows" } else { "" };
                        let cols = if d.lost + d.gained > 0 { format!(" · columns +{} −{}", d.gained, d.lost) } else { String::new() };
                        format!("Refactor diff{part}: +{} −{} ~{}{cols} · {delta}", d.added, d.removed, d.changed)
                    }
                });
                let gen_id = self.id();
                if let Some(q) = self.q_by(tab) {
                    let total = sheet.frame.len as u64;
                    q.state = RunState::Done;
                    q.retire();
                    q.grid = Some(Grid::new(*sheet, None, total, gen_id));
                }
                if self.tab().id == tab {
                    self.focus = Focus::Results;
                }
                if let Some(msg) = summary {
                    let tone = if msg.starts_with('✓') { Tone::Good } else { Tone::Warn };
                    self.toast(tone, msg);
                }
            }
            Err(e) => self.toast(Tone::Bad, format!("Verify refactor failed: {e}")),
        }
    }
}

//! The next move: one concrete suggestion for what the user is likely to do
//! now, taken with Ctrl+N. Rules and history come first because they are
//! instant and explainable; edits are proven by a free dry run before they show.
use super::state::*;
use super::{Action, App, Msg};
use crate::bq::types::*;
use crate::grid::ops;
use crate::sql::scope::{Ctx, Target};
use crate::util;
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::time::{Duration, Instant};

/// BigQuery's smallest charge for reading a table.
pub const MIN_BILL: u64 = 10 << 20;

pub struct Next {
    pub label: String,
    pub what: Do,
    /// Bytes scanned after the edit, once a dry run has confirmed it.
    pub bytes: Option<u64>,
    /// Edits stay hidden until the dry run accepts them.
    pub ready: bool,
    /// What sort of advice it is; how often it is taken decides its rank.
    pub kind: &'static str,
    since: Instant,
}

pub enum Do {
    Edit(Range<usize>, String),
    Act(Action),
    /// Opens a past query.
    Open(String),
    Freq(String),
    /// One of `App::savings`.
    Save(usize),
}

impl App {
    /// Recomputes the suggestion when the situation changed.
    pub(super) fn think(&mut self) {
        self.save_money();
        let mut h = std::collections::hash_map::DefaultHasher::new();
        let id = self.tab().id;
        if let Some(q) = self.q() {
            let grid = q.grid.as_ref().map(|g| (g.gen_id, g.loading, g.sheets.len()));
            (id, q.dry_key, std::mem::discriminant(&q.dry), std::mem::discriminant(&q.state), q.run_id, grid).hash(&mut h);
        } else {
            id.hash(&mut h);
        }
        // The ideas for a lower cost arrive after the cost.
        self.found().map(|s| (s.of, s.list.is_some())).hash(&mut h);
        // History may arrive after the start screen is up.
        self.history.first().map(|x| x.at).hash(&mut h);
        let key = h.finish();
        if key == self.next_key {
            return;
        }
        self.next_key = key;
        if let Some(n) = self.next.take().filter(|n| n.ready && n.since.elapsed() > Duration::from_secs(3)) {
            self.learn(n.kind, false);
        }
        self.next = self.guess();
        if let Some(Next { what: Do::Edit(r, s), .. }) = &self.next {
            let (r, s) = (r.clone(), s.clone());
            let Some(q) = self.q() else { return };
            let (a, z) = q.target();
            if r.start < a || r.end > z {
                self.next = None;
                return;
            }
            let sql = format!("{}{s}{}", &q.ed.text()[a..r.start], &q.ed.text()[r.end..z]);
            let (project, params) = (q.project.clone(), q.param_list().into_iter().filter(|p| !p.value.is_empty()).collect());
            let (bq, o) = (self.bq.clone(), self.opts(params));
            self.spawn(|tx| async move {
                let res = bq.dry_run(&project, &sql, &o).await.map(|d| d.bytes).ok();
                _ = tx.send(Msg::NextProof { key, bytes: res });
            });
        }
    }

    pub(super) fn next_proof(&mut self, key: u64, bytes: Option<u64>) {
        if key != self.next_key {
            return;
        }
        match (bytes, &mut self.next) {
            (Some(b), Some(n)) => {
                n.bytes = Some(b);
                n.ready = true;
            }
            _ => self.next = self.ai_fix(),
        }
    }

    pub(super) fn ai_fix(&mut self) -> Option<Next> {
        let broken = self.q().is_some_and(|q| matches!(&q.dry, Dry::Err(m, at) if at.is_some() || m.starts_with("Not found: ")) && matches!(q.state, RunState::Failed(_)));
        (broken && self.ai.ask_ready).then(|| Next { label: format!("Fix this with {}", self.ai.client.provider().badge()), what: Do::Act(Action::Fix), bytes: None, ready: true, kind: "ai", since: Instant::now() })
    }

    /// Remembers, on this machine only, whether a kind of advice is taken.
    pub(super) fn learn(&self, kind: &str, taken: bool) {
        let (yes, all) = self.taste(kind);
        self.store.set(&format!("next:{kind}"), &format!("{} {}", yes + u32::from(taken), all + 1));
    }

    /// How often a kind of advice was taken, out of how often it was shown.
    fn taste(&self, kind: &str) -> (u32, u32) {
        let s = self.store.get(&format!("next:{kind}")).unwrap_or_default();
        s.split_once(' ').and_then(|(a, b)| Some((a.parse().ok()?, b.parse().ok()?))).unwrap_or_default()
    }

    /// Advice nobody takes stops appearing.
    pub(super) fn wanted(&self, kind: &str) -> bool {
        let (yes, all) = self.taste(kind);
        yes > 0 || all < 20
    }

    fn guess(&mut self) -> Option<Next> {
        let project = self.project.clone();
        let edit = |kind, label: String, r: Range<usize>, s: String| Some(Next { label, what: Do::Edit(r, s), bytes: None, ready: false, kind, since: Instant::now() });
        let now = |kind, label: String, what: Do| Some(Next { label, what, bytes: None, ready: true, kind, since: Instant::now() });
        let TabKind::Query(q) = &self.tabs[self.active].kind else { return None };
        let text = q.ed.text();
        match &q.dry {
            Dry::Idle => {
                let last = self.history.iter().find(|h| h.error.is_none() && h.project == project)?;
                now("reopen", format!("Reopen {}", util::one_line(crate::sql::skip_comments(&last.sql), 46)), Do::Open(last.sql.clone()))
            }
            Dry::Pending => None,
            Dry::Err(m, at) => {
                if let (Some(fix), Some(at)) = (m.split("Did you mean ").nth(1).and_then(|s| s.split('?').next()), at)
                    && let Some(k) = q.ed.toks().iter().find(|k| k.start <= *at && *at < k.end)
                {
                    // The same slip is usually repeated, say in GROUP BY.
                    let (bad, fix) = (k.text(text), fix.trim());
                    let (a, z) = q.ed.statement();
                    let mut s = String::new();
                    let mut from = a;
                    for t in q.ed.toks().iter().filter(|t| t.start >= a && t.end <= z && t.text(text) == bad) {
                        s += &text[from..t.start];
                        s += fix;
                        from = t.end;
                    }
                    s += &text[from..z];
                    return edit("typo", format!("Change {} to {fix}", util::fit(bad, 24)), a..z, s);
                }
                if m.starts_with("Not found: Table")
                    && let Some(n) = self.near_table()
                {
                    return edit("table", format!("Did you mean {}", n.1), n.0, n.1);
                }
                // Some tables refuse to be read without a filter on their partitions.
                if m.contains("without a filter over column")
                    && let Some((label, r, s)) = self.required_filter()
                {
                    return edit("partition", label, r, s);
                }
                self.ai_fix()
            }
            Dry::Ok(_) if self.step_changed() => now("step", format!("Go on from this with {}", self.ai.client.provider().badge()), Do::Act(Action::AiStepBack)),
            Dry::Ok(_) => {
                if let Some(s) = self.found() {
                    // Another suggestion now would only be replaced in a moment.
                    let list = s.list.as_ref()?;
                    if let Some(i) = self.best_saving() {
                        return Some(Next { label: list[i].label.clone(), what: Do::Save(i), bytes: Some(list[i].bytes), ready: true, kind: list[i].kind, since: Instant::now() });
                    }
                }
                if text.lines().any(|l| l.len() > 160) && self.wanted("layout") {
                    return now("layout", "Lay this query out".into(), Do::Act(Action::Format));
                }
                let g = q.grid.as_ref().filter(|g| g.sheets.len() == 1 && !g.loading && q.sql == q.statement_text())?;
                let follow = q.follow.as_ref().filter(|_| self.wanted("follow")).and_then(|f| now("follow", format!("You then ran {}", util::one_line(crate::sql::skip_comments(f), 46)), Do::Open(f.clone())));
                // A low-cardinality text column is what people break down by.
                let s = &g.sheets[0];
                let rows = &s.rows[..s.rows.len().min(1000)];
                let few = |c: &usize| {
                    let f = &s.frame.fields[*c];
                    matches!(f.ty, Ty::String | Ty::Bool) && !f.repeated && (2..=20).contains(&ops::profile(&s.frame, *c, rows).distinct)
                };
                let count = (0..s.frame.fields.len()).filter(|_| rows.len() >= 20 && self.wanted("count")).find(few).and_then(|c| {
                    let n = s.frame.fields[c].name.clone();
                    now("count", format!("Count rows by {n}"), Do::Freq(n))
                });
                // The kind that is taken more often goes first.
                let score = |k| {
                    let (yes, all) = self.taste(k);
                    f64::from(yes + 1) / f64::from(all + 2)
                };
                if score("follow") > score("count") { follow.or(count) } else { count.or(follow) }
            }
        }
    }

    /// The misspelt table in the query and its closest real name.
    fn near_table(&self) -> Option<(Range<usize>, String)> {
        let TabKind::Query(q) = &self.tabs[self.active].kind else { return None };
        let c = Ctx::new(q.ed.text(), q.ed.toks(), q.ed.statement(), &self.project);
        let bad = c.tables().into_iter().find(|t| self.cat.tables.get(&(t.project.clone(), t.dataset.clone())).is_some_and(|v| !v.iter().any(|x| x.id == t.table)))?;
        let all = &self.cat.tables[&(bad.project.clone(), bad.dataset.clone())];
        let best = all.iter().map(|t| (distance(&t.id, &bad.table), &t.id)).min()?;
        let k = q.ed.toks().iter().find(|k| k.text(q.ed.text()).trim_matches('`').ends_with(&bad.table))?;
        let word = k.text(q.ed.text());
        (best.0 <= 1 + bad.table.len() / 4).then(|| (k.start..k.end, word.replace(&bad.table, best.1)))
    }

    /// Adds the filter that a table insists on.
    fn required_filter(&self) -> Option<(String, Range<usize>, String)> {
        let TabKind::Query(q) = &self.tabs[self.active].kind else { return None };
        let c = Ctx::new(q.ed.text(), q.ed.toks(), q.ed.statement(), &self.project);
        c.tables().iter().find_map(|t| {
            let i = self.cat.infos.get(t).filter(|i| i.require_filter)?;
            let (cond, days) = recent(i)?;
            let (r, s) = add_where(&c, t, &cond)?;
            Some((format!("{} needs a filter: the {} {days} days", t.table, if stale(i, days) { "newest" } else { "last" }), r, s))
        })
    }

    pub fn do_next(&mut self) {
        let Some(n) = self.next.take().filter(|n| n.ready) else {
            return self.toast(Tone::Info, "No suggestion right now");
        };
        if !matches!(n.what, Do::Save(_)) {
            self.learn(n.kind, true);
        }
        match n.what {
            Do::Edit(r, s) => {
                if let Some(q) = self.q() {
                    q.ed.replace(r, &s);
                    q.popup = None;
                    q.ghost = None;
                    self.focus = Focus::Editor;
                }
            }
            Do::Act(a) => self.act(a),
            Do::Save(i) => self.use_saving(i),
            Do::Open(sql) => {
                if self.q().is_some_and(|q| q.ed.text().trim().is_empty()) {
                    self.q().unwrap().ed.set(&sql);
                    self.focus = Focus::Editor;
                } else {
                    self.new_query(&sql, None);
                }
            }
            Do::Freq(col) => {
                if let Some(g) = self.grid()
                    && let Some(c) = g.top().frame.fields.iter().position(|f| f.name == col)
                {
                    g.top().goto_src(c);
                    self.act(Action::Freq);
                }
            }
        }
    }
}

/// Whether nothing was written for longer than `days`, so that a filter
/// counting back from today would find nothing.
pub(super) fn stale(i: &TableInfo, days: u32) -> bool {
    i.modified > 0 && util::now_ms() - i.modified > i64::from(days) * 86_400_000
}

/// `column >= <recent>` for a time-partitioned table, and the days it covers.
/// Counts back from the last change when the table is no longer written to.
pub fn recent(i: &TableInfo) -> Option<(String, u32)> {
    let (_, g) = i.partition.as_ref()?;
    let days = if g == "MONTH" || g == "YEAR" { 90 } else { 7 };
    recent_days(i, days).map(|c| (c, days))
}

/// The same for a given number of days.
pub(super) fn recent_days(i: &TableInfo, days: u32) -> Option<String> {
    let (c, _) = i.partition.as_ref()?;
    let ty = i.fields.iter().find(|f| f.name == *c).map_or(Ty::Timestamp, |f| f.ty);
    let (f, now) = match ty {
        Ty::Date => ("DATE", "DATE"),
        Ty::Datetime => ("DATETIME", "DATETIME"),
        Ty::Timestamp => ("TIMESTAMP", "TIMESTAMP"),
        _ => return None,
    };
    if stale(i, days) {
        let day = chrono::DateTime::from_timestamp_millis(i.modified - i64::from(days) * 86_400_000)?.format("%Y-%m-%d");
        return Some(format!("{c} >= {f} '{day}'"));
    }
    Some(format!("{c} >= {f}_SUB(CURRENT_{now}(), INTERVAL {days} DAY)"))
}

/// ANDs `cond` into the query block that reads `t`, creating WHERE if needed.
pub(super) fn add_where(c: &Ctx, t: &TableRef, cond: &str) -> Option<(Range<usize>, String)> {
    let n = c.toks.len();
    let blocks: Vec<_> = std::iter::once(0..n).chain((0..n).filter(|&i| c.is(i, "(")).map(|i| i + 1..c.close(i))).collect();
    let (b, alias, many) = blocks.into_iter().find_map(|b| {
        let rels = c.rels(b.clone());
        let r = rels.iter().find(|r| r.target == Target::Table(t.clone()))?;
        Some((b, r.alias.clone(), rels.len() > 1))
    })?;
    // Token indexes of this block, without anything nested in brackets.
    let mut flat = vec![];
    let mut i = b.start;
    while i < b.end {
        flat.push(i);
        i = if c.is(i, "(") { c.close(i) } else { i + 1 };
    }
    let any = |i: usize, w: &[&str]| w.iter().any(|w| c.is(i, w));
    if flat.iter().any(|&i| any(i, &["UNION", "INTERSECT"])) {
        return None;
    }
    let from = *flat.iter().find(|&&i| c.is(i, "FROM"))?;
    let lower = c.t(from) == "from";
    let fix = |s: String| if lower { s.to_lowercase() } else { s };
    let (col, rest) = cond.split_once(' ')?;
    let col = if many { format!("{alias}.{col}") } else { col.into() };
    let cond = format!("{col} {}", fix(rest.into()));
    let stop = flat.iter().copied().find(|&i| i > from && any(i, &["GROUP", "HAVING", "QUALIFY", "WINDOW", "ORDER", "LIMIT", ";"])).unwrap_or(b.end);
    let end = c.toks.get(stop.checked_sub(1)?)?.end;
    match flat.iter().copied().find(|&i| i > from && c.is(i, "WHERE")) {
        Some(w) => {
            let a = c.toks.get(w + 1).filter(|_| w + 1 < stop)?.start;
            let old = &c.sql[a..end];
            let or = flat.iter().any(|&i| i > w && i < stop && c.is(i, "OR"));
            let old = if or { format!("({old})") } else { old.into() };
            Some((a..end, format!("{cond}{}{old}", fix(" AND ".into()))))
        }
        None => Some((end..end, format!("\n{} {cond}", fix("WHERE".into())))),
    }
}

/// Edit distance, for "did you mean" on table names.
fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.chars().enumerate() {
        let mut diag = row[0];
        row[0] = i + 1;
        for (j, y) in b.iter().enumerate() {
            let up = row[j + 1];
            row[j + 1] = (diag + usize::from(x != *y)).min(up + 1).min(row[j] + 1);
            diag = up;
        }
    }
    row[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with(sql: &str) -> Option<String> {
        let toks = crate::sql::lex(sql);
        let c = Ctx::new(sql, &toks, (0, sql.len()), "p");
        let (r, s) = add_where(&c, &TableRef::new("p", "d", "t"), "day >= X()")?;
        Some(format!("{}{s}{}", &sql[..r.start], &sql[r.end..]))
    }

    #[test]
    fn recent_counts_from_the_last_change_of_an_idle_table() {
        let mut i = TableInfo { partition: Some(("day".into(), "DAY".into())), fields: vec![Field::new("day", Ty::Date)], modified: util::now_ms(), ..Default::default() };
        assert_eq!(recent(&i).unwrap().0, "day >= DATE_SUB(CURRENT_DATE(), INTERVAL 7 DAY)");
        i.modified = 1_700_000_000_000;
        assert_eq!(recent(&i).unwrap().0, "day >= DATE '2023-11-07'");
    }

    #[test]
    fn adds_filters_in_the_right_place() {
        let is = |a: &str, b: &str| assert_eq!(with(a).as_deref(), Some(b));
        is("select * from d.t limit 5", "select * from d.t\nwhere day >= x() limit 5");
        is("SELECT * FROM d.t WHERE a = 1 OR b = 2 ORDER BY 1", "SELECT * FROM d.t WHERE day >= X() AND (a = 1 OR b = 2) ORDER BY 1");
        is("SELECT * FROM d.t x JOIN d.u y USING (id)", "SELECT * FROM d.t x JOIN d.u y USING (id)\nWHERE x.day >= X()");
        is("WITH c AS (SELECT a FROM d.t) SELECT * FROM c;", "WITH c AS (SELECT a FROM d.t\nWHERE day >= X()) SELECT * FROM c;");
        assert_eq!(with("SELECT 1 FROM d.t UNION ALL SELECT 2 FROM d.u"), None);
    }

    #[test]
    fn edit_distance() {
        assert_eq!(distance("orders", "ordrs"), 1);
        assert_eq!(distance("abc", ""), 3);
    }
}

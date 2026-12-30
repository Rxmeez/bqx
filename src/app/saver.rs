//! Ways to make the query under the cursor cheaper. Every idea is tried with a
//! free dry run, and only what really scans less is shown.
use super::next::{MIN_BILL, add_where, recent_days, stale};
use super::overlay::Overlay;
use super::state::*;
use super::{App, Focus, Msg, Tone};
use crate::bq::types::*;
use crate::sql::scope::{Ctx, Target};
use crate::util;
use futures::StreamExt;
use std::collections::HashMap;
use std::ops::Range;

#[derive(Clone, Debug)]
pub struct Saving {
    pub label: String,
    /// What sort of advice it is; see `Next::kind`.
    pub kind: &'static str,
    pub what: Way,
    /// Bytes scanned when it is followed.
    pub bytes: u64,
}

#[derive(Clone, Debug)]
pub enum Way {
    /// Replaces a part of the statement; counted from where that starts.
    Edit(Range<usize>, String),
    /// The free preview shows the same rows.
    Preview(TableRef),
}

/// What was found for one statement.
#[derive(Default)]
pub struct Savings {
    /// The dry run it belongs to, and how many schemas were known.
    pub of: (u64, usize),
    /// `None` while the dry runs are out.
    pub list: Option<Vec<Saving>>,
    /// What no dry run can show.
    pub notes: Vec<String>,
}

/// A `SELECT *` whose largest columns could be left out.
struct Star {
    t: TableRef,
    /// Where `*` ends, in the statement.
    at: usize,
    lower: bool,
    bytes: u64,
    /// Columns that may be large and that the query does not name.
    cols: Vec<String>,
}

type Sizes = HashMap<TableRef, Vec<(String, u64)>>;

/// Billing starts at 10 MB, so less is no saving.
fn billed(n: u64) -> u64 {
    n.max(MIN_BILL)
}

/// Whether scanning `now` instead of `was` is worth a hint.
fn worth(was: u64, now: u64) -> bool {
    billed(now) as f64 <= billed(was) as f64 * 0.9
}

/// Leaves out the columns that make up a large part of the table.
fn except(s: &Star, sizes: &[(String, u64)]) -> Option<Saving> {
    let mut big: Vec<&(String, u64)> = sizes.iter().filter(|c| s.cols.contains(&c.0) && c.1 * 5 >= s.bytes).collect();
    big.sort_by_key(|c| std::cmp::Reverse(c.1));
    big.truncate(3);
    if big.is_empty() {
        return None;
    }
    let names: Vec<String> = big.iter().map(|c| crate::sql::quote_path(&c.0)).collect();
    let word = if s.lower { "except" } else { "EXCEPT" };
    let size: u64 = big.iter().map(|c| c.1).sum();
    let label = format!("Leave out {}, {} of {}", names.join(", "), util::bytes(size), s.t.table);
    Some(Saving { label, kind: "columns", what: Way::Edit(s.at..s.at, format!(" {word} ({})", names.join(", "))), bytes: 0 })
}

impl App {
    /// Schemas known for the tables a dry run named: more of them, more ideas.
    fn known(&self, d: &DryRun, sql: &str) -> usize {
        // A table per day needs the list of its days.
        let listed = |t: &&TableRef| self.cat.tables.contains_key(&(t.project.clone(), t.dataset.clone()));
        let days = if sql.contains('*') { d.tables.iter().filter(listed).count() } else { 0 };
        d.tables.iter().filter(|t| self.cat.infos.contains_key(t)).count() + days
    }

    /// Tries every idea for the current statement, unless that was done.
    pub(super) fn save_money(&mut self) {
        let TabKind::Query(q) = &self.tabs[self.active].kind else { return };
        let Dry::Ok(d) = &q.dry else { return };
        if d.statement != "SELECT" || d.unknown || d.bytes <= MIN_BILL {
            return;
        }
        let of = (q.dry_key, self.known(d, q.statement_text()));
        if self.savings.of == of {
            return;
        }
        // Asked with every message, so nothing is copied before this.
        let d = d.clone();
        let (ideas, stars, notes) = self.ideas(&d);
        let same = self.savings.of.0 == of.0;
        let Some(q) = self.q() else { return };
        let (sql, project) = (q.statement_text().to_string(), q.project.clone());
        let params = q.param_list().into_iter().filter(|p| !p.value.is_empty()).collect();
        // Another schema arrived: what is on screen stays until the answer is here.
        let old = self.savings.list.take().filter(|_| same);
        if ideas.is_empty() && stars.is_empty() {
            self.savings = Savings { of, list: Some(vec![]), notes };
            return;
        }
        self.savings = Savings { of, list: old, notes };
        let (bq, o, mut sizes) = (self.bq.clone(), self.opts(params), Sizes::new());
        for s in &stars {
            if let Some(v) = self.col_bytes.get(&s.t) {
                sizes.insert(s.t.clone(), v.clone());
            }
        }
        self.spawn(|tx| async move {
            let plain = crate::bq::client::RunOpts { params: vec![], ..o.clone() };
            let cols: Vec<(TableRef, String)> = stars.iter().filter(|s| !sizes.contains_key(&s.t)).flat_map(|s| s.cols.iter().map(|c| (s.t.clone(), c.clone()))).collect();
            let run_ideas = |batch: Vec<Saving>| {
                let (bq, project, o, sql) = (&bq, &project, &o, &sql);
                async move {
                    let mut indexed: Vec<(usize, Saving)> = futures::stream::iter(batch.into_iter().enumerate())
                        .map(|(idx, mut s)| async move {
                            if let Way::Edit(r, new) = &s.what {
                                let sql = format!("{}{new}{}", &sql[..r.start], &sql[r.end..]);
                                s.bytes = bq.dry_run(project, &sql, o).await.ok()?.bytes;
                                // Nothing at all to read means that nothing matches.
                                if s.bytes == 0 {
                                    return None;
                                }
                            }
                            Some((idx, s))
                        })
                        .buffer_unordered(6)
                        .filter_map(|x| async { x })
                        .collect()
                        .await;
                    indexed.sort_by_key(|x| x.0);
                    indexed.into_iter().map(|x| x.1).collect::<Vec<_>>()
                }
            };
            // Overlap column-size dry runs with partition/shard ideas instead of two sequential waves.
            let col_fut = async {
                let mut new = Sizes::new();
                let mut found = futures::stream::iter(cols)
                    .map(|(t, c)| {
                        let sql = format!("select `{c}` from `{}`", t.full());
                        let (bq, project, plain) = (&bq, &project, &plain);
                        async move { bq.dry_run(project, &sql, plain).await.ok().map(|d| (t, c, d.bytes)) }
                    })
                    .buffer_unordered(6);
                while let Some(x) = found.next().await {
                    if let Some((t, c, n)) = x {
                        new.entry(t).or_default().push((c, n));
                    }
                }
                new
            };
            let (new, mut list) = futures::join!(col_fut, run_ideas(ideas));
            sizes.extend(new.clone());
            let star_ideas: Vec<Saving> = stars.iter().filter_map(|s| except(s, sizes.get(&s.t)?)).collect();
            if !star_ideas.is_empty() {
                list.extend(run_ideas(star_ideas).await);
            }
            list.retain(|s| matches!(s.what, Way::Preview(_)) || worth(d.bytes, s.bytes));
            _ = tx.send(Msg::Savings { of, list, sizes: new });
        });
    }

    pub(super) fn saved(&mut self, of: (u64, usize), list: Vec<Saving>, sizes: Sizes) {
        self.col_bytes.extend(sizes);
        if self.savings.of == of {
            self.savings.list = Some(list);
        }
    }

    /// What was found for the statement on screen.
    pub fn found(&self) -> Option<&Savings> {
        let TabKind::Query(q) = &self.tabs[self.active].kind else { return None };
        (self.savings.of.0 == q.dry_key && matches!(q.dry, Dry::Ok(_))).then_some(&self.savings)
    }

    /// The idea to show unasked. A month of data beats a week, when it helps.
    pub fn best_saving(&self) -> Option<usize> {
        let l = self.found()?.list.as_ref()?;
        let first = |k: &str| l.iter().position(|s| s.kind == k);
        let mut v: Vec<usize> = ["preview", "partition", "shards", "columns"].iter().filter(|k| self.wanted(k)).filter_map(|k| first(k)).collect();
        v.sort_by_key(|&i| l[i].bytes);
        v.first().copied()
    }

    fn ideas(&self, d: &DryRun) -> (Vec<Saving>, Vec<Star>, Vec<String>) {
        let (mut out, mut stars, mut notes) = (vec![], vec![], vec![]);
        let TabKind::Query(q) = &self.tabs[self.active].kind else { return (out, stars, notes) };
        let (text, from) = (q.ed.text(), q.target().0);
        let low = q.statement_text().to_lowercase();
        let after = low.split_once("where").map_or("", |x| x.1);
        let c = Ctx::new(text, q.ed.toks(), q.target(), &self.project);
        let direct = c.tables();
        let rel = |r: Range<usize>| r.start - from..r.end - from;

        // The free preview, for a plain look at a table.
        let n = c.toks.len() - usize::from(c.is(c.toks.len().saturating_sub(1), ";"));
        let plain = ["SELECT", "*", "FROM"].iter().enumerate().all(|(i, w)| c.is(i, w)) && n > 5 && c.is(n - 2, "LIMIT") && !(3..n - 2).any(|i| [",", "WHERE", "JOIN", "ORDER", "QUALIFY", "TABLESAMPLE", "FOR", "UNION", "("].iter().any(|w| c.is(i, w)));
        let table = |t: &TableRef| self.cat.infos.get(t).filter(|i| i.kind == "TABLE");
        if let (true, [t]) = (plain, &direct[..])
            && table(t).is_some()
        {
            out.push(Saving { label: format!("Preview {} instead, for free", t.table), kind: "preview", what: Way::Preview(t.clone()), bytes: 0 });
        }

        // The newest partitions only, also through a view that shows the column.
        for t in &d.tables {
            let Some(i) = self.cat.infos.get(t) else { continue };
            let Some((col, grain)) = &i.partition else { continue };
            if after.contains(&col.to_lowercase()) {
                continue;
            }
            let of = if direct.contains(t) { Some(t) } else { direct.iter().find(|v| self.cat.infos.get(v).is_some_and(|i| i.view_sql.is_some() && i.fields.iter().any(|f| f.name.eq_ignore_ascii_case(col)))) };
            let Some(of) = of else { continue };
            let spans: &[u32] = match grain.as_str() {
                "MONTH" => &[90, 365],
                "YEAR" => &[365],
                _ => &[30, 7, 90],
            };
            for &days in spans {
                let Some(cond) = recent_days(i, days) else { continue };
                let Some((r, s)) = add_where(&c, of, &cond) else { continue };
                let which = if stale(i, days) { "newest" } else { "last" };
                out.push(Saving { label: format!("Only the {which} {days} days of {}", of.table), kind: "partition", what: Way::Edit(rel(r), s), bytes: 0 });
            }
        }

        // A view may hide its tables. Then one of its dates may be what they are
        // partitioned by, and the dry run knows.
        if out.iter().all(|s| s.kind != "partition") {
            for v in &direct {
                let Some(i) = self.cat.infos.get(v).filter(|i| i.kind.contains("VIEW")) else { continue };
                for f in i.fields.iter().filter(|f| !f.repeated && matches!(f.ty, Ty::Date | Ty::Datetime | Ty::Timestamp) && !after.contains(&f.name.to_lowercase())).take(4) {
                    let as_if = TableInfo { partition: Some((f.name.clone(), "DAY".into())), fields: vec![f.clone()], ..Default::default() };
                    for days in [30, 7] {
                        let Some((r, s)) = recent_days(&as_if, days).and_then(|cond| add_where(&c, v, &cond)) else { continue };
                        out.push(Saving { label: format!("Only the last {days} days of {} by {}", v.table, f.name), kind: "partition", what: Way::Edit(rel(r), s), bytes: 0 });
                    }
                }
            }
        }

        for t in &direct {
            // One table per day under a common name.
            let last = self.cat.concrete(t);
            if last != *t
                && !low.contains("_table_suffix")
                && let Some(day) = last.table.get(t.table.len() - 1..).and_then(|d| chrono::NaiveDate::parse_from_str(d, "%Y%m%d").ok())
            {
                let idle = (chrono::Utc::now().date_naive() - day).num_days() > 7;
                for days in [30i64, 7] {
                    let cond = if idle {
                        format!("_TABLE_SUFFIX >= '{}'", (day - chrono::Days::new(days as u64)).format("%Y%m%d"))
                    } else {
                        format!("_TABLE_SUFFIX >= FORMAT_DATE('%Y%m%d', DATE_SUB(CURRENT_DATE(), INTERVAL {days} DAY))")
                    };
                    if let Some((r, s)) = add_where(&c, t, &cond) {
                        let which = if idle { "newest" } else { "last" };
                        out.push(Saving { label: format!("Only the {which} {days} days of {}", t.table), kind: "shards", what: Way::Edit(rel(r), s), bytes: 0 });
                    }
                }
            }
            if let Some(i) = table(t).filter(|i| !i.clustering.is_empty() && !i.clustering.iter().any(|k| after.contains(&k.to_lowercase()))) {
                notes.push(format!("{} is sorted by {}. A filter on that reads less than any dry run can tell", t.table, i.clustering.join(", ")));
            }
        }

        // Columns too large to read without a reason.
        for i in 0..c.toks.len() {
            if !(c.is(i, "SELECT") && c.is(i + 1, "*")) || c.is(i + 2, "EXCEPT") || c.is(i + 2, "REPLACE") {
                continue;
            }
            let rels = c.rels(c.block(i));
            let [r] = &rels[..] else { continue };
            let Target::Table(t) = &r.target else { continue };
            // A dry run over hundreds of daily tables takes seconds, so not one per column.
            let Some(info) = table(t).filter(|i| i.fields.len() > 1 && !t.table.ends_with('*')) else { continue };
            let large = |f: &&Field| f.repeated || matches!(f.ty, Ty::String | Ty::Bytes | Ty::Json | Ty::Record | Ty::Geography);
            let cols: Vec<String> = info.fields.iter().filter(large).filter(|f| !low.contains(&f.name.to_lowercase())).take(20).map(|f| f.name.clone()).collect();
            if !cols.is_empty() && !stars.iter().any(|s: &Star| s.t == *t) {
                stars.push(Star { t: t.clone(), at: c.toks[i + 1].end - from, lower: c.t(i) == "select", bytes: info.bytes, cols });
            }
        }

        let sorted = direct.iter().any(|t| self.cat.infos.get(t).is_none_or(|i| !i.clustering.is_empty()));
        if !sorted && !plain && c.toks.iter().enumerate().any(|(i, _)| c.is(i, "LIMIT")) {
            notes.push("LIMIT does not lower the cost: the rows are read before they are cut".into());
        }
        (out, stars, notes)
    }

    /// Opens the list of ideas.
    pub(super) fn cheaper(&mut self) {
        let small = self.q().and_then(|q| if let Dry::Ok(d) = &q.dry { Some(d.bytes <= MIN_BILL) } else { None });
        match small {
            None => self.toast(Tone::Info, "The cost of a query has to be known first"),
            Some(true) => self.toast(Tone::Good, "This is as cheap as it gets: BigQuery charges for 10 MB at least"),
            Some(false) => self.overlay = Some(Overlay::Cheaper { sel: self.best_saving().unwrap_or(0) }),
        }
    }

    pub(super) fn use_saving(&mut self, i: usize) {
        let Some(s) = self.found().and_then(|f| f.list.as_ref()?.get(i)).cloned() else { return };
        self.overlay = None;
        self.learn(s.kind, true);
        self.next = None;
        match s.what {
            Way::Preview(t) => self.open_table(t, TablePage::Preview),
            Way::Edit(r, new) => {
                let key = self.savings.of.0;
                // The place is only right in the text it was found in.
                let Some(q) = self.q().filter(|q| super::dry_key(q) == key) else { return };
                let a = q.target().0;
                q.ed.replace(a + r.start..a + r.end, &new);
                q.popup = None;
                q.ghost = None;
                self.focus = Focus::Editor;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn savings_count_from_the_smallest_bill() {
        assert!(worth(1 << 30, 1 << 20));
        assert!(!worth(10 << 20, 1), "10 MB is billed either way");
        assert!(!worth(100 << 20, 95 << 20), "a few percent are not worth a hint");
    }

    #[test]
    fn large_columns_are_left_out() {
        let s = Star { t: TableRef::new("p", "d", "t"), at: 8, lower: true, bytes: 100, cols: vec!["html".into(), "note".into(), "order".into()] };
        let size = |v: &[(&str, u64)]| v.iter().map(|(n, b)| (n.to_string(), *b)).collect::<Vec<_>>();
        let e = except(&s, &size(&[("note", 5), ("order", 20), ("html", 60), ("id", 90)])).unwrap();
        assert!(matches!(&e.what, Way::Edit(r, x) if *r == (8..8) && x == " except (html, `order`)"), "{e:?}");
        assert!(except(&s, &size(&[("note", 5)])).is_none());
    }
}

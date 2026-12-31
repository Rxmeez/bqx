//! What the AI may do with data when the user allows it: run queries within a
//! budget, and look at their results without paying again. Rows stay in memory
//! for one question; the user sees every step.
use super::Msg;
use super::state::{AiAct, AiRows, Outcome};
use crate::ai::agent::{Act, Desk, Names, What};
use crate::bq::{
    Client,
    client::{RunOpts, Source},
    types::*,
};
use crate::config::Config;
use crate::grid::{
    expr::MiniRegex,
    frame::Frame,
    ops,
    sheet::{Filter, Kind, Sheet, Sort},
};
use crate::util;
use futures::future::BoxFuture;
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use tokio::sync::oneshot;

/// Rows of one result that are kept for looking at it here.
const KEEP: u64 = 100_000;
/// BigQuery bills no less than this for a query that reads a table.
const LEAST: u64 = 10 << 20;
/// The user's own result, as the AI calls it.
pub const SCREEN: &str = "screen";

/// The answer to a question about going on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Allow {
    Once,
    /// Also lifts the budget for the rest of this question.
    Budget,
    No,
}

/// A question to the user that the AI waits for.
pub struct Ask {
    pub text: String,
    /// It is about the budget, so lifting that is an answer.
    pub budget: bool,
    pub since: std::time::Instant,
    pub reply: oneshot::Sender<Allow>,
}

/// A query of the AI in the user's version.
pub struct Edit {
    pub why: String,
    pub sql: String,
    /// Its result and how many rows that has, when the user has run it.
    pub rows: Option<(Arc<Frame>, u64)>,
    /// The run those rows came from, and how long it took.
    pub job: Option<JobId>,
    pub ms: u64,
}

/// What came of a query.
struct Ran {
    /// For the model, and in a few words for the user.
    text: String,
    short: String,
    bytes: u64,
    job: JobId,
    ms: u64,
}

impl Edit {
    /// For the model.
    pub fn text(&self) -> String {
        format!("I changed your query \"{}\" to the one below. Mine replaces yours: go on from it, and correct what you concluded from yours.\n```sql\n{}\n```", self.why, self.sql)
    }
}

/// What the user adds while the AI works.
pub enum Note {
    Said(String),
    Edit(Edit),
}

impl Note {
    pub fn text(&self) -> String {
        match self {
            Self::Said(s) => s.clone(),
            Self::Edit(e) => e.text(),
        }
    }
}

pub type Lookup = Box<dyn Fn(String) -> BoxFuture<'static, Option<String>> + Send + Sync>;

struct Held {
    frame: Arc<Frame>,
    /// All rows there are; more than those of `frame` when it is not complete.
    total: u64,
}

pub struct Bench {
    pub id: u64,
    pub tx: Sender<Msg>,
    pub bq: Client,
    pub project: String,
    pub opts: RunOpts,
    pub usd_per_tib: f64,
    pub confirm_above: f64,
    /// Bytes that may be billed before the user is asked.
    pub budget: u64,
    pub notes: Arc<Mutex<Vec<Note>>>,
    /// What the user has asked for.
    pub asked: String,
    /// Finds schemas of the tables in a text, for free.
    pub lookup: Lookup,
    /// Characters of a result the model gets to see.
    room: usize,
    billed: u64,
    lifted: bool,
    held: BTreeMap<String, Held>,
    count: usize,
    edits: usize,
}

impl Bench {
    /// The limits of the user's settings. `local` models have less room.
    pub fn new(id: u64, tx: Sender<Msg>, (bq, project, opts): (Client, String, RunOpts), cfg: &Config, local: bool) -> Self {
        Self {
            id,
            tx,
            bq,
            project,
            opts,
            usd_per_tib: cfg.usd_per_tib,
            confirm_above: cfg.confirm_above_usd,
            budget: (cfg.ai.budget_gb * (1u64 << 30) as f64) as u64,
            notes: Default::default(),
            asked: String::new(),
            lookup: Box::new(|_| Box::pin(async { None })),
            room: if local { 4_000 } else { 8_000 },
            billed: 0,
            lifted: false,
            held: BTreeMap::new(),
            count: 0,
            edits: 0,
        }
    }

    /// Takes over a query the user has changed, with its rows if there are any:
    /// they are paid for already. Returns what the model gets to read.
    pub fn take(&mut self, e: Edit) -> String {
        let mut text = e.text();
        let out = match e.rows {
            Some((frame, total)) => {
                self.edits += 1;
                let name = format!("edit{}", self.edits);
                let all: Vec<usize> = (0..frame.fields.len()).collect();
                let rows: Vec<u32> = (0..frame.len.min(20) as u32).collect();
                text += &format!("\nI have run it, so you need not. The result is \"{name}\": {}\n{}", size(&frame, total), self.table(&frame, &all, &rows));
                self.held.insert(name, Held { frame, total });
                plural(total, "row")
            }
            None => {
                text += "\nI have not run it.";
                "not run yet".into()
            }
        };
        let act = AiAct { what: format!("{} · your query", e.why), sql: Some(e.sql), out, bytes: None, state: Outcome::Good, job: e.job, ms: e.ms };
        _ = self.tx.send(Msg::AiAct { id: self.id, at: self.count, act });
        self.count += 1;
        text
    }

    /// Hands over the result on the user's screen, and says what it is.
    pub fn show(&mut self, frame: Arc<Frame>, total: u64) -> String {
        let note = format!("The result on the user's screen is \"{SCREEN}\": {}\n", size(&frame, total));
        self.held.insert(SCREEN.into(), Held { frame, total });
        note
    }

    async fn ask(&self, text: String, budget: bool) -> Allow {
        let (reply, answer) = oneshot::channel();
        _ = self.tx.send(Msg::AiAllow { id: self.id, ask: Ask { text, budget, since: std::time::Instant::now(), reply } });
        answer.await.unwrap_or(Allow::No)
    }

    /// Why a query of this price has to be asked about, or nothing.
    fn too_much(&self, d: &DryRun) -> Option<(String, bool)> {
        if d.unknown {
            return Some(("BigQuery cannot say what this query costs".into(), false));
        }
        let usd = util::cost(d.bytes, self.usd_per_tib);
        let price = format!("{} (~{})", util::bytes(d.bytes.max(LEAST)), util::usd(usd));
        if d.bytes == 0 {
            return None;
        }
        if usd > self.confirm_above {
            return Some((format!("This query scans {price}"), false));
        }
        if self.lifted || self.billed + d.bytes.max(LEAST) <= self.budget {
            return None;
        }
        Some(match self.budget {
            0 => (format!("This query scans {price}"), true),
            b => (format!("This query scans {price}, over the budget of {} per question ({} used)", util::bytes(b), util::bytes(self.billed)), true),
        })
    }

    async fn run(&mut self, sql: &str, name: &str) -> Result<Ran, String> {
        let writes = crate::sql::classify_write(sql, "");
        if writes.is_mutating() {
            return Err(format!("only SELECT may run here, not {}", writes.ops().join(", ")));
        }
        if crate::ai::is_unrequested_metadata_query(&self.asked, sql) {
            return Err("INFORMATION_SCHEMA costs money. The step \"schema\" says the same for free".into());
        }
        let d = match self.bq.dry_run(&self.project, sql, &self.opts).await {
            Ok(d) => d,
            // Often it is a table or column that does not exist.
            Err(e) => return Err(format!("{e}{}", (self.lookup)(format!("{sql}\n{e}")).await.map_or(String::new(), |s| format!("\nSchemas:\n{s}")))),
        };
        if d.statement != "SELECT" {
            return Err("only a single SELECT may run here".into());
        }
        if let Some((p, _)) = d.params.first() {
            return Err(format!("the parameter @{p} has no value. Write the value into the query"));
        }
        let mut o = self.opts.clone();
        let mut extra = false;
        match self.too_much(&d) {
            None if d.bytes > 0 && !self.lifted => {
                // The estimate can be too low, the budget holds all the same.
                let left = self.budget.saturating_sub(self.billed).max(LEAST);
                o.max_bytes = Some(o.max_bytes.map_or(left, |m| m.min(left)));
            }
            None => {}
            Some((why, budget)) => match self.ask(why, budget).await {
                Allow::Once => extra = true,
                Allow::Budget => self.lifted = true,
                Allow::No => return Err("the user did not allow this query because of its cost. Find a cheaper way, or answer without it".into()),
            },
        }
        // On its own, so that a job that has just started is known, and can be
        // cancelled, even when the AI is stopped at this very moment.
        let (bq, tx, project, s, id) = (self.bq.clone(), self.tx.clone(), self.project.clone(), sql.to_string(), self.id);
        let since = std::time::Instant::now();
        let started = tokio::spawn(async move {
            let r = bq.start(&project, &s, &o, 10_000).await;
            if let Ok(st) = &r {
                _ = tx.send(Msg::AiJob { id, job: Some(st.job.clone()) });
            }
            r
        });
        let started = started.await.map_err(|e| e.to_string())?.map_err(|e| e.to_string())?;
        let first = match started.first {
            Some(f) => Ok(f),
            None => self.bq.wait(&started.job, 10_000).await,
        };
        _ = self.tx.send(Msg::AiJob { id: self.id, job: None });
        let ms = since.elapsed().as_millis() as u64;
        let mut bytes = 0;
        if d.bytes > 0 || d.unknown {
            // Until BigQuery has said it, the estimate counts.
            bytes = d.bytes.max(LEAST);
            if let Ok(job) = self.bq.job(&started.job).await {
                bytes = job.billed.max(0) as u64;
                _ = self.tx.send(Msg::AiBill(Box::new(job)));
            }
            self.billed += bytes;
            // What was allowed on its own does not use up the budget.
            self.budget += if extra { bytes } else { 0 };
        }
        let first = first.map_err(|e| e.to_string())?;
        let (mut frame, total) = (first.frame, first.total);
        let have = frame.len as u64;
        if have < total && total <= KEEP {
            let fields = Arc::new(frame.fields.clone());
            let (rest, _) = self.bq.rows(&Source::Job(started.job.clone()), &fields, have, total - have).await.map_err(|e| e.to_string())?;
            frame.append(rest);
        }
        let frame = Arc::new(frame);
        let all: Vec<usize> = (0..frame.fields.len()).collect();
        let rows: Vec<u32> = (0..frame.len.min(20) as u32).collect();
        let text = format!("\"{name}\": {}\n{}", size(&frame, total), self.table(&frame, &all, &rows));
        _ = self.tx.send(Msg::AiRows(AiRows { job: started.job.clone(), frame: frame.clone(), total }));
        self.held.insert(name.into(), Held { frame, total });
        Ok(Ran { text, short: plural(total, "row"), bytes, job: started.job, ms })
    }

    /// A sheet of a result with its filters set, or why that is impossible.
    fn sheet(&self, of: &str, filters: &Map<String, Value>, whole: bool) -> Result<Sheet, String> {
        let h = self.held.get(of).ok_or_else(|| {
            let names: Vec<_> = self.held.keys().map(|k| format!("\"{k}\"")).collect();
            format!("there is no result \"{of}\". {}", if names.is_empty() { "Run a query first".into() } else { format!("There are {}", names.join(", ")) })
        })?;
        if (whole || !filters.is_empty()) && (h.frame.len as u64) < h.total {
            return Err(format!("only {} of {} rows of \"{of}\" are here, so this would be wrong. Do it in SQL with run", util::count(h.frame.len as u64), util::count(h.total)));
        }
        let mut s = Sheet::new(of, Kind::Data, h.frame.clone());
        for (name, v) in filters {
            let c = column(&h.frame, name)?;
            for v in v.as_array().map_or(std::slice::from_ref(v), Vec::as_slice) {
                let text = match v {
                    Value::Null => "null".into(),
                    Value::String(s) => s.clone(),
                    v => format!("={v}"),
                };
                if let Some(p) = text.trim().strip_prefix("!~").or(text.trim().strip_prefix('~')) {
                    MiniRegex::compile(p.trim()).map_err(|e| format!("the pattern for {name}: {e}"))?;
                }
                s.add_filter(Filter::parse(c, &text).ok_or_else(|| format!("the filter for {name} is empty"))?);
            }
        }
        Ok(s)
    }

    /// Rows of a frame as text for the model, within the room there is.
    fn table(&self, f: &Frame, cols: &[usize], rows: &[u32]) -> String {
        if rows.is_empty() {
            return "(no rows)".into();
        }
        let mut out = cols.iter().map(|&c| f.fields[c].name.as_str()).collect::<Vec<_>>().join(" | ");
        for (n, &r) in rows.iter().enumerate() {
            let cells: Vec<_> = cols.iter().map(|&c| if f.cols[c].is_null(r as usize) { "NULL".into() } else { cell(&f.text(c, r as usize)) }).collect();
            let line = cells.join(" | ");
            if out.len() + line.len() > self.room && n > 0 {
                out += &format!("\n({} more rows left out to save room; ask for fewer columns)", rows.len() - n);
                break;
            }
            out += "\n";
            out += &line;
        }
        out
    }

    /// Looks at a result: the text for the model, and a few words for the user.
    fn look(&self, what: &What) -> Result<(String, String), String> {
        match what {
            What::Run { .. } | What::Schema { .. } => Err("not a look".into()),
            What::Rows { of, r#where, sort, columns, from, limit } => {
                let mut s = self.sheet(of, r#where, !sort.0.is_empty())?;
                for k in &sort.0 {
                    let (name, desc) = k.strip_prefix('-').map_or((k.as_str(), false), |n| (n, true));
                    let c = column(&s.frame, name)?;
                    s.col = s.visible_src().iter().position(|&x| x == c).unwrap_or(0);
                    s.sort(Sort::Toggle(desc));
                }
                let cols = columns_of(&s.frame, columns)?;
                let n = limit.unwrap_or(20).clamp(1, 50);
                let rows: Vec<u32> = s.rows.iter().skip(*from).take(n).copied().collect();
                let (here, all) = (s.rows.len() as u64, self.held[of].total);
                let head = if here < all && r#where.is_empty() { format!("Of {} the first {} are here", plural(all, "row"), util::count(here)) } else { format!("{} match", plural(here, "row")) };
                let head = head + &format!(", these are {} to {}\n", from + usize::from(!rows.is_empty()), from + rows.len());
                Ok((head + &self.table(&s.frame, &cols, &rows), plural(rows.len() as u64, "row")))
            }
            What::Count { of, by, sum, r#where } => {
                let mut s = self.sheet(of, r#where, true)?;
                if by.0.is_empty() {
                    return Err("\"by\" needs at least one column".into());
                }
                let (keys, sums) = (columns_of(&s.frame, by)?, if sum.0.is_empty() { vec![] } else { columns_of(&s.frame, sum)? });
                for c in &mut s.cols {
                    c.pinned = keys.contains(&c.src);
                    c.hidden = !c.pinned && !sums.contains(&c.src);
                }
                let g = ops::group(&s).ok_or("there is nothing to count")?;
                let all: Vec<usize> = (0..g.frame.fields.len()).collect();
                let rows: Vec<u32> = (0..g.frame.len.min(50) as u32).collect();
                let head = format!("{} in {}\n", plural(s.rows.len() as u64, "row"), plural(g.frame.len as u64, "group"));
                Ok((head + &self.table(&g.frame, &all, &rows), plural(g.frame.len as u64, "value")))
            }
            What::Describe { of, columns, r#where } => {
                let mut s = self.sheet(of, r#where, true)?;
                let keep = columns_of(&s.frame, columns)?;
                s.cols.iter_mut().for_each(|c| c.hidden = !keep.contains(&c.src));
                let d = ops::describe(&s);
                let all: Vec<usize> = (0..d.frame.fields.len()).collect();
                let rows: Vec<u32> = (0..d.frame.len as u32).collect();
                Ok((format!("{}\n{}", plural(s.rows.len() as u64, "row"), self.table(&d.frame, &all, &rows)), plural(d.frame.len as u64, "column")))
            }
        }
    }
}

impl Desk for Bench {
    async fn act(&mut self, act: &Act) -> Result<String, String> {
        let at = self.count;
        self.count += 1;
        let mut step = AiAct { what: headline(act), sql: None, state: Outcome::Going, ..Default::default() };
        let name = match &act.what {
            What::Run { sql, name } => {
                step.sql = Some(sql.clone());
                if name.trim().is_empty() || name == SCREEN { format!("result{}", at + 1) } else { name.trim().to_string() }
            }
            _ => String::new(),
        };
        _ = self.tx.send(Msg::AiAct { id: self.id, at, act: step.clone() });
        let res = match &act.what {
            What::Run { sql, .. } => self.run(sql, &name).await.map(|r| {
                (step.bytes, step.job, step.ms) = (Some(r.bytes), Some(r.job), r.ms);
                (r.text, r.short)
            }),
            What::Schema { of } => match (self.lookup)(format!("`{of}` `{of}.INFORMATION_SCHEMA`")).await {
                Some(s) => Ok((s, "free".into())),
                None => Err(format!("nothing new about {of}: it does not exist, or its schema is already above")),
            },
            what => self.look(what),
        };
        (step.out, step.state) = match &res {
            Ok((_, short)) => (short.clone(), Outcome::Good),
            Err(e) => (util::one_line(e, 200), Outcome::Bad),
        };
        _ = self.tx.send(Msg::AiAct { id: self.id, at, act: step });
        res.map(|x| x.0)
    }

    async fn go_on(&mut self) -> bool {
        self.ask("The AI repeats itself without finding anything new. Let it go on?".into(), false).await != Allow::No
    }

    fn notes(&mut self) -> Vec<String> {
        let new = std::mem::take(&mut *self.notes.lock().unwrap());
        new.into_iter()
            .map(|n| {
                self.asked += &format!("\n{}", n.text());
                match n {
                    Note::Said(s) => s,
                    Note::Edit(e) => self.take(e),
                }
            })
            .collect()
    }
}

/// What a step does, for the user.
fn headline(a: &Act) -> String {
    let name = |of: &str| match of {
        SCREEN => "your result".to_string(),
        _ if of.strip_prefix("edit").is_some_and(|n| n.parse::<u32>().is_ok()) => "your query".into(),
        _ => of.to_string(),
    };
    let part = |w: &Map<String, Value>| {
        let all: Vec<_> = w.iter().map(|(k, v)| format!("{k} {}", v.as_str().map_or_else(|| v.to_string(), str::to_string))).collect();
        if all.is_empty() { String::new() } else { format!(" where {}", all.join(", ")) }
    };
    let what = match &a.what {
        What::Run { .. } => "query".to_string(),
        What::Rows { of, r#where, sort, .. } => {
            let by = if sort.0.is_empty() { String::new() } else { format!(" by {}", sort.0.join(", ")) };
            format!("rows of {}{}{by}", name(of), part(r#where))
        }
        What::Count { of, by, r#where, .. } => format!("count {} by {}{}", name(of), by.0.join(", "), part(r#where)),
        What::Describe { of, r#where, .. } => format!("describe {}{}", name(of), part(r#where)),
        What::Schema { of } => format!("schema of {of}"),
    };
    let why = util::one_line(&a.why, 80);
    if why.is_empty() { what } else { format!("{why} · {what}") }
}

/// A value as the model reads it. What the eye misses is made visible, such as
/// the space that makes `Oslo ` another city than `Oslo`.
fn cell(v: &str) -> String {
    let hidden = |c: char| !c.is_ascii() && c.is_whitespace() || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2060}' | '\u{feff}' | '\u{ad}');
    let odd = v.is_empty() || v.trim().len() != v.len() || v.contains(hidden);
    if odd { util::one_line(&format!("{v:?}"), 160) } else { util::one_line(v, 160) }
}

fn plural(n: u64, what: &str) -> String {
    format!("{} {what}{}", util::count(n), if n == 1 { "" } else { "s" })
}

/// `1,204 rows, columns: city STRING, n INT64`
fn size(f: &Frame, total: u64) -> String {
    let cols: Vec<_> = f.fields.iter().take(80).map(|c| format!("{} {}", c.name, c.type_label())).collect();
    let part = if (f.len as u64) < total { format!(" (only the first {} are here)", util::count(f.len as u64)) } else { String::new() };
    format!("{}{part}, columns: {}", plural(total, "row"), cols.join(", "))
}

fn column(f: &Frame, name: &str) -> Result<usize, String> {
    f.fields.iter().position(|x| x.name.eq_ignore_ascii_case(name.trim())).ok_or_else(|| {
        let all: Vec<_> = f.fields.iter().take(60).map(|x| x.name.as_str()).collect();
        format!("there is no column {name}. There are {}", all.join(", "))
    })
}

/// The columns named, or all of them.
fn columns_of(f: &Frame, names: &Names) -> Result<Vec<usize>, String> {
    if names.0.is_empty() { Ok((0..f.fields.len()).collect()) } else { names.0.iter().map(|n| column(f, n)).collect() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::agent::acts;

    fn bench(budget_gb: f64) -> (Bench, std::sync::mpsc::Receiver<Msg>) {
        let (tx, rx) = std::sync::mpsc::channel();
        let mut cfg = Config::default();
        cfg.ai.budget_gb = budget_gb;
        let mut b = Bench::new(1, tx, (Client::new().unwrap(), "p".into(), Default::default()), &cfg, false);
        let f = crate::grid::sheet::tests::sample().frame;
        assert!(b.show(f, 4).contains("4 rows, columns: city STRING, n INT64, amt NUMERIC"));
        (b, rx)
    }

    fn look(b: &Bench, json: &str) -> Result<String, String> {
        let a = acts(&format!("```bqx\n{json}\n```")).unwrap().unwrap();
        b.look(&a[0].what).map(|x| x.0)
    }

    #[test]
    fn looks_at_a_result_without_a_query() {
        let (b, _rx) = bench(1.0);
        assert_eq!(look(&b, r#"{"do":"rows","of":"screen","where":{"city":"=Oslo"},"sort":["-n"],"columns":["N","amt"]}"#).unwrap(), "2 rows match, these are 1 to 2\nn | amt\n5 | 2\n3 | 10.5");
        assert_eq!(look(&b, r#"{"do":"rows","of":"screen","where":{"n":[">1","<4"]},"sort":"n","from":1}"#).unwrap(), "2 rows match, these are 2 to 2\ncity | n | amt\nOslo | 3 | 10.5");
        assert!(look(&b, r#"{"do":"rows","of":"screen","where":{"city":null}}"#).unwrap().contains("NULL | 2 | 100"));
        let c = look(&b, r#"{"do":"count","of":"screen","by":"city","sum":"amt"}"#).unwrap();
        assert!(c.starts_with("4 rows in 3 groups\ncity | count | sum_amt | avg_amt\nOslo | 2 | 12.5 | 6.25"), "{c}");
        assert!(look(&b, r#"{"do":"count","of":"screen","by":["city","n"]}"#).unwrap().contains("city | n | count"));
        let d = look(&b, r#"{"do":"describe","of":"screen","columns":["city"]}"#).unwrap();
        assert!(d.contains("city | STRING | 1") && !d.contains("amt"), "{d}");
        // What cannot be done says how it can.
        for (q, e) in [
            (r#"{"do":"rows","of":"b"}"#, "There are \"screen\""),
            (r#"{"do":"rows","of":"screen","columns":["town"]}"#, "There are city, n, amt"),
            (r#"{"do":"rows","of":"screen","where":{"city":"~("}}"#, "the pattern for city"),
            (r#"{"do":"count","of":"screen","by":[]}"#, "at least one column"),
        ] {
            assert!(look(&b, q).unwrap_err().contains(e), "{q}: {:?}", look(&b, q));
        }
    }

    #[test]
    fn hidden_characters_can_be_seen() {
        for (v, want) in [("Oslo", "Oslo"), ("Oslo ", "\"Oslo \""), ("", "\"\""), ("New York", "New York"), ("New\u{a0}York", "\"New\\u{a0}York\""), ("a\u{200b}", "\"a\\u{200b}\""), ("Zürich", "Zürich")] {
            assert_eq!(cell(v), want);
        }
    }

    #[test]
    fn steps_say_what_they_do() {
        let a = acts("```bqx\n{\"do\":\"rows\",\"why\":\"The dearest\",\"of\":\"screen\",\"where\":{\"city\":\"=Oslo\",\"n\":3},\"sort\":\"-n\"}\n```").unwrap().unwrap();
        assert_eq!(headline(&a[0]), "The dearest · rows of your result where city =Oslo, n 3 by -n");
    }

    #[test]
    fn half_a_result_is_not_counted() {
        let (mut b, _rx) = bench(1.0);
        b.show(crate::grid::sheet::tests::sample().frame, 1_000_000);
        for q in [r#"{"do":"count","of":"screen","by":"city"}"#, r#"{"do":"describe","of":"screen"}"#, r#"{"do":"rows","of":"screen","sort":"n"}"#, r#"{"do":"rows","of":"screen","where":{"n":">1"}}"#] {
            assert!(look(&b, q).unwrap_err().contains("only 4 of 1,000,000 rows"), "{q}");
        }
        assert!(look(&b, r#"{"do":"rows","of":"screen"}"#).is_ok());
    }

    #[test]
    fn asks_before_it_costs_more_than_agreed() {
        let d = |bytes| DryRun { bytes, precise: true, statement: "SELECT".into(), ..Default::default() };
        let (mut b, _rx) = bench(1.0);
        assert!(b.too_much(&d(0)).is_none() && b.too_much(&d(1 << 30)).is_none());
        assert!(b.too_much(&d((1 << 30) + 1)).unwrap().0.contains("over the budget"));
        b.billed = (1 << 30) - 1;
        assert!(b.too_much(&d(1)).unwrap().1, "the smallest query is billed as 10 MB");
        b.lifted = true;
        assert!(b.too_much(&d(1 << 30)).is_none());
        // Lifting the budget is no leave for a query as dear as this, nor for one without a price.
        assert!(!b.too_much(&d(1 << 40)).unwrap().1);
        assert!(b.too_much(&DryRun { unknown: true, ..d(0) }).unwrap().0.contains("cannot say"));
        let (b, _rx) = bench(0.0);
        assert!(b.too_much(&d(0)).is_none() && b.too_much(&d(1)).is_some());
    }

    #[test]
    fn wide_results_leave_room() {
        let (mut b, _rx) = bench(1.0);
        b.room = 40;
        let t = look(&b, r#"{"do":"rows","of":"screen"}"#).unwrap();
        assert!(t.contains("more rows left out"), "{t}");
    }

    #[tokio::test]
    async fn only_reads() {
        let (mut b, rx) = bench(1.0);
        let a = acts("```bqx\n{\"do\":\"run\",\"sql\":\"delete from d.t where true\",\"as\":\"a\"}\n```").unwrap().unwrap();
        assert!(b.act(&a[0]).await.unwrap_err().contains("only SELECT"));
        let last = rx.try_iter().last().unwrap();
        assert!(matches!(last, Msg::AiAct { at: 0, act: AiAct { state: Outcome::Bad, sql: Some(_), .. }, .. }));
    }

    /// Tables that do not exist, and the made-up rows that stand in for them.
    /// Each hides something its schema does not say.
    const TABLES: &[(&str, &str)] = &[
        // Oslo's customer has moved twice, and each address is a row.
        ("`shop.orders`", "(select * from unnest([struct(1 as id, 'C001' as customer, 100 as amount, '03/02/2025' as day), (2, 'C001', 50, '28/01/2025'), (3, 'C002', 120, '11/02/2025'), (4, 'C003', 30, '02/02/2025')]))"),
        ("`shop.addresses`", "(select * from unnest([struct('C001' as customer, 'Oslo' as city, timestamp '2023-01-01' as valid_from), ('C001', 'Oslo', timestamp '2024-01-01'), ('C001', 'Oslo', timestamp '2024-06-01'), ('C002', 'Rome', timestamp '2023-01-01'), ('C003', 'Bern', timestamp '2023-01-01')]))"),
        // The same customers, written another way.
        ("`crm.accounts`", "(select * from unnest([struct('c-001' as code, 'Norway' as country), ('c-002', 'Italy'), ('c-003', 'Switzerland')]))"),
    ];
    const SCHEMAS: &str = "-- `shop.orders` (id INT64, customer STRING, amount INT64, day STRING)
-- `shop.addresses` (customer STRING, city STRING, valid_from TIMESTAMP)
-- `crm.accounts` (code STRING, country STRING)
";
    /// What the first row of a right answer contains.
    const TRAPS: &[(&str, &[&str])] = &[
        ("Revenue for each city, the highest first.", &["Oslo", "150"]),
        ("Which month had the most orders? One row with the month as YYYY-MM and the number of orders.", &["2025-02", "3"]),
        ("Revenue for each country, using the accounts of the crm, the highest first.", &["Norway", "150"]),
    ];

    /// The user leaves out an order while the AI works on the first question,
    /// and what the first row is then. Nothing but their query says so.
    const EDITED: (&str, &[&str]) = ("select id, customer, amount from `shop.orders` where id != 2", &["Rome", "120"]);

    /// What someone who had fallen into the traps would have noted.
    const NOTES: &str = "## `shop.orders`
- `day` is text in the format DD/MM/YYYY.
## `shop.addresses`
- A customer has one row for each move. The one with the latest `valid_from` is the current address.
## `crm.accounts`
- `code` is the `customer` of `shop.orders` written another way: 'c-001' is 'C001'.
";

    fn real(sql: &str) -> String {
        TABLES.iter().fold(sql.to_string(), |s, (t, rows)| s.replace(t, rows).replace(&t.replace('`', ""), rows))
    }

    /// Runs the queries on the rows instead of the tables.
    struct Swap(Bench);

    impl Desk for Swap {
        async fn act(&mut self, a: &Act) -> Result<String, String> {
            let mut a = a.clone();
            if let What::Run { sql, .. } = &mut a.what {
                *sql = real(sql);
            }
            self.0.act(&a).await
        }
        async fn go_on(&mut self) -> bool {
            false
        }
        fn notes(&mut self) -> Vec<String> {
            self.0.notes()
        }
    }

    /// `BQX_PROJECT=.. MODELS=claude/sonnet,ollama/qwen3:8b cargo test --release agent_check -- --ignored --nocapture`
    /// Free in BigQuery. Each model answers with a look at the data and without.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "asks real models"]
    async fn agent_check() {
        let project = std::env::var("BQX_PROJECT").expect("BQX_PROJECT");
        let models = std::env::var("MODELS").expect("MODELS");
        let bq = Client::new().unwrap();
        for m in models.split(',') {
            let (provider, model) = m.split_once('/').expect("provider/model");
            let edited = [(0, (TRAPS[0].0, EDITED.1), "edited")];
            let runs = TRAPS.iter().enumerate().flat_map(|(i, t)| [(i, *t, "looks"), (i, *t, "blind"), (i, *t, "noted")]).chain(edited).map(|(i, (ask, want), how)| {
                let (bq, project) = (bq.clone(), project.clone());
                async move {
                    let ai = crate::ai::Ai::configured("http://localhost:11434", provider, "", "medium");
                    let (tx, rx) = std::sync::mpsc::channel();
                    let known = crate::knowledge::block(&crate::knowledge::Picked { text: if how == "noted" { NOTES.into() } else { String::new() }, ..Default::default() });
                    let prompt = format!("{known}Tables:\n{SCHEMAS}\nRequest: {ask}");
                    let check = |s: String| -> BoxFuture<'static, anyhow::Result<u64>> {
                        let (bq, project) = (bq.clone(), project.clone());
                        Box::pin(async move { bq.dry_run(&project, &real(&s), &RunOpts::default()).await.map(|d| d.bytes) })
                    };
                    let since = std::time::Instant::now();
                    let res = if matches!(how, "looks" | "edited") {
                        let mut b = Swap(Bench::new(1, tx, (bq.clone(), project.clone(), RunOpts::default()), &Config::default(), ai.is_local()));
                        if how == "edited" {
                            b.0.notes.lock().unwrap().push(Note::Edit(Edit { why: "Orders".into(), sql: EDITED.0.into(), rows: None, job: None, ms: 0 }));
                        }
                        crate::ai::agent::agent_turn(&ai, model, &[], &prompt, ask, true, &[], &mut b, check, |_, _| {}, |_| {}, |_| {}).await
                    } else {
                        crate::ai::chat_turn(&ai, model, &[], &prompt, ask, true, &[], check, |_| Box::pin(async { None }), |_, _| {}, |_| {}, |_| {}).await
                    };
                    let mut out = format!("{m} {how} question {}: ", i + 1);
                    let (mut good, mut facts) = (false, vec![]);
                    match res {
                        Ok(r) => {
                            facts = r.facts;
                            let first = match &r.sql {
                                Some(s) => match bq.start_wait(&project, &real(s), &RunOpts { max_bytes: Some(LEAST), ..Default::default() }, 10).await {
                                    Ok((_, p)) if p.frame.len > 0 => (0..p.frame.fields.len()).map(|c| p.frame.text(c, 0)).collect::<Vec<_>>().join(" | "),
                                    Ok(_) => "no rows".into(),
                                    Err(e) => format!("error: {e}"),
                                },
                                None => "no SQL".into(),
                            };
                            good = want.iter().all(|w| first.split(" | ").any(|c| c.trim_end_matches(".0") == *w));
                            out += &format!("{} [{first}] {}", if good { "RIGHT" } else { "wrong" }, util::one_line(&r.reply, 160));
                        }
                        Err(e) => out += &format!("failed: {e}"),
                    }
                    println!("{out}\n    {} · {}", util::duration(since.elapsed().as_millis() as i64), ai.spent().label());
                    let mut acts = BTreeMap::new();
                    rx.try_iter().for_each(|m| if let Msg::AiAct { at, act, .. } = m { acts.insert(at, act); });
                    acts.values().for_each(|a| println!("    - {} → {}", a.what, a.out));
                    facts.iter().for_each(|f| println!("    note on {}: {}{}", f.about, f.note, if f.instead.is_empty() { String::new() } else { format!(" (instead of {})", f.instead) }));
                    (how, good)
                }
            });
            // A model on this machine answers one question at a time.
            let at_once = if provider == "ollama" { 1 } else { 6 };
            let all: Vec<(&str, bool)> = futures::StreamExt::collect(futures::StreamExt::buffer_unordered(futures::stream::iter(runs), at_once)).await;
            let right = |l| all.iter().filter(|x| **x == (l, true)).count();
            println!("== {m}: {} of {} right with a look at the data, {} without, {} without but with notes; {} of 1 with a query the user changed\n", right("looks"), TRAPS.len(), right("blind"), right("noted"), right("edited"));
        }
    }
}

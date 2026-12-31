//! What is known about tables and business terms: one small Markdown file for
//! each, in the Open Knowledge Format (OKF 0.3). A question gets the few that
//! fit it, so a thousand notes cost no more than ten. Files of other tools are
//! read as they are, and what bqx does not know in them is kept.
use crate::bq::types::{Field, TableInfo, TableRef};
use crate::util;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use yaml_rust2::{Yaml, YamlLoader};

/// Characters of notes that go with one question: about 1,500 tokens.
pub const ROOM: usize = 6_000;
/// Of these, what one note may take.
const EACH: usize = 2_000;
/// Files that are read, and how much of each.
const MOST: usize = 5_000;
const LARGEST: u64 = 200_000;
/// Terms that go with one question.
const TERMS: usize = 4;
/// The columns a note was written about, to see when one is gone.
const COLUMNS: &str = "x-bqx-columns";
/// The project whose term a note explains. A table says it with its address.
const PROJECT: &str = "x-bqx-project";

/// Something worth keeping, as the AI proposes it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Fact {
    /// `dataset.table`, or a term such as `revenue`.
    pub about: String,
    pub note: String,
    /// The text of an older note that this one corrects.
    pub instead: String,
}

/// How the AI is told that it may propose notes.
pub const TEACH: &str = "

NOTES. bqx keeps short notes about tables and business terms and gives you those that fit a question. Did this conversation teach you a lasting fact that neither the schema nor the notes say: what a value means, an odd format, how two tables join, how the user defines a term? Then end the final answer with a ```note block, one JSON object for each fact, at most two:
```note
{\"about\":\"dataset.table\",\"note\":\"`day` is text in the format DD/MM/YYYY.\"}
{\"about\":\"revenue\",\"note\":\"Sum of `amount` in `shop.orders`, without refunds.\"}
```
To correct a note, add its old text as \"instead\". One sentence for each fact. No personal data, no counts or totals, nothing that only this question needs. Most answers teach nothing lasting: then leave the block out.";

/// Takes the proposed notes out of a reply.
pub fn take_facts(reply: &str) -> (String, Vec<Fact>) {
    let (mut text, mut facts, mut rest) = (String::new(), vec![], reply);
    while let Some((before, after)) = rest.split_once("```note") {
        let after = after.strip_prefix('s').unwrap_or(after);
        let (body, tail) = after.split_once("```").unwrap_or((after, ""));
        text += before;
        rest = tail;
        for line in serde_json::Deserializer::from_str(body).into_iter::<serde_json::Value>() {
            // A line that cannot be read costs a note, never the answer.
            let Ok(v) = line else { break };
            let all = if let serde_json::Value::Array(a) = v { a } else { vec![v] };
            facts.extend(all.into_iter().filter_map(|v| serde_json::from_value::<Fact>(v).ok()));
        }
    }
    text += rest;
    facts.iter_mut().for_each(|f| {
        f.note = tidy(&f.note);
        f.instead = tidy(&f.instead);
        f.about = f.about.trim().trim_matches('`').trim().to_string();
    });
    facts.retain(|f| !f.note.is_empty() && f.note.len() <= 600 && !f.about.is_empty() && f.about.len() <= 200);
    facts.truncate(3);
    (if facts.is_empty() && text.is_empty() { reply.into() } else { text.trim().to_string() }, facts)
}

/// One line without the sign of a list.
fn tidy(s: &str) -> String {
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    s.strip_prefix("- ").or(s.strip_prefix("* ")).unwrap_or(&s).to_string()
}

/// What a note is about.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Topic {
    Table(TableRef),
    /// Holds in every project. Up to 0.42 all terms did.
    Term(String),
    Metric { project: String, name: String },
}

impl Topic {
    /// `known` are the tables in question. A table that is not among them was
    /// made up, and there is no topic. A term belongs to the project `home`.
    pub fn read(about: &str, project: &str, known: &[TableRef], home: &str) -> Option<Self> {
        let about = about.trim().trim_matches('`');
        let dotted = |t: &TableRef| [t.full(), format!("{}.{}", t.dataset, t.table)].iter().any(|n| n.eq_ignore_ascii_case(about));
        let mine = |t: &&TableRef| dotted(t) && t.project == project;
        if let Some(t) = known.iter().find(mine).or_else(|| known.iter().find(|t| dotted(t) || t.table.eq_ignore_ascii_case(about))) {
            return Some(Self::Table(t.clone()));
        }
        let term = !about.is_empty() && !(about.contains('.') && !about.contains(char::is_whitespace));
        term.then(|| Self::Metric { project: home.into(), name: about.into() })
    }

    pub fn name(&self) -> String {
        match self {
            Self::Table(t) => format!("{}.{}", t.dataset, t.table),
            Self::Term(s) | Self::Metric { name: s, .. } => s.clone(),
        }
    }
}

/// One file.
#[derive(Clone, Debug, Default)]
pub struct Note {
    /// The path below the folder, with `/` and without `.md`.
    pub id: String,
    pub path: PathBuf,
    pub kind: String,
    pub title: String,
    pub description: String,
    pub resource: String,
    pub tags: Vec<String>,
    pub body: String,
    status: String,
    superseded_by: String,
    stale_after: String,
    columns: Vec<String>,
    /// The project it is about; none if it holds everywhere.
    pub project: String,
}

fn text_of(y: &Yaml) -> String {
    match y {
        Yaml::String(s) | Yaml::Real(s) => s.trim().to_string(),
        Yaml::Integer(n) => n.to_string(),
        Yaml::Boolean(b) => b.to_string(),
        _ => String::new(),
    }
}

fn list_of(y: &Yaml) -> Vec<String> {
    let all = y.as_vec().map_or_else(|| vec![text_of(y)], |v| v.iter().map(text_of).collect());
    all.into_iter().filter(|s| !s.is_empty()).collect()
}

/// The lines between the two `---`, and everything after them.
fn split(text: &str) -> Option<(&str, &str)> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let first = text.split_inclusive('\n').next().filter(|l| l.trim_end() == "---")?.len();
    let mut at = first;
    for l in text[first..].split_inclusive('\n') {
        if l.trim_end() == "---" {
            return Some((&text[first..at], &text[at + l.len()..]));
        }
        at += l.len();
    }
    None
}

impl Note {
    /// Nothing for a file that is not a note, such as a README.
    fn read(id: String, path: PathBuf, text: &str) -> Option<Self> {
        let (front, body) = split(text)?;
        let docs = YamlLoader::load_from_str(front).ok()?;
        let y = docs.first()?;
        let get = |k: &str| text_of(&y[k]);
        let kind = Some(get("type")).filter(|k| !k.is_empty())?;
        let title = Some(get("title")).filter(|t| !t.is_empty()).unwrap_or_else(|| id.rsplit('/').next().unwrap_or(&id).replace(['-', '_'], " "));
        Some(Self {
            path,
            kind,
            title,
            description: get("description"),
            resource: get("resource"),
            tags: list_of(&y["tags"]),
            body: body.trim().to_string(),
            status: get("status"),
            superseded_by: get("superseded_by"),
            stale_after: get("stale_after"),
            columns: list_of(&y[COLUMNS]),
            project: get(PROJECT),
            id,
        })
    }

    /// The table or, without a name in the last place, the dataset it describes.
    fn of(&self) -> Option<TableRef> {
        resource_table(&self.resource)
    }

    pub fn is_table(&self) -> bool {
        self.of().map_or_else(|| format!("/{}", self.id).contains("/tables/"), |t| !t.table.is_empty())
    }

    fn describes(&self, t: &TableRef) -> bool {
        match self.of() {
            Some(o) => (&o.project, &o.dataset) == (&t.project, &t.dataset) && !o.table.is_empty() && stem(&o.table) == stem(&t.table),
            // A file without an address says it with its place.
            None => {
                let (mut mine, mut id) = (vec![safe(stem(&t.table)), safe(&t.dataset)].into_iter(), self.id.rsplit('/'));
                (self.project.is_empty() || self.project == t.project) && self.id.contains("tables/") && mine.all(|m| id.next().is_some_and(|x| x.eq_ignore_ascii_case(&m)))
            }
        }
    }

    fn current(&self) -> bool {
        matches!(self.status.as_str(), "" | "stable" | "draft")
    }

    /// What may be wrong with it by now.
    fn doubts(&self, schema: Option<&TableInfo>) -> Option<String> {
        if let Some(i) = schema.filter(|i| !i.fields.is_empty()) {
            let have = columns(&i.fields);
            let gone: Vec<_> = self.columns.iter().filter(|c| !have.contains(&c.to_lowercase())).map(|c| format!("`{c}`")).collect();
            if !gone.is_empty() {
                return Some(format!("mentions {}, which the table no longer has", gone.join(", ")));
            }
        }
        if self.stale_after.is_empty() {
            return None;
        }
        let day = |s: &str| chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()?.and_hms_opt(0, 0, 0).map(|d| d.and_utc());
        let due = chrono::DateTime::parse_from_rfc3339(&self.stale_after).ok().map(|d| d.to_utc()).or_else(|| day(&self.stale_after));
        due.is_none_or(|d| d <= chrono::Utc::now()).then(|| "is due for a check".into())
    }

    /// One line for a list.
    pub fn line(&self) -> String {
        let first = || self.body.lines().map(tidy).find(|l| !l.is_empty() && !l.starts_with(['#', '|']) && !l.starts_with("```")).unwrap_or_default();
        util::one_line(&if self.description.is_empty() { first() } else { self.description.clone() }, 120)
    }

    /// The note for a model, in at most `room` characters.
    fn text(&self, room: usize) -> String {
        let mut out = String::new();
        if !self.description.is_empty() {
            out += &format!("{}\n", util::one_line(&self.description, 400));
        }
        // bqx sends the real columns anyway. Descriptions of them come last,
        // where they are the first to be cut off.
        let (mut main, mut late, mut to_late) = (String::new(), String::new(), false);
        let mut code = false;
        for l in self.body.lines() {
            code ^= l.trim_start().starts_with("```");
            if !code && let Some(h) = l.strip_prefix("# ") {
                to_late = matches!(h.trim().to_lowercase().as_str(), "schema" | "citations");
            }
            // Sources are for people.
            if l.starts_with("[^") {
                continue;
            }
            let l = if code { l.to_string() } else { plain(l) };
            _ = writeln!(if to_late { &mut late } else { &mut main }, "{}", l.trim_end());
        }
        out += main.trim();
        if !late.trim().is_empty() {
            out += &format!("\n{}", late.trim());
        }
        let out = out.trim();
        if out.len() <= room {
            return out.into();
        }
        let cut = &out[..out.floor_char_boundary(room.saturating_sub(16))];
        format!("{}\n…(cut off)", cut.rsplit_once('\n').map_or(cut, |x| x.0).trim_end())
    }

    /// The files it points to, as ids.
    fn links(&self) -> Vec<String> {
        let mut out = vec![];
        for part in self.body.split("](").skip(1) {
            let to = part.split([')', '#', ' ']).next().unwrap_or("");
            if !to.contains("://") && to.ends_with(".md") {
                out.extend(resolve(&self.id, to));
            }
        }
        out
    }
}

/// `to` as seen from the note `from`. Nothing outside of the folder.
fn resolve(from: &str, to: &str) -> Option<String> {
    let to = to.trim_end_matches(".md").replace("%20", " ");
    let mut at: Vec<&str> = if to.starts_with('/') { vec![] } else { from.split('/').collect() };
    at.pop();
    for p in to.split('/') {
        match p {
            "" | "." => {}
            ".." => _ = at.pop()?,
            p => at.push(p),
        }
    }
    Some(at.join("/"))
}

/// A line without the marks of footnotes, and with links as their text.
fn plain(l: &str) -> String {
    let (mut out, mut rest) = (String::new(), l);
    while let Some(i) = rest.find('[') {
        out += &rest[..i];
        let tail = &rest[i + 1..];
        let Some((inside, after)) = tail.split_once(']') else {
            out += &rest[i..];
            return out;
        };
        rest = after;
        if inside.starts_with('^') {
            continue;
        }
        match after.strip_prefix('(').and_then(|a| a.split_once(')')) {
            Some((_, after)) => {
                out += inside;
                rest = after;
            }
            None => out += &format!("[{inside}]"),
        }
    }
    out + rest
}

/// Daily tables are one table: `events_20260101` and `events_*` are `events_`.
fn stem(t: &str) -> &str {
    let t = t.trim_end_matches('*');
    let cut = t.len().saturating_sub(8);
    let dated = cut > 0 && t.is_char_boundary(cut) && t[cut..].bytes().all(|b| b.is_ascii_digit()) && t[..cut].ends_with('_');
    if dated { &t[..cut] } else { t }
}

fn columns(fields: &[Field]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut todo: Vec<&Field> = fields.iter().collect();
    while let Some(f) = todo.pop() {
        out.insert(f.name.to_lowercase());
        todo.extend(&f.fields);
    }
    out
}

/// Every `quoted` name in a text.
fn quoted(s: &str) -> impl Iterator<Item = &str> {
    s.split('`').skip(1).step_by(2).filter(|x| !x.is_empty() && !x.contains('\n'))
}

/// The table an address is about: a link to the console, an address of the API,
/// or `project.dataset.table`. A dataset leaves the table empty.
fn resource_table(r: &str) -> Option<TableRef> {
    let clean = |s: &str| s.replace("%2A", "*").replace("%24", "$").replace("%20", " ");
    if let Some((_, tail)) = r.split_once("projects/") {
        let v: Vec<&str> = tail.split(['/', '?']).collect();
        return match v.as_slice() {
            [p, "datasets", d, "tables", t, ..] => Some(TableRef::new(p, d, &clean(t))),
            [p, "datasets", d, ..] => Some(TableRef::new(p, d, "")),
            _ => None,
        };
    }
    if r.contains("cloud.google.com/bigquery") {
        let q: HashMap<&str, &str> = r.split_once('?')?.1.split(['&', '#']).filter_map(|kv| kv.split_once('=')).collect();
        let t = q.get("t").map_or(String::new(), |t| clean(t));
        return Some(TableRef::new(q.get("p").or(q.get("project"))?, q.get("d")?, &t));
    }
    let (scheme, path) = r.split_once("://").unwrap_or(("", r));
    if !matches!(scheme, "" | "bigquery" | "bq") {
        return None;
    }
    match path.trim_matches('/').split(['.', '/', ':']).collect::<Vec<_>>().as_slice() {
        [p, d, t] => Some(TableRef::new(p, d, t)),
        [p, d] if !scheme.is_empty() => Some(TableRef::new(p, d, "")),
        _ => None,
    }
}

/// Part of a path that every system takes.
fn safe(s: &str) -> String {
    let s: String = s.trim().chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '-' }).collect();
    let s = s.trim_matches('-');
    match s.to_lowercase().as_str() {
        "" => "unnamed".into(),
        // The format gives these two another meaning.
        "index" | "log" => format!("{s}-note"),
        _ => s.chars().take(100).collect(),
    }
}

fn slug(s: &str) -> String {
    let s: String = s.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    safe(&s.split('-').filter(|w| !w.is_empty()).collect::<Vec<_>>().join("-"))
}

/// Words that say something, without the plural.
fn words(s: &str) -> BTreeSet<String> {
    const EMPTY: &[&str] = &["the", "and", "for", "per", "with", "from", "all", "how", "many", "much", "what", "which", "show", "get", "last", "total", "number", "count", "day", "week", "month", "year", "daily", "weekly", "monthly", "table", "metric", "query"];
    let one = |w: &str| if w.len() > 3 && !w.ends_with("ss") { w.trim_end_matches('s').to_string() } else { w.to_string() };
    s.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|w| w.len() > 1).map(one).filter(|w| !EMPTY.contains(&w.as_str())).collect()
}

/// The notes that go with a question.
#[derive(Clone, Debug, Default)]
pub struct Picked {
    pub text: String,
    pub names: Vec<String>,
    /// What the user should know about them.
    pub doubts: Vec<String>,
}

/// Everything in the folder.
#[derive(Clone, Debug, Default)]
pub struct Bundle {
    pub dir: PathBuf,
    pub notes: Vec<Note>,
}

impl Bundle {
    /// `projects` are those the user has: a folder with such a name holds the
    /// notes of that project.
    pub fn load(dir: &Path, projects: &[String]) -> Self {
        let mut notes = vec![];
        let Ok(root) = dir.canonicalize() else { return Self { dir: dir.into(), notes } };
        let mut todo = vec![(dir.to_path_buf(), String::new(), 0)];
        while let Some((at, id, deep)) = todo.pop() {
            let Ok(rd) = std::fs::read_dir(&at) else { continue };
            for e in rd.flatten() {
                let (path, name) = (e.path(), e.file_name().to_string_lossy().into_owned());
                if name.starts_with('.') || notes.len() >= MOST {
                    continue;
                }
                let link = e.file_type().is_ok_and(|t| t.is_symlink());
                if link && !path.canonicalize().is_ok_and(|p| p.starts_with(&root)) {
                    continue;
                }
                let id = if id.is_empty() { name.clone() } else { format!("{id}/{name}") };
                if path.is_dir() {
                    // A link back to a folder above would never end.
                    if !link && deep < 12 {
                        todo.push((path, id, deep + 1));
                    }
                    continue;
                }
                let Some(id) = id.strip_suffix(".md") else { continue };
                let small = e.path().metadata().is_ok_and(|m| m.len() <= LARGEST);
                if matches!(name.as_str(), "index.md" | "log.md") || !small {
                    continue;
                }
                notes.extend(std::fs::read_to_string(&path).ok().and_then(|t| Note::read(id.into(), path, &t)));
            }
        }
        notes.sort_by(|a, b| a.id.cmp(&b.id));
        for n in &mut notes {
            if let Some(t) = n.of().filter(|_| n.project.is_empty()) {
                n.project = t.project;
            }
        }
        let known: HashMap<String, String> = projects.iter().chain(notes.iter().map(|n| &n.project)).filter(|p| !p.is_empty()).map(|p| (safe(p), p.clone())).collect();
        for n in notes.iter_mut().filter(|n| n.project.is_empty()) {
            n.project = n.id.split_once('/').and_then(|(first, _)| known.get(first).cloned()).unwrap_or_default();
        }
        Self { dir: dir.into(), notes }
    }

    fn by_id(&self, id: &str) -> Option<&Note> {
        self.notes.iter().find(|n| n.id == id)
    }

    /// The note itself, or the one that has replaced it.
    fn valid<'a>(&'a self, mut n: &'a Note) -> Option<&'a Note> {
        for _ in 0..4 {
            if n.current() {
                return Some(n);
            }
            n = self.by_id(&resolve(&n.id, &n.superseded_by)?)?;
        }
        None
    }

    /// The notes on a table, `t`, `d.t` or `p.d.t`, else those on a term.
    pub fn find(&self, about: &str) -> Vec<&Note> {
        let key = about.trim().trim_matches('`').replace(':', ".").to_lowercase();
        let named = |n: &Note| match n.of() {
            Some(t) => [t.full(), format!("{}.{}", t.dataset, t.table), t.table].iter().any(|x| x.to_lowercase() == key),
            None => format!(".{}", n.id.replace('/', ".")).to_lowercase().ends_with(&format!(".{key}")),
        };
        let mut out: Vec<&Note> = vec![];
        for n in self.notes.iter().filter(|n| n.is_table() && named(n)).filter_map(|n| self.valid(n)) {
            if !out.iter().any(|o| o.id == n.id) {
                out.push(n);
            }
        }
        if out.is_empty() { self.terms(about, &[]) } else { out }
    }

    pub fn of_table(&self, t: &TableRef) -> Option<&Note> {
        self.notes.iter().filter(|n| n.describes(t)).find_map(|n| self.valid(n))
    }

    /// Notes on terms that are mentioned in a text, the best first. Only those
    /// of the projects in `scope` and those that hold everywhere; what an
    /// earlier project says about a term replaces what a later one does.
    fn terms(&self, asked: &str, scope: &[&str]) -> Vec<&Note> {
        let near = |n: &Note| if n.project.is_empty() { Some(scope.len()) } else { scope.iter().position(|p| *p == n.project).or(scope.is_empty().then_some(0)) };
        let asked = words(asked);
        let score = |n: &Note| {
            let title = words(&n.title);
            let hit = title.intersection(&asked).count() as f32 / title.len().max(1) as f32;
            let tags = n.tags.iter().filter(|t| { let t = words(t); !t.is_empty() && t.is_subset(&asked) }).count() as f32;
            if hit >= 0.5 || tags > 0.0 { hit + tags.min(3.0) / 4.0 } else { 0.0 }
        };
        let of_term = |n: &&Note| !n.is_table() && n.of().is_none_or(|t| !t.dataset.is_empty() && !n.kind.contains("Dataset"));
        let mut all: Vec<_> = self.notes.iter().filter(of_term).filter_map(|n| Some((score(n), near(n)?, n))).filter(|x| x.0 > 0.0).collect();
        all.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| (a.1, &a.2.id).cmp(&(b.1, &b.2.id))));
        if !scope.is_empty() {
            let mut best: HashMap<BTreeSet<String>, usize> = HashMap::new();
            all.iter().for_each(|x| { best.entry(words(&x.2.title)).and_modify(|b| *b = x.1.min(*b)).or_insert(x.1); });
            all.retain(|x| best[&words(&x.2.title)] == x.1);
        }
        let mut out: Vec<&Note> = vec![];
        for n in all.into_iter().filter_map(|x| self.valid(x.2)) {
            if out.len() < TERMS && !out.iter().any(|o| o.id == n.id) {
                out.push(n);
            }
        }
        out
    }

    /// Tables that the terms in a question are about: `revenue` may live in a
    /// table that no word of the question names.
    fn hints(&self, asked: &str, project: &str, scope: &[&str]) -> Vec<TableRef> {
        let mut out: Vec<TableRef> = vec![];
        for n in self.terms(asked, scope) {
            let project = if n.project.is_empty() { project } else { &n.project };
            let linked = n.links().into_iter().filter_map(|l| self.by_id(&l)?.of());
            let named = quoted(&n.body).filter(|q| q.contains('.') && !q.contains(char::is_whitespace)).filter_map(|q| crate::sql::scope::parse_path(q, project));
            for t in linked.chain(named).filter(|t| !t.table.is_empty()) {
                if !out.contains(&t) {
                    out.push(t);
                }
            }
        }
        out.truncate(3);
        out
    }

    /// Puts these tables first, before those that only look alike.
    pub fn hint(&self, asked: &str, project: &str, tables: &mut Vec<TableRef>, ranked: &mut Vec<(u32, TableRef)>) {
        let near: Vec<TableRef> = tables.iter().chain(ranked.iter().map(|x| &x.1)).cloned().collect();
        for t in self.hints(asked, project, &scope(&near, tables.len(), project)) {
            if !tables.contains(&t) {
                tables.push(t);
            }
        }
        ranked.retain(|x| !tables.contains(&x.1));
    }

    /// The notes for a question about these tables, of which the first `sure`
    /// are certain and the others a guess.
    pub fn pick(&self, tables: &[TableRef], sure: usize, asked: &str, project: &str, infos: &HashMap<TableRef, Arc<TableInfo>>, room: usize) -> Picked {
        let (first, rest) = tables.split_at(sure.min(tables.len()));
        let of = |ts: &'_ [TableRef]| ts.iter().filter_map(|t| Some((self.of_table(t)?, infos.get(t).cloned()))).collect::<Vec<_>>();
        let mut list = of(first);
        list.extend(self.terms(asked, &scope(tables, first.len(), project)).into_iter().map(|n| (n, None)));
        list.extend(of(rest));
        // What is said about a whole dataset holds for its tables.
        let whole = |n: &&Note| n.current() && n.of().is_some_and(|o| o.table.is_empty() && first.iter().any(|t| (&t.project, &t.dataset) == (&o.project, &o.dataset)));
        list.extend(self.notes.iter().filter(whole).map(|n| (n, None)));
        let mut out = Picked::default();
        let mut seen = BTreeSet::new();
        for (n, info) in list {
            let left = room.saturating_sub(out.text.len());
            if left < 200 {
                break;
            }
            if !seen.insert(&n.id) {
                continue;
            }
            let (text, doubt) = n.entry(info.as_deref(), left.min(EACH));
            if text.is_empty() {
                continue;
            }
            out.text += &text;
            out.names.push(n.title.clone());
            out.doubts.extend(doubt);
        }
        out
    }

    /// The note of one table, for when the AI comes across it later.
    pub fn about(&self, t: &TableRef, info: &TableInfo) -> String {
        self.of_table(t).map_or(String::new(), |n| n.entry(Some(info), EACH).0)
    }

    /// Whether a fact is new, and in which file it would go.
    pub fn place(&self, topic: &Topic, f: &Fact) -> Option<String> {
        let id = self.home(topic, f);
        let everywhere = self.term(&topic.name(), "").filter(|_| !matches!(topic, Topic::Table(_)));
        let same = |n: &Note| n.body.lines().any(|l| tidy(l).eq_ignore_ascii_case(&f.note));
        (!self.by_id(&id).into_iter().chain(everywhere).any(same)).then(|| format!("{id}.md"))
    }

    /// The note on a term in a project, or in none.
    fn term(&self, name: &str, project: &str) -> Option<&Note> {
        let w = words(name);
        self.notes.iter().find(|n| n.project == project && !n.is_table() && n.current() && (n.title.eq_ignore_ascii_case(name) || !w.is_empty() && words(&n.title) == w))
    }

    /// The id of the note on a topic, whether it exists or not.
    fn home(&self, topic: &Topic, f: &Fact) -> String {
        match topic {
            Topic::Table(t) => {
                if let Some(n) = self.of_table(t) {
                    return n.id.clone();
                }
                let (p, d, n) = (safe(&t.project), safe(&t.dataset), safe(stem(&t.table)));
                let free = |id: &String| !self.dir.join(format!("{id}.md")).exists();
                // Names may differ by case only.
                let mut all = std::iter::once(format!("{p}/tables/{d}/{n}")).chain((2..100).map(|i| format!("{p}/tables/{d}/{n}-{i}")));
                all.find(free).unwrap_or_else(|| format!("{p}/tables/{d}/{n}-x"))
            }
            Topic::Term(s) => self.term(s, "").map_or_else(|| format!("metrics/{}", slug(s)), |n| n.id.clone()),
            Topic::Metric { project, name } => {
                // A correction goes to where the mistake is.
                let wrong = |n: &&Note| !f.instead.is_empty() && n.body.lines().any(|l| tidy(l).eq_ignore_ascii_case(&f.instead));
                let own = self.term(name, project);
                let n = own.filter(wrong).or_else(|| self.term(name, "").filter(wrong)).or(own);
                n.map_or_else(|| format!("{}/metrics/{}", safe(project), slug(name)), |n| n.id.clone())
            }
        }
    }
}

/// The projects a question is about: those of its tables, the one in use, and
/// those of tables that may be meant.
fn scope<'a>(tables: &'a [TableRef], sure: usize, project: &'a str) -> Vec<&'a str> {
    let (first, rest) = tables.split_at(sure);
    let mut out: Vec<&str> = vec![];
    for p in first.iter().map(|t| t.project.as_str()).chain([project]).chain(rest.iter().map(|t| t.project.as_str())) {
        if !out.contains(&p) {
            out.push(p);
        }
    }
    out
}

impl Note {
    /// The note with its name on top, and what is doubtful about it.
    fn entry(&self, info: Option<&TableInfo>, room: usize) -> (String, Option<String>) {
        let text = self.text(room.saturating_sub(self.title.len() + 40));
        if text.is_empty() {
            return Default::default();
        }
        let doubt = self.doubts(info);
        let name = info.map_or_else(|| if self.project.is_empty() { self.title.clone() } else { format!("{} (project {})", self.title, self.project) }, |i| format!("`{}.{}`", i.r.dataset, i.r.table));
        let warn = doubt.as_ref().map_or(String::new(), |d| format!(" (this note {d}: do not rely on it)"));
        (format!("## {name}{warn}\n{text}\n"), doubt.map(|d| format!("The note on {} {d}", self.title)))
    }
}

/// One at a time: two notes may go into the same file.
static SAVING: Mutex<()> = Mutex::new(());

/// Adds a fact to the folder and returns the file. `info` is the table it is about.
pub fn save(dir: &Path, topic: &Topic, fact: &Fact, info: Option<&TableInfo>) -> Result<PathBuf> {
    let _one = SAVING.lock().unwrap_or_else(|e| e.into_inner());
    let own = if let Topic::Metric { project, .. } = topic { vec![project.clone()] } else { vec![] };
    let b = Bundle::load(dir, &own);
    let note = tidy(&fact.note);
    anyhow::ensure!(!note.is_empty(), "The note is empty");
    let id = b.home(topic, fact);
    let path = b.by_id(&id).map_or_else(|| dir.join(format!("{id}.md")), |n| n.path.clone());
    // Written through a link, the link has to stay one.
    let path = path.canonicalize().unwrap_or(path);
    let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ");
    let made = format!("{{ by: bqx/{}, at: \"{now}\" }}", env!("CARGO_PKG_VERSION"));
    let old = b.by_id(&id).map(|_| std::fs::read_to_string(&path)).transpose().with_context(|| format!("Cannot read {}", path.display()))?;
    let (mut front, body) = match old.as_deref().and_then(split) {
        Some((front, body)) => {
            let own = YamlLoader::load_from_str(front).ok().and_then(|d| d.first()?["generated"].as_hash().map(|h| h.keys().all(|k| matches!(k.as_str(), Some("by" | "at")))));
            // It says when the text last changed. Whoever has verified it did not see this.
            let front = if own.unwrap_or(true) { set_key(front, "generated", &made) } else { front.to_string() };
            (front, add_line(body, &note, &tidy(&fact.instead)))
        }
        None => {
            let (kind, resource) = match topic {
                Topic::Table(t) => {
                    let what = if info.is_some_and(|i| i.view_sql.is_some()) { "BigQuery View" } else { "BigQuery Table" };
                    let t = TableRef { table: if stem(&t.table) == t.table { t.table.clone() } else { format!("{}*", stem(&t.table)) }, ..t.clone() };
                    (what, format!("resource: {}\n", serde_json::json!(crate::app::web::table(&t.project, &t))))
                }
                Topic::Term(_) => ("Metric", String::new()),
                Topic::Metric { project, .. } => ("Metric", format!("{PROJECT}: {}\n", serde_json::json!(project))),
            };
            (format!("type: {kind}\ntitle: {}\n{resource}generated: {made}\n", serde_json::json!(topic.name())), format!("\n- {note}\n"))
        }
    };
    if let Some(i) = info.filter(|i| !i.fields.is_empty()) {
        let have = columns(&i.fields);
        let used: BTreeSet<String> = quoted(&body).map(str::to_lowercase).filter(|c| have.contains(c)).collect();
        if !used.is_empty() {
            front = set_key(&front, COLUMNS, &format!("[{}]", used.iter().map(|c| format!("\"{c}\"")).collect::<Vec<_>>().join(", ")));
        }
    }
    write(&path, &format!("---\n{front}---\n{body}"))?;
    if old.is_none() {
        list(dir, &b, &id, topic, &note)?;
    }
    Ok(path)
}

fn write(path: &Path, text: &str) -> Result<()> {
    let parent = path.parent().context("No folder for the note")?;
    std::fs::create_dir_all(parent).with_context(|| format!("Cannot create {}", parent.display()))?;
    let tmp = path.with_extension(format!("md.tmp.{}", std::process::id()));
    let done = std::fs::write(&tmp, text).and_then(|()| std::fs::rename(&tmp, path));
    if done.is_err() {
        _ = std::fs::remove_file(&tmp);
    }
    done.with_context(|| format!("Cannot write {}", path.display()))
}

/// Sets one key at the top level and leaves all other lines alone.
fn set_key(front: &str, key: &str, value: &str) -> String {
    let (mut out, mut inside, mut done) = (String::new(), false, false);
    for l in front.lines() {
        if l.strip_prefix(key).is_some_and(|r| r.trim_start().starts_with(':')) {
            (inside, done) = (true, true);
            _ = writeln!(out, "{key}: {value}");
            continue;
        }
        // What belongs to it is indented, or a list right below it.
        inside &= l.starts_with([' ', '\t', '-']);
        if !inside {
            _ = writeln!(out, "{l}");
        }
    }
    if !done {
        _ = writeln!(out, "{key}: {value}");
    }
    out
}

/// Puts a fact into a text: in place of an older one, below the others, or
/// under a heading of its own when the text has headings.
fn add_line(body: &str, note: &str, instead: &str) -> String {
    let mut lines: Vec<String> = body.trim_end().lines().map(str::to_string).collect();
    let item = format!("- {note}");
    if !instead.is_empty()
        && let Some(l) = lines.iter_mut().find(|l| tidy(l).eq_ignore_ascii_case(instead))
    {
        *l = item;
        return lines.join("\n") + "\n";
    }
    let heading = |l: &String| l.starts_with("# ");
    if let Some(at) = lines.iter().position(|l| l.trim_end() == "# Notes") {
        let mut end = lines[at + 1..].iter().position(|l| heading(l) || l.starts_with("[^")).map_or(lines.len(), |i| at + 1 + i);
        while end > at + 1 && lines[end - 1].trim().is_empty() {
            end -= 1;
        }
        let items = lines[end - 1].starts_with("- ");
        if !items {
            lines.insert(end, String::new());
            end += 1;
        }
        lines.insert(end, item);
    } else {
        if lines.iter().any(heading) {
            lines.extend([String::new(), "# Notes".into(), String::new()]);
        } else if !lines.last().is_none_or(|l| l.starts_with("- ")) {
            lines.push(String::new());
        }
        if lines.is_empty() {
            lines.push(String::new());
        }
        lines.push(item);
    }
    lines.join("\n") + "\n"
}

/// Enters a new file into the nearest `index.md`. The first note starts one;
/// a folder of someone else that has none stays without.
fn list(dir: &Path, b: &Bundle, id: &str, topic: &Topic, note: &str) -> Result<()> {
    const HEAD: &str = "---\nokf_version: \"0.3\"\ntitle: Notes of bqx\ndescription: What is known about BigQuery tables and business terms. bqx gives an AI those that fit a question.\n---\n";
    let up: Vec<&str> = id.split('/').collect();
    let found = (0..up.len()).rev().map(|n| up[..n].join("/")).find(|d| dir.join(d).join("index.md").is_file());
    let (at, old) = match found {
        Some(d) => {
            let p = dir.join(&d).join("index.md");
            let text = std::fs::read_to_string(&p).with_context(|| format!("Cannot read {}", p.display()))?;
            (d, text)
        }
        None if b.notes.is_empty() => (String::new(), HEAD.into()),
        None => return Ok(()),
    };
    let to = id.strip_prefix(&at).unwrap_or(id).trim_start_matches('/');
    let line = format!("* [{}]({to}.md) - {}", topic.name(), util::one_line(note, 100));
    let head = match (topic, id.split_once('/')) {
        // The list at the top has a part for each project.
        (Topic::Table(TableRef { project, .. }) | Topic::Metric { project, .. }, Some((first, _))) if at.is_empty() && first == safe(project) => format!("# {project}"),
        (Topic::Table(_), _) => "# Tables".into(),
        _ => "# Metrics".into(),
    };
    let mut lines: Vec<String> = old.trim_end().lines().map(str::to_string).collect();
    match lines.iter().position(|l| l.trim_end() == head) {
        Some(i) => {
            let mut end = lines[i + 1..].iter().position(|l| l.starts_with("# ")).map_or(lines.len(), |n| i + 1 + n);
            while end > i + 1 && lines[end - 1].trim().is_empty() {
                end -= 1;
            }
            if end == i + 1 {
                lines.insert(end, String::new());
                end += 1;
            }
            lines.insert(end, line);
        }
        None => lines.extend([String::new(), head, String::new(), line]),
    }
    write(&dir.join(&at).join("index.md"), &(lines.join("\n") + "\n"))
}

/// The block for a prompt; nothing when there are no notes.
pub fn block(p: &Picked) -> String {
    if p.text.is_empty() { String::new() } else { format!("Notes on these tables and terms, approved by the user. Follow them, and say so when the data shows that one is wrong:\n{}\n", p.text) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bq::types::Ty;

    fn table(p: &str, d: &str, t: &str, cols: &[&str]) -> (TableRef, TableInfo) {
        let r = TableRef::new(p, d, t);
        (r.clone(), TableInfo { r, fields: cols.iter().map(|c| Field::new(c, Ty::String)).collect(), ..Default::default() })
    }

    fn fact(about: &str, note: &str) -> Fact {
        Fact { about: about.into(), note: note.into(), instead: String::new() }
    }

    fn put(dir: &Path, name: &str, text: &str) {
        let p = dir.join(name);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    fn infos(all: &[&(TableRef, TableInfo)]) -> HashMap<TableRef, Arc<TableInfo>> {
        all.iter().map(|(r, i)| (r.clone(), Arc::new(i.clone()))).collect()
    }

    #[test]
    fn facts_are_taken_out_of_a_reply() {
        let (text, f) = take_facts("Paris sold most.\n```sql\nselect 1\n```\n```note\n{\"about\":\"`shop.orders`\",\"note\":\"- `day` is\\n text\"}\n{\"about\":\"revenue\",\"note\":\"Without refunds\",\"instead\":\"* With refunds\"}\n```");
        assert_eq!(text, "Paris sold most.\n```sql\nselect 1\n```");
        assert_eq!(f[0], fact("shop.orders", "`day` is text"));
        assert_eq!((f[1].about.as_str(), f[1].instead.as_str()), ("revenue", "With refunds"));
        // Whatever cannot be read is dropped, and the answer stays.
        for bad in ["```note\nnothing new\n```", "```note\n{\"about\":\"\",\"note\":\"x\"}\n```", "```note\n{\"about\":\"a\"", "```notes\n[]\n```"] {
            assert_eq!(take_facts(&format!("Done.\n{bad}")), ("Done.".into(), vec![]), "{bad}");
        }
        assert_eq!(take_facts("No notes here.").0, "No notes here.");
    }

    #[test]
    fn a_topic_is_a_known_table_or_a_term() {
        let known = [TableRef::new("other", "shop", "orders"), TableRef::new("p", "shop", "orders"), TableRef::new("p", "crm", "accounts")];
        let t = |s: &str| Topic::read(s, "p", &known, "data");
        assert_eq!(t("shop.orders"), Some(Topic::Table(known[1].clone())), "the project in use comes first");
        assert_eq!(t("other.shop.orders"), Some(Topic::Table(known[0].clone())));
        assert_eq!(t("`Accounts`"), Some(Topic::Table(known[2].clone())));
        assert_eq!(t("active user"), Some(Topic::Metric { project: "data".into(), name: "active user".into() }));
        assert_eq!(t("shop.invented"), None);
        assert_eq!(t(" "), None);
    }

    #[test]
    fn saves_one_file_for_each_table_and_finds_it_again() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("knowledge");
        let orders = table("p", "shop", "orders", &["id", "day", "status"]);
        let topic = Topic::Table(orders.0.clone());
        assert!(Bundle::load(&dir, &[]).notes.is_empty());
        let p = save(&dir, &topic, &fact("", "`day` is text in DD/MM/YYYY."), Some(&orders.1)).unwrap();
        assert!(p.ends_with("p/tables/shop/orders.md"));
        save(&dir, &topic, &fact("", "Leave out `status` = 'test'."), Some(&orders.1)).unwrap();
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(text.ends_with("---\n\n- `day` is text in DD/MM/YYYY.\n- Leave out `status` = 'test'.\n"), "{text}");
        assert!(text.contains("type: BigQuery Table\n") && text.contains("x-bqx-columns: [\"day\", \"status\"]\n") && text.matches("generated:").count() == 1, "{text}");

        // The same again is not new; a correction takes the place of the old one.
        let b = Bundle::load(&dir, &[]);
        assert_eq!(b.place(&topic, &fact("", "`DAY` is text in DD/MM/YYYY.")), None);
        assert_eq!(b.place(&topic, &fact("", "x")).as_deref(), Some("p/tables/shop/orders.md"));
        save(&dir, &topic, &Fact { note: "`day` is a real date since 2027.".into(), instead: "`day` is text in DD/MM/YYYY.".into(), ..Default::default() }, Some(&orders.1)).unwrap();
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(text.contains("- `day` is a real date since 2027.\n- Leave out") && !text.contains("DD/MM"), "{text}");

        // The same table of another project has a note of its own.
        let other = Topic::Table(TableRef::new("p2", "shop", "orders"));
        let p2 = save(&dir, &other, &fact("", "Copied each night."), None).unwrap();
        assert!(p2.ends_with("p2/tables/shop/orders.md"));
        let term = save(&dir, &Topic::Metric { project: "p".into(), name: "Active users!".into() }, &fact("", "Bought in the last 30 days, see `shop.orders`."), None).unwrap();
        assert!(term.ends_with("p/metrics/active-users.md"));
        let index = std::fs::read_to_string(dir.join("index.md")).unwrap();
        assert!(index.starts_with("---\nokf_version: \"0.3\"\n"), "{index}");
        assert!(index.ends_with("# p\n\n* [shop.orders](p/tables/shop/orders.md) - `day` is text in DD/MM/YYYY.\n* [Active users!](p/metrics/active-users.md) - Bought in the last 30 days, see `shop.orders`.\n\n# p2\n\n* [shop.orders](p2/tables/shop/orders.md) - Copied each night.\n"), "{index}");

        let b = Bundle::load(&dir, &[]);
        assert_eq!(b.notes.len(), 3);
        assert_eq!(b.of_table(&orders.0).unwrap().id, "p/tables/shop/orders");
        // The term leads to its table, although the question does not name it.
        assert_eq!(b.hints("how many active users last week?", "p", &["p"]), std::slice::from_ref(&orders.0));
        assert!(b.hints("orders by city", "p", &["p"]).is_empty());
        // Its table is the one of its own project, wherever the question is asked.
        assert_eq!(b.hints("active users", "p2", &["p2", "p"]), std::slice::from_ref(&orders.0));
        assert!(b.hints("active users", "p2", &["p2"]).is_empty());
    }

    #[test]
    fn a_term_can_mean_something_else_in_each_project() {
        let d = tempfile::tempdir().unwrap();
        let of = |p: &str| Topic::Metric { project: p.into(), name: "Net revenue".into() };
        save(d.path(), &Topic::Term("Net revenue".into()), &fact("", "In euros."), None).unwrap();
        save(d.path(), &Topic::Term("Fiscal year".into()), &fact("", "Starts in April."), None).unwrap();
        for p in ["shop-eu", "shop-us"] {
            assert!(save(d.path(), &of(p), &fact("", &format!("As {p} defines it.")), None).unwrap().ends_with(format!("{p}/metrics/net-revenue.md")));
        }
        // Written by hand: the folder says which project it is.
        put(d.path(), "lab-1/metrics/net-revenue.md", "---\ntype: Metric\ntitle: Net revenue\n---\nOnly a test.\n");
        put(d.path(), "sales/metrics/margin.md", "---\ntype: Metric\ntitle: Margin\n---\nAfter costs.\n");
        let b = Bundle::load(d.path(), &["lab-1".into()]);
        let (eu, us) = (table("shop-eu", "shop", "orders", &["a"]), table("shop-us", "shop", "orders", &["a"]));
        let text = |tables: &[TableRef], sure: usize, project: &str| b.pick(tables, sure, "net revenue and margin of the fiscal year", project, &infos(&[&eu, &us]), ROOM).text;
        let t = text(&[], 0, "shop-eu");
        assert!(t.contains("As shop-eu") && t.contains("Starts in April") && !t.contains("As shop-us") && !t.contains("In euros") && !t.contains("Only a test"), "{t}");
        assert!(t.contains("After costs"), "a folder that is no project holds for all: {t}");
        // The tables say more than the project that pays.
        assert!(text(std::slice::from_ref(&us.0), 1, "shop-eu").contains("As shop-us"));
        assert!(text(&[], 0, "lab-1").contains("Only a test"));
        assert!(text(&[], 0, "other").contains("In euros"));

        // A correction goes to where the mistake is, and what holds everywhere is known.
        let wrong = Fact { note: "In dollars.".into(), instead: "In euros.".into(), ..Default::default() };
        assert_eq!(b.place(&of("shop-us"), &wrong).as_deref(), Some("metrics/net-revenue.md"));
        assert_eq!(b.place(&of("shop-us"), &fact("", "In dollars.")).as_deref(), Some("shop-us/metrics/net-revenue.md"));
        assert_eq!(b.place(&of("shop-us"), &fact("", "In euros.")), None);
    }

    #[test]
    fn notes_of_the_first_version_stay_where_they_are() {
        let d = tempfile::tempdir().unwrap();
        let orders = table("p", "shop", "orders", &["day"]);
        put(d.path(), "tables/shop/orders.md", "---\ntype: BigQuery Table\ntitle: shop.orders\nresource: \"https://console.cloud.google.com/bigquery?p=p&d=shop&t=orders\"\n---\n\n- Old.\n");
        assert!(save(d.path(), &Topic::Table(orders.0), &fact("", "New."), None).unwrap().ends_with("tables/shop/orders.md"));
        let other = Topic::Table(TableRef::new("p2", "shop", "orders"));
        assert!(save(d.path(), &other, &fact("", "Mine."), None).unwrap().ends_with("p2/tables/shop/orders.md"));
        // Without an address the folder decides.
        put(d.path(), "p3/tables/shop/orders.md", "---\ntype: BigQuery Table\n---\nBy hand.\n");
        let b = Bundle::load(d.path(), &["p3".into()]);
        assert_eq!(b.of_table(&TableRef::new("p3", "shop", "orders")).unwrap().id, "p3/tables/shop/orders");
        assert!(b.of_table(&TableRef::new("p4", "shop", "orders")).is_none());
        // What someone stored in the last version can still be read.
        assert_eq!(serde_json::from_str::<Topic>("{\"Term\":\"Churn\"}").unwrap(), Topic::Term("Churn".into()));
    }

    #[test]
    fn a_question_gets_only_the_notes_that_fit() {
        let d = tempfile::tempdir().unwrap();
        let all: Vec<_> = (0..300).map(|i| table("p", "shop", &format!("t{i}"), &["a"])).collect();
        for (r, i) in &all {
            put(d.path(), &format!("tables/shop/{}.md", r.table), &format!("---\ntype: BigQuery Table\ntitle: {0}\n---\n- note of {0}. {1}\n", r.table, "x".repeat(480)));
            assert_eq!(i.r, *r);
        }
        put(d.path(), "metrics/revenue.md", "---\ntype: Metric\ntitle: Net revenue\ntags: [sales]\n---\nWithout refunds.\n");
        put(d.path(), "metrics/margin.md", "---\ntype: Metric\ntitle: Gross margin\n---\nAfter costs.\n");
        let b = Bundle::load(d.path(), &[]);
        assert_eq!(b.notes.len(), 302);
        let have = infos(&all.iter().collect::<Vec<_>>());
        let two = [all[7].0.clone(), all[8].0.clone()];
        let p = b.pick(&two, 1, "revenue by month", "p", &have, ROOM);
        assert_eq!(p.names, ["t7", "Net revenue", "t8"], "certain tables, then terms, then guesses");
        assert!(p.text.starts_with("## `shop.t7`\n- note of t7."), "{}", p.text);
        // However many there are, the room is the same.
        let many: Vec<_> = all.iter().map(|x| x.0.clone()).collect();
        let p = b.pick(&many, 300, "revenue", "p", &have, ROOM);
        assert!(p.text.len() <= ROOM + 100 && p.names.len() >= 10, "{} in {}", p.names.len(), p.text.len());
        assert!(b.pick(&[], 0, "customers by city", "p", &have, ROOM).text.is_empty());
        assert!(block(&Picked::default()).is_empty());
    }

    #[test]
    fn reads_files_of_other_tools_and_keeps_what_it_does_not_know() {
        let d = tempfile::tempdir().unwrap();
        let theirs = "---\ntype: BigQuery Table\nresource: https://bigquery.googleapis.com/v2/projects/p/datasets/web/tables/events_*\ntitle: Events\ndescription: Folded over\n  two lines.\ntags:\n- web\ngenerated:\n  by: agent/x\n  at: '2026-07-10T21:15:20+00:00'\nx-acme-owner: { team: web }\nverified: { by: \"human:a\", at: \"2026-07-11\" }\n---\n\nOne row per event.[^doc] See [users](/tables/users.md).\n\n# Schema\n\n| a | text |\n\n[^doc]: The manual\n";
        put(d.path(), "tables/events_.md", theirs);
        put(d.path(), "tables/index.md", "# BigQuery Table\n\n* [Events](events_.md) - Folded over\n");
        put(d.path(), "README.md", "# Not a note");
        put(d.path(), ".git/x.md", "---\ntype: Hidden\n---\n");
        put(d.path(), "old.md", "---\ntype: Metric\ntitle: Visits\nstatus: deprecated\nsuperseded_by: metrics/visits.md\n---\nOld.\n");
        put(d.path(), "metrics/visits.md", "---\ntype: Metric\ntitle: Sessions\nstale_after: 2020-01-01\n---\nNew.\n");
        let b = Bundle::load(d.path(), &[]);
        assert_eq!(b.notes.iter().map(|n| n.id.as_str()).collect::<Vec<_>>(), ["metrics/visits", "old", "tables/events_"]);
        let day = table("p", "web", "events_20260101", &["a"]);
        let p = b.pick(std::slice::from_ref(&day.0), 1, "visits", "p", &infos(&[&day]), ROOM);
        assert!(p.text.starts_with("## `web.events_20260101`\nFolded over two lines.\nOne row per event. See users.\n# Schema"), "{}", p.text);
        assert!(p.text.contains("New.") && !p.text.contains("Old.") && !p.text.contains("manual"), "{}", p.text);
        assert_eq!(p.doubts, ["The note on Sessions is due for a check"]);

        save(d.path(), &Topic::Table(day.0.clone()), &fact("", "`a` is never empty."), Some(&day.1)).unwrap();
        let text = std::fs::read_to_string(d.path().join("tables/events_.md")).unwrap();
        assert!(text.contains("x-acme-owner: { team: web }\n") && text.contains("description: Folded over\n  two lines.\ntags:\n- web\ngenerated: { by: bqx/") && !text.contains("agent/x"), "{text}");
        assert!(text.ends_with("[^doc]: The manual\n\n# Notes\n\n- `a` is never empty.\n"), "{text}");
        assert!(Note::read("x".into(), "x".into(), &text).unwrap().tags == ["web"]);
        // A new file goes into the list next to it; no list is started at the top.
        put(d.path(), "metrics/index.md", "# Metrics\n");
        save(d.path(), &Topic::Term("Bounce rate".into()), &fact("", "One page only."), None).unwrap();
        assert_eq!(std::fs::read_to_string(d.path().join("metrics/index.md")).unwrap(), "# Metrics\n\n* [Bounce rate](bounce-rate.md) - One page only.\n");
        assert!(!d.path().join("index.md").exists());
    }

    #[test]
    fn a_note_about_a_column_that_is_gone_is_doubted() {
        let d = tempfile::tempdir().unwrap();
        let old = table("p", "shop", "orders", &["day"]);
        save(d.path(), &Topic::Table(old.0.clone()), &fact("", "`day` is text."), Some(&old.1)).unwrap();
        let b = Bundle::load(d.path(), &[]);
        let pick = |t: &(TableRef, TableInfo)| b.pick(std::slice::from_ref(&t.0), 1, "", "p", &infos(&[t]), ROOM);
        assert!(pick(&old).doubts.is_empty());
        let new = table("p", "shop", "orders", &["created"]);
        assert_eq!(pick(&new).doubts, ["The note on shop.orders mentions `day`, which the table no longer has"]);
        assert!(pick(&new).text.contains("do not rely on it"));
    }

    #[test]
    fn names_stay_inside_the_folder() {
        assert_eq!((safe("../../etc"), safe("index"), safe("a b"), slug("Net  Revenue (EUR)")), ("etc".into(), "index-note".into(), "a-b".into(), "net-revenue-eur".into()));
        assert_eq!(resolve("a/b", "../../x.md"), None);
        assert_eq!(resolve("a/b", "/m/x.md").as_deref(), Some("m/x"));
        #[cfg(unix)]
        {
            let (d, out) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            put(out.path(), "secret.md", "---\ntype: Metric\n---\nsecret\n");
            std::os::unix::fs::symlink(out.path().join("secret.md"), d.path().join("a.md")).unwrap();
            std::os::unix::fs::symlink(out.path(), d.path().join("b")).unwrap();
            assert!(Bundle::load(d.path(), &[]).notes.is_empty());
        }
        for (r, want) in [
            ("https://console.cloud.google.com/bigquery?project=x&p=p&d=d&t=e_*&page=table", Some(("p", "d", "e_*"))),
            ("//bigquery.googleapis.com/projects/p/datasets/d", Some(("p", "d", ""))),
            ("p.d.t", Some(("p", "d", "t"))),
            ("https://example.com/a/b", None),
            ("", None),
        ] {
            assert_eq!(resource_table(r), want.map(|(p, d, t)| TableRef::new(p, d, t)), "{r}");
        }
    }
}

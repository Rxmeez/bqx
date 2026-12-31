//! Notes about tables and terms in the app: the AI proposes one below its
//! answer, the user keeps, changes or skips it, and all of them can be listed.
use super::action::Action;
use super::overlay::{PickItem, PickKind, PromptKind};
use super::{App, Msg, Tone};
use crate::bq::types::TableRef;
use crate::knowledge::{self, Bundle, Fact, Topic};
use crate::util;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum Keep {
    #[default]
    Open,
    #[serde(skip_deserializing, rename = "Open")]
    Saving,
    Saved,
    Skipped,
}

/// A note the AI has proposed, and what became of it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Learned {
    pub topic: Topic,
    pub fact: Fact,
    /// Where it goes, below the folder of notes.
    pub file: String,
    #[serde(default)]
    pub keep: Keep,
}

/// What the open prompt writes a note about.
#[derive(Clone, Debug)]
pub struct Writing {
    topic: Topic,
    /// The proposal it started from, and the tab that shows it.
    from: Option<(u64, Fact)>,
}

/// The folder of notes, and the projects that may have a part of it.
pub(super) type Folder = (PathBuf, Vec<String>);

/// Reads the folder away from the threads that answer others.
pub(super) async fn load((dir, projects): Folder) -> Arc<Bundle> {
    Arc::new(tokio::task::spawn_blocking(move || Bundle::load(&dir, &projects)).await.unwrap_or_default())
}

/// Proposals that are new, with their place. A term belongs to the project
/// whose tables the answer reads, which need not be the one that pays.
pub(super) fn proposals(b: &Bundle, facts: Vec<Fact>, project: &str, known: &[TableRef], sql: Option<&str>) -> Vec<Learned> {
    let read = sql.map(|s| crate::sql::scope::Ctx::new(s, &crate::sql::lex(s), (0, s.len()), project).tables()).unwrap_or_default();
    let of = if read.is_empty() { known } else { &read };
    let home = of.first().filter(|t| of.iter().all(|o| o.project == t.project)).map_or(project, |t| &t.project);
    let mut out: Vec<Learned> = vec![];
    for fact in facts {
        let Some(topic) = Topic::read(&fact.about, project, known, home) else { continue };
        let Some(file) = b.place(&topic, &fact) else { continue };
        if !out.iter().any(|l| l.fact.note == fact.note) {
            out.push(Learned { topic, fact, file, keep: Keep::Open });
        }
    }
    out
}

/// ` + 2 notes`
pub fn count(n: usize) -> String {
    match n {
        0 => String::new(),
        1 => " + 1 note".into(),
        n => format!(" + {n} notes"),
    }
}

/// `~/x` for a path in the home directory.
pub fn short(p: &Path) -> String {
    let home = dirs::home_dir().unwrap_or_default();
    match p.strip_prefix(&home) {
        Ok(rest) if !home.as_os_str().is_empty() => format!("~/{}", rest.display()),
        _ => p.display().to_string(),
    }
}

impl App {
    pub fn notes_dir(&self) -> PathBuf {
        util::expand_home(&self.cfg.knowledge_dir)
    }

    pub(super) fn notes_folder(&self) -> Folder {
        let own = [&self.project].into_iter().chain(&self.cat.projects).chain(&self.cfg.extra_projects).cloned().collect();
        (self.notes_dir(), own)
    }

    /// The first open proposal of the chosen answer.
    fn proposed(&mut self) -> Option<(usize, usize)> {
        let th = &self.q()?.ai_thread;
        let turn = th.selected_idx()?;
        Some((turn, th.turns[turn].learned.iter().position(|l| l.keep == Keep::Open)?))
    }

    pub(super) fn note_key(&mut self, c: char) {
        match self.proposed() {
            Some((turn, i)) => self.on_note(turn, i, c),
            None => self.toast(Tone::Info, "This answer proposes no note"),
        }
    }

    /// `m` keeps a proposal as it is, `e` changes it first, `x` skips it.
    pub(super) fn on_note(&mut self, turn: usize, i: usize, c: char) {
        let tab = self.tab().id;
        let Some(l) = self.q().and_then(|q| q.ai_thread.turns.get_mut(turn)?.learned.get_mut(i)).filter(|l| l.keep == Keep::Open) else { return };
        match c {
            'x' => {
                l.keep = Keep::Skipped;
                self.queue_save();
            }
            'e' => {
                let l = l.clone();
                self.write_about(l.topic, Some((tab, l.fact)));
            }
            _ => {
                l.keep = Keep::Saving;
                let l = l.clone();
                self.save_note(l.topic, l.fact.clone(), Some((tab, l.fact)));
            }
        }
    }

    /// Asks for the text of a note.
    fn write_about(&mut self, topic: Topic, from: Option<(u64, Fact)>) {
        let text = from.as_ref().map_or(String::new(), |f| f.1.note.clone());
        let title = format!("Note about {}", topic.name());
        self.writing = Some(Writing { topic, from });
        self.prompt(PromptKind::Note, &title, "One fact. It goes to your AI with questions that need it", text);
    }

    pub(super) fn written(&mut self, text: &str) {
        let Some(w) = self.writing.take() else { return };
        if text.trim().is_empty() {
            return self.toast(Tone::Info, "Nothing saved: the note is empty");
        }
        let old = w.from.as_ref().map(|f| f.1.clone()).unwrap_or_default();
        if let Some((tab, f)) = &w.from {
            self.mark(*tab, f, Keep::Saving, None);
        }
        self.save_note(w.topic, Fact { note: text.into(), ..old }, w.from);
    }

    fn save_note(&mut self, topic: Topic, fact: Fact, from: Option<(u64, Fact)>) {
        let dir = self.notes_dir();
        let info = if let Topic::Table(t) = &topic { self.cat.infos.get(t).cloned() } else { None };
        self.spawn(|tx| async move {
            let note = fact.note.clone();
            let done = tokio::task::spawn_blocking(move || knowledge::save(&dir, &topic, &fact, info.as_deref())).await;
            _ = tx.send(Msg::NoteSaved { from, note, res: done.unwrap_or_else(|e| Err(e.into())) });
        });
    }

    fn mark(&mut self, tab: u64, f: &Fact, keep: Keep, note: Option<&str>) {
        let Some(q) = self.q_by(tab) else { return };
        for l in q.ai_thread.turns.iter_mut().flat_map(|t| &mut t.learned).filter(|l| l.fact == *f && l.keep != Keep::Saved) {
            l.keep = keep;
            if let Some(n) = note {
                l.fact.note = n.into();
            }
        }
    }

    pub(super) fn note_saved(&mut self, from: Option<(u64, Fact)>, note: &str, res: anyhow::Result<PathBuf>) {
        if let Some((tab, f)) = &from {
            // What could not be saved can be tried again.
            let (keep, note) = if res.is_ok() { (Keep::Saved, Some(note)) } else { (Keep::Open, None) };
            self.mark(*tab, f, keep, note);
            self.queue_save();
        }
        match res {
            Ok(p) => self.toast(Tone::Good, format!("Saved to {}", short(&p))),
            Err(e) => self.toast(Tone::Bad, format!("Note not saved. {e:#}")),
        }
    }

    /// Reads the notes, then lists them.
    pub(super) fn open_notes(&mut self) {
        let dir = self.notes_folder();
        self.spawn(|tx| async move { _ = tx.send(Msg::Notes(load(dir).await)) });
    }

    pub(super) fn list_notes(&mut self, b: Arc<Bundle>) {
        // Something else was opened meanwhile.
        if self.overlay.is_some() {
            return;
        }
        let mut items: Vec<PickItem> = b
            .notes
            .iter()
            .enumerate()
            .map(|(id, n)| PickItem { also: "note", label: n.title.clone(), detail: n.line(), right: if n.project.is_empty() { n.kind.clone() } else { format!("{} · {}", n.kind, n.project) }, icon: if n.is_table() { "▤" } else { "◆" }, id, kind: PickKind::Notes })
            .collect();
        // Tables of the query at hand can be written about.
        self.note_tables = self.query_tables();
        let new = self.note_tables.iter().enumerate().map(|(i, t)| PickItem {
            also: "new add write note",
            label: format!("Write a note about {}.{}", t.dataset, t.table),
            detail: "Your AI gets it with every question about this table".into(),
            right: String::new(),
            icon: "+",
            id: usize::MAX - i,
            kind: PickKind::Notes,
        });
        items.splice(0..0, new);
        if items.is_empty() {
            let dir = short(&self.notes_dir());
            return self.toast(Tone::Info, format!("No notes in {dir} yet. The AI proposes them, or open a query and add one here"));
        }
        self.knowledge = b;
        self.pick(PickKind::Notes, items);
    }

    fn query_tables(&mut self) -> Vec<TableRef> {
        let project = self.project.clone();
        let mut all = self.q().map(|q| crate::sql::scope::Ctx::new(q.ed.text(), q.ed.toks(), q.ed.statement(), &project).tables()).unwrap_or_default();
        all.truncate(3);
        all
    }

    pub(super) fn picked_note(&mut self, id: usize) {
        if let Some(t) = self.note_tables.get(usize::MAX - id).cloned() {
            return self.write_about(Topic::Table(t), None);
        }
        if let Some(n) = self.knowledge.notes.get(id) {
            self.edit_file = Some(n.path.clone());
        }
    }

    pub(super) fn notes_action(&mut self, a: Action) {
        match a {
            Action::Notes => self.open_notes(),
            _ => self.note_key('m'),
        }
    }
}

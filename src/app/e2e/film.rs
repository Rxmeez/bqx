//! The recordings for the promo video: the real app, key by key, with the made-up
//! data of `shots.rs`. No network.
//! `FILM=dir cargo test film_ -- --ignored` writes one JavaScript file for each scene.
use super::*;
use ratatui::style::{Color, Modifier};
use serde_json::{Value, json};
use std::collections::HashMap;

mod data;
mod flow;
mod query;

/// All scenes have this size, so that one camera fits them all.
const SIZE: (u16, u16) = (112, 34);
const FPS: f64 = 30.0;

/// Takes a picture of the app thirty times a second, and keeps what changed.
struct Film {
    r: Rig,
    name: &'static str,
    /// Pictures so far; the clock of the scene.
    n: usize,
    styles: Vec<String>,
    index: HashMap<String, usize>,
    rows: Vec<Value>,
    cursor: Value,
    frames: Vec<Value>,
    keys: Vec<Value>,
    marks: Vec<Value>,
}

impl Film {
    fn new(name: &'static str, r: Rig) -> Self {
        let h = r.term.backend().buffer().area.height as usize;
        let mut f = Self { r, name, n: 0, styles: vec![], index: HashMap::new(), rows: vec![Value::Null; h], cursor: Value::Null, frames: vec![], keys: vec![], marks: vec![] };
        f.shoot();
        f
    }

    fn now(&self) -> f64 {
        (self.n as f64 / FPS * 1000.0).round() / 1000.0
    }

    /// One picture, as runs of cells with the same style, of the rows that changed.
    fn shoot(&mut self) {
        self.r.app.tick();
        self.r.screen();
        let b = self.r.term.backend().buffer().clone();
        let hex = |c: Color, or: &str| if let Color::Rgb(r, g, b) = c { format!("#{r:02x}{g:02x}{b:02x}") } else { or.into() };
        let mut changed = serde_json::Map::new();
        for y in 0..b.area.height {
            let mut runs: Vec<(u16, usize, String)> = vec![];
            for x in 0..b.area.width {
                let c = &b[(x, y)];
                let (mut fg, mut bg) = (hex(c.fg, "#ffffff"), hex(c.bg, "#000000"));
                if c.modifier.contains(Modifier::REVERSED) {
                    std::mem::swap(&mut fg, &mut bg);
                }
                let on = |m, s: &'static str| if c.modifier.contains(m) { s } else { "" };
                let style = format!("{fg} {bg} {}{}{}", on(Modifier::BOLD, "b"), on(Modifier::ITALIC, "i"), on(Modifier::UNDERLINED, "u"));
                let next = self.styles.len();
                let id = *self.index.entry(style.clone()).or_insert(next);
                if id == next {
                    self.styles.push(style);
                }
                match runs.last_mut() {
                    Some(l) if l.1 == id => l.2.push_str(c.symbol()),
                    _ => runs.push((x, id, c.symbol().into())),
                }
            }
            let row = json!(runs);
            if self.rows[y as usize] != row {
                changed.insert(y.to_string(), row.clone());
                self.rows[y as usize] = row;
            }
        }
        let be = self.r.term.backend();
        let p = be.cursor_position();
        let cursor = if be.cursor_visible() { json!([p.x, p.y]) } else { Value::Null };
        if !changed.is_empty() || self.cursor != cursor {
            self.frames.push(json!({"t": self.now(), "rows": changed, "cur": cursor}));
            self.cursor = cursor;
        }
        self.n += 1;
    }

    /// Lets time pass, so that fades and spinners run as they do.
    fn hold(&mut self, secs: f64) {
        for _ in 0..(secs * FPS).round() as usize {
            std::thread::sleep(Duration::from_millis(33));
            self.shoot();
        }
    }

    /// Types like a person: not evenly, but always in the same way.
    fn typed(&mut self, s: &str, per_sec: f64) {
        for (i, c) in s.chars().enumerate() {
            self.r.typed(&c.to_string());
            let slow = if c == ' ' || c == '\n' { 1.5 } else { [0.8, 1.1, 0.9, 1.2, 1.0][i * 7 % 5] };
            self.hold((slow / per_sec).max(1.0 / FPS));
        }
    }

    /// Something the viewer should connect with a key: `label` is shown when it happens.
    fn press(&mut self, label: &str, f: impl FnOnce(&mut Rig)) {
        self.keys.push(json!([self.now(), label]));
        f(&mut self.r);
        self.shoot();
    }

    /// Names a moment for the camera, the text and the sound.
    fn mark(&mut self, name: &str) {
        self.marks.push(json!([self.now(), name]));
    }

    fn save(self) {
        let b = self.r.term.backend().buffer();
        let film = json!({"w": b.area.width, "h": b.area.height, "secs": self.now(), "styles": self.styles, "keys": self.keys, "marks": self.marks, "frames": self.frames});
        let dir = std::env::var("FILM").expect("FILM is the directory to write to");
        let text = format!("(window.FILM ??= {{}})[{:?}] = {film};\n", self.name);
        std::fs::write(std::path::Path::new(&dir).join(format!("{}.js", self.name)), text).unwrap();
        println!("== {} {:.1} s, {} pictures\nkeys {:?}\nmarks {:?}\n{}", self.name, self.now(), self.frames.len(), self.keys, self.marks, {
            let mut r = self.r;
            r.screen()
        });
    }
}

/// Records all scenes of a list side by side.
fn record(scenes: &[fn()]) {
    let bad = std::thread::scope(|s| scenes.iter().map(|f| s.spawn(f)).collect::<Vec<_>>().into_iter().map(|t| t.join().is_err()).collect::<Vec<_>>());
    assert!(!bad.contains(&true), "{bad:?}");
}

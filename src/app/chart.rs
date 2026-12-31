//! Charts of the grid: what a key press draws, and the keys that change it.
//! A chart is a sheet on top of the rows it shows, so `q` leads back.
use super::slice::Slice;
use crate::grid::BIG;
use super::state::*;
use super::{Action, App, Focus, Msg, Tone};
use crate::grid::chart::{self, Agg, GRAINS, Spec};
use crate::grid::frame::Frame;
use crate::grid::sheet::{Kind, Sheet};
use crate::util;
use ratatui::crossterm::event::{KeyCode as K, KeyEvent, KeyModifiers as M};
use std::sync::Arc;

/// Puts a changed chart in the place of the old one, near the same point.
pub(super) fn swap(top: &mut Sheet, mut new: Sheet) {
    if let (Some(a), Some(z)) = (&mut top.chart, &mut new.chart) {
        z.data = a.data.take();
        z.log_scale = a.log_scale;
        // At the end, the new chart knows better which point is the last whole one.
        if let Some(t) = a.times.get(top.row).filter(|_| top.row + 1 < a.times.len()) {
            new.row = z.times.partition_point(|x| x <= t).saturating_sub(1);
        }
    }
    *top = new;
}

/// The chart of what `Remote::chart` returned for the sheet `of`.
pub(super) fn from_sums(mut f: Frame, spec: &Spec, of: &Sheet) -> Option<Sheet> {
    let name = |c: usize| of.frame.fields[c].name.clone();
    let at = 1 + usize::from(spec.split.is_some());
    f.fields[0].name = name(spec.x);
    if let Some(c) = spec.split {
        f.fields[1].name = name(c);
    }
    if let Some(y) = spec.y {
        (f.fields[at + 1].name, f.fields[at + 1].unit) = (name(y), of.frame.fields[y].unit);
    }
    let data = Sheet::new("sums", Kind::Data, Arc::new(f));
    let folded = Spec { x: 0, y: spec.y.map(|_| at + 1), split: spec.split.map(|_| 1), rows: Some(at), ..spec.clone() };
    let mut s = chart::build(&data, &folded)?;
    s.chart.as_mut()?.data = Some((Arc::new(data), spec.x));
    Some(s)
}

impl App {
    pub(super) fn chart(&mut self) {
        let Some(g) = self.grid() else { return self.toast(Tone::Info, "Run a query first, then t draws its result") };
        let s = g.top();
        if s.chart.is_some() {
            return self.focus = Focus::Results;
        }
        if s.diff.is_some() || matches!(s.kind, Kind::Record | Kind::Describe) {
            return self.toast(Tone::Info, "This view has no chart. q goes back to the rows");
        }
        let Some(spec) = chart::suggest(s) else {
            return self.toast(Tone::Info, "A chart needs a date or a category, and none of these columns is one");
        };
        self.focus = Focus::Results;
        self.slice(Slice::Chart(Box::new(spec)));
        // Nothing opened and nothing is on its way.
        if self.overlay.is_none() && self.grid().is_some_and(|g| g.top().chart.is_none() && !g.busy() && g.pending.is_none()) {
            self.toast(Tone::Info, "There is nothing to draw in these columns");
        }
    }

    /// Draws the same rows in another way.
    fn redraw(&mut self, spec: Spec) {
        let (id, tab) = (self.id(), self.tab().id);
        let Some(g) = self.grid() else { return };
        let n = g.sheets.len();
        let from = match g.top().chart.as_ref().and_then(|c| c.data.clone()) {
            Some((s, _)) => s,
            None if n > 1 => Arc::new(g.sheets[n - 2].clone()),
            None => return,
        };
        if from.rows.len() < BIG {
            match chart::build(&from, &spec) {
                Some(s) => swap(g.top(), s),
                None => self.toast(Tone::Info, "There is nothing to draw in these columns"),
            }
            return;
        }
        let what = format!("drawing {} rows", util::count(from.rows.len() as u64));
        g.counting = Some(Aside { id, depth: n, version: Some(g.top().version), what, step: None });
        self.spawn(|tx| async move {
            if let Ok(s) = tokio::task::spawn_blocking(move || chart::build(&from, &spec)).await {
                _ = tx.send(Msg::Derived { tab, id, sheet: s.map(Box::new) });
            }
        });
    }

    /// Another column for one of the roles. `next` gets the rows behind the
    /// chart and what it shows now.
    fn rechart(&mut self, next: impl Fn(&Sheet, &Spec) -> Option<Spec>, none: &str) {
        let Some(g) = self.grid() else { return };
        let n = g.sheets.len();
        let Some(c) = g.top().chart.as_ref() else { return };
        if c.data.is_some() || n < 2 {
            return self.toast(Tone::Info, "BigQuery added up only these columns. q goes back to pick others");
        }
        let spec = c.spec.clone();
        match next(&g.sheets[n - 2], &spec) {
            Some(p) if p != spec => self.redraw(p),
            _ => self.toast(Tone::Info, none),
        }
    }

    pub(super) fn chart_enter(&mut self) {
        let Some(g) = self.grid() else { return };
        let n = g.sheets.len();
        let of = if n > 1 { Some(&g.sheets[n - 2]) } else { g.parent.as_ref().map(|p| &p.sheets[0]) };
        if let Some(v) = of.and_then(|of| chart::behind(&g.sheets[n - 1], of)) {
            self.drill(v);
        }
    }

    pub(super) fn chart_key(&mut self, k: KeyEvent) {
        let ctrl = k.modifiers.contains(M::CONTROL);
        // The keyboard takes over from a pointer that rests on the chart.
        self.pointer.hover = None;
        let Some(g) = self.grid() else { return };
        let s = g.top();
        let page = (s.page as isize).max(10);
        let Some(c) = s.chart.as_mut() else { return };
        let spec = c.spec.clone();
        match k.code {
            K::Char('d') if ctrl => s.move_row(page / 2),
            K::Char('u') if ctrl => s.move_row(-page / 2),
            K::PageDown => s.move_row(page),
            K::PageUp => s.move_row(-page),
            K::Right | K::Down | K::Char('l' | 'j' | 'w') => s.move_row(1),
            K::Left | K::Up | K::Char('h' | 'k' | 'b') => s.move_row(-1),
            K::Home | K::Char('0' | '^' | 'g') => s.move_row(isize::MIN / 2),
            K::End | K::Char('$' | 'G') => s.move_row(isize::MAX / 2),
            K::Enter => self.chart_enter(),
            K::Char('t') if c.times.is_empty() => self.toast(Tone::Info, "Lines need a date along the axis. x picks another column"),
            K::Char('t') if !c.bars && !c.fits => self.toast(Tone::Info, "Bars do not work here: too many points, or values that do not add up. > groups time"),
            K::Char('t') => c.spec.bars = !c.bars,
            K::Char('L') => c.log_scale = !c.log_scale,
            K::Char('a') if spec.y.is_none() || c.single => self.toast(Tone::Info, "Every point is one number already"),
            K::Char('a') => {
                let agg = match spec.agg {
                    Agg::Sum => Agg::Avg,
                    Agg::Avg => Agg::Min,
                    Agg::Min => Agg::Max,
                    Agg::Max | Agg::Count => Agg::Sum,
                };
                self.redraw(Spec { agg, ..spec });
            }
            K::Char(d @ ('<' | '>')) if !c.times.is_empty() => {
                let i = GRAINS.iter().position(|g| *g == c.grain).unwrap_or(0);
                let to = if d == '>' { i + 1 } else { i.wrapping_sub(1) };
                // Finer than this is a wall of dots, or finer than the data.
                let long = |g: chart::Grain| (c.times[c.times.len() - 1] - c.times[0]) / (g.next(0) - g.floor(0)).max(1) > 5000;
                match GRAINS.get(to).filter(|g| d == '>' || !long(**g)) {
                    Some(g) => {
                        let grain = Some(*g);
                        self.redraw(Spec { grain, ..spec });
                    }
                    None => self.toast(Tone::Info, if d == '>' { "A year is the coarsest" } else { "This is as fine as it gets" }),
                }
            }
            K::Char('m') => self.rechart(
                |s, p| {
                    let mut v: Vec<Option<usize>> = chart::measures(s).into_iter().filter(|c| *c != p.x).map(Some).collect();
                    v.push(None);
                    let i = v.iter().position(|y| *y == p.y).map_or(0, |i| (i + 1) % v.len());
                    Some(chart::with_measure(s, p, v[i]))
                },
                "There is no other number in this result",
            ),
            K::Char('x') => self.rechart(
                |s, p| {
                    let v = chart::axes(s);
                    let i = v.iter().position(|x| *x == p.x)?;
                    let x = v[(i + 1) % v.len()];
                    Some(Spec { x, grain: None, split: p.split.filter(|c| *c != x), ..p.clone() })
                },
                "There is no other column to put along the axis",
            ),
            K::Char('s') => self.rechart(
                |s, p| {
                    let v = chart::splits(s, p.x);
                    let split = match p.split.and_then(|c| v.iter().position(|x| *x == c)) {
                        Some(i) => v.get(i + 1).copied(),
                        None if p.split.is_some() => None,
                        None => v.first().copied(),
                    };
                    Some(Spec { split, ..p.clone() })
                },
                "No column here has few enough values to split by",
            ),
            K::Char('v') => {
                let mut plain = Sheet::new("numbers", Kind::Data, s.frame.clone());
                plain.row = s.row;
                g.sheets.push(plain);
            }
            K::Char('y') => {
                let r = s.row;
                let v: Vec<String> = (1..s.frame.fields.len()).filter(|&c| !s.frame.cols[c].is_null(r)).map(|c| s.frame.text(c, r)).collect();
                let v = v.join("\t");
                util::copy(&v);
                self.toast(Tone::Good, format!("Copied {}", util::one_line(&v, 40)));
            }
            K::Char('e') => self.act(Action::Export),
            K::Char('Y') => self.act(Action::CopyTsv),
            K::Esc if self.layout.zoom => self.layout.zoom = false,
            K::Char('u') => self.grid_undo(),
            K::Char('q') | K::Backspace | K::Esc => _ = self.grid_back(),
            _ => {}
        }
    }
}

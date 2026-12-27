//! Short fades that point at what changed. They only recolour what is on screen
//! anyway: nothing waits for them, and the next key ends them.
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;
use std::ops::Range;
use std::time::{Duration, Instant};

/// Long enough to be seen, short enough not to be waited for.
const LONG: Duration = Duration::from_millis(200);
pub const FRAME: Duration = Duration::from_millis(16);

#[derive(Clone, Debug, PartialEq)]
pub enum What {
    /// The price changed its colour, from this one.
    Cost(Color),
    /// New rows arrived in a tab.
    Rows(u64),
    /// The other side of a comparison is on screen.
    Changes,
    /// These parts of a text version were copied.
    Text(Vec<Range<usize>>, u64),
    /// The cell under the cursor was copied, or whole rows.
    Cell,
    CopiedRows,
}

#[derive(Default)]
pub struct Fx {
    live: Vec<(What, Instant)>,
    /// Tab and colour of the last price drawn.
    chip: Option<(u64, Color)>,
}

impl Fx {
    pub fn start(&mut self, w: What) {
        self.live.retain(|x| std::mem::discriminant(&x.0) != std::mem::discriminant(&w));
        self.live.push((w, Instant::now()));
    }

    /// Jumps to the end of everything.
    pub fn skip(&mut self) {
        self.live.clear();
    }

    pub fn tick(&mut self, now: Instant) {
        self.live.retain(|x| now < x.1 + LONG);
    }

    pub fn running(&self) -> bool {
        !self.live.is_empty()
    }

    /// What is left of an effect: 1 at its start, falling to 0.
    pub fn left(&self, f: impl Fn(&What) -> bool) -> f32 {
        self.live.iter().find(|x| f(&x.0)).map_or(0.0, |x| {
            let p = 1.0 - x.1.elapsed().as_secs_f32() / LONG.as_secs_f32();
            p.clamp(0.0, 1.0)
        })
    }

    /// The parts of this text version that were just copied.
    pub fn copied(&self, version: u64) -> (Vec<Range<usize>>, f32) {
        match self.live.iter().find_map(|x| if let What::Text(r, v) = &x.0 { (*v == version).then_some(r) } else { None }) {
            Some(r) => (r.clone(), self.left(|w| matches!(w, What::Text(..)))),
            None => (vec![], 0.0),
        }
    }

    /// The colour to draw a price in, on its way to `to`.
    pub fn chip(&mut self, tab: u64, to: Color, on: bool) -> Color {
        let was = self.chip.replace((tab, to));
        if let Some((_, from)) = was.filter(|w| on && w.0 == tab && w.1 != to) {
            self.start(What::Cost(from));
        }
        let from = self.live.iter().find_map(|x| if let What::Cost(c) = x.0 { Some(c) } else { None });
        from.map_or(to, |from| mix(to, from, self.left(|w| matches!(w, What::Cost(_)))))
    }
}

/// `a` with a share of `b`. Terminals without true colour get plain `a`.
pub fn mix(a: Color, b: Color, share: f32) -> Color {
    let (Color::Rgb(r, g, bl), Color::Rgb(x, y, z)) = (a, b) else { return a };
    let m = |a: u8, b: u8| (f32::from(a) + (f32::from(b) - f32::from(a)) * share.clamp(0.0, 1.0)).round() as u8;
    Color::Rgb(m(r, x), m(g, y), m(bl, z))
}

/// Lights up the background.
pub fn glow(b: &mut Buffer, r: Rect, c: Color, share: f32) {
    let r = r.intersection(b.area);
    for p in r.positions() {
        let bg = mix(b[p].bg, c, share);
        b[p].set_bg(bg);
    }
}

/// Text on its way in, the upper rows ahead of the lower ones. It can be read
/// from the first frame on.
pub fn arrive(b: &mut Buffer, r: Rect, left: f32) {
    let r = r.intersection(b.area);
    for p in r.positions() {
        let late = 0.6 + 0.4 * f32::from(p.y - r.y) / f32::from(r.height.max(1));
        let c = &mut b[p];
        let fg = mix(c.fg, c.bg, left * 0.75 * late);
        c.set_fg(fg);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_blend_and_effects_end() {
        let (a, b) = (Color::Rgb(0, 0, 0), Color::Rgb(200, 100, 50));
        assert_eq!((mix(a, b, 0.0), mix(a, b, 0.5), mix(a, b, 1.0)), (a, Color::Rgb(100, 50, 25), b));
        assert_eq!(mix(Color::Indexed(3), b, 0.5), Color::Indexed(3));
        let mut f = Fx::default();
        // The first price of a tab has nothing to come from.
        assert_eq!(f.chip(1, a, true), a);
        assert_eq!(f.chip(2, b, true), b);
        assert!(!f.running());
        assert_ne!(f.chip(2, a, true), a);
        assert!(f.running());
        f.tick(Instant::now() + LONG);
        assert!(!f.running());
        assert_eq!(f.chip(2, a, true), a);
        f.chip(2, b, false);
        assert!(!f.running());
    }
}

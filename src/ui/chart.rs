//! Draws a sheet that holds a chart: lines in braille dots, bars in eighths of
//! a cell. The reading of one point is always on screen, so no colour has to be
//! told apart by eye alone.
use super::*;
use crate::grid::chart::{Chart, Grain, SERIES, label, ticks};
use crate::grid::sheet::Sheet;
use ratatui::crossterm::event::{KeyCode, KeyModifiers};

const UP: [&str; 9] = [" ", "▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"];
const ACROSS: [&str; 9] = [" ", "▏", "▎", "▍", "▌", "▋", "▊", "▉", "█"];
/// Dots of a braille cell by column and row.
const DOTS: [[u8; 4]; 2] = [[0x01, 0x02, 0x04, 0x40], [0x08, 0x10, 0x20, 0x80]];

/// A number for an axis: short, without needless zeros.
fn short(v: f64) -> String {
    let a = v.abs();
    let (n, unit) = match a {
        _ if a >= 1e12 => (v / 1e12, "T"),
        _ if a >= 1e9 => (v / 1e9, "B"),
        _ if a >= 1e6 => (v / 1e6, "M"),
        _ if a >= 1e3 => (v / 1e3, "k"),
        _ => (v, ""),
    };
    let places = if a > 0.0 && a < 0.1 { 4 } else { 2 };
    format!("{}{unit}", trim(format!("{n:.places$}")))
}

fn trim(s: String) -> String {
    let s = if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.').to_string() } else { s };
    if s == "-0" { "0".into() } else { s }
}

/// A number to be read, with its thousands apart.
fn full(v: f64) -> String {
    let a = v.abs();
    if a >= 1e15 {
        return format!("{v:.3e}");
    }
    let s = if a >= 1000.0 { format!("{a:.0}") } else if a > 0.0 && a < 0.1 { format!("{a:.5}") } else { format!("{a:.2}") };
    let (whole, part) = s.split_once('.').unwrap_or((&s, ""));
    let whole = util::count(whole.parse().unwrap_or(0));
    trim(format!("{}{whole}{}{part}", if v < 0.0 { "-" } else { "" }, if part.is_empty() { "" } else { "." }))
}

pub fn draw(b: &mut Buffer, r: Rect, app: &mut App, focused: bool) {
    let t = app.theme;
    let hover = app.pointer.hover.filter(|_| app.overlay.is_none());
    let zoomed = app.layout.zoom && app.focus == Focus::Results;
    let can_zoom = app.q().is_some();
    let mut hits = vec![];
    let Some(g) = app.grid() else { return };
    let s = g.top();
    let show_zoom = can_zoom && r.height > 7 && r.width >= 50;
    let zlbl = if zoomed { " ↙ Split z " } else { " ↗ Full z " };
    let zw = width(zlbl) as u16;
    let sheet_r = if show_zoom {
        // Reserve top-right zoom pill room so `reading()` never collides with `↗ Full z`.
        r
    } else {
        r
    };
    draw_sheet(b, sheet_r, &t, s, hover, focused, false, &mut hits);
    if show_zoom {
        let zx = r.right().saturating_sub(zw + 1);
        let zy = r.y;
        let zst = if zoomed { t.bold(t.pill_fg).bg(t.accent2) } else { t.s(t.dim).bg(t.raised) };
        // Clear 1-col margin left of pill so reading text never collides visually.
        if zx > r.x {
            put(b, zx - 1, zy, 1, " ", t.s(t.dim).bg(t.panel));
        }
        put(b, zx, zy, zw, zlbl, zst);
        hits.push((Rect { x: zx, y: zy, width: zw, height: 1 }, Hit::ZoomPane(Focus::Results)));
    }
    app.pointer.hits.extend(hits);
}

/// Signed log10 mapping: handles 0 and negative values cleanly while
/// compressing heavy-tailed orders-of-magnitude metrics.
#[inline]
fn log_map(v: f64) -> f64 {
    if v == 0.0 { 0.0 } else { v.signum() * (1.0 + v.abs()).log10() }
}

/// Decade ticks (`0, 10, 100, 1k, ...`) spanning `lo..hi` for log-scale axes.
fn log_ticks(lo: f64, hi: f64, max_n: usize) -> Vec<f64> {
    // A sum may be infinite: that is two billion decades.
    let (lo, hi) = (lo.max(f64::MIN), hi.min(f64::MAX));
    let mut out = vec![];
    if lo < 0.0 {
        let max_neg = ((-lo).log10().ceil() as i32).min(308);
        for p in (0..=max_neg).rev() {
            out.push(-10f64.powi(p));
        }
    }
    if lo <= 0.0 {
        out.push(0.0);
    }
    if hi > 0.0 {
        let start = if lo > 1.0 { lo.log10().floor() as i32 } else { 0 };
        let end = (hi.log10().ceil() as i32).min(308);
        for p in start..=end {
            let v = 10f64.powi(p);
            if v >= lo * 0.999 || out.is_empty() {
                out.push(v);
            }
        }
    }
    if out.len() < 2 {
        out = vec![lo, hi.max(lo + 1.0)];
    }
    while out.len() > max_n.max(2) + 1 {
        let last = *out.last().unwrap();
        out = out.into_iter().step_by(2).collect();
        if out.last().copied() != Some(last) {
            out.push(last);
        }
    }
    out
}

/// Renders a chart sheet into `r`. When `compact` is true (dashboard cards and
/// Widget Studio preview), the bottom shortcut footer is omitted to give the
/// plot maximum space, and very tiny cards fall back to a one-line reading.
#[allow(clippy::too_many_arguments)]
pub fn draw_sheet(b: &mut Buffer, r: Rect, t: &Theme, s: &mut Sheet, hover: Option<(u16, u16)>, focused: bool, compact: bool, hits: &mut Vec<(Rect, Hit)>) {
    if r.width < 22 || r.height < 2 {
        return;
    }
    let Some(mut c) = s.chart.take() else { return };
    let n = c.width(s);
    let other = c.other;
    let color = |i: usize| if n == 1 { t.accent } else if other && i + 1 == n { t.dim } else { t.series[i % SERIES] };
    if r.height < 5 || r.width < 30 {
        if compact {
            let at = s.row.min(s.rows.len().saturating_sub(1));
            reading(b, Rect { height: 1, ..r }, t, s, &c, n, &color, at);
        } else {
            put(b, r.x + 2, r.y, r.width.saturating_sub(2), "No room for a chart here. z makes the pane larger", t.s(t.dim));
        }
        s.chart = Some(c);
        return;
    }
    let foot = u16::from(!compact && r.height > 7);
    let pad = if compact { 1 } else { 2 };
    let body = Rect { x: r.x + pad, y: r.y + 1, width: r.width.saturating_sub(pad + 1), height: r.height - 1 - foot };
    let at = if c.times.is_empty() {
        across(b, body, t, s, &c, n, &color, hover, hits)
    } else {
        over_time(b, body, t, s, &mut c, n, &color, hover, hits)
    };
    reading(b, Rect { height: 1, ..r }, t, s, &c, n, &color, at);
    if foot > 0 {
        controls(b, Rect { y: r.bottom() - 1, height: 1, ..r }, t, &c, focused, hits);
    }
    s.chart = Some(c);
}

fn value(s: &Sheet, series: usize, point: usize) -> Option<f64> {
    // Infinity has no height.
    s.frame.cols[1 + series].num(*s.rows.get(point)? as usize).filter(|v| v.is_finite())
}

fn write(s: &Sheet, v: f64) -> String {
    s.frame.fields[1].unit.write(v).unwrap_or_else(|| full(v))
}

/// What the point under the pointer or cursor says, for every series.
#[allow(clippy::too_many_arguments)]
fn reading(b: &mut Buffer, r: Rect, t: &Theme, s: &Sheet, c: &Chart, n: usize, color: &dyn Fn(usize) -> Color, at: usize) {
    let mut right = r.right() - 1;
    let what = if c.times.is_empty() { "a value" } else { "a date" };
    if c.skipped > 0 && r.width > 70 {
        right = put_right(b, r.x + 30, right, r.y, &format!("{} rows without {what} are left out", util::count(c.skipped as u64)), t.s(t.warn)).saturating_sub(2);
    }
    let name = match c.times.get(at) {
        Some(&x) => label(x, c.grain, true),
        None => {
            let row_idx = s.rows.get(at).map_or(0, |&r| r as usize);
            if s.frame.cols[0].is_null(row_idx) {
                "null".into()
            } else {
                util::one_line(&s.frame.text(0, row_idx), 40)
            }
        }
    };
    let mut x = put(b, r.x + 2, r.y, right - r.x - 2, &name, t.bold(t.text)) + 2;
    if c.log_scale && x + 6 < right {
        x = put(b, x, r.y, right.saturating_sub(x), " log ", t.bold(t.bg).bg(t.accent2)) + 2;
    }
    if n == 1 {
        let v = value(s, 0, at);
        x = put(b, x, r.y, right.saturating_sub(x), &v.map_or("nothing".into(), |v| write(s, v)), t.bold(t.accent)) + 2;
        let last = at + 1 == c.times.len();
        let part = !c.times.is_empty() && (c.partial.0 && at == 0 || c.partial.1 && last);
        let note = if part {
            format!("only a part of this {}", c.grain.name())
        } else if let (false, Some(v), Some(p)) = (c.times.is_empty() || at == 0, v, value(s, 0, at.saturating_sub(1)).filter(|p| *p > 0.0)) {
            let d = (v - p) / p * 100.0;
            let sign = if d < 0.0 { "−" } else { "+" };
            format!("{sign}{}% on the {} before", trim(format!("{:.1}", d.abs())), c.grain.name())
        } else if c.times.is_empty() && c.spec.agg.adds() {
            let all: f64 = (0..s.rows.len()).filter_map(|i| value(s, 0, i)).sum();
            v.filter(|_| all > 0.0).map_or(String::new(), |v| format!("{}% of all", trim(format!("{:.1}", v / all * 100.0))))
        } else {
            String::new()
        };
        put(b, x, r.y, right.saturating_sub(x), &note, t.s(t.dim));
        return;
    }
    // Names and values give way together, never one series before another.
    let parts = |cap: usize, long: bool| -> Vec<(String, String)> {
        (0..n).map(|i| (util::fit(&s.frame.fields[1 + i].name, cap), value(s, i, at).map_or("–".into(), |v| if long { write(s, v) } else { short(v) }))).collect()
    };
    let size = |v: &[(String, String)]| v.iter().map(|p| width(&p.0) + width(&p.1) + 5).sum::<usize>();
    let room = right.saturating_sub(x) as usize;
    let p = [(24, true), (16, true), (16, false), (10, false), (6, false)].into_iter().map(|(cap, long)| parts(cap, long)).find(|p| size(p) <= room).unwrap_or_else(|| parts(4, false));
    for (i, (name, v)) in p.iter().enumerate() {
        x = runs(b, x, r.y, right, &[("● ", t.s(color(i))), (name, t.s(t.dim)), (" ", Style::new()), (v, t.bold(t.text)), ("  ", Style::new())]);
    }
}

fn controls(b: &mut Buffer, r: Rect, t: &Theme, c: &Chart, focused: bool, hits: &mut Vec<(Rect, Hit)>) {
    let key = t.s(if focused { t.accent } else { t.dim });
    let mut v: Vec<(char, String)> = vec![];
    let y = c.names.1.clone();
    v.push(('m', if c.spec.y.is_none() { "number of rows".into() } else { y }));
    if !c.single && c.spec.y.is_some() {
        v.push(('a', c.spec.agg.name().into()));
    }
    v.push(('x', format!("by {}", c.names.0)));
    v.push(('s', c.names.2.as_ref().map_or("split".into(), |n| format!("split by {n}"))));
    if !c.times.is_empty() {
        v.push(('<', "finer".into()));
        v.push(('>', format!("coarser than {}s", c.grain.name())));
        v.push(('t', if c.bars { "as a line" } else { "as bars" }.into()));
    }
    v.push(('L', if c.log_scale { "linear".into() } else { "log".into() }));
    v.push(('v', "numbers".into()));
    // Right-aligned quick action pills: Back to Grid, Pin to Dashboard, Export.
    let mut right = r.right().saturating_sub(1);
    let pills: &[(&str, Hit)] = &[
        (" ← Grid q ", Hit::PaneKey(Focus::Results, 'q')),
        (" Export e ", Hit::Do(crate::app::Action::Export)),
        (" ⊞ Pin ", Hit::Do(crate::app::Action::PinToDashboard)),
    ];
    for (lbl, hit) in pills {
        let pw = width(lbl) as u16;
        if right < r.x + pw + 24 {
            break;
        }
        let px = right - pw;
        put(b, px, r.y, pw, lbl, t.s(t.dim).bg(t.raised));
        hits.push((Rect { x: px, y: r.y, width: pw, height: 1 }, hit.clone()));
        right = px.saturating_sub(1);
    }
    let mut x = r.x + 2;
    for (k, l) in v {
        let l = util::fit(&l, 26);
        let w = width(&l) as u16 + 2;
        if x + w >= right {
            break;
        }
        runs(b, x, r.y, right, &[(&k.to_string(), key), (" ", Style::new()), (&l, t.s(t.dim))]);
        hits.push((Rect { x, y: r.y, width: w, height: 1 }, Hit::Press(KeyCode::Char(k), KeyModifiers::NONE)));
        x += w + 2;
    }
}

/// Names of points in time below the plot, at the starts of days, months or
/// whatever leaves enough room.
fn time_axis(b: &mut Buffer, r: Rect, t: &Theme, c: &Chart, at: &dyn Fn(usize) -> u16) {
    use Grain::*;
    // Points that begin a period. One more than there are columns shows that
    // their names do not fit, and saves going through all of many points.
    let marks = |g: Grain| -> Vec<usize> {
        let most = r.width as usize + 1;
        if g <= c.grain {
            return (0..c.times.len().min(most)).collect();
        }
        let after = |i: usize| c.times.partition_point(|&x| x < g.next(g.floor(c.times[i])));
        let first = if g.floor(c.times[0]) == c.times[0] { 0 } else { after(0) };
        let there = |i: usize| Some(i).filter(|&i| i < c.times.len());
        std::iter::successors(there(first), |&i| there(after(i))).take(most).collect()
    };
    let text = |g: Grain, i: usize, before: Option<usize>| {
        let x = c.times[i];
        let year = |b: usize| Year.floor(c.times[b]) != Year.floor(x);
        match g {
            Minute | Hour if before.is_none_or(|b| Day.floor(c.times[b]) != Day.floor(x)) => label(x, Day, false),
            Month | Quarter if before.is_none_or(year) => format!("{} {}", label(x, g, false), label(x, Year, false)),
            _ => label(x, g, false),
        }
    };
    let fits = |g: Grain| {
        let m = marks(g);
        !m.is_empty() && m.windows(2).enumerate().all(|(k, w)| at(w[0]) + width(&text(g, w[0], k.checked_sub(1).map(|k| m[k]))) as u16 + 2 <= at(w[1]))
    };
    let g = [Minute, Hour, Day, Week, Month, Quarter, Year].into_iter().filter(|g| *g >= c.grain).find(|g| fits(*g));
    let m = g.map_or(vec![0, c.times.len() - 1], marks);
    let g = g.unwrap_or(c.grain);
    let mut end = r.x;
    for (k, &i) in m.iter().enumerate() {
        let s = text(g, i, k.checked_sub(1).map(|k| m[k]));
        let w = width(&s) as u16;
        // The last name may start a little earlier, so that it is complete.
        let x = at(i).min(r.right().saturating_sub(w));
        if x >= end {
            end = put(b, x, r.y, w, &s, t.s(t.dim)) + 1;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn over_time(b: &mut Buffer, r: Rect, t: &Theme, s: &mut Sheet, c: &mut Chart, n: usize, color: &dyn Fn(usize) -> Color, hover: Option<(u16, u16)>, hits: &mut Vec<(Rect, Hit)>) -> usize {
    let len = c.times.len();
    // One step of the wheel is one point.
    (s.top, s.page) = (s.row, 1);
    let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
    for v in (0..len).flat_map(|p| (0..n).map(move |i| (i, p))).filter_map(|(i, p)| value(s, i, p)) {
        (lo, hi) = (lo.min(v), hi.max(v));
    }
    let (lo, hi) = if lo > hi { (0.0, 1.0) } else { (lo, hi) };
    let slots = {
        let (mut k, mut x) = (1usize, c.times[0]);
        while x < c.times[len - 1] && k <= r.width as usize {
            x = c.grain.next(x);
            k += 1;
        }
        k
    };
    // Bars need a place each, and only parts of a whole can stand on each other.
    c.fits = slots + 8 <= r.width as usize && (n == 1 || lo >= 0.0 && c.spec.agg.adds());
    c.bars = c.fits && (c.spec.bars || len < 3);
    let stack = |p: usize| (0..n).filter_map(|i| value(s, i, p)).sum::<f64>();
    let hi = if c.bars && n > 1 { (0..len).map(stack).fold(0.0, f64::max) } else { hi };
    // Heights are compared, so bars and sums start at zero.
    let zero = c.bars || c.spec.agg.adds() || lo < hi * 0.4;
    let (lo, hi) = if zero { (lo.min(0.0), hi.max(0.0)) } else { (lo, hi) };
    let hi = if hi > lo { hi } else { lo + 1.0 };
    let h = r.height - 1;
    let marks = if c.log_scale {
        log_ticks(lo, hi, (h / 3).clamp(2, 6) as usize)
    } else {
        ticks(lo, hi, (h / 3).clamp(1, 6) as usize)
    };
    let (lo, hi) = (marks[0], marks[marks.len() - 1]);
    let map_y = |v: f64| if c.log_scale { log_map(v) } else { v };
    let (mlo, mhi) = (map_y(lo), map_y(hi));
    let mspan = (mhi - mlo).max(1e-9);
    let names: Vec<String> = marks.iter().map(|m| s.frame.fields[1].unit.write(*m).unwrap_or_else(|| short(*m))).collect();
    let gutter = names.iter().map(|n| width(n)).max().unwrap_or(0) as u16 + 1;
    let plot = Rect { x: r.x + gutter, y: r.y, width: r.width - gutter, height: h };
    let (w, dots) = (plot.width as usize, h as usize * 4);
    let level = |v: f64| (((1.0 - (map_y(v) - mlo) / mspan) * (dots - 1) as f64).round() as usize).min(dots - 1);
    for (m, name) in marks.iter().zip(&names) {
        let y = plot.y + (level(*m) / 4) as u16;
        put_right(b, r.x, plot.x - 1, y, name, t.s(t.dim));
        put(b, plot.x, y, plot.width, &"─".repeat(w), t.s(t.border));
    }

    let slot = (w / slots).max(1);
    let wide = (slot - usize::from(slot > 1)).min(14);
    let nth: Vec<usize> = if c.bars {
        let (mut k, mut x) = (0, c.times[0]);
        c.times.iter().map(|&t| { while x < t { x = c.grain.next(x); k += 1; } k }).collect()
    } else {
        vec![]
    };
    let span = (c.times[len - 1] - c.times[0]).max(1) as f64;
    let dot = |p: usize| if len == 1 { w } else { ((c.times[p] - c.times[0]) as f64 / span * (w * 2 - 1) as f64).round() as usize };
    let column = |p: usize| plot.x + if c.bars { (nth[p] * slot + (slot - wide) / 2) as u16 } else { (dot(p) / 2) as u16 };
    let near = |x: u16| {
        let k = |p: usize| if c.bars { plot.x + (nth[p] * slot + slot / 2) as u16 } else { column(p) };
        let (mut i, mut past) = (0, len);
        while i < past {
            let mid = (i + past) / 2;
            if k(mid) < x { i = mid + 1 } else { past = mid }
        }
        if i == 0 || (i < len && k(i) - x <= x - k(i - 1)) { i.min(len - 1) } else { i - 1 }
    };
    let at = hover.filter(|&(x, y)| plot.contains((x, y).into())).map_or(s.row.min(len - 1), |(x, _)| near(x));
    let spot = Rect { x: column(at), width: if c.bars { wide as u16 } else { 1 }, ..plot };
    tint(b, spot, t.raised);

    if c.bars {
        let unit = h as f64 * 8.0;
        let y8 = |v: f64| ((map_y(v) - mlo) / mspan * unit).round() as i64;
        for p in 0..len {
            let mut from = 0.0;
            let parts: Vec<(i64, i64, Color)> = (0..n).filter_map(|i| {
                let v = value(s, i, p)?;
                let (a, z) = (y8(from), y8(from + v));
                from += v;
                // The smallest amount is still more than nothing.
                let z = if z == a && v != 0.0 { a + v.signum() as i64 } else { z };
                Some((a.min(z), a.max(z), color(i)))
            }).collect();
            for row in 0..i64::from(h) {
                let (st, k) = cell(&parts, row * 8, if p == at { t.raised } else { t.panel });
                if let Some(st) = st {
                    put(b, column(p), plot.bottom() - 1 - row as u16, wide as u16, &UP[k].repeat(wide), st);
                }
            }
        }
    } else {
        let mut ink = vec![(0u8, 0usize); w * h as usize];
        // One dot is hard to see in many fonts, but many thick lines run together.
        let thick = usize::from(n == 1 || len <= w);
        // The most important series comes first, so it is drawn last.
        for i in (0..n).rev() {
            let points = (0..len).filter_map(|p| {
                let to = (dot(p).min(w * 2 - 1) as i64, level(value(s, i, p)?) as i64);
                // A period that is not over looks like a fall, so it is faint.
                Some((to, p > 0 && (c.partial.1 && p + 1 == len || c.partial.0 && p == 1)))
            });
            trace(points, |a, z, part| {
                line(a, z, |x, y| {
                    for y in [y as usize, (y as usize + thick).min(dots - 1)] {
                        let e = &mut ink[y / 4 * w + x as usize / 2];
                        *e = (e.0 | DOTS[x as usize % 2][y % 4], if part { usize::MAX } else { i });
                    }
                });
            });
        }
        let floor = level(lo.max(0.0).min(hi)) / 4;
        for x in 0..w {
            let top = (0..h as usize).find(|y| ink[y * w + x].0 > 0);
            for y in 0..h as usize {
                let (cx, cy) = (plot.x + x as u16, plot.y + y as u16);
                let (bits, i) = ink[y * w + x];
                if bits > 0 {
                    let ch = char::from_u32(0x2800 + u32::from(bits)).unwrap_or(' ');
                    put(b, cx, cy, 1, ch.encode_utf8(&mut [0; 4]), t.s(if i == usize::MAX { t.faint } else { color(i) }));
                }
                // A light area below a single line shows the amount.
                if n == 1 && zero && lo >= 0.0 && top.is_some_and(|a| y > a) && y <= floor && cx != spot.x {
                    tint(b, Rect { x: cx, y: cy, width: 1, height: 1 }, t.line);
                }
            }
        }
        for i in (0..n).rev() {
            if let Some(v) = value(s, i, at) {
                put(b, column(at), plot.y + (level(v) / 4) as u16, 1, "●", t.bold(color(i)));
            }
        }
    }
    for x in plot.x..plot.right() {
        hits.push((Rect { x, y: plot.y, width: 1, height: plot.height }, Hit::Point(near(x))));
    }
    if let Some((hx, hy)) = hover.filter(|&(x, y)| plot.contains((x, y).into())) {
        let anchor_y = if n == 1 {
            value(s, 0, at).map_or(hy, |v| plot.y + (level(v) / 4) as u16)
        } else {
            hy
        };
        let nearest_series = if n > 1 {
            (0..n)
                .filter_map(|i| {
                    let v = value(s, i, at)?;
                    let py = plot.y + (level(v) / 4) as u16;
                    Some((i, py.abs_diff(hy)))
                })
                .min_by_key(|&(_, d)| d)
                .map(|(i, _)| i)
        } else {
            None
        };
        let anchor_x = if c.bars {
            column(at) + (wide as u16) / 2
        } else {
            column(at)
        };
        let _ = hx;
        draw_hover_tooltip(b, plot, t, s, c, n, color, at, anchor_x, anchor_y, nearest_series, true);
    }
    time_axis(b, Rect { y: r.bottom() - 1, height: 1, ..plot }, t, c, &column);
    at
}

/// How a cell that starts at `from` is filled by parts that lie end to end:
/// its style and the eighths of the first colour.
fn cell(parts: &[(i64, i64, Color)], from: i64, ground: Color) -> (Option<Style>, usize) {
    let share = |p: &&(i64, i64, Color)| p.1.min(from + 8) - p.0.max(from);
    let here: Vec<&(i64, i64, Color)> = parts.iter().filter(|p| share(p) > 0).collect();
    let (Some(&&(a, _, first)), Some(&&(_, end, _))) = (here.first(), here.last()) else { return (None, 0) };
    if a > from {
        // Starts inside the cell: what is drawn is the empty part before it.
        return (Some(Style::new().fg(ground).bg(first)), (a - from) as usize);
    }
    let main = here.iter().copied().max_by_key(share).map_or(first, |p| p.2);
    if end < from + 8 {
        // A cell has two colours, and the height matters more than a sliver.
        return (Some(Style::new().fg(main).bg(ground)), (end - from) as usize);
    }
    let next = here.get(1).map_or(ground, |p| p.2);
    (Some(Style::new().fg(first).bg(next)), share(&here[0]) as usize)
}

/// Joins points with lines. `true` marks a point whose line is kept apart. Of
/// many points one above the other only the span is drawn, not each way back.
fn trace(points: impl Iterator<Item = ((i64, i64), bool)>, mut draw: impl FnMut((i64, i64), (i64, i64), bool)) {
    let mut last: Option<(i64, i64)> = None;
    let mut span = (0, 0);
    for (to, part) in points {
        if let Some((x, _)) = last {
            if x == to.0 && !part {
                span = (span.0.min(to.1), span.1.max(to.1));
                last = Some(to);
                continue;
            }
            draw((x, span.0), (x, span.1), false);
        }
        draw(last.unwrap_or(to), to, part);
        (span, last) = ((to.1, to.1), Some(to));
    }
    if let Some((x, _)) = last.filter(|_| span.0 < span.1) {
        draw((x, span.0), (x, span.1), false);
    }
}

fn line(a: (i64, i64), z: (i64, i64), mut f: impl FnMut(i64, i64)) {
    let (dx, dy) = ((z.0 - a.0).abs(), -(z.1 - a.1).abs());
    let (sx, sy) = ((z.0 - a.0).signum(), (z.1 - a.1).signum());
    let ((mut x, mut y), mut e) = (a, dx + dy);
    loop {
        f(x, y);
        if (x, y) == z {
            return;
        }
        let d = 2 * e;
        if d >= dy {
            e += dy;
            x += sx;
        }
        if d <= dx {
            e += dx;
            y += sy;
        }
    }
}

/// Categories, one below the other.
#[allow(clippy::too_many_arguments)]
fn across(b: &mut Buffer, r: Rect, t: &Theme, s: &mut Sheet, c: &Chart, n: usize, color: &dyn Fn(usize) -> Color, hover: Option<(u16, u16)>, hits: &mut Vec<(Rect, Hit)>) -> usize {
    let log_scale = c.log_scale;
    let len = s.rows.len();
    let step = if len * 2 <= r.height as usize { 2 } else { 1 };
    // Air below the reading, when there is enough of it.
    let r = if step == 2 { Rect { y: r.y + 1, height: r.height - 1, ..r } } else { r };
    let page = (r.height as usize).div_ceil(step);
    s.page = page;
    s.row = s.row.min(len.saturating_sub(1));
    s.top = s.top.max((s.row + 1).saturating_sub(page)).min(s.row).min(len.saturating_sub(page));
    let total = |p: usize| (0..n).filter_map(|i| value(s, i, p)).fold(None, |a: Option<f64>, v| Some(a.unwrap_or(0.0) + v));
    let (lo, hi) = (0..len).filter_map(total).fold((0.0f64, 0.0f64), |a, v| (a.0.min(v), a.1.max(v)));
    let split = n > 1 && (0..len).all(|p| (0..n).all(|i| value(s, i, p).is_none_or(|v| v >= 0.0)));
    let shown = s.top..(s.top + page).min(len);
    let name = |p: usize| if s.frame.cols[0].is_null(s.rows[p] as usize) { "null".into() } else { util::one_line(&s.frame.text(0, s.rows[p] as usize), 60) };
    let (names, values): (Vec<String>, Vec<String>) = shown.clone().map(|p| (name(p), total(p).map_or("–".into(), |v| write(s, v)))).unzip();
    let nw = names.iter().map(|n| width(n)).max().unwrap_or(0).min(r.width as usize / 3) as u16;
    let vw = values.iter().map(|v| width(v)).max().unwrap_or(0) as u16;
    let room = r.width.saturating_sub(nw + vw + 3).max(1);
    let left = r.x + nw + 1;
    let map_x = |v: f64| if log_scale { log_map(v) } else { v };
    let (mlo, mhi) = (map_x(lo), map_x(hi));
    let x8 = |v: f64| if mhi > mlo { ((map_x(v) - mlo) / (mhi - mlo) * f64::from(room) * 8.0).round() as i64 } else { 0 };
    let hovered_pt = hover
        .filter(|&(x, y)| r.contains((x, y).into()))
        .and_then(|(x, y)| {
            let p = s.top + (y - r.y) as usize / step;
            (p < shown.end).then_some((p, x, y))
        });
    let at = hovered_pt.map_or(s.row, |(p, _, _)| p);
    for (k, p) in shown.enumerate() {
        let y = r.y + (k * step) as u16;
        let here = p == at;
        let row = Rect { x: r.x - 1, y, width: r.width, height: 1 };
        if here {
            fill(b, row, t.raised);
        }
        let ground = if here { t.raised } else { t.panel };
        put_right(b, r.x, r.x + nw, y, &util::fit(&names[k], nw as usize), if here { t.bold(t.text) } else { t.s(t.text) });
        let mut from = 0.0;
        let mut part = |v: f64, c: Color| {
            let (a, z) = (x8(from), x8(from + v));
            from += v;
            let z = if z == a && v != 0.0 { a + v.signum() as i64 } else { z };
            (a.min(z), a.max(z), c)
        };
        let parts: Vec<(i64, i64, Color)> = if split { (0..n).filter_map(|i| Some(part(value(s, i, p)?, color(i)))).collect() } else { total(p).map(|v| part(v, t.accent)).into_iter().collect() };
        let mut end = left + (x8(0.0) / 8) as u16;
        for x in 0..room {
            let (st, eighths) = cell(&parts, i64::from(x) * 8, ground);
            if let Some(st) = st {
                put(b, left + x, y, 1, ACROSS[eighths], st);
                end = end.max(left + x + 1);
            }
        }
        put(b, end + 1, y, (r.right()).saturating_sub(end + 1), &values[k], t.s(if here { t.text } else { t.dim }));
        hits.push((Rect { height: step as u16, ..row }, Hit::Point(p)));
    }
    if len > page {
        scrollbar(b, Rect { x: r.x, width: r.width + 1, ..r }, t, s.top, len);
    }
    if let Some((p, hx, hy)) = hovered_pt {
        draw_hover_tooltip(b, r, t, s, c, n, color, p, hx, hy, None, false);
    }
    at
}

/// Floating tooltip card anchored next to the hovered data point, showing exact
/// formatted value(s), period-over-period delta or share of total, and series
/// breakdown without clipping out of the plot area.
#[allow(clippy::too_many_arguments)]
fn draw_hover_tooltip(
    b: &mut Buffer,
    bounds: Rect,
    t: &Theme,
    s: &Sheet,
    c: &Chart,
    n: usize,
    color: &dyn Fn(usize) -> Color,
    at: usize,
    anchor_x: u16,
    anchor_y: u16,
    nearest_series: Option<usize>,
    time_chart: bool,
) {
    if bounds.width < 24 || bounds.height < 4 {
        return;
    }

    let x_label = match c.times.get(at) {
        Some(&x) => label(x, c.grain, true),
        None if s.frame.cols[0].is_null(s.rows.get(at).map_or(0, |r| *r as usize)) => "null".into(),
        None => util::one_line(&s.frame.text(0, s.rows.get(at).map_or(0, |r| *r as usize)), 28),
    };

    // Build tooltip lines: `(dot_color_opt, left_label, right_value, highlight, extra_note_opt)`.
    struct TipRow {
        dot: Option<Color>,
        label: String,
        val: String,
        note: Option<(String, Color)>,
        bold: bool,
    }

    let mut rows: Vec<TipRow> = Vec::new();
    if n == 1 {
        let v = value(s, 0, at);
        let val_s = v.map_or_else(|| "–".into(), |v| write(s, v));
        let metric_name = if c.spec.y.is_none() { "rows".into() } else { util::fit(&c.names.1, 18) };
        let note = if time_chart {
            let last = at + 1 == c.times.len();
            let part = c.partial.0 && at == 0 || c.partial.1 && last;
            if part {
                Some(("partial".into(), t.warn))
            } else if let (Some(cur), Some(prev)) = (v, (at > 0).then(|| value(s, 0, at - 1)).flatten().filter(|p| *p > 0.0)) {
                let d = (cur - prev) / prev * 100.0;
                let sign = if d < 0.0 { "−" } else { "+" };
                let col = if d < 0.0 { t.bad } else { t.good };
                Some((format!("{sign}{}%", trim(format!("{:.1}", d.abs()))), col))
            } else {
                None
            }
        } else if c.spec.agg.adds() {
            let all: f64 = (0..s.rows.len()).filter_map(|i| value(s, 0, i)).sum();
            v.filter(|_| all > 0.0)
                .map(|cur| (format!("{}% of total", trim(format!("{:.1}", cur / all * 100.0))), t.dim))
        } else {
            None
        };
        rows.push(TipRow { dot: Some(color(0)), label: metric_name, val: val_s, note, bold: true });
    } else {
        let max_rows = (bounds.height.saturating_sub(3) as usize).clamp(2, 6);
        for i in 0..n.min(max_rows) {
            let sname = util::fit(&s.frame.fields[1 + i].name, 16);
            let val_s = value(s, i, at).map_or_else(|| "–".into(), |v| write(s, v));
            rows.push(TipRow {
                dot: Some(color(i)),
                label: sname,
                val: val_s,
                note: None,
                bold: nearest_series == Some(i),
            });
        }
        if n > max_rows {
            rows.push(TipRow {
                dot: None,
                label: format!("+{} more", n - max_rows),
                val: String::new(),
                note: None,
                bold: false,
            });
        }
        if c.spec.agg.adds() && (c.bars || !time_chart) {
            let sum: f64 = (0..n).filter_map(|i| value(s, i, at)).sum();
            rows.push(TipRow {
                dot: None,
                label: "Total".into(),
                val: write(s, sum),
                note: None,
                bold: true,
            });
        }
    }

    let hdr_w = width(&x_label);
    let body_w = rows
        .iter()
        .map(|row| {
            let dot_w = if row.dot.is_some() { 2 } else { 0 };
            let note_w = row.note.as_ref().map_or(0, |(s, _)| width(s) + 2);
            let gap = if row.val.is_empty() { 0 } else { 2 };
            dot_w + width(&row.label) + gap + width(&row.val) + note_w
        })
        .max()
        .unwrap_or(10);
    let card_w = ((hdr_w.max(body_w) + 5) as u16).max(16).min(bounds.width.saturating_sub(2).min(46));
    let card_h = (rows.len() as u16 + 1).min(bounds.height);
    if card_h < 2 || card_w < 12 {
        return;
    }

    // Place horizontally: prefer right of the hovered point, flip left if near right edge.
    let x = if anchor_x + 2 + card_w <= bounds.right() {
        anchor_x + 2
    } else if anchor_x.saturating_sub(1) >= bounds.x + card_w {
        anchor_x.saturating_sub(1 + card_w)
    } else {
        bounds.right().saturating_sub(card_w).max(bounds.x)
    };

    // Place vertically: on horizontal bars avoid covering the hovered row; on time charts align with the dot.
    let y = if !time_chart {
        if anchor_y + 1 + card_h <= bounds.bottom() {
            anchor_y + 1
        } else if anchor_y >= bounds.y + card_h {
            anchor_y - card_h
        } else {
            bounds.y
        }
    } else {
        anchor_y
            .saturating_sub(card_h / 2)
            .max(bounds.y).min(bounds.bottom().saturating_sub(card_h))
    };

    let card = Rect { x, y, width: card_w, height: card_h };
    fill(b, card, t.raised);
    for row_i in 0..card.height {
        put(b, card.x, card.y + row_i, 1, "▎", t.s(t.accent).bg(t.raised));
    }

    let inner_x = card.x + 2;
    let inner_right = card.right().saturating_sub(1);
    let inner_w = inner_right.saturating_sub(inner_x);

    // Header: date / category label
    put(b, inner_x, card.y, inner_w, &util::fit(&x_label, inner_w as usize), t.bold(t.text).bg(t.raised));

    // Value rows
    for (idx, row) in rows.iter().take((card.height - 1) as usize).enumerate() {
        let ry = card.y + 1 + idx as u16;
        let mut cx = inner_x;
        if let Some(dc) = row.dot {
            cx = put(b, cx, ry, 2, "● ", t.s(dc).bg(t.raised));
        }
        let mut right_edge = inner_right;
        if let Some((note_s, note_col)) = &row.note {
            let nw = width(note_s) as u16;
            if right_edge > cx + nw + 4 {
                right_edge = put_right(b, cx, right_edge, ry, note_s, t.s(*note_col).bg(t.raised)).saturating_sub(1);
            }
        }
        if !row.val.is_empty() {
            let vst = if row.bold { t.bold(t.accent).bg(t.raised) } else { t.s(t.text).bg(t.raised) };
            right_edge = put_right(b, cx, right_edge, ry, &row.val, vst).saturating_sub(1);
        }
        let room = right_edge.saturating_sub(cx);
        if room > 0 {
            let lst = if row.bold && n > 1 { t.bold(t.text).bg(t.raised) } else { t.s(t.dim).bg(t.raised) };
            put(b, cx, ry, room, &util::fit(&row.label, room as usize), lst);
        }
    }
}

impl Chart {
    /// Number of series.
    fn width(&self, s: &Sheet) -> usize {
        s.frame.fields.len() - 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// These counted decades up to two billion, for every frame.
    #[test]
    fn an_infinite_value_has_an_axis_too() {
        for (lo, hi) in [(0.0, f64::INFINITY), (f64::NEG_INFINITY, 5.0), (7.0, f64::INFINITY), (f64::NEG_INFINITY, f64::INFINITY)] {
            let v = log_ticks(lo, hi, 4);
            assert!((2..=5).contains(&v.len()) && v.iter().all(|x| x.is_finite()), "{v:?}");
        }
        assert_eq!(log_ticks(0.0, 1000.0, 6), [0.0, 1.0, 10.0, 100.0, 1000.0]);
    }

    /// Ten thousand points on 300 columns: the shortcut leaves the same dots.
    #[test]
    fn crowded_lines_look_as_if_every_point_was_drawn() {
        for n in [1i64, 2, 40, 300, 10_000] {
            let points: Vec<_> = (0..n).map(|p| ((p * 299 / n.max(2), (p * p * 7919 + p * 31) % 180), p == n - 1 && n % 3 == 1)).collect();
            let (mut all, mut few, mut lines) = (std::collections::HashSet::new(), std::collections::HashSet::new(), 0);
            let mut last = None;
            for &(to, _) in &points {
                line(last.unwrap_or(to), to, |x, y| _ = all.insert((x, y)));
                last = Some(to);
            }
            trace(points.into_iter(), |a, z, _| {
                lines += 1;
                line(a, z, |x, y| _ = few.insert((x, y)));
            });
            assert_eq!(all, few, "{n}");
            assert!(lines <= 2 * n.min(300) + 1, "{n} points took {lines} lines");
        }
    }

    #[test]
    fn numbers_are_short_on_the_axis_and_exact_in_the_reading() {
        assert_eq!([0.0, 2500.0, 0.25, 12_500_000.0, -40_000.0, 0.005].map(short), ["0", "2.5k", "0.25", "12.5M", "-40k", "0.005"]);
        assert_eq!([1234567.0, 999.5, -1234.0, 0.0, 3.0, 0.012].map(full), ["1,234,567", "999.5", "-1,234", "0", "3", "0.012"]);
    }

    #[test]
    fn cells_show_eighths_of_two_parts() {
        let (r, g) = (Color::Red, Color::Green);
        let parts = [(0, 12, r), (12, 20, g)];
        let of = |from| cell(&parts, from, Color::Black);
        assert_eq!(of(0), (Some(Style::new().fg(r).bg(Color::Black)), 8));
        assert_eq!(of(8), (Some(Style::new().fg(r).bg(g)), 4));
        assert_eq!(of(16), (Some(Style::new().fg(g).bg(Color::Black)), 4));
        assert_eq!(of(24).0, None);
        // The top stays where it is, whatever meets below it.
        let top = [(0, 2, r), (2, 6, g)];
        assert_eq!(cell(&top, 0, Color::Black), (Some(Style::new().fg(g).bg(Color::Black)), 6));
    }
}

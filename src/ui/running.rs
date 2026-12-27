//! What a query is doing while the user waits for it.
use super::*;
use crate::bq::types::Stage;

/// Quick answers should not flash a progress display.
const QUIET: i64 = 250;

pub struct Run<'a> {
    pub ms: i64,
    pub cancel: bool,
    /// BigQuery has taken the query.
    pub sent: bool,
    pub live: Option<&'a Live>,
    pub usual: Option<Usual>,
    pub moving: bool,
}

/// `b` for a share above one half where colours cannot be mixed.
fn tone(t: &Theme, a: Color, b: Color, share: f32) -> Color {
    if t.blends() { fx::mix(a, b, share) } else if share > 0.5 { b } else { a }
}

pub fn draw(b: &mut Buffer, r: Rect, t: &Theme, run: &Run, focused: bool) {
    let mut x = title(b, r, t, "RUNNING", focused);
    let right = r.right() - 1;
    let job = run.live.map(|l| &*l.job);
    if run.cancel {
        put(b, x, r.y, right.saturating_sub(x), "Cancelling", t.s(t.warn));
        return;
    }
    x = runs(b, x, r.y, right, &[(spin(), t.s(t.accent)), (" ", Style::new()), (&util::duration(run.ms), t.bold(t.text))]) + 2;
    if let Some(u) = run.usual {
        let s = if u.runs > 1 { format!("usually {}", util::duration(u.ms)) } else { format!("{} last time", util::duration(u.ms)) };
        let late = run.ms > u.ms * 3 / 2;
        x = put(b, x, r.y, right.saturating_sub(x), &s, t.s(if late { t.warn } else { t.dim })) + 2;
    }
    if let Some(j) = job.filter(|j| j.slot_ms > 0) {
        let (done, total) = Live::units(j);
        let long = format!("{}/{} units · {} slot time", util::count(done as u64), util::count(total as u64), util::duration(j.slot_ms));
        let short = format!("{}/{}", util::count(done as u64), util::count(total as u64));
        if let Some(s) = [long, short].iter().find(|s| x as usize + width(s) <= right as usize) {
            put_right(b, x, right, r.y, s, t.s(t.dim));
        }
    }
    let body = Rect { x: r.x + 2, y: r.y + 1, width: r.width.saturating_sub(4), height: r.height.saturating_sub(1) };
    if run.ms < QUIET || body.height < 2 || body.width < 10 {
        return;
    }
    let share = run.live.map_or(0.0, Live::shown);
    let tall = run.moving && body.height >= 6;
    let stages: &[Stage] = job.map_or(&[], |j| &j.stages);
    let h = if tall { 3 } else { 1 };
    // The wave stays where it is when the stages appear below it.
    let top = Rect { y: body.y + u16::from(body.height > 3), height: h, ..body };
    if tall { wave(b, top, t, run.ms, share) } else { bar(b, top, t, share, None) }
    let list = Rect { y: top.bottom() + u16::from(tall), height: body.bottom().saturating_sub(top.bottom() + u16::from(tall)), ..body };
    if stages.is_empty() {
        let s = match job {
            _ if !run.sent => "Sending the query",
            Some(j) if j.state == "PENDING" => "Queued: BigQuery has no free slots for it yet",
            _ => "BigQuery is planning the work",
        };
        put(b, list.x, list.y, if list.height > 0 { list.width } else { 0 }, s, t.s(t.dim));
        return;
    }
    self::stages(b, list, t, stages, run.moving.then_some(run.ms));
}

/// A line of dots rolling from left to right, with a fainter one behind it. The lit part is the share of the
/// work that is done, and a light travels through the rest.
fn wave(b: &mut Buffer, r: Rect, t: &Theme, ms: i64, share: f32) {
    // Dots of a braille cell, by row and column.
    const DOT: [[u8; 2]; 4] = [[0x01, 0x08], [0x02, 0x10], [0x04, 0x20], [0x40, 0x80]];
    let (w, h) = (r.width as usize, r.height as usize);
    let (time, dots) = (ms as f32 / 1000.0, (h * 4) as f32);
    let mut cells = vec![0u8; w * h];
    let mut front = vec![false; w * h];
    for (px, behind) in (0..w * 2).flat_map(|px| [(px, true), (px, false)]) {
        let x = px as f32;
        // Flat at both ends, so that it looks held rather than cut off.
        let hold = (std::f32::consts::PI * (x + 0.5) / (w * 2) as f32).sin().powf(0.6);
        let (a, z) = if behind { (x * 0.09 - time * 2.1 + 2.0, x * 0.041 - time * 1.3) } else { (x * 0.13 - time * 3.2, x * 0.057 - time * 1.9) };
        let y = (a.sin() + 0.6 * z.sin()) / 1.6;
        let y = ((dots - 1.0) / 2.0 * (1.0 + y * hold)).round().clamp(0.0, dots - 1.0) as usize;
        cells[y / 4 * w + px / 2] |= DOT[y % 4][px % 2];
        front[y / 4 * w + px / 2] |= !behind;
    }
    for (i, &c) in cells.iter().enumerate().filter(|c| *c.1 != 0) {
        let at = (i % w) as f32 / w as f32;
        let lit = tone(t, t.accent, t.accent2, at);
        // Some queries report nothing until their end, so the part that is
        // not done keeps moving too. The edge between them is soft.
        let light = (time * 0.45).fract() * 1.4 - 0.2;
        let passing = 0.85 * (1.0 - ((at - light).abs() * 5.0).min(1.0));
        let done = if share > 0.0 { ((share - at) * 20.0 + 0.5).clamp(0.0, 1.0) } else { 0.0 };
        let fg = tone(t, t.faint, lit, done.max(passing));
        let fg = if front[i] { fg } else { fx::mix(t.panel, fg, 0.4) };
        let p = (r.x + (i % w) as u16, r.y + (i / w) as u16);
        if b.area.contains(p.into()) {
            b[p].set_char(char::from_u32(0x2800 + u32::from(c)).unwrap_or(' ')).set_fg(fg);
        }
    }
}

/// A plain bar; a glint runs along one that is moving, faint where it is empty.
fn bar(b: &mut Buffer, r: Rect, t: &Theme, share: f32, glint: Option<i64>) {
    let full = (f32::from(r.width) * share.clamp(0.0, 1.0)).round() as u16;
    let at = glint.map(|ms| (ms as f32 / 1600.0).fract() * (f32::from(r.width) + 6.0) - 3.0);
    for i in 0..r.width {
        let near = at.map_or(0.0, |a| 1.0 - ((f32::from(i) - a).abs() / 3.0).min(1.0));
        let fg = if i < full { fx::mix(t.accent, t.text, near * 0.8) } else { fx::mix(t.border, t.accent, near * 0.7) };
        put(b, r.x + i, r.y, 1, "━", t.s(fg));
    }
}

/// The table a stage reads, when it is not the output of another stage.
fn reads(s: &Stage) -> Option<&str> {
    let from = s.steps.iter().filter(|x| x.starts_with("READ")).find_map(|x| x.split_once("FROM ").map(|x| x.1))?;
    let name = from.split([' ', ';', ',']).next()?.trim_matches('`');
    let last = name.rsplit(['.', ':']).next()?.trim_matches('`');
    (!last.is_empty() && !name.starts_with("__")).then_some(last)
}

/// One line for each stage, with the ones at work in view.
fn stages(b: &mut Buffer, r: Rect, t: &Theme, all: &[Stage], ms: Option<i64>) {
    let h = r.height as usize;
    if h == 0 {
        return;
    }
    let (mut from, mut n) = (0, all.len());
    if n > h {
        // One line says what is left out.
        n = h - 1;
        let busy = all.iter().position(|s| !s.complete()).unwrap_or(all.len());
        from = busy.saturating_sub(1).min(all.len() - n);
    }
    let names = 24.min(r.width / 3);
    let w = (r.width / 4).clamp(6, 32);
    for (i, s) in all.iter().skip(from).take(n).enumerate() {
        let y = r.y + i as u16;
        let (done, busy) = (s.complete(), s.start > 0 && !s.complete());
        let (icon, ist) = if done { ("✓", t.good) } else if busy { (spin(), t.accent) } else { ("·", t.faint) };
        let main = if busy { t.text } else if done { t.dim } else { t.faint };
        let name = s.name.split_once(": ").map_or(s.name.as_str(), |x| x.1).trim_end_matches('+');
        let end = r.x + 2 + names;
        let x = runs(b, r.x, y, end, &[(icon, t.s(ist)), (" ", Style::new()), (name, if busy { t.bold(main) } else { t.s(main) }), (" ", Style::new())]);
        if let Some(from) = reads(s).filter(|_| x < end) {
            put(b, x, y, end - x, &util::fit(from, (end - x) as usize), t.s(if busy { t.dim } else { t.faint }));
        }
        let share = if done { 1.0 } else if s.total > 0 { s.done as f32 / s.total as f32 } else { 0.0 };
        let line = Rect { x: end + 1, y, width: w, height: 1 };
        if done {
            put(b, line.x, y, w, &"━".repeat(w as usize), t.s(tone(t, t.border, t.accent, 0.45)));
        } else {
            bar(b, line, t, share, ms.filter(|_| busy));
        }
        let x = line.right() + 1;
        let units = if s.total > 0 { format!("{}/{}", util::short_count(s.done as u64), util::short_count(s.total as u64)) } else { String::new() };
        let rows = if s.read + s.written > 0 { format!("{} → {} rows", util::short_count(s.read as u64), util::short_count(s.written as u64)) } else { String::new() };
        let spill = if s.spilled > 0 { format!("  spilled {}", util::bytes(s.spilled as u64)) } else { String::new() };
        runs(b, x, y, r.right(), &[(&util::pad(&units, 10), t.s(main)), (" ", Style::new()), (&rows, t.s(if busy { t.dim } else { t.faint })), (&spill, t.s(t.warn))]);
    }
    if all.len() > n {
        let done = all.iter().filter(|s| s.complete()).count();
        put(b, r.x + 2, r.y + n as u16, r.width.saturating_sub(2), &format!("{done} of {} stages done", all.len()), t.s(t.dim));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bq::types::Job;

    #[test]
    fn a_stage_names_the_table_it_reads() {
        let s = |x: &str| Stage { steps: vec!["COMPUTE a".into(), x.into()], ..Default::default() };
        assert_eq!(reads(&s("READ $1:id, $2:city; FROM p.shop.orders; WHERE x")), Some("orders"));
        assert_eq!(reads(&s("READ $1; FROM __stage00_output")), None);
        assert_eq!(reads(&s("WRITE $1")), None);
    }

    #[test]
    fn every_size_can_be_drawn() {
        let stage = |i: i64| Stage { name: format!("S{i:02}: Join+"), start: i64::from(i < 9), status: if i < 5 { "COMPLETE" } else { "RUNNING" }.into(), done: i, total: 12, read: 1 << i, written: i, ..Default::default() };
        let job = Job { state: "RUNNING".into(), slot_ms: 9000, stages: (0..14).map(stage).collect(), ..Default::default() };
        let live = Live::new(job, None);
        let t = Theme::full("midnight");
        for (w, h) in (1..90).flat_map(|w| (1..24).map(move |h| (w, h))) {
            let area = Rect::new(0, 0, w, h);
            let mut b = Buffer::empty(area);
            for (live, moving) in [(Some(&live), true), (Some(&live), false), (None, true)] {
                draw(&mut b, area, &t, &Run { ms: 4321, cancel: false, sent: true, live, usual: Some(Usual { ms: 900, runs: 3 }), moving }, false);
            }
        }
    }
}

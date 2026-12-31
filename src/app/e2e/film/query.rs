//! From an empty editor to a price, a result, a chart and a comparison.
use super::super::shots::*;
use super::*;

/// The whole table, and the last seven days of it.
const ALL: u64 = 96 << 30;
const WEEK: u64 = 1_340_000_000;

/// Marks a moment and prints where `what` is: column, row, width and height in cells.
fn look(f: &mut Film, name: &str, what: &str) {
    let s = f.r.screen();
    let at = s.lines().enumerate().find_map(|(y, l)| l.find(what).map(|b| (l[..b].chars().count(), y)));
    let (x, y) = at.unwrap_or_else(|| panic!("no {what:?} at {name}:\n{s}"));
    println!("-- {} {name} at {:.2}: {what:?} is {x},{y},{},1\n{s}", f.name, f.now(), what.chars().count());
    f.mark(name);
}

/// Gives a dry run the time it takes, then its answer.
fn priced(f: &mut Film, bytes: u64) {
    f.hold(0.5);
    super::super::shots::price(&mut f.r, bytes, &["orders"]);
    f.shoot();
}

/// Runs the query with the keys of the app; BigQuery takes a moment.
fn answered(f: &mut Film, frame: Frame, secs: f64) {
    f.press("Ctrl+Enter", |r| {
        r.key(KeyCode::Enter, KeyModifiers::CONTROL);
        super::super::shots::price(r, WEEK, &["orders"]);
    });
    f.hold(secs);
    let (tab, run, total) = (f.r.app.tab().id, f.r.app.q().unwrap().run_id, frame.len as u64);
    f.r.app.update(Msg::First { tab, run, job: JobId::default(), res: Ok(FirstPage { frame, total, affected: None }) });
    f.r.app.toast = None;
    f.shoot();
}

/// The same days with the settled orders counted too: only Germany has any.
fn settled() -> Frame {
    let old = daily(1.0);
    let mut new = Frame::new(old.fields.clone());
    for i in 0..old.len {
        let (orders, revenue) = (old.cols[3].num(i).unwrap(), old.cols[4].num(i).unwrap());
        for (c, col) in new.cols.iter_mut().enumerate() {
            match c {
                3..=5 if old.cols[1].str(i) == Some("DE") => {
                    let (n, sum) = ((orders * 1.034).round(), (revenue * 103.1).round() / 100.0);
                    match c {
                        3 => col.push_int(n as i64),
                        4 => col.push_float(sum),
                        _ => col.push_float((sum / n * 100.0).round() / 100.0),
                    }
                }
                _ => col.push_from(&old.cols[c], i),
            }
        }
        new.len += 1;
    }
    new
}

fn price() {
    let mut r = stage(SIZE.0, SIZE.1);
    r.app.layout.split = 70;
    r.app.layout.split_set = true;
    let mut f = Film::new("price", r);
    f.hold(0.5);
    f.typed("SELECT country, SUM(revenue_usd) AS revenue\nFROM shop.orders\nWHERE status = 'paid'\nGROUP BY country\nORDER BY revenue DESC", 21.0);
    priced(&mut f, ALL);
    look(&mut f, "priced", "$0.586  96.0 GB");
    f.hold(1.6);
    f.press("Ctrl+Enter", |r| r.key(KeyCode::Enter, KeyModifiers::CONTROL));
    look(&mut f, "asks", "Run this query?");
    f.hold(2.4);
    f.press("Esc", |r| r.key(KeyCode::Esc, KeyModifiers::NONE));
    f.hold(0.6);
    f.press("Alt+P", |r| r.key(KeyCode::Char('p'), KeyModifiers::ALT));
    look(&mut f, "filter", "order_date >= DATE_SUB(CURRENT_DATE(), INTERVAL 7 DAY)");
    priced(&mut f, WEEK);
    look(&mut f, "cheap", "$0.008  1.2 GB");
    f.hold(2.6);
    f.save();
}

fn result() {
    let mut r = stage(SIZE.0, SIZE.1);
    r.app.q().unwrap().ed.set(DAILY);
    r.app.q().unwrap().ed.cur = 0;
    r.app.layout.split = 38;
    r.app.layout.split_set = true;
    r.app.start_dry();
    super::super::shots::price(&mut r, WEEK, &["orders"]);
    let mut f = Film::new("result", r);
    f.hold(0.6);
    answered(&mut f, daily(1.0), 1.0);
    f.r.app.focus = Focus::Results;
    f.shoot();
    look(&mut f, "rows", "336 rows");
    f.hold(1.2);
    for _ in 0..4 {
        f.r.typed("l");
        f.hold(0.12);
    }
    f.hold(0.3);
    f.press("H", |r| r.typed("H"));
    look(&mut f, "heatmap", "# revenue");
    f.hold(1.4);
    f.r.app.toast = None; // it has been read
    f.press("i", |r| r.typed("i"));
    look(&mut f, "profile", "revenue float64");
    f.hold(2.2);
    f.press("S", |r| r.typed("S"));
    look(&mut f, "sorted", "▼ revenue");
    f.hold(1.5);
    for _ in 0..3 {
        f.r.typed("h");
        f.hold(0.12);
    }
    f.press("f", |r| r.typed("f"));
    f.hold(0.3);
    f.typed("=DE", 6.0);
    f.hold(0.3);
    f.press("Enter", |r| r.key(KeyCode::Enter, KeyModifiers::NONE));
    look(&mut f, "filtered", "country = DE");
    f.hold(0.8);
    for _ in 0..3 {
        f.r.typed("l");
        f.hold(0.12);
    }
    look(&mut f, "germany", "revenue float64");
    f.hold(1.8);
    f.save();
}

fn chart() {
    let mut r = ran(SIZE.0, SIZE.1);
    column(&mut r, 4);
    r.app.layout.zoom = true;
    let mut f = Film::new("chart", r);
    f.hold(0.8);
    f.press("t", |r| r.typed("t"));
    look(&mut f, "chart", "revenue");
    f.hold(1.6);
    f.press("s", |r| r.typed("s"));
    look(&mut f, "split", "revenue");
    f.hold(1.4);
    f.mark("hover");
    let points: Vec<_> = (4..=24).filter_map(|i| f.r.app.pointer.hits.iter().find(|h| h.1 == Hit::Point(i)).map(|h| h.0)).collect();
    println!("points {points:?}");
    for p in points {
        f.r.mouse(MouseEventKind::Moved, p.x, p.y + p.height / 3);
        f.hold(0.15);
    }
    look(&mut f, "hovered", "▎ Fri 25");
    f.hold(1.6);
    f.save();
}

fn compare() {
    let mut r = ran(SIZE.0, SIZE.1);
    r.app.layout.split = 46;
    r.app.focus = Focus::Editor;
    let q = r.app.q().unwrap();
    q.ed.cur = q.ed.text().find("status = 'paid'").unwrap() + "status ".len();
    let mut f = Film::new("compare", r);
    f.hold(0.7);
    for _ in 0.."= 'paid'".len() {
        f.r.key(KeyCode::Delete, KeyModifiers::NONE);
        f.hold(0.04);
    }
    f.typed("IN ('paid', 'settled')", 18.0);
    f.r.key(KeyCode::Esc, KeyModifiers::NONE);
    look(&mut f, "edited", "'settled'");
    priced(&mut f, WEEK);
    f.hold(0.6);
    answered(&mut f, settled(), 0.8);
    f.r.app.focus = Focus::Results;
    f.hold(0.7);
    f.press("C", |r| r.typed("C"));
    while f.r.app.q().unwrap().grid.as_ref().unwrap().counting.is_some() {
        let m = f.r._rx.recv_timeout(Duration::from_secs(10)).unwrap();
        f.r.app.update(m);
    }
    f.shoot();
    look(&mut f, "diff", "changes only");
    f.hold(2.8);
    f.press("C", |r| r.typed("C"));
    look(&mut f, "before", "Before");
    f.hold(1.3);
    f.press("C", |r| r.typed("C"));
    look(&mut f, "after", "After");
    f.hold(1.2);
    f.save();
}

#[test]
#[ignore = "records scenes for the video"]
fn film_query() {
    record(&[price, result, chart, compare]);
}

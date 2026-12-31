//! One place for all of it: writing with help, and the AI in the same window.
use super::super::shots::*;
use super::*;
use crate::ai::cost::Spent;
use crate::app::ai_chat::AiChatResult;

const WEEK: u64 = 1_340_000_000;

fn plain(r: &mut Rig, k: KeyCode) {
    r.key(k, KeyModifiers::NONE);
}

/// Marks a moment and prints the screen at it.
fn look(f: &mut Film, name: &str) {
    println!("-- {} {name} at {:.2}\n{}", f.name, f.now(), f.r.screen());
    f.mark(name);
}

fn answer(f: &mut Film, frame: Frame) {
    let (tab, run, total) = (f.r.app.tab().id, f.r.app.q().unwrap().run_id, frame.len as u64);
    f.r.app.update(Msg::First { tab, run, job: JobId::default(), res: Ok(FirstPage { frame, total, affected: None }) });
    f.r.app.toast = None;
    f.shoot();
}

/// Runs the query with the keys of the app; BigQuery takes a moment.
fn answered(f: &mut Film, frame: Frame, secs: f64) {
    f.press("Ctrl+Enter", |r| {
        r.key(KeyCode::Enter, KeyModifiers::CONTROL);
        price(r, WEEK, &["orders"]);
    });
    f.hold(secs);
    answer(f, frame);
}

/// The last week, added up from the same rows as every other scene.
fn week() -> Frame {
    let all = daily(1.0);
    let mut sums: Vec<(String, String, f64)> = vec![];
    for i in all.len - 7 * 12..all.len {
        let (c, h, v) = (all.text(1, i), all.text(2, i), all.cols[4].num(i).unwrap());
        match sums.iter_mut().find(|s| s.0 == c && s.1 == h) {
            Some(s) => s.2 += v,
            None => sums.push((c.to_string(), h.to_string(), v)),
        }
    }
    sums.sort_by(|a, b| b.2.total_cmp(&a.2));
    let mut f = Frame::new(vec![Field::new("country", Ty::String), Field::new("channel", Ty::String), Field::new("revenue", Ty::Float)]);
    for (c, h, v) in sums {
        f.cols[0].push_str(&c);
        f.cols[1].push_str(&h);
        f.cols[2].push_float((v * 100.0).round() / 100.0);
        f.len += 1;
    }
    f
}

fn write() {
    let mut r = stage(SIZE.0, SIZE.1);
    r.app.layout.split = 46;
    r.app.layout.split_set = true;
    // Completion offers what the catalog has: this shop, not the one of the tests.
    r.app.cat.datasets.clear();
    let mine = |k: &(String, String)| k.0 == PROJECT;
    r.app.cat.tables.retain(|k, _| mine(k));
    r.app.cat.datasets.insert(PROJECT.into(), vec![Dataset { id: "shop".into(), location: "EU".into() }]);
    let items = ["orders", "customers"].map(|t| TableItem { id: t.into(), kind: "TABLE".into(), ..Default::default() });
    r.app.cat.tables.insert((PROJECT.into(), "shop".into()), items.to_vec());
    r.app.cat.changes += 1;
    // Whoever writes this has asked before.
    let past = [
        ("SELECT channel, COUNT(*) AS orders FROM shop.orders WHERE order_date = CURRENT_DATE() GROUP BY channel", 25, 190),
        ("SELECT country, AVG(revenue_usd) AS basket FROM shop.orders WHERE order_date >= '2026-12-01' GROUP BY country", 80, 1300),
        ("SELECT customer_id, SUM(revenue_usd) AS spent FROM shop.orders GROUP BY customer_id ORDER BY spent DESC LIMIT 50", 190, 6400),
        ("SELECT signup_channel, COUNT(*) AS customers FROM shop.customers GROUP BY signup_channel", 1500, 40),
        ("SELECT order_date, COUNTIF(refunded) AS refunds FROM shop.orders GROUP BY order_date ORDER BY order_date", 3100, 2200),
    ];
    let now = crate::util::now_ms();
    r.app.history = past.map(|(sql, min, mb)| HistoryItem { sql: sql.into(), project: PROJECT.into(), at: now - min * 60_000, bytes: mb << 20, runs: 1, ..Default::default() }).into();
    let mut f = Film::new("write", r);
    f.hold(0.5);
    f.typed("SELECT country, channel, SUM(revenue_usd) AS revenue\nFROM shop.or", 20.0);
    look(&mut f, "names");
    f.hold(0.9);
    f.press("Tab", |r| plain(r, KeyCode::Tab));
    f.hold(0.2);
    f.typed("\n", 10.0);
    f.hold(0.5);
    let q = f.r.app.q().unwrap();
    let (version, cur) = (q.ed.version, q.ed.cur);
    let tab = f.r.app.tab().id;
    let text = "WHERE order_date >= DATE_SUB(CURRENT_DATE(), INTERVAL 7 DAY)\nGROUP BY country, channel\nORDER BY revenue DESC".into();
    f.r.app.update(Msg::Ghost { tab, version, cur, text });
    f.shoot();
    assert!(f.r.app.q().unwrap().ghost.is_some());
    look(&mut f, "ghost");
    f.hold(1.5);
    f.press("Tab", |r| plain(r, KeyCode::Tab));
    f.hold(0.5);
    price(&mut f.r, WEEK, &["orders"]);
    f.shoot();
    look(&mut f, "priced");
    f.hold(1.8);
    answered(&mut f, week(), 1.0);
    look(&mut f, "rows");
    f.hold(3.5);
    f.save();
}

/// The next whole second of the AI, whose clock runs in steps of a frame.
fn wait(f: &mut Film, secs: f64) {
    for _ in 0..(secs * FPS).round() as usize {
        if let Some(w) = &mut f.r.app.ai.work {
            w.since -= Duration::from_millis(33);
        }
        f.hold(1.0 / FPS);
    }
}

fn asks() {
    const ASK: &str = "Compare each day with the same day a week before";
    const ID: u64 = 1;
    const SQL: &str = "WITH daily AS (
  SELECT order_date, SUM(revenue_usd) AS revenue
  FROM `acme-analytics.shop.orders`
  WHERE order_date >= '2026-12-01'
    AND status = 'paid'
  GROUP BY order_date
)
SELECT order_date, revenue,
  LAG(revenue, 7) OVER w AS week_before,
  revenue / LAG(revenue, 7) OVER w - 1 AS growth
FROM daily
WINDOW w AS (ORDER BY order_date)
ORDER BY order_date DESC";
    let mut r = ran(SIZE.0, SIZE.1);
    r.app.layout.split = 46;
    r.app.ai.confirmed_remote = r.app.ai_remote_key();
    let mut f = Film::new("asks", r);
    f.hold(0.3);
    f.press("Ctrl+L", |r| r.ctrl('l'));
    f.hold(0.3);
    f.typed(ASK, 26.0);
    f.hold(0.3);
    // What Enter does, without starting the CLI of a provider.
    f.press("Enter", |r| {
        let (tab, q) = (r.app.tab().id, r.app.q().unwrap());
        q.ai_thread.input = Default::default();
        q.ai_thread.pending_user = Some(ASK.into());
        let (version, stmt) = (q.ed.version, q.ed.around().to_string());
        let mut w = AiWork::new(ID, tab, true, "reading tables", version, r._rt.spawn(async {}).abort_handle());
        (w.meter, w.stmt) = (Some(r.app.ai.client.metered()), stmt);
        r.app.ai.work = Some(w);
    });
    wait(&mut f, 0.3);
    f.r.app.update(Msg::AiGrounded { id: ID, tables: vec!["orders".into()], has_context: false, notes: 0 });
    f.r.app.update(Msg::AiStep { id: ID, step: "writing".into(), why: None });
    wait(&mut f, 0.3);
    f.r.app.update(Msg::AiText { id: ID, text: "```sql\n".into() });
    for part in SQL.split_inclusive(' ') {
        f.r.app.update(Msg::AiText { id: ID, text: part.into() });
        wait(&mut f, 1.0 / FPS);
    }
    look(&mut f, "written");
    if let Some(m) = f.r.app.ai.work.as_ref().and_then(|w| w.meter.as_ref()) {
        m.charge(Spent { read: 3_100, written: 240, usd: 0.0086, unpriced: false });
    }
    wait(&mut f, 0.3);
    let done = AiChatResult {
        user: ASK.into(),
        reply: "`LAG(revenue, 7)` looks up the same weekday a week before. The first seven days have none, so they stay empty.".into(),
        sql: Some(SQL.into()),
        prev_sql: Some(DAILY.into()),
        prev_bytes: Some(WEEK),
        new_bytes: Some(WEEK),
        grounded: vec!["orders".into()],
        grounded_refs: vec![TableRef::new(PROJECT, "shop", "orders")],
        bad: false,
        note: Default::default(),
        used: vec![],
        doubts: vec![],
        learned: vec![],
    };
    f.r.app.update(Msg::AiChatDone { id: ID, res: Ok(Box::new(done)) });
    f.r.app.toast = None;
    f.shoot();
    f.hold(0.3);
    price(&mut f.r, WEEK, &["orders"]);
    f.shoot();
    look(&mut f, "applied");
    f.hold(1.3);
    // The same rows as in every other scene, by day.
    let all = daily(1.0);
    let day: Vec<f64> = (0..28).map(|d| (0..12).map(|i| all.cols[4].num(d * 12 + i).unwrap()).sum()).collect();
    let mut out = Frame::new(vec![Field::new("order_date", Ty::Date), Field::new("revenue", Ty::Float), Field::new("week_before", Ty::Float), Field::new("growth", Ty::Float)]);
    for d in (0..28).rev() {
        out.cols[0].push_str(&format!("2026-12-{:02}", d + 1));
        out.cols[1].push_float((day[d] * 100.0).round() / 100.0);
        if d < 7 {
            out.cols[2].push_null();
            out.cols[3].push_null();
        } else {
            out.cols[2].push_float((day[d - 7] * 100.0).round() / 100.0);
            out.cols[3].push_float(((day[d] / day[d - 7] - 1.0) * 10_000.0).round() / 10_000.0);
        }
        out.len += 1;
    }
    answered(&mut f, out, 0.6);
    look(&mut f, "rows");
    f.hold(2.5);
    f.save();
}

#[test]
#[ignore = "records scenes for the video"]
fn film_flow() {
    record(&[write, asks]);
}

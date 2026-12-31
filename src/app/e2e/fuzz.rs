//! Presses, clicks, pastes and answers at random, in windows of any size: the
//! app may refuse, but never panic, hang, or leave a cursor inside a letter.
//! `SEEDS=0..400 cargo test fuzz_app -- --ignored --nocapture`
use super::*;
use crate::app::action::SPECS;
use std::panic::{AssertUnwindSafe, catch_unwind};

struct Dice(u64);
impl Dice {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn to(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
    fn of<'a, T>(&mut self, v: &'a [T]) -> &'a T {
        &v[self.to(v.len())]
    }
}

const TEXTS: &[&str] = &[
    "select * from shop.orders", "with a as (select 1 x), b as (select * from a)\nselect x, count(*) n from b group by x order by n desc limit 10;",
    "select 'é😀中文' as ñ, `tab le`.`x` from `p.shop.orders` -- 日本", "\"\"\"open", "/* never closed", "'", "`", "((((", "))))", ";;;;", "\t\t\n\n\r\n", "😀😀😀", "e\u{301}e\u{301}", "\u{200b}\u{202e}abc",
    "select case when a then b else c end, array<struct<x int64>>[(1)], @p, @@y", "declare x int64; set x = 1; begin select x; end;", "margin = rev / 0", "a = substr(city, -1, 99999999999999)", "%s/a/é/g", "~(", "~^O.*o$", ">10", "!=x",
    "select sum(x) over (partition by y order by z rows between 1 preceding and current row) from t qualify 1=1", "{\"a\":[1,{\"b\":null}]}", "select 1\nselect 2\n\nselect 3", "9999999999999999999999", "-", "2026-02-30", "= pct(id)", "x = id * id * id * id * id * id * id * id",
];

const TYS: [Ty; 12] = [Ty::Int, Ty::Float, Ty::String, Ty::Date, Ty::Timestamp, Ty::Bool, Ty::Json, Ty::Numeric, Ty::Datetime, Ty::Time, Ty::Bytes, Ty::Record];

fn mixed(d: &mut Dice, n: usize) -> Frame {
    let k = d.to(9);
    let mut fields: Vec<Field> = (0..k).map(|i| Field::new(["id", "day", "city", "ñame", "a.b", "", "x x", "count", "😀"][i], *d.of(&TYS))).collect();
    if d.to(5) == 0 && k > 1 {
        fields[1].name = fields[0].name.clone();
    }
    filled(d, fields, n)
}

/// What BigQuery would send for the operation under way: the columns are those
/// the SQL asks for, the values are not.
fn slice_of(r: &mut Rig, d: &mut Dice) -> Option<Frame> {
    use crate::grid::{ops, sheet::Kind};
    let g = r.app.grid()?;
    let s = g.slicing.as_ref()?;
    let root = g.sheets[0].clone();
    let f = |n: &str, ty| Field::new(n, ty);
    let fields = match (&s.chart, &s.child.2) {
        (Some(p), _) => {
            let x = Field { name: "x_".into(), ..root.frame.fields[p.x].clone() };
            let part = p.split.map(|_| f("part_", Ty::String));
            [x].into_iter().chain(part).chain([f("n_", Ty::Int), f("total_", Ty::Float), f("vals_", Ty::Int), f("low_", Ty::Float), f("high_", Ty::Float)]).collect()
        }
        (_, Kind::Freq(_)) => ops::freq(&root)?.frame.fields.clone(),
        (_, Kind::Group(_)) => ops::group(&root)?.frame.fields.clone(),
        (_, Kind::Describe) => ops::describe(&root).frame.fields.clone(),
        _ => root.frame.fields.clone(),
    };
    Some(filled(d, fields, 5))
}

fn filled(d: &mut Dice, fields: Vec<Field>, n: usize) -> Frame {
    let k = fields.len();
    let mut f = Frame::new(fields);
    for _ in 0..n {
        for c in 0..k {
            let ty = f.fields[c].ty;
            if d.to(6) == 0 {
                f.cols[c].push_null();
                continue;
            }
            match ty {
                Ty::Int => f.cols[c].push_int(*d.of(&[0, 1, -1, 7, 1000, i64::MAX, i64::MIN])),
                Ty::Float => f.cols[c].push_str(d.of(&["0", "1.5", "-2", "NaN", "Infinity", "-Infinity", "1e308", "5e-324"])),
                Ty::Date => f.cols[c].push_str(d.of(&["2026-01-05", "2026-12-31", "0001-01-01", "9999-12-31", "2024-02-29"])),
                Ty::Timestamp => f.cols[c].push_int(*d.of(&[0, 1_790_000_000_000_000, -62_135_596_800_000_000, 253_402_300_799_999_999])),
                Ty::Datetime => f.cols[c].push_str(d.of(&["2026-01-05T00:00:00", "9999-12-31T23:59:59.999999"])),
                Ty::Time => f.cols[c].push_str("12:30:00"),
                Ty::Bool => f.cols[c].push_str(d.of(&["true", "false"])),
                Ty::Numeric => f.cols[c].push_str(d.of(&["1.1", "99999999999999999999999999999.999999999", "-0.5"])),
                Ty::Json => f.cols[c].push_str(d.of(&["{\"a\":{\"b\":[1,2,\"é\"]}}", "[]", "null", "{bad"])),
                Ty::Record => f.cols[c].push_str(d.of(&["{\"x\":1,\"y\":\"z\"}", "{}"])),
                _ => f.cols[c].push_str(d.of(&["Oslo", "", "日本語テキスト", "a\nb\tc", "😀", "e\u{301}", "\u{1b}[31mred", "a very long value that goes on and on and on and on and on and on and on and on and on"])),
            }
        }
        f.len += 1;
    }
    f
}

fn rows_of(r: &mut Rig, d: &mut Dice) {
    let n = *d.of(&[0, 1, 2, 30, 300]);
    let f = mixed(d, n);
    let (tab, Some(run)) = (r.app.tab().id, r.app.q().map(|q| q.run_id)) else { return };
    let total = if d.to(6) == 0 { 2_000_000_000 } else { n as u64 };
    let running = matches!(r.app.q().unwrap().state, RunState::Running { .. });
    if running {
        r.app.update(Msg::First { tab, run, job: JobId { project: "p".into(), id: "j".into(), location: "EU".into() }, res: if d.to(8) == 0 { Err(anyhow::anyhow!("Syntax error: Unexpected é at [9:99]")) } else { Ok(FirstPage { frame: f, total, affected: None }) } });
        if let Some(g) = r.app.grid().filter(|_| total > 300) {
            g.loading = false;
        }
    }
}

fn page(d: &mut Dice) -> anyhow::Result<FirstPage> {
    let n = *d.of(&[0, 1, 2, 30]);
    let frame = mixed(d, n);
    if d.to(5) == 0 { Err(anyhow::anyhow!("Syntax error: é at [3:7]")) } else { Ok(FirstPage { total: frame.len as u64, frame, affected: None }) }
}

fn job(d: &mut Dice) -> Job {
    let t = |d: &mut Dice| *d.of(&[0, 1, 1_790_000_000_000, 1_790_000_100_000, i64::MAX / 2000]);
    let stages = (0..d.to(4)).map(|i| crate::bq::types::Stage { name: format!("S0{i}: Input é"), status: "RUNNING".into(), start: t(d), end: t(d), slot_ms: t(d), read: t(d), written: t(d), spilled: t(d), shuffle_bytes: t(d), compute_ms_avg: t(d), compute_ms_max: t(d), done: 1, total: 3, steps: vec!["READ é".into()] }).collect();
    Job {
        id: JobId { project: "p".into(), id: format!("j{}", d.to(5)), location: "EU".into() },
        kind: "QUERY".into(),
        statement: "SELECT".into(),
        state: d.of(&["DONE", "RUNNING", "PENDING", ""]).to_string(),
        user: "é@x.y".into(),
        sql: d.of(TEXTS).to_string(),
        error: (d.to(3) == 0).then(|| d.of(TEXTS).to_string()),
        created: t(d),
        started: t(d),
        ended: t(d),
        bytes: t(d),
        billed: t(d),
        slot_ms: t(d),
        cache_hit: d.to(2) == 0,
        num_child_jobs: d.to(3) as i64,
        stages,
        ..Default::default()
    }
}

/// Something a server could answer to whatever is on screen.
fn answers(r: &mut Rig, d: &mut Dice) {
    use crate::bq::client::{LineageQuery, LineageView, TableLineage};
    let tab = r.app.tab().id;
    let dry = |d: &mut Dice| Ok(DryRun { bytes: *d.of(&[0, 5, 1 << 40]), precise: d.to(2) == 0, unknown: d.to(4) == 0, statement: "SELECT".into(), ..Default::default() });
    let mut m = vec![];
    match &r.app.tab().kind {
        TabKind::Jobs(j) => {
            m.push(Msg::Jobs { tab, gen_id: j.gen_id, append: d.to(2) == 0, res: if d.to(6) == 0 { Err(anyhow::anyhow!("no")) } else { Ok(((0..d.to(9)).map(|_| job(d)).collect(), None)) } });
            m.push(Msg::JobDetail { tab, job: job(d) });
        }
        TabKind::Table(t) => {
            let (r, gen_id) = (t.r.clone(), t.preview_gen_id);
            m.push(Msg::Preview { r: r.clone(), gen_id, res: page(d).map(|p| (p.frame, p.total)) });
            let q = LineageQuery { runs: 3, bytes_billed: 5, sample_sql: d.of(TEXTS).to_string(), users: vec!["é".into()] };
            m.push(Msg::TableLineage(r, Ok(TableLineage { table: "p.shop.orders".into(), kind: "TABLE".into(), upstream_tables: vec!["é.b.c".into()], downstream_views: vec![LineageView { table: "x".into(), snippet: d.of(TEXTS).to_string() }], frequent_queries: vec![q] })));
        }
        TabKind::Dashboard(b) => {
            for w in &b.widgets {
                m.push(Msg::DashDry { tab, key: w.dry_key, res: dry(d) });
                m.push(Msg::DashResult { tab, run_id: w.run_id, took: 5, res: page(d).map(|p| (JobId::default(), p)) });
            }
            m.push(Msg::DashFilterOptions { tab, idx: 0, res: Ok(TEXTS.iter().take(d.to(9)).map(|s| s.to_string()).collect()) });
        }
        TabKind::Query(q) => {
            m.push(Msg::Progress { tab, run: q.run_id, job: job(d) });
            m.push(Msg::JobInfo { tab, run: q.run_id, job: job(d) });
            m.push(Msg::ChildJobs { tab, run: q.run_id, res: Ok((0..d.to(4)).map(|_| job(d)).collect()) });
            m.push(Msg::Ghost { tab, version: q.ed.version, cur: q.ed.cur, text: d.of(TEXTS).to_string() });
        }
        _ => {}
    }
    match &r.app.overlay {
        Some(overlay::Overlay::WidgetStudio(s)) => m.push(Msg::StudioPreview { run_id: s.run_id, res: page(d) }),
        Some(overlay::Overlay::SaveTable(s)) => m.push(Msg::SaveTablePriced { key: s.key, res: Ok(("select 1".into(), 5)) }),
        Some(overlay::Overlay::Versus(v)) => {
            use super::versus::VersusMsg::{Columns, Price};
            m.push(Msg::Versus { key: v.key, res: Columns(Ok((mixed(d, 0).fields, mixed(d, 0).fields))) });
            m.push(Msg::Versus { key: v.key, res: Price(dry(d)) });
        }
        _ => {}
    }
    m.retain(|_| d.to(3) > 0);
    m.into_iter().for_each(|m| r.app.update(m));
}

fn board(d: &mut Dice) -> Rig {
    use crate::dashboard::*;
    let mut r = Rig::new(1 + d.to(170) as u16, 1 + d.to(55) as u16);
    let widgets = (0..d.to(6)).map(|i| WidgetDef {
        id: format!("w{i}"),
        title: d.of(&["Sales é", "", "a title that is much longer than any card could ever be, really"]).to_string(),
        kind: *d.of(&[WidgetKind::Tile, WidgetKind::Chart, WidgetKind::Table]),
        width: *d.of(&[CardWidth::Half, CardWidth::Full]),
        sql: "select id, city from shop.orders where day >= @start_date".into(),
        chart: (d.to(2) == 0).then(|| ChartCfg { bars: d.to(2) == 0, x: "id".into(), y: vec!["day".into(), "city".into()], split: (d.to(2) == 0).then(|| "city".into()), agg: "sum".into(), grain: "auto".into() }),
        ..Default::default()
    });
    let def = DashboardDef { name: "é".into(), filters: vec![DashFilter { name: "city".into(), ..Default::default() }], widgets: widgets.collect(), ..Default::default() };
    r.app.open_dashboard_with_drys(std::env::temp_dir().join("bqx-fuzz.toml"), def, vec![]);
    r
}

fn chat(r: &mut Rig, d: &mut Dice) {
    use crate::app::state::{AiAct, Outcome};
    let Some(q) = r.app.q() else { return };
    q.bottom = BottomView::Ai;
    for _ in 0..d.to(4) {
        let steps = (0..d.to(5)).map(|i| AiAct { what: format!("look é{i} · query"), sql: (d.to(2) == 0).then(|| d.of(TEXTS).to_string()), out: "3 rows".into(), bytes: Some(d.next() % 1_000_000), state: *d.of(&[Outcome::Good, Outcome::Bad]), job: (d.to(2) == 0).then(JobId::default), ms: 3 }).collect();
        let sql = (d.to(3) > 0).then(|| d.of(TEXTS).to_string());
        q.ai_thread.turns.push(crate::app::ai_chat::AiTurn { user: d.of(TEXTS).to_string(), reply: format!("**b** `c` {}\n\n| a | b |\n|---|--:|\n| é | 1 |\n\n```sql\n{}\n```\n- x\n", d.of(TEXTS), d.of(TEXTS)), prev_sql: sql.clone().filter(|_| d.to(2) == 0), sql, steps, thought: (d.to(2) == 0).then(|| (1200, "m".into(), d.of(TEXTS).to_string())), ..Default::default() });
    }
    r.app.focus = Focus::Results;
}

fn act(r: &mut Rig, d: &mut Dice, log: &mut Vec<String>) {
    let mods = [KeyModifiers::NONE, KeyModifiers::NONE, KeyModifiers::NONE, KeyModifiers::NONE, KeyModifiers::CONTROL, KeyModifiers::ALT, KeyModifiers::SHIFT, KeyModifiers::CONTROL | KeyModifiers::SHIFT];
    let special = [KeyCode::Esc, KeyCode::Tab, KeyCode::BackTab, KeyCode::Up, KeyCode::Down, KeyCode::Left, KeyCode::Right, KeyCode::Backspace, KeyCode::Delete, KeyCode::PageDown, KeyCode::PageUp, KeyCode::Home, KeyCode::End, KeyCode::Enter, KeyCode::Enter, KeyCode::F(2), KeyCode::F(4), KeyCode::F(5), KeyCode::F(8), KeyCode::F(9), KeyCode::F(6)];
    match d.to(106) {
        0..45 => {
            let c = (32 + d.to(95)) as u8 as char;
            log.push(format!("{c:?}"));
            r.key(KeyCode::Char(c), KeyModifiers::NONE);
        }
        45..63 => {
            let (k, m) = (*d.of(&special), *d.of(&mods));
            log.push(format!("{k:?}+{m:?}"));
            r.key(k, m);
        }
        63..68 => {
            let (c, m) = ((b'a' + d.to(26) as u8) as char, *d.of(&mods));
            // The clipboard belongs to the user.
            if c != 'v' {
                log.push(format!("{c}+{m:?}"));
                r.key(KeyCode::Char(c), m);
            }
        }
        68..76 if !r.app.pointer.hits.is_empty() => {
            let (rect, h) = d.of(&r.app.pointer.hits).clone();
            let b = *d.of(&[MouseButton::Left, MouseButton::Left, MouseButton::Left, MouseButton::Right, MouseButton::Middle]);
            log.push(format!("{b:?} on {h:?}"));
            let (x, y) = (rect.x + d.to(rect.width as usize) as u16, rect.y + d.to(rect.height as usize) as u16);
            r.mouse(MouseEventKind::Moved, x, y);
            r.mouse(MouseEventKind::Down(b), x, y);
            if d.to(4) == 0 {
                r.mouse(MouseEventKind::Drag(b), d.to(200) as u16, d.to(60) as u16);
            }
            r.mouse(MouseEventKind::Up(b), x, y);
        }
        76..78 => {
            let k = *d.of(&[MouseEventKind::ScrollDown, MouseEventKind::ScrollUp, MouseEventKind::ScrollLeft, MouseEventKind::ScrollRight]);
            log.push(format!("{k:?}"));
            r.mouse(k, d.to(160) as u16, d.to(50) as u16);
        }
        78..83 => {
            let t = d.of(TEXTS);
            log.push(format!("paste {t:?}"));
            r.app.update(Msg::Input(Event::Paste(t.to_string())));
        }
        83..90 => {
            let s = d.of(SPECS);
            if !matches!(s.action, Action::Quit | Action::WebConsole | Action::ExternalEditor) {
                log.push(format!("do {:?}", s.action));
                // The palette is gone by the time its command runs.
                r.app.overlay = None;
                r.app.act(s.action);
                r.app.let_go(None, None);
            }
        }
        90..92 => {
            let (w, h) = (1 + d.to(170) as u16, 1 + d.to(55) as u16);
            log.push(format!("size {w}x{h}"));
            r.term = Terminal::new(TestBackend::new(w, h)).unwrap();
            r.app.update(Msg::Input(Event::Resize(w, h)));
        }
        92..96 => {
            log.push("dry".into());
            if r.app.q().is_some() {
                r.dry(*d.of(&[0, 1000, 1 << 30]), vec![]);
            }
        }
        96..98 => {
            log.push("run".into());
            if r.app.q().is_some() {
                r.dry(10, vec![]);
                r.app.run(true);
                rows_of(r, d);
            }
        }
        100.. => {
            log.push("answers".into());
            answers(r, d);
        }
        98 => {
            log.push("chat".into());
            chat(r, d);
        }
        _ => {
            log.push("priced".into());
            if let Some(overlay::Overlay::Scope(_)) = &r.app.overlay {
                r.price("select 1", 5);
            }
            if let Some(f) = slice_of(r, d) {
                r.sliced(f, 5);
            }
        }
    }
    while let Ok(m) = r._rx.try_recv() {
        r.app.update(m);
    }
}

#[test]
#[ignore = "takes a minute; run in a sandbox, see above"]
fn fuzz_app() {
    let range = std::env::var("SEEDS").unwrap_or("0..200".into());
    let (a, b) = range.split_once("..").unwrap();
    let steps: usize = std::env::var("STEPS").ok().and_then(|s| s.parse().ok()).unwrap_or(250);
    let at: Arc<std::sync::Mutex<String>> = Default::default();
    let place = at.clone();
    std::panic::set_hook(Box::new(move |i| {
        if std::env::var("TRACE").is_ok() {
            eprintln!("{}", std::backtrace::Backtrace::force_capture());
        }
        *place.lock().unwrap() = format!("{} {}", i.location().unwrap(), i.payload_as_str().unwrap_or("").chars().take(200).collect::<String>());
    }));
    // What never ends says nothing, so somebody has to look at the clock.
    let going: Arc<std::sync::Mutex<Option<(Instant, String)>>> = Default::default();
    let watched = going.clone();
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_secs(1));
        if let Some((_, what)) = watched.lock().unwrap().as_ref().filter(|g| g.0.elapsed() > Duration::from_secs(10)) {
            eprintln!("== 1x NEVER ENDS\n   {what}");
            std::process::exit(1);
        }
    });
    let mut seen: std::collections::BTreeMap<String, (usize, u64, Vec<String>)> = Default::default();
    for seed in a.parse::<u64>().unwrap()..b.parse().unwrap() {
        let mut d = Dice(seed);
        let mut log = vec![];
        let mut slow = vec![];
        let done = catch_unwind(AssertUnwindSafe(|| {
            let mut r = match d.to(6) {
                0 => Rig::new(1 + d.to(170) as u16, 1 + d.to(55) as u16),
                1 => Rig::with_rows(50),
                2 | 3 => Rig::vim(),
                4 => board(&mut d),
                _ => {
                    let mut r = Rig::with_rows(5);
                    match d.to(3) {
                        0 => r.app.act(Action::Jobs),
                        1 => r.app.act(Action::Browse),
                        _ => r.app.open_table(TableRef::new("p", "shop", "orders"), TablePage::Preview),
                    }
                    r
                }
            };
            r.app.cfg.ai.url = "http://127.0.0.1:9".into();
            for _ in 0..steps {
                let t = Instant::now();
                let doing = |log: &[String]| Some((t, format!("seed {seed}: {}", log[log.len().saturating_sub(14)..].join("  "))));
                *going.lock().unwrap() = doing(&log);
                act(&mut r, &mut d, &mut log);
                *going.lock().unwrap() = doing(&log);
                r.screen();
                *going.lock().unwrap() = None;
                if t.elapsed() > Duration::from_millis(400) {
                    slow.push(format!("SLOW {} ms after {:?}", t.elapsed().as_millis(), log.last()));
                }
                if let Some(q) = r.app.q() {
                    assert!(q.ed.text().is_char_boundary(q.ed.cur), "cursor inside a letter");
                }
                if let Some(g) = r.app.grid() {
                    let s = g.top();
                    assert!(s.row < s.rows.len().max(1), "row {} of {}", s.row, s.rows.len());
                    assert!(s.col < s.cols.len().max(1), "col {} of {}", s.col, s.cols.len());
                }
            }
        }));
        *going.lock().unwrap() = None;
        if done.is_err() {
            slow.push(at.lock().unwrap().clone());
        }
        for s in slow {
            let e = seen.entry(s).or_insert((0, seed, log.iter().rev().take(if std::env::var("TRACE").is_ok() { 60 } else { 14 }).rev().cloned().collect()));
            e.0 += 1;
        }
    }
    _ = std::panic::take_hook();
    for (what, (n, seed, log)) in &seen {
        eprintln!("== {n}x {what}\n   seed {seed}: {}", log.join("  "));
    }
    assert!(seen.is_empty(), "{} different problems", seen.len());
}

/// Bits of SQL and of other text, put together at random.
fn soup(d: &mut Dice) -> String {
    const BITS: &[&str] = &["select", " ", " ", "from", "`", "'", "\"", "\"\"\"", "r'", "b\"", "--", "#", "/*", "*/", "\n", "\n\n", ";", "(", ")", "[", "]", "<", ">", ",", ".", "*", "@", "@@", "é", "😀", "e\u{301}", "日本", "\u{a0}", "\t", "\r\n", "with a as (", "1", "0x", "1e", ".5", "9999999999999999999", "|>", "=", "case", "when", "end", "begin", "declare x", "if", "then", "group by", "order by", "x", "shop.orders", "p.shop.orders", "p-1.shop.orders_*", "as", "join", "on", "unnest", "\\", "\\'", "$", "?", ":", "{", "}", "|", "-", "+", "where", "and", "limit", "struct<", "array<", "insert into", "execute immediate", "date '2026-01-01'", "interval", "between", "Oslo", "null", "true", "\u{0}", "\u{202e}", "^", "%", "~", "_", "```", "```sql", "[1:7]", "\"a\":"];
    (0..d.to(30)).map(|_| *d.of(BITS)).collect()
}

fn export_all(f: &Frame) -> usize {
    (0..f.cols.len()).flat_map(|c| (0..f.len).map(move |r| (c, r))).map(|(c, r)| f.text(c, r).len()).sum()
}

/// Everything that reads text of people, servers and models, with nonsense.
#[test]
#[ignore = "takes a minute"]
fn fuzz_text() {
    use crate::sql::{self, complete, diag, lexer};
    let range = std::env::var("SEEDS").unwrap_or("0..20000".into());
    let (a, b) = range.split_once("..").unwrap();
    let at: Arc<std::sync::Mutex<String>> = Default::default();
    let place = at.clone();
    std::panic::set_hook(Box::new(move |i| *place.lock().unwrap() = format!("{} {}", i.location().unwrap(), i.payload_as_str().unwrap_or("").chars().take(120).collect::<String>())));
    let mut seen: std::collections::BTreeMap<String, (usize, u64, String)> = Default::default();
    let cat = &Rig::new(80, 24).app.cat;
    for seed in a.parse::<u64>().unwrap()..b.parse().unwrap() {
        let mut d = Dice(seed);
        let (s, other) = (soup(&mut d), soup(&mut d));
        let mut pos = d.to(s.len() + 1);
        while !s.is_char_boundary(pos) {
            pos -= 1;
        }
        let mut check = |what: &str, f: &mut dyn FnMut() -> Option<String>| {
            let t = Instant::now();
            let bad = match catch_unwind(AssertUnwindSafe(f)) {
                Ok(None) if t.elapsed() > Duration::from_millis(300) => Some("SLOW".into()),
                Ok(x) => x,
                Err(_) => Some(at.lock().unwrap().clone()),
            };
            if let Some(b) = bad {
                let e = seen.entry(format!("{what}: {b}")).or_insert((0, seed, String::new()));
                let text = format!("{s:?} at {pos} with {other:?}");
                // The shortest one says the most.
                if e.0 == 0 || text.len() < e.2.len() {
                    (e.1, e.2) = (seed, text);
                }
                e.0 += 1;
            }
        };
        let toks = lexer::lex(&s);
        check("lex", &mut || {
            let ok = toks.windows(2).all(|w| w[0].end <= w[1].start) && toks.iter().all(|t| s.is_char_boundary(t.start) && s.is_char_boundary(t.end) && t.start < t.end);
            (!ok).then(|| "tokens overlap".into())
        });
        check("format", &mut || {
            let once = sql::format::format(&s);
            let words = |x: &str| x.chars().filter(|c| !c.is_whitespace()).flat_map(char::to_lowercase).collect::<String>();
            (words(&once) != words(&s)).then(|| "changes more than spaces".into())
        });
        check("statement", &mut || {
            let r = sql::statement_at(&s, &toks, pos);
            _ = &s[r.0..r.1];
            _ = complete::complete(&s, &toks, pos, r, cat, "p", d.to(2) == 0).map(|c| (s[c.range.0..c.range.1].len(), c.range.0 <= pos));
            _ = complete::signature_at(&s, &toks, pos);
            _ = complete::expand_star(&s, &toks, pos, r, cat, "p").map(|(r, _)| s[r.0..r.1].len());
            _ = sql::scope::Ctx::new(&s, &toks, r, "p").tables();
            _ = sql::cte_at(&s, &toks, r, pos).map(|t| t.text(&s).len());
            _ = sql::cte_preview_sql(&s, &toks, pos, 10);
            None
        });
        check("sql", &mut || {
            _ = (sql::lower_keywords(&s), sql::runnable(&s), sql::ordered(&s), sql::is_script(&s, &toks), sql::shape(&s), sql::variation(&s, &other), sql::skip_comments(&s).len(), sql::readable(&s, d.to(40)).len(), sql::dynamic(&s), sql::classify_write(&s, ""));
            _ = (sql::error_pos(&other, &s).map(|p| s[p..].len()), diag::missing_identifier(&other), diag::suggest_columns(&other, &["ñame".into()]), diag::inject_partition_filter(&s, "day", Ty::Date), sql::scope::parse_path(&s, "p"));
            None
        });
        check("util", &mut || {
            let w = d.to(20);
            for t in [util::fit(&s, w), util::fit_mid(&s, w)] {
                if util::width(&t) > w {
                    return Some(format!("wider than {w}"));
                }
            }
            _ = (util::one_line(&s, w), util::pad(&s, w), util::find_ci(&s, &other).map(|i| s[i..].len()), util::contains_ci(&s, &other.to_lowercase()));
            None
        });
        check("expr", &mut || {
            let f = mixed(&mut d, 4);
            _ = crate::grid::expr::eval_column(&f, &s);
            if let Some(p) = crate::grid::sheet::Filter::parse(0, &s).filter(|_| !f.cols.is_empty()) {
                let mut sh = Sheet::new("t", Kind::Data, Arc::new(f));
                sh.add_filter(p);
            }
            _ = crate::grid::expr::MiniRegex::compile(&other).map(|r| r.is_match(&s, &mut Default::default()));
            None
        });
        check("replies", &mut || {
            _ = (crate::ai::agent::acts(&s), crate::knowledge::take_facts(&s), crate::ai::blueprint::parse_blueprint(&s).is_ok());
            _ = crate::ai::agent::acts(&format!("```bqx\n{s}\n```\n{other}"));
            _ = crate::knowledge::take_facts(&format!("```note\n{s}\n```\n{other}"));
            _ = crate::values::faithful(&other, &s, &other);
            None
        });
        check("files", &mut || {
            use crate::export::{self, Format};
            let dir = std::env::temp_dir().join(format!("bqx-fuzz-{}", std::process::id()));
            _ = std::fs::create_dir_all(&dir);
            for name in ["a.csv", "a.tsv", "a.parquet"] {
                let p = dir.join(name);
                std::fs::write(&p, if d.to(2) == 0 { s.clone() } else { format!("{s},{other}\n{other},{s}\n1,2") }).unwrap();
                _ = export::read_file(&p).map(|f| f.len);
            }
            let f = mixed(&mut d, 6);
            for style in ["markdown", "in", "unnest", "csv", "json", "tsv"] {
                _ = export::to_text(&f, style);
            }
            let names = f.fields.iter().map(|x| &x.name).collect::<std::collections::HashSet<_>>().len();
            for (fmt, name) in [(Format::Csv, "b.csv"), (Format::Parquet, "b.parquet"), (Format::Jsonl, "b.jsonl")] {
                let p = dir.join(name);
                if let Err(e) = export::write_file(&p, fmt, &f) {
                    return Some(format!("{name} not written: {e}"));
                }
                if fmt == Format::Jsonl {
                    let text = std::fs::read_to_string(&p).unwrap();
                    if let Some(e) = text.lines().find_map(|l| serde_json::from_str::<serde_json::Value>(l).err()) {
                        return Some(format!("bad JSON: {e}"));
                    }
                } else if names == f.fields.len() && names > 0 {
                    let back = match export::read_file(&p) {
                        Ok(b) => b,
                        Err(e) => return Some(format!("{name} not read: {e}")),
                    };
                    let row = |f: &Frame, r: usize| (0..f.cols.len()).map(|c| f.text(c, r)).collect::<Vec<_>>();
                    if fmt == Format::Csv && f.cols.len() > 1 && (back.len != f.len || back.cols.len() != f.cols.len()) {
                        return Some("csv: other rows".into());
                    }
                    if fmt == Format::Parquet && let Some(r) = (0..f.len).find(|&r| r >= back.len || row(&f, r) != row(&back, r)) {
                        let c = (0..names).find(|&c| r >= back.len || f.text(c, r) != back.text(c, r)).unwrap();
                        // The texts for bytes above are not base64.
                        if f.fields[c].ty != Ty::Bytes {
                            return Some(format!("parquet: {:?} {} is now {}", f.fields[c].ty, f.text(c, r), if r < back.len { back.text(c, r) } else { "gone".into() }));
                        }
                    }
                }
            }
            None
        });
        check("servers", &mut || {
            use crate::ai::providers as p;
            let j = serde_json::json!(s).to_string();
            for l in [s.clone(), format!("data: {s}"), format!("{{\"type\":{j},\"message\":{j},\"result\":{j}}}"), format!("data: {{\"choices\":[{{\"delta\":{{\"content\":{j}}}}}]}}")] {
                _ = (p::parse_sse_line(&l), p::parse_anthropic_sse_line(&l), p::parse_claude_stream_line(&l, false), p::parse_codex_stream_line(&l), p::parse_agy_stream_line(&l, true));
            }
            let fields: Vec<Field> = TYS.iter().map(|t| Field::new("x", *t)).collect();
            let v: Vec<String> = TYS.iter().map(|_| format!("{{\"v\":{}}}", match d.to(5) { 0 => "null".into(), 1 => j.clone(), 2 => "\"5\"".into(), 3 => "\"1.79E9\"".into(), _ => format!("[{{\"v\":{j}}}]") })).collect();
            let page = format!("{{\"totalRows\":\"1\",\"rows\":[{{\"f\":[{}]}}]}}", v.join(","));
            if let Ok((f, _)) = crate::bq::decode::decode_rows_page(page.as_bytes(), &fields) {
                _ = export_all(&f);
            }
            None
        });
        check("editor", &mut || {
            let mut e = crate::editor::Editor::new(&s);
            e.wrap = d.to(30);
            for _ in 0..12 {
                match d.to(9) {
                    0 => e.insert(d.of(TEXTS)),
                    1 => e.undo(),
                    2 => e.redo(),
                    3 => e.move_lines(d.to(2) == 0),
                    4 => e.select_all(),
                    5 => e.toggle_comment(),
                    6 => e.vertical_row(d.to(5) as isize - 2, d.to(2) == 0),
                    7 => e.delete_word_back(),
                    _ => {
                        let p = e.word_left(e.cur);
                        e.go(p, d.to(2) == 0);
                    }
                }
                _ = (e.selected().map(str::len), e.statement());
                if *e.toks() != lexer::lex(e.text()) {
                    return Some("tokens are out of step".into());
                }
            }
            None
        });
    }
    _ = std::panic::take_hook();
    for (what, (n, seed, text)) in &seen {
        eprintln!("== {n}x {what}\n   seed {seed}: {text}");
    }
    assert!(seen.is_empty(), "{} different problems", seen.len());
}

//! Whole-app tests: real key events in, rendered screen out. No network.
use super::*;
use crate::grid::sheet::Sort;
use crate::bq::client::FirstPage;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

mod audit;
mod film;
mod fuzz;
mod shots;

struct Rig {
    app: App,
    term: Terminal<TestBackend>,
    _rt: tokio::runtime::Runtime,
    _rx: std::sync::mpsc::Receiver<Msg>,
}

impl Rig {
    fn new(w: u16, h: u16) -> Self {
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let mut app = App::new(Config { project: Some("p".into()), vim: false, knowledge_dir: "/dev/null/notes".into(), ..Default::default() }, Store::memory().unwrap(), rt.handle().clone(), tx).unwrap();
        app.mac = false;
        app.project = "p".into();
        app.q().unwrap().project = "p".into();
        app.cat.projects = vec!["p".into()];
        app.cat.datasets.insert("p".into(), vec![Dataset { id: "shop".into(), location: "EU".into() }]);
        let items = ["orders", "customers"].map(|t| TableItem { id: t.into(), kind: "TABLE".into(), ..Default::default() });
        app.cat.tables.insert(("p".into(), "shop".into()), items.to_vec());
        let r = TableRef::new("p", "shop", "orders");
        let fields = vec![Field::new("id", Ty::Int), Field::new("city", Ty::String)];
        app.cat.infos.insert(r.clone(), Arc::new(TableInfo { r, kind: "TABLE".into(), fields, rows: 5, bytes: 1 << 30, partition: Some(("day".into(), "DAY".into())), ..Default::default() }));
        app.rebuild_nodes();
        Self { app, term: Terminal::new(TestBackend::new(w, h)).unwrap(), _rt: rt, _rx: rx }
    }
    fn key(&mut self, c: KeyCode, m: KeyModifiers) {
        self.app.update(Msg::Input(Event::Key(KeyEvent::new(c, m))));
    }
    fn ctrl(&mut self, c: char) {
        self.key(KeyCode::Char(c), KeyModifiers::CONTROL);
    }
    fn typed(&mut self, s: &str) {
        s.chars().for_each(|c| self.key(if c == '\n' { KeyCode::Enter } else { KeyCode::Char(c) }, KeyModifiers::NONE));
    }
    fn screen(&mut self) -> String {
        self.term.draw(|f| crate::ui::draw(f, &mut self.app)).unwrap();
        let b = self.term.backend().buffer();
        (0..b.area.height).map(|y| (0..b.area.width).map(|x| b[(x, y)].symbol()).collect::<String>() + "\n").collect()
    }
    fn dry(&mut self, bytes: u64, params: Vec<(String, Ty)>) {
        let tab = self.app.tab().id;
        let key = self.app.q().unwrap().dry_key;
        self.app.update(Msg::Dry { tab, key, offset: 0, res: Ok(DryRun { bytes, precise: true, statement: "SELECT".into(), params, tables: vec![TableRef::new("p", "shop", "orders")], ..Default::default() }) });
    }
    /// Pretends BigQuery answered the running query with `n` of `total` rows.
    fn answer(&mut self, n: i64, total: u64) {
        let tab = self.app.tab().id;
        let run = self.app.q().unwrap().run_id;
        let page = FirstPage { frame: rows(0, n), total, affected: None };
        self.app.update(Msg::First { tab, run, job: JobId::default(), res: Ok(page) });
    }
    fn text(&mut self) -> String {
        self.app.q().unwrap().ed.text().to_string()
    }
}

/// What crossterm makes of bytes: it knows no OSC answers, so they are typed text.
fn typed_events(bytes: &str) -> Vec<Event> {
    let mut alt = KeyModifiers::NONE;
    let mut out = vec![];
    for c in bytes.chars() {
        let (code, m) = match c {
            '\x1b' => {
                alt = KeyModifiers::ALT;
                continue;
            }
            '\x07' => (KeyCode::Char('g'), KeyModifiers::CONTROL),
            c => (KeyCode::Char(c), if c.is_uppercase() { KeyModifiers::SHIFT } else { KeyModifiers::NONE }),
        };
        out.push(Event::Key(KeyEvent::new(code, m | std::mem::replace(&mut alt, KeyModifiers::NONE))));
    }
    out
}

fn rows(from: i64, n: i64) -> Frame {
    let mut f = Frame::new(vec![Field::new("id", Ty::Int), Field::new("city", Ty::String)]);
    for i in from..from + n {
        f.cols[0].push_int(i);
        f.cols[1].push_str(if i % 3 == 0 { "Oslo" } else { "Rome" });
    }
    f.len = n as usize;
    f
}

#[test]
fn completes_and_runs_a_query() {
    let mut r = Rig::new(140, 40);
    r.typed("select ci");
    assert!(r.app.q().unwrap().popup.is_none(), "no columns are known before FROM");
    r.ctrl('u');
    r.typed("select * from ord");
    assert!(r.screen().contains("shop.orders"));
    r.key(KeyCode::Tab, KeyModifiers::NONE);
    assert_eq!(r.text(), "select * from shop.orders");
    r.key(KeyCode::F(5), KeyModifiers::NONE);
    assert!(matches!(r.app.q().unwrap().state, RunState::Idle), "waits for the dry run");
    r.dry(1000, vec![]);
    assert!(matches!(r.app.q().unwrap().state, RunState::Running { .. }));
    r.answer(9, 9);
    let s = r.screen();
    assert!(s.contains("9 rows") && s.contains("Oslo"), "{s}");
    assert_eq!(r.app.history.len(), 1);
}

#[test]
fn expensive_queries_need_confirmation() {
    let mut r = Rig::new(120, 40);
    r.typed("select * from shop.orders");
    r.dry(1 << 40, vec![]);
    let s = r.screen();
    assert!(s.contains("$6.25") && s.contains("partitioned by day"), "{s}");
    r.key(KeyCode::F(5), KeyModifiers::NONE);
    assert!(r.screen().contains("Run this query?"));
    assert!(matches!(r.app.q().unwrap().state, RunState::Idle));
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    assert!(matches!(r.app.q().unwrap().state, RunState::Idle));
    r.key(KeyCode::F(5), KeyModifiers::NONE);
    r.typed("\n");
    assert!(matches!(r.app.q().unwrap().state, RunState::Running { .. }));
}

#[test]
fn unset_parameters_never_look_free() {
    let mut r = Rig::new(120, 40);
    r.typed("select * from shop.orders where id = @id");
    r.dry(0, vec![("id".into(), Ty::Int)]);
    let s = r.screen();
    assert!(s.contains("$ ?") && !s.contains("$0  0 B"), "{s}");
    r.key(KeyCode::F(5), KeyModifiers::NONE);
    r.typed("7\n");
    assert!(matches!(r.app.q().unwrap().state, RunState::Idle), "the real cost is checked before running");
    r.dry(1 << 40, vec![]);
    assert!(r.screen().contains("Run this query?"));
}

#[test]
fn a_paste_is_priced_at_once_and_typing_when_it_stops() {
    let mut r = Rig::new(120, 40);
    let wait = |r: &Rig| r.app.timers.dry_at.unwrap().saturating_duration_since(Instant::now()).as_millis();
    r.app.update(Msg::Input(Event::Paste("select 1".into())));
    assert_eq!(wait(&r), 0);
    r.typed("0");
    assert!(wait(&r) > 200);
    // Long after that key.
    r.app.timers.changed = Instant::now().checked_sub(Duration::from_secs(1));
    r.typed("0");
    assert_eq!(wait(&r), 0);
}

/// 120 datasets are read in three batches. One dataset nobody may read fails
/// its batch, which must not cost the sizes of the others in it.
#[test]
fn sizes_survive_an_unreadable_dataset() {
    let mut r = Rig::new(120, 40);
    let (base, seen) = r._rt.block_on(crate::bq::client::tests::spawn_mock(|_, _, _, body| {
        if body.contains(".d7.") {
            return (403, vec![], r#"{"error":{"message":"Access Denied"}}"#.into());
        }
        let row = |d: &str| format!(r#"{{"f":[{{"v":"{d}"}},{{"v":"t"}},{{"v":"1"}},{{"v":"5"}},{{"v":"6"}},{{"v":"7"}}]}}"#);
        let rows: Vec<_> = body.split("`p.").skip(1).map(|s| row(s.split('.').next().unwrap())).collect();
        let field = |n: &str, t: &str| format!(r#"{{"name":"{n}","type":"{t}"}}"#);
        let fields = [field("dataset_id", "STRING"), field("table_id", "STRING"), field("type", "INT64"), field("row_count", "INT64"), field("size_bytes", "INT64"), field("last_modified_time", "INT64")].join(",");
        (200, vec![], format!(r#"{{"jobComplete":true,"totalRows":"{}","jobReference":{{"jobId":"j"}},"schema":{{"fields":[{fields}]}},"rows":[{}]}}"#, rows.len(), rows.join(",")))
    }));
    r.app.bq = Client::with_mock(&base, vec![], 0);
    r.app.cat.datasets.insert("p".into(), (0..120).map(|i| Dataset { id: format!("d{i}"), location: "EU".into() }).collect());
    r.app.index(vec!["p".into()], true);
    let Msg::Sizes { rows, .. } = r._rx.recv_timeout(Duration::from_secs(10)).unwrap() else { panic!("something else arrived") };
    let mut read: Vec<_> = rows.iter().filter(|(_, t)| (t.rows, t.bytes) == (5, 6)).map(|(d, _)| d.clone()).collect();
    read.sort();
    read.dedup();
    assert_eq!((rows.len(), read.len()), (119, 119));
    assert_eq!(seen.lock().unwrap().len(), 3 + 50);
}

#[test]
fn stale_dry_runs_are_ignored() {
    let mut r = Rig::new(120, 40);
    r.typed("select 1");
    let (tab, old) = (r.app.tab().id, r.app.q().unwrap().dry_key);
    r.typed("2");
    r.app.update(Msg::Dry { tab, key: old, offset: 0, res: Ok(DryRun::default()) });
    assert!(matches!(r.app.q().unwrap().dry, Dry::Pending));
}

#[test]
fn aggregates_wait_for_all_rows() {
    let mut r = Rig::new(120, 40);
    r.typed("select * from shop.orders");
    r.dry(10, vec![]);
    r.key(KeyCode::F(5), KeyModifiers::NONE);
    r.answer(30, 60);
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    r.typed("lF");
    assert_eq!(r.app.grid().unwrap().sheets.len(), 1);
    let (tab, gen_id) = (r.app.tab().id, r.app.grid().unwrap().gen_id);
    r.app.update(Msg::Rows { tab, gen_id, start: 30, reset: false, res: Ok((rows(30, 30), 60)), last: true });
    let g = r.app.grid().unwrap();
    assert_eq!((g.sheets.len(), g.top().frame.text(1, 0).as_str()), (2, "40"));
    r.typed("\n");
    assert_eq!(r.app.grid().unwrap().top().rows.len(), 40, "Enter drills into the group");
}

#[test]
fn history_reopens_and_predicts() {
    let mut r = Rig::new(160, 40);
    let sql = "SELECT city, count(*)\nFROM shop.orders\nGROUP BY city";
    r.app.store.record(&HistoryItem { sql: sql.into(), project: "p".into(), at: 5, ..Default::default() }, false).unwrap();
    r.app.reload_history();
    r.typed("select city, co");
    assert_eq!(r.app.q().unwrap().ghost.as_ref().unwrap().0, "unt(*)\nFROM shop.orders\nGROUP BY city");
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    r.ctrl('u');
    r.ctrl('r');
    r.typed("group\n");
    assert_eq!(r.text(), sql);
}

#[test]
fn tabs_survive_restart_and_reopen() {
    let mut r = Rig::new(120, 40);
    r.typed("select 1");
    r.ctrl('t');
    r.typed("select 2");
    r.app.save_tabs();
    let (saved, active) = r.app.store.tabs().unwrap();
    assert_eq!((saved.len(), saved[1].sql.as_str(), active), (2, "select 2", 1));
    r.ctrl('w');
    assert_eq!(r.text(), "select 1");
    r.key(KeyCode::Char('t'), KeyModifiers::ALT);
    assert_eq!(r.text(), "select 2");
}

#[test]
fn draws_at_every_size() {
    for (w, h) in [(1, 1), (20, 5), (40, 10), (60, 14), (80, 24), (300, 90)] {
        let mut r = Rig::new(w, h);
        r.typed("select * from ord");
        r.screen();
        r.key(KeyCode::Esc, KeyModifiers::NONE);
        r.dry(10, vec![("x".into(), Ty::Int)]);
        r.screen();
        for c in ['r', 'k', 'p', 'o', 'g', 'l', 's'] {
            r.ctrl(c);
            r.screen();
            r.key(KeyCode::Esc, KeyModifiers::NONE);
        }
        r.app.q().unwrap().state = RunState::Failed("bad ".repeat(80));
        r.screen();
        r.dry(10, vec![]);
        r.app.run(true);
        r.screen();
        r.answer(50, 50);
        r.app.layout.show_profile = Some(true);
        r.app.focus = Focus::Results;
        for c in "jlsFq A(vq DqiPx_eXz".chars() {
            r.typed(&c.to_string());
            r.screen();
            if r.app.overlay.is_some() {
                r.key(KeyCode::Esc, KeyModifiers::NONE);
            }
        }
        for f in [1, 2, 3, 4, 7] {
            r.key(KeyCode::F(f), KeyModifiers::NONE);
            r.screen();
            r.key(KeyCode::Esc, KeyModifiers::NONE);
        }
        for p in [TablePage::Schema, TablePage::Preview, TablePage::Details] {
            r.app.open_table(TableRef::new("p", "shop", "orders"), p);
            r.screen();
        }
    }
}

/// Random keys must never panic, whatever is focused.
#[test]
fn survives_random_input() {
    let mut seed = 42u64;
    let mut next = |n: usize| {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (seed >> 33) as usize % n
    };
    for vim in [false, true] {
        let mut r = Rig::new(100, 30);
        r.app.cfg.export_dir = "/dev/null".into();
        if vim {
            r.app.act(Action::ToggleVim);
        }
        for i in 0..4000 {
            let ch = (b' ' + next(95) as u8) as char;
            let special = [KeyCode::Esc, KeyCode::Tab, KeyCode::Up, KeyCode::Down, KeyCode::Left, KeyCode::Right, KeyCode::Backspace, KeyCode::PageDown, KeyCode::Home];
            match next(14) {
                12 => {
                    let k = [MouseEventKind::Down(MouseButton::Left), MouseEventKind::Down(MouseButton::Right), MouseEventKind::Drag(MouseButton::Left), MouseEventKind::ScrollDown, MouseEventKind::Moved];
                    r.mouse(k[next(5)], next(100) as u16, next(30) as u16);
                }
                0 => r.key(special[next(9)], [KeyModifiers::NONE, KeyModifiers::ALT, KeyModifiers::SHIFT][next(3)]),
                // Everything except quit and the clipboard.
                1 => r.ctrl(['k', 'p', 'o', 'r', 't', 'g', 'b', 'e', 'f', 'a', 'z', 'd', 'u', 'h'][next(14)]),
                2 => r.key(KeyCode::F([1, 2, 4, 6, 7, 8, 9][next(7)]), KeyModifiers::NONE),
                // `y`, `Y` and `c` would touch the real clipboard; Enter in the
                // export dialog would write files.
                3 if !matches!(r.app.overlay, Some(Overlay::Export { .. })) => r.key(KeyCode::Enter, KeyModifiers::NONE),
                _ if !"yYdDxXcCsS".contains(ch) || (!vim && r.app.focus == Focus::Editor) => r.typed(&ch.to_string()),
                _ => {}
            }
            r.app.quit = false;
            if i % 7 == 0 {
                r.screen();
            }
            if i % 400 == 0 && r.app.overlay.is_none() && r.app.q().is_some() {
                r.dry(1, vec![]);
                r.app.run(true);
                if matches!(r.app.q().unwrap().state, RunState::Running { .. }) {
                    r.answer(40, 40);
                    r.app.focus = Focus::Results;
                }
            }
        }
    }
}

fn time(name: &str, n: u32, mut f: impl FnMut()) {
    let t = Instant::now();
    (0..n).for_each(|_| f());
    println!("{name:<44}{:>10.3} ms", t.elapsed().as_secs_f64() * 1000.0 / f64::from(n));
}

/// Keys and frames where the text, the tables in scope or the catalog are large.
#[test]
#[ignore = "prints timings"]
fn perf_typing() {
    let ctes = |n: usize, body: &str| {
        let one = |i: usize| format!("c{i} as (\n{body}  from {}\n)", if i == 0 { "shop.orders".into() } else { format!("c{}", i - 1) });
        format!("with {}\nselect  from c{}", (0..n).map(one).collect::<Vec<_>>().join(", "), n - 1)
    };
    let open = |sql: &str, at: usize| {
        let mut r = Rig::new(200, 60);
        r.app.update(Msg::Input(Event::Paste(sql.into())));
        r.app.q().unwrap().ed.cur = at;
        r.screen();
        r
    };
    let model = "  select\n    day, -- of the order\n    country,\n    count(*) as orders,\n    sum(amount) as revenue\n";
    let rest = "  where status != 'x' and amount > 0\n  group by 1, 2\n";
    for lines in [1000, 5000, 20_000] {
        let sql = ctes(lines / 10, model).replace("\n)", &format!("\n{rest})"));
        let at = sql.len() / 2 + sql[sql.len() / 2..].find("and ").unwrap() + 4;
        let mut r = open(&sql, at);
        time(&format!("key and frame, {lines} lines of CTEs"), 50, || {
            r.typed("a");
            r.term.draw(|f| crate::ui::draw(f, &mut r.app)).unwrap();
        });
        time("  frame alone", 50, || _ = r.term.draw(|f| crate::ui::draw(f, &mut r.app)).unwrap());
    }
    let sql = "select a.id,b.city from shop.orders a join shop.customers b on a.id=b.id where a.day>'2026-01-01' union all ".repeat(2800);
    let mut r = open(&sql, sql.len() / 2 + sql[sql.len() / 2..].find("where ").unwrap() + 6);
    time("key and frame, one line of 300 KB", 50, || {
        r.typed("a");
        r.term.draw(|f| crate::ui::draw(f, &mut r.app)).unwrap();
    });
    let sql = "select '\u{65e5}\u{672c}\u{8a9e} \u{1f469}\u{200d}\u{1f4bb}' as \u{540d}\u{524d} from shop.orders where city = 'M\u{fc}nchen';\n".repeat(5000);
    let line = sql.len() / 5000;
    let mut r = open(&sql, 2500 * line + sql.find("where ").unwrap() + 6);
    time("key and frame, 5,000 lines of wide text", 50, || {
        r.typed("a");
        r.term.draw(|f| crate::ui::draw(f, &mut r.app)).unwrap();
    });
    for n in [3, 4, 5] {
        let sql = ctes(n, &format!("  select\n    {}\n", (0..10).map(|i| format!("col_{i}")).collect::<Vec<_>>().join(", ")));
        let mut r = open(&sql, sql.rfind("  from").unwrap() + 1);
        time(&format!("key, {n} CTEs of 10 columns in a chain"), 5, || r.typed("c"));
    }
    let mut r = open("select * from shop.wide_a a join shop.wide_b b on ", 50);
    for t in ["wide_a", "wide_b"] {
        let t = TableRef::new("p", "shop", t);
        let fields = (0..2000).map(|i| Field::new(&format!("{}_{i}", t.table), Ty::Int)).collect();
        r.app.cat.infos.insert(t.clone(), Arc::new(TableInfo { r: t, fields, ..Default::default() }));
    }
    time("key, joining tables of 2,000 columns", 5, || r.typed("w"));
    let mut r = open("select * from ", 14);
    for d in 0..400 {
        let ids = (0..500).map(|i| format!("{}_{d}_{i}", ["orders", "customers", "events", "sessions"][i % 4]));
        r.app.cat.tables.insert(("p".into(), format!("dataset_{d}")), ids.map(|id| TableItem { id, kind: "TABLE".into(), ..Default::default() }).collect());
    }
    for k in ["o", "r", "d"] {
        time(&format!("key `{k}`, 200,000 known tables"), 1, || r.typed(k));
    }
    let mut r = open(&ctes(500, model), 0);
    let ed = &mut r.app.q().unwrap().ed;
    (ed.vim.on, ed.vim.mode) = (true, crate::editor::vim::Mode::Normal);
    r.ctrl('v');
    r.typed("G");
    time("indent a block of 4,000 lines", 1, || r.typed(">"));
}

/// `cargo test --release perf -- --ignored --nocapture`
#[test]
#[ignore = "prints timings"]
fn perf() {
    let mut r = Rig::new(200, 60);
    let big = "select a.id, count(*) as n, 'x' -- note\nfrom shop.orders a join shop.customers c on a.id = c.id\n".repeat(500);
    r.app.q().unwrap().ed.insert(&big);
    time("keystroke in a 1,000-line query", 200, || r.typed("x"));
    time("frame, 1,000-line query", 200, || _ = r.term.draw(|f| crate::ui::draw(f, &mut r.app)).unwrap());
    r.dry(1, vec![]);
    r.app.run(true);
    // Shuffled, mostly distinct values: sorted or repetitive data flatters sorts.
    let mut f = Frame::new(vec![Field::new("id", Ty::Int), Field::new("city", Ty::String)]);
    let mut seed = 7u64;
    for _ in 0..1_000_000 {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        f.cols[0].push_int((seed >> 34) as i64);
        f.cols[1].push_str(&format!("city {}", (seed >> 40) % 500_000));
    }
    f.len = 1_000_000;
    let (tab, run) = (r.app.tab().id, r.app.q().unwrap().run_id);
    r.app.update(Msg::First { tab, run, job: JobId::default(), res: Ok(FirstPage { frame: f, total: 1_000_000, affected: None }) });
    r.app.focus = Focus::Results;
    let side = |t: &str, by: i64| {
        let mut f = Frame::new([("id", Ty::Int), ("name", Ty::String), ("n", Ty::Int), ("v", Ty::Float)].map(|(n, t)| Field::new(n, t)).to_vec());
        for i in 0..1_000_000i64 {
            f.cols[0].push_int(i * 7919 % 1_000_003);
            f.cols[1].push_str(&format!("name {}", i % 5000));
            f.cols[2].push_int(if i % 100 == 0 { i + by } else { i });
            f.cols[3].push_float(i as f64 / 3.0);
        }
        f.len = 1_000_000;
        crate::grid::diff::Side { name: t.into(), frame: Arc::new(f), total: 1_000_000 }
    };
    let (a, b) = (side("a", 0), side("b", 1));
    let mut d = None;
    time("compare two results of 1M rows (aside)", 1, || d = crate::grid::diff::compare(&a, &b, &[]).ok());
    let mut d = d.unwrap();
    time("switch sides", 200, || d.flip());
    time("next change", 200, || _ = d.next_change(false, false));
    r.app.grid().unwrap().sheets.push(d);
    time("frame, comparison", 200, || {
        r.typed("C");
        r.term.draw(|f| crate::ui::draw(f, &mut r.app)).unwrap();
    });
    r.app.grid().unwrap().sheets.pop();
    time("frame, 1M-row grid", 200, || {
        r.typed("j");
        _ = r.term.draw(|f| crate::ui::draw(f, &mut r.app)).unwrap();
    });
    time("sort 1M integers, on the UI thread", 1, || r.typed("s"));
    time("  until the rows are there (aside)", 1, || r.settle());
    r.typed("l");
    time("sort 1M strings, on the UI thread", 1, || r.typed("S"));
    time("  until the rows are there (aside)", 1, || r.settle());
    let page = |i: i64| {
        let mut f = Frame::new(vec![Field::new("id", Ty::Int), Field::new("city", Ty::String)]);
        for n in 0..5000 {
            f.cols[0].push_int(n);
            f.cols[1].push_str(&format!("city {}", (n * 7919 + i) % 500_000));
        }
        f.len = 5000;
        f
    };
    let mut s = r.app.grid().unwrap().top().clone();
    s.append(page(0));
    time("a page of 5,000 rows into 1M sorted ones", 10, || s.append(page(1)));
    drop(s);
    time("undo both sorts", 1, || r.typed("u"));
    time("start a count of 1M rows (runs aside)", 3, || r.typed("Fq"));
    let f = sales(1_000_000);
    let s = crate::grid::sheet::Sheet::new("s", crate::grid::sheet::Kind::Data, Arc::new(f));
    let mut p = crate::grid::chart::suggest(&s).unwrap();
    time("what to draw of 1M rows", 20, || p = crate::grid::chart::suggest(&s).unwrap());
    let mut c = None;
    time("chart of 1M rows (aside)", 3, || c = crate::grid::chart::build(&s, &p));
    p.split = Some(2);
    time("chart of 1M rows, split (aside)", 3, || c = crate::grid::chart::build(&s, &p));
    r.app.grid().unwrap().sheets.push(c.unwrap());
    time("frame, chart", 200, || {
        r.typed("h");
        _ = r.term.draw(|f| crate::ui::draw(f, &mut r.app)).unwrap();
    });
    r.app.grid().unwrap().sheets.pop();
    let tab = r.app.tab().id;
    r.app.theme = crate::ui::theme::Theme::full("midnight");
    r.app.show(What::Rows(tab));
    time("frame, rows arriving", 50, || _ = r.term.draw(|f| crate::ui::draw(f, &mut r.app)).unwrap());
    let was = std::mem::replace(&mut r.app.q().unwrap().state, RunState::Running { since: Instant::now() - Duration::from_secs(9), job: None, cancel: false, live: None, usual: None });
    time("frame, query running", 200, || _ = r.term.draw(|f| crate::ui::draw(f, &mut r.app)).unwrap());
    r.app.q().unwrap().state = was;
    time("how long a query usually takes", 20, || _ = r.app.usual("select * from shop.orders where id = 3", "p"));
    time("filter 1M rows and undo", 3, || r.typed("=u"));
}

/// What a heavy user has after a year. Everything is made up.
struct Heavy {
    projects: usize,
    datasets: usize,
    tables: usize,
    queries: usize,
    tabs: usize,
    files: usize,
    schemas: usize,
}

impl Heavy {
    fn table(i: usize) -> String {
        const A: [&str; 8] = ["orders", "customers", "sessions", "invoices", "payments", "products", "shipments", "refunds"];
        const B: [&str; 5] = ["raw", "daily", "snapshot", "enriched", "summary"];
        format!("{}_{}_{i:02}", A[i % 8], B[i / 8 % 5])
    }
    fn dataset(i: usize) -> String {
        const A: [&str; 5] = ["mart", "staging", "finance", "marketing", "logs"];
        format!("{}_{i:02}", A[i % 5])
    }
    fn project(i: usize) -> String {
        if i == 0 { "p".into() } else { format!("{}-data-{i:03}", ["acme", "globex", "initech", "umbrella"][i % 4]) }
    }
    fn sql(&self, i: usize) -> String {
        let t = |k: usize| format!("`{}.{}.{}`", Self::project(if i % 3 == 0 { k % self.projects } else { 0 }), Self::dataset(k % self.datasets), Self::table(k % self.tables));
        let mut s = format!(
            "-- report {i}\nSELECT a.customer_id, a.country, date_trunc(a.created_at, month) AS month,\n  count(*) AS orders_{}, sum(a.net_amount) AS revenue\nFROM {} AS a\nLEFT JOIN {} AS b ON a.customer_id = b.customer_id\nWHERE a.created_at >= '2026-{:02}-{:02}' AND b.city = 'city {i}'\nGROUP BY 1, 2, 3\nORDER BY revenue DESC\nLIMIT {}",
            i % 97,
            t(i * 7),
            t(i * 13 + 1),
            i % 12 + 1,
            i % 28 + 1,
            i % 500 + 1
        );
        // One in a hundred is as long as generated SQL gets.
        while i % 100 == 0 && s.len() < 50_000 {
            let n = s.len();
            s += &format!("\nUNION ALL SELECT customer_id_{n}, country, month, orders, revenue FROM {} WHERE region = 'r{n}'", t(n));
        }
        s
    }
    fn infos(&self) -> Vec<TableInfo> {
        let fields: Vec<Field> = (0..40).map(|i| Field::new(&format!("column_{i}"), Ty::String)).collect();
        (0..self.schemas).map(|i| TableInfo { r: TableRef::new(&Self::project(i / self.tables / self.datasets), &Self::dataset(i / self.tables % self.datasets), &Self::table(i % self.tables)), kind: "TABLE".into(), fields: fields.clone(), ..Default::default() }).collect()
    }
    fn open(&self, dir: &std::path::Path) -> Rig {
        let mut store = Store::open(&dir.join("data")).unwrap();
        for p in 0..self.projects {
            let name = Self::project(p);
            let ds: Vec<Dataset> = (0..self.datasets).map(|d| Dataset { id: Self::dataset(d), location: "EU".into() }).collect();
            store.cache_put(&format!("ds/{name}"), &(&name, &ds));
            for d in &ds {
                let ts: Vec<TableItem> = (0..self.tables).map(|t| TableItem { id: Self::table(t), kind: "TABLE".into(), rows: t as i64 * 1000, bytes: 1 << 30, modified: 1_790_000_000_000, ..Default::default() }).collect();
                store.cache_put(&format!("tb/{name}.{}", d.id), &(&name, &d.id, &ts));
            }
        }
        store.cache_put("projects", &(0..self.projects).map(Self::project).collect::<Vec<_>>());
        for i in self.infos() {
            store.cache_put(&format!("ti/{}", i.r.full()), &i);
        }
        let now = util::now_ms();
        let old: Vec<HistoryItem> = (0..self.queries).map(|i| HistoryItem { sql: self.sql(i), project: "p".into(), at: now - i as i64 * 600_000, ms: 1500, bytes: 1 << 30, rows: 10, ..Default::default() }).collect();
        let spend: Vec<_> = (0..self.queries).map(|i| (format!("job{i}"), now - i as i64 * 600_000, 1 << 30)).collect();
        store.import(&old, &spend).unwrap();
        let tabs: Vec<SavedTab> = (0..self.tabs).map(|i| SavedTab { title: format!("tab {i}"), sql: self.sql(i * 100), project: "p".into(), ..Default::default() }).collect();
        store.save_workspace("default", "p", &tabs, 0, true).unwrap();
        let files = dir.join("queries");
        for i in 0..self.files {
            crate::queries::save(&files, &format!("team{}/report_{i}", i % 20), &self.sql(i + 1)).unwrap();
        }
        drop(store);
        self.start(dir)
    }
    fn start(&self, dir: &std::path::Path) -> Rig {
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let cfg = Config { project: Some("p".into()), vim: false, queries_dir: dir.join("queries").display().to_string(), dashboards_dir: dir.join("boards").display().to_string(), ..Default::default() };
        let app = App::new(cfg, Store::open(&dir.join("data")).unwrap(), rt.handle().clone(), tx).unwrap();
        Rig { app, term: Terminal::new(TestBackend::new(200, 60)).unwrap(), _rt: rt, _rx: rx }
    }
}

/// `cargo test --release perf_heavy -- --ignored --nocapture`
#[test]
#[ignore = "prints timings"]
fn perf_heavy() {
    fn time<T>(name: &str, f: impl FnOnce() -> T) -> T {
        let t = Instant::now();
        let x = f();
        println!("{name:<58}{:>10.2} ms", t.elapsed().as_secs_f64() * 1000.0);
        x
    }
    fn keys(r: &mut Rig, name: &str, s: &str) {
        let mut all = vec![];
        let mut draw = vec![];
        for c in s.chars() {
            let t = Instant::now();
            r.typed(&c.to_string());
            all.push(t.elapsed().as_secs_f64() * 1000.0);
            let t = Instant::now();
            r.term.draw(|f| crate::ui::draw(f, &mut r.app)).unwrap();
            draw.push(t.elapsed().as_secs_f64() * 1000.0);
        }
        let show = |v: &[f64]| v.iter().map(|x| format!("{x:.1}")).collect::<Vec<_>>().join(" ");
        println!("{name:<44} keys {}  | frames {}", show(&all), show(&draw));
    }
    let h = Heavy { projects: 100, datasets: 50, tables: 40, queries: 50_000, tabs: 40, files: 2000, schemas: 3000 };
    let dir = tempfile::tempdir().unwrap();
    let mut r = time("create", || h.open(dir.path()));
    drop(r);
    r = time("start", || h.start(dir.path()));
    r.app.update(Msg::CachedSchemas(h.infos()));
    time("the rest of the history", || r.app.whole_history());
    assert_eq!(r.app.history.len(), h.queries);
    let frame = |r: &mut Rig| _ = r.term.draw(|f| crate::ui::draw(f, &mut r.app)).unwrap();
    time("first frame", || frame(&mut r));
    time("frame", || frame(&mut r));
    r.ctrl('t');
    time("frame, start screen", || frame(&mut r));
    time("frame, start screen again", || frame(&mut r));

    time("Ctrl+K", || r.ctrl('k'));
    time("  frame", || frame(&mut r));
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    time("Ctrl+K again", || r.ctrl('k'));
    keys(&mut r, "Ctrl+K orders", "orders");
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    r.ctrl('k');
    keys(&mut r, "Ctrl+K #customers", "#customers");
    r.key(KeyCode::Esc, KeyModifiers::NONE);

    time("Ctrl+R", || r.ctrl('r'));
    time("  frame", || frame(&mut r));
    keys(&mut r, "Ctrl+R customers", "customers");
    r.ctrl('u');
    keys(&mut r, "Ctrl+R custmers (typo)", "custmers");
    time("  Down", || r.key(KeyCode::Down, KeyModifiers::NONE));
    r.key(KeyCode::Esc, KeyModifiers::NONE);

    time("find table", || r.app.act(Action::FindTable));
    keys(&mut r, "find table orders", "orders");
    r.key(KeyCode::Esc, KeyModifiers::NONE);

    time("Ctrl+E", || r.ctrl('e'));
    time("  frame", || frame(&mut r));
    keys(&mut r, "explorer filter", "/orders");
    let answer = |n: usize| Msg::Tables(Heavy::project(1 + n / 50), Heavy::dataset(n % 50), Ok((0..40).map(|t| TableItem { id: Heavy::table(t), kind: "TABLE".into(), ..Default::default() }).collect()));
    time("100 listings arrive, explorer filtered", || (0..100).for_each(|n| r.app.update(answer(n))));
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    r.app.explorer.filter.clear();
    r.app.focus = Focus::Editor;
    r.app.rebuild_nodes();
    time("100 listings arrive", || (0..100).for_each(|n| r.app.update(answer(n))));
    r.ctrl('k');
    time("100 listings arrive, Ctrl+K open", || (0..100).for_each(|n| r.app.update(answer(n))));
    r.key(KeyCode::Esc, KeyModifiers::NONE);

    keys(&mut r, "editor", "select * from ord");
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    r.ctrl('u');
    r.typed("select a.customer_id, a.country from mart_00.orders_raw_00 a");
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    keys(&mut r, "editor, more of it", " where a.country = 'x'");
    r.dry(1000, vec![]);
    time("press run", || r.key(KeyCode::F(5), KeyModifiers::NONE));
    time("the answer arrives, and goes to history", || r.answer(9, 9));
    r.app.tabs.truncate(h.tabs);
    r.app.switch(0);
    r.typed("x");
    time("save tabs", || r.app.save_tabs());
    r.typed("x");
    time("save tabs again", || r.app.save_tabs());
    time("switch tab", || r.app.switch(3));
    let now = util::now_ms();
    let page = |n: usize| (0..500).map(|i| Job { id: JobId { id: format!("n{n}_{i}"), ..Default::default() }, kind: "QUERY".into(), sql: h.sql(100_000 + n * 500 + i), created: now + i as i64, billed: 1 << 30, ..Default::default() }).collect::<Vec<_>>();
    time("import 500 jobs", || r.app.update(Msg::Imported("p".into(), page(0))));
    time("import 500 jobs", || r.app.update(Msg::Imported("p".into(), page(1))));
    time("import 1 job", || r.app.update(Msg::Imported("p".into(), page(2)[..1].to_vec())));
    r.ctrl('r');
    r.typed("cust");
    time("import 500 jobs, Ctrl+R open", || r.app.update(Msg::Imported("p".into(), page(3))));
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    time("spend today", || r.app.store.spend_since(util::midnight_ms()));
    time("usual", || r.app.usual("select * from shop.orders where id = 3", "p"));
    time("follow", || r.app.follow("select * from shop.orders where id = 3"));
    time("vault", || r.app.store.vault_stats(&r.app.history, &r.app.cat.usage));
    time("browse all tables", || r.app.browse());
    time("  frame", || frame(&mut r));
    time("100 listings arrive, browsing", || (0..100).for_each(|n| r.app.update(answer(n))));
    time("  and the views catch up", || {
        r.app.timers.catalog_at = Some(Instant::now());
        r.app.tick();
    });
}

/// Pointer movement comes in floods, and most of it changes nothing.
#[test]
fn moving_over_cells_needs_no_frame() {
    let mut r = Rig::new(120, 30);
    r.app.q().unwrap().state = RunState::Done;
    r.app.q().unwrap().grid = Some(Grid::new(Sheet::new("cities", Kind::Data, Arc::new(rows(0, 9))), None, 9, 1));
    r.app.focus = Focus::Results;
    r.screen();
    let cells: Vec<_> = r.app.pointer.hits.iter().filter(|h| matches!(h.1, Hit::GridCell(..))).map(|h| h.0).collect();
    let to = |r: &mut Rig, x, y| {
        r.app.redraw = false;
        r.app.update(Msg::Input(Event::Mouse(MouseEvent { kind: MouseEventKind::Moved, column: x, row: y, modifiers: KeyModifiers::NONE })));
        r.app.redraw
    };
    to(&mut r, cells[0].x, cells[0].y);
    assert!(!to(&mut r, cells[1].x, cells[1].y), "another cell looks the same");
    assert!(to(&mut r, 5, 0), "a button lights up");
    assert!(to(&mut r, cells[0].x, cells[0].y), "and goes out");
    // A key and a movement that arrive together.
    r.app.redraw = false;
    r.app.update(Msg::Input(Event::Key(KeyEvent::from(KeyCode::Down))));
    r.app.update(Msg::Input(Event::Mouse(MouseEvent { kind: MouseEventKind::Moved, column: cells[1].x, row: cells[1].y, modifiers: KeyModifiers::NONE })));
    assert!(r.app.redraw, "the key still needs its frame");
}

#[test]
fn new_tables_show_up_in_a_filtered_explorer() {
    let mut r = Rig::new(120, 40);
    let project = r.app.project.clone();
    let table = |id: &str| TableItem { id: id.into(), kind: "TABLE".into(), ..Default::default() };
    r.app.update(Msg::Tables(project.clone(), "shop".into(), Ok(vec![table("orders")])));
    r.ctrl('e');
    r.typed("/ord");
    assert!(r.screen().contains("orders"));
    r.app.update(Msg::Tables(project, "shop".into(), Ok(vec![table("orders"), table("ordinary")])));
    r.typed("i");
    assert!(r.screen().contains("ordinary"), "{}", r.screen());
}

/// Comprehensive v0.37 before/after benchmark suite for Editor, SQL, UI, Pickers,
/// Catalog, Startup, Mouse/Chart, and AI Chat paths.
///   cargo test --release perf_v37_app -- --ignored --nocapture
#[test]
#[ignore = "prints timings"]
fn perf_v37_app() {
    // `BENCH=name` repeats one of them for some seconds, for a profiler.
    let only = std::env::var("BENCH").ok();
    let bench = |name: &str, runs: usize, f: &mut dyn FnMut()| {
        if let Some(o) = &only {
            let start = Instant::now();
            if o != name {
                return;
            }
            eprintln!("BENCHING");
            loop {
                f();
                if start.elapsed().as_secs() > 4 {
                    std::process::exit(0);
                }
            }
        }
        let mut ms = Vec::with_capacity(runs);
        for _ in 0..runs {
            let t = Instant::now();
            f();
            ms.push(t.elapsed().as_secs_f64() * 1000.0);
        }
        ms.sort_by(f64::total_cmp);
        eprintln!("BENCH|{name}|{:.3}", ms[ms.len() / 2]);
    };

    let ctes_leading_comma = |n: usize| {
        let body = "  select\n    day\n    , country\n    , count(*) as orders\n    , sum(amount) as revenue\n  from {}\n  where status != 'x' and amount > 0\n  group by 1, 2\n";
        let one = |i: usize| format!("c{i} as (\n{})", body.replace("{}", &if i == 0 { "shop.orders".into() } else { format!("c{}", i - 1) }));
        format!("with {}\nselect * from c{}", (0..n).map(one).collect::<Vec<_>>().join(",\n"), n - 1)
    };
    let open = |sql: &str, at: usize| {
        let mut r = Rig::new(200, 60);
        r.app.update(Msg::Input(Event::Paste(sql.into())));
        r.app.q().unwrap().ed.cur = at;
        r.screen();
        r
    };

    // 1. 20k lines: leading-comma key, Dry::Ok 60 frames, Schema sidebar, VisualBlock >,
    //    selection mouse-move, cursor move + draw, Editor::find, Vim undo
    let sql20k = ctes_leading_comma(2000);
    let mid = sql20k.len() / 2;
    let comma_at = mid + sql20k[mid..].find(", sum(amount)").unwrap() + 13;
    {
        let mut r = open(&sql20k, comma_at);
        bench("editor_20k_leading_comma_key", 20, &mut || {
            r.typed("a");
            r.term.draw(|f| crate::ui::draw(f, &mut r.app)).unwrap();
        });
        // Dry::Ok frame draw (triggers lint + lint_target on partitioned table!)
        r.dry(1 << 30, vec![]);
        bench("editor_20k_dry_ok_60_frames", 5, &mut || {
            for _ in 0..60 {
                r.term.draw(|f| crate::ui::draw(f, &mut r.app)).unwrap();
            }
        });
        // Schema sidebar open on 20k lines
        r.app.layout.show_columns = true;
        bench("editor_20k_schema_sidebar_key", 15, &mut || {
            r.typed("a");
            r.term.draw(|f| crate::ui::draw(f, &mut r.app)).unwrap();
        });
        r.app.layout.show_columns = false;
        // Cursor move + draw on 20k lines
        bench("editor_20k_cursor_move_draw", 30, &mut || {
            r.key(KeyCode::Down, KeyModifiers::NONE);
            r.term.draw(|f| crate::ui::draw(f, &mut r.app)).unwrap();
        });
        // Selection + 200 mouse moves (tests target()->runnable() + think())
        r.ctrl('a');
        bench("editor_20k_sel_200_mouse_moves", 5, &mut || {
            for i in 0..200u16 {
                let ev = Event::Mouse(MouseEvent {
                    kind: MouseEventKind::Moved,
                    column: 10 + (i % 40),
                    row: 5 + (i % 10),
                    modifiers: KeyModifiers::NONE,
                });
                r.app.update(Msg::Input(ev));
            }
        });
        // Editor::find on 20k lines
        r.app.q().unwrap().ed.search = "revenue".into();
        bench("editor_20k_find", 15, &mut || {
            assert!(r.app.q().unwrap().ed.find(false, false));
        });
        // Vim undo on 20k lines
        r.app.q().unwrap().ed.vim.on = true;
        r.app.q().unwrap().ed.vim.mode = crate::editor::vim::Mode::Normal;
        bench("editor_20k_vim_undo_redo", 10, &mut || {
            r.typed("u");
            r.ctrl('r');
        });
    }
    {
        let mut r = open(&sql20k, 0);
        let ed = &mut r.app.q().unwrap().ed;
        (ed.vim.on, ed.vim.mode) = (true, crate::editor::vim::Mode::Normal);
        bench("editor_20k_visual_block_indent", 3, &mut || {
            r.ctrl('v');
            r.typed("G>");
            r.typed("u");
        });
    }

    // 2. 300 KB single-line query (key + frame)
    {
        let sql300 = "select a.id,b.city from shop.orders a join shop.customers b on a.id=b.id where a.day>'2026-01-01' union all ".repeat(2800);
        let at = sql300.len() / 2 + sql300[sql300.len() / 2..].find("where ").unwrap() + 6;
        let mut r = open(&sql300, at);
        bench("editor_300kb_line_key_and_frame", 20, &mut || {
            r.typed("a");
            r.term.draw(|f| crate::ui::draw(f, &mut r.app)).unwrap();
        });
    }

    // 3. 200k table completion
    {
        let mut r = open("select * from ", 14);
        for d in 0..400 {
            let ids = (0..500).map(|i| format!("{}_{d}_{i}", ["orders", "customers", "events", "sessions"][i % 4]));
            r.app.cat.tables.insert(("p".into(), format!("dataset_{d}")), ids.map(|id| TableItem { id, kind: "TABLE".into(), ..Default::default() }).collect());
        }
        bench("complete_200k_tables_ord", 5, &mut || {
            r.app.q().unwrap().ed.set("select * from ");
            r.app.q().unwrap().ed.cur = 14;
            r.typed("ord");
        });
    }

    // 4. Chart 10,000-point hover 60 frames
    {
        let mut r = Rig::new(200, 60);
        let mut f = Frame::new(vec![Field::new("ts", Ty::Timestamp), Field::new("val", Ty::Float)]);
        f.reserve(10_000);
        for i in 0..10_000i64 {
            f.cols[0].push_int(1_700_000_000_000_000 + i * 3_600_000_000);
            f.cols[1].push_float((i as f64).sin() * 100.0 + 200.0);
        }
        f.len = 10_000;
        let s = Sheet::new("c", Kind::Data, Arc::new(f));
        let mut spec = crate::grid::chart::suggest(&s).unwrap();
        spec.grain = Some(crate::grid::chart::Grain::Hour);
        let cs = crate::grid::chart::build(&s, &spec).unwrap();
        r.app.q().unwrap().state = RunState::Done;
        r.app.q().unwrap().grid = Some(Grid::new(cs, None, 10_000, 1));
        r.app.focus = Focus::Results;
        r.screen();
        bench("chart_10k_hover_60_frames", 5, &mut || {
            for i in 0..60u16 {
                r.app.pointer.hover = Some((20 + i * 2, 35));
                r.term.draw(|f| crate::ui::draw(f, &mut r.app)).unwrap();
            }
        });
    }

    // 5. Grid 200 mouse moves across cells (latency + spurious redraw count!)
    {
        let mut r = Rig::new(200, 60);
        let mut f = Frame::new((0..15).map(|i| Field::new(&format!("col_{i}"), if i % 2 == 0 { Ty::Int } else { Ty::String })).collect());
        f.reserve(1000);
        for row in 0..1000 {
            for (i, col) in f.cols.iter_mut().enumerate() {
                if i % 2 == 0 {
                    col.push_int(row as i64);
                } else {
                    col.push_str("sample_text_val");
                }
            }
        }
        f.len = 1000;
        r.app.q().unwrap().state = RunState::Done;
        r.app.q().unwrap().grid = Some(Grid::new(Sheet::new("g", Kind::Data, Arc::new(f)), None, 1000, 1));
        r.app.focus = Focus::Results;
        r.screen();
        let mut redraws = 0usize;
        bench("grid_200_mouse_moves", 5, &mut || {
            redraws = 0;
            for i in 0..200u16 {
                r.app.redraw = false;
                let ev = Event::Mouse(MouseEvent {
                    kind: MouseEventKind::Moved,
                    column: 12 + (i % 120),
                    row: 28 + (i % 20),
                    modifiers: KeyModifiers::NONE,
                });
                r.app.update(Msg::Input(ev));
                if r.app.redraw {
                    redraws += 1;
                    r.term.draw(|f| crate::ui::draw(f, &mut r.app)).unwrap();
                }
            }
        });
        eprintln!("BENCH|grid_200_mouse_moves_redraws|{redraws}");
    }

    // 6. AI Chat 15 turns (with thinking + expanded SQL diffs + live draft) 60 frames
    {
        let mut r = Rig::new(200, 60);
        r.app.q().unwrap().bottom = BottomView::Ai;
        let thought = "Analyzing partition pruning and join cardinality across historical partitions.\n".repeat(400);
        let prev_sql = (0..60).map(|i| format!("  col_{i},")).collect::<Vec<_>>().join("\n");
        let new_sql = (0..60).map(|i| format!("  col_{i} AS c_{i},")).collect::<Vec<_>>().join("\n");
        for i in 0..15 {
            r.app.q().unwrap().ai_thread.turns.push(crate::app::ai_chat::AiTurn {
                user: format!("Optimize query turn {i} with partition filter and `date_trunc`"),
                reply: "Here is the **optimized** query with `event_date >= CURRENT_DATE() - 7`:\n- Pruned partitions\n- Reduced scan by 94%".into(),
                sql: Some(new_sql.clone()),
                prev_sql: Some(prev_sql.clone()),
                prev_bytes: Some(1 << 30),
                new_bytes: Some(64 << 20),
                bad: false,
                applied: true,
                thought: Some((1200, "Claude".into(), thought.clone())),
                provider: "Claude".into(),
                grounded: vec!["orders".into()],
                note: None,
                show_sql: i >= 12,
                show_thought: i == 14,
                ..Default::default()
            });
        }
        r.app.q().unwrap().ai_thread.input = overlay::Input::new("now also group by country and channel");
        r.screen();
        bench("ai_chat_15_turns_60_frames", 5, &mut || {
            for _ in 0..60 {
                r.term.draw(|f| crate::ui::draw(f, &mut r.app)).unwrap();
            }
        });
    }

    // 7. Heavy user (100 projects, 200k tables, 50k history, 2k files, 3k schemas, 40 tabs)
    {
        let h = Heavy { projects: 100, datasets: 50, tables: 40, queries: 50_000, tabs: 40, files: 2000, schemas: 3000 };
        let dir = tempfile::tempdir().unwrap();
        let mut r = h.open(dir.path());
        drop(r);
        bench("heavy_app_new_start", 3, &mut || {
            let r2 = h.start(dir.path());
            drop(r2);
        });
        r = h.start(dir.path());
        r.app.update(Msg::CachedSchemas(h.infos()));
        r.app.whole_history();

        // Start screen 60 frames on Idle tab with 50k history
        r.ctrl('t');
        bench("start_screen_60_frames_50k", 3, &mut || {
            for _ in 0..60 {
                r.term.draw(|f| crate::ui::draw(f, &mut r.app)).unwrap();
            }
        });

        // history_ghost on 50k history
        r.app.q().unwrap().ed.set("SELECT a.customer_id");
        r.app.q().unwrap().ed.cur = 20;
        bench("history_ghost_50k_key", 10, &mut || {
            r.typed(" ");
            r.key(KeyCode::Backspace, KeyModifiers::NONE);
        });

        // Ctrl+K open & typing "sql" (O(N^2) `also` dedup!)
        bench("ctrl_k_open_heavy", 3, &mut || {
            r.ctrl('k');
            r.key(KeyCode::Esc, KeyModifiers::NONE);
        });
        bench("ctrl_k_type_sql_2k_files", 3, &mut || {
            r.ctrl('k');
            r.typed("sql");
            r.key(KeyCode::Esc, KeyModifiers::NONE);
        });

        // Explorer `/` typing "orders"
        r.ctrl('e');
        r.typed("/");
        bench("explorer_filter_orders_200k", 3, &mut || {
            r.app.explorer.filter.clear();
            r.typed("orders");
        });
        r.key(KeyCode::Esc, KeyModifiers::NONE);
        r.key(KeyCode::Esc, KeyModifiers::NONE);
        r.app.focus = Focus::Editor;

        // browse() open 200k tables
        bench("browse_open_200k", 3, &mut || {
            r.app.tabs.retain(|t| !matches!(t.kind, TabKind::Catalog(_)));
            r.app.browse();
        });
        r.app.tabs.retain(|t| !matches!(t.kind, TabKind::Catalog(_)));
        r.app.switch(0);

        // rank_catalog_tables 200k
        bench("rank_catalog_tables_200k", 3, &mut || {
            let _ = crate::app::work::rank_catalog_tables(&r.app.cat, &r.app.project, "orders revenue customers", &[]);
        });

        // save_tabs with 40 tabs having AI threads
        for tab in &mut r.app.tabs {
            if let TabKind::Query(q) = &mut tab.kind {
                for _i in 0..8 {
                    q.ai_thread.turns.push(crate::app::ai_chat::AiTurn {
                        user: "summarize daily revenue".into(),
                        reply: "Done.".into(),
                        sql: Some("SELECT 1".into()),
                        prev_sql: None,
                        prev_bytes: None,
                        new_bytes: None,
                        bad: false,
                        applied: true,
                        thought: Some((500, "Claude".into(), "reasoning step ".repeat(150))),
                        provider: "Claude".into(),
                        grounded: vec![],
                        note: None,
                        show_thought: false,
                        show_sql: false,
                        ..Default::default()
                    });
                }
            }
        }
        r.app.save_tabs();
        r.typed("x");
        bench("save_tabs_40_with_ai_threads", 5, &mut || {
            r.typed("x");
            r.app.save_tabs();
        });
    }
}

#[test]
fn history_picker_follows_imports() {
    let mut r = Rig::new(140, 40);
    let job = |sql: &str, created| Job { kind: "QUERY".into(), sql: sql.into(), created, ..Default::default() };
    r.app.update(Msg::Imported("p".into(), vec![job("select old_one", 10)]));
    r.ctrl('r');
    r.typed("one");
    let newer = vec![job("select new_one", 30), job("/* {\"app\": \"dbt\"} */ select one", 40), job("select one_more", 20)];
    r.app.update(Msg::Imported("p".into(), newer));
    let s = r.screen();
    assert!(s.contains("3 / 3") && s.contains("new_one") && !s.contains("dbt"), "{s}");
    r.typed("\n");
    assert_eq!(r.text(), "select old_one", "the highlighted query stays selected");
}

/// Runs and imports change a few entries in memory. Reading everything from the
/// store again must give the same.
#[test]
fn history_in_memory_matches_the_store() {
    let mut r = Rig::new(140, 40);
    let job = |sql: &str, created| Job { id: JobId { id: format!("{sql}{created}"), ..Default::default() }, kind: "QUERY".into(), sql: sql.into(), created, bytes: created, billed: 7, ..Default::default() };
    let table = |n: i64| TableRef::new("p", "shop", &format!("t{n}"));
    let now = util::now_ms();
    r.app.update(Msg::Imported("p".into(), vec![job("select 1 from shop.t1", now - 50), job("select 2 from shop.t2", now - 60)]));
    r.app.update(Msg::Imported("p".into(), vec![job("select 3 from shop.t3", now - 70), job("select  2 from shop.t2", now - 40), job("select 2 from shop.t2", now - 90)]));
    r.typed("select 3 from shop.t3");
    for _ in 0..2 {
        r.key(KeyCode::F(5), KeyModifiers::NONE);
        r.dry(1000, vec![]);
        r.answer(3, 3);
    }
    let star = r.app.history.iter().position(|h| h.sql.contains("t1")).unwrap();
    r.app.history[star].starred = true;
    r.app.store.star(r.app.history[star].id, true).unwrap();
    r.app.update(Msg::Imported("p".into(), vec![job("select 1 from shop.t1", now + 100_000), job("select 4 from shop.t4", now + 200_000)]));
    let all = |a: &App| a.history.iter().map(|h| format!("{h:?}")).collect::<Vec<_>>();
    let (kept, spent, used) = (all(&r.app), r.app.spend_today, r.app.cat.usage.clone());
    assert_eq!(kept.len(), 4);
    assert!(r.app.history[0].sql.contains("t4") && r.app.history[1].starred && r.app.history[2].runs == 3, "{kept:#?}");
    assert_eq!(used[&table(2)], 1, "the same query in another layout is not a second one");
    r.app.reload_history();
    assert_eq!((all(&r.app), r.app.spend_today, r.app.cat.usage.clone()), (kept, spent, used));
    r.ctrl('t');
    r.typed("select 4 fr");
    assert_eq!(r.app.q().unwrap().ghost.as_ref().unwrap().0, "om shop.t4", "imported queries are predicted");
}

#[test]
fn forgetting_a_query_leaves_the_others_in_place() {
    let mut r = Rig::new(140, 40);
    let job = |sql: &str, created| Job { kind: "QUERY".into(), sql: sql.into(), created, ..Default::default() };
    r.app.update(Msg::Imported("p".into(), vec![job("select secret from orders", 30), job("select one from orders", 20), job("select two from orders", 10)]));
    r.ctrl('r');
    r.ctrl('d');
    let s = r.screen();
    assert!(s.contains("2 / 2") && !s.contains("secret"), "{s}");
    r.key(KeyCode::Down, KeyModifiers::NONE);
    r.ctrl('s');
    assert!(r.screen().contains("★"), "a star shows at once");
    r.typed("\n");
    assert_eq!(r.text(), "select two from orders");
    r.ctrl('u');
    r.ctrl('k');
    r.typed("#secret");
    assert!(r.screen().contains("Nothing matches"), "it stays forgotten");
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    r.typed("select sec");
    assert!(r.app.q().unwrap().ghost.is_none(), "and is not predicted");
}

#[test]
fn an_open_finder_shows_sizes_that_arrive() {
    let mut r = Rig::new(140, 40);
    let items = |ids: &[&str], rows| ids.iter().map(|t| TableItem { id: (*t).into(), kind: "TABLE".into(), rows, bytes: 1 << 30, modified: rows, ..Default::default() }).collect::<Vec<_>>();
    r.ctrl('k');
    r.typed("@customers");
    assert!(!r.screen().contains("1.0 GB"));
    // Another table comes first now; the line still means the same one.
    r.app.update(Msg::Tables("p".into(), "shop".into(), Ok(items(&["a", "customers", "orders"], 4321))));
    let s = r.screen();
    assert!(s.lines().any(|l| l.contains("shop.customers") && l.contains("4,321 rows · 1.0 GB")), "{s}");
    r.typed("\n");
    assert!(matches!(&r.app.tab().kind, TabKind::Table(t) if t.r.table == "customers"));
}

#[test]
fn history_search_prefers_whole_words() {
    let mut r = Rig::new(140, 40);
    let job = |sql: &str, created| Job { kind: "QUERY".into(), sql: sql.into(), created, ..Default::default() };
    let noise = "select count(*) as u, sum(size) t from orders m where e = r and s";
    r.app.update(Msg::Imported("p".into(), vec![job(noise, 30), job("select 1 from customers where city = 2", 10), job("select 2 from customers", 20)]));
    r.ctrl('r');
    r.typed("customers");
    assert!(r.screen().contains("2 / 3"));
    r.typed(" city\n");
    assert_eq!(r.text(), "select 1 from customers where city = 2");
    r.ctrl('r');
    r.typed("custmers");
    assert!(!r.screen().contains("Nothing matches"), "typos fall back to fuzzy search");
}

#[test]
fn cancelling_is_not_an_error() {
    let mut r = Rig::new(120, 40);
    r.app.q().unwrap().state = RunState::Failed("Job execution was cancelled: User requested cancellation".into());
    let s = r.screen();
    assert!(s.contains("CANCELLED") && !s.contains("repairs"), "{s}");
}

#[test]
fn late_reply_after_cancel_is_ignored() {
    let mut r = Rig::new(120, 40);
    r.typed("select * from shop.orders");
    r.dry(10, vec![]);
    r.key(KeyCode::F(5), KeyModifiers::NONE);
    let (tab, run) = (r.app.tab().id, r.app.q().unwrap().run_id);
    r.app.update(Msg::First { tab, run, job: JobId::default(), res: Err(anyhow::anyhow!("Query was cancelled")) });
    r.answer(5, 5);
    assert!(r.app.grid().is_none() && r.screen().contains("CANCELLED"));
    r.key(KeyCode::F(5), KeyModifiers::NONE);
    r.answer(5, 5);
    assert!(r.screen().contains("5 rows"), "the tab can run again at once");
}

impl Rig {
    fn vim() -> Self {
        let mut r = Self::new(140, 40);
        r.app.act(Action::ToggleVim);
        r
    }
    fn click(&mut self, b: MouseButton, h: &Hit) {
        self.screen();
        let r = self.app.pointer.hits.iter().rev().find(|x| x.1 == *h).unwrap_or_else(|| panic!("{h:?} is not on screen")).0;
        self.mouse(MouseEventKind::Down(b), r.x, r.y);
        self.mouse(MouseEventKind::Up(b), r.x, r.y);
    }
    fn mouse(&mut self, kind: MouseEventKind, column: u16, row: u16) {
        self.app.update(Msg::Input(Event::Mouse(MouseEvent { kind, column, row, modifiers: KeyModifiers::NONE })));
    }
    fn with_rows(n: i64) -> Self {
        let mut r = Self::new(140, 40);
        r.typed("select * from shop.orders");
        r.dry(10, vec![]);
        r.key(KeyCode::F(5), KeyModifiers::NONE);
        r.answer(n, n as u64);
        r.key(KeyCode::Esc, KeyModifiers::NONE);
        r
    }
}

#[test]
fn vim_habits_work() {
    let mut r = Rig::vim();
    r.typed("iselect a, bb from t");
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    r.typed("0wciwx");
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    r.typed("ww.");
    assert_eq!(r.text(), "select x, x from t", ". repeats a change with its typed text");
    r.typed("uU");
    assert_eq!(r.text(), "select x, x from t");
    r.ctrl('w');
    assert_eq!(r.app.tabs.len(), 1);
    r.typed("j");
    assert_eq!(r.app.focus, Focus::Results);
    r.ctrl('w');
    r.typed("k:tabnew\n");
    assert_eq!(r.app.tabs.len(), 2);
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    r.typed("gT");
    assert_eq!(r.app.active, 0);
    r.typed(":%s/x/yy\n");
    assert_eq!(r.text(), "select yy, yy from t");
    r.typed(" tn");
    assert_eq!(r.app.tabs.len(), 3, "Space t n");
    // Typing in insert mode is never a command.
    r.typed("a b:c g");
    assert_eq!(r.text(), "a b:c g");
    r.ctrl('w');
    assert_eq!(r.text(), "a b:c ");
}

#[test]
fn one_box_finds_everything() {
    let mut r = Rig::new(140, 40);
    r.app.update(Msg::Imported("p".into(), vec![Job { kind: "QUERY".into(), sql: "select margin from x".into(), created: 5, ..Default::default() }]));
    r.key(KeyCode::Char('P'), KeyModifiers::CONTROL | KeyModifiers::SHIFT);
    r.typed("margin");
    assert!(r.screen().contains("select margin"));
    r.ctrl('u');
    r.typed("@custom\n");
    assert!(matches!(&r.app.tab().kind, TabKind::Table(t) if t.r.table == "customers"));
    r.ctrl('p');
    r.typed(">theme");
    assert!(r.screen().contains("Change theme"), "> reaches commands from any list");
}

#[test]
fn mouse_reaches_everything() {
    let mut r = Rig::with_rows(200);
    r.click(MouseButton::Right, &Hit::GridCell(1, 1));
    assert!(r.screen().contains("Keep only this value"));
    r.click(MouseButton::Left, &Hit::PickItem(0));
    assert_eq!(r.app.grid().unwrap().top().rows.len(), 133, "kept Rome");
    r.click(MouseButton::Left, &Hit::Filter(0));
    assert_eq!(r.app.grid().unwrap().top().rows.len(), 200);
    // The view scrolls; the cursor only follows to stay on screen.
    r.click(MouseButton::Left, &Hit::GridCell(9, 0));
    let at = r.app.pointer.hits.iter().find(|h| h.1 == Hit::GridCell(5, 0)).unwrap().0;
    r.mouse(MouseEventKind::ScrollDown, at.x, at.y);
    let s = r.app.grid().unwrap().top();
    assert_eq!((s.top, s.row), (3, 9));
    // A fast drag keeps hold of the divider.
    r.screen();
    let d = r.app.pointer.hits.iter().find(|h| h.1 == Hit::Splitter).unwrap().0;
    r.mouse(MouseEventKind::Down(MouseButton::Left), d.x + 5, d.y);
    r.mouse(MouseEventKind::Drag(MouseButton::Left), d.x + 5, 30);
    r.mouse(MouseEventKind::Up(MouseButton::Left), d.x + 5, 30);
    r.screen();
    let d = r.app.pointer.hits.iter().find(|h| h.1 == Hit::Splitter).unwrap().0;
    assert!((29..=31).contains(&d.y), "{}", d.y);
    r.click(MouseButton::Left, &Hit::CloseTab(0));
    assert_eq!(r.text(), "");
}

impl Rig {
    /// Answers the dry runs that try ideas for a cheaper query.
    fn proven(&mut self, list: Vec<super::saver::Saving>) {
        let of = self.app.savings.of;
        self.app.update(Msg::Savings { of, list, sizes: Default::default() });
    }
}

#[test]
fn cheaper_queries_are_proven_before_they_show() {
    use super::saver::{Saving, Way};
    let mut r = Rig::new(200, 40);
    r.typed("select * from shop.orders where day > 1");
    r.dry(10 << 30, vec![]);
    assert!(r.app.next.is_none(), "already filtered");
    r.ctrl('u');
    r.typed("select 1; select * from shop.orders");
    r.dry(10 << 30, vec![]);
    assert!(!r.screen().contains("Ctrl+N "), "hidden until a dry run accepts it");
    let s = |days, bytes| Saving { label: format!("Only the last {days} days of orders"), kind: "partition", what: Way::Edit(25..25, format!("\nwhere day >= {days}")), bytes };
    r.proven(vec![s(30, 400 << 20), s(7, 100 << 20)]);
    let text = r.screen();
    assert!(text.contains("Only the last 30 days") && text.contains("10.0 GB → 400 MB") && text.contains("$0.061 → $0.002"), "{text}");
    // All ideas are a click on the cost away.
    r.click(MouseButton::Left, &Hit::Do(Action::Cheaper));
    let text = r.screen();
    for want in ["Make this query cheaper", "Only the last 7 days", "−96%", "−99%"] {
        assert!(text.contains(want), "{want}\n{text}");
    }
    // Text added in front does not move the edit to the wrong place.
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    let ed = &mut r.app.q().unwrap().ed;
    ed.replace(0..0, "-- x\n");
    ed.go(ed.text().len(), false);
    r.ctrl('n');
    assert_eq!(r.text(), "-- x\nselect 1; select * from shop.orders\nwhere day >= 30");
    // An answer for an older text is dropped, and an empty one shows nothing.
    r.typed(" ");
    r.dry(9 << 30, vec![]);
    let old = (1, 1);
    r.app.update(Msg::Savings { of: old, list: vec![s(30, 5)], sizes: Default::default() });
    r.proven(vec![]);
    assert!(!r.screen().contains("Only the last"));
    r.app.act(Action::Cheaper);
    assert!(r.screen().contains("Nothing found that scans less"));
}

#[test]
fn an_expensive_query_offers_a_cheaper_one() {
    use super::saver::{Saving, Way};
    let mut r = Rig::new(120, 40);
    r.typed("select * from shop.orders limit 10");
    r.key(KeyCode::F(5), KeyModifiers::NONE);
    r.dry(1 << 40, vec![]);
    assert!(r.screen().contains("Run this query?"));
    let t = TableRef::new("p", "shop", "orders");
    r.proven(vec![Saving { label: "Preview orders instead, for free".into(), kind: "preview", what: Way::Preview(t.clone()), bytes: 0 }]);
    assert!(r.screen().contains("make it cheaper"));
    r.typed("c");
    assert!(r.screen().contains("free"));
    r.typed("\n");
    assert!(matches!(&r.app.tab().kind, TabKind::Table(x) if x.r == t && x.page == TablePage::Preview));
}

#[test]
fn past_queries_open_ready_to_edit() {
    let mut r = Rig::new(140, 40);
    let sql = "select city, count(*) as n, sum(amount) as total from shop.orders where city = 'Oslo' and amount > 10 group by city order by n desc";
    r.app.update(Msg::Imported("p".into(), vec![Job { kind: "QUERY".into(), sql: sql.into(), created: 5, ..Default::default() }]));
    r.ctrl('r');
    r.typed("oslo\n");
    let q = r.app.q().unwrap();
    assert!(q.ed.line_count() > 5 && q.ed.text()[q.ed.cur..].starts_with("'Oslo'"), "{}", q.ed.text());
}

#[test]
fn invented_names_are_not_suggested() {
    let mut r = Rig::new(120, 40);
    r.typed("select * from shop.orders where ");
    let ok = |r: &mut Rig, g: &str| plausible(&r.app.tabs[0].kind.query().unwrap().ed, g, "p", &r.app.cat);
    assert!(ok(&mut r, "city = 'x' and lower(city) = 'y' limit 5"));
    assert!(!ok(&mut r, "created_at > 1"));
    assert!(!starts_sane("selct 1 frm x"));
}

#[test]
fn a_restored_empty_tab_accepts_typing() {
    let mut r = Rig::vim();
    r.app.save_tabs();
    r.app.tabs.clear();
    r.app.restore(SavedTab { title: "query 1".into(), sql: String::new(), cursor: 0, project: "p".into(), ..Default::default() });
    r.typed("select 1");
    assert_eq!(r.text(), "select 1");
}

impl Rig {
    /// A result far too large to download, with 500 rows loaded.
    fn huge() -> Self {
        let mut r = Self::with_rows(500);
        let g = r.app.grid().unwrap();
        (g.total, g.loading) = (2_000_000_000, false);
        r
    }
    fn scope(&self) -> &slice::Scope {
        match &self.app.overlay {
            Some(overlay::Overlay::Scope(s)) => s,
            _ => panic!("no choice of engine on screen"),
        }
    }
    fn price(&mut self, sql: &str, bytes: u64) {
        let (tab, key) = (self.app.tab().id, self.scope().key);
        self.app.update(Msg::Priced { tab, key, res: Ok((sql.into(), bytes)) });
    }
    fn sliced(&mut self, frame: Frame, total: u64) {
        let (tab, key) = (self.app.tab().id, self.app.grid().unwrap().slicing.as_ref().unwrap().key);
        let job = JobId { project: "p".into(), id: "child".into(), location: "EU".into() };
        self.app.update(Msg::Sliced { tab, key, res: Ok((job, FirstPage { frame, total, affected: None })) });
    }
}

#[test]
fn huge_results_are_sliced_in_bigquery() {
    let mut r = Rig::huge();
    r.typed("l=");
    assert!(r.screen().contains("city = Oslo"));
    r.typed("\n");
    assert!(r.app.grid().unwrap().slicing.is_none(), "nothing runs before the price is known");
    r.price("select 1", 1 << 30);
    assert!(r.app.overlay.is_none(), "Enter was remembered");
    assert!(r.screen().contains("over every row"));
    r.sliced(rows(0, 3), 700_000_000);
    let s = r.screen();
    assert!(s.contains("› city = Oslo") && s.contains("of 700,000,000"), "{s}");
    // Counting the slice, then drilling into a count, stays exact.
    r.typed("F");
    assert_eq!(r.scope().total, 700_000_000);
    r.typed("\n");
    r.price("select 2", 5);
    let mut f = Frame::new(vec![Field::new("city", Ty::String), Field::new("count", Ty::Int)]);
    f.cols[0].push_str("Oslo");
    f.cols[1].push_int(700_000_000);
    f.len = 1;
    r.sliced(f, 1);
    assert!(r.screen().contains("› city = Oslo › freq city"));
    r.typed("\n");
    assert_eq!(r.scope().total, 700_000_000, "the drill-in filters the parent");
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    assert!(r.screen().contains("› city = Oslo › freq city"), "cancelling keeps the count");
    r.typed("q");
    assert_eq!(r.app.grid().unwrap().total, 700_000_000, "the rows that were counted");
    // The filter ran in BigQuery, but for the user it is a filter like any other.
    r.typed("q");
    assert_eq!(r.app.grid().unwrap().total, 700_000_000);
    assert!(r.screen().contains("This is the first view. u takes back"));
    r.typed("u");
    assert_eq!(r.app.grid().unwrap().total, 2_000_000_000);
}

#[test]
fn expensive_slices_ask_twice_and_loaded_rows_are_labelled() {
    let mut r = Rig::huge();
    r.typed("s\n");
    r.price("select 1", 10 << 40);
    assert!(r.screen().contains("Press Enter again"), "a remembered Enter must not spend $60");
    r.typed("j\n");
    let g = r.app.grid().unwrap();
    assert!(g.slicing.is_none() && g.loaded_only && g.top().sorts.len() == 1);
    assert!(r.screen().contains("loaded rows only"));
    // The choice sticks for this result until R asks again.
    r.typed("F");
    assert_eq!(r.app.grid().unwrap().sheets.len(), 2);
    r.typed("qR");
    assert!(r.scope().all);
}

/// Sales by day and channel, in no particular order.
fn sales(n: i64) -> Frame {
    let mut f = Frame::new([("id", Ty::Int), ("day", Ty::Date), ("channel", Ty::String), ("revenue", Ty::Float)].map(|(n, t)| Field::new(n, t)).to_vec());
    let start = chrono::NaiveDate::from_ymd_opt(2026, 1, 5).unwrap();
    for k in 0..n {
        let i = k * 7919 % n;
        f.cols[0].push_int(i);
        f.cols[1].push_str(&(start + chrono::Days::new((i % 90) as u64)).to_string());
        f.cols[2].push_str(["web", "app", "store"][(i % 3) as usize]);
        f.cols[3].push_float((i % 90) as f64);
    }
    f.len = n as usize;
    f
}

impl Rig {
    fn with_sales(w: u16, h: u16) -> Self {
        let mut r = Self::new(w, h);
        r.typed("select * from shop.orders");
        r.dry(10, vec![]);
        r.key(KeyCode::F(5), KeyModifiers::NONE);
        let (tab, run) = (r.app.tab().id, r.app.q().unwrap().run_id);
        r.app.update(Msg::First { tab, run, job: JobId::default(), res: Ok(FirstPage { frame: sales(900), total: 900, affected: None }) });
        r.key(KeyCode::Esc, KeyModifiers::NONE);
        r
    }
}

#[test]
fn one_key_draws_a_chart_and_every_change_leads_back() {
    let mut r = Rig::with_sales(130, 40);
    r.typed("t");
    let s = r.screen();
    // The last day holds 10 rows of 89.
    for want in ["revenue by day", "90 points", "Sat 4 Apr 2026", "890", "Jan", "Mar"] {
        assert!(s.contains(want), "{want}\n{s}");
    }
    r.typed("0");
    assert!(r.screen().contains("Mon 5 Jan 2026"));
    r.typed(">");
    assert!(r.screen().contains("week of 5 Jan 2026  210"), "{}", r.screen());
    r.typed("s");
    let s = r.screen();
    assert!(["● web", "● app", "● store", "split by channel"].iter().all(|w| s.contains(w)), "{s}");
    // Bars, then other columns.
    r.typed("t");
    assert!(r.screen().contains("as a line"));
    r.typed("a");
    let s = r.screen();
    assert!(s.contains("average") && s.contains("as bars"), "averages cannot be stacked\n{s}");
    r.typed("ssx");
    let s = r.screen();
    assert!(s.contains("by channel") && s.contains("store"), "{s}");
    // The numbers, and back; then the rows behind a bar.
    r.typed("v");
    assert!(r.app.grid().unwrap().top().chart.is_none());
    r.typed("q\n");
    let g = r.app.grid().unwrap();
    assert_eq!((g.sheets.len(), g.top().rows.len(), g.top().filters.len()), (1, 300, 1));
    r.typed("q");
    assert!(r.app.grid().unwrap().top().chart.is_some(), "back to the chart");
    r.typed("q");
    let g = r.app.grid().unwrap();
    assert_eq!((g.sheets.len(), g.top().rows.len(), g.top().filters.len()), (1, 900, 0));
    // Another grouping keeps the place, except at the end.
    r.typed("t");
    let day = |r: &mut Rig| {
        let s = r.app.grid().unwrap().top();
        s.chart.as_ref().unwrap().times[s.row]
    };
    r.typed("0llllllllll");
    let was = day(&mut r);
    r.typed(">");
    assert_eq!(day(&mut r), crate::grid::chart::Grain::Week.floor(was));
    r.typed("q");
    // On a date, Enter keeps the whole period.
    r.typed("t0>\n");
    assert_eq!(r.app.grid().unwrap().top().rows.len(), 70);
}

#[test]
fn a_chart_works_with_the_mouse_and_in_small_windows() {
    let mut r = Rig::with_sales(80, 24);
    r.typed("t");
    let s = r.screen();
    assert!(s.contains("m revenue") && s.contains("890"), "{s}");
    let at = r.app.pointer.hits.iter().find(|h| h.1 == Hit::Point(0)).unwrap().0;
    r.mouse(MouseEventKind::Moved, at.x, at.y + 1);
    assert!(r.screen().contains("Mon 5 Jan 2026"), "the pointer reads a point");
    assert_eq!(r.app.grid().unwrap().top().row, 89, "without moving the cursor");
    r.click(MouseButton::Left, &Hit::Point(0));
    assert_eq!(r.app.grid().unwrap().top().row, 0);
    r.screen();
    r.click(MouseButton::Left, &Hit::Press(KeyCode::Char('x'), KeyModifiers::NONE));
    assert!(r.screen().contains("revenue by channel"));
    r.ctrl('k');
    r.typed("line or bars\n");
    assert!(r.screen().contains("Lines need a date"));
    for h in 3..14 {
        r.term.backend_mut().resize(40, h);
        r.screen();
    }
}

#[test]
fn a_chart_of_everything_is_added_up_in_bigquery() {
    let mut r = Rig::with_sales(130, 40);
    let g = r.app.grid().unwrap();
    (g.total, g.source) = (9_000_000_000, Some(crate::bq::client::Source::Table(TableRef::new("p", "shop", "orders"))));
    r.typed("t");
    assert_eq!(r.scope().title, "revenue by day");
    r.typed("\n");
    r.price("select 1", 10);
    let key = r.app.grid().unwrap().slicing.as_ref().unwrap().key;
    let mut f = Frame::new([("x_", Ty::Date), ("n_", Ty::Int), ("total_", Ty::Float), ("vals_", Ty::Int), ("low_", Ty::Float), ("high_", Ty::Float)].map(|(n, t)| Field::new(n, t)).to_vec());
    for (d, n, v) in [("2026-01-05", "10", "100"), ("2026-01-06", "30", "900")] {
        for (c, v) in f.cols.iter_mut().zip([d, n, v, n, "1", "70"]) {
            c.push_str(v);
        }
        f.len += 1;
    }
    let tab = r.app.tab().id;
    r.app.update(Msg::Sliced { tab, key, res: Ok((JobId::default(), FirstPage { frame: f, total: 2, affected: None })) });
    r.typed(">");
    assert!(r.screen().contains("1,000"), "days fold into a week without another query");
    r.typed("a");
    assert!(r.screen().contains("25"), "the average of all rows");
    r.typed("m");
    assert!(r.screen().contains("added up only these columns"));
    r.typed("\n");
    let Some(Overlay::Scope(o)) = &r.app.overlay else { panic!("{}", r.screen()) };
    assert!(matches!(&o.op, crate::app::slice::Slice::Filter(v) if v[0].col == 1 && v[0].val == "2026-01-05" && v[1].val == "2026-01-12"));
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    assert!(r.app.grid().unwrap().top().chart.is_some());
    r.typed("q");
    assert_eq!(r.app.grid().unwrap().total, 9_000_000_000);
}

#[test]
fn a_modest_remainder_is_loaded_first() {
    let mut r = Rig::with_rows(500);
    let g = r.app.grid().unwrap();
    (g.total, g.loading) = (600, false);
    r.typed("lF");
    assert!(r.app.overlay.is_none() && r.app.grid().unwrap().pending.is_some());
    let (tab, gen_id) = (r.app.tab().id, r.app.grid().unwrap().gen_id);
    r.app.update(Msg::Rows { tab, gen_id, start: 500, reset: false, res: Ok((rows(500, 100), 600)), last: true });
    let s = r.app.grid().unwrap().top();
    assert_eq!(s.frame.cols[1].num(0).unwrap() + s.frame.cols[1].num(1).unwrap(), 600.0);
}

#[test]
fn the_catalog_scales_and_opens_as_a_sheet() {
    let mut r = Rig::new(140, 40);
    let names = ["ads-eu", "ads-us", "ads-apac", "ads-test", "core", "web-a", "web-b", "web-c"];
    r.app.cat.projects = names.iter().map(|s| s.to_string()).chain((0..12).map(|i| format!("solo{i}"))).chain(["p".into()]).collect();
    r.app.update(Msg::Sizes {
        project: "core".into(),
        datasets: Some(vec![Dataset { id: "ev".into(), location: "EU".into() }]),
        rows: (1..=9).map(|d| ("ev".into(), TableItem { id: format!("log_2026010{d}"), kind: "TABLE".into(), rows: 10, bytes: 1 << 30, modified: 1_700_000_000_000, ..Default::default() })).collect(),
    });
    r.app.rebuild_nodes();
    r.app.focus = Focus::Explorer;
    let s = r.screen();
    assert!(s.contains("ads-*") && s.contains("web-*") && !s.contains("ads-eu"), "projects fold by prefix\n{s}");
    r.ctrl('o');
    r.typed("log");
    let s = r.screen();
    assert!(s.contains("core.ev.log_*") && s.contains("90 rows · 9.0 GB · 9 shards"), "{s}");
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    r.app.act(Action::Browse);
    let s = r.screen();
    assert!(s.contains("TABLES") && s.contains("9.0 GB"), "{s}");
    r.typed("/log_\n");
    r.key(KeyCode::Enter, KeyModifiers::NONE);
    assert!(matches!(&r.app.tab().kind, TabKind::Table(t) if t.r.table == "log_20260109"), "opens the newest shard");
    r.app.select_from(&TableRef::new("core", "ev", "log_*"));
    assert!(r.text().contains("`core.ev.log_*`\nWHERE _TABLE_SUFFIX = '20260109'"), "{}", r.text());
}

#[test]
fn macros_and_value_hopping() {
    let mut r = Rig::vim();
    r.typed("ia\nb\nc");
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    r.typed("ggqqI'");
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    r.typed("A',");
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    r.typed("jq");
    assert!(r.app.macros.recording.is_none());
    r.typed("@q@@");
    assert_eq!(r.text(), "'a',\n'b',\n'c',");
    r.app.new_query("select 1, 'x' from t where a = 25", None);
    r.typed("gg0");
    r.key(KeyCode::Tab, KeyModifiers::NONE);
    r.key(KeyCode::Tab, KeyModifiers::NONE);
    r.typed("ci'new");
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    r.key(KeyCode::Tab, KeyModifiers::NONE);
    r.typed("cw30");
    assert_eq!(r.text(), "select 1, 'new' from t where a = 30");
}

#[test]
fn history_shows_variants_by_what_differs() {
    let mut r = Rig::new(150, 40);
    let job = |sql: &str, at| Job { kind: "QUERY".into(), sql: sql.into(), created: at, ..Default::default() };
    let jobs = vec![job("select a from t where city = 'Oslo'", 9), job("select b from u", 8), job("select a from t where city = 'Rome'", 7)];
    r.app.update(Msg::Imported("p".into(), jobs));
    r.ctrl('r');
    let s = r.screen();
    let line = |w: &str| s.lines().position(|l| l.contains(w)).unwrap_or(99);
    assert_eq!(line("↳ city = 'Rome'"), line("Oslo") + 1, "{s}");
}

#[test]
fn a_misspelt_name_is_fixed_everywhere() {
    let mut r = Rig::new(140, 40);
    r.typed("select citty, count(*) from shop.orders group by citty");
    let (tab, key) = (r.app.tab().id, r.app.q().unwrap().dry_key);
    r.app.update(Msg::Dry { tab, key, offset: 0, res: Err(anyhow::anyhow!("Unrecognized name: citty; Did you mean city? at [1:8]")) });
    let k = r.app.next_key;
    r.app.update(Msg::NextProof { key: k, bytes: Some(5) });
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    r.ctrl('n');
    assert_eq!(r.text(), "select city, count(*) from shop.orders group by city");
}

#[test]
fn a_cancelled_drill_down_returns_to_the_count() {
    let mut r = Rig::huge();
    r.typed("lF\n");
    r.price("select 1", 5);
    let mut f = Frame::new(vec![Field::new("city", Ty::String), Field::new("count", Ty::Int)]);
    f.cols[0].push_str("Oslo");
    f.cols[1].push_int(9);
    f.len = 1;
    r.sliced(f, 1);
    r.typed("\n");
    r.scope();
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    assert!(r.screen().contains("› freq city"), "{}", r.screen());
    // The same when BigQuery refuses the slice.
    r.typed("\n\n");
    r.price("select 2", 5);
    let (tab, key) = (r.app.tab().id, r.app.grid().unwrap().slicing.as_ref().unwrap().key);
    r.app.update(Msg::Sliced { tab, key, res: Err(anyhow::anyhow!("no")) });
    assert!(r.screen().contains("› freq city"));
    r.typed("q");
    assert_eq!(r.app.grid().unwrap().total, 2_000_000_000);
}

#[test]
fn a_stored_answer_is_named_when_edited_as_a_query() {
    let mut r = Rig::huge();
    r.typed("lF");
    r.price("select `city`, count(*) as `count`\nfrom `p.d.anon1`\ngroup by 1", 5);
    r.typed("e");
    let s = r.text();
    assert!(s.contains("with result as") && s.contains("\nfrom result\n") && s.matches("anon1").count() == 1, "{s}");
}

#[test]
fn predictions_never_appear_in_normal_mode_or_inside_code() {
    let mut r = Rig::vim();
    r.app.q().unwrap().ed.vim.mode = crate::editor::vim::Mode::Insert;
    r.typed("select 1");
    let q = r.app.q().unwrap();
    q.ghost = None;
    let (version, cur) = (q.ed.version, q.ed.cur);
    let tab = r.app.tab().id;
    let ghost = |r: &mut Rig, cur| {
        r.app.update(Msg::Ghost { tab, version, cur, text: " as one".into() });
        r.app.q().unwrap().ghost.take().is_some()
    };
    assert!(ghost(&mut r, cur));
    r.app.q().unwrap().ed.cur = 7;
    assert!(!ghost(&mut r, 7), "text follows the cursor");
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    r.app.q().unwrap().ed.cur = cur;
    assert!(!ghost(&mut r, cur), "normal mode");
}

#[test]
fn tab_skips_positions_in_group_by() {
    let mut r = Rig::vim();
    r.app.q().unwrap().ed.vim.mode = crate::editor::vim::Mode::Insert;
    r.typed("select a, 5 from t where b = 'x' group by 1, 2 limit 9");
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    let mut seen = vec![];
    for _ in 0..3 {
        r.key(KeyCode::Tab, KeyModifiers::NONE);
        let q = r.app.q().unwrap();
        seen.push(q.ed.text()[q.ed.cur..].chars().next().unwrap());
    }
    seen.sort_unstable();
    assert_eq!(seen, ['\'', '5', '9']);
}

#[test]
fn jobs_of_bqx_itself_are_hidden() {
    let mut r = Rig::new(140, 30);
    r.app.act(Action::Jobs);
    if let TabKind::Jobs(j) = &mut r.app.tab().kind {
        let job = |slice, sql: &str| crate::bq::types::Job { slice, sql: sql.into(), ..Default::default() };
        j.jobs = vec![job(true, "select sizes"), job(false, "select mine")];
        j.refilter();
    }
    let s = r.screen();
    assert!(s.contains("select mine") && !s.contains("select sizes") && s.contains("1 by bqx hidden"), "{s}");
    r.app.focus = Focus::Results;
    r.typed("b");
    assert!(r.screen().contains("select sizes"));
}

#[test]
fn a_long_line_wraps_and_a_click_lands_in_it() {
    let mut r = Rig::new(100, 30);
    let cols: Vec<String> = (0..30).map(|i| format!("column_{i:02}")).collect();
    r.app.q().unwrap().ed.set(&format!("select {} from t", cols.join(", ")));
    let s = r.screen();
    assert!(s.contains("select column_00") && s.contains("column_29 from t"), "{s}");
    let row = s.lines().position(|l| l.contains("column_29")).unwrap();
    let col = s.lines().nth(row).unwrap().split("column_29").next().unwrap().chars().count();
    r.mouse(MouseEventKind::Down(MouseButton::Left), col as u16, row as u16);
    let q = r.app.q().unwrap();
    assert!(q.ed.text()[q.ed.cur..].starts_with("column_29"));
}

#[test]
fn every_grid_step_can_be_undone() {
    let mut r = Rig::with_rows(500);
    let kinds = |r: &mut Rig| {
        let g = r.app.grid().unwrap();
        (g.sheets.len(), g.sheets[0].filters.len(), g.top().rows.len())
    };
    assert_eq!(kinds(&mut r), (1, 0, 500));
    r.typed("lF");
    let (_, _, groups) = kinds(&mut r);
    r.typed("j\n");
    let (sheets, filters, some) = kinds(&mut r);
    assert!(sheets == 1 && filters == 1 && some < 500);
    // A second count on the filtered rows, and into it.
    r.typed("hF\n");
    assert_eq!(kinds(&mut r).1, 2);
    r.typed("q");
    assert_eq!(kinds(&mut r), (2, 1, some), "back at the second count");
    r.typed("q");
    assert_eq!(kinds(&mut r), (1, 1, some));
    r.typed("q");
    assert_eq!(kinds(&mut r), (2, 0, groups), "back at the first count");
    assert_eq!(r.app.grid().unwrap().top().row, 1, "on the value it was left from");
    r.typed("q");
    assert_eq!(kinds(&mut r), (1, 0, 500));
}

#[test]
fn a_slice_from_a_count_returns_to_the_count() {
    let mut r = Rig::huge();
    r.typed("lF\n");
    r.price("select 1", 5);
    let mut f = Frame::new(vec![Field::new("city", Ty::String), Field::new("count", Ty::Int)]);
    f.cols[0].push_str("Oslo");
    f.cols[1].push_int(9);
    f.len = 1;
    r.sliced(f, 1);
    r.typed("\n\n");
    r.price("select 2", 5);
    r.sliced(rows(0, 3), 3);
    assert!(r.screen().contains("› city = Oslo"));
    r.typed("q");
    assert!(r.screen().contains("› freq city"), "{}", r.screen());
    r.typed("q");
    assert_eq!(r.app.grid().unwrap().total, 2_000_000_000);
}

#[test]
fn filters_stay_visible_when_space_is_short() {
    for w in [80, 100, 120, 200] {
        let mut r = Rig::huge();
        r.app.layout.show_profile = Some(true);
        r.typed("l=j\nh=");
        let g = r.app.grid().unwrap();
        assert!(g.loaded_only && !g.top().filters.is_empty());
        r.term = Terminal::new(TestBackend::new(w, 30)).unwrap();
        let s = r.screen();
        assert!(s.contains("city = Oslo") && s.contains("loaded"), "{w}: {s}");
    }
}

#[test]
fn the_suggestion_key_works_over_the_completion_list() {
    let mut r = Rig::new(140, 40);
    r.typed("select * from shop.orders where am");
    assert!(r.app.q().unwrap().popup.is_some());
    let (tab, key) = (r.app.tab().id, r.app.q().unwrap().dry_key);
    r.app.update(Msg::Dry { tab, key, offset: 0, res: Err(anyhow::anyhow!("Unrecognized name: am; Did you mean amount? at [1:33]")) });
    let k = r.app.next_key;
    r.app.update(Msg::NextProof { key: k, bytes: Some(5) });
    r.ctrl('n');
    assert_eq!(r.text(), "select * from shop.orders where amount");
}

#[test]
fn selecting_a_word_keeps_the_cost_of_the_statement() {
    let mut r = Rig::new(140, 40);
    r.typed("select city from shop.orders");
    let q = r.app.q().unwrap();
    (q.ed.anchor, q.ed.cur) = (Some(7), 11);
    assert_eq!(q.statement_text(), "select city from shop.orders");
    (q.ed.anchor, q.ed.cur) = (Some(0), 11);
    assert_eq!(q.statement_text(), "select city");
}

#[test]
fn advice_nobody_takes_stops() {
    let mut r = Rig::with_rows(500);
    let next = |r: &mut Rig| {
        r.app.next_key = 0;
        r.screen();
        r.app.think();
        r.app.next.as_ref().map(|n| n.kind)
    };
    let first = next(&mut r).expect("a low-cardinality column invites a count");
    assert_eq!(first, "count");
    r.app.store.set("next:count", "0 20");
    assert_ne!(next(&mut r), Some("count"));
    r.app.store.set("next:count", "1 40");
    assert_eq!(next(&mut r), Some("count"), "taken once, it stays");
}

#[test]
fn large_projects_are_searchable_before_their_tables_load() {
    let mut r = Rig::new(120, 40);
    let d = |i: usize| Dataset { id: format!("google_ads_geo_mapping_region_{i:03}"), location: "US".into() };
    r.app.cat.extra.push("big".into());
    r.app.update(Msg::Datasets("big".into(), Ok((0..200).map(d).collect())));
    r.app.explorer.open.insert("big".into());
    // The explorer filter, then the find-anything box, by dataset name.
    r.app.act(Action::FocusExplorer);
    r.typed("/region_123");
    let hit = |r: &Rig| r.app.explorer.nodes.iter().filter(|n| matches!(n, Node::Dataset(p, d) if p == "big" && d.ends_with("_123"))).count();
    assert_eq!(hit(&r), 1);
    assert!(r.screen().contains("region_123"), "long names are cut in the middle");
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    r.ctrl('k');
    r.typed("@region_123");
    assert!(r.screen().contains("big.google_ads_geo_mapping_region_123"));
    r.typed("\n");
    assert_eq!(hit(&r), 1);
    assert!(matches!(&r.app.explorer.nodes[r.app.explorer.sel], Node::Dataset(_, d) if d.ends_with("_123")));
    // With this many rows the tree refreshes after a pause, without a key press.
    let ds = r.app.explorer.nodes[r.app.explorer.sel].clone();
    let Node::Dataset(_, id) = ds else { unreachable!() };
    (r.app.timers.save_at, r.app.timers.dry_at) = (None, None);
    r.app.update(Msg::Tables("big".into(), id, Ok(vec![TableItem { id: "late".into(), ..Default::default() }])));
    assert!(r.app.next_deadline().is_some());
    std::thread::sleep(std::time::Duration::from_millis(160));
    r.app.tick();
    assert!(r.app.explorer.nodes.iter().any(|n| matches!(n, Node::Table(t, ..) if t.table == "late")));
    // Typing the path fetches the tables, and the list opens when they arrive.
    r.app.act(Action::FocusEditor);
    let ds = d(7).id;
    r.typed(&format!("select * from big.{ds}."));
    assert!(r.app.explorer.loading.contains(&format!("big.{ds}")));
    r.app.update(Msg::Tables("big".into(), ds.clone(), Ok(vec![TableItem { id: "criteria".into(), kind: "TABLE".into(), ..Default::default() }])));
    assert!(r.app.q().unwrap().popup.as_ref().unwrap().c.items.iter().any(|i| i.label.ends_with("criteria")));
}

#[test]
fn filters_and_sorts_are_steps_too() {
    let mut r = Rig::with_rows(500);
    r.typed("lF\n");
    let shown = |r: &mut Rig| {
        let g = r.app.grid().unwrap();
        let s = &g.sheets[0];
        (g.sheets.len(), s.filters.len(), s.sorts.len(), s.rows.len())
    };
    let some = shown(&mut r).3;
    r.typed("h=sS");
    assert_eq!(shown(&mut r), (1, 2, 1, 1));
    r.typed("u");
    assert_eq!(shown(&mut r), (1, 2, 0, 1), "both sorts are one step");
    r.typed("u");
    assert_eq!(shown(&mut r), (1, 1, 0, some));
    r.typed("u");
    assert_eq!(shown(&mut r).0, 2, "back at the count");
    r.typed("u");
    assert_eq!(shown(&mut r).0, 2, "a view is never left by undoing");
    assert!(r.screen().contains("q leaves it"));
    r.typed("q");
    assert_eq!(shown(&mut r), (1, 0, 0, 500));
}

#[test]
fn leaving_a_view_takes_all_its_steps_along() {
    let mut r = Rig::with_rows(500);
    let shown = |r: &mut Rig| {
        let g = r.app.grid().unwrap();
        (g.sheets.len(), g.top().filters.len(), g.top().sorts.len())
    };
    // Two steps in the rows behind a count, then one key back to the count.
    r.typed("lF\nh=s");
    assert_eq!(shown(&mut r), (1, 2, 1));
    r.typed("q");
    assert_eq!(shown(&mut r), (2, 0, 0));
    // The same for steps in the count itself.
    r.typed("s=q");
    assert_eq!(shown(&mut r), (1, 0, 0));
    // In the first view the filters stay, whether by q or on the way to the editor.
    r.typed("=");
    assert!(r.screen().contains(" u undo"));
    r.typed("q");
    assert_eq!(shown(&mut r), (1, 1, 0));
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    assert_eq!((r.app.focus, shown(&mut r)), (Focus::Editor, (1, 1, 0)));
    r.app.focus = Focus::Results;
    r.typed("u");
    assert_eq!(shown(&mut r), (1, 0, 0));
    r.typed("u");
    assert!(r.screen().contains("Nothing to undo") && !r.screen().contains("q leaves it"));
    // A chart has nothing to undo, only a way back.
    r.typed("Ft");
    assert_eq!(shown(&mut r).0, 3);
    r.typed("u");
    assert_eq!(shown(&mut r).0, 3);
    r.typed("qq");
    assert_eq!(shown(&mut r).0, 1);
}

#[test]
fn the_space_menu_is_readable_and_knows_the_old_keys() {
    use action::{LEADERS, SPECS};
    let mut r = Rig::new(120, 36);
    r.app.focus = Focus::Results;
    r.app.toast(Tone::Info, "a message");
    for (group, _) in [(' ', "")].iter().chain(LEADERS) {
        r.typed(" ");
        if *group != ' ' {
            r.typed(&group.to_string());
        }
        let s = r.screen();
        let start = group.to_string();
        let here = SPECS.iter().filter(|s| if *group == ' ' { s.leader.len() == 1 } else { s.leader.len() == 2 && s.leader.starts_with(&start) });
        for x in here.map(|s| if *group == 'a' { s.name.trim_start_matches("AI: ") } else { s.name }) {
            assert!(s.contains(x), "{x} is cut or covered\n{s}");
        }
        assert!(s.contains("a message"), "{s}");
        r.key(KeyCode::Esc, KeyModifiers::NONE);
    }
    for (old, said) in [("td", "Compare the schemas of two tables is now Space c s"), ("v", "is now Space c v"), ("W", "is now Space t w")] {
        r.typed(&format!(" {old}"));
        assert!(r.app.overlay.is_none() && r.screen().contains(said), "{}", r.screen());
    }
    // One key fewer for the rows: what followed `Space y` before still does.
    let mut r = Rig::with_rows(5);
    r.typed(" ym");
    assert!(r.app.toast.as_ref().unwrap().text.contains("as Markdown"), "{}", r.screen());
}

#[test]
fn columns_of_a_join_carry_the_alias() {
    let mut r = Rig::new(160, 40);
    r.typed("select  from shop.orders o join shop.orders u on o.id = u.id");
    r.app.q().unwrap().ed.cur = 7;
    r.app.insert_column(&TableRef::new("p", "shop", "orders"), "city");
    assert_eq!(&r.text()[..20], "select o.city from s");
    r.app.q().unwrap().ed.set("select  from shop.orders");
    r.app.q().unwrap().ed.cur = 7;
    r.app.insert_column(&TableRef::new("p", "shop", "orders"), "city");
    assert_eq!(r.text(), "select city from shop.orders");
}

#[test]
fn the_explorer_floats_and_can_be_pinned() {
    let mut r = Rig::new(140, 40);
    assert!(!r.screen().contains("EXPLORER"));
    r.ctrl('e');
    let s = r.screen();
    assert!(s.contains("EXPLORER") && s.contains("shop"));
    // The page below keeps its place, and Esc gives it back.
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    assert!(!r.screen().contains("EXPLORER") && r.app.focus == Focus::Editor);
    // Opening a table closes it.
    r.ctrl('e');
    r.typed("/orders");
    r.screen();
    assert!(r.screen().contains("city"), "columns beside the tree");
    r.key(KeyCode::Enter, KeyModifiers::NONE);
    r.key(KeyCode::Enter, KeyModifiers::NONE);
    assert!(!r.screen().contains("EXPLORER"));
    assert!(matches!(r.app.tab().kind, TabKind::Table(_)));
    // A click outside closes it too.
    r.ctrl('e');
    r.screen();
    assert_eq!(r.app.pointer.hits.iter().rev().find(|(a, _)| a.contains((0, 20).into())).unwrap().1, Hit::Outside);
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    // Pinned it stays, also after a restart.
    r.ctrl('b');
    assert!(r.screen().contains("EXPLORER"));
    assert_eq!(r.app.store.get("explorer_pinned").as_deref(), Some("1"));
}

#[test]
fn hidden_filters_open_as_a_list() {
    let mut r = Rig::new(100, 30);
    r.typed("select 1");
    r.dry(0, vec![]);
    r.app.act(Action::Run);
    r.answer(5, 5);
    r.app.focus = Focus::Results;
    let g = r.app.grid().unwrap();
    for v in 0..6 {
        g.top().filters.push(crate::grid::sheet::Filter { col: 0, op: crate::grid::sheet::Op::Ne, val: format!("a long value {v}") });
    }
    g.top().rebuild();
    assert!(r.screen().contains(" ▼"));
    assert!(r.app.pointer.hits.iter().any(|h| h.1 == Hit::Filters));
    r.app.act(Action::Filters);
    assert!(r.screen().contains("a long value 5"));
    r.typed("6");
    assert_eq!(r.app.grid().unwrap().top().filters.len(), 5);
}

#[test]
fn esc_stays_in_the_editor_with_vim_keys() {
    let mut r = Rig::new(120, 30);
    r.app.q().unwrap().ed.vim.on = true;
    (0..3).for_each(|_| r.key(KeyCode::Esc, KeyModifiers::NONE));
    assert_eq!(r.app.focus, Focus::Editor);
}

#[test]
fn work_without_a_price_asks_first() {
    let mut r = Rig::new(140, 40);
    r.typed("execute immediate 'select 1'");
    let (tab, key) = (r.app.tab().id, r.app.q().unwrap().dry_key);
    r.app.update(Msg::Dry { tab, key, offset: 0, res: Ok(DryRun { unknown: true, precise: true, statement: "SCRIPT".into(), ..Default::default() }) });
    let s = r.screen();
    assert!(s.contains("$ ?") && s.contains("cannot price"), "{s}");
    r.app.act(Action::Run);
    assert!(matches!(r.app.overlay, Some(Overlay::ApproveWrite { .. } | Overlay::Confirm { .. })));
    assert!(!matches!(r.app.q().unwrap().state, RunState::Running { .. }));
}

#[test]
fn grid_keys_are_in_the_finder() {
    for (typed, key) in [("sort", 's'), ("filter column", 'f'), ("transpose", 'v'), ("undo", 'u'), ("unpin", 'P'), ("hide column", 'x')] {
        let mut r = Rig::with_rows(50);
        r.ctrl('k');
        r.typed(typed);
        let Some(Overlay::Picker(p)) = &r.app.overlay else { unreachable!() };
        let i = r.app.pick_item(p, p.current().unwrap());
        assert_eq!((i.kind, i.right.as_str()), (overlay::PickKind::Keys, key.to_string().as_str()), "{typed} found {}", i.label);
    }
    let mut r = Rig::with_rows(50);
    r.app.focus = Focus::Editor;
    r.ctrl('k');
    r.typed("sort desc\n");
    assert_eq!(r.app.grid().unwrap().top().sorts.len(), 1);
    r.ctrl('k');
    r.typed("download");
    assert!(r.screen().contains("Export to CSV, Parquet or JSON"));
}

#[test]
fn login_errors_are_not_for_the_model() {
    let mut r = Rig::new(140, 40);
    r.app.ai.ask_ready = true;
    for (m, at, offers) in [("Could not refresh the login", None, false), ("Syntax error: x", Some(0), true)] {
        r.typed("x");
        let q = r.app.q().unwrap();
        q.dry = Dry::Err(m.into(), at);
        q.state = RunState::Failed(m.into());
        assert_eq!(r.app.ai_fix().is_some(), offers, "{m}");
    }
}

#[test]
fn projects_open_in_place_and_filters_give_the_place_back() {
    let mut r = Rig::new(140, 40);
    r.app.cat.projects = (0..20).map(|i| format!("zz-{i:02}")).chain(["p".into()]).collect();
    r.app.cat.datasets.insert("zz-02".into(), vec![Dataset { id: "orders".into(), location: "EU".into() }]);
    r.app.cat.tables.insert(("zz-02".into(), "orders".into()), vec![TableItem { id: "daily".into(), kind: "TABLE".into(), ..Default::default() }]);
    r.app.explorer.open.insert("group/zz".into());
    r.app.rebuild_nodes();
    r.ctrl('e');
    let at = |r: &Rig, p: &str| r.app.explorer.nodes.iter().position(|n| matches!(n, Node::Project(x) if x == p)).unwrap();
    let before = at(&r, "zz-02");
    r.app.explorer.sel = before;
    r.key(KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(at(&r, "zz-02"), before);
    // A found table names its project, and is still there without the filter.
    r.typed("/daily");
    assert!(r.screen().contains("orders · zz-02"));
    r.key(KeyCode::Tab, KeyModifiers::NONE);
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    let e = &r.app.explorer;
    assert!(e.filter.is_empty() && matches!(&e.nodes[e.sel], Node::Table(t, ..) if t.table == "daily"));
    // Giving up on a filter goes back to where it began.
    r.typed("gg");
    let first = r.app.explorer.nodes[0].clone();
    r.typed("/zz-1");
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    assert!(r.app.explorer.nodes[r.app.explorer.sel].same(&first));
    r.typed("q");
    assert_eq!(r.app.focus, Focus::Editor);
}

#[test]
fn every_pane_key_can_be_pressed_from_the_finder() {
    for (_, label, name, _) in crate::app::action::PANE_KEYS {
        assert!(crate::ui::key_of(label).is_some(), "{name}");
    }
    let mut r = Rig::new(140, 40);
    r.typed("select 1");
    r.ctrl('k');
    r.typed("duplicate line\n");
    assert_eq!(r.app.q().unwrap().ed.text(), "select 1\nselect 1");
    r.ctrl('k');
    r.typed("undo\n");
    assert_eq!(r.app.q().unwrap().ed.text(), "select 1");
    let mut r = Rig::with_rows(50);
    r.ctrl('k');
    r.typed("last row\n");
    assert_eq!(r.app.grid().unwrap().top().row, 49);
    r.ctrl('k');
    r.typed("settings\n");
    assert!(r.screen().contains("Ask before runs above"));
}

#[test]
fn big_counts_leave_the_screen_alone() {
    let mut r = Rig::with_rows(120_000);
    r.typed("lF");
    assert!(r.app.grid().unwrap().counting.is_some());
    assert!(r.screen().contains("counting 120,000 rows"));
    r.wait_derived();
    let g = r.app.grid().unwrap();
    assert!(g.counting.is_none() && g.sheets.len() == 2);
    // Leaving first makes the answer stale.
    r.typed("qFq");
    r.wait_derived();
    assert_eq!(r.app.grid().unwrap().sheets.len(), 1);
}

#[test]
fn a_found_project_opens_in_the_tree() {
    let mut r = Rig::new(80, 30);
    r.app.cat.projects = vec!["p".into(), "far-away".into()];
    r.app.cat.datasets.insert("far-away".into(), vec![Dataset { id: "stars".into(), location: "EU".into() }]);
    r.ctrl('e');
    r.typed("/far\n");
    let e = &r.app.explorer;
    assert!(e.filter.is_empty() && matches!(&e.nodes[e.sel], Node::Project(p) if p == "far-away"));
    assert!(r.screen().contains("stars"));
    r.typed("q");
    r.ctrl('b');
    r.ctrl('b');
    assert!(r.screen().contains("Not pinned"));
}

#[test]
fn the_whole_query_can_be_selected_with_vim_keys() {
    let mut r = Rig::new(120, 30);
    r.typed("select 1\nfrom t");
    r.app.q().unwrap().ed.vim.on = true;
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    r.ctrl('k');
    r.typed("select the whole\nd");
    assert_eq!(r.app.q().unwrap().ed.text(), "");
}

#[test]
fn everyday_phrases_find_their_command() {
    use crate::app::{action::SPECS, overlay::PickKind};
    for (typed, want) in [("filter tables", Action::FocusExplorer), ("open query", Action::Jobs), ("open query", Action::History)] {
        let mut r = Rig::new(120, 30);
        r.ctrl('k');
        r.typed(typed);
        let Some(Overlay::Picker(p)) = &r.app.overlay else { unreachable!() };
        assert!(p.view.iter().take(3).map(|&i| r.app.pick_item(p, i)).any(|i| i.kind == PickKind::Commands && SPECS[i.id].action == want), "{typed}");
    }
}

#[test]
fn equals_formats_the_statement_at_the_cursor() {
    let mut r = Rig::new(120, 30);
    r.typed("select a,b from t;\nselect   1");
    r.app.q().unwrap().ed.vim.on = true;
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    r.typed("gg==");
    let q = r.app.q().unwrap();
    assert!(q.ed.text().starts_with("select\n  a,\n  b\nfrom t;") && q.ed.text().ends_with("select   1"), "{}", q.ed.text());
    assert!(q.ed.selection().is_none());
}

#[test]
fn a_second_sort_mark_leaves_the_name() {
    let mut r = Rig::with_rows(50);
    r.typed("sl");
    r.key(KeyCode::Char('s'), KeyModifiers::ALT);
    let g = r.app.grid().unwrap();
    assert_eq!(g.top().sorts.len(), 2);
    let names: Vec<String> = g.top().frame.fields.iter().map(|f| f.name.clone()).collect();
    let s = r.screen();
    let head = s.lines().find(|l| l.contains('▲')).unwrap();
    assert!(names.iter().take(2).all(|n| head.contains(n.as_str())), "{head}");
}

#[test]
fn a_late_count_stays_off_another_sheet() {
    let mut r = Rig::with_rows(120_000);
    r.typed("FVjo");
    assert_eq!(r.app.grid().unwrap().sheets.len(), 2);
    r.wait_derived();
    assert_eq!(r.app.grid().unwrap().sheets.len(), 2);
}

#[test]
fn finder_edits_act_on_a_visual_selection() {
    let mut r = Rig::new(120, 30);
    r.typed("a\nb\nc");
    r.app.q().unwrap().ed.vim.on = true;
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    r.typed("ggVj");
    r.ctrl('k');
    r.typed("duplicate line\n");
    let q = r.app.q().unwrap();
    assert_eq!(q.ed.text(), "a\nb\na\nb\nc");
    assert_eq!(q.ed.vim.label(), "NORMAL");
}

#[test]
fn a_waiting_count_keeps_its_column_and_sheet() {
    for (keys, sheets, title) in [("lFh", 2, "freq"), ("FVjo", 2, "2 selected")] {
        let mut r = Rig::new(120, 40);
        r.typed("select * from shop.orders");
        r.dry(10, vec![]);
        r.key(KeyCode::F(5), KeyModifiers::NONE);
        r.answer(30, 60);
        r.key(KeyCode::Esc, KeyModifiers::NONE);
        r.typed(keys);
        let want = r.app.grid().unwrap().sheets[0].frame.fields[1].name.clone();
        let (tab, gen_id) = (r.app.tab().id, r.app.grid().unwrap().gen_id);
        r.app.update(Msg::Rows { tab, gen_id, start: 30, reset: false, res: Ok((rows(30, 30), 60)), last: true });
        let g = r.app.grid().unwrap();
        assert_eq!(g.sheets.len(), sheets, "{keys}");
        let t = &g.top().title;
        assert!(t.starts_with(title) && (title != "freq" || t.ends_with(&want)), "{keys}: {t}");
    }
}

impl Rig {
    /// Runs the query again and answers with these cities and numbers.
    fn rerun(&mut self, rows: &[(&str, i64)], total: u64) {
        self.app.focus = Focus::Editor;
        self.typed(" ");
        self.dry(10, vec![]);
        self.key(KeyCode::F(5), KeyModifiers::NONE);
        let mut f = Frame::new(vec![Field::new("city", Ty::String), Field::new("n", Ty::Int)]);
        for (c, n) in rows {
            f.cols[0].push_str(c);
            f.cols[1].push_int(*n);
        }
        f.len = rows.len();
        let (tab, run) = (self.app.tab().id, self.app.q().unwrap().run_id);
        self.app.update(Msg::First { tab, run, job: JobId::default(), res: Ok(FirstPage { frame: f, total, affected: None }) });
        self.app.focus = Focus::Results;
    }
    fn compared(&mut self) {
        loop {
            let m = self._rx.recv_timeout(std::time::Duration::from_secs(20)).unwrap();
            let done = matches!(m, Msg::Compared { .. });
            self.app.update(m);
            if done {
                return;
            }
        }
    }
}

#[test]
fn compares_with_the_last_run() {
    let mut r = Rig::new(140, 40);
    r.typed("select city, n from shop.orders");
    r.rerun(&[("Oslo", 10), ("Rome", 20), ("Bern", 30)], 3);
    r.typed("C");
    assert!(r.app.toast.as_ref().unwrap().text.contains("Nothing to compare"));
    assert!(!r.screen().contains("compare with last"));
    r.rerun(&[("Oslo", 15), ("Bern", 30), ("Kyiv", 40)], 3);
    assert!(r.screen().contains("compare with last"));
    r.typed("C");
    assert!(r.screen().contains("comparing 3 rows with 3"));
    r.compared();
    let s = r.screen();
    for want in ["Before  After", "+1 −1 ~1", "by city", "changes only", "10 → 15 (+5, +50.0%)", "added", "Rome"] {
        assert!(s.contains(want), "{want}\n{s}");
    }
    assert!(!s.contains("Bern"), "equal rows are out of the way\n{s}");
    // C switches in place, and so does a click.
    let at = |r: &mut Rig| {
        let s = r.app.grid().unwrap().top();
        (s.row, s.col, s.cell().unwrap())
    };
    assert_eq!(at(&mut r), (0, 2, "15".into()));
    r.typed("C");
    assert_eq!(at(&mut r), (0, 2, "10".into()));
    r.screen();
    r.click(MouseButton::Left, &Hit::Do(Action::Compare));
    assert_eq!(at(&mut r), (0, 2, "15".into()));
    r.typed("\n");
    let s = r.screen();
    assert!(s.contains("Before") && s.contains("After  (+5, +50.0%)"), "{s}");
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    r.typed("v");
    assert!(r.screen().contains("change"));
    r.typed("qd");
    assert!(r.screen().contains("Bern"));
    r.screen();
    r.click(MouseButton::Left, &Hit::Changes("added"));
    assert_eq!(r.app.grid().unwrap().top().rows.len(), 1);
    // Every step is undone by q.
    r.typed("qqq");
    let g = r.app.grid().unwrap();
    assert!(g.sheets.len() == 1 && g.top().diff.is_none());
}

#[test]
fn comparisons_survive_errors_and_say_when_rows_are_missing() {
    let mut r = Rig::new(140, 40);
    r.typed("select city, n from shop.orders");
    r.rerun(&[("Oslo", 10)], 1);
    // A failed run in between does not lose the result.
    r.app.focus = Focus::Editor;
    r.typed(" ");
    r.dry(10, vec![]);
    r.key(KeyCode::F(5), KeyModifiers::NONE);
    let (tab, run) = (r.app.tab().id, r.app.q().unwrap().run_id);
    r.app.update(Msg::First { tab, run, job: JobId::default(), res: Err(anyhow::anyhow!("no")) });
    r.rerun(&[("Oslo", 10), ("Rome", 1)], 9_000_000);
    r.typed("C");
    r.compared();
    let s = r.screen();
    assert!(s.contains(" part ") && s.contains("Only the first rows"), "{s}");
    r.typed("q");
    // Leaving early drops the answer.
    r.typed("Cq");
    r.compared();
    assert_eq!(r.app.grid().unwrap().sheets.len(), 1);
    // Another tab's result can be chosen too.
    r.ctrl('t');
    r.typed("select city, n from shop.orders");
    r.rerun(&[("Oslo", 11)], 1);
    r.typed("C");
    let s = r.screen();
    assert!(s.contains("Compare with") && s.contains("in another tab"), "{s}");
    r.typed("\n");
    r.compared();
    assert!(r.screen().contains("10 → 11"));
}

#[test]
fn a_count_inside_a_comparison_goes_back_step_by_step() {
    let mut r = Rig::new(140, 40);
    r.typed("select city, n from shop.orders");
    r.rerun(&[("Oslo", 10), ("Rome", 20)], 2);
    r.rerun(&[("Oslo", 15), ("Kyiv", 40)], 2);
    r.typed("C");
    r.compared();
    r.typed("0F\n");
    let depth = |r: &mut Rig| (r.app.grid().unwrap().sheets.len(), r.app.grid().unwrap().top().filters.len());
    assert_eq!(depth(&mut r), (2, 2), "Enter filters the comparison");
    r.typed("q");
    assert_eq!(depth(&mut r), (3, 0), "back to the count");
    r.typed("q");
    assert_eq!(depth(&mut r), (2, 1));
    r.typed("q");
    assert_eq!(depth(&mut r), (1, 0));
    r.typed("q");
    assert_eq!(depth(&mut r).0, 1, "nothing stale is left");
}

#[test]
fn compares_two_queries_by_their_dimensions() {
    use super::versus::VersusMsg;
    let mut r = Rig::new(140, 40);
    r.app.act(Action::Versus);
    assert!(r.app.toast.as_ref().unwrap().text.contains("Write or open a query first"));
    r.typed("select city, orders, rate from shop.orders;");
    r.app.act(Action::Versus);
    assert!(r.app.toast.as_ref().unwrap().text.contains("no other query"));
    r.ctrl('t');
    r.typed("select city, orders, rate from shop.customers;");
    r.app.act(Action::Versus);
    let s = r.screen();
    assert!(s.contains("Compare this query with") && s.contains("query 1 · select city"), "{s}");
    r.typed("\n");
    assert!(r.screen().contains("reading columns"));
    let answer = |r: &mut Rig, res| {
        let Some(overlay::Overlay::Versus(v)) = &r.app.overlay else { panic!("no dialog") };
        let key = v.key;
        r.app.update(Msg::Versus { key, res });
    };
    let cols = || vec![Field::new("city", Ty::String), Field::new("orders", Ty::Int), Field::new("rate", Ty::Float)];
    answer(&mut r, VersusMsg::Columns(Ok((cols(), cols()))));
    // An answer to an older request is dropped.
    r.app.update(Msg::Versus { key: 0, res: VersusMsg::Price(Err(anyhow::anyhow!("old"))) });
    answer(&mut r, VersusMsg::Price(Ok(DryRun { bytes: 5 << 30, precise: true, statement: "SELECT".into(), ..Default::default() })));
    let s = r.screen();
    for want in ["query 1  →  query 2", "scans 5.0 GB", "match rows by it", "compare the sum"] {
        assert!(s.contains(want), "{want}\n{s}");
    }
    let sql = |r: &Rig| match &r.app.overlay {
        Some(overlay::Overlay::Versus(v)) => (v.sql.clone(), v.price.is_none()),
        _ => panic!("no dialog"),
    };
    // A click changes what a column is for, and prices it again.
    r.click(MouseButton::Left, &Hit::Role(2));
    assert!(sql(&r).1 && !sql(&r).0.contains("rate_a"));
    r.typed("c");
    assert!(sql(&r).0.contains("rate_a"));
    r.typed("s");
    assert!(sql(&r).0.contains("-- a: query 2\n-- b: query 1\n"));
    r.typed("s\n");
    // It opens in its own tab, and waits for the dry run like any query.
    assert_eq!(r.app.tab().title, "query 1 vs query 2");
    let q = r.app.q().unwrap();
    assert!(q.run_after_dry && matches!(q.state, RunState::Idle));
    r.dry(1000, vec![]);
    assert!(matches!(r.app.q().unwrap().state, RunState::Running { .. }));

    let mut totals = Field::new("totals", Ty::Record);
    totals.fields = ["added", "removed", "changed", "same"].map(|n| Field::new(n, Ty::Int)).to_vec();
    let mut f = Frame::new([("change", Ty::String), ("city", Ty::String), ("orders_a", Ty::Int), ("orders_b", Ty::Int), ("rate_a", Ty::Float), ("rate_b", Ty::Float), ("row_count_a", Ty::Int), ("row_count_b", Ty::Int)].map(|(n, t)| Field::new(n, t)).into_iter().chain([totals]).collect());
    for row in [["changed", "Oslo", "10", "15", "1", "1", "1", "1"], ["added", "Kyiv", "", "4", "", "2", "0", "1"], ["removed", "Rome", "3", "", "2", "", "1", "0"]] {
        for (c, v) in f.cols.iter_mut().zip(row) {
            if v.is_empty() { c.push_null() } else { c.push_str(v) }
        }
        f.cols[8].push_str(r#"{"added":"1","removed":"1","changed":"1","same":"97"}"#);
        f.len += 1;
    }
    let send = |r: &mut Rig, f: Frame, total| {
        let (tab, run) = (r.app.tab().id, r.app.q().unwrap().run_id);
        r.app.update(Msg::First { tab, run, job: JobId::default(), res: Ok(FirstPage { frame: f, total, affected: None }) });
    };
    let empty = Frame::new(f.fields.clone());
    send(&mut r, f, 3);
    assert_eq!(r.app.focus, Focus::Results);
    let s = r.screen();
    for want in ["query 1  query 2", "+1 −1 ~1", "by city", "10 → 15 (+5, +50.0%)"] {
        assert!(s.contains(want), "{want}\n{s}");
    }
    assert!(!s.contains("orders_b ") && !s.contains("row_count ") && !s.contains("totals {}"), "one copy of each column\n{s}");
    r.typed("C");
    let g = r.app.grid().unwrap().top();
    assert_eq!((g.cell().unwrap().as_str(), g.name(g.src().unwrap())), ("10", "orders"));
    r.typed("jj");
    assert_eq!(r.app.grid().unwrap().top().cell().unwrap(), "3");
    r.typed("d");
    assert!(r.app.toast.as_ref().unwrap().text.contains("Equal rows stay in BigQuery"));
    r.typed("v");
    let s = r.screen();
    assert!(s.contains("removed") && s.contains("orders"), "{s}");
    // Nothing differs.
    r.typed("q");
    r.app.run(true);
    send(&mut r, empty, 0);
    assert!(r.app.toast.as_ref().unwrap().text.contains("No differences"));
}

impl Rig {
    /// Lets the work on another thread finish.
    fn settle(&mut self) {
        while self.app.grid().is_some_and(|g| g.counting.is_some()) {
            let m = self._rx.recv_timeout(std::time::Duration::from_secs(20)).unwrap();
            self.app.update(m);
        }
    }
    /// Waits for the next `Msg::Derived`, draining unrelated background messages (e.g. missing ADC on CI).
    fn wait_derived(&mut self) {
        loop {
            let m = self._rx.recv_timeout(std::time::Duration::from_secs(20)).unwrap();
            let done = matches!(m, Msg::Derived { .. });
            self.app.update(m);
            if done {
                return;
            }
        }
    }
    fn order(&mut self) -> Vec<u32> {
        self.app.grid().unwrap().top().rows.iter().take(3).copied().collect()
    }
}

#[test]
fn big_sorts_leave_the_screen_alone() {
    let n = 120_000u32;
    let mut r = Rig::with_rows(i64::from(n));
    // Keys pressed too early are meant for the sorted rows.
    r.typed("Sj");
    assert_eq!((r.order(), r.app.grid().unwrap().top().row), (vec![0, 1, 2], 0));
    assert!(r.screen().contains("sorting 120,000 rows"));
    r.settle();
    assert_eq!((r.order(), r.app.grid().unwrap().top().row), (vec![n - 1, n - 2, n - 3], 1));
    // Two sorts in a row, the second one waiting for the first.
    r.typed("sS");
    r.settle();
    assert_eq!(r.order(), [n - 1, n - 2, n - 3]);
    // Going back cancels, and drops what was typed for the new order.
    r.typed("sjjq");
    r.settle();
    assert_eq!((r.order(), r.app.grid().unwrap().top().row), (vec![n - 1, n - 2, n - 3], 0));
    // A filter on sorted rows, undone at once: nothing is sorted again.
    r.typed("-");
    r.settle();
    assert_eq!(r.order(), [n - 2, n - 3, n - 4]);
    r.typed("u");
    assert!(r.app.grid().unwrap().counting.is_none());
    assert_eq!(r.order(), [n - 1, n - 2, n - 3]);
    r.typed("u");
    assert_eq!(r.order(), [0, 1, 2]);
}

#[test]
fn a_sort_survives_rows_that_arrive_meanwhile() {
    let mut r = Rig::with_rows(120_000);
    r.typed("S");
    r.app.grid().unwrap().top().append(rows(120_000, 10));
    r.settle();
    assert_eq!(r.order(), [120_009, 120_008, 120_007]);
}

#[test]
fn drilling_into_sorted_rows_and_back() {
    let mut r = Rig::with_rows(120_000);
    r.typed("lS");
    r.settle();
    r.typed("F");
    r.settle();
    let count = r.app.grid().unwrap().top().title.clone();
    r.typed("\n");
    // Leaving before the filter is in goes straight back to the count.
    r.typed("q");
    assert_eq!(r.app.grid().unwrap().top().title, count);
    r.typed("\n");
    r.settle();
    assert_eq!(r.app.grid().unwrap().top().filters.len(), 1);
    r.typed("q");
    assert_eq!(r.app.grid().unwrap().top().title, count);
    r.typed("q");
    let s = r.app.grid().unwrap().top();
    assert_eq!((s.filters.len(), s.rows.len()), (0, 120_000));
}

fn scratch(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("bqx-test-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d.join("config.toml")
}

#[test]
fn settings_are_changed_in_the_app_and_kept_in_the_file() {
    let mut r = Rig::new(140, 40);
    let p = scratch("dialog");
    std::fs::write(&p, "# mine\nvim = false # for now\n").unwrap();
    r.app.config_file = Some(p.clone());
    r.app.act(Action::Config);
    let s = r.screen();
    assert!(s.contains("Theme") && s.contains("auto") && s.contains("AI Assistant"), "{s}");
    // Verify `/` live filter finds settings scrolled below the fold (`Model for drafts`), then Esc clears.
    r.typed("/drafts");
    let sf = r.screen();
    assert!(sf.contains("Model for drafts"), "expected / filter to find Model for drafts:\n{sf}");
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    r.typed("g");
    // The next theme (`auto` -> `midnight`), vim keys on, and a price limit typed in.
    r.typed("lj ");
    assert_eq!((r.app.cfg.theme.as_str(), r.app.cfg.vim), ("midnight", true));
    assert!(r.app.q().unwrap().ed.vim.on);
    r.typed("jjjj\n");
    r.ctrl('u');
    r.typed("abc\n");
    assert!(r.screen().contains("A number, 0 or more"));
    r.ctrl('u');
    r.typed("$2.50\n");
    assert_eq!(r.app.cfg.confirm_above_usd, 2.5);
    assert!(r.screen().contains("$2.50"));
    let t = std::fs::read_to_string(&p).unwrap();
    assert!(t.contains("# mine\nvim = true # for now\n") && t.contains("theme = \"midnight\"") && t.contains("confirm_above_usd = 2.5"), "{t}");
    // Back to the default, then Esc leaves the field first, the dialog second.
    r.typed("r\n");
    assert_eq!(r.app.cfg.confirm_above_usd, 0.5);
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    assert!(r.app.overlay.is_some());
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    assert!(r.app.overlay.is_none());
    // Commands write to the same place.
    r.app.act(Action::ToggleVim);
    assert!(std::fs::read_to_string(&p).unwrap().contains("vim = false # for now"));
    std::fs::remove_dir_all(p.parent().unwrap()).unwrap();
}

#[test]
fn settings_follow_the_file() {
    let mut r = Rig::new(140, 40);
    let p = scratch("reload");
    r.app.config_file = Some(p.clone());
    std::fs::write(&p, "theme = \"ember\"\nconfirm_above_usd = 0.1\n").unwrap();
    r.app.update(Msg::ConfigChanged);
    assert_eq!((r.app.cfg.theme.as_str(), r.app.cfg.confirm_above_usd), ("ember", 0.1));
    assert!(r.screen().contains("Settings applied"));
    // A mistake changes nothing and says where it is.
    std::fs::write(&p, "theme = \"ember\"\nconfirm_above_usd = ten\n").unwrap();
    r.app.update(Msg::ConfigChanged);
    assert_eq!(r.app.cfg.confirm_above_usd, 0.1);
    assert!(r.screen().contains("line 2"), "{}", r.screen());
    // Nor is a broken file written over.
    r.app.act(Action::ToggleVim);
    assert!(std::fs::read_to_string(&p).unwrap().contains("ten"));
    std::fs::remove_dir_all(p.parent().unwrap()).unwrap();
}

#[test]
fn choices_of_older_versions_move_into_the_file() {
    let mut r = Rig::new(140, 40);
    let p = scratch("move");
    r.app.store.set("theme", "tokyo");
    r.app.store.set("vim", "1");
    r.app.use_config_file(p.clone());
    assert_eq!((r.app.cfg.theme.as_str(), r.app.cfg.vim), ("tokyo", true));
    let c = Config::parse(&std::fs::read_to_string(&p).unwrap()).unwrap();
    assert_eq!((c.theme.as_str(), c.vim), ("tokyo", true));
    // Once only: from now on the file decides.
    r.app.set_setting("theme", "forest").unwrap();
    r.app.use_config_file(p.clone());
    assert_eq!(r.app.cfg.theme, "forest");
    std::fs::remove_dir_all(p.parent().unwrap()).unwrap();
}

#[test]
fn a_draft_shows_what_it_is_doing() {
    let mut r = Rig::new(140, 40);
    r.typed("select 1");
    let (id, tab) = (77, r.app.tab().id);
    let stop = r._rt.spawn(async {}).abort_handle();
    r.app.ai.work = Some(AiWork::new(id, tab, true, "reading tables", r.app.q().unwrap().ed.version, stop));
    assert!(r.screen().contains("reading tables"));
    let step = |s: &str, why: Option<&str>| Msg::AiStep { id, step: s.into(), why: why.map(Into::into) };
    let text = |s: &str| Msg::AiText { id, text: s.into() };
    r.app.update(step("writing", None));
    assert!(r.screen().contains("Waiting for"));
    r.app.update(text("```sql"));
    assert!(!r.screen().contains("```"));
    r.app.update(text("\nselect city from"));
    let s = r.screen();
    assert!(s.contains("select city from") && s.contains("select 1") && !s.contains("```"), "{s}");
    // The draft stays while its error is being repaired.
    r.app.update(step("repairing, attempt 2", Some("Unrecognized name: city")));
    let s = r.screen();
    assert!(s.contains("select city from") && s.contains("repairing, attempt 2") && s.contains("Unrecognized name"), "{s}");
    r.app.update(text("```sql\nselect town"));
    let s = r.screen();
    assert!(s.contains("select town") && !s.contains("select city"), "{s}");
    // Cancelled: what still arrives is dropped and the text is untouched.
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    r.app.update(Msg::AiDone { id, res: Ok("select town".into()), sql: true, bad: false, note: Default::default() });
    assert!(r.app.ai.work.is_none());
    assert_eq!(r.text(), "select 1");
}

#[test]
fn ai_thinking_viewport_folds_on_sql_and_dash_shows_live_progress() {
    let dump_dir = std::env::var("BQX_DUMP_SHOTS").ok().map(std::path::PathBuf::from);
    let dump_buf = |r: &mut Rig, name: &str| {
        let Some(dir) = &dump_dir else { return };
        let _ = std::fs::create_dir_all(dir);
        let _ = r.screen();
        let buf = r.term.backend().buffer();
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                let c = &buf[(x, y)];
                let rgb = |col: ratatui::style::Color| match col {
                    ratatui::style::Color::Rgb(r, g, b) => format!("{r},{g},{b}"),
                    _ => "0,0,0".into(),
                };
                let bold = c.modifier.contains(ratatui::style::Modifier::BOLD) as u8;
                let ital = c.modifier.contains(ratatui::style::Modifier::ITALIC) as u8;
                out.push_str(&format!("{}\t{}\t{}\t{}\t{}\n", rgb(c.fg), rgb(c.bg), bold, ital, c.symbol().replace('\n', " ")));
            }
            out.push_str("---ROW---\n");
        }
        let _ = std::fs::write(dir.join(format!("{name}.cells")), out);
    };

    let mut r = Rig::new(136, 34).in_colour();
    r.app.cfg.ai.provider = "claude".into();
    r.app.cfg.ai.ask_model = "sonnet".into();
    r.app.cfg.ai.effort = "high".into();
    r.app.ai.client = crate::ai::Ai::configured(&r.app.cfg.ai.url, "claude", "", "high");
    r.typed("SELECT\n  status,\n  COUNT(*) AS orders\nFROM `acme-prod.analytics.orders`\nWHERE created_at >= TIMESTAMP_SUB(CURRENT_TIMESTAMP(), INTERVAL 7 DAY)\nGROUP BY 1");
    let (id, tab) = (91, r.app.tab().id);
    let stop = r._rt.spawn(async {}).abort_handle();
    r.app.ai.work = Some(AiWork::new(id, tab, true, "reading tables", r.app.q().unwrap().ed.version, stop));

    // Grounded tables + collapsible thinking stream + branded footer (no "local model").
    r.app.update(Msg::AiGrounded { id, tables: vec!["orders".into(), "users".into()], has_context: true, notes: 0 });
    r.app.update(Msg::AiStep { id, step: "writing".into(), why: None });
    r.app.update(Msg::AiThink {
        id,
        text: "Checking partition filter on created_at and joining users on user_id.\nComputing daily revenue and cancellation rate with safe_divide(cancelled, total).\nGrouping by day and country with a clean CTE structure.".into(),
    });
    // Starts collapsed by default: compact disclosure row (`▸`) with live 1-line tail snippet.
    let s = r.screen();
    dump_buf(&mut r, "01_sql_thinking_collapsed");
    assert!(s.contains("Claude"), "expected branded provider in footer/header:\n{s}");
    assert!(!s.contains("local model"), "should not hardcode 'local model':\n{s}");
    assert!(s.contains("2 tables + context.md"), "expected grounded indicator:\n{s}");
    assert!(s.contains("▸") && s.contains("Thinking") && s.contains("Grouping by day"), "expected collapsed collapsible thinking header with tail snippet:\n{s}");
    assert!(!s.contains("Computing daily revenue"), "body lines should stay hidden while collapsed:\n{s}");
    assert!(s.contains("Esc Cancel"), "expected clickable Cancel pill:\n{s}");

    // Clicking the collapsible header (or pressing `Space a t`) expands full multi-line reasoning inline.
    r.click(MouseButton::Left, &Hit::ToggleThinking);
    let s_exp = r.screen();
    dump_buf(&mut r, "02_sql_thinking_expanded");
    assert!(s_exp.contains("▾") && s_exp.contains("Computing daily revenue") && s_exp.contains("click / Space a t to collapse"), "expected expanded thinking viewport:\n{s_exp}");

    // Collapse back via Action::ShowThought (`Space a t`) before SQL tokens stream in.
    r.app.act(Action::ShowThought);
    assert!(r.screen().contains("▸") && !r.screen().contains("Computing daily revenue"));

    // Once SQL tokens start arriving, thinking stays neatly folded as `▸ ✓ Thought for ...` and caret appears.
    r.app.update(Msg::AiText {
        id,
        text: "```sql\nWITH daily AS (\n  SELECT\n    DATE(o.created_at) AS day,\n    u.country,\n    COUNT(*) AS orders,\n    SUM(o.revenue_usd) AS revenue\n  FROM `acme-prod.analytics.orders` o\n  JOIN `acme-prod.analytics.users` u USING (user_id)\n  WHERE o.created_at >= TIMESTAMP_SUB(CURRENT_TIMESTAMP(), INTERVAL 14 DAY)\n  GROUP BY 1, 2\n)\nSELECT * FROM daily ORDER BY day DESC".into(),
    });
    let s = r.screen();
    dump_buf(&mut r, "03_sql_streaming_folded");
    assert!(s.contains("▸") && s.contains("Thought for "), "thinking should stay folded as collapsible summary once SQL streams:\n{s}");
    assert!(s.contains("SELECT * FROM daily ORDER BY day DESC") && s.contains("▍"), "expected streaming SQL + caret:\n{s}");

    // AI Dashboard Planning + Generating redesigned progress UI.
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    // Also verify Command Palette no longer says "local AI".
    r.app.act(Action::Palette);
    for ch in "Ask AI".chars() {
        r.key(KeyCode::Char(ch), KeyModifiers::NONE);
    }
    let pal = r.screen();
    assert!(pal.contains("Ask AI to write a query") && !pal.contains("local AI"), "palette should not say 'local AI':\n{pal}");
    r.key(KeyCode::Esc, KeyModifiers::NONE);

    let mut st = crate::app::ai_dash::AiDashState::new(false);
    st.gen_id = 55;
    st.prompt = crate::app::overlay::Input::new("Track daily revenue, cancellation rate, and top countries over the last 14 days");
    st.phase = crate::app::ai_dash::AiDashPhase::Planning;
    st.since = Some(Instant::now());
    st.plan_steps = vec![
        ("Finding relevant tables & schemas…".into(), true),
        ("Grounded 3 tables + context.md · designing blueprint…".into(), false),
    ];
    r.app.overlay = Some(Overlay::AiDash(Box::new(st)));
    r.app.update(Msg::AiDashThink {
        id: 55,
        text: "Selecting 2 top KPI tiles (Total Revenue, Cancellation Rate) and 2 charts (Daily Revenue by Status, Top Countries) sharing @date_range and @country filters.".into(),
    });
    let s = r.screen();
    assert!(s.contains("Grounded 3 tables") && s.contains("▸") && s.contains("Thinking"), "{s}");
    // Pressing `t` expands AI Dashboard thinking inline too!
    r.key(KeyCode::Char('t'), KeyModifiers::NONE);
    let s = r.screen();
    dump_buf(&mut r, "04_dash_planning_thinking_expanded");
    assert!(s.contains("Grounded 3 tables") && s.contains("▾") && s.contains("Selecting 2 top KPI tiles"), "{s}");

    // Transition to Generating with progress bar & live widget SQL preview.
    if let Some(Overlay::AiDash(st)) = &mut r.app.overlay {
        st.phase = crate::app::ai_dash::AiDashPhase::Generating;
        st.progress = vec![
            crate::app::ai_dash::WidgetProgress {
                title: "Total Orders & Revenue".into(),
                step: "ready".into(),
                bytes: Some(4 << 20),
                done: true,
                failed: false,
                started: Some(Instant::now()),
                took_ms: Some(1200),
                attempt: 1,
                draft: String::new(),
            },
            crate::app::ai_dash::WidgetProgress {
                title: "Cancellation Rate".into(),
                step: "ready".into(),
                bytes: Some(3 << 20),
                done: true,
                failed: false,
                started: Some(Instant::now()),
                took_ms: Some(900),
                attempt: 1,
                draft: String::new(),
            },
            crate::app::ai_dash::WidgetProgress {
                title: "Daily Revenue by Status".into(),
                step: "writing".into(),
                bytes: None,
                done: false,
                failed: false,
                started: Some(Instant::now()),
                took_ms: None,
                attempt: 1,
                draft: String::new(),
            },
            crate::app::ai_dash::WidgetProgress {
                title: "Top Countries".into(),
                step: "queued".into(),
                bytes: None,
                done: false,
                failed: false,
                started: None,
                took_ms: None,
                attempt: 1,
                draft: String::new(),
            },
        ];
    }
    r.app.update(Msg::AiDashText {
        id: 55,
        idx: 2,
        text: "```sql\nSELECT DATE(created_at) AS day, status, SUM(revenue_usd) AS revenue\nFROM `acme-prod.analytics.orders` WHERE created_at BETWEEN @start_date AND @end_date".into(),
    });
    let s = r.screen();
    dump_buf(&mut r, "04_dash_generating_progress");
    assert!(s.contains("2/4 verified") && s.contains("7.0 MB") && s.contains("SELECT DATE(created_at)"), "{s}");
}

#[test]
fn v04_features_blueprint_edit_log_chart_cross_filter_plan_diag_regex_compute_thought_refactor() {
    let mut r = Rig::new(140, 38);

    // 1. Blueprint inline widget edit (`e`) updates title & goal without AI round-trip.
    let mut st = crate::app::ai_dash::AiDashState::new(false);
    st.phase = crate::app::ai_dash::AiDashPhase::Blueprint;
    st.blueprint = Some(crate::ai::Blueprint {
        name: "Ops".into(),
        date_range: "7d".into(),
        filters: vec![],
        widgets: vec![crate::ai::BlueprintWidget {
            title: "Old Title".into(),
            kind: "tile".into(),
            width: "half".into(),
            goal: "Old Goal".into(),
            enabled: true,
        }],
    });
    r.app.overlay = Some(Overlay::AiDash(Box::new(st)));
    r.key(KeyCode::Char('e'), KeyModifiers::NONE);
    assert!(matches!(&r.app.overlay, Some(Overlay::AiDash(s)) if s.phase == crate::app::ai_dash::AiDashPhase::EditingWidget));
    r.key(KeyCode::Char('u'), KeyModifiers::CONTROL);
    r.typed("Revenue KPI");
    r.key(KeyCode::Tab, KeyModifiers::NONE);
    r.key(KeyCode::Char('u'), KeyModifiers::CONTROL);
    r.typed("Total net revenue");
    r.key(KeyCode::Enter, KeyModifiers::NONE);
    if let Some(Overlay::AiDash(s)) = &r.app.overlay {
        assert_eq!(s.phase, crate::app::ai_dash::AiDashPhase::Blueprint);
        assert_eq!(s.blueprint.as_ref().unwrap().widgets[0].title, "Revenue KPI");
        assert_eq!(s.blueprint.as_ref().unwrap().widgets[0].goal, "Total net revenue");
    } else {
        panic!("expected AiDash overlay");
    }
    r.key(KeyCode::Esc, KeyModifiers::NONE);

    // 2. Regex filter (`~regex`) + computed column (`+`) + chart log-scale (`L`).
    let mut f = Frame::new(vec![Field::new("city", Ty::String), Field::new("rev", Ty::Float), Field::new("cost", Ty::Float)]);
    for (c, rev, cost) in [("Oslo_01", 10.0, 4.0), ("Rome_99", 10_000.0, 2_000.0), ("Berlin_02", 500.0, 100.0)] {
        f.cols[0].push_str(c);
        f.cols[1].push_float(rev);
        f.cols[2].push_float(cost);
        f.len += 1;
    }
    let sheet = crate::grid::sheet::Sheet::new("r", crate::grid::sheet::Kind::Data, Arc::new(f));
    let gid = r.app.id();
    if let Some(q) = r.app.q() {
        q.state = RunState::Done;
        q.grid = Some(Grid::new(sheet, None, 3, gid));
    }
    r.app.focus = Focus::Results;
    r.key(KeyCode::Char('f'), KeyModifiers::NONE);
    r.typed("~^(oslo|rome)_[0-9]+$");
    r.key(KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(r.app.grid().unwrap().top().rows.len(), 2);

    r.key(KeyCode::Char('+'), KeyModifiers::NONE);
    r.typed("margin = rev - cost");
    r.key(KeyCode::Enter, KeyModifiers::NONE);
    let g = r.app.grid().unwrap();
    assert!(g.top().frame.fields.iter().any(|fl| fl.name == "margin"));

    // Toggle chart (`t`) and log-scale (`L`)
    r.key(KeyCode::Char('t'), KeyModifiers::NONE);
    r.key(KeyCode::Char('L'), KeyModifiers::NONE);
    assert!(r.app.grid().unwrap().top().chart.as_ref().unwrap().log_scale);
    assert!(r.screen().contains(" log "));
    r.key(KeyCode::Char('q'), KeyModifiers::NONE);

    // 3. Query plan bottleneck diagnosis & Optimize with AI pill.
    let job = Job {
        id: JobId { project: "p".into(), id: "j1".into(), location: "US".into() },
        stages: vec![crate::bq::types::Stage {
            name: "S02: Join+".into(),
            status: "COMPLETE".into(),
            start: 0,
            end: 5000,
            slot_ms: 42_000,
            read: 1_000,
            written: 500_000,
            spilled: 128 << 20,
            shuffle_bytes: 1 << 30,
            compute_ms_avg: 120,
            compute_ms_max: 2_400,
            ..Default::default()
        }],
        ..Default::default()
    };
    let issues = job.diagnose();
    assert!(issues.iter().any(|i| i.severity == "spill"));
    assert!(issues.iter().any(|i| i.severity == "skew"));
    assert!(issues.iter().any(|i| i.severity == "explosion"));
    if let Some(q) = r.app.q() {
        q.job = Some(job);
        q.bottom = BottomView::Plan;
    }
    let ps = r.screen();
    assert!(ps.contains("SPILL") && ps.contains("SKEW") && ps.contains("Optimize slow stage with AI"), "{ps}");

    // 4. Expandable AI thinking drawer (`Action::ShowThought`) preserves full reasoning after AiDone.
    if let Some(q) = r.app.q() {
        q.bottom = BottomView::Results;
        q.last_thought = Some((2_300, "Claude".into(), "Full reasoning trace: filtered partition column first.".into()));
    }
    assert!(r.screen().contains("Thought 2.3s"));
    r.app.act(Action::ShowThought);
    assert!(matches!(&r.app.overlay, Some(Overlay::Cell(cv)) if cv.title.contains("Claude") && cv.text.contains("Full reasoning trace")));
    r.key(KeyCode::Esc, KeyModifiers::NONE);

    // 5. VerifyRefactor result banner renders cost & latency delta.
    let mut old_f = Frame::new(vec![Field::new("k", Ty::String), Field::new("v", Ty::Int)]);
    old_f.cols[0].push_str("a");
    old_f.cols[1].push_int(1);
    old_f.len = 1;
    let old_s = crate::grid::diff::Side { name: "Before".into(), frame: Arc::new(old_f.clone()), total: 1 };
    let new_s = crate::grid::diff::Side { name: "After".into(), frame: Arc::new(old_f), total: 1 };
    let mut cmp = crate::grid::diff::compare(&old_s, &new_s, &[]).unwrap();
    cmp.diff.as_mut().unwrap().refactor = Some(crate::grid::diff::RefactorDelta {
        old_bytes: 100 << 30,
        new_bytes: 10 << 30,
        old_ms: 4_000,
        new_ms: 1_200,
    });
    let tid = r.app.tab().id;
    r.app.update(Msg::VerifyRefactorDone { tab: tid, res: Ok(Box::new(cmp)) });
    let rs = r.screen();
    assert!(rs.contains("Cost ") && rs.contains("-90%"), "{rs}");

    // 6. Dashboard 1-click cross-filtering sets & toggles `@filter`.
    let dir = tempfile::tempdir().unwrap();
    let dpath = dir.path().join("ops.toml");
    let def = crate::dashboard::DashboardDef {
        name: "Cross".into(),
        project: "p".into(),
        date_range: "7d".into(),
        filters: vec![crate::dashboard::DashFilter {
            name: "status".into(),
            ty: "STRING".into(),
            value: String::new(),
            options: vec!["Complete".into(), "Cancelled".into()],
            options_sql: String::new(),
        }],
        widgets: vec![crate::dashboard::WidgetDef {
            id: "w1".into(),
            title: "By Status".into(),
            kind: crate::dashboard::WidgetKind::Table,
            width: crate::dashboard::CardWidth::Full,
            sql: "SELECT status, COUNT(*) n FROM t GROUP BY 1".into(),
            ..Default::default()
        }],
    };
    crate::dashboard::save_at(&dpath, &def).unwrap();
    r.app.open_dashboard_path(dpath);
    r.app.dash_cross_filter(0, "status", "Complete");
    assert_eq!(r.app.active_dash().unwrap().def.filters[0].value, "Complete");
    r.app.dash_cross_filter(0, "status", "Complete");
    assert_eq!(r.app.active_dash().unwrap().def.filters[0].value, "");
}

impl Rig {
    /// The background or text colour of a cell, by what is written there.
    fn colour(&mut self, text: &str, bg: bool) -> ratatui::style::Color {
        let s = self.screen();
        let (y, l) = s.lines().enumerate().find(|l| l.1.contains(text)).unwrap_or_else(|| panic!("no {text:?} in\n{s}"));
        let x = l[..l.find(text).unwrap()].chars().count();
        let c = &self.term.backend().buffer()[(x as u16, y as u16)];
        if bg { c.bg } else { c.fg }
    }
    fn in_colour(mut self) -> Self {
        self.app.theme = crate::ui::theme::Theme::full("midnight");
        self
    }
    /// Lets effects run out.
    fn rest(&mut self) {
        std::thread::sleep(Duration::from_millis(210));
        self.app.tick();
        assert!(!self.app.fx.running());
    }
}

#[test]
fn a_changed_price_fades_and_a_key_ends_it() {
    let mut r = Rig::new(140, 40).in_colour();
    let t = r.app.theme;
    r.typed("select * from shop.orders");
    r.dry(1 << 20, vec![]);
    assert_eq!(r.colour(" <$0.001 ", true), t.good);
    r.typed(" ");
    r.dry(1 << 40, vec![]);
    let c = r.colour(" $6.25 ", true);
    assert!(c != t.bad, "it starts from the last colour");
    assert!(r.app.next_deadline().unwrap() <= Instant::now() + Duration::from_millis(20));
    r.typed(" ");
    r.dry(1 << 40, vec![]);
    assert_eq!(r.colour(" $6.25 ", true), t.bad);
    // Left alone it ends by itself, and nothing keeps the app awake.
    r.dry(1, vec![]);
    r.screen();
    assert!(r.app.fx.running());
    r.rest();
    assert_eq!(r.colour(" <$0.001 ", true), t.good);
}

#[test]
fn rows_arrive_and_copies_flash() {
    let mut r = Rig::with_rows(5).in_colour();
    let t = r.app.theme;
    let normal = r.colour("Oslo", false);
    // Copying lights up the cell, then it looks as before.
    let cell = r.app.theme.accent;
    r.app.show(What::Cell);
    let row = |r: &mut Rig| {
        r.screen();
        let hit = r.app.pointer.hits.iter().find(|h| h.1 == Hit::GridCell(0, 0)).unwrap().0;
        r.term.backend().buffer()[(hit.x, hit.y)].bg
    };
    assert_ne!(row(&mut r), cell);
    r.rest();
    assert_eq!(row(&mut r), cell);
    // New rows can be read from the first frame on.
    let tab = r.app.tab().id;
    r.app.show(What::Rows(tab));
    let c = r.colour("Oslo", false);
    assert!(c != normal && c != t.panel);
    r.typed("j");
    assert_eq!(r.colour("Oslo", false), normal);
    // Turned off, nothing moves.
    r.app.cfg.animations = false;
    r.app.show(What::Rows(tab));
    assert!(!r.app.fx.running());
}

#[test]
fn a_yank_shows_what_it_took() {
    let mut r = Rig::vim().in_colour();
    r.typed("iselect one, two");
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    let line = r.colour("select", true);
    r.typed("0yw");
    assert_ne!(r.colour("select", true), line);
    assert_eq!(r.colour("two", true), line, "only the word was taken");
    r.rest();
    assert_eq!(r.colour("select", true), line);
    // Deleting copies too, but there is nothing left to show.
    r.typed("x");
    assert!(!r.app.fx.running());
}

#[test]
fn a_running_query_shows_its_stages() {
    use crate::bq::types::Stage;
    let mut r = Rig::new(140, 40);
    let past = |sql: &str, ms, created| Job { kind: "QUERY".into(), sql: sql.into(), created, started: created, ended: created + ms, ..Default::default() };
    r.app.update(Msg::Imported("p".into(), vec![past("select * from shop.orders where id = 1", 8000, 10), past("select * from shop.orders where id = 2", 9000, 20), past("select 1", 60_000, 30)]));
    r.typed("select * from shop.orders where id = 3");
    r.dry(10, vec![]);
    r.key(KeyCode::F(5), KeyModifiers::NONE);
    let set = |r: &mut Rig, secs| if let RunState::Running { since, .. } = &mut r.app.q().unwrap().state { *since = Instant::now() - Duration::from_millis(secs) };
    // The first moment stays quiet: most answers are quick.
    let s = r.screen();
    assert!(s.contains("RUNNING") && !s.contains("Sending"), "{s}");
    set(&mut r, 2000);
    let s = r.screen();
    assert!(s.contains("Sending the query") && s.contains("usually 9.0s"), "{s}");
    let (tab, run) = (r.app.tab().id, r.app.q().unwrap().run_id);
    r.app.update(Msg::Started { tab, run, job: JobId::default() });
    r.app.update(Msg::Progress { tab, run, job: Job { state: "PENDING".into(), ..Default::default() } });
    assert!(r.screen().contains("no free slots"));
    let stage = |name: &str, status: &str, done, step: &str| Stage { name: name.into(), status: status.into(), start: i64::from(status != "PENDING"), done, total: 10, read: 1_500_000, written: 20_000, steps: vec![step.into()], ..Default::default() };
    let stages = vec![stage("S00: Input", "COMPLETE", 10, "READ $1; FROM p.shop.orders"), stage("S01: Join+", "RUNNING", 4, "READ $1; FROM __stage00_output"), stage("S02: Output", "PENDING", 0, "")];
    r.app.update(Msg::Progress { tab, run, job: Job { state: "RUNNING".into(), slot_ms: 61_000, stages, ..Default::default() } });
    let s = r.screen();
    for w in ["✓ Input orders", "Join ", "4/10", "1.5M → 20k rows", "· Output", "14/30 units · 1m01s slot time"] {
        assert!(s.contains(w), "{w} is missing in\n{s}");
    }
    // Without animations the same facts, and no wave.
    let waves = |s: &str| s.chars().filter(|c| ('\u{2801}'..='\u{28ff}').contains(c)).count();
    assert!(waves(&s) > 60);
    r.app.cfg.animations = false;
    let s = r.screen();
    assert!(waves(&s) < 5 && s.contains("4/10"), "{s}");
    r.answer(5, 5);
    assert!(r.screen().contains("5 rows"));
}

impl Rig {
    /// Runs a query that BigQuery needs `secs` for.
    fn long_run(&mut self, secs: u64, res: Result<FirstPage>) -> (u64, u64) {
        self.dry(10, vec![]);
        self.key(KeyCode::F(5), KeyModifiers::NONE);
        let tab = self.app.tab().id;
        let q = self.app.q().unwrap();
        let run = q.run_id;
        if let RunState::Running { since, .. } = &mut q.state {
            *since = Instant::now() - Duration::from_secs(secs);
        }
        self.app.update(Msg::Input(Event::FocusLost));
        self.app.update(Msg::First { tab, run, job: JobId::default(), res });
        (tab, run)
    }
}

#[test]
fn long_queries_say_when_they_end() {
    let page = |total| Ok(FirstPage { frame: rows(0, 5), total, affected: None });
    let info = |tab, run| Msg::JobInfo { tab, run, job: Job { billed: 1 << 36, ..Default::default() } };
    let mut r = Rig::new(140, 40);
    r.typed("select * from shop.orders");
    // The cost comes a moment after the rows, and belongs in the message.
    let (tab, run) = r.long_run(72, page(1_200_000));
    assert!(r.app.notices.is_empty() && r.app.next_deadline().is_some());
    r.app.update(info(tab, run));
    let (title, text) = r.app.notices.pop().unwrap();
    assert_eq!(title, "query 1 finished");
    assert!(text.starts_with("1.2M rows · $0.3") && text.ends_with(" · 1m12s"), "{text}");
    // Quick ones are not worth it, nor is anything while the user is looking.
    let (tab, run) = r.long_run(3, page(5));
    r.app.update(info(tab, run));
    r.app.update(Msg::Input(Event::FocusGained));
    let (tab, run) = r.long_run(60, page(5));
    r.app.update(Msg::Input(Event::FocusGained));
    r.app.update(info(tab, run));
    assert!(r.app.notices.is_empty() && r.app.toast.is_none());
    // Someone in another tab is told inside the app.
    let (tab, run) = r.long_run(60, page(5));
    r.app.update(Msg::Input(Event::FocusGained));
    r.app.new_query("", None);
    r.app.update(info(tab, run));
    assert!(r.app.notices.is_empty());
    let s = r.screen();
    assert!(s.contains("query 1 finished: 5 rows"), "{s}");
}

#[test]
fn failures_are_told_and_cancelled_ones_are_not() {
    let mut r = Rig::new(140, 40);
    r.typed("select * from shop.orders");
    r.long_run(30, Err(anyhow::anyhow!("Resources exceeded\nduring query execution")));
    let (title, text) = r.app.notices.pop().unwrap();
    assert_eq!((title.as_str(), text.as_str()), ("query 1 failed", "Resources exceeded during query execution"));
    r.long_run(30, Err(anyhow::anyhow!("Job execution was cancelled: User requested cancellation")));
    assert!(r.app.notices.is_empty());
    r.app.cfg.notify_after_s = 0;
    r.long_run(30, Err(anyhow::anyhow!("Resources exceeded")));
    assert!(r.app.notices.is_empty());
}

#[test]
fn a_missing_cost_is_left_out() {
    let mut r = Rig::new(140, 40);
    r.typed("select * from shop.orders");
    r.long_run(30, Ok(FirstPage { frame: rows(0, 1), total: 1, affected: None }));
    r.app.ended[0].until = Instant::now();
    r.app.tick();
    assert_eq!(r.app.notices.pop().unwrap().1, "1 row · 30.0s");
    assert!(r.app.ended.is_empty());
}

#[test]
fn starting_in_a_project_leaves_other_queries_alone() {
    let mut r = Rig::new(140, 40);
    r.typed("select * from shop.orders");
    let at = |r: &mut Rig| (r.app.project.clone(), r.app.q().unwrap().project.clone(), r.text());
    r.app.open_in("other");
    assert_eq!(at(&mut r), ("other".into(), "other".into(), String::new()));
    assert!(r.screen().contains("◆ other"));
    // The query of the first project still belongs there, and is found again.
    r.app.open_in("p");
    assert_eq!(at(&mut r), ("p".into(), "p".into(), "select * from shop.orders".into()));
    r.app.open_in("other");
    assert_eq!((r.app.tabs.len(), r.app.project.as_str()), (2, "other"));
    // An empty tab is taken over rather than adding one more.
    r.app.open_in("third");
    assert_eq!((r.app.tabs.len(), r.app.q().unwrap().project.as_str()), (2, "third"));
}

#[test]
fn a_mistyped_project_is_explained() {
    let mut r = Rig::new(140, 40);
    r.app.open_in("my-porject");
    r.app.update(Msg::Projects(Ok(vec!["my-project".into(), "p".into()])));
    let s = r.screen();
    assert!(s.contains("does not list a project my-porject") && s.contains("Switch project"), "{s}");
    r.typed("my-pro\n");
    assert_eq!(r.app.project, "my-project");
}

#[test]
fn without_ollama_everything_else_works_and_it_says_what_is_missing() {
    let mut r = Rig::new(150, 40);
    let url = r.app.cfg.ai.url.clone();
    r.ctrl('l');
    // Nothing to type into yet: the text would be lost.
    assert!(!r.screen().contains("Describe the query"));
    r.app.update(Msg::Models(url.clone(), None));
    let s = r.screen();
    assert!(s.contains("ollama.com") && !s.contains("Describe the query"), "{s}");
    r.ctrl('l');
    r.app.update(Msg::Models(url.clone(), Some(vec!["other:1b".into()])));
    assert!(r.screen().contains("ollama pull"));
    // Installed meanwhile: no restart, and the same key goes on.
    let has = vec![r.app.cfg.ai.ask_model.clone()];
    r.ctrl('l');
    r.app.update(Msg::Models(url.clone(), Some(has.clone())));
    assert!(r.screen().contains("Describe the query"));
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    // An answer nobody waits for opens nothing.
    r.app.update(Msg::Models(url, Some(has)));
    assert!(!r.screen().contains("Describe the query"));
}

#[test]
fn materialize_results_to_table_asks_before_overwriting() {
    let mut r = Rig::new(140, 40);
    r.typed("select id, city from shop.orders");
    r.dry(1000, vec![]);
    r.key(KeyCode::F(5), KeyModifiers::NONE);
    r.answer(5, 5);
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    // Open Save to BigQuery table dialog with `W`.
    r.typed("W");
    let key = match &r.app.overlay {
        Some(Overlay::SaveTable(s)) => s.key,
        _ => panic!("expected SaveTable overlay"),
    };
    r.app.update(Msg::SaveTablePriced { key, res: Ok(("select id, city from shop.orders".into(), 20 << 20)) });
    let s = r.screen();
    assert!(s.contains("Save results to BigQuery table") && s.contains("Create new") && s.contains("20.0 MB"), "{s}");
    // Tab switches to Overwrite, which requires a second Enter confirmation.
    r.key(KeyCode::Tab, KeyModifiers::NONE);
    r.key(KeyCode::Enter, KeyModifiers::NONE);
    assert!(r.screen().contains("overwrite"));
    r.key(KeyCode::Enter, KeyModifiers::NONE);
    assert!(r.app.overlay.is_none());
    r.app.update(Msg::Materialized { dest: TableRef::new("p", "shop", "query_1_out"), res: Ok(Job::default()) });
    assert!(r.screen().contains("Saved to p.shop.query_1_out"));
}

#[test]
fn script_child_jobs_browse_and_load_results() {
    let mut r = Rig::new(140, 40);
    r.typed("declare x int64 default 1;\nselect id, city from shop.orders;");
    r.dry(1000, vec![]);
    r.key(KeyCode::F(5), KeyModifiers::NONE);
    assert!(matches!(r.app.overlay, Some(Overlay::ApproveWrite { .. })), "scripts require explicit full-query approval");
    r.key(KeyCode::Enter, KeyModifiers::NONE);
    let tab = r.app.tab().id;
    let run = r.app.q().unwrap().run_id;
    r.answer(2, 2);
    let child1 = Job { id: JobId { project: "p".into(), id: "c1".into(), location: "EU".into() }, statement: "DECLARE".into(), sql: "declare x int64 default 1".into(), state: "DONE".into(), ..Default::default() };
    let child2 = Job { id: JobId { project: "p".into(), id: "c2".into(), location: "EU".into() }, statement: "SELECT".into(), sql: "select id, city from shop.orders".into(), state: "DONE".into(), billed: 10 << 20, ..Default::default() };
    r.app.update(Msg::ChildJobs { tab, run, res: Ok(vec![child1, child2.clone()]) });
    let s = r.screen();
    assert!(s.contains("2 statements (J)"), "{s}");
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    r.typed("J");
    let s = r.screen();
    assert!(s.contains("Script statements (2)") && s.contains("declare") && s.contains("select"), "{s}");
    // Step to #2 and press `e` to open its SQL in a new tab.
    r.typed("je");
    assert_eq!(r.app.tabs.len(), 2);
    assert_eq!(r.text(), "select id, city from shop.orders");
    // Simulate loading a child result back into tab 1.
    r.app.switch(0);
    let run = r.app.q().map_or(0, |q| q.run_id);
    r.app.update(Msg::ChildResult { tab, run, idx: 1, job: child2, res: Ok(FirstPage { frame: rows(0, 3), total: 3, affected: None }) });
    let s = r.screen();
    assert!(s.contains("step 2/2 (J)") && s.contains("3 rows"), "{s}");
}

#[test]
fn saved_sql_files_round_trip_and_search_in_omni() {
    let dir = tempfile::tempdir().unwrap();
    let mut r = Rig::new(140, 40);
    r.app.cfg.queries_dir = dir.path().display().to_string();
    r.typed("select 42 as answer");
    r.app.act(Action::SaveFile);
    assert!(r.screen().contains("Save SQL file"));
    r.ctrl('u');
    r.typed("team/answer\n");
    assert!(dir.path().join("team/answer.sql").exists());
    // Open a new tab and find it with Ctrl+K using `/` prefix.
    r.app.act(Action::NewTab);
    r.ctrl('k');
    r.typed("/team/ans");
    assert!(r.screen().contains("team/answer.sql"));
    r.key(KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(r.text().trim(), "select 42 as answer");
    // Ctrl+S updates the linked `.sql` file directly on disk.
    r.app.q().unwrap().ed.set("select 99 as answer");
    r.ctrl('s');
    assert_eq!(std::fs::read_to_string(dir.path().join("team/answer.sql")).unwrap().trim(), "select 99 as answer");
    // External editor action sets the handoff flag cleanly.
    r.app.act(Action::ExternalEditor);
    assert!(r.app.edit_external);
}

#[test]
fn remote_openai_endpoint_requires_privacy_confirmation() {
    let mut r = Rig::new(140, 40);
    r.app.cfg.ai.provider = "openai".into();
    r.app.cfg.ai.url = "https://api.openai.com/v1".into();
    r.app.ai.client = crate::ai::Ai::configured(&r.app.cfg.ai.url, "openai", "", "medium");
    r.app.ai.ask_ready = true;
    r.ctrl('l');
    let s = r.screen();
    assert!(s.contains("Send schemas & prompt to OpenAI?") && s.contains("api.openai.com"), "{s}");
    // Confirming approves the remote URL for this session and proceeds to the Ask prompt.
    r.key(KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(r.app.ai.confirmed_remote.as_deref(), Some("openai:https://api.openai.com/v1"));
    assert!(r.screen().contains("Describe the query"));
}

#[test]
fn mini_dashboard_studio_multi_series_filters_and_manual_refresh() {
    let dir = tempfile::tempdir().unwrap();
    let mut r = Rig::new(150, 42);
    r.app.cfg.dashboards_dir = dir.path().display().to_string();
    // Run a wide multi-metric query in a query tab.
    r.typed("select day, revenue, cost from shop.orders where day >= @start_date");
    r.dry(1000, vec![]);
    r.key(KeyCode::F(5), KeyModifiers::NONE);
    let tab = r.app.tab().id;
    let run = r.app.q().unwrap().run_id;
    let mut f = Frame::new(vec![Field::new("day", Ty::Date), Field::new("revenue", Ty::Float), Field::new("cost", Ty::Float)]);
    for (d, rev, cost) in [("2026-12-26", 100.0, 40.0), ("2026-12-27", 140.0, 55.0), ("2026-12-28", 180.0, 65.0)] {
        f.cols[0].push_str(d);
        f.cols[1].push_float(rev);
        f.cols[2].push_float(cost);
        f.len += 1;
    }
    r.app.update(Msg::First { tab, run, job: JobId::default(), res: Ok(FirstPage { frame: f, total: 3, affected: None }) });

    // Pin to dashboard opens Widget Studio with live preview!
    r.app.act(Action::PinToDashboard);
    let s = r.screen();
    assert!(s.contains("Widget Studio") && s.contains("LIVE PREVIEW") && s.contains("revenue"), "{s}");
    // Navigate to Y value(s) row and press Space to add `cost` (wide multi-series!).
    if let Some(Overlay::WidgetStudio(st)) = &mut r.app.overlay {
        st.ctrl_sel = st.control_rows().iter().position(|x| *x == "y").unwrap();
    }
    r.key(KeyCode::Char(' '), KeyModifiers::NONE);
    let s = r.screen();
    assert!(s.contains("[✓] revenue") && s.contains("[✓] cost"), "{s}");
    // Save to dashboard (Ctrl+S): creates dedicated TOML file and opens DashboardTab.
    r.ctrl('s');
    assert!(matches!(r.app.tab().kind, TabKind::Dashboard(_)));
    let dash_files = crate::dashboard::list(dir.path());
    assert_eq!(dash_files.len(), 1);
    assert_eq!(dash_files[0].def.widgets[0].chart.as_ref().unwrap().y, ["revenue", "cost"]);

    // Change Date Range shared filter: marks widgets stale and waits for Refresh (never auto-runs!).
    r.typed("f");
    assert!(r.screen().contains("Shared Filter"));
    r.key(KeyCode::Down, KeyModifiers::NONE);
    r.key(KeyCode::Enter, KeyModifiers::NONE);
    let dash_tab = r.app.tab().id;
    let is_stale = match &r.app.tab().kind {
        TabKind::Dashboard(d) => d.widgets[0].stale && !d.widgets[0].running,
        _ => false,
    };
    assert!(is_stale, "changing a filter must wait for explicit Refresh");

    // Combined refresh cost above limit asks confirmation before running!
    let dkey = match &r.app.tab().kind {
        TabKind::Dashboard(d) => d.widgets[0].dry_key,
        _ => 0,
    };
    r.app.update(Msg::DashDry { tab: dash_tab, key: dkey, res: Ok(DryRun { bytes: 1 << 40, precise: true, statement: "SELECT".into(), ..Default::default() }) });
    r.typed("r");
    assert!(r.screen().contains("Refresh dashboard?"));
    r.key(KeyCode::Esc, KeyModifiers::NONE);

    // Zoom into the widget (Enter) and back out (q).
    r.key(KeyCode::Enter, KeyModifiers::NONE);
    assert!(matches!(&r.app.tab().kind, TabKind::Dashboard(d) if d.zoomed == Some(0)));
    r.typed("q");
    assert!(matches!(&r.app.tab().kind, TabKind::Dashboard(d) if d.zoomed.is_none()));
}

#[test]
fn mini_dashboard_and_studio_are_responsive_at_every_size() {
    use crate::dashboard::*;
    let dir = tempfile::tempdir().unwrap();
    let def = DashboardDef {
        name: "Checkout Launch".into(),
        project: "p".into(),
        date_range: "14d".into(),
        filters: vec![
            DashFilter { name: "region".into(), ty: "STRING".into(), value: "EMEA".into(), options: vec!["".into(), "EMEA".into()], options_sql: String::new() },
            DashFilter { name: "platform".into(), ty: "STRING".into(), value: String::new(), options: vec![], options_sql: String::new() },
        ],
        widgets: vec![
            WidgetDef { id: "k1".into(), title: "Orders".into(), kind: WidgetKind::Tile, width: CardWidth::Half, sql: "select 1".into(), chart: None, ..Default::default() },
            WidgetDef { id: "k2".into(), title: "Revenue".into(), kind: WidgetKind::Tile, width: CardWidth::Half, sql: "select 1".into(), chart: None, ..Default::default() },
            WidgetDef { id: "c1".into(), title: "Revenue by region".into(), kind: WidgetKind::Chart, width: CardWidth::Half, sql: "select 1".into(), chart: Some(ChartCfg { bars: false, x: "day".into(), y: vec!["rev".into()], split: Some("region".into()), agg: "sum".into(), grain: "auto".into() }), ..Default::default() },
            WidgetDef { id: "t1".into(), title: "Top endpoints".into(), kind: WidgetKind::Table, width: CardWidth::Half, sql: "select 1".into(), chart: None, ..Default::default() },
        ],
    };
    let path = save_new(dir.path(), &def).unwrap();
    let mut r = Rig::new(150, 42);
    r.app.cfg.dashboards_dir = dir.path().display().to_string();
    r.app.open_dashboard_path(path);
    // Populate frames for all 4 widgets.
    let mut kpi_f = Frame::new(vec![Field::new("day", Ty::Date), Field::new("revenue_usd", Ty::Float)]);
    for (d, v) in [("2026-12-26", 1000.0), ("2026-12-27", 1250.0), ("2026-12-28", 1420.0)] {
        kpi_f.cols[0].push_str(d);
        kpi_f.cols[1].push_float(v);
        kpi_f.len += 1;
    }
    let mut ch_f = Frame::new(vec![Field::new("day", Ty::Date), Field::new("region", Ty::String), Field::new("rev", Ty::Float)]);
    for (d, reg, v) in [("2026-12-26", "EMEA", 40.0), ("2026-12-26", "AMER", 60.0), ("2026-12-27", "EMEA", 55.0), ("2026-12-27", "AMER", 72.0)] {
        ch_f.cols[0].push_str(d);
        ch_f.cols[1].push_str(reg);
        ch_f.cols[2].push_float(v);
        ch_f.len += 1;
    }
    if let TabKind::Dashboard(d) = &mut r.app.tab().kind {
        d.widgets[0].frame = Some(Arc::new(kpi_f.clone()));
        d.widgets[1].frame = Some(Arc::new(kpi_f));
        d.widgets[2].frame = Some(Arc::new(ch_f.clone()));
        d.widgets[3].frame = Some(Arc::new(ch_f));
        for i in 0..4 {
            d.rebuild_widget(i);
        }
    }
    if let Ok(dump_dir) = std::env::var("BQX_DUMP_HERO_DASH") {
        let mut h = Rig::new(136, 36).in_colour();
        h.app.project = "analytics-prod".into();
        h.app.ai.ask_ready = true;
        h.app.spend_today = 6_442_450_944; // ~6.0 GB -> ~$0.04
        let hdef = DashboardDef {
            name: "Checkout Launch".into(),
            project: "analytics-prod".into(),
            date_range: "14d".into(),
            filters: vec![
                DashFilter { name: "region".into(), ty: "STRING".into(), value: "All".into(), options: vec!["".into(), "AMER".into(), "EMEA".into(), "APAC".into()], options_sql: String::new() },
                DashFilter { name: "platform".into(), ty: "STRING".into(), value: "All".into(), options: vec!["".into(), "web".into(), "ios".into(), "android".into()], options_sql: String::new() },
            ],
            widgets: vec![
                WidgetDef { id: "k1".into(), title: "Orders (14d)".into(), kind: WidgetKind::Tile, width: CardWidth::Half, sql: "select 1".into(), chart: None, ..Default::default() },
                WidgetDef { id: "k2".into(), title: "Daily Revenue".into(), kind: WidgetKind::Tile, width: CardWidth::Half, sql: "select 1".into(), chart: None, ..Default::default() },
                WidgetDef { id: "k3".into(), title: "Checkout Error Rate".into(), kind: WidgetKind::Tile, width: CardWidth::Half, sql: "select 1".into(), chart: None, ..Default::default() },
                WidgetDef { id: "c1".into(), title: "Daily Revenue by Region".into(), kind: WidgetKind::Chart, width: CardWidth::Half, sql: "select 1".into(), chart: Some(ChartCfg { bars: false, x: "day".into(), y: vec!["revenue_usd".into()], split: Some("region".into()), agg: "sum".into(), grain: "day".into() }), ..Default::default() },
                WidgetDef { id: "t1".into(), title: "Top Failing Endpoints".into(), kind: WidgetKind::Table, width: CardWidth::Half, sql: "select 1".into(), chart: None, ..Default::default() },
            ],
        };
        let hp = save_new(dir.path(), &hdef).unwrap();
        h.app.cfg.dashboards_dir = dir.path().display().to_string();
        h.app.open_dashboard_path(hp);
        h.app.toast = None;
        let mut ord_f = Frame::new(vec![Field::new("day", Ty::Date), Field::new("orders", Ty::Int)]);
        let mut rev_f = Frame::new(vec![Field::new("day", Ty::Date), Field::new("revenue_usd", Ty::Float)]);
        let mut err_f = Frame::new(vec![Field::new("day", Ty::Date), Field::new("error_pct", Ty::Float)]);
        let mut reg_f = Frame::new(vec![Field::new("day", Ty::Date), Field::new("region", Ty::String), Field::new("revenue_usd", Ty::Float)]);
        for i in 0..14 {
            let day = format!("2026-12-{:02}", 15 + i);
            ord_f.cols[0].push_str(&day);
            ord_f.cols[1].push_int(1180 + i * 51 + (i % 3) * 18);
            ord_f.len += 1;
            rev_f.cols[0].push_str(&day);
            rev_f.cols[1].push_float(54_200.0 + i as f64 * 2_340.0);
            rev_f.len += 1;
            err_f.cols[0].push_str(&day);
            err_f.cols[1].push_float((0.68 - i as f64 * 0.026).max(0.31));
            err_f.len += 1;
            for (reg, base, slope) in [("AMER", 23_400.0, 1_190.0), ("EMEA", 17_800.0, 845.0), ("APAC", 12_100.0, 370.0)] {
                reg_f.cols[0].push_str(&day);
                reg_f.cols[1].push_str(reg);
                reg_f.cols[2].push_float(base + i as f64 * slope + ((i * 7) % 5) as f64 * 120.0);
                reg_f.len += 1;
            }
        }
        let mut ep_f = Frame::new(vec![Field::new("endpoint", Ty::String), Field::new("errors", Ty::Int), Field::new("p99_ms", Ty::Int)]);
        for (ep, errs, p99) in [
            ("/v2/checkout/confirm", 41, 812),
            ("/v2/payments/3ds", 27, 940),
            ("/v2/cart/apply-promo", 19, 410),
            ("/v2/shipping/quote", 14, 385),
            ("/v2/tax/estimate", 9, 290),
            ("/v2/orders/status", 5, 145),
        ] {
            ep_f.cols[0].push_str(ep);
            ep_f.cols[1].push_int(errs);
            ep_f.cols[2].push_int(p99);
            ep_f.len += 1;
        }
        if let TabKind::Dashboard(d) = &mut h.app.tab().kind {
            d.widgets[0].frame = Some(Arc::new(ord_f));
            d.widgets[1].frame = Some(Arc::new(rev_f));
            d.widgets[2].frame = Some(Arc::new(err_f));
            d.widgets[3].frame = Some(Arc::new(reg_f));
            d.widgets[4].frame = Some(Arc::new(ep_f));
            for i in 0..5 {
                d.rebuild_widget(i);
            }
        }
        let _ = std::fs::create_dir_all(&dump_dir);
        let _ = h.screen();
        let buf = h.term.backend().buffer();
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                let c = &buf[(x, y)];
                let rgb = |col: ratatui::style::Color| match col {
                    ratatui::style::Color::Rgb(r, g, b) => format!("{r},{g},{b}"),
                    _ => "0,0,0".into(),
                };
                let bold = c.modifier.contains(ratatui::style::Modifier::BOLD) as u8;
                let ital = c.modifier.contains(ratatui::style::Modifier::ITALIC) as u8;
                out.push_str(&format!("{}\t{}\t{}\t{}\t{}\n", rgb(c.fg), rgb(c.bg), bold, ital, c.symbol().replace('\n', " ")));
            }
            out.push_str("---ROW---\n");
        }
        let _ = std::fs::write(std::path::Path::new(&dump_dir).join("dashboard.cells"), out);
    }
    for (w, h) in [(40, 12), (60, 20), (76, 32), (100, 36), (140, 42), (200, 55)] {
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| crate::ui::draw(f, &mut r.app)).unwrap();
    }
    // Also sweep Widget Studio across narrow (stacked) and wide (side-by-side) sizes!
    r.typed("e");
    assert!(matches!(r.app.overlay, Some(Overlay::WidgetStudio(_))));
    for (w, h) in [(44, 16), (76, 32), (110, 36), (160, 45)] {
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| crate::ui::draw(f, &mut r.app)).unwrap();
    }
}

#[test]
fn discoverability_action_bars_context_palette_and_searchable_help() {
    let mut r = Rig::with_rows(20);
    let s = r.screen();
    // Top bar compact icon pills + editor pills + results action strip with inline 1-key hints.
    assert!(s.contains("≡") && s.contains("⊞") && s.contains("Ctrl+K"), "{s}");
    assert!(s.contains("Format") && s.contains("Save") && s.contains("Pin"), "{s}");
    assert!(s.contains("Filter f") && s.contains("Chart t") && s.contains("Export e") && s.contains("⋯ More"), "{s}");

    // Clicking Results "More" opens context menu anchored to Results even if focus was Editor.
    r.app.focus = Focus::Editor;
    r.click(MouseButton::Left, &Hit::PaneMenu(Focus::Results));
    assert_eq!(r.app.focus, Focus::Results);
    assert!(matches!(r.app.overlay, Some(Overlay::Menu { .. })));
    r.key(KeyCode::Esc, KeyModifiers::NONE);

    // Running a command records it as recent and surfaces it at the top of Ctrl+K.
    r.app.act(Action::Format);
    r.ctrl('k');
    let pal = r.screen();
    assert!(pal.contains("Format SQL") && pal.contains("recent"), "{pal}");
    assert!(pal.contains("Filter column") && pal.contains("Draw a chart"), "{pal}");
    r.key(KeyCode::Esc, KeyModifiers::NONE);

    // Searchable, context-aware Help starts with Core 8 + current pane (Grid) and filters live.
    r.typed("?");
    let h0 = r.screen();
    assert!(h0.contains("Start Here (Core 8)") && h0.contains("Grid (current pane)"), "{h0}");
    r.typed("dashboard");
    let h1 = r.screen();
    assert!(h1.contains("Widget Studio") && !h1.contains("Start Here"), "{h1}");
    // First Esc clears filter; second Esc closes help.
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    assert!(matches!(r.app.overlay, Some(Overlay::Help { ref filter, .. }) if filter.text.is_empty()));
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    assert!(r.app.overlay.is_none());
}

#[test]
fn polish_hover_coach_toast_dismiss_tab_menu_interactive_views_and_grouped_settings() {
    // 1. Hover shortcut coach + clickable start screen + actionable auth card + click-to-dismiss toast.
    let mut r = Rig::new(140, 40);
    let s = r.screen();
    assert!(s.contains("open or create a mini-dashboard"), "{s}");
    // Hover Format pill -> status bar teaches its shortcut.
    let fmt_r = r.app.pointer.hits.iter().find(|(_, h)| *h == Hit::Do(Action::Format)).unwrap().0;
    r.mouse(MouseEventKind::Moved, fmt_r.x + 1, fmt_r.y);
    let coached = r.screen();
    assert!(coached.contains("Format SQL") && coached.contains("Alt+F"), "{coached}");
    r.mouse(MouseEventKind::Moved, 0, 0);

    // Auth error shows actionable inline Connect Google Cloud card, and clicking toast dismisses it.
    r.app.toast(Tone::Bad, "No Google credentials found. Run: gcloud auth application-default login");
    let auth_s = r.screen();
    assert!(auth_s.contains("Connect Google Cloud") && auth_s.contains("Copy command"), "{auth_s}");
    // Full modal hides toast so it never overlaps modal footer.
    r.app.act(Action::Help);
    let modal_s = r.screen();
    assert!(!modal_s.contains("No Google credentials"), "{modal_s}");
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    r.screen();
    r.click(MouseButton::Left, &Hit::Toast);
    assert!(r.app.toast.is_none());

    // 2. Tab right-click context menu & Duplicate tab.
    r.typed("select 42");
    r.screen();
    r.click(MouseButton::Right, &Hit::Tab(0));
    let tm = r.screen();
    assert!(tm.contains("Duplicate tab") && tm.contains("Rename tab"), "{tm}");
    r.typed("d");
    assert_eq!(r.app.tabs.len(), 2);
    // Hovering inactive tab 0 reveals its close hit target.
    let t0 = r.app.pointer.hits.iter().find(|(_, h)| *h == Hit::Tab(0)).unwrap().0;
    r.mouse(MouseEventKind::Moved, t0.x + 1, t0.y);
    r.screen();
    assert!(r.app.pointer.hits.iter().any(|(_, h)| *h == Hit::CloseTab(0)));
    r.mouse(MouseEventKind::Moved, 0, 0);

    // 3. Always-visible Explorer search box activates on click.
    r.ctrl('e');
    let exp = r.screen();
    assert!(exp.contains("Filter tables"), "{exp}");
    r.click(MouseButton::Left, &Hit::PaneKey(Focus::Explorer, '/'));
    assert!(r.app.explorer.filtering);
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    r.key(KeyCode::Esc, KeyModifiers::NONE);

    // 4. Table view quick actions + clickable schema column rows.
    r.app.open_table(TableRef::new("p", "shop", "orders"), TablePage::Schema);
    let tbl = r.screen();
    assert!(tbl.contains("Query") && tbl.contains("Copy name") && tbl.contains("Filter"), "{tbl}");
    assert!(r.app.pointer.hits.iter().any(|(_, h)| matches!(h, Hit::TableCol(0, c) if c == "id")));

    // 5. Jobs filter chips are clickable.
    r.app.act(Action::Jobs);
    let jobs_s = r.screen();
    assert!(jobs_s.contains("mine") && jobs_s.contains("everyone") && jobs_s.contains("Search"), "{jobs_s}");
    assert!(r.app.pointer.hits.iter().any(|(_, h)| *h == Hit::PaneKey(Focus::Results, 'm')));
    assert!(r.app.pointer.hits.iter().any(|(_, h)| *h == Hit::PaneKey(Focus::Results, 'f')));
    assert!(r.app.pointer.hits.iter().any(|(_, h)| *h == Hit::PaneKey(Focus::Results, '/')));

    // 6. Grouped Settings dialog shows section headings & toggle pills.
    r.app.act(Action::Config);
    let set_s = r.screen();
    assert!(set_s.contains("Appearance & Editor") && set_s.contains("BigQuery & Cost Guard") && set_s.contains("Folders & Files") && set_s.contains("AI Assistant"), "{set_s}");
    r.key(KeyCode::Esc, KeyModifiers::NONE);
}

#[test]
fn fullscreen_toggle_editor_run_autosplit_results_and_esc() {
    let mut r = Rig::with_rows(20);
    // Start in Editor, split screen: both Full pills visible.
    r.app.focus = Focus::Editor;
    let split_s = r.screen();
    assert!(split_s.contains("Full") && split_s.contains("RESULTS"), "{split_s}");

    // 1. Alt+Z fullscreens Editor (hides RESULTS, shows Split pill).
    r.key(KeyCode::Char('z'), KeyModifiers::ALT);
    assert!(r.app.layout.zoom && r.app.focus == Focus::Editor);
    let ed_full = r.screen();
    assert!(ed_full.contains("Split") && !ed_full.contains("RESULTS"), "{ed_full}");

    // Esc exits Editor fullscreen back to split screen (still focused on Editor!).
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    assert!(!r.app.layout.zoom && r.app.focus == Focus::Editor);

    // 2. Fullscreen Editor again, then Run -> automatically drops back to split screen!
    r.click(MouseButton::Left, &Hit::ZoomPane(Focus::Editor));
    assert!(r.app.layout.zoom && r.app.focus == Focus::Editor);
    r.dry(10, vec![]);
    r.key(KeyCode::F(5), KeyModifiers::NONE);
    assert!(!r.app.layout.zoom, "running a query automatically returns to split screen");
    r.answer(20, 20);
    r.screen();

    // 3. Clicking Results [Full z] while focused on Editor focuses Results AND fullscreens it.
    r.app.focus = Focus::Editor;
    r.screen();
    r.click(MouseButton::Left, &Hit::ZoomPane(Focus::Results));
    assert!(r.app.layout.zoom && r.app.focus == Focus::Results);
    let res_full = r.screen();
    assert!(res_full.contains("Split z") && !res_full.contains("QUERY 1"), "{res_full}");

    // Hitting the same fullscreen shortcut (z or Alt+Z) returns to split screen.
    r.typed("z");
    assert!(!r.app.layout.zoom && r.app.focus == Focus::Results);

    // Re-enter fullscreen Results, then Esc exits fullscreen first (staying on Results),
    // and a second Esc jumps back to Editor.
    r.key(KeyCode::Char('z'), KeyModifiers::ALT);
    assert!(r.app.layout.zoom && r.app.focus == Focus::Results);
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    assert!(!r.app.layout.zoom && r.app.focus == Focus::Results);
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    assert_eq!(r.app.focus, Focus::Editor);
}

#[test]
fn walkthrough_tutorial_sandbox_try_it_and_persists_off() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.toml");
    std::fs::write(&cfg_path, "theme = \"midnight\"\n").unwrap();

    let mut r = Rig::new(150, 40);
    r.app.use_config_file(cfg_path.clone());
    r.app.maybe_start_tutorial();
    assert!(r.app.tutorial.is_some());
    let s1 = r.screen();
    assert!(s1.contains("Walkthrough 1/5") && s1.contains("Welcome to bqx") && s1.contains("Next"), "{s1}");
    assert!(s1.contains("thelook_ecommerce.orders") && s1.contains("Complete") && s1.contains("4.2 MB"), "public dataset query, sandbox rows, and cost chip visible\n{s1}");

    // Advance to Step 2 and try Alt+Z fullscreen live.
    r.click(MouseButton::Left, &Hit::TutNext);
    assert_eq!(r.app.tutorial.as_ref().unwrap().step, 1);
    r.key(KeyCode::Char('z'), KeyModifiers::ALT);
    assert!(r.app.tutorial.as_ref().unwrap().tried[1]);
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    assert!(r.app.tutorial.is_some() && !r.app.layout.zoom);
    let s2 = r.screen();
    assert!(s2.contains("Nice! You tried it"), "{s2}");

    // Advance via Alt+Right to Step 3 (Results) and try `t` Chart live.
    r.key(KeyCode::Right, KeyModifiers::ALT);
    assert_eq!(r.app.tutorial.as_ref().unwrap().step, 2);
    assert_eq!(r.app.focus, Focus::Results);
    r.typed("t");
    assert!(r.app.tutorial.as_ref().unwrap().tried[2]);

    // Step through to Step 5 and click Finish.
    r.key(KeyCode::Right, KeyModifiers::ALT);
    r.key(KeyCode::Right, KeyModifiers::ALT);
    let s5 = r.screen();
    assert!(s5.contains("Walkthrough 5/5") && s5.contains("Finish"), "{s5}");
    r.click(MouseButton::Left, &Hit::TutNext);
    assert!(r.app.tutorial.is_none());
    assert!(!r.app.cfg.tutorial);
    assert_eq!(r.app.tabs.len(), 1, "sandbox tab cleaned up");

    // Verify `tutorial = false` was persisted to config.toml and never auto-starts again.
    let saved = std::fs::read_to_string(&cfg_path).unwrap();
    assert!(saved.contains("tutorial = false"), "{saved}");
    let parsed = Config::parse(&saved).unwrap();
    assert!(!parsed.tutorial);
    r.app.maybe_start_tutorial();
    assert!(r.app.tutorial.is_none(), "never auto-starts again once turned off");

    // Still replayable manually via Ctrl+K / Action::Tutorial, and Skip dismisses cleanly.
    r.app.act(Action::Tutorial);
    assert!(r.app.tutorial.is_some());
    r.screen();
    r.click(MouseButton::Left, &Hit::TutSkip);
    assert!(r.app.tutorial.is_none());
}

#[test]
#[ignore]
fn perf_bench() {
    use crate::grid::{chart, diff, ops};
    use std::time::Instant;

    let build_frame = |n: usize| {
        let fields = vec![
            Field::new("day", Ty::Date),
            Field::new("region", Ty::String),
            Field::new("channel", Ty::String),
            Field::new("user_id", Ty::Int),
            Field::new("revenue", Ty::Float),
            Field::new("amount", Ty::Numeric),
        ];
        let mut f = Frame::new(fields);
        f.reserve(n);
        let regions = ["AMER", "EMEA", "APAC", "LATAM"];
        let channels = ["web", "ios", "android", "pos"];
        for i in 0..n {
            f.cols[0].push_str(&format!("2026-12-{:02}", (i % 28) + 1));
            f.cols[1].push_str(regions[i % 4]);
            f.cols[2].push_str(channels[(i / 4) % 4]);
            f.cols[3].push_int((i as i64 * 2_654_435_761) & 0xFFFF_FFFF);
            f.cols[4].push_float(((i % 1000) as f64) * 1.37);
            f.cols[5].push_str(&format!("{}.{:02}", (i * 37) % 100_000, i % 100));
            f.len += 1;
        }
        Arc::new(f)
    };

    let f100 = build_frame(100_000);
    let tmp = tempfile::tempdir().unwrap();

    // 1. JSONL export (100k rows)
    let t0 = Instant::now();
    crate::export::write_file(&tmp.path().join("out.jsonl"), crate::export::Format::Jsonl, &f100).unwrap();
    eprintln!("BENCH jsonl_100k: {:.2}ms", t0.elapsed().as_secs_f64() * 1000.0);

    // 2. Parquet export (100k rows)
    let t0 = Instant::now();
    crate::export::write_file(&tmp.path().join("out.parquet"), crate::export::Format::Parquet, &f100).unwrap();
    eprintln!("BENCH parquet_100k: {:.2}ms", t0.elapsed().as_secs_f64() * 1000.0);

    // 3. Clipboard IN (...) (15k rows)
    let f15 = build_frame(15_000);
    let t0 = Instant::now();
    let _in_s = crate::export::to_text(&f15.take(&[3], &(0..15_000u32).collect::<Vec<_>>()), "in");
    eprintln!("BENCH to_text_in_15k: {:.2}ms", t0.elapsed().as_secs_f64() * 1000.0);

    // 4. NUMERIC sort (100k rows)
    let mut s = Sheet::new("t", Kind::Data, f100.clone());
    s.col = 5;
    let t0 = Instant::now();
    s.sort(Sort::Only(false));
    eprintln!("BENCH numeric_sort_100k: {:.2}ms", t0.elapsed().as_secs_f64() * 1000.0);

    // 5. ops::describe (100k rows x 6 cols)
    let s = Sheet::new("t", Kind::Data, f100.clone());
    let t0 = Instant::now();
    let _d = ops::describe(&s);
    eprintln!("BENCH describe_100k: {:.2}ms", t0.elapsed().as_secs_f64() * 1000.0);

    // 6. diff::compare (50k rows x 6 cols, multi-key discovery)
    let fa = build_frame(50_000);
    let fb = build_frame(50_000);
    let sa = diff::Side { name: "a".into(), frame: fa, total: 50_000 };
    let sb = diff::Side { name: "b".into(), frame: fb, total: 50_000 };
    let t0 = Instant::now();
    let _cmp = diff::compare(&sa, &sb, &[]).unwrap();
    eprintln!("BENCH diff_compare_50k: {:.2}ms", t0.elapsed().as_secs_f64() * 1000.0);

    // 7. chart::build + splits (100k rows)
    let s = Sheet::new("t", Kind::Data, f100.clone());
    let spec = chart::Spec { x: 0, y: Some(4), split: Some(1), agg: chart::Agg::Sum, grain: None, bars: false, rows: None };
    let t0 = Instant::now();
    let _sp = chart::splits(&s, 0);
    let _ch = chart::build(&s, &spec).unwrap();
    eprintln!("BENCH chart_100k: {:.2}ms", t0.elapsed().as_secs_f64() * 1000.0);

    // 8. Filter numeric & contains (100k rows)
    let mut s = Sheet::new("t", Kind::Data, f100.clone());
    let t0 = Instant::now();
    s.add_filter(crate::grid::sheet::Filter::parse(3, ">1000000").unwrap());
    s.add_filter(crate::grid::sheet::Filter::parse(1, "em").unwrap());
    eprintln!("BENCH filter_100k: {:.2}ms", t0.elapsed().as_secs_f64() * 1000.0);

    // 9. BigQuery REST JSON row page decode (20,000 rows x 6 cols = 120,000 cells)
    let fields = f100.fields.clone();
    let mut body = String::from(r#"{"totalRows":"20000","rows":["#);
    for i in 0..20_000usize {
        if i > 0 {
            body.push(',');
        }
        body.push_str(&format!(
            r#"{{"f":[{{"v":"2026-12-{:02}"}},{{"v":"{}"}},{{"v":"{}"}},{{"v":"{}"}},{{"v":"{:.2}"}},{{"v":"{}.{:02}"}}]}}"#,
            (i % 28) + 1,
            ["AMER", "EMEA", "APAC", "LATAM"][i % 4],
            ["web", "ios", "android", "pos"][(i / 4) % 4],
            i * 7919,
            (i % 1000) as f64 * 1.37,
            (i * 37) % 100_000,
            i % 100,
        ));
    }
    body.push_str("]}");
    let body_bytes = body.as_bytes();
    let t0 = Instant::now();
    for _ in 0..5 {
        let _ = crate::bq::decode::decode_rows_page(body_bytes, &fields).unwrap();
    }
    eprintln!("BENCH decode_20k_rows: {:.2}ms", t0.elapsed().as_secs_f64() * 1000.0 / 5.0);

    // 10. 1M-row filter, freq, and group
    let f1m = build_frame(1_000_000);
    let mut s1m = Sheet::new("t1m", Kind::Data, f1m.clone());
    let t0 = Instant::now();
    s1m.add_filter(crate::grid::sheet::Filter::parse(3, ">500000000").unwrap());
    s1m.add_filter(crate::grid::sheet::Filter::parse(1, "em").unwrap());
    eprintln!("BENCH filter_1m: {:.2}ms", t0.elapsed().as_secs_f64() * 1000.0);

    let mut s1m_fg = Sheet::new("t1m", Kind::Data, f1m);
    s1m_fg.col = 1;
    let t0 = Instant::now();
    let _fr = ops::freq(&s1m_fg).unwrap();
    eprintln!("BENCH freq_1m: {:.2}ms", t0.elapsed().as_secs_f64() * 1000.0);

    let t0 = Instant::now();
    let _gr = ops::group(&s1m_fg).unwrap();
    eprintln!("BENCH group_1m: {:.2}ms", t0.elapsed().as_secs_f64() * 1000.0);
}

#[test]
fn widget_studio_sql_editor_shows_and_moves_cursor() {
    let mut r = Rig::new(140, 40);
    r.app.q().unwrap().ed.set("SELECT 1 AS a\nFROM t");
    r.app.act(Action::PinToDashboard);
    assert!(matches!(r.app.overlay, Some(Overlay::WidgetStudio(_))));

    // Controls focus: no SQL cursor yet.
    let _ = r.screen();

    // Switch to SQL editor via Tab -> cursor must be positioned on the SQL box and move as we edit.
    r.key(KeyCode::Tab, KeyModifiers::NONE);
    let scr = r.screen();
    assert!(scr.contains("1:1") || scr.contains("2:7"), "expected line:col in SQL header:\n{scr}");
    let p0 = r.term.get_cursor_position().unwrap();
    assert!(p0.x > 0 && p0.y > 10, "cursor should be placed inside the SQL box, got {p0:?}");

    r.typed(" WHERE x = 1");
    let _ = r.screen();
    let p1 = r.term.get_cursor_position().unwrap();
    assert!(p1.x > p0.x, "cursor x should advance when typing: p0={p0:?} p1={p1:?}");

    r.key(KeyCode::Enter, KeyModifiers::NONE);
    let _ = r.screen();
    let p2 = r.term.get_cursor_position().unwrap();
    assert_eq!(p2.y, p1.y + 1, "cursor y should move down on Enter: p1={p1:?} p2={p2:?}");
    assert!(p2.x < p1.x, "cursor x should return to start of new line: p1={p1:?} p2={p2:?}");
}

#[test]
fn table_filter_prompt_draws_only_one_card_no_ghost_box() {
    let mut r = Rig::new(140, 40);
    r.typed("select 1");
    r.dry(1024, vec![]);
    r.app.act(Action::Run);
    r.answer(10, 10);
    r.app.focus = Focus::Results;
    r.typed("f");
    let scr = r.screen();
    let bar_rows: Vec<usize> = scr.lines().enumerate().filter(|(_, l)| l.contains("▔▔▔▔▔▔▔▔")).map(|(i, _)| i).collect();
    assert_eq!(bar_rows.len(), 1, "expected exactly 1 filter prompt box, found bars on rows {bar_rows:?}:\n{scr}");
    assert!(bar_rows[0] > 30, "filter prompt should sit near the bottom, got row {}", bar_rows[0]);
}

#[test]
fn ai_provider_switcher_and_privacy_guard() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.toml");
    std::fs::write(&cfg_path, "").unwrap();

    let mut r = Rig::new(140, 40);
    r.app.use_config_file(cfg_path.clone());
    r.app.act(Action::AiProvider);
    let scr = r.screen();
    assert!(
        scr.contains("AI Provider, Model & Effort")
            && scr.contains("No AI (Off)")
            && scr.contains("Claude Code")
            && scr.contains("OpenAI Codex")
            && scr.contains("Antigravity (agy)")
            && scr.contains("REASONING EFFORT"),
        "{scr}"
    );

    // Default starts on Ollama (index 1). Move down to Claude Code (index 2), pick opus (Right) & High effort (3), Enter to apply!
    r.key(KeyCode::Down, KeyModifiers::NONE);
    r.key(KeyCode::Right, KeyModifiers::NONE);
    r.typed("3");
    let s_claude = r.screen();
    assert!(s_claude.contains("Claude · Claude Code") && s_claude.contains("opus") && s_claude.contains("High"), "{s_claude}");
    r.key(KeyCode::Enter, KeyModifiers::NONE);

    assert_eq!(r.app.ai.client.provider(), crate::ai::Provider::ClaudeCli);
    assert_eq!(r.app.ai.client.effort(), crate::ai::Effort::High);
    assert_eq!(r.app.cfg.ai.provider, "claude");
    assert_eq!(r.app.cfg.ai.ask_model, "opus");
    assert_eq!(r.app.cfg.ai.effort, "high");
    let saved = std::fs::read_to_string(&cfg_path).unwrap();
    assert!(saved.contains("provider = \"claude\"") && saved.contains("ask_model = \"opus\"") && saved.contains("effort = \"high\""), "{saved}");

    // Status bar shows the connected Claude badge.
    r.app.ai.ask_ready = true;
    let s2 = r.screen();
    assert!(s2.contains("Claude"), "{s2}");

    // Hosted CLI provider triggers explicit session privacy confirmation before sending schemas.
    r.app.act(Action::Ask);
    let s3 = r.screen();
    assert!(s3.contains("Send schemas & prompt to Claude?"), "{s3}");
    r.key(KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(r.app.ai.confirmed_remote.as_deref(), Some("claude:http://localhost:11434"));
    assert_eq!(r.app.q().unwrap().bottom, BottomView::Ai);
    assert_eq!(r.app.focus, Focus::Results);
    r.key(KeyCode::Esc, KeyModifiers::NONE);

    // Switch to No AI (Off): move up twice from Claude (2 -> 1 -> 0) and apply.
    r.app.act(Action::AiProvider);
    r.key(KeyCode::Up, KeyModifiers::NONE);
    r.key(KeyCode::Up, KeyModifiers::NONE);
    let s_off = r.screen();
    assert!(s_off.contains("AI is completely disabled"), "{s_off}");
    r.key(KeyCode::Enter, KeyModifiers::NONE);
    assert!(!r.app.cfg.ai.enabled);
    assert!(std::fs::read_to_string(&cfg_path).unwrap().contains("enabled = false"));
    let s_bar = r.screen();
    assert!(s_bar.contains("No AI"), "status bar shows clickable No AI pill:\n{s_bar}");
}

#[test]
fn ai_dashboard_blueprint_preview_edit_and_open() {
    let dir = tempfile::tempdir().unwrap();
    let mut r = Rig::new(140, 40);
    r.app.cfg.dashboards_dir = dir.path().to_string_lossy().into_owned();
    r.app.ai.ask_ready = true;

    // Open from Mini-dashboards picker -> "✦ New dashboard with AI…"
    r.app.act(Action::Dashboards);
    let p0 = r.screen();
    assert!(p0.contains("New dashboard with AI"), "{p0}");
    r.key(KeyCode::Enter, KeyModifiers::NONE);
    assert!(matches!(r.app.overlay, Some(Overlay::AiDash(_))));
    let s_prompt = r.screen();
    assert!(s_prompt.contains("AI Mini-Dashboard Builder") && s_prompt.contains("Plan Blueprint"), "{s_prompt}");

    // Simulate Stage 1 completing with a 3-widget blueprint.
    let gen_id = 42;
    if let Some(Overlay::AiDash(st)) = &mut r.app.overlay {
        st.gen_id = gen_id;
        st.phase = super::ai_dash::AiDashPhase::Planning;
    }
    let bp = crate::ai::parse_blueprint(
        r#"{"name":"Orders Monitor","date_range":"14d","filters":[{"name":"status","ty":"STRING","options":["Complete","Shipped"]}],"widgets":[{"title":"Total Orders","kind":"tile","width":"half","goal":"Total order count"},{"title":"Daily Trend","kind":"line","width":"full","goal":"Orders per day by status"},{"title":"Recent Days","kind":"table","width":"full","goal":"Top 20 days"}]}"#,
    )
    .unwrap();
    r.app.update(Msg::AiDashBlueprint {
        id: gen_id,
        res: Ok(Box::new(super::ai_dash::BlueprintReady {
            blueprint: bp,
            team_ctx: String::new(),
            tables_notes: String::new(),
            value_notes: String::new(),
            values: vec![],
            tables: vec![TableRef::new("p", "shop", "orders")],
        })),
    });

    // Blueprint Preview renders name, date range, filters, and widget cards.
    let s_bp = r.screen();
    assert!(s_bp.contains("Orders Monitor") && s_bp.contains("Total Orders") && s_bp.contains("Daily Trend") && s_bp.contains("Generate SQL"), "{s_bp}");

    // Interactive edits in Blueprint Preview: toggle view, width, date range, and enable/disable.
    r.typed("vwd ");
    if let Some(Overlay::AiDash(st)) = &r.app.overlay {
        let bp = st.blueprint.as_ref().unwrap();
        assert_eq!(bp.widgets[0].kind, "line");
        assert_eq!(bp.widgets[0].width, "full");
        assert!(!bp.widgets[0].enabled);
        assert_ne!(bp.date_range, "14d");
    } else {
        panic!("expected AiDash overlay");
    }
    // Re-enable widget 0 and test revision input Esc back to Blueprint.
    r.typed(" r");
    assert!(matches!(&r.app.overlay, Some(Overlay::AiDash(st)) if st.phase == super::ai_dash::AiDashPhase::Revising));
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    assert!(matches!(&r.app.overlay, Some(Overlay::AiDash(st)) if st.phase == super::ai_dash::AiDashPhase::Blueprint));

    // Simulate Stage 2 finishing -> opens un-run draft dashboard with dry-run estimates & saved TOML!
    let def = crate::dashboard::DashboardDef {
        name: "Orders Monitor".into(),
        project: "p".into(),
        date_range: "14d".into(),
        filters: vec![],
        widgets: vec![crate::dashboard::WidgetDef {
            id: "w_1_total".into(),
            title: "Total Orders".into(),
            kind: crate::dashboard::WidgetKind::Tile,
            width: crate::dashboard::CardWidth::Half,
            sql: "SELECT COUNT(*) AS orders FROM `p.shop.orders`".into(),
            chart: None,
            ..Default::default()
        }],
    };
    let dry = DryRun { bytes: 8_388_608, precise: true, statement: "SELECT".into(), ..Default::default() };
    r.app.update(Msg::AiDashDone { id: gen_id, res: Ok((def, vec![Some(dry)])) });
    assert!(r.app.overlay.is_none());
    assert!(matches!(r.app.tab().kind, TabKind::Dashboard(_)));
    let s_dash = r.screen();
    assert!(s_dash.contains("ORDERS MONITOR") && s_dash.contains("8.0 MB") && s_dash.contains("Refresh"), "{s_dash}");
    assert!(dir.path().join("orders-monitor.toml").exists());
}

#[test]
fn paste_works_in_ai_dash_filter_and_widget_studio() {
    let dir = tempfile::tempdir().unwrap();
    let mut r = Rig::new(140, 40);
    r.app.cfg.dashboards_dir = dir.path().to_string_lossy().into_owned();
    r.app.ai.ask_ready = true;

    // 1. Paste into AI Mini-Dashboard Builder prompt box (preserves newlines in multi-line box).
    r.app.act(Action::AiDashboard);
    r.app.input(Event::Paste("Daily revenue by status\nfor last 14 days".into()));
    match &r.app.overlay {
        Some(Overlay::AiDash(st)) => assert_eq!(st.prompt.text, "Daily revenue by status\nfor last 14 days"),
        _ => panic!("expected AiDash prompt"),
    }

    // 2. Paste into AI Dashboard blueprint revision input.
    if let Some(Overlay::AiDash(st)) = &mut r.app.overlay {
        st.phase = super::ai_dash::AiDashPhase::Revising;
    }
    r.app.input(Event::Paste("add a conversion KPI tile".into()));
    match &r.app.overlay {
        Some(Overlay::AiDash(st)) => assert_eq!(st.revise.text, "add a conversion KPI tile"),
        _ => panic!("expected AiDash revising"),
    }
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    r.key(KeyCode::Esc, KeyModifiers::NONE);

    // 3. Paste into Widget Studio SQL editor.
    let p = dir.path().join("board.toml");
    crate::dashboard::save_at(
        &p,
        &crate::dashboard::DashboardDef {
            name: "Ops".into(),
            project: "p".into(),
            date_range: "14d".into(),
            filters: vec![],
            widgets: vec![],
        },
    )
    .unwrap();
    r.app.open_dashboard_path(p);
    r.typed("+");
    r.app.input(Event::Paste("SELECT 1 AS a\nFROM shop.orders".into()));
    match &r.app.overlay {
        Some(Overlay::WidgetStudio(s)) => assert_eq!(s.ed.text(), "SELECT 1 AS a\nFROM shop.orders"),
        _ => panic!("expected WidgetStudio"),
    }
    r.key(KeyCode::Esc, KeyModifiers::NONE);

    // 4. Paste into DashFilter AddNew param name field.
    r.app.open_dash_filter(super::dashboard::FilterMode::AddNew);
    r.app.input(Event::Paste("country_code".into()));
    match &r.app.overlay {
        Some(Overlay::DashFilter(df)) => assert_eq!(df.new_name.text, "country_code"),
        _ => panic!("expected DashFilter"),
    }
}

#[test]
fn failed_query_shows_clickable_copy_error_and_y_copies() {
    let mut r = Rig::new(140, 40);
    r.typed("select bad_col from shop.orders");
    r.dry(10, vec![]);
    r.key(KeyCode::F(5), KeyModifiers::NONE);
    let (tab, run) = (r.app.tab().id, r.app.q().unwrap().run_id);
    let err_msg = "Unrecognized name: bad_col at [1:8]";
    r.app.update(Msg::First { tab, run, job: JobId::default(), res: Err(anyhow::anyhow!(err_msg)) });
    let s = r.screen();
    assert!(s.contains(err_msg) && s.contains("Copy error"), "{s}");

    // Click the Copy error pill.
    let hit = r
        .app
        .pointer
        .hits
        .iter()
        .find(|(_, h)| matches!(h, Hit::CopyText(txt) if txt.contains("bad_col")))
        .expect("CopyText hit for query error")
        .1
        .clone();
    r.click(MouseButton::Left, &hit);
    assert!(r.app.toast.as_ref().unwrap().text.contains("Copied"), "{:?}", r.app.toast.as_ref().map(|t| &t.text));

    // Pressing `y` in the Results pane also copies the full error message.
    r.app.focus = Focus::Results;
    r.app.toast = None;
    r.typed("y");
    assert_eq!(r.app.toast.as_ref().map(|t| t.text.as_str()), Some("Copied error message"));
}

#[test]
fn dashboard_mouse_filters_studio_and_blueprint_work() {
    let dir = tempfile::tempdir().unwrap();
    let mut r = Rig::new(140, 40);
    r.app.cfg.dashboards_dir = dir.path().to_string_lossy().into_owned();
    let p = dir.path().join("sales.toml");
    crate::dashboard::save_at(
        &p,
        &crate::dashboard::DashboardDef {
            name: "Sales".into(),
            project: "p".into(),
            date_range: "14d".into(),
            filters: vec![crate::dashboard::DashFilter {
                name: "status".into(),
                ty: "STRING".into(),
                value: String::new(),
                options: vec!["Complete".into(), "Pending".into()],
                options_sql: String::new(),
            }],
            widgets: vec![crate::dashboard::WidgetDef {
                id: "w1".into(),
                title: "Revenue".into(),
                kind: crate::dashboard::WidgetKind::Tile,
                width: crate::dashboard::CardWidth::Half,
                sql: "SELECT 42 AS rev".into(),
                chart: None,
                ..Default::default()
            }],
        },
    )
    .unwrap();
    r.app.open_dashboard_path(p);

    // 1. Header has top spacing below the tab bar (row 1 is blank, SALES header is on row 2) and shows + Widget.
    let s = r.screen();
    let lines: Vec<&str> = s.lines().collect();
    assert!(lines[1].trim().is_empty(), "expected 1 blank row above dashboard header:\n{s}");
    assert!(lines[2].contains("SALES") && lines[2].contains("+ Widget"), "expected SALES header on row 2:\n{s}");

    // 2. Click Date pill -> click first preset row (1d) with mouse!
    r.click(MouseButton::Left, &Hit::DashDate);
    assert!(matches!(r.app.overlay, Some(Overlay::DashFilter(_))));
    let _ = r.screen();
    r.click(MouseButton::Left, &Hit::DashFilterRow(0));
    assert!(r.app.overlay.is_none(), "clicking date preset should apply & close");
    assert_eq!(r.app.active_dash().unwrap().def.date_range, "1d");

    // 3. Click @status pill -> click "Complete" (row 1) with mouse!
    let _ = r.screen();
    r.click(MouseButton::Left, &Hit::DashFilter(0));
    let s_param = r.screen();
    assert!(s_param.contains("Complete") && s_param.contains("Pending"), "{s_param}");
    r.click(MouseButton::Left, &Hit::DashFilterRow(1));
    assert!(r.app.overlay.is_none(), "clicking param dropdown choice should apply & close");
    assert_eq!(r.app.active_dash().unwrap().def.filters[0].value, "Complete");

    // 4. Click + Widget header button -> Widget Studio opens; click View row to cycle view by mouse!
    let _ = r.screen();
    r.click(MouseButton::Left, &Hit::Press(KeyCode::Char('+'), KeyModifiers::NONE));
    assert!(matches!(r.app.overlay, Some(Overlay::WidgetStudio(_))));
    let _ = r.screen();
    // Row 0 = Dashboard, Row 1 = Title, Row 2 = View (when adding a new widget).
    let before = match &r.app.overlay {
        Some(Overlay::WidgetStudio(st)) => (st.kind, st.bars),
        _ => panic!("expected studio"),
    };
    r.click(MouseButton::Left, &Hit::StudioRow(2));
    let after = match &r.app.overlay {
        Some(Overlay::WidgetStudio(st)) => (st.kind, st.bars),
        _ => panic!("expected studio"),
    };
    assert_ne!(before, after, "clicking View row in Widget Studio should cycle view");
    r.key(KeyCode::Esc, KeyModifiers::NONE);

    // 5. Blueprint Preview: clicking a widget card selects it and clicking checkbox/twice toggles enabled!
    r.app.ai.ask_ready = true;
    r.app.act(Action::AiDashboard);
    if let Some(Overlay::AiDash(st)) = &mut r.app.overlay {
        st.phase = super::ai_dash::AiDashPhase::Blueprint;
        st.blueprint = Some(
            crate::ai::parse_blueprint(
                r#"{"name":"Test","date_range":"14d","filters":[],"widgets":[{"title":"One","kind":"tile","width":"half","goal":"g1"},{"title":"Two","kind":"line","width":"full","goal":"g2"}]}"#,
            )
            .unwrap(),
        );
    }
    let _ = r.screen();
    r.click(MouseButton::Left, &Hit::AiDashWidget(1));
    if let Some(Overlay::AiDash(st)) = &r.app.overlay {
        assert_eq!(st.sel, 1);
    } else {
        panic!("expected AiDash");
    }
}

#[test]
fn error_pane_shows_column_suggestions_and_fix_with_ai() {
    let mut r = Rig::new(140, 40);
    r.app.ai.ask_ready = true;
    let tr = TableRef::new("p", "shop", "orders");
    r.app.cat.infos.insert(
        tr.clone(),
        Arc::new(TableInfo {
            r: tr,
            kind: "TABLE".into(),
            bytes: 100 << 20,
            fields: vec![
                Field::new("order_id", Ty::Int),
                Field::new("revenue", Ty::Float),
                Field::new("status", Ty::String),
            ],
            ..Default::default()
        }),
    );
    r.typed("SELECT revnue FROM `p.shop.orders`");
    r.dry(10, vec![]);
    r.key(KeyCode::F(5), KeyModifiers::NONE);
    let (tab, run) = (r.app.tab().id, r.app.q().unwrap().run_id);
    r.app.update(Msg::First {
        tab,
        run,
        job: JobId::default(),
        res: Err(anyhow::anyhow!("Unrecognized name: revnue at [1:8]")),
    });
    let s = r.screen();
    assert!(s.contains("Did you mean: revenue?"), "expected typo suggestion:\n{s}");
    assert!(s.contains("Fix with AI") && s.contains("Copy error"), "{s}");

    // Clicking Fix with AI starts AI repair right inside the switchable `✦ AI` bottom pane.
    r.click(MouseButton::Left, &Hit::Do(Action::Fix));
    assert!(r.app.ai.work.is_some());
    assert_eq!(r.app.q().unwrap().bottom, BottomView::Ai);
}

#[test]
fn editor_param_bar_partition_filter_and_mouse_toggle() {
    let mut r = Rig::new(140, 40);
    let tr = TableRef::new("p", "shop", "orders");
    r.app.cat.infos.insert(
        tr.clone(),
        Arc::new(TableInfo {
            r: tr.clone(),
            kind: "TABLE".into(),
            bytes: 10 << 30,
            partition: Some(("created_at".into(), "DAY".into())),
            fields: vec![
                Field::new("created_at", Ty::Timestamp),
                Field::new("status", Ty::String),
            ],
            ..Default::default()
        }),
    );

    // 1. Parameterized SQL immediately shows clickable @param bar.
    r.typed("SELECT * FROM `p.shop.orders` WHERE status = @status");
    let s = r.screen();
    assert!(s.contains("Params:") && s.contains("@status: unset"), "{s}");
    r.click(MouseButton::Left, &Hit::QueryParam("status".into()));
    assert!(matches!(r.app.overlay, Some(Overlay::Params { sel: 0, .. })));
    r.key(KeyCode::Esc, KeyModifiers::NONE);

    // 2. Dry run on partitioned table without partition filter shows 1-click Filter button.
    let mut dr = DryRun { bytes: 1 << 40, precise: true, statement: "SELECT".into(), tables: vec![tr], ..Default::default() };
    dr.fields = vec![Field::new("status", Ty::String)];
    let (tab, key) = (r.app.tab().id, r.app.q().unwrap().dry_key);
    r.app.update(Msg::Dry { tab, key, offset: 0, res: Ok(dr) });
    let s2 = r.screen();
    assert!(s2.contains("partitioned by created_at") && s2.contains("+ Filter created_at"), "{s2}");
    r.click(MouseButton::Left, &Hit::Do(Action::AddPartitionFilter));
    assert!(
        r.text().contains("created_at >= TIMESTAMP_SUB(CURRENT_TIMESTAMP(), INTERVAL 7 DAY)"),
        "{}",
        r.text()
    );

    // 3. Alt+M toggles mouse capture (App <-> Select text) with amber status pill.
    assert!(r.app.cfg.mouse);
    r.key(KeyCode::Char('m'), KeyModifiers::ALT);
    assert!(!r.app.cfg.mouse);
    let s3 = r.screen();
    assert!(s3.contains("Mouse: Select (Alt+M)"), "{s3}");
    r.key(KeyCode::Char('m'), KeyModifiers::ALT);
    assert!(r.app.cfg.mouse);
}

#[test]
fn dashboard_card_quick_actions_reorder_and_markdown_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let mut r = Rig::new(140, 40);
    r.app.cfg.dashboards_dir = dir.path().to_string_lossy().into_owned();
    let p = dir.path().join("sales.toml");
    let def = crate::dashboard::DashboardDef {
        name: "Sales".into(),
        project: "p".into(),
        date_range: "14d".into(),
        filters: vec![crate::dashboard::DashFilter {
            name: "status".into(),
            ty: "STRING".into(),
            value: "Complete".into(),
            options: vec![],
            options_sql: String::new(),
        }],
        widgets: vec![
            crate::dashboard::WidgetDef {
                id: "w1".into(),
                title: "Total Orders".into(),
                kind: crate::dashboard::WidgetKind::Tile,
                width: crate::dashboard::CardWidth::Half,
                sql: "SELECT 1420 AS orders".into(),
                chart: None,
                ..Default::default()
            },
            crate::dashboard::WidgetDef {
                id: "w2".into(),
                title: "Daily Revenue".into(),
                kind: crate::dashboard::WidgetKind::Table,
                width: crate::dashboard::CardWidth::Full,
                sql: "SELECT '2026-12-22' AS day, 142 AS orders".into(),
                chart: None,
                ..Default::default()
            },
        ],
    };
    crate::dashboard::save_at(&p, &def).unwrap();
    r.app.open_dashboard_path(p);

    // Populate cached frames so Markdown snapshot renders real numbers.
    let mut f1 = Frame::new(vec![Field::new("orders", Ty::Int)]);
    f1.cols[0].push_int(1420);
    f1.len = 1;
    let mut f2 = Frame::new(vec![Field::new("day", Ty::String), Field::new("orders", Ty::Int)]);
    f2.cols[0].push_str("2026-12-22");
    f2.cols[1].push_int(142);
    f2.len = 1;
    if let Some(d) = r.app.active_dash() {
        d.widgets[0].frame = Some(Arc::new(f1.clone()));
        d.widgets[1].frame = Some(Arc::new(f2.clone()));
    }

    let s = r.screen();
    assert!(s.contains("≡ MD"), "expected Markdown export button in dashboard header:\n{s}");
    assert!(
        r.app.pointer.hits.iter().any(|(_, h)| *h == Hit::DashCardAct(0, DashCardAct::MoveRight)),
        "expected MoveRight quick-action button on focused card 0"
    );

    // Click MoveRight quick-action -> swaps widget 0 & 1!
    r.click(MouseButton::Left, &Hit::DashCardAct(0, DashCardAct::MoveRight));
    assert_eq!(r.app.active_dash().unwrap().def.widgets[0].id, "w2");
    assert_eq!(r.app.active_dash().unwrap().sel, 1);

    // Press H -> moves it back!
    r.typed("H");
    assert_eq!(r.app.active_dash().unwrap().def.widgets[0].id, "w1");
    assert_eq!(r.app.active_dash().unwrap().sel, 0);

    // Press M -> copies Markdown snapshot!
    r.typed("M");
    assert!(r.app.toast.as_ref().unwrap().text.contains("Copied Markdown snapshot"));
    let md = crate::dashboard::snapshot_markdown(&def, &[Some((&f1, f1.len as u64)), Some((&f2, f2.len as u64))]);
    assert!(md.contains("# Sales") && md.contains("1,420") && md.contains("2026-12-22") && md.contains("@status: Complete"), "{md}");
}

#[test]
fn local_file_upload_dialog_table_lineage_page_and_dashboard_alert() {
    // 1. Opening a local CSV file and pressing W opens the BigQuery upload dialog.
    let dir = tempfile::tempdir().unwrap();
    let csv_path = dir.path().join("metrics.csv");
    std::fs::write(&csv_path, "day,orders\n2026-12-28,42\n").unwrap();
    let mut r = Rig::new(140, 40);
    r.app.open_file(&csv_path).unwrap();
    r.app.focus = Focus::Results;
    r.typed("W");
    let s_up = r.screen();
    assert!(s_up.contains("Upload local file to BigQuery table") && s_up.contains("free load"), "{s_up}");
    r.key(KeyCode::Esc, KeyModifiers::NONE);

    // 2. Table tab page 4 (Lineage) displays upstream tables, downstream views, and frequent queries.
    let tr = TableRef::new("p", "shop", "orders");
    r.app.cat.infos.insert(
        tr.clone(),
        Arc::new(TableInfo {
            r: tr.clone(),
            kind: "TABLE".into(),
            fields: vec![Field::new("id", Ty::Int)],
            ..Default::default()
        }),
    );
    r.app.open_table(tr.clone(), TablePage::Schema);
    r.typed("4");
    r.app.update(Msg::TableLineage(
        tr,
        Ok(crate::bq::client::TableLineage {
            table: "p.shop.orders".into(),
            kind: "TABLE".into(),
            upstream_tables: vec!["p.raw.events".into()],
            downstream_views: vec![crate::bq::client::LineageView {
                table: "p.shop.v_daily_orders".into(),
                snippet: "SELECT * FROM shop.orders".into(),
            }],
            frequent_queries: vec![crate::bq::client::LineageQuery {
                runs: 12,
                bytes_billed: 50 << 20,
                sample_sql: "SELECT status, COUNT(*) FROM shop.orders GROUP BY 1".into(),
                users: vec!["alice@ex.com".into()],
            }],
        }),
    ));
    let s_lin = r.screen();
    assert!(
        s_lin.contains("4 Lineage")
            && s_lin.contains("p.raw.events")
            && s_lin.contains("p.shop.v_daily_orders")
            && s_lin.contains("12×"),
        "{s_lin}"
    );

    // 3. Dashboard KPI alert (`warn_below`) highlights card with `! ... < warn_below ...`.
    let board_path = dir.path().join("alerts.toml");
    let def = crate::dashboard::DashboardDef {
        name: "Alerts".into(),
        project: "p".into(),
        date_range: "7d".into(),
        filters: vec![],
        widgets: vec![crate::dashboard::WidgetDef {
            id: "w1".into(),
            title: "Daily Orders".into(),
            kind: crate::dashboard::WidgetKind::Tile,
            width: crate::dashboard::CardWidth::Half,
            sql: "SELECT 42 AS orders".into(),
            chart: None,
            warn_below: Some(100.0),
            warn_above: None,
        }],
    };
    crate::dashboard::save_at(&board_path, &def).unwrap();
    r.app.open_dashboard_path(board_path);
    let mut f = Frame::new(vec![Field::new("orders", Ty::Int)]);
    f.cols[0].push_int(42);
    f.len = 1;
    r.app.active_dash().unwrap().widgets[0].frame = Some(Arc::new(f));
    let s_al = r.screen();
    assert!(s_al.contains("warn_below 100"), "expected alert badge on KPI card:\n{s_al}");
}

#[test]
fn ai_setup_truthful_auth_login_and_live_verification() {
    use crate::ai::{DetectedProvider, Provider, ProviderStatus};
    use crate::app::ai_dash::AiTestState;

    let dump_dir = std::env::var("BQX_DUMP_AUTH_SHOTS").ok().map(std::path::PathBuf::from);
    let dump_buf = |r: &mut Rig, name: &str| {
        let Some(dir) = &dump_dir else { return };
        let _ = std::fs::create_dir_all(dir);
        let _ = r.screen();
        let buf = r.term.backend().buffer();
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                let c = &buf[(x, y)];
                let rgb = |col: ratatui::style::Color| match col {
                    ratatui::style::Color::Rgb(r, g, b) => format!("{r},{g},{b}"),
                    _ => "0,0,0".into(),
                };
                let bold = c.modifier.contains(ratatui::style::Modifier::BOLD) as u8;
                let ital = c.modifier.contains(ratatui::style::Modifier::ITALIC) as u8;
                out.push_str(&format!("{}\t{}\t{}\t{}\t{}\n", rgb(c.fg), rgb(c.bg), bold, ital, c.symbol().replace('\n', " ")));
            }
            out.push_str("---ROW---\n");
        }
        let _ = std::fs::write(dir.join(format!("{name}.cells")), out);
    };

    let mut r = Rig::new(124, 34).in_colour();
    r.app.cfg.ai.enabled = true;
    r.app.cfg.ai.provider = "antigravity".into();
    r.app.ai.client = crate::ai::Ai::configured(&r.app.cfg.ai.url, "antigravity", "", "medium");

    let detected = vec![
        DetectedProvider {
            provider: Provider::Ollama,
            status: ProviderStatus::Ready,
            detail: "local · 3 models".into(),
            models: vec!["qwen2.5-coder:7b".into()],
        },
        DetectedProvider {
            provider: Provider::ClaudeCli,
            status: ProviderStatus::Ready,
            detail: "claude CLI signed in · pro".into(),
            models: Provider::ClaudeCli.curated_models().iter().map(|s| (*s).into()).collect(),
        },
        DetectedProvider {
            provider: Provider::CodexCli,
            status: ProviderStatus::Ready,
            detail: "codex CLI signed in · ChatGPT ready".into(),
            models: Provider::CodexCli.curated_models().iter().map(|s| (*s).into()).collect(),
        },
        DetectedProvider {
            provider: Provider::Antigravity,
            status: ProviderStatus::NeedsLogin,
            detail: "Not signed in yet · run `agy login`".into(),
            models: Provider::Antigravity.curated_models().iter().map(|s| (*s).into()).collect(),
        },
        DetectedProvider {
            provider: Provider::Anthropic,
            status: ProviderStatus::Unavailable,
            detail: "set ANTHROPIC_API_KEY".into(),
            models: Provider::Anthropic.curated_models().iter().map(|s| (*s).into()).collect(),
        },
        DetectedProvider {
            provider: Provider::OpenAi,
            status: ProviderStatus::Unavailable,
            detail: "set OPENAI_API_KEY or ai.url".into(),
            models: Provider::OpenAi.curated_models().iter().map(|s| (*s).into()).collect(),
        },
    ];
    r.app.ai.detected = detected;

    // 1. Calling `need_ai` while active CLI provider is `NeedsLogin` immediately opens AI Setup with a sign-in toast.
    assert!(!r.app.need_ai(Action::Ask));
    assert!(matches!(r.app.overlay, Some(overlay::Overlay::AiSetup(_))));
    assert!(
        r.app.toast.as_ref().is_some_and(|t| t.text.contains("not signed in") && t.text.contains("agy login")),
        "expected sign-in toast, got {:?}",
        r.app.toast.as_ref().map(|t| &t.text)
    );

    // 2. Render Antigravity (`NeedsLogin`): must show `! login`, `! Sign in`, `Sign in (agy login)`, and `Enter · Sign in` (never fake `✓ Ready`).
    let s_agy = r.screen();
    assert!(s_agy.contains("! login"), "expected `! login` badge on left rail:\n{s_agy}");
    assert!(s_agy.contains("! Sign in"), "expected `! Sign in` badge on right pane:\n{s_agy}");
    assert!(s_agy.contains("Sign in (agy login)"), "expected clickable Sign in button:\n{s_agy}");
    assert!(s_agy.contains("Enter · Sign in"), "expected top-right CTA to say Enter · Sign in:\n{s_agy}");
    assert!(!s_agy.contains("✓ Ready"), "must NOT show ✓ Ready for NeedsLogin provider:\n{s_agy}");
    assert!(
        r.app.pointer.hits.iter().any(|(_, h)| *h == Hit::AiSetupSignIn),
        "expected clickable Hit::AiSetupSignIn"
    );
    dump_buf(&mut r, "01_agy_needs_login");

    // 3. Switch to Claude Code (`Ready`): shows `✓ Ready`, `Test connection`, `Re-auth`, and `Enter · Apply & Verify`.
    r.click(MouseButton::Left, &Hit::AiSetupProvider(2));
    let s_claude = r.screen();
    assert!(s_claude.contains("✓ Ready"), "expected ✓ Ready for signed-in Claude:\n{s_claude}");
    assert!(s_claude.contains("Test connection"), "expected Test connection button:\n{s_claude}");
    assert!(s_claude.contains("Enter · Apply & Verify"), "expected Apply & Verify CTA:\n{s_claude}");
    assert!(
        r.app.pointer.hits.iter().any(|(_, h)| *h == Hit::AiSetupTest),
        "expected clickable Hit::AiSetupTest"
    );

    // 4. Simulate live verification completing inside AI Setup -> renders green verified banner.
    if let Some(overlay::Overlay::AiSetup(st)) = &mut r.app.overlay {
        st.test_state = AiTestState::Running(777, std::time::Instant::now());
    }
    r.app.update(Msg::AiTestDone {
        id: 777,
        provider: Provider::ClaudeCli,
        model: "sonnet".into(),
        res: Ok(840),
    });
    let s_ok = r.screen();
    assert!(s_ok.contains("Verified Claude (sonnet) in 0.8s"), "expected verified banner:\n{s_ok}");
    dump_buf(&mut r, "02_claude_verified");

    // 5. Simulate background verification completing after dialog closed -> sets ask_ready & toasts.
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    r.app.ai.ask_ready = false;
    r.app.update(Msg::AiTestDone {
        id: 888,
        provider: Provider::ClaudeCli,
        model: "sonnet".into(),
        res: Ok(620),
    });
    assert!(r.app.ai.ask_ready);
    assert!(r.app.toast.as_ref().is_some_and(|t| t.text.contains("verified in 0.6s")));
}

#[test]
fn cte_step_copy_as_facets_and_json_cell_extractor() {
    let dump_dir = std::env::var("BQX_DUMP_P1_SHOTS").ok().map(std::path::PathBuf::from);
    let dump_buf = |r: &mut Rig, name: &str| {
        let Some(dir) = &dump_dir else { return };
        let _ = std::fs::create_dir_all(dir);
        let _ = r.screen();
        let buf = r.term.backend().buffer();
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                let c = &buf[(x, y)];
                let rgb = |col: ratatui::style::Color| match col {
                    ratatui::style::Color::Rgb(r, g, b) => format!("{r},{g},{b}"),
                    _ => "0,0,0".into(),
                };
                let bold = c.modifier.contains(ratatui::style::Modifier::BOLD) as u8;
                let ital = c.modifier.contains(ratatui::style::Modifier::ITALIC) as u8;
                out.push_str(&format!("{}\t{}\t{}\t{}\t{}\n", rgb(c.fg), rgb(c.bg), bold, ital, c.symbol().replace('\n', " ")));
            }
            out.push_str("---ROW---\n");
        }
        let _ = std::fs::write(dir.join(format!("{name}.cells")), out);
    };

    let mut r = Rig::new(132, 34).in_colour();

    // 1. CTE Step-Through ("Run Up To Cursor"): editor shows clickable `↳ CTE: cleaned` pill and runs preview without mutating SQL.
    let sql = "WITH\n  raw AS (SELECT 1 AS id, 'UK' AS country),\n  cleaned AS (SELECT id, country FROM raw WHERE id > 0)\nSELECT * FROM cleaned";
    r.typed(sql);
    let before_sql = r.app.q().unwrap().ed.text().to_string();
    if let Some(q) = r.app.q() {
        q.ed.cur = before_sql.find("WHERE id > 0").unwrap();
    }
    let s_cte = r.screen();
    assert!(s_cte.contains("CTE: cleaned"), "expected CTE preview pill in editor header:\n{s_cte}");
    assert!(
        r.app.pointer.hits.iter().any(|(_, h)| *h == Hit::Do(Action::RunCte)),
        "expected clickable Hit::Do(Action::RunCte)"
    );
    dump_buf(&mut r, "01_cte_pill");

    // Trigger RunCte -> synthesizes preview SQL in `cte_override`, keeps editor text 100% untouched.
    r.app.act(Action::RunCte);
    {
        let q = r.app.q().unwrap();
        assert_eq!(q.ed.text(), before_sql, "RunCte must never mutate the editor SQL");
        let (name, preview) = q.cte_override.as_ref().expect("cte_override should be set");
        assert_eq!(name, "cleaned");
        assert!(preview.contains("SELECT * FROM cleaned\nLIMIT 1000"), "{preview}");
        assert!(q.run_after_dry);
    }
    // Simulate $0 dry-run answering -> launches CTE preview and sets `cte_label`.
    r.dry(1024, vec![]);
    assert_eq!(r.app.q().unwrap().cte_label.as_deref(), Some("cleaned"));
    assert!(r.app.q().unwrap().cte_override.is_none());

    // Deliver result rows including a JSON payload column and multiple countries for Facets + Copy-As + Cell Inspector.
    let mut f = Frame::new(vec![
        Field::new("country", Ty::String),
        Field::new("orders", Ty::Int),
        Field::new("payload", Ty::Json),
    ]);
    let rows_data = [
        ("UK", 420, r#"{"user":{"geo":{"country":"UK","city":"London"}},"items":[{"sku":"PRO-1","qty":2}]}"#),
        ("UK", 180, r#"{"user":{"geo":{"country":"UK","city":"Bristol"}},"items":[{"sku":"PRO-2","qty":1}]}"#),
        ("DE", 310, r#"{"user":{"geo":{"country":"DE","city":"Berlin"}},"items":[{"sku":"STD-1","qty":3}]}"#),
        ("FR", 215, r#"{"user":{"geo":{"country":"FR","city":"Paris"}},"items":[{"sku":"PRO-1","qty":1}]}"#),
        ("US", 950, r#"{"user":{"geo":{"country":"US","city":"NYC"}},"items":[{"sku":"ENT-9","qty":5}]}"#),
    ];
    for (country, orders, payload) in rows_data {
        f.cols[0].push_str(country);
        f.cols[1].push_int(orders);
        f.cols[2].push_str(payload);
        f.len += 1;
    }
    let (tab, run) = (r.app.tab().id, r.app.q().unwrap().run_id);
    r.app.update(Msg::First { tab, run, job: JobId::default(), res: Ok(FirstPage { frame: f, total: 5, affected: None }) });
    let s_res = r.screen();
    assert!(s_res.contains("RESULTS · CTE: cleaned"), "expected CTE heading on results:\n{s_res}");
    assert!(s_res.contains("Filter f") && s_res.contains("⋯ More"), "expected T1 unified Results actions:\n{s_res}");

    // 2. Copy Results As… menu (`Y`): shows Markdown, SQL IN, UNNEST CTE, CSV, JSON, TSV and copies cleanly.
    r.app.focus = Focus::Results;
    r.typed("Y");
    let s_copy = r.screen();
    assert!(s_copy.contains("Copy results as") && s_copy.contains("Markdown table") && s_copy.contains("SQL UNNEST CTE"), "{s_copy}");
    dump_buf(&mut r, "02_copy_as");
    r.typed("u"); // 1-key shortcut for SQL UNNEST CTE
    assert!(r.app.overlay.is_none());
    assert!(r.app.toast.as_ref().is_some_and(|t| t.text.contains("as SQL UNNEST CTE")));

    // 3. Checkbox Facet Filter (`I`): shows distinct counts, toggles UK & DE, applies undoable `Op::OneOf` filter!
    r.typed("I");
    let s_facet = r.screen();
    assert!(s_facet.contains("Filter values · country") && s_facet.contains("UK") && s_facet.contains("DE"), "{s_facet}");
    // Check top 2 items (UK has 2 rows so it's first, then US/FR/DE) — filter for "UK" and toggle, then clear and check "DE".
    r.click(MouseButton::Left, &Hit::FacetItem(0)); // UK
    r.click(MouseButton::Left, &Hit::FacetItem(1)); // DE (sorted by count desc then alpha: UK(2), DE(1), FR(1), US(1))
    let s_facet2 = r.screen();
    assert!(s_facet2.contains("2 selected") && s_facet2.contains("Apply 2 selected"), "{s_facet2}");
    dump_buf(&mut r, "03_facet_filter");
    r.key(KeyCode::Enter, KeyModifiers::NONE);
    assert!(r.app.overlay.is_none());
    let g = r.app.grid().unwrap().top();
    assert_eq!(g.rows.len(), 3, "expected 2 UK rows + 1 DE row");
    assert!(g.filters[0].label(&g.frame).contains("country in (UK, DE)"));
    // Undoable with `u`!
    r.typed("u");
    assert_eq!(r.app.grid().unwrap().top().rows.len(), 5);

    // 4. Interactive JSON / STRUCT Path Extractor in Cell Inspector (`Enter` on `payload` column):
    r.typed("ll"); // move cursor to `payload` column
    r.key(KeyCode::Enter, KeyModifiers::NONE);
    let s_cell = r.screen();
    assert!(s_cell.contains("payload  ·  JSON") && s_cell.contains("Copy SQL") && s_cell.contains("JSON_"), "{s_cell}");
    // Jump to `country` path (`$.user.geo.country`, last entry alphabetically)
    r.typed("G");
    let s_cell2 = r.screen();
    assert!(s_cell2.contains("JSON_VALUE(payload, '$.user.geo.country')"), "expected live SQL path bar:\n{s_cell2}");
    dump_buf(&mut r, "04_json_cell_extractor");
    r.typed("c");
    assert!(r.app.toast.as_ref().is_some_and(|t| t.text.contains("JSON_VALUE(payload, '$.user.geo.country')")));
    // Live `/` search inside the cell filters paths cleanly
    r.typed("/sku");
    r.key(KeyCode::Enter, KeyModifiers::NONE);
    if let Some(Overlay::Cell(cv)) = &r.app.overlay {
        assert_eq!(cv.view.len(), 1);
        assert_eq!(cv.selected().unwrap().raw_value, "PRO-1");
    } else {
        panic!("expected Cell overlay to remain open");
    }
}

#[test]
fn multiline_ai_prompts_expand_and_named_workspaces_swap_tabs_and_dashboards() {
    let dump_dir = std::env::var("BQX_DUMP_WS_SHOTS").ok().map(std::path::PathBuf::from);
    let dump_buf = |r: &mut Rig, name: &str| {
        let Some(dir) = &dump_dir else { return };
        let _ = std::fs::create_dir_all(dir);
        let _ = r.screen();
        let buf = r.term.backend().buffer();
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                let c = &buf[(x, y)];
                let rgb = |col: ratatui::style::Color| match col {
                    ratatui::style::Color::Rgb(r, g, b) => format!("{r},{g},{b}"),
                    _ => "0,0,0".into(),
                };
                let bold = c.modifier.contains(ratatui::style::Modifier::BOLD) as u8;
                let ital = c.modifier.contains(ratatui::style::Modifier::ITALIC) as u8;
                out.push_str(&format!("{}\t{}\t{}\t{}\t{}\n", rgb(c.fg), rgb(c.bg), bold, ital, c.symbol().replace('\n', " ")));
            }
            out.push_str("---ROW---\n");
        }
        let _ = std::fs::write(dir.join(format!("{name}.cells")), out);
    };

    let dir = tempfile::tempdir().unwrap();
    let mut r = Rig::new(132, 34).in_colour();
    r.app.ai.ask_ready = true;
    r.app.project = "prod-analytics".into();
    if let Some(q) = r.app.q() {
        q.project = "prod-analytics".into();
    }

    // 1. Single-workspace default keeps top bar 100% uncluttered (no `◈ default` pill).
    let s0 = r.screen();
    assert!(!s0.contains("◈ default"), "single workspace must not clutter top bar:\n{s0}");

    // 2. Ask AI bottom pane prompt expands smoothly on long text + Shift+Enter / multi-line paste.
    r.app.act(Action::Ask);
    let long_ask = "Compare daily orders, net revenue, and cancellation rate by country over the last 30 days.\nExclude test accounts and include a 7-day rolling average column.\nOrder by revenue descending and filter out days with fewer than 10 orders.";
    r.app.input(Event::Paste(long_ask.into()));
    let s_ask = r.screen();
    assert!(s_ask.contains("Shift+Enter newline") && s_ask.contains("7-day rolling average"), "{s_ask}");
    dump_buf(&mut r, "01_ai_ask_expanded");
    r.key(KeyCode::Esc, KeyModifiers::NONE);

    // 3. AI Mini-Dashboard Builder prompt expands cleanly for multi-line specs too.
    r.app.act(Action::AiDashboard);
    let long_dash = "Build a Q4 executive monitoring board:\n1. KPI tile for total net revenue & completed orders\n2. Daily revenue trend split by country (UK, DE, FR, US)\n3. Breakdown table of top 10 SKUs by margin with cancellation rate";
    r.app.input(Event::Paste(long_dash.into()));
    let s_dash = r.screen();
    assert!(s_dash.contains("4 lines") && s_dash.contains("top 10 SKUs by margin") && s_dash.contains("Shift+Enter newline"), "{s_dash}");
    dump_buf(&mut r, "02_ai_dash_expanded");
    r.key(KeyCode::Esc, KeyModifiers::NONE);

    // 4. Named Workspaces (`Space t w`): populate `default` with 2 queries + 1 open dashboard.
    r.typed("SELECT 'from_default_tab1' AS src");
    r.app.new_query("SELECT 'from_default_tab2' AS src", Some("orders-check".into()));
    let board_path = dir.path().join("q4.toml");
    let def = crate::dashboard::DashboardDef {
        name: "Q4 Board".into(),
        project: "prod-analytics".into(),
        date_range: "14d".into(),
        filters: vec![],
        widgets: vec![],
    };
    crate::dashboard::save_at(&board_path, &def).unwrap();
    r.app.open_dashboard_path(board_path.clone());
    assert_eq!(r.app.tabs.len(), 3);

    // Create & switch to `checkout-bug` workspace -> fresh tab strip without losing `default`!
    r.app.create_workspace("checkout-bug");
    assert_eq!(r.app.workspace, "checkout-bug");
    assert_eq!(r.app.tabs.len(), 1);
    r.app.project = "stg-checkout".into();
    if let Some(q) = r.app.q() {
        q.project = "stg-checkout".into();
    }
    r.typed("SELECT * FROM checkout_errors WHERE status = 500");
    r.app.save_tabs();

    // Top bar now shows the clean clickable `◈ checkout-bug ▾` pill beside `◆ stg-checkout`!
    let s_ws_bar = r.screen();
    assert!(s_ws_bar.contains("◈ checkout-bug ▾") && s_ws_bar.contains("stg-checkout"), "{s_ws_bar}");
    assert!(!s_ws_bar.contains("Q4 Board"), "other workspace tabs must stay isolated:\n{s_ws_bar}");
    dump_buf(&mut r, "04_workspace_active_topbar");

    // Open `Space t w` picker -> shows both workspaces with live tab/board counts & projects!
    r.app.act(Action::Workspaces);
    let s_ws_pick = r.screen();
    assert!(s_ws_pick.contains("Workspaces (tab groups)") && s_ws_pick.contains("checkout-bug") && s_ws_pick.contains("default") && s_ws_pick.contains("1 board"), "{s_ws_pick}");
    dump_buf(&mut r, "03_workspaces_switcher");
    r.key(KeyCode::Esc, KeyModifiers::NONE);

    // Switch back to `default` -> restores all 2 query tabs, the open Q4 Board dashboard, AND `prod-analytics`!
    r.app.switch_workspace("default");
    assert_eq!(r.app.workspace, "default");
    assert_eq!(r.app.project, "prod-analytics");
    assert_eq!(r.app.tabs.len(), 3);
    assert!(matches!(r.app.tabs[2].kind, TabKind::Dashboard(_)));

    // Rename & delete `checkout-bug` cleanly.
    r.app.rename_workspace("checkout-bug", "checkout-fix");
    let names: Vec<String> = r.app.store.list_workspaces().unwrap().into_iter().map(|w| w.name).collect();
    assert!(names.contains(&"checkout-fix".into()));
    r.app.delete_workspace("checkout-fix");
    assert_eq!(r.app.workspace_count, 1);
}

#[test]
fn large_sql_paste_collapses_to_chip_and_hover_shows_formatted_sql() {
    let dump_dir = std::env::var("BQX_DUMP_CHIP_SHOTS").ok().map(std::path::PathBuf::from);
    let dump_buf = |r: &mut Rig, name: &str| {
        let Some(dir) = &dump_dir else { return };
        let _ = std::fs::create_dir_all(dir);
        let _ = r.screen();
        let buf = r.term.backend().buffer();
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                let c = &buf[(x, y)];
                let rgb = |col: ratatui::style::Color| match col {
                    ratatui::style::Color::Rgb(r, g, b) => format!("{r},{g},{b}"),
                    _ => "0,0,0".into(),
                };
                let bold = c.modifier.contains(ratatui::style::Modifier::BOLD) as u8;
                let ital = c.modifier.contains(ratatui::style::Modifier::ITALIC) as u8;
                out.push_str(&format!("{}\t{}\t{}\t{}\t{}\n", rgb(c.fg), rgb(c.bg), bold, ital, c.symbol().replace('\n', " ")));
            }
            out.push_str("---ROW---\n");
        }
        let _ = std::fs::write(dir.join(format!("{name}.cells")), out);
    };

    let mut r = Rig::new(132, 34).in_colour();
    r.app.ai.ask_ready = true;
    r.app.act(Action::Ask);
    r.typed("Optimize ");

    let big_sql = "select date(created_at) as day, status, count(*) as orders, sum(net_amount_usd) as revenue from `acme.analytics.orders` where created_at >= timestamp_sub(current_timestamp(), interval 30 day) and status != 'Cancelled' group by 1, 2 order by 1 desc";
    r.app.input(Event::Paste(big_sql.into()));
    r.typed(" and add a 7-day rolling revenue column");

    // 1. Prompt displays compact `[[ query1 ]]` chip instead of dumping the full SQL.
    let s1 = r.screen();
    assert!(s1.contains("Optimize [[ query1 ]] and add a 7-day rolling revenue column"), "{s1}");
    assert!(s1.contains("hover [[ … ]] to preview"), "{s1}");
    assert!(!s1.contains("acme.analytics.orders"), "raw SQL must stay collapsed in the prompt:\n{s1}");
    dump_buf(&mut r, "01_sql_chip_compact");

    // Verify `expanded()` restores the full SQL for the AI provider.
    let exp = r.app.q().unwrap().ai_thread.input.expanded();
    assert!(exp.contains("```sql\nselect date(created_at)"), "{exp}");
    assert!(exp.contains("and add a 7-day rolling revenue column"), "{exp}");

    // 2. Hovering over the `[[ query1 ]]` chip pops up the formatted SQL preview card!
    let chip_rect = r
        .app
        .pointer
        .hits
        .iter()
        .find_map(|(rect, h)| (*h == Hit::PasteChip(0)).then_some(*rect))
        .expect("expected Hit::PasteChip(0)");
    r.app.input(Event::Mouse(MouseEvent {
        kind: MouseEventKind::Moved,
        column: chip_rect.x + 2,
        row: chip_rect.y,
        modifiers: KeyModifiers::NONE,
    }));
    let s2 = r.screen();
    assert!(s2.contains("[[ query1 ]]  ·  Formatted SQL"), "expected formatted SQL hover card:\n{s2}");
    assert!(s2.contains("acme.analytics.orders") && s2.contains("GROUP BY") || s2.contains("group by"), "{s2}");
    dump_buf(&mut r, "02_sql_chip_hover_preview");

    // 3. Atomic Backspace removes `[[ query1 ]]` in a single keypress, and non-SQL large paste becomes `[[ paste1 ]]`.
    let mut inp = overlay::Input::default();
    inp.paste_multiline(big_sql);
    assert_eq!(inp.text, "[[ query1 ]]");
    inp.key(KeyEvent::from(KeyCode::Backspace));
    assert!(inp.text.is_empty(), "expected atomic backspace, got {:?}", inp.text);

    let big_notes = "line 1\nline 2\nline 3\nline 4\nline 5\nline 6\nline 7";
    inp.paste_multiline(big_notes);
    assert_eq!(inp.text, "[[ paste1 ]]");
    assert_eq!(inp.expanded(), big_notes);
}

#[test]
fn vim_modes_render_distinct_colors_for_normal_insert_visual() {
    use crate::editor::vim::Mode;

    // 1. Every theme must assign three distinct colours to Normal, Insert, and Visual.
    for name in crate::ui::theme::NAMES {
        let th = crate::ui::theme::Theme::full(name);
        let cn = th.vim_mode(Mode::Normal);
        let ci = th.vim_mode(Mode::Insert);
        let cv = th.vim_mode(Mode::Visual);
        assert_ne!(cn, ci, "theme {name}: NORMAL and INSERT colours must differ");
        assert_ne!(ci, cv, "theme {name}: INSERT and VISUAL colours must differ");
        assert_ne!(cn, cv, "theme {name}: NORMAL and VISUAL colours must differ");
        assert_eq!(cv, th.vim_mode(Mode::VisualLine));
        assert_eq!(cv, th.vim_mode(Mode::VisualBlock));
    }

    let dump_dir = std::env::var("BQX_DUMP_VIM_SHOTS").ok().map(std::path::PathBuf::from);
    let dump_buf = |r: &mut Rig, name: &str| {
        let Some(dir) = &dump_dir else { return };
        let _ = std::fs::create_dir_all(dir);
        let _ = r.screen();
        let buf = r.term.backend().buffer();
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                let c = &buf[(x, y)];
                let rgb = |col: ratatui::style::Color| match col {
                    ratatui::style::Color::Rgb(r, g, b) => format!("{r},{g},{b}"),
                    _ => "0,0,0".into(),
                };
                let bold = c.modifier.contains(ratatui::style::Modifier::BOLD) as u8;
                let ital = c.modifier.contains(ratatui::style::Modifier::ITALIC) as u8;
                out.push_str(&format!("{}\t{}\t{}\t{}\t{}\n", rgb(c.fg), rgb(c.bg), bold, ital, c.symbol().replace('\n', " ")));
            }
            out.push_str("---ROW---\n");
        }
        let _ = std::fs::write(dir.join(format!("{name}.cells")), out);
    };

    let mut r = Rig::new(112, 24).in_colour();
    r.app.cfg.vim = true;
    r.app.project = "analytics-prod".into();
    if let Some(q) = r.app.q() {
        q.project = "analytics-prod".into();
        q.ed.vim.on = true;
        q.ed.vim.mode = Mode::Normal;
        let sql = "SELECT\n  DATE(created_at) AS day,\n  country,\n  COUNT(*) AS orders,\n  SUM(revenue_usd) AS revenue\nFROM `analytics-prod.core.orders`\nWHERE created_at >= TIMESTAMP_SUB(CURRENT_TIMESTAMP(), INTERVAL 14 DAY)\nGROUP BY 1, 2\nORDER BY 1 DESC";
        q.ed.replace(0..0, sql);
        q.ed.cur = sql.find("country").unwrap();
    }

    let th = r.app.theme;
    let status_badge_bg = |r: &mut Rig| {
        let _ = r.screen();
        let buf = r.term.backend().buffer();
        buf[(2, buf.area.height - 1)].bg
    };
    let header_bar_fg = |r: &mut Rig| {
        let _ = r.screen();
        let buf = r.term.backend().buffer();
        // Editor pane sits directly beneath the 1-row top bar (`y = 1`).
        buf[(0, 1)].fg
    };

    // Normal mode (accent / blue)
    let sn = r.screen();
    assert!(sn.contains(" NORMAL ") && sn.contains(" 3:3 "), "{sn}");
    assert_eq!(status_badge_bg(&mut r), th.vim_mode(Mode::Normal));
    assert_eq!(header_bar_fg(&mut r), th.vim_mode(Mode::Normal));
    dump_buf(&mut r, "01_vim_normal");

    // Switch to Insert mode (`i`) -> green
    r.typed("i");
    let si = r.screen();
    assert!(si.contains(" INSERT ") && si.contains(" 3:3 "), "{si}");
    assert_eq!(status_badge_bg(&mut r), th.vim_mode(Mode::Insert));
    assert_eq!(header_bar_fg(&mut r), th.vim_mode(Mode::Insert));
    dump_buf(&mut r, "02_vim_insert");

    // Back to Normal (`Esc`), then Visual Line (`V`) and extend 2 lines (`jj`) -> amber/gold
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    r.typed("Vjj");
    let sv = r.screen();
    assert!(sv.contains(" V-LINE ") && sv.contains(" 62 sel "), "{sv}");
    assert_eq!(status_badge_bg(&mut r), th.vim_mode(Mode::VisualLine));
    assert_eq!(header_bar_fg(&mut r), th.vim_mode(Mode::VisualLine));
    dump_buf(&mut r, "03_vim_visual");
}

#[test]
fn ui_polish_context_badges_formula_bar_overflow_dry_err_jump_and_splitter_hover() {
    let dump_dir = std::env::var("BQX_DUMP_POLISH_SHOTS").ok().map(std::path::PathBuf::from);
    let dump_buf = |r: &mut Rig, name: &str| {
        let Some(dir) = &dump_dir else { return };
        let _ = std::fs::create_dir_all(dir);
        let _ = r.screen();
        let buf = r.term.backend().buffer();
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                let c = &buf[(x, y)];
                let rgb = |col: ratatui::style::Color| match col {
                    ratatui::style::Color::Rgb(r, g, b) => format!("{r},{g},{b}"),
                    _ => "0,0,0".into(),
                };
                let bold = c.modifier.contains(ratatui::style::Modifier::BOLD) as u8;
                let ital = c.modifier.contains(ratatui::style::Modifier::ITALIC) as u8;
                out.push_str(&format!("{}\t{}\t{}\t{}\t{}\n", rgb(c.fg), rgb(c.bg), bold, ital, c.symbol().replace('\n', " ")));
            }
            out.push_str("---ROW---\n");
        }
        let _ = std::fs::write(dir.join(format!("{name}.cells")), out);
    };

    // 1. Wide table with a nested JSON cell triggers RESULTS status badge, formula bar, and `+N ›` overflow!
    let mut f = Frame::new(vec![
        Field::new("id", Ty::Int),
        Field::new("payload", Ty::Json),
        Field::new("country", Ty::String),
        Field::new("region", Ty::String),
        Field::new("channel", Ty::String),
        Field::new("device", Ty::String),
        Field::new("revenue_usd", Ty::Float),
        Field::new("margin_pct", Ty::Float),
        Field::new("created_at", Ty::Timestamp),
    ]);
    for i in 1..=6 {
        f.cols[0].push_int(i);
        f.cols[1].push_str(r#"{"user":{"id":42,"geo":{"country":"UK","city":"London"}},"items":[{"sku":"PRO-1","qty":2}]}"#);
        f.cols[2].push_str(if i % 2 == 0 { "UK" } else { "DE" });
        f.cols[3].push_str("EMEA");
        f.cols[4].push_str("organic_search");
        f.cols[5].push_str("macos_desktop");
        f.cols[6].push_float(120.5 * i as f64);
        f.cols[7].push_float(0.42);
        f.cols[8].push_str("2026-12-28 14:22:00 UTC");
        f.len += 1;
    }
    let mut r = Rig::new(124, 30).in_colour();
    r.app.project = "analytics-prod".into();
    r.app.ai.ask_ready = true;
    r.app.layout.show_profile = Some(false);
    if let Some(q) = r.app.q() {
        q.project = "analytics-prod".into();
        q.ed.replace(0..0, "SELECT * FROM `analytics-prod.core.events` WHERE day >= '2026-12-20'");
        q.state = RunState::Done;
        q.grid = Some(Grid::new(Sheet::new("events", crate::grid::sheet::Kind::Data, Arc::new(f)), None, 6, 1));
    }
    r.app.focus = Focus::Results;
    r.typed("l"); // move to `payload` (JSON) column
    let s1 = r.screen();
    assert!(s1.contains(" RESULTS ") && s1.contains(" 1/6 · c2/9 ") && s1.contains("json"), "expected Results context badge:\n{s1}");
    assert!(s1.contains("payload (json)") && s1.contains("Enter inspect") && s1.contains("y copy"), "expected formula bar:\n{s1}");
    assert!(s1.contains("›"), "expected horizontal column overflow indicator:\n{s1}");
    dump_buf(&mut r, "01_results_polish");

    // 2. Hovering the splitter lights up `⋯ drag ⋯`.
    let split = r.app.pointer.hits.iter().find(|h| h.1 == Hit::Splitter).unwrap().0;
    r.app.input(Event::Mouse(MouseEvent {
        kind: MouseEventKind::Moved,
        column: split.x + 10,
        row: split.y,
        modifiers: KeyModifiers::NONE,
    }));
    let s2 = r.screen();
    assert!(s2.contains("⋯ drag ⋯"), "expected splitter drag affordance on hover:\n{s2}");
    r.app.pointer.hover = None;

    // 3. Dry::Err in editor footer shows `F Fix` & `y Copy` and clicking jumps cursor to failing offset!
    if let Some(q) = r.app.q() {
        q.dry = Dry::Err("Unrecognized name: bad_col at [1:16]".into(), Some(14));
        q.ed.cur = 0;
    }
    let s3 = r.screen();
    assert!(s3.contains("F Fix") && s3.contains("y Copy"), "expected dry-run error quick buttons:\n{s3}");
    r.click(MouseButton::Left, &Hit::JumpToOffset(14));
    assert_eq!(r.app.focus, Focus::Editor);
    assert_eq!(r.app.q().unwrap().ed.cur, 14);

    // 4. Toast anchors bottom-right above the status bar & Results footer, never covering SQL or headers!
    r.app.toast(Tone::Good, "Saved workspace");
    let _ = r.screen();
    let toast_r = r.app.pointer.hits.iter().find(|h| h.1 == Hit::Toast).unwrap().0;
    assert!(
        toast_r.y >= 24 && toast_r.y < 29,
        "expected non-blocking bottom-right toast above status bar, got {:?}",
        toast_r
    );
}

/// Hands the app its messages until one of them makes `done` true.
fn wait_for(r: &mut Rig, done: impl Fn(&mut App) -> bool) {
    while !done(&mut r.app) {
        let m = r._rx.recv_timeout(Duration::from_secs(20)).expect("an answer in time");
        r.app.update(m);
    }
}

#[test]
fn a_large_file_is_read_behind_the_first_frame() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("big.csv");
    let mut data = String::from("id,city\n");
    (0..120_000).for_each(|i| data += &format!("{i},{}\n", ["Oslo", "Rome"][i % 2]));
    std::fs::write(&path, &data).unwrap();
    let mut r = Rig::new(120, 30);
    r.app.open_file(&path).unwrap();
    let s = r.screen();
    assert!(s.contains("reading 1.") && s.contains("big.csv") && !s.contains("No rows"), "{s}");
    // The keys are for the rows to come; exporting nothing is refused.
    r.typed("jjj");
    r.app.act(Action::Export);
    assert!(r.app.overlay.is_none() && r.app.toast.as_ref().unwrap().text.contains("still being read"));
    wait_for(&mut r, |a| !a.grid().unwrap().reading());
    let s = r.screen();
    assert!(s.contains("120,000 rows") && s.contains("Rome") && s.contains("4/120,000"), "{s}");
    assert_eq!(r.app.grid().unwrap().source_file.as_deref(), Some(path.as_path()));

    // Going back while it is being read closes the tab, and the late answer finds nobody.
    let tabs = r.app.tabs.len();
    r.app.open_file(&path).unwrap();
    r.typed("q");
    assert_eq!(r.app.tabs.len(), tabs);
    let m = r._rx.recv_timeout(Duration::from_secs(20)).unwrap();
    r.app.update(m);
    assert_eq!(r.app.tabs.len(), tabs);

    // A mistake deep in the file closes the tab and says where it is.
    let mut bad = data.into_bytes();
    bad.extend(b"1,\xff\n");
    std::fs::write(&path, &bad).unwrap();
    r.app.open_file(&path).unwrap();
    wait_for(&mut r, |a| a.tabs.len() == tabs);
    assert!(r.app.toast.as_ref().unwrap().text.contains("120002"), "{}", r.app.toast.as_ref().unwrap().text);
    // Files that cannot be opened at all are refused at once.
    assert!(r.app.open_file(&dir.path().join("none.csv")).is_err());
    assert!(r.app.open_file(&dir.path().join("x.doc")).is_err());
}

#[test]
fn a_pattern_over_many_rows_filters_behind_the_screen() {
    let mut r = Rig::new(140, 40);
    r.typed("select 1");
    r.dry(10, vec![]);
    r.app.run(true);
    r.answer(120_000, 120_000);
    r.app.focus = Focus::Results;
    r.typed("lf~^o.*o$\n");
    assert!(r.screen().contains("filtering 120,000 rows"));
    // The keys pressed meanwhile are for the filtered rows.
    r.typed("j");
    wait_for(&mut r, |a| a.grid().unwrap().counting.is_none());
    let s = r.app.grid().unwrap().top();
    assert_eq!((s.rows.len(), s.row, s.rows[1]), (40_000, 1, 3));
    r.typed("u");
    assert_eq!(r.app.grid().unwrap().top().rows.len(), 120_000);
}

#[test]
fn many_rows_are_profiled_behind_the_screen() {
    let mut r = Rig::new(140, 40);
    r.typed("select 1");
    r.dry(10, vec![]);
    r.app.run(true);
    r.answer(150_000, 150_000);
    r.app.focus = Focus::Results;
    r.typed("i");
    let s = r.screen();
    assert!(s.contains("counting 150,000 rows") && !s.contains("distinct"), "{s}");
    // Moving on while it counts: only the column under the cursor is shown.
    r.typed("l");
    wait_for(&mut r, |a| a.grid().unwrap().profile.is_some());
    let s = r.screen();
    assert!(s.contains("distinct") && s.contains("100.0k") && !s.contains("counting"), "{s}");
    let g = r.app.grid().unwrap();
    assert_eq!((g.profile.as_ref().unwrap().1.distinct, g.profile.as_ref().unwrap().0), (2, g.profile_key().unwrap()));
    // A selection has its own profile.
    r.typed("Vj");
    assert!(r.screen().contains("counting"));
    wait_for(&mut r, |a| { let g = a.grid().unwrap(); g.profile.as_ref().map(|p| p.0) == g.profile_key() });
    assert_eq!(r.app.grid().unwrap().profile.as_ref().unwrap().1.rows, 2);
}

/// What is on screen are the first rows of an answer. More rows must follow
/// them, whether the query sorts or not, and also under a slice.
#[test]
fn loading_everything_keeps_the_rows_in_place() {
    use crate::export::{Format, read_file};
    let mut r = Rig::new(120, 30);
    let base = r._rt.block_on(crate::bq::storage::tests::mock(300, 400, Duration::ZERO));
    let dir = tempfile::tempdir().unwrap();
    let ids = |f: &Frame| (0..f.len).map(|r| f.cols[0].num(r).unwrap() as u64).collect::<Vec<_>>();
    // The first page, then all rows by one stream; most of them, then the rest by pages.
    for (sql, have, sorted) in [("select * from t", 500, false), ("select * from t order by id", 500, true), ("select * from t", 90_000, false)] {
        r.app.act(Action::NewTab);
        r.app.bq = Client::with_mock(&base, vec![], 0);
        (r.app.cfg.storage_read_api, r.app.cfg.autoload_rows) = (true, 1);
        r.app.update(Msg::Input(Event::Paste(sql.into())));
        r.dry(10, vec![]);
        r.app.run(true);
        let (tab, run) = (r.app.tab().id, r.app.q().unwrap().run_id);
        // Only BigQuery knows that this text is JSON, the stream does not say so.
        let fields = vec![Field { description: "counts".into(), ..Field::new("id", Ty::Int) }, Field::new("note", Ty::Json)];
        let mut f = Frame::new(fields.clone());
        (0..have).for_each(|i| {
            f.cols[0].push_int(i);
            f.cols[1].push_str(&format!("a note about {i}"));
        });
        f.len = have as usize;
        let job = JobId { project: "p".into(), id: format!("j{have}{sorted}"), location: "EU".into() };
        r.app.update(Msg::First { tab, run, job, res: Ok(FirstPage { frame: f, total: 120_000, affected: None }) });
        r.app.load_rows(tab, u64::MAX);
        wait_for(&mut r, |a| !a.grid().unwrap().loading);
        let g = r.app.grid().unwrap();
        assert!(g.complete() && ids(&g.top().frame).into_iter().eq(0..120_000), "{sql} from {have}");
        assert_eq!(g.top().frame.fields, fields, "loading must not change the columns");
        // A file may have the rows of an unsorted query in any order.
        for slice in [false, true] {
            if slice {
                r.app.grid().unwrap().remote = Some(crate::grid::remote::Remote::new(crate::bq::client::Source::Job(JobId::default())));
            }
            let path = dir.path().join("all.parquet");
            r.app.export(Format::Parquet, true, path.clone());
            wait_for(&mut r, |a| a.exporting.is_none());
            let mut got = ids(&read_file(&path).unwrap());
            assert_eq!(got.is_sorted(), sorted || slice, "{sql}");
            got.sort_unstable();
            assert!(got.into_iter().eq(0..120_000));
        }
    }
}

#[test]
fn an_export_of_many_rows_equals_one_row_after_the_other() {
    use crate::export::{Format, Writer, read_file};
    let dir = tempfile::tempdir().unwrap();
    let mut f = Frame::new(vec![Field::new("id", Ty::Int), Field::new("at", Ty::Timestamp), Field::new("no,te", Ty::String), Field::new("x", Ty::Float)]);
    for i in 0..70_000i64 {
        f.cols[0].push_int(i);
        f.cols[1].push_int(i * 1_234_567_891);
        if i % 7 == 0 { f.cols[2].push_null() } else { f.cols[2].push_str(["plain", "with, comma", "two\nlines", "\"said\"", "", "tab\there"][i as usize % 6]) }
        f.cols[3].push_float(i as f64 / 3.0);
    }
    f.len = 70_000;
    let mut r = Rig::new(120, 30);
    r.typed("select 1");
    r.dry(10, vec![]);
    r.app.run(true);
    let (tab, run) = (r.app.tab().id, r.app.q().unwrap().run_id);
    r.app.update(Msg::First { tab, run, job: JobId::default(), res: Ok(FirstPage { frame: f.clone(), total: 70_000, affected: None }) });
    for (format, ext) in [(Format::Csv, "csv"), (Format::Jsonl, "jsonl"), (Format::Parquet, "parquet")] {
        let (whole, single) = (dir.path().join(format!("whole.{ext}")), dir.path().join(format!("single.{ext}")));
        r.app.export(format, false, whole.clone());
        wait_for(&mut r, |a| a.exporting.is_none());
        assert!(r.app.toast.as_ref().unwrap().text.contains("70,000"), "{}", r.app.toast.as_ref().unwrap().text);
        if format == Format::Parquet {
            let g = read_file(&whole).unwrap();
            assert_eq!(g.len, f.len);
            assert!((0..f.len).step_by(997).all(|r| (0..4).all(|c| g.text(c, r) == f.text(c, r) && g.cols[c].is_null(r) == f.cols[c].is_null(r))));
            continue;
        }
        let mut w = Writer::create(&single, format, &f.fields).unwrap();
        (0..f.len as u32).for_each(|r| w.write(&f.take(&[0, 1, 2, 3], &[r])).unwrap());
        w.finish().unwrap();
        assert!(std::fs::read(&whole).unwrap() == std::fs::read(&single).unwrap(), "{ext} differs");
    }
    // The clipboard has the same rows.
    let csv = std::fs::read_to_string(dir.path().join("single.csv")).unwrap();
    assert!(crate::export::to_text(&f, "csv") == csv);
    let json = std::fs::read_to_string(dir.path().join("single.jsonl")).unwrap();
    assert!(crate::export::to_text(&f, "json") == format!("[\n  {}\n]", json.trim_end().replace("}\n{", "},\n  {")));
    let tsv = crate::export::to_text(&f, "tsv");
    assert_eq!(tsv.lines().count(), 70_001);
    assert_eq!(tsv.lines().nth(3).unwrap(), "2\t1970-01-01 00:41:09.135782\ttwo lines\t0.6666666666666666");
    let md = crate::export::to_text(&f, "markdown");
    assert!(md.starts_with("| id | at | no,te | x |\n| --- | --- | --- | --- |\n| 0 | 1970-01-01 00:00:00 |  | 0 |\n"), "{}", &md[..200]);
}

#[test]
fn ui_ux_polish_v033_gutter_file_profile_auth_err_whichkey_and_palette() {
    // 1. Row-number gutter renders 2-digit rows (10, 11, 12) without clipping to `1`.
    let mut r = Rig::new(120, 32);
    r.typed("select 1");
    r.dry(10, vec![]);
    r.app.run(true);
    r.answer(12, 12);
    r.app.focus = Focus::Results;
    let s = r.screen();
    assert!(s.contains(" 10 ") && s.contains(" 11 ") && s.contains(" 12 "), "expected unclipped 2-digit row numbers:\n{s}");

    // 2. FILE tab supports toggling the Profile sidebar (`i` / `Profile i`).
    let tmp = scratch("file_profile").with_extension("csv");
    std::fs::write(&tmp, "country,revenue\nUS,100\nUK,200\nJP,300\n").unwrap();
    r.app.open_file(&tmp).unwrap();
    r.app.layout.show_profile = Some(true);
    let sf = r.screen();
    assert!(sf.contains("▌ FILE") && sf.contains("distinct"), "expected FILE tab header padding & working Profile sidebar:\n{sf}");
    let _ = std::fs::remove_dir_all(tmp.parent().unwrap());

    // 3. Local GCP auth errors hide `F Fix` and suppress duplicate toasts.
    let mut r2 = Rig::new(120, 32);
    let auth_err = "No Google credentials found. Run: gcloud auth application-default login";
    if let Some(q) = r2.app.q() {
        q.dry = Dry::Err(auth_err.into(), None);
    }
    r2.app.toast(Tone::Bad, auth_err);
    let s2 = r2.screen();
    assert!(!s2.contains("F Fix"), "auth error should not offer AI SQL Fix button:\n{s2}");
    assert_eq!(s2.matches("No Google credentials found").count(), 1, "auth error should not render twice:\n{s2}");

    // 4. Space t which-Key uses `Space` (not `␣`) and fits full labels without mid-word clipping.
    r2.app.focus = Focus::Results;
    r2.key(KeyCode::Char(' '), KeyModifiers::NONE);
    let sw = r2.screen();
    assert!(!sw.contains('␣') && sw.contains("Space"), "Which-Key should render Space instead of ␣:\n{sw}");
    assert!(sw.contains("Explore projects, datasets and tables"), "Which-Key should size columns to fit wide labels:\n{sw}");

    // 5. Ctrl+K Command Palette renders `Space ` instead of `␣` and active scope pills.
    r2.key(KeyCode::Esc, KeyModifiers::NONE);
    r2.ctrl('k');
    let sp = r2.screen();
    assert!(!sp.contains('␣'), "Command Palette should not render ␣:\n{sp}");
    assert!(sp.contains(" All ") && sp.contains("> commands"), "Command Palette should show scope pills:\n{sp}");
}

#[test]
fn first_time_setup_wizard_3_steps_auto_ai_and_sandbox() {
    use crate::ai::{DetectedProvider, Provider, ProviderStatus};

    // 1. Fresh install opens Step 1 (BigQuery & Guardrails); `s` launches the $0 offline Sandbox cleanly.
    let mut r = Rig::new(124, 34);
    let cfg_path = scratch("setup_sandbox");
    r.app.config_file = Some(cfg_path.clone());
    r.app.maybe_start_setup();
    let s1 = r.screen();
    assert!(
        s1.contains("Welcome to bqx") && s1.contains("Step 1") && s1.contains("Read-only SQL guard"),
        "expected Step 1 BigQuery setup card:\n{s1}"
    );
    r.typed("s");
    assert!(r.app.overlay.is_none());
    assert!(r.app.tutorial.is_some(), "pressing s on Step 1 should launch the $0 offline Sandbox");
    assert!(r.app.store.get("setup_done").is_some());
    let _ = std::fs::remove_dir_all(cfg_path.parent().unwrap());

    // 2. Auto-detect picks a ready CLI provider (Claude) over Ollama, and persists all 3 steps to config.toml!
    let mut r2 = Rig::new(124, 34);
    let cfg_path2 = scratch("setup_complete");
    r2.app.config_file = Some(cfg_path2.clone());
    r2.app.maybe_start_setup();
    // Simulate background AI detection finishing with Claude ready and Ollama unavailable.
    r2.app.update(Msg::Providers(vec![
        DetectedProvider { provider: Provider::Ollama, status: ProviderStatus::Unavailable, detail: "not running".into(), models: vec![] },
        DetectedProvider { provider: Provider::ClaudeCli, status: ProviderStatus::Ready, detail: "claude signed in".into(), models: vec!["sonnet".into(), "opus".into()] },
    ]));
    // Edit project on Step 1, toggle confirm preset to $1.00, then Enter -> Step 2!
    r2.typed("p");
    r2.ctrl('u');
    r2.typed("my-analytics-proj\n$");
    r2.key(KeyCode::Enter, KeyModifiers::NONE);
    let s2 = r2.screen();
    assert!(
        s2.contains("Step 2") && s2.contains("Auto-detected Claude (ready)") && s2.contains("No AI (SQL-only)"),
        "expected Step 2 auto-selected Claude:\n{s2}"
    );
    // Rows are the user's to give: off until they say so. What all providers
    // share is in the settings.
    assert!(s2.contains("AI reads results OFF") && !s2.contains("Budget") && !s2.contains("Notes"), "{s2}");
    r2.typed("d");
    assert!(r2.screen().contains("Rows go to Claude"));
    // Enter -> Step 3 (Feel & Theme), switch to daylight + Vim toggle, then Enter to save!
    r2.key(KeyCode::Enter, KeyModifiers::NONE);
    let s3 = r2.screen();
    assert!(s3.contains("Step 3") && s3.contains("Standard Keys") && s3.contains("Vim Modal Keys"), "expected Step 3:\n{s3}");
    let was_vim = r2.app.cfg.vim;
    r2.typed("v"); // flip keybinding mode
    r2.key(KeyCode::Left, KeyModifiers::NONE); // auto -> daylight (wraps left)
    assert!(r2.app.theme.is_light(), "Step 3 should live-preview daylight theme");
    r2.key(KeyCode::Enter, KeyModifiers::NONE);
    assert!(r2.app.overlay.is_none());
    assert_eq!(r2.app.cfg.ai.provider, "claude");
    assert!(r2.app.cfg.ai.enabled);
    assert!(r2.app.cfg.ai.read_results);
    assert_eq!(r2.app.cfg.theme, "daylight");
    assert_eq!(r2.app.cfg.vim, !was_vim);
    assert!(!r2.app.cfg.tutorial);
    assert!((r2.app.cfg.confirm_above_usd - 1.0).abs() < 0.01);
    let saved = std::fs::read_to_string(&cfg_path2).unwrap();
    assert!(saved.contains("provider = \"claude\"") && saved.contains("theme = \"daylight\"") && saved.contains(&format!("vim = {}", !was_vim)), "{saved}");
    // Subsequent fresh call never re-opens automatically once completed!
    r2.app.maybe_start_setup();
    assert!(r2.app.overlay.is_none());
    let _ = std::fs::remove_dir_all(cfg_path2.parent().unwrap());

    // 3. When NO AI provider is detected, wizard defaults cleanly to `No AI (SQL-only)` (never broken Ollama)!
    let mut r3 = Rig::new(124, 34);
    r3.app.open_setup_wizard(true);
    r3.app.update(Msg::Providers(vec![
        DetectedProvider { provider: Provider::Ollama, status: ProviderStatus::Unavailable, detail: "not running".into(), models: vec![] },
    ]));
    r3.key(KeyCode::Enter, KeyModifiers::NONE); // Step 2
    r3.key(KeyCode::Enter, KeyModifiers::NONE); // Step 3
    r3.key(KeyCode::Enter, KeyModifiers::NONE); // Save
    assert!(!r3.app.cfg.ai.enabled, "with no AI provider ready, setup should default cleanly to ai.enabled = false");
}

#[test]
fn chart_hover_tooltip_shows_exact_values_and_hides_on_keyboard() {
    let dump_buf = |r: &mut Rig, name: &str| {
        let Ok(dir) = std::env::var("BQX_SHOT_DIR") else { return };
        let dir = std::path::PathBuf::from(dir);
        let _ = std::fs::create_dir_all(&dir);
        let buf = r.term.backend().buffer();
        let mut out = format!("{}x{}\n", buf.area.width, buf.area.height);
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                let c = &buf[(x, y)];
                let fmt_c = |col: ratatui::style::Color| match col {
                    ratatui::style::Color::Rgb(r, g, b) => format!("#{r:02x}{g:02x}{b:02x}"),
                    _ => "none".into(),
                };
                out.push_str(&format!("{}\t{}\t{}\t{}\n", c.symbol().replace('\t', " "), fmt_c(c.fg), fmt_c(c.bg), c.modifier.bits()));
            }
            out.push_str("---ROW---\n");
        }
        let _ = std::fs::write(dir.join(format!("{name}.cells")), out);
    };

    let mut r = Rig::with_sales(124, 30).in_colour();
    r.typed("t"); // open time-series chart view
    let _ = r.screen();

    // 1. Hover over a mid-series data point on single-series line chart.
    let pt = r.app.pointer.hits.iter().find(|(_, h)| *h == Hit::Point(40)).expect("point 40 hit").0;
    r.mouse(MouseEventKind::Moved, pt.x, pt.y + pt.height / 2);
    let s1 = r.screen();
    assert!(s1.contains("▎") && s1.contains("revenue"), "expected single-series hover tooltip:\n{s1}");
    dump_buf(&mut r, "01_chart_hover_single");

    // 2. Split by `channel` (`s`) -> multi-series hover tooltip shows each series' exact value.
    r.typed("s");
    let _ = r.screen();
    let pt_m = r.app.pointer.hits.iter().find(|(_, h)| *h == Hit::Point(40)).expect("point 40 multi hit").0;
    r.mouse(MouseEventKind::Moved, pt_m.x, pt_m.y + 3);
    let s2 = r.screen();
    assert!(s2.contains("▎") && s2.contains("web") && s2.contains("app"), "expected multi-series hover tooltip:\n{s2}");
    dump_buf(&mut r, "02_chart_hover_multi");

    // 3. Switch X axis to category (`x`) -> horizontal bar chart hover tooltip shows share of total.
    r.typed("x");
    let _ = r.screen();
    let bar = r.app.pointer.hits.iter().find(|(_, h)| *h == Hit::Point(0)).expect("bar 0 hit").0;
    r.mouse(MouseEventKind::Moved, bar.x + 18, bar.y);
    let s3 = r.screen();
    assert!(s3.contains("▎") && s3.contains("% of total"), "expected category bar hover tooltip:\n{s3}");
    dump_buf(&mut r, "03_chart_hover_category");

    // 4. Keyboard navigation clears pointer hover and hides the floating tooltip cleanly.
    r.typed("j");
    let _ = r.screen();
    assert!(r.app.pointer.hover.is_none());
}

#[test]
fn hovering_rightmost_edge_never_panics_out_of_bounds() {
    // Reproduces the `width: 173, height: 69` rightmost `HeadEdge` hover bug where
    // a 2-cell hit rect starting at x = 172 extended to x = 173 (out of buffer bounds).
    let mut f = Frame::new((0..16).map(|i| Field::new(&format!("column_{i:02}"), Ty::String)).collect());
    for row in 0..5 {
        for (col, c) in f.cols.iter_mut().enumerate() {
            c.push_str(&format!("val_{row}_{col:02}_abcdef"));
        }
        f.len += 1;
    }
    let mut r = Rig::new(173, 69);
    if let Some(q) = r.app.q() {
        q.state = RunState::Done;
        q.grid = Some(Grid::new(Sheet::new("wide", crate::grid::sheet::Kind::Data, Arc::new(f)), None, 5, 1));
    }
    let _ = r.screen();
    // Sweep every single hit rect's rightmost pixel — including every HeadEdge & GridHead.
    let hits: Vec<(ratatui::layout::Rect, Hit)> = r.app.pointer.hits.clone();
    assert!(!hits.is_empty());
    for (rect, _) in hits {
        let rx = rect.right().saturating_sub(1).min(172);
        let ry = rect.bottom().saturating_sub(1).min(68);
        r.mouse(MouseEventKind::Moved, rx, ry);
        let _ = r.screen();
    }
    // Also test hovering the exact screen border at (172, y) across all rows.
    for y in 0..69 {
        r.mouse(MouseEventKind::Moved, 172, y);
        let _ = r.screen();
    }
}

#[test]
fn read_only_guard_requires_full_query_approval_for_non_select() {
    let dump_dir = std::env::var("BQX_DUMP_SHOTS").ok().map(std::path::PathBuf::from);
    let dump_buf = |r: &mut Rig, name: &str| {
        let Some(dir) = &dump_dir else { return };
        let _ = std::fs::create_dir_all(dir);
        let _ = r.screen();
        let buf = r.term.backend().buffer();
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                let c = &buf[(x, y)];
                let rgb = |col: ratatui::style::Color| match col {
                    ratatui::style::Color::Rgb(r, g, b) => format!("{r},{g},{b}"),
                    _ => "0,0,0".into(),
                };
                let bold = c.modifier.contains(ratatui::style::Modifier::BOLD) as u8;
                let ital = c.modifier.contains(ratatui::style::Modifier::ITALIC) as u8;
                out.push_str(&format!("{}\t{}\t{}\t{}\t{}\n", rgb(c.fg), rgb(c.bg), bold, ital, c.symbol().replace('\n', " ")));
            }
            out.push_str("---ROW---\n");
        }
        let _ = std::fs::write(dir.join(format!("{name}.cells")), out);
    };

    let mut r = Rig::new(124, 34).in_colour();
    assert!(r.app.cfg.read_only_guard, "read_only_guard should be on by default");

    // 1. Multi-line DELETE query triggers `Overlay::ApproveWrite` showing the FULL query.
    let del_sql = "DELETE FROM `acme-prod.analytics.clickouts`\nWHERE event_date < DATE_SUB(CURRENT_DATE(), INTERVAL 90 DAY)\n  AND status = 'archived'\n  AND user_id IS NOT NULL";
    r.typed(del_sql);
    if let Some(q) = r.app.q() {
        q.dry = Dry::Ok(Arc::new(DryRun {
            bytes: 42 << 20,
            statement: "DELETE".into(),
            precise: true,
            ..Default::default()
        }));
    }
    r.app.run(false);
    assert!(matches!(&r.app.overlay, Some(Overlay::ApproveWrite { ops, .. }) if ops == &vec!["DELETE".to_string()]));
    let s = r.screen();
    dump_buf(&mut r, "01_approve_write_delete");
    assert!(s.contains("Approval Required") && s.contains("DELETE"), "{s}");
    assert!(s.contains("Read-only guardrail"), "{s}");
    assert!(s.contains("DELETE FROM `acme-prod.analytics.clickouts`") && s.contains("AND user_id IS NOT NULL"), "expected FULL SQL in modal:\n{s}");

    // Pressing `y` copies the query and does NOT approve/execute it!
    r.key(KeyCode::Char('y'), KeyModifiers::NONE);
    assert!(matches!(&r.app.overlay, Some(Overlay::ApproveWrite { .. })), "pressing `y` must NOT approve a write");
    assert!(!matches!(r.app.q().unwrap().state, RunState::Running { .. }));

    // Pressing `Esc` cancels cleanly without executing.
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    assert!(r.app.overlay.is_none());
    assert!(!matches!(r.app.q().unwrap().state, RunState::Running { .. }));

    // 2. TRUNCATE, ALTER, and INSERT are all gated even at $0 scan cost.
    for (stmt_sql, stmt_ty, want_op) in [
        ("TRUNCATE TABLE `acme-prod.analytics.staging_events`", "TRUNCATE_TABLE", "TRUNCATE"),
        ("ALTER TABLE `acme-prod.analytics.clickouts` ADD COLUMN campaign_id STRING", "ALTER_TABLE", "ALTER"),
        ("INSERT INTO `acme-prod.analytics.clickouts` (click_id) VALUES ('abc')", "INSERT", "INSERT"),
    ] {
        if let Some(q) = r.app.q() {
            let len = q.ed.text().len();
            q.ed.replace(0..len, stmt_sql);
        }
        r.app.after_input();
        if let Some(q) = r.app.q() {
            q.dry = Dry::Ok(Arc::new(DryRun { bytes: 0, statement: stmt_ty.into(), precise: true, ..Default::default() }));
        }
        r.app.run(false);
        assert!(
            matches!(&r.app.overlay, Some(Overlay::ApproveWrite { ops, sql, .. }) if ops.iter().any(|o| o == want_op) && sql == stmt_sql),
            "expected ApproveWrite({want_op}) for: {stmt_sql}"
        );
        r.key(KeyCode::Esc, KeyModifiers::NONE);
    }

    // 3. Pressing `Enter` on ApproveWrite explicitly approves and launches the query.
    r.app.run(false);
    assert!(matches!(&r.app.overlay, Some(Overlay::ApproveWrite { .. })));
    r.key(KeyCode::Enter, KeyModifiers::NONE);
    assert!(r.app.overlay.is_none());
    assert!(matches!(r.app.q().unwrap().state, RunState::Running { .. }), "Enter on ApproveWrite should launch");

    // 4. A normal SELECT runs directly without any approval modal.
    r.app.new_query("SELECT COUNT(*) FROM `acme-prod.analytics.clickouts`", None);
    if let Some(q) = r.app.q() {
        q.dry = Dry::Ok(Arc::new(DryRun { bytes: 1 << 20, statement: "SELECT".into(), precise: true, ..Default::default() }));
    }
    r.app.run(false);
    assert!(r.app.overlay.is_none(), "SELECT under cost limit should run without approval modal");
    assert!(matches!(r.app.q().unwrap().state, RunState::Running { .. }));
}

#[test]
fn multi_turn_ai_bottom_pane_conversation_diff_thinking_and_zoom() {
    let dump_dir = std::env::var("BQX_DUMP_SHOTS").ok().map(std::path::PathBuf::from);
    let dump_buf = |r: &mut Rig, name: &str| {
        let Some(dir) = &dump_dir else { return };
        let _ = std::fs::create_dir_all(dir);
        let _ = r.screen();
        let buf = r.term.backend().buffer();
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                let c = &buf[(x, y)];
                let rgb = |col: ratatui::style::Color| match col {
                    ratatui::style::Color::Rgb(r, g, b) => format!("{r},{g},{b}"),
                    _ => "0,0,0".into(),
                };
                let bold = c.modifier.contains(ratatui::style::Modifier::BOLD) as u8;
                let ital = c.modifier.contains(ratatui::style::Modifier::ITALIC) as u8;
                out.push_str(&format!("{}\t{}\t{}\t{}\t{}\n", rgb(c.fg), rgb(c.bg), bold, ital, c.symbol().replace('\n', " ")));
            }
            out.push_str("---ROW---\n");
        }
        let _ = std::fs::write(dir.join(format!("{name}.cells")), out);
    };

    let mut r = Rig::new(136, 36).in_colour();
    r.app.cfg.ai.provider = "claude".into();
    r.app.cfg.ai.ask_model = "sonnet".into();
    r.app.cfg.ai.effort = "high".into();
    r.app.ai.client = crate::ai::Ai::configured(&r.app.cfg.ai.url, "claude", "", "high");
    r.app.ai.ask_ready = true;
    r.app.ai.confirmed_remote = r.app.ai_remote_key();

    let v1_sql = "WITH daily AS (\n  SELECT\n    DATE(event_ts) AS day,\n    COUNT(*) AS clicks\n  FROM `acme-prod.events.clickouts`\n  WHERE event_ts >= TIMESTAMP_SUB(CURRENT_TIMESTAMP(), INTERVAL 7 DAY)\n  GROUP BY 1\n)\nSELECT * FROM daily ORDER BY day DESC";
    r.typed(v1_sql);
    r.dry(312 << 20, vec![]);

    // 1. Ctrl+L switches the bottom pane to `✦ AI` while keeping SQL Editor full-width above!
    r.ctrl('l');
    assert_eq!(r.app.q().unwrap().bottom, BottomView::Ai);
    assert_eq!(r.app.focus, Focus::Results);
    let s1 = r.screen();
    assert!(s1.contains("RESULTS") && s1.contains("AI") && s1.contains("Multi-turn BigQuery chat with Claude"), "{s1}");
    assert!(s1.contains("Explain this query") && s1.contains("Make it cheaper"), "{s1}");
    dump_buf(&mut r, "01_ai_pane_empty_welcome");

    // 2. Populate a realistic 3-turn conversation (SQL v1 -> Q&A explanation -> SQL v2 with cost drop).
    let v2_sql = "WITH daily AS (\n  SELECT\n    DATE(c.event_ts) AS day,\n    COUNT(c.click_id) AS clicks,\n    COUNT(DISTINCT s.session_id) AS sessions\n  FROM `acme-prod.events.clickouts` c\n  LEFT JOIN `acme-prod.events.session_started` s USING (session_id)\n  WHERE c.event_date >= DATE_SUB(CURRENT_DATE(), INTERVAL 7 DAY)\n    AND NOT ENDS_WITH(c.user_email, '@internal.acme')\n  GROUP BY 1\n)\nSELECT\n  day,\n  clicks,\n  sessions,\n  SAFE_DIVIDE(clicks, sessions) AS ctr\nFROM daily\nORDER BY day DESC";

    if let Some(q) = r.app.q() {
        let len = q.ed.text().len();
        q.ed.replace(0..len, v2_sql);
        q.ai_thread.turns = vec![
            crate::app::ai_chat::AiTurn {
                user: "last 7 days of clicks from clickouts".into(),
                reply: "Built a 7-day daily CTE aggregating clickouts by date.".into(),
                sql: Some(v1_sql.into()),
                prev_sql: None,
                prev_bytes: None,
                new_bytes: Some(312 << 20),
                bad: false,
                applied: false,
                thought: Some((1400, "Claude".into(), "Grounded acme-prod.events.clickouts and filtered on event_ts.".into())),
                provider: "Claude".into(),
                grounded: vec!["clickouts".into()],
                note: None,
                show_thought: false,
                show_sql: false,
                ..Default::default()
            },
            crate::app::ai_chat::AiTurn {
                user: "why is this scanning 312 MB?".into(),
                reply: "Filtering on TIMESTAMP `event_ts` scans all partitions; filtering directly on the DATE partition column `event_date` prunes 94% of scanned bytes.".into(),
                sql: None,
                prev_sql: None,
                prev_bytes: None,
                new_bytes: None,
                bad: false,
                applied: false,
                thought: None,
                provider: "Claude".into(),
                grounded: vec!["clickouts".into()],
                note: None,
                show_thought: false,
                show_sql: false,
                ..Default::default()
            },
            crate::app::ai_chat::AiTurn {
                user: "switch to event_date, join session_started for CTR, and exclude @internal.acme".into(),
                reply: "Switched filter to partition column `event_date`, left-joined `session_started` for CTR via `SAFE_DIVIDE`, and excluded internal emails.".into(),
                sql: Some(v2_sql.into()),
                prev_sql: Some(v1_sql.into()),
                prev_bytes: Some(312 << 20),
                new_bytes: Some(18 << 20),
                bad: false,
                applied: true,
                thought: Some((1800, "Claude".into(), "Switching WHERE clause from event_ts to partition column event_date.\nJoining session_started on session_id and computing SAFE_DIVIDE(clicks, sessions) AS ctr.\nFiltering out @internal.acme domain rows before aggregation.".into())),
                provider: "Claude".into(),
                grounded: vec!["clickouts".into(), "session_started".into()],
                note: None,
                show_thought: false,
                show_sql: false,
                ..Default::default()
            },
        ];
        q.ai_thread.sel = Some(2);
    }
    r.app.after_input();
    r.dry(18 << 20, vec![]);

    let s2 = r.screen();
    assert!(s2.contains("AI (3)") && s2.contains("312 MB → 18.0 MB (-94%)") && s2.contains("Applied ✓") && s2.contains(" Verify ") && s2.contains(" Revert "), "{s2}");
    dump_buf(&mut r, "02_ai_pane_multi_turn_thread");

    // 3. Click Turn 3's collapsible Thinking chip + Diff chip -> both expand inline cleanly!
    r.click(MouseButton::Left, &Hit::AiTurnThought(2));
    r.click(MouseButton::Left, &Hit::AiTurnSql(2));
    let s3 = r.screen();
    assert!(s3.contains("▾ ◈ Thought 1.8s") && s3.contains("Switching WHERE clause") && s3.contains("▾ Diff ") && s3.contains("LEFT JOIN"), "{s3}");
    dump_buf(&mut r, "03_ai_pane_expanded_diff_and_thought");

    // Collapse them back and test live streaming turn at bottom of thread!
    r.click(MouseButton::Left, &Hit::AiTurnThought(2));
    r.click(MouseButton::Left, &Hit::AiTurnSql(2));

    // 4. Live streaming turn right inside the conversation thread!
    let (wid, tab) = (902, r.app.tab().id);
    let stop = r._rt.spawn(async {}).abort_handle();
    if let Some(q) = r.app.q() {
        q.ai_thread.pending_user = Some("add a 7-day rolling average of CTR".into());
    }
    r.app.ai.work = Some(AiWork::new(wid, tab, true, "reading tables", r.app.q().unwrap().ed.version, stop));
    r.app.update(Msg::AiGrounded { id: wid, tables: vec!["clickouts".into(), "session_started".into()], has_context: true, notes: 0 });
    r.app.update(Msg::AiStep { id: wid, step: "writing".into(), why: None });
    r.app.update(Msg::AiThink { id: wid, text: "Computing rolling 7-day CTR with AVG(ctr) OVER (ORDER BY day ROWS BETWEEN 6 PRECEDING AND CURRENT ROW).".into() });
    r.app.update(Msg::AiText { id: wid, text: "Adding a 7-day rolling average window over daily CTR.\n```sql\nAVG(ctr) OVER (ORDER BY day ROWS BETWEEN 6 PRECEDING AND CURRENT ROW) AS ctr_7d_avg".into() });
    let s4 = r.screen();
    assert!(s4.contains("add a 7-day rolling average") && s4.contains("ctr_7d_avg") && s4.contains("▍"), "{s4}");
    dump_buf(&mut r, "04_ai_pane_live_streaming");

    // Cancel live work and zoom `✦ AI` fullscreen (`Alt+Z`) for deep reading!
    r.app.stop_ai();
    if let Some(q) = r.app.q() {
        q.ai_thread.pending_user = None;
        q.ai_thread.turns[2].show_sql = true;
    }
    r.app.act(Action::Zoom);
    let s5 = r.screen();
    assert!(s5.contains("Split") && s5.contains("AI (3)") && s5.contains("LEFT JOIN"), "{s5}");
    dump_buf(&mut r, "05_ai_pane_fullscreen_zoom");
    r.app.act(Action::Zoom); // back to split

    // 5. Clicking Revert restores v1_sql into the editor; clicking Apply puts v2_sql back!
    r.click(MouseButton::Left, &Hit::AiTurnRevert(2));
    assert!(r.text().contains("COUNT(*) AS clicks") && !r.text().contains("SAFE_DIVIDE"));
    r.click(MouseButton::Left, &Hit::AiTurnApply(2));
    assert!(r.text().contains("SAFE_DIVIDE(clicks, sessions)"));

    // 6. Running the query auto-switches bottom pane back to `RESULTS` while keeping `✦ AI (3)` badge!
    r.dry(18 << 20, vec![]);
    r.key(KeyCode::F(5), KeyModifiers::NONE);
    assert_eq!(r.app.q().unwrap().bottom, BottomView::Results);
    r.answer(7, 7);
    let s6 = r.screen();
    assert!(s6.contains("RESULTS") && s6.contains("AI (3)") && s6.contains("7 rows"), "{s6}");
    dump_buf(&mut r, "06_results_with_ai_tab_badge");

    // 7. SQLite persistence round-trip: save workspace tabs & restore preserves all 3 turns!
    r.app.save_tabs();
    let (_, saved, _) = r.app.store.load_workspace(&r.app.workspace).unwrap();
    let restored = crate::app::ai_chat::AiThread::from_store_json(&saved[0].ai_thread);
    assert_eq!(restored.turns.len(), 3);
    assert_eq!(restored.turns[2].new_bytes, Some(18 << 20));

    // 8. Narrow laptop terminal (96x28) + browse mode (`Esc` -> `t` / `d` / `i`) never panics or clips controls.
    r.ctrl('l');
    r.term.resize(ratatui::layout::Rect::new(0, 0, 96, 28)).unwrap();
    r.key(KeyCode::Esc, KeyModifiers::NONE); // typing -> browse
    assert!(!r.app.q().unwrap().ai_thread.typing);
    let sn = r.screen();
    assert!(sn.contains("browse") && sn.contains("AI (3)"), "{sn}");
    r.key(KeyCode::Char('i'), KeyModifiers::NONE); // browse -> typing
    assert!(r.app.q().unwrap().ai_thread.typing);
}

#[test]
fn tui_delight_xray_selection_pill_heatmap_recipe_and_vault() {
    let dump_dir = std::env::var("BQX_DUMP_SHOTS").ok().map(std::path::PathBuf::from);
    let dump_buf = |r: &mut Rig, name: &str| {
        let Some(dir) = &dump_dir else { return };
        let _ = std::fs::create_dir_all(dir);
        let _ = r.screen();
        let buf = r.term.backend().buffer();
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                let c = &buf[(x, y)];
                let rgb = |col: ratatui::style::Color| match col {
                    ratatui::style::Color::Rgb(r, g, b) => format!("{r},{g},{b}"),
                    _ => "0,0,0".into(),
                };
                let bold = c.modifier.contains(ratatui::style::Modifier::BOLD) as u8;
                let ital = c.modifier.contains(ratatui::style::Modifier::ITALIC) as u8;
                out.push_str(&format!("{}\t{}\t{}\t{}\t{}\n", rgb(c.fg), rgb(c.bg), bold, ital, c.symbol().replace('\n', " ")));
            }
            out.push_str("---ROW---\n");
        }
        let _ = std::fs::write(dir.join(format!("{name}.cells")), out);
    };

    let mut r = Rig::new(136, 36).in_colour();
    r.app.cfg.ai.provider = "claude".into();
    r.app.ai.client = crate::ai::Ai::configured(&r.app.cfg.ai.url, "claude", "", "high");
    r.app.ai.ask_ready = true;
    r.app.ai.confirmed_remote = r.app.ai_remote_key();

    // Seed $0 cached table metadata for inline SQL Cost X-Ray tags!
    let t_clicks = TableRef { project: "acme-prod".into(), dataset: "events".into(), table: "clickouts".into() };
    let t_users = TableRef { project: "acme-prod".into(), dataset: "dim".into(), table: "users".into() };
    r.app.cat.infos.insert(
        t_clicks.clone(),
        Arc::new(TableInfo {
            r: t_clicks.clone(),
            kind: "TABLE".into(),
            bytes: 420 << 30,
            rows: 980_000_000,
            partition: Some(("event_date".into(), "DAY".into())),
            clustering: vec!["user_id".into()],
            fields: vec![Field::new("event_date", Ty::Date), Field::new("user_id", Ty::String), Field::new("revenue", Ty::Float)],
            ..Default::default()
        }),
    );
    r.app.cat.infos.insert(
        t_users.clone(),
        Arc::new(TableInfo {
            r: t_users.clone(),
            kind: "TABLE".into(),
            bytes: 1_400 << 20,
            rows: 12_000_000,
            clustering: vec!["user_id".into()],
            fields: vec![Field::new("user_id", Ty::String), Field::new("country", Ty::String)],
            ..Default::default()
        }),
    );

    let sql = "SELECT\n  u.country,\n  COUNT(*) AS clicks,\n  ROUND(SUM(c.revenue), 2) AS revenue\nFROM `acme-prod.events.clickouts` c\nJOIN `acme-prod.dim.users` u USING (user_id)\nGROUP BY 1\nORDER BY revenue DESC";
    r.typed(sql);
    r.dry(420 << 30, vec![]);

    // 1. Select the FROM/JOIN lines -> verify inline Cost X-Ray ghost tags + Selection-First Floating Action Pill!
    if let Some(q) = r.app.q() {
        let from_off = q.ed.text().find("FROM").unwrap();
        let join_end = q.ed.text().find("GROUP").unwrap().saturating_sub(1);
        q.ed.anchor = Some(from_off);
        q.ed.cur = join_end;
    }
    let s1 = r.screen();
    assert!(s1.contains("420 GB · ! unpartitioned (event_date)"), "expected X-Ray warning tag:\n{s1}");
    assert!(s1.contains("clustered"), "expected X-Ray clustered tag:\n{s1}");
    assert!(s1.contains("▶ Run") && s1.contains("✦ Ask AI") && s1.contains("= Format"), "expected selection floating pill:\n{s1}");
    dump_buf(&mut r, "01_editor_cost_xray_and_selection_pill");

    // Clicking `✦ Ask AI` on the floating selection pill opens bottom AI pane with selected SQL attached!
    r.click(MouseButton::Left, &Hit::AskSelection);
    assert_eq!(r.app.q().unwrap().bottom, BottomView::Ai);
    assert!(r.app.q().unwrap().ai_thread.input.expanded().contains("clickouts"));

    // 2. Simulate partition optimization (420 GB -> 18 MB) -> triggers Emerald Shimmer + records Savings Vault!
    r.app.focus = Focus::Editor;
    if let Some(q) = r.app.q() {
        q.bottom = BottomView::Results;
        let len = q.ed.text().len();
        q.ed.replace(0..len, "SELECT\n  u.country,\n  COUNT(*) AS clicks,\n  ROUND(SUM(c.revenue), 2) AS revenue\nFROM `acme-prod.events.clickouts` c\nJOIN `acme-prod.dim.users` u USING (user_id)\nWHERE c.event_date >= DATE_SUB(CURRENT_DATE(), INTERVAL 7 DAY)\nGROUP BY 1\nORDER BY revenue DESC");
    }
    r.app.after_input();
    let (tab_id, key) = {
        let q = r.app.q().unwrap();
        q.dry_key += 1;
        let k = q.dry_key;
        (r.app.tab().id, k)
    };
    r.app.update(Msg::Dry {
        tab: tab_id,
        key,
        offset: 0,
        res: Ok(DryRun { bytes: 18 << 20, statement: "SELECT".into(), precise: true, ..Default::default() }),
    });
    assert!(r.app.fx.left(|w| *w == crate::ui::fx::What::Shimmer(tab_id)) > 0.0, "expected Emerald Shimmer on big scan reduction");
    let s2 = r.screen();
    assert!(s2.contains("✓ event_date"), "X-Ray should flip to green pruned check:\n{s2}");
    dump_buf(&mut r, "02_editor_cost_drop_emerald_shimmer");

    // 3. Populate a rich numeric Results table -> enable Heatmap (`H`), filter + sort -> verify Sparklines + `⟐ SQL (2) Q`!
    let mut f = Frame::new(vec![
        Field::new("country", Ty::String),
        Field::new("clicks", Ty::Int),
        Field::new("revenue", Ty::Float),
        Field::new("ctr", Ty::Float),
    ]);
    for (ctry, clk, rev, ctr) in [
        ("US", 48200, 128450.5, 4.82),
        ("UK", 29100, 84210.0, 3.91),
        ("DE", 21400, 61900.2, 3.45),
        ("FR", 14800, 39200.0, 2.98),
        ("CA", 19500, 52100.8, 4.12),
        ("JP", 33600, 96400.3, 5.25),
        ("AU", 9200, 24100.1, 2.64),
        ("BR", 6400, 12800.0, 1.95),
    ] {
        f.cols[0].push_str(ctry);
        f.cols[1].push_int(clk);
        f.cols[2].push_float(rev);
        f.cols[3].push_float(ctr);
        f.len += 1;
    }
    let mut sh = Sheet::new("results", Kind::Data, Arc::new(f));
    sh.add_filter(crate::grid::sheet::Filter::parse(2, ">20000").unwrap());
    sh.col = 2;
    sh.sort(Sort::Only(true));
    sh.heatmap = true;
    let tid = r.app.tab().id;
    let base_q = r.app.q().unwrap().ed.text().to_string();
    if let Some(q) = r.app.q() {
        q.sql = base_q;
        q.grid = Some(Grid::new(sh, None, 8, tid));
        q.state = RunState::Done;
        q.took = 412;
    }
    r.app.focus = Focus::Results;
    let s3 = r.screen();
    assert!(s3.contains("↳ SQL (2) Q") && s3.contains("Heat H"), "expected Actions->SQL pill & active Heat button:\n{s3}");
    dump_buf(&mut r, "03_results_heatmap_sparklines_and_recipe_sql");

    // Pressing `Q` compiles active Results filters & sorts into a brand-new runnable SQL tab!
    let tabs_before = r.app.tabs.len();
    r.key(KeyCode::Char('Q'), KeyModifiers::NONE);
    assert_eq!(r.app.tabs.len(), tabs_before + 1);
    let recipe_txt = r.text();
    assert!(recipe_txt.contains("WITH base AS") && recipe_txt.contains("`revenue` > 20000") && recipe_txt.contains("ORDER BY `revenue` DESC"), "unexpected recipe SQL:\n{recipe_txt}");

    // 4. Open BigQuery Savings Vault (`Space u $`) -> verify hero savings banner, Emerald Shimmer, 12-week heatmap & Top Tables!
    let now = crate::util::now_ms();
    for d in 0..18i64 {
        let _ = r.app.store.record(
            &crate::store::HistoryItem {
                sql: format!("SELECT {d} FROM `acme-prod.events.clickouts`"),
                project: "acme-prod".into(),
                at: now - d * 86_400_000,
                ms: 520,
                bytes: 45 << 20,
                rows: 100,
                runs: ((d % 4) + 1),
                ..Default::default()
            },
            false,
        );
    }
    r.app.store.record_blocked_write();
    r.app.store.record_blocked_write();
    r.app.history = r.app.store.history().unwrap();
    r.app.cat.usage.insert(t_clicks, 42);
    r.app.cat.usage.insert(t_users, 28);
    r.app.cat.usage.insert(TableRef { project: "acme-prod".into(), dataset: "events".into(), table: "session_started".into() }, 19);
    r.app.act(Action::SavingsVault);
    assert!(matches!(r.app.overlay, Some(Overlay::Vault(_))));
    let s4 = r.screen();
    assert!(s4.contains("BigQuery Savings Vault") && s4.contains("LAST 12 WEEKS ACTIVITY") && s4.contains("MOST QUERIED TABLES") && s4.contains("clickouts"), "{s4}");
    dump_buf(&mut r, "04_savings_vault_heatmap_shimmer");
}

#[test]
fn jobs_and_history_bqx_only_filters_out_external_and_scheduled_queries() {
    let mut r = Rig::new(136, 36).in_colour();

    // Parse realistic BigQuery jobs.list responses: one from bqx (with labels),
    // one from Google Sheets / scheduled query (no bqx labels).
    let bqx_job = Job::from_api(&serde_json::json!({
        "jobReference": { "projectId": "p", "jobId": "job-bqx-1", "location": "US" },
        "state": "DONE",
        "user_email": "me@example.com",
        "configuration": {
            "jobType": "QUERY",
            "labels": { "client": "bqx", "app": "bqx", "app_version": "0-22-0" },
            "query": { "query": "SELECT * FROM `p.d.bqx_query`" }
        },
        "statistics": { "creationTime": "1700000002000", "query": { "totalBytesBilled": "10485760" } }
    }));
    let sheets_job = Job::from_api(&serde_json::json!({
        "jobReference": { "projectId": "p", "jobId": "job-sheets-1", "location": "US" },
        "state": "DONE",
        "user_email": "me@example.com",
        "configuration": {
            "jobType": "QUERY",
            "labels": { "sheets_connector": "connected_sheets" },
            "query": { "query": "SELECT * FROM `p.d.google_sheet_scheduled`" }
        },
        "statistics": { "creationTime": "1700000001000", "query": { "totalBytesBilled": "20971520" } }
    }));
    assert!(bqx_job.from_bqx);
    assert!(!sheets_job.from_bqx);

    // 1. Jobs Explorer (`F3`): shows both by default, `o` toggles `bqx only` (hiding Sheets/scheduled) and persists!
    r.app.open_jobs();
    if let TabKind::Jobs(j) = &mut r.app.tab().kind {
        j.jobs = vec![bqx_job.clone(), sheets_job.clone()];
        j.refilter();
    }
    let s_all = r.screen();
    assert!(s_all.contains("bqx_query") && s_all.contains("google_sheet_scheduled") && s_all.contains("bqx only"), "{s_all}");

    r.key(KeyCode::Char('o'), KeyModifiers::NONE);
    let s_bqx = r.screen();
    assert!(s_bqx.contains("bqx_query") && !s_bqx.contains("google_sheet_scheduled") && s_bqx.contains("✦ bqx only"), "{s_bqx}");
    assert_eq!(r.app.store.get("jobs_bqx_only").as_deref(), Some("1"));

    // 2. Ctrl+R Query History: imports both, `Ctrl+B` toggles `bqx only` (hiding Sheets/scheduled) and persists!
    r.app.update(Msg::Imported("p".into(), vec![bqx_job, sheets_job]));
    r.app.act(Action::History);
    let h_all = r.screen();
    assert!(h_all.contains("bqx_query") && h_all.contains("google_sheet_scheduled") && h_all.contains("all sources (Ctrl+B)"), "{h_all}");

    r.ctrl('b');
    let h_bqx = r.screen();
    assert!(h_bqx.contains("bqx_query") && !h_bqx.contains("google_sheet_scheduled") && h_bqx.contains("✦ bqx only (Ctrl+B)"), "{h_bqx}");
    assert!(h_bqx.contains("via bqx"), "{h_bqx}");
    assert_eq!(r.app.store.get("hist_bqx_only").as_deref(), Some("1"));
}

#[test]
fn consistent_input_selection_hover_and_sql_paste_chips_everywhere() {
    let mut r = Rig::new(136, 36).in_colour();
    let dump_dir = std::env::var("BQX_DUMP_INPUT_SHOTS").ok().map(std::path::PathBuf::from);
    let dump_buf = |r: &mut Rig, name: &str| {
        let Some(dir) = &dump_dir else { return };
        let _ = std::fs::create_dir_all(dir);
        let _ = r.screen();
        let buf = r.term.backend().buffer();
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                let c = &buf[(x, y)];
                let rgb = |col: ratatui::style::Color| match col {
                    ratatui::style::Color::Rgb(r, g, b) => format!("{r},{g},{b}"),
                    _ => "0,0,0".into(),
                };
                let bold = u8::from(c.modifier.contains(ratatui::style::Modifier::BOLD));
                out.push_str(&format!("{}\t{}\t{}\t{}\n", c.symbol().replace('\t', " "), rgb(c.fg), rgb(c.bg), bold));
            }
        }
        let _ = std::fs::write(dir.join(format!("{name}.cells")), out);
    };

    // 1. looks_like_sql distinguishes real SQL (even 1-2 lines or with comments) from plain English.
    assert!(overlay::looks_like_sql("SELECT * FROM proj.ds.clickouts WHERE dt >= '2026-01-01'"));
    assert!(overlay::looks_like_sql("-- daily check\nSELECT country, COUNT(*) FROM proj.ds.orders GROUP BY 1"));
    assert!(overlay::looks_like_sql("WITH base AS (SELECT id FROM proj.ds.orders) SELECT * FROM base"));
    assert!(!overlay::looks_like_sql("create a chart of daily orders and revenue by country"));
    assert!(!overlay::looks_like_sql("with this query can you group by country please?"));
    assert!(!overlay::looks_like_sql("select the best metric to track revenue"));

    // 2. AI multi-turn chat box: hovering NEVER paints the entire box with `theme.sel`,
    //    while mouse drag highlights ONLY the selected substring!
    r.app.ai.ready = true;
    r.app.ai.ask_ready = true;
    r.app.cfg.ai.enabled = true;
    r.app.open_ai_pane();
    r.app.q().unwrap().ai_thread.input = overlay::Input::new("Optimize daily revenue by country");
    let _ = r.screen();

    let inp_rect = r
        .app
        .pointer
        .hits
        .iter()
        .rev()
        .find_map(|(rect, h)| matches!(h, Hit::TextInput(TextInputGeo::Multiline { target: TextInputTarget::AiChat, .. })).then_some(*rect))
        .expect("expected Hit::TextInput for AI chat composer");

    // Hover over the AI composer: NO cell in the composer should be highlighted in `t.sel`.
    r.app.input(Event::Mouse(MouseEvent {
        kind: MouseEventKind::Moved,
        column: inp_rect.x + 5,
        row: inp_rect.y,
        modifiers: KeyModifiers::NONE,
    }));
    let _ = r.screen();
    let sel_bg = r.app.theme.sel;
    let buf = r.term.backend().buffer();
    let hovered_sel_cells = (inp_rect.x..inp_rect.right())
        .filter(|&x| buf[(x, inp_rect.y)].bg == sel_bg)
        .count();
    assert_eq!(hovered_sel_cells, 0, "hovering AI chat input must never paint the box in theme.sel");

    // Drag-select `"daily revenue"` (columns 9..22 of "Optimize daily revenue by country").
    r.app.input(Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: inp_rect.x + 9,
        row: inp_rect.y,
        modifiers: KeyModifiers::NONE,
    }));
    r.app.input(Event::Mouse(MouseEvent {
        kind: MouseEventKind::Drag(MouseButton::Left),
        column: inp_rect.x + 22,
        row: inp_rect.y,
        modifiers: KeyModifiers::NONE,
    }));
    r.app.input(Event::Mouse(MouseEvent {
        kind: MouseEventKind::Up(MouseButton::Left),
        column: inp_rect.x + 22,
        row: inp_rect.y,
        modifiers: KeyModifiers::NONE,
    }));
    assert_eq!(r.app.q().unwrap().ai_thread.input.selected_text().as_deref(), Some("daily revenue"));
    let _ = r.screen();
    let buf = r.term.backend().buffer();
    assert_ne!(buf[(inp_rect.x + 2, inp_rect.y)].bg, sel_bg, "unselected prefix must not be highlighted");
    assert_eq!(buf[(inp_rect.x + 10, inp_rect.y)].bg, sel_bg, "selected substring must be highlighted");
    assert_ne!(buf[(inp_rect.x + 25, inp_rect.y)].bg, sel_bg, "unselected suffix must not be highlighted");
    dump_buf(&mut r, "01_ai_chat_partial_selection");

    // Esc clears selection without leaving typing mode; typing after Ctrl+A replaces everything cleanly.
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    assert!(r.app.q().unwrap().ai_thread.input.selection().is_none());
    assert!(r.app.q().unwrap().ai_thread.typing);
    r.ctrl('a');
    assert_eq!(r.app.q().unwrap().ai_thread.input.selected_text().as_deref(), Some("Optimize daily revenue by country"));
    r.key(KeyCode::Backspace, KeyModifiers::NONE);
    assert!(r.app.q().unwrap().ai_thread.input.text.is_empty());

    // 3. Pasting a 2-line SQL query AND a 1-line SQL query (>= 40 chars) collapses to `[[ query1 ]]` / `[[ query2 ]]`,
    //    AND `✦ Ask AI` from editor selection collapses to `[[ query1 ]]` too!
    r.app.input(Event::Paste("SELECT country, COUNT(*) AS clicks\nFROM acme.analytics.clickouts GROUP BY 1".into()));
    assert_eq!(r.app.q().unwrap().ai_thread.input.text, "[[ query1 ]]");
    r.app.input(Event::Paste(" and compare with ".into()));
    r.app.input(Event::Paste("SELECT * FROM acme.analytics.session_started WHERE dt >= '2026-01-01'".into()));
    assert_eq!(r.app.q().unwrap().ai_thread.input.text, "[[ query1 ]] and compare with [[ query2 ]]");
    let _ = r.screen();
    let chip_rect = r
        .app
        .pointer
        .hits
        .iter()
        .find_map(|(rect, h)| (*h == Hit::PasteChip(0)).then_some(*rect))
        .expect("expected Hit::PasteChip(0)");
    r.app.input(Event::Mouse(MouseEvent {
        kind: MouseEventKind::Moved,
        column: chip_rect.x + 2,
        row: chip_rect.y,
        modifiers: KeyModifiers::NONE,
    }));
    let s_chip = r.screen();
    assert!(s_chip.contains("[[ query1 ]]  ·  Formatted SQL"), "{s_chip}");
    dump_buf(&mut r, "03_ai_chat_sql_chip_and_hover");

    // ✦ Ask AI selection pill collapses selected SQL into `[[ query1 ]]`!
    r.app.focus = Focus::Editor;
    {
        let q = r.app.q().unwrap();
        q.ed.set("SELECT user_id, COUNT(*) AS n\nFROM acme.analytics.orders\nGROUP BY 1");
        q.ed.select_all();
    }
    let _ = r.screen();
    r.click(MouseButton::Left, &Hit::AskSelection);
    assert_eq!(r.app.q().unwrap().ai_thread.input.text.trim(), "[[ query1 ]]");

    // 4. Single-line overlay inputs (Command Palette Ctrl+K) have identical hover & partial selection!
    r.ctrl('k');
    r.app.input(Event::Paste("export csv table".into()));
    let _ = r.screen();
    let pick_inp = r
        .app
        .pointer
        .hits
        .iter()
        .rev()
        .find_map(|(rect, h)| matches!(h, Hit::TextInput(TextInputGeo::Single { .. })).then_some(*rect))
        .expect("expected Hit::TextInput for Command Palette");
    // Hover over picker input: no full-box highlight.
    r.app.input(Event::Mouse(MouseEvent {
        kind: MouseEventKind::Moved,
        column: pick_inp.x + 2,
        row: pick_inp.y,
        modifiers: KeyModifiers::NONE,
    }));
    let _ = r.screen();
    let buf = r.term.backend().buffer();
    assert_eq!((pick_inp.x..pick_inp.right()).filter(|&x| buf[(x, pick_inp.y)].bg == sel_bg).count(), 0);
    // Drag-select `"csv"` (columns 7..10).
    r.app.input(Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: pick_inp.x + 7,
        row: pick_inp.y,
        modifiers: KeyModifiers::NONE,
    }));
    r.app.input(Event::Mouse(MouseEvent {
        kind: MouseEventKind::Drag(MouseButton::Left),
        column: pick_inp.x + 10,
        row: pick_inp.y,
        modifiers: KeyModifiers::NONE,
    }));
    r.app.input(Event::Mouse(MouseEvent {
        kind: MouseEventKind::Up(MouseButton::Left),
        column: pick_inp.x + 10,
        row: pick_inp.y,
        modifiers: KeyModifiers::NONE,
    }));
    let _ = r.screen();
    let buf = r.term.backend().buffer();
    assert_ne!(buf[(pick_inp.x + 1, pick_inp.y)].bg, sel_bg);
    assert_eq!(buf[(pick_inp.x + 8, pick_inp.y)].bg, sel_bg);
    assert_ne!(buf[(pick_inp.x + 12, pick_inp.y)].bg, sel_bg);
    dump_buf(&mut r, "02_picker_partial_selection");
    // Ctrl+C copies selection WITHOUT closing the overlay!
    r.ctrl('c');
    assert!(matches!(r.app.overlay, Some(Overlay::Picker(_))), "Ctrl+C with active selection must copy, not close");
    // Ctrl+X cuts ONLY `"csv"`.
    r.ctrl('x');
    if let Some(Overlay::Picker(p)) = &r.app.overlay {
        assert_eq!(p.input.text, "export  table");
    } else {
        panic!("expected Picker still open after Ctrl+X");
    }
}

#[test]
fn ui_ux_polish_pack_glyphs_markdown_histogram_sticky_cte_and_osc11() {
    // 1. OSC 11 light/dark terminal background parser.
    assert_eq!(crate::ui::theme::parse_osc11_light("\x1b]11;rgb:ffff/ffff/ffff\x07"), Some(true));
    assert_eq!(crate::ui::theme::parse_osc11_light("\x1b]11;rgb:f5f5/f5f5/f0f0\x1b\\"), Some(true));
    assert_eq!(crate::ui::theme::parse_osc11_light("\x1b]11;rgb:0f0f/1111/1717\x07"), Some(false));
    assert_eq!(crate::ui::theme::parse_osc11_light("\x1b]11;rgb:1e/1e/2e\x07"), Some(false));
    assert_eq!(crate::ui::theme::parse_osc11_light("not-an-osc"), None);

    let mut r = Rig::new(136, 36).in_colour();
    let dump_dir = std::env::var("BQX_DUMP_POLISH_SHOTS").ok().map(std::path::PathBuf::from);
    let dump_buf = |r: &mut Rig, name: &str| {
        let Some(dir) = &dump_dir else { return };
        let _ = std::fs::create_dir_all(dir);
        let _ = r.screen();
        let buf = r.term.backend().buffer();
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                let c = &buf[(x, y)];
                let rgb = |col: ratatui::style::Color| match col {
                    ratatui::style::Color::Rgb(r, g, b) => format!("{r},{g},{b}"),
                    _ => "0,0,0".into(),
                };
                let bold = u8::from(c.modifier.contains(ratatui::style::Modifier::BOLD));
                out.push_str(&format!("{}\t{}\t{}\t{}\n", c.symbol().replace('\t', " "), rgb(c.fg), rgb(c.bg), bold));
            }
        }
        let _ = std::fs::write(dir.join(format!("{name}.cells")), out);
    };

    // 2. AI Markdown rendering (`code`, **bold**, bullets) + mouse drag selection in AI transcript.
    r.app.ai.ready = true;
    r.app.ai.ask_ready = true;
    r.app.cfg.ai.enabled = true;
    r.app.open_ai_pane();
    {
        let q = r.app.q().unwrap();
        q.ai_thread.turns.push(super::ai_chat::AiTurn {
            user: "How do I cut the scan cost on clickouts?".into(),
            reply: "Filter on `event_date` to cut scan bytes by **94%**:\n- Replace `DATE(event_ts)` with `event_date`\n- Use `SAFE_DIVIDE` for CTR".into(),
            sql: Some("SELECT event_date, COUNT(*) AS clicks\nFROM acme.events.clickouts\nWHERE event_date >= CURRENT_DATE() - 7\nGROUP BY 1".into()),
            prev_sql: None,
            prev_bytes: Some(420 << 30),
            new_bytes: Some(18 << 20),
            bad: false,
            applied: true,
            thought: Some((1400, "Claude".into(), "Checked partition column event_date.".into())),
            provider: "Claude".into(),
            grounded: vec!["clickouts".into()],
            note: None,
            show_thought: false,
            show_sql: false,
            ..Default::default()
        });
    }
    let s1 = r.screen();
    // Raw markdown delimiters stripped; clean bullet & inline code shown; zero tofu icons.
    assert!(s1.contains("Filter on event_date to cut scan bytes by 94%:"), "{s1}");
    assert!(s1.contains("• Replace DATE(event_ts) with event_date"), "{s1}");
    assert!(!s1.contains("`event_date`") && !s1.contains("**94%**"), "{s1}");
    assert!(!s1.contains('☰') && !s1.contains('⤢') && !s1.contains('⤡'), "{s1}");

    // Drag-select "event_date" directly on the rendered AI transcript!
    let (tr_rect, tr_top) = r
        .app
        .pointer
        .hits
        .iter()
        .find_map(|(rect, h)| match h {
            Hit::AiTranscript { top } => Some((*rect, *top)),
            _ => None,
        })
        .expect("expected Hit::AiTranscript");
    let target_row_idx = r
        .app
        .q()
        .unwrap()
        .ai_thread
        .transcript_lines
        .iter()
        .position(|l| l.contains("Filter on event_date"))
        .expect("expected rendered Filter on event_date row");
    let line_str = r.app.q().unwrap().ai_thread.transcript_lines[target_row_idx].clone();
    let col_start = line_str[..line_str.find("event_date").unwrap()].chars().count();
    let col_end = col_start + "event_date".len();
    let screen_y = tr_rect.y + (target_row_idx - tr_top) as u16;
    r.app.input(Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: tr_rect.x + col_start as u16,
        row: screen_y,
        modifiers: KeyModifiers::NONE,
    }));
    r.app.input(Event::Mouse(MouseEvent {
        kind: MouseEventKind::Drag(MouseButton::Left),
        column: tr_rect.x + col_end as u16,
        row: screen_y,
        modifiers: KeyModifiers::NONE,
    }));
    r.app.input(Event::Mouse(MouseEvent {
        kind: MouseEventKind::Up(MouseButton::Left),
        column: tr_rect.x + col_end as u16,
        row: screen_y,
        modifiers: KeyModifiers::NONE,
    }));
    assert_eq!(r.app.q().unwrap().ai_thread.selected_transcript_text().as_deref(), Some("event_date"));
    let _ = r.screen();
    let sel_bg = r.app.theme.sel;
    assert_eq!(r.term.backend().buffer()[(tr_rect.x + col_start as u16 + 1, screen_y)].bg, sel_bg);
    dump_buf(&mut r, "01_ai_markdown_and_transcript_selection");

    // 3. Binned numeric histogram in Results Profile + grouped Results toolbar with header Full z!
    r.app.set_bottom_view(BottomView::Results);
    let mut f = Frame::new(vec![
        Field::new("country", Ty::String),
        Field::new("revenue", Ty::Float),
    ]);
    for (ctry, rev) in [
        ("US", 128450.5),
        ("JP", 96400.3),
        ("UK", 84210.0),
        ("DE", 61900.2),
        ("CA", 52100.8),
        ("FR", 39200.0),
        ("AU", 24100.1),
    ] {
        f.cols[0].push_str(ctry);
        f.cols[1].push_float(rev);
        f.len += 1;
    }
    let mut sh = Sheet::new("results", Kind::Data, Arc::new(f));
    sh.col = 1; // focus `revenue`
    sh.heatmap = true;
    let tid = r.app.tab().id;
    if let Some(q) = r.app.q() {
        q.grid = Some(Grid::new(sh, None, 7, tid));
        q.state = RunState::Done;
        q.took = 310;
    }
    r.app.layout.show_profile = Some(true);
    let s2 = r.screen();
    let prof = &r.app.q().unwrap().grid.as_ref().unwrap().profile.as_ref().unwrap().1;
    assert!(prof.histogram, "continuous unique floats must bin into a histogram");
    assert_eq!(prof.bins.len(), 6);
    assert!(s2.contains("↗ Full z") && s2.contains("│") && s2.contains("⋯ More"), "{s2}");
    dump_buf(&mut r, "02_results_histogram_and_grouped_toolbar");

    // Narrow width (`64 cols`) surfaces `⋯ +N` overflow indicator cleanly.
    let mut r_narrow = Rig::new(64, 30).in_colour();
    let mut fnarrow = Frame::new(vec![Field::new("x", Ty::Int)]);
    fnarrow.cols[0].push_int(1);
    fnarrow.cols[0].push_int(2);
    fnarrow.len = 2;
    let sh_n = Sheet::new("results", Kind::Data, Arc::new(fnarrow));
    let tid_n = r_narrow.app.tab().id;
    if let Some(q) = r_narrow.app.q() {
        q.grid = Some(Grid::new(sh_n, None, 2, tid_n));
        q.state = RunState::Done;
        q.took = 40;
    }
    let s_narrow = r_narrow.screen();
    assert!(s_narrow.contains("⋯ +"), "expected narrow toolbar overflow count:\n{s_narrow}");

    // 4. Snap-green cost drops + clickable Sticky CTE header when scrolled deep in a long query!
    let mut long_sql = String::from("WITH daily_clicks AS (\n  SELECT\n    event_date,\n    country,\n");
    for i in 1..=22 {
        long_sql.push_str(&format!("    COUNTIF(step = {i}) AS step_{i},\n"));
    }
    long_sql.push_str("    COUNT(*) AS total_clicks\n  FROM `acme-prod.events.clickouts`\n  WHERE event_date >= CURRENT_DATE() - 7\n  GROUP BY 1, 2\n)\nSELECT * FROM daily_clicks ORDER BY total_clicks DESC");
    r.app.focus = Focus::Editor;
    r.app.q().unwrap().ed.set(&long_sql);
    // Prime expensive dry-run ($2.56), then drop to cheap (<$0.001) — must snap straight to green (never flash red!).
    r.dry(420 << 30, vec![]);
    let _ = r.screen();
    r.dry(18 << 20, vec![]);
    let _ = r.screen();
    let cheap_bg = r.colour(" <$0.001 ", true);
    assert_ne!(cheap_bg, r.app.theme.bad, "cost drop into green must never flash red");

    // Scroll deep into `daily_clicks` CTE: sticky header `↳ WITH daily_clicks AS (` appears and clicking jumps to line 1!
    {
        let q = r.app.q().unwrap();
        let line20_off = q.ed.line(20).start;
        q.ed.go(line20_off, false);
        q.ed.top = 12;
    }
    let s3 = r.screen();
    assert!(s3.contains("↳ WITH daily_clicks AS (") && s3.contains("line 1 · click to jump"), "{s3}");
    dump_buf(&mut r, "03_sticky_cte_and_snap_green_cost");

    // Clicking the sticky CTE bar jumps straight back to `daily_clicks` definition on line 0!
    let sticky_hit = r
        .app
        .pointer
        .hits
        .iter()
        .find_map(|(_, h)| matches!(h, Hit::JumpToOffset(_)).then(|| h.clone()))
        .expect("expected clickable Hit::JumpToOffset on sticky CTE header");
    r.click(MouseButton::Left, &sticky_hit);
    let cur = r.app.q().unwrap().ed.cur;
    assert_eq!(r.app.q().unwrap().ed.line_of(cur), 0);
}

#[test]
fn a_cte_header_leads_to_the_statement_under_the_cursor() {
    let mut r = Rig::new(136, 36);
    let one = |n: usize| format!("with daily as (\n  select\n{}    1\n  from shop.orders\n)\nselect * from daily;\n", format!("    {n},\n").repeat(40));
    let sql = one(1) + &one(2);
    r.app.q().unwrap().ed.set(&sql);
    let second = sql.rfind("daily as").unwrap();
    {
        let ed = &mut r.app.q().unwrap().ed;
        ed.cur = second + 200;
        ed.top = ed.line_of(ed.cur) - 2;
    }
    let s = r.screen();
    assert!(s.contains("WITH daily AS (") && s.contains("line 47 · click to jump"), "{s}");
    assert!(r.app.pointer.hits.iter().any(|h| h.1 == Hit::JumpToOffset(second)), "the first statement has a CTE of the same name");
}

#[test]
fn ai_chat_option_ad_user_strip_turn_divider_and_wrapped_markdown() {
    let mut r = Rig::new(136, 36).in_colour();
    let dump_dir = std::env::var("BQX_DUMP_CHAT_AD_SHOTS").ok().map(std::path::PathBuf::from);
    let dump_buf = |r: &mut Rig, name: &str| {
        let Some(dir) = &dump_dir else { return };
        let _ = std::fs::create_dir_all(dir);
        let _ = r.screen();
        let buf = r.term.backend().buffer();
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                let c = &buf[(x, y)];
                let rgb = |col: ratatui::style::Color| match col {
                    ratatui::style::Color::Rgb(r, g, b) => format!("{r},{g},{b}"),
                    _ => "0,0,0".into(),
                };
                let bold = u8::from(c.modifier.contains(ratatui::style::Modifier::BOLD));
                out.push_str(&format!("{}\t{}\t{}\t{}\n", c.symbol().replace('\t', " "), rgb(c.fg), rgb(c.bg), bold));
            }
        }
        let _ = std::fs::write(dir.join(format!("{name}.cells")), out);
    };

    r.app.ai.ready = true;
    r.app.ai.ask_ready = true;
    r.app.cfg.ai.enabled = true;
    r.app.open_ai_pane();
    {
        let q = r.app.q().unwrap();
        q.ai_thread.turns.push(super::ai_chat::AiTurn {
            user: "Can you improve this query [[ query1 ]]".into(),
            reply: "Table `acme-prod.sales.orders_raw` was scanned without pruning, so I switched to `acme-prod.analytics.orders`, replacing `SELECT * with explicit columns, a partition filter on order_date, and deterministic ordering for LIMIT 100`.".into(),
            sql: Some("SELECT order_id, order_date, revenue FROM `acme-prod.analytics.orders` WHERE order_date >= CURRENT_DATE() - 7 ORDER BY order_date DESC LIMIT 100".into()),
            prev_sql: Some("SELECT * FROM `acme-prod.sales.orders_raw` LIMIT 100".into()),
            prev_bytes: Some(420 << 30),
            new_bytes: Some(730 << 10),
            bad: false,
            applied: true,
            thought: Some((600, "Antigravity".into(), "Checked schema and partition column.".into())),
            provider: "Antigravity".into(),
            grounded: vec!["orders".into()],
            note: None,
            show_thought: false,
            show_sql: false,
            ..Default::default()
        });
        q.ai_thread.turns.push(super::ai_chat::AiTurn {
            user: "what do you know about bqx".into(),
            reply: "bqx is an interactive **BigQuery TUI** for safely exploring schemas, authoring queries, and running BigQuery SQL.\n- Automatically pulls real table schemas via free `$0` metadata APIs\n- Validates queries with a `$0` dry-run before running, plus quick CTE previews with `Ctrl+]`".into(),
            sql: None,
            prev_sql: None,
            prev_bytes: None,
            new_bytes: None,
            bad: false,
            applied: false,
            thought: None,
            provider: "Antigravity".into(),
            grounded: vec![],
            note: None,
            show_thought: false,
            show_sql: false,
            ..Default::default()
        });
    }

    // 1. Split-pane view
    let s_split = r.screen();
    assert!(s_split.contains(" YOU ") && s_split.contains("what do you know about bqx"), "{s_split}");
    assert!(s_split.contains("✦ Antigravity"), "{s_split}");
    dump_buf(&mut r, "01_ai_chat_ad_split");

    // 2. Fullscreen AI view: both turns + divider + wrapped inline code with ZERO stray backticks!
    r.app.layout.zoom = true;
    let s_full = r.screen();
    assert!(s_full.contains(" YOU ") && s_full.contains("Can you improve this query [[ query1 ]]"), "{s_full}");
    assert!(s_full.contains("────────"), "expected quiet hairline divider between turns:\n{s_full}");
    assert!(
        s_full.contains("SELECT *")
            && s_full.contains("with explicit columns")
            && s_full.contains("deterministic ordering for LIMIT 100"),
        "{s_full}"
    );
    assert!(!s_full.contains('`'), "wrapped inline code must never leave stray backticks:\n{s_full}");
    assert!(!s_full.contains("**BigQuery TUI**"), "bold markdown delimiters must be stripped:\n{s_full}");
    // Verify user turn strip has `t.raised` fill and `YOU` badge has `t.accent` background.
    let t = r.app.theme;
    assert_eq!(r.colour(" YOU ", true), t.accent);
    // Verify wrapped second line of inline code still has `t.raised` code background!
    assert_eq!(r.colour("deterministic", true), t.raised);
    dump_buf(&mut r, "02_ai_chat_ad_fullscreen");
}

#[test]
fn t1_unified_results_bar_and_interactive_profile_panel() {
    let mut r = Rig::new(136, 36).in_colour();
    let dump_dir = std::env::var("BQX_DUMP_T1_SHOTS").ok().map(std::path::PathBuf::from);
    let dump_buf = |r: &mut Rig, name: &str| {
        let Some(dir) = &dump_dir else { return };
        let _ = std::fs::create_dir_all(dir);
        let _ = r.screen();
        let buf = r.term.backend().buffer();
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                let c = &buf[(x, y)];
                let rgb = |col: ratatui::style::Color| match col {
                    ratatui::style::Color::Rgb(r, g, b) => format!("{r},{g},{b}"),
                    _ => "0,0,0".into(),
                };
                let bold = u8::from(c.modifier.contains(ratatui::style::Modifier::BOLD));
                out.push_str(&format!("{}\t{}\t{}\t{}\n", c.symbol().replace('\t', " "), rgb(c.fg), rgb(c.bg), bold));
            }
        }
        let _ = std::fs::write(dir.join(format!("{name}.cells")), out);
    };

    let mut f = Frame::new(vec![
        Field::new("country", Ty::String),
        Field::new("clicks", Ty::Int),
        Field::new("revenue", Ty::Float),
    ]);
    for (ctry, clk, rev) in [
        ("US", 48200, 128450.5),
        ("JP", 33600, 96400.3),
        ("UK", 29100, 84210.0),
        ("DE", 21400, 61900.2),
        ("CA", 19500, 52100.8),
        ("FR", 14800, 39200.0),
        ("AU", 9200, 24100.1),
    ] {
        f.cols[0].push_str(ctry);
        f.cols[1].push_int(clk);
        f.cols[2].push_float(rev);
        f.len += 1;
    }
    let mut sh = Sheet::new("results", Kind::Data, Arc::new(f));
    sh.col = 2; // focus `revenue`
    sh.heatmap = true;
    let tid = r.app.tab().id;
    if let Some(q) = r.app.q() {
        q.sql = "SELECT country, clicks, revenue FROM acme.sales.daily".into();
        q.grid = Some(Grid::new(sh, None, 7, tid));
        q.state = RunState::Done;
        q.took = 310;
    }
    r.app.focus = Focus::Results;

    // 0. Profile panel is OFF by default so columns get full horizontal width; `Profile i` button toggles it ON!
    let s0 = r.screen();
    assert!(!s0.contains("DISTRIBUTION") && !s0.contains("p50 / p95"), "profile panel must default to OFF:\n{s0}");
    assert!(s0.contains("Profile i"), "expected clickable Profile i toggle on T1 bar:\n{s0}");
    r.click(MouseButton::Left, &Hit::Do(Action::Profile));

    // 1. T1 unified bar + Interactive Profile panel (now toggled ON): single unified row, inline box-plot, p50/p95, clickable distribution!
    let s1 = r.screen();
    let lines: Vec<&str> = s1.lines().collect();
    let res_row = lines.iter().position(|l| l.contains("RESULTS") && l.contains("Filter f")).expect("expected unified T1 row");
    assert!(lines[res_row].contains("Chart t") && lines[res_row].contains("Heat H") && lines[res_row].contains("Profile i") && lines[res_row].contains("Export e") && lines[res_row].contains("⋯ More") && lines[res_row].contains("↗ Full z"), "{}", lines[res_row]);
    assert!(lines[res_row + 1].contains("country") && lines[res_row + 1].contains("revenue"), "expected column headers immediately below T1 row (reclaiming +1 data row):\n{}\n{}", lines[res_row], lines[res_row + 1]);
    assert!(s1.contains("p50 / p95") && s1.contains("├") && s1.contains("●") && s1.contains("◆") && s1.contains("DISTRIBUTION") && s1.contains("click to filter"), "{s1}");
    dump_buf(&mut r, "01_t1_unfiltered_and_profile_boxplot");

    // 2. Click the peak histogram bucket (`24.1k–41.5k`, bin 0 on col 2) -> filters to 2 rows (FR, AU) & reveals progressive context strip!
    r.click(MouseButton::Left, &Hit::ProfileBin(2, 0));
    let s2 = r.screen();
    assert_eq!(r.app.q().unwrap().grid.as_mut().unwrap().top().rows.len(), 2, "expected 2 rows in 24.1k–41.5k bin:\n{s2}");
    assert!(s2.contains("FR") && s2.contains("AU") && !s2.contains("128450.5"), "{s2}");
    assert!(s2.contains("↳ SQL (2) Q") && s2.contains("revenue ≥"), "expected progressive filter + recipe strip:\n{s2}");
    dump_buf(&mut r, "02_t1_after_profile_bin_click_filter");

    // 3. Pressing `u` undoes the bin filter cleanly back to all 7 rows and collapses the context strip!
    r.typed("u");
    let s3 = r.screen();
    assert_eq!(r.app.q().unwrap().grid.as_mut().unwrap().top().rows.len(), 7);
    assert!(!s3.contains("↳ SQL ("), "progressive strip must hide when back to unfiltered:\n{s3}");

    // 4. Focus categorical `country` column (col 0) and click top value bar (`Hit::ProfileBin(0, 0)`) -> filters to 1 row!
    r.app.q().unwrap().grid.as_mut().unwrap().top().col = 0;
    let _ = r.screen();
    r.click(MouseButton::Left, &Hit::ProfileBin(0, 0));
    assert_eq!(r.app.q().unwrap().grid.as_mut().unwrap().top().rows.len(), 1);

    // 5. Pressing `i` toggles the Profile panel cleanly back OFF!
    r.typed("i");
    let s5 = r.screen();
    assert!(!s5.contains("TOP VALUES") && !s5.contains("DISTRIBUTION"), "pressing i must close profile panel:\n{s5}");
}

#[test]
fn schema_sidebar_defaults_off_toggle_collapsible_and_join_keys() {
    let mut r = Rig::new(140, 36).in_colour();
    let dump_dir = std::env::var("BQX_DUMP_SCHEMA_SHOTS").ok().map(std::path::PathBuf::from);
    let dump_buf = |r: &mut Rig, name: &str| {
        let Some(dir) = &dump_dir else { return };
        let _ = std::fs::create_dir_all(dir);
        let _ = r.screen();
        let buf = r.term.backend().buffer();
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                let c = &buf[(x, y)];
                let rgb = |col: ratatui::style::Color| match col {
                    ratatui::style::Color::Rgb(r, g, b) => format!("{r},{g},{b}"),
                    _ => "0,0,0".into(),
                };
                let bold = u8::from(c.modifier.contains(ratatui::style::Modifier::BOLD));
                out.push_str(&format!("{}\t{}\t{}\t{}\n", c.symbol().replace('\t', " "), rgb(c.fg), rgb(c.bg), bold));
            }
        }
        let _ = std::fs::write(dir.join(format!("{name}.cells")), out);
    };

    let t1 = TableRef { project: "p".into(), dataset: "analytics".into(), table: "fct_customer_daily".into() };
    let t2 = TableRef { project: "p".into(), dataset: "analytics".into(), table: "orders".into() };
    r.app.cat.infos.insert(
        t1.clone(),
        Arc::new(TableInfo {
            bytes: 420_000,
            rows: 4_200,
            partition: Some(("order_date".into(), "DAY".into())),
            clustering: vec!["customer_id".into()],
            fields: vec![
                Field::new("order_date", Ty::Date),
                Field::new("customer_id", Ty::String),
                Field::new("count_orders", Ty::Int),
                Field::new("order_total", Ty::Numeric),
                Field::new("amount_paid", Ty::Numeric),
                Field::new("customer_city", Ty::String),
                Field::new("_built_at", Ty::Timestamp),
            ],
            ..Default::default()
        }),
    );
    r.app.cat.infos.insert(
        t2.clone(),
        Arc::new(TableInfo {
            bytes: 1_360_000,
            rows: 18_000,
            partition: Some(("order_date".into(), "DAY".into())),
            clustering: vec![],
            fields: vec![
                Field::new("order_date", Ty::Date),
                Field::new("order_id", Ty::String),
                Field::new("customer_id", Ty::String),
                Field::new("store_id", Ty::String),
                Field::new("channel", Ty::String),
                Field::new("order_status", Ty::String),
                Field::new("subtotal", Ty::Numeric),
                Field::new("tax_paid", Ty::Numeric),
                Field::new("order_total", Ty::Numeric),
                Field::new("payment_method", Ty::String),
                Field::new("is_paid", Ty::Bool),
                Field::new("_built_at", Ty::Timestamp),
            ],
            ..Default::default()
        }),
    );
    r.app.q().unwrap().ed.set("SELECT order_date, *\nFROM analytics.fct_customer_daily d\nLEFT JOIN analytics.orders o USING (customer_id)\nWHERE order_date BETWEEN '2026-12-01' AND '2026-12-31'");
    r.app.layout.split = 62;
    r.app.layout.split_set = true;

    // 1. Default OFF: full-width editor, `Schema (2)` toggle pill visible, NO sidebar rendered!
    let s0 = r.screen();
    assert!(!s0.contains("SCHEMA (2)") && !s0.contains("click to insert"), "Schema sidebar must default to OFF:\n{s0}");
    assert!(s0.contains("Schema (2)"), "expected clickable Schema (2) toggle in Editor header:\n{s0}");

    // 2. Click `Schema (2)` pill -> slides open redesigned Schema sidebar with aligned header,
    //    collapsible `▾` strips, `●` used, `↔` shared join keys, `◷` partition, `◈` cluster, compact types!
    r.click(MouseButton::Left, &Hit::Do(Action::Columns));
    let s1 = r.screen();
    assert!(s1.contains("SCHEMA (2)") && s1.contains("click to insert"), "{s1}");
    assert!(s1.contains("▾ fct_customer_daily") && s1.contains("▾ orders"), "{s1}");
    assert!(s1.contains("● order_date ◷") && s1.contains("↔ order_total"), "expected ● used + ◷ partition + ↔ shared join key:\n{s1}");
    dump_buf(&mut r, "01_schema_sidebar_expanded");

    // 3. Click `▾ fct_customer_daily` header -> collapses to 1-row `▸ fct_customer_daily  7 cols · ...`,
    //    giving all remaining height to `orders`!
    r.click(MouseButton::Left, &Hit::SchemaTable(t1.full()));
    let s2 = r.screen();
    assert!(s2.contains("▸ fct_customer_daily") && s2.contains("7 cols"), "{s2}");
    assert!(s2.contains("payment_method") && s2.contains("is_paid"), "collapsing table 1 should reveal more columns of orders:\n{s2}");
    dump_buf(&mut r, "02_schema_sidebar_collapsed_first");

    // 4. Click `Schema (2)` pill again -> toggles Schema sidebar cleanly back OFF!
    r.click(MouseButton::Left, &Hit::Do(Action::Columns));
    let s3 = r.screen();
    assert!(!s3.contains("SCHEMA (2)"), "clicking Schema toggle must close sidebar:\n{s3}");
}

#[test]
fn a_late_answer_about_the_background_sets_the_theme_and_is_never_typed() {
    for (bytes, light) in [
        ("\x1b]11;rgb:fafa/fafa/fafa\x1b\\", true),
        ("\x1b]11;rgb:FAFA/FAFA/FAFA\x07", true),
        ("\x1b]11;rgba:1010/1212/1818/ffff\x1b\\", false),
    ] {
        let mut r = Rig::new(100, 30);
        assert!(!r.app.background_known());
        let mut answer = theme::Answer::default();
        // Someone types while the answer is on its way.
        for e in typed_events(&format!("sel{bytes}ect")) {
            let mut keys = vec![];
            let light = answer.take(e, &mut keys);
            keys.into_iter().for_each(|e| r.app.update(Msg::Input(e)));
            if light.is_some() {
                r.app.update(Msg::Background(light));
            }
        }
        assert_eq!(r.text(), "select", "{bytes:?}");
        assert_eq!(r.app.theme.is_light(), light, "{bytes:?}");
        assert!(r.app.background_known(), "the next start does not wait");
    }
}

#[test]
fn keys_that_look_like_an_answer_are_not_lost() {
    for typed in ["\x1b]", "\x1b]1", "\x1b]11;x", "\x1b]]11", "\x1b]\x07", "\x1b]11;rgb:\x07", "\x1b]11;11111111111111111111111111111111111111111111111"] {
        let (mut answer, mut keys) = (theme::Answer::default(), vec![]);
        let events = typed_events(typed);
        for e in events.clone() {
            assert_eq!(answer.take(e, &mut keys), None);
        }
        keys.append(&mut answer.release());
        assert_eq!(keys, events, "{typed:?}");
    }
}

#[test]
fn the_background_of_a_terminal_is_remembered_and_leaves_a_chosen_theme_alone() {
    let start = |theme: &str, last: Option<&str>| {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let store = Store::memory().unwrap();
        last.inspect(|l| store.set(&background_key(), l));
        let cfg = Config { theme: theme.into(), ..Default::default() };
        App::new(cfg, store, rt.handle().clone(), std::sync::mpsc::channel().0).unwrap()
    };
    let mut app = start("auto", Some("light"));
    assert!(app.background_known() && app.theme.is_light());
    app.update(Msg::Background(Some(false)));
    assert!(!app.theme.is_light(), "the terminal changed since the last start");
    app.update(Msg::Background(None));
    assert!(!app.theme.is_light() && app.background_known());
    let mut app = start("daylight", None);
    app.update(Msg::Background(Some(false)));
    assert!(app.theme.is_light(), "the user chose this one");
}

#[test]
fn a_start_knows_what_was_spent_today() {
    let dir = tempfile::tempdir().unwrap();
    for queries in [1, HISTORY_HEAD as i64 + 5] {
        let mut store = Store::open(dir.path()).unwrap();
        let items: Vec<_> = (0..queries).map(|i| HistoryItem { sql: format!("select {i}"), project: "p".into(), at: i + 1, ..Default::default() }).collect();
        store.import(&items, &[("job".into(), util::now_ms(), 70 << 30)]).unwrap();
        let mut r = Rig::new(140, 40);
        let (tx, rx) = std::sync::mpsc::channel();
        r.app = App::new(Config { project: Some("p".into()), vim: false, ..Default::default() }, store, r._rt.handle().clone(), tx).unwrap();
        r._rx = rx;
        assert!(r.screen().contains("70.0 GB") && !r.screen().contains("$0 today"), "{}", r.screen());
        r.app.update(Msg::History(Store::history_readonly(&dir.path().join("bqx.db"))));
        assert_eq!((r.app.history.len() as i64, r.app.spend_today), (queries, 70 << 30));
    }
}

#[test]
fn a_long_history_is_completed_after_the_first_frame() {
    let dir = tempfile::tempdir().unwrap();
    let old = "select 'the oldest of all'";
    let mut items: Vec<_> = (0..HISTORY_HEAD as i64 + 500)
        .map(|i| HistoryItem { sql: format!("select {i} from shop.orders"), project: "p".into(), at: i + 10, ..Default::default() })
        .collect();
    items.push(HistoryItem { sql: old.into(), project: "p".into(), at: 1, ..Default::default() });
    items.push(HistoryItem { sql: "select 'a favourite'".into(), project: "p".into(), at: 2, ..Default::default() });
    let mut store = Store::open(dir.path()).unwrap();
    store.import(&items, &[]).unwrap();
    store.star(store.history().unwrap().iter().find(|h| h.sql.contains("favourite")).unwrap().id, true).unwrap();
    let all = store.history().unwrap();

    let start = || {
        let mut r = Rig::new(120, 40);
        let (tx, rx) = std::sync::mpsc::channel();
        let cfg = Config { project: Some("p".into()), vim: false, ..Default::default() };
        r.app = App::new(cfg, Store::open(dir.path()).unwrap(), r._rt.handle().clone(), tx).unwrap();
        r._rx = rx;
        r
    };
    let mut r = start();
    assert_eq!(r.app.history.len(), HISTORY_HEAD + 1, "the newest, and what is starred however old it is");
    assert_eq!(r.app.history[0].sql, all[0].sql);
    let usage = r.app.cat.usage.clone();
    // The picker is open before the rest is there, and keeps its place.
    r.ctrl('r');
    r.typed("oldest");
    assert!(!r.screen().contains("the oldest of all"));
    r.app.update(Msg::History(Store::history_readonly(&dir.path().join("bqx.db"))));
    assert!(r.screen().contains("the oldest of all"));
    assert_eq!(r.app.history.iter().map(|h| h.id).collect::<Vec<_>>(), all.iter().map(|h| h.id).collect::<Vec<_>>());
    assert_eq!(r.app.cat.usage, usage, "suggestions need only the newest");

    // A run that ends before the rest is there is not lost to an older answer.
    let mut r = start();
    let late = Store::history_readonly(&dir.path().join("bqx.db"));
    r.app.record_run(HistoryItem { sql: "select 'just now'".into(), project: "p".into(), at: 1 << 40, ..Default::default() });
    r.app.update(Msg::History(late));
    assert_eq!((r.app.history.len(), r.app.history[0].sql.as_str()), (all.len() + 1, "select 'just now'"));

    // Nor is a change to an old query that is not there yet, or a forgotten one.
    let mut r = start();
    r.app.record_run(HistoryItem { sql: old.into(), project: "p".into(), at: 1 << 41, ..Default::default() });
    assert_eq!((r.app.history[0].sql.as_str(), r.app.history[0].runs), (old, 2));
    let mut r = start();
    let late = Store::history_readonly(&dir.path().join("bqx.db"));
    r.ctrl('r');
    r.typed("just now");
    r.ctrl('d');
    r.app.update(Msg::History(late));
    assert!(!r.app.history.iter().any(|h| h.sql.contains("just now")) && r.app.history.len() == all.len());
    assert_eq!(r.app.history.iter().map(|h| h.id).collect::<Vec<_>>(), r.app.store.history().unwrap().iter().map(|h| h.id).collect::<Vec<_>>());
}

#[test]
fn a_dashboard_runs_nothing_before_its_price_is_known() {
    let dir = tempfile::tempdir().unwrap();
    let board = |r: &mut Rig| {
        let widget = |id: &str, sql: &str| crate::dashboard::WidgetDef { id: id.into(), title: id.into(), sql: sql.into(), ..Default::default() };
        let def = crate::dashboard::DashboardDef { name: "Sales".into(), project: "p".into(), widgets: vec![widget("w1", "select 1"), widget("w2", "select 2"), widget("w3", "delete from a.b where true")], ..Default::default() };
        let p = dir.path().join("sales.toml");
        crate::dashboard::save_at(&p, &def).unwrap();
        r.app.open_dashboard_path(p);
        r.app.tab().id
    };
    let price = |r: &mut Rig, id: &str, res: Result<u64, &str>| {
        let tab = r.app.tab().id;
        let d = r.app.active_dash().unwrap();
        let i = d.def.widgets.iter().position(|w| w.id == id).unwrap();
        let key = d.widgets[i].dry_key;
        let res = res.map(|bytes| DryRun { bytes, precise: true, statement: if id == "w3" { "DELETE" } else { "SELECT" }.into(), ..Default::default() }).map_err(|e| anyhow::anyhow!("{e}"));
        r.app.update(Msg::DashDry { tab, key, res });
    };
    let running = |r: &mut Rig| {
        let d = r.app.active_dash().unwrap();
        d.def.widgets.iter().zip(&d.widgets).filter(|(_, w)| w.running).map(|(d, _)| d.id.clone()).collect::<Vec<_>>()
    };
    const TIB: u64 = 1 << 40;

    // One widget: `R` waits for its price and for nothing else.
    let mut r = Rig::new(150, 42);
    board(&mut r);
    r.typed("R");
    assert!(running(&mut r).is_empty(), "no price yet");
    price(&mut r, "w2", Ok(10));
    assert!(running(&mut r).is_empty(), "the price of another widget");
    price(&mut r, "w1", Ok(10));
    assert_eq!(running(&mut r), ["w1"]);

    // An expensive one asks first, and only a yes runs it, and only that one.
    let mut r = Rig::new(150, 42);
    board(&mut r);
    price(&mut r, "w1", Ok(TIB));
    price(&mut r, "w2", Ok(TIB));
    r.typed("R");
    assert!(r.screen().contains("Refresh widget?") && running(&mut r).is_empty());
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    price(&mut r, "w3", Ok(0));
    assert!(running(&mut r).is_empty() && r.app.overlay.is_none(), "a no is a no");
    r.typed("R");
    r.key(KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(running(&mut r), ["w1"]);

    // All of them: the last price decides, wherever its card is by then.
    let mut r = Rig::new(150, 42);
    board(&mut r);
    r.typed("r");
    price(&mut r, "w2", Ok(TIB));
    r.typed("}");
    price(&mut r, "w1", Err("Unrecognized name: x"));
    assert!(running(&mut r).is_empty() && r.app.overlay.is_none());
    price(&mut r, "w3", Ok(0));
    assert!(r.screen().contains("Refresh dashboard?"));
    r.key(KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(running(&mut r), ["w2"], "w1 has an error, and w3 writes");
    let errors: Vec<_> = r.app.active_dash().unwrap().widgets.iter().map(|w| w.error.clone().unwrap_or_default()).collect();
    assert!(errors[1].contains("Unrecognized name") && errors[2].contains("read_only_guard"), "{errors:?}");

    // A changed filter takes back a refresh that still waits.
    let mut r = Rig::new(150, 42);
    let tab = board(&mut r);
    r.typed("r");
    r.app.dash_dry_all(tab);
    for w in ["w1", "w2", "w3"] {
        price(&mut r, w, Ok(10));
    }
    assert!(running(&mut r).is_empty());
}

/// Antigravity is in use; Claude, Codex, a paid API and Ollama are ready too.
fn signed_in_rig() -> Rig {
    use crate::ai::{DetectedProvider, Provider, ProviderStatus};
    let mut r = Rig::new(124, 34);
    r.app.cfg.ai.enabled = true;
    r.app.cfg.ai.provider = "antigravity".into();
    r.app.ai.client = crate::ai::Ai::configured("", "antigravity", "", "medium");
    let ready = [Provider::Antigravity, Provider::ClaudeCli, Provider::CodexCli, Provider::OpenAi, Provider::Ollama];
    r.app.ai.detected = ready
        .into_iter()
        .map(|provider| DetectedProvider { provider, status: ProviderStatus::Ready, detail: String::new(), models: vec![] })
        .collect();
    r
}

fn left(name: &str, left: f64) -> crate::ai::Usage {
    let resets = Some(chrono::Local::now().timestamp_millis() + 3 * 3_600_000);
    crate::ai::Usage { limits: vec![crate::ai::Limit::new(name, left, resets)], free: false, credits: false }
}

#[test]
fn a_used_up_provider_offers_the_one_with_most_left() {
    use crate::ai::Provider::{Antigravity, ClaudeCli, CodexCli};
    let mut r = signed_in_rig();
    let codex = crate::ai::Usage { free: true, ..left("month", 0.94) };
    r.app.update(Msg::AiUsage { list: vec![(Antigravity, Some(left("week", 0.0))), (ClaudeCli, Some(left("week", 0.83))), (CodexCli, Some(codex))], all: true });
    let s = r.screen();
    assert!(s.contains("Antigravity 0% left"), "{s}");
    assert!(s.contains("Antigravity is used up until") && s.contains("Claude has 83% left"), "a paid plan comes before a free one:\n{s}");

    // Asking opens the offer; Enter switches and leads on to what was asked for.
    assert!(!r.app.need_ai(Action::Ask));
    let s = r.screen();
    assert!(s.contains("switch") && s.contains("never your query results"), "{s}");
    r.key(KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(r.app.ai.client.provider(), ClaudeCli);
    assert_eq!(r.app.cfg.ai.provider, ClaudeCli.id());
    assert!(r.app.ai.want.is_some(), "the request goes on");
    assert_eq!(r.app.ai.confirmed_remote, r.app.ai_remote_key(), "the offer said what is sent");
}

#[test]
fn whoever_declines_a_switch_may_try_anyway() {
    use crate::ai::Provider::{Antigravity, ClaudeCli};
    let mut r = signed_in_rig();
    r.app.update(Msg::AiUsage { list: vec![(Antigravity, Some(left("week", 0.0))), (ClaudeCli, Some(left("week", 0.5)))], all: true });
    assert!(!r.app.need_ai(Action::Ask));
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    assert!(r.app.overlay.is_none());
    assert!(!r.app.need_ai(Action::Ask));
    let s = r.screen();
    assert!(!s.contains("Claude has 50% left."), "asked once only:\n{s}");
    assert_eq!(r.app.ai.client.provider(), Antigravity);
}

#[test]
fn a_refusal_counts_even_when_the_numbers_look_fine() {
    use crate::ai::Provider::{Antigravity, ClaudeCli};
    let mut r = signed_in_rig();
    r.app.ai_failed("network is down");
    r.app.update(Msg::AiUsage { list: vec![(Antigravity, Some(left("5 hours", 0.6))), (ClaudeCli, Some(left("week", 0.5)))], all: true });
    assert!(r.app.overlay.is_none(), "another error is no reason to switch");
    r.app.ai_failed("429: you have hit your usage limit");
    r.app.update(Msg::AiUsage { list: vec![(Antigravity, Some(left("5 hours", 0.6)))], all: true });
    let s = r.screen();
    assert!(s.contains("Antigravity has reached a limit") && s.contains("Claude has 50% left"), "{s}");
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    r.app.update(Msg::AiUsage { list: vec![(Antigravity, Some(left("5 hours", 0.6)))], all: true });
    assert!(r.app.overlay.is_none(), "one refusal, one offer");
}

#[test]
fn nobody_is_sent_to_a_provider_that_costs_by_the_request() {
    use crate::ai::Provider::{Antigravity, ClaudeCli, Ollama};
    let mut r = signed_in_rig();
    let list = || vec![(Antigravity, Some(left("week", 0.0))), (ClaudeCli, Some(left("week", 0.02)))];
    r.app.update(Msg::AiUsage { list: list(), all: true });
    assert_eq!(r.app.better_ai().map(|b| b.0), Some(Ollama));
    r.app.ai.detected.retain(|d| d.provider != Ollama);
    assert!(r.app.better_ai().is_none());
    r.app.need_ai(Action::Ask);
    let s = r.screen();
    assert!(!s.contains("is used up until") || !s.contains(" switch "), "{s}");
}

#[test]
fn ctrl_bracket_previews_the_cte_under_the_cursor() {
    // Terminals without the kitty protocol send Ctrl+] as the byte 0x1d, read as Ctrl+5.
    for c in [']', '5'] {
        let mut r = Rig::new(124, 34);
        r.typed("with a as (select 1 as id) select * from a");
        r.app.q().unwrap().ed.cur = 14;
        r.ctrl(c);
        assert_eq!(r.app.q().unwrap().cte_override.as_ref().map(|(n, _)| n.as_str()), Some("a"), "Ctrl+{c}");
    }
}

/// Rows by kind and day, in no order.
fn kinds() -> Frame {
    let mut f = Frame::new(vec![Field::new("data_type", Ty::String), Field::new("day", Ty::Date), Field::new("n", Ty::Int)]);
    for (n, (kind, day)) in [("text", 2), ("date", 1), ("text", 3), ("date", 3), ("text", 1), ("date", 2)].into_iter().enumerate() {
        f.cols[0].push_str(kind);
        f.cols[1].push_str(&format!("2026-12-0{day}"));
        f.cols[2].push_int(n as i64);
        f.len += 1;
    }
    f
}

fn with_kinds() -> Rig {
    let mut r = Rig::with_rows(1);
    let tab = r.app.tab().id;
    r.app.q().unwrap().grid = Some(Grid::new(Sheet::new("results", Kind::Data, Arc::new(kinds())), None, 6, tab));
    r.app.focus = Focus::Results;
    r
}

#[test]
fn sorts_by_several_columns_in_the_order_they_were_picked() {
    let mut r = with_kinds();
    let add = |r: &mut Rig, c| r.key(KeyCode::Char(c), KeyModifiers::ALT);
    let order = |r: &mut Rig| r.app.grid().unwrap().top().rows.clone();
    r.typed("s");
    assert_eq!(order(&mut r), [1, 3, 5, 0, 2, 4], "by kind; equal rows stay in their order");
    r.typed("l");
    add(&mut r, 's');
    assert_eq!(order(&mut r), [1, 5, 3, 4, 0, 2], "then by day");
    let s = r.screen();
    assert!(s.contains("data_type▲1") && s.contains("day ▲2"), "{s}");
    // The other key turns the second column round. The first keeps its place.
    add(&mut r, 'S');
    assert_eq!(order(&mut r), [3, 5, 1, 2, 0, 4]);
    assert!(r.screen().contains("▼2"));
    r.typed("h");
    add(&mut r, 'S');
    assert_eq!(order(&mut r), [2, 0, 4, 3, 5, 1], "turning the first round leaves it first");
    // The same key again takes a column out, and the others close ranks.
    add(&mut r, 'S');
    assert_eq!(r.app.grid().unwrap().top().sorts, [(1, true)]);
    r.typed("l");
    add(&mut r, 'S');
    assert_eq!(order(&mut r), [0, 1, 2, 3, 4, 5], "nothing is sorted any more");
    // `u` takes back all of them at once.
    r.typed("sh");
    add(&mut r, 'S');
    assert_eq!(r.app.grid().unwrap().top().sorts, [(1, false), (0, true)]);
    r.typed("u");
    assert!(r.app.grid().unwrap().top().sorts.is_empty());
    // `s` and `S` alone sort by one column, whatever was sorted before. Again: off.
    add(&mut r, 's');
    r.typed("l");
    add(&mut r, 's');
    r.typed("s");
    assert_eq!(r.app.grid().unwrap().top().sorts, [(1, false)]);
    r.typed("S");
    assert_eq!(r.app.grid().unwrap().top().sorts, [(1, true)]);
    r.typed("S");
    assert!(r.app.grid().unwrap().top().sorts.is_empty());
    // The same two keys from a terminal with the kitty protocol, and from a Mac where Option types.
    for (asc, desc, m) in [('s', 's', KeyModifiers::ALT), ('ß', 'Í', KeyModifiers::NONE)] {
        r.typed("hs");
        r.typed("l");
        r.key(KeyCode::Char(asc), m);
        assert_eq!(r.app.grid().unwrap().top().sorts, [(0, false), (1, false)]);
        r.key(KeyCode::Char(desc), if m.is_empty() { m } else { m | KeyModifiers::SHIFT });
        assert_eq!(r.app.grid().unwrap().top().sorts, [(0, false), (1, true)]);
        r.typed("u");
    }
    // A click sorts by one column: ascending, descending, off. With a key held down the others stay.
    let click = |r: &mut Rig, col, modifiers| {
        r.screen();
        let head = r.app.pointer.hits.iter().find(|h| h.1 == Hit::GridHead(col)).unwrap().0;
        r.app.pointer = Default::default();
        r.screen();
        r.app.input(Event::Mouse(MouseEvent { kind: MouseEventKind::Down(MouseButton::Left), column: head.x + 1, row: head.y, modifiers }));
        r.app.grid().unwrap().top().sorts.clone()
    };
    let none = KeyModifiers::NONE;
    assert_eq!(click(&mut r, 0, none), [(0, false)]);
    assert_eq!(click(&mut r, 0, none), [(0, true)]);
    assert_eq!(click(&mut r, 1, KeyModifiers::ALT), [(0, true), (1, false)]);
    assert_eq!(click(&mut r, 1, KeyModifiers::ALT), [(0, true), (1, true)]);
    assert_eq!(click(&mut r, 1, none), [(1, false)]);
    assert_eq!(click(&mut r, 1, none), [(1, true)]);
    assert!(click(&mut r, 1, none).is_empty());
}

#[test]
fn a_sort_in_bigquery_remembers_its_columns() {
    let mut r = Rig::huge();
    r.typed("ls\n");
    r.price("select 1", 5);
    r.sliced(rows(0, 500), 2_000_000_000);
    let g = r.app.grid().unwrap();
    g.loading = false;
    assert_eq!(g.top().sorts, [(1, false)], "the rows came sorted by city");
    assert_eq!(g.remote.as_ref().unwrap().order, ["`city`"]);
    r.typed("h");
    r.key(KeyCode::Char('s'), KeyModifiers::ALT);
    assert!(r.screen().contains("city ↑, id ↑"), "the choice names both");
    r.typed("\n");
    r.price("select 2", 5);
    r.sliced(rows(0, 500), 2_000_000_000);
    let g = r.app.grid().unwrap();
    g.loading = false;
    assert_eq!(g.remote.as_ref().unwrap().order, ["`city`", "`id`"]);
    assert_eq!(g.top().sorts, [(1, false), (0, false)]);
    // Taking the first one out leaves the second.
    r.typed("l");
    r.key(KeyCode::Char('s'), KeyModifiers::ALT);
    r.typed("\n");
    r.price("select 3", 5);
    r.sliced(rows(0, 500), 2_000_000_000);
    assert_eq!(r.app.grid().unwrap().remote.as_ref().unwrap().order, ["`id`"]);
}

/// A model that gives these answers one after the other, next to a BigQuery
/// with one table of two rows. Every query scans `bytes`. Returns what was sent.
type Heard = Arc<std::sync::Mutex<Vec<(String, String, String)>>>;
fn agent_rig(bytes: u64, replies: Vec<&'static str>) -> (Rig, Heard) {
    let mut r = Rig::new(150, 44);
    let turn = std::sync::atomic::AtomicUsize::new(0);
    let (base, heard) = r._rt.block_on(crate::bq::client::tests::spawn_mock(move |_, req, _, body| {
        let ok = |b: String| (200, vec![], b);
        if req.contains("/api/chat") {
            let n = turn.fetch_add(1, std::sync::atomic::Ordering::SeqCst).min(replies.len() - 1);
            return ok(format!("{}\n", serde_json::json!({"message": {"content": replies[n]}, "done": true, "prompt_eval_count": 1000, "eval_count": 200})));
        }
        let job = r#""jobReference":{"projectId":"p","jobId":"j1","location":"EU"}"#;
        if body.contains("\"dryRun\":true") {
            return ok(format!(r#"{{"statistics":{{"totalBytesProcessed":"{bytes}","query":{{"totalBytesProcessed":"{bytes}","totalBytesProcessedAccuracy":"PRECISE","statementType":"SELECT"}}}}}}"#));
        }
        if req.starts_with("POST") && req.contains("/queries") || req.contains("/queries/j1") {
            return ok(format!(r#"{{"jobComplete":true,{job},"schema":{{"fields":[{{"name":"city","type":"STRING"}},{{"name":"n","type":"INT64"}}]}},"rows":[{{"f":[{{"v":"Atlantis"}},{{"v":"7"}}]}},{{"f":[{{"v":"Oslo"}},{{"v":"3"}}]}}],"totalRows":"2"}}"#));
        }
        if req.contains("/tables/refunds") {
            return ok(r#"{"tableReference":{"projectId":"p","datasetId":"shop","tableId":"refunds"},"type":"TABLE","schema":{"fields":[{"name":"id","type":"INTEGER"}]}}"#.into());
        }
        if req.contains("/jobs/j1") {
            return ok(format!(r#"{{{job},"status":{{"state":"DONE"}},"statistics":{{"creationTime":"{}","query":{{"statementType":"SELECT","totalBytesBilled":"{bytes}"}}}}}}"#, crate::util::now_ms()));
        }
        ok("{}".into())
    }));
    r.app.bq = crate::bq::Client::with_mock(&base, vec!["tok"], 1);
    r.app.ai.client = crate::ai::Ai::new(&base);
    r.app.ai.ask_ready = true;
    r.app.q().unwrap().bottom = BottomView::Ai;
    r.app.focus = Focus::Results;
    (r, heard)
}

/// All that the model was sent.
fn told(h: &Heard) -> Vec<String> {
    h.lock().unwrap().iter().filter(|x| x.0.contains("/api/chat")).map(|x| x.2.clone()).collect()
}

const LOOK: &str = "Let me check.\n```bqx\n{\"do\":\"run\",\"why\":\"Orders by city\",\"sql\":\"select city, count(*) as n from shop.orders group by 1\",\"as\":\"a\"}\n{\"do\":\"count\",\"why\":\"Look for duplicates\",\"of\":\"a\",\"by\":\"city\"}\n```";
const FOUND: &str = "Atlantis has the most orders: 7.\n```sql\nselect city from shop.orders\n```";

#[test]
fn the_ai_looks_at_data_only_when_allowed() {
    // Off, which is the default: no tools are offered, and an answer from the
    // time when it was on stays here.
    let (mut r, heard) = agent_rig(20 << 20, vec!["Hello"]);
    assert!(!r.app.cfg.ai.read_results);
    let old = AiAct { what: "query".into(), ..Default::default() };
    r.app.q().unwrap().ai_thread.turns.push(crate::app::ai_chat::AiTurn { user: "top city?".into(), reply: "Atlantis".into(), steps: vec![old], ..Default::default() });
    r.typed("why?\n");
    wait_for(&mut r, |a| a.ai.work.is_none());
    let sent = told(&heard);
    assert!(sent.len() == 1 && !sent[0].contains("```bqx") && !sent[0].contains("Atlantis"), "{sent:?}");

    // On: it runs, looks, answers, and everything it did can be read.
    let (mut r, heard) = agent_rig(20 << 20, vec![LOOK, FOUND]);
    r.app.cfg.ai.read_results = true;
    r.typed("top city?\n");
    wait_for(&mut r, |a| a.ai.work.is_none());
    let sent = told(&heard);
    assert!(sent.len() == 2 && sent[0].contains("```bqx") && sent[1].contains("Atlantis | 7") && sent[1].contains("2 rows in 2 groups"), "{sent:?}");
    let t = r.app.q().unwrap().ai_thread.turns[0].clone();
    assert_eq!((t.steps.len(), t.steps[0].bytes, t.steps[0].out.as_str()), (2, Some(20 << 20), "2 rows"));
    assert_eq!((t.spent.read, t.spent.written), (2000, 400));
    assert_eq!(r.app.spend_today, 20 << 20, "what the AI spends counts as spent");
    assert!(r.text().contains("city") && t.applied);
    assert!(r.app.q().unwrap().ai_thread.to_store_json().contains("Orders by city"));
    let s = r.screen();
    assert!(s.contains("▸ 2 steps") && s.contains("2,400 tokens") && s.contains("Data on"), "{s}");
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    r.typed("s");
    let s = r.screen();
    assert!(s.contains("Orders by city · query") && s.contains("2 rows · 20.0 MB") && s.contains("count a by city"), "{s}");

    // A step opens in a tab of its own, and the chat stays as it was.
    r.click(MouseButton::Left, &Hit::AiAct(Some(0), 0));
    assert!(r.app.tabs.len() == 2 && r.text().to_lowercase().contains("group by"), "{}", r.text());
    assert_eq!(r.app.tab().title, "AI step 1");
}

#[test]
fn a_step_opens_with_the_result_the_ai_got() {
    let ran = |h: &Heard| h.lock().unwrap().iter().filter(|x| x.0.starts_with("POST") && x.0.contains("/queries") && !x.2.contains("\"dryRun\":true")).count();
    let read = |h: &Heard| h.lock().unwrap().iter().filter(|x| x.0.starts_with("GET") && x.0.contains("/queries/j1")).count();
    let (mut r, heard) = agent_rig(20 << 20, vec![LOOK, FOUND]);
    r.app.cfg.ai.read_results = true;
    r.typed("top city?\n");
    wait_for(&mut r, |a| a.ai.work.is_none());
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    r.typed("so");
    assert!(r.app.tab().title == "AI step 1" && r.app.focus == Focus::Editor);
    let s = r.screen();
    assert!(s.contains("group by 1") && s.contains("Atlantis") && s.contains("Oslo") && s.contains("nothing ran again"), "{s}");
    assert_eq!((ran(&heard), read(&heard)), (1, 0), "the rows were here");
    // It is a result like any other, and there is nothing to give back yet.
    wait_for(&mut r, |a| a.q().unwrap().job.is_some());
    assert_eq!(r.app.spend_today, 20 << 20, "it is not paid twice");
    assert!(!r.app.step_changed() && r.app.grid().unwrap().total == 2);

    // After a restart the rows are gone, but BigQuery still has them.
    let chat = r.app.tabs.iter().position(|t| t.title != "AI step 1").unwrap();
    let kept = crate::app::ai_chat::AiThread::from_store_json(&match &r.app.tabs[chat].kind {
        TabKind::Query(q) => q.ai_thread.to_store_json(),
        _ => unreachable!(),
    });
    let json = kept.to_store_json();
    assert!(!json.contains("Atlantis\""), "rows are not stored: {json}");
    r.app.tabs.retain(|t| t.title != "AI step 1");
    r.app.active = 0;
    r.app.q().unwrap().ai_thread = kept;
    r.app.ai.rows.clear();
    r.app.open_ai_act(Some(0), 0);
    assert!(r.app.q().unwrap().grid.is_none());
    wait_for(&mut r, |a| a.q().unwrap().grid.is_some());
    assert!(r.screen().contains("Atlantis"));
    assert_eq!((ran(&heard), read(&heard)), (1, 1));

    // A late answer does not replace what the user has typed since.
    r.app.tabs.retain(|t| t.title != "AI step 1");
    r.app.active = 0;
    r.app.open_ai_act(Some(0), 0);
    let q = r.app.q().unwrap();
    q.ed.replace(0..6, "SELECT distinct");
    r.app.after_input();
    let end = Instant::now() + Duration::from_millis(300);
    while Instant::now() < end {
        if let Ok(m) = r._rx.recv_timeout(Duration::from_millis(20)) {
            r.app.update(m);
        }
    }
    assert!(read(&heard) == 2 && r.app.q().unwrap().grid.is_none());

    // One that BigQuery has dropped says what to do.
    let act = crate::app::state::AiAct { job: Some(JobId::default()), ..Default::default() };
    let q = r.app.q().unwrap();
    let end = q.ed.text().len();
    let sql = q.step.as_ref().unwrap().sql.clone();
    q.ed.replace(0..end, &sql);
    let (tab, run) = (r.app.tab().id, r.app.q().unwrap().run_id);
    r.app.update(Msg::AiStepRows { tab, run, act: Box::new(act), res: Err(anyhow::anyhow!("Not found: Table")) });
    assert!(r.screen().contains("run the query to see it"));
}

#[test]
fn a_step_opened_while_it_runs_gets_its_result_later() {
    let (mut r, heard) = agent_rig(3 << 30, vec![LOOK, FOUND]);
    r.app.cfg.ai.read_results = true;
    r.typed("top city?\n");
    wait_for(&mut r, |a| a.ai.work.as_ref().is_some_and(|w| w.ask.is_some()));
    r.app.open_ai_act(None, 0);
    let s = r.screen();
    assert!(r.app.q().unwrap().grid.is_none() && s.contains("as soon as the AI has it"), "{s}");
    r.app.answer_ai(crate::app::ai_data::Allow::Once);
    wait_for(&mut r, |a| a.ai.work.is_none());
    assert_eq!(r.app.tab().title, "AI step 1");
    assert!(r.screen().contains("Atlantis"));
    assert!(!heard.lock().unwrap().iter().any(|x| x.0.starts_with("GET") && x.0.contains("/queries/j1")));
}

#[test]
fn the_ai_asks_before_it_goes_over_the_budget() {
    let (mut r, heard) = agent_rig(3 << 30, vec![LOOK, FOUND]);
    r.app.cfg.ai.read_results = true;
    let ran = |h: &Heard| h.lock().unwrap().iter().filter(|x| x.0.starts_with("POST") && x.0.contains("/queries")).count();
    r.typed("top city?\n");
    wait_for(&mut r, |a| a.ai.work.as_ref().is_some_and(|w| w.ask.is_some()));
    assert_eq!(ran(&heard), 0, "nothing runs before the answer");
    let s = r.screen();
    assert!(s.contains("over the budget of 1.0 GB per question") && s.contains(" y  Yes ") && s.contains("Data on"), "{s}");
    // Someone who is just writing did not say yes.
    r.typed("a");
    assert!(r.app.ai.work.as_ref().unwrap().ask.is_some());
    assert_eq!(r.app.q().unwrap().ai_thread.input.text, "a");
    r.key(KeyCode::Backspace, KeyModifiers::NONE);
    r.app.ai.work.as_mut().unwrap().ask.as_mut().unwrap().since -= Duration::from_secs(1);
    r.typed("n");
    wait_for(&mut r, |a| a.ai.work.is_none());
    assert_eq!(ran(&heard), 0);
    assert!(told(&heard)[1].contains("did not allow this query because of its cost"));

    // Yes runs it, without the budget as a limit.
    let (mut r, heard) = agent_rig(3 << 30, vec![LOOK, FOUND]);
    r.app.cfg.ai.read_results = true;
    r.typed("top city?\n");
    wait_for(&mut r, |a| a.ai.work.as_ref().is_some_and(|w| w.ask.is_some()));
    r.click(MouseButton::Left, &Hit::AiAllow(crate::app::ai_data::Allow::Once));
    wait_for(&mut r, |a| a.ai.work.is_none());
    assert_eq!(ran(&heard), 1);

    // Within the budget BigQuery holds it to what is left.
    let (mut r, heard) = agent_rig(20 << 20, vec![LOOK, FOUND]);
    r.app.cfg.ai.read_results = true;
    r.typed("top city?\n");
    wait_for(&mut r, |a| a.ai.work.is_none());
    assert!(heard.lock().unwrap().iter().any(|x| x.2.contains(&format!("\"maximumBytesBilled\":\"{}\"", 1u64 << 30))));
}

#[test]
fn words_reach_the_ai_while_it_works_and_its_steps_survive_a_stop() {
    let (mut r, heard) = agent_rig(3 << 30, vec![LOOK, FOUND]);
    r.app.cfg.ai.read_results = true;
    r.typed("top city?\n");
    wait_for(&mut r, |a| a.ai.work.as_ref().is_some_and(|w| w.ask.is_some()));
    r.typed("ignore test users\n");
    assert!(r.screen().contains("+ ignore test users"));
    r.app.answer_ai(crate::app::ai_data::Allow::No);
    wait_for(&mut r, |a| a.ai.work.is_none());
    assert!(told(&heard)[1].contains("The user adds while you work: ignore test users"));
    assert_eq!(r.app.q().unwrap().ai_thread.turns[0].user, "top city?\n+ ignore test users");

    let (mut r, _heard) = agent_rig(3 << 30, vec![LOOK, FOUND]);
    r.app.cfg.ai.read_results = true;
    r.typed("top city?\n");
    wait_for(&mut r, |a| a.ai.work.as_ref().is_some_and(|w| w.ask.is_some()));
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    let t = r.app.q().unwrap().ai_thread.turns[0].clone();
    assert_eq!((t.user.as_str(), t.steps.len(), t.steps[0].out.as_str()), ("top city?", 1, "stopped"));
    assert!(r.screen().contains("Stopped before an answer"));

    // A job that starts just as it is stopped is cancelled.
    r.app.update(Msg::AiJob { id: 1, job: Some(JobId { project: "p".into(), id: "late".into(), location: "EU".into() }) });
    wait_for(&mut r, |a| a.toast.as_ref().is_some_and(|t| t.text.contains("Cancel requested")));
}

#[test]
fn rows_need_an_approval_of_their_own() {
    let mut r = Rig::new(130, 40);
    r.app.cfg.ai.provider = "claude".into();
    r.app.ai.client = crate::ai::Ai::configured("", "claude", "", "medium");
    r.app.ai.ask_ready = true;
    r.app.ai.confirmed_remote = r.app.ai_remote_key();
    assert!(r.app.ai_approved(true));
    // Turned on in the settings: schemas may still go, rows wait for a yes.
    r.app.cfg.ai.read_results = true;
    assert!(r.app.ai_approved(false) && !r.app.ai_approved(true));
    r.app.ask_thread("x", "x");
    let s = r.screen();
    assert!(r.app.ai.work.is_none() && s.contains("It gets table names") && s.contains("prompt & result rows to Claude?"), "{s}");
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    r.app.cfg.ai.read_results = false;
    // The command says what it means before it does it.
    r.app.act(Action::AiData);
    assert!(!r.app.cfg.ai.read_results);
    let s = r.screen();
    assert!(s.contains("Let Claude read query results?") && s.contains("then it asks"), "{s}");
    r.key(KeyCode::Enter, KeyModifiers::NONE);
    assert!(r.app.cfg.ai.read_results && r.app.ai_approved(true));
    // The dialog of the providers does not promise more than is true.
    for (on, want) in [(true, "your prompt & rows of results"), (false, "never result rows"), (true, "& rows of results")] {
        r.app.cfg.ai.read_results = on;
        r.app.act(Action::AiProvider);
        let s = r.screen();
        assert!(s.contains(want), "{s}");
        r.app.overlay = None;
    }
    r.app.act(Action::AiData);
    assert!(!r.app.cfg.ai.read_results && r.app.ai_approved(true));
}

#[test]
fn a_file_can_be_asked_about() {
    let (mut r, heard) = agent_rig(0, vec!["```bqx\n{\"do\":\"count\",\"of\":\"screen\",\"by\":\"city\"}\n```", "Two cities."]);
    r.app.cfg.ai.read_results = true;
    let frame = crate::grid::sheet::tests::sample().frame;
    let id = r.app.tab().id + 1000;
    r.app.tabs.push(Tab { id, title: "towns.csv".into(), kind: TabKind::File(Box::new(Grid::new(crate::grid::sheet::Sheet::new("towns", crate::grid::sheet::Kind::Data, frame), None, 4, 9))) });
    r.app.switch(r.app.tabs.len() - 1);
    r.ctrl('l');
    assert_eq!(r.app.tab().title, "AI: towns.csv");
    r.typed("which cities?\n");
    wait_for(&mut r, |a| a.ai.work.is_none());
    let sent = told(&heard);
    assert!(sent[0].contains("4 rows, columns: city STRING") && sent[0].contains("local file towns.csv"), "{}", sent[0]);
    assert!(sent[1].contains("Oslo | 2"), "{}", sent[1]);
}

/// Waits for the price of the query, which comes from a timer.
fn priced(r: &mut Rig) {
    let end = Instant::now() + Duration::from_secs(5);
    while !matches!(r.app.q().unwrap().dry, Dry::Ok(_)) {
        assert!(Instant::now() < end, "no price");
        r.app.tick();
        if let Ok(m) = r._rx.recv_timeout(Duration::from_millis(20)) {
            r.app.update(m);
        }
    }
    r.app.tick();
}

/// Opens the first query the AI made and changes it to one that BigQuery accepts.
fn change_step(r: &mut Rig) {
    let hit = r.app.pointer.hits.iter().find(|(_, h)| matches!(h, Hit::AiAct(..))).map(|(_, h)| h.clone()).expect("a step to open");
    let chat = r.app.active;
    r.click(MouseButton::Left, &hit);
    // Opened again while it is unchanged, it is the same tab.
    let tabs = r.app.tabs.len();
    r.app.switch(chat);
    r.screen();
    r.click(MouseButton::Left, &hit);
    assert_eq!(r.app.tabs.len(), tabs);
    assert!(r.app.tab().title.starts_with("AI step 1") && r.app.focus == Focus::Editor);
    priced(r);
    assert!(!r.app.step_changed() && !r.screen().contains("Go on from this"), "nothing to give back yet");
    let q = r.app.q().unwrap();
    let end = q.ed.text().len();
    q.ed.replace(0..end, "select city, 1 as n from shop.orders limit 5");
    r.app.after_input();
    priced(r);
    let s = r.screen();
    assert!(s.contains("Go on from this with"), "{s}");
}

#[test]
fn the_ai_goes_on_from_a_query_the_user_changed() {
    // After its answer, with the rows of a query the user has run.
    let (mut r, heard) = agent_rig(20 << 20, vec![LOOK, FOUND, "Only five cities now."]);
    r.app.cfg.ai.read_results = true;
    r.typed("top city?\n");
    wait_for(&mut r, |a| a.ai.work.is_none());
    let chat = r.app.tab().id;
    r.app.q().unwrap().ai_thread.turns[0].show_steps = true;
    r.screen();
    change_step(&mut r);
    let step = r.app.tab().id;
    r.app.act(Action::Run);
    wait_for(&mut r, |a| a.q().unwrap().grid.as_ref().is_some_and(|g| !g.loading) && !matches!(a.q().unwrap().state, RunState::Running { .. }));
    r.app.tick();
    let asked = told(&heard).len();
    r.ctrl('n');
    assert_eq!(r.app.tab().id, chat, "the chat shows how it goes on");
    wait_for(&mut r, |a| a.ai.work.is_none());
    let sent = told(&heard)[asked].clone();
    assert!(sent.contains("I changed your query \\\"Orders by city\\\"") && sent.contains("limit 5"), "{sent}");
    assert!(sent.contains("I have run it") && sent.contains("\\\"edit1\\\"") && sent.contains("Atlantis | 7"), "{sent}");
    let t = r.app.q().unwrap().ai_thread.turns.last().unwrap().clone();
    assert_eq!(t.user, "Go on from my version of \"Orders by city\"");
    assert_eq!((t.steps[0].what.as_str(), t.steps[0].out.as_str()), ("Orders by city · your query", "2 rows"));
    assert_eq!(t.reply, "Only five cities now.");
    // It has this version now, so there is nothing to give back.
    r.app.switch(r.app.tabs.iter().position(|t| t.id == step).unwrap());
    assert!(!r.app.step_changed());
    r.app.act(Action::AiStepBack);
    assert!(r.app.ai.work.is_none() && r.screen().contains("Change the query first"));

    // Without data the query goes, but no rows.
    r.app.cfg.ai.read_results = false;
    let q = r.app.q().unwrap();
    q.ed.replace(0..6, "SELECT distinct");
    r.app.after_input();
    let asked = told(&heard).len();
    r.app.act(Action::AiStepBack);
    wait_for(&mut r, |a| a.ai.work.is_none());
    let sent = told(&heard)[asked].clone();
    assert!(sent.contains("distinct city") && !sent.contains("Atlantis") && !sent.contains("I have run it"), "{sent}");
}

#[test]
fn a_changed_query_replaces_the_one_that_waits_for_the_budget() {
    let (mut r, heard) = agent_rig(3 << 30, vec![LOOK, FOUND]);
    r.app.cfg.ai.read_results = true;
    r.typed("top city?\n");
    wait_for(&mut r, |a| a.ai.work.as_ref().is_some_and(|w| w.ask.is_some()));
    let chat = r.app.tab().id;
    r.screen();
    change_step(&mut r);
    r.app.act(Action::AiStepBack);
    assert_eq!(r.app.tab().id, chat);
    wait_for(&mut r, |a| a.ai.work.is_none());
    assert!(!heard.lock().unwrap().iter().any(|x| x.0.starts_with("POST") && x.0.contains("/queries")), "neither version ran");
    let sent = &told(&heard)[1];
    assert!(sent.contains("did not allow this query") && sent.contains("The user adds while you work: I changed your query") && sent.contains("I have not run it"), "{sent}");
    let t = r.app.q().unwrap().ai_thread.turns[0].clone();
    assert_eq!(t.user, "top city?\n+ Go on from my version of \"Orders by city\"");
    assert!(t.steps.iter().any(|s| s.what == "Orders by city · your query" && s.out == "not run yet"), "{:?}", t.steps);

    // What writes, or whose chat is gone, does not go back.
    let step = r.app.tabs.iter().position(|t| t.title.starts_with("AI step")).unwrap();
    r.app.switch(step);
    let q = r.app.q().unwrap();
    let end = q.ed.text().len();
    q.ed.replace(0..end, "delete from shop.orders where true");
    r.app.after_input();
    r.app.act(Action::AiStepBack);
    assert!(r.app.ai.work.is_none() && r.screen().contains("a SELECT only"));
    r.app.tabs.retain(|t| t.id != chat);
    r.app.active = 0;
    r.app.act(Action::AiStepBack);
    assert!(r.app.ai.work.is_none() && r.screen().contains("chat of this step is closed"));
}

fn footer(r: &mut Rig) -> String {
    r.screen().trim_end().lines().last().unwrap().to_string()
}

#[test]
fn queries_of_the_ai_can_be_reached_while_it_works() {
    let (mut r, heard) = agent_rig(3 << 30, vec![LOOK, FOUND]);
    r.app.cfg.ai.read_results = true;
    r.typed("top city?\n");
    wait_for(&mut r, |a| a.ai.work.as_ref().is_some_and(|w| w.ask.is_some()));
    r.app.ai.work.as_mut().unwrap().ask.as_mut().unwrap().since -= Duration::from_secs(1);
    let f = footer(&mut r);
    assert!(f.contains("y yes") && f.contains("↑ open its queries") && f.contains("Esc stop the AI") && !f.contains("browse"), "{f}");
    // The first question has no answer above it, only the query under way.
    r.key(KeyCode::Up, KeyModifiers::NONE);
    let f = footer(&mut r);
    assert!(f.contains("Enter open the query") && r.screen().contains("Enter open"), "{f}");
    // Enter opens it, and is not taken for a yes to its cost.
    let chat = r.app.active;
    r.key(KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(r.app.tab().title, "AI step 1");
    assert!(r.app.ai.work.as_ref().unwrap().ask.is_some());
    assert!(!heard.lock().unwrap().iter().any(|x| x.0.starts_with("POST") && x.0.contains("/queries")));
    // Back in the chat the cursor stays at the query when the answer is there.
    r.app.switch(chat);
    r.app.focus = Focus::Results;
    r.typed("y");
    wait_for(&mut r, |a| a.ai.work.is_none());
    let t = &r.app.q().unwrap().ai_thread;
    assert_eq!((t.on_turn(), t.act, t.turns[0].show_steps), (Some(0), Some(0), true));
    let f = footer(&mut r);
    assert!(f.contains("Enter open the query") && f.contains("Esc editor"), "{f}");
}

#[test]
fn the_chat_names_only_keys_that_work() {
    let (mut r, _heard) = agent_rig(20 << 20, vec![LOOK, FOUND]);
    r.app.cfg.ai.read_results = true;
    r.typed("top city?\n");
    wait_for(&mut r, |a| a.ai.work.is_none());
    // Letters are text now.
    let s = r.screen();
    assert!(s.contains("▸ 2 steps  ") && !s.contains("2 steps s") && !s.contains("SQL d") && footer(&mut r).contains("↑ answers"), "{s}");
    r.key(KeyCode::Up, KeyModifiers::NONE);
    let (s, f) = (r.screen(), footer(&mut r));
    assert!(s.contains("▸ 2 steps s") && s.contains("▸ SQL d"), "{s}");
    assert!(f.contains("s steps") && f.contains("d SQL") && !f.contains("thought") && !f.contains("revert") && !f.contains("a apply"), "{f}");
    // One cursor for answers and queries; the step without a query is skipped.
    r.typed("s");
    r.screen();
    r.typed("j");
    assert_eq!(r.app.q().unwrap().ai_thread.act, Some(0));
    r.typed("jj");
    let t = &r.app.q().unwrap().ai_thread;
    assert!(t.act == Some(0) && !t.typing, "j stops above the prompt");
    r.key(KeyCode::Down, KeyModifiers::NONE);
    r.typed("jo");
    let t = &r.app.q().unwrap().ai_thread;
    assert!(t.typing && t.input.text == "jo", "the arrow goes on into it");
    r.app.q().unwrap().ai_thread.input = Default::default();
    r.key(KeyCode::Up, KeyModifiers::NONE);
    r.key(KeyCode::Up, KeyModifiers::NONE);
    assert_eq!(r.app.q().unwrap().ai_thread.act, None);
    r.key(KeyCode::Down, KeyModifiers::NONE);
    r.key(KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(r.app.tab().title, "AI step 1");
}

#[test]
fn an_answer_offers_the_rows_behind_it() {
    use crate::app::state::{AiAct, Outcome};
    let mut r = Rig::new(120, 40);
    let step = |n: usize, sql: bool, state| AiAct { what: format!("look {n} · query"), sql: sql.then(|| format!("select {n}")), out: format!("{n} rows"), state, job: Some(JobId::default()), ..Default::default() };
    let turn = |steps| crate::app::ai_chat::AiTurn { user: "why?".into(), reply: "Because.".into(), sql: Some("select 1".into()), steps, ..Default::default() };
    let show = |r: &mut Rig, steps| {
        r.app.switch(0);
        let q = r.app.q().unwrap();
        q.bottom = BottomView::Ai;
        q.ai_thread = Default::default();
        q.ai_thread.turns = vec![turn(steps)];
        q.ai_thread.typing = true;
        r.app.focus = Focus::Results;
        r.app.toast = None;
    };
    // One query: its rows are one key away. While typing the letter would be text.
    show(&mut r, vec![step(3, false, Outcome::Good), step(6, true, Outcome::Good), step(7, true, Outcome::Bad)]);
    let s = r.screen();
    assert!(s.contains("▤ 6 rows ") && !s.contains("6 rows o"), "{s}");
    r.key(KeyCode::Up, KeyModifiers::NONE);
    let s = r.screen();
    assert!(s.contains("▤ 6 rows o") && footer(&mut r).contains("o open its rows"), "{s}");
    r.typed("o");
    assert_eq!(r.app.tab().title, "AI step 2");
    // Several: they are listed, the cursor on the last good one, and the chat stays.
    let many = || vec![step(4, true, Outcome::Good), step(5, false, Outcome::Good), step(6, true, Outcome::Good), step(7, true, Outcome::Bad)];
    show(&mut r, many());
    r.key(KeyCode::Up, KeyModifiers::NONE);
    let s = r.screen();
    assert!(s.contains("▤ 2 results o") && footer(&mut r).contains("o choose a result"), "{s}");
    r.typed("o");
    assert_eq!((r.app.active, r.app.q().unwrap().ai_thread.act), (0, Some(2)));
    assert!(r.screen().contains("look 6") && footer(&mut r).contains("Enter open the query"));
    r.typed("k");
    assert_eq!(r.app.q().unwrap().ai_thread.act, Some(0));
    r.typed("\n");
    assert!(r.app.tab().title == "AI step 1" && r.text().contains('4'), "{}", r.text());
    // Twice the same key takes the last one, and a click does what the key does.
    show(&mut r, many());
    r.screen();
    r.click(MouseButton::Left, &Hit::AiTurnFound(0));
    assert_eq!((r.app.active, r.app.q().unwrap().ai_thread.act), (0, Some(2)));
    r.typed("o");
    assert!(r.app.active != 0 && r.text().contains('6'), "the tab it was opened in before");
    // Nothing found, nothing offered.
    show(&mut r, vec![step(5, false, Outcome::Good)]);
    assert!(!r.screen().contains('▤'), "{}", r.screen());
}

#[test]
fn a_long_answer_is_read_with_the_arrows() {
    let mut r = Rig::new(100, 30);
    let turn = |n: usize| crate::app::ai_chat::AiTurn { user: format!("question {n}"), reply: (0..40).map(|i| format!("line {n}.{i}.\n\n")).collect(), ..Default::default() };
    let q = r.app.q().unwrap();
    q.bottom = BottomView::Ai;
    q.ai_thread.turns = vec![turn(1), turn(2)];
    r.app.focus = Focus::Results;
    r.screen();
    r.key(KeyCode::Up, KeyModifiers::NONE);
    let mut seen = std::collections::HashSet::new();
    for _ in 0..200 {
        let s = r.screen();
        seen.extend((1..3).flat_map(|n| (0..40).map(move |i| (n, i))).filter(|(n, i)| s.contains(&format!("line {n}.{i}."))));
        r.key(KeyCode::Up, KeyModifiers::NONE);
    }
    assert_eq!(seen.len(), 80, "nothing is jumped over");
    assert!(r.app.q().unwrap().ai_thread.sel == Some(0) && r.screen().contains("question 1"));
    for _ in 0..200 {
        r.screen();
        r.key(KeyCode::Down, KeyModifiers::NONE);
    }
    let t = &r.app.q().unwrap().ai_thread;
    assert!(t.typing && t.sel == Some(1) && t.scroll_up == 0);
}

#[test]
fn option_keys_of_a_mac_work() {
    let mut r = Rig::new(120, 30);
    r.app.mac = true;
    r.typed("select   1");
    r.app.q().unwrap().ed.cur = 0;
    // What Ghostty and others send for Option+→ and Option+←.
    r.key(KeyCode::Char('f'), KeyModifiers::ALT);
    let ed = &r.app.q().unwrap().ed;
    assert!(ed.text() == "select   1" && ed.cur > 0, "it moves, it does not format");
    r.key(KeyCode::Char('b'), KeyModifiers::ALT);
    assert_eq!(r.app.q().unwrap().ed.cur, 0);
    r.typed("Ω");
    assert!(r.app.layout.zoom && r.app.q().unwrap().ed.text() == "select   1");
    r.typed("Ωƒ");
    assert!(!r.app.layout.zoom && r.app.q().unwrap().ed.text().trim_end() == "select 1", "{:?}", r.app.q().unwrap().ed.text());
    let tabs = r.app.tabs.len();
    r.ctrl('t');
    r.typed("x");
    r.app.close_tab();
    r.typed("†");
    assert_eq!(r.app.tabs.len(), tabs + 1);
    // Text stays text: a unit, and Greek.
    r.typed(" µ λΩπ");
    assert!(r.app.q().unwrap().ed.text().ends_with(" µ λΩπ"));
    // Elsewhere these are letters like any others.
    let mut r = Rig::new(120, 30);
    r.typed("Ωƒ†π");
    assert_eq!(r.app.q().unwrap().ed.text(), "Ωƒ†π");
}

#[test]
fn help_and_finder_know_the_pane() {
    let mut r = Rig::with_rows(20);
    r.ctrl('k');
    let s = r.screen();
    let at = |t: &str| s.find(t).unwrap_or_else(|| panic!("{t}: {s}"));
    assert!(at("Filter column…") < at("Sort by this column, ascending") && at("Sort by this column, descending") < at("Draw a chart"));
    r.app.overlay = None;
    let q = r.app.q().unwrap();
    q.bottom = BottomView::Ai;
    q.ai_thread.turns.push(crate::app::ai_chat::AiTurn { user: "x".into(), reply: "y".into(), sql: Some("select 1".into()), ..Default::default() });
    r.app.focus = Focus::Results;
    r.app.act(Action::Help);
    let s = r.screen();
    assert!(s.contains("AI chat (current pane)") && !s.contains("Grid (current pane)"), "{s}");
    r.app.overlay = None;
    // From the prompt too, where the letter itself would be text.
    r.ctrl('k');
    r.typed("show the sql of this answer\n");
    let t = &r.app.q().unwrap().ai_thread;
    assert!(t.turns[0].show_sql && t.input.text.is_empty());
}

const LEARNED: &str = "Three cities.\n```sql\nselect city from shop.orders\n```\n```note\n{\"about\":\"shop.orders\",\"note\":\"`city` is where the order was packed.\"}\n{\"about\":\"packing rate\",\"note\":\"Packed orders by all orders.\"}\n```";

/// A folder with a note on each of two tables and on a term.
fn some_notes() -> tempfile::TempDir {
    use crate::knowledge::{Fact, Topic, save};
    let dir = tempfile::tempdir().unwrap();
    let note = |about: Topic, note: &str| save(dir.path(), &about, &Fact { note: note.into(), ..Default::default() }, None).unwrap();
    note(Topic::Table(TableRef::new("p", "shop", "orders")), "Test orders have an `id` below 100.");
    note(Topic::Table(TableRef::new("p", "shop", "refunds")), "Refunds arrive a day late.");
    note(Topic::Metric { project: "p".into(), name: "Churn".into() }, "No order for 90 days.");
    dir
}

#[test]
fn a_question_gets_the_notes_that_fit_and_no_others() {
    let dir = some_notes();
    let (mut r, heard) = agent_rig(0, vec!["Fine."]);
    r.app.cfg.knowledge_dir = dir.path().display().to_string();
    r.typed("orders by city\n");
    wait_for(&mut r, |a| a.ai.work.is_none());
    let sent = told(&heard).remove(0);
    assert!(sent.contains("Test orders have an") && !sent.contains("a day late") && !sent.contains("90 days"), "{sent}");
    assert_eq!(r.app.q().unwrap().ai_thread.turns[0].used, ["shop.orders"]);
    let s = r.screen();
    assert!(s.contains("· 1 note"), "{s}");

    // A term brings its own note.
    r.typed("churn of these orders\n");
    wait_for(&mut r, |a| a.ai.work.is_none());
    let sent = told(&heard).pop().unwrap();
    assert!(sent.contains("90 days") && sent.contains("Test orders have an") && !sent.contains("a day late"), "{sent}");

    // Without suggestions the notes are still read, but the AI is not asked for any.
    assert!(sent.contains("```note"));
    r.app.cfg.ai.suggest_notes = false;
    r.typed("orders again\n");
    wait_for(&mut r, |a| a.ai.work.is_none());
    let sent = told(&heard).pop().unwrap();
    assert!(sent.contains("Test orders have an") && !sent.contains("```note"), "{sent}");
}

#[test]
fn what_the_ai_learned_is_kept_only_after_a_yes() {
    let dir = tempfile::tempdir().unwrap();
    let at = |f: &str| std::fs::read_to_string(dir.path().join(f)).unwrap_or_default();
    let (mut r, heard) = agent_rig(0, vec![LEARNED]);
    r.app.cfg.knowledge_dir = dir.path().display().to_string();
    r.typed("orders by city\n");
    wait_for(&mut r, |a| a.ai.work.is_none());
    let s = r.screen();
    assert!(s.contains("Remember about shop.orders?") && s.contains("is where the order was packed") && s.contains(" Save ") && !s.contains("Save m") && s.contains("p/tables/shop/orders.md"), "{s}");
    assert!(!s.contains("\"about\""), "the block itself is not part of the answer: {s}");
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0, "nothing is written before a yes");

    // Letters typed into the prompt say nothing about the note.
    r.typed("m");
    assert_eq!(r.app.q().unwrap().ai_thread.input.text, "m");
    r.key(KeyCode::Backspace, KeyModifiers::NONE);
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    assert!(r.screen().contains(" Save m "));
    r.typed("m");
    wait_for(&mut r, |a| a.toast.as_ref().is_some_and(|t| t.text.contains("Saved to")));
    assert!(at("p/tables/shop/orders.md").contains("- `city` is where the order was packed.") && at("index.md").contains("okf_version"));
    assert!(r.screen().contains("Noted in p/tables/shop/orders.md"));

    // The other one is changed first.
    r.typed("e");
    let s = r.screen();
    assert!(s.contains("Note about packing rate"), "{s}");
    r.typed(" Without tests.");
    r.key(KeyCode::Enter, KeyModifiers::NONE);
    wait_for(&mut r, |a| a.q().unwrap().ai_thread.turns[0].learned.iter().all(|l| l.keep == crate::app::notes::Keep::Saved));
    assert!(at("p/metrics/packing-rate.md").contains("- Packed orders by all orders. Without tests."));

    // What is known already is not proposed again, and the next question has it.
    r.typed("i");
    r.typed("orders again\n");
    wait_for(&mut r, |a| a.ai.work.is_none());
    assert!(told(&heard).pop().unwrap().contains("is where the order was packed"));
    let l = r.app.q().unwrap().ai_thread.turns[1].learned.clone();
    assert!(l.len() == 1 && l[0].topic.name() == "packing rate", "{l:?}");
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    let before = at("p/metrics/packing-rate.md");
    r.click(MouseButton::Left, &Hit::AiNote(1, 0, 'x'));
    assert!(!r.screen().contains("Remember about") && at("p/metrics/packing-rate.md") == before);

    // All of it is still known after a restart.
    let json = r.app.q().unwrap().ai_thread.to_store_json();
    assert!(json.contains("Saved") && json.contains("Skipped"), "{json}");
}

#[test]
fn a_table_the_ai_asks_for_later_brings_its_note() {
    let dir = some_notes();
    let (mut r, heard) = agent_rig(0, vec!["```bqx\n{\"do\":\"schema\",\"of\":\"shop.refunds\"}\n```", "Fine."]);
    r.app.cfg.ai.read_results = true;
    r.app.cfg.knowledge_dir = dir.path().display().to_string();
    r.typed("orders by city\n");
    wait_for(&mut r, |a| a.ai.work.is_none());
    let sent = told(&heard);
    assert!(!sent[0].contains("a day late") && sent[1].contains("a day late"), "{sent:?}");
}

#[test]
fn a_note_that_cannot_be_saved_can_be_tried_again() {
    let (mut r, _heard) = agent_rig(0, vec![LEARNED]);
    r.typed("orders by city\n");
    wait_for(&mut r, |a| a.ai.work.is_none());
    r.key(KeyCode::Esc, KeyModifiers::NONE);
    r.typed("m");
    wait_for(&mut r, |a| a.toast.as_ref().is_some_and(|t| t.text.contains("Note not saved")));
    assert!(r.screen().contains("Remember about shop.orders?"));
}

#[test]
fn notes_are_listed_opened_and_written_by_hand() {
    let dir = some_notes();
    let mut r = Rig::new(130, 40);
    r.app.act(Action::Notes);
    wait_for(&mut r, |a| a.toast.as_ref().is_some_and(|t| t.text.contains("No notes in")));
    r.app.cfg.knowledge_dir = dir.path().display().to_string();
    r.app.act(Action::Notes);
    wait_for(&mut r, |a| a.overlay.is_some());
    let s = r.screen();
    assert!(s.contains("Churn") && s.contains("No order for 90 days") && s.contains("Refunds arrive"), "{s}");
    r.typed("churn\n");
    assert!(r.app.edit_file.take().is_some_and(|p| p.ends_with("p/metrics/churn.md")) && r.app.overlay.is_none());

    // The table of the query at hand comes first.
    r.typed("select * from shop.customers");
    r.app.act(Action::Notes);
    wait_for(&mut r, |a| a.overlay.is_some());
    r.typed("\n");
    assert!(r.screen().contains("Note about shop.customers"));
    r.typed("Guests share `id` 0.\n");
    wait_for(&mut r, |a| a.toast.as_ref().is_some_and(|t| t.text.contains("Saved to")));
    assert!(std::fs::read_to_string(dir.path().join("p/tables/shop/customers.md")).unwrap().contains("- Guests share `id` 0."));
}

#[test]
fn the_logo_shows_where_there_is_room() {
    // Nothing has run yet: the mark stands beside the first keys, and never covers them.
    for (w, h, mark) in [(140, 45, true), (140, 24, false), (70, 45, false)] {
        let mut r = Rig::new(w, h);
        let s = r.screen();
        assert!(s.lines().next().unwrap().starts_with(" bqx "), "{s}");
        assert_eq!(s.contains("██████████▀▄"), mark, "{w}x{h}\n{s}");
        assert!(s.contains("run the statement under the cursor"), "{w}x{h}\n{s}");
    }
}

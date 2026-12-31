//! Dashboards, the AI and the command line.
use super::super::shots::*;
use super::*;
use crate::ai::cost::Spent;
use crate::app::ai_chat::AiChatResult;
use crate::dashboard::{CardWidth, ChartCfg, DashFilter, DashboardDef, WidgetDef, WidgetKind};

/// Marks a moment and prints where the thing meant is: the box around all of
/// `what`, as column, row, width and height in cells, or `area` when given.
fn look(f: &mut Film, name: &str, what: &[&str]) {
    let s = f.r.screen();
    let mut all: Option<(usize, usize, usize, usize)> = None;
    for w in what {
        let (y, l) = s.lines().enumerate().find(|(_, l)| l.contains(w)).unwrap_or_else(|| panic!("no {w:?} at {name}:\n{s}"));
        let x = l[..l.find(w).unwrap()].chars().count();
        let (x2, y2) = (x + w.chars().count(), y + 1);
        all = Some(all.map_or((x, y, x2, y2), |a| (a.0.min(x), a.1.min(y), a.2.max(x2), a.3.max(y2))));
    }
    let a = all.unwrap();
    println!("-- {} {name} at {:.2}: {},{},{},{}\n{s}", f.name, f.now(), a.0, a.1, a.2 - a.0, a.3 - a.1);
    f.mark(name);
}

fn plain(r: &mut Rig, k: KeyCode) {
    r.key(k, KeyModifiers::NONE);
}

const DAYS: usize = 14;
const REGIONS: [(&str, f64, f64); 3] = [("AMER", 23_400.0, 1_190.0), ("EMEA", 17_800.0, 845.0), ("APAC", 12_100.0, 370.0)];

/// Revenue of a region on a day. The tiles add these up, so all widgets agree.
fn revenue(n: usize, day: usize) -> f64 {
    let (_, base, slope) = REGIONS[n];
    base + day as f64 * slope + 2_300.0 * ((day + n) as f64 * std::f64::consts::TAU / 7.0).sin()
}

/// What BigQuery answers for the five widgets, for all regions or one.
fn answers(only: Option<usize>) -> Vec<Frame> {
    let mine: Vec<usize> = (0..REGIONS.len()).filter(|n| only.is_none_or(|o| o == *n)).collect();
    let date = |i: usize| format!("2026-12-{:02}", 17 + i);
    let tile = |name: &str, at: &dyn Fn(usize) -> f64| {
        let mut f = Frame::new(vec![Field::new("day", Ty::Date), Field::new(name, Ty::Float)]);
        for i in 0..DAYS {
            f.cols[0].push_str(&date(i));
            f.cols[1].push_float(at(i));
            f.len += 1;
        }
        f
    };
    let mut lines = Frame::new(vec![Field::new("day", Ty::Date), Field::new("region", Ty::String), Field::new("revenue", Ty::Float)]);
    for i in 0..DAYS {
        for &n in &mine {
            lines.cols[0].push_str(&date(i));
            lines.cols[1].push_str(REGIONS[n].0);
            lines.cols[2].push_float(revenue(n, i));
            lines.len += 1;
        }
    }
    // Errors of each endpoint in each region.
    let list = [("/v2/checkout/confirm", [20, 12, 9]), ("/v2/payments/3ds", [3, 22, 2]), ("/v2/cart/apply-promo", [9, 6, 4]), ("/v2/shipping/quote", [5, 4, 5]), ("/v2/tax/estimate", [6, 2, 1]), ("/v2/orders/status", [2, 2, 1])];
    let mut rows: Vec<(&str, i64)> = list.iter().map(|(e, n)| (*e, mine.iter().map(|&i| n[i]).sum())).collect();
    rows.sort_by_key(|r| -r.1);
    let mut ends = Frame::new(vec![Field::new("endpoint", Ty::String), Field::new("errors", Ty::Int)]);
    for (e, n) in rows {
        ends.cols[0].push_str(e);
        ends.cols[1].push_int(n);
        ends.len += 1;
    }
    let total = |i: usize| mine.iter().map(|&n| revenue(n, i)).sum::<f64>();
    // 3-D Secure fails more often in Europe, so fewer get through there.
    let low = if only == Some(1) { 7.4 } else { 0.0 };
    vec![
        tile("orders", &|i| (total(i) / 46.0 + (i % 3) as f64 * 9.0).round()),
        tile("revenue_usd", &total),
        tile("conversion_pct", &|i| 58.2 - low + i as f64 * 0.41 + (i % 3) as f64 * 0.5),
        lines,
        ends,
    ]
}

/// Prices the widgets, as their dry runs do.
fn dash_priced(r: &mut Rig) {
    let tab = r.app.tab().id;
    let keys: Vec<u64> = r.app.active_dash().unwrap().widgets.iter().map(|w| w.dry_key).collect();
    for key in keys {
        r.app.update(Msg::DashDry { tab, key, res: Ok(DryRun { bytes: 310_000_000, precise: true, statement: "SELECT".into(), ..Default::default() }) });
    }
}

/// `r` runs the widgets, and each answers when it is done.
fn dash_answered(f: &mut Film, only: Option<usize>, gap: f64) {
    f.press("r", |r| r.typed("r"));
    f.hold(0.5);
    let mut frames: Vec<Option<Frame>> = answers(only).into_iter().map(Some).collect();
    let (tab, began) = (f.r.app.tab().id, f.now());
    for i in [0, 2, 1, 4, 3] {
        let run_id = f.r.app.active_dash().unwrap().widgets[i].run_id;
        let frame = frames[i].take().unwrap();
        let total = frame.len as u64;
        let took = ((f.now() - began + 0.5) * 1000.0) as i64;
        f.r.app.update(Msg::DashResult { tab, run_id, took, res: Ok((JobId::default(), FirstPage { frame, total, affected: None })) });
        f.hold(gap);
    }
}

fn board() {
    let dir = tempfile::tempdir().unwrap();
    let mut r = stage(SIZE.0, SIZE.1);
    let filter = |name: &str, all: &[&str]| DashFilter { name: name.into(), ty: "STRING".into(), value: String::new(), options: all.iter().map(|o| (*o).into()).collect(), options_sql: String::new() };
    let widget = |id: &str, title: &str, kind| WidgetDef { id: id.into(), title: title.into(), kind, width: CardWidth::Half, sql: "select 1".into(), ..Default::default() };
    let line = ChartCfg { bars: false, x: "day".into(), y: vec!["revenue".into()], split: Some("region".into()), agg: "sum".into(), grain: "day".into() };
    let def = DashboardDef {
        name: "Checkout Launch".into(),
        project: PROJECT.into(),
        date_range: "14d".into(),
        filters: vec![filter("region", &["AMER", "EMEA", "APAC"]), filter("platform", &["web", "ios", "android"])],
        widgets: vec![
            widget("k1", "Orders", WidgetKind::Tile),
            widget("k2", "Revenue", WidgetKind::Tile),
            widget("k3", "Checkout Conversion", WidgetKind::Tile),
            WidgetDef { chart: Some(line), ..widget("c1", "Daily Revenue by Region", WidgetKind::Chart) },
            widget("t1", "Top Failing Endpoints", WidgetKind::Table),
        ],
    };
    let path = crate::dashboard::save_new(dir.path(), &def).unwrap();
    r.app.cfg.dashboards_dir = dir.path().display().to_string();
    r.app.open_dashboard_path(path);
    dash_priced(&mut r);
    r.app.toast = None;
    let mut f = Film::new("board", r);
    f.hold(0.5);
    dash_answered(&mut f, None, 0.26);
    look(&mut f, "filled", &["Orders", "Daily Revenue by Region", "Top Failing Endpoints"]);
    f.hold(2.0);
    f.press("f", |r| r.typed("f"));
    f.hold(0.45);
    f.press("Tab", |r| plain(r, KeyCode::Tab));
    look(&mut f, "choose", &["AMER", "EMEA", "APAC"]);
    f.hold(0.5);
    f.press("↓", |r| plain(r, KeyCode::Down));
    f.hold(0.25);
    f.press("↓", |r| plain(r, KeyCode::Down));
    f.hold(0.5);
    f.press("Enter", |r| plain(r, KeyCode::Enter));
    f.hold(0.35);
    dash_priced(&mut f.r);
    f.hold(0.5);
    dash_answered(&mut f, Some(1), 0.12);
    look(&mut f, "filtered", &["@region: EMEA"]);
    f.hold(2.8);
    f.save();
}

/// Time passes for the AI, which in truth takes about twice as long.
fn wait(f: &mut Film, secs: f64) {
    for _ in 0..(secs * FPS).round() as usize {
        if let Some(w) = &mut f.r.app.ai.work {
            w.since -= Duration::from_millis(33);
        }
        f.hold(1.0 / FPS);
    }
}

fn ai() {
    const ASK: &str = "Why is Canada higher than in finance's report?";
    const ID: u64 = 1;
    let mut r = ran(SIZE.0, SIZE.1);
    r.app.cfg.ai.read_results = true;
    r.app.ai.confirmed_remote = r.app.ai_remote_key();
    r.app.layout.split = 25;
    let mut f = Film::new("ai", r);
    f.hold(0.7);
    f.press("Ctrl+L", |r| r.ctrl('l'));
    f.hold(0.5);
    f.typed(ASK, 22.0);
    look(&mut f, "asked", &[ASK]);
    f.hold(0.3);
    // What Enter does, without starting the CLI of a provider.
    f.press("Enter", |r| {
        let (tab, q) = (r.app.tab().id, r.app.q().unwrap());
        q.ai_thread.input = Default::default();
        q.ai_thread.pending_user = Some(ASK.into());
        let (version, stmt) = (q.ed.version, q.ed.around().to_string());
        let mut w = AiWork::new(ID, tab, true, "reading tables", version, r._rt.spawn(async {}).abort_handle());
        (w.meter, w.notes, w.stmt) = (Some(r.app.ai.client.metered()), Some(Default::default()), stmt);
        r.app.ai.work = Some(w);
    });
    wait(&mut f, 0.4);
    f.r.app.update(Msg::AiGrounded { id: ID, tables: vec!["orders".into()], has_context: false, notes: 0 });
    f.r.app.update(Msg::AiStep { id: ID, step: "thinking".into(), why: None });
    wait(&mut f, 0.4);
    let fixed = DAILY.replace("AND status = 'paid'\n", "AND status = 'paid'\n  QUALIFY ROW_NUMBER() OVER (PARTITION BY order_id ORDER BY order_date) = 1\n");
    let steps = [
        ("Revenue per country · query", "6 rows", Some(DAILY), 0.75),
        ("Spot odd country names · count orders by country", "6 values", None, 0.3),
        ("Look for repeated orders · count orders by order_id", "48,210 values", None, 0.35),
        ("See one repeated order · rows of orders where order_id 10482", "2 rows", None, 0.3),
        ("Revenue without the repeats · query", "6 rows", Some(fixed.as_str()), 0.75),
    ];
    for (at, (what, out, sql, secs)) in steps.into_iter().enumerate() {
        let act = AiAct { what: what.into(), sql: sql.map(Into::into), state: Outcome::Going, ..Default::default() };
        f.r.app.update(Msg::AiAct { id: ID, at, act: act.clone() });
        look(&mut f, &format!("step{}", at + 1), &[what.split(" · ").next().unwrap()]);
        wait(&mut f, secs);
        let bytes = sql.map(|_| 310_000_000);
        f.r.app.update(Msg::AiAct { id: ID, at, act: AiAct { out: out.into(), bytes, job: sql.map(|_| JobId::default()), ms: 900, state: Outcome::Good, ..act } });
        if let Some(m) = f.r.app.ai.work.as_ref().and_then(|w| w.meter.as_ref()) {
            m.charge(Spent { read: 2_840, written: 180, usd: 0.0042, unpriced: false });
        }
        wait(&mut f, 0.45);
    }
    wait(&mut f, 0.3);
    let reply = "**212 orders are in the table twice**, all from Canada and all on 14 December:\n\n| | Rows | Revenue |\n|---|---:|---:|\n| As the query counts it | 9,212 | $1,050,174 |\n| Each order once | 9,000 | $1,026,000 |\n\nThe query now keeps one row for each `order_id`.";
    let done = AiChatResult {
        user: ASK.into(),
        reply: reply.into(),
        sql: Some(fixed.clone()),
        prev_sql: Some(DAILY.into()),
        prev_bytes: Some(1_340_000_000),
        new_bytes: Some(1_340_000_000),
        grounded: vec!["orders".into()],
        grounded_refs: vec![TableRef::new(PROJECT, "shop", "orders")],
        bad: false,
        note: Default::default(),
        used: vec![],
        doubts: vec![],
        learned: vec![],
    };
    f.r.app.update(Msg::AiChatDone { id: ID, res: Ok(Box::new(done)) });
    // It says what `Applied ✓` says, on top of the prompt.
    f.r.app.toast = None;
    f.shoot();
    look(&mut f, "answer", &["212 orders are in the table twice", "Each order once", "$1,026,000"]);
    f.hold(0.4);
    price(&mut f.r, 1_340_000_000, &["orders"]);
    f.hold(3.5);
    f.save();
}

/// What the real program printed for these commands, unchanged. The two queries
/// were made from generated rows, so they read nothing.
const DIFF: (&str, &str) = (
    "bqx diff old.sql new.sql --fail-on-diff",
    "Diff: old.sql  →  new.sql
Cost: $0 (0 B)  →  $0 (0 B)
Keys: country
Summary: +0 added  -0 removed  ~1 changed  =5 same  (0 B · ~$0)

change\tcountry\torders_a\torders_b\trevenue_a\trevenue_b\trow_count_a\trow_count_b
changed\tCanada\t9212\t9000\t1050174\t1026000\t1\t1
Error: Differences found (+0 -0 ~1)",
);
const JSON: (&str, &str) = (
    "bqx query new.sql --format json | jq -c '.rows[]'",
    r#"{"country":"Germany","orders":9000,"revenue":1017000}
{"country":"Canada","orders":9000,"revenue":1026000}
{"country":"Japan","orders":9000,"revenue":1035000}
{"country":"France","orders":9000,"revenue":1044000}
{"country":"Brazil","orders":9000,"revenue":1053000}
{"country":"United States","orders":9000,"revenue":1008000}"#,
);
/// Tab stops of this terminal, so that the columns of `diff` line up.
const TABS: usize = 14;

/// A shell in the cells and colours of the app.
struct Shell {
    f: Film,
    t: crate::ui::theme::Theme,
    y: usize,
}

type Run = (String, Color, bool);

impl Shell {
    fn style(&mut self, fg: Color, bold: bool) -> usize {
        let hex = |c: Color| if let Color::Rgb(r, g, b) = c { format!("#{r:02x}{g:02x}{b:02x}") } else { "#ffffff".into() };
        let s = format!("{} {} {}", hex(fg), hex(self.t.bg), if bold { "b" } else { "" });
        let next = self.f.styles.len();
        let id = *self.f.index.entry(s.clone()).or_insert(next);
        if id == next {
            self.f.styles.push(s);
        }
        id
    }

    /// Draws lines from row `y` on; the cursor goes to the end of the last one.
    fn draw(&mut self, y: usize, lines: Vec<Vec<Run>>) {
        let mut rows = serde_json::Map::new();
        let mut end = (0, y);
        for (i, mut l) in lines.into_iter().enumerate() {
            let used: usize = l.iter().map(|r| r.0.chars().count()).sum();
            assert!(used <= SIZE.0 as usize, "too wide: {l:?}");
            end = (used, y + i);
            l.push((" ".repeat(SIZE.0 as usize - used), self.t.text, false));
            let mut x = 0;
            let runs: Vec<Value> = l.into_iter().map(|(s, fg, bold)| {
                let run = json!([x, self.style(fg, bold), s]);
                x += s.chars().count();
                run
            }).collect();
            rows.insert((y + i).to_string(), json!(runs));
        }
        self.f.frames.push(json!({"t": self.f.now(), "rows": rows, "cur": [end.0, end.1]}));
    }

    fn hold(&mut self, secs: f64) {
        self.f.n += (secs * FPS).round() as usize;
    }

    fn mark(&mut self, name: &str, h: usize, w: usize) {
        println!("-- cli {name} at {:.2}: 0,{},{w},{h}", self.f.now(), self.y);
        self.f.mark(name);
    }

    fn prompt(&self, typed: &str) -> Vec<Run> {
        vec![("$ ".into(), self.t.accent, true), (typed.into(), self.t.text, false)]
    }

    fn typed(&mut self, n: usize, cmd: &str) {
        self.mark(&format!("cmd{n}"), 1, cmd.chars().count() + 2);
        for (i, c) in cmd.char_indices() {
            self.draw(self.y, vec![self.prompt(&cmd[..i + c.len_utf8()])]);
            self.f.n += 1;
            if i % 14 == 13 {
                self.f.n += 1;
            }
        }
        self.hold(0.25);
        self.f.keys.push(json!([self.f.now(), "Enter"]));
        self.y += 1;
        self.draw(self.y, vec![vec![]]);
    }

    fn answered(&mut self, n: usize, mut lines: Vec<Vec<Run>>) {
        let w = lines.iter().map(|l| l.iter().map(|r| r.0.chars().count()).sum()).max().unwrap();
        let h = lines.len();
        self.mark(&format!("out{n}"), h, w);
        lines.push(self.prompt(""));
        self.draw(self.y, lines);
        self.y += h;
    }
}

/// Colours of jq in a terminal: keys and texts.
fn jq(t: &crate::ui::theme::Theme, l: &str) -> Vec<Run> {
    let parts: Vec<&str> = l.split('"').collect();
    let mut out: Vec<Run> = vec![];
    for (i, p) in parts.iter().enumerate() {
        if i % 2 == 0 {
            out.push(((*p).into(), t.text, false));
        } else {
            let key = parts[i + 1].starts_with(':');
            out.push((format!("\"{p}\""), if key { t.accent } else { t.good }, key));
        }
    }
    out
}

fn cli() {
    let f = Film { r: stage(SIZE.0, SIZE.1), name: "cli", n: 0, styles: vec![], index: HashMap::new(), rows: vec![], cursor: Value::Null, frames: vec![], keys: vec![], marks: vec![] };
    let t = crate::ui::theme::Theme::full("midnight");
    let mut s = Shell { f, t, y: 0 };
    let mut lines = vec![vec![]; SIZE.1 as usize];
    lines.rotate_left(1);
    s.draw(0, lines);
    s.draw(0, vec![s.prompt("")]);
    s.hold(0.4);
    s.typed(1, DIFF.0);
    s.hold(0.7);
    let text = s.t.text;
    let tabbed = |l: &str| {
        let mut out = String::new();
        for (i, c) in l.split('\t').enumerate() {
            let to = i * TABS;
            out += &" ".repeat(to.saturating_sub(out.chars().count()));
            out += c;
        }
        vec![(out, text, false)]
    };
    s.answered(1, DIFF.1.lines().map(tabbed).collect());
    s.hold(1.9);
    s.typed(2, JSON.0);
    s.hold(0.5);
    let rows = JSON.1.lines().map(|l| jq(&s.t, l)).collect();
    s.answered(2, rows);
    s.hold(1.9);
    s.f.save();
}

#[test]
#[ignore = "records scenes for the video"]
fn film_data() {
    record(&[board, ai, cli]);
}

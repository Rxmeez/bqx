//! The pictures of the README: scripts/readme.py. Made-up data, no network.
use super::*;
use crate::ai::{DetectedProvider, Limit, Provider, ProviderStatus, Usage};
use crate::app::ai_chat::AiTurn;
use crate::dashboard::{CardWidth, ChartCfg, DashFilter, DashboardDef, WidgetDef, WidgetKind};
use ratatui::style::{Color, Modifier};
use std::fmt::Write as _;

pub(super) const PROJECT: &str = "acme-analytics";
pub(super) const DAILY: &str = "WITH paid AS (
  SELECT order_date, country, channel, revenue_usd, refunded
  FROM `acme-analytics.shop.orders`
  WHERE order_date >= '2026-12-01'
    AND status = 'paid'
)
SELECT order_date, country, channel,
  COUNT(*) AS orders,
  SUM(revenue_usd) AS revenue,
  AVG(revenue_usd) AS avg_basket,
  COUNTIF(refunded) / COUNT(*) AS refund_rate
FROM paid
GROUP BY 1, 2, 3
ORDER BY order_date, revenue DESC";

/// The screen as text with ANSI colours, for `scripts/readme.py`.
fn save(r: &mut Rig, name: &str) {
    // Fades end, so that the same code always gives the same picture.
    r.screen();
    std::thread::sleep(Duration::from_millis(210));
    r.app.tick();
    let text = r.screen();
    println!("== {name}\n{text}");
    let b = r.term.backend().buffer();
    let mut out = format!("{} {}\n", b.area.width, b.area.height);
    let rgb = |c: Color| if let Color::Rgb(r, g, b) = c { format!("2;{r};{g};{b}") } else { "2;0;0;0".into() };
    for y in 0..b.area.height {
        for x in 0..b.area.width {
            let c = &b[(x, y)];
            let bold = if c.modifier.contains(Modifier::BOLD) { ";1" } else { "" };
            _ = write!(out, "\x1b[{};{}H\x1b[0{bold};38;{};48;{}m{}", y + 1, x + 1, rgb(c.fg), rgb(c.bg), c.symbol());
        }
    }
    let dir = std::env::var("SHOTS").expect("SHOTS is the directory to write to");
    std::fs::write(std::path::Path::new(&dir).join(format!("{name}.ansi")), out).unwrap();
}

pub(super) fn table(id: &str, rows: u64, bytes: u64, clustering: &[&str], fields: &[(&str, Ty)]) -> TableInfo {
    TableInfo {
        r: TableRef::new(PROJECT, "shop", id),
        kind: "TABLE".into(),
        rows,
        bytes,
        partition: fields.iter().any(|f| f.0 == "order_date").then(|| ("order_date".into(), "DAY".into())),
        clustering: clustering.iter().map(|c| (*c).into()).collect(),
        fields: fields.iter().map(|(n, t)| Field::new(n, *t)).collect(),
        ..Default::default()
    }
}

/// Someone at work in a shop's project, signed in everywhere.
pub(super) fn stage(w: u16, h: u16) -> Rig {
    let mut r = Rig::new(w, h).in_colour();
    r.app.project = PROJECT.into();
    r.app.q().unwrap().project = PROJECT.into();
    r.app.cat.projects = vec![PROJECT.into()];
    r.app.cat.infos.clear();
    let orders = [("order_date", Ty::Date), ("order_id", Ty::String), ("customer_id", Ty::String), ("country", Ty::String), ("channel", Ty::String), ("status", Ty::String), ("revenue_usd", Ty::Float), ("refunded", Ty::Bool), ("payload", Ty::Json)];
    let customers = [("customer_id", Ty::String), ("country", Ty::String), ("signed_up", Ty::Timestamp), ("plan", Ty::String), ("lifetime_usd", Ty::Float)];
    for t in [table("orders", 184_220_310, 96 << 30, &["country", "status"], &orders), table("customers", 2_410_772, 1 << 30, &["customer_id"], &customers)] {
        r.app.cat.infos.insert(t.r.clone(), Arc::new(t));
    }
    r.app.spend_today = 48 << 30;
    r.app.ai.ready = true;
    r.app.ai.ask_ready = true;
    r.app.cfg.ai.enabled = true;
    r.app.cfg.ai.provider = "claude".into();
    r.app.cfg.ai.ask_model = "sonnet".into();
    r.app.ai.client = crate::ai::Ai::configured("", "claude", "", "medium");
    r.app.ai.confirmed_remote = r.app.ai_remote_key();
    let one = |provider: Provider, status, detail: &str| DetectedProvider { provider, status, detail: detail.into(), models: provider.curated_models().iter().map(|m| (*m).into()).collect() };
    use ProviderStatus::{Ready, Unavailable};
    r.app.ai.detected = vec![
        one(Provider::Ollama, Ready, "local · 3 models"),
        one(Provider::ClaudeCli, Ready, "claude CLI signed in · pro"),
        one(Provider::CodexCli, Ready, "codex CLI signed in"),
        one(Provider::Antigravity, Ready, "agy CLI signed in"),
        one(Provider::Anthropic, Unavailable, "set ANTHROPIC_API_KEY"),
        one(Provider::OpenAi, Unavailable, "set OPENAI_API_KEY or ai.url"),
    ];
    limits(&mut r, 0.64);
    r
}

/// `five` is what Claude has left of its five hours.
pub(super) fn limits(r: &mut Rig, five: f64) {
    let hours = |h: i64| Some(chrono::Local::now().timestamp_millis() + h * 3_600_000);
    let plan = |l: Vec<Limit>| Some(Usage { limits: l, free: false, credits: false });
    let list = vec![
        (Provider::ClaudeCli, plan(vec![Limit::new("5 hours", five, hours(2)), Limit::new("Week", 0.83, hours(96))])),
        (Provider::CodexCli, plan(vec![Limit::new("5 hours", 0.92, hours(4)), Limit::new("Week", 0.71, hours(50))])),
        (Provider::Antigravity, plan(vec![Limit::new("5 hours", 1.0, hours(5)), Limit::new("Week", 0.38, hours(30))])),
    ];
    r.app.update(Msg::AiUsage { list, all: true });
    r.app.toast = None;
}

/// December for six countries and two channels; `change` is what a second query makes of Germany.
pub(super) fn daily(change: f64) -> Frame {
    let f = [("order_date", Ty::Date), ("country", Ty::String), ("channel", Ty::String), ("orders", Ty::Int), ("revenue", Ty::Float), ("avg_basket", Ty::Float), ("refund_rate", Ty::Float)];
    let mut f = Frame::new(f.iter().map(|(n, t)| Field::new(n, *t)).collect());
    for d in 0..28_i64 {
        let mut day = vec![];
        for (c, (country, base)) in [("US", 1420.0), ("GB", 910.0), ("DE", 780.0), ("JP", 655.0), ("FR", 540.0), ("CA", 395.0)].into_iter().enumerate() {
            for (channel, part) in [("web", 1.0), ("app", 0.62)] {
                let wave = 1.0 + 0.16 * ((d as f64 + c as f64) * std::f64::consts::TAU / 7.0).sin() + d as f64 * 0.011;
                let orders = (base * part * wave).round();
                let basket = 61.4 + c as f64 * 3.7 + (d * 7 % 11) as f64 * 0.83 - if channel == "app" { 9.2 } else { 0.0 };
                let basket = if country == "DE" { basket * change } else { basket };
                let refunds = 0.012 + ((d * 5 + c as i64 * 3) % 13) as f64 * 0.0021;
                day.push((country, channel, orders, orders * basket, basket, refunds));
            }
        }
        day.sort_by(|a, b| b.3.total_cmp(&a.3));
        for (country, channel, orders, revenue, basket, refunds) in day {
            f.cols[0].push_str(&format!("2026-12-{:02}", d + 1));
            f.cols[1].push_str(country);
            f.cols[2].push_str(channel);
            f.cols[3].push_int(orders as i64);
            f.cols[4].push_float((revenue * 100.0).round() / 100.0);
            f.cols[5].push_float((basket * 100.0).round() / 100.0);
            f.cols[6].push_float((refunds * 10_000.0).round() / 10_000.0);
            f.len += 1;
        }
    }
    f
}

/// The first order of some customers, and how many they made.
pub(super) fn customers() -> Frame {
    let mut f = Frame::new(vec![Field::new("customer_id", Ty::Int), Field::new("first_order", Ty::Date), Field::new("orders", Ty::Int)]);
    for i in 0..500_i64 {
        f.cols[0].push_int(10_482 + i * 7);
        f.cols[1].push_str(&format!("2026-11-{:02}", i * 11 % 30 + 1));
        f.cols[2].push_int(i * i % 5 % 4 + 1);
        f.len += 1;
    }
    f
}

pub(super) fn price(r: &mut Rig, bytes: u64, tables: &[&str]) {
    let (tab, key) = (r.app.tab().id, r.app.q().unwrap().dry_key);
    let tables = tables.iter().map(|t| TableRef::new(PROJECT, "shop", t)).collect();
    r.app.update(Msg::Dry { tab, key, offset: 0, res: Ok(DryRun { bytes, precise: true, statement: "SELECT".into(), tables, ..Default::default() }) });
}

/// Runs what is in the editor and answers with `f`.
pub(super) fn run(r: &mut Rig, bytes: u64, f: Frame) {
    r.app.focus = Focus::Editor;
    r.app.act(Action::Run);
    price(r, bytes, &["orders"]);
    let (tab, run, total) = (r.app.tab().id, r.app.q().unwrap().run_id, f.len as u64);
    r.app.update(Msg::First { tab, run, job: JobId::default(), res: Ok(FirstPage { frame: f, total, affected: None }) });
    r.app.q().unwrap().took = 1_240;
    r.app.focus = Focus::Results;
    r.app.toast = None;
}

pub(super) fn ran(w: u16, h: u16) -> Rig {
    let mut r = stage(w, h);
    r.app.q().unwrap().ed.set(DAILY);
    r.app.q().unwrap().ed.cur = 0;
    r.app.layout.split = 46;
    r.app.layout.split_set = true;
    run(&mut r, 1_340_000_000, daily(1.0));
    r
}

pub(super) fn column(r: &mut Rig, col: usize) {
    r.app.q().unwrap().grid.as_mut().unwrap().top().col = col;
}

fn workbench() {
    let mut r = ran(144, 42);
    column(&mut r, 4);
    r.typed("H");
    r.app.act(Action::Profile);
    r.app.toast = None;
    save(&mut r, "workbench");
}

fn cost_guard() {
    let mut r = stage(136, 30);
    r.app.q().unwrap().ed.set("SELECT\n  o.country,\n  c.plan,\n  COUNT(*) AS orders,\n  SUM(o.revenue_usd) AS revenue\nFROM shop.orders AS o\nJOIN shop.customers AS c USING (customer_id)\nWHERE o.status = 'paid'\nGROUP BY 1, 2\nORDER BY revenue DESC");
    r.app.layout.split = 74;
    r.app.layout.split_set = true;
    r.app.act(Action::Columns);
    r.app.focus = Focus::Editor;
    r.app.start_dry();
    price(&mut r, 14_900_000_000, &["orders", "customers"]);
    save(&mut r, "cost-guard");
}

/// Single orders, most of them from the first countries.
pub(super) fn orders(w: u16, h: u16) -> Rig {
    let mut r = stage(w, h);
    r.app.q().unwrap().ed.set("SELECT order_id, country, revenue_usd, payload\nFROM `acme-analytics.shop.orders`\nWHERE order_date = '2026-12-28'\nLIMIT 500");
    let mut f = Frame::new(vec![Field::new("order_id", Ty::String), Field::new("country", Ty::String), Field::new("revenue_usd", Ty::Float), Field::new("payload", Ty::Json)]);
    let places = [("US", "Austin", "CHAIR-7"), ("GB", "London", "LAMP-02"), ("DE", "Berlin", "DESK-11"), ("JP", "Osaka", "LAMP-02"), ("FR", "Lyon", "SHELF-4"), ("CA", "Toronto", "DESK-11")];
    for i in 0..500_usize {
        let (country, city, sku) = places[[1, 0, 2, 0, 3, 1, 0, 4, 2, 0, 1, 5, 0][i * 7 % 13]];
        f.cols[0].push_str(&format!("ord_{:05}", 48_210 + i * 37));
        f.cols[1].push_str(country);
        f.cols[2].push_float(48.5 + (i * 37 % 90) as f64 * 2.25);
        f.cols[3].push_str(&format!(r#"{{"customer":{{"city":"{city}","country":"{country}","returning":true}},"items":[{{"sku":"{sku}","qty":2,"price":64.5}},{{"sku":"BULB-1","qty":4,"price":3.2}}],"coupon":null}}"#));
        f.len += 1;
    }
    run(&mut r, 212_000_000, f);
    r
}

fn cells() {
    let mut r = orders(124, 34);
    column(&mut r, 1);
    r.typed("I");
    r.screen();
    r.click(MouseButton::Left, &Hit::FacetItem(1));
    r.click(MouseButton::Left, &Hit::FacetItem(2));
    save(&mut r, "facet-filter");

    let mut r = orders(124, 34);
    column(&mut r, 3);
    r.key(KeyCode::Enter, KeyModifiers::NONE);
    r.typed("jj");
    save(&mut r, "json-inspector");
}

fn chart() {
    let mut r = ran(124, 34);
    column(&mut r, 4);
    r.app.layout.zoom = true;
    r.typed("t");
    r.typed("s");
    r.screen();
    let at = r.app.pointer.hits.iter().find(|h| h.1 == Hit::Point(20)).map(|h| h.0);
    if let Some(p) = at {
        r.mouse(MouseEventKind::Moved, p.x, p.y + p.height / 3);
    }
    save(&mut r, "chart");
}

fn compare() {
    let mut r = ran(124, 34);
    r.app.q().unwrap().ed.set(&DAILY.replace("AND status = 'paid'", "AND status IN ('paid', 'settled')"));
    run(&mut r, 1_340_000_000, daily(1.031));
    r.typed("C");
    let wait = Duration::from_secs(10);
    while r.app.q().unwrap().grid.as_ref().unwrap().counting.is_some() {
        let m = r._rx.recv_timeout(wait).unwrap();
        r.app.update(m);
    }
    r.app.toast = None;
    save(&mut r, "compare");
}

fn dashboard() {
    let dir = tempfile::tempdir().unwrap();
    let mut r = stage(136, 28);
    let filter = |name: &str, all: &[&str]| DashFilter { name: name.into(), ty: "STRING".into(), value: "All".into(), options: all.iter().map(|o| (*o).into()).collect(), options_sql: String::new() };
    let widget = |id: &str, title: &str, kind| WidgetDef { id: id.into(), title: title.into(), kind, width: CardWidth::Half, sql: "select 1".into(), ..Default::default() };
    let line = ChartCfg { bars: false, x: "day".into(), y: vec!["revenue".into()], split: Some("region".into()), agg: "sum".into(), grain: "day".into() };
    let def = DashboardDef {
        name: "Checkout Launch".into(),
        project: PROJECT.into(),
        date_range: "14d".into(),
        filters: vec![filter("region", &["", "AMER", "EMEA", "APAC"]), filter("platform", &["", "web", "ios", "android"])],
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
    let tile = |name: &str, at: &dyn Fn(i64) -> f64| {
        let mut f = Frame::new(vec![Field::new("day", Ty::Date), Field::new(name, Ty::Float)]);
        for i in 0..14 {
            f.cols[0].push_str(&format!("2026-12-{:02}", 15 + i));
            f.cols[1].push_float(at(i));
            f.len += 1;
        }
        f
    };
    let mut regions = Frame::new(vec![Field::new("day", Ty::Date), Field::new("region", Ty::String), Field::new("revenue", Ty::Float)]);
    for i in 0..14 {
        for (n, (region, base, slope)) in [("AMER", 23_400.0, 1_190.0), ("EMEA", 17_800.0, 845.0), ("APAC", 12_100.0, 370.0)].into_iter().enumerate() {
            regions.cols[0].push_str(&format!("2026-12-{:02}", 15 + i));
            regions.cols[1].push_str(region);
            regions.cols[2].push_float(base + i as f64 * slope + 2_300.0 * ((i + n as i64) as f64 * std::f64::consts::TAU / 7.0).sin());
            regions.len += 1;
        }
    }
    let mut ends = Frame::new(vec![Field::new("endpoint", Ty::String), Field::new("errors", Ty::Int), Field::new("p99_ms", Ty::Int)]);
    for (e, n, ms) in [("/v2/checkout/confirm", 41, 812), ("/v2/payments/3ds", 27, 940), ("/v2/cart/apply-promo", 19, 410), ("/v2/shipping/quote", 14, 385), ("/v2/tax/estimate", 9, 290), ("/v2/orders/status", 5, 145), ("/v2/cart/merge", 4, 121), ("/v2/address/verify", 2, 230)] {
        ends.cols[0].push_str(e);
        ends.cols[1].push_int(n);
        ends.cols[2].push_int(ms);
        ends.len += 1;
    }
    let frames = [
        tile("orders", &|i| 1180.0 + i as f64 * 51.0 + (i % 3) as f64 * 40.0),
        tile("revenue_usd", &|i| 54_200.0 + i as f64 * 2_340.0 + (i % 4) as f64 * 900.0),
        tile("conversion_pct", &|i| 58.2 + i as f64 * 0.41 + (i % 3) as f64 * 0.5),
        regions,
        ends,
    ];
    let tab = r.app.tab().id;
    let mut keys = vec![];
    if let TabKind::Dashboard(d) = &mut r.app.tab().kind {
        keys.extend(d.widgets.iter().map(|w| w.dry_key));
        for (i, f) in frames.into_iter().enumerate() {
            d.widgets[i].frame = Some(Arc::new(f));
            d.rebuild_widget(i);
        }
    }
    for key in keys {
        r.app.update(Msg::DashDry { tab, key, res: Ok(DryRun { bytes: 310_000_000, precise: true, statement: "SELECT".into(), ..Default::default() }) });
    }
    r.app.toast = None;
    save(&mut r, "dashboard");
}

fn ai() {
    // The provider dialog, and the offer when nothing is left.
    let mut r = stage(124, 34);
    r.app.act(Action::AiProvider);
    save(&mut r, "ai-studio");
    let mut r = ran(124, 34);
    limits(&mut r, 0.0);
    r.app.need_ai(Action::Ask);
    r.app.toast = None;
    save(&mut r, "ai-switch");

    let mut r = ran(136, 40);
    r.app.open_ai_pane();
    let q = r.app.q().unwrap();
    let turn = |user: &str, reply: &str| AiTurn { user: user.into(), reply: reply.into(), sql: None, prev_sql: None, prev_bytes: None, new_bytes: None, bad: false, applied: false, thought: None, provider: "Claude".into(), grounded: vec![], note: None, show_thought: false, show_sql: false, model: "sonnet · medium".into(), took_ms: 5_800, spent: crate::ai::cost::Spent { read: 3_100, written: 240, usd: 0.0086, unpriced: false }, ..Default::default() };
    q.ai_thread.turns.push(AiTurn {
        sql: Some(DAILY.into()),
        prev_sql: Some(DAILY.replace("  WHERE order_date >= '2026-12-01'\n    AND", "  WHERE")),
        prev_bytes: Some(96 << 30),
        new_bytes: Some(1_340_000_000),
        applied: true,
        thought: Some((4_200, "Claude".into(), "orders is partitioned by order_date.".into())),
        grounded: vec!["shop.orders".into()],
        ..turn("This reads the whole table every time. Can you make it cheaper?", "`orders` is partitioned by `order_date`, and nothing filtered on it. I added a filter for December:\n- The scan drops from **96 GB to 1.2 GB**\n- Results for December stay the same")
    });
    q.ai_thread.turns.push(turn("Is refund_rate a share of revenue or of orders?", "Of **orders**: `COUNTIF(refunded) / COUNT(*)`. For the share of money, use `SUM(IF(refunded, revenue_usd, 0)) / SUM(revenue_usd)` instead."));
    r.app.layout.split = 40;
    r.app.layout.split_set = true;
    r.app.toast = None;
    save(&mut r, "ai-chat");

    // The same chat when it may look at the data.
    let mut r = ran(136, 40);
    r.app.open_ai_pane();
    r.app.cfg.ai.read_results = true;
    let step = |what: &str, out: &str, bytes: Option<u64>| AiAct { what: what.into(), sql: bytes.map(|_| DAILY.into()), out: out.into(), bytes, state: Outcome::Good, job: bytes.map(|_| JobId::default()), ..Default::default() };
    let spent = crate::ai::cost::Spent { read: 14_200, written: 900, usd: 0.021, unpriced: false };
    r.app.q().unwrap().ai_thread.turns.push(AiTurn {
        sql: Some(DAILY.into()),
        took_ms: 14_300,
        spent,
        steps: vec![
            step("Revenue per country · query", "6 rows", Some(310_000_000)),
            step("Spot odd country names · count orders by country", "7 values", None),
            step("Look for repeated orders · count orders by order_id", "48,210 values", None),
            step("See one repeated order · rows of orders where order_id =10482", "2 rows", None),
            step("Revenue without the repeats · query", "6 rows", Some(310_000_000)),
        ],
        show_steps: true,
        ..turn("Why is the revenue of Canada higher than in the finance report?", "**212 orders are in the table twice**, all from Canada and all on 14 December:\n\n| | Rows | Revenue |\n|---|---:|---:|\n| As the query counts it | 9,212 | $1,048,300 |\n| Each order once | 9,000 | $1,021,750 |\n\nThe query below keeps one row for each `order_id`.")
    });
    r.app.layout.split = 25;
    r.app.layout.split_set = true;
    r.app.toast = None;
    r.app.q().unwrap().ai_thread.typing = false;
    r.app.q().unwrap().ai_thread.act = Some(4);
    save(&mut r, "ai-data");

    // While it works: a word from the user, and a query above the budget.
    let mut r = ran(136, 32);
    r.app.open_ai_pane();
    r.app.cfg.ai.read_results = true;
    let tab = r.app.tab().id;
    let mut w = AiWork::new(1, tab, true, "looking", 0, r._rt.spawn(async {}).abort_handle());
    w.since -= Duration::from_millis(21_050);
    let meter = r.app.ai.client.metered();
    meter.charge(crate::ai::cost::Spent { read: 9_400, written: 610, usd: 0.017, unpriced: false });
    w.meter = Some(meter);
    w.acts = vec![
        step("Orders per customer in December · query", "18,402 rows", Some(650 << 20)),
        step("Look for test accounts · rows of december where email ~@example", "37 rows", None),
        AiAct { state: Outcome::Going, ..step("Same customers in November · query", "", None) },
    ];
    w.notes = Some(Default::default());
    w.said = vec!["Ignore accounts from example.com".into()];
    w.ask = Some(crate::app::ai_data::Ask { text: "This query scans 650 MB (~$0.004), over the budget of 1.0 GB per question (650 MB used)".into(), budget: true, since: std::time::Instant::now(), reply: tokio::sync::oneshot::channel().0 });
    r.app.ai.work = Some(w);
    r.app.q().unwrap().ai_thread.pending_user = Some("How many customers came back after their first order?".into());
    r.app.layout.split = 25;
    r.app.layout.split_set = true;
    r.app.toast = None;
    save(&mut r, "ai-budget");

    // A query of the AI that the user has changed, and how it goes on.
    const FIRST: &str = "SELECT customer_id, MIN(order_date) AS first_order, COUNT(*) AS orders\nFROM `acme-analytics.shop.orders`\nWHERE order_date >= '2026-11-01'\nGROUP BY customer_id";
    let mut r = ran(124, 34);
    let job = JobId { id: "first".into(), ..Default::default() };
    r.app.ai.keep_rows(AiRows { job: job.clone(), frame: Arc::new(customers()), total: 11_208 });
    let act = AiAct { sql: Some(FIRST.into()), job: Some(job), ms: 1_180, ..step("First order of each customer · query", "11,208 rows", Some(700 << 20)) };
    r.app.q().unwrap().ai_thread.turns.push(AiTurn { steps: vec![act], ..Default::default() });
    r.app.open_ai_act(Some(0), 0);
    r.app.grid().unwrap().loading = false;
    let q = r.app.q().unwrap();
    let at = q.ed.text().find("GROUP BY").unwrap();
    q.ed.replace(at..at, "  AND status = 'paid'\n  AND NOT refunded\n");
    r.app.after_input();
    let key = r.app.q().unwrap().dry_key;
    let tab = r.app.tab().id;
    r.app.update(Msg::Dry { tab, key, offset: 0, res: Ok(DryRun { bytes: 700 << 20, precise: true, statement: "SELECT".into(), ..Default::default() }) });
    r.app.tick();
    r.app.toast = None;
    save(&mut r, "ai-step");

    let mut r = ran(124, 34);
    r.app.open_ai_pane();
    r.app.cfg.ai.read_results = true;
    r.app.q().unwrap().ai_thread.turns.push(AiTurn {
        took_ms: 8_700,
        spent: crate::ai::cost::Spent { read: 11_300, written: 420, usd: 0.014, unpriced: false },
        steps: vec![
            AiAct { bytes: None, ..step("First order of each customer · your query", "9,184 rows", Some(0)) },
            step("Customers with a second order · count your query by orders", "6 values", None),
        ],
        show_steps: true,
        ..turn("Go on from my version of \"First order of each customer\"", "**31% came back**: 2,847 of 9,184 customers ordered again. Without refunds and unpaid orders that is less than the 38% I gave you before.")
    });
    r.app.layout.split = 25;
    r.app.layout.split_set = true;
    r.app.toast = None;
    save(&mut r, "ai-goes-on");

    // What it wants to remember, and everything it knows by now.
    use crate::app::notes::{Keep, Learned};
    use crate::knowledge::{Fact, Topic};
    let mut r = ran(124, 34);
    r.app.open_ai_pane();
    r.app.cfg.ai.read_results = true;
    let fact = |note: &str| Fact { note: note.into(), ..Default::default() };
    let term = |n: &str| Topic::Metric { project: PROJECT.into(), name: n.into() };
    let orders = Topic::Table(TableRef::new("acme-analytics", "shop", "orders"));
    r.app.q().unwrap().ai_thread.turns.push(AiTurn {
        took_ms: 14_200,
        spent: crate::ai::cost::Spent { read: 12_600, written: 510, usd: 0.017, unpriced: false },
        used: vec!["Revenue".into()],
        steps: vec![step("Orders by status · query", "5 rows", Some(180 << 20)), step("Rows with status T", "37 rows", None)],
        learned: vec![
            Learned { topic: term("Net revenue"), fact: fact("Net revenue leaves out refunded orders."), file: "acme-analytics/metrics/net-revenue.md".into(), keep: Keep::Saved },
            Learned { topic: orders, fact: fact("`status` = 'T' marks test orders. Leave them out."), file: "acme-analytics/tables/shop/orders.md".into(), keep: Keep::Open },
        ],
        ..turn("Why is revenue higher here than in the finance report?", "The query counts **37 test orders** with status `T`, worth $4,180. Without them both numbers agree.")
    });
    r.app.q().unwrap().ai_thread.typing = false;
    r.app.layout.split = 25;
    r.app.layout.split_set = true;
    r.app.toast = None;
    save(&mut r, "ai-notes");

    let dir = tempfile::tempdir().unwrap();
    let table = |n: &str| Topic::Table(TableRef::new("acme-analytics", "shop", n));
    for (t, n) in [
        (table("orders"), "`status` = 'T' marks test orders. Leave them out."),
        (table("customers"), "Guests share `customer_id` 0."),
        (table("refunds"), "Arrive a day after the order. Join on `order_id`."),
        (term("Net revenue"), "Sum of `amount` in `shop.orders` without refunded orders."),
        (term("Active customer"), "At least one paid order in the last 90 days."),
    ] {
        crate::knowledge::save(dir.path(), &t, &fact(n), None).unwrap();
    }
    let mut r = ran(124, 34);
    r.app.list_notes(std::sync::Arc::new(crate::knowledge::Bundle::load(dir.path(), &[])));
    save(&mut r, "ai-notes-list");

    // What holds for every provider.
    let mut r = stage(124, 34);
    r.app.cfg.knowledge_dir = Config::default().knowledge_dir;
    r.app.cfg.ai.read_results = true;
    r.app.act(Action::Config);
    r.key(KeyCode::End, KeyModifiers::NONE);
    r.app.toast = None;
    save(&mut r, "ai-settings");
}

fn around() {
    let mut r = ran(124, 34);
    r.app.theme = crate::ui::theme::Theme::full("daylight");
    column(&mut r, 4);
    r.typed("H");
    r.app.toast = None;
    save(&mut r, "daylight");

    let mut r = ran(124, 34);
    r.ctrl('k');
    save(&mut r, "palette");
}

#[test]
#[ignore = "writes the pictures of the README, see scripts/readme.py"]
fn readme_shots() {
    let scenes: [fn(); 8] = [workbench, cost_guard, cells, chart, compare, dashboard, ai, around];
    // At the same time; one broken scene does not hide the others.
    let bad = std::thread::scope(|s| scenes.map(|f| s.spawn(f)).map(|t| t.join().is_err()));
    assert!(!bad.contains(&true), "{bad:?}");
}

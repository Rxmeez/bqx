//! Deterministic performance regression & fuzz-stress tests.
//!
//! Run in release mode (and in CI) to ensure new UI, AI, or CLI features never
//! silently regress editor editing latency, grid operations, Parquet I/O, or frame
//! rendering speed:
//!   cargo test --locked --release perf_regression -- --nocapture

use crate::app::App;
use crate::app::state::{Focus, Grid, RunState};
use crate::bq::types::{Field, Ty};
use crate::editor::Editor;
use crate::grid::frame::Frame;
use crate::grid::ops;
use crate::grid::sheet::{Filter, Kind as SheetKind, Op, Sheet, Sort};
use crate::sql;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use std::sync::Arc;
use std::time::Instant;

fn make_large_sql(lines: usize) -> String {
    let mut out = String::with_capacity(lines * 64);
    out.push_str("WITH\n");
    let ctes = (lines / 10).max(1);
    for i in 0..ctes {
        let prev = if i == 0 {
            "`analytics-prod.core.orders`".to_string()
        } else {
            format!("cte_{}", i - 1)
        };
        out.push_str(&format!(
            "  cte_{i} AS (\n\
             \x20   -- Step {i}: aggregate daily orders & revenue\n\
             \x20   SELECT\n\
             \x20     DATE(created_at) AS day,\n\
             \x20     country,\n\
             \x20     status,\n\
             \x20     COUNT(*) AS orders,\n\
             \x20     SUM(net_amount_usd) AS revenue_usd\n\
             \x20   FROM {prev}\n\
             \x20   WHERE status != 'Cancelled' AND net_amount_usd > {i}\n\
             \x20   GROUP BY 1, 2, 3\n\
             \x20 ){}",
            if i + 1 < ctes { ",\n" } else { "\n" }
        ));
    }
    out.push_str(&format!("SELECT * FROM cte_{} ORDER BY day DESC LIMIT 1000;\n", ctes - 1));
    out
}

fn make_100k_frame(n: usize) -> Frame {
    let mut f = Frame::new(vec![
        Field::new("id", Ty::Int),
        Field::new("day", Ty::Date),
        Field::new("country", Ty::String),
        Field::new("channel", Ty::String),
        Field::new("revenue_usd", Ty::Float),
        Field::new("orders", Ty::Int),
        Field::new("is_pro", Ty::Bool),
        Field::new("note", Ty::String),
    ]);
    let countries = ["UK", "DE", "US", "FR", "CA", "AU", "JP", "NL"];
    let channels = ["organic", "paid_search", "referral", "direct", "email"];
    for i in 0..n {
        f.cols[0].push_int(i as i64);
        f.cols[1].push_str(match i % 4 {
            0 => "2026-12-25",
            1 => "2026-12-26",
            2 => "2026-12-27",
            _ => "2026-12-28",
        });
        f.cols[2].push_str(countries[i % countries.len()]);
        f.cols[3].push_str(channels[(i / 3) % channels.len()]);
        f.cols[4].push_float(((i * 37) % 10_000) as f64 * 0.25 + 1.5);
        f.cols[5].push_int(((i * 13) % 50) as i64 + 1);
        f.cols[6].push_api(if i % 3 == 0 { "true" } else { "false" });
        f.cols[7].push_str("standard_order_payload");
        f.len += 1;
    }
    f
}

fn make_test_app() -> (tempfile::TempDir, tokio::runtime::Runtime, App) {
    let dir = tempfile::tempdir().unwrap();
    let store = crate::store::Store::open(&dir.path().join("perf.db")).unwrap();
    let cfg = crate::config::Config { tutorial: false, ..Default::default() };
    let (tx, _rx) = std::sync::mpsc::channel();
    let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
    let mut app = App::new(cfg, store, rt.handle().clone(), tx).unwrap();
    app.project = "analytics-prod".into();
    (dir, rt, app)
}

#[test]
fn perf_regression_large_sql_3000_lines_edit_and_render() {
    let sql_text = make_large_sql(3000);
    let total_lines = sql_text.lines().count();
    assert!(total_lines >= 3000, "got {total_lines} lines");

    let mut ed = Editor::new(&sql_text);
    // Place cursor inside the middle of line 1500 (`WHERE status != 'Cancelled'`).
    let mid_line = total_lines / 2;
    let mid_range = ed.line(mid_line);
    ed.cur = mid_range.end;

    // 1. 200 sequential single-char edits in the middle of a 3,000-line SQL buffer.
    let t0 = Instant::now();
    for i in 0..200 {
        let ch = match i % 5 {
            0 => " ",
            1 => "a",
            2 => "b",
            3 => "c",
            _ => "1",
        };
        let pos = ed.cur;
        ed.replace(pos..pos, ch);
    }
    let edit_ms = t0.elapsed().as_secs_f64() * 1000.0;

    // Incremental lexer must stay 100% bit-identical to full lex!
    assert_eq!(ed.toks(), sql::lex(ed.text()).as_slice(), "incremental tokens drifted from full lex");

    // 2. Render 60 full 140x40 TUI frames scrolled to the middle of the 3,000-line file.
    let (_dir, _rt, mut app) = make_test_app();
    if let Some(q) = app.q() {
        q.ed = ed;
        q.ed.top = mid_line.saturating_sub(5);
    }
    let mut term = Terminal::new(TestBackend::new(140, 40)).unwrap();
    let t1 = Instant::now();
    for _ in 0..60 {
        term.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
    }
    let draw_60_ms = t1.elapsed().as_secs_f64() * 1000.0;

    eprintln!(
        "[PERF] large_sql_3000 ({total_lines} lines, {} KB): 200 edits = {edit_ms:.2} ms ({:.3} ms/key), 60 frames = {draw_60_ms:.2} ms ({:.3} ms/frame)",
        sql_text.len() / 1024,
        edit_ms / 200.0,
        draw_60_ms / 60.0
    );

    if !cfg!(debug_assertions) {
        assert!(edit_ms < 80.0, "200 edits on 3000-line SQL regressed: {edit_ms:.1} ms");
        assert!(draw_60_ms < 180.0, "60 frames on 3000-line SQL regressed: {draw_60_ms:.1} ms");
    }
}

#[test]
fn perf_regression_grid_100k_rows_filter_sort_profile_render() {
    let f = Arc::new(make_100k_frame(100_000));
    let mut sheet = Sheet::new("orders", SheetKind::Data, f.clone());

    let t_filter = Instant::now();
    sheet.add_filter(Filter { col: 2, op: Op::Eq, val: "UK".into() });
    let filter_ms = t_filter.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(sheet.rows.len(), 12_500);

    let t_sort = Instant::now();
    sheet.col = 4;
    sheet.sort(Sort::Only(true));
    let sort_ms = t_sort.elapsed().as_secs_f64() * 1000.0;

    let t_prof = Instant::now();
    let prof = ops::profile(&f, 4, &sheet.rows);
    let prof_ms = t_prof.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(prof.rows, 12_500);

    let (_dir, _rt, mut app) = make_test_app();
    if let Some(q) = app.q() {
        q.state = RunState::Done;
        q.grid = Some(Grid::new(sheet, None, 100_000, 1));
    }
    app.focus = Focus::Results;
    let mut term = Terminal::new(TestBackend::new(140, 40)).unwrap();
    let t_draw = Instant::now();
    for _ in 0..60 {
        term.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
    }
    let draw_60_ms = t_draw.elapsed().as_secs_f64() * 1000.0;

    eprintln!(
        "[PERF] grid_100k: filter = {filter_ms:.2} ms, sort = {sort_ms:.2} ms, profile = {prof_ms:.2} ms, 60 frames = {draw_60_ms:.2} ms ({:.3} ms/frame)",
        draw_60_ms / 60.0
    );

    if !cfg!(debug_assertions) {
        assert!(filter_ms < 150.0, "100k filter regressed: {filter_ms:.1} ms");
        assert!(sort_ms < 150.0, "12.5k sort regressed: {sort_ms:.1} ms");
        assert!(prof_ms < 150.0, "12.5k profile regressed: {prof_ms:.1} ms");
        assert!(draw_60_ms < 250.0, "60 grid frames regressed: {draw_60_ms:.1} ms");
    }
}

#[test]
fn perf_regression_parquet_arrow_roundtrip_50k_rows() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bench_50k.parquet");
    let f = make_100k_frame(50_000);

    let t_w = Instant::now();
    crate::export::write_file(&path, crate::export::Format::Parquet, &f).unwrap();
    let write_ms = t_w.elapsed().as_secs_f64() * 1000.0;

    let t_r = Instant::now();
    let got = crate::export::read_file(&path).unwrap();
    let read_ms = t_r.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(got.len, 50_000);
    assert_eq!(got.cols.len(), f.cols.len());

    eprintln!("[PERF] parquet_50k: write = {write_ms:.2} ms, read = {read_ms:.2} ms");
    if !cfg!(debug_assertions) {
        assert!(write_ms < 600.0, "50k parquet write regressed: {write_ms:.1} ms");
        assert!(read_ms < 400.0, "50k parquet read regressed: {read_ms:.1} ms");
    }
}

#[test]
fn perf_regression_sql_fuzz_and_incremental_lexer_parity() {
    let mut seed: u64 = 0x5eed_cafe_b00c_1234;
    let mut next_u64 = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };

    let atoms = [
        "SELECT ", "FROM ", "WHERE ", "WITH ", "a AS (", ") ", "GROUP BY 1 ", "-- comment\n",
        "/* block */ ", "'str''val' ", "\"dbl\" ", "'''tri\nple''' ", "`proj-1.ds.tbl` ",
        "{{ ref('x') }} ", "{% if a %} ", "@param ", "123.45e-2 ", "é→ü ", "\n", "; ", ", ", "a", "b", " ",
    ];

    let t0 = Instant::now();
    for _ in 0..400 {
        let len = (next_u64() as usize % 24) + 1;
        let mut s = String::new();
        for _ in 0..len {
            s.push_str(atoms[next_u64() as usize % atoms.len()]);
        }
        let toks = sql::lex(&s);
        for tok in &toks {
            assert!(s.is_char_boundary(tok.start) && s.is_char_boundary(tok.end) && tok.end > tok.start);
        }
        let _ = sql::format::format(&s);
        let mut cur = s.len() / 2;
        while cur > 0 && !s.is_char_boundary(cur) {
            cur -= 1;
        }
        let _ = sql::cte_preview_sql(&s, &toks, cur, 100);

        // Exercise incremental Editor::replace parity against full sql::lex.
        let mut ed = Editor::new(&s);
        for _ in 0..5 {
            let max = ed.text().len();
            let mut a = if max == 0 { 0 } else { next_u64() as usize % (max + 1) };
            while a > 0 && !ed.text().is_char_boundary(a) {
                a -= 1;
            }
            let mut b = if max == 0 { 0 } else { a + (next_u64() as usize % (max - a + 1)).min(16) };
            while b > a && !ed.text().is_char_boundary(b) {
                b -= 1;
            }
            let ins = atoms[next_u64() as usize % atoms.len()];
            ed.replace(a..b, ins);
            assert_eq!(ed.toks(), sql::lex(ed.text()).as_slice(), "incremental lex mismatch on {:?}", ed.text());
            assert_eq!(ed.line(0).start, 0);
            for ln in 1..ed.line_count() {
                let start = ed.line(ln).start;
                assert_eq!(ed.text().as_bytes()[start - 1], b'\n');
            }
        }
    }
    // Fuzz filter parser on 200 adversarial inputs.
    for _ in 0..200 {
        let s = format!(
            "{}{}{}",
            atoms[next_u64() as usize % atoms.len()],
            atoms[next_u64() as usize % atoms.len()],
            atoms[next_u64() as usize % atoms.len()]
        );
        let _ = Filter::parse(0, &s);
    }
    let fuzz_ms = t0.elapsed().as_secs_f64() * 1000.0;
    eprintln!("[PERF] fuzz_parity (400 docs × 5 edits + 200 filters): {fuzz_ms:.2} ms");
    if !cfg!(debug_assertions) {
        assert!(fuzz_ms < 800.0, "fuzz + parity suite regressed: {fuzz_ms:.1} ms");
    }
}

#[test]
fn perf_regression_wide_table_describe_120_cols() {
    let n_cols = 120usize;
    let n_rows = 25_000usize;
    let fields: Vec<Field> = (0..n_cols)
        .map(|i| Field::new(&format!("col_{i}"), if i % 2 == 0 { Ty::Int } else { Ty::Float }))
        .collect();
    let mut f = Frame::new(fields);
    for r in 0..n_rows {
        for (c, col) in f.cols.iter_mut().enumerate() {
            if c % 2 == 0 {
                col.push_int((r * 7 + c) as i64);
            } else {
                col.push_float((r as f64) * 0.25 + (c as f64));
            }
        }
        f.len += 1;
    }
    let sheet = Sheet::new("wide", SheetKind::Data, Arc::new(f));
    let t0 = Instant::now();
    let desc = crate::grid::ops::describe(&sheet);
    let ms = t0.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(desc.frame.len, n_cols);
    eprintln!("[PERF] wide_describe (120 cols × 25k rows): {ms:.2} ms");
    if !cfg!(debug_assertions) {
        assert!(ms < 1200.0, "120-col wide describe regressed: {ms:.1} ms");
    }
}

#[test]
fn perf_regression_grid_250k_rows_sort_and_undo_cap() {
    let f = Arc::new(make_100k_frame(250_000));
    let mut sheet = Sheet::new("big", SheetKind::Data, f);

    let t_sort = Instant::now();
    sheet.col = 4;
    sheet.sort(Sort::Only(false));
    let sort_ms = t_sort.elapsed().as_secs_f64() * 1000.0;

    // Verify bounded undo stack (capped at 32 so 250k-1M row views cannot leak RAM).
    for _ in 0..45 {
        sheet.mark(false);
    }
    assert!(sheet.steps() <= 32, "undo stack exceeded cap: {}", sheet.steps());
    eprintln!("[PERF] grid_250k_sort: {sort_ms:.2} ms (undo cap = {})", sheet.steps());
    if !cfg!(debug_assertions) {
        assert!(sort_ms < 800.0, "250k sort regressed: {sort_ms:.1} ms");
    }
}

/// Rows as BigQuery sends them: dates, times and exact numbers.
fn typed_frame(n: usize) -> Frame {
    let tys = [Ty::Int, Ty::Timestamp, Ty::Datetime, Ty::Date, Ty::Numeric, Ty::Float, Ty::Bool, Ty::String];
    let names = ["id", "ts", "day_time", "day", "amount", "revenue", "is_pro", "code"];
    let mut f = Frame::new(names.iter().zip(tys).map(|(n, t)| Field::new(n, t)).collect());
    for i in 0..n {
        let day = format!("2026-{:02}-{:02}", i % 12 + 1, i % 28 + 1);
        f.cols[0].push_int(i as i64);
        f.cols[1].push_int(1_780_000_000_000_000 + (i as i64 * 7_919_000_001) % 31_536_000_000_000);
        f.cols[2].push_str(&format!("{day}T{:02}:{:02}:{:02}", i % 24, i % 60, i * 7 % 60));
        f.cols[3].push_str(&day);
        f.cols[4].push_str(&format!("{}.{:02}", (i * 37) % 100_000, i % 100));
        if i % 97 == 0 { f.cols[5].push_null() } else { f.cols[5].push_float(((i * 7919) % 100_003) as f64 * 0.25) }
        f.cols[6].push_str(if i % 3 == 0 { "true" } else { "false" });
        f.cols[7].push_str(&format!("u{:010x}", (i as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 24));
    }
    f.len = n;
    f
}

/// Timings on a local file (or `typed:1000000` made-up rows), for finding what is slow:
///   PERF_FILE=big.csv cargo test --release perf_local -- --ignored --nocapture
#[test]
#[ignore]
fn perf_local() {
    use crate::export::{self, Format};
    let Ok(path) = std::env::var("PERF_FILE") else { return };
    let only = std::env::var("PERF_ONLY").unwrap_or_default();
    let on = |name: &str| only.is_empty() || only.split(',').any(|o| name.starts_with(o));
    let rss = || {
        let out = std::process::Command::new("ps").args(["-o", "rss=", "-p", &std::process::id().to_string()]).output().unwrap();
        String::from_utf8_lossy(&out.stdout).trim().parse::<u64>().unwrap_or(0) / 1024
    };
    // The median of a few runs; a slow step runs less often.
    let time = |name: &str, f: &mut dyn FnMut()| {
        if !on(name) {
            return;
        }
        let mut ms = vec![];
        let start = Instant::now();
        while ms.len() < 5 && (ms.is_empty() || start.elapsed().as_secs() < 3) {
            let t = Instant::now();
            f();
            ms.push(t.elapsed().as_secs_f64() * 1000.0);
        }
        ms.sort_by(f64::total_cmp);
        eprintln!("{name:<34}{:>10.1} ms  ({} runs)", ms[ms.len() / 2], ms.len());
    };
    let dir = tempfile::tempdir().unwrap();
    let before = rss();
    let t = Instant::now();
    let f = Arc::new(match path.strip_prefix("typed:") {
        Some(n) => typed_frame(n.parse().unwrap()),
        None => export::read_file(std::path::Path::new(&path)).unwrap(),
    });
    eprintln!("open {:.0} ms, {} rows x {}, frame {} MB, resident {} MB (was {before})", t.elapsed().as_secs_f64() * 1000.0, f.len, f.cols.len(), f.bytes() >> 20, rss());
    let new = || Sheet::new("t", SheetKind::Data, f.clone());
    let at = |name: &str| f.fields.iter().position(|x| x.name == name).unwrap_or(0);
    time("sheet new", &mut || drop(new()));
    time("sheet clone", &mut {
        let s = new();
        move || drop(s.clone())
    });
    let all: Vec<u32> = (0..f.len as u32).collect();
    let cols: Vec<usize> = (0..f.cols.len()).collect();
    for (name, fmt) in [("export csv", Format::Csv), ("export jsonl", Format::Jsonl), ("export parquet", Format::Parquet)] {
        time(name, &mut || export::write_file(&dir.path().join(format!("o.{}", fmt.ext())), fmt, &f.take(&cols, &all)).unwrap());
    }
    time("export take", &mut || drop(f.take(&cols, &all)));
    if on("read parquet") {
        export::write_file(&dir.path().join("o.parquet"), Format::Parquet, &f).unwrap();
        time("read parquet", &mut || drop(export::read_file(&dir.path().join("o.parquet")).unwrap()));
    }
    let some = &all[..all.len().min(100_000)];
    for style in ["tsv", "csv", "json", "markdown"] {
        time(&format!("copy 100k {style}"), &mut || drop(export::to_text(&f.take(&cols, some), style)));
    }
    time("copy in", &mut || drop(export::to_text(&f.take(&[at("code")], &all), "in")));
    let filter = |name: &str, col: &str, text: &str| {
        time(name, &mut || {
            let mut s = new();
            s.add_filter(Filter::parse(at(col), text).unwrap());
        });
    };
    filter("filter contains", "note", "zeta eta");
    filter("filter number", "revenue", ">500");
    filter("filter numeric text", "amount", ">500");
    filter("filter regex short", "code", "~^uff");
    filter("filter regex long", "note", "~zeta.*said");
    filter("filter regex plain", "note", "~kappa lambda");
    filter("filter regex open", "note", "~\\w+ \\w+z$");
    let mut s = new();
    s.search = "nothing like this".into();
    time("find miss", &mut || assert!(!s.find(false, true)));
    for (name, col) in [("sort int", "id"), ("sort date", "day"), ("sort float", "revenue"), ("sort ts text", "ts"), ("sort numeric", "amount"), ("sort text", "code"), ("sort long text", "note")] {
        let mut s = new();
        s.col = at(col);
        time(name, &mut || {
            s.sorts.clear();
            s.sort(Sort::Only(true));
        });
    }
    let mut s = new();
    time("sort three keys", &mut || {
        s.sorts = vec![(at("city"), false), (at("day"), true), (at("amount"), false)];
        s.rebuild();
    });
    time("compute", &mut || drop(crate::grid::expr::eval_column(&f, "x = revenue * 2 + amount").unwrap()));
    time("compute and copy", &mut || _ = new().add_computed_column("x = revenue * 2").unwrap());
    for (c, x) in f.fields.iter().enumerate() {
        time(&format!("profile {}", x.name), &mut || drop(ops::profile(&f, c, &all)));
    }
    let s = new();
    time("describe", &mut || drop(ops::describe(&s)));
    for col in ["city", "code"] {
        let mut s = new();
        s.col = at(col);
        time(&format!("freq {col}"), &mut || drop(ops::freq(&s)));
        time(&format!("group {col}"), &mut || drop(ops::group(&s)));
        time(&format!("facet {col}"), &mut || drop(crate::app::facet::FacetState::from_sheet(&s, at(col))));
    }
    let mut s = new();
    time("heatmap", &mut || {
        s.version += 1;
        s.visible_src().into_iter().for_each(|c| _ = s.heat(c));
    });
    let mut s = new();
    time("select all", &mut || {
        s.selected.clear();
        s.select_all();
    });
    s.selected.clear();
    s.visual = Some(0);
    s.row = f.len - 1;
    time("extend visual", &mut || s.extend_visual());
    time("targets of a selection", &mut || drop(s.targets()));
    time("only selected", &mut || drop(ops::only_selected(&s)));
    if on("append") {
        let pages: Vec<Frame> = all.chunks(20_000).map(|r| f.take(&cols, r)).collect();
        let mut s = Sheet::new("t", SheetKind::Data, Arc::new(Frame::new(f.fields.clone())));
        let mut worst = 0f64;
        let t = Instant::now();
        for p in pages {
            let t = Instant::now();
            s.append(p);
            worst = worst.max(t.elapsed().as_secs_f64() * 1000.0);
        }
        eprintln!("append 20k pages: {:.0} ms in all, worst {worst:.1} ms", t.elapsed().as_secs_f64() * 1000.0);
    }
    if on("draw") {
        let (_dir, _rt, mut app) = make_test_app();
        if let Some(q) = app.q() {
            q.state = RunState::Done;
            q.grid = Some(Grid::new(new(), None, f.len as u64, 1));
        }
        app.focus = Focus::Results;
        let mut term = Terminal::new(TestBackend::new(200, 60)).unwrap();
        time("draw", &mut || _ = term.draw(|x| crate::ui::draw(x, &mut app)).unwrap());
        // From one text column to the next and back, with the profile open.
        use ratatui::crossterm::event::{Event, KeyCode};
        app.layout.show_profile = Some(true);
        app.grid().unwrap().top().goto_src(at("note"));
        let mut there = false;
        time("draw after a move, with profile", &mut || {
            there = !there;
            let key = KeyCode::Char(if there { 'l' } else { 'h' });
            app.update(crate::app::Msg::Input(Event::Key(key.into())));
            term.draw(|x| crate::ui::draw(x, &mut app)).unwrap();
        });
    }
    if on("drop") {
        let g = f.take(&cols, &all);
        let t = Instant::now();
        drop(g);
        eprintln!("drop {:.1} ms", t.elapsed().as_secs_f64() * 1000.0);
    }
    eprintln!("resident at the end {} MB", rss());
}

/// Comprehensive v0.37 before/after benchmark suite for core data, files, grid,
/// search, regex, decode, and SQLite paths.
///   cargo test --release perf_v37_core -- --ignored --nocapture
#[test]
#[ignore = "prints timings"]
fn perf_v37_core() {
    use crate::export::{self, Format};
    use flate2::Compression;
    use flate2::read::GzDecoder;
    use flate2::write::GzEncoder;
    use std::io::{Read, Write};

    let bench = |name: &str, runs: usize, f: &mut dyn FnMut()| {
        let mut ms = Vec::with_capacity(runs);
        for _ in 0..runs {
            let t = Instant::now();
            f();
            ms.push(t.elapsed().as_secs_f64() * 1000.0);
        }
        ms.sort_by(f64::total_cmp);
        eprintln!("BENCH|{name}|{:.3}", ms[ms.len() / 2]);
    };

    // 1. Gzip inflate of a 10 MB synthetic BigQuery JSON payload
    {
        let row = r#"{"f":[{"v":"12345678"},{"v":"2026-12-30 12:34:56.789000"},{"v":"analytics_orders_prod"},{"v":"customer_segment_enterprise_emea"},{"v":"1492.75"},{"v":"true"}]},"#;
        let mut raw = String::with_capacity(10_500_000);
        raw.push_str(r#"{"totalRows":"60000","rows":["#);
        while raw.len() < 10_000_000 {
            raw.push_str(row);
        }
        raw.pop();
        raw.push_str("]}");
        let mut enc = GzEncoder::new(Vec::new(), Compression::default());
        enc.write_all(raw.as_bytes()).unwrap();
        let gz = enc.finish().unwrap();
        let mut out = Vec::with_capacity(raw.len());
        bench("gzip_inflate_10mb", 5, &mut || {
            out.clear();
            GzDecoder::new(gz.as_slice()).read_to_end(&mut out).unwrap();
        });
        assert_eq!(out.len(), raw.len());
    }

    let dir = tempfile::tempdir().unwrap();

    // 2. 1M typed rows: CSV/JSONL/Parquet export & read + copy + grid ops
    let f1m = Arc::new(typed_frame(1_000_000));
    let all1m: Vec<u32> = (0..f1m.len as u32).collect();
    let cols1m: Vec<usize> = (0..f1m.cols.len()).collect();
    let csv_path = dir.path().join("t1m.csv");
    let jsonl_path = dir.path().join("t1m.jsonl");
    let pq_path = dir.path().join("t1m.parquet");

    bench("export_csv_1m_typed", 3, &mut || {
        export::write_file(&csv_path, Format::Csv, &f1m).unwrap();
    });
    bench("read_csv_1m_typed", 3, &mut || {
        let g = export::read_file(&csv_path).unwrap();
        assert_eq!(g.len, 1_000_000);
    });
    bench("export_jsonl_1m_typed", 3, &mut || {
        export::write_file(&jsonl_path, Format::Jsonl, &f1m).unwrap();
    });
    bench("export_parquet_1m_typed", 3, &mut || {
        export::write_file(&pq_path, Format::Parquet, &f1m).unwrap();
    });
    bench("read_parquet_1m_typed", 3, &mut || {
        let g = export::read_file(&pq_path).unwrap();
        assert_eq!(g.len, 1_000_000);
    });

    let some100k = &all1m[..100_000];
    let f100k = f1m.take(&cols1m, some100k);
    bench("copy_100k_tsv", 3, &mut || _ = export::to_text(&f100k, "tsv"));
    bench("copy_100k_csv", 3, &mut || _ = export::to_text(&f100k, "csv"));
    bench("copy_100k_json", 3, &mut || _ = export::to_text(&f100k, "json"));
    let f1m_code = f1m.take(&[7], &all1m);
    bench("copy_1m_in", 3, &mut || _ = export::to_text(&f1m_code, "in"));
    drop(f1m_code);

    // 3. Search (`contains_ci`) & filters & regex
    {
        let mut s = Sheet::new("t", SheetKind::Data, f1m.clone());
        s.search = "nothing like this".into();
        bench("find_miss_1m_typed", 3, &mut || assert!(!s.find(false, true)));
        s.search = "order id".into();
        bench("find_miss_1m_space_needle", 3, &mut || assert!(!s.find(false, true)));
    }
    // 100k x 2KB text frame for regex + contains
    let f_long = {
        let mut f = Frame::new(vec![Field::new("id", Ty::Int), Field::new("note", Ty::String)]);
        f.reserve(100_000);
        let chunk = "alpha beta gamma delta epsilon theta iota kappa lambda mu nu xi omicron pi rho sigma tau upsilon phi chi psi omega ";
        let base = chunk.repeat(17); // ~2 KB
        for i in 0..100_000 {
            f.cols[0].push_int(i as i64);
            if i == 99_999 {
                let mut s = base.clone();
                s.push_str("zeta endz");
                f.cols[1].push_str(&s);
            } else {
                f.cols[1].push_str(&base);
            }
        }
        f.len = 100_000;
        Arc::new(f)
    };
    bench("filter_contains_100k_2kb", 3, &mut || {
        let mut s = Sheet::new("t", SheetKind::Data, f_long.clone());
        s.add_filter(Filter::parse(1, "order id").unwrap());
    });
    bench("filter_regex_open_100k_2kb", 3, &mut || {
        let mut s = Sheet::new("t", SheetKind::Data, f_long.clone());
        s.add_filter(Filter::parse(1, "~\\w+ \\w+z$").unwrap());
        assert_eq!(s.rows.len(), 1);
    });
    bench("filter_regex_literal_100k_2kb", 3, &mut || {
        let mut s = Sheet::new("t", SheetKind::Data, f_long.clone());
        s.add_filter(Filter::parse(1, "~zeta endz").unwrap());
        assert_eq!(s.rows.len(), 1);
    });
    bench("filter_ts_range_1m", 3, &mut || {
        let mut s = Sheet::new("t", SheetKind::Data, f1m.clone());
        s.add_filter(Filter::parse(1, ">=2026-09-01 00:00:00").unwrap());
    });
    bench("filter_stack_2nd_on_1m", 3, &mut || {
        let mut s = Sheet::new("t", SheetKind::Data, f1m.clone());
        s.add_filter(Filter::parse(0, "<500").unwrap());
        let t0 = Instant::now();
        s.add_filter(Filter::parse(6, "=true").unwrap());
        let _ = t0.elapsed();
    });
    // Measure ONLY the 2nd stacked filter on an already-narrowed 1M sheet
    {
        let mut base = Sheet::new("t", SheetKind::Data, f1m.clone());
        base.add_filter(Filter::parse(0, "<500").unwrap());
        base.col = 5;
        base.sort(Sort::Only(true));
        bench("filter_2nd_on_narrowed_sorted_1m", 5, &mut || {
            let mut s = base.clone();
            s.add_filter(Filter::parse(6, "=true").unwrap());
        });
    }

    // 4. Sorting (including sorting after a heavy filter!)
    for (name, col) in [("sort_1m_int", 0usize), ("sort_1m_float", 5), ("sort_1m_numeric_text", 4), ("sort_1m_text", 7)] {
        let mut s = Sheet::new("t", SheetKind::Data, f1m.clone());
        s.col = col;
        bench(name, 3, &mut || {
            s.sorts.clear();
            s.sort(Sort::Only(true));
        });
    }
    {
        let mut filtered = Sheet::new("t", SheetKind::Data, f_long.clone());
        filtered.add_filter(Filter::parse(1, "~\\w+ \\w+z$").unwrap());
        bench("sort_after_heavy_regex_filter", 3, &mut || {
            let mut s = filtered.clone();
            s.col = 0;
            s.sort(Sort::Only(true));
        });
    }

    // 5. Heatmap (1M + after sort + 20k x 1000 wide)
    {
        let mut s = Sheet::new("t", SheetKind::Data, f1m.clone());
        bench("heatmap_1m_typed", 3, &mut || {
            s.version += 1;
            s.visible_src().into_iter().for_each(|c| _ = s.heat(c));
        });
        bench("heatmap_after_sort_1m", 3, &mut || {
            s.col = 0;
            s.sorts.clear();
            s.sort(Sort::Only(true));
            s.visible_src().into_iter().for_each(|c| _ = s.heat(c));
        });
    }
    let f_wide = {
        let fields: Vec<Field> = (0..1000)
            .map(|c| Field::new(&format!("c{c}"), if c % 3 == 0 { Ty::String } else { Ty::Float }))
            .collect();
        let mut f = Frame::new(fields);
        f.reserve(20_000);
        for r in 0..20_000 {
            for (c, col) in f.cols.iter_mut().enumerate() {
                if c % 3 == 0 {
                    col.push_str("standard_val_payload");
                } else {
                    col.push_float(((r * 17 + c) % 1000) as f64);
                }
            }
        }
        f.len = 20_000;
        Arc::new(f)
    };
    bench("autosize_20k_x_1000", 3, &mut || {
        let _ = Sheet::new("w", SheetKind::Data, f_wide.clone());
    });
    {
        let mut sw = Sheet::new("w", SheetKind::Data, f_wide.clone());
        sw.search = "nothing like this".into();
        bench("find_miss_20k_x_1000", 3, &mut || assert!(!sw.find(false, true)));
        bench("heatmap_20k_x_1000", 3, &mut || {
            sw.version += 1;
            // The twelve columns that fit on the screen; before, all were counted.
            (0..12).for_each(|c| _ = sw.heat(c));
        });
        bench("scroll_to_end_1000_cols", 20, &mut || {
            sw.left = 0;
            sw.col = 999;
            sw.scroll(40, 140);
        });
    }
    drop(f_wide);

    // 6. Facet, Profile, Describe, Sheet clone w/ 32 undos, Computed col, Visual select, Diff, Chart
    {
        let s = Sheet::new("t", SheetKind::Data, f1m.clone());
        bench("facet_1m_low_card", 3, &mut || _ = crate::app::facet::FacetState::from_sheet(&s, 6));
        bench("facet_1m_high_card", 3, &mut || _ = crate::app::facet::FacetState::from_sheet(&s, 7));
        bench("profile_1m_high_card_text", 3, &mut || _ = ops::profile(&f1m, 7, &all1m));
        bench("describe_1m_typed", 3, &mut || _ = ops::describe(&s));
    }
    {
        let mut s = Sheet::new("t", SheetKind::Data, f1m.clone());
        s.col = 0;
        s.sort(Sort::Only(true));
        for _ in 0..32 {
            s.mark(false);
        }
        bench("sheet_clone_32_undos_1m", 3, &mut || _ = s.clone());
    }
    {
        let base = Sheet::new("t", SheetKind::Data, f1m.clone());
        let _extra_ref = base.frame.clone();
        bench("computed_col_shared_frame_1m", 3, &mut || {
            let mut s = base.clone();
            let _ = s.add_computed_column("x = revenue * 2").unwrap();
        });
    }
    {
        let mut s = Sheet::new("t", SheetKind::Data, f1m.clone());
        s.visual = Some(0);
        s.row = 999_999;
        bench("extend_visual_1m", 5, &mut || {
            s.row = if s.row == 999_999 { 999_998 } else { 999_999 };
            s.extend_visual();
        });
    }
    {
        let mut fa = Frame::new(vec![Field::new("id", Ty::Int), Field::new("day", Ty::Date), Field::new("city", Ty::String), Field::new("v", Ty::Float)]);
        let mut fb = Frame::new(fa.fields.clone());
        fa.reserve(500_000);
        fb.reserve(500_000);
        for i in 0..500_000i64 {
            let day = format!("2026-{:02}-{:02}", i % 12 + 1, i % 28 + 1);
            let city = ["Oslo", "Rome", "Paris", "Berlin", "Tokyo"][i as usize % 5];
            fa.cols[0].push_int(i);
            fa.cols[1].push_str(&day);
            fa.cols[2].push_str(city);
            fa.cols[3].push_float(i as f64 * 0.5);
            fb.cols[0].push_int(i);
            fb.cols[1].push_str(&day);
            fb.cols[2].push_str(city);
            fb.cols[3].push_float(if i % 100 == 0 { i as f64 * 0.5 + 1.0 } else { i as f64 * 0.5 });
        }
        fa.len = 500_000;
        fb.len = 500_000;
        let sa = crate::grid::diff::Side { name: "a".into(), frame: Arc::new(fa), total: 500_000 };
        let sb = crate::grid::diff::Side { name: "b".into(), frame: Arc::new(fb), total: 500_000 };
        bench("diff_compare_500k", 3, &mut || _ = crate::grid::diff::compare(&sa, &sb, &[]).unwrap());
        let sc = Sheet::new("c", SheetKind::Data, sa.frame.clone());
        let spec = crate::grid::chart::suggest(&sc).unwrap();
        bench("chart_build_500k", 3, &mut || _ = crate::grid::chart::build(&sc, &spec).unwrap());
    }

    // 7. BigQuery decode (nested ARRAY<STRUCT>) + CLI JSON rows
    {
        let mut rec = Field::new("item", Ty::Record);
        rec.repeated = true;
        rec.fields = vec![Field::new("sku", Ty::String), Field::new("qty", Ty::Int), Field::new("price", Ty::Float)];
        let fields = vec![Field::new("id", Ty::Int), rec];
        let row = r#"{"f":[{"v":"42"},{"v":[{"v":{"f":[{"v":"SKU-100"},{"v":"3"},{"v":"19.99"}]}},{"v":{"f":[{"v":"SKU-200"},{"v":"1"},{"v":"49.50"}]}}]}]}"#;
        let mut body = String::with_capacity(10_000 * row.len() + 64);
        body.push_str(r#"{"totalRows":"10000","rows":["#);
        for i in 0..10_000 {
            if i > 0 { body.push(','); }
            body.push_str(row);
        }
        body.push_str("]}");
        bench("decode_nested_10k_rows", 5, &mut || {
            let (f, _) = crate::bq::decode::decode_rows_page(body.as_bytes(), &fields).unwrap();
            assert_eq!(f.len, 10_000);
        });
    }
    {
        let f50k = f1m.take(&cols1m, &all1m[..50_000]);
        bench("cli_json_rows_50k", 3, &mut || {
            let mut out = Vec::with_capacity(f50k.len * 48);
            serde_json::to_writer_pretty(&mut out, &crate::cli::FrameJsonRows::new(&f50k, None)).unwrap();
            assert!(!out.is_empty());
        });
    }

    // 8. SQLite prune_cache (4,000 schemas ~35 MB), import (500 jobs), vault_stats (50k)
    {
        let db_dir = dir.path().join("db");
        let mut store = crate::store::Store::open(&db_dir).unwrap();
        let fields: Vec<Field> = (0..60).map(|i| Field::new(&format!("col_long_field_name_{i}"), Ty::String)).collect();
        for i in 0..4_000 {
            let r = crate::bq::types::TableRef::new("p", &format!("ds_{}", i / 100), &format!("tbl_{i}"));
            let info = crate::bq::types::TableInfo { r: r.clone(), kind: "TABLE".into(), fields: fields.clone(), description: "x".repeat(500), ..Default::default() };
            store.cache_put(&format!("ti/{}", r.full()), &info);
        }
        let db_path = store.path().unwrap().to_path_buf();
        bench("store_prune_cache_4k_schemas", 5, &mut || {
            assert_eq!(crate::store::Store::prune_cache(&db_path).unwrap(), 0);
        });
        let now = crate::util::now_ms();
        let mut batch_id = 0usize;
        bench("store_import_500_jobs", 3, &mut || {
            batch_id += 1;
            let items: Vec<_> = (0..500)
                .map(|i| crate::store::HistoryItem {
                    sql: format!("SELECT customer_id, sum(amount) FROM `p.mart.orders_{}` WHERE day = '2026-12-30' GROUP BY 1 -- {batch_id}_{i}", i % 50),
                    project: "p".into(),
                    at: now - i as i64 * 1000,
                    bytes: 1 << 20,
                    ..Default::default()
                })
                .collect();
            let spend: Vec<_> = (0..500).map(|i| (format!("j_{batch_id}_{i}"), now - i as i64 * 1000, 1 << 20)).collect();
            let _ = store.import(&items, &spend).unwrap();
        });
        let hist50k: Vec<_> = (0..50_000)
            .map(|i| crate::store::HistoryItem {
                id: i as i64,
                sql: "SELECT 1".into(),
                project: "p".into(),
                at: now - i as i64 * 3_600_000, // spans ~5.7 years
                runs: 1,
                bytes: 1 << 20,
                ..Default::default()
            })
            .collect();
        let usage = std::collections::HashMap::new();
        bench("store_vault_stats_50k", 5, &mut || {
            let _ = store.vault_stats(&hist50k, &usage);
        });
    }
}

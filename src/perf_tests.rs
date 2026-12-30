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
use crate::grid::sheet::{Filter, Kind as SheetKind, Op, Sheet};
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
    sheet.sort(true, false);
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
    sheet.sort(false, false);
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

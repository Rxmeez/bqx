//! What random input and reading found. Most of these closed the app, or did
//! something to another query or another result than the one on the screen.
use super::*;
use crate::app::action::SPECS;
use crate::app::ai_chat::AiChatResult;
use crate::cli_ops::tests::Slow;
use crate::dashboard::{CardWidth, ChartCfg, DashboardDef, WidgetDef, WidgetKind};
use serde_json::json;

fn toast(r: &Rig) -> String {
    r.app.toast.as_ref().map(|t| t.text.clone()).unwrap_or_default()
}

/// Work of the AI on the statement under the cursor.
fn at_work(r: &mut Rig) -> u64 {
    let (tab, stop) = (r.app.tab().id, r._rt.spawn(async {}).abort_handle());
    let q = r.app.q().unwrap();
    let mut w = AiWork::new(77, tab, true, "writing", q.ed.version, stop);
    w.stmt = q.ed.around().to_string();
    r.app.ai.work = Some(w);
    77
}

fn drafted(r: &mut Rig, id: u64, sql: &str) {
    r.app.update(Msg::AiDone { id, res: Ok(sql.into()), sql: true, bad: false, note: Default::default() });
}

#[test]
fn every_dialog_fits_in_a_tiny_window() {
    for (w, h) in [(1, 1), (3, 40), (12, 4), (30, 8), (200, 3)] {
        for s in SPECS.iter().filter(|s| !matches!(s.action, Action::Quit | Action::WebConsole | Action::ExternalEditor)) {
            let mut r = Rig::with_rows(5);
            r.term = Terminal::new(TestBackend::new(w, h)).unwrap();
            r.screen();
            r.app.act(s.action);
            r.screen();
        }
    }
}

#[test]
fn words_of_any_script_are_deleted_in_a_field() {
    for t in ["a 🎉", "naïve é", "日本", "🎉🎉 "] {
        for m in [KeyModifiers::CONTROL, KeyModifiers::ALT] {
            let mut i = overlay::Input::new(t);
            for _ in 0..4 {
                i.key(KeyEvent::new(if m == KeyModifiers::ALT { KeyCode::Backspace } else { KeyCode::Char('w') }, m));
                assert!(i.text.is_char_boundary(i.cur), "{t}");
            }
            assert_eq!(i.text, "", "{t}");
        }
    }
}

#[test]
fn a_dialog_closes_with_the_result_it_is_about() {
    let mut r = Rig::with_rows(9);
    r.typed("/");
    assert!(matches!(r.app.overlay, Some(Overlay::Prompt { .. })));
    // The query was started again before the dialog opened.
    let run = r.app.id();
    r.app.q().unwrap().run_id = run;
    r.app.q().unwrap().state = RunState::Running { since: Instant::now(), job: None, cancel: false, live: None, usual: None };
    let tab = r.app.tab().id;
    let mut f = Frame::new(vec![Field::new("other", Ty::Int)]);
    f.cols[0].push_int(1);
    f.len = 1;
    r.app.update(Msg::First { tab, run, job: JobId::default(), res: Ok(FirstPage { frame: f, total: 1, affected: None }) });
    assert!(r.app.overlay.is_none() && toast(&r).contains("The result has changed"), "{}", toast(&r));
    // More rows of the same result are no other result.
    let mut r = Rig::with_rows(9);
    r.app.grid().unwrap().total = 12;
    r.typed("/");
    let (tab, gen_id) = (r.app.tab().id, r.app.grid().unwrap().gen_id);
    r.app.update(Msg::Rows { tab, gen_id, start: 9, reset: false, res: Ok((rows(9, 3), 12)), last: true });
    assert!(r.app.overlay.is_some());
}

/// Enter in "Run this query?" must not run what the AI put there meanwhile.
#[test]
fn a_yes_is_for_the_query_it_was_asked_about() {
    let mut r = Rig::new(120, 40);
    r.typed("select * from shop.orders");
    let id = at_work(&mut r);
    r.dry(1 << 40, vec![]);
    r.key(KeyCode::F(5), KeyModifiers::NONE);
    assert!(r.screen().contains("Run this query?"));
    drafted(&mut r, id, "select * from shop.customers");
    assert!(r.app.overlay.is_none() && toast(&r).contains("nothing was run"), "{}", toast(&r));
    r.typed("\n");
    assert!(matches!(r.app.q().unwrap().state, RunState::Idle));
}

#[test]
fn a_draft_never_replaces_what_was_edited_meanwhile() {
    let mut r = Rig::new(120, 40);
    r.typed("select 1");
    let id = at_work(&mut r);
    r.typed("0");
    drafted(&mut r, id, "select 2");
    assert_eq!(r.text(), "select 10");
    assert!(toast(&r).contains("draft is in the tab"), "{}", toast(&r));
    assert!(r.app.tabs.iter().any(|t| matches!(&t.kind, TabKind::Query(q) if q.ed.text() == "select 2")));

    // Another statement was added: the draft still finds its own.
    let mut r = Rig::new(120, 40);
    r.typed("select 1");
    let id = at_work(&mut r);
    r.typed(";\nselect 5");
    drafted(&mut r, id, "select 2");
    assert_eq!(r.text(), "select 2;\nselect 5");

    // An answer of the chat that applies itself, too.
    let mut r = Rig::new(120, 40);
    r.typed("select 1;\nselect 5");
    r.app.q().unwrap().ed.cur = 0;
    let id = at_work(&mut r);
    let q = r.app.q().unwrap();
    q.ai_thread.auto_apply = true;
    q.ed.cur = q.ed.text().len();
    r.app.update(Msg::AiChatDone { id, res: Ok(Box::new(AiChatResult { sql: Some("select 2".into()), ..Default::default() })) });
    assert_eq!(r.text(), "select 2;\nselect 5");
    // Applied by hand and taken back: the `;` stays between the two.
    let q = r.app.q().unwrap();
    q.ed.cur = 0;
    q.ai_thread.turns = vec![crate::app::ai_chat::AiTurn { sql: Some("select 3".into()), prev_sql: Some("select 2;".into()), ..Default::default() }];
    r.app.apply_turn_sql(0);
    assert_eq!(r.text(), "select 3;\nselect 5");
    r.app.q().unwrap().ed.cur = 0;
    r.app.revert_turn_sql(0);
    assert_eq!(r.text(), "select 2;\nselect 5");
}

#[test]
fn old_suggestions_do_not_outlive_their_text() {
    let mut r = Rig::new(120, 40);
    let id = {
        r.typed("select * from shop.orders where ci");
        assert!(r.app.q().unwrap().popup.is_some());
        at_work(&mut r)
    };
    drafted(&mut r, id, "é");
    assert!(r.app.q().unwrap().popup.is_none());
    r.key(KeyCode::Tab, KeyModifiers::NONE);
    r.screen();
}

/// Without a price nothing runs just because the key was pressed twice.
#[test]
fn a_query_that_was_never_priced_is_priced_or_asked_about() {
    let fail = |r: &mut Rig, why: &str| {
        let (tab, key) = (r.app.tab().id, r.app.q().unwrap().dry_key);
        r.app.update(Msg::Dry { tab, key, offset: 0, res: Err(anyhow::Error::msg(why.to_string())) });
    };
    let mut r = Rig::new(120, 40);
    r.typed("select * from shop.orders");
    fail(&mut r, "Network problem: connection refused");
    r.key(KeyCode::F(5), KeyModifiers::NONE);
    r.key(KeyCode::F(5), KeyModifiers::NONE);
    assert!(matches!(r.app.q().unwrap().dry, Dry::Pending) && !matches!(r.app.q().unwrap().state, RunState::Running { .. }));
    // The line is back, and the query is expensive.
    r.dry(1 << 40, vec![]);
    assert!(r.screen().contains("Run this query?"));

    let mut r = Rig::new(120, 40);
    r.typed("select * from shop.orders");
    fail(&mut r, "Unrecognized name: x");
    r.key(KeyCode::F(5), KeyModifiers::NONE);
    r.key(KeyCode::F(5), KeyModifiers::NONE);
    let s = r.screen();
    assert!(s.contains("Run it anyway?") && s.contains("nobody knows"), "{s}");
    r.typed("\n");
    assert!(matches!(r.app.q().unwrap().state, RunState::Running { .. }));
}

#[test]
fn a_chart_of_the_list_of_tables_has_no_tables() {
    let mut r = Rig::new(140, 40);
    r.app.act(Action::Browse);
    let tab = r.app.tab().id;
    let mut f = Frame::new(vec![Field::new("day", Ty::Date), Field::new("n", Ty::Int)]);
    f.cols[0].push_str("2026-01-01");
    f.cols[1].push_int(1);
    f.len = 1;
    if let TabKind::Catalog(g) = &mut r.app.tab().kind {
        assert!(g.top().cur().is_some());
        g.sheets.push(Sheet::new("numbers", Kind::Data, Arc::new(f)));
    }
    assert_eq!(r.app.tab().id, tab);
    assert!(r.app.browsed().is_none());
    r.click(MouseButton::Right, &Hit::GridCell(0, 0));
    r.key(KeyCode::Enter, KeyModifiers::NONE);
    r.screen();
}

// ---- answers with more rows than one page -----------------------------

/// BigQuery with an answer of `total` rows, in pages of up to 2,000.
fn long_answer(r: &mut Rig, total: u64) {
    let (bq, _) = r._rt.block_on(Slow::start(Duration::ZERO, move |line, body| {
        let arg = |k: &str| line.split([' ', '?', '&']).find_map(|a| a.strip_prefix(k)?.strip_prefix('=')?.parse::<u64>().ok());
        if line.starts_with("POST") && line.contains("/jobs") {
            return json!({"statistics": {"query": {"totalBytesProcessed": "0", "statementType": "SELECT"}}});
        }
        let from = arg("startIndex").unwrap_or(0);
        let most = arg("maxResults").or_else(|| serde_json::from_str::<serde_json::Value>(body).ok()?["maxResults"].as_u64()).unwrap_or(2000);
        let rows: Vec<_> = (from..total.min(from + most.min(2000))).map(|i| json!({"f": [{"v": i.to_string()}, {"v": "1"}]})).collect();
        json!({
            "jobComplete": true, "totalRows": total.to_string(), "jobReference": {"projectId": "p", "jobId": "j"},
            "schema": {"fields": [{"name": "id", "type": "INTEGER"}, {"name": "n", "type": "INTEGER"}]}, "rows": rows,
        })
    }));
    r.app.bq = bq;
}

fn dashboard(r: &mut Rig, dir: &std::path::Path, kind: WidgetKind) {
    let w = WidgetDef {
        id: "w".into(),
        title: "Orders".into(),
        kind,
        width: CardWidth::Full,
        sql: "select id, n from t".into(),
        chart: Some(ChartCfg { bars: false, x: "id".into(), y: vec!["n".into()], split: None, agg: "sum".into(), grain: "auto".into() }),
        ..Default::default()
    };
    let def = DashboardDef { name: "D".into(), project: "p".into(), widgets: vec![w], ..Default::default() };
    let dry = DryRun { bytes: 0, precise: true, statement: "SELECT".into(), ..Default::default() };
    r.app.open_dashboard_with_drys(dir.join("d.toml"), def, vec![Some(dry)]);
    r.typed("r");
    wait_for(r, |a| matches!(&a.tab().kind, TabKind::Dashboard(d) if d.widgets[0].frame.is_some() || d.widgets[0].error.is_some()));
}

fn widget(r: &mut Rig) -> (usize, u64) {
    let TabKind::Dashboard(d) = &r.app.tab().kind else { panic!() };
    let w = &d.widgets[0];
    (w.frame.as_ref().unwrap_or_else(|| panic!("{:?}", w.error)).len, w.total)
}

#[test]
fn a_chart_of_a_dashboard_adds_up_all_rows_or_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let mut r = Rig::new(120, 40);
    long_answer(&mut r, 5_500);
    dashboard(&mut r, dir.path(), WidgetKind::Chart);
    assert_eq!(widget(&mut r), (5_500, 5_500));
    assert!(!r.screen().contains("rows only"));

    // Zoomed in, the chart lies on its rows: `q` leaves it in one press.
    r.key(KeyCode::Enter, KeyModifiers::NONE);
    let TabKind::Dashboard(d) = &r.app.tab().kind else { panic!() };
    let g = d.zoom_grid.as_ref().unwrap();
    assert_eq!((g.sheets.len(), g.sheets[0].frame.len, g.total, g.sheets[1].chart.is_some()), (2, 5_500, 5_500, true));
    r.screen();
    r.typed("q");
    assert!(matches!(&r.app.tab().kind, TabKind::Dashboard(d) if d.zoomed.is_none()));

    let mut r = Rig::new(120, 40);
    long_answer(&mut r, 60_000);
    dashboard(&mut r, dir.path(), WidgetKind::Chart);
    assert_eq!(widget(&mut r), (50_000, 60_000));
    let s = r.screen();
    assert!(s.contains("first 50,000 of 60") && s.contains("rows only"), "{s}");

    // A table shows the first ones and says how many there are.
    let mut r = Rig::new(120, 40);
    long_answer(&mut r, 5_500);
    dashboard(&mut r, dir.path(), WidgetKind::Table);
    assert_eq!(widget(&mut r), (2_000, 5_500));
    assert!(r.screen().contains("5,500 rows"));
}

fn verified(before: (Frame, u64), after: (Frame, u64)) -> String {
    use crate::grid::diff::{Side, compare};
    let side = |name: &str, (f, total): (Frame, u64)| Side { name: name.into(), frame: Arc::new(f), total };
    let sheet = compare(&side("Before", before), &side("After", after), &[]).unwrap();
    let mut r = Rig::with_rows(3);
    let tab = r.app.tab().id;
    r.app.update(Msg::VerifyRefactorDone { tab, res: Ok(Box::new(sheet)) });
    assert_eq!(r.app.q().unwrap().past.len(), 1, "the result before stays at hand");
    r.screen();
    toast(&r)
}

#[test]
fn a_refactor_is_only_identical_when_everything_was_compared() {
    let all = |n: i64| (rows(0, n), n as u64);
    assert!(verified(all(9), all(9)).starts_with("✓ Refactor verified identical"));
    let t = verified((rows(0, 9), 500), (rows(0, 9), 500));
    assert!(t.starts_with("The first 9 of 500 rows are the same"), "{t}");
    let t = verified((rows(0, 9), 500), (rows(0, 9), 400));
    assert!(t.starts_with("Not the same: 500 rows before and 400 after"), "{t}");
    // A column is missing.
    let mut f = Frame::new(vec![Field::new("id", Ty::Int)]);
    (0..9).for_each(|i| f.cols[0].push_int(i));
    f.len = 9;
    let t = verified(all(9), (f, 9));
    assert!(t.starts_with("Refactor diff") && t.contains("columns +0 −1"), "{t}");
}

// ---- files ------------------------------------------------------------

#[test]
fn a_file_is_not_replaced_without_asking() {
    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join("query_1.sql");
    std::fs::write(&old, "select 'months of work'\n").unwrap();
    let mut r = Rig::new(120, 40);
    r.app.cfg.queries_dir = dir.path().display().to_string();
    r.typed("select 1");
    r.app.act(Action::SaveFile);
    r.typed("\n");
    assert!(toast(&r).contains("exists already") && std::fs::read_to_string(&old).unwrap().contains("months"), "{}", toast(&r));
    // Another name needs no answer, and the same key again is one.
    r.typed("\n");
    assert_eq!(std::fs::read_to_string(&old).unwrap(), "select 1\n");

    // Its own file is saved at once, and then nothing is unsaved.
    r.typed("0");
    let dirty = |r: &mut Rig| r.app.q().is_some_and(|q| q.saved_version != Some(q.ed.version));
    assert!(dirty(&mut r));
    r.ctrl('s');
    assert_eq!(std::fs::read_to_string(&old).unwrap(), "select 10\n", "{} {}", toast(&r), r.text());
    assert!(!dirty(&mut r));

    // Somebody else changed it: ask, and take any other key for a no.
    std::fs::write(&old, "select 'a colleague'\n").unwrap();
    r.typed("1");
    r.ctrl('s');
    assert!(toast(&r).contains("other changes on disk"), "{}", toast(&r));
    r.typed("2");
    r.ctrl('s');
    assert_eq!(std::fs::read_to_string(&old).unwrap(), "select 'a colleague'\n");
    r.ctrl('s');
    assert_eq!(std::fs::read_to_string(&old).unwrap(), "select 1012\n");
}

#[test]
fn a_tab_of_an_earlier_session_knows_its_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.sql");
    std::fs::write(&path, "select 1\n").unwrap();
    let mut r = Rig::new(120, 40);
    let tab = |sql: &str| SavedTab { title: "a".into(), sql: sql.into(), project: "p".into(), path: path.display().to_string(), ..Default::default() };
    for (sql, same) in [("select 1", true), ("select 2", false)] {
        r.app.restore_workspace_tab(tab(sql));
        r.app.active = r.app.tabs.len() - 1;
        let q = r.app.q().unwrap();
        assert_eq!((q.file_was.is_some(), q.saved_version == Some(q.ed.version)), (same, same));
    }
    // Which of the two is newer is not known.
    r.ctrl('s');
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "select 1\n");
    r.ctrl('s');
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "select 2\n");
    // Closed and opened again it still belongs to its file.
    r.app.close_tab();
    r.app.reopen();
    let q = r.app.q().unwrap();
    assert!(q.file_path.as_ref() == Some(&path) && q.file_was.is_some());
    // A relative path means another file when bqx is started elsewhere.
    r.app.q().unwrap().link("b.sql".into(), String::new());
    assert!(r.app.q().unwrap().file_path.as_ref().unwrap().is_absolute());
}

#[test]
fn a_dashboard_is_deleted_by_the_second_press_only() {
    let dir = tempfile::tempdir().unwrap();
    let mut r = Rig::new(120, 40);
    r.app.cfg.dashboards_dir = dir.path().display().to_string();
    let def = DashboardDef { name: "Sales".into(), project: "p".into(), ..Default::default() };
    let path = crate::dashboard::save_new(dir.path(), &def).unwrap();
    r.app.act(Action::Dashboards);
    r.typed("sales");
    r.ctrl('d');
    assert!(path.is_file() && toast(&r).contains("Ctrl+D again") && r.app.overlay.is_some(), "{}", toast(&r));
    // Another key in between is a no.
    r.key(KeyCode::Down, KeyModifiers::NONE);
    r.key(KeyCode::Up, KeyModifiers::NONE);
    r.ctrl('d');
    assert!(path.is_file());
    r.ctrl('d');
    assert!(!path.is_file());
}

/// A window of bqx on the files in `dir`.
fn window(dir: &std::path::Path) -> Rig {
    let mut r = Rig::new(120, 30);
    let (tx, rx) = std::sync::mpsc::channel();
    let cfg = Config { project: Some("p".into()), vim: false, knowledge_dir: "/dev/null/notes".into(), ..Default::default() };
    r.app = App::new(cfg, Store::open(dir).unwrap(), r._rt.handle().clone(), tx).unwrap();
    r._rx = rx;
    r
}

/// Where a window is, and what its first tab says.
fn at(r: &mut Rig) -> (String, String) {
    (r.app.workspace.clone(), r.app.q().unwrap().ed.text().to_string())
}

fn is(name: &str, sql: &str) -> (String, String) {
    (name.into(), sql.into())
}

fn workspaces(r: &Rig) -> Vec<String> {
    r.app.store.list_workspaces().unwrap().into_iter().map(|w| w.name).collect()
}

#[test]
fn a_second_window_gets_a_workspace_of_its_own() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = window(dir.path());
    a.typed("select 'first'");
    a.app.project = "shop".into();
    a.app.q().unwrap().project = "shop".into();
    a.app.save_tabs();
    assert_eq!((a.app.workspace.as_str(), toast(&a).as_str()), ("default", ""));

    let mut b = window(dir.path());
    assert_eq!((at(&mut b), b.app.project.as_str()), (is("default 2", ""), "shop"));
    assert!(toast(&b).contains("\"default\" is open in another window"), "{}", toast(&b));
    let s = b.screen();
    assert!(s.contains("◈ default 2") && s.contains("This one has tabs of its own, as \"default 2\""), "{s}");
    b.typed("select 'second'");
    b.app.save_tabs();
    let c = window(dir.path());
    assert_eq!(c.app.workspace, "default 3");

    // However the windows are closed, each finds its tabs again.
    a.app.save_tabs();
    b.app.save_tabs();
    drop((a, b, c));
    let mut a = window(dir.path());
    let mut b = window(dir.path());
    assert_eq!(at(&mut a), is("default", "select 'first'"));
    assert_eq!(at(&mut b), is("default 2", "select 'second'"));
}

#[test]
fn an_unused_second_workspace_leaves_nothing_behind() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = window(dir.path());
    a.app.save_tabs();
    let mut b = window(dir.path());
    b.app.save_tabs();
    assert_eq!(workspaces(&a), ["default"]);
    b.app.act(Action::Workspaces);
    let s = b.screen();
    assert!(s.contains("● default 2  empty") && s.contains("◈ default  "), "{s}");
    b.key(KeyCode::Esc, KeyModifiers::NONE);
    b.typed("select 1");
    b.app.save_tabs();
    assert_eq!(workspaces(&a), ["default", "default 2"]);
    b.app.q().unwrap().ed.set("");
    b.app.save_tabs();
    assert_eq!(workspaces(&a), ["default"]);
    // One that the user made stays, empty or not.
    b.app.create_workspace("ideas");
    b.app.save_tabs();
    assert_eq!(workspaces(&a), ["default", "ideas"]);
}

#[test]
fn a_workspace_of_another_window_is_shared_only_after_a_second_enter() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = window(dir.path());
    a.typed("select 'first'");
    a.app.save_tabs();
    let mut b = window(dir.path());
    let enter = |r: &mut Rig| r.key(KeyCode::Enter, KeyModifiers::NONE);
    b.app.act(Action::Workspaces);
    let s = b.screen();
    assert!(s.contains("other window"), "{s}");
    b.typed("default");
    b.key(KeyCode::Down, KeyModifiers::NONE);
    b.key(KeyCode::Up, KeyModifiers::NONE);
    enter(&mut b);
    assert_eq!(b.app.workspace, "default 2");
    assert!(b.app.overlay.is_some() && toast(&b).contains("Enter again shares it"), "{}", toast(&b));
    enter(&mut b);
    assert_eq!(at(&mut b), is("default", "select 'first'"));

    // Whoever saves last wins, and neither can pull it away from the other.
    b.typed(" -- b");
    b.app.save_tabs();
    a.app.save_tabs();
    assert_eq!(a.app.store.load_workspace("default").unwrap().1[0].sql, "select 'first'");
    for r in [&mut a, &mut b] {
        r.app.rename_workspace("default", "mine");
        assert!(toast(r).contains("Close it there first"));
    }
    // The first window is gone, the second still holds the workspace.
    drop(a);
    let c = window(dir.path());
    assert_eq!(c.app.workspace, "default 2");
    b.app.rename_workspace("default", "mine");
    assert_eq!(b.app.workspace, "mine");
    assert!(c.app.store.taken("mine") && !c.app.store.taken("default"));
}

#[test]
fn a_new_workspace_with_the_name_of_an_open_one_asks_first() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = window(dir.path());
    a.app.create_workspace("board");
    let mut b = window(dir.path());
    assert_eq!(b.app.workspace, "board 2");
    b.app.new_workspace_prompt("board");
    b.key(KeyCode::Enter, KeyModifiers::NONE);
    assert!(b.app.workspace == "board 2" && b.app.overlay.is_some());
    b.key(KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(b.app.workspace, "board");
    // Deleting the one you are in never leads into that of another window.
    b.app.create_workspace("scratch");
    a.app.switch_workspace("default");
    let mut c = window(dir.path());
    c.app.switch_workspace("board");
    b.app.delete_workspace("scratch");
    assert_eq!(b.app.workspace, "scratch", "{}", toast(&b));
    drop(c);
    b.app.delete_workspace("scratch");
    assert_eq!(b.app.workspace, "board");
}

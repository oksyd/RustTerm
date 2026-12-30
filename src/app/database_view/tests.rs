use super::*;
use gpui::{px, size};
use rustterm::config::SqliteConfig;

pub(super) fn database_pane(
    app: &mut gpui::TestAppContext,
) -> (Entity<DatabaseView>, &mut gpui::VisualTestContext) {
    app.background_executor.allow_parking();
    let directory = tempfile::tempdir().unwrap();
    let paths =
        rustterm::config::AppPaths::discover(Some(directory.path().join("config"))).unwrap();
    let (view, cx) = app.add_window_view(|window, cx| {
        DatabaseView::new(
            1,
            DatabaseLaunch {
                config: DatabaseConfig::Sqlite(SqliteConfig::default()),
                secret: Secret::new(String::new()),
                ssh: None,
            },
            WindowState::new(window, &paths),
            window,
            cx,
        )
    });
    view.update_in(cx, |view, window, cx| {
        view.disconnect(cx);
        window.activate_window();
    });
    cx.simulate_resize(size(px(960.), px(640.)));
    cx.run_until_parked();
    (view, cx)
}

fn results_pane(
    app: &mut gpui::TestAppContext,
) -> (Entity<DatabaseView>, &mut gpui::VisualTestContext) {
    let (view, cx) = database_pane(app);
    view.update_in(cx, |view, window, cx| {
        view.select_document(0, window, cx);
        let table = ResultSet {
            columns: vec!["title".into(), "note".into()],
            rows: vec![
                vec![Some("one".into()), None],
                vec![Some("two".into()), Some("last".into())],
            ],
            ..Default::default()
        };
        view.documents[0].install_output(
            QueryOutput {
                results: vec![table.clone(), table],
                elapsed: Default::default(),
            },
            cx,
        );
        assert!(view.select_grid_cell(1, 0, window, cx));
    });
    cx.run_until_parked();
    (view, cx)
}

// GPUI reuses both frame buffers without clearing their debug selector maps.
// The result status is laid out every frame, so its position also tests badge removal.
fn result_status_left(cx: &mut gpui::VisualTestContext) -> gpui::Pixels {
    cx.debug_bounds("database-result-status")
        .expect("result status")
        .left()
}

#[gpui::test]
fn changing_the_sql_labels_previous_results_without_losing_the_selection(
    app: &mut gpui::TestAppContext,
) {
    let (view, cx) = results_pane(app);
    assert!(cx.debug_bounds("database-previous-results").is_none());
    let current = result_status_left(cx);
    let submitted_revision = view.read_with(cx, |view, _| view.documents[0].editor_revision);
    view.update_in(cx, |view, _, cx| {
        view.documents[0]
            .sql_input
            .update(cx, |input, cx| input.insert_text("SELECT 42", cx));
    });
    cx.run_until_parked();
    let badge = cx
        .debug_bounds("database-previous-results")
        .expect("old SQL results must be visibly identified");
    assert!(badge.left() == current && badge.right() < result_status_left(cx));
    view.read_with(cx, |view, _| {
        assert_eq!(view.documents[0].selected_cell, Some((1, 0)))
    });
    // A response can arrive after the user edited the next query.
    view.update_in(cx, |view, _, cx| {
        let document = &mut view.documents[0];
        let output = document.output.as_deref().unwrap().clone();
        document.install_output_at_revision(output, submitted_revision, cx);
        cx.notify();
    });
    cx.run_until_parked();
    assert!(result_status_left(cx) > current);
    view.update_in(cx, |view, _, cx| {
        let document = &mut view.documents[0];
        let output = document.output.as_deref().unwrap().clone();
        document.install_output(output, cx);
        cx.notify();
    });
    cx.run_until_parked();
    view.read_with(cx, |view, _| {
        let document = &view.documents[0];
        assert_eq!(
            document.output_editor_revision,
            Some(document.editor_revision)
        );
    });
    assert_eq!(result_status_left(cx), current);
}

#[gpui::test]
fn rejected_rerun_keeps_the_previous_grid_only_on_its_query_tab(app: &mut gpui::TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let (config, client) = sqlite_fixture(&directory);
    let (view, cx) = results_pane(app);
    let current = result_status_left(cx);
    view.update_in(cx, |view, _, cx| {
        view.config = config;
        view.client = Some(client);
        view.state = State::Connected;
        view.documents[0]
            .sql_input
            .update(cx, |input, cx| input.set_value("SELECT 1", cx));
        view.documents[0]
            .row_limit
            .update(cx, |input, cx| input.set_value("0", cx));
        view.run_sql(cx);
        assert!(view.documents[0].error.is_some());
        assert_eq!(view.documents[0].selected_cell, Some((1, 0)));
    });
    cx.run_until_parked();
    let previous = result_status_left(cx);
    assert!(previous > current);
    view.update_in(cx, |view, window, cx| {
        let output = view.documents[0].output.as_ref().unwrap().clone();
        view.new_query(window, cx);
        view.documents[1].install_output(output.as_ref().clone(), cx);
    });
    cx.run_until_parked();
    assert_eq!(result_status_left(cx), current);
    view.update_in(cx, |view, window, cx| view.select_document(0, window, cx));
    cx.run_until_parked();
    assert_eq!(result_status_left(cx), previous);
}

#[gpui::test]
fn copying_a_database_address_keeps_the_query_ready_for_typing(app: &mut gpui::TestAppContext) {
    let (view, cx) = results_pane(app);
    view.update_in(cx, |view, window, cx| {
        view.config = DatabaseConfig::Sqlite(SqliteConfig {
            path: "reports.db".into(),
            ..Default::default()
        });
        view.documents[0].sql_input.update(cx, |input, cx| {
            input.set_value("SELECT 1", cx);
            input.select_all(cx);
            input.focus_handle().focus(window, cx);
        });
        cx.notify();
    });
    cx.run_until_parked();
    let copy = cx
        .debug_bounds(i18n_key::WORKSPACE_COPY_CONNECTION_ADDRESS)
        .unwrap();
    cx.simulate_click(copy.center(), Default::default());
    cx.run_until_parked();
    assert_eq!(
        cx.read_from_clipboard()
            .and_then(|item| item.text())
            .as_deref(),
        Some("reports.db")
    );
    cx.simulate_input("SELECT 2");
    cx.run_until_parked();
    view.read_with(cx, |view, cx| {
        assert_eq!(view.documents[0].sql_input.read(cx).value(), "SELECT 2");
    });
}

#[gpui::test]
fn grid_copy_preserves_the_selected_cell_and_leaves_text_input_alone(
    app: &mut gpui::TestAppContext,
) {
    let (view, cx) = results_pane(app);
    let clipboard = |cx: &gpui::App| cx.read_from_clipboard().and_then(|item| item.text());
    cx.simulate_keystrokes("ctrl-c");
    assert_eq!(cx.read(clipboard).as_deref(), Some("two"));
    view.update_in(cx, |view, window, cx| {
        view.documents[0].sql_input.update(cx, |input, cx| {
            input.set_value("SELECT 42", cx);
            input.select_all(cx);
            input.focus_handle().focus(window, cx);
        });
    });
    cx.simulate_keystrokes("ctrl-c");
    assert_eq!(cx.read(clipboard).as_deref(), Some("SELECT 42"));
}

#[gpui::test]
fn grid_navigation_tracks_the_sorted_and_filtered_position_without_rescanning(
    app: &mut gpui::TestAppContext,
) {
    let (view, cx) = results_pane(app);
    view.update_in(cx, |view, _, cx| {
        view.sort_rows(0, cx);
        view.sort_rows(0, cx);
        assert_eq!(view.documents[0].visible_rows, [1, 0]);
    });
    keyboard::ROW_SCANS.set(0);
    cx.simulate_keystrokes("down right up left down");
    view.read_with(cx, |view, _| {
        assert_eq!(view.documents[0].selected_cell, Some((0, 0)))
    });
    assert_eq!(keyboard::ROW_SCANS.get(), 0);
    view.update_in(cx, |view, _, cx| {
        let doc = &mut view.documents[0];
        doc.result_filter
            .update(cx, |input, cx| input.set_value("one", cx));
        doc.filter_rows(cx);
        assert_eq!(doc.visible_rows, [0]);
    });
    keyboard::ROW_SCANS.set(0);
    cx.simulate_keystrokes("end up home right");
    view.read_with(cx, |view, _| {
        assert_eq!(view.documents[0].selected_cell, Some((0, 1)))
    });
    assert_eq!(keyboard::ROW_SCANS.get(), 0);
}

#[gpui::test]
fn narrowing_a_loaded_result_only_searches_the_remaining_candidates(
    app: &mut gpui::TestAppContext,
) {
    let (view, cx) = results_pane(app);
    view.update_in(cx, |view, _, cx| {
        let mut filter = |query: &str, expected: &[usize]| {
            let doc = &mut view.documents[0];
            doc.result_filter
                .update(cx, |input, cx| input.set_value(query, cx));
            results::FILTER_VISITS.set(0);
            doc.filter_rows(cx);
            assert_eq!(doc.visible_rows, expected);
            results::FILTER_VISITS.get()
        };
        filter("T", &[1]);
        assert_eq!(filter("Tw", &[1]), 1);
        assert_eq!(filter("twice", &[]), 1);
        assert_eq!(filter("twice!", &[]), 0);
        filter("O", &[0, 1]);
        filter("NULL", &[0]);
        filter("", &[0, 1]);
        view.sort_rows(0, cx);
        view.sort_rows(0, cx);
        let doc = &mut view.documents[0];
        doc.result_filter
            .update(cx, |input, cx| input.set_value("o", cx));
        doc.filter_rows(cx);
        assert_eq!(doc.visible_rows, [1, 0]);
        doc.result_filter
            .update(cx, |input, cx| input.set_value("on", cx));
        doc.filter_rows(cx);
        assert_eq!(doc.visible_rows, [0]);
    });
}

#[gpui::test]
fn switching_script_results_keeps_each_filter_selection_and_sort_independent(
    app: &mut gpui::TestAppContext,
) {
    let (view, cx) = results_pane(app);
    view.update_in(cx, |view, _, cx| {
        view.documents[0]
            .result_filter
            .update(cx, |input, cx| input.set_value("tw", cx));
        view.sort_rows(0, cx);
        assert_eq!(view.documents[0].visible_rows, [1]);
        view.select_result(1, cx);
        assert_eq!(view.documents[0].visible_rows, [0, 1]);
        assert!(view.documents[0].result_filter.read(cx).value().is_empty());
        assert_eq!(view.documents[0].selected_cell, None);
        view.select_result(0, cx);
        let doc = &view.documents[0];
        assert_eq!(doc.result_filter.read(cx).value(), "tw");
        assert_eq!(doc.sort, Some((0, false)));
        assert_eq!(doc.selected_cell, Some((1, 0)));
        assert_eq!(doc.visible_rows, [1]);
    });
}

#[gpui::test]
fn escape_leaves_a_local_search_and_restores_loaded_rows(app: &mut gpui::TestAppContext) {
    let (view, cx) = results_pane(app);
    view.update_in(cx, |view, window, cx| {
        view.documents[0].search_open = true;
        view.documents[0].result_filter.update(cx, |input, cx| {
            input.set_value("none", cx);
            input.focus_handle().focus(window, cx);
        });
        view.filter_rows(cx);
        assert!(view.documents[0].visible_rows.is_empty());
    });
    cx.simulate_keystrokes("escape");
    view.read_with(cx, |view, cx| {
        assert_eq!(view.documents[0].visible_rows, [0, 1]);
        assert!(view.documents[0].result_filter.read(cx).value().is_empty());
    });
}

#[gpui::test]
fn a_result_context_menu_copies_only_the_chosen_row(app: &mut gpui::TestAppContext) {
    let (_, cx) = results_pane(app);
    let first = cx
        .debug_bounds("database-cell-0-1")
        .expect("grid is visible")
        .center();
    cx.simulate_mouse_down(first, gpui::MouseButton::Right, Default::default());
    cx.simulate_mouse_up(first, gpui::MouseButton::Right, Default::default());
    cx.simulate_keystrokes("ctrl-enter");
    cx.run_until_parked();
    let copy = cx
        .debug_bounds("database-copy-row")
        .expect("row actions")
        .center();
    cx.simulate_click(copy, Default::default());
    let copied = cx.read(|cx| cx.read_from_clipboard().and_then(|item| item.text()));
    assert_eq!(copied.as_deref(), Some("one\t\\N"));
}

pub(super) fn sqlite_fixture(directory: &tempfile::TempDir) -> (DatabaseConfig, DatabaseClient) {
    let config = SqliteConfig {
        path: directory.path().join("sample.sqlite"),
        read_only: false,
        ..Default::default()
    };
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            rustterm::database::create_sqlite(config.clone())
                .await
                .unwrap();
            let config = DatabaseConfig::Sqlite(config);
            let client = DatabaseClient::connect(config.clone(), Secret::new(String::new()), None)
                .await
                .unwrap();
            (config, client)
        })
}

fn sql_editor<'a>(
    app: &'a mut gpui::TestAppContext,
    directory: &tempfile::TempDir,
) -> (Entity<DatabaseView>, &'a mut gpui::VisualTestContext) {
    let (config, client) = sqlite_fixture(directory);
    let (view, cx) = results_pane(app);
    view.update_in(cx, |view, window, cx| {
        view.config = config;
        view.client = Some(client);
        view.state = State::Connected;
        view.documents[0].sql_input.update(cx, |input, cx| {
            input.set_value("SELECT 1", cx);
            input.focus_handle().focus(window, cx);
        });
        cx.notify();
    });
    cx.run_until_parked();
    (view, cx)
}

#[gpui::test]
fn run_waits_for_a_fresh_click_after_a_pending_sql_paste(app: &mut gpui::TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let (view, cx) = sql_editor(app, &directory);
    let copy = cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
    cx.simulate_keystrokes("ctrl-a ctrl-v");
    cx.run_until_parked();
    let run = cx.debug_bounds("database-run").unwrap().center();
    cx.simulate_click(run, Default::default());
    cx.update(|_, cx| copy.publish("SELECT 2".into(), cx));
    cx.run_until_parked();
    view.read_with(cx, |view, cx| {
        assert!(view.documents[0].history.is_empty());
        assert_eq!(view.documents[0].sql_input.read(cx).value(), "SELECT 2");
    });
    cx.simulate_click(run, Default::default());
    view.update_in(cx, |view, _, cx| {
        assert_eq!(view.documents[0].history, ["SELECT 2"]);
        view.disconnect(cx);
    });
}

#[gpui::test]
fn rejected_sql_paste_cannot_run_the_previous_selection_or_script(app: &mut gpui::TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let (view, cx) = sql_editor(app, &directory);
    crate::app::text_input::paste_oversized_text(cx);
    cx.simulate_keystrokes("ctrl-enter");
    for id in ["database-run", "database-run-script"] {
        let button = cx.debug_bounds(id).unwrap();
        cx.simulate_click(button.center(), Default::default());
        cx.run_until_parked();
    }
    view.update_in(cx, |view, window, cx| {
        let doc = &view.documents[0];
        assert!(doc.history.is_empty(), "ran {:?}", doc.history);
        assert!(doc.error.is_some());
        assert_eq!(doc.sql_input.read(cx).value(), "SELECT 1");
        doc.sql_input.read(cx).focus_handle().focus(window, cx);
    });
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("SELECT 2");
    cx.simulate_keystrokes("ctrl-enter");
    view.update_in(cx, |view, _, cx| {
        assert_eq!(view.documents[0].history, ["SELECT 2"]);
        view.disconnect(cx);
    });
}

#[gpui::test]
fn ctrl_enter_can_only_submit_sql_from_a_visible_query_editor(app: &mut gpui::TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let (config, client) = sqlite_fixture(&directory);
    let (view, cx) = results_pane(app);
    view.update_in(cx, |view, window, cx| {
        view.config = config;
        view.client = Some(client);
        view.state = State::Connected;
        view.documents[0]
            .sql_input
            .update(cx, |input, cx| input.set_value("SELECT 1", cx));
        view.documents[0].editor_open = false;
        view.focus.focus(window, cx);
        cx.notify();
    });
    cx.simulate_keystrokes("ctrl-enter");
    view.update_in(cx, |view, window, cx| {
        assert!(
            view.documents[0].history.is_empty(),
            "hidden editor executed"
        );
        view.documents[0].editor_open = true;
        view.documents[0]
            .row_limit
            .read(cx)
            .focus_handle()
            .focus(window, cx);
        cx.notify();
    });
    cx.simulate_keystrokes("ctrl-enter");
    view.update_in(cx, |view, window, cx| {
        assert!(view.documents[0].history.is_empty(), "row limit ran SQL");
        view.documents[0]
            .sql_input
            .read(cx)
            .focus_handle()
            .focus(window, cx);
    });
    cx.simulate_keystrokes("ctrl-enter");
    view.update_in(cx, |view, _, cx| {
        assert_eq!(view.documents[0].history, ["SELECT 1"]);
        view.disconnect(cx);
    });
}

#[gpui::test]
fn new_grids_size_to_the_data_and_keep_user_widths_for_a_matching_schema(
    app: &mut gpui::TestAppContext,
) {
    let (view, cx) = database_pane(app);
    view.update_in(cx, |view, window, cx| {
        view.select_document(0, window, cx);
        let output = |name: &str, value: &str| QueryOutput {
            results: vec![ResultSet {
                columns: vec!["id".into(), name.into(), "memo".into()],
                rows: vec![vec![
                    Some("7".into()),
                    Some(value.into()),
                    Some("说明文档".repeat(2048)),
                ]],
                ..Default::default()
            }],
            elapsed: Default::default(),
        };
        view.documents[0].install_output(output("name", "Morgan Park"), cx);
        assert!(view.column_width(0) <= 80.);
        assert!(view.column_width(1) > view.column_width(0));
        assert!(view.column_width(2) > view.column_width(1));
        assert!(view.column_width(2) <= 320.);
        view.documents[0].column_widths[0][1] = sizing::ColumnWidth::User(271.);
        view.documents[0].install_output(output("name", "Morgan"), cx);
        assert_eq!(view.column_width(1), 271.);
        view.documents[0].install_output(output("age", "12"), cx);
        assert!(view.column_width(1) < 120.);
    });
}

#[gpui::test]
fn editor_auto_sizing_keeps_results_visible_and_respects_manual_drags(
    app: &mut gpui::TestAppContext,
) {
    let (view, cx) = results_pane(app);
    let divider = |cx: &mut gpui::VisualTestContext| {
        cx.debug_bounds("database-editor-divider").unwrap().center()
    };
    cx.simulate_resize(gpui::size(px(1000.), px(620.)));
    view.update_in(cx, |view, _, cx| view.set_layout_size((1000., 620.), cx));
    cx.run_until_parked();
    let start = divider(cx);
    assert!(
        start.y < px(300.),
        "default split leaves too few rows: {start:?}"
    );
    let target = start + gpui::point(px(0.), px(40.));
    cx.simulate_mouse_down(start, gpui::MouseButton::Left, Default::default());
    cx.simulate_mouse_move(target, gpui::MouseButton::Left, Default::default());
    cx.simulate_mouse_up(target, gpui::MouseButton::Left, Default::default());
    assert_eq!(divider(cx), target);
    cx.simulate_event(gpui::MouseDownEvent {
        position: target,
        modifiers: Default::default(),
        button: gpui::MouseButton::Left,
        click_count: 2,
        first_mouse: false,
    });
    cx.run_until_parked();
    assert_eq!(divider(cx), start);
}

#[gpui::test]
fn compact_query_toolbar_preserves_run_and_restore_actions_across_tabs(
    app: &mut gpui::TestAppContext,
) {
    let (view, cx) = results_pane(app);
    cx.simulate_resize(gpui::size(px(340.), px(400.)));
    view.update_in(cx, |view, _, cx| {
        view.set_browser_open(false);
        view.documents[0].history.push("select 1".into());
        view.set_layout_size((340., 400.), cx);
    });
    cx.run_until_parked();
    let expand = cx.debug_bounds("database-toggle-results").unwrap();
    let original = cx.debug_bounds("database-cell-0-0").unwrap().top();
    assert!(expand.right() <= px(340.), "{expand:?}");
    cx.simulate_click(expand.center(), Default::default());
    cx.run_until_parked();
    let expanded = cx.debug_bounds("database-cell-0-0").unwrap().top();
    assert!(expanded < original, "result area did not expand");
    view.read_with(cx, |view, _| assert!(!view.documents[0].editor_open));
    view.update_in(cx, |view, window, cx| view.new_query(window, cx));
    cx.run_until_parked();
    assert!(cx.debug_bounds("database-run").is_some());
    view.read_with(cx, |view, _| {
        assert!(view.documents[view.active_document].editor_open)
    });
    view.update_in(cx, |view, window, cx| view.select_document(0, window, cx));
    cx.run_until_parked();
    assert_eq!(
        cx.debug_bounds("database-cell-0-0").unwrap().top(),
        expanded
    );
    let restore = cx.debug_bounds("database-toggle-results").unwrap().center();
    cx.simulate_click(restore, Default::default());
    cx.run_until_parked();
    assert_eq!(
        cx.debug_bounds("database-cell-0-0").unwrap().top(),
        original
    );
}

#[gpui::test]
fn menu_paste_into_sql_waits_for_the_terminal_selection(app: &mut gpui::TestAppContext) {
    let (view, cx) = results_pane(app);
    let (input, copy) = view.update_in(cx, |view, window, cx| {
        let input = view.documents[0].sql_input.clone();
        input.update(cx, |input, cx| {
            input.set_value("draft", cx);
            input.select_all(cx);
        });
        cx.write_to_clipboard(ClipboardItem::new_string("SELECT 1".into()));
        let copy = crate::app::clipboard::SelectionBuffer::Clipboard.request(cx);
        view.paste_sql(window, cx);
        (input, copy)
    });
    input.read_with(cx, |field, _| assert_eq!(field.value(), "draft"));
    cx.update(|_, cx| copy.publish("SELECT 2".into(), cx));
    cx.run_until_parked();
    input.read_with(cx, |field, _| assert_eq!(field.value(), "SELECT 2"));
}

#[gpui::test]
fn paste_does_not_replace_the_sql_draft_behind_results_values_or_a_compact_browser(
    app: &mut gpui::TestAppContext,
) {
    let (view, cx) = results_pane(app);
    view.update_in(cx, |view, window, cx| {
        cx.write_to_clipboard(ClipboardItem::new_string("SELECT 2".into()));
        let input = view.documents[0].sql_input.clone();
        input.update(cx, |input, cx| {
            input.set_value("SELECT 1", cx);
            input.select_all(cx);
        });
        view.documents[0].editor_open = false;
        view.paste_sql(window, cx);
        assert_eq!(
            input.read(cx).value(),
            "SELECT 1",
            "pasting into results changed the draft"
        );
        assert!(!view.documents[0].editor_open);
        view.documents[0].editor_open = true;
        view.open_value(window, cx);
        view.paste_sql(window, cx);
        assert_eq!(input.read(cx).value(), "SELECT 1");
        assert!(view.documents[0].value_view.is_some());
        view.close_value(window, cx);
        view.set_layout_size((430., 410.), cx);
        view.set_browser_open(true);
        view.paste_sql(window, cx);
        assert_eq!(input.read(cx).value(), "SELECT 1");
        view.set_browser_open(false);
        input.read(cx).focus_handle().focus(window, cx);
        view.paste_sql(window, cx);
        assert_eq!(input.read(cx).value(), "SELECT 2");
    });
}

#[gpui::test]
fn overview_exposes_both_templates_in_a_split_without_creating_redundant_drafts(
    app: &mut gpui::TestAppContext,
) {
    let (view, cx) = database_pane(app);
    cx.simulate_resize(size(px(842.), px(476.)));
    view.update_in(cx, |view, _, cx| {
        view.page = WorkspacePage::Overview;
        view.set_layout_size((842., 476.), cx);
        cx.notify();
    });
    cx.run_until_parked();
    let second = cx.debug_bounds("database-template-1").unwrap();
    assert!(
        second.bottom() <= px(476.),
        "template hidden below fold {second:?}"
    );
    cx.simulate_click(second.center(), Default::default());
    view.read_with(cx, |view, cx| {
        assert_eq!(view.documents.len(), 1);
        let doc = &view.documents[0];
        assert_eq!(
            doc.sql_input.read(cx).value(),
            dialect::templates(view.engine())[1].sql
        );
        assert!(doc.dirty());
        assert!(view.busy.is_none() && doc.output.is_none());
    });
}

#[gpui::test]
fn opening_a_template_preserves_existing_sql_and_uses_only_an_empty_editor(
    app: &mut gpui::TestAppContext,
) {
    let (view, cx) = database_pane(app);
    view.update_in(cx, |view, window, cx| {
        view.page = WorkspacePage::Overview;
        view.open_query_text("SELECT 1".into(), window, cx);
        assert_eq!(view.documents.len(), 1);
        view.page = WorkspacePage::Overview;
        view.open_query_text("SELECT 2".into(), window, cx);
        assert_eq!(view.documents.len(), 2);
        assert_eq!(view.documents[0].sql_input.read(cx).value(), "SELECT 1");
        assert_eq!(view.documents[1].sql_input.read(cx).value(), "SELECT 2");
    });
}

#[gpui::test]
fn opening_and_restoring_a_sql_document_keeps_its_tab_in_view(app: &mut gpui::TestAppContext) {
    let (view, cx) = database_pane(app);
    view.update_in(cx, |view, window, cx| {
        view.set_layout_size((960., 640.), cx);
        for _ in 0..9 {
            view.new_query(window, cx);
        }
    });
    cx.run_until_parked();
    let last = cx.debug_bounds("database-document-10").expect("newest tab");
    assert!(last.right() <= px(960.), "last SQL tab is clipped {last:?}");
    view.update_in(cx, |view, window, cx| view.select_document(0, window, cx));
    cx.run_until_parked();
    let first = cx.debug_bounds("database-document-1").expect("first tab");
    assert!(
        first.left() >= px(0.) && first.right() <= px(960.),
        "first SQL tab is clipped {first:?}"
    );
}

#[gpui::test]
fn resizing_keeps_the_active_query_visible_and_remembers_wide_sidebar_preferences(
    app: &mut gpui::TestAppContext,
) {
    let (view, cx) = results_pane(app);
    view.update_in(cx, |view, window, cx| {
        view.set_layout_size((524., 490.), cx);
        assert!(
            view.document_visible(),
            "the browser displaced the query on resize"
        );
        view.open_search(window, cx);
        assert!(!view.document_visible());
        view.select_document(0, window, cx);
        assert!(view.document_visible());
        view.set_layout_size((1010., 600.), cx);
        assert!(view.browser_open() && view.document_visible());
    });
}

#[gpui::test]
fn folding_sql_json_and_switching_views_keeps_the_exact_value_on_copy(
    app: &mut gpui::TestAppContext,
) {
    const CELL: &str = r#"  { "item":{"price":120.000,"price":1.5},"name":"红茶" } "#;
    let (view, cx) = results_pane(app);
    view.update_in(cx, |view, window, cx| {
        let doc = &mut view.documents[0];
        let mut output = doc.output.as_deref().unwrap().clone();
        output.results[0].rows[1][0] = Some(CELL.to_owned());
        doc.install_output(output, cx);
        assert!(view.select_grid_cell(1, 0, window, cx));
        view.open_value(window, cx);
    });
    cx.simulate_resize(size(px(392.), px(350.)));
    view.update_in(cx, |view, _, cx| view.set_layout_size((392., 350.), cx));
    cx.run_until_parked();
    for action in [
        "json-fold-all",
        "database-preview-raw",
        "database-preview-json",
        "database-full-value-copy",
    ] {
        let target = cx
            .debug_bounds(action)
            .unwrap_or_else(|| panic!("missing {action}"));
        assert!(
            target.left() >= px(0.) && target.right() <= px(392.),
            "{action}: {target:?}"
        );
        cx.simulate_click(target.center(), Default::default());
        cx.run_until_parked();
    }
    view.update(cx, |_, cx| {
        assert_eq!(
            cx.read_from_clipboard().and_then(|i| i.text()).as_deref(),
            Some(CELL)
        )
    });
    cx.simulate_keystrokes("escape");
    view.read_with(cx, |view, _| {
        assert!(view.documents[0].value_view.is_none());
        assert_eq!(view.documents[0].selected_cell, Some((1, 0)));
    });
}

#[gpui::test]
fn wide_grids_reveal_and_copy_the_correct_column_without_laying_out_all_cells(
    app: &mut gpui::TestAppContext,
) {
    let (view, cx) = results_pane(app);
    view.update_in(cx, |view, window, cx| {
        view.set_layout_size((960., 640.), cx);
        let mut output = view.documents[0].output.as_deref().unwrap().clone();
        output.results = vec![ResultSet {
            columns: (0..256).map(|i| format!("column_{i}")).collect(),
            rows: vec![(0..256).map(|i| Some(format!("content_{i}"))).collect()],
            ..Default::default()
        }];
        view.documents[0].install_output(output, cx);
        assert!(view.select_grid_cell(0, 0, window, cx));
    });
    cx.run_until_parked();
    let first = cx.debug_bounds("database-cell-0-0").unwrap();
    assert!(
        cx.debug_bounds("database-cell-0-255").is_none(),
        "rendered 256 columns for a single screen"
    );
    cx.simulate_keystrokes("end ctrl-c");
    cx.run_until_parked();
    let last = cx.debug_bounds("database-cell-0-255").unwrap();
    assert!(
        last.left() > first.left() && last.right() <= px(960.),
        "{last:?}"
    );
    view.update(cx, |_, cx| {
        assert_eq!(
            cx.read_from_clipboard().and_then(|i| i.text()).as_deref(),
            Some("content_255")
        )
    });
    cx.simulate_keystrokes("home ctrl-c");
    cx.run_until_parked();
    assert_eq!(cx.debug_bounds("database-cell-0-0").unwrap(), first);
    view.update(cx, |_, cx| {
        assert_eq!(
            cx.read_from_clipboard().and_then(|i| i.text()).as_deref(),
            Some("content_0")
        )
    });
}

#[gpui::test]
fn page_keys_advance_by_the_visible_grid_height(app: &mut gpui::TestAppContext) {
    let (view, cx) = results_pane(app);
    cx.simulate_resize(size(px(700.), px(540.)));
    view.update_in(cx, |view, window, cx| {
        view.set_layout_size((700., 540.), cx);
        let mut output = view.documents[0].output.as_deref().unwrap().clone();
        output.results[0].rows = (0..80).map(|r| vec![Some(r.to_string()), None]).collect();
        view.documents[0].install_output(output, cx);
        assert!(view.select_grid_cell(0, 0, window, cx));
    });
    cx.run_until_parked();
    let row = cx.debug_bounds("database-cell-0-0").unwrap();
    let height = view.read_with(cx, |view, _| {
        view.documents[0].horizontal_scroll.bounds().bottom()
    }) - row.top();
    let per_page = (f32::from(height) / f32::from(row.size.height)).floor() as usize;
    assert!(per_page > 1 && per_page < 20, "{height:?} {row:?}");
    cx.simulate_keystrokes("pagedown");
    view.read_with(cx, |view, _| {
        assert_eq!(view.documents[0].selected_cell, Some((per_page, 0)))
    });
    cx.simulate_keystrokes("pageup");
    view.read_with(cx, |view, _| {
        assert_eq!(view.documents[0].selected_cell, Some((0, 0)))
    });
}

#[gpui::test]
fn a_new_query_response_ends_the_previous_column_drag(app: &mut gpui::TestAppContext) {
    let (view, cx) = results_pane(app);
    let cell = cx.debug_bounds("database-cell-0-1").unwrap();
    let start = gpui::point(cell.right() - px(3.), cell.top() - px(10.));
    cx.simulate_mouse_down(start, gpui::MouseButton::Left, Default::default());
    view.update_in(cx, |view, _, cx| {
        assert!(view.resize_drag.is_some());
        let mut output = view.documents[0].output.as_deref().unwrap().clone();
        output.results = vec![ResultSet {
            columns: vec!["other".to_owned()],
            rows: vec![vec![Some("5".into())]],
            ..Default::default()
        }];
        view.documents[0].install_output(output, cx);
        cx.notify();
    });
    cx.run_until_parked();
    let end = start + gpui::point(px(14.), px(0.));
    cx.simulate_mouse_move(end, gpui::MouseButton::Left, Default::default());
    view.read_with(cx, |view, _| assert!(view.resize_drag.is_none()));
    cx.simulate_mouse_up(end, gpui::MouseButton::Left, Default::default());
}

#[gpui::test]
fn a_refresh_dismisses_row_actions_before_the_next_keyboard_move(app: &mut gpui::TestAppContext) {
    let (view, cx) = results_pane(app);
    let target = cx.debug_bounds("database-cell-0-0").unwrap().center();
    cx.simulate_mouse_down(target, gpui::MouseButton::Right, Default::default());
    cx.simulate_mouse_up(target, gpui::MouseButton::Right, Default::default());
    assert!(cx.debug_bounds("database-copy-row").is_some());
    view.update_in(cx, |view, window, cx| {
        let output = view.documents[0].output.as_deref().unwrap().clone();
        view.documents[0].install_output(output, cx);
        assert!(view.select_grid_cell(0, 0, window, cx));
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("down");
    view.read_with(cx, |view, _| {
        assert_eq!(view.documents[0].selected_cell, Some((1, 0)));
        assert!(view.grid_menu.is_none());
    });
}

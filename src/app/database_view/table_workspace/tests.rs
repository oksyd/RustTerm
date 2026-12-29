use super::super::tests::{database_pane, sqlite_fixture};
use super::*;
use gpui::px;

fn table_pane<'a>(
    app: &'a mut gpui::TestAppContext,
    directory: &tempfile::TempDir,
) -> (Entity<DatabaseView>, &'a mut gpui::VisualTestContext) {
    let (config, client) = sqlite_fixture(directory);
    let info = TableInfo {
        schema: "main".into(),
        name: "items".into(),
        kind: "TABLE".into(),
    };
    let ddl = concat!(
        "CREATE TABLE items(id INTEGER PRIMARY KEY, title TEXT); ",
        "INSERT INTO items VALUES(1, 'before')"
    );
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (schema, page) = runtime.block_on(async {
        client.execute(ddl.into(), 10).await.unwrap();
        let schema = client.table_schema(info.clone()).await.unwrap();
        let page = client
            .table_page(&schema, PageRequest::default())
            .await
            .unwrap();
        (schema, page)
    });
    let (view, cx) = database_pane(app);
    view.update_in(cx, |view, window, cx| {
        view.config = config;
        view.client = Some(client);
        view.state = State::Connected;
        view.page = WorkspacePage::Document;
        let doc = &mut view.documents[0];
        let mut table = TableWorkspace::new(info, doc.id, cx);
        table.schema = Some(schema);
        let rows = page.result.rows.as_ptr();
        let output = table.install_page(page, Default::default());
        doc.table = Some(table);
        doc.install_output(output, cx);
        assert_eq!(doc.current_result().unwrap().rows.as_ptr(), rows);
        assert!(view.select_grid_cell(0, 1, window, cx));
    });
    cx.run_until_parked();
    (view, cx)
}

fn edit_first_title(cx: &mut gpui::VisualTestContext) {
    cx.simulate_keystrokes("f2");
    cx.simulate_input("draft");
    cx.simulate_keystrokes("enter");
}

#[gpui::test]
fn discarding_edits_restores_only_changed_cells_and_removes_inserts(
    app: &mut gpui::TestAppContext,
) {
    let directory = tempfile::tempdir().unwrap();
    let (view, cx) = table_pane(app, &directory);
    let id = view.read_with(cx, |view, _| {
        view.current_result().unwrap().rows[0][0]
            .as_ref()
            .unwrap()
            .as_ptr()
    });
    edit_first_title(cx);
    view.update_in(cx, |view, window, cx| {
        view.add_table_row(window, cx);
        assert_eq!(view.current_result().unwrap().rows.len(), 2);
        view.discard_table_changes(cx);
        let result = view.current_result().unwrap();
        assert_eq!(result.rows.len(), 1);
        assert_eq!(result.rows[0][1].as_deref(), Some("before"));
        assert_eq!(result.rows[0][0].as_ref().unwrap().as_ptr(), id);
        assert_eq!(view.documents[0].visible_rows, [0]);
        assert!(!view.has_unsaved_documents());
    });
}

#[gpui::test]
fn reconnect_keeps_the_original_table_page_behind_the_draft(app: &mut gpui::TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let (view, cx) = table_pane(app, &directory);
    edit_first_title(cx);
    view.update_in(cx, |view, _, cx| {
        let table = view.table_workspace().unwrap();
        let originals = table.page.clone().unwrap();
        let edits = table.changes.clone();
        view.restore_draft(view.draft(cx), cx);
        let table = view.table_workspace().unwrap();
        let page = table.page.as_ref().unwrap();
        assert_eq!(page.originals[0][1], CellValue::Text("before".into()));
        assert_eq!(
            view.current_result().unwrap().rows[0][1].as_deref(),
            Some("draft")
        );
        assert!(Arc::ptr_eq(page, &originals));
        assert!(Arc::ptr_eq(&table.changes, &edits));
    });
}

#[gpui::test]
fn narrowing_a_filter_honors_the_edit_pin_and_new_table_pages(app: &mut gpui::TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let (view, cx) = table_pane(app, &directory);
    view.update_in(cx, |view, window, cx| {
        view.edit_cell(window, cx);
        let doc = &mut view.documents[0];
        for query in ["new", "newer"] {
            doc.result_filter
                .update(cx, |input, cx| input.set_value(query, cx));
            doc.filter_rows(cx);
            assert_eq!(doc.selected_cell, Some((0, 1)));
            assert_eq!(doc.visible_rows, [0]);
        }
        view.cancel_cell_edit(window, cx);
        let doc = &mut view.documents[0];
        assert!(doc.visible_rows.is_empty());
        assert_eq!(doc.selected_cell, None);
        let mut replacement = doc.output.as_deref().unwrap().clone();
        replacement.results[0].rows[0][1] = Some("newer title".into());
        doc.result_filter
            .update(cx, |input, cx| input.set_value("newer title", cx));
        doc.install_output(replacement, cx);
        assert_eq!(doc.visible_rows, [0]);
    });
}

#[gpui::test]
fn table_paste_ignores_files_and_preserves_empty_strings(app: &mut gpui::TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let (view, cx) = table_pane(app, &directory);
    view.update_in(cx, |view, window, cx| {
        let files = gpui::ExternalPaths([directory.path().join("sample")].into_iter().collect());
        cx.write_to_clipboard(gpui::ClipboardEntry::ExternalPaths(files).into());
        view.paste_sql(window, cx);
        assert!(view.inline_cell_input(0, 1).is_none());
        cx.write_to_clipboard(ClipboardItem::new_string(String::new()));
        view.paste_sql(window, cx);
        let input = view
            .inline_cell_input(0, 1)
            .expect("empty string is editable");
        assert_eq!(input.read(cx).value(), "");
    });
    cx.simulate_keystrokes("enter");
    view.read_with(cx, |view, _| {
        assert_eq!(
            view.current_result().unwrap().rows[0][1].as_deref(),
            Some("")
        );
    });
}

#[gpui::test]
fn rejected_cell_paste_keeps_the_draft_open_until_corrected(app: &mut gpui::TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let (view, cx) = table_pane(app, &directory);
    cx.simulate_keystrokes("f2");
    cx.simulate_input("draft");
    crate::app::text_input::paste_oversized_text(cx);
    cx.simulate_keystrokes("enter");
    view.read_with(cx, |view, cx| {
        let input = view.inline_cell_input(0, 1).expect("staged an old value");
        assert_eq!(input.read(cx).value(), "draft");
        assert!(view.documents[0].error.is_some());
    });
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("corrected");
    cx.simulate_keystrokes("enter");
    view.read_with(cx, |view, _| {
        assert!(view.inline_cell_input(0, 1).is_none());
        assert!(view.table_workspace().unwrap().has_local_edit());
    });
}

#[gpui::test]
fn disconnect_while_cancelling_does_not_make_unconfirmed_writes_retryable(
    app: &mut gpui::TestAppContext,
) {
    let directory = tempfile::tempdir().unwrap();
    let (view, cx) = table_pane(app, &directory);
    edit_first_title(cx);
    view.update_in(cx, |view, _, cx| {
        view.review_table_changes(cx);
        view.submit_table_changes(cx);
        assert!(view.running_document.is_some());
        view.cancel_query(cx);
        view.disconnect(cx);
        let draft = view.draft(cx);
        view.restore_draft(draft, cx);
        let table = view.table_workspace().unwrap();
        assert!(table.has_local_edit());
        assert!(
            table.submission_uncertain,
            "a cancel request does not confirm rollback"
        );
    });
}

#[gpui::test]
fn reconnect_keeps_unsaved_values_visible_but_prevents_editing_the_old_table(
    app: &mut gpui::TestAppContext,
) {
    let directory = tempfile::tempdir().unwrap();
    let (view, cx) = table_pane(app, &directory);
    edit_first_title(cx);
    view.update_in(cx, |view, _, cx| {
        let draft = view.draft(cx);
        view.restore_draft(draft, cx);
        assert_eq!(
            view.current_result().unwrap().rows[0][1].as_deref(),
            Some("draft")
        );
        assert!(view.has_unsaved_documents());
        assert!(
            !view.table_editable(),
            "previous connection rows must stay read-only"
        );
        view.review_table_changes(cx);
        assert!(!view.table_workspace().unwrap().review);
    });
    cx.run_until_parked();
    let discard = cx.debug_bounds("table-discard").unwrap().center();
    cx.simulate_click(discard, Default::default());
    assert!(cx.cx.has_pending_prompt());
    cx.cx.simulate_prompt_answer(tr(i18n_key::COMMON_CANCEL));
    cx.run_until_parked();
    view.read_with(cx, |view, _| {
        assert!(view.has_unsaved_documents());
        assert_eq!(
            view.current_result().unwrap().rows[0][1].as_deref(),
            Some("draft")
        );
    });
}

#[gpui::test]
fn a_reconnected_unstaged_cell_keeps_copyable_text_and_disallows_further_edits(
    app: &mut gpui::TestAppContext,
) {
    let directory = tempfile::tempdir().unwrap();
    let (view, cx) = table_pane(app, &directory);
    cx.simulate_keystrokes("f2");
    cx.simulate_input("draft");
    view.update_in(cx, |view, _, cx| {
        view.restore_draft(view.draft(cx), cx);
        let input = view.inline_cell_input(0, 1).unwrap();
        assert_eq!(input.read(cx).value(), "draft");
        assert!(
            input.read(cx).is_read_only(),
            "unstaged text must also be read-only"
        );
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("table-compare-current").is_some());
}

#[gpui::test]
fn comparing_a_reconnected_draft_opens_live_rows_without_replacing_the_draft(
    app: &mut gpui::TestAppContext,
) {
    let directory = tempfile::tempdir().unwrap();
    let (view, cx) = table_pane(app, &directory);
    edit_first_title(cx);
    view.update_in(cx, |view, _, cx| {
        view.restore_draft(view.draft(cx), cx);
        view.selected_table = view.table_workspace().map(|table| table.info.clone());
        view.table_action(TableAction::Data, cx);
        assert_eq!(
            view.documents.len(),
            2,
            "verification must use a new table page"
        );
        assert_eq!(view.active_document, 1);
        assert_eq!(view.running_document, Some(view.documents[1].id));
        assert_eq!(
            view.documents[0].current_result().unwrap().rows[0][1].as_deref(),
            Some("draft")
        );
        view.table_action(TableAction::Data, cx);
        assert_eq!(
            view.documents.len(),
            2,
            "reuse the current connection's table"
        );
        view.disconnect(cx);
    });
}

#[gpui::test]
fn restoring_a_deleted_row_recovers_the_users_pending_values(app: &mut gpui::TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let (view, cx) = table_pane(app, &directory);
    edit_first_title(cx);
    view.read_with(cx, |view, _| {
        assert_eq!(
            view.current_result().unwrap().rows[0][1].as_deref(),
            Some("draft")
        )
    });
    cx.simulate_keystrokes("delete");
    view.read_with(cx, |view, _| {
        assert!(matches!(
            view.table_workspace().unwrap().changes.get(&0),
            Some(PendingRow::Delete { .. })
        ))
    });
    cx.simulate_keystrokes("delete");
    view.read_with(cx, |view, _| {
        assert_eq!(
            view.current_result().unwrap().rows[0][1].as_deref(),
            Some("draft")
        );
        assert!(matches!(
            view.table_workspace().unwrap().changes.get(&0),
            Some(PendingRow::Update { .. })
        ));
    });
}

#[gpui::test]
fn discarding_a_table_draft_requires_an_explicit_choice(app: &mut gpui::TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let (view, cx) = table_pane(app, &directory);
    edit_first_title(cx);
    let discard = cx
        .debug_bounds("table-discard")
        .expect("discard staged edits")
        .center();
    cx.simulate_click(discard, Default::default());
    assert!(cx.cx.has_pending_prompt());
    cx.cx.simulate_prompt_answer(tr(i18n_key::COMMON_CANCEL));
    cx.run_until_parked();
    view.read_with(cx, |view, _| assert!(view.has_unsaved_documents()));
    cx.simulate_click(discard, Default::default());
    cx.cx.simulate_prompt_answer(tr(i18n_key::COMMON_DISCARD));
    cx.run_until_parked();
    view.read_with(cx, |view, _| {
        assert!(!view.has_unsaved_documents());
        assert_eq!(
            view.current_result().unwrap().rows[0][1].as_deref(),
            Some("before")
        );
    });
}

#[gpui::test]
fn table_chrome_leaves_room_for_data_in_a_split(app: &mut gpui::TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let (view, cx) = table_pane(app, &directory);
    cx.simulate_resize(gpui::size(px(540.), px(388.)));
    view.update_in(cx, |view, _, cx| {
        view.set_browser_open(false);
        view.set_layout_size((540., 388.), cx);
    });
    cx.run_until_parked();
    let first = cx.debug_bounds("database-cell-0-0").expect("first cell");
    let footer = cx
        .debug_bounds("table-pagination")
        .expect("one shared status and paging row");
    assert!(footer.bottom() <= px(388.));
    assert!(
        first.top() + px(90.) <= footer.top(),
        "{first:?} {footer:?}"
    );
    assert!(cx.debug_bounds("table-filter-controls").is_none());
}

#[gpui::test]
fn review_is_a_snapshot_and_rejects_paste_into_the_hidden_row(app: &mut gpui::TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let (view, cx) = table_pane(app, &directory);
    edit_first_title(cx);
    view.update_in(cx, |view, window, cx| {
        view.review_table_changes(cx);
        assert!(view.table_workspace().unwrap().review);
        let reviewed = view.table_workspace().unwrap().discard_state(cx);
        cx.write_to_clipboard(ClipboardItem::new_string("other".into()));
        view.paste_sql(window, cx);
        assert!(
            view.table_workspace().unwrap().discard_state(cx) == reviewed,
            "paste changed the hidden edit"
        );
    });
}

#[gpui::test]
fn the_filter_picker_fits_a_split_and_supports_the_keyboard(app: &mut gpui::TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let (view, cx) = table_pane(app, &directory);
    cx.simulate_resize(gpui::size(px(356.), px(360.)));
    view.update_in(cx, |view, _, cx| {
        view.set_browser_open(false);
        view.set_layout_size((356., 360.), cx);
    });
    cx.run_until_parked();
    let filter = cx.debug_bounds("table-toggle-filter").unwrap().center();
    cx.simulate_click(filter, Default::default());
    let operator = cx.debug_bounds("filter-operator").unwrap().center();
    cx.simulate_click(operator, Default::default());
    let popup = cx.debug_bounds("table-filter-picker").unwrap();
    assert!(
        popup.left() >= px(0.) && popup.right() <= px(356.) && popup.bottom() <= px(360.),
        "{popup:?}"
    );
    cx.simulate_keystrokes("down ctrl-enter");
    cx.run_until_parked();
    assert!(cx.debug_bounds("table-filter-picker").is_some());
    cx.simulate_keystrokes("enter");
    view.read_with(cx, |view, _| {
        let table = view.table_workspace().unwrap();
        assert!(table.picker.is_none());
        assert!(table.filter_operator == FilterOperator::ALL[1]);
    });
}

#[gpui::test]
fn split_transaction_header_never_hides_rollback_or_close(app: &mut gpui::TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let (view, cx) = table_pane(app, &directory);
    let client = view.read_with(cx, |view, _| view.client.clone().unwrap());
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(client.begin())
        .unwrap();
    cx.simulate_resize(gpui::size(px(356.), px(360.)));
    view.update_in(cx, |view, _, cx| {
        view.set_pane_close_visible(true, cx);
        view.set_browser_open(false);
        view.set_layout_size((356., 360.), cx);
    });
    cx.run_until_parked();
    let rollback = cx.debug_bounds("rollback-transaction").unwrap();
    let close = cx.debug_bounds("database-close").unwrap();
    assert!(
        rollback.left() >= px(0.) && rollback.right() < close.left() && close.right() <= px(356.),
        "{rollback:?} {close:?}"
    );
}

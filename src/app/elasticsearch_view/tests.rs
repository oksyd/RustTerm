use super::*;
use gpui::{TestAppContext, VisualTestContext, px, size};
use rustterm::elasticsearch::Response;
use serde_json::{Value, json};
use std::time::Duration;

fn pane(app: &mut TestAppContext) -> (Entity<ElasticsearchView>, &mut VisualTestContext) {
    let dir = tempfile::tempdir().unwrap();
    let paths = rustterm::config::AppPaths::discover(Some(dir.path().join("config"))).unwrap();
    let (view, cx) = app.add_window_view(|window, cx| {
        ElasticsearchView::new(
            1,
            "Logs".into(),
            ElasticsearchLaunch {
                config: ElasticsearchConfig {
                    endpoint: String::new(),
                    ..Default::default()
                },
                secret: Secret::new(String::new()),
                ssh: None,
            },
            WindowState::new(window, &paths),
            window,
            cx,
        )
    });
    cx.simulate_resize(size(px(1000.), px(680.)));
    view.update_in(cx, |view, _, cx| {
        view.cancel(cx);
        view.set_layout_size((1000., 680.), cx);
    });
    (view, cx)
}

fn response(json: Value) -> PreparedResponse {
    PreparedResponse::new(
        Response {
            status: 200,
            elapsed: Duration::from_millis(14),
            json,
        },
        Target::Search,
    )
    .unwrap()
}

fn click(cx: &mut VisualTestContext, id: &'static str) {
    let bounds = cx.debug_bounds(id).expect(id);
    cx.simulate_click(bounds.center(), Default::default());
}

fn clipboard(cx: &App) -> Value {
    let text = cx
        .read_from_clipboard()
        .and_then(|item| item.text())
        .unwrap();
    serde_json::from_str(&text).unwrap()
}

fn default_query() -> Query {
    Query {
        index: None,
        body: DEFAULT_QUERY.into(),
    }
}

#[gpui::test]
fn menu_paste_into_search_waits_for_the_terminal_selection(app: &mut TestAppContext) {
    let (view, cx) = pane(app);
    let (query, copy) = view.update_in(cx, |view, window, cx| {
        window.activate_window();
        view.query.update(cx, |input, cx| {
            input.set_value("draft", cx);
            input.select_all(cx);
        });
        cx.write_to_clipboard(ClipboardItem::new_string("{}".into()));
        let copy = crate::app::clipboard::SelectionBuffer::Clipboard.request(cx);
        view.paste_query(window, cx);
        (view.query.clone(), copy)
    });
    query.read_with(cx, |field, _| assert_eq!(field.value(), "draft"));
    cx.update(|_, cx| copy.publish(DEFAULT_QUERY.into(), cx));
    cx.run_until_parked();
    query.read_with(cx, |field, _| assert_eq!(field.value(), DEFAULT_QUERY));
}

#[gpui::test]
fn editing_during_a_mapping_request_does_not_label_search_results_as_running(
    app: &mut TestAppContext,
) {
    let (view, cx) = pane(app);
    view.update_in(cx, |view, window, cx| {
        view.results
            .show_response(Some(default_query()), response(json!({"hits":{"hits":[]}})));
        view.results.begin(Target::Mapping);
        cx.write_to_clipboard(ClipboardItem::new_string(" ".into()));
        view.paste_query(window, cx);
        cx.notify();
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("es-running").is_none(),
        "the mapping request is not a new search"
    );
    assert!(cx.debug_bounds("es-previous").is_some());
}

#[gpui::test]
fn rejected_dsl_paste_does_not_format_the_previous_query(app: &mut TestAppContext) {
    let (view, cx) = pane(app);
    let draft = r#"{"size":1}"#;
    view.update_in(cx, |view, window, cx| {
        window.activate_window();
        view.query
            .update(cx, |input, cx| input.set_value(draft, cx));
        view.focus_query(window, cx);
    });
    cx.run_until_parked();
    crate::app::text_input::paste_oversized_text(cx);
    view.read_with(cx, |view, _| {
        assert!(view.results.error().is_some(), "paste was not rejected")
    });
    click(cx, "es-format");
    view.update_in(cx, |view, window, cx| {
        assert_eq!(view.query.read(cx).value(), draft);
        assert!(view.results.error().is_some());
        view.focus_query(window, cx);
    });
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input(r#"{"size":2}"#);
    click(cx, "es-format");
    view.read_with(cx, |view, cx| {
        assert!(view.query.read(cx).value().contains("\"size\": 2"));
        assert!(view.results.error().is_none());
    });
}

#[gpui::test]
fn invalid_dsl_never_covers_the_cached_mapping(app: &mut TestAppContext) {
    let (view, cx) = pane(app);
    view.update_in(cx, |view, _, cx| {
        view.error = None;
        view.results
            .show_response(None, response(json!({"orders":{"mappings":{}}})));
        view.query.update(cx, |input, cx| input.set_value("{", cx));
        cx.notify();
    });
    cx.run_until_parked();
    let top = "es-mapping";
    let start = cx.debug_bounds(top).unwrap().top();
    click(cx, "es-format");
    assert!(cx.debug_bounds(top).unwrap().top() > start);
    click(cx, "es-mapping");
    assert_eq!(cx.debug_bounds(top).unwrap().top(), start);
    click(cx, "es-search-tab");
    assert!(cx.debug_bounds(top).unwrap().top() > start);
}

#[gpui::test]
fn cancelling_preserves_the_previous_response_until_the_search_scope_changes(
    app: &mut TestAppContext,
) {
    let (view, cx) = pane(app);
    let previous = json!({"hits":{"hits":[{"_id":"42"}]}});
    view.update_in(cx, |view, _, cx| {
        view.indices = vec![Index {
            index: "next".into(),
            attributes: vec![],
        }];
        view.results
            .show_response(Some(default_query()), response(previous.clone()));
        view.results.begin(Target::Search);
        view.cancel(cx);
        view.copy_json(cx);
        assert_eq!(clipboard(cx), previous);
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("es-previous").is_some());
    click(cx, "es-index-0");
    view.update_in(cx, |view, _, cx| {
        assert_eq!(view.selected.as_deref(), Some("next"));
        cx.write_to_clipboard(ClipboardItem::new_string("null".into()));
        view.copy_json(cx);
        assert_eq!(clipboard(cx), Value::Null);
    });
}

#[gpui::test]
fn index_rows_fill_the_browser_and_only_exceptional_states_need_annotations(
    app: &mut TestAppContext,
) {
    let (view, cx) = pane(app);
    view.update_in(cx, |view, _, cx| {
        view.indices = vec![
            Index {
                index: "a".into(),
                attributes: vec!["open".into()],
            },
            Index {
                index: "logs-archive".into(),
                attributes: vec!["closed".into()],
            },
            Index {
                index: ".search".into(),
                attributes: vec!["open".into(), "hidden".into()],
            },
        ];
        cx.notify();
    });
    cx.run_until_parked();
    let row = cx.debug_bounds("es-index-0").unwrap();
    assert!(
        row.size.width > px(220.),
        "entire row must be clickable: {row:?}"
    );
    assert_eq!(
        row.size.width,
        cx.debug_bounds("es-index-1").unwrap().size.width
    );
    assert!(cx.debug_bounds("es-attributes-0").is_none());
    let closed = cx.debug_bounds("es-attributes-1").unwrap();
    let hidden = cx.debug_bounds("es-attributes-2").unwrap();
    assert_eq!(closed.right(), hidden.right());
    cx.simulate_click(
        gpui::point(row.right() - px(6.), row.center().y),
        Default::default(),
    );
    view.read_with(cx, |view, _| {
        assert_eq!(view.selected.as_deref(), Some("a"))
    });
}

#[gpui::test]
fn inspecting_a_hit_keeps_the_full_json_reading_position(app: &mut TestAppContext) {
    let (view, cx) = pane(app);
    let hit =
        json!({"_index":"orders","_id":"42","_source":{"values":(0..120).collect::<Vec<_>>()}});
    view.update_in(cx, |view, _, cx| {
        view.results.show_response(
            Some(default_query()),
            response(json!({"hits":{"hits":[hit]}})),
        );
        cx.notify();
    });
    cx.run_until_parked();
    click(cx, "es-json");
    cx.run_until_parked();
    crate::app::json_view::scroll_preview(cx, 30);
    let full = cx.debug_bounds("preview-line-33").unwrap();
    click(cx, "es-documents");
    click(cx, "es-document-0");
    cx.run_until_parked();
    crate::app::json_view::scroll_preview(cx, 60);
    let detail = cx.debug_bounds("preview-line-63").unwrap();
    click(cx, "es-back-to-documents");
    click(cx, "es-json");
    cx.run_until_parked();
    assert_eq!(cx.debug_bounds("preview-line-33"), Some(full));
    click(cx, "es-documents");
    click(cx, "es-document-0");
    assert_eq!(cx.debug_bounds("preview-line-63"), Some(detail));
    view.update_in(cx, |view, _, cx| {
        let next = response(json!({"values": (120..240).collect::<Vec<_>>()}));
        view.results.show_response(Some(default_query()), next);
        cx.notify();
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("preview-line-1").is_some());
}

#[gpui::test]
fn refreshing_hits_during_a_click_does_not_open_the_replacement(app: &mut TestAppContext) {
    let (view, cx) = pane(app);
    let show = |cx: &mut VisualTestContext, id| {
        view.update_in(cx, |view, _, cx| {
            view.results.show_response(
                Some(default_query()),
                response(json!({
                    "hits": {"hits": [{"_index": "orders", "_id": id}]}
                })),
            );
            cx.notify();
        });
        cx.run_until_parked();
    };
    show(cx, "first");
    let point = cx.debug_bounds("es-document-0").unwrap().center();
    cx.simulate_mouse_down(point, gpui::MouseButton::Left, Default::default());
    show(cx, "second");
    assert!(cx.debug_bounds("es-document-0").unwrap().contains(&point));
    cx.simulate_mouse_up(point, gpui::MouseButton::Left, Default::default());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("es-document-0").is_some(),
        "opened the replacement hit"
    );
    click(cx, "es-document-0");
    click(cx, "es-copy-document");
    view.read_with(cx, |_, cx| assert_eq!(clipboard(cx)["_id"], "second"));
}

#[gpui::test]
fn expanding_a_hit_copies_that_document_without_replacing_the_full_response(
    app: &mut TestAppContext,
) {
    let (view, cx) = pane(app);
    let hit = json!({"_index":"orders","_id":"42","_source":{"title":"茶","count":3}});
    let payload = json!({"hits":{"total":{"value":1,"relation":"eq"},"hits":[hit]}});
    view.update_in(cx, |view, _, cx| {
        view.results
            .show_response(Some(default_query()), response(payload.clone()));
        cx.notify();
    });
    cx.run_until_parked();
    click(cx, "es-document-0");
    click(cx, "es-copy-document");
    view.update_in(cx, |view, _, cx| {
        assert_eq!(clipboard(cx), hit);
        view.copy_json(cx);
        assert_eq!(clipboard(cx), payload);
    });
    click(cx, "json-fold-1");
    assert!(cx.debug_bounds("preview-line-2").is_none());
    click(cx, "es-back-to-documents");
    click(cx, "es-json");
    cx.run_until_parked();
    assert!(cx.debug_bounds("preview-line-2").is_some());
    click(cx, "es-documents");
    click(cx, "es-document-0");
    assert!(cx.debug_bounds("json-fold-all").is_some());
    assert!(
        cx.debug_bounds("preview-line-2").is_none(),
        "reopening a hit lost its fold"
    );
}

#[gpui::test]
fn aggregations_start_as_json_and_warn_about_partial_hits(app: &mut TestAppContext) {
    let (view, cx) = pane(app);
    let value = json!({
        "hits":{"total":{"value":10000,"relation":"gte"},"hits":[{"_id":"42"}]},
        "aggregations":{"avg":{"value":3.2}},
        "timed_out":true,
        "_shards":{"failed":1}
    });
    view.update_in(cx, |view, _, cx| {
        view.results
            .show_response(Some(default_query()), response(value.clone()));
        cx.notify();
    });
    cx.run_until_parked();
    for id in [
        "es-timeout",
        "es-failed-shards",
        "es-hit-count",
        "es-http-status",
    ] {
        assert!(cx.debug_bounds(id).unwrap().size.width > px(0.));
    }
    click(cx, "json-fold-all");
    view.update_in(cx, |view, _, cx| {
        view.copy_json(cx);
        assert_eq!(clipboard(cx), value);
    });
    click(cx, "es-documents");
    click(cx, "es-document-0");
    click(cx, "es-back-to-documents");
}

#[gpui::test]
fn history_filters_by_dsl_and_reopens_the_editor_without_resubmitting(app: &mut TestAppContext) {
    let (view, cx) = pane(app);
    cx.simulate_resize(size(px(400.), px(460.)));
    let body = r#"{"query":{"match":{"title":"Coffee"}}}"#;
    view.update_in(cx, |view, _, cx| {
        view.set_layout_size((400., 460.), cx);
        let query = Query {
            index: Some("orders".into()),
            body: body.into(),
        };
        view.remember(query.clone());
        view.remember(query);
        view.remember(default_query());
        view.history_filter
            .update(cx, |input, cx| input.set_value("coffee", cx));
        view.editor_open = false;
        cx.notify();
    });
    cx.run_until_parked();
    click(cx, "es-history-tab");
    assert!(cx.debug_bounds("es-history-0").is_none());
    click(cx, "es-history-1");
    assert!(cx.debug_bounds("es-editor").is_some());
    view.update_in(cx, |view, window, cx| {
        assert_eq!(view.selected.as_deref(), Some("orders"));
        assert_eq!(view.query.read(cx).value(), body);
        assert_eq!(view.history.len(), 2);
        assert!(view.query.read(cx).focus_handle().is_focused(window));
        assert!(!view.browser_open() && view.task.is_none());
    });
}

#[gpui::test]
fn browsing_multiple_history_entries_retains_the_unsubmitted_query_and_its_index(
    app: &mut TestAppContext,
) {
    let (view, cx) = pane(app);
    let draft = "  {\n  \"求和\": ";
    view.update_in(cx, |view, _, cx| {
        view.remember(default_query());
        view.remember(Query {
            index: Some("orders".into()),
            body: r#"{"size":2}"#.into(),
        });
        view.selected = Some("draft-index".into());
        view.query
            .update(cx, |input, cx| input.set_value(draft, cx));
        cx.notify();
    });
    cx.run_until_parked();
    click(cx, "es-history-tab");
    click(cx, "es-history-0");
    click(cx, "es-history-1");
    view.update_in(cx, |view, _, cx| {
        assert_eq!(view.query.read(cx).value(), DEFAULT_QUERY);
        assert!(
            view.has_unsaved_changes(cx),
            "browsing history must not discard an unfinished query"
        );
        let reconnect = view.draft(cx);
        view.restore_draft(reconnect, cx);
        cx.notify();
    });
    cx.run_until_parked();
    click(cx, "es-return-draft");
    view.update_in(cx, |view, window, cx| {
        assert_eq!(view.query.read(cx).value(), draft);
        assert_eq!(view.selected.as_deref(), Some("draft-index"));
        assert!(view.query.read(cx).focus_handle().is_focused(window));
        assert_eq!(view.history.len(), 2);
        assert!(view.history.iter().all(|query| query.body != draft));
        assert!(view.task.is_none());
    });
}

#[gpui::test]
fn edited_history_and_the_original_draft_are_both_recoverable_on_a_narrow_pane(
    app: &mut TestAppContext,
) {
    let (view, cx) = pane(app);
    cx.simulate_resize(size(px(400.), px(460.)));
    let original = r#"{"size":5}"#;
    let edited = r#"{"size":7}"#;
    view.update_in(cx, |view, _, cx| {
        view.set_layout_size((400., 460.), cx);
        view.remember(default_query());
        view.query
            .update(cx, |input, cx| input.set_value(original, cx));
        cx.notify();
    });
    cx.run_until_parked();
    click(cx, "es-history-tab");
    click(cx, "es-history-0");
    let restore = cx.debug_bounds("es-return-draft").expect("return to draft");
    assert!(restore.left() >= px(0.) && restore.right() <= px(400.));
    view.update_in(cx, |view, _, cx| {
        view.query.update(cx, |input, cx| {
            input.select_all(cx);
            input.insert_text(edited, cx);
        });
    });
    cx.run_until_parked();
    for expected in [original, edited] {
        click(cx, "es-return-draft");
        view.read_with(cx, |view, cx| {
            assert_eq!(view.query.read(cx).value(), expected);
            assert_eq!(view.history.len(), 1);
            assert_eq!(view.history[0].body, DEFAULT_QUERY);
            assert!(view.has_unsaved_changes(cx));
            assert!(view.task.is_none());
        });
    }
}

#[gpui::test]
fn editing_a_recalled_query_and_browsing_again_keeps_both_drafts_until_run(
    app: &mut TestAppContext,
) {
    let (view, cx) = pane(app);
    let original = r#"{"size":1}"#;
    let edited = r#"{"size":2}"#;
    view.update_in(cx, |view, _, cx| {
        view.remember(default_query());
        view.query
            .update(cx, |input, cx| input.set_value(original, cx));
        cx.notify();
    });
    cx.run_until_parked();
    click(cx, "es-history-tab");
    click(cx, "es-history-0");
    view.update_in(cx, |view, _, cx| {
        view.query
            .update(cx, |input, cx| input.set_value(edited, cx));
    });
    click(cx, "es-history-0");
    for expected in [edited, original] {
        click(cx, "es-return-draft");
        view.update_in(cx, |view, _, cx| {
            assert_eq!(view.query.read(cx).value(), expected);
            assert!(view.has_unsaved_changes(cx));
            assert!(!view.history.iter().any(|item| item.body == expected));
            view.remember(view.editor_query(cx));
            cx.notify();
        });
        cx.run_until_parked();
    }
    view.read_with(cx, |view, cx| {
        assert!(!view.has_unsaved_changes(cx));
        assert_eq!(view.history.len(), 3);
    });
}

#[gpui::test]
fn mapping_and_search_keep_independent_results_and_formatting_preserves_dsl(
    app: &mut TestAppContext,
) {
    let (view, cx) = pane(app);
    let mapping = json!({"orders":{"mappings":{}}});
    let search = json!({"hits":{"hits":[]}});
    let dsl = r#"{"query":{"term":{"id":184467440737095516161}}}"#;
    view.update_in(cx, |view, _, cx| {
        view.results
            .show_response(Some(default_query()), response(search.clone()));
        view.results.show_response(None, response(mapping.clone()));
        view.query.update(cx, |input, cx| input.set_value(dsl, cx));
        cx.notify();
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("es-previous").is_some());
    click(cx, "es-format");
    click(cx, "es-mapping");
    view.update_in(cx, |view, _, cx| {
        view.copy_json(cx);
        assert_eq!(clipboard(cx), mapping);
    });
    click(cx, "es-search-tab");
    view.update_in(cx, |view, _, cx| {
        view.copy_json(cx);
        assert_eq!(clipboard(cx), search);
        let formatted = view.query.read(cx).value();
        assert!(formatted.contains('\n'));
        assert_eq!(formatted.replace(['\n', ' '], ""), dsl);
    });
}

#[gpui::test]
fn a_query_remains_visible_when_the_split_shrinks_and_the_sidebar_returns_on_growth(
    app: &mut TestAppContext,
) {
    let (view, cx) = pane(app);
    view.update_in(cx, |view, window, cx| {
        view.focus_query(window, cx);
        view.set_layout_size((500., 500.), cx);
        assert!(!view.browser_open());
        view.focus_filter(window, cx);
        assert!(view.browser_open());
        view.focus_query(window, cx);
        view.set_layout_size((960., 590.), cx);
        assert!(view.browser_open());
    });
}

#[gpui::test]
fn dsl_split_is_draggable_resets_and_keeps_result_space_when_shrunk(app: &mut TestAppContext) {
    let (view, cx) = pane(app);
    cx.run_until_parked();
    let divider = |cx: &mut VisualTestContext| {
        cx.debug_bounds("es-editor-divider")
            .expect("editor divider")
            .center()
    };
    let start = divider(cx);
    let down = start + gpui::point(px(0.), px(64.));
    cx.simulate_mouse_down(start, gpui::MouseButton::Left, Default::default());
    cx.simulate_mouse_move(down, gpui::MouseButton::Left, Default::default());
    cx.simulate_mouse_up(down, gpui::MouseButton::Left, Default::default());
    assert_eq!(divider(cx), down);
    cx.simulate_resize(size(px(400.), px(400.)));
    view.update_in(cx, |view, _, cx| {
        view.set_layout_size((400., 400.), cx);
        view.set_browser_open(false);
        cx.notify();
    });
    cx.run_until_parked();
    assert!(divider(cx).y <= px(295.));
    cx.simulate_resize(size(px(1000.), px(680.)));
    view.update_in(cx, |view, _, cx| view.set_layout_size((1000., 680.), cx));
    cx.run_until_parked();
    assert_eq!(divider(cx), down);
    cx.simulate_event(gpui::MouseDownEvent {
        position: down,
        modifiers: Default::default(),
        button: gpui::MouseButton::Left,
        click_count: 2,
        first_mouse: false,
    });
    cx.run_until_parked();
    assert_eq!(divider(cx), start);
    view.read_with(cx, |view, cx| {
        assert_eq!(view.query.read(cx).value(), DEFAULT_QUERY)
    });
}

#[gpui::test]
fn index_filter_navigates_matches_and_never_runs_a_query(app: &mut TestAppContext) {
    let (view, cx) = pane(app);
    view.update_in(cx, |view, window, cx| {
        window.activate_window();
        view.indices = ["customers", "log-api", "products", "log-jobs"]
            .map(|index| Index {
                index: index.into(),
                attributes: vec![],
            })
            .into();
        view.focus_filter(window, cx);
    });
    cx.run_until_parked();
    cx.simulate_input("log-");
    cx.simulate_keystrokes("down down");
    view.read_with(cx, |view, _| assert!(view.selected.is_none()));
    cx.simulate_keystrokes("enter");
    view.read_with(cx, |view, _| {
        assert_eq!(view.selected.as_deref(), Some("log-jobs"));
        assert!(view.history.is_empty());
    });
    view.update_in(cx, |view, window, cx| view.focus_filter(window, cx));
    cx.simulate_input("no-match");
    cx.simulate_keystrokes("enter");
    view.read_with(cx, |view, _| {
        assert_eq!(view.selected.as_deref(), Some("log-jobs"))
    });
    cx.simulate_keystrokes("escape");
    view.read_with(cx, |view, cx| {
        assert!(view.filter.read(cx).value().is_empty())
    });
}

#[gpui::test]
fn find_in_history_reopens_a_query_in_the_editor_without_changing_scope_early(
    app: &mut TestAppContext,
) {
    let (view, cx) = pane(app);
    view.update_in(cx, |view, window, cx| {
        window.activate_window();
        view.remember(Query {
            index: Some("orders".into()),
            body: r#"{"size":9}"#.into(),
        });
        view.remember(default_query());
        cx.notify();
    });
    cx.run_until_parked();
    click(cx, "es-history-tab");
    view.update_in(cx, |view, window, cx| view.focus_filter(window, cx));
    cx.simulate_input("orders");
    cx.simulate_keystrokes("enter");
    view.read_with(cx, |view, cx| {
        assert_eq!(view.selected.as_deref(), Some("orders"));
        assert_eq!(view.query.read(cx).value(), r#"{"size":9}"#);
        assert_eq!(view.history.front().unwrap().index, None);
    });
}

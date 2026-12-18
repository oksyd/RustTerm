use super::*;
use crate::app::workspace::test_support;
use gpui::{VisualTestContext, point, px};

fn append_logs(view: &Entity<DockerView>, cx: &mut VisualTestContext, count: usize) {
    view.update(&mut cx.cx, |view, cx| {
        view.selected = Some("abc".into());
        view.page = Page::Logs;
        view.logs
            .append(false, ("abcdef".repeat(25) + "\n").repeat(count).as_bytes());
        view.filter_logs(cx);
        cx.notify();
    });
    cx.run_until_parked();
}

#[gpui::test]
fn log_follow_tracks_vertical_position_through_wheel_and_scrollbar_changes(
    app: &mut gpui::TestAppContext,
) {
    let (dir, ws, cx) = test_support::workspace(app, Default::default());
    let (_server, docker) = test_support::open_docker(&ws, dir.path(), cx);
    append_logs(&docker, cx, 100);
    let (vertical, horizontal) = docker.read_with(cx, |view, _| {
        (
            view.log_viewport.vertical.0.borrow().base_handle.clone(),
            view.log_viewport.horizontal.clone(),
        )
    });
    let at_bottom = || (vertical.max_offset().height + vertical.offset().y).abs() <= px(1.);
    assert!(vertical.max_offset().height > px(100.) && at_bottom());
    cx.simulate_event(gpui::ScrollWheelEvent {
        position: horizontal.bounds().center(),
        delta: gpui::ScrollDelta::Pixels(point(px(-100.), px(0.))),
        ..Default::default()
    });
    cx.run_until_parked();
    assert!(horizontal.offset().x < px(0.));
    append_logs(&docker, cx, 3);
    assert!(
        at_bottom(),
        "horizontal scrolling must keep the stream live"
    );
    vertical.set_offset(point(px(0.), px(-121.)));
    append_logs(&docker, cx, 3);
    assert_eq!(
        vertical.offset().y,
        px(-121.),
        "reading history must survive new output"
    );
    vertical.set_offset(point(px(0.), -vertical.max_offset().height));
    append_logs(&docker, cx, 3);
    assert!(
        at_bottom(),
        "returning to the last row must resume following"
    );
}

#[gpui::test]
fn replacing_old_log_rows_keeps_the_same_line_under_the_reader(app: &mut gpui::TestAppContext) {
    let (dir, ws, cx) = test_support::workspace(app, Default::default());
    let (_server, docker) = test_support::open_docker(&ws, dir.path(), cx);
    append_logs(&docker, cx, 2000);
    let vertical = docker.read_with(cx, |view, _| {
        view.log_viewport.vertical.0.borrow().base_handle.clone()
    });
    vertical.set_offset(point(px(0.), px(-121.)));
    append_logs(&docker, cx, 2);
    assert_eq!(vertical.offset().y, px(-77.));
}

#[gpui::test]
fn filtered_logs_only_scroll_for_evicted_matches(app: &mut gpui::TestAppContext) {
    let (dir, ws, cx) = test_support::workspace(app, Default::default());
    let (_server, docker) = test_support::open_docker(&ws, dir.path(), cx);
    let vertical = docker.update(&mut cx.cx, |view, cx| {
        view.page = Page::Logs;
        view.selected = Some("abc".into());
        view.log_search
            .update(cx, |input, cx| input.set_value("warn", cx));
        view.logs
            .append(false, "info\nWARN\n".repeat(1000).as_bytes());
        view.filter_logs(cx);
        cx.notify();
        view.log_viewport.vertical.0.borrow().base_handle.clone()
    });
    cx.run_until_parked();
    assert!(vertical.max_offset().height > px(200.));
    vertical.set_offset(point(px(0.), px(-121.)));
    append_logs(&docker, cx, 1);
    assert_eq!(vertical.offset().y, px(-121.));
    append_logs(&docker, cx, 1);
    assert_eq!(vertical.offset().y, px(-99.));
}

#[gpui::test]
fn another_container_starts_with_unfiltered_live_logs(app: &mut gpui::TestAppContext) {
    let (dir, ws, cx) = test_support::workspace(app, Default::default());
    let (_server, docker) = test_support::open_docker(&ws, dir.path(), cx);
    append_logs(&docker, cx, 100);
    docker.update(&mut cx.cx, |view, cx| {
        view.log_paused = true;
        view.log_search
            .update(cx, |input, cx| input.set_value("timeout", cx));
        view.select(Some("next".into()), cx);
        assert!(!view.log_paused);
        assert!(view.log_search.read(cx).value().is_empty());
        assert!(view.logs.lines().next().is_none());
        assert!(view.log_viewport.rows.is_empty());
    });
}

#[gpui::test]
fn restart_identifies_the_ssh_host_and_container(app: &mut gpui::TestAppContext) {
    let (dir, ws, cx) = test_support::workspace(app, Default::default());
    let (_server, docker) = test_support::open_docker(&ws, dir.path(), cx);
    docker.update_in(cx, |view, window, cx| {
        view.selected = Some("abc".into());
        view.details = Some(
            serde_json::from_value(serde_json::json!({
                "Id":"abc", "Name":"/backend", "Created":"today",
                "Config":{"Image":"test","Tty":false},
                "State":{"Status":"running","Running":true,"StartedAt":"today"},
                "HostConfig":{"RestartPolicy":{"Name":"no"},"NetworkMode":"bridge"},
                "NetworkSettings":{}
            }))
            .unwrap(),
        );
        view.action(Action::Restart, window, cx);
    });
    let (title, detail) = cx.cx.pending_prompt().unwrap();
    assert!(title.contains("backend"));
    assert!(detail.contains("Files · test@127.0.0.1:"), "{detail}");
    cx.cx.simulate_prompt_answer(tr(key::DOCKER_CANCEL));
}

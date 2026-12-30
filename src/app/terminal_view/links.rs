use super::{TerminalView, input::SelectionIntent};
use crate::app::pane::PaneEvent;
use gpui::{Context, Modifiers, Pixels, Point};
use rustterm::terminal::TerminalLink;

pub(super) struct LinkPress {
    target: TerminalLink,
    position: Point<Pixels>,
    cancelled: bool,
}

fn link_modifier(modifiers: Modifiers) -> bool {
    modifiers.control && !modifiers.alt && !modifiers.shift && !modifiers.platform
}

impl LinkPress {
    pub(super) fn new(target: TerminalLink, position: Point<Pixels>) -> Self {
        Self {
            target,
            position,
            cancelled: false,
        }
    }

    pub(super) fn update(&mut self, position: Point<Pixels>, modifiers: Modifiers) {
        self.cancelled |= !link_modifier(modifiers) || (position - self.position).magnitude() > 2.;
    }

    fn complete(
        mut self,
        position: Point<Pixels>,
        modifiers: Modifiers,
        target: Option<&TerminalLink>,
    ) -> bool {
        self.update(position, modifiers);
        !self.cancelled && target == Some(&self.target)
    }
}

impl TerminalView {
    // Output can change without a pointer event. Keep the pointer, never a stale URL.
    pub(super) fn hovered_link(&self, cx: &gpui::App) -> Option<TerminalLink> {
        let position = self.link_pointer?;
        if self.menu.is_some() {
            return None;
        }
        self.openable_link_at(position, cx)
    }

    pub(super) fn update_link_hover(
        &mut self,
        position: Point<Pixels>,
        modifiers: Modifiers,
        dragging: bool,
        cx: &mut Context<Self>,
    ) {
        let pointer = (!dragging && link_modifier(modifiers)).then_some(position);
        let previous = std::mem::replace(&mut self.link_pointer, pointer);
        if previous == pointer || self.menu.is_some() {
            return;
        }
        // Compare both positions against the current layout, even after scrolling.
        let cell = |point| self.link_cell(point, cx);
        let from = previous.and_then(cell);
        let to = pointer.and_then(cell);
        let target = |cell| self.openable_link_at_cell(cell);
        if from != to && from.and_then(target) != to.and_then(target) {
            cx.notify();
        }
    }

    fn link_cell(&self, position: Point<Pixels>, cx: &gpui::App) -> Option<(usize, usize)> {
        if self.chrome_blocked(cx) || !self.visible {
            return None;
        }
        if let Some((_, height)) = self.pinned_command()
            && position.y < self.bounds?.top() + height
        {
            return None;
        }
        let (column, row) = self.mouse_position(position)?;
        Some((usize::from(column), usize::from(row)))
    }

    pub(super) fn link_at_position(
        &self,
        position: Point<Pixels>,
        cx: &gpui::App,
    ) -> Option<TerminalLink> {
        let (column, row) = self.link_cell(position, cx)?;
        self.link_at_cell(column, row)
    }

    pub(super) fn link_at_cell(&self, column: usize, row: usize) -> Option<TerminalLink> {
        #[cfg(test)]
        tests::LINK_LOOKUPS.update(|n| n + 1);
        if self.show_final_alternate {
            return None;
        }
        self.snapshot
            .as_ref()?
            .link_at(column, row)
            .filter(|link| self.is_ssh() || matches!(link, TerminalLink::Url(_)))
    }

    fn openable_link_at(&self, position: Point<Pixels>, cx: &gpui::App) -> Option<TerminalLink> {
        self.openable_link_at_cell(self.link_cell(position, cx)?)
    }

    fn openable_link_at_cell(&self, (column, row): (usize, usize)) -> Option<TerminalLink> {
        self.link_at_cell(column, row)
            .filter(|link| self.can_open_link(link))
    }

    pub(super) fn can_open_link(&self, link: &TerminalLink) -> bool {
        match link {
            TerminalLink::Url(_) => true,
            TerminalLink::RemotePath(_) => self.resource_session().is_some() && self.is_running(),
        }
    }

    pub(super) fn begin_link(
        &mut self,
        position: Point<Pixels>,
        modifiers: Modifiers,
        cx: &mut Context<Self>,
    ) -> bool {
        self.link_press = None;
        if !link_modifier(modifiers) {
            return false;
        }
        let Some(target) = self.openable_link_at(position, cx) else {
            return false;
        };
        self.link_press = Some(LinkPress::new(target, position));
        self.begin_selection_with_intent(
            position,
            rustterm::terminal::SelectionKind::Character,
            SelectionIntent::Preserve,
            cx,
        );
        true
    }

    pub(super) fn finish_link(
        &mut self,
        position: Point<Pixels>,
        modifiers: Modifiers,
        cx: &mut Context<Self>,
    ) {
        let Some(press) = self.link_press.take() else {
            return;
        };
        if let Some(target) = self.openable_link_at(position, cx)
            && press.complete(position, modifiers, Some(&target))
        {
            self.open_link(target, cx);
        }
    }

    pub(super) fn open_link(&self, target: TerminalLink, cx: &mut Context<Self>) {
        match target {
            TerminalLink::Url(url) => cx.open_url(&url),
            TerminalLink::RemotePath(path) => {
                let Some(run) = self.runs.get(self.viewed_run) else {
                    return;
                };
                cx.emit(PaneEvent::Focused(self.index));
                cx.emit(PaneEvent::RevealRemotePath {
                    index: self.index,
                    run: run.id(),
                    path,
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, px};

    thread_local! {
        pub(super) static LINK_LOOKUPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    #[gpui::test]
    fn link_hover_tracks_subcell_motion_without_reparsing_the_line(app: &mut gpui::TestAppContext) {
        use super::super::test_support::{focused_terminal, wait_for_terminal};
        use std::io::Write;

        let dir = tempfile::tempdir().unwrap();
        let (pane, ref mut cx, mut peer) = focused_terminal(app, &dir);
        let url = "https://example.org/";
        write!(peer, "log {url}").unwrap();
        wait_for_terminal(&pane, cx, "URL", |view, _| {
            !view.resize.is_pending() && view.link_at_cell(4, 0).is_some()
        });
        pane.update(cx, |view, cx| {
            let origin = view.cell_origin(view.bounds.unwrap(), 0, 4);
            let (width, height) = (view.cell_width, view.line_height);
            let at = |x: f32| origin + point(width * x, height * 0.5);
            let ctrl = Modifiers::control();
            view.update_link_hover(at(0.2), ctrl, false, cx);
            assert_eq!(view.hovered_link(cx), Some(TerminalLink::Url(url.into())));
            LINK_LOOKUPS.set(0);
            view.update_link_hover(at(0.8), ctrl, false, cx);
            assert_eq!(view.link_pointer, Some(at(0.8)));
            assert_eq!(LINK_LOOKUPS.get(), 0, "reparsed a link inside one cell");
            view.update_link_hover(at(-0.1), ctrl, false, cx);
            assert_eq!(view.hovered_link(cx), None);
        });
    }

    #[gpui::test]
    fn ctrl_clicking_a_url_keeps_typing_in_find(app: &mut gpui::TestAppContext) {
        use super::super::test_support::{focused_terminal, wait_for_terminal};
        use std::io::Write;

        let dir = tempfile::tempdir().unwrap();
        let (pane, ref mut cx, mut peer) = focused_terminal(app, &dir);
        cx.simulate_keystrokes("ctrl-shift-f");
        cx.simulate_input("error X");
        cx.simulate_keystrokes("shift-left");
        let url = "https://example.org/logs";
        peer.write_all(url.as_bytes()).unwrap();
        wait_for_terminal(&pane, cx, "log URL", |view, _| {
            !view.resize.is_pending() && view.link_at_cell(8, 0).is_some()
        });
        let hit = pane.read_with(cx, |view, _| {
            view.cell_origin(view.bounds.unwrap(), 0, 8) + point(px(1.), px(1.))
        });
        let ctrl = Modifiers::control();
        cx.simulate_modifiers_change(ctrl);
        cx.simulate_mouse_down(hit, gpui::MouseButton::Left, ctrl);
        cx.simulate_modifiers_change(Modifiers::none());
        cx.simulate_modifiers_change(ctrl);
        cx.simulate_mouse_up(hit, gpui::MouseButton::Left, ctrl);
        assert!(cx.cx.opened_url().is_none());
        cx.simulate_click(hit, ctrl);
        assert_eq!(cx.cx.opened_url().as_deref(), Some(url));
        cx.simulate_input("42");
        pane.read_with(cx, |view, cx| {
            assert_eq!(view.search_input.read(cx).value(), "error 42");
        });
        cx.simulate_click(hit, Modifiers::default());
        cx.update(|window, cx| assert!(pane.read(cx).focus.is_focused(window)));
    }

    #[gpui::test]
    fn dragging_link_text_from_find_leaves_the_selection_ready_to_copy(
        app: &mut gpui::TestAppContext,
    ) {
        use super::super::test_support::{focused_terminal, wait_for_terminal};
        use gpui::MouseButton;
        use std::io::Write;

        let dir = tempfile::tempdir().unwrap();
        let (pane, ref mut cx, mut peer) = focused_terminal(app, &dir);
        cx.simulate_keystrokes("ctrl-shift-f");
        cx.simulate_input("example");
        peer.write_all(b"https://example.org/logs").unwrap();
        wait_for_terminal(&pane, cx, "link in search results", |view, _| {
            !view.resize.is_pending() && view.link_at_cell(8, 0).is_some()
        });
        let [start, host, path] = pane.read_with(cx, |view, _| {
            let origin = view.cell_origin(view.bounds.unwrap(), 0, 8);
            [0.2, 10.8, 15.8].map(|x| origin + point(view.cell_width * x, view.line_height * 0.5))
        });
        let ctrl = Modifiers::control();
        let find = cx.debug_bounds("terminal-search-input").unwrap().center();
        for (end, moved, modifiers, expected) in [
            (host, true, ctrl, "example.org"),
            (path, false, ctrl, "example.org/logs"),
            (host, true, Modifiers::none(), "example.org"),
        ] {
            cx.simulate_click(find, Modifiers::none());
            cx.simulate_modifiers_change(ctrl);
            cx.simulate_mouse_down(start, MouseButton::Left, ctrl);
            if modifiers != ctrl {
                cx.simulate_modifiers_change(modifiers);
            }
            if moved {
                cx.simulate_mouse_move(end, Some(MouseButton::Left), modifiers);
            }
            cx.simulate_mouse_up(end, MouseButton::Left, modifiers);
            assert!(cx.cx.opened_url().is_none());
            cx.update(|window, cx| {
                assert!(pane.read(cx).focus.is_focused(window), "{modifiers:?}")
            });
            cx.simulate_keystrokes("ctrl-shift-c");
            wait_for_terminal(&pane, cx, expected, |_, cx| {
                cx.read_from_clipboard()
                    .and_then(|item| item.text())
                    .as_deref()
                    == Some(expected)
            });
        }
        pane.read_with(cx, |view, cx| {
            assert_eq!(view.search_input.read(cx).value(), "example")
        });
    }

    #[gpui::test]
    async fn ctrl_click_opens_a_link_without_losing_the_selected_text(
        app: &mut gpui::TestAppContext,
    ) {
        use super::super::test_support::{focused_terminal, wait_for_terminal};
        use gpui::MouseButton;
        use std::io::Write;

        let dir = tempfile::tempdir().unwrap();
        let (pane, ref mut cx, mut peer) = focused_terminal(app, &dir);
        let url = "https://example.org/logs";
        write!(peer, "job42 {url}").unwrap();
        wait_for_terminal(&pane, cx, "log URL", |view, _| {
            view.link_at_cell(8, 0) == Some(TerminalLink::Url(url.into()))
        });
        let [start, end, link, link_end] = pane.read_with(cx, |view, _| {
            let origin = view.cell_origin(view.bounds.unwrap(), 0, 0);
            [0.2, 4.8, 6.2, 10.8]
                .map(|x| origin + point(view.cell_width * x, view.line_height * 0.5))
        });
        let copy = |cx: &mut gpui::VisualTestContext| {
            pane.read_with(cx, |view, _| {
                view.runs[view.viewed_run].copy_selection().unwrap()
            })
        };
        let ctrl = Modifiers::control();
        cx.simulate_mouse_down(link, MouseButton::Left, ctrl);
        cx.simulate_mouse_move(link_end, Some(MouseButton::Left), ctrl);
        cx.simulate_mouse_up(link_end, MouseButton::Left, ctrl);
        assert!(cx.cx.opened_url().is_none());
        assert_eq!(copy(cx).await.unwrap().as_deref(), Some("https"));

        cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::none());
        assert_eq!(copy(cx).await.unwrap().as_deref(), Some("job42"));
        cx.simulate_mouse_down(link, MouseButton::Left, ctrl);
        cx.simulate_mouse_up(link, MouseButton::Left, Modifiers::none());
        assert!(cx.cx.opened_url().is_none());
        assert_eq!(copy(cx).await.unwrap().as_deref(), Some("job42"));

        cx.simulate_click(link, ctrl);
        assert_eq!(cx.cx.opened_url().as_deref(), Some(url));
        assert_eq!(copy(cx).await.unwrap().as_deref(), Some("job42"));
    }

    #[gpui::test]
    fn stationary_pointer_tracks_the_link_in_the_latest_output(app: &mut gpui::TestAppContext) {
        use super::super::test_support::{focused_terminal, wait_for_terminal};
        use std::io::Write;

        let dir = tempfile::tempdir().unwrap();
        let (pane, ref mut cx, mut peer) = focused_terminal(app, &dir);
        let mut replace = |text: &str, cx: &mut gpui::VisualTestContext| {
            // Overwrite first so the next URL replaces the current one without
            // an intervening blank frame that legitimately closes the tooltip.
            peer.write_all(format!("\r{text}\x1b[K").as_bytes())
                .unwrap();
            wait_for_terminal(&pane, cx, text, |view, _| {
                view.snapshot.as_ref().is_some_and(|snapshot| {
                    snapshot.lines[0]
                        .cells
                        .iter()
                        .map(|cell| cell.text.as_str())
                        .collect::<String>()
                        .trim_end()
                        == text
                })
            });
        };
        replace("https://example.org/first", cx);
        let hit = pane.read_with(cx, |view, _| {
            view.cell_origin(view.bounds.unwrap(), 0, 4) + point(px(2.), px(2.))
        });
        cx.simulate_modifiers_change(Modifiers::control());
        cx.simulate_mouse_move(hit, None, Modifiers::control());
        cx.run_until_parked();
        cx.simulate_mouse_move(hit + point(px(1.), px(0.)), None, Modifiers::control());
        cx.run_until_parked();
        cx.background_executor
            .advance_clock(std::time::Duration::from_secs(1));
        cx.run_until_parked();
        let hovered =
            |cx: &mut gpui::VisualTestContext| pane.read_with(cx, |view, cx| view.hovered_link(cx));
        assert_eq!(
            hovered(cx),
            Some(TerminalLink::Url("https://example.org/first".into()))
        );
        let initial_width = cx.debug_bounds("ui-tooltip").unwrap().size.width;
        let next = "https://example.org/logs/updated-build-output";
        replace(next, cx);
        assert_eq!(hovered(cx), Some(TerminalLink::Url(next.into())));
        assert!(cx.debug_bounds("ui-tooltip").unwrap().size.width > initial_width);
        replace("finished", cx);
        assert_eq!(hovered(cx), None);
        assert!(cx.debug_bounds("ui-tooltip").is_none());

        // A drag entering this pane has no local selection gesture.
        let ctrl = Modifiers::control();
        cx.simulate_mouse_move(hit, Some(gpui::MouseButton::Left), ctrl);
        replace("https://example.org/replaced", cx);
        assert_eq!(
            hovered(cx),
            None,
            "a redraw reactivated hover during a drag"
        );
        cx.simulate_mouse_move(hit, None, ctrl);
        assert!(hovered(cx).is_some());

        cx.simulate_mouse_down(hit, gpui::MouseButton::Left, ctrl);
        replace("https://example.org/other", cx);
        cx.simulate_mouse_up(hit, gpui::MouseButton::Left, ctrl);
        assert!(cx.cx.opened_url().is_none());
        cx.simulate_click(hit, ctrl);
        assert_eq!(
            cx.cx.opened_url().as_deref(),
            Some("https://example.org/other")
        );
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn structured_web_links_open_on_ctrl_click_in_ssh_output(app: &mut gpui::TestAppContext) {
        use super::super::{PADDING, test_support::terminal};
        use std::time::{Duration, Instant};
        let dir = tempfile::tempdir().unwrap();
        let url = "https://example.org/api?v=1";
        let (_server, _, [session]) =
            crate::app::test_ssh::with_output(dir.path(), &format!("url={url}\r\n"));
        let (pane, ref mut cx) = terminal(app, session, &dir);
        cx.update(|window, _| window.activate_window());
        let deadline = Instant::now() + Duration::from_secs(4);
        let hit = loop {
            cx.run_until_parked();
            if let Some(position) = pane.read_with(cx, |view, _| {
                let area = view.bounds?;
                let snapshot = view.snapshot.as_ref()?;
                // A resize intentionally cancels all pending pointer gestures.
                if view.resize.is_pending()
                    || (snapshot.columns, snapshot.rows) != view.resize.requested_size()
                {
                    return None;
                }
                let cell = snapshot.lines.first()?.cells.get(7)?;
                cell.underline.then(|| {
                    point(
                        area.left() + px(PADDING) + view.gutter_width() + view.cell_width * 7.5,
                        area.top() + px(PADDING) + view.line_height * 0.5,
                    )
                })
            }) {
                break position;
            }
            assert!(Instant::now() < deadline, "expected an underlined URL");
            std::thread::sleep(Duration::from_millis(5));
            cx.background_executor
                .advance_clock(Duration::from_millis(30));
        };
        cx.simulate_click(hit, Modifiers::default());
        assert!(cx.cx.opened_url().is_none());
        let ctrl = Modifiers::control();
        cx.simulate_modifiers_change(ctrl);
        cx.simulate_mouse_move(hit, None, ctrl);
        pane.read_with(cx, |view, cx| {
            assert_eq!(view.hovered_link(cx), Some(TerminalLink::Url(url.into())));
        });
        cx.simulate_mouse_down(hit, gpui::MouseButton::Left, ctrl);
        pane.read_with(cx, |view, _| {
            assert!(
                view.link_press.is_some(),
                "Ctrl+click did not capture the URL"
            );
        });
        cx.simulate_mouse_up(hit, gpui::MouseButton::Left, ctrl);
        assert_eq!(cx.cx.opened_url().as_deref(), Some(url));
    }

    #[test]
    fn link_click_requires_release_on_the_original_target_without_a_drag_or_modifier_change() {
        let target = TerminalLink::Url("https://example.org".into());
        let origin = point(px(10.), px(10.));
        let ctrl = Modifiers {
            control: true,
            ..Default::default()
        };
        let press = || LinkPress::new(target.clone(), origin);
        assert!(press().complete(origin + point(px(1.), px(0.)), ctrl, Some(&target)));
        assert!(!press().complete(origin, ctrl, None));
        assert!(!press().complete(origin, Modifiers::default(), Some(&target)));
        assert!(!press().complete(
            origin,
            ctrl,
            Some(&TerminalLink::Url("https://example.net".into()))
        ));
        let mut drag = press();
        drag.update(origin + point(px(10.), px(0.)), ctrl);
        assert!(
            !drag.complete(origin, ctrl, Some(&target)),
            "moving back must not reactivate a cancelled click"
        );
        let mut changed = press();
        changed.update(
            origin,
            Modifiers {
                shift: true,
                ..ctrl
            },
        );
        assert!(!changed.complete(origin, ctrl, Some(&target)));
    }
}

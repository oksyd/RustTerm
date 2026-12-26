use super::TerminalView;
use crate::app::pane::PaneEvent;
use gpui::{Context, Modifiers, Pixels, Point};
use rustterm::terminal::TerminalLink;

pub(super) struct LinkPress {
    target: TerminalLink,
    position: Point<Pixels>,
    cancelled: bool,
}

pub(super) fn link_modifier(modifiers: Modifiers) -> bool {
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
    pub(super) fn update_link_hover(
        &mut self,
        position: Point<Pixels>,
        modifiers: Modifiers,
        dragging: bool,
        cx: &mut Context<Self>,
    ) {
        let link = if !dragging && link_modifier(modifiers) {
            self.openable_link_at(position, cx)
        } else {
            None
        };
        if self.hovered_link != link {
            self.hovered_link = link;
            cx.notify();
        }
    }

    pub(super) fn link_at_position(
        &self,
        position: Point<Pixels>,
        cx: &gpui::App,
    ) -> Option<TerminalLink> {
        if self.chrome_blocked(cx) || !self.visible {
            return None;
        }
        let (column, row) = self.mouse_position(position)?;
        self.link_at_cell(usize::from(column), usize::from(row))
    }

    pub(super) fn link_at_cell(&self, column: usize, row: usize) -> Option<TerminalLink> {
        if self.show_final_alternate {
            return None;
        }
        self.snapshot
            .as_ref()?
            .link_at(column, row)
            .filter(|link| self.is_ssh() || matches!(link, TerminalLink::Url(_)))
    }

    fn openable_link_at(&self, position: Point<Pixels>, cx: &gpui::App) -> Option<TerminalLink> {
        self.link_at_position(position, cx)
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
        self.begin_selection(position, rustterm::terminal::SelectionKind::Character, cx);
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
        pane.read_with(cx, |view, _| {
            assert_eq!(view.hovered_link, Some(TerminalLink::Url(url.into())));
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

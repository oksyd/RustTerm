use super::{
    Workspace,
    connection_kind::{ConnectionKind, describe},
};
use crate::app::{
    pane::Pane,
    ui::{self, Icon},
    window_frame::WindowFrame,
};
use gpui::{AnyElement, Context, Div, Window, div, prelude::*, px, relative, rgb};
use rustterm::i18n::{messages as i18n_key, tr};

const CONNECTION_MIN: f32 = 172.;
const ACTIVITY_MIN: f32 = 52.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NoticeSource {
    Workspace,
    Layout,
    Navigation,
    Save,
    Sync,
    RdpFile,
    Session(usize),
    Profile(rustterm::config::Uuid),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    Application,
    Window(gpui::WindowId),
    Session(usize),
}

#[derive(Clone)]
struct Notice {
    id: u64,
    scope: Scope,
    source: NoticeSource,
    message: rustterm::i18n::Message,
}

#[derive(Default)]
pub(super) struct Notices {
    entries: std::collections::VecDeque<Notice>,
    sequence: u64,
}

impl Notices {
    pub(super) fn report(&mut self, source: NoticeSource, message: rustterm::i18n::Message) {
        let scope = match source {
            NoticeSource::Session(pane) => Scope::Session(pane),
            _ => Scope::Application,
        };
        self.push(scope, source, message);
    }

    pub(super) fn report_in(
        &mut self,
        window: &Window,
        source: NoticeSource,
        message: rustterm::i18n::Message,
    ) {
        self.push(
            Scope::Window(window.window_handle().window_id()),
            source,
            message,
        );
    }

    fn push(&mut self, scope: Scope, source: NoticeSource, message: rustterm::i18n::Message) {
        const LIMIT: usize = 8;
        let replace = matches!(
            source,
            NoticeSource::Save
                | NoticeSource::Layout
                | NoticeSource::Navigation
                | NoticeSource::Sync
                | NoticeSource::RdpFile
        );
        let text = message.render();
        self.entries.retain(|item| {
            item.scope != scope
                || item.source != source
                || (!replace && item.message.render() != text)
        });
        // Keep noisy connections from evicting failures in other sessions.
        let mut previous = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, item)| item.scope == scope);
        if let Some((oldest, _)) = previous.next()
            && previous.count() >= LIMIT - 1
        {
            self.entries.remove(oldest);
        }
        self.sequence = self.sequence.wrapping_add(1);
        self.entries.push_back(Notice {
            id: self.sequence,
            scope,
            source,
            message,
        });
    }

    pub(super) fn resolve(&mut self, source: NoticeSource) {
        self.entries.retain(|entry| entry.source != source);
    }

    pub(super) fn resolve_in(&mut self, window: gpui::WindowId, source: NoticeSource) {
        self.entries
            .retain(|entry| entry.source != source || entry.scope != Scope::Window(window));
    }

    pub(super) fn forget_window(&mut self, window: gpui::WindowId) {
        self.entries
            .retain(|entry| entry.scope != Scope::Window(window));
    }

    #[cfg(test)]
    pub(super) fn latest(&self) -> Option<&rustterm::i18n::Message> {
        self.entries.back().map(|entry| &entry.message)
    }
}

impl Workspace {
    fn current_notice(&self, window: &Window, immersive: bool) -> Option<(&Notice, usize)> {
        let host = self.host(window);
        let mut visible = self
            .notices
            .entries
            .iter()
            .rev()
            .filter(|notice| match notice.scope {
                Scope::Session(pane) if immersive => host.focused() == pane,
                Scope::Session(pane) => host.contains(pane),
                Scope::Application => {
                    !immersive && window.window_handle() == self.primary.state.handle
                }
                Scope::Window(id) => !immersive && window.window_handle().window_id() == id,
            });
        Some((visible.next()?, 1 + visible.count()))
    }

    fn dismiss_notice(&mut self, window: &Window, id: u64) {
        if self
            .current_notice(window, self.host(window).immersive)
            .is_some_and(|(latest, _)| latest.id == id)
        {
            self.notices.entries.retain(|item| item.id != id);
        }
    }
}

impl Workspace {
    fn notice_caption(&self, notice: &Notice) -> String {
        let label = match notice.source {
            NoticeSource::Session(pane) => self.pane_display_name(pane),
            NoticeSource::Profile(id) => self
                .config
                .profiles
                .iter()
                .find(|p| p.id == id)
                .map(|p| p.name.clone()),
            NoticeSource::RdpFile => Some(".rdp".to_owned()),
            NoticeSource::Save => Some(tr(i18n_key::WORKSPACE_GLOBAL_SETTINGS).into()),
            NoticeSource::Sync => Some("Git".to_owned()),
            NoticeSource::Workspace | NoticeSource::Layout | NoticeSource::Navigation => None,
        };
        let text = notice.message.render();
        match label {
            Some(label) => format!("{label} · {text}"),
            None => text,
        }
    }

    pub(super) fn window_footer(
        &self,
        immersive: bool,
        dock_width: Option<f32>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if immersive {
            self.fullscreen_notice(window, cx)
                .map(IntoElement::into_any_element)
        } else {
            Some(self.render_statusbar(dock_width, window, cx))
        }
    }

    fn fullscreen_notice(&self, window: &Window, cx: &Context<Self>) -> Option<Div> {
        let (notice, count) = self.current_notice(window, true)?;
        Some(
            div()
                .absolute()
                .bottom(px(12.))
                .right(px(12.))
                .h(px(ui::STATUS_HEIGHT))
                .flex()
                .occlude()
                .capture_any_mouse_down(cx.listener(|this, _, _, cx| this.release_rdp_control(cx)))
                .child(self.render_workspace_error(notice, count, 320., cx)),
        )
    }

    fn render_workspace_error(
        &self,
        displayed: &Notice,
        count: usize,
        width: f32,
        cx: &Context<Self>,
    ) -> Div {
        let id = displayed.id;
        let text = self.notice_caption(displayed);
        let tooltip = text.clone();
        let target = match displayed.source {
            NoticeSource::Session(id) if self.panes.contains_key(&id) => Some(id),
            _ => None,
        };
        div()
            .debug_selector(|| "workspace-error".into())
            .h_full()
            .flex()
            .flex_shrink_0()
            .w(px(width))
            .min_w_0()
            .items_center()
            .gap_1()
            .px_1()
            .bg(rgb(ui::colors().danger_bg))
            .text_color(rgb(ui::colors().danger))
            .text_size(px(11.))
            .child(
                div()
                    .id("workspace-error")
                    .debug_selector(|| "workspace-error-message".into())
                    .flex()
                    .items_center()
                    .gap_1()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .tooltip(move |_, cx| cx.new(|_| ui::Tooltip(tooltip.clone())).into())
                    .child(
                        ui::icon(Icon::Warning)
                            .size(px(13.))
                            .text_color(rgb(ui::colors().danger)),
                    )
                    .when(count > 1, |row| row.child(count.to_string()))
                    .when(width >= 144., |row| {
                        row.child(
                            div()
                                .min_w_0()
                                .truncate()
                                .child(text.lines().next().unwrap_or_default().to_owned()),
                        )
                    })
                    .when_some(target, |row, pane| {
                        row.cursor_pointer()
                            .on_click(cx.listener(move |ws, _, window, cx| {
                                if ws
                                    .current_notice(window, ws.host(window).immersive)
                                    .is_some_and(|(notice, _)| notice.id == id)
                                    && !ws.input_composing(window, cx)
                                {
                                    ws.in_pane_window(pane, window, cx, move |ws, window, cx| {
                                        ws.reveal_session(pane, window, cx);
                                    });
                                }
                            }))
                    }),
            )
            .child(ui::copy_error_button(text))
            .child(
                ui::icon_button(
                    "dismiss-workspace-error",
                    Icon::Close,
                    i18n_key::TERMINAL_DISMISS_NOTIFICATION,
                )
                .size(px(24.))
                .debug_selector(|| "dismiss-workspace-error".into())
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.dismiss_notice(window, id);
                    cx.notify();
                })),
            )
    }

    fn connection_status(
        &self,
        focused: usize,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if let Some(Pane::Rdp(view)) = self.panes.get(&focused) {
            return view.update(cx, |view, cx| view.render_status(compact, cx));
        }
        let pane = self.panes.get(&focused);
        let profile = self.pane_profiles.get(&focused);
        let state = pane
            .map(|pane| pane.status_text(cx))
            .unwrap_or_else(|| tr(i18n_key::WORKSPACE_READY).into());
        let color = pane
            .map(|pane| pane.status_color(cx))
            .unwrap_or(ui::colors().muted);
        let detail = pane.map(|pane| pane.status_details(cx)).unwrap_or_default();
        let target = profile
            .map(|profile| describe(&profile.connection))
            .unwrap_or_default();
        let name = self
            .pane_display_name(focused)
            .or_else(|| match pane {
                Some(Pane::Terminal(view)) => Some(view.read(cx).display_name().to_owned()),
                _ => None,
            })
            .unwrap_or_default();
        let tooltip = format!("{name} · {state}\n{target}\n{detail}");
        let protocol = profile.map_or(
            if matches!(pane, Some(Pane::Terminal(view)) if view.read(cx).is_container()) {
                "Docker"
            } else {
                ""
            },
            |profile| ConnectionKind::of(&profile.connection).label(),
        );
        let label = if protocol.is_empty() {
            state
        } else {
            format!("{protocol} · {state}")
        };
        div()
            .id("focused-pane-status")
            .debug_selector(|| "focused-pane-status".into())
            .px_3()
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .gap_2()
            .tooltip(move |_, cx| cx.new(|_| ui::Tooltip(tooltip.clone())).into())
            .child(
                div()
                    .size(px(6.))
                    .flex_shrink_0()
                    .rounded_full()
                    .bg(rgb(color)),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .max_w(relative(0.75))
                    .truncate()
                    .child(label),
            )
            .child(self.session_label(focused, &name))
            .into_any_element()
    }

    fn save_feedback(&self, cx: &Context<Self>) -> Div {
        let slot = div()
            .w(px(ui::metrics::CONTROL))
            .h_full()
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center();
        let (icon, label, color) = if self.saving || self.pending_credentials > 0 {
            (Icon::More, i18n_key::WORKSPACE_SAVING, ui::colors().muted)
        } else if self.save_failed {
            return slot.child(
                ui::icon_button(
                    "retry-save",
                    Icon::Refresh,
                    i18n_key::WORKSPACE_RETRY_SAVING,
                )
                .debug_selector(|| "retry-save".into())
                .bg(rgb(ui::colors().danger_bg))
                .on_click(cx.listener(|this, _, _, cx| this.save(cx))),
            );
        } else if self.save_confirmation.is_some() {
            (Icon::Check, i18n_key::COMMON_SAVED, ui::colors().success)
        } else {
            return slot;
        };
        slot.child(
            div()
                .id("save-feedback")
                .h_full()
                .flex()
                .items_center()
                .tooltip(move |_, cx| cx.new(|_| ui::Tooltip(tr(label).into())).into())
                .child(ui::icon(icon).text_color(rgb(color))),
        )
    }

    fn render_statusbar(
        &self,
        dock_width: Option<f32>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let frame = WindowFrame::new(window);
        let corners = frame.corners;
        let main = window.window_handle() == self.primary.state.handle;
        let panel = if main {
            super::activity::panel_width(dock_width, window)
        } else {
            dock_width.unwrap_or_else(super::activity::tools_width)
        };
        let available =
            f32::from(frame.content_size(window.viewport_size()).width - corners.bottom_left)
                - panel
                - ui::metrics::CONTROL;
        let has_update = main && self.updates.read(cx).attention();
        let available = available - if has_update { ui::metrics::CONTROL } else { 0. };
        let notice = self.current_notice(window, false);
        let notice_width = if notice.is_none() {
            0.
        } else {
            ((available - CONNECTION_MIN - 2. * ACTIVITY_MIN) * 0.55).clamp(92., 320.)
        };
        let available = available - notice_width;
        let session_status = {
            let metrics = self.resource_summary(window);
            let room = available - CONNECTION_MIN;
            let metrics_width = metrics.as_ref().map_or(0., |summary| {
                summary.update(cx, |view, cx| view.fit(room - 2. * ACTIVITY_MIN, cx))
            });
            let activity_width = ((room - metrics_width) * 0.5).clamp(ACTIVITY_MIN, 196.);
            div()
                .flex()
                .flex_1()
                .min_w_0()
                .h_full()
                .items_center()
                .overflow_hidden()
                .child(self.connection_status(self.window_focus(window), available < 530., cx))
                .children(self.render_command_notice(activity_width, window, cx))
                .children(self.render_transfer_status(activity_width, window, cx))
                .children(metrics)
                .children(notice.map(|(entry, count)| {
                    self.render_workspace_error(entry, count, notice_width, cx)
                }))
        };
        div()
            .h(px(ui::STATUS_HEIGHT))
            .flex_shrink_0()
            .flex()
            .items_center()
            .overflow_hidden()
            .bg(rgb(ui::colors().status))
            .rounded_bl(corners.bottom_left)
            .rounded_br(corners.bottom_right)
            .pl(corners.bottom_left)
            .border_t_1()
            .border_color(rgb(ui::colors().border))
            .text_size(px(11.))
            .text_color(rgb(ui::colors().muted))
            .child(session_status)
            .when(main, |bar| bar.child(self.save_feedback(cx)))
            .when(has_update, |bar| {
                let tooltip = self.updates.read(cx).message().render();
                bar.child(
                    ui::icon_button_enabled("update-available", Icon::Download, tooltip, true)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.open_settings(
                                crate::app::forms::SettingsSection::Updates,
                                window,
                                cx,
                            )
                        })),
                )
            })
            .child(self.render_panel_buttons(panel, window, cx))
            .into_any_element()
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::super::test_support::workspace;
    use super::*;

    #[gpui::test]
    fn fullscreen_shows_only_errors_for_the_visible_desktop(app: &mut gpui::TestAppContext) {
        let (_dir, owner, cx) = workspace(app, Default::default());
        owner.update_in(cx, |ws, window, cx| {
            let id = ws.primary.focused();
            ws.open_profile(
                rustterm::config::Profile::local("other", Default::default()),
                None,
                window,
                cx,
            );
            ws.notices.report(
                NoticeSource::Session(id),
                rustterm::i18n::Message::from_error("offline"),
            );
            assert!(ws.fullscreen_notice(window, cx).is_none());
            ws.focus_pane(id, window, cx);
            for i in 0..10 {
                ws.notices.report(
                    NoticeSource::Workspace,
                    rustterm::i18n::Message::from_error(format!("later {i}")),
                );
            }
            assert!(ws.fullscreen_notice(window, cx).is_some());
            ws.notices.resolve(NoticeSource::Session(id));
            assert!(ws.fullscreen_notice(window, cx).is_none());
        });
    }

    #[gpui::test]
    fn dismissing_a_window_error_leaves_the_other_windows_later_error_alone(
        app: &mut gpui::TestAppContext,
    ) {
        use rustterm::i18n::Message;
        let (_dir, owner, cx) = workspace(app, Default::default());
        let handle = owner.update_in(cx, |ws, window, cx| {
            let pane = ws.primary.focused();
            ws.move_dragged_tab(ws.primary.tabs[0].id, None, None, window, cx);
            ws.notices
                .report(NoticeSource::Session(pane), Message::from_error("offline"));
            ws.notices
                .report(NoticeSource::Save, Message::from_error("not saved"));
            cx.notify();
            ws.pane_window(pane).unwrap()
        });
        let mut other = gpui::VisualTestContext::from_window(handle, cx);
        other.update(|window, _| window.activate_window());
        other.run_until_parked();
        let close = other.debug_bounds("dismiss-workspace-error").unwrap();
        other.simulate_click(close.center(), Default::default());
        owner.read_with(cx, |ws, _| {
            assert_eq!(ws.notices.entries.len(), 1);
            assert_eq!(
                ws.notices.entries.back().unwrap().source,
                NoticeSource::Save
            );
        });
    }

    #[gpui::test]
    fn opening_a_profile_only_clears_its_error_in_the_originating_window(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, cx) = workspace(app, Default::default());
        let profile = rustterm::config::Profile::local("Retry", Default::default());
        let source = NoticeSource::Profile(profile.id);
        let handle = owner.update_in(cx, |ws, window, cx| {
            let pane = ws.primary.focused();
            ws.move_dragged_tab(ws.primary.tabs[0].id, None, None, window, cx);
            ws.notices
                .report_in(window, source, "First error".to_string().into());
            ws.pane_window(pane).unwrap()
        });
        let mut other = gpui::VisualTestContext::from_window(handle, cx);
        owner.update_in(&mut other, |ws, window, cx| {
            ws.notices
                .report_in(window, source, "Second error".to_string().into());
            ws.open_profile(profile, None, window, cx);
            assert!(ws.current_notice(window, false).is_none());
        });
        owner.update_in(cx, |ws, window, _| {
            let (notice, count) = ws
                .current_notice(window, false)
                .expect("another window's retry must not dismiss this error");
            assert_eq!(count, 1);
            assert_eq!(notice.message.render(), "First error");
        });
    }

    #[gpui::test]
    fn background_error_leaves_session_and_tools_visible_and_preserves_focus(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, ws, cx) = workspace(app, Default::default());
        cx.simulate_resize(gpui::size(px(700.), px(540.)));
        cx.run_until_parked();
        let focus = cx.update(|window, cx| window.focused(cx));
        ws.update_in(cx, |ws, _, cx| {
            ws.notices.report(
                NoticeSource::Workspace,
                i18n_key::WORKSPACE_NO_OPEN_SESSIONS.into(),
            );
            cx.notify();
        });
        cx.run_until_parked();
        let status = cx
            .debug_bounds("focused-pane-status")
            .expect("session identity");
        let notice = cx.debug_bounds("workspace-error").expect("failure");
        let tools = cx.debug_bounds("panel-buttons").unwrap();
        assert!(status.right() <= notice.left() && notice.right() <= tools.left());
        assert!(cx.update(|window, cx| window.focused(cx)) == focus);
    }

    #[gpui::test]
    fn clicking_a_session_error_exposes_the_terminal_behind_a_narrow_tool_overlay(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, cx) = workspace(app, Default::default());
        cx.simulate_resize(gpui::size(px(480.), px(540.)));
        owner.update_in(cx, |ws, window, cx| {
            ws.open_session_tool(super::super::SessionTool::Commands, window, cx);
            ws.notices.report(
                NoticeSource::Session(ws.window_focus(window)),
                "offline".to_owned().into(),
            );
            cx.notify();
        });
        cx.run_until_parked();
        assert!(owner.read_with(cx, |ws, _| ws.primary.dock.overlay));
        let message = cx.debug_bounds("workspace-error-message").unwrap();
        assert!(
            message.size.width >= px(16.) && message.right() <= px(480.),
            "{message:?}"
        );
        cx.simulate_click(message.center(), Default::default());
        cx.run_until_parked();
        cx.update(|window, cx| {
            let ws = owner.read(cx);
            assert!(!ws.window_dock(window).overlay);
            assert!(ws.session_focus(window, cx).contains_focused(window, cx));
            assert!(
                ws.current_notice(window, false).is_some(),
                "keep the error available to copy"
            );
        });
    }

    #[gpui::test]
    fn notices_deduplicate_and_recovery_clears_only_the_resolved_error(
        app: &mut gpui::TestAppContext,
    ) {
        use rustterm::i18n::Message;
        let (_dir, ws, cx) = workspace(app, Default::default());
        ws.update_in(cx, |ws, window, cx| {
            for _ in 0..3 {
                ws.notices.report(
                    NoticeSource::Session(ws.primary.focused()),
                    Message::from_error("not connected"),
                );
            }
            ws.notices
                .report(NoticeSource::Save, Message::from_error("write failed"));
            let stale = ws.notices.entries.back().unwrap().clone();
            ws.notices
                .report(NoticeSource::Sync, Message::from_error("sync failed"));
            ws.dismiss_notice(window, stale.id);
            assert_eq!(ws.notices.entries.len(), 3);
            ws.clear_save_failure();
            assert_eq!(ws.notices.entries.len(), 2);
            cx.notify();
        });
        cx.run_until_parked();
        let close = cx.debug_bounds("dismiss-workspace-error").unwrap();
        cx.simulate_click(close.center(), Default::default());
        cx.run_until_parked();
        cx.read(|cx| {
            let ws = ws.read(cx);
            let notice = ws.notices.entries.back().unwrap();
            assert_eq!(ws.notice_caption(notice), "Local · not connected");
            assert_eq!(ws.notices.entries.len(), 1);
        });
    }

    #[gpui::test]
    fn save_feedback_keeps_connection_and_dock_bounds_stable(app: &mut gpui::TestAppContext) {
        let (_dir, ws, cx) = workspace(app, Default::default());
        let positions = |cx: &mut gpui::VisualTestContext| {
            [
                "focused-pane-status",
                "panel-buttons",
                "dock-files",
                "dock-connections",
            ]
            .map(|id| cx.debug_bounds(id).unwrap())
        };
        for width in [700., 1280.] {
            cx.simulate_resize(gpui::size(px(width), px(540.)));
            cx.run_until_parked();
            let initial = positions(cx);
            assert!(initial[0].right() <= initial[1].left());
            assert!(initial[1].left() <= initial[2].left());
            assert!(initial[3].right() <= initial[1].right());
            for saving in [true, false] {
                ws.update_in(cx, |ws, _, cx| {
                    ws.saving = saving;
                    cx.notify();
                });
                cx.run_until_parked();
                assert_eq!(positions(cx), initial);
            }
        }
    }
}

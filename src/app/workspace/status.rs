use super::{Menu, Workspace, connection_labels::describe, tab_windows::SessionWindow};
use crate::app::connection_kind::ConnectionKind;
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
    RdpStaging,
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

impl Notice {
    fn session(&self) -> Option<usize> {
        match self.source {
            NoticeSource::Session(pane) => Some(pane),
            _ => None,
        }
    }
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
        // A repeat moves to the front of the list without changing the selected notice.
        if let Some(index) = self.entries.iter().position(|item| {
            item.scope == scope && item.source == source && item.message.render() == text
        }) && let Some(mut notice) = self.entries.remove(index)
        {
            notice.message = message;
            self.entries.push_back(notice);
            return;
        }
        if replace {
            self.entries
                .retain(|item| item.scope != scope || item.source != source);
        }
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

    pub(super) fn dismiss(&mut self, id: u64) {
        self.entries.retain(|item| item.id != id);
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
    fn visible_notices<'a>(
        &'a self,
        host: &'a SessionWindow,
        immersive: bool,
    ) -> impl Iterator<Item = &'a Notice> {
        self.notices
            .entries
            .iter()
            .rev()
            .filter(move |notice| match notice.scope {
                Scope::Session(pane) if immersive => host.focused() == pane,
                Scope::Session(pane) => host.contains(pane),
                Scope::Application => !immersive && host.state.handle == self.primary.state.handle,
                Scope::Window(id) => !immersive && host.state.handle.window_id() == id,
            })
    }

    fn current_notice(&self, window: &Window, immersive: bool) -> Option<(&Notice, usize)> {
        let mut visible = self.visible_notices(self.host(window), immersive);
        Some((visible.next()?, 1 + visible.count()))
    }

    pub(super) fn notice_entries(
        &self,
        window: gpui::WindowId,
    ) -> impl Iterator<Item = (u64, Option<usize>, String)> {
        self.host_by_id(window).into_iter().flat_map(|host| {
            self.visible_notices(host, host.immersive)
                .map(|notice| (notice.id, notice.session(), self.notice_caption(notice)))
        })
    }

    pub(super) fn reveal_notice(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let host = self.host(window);
        let target = self
            .visible_notices(host, host.immersive)
            .find(|notice| notice.id == id)
            .and_then(Notice::session);
        if let Some(pane) = target
            && host.contains(pane)
            && !self.input_composing(window, cx)
        {
            self.focus_pane(pane, window, cx);
        }
    }

    fn dismiss_notice(&mut self, window: &Window, id: u64) {
        if self
            .current_notice(window, self.host(window).immersive)
            .is_some_and(|(latest, _)| latest.id == id)
        {
            self.notices.dismiss(id);
        }
    }

    pub(super) fn dismiss_status_button(
        id: &'static str,
        cx: &Context<Self>,
        dismiss: impl Fn(&mut Self, &Window) + 'static,
    ) -> gpui::Stateful<Div> {
        ui::icon_button(id, Icon::Close, i18n_key::TERMINAL_DISMISS_NOTIFICATION)
            .size(px(24.))
            .debug_selector(move || id.into())
            .on_mouse_down(gpui::MouseButton::Left, |_, window, _| {
                window.prevent_default()
            })
            .on_click(
                cx.listener(move |ws, event: &gpui::ClickEvent, window, cx| {
                    if event.click_count() != 1 {
                        return;
                    }
                    dismiss(ws, window);
                    // Only keyboard activation needs a new focus target when the button disappears.
                    if event.is_keyboard() {
                        ws.restore_focus(window, cx);
                    }
                    cx.notify();
                }),
            )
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
            NoticeSource::RdpStaging => Some("RDP".to_owned()),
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
                .child(self.render_workspace_error(notice, count, 320., window, cx)),
        )
    }

    fn render_workspace_error(
        &self,
        displayed: &Notice,
        count: usize,
        width: f32,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let id = displayed.id;
        let text = self.notice_caption(displayed);
        let tooltip = text.clone();
        let menu = Menu::Notices(window.window_handle().window_id());
        let warning = ui::icon(Icon::Warning)
            .size(px(13.))
            .text_color(rgb(ui::colors().danger));
        div()
            .id(("status-notice", id))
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
            .when(count > 1, |row| {
                row.child(
                    div()
                        .id("workspace-notice-count")
                        .debug_selector(|| "workspace-notice-count".into())
                        .relative()
                        .flex()
                        .items_center()
                        .h_full()
                        .gap_1()
                        .px_1()
                        .tab_index(0)
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(ui::colors().hover)))
                        .focus(|s| s.bg(rgb(ui::colors().selected)))
                        .tooltip(ui::hint(tr(i18n_key::WORKSPACE_SHOW_NOTICES)))
                        .child(self.menu_button_bounds(menu, cx))
                        .child(warning)
                        .child(count.to_string())
                        .map(ui::preserve_input_focus)
                        .on_click(cx.listener(move |ws, _, window, cx| {
                            ws.toggle_menu(menu, window, cx);
                        })),
                )
            })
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
                    .when(count == 1, |row| {
                        row.child(
                            ui::icon(Icon::Warning)
                                .size(px(13.))
                                .text_color(rgb(ui::colors().danger)),
                        )
                    })
                    .when(width >= 144. || count > 1, |row| {
                        row.child(
                            div()
                                .min_w_0()
                                .truncate()
                                .child(text.lines().next().unwrap_or_default().to_owned()),
                        )
                    })
                    .when(displayed.session().is_some(), |row| {
                        row.cursor_pointer()
                            .on_click(cx.listener(move |ws, _, window, cx| {
                                if ws
                                    .current_notice(window, ws.host(window).immersive)
                                    .is_some_and(|(notice, _)| notice.id == id)
                                {
                                    ws.reveal_notice(id, window, cx);
                                }
                            }))
                    }),
            )
            .child(ui::copy_error_button(text))
            .child(Self::dismiss_status_button(
                "dismiss-workspace-error",
                cx,
                move |ws, window| ws.dismiss_notice(window, id),
            ))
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
        let mut tooltip = format!("{name} · {state}\n{target}\n{detail}");
        let note = self.connection_note(focused, cx);
        let state = if let Some(note) = &note {
            tooltip.push('\n');
            tooltip.push_str(&note.detail());
            note.label()
        } else {
            state
        };
        let label = if let Some(profile) = profile {
            let protocol = ConnectionKind::of(&profile.connection).label();
            format!("{protocol} · {state}")
        } else {
            state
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
            .when(note.is_some_and(|note| note.can_review), |status| {
                status.child(
                    ui::icon_button(
                        ("review-connection-settings", focused),
                        Icon::Settings,
                        i18n_key::CONNECTIONS_REVIEW_SETTINGS,
                    )
                    .size(px(22.))
                    .debug_selector(|| "review-connection-settings".into())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.review_connection(focused, window, cx)
                    })),
                )
            })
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
        let (icon, label, color) = if self.config_writer.saving() || self.pending_credentials > 0 {
            (Icon::More, i18n_key::WORKSPACE_SAVING, ui::colors().muted)
        } else if self.config_writer.failed() {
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

    fn session_status(&self, available: f32, window: &Window, cx: &mut Context<Self>) -> Div {
        let row = div()
            .flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .items_center()
            .overflow_hidden();
        if let Some((tab, detail)) = self.preview_target(window) {
            let protected = self.pane_protected(tab.focused, cx);
            row.px_2()
                .gap_2()
                .child(ui::icon(Icon::ChevronRight).text_color(rgb(ui::colors().accent)))
                .child(
                    div()
                        .debug_selector(|| "tab-switch-title".into())
                        .min_w_0()
                        .max_w(relative(0.45))
                        .flex()
                        .text_color(rgb(ui::colors().text))
                        .child(self.workspace_tab_label(tab, protected)),
                )
                .child(
                    div()
                        .debug_selector(|| "tab-switch-detail".into())
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(detail.clone()),
                )
                .when(available >= 570., |bar| {
                    bar.child(
                        div()
                            .flex_shrink_0()
                            .child(tr(i18n_key::WORKSPACE_TAB_SWITCH_HINT)),
                    )
                })
        } else {
            let metrics = self.resource_summary(window);
            let room = available - CONNECTION_MIN;
            let metrics_width = metrics.as_ref().map_or(0., |summary| {
                summary.update(cx, |view, cx| view.fit(room - 2. * ACTIVITY_MIN, cx))
            });
            let activity_width = ((room - metrics_width) * 0.5).clamp(ACTIVITY_MIN, 196.);
            row.child(self.connection_status(self.window_focus(window), available < 530., cx))
                .children(self.render_command_notice(activity_width, window, cx))
                .children(self.render_transfer_status(activity_width, window, cx))
                .children(metrics)
        }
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
            let min_width = if notice.is_some_and(|(_, count)| count > 1) {
                120.
            } else {
                92.
            };
            ((available - CONNECTION_MIN - 2. * ACTIVITY_MIN) * 0.55).clamp(min_width, 320.)
        };
        let available = available - notice_width;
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
            .child(self.session_status(available, window, cx))
            .children(notice.map(|(entry, count)| {
                self.render_workspace_error(entry, count, notice_width, window, cx)
            }))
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

    fn open_notice_list(owner: &gpui::Entity<Workspace>, cx: &mut gpui::VisualTestContext) {
        owner.update_in(cx, |ws, window, cx| {
            window.activate_window();
            for text in ["oldest", "details\nsecond line", "later", "newest"] {
                ws.notices
                    .report(NoticeSource::Workspace, text.to_owned().into());
            }
            cx.notify();
        });
        cx.run_until_parked();
        let point = cx.debug_bounds("workspace-notice-count").unwrap().center();
        cx.simulate_click(point, Default::default());
        cx.run_until_parked();
    }

    #[gpui::test]
    fn repeated_notice_keeps_the_browsed_error_open(app: &mut gpui::TestAppContext) {
        let (_dir, owner, ref mut cx) = workspace(app, Default::default());
        open_notice_list(&owner, cx);
        cx.simulate_keystrokes("down down");
        owner.update(cx, |ws, cx| {
            ws.notices.report(
                NoticeSource::Workspace,
                "details\nsecond line".to_owned().into(),
            );
            cx.notify();
        });
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("notice-item-3").is_some(),
            "duplicate closed the list"
        );
        assert!(cx.debug_bounds("notice-item-4").is_none());
        cx.simulate_keystrokes("ctrl-c");
        let copied = cx.read(|cx| cx.read_from_clipboard().and_then(|item| item.text()));
        assert_eq!(copied.as_deref(), Some("details\nsecond line"));
    }

    #[gpui::test]
    fn copying_a_notice_follows_keyboard_selection_after_a_new_error(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, ref mut cx) = workspace(app, Default::default());
        open_notice_list(&owner, cx);
        cx.simulate_keystrokes("down down");
        owner.update(cx, |ws, cx| {
            ws.notices
                .report(NoticeSource::Workspace, "another".to_owned().into());
            cx.notify();
        });
        for shortcut in ["ctrl-c", "ctrl-insert"] {
            cx.update(|_, cx| {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string("initial".into()))
            });
            cx.simulate_keystrokes(shortcut);
            cx.run_until_parked();
            let copied = cx.read(|cx| cx.read_from_clipboard().and_then(|item| item.text()));
            assert_eq!(
                copied.as_deref(),
                Some("details\nsecond line"),
                "{shortcut}"
            );
            assert!(cx.debug_bounds("notice-item-4").is_some());
        }
    }

    #[gpui::test]
    fn double_clicking_dismiss_does_not_discard_the_next_notice(app: &mut gpui::TestAppContext) {
        let (_dir, owner, ref mut cx) = workspace(app, Default::default());
        open_notice_list(&owner, cx);
        for (button, next, count) in [
            ("notice-dismiss-3", "notice-dismiss-2", 3),
            ("dismiss-workspace-error", "dismiss-workspace-error", 2),
        ] {
            let point = cx.debug_bounds(button).unwrap().center();
            cx.simulate_click(point, Default::default());
            cx.run_until_parked();
            assert!(cx.debug_bounds(next).unwrap().contains(&point));
            crate::app::second_click(cx, point);
            assert_eq!(
                owner.read_with(cx, |ws, _| ws.notices.entries.len()),
                count,
                "{button}"
            );
            cx.simulate_keystrokes("escape");
        }
    }

    #[gpui::test]
    fn notice_list_copies_and_dismisses_one_error_and_can_reveal_an_older_session(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, ref mut cx) = workspace(app, Default::default());
        cx.simulate_resize(gpui::size(px(940.), px(610.)));
        let first = owner.update_in(cx, |ws, window, cx| {
            window.activate_window();
            let first = ws.primary.focused();
            ws.open_profile(
                rustterm::config::Profile::local("other", Default::default()),
                None,
                window,
                cx,
            );
            assert_ne!(ws.primary.focused(), first);
            ws.notices.report(
                NoticeSource::Session(first),
                "session failed".to_owned().into(),
            );
            ws.notices.report(
                NoticeSource::Workspace,
                "details\nsecond line".to_owned().into(),
            );
            ws.notices
                .report(NoticeSource::Sync, "sync failed".to_owned().into());
            cx.notify();
            first
        });
        cx.run_until_parked();
        let trigger = cx
            .debug_bounds("workspace-notice-count")
            .expect("notice list trigger");
        cx.simulate_click(trigger.center(), Default::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds("workspace-popup").unwrap().bottom() <= trigger.top());
        let copy = cx.debug_bounds("notice-copy-1").unwrap();
        cx.simulate_click(copy.center(), Default::default());
        cx.run_until_parked();
        cx.update(|window, cx| {
            assert!(owner.read(cx).menu_in(window).is_some());
            assert_eq!(
                cx.read_from_clipboard()
                    .and_then(|item| item.text())
                    .as_deref(),
                Some("details\nsecond line")
            );
        });
        let dismiss = cx.debug_bounds("notice-dismiss-1").unwrap();
        cx.simulate_click(dismiss.center(), Default::default());
        cx.run_until_parked();
        cx.update(|window, cx| {
            let ws = owner.read(cx);
            assert!(ws.menu_in(window).is_some());
            let (latest, count) = ws.current_notice(window, false).unwrap();
            assert_eq!(count, 2);
            assert_eq!(latest.source, NoticeSource::Sync);
            assert_ne!(ws.primary.focused(), first);
        });
        let session = cx.debug_bounds("notice-item-1").unwrap();
        cx.simulate_click(session.center(), Default::default());
        cx.run_until_parked();
        cx.update(|window, cx| {
            let ws = owner.read(cx);
            assert!(ws.menu_in(window).is_none());
            assert_eq!(ws.primary.focused(), first);
            assert_eq!(ws.current_notice(window, false).unwrap().1, 2);
        });
    }

    #[gpui::test]
    fn notice_list_keeps_the_selected_session_when_a_newer_error_arrives(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, ref mut cx) = workspace(app, Default::default());
        let first = owner.update_in(cx, |ws, window, cx| {
            window.activate_window();
            let first = ws.primary.focused();
            ws.open_profile(
                rustterm::config::Profile::local("other", Default::default()),
                None,
                window,
                cx,
            );
            ws.notices
                .report(NoticeSource::Session(first), "old".to_owned().into());
            ws.notices.report(
                NoticeSource::Session(ws.primary.focused()),
                "later".to_owned().into(),
            );
            cx.notify();
            first
        });
        cx.run_until_parked();
        let trigger = cx.debug_bounds("workspace-notice-count").unwrap();
        cx.simulate_click(trigger.center(), Default::default());
        cx.simulate_keystrokes("down");
        owner.update_in(cx, |ws, _, cx| {
            ws.notices
                .report(NoticeSource::Sync, "newest".to_owned().into());
            cx.notify();
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        cx.update(|window, cx| {
            let ws = owner.read(cx);
            assert_eq!(ws.primary.focused(), first);
            assert!(ws.menu_in(window).is_none());
            assert_eq!(ws.current_notice(window, false).unwrap().1, 3);
        });
    }

    #[gpui::test]
    fn resolving_notices_closes_the_list_when_its_trigger_is_gone(app: &mut gpui::TestAppContext) {
        let (_dir, owner, ref mut cx) = workspace(app, Default::default());
        owner.update_in(cx, |ws, window, cx| {
            window.activate_window();
            ws.notices
                .report(NoticeSource::Save, "save failed".to_owned().into());
            ws.notices
                .report(NoticeSource::Sync, "sync failed".to_owned().into());
            cx.notify();
        });
        cx.run_until_parked();
        let trigger = cx.debug_bounds("workspace-notice-count").unwrap();
        cx.simulate_click(trigger.center(), Default::default());
        cx.run_until_parked();
        owner.update_in(cx, |ws, window, cx| {
            assert!(ws.menu_in(window).is_some());
            ws.notices.resolve(NoticeSource::Save);
            cx.notify();
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            let ws = owner.read(cx);
            assert!(ws.menu_in(window).is_none());
            assert_eq!(
                ws.current_notice(window, false).unwrap().0.source,
                NoticeSource::Sync
            );
            assert!(!ws.ui_for(window).menu.focus.contains_focused(window, cx));
        });
    }

    #[gpui::test]
    fn fullscreen_shows_only_errors_for_the_visible_desktop(app: &mut gpui::TestAppContext) {
        let (_dir, owner, ref mut cx) = workspace(app, Default::default());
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
    fn detached_notice_list_is_anchored_in_its_window_and_excludes_application_errors(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, ref mut cx) = workspace(app, Default::default());
        let pane = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
            let pane = ws.primary.focused();
            ws.move_dragged_tab(ws.primary.tabs[0].id, None, None, window, cx);
            pane
        });
        cx.run_until_parked();
        let handle = Workspace::in_test_window(&owner, cx, |ws, _, _| {
            ws.notices
                .report(NoticeSource::Session(pane), "offline".to_owned().into());
            ws.notices
                .report(NoticeSource::Save, "settings".to_owned().into());
            ws.pane_window(pane).unwrap()
        });
        let mut detached = gpui::VisualTestContext::from_window(handle, cx);
        detached.simulate_resize(gpui::size(px(480.), px(510.)));
        Workspace::in_test_window(&owner, &mut detached, |ws, window, cx| {
            window.activate_window();
            ws.notices
                .report_in(window, NoticeSource::Layout, "too small".to_owned().into());
            cx.notify();
        });
        detached.run_until_parked();
        let trigger = detached.debug_bounds("workspace-notice-count").unwrap();
        let tools = detached.debug_bounds("panel-buttons").unwrap();
        assert!(trigger.right() <= tools.left());
        detached.simulate_click(trigger.center(), Default::default());
        detached.run_until_parked();
        let popup = detached.debug_bounds("workspace-popup").unwrap();
        assert!(
            popup.left() >= px(0.) && popup.right() <= px(480.) && popup.bottom() <= trigger.top()
        );
        owner.read_with(&detached, |ws, _| {
            assert!(ws.primary.ui.menu.open.is_none());
            let captions = ws
                .notice_entries(handle.window_id())
                .map(|(_, _, text)| text)
                .collect::<Vec<_>>();
            assert_eq!(captions, ["too small", "Local · offline"]);
        });
        let close = detached.debug_bounds("notice-dismiss-1").unwrap();
        detached.simulate_click(close.center(), Default::default());
        detached.run_until_parked();
        owner.read_with(cx, |ws, _| {
            assert!(ws.detached[&handle.window_id()].ui.menu.open.is_none());
            assert_eq!(ws.notices.entries.len(), 2);
            assert_eq!(
                ws.notices.entries.front().unwrap().source,
                NoticeSource::Save
            );
        });
    }

    #[gpui::test]
    fn dismissing_a_window_error_leaves_the_other_windows_later_error_alone(
        app: &mut gpui::TestAppContext,
    ) {
        use rustterm::i18n::Message;
        let (_dir, owner, ref mut cx) = workspace(app, Default::default());
        let pane = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
            let pane = ws.primary.focused();
            ws.move_dragged_tab(ws.primary.tabs[0].id, None, None, window, cx);
            pane
        });
        cx.run_until_parked();
        let handle = Workspace::in_test_window(&owner, cx, |ws, _, cx| {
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
        let (_dir, owner, ref mut cx) = workspace(app, Default::default());
        let profile = rustterm::config::Profile::local("Retry", Default::default());
        let source = NoticeSource::Profile(profile.id);
        let pane = Workspace::in_test_window(&owner, cx, |ws, window, cx| {
            let pane = ws.primary.focused();
            ws.move_dragged_tab(ws.primary.tabs[0].id, None, None, window, cx);
            pane
        });
        cx.run_until_parked();
        let handle = Workspace::in_test_window(&owner, cx, |ws, window, _| {
            ws.notices
                .report_in(window, source, "First error".to_string().into());
            ws.pane_window(pane).unwrap()
        });
        let mut other = gpui::VisualTestContext::from_window(handle, cx);
        Workspace::in_test_window(&owner, &mut other, |ws, window, cx| {
            ws.notices
                .report_in(window, source, "Second error".to_string().into());
            ws.open_profile(profile, None, window, cx);
            assert!(ws.current_notice(window, false).is_none());
        });
        Workspace::in_test_window(&owner, cx, |ws, window, _| {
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
        let (_dir, ws, ref mut cx) = workspace(app, Default::default());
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
    fn dismissing_a_command_result_keeps_typing_in_the_connection_filter(
        app: &mut gpui::TestAppContext,
    ) {
        check_notice_focus(app, "dismiss-command-notice");
    }

    #[gpui::test]
    fn dismissing_an_error_keeps_typing_in_the_connection_filter(app: &mut gpui::TestAppContext) {
        check_notice_focus(app, "dismiss-workspace-error");
    }

    fn check_notice_focus(app: &mut gpui::TestAppContext, selector: &'static str) {
        use crate::app::pane::{CommandCompletion, PaneEvent};
        use rustterm::config::{AppConfig, LocalConfig, Profile, Uuid};
        let mut config = AppConfig::default();
        config.settings.sidebar_visible = true;
        let (_dir, owner, ref mut cx) = workspace(app, config);
        cx.simulate_resize(gpui::size(px(1480.), px(780.)));
        let first = owner.update_in(cx, |ws, window, cx| {
            window.activate_window();
            let pane = ws.primary.focused();
            let local = LocalConfig {
                shell: "/bin/true".into(),
                ..Default::default()
            };
            ws.open_profile(Profile::local("second", local), None, window, cx);
            let first = CommandCompletion {
                pane,
                run: Uuid::new_v4(),
                command: 1,
                seconds: 42,
                exit_status: Some(0),
            };
            ws.pane_event(&PaneEvent::CommandFinished(first), window, cx);
            ws.notices.report(
                NoticeSource::Sync,
                rustterm::i18n::Message::from_error("sync failed"),
            );
            ws.session_filter.read(cx).focus_handle().focus(window, cx);
            cx.notify();
            first
        });
        cx.run_until_parked();
        cx.simulate_input("bu");
        let point = cx.debug_bounds(selector).unwrap().center();
        cx.simulate_mouse_down(point, gpui::MouseButton::Left, Default::default());
        owner.update_in(cx, |ws, window, cx| {
            ws.pane_event(
                &PaneEvent::CommandFinished(CommandCompletion {
                    command: 2,
                    ..first
                }),
                window,
                cx,
            );
            ws.notices
                .report(NoticeSource::Sync, "sync failed again".to_string().into());
            cx.notify();
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds(selector).unwrap().contains(&point));
        cx.simulate_mouse_up(point, gpui::MouseButton::Left, Default::default());
        cx.run_until_parked();
        assert!(
            cx.debug_bounds(selector).is_some(),
            "dismissed a new notice"
        );
        cx.simulate_click(point, Default::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds(selector).is_none());
        cx.simulate_input("ild");
        owner.read_with(cx, |ws, cx| {
            assert_eq!(ws.session_filter.read(cx).value(), "build");
        });
    }

    #[gpui::test]
    fn clicking_a_session_error_exposes_the_terminal_behind_a_narrow_tool_overlay(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, ref mut cx) = workspace(app, Default::default());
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
        let (_dir, ws, ref mut cx) = workspace(app, Default::default());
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
        let (_dir, ws, ref mut cx) = workspace(app, Default::default());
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
                    if saving {
                        ws.config_writer.begin(&ws.config).unwrap();
                    } else {
                        ws.config_writer.finish();
                    }
                    cx.notify();
                });
                cx.run_until_parked();
                assert_eq!(positions(cx), initial);
            }
        }
    }
}

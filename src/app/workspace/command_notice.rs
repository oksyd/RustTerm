use super::Workspace;
use crate::app::{
    pane::{CommandCompletion, Pane},
    ui::{self, Icon},
};
use gpui::{AnyElement, Context, IntoElement, Window, div, prelude::*, px, rgb};
use rustterm::i18n::{messages as key, tr};

fn result_icon(exit_status: Option<i32>) -> (Icon, u32) {
    match exit_status {
        Some(0) => (Icon::Check, ui::colors().success),
        Some(_) => (Icon::Warning, ui::colors().warning),
        None => (Icon::Terminal, ui::colors().accent),
    }
}

impl Workspace {
    pub(super) fn acknowledge_command(&mut self, pane: usize) -> bool {
        let count = self.command_notices.len();
        self.command_notices.retain(|item| item.pane != pane);
        count != self.command_notices.len()
    }

    pub(super) fn tab_activity_color(&self, panes: &[usize], cx: &gpui::App) -> Option<u32> {
        if let Some(notice) = self
            .command_notices
            .iter()
            .rev()
            .find(|item| panes.contains(&item.pane))
        {
            return Some(result_icon(notice.exit_status).1);
        }
        panes
            .iter()
            .any(|id| {
                self.awaiting_verification(*id, cx)
                    || self.panes.get(id).is_some_and(|pane| pane.has_unread(cx))
            })
            .then(|| ui::colors().accent)
    }

    fn view_command(
        &mut self,
        notice: CommandCompletion,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.lock_screen.locked
            || self.window_state.prompts.is_busy()
            || self.modal_in(window).is_some()
            || !self.command_notices.contains(&notice)
        {
            return;
        }
        self.in_pane_window(notice.pane, window, cx, move |ws, window, cx| {
            if !ws.command_notices.contains(&notice) {
                return;
            }
            ws.acknowledge_command(notice.pane);
            if ws.window_dock(window).overlay {
                ws.close_utility_panel(window, cx);
            }
            ws.focus_pane(notice.pane, window, cx);
            if let Some(Pane::Terminal(view)) = ws.panes.get(&notice.pane) {
                view.update(cx, |view, cx| {
                    view.reveal_completed_command(notice.run, notice.command, window, cx);
                });
            }
            cx.notify();
        });
    }

    pub(super) fn render_command_notice(
        &self,
        width: f32,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let notice = *self.command_notices.last()?;
        let name = self.pane_display_name(notice.pane)?;
        let label = rustterm::trf!(
            key::TERMINAL_COMMAND_FINISHED_NAME_SECONDS_S_EXIT_STATUS,
            name = name,
            seconds = notice.seconds,
            status = notice
                .exit_status
                .map_or_else(|| "—".into(), |code| code.to_string())
        );
        let tooltip = format!("{label}\n{}", tr(key::TERMINAL_VIEW_COMMAND_OUTPUT));
        let (glyph, color) = result_icon(notice.exit_status);
        Some(
            div()
                .h_full()
                .flex()
                .flex_shrink_0()
                .items_center()
                .max_w(px(width))
                .child(
                    div()
                        .id("view-completed-command")
                        .debug_selector(|| "view-completed-command".into())
                        .tab_index(0)
                        .min_w(px(28.))
                        .h_full()
                        .px(px(6.))
                        .flex()
                        .gap_1()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .text_color(rgb(color))
                        .hover(|s| s.bg(rgb(ui::colors().hover)))
                        .focus(|s| s.bg(rgb(ui::colors().selected)))
                        .tooltip(move |_, cx| cx.new(|_| ui::Tooltip(tooltip.clone())).into())
                        .child(ui::icon(glyph).text_color(rgb(color)))
                        .when(width >= 104., |button| {
                            button.child(self.session_label(notice.pane, &name))
                        })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.view_command(notice, window, cx)
                        })),
                )
                .child(
                    ui::icon_button(
                        "dismiss-command-notice",
                        Icon::Close,
                        key::TERMINAL_DISMISS_NOTIFICATION,
                    )
                    .size(px(24.))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.command_notices.retain(|item| *item != notice);
                        this.restore_focus(window, cx);
                        cx.notify();
                    })),
                )
                .into_any_element(),
        )
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::super::test_support::workspace;
    use super::*;
    use crate::app::pane::PaneEvent;
    use rustterm::config::{LocalConfig, Profile};

    #[gpui::test]
    fn command_notice_stays_in_statusbar_and_opens_its_own_session(app: &mut gpui::TestAppContext) {
        let (_dir, owner, cx) = workspace(app, Default::default());
        cx.simulate_resize(gpui::size(px(840.), px(550.)));
        let id = owner.update_in(cx, |ws, window, cx| {
            let id = ws.focused;
            ws.open_profile(
                Profile::local(
                    "second",
                    LocalConfig {
                        shell: "/bin/true".into(),
                        ..Default::default()
                    },
                ),
                None,
                window,
                cx,
            );
            id
        });
        cx.run_until_parked();
        owner.update_in(cx, |ws, window, cx| {
            assert_ne!(ws.focused, id);
            let profile = Profile::ssh(
                "development workspace with a very long connection name",
                Default::default(),
            );
            ws.session_names.assign(usize::MAX, &profile, None);
            ws.session_names.assign(id, &profile, None);
            ws.pane_profiles.bind(id, profile, &ws.config.profiles);
            ws.pane_event(
                &PaneEvent::CommandFinished(CommandCompletion {
                    pane: id,
                    run: rustterm::config::Uuid::new_v4(),
                    command: 1,
                    seconds: 42,
                    exit_status: Some(0),
                }),
                window,
                cx,
            );
        });
        cx.run_until_parked();
        let button = cx.debug_bounds("view-completed-command").unwrap();
        let panel = cx.debug_bounds("panel-buttons").unwrap();
        assert!(
            button.top() >= panel.top() && button.bottom() <= panel.bottom(),
            "{button:?} {panel:?}"
        );
        assert!(button.right() <= panel.left());
        let suffix = cx
            .debug_bounds("session-number")
            .expect("separate :2 suffix");
        assert!(
            button.contains(&suffix.center()) && suffix.right() <= button.right(),
            "{suffix:?} {button:?}"
        );
        cx.simulate_resize(gpui::size(px(580.), px(500.)));
        cx.run_until_parked();
        let button = cx.debug_bounds("view-completed-command").unwrap();
        let before = cx.debug_bounds("focused-pane-status").unwrap();
        assert!(button.size.width >= px(28.));
        assert!(button.right() <= cx.debug_bounds("panel-buttons").unwrap().left());
        cx.simulate_click(button.center(), Default::default());
        cx.run_until_parked();
        assert_eq!(owner.read_with(cx, |ws, _| ws.focused), id);
        assert!(owner.read_with(cx, |ws, _| ws.command_notices.is_empty()));
        assert!(
            cx.debug_bounds("focused-pane-status").unwrap().right()
                >= before.right() + button.size.width
        );
    }
}

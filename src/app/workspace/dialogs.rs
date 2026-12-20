use super::{LeaveAction, Modal, Workspace};
use crate::app::forms::{ProbeScope, ProfileKind};
use crate::app::ui;
use crate::app::window_frame::WindowFrame;
use gpui::prelude::*;
use gpui::{
    AnyElement, Context, CursorStyle, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    Pixels, Point, Window, div, point, px, relative, rgb, rgba,
};
use rustterm::config::ShortcutAction;
use rustterm::i18n::messages as i18n_key;
use rustterm::i18n::tr;

mod auth;
#[cfg(all(test, target_os = "linux"))]
mod tests;

const PREFERENCES_WIDTH: f32 = 900.;
const PREFERENCES_HEIGHT: f32 = 640.;
const MAX_WIDTH: f32 = 0.95;
const MAX_HEIGHT: f32 = 0.92;

#[derive(Default)]
pub(super) struct SettingsPosition {
    // Offsets are relative to the centered layout, including after a resize.
    offset: Point<Pixels>,
    pub(super) grab: Option<Point<Pixels>>,
}

impl SettingsPosition {
    fn constrained(offset: Point<Pixels>, window: &Window) -> Point<Pixels> {
        let area = WindowFrame::new(window).content_size(window.viewport_size());
        let x = (area.width - px(PREFERENCES_WIDTH).min(area.width * MAX_WIDTH)) * 0.5;
        let y = (area.height - px(PREFERENCES_HEIGHT).min(area.height * MAX_HEIGHT)) * 0.5;
        point(offset.x.clamp(-x, x), offset.y.clamp(-y, y))
    }
}

impl Workspace {
    fn move_settings(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(grab) = self.settings_position.grab else {
            return;
        };
        cx.stop_propagation();
        if event.dragging() {
            let offset = SettingsPosition::constrained(event.position - grab, window);
            if self.settings_position.offset == offset {
                return;
            }
            self.settings_position.offset = offset;
        } else {
            self.settings_position.grab = None;
        }
        cx.notify();
    }

    fn end_settings_drag(
        &mut self,
        event: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(grab) = self.settings_position.grab.take() else {
            return;
        };
        self.settings_position.offset =
            SettingsPosition::constrained(event.position - grab, window);
        cx.stop_propagation();
        cx.notify();
    }

    pub(super) fn render_modal(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let modal = self.modal_in(window)?;
        let connection_title;
        let (title, body, save_label) = match modal {
            Modal::SessionAlias{pane,input}=>{
                let original=self.pane_profiles.get(pane).map(|p|self.session_names.original(*pane,&p.name)).unwrap_or_default();
                (tr(i18n_key::WORKSPACE_SESSION_ALIAS),
                div().flex().flex_col().gap_2().child(div().min_w_0().truncate().child(original))
                    .child(input.clone())
                    .child(div().text_xs().text_color(rgb(ui::colors().muted)).child(tr(i18n_key::WORKSPACE_ALIAS_HINT))).into_any_element(),
                    Some(tr(i18n_key::COMMON_OK)))
            }
            Modal::Help => (
                tr(i18n_key::WORKSPACE_ABOUT_RUSTTERM),
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(gpui::img(ui::APP_ICON).size(px(48.)).flex_shrink_0())
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap_2()
                                    .child(rustterm::trf!(
                                        i18n_key::WORKSPACE_RUSTTERM_VERSION_LINUX_DESKTOP_TERMINAL,
                                        version = env!("CARGO_PKG_VERSION")
                                    ))
                                    .child(div().text_color(rgb(ui::colors().muted)).child(tr(
                                        i18n_key::WORKSPACE_LOCAL_PTY_SSH_SFTP_SZ_RZ_TABS_AND_SPLIT_PANES,
                                    ))),
                            ),
                    )
                    .children(
                        [
                            (tr(i18n_key::WORKSPACE_NEW_LOCAL_TERMINAL), "Ctrl+Shift+T"),
                            (tr(i18n_key::WORKSPACE_COMMAND_PALETTE), self.config.settings.shortcuts.label(ShortcutAction::Palette)),
                            (tr(i18n_key::WORKSPACE_QUICK_OPEN_CONNECTION), self.config.settings.shortcuts.label(ShortcutAction::QuickOpen)),
                            (tr(i18n_key::COMMON_SETTINGS_DIALOG), "Ctrl+,"),
                            (tr(i18n_key::SETTINGS_LOCK_RUSTTERM), "Ctrl+Shift+L"),
                            (tr(i18n_key::WORKSPACE_CLOSE_CURRENT_PANE), "Ctrl+Shift+W"),
                            (tr(i18n_key::TERMINAL_RECONNECT_ENDED_SESSION), "Ctrl+Shift+R"),
                            (tr(i18n_key::WORKSPACE_COPY_PASTE), "Ctrl+Shift+C / V"),
                            (tr(i18n_key::TERMINAL_SELECT_ENCLOSED), tr(i18n_key::TERMINAL_SELECT_ENCLOSED_SHORTCUT)),
                            (tr(i18n_key::WORKSPACE_SEARCH_OUTPUT), self.config.settings.shortcuts.label(ShortcutAction::Search)),
                            (tr(i18n_key::WORKSPACE_SFTP_FILE_MANAGER), "Ctrl+Shift+S"),
                            (tr(i18n_key::WORKSPACE_SPLIT_HORIZONTALLY_VERTICALLY), "Ctrl+Shift+D / E"),
                            (tr(i18n_key::WORKSPACE_NEXT_PANE), "Ctrl+Shift+J"),
                            (tr(i18n_key::WORKSPACE_ZOOM_RESTORE_PANE), "Ctrl+Shift+Enter"),
                            (tr(i18n_key::WORKSPACE_SHOW_CONNECTION_SIDEBAR), self.config.settings.shortcuts.label(ShortcutAction::Sidebar)),
                            (tr(i18n_key::WORKSPACE_PANE_ACTIONS), "Shift+F10"),
                            (tr(i18n_key::WORKSPACE_NEXT_TAB), "Ctrl+Tab"),
                            (
                                tr(i18n_key::WORKSPACE_INCREASE_DECREASE_RESET_FONT_SIZE),
                                "Ctrl++ / − / 0",
                            ),
                        ]
                        .into_iter()
                        .map(|(label, key)| {
                            div()
                                .flex()
                                .justify_between()
                                .child(label)
                                .child(div().text_color(rgb(ui::colors().muted)).child(key.to_owned()))
                        }),
                    )
                    .child(
                        div()
                            .pt_3()
                            .border_t_1()
                            .border_color(rgb(ui::colors().border))
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(tr(i18n_key::TERMINAL_SHELL_SHORTCUTS))
                            .children([
                                (i18n_key::TERMINAL_SHELL_SEARCH_HISTORY, "Ctrl+R"),
                                (i18n_key::TERMINAL_SHELL_KILL_TO_START, "Ctrl+U"),
                                (i18n_key::TERMINAL_SHELL_KILL_TO_END, "Ctrl+K"),
                                (i18n_key::TERMINAL_SHELL_YANK, "Ctrl+Y"),
                                (i18n_key::TERMINAL_SHELL_LINE_START_END, "Ctrl+A / E"),
                            ].into_iter().map(|(label, key)| {
                                div().flex().justify_between().gap_3()
                                    .child(tr(label))
                                    .child(div().flex_shrink_0().text_color(rgb(ui::colors().muted)).child(key))
                            }))
                            .child(div().text_color(rgb(ui::colors().muted)).child(tr(i18n_key::TERMINAL_SHELL_SHORTCUTS_NOTE)))
                            .child(div().text_color(rgb(ui::colors().muted)).child(tr(i18n_key::TERMINAL_SHELL_STATUS_SUPPORT))),
                    )
                    .into_any_element(),
                None,
            ),
            Modal::Profile { form, .. } => (
                if form.read(cx).original.is_some() {
                    tr(i18n_key::WORKSPACE_EDIT_SESSION)
                } else {
                    match form.read(cx).kind {
                        ProfileKind::Ssh => tr(i18n_key::WORKSPACE_ADD_SSH_PROFILE),
                        ProfileKind::Telnet => tr(i18n_key::CONNECTIONS_ADD_TELNET_CONNECTION),
                        ProfileKind::Local => tr(i18n_key::WORKSPACE_ADD_LOCAL_PROFILE),
                        ProfileKind::Redis => tr(i18n_key::REDIS_ADD_REDIS_CONNECTION),
                        ProfileKind::Pve => tr(i18n_key::PVE_ADD_CONNECTION),
                        ProfileKind::Elasticsearch => tr(i18n_key::ES_ADD_CONNECTION),
                        ProfileKind::Mysql => tr(i18n_key::DATABASE_ADD_MYSQL_CONNECTION),
                        ProfileKind::ClickHouse => tr(i18n_key::DATABASE_ADD_CLICKHOUSE_CONNECTION),
                        ProfileKind::Postgres => tr(i18n_key::DATABASE_ADD_POSTGRESQL_CONNECTION),
                        ProfileKind::Sqlite => tr(i18n_key::DATABASE_ADD_SQLITE_DATABASE),
                        ProfileKind::Rdp => tr(i18n_key::RDP_ADD_RDP_CONNECTION),
                    }
                },
                form.clone().into_any_element(),
                Some(tr(if self.retry_on_save(cx).is_some() {
                    i18n_key::WORKSPACE_SAVE_AND_RETRY
                } else {
                    i18n_key::COMMON_SAVE
                })),
            ),
            Modal::Settings(form) => (
                tr(i18n_key::COMMON_SETTINGS),
                form.clone().into_any_element(),
                if self.save_failed {
                    Some(tr(i18n_key::WORKSPACE_RETRY_SAVING))
                } else {
                    let settings = form.read(cx);
                    settings.is_dirty(cx).then(|| tr(if settings.continue_sync_after_save(cx) {
                        i18n_key::SYNC_SAVE_AND_CONTINUE
                    } else {
                        i18n_key::COMMON_SAVE
                    }))
                },
            ),
            Modal::Group { fields, parent, .. } => {
                let path = rustterm::config::Group::tree(&self.config.groups).into_iter()
                    .find(|node| Some(node.group.id) == *parent).map(|node| node.path)
                    .unwrap_or_else(|| tr(i18n_key::WORKSPACE_GROUP_ROOT).to_owned());
                (tr(i18n_key::WORKSPACE_GROUP), div().flex().flex_col().gap_3()
                    .child(div().text_color(rgb(ui::colors().muted)).child(format!("{}: {path}", tr(i18n_key::WORKSPACE_GROUP_PARENT))))
                    .child(fields.rows()).into_any_element(), Some(tr(i18n_key::COMMON_SAVE)))
            },
            Modal::Auth { profile, reconnect, auto_connect, .. } => {
                let name = reconnect.map(|target| self.session_names.name(target.pane(), &profile.name));
                connection_title = rustterm::trf!(i18n_key::WORKSPACE_AUTH_CONNECT_TO, name = name.as_deref().unwrap_or(&profile.name));
                let body = if *auto_connect {
                    div().text_color(rgb(ui::colors().muted)).child(tr(i18n_key::WORKSPACE_AUTH_READING_CREDENTIALS)).into_any_element()
                } else {
                    self.credential_fields(modal, window, cx)
                };
                (connection_title.as_str(), body, (!auto_connect).then(|| tr(i18n_key::COMMON_CONNECT)))
            }
            Modal::Loading => (
                tr(i18n_key::WORKSPACE_LOADING_HOST_TRUST),
                div().child(tr(i18n_key::COMMON_LOADING)).into_any_element(),
                None,
            ),
            Modal::Trust(hosts) => {
                let mut content=div().flex().flex_col().gap_3().child(tr(i18n_key::WORKSPACE_A_CHANGED_HOST_KEY_BLOCKS_AUTHENTICATION_VERIFY_THE_SERVER_CHANGE));
                for (index, record) in hosts.entries().iter().enumerate() {
                    let host = record.host.clone();
                    let port = record.port;
                    let keys = record
                        .keys
                        .iter()
                        .map(|key| {
                            format!(
                                "{} {}",
                                key.algorithm,
                                key.fingerprint()
                                    .unwrap_or_else(|_| tr(i18n_key::WORKSPACE_INVALID_PUBLIC_KEY).into())
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    let expected_keys = record.keys.clone();
                    content = content.child(
                        div()
                            .p_2()
                            .bg(rgb(ui::colors().raised))
                            .child(format!("{}:{}\n{}", record.host, port, keys))
                            .child(
                                div()
                                    .id(("forget-host", index))
                                    .cursor_pointer()
                                    .text_color(rgb(ui::colors().danger))
                                    .child(tr(i18n_key::WORKSPACE_DELETE_THIS_TRUST_RECORD))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.forget_host(
                                            host.clone(),
                                            port,
                                            expected_keys.clone(),
                                            window,
                                            cx,
                                        );
                                    })),
                            ),
                    );
                }
                (tr(i18n_key::WORKSPACE_SSH_HOST_TRUST), content.into_any_element(), None)
            }
        };
        let settings = matches!(modal, Modal::Settings(_));
        let settings_offset =
            settings.then(|| SettingsPosition::constrained(self.settings_position.offset, window));
        let profile = matches!(modal, Modal::Profile { .. });
        let preferences = settings || profile;
        let settings_dirty = settings && save_label.is_some() && !self.save_failed;
        let sync_pending =
            matches!(modal, Modal::Settings(form) if form.read(cx).has_sync_edits(cx));
        let profile_status = if let Modal::Profile { form, .. } = modal {
            let form = form.read(cx);
            (form.original.is_some() && form.is_dirty(cx)).then(|| {
                form.has_desktop_edits(cx)
                    && self
                        .open_sessions()
                        .any(|(_, _, profile, pane)| profile.id == form.id() && pane.is_running(cx))
            })
        } else {
            None
        };
        let save_enabled = self.modal_submit_enabled(window, cx);
        let body = if preferences {
            div()
                .size_full()
                .min_w_0()
                .min_h_0()
                .flex_1()
                .overflow_hidden()
                .child(body)
                .into_any_element()
        } else {
            div()
                .id("modal-body")
                .w_full()
                .when(matches!(modal, Modal::Auth { .. }), |body| {
                    // Put the scrollbar track in the dialog's right inset so the
                    // fields keep their alignment when the form overflows.
                    body.w_auto()
                        .mr(px(-ui::SCROLLBAR_WIDTH))
                        .debug_selector(|| "connection-auth-body".into())
                })
                .min_w_0()
                .track_scroll(&self.ui_for(window).dialog.scroll)
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .map(ui::preserve_scroll_axes)
                .child(body)
                .map(|content| {
                    ui::scrollable(content, Some(self.ui_for(window).dialog.scroll.clone()))
                })
                .into_any_element()
        };
        let auth = matches!(modal, Modal::Auth { .. });
        let header = if let Modal::Auth { profile, .. } = modal {
            ui::auth_heading(
                title.to_owned(),
                super::auth_fields::identity(&profile.connection),
            )
        } else {
            div()
                .flex_shrink_0()
                .when(preferences, |header| {
                    header
                        .flex_shrink_0()
                        .px_4()
                        .py_3()
                        .border_b_1()
                        .border_color(rgb(ui::colors().border))
                })
                .text_size(px(ui::metrics::HEADING))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .flex()
                .items_center()
                .gap_2()
                .when_some(settings_offset, |header, offset| {
                    header
                        .debug_selector(|| "settings-title".into())
                        .cursor(CursorStyle::OpenHand)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                                this.settings_position.grab = Some(event.position - offset);
                                window.prevent_default();
                                cx.stop_propagation();
                                cx.notify();
                            }),
                        )
                        .on_mouse_up(MouseButton::Left, cx.listener(Self::end_settings_drag))
                        .on_mouse_up_out(MouseButton::Left, cx.listener(Self::end_settings_drag))
                })
                .when(profile, |header| {
                    if let Modal::Profile { form, .. } = modal {
                        header.child(ui::icon(form.read(cx).kind.icon()).size(px(18.)))
                    } else {
                        header
                    }
                })
                .child(if profile {
                    title.trim_end_matches(['.', '…']).to_owned()
                } else {
                    title.to_owned()
                })
        };
        let mut card = ui::dialog_surface(ui::RenderPolicy::for_window(window, cx))
            .when_some(settings_offset, |card, offset| {
                card.debug_selector(|| "settings-dialog".into())
                    .relative()
                    .left(offset.x)
                    .top(offset.y)
            })
            .when(auth, |card| {
                card.debug_selector(|| "connection-auth-dialog".into())
            })
            .w(px(if matches!(modal, Modal::SessionAlias { .. }) {
                400.
            } else if auth {
                ui::metrics::AUTH_DIALOG_WIDTH
            } else if preferences {
                PREFERENCES_WIDTH
            } else {
                700.
            }))
            .when(preferences, |card| {
                card.h(px(PREFERENCES_HEIGHT)).overflow_hidden()
            })
            .max_w(relative(MAX_WIDTH))
            .max_h(relative(MAX_HEIGHT))
            .flex()
            .flex_col()
            .when(!preferences, |card| card.p_4().gap_4())
            .child(header)
            .child(body);
        if let Some(error) = self
            .ui_for(window)
            .dialog
            .error
            .as_ref()
            .or(self.last_save_error.as_ref().filter(|_| settings))
        {
            card = card.child(
                ui::feedback(ui::copyable_error(error.render()), true)
                    .id("modal-error")
                    .debug_selector(|| "modal-error".into())
                    .max_h(px(96.))
                    .when(preferences, |error| error.mx_4().mb_2())
                    .overflow_y_scroll()
                    .map(ui::preserve_scroll_axes)
                    .map(|content| ui::scrollable(content, None)),
            );
        }
        let test = match modal {
            Modal::Profile { form, .. } => form.read(cx).test.as_ref(),
            _ => None,
        };
        let running = test.filter(|test| test.is_running()).map(|t| t.scope);
        if let Some(test) = test {
            let note = test.note(cx);
            let text = match &note {
                Some(stage) if stage.failed => format!("{}\n{}", stage.detail(), test.message()),
                Some(stage) => stage.detail(),
                None => test.message(),
            };
            let message = if test.failed() {
                ui::copyable_error(text).into_any_element()
            } else {
                text.into_any_element()
            };
            let message = div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().min_w_0().flex_1().child(message))
                .when_some(note.filter(|note| note.can_review), |row, note| {
                    let id = test.id;
                    row.child(
                        ui::text_button(
                            "review-probe-settings",
                            i18n_key::CONNECTIONS_REVIEW_SETTINGS,
                            ui::ButtonStyle::Neutral,
                        )
                        .debug_selector(|| "review-probe-settings".into())
                        .tab_index(0)
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                if let Some(Modal::Profile { form, .. }) =
                                    &this.primary.ui.dialog.modal
                                    && form
                                        .read(cx)
                                        .test
                                        .as_ref()
                                        .is_some_and(|test| test.id == id && test.failed())
                                {
                                    form.update(cx, |form, cx| {
                                        form.review_step(note.current, window, cx)
                                    });
                                }
                            },
                        )),
                    )
                });
            card = card.child(
                ui::feedback(message, false)
                    .id("profile-test-result")
                    .mx_4()
                    .mb_2()
                    .max_h(px(96.))
                    .text_color(rgb(test.color()))
                    .overflow_y_scroll()
                    .map(ui::preserve_scroll_axes)
                    .map(|content| ui::scrollable(content, None)),
            );
        }
        card = card.child(
            div()
                .flex_shrink_0()
                .flex()
                .justify_end()
                .gap_3()
                .when(preferences, |footer| {
                    footer
                        .items_center()
                        .flex_shrink_0()
                        .px_4()
                        .py_3()
                        .border_t_1()
                        .border_color(rgb(ui::colors().border))
                        .when(settings, |footer| footer.child(
                            div().flex_1().text_size(px(11.))
                                .text_color(rgb(ui::colors().muted))
                                .when(settings_dirty, |status| status.child(tr(i18n_key::CONNECTIONS_UNSAVED_CHANGES)))
                                .when(sync_pending && !settings_dirty, |status| status.child(tr(i18n_key::SYNC_PENDING))),
                        ))
                })
                .when(matches!(modal, Modal::Profile { form, .. } if form.read(cx).kind != ProfileKind::Local), |footer| {
                    footer
                        .child(ui::text_button_with_reason("test-profile", if running == Some(ProbeScope::Destination) {
                            tr(i18n_key::CONNECTIONS_CANCEL_TEST)
                        } else if matches!(modal, Modal::Profile { form, .. } if form.read(cx).kind == ProfileKind::Sqlite) {
                            tr(i18n_key::DATABASE_CHECK_DATABASE_ACCESS)
                        } else {
                            tr(i18n_key::CONNECTIONS_TEST_CONNECTION)
                        }, ui::ButtonStyle::Neutral, (running == Some(ProbeScope::Gateway)).then_some(i18n_key::CONNECTIONS_WAIT_FOR_TEST))
                        .on_click(cx.listener(|this, _, window, cx| this.test_profile(ProbeScope::Destination, window, cx))))
                })
                .when(profile, |footer| footer.child(
                    div().flex_1().min_w_0().text_size(px(11.)).text_color(rgb(ui::colors().muted)).id("profile-status").truncate()
                        .when_some(profile_status, |status, next_connection| {
                            if next_connection {
                                status
                                    .debug_selector(|| "profile-next-connection".into())
                                    .child(tr(i18n_key::RDP_APPLIES_ON_NEXT_CONNECTION))
                                    .tooltip(ui::hint(tr(i18n_key::RDP_SAVED_CHANGES_APPLY_TO_THE_NEXT_CONNECTION_THE_CURRENT_SESSION)))
                            } else {
                                status.debug_selector(|| "profile-unsaved".into())
                                    .child(tr(i18n_key::CONNECTIONS_UNSAVED_CHANGES))
                            }
                        })
                ))
                .child(
                    ui::text_button_with_reason(
                        "cancel-modal",
                        if auth || save_label.is_some() {
                            tr(i18n_key::COMMON_CANCEL)
                        } else {
                            tr(i18n_key::COMMON_CLOSE)
                        },
                        ui::ButtonStyle::Neutral,
                        (settings && self.modal_saving).then_some(i18n_key::WORKSPACE_SAVING),
                    )
                    .when(settings, |button| button.debug_selector(|| "settings-cancel".into()))
                    .track_focus(&self.ui_for(window).dialog.cancel.clone().tab_stop(!settings || !self.modal_saving))
                    .focus(|style| style.bg(rgb(ui::colors().selected)).border_color(rgb(ui::colors().accent)))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.request_leave_modal(LeaveAction::CloseModal, window, cx);
                        cx.notify();
                    })),
                )
                .when_some(save_label, |d, label| {
                    d.child(
                        ui::text_button_with_reason("save-modal", label, ui::ButtonStyle::Primary, (!save_enabled).then_some(
                            if self.modal_saving {i18n_key::WORKSPACE_SAVING}
                            else if auth {i18n_key::WORKSPACE_AUTH_READING_CREDENTIALS}
                            else {i18n_key::SETTINGS_NO_CHANGES}
                        ))
                            .when(auth, |button| button.debug_selector(|| "connection-auth-submit".into()))
                            .track_focus(&self.ui_for(window).dialog.save.clone().tab_stop(save_enabled))
                            .on_click(cx.listener(|this, _, window, cx| {
                                if matches!(this.ui_for(window).dialog.modal, Some(Modal::Auth { .. })) {
                                    this.authenticate(window, cx);
                                } else {
                                    this.save_modal(window, cx);
                                }
                            })),
                    )
                }),
        );
        Some(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(rgba(0x000000aa))
                .map(|backdrop| WindowFrame::new(window).rounded(backdrop))
                .occlude()
                .track_focus(&self.ui_for(window).dialog.focus)
                .tab_group()
                .tab_index(0)
                .tab_stop(false)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|_, _, _, cx| cx.stop_propagation()),
                )
                .child(card)
                .when(
                    settings && self.settings_position.grab.is_some(),
                    |backdrop| {
                        backdrop.child(
                            div()
                                .absolute()
                                .inset_0()
                                .occlude()
                                .cursor(CursorStyle::ClosedHand)
                                .on_mouse_move(cx.listener(Self::move_settings)),
                        )
                    },
                )
                .into_any_element(),
        )
    }
}

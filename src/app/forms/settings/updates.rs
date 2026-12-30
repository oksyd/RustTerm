use super::*;
use crate::app::{file_transfer::format_bytes, updates::Status};
use gpui::{Animation, AnimationExt as _, Transformation, percentage};
use rustterm::update;
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Check,
    Install,
    Manual,
    Cancel,
    Restart,
}

impl Action {
    fn current(updates: &Updates) -> Option<Self> {
        match updates.status {
            Status::Idle | Status::Current => Some(Self::Check),
            Status::Checking | Status::Installing => None,
            Status::Available if updates.installation.is_none() => Some(Self::Manual),
            Status::Available => Some(Self::Install),
            Status::Preparing | Status::Downloading { .. } | Status::Verifying => {
                updates.can_cancel().then_some(Self::Cancel)
            }
            Status::Ready | Status::Installed => Some(Self::Restart),
        }
    }
}

impl SettingsForm {
    pub(super) fn updates_page(&self, rendering: ui::RenderPolicy, cx: &Context<Self>) -> Div {
        column()
            .child(self.update_summary(rendering, cx))
            .child(section_heading(i18n_key::UPDATES_PREFERENCES))
            .child(self.toggle(
                "auto-check-updates",
                i18n_key::UPDATES_AUTO_CHECK,
                Some(i18n_key::UPDATES_AUTO_CHECK_HELP),
                self.values.check_updates,
                cx.listener(|this, _, _, cx| {
                    this.values.check_updates = !this.values.check_updates;
                    cx.notify();
                }),
            ))
            .when(cfg!(all(windows, target_arch = "x86_64")), |body| {
                body.child(
                    self.focus_row(
                        "portable-download",
                        ui::toggle_row_enabled(
                            "auto-download-portable-updates",
                            tr(i18n_key::UPDATES_AUTO_DOWNLOAD_PORTABLE),
                            Some(tr(i18n_key::UPDATES_AUTO_DOWNLOAD_PORTABLE_HELP)),
                            self.values.auto_download_portable_updates,
                            (!self.values.check_updates)
                                .then_some(i18n_key::UPDATES_REQUIRES_CHECKS),
                        )
                        .when(self.values.check_updates, |row| {
                            row.on_click(cx.listener(|this, _, _, cx| {
                                this.values.auto_download_portable_updates =
                                    !this.values.auto_download_portable_updates;
                                cx.notify();
                            }))
                        }),
                    ),
                )
            })
            .child(section_heading(i18n_key::UPDATES_NETWORK))
            .child(self.update_proxy_row(cx))
    }

    fn update_summary(&self, rendering: ui::RenderPolicy, cx: &Context<Self>) -> Div {
        let updates = self.updates.read(cx);
        let action = Action::current(updates);
        let restart_blocked =
            action == Some(Action::Restart) && (self.is_dirty(cx) || self.has_sync_edits(cx));
        let palette = ui::colors();
        let mut title = format!("RustTerm {}", update::CURRENT_VERSION);
        if updates.updating()
            && let Some(release) = &updates.release
        {
            title.push_str(" → ");
            title.push_str(&release.version);
        }
        let version = div()
            .flex_1()
            .min_w(px(170.))
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .text_size(px(ui::metrics::HEADING))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(title),
            )
            .child(status_line(updates, rendering));
        let summary = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(version)
            .when_some(action, |row, action| {
                row.child(Self::update_button(action, updates, !restart_blocked, cx))
            });
        let mut body = column()
            .pt_1()
            .pb_3()
            .border_b_1()
            .border_color(rgb(palette.border))
            .child(self.focus_row("update-summary", summary));
        if let Status::Downloading {
            received,
            total,
            bytes_per_second,
        } = updates.status
        {
            body = body.child(download_progress(received, total, bytes_per_second));
        }
        if action != Some(Action::Manual) {
            body = body.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .text_size(px(ui::metrics::CAPTION))
                    .text_color(rgb(palette.muted))
                    .child(self.focus_row("release-history", release_history()))
                    .when_some(
                        updates.last_checked.filter(|_| {
                            matches!(updates.status, Status::Current | Status::Available)
                        }),
                        |row, time| {
                            row.child(rustterm::trf!(
                                i18n_key::UPDATES_LAST_CHECKED,
                                time = time.format("%Y-%m-%d %H:%M").to_string()
                            ))
                        },
                    ),
            );
        }
        let help = match action {
            Some(Action::Manual) if cfg!(windows) => Some(i18n_key::UPDATES_WINDOWS_PORTABLE),
            Some(Action::Manual) => Some(i18n_key::UPDATES_UNMANAGED),
            Some(Action::Install)
                if updates
                    .installation
                    .as_ref()
                    .is_some_and(update::Installation::is_debian) =>
            {
                Some(i18n_key::UPDATES_DEBIAN_HELP)
            }
            Some(Action::Restart) if restart_blocked => Some(i18n_key::UPDATES_SAVE_BEFORE_RESTART),
            Some(Action::Restart) => Some(i18n_key::UPDATES_RESTART_HELP),
            _ => None,
        };
        body.when_some(help, |body, help| body.child(hint(help)))
    }

    fn update_button(
        action: Action,
        updates: &Updates,
        enabled: bool,
        cx: &Context<Self>,
    ) -> gpui::Stateful<Div> {
        let (id, label) = match action {
            Action::Check if matches!(updates.status, Status::Current) => {
                ("check-updates", i18n_key::UPDATES_CHECK_AGAIN)
            }
            Action::Check => ("check-updates", i18n_key::UPDATES_CHECK),
            Action::Install => ("install-update", i18n_key::UPDATES_INSTALL),
            Action::Manual => ("manual-update", i18n_key::UPDATES_MANUAL),
            Action::Cancel => ("cancel-update", i18n_key::COMMON_CANCEL),
            Action::Restart => ("restart-update", i18n_key::UPDATES_RESTART),
        };
        let label = if updates.error.is_some() {
            i18n_key::COMMON_RETRY
        } else {
            label
        };
        let style = if action == Action::Cancel {
            ui::ButtonStyle::Neutral
        } else {
            ui::ButtonStyle::Primary
        };
        ui::text_button_with_reason(
            id,
            label,
            style,
            (!enabled).then_some(i18n_key::UPDATES_SAVE_BEFORE_RESTART),
        )
        .debug_selector(move || id.into())
        .flex_shrink_0()
        .px_3()
        .when(
            matches!(action, Action::Check | Action::Install),
            |button| button.map(ui::preserve_input_focus),
        )
        .when(enabled, |button| {
            button.on_click(ui::first_click(cx, move |this, window, cx| match action {
                Action::Check | Action::Install => {
                    let Ok(proxy) = this.update_proxy(cx) else {
                        this.expand_update_proxy(window, cx);
                        return;
                    };
                    let proxy = proxy.to_owned();
                    this.updates.update(cx, |updates, cx| {
                        if action == Action::Check {
                            updates.check(proxy, cx);
                        } else {
                            updates.install(proxy, cx);
                        }
                    });
                }
                Action::Manual => cx.open_url(update::RELEASES_URL),
                Action::Cancel => this.updates.update(cx, |updates, cx| updates.cancel(cx)),
                Action::Restart => cx.emit(SettingsAction::RestartForUpdate),
            }))
        })
    }

    pub(super) fn proxy_text<'a>(&self, cx: &'a App) -> &'a str {
        self.field_text(i18n_key::UPDATES_PROXY, cx).trim()
    }

    pub(super) fn update_proxy<'a>(&self, cx: &'a App) -> Result<&'a str, Message> {
        let field = self.fields.field(i18n_key::UPDATES_PROXY).read(cx);
        if let Some(reason) = field.submission_blocker() {
            return Err(reason.into());
        }
        let proxy = self.proxy_text(cx);
        update::validate_proxy(proxy).map_err(|_| Message::new(i18n_key::UPDATES_INVALID_PROXY))?;
        Ok(proxy)
    }

    pub(super) fn expand_update_proxy(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.update_proxy_expanded = true;
        self.scroll_handle().scroll_to_bottom();
        self.fields
            .field(i18n_key::UPDATES_PROXY)
            .read(cx)
            .focus_handle()
            .focus(window, cx);
        cx.notify();
    }

    fn update_proxy_row(&self, cx: &Context<Self>) -> Div {
        let palette = ui::colors();
        let expanded = self.update_proxy_expanded;
        let input = self.fields.field(i18n_key::UPDATES_PROXY);
        let pending = input.read(cx).has_pending_input();
        let (summary, invalid) = match self.update_proxy(cx) {
            Ok("") => (tr(i18n_key::UPDATES_DIRECT), false),
            Ok(proxy) => (proxy, false),
            Err(_) if pending => ("", false),
            Err(_) => (tr(i18n_key::UPDATES_PROXY_INVALID_ADDRESS), true),
        };
        let toggle = div()
            .id("update-proxy-toggle")
            .debug_selector(|| "update-proxy-toggle".into())
            .tab_index(0)
            .when(pending, |row| row.map(ui::preserve_input_focus))
            .cursor_pointer()
            .flex()
            .items_center()
            .gap_2()
            .min_h(px(38.))
            .border_b_1()
            .border_color(rgb(palette.border))
            .hover(|style| style.bg(rgb(palette.hover)))
            .focus(|style| style.border_color(rgb(palette.accent)))
            .child(tr(i18n_key::UPDATES_PROXY))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_right()
                    .text_color(rgb(if invalid {
                        palette.danger
                    } else {
                        palette.muted
                    }))
                    .when(!expanded, |row| row.child(summary.to_owned())),
            )
            .child(ui::icon(if expanded {
                Icon::ChevronDown
            } else {
                Icon::ChevronRight
            }))
            .on_click(cx.listener(|this, _, window, cx| {
                if !this.update_proxy_expanded {
                    this.expand_update_proxy(window, cx);
                } else if !this
                    .fields
                    .field(i18n_key::UPDATES_PROXY)
                    .read(cx)
                    .has_pending_input()
                {
                    this.update_proxy_expanded = false;
                    cx.notify();
                }
            }));
        column()
            .child(self.focus_row("update-proxy", toggle))
            .when(expanded, |body| {
                body.child(input.clone())
                    .when(!input.read(cx).edit_rejected(), |body| {
                        body.child(if invalid {
                            hint(i18n_key::UPDATES_INVALID_PROXY).text_color(rgb(palette.danger))
                        } else {
                            hint(i18n_key::UPDATES_PROXY_HELP)
                        })
                    })
            })
    }
}

fn release_history() -> gpui::Stateful<Div> {
    div()
        .id("view-releases")
        .tab_index(0)
        .cursor_pointer()
        .text_color(rgb(ui::colors().accent))
        .hover(|style| style.underline())
        .focus(|style| style.underline())
        .child(format!("{} ↗", tr(i18n_key::UPDATES_RELEASES)))
        .on_click(|_, _, cx| cx.open_url(update::RELEASES_URL))
}

fn status_line(updates: &Updates, rendering: ui::RenderPolicy) -> Div {
    let palette = ui::colors();
    let row = div()
        .flex()
        .items_center()
        .gap_1()
        .text_color(rgb(if updates.error.is_some() {
            palette.danger
        } else {
            palette.muted
        }));
    let row = if updates.error.is_some() {
        row.child(ui::icon(Icon::Warning).text_color(rgb(palette.danger)))
    } else if matches!(
        updates.status,
        Status::Current | Status::Installed | Status::Ready
    ) {
        row.child(ui::icon(Icon::Check).text_color(rgb(palette.success)))
    } else if rendering.animations()
        && updates.busy()
        && !matches!(updates.status, Status::Downloading { .. })
    {
        row.child(
            ui::icon(Icon::Refresh)
                .debug_selector(|| "update-spinner".into())
                .text_color(rgb(palette.accent))
                .with_animation(
                    "update-spinner",
                    Animation::new(Duration::from_secs(1)).repeat(),
                    |icon, delta| {
                        icon.with_transformation(Transformation::rotate(percentage(delta)))
                    },
                ),
        )
    } else {
        row
    };
    row.child(
        div()
            .min_w_0()
            .whitespace_normal()
            .child(updates.message().render()),
    )
}

fn download_progress(received: u64, total: u64, bytes_per_second: u64) -> Div {
    let fraction = (received as f32 / total.max(1) as f32).min(1.);
    column()
        .gap_1()
        .child(
            div()
                .debug_selector(|| "update-track".into())
                .w_full()
                .h(px(4.))
                .rounded(px(2.))
                .bg(rgb(ui::colors().border))
                .child(
                    div()
                        .debug_selector(|| "update-progress".into())
                        .h_full()
                        .rounded(px(2.))
                        .w(gpui::relative(fraction))
                        .bg(rgb(ui::colors().accent)),
                ),
        )
        .child(
            div()
                .flex()
                .justify_between()
                .text_size(px(ui::metrics::CAPTION))
                .text_color(rgb(ui::colors().muted))
                .child(rustterm::trf!(
                    i18n_key::UPDATES_TRANSFER,
                    received = format_bytes(received),
                    total = format_bytes(total)
                ))
                .when(bytes_per_second > 0, |row| {
                    row.child(rustterm::trf!(
                        i18n_key::UPDATES_RATE,
                        rate = format_bytes(bytes_per_second)
                    ))
                }),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Bounds, ClipboardItem, EntityInputHandler, TestAppContext, point, size};

    fn updates_page(
        app: &mut TestAppContext,
    ) -> (Entity<SettingsForm>, &mut gpui::VisualTestContext) {
        let (form, cx) = app.add_window_view(|window, cx| {
            let mut settings = Settings {
                check_updates: false,
                ..Settings::default()
            };
            let updates = cx.new(|cx| Updates::new(&settings, cx));
            settings.check_updates = true;
            let mut form =
                SettingsForm::new(&settings, &AppLockConfig::default(), updates, window, cx);
            form.select_section(SettingsSection::Updates, window, cx);
            form
        });
        cx.update(|window, _| window.activate_window());
        (form, cx)
    }

    fn click(cx: &mut gpui::VisualTestContext, selector: &'static str) {
        let bounds = cx.debug_bounds(selector).expect(selector);
        cx.simulate_click(bounds.center(), Default::default());
        cx.run_until_parked();
    }

    #[gpui::test]
    fn update_check_waits_for_the_proxy_paste(app: &mut TestAppContext) {
        let (form, cx) = updates_page(app);
        cx.simulate_resize(size(px(900.), px(520.)));
        cx.run_until_parked();
        click(cx, "update-proxy-toggle");
        cx.simulate_input("http://old.example:7890");
        let copy = cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
        cx.simulate_keystrokes("ctrl-a ctrl-v");
        cx.run_until_parked();
        form.read_with(cx, |form, cx| assert!(form.update_proxy(cx).is_err()));
        click(cx, "update-proxy-toggle");
        cx.update(|window, cx| {
            let form = form.read(cx);
            assert!(form.update_proxy_expanded);
            assert!(
                form.inputs(cx)[0]
                    .read(cx)
                    .focus_handle()
                    .is_focused(window)
            );
        });
        click(cx, "check-updates");
        form.read_with(cx, |form, cx| {
            assert!(matches!(form.updates.read(cx).status, Status::Idle))
        });
        let proxy = "http://new.example:8080";
        cx.update(|_, cx| copy.publish(proxy.into(), cx));
        cx.run_until_parked();
        form.read_with(cx, |form, cx| {
            assert_eq!(form.update_proxy(cx).unwrap(), proxy)
        });
    }

    #[gpui::test]
    fn proxy_actions_preserve_an_uncommitted_ime_edit(app: &mut TestAppContext) {
        let (form, cx) = updates_page(app);
        cx.simulate_resize(size(px(900.), px(520.)));
        cx.run_until_parked();
        click(cx, "update-proxy-toggle");
        let input = form.read_with(cx, |form, cx| form.inputs(cx)[0].clone());
        cx.simulate_input("http://proxy.example:80");
        input.update_in(cx, |input, window, cx| {
            input.replace_and_mark_text_in_range(None, "88", None, window, cx);
        });
        cx.run_until_parked();
        for button in ["update-proxy-toggle", "check-updates"] {
            form.read_with(cx, |form, cx| assert!(form.update_proxy(cx).is_err()));
            click(cx, button);
            input.read_with(cx, |input, _| assert!(input.is_composing(), "{button}"));
        }
        input.update_in(cx, |input, window, cx| {
            input.replace_text_in_range(None, "90", window, cx)
        });
        form.read_with(cx, |form, cx| {
            assert!(matches!(form.updates.read(cx).status, Status::Idle));
            assert_eq!(form.update_proxy(cx).unwrap(), "http://proxy.example:8090");
        });
    }

    #[gpui::test]
    fn rejected_proxy_does_not_allow_update_checks_with_the_old_address(app: &mut TestAppContext) {
        let (form, cx) = updates_page(app);
        cx.simulate_resize(size(px(900.), px(520.)));
        cx.run_until_parked();
        click(cx, "update-proxy-toggle");
        cx.simulate_input("http://proxy.example:7890");
        crate::app::text_input::paste_oversized_text(cx);
        form.read_with(cx, |form, cx| assert!(form.update_proxy(cx).is_err()));
    }

    #[gpui::test]
    fn proxy_is_editable_across_the_updates_page(app: &mut TestAppContext) {
        let (form, cx) = updates_page(app);
        for (width, proxy) in [
            (900., "http://127.0.0.1:7890"),
            (600., "https://proxy.example:8443"),
        ] {
            cx.simulate_resize(size(px(width), px(520.)));
            cx.run_until_parked();
            cx.update(|_, cx| assert!(form.read(cx).inputs(cx).is_empty()));
            click(cx, "update-proxy-toggle");
            let position = cx.update(|window, cx| {
                let settings = form.read(cx);
                let viewport = settings.scroll_handle().bounds();
                let input = settings.fields.field(i18n_key::UPDATES_PROXY).clone();
                assert!(input.read(cx).focus_handle().is_focused(window));
                let caret = input.update(cx, |field, cx| {
                    field
                        .bounds_for_range(0..0, Bounds::default(), window, cx)
                        .unwrap()
                });
                point(viewport.right() - px(48.), caret.center().y)
            });
            cx.simulate_mouse_move(position, None, Default::default());
            cx.simulate_click(position, Default::default());
            cx.simulate_input(proxy);
            cx.update(|_, cx| {
                assert_eq!(form.read(cx).settings(cx).unwrap().update_proxy, proxy);
                cx.write_to_clipboard(ClipboardItem::new_string(proxy.to_owned()));
            });
            cx.simulate_keystrokes("ctrl-a backspace ctrl-v");
            cx.update(|_, cx| assert_eq!(form.read(cx).settings(cx).unwrap().update_proxy, proxy));
            click(cx, "update-proxy-toggle");
            cx.update(|_, cx| {
                assert!(form.read(cx).inputs(cx).is_empty());
                assert_eq!(form.read(cx).settings(cx).unwrap().update_proxy, proxy);
            });
            click(cx, "update-proxy-toggle");
            cx.simulate_keystrokes("ctrl-a backspace");
            click(cx, "update-proxy-toggle");
            cx.update(|window, cx| {
                assert!(form.read(cx).settings(cx).unwrap().update_proxy.is_empty());
                form.update(cx, |form, cx| {
                    form.select_section(SettingsSection::Updates, window, cx)
                });
            });
        }
    }

    #[gpui::test]
    fn tab_reveals_update_actions_at_both_ends_of_a_short_page(app: &mut TestAppContext) {
        let (form, cx) = updates_page(app);
        cx.simulate_resize(size(px(640.), px(245.)));
        cx.run_until_parked();
        let scroll = form.read_with(cx, |form, _| form.scroll_handle());
        cx.update(|window, _| {
            scroll.scroll_to_bottom();
            window.refresh();
        });
        cx.run_until_parked();
        let visible = |cx: &mut gpui::VisualTestContext, id| {
            ui::fully_visible(cx.debug_bounds(id).unwrap(), scroll.bounds())
        };
        assert!(!visible(cx, "check-updates"));
        cx.update(|window, cx| window.focus_next(cx));
        cx.run_until_parked();
        assert!(visible(cx, "check-updates"));
        assert!(!visible(cx, "update-proxy-toggle"));
        cx.update(|window, cx| {
            window.focus_prev(cx);
            window.focus_prev(cx);
        });
        cx.run_until_parked();
        assert!(visible(cx, "update-proxy-toggle"));
    }

    #[gpui::test]
    fn collapsing_the_proxy_keeps_keyboard_navigation_on_its_toggle(app: &mut TestAppContext) {
        let (form, cx) = updates_page(app);
        cx.simulate_resize(size(px(640.), px(540.)));
        cx.run_until_parked();
        click(cx, "update-proxy-toggle");
        let proxy = "http://proxy.example:8080";
        cx.simulate_input(proxy);
        click(cx, "update-proxy-toggle");
        form.read_with(cx, |form, cx| assert!(form.inputs(cx).is_empty()));

        // GPUI synthesizes the focused button's click on key-up.
        let keystroke = gpui::Keystroke::parse("space").unwrap();
        cx.simulate_event(gpui::KeyDownEvent {
            keystroke: keystroke.clone(),
            is_held: false,
            prefer_character_input: false,
        });
        cx.simulate_event(gpui::KeyUpEvent { keystroke });
        cx.run_until_parked();
        cx.update(|window, cx| {
            let form = form.read(cx);
            let inputs = form.inputs(cx);
            assert_eq!(inputs.len(), 1, "Space did not reopen the proxy editor");
            assert!(inputs[0].read(cx).focus_handle().is_focused(window));
            assert_eq!(inputs[0].read(cx).value(), proxy);
        });
        cx.simulate_keystrokes("ctrl-a backspace");
        form.read_with(cx, |form, cx| assert!(!form.is_dirty(cx)));
    }

    #[gpui::test]
    fn software_rendering_does_not_animate_an_update_check(app: &mut TestAppContext) {
        for software in [true, false] {
            let (form, cx) = updates_page(app);
            if software {
                cx.update(|window, cx| ui::RenderPolicy::mark_software(window, cx));
            }
            form.update(&mut cx.cx, |form, cx| {
                form.updates.update(cx, |updates, cx| {
                    updates.status = Status::Checking;
                    cx.notify();
                });
            });
            cx.run_until_parked();
            assert_eq!(cx.debug_bounds("update-spinner").is_some(), !software);
            assert!(cx.debug_bounds("auto-check-updates").is_some());
        }
    }

    #[gpui::test]
    fn download_replaces_check_with_progress_and_cancel(app: &mut TestAppContext) {
        let (form, cx) = updates_page(app);
        cx.simulate_resize(size(px(600.), px(520.)));
        cx.run_until_parked();
        let check = cx.debug_bounds("check-updates").unwrap();
        let prefs = cx.debug_bounds("auto-check-updates").unwrap();
        assert!(check.bottom() < prefs.top());
        let updates = cx.update(|_, cx| form.read(cx).updates.clone());
        cx.update(|_, cx| {
            updates.update(cx, |updates, cx| {
                updates.status = Status::Downloading {
                    received: 1,
                    total: 4,
                    bytes_per_second: 1,
                };
                cx.notify();
            })
        });
        cx.run_until_parked();
        let cancel = cx.debug_bounds("cancel-update").unwrap();
        assert!((cancel.right() - check.right()).abs() <= px(1.));
        let track = cx.debug_bounds("update-track").unwrap();
        let fill = cx.debug_bounds("update-progress").unwrap();
        assert!((fill.size.width - track.size.width / 4.).abs() <= px(1.));
        let shared = check.intersect(&cancel);
        assert!(!shared.is_empty());
        crate::app::second_click(cx, shared.center());
        assert!(cx.debug_bounds("cancel-update").is_some());
        click(cx, "cancel-update");
        cx.update(|_, cx| {
            assert!(Action::current(updates.read(cx)).is_none());
            assert_eq!(
                updates.read(cx).message().render(),
                tr(i18n_key::UPDATES_CANCELLING)
            );
        });
    }

    #[gpui::test]
    fn an_invalid_proxy_only_takes_focus_when_validation_requests_it(app: &mut TestAppContext) {
        let (form, cx) = updates_page(app);
        cx.simulate_resize(size(px(900.), px(520.)));
        cx.run_until_parked();
        click(cx, "update-proxy-toggle");
        cx.simulate_input("http://proxy.example/path");
        click(cx, "update-proxy-toggle");
        click(cx, SettingsSection::General.label());
        cx.simulate_keystrokes("up up");
        form.read_with(cx, |form, _| {
            assert_eq!(form.section, SettingsSection::Sync);
        });

        form.update_in(cx, |form, window, cx| {
            let error = form.settings(cx).unwrap_err();
            assert!(form.reveal_validation_error(&error, window, cx));
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            let form = form.read(cx);
            assert_eq!(form.section, SettingsSection::Updates);
            let field = form.inputs(cx)[0].read(cx);
            assert!(field.focus_handle().is_focused(window));
            assert_eq!(field.value(), "http://proxy.example/path");
        });
    }

    #[gpui::test]
    fn invalid_proxy_keeps_the_editor_in_view_and_does_not_start_a_check(app: &mut TestAppContext) {
        let (form, cx) = updates_page(app);
        cx.simulate_resize(size(px(660.), px(560.)));
        cx.run_until_parked();
        click(cx, "update-proxy-toggle");
        cx.simulate_input("http://example.com/path");
        click(cx, "update-proxy-toggle");
        cx.update(|_, cx| assert!(form.read(cx).inputs(cx).is_empty()));
        click(cx, "check-updates");
        cx.update(|window, cx| {
            let form = form.read(cx);
            let error = form.settings(cx).unwrap_err();
            assert_eq!(
                crate::app::forms::validation_details(&error).unwrap().0,
                i18n_key::UPDATES_PROXY
            );
            assert!(
                form.inputs(cx)[0]
                    .read(cx)
                    .focus_handle()
                    .is_focused(window)
            );
            assert!(matches!(form.updates.read(cx).status, Status::Idle));
        });
    }

    #[gpui::test]
    fn restart_waits_for_a_clean_settings_form(app: &mut TestAppContext) {
        let (form, cx) = updates_page(app);
        let restart = std::rc::Rc::new(std::cell::Cell::new(false));
        let _subscription = cx.update(|_, cx| {
            form.read(cx).updates.clone().update(cx, |updates, cx| {
                updates.status = Status::Ready;
                cx.notify();
            });
            let restart = restart.clone();
            cx.subscribe(&form, move |_, action, _| {
                if matches!(action, SettingsAction::RestartForUpdate) {
                    restart.set(true);
                }
            })
        });
        cx.run_until_parked();
        click(cx, "auto-check-updates");
        click(cx, "restart-update");
        assert!(!restart.get());
        click(cx, "auto-check-updates");
        click(cx, "restart-update");
        assert!(restart.get());
    }

    #[cfg(all(windows, target_arch = "x86_64"))]
    #[gpui::test]
    fn disabling_checks_keeps_the_download_preference_in_place(app: &mut TestAppContext) {
        let (form, cx) = updates_page(app);
        cx.simulate_resize(size(px(600.), px(520.)));
        cx.run_until_parked();
        let selector = "auto-download-portable-updates";
        let network = cx.debug_bounds("update-proxy-toggle").unwrap();
        let download_enabled = |cx: &mut gpui::VisualTestContext| {
            cx.update(|_, cx| {
                form.read(cx)
                    .settings(cx)
                    .unwrap()
                    .auto_download_portable_updates
            })
        };
        let initial = download_enabled(cx);
        click(cx, "auto-check-updates");
        assert_eq!(cx.debug_bounds("update-proxy-toggle").unwrap(), network);
        click(cx, selector);
        assert_eq!(download_enabled(cx), initial);
        click(cx, "auto-check-updates");
        click(cx, selector);
        assert_ne!(download_enabled(cx), initial);
    }

    #[gpui::test]
    fn unmanaged_installations_offer_a_download_instead_of_a_disabled_installer(
        app: &mut TestAppContext,
    ) {
        let (form, cx) = updates_page(app);
        cx.update(|_, cx| {
            form.read(cx).updates.clone().update(cx, |updates, cx| {
                updates.status = Status::Available;
                cx.notify();
            });
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("manual-update").is_some());
    }
}

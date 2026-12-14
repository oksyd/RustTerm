use super::*;
use gpui::Stateful;
use i18n_key as key;
use ui::ButtonStyle;

impl SettingsForm {
    pub(in crate::app::forms::settings) fn sync_page(&self, cx: &Context<Self>) -> Div {
        let state = self.sync_state(cx);
        let mut page = match state {
            SyncPage::LockRequired => return self.lock_setup(cx),
            SyncPage::SaveFirst => {
                return column().child(hint(if self.sync.saved.is_some() && !self.lock.enabled {
                    key::SYNC_DISABLE_LOCK
                } else {
                    key::SYNC_SAVE_DRAFT
                }));
            }
            SyncPage::Working => {
                return column().child(hint(if matches!(self.sync.recovery, Recovery::Verify) {
                    key::SYNC_VERIFYING
                } else {
                    key::SYNC_BUSY
                }));
            }
            SyncPage::Connect => self.connect_page(cx),
            SyncPage::Conflicts => self.conflicts_page(cx),
            SyncPage::Connected => self.connected_page(cx),
        };
        if let Some(message) = &self.sync.feedback {
            if message == &Message::new(key::SYNC_DISCONNECTED) {
                page = page.child(hint(key::SYNC_DISCONNECTED));
            } else if message != &Message::new(key::SYNC_SUCCESS)
                && message != &Message::new(key::SYNC_REVIEW_CONFLICTS)
            {
                page = page.child(ui::feedback(ui::copyable_error(message.render()), true));
            }
        }
        if self.sync.saved.is_some() && !self.sync.scope_changed() {
            page = page.child(div().pt_3().flex().justify_end().child(self.sync_button(
                "disconnect-sync",
                key::SYNC_DISCONNECT,
                SyncAction::Disconnect,
                ButtonStyle::Neutral,
                cx,
            )));
        }
        page
    }

    fn lock_setup(&self, cx: &Context<Self>) -> Div {
        column().child(hint(key::SYNC_NEEDS_LOCK)).child(
            div().child(
                ui::text_button(
                    "sync-configure-lock",
                    key::SYNC_CONFIGURE_LOCK,
                    ButtonStyle::Primary,
                )
                .debug_selector(|| "sync-configure-lock".into())
                .on_click(cx.listener(|this, _, window, cx| {
                    this.sync.configuring_lock = true;
                    this.lock.enabled = true;
                    this.select_section(SettingsSection::Security, window, cx);
                    this.lock.password.read(cx).focus(window);
                })),
            ),
        )
    }

    fn sync_button(
        &self,
        id: &'static str,
        label: &'static str,
        action: SyncAction,
        style: ButtonStyle,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let enabled = self.allows_sync(action, cx);
        let reason = (!enabled).then(|| match action {
            SyncAction::Recovery => key::SYNC_RECOVERY_AUTH,
            _ => self.sync_input_required(cx).unwrap_or(key::SYNC_BUSY),
        });
        ui::text_button_with_reason(id, label, style, reason)
            .debug_selector(move || id.into())
            .when(enabled, |button| {
                button
                    .on_click(cx.listener(move |_, _, _, cx| cx.emit(SettingsAction::Sync(action))))
            })
    }

    fn repository_summary(&self, cx: &App) -> Div {
        let repository = self.sync.repository.read(cx).value().to_owned();
        div().min_w_0().flex_1().child(
            div()
                .id("bound-repository")
                .truncate()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child(repository.clone())
                .tooltip(move |_, cx| cx.new(|_| ui::Tooltip(repository.clone())).into()),
        )
    }

    fn connected_page(&self, cx: &Context<Self>) -> Div {
        let status = if self.sync.feedback == Some(Message::new(key::SYNC_SUCCESS)) {
            key::SYNC_SUCCESS
        } else {
            key::SYNC_LINKED
        };
        let header = div()
            .flex()
            .items_center()
            .gap_2()
            .child(self.repository_summary(cx).child(hint(status)))
            .when(matches!(self.sync.recovery, Recovery::Closed), |row| {
                row.child(self.sync_button(
                    "run-sync",
                    key::SYNC_NOW,
                    SyncAction::Run(None),
                    ButtonStyle::Primary,
                    cx,
                ))
            });
        column()
            .child(header)
            .child(self.sync_options(cx))
            .child(self.recovery_controls(cx))
    }

    fn conflicts_page(&self, cx: &Context<Self>) -> Div {
        column()
            .child(self.repository_summary(cx))
            .child(section_heading(key::SYNC_CONFLICTS).text_color(rgb(ui::colors().warning)))
            .children(
                self.sync
                    .conflicts
                    .iter()
                    .map(|path| div().whitespace_normal().child(path.clone())),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .pt_2()
                    .debug_selector(|| "sync-conflict-options".into())
                    .children(
                        [
                            (key::SYNC_LOCAL, Side::Local),
                            (key::SYNC_REMOTE, Side::Remote),
                        ]
                        .map(|(label, side)| {
                            self.sync_button(
                                label,
                                label,
                                SyncAction::Run(Some(side)),
                                ButtonStyle::Neutral,
                                cx,
                            )
                        }),
                    ),
            )
    }

    fn sync_options(&self, cx: &Context<Self>) -> Div {
        let option = |id, label, help, selected, set: fn(&mut SyncForm, bool)| {
            toggle(id, label, Some(help), selected).on_click(cx.listener(
                move |this, _, window, cx| {
                    if this
                        .inputs(cx)
                        .iter()
                        .any(|input| input.read(cx).is_composing())
                    {
                        return;
                    }
                    let needed_password = this.sync.needs_password();
                    set(&mut this.sync, !selected);
                    this.sync.feedback = None;
                    if needed_password != this.sync.needs_password() {
                        this.sync.clear_secrets(cx);
                        if needed_password {
                            this.section_focus[SettingsSection::Sync as usize].focus(window);
                        }
                    }
                    cx.notify();
                },
            ))
        };
        column()
            .child(section_heading(key::SYNC_CONTENT))
            .child(option(
                "sync-credentials",
                key::SYNC_SAVED_SECRETS,
                key::SYNC_SAVED_SECRETS_HELP,
                self.sync.include_credentials,
                |sync, value| sync.include_credentials = value,
            ))
            .child(option(
                "sync-keys",
                key::SYNC_MANAGED_KEYS,
                key::SYNC_MANAGED_KEYS_HELP,
                self.sync.include_keys,
                |sync, value| sync.include_keys = value,
            ))
    }

    fn connect_page(&self, cx: &Context<Self>) -> Div {
        let sync = &self.sync;
        let mut page = column();
        if sync.saved.is_some() {
            page = page.child(self.repository_summary(cx));
        } else {
            page = page
                .child(section_heading(key::SYNC_REPOSITORY))
                .child(
                    div()
                        .debug_selector(|| "sync-address-input".into())
                        .child(sync.repository.clone()),
                )
                .child(if let Some(error) = sync.repository_error(cx) {
                    div()
                        .text_size(px(ui::metrics::CAPTION))
                        .text_color(rgb(ui::colors().danger))
                        .child(error.to_string())
                } else {
                    hint(key::SYNC_REPOSITORY_HELP)
                });
        }
        let mut page = page
            .child(self.sync_options(cx))
            .child(section_heading(key::SYNC_PASSPHRASE))
            .child(
                div()
                    .debug_selector(|| "sync-password-input".into())
                    .child(sync.password.clone()),
            );
        if !sync.unlocked || sync.restore {
            page = page
                .child(
                    disclosure("sync-restore", key::SYNC_RECOVERY_OPTIONAL, sync.restore).on_click(
                        cx.listener(|this, _, window, cx| {
                            if this.sync.remote_secret.read(cx).is_composing() {
                                return;
                            }
                            this.sync.restore = !this.sync.restore;
                            if this.sync.restore {
                                this.sync.remote_secret.read(cx).focus(window);
                            } else {
                                this.sync
                                    .remote_secret
                                    .update(cx, |field, cx| field.clear(cx));
                                this.sync.password.read(cx).focus(window);
                            }
                            cx.notify();
                        }),
                    ),
                )
                .when(sync.restore, |page| {
                    page.child(div().child(sync.remote_secret.clone()))
                });
        }
        let label = if sync.saved.is_none() {
            key::SYNC_CONNECT
        } else if sync.scope_changed() {
            key::SYNC_APPLY
        } else {
            key::SYNC_UNLOCK
        };
        page.child(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .mt_2()
                .when(sync.scope_changed(), |row| {
                    row.child(
                        ui::text_button(
                            "reset-sync-options",
                            key::COMMON_CANCEL,
                            ButtonStyle::Neutral,
                        )
                        .debug_selector(|| "reset-sync-options".into())
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.sync.set_binding(this.sync.saved.clone(), cx);
                            this.section_focus[SettingsSection::Sync as usize].focus(window);
                            cx.notify();
                        })),
                    )
                })
                .child(self.sync_button(
                    "run-sync",
                    label,
                    SyncAction::Run(None),
                    ButtonStyle::Primary,
                    cx,
                )),
        )
    }

    fn recovery_controls(&self, cx: &Context<Self>) -> Div {
        let open = !matches!(self.sync.recovery, Recovery::Closed);
        let toggle = disclosure("sync-recovery-toggle", key::SYNC_RECOVERY, open).on_click(
            cx.listener(move |this, _, window, cx| {
                if this.sync.password.read(cx).is_composing() {
                    return;
                }
                this.sync.clear_secrets(cx);
                if open {
                    this.section_focus[SettingsSection::Sync as usize].focus(window);
                } else {
                    this.sync.recovery = Recovery::Verify;
                    this.sync.password.read(cx).focus(window);
                }
                cx.notify();
            }),
        );
        let page = column().child(toggle);
        let page = match self.sync.recovery {
            Recovery::Closed => return page,
            Recovery::Verify => page
                .child(hint(key::SYNC_RECOVERY_AUTH))
                .child(div().child(self.sync.password.clone()))
                .child(div().child(self.sync_button(
                    "unlock-sync-recovery",
                    key::SYNC_UNLOCK_RECOVERY,
                    SyncAction::Recovery,
                    ButtonStyle::Neutral,
                    cx,
                ))),
            Recovery::Ready(_) => page.child(hint(key::SYNC_RECOVERY_HELP)).child(
                div().child(
                    ui::text_button(
                        "copy-sync-recovery",
                        key::SYNC_COPY_RECOVERY,
                        ButtonStyle::Neutral,
                    )
                    .debug_selector(|| "copy-sync-recovery".into())
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Recovery::Ready(secret) = &this.sync.recovery {
                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                secret.expose().to_owned(),
                            ));
                            this.sync.recovery = Recovery::Copied;
                            cx.notify();
                        }
                    })),
                ),
            ),
            Recovery::Copied => page.child(hint(key::SYNC_RECOVERY_COPIED)),
        };
        page.child(hint(key::SYNC_PASSWORD_HISTORY))
    }
}

fn disclosure(id: &'static str, label: &'static str, open: bool) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || id.into())
        .tab_index(0)
        .cursor_pointer()
        .flex()
        .items_center()
        .gap_2()
        .min_h(px(38.))
        .border_b_1()
        .border_color(rgb(ui::colors().border))
        .hover(|style| style.bg(rgb(ui::colors().hover)))
        .focus(|style| style.border_color(rgb(ui::colors().accent)))
        .child(div().flex_1().child(tr(label)))
        .child(ui::icon(if open {
            Icon::ChevronDown
        } else {
            Icon::ChevronRight
        }))
}

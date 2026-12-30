use super::super::row;
use super::{ProfileForm, SshAuthentication, TextInput, column, hint};
use crate::app::ui::{self, ButtonStyle};
use gpui::{AnyElement, App, Context, Entity, PathPromptOptions, Window, div, prelude::*, px, rgb};
use rustterm::{
    config::{AuthMethod, Connection, KeyExport, ManagedKeys, Secret, Uuid},
    i18n::{Message, messages as key, tr},
};
use std::path::Path;

pub(super) struct ManagedKeyFields {
    pub(super) id: Option<Uuid>,
    storage: Option<ManagedKeys>,
    lock_hash: Option<String>,
    export: Option<ExportFields>,
    notice: Option<Message>,
    choose_existing: bool,
}

struct ExportFields {
    lock: Entity<TextInput>,
    passphrase: Entity<TextInput>,
    unencrypted: bool,
}

impl ManagedKeyFields {
    pub(super) fn new(auth: &AuthMethod) -> Self {
        Self {
            id: match auth {
                AuthMethod::ManagedKey { id, .. } => Some(*id),
                _ => None,
            },
            storage: None,
            lock_hash: None,
            export: None,
            notice: None,
            choose_existing: false,
        }
    }

    pub(super) fn close_actions(&mut self) {
        self.export = None;
        self.notice = None;
        self.choose_existing = false;
    }

    pub(super) fn inputs(&self) -> impl Iterator<Item = Entity<TextInput>> {
        self.export.iter().flat_map(|fields| {
            std::iter::once(fields.lock.clone())
                .chain(fields.unencrypted.then(|| fields.passphrase.clone()))
        })
    }
}

impl ProfileForm {
    pub(in crate::app) fn set_key_storage(&mut self, config: &Path, hash: Option<String>) {
        self.managed.storage = Some(ManagedKeys::new(config));
        self.managed.lock_hash = hash;
    }

    pub(super) fn managed_key_controls(&self, cx: &mut Context<Self>) -> AnyElement {
        let unavailable = if self.managed.storage.is_none() {
            Some(key::CONNECTIONS_KEY_STORE_UNAVAILABLE)
        } else {
            self.native_pending
                .then_some(key::COMMON_FINISH_THE_CURRENT_DIALOG_FIRST)
        };
        let mut controls = div().flex().flex_wrap().gap_1();
        if let Some(id) = self.managed.id {
            let short = id.simple().to_string();
            controls = controls
                .child(div().child(format!(
                    "{} · {}",
                    tr(key::CONNECTIONS_MANAGED_KEY),
                    &short[..8]
                )))
                .child(
                    ui::text_button_with_reason(
                        "replace-managed-key",
                        key::CONNECTIONS_USE_EXTERNAL_KEY,
                        ButtonStyle::Neutral,
                        unavailable,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        if this.native_pending {
                            return;
                        }
                        this.managed.id = None;
                        this.credentials.reset(cx);
                        this.managed.close_actions();
                        cx.notify();
                    })),
                )
                .child(
                    ui::text_button_with_reason(
                        "export-managed-key",
                        key::CONNECTIONS_EXPORT_PRIVATE_KEY,
                        ButtonStyle::Neutral,
                        unavailable,
                    )
                    .on_click(cx.listener(|this, _, window, cx| this.begin_key_export(window, cx))),
                );
        } else {
            controls = controls.child(
                ui::text_button_with_reason(
                    "import-managed-key",
                    key::CONNECTIONS_IMPORT_PRIVATE_KEY,
                    ButtonStyle::Neutral,
                    unavailable,
                )
                .on_click(cx.listener(|this, _, _, cx| this.import_key(cx))),
            );
        }
        let mut known = std::collections::HashSet::new();
        let mut existing = Vec::new();
        for profile in &self.ssh_profiles {
            if let Connection::Ssh(ssh) = &profile.connection
                && let AuthMethod::ManagedKey { id, .. } = ssh.auth
                && Some(id) != self.managed.id
                && known.insert(id)
            {
                existing.push((id, profile.name.clone()));
            }
        }
        if self.managed.export.is_none() && !existing.is_empty() {
            controls = controls.child(
                ui::text_button_with_reason(
                    "choose-stored-ssh-key",
                    key::CONNECTIONS_CHOOSE_MANAGED_KEY,
                    ButtonStyle::Neutral,
                    unavailable,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    if !this.native_pending {
                        this.managed.choose_existing = !this.managed.choose_existing;
                        cx.notify();
                    }
                })),
            );
        }
        let mut body = column().gap_1().child(controls);
        if self.managed.choose_existing {
            body = body.child(
                column()
                    .id("existing-ssh-keys")
                    .max_h(px(144.))
                    .overflow_y_scroll()
                    .children(existing.into_iter().enumerate().map(|(index, (id, name))| {
                        ui::text_button_control(
                            ("use-managed-key", index),
                            name.clone(),
                            ButtonStyle::Neutral,
                            unavailable.is_none(),
                        )
                        .tooltip(ui::hint(
                            unavailable.map_or(name, |reason| tr(reason).to_owned()),
                        ))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if this.native_pending {
                                return;
                            }
                            this.managed.close_actions();
                            this.managed.id = Some(id);
                            this.credentials.reset(cx);
                            cx.notify();
                        }))
                    })),
            );
        }
        if let Some(fields) = &self.managed.export {
            body = body
                .child(hint(key::CONNECTIONS_EXPORT_KEY_HINT))
                .child(row(key::SETTINGS_LOCK_PASSWORD, fields.lock.clone()))
                .child(
                    ui::toggle_row(
                        "export-ssh-key-plaintext",
                        tr(key::CONNECTIONS_EXPORT_UNENCRYPTED),
                        None::<&str>,
                        fields.unencrypted,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(fields) = &mut this.managed.export {
                            fields.unencrypted = !fields.unencrypted;
                            fields.passphrase.update(cx, |field, cx| field.clear(cx));
                            cx.notify();
                        }
                    })),
                );
            if fields.unencrypted {
                body = body.child(row(
                    key::CONNECTIONS_PRIVATE_KEY_PASSPHRASE,
                    fields.passphrase.clone(),
                ));
            }
            body = body.child(
                div()
                    .flex()
                    .gap_1()
                    .child(
                        ui::text_button(
                            "cancel-key-export",
                            key::COMMON_CANCEL,
                            ButtonStyle::Neutral,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.managed.export = None;
                            cx.notify();
                        })),
                    )
                    .child(
                        ui::text_button(
                            "confirm-key-export",
                            if fields.unencrypted {
                                key::CONNECTIONS_EXPORT_UNENCRYPTED
                            } else {
                                key::CONNECTIONS_EXPORT_ORIGINAL
                            },
                            ButtonStyle::Primary,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.export_key(cx))),
                    ),
            );
        }
        if let Some(message) = &self.managed.notice {
            body = body.child(
                div()
                    .text_color(rgb(ui::colors().muted))
                    .child(message.render()),
            );
        }
        body.into_any_element()
    }

    fn import_key(&mut self, cx: &mut Context<Self>) {
        if self.native_pending || self.ssh_auth != SshAuthentication::PrivateKey {
            return;
        }
        let Some(store) = self.managed.storage.clone() else {
            return;
        };
        let Some(permit) = self.prompts.acquire() else {
            return;
        };
        let response = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr(key::CONNECTIONS_IMPORT_PRIVATE_KEY).into()),
        });
        self.native_pending = true;
        self.managed.notice = None;
        cx.spawn(async move |this, cx| {
            let path = response.await;
            let outcome = match path {
                Ok(Ok(Some(mut paths))) if permit.is_valid() && !paths.is_empty() => {
                    let path = paths.remove(0);
                    Some(
                        cx.background_executor()
                            .spawn(async move { store.import(&path) })
                            .await,
                    )
                }
                Ok(Ok(_)) => None,
                _ => Some(Err(anyhow::anyhow!(tr(
                    key::COMMON_COULD_NOT_OPEN_THE_FILE_PICKER_PLEASE_TRY_AGAIN
                )))),
            };
            let _ = this.update(cx, |this, cx| {
                this.native_pending = false;
                if permit.is_valid()
                    && this.ssh_auth == SshAuthentication::PrivateKey
                    && let Some(result) = outcome
                {
                    match result {
                        Ok(id) => {
                            this.credentials.reset(cx);
                            this.managed.close_actions();
                            this.managed.id = Some(id);
                        }
                        Err(err) => this.managed.notice = Some(Message::from_error(err)),
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn begin_key_export(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.native_pending {
            return;
        }
        self.managed.close_actions();
        if self.managed.lock_hash.is_none() {
            self.managed.notice = Some(key::CONNECTIONS_ENABLE_LOCK_TO_EXPORT.into());
        } else {
            let lock = cx.new(|cx| TextInput::new(key::SETTINGS_LOCK_PASSWORD, true, cx));
            lock.read(cx).focus_handle().focus(window, cx);
            self.managed.export = Some(ExportFields {
                lock,
                passphrase: cx
                    .new(|cx| TextInput::new(key::CONNECTIONS_PRIVATE_KEY_PASSPHRASE, true, cx)),
                unencrypted: false,
            });
        }
        cx.notify();
    }

    fn export_key(&mut self, cx: &mut Context<Self>) {
        if self.native_pending {
            return;
        }
        let (Some(id), Some(store), Some(hash)) = (
            self.managed.id,
            self.managed.storage.clone(),
            self.managed.lock_hash.clone(),
        ) else {
            return;
        };
        let Some(permit) = self.prompts.acquire() else {
            return;
        };
        let permit = std::sync::Arc::new(permit);
        let Some(fields) = self.managed.export.take() else {
            return;
        };
        let lock = take_secret(&fields.lock, cx);
        let passphrase = take_secret(&fields.passphrase, cx);
        self.native_pending = true;
        self.managed.notice = None;
        cx.spawn(async move |this, cx| {
            let verified = cx
                .background_executor()
                .spawn(async move { rustterm::app_lock::verify(lock.expose(), &hash) })
                .await;
            let choose = this
                .update(cx, |this, cx| {
                    match verified {
                        Ok(true) if permit.is_valid() && this.managed.id == Some(id) => {
                            let directory = dirs::home_dir().unwrap_or_default();
                            return Some(cx.prompt_for_new_path(&directory, Some("id_ssh")));
                        }
                        Ok(false) => {
                            this.managed.notice = Some(key::SETTINGS_INCORRECT_LOCK_PASSWORD.into())
                        }
                        Err(e) => this.managed.notice = Some(Message::from_error(e)),
                        _ => (),
                    }
                    this.native_pending = false;
                    cx.notify();
                    None
                })
                .ok()
                .flatten();
            let Some(choose) = choose else {
                return;
            };
            let path = choose.await;
            let authorization = permit.clone();
            let result = match path {
                Ok(Ok(Some(path))) if permit.is_valid() => Some(
                    cx.background_executor()
                        .spawn(async move {
                            let mode = if fields.unencrypted {
                                KeyExport::Unencrypted {
                                    passphrase: (!passphrase.expose().is_empty())
                                        .then(|| passphrase.expose()),
                                }
                            } else {
                                KeyExport::Original
                            };
                            store.export(id, mode, &path, || authorization.is_valid())
                        })
                        .await,
                ),
                Ok(Ok(_)) => None,
                _ => Some(Err(anyhow::anyhow!(tr(
                    key::TERMINAL_COULD_NOT_OPEN_THE_SAVE_DIALOG_PLEASE_TRY_AGAIN
                )))),
            };
            let _ = this.update(cx, |this, cx| {
                this.native_pending = false;
                if permit.is_valid()
                    && let Some(result) = result
                {
                    this.managed.notice = Some(match result {
                        Ok(()) => key::CONNECTIONS_KEY_EXPORTED.into(),
                        Err(e) => Message::from_error(e),
                    });
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

fn take_secret(field: &Entity<TextInput>, cx: &mut App) -> Secret {
    field.update(cx, |input, cx| {
        let value = Secret::new(input.value().to_owned());
        input.clear(cx);
        value
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustterm::config::{Connection, CredentialRef, Profile, SshConfig};
    #[gpui::test]
    fn editing_a_managed_identity_keeps_the_reference_and_export_requires_unlock(
        app: &mut gpui::TestAppContext,
    ) {
        let id = Uuid::new_v4();
        let credential = Some(CredentialRef::new());
        let profile = Profile {
            vpn_profile: None,
            id: Uuid::new_v4(),
            name: "server".into(),
            group: None,
            connection: Connection::Ssh(SshConfig {
                host: "server.test".into(),
                username: "user".into(),
                auth: AuthMethod::ManagedKey {
                    id,
                    passphrase: credential,
                },
                ..Default::default()
            }),
        };
        let (form, cx) = app.add_window_view(|_, cx| {
            ProfileForm::new(
                profile.clone().into(),
                vec![],
                vec![profile.clone()],
                None,
                Default::default(),
                cx,
            )
        });
        cx.update(|window, cx| {
            form.update(cx, |form, cx| {
                let saved = form.ssh_config(std::slice::from_ref(&profile), cx).unwrap();
                assert_eq!(
                    saved.auth,
                    AuthMethod::ManagedKey {
                        id,
                        passphrase: credential
                    }
                );
                form.begin_key_export(window, cx);
                assert!(form.managed.export.is_none());
                assert!(form.managed.notice.is_some());
                form.set_key_storage(Path::new("."), Some("local lock".into()));
                form.begin_key_export(window, cx);
                let lock = form.managed.export.as_ref().unwrap().lock.clone();
                assert!(form.inputs(cx).contains(&lock));
            })
        });
        cx.simulate_resize(gpui::size(px(960.), px(900.)));
        cx.run_until_parked();
        let toggle = cx.debug_bounds("export-ssh-key-plaintext").unwrap();
        cx.simulate_click(toggle.center(), Default::default());
        cx.run_until_parked();
        form.update(cx, |form, cx| {
            let fields = form.managed.inputs().collect::<Vec<_>>();
            assert_eq!(fields.len(), 2);
            for input in &fields {
                input.update(cx, |field, cx| field.insert_text("temporary secret", cx));
                assert!(!input.read(cx).value().is_empty());
            }
            form.clear_sensitive(cx);
            for input in &fields {
                assert!(form.inputs(cx).contains(input));
                assert!(
                    input.read(cx).value().is_empty(),
                    "export secret survived lock"
                );
            }
            assert!(!form.is_dirty(cx));
        });
    }
}

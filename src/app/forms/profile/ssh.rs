use super::super::{column, hint, parse_value, row};
use super::{ProfileForm, preserved_path};
use crate::app::ui::{self, ButtonStyle, Icon};
use gpui::{AnyElement, App, Context, PathPromptOptions, Window, div, prelude::*, px, rgb};
use rustterm::i18n::messages as i18n_key;
use rustterm::{
    config::{AuthMethod, Connection, Profile, SshConfig, Uuid, known_hosts::normalize_host},
    i18n::tr,
};
use std::path::PathBuf;

mod import;

pub(super) const SSH_ADVANCED: &[&str] = &[
    i18n_key::CONNECTIONS_JUMP_HOSTS_COMMA_SEPARATED,
    i18n_key::WORKSPACE_CONNECTION_TIMEOUT_SECONDS,
    i18n_key::WORKSPACE_KEEPALIVE_INTERVAL_SECONDS_0_DISABLES,
    i18n_key::WORKSPACE_KEEPALIVE_FAILURE_LIMIT,
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum SshAuthentication {
    #[default]
    Password,
    PrivateKey,
    Agent,
    KeyboardInteractive,
}

impl From<&AuthMethod> for SshAuthentication {
    fn from(auth: &AuthMethod) -> Self {
        match auth {
            AuthMethod::Password { .. } => Self::Password,
            AuthMethod::PrivateKey { .. }
            | AuthMethod::ManagedKey { .. }
            | AuthMethod::UnboundPrivateKey => Self::PrivateKey,
            AuthMethod::Agent { .. } => Self::Agent,
            AuthMethod::KeyboardInteractive => Self::KeyboardInteractive,
        }
    }
}

impl SshAuthentication {
    fn label(self) -> &'static str {
        match self {
            Self::Password => i18n_key::WORKSPACE_PASSWORD,
            Self::PrivateKey => i18n_key::COMMON_PRIVATE_KEY,
            Self::Agent => i18n_key::CONNECTIONS_SSH_AGENT,
            Self::KeyboardInteractive => i18n_key::CONNECTIONS_INTERACTIVE_MFA,
        }
    }
}

pub(super) fn initial_fields(
    profile: Option<&Profile>,
    values: &mut Vec<(&'static str, String)>,
) -> SshAuthentication {
    let settings = profile
        .as_ref()
        .and_then(|p| match &p.connection {
            Connection::Ssh(s) => Some(s.clone()),
            _ => None,
        })
        .unwrap_or_default();
    let agent_socket = match &settings.auth {
        AuthMethod::Agent { socket } => socket
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_default(),
        _ => String::new(),
    };
    let key_path = match &settings.auth {
        AuthMethod::PrivateKey { path, .. } => path.display().to_string(),
        _ => String::new(),
    };
    values.extend([
        (
            i18n_key::CONNECTIONS_SSH_AGENT_SOCKET_OPTIONAL,
            agent_socket,
        ),
        (
            i18n_key::CONNECTIONS_JUMP_HOSTS_COMMA_SEPARATED,
            settings
                .jump_hosts
                .iter()
                .map(|hop| hop.address())
                .collect::<Vec<_>>()
                .join(", "),
        ),
        (i18n_key::WORKSPACE_HOST, settings.host),
        (i18n_key::WORKSPACE_PORT, settings.port.to_string()),
        (i18n_key::WORKSPACE_USERNAME, settings.username),
        (i18n_key::CONNECTIONS_PRIVATE_KEY_PATH, key_path),
        (
            i18n_key::WORKSPACE_CONNECTION_TIMEOUT_SECONDS,
            settings.timeout_secs.to_string(),
        ),
        (
            i18n_key::WORKSPACE_KEEPALIVE_INTERVAL_SECONDS_0_DISABLES,
            settings.keepalive_secs.to_string(),
        ),
        (
            i18n_key::WORKSPACE_KEEPALIVE_FAILURE_LIMIT,
            settings.keepalive_max.to_string(),
        ),
    ]);
    SshAuthentication::from(&settings.auth)
}

impl ProfileForm {
    pub(in crate::app) fn pending_forward_hint(&self) -> Option<&'static str> {
        self.forward_editor
            .as_ref()
            .map(|_| i18n_key::PORTS_FINISH_EDIT)
    }

    pub(super) fn reveal_pending_forward(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(editor) = &self.forward_editor else {
            return false;
        };
        self.advanced = true;
        if !editor
            .read(cx)
            .inputs()
            .iter()
            .any(|input| input.read(cx).focus_handle().is_focused(window))
        {
            self.page_scroll[1].scroll_to_bottom();
            editor.update(cx, |editor, cx| editor.focus(window, cx));
        }
        cx.notify();
        true
    }

    fn edit_forward(
        &mut self,
        rule: Option<rustterm::config::PortForward>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.forward_error = None;
        let editor = cx.new(|cx| {
            crate::app::port_editor::PortEditor::new(
                rule,
                self.prompts.clone(),
                Some(self.page_scroll[1].clone()),
                cx,
            )
        });
        self.forward_subscription =
            Some(
                cx.subscribe_in(&editor, window, |this, editor, event, window, cx| {
                    if this.prompts.is_blocked() {
                        return;
                    }
                    match event {
                        crate::app::port_editor::EditorEvent::Save { rule, .. } => {
                            let mut rules = this.forwards.clone();
                            if let Some(old) = rules.iter_mut().find(|old| old.id == rule.id) {
                                *old = rule.as_ref().clone();
                            } else {
                                rules.push(rule.as_ref().clone());
                            }
                            let settings = rustterm::session::ForwardSettings {
                                rules,
                                automatic: this.auto_forward.clone(),
                            };
                            if let Err(error) = settings.validate() {
                                let error = anyhow::Error::from(error);
                                editor.update(cx, |editor, cx| {
                                    editor.select_conflicting_port(&error, window, cx)
                                });
                                this.forward_error = Some(error.to_string());
                                cx.notify();
                                return;
                            }
                            this.forwards = settings.rules;
                            this.forward_editor = None;
                            this.forward_subscription = None;
                            this.forward_error = None;
                            this.page_focus[1].focus(window, cx);
                        }
                        crate::app::port_editor::EditorEvent::Cancel => {
                            this.forward_editor = None;
                            this.forward_subscription = None;
                            this.forward_error = None;
                            this.page_focus[1].focus(window, cx);
                        }
                        crate::app::port_editor::EditorEvent::Changed => {
                            this.forward_error = None;
                        }
                    }
                    cx.notify();
                }),
            );
        editor.update(cx, |editor, cx| editor.focus(window, cx));
        self.forward_editor = Some(editor);
        cx.notify();
    }

    fn forward_rules(&self, enhancements_allowed: bool, cx: &mut Context<Self>) -> AnyElement {
        let finish_edit = self.pending_forward_hint();
        let mut body = div()
            .flex()
            .flex_col()
            .gap_2()
            .mt_2()
            .pt_3()
            .border_t_1()
            .border_color(rgb(ui::colors().border))
            .child(
                ui::toggle_row_enabled(
                    "ssh-auto-ports",
                    tr(i18n_key::PORTS_AUTO),
                    Some(tr(if enhancements_allowed {
                        i18n_key::PORTS_AUTO_HINT
                    } else {
                        i18n_key::CONNECTIONS_PRODUCTION_PORTS_DISABLED
                    })),
                    enhancements_allowed && self.auto_forward.enabled,
                    (!enhancements_allowed)
                        .then_some(i18n_key::CONNECTIONS_PRODUCTION_PORTS_DISABLED),
                )
                .when(enhancements_allowed, |row| {
                    row.on_click(cx.listener(|this, _, _, cx| {
                        this.auto_forward.enabled = !this.auto_forward.enabled;
                        cx.notify();
                    }))
                }),
            );
        for (index, rule) in self.forwards.iter().enumerate() {
            let id = rule.id;
            let label = if rule.name.is_empty() {
                rule.description()
            } else {
                format!("{} · {}", rule.name, rule.description())
            };
            body = body.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(12.))
                            .id(("forward-rule", index))
                            .tooltip(ui::hint(label.clone()))
                            .child(label),
                    )
                    .child(
                        ui::icon_button_with_reason(
                            ("ssh-edit-port", index),
                            Icon::Edit,
                            i18n_key::PORTS_EDIT,
                            finish_edit,
                        )
                        .debug_selector(move || format!("ssh-edit-port-{index}"))
                        .when(finish_edit.is_none(), |button| {
                            let edit = rule.clone();
                            Self::navigation_button(button, cx, move |this, window, cx| {
                                this.edit_forward(Some(edit.clone()), window, cx)
                            })
                        }),
                    )
                    .child(
                        ui::icon_button_with_reason(
                            ("ssh-remove-port", index),
                            Icon::Trash,
                            i18n_key::PORTS_REMOVE,
                            finish_edit,
                        )
                        .debug_selector(move || format!("ssh-remove-port-{index}"))
                        .when(finish_edit.is_none(), |button| {
                            Self::navigation_button(button, cx, move |this, _, cx| {
                                this.forwards.retain(|rule| rule.id != id);
                                cx.notify();
                            })
                        }),
                    ),
            );
        }
        body = body.child(
            div().flex().child(
                ui::text_button_with_reason(
                    "ssh-add-port",
                    i18n_key::PORTS_ADD,
                    ButtonStyle::Neutral,
                    finish_edit,
                )
                .debug_selector(|| "ssh-add-port".into())
                .when(finish_edit.is_none(), |button| {
                    Self::navigation_button(button, cx, |this, window, cx| {
                        this.edit_forward(None, window, cx)
                    })
                }),
            ),
        );
        if let Some(editor) = &self.forward_editor {
            body = body.child(editor.clone());
        }
        if let Some(error) = &self.forward_error {
            body = body.child(
                div()
                    .text_xs()
                    .text_color(rgb(ui::colors().danger))
                    .child(error.clone()),
            );
        }
        body.into_any_element()
    }

    pub(super) fn ssh_config(
        &self,
        current_profiles: &[Profile],
        cx: &App,
    ) -> anyhow::Result<SshConfig> {
        let get = |key| self.fields.get(key, cx);
        let (host, port) = self.host_and_port(cx)?;
        let mut config = SshConfig {
            vpn: self.vpn_config(current_profiles, cx)?,
            host,
            port,
            username: get(i18n_key::WORKSPACE_USERNAME),
            auth: if self.ssh_auth == SshAuthentication::PrivateKey
                && let Some(id) = self.managed.id
            {
                AuthMethod::ManagedKey {
                    id,
                    passphrase: None,
                }
            } else if self.ssh_auth == SshAuthentication::PrivateKey {
                let text = get(i18n_key::CONNECTIONS_PRIVATE_KEY_PATH);
                // Preserve a pre-existing non-UTF-8 path when its displayed text
                // was not edited, instead of silently replacing its bytes.
                let original_path = self.original.as_ref().and_then(|p| match &p.connection {
                    Connection::Ssh(SshConfig {
                        auth: AuthMethod::PrivateKey { path, .. },
                        ..
                    }) => Some(path),
                    _ => None,
                });
                if text.is_empty()
                    && self.original.as_ref().is_some_and(|p| {
                        matches!(
                            &p.connection,
                            Connection::Ssh(SshConfig {
                                auth: AuthMethod::UnboundPrivateKey,
                                ..
                            })
                        )
                    })
                {
                    AuthMethod::UnboundPrivateKey
                } else {
                    AuthMethod::PrivateKey {
                        path: preserved_path(&text, original_path),
                        passphrase: None,
                    }
                }
            } else {
                match self.ssh_auth {
                    SshAuthentication::Agent => AuthMethod::Agent {
                        socket: (!get(i18n_key::CONNECTIONS_SSH_AGENT_SOCKET_OPTIONAL)
                            .trim()
                            .is_empty())
                        .then(|| {
                            PathBuf::from(get(i18n_key::CONNECTIONS_SSH_AGENT_SOCKET_OPTIONAL))
                        }),
                    },
                    SshAuthentication::KeyboardInteractive => AuthMethod::KeyboardInteractive,
                    _ => AuthMethod::Password { credential: None },
                }
            },
            jump_hosts: self.jump_hosts(cx)?,
            forwards: self.forwards.clone(),
            auto_forward: self.auto_forward.clone(),
            timeout_secs: parse_value(
                i18n_key::WORKSPACE_CONNECTION_TIMEOUT_SECONDS,
                &get(i18n_key::WORKSPACE_CONNECTION_TIMEOUT_SECONDS),
            )?,
            keepalive_secs: parse_value(
                i18n_key::WORKSPACE_KEEPALIVE_INTERVAL_SECONDS_0_DISABLES,
                &get(i18n_key::WORKSPACE_KEEPALIVE_INTERVAL_SECONDS_0_DISABLES),
            )?,
            keepalive_max: parse_value(
                i18n_key::WORKSPACE_KEEPALIVE_FAILURE_LIMIT,
                &get(i18n_key::WORKSPACE_KEEPALIVE_FAILURE_LIMIT),
            )?,
            shell_integration: self.shell_integration,
            production_protection: self.production_protection,
        };
        preserve_current_credential_reference(
            &mut config,
            self.credential_source_id(),
            current_profiles,
        );
        if let Some(original) = self.original.as_ref().and_then(|p| match &p.connection {
            Connection::Ssh(ssh) => Some(ssh),
            _ => None,
        }) && let Some(current) = self
            .original
            .as_ref()
            .and_then(|p| current_profiles.iter().find(|c| c.id == p.id))
            && let Connection::Ssh(current) = &current.connection
        {
            if self.forwards == original.forwards {
                config.forwards = current.forwards.clone();
            }
            if self.auto_forward == original.auto_forward {
                config.auto_forward = current.auto_forward.clone();
            }
        }
        config.validate()?;
        Ok(config)
    }

    fn choose_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.native_pending || self.ssh_auth != SshAuthentication::PrivateKey {
            return;
        }
        let Some(permit) = self.prompts.acquire() else {
            return;
        };
        let previous = self.fields.get(i18n_key::CONNECTIONS_PRIVATE_KEY_PATH, cx);
        self.native_pending = true;
        self.picker_error = None;
        let response = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr(i18n_key::CONNECTIONS_SELECT_A_PRIVATE_KEY).into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let response = response.await;
            crate::app::interaction::update_origin(&this, cx, |this, window, cx| {
                this.native_pending = false;
                cx.notify();
                if !permit.is_valid() {
                    return;
                }
                let paths = match response {
                    Ok(Ok(Some(paths))) => paths,
                    Ok(Ok(None)) => return,
                    _ => {
                        this.picker_error = Some(i18n_key::COMMON_COULD_NOT_OPEN_THE_FILE_PICKER_PLEASE_TRY_AGAIN);
                        return;
                    }
                };
                let Some(path) = paths.first() else { return };
                let Some(path) = path.to_str().filter(|path| !path.chars().any(char::is_control)) else {
                    this.picker_error = Some(i18n_key::CONNECTIONS_THE_SELECTED_PATH_CANNOT_BE_ENTERED_AS_TEXT_CHOOSE_A);
                    return;
                };
                let field = this.fields.field(i18n_key::CONNECTIONS_PRIVATE_KEY_PATH);
                if this.ssh_auth != SshAuthentication::PrivateKey || field.read(cx).value() != previous {
                    this.picker_error = Some(i18n_key::CONNECTIONS_THE_PRIVATE_KEY_PATH_CHANGED_WHILE_THE_PICKER_WAS_OPEN);
                    return;
                }
                field.update(cx, |input, cx| input.choose_value(path, window, cx));
            });
        }).detach();
        cx.notify();
    }

    fn jump_hosts(&self, cx: &App) -> anyhow::Result<Vec<rustterm::config::SshJumpHost>> {
        let parsed = rustterm::config::ssh::parse_jump_hosts(
            &self
                .fields
                .get(i18n_key::CONNECTIONS_JUMP_HOSTS_COMMA_SEPARATED, cx),
            &self.fields.get(i18n_key::WORKSPACE_USERNAME, cx),
        )?;
        let source = self.imported_jumps.as_deref().or_else(|| {
            self.original.as_ref().and_then(|p| {
                if let Connection::Ssh(ssh) = &p.connection {
                    Some(ssh.jump_hosts.as_slice())
                } else {
                    None
                }
            })
        });
        Ok(parsed
            .into_iter()
            .map(|hop| {
                source
                    .and_then(|s| {
                        s.iter().find(|old| {
                            // The form parser normalizes hosts, but OpenSSH keeps their spelling.
                            old.port == hop.port
                                && old.username == hop.username
                                && normalize_host(&old.host).is_ok_and(|host| host == hop.host)
                        })
                    })
                    .cloned()
                    .unwrap_or(hop)
            })
            .collect())
    }

    pub(super) fn ssh_body(&self, cx: &mut Context<Self>) -> AnyElement {
        column()
            .child(
                div().flex().justify_end().child(
                    ui::text_button(
                        "import-openssh",
                        i18n_key::CONNECTIONS_READ_HOST_FROM_SSH_CONFIG,
                        ButtonStyle::Neutral,
                    )
                    .tab_index(0)
                    .on_click(cx.listener(|this, _, window, cx| this.import_ssh(window, cx))),
                ),
            )
            .when_some(self.ssh_import_error.clone(), |body, error| {
                body.child(
                    div()
                        .text_color(rgb(ui::colors().danger))
                        .child(error.render()),
                )
            })
            .child(self.host_port(cx))
            .child(self.fields.selected_rows(&[i18n_key::WORKSPACE_USERNAME]))
            .child(row(
                i18n_key::COMMON_AUTHENTICATION,
                div().flex().flex_wrap().gap_1().children(
                    [
                        SshAuthentication::Password,
                        SshAuthentication::PrivateKey,
                        SshAuthentication::Agent,
                        SshAuthentication::KeyboardInteractive,
                    ]
                    .into_iter()
                    .map(|auth| {
                        let label = auth.label();
                        self.mode_button(
                            label,
                            self.ssh_auth == auth,
                            cx,
                            move |this, window, cx| {
                                if this.ssh_auth != auth {
                                    this.managed.close_actions();
                                    this.credentials.reset(cx);
                                }
                                this.ssh_auth = auth;
                                this.picker_error = None;
                                if auth == SshAuthentication::PrivateKey
                                    && this.managed.id.is_none()
                                {
                                    this.fields
                                        .field(i18n_key::CONNECTIONS_PRIVATE_KEY_PATH)
                                        .read(cx)
                                        .focus_handle()
                                        .focus(window, cx);
                                } else {
                                    this.fields
                                        .field(i18n_key::WORKSPACE_USERNAME)
                                        .read(cx)
                                        .focus_handle()
                                        .focus(window, cx);
                                }
                                cx.notify();
                            },
                        )
                    }),
                ),
            ))
            .when(self.ssh_auth == SshAuthentication::Agent, |body| {
                body.child(
                    self.fields
                        .selected_rows(&[i18n_key::CONNECTIONS_SSH_AGENT_SOCKET_OPTIONAL]),
                )
            })
            .when(
                self.ssh_auth == SshAuthentication::PrivateKey && self.managed.id.is_none(),
                |body| {
                    body.child(row(
                        i18n_key::CONNECTIONS_PRIVATE_KEY_PATH,
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(
                                div().flex_1().min_w_0().child(
                                    self.fields
                                        .field(i18n_key::CONNECTIONS_PRIVATE_KEY_PATH)
                                        .clone(),
                                ),
                            )
                            .child(
                                ui::text_button_with_reason(
                                    "choose-private-key",
                                    if self.native_pending {
                                        i18n_key::CONNECTIONS_SELECTING
                                    } else {
                                        i18n_key::COMMON_BROWSE_DIALOG
                                    },
                                    ButtonStyle::Neutral,
                                    self.native_pending.then_some(
                                        i18n_key::COMMON_FINISH_THE_CURRENT_DIALOG_FIRST,
                                    ),
                                )
                                .border_1()
                                .border_color(rgb(ui::colors().border))
                                .focus(|style| style.border_color(rgb(ui::colors().accent)))
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.choose_key(window, cx)),
                                ),
                            ),
                    ))
                },
            )
            .when(self.ssh_auth == SshAuthentication::PrivateKey, |body| {
                body.child(self.managed_key_controls(cx))
            })
            .when_some(self.picker_error, |body, error| {
                body.child(div().text_color(rgb(ui::colors().danger)).child(tr(error)))
            })
            .child(self.credential_editor(cx))
            .child(
                ui::toggle_row(
                    "ssh-production-protection",
                    tr(i18n_key::CONNECTIONS_SSH_PRODUCTION_PROTECTION),
                    Some(tr(i18n_key::CONNECTIONS_PRODUCTION_DESCRIPTION)),
                    self.production_protection,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.production_protection = !this.production_protection;
                    cx.notify();
                })),
            )
            .into_any_element()
    }

    pub(super) fn ssh_advanced(&self, cx: &mut Context<Self>) -> AnyElement {
        let enhancements_allowed =
            rustterm::session::SessionProtection::from(self.production_protection)
                .allows_enhancements();
        let integration = ui::toggle_row_enabled(
            "ssh-shell-integration",
            tr(i18n_key::CONNECTIONS_SHELL_INTEGRATION),
            Some(tr(i18n_key::CONNECTIONS_AUTOMATICALLY_INTEGRATES_BASH_ZSH_AND_FISH_WITHOUT_CHANGING_YOUR_STARTUP)),
            enhancements_allowed && self.shell_integration,
            (!enhancements_allowed).then_some(i18n_key::CONNECTIONS_PRODUCTION_BLOCKED),
        ).when(enhancements_allowed, |row| {
            row.on_click(cx.listener(|this, _, _, cx| {
                this.shell_integration = !this.shell_integration;
                cx.notify();
            }))
        });
        column()
            .gap(px(16.))
            .child(self.tunnel_picker(cx))
            .child(integration)
            .child(self.fields.selected_rows(SSH_ADVANCED))
            .child(hint(
                i18n_key::CONNECTIONS_JUMP_HOSTS_USE_SSH_AGENT_IDENTITIES_UNLESS_IMPORTED_WITH_A,
            ))
            .child(self.forward_rules(enhancements_allowed, cx))
            .into_any_element()
    }
}

fn preserve_current_credential_reference(
    current: &mut SshConfig,
    profile_id: Option<Uuid>,
    profiles: &[Profile],
) {
    // A vault operation may finish while the form is open. Read the current
    // reference at submission, never resurrect the form's stale reference.
    if let Some(Profile {
        connection: Connection::Ssh(previous),
        ..
    }) = profile_id.and_then(|id| profiles.iter().find(|profile| profile.id == id))
    {
        preserve_credential_reference(current, previous);
    }
}

fn preserve_credential_reference(current: &mut SshConfig, previous: &SshConfig) {
    // A different destination, user, method or key must never inherit a secret.
    if previous.same_auth_identity(current) {
        current.auth = previous.auth.clone();
    }
}

#[cfg(test)]
mod tests {
    use super::{preserve_credential_reference, preserve_current_credential_reference};
    use rustterm::config::{AuthMethod, Connection, CredentialRef, Profile, SshConfig, Uuid};

    #[gpui::test]
    fn pending_forward_keeps_the_saved_credential_until_identity_changes(
        app: &mut gpui::TestAppContext,
    ) {
        use crate::app::forms::ProfileForm;
        let profile = Profile::ssh(
            "Server",
            SshConfig {
                host: "host.example".into(),
                username: "user".into(),
                auth: AuthMethod::Password {
                    credential: Some(CredentialRef(Uuid::new_v4())),
                },
                ..Default::default()
            },
        );
        let (form, cx) = app.add_window_view(|_, cx| {
            ProfileForm::new(profile.into(), vec![], vec![], None, Default::default(), cx)
        });
        form.update_in(cx, |form, window, cx| {
            assert!(!form.credential_input_visible(cx));
            form.select_page(true, window, cx);
            form.edit_forward(None, window, cx);
            form.select_page(false, window, cx);
            assert!(
                !form.credential_input_visible(cx),
                "unapplied rule hid the saved credential"
            );
            form.fields
                .field(super::i18n_key::WORKSPACE_HOST)
                .update(cx, |input, cx| input.set_value("other.example", cx));
            assert!(form.credential_input_visible(cx));
        });
    }

    fn port_form(
        app: &mut gpui::TestAppContext,
    ) -> (
        gpui::Entity<crate::app::forms::ProfileForm>,
        &mut gpui::VisualTestContext,
    ) {
        use crate::app::connection_kind::ConnectionKind;
        use crate::app::forms::ProfileForm;

        let (form, cx) = app.add_window_view(|window, cx| {
            window.activate_window();
            let mut form = ProfileForm::new(
                ConnectionKind::Ssh.into(),
                vec![],
                vec![],
                None,
                Default::default(),
                cx,
            );
            form.forwards = rustterm::config::ssh::parse_forwards("D 1080").unwrap();
            form.select_page(true, window, cx);
            form
        });
        cx.simulate_resize(gpui::size(gpui::px(1040.), gpui::px(1400.)));
        cx.run_until_parked();
        (form, cx)
    }

    fn click(cx: &mut gpui::VisualTestContext, selector: &'static str) {
        let position = cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("missing {selector}"))
            .center();
        cx.simulate_click(position, Default::default());
        cx.run_until_parked();
    }

    #[gpui::test]
    fn double_clicking_remove_keeps_the_next_forwarding_rule(app: &mut gpui::TestAppContext) {
        let (form, cx) = port_form(app);
        form.update(cx, |form, cx| {
            form.forwards = rustterm::config::ssh::parse_forwards("D 1080; D 1081").unwrap();
            cx.notify();
        });
        cx.run_until_parked();
        let remove = "ssh-remove-port-0";
        let point = cx.debug_bounds(remove).unwrap().center();
        click(cx, remove);
        assert!(cx.debug_bounds(remove).unwrap().contains(&point));
        crate::app::second_click(cx, point);
        form.read_with(cx, |form, _| {
            assert_eq!(form.forwards.len(), 1, "a double click deleted both rules");
            assert_eq!(form.forwards[0].bind_port, 1081);
        });
        click(cx, remove);
        assert!(form.read_with(cx, |form, _| form.forwards.is_empty()));
    }

    #[gpui::test]
    fn port_rule_actions_wait_for_the_jump_host_paste(app: &mut gpui::TestAppContext) {
        for button in ["ssh-remove-port-0", "ssh-edit-port-0", "ssh-add-port"] {
            let (form, cx) = port_form(app);
            let jumps = form.read_with(cx, |form, _| {
                form.fields
                    .field(super::i18n_key::CONNECTIONS_JUMP_HOSTS_COMMA_SEPARATED)
                    .clone()
            });
            let copy = cx.update(|window, cx| {
                jumps.read(cx).focus_handle().focus(window, cx);
                crate::app::clipboard::SelectionBuffer::Clipboard.request(cx)
            });
            cx.simulate_keystrokes("ctrl-v");
            assert!(jumps.read_with(cx, |input, _| input.is_pasting()));
            click(cx, button);
            cx.update(|_, cx| copy.publish("alice@gateway.test".into(), cx));
            cx.run_until_parked();
            cx.update(|window, cx| {
                assert_eq!(jumps.read(cx).value(), "alice@gateway.test", "{button}");
                assert!(jumps.read(cx).focus_handle().is_focused(window));
                assert!(form.read(cx).forward_editor.is_none());
                assert_eq!(form.read(cx).forwards.len(), 1);
            });
            click(cx, button);
            form.read_with(cx, |form, _| {
                if button == "ssh-remove-port-0" {
                    assert!(form.forwards.is_empty());
                } else {
                    assert!(form.forward_editor.is_some());
                }
            });
        }
    }

    #[gpui::test]
    fn viewing_a_port_rule_does_not_dirty_the_connection(app: &mut gpui::TestAppContext) {
        let (form, cx) = port_form(app);
        let saved = form.read_with(cx, |form, cx| form.draft(cx));
        click(cx, "ssh-edit-port-0");
        form.read_with(cx, |form, cx| {
            assert!(form.forward_editor.is_some());
            assert_eq!(form.draft(cx), saved);
        });
        cx.simulate_input("New name");
        form.read_with(cx, |form, cx| assert_ne!(form.draft(cx), saved));
        cx.simulate_keystrokes("ctrl-a backspace");
        form.read_with(cx, |form, cx| assert_eq!(form.draft(cx), saved));
    }

    #[gpui::test]
    fn port_rule_cancel_keeps_the_parent_and_the_field_being_edited(
        app: &mut gpui::TestAppContext,
    ) {
        use super::i18n_key;
        let (form, cx) = port_form(app);
        click(cx, "ssh-add-port");
        let name = form.read_with(cx, |form, cx| {
            form.forward_editor.as_ref().unwrap().read(cx).inputs()[0].clone()
        });
        cx.simulate_input("Development");
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(cx.has_pending_prompt());
        cx.simulate_prompt_answer(rustterm::i18n::tr(i18n_key::WORKSPACE_KEEP_EDITING));
        cx.run_until_parked();
        cx.update(|window, cx| {
            assert!(name.read(cx).focus_handle().is_focused(window));
            assert_eq!(name.read(cx).value(), "Development");
        });
        click(cx, "port-editor-cancel");
        assert!(cx.has_pending_prompt());
        cx.simulate_prompt_answer(rustterm::i18n::tr(i18n_key::WORKSPACE_DISCARD_CHANGES));
        cx.run_until_parked();
        form.read_with(cx, |form, _| {
            assert!(form.forward_editor.is_none());
            assert_eq!(form.forwards.len(), 1);
        });
        click(cx, "ssh-add-port");
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(!cx.has_pending_prompt());
        form.read_with(cx, |form, _| assert!(form.forward_editor.is_none()));
    }

    #[gpui::test]
    fn duplicate_forward_in_profile_can_be_fixed_by_typing_the_new_port(
        app: &mut gpui::TestAppContext,
    ) {
        let (form, cx) = port_form(app);
        click(cx, "ssh-add-port");
        click(cx, "port-editor-save");
        click(cx, "ssh-add-port");
        cx.simulate_input("Reports");
        click(cx, "port-editor-save");
        form.read_with(cx, |form, _| {
            assert!(form.forward_error.is_some());
            assert_eq!(form.forwards.len(), 2);
        });

        cx.simulate_input("8081");
        click(cx, "port-editor-save");
        form.read_with(cx, |form, _| {
            assert!(form.forward_editor.is_none());
            assert_eq!(form.forwards.len(), 3);
            assert_eq!(form.forwards[2].name, "Reports");
            assert_eq!(form.forwards[2].bind_port, 8081);
        });
    }

    #[gpui::test]
    fn rejected_rule_edit_cannot_apply_the_old_value(app: &mut gpui::TestAppContext) {
        let (form, cx) = port_form(app);
        click(cx, "ssh-edit-port-0");
        let port = form.read_with(cx, |form, cx| {
            form.forward_editor.as_ref().unwrap().read(cx).inputs()[2].clone()
        });
        cx.update(|window, cx| port.read(cx).focus_handle().focus(window, cx));
        crate::app::text_input::paste_oversized_text(cx);
        click(cx, "port-editor-save");
        cx.update(|window, cx| {
            assert!(form.read(cx).forward_editor.is_some());
            assert!(port.read(cx).focus_handle().is_focused(window));
            assert!(port.read(cx).validation_message().is_some());
        });
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_input("8082");
        click(cx, "port-editor-save");
        form.read_with(cx, |form, _| assert_eq!(form.forwards[0].bind_port, 8082));
    }

    #[gpui::test]
    fn port_rule_validation_focuses_the_field_and_clears_on_correction(
        app: &mut gpui::TestAppContext,
    ) {
        let (form, cx) = port_form(app);
        click(cx, "ssh-add-port");
        let inputs = form.read_with(cx, |form, cx| {
            form.forward_editor.as_ref().unwrap().read(cx).inputs()
        });
        for (index, bad, good) in [(2, "70000", "8081"), (3, "", "localhost"), (4, "0", "8080")] {
            let input = &inputs[index];
            input.update(cx, |field, cx| field.set_value(bad, cx));
            click(cx, "port-editor-save");
            cx.update(|window, cx| {
                let field = input.read(cx);
                assert!(
                    field.focus_handle().is_focused(window),
                    "invalid field {index} must receive focus"
                );
                assert!(field.validation_message().is_some());
            });
            cx.simulate_keystrokes("ctrl-a");
            cx.simulate_input(good);
            cx.run_until_parked();
            input.read_with(cx, |field, _| assert!(field.validation_message().is_none()));
        }
        click(cx, "port-editor-save");
        form.read_with(cx, |form, _| {
            assert!(form.forward_editor.is_none());
            assert_eq!(form.forwards[1].bind_port, 8081);
        });
    }

    #[gpui::test]
    fn ssh_editor_draft_keeps_the_unapplied_forward(app: &mut gpui::TestAppContext) {
        use crate::app::port_editor::EditorEvent;
        let (form, cx) = port_form(app);
        click(cx, "ssh-add-port");
        cx.simulate_input("Preview");
        for selector in ["ssh-add-port", "ssh-edit-port-0", "ssh-remove-port-0"] {
            click(cx, selector);
            form.read_with(cx, |form, cx| {
                let editor = form.forward_editor.as_ref().unwrap().read(cx);
                assert_eq!(editor.inputs()[0].read(cx).value(), "Preview");
                assert_eq!(form.forwards.len(), 1);
            });
        }
        cx.update(|_, cx| {
            let editor = form.read(cx).forward_editor.clone().unwrap();
            editor.update(cx, |_, cx| cx.emit(EditorEvent::Cancel));
        });
        cx.run_until_parked();
        form.read_with(cx, |form, _| assert!(form.pending_forward_hint().is_none()));
        click(cx, "ssh-remove-port-0");
        form.read_with(cx, |form, _| assert!(form.forwards.is_empty()));
    }

    #[gpui::test]
    fn production_protection_preserves_auto_discovery_and_allows_manual_rules(
        app: &mut gpui::TestAppContext,
    ) {
        use crate::app::forms::profile::ProfileForm;
        use gpui::{px, size};

        let (form, cx) = app.add_window_view(|window, cx| {
            let mut config = SshConfig {
                host: "server.test".into(),
                username: "tester".into(),
                production_protection: true,
                ..Default::default()
            };
            config.auto_forward.enabled = true;
            let profile = Profile {
                vpn_profile: None,
                id: Uuid::new_v4(),
                name: "server".into(),
                group: None,
                connection: Connection::Ssh(config),
            };
            let mut form =
                ProfileForm::new(profile.into(), vec![], vec![], None, Default::default(), cx);
            form.select_page(true, window, cx);
            form
        });
        cx.simulate_resize(size(px(1040.), px(1200.)));
        cx.run_until_parked();
        let click = |cx: &mut gpui::VisualTestContext, selector| {
            let position = cx.debug_bounds(selector).unwrap().center();
            cx.simulate_click(position, Default::default());
        };
        let change_protection = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| form.update(cx, |form, cx| form.select_page(false, window, cx)));
            click(cx, "ssh-production-protection");
            cx.update(|window, cx| form.update(cx, |form, cx| form.select_page(true, window, cx)));
        };
        let saved = |cx: &mut gpui::VisualTestContext| {
            cx.update(|_, cx| form.read(cx).ssh_config(&[], cx).unwrap())
        };
        click(cx, "ssh-auto-ports");
        assert!(saved(cx).auto_forward.enabled);
        change_protection(cx);
        assert!(saved(cx).auto_forward.enabled);
        click(cx, "ssh-auto-ports");
        change_protection(cx);
        click(cx, "ssh-auto-ports");
        assert!(!saved(cx).auto_forward.enabled);
        click(cx, "ssh-add-port");
        cx.update(|_, cx| assert!(form.read(cx).forward_editor.is_some()));
    }

    #[test]
    fn credentials_follow_authentication_identity_only() {
        let reference = Some(CredentialRef(Uuid::from_u128(1)));
        let password = AuthMethod::Password { credential: None };
        let old = SshConfig {
            host: "server.test".into(),
            username: "alice".into(),
            auth: AuthMethod::Password {
                credential: reference,
            },
            ..SshConfig::default()
        };
        let mut same = SshConfig {
            auth: password.clone(),
            timeout_secs: 42,
            ..old.clone()
        };
        preserve_credential_reference(&mut same, &old);
        assert_eq!(same.auth, old.auth);
        for field in 0..3 {
            let mut changed = SshConfig {
                auth: password.clone(),
                ..old.clone()
            };
            match field {
                0 => changed.host = "another.test".into(),
                1 => changed.port = 2222,
                _ => changed.username = "bob".into(),
            }
            preserve_credential_reference(&mut changed, &old);
            assert_eq!(changed.auth, password);
        }
        let key = AuthMethod::PrivateKey {
            path: "/keys/id_ed25519".into(),
            passphrase: None,
        };
        let mut switched = SshConfig {
            auth: key.clone(),
            ..old.clone()
        };
        preserve_credential_reference(&mut switched, &old);
        assert_eq!(switched.auth, key);
        let previous_key = SshConfig {
            auth: AuthMethod::PrivateKey {
                path: "/keys/id_ed25519".into(),
                passphrase: reference,
            },
            ..old
        };
        preserve_credential_reference(&mut switched, &previous_key);
        assert_eq!(switched.auth, previous_key.auth);
        let other_key = AuthMethod::PrivateKey {
            path: "/keys/other".into(),
            passphrase: None,
        };
        switched.auth = other_key.clone();
        preserve_credential_reference(&mut switched, &previous_key);
        assert_eq!(switched.auth, other_key);
        switched.auth = password.clone();
        preserve_credential_reference(&mut switched, &previous_key);
        assert_eq!(switched.auth, password);
    }

    #[test]
    fn submitting_a_draft_uses_the_latest_credential_reference() {
        let profile_id = Uuid::from_u128(1);
        let latest_reference = Some(CredentialRef(Uuid::from_u128(3)));
        let current_ssh = SshConfig {
            host: "server.test".into(),
            username: "alice".into(),
            auth: AuthMethod::Password {
                credential: latest_reference,
            },
            ..SshConfig::default()
        };
        let profiles = vec![Profile {
            vpn_profile: None,
            id: profile_id,
            name: "server".into(),
            group: None,
            connection: Connection::Ssh(current_ssh.clone()),
        }];
        let mut draft = SshConfig {
            auth: AuthMethod::Password { credential: None },
            ..current_ssh
        };
        preserve_current_credential_reference(&mut draft, Some(profile_id), &profiles);
        assert_eq!(
            draft.auth,
            AuthMethod::Password {
                credential: latest_reference
            }
        );
        draft.auth = AuthMethod::Password { credential: None };
        preserve_current_credential_reference(&mut draft, Some(profile_id), &[]);
        assert_eq!(draft.auth, AuthMethod::Password { credential: None });
    }
}

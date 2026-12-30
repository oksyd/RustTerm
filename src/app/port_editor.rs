use super::{
    forms::{Fields, FocusRow, field_error, validation_details},
    interaction::PromptGate,
    text_input::{InputEvent, TextInput},
    ui,
};
use gpui::{
    App, Context, Entity, EventEmitter, Render, Subscription, Window, div, prelude::*, px, rgb,
};
use rustterm::{
    config::{
        ForwardKind, PortForward, Uuid,
        ssh::{AutoForwardRule, ForwardProtocol},
    },
    i18n::{messages as key, tr},
    session::DiscoveredService,
};
use std::net::IpAddr;

#[derive(Clone)]
pub enum EditorEvent {
    Save {
        rule: Box<PortForward>,
        automatic: Option<AutoForwardRule>,
    },
    Cancel,
    Changed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PortDraft {
    fields: Vec<String>,
    kind: ForwardKind,
    protocol: ForwardProtocol,
    enabled: bool,
}

enum Location {
    Profile,
    Dock { source_missing: bool },
}

pub struct PortEditor {
    id: Uuid,
    enabled: bool,
    kind: ForwardKind,
    protocol: ForwardProtocol,
    initial: (ForwardKind, ForwardProtocol, bool),
    fields: Fields,
    prompts: PromptGate,
    location: Location,
    scroll: gpui::ScrollHandle,
    automatic: Option<AutoForwardRule>,
    interfaces: Vec<(String, IpAddr)>,
    error: Option<String>,
    _subscriptions: Vec<Subscription>,
}
impl EventEmitter<EditorEvent> for PortEditor {}

pub fn local_addresses() -> Vec<(String, IpAddr)> {
    let mut addresses = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|interface| {
            let address = interface.ip();
            if address.is_loopback()
                || address.is_unspecified()
                || address.is_multicast()
                || matches!(address, IpAddr::V6(ip) if ip.is_unicast_link_local())
            {
                return None;
            }
            Some((interface.name, address))
        })
        .take(64)
        .collect::<Vec<_>>();
    addresses.sort_by(|a, b| (a.1.is_ipv6(), &a.0, a.1).cmp(&(b.1.is_ipv6(), &b.0, b.1)));
    addresses.dedup();
    addresses
}

impl PortEditor {
    pub fn new(
        rule: Option<PortForward>,
        prompts: PromptGate,
        profile_scroll: Option<gpui::ScrollHandle>,
        cx: &mut Context<Self>,
    ) -> Self {
        let rule = rule.unwrap_or(PortForward {
            id: Uuid::new_v4(),
            name: String::new(),
            protocol: ForwardProtocol::Tcp,
            kind: ForwardKind::Local,
            bind_host: "127.0.0.1".into(),
            bind_port: 8080,
            destination_host: "127.0.0.1".into(),
            destination_port: 8080,
            enabled: true,
        });
        let fields = Fields::new(
            vec![
                (key::PORTS_NAME, rule.name),
                (key::PORTS_BIND, rule.bind_host),
                (key::PORTS_LOCAL_PORT, rule.bind_port.to_string()),
                (key::PORTS_TARGET, rule.destination_host),
                (key::PORTS_TARGET_PORT, rule.destination_port.to_string()),
            ],
            cx,
        );
        let (location, scroll) = match profile_scroll {
            Some(page) => (Location::Profile, page),
            None => (
                Location::Dock {
                    source_missing: false,
                },
                gpui::ScrollHandle::new(),
            ),
        };
        let subscriptions = fields
            .inputs()
            .iter()
            .map(|input| {
                input.update(cx, |field, _| field.set_scroll_container(scroll.clone()));
                cx.subscribe(input, |this, input, event, cx| match event {
                    InputEvent::Rejected(reason) => {
                        input.update(cx, |field, cx| field.show_rejection(reason, cx))
                    }
                    InputEvent::Changed => this.changed(cx),
                    InputEvent::Submit => {}
                })
            })
            .collect();
        Self {
            id: rule.id,
            enabled: rule.enabled,
            kind: rule.kind,
            protocol: rule.protocol,
            initial: (rule.kind, rule.protocol, rule.enabled),
            fields,
            prompts,
            location,
            scroll,
            automatic: None,
            interfaces: local_addresses(),
            error: None,
            _subscriptions: subscriptions,
        }
    }

    pub fn automatic(
        service: &DiscoveredService,
        policy: Option<AutoForwardRule>,
        prompts: PromptGate,
        cx: &mut Context<Self>,
    ) -> Self {
        let policy = policy.unwrap_or(AutoForwardRule {
            service: service.identity.clone(),
            enabled: true,
            bind_address: std::net::Ipv4Addr::LOCALHOST.into(),
            local_port: None,
            last_port: None,
            protocol: ForwardProtocol::Tcp,
        });
        let mut editor = Self::new(
            Some(PortForward {
                id: Uuid::new_v4(),
                name: service.name.clone(),
                protocol: policy.protocol,
                kind: ForwardKind::Local,
                bind_host: policy.bind_address.to_string(),
                bind_port: policy.local_port.unwrap_or(service.port),
                destination_host: service.host.clone(),
                destination_port: service.port,
                enabled: policy.enabled,
            }),
            prompts,
            None,
            cx,
        );
        if policy.local_port.is_none() {
            editor
                .fields
                .field(key::PORTS_LOCAL_PORT)
                .update(cx, |input, cx| input.clear(cx));
            editor.fields.mark_saved(cx);
        }
        editor.automatic = Some(policy);
        editor
    }

    fn editable(&self, field: &str) -> bool {
        match field {
            key::PORTS_NAME => self.automatic.is_none(),
            key::PORTS_TARGET | key::PORTS_TARGET_PORT => {
                self.automatic.is_none() && self.kind != ForwardKind::Dynamic
            }
            _ => true,
        }
    }

    fn editable_inputs(&self) -> impl Iterator<Item = &Entity<TextInput>> {
        self.fields
            .0
            .iter()
            .filter(|(key, _)| self.editable(key))
            .map(|(_, input)| input)
    }

    pub fn inputs(&self) -> Vec<Entity<TextInput>> {
        self.editable_inputs().cloned().collect()
    }

    fn effective_protocol(&self) -> ForwardProtocol {
        if self.kind == ForwardKind::Dynamic {
            ForwardProtocol::Tcp
        } else {
            self.protocol
        }
    }

    pub(super) fn is_dirty(&self, cx: &App) -> bool {
        self.initial != (self.kind, self.effective_protocol(), self.enabled)
            || self.fields.any_changed(cx, |key| self.editable(key))
    }

    pub(super) fn draft(&self, cx: &App) -> Option<PortDraft> {
        self.is_dirty(cx).then(|| PortDraft {
            fields: self
                .editable_inputs()
                .map(|field| field.read(cx).value().to_owned())
                .collect(),
            kind: self.kind,
            protocol: self.effective_protocol(),
            enabled: self.enabled,
        })
    }

    pub fn initial_focus(&self, cx: &App) -> Option<gpui::FocusHandle> {
        self.editable_inputs()
            .next()
            .map(|input| input.read(cx).focus_handle())
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        if let Some(target) = self.initial_focus(cx) {
            target.focus(window, cx);
        }
    }

    pub(super) fn select_conflicting_port(
        &self,
        error: &anyhow::Error,
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some((_, message)) = validation_details(error)
            && message == key::CONNECTIONS_DUPLICATE_SSH_FORWARDING_LISTENER.into()
        {
            self.fields
                .field(key::PORTS_LOCAL_PORT)
                .update(cx, |port, cx| {
                    port.focus_handle().focus(window, cx);
                    port.select_all(cx);
                });
        }
    }

    pub fn has_pending_input(&self, cx: &App) -> bool {
        self.editable_inputs()
            .any(|input| input.read(cx).has_pending_input())
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        self.error = None;
        cx.emit(EditorEvent::Changed);
        cx.notify();
    }

    fn focus_row(&self, id: impl Into<gpui::ElementId>, row: impl IntoElement) -> FocusRow {
        FocusRow::new(id, row, self.scroll.clone())
    }

    fn field_row(&self, field: &'static str, cx: &mut Context<Self>) -> gpui::Div {
        let input = self.fields.field(field);
        let label = match (self.kind, field) {
            (ForwardKind::Remote, key::PORTS_LOCAL_PORT) => key::PORTS_REMOTE_PORT,
            (ForwardKind::Remote, key::PORTS_TARGET) => key::PORTS_LOCAL_TARGET,
            _ => field,
        };
        input.update(cx, |input, cx| input.set_placeholder(label, cx));
        ui::form_row(tr(label), input.clone())
    }

    fn option_row(cx: &Context<Self>) -> gpui::Div {
        div().flex().gap_1().capture_any_mouse_down(cx.listener(
            |this, event: &gpui::MouseDownEvent, window, cx| {
                // Changing the mode can remove the field receiving a paste or IME edit.
                if event.button == gpui::MouseButton::Left && this.has_pending_input(cx) {
                    window.prevent_default();
                    cx.stop_propagation();
                }
            },
        ))
    }

    fn choose_bind_address(&self, address: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.fields.field(key::PORTS_BIND).update(cx, |field, cx| {
            if !field.is_composing() {
                field.choose_value(address, window, cx);
            }
        });
    }

    fn source_missing(&self) -> bool {
        matches!(
            self.location,
            Location::Dock {
                source_missing: true
            }
        )
    }

    pub(super) fn set_source_missing(&mut self, missing: bool, cx: &mut Context<Self>) {
        if let Location::Dock { source_missing } = &mut self.location
            && *source_missing != missing
        {
            *source_missing = missing;
            cx.notify();
        }
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.source_missing()
            || self.prompts.is_blocked()
            || self.prompts.is_busy()
            || self.has_pending_input(cx)
        {
            return;
        }
        if self
            .editable_inputs()
            .any(|field| TextInput::focus_rejected(field, window, cx))
        {
            return;
        }
        match self.value(cx) {
            Ok((rule, automatic)) => cx.emit(EditorEvent::Save {
                rule: Box::new(rule),
                automatic,
            }),
            Err(error) => {
                if let Some((field, message)) = validation_details(&error)
                    && let Some((_, input)) = self.fields.0.iter().find(|(key, _)| *key == field)
                {
                    input.update(cx, |input, cx| {
                        input.set_validation_error(message, cx);
                        input.focus_handle().focus(window, cx);
                        if matches!(field, key::PORTS_LOCAL_PORT | key::PORTS_TARGET_PORT) {
                            input.select_all(cx);
                        }
                    });
                } else {
                    self.error = Some(error.to_string());
                }
                cx.notify();
            }
        }
    }

    pub(super) fn cancel(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_pending_input(cx) {
            return;
        }
        let Some(permit) = self.prompts.acquire() else {
            return;
        };
        if !self.is_dirty(cx) {
            cx.emit(EditorEvent::Cancel);
            return;
        }
        let previous = window.focused(cx);
        let mut choices = vec![
            tr(key::WORKSPACE_KEEP_EDITING),
            tr(key::WORKSPACE_DISCARD_CHANGES),
        ];
        if !self.source_missing() {
            choices.push(tr(key::PORTS_SAVE));
        }
        let answer = window.prompt(
            gpui::PromptLevel::Warning,
            tr(key::WORKSPACE_SAVE_YOUR_CHANGES),
            Some(tr(key::PORTS_RULE_UNSAVED)),
            &choices,
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            let answer = answer.await;
            crate::app::interaction::update_origin(&this, cx, |editor, window, cx| {
                if !permit.is_valid() {
                    return;
                }
                drop(permit);
                if answer == Ok(1) {
                    cx.emit(EditorEvent::Cancel);
                } else if answer == Ok(2) {
                    editor.save(window, cx);
                } else if let Some(focus) = previous {
                    focus.focus(window, cx);
                } else {
                    editor.focus(window, cx);
                }
            });
        })
        .detach();
    }

    fn value(&self, cx: &App) -> anyhow::Result<(PortForward, Option<AutoForwardRule>)> {
        let get = |key| self.fields.get(key, cx).trim().to_owned();
        let port = |field| {
            get(field).parse::<u16>().map_err(|_| {
                field_error(
                    field,
                    key::CONNECTIONS_A_FORWARDING_PORT_MUST_BE_BETWEEN_1_AND_65535,
                )
            })
        };
        let automatic_port = self.automatic.is_some() && get(key::PORTS_LOCAL_PORT).is_empty();
        let bind_port = if automatic_port {
            1
        } else {
            port(key::PORTS_LOCAL_PORT)?
        };
        let (destination_host, destination_port) = if self.kind == ForwardKind::Dynamic {
            (String::new(), 0)
        } else {
            (get(key::PORTS_TARGET), port(key::PORTS_TARGET_PORT)?)
        };
        let rule = PortForward {
            id: self.id,
            name: get(key::PORTS_NAME),
            protocol: self.effective_protocol(),
            kind: self.kind,
            bind_host: get(key::PORTS_BIND),
            bind_port,
            destination_host,
            destination_port,
            enabled: self.enabled,
        };
        rule.validate()?;
        let automatic = self
            .automatic
            .as_ref()
            .map(|original| {
                let address = rule
                    .bind_host
                    .parse::<IpAddr>()
                    .ok()
                    .filter(|ip| !ip.is_unspecified() && !ip.is_multicast())
                    .filter(|ip| {
                        ip.is_loopback() || self.interfaces.iter().any(|(_, addr)| addr == ip)
                    })
                    .ok_or_else(|| field_error(key::PORTS_BIND, key::PORTS_INVALID_ADDRESS))?;
                Ok::<_, anyhow::Error>(AutoForwardRule {
                    service: original.service.clone(),
                    enabled: original.enabled,
                    bind_address: address,
                    local_port: (!automatic_port).then_some(bind_port),
                    last_port: original.last_port,
                    protocol: self.protocol,
                })
            })
            .transpose()?;
        Ok((rule, automatic))
    }
}

impl Render for PortEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut body = div()
            .flex()
            .flex_col()
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" {
                    if ui::popup::command_key(event).is_some() {
                        this.cancel(window, cx);
                    }
                    window.prevent_default();
                    cx.stop_propagation();
                }
            }))
            .gap_2()
            .p_3()
            .border_1()
            .rounded_md()
            .border_color(rgb(ui::colors().border));
        if self.automatic.is_none() {
            let target_focused =
                [key::PORTS_TARGET, key::PORTS_TARGET_PORT]
                    .into_iter()
                    .any(|field| {
                        self.fields
                            .field(field)
                            .read(cx)
                            .focus_handle()
                            .is_focused(window)
                    });
            body = body.child(
                ui::text_button(
                    "port-enabled",
                    key::PORTS_ENABLED,
                    if self.enabled {
                        ui::ButtonStyle::Primary
                    } else {
                        ui::ButtonStyle::Neutral
                    },
                )
                .debug_selector(|| "port-enabled".into())
                .map(ui::preserve_input_focus)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.enabled = !this.enabled;
                    this.changed(cx);
                }))
                .map(|button| self.focus_row("port-enabled", button)),
            );
            body = body.child(
                Self::option_row(cx).flex_wrap().children(
                    [
                        (ForwardKind::Local, key::PORTS_LOCAL),
                        (ForwardKind::Remote, key::PORTS_REMOTE),
                        (ForwardKind::Dynamic, key::PORTS_DYNAMIC),
                    ]
                    .into_iter()
                    .enumerate()
                    .map(|(index, (kind, label))| {
                        ui::choice_button(("port-kind", index), label, self.kind == kind, true)
                            .debug_selector(move || label.into())
                            .when(
                                kind != ForwardKind::Dynamic || !target_focused,
                                ui::preserve_input_focus,
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.kind = kind;
                                this.changed(cx);
                            }))
                            .map(|button| self.focus_row(label, button))
                    }),
                ),
            );
        }
        if self.editable(key::PORTS_NAME) {
            body = body.child(self.field_row(key::PORTS_NAME, cx));
        } else {
            body = body.child(div().text_sm().child(format!(
                "{} · {}:{}",
                self.fields.get(key::PORTS_NAME, cx),
                self.fields.get(key::PORTS_TARGET, cx),
                self.fields.get(key::PORTS_TARGET_PORT, cx)
            )));
        }
        if self.kind != ForwardKind::Remote {
            body = body.child(
                Self::option_row(cx)
                    .flex_wrap()
                    .child(
                        ui::text_button(
                            "port-loopback",
                            key::PORTS_LOOPBACK,
                            ui::ButtonStyle::Neutral,
                        )
                        .debug_selector(|| "port-loopback".into())
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.choose_bind_address("127.0.0.1", window, cx);
                        }))
                        .map(|button| self.focus_row("port-loopback", button)),
                    )
                    .children(
                        self.interfaces
                            .iter()
                            .enumerate()
                            .map(|(index, (name, ip))| {
                                let address = ip.to_string();
                                ui::text_button_control(
                                    ("port-interface", index),
                                    format!("{name} · {ip}"),
                                    ui::ButtonStyle::Neutral,
                                    true,
                                )
                                .text_size(px(11.))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.choose_bind_address(&address, window, cx);
                                }))
                                .map(|button| self.focus_row(("port-interface", index), button))
                            }),
                    ),
            );
        }
        body = body
            .child(self.field_row(key::PORTS_BIND, cx))
            .child(self.field_row(key::PORTS_LOCAL_PORT, cx));
        if self.automatic.is_some() {
            body = body.child(
                div()
                    .text_xs()
                    .text_color(rgb(ui::colors().muted))
                    .child(tr(key::PORTS_AUTO_PORT)),
            );
        }
        if self.editable(key::PORTS_TARGET) {
            body = body
                .child(self.field_row(key::PORTS_TARGET, cx))
                .child(self.field_row(key::PORTS_TARGET_PORT, cx));
        }
        if self.kind != ForwardKind::Dynamic {
            body = body.child(
                Self::option_row(cx).map(ui::preserve_input_focus).children(
                    [
                        (ForwardProtocol::Tcp, "TCP"),
                        (ForwardProtocol::Http, "HTTP"),
                        (ForwardProtocol::Https, "HTTPS"),
                    ]
                    .into_iter()
                    .enumerate()
                    .map(|(index, (protocol, label))| {
                        ui::choice_button(
                            ("port-protocol", index),
                            label,
                            self.protocol == protocol,
                            true,
                        )
                        .debug_selector(move || label.into())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.protocol = protocol;
                            this.changed(cx);
                        }))
                        .map(|button| self.focus_row(label, button))
                    }),
                ),
            );
        }
        let fields = body.children(
            self.error
                .clone()
                .map(|error| div().text_color(rgb(ui::colors().danger)).child(error)),
        );
        let actions = ui::form_actions(self.editable_inputs(), window, cx)
            .gap_2()
            .child(
                ui::text_button_with_reason(
                    "port-editor-save",
                    key::PORTS_SAVE,
                    ui::ButtonStyle::Primary,
                    self.source_missing()
                        .then_some(key::PORTS_SOURCE_UNAVAILABLE),
                )
                .debug_selector(|| "port-editor-save".into())
                .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
            )
            .child(
                ui::text_button(
                    "port-editor-cancel",
                    key::COMMON_CANCEL,
                    ui::ButtonStyle::Neutral,
                )
                .debug_selector(|| "port-editor-cancel".into())
                .on_click(cx.listener(|this, _, window, cx| this.cancel(window, cx))),
            );
        if matches!(self.location, Location::Profile) {
            return fields.child(self.focus_row("port-editor-actions", actions));
        }
        div()
            .debug_selector(|| "port-editor-panel".into())
            .capture_any_mouse_down(cx.listener(|this, event, window, cx| {
                TextInput::preserve_paste(&this.inputs(), event, window, cx);
            }))
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(ui::scrollable(
                div()
                    .id("port-editor")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(fields),
                Some(self.scroll.clone()),
            ))
            .child(actions.flex_shrink_0().p_2().justify_end())
    }
}

#[cfg(test)]
#[gpui::test]
fn empty_forwarding_fields_follow_the_selected_direction(app: &mut gpui::TestAppContext) {
    let (editor, ref mut cx) = crate::app::test_window(app, |window, cx| {
        window.activate_window();
        let mut editor = PortEditor::new(None, PromptGate::default(), None, cx);
        editor.interfaces.clear();
        for field in [key::PORTS_LOCAL_PORT, key::PORTS_TARGET] {
            editor
                .fields
                .field(field)
                .update(cx, |input, cx| input.clear(cx));
        }
        editor
    });
    cx.simulate_resize(gpui::size(px(640.), px(720.)));
    cx.run_until_parked();
    for (mode, port, target) in [
        (
            key::PORTS_REMOTE,
            key::PORTS_REMOTE_PORT,
            key::PORTS_LOCAL_TARGET,
        ),
        (key::PORTS_LOCAL, key::PORTS_LOCAL_PORT, key::PORTS_TARGET),
    ] {
        let button = cx.debug_bounds(mode).unwrap();
        cx.simulate_click(button.center(), Default::default());
        cx.run_until_parked();
        editor.read_with(cx, |editor, cx| {
            for (field, label) in [(key::PORTS_LOCAL_PORT, port), (key::PORTS_TARGET, target)] {
                editor
                    .fields
                    .field(field)
                    .read(cx)
                    .assert_placeholder(label);
            }
        });
    }
}

#[cfg(test)]
#[gpui::test]
fn dynamic_rules_keep_a_temporary_destination_only_while_editing(app: &mut gpui::TestAppContext) {
    let original = rustterm::config::ssh::parse_forwards("D 1080")
        .unwrap()
        .remove(0);
    let (editor, ref mut cx) = crate::app::test_window(app, |window, cx| {
        window.activate_window();
        let mut editor = PortEditor::new(
            Some(original.clone()),
            PromptGate::default(),
            Some(Default::default()),
            cx,
        );
        editor.interfaces.clear();
        editor
    });
    cx.simulate_resize(gpui::size(px(640.), px(640.)));
    cx.run_until_parked();
    let click = |cx: &mut gpui::VisualTestContext, id: &'static str| {
        let button = cx.debug_bounds(id).expect(id);
        cx.simulate_click(button.center(), Default::default());
        cx.run_until_parked();
    };
    click(cx, key::PORTS_LOCAL);
    editor.update_in(cx, |editor, window, cx| {
        editor
            .fields
            .field(key::PORTS_TARGET)
            .read(cx)
            .focus_handle()
            .focus(window, cx);
    });
    let copy = cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
    cx.simulate_keystrokes("ctrl-a ctrl-v");
    click(cx, key::PORTS_DYNAMIC);
    cx.update(|_, cx| copy.publish("api.example".into(), cx));
    cx.run_until_parked();
    editor.read_with(cx, |editor, cx| {
        assert_eq!(editor.kind, ForwardKind::Local);
        assert_eq!(editor.fields.get(key::PORTS_TARGET, cx), "api.example");
    });
    click(cx, "HTTPS");
    click(cx, key::PORTS_DYNAMIC);
    cx.simulate_input("x");
    click(cx, key::PORTS_LOCAL);
    editor.read_with(cx, |editor, cx| {
        assert_eq!(editor.fields.get(key::PORTS_TARGET, cx), "api.example");
        assert_eq!(editor.protocol, ForwardProtocol::Https);
    });
    click(cx, key::PORTS_DYNAMIC);
    let mut events = cx.cx.events(&editor);
    click(cx, "port-editor-cancel");
    assert!(
        matches!(events.try_recv(), Ok(EditorEvent::Cancel)),
        "hidden edits triggered a discard prompt"
    );
    click(cx, "port-editor-save");
    let Ok(EditorEvent::Save { rule, .. }) = events.try_recv() else {
        panic!("the dynamic rule should be valid");
    };
    assert_eq!(*rule, original);
}

#[cfg(test)]
fn replace_port_after_click(
    app: &mut gpui::TestAppContext,
    field: &'static str,
    option: &'static str,
) -> PortForward {
    let (editor, ref mut cx) = crate::app::test_window(app, |window, cx| {
        window.activate_window();
        let mut editor = PortEditor::new(None, PromptGate::default(), Some(Default::default()), cx);
        editor.interfaces.clear();
        editor
            .fields
            .field(field)
            .read(cx)
            .focus_handle()
            .focus(window, cx);
        editor
    });
    cx.simulate_resize(gpui::size(px(640.), px(640.)));
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-a");
    let button = cx.debug_bounds(option).unwrap().center();
    cx.simulate_click(button, Default::default());
    cx.run_until_parked();
    cx.simulate_input("8443");
    cx.run_until_parked();
    let mut events = cx.cx.events(&editor);
    let save = cx.debug_bounds("port-editor-save").unwrap().center();
    cx.simulate_click(save, Default::default());
    cx.run_until_parked();
    let Ok(EditorEvent::Save { rule, .. }) = events.try_recv() else {
        panic!("expected a valid port rule");
    };
    *rule
}

#[cfg(test)]
#[gpui::test]
fn typing_after_a_port_error_replaces_the_invalid_digits(app: &mut gpui::TestAppContext) {
    let (editor, ref mut cx) = crate::app::test_window(app, |window, cx| {
        window.activate_window();
        PortEditor::new(None, PromptGate::default(), None, cx)
    });
    let save = |cx: &mut gpui::VisualTestContext| {
        let button = cx.debug_bounds("port-editor-save").unwrap();
        cx.simulate_click(button.center(), Default::default());
        cx.run_until_parked();
    };
    for (field, digits) in [
        (key::PORTS_LOCAL_PORT, "808"),
        (key::PORTS_TARGET_PORT, "80"),
    ] {
        editor.update_in(cx, |editor, window, cx| {
            editor
                .fields
                .field(field)
                .read(cx)
                .focus_handle()
                .focus(window, cx);
        });
        cx.simulate_keystrokes("ctrl-a 0 home");
        save(cx);
        cx.simulate_input(digits);
        cx.run_until_parked();
    }
    let mut events = cx.cx.events(&editor);
    save(cx);
    let Ok(EditorEvent::Save { rule, .. }) = events.try_recv() else {
        panic!("expected the corrected rule to save");
    };
    assert_eq!((rule.bind_port, rule.destination_port), (808, 80));
}

#[cfg(test)]
#[gpui::test]
fn keeping_a_port_draft_restores_the_selected_digits(app: &mut gpui::TestAppContext) {
    let (editor, ref mut cx) = crate::app::test_window(app, |window, cx| {
        window.activate_window();
        let editor = PortEditor::new(None, PromptGate::default(), None, cx);
        editor
            .fields
            .field(key::PORTS_LOCAL_PORT)
            .read(cx)
            .focus_handle()
            .focus(window, cx);
        editor
    });
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("8042");
    cx.simulate_keystrokes("shift-left shift-left");
    cx.run_until_parked();
    let cancel = cx.debug_bounds("port-editor-cancel").unwrap().center();
    cx.simulate_click(cancel, Default::default());
    cx.run_until_parked();
    cx.simulate_prompt_answer(tr(key::WORKSPACE_KEEP_EDITING));
    cx.run_until_parked();
    cx.simulate_keystrokes("8 0");
    cx.run_until_parked();
    editor.read_with(cx, |editor, cx| {
        assert_eq!(editor.fields.get(key::PORTS_LOCAL_PORT, cx), "8080");
    });
}

#[cfg(test)]
#[gpui::test]
fn a_held_space_cannot_save_a_port_rule_while_clicking_cancel(app: &mut gpui::TestAppContext) {
    let (editor, ref mut cx) = crate::app::test_window(app, |window, cx| {
        window.activate_window();
        PortEditor::new(None, PromptGate::default(), None, cx)
    });
    cx.update(|window, cx| {
        window.focus_prev(cx); // Cancel
        window.focus_prev(cx); // Save
    });
    let mut events = cx.cx.events(&editor);
    crate::app::interrupt_space_with_click(cx, "port-editor-cancel");
    assert!(matches!(events.try_recv(), Ok(EditorEvent::Cancel)));
    assert!(events.try_recv().is_err());
    let save = cx.debug_bounds("port-editor-save").unwrap().center();
    cx.simulate_click(save, Default::default());
    assert!(matches!(events.try_recv(), Ok(EditorEvent::Save { .. })));
}

#[cfg(test)]
#[gpui::test]
fn tab_reveals_the_port_protocol_after_the_editor_was_scrolled(app: &mut gpui::TestAppContext) {
    let (editor, ref mut cx) = crate::app::test_window(app, |window, cx| {
        window.activate_window();
        let mut editor = PortEditor::new(None, PromptGate::default(), None, cx);
        editor.interfaces.clear();
        editor
    });
    cx.simulate_resize(gpui::size(px(320.), px(220.)));
    cx.run_until_parked();
    let scroll = editor.update_in(cx, |editor, window, cx| {
        editor
            .fields
            .field(key::PORTS_TARGET_PORT)
            .read(cx)
            .focus_handle()
            .focus(window, cx);
        editor.scroll.clone()
    });
    cx.run_until_parked();
    scroll.set_offset(Default::default());
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert!(cx.debug_bounds("TCP").unwrap().top() > scroll.bounds().bottom());
    for option in ["TCP", "HTTP"] {
        cx.update(|window, cx| window.focus_next(cx));
        cx.run_until_parked();
        assert!(
            ui::fully_visible(cx.debug_bounds(option).unwrap(), scroll.bounds()),
            "{option} is offscreen"
        );
    }
    cx.simulate_keystrokes("enter");
    cx.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse("enter").unwrap(),
    });
    cx.run_until_parked();
    editor.read_with(cx, |editor, _| {
        assert_eq!(editor.protocol, ForwardProtocol::Http)
    });
}

#[cfg(test)]
#[gpui::test]
fn protocol_click_keeps_the_target_port_ready_for_replacement(app: &mut gpui::TestAppContext) {
    let rule = replace_port_after_click(app, key::PORTS_TARGET_PORT, "HTTPS");
    assert_eq!(rule.protocol, ForwardProtocol::Https);
    assert_eq!(rule.destination_port, 8443);
}

#[cfg(test)]
#[gpui::test]
fn switching_to_remote_keeps_the_selected_target_port_editable(app: &mut gpui::TestAppContext) {
    let rule = replace_port_after_click(app, key::PORTS_TARGET_PORT, key::PORTS_REMOTE);
    assert_eq!(rule.kind, ForwardKind::Remote);
    assert_eq!(rule.destination_port, 8443);
}

#[cfg(test)]
#[gpui::test]
fn switching_to_dynamic_keeps_the_selected_bind_port_editable(app: &mut gpui::TestAppContext) {
    let rule = replace_port_after_click(app, key::PORTS_LOCAL_PORT, key::PORTS_DYNAMIC);
    assert_eq!(rule.kind, ForwardKind::Dynamic);
    assert_eq!(rule.bind_port, 8443);
}

#[cfg(test)]
#[gpui::test]
fn port_dock_keeps_the_target_host_paste_when_clicking_the_next_field(
    app: &mut gpui::TestAppContext,
) {
    use gpui::EntityInputHandler;
    let (editor, ref mut cx) = crate::app::test_window(app, |window, cx| {
        window.activate_window();
        let mut editor = PortEditor::new(None, PromptGate::default(), None, cx);
        editor.interfaces.clear();
        editor
            .fields
            .field(key::PORTS_TARGET)
            .read(cx)
            .focus_handle()
            .focus(window, cx);
        editor
    });
    cx.simulate_resize(gpui::size(px(640.), px(720.)));
    cx.run_until_parked();
    let port = editor.update_in(cx, |editor, window, cx| {
        editor
            .fields
            .field(key::PORTS_TARGET_PORT)
            .update(cx, |input, cx| {
                input
                    .bounds_for_range(0..1, Default::default(), window, cx)
                    .unwrap()
                    .center()
            })
    });
    let copy = cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
    cx.simulate_keystrokes("ctrl-a ctrl-v");
    assert!(editor.read_with(cx, |editor, cx| editor.has_pending_input(cx)));
    cx.simulate_click(port, Default::default());
    cx.update(|_, cx| copy.publish("api.example".into(), cx));
    cx.run_until_parked();

    cx.simulate_click(port, Default::default());
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("8443");
    cx.run_until_parked();
    let mut events = cx.cx.events(&editor);
    let save = cx.debug_bounds("port-editor-save").unwrap().center();
    cx.simulate_click(save, Default::default());
    cx.run_until_parked();
    let Ok(EditorEvent::Save { rule, .. }) = events.try_recv() else {
        panic!("expected a valid port rule");
    };
    assert_eq!(rule.destination_port, 8443);
    assert_eq!(rule.destination_host, "api.example");
}

#[cfg(test)]
#[gpui::test]
fn choosing_a_bind_address_is_one_undoable_edit(app: &mut gpui::TestAppContext) {
    let (editor, ref mut cx) = crate::app::test_window(app, |window, cx| {
        window.activate_window();
        let mut editor = PortEditor::new(None, PromptGate::default(), Some(Default::default()), cx);
        editor.interfaces.clear();
        editor
            .fields
            .field(key::PORTS_BIND)
            .read(cx)
            .focus_handle()
            .focus(window, cx);
        editor
    });
    let bind = editor.read_with(cx, |editor, _| editor.fields.field(key::PORTS_BIND).clone());
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("127.0.0.2");
    cx.run_until_parked();
    let mut events = cx.cx.events(&editor);
    let button = cx.debug_bounds("port-loopback").unwrap();
    cx.simulate_click(button.center(), Default::default());
    cx.run_until_parked();
    bind.read_with(cx, |input, _| assert_eq!(input.value(), "127.0.0.1"));
    assert!(matches!(events.try_recv(), Ok(EditorEvent::Changed)));
    cx.simulate_keystrokes("ctrl-z");
    bind.read_with(cx, |input, _| assert_eq!(input.value(), "127.0.0.2"));
    cx.simulate_keystrokes("ctrl-shift-z");
    bind.read_with(cx, |input, _| assert_eq!(input.value(), "127.0.0.1"));
}

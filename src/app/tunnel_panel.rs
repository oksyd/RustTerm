mod render;

use super::{
    interaction::WindowState,
    port_editor::{EditorEvent, PortEditor},
    ui,
};
use gpui::{
    App, ClipboardItem, Context, Entity, FocusHandle, Render, RenderImage, Subscription, Task,
    Timer, Window, div, img, prelude::*, px, rgb,
};
use rustterm::{
    config::{
        ForwardKind, PortForward, Uuid,
        ssh::{AutoForwardRule, ForwardProtocol},
    },
    i18n::{messages as key, tr},
    session::{
        DiscoveredService, DiscoveryStatus, ForwardController, ForwardSettings, ForwardState,
        ForwardStatus,
    },
};
use std::{
    net::{IpAddr, Ipv4Addr},
    sync::Arc,
    time::Duration,
};

pub struct TunnelPanel {
    connections: Vec<(String, ForwardController)>,
    selected_connection: usize,
    controller: ForwardController,
    state: WindowState,
    statuses: Vec<ForwardStatus>,
    settings: ForwardSettings,
    discovery: DiscoveryStatus,
    editor: Option<Entity<PortEditor>>,
    editor_subscription: Option<Subscription>,
    choosing_connection: bool,
    expanded: Option<Uuid>,
    rule_cursor: Option<Uuid>,
    source_cursor: usize,
    list_focus: FocusHandle,
    scroll: gpui::ScrollHandle,
    qr: Option<(String, Arc<RenderImage>)>,
    error: Option<String>,
    focus: FocusHandle,
    _poll: Task<()>,
}
impl TunnelPanel {
    pub fn new(controller: ForwardController, state: WindowState, cx: &mut Context<Self>) -> Self {
        let statuses = controller.statuses();
        let settings = controller.settings();
        let discovery = controller.discovery();
        let poll = cx.spawn(async move |this, cx| {
            loop {
                Timer::after(Duration::from_millis(500)).await;
                if this
                    .update(cx, |this, cx| {
                        if this.state.is_locked() {
                            return;
                        }
                        let statuses = this.controller.statuses();
                        let settings = this.controller.settings();
                        let discovery = this.controller.discovery();
                        if this.statuses != statuses
                            || this.settings != settings
                            || this.discovery != discovery
                        {
                            this.set_statuses(statuses);
                            this.settings = settings;
                            this.discovery = discovery;
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
        Self {
            connections: Vec::new(),
            selected_connection: 0,
            controller,
            state,
            rule_cursor: statuses.first().map(|status| status.rule.id),
            source_cursor: 0,
            list_focus: cx.focus_handle().tab_stop(true),
            scroll: gpui::ScrollHandle::new(),
            statuses,
            settings,
            discovery,
            editor: None,
            editor_subscription: None,
            choosing_connection: false,
            expanded: None,
            qr: None,
            error: None,
            focus: cx.focus_handle(),
            _poll: poll,
        }
    }
    pub fn connections(
        connections: Vec<(String, ForwardController)>,
        state: WindowState,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut panel = Self::new(connections[0].1.clone(), state, cx);
        panel.connections = connections;
        panel
    }
    pub fn update_connections(
        &mut self,
        connections: Vec<(String, ForwardController)>,
        cx: &mut Context<Self>,
    ) {
        if self.connections.len() == connections.len()
            && self
                .connections
                .iter()
                .zip(&connections)
                .all(|(a, b)| a.0 == b.0 && a.1.same_instance(&b.1))
        {
            return;
        }
        let selected = connections
            .iter()
            .position(|(_, controller)| self.controller.same_instance(controller));
        self.source_cursor = self
            .connections
            .get(self.source_cursor)
            .and_then(|(_, old)| {
                connections
                    .iter()
                    .position(|(_, new)| new.same_instance(old))
            })
            .or(selected)
            .unwrap_or(0);
        self.connections = connections;
        if let Some(selected) = selected {
            self.selected_connection = selected;
            self.choosing_connection &= self.connections.len() > 1;
        } else {
            self.switch_connection(0);
        }
        cx.notify();
    }
    fn switch_connection(&mut self, index: usize) {
        let Some((_, controller)) = self.connections.get(index) else {
            return;
        };
        self.selected_connection = index;
        self.controller = controller.clone();
        self.settings = controller.settings();
        self.discovery = controller.discovery();
        let statuses = controller.statuses();
        self.rule_cursor = None;
        self.set_statuses(statuses);
        self.choosing_connection = false;
        self.expanded = None;
        self.editor = None;
        self.editor_subscription = None;
        self.qr = None;
        self.error = None;
    }

    fn set_statuses(&mut self, statuses: Vec<ForwardStatus>) {
        if !statuses.iter().any(|s| Some(s.rule.id) == self.rule_cursor) {
            self.rule_cursor = statuses.first().map(|s| s.rule.id);
        }
        if !statuses.iter().any(|s| Some(s.rule.id) == self.expanded) {
            self.expanded = None;
            self.qr = None;
        }
        self.statuses = statuses;
    }

    fn focus_rules(&self, window: &mut Window) {
        self.list_focus.focus(window);
        if let Some(index) = self
            .statuses
            .iter()
            .position(|s| Some(s.rule.id) == self.rule_cursor)
        {
            self.scroll.scroll_to_item(index + 1);
        }
    }

    fn toggle_rule_details(&mut self, id: Uuid, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.is_locked() || !self.statuses.iter().any(|s| s.rule.id == id) {
            return;
        }
        self.rule_cursor = Some(id);
        self.expanded = (self.expanded != Some(id)).then_some(id);
        self.qr = None;
        self.focus_rules(window);
        cx.notify();
    }

    fn list_key(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.list_focus.is_focused(window)
            || self.editor.is_some()
            || self.state.is_locked()
            || event.keystroke.modifiers.modified()
        {
            return false;
        }
        let key = event.keystroke.key.as_str();
        if matches!(key, "enter" | "return") {
            if !event.is_held {
                if self.choosing_connection {
                    self.switch_connection(self.source_cursor);
                    self.focus_rules(window);
                    cx.notify();
                } else if let Some(id) = self.rule_cursor {
                    self.toggle_rule_details(id, window, cx);
                }
            }
            return true;
        }
        let (current, len) = if self.choosing_connection {
            (Some(self.source_cursor), self.connections.len())
        } else {
            (
                self.statuses
                    .iter()
                    .position(|s| Some(s.rule.id) == self.rule_cursor),
                self.statuses.len(),
            )
        };
        let row_height = if self.choosing_connection {
            ui::metrics::ROW
        } else {
            48.
        };
        let page = (f32::from(self.scroll.bounds().size.height) / row_height) as usize;
        let Some(index) = ui::list_destination(key, current, len, page) else {
            return false;
        };
        if self.choosing_connection {
            self.source_cursor = index;
        } else {
            let id = self.statuses[index].rule.id;
            if self.rule_cursor != Some(id) {
                self.expanded = None;
                self.qr = None;
            }
            self.rule_cursor = Some(id);
        }
        self.scroll.scroll_to_item(index + 1);
        cx.notify();
        true
    }

    pub fn input_composing(&self, cx: &App) -> bool {
        self.editor
            .as_ref()
            .is_some_and(|editor| editor.read(cx).input_composing(cx))
    }
    pub fn focus(&self, window: &mut Window, cx: &App) {
        if let Some(editor) = &self.editor {
            editor.read(cx).focus(window, cx);
        } else {
            self.list_focus.focus(window);
        }
    }
    fn apply(&mut self, settings: ForwardSettings, cx: &mut Context<Self>) {
        if self.state.is_locked() {
            return;
        }
        match self.controller.configure(settings.clone()) {
            Ok(()) => {
                self.settings = settings;
                self.error = None;
            }
            Err(error) => self.error = Some(error.to_string()),
        }
        cx.notify();
    }
    fn edit(
        &mut self,
        rule: Option<PortForward>,
        service: Option<DiscoveredService>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.state.is_locked() {
            return;
        }
        let editor = cx.new(|cx| match &service {
            Some(service) => PortEditor::automatic(
                service,
                self.settings
                    .automatic
                    .services
                    .iter()
                    .find(|p| p.service == service.identity)
                    .cloned(),
                cx,
            ),
            None => PortEditor::new(rule, cx),
        });
        self.editor_subscription =
            Some(
                cx.subscribe_in(&editor, window, |this, _, event, window, cx| {
                    if this.state.is_locked() {
                        return;
                    }
                    match event {
                        EditorEvent::Save { rule, automatic } => {
                            let mut settings = this.settings.clone();
                            if let Some(policy) = automatic {
                                if let Some(old) = settings
                                    .automatic
                                    .services
                                    .iter_mut()
                                    .find(|p| p.service == policy.service)
                                {
                                    *old = policy.clone();
                                } else {
                                    settings.automatic.services.push(policy.clone());
                                }
                            } else if let Some(old) =
                                settings.rules.iter_mut().find(|old| old.id == rule.id)
                            {
                                *old = rule.as_ref().clone();
                            } else {
                                settings.rules.push(rule.as_ref().clone());
                            }
                            this.apply(settings, cx);
                            if this.error.is_none() {
                                this.editor = None;
                                this.editor_subscription = None;
                                this.focus_rules(window);
                            }
                        }
                        EditorEvent::Cancel => {
                            this.editor = None;
                            this.editor_subscription = None;
                            this.focus_rules(window);
                        }
                        EditorEvent::Changed => {}
                    }
                    cx.notify();
                }),
            );
        editor.read(cx).focus(window, cx);
        self.editor = Some(editor);
        self.qr = None;
        cx.notify();
    }
    fn toggle(&mut self, status: &ForwardStatus, cx: &mut Context<Self>) {
        if self.state.is_locked() {
            return;
        }
        let mut settings = self.settings.clone();
        if let Some(identity) = &status.service {
            if let Some(policy) = settings
                .automatic
                .services
                .iter_mut()
                .find(|p| &p.service == identity)
            {
                policy.enabled = !status.enabled;
            }
        } else if let Some(rule) = settings.rules.iter_mut().find(|r| r.id == status.rule.id) {
            rule.enabled = !status.enabled;
        }
        self.apply(settings, cx);
    }
    fn remove(&mut self, status: &ForwardStatus, cx: &mut Context<Self>) {
        let mut settings = self.settings.clone();
        if let Some(identity) = &status.service {
            // Keep an explicit disabled policy so the next discovery cannot
            // recreate a rule that the user deliberately removed.
            if let Some(policy) = settings
                .automatic
                .services
                .iter_mut()
                .find(|p| &p.service == identity)
            {
                policy.enabled = false;
            }
        } else {
            settings.rules.retain(|r| r.id != status.rule.id);
        }
        self.apply(settings, cx);
    }
    fn forward(&mut self, service: &DiscoveredService, cx: &mut Context<Self>) {
        if !self.controller.protection().allows_enhancements() {
            self.error = Some(tr(key::CONNECTIONS_PRODUCTION_BLOCKED).into());
            cx.notify();
            return;
        }
        let mut settings = self.settings.clone();
        if settings.automatic.enabled && (service.owned || service.project.is_some()) {
            if let Some(policy) = settings
                .automatic
                .services
                .iter_mut()
                .find(|p| p.service == service.identity)
            {
                policy.enabled = true;
            } else {
                settings.automatic.services.push(AutoForwardRule {
                    service: service.identity.clone(),
                    enabled: true,
                    bind_address: Ipv4Addr::LOCALHOST.into(),
                    local_port: None,
                    last_port: None,
                    protocol: ForwardProtocol::Tcp,
                });
            }
        } else {
            settings.rules.push(PortForward {
                id: Uuid::new_v4(),
                name: service.name.clone(),
                protocol: ForwardProtocol::Tcp,
                kind: ForwardKind::Local,
                bind_host: "127.0.0.1".into(),
                bind_port: service.port,
                destination_host: service.host.clone(),
                destination_port: service.port,
                enabled: true,
            });
        }
        self.apply(settings, cx);
    }
    fn project(&mut self, project: &str, cx: &mut Context<Self>) {
        if !self.controller.protection().allows_enhancements() {
            self.error = Some(tr(key::CONNECTIONS_PRODUCTION_BLOCKED).into());
            cx.notify();
            return;
        }
        let mut settings = self.settings.clone();
        let enabled = !settings.automatic.projects.iter().any(|p| p == project);
        if enabled {
            settings.automatic.enabled = true;
            settings.automatic.projects.push(project.to_owned());
        } else {
            settings.automatic.projects.retain(|p| p != project);
        }
        for policy in &mut settings.automatic.services {
            if matches!(&policy.service,rustterm::config::ssh::ServiceIdentity::Compose { project:p,.. } if p==project)
            {
                policy.enabled = enabled;
            }
        }
        self.apply(settings, cx);
        let _ = self.controller.refresh();
    }
}

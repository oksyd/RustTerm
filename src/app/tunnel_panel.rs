mod render;

use super::{
    interaction::WindowState,
    port_editor::{EditorEvent, PortEditor},
    ui,
};
use gpui::{
    App, ClipboardItem, Context, Entity, FocusHandle, Render, RenderImage, Subscription, Task,
    Window, div, img, prelude::*, px, rgb,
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

// Both lists start with a heading. Follow new or visible selections, but
// leave a list alone if the user scrolled away from its selection.
fn follow_selection(scroll: &gpui::ScrollHandle, previous: Option<usize>, index: usize) {
    if previous.is_none_or(|from| ui::row_fully_visible(scroll, from + 1)) {
        scroll.scroll_to_item(index + 1);
    }
}

fn address(status: &ForwardStatus) -> Option<(String, bool, bool)> {
    if status.rule.kind == ForwardKind::Remote {
        return None;
    }
    let mut address = status.local_address?;
    if address.ip().is_unspecified() {
        address.set_ip(match address.ip() {
            IpAddr::V4(_) => Ipv4Addr::LOCALHOST.into(),
            IpAddr::V6(_) => std::net::Ipv6Addr::LOCALHOST.into(),
        });
    }
    let scheme = if status.rule.kind == ForwardKind::Dynamic {
        None
    } else {
        match status.rule.protocol {
            ForwardProtocol::Tcp => None,
            ForwardProtocol::Http => Some("http"),
            ForwardProtocol::Https => Some("https"),
        }
    };
    Some((
        scheme.map_or_else(
            || address.to_string(),
            |scheme| format!("{scheme}://{address}"),
        ),
        scheme.is_some(),
        !address.ip().is_loopback(),
    ))
}

#[derive(Clone)]
pub(super) struct PortSource {
    pub id: Uuid,
    pub name: String,
    pub detail: Option<String>,
    pub controller: ForwardController,
}

impl PortSource {
    pub fn label(&self) -> String {
        match &self.detail {
            Some(detail) => format!("{} · {detail}", self.name),
            None => self.name.clone(),
        }
    }
}

enum RuleDetail {
    Qr(String, Arc<RenderImage>),
    Remove { rule: PortForward, epoch: u64 },
}

struct SourcePicker {
    cursor: Option<usize>,
    scroll: gpui::ScrollHandle,
}

// A panel may still show the previous status, and the editor can stay open
// across many polls. Compare only the edited rule against its opening value.
fn replace_rule<T: Clone + PartialEq>(
    rules: &mut Vec<T>,
    original: Option<&T>,
    edited: &T,
    same_id: impl Fn(&T) -> bool,
) -> bool {
    match rules.iter_mut().find(|item| same_id(item)) {
        Some(current) if Some(&*current) == original => current.clone_from(edited),
        None if original.is_none() => rules.push(edited.clone()),
        _ => return false,
    }
    true
}

pub struct TunnelPanel {
    connections: Vec<PortSource>,
    selected_connection: usize,
    controller: ForwardController,
    state: WindowState,
    statuses: Vec<ForwardStatus>,
    settings: ForwardSettings,
    discovery: DiscoveryStatus,
    editor: Option<Entity<PortEditor>>,
    editor_subscription: Option<Subscription>,
    picker: Option<SourcePicker>,
    manual_source: bool,
    expanded: Option<Uuid>,
    rule_cursor: Option<Uuid>,
    source_revision: u64,
    actions_revision: u64,
    automatic_revision: u64,
    list_focus: FocusHandle,
    rules_scroll: gpui::ScrollHandle,
    detail: Option<RuleDetail>,
    error: Option<String>,
    focus: FocusHandle,
    _poll: Task<()>,
}
impl gpui::Focusable for TunnelPanel {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor
            .as_ref()
            .and_then(|editor| editor.read(cx).initial_focus(cx))
            .unwrap_or_else(|| self.list_focus.clone())
    }
}

impl TunnelPanel {
    pub(super) fn new(
        connections: Vec<PortSource>,
        controller: ForwardController,
        state: WindowState,
        cx: &mut Context<Self>,
    ) -> Self {
        let selected_connection = connections
            .iter()
            .position(|source| source.controller.same_instance(&controller))
            .unwrap_or_default();
        let statuses = controller.statuses();
        let settings = controller.settings();
        let discovery = controller.discovery();
        let poll = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(500))
                    .await;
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
                            // An external change reverses the action of a pending press.
                            if this.settings.automatic.enabled != settings.automatic.enabled {
                                this.automatic_revision = this.automatic_revision.wrapping_add(1);
                            }
                            this.settings = settings;
                            this.set_statuses(statuses);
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
            connections,
            selected_connection,
            controller,
            state,
            rule_cursor: statuses.first().map(|status| status.rule.id),
            picker: None,
            source_revision: 0,
            actions_revision: 0,
            automatic_revision: 0,
            list_focus: cx.focus_handle().tab_stop(true),
            rules_scroll: gpui::ScrollHandle::new(),
            statuses,
            settings,
            discovery,
            editor: None,
            editor_subscription: None,
            manual_source: false,
            expanded: None,
            detail: None,
            error: None,
            focus: cx.focus_handle(),
            _poll: poll,
        }
    }
    pub(super) fn selected_source(&self) -> Option<&PortSource> {
        self.connections.get(self.selected_connection)
    }

    pub(super) fn has_editor(&self) -> bool {
        self.editor.is_some()
    }

    pub(super) fn update_connections(
        &mut self,
        connections: &[PortSource],
        preferred: Option<&ForwardController>,
        entering: bool,
        cx: &mut Context<Self>,
    ) {
        if entering && self.detail.take().is_some() {
            cx.notify();
        }
        let selected = connections
            .iter()
            .position(|source| self.controller.same_instance(&source.controller));
        if let Some(editor) = &self.editor {
            let missing = selected.is_none();
            editor.update(cx, |editor, cx| editor.set_source_missing(missing, cx));
            if missing {
                // Keep this draft bound to its original controller. Even a new
                // SSH connection with the same profile ID may target a different host.
                if !self.connections.is_empty() {
                    self.connections.clear();
                    self.error = None;
                    cx.notify();
                }
                return;
            }
        }
        let reopening = entering && self.editor.is_none();
        if reopening {
            self.picker = None;
        }
        if reopening || selected.is_none() {
            self.manual_source = false;
        }
        let requested = preferred
            .filter(|_| !self.manual_source && self.picker.is_none())
            .filter(|_| self.editor.is_none())
            .filter(|source| !self.controller.same_instance(source))
            .and_then(|source| {
                connections
                    .iter()
                    .position(|candidate| source.same_instance(&candidate.controller))
            });
        if requested.is_none()
            && self.connections.len() == connections.len()
            && self.connections.iter().zip(connections).all(|(a, b)| {
                a.name == b.name
                    && a.detail == b.detail
                    && a.controller.same_instance(&b.controller)
            })
        {
            return;
        }
        // A reconnect can replace the controller without changing a profile
        // ID. Retire pending mouse presses when the source list changes.
        self.source_revision = self.source_revision.wrapping_add(1);
        // A highlighted connection is a pending choice. If it disappears,
        // Enter must wait for the user to choose another source.
        if let Some(picker) = &mut self.picker {
            let next = picker
                .cursor
                .and_then(|index| self.connections.get(index))
                .and_then(|old| {
                    connections
                        .iter()
                        .position(|new| new.controller.same_instance(&old.controller))
                });
            if let Some(index) = next {
                follow_selection(&picker.scroll, picker.cursor, index);
            }
            picker.cursor = next;
        }
        connections.clone_into(&mut self.connections);
        if let Some(index) = requested {
            self.switch_connection(index);
        } else if let Some(selected) = selected {
            self.selected_connection = selected;
        } else {
            self.switch_connection(0);
        }
        cx.notify();
    }

    fn list_scroll(&self) -> &gpui::ScrollHandle {
        self.picker
            .as_ref()
            .map_or(&self.rules_scroll, |picker| &picker.scroll)
    }

    fn toggle_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.picker.take().is_none() {
            self.detail = None;
            let scroll = gpui::ScrollHandle::new();
            scroll.scroll_to_item(self.selected_connection + 1);
            self.picker = Some(SourcePicker {
                cursor: Some(self.selected_connection),
                scroll,
            });
        }
        self.list_focus.focus(window, cx);
        cx.notify();
    }

    fn choose_source(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.manual_source = true;
        self.picker = None;
        if index != self.selected_connection {
            self.switch_connection(index);
            self.rule_cursor = self.statuses.first().map(|status| status.rule.id);
        }
        self.list_focus.focus(window, cx);
        cx.notify();
    }

    fn switch_connection(&mut self, index: usize) {
        let Some(source) = self.connections.get(index) else {
            return;
        };
        self.selected_connection = index;
        self.controller = source.controller.clone();
        self.settings = self.controller.settings();
        self.discovery = self.controller.discovery();
        self.statuses = self.controller.statuses();
        // A background switch must not redirect Enter to another connection.
        self.rule_cursor = None;
        self.rules_scroll = gpui::ScrollHandle::new();
        self.expanded = None;
        self.editor = None;
        self.editor_subscription = None;
        self.detail = None;
        self.error = None;
    }

    fn rule_index(&self) -> Option<usize> {
        let id = self.rule_cursor?;
        self.statuses.iter().position(|s| s.rule.id == id)
    }

    fn list_position(&self) -> (Option<usize>, usize) {
        match &self.picker {
            Some(picker) => (picker.cursor, self.connections.len()),
            None => (self.rule_index(), self.statuses.len()),
        }
    }

    fn set_statuses(&mut self, statuses: Vec<ForwardStatus>) {
        self.sync_expanded_rule(&statuses);
        let previous = self.rule_index();
        self.statuses = statuses;
        if let Some(index) = self.rule_index() {
            follow_selection(&self.rules_scroll, previous, index);
        } else if let Some(id) = self.rule_cursor
            && !self.settings.rules.iter().any(|rule| rule.id == id)
        {
            // A saved rule can reach settings before the controller publishes its row.
            self.rule_cursor = None;
        }
    }

    fn sync_expanded_rule(&mut self, statuses: &[ForwardStatus]) {
        let Some(id) = self.expanded else { return };
        let current = statuses.iter().find(|s| s.rule.id == id);
        if let Some(rule) = self.pending_removal()
            && (!self.settings.rules.contains(rule)
                || current.is_none_or(|s| s.service.is_some() || s.rule != *rule))
        {
            self.detail = None;
            self.report_rule_change();
        }
        let Some(current) = current else {
            self.expanded = None;
            self.detail = None;
            return;
        };
        // The rule ID survives edits in other windows. Retire presses on the
        // old actions without losing the expanded row or its scroll position.
        if let Some(prior) = self.statuses.iter().find(|s| s.rule.id == id)
            && (prior.rule != current.rule
                || prior.enabled != current.enabled
                || prior.local_address != current.local_address
                || prior.service != current.service)
        {
            self.actions_revision = self.actions_revision.wrapping_add(1);
            if matches!(self.detail, Some(RuleDetail::Qr(..))) {
                self.detail = None;
            }
        }
    }

    fn focus_rules(&self, window: &mut Window, cx: &mut App) {
        self.list_focus.focus(window, cx);
        if let Some(index) = self.rule_index() {
            self.rules_scroll.scroll_to_item(index + 1);
        }
    }

    fn toggle_rule_details(&mut self, id: Uuid, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.is_locked() || !self.statuses.iter().any(|s| s.rule.id == id) {
            return;
        }
        self.rule_cursor = Some(id);
        self.expanded = (self.expanded != Some(id)).then_some(id);
        self.detail = None;
        self.focus_rules(window, cx);
        cx.notify();
    }

    fn copy_listener(&self, id: Uuid, cx: &mut App) {
        if !self.state.is_locked()
            && let Some(status) = self.statuses.iter().find(|s| s.rule.id == id)
            && let Some((url, _, _)) = address(status)
        {
            crate::app::clipboard::write(cx, ClipboardItem::new_string(url));
        }
    }

    fn list_key(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.list_focus.is_focused(window) || self.editor.is_some() || self.state.is_locked() {
            return false;
        }
        let modifiers = event.keystroke.modifiers;
        let copy = self.picker.is_none()
            && crate::app::clipboard::copy_shortcut(
                &event.keystroke,
                modifiers == gpui::Modifiers::secondary_key(cx),
            );
        if modifiers.modified() && !copy {
            return false;
        }
        let key = event.keystroke.key.as_str();
        let (current, len) = self.list_position();
        let scroll = self.list_scroll();
        if copy || matches!(key, "enter" | "return") {
            if !event.is_held
                && let Some(index) = current
            {
                let visible = ui::popup::ensure_selection_visible(scroll, index + 1, cx);
                if copy {
                    self.copy_listener(self.statuses[index].rule.id, cx);
                } else if visible {
                    if self.picker.is_some() {
                        self.choose_source(index, window, cx);
                    } else {
                        self.toggle_rule_details(self.statuses[index].rule.id, window, cx);
                    }
                }
            }
            return true;
        }
        let page = scroll.bottom_item().saturating_sub(scroll.top_item());
        let Some(index) = ui::list_destination(key, current, len, page) else {
            return false;
        };
        if !ui::can_move_selection(event, current) {
            return true;
        }
        scroll.scroll_to_item(index + 1);
        if let Some(picker) = &mut self.picker {
            picker.cursor = Some(index);
        } else {
            let id = self.statuses[index].rule.id;
            if self.rule_cursor != Some(id) {
                self.expanded = None;
                self.detail = None;
            }
            self.rule_cursor = Some(id);
        }
        cx.notify();
        true
    }

    pub fn has_pending_input(&self, cx: &App) -> bool {
        self.editor
            .as_ref()
            .is_some_and(|editor| editor.read(cx).has_pending_input(cx))
    }

    pub(super) fn has_unsaved_edits(&self, cx: &App) -> bool {
        self.editor.as_ref().is_some_and(|editor| {
            let editor = editor.read(cx);
            editor.has_pending_input(cx) || editor.is_dirty(cx)
        })
    }

    pub(super) fn explain_blocked_move(&mut self, cx: &mut Context<Self>) {
        self.error = Some(tr(key::PORTS_FINISH_EDIT_BEFORE_MOVE).into());
        cx.notify();
    }

    fn apply(
        &mut self,
        settings: ForwardSettings,
        cx: &mut Context<Self>,
    ) -> Option<anyhow::Error> {
        if self.state.is_locked() {
            return None;
        }
        let error = self.controller.configure(settings.clone()).err();
        if error.is_none() {
            self.settings = settings;
        }
        self.error = error.as_ref().map(ToString::to_string);
        cx.notify();
        error
    }
    fn edit(
        &mut self,
        original: Option<PortForward>,
        service: Option<DiscoveredService>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.state.is_locked() {
            return;
        }
        let policy = service.as_ref().and_then(|service| {
            self.settings
                .automatic
                .services
                .iter()
                .find(|p| p.service == service.identity)
                .cloned()
        });
        let prompts = self.state.prompts.clone();
        let editor = cx.new(|cx| match &service {
            Some(service) => PortEditor::automatic(service, policy.clone(), prompts, cx),
            None => PortEditor::new(original.clone(), prompts, None, cx),
        });
        self.editor_subscription =
            Some(
                cx.subscribe_in(&editor, window, move |this, form, event, window, cx| {
                    if this.state.is_locked() {
                        return;
                    }
                    match event {
                        EditorEvent::Save { rule, automatic } => {
                            let mut settings = this.controller.settings();
                            let saved = if let Some(edited) = automatic {
                                replace_rule(
                                    &mut settings.automatic.services,
                                    policy.as_ref(),
                                    edited,
                                    |current| current.service == edited.service,
                                )
                            } else {
                                replace_rule(
                                    &mut settings.rules,
                                    original.as_ref(),
                                    rule.as_ref(),
                                    |current| current.id == rule.id,
                                )
                            };
                            if !saved {
                                this.report_rule_change();
                                cx.notify();
                                return;
                            }
                            if let Some(error) = this.apply(settings, cx) {
                                form.update(cx, |form, cx| {
                                    form.select_conflicting_port(&error, window, cx)
                                });
                                return;
                            }
                            if original.is_none() && automatic.is_none() {
                                this.rule_cursor = Some(rule.id);
                                this.expanded = None;
                            }
                        }
                        EditorEvent::Cancel | EditorEvent::Changed => this.error = None,
                    }
                    if !matches!(event, EditorEvent::Changed) {
                        this.editor = None;
                        this.editor_subscription = None;
                        this.focus_rules(window, cx);
                    }
                    cx.notify();
                }),
            );
        editor.update(cx, |editor, cx| editor.focus(window, cx));
        self.error = None;
        self.editor = Some(editor);
        self.detail = None;
        cx.notify();
    }
    fn report_rule_change(&mut self) {
        self.error = Some(tr(key::PORTS_RULE_CHANGED).into());
    }

    fn toggle(&mut self, status: &ForwardStatus, cx: &mut Context<Self>) {
        if self.state.is_locked() {
            return;
        }
        if status.service.is_none() && !self.controller.settings().rules.contains(&status.rule) {
            self.report_rule_change();
        } else {
            self.error = self
                .controller
                .enable_rule(status.rule.id, !status.enabled)
                .err()
                .map(|error| error.to_string());
        }
        cx.notify();
    }
    pub(super) fn pending_removal(&self) -> Option<&PortForward> {
        match &self.detail {
            Some(RuleDetail::Remove { rule, epoch })
                if *epoch == self.state.prompts.lock_epoch() && self.expanded == Some(rule.id) =>
            {
                Some(rule)
            }
            _ => None,
        }
    }

    fn request_removal(&mut self, rule: &PortForward, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.is_locked() || self.expanded != Some(rule.id) {
            return;
        }
        if !self.controller.settings().rules.contains(rule) {
            self.report_rule_change();
            cx.notify();
            return;
        }
        self.error = None;
        self.detail = Some(RuleDetail::Remove {
            rule: rule.clone(),
            epoch: self.state.prompts.lock_epoch(),
        });
        self.focus_rules(window, cx);
        cx.notify();
    }

    fn finish_removal(&mut self, confirm: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(RuleDetail::Remove { rule, epoch }) = self.detail.take() else {
            return;
        };
        self.focus_rules(window, cx);
        cx.notify();
        if !confirm || self.state.is_locked() || self.state.prompts.lock_epoch() != epoch {
            return;
        }
        // A different window can edit this rule between the two clicks, even
        // before the panel receives the next controller snapshot.
        let mut settings = self.controller.settings();
        if let Some(index) = settings.rules.iter().position(|current| *current == rule) {
            settings.rules.remove(index);
            self.apply(settings, cx);
        } else {
            self.report_rule_change();
        }
    }
    fn forward(&mut self, service: &DiscoveredService, cx: &mut Context<Self>) {
        if !self.controller.protection().allows_enhancements() {
            self.error = Some(tr(key::CONNECTIONS_PRODUCTION_BLOCKED).into());
            cx.notify();
            return;
        }
        let mut settings = self.controller.settings();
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
    fn project(&mut self, project: &str, enabled: bool, cx: &mut Context<Self>) {
        if !self.controller.protection().allows_enhancements() {
            self.error = Some(tr(key::CONNECTIONS_PRODUCTION_BLOCKED).into());
            cx.notify();
            return;
        }
        let mut settings = self.controller.settings();
        if settings.automatic.projects.iter().any(|p| p == project) == enabled {
            return;
        }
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

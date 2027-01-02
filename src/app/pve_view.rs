mod actions;
mod filter;
mod inventory;
mod menus;
mod render;

use super::{interaction::WindowState, pane::PaneEvent, text_input::TextInput, ui};
use gpui::{
    App, AppContext, Context, Entity, EventEmitter, FocusHandle, PromptButton, PromptLevel,
    Subscription, Task, Window,
};
use rustterm::{
    config::{PveConfig, Secret, Uuid},
    i18n::{Message, messages as msg, tr},
    pve::{PowerAction, PveClient, PveError, Vm, VmPermissions, VmStatus},
    session::SshOptions,
};
use std::{sync::Arc, time::Duration};

pub struct PveLaunch {
    pub authentication: Option<crate::app::auth_prompt::ChallengeSender>,
    pub config: PveConfig,
    pub secret: Secret,
    pub ssh: Option<SshOptions>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Menu {
    Filters,
    Power,
    Links,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Snapshot {
    Missing,
    Current,
    Stale,
}

struct PowerTask {
    description: Message,
    _task: Task<()>,
}

#[derive(Clone)]
enum PowerIssue {
    Unconfirmed(Message),
    Failed(Message),
}

impl PowerIssue {
    fn render(&self) -> String {
        match self {
            Self::Unconfirmed(message) | Self::Failed(message) => message.render(),
        }
    }
}

impl PowerTask {
    fn description(vm: &Vm, action: PowerAction) -> Message {
        let action = Message::new(match action {
            PowerAction::Start => msg::PVE_START,
            PowerAction::Shutdown => msg::PVE_SHUTDOWN,
            PowerAction::Stop => msg::PVE_STOP,
        });
        rustterm::msg!(
            msg::PVE_GUEST_OPERATION,
            action = action,
            vm = vm.label_with_id()
        )
    }

    fn error(&self, reason: Message) -> Message {
        rustterm::msg!(
            msg::PVE_GUEST_OPERATION_ERROR,
            operation = self.description.clone(),
            reason = reason
        )
    }

    fn issue(&self, error: PveError) -> PowerIssue {
        let unconfirmed = matches!(error, PveError::Unconfirmed);
        let message = self.error(Message::from_error(error));
        if unconfirmed {
            PowerIssue::Unconfirmed(message)
        } else {
            PowerIssue::Failed(message)
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PanelLayout {
    Compact,
    Regular,
    Wide,
}

pub struct PveView {
    index: usize,
    title: String,
    config: PveConfig,
    links_editable: bool,
    focus: FocusHandle,
    inventory_focus: FocusHandle,
    menu_focus: FocusHandle,
    menu_return: Option<FocusHandle>,
    search: Entity<TextInput>,
    scroll: gpui::UniformListScrollHandle,
    window_state: WindowState,
    client: Option<Arc<PveClient>>,
    vms: Vec<Vm>,
    visible_rows: Vec<usize>,
    order: filter::Order,
    selected: Option<u32>,
    node: Option<String>,
    state: Option<VmStatus>,
    menu: Option<Menu>,
    links: Vec<(Uuid, String)>,
    snapshot: Snapshot,
    rights: Option<VmPermissions>,
    rights_error: Option<Message>,
    loading: Option<Task<()>>,
    trust: Option<Task<()>>,
    acl: Option<Task<()>>,
    power: Option<PowerTask>,
    poll: Option<Task<()>>,
    error: Option<Message>,
    pub(super) failure_card_visible: bool,
    operation_error: Option<PowerIssue>,
    visible: bool,
    layout: PanelLayout,
    show_close: bool,
    _subscriptions: Vec<Subscription>,
}
impl EventEmitter<PaneEvent> for PveView {}

impl PveView {
    pub(in crate::app) fn rehost(
        &mut self,
        state: &WindowState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.window_state = state.clone();
        self.bind_window(window, cx);
        cx.notify();
    }

    fn bind_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self._subscriptions = vec![
            cx.on_focus_in(&self.focus, window, |this, _, cx| {
                cx.emit(PaneEvent::Focused(this.index))
            }),
            cx.subscribe_in(
                &self.search,
                window,
                |this, _, event, window, cx| match event {
                    super::text_input::InputEvent::Changed => this.filter_changed(cx),
                    super::text_input::InputEvent::Submit if !this.visible_rows.is_empty() => {
                        this.inventory_focus.focus(window, cx);
                    }
                    _ => {}
                },
            ),
        ];
    }

    fn new_inventory(
        index: usize,
        title: String,
        config: PveConfig,
        window_state: WindowState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        let search = cx.new(|cx| TextInput::new(msg::PVE_SEARCH, false, cx));
        let mut view = Self {
            index,
            title,
            config,
            links_editable: true,
            focus,
            inventory_focus: cx.focus_handle().tab_stop(true),
            menu_focus: cx.focus_handle(),
            menu_return: None,
            search,
            scroll: gpui::UniformListScrollHandle::new(),
            window_state,
            client: None,
            vms: Vec::new(),
            visible_rows: Vec::new(),
            order: filter::Order::default(),
            selected: None,
            node: None,
            state: None,
            menu: None,
            links: Vec::new(),
            snapshot: Snapshot::Missing,
            rights: None,
            rights_error: None,
            loading: None,
            trust: None,
            acl: None,
            power: None,
            poll: None,
            error: None,
            failure_card_visible: false,
            operation_error: None,
            visible: true,
            layout: PanelLayout::Regular,
            show_close: false,
            _subscriptions: Vec::new(),
        };
        view.bind_window(window, cx);
        view
    }

    pub fn new(
        index: usize,
        title: String,
        launch: PveLaunch,
        window_state: WindowState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut view = Self::new_inventory(
            index,
            title,
            launch.config.clone(),
            window_state,
            window,
            cx,
        );
        let ssh = launch.ssh.map(|options| {
            let (sender, task) = ui::prompt::tunnel_trust(
                ui::prompt::SshHostContext::Pve,
                cx,
                |this: &mut Self, _, _| {
                    (this.loading.is_some() && this.client.is_none())
                        .then_some((&this.window_state, this.visible))
                },
            );
            view.trust = Some(task);
            (options, sender)
        });
        let certificates = launch.authentication.is_some().then(|| {
            ui::prompt::pve_certificate_prompt(
                ui::prompt::CertificateUse::Connection,
                |view: &Self, _| {
                    (view.loading.is_some() && view.client.is_none())
                        .then(|| (view.window_state.clone(), view.visible))
                },
                |view, challenge, cx| {
                    cx.emit(PaneEvent::PveCertificateTrusted {
                        index: view.index,
                        fingerprint: challenge.fingerprint.clone(),
                    });
                    true
                },
                cx,
            )
        });
        let connect =
            cx.background_executor()
                .spawn(rustterm::connection_progress::Progress::connecting(
                    async move {
                        if let Some(authentication) = launch.authentication {
                            PveClient::connect_with_prompts(
                                launch.config,
                                launch.secret,
                                ssh,
                                authentication,
                                certificates,
                            )
                            .await
                        } else {
                            PveClient::connect(launch.config, launch.secret, ssh).await
                        }
                    },
                ));
        view.loading = Some(cx.spawn(async move |this, cx| {
            let result = connect.await;
            let _ = this.update(cx, |this, cx| {
                this.loading = None;
                this.trust = None;
                match result {
                    Ok(client) => {
                        this.client = Some(Arc::new(client));
                        this.refresh(cx);
                        this.start_poll(cx);
                    }
                    Err(error) => this.error = Some(Message::from_error(error)),
                }
                cx.emit(PaneEvent::connection_result(this.client.is_some()));
                cx.notify();
            });
        }));
        view
    }

    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus
    }
    pub(in crate::app) fn connection_failed(&self) -> bool {
        !self.is_running() && self.error.is_some()
    }

    pub(in crate::app) fn connection_error(&self) -> Option<String> {
        self.error.as_ref().map(Message::render)
    }

    pub(in crate::app) fn is_connecting(&self) -> bool {
        self.opening_connection() && self.trust.is_none()
    }

    /// The SSH trust listener exists for the whole tunnel setup, even before any prompt.
    pub(in crate::app) fn opening_connection(&self) -> bool {
        self.loading.is_some() && self.client.is_none()
    }

    pub fn is_running(&self) -> bool {
        self.client.is_some() || self.loading.is_some()
    }
    pub fn status_text(&self) -> String {
        match &self.client {
            Some(client) => format!("Proxmox VE {}", client.server_version()),
            None if self.loading.is_some() => tr(msg::COMMON_CONNECTING_PROGRESS).into(),
            None => tr(msg::COMMON_DISCONNECTED).into(),
        }
    }
    pub fn input_composing(&self, cx: &App) -> bool {
        self.search.read(cx).is_composing()
    }
    pub fn focus_filter(&self, window: &mut Window, cx: &mut App) {
        if self.vms.is_empty() {
            self.focus.focus(window, cx);
        } else {
            self.search.read(cx).focus_handle().focus(window, cx);
        }
    }
    pub fn set_layout_width(&mut self, width: f32, cx: &mut Context<Self>) {
        let layout = if width < 620. {
            PanelLayout::Compact
        } else if width < 960. {
            PanelLayout::Regular
        } else {
            PanelLayout::Wide
        };
        if self.layout != layout {
            // The scroll bounds still describe the previous row height.
            self.keep_guest_visible();
            self.layout = layout;
            self.menu = None;
            cx.notify();
        }
    }
    fn wide_detail(&self) -> bool {
        self.layout == PanelLayout::Wide
    }
    fn compact(&self) -> bool {
        self.layout == PanelLayout::Compact
    }
    pub fn set_pane_close_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.show_close != visible {
            self.show_close = visible;
            cx.notify();
        }
    }
    pub fn set_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.visible == visible {
            return;
        }
        self.visible = visible;
        if visible {
            self.refresh(cx);
            self.start_poll(cx);
        } else {
            self.poll = None;
            self.menu = None;
        }
        cx.notify();
    }
    // A submitted task lives on the server. Carry only its notice across a
    // reconnect, never the request or the polling task.
    fn unconfirmed_operation(&self) -> Option<PowerIssue> {
        if let Some(task) = &self.power {
            return Some(task.issue(PveError::Unconfirmed));
        }
        self.operation_error
            .as_ref()
            .filter(|issue| matches!(issue, PowerIssue::Unconfirmed(_)))
            .cloned()
    }

    pub(in crate::app) fn restore_power_notice(&mut self, previous: &Self) {
        if self.config.same_auth_identity(&previous.config) {
            self.operation_error = previous.unconfirmed_operation();
        }
    }

    pub fn close(&mut self, cx: &mut Context<Self>) {
        self.trust = None;
        self.loading = None;
        self.acl = None;
        self.operation_error = self.unconfirmed_operation();
        self.power = None;
        self.poll = None;
        self.client = None;
        self.clear_inventory(cx);
        self.error = None;
        cx.emit(PaneEvent::Activity);
        cx.notify();
    }
    pub fn disconnect_or_reconnect(&mut self, cx: &mut Context<Self>) {
        if self.is_running() {
            self.close(cx);
        } else {
            cx.emit(PaneEvent::Reconnect(self.index));
        }
    }
    fn start_poll(&mut self, cx: &mut Context<Self>) {
        if self.poll.is_some() || self.client.is_none() || !self.visible {
            return;
        }
        self.poll = Some(cx.spawn(async move |view, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_secs(15))
                    .await;
                if view
                    .update(cx, |view, cx| {
                        if view.window_state.content_visible() {
                            view.refresh(cx)
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));
    }
    fn refresh(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        if self.loading.is_some() || self.power.is_some() {
            return;
        }
        let response = cx
            .background_executor()
            .spawn(async move { client.vms().await });
        self.loading = Some(cx.spawn(async move |this, cx| {
            let result = response.await;
            let _ = this.update(cx, |this, cx| {
                this.loading = None;
                this.update_inventory(result, cx);
                cx.notify();
            });
        }));
        cx.notify();
    }
    fn has_snapshot(&self) -> bool {
        self.snapshot != Snapshot::Missing
    }

    fn inventory_current(&self) -> bool {
        self.snapshot == Snapshot::Current
    }

    fn clear_inventory(&mut self, cx: &mut Context<Self>) {
        self.snapshot = Snapshot::Missing;
        self.vms.clear();
        self.rights = None;
        self.rights_error = None;
        self.acl = None;
        self.menu = None;
        self.sync_selection(cx);
    }

    fn update_inventory(&mut self, result: rustterm::pve::Result<Vec<Vm>>, cx: &mut Context<Self>) {
        match result {
            Ok(vms) => {
                self.error = None;
                self.snapshot = Snapshot::Current;
                // A status change can move a sorted guest. Respect manual scrolling away.
                let visible =
                    ui::visible_uniform_rows(&self.scroll, inventory::row_height(self.compact()));
                let follow = self
                    .selected_row()
                    .is_some_and(|row| visible.contains(&row));
                let previous = self.selected;
                self.vms = vms;
                self.sync_selection(cx);
                self.reconcile_power_menu();
                if self.selected == previous {
                    if follow && let Some(row) = self.selected_row() {
                        self.scroll
                            .scroll_to_item(row, gpui::ScrollStrategy::Nearest);
                    }
                    if self.acl.is_none() {
                        self.load_permissions(cx);
                    }
                }
            }
            Err(error) if self.has_snapshot() && transient_inventory_failure(&error) => {
                self.snapshot = Snapshot::Stale;
                self.menu = None;
                self.acl = None;
                self.rights = None;
                self.rights_error = None;
                self.error = Some(rustterm::msg!(
                    msg::PVE_INVENTORY_STALE,
                    reason = Message::from_error(error)
                ));
            }
            Err(error) => {
                if !requires_reconnect(&error) {
                    self.clear_inventory(cx);
                }
                self.report_error(error, cx);
            }
        }
    }
    fn report_error(&mut self, error: PveError, cx: &mut Context<Self>) {
        if requires_reconnect(&error) {
            self.client = None;
            self.poll = None;
            self.loading = None;
            if let Some(task) = self.power.take() {
                self.operation_error = Some(task.issue(PveError::Unconfirmed));
            }
            self.clear_inventory(cx);
            cx.emit(PaneEvent::Activity);
        }
        self.error = Some(Message::from_error(error));
    }
    fn filter_changed(&mut self, cx: &mut Context<Self>) {
        self.sync_selection(cx);
        if let Some(row) = self.selected_row() {
            self.scroll.scroll_to_item(row, gpui::ScrollStrategy::Top);
        }
    }
    fn selected_row(&self) -> Option<usize> {
        let selected = self.selected?;
        self.visible_rows
            .iter()
            .position(|&row| self.vms[row].id == selected)
    }
    fn sync_selection(&mut self, cx: &mut Context<Self>) {
        self.visible_rows = filter::visible_rows(
            &self.vms,
            self.search.read(cx).value(),
            self.node.as_deref(),
            self.state,
        );
        self.order.apply(&mut self.visible_rows, &self.vms);
        if self.selected_row().is_none() {
            self.select(self.visible_rows.first().map(|&row| self.vms[row].id), cx);
        }
        cx.notify();
    }
    fn select(&mut self, id: Option<u32>, cx: &mut Context<Self>) {
        if self.selected == id {
            return;
        }
        self.selected = id;
        self.menu = None;
        self.rights = None;
        self.rights_error = None;
        self.acl = None;
        self.load_permissions(cx);
        cx.notify();
    }
    fn permissions_pending(&self) -> bool {
        self.acl.is_some() && self.rights.is_none()
    }
    fn load_permissions(&mut self, cx: &mut Context<Self>) {
        if !self.inventory_current() {
            return;
        }
        let Some(vm) = self.selected_vm().cloned() else {
            return;
        };
        let Some(client) = self.client.clone() else {
            return;
        };
        let id = vm.id;
        let response = cx
            .background_executor()
            .spawn(async move { client.permissions(&vm).await });
        self.acl = Some(cx.spawn(async move |this, cx| {
            let result = response.await;
            let _ = this.update(cx, |this, cx| {
                if this.selected != Some(id) || !this.inventory_current() {
                    return;
                }
                this.acl = None;
                this.rights_error = None;
                match result {
                    Ok(rights) => this.rights = Some(rights),
                    Err(error) if requires_reconnect(&error) => this.report_error(error, cx),
                    Err(error) => {
                        this.rights = None;
                        this.rights_error = Some(Message::from_error(error));
                    }
                }
                this.reconcile_power_menu();
                cx.notify();
            });
        }));
    }
    fn selected_vm(&self) -> Option<&Vm> {
        self.vms.iter().find(|vm| Some(vm.id) == self.selected)
    }
    fn can_console(&self, vm: &Vm) -> bool {
        self.is_selected(vm.id)
            && self.rights.is_some_and(|rights| rights.console)
            && matches!(vm.status, VmStatus::Running | VmStatus::Paused)
    }
    pub fn console_target(&self, id: u32) -> Option<(Arc<PveClient>, Vm)> {
        let vm = self
            .selected_vm()
            .filter(|vm| vm.id == id && self.can_console(vm))?;
        Some((self.client.clone()?, vm.clone()))
    }
    pub fn sync_links(
        &mut self,
        saved: Option<&PveConfig>,
        candidates: &[(Uuid, String)],
        cx: &mut Context<Self>,
    ) {
        self.links_editable = saved.is_some();
        if let Some(config) = saved {
            self.config
                .vm_connections
                .clone_from(&config.vm_connections);
            self.links = candidates.to_vec();
        } else {
            self.config.vm_connections.clear();
            self.links.clear();
            if self.menu == Some(Menu::Links) {
                self.menu = None;
            }
        }
        cx.notify();
    }
    pub fn is_selected(&self, id: u32) -> bool {
        self.inventory_current() && self.selected == Some(id)
    }
    pub fn can_open_link(&self, id: u32) -> bool {
        self.is_selected(id)
            && self.config.vm_connection(id).is_some()
            && self
                .selected_vm()
                .is_some_and(|vm| vm.status == VmStatus::Running)
    }
    fn can_power(&self, vm: &Vm, action: PowerAction) -> bool {
        self.is_selected(vm.id)
            && self.power.is_none()
            && self.rights.is_some_and(|rights| rights.power)
            && matches!(
                (vm.status, action),
                (VmStatus::Stopped, PowerAction::Start)
                    | (VmStatus::Running, PowerAction::Shutdown | PowerAction::Stop)
                    | (VmStatus::Paused, PowerAction::Stop)
            )
    }
    fn request_power(
        &mut self,
        id: u32,
        action: PowerAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(vm) = self.selected_vm().cloned() else {
            return;
        };
        if vm.id != id
            || !self.visible
            || !self.window_state.content_visible()
            || !self.can_power(&vm, action)
        {
            return;
        }
        self.menu = None;
        if action == PowerAction::Start {
            self.execute(vm, action, cx);
            return;
        }
        let Some(permit) = self.window_state.prompts.acquire() else {
            return;
        };
        let label = vm.label_with_id();
        let (title, detail, button) = if action == PowerAction::Stop {
            (
                rustterm::trf!(msg::PVE_STOP_CONFIRM, vm = label),
                Some(tr(msg::PVE_STOP_WARNING)),
                msg::PVE_STOP,
            )
        } else {
            (
                rustterm::trf!(msg::PVE_SHUTDOWN_CONFIRM, vm = label),
                None,
                msg::PVE_SHUTDOWN,
            )
        };
        let confirm = window.prompt(
            PromptLevel::Warning,
            &title,
            detail,
            &[
                PromptButton::cancel(tr(msg::COMMON_CANCEL)),
                PromptButton::new(tr(button)),
            ],
            cx,
        );
        cx.spawn(async move |this, cx| {
            if confirm.await == Ok(1) && permit.is_valid() {
                let _ = this.update(cx, |this, cx| {
                    if this.visible
                        && this.selected_vm() == Some(&vm)
                        && this.can_power(&vm, action)
                    {
                        this.execute(vm, action, cx)
                    }
                });
            }
        })
        .detach();
        cx.notify();
    }
    fn power_feedback(&self) -> Option<String> {
        self.power.as_ref().map(|task| {
            rustterm::trf!(
                msg::PVE_GUEST_OPERATION_PENDING,
                operation = task.description.clone()
            )
        })
    }

    fn execute(&mut self, vm: Vm, action: PowerAction, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        // Discard a list request issued before this command. The post-task refresh owns the next snapshot.
        self.loading = None;
        self.operation_error = None;
        let description = PowerTask::description(&vm, action);
        let response = cx.background_executor().spawn(async move {
            let outcome = client.power(&vm, action).await;
            // Keep power controls busy until the inventory reflects the server's latest state.
            (outcome, client.vms().await)
        });
        let task = cx.spawn(async move |this, cx| {
            let (outcome, inventory) = response.await;
            let _ = this.update(cx, |this, cx| {
                let Some(task) = this.power.take() else {
                    return;
                };
                match outcome {
                    Err(error) if requires_reconnect(&error) => {
                        this.report_error(error, cx);
                        this.error = this.error.take().map(|reason| task.error(reason));
                    }
                    other => {
                        this.operation_error = other.err().map(|error| task.issue(error));
                        if this.client.is_some() {
                            this.update_inventory(inventory, cx);
                        }
                    }
                }
                cx.notify();
            });
        });
        self.power = Some(PowerTask {
            description,
            _task: task,
        });
        cx.notify();
    }
}

fn transient_inventory_failure(error: &PveError) -> bool {
    matches!(
        error,
        PveError::Network
            | PveError::Timeout
            | PveError::Gateway(_)
            | PveError::Http(408 | 429 | 500..=599)
    )
}

fn requires_reconnect(error: &PveError) -> bool {
    matches!(
        error,
        PveError::SessionExpired
            | PveError::Unauthorized
            | PveError::Certificate
            | PveError::CertificateChanged
            | PveError::CertificateName
            | PveError::CertificateDate
    )
}

#[cfg(all(test, target_os = "linux"))]
#[gpui::test]
fn filtering_moves_actions_to_a_visible_vm_and_read_only_users_get_no_power_button(
    app: &mut gpui::TestAppContext,
) {
    use gpui::{px, size};
    let (view, ref mut cx) = inventory_test_view(app);
    view.update(&mut cx.cx, |view, cx| {
        let guests = [
            (101, "linux", "pve-a", VmStatus::Running),
            (102, "win-build", "pve-b", VmStatus::Stopped),
        ]
        .into_iter()
        .map(|(id, name, node, status)| Vm {
            id,
            name: name.into(),
            node: node.into(),
            status,
            cpus: 4,
            max_memory: 1 << 30,
        })
        .collect();
        view.update_inventory(Ok(guests), cx);
    });
    cx.simulate_resize(size(px(560.), px(440.)));
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    let search = cx.debug_bounds("pve-filter").unwrap().center();
    cx.simulate_click(search, Default::default());
    cx.simulate_input("win");
    cx.update(|_, cx| assert_eq!(view.read(cx).search.read(cx).value(), "win"));
    cx.run_until_parked();
    cx.update(|_, cx| assert_eq!(view.read(cx).selected, Some(102)));
    assert!(cx.debug_bounds("pve-power").is_none());
    cx.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.rights = Some(VmPermissions {
                power: true,
                console: false,
            });
            cx.notify();
        })
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("pve-power").is_some());
    cx.simulate_input("x");
    cx.run_until_parked();
    cx.update(|_, cx| assert!(view.read(cx).selected.is_none()));
    assert!(cx.debug_bounds("pve-power").is_none());
    let clear = cx
        .debug_bounds("pve-clear-filters")
        .expect("no matches offers a reset");
    cx.simulate_click(clear.center(), Default::default());
    cx.run_until_parked();
    cx.update(|_, cx| {
        let view = view.read(cx);
        assert_eq!(view.search.read(cx).value(), "");
        assert_eq!(view.selected, Some(101));
    });
}

#[cfg(all(test, target_os = "linux"))]
#[gpui::test]
fn expired_session_or_changed_certificate_can_reconnect_from_the_toolbar_in_one_click(
    app: &mut gpui::TestAppContext,
) {
    for reason in [PveError::SessionExpired, PveError::CertificateChanged] {
        let (view, ref mut cx) = inventory_test_view(app);
        view.update(&mut cx.cx, |view, cx| {
            // A refresh may still be in flight when another request detects the disconnection.
            view.loading = Some(cx.spawn(async |_, _| std::future::pending().await));
            view.report_error(reason, cx);
        });
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        let mut events = cx.cx.events(&view);
        let button = cx.debug_bounds("pve-session-control").unwrap();
        cx.simulate_click(button.center(), Default::default());
        assert!(
            std::iter::from_fn(|| events.try_recv().ok())
                .any(|e| matches!(e, PaneEvent::Reconnect(7)))
        );
    }
}

#[cfg(all(test, target_os = "linux"))]
fn inventory_test_view(
    app: &mut gpui::TestAppContext,
) -> (Entity<PveView>, gpui::VisualTestContext) {
    crate::app::test_window(app, |window, cx| {
        let dir = tempfile::tempdir().unwrap();
        let paths = rustterm::config::AppPaths::discover(Some(dir.path().join("config"))).unwrap();
        cx.on_release(move |_, _| drop(dir)).detach();
        PveView::new_inventory(
            7,
            "Lab".into(),
            PveConfig::default(),
            WindowState::new(window, &paths),
            window,
            cx,
        )
    })
}

#[cfg(all(test, target_os = "linux"))]
#[gpui::test]
fn a_refresh_failure_keeps_the_selected_guest_until_a_new_snapshot_or_access_revocation(
    app: &mut gpui::TestAppContext,
) {
    let (view, ref mut cx) = inventory_test_view(app);
    cx.update(|_, cx| {
        view.update(cx, |view, cx| {
            let guests = [101, 102].map(|id| Vm {
                id,
                name: format!("vm-{id}"),
                node: "node".into(),
                status: VmStatus::Running,
                cpus: 2,
                max_memory: 1024,
            });
            assert!(!view.has_snapshot());
            view.update_inventory(Err(PveError::Timeout), cx);
            assert!(!view.has_snapshot());
            assert!(view.error.is_some());
            view.update_inventory(Ok(guests.to_vec()), cx);
            view.select(Some(102), cx);
            view.rights = Some(VmPermissions {
                power: true,
                console: true,
            });
            view.config.set_vm_connection(102, Some(Uuid::new_v4()));
            assert!(view.inventory_current() && view.error.is_none());
            assert!(view.can_open_link(102));
            assert!(
                view.can_power(&guests[1], PowerAction::Shutdown) && view.can_console(&guests[1])
            );
            view.update_inventory(Err(PveError::Timeout), cx);
            assert_eq!(
                view.selected_vm(),
                Some(&guests[1]),
                "a timeout must preserve the selected VM"
            );
            assert!(view.has_snapshot() && !view.inventory_current() && view.error.is_some());
            assert!(!view.can_open_link(102));
            assert!(
                !view.can_power(&guests[1], PowerAction::Shutdown) && !view.can_console(&guests[1])
            );
            view.update_inventory(Ok(guests.to_vec()), cx);
            assert_eq!(view.selected_vm(), Some(&guests[1]));
            assert!(view.inventory_current() && view.error.is_none() && view.can_open_link(102));
            assert!(
                !view.can_console(&guests[1]),
                "recovery requires rechecking permissions"
            );
            view.update_inventory(Err(PveError::Forbidden), cx);
            assert!(view.vms.is_empty() && view.selected_vm().is_none() && !view.has_snapshot());
            view.update_inventory(Ok(Vec::new()), cx);
            assert!(
                view.inventory_current() && view.error.is_none(),
                "an empty successful snapshot is authoritative"
            );
        })
    });
}

#[cfg(all(test, target_os = "linux"))]
#[gpui::test]
fn disconnect_during_power_control_keeps_the_unconfirmed_operation_until_acknowledged(
    app: &mut gpui::TestAppContext,
) {
    let (view, ref mut cx) = inventory_test_view(app);
    view.update(&mut cx.cx, |view, cx| {
        let vm = Vm {
            id: 105,
            name: "build".into(),
            node: "node".into(),
            status: VmStatus::Running,
            cpus: 2,
            max_memory: 1024,
        };
        view.loading = Some(cx.spawn(async |_, _| std::future::pending().await));
        view.power = Some(PowerTask {
            description: PowerTask::description(&vm, PowerAction::Stop),
            _task: cx.spawn(async |_, _| std::future::pending().await),
        });
        cx.notify();
    });
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    let disconnect = cx.debug_bounds("pve-session-control").unwrap().center();
    cx.simulate_click(disconnect, Default::default());
    cx.run_until_parked();
    view.read_with(cx, |view, _| {
        assert!(!view.is_running() && view.power_feedback().is_none());
        let notice = view
            .operation_error
            .as_ref()
            .expect("disconnect lost the pending task")
            .render();
        assert!(notice.contains(tr(msg::PVE_STOP)));
        assert!(notice.contains("build (VM 105)"));
        assert!(notice.contains(tr(msg::PVE_API_TASK_UNCONFIRMED)));
    });
    let mut events = cx.cx.events(&view);
    let reconnect = cx.debug_bounds("pve-session-control").unwrap().center();
    cx.simulate_click(reconnect, Default::default());
    assert!(
        std::iter::from_fn(|| events.try_recv().ok()).any(|e| matches!(e, PaneEvent::Reconnect(7)))
    );
    view.update(&mut cx.cx, |view, cx| {
        view.update_inventory(Ok(vec![]), cx);
        assert!(view.operation_error.is_some() && view.power.is_none());
    });
    cx.run_until_parked();
    let dismiss = cx
        .debug_bounds("pve-dismiss-power-notice")
        .unwrap()
        .center();
    cx.simulate_click(dismiss, Default::default());
    view.read_with(cx, |view, _| assert!(view.operation_error.is_none()));
}

#[cfg(all(test, target_os = "linux"))]
#[gpui::test]
fn reconnect_carries_only_the_warning_for_the_same_pve_identity(app: &mut gpui::TestAppContext) {
    let (previous, _) = inventory_test_view(app);
    let (current, ref mut cx) = inventory_test_view(app);
    previous.update(&mut cx.cx, |previous, cx| {
        previous.power = Some(PowerTask {
            description: rustterm::msg!(
                msg::PVE_GUEST_OPERATION,
                action = Message::new(msg::PVE_START),
                vm = "web (VM 111)"
            ),
            _task: cx.spawn(async |_, _| std::future::pending().await),
        });
        previous.close(cx);
    });
    current.update(&mut cx.cx, |current, cx| {
        let previous = previous.read(cx);
        let original = current.config.clone();
        current.config.endpoint = "https://other.example:8006".into();
        current.restore_power_notice(previous);
        assert!(current.operation_error.is_none());
        current.config = original.clone();
        current.config.auth = rustterm::config::PveAuth::Password("other@pam".into());
        current.restore_power_notice(previous);
        assert!(current.operation_error.is_none());
        current.config = original;
        current.restore_power_notice(previous);
        current.update_inventory(Ok(vec![]), cx);
        let notice = current.operation_error.as_ref().unwrap().render();
        assert!(notice.contains("web (VM 111)") && notice.contains(tr(msg::PVE_START)));
        assert!(current.power.is_none());
    });
}

#[cfg(all(test, target_os = "linux"))]
#[gpui::test]
fn switching_selection_preserves_the_identity_of_an_unconfirmed_power_command(
    app: &mut gpui::TestAppContext,
) {
    let (view, ref mut cx) = inventory_test_view(app);
    cx.update(|_, cx| {
        view.update(cx, |view, cx| {
            let guests = [101, 102].map(|id| Vm {
                id,
                name: format!("vm-{id}"),
                node: "node".into(),
                status: VmStatus::Running,
                cpus: 2,
                max_memory: 1024,
            });
            view.update_inventory(Ok(guests.to_vec()), cx);
            view.power = Some(PowerTask {
                description: PowerTask::description(&guests[0], PowerAction::Shutdown),
                _task: cx.spawn(async |_, _| std::future::pending().await),
            });
            view.select(Some(102), cx);
            let progress = view.power_feedback().expect("pending operation");
            assert!(progress.contains("vm-101") && progress.contains(tr(msg::PVE_SHUTDOWN)));
            assert!(!progress.contains("vm-102"));
            view.report_error(PveError::SessionExpired, cx);
            let failure = view
                .operation_error
                .as_ref()
                .expect("unconfirmed operation")
                .render();
            assert!(
                failure.contains("vm-101") && failure.contains(tr(msg::PVE_API_TASK_UNCONFIRMED))
            );
            assert!(!failure.contains("vm-102") && view.power_feedback().is_none());
        })
    });
}

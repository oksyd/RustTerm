use super::*;
use crate::app::{
    pve_console::PveConsoleView,
    pve_view::{PveLaunch, PveView},
};
use rustterm::config::{PveConfig, Uuid};

fn guest_kind(profile: &Profile) -> Option<&'static str> {
    match profile.connection {
        Connection::Ssh(_) => Some("SSH"),
        Connection::Rdp(_) => Some("RDP"),
        _ => None,
    }
}

impl Workspace {
    pub(in crate::app::workspace) fn add_pve(
        &mut self,
        profile: Profile,
        launch: PveLaunch,
        reconnect: Option<usize>,
        split: Option<(usize, Axis)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if reconnect.is_some_and(|id| !self.panes.contains_key(&id)) {
            return;
        }
        let id = reconnect.unwrap_or_else(|| self.id());
        let refocus = self.reconnect_focus(id, window, cx);
        let gateway = launch
            .config
            .ssh_profile
            .and_then(|id| self.config.profiles.iter().find(|p| p.id == id))
            .map(|p| (p.id, p.connection.clone()));
        let view = cx.new(|cx| {
            PveView::new(
                id,
                profile.name.clone(),
                launch,
                self.window_state.clone(),
                window,
                cx,
            )
        });
        view.update(cx, |view, _| view.gateway = gateway);
        let subscription = cx.subscribe_in(&view, window, |this, _, event, window, cx| {
            this.pane_event(event, window, cx)
        });
        if let Some(previous) = self.panes.insert(id, Pane::Pve(view)) {
            previous.close(cx);
        }
        self.subscriptions.insert(id, subscription);
        if reconnect.is_some() {
            self.finish_reconnect(id, profile, refocus, window, cx);
        } else {
            self.place_pane(id, profile, split, window, cx);
        }
        self.refresh_pve_links(cx);
    }
    pub(super) fn open_pve_console(
        &mut self,
        index: usize,
        vm_id: u32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(Pane::Pve(view)) = self.panes.get(&index) else {
            return;
        };
        let Some((client, vm)) = view.read(cx).console_target(vm_id) else {
            return;
        };
        let opened = self.panes.iter().find_map(|(&id, pane)| {
            let Pane::PveConsole(view) = pane else {
                return None;
            };
            let console = view.read(cx);
            (console.is_running() && console.matches_target(&client, vm_id)).then_some(id)
        });
        if let Some(id) = opened {
            self.focus_pane(id, window, cx);
            return;
        }
        let id = self.id();
        let title = format!("{} · {}", vm.label_with_id(), tr(i18n_key::PVE_CONSOLE));
        let view =
            cx.new(|cx| PveConsoleView::new(id, client, vm, self.window_state.clone(), window, cx));
        let sub = cx.subscribe_in(&view, window, |this, _, event, window, cx| {
            this.pane_event(event, window, cx)
        });
        self.subscriptions.insert(id, sub);
        self.panes.insert(id, Pane::PveConsole(view));
        let tab_id = self.id();
        self.tabs.push(Tab {
            id: tab_id,
            title,
            pinned: false,
            layout: PaneNode::Leaf(id),
            focused: id,
        });
        self.zoomed = None;
        self.focused = id;
        self.set_active(self.tabs.len() - 1, window, cx);
    }
    fn guest_profiles(&self) -> Vec<(Uuid, String)> {
        let mut profiles: Vec<_> = self
            .config
            .profiles
            .iter()
            .filter_map(|p| Some((p.id, format!("{} · {}", guest_kind(p)?, p.name))))
            .collect();
        profiles.sort_unstable_by(|a, b| a.1.cmp(&b.1));
        profiles
    }
    pub(in crate::app::workspace) fn refresh_pve_links(&self, cx: &mut Context<Self>) {
        let mut candidates = None;
        for (index, pane) in &self.panes {
            let Pane::Pve(view) = pane else { continue };
            let saved = self.saved_pve(*index, cx).map(|(_, pve)| pve);
            let links = candidates.get_or_insert_with(|| self.guest_profiles());
            view.update(cx, |view, cx| view.sync_links(saved, links, cx));
        }
    }
    fn saved_pve(&self, index: usize, cx: &App) -> Option<(Uuid, &PveConfig)> {
        let Pane::Pve(view) = self.panes.get(&index)? else {
            return None;
        };
        if !super::super::connections::route_matches(
            view.read(cx).gateway.as_ref(),
            &self.config.profiles,
        ) {
            return None;
        }
        let original = self.pane_profiles.get(&index)?;
        let Connection::Pve(before) = &original.connection else {
            return None;
        };
        let profile = self.config.profiles.iter().find(|p| p.id == original.id)?;
        let Connection::Pve(now) = &profile.connection else {
            return None;
        };
        now.same_auth_identity(before).then_some((profile.id, now))
    }
    pub(super) fn set_pve_link(
        &mut self,
        index: usize,
        id: u32,
        target: Option<Uuid>,
        cx: &mut Context<Self>,
    ) {
        let Some((profile_id, _)) = self.saved_pve(index, cx) else {
            return;
        };
        if target.is_some_and(|t| {
            !self
                .config
                .profiles
                .iter()
                .any(|p| p.id == t && guest_kind(p).is_some())
        }) {
            return;
        }
        let Some(Pane::Pve(view)) = self.panes.get(&index) else {
            return;
        };
        if !view.read(cx).is_selected(id) {
            return;
        }
        let Some(profile) = self.config.profiles.iter_mut().find(|p| p.id == profile_id) else {
            return;
        };
        if let Connection::Pve(config) = &mut profile.connection {
            config.set_vm_connection(id, target);
        }
        self.refresh_pve_links(cx);
        self.save(cx);
    }
    pub(super) fn open_pve_link(
        &mut self,
        index: usize,
        id: u32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !matches!(self.panes.get(&index), Some(Pane::Pve(view)) if view.read(cx).can_open_link(id))
        {
            return;
        }
        let Some((_, config)) = self.saved_pve(index, cx) else {
            return;
        };
        if let Some(profile) = config
            .vm_connection(id)
            .and_then(|id| {
                self.config
                    .profiles
                    .iter()
                    .find(|p| p.id == id && guest_kind(p).is_some())
            })
            .cloned()
        {
            self.open_or_focus_profile(profile, window, cx);
        }
    }
}

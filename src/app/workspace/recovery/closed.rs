//! Keep only restorable positions in memory. A closed tab owns no live sessions.
use super::*;
use crate::app::workspace::{
    connection_kind::ConnectionKind, panes::ProfileOpen, tab_windows::insert_tab,
};

const CLOSED_TAB_LIMIT: usize = 12;

pub(super) struct ClosedTab {
    id: usize,
    window: gpui::WindowId,
    kind: Option<ConnectionKind>,
    // Adjacent tabs can close together and reopen in a different order.
    following: Vec<usize>,
    tab: SavedTab,
    panes: Vec<PanePosition>,
}

impl Workspace {
    fn closed_tab(
        &self,
        window: gpui::WindowId,
        tab: &Tab,
        order: &[usize],
        cx: &gpui::App,
    ) -> Option<ClosedTab> {
        // A local launch command must never be replayed by reopening its tab.
        if tab.layout.pane_ids().any(|id| {
            matches!(self.pane_profiles.get(&id).map(|p| &p.connection),
                Some(Connection::Local(local)) if !local.args.is_empty())
        }) {
            return None;
        }
        let (positions, panes) =
            self.snapshot_positions(tab.layout.pane_ids(), &self.config.profiles, cx);
        // A split with an ephemeral console cannot be restored as a whole.
        if panes.len() != tab.layout.pane_ids().count() {
            return None;
        }
        Some(ClosedTab {
            id: tab.id,
            window,
            kind: self
                .pane_profiles
                .get(&tab.focused)
                .map(|p| ConnectionKind::of(&p.connection)),
            following: order[order.iter().position(|id| *id == tab.id)? + 1..].to_vec(),
            tab: tab.saved(&positions)?,
            panes,
        })
    }

    pub(in crate::app::workspace) fn remember_closed_tabs(
        &mut self,
        window: gpui::WindowId,
        closing: &[usize],
        cx: &gpui::App,
    ) {
        let Some(host) = self.host_by_id(window) else {
            return;
        };
        // Reinsert the at most twelve still-closed neighbours into the ordering
        // before taking another snapshot. They can reopen in any order.
        let mut order: Vec<_> = host.tabs.iter().map(|tab| tab.id).collect();
        for entry in self
            .recovery
            .closed
            .iter()
            .rev()
            .filter(|entry| entry.window == window)
        {
            let index = entry
                .following
                .iter()
                .find_map(|id| order.iter().position(|next| next == id))
                .unwrap_or(order.len());
            order.insert(index, entry.id);
        }
        let mut tabs: Vec<_> = host
            .tabs
            .iter()
            .filter(|tab| tab.layout.pane_ids().all(|id| closing.contains(&id)))
            .filter_map(|tab| self.closed_tab(window, tab, &order, cx))
            .collect();
        if let Some(selected) = host.selected() {
            tabs.sort_by_key(|entry| entry.id == selected.id);
        }
        self.recovery.closed.extend(tabs);
        while self.recovery.closed.len() > CLOSED_TAB_LIMIT {
            self.recovery.closed.pop_front();
        }
    }

    pub(in crate::app::workspace) fn last_closed_tab(&self) -> Option<(usize, &str)> {
        self.recovery
            .closed
            .back()
            .map(|entry| (entry.id, entry.tab.title.as_str()))
    }

    pub(in crate::app::workspace) fn recent_tabs(
        &self,
    ) -> impl ExactSizeIterator<Item = (usize, String)> + '_ {
        self.recovery.closed.iter().rev().map(|entry| {
            let title = &entry.tab.title;
            let caption = if entry.panes.len() > 1 {
                let split =
                    rustterm::trf!(i18n_key::WORKSPACE_CLOSED_SPLIT, count = entry.panes.len());
                format!("{title} · {split}")
            } else if let Some(kind) = entry.kind {
                format!("{title} · {}", kind.label())
            } else {
                title.clone()
            };
            (entry.id, caption)
        })
    }

    pub(in crate::app::workspace) fn reopen_closed_tab(
        &mut self,
        id: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.closing
            || self.lock_screen.locked
            || self.modal_in(window).is_some()
            || self.host_state(window).prompts.is_busy()
            || self.input_composing(window, cx)
        {
            return;
        }
        let Some((index, entry)) = self
            .recovery
            .closed
            .iter()
            .enumerate()
            .find(|(_, entry)| entry.id == id)
        else {
            return;
        };
        // Resolve the entire tree before allocating any view or loading credentials.
        let Some(profiles) = entry
            .panes
            .iter()
            .map(|position| profile_at_position(position, &self.config.profiles))
            .collect::<Option<Vec<_>>>()
        else {
            self.recovery.closed.remove(index);
            self.notices.report_in(
                window,
                NoticeSource::Workspace,
                i18n_key::WORKSPACE_CLOSED_TAB_UNAVAILABLE.into(),
            );
            cx.notify();
            return;
        };
        if let [profile] = profiles.as_slice()
            && !matches!(
                profile.connection,
                Connection::Ssh(_) | Connection::Local(_)
            )
            && let action @ (ProfileOpen::Focus(_) | ProfileOpen::Authenticate(_)) =
                self.profile_open_action(profile, window, cx)
        {
            if self.apply_profile_open(profile.clone(), action, window, cx) {
                self.recovery.closed.remove(index);
            }
            return;
        }
        if self.can_add_panes(profiles.len(), window, cx)
            && let Some(entry) = self.recovery.closed.remove(index)
        {
            self.restore_closed_tab(entry, profiles, window, cx);
        }
    }

    fn restore_closed_tab(
        &mut self,
        entry: ClosedTab,
        profiles: Vec<Profile>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ids: Vec<_> = profiles.iter().map(|_| self.id()).collect();
        let mapping = ids.iter().copied().enumerate().collect();
        let Some(tab) = self.rebuild_tab(entry.tab, &mapping) else {
            return;
        };
        for ((&id, profile), position) in ids.iter().zip(profiles).zip(entry.panes) {
            self.install_pending(id, profile, position, cx);
        }
        // The reopened tab has a fresh identity. Keep it as a placement anchor
        // for earlier tabs without reusing any old menu or pane event targets.
        for closed in &mut self.recovery.closed {
            if let Some(anchor) = closed
                .following
                .iter_mut()
                .find(|anchor| **anchor == entry.id)
            {
                *anchor = tab.id;
            }
        }
        let host = self.host_mut(window);
        host.zoomed = None;
        let before = entry
            .following
            .into_iter()
            .find(|id| host.tabs.iter().any(|tab| tab.id == *id));
        let index = insert_tab(&mut host.tabs, tab, before);
        self.set_active(index, window, cx);
        self.enqueue_restore(ids, cx);
        self.mark_workspace_dirty(cx);
    }
}

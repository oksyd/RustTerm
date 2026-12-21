//! Keep only restorable positions in memory. A closed tab owns no live sessions.
use super::*;
use crate::app::workspace::{
    connection_kind::ConnectionKind, panes::ProfileOpen, tab_windows::insert_tab,
    targets::TargetChange,
};

const CLOSED_TAB_LIMIT: usize = 12;

pub(super) struct ClosedTab {
    id: usize,
    window: gpui::WindowId,
    kind: Option<ConnectionKind>,
    // The live SSH label belongs to history. Keep the saved title for reopening.
    display_title: String,
    // Adjacent tabs can close together and reopen in a different order.
    following: Vec<usize>,
    tab: SavedTab,
    panes: Vec<PanePosition>,
    skipped: SkippedPanes,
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
        // Never retain an obsolete target. Count stale positions for the confirmation,
        // but continue to exclude splits containing ephemeral consoles.
        let mut skipped = SkippedPanes::default();
        for id in tab
            .layout
            .pane_ids()
            .filter(|id| !positions.contains_key(id))
        {
            match self.pane_profiles.change(id, &self.config.profiles)? {
                TargetChange::Deleted => skipped.missing += 1,
                TargetChange::Edited => skipped.changed += 1,
            }
        }
        let profile = self.pane_profiles.get(&tab.focused);
        Some(ClosedTab {
            id: tab.id,
            window,
            kind: profile.map(|p| ConnectionKind::of(&p.connection)),
            display_title: match profile {
                Some(p) if self.session_names.contains(tab.focused) => {
                    self.session_names.name(tab.focused, &p.name)
                }
                _ => tab.title.clone(),
            },
            following: order[order.iter().position(|id| *id == tab.id)? + 1..].to_vec(),
            tab: tab.saved(&positions)?,
            panes,
            skipped,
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
            .map(|entry| (entry.id, entry.display_title.as_str()))
    }

    pub(in crate::app::workspace) fn recent_tabs(
        &self,
    ) -> impl ExactSizeIterator<Item = (usize, String)> + '_ {
        self.recovery.closed.iter().rev().map(|entry| {
            let title = &entry.display_title;
            let count = entry.panes.len() + entry.skipped.missing + entry.skipped.changed;
            let caption = if count > 1 {
                let split = rustterm::trf!(i18n_key::WORKSPACE_CLOSED_SPLIT, count = count);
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
        self.reopen_with_consent(id, None, window, cx);
    }

    fn reopen_with_consent(
        &mut self,
        id: usize,
        approved: Option<&[usize]>,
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
        // Keep the original indices even if the first leaf of a split has disappeared.
        let mut skipped = entry.skipped;
        let panes = skipped.resolve(entry.panes.iter().cloned(), &self.config.profiles);
        if let Some(approved) = approved {
            if !panes.iter().map(|p| p.index).eq(approved.iter().copied()) {
                self.notices.report_in(
                    window,
                    NoticeSource::Workspace,
                    i18n_key::WORKSPACE_CLOSED_TAB_UNAVAILABLE.into(),
                );
                cx.notify();
                return;
            }
        } else if let Some(skipped) = skipped.message() {
            if panes.is_empty() {
                self.recovery.closed.remove(index);
                self.notices
                    .report_in(window, NoticeSource::Workspace, skipped);
                cx.notify();
            } else {
                self.confirm_partial_reopen(id, &panes, skipped, window, cx);
            }
            return;
        }
        if let [RestorablePane { profile, .. }] = panes.as_slice()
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
        if self.can_add_panes(panes.len(), window, cx)
            && let Some(entry) = self.recovery.closed.remove(index)
        {
            self.restore_closed_tab(entry, panes, window, cx);
        }
    }

    fn confirm_partial_reopen(
        &self,
        id: usize,
        panes: &[RestorablePane],
        skipped: Message,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(permit) = self.host_state(window).prompts.acquire() else {
            return;
        };
        let indices: Vec<_> = panes.iter().map(|pane| pane.index).collect();
        let names = panes
            .iter()
            .map(|pane| pane.profile.name.as_str())
            .collect::<Vec<_>>()
            .join(" · ");
        let detail = format!("{}\n\n{}", skipped.render(), ui::display_name(&names));
        let title = rustterm::trf!(i18n_key::WORKSPACE_RESTORE_PARTIAL, count = panes.len());
        let response = window.prompt(
            gpui::PromptLevel::Warning,
            &title,
            Some(&detail),
            &[
                tr(i18n_key::COMMON_CANCEL),
                tr(i18n_key::WORKSPACE_RESTORE_UNCHANGED),
            ],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if response.await == Ok(1) {
                let _ = this.update_in(cx, |ws, window, cx| {
                    if permit.is_valid() {
                        drop(permit);
                        ws.reopen_with_consent(id, Some(&indices), window, cx);
                    }
                });
            }
        })
        .detach();
    }

    fn restore_closed_tab(
        &mut self,
        entry: ClosedTab,
        panes: Vec<RestorablePane>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ids: Vec<_> = panes.iter().map(|_| self.id()).collect();
        let mapping = panes
            .iter()
            .map(|p| p.index)
            .zip(ids.iter().copied())
            .collect();
        let partial =
            entry.panes.len() != panes.len() || entry.skipped.missing + entry.skipped.changed > 0;
        let Some(mut tab) = self.rebuild_tab(entry.tab, &mapping) else {
            return;
        };
        for (&id, pane) in ids.iter().zip(panes) {
            if partial && tab.focused == id {
                tab.title.clone_from(&pane.profile.name);
            }
            self.install_pending(id, pane.profile, pane.position, cx);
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

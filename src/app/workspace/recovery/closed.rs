//! Keep only restorable positions in memory. A closed tab owns no live sessions.
use super::*;
use crate::app::connection_kind::ConnectionKind;
use crate::app::route_labels::{ConnectionQuery, ConnectionRank, RouteLabels, matches_terms};
use crate::app::workspace::{
    chrome::TabDetails,
    connection_labels::{SessionAddress, SessionMatch, session_query},
    panes::{ProfileOpen, profile_for_launch},
    session_names::matches_session_number,
    targets::TargetChange,
};

const CLOSED_TAB_LIMIT: usize = 12;

pub(super) struct ClosedTab {
    id: usize,
    window: gpui::WindowId,
    kind: ConnectionKind,
    // History follows the focused pane. The saved tab keeps its own title.
    display_title: String,
    targets: Vec<ClosedTarget>,
    neighbours: TabNeighbours,
    tab: SavedTab,
    panes: Vec<PanePosition>,
    skipped: SkippedPanes,
}

// Keep the displayed destination at close time. An edited profile may now
// point at another host and must not influence which tab Enter will reopen.
struct ClosedTarget {
    address: SessionAddress,
    name: Option<String>,
    details: TabDetails,
}

impl ClosedTarget {
    fn lines(&self) -> impl Iterator<Item = &str> {
        self.name
            .iter()
            .chain(&self.details.lines)
            .map(String::as_str)
    }
}

impl ClosedTab {
    fn pane_count(&self) -> usize {
        self.panes.len() + self.skipped.missing + self.skipped.changed
    }

    fn details(&self) -> Vec<String> {
        let lines = self.targets.iter().flat_map(ClosedTarget::lines);
        if self.pane_count() == 1 {
            return lines.map(str::to_owned).collect();
        }
        let mut lines: Vec<_> = lines.collect();
        // A partial split's saved title may name a removed pane.
        if self.skipped.missing == 0
            && self.skipped.changed == 0
            && self.tab.title != self.display_title
            && !lines.contains(&self.tab.title.as_str())
        {
            lines.push(&self.tab.title);
        }
        // Truncate the split row as a whole instead of squeezing each field.
        if lines.is_empty() {
            Vec::new()
        } else {
            vec![lines.join(" · ")]
        }
    }
}

impl Recovery {
    pub(in crate::app::workspace) fn closed_match(
        &self,
        id: usize,
        search: &ConnectionQuery,
        label: &str,
    ) -> Option<SessionMatch> {
        let tab = self.closed.iter().find(|tab| tab.id == id)?;
        let text = label.to_lowercase();
        let destination = tab
            .targets
            .iter()
            .filter_map(|target| {
                let detail = |line: usize| target.details.lines.get(line).map(String::as_str);
                let directory = target.details.directory_line.and_then(detail);
                let query = &session_query(&search.text, directory);
                let matches = target
                    .address
                    .matches_uri(query)
                    .unwrap_or_else(|| matches_terms(&text, query));
                matches.then(|| {
                    let rank = ConnectionRank::name(&tab.display_title, query)
                        .with_session_details(target.lines(), query);
                    target
                        .address
                        .rank(rank, search)
                        .with_group(target.details.group_line.and_then(detail), query)
                        .with_directory(directory, search)
                })
            })
            .min()?;
        // A reopened split contains all its saved panes, including aliased SSH sessions.
        let numbered = tab
            .panes
            .iter()
            .filter_map(|pane| pane.ssh_session)
            .any(|session| matches_session_number(session.number, &search.text));
        Some((!numbered, destination))
    }
}

// Adjacent tabs can close together and reopen in any order. Prefer the
// original right neighbour, then the left one before newly appended tabs.
struct TabNeighbours {
    left: Vec<usize>,
    right: Vec<usize>,
}

impl TabNeighbours {
    fn capture(order: &[usize], id: usize) -> Option<Self> {
        let index = order.iter().position(|&other| other == id)?;
        Some(Self {
            left: order[..index].to_vec(),
            right: order[index + 1..].to_vec(),
        })
    }

    fn insertion_index(&self, tabs: impl ExactSizeIterator<Item = usize> + Clone) -> usize {
        let locate = |id: &usize| tabs.clone().position(|tab| tab == *id);
        self.right
            .iter()
            .find_map(locate)
            .or_else(|| self.left.iter().rev().find_map(locate).map(|i| i + 1))
            .unwrap_or(tabs.len())
    }

    fn replace(&mut self, old: usize, new: usize) {
        if let Some(id) = self
            .left
            .iter_mut()
            .chain(&mut self.right)
            .find(|id| **id == old)
        {
            *id = new;
        }
    }
}

impl Workspace {
    fn closed_tab(
        &self,
        window: gpui::WindowId,
        tab: &Tab,
        order: &[usize],
        groups: &HashMap<Uuid, String>,
        routes: &RouteLabels<'_>,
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
        let saved = tab.saved(&positions)?;
        // Use the same pane that reopening will focus, even if the original one is gone.
        let focused = positions
            .iter()
            .find_map(|(&id, &position)| (position == saved.focused).then_some(id))?;
        let profile = self.pane_profiles.get(&focused)?;
        let display_title = self.session_names.name(focused, &profile.name);
        let split = tab.layout.is_split();
        // Reopening targets a whole tab. Both search surfaces must find it
        // through any restorable pane without indexing a removed target.
        let mut skipped = SkippedPanes::default();
        let mut targets = Vec::with_capacity(panes.len());
        for pane in tab.layout.pane_ids() {
            if !positions.contains_key(&pane) {
                // Count stale panes for confirmation and reject ephemeral consoles.
                match self.pane_profiles.change(pane, &self.config.profiles)? {
                    TargetChange::Deleted => skipped.missing += 1,
                    TargetChange::Edited => skipped.changed += 1,
                }
                continue;
            }
            let name = if split {
                self.pane_display_name(pane)
                    .filter(|name| *name != display_title)
            } else {
                None
            };
            let details = self.tab_details(pane, Some(groups), routes, cx);
            let displayed = details.database.display(self.pane_profiles.get(&pane)?);
            targets.push(ClosedTarget {
                address: SessionAddress::new(&displayed.connection),
                name,
                details,
            });
        }
        Some(ClosedTab {
            id: tab.id,
            window,
            kind: ConnectionKind::of(&profile.connection),
            display_title,
            targets,
            neighbours: TabNeighbours::capture(order, tab.id)?,
            tab: saved,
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
            let index = entry.neighbours.insertion_index(order.iter().copied());
            order.insert(index, entry.id);
        }
        let groups = std::cell::LazyCell::new(|| self.tab_group_paths());
        let routes = RouteLabels::new(&self.config);
        let mut tabs: Vec<_> = host
            .tabs
            .iter()
            .filter(|tab| tab.layout.pane_ids().all(|id| closing.contains(&id)))
            .filter_map(|tab| self.closed_tab(window, tab, &order, &groups, &routes, cx))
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
        searching: bool,
    ) -> impl ExactSizeIterator<Item = (usize, String, Vec<String>)> + '_ {
        let closed = &self.recovery.closed;
        closed.iter().rev().map(move |entry| {
            let title = &entry.display_title;
            let detailed = searching
                || closed
                    .iter()
                    .any(|other| other.id != entry.id && other.display_title == *title);
            let count = entry.pane_count();
            let mut details = if detailed {
                entry.details()
            } else {
                Vec::new()
            };
            let context = if count > 1 {
                Some(rustterm::trf!(
                    i18n_key::WORKSPACE_CLOSED_SPLIT,
                    count = count
                ))
            } else if details.is_empty() || entry.kind == ConnectionKind::Local {
                Some(entry.kind.label().to_owned())
            } else {
                None
            };
            let mut caption = title.clone();
            if let Some(context) = context {
                // Search ranks the title alone, including when it contains a separator.
                if searching {
                    details.insert(0, context);
                } else {
                    caption.push_str(" · ");
                    caption.push_str(&context);
                }
            }
            (entry.id, caption, details)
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
        // Keep existing sessions and sign-in dialogs in their own windows. Only
        // navigate to one of them when no part of the split needs restoring.
        let mut missing = Vec::new();
        let mut existing = None;
        let mut seen = std::collections::HashSet::new();
        for pane in panes {
            if matches!(
                pane.profile.connection,
                Connection::Ssh(_) | Connection::Local(_)
            ) {
                missing.push(pane);
                continue;
            }
            if !seen.insert(pane.profile.id) {
                continue;
            }
            // A database selected while browsing is a position in the session,
            // not a new login target. Compare the same profile as the sidebar.
            let target = profile_for_launch(&pane.profile, &self.config.profiles);
            let action = self.profile_open_action(&target, window, cx);
            match action {
                ProfileOpen::New | ProfileOpen::AnotherSsh(_) => missing.push(pane),
                _ if existing.is_none() || pane.index == entry.tab.focused => {
                    existing = Some((target, action));
                }
                _ => {}
            }
        }
        if missing.is_empty() {
            if let Some((profile, action)) = existing
                && self.apply_profile_open(profile, action, window, cx)
            {
                self.recovery.closed.remove(index);
            }
            return;
        }
        if self.can_add_panes(missing.len(), window, cx)
            && let Some(entry) = self.recovery.closed.remove(index)
        {
            self.restore_closed_tab(entry, missing, window, cx);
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
                let _ = Self::update_host(&this, cx.window_handle(), cx, |ws, window, cx| {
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
        // for other tabs without reusing any old menu or pane event targets.
        for closed in &mut self.recovery.closed {
            closed.neighbours.replace(entry.id, tab.id);
        }
        let position = entry
            .neighbours
            .insertion_index(self.host(window).tabs.iter().map(|t| t.id));
        let focus = tab.focused;
        self.insert_hosted_tab(tab, position, window);
        self.focus_pane(focus, window, cx);
        self.enqueue_restore(ids, cx);
        self.mark_workspace_dirty(cx);
    }
}

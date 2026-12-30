use super::{Tab, Workspace};
use crate::app::ui;
use crate::app::workspace::targets::PaneProfiles;
use gpui::Context;
use rustterm::config::{Connection, Uuid};
use std::collections::{HashMap, HashSet};

#[cfg(test)]
mod tests;

#[cfg(test)]
thread_local! {
    pub(super) static GROUP_BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct TabGroup {
    pub profile: Option<Uuid>,
    pub tabs: Vec<usize>,
}

const GROUP_COLOR_COUNT: usize = 6;

#[derive(Default)]
pub(super) struct TabGroupColors {
    // Allocation order is independent of tab order, so older groups keep their
    // colors when an overflow group can move to a newly available color.
    assignments: Vec<(Uuid, usize)>,
}

fn preferred_color(profile: Uuid) -> usize {
    profile.as_bytes().iter().fold(0, |hash, byte| {
        (hash * 31 + usize::from(*byte)) % GROUP_COLOR_COUNT
    })
}

fn least_used_color(profile: Uuid, usage: &[usize; GROUP_COLOR_COUNT]) -> usize {
    let preferred = preferred_color(profile);
    (0..GROUP_COLOR_COUNT)
        .map(|offset| (preferred + offset) % GROUP_COLOR_COUNT)
        .min_by_key(|index| usage[*index])
        .unwrap()
}

impl TabGroupColors {
    fn reconcile(&mut self, groups: &[TabGroup]) {
        let active: HashSet<_> = groups.iter().filter_map(|group| group.profile).collect();
        self.assignments
            .retain(|(profile, _)| active.contains(profile));
        let mut usage = [0; GROUP_COLOR_COUNT];
        for &(_, index) in &self.assignments {
            usage[index] += 1;
        }
        // After shrinking from more than six groups, repair duplicate colors
        // using newly freed slots without recoloring unique or older owners.
        for (profile, index) in self.assignments.iter_mut().rev() {
            if usage[*index] > 1 {
                let available = least_used_color(*profile, &usage);
                if usage[available] == 0 {
                    usage[*index] -= 1;
                    usage[available] += 1;
                    *index = available;
                }
            }
        }
        for profile in groups.iter().filter_map(|group| group.profile) {
            if self.assignments.iter().any(|(id, _)| *id == profile) {
                continue;
            }
            let index = least_used_color(profile, &usage);
            usage[index] += 1;
            self.assignments.push((profile, index));
        }
    }

    pub(super) fn color(&self, profile: Uuid) -> u32 {
        let index = self
            .assignments
            .iter()
            .find_map(|(id, index)| (*id == profile).then_some(*index))
            .unwrap_or_else(|| preferred_color(profile));
        ui::colors().group_colors()[index]
    }
}

/// A mixed workspace belongs to neither connection's group.
pub(super) fn tab_profile(tab: &Tab, profiles: &PaneProfiles) -> Option<Uuid> {
    let mut panes = tab.layout.pane_ids();
    let first = profiles.current(&panes.next()?)?;
    (matches!(first.connection, Connection::Ssh(_))
        && panes.all(|id| {
            profiles.current(&id).is_some_and(|profile| {
                profile.id == first.id && matches!(profile.connection, Connection::Ssh(_))
            })
        }))
    .then_some(first.id)
}

/// Pinned tabs form an independent prefix; the rest keep automatic SSH groups.
pub(super) fn group_tabs(tabs: &[Tab], profiles: &PaneProfiles) -> Vec<TabGroup> {
    #[cfg(test)]
    GROUP_BUILDS.update(|n| n + 1);
    let mut groups: Vec<TabGroup> = tabs
        .iter()
        .filter(|tab| tab.pinned)
        .map(|tab| TabGroup {
            profile: None,
            tabs: vec![tab.id],
        })
        .collect();
    let mut positions: HashMap<Uuid, usize> = HashMap::new();
    for tab in tabs.iter().filter(|tab| !tab.pinned) {
        let profile = tab_profile(tab, profiles);
        if let Some(index) = profile.and_then(|profile| positions.get(&profile)).copied() {
            groups[index].tabs.push(tab.id);
        } else {
            if let Some(profile) = profile {
                positions.insert(profile, groups.len());
            }
            groups.push(TabGroup {
                profile,
                tabs: vec![tab.id],
            });
        }
    }
    for group in &mut groups {
        if group.tabs.len() < 2 {
            group.profile = None;
        }
    }
    groups
}

fn apply_order(tabs: &mut [Tab], groups: &[TabGroup]) {
    let positions: HashMap<_, _> = groups
        .iter()
        .flat_map(|group| group.tabs.iter().copied())
        .enumerate()
        .map(|(index, id)| (id, index))
        .collect();
    tabs.sort_by_key(|tab| positions[&tab.id]);
}

fn move_group(
    groups: &mut [TabGroup],
    profile: Uuid,
    before: Option<usize>,
    pinned: usize,
) -> bool {
    let Some(source) = groups.iter().position(|g| g.profile == Some(profile)) else {
        return false;
    };
    let target = match before {
        None => groups.len(),
        Some(id) => {
            let Some(index) = groups.iter().position(|group| group.tabs.contains(&id)) else {
                return false;
            };
            // The next hidden tab can belong to the group at the right edge.
            index + usize::from(groups[index].tabs.first() != Some(&id))
        }
    };
    let target = target.max(pinned);
    if target < source {
        groups[target..=source].rotate_right(1);
    } else if target > source + 1 {
        groups[source..target].rotate_left(1);
    } else {
        return false;
    }
    true
}

impl super::tab_windows::SessionWindow {
    fn apply_group_order(&mut self) {
        let selected = self.selected().map(|tab| tab.id);
        apply_order(&mut self.tabs, &self.tab_groups);
        self.active = self
            .tabs
            .iter()
            .position(|tab| Some(tab.id) == selected)
            .unwrap_or_default();
    }

    pub(super) fn regroup(&mut self, profiles: &PaneProfiles, reveal: bool) {
        self.tab_groups = group_tabs(&self.tabs, profiles);
        self.apply_group_order();
        self.collapsed_tab_groups.retain(|id| {
            self.tab_groups
                .iter()
                .any(|group| group.profile == Some(*id))
        });
        if reveal {
            self.reveal_selected_group();
        }
        self.tab_group_colors.reconcile(&self.tab_groups);
    }

    pub(super) fn reveal_selected_group(&mut self) {
        if !self.collapsed_tab_groups.is_empty()
            && let Some(tab) = self.selected()
            && let Some(profile) = self
                .tab_groups
                .iter()
                .find(|group| group.tabs.contains(&tab.id))
                .and_then(|group| group.profile)
        {
            self.collapsed_tab_groups.remove(&profile);
        }
    }
}

impl Workspace {
    pub(super) fn set_tab_pinned(&mut self, id: usize, pinned: bool, cx: &mut Context<Self>) {
        let Some(host) = self.host_of_tab(id) else {
            return;
        };
        let Some((host, sessions)) = self.host_and_sessions(host.window_id()) else {
            return;
        };
        let Some(tab) = host.tabs.iter_mut().find(|tab| tab.id == id) else {
            return;
        };
        if tab.pinned != pinned {
            tab.pinned = pinned;
            let reveal = host.selected().is_some_and(|tab| tab.id == id);
            host.regroup(sessions.profiles, reveal);
            self.persist_workspace(cx);
            cx.notify();
        }
    }

    pub(super) fn regroup_tabs(&mut self) {
        for host in std::iter::once(&mut self.primary).chain(self.detached.values_mut()) {
            host.regroup(&self.pane_profiles, false);
        }
    }

    pub(super) fn toggle_tab_group(
        &mut self,
        profile: Uuid,
        window: &gpui::Window,
        cx: &mut Context<Self>,
    ) {
        let collapsed = &mut self.host_mut(window).collapsed_tab_groups;
        if !collapsed.remove(&profile) {
            collapsed.insert(profile);
        }
        self.mark_workspace_dirty(cx);
        cx.notify();
    }

    pub(super) fn reorder_group(
        &mut self,
        profile: Uuid,
        before: Option<usize>,
        window: &gpui::Window,
        cx: &mut Context<Self>,
    ) {
        let host = self.host_mut(window);
        let pinned = host.tabs.iter().take_while(|t| t.pinned).count();
        if move_group(&mut host.tab_groups, profile, before, pinned) {
            host.apply_group_order();
            self.mark_workspace_dirty(cx);
            cx.notify();
        }
    }
}

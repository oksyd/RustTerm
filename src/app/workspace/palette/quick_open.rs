use super::super::connection_labels::{ConnectionRank, SavedLabels, matches_connection};
use super::super::targets::saved_target_changed;
use super::*;
use crate::app::route_labels::{DestinationRank, RouteLabels};
use std::cell::OnceCell;
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

type Groups = HashMap<Uuid, (usize, String)>;
type ListOrder = HashMap<Uuid, (usize, usize)>;

#[cfg(test)]
thread_local! {
    pub(super) static PROFILES_VISITED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

// Compare the requested destination before preferring an already open session.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct SessionRank {
    destination: DestinationRank,
    previous_target: bool,
    unmatched_number: bool,
    inactive: bool,
    label: ConnectionRank,
}

fn group_paths(config: &AppConfig) -> Groups {
    Group::tree(&config.groups)
        .into_iter()
        .enumerate()
        .map(|(index, node)| (node.group.id, (index + 1, node.path)))
        .collect()
}

#[derive(Default)]
pub(super) struct QuickOpenResults {
    cached: Option<SavedMatches>,
    groups: OnceCell<Groups>,
    list_order: OnceCell<ListOrder>,
}

struct SavedMatches {
    query: String,
    scope: PaletteScope,
    excluded: HashSet<Uuid>,
    items: Rc<[Item]>,
}

impl QuickOpenResults {
    fn groups(&self, config: &AppConfig) -> &Groups {
        self.groups.get_or_init(|| group_paths(config))
    }

    fn list_order(&self, config: &AppConfig) -> &ListOrder {
        self.list_order.get_or_init(|| {
            let groups = self.groups(config);
            config
                .profiles
                .iter()
                .enumerate()
                .map(|(index, profile)| {
                    let group = profile.group.and_then(|id| groups.get(&id));
                    (profile.id, (group.map_or(0, |(index, _)| *index), index))
                })
                .collect()
        })
    }

    pub(super) fn items(
        &mut self,
        config: &AppConfig,
        labels: &mut SavedLabels,
        recent: &[Uuid],
        query: &str,
        scope: PaletteScope,
        excluded: HashSet<Uuid>,
    ) -> Rc<[Item]> {
        let previous = self
            .cached
            .as_ref()
            .filter(|p| p.scope == scope && p.excluded == excluded);
        if let Some(previous) = previous
            && previous.query == query
        {
            return Rc::clone(&previous.items);
        }
        // Only a single plain term is monotone. Login, compact paths, URIs and
        // one-letter terms in a multi-word query can all introduce new matches.
        let narrower = previous.filter(|p| {
            !p.query.is_empty()
                && query.starts_with(&p.query)
                && !query.contains(['@', '/', '\\'])
                && !query.contains(char::is_whitespace)
        });
        let groups = self.groups(config);
        let routes = RouteLabels::new(config);
        let initial = scope == PaletteScope::Connections && query.is_empty();
        let recent: HashMap<_, _> =
            if initial && config.settings.quick_open_order == QuickOpenOrder::RecentlyUsed {
                recent
                    .iter()
                    .copied()
                    .enumerate()
                    .map(|(i, id)| (id, i))
                    .collect()
            } else {
                HashMap::new()
            };
        let mut matches = Vec::new();
        let mut visit = |index: usize| {
            #[cfg(test)]
            PROFILES_VISITED.update(|n| n + 1);
            let profile = &config.profiles[index];
            if excluded.contains(&profile.id)
                || matches!(scope, PaletteScope::TunnelUsers(tunnel) if profile.connection.ssh_profile() != Some(tunnel))
            {
                return;
            }
            let group = profile.group.and_then(|id| groups.get(&id));
            let path = group.map(|(_, path)| path.as_str());
            let label = labels.get(profile, path, &routes);
            if label.matches(profile, query) {
                let rank = (
                    ConnectionRank::profile(profile, query).with_group(path, query),
                    recent.get(&profile.id).copied().unwrap_or(usize::MAX),
                    if initial {
                        group.map_or(0, |(order, _)| *order)
                    } else {
                        0
                    },
                    index,
                );
                matches.push((rank, profile.id, label.name.clone(), label.detail.clone()));
            }
        };
        if let Some(previous) = narrower {
            for item in previous.items.iter() {
                if let Action::Connect { index, .. } | Action::EditRoute { index, .. } = item.action
                {
                    visit(index);
                }
            }
        } else {
            (0..config.profiles.len()).for_each(visit);
        }
        matches.sort_unstable_by_key(|(rank, ..)| *rank);
        let items: Rc<[Item]> = matches
            .into_iter()
            .map(|((_, _, _, index), id, label, detail)| Item {
                label,
                detail,
                action: match scope {
                    PaletteScope::TunnelUsers(tunnel) => Action::EditRoute { index, id, tunnel },
                    _ => Action::Connect { index, id },
                },
            })
            .collect();
        self.cached = Some(SavedMatches {
            query: query.to_owned(),
            scope,
            excluded,
            items: Rc::clone(&items),
        });
        items
    }

    pub(super) fn invalidate(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
pub(super) fn connection_items(
    config: &AppConfig,
    recent: &[Uuid],
    query: &str,
    scope: PaletteScope,
) -> Vec<Item> {
    QuickOpenResults::default()
        .items(
            config,
            &mut SavedLabels::default(),
            recent,
            &connection_query(query),
            scope,
            HashSet::new(),
        )
        .to_vec()
}

impl Workspace {
    // A second window can edit a destination between a key press and a redraw.
    // Keep harmless renames and moves selected, but never open a different host.
    pub(in crate::app::workspace) fn reconcile_palette_targets(&mut self, next: &AppConfig) {
        let stale = |action: &Action| match action {
            Action::Connect { id, .. } | Action::EditRoute { id, .. } => {
                saved_target_changed(*id, &self.config.profiles, &next.profiles)
            }
            _ => false,
        };
        for host in std::iter::once(&mut self.primary).chain(self.detached.values_mut()) {
            let panel = &mut host.ui.palette;
            if let Some(displayed) = &panel.displayed_items
                && let Some(item) = panel.selected.and_then(|index| displayed.items.get(index))
                && stale(&item.action)
            {
                panel.selected = None;
            }
            if matches!(&panel.pressed, Some(Pressed::Mouse(action)) if stale(action)) {
                panel.pressed = None;
            }
        }
    }

    pub(super) fn picker_sessions(
        &self,
        profile: Option<Uuid>,
    ) -> impl Iterator<Item = (gpui::WindowId, usize, &rustterm::config::Profile, &Pane)> {
        self.open_sessions()
            .filter(move |(_, pane, opened, _)| match profile {
                Some(id) => opened.id == id && !self.pane_profiles.previous_target(*pane),
                None => {
                    matches!(opened.connection, Connection::Ssh(_))
                        || self.pane_profiles.saved_target(*pane)
                }
            })
    }

    pub(super) fn session_items(
        &self,
        profile: Option<Uuid>,
        query: &str,
        window: &Window,
        cx: &App,
    ) -> Vec<Item> {
        let initial = profile.is_none() && query.is_empty();
        let current = self.window_focus(window);
        let by_visit =
            initial && self.config.settings.quick_open_order == QuickOpenOrder::RecentlyUsed;
        let list_order = (initial && !by_visit).then(|| {
            self.ui_for(window)
                .palette
                .quick_open
                .list_order(&self.config)
        });
        let routes = RouteLabels::new(&self.config);
        let mut items = self
            .picker_sessions(profile)
            .filter_map(|(host, pane, opened, view)| {
                // Reconnecting a non-SSH profile and revealing a sign-in prompt
                // belong to the saved profile action, not a stale switch target.
                if profile.is_none()
                    && !matches!(opened.connection, Connection::Ssh(_))
                    && !view.is_running(cx)
                    && !view.is_connecting(cx)
                {
                    return None;
                }
                let name = self.session_names.name(pane, &opened.name);
                let location = tr(if host == self.primary.state.handle.window_id() {
                    i18n_key::WORKSPACE_MAIN_WINDOW
                } else {
                    i18n_key::WORKSPACE_DETACHED_WINDOW
                });
                let mut detail = format!(
                    "{} · {} · {}",
                    location,
                    view.connection_status_text(cx),
                    self.session_description(pane, opened, &routes)
                );
                if self.pane_profiles.saved_target(pane)
                    && let Some(group) = opened.group
                    && let Some((_, path)) = self
                        .ui_for(window)
                        .palette
                        .quick_open
                        .groups(&self.config)
                        .get(&group)
                {
                    detail.push_str(" · ");
                    detail.push_str(path);
                }
                if let Some(original) = self.original_name_if_aliased(pane) {
                    detail.insert_str(0, &format!("{original} · "));
                }
                let directory = self.session_directory(pane, &opened.connection, cx);
                if let Some(path) = &directory {
                    detail.insert_str(0, &format!("{path} · "));
                }
                if profile.is_none() && self.pane_profiles.previous_target(pane) {
                    detail.insert_str(
                        0,
                        &format!("{} · ", tr(i18n_key::WORKSPACE_PREVIOUS_TARGET)),
                    );
                }
                if !matches_connection(query, opened, &name, &detail) {
                    return None;
                }
                let item = Item {
                    label: name.into(),
                    detail: detail.into(),
                    action: Action::Switch {
                        profile: opened.id,
                        pane,
                    },
                };
                let other_window = host != window.window_handle().window_id();
                let visited = if by_visit {
                    self.panes
                        .mounted(pane)
                        .and_then(|entry| entry.ui.last_visit)
                } else {
                    None
                };
                let mut session = self.session_rank(&item, query, window, cx);
                session.label = session
                    .label
                    .with_session_details(directory.as_deref(), query);
                let rank = (
                    session,
                    initial && pane == current,
                    Reverse(visited),
                    list_order
                        .and_then(|order| order.get(&opened.id))
                        .copied()
                        .unwrap_or((usize::MAX, usize::MAX)),
                    other_window,
                );
                Some((rank, item))
            })
            .collect::<Vec<_>>();
        items.sort_by_key(|(rank, _)| *rank);
        items.into_iter().map(|(_, item)| item).collect()
    }

    fn session_rank(&self, item: &Item, query: &str, window: &Window, cx: &App) -> SessionRank {
        let mut name = ConnectionRank::name(&item.label, query);
        let saved = self.palette_connection_profile(item);
        let profile = saved.map_or(name, |profile| ConnectionRank::profile(profile, query));
        let group = saved
            .filter(|_| !query.is_empty())
            .and_then(|p| p.group)
            .and_then(|id| {
                self.ui_for(window)
                    .palette
                    .quick_open
                    .groups(&self.config)
                    .get(&id)
            })
            .map(|(_, path)| path.as_str());
        let Action::Switch { pane, .. } = item.action else {
            return SessionRank {
                destination: profile.with_group(group, query),
                previous_target: false,
                unmatched_number: true,
                inactive: true,
                label: ConnectionRank::Name,
            };
        };
        if let Some(original) = self.original_name_if_aliased(pane) {
            name = name.min(ConnectionRank::name(&original, query));
        }
        let inactive = self
            .panes
            .get(&pane)
            .is_none_or(|v| !v.is_running(cx) && !v.is_connecting(cx));
        SessionRank {
            destination: profile.min(name).with_group(group, query),
            previous_target: self.pane_profiles.previous_target(pane),
            unmatched_number: !self.session_names.matches_number(pane, query),
            inactive,
            label: name,
        }
    }

    pub(super) fn saved_matches(
        &mut self,
        scope: PaletteScope,
        query: &str,
        window: &Window,
        excluded: HashSet<Uuid>,
    ) -> Rc<[Item]> {
        self.detached
            .get_mut(&window.window_handle().window_id())
            .map_or(&mut self.primary.ui, |host| &mut host.ui)
            .palette
            .quick_open
            .items(
                &self.config,
                self.library_cache.labels.get_mut(),
                self.local.recent.ids(),
                query,
                scope,
                excluded,
            )
    }

    pub(super) fn quick_open_items(&mut self, query: &str, window: &Window, cx: &App) -> Results {
        let sessions = self.session_items(None, query, window, cx);
        let mut singletons = HashSet::new();
        for item in &sessions {
            if let Action::Switch { pane, profile } = item.action
                && self
                    .pane_profiles
                    .get(&pane)
                    .is_some_and(|p| !matches!(p.connection, Connection::Ssh(_)))
            {
                singletons.insert(profile);
            }
        }
        let saved = self.saved_matches(PaletteScope::Connections, query, window, singletons);
        // A direct name or suffix match beats incidental matches in addresses.
        // On ties, prefer the live session and keep the new-session row explicit.
        let saved_first = saved.first().is_some_and(|first| {
            sessions.first().is_none_or(|best_session| {
                self.session_rank(first, query, window, cx)
                    <= self.session_rank(best_session, query, window, cx)
            })
        });
        if saved_first {
            Results::connections(saved, sessions.into())
        } else {
            Results::connections(sessions.into(), saved)
        }
    }

    fn palette_connection_profile(&self, item: &Item) -> Option<&rustterm::config::Profile> {
        match item.action {
            Action::Switch { pane, .. } => self.pane_profiles.get(&pane),
            Action::Connect { index, id } | Action::EditRoute { index, id, .. } => {
                self.config.profiles.get(index).filter(|p| p.id == id)
            }
            _ => None,
        }
    }

    pub(super) fn palette_connection(&self, item: &Item) -> Option<&Connection> {
        self.palette_connection_profile(item)
            .map(|profile| &profile.connection)
    }
}

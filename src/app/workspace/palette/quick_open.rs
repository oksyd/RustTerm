use super::super::connection_labels::{
    ConnectionRank, SavedLabels, SessionDatabase, matches_connection, session_query,
};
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
    pub(super) static SESSION_RANKINGS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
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

// Keep the winning rank with each cached section. A displayed row no longer
// carries the directory and other fields separately from its formatted text.
#[derive(Clone)]
pub(super) struct RankedItems {
    pub(super) items: Rc<[Item]>,
    best: Option<SessionRank>,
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
    live: Option<LiveMatches>,
    groups: OnceCell<Groups>,
    list_order: OnceCell<ListOrder>,
}

struct LiveMatches {
    query: String,
    profile: Option<Uuid>,
    revision: u64,
    current: usize,
    order: QuickOpenOrder,
    sessions: Vec<LiveSession>,
    results: RankedItems,
}

// Only the live parts of a row can change without a profile revision. Compare
// them in tab order, including sessions that did not match the previous search.
#[derive(PartialEq)]
struct LiveSession {
    pane: usize,
    main: bool,
    other_window: bool,
    inactive: bool,
    alias: Option<String>,
    status: String,
    database: SessionDatabase,
    directory: Option<String>,
    visited: Option<std::time::Instant>,
}

struct SavedMatches {
    query: String,
    scope: PaletteScope,
    excluded: HashSet<Uuid>,
    results: RankedItems,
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
        search: &ConnectionQuery,
        scope: PaletteScope,
        excluded: HashSet<Uuid>,
    ) -> RankedItems {
        let query = search.text.as_str();
        let previous = self
            .cached
            .as_ref()
            .filter(|p| p.scope == scope && p.excluded == excluded);
        if let Some(previous) = previous
            && previous.query == search.key()
        {
            return previous.results.clone();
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
                    ConnectionRank::profile(profile, search).with_group(path, query),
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
            for item in previous.results.items.iter() {
                if let Action::Connect { index, .. } | Action::EditRoute { index, .. } = item.action
                {
                    visit(index);
                }
            }
        } else {
            (0..config.profiles.len()).for_each(visit);
        }
        matches.sort_unstable_by_key(|(rank, ..)| *rank);
        let best = matches.first().map(|((destination, ..), ..)| SessionRank {
            destination: *destination,
            previous_target: false,
            unmatched_number: true,
            inactive: true,
            label: ConnectionRank::Name,
        });
        let items = matches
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
        let results = RankedItems { items, best };
        self.cached = Some(SavedMatches {
            query: search.key().to_owned(),
            scope,
            excluded,
            results: results.clone(),
        });
        results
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
            &ConnectionQuery::new(query),
            scope,
            HashSet::new(),
        )
        .items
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
        &mut self,
        profile: Option<Uuid>,
        search: &ConnectionQuery,
        window: &Window,
        cx: &App,
    ) -> RankedItems {
        self.match_sessions(profile, search, window, cx).0
    }

    fn match_sessions(
        &mut self,
        profile: Option<Uuid>,
        search: &ConnectionQuery,
        window: &Window,
        cx: &App,
    ) -> (RankedItems, HashSet<Uuid>) {
        let query = search.text.as_str();
        let initial = profile.is_none() && query.is_empty();
        let current = self.window_focus(window);
        let order = self.config.settings.quick_open_order;
        let by_visit = initial && order == QuickOpenOrder::RecentlyUsed;
        let revision = self.pane_profiles.revision();
        let mut singletons = HashSet::new();
        let sessions = self
            .picker_sessions(profile)
            .filter_map(|(host, pane, opened, view)| {
                let inactive = !view.is_running(cx) && !view.is_connecting(cx);
                // Opening this profile focuses the live session. Exclude the saved
                // default even when only that default matches the database query.
                if profile.is_none() && !matches!(opened.connection, Connection::Ssh(_)) {
                    if inactive {
                        return None;
                    }
                    singletons.insert(opened.id);
                }
                Some(LiveSession {
                    pane,
                    main: host == self.primary.state.handle.window_id(),
                    other_window: host != window.window_handle().window_id(),
                    inactive,
                    alias: self.session_names.alias(pane).map(str::to_owned),
                    status: view.connection_status_text(cx),
                    database: SessionDatabase::selected(view, &opened.connection, cx),
                    directory: self.session_directory(pane, &opened.connection, cx),
                    visited: self
                        .panes
                        .mounted(pane)
                        .filter(|_| by_visit)
                        .and_then(|entry| entry.ui.last_visit),
                })
            })
            .collect::<Vec<_>>();
        if let Some(previous) = &self.ui_for(window).palette.quick_open.live
            && previous.revision == revision
            && previous.current == current
            && previous.order == order
            && previous.query == search.key()
            && previous.profile == profile
            && previous.sessions == sessions
        {
            return (previous.results.clone(), singletons);
        }
        let list_order = (initial && !by_visit).then(|| {
            self.ui_for(window)
                .palette
                .quick_open
                .list_order(&self.config)
        });
        let routes = RouteLabels::new(&self.config);
        let mut items = sessions
            .iter()
            .filter_map(|row| {
                let pane = row.pane;
                let opened = row.database.display(self.pane_profiles.get(&pane)?);
                let name = self.session_names.name(pane, &opened.name);
                let location = tr(if row.main {
                    i18n_key::WORKSPACE_MAIN_WINDOW
                } else {
                    i18n_key::WORKSPACE_DETACHED_WINDOW
                });
                let mut detail = format!(
                    "{} · {} · {}",
                    location,
                    row.status,
                    self.session_description(pane, &opened, &routes)
                );
                let group = opened
                    .group
                    .filter(|_| self.pane_profiles.saved_target(pane))
                    .and_then(|id| {
                        self.ui_for(window)
                            .palette
                            .quick_open
                            .groups(&self.config)
                            .get(&id)
                    })
                    .map(|(_, path)| path.as_str());
                if let Some(path) = group {
                    detail.push_str(" · ");
                    detail.push_str(path);
                }
                let original = self.original_name_if_aliased(pane);
                if let Some(original) = &original {
                    detail.insert_str(0, &format!("{original} · "));
                }
                if let Some(path) = &row.directory {
                    detail.insert_str(0, &format!("{path} · "));
                }
                let previous_target = self.pane_profiles.previous_target(pane);
                if profile.is_none() && previous_target {
                    detail.insert_str(
                        0,
                        &format!("{} · ", tr(i18n_key::WORKSPACE_PREVIOUS_TARGET)),
                    );
                }
                let query = &session_query(query, row.directory.as_deref());
                if !matches_connection(query, &opened, &name, &detail) {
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
                let mut label = ConnectionRank::name(&item.label, query);
                if let Some(original) = original {
                    label = label.min(ConnectionRank::name(&original, query));
                }
                let destination = label
                    .min(ConnectionRank::name(&opened.name, query))
                    .with_session_details(row.directory.as_deref(), query)
                    .with_connection(&opened.connection, search)
                    .with_group(group, query)
                    .with_directory(row.directory.as_deref(), search);
                let session = SessionRank {
                    destination,
                    previous_target,
                    unmatched_number: !self.session_names.matches_number(pane, query),
                    inactive: row.inactive,
                    label,
                };
                let rank = (
                    session,
                    initial && pane == current,
                    Reverse(row.visited),
                    list_order
                        .and_then(|order| order.get(&opened.id))
                        .copied()
                        .unwrap_or((usize::MAX, usize::MAX)),
                    row.other_window,
                );
                Some((rank, item))
            })
            .collect::<Vec<_>>();
        #[cfg(test)]
        SESSION_RANKINGS.update(|n| n + 1);
        items.sort_by_key(|(rank, _)| *rank);
        let best = items.first().map(|((session, ..), _)| *session);
        let items = items.into_iter().map(|(_, item)| item).collect();
        let results = RankedItems { items, best };
        self.ui_for_mut(window).palette.quick_open.live = Some(LiveMatches {
            query: search.key().to_owned(),
            profile,
            revision,
            current,
            order,
            sessions,
            results: results.clone(),
        });
        (results, singletons)
    }

    pub(super) fn saved_matches(
        &mut self,
        scope: PaletteScope,
        query: &ConnectionQuery,
        window: &Window,
        excluded: HashSet<Uuid>,
    ) -> RankedItems {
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

    pub(super) fn quick_open_items(
        &mut self,
        query: &ConnectionQuery,
        window: &Window,
        cx: &App,
    ) -> Results {
        let (sessions, singletons) = self.match_sessions(None, query, window, cx);
        let saved = self.saved_matches(PaletteScope::Connections, query, window, singletons);
        if matches!((saved.best, sessions.best), (Some(saved), Some(live)) if saved <= live) {
            Results::connections(saved.items, sessions.items)
        } else {
            Results::connections(sessions.items, saved.items)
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

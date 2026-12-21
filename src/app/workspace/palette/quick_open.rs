use super::super::connection_kind::matches_connection;
use super::*;
use std::cell::OnceCell;
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

type Groups = HashMap<Uuid, (usize, String)>;

fn group_paths(config: &AppConfig) -> Groups {
    Group::tree(&config.groups)
        .into_iter()
        .enumerate()
        .map(|(index, node)| (node.group.id, (index + 1, node.path)))
        .collect()
}

#[derive(Default)]
pub(super) struct QuickOpenResults {
    cached: Option<(String, Rc<[Item]>)>,
    groups: OnceCell<Groups>,
}

impl QuickOpenResults {
    fn groups(&self, config: &AppConfig) -> &Groups {
        self.groups.get_or_init(|| group_paths(config))
    }

    pub(super) fn items(&mut self, config: &AppConfig, recent: &[Uuid], query: &str) -> Rc<[Item]> {
        if let Some((previous, items)) = &self.cached
            && previous == query
        {
            return Rc::clone(items);
        }
        let items = Rc::from(ranked_connections(
            config,
            recent,
            query,
            PaletteScope::Connections,
            self.groups(config),
        ));
        self.cached = Some((query.to_owned(), Rc::clone(&items)));
        items
    }

    pub(super) fn invalidate(&mut self) {
        self.cached = None;
        self.groups.take();
    }
}

fn name_rank(name: &str, query: &str) -> u8 {
    if name == query {
        0
    } else if name.starts_with(query) {
        1
    } else if name.contains(query) {
        2
    } else {
        3
    }
}

pub(super) fn connection_items(
    config: &AppConfig,
    recent: &[Uuid],
    query: &str,
    scope: PaletteScope,
) -> Vec<Item> {
    ranked_connections(config, recent, query, scope, &group_paths(config))
}

fn ranked_connections(
    config: &AppConfig,
    recent: &[Uuid],
    query: &str,
    scope: PaletteScope,
    groups: &Groups,
) -> Vec<Item> {
    let query = query.trim().to_lowercase();
    let initial_list = scope == PaletteScope::Connections && query.is_empty();
    let recent: HashMap<_, _> =
        if initial_list && config.settings.quick_open_order == QuickOpenOrder::RecentlyUsed {
            recent
                .iter()
                .copied()
                .enumerate()
                .map(|(index, id)| (id, index))
                .collect()
        } else {
            HashMap::new()
        };
    let mut matches = Vec::new();
    for (index, profile) in config.profiles.iter().enumerate() {
        let mut detail = describe(&profile.connection);
        let group = profile.group.and_then(|id| groups.get(&id));
        if let Some((_, path)) = group {
            detail.push_str(" · ");
            detail.push_str(path);
        }
        let name = profile.name.to_lowercase();
        let rank = name_rank(&name, &query);
        if rank == 3 && !matches_connection(&query, profile, &profile.name, &detail) {
            continue;
        }
        matches.push((
            (
                rank,
                recent.get(&profile.id).copied().unwrap_or(usize::MAX),
                if initial_list {
                    group.map_or(0, |(index, _)| *index)
                } else {
                    0
                },
            ),
            index,
            profile,
            detail,
        ));
    }
    matches.sort_by_key(|(rank, ..)| *rank);
    matches
        .into_iter()
        .take(128)
        .map(|(_, index, profile, detail)| Item {
            label: profile.name.clone().into(),
            detail: detail.into(),
            action: Action::Connect {
                index,
                id: profile.id,
            },
        })
        .collect()
}
impl Workspace {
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
        let query = query.trim().to_lowercase();
        let initial = profile.is_none() && query.is_empty();
        let current = self.window_focus(window);
        let by_visit =
            initial && self.config.settings.quick_open_order == QuickOpenOrder::RecentlyUsed;
        let list_order = if initial && !by_visit {
            let groups = self.ui_for(window).palette.quick_open.groups(&self.config);
            self.config
                .profiles
                .iter()
                .enumerate()
                .map(|(index, profile)| {
                    let group = profile.group.and_then(|id| groups.get(&id));
                    (profile.id, (group.map_or(0, |(index, _)| *index), index))
                })
                .collect::<HashMap<_, _>>()
        } else {
            HashMap::new()
        };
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
                    view.status_text(cx),
                    describe(&opened.connection)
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
                if let Some(path) = self.session_directory(pane, cx) {
                    detail.insert_str(0, &format!("{path} · "));
                }
                if profile.is_none() && self.pane_profiles.previous_target(pane) {
                    detail.insert_str(
                        0,
                        &format!("{} · ", tr(i18n_key::WORKSPACE_PREVIOUS_TARGET)),
                    );
                }
                if !matches_connection(&query, opened, &name, &detail) {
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
                    self.pane_ui.get(&pane).and_then(|ui| ui.last_visit)
                } else {
                    None
                };
                let rank = (
                    self.session_rank(&item, &query, cx),
                    initial && pane == current,
                    Reverse(visited),
                    list_order
                        .get(&opened.id)
                        .copied()
                        .unwrap_or((usize::MAX, usize::MAX)),
                    other_window,
                );
                Some((rank, item))
            })
            .collect::<Vec<_>>();
        items.sort_by_key(|(rank, _)| *rank);
        items.into_iter().take(128).map(|(_, item)| item).collect()
    }

    fn session_rank(&self, item: &Item, query: &str, cx: &App) -> (bool, u8, bool, u8) {
        let Action::Switch { pane, .. } = item.action else {
            return (false, name_rank(&item.label.to_lowercase(), query), true, 0);
        };
        let mut name = name_rank(&item.label.to_lowercase(), query);
        if let Some(original) = self.original_name_if_aliased(pane) {
            name = name.min(name_rank(&original.to_lowercase(), query));
        }
        let profile = self
            .pane_profiles
            .get(&pane)
            .map_or(name, |p| name.min(name_rank(&p.name.to_lowercase(), query)));
        let inactive = self
            .panes
            .get(&pane)
            .is_none_or(|v| !v.is_running(cx) && !v.is_connecting(cx));
        (
            self.pane_profiles.previous_target(pane),
            profile,
            inactive,
            name,
        )
    }

    pub(super) fn quick_open_items(
        &self,
        saved: Rc<[Item]>,
        query: &str,
        window: &Window,
        cx: &App,
    ) -> Rc<[Item]> {
        let sessions = self.session_items(None, query, window, cx);
        let Some(best_session) = sessions.first() else {
            return saved;
        };
        let query = query.trim().to_lowercase();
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
        let saved = saved.iter().filter(|item| {
            !matches!(item.action, Action::Connect { id, .. } if singletons.contains(&id))
        }).cloned().collect::<Vec<_>>();
        // A direct name or suffix match beats incidental matches in addresses.
        // On ties, prefer the live session and keep the new-session row explicit.
        let saved_first = saved.first().is_some_and(|first| {
            self.session_rank(first, &query, cx) <= self.session_rank(best_session, &query, cx)
        });
        let (mut first, second) = if saved_first {
            (saved, sessions)
        } else {
            (sessions, saved)
        };
        first.truncate(128 - usize::from(!second.is_empty()));
        first.extend(second.into_iter().take(128 - first.len()));
        first.into()
    }

    pub(super) fn palette_connection(&self, item: &Item) -> Option<&Connection> {
        let profile = match item.action {
            Action::Switch { pane, .. } => self.pane_profiles.get(&pane),
            Action::Connect { index, id } => self.config.profiles.get(index).filter(|p| p.id == id),
            _ => None,
        }?;
        Some(&profile.connection)
    }
}

pub(super) fn section(scope: PaletteScope, items: &[Item], index: usize) -> Option<gpui::Div> {
    if scope != PaletteScope::Connections {
        return None;
    }
    let open = |item: &Item| matches!(item.action, Action::Switch { .. });
    let current = open(items.get(index)?);
    if index > 0 && current == open(items.get(index - 1)?) {
        return None;
    }
    let (id, label) = if current {
        ("quick-open-sessions", i18n_key::WORKSPACE_OPEN_SESSIONS)
    } else {
        ("quick-open-saved", i18n_key::WORKSPACE_QUICK_OPEN_SAVED)
    };
    Some(
        div()
            .debug_selector(move || id.into())
            .px_3()
            .pt_2()
            .pb_1()
            .text_size(px(11.))
            .text_color(rgb(ui::colors().muted))
            .child(tr(label)),
    )
}

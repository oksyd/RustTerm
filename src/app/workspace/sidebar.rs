use super::menus::{Menu, MenuAction};
use super::panes::ProfileOpen;
use super::{
    Workspace,
    connection_kind::{
        ConnectionKind, ConnectionRank, address_label, describe_profile, matches_connection, target,
    },
};
use crate::app::route_labels::RouteLabels;
use crate::app::ui;
use crate::app::ui::{Icon, icon, icon_button};
use crate::app::workspace::targets::PaneProfiles;
use gpui::prelude::*;
use gpui::{AnyElement, App, Context, FontWeight, KeyDownEvent, MouseButton, Window, div, px, rgb};
use rustterm::config::{AppConfig, Connection, Group, Profile, Uuid};
use rustterm::i18n::messages as i18n_key;
use rustterm::i18n::tr;
use std::collections::{HashMap, HashSet};

mod search;
pub(super) use search::LibrarySearch;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LibraryItem {
    Group(Option<Uuid>),
    Profile(Uuid),
}

impl LibraryItem {
    fn height(self, details: bool) -> gpui::Pixels {
        match self {
            Self::Profile(_) if details => px(44.),
            _ => px(32.),
        }
    }
}

pub(super) struct LibraryPosition {
    selection: Option<LibraryItem>,
    top: Option<LibraryItem>,
    index: usize,
    offset: gpui::Pixels,
}

impl LibraryPosition {
    fn capture(
        rows: &[LibraryRow],
        selection: Option<LibraryItem>,
        scroll: &gpui::ScrollHandle,
    ) -> Self {
        let (index, offset) = scroll.logical_scroll_top();
        Self {
            selection,
            top: rows.get(index).map(|row| row.item),
            index,
            offset,
        }
    }
}

// None is the ungrouped section. A new query opens its results without
// changing how the user left the unfiltered tree.
#[derive(Default)]
pub(super) struct LibraryFolds {
    normal: HashSet<Option<Uuid>>,
    filtered: HashSet<Option<Uuid>>,
}

impl LibraryFolds {
    fn filtering(query: &str, kind: Option<ConnectionKind>) -> bool {
        !query.trim().is_empty() || kind.is_some()
    }

    pub(super) fn forget(&mut self, group: Uuid) {
        self.normal.remove(&Some(group));
        self.filtered.remove(&Some(group));
    }
}

struct LibraryRow {
    item: LibraryItem,
    parent: Option<Uuid>,
    name: String,
}

#[derive(Clone)]
struct LibraryDrag {
    id: Uuid,
    name: String,
    group: bool,
}

impl gpui::Render for LibraryDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_3()
            .py_2()
            .rounded(px(4.))
            .bg(rgb(ui::colors().selected))
            .text_color(rgb(ui::colors().text))
            .child(self.name.clone())
    }
}

fn profile_matches(profile: &Profile, group: &str, query: &str, routes: &RouteLabels<'_>) -> bool {
    query.is_empty()
        || matches_connection(
            query,
            profile,
            &profile.name,
            &format!("{} · {group}", describe_profile(profile, routes)),
        )
}

struct LibrarySection<'a> {
    id: Option<Uuid>,
    parent: Option<Uuid>,
    name: String,
    path: String,
    depth: usize,
    profiles: Vec<(usize, &'a Profile)>,
    count: usize,
    matched: bool,
    collapsed: bool,
}

// Each section contributes one heading before its visible connections.
fn profile_rows<'a>(sections: &[LibrarySection<'a>]) -> impl Iterator<Item = (usize, &'a Profile)> {
    let mut row = 0;
    sections.iter().flat_map(move |section| {
        let start = row + 1;
        row = start + section.profiles.len();
        (start..row).zip(section.profiles.iter().map(|(_, profile)| *profile))
    })
}

fn open_panes_by_profile<'a, T>(
    pane_order: impl Iterator<Item = usize>,
    profiles: &PaneProfiles,
    panes: &'a HashMap<usize, T>,
) -> HashMap<Uuid, Vec<&'a T>> {
    let mut open = HashMap::<_, Vec<_>>::new();
    for id in pane_order {
        if let (Some(profile), Some(pane)) = (profiles.current(&id), panes.get(&id)) {
            open.entry(profile.id).or_default().push(pane);
        }
    }
    open
}

fn profile_hint(action: ProfileOpen, open_count: usize) -> String {
    match action {
        ProfileOpen::New => {
            tr(i18n_key::WORKSPACE_DOUBLE_CLICK_OR_PRESS_ENTER_TO_OPEN_CONNECTION).to_owned()
        }
        ProfileOpen::Authenticate(_) => {
            tr(i18n_key::WORKSPACE_DOUBLE_CLICK_OR_PRESS_ENTER_TO_RESUME_LOGIN).to_owned()
        }
        ProfileOpen::Reconnect(_) => {
            tr(i18n_key::WORKSPACE_DOUBLE_CLICK_OR_PRESS_ENTER_TO_RECONNECT).to_owned()
        }
        ProfileOpen::Focus(_) => rustterm::trf!(
            i18n_key::WORKSPACE_OPEN_PANE_COUNT_FOCUS_HELP,
            count = open_count
        ),
        ProfileOpen::AnotherSsh(1) => {
            tr(i18n_key::WORKSPACE_CONNECTION_OPEN_DOUBLE_CLICK_OR_PRESS_ENTER_TO_OPEN_ANOTHER)
                .to_owned()
        }
        ProfileOpen::AnotherSsh(count) => {
            rustterm::trf!(i18n_key::WORKSPACE_OPEN_PANE_COUNT_HELP, count = count)
        }
    }
}

// Keep names distinguishable even when filtering hides the other matching rows.
fn repeated_names(profiles: &[Profile]) -> HashSet<(Option<Uuid>, &str)> {
    let mut seen = HashSet::new();
    profiles
        .iter()
        .map(|p| (p.group, p.name.as_str()))
        .filter(|key| !seen.insert(*key))
        .collect()
}

// Rendering and keyboard navigation share the same visible tree and row order.
fn library_sections<'a>(
    config: &'a AppConfig,
    folds: &LibraryFolds,
    query: &str,
    kind: Option<ConnectionKind>,
) -> Vec<LibrarySection<'a>> {
    let routes = RouteLabels::new(config);
    let collapsed = if LibraryFolds::filtering(query, kind) {
        &folds.filtered
    } else {
        &folds.normal
    };
    let mut profiles: HashMap<_, Vec<_>> = HashMap::new();
    for (index, profile) in config
        .profiles
        .iter()
        .enumerate()
        .filter(|(_, p)| kind.is_none_or(|kind| ConnectionKind::of(&p.connection) == kind))
    {
        profiles
            .entry(profile.group)
            .or_default()
            .push((index, profile));
    }
    let root = (
        None,
        None,
        tr(i18n_key::WORKSPACE_UNGROUPED).to_owned(),
        tr(i18n_key::WORKSPACE_UNGROUPED).to_owned(),
        0,
    );
    let mut sections: Vec<_> = std::iter::once(root)
        .chain(Group::tree(&config.groups).into_iter().map(|node| {
            (
                Some(node.group.id),
                node.group.parent,
                node.group.name.clone(),
                node.path,
                node.depth,
            )
        }))
        .map(|(id, parent, name, path, depth)| {
            let profiles: Vec<_> = profiles
                .remove(&id)
                .unwrap_or_default()
                .into_iter()
                .filter(|(_, profile)| profile_matches(profile, &path, query, &routes))
                .collect();
            LibrarySection {
                id,
                parent,
                name,
                depth,
                count: profiles.len(),
                matched: !profiles.is_empty()
                    || (kind.is_none()
                        && (query.is_empty() || path.to_lowercase().contains(query))),
                collapsed: collapsed.contains(&id),
                path,
                profiles,
            }
        })
        .collect();
    let indices: HashMap<_, _> = sections
        .iter()
        .enumerate()
        .filter_map(|(i, section)| section.id.map(|id| (id, i)))
        .collect();
    for index in (0..sections.len()).rev() {
        if let Some(parent) = sections[index]
            .parent
            .and_then(|id| indices.get(&id).copied())
        {
            sections[parent].count += sections[index].count;
            sections[parent].matched |= sections[index].matched;
        }
    }
    let mut hidden_depth = None;
    sections.retain_mut(|section| {
        if section.id.is_none() && section.profiles.is_empty() {
            return false;
        }
        if hidden_depth.is_some_and(|depth| section.depth > depth) {
            return false;
        }
        hidden_depth = None;
        if !section.matched {
            return false;
        }
        if section.collapsed {
            hidden_depth = Some(section.depth);
            // Keep the recursive count, but omit hidden rows for all consumers.
            section.profiles.clear();
        }
        true
    });
    sections
}

impl Workspace {
    fn active_folds(&mut self, cx: &App) -> &mut HashSet<Option<Uuid>> {
        if LibraryFolds::filtering(self.session_filter.read(cx).value(), self.connection_type) {
            &mut self.library_folds.filtered
        } else {
            &mut self.library_folds.normal
        }
    }

    fn toggle_library_group(&mut self, group: Option<Uuid>, cx: &App) {
        let folds = self.active_folds(cx);
        if !folds.remove(&group) {
            folds.insert(group);
        }
    }

    pub(super) fn expand_library_group(&mut self, group: Uuid, cx: &App) {
        let mut current = Some(group);
        for _ in 0..self.config.groups.len() {
            let Some(id) = current else { break };
            self.active_folds(cx).remove(&Some(id));
            current = self
                .config
                .groups
                .iter()
                .find(|g| g.id == id)
                .and_then(|g| g.parent);
        }
    }

    pub(super) fn escape_connection_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.connection_type.is_some() && !self.session_filter.read(cx).value().is_empty() {
            self.session_filter.update(cx, |input, cx| input.clear(cx));
            self.connection_filter_changed(cx);
        } else {
            self.clear_connection_filter(cx);
            self.restore_focus(window, cx);
        }
    }

    pub(super) fn clear_connection_filter(&mut self, cx: &mut Context<Self>) {
        self.connection_type = None;
        self.session_filter.update(cx, |input, cx| input.clear(cx));
        self.connection_filter_changed(cx);
    }

    pub(super) fn connection_filter_changed(&mut self, cx: &mut Context<Self>) {
        self.library_folds.filtered.clear();
        if LibraryFolds::filtering(self.session_filter.read(cx).value(), self.connection_type) {
            self.library_filter_origin.get_or_insert_with(|| {
                // The input already contains the new query, but the scroll handle
                // still describes the unfiltered tree.
                let rows = search::visible_rows(&self.config, &self.library_folds, "", None);
                LibraryPosition::capture(&rows, self.library_selection, &self.sidebar_scroll)
            });
            let query = self.session_filter.read(cx).value().trim().to_lowercase();
            let sections = library_sections(
                &self.config,
                &self.library_folds,
                &query,
                self.connection_type,
            );
            self.library_selection = profile_rows(&sections)
                .min_by_key(|(_, profile)| ConnectionRank::profile(profile, &query))
                .map(|(index, profile)| {
                    self.sidebar_scroll.scroll_to_item(index);
                    LibraryItem::Profile(profile.id)
                });
        } else if let Some(origin) = self.library_filter_origin.take() {
            self.restore_library_position(origin, cx);
        }
        cx.notify();
    }

    fn restore_library_position(&mut self, origin: LibraryPosition, cx: &App) {
        let rows = self.library_rows(cx);
        self.library_selection = origin
            .selection
            .filter(|id| rows.iter().any(|row| row.item == *id));
        let index = rows
            .iter()
            .position(|row| Some(row.item) == origin.top)
            .unwrap_or(origin.index);
        let details = self.config.settings.sidebar_connection_details;
        let offset = rows
            .iter()
            .take(index)
            .fold(origin.offset, |y, row| y - row.item.height(details));
        // Forget any pending scroll to a temporary search result.
        self.sidebar_scroll = gpui::ScrollHandle::new();
        self.sidebar_scroll.set_offset(gpui::point(px(0.), offset));
    }

    fn move_filter_selection(&mut self, key: &str, cx: &App) {
        let rows = self.library_rows(cx);
        let profiles: Vec<_> = rows
            .iter()
            .enumerate()
            .filter_map(|(index, row)| matches!(row.item, LibraryItem::Profile(_)).then_some(index))
            .collect();
        let current = self.library_index(&rows, Some(&profiles));
        self.move_library_selection(&rows, current, Some(&profiles), key);
    }

    fn library_index(&self, rows: &[LibraryRow], choices: Option<&[usize]>) -> Option<usize> {
        rows.iter()
            .position(|row| Some(row.item) == self.library_selection)
            .filter(|index| choices.is_none_or(|indices| indices.binary_search(index).is_ok()))
    }

    fn move_library_selection(
        &mut self,
        rows: &[LibraryRow],
        current: Option<usize>,
        choices: Option<&[usize]>,
        key: &str,
    ) {
        let page = self
            .sidebar_scroll
            .bottom_item()
            .saturating_sub(self.sidebar_scroll.top_item());
        let next = match choices {
            Some(matches) => ui::speed_search::destination(key, matches, current, page),
            None if key == "up" && current.is_none() => rows.len().checked_sub(1),
            None => ui::list_destination(key, current, rows.len(), page),
        };
        self.library_selection = next.map(|index| rows[index].item);
        if let Some(index) = next {
            self.sidebar_scroll.scroll_to_item(index);
        }
    }

    pub(super) fn selected_filtered_profile(&self, cx: &App) -> Option<Profile> {
        let id = self.selected_library_profile()?;
        self.library_rows(cx)
            .iter()
            .find(|row| row.item == LibraryItem::Profile(id))?;
        self.config
            .profiles
            .iter()
            .find(|profile| profile.id == id)
            .cloned()
    }

    pub(super) fn sidebar_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let key = event.keystroke.key.as_str();
        let vertical = ui::speed_search::navigation_key(key);
        let filter = self.session_filter.read(cx);
        let navigating_filter =
            vertical && filter.focus_handle().is_focused(window) && !filter.is_composing();
        let input = self.library_search.query.read(cx);
        let typing = input.focus_handle().is_focused(window);
        if !self.sidebar_visible
            || (!self.sidebar_focus.is_focused(window) && !typing && !navigating_filter)
            || self.primary.ui.dialog.modal.is_some()
            || self.primary.ui.menu.open.is_some()
            || self.lock_screen.locked
            || self.closing
            || self.primary.state.prompts.is_busy()
            || self.active_authentication(window, cx).is_some()
            || input.is_composing()
        {
            return false;
        }
        let query = input.value().trim();
        let searching = !query.is_empty();
        let modifiers = event.keystroke.modifiers;
        let context_menu = key == "menu"
            || (key == "f10"
                && modifiers
                    == gpui::Modifiers {
                        shift: true,
                        ..Default::default()
                    });
        if (modifiers.control || modifiers.alt || modifiers.platform || modifiers.shift)
            && !context_menu
        {
            return false; // Text input handles layouts, AltGr and editing shortcuts.
        }
        if navigating_filter {
            self.move_filter_selection(key, cx);
            cx.stop_propagation();
            window.prevent_default();
            cx.notify();
            return true;
        }
        let moving = vertical || (!searching && matches!(key, "home" | "end"));
        if !moving
            && !context_menu
            && !matches!(key, "enter" | "escape" | "left" | "right" | "f2" | "delete")
        {
            return false;
        }
        let rows = self.library_rows(cx);
        let matches = searching.then(|| search::matching_rows(&rows, query));
        let current = self.library_index(&rows, matches.as_deref());
        if moving {
            self.move_library_selection(&rows, current, matches.as_deref(), key);
        } else if context_menu {
            if let Some(index) = current
                && let Some(bounds) = self.sidebar_scroll.bounds_for_item(index)
            {
                let viewport = self.sidebar_scroll.bounds();
                let position = gpui::point(
                    viewport.left() + px(16.),
                    (bounds.bottom() + self.sidebar_scroll.offset().y)
                        .clamp(viewport.top(), viewport.bottom()),
                );
                match rows[index].item {
                    LibraryItem::Group(Some(id)) => self.open_group_menu(id, position, window, cx),
                    LibraryItem::Profile(id) => self.open_profile_menu(id, position, window, cx),
                    LibraryItem::Group(None) => {}
                }
            }
        } else {
            match key {
                "enter" => {
                    if !event.is_held
                        && let Some(index) = current
                    {
                        let item = rows[index].item;
                        self.clear_library_search(cx);
                        match item {
                            LibraryItem::Group(group) if searching => {
                                self.active_folds(cx).remove(&group);
                            }
                            LibraryItem::Group(group) => self.toggle_library_group(group, cx),
                            LibraryItem::Profile(id) => {
                                if let Some(profile) =
                                    self.config.profiles.iter().find(|p| p.id == id).cloned()
                                {
                                    self.open_or_focus_profile(profile, window, cx);
                                }
                            }
                        }
                    }
                }
                "left" | "right" if !searching => {
                    if let Some(index) = current {
                        let row = &rows[index];
                        let mut next = None;
                        match (key, row.item) {
                            ("left", LibraryItem::Group(group))
                                if self.active_folds(cx).insert(group) => {}
                            ("right", LibraryItem::Group(group))
                                if self.active_folds(cx).remove(&group) => {}
                            ("right", LibraryItem::Group(group)) => {
                                next = rows
                                    .get(index + 1)
                                    .filter(|child| child.parent == group)
                                    .map(|_| index + 1);
                            }
                            ("left", item)
                                if row.parent.is_some()
                                    || matches!(item, LibraryItem::Profile(_)) =>
                            {
                                next = rows.iter().position(|candidate| {
                                    candidate.item == LibraryItem::Group(row.parent)
                                });
                            }
                            _ => {}
                        }
                        if let Some(next) = next {
                            self.library_selection = Some(rows[next].item);
                            self.sidebar_scroll.scroll_to_item(next);
                        }
                    }
                }
                "f2" | "delete" if !searching => match current.map(|index| rows[index].item) {
                    Some(LibraryItem::Group(Some(id))) => {
                        if key == "delete" {
                            self.delete_group(id, window, cx);
                        } else {
                            self.edit_group(Some(id), None, window, cx);
                        }
                    }
                    Some(LibraryItem::Profile(id)) => {
                        if let Some(profile) =
                            self.config.profiles.iter().find(|p| p.id == id).cloned()
                        {
                            if key == "delete" {
                                self.delete_profile(id, window, cx);
                            } else {
                                let kind = ConnectionKind::of(&profile.connection).profile_kind();
                                self.edit_profile(Some(profile), kind, window, cx);
                            }
                        }
                    }
                    _ => {}
                },
                "escape" => {
                    if !event.is_held {
                        if searching {
                            self.cancel_library_search(cx);
                        } else {
                            self.restore_focus(window, cx);
                        }
                    }
                }
                _ => return false,
            }
        }
        cx.stop_propagation();
        window.prevent_default();
        cx.notify();
        true
    }
    fn move_library_item(
        &mut self,
        drag: &LibraryDrag,
        group: Option<Uuid>,
        before: Option<Uuid>,
        cx: &mut Context<Self>,
    ) {
        if self.closing
            || self.lock_screen.locked
            || self.primary.ui.dialog.modal.is_some()
            || self.primary.state.prompts.is_busy()
        {
            return;
        }
        if drag.group {
            if self.config.move_group(drag.id, group, None).is_err() {
                return;
            }
            if let Some(group) = group {
                self.expand_library_group(group, cx);
            }
        } else {
            if before == Some(drag.id) {
                return;
            }
            let Some(from) = self
                .config
                .profiles
                .iter()
                .position(|item| item.id == drag.id)
            else {
                return;
            };
            let mut item = self.config.profiles.remove(from);
            item.group = group;
            let to = before
                .and_then(|id| self.config.profiles.iter().position(|item| item.id == id))
                .or_else(|| {
                    self.config
                        .profiles
                        .iter()
                        .rposition(|item| item.group == group)
                        .map(|i| i + 1)
                })
                .unwrap_or(self.config.profiles.len());
            self.config.profiles.insert(to, item);
            self.library_selection = Some(LibraryItem::Profile(drag.id));
            if let Some(group) = group {
                self.expand_library_group(group, cx);
            } else {
                self.active_folds(cx).remove(&None);
            }
        }
        self.save(cx);
        cx.notify();
    }
    pub(super) fn render_sidebar(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let query = self.session_filter.read(cx).value().trim().to_lowercase();
        let speed_query = self.library_search.query.read(cx).value().trim();
        let selected = self.selected_library_profile();
        let show_details = self.config.settings.sidebar_connection_details;
        let filter_label = self
            .connection_type
            .map_or(tr(i18n_key::WORKSPACE_ALL_TYPES), ConnectionKind::label);
        let sidebar = div()
            .id("connection-sidebar")
            .track_focus(&self.sidebar_focus)
            .relative()
            .capture_key_down(cx.listener(|this, event, window, cx| {
                this.sidebar_key(event, window, cx);
            }))
            .size_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .bg(rgb(ui::colors().surface))
            .border_l_1()
            .border_color(rgb(ui::colors().border))
            .child(
                div()
                    .h(px(44.))
                    .px_3()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(
                        div()
                            .flex_1()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(tr(i18n_key::WORKSPACE_CONNECTIONS)),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(rgb(ui::colors().faint))
                            .child(self.config.profiles.len().to_string()),
                    )
                    .child(
                        icon_button("add-group", Icon::Folder, i18n_key::WORKSPACE_NEW_GROUP)
                            .debug_selector(|| "add-group".into())
                            .tab_index(0)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.menu_action(MenuAction::NewGroup, window, cx)
                            })),
                    )
                    .child(
                        icon_button(
                            "add-connection",
                            Icon::Plus,
                            i18n_key::COMMON_NEW_CONNECTION,
                        )
                        .debug_selector(|| "add-connection".into())
                        .relative()
                        .child(self.menu_button_bounds(Menu::Create, cx))
                        .tab_index(0)
                        .on_click(cx.listener(|this, _, window, cx| {
                            if let Some(kind) = this.connection_type {
                                this.menu_action(MenuAction::NewProfile(kind), window, cx)
                            } else {
                                this.toggle_menu(Menu::Create, window, cx)
                            }
                        })),
                    ),
            )
            .child(
                div()
                    .mx_3()
                    .mb_2()
                    .h(px(32.))
                    .rounded(px(4.))
                    .border_1()
                    .border_color(rgb(
                        if self
                            .session_filter
                            .read(cx)
                            .focus_handle()
                            .is_focused(window)
                        {
                            ui::colors().accent
                        } else {
                            ui::colors().border
                        },
                    ))
                    .bg(rgb(ui::colors().input))
                    .overflow_hidden()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .child(div().pl_2().child(icon(Icon::Search).size(px(12.))))
                    .child(div().flex_1().min_w_0().child(self.session_filter.clone()))
                    .child(
                        div()
                            .id("connection-type-filter")
                            .debug_selector(|| "connection-type-filter".into())
                            .relative()
                            .child(self.menu_button_bounds(Menu::ConnectionType, cx))
                            .tab_index(0)
                            .h(px(30.))
                            .max_w(px(108.))
                            .px_2()
                            .flex()
                            .items_center()
                            .gap_1()
                            .border_l_1()
                            .border_color(rgb(ui::colors().border))
                            .cursor_pointer()
                            .text_size(px(11.))
                            .text_color(rgb(if self.connection_type.is_some() {
                                ui::colors().accent
                            } else {
                                ui::colors().muted
                            }))
                            .hover(|style| style.bg(rgb(ui::colors().hover)))
                            .focus(|style| style.bg(rgb(ui::colors().selected)))
                            .tooltip(ui::hint(filter_label))
                            .child(div().truncate().child(filter_label))
                            .child(icon(Icon::ChevronDown).size(px(10.)))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.toggle_menu(Menu::ConnectionType, window, cx)
                            })),
                    )
                    .when(LibraryFolds::filtering(&query, self.connection_type), |d| {
                        d.child(
                            icon_button(
                                "clear-filter",
                                Icon::Close,
                                i18n_key::WORKSPACE_CLEAR_FILTER,
                            )
                            .debug_selector(|| "clear-filter".into())
                            .on_click(cx.listener(
                                |this, _, window, cx| {
                                    this.clear_connection_filter(cx);
                                    this.session_filter
                                        .read(cx)
                                        .focus_handle()
                                        .focus(window, cx);
                                },
                            )),
                        )
                    }),
            );
        let sections = library_sections(
            &self.config,
            &self.library_folds,
            &query,
            self.connection_type,
        );
        let has_matches = !sections.is_empty();
        let reveal = selected
            .filter(|_| LibraryFolds::filtering(&query, self.connection_type))
            .and_then(|id| profile_rows(&sections).find(|(_, p)| p.id == id))
            .map(|(index, _)| index);
        let mut tree = div()
            .when_some(reveal, |tree, index| {
                ui::reveal_on_resize(tree, &self.sidebar_scroll, index, cx)
            })
            .id("session-tree")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .map(ui::preserve_scroll_axes)
            .track_scroll(&self.sidebar_scroll)
            .pb_2();
        let mut matched = 0;
        let routes = RouteLabels::new(&self.config);
        let repeated = std::cell::LazyCell::new(|| repeated_names(&self.config.profiles));
        let open_by_profile = std::cell::LazyCell::new(|| {
            open_panes_by_profile(
                self.all_tabs().flat_map(|tab| tab.layout.pane_ids()),
                &self.pane_profiles,
                &self.panes,
            )
        });
        for (group_index, section) in sections.into_iter().enumerate() {
            let LibrarySection {
                id: group,
                parent,
                name,
                path,
                depth,
                profiles,
                count,
                collapsed,
                ..
            } = section;
            matched += count;
            let indent = if query.is_empty() {
                (depth.min(12) as f32 * 14.).min(self.primary.ui.panels.sidebar_width * 0.2)
            } else {
                0.
            };
            let heading_path = path.clone();
            let drag_name = name.clone();
            let mut heading = div()
                .id(group.map_or_else(
                    || "ungrouped".into(),
                    |id| gpui::ElementId::from((gpui::ElementId::from(id), "library-group")),
                ))
                .debug_selector(move || format!("group-row-{group_index}"))
                .relative()
                .h(LibraryItem::Group(group).height(show_details))
                .pl(px(12. + indent))
                .pr_3()
                .when(
                    self.library_selection == Some(LibraryItem::Group(group)),
                    |d| d.bg(rgb(ui::colors().selected)),
                )
                .tooltip(move |_, cx| cx.new(|_| ui::Tooltip(heading_path.clone())).into())
                .when_some(group, |d, id| {
                    d.on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                            this.open_group_menu(id, event.position, window, cx);
                            window.prevent_default();
                            cx.stop_propagation();
                        }),
                    )
                })
                .flex()
                .items_center()
                .drag_over::<LibraryDrag>(|style, _, _, _| style.bg(rgb(ui::colors().selected)))
                .on_drop(cx.listener(move |this, drag: &LibraryDrag, _, cx| {
                    cx.stop_propagation();
                    this.move_library_item(drag, group, None, cx);
                }))
                .child(
                    div()
                        .id("group")
                        .debug_selector(move || format!("group-name-{group_index}"))
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .flex()
                        .items_center()
                        .gap_2()
                        .cursor_pointer()
                        .text_size(px(12.))
                        .text_color(rgb(ui::colors().muted))
                        .font_weight(FontWeight::MEDIUM)
                        .child(
                            div()
                                .id("group-disclosure")
                                .size(px(16.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .hover(|d| d.bg(rgb(ui::colors().hover)))
                                .child(
                                    icon(if collapsed {
                                        Icon::ChevronRight
                                    } else {
                                        Icon::ChevronDown
                                    })
                                    .size(px(12.)),
                                )
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.clear_library_search(cx);
                                    this.library_selection = Some(LibraryItem::Group(group));
                                    this.release_rdp_control(cx);
                                    this.focus_library(window, cx);
                                    this.toggle_library_group(group, cx);
                                    cx.stop_propagation();
                                    cx.notify();
                                })),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .whitespace_nowrap()
                                .overflow_hidden()
                                .text_ellipsis()
                                .child(search::highlighted(
                                    if query.is_empty() {
                                        name.clone()
                                    } else {
                                        path.clone()
                                    },
                                    speed_query,
                                )),
                        )
                        .child(
                            div()
                                .text_size(px(10.))
                                .text_color(rgb(ui::colors().faint))
                                .child(count.to_string()),
                        )
                        .when_some(group, |d, id| {
                            d.on_drag(
                                LibraryDrag {
                                    id,
                                    name: drag_name,
                                    group: true,
                                },
                                |drag, _, _, cx| cx.new(|_| drag.clone()),
                            )
                        })
                        .on_click(cx.listener(
                            move |this, event: &gpui::ClickEvent, window, cx| {
                                this.clear_library_search(cx);
                                this.library_selection = Some(LibraryItem::Group(group));
                                this.release_rdp_control(cx);
                                this.focus_library(window, cx);
                                if event.click_count() == 2 {
                                    this.toggle_library_group(group, cx);
                                }
                                cx.notify();
                            },
                        )),
                );
            if let Some(id) = group {
                // A separate upper-edge drop target retains sibling ordering;
                // dropping on the rest of the heading reparents the subtree.
                heading = heading.child(
                    div()
                        .id("group-insert-before")
                        .absolute()
                        .top_0()
                        .left_0()
                        .right_0()
                        .h(px(5.))
                        .drag_over::<LibraryDrag>(|style, drag, _, _| {
                            if drag.group {
                                style.bg(rgb(ui::colors().accent))
                            } else {
                                style
                            }
                        })
                        .on_drop(cx.listener(move |this, drag: &LibraryDrag, _, cx| {
                            if !drag.group {
                                return;
                            }
                            cx.stop_propagation();
                            if this.closing
                                || this.lock_screen.locked
                                || this.primary.ui.dialog.modal.is_some()
                                || this.primary.state.prompts.is_busy()
                            {
                                return;
                            }
                            if this.config.move_group(drag.id, parent, Some(id)).is_ok() {
                                if let Some(parent) = parent {
                                    this.expand_library_group(parent, cx);
                                }
                                this.save(cx);
                                cx.notify();
                            }
                        })),
                );
            }
            tree = tree.child(heading);
            for (index, profile) in profiles {
                let id = profile.id;
                let glyph = Icon::for_connection(&profile.connection);
                let route = show_details
                    .then(|| routes.via(profile))
                    .flatten()
                    .filter(|_| repeated.contains(&(profile.group, profile.name.as_str())));
                let selected = selected == Some(id);
                let open = open_by_profile.get(&id).map_or(&[][..], Vec::as_slice);
                let open_count = open.len();
                let status = open
                    .iter()
                    .find(|pane| pane.is_running(cx))
                    .or_else(|| open.first())
                    .map(|pane| pane.status_color(cx))
                    .unwrap_or(ui::colors().faint);
                let protected = matches!(&profile.connection, Connection::Ssh(config) if config.production_protection);
                let owner = cx.weak_entity();
                let path = path.clone();
                tree = tree.child(
                    div()
                        .id(id)
                        .h(LibraryItem::Profile(id).height(show_details))
                        .mx_2()
                        .pl(px(24. + indent))
                        .pr_2()
                        .rounded(px(4.))
                        .flex()
                        .items_center()
                        .gap_2()
                        .cursor_pointer()
                        .text_color(rgb(if selected || open_count > 0 {
                            ui::colors().text
                        } else {
                            ui::colors().muted
                        }))
                        .when(selected, |d| d.bg(rgb(ui::colors().selected)))
                        .hover(|s| s.bg(rgb(ui::colors().hover)))
                        .tooltip(move |window, cx| {
                            let tooltip = owner.upgrade().and_then(|owner| {
                                let ws = owner.read(cx);
                                let profile = ws.config.profiles.iter().find(|p| p.id == id)?;
                                let detail =
                                    describe_profile(profile, &RouteLabels::new(&ws.config));
                                let hint = profile_hint(
                                    ws.profile_open_action(profile, window, cx),
                                    open_count,
                                );
                                Some(format!("{path} / {}\n{detail}\n{hint}", profile.name))
                            });
                            cx.new(|_| ui::Tooltip(tooltip.unwrap_or_default())).into()
                        })
                        .child(
                            icon(glyph).when(glyph == Icon::Ssh && open_count > 0, |icon| {
                                icon.text_color(rgb(ui::colors().blue))
                            }),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(3.))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .min_w_0()
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .text_color(rgb(ui::colors().text))
                                                .child(search::highlighted(
                                                    profile.name.clone(),
                                                    speed_query,
                                                )),
                                        )
                                        .when_some(route, |row, route| {
                                            row.child(
                                                div()
                                                    .debug_selector(move || {
                                                        format!("profile-route-{index}")
                                                    })
                                                    .max_w(gpui::relative(0.5))
                                                    .min_w_0()
                                                    .truncate()
                                                    .text_color(rgb(ui::colors().muted))
                                                    .text_size(px(11.))
                                                    .child(route),
                                            )
                                        })
                                        .when(protected, |row| row.child(ui::production_badge()))
                                        .when(open_count > 0, |row| {
                                            row.child(
                                                div()
                                                    .id("open-sessions")
                                                    .debug_selector(move || {
                                                        format!("open-sessions-{index}")
                                                    })
                                                    .h(px(22.))
                                                    .min_w(px(22.))
                                                    .px_1()
                                                    .flex_shrink_0()
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .gap_1()
                                                    .rounded(px(4.))
                                                    .hover(|style| {
                                                        style.bg(rgb(ui::colors().hover))
                                                    })
                                                    .tooltip(ui::hint(tr(
                                                        i18n_key::WORKSPACE_CHOOSE_OPEN_SESSION,
                                                    )))
                                                    .when(open_count > 1, |badge| {
                                                        badge.child(
                                                            div()
                                                                .text_size(px(11.))
                                                                .text_color(rgb(ui::colors().muted))
                                                                .child(open_count.to_string()),
                                                        )
                                                    })
                                                    .child(
                                                        div()
                                                            .size(px(6.))
                                                            .rounded_full()
                                                            .bg(rgb(status)),
                                                    )
                                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                        cx.stop_propagation()
                                                    })
                                                    .on_click(cx.listener(
                                                        move |this, _, window, cx| {
                                                            cx.stop_propagation();
                                                            this.choose_open_session(
                                                                id, window, cx,
                                                            );
                                                        },
                                                    )),
                                            )
                                        }),
                                )
                                .when(show_details, |row| {
                                    row.child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(6.))
                                            .text_size(px(11.))
                                            .text_color(rgb(ui::colors().muted))
                                            .child(
                                                div()
                                                    .debug_selector(move || {
                                                        format!("profile-type-{index}")
                                                    })
                                                    .flex_shrink_0()
                                                    .child(
                                                        ConnectionKind::of(&profile.connection)
                                                            .label(),
                                                    ),
                                            )
                                            .child(
                                                address_label(target(&profile.connection))
                                                    .flex_1()
                                                    .debug_selector(move || {
                                                        format!("profile-address-{index}")
                                                    }),
                                            ),
                                    )
                                }),
                        )
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                                this.open_profile_menu(id, event.position, window, cx);
                                window.prevent_default();
                                cx.stop_propagation();
                            }),
                        )
                        .on_click(
                            cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                                this.clear_library_search(cx);
                                this.library_selection = Some(LibraryItem::Profile(id));
                                this.release_rdp_control(cx);
                                this.focus_library(window, cx);
                                if event.click_count() == 2
                                    && let Some(profile) =
                                        this.config.profiles.iter().find(|p| p.id == id).cloned()
                                {
                                    this.open_or_focus_profile(profile, window, cx);
                                }
                                cx.notify();
                            }),
                        )
                        .on_drag(
                            LibraryDrag {
                                id,
                                name: profile.name.clone(),
                                group: false,
                            },
                            |drag, _, _, cx| cx.new(|_| drag.clone()),
                        )
                        .on_drop(cx.listener(move |this, drag: &LibraryDrag, _, cx| {
                            cx.stop_propagation();
                            this.move_library_item(drag, group, Some(id), cx);
                        })),
                );
            }
        }
        if matched == 0 && (query.is_empty() || !has_matches) {
            tree = tree.child(
                div()
                    .px_3()
                    .py_4()
                    .text_size(px(11.))
                    .text_color(rgb(ui::colors().faint))
                    .child(if query.is_empty() && self.connection_type.is_none() {
                        tr(i18n_key::WORKSPACE_NO_SAVED_CONNECTIONS_YET_CHOOSE_NEW_CONNECTION_TO_ADD_ONE)
                    } else {
                        tr(i18n_key::WORKSPACE_NO_MATCHING_CONNECTION_PROFILES)
                    }),
            );
        }
        sidebar
            .child(ui::scrollable(tree, Some(self.sidebar_scroll.clone())))
            .child(self.render_library_search(window, cx))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::forms::ProfileKind;
    use crate::app::workspace::test_support::workspace;
    use rustterm::config::LocalConfig;

    fn filter_workspace(
        app: &mut gpui::TestAppContext,
        mut config: AppConfig,
    ) -> (
        tempfile::TempDir,
        gpui::Entity<Workspace>,
        gpui::VisualTestContext,
    ) {
        config.settings.sidebar_visible = true;
        let (dir, owner, mut cx) = workspace(app, config);
        cx.simulate_resize(gpui::size(px(1320.), px(820.)));
        cx.run_until_parked();
        owner.update_in(&mut cx, |ws, window, cx| {
            window.activate_window();
            ws.session_filter.read(cx).focus_handle().focus(window, cx);
        });
        cx.run_until_parked();
        (dir, owner, cx)
    }

    #[gpui::test]
    fn library_search_starts_at_the_current_branch_and_escape_restores_it(
        app: &mut gpui::TestAppContext,
    ) {
        let config = library();
        let group = |index: usize| Some(LibraryItem::Group(Some(config.groups[index].id)));
        let (_dir, owner, ref mut cx) = filter_workspace(app, config.clone());
        let heading = cx.debug_bounds("group-name-2").unwrap();
        cx.simulate_click(heading.center(), Default::default());
        let selected =
            |cx: &gpui::VisualTestContext| owner.read_with(cx, |ws, _| ws.library_selection);
        assert_eq!(selected(cx), group(2));
        cx.simulate_input("project");
        assert_eq!(selected(cx), group(3));
        cx.simulate_keystrokes("down");
        assert_eq!(selected(cx), group(1));
        cx.simulate_keystrokes("escape");
        assert_eq!(selected(cx), group(2));
        cx.simulate_keystrokes("down");
        assert_eq!(selected(cx), group(3));
        cx.simulate_keystrokes("home");
        cx.simulate_input("company");
        assert_eq!(selected(cx), group(0));
        cx.simulate_keystrokes("pageup");
        assert_eq!(selected(cx), group(0), "Page Up moved past the first group");
        cx.simulate_keystrokes("pagedown");
        assert_eq!(selected(cx), group(2));
    }

    #[gpui::test]
    fn library_search_no_match_cannot_act_on_a_previous_connection(app: &mut gpui::TestAppContext) {
        let (_dir, owner, ref mut cx) = filter_workspace(app, library());
        owner.update_in(cx, |ws, window, cx| ws.focus_library(window, cx));
        cx.simulate_keystrokes("home");
        cx.simulate_input("data");
        cx.simulate_input("xyz");
        cx.simulate_keystrokes("shift-f10");
        owner.read_with(cx, |ws, _| {
            assert!(
                ws.primary.ui.menu.open.is_none(),
                "shortcut targeted a stale match"
            );
            assert!(ws.library_selection.is_none());
        });
        cx.simulate_keystrokes("backspace backspace backspace");
        owner.read_with(cx, |ws, _| {
            assert_eq!(
                ws.selected_library_profile(),
                Some(ws.config.profiles[1].id)
            );
        });
    }

    fn long_library() -> AppConfig {
        AppConfig {
            profiles: (0..72)
                .map(|i| Profile::local(format!("Node {i:02}"), LocalConfig::default()))
                .collect(),
            ..Default::default()
        }
    }

    #[gpui::test]
    fn filtered_selection_stays_visible_when_the_window_shrinks(app: &mut gpui::TestAppContext) {
        let (_dir, owner, ref mut cx) = filter_workspace(app, long_library());
        cx.simulate_input("Node");
        cx.simulate_keystrokes("pagedown pagedown");
        cx.run_until_parked();
        let selected = owner.read_with(cx, |ws, _| ws.selected_library_profile().unwrap());
        cx.simulate_resize(gpui::size(px(1080.), px(420.)));
        cx.run_until_parked();
        owner.read_with(cx, |ws, cx| {
            assert_eq!(ws.selected_filtered_profile(cx).unwrap().id, selected);
            let index = ws.library_index(&ws.library_rows(cx), None).unwrap();
            let scroll = &ws.sidebar_scroll;
            let row = scroll.bounds_for_item(index).unwrap() + scroll.offset();
            assert!(
                crate::app::ui::fully_visible(row, scroll.bounds()),
                "{row:?} outside {:?}",
                scroll.bounds()
            );
        });
    }

    #[gpui::test]
    fn library_search_clearing_the_query_restores_selection_and_partial_scroll(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, ref mut cx) = filter_workspace(app, long_library());
        owner.update_in(cx, |ws, window, cx| ws.focus_library(window, cx));
        cx.simulate_keystrokes("end");
        owner.update(cx, |ws, cx| {
            let mut offset = ws.sidebar_scroll.offset();
            offset.y += px(9.);
            ws.sidebar_scroll.set_offset(offset);
            cx.notify();
        });
        cx.run_until_parked();
        let position = |cx: &gpui::VisualTestContext| {
            owner.read_with(cx, |ws, _| {
                (ws.selected_library_profile(), ws.sidebar_scroll.offset().y)
            })
        };
        let initial = position(cx);
        assert!(initial.0.is_some() && initial.1 < px(-200.));
        cx.simulate_input("zzz");
        cx.simulate_keystrokes("pagedown");
        cx.run_until_parked();
        assert_eq!(
            position(cx),
            (None, initial.1),
            "no match should keep the viewport in place"
        );
        cx.simulate_keystrokes("ctrl-a backspace");
        cx.simulate_input("Node 01");
        cx.run_until_parked();
        assert_ne!(position(cx).0, initial.0);
        cx.simulate_keystrokes("ctrl-a backspace");
        cx.run_until_parked();
        assert_eq!(position(cx), initial);
    }

    #[gpui::test]
    fn library_search_pages_in_the_tree_and_its_filters_without_losing_focus(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, ref mut cx) = filter_workspace(app, long_library());
        let index = |cx: &gpui::VisualTestContext| {
            owner.read_with(cx, |ws, _| {
                ws.config
                    .profiles
                    .iter()
                    .position(|p| Some(p.id) == ws.selected_library_profile())
                    .unwrap()
            })
        };
        cx.simulate_input("node");
        cx.simulate_keystrokes("pagedown");
        assert!(index(cx) > 1);
        cx.simulate_keystrokes("pageup");
        assert_eq!(index(cx), 0);
        owner.update_in(cx, |ws, window, cx| {
            assert_eq!(ws.session_filter.read(cx).value(), "node");
            assert!(ws.session_filter.read(cx).focus_handle().is_focused(window));
            ws.focus_library(window, cx);
        });
        cx.simulate_keystrokes("end pageup");
        assert!(index(cx) < 70);
        cx.simulate_input("node");
        let before = index(cx);
        cx.simulate_keystrokes("pageup");
        assert!(index(cx) + 1 < before);
        cx.simulate_keystrokes("escape");
        assert_eq!(index(cx), before);
    }

    #[gpui::test]
    fn library_search_mouse_release_cannot_select_a_replacement_profile(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, ref mut cx) = filter_workspace(app, long_library());
        let point = owner.read_with(cx, |ws, _| {
            ws.sidebar_scroll.bounds_for_item(1).unwrap().center()
        });
        cx.simulate_mouse_down(point, MouseButton::Left, Default::default());
        owner.update(cx, |ws, cx| {
            ws.config.profiles.swap(0, 1);
            cx.notify();
        });
        cx.run_until_parked();
        cx.simulate_mouse_up(point, MouseButton::Left, Default::default());
        cx.run_until_parked();
        owner.read_with(cx, |ws, _| assert!(ws.library_selection.is_none()));
    }

    #[gpui::test]
    fn filtered_add_opens_the_selected_protocol(app: &mut gpui::TestAppContext) {
        let (_dir, owner, ref mut cx) = filter_workspace(app, library());
        owner.update_in(cx, |ws, window, cx| {
            ws.menu_action(
                MenuAction::FilterType(Some(ConnectionKind::Rdp)),
                window,
                cx,
            );
        });
        cx.run_until_parked();
        let add = cx.debug_bounds("add-connection").unwrap();
        cx.simulate_click(add.center(), Default::default());
        cx.run_until_parked();
        owner.update_in(cx, |ws, window, cx| {
            let Some(crate::app::workspace::Modal::Profile { form, .. }) = ws.modal_in(window)
            else {
                panic!("expected a new profile");
            };
            assert_eq!(form.read(cx).kind, ProfileKind::Rdp);
            assert!(form.read(cx).original.is_none());
        });
    }

    #[gpui::test]
    fn unfiltered_add_offers_all_connection_types(app: &mut gpui::TestAppContext) {
        let config = library();
        let group = config.groups[1].id;
        let (_dir, owner, ref mut cx) = filter_workspace(app, config);
        owner.update_in(cx, |ws, _, _| {
            ws.library_selection = Some(LibraryItem::Group(Some(group)))
        });
        let add = cx.debug_bounds("add-connection").unwrap();
        cx.simulate_click(add.center(), Default::default());
        cx.run_until_parked();
        owner.read_with(cx, |ws, _| {
            assert_eq!(ws.primary.ui.menu.open, Some(Menu::Create))
        });
        assert!(cx.debug_bounds("workspace-popup").is_some());
        cx.simulate_keystrokes("end enter");
        cx.run_until_parked();
        owner.update_in(cx, |ws, window, cx| {
            let Some(crate::app::workspace::Modal::Profile { form, .. }) = ws.modal_in(window)
            else {
                panic!("expected the local connection editor");
            };
            let form = form.read(cx);
            assert_eq!(form.kind, ProfileKind::Local);
            assert_eq!(
                form.profile(&ws.config.profiles, cx).unwrap().group,
                Some(group)
            );
        });
    }

    #[gpui::test]
    fn narrow_library_gives_space_to_addresses_and_keeps_group_actions_in_the_menu(
        app: &mut gpui::TestAppContext,
    ) {
        let mut config = library();
        config.settings.sidebar_connection_details = true;
        let group = config.groups[0].id;
        config.profiles[0].connection = Connection::Ssh(rustterm::config::SshConfig {
            host: "long-service-name.infra.example.test".into(),
            port: 22022,
            username: "operator".into(),
            ..Default::default()
        });
        let (_dir, ws, ref mut cx) = filter_workspace(app, config);
        ws.update_in(cx, |ws, _, cx| {
            ws.primary.ui.panels.sidebar_width = 240.;
            cx.notify();
        });
        cx.run_until_parked();
        let protocol = cx.debug_bounds("profile-type-0").unwrap();
        let address = cx.debug_bounds("profile-address-0").unwrap();
        assert!(address.size.width > px(100.), "{protocol:?} {address:?}");
        assert!(protocol.size.width < px(42.));
        let port = cx.debug_bounds("connection-port").unwrap();
        assert!(
            port.size.width > px(20.) && port.right() <= address.right(),
            "{port:?} {address:?}"
        );
        let title = cx.debug_bounds("group-name-0").unwrap();
        let row = cx.debug_bounds("group-row-0").unwrap();
        assert!(
            (row.right() - title.right()) <= px(13.),
            "{title:?} {row:?}"
        );
        cx.simulate_mouse_down(title.center(), MouseButton::Right, Default::default());
        cx.run_until_parked();
        ws.read_with(cx, |ws, _| {
            assert_eq!(ws.primary.ui.menu.open, Some(Menu::Group(group)));
        });
        cx.simulate_keystrokes("f2");
        ws.read_with(cx, |ws, _| {
            assert!(matches!(ws.primary.ui.dialog.modal,
                Some(super::super::Modal::Group { editing: Some(id), .. }) if id == group));
        });
    }

    #[gpui::test]
    fn filter_restores_selected_connection_and_partial_top_row_after_an_insertion(
        app: &mut gpui::TestAppContext,
    ) {
        let mut config = AppConfig::default();
        config.settings.sidebar_connection_details = true;
        config.profiles = (0..48)
            .map(|i| Profile::local(format!("Build {i}"), LocalConfig::default()))
            .collect();
        let selected = config.profiles.last().unwrap().id;
        let (_dir, owner, ref mut cx) = filter_workspace(app, config);
        owner.update_in(cx, |ws, window, cx| ws.focus_library(window, cx));
        cx.simulate_keystrokes("end");
        cx.run_until_parked();
        owner.update_in(cx, |ws, window, cx| {
            assert_eq!(ws.selected_library_profile(), Some(selected));
            let mut offset = ws.sidebar_scroll.offset();
            assert!(offset.y < px(-100.));
            offset.y += px(7.);
            ws.sidebar_scroll.set_offset(offset);
            ws.session_filter.read(cx).focus_handle().focus(window, cx);
        });
        cx.run_until_parked();
        let position = |ws: &Workspace, cx: &App| {
            let (index, offset) = ws.sidebar_scroll.logical_scroll_top();
            (ws.library_rows(cx)[index].item, offset)
        };
        let before = owner.read_with(cx, position);
        cx.simulate_input("missing");
        cx.run_until_parked();
        owner.update_in(cx, |ws, _, cx| {
            assert!(ws.library_rows(cx).is_empty());
            ws.config
                .profiles
                .insert(0, Profile::local("New", LocalConfig::default()));
        });
        cx.simulate_keystrokes("ctrl-a backspace");
        cx.run_until_parked();
        owner.read_with(cx, |ws, cx| {
            assert_eq!(ws.selected_library_profile(), Some(selected));
            assert_eq!(position(ws, cx), before);
        });
    }

    #[gpui::test]
    fn filter_escape_removes_one_layer_and_clear_resets_both_without_selecting_a_deleted_item(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, ref mut cx) = filter_workspace(app, library());
        owner.update_in(cx, |ws, window, cx| ws.focus_library(window, cx));
        cx.simulate_keystrokes("end");
        let filter_type = |ws: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>| {
            ws.menu_action(
                MenuAction::FilterType(Some(ConnectionKind::Local)),
                window,
                cx,
            );
        };
        owner.update_in(cx, filter_type);
        cx.simulate_input("app");
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        owner.update_in(cx, |ws, window, cx| {
            let field = ws.session_filter.read(cx);
            assert!(field.value().is_empty() && field.focus_handle().is_focused(window));
            assert_eq!(ws.connection_type, Some(ConnectionKind::Local));
        });
        assert!(cx.debug_bounds("clear-filter").is_some());
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        owner.update_in(cx, |ws, window, cx| {
            assert!(ws.connection_type.is_none());
            assert_eq!(
                ws.selected_library_profile(),
                Some(ws.config.profiles[1].id)
            );
            filter_type(ws, window, cx);
        });
        cx.simulate_input("missing");
        cx.run_until_parked();
        owner.update_in(cx, |ws, _, _| {
            ws.config.profiles.remove(1);
        });
        let clear = cx.debug_bounds("clear-filter").unwrap();
        cx.simulate_click(clear.center(), Default::default());
        cx.run_until_parked();
        owner.update_in(cx, |ws, window, cx| {
            assert!(ws.connection_type.is_none());
            let field = ws.session_filter.read(cx);
            assert!(field.value().is_empty() && field.focus_handle().is_focused(window));
            assert!(ws.library_selection.is_none());
            assert_eq!(ws.library_rows(cx).len(), 5);
        });
    }

    #[gpui::test]
    fn filter_arrows_skip_headings_and_keep_the_query_editable(app: &mut gpui::TestAppContext) {
        let config = library();
        let first = config.profiles[0].id;
        let second = config.profiles[1].id;
        let (_dir, owner, ref mut cx) = filter_workspace(app, config);
        cx.simulate_input("project");
        cx.run_until_parked();
        owner.read_with(cx, |ws, _| {
            assert_eq!(ws.selected_library_profile(), Some(first))
        });
        cx.simulate_keystrokes("down");
        cx.run_until_parked();
        owner.update_in(cx, |ws, window, cx| {
            assert_eq!(ws.selected_library_profile(), Some(second));
            assert!(ws.session_filter.read(cx).focus_handle().is_focused(window));
        });
        cx.simulate_keystrokes("up");
        owner.read_with(cx, |ws, _| {
            assert_eq!(ws.selected_library_profile(), Some(first))
        });
        cx.simulate_input("x");
        cx.simulate_keystrokes("down enter");
        cx.run_until_parked();
        owner.read_with(cx, |ws, cx| {
            assert_eq!(ws.session_filter.read(cx).value(), "projectx");
            assert!(ws.selected_library_profile().is_none());
            assert!(ws.selected_filtered_profile(cx).is_none());
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn filter_enter_opens_the_highlighted_connection(app: &mut gpui::TestAppContext) {
        let mut config = library();
        for profile in &mut config.profiles {
            profile.connection = Connection::Local(LocalConfig {
                shell: "/bin/true".into(),
                ..Default::default()
            });
        }
        let second = config.profiles[1].id;
        let (_dir, owner, ref mut cx) = filter_workspace(app, config);
        cx.simulate_input("project");
        cx.simulate_keystrokes("down enter");
        cx.run_until_parked();
        owner.update_in(cx, |ws, window, _| {
            let active = ws.window_focus(window);
            assert_eq!(
                ws.pane_profiles.current(&active).map(|p| p.id),
                Some(second)
            );
        });
    }

    #[gpui::test]
    fn filtered_folds_are_temporary_and_speed_search_uses_visible_rows(
        app: &mut gpui::TestAppContext,
    ) {
        let config = library();
        let second = config.profiles[1].id;
        let (_dir, owner, ref mut cx) = filter_workspace(app, config);
        owner.update_in(cx, |ws, window, cx| ws.focus_library(window, cx));
        cx.simulate_keystrokes("home left");
        owner.update_in(cx, |ws, window, cx| {
            assert_eq!(ws.library_rows(cx).len(), 4);
            ws.session_filter.read(cx).focus_handle().focus(window, cx);
        });
        cx.simulate_input("project");
        cx.run_until_parked();
        let arrow = owner.read_with(cx, |ws, cx| {
            assert_eq!(ws.library_rows(cx).len(), 6);
            let first = ws.sidebar_scroll.bounds_for_item(0).unwrap();
            gpui::point(
                first.left() + px(20.),
                first.center().y + ws.sidebar_scroll.offset().y,
            )
        });
        cx.simulate_click(arrow, Default::default());
        cx.run_until_parked();
        owner.read_with(cx, |ws, cx| assert_eq!(ws.library_rows(cx).len(), 4));
        cx.simulate_input("data");
        owner.read_with(cx, |ws, _| {
            assert_eq!(ws.selected_library_profile(), Some(second))
        });
        cx.simulate_keystrokes("escape home right down down left");
        owner.update_in(cx, |ws, window, cx| {
            assert_eq!(ws.library_rows(cx).len(), 6);
            ws.session_filter.read(cx).focus_handle().focus(window, cx);
        });
        cx.simulate_keystrokes("escape");
        owner.read_with(cx, |ws, cx| assert_eq!(ws.library_rows(cx).len(), 4));
    }

    #[gpui::test]
    fn dropping_a_connection_into_ungrouped_reveals_it(app: &mut gpui::TestAppContext) {
        let mut config = library();
        config.profiles[0].group = None;
        let drag = LibraryDrag {
            id: config.profiles[1].id,
            name: config.profiles[1].name.clone(),
            group: false,
        };
        let (_dir, owner, ref mut cx) = filter_workspace(app, config);
        owner.update_in(cx, |ws, window, cx| ws.focus_library(window, cx));
        cx.simulate_keystrokes("home left");
        owner.update_in(cx, |ws, _, cx| {
            ws.move_library_item(&drag, None, None, cx);
            assert_eq!(
                ws.selected_filtered_profile(cx).map(|p| p.id),
                Some(drag.id)
            );
        });
    }

    #[gpui::test]
    fn type_filter_and_ungrouped_use_the_same_disclosure_rules(app: &mut gpui::TestAppContext) {
        let mut config = library();
        config.profiles[0].group = None;
        let (_dir, owner, ref mut cx) = filter_workspace(app, config);
        owner.update_in(cx, |ws, window, cx| {
            ws.menu_action(
                MenuAction::FilterType(Some(ConnectionKind::Local)),
                window,
                cx,
            );
            ws.focus_library(window, cx);
        });
        cx.simulate_keystrokes("home left");
        owner.read_with(cx, |ws, cx| assert_eq!(ws.library_rows(cx).len(), 4));
        cx.simulate_keystrokes("down enter");
        owner.update_in(cx, |ws, window, cx| {
            assert_eq!(ws.library_rows(cx).len(), 2);
            ws.menu_action(MenuAction::FilterType(None), window, cx);
            assert_eq!(ws.library_rows(cx).len(), 7);
            ws.menu_action(
                MenuAction::FilterType(Some(ConnectionKind::Local)),
                window,
                cx,
            );
            assert_eq!(ws.library_rows(cx).len(), 5);
        });
    }

    #[test]
    fn open_panes_follow_tab_order_and_only_include_live_profile_bindings() {
        let ssh = Profile::local("first", LocalConfig::default());
        let other = Profile::local("second", LocalConfig::default());
        let profiles = PaneProfiles::from_entries([
            (1, ssh.clone()),
            (2, other.clone()),
            (3, ssh.clone()),
            (4, ssh.clone()),
        ]);
        let mut panes =
            HashMap::from([(1, "stopped"), (2, "other"), (3, "running"), (5, "unsaved")]);
        let order = [5, 3, 2, 4, 1];
        let open = open_panes_by_profile(order.into_iter(), &profiles, &panes);
        assert_eq!(open.len(), 2);
        assert_eq!(open[&ssh.id], [&"running", &"stopped"]);
        assert_eq!(open[&other.id], [&"other"]);
        panes.remove(&3);
        let open = open_panes_by_profile(order.into_iter(), &profiles, &panes);
        assert_eq!(open[&ssh.id], [&"stopped"]);
    }

    pub(super) fn library() -> AppConfig {
        let company = Group::new("Company A");
        let other = Group::new("Company B");
        let mut project = Group::new("Project");
        project.parent = Some(company.id);
        let mut second = Group::new("Project");
        second.parent = Some(other.id);
        let mut first_profile = Profile::local("App server", LocalConfig::default());
        first_profile.group = Some(project.id);
        let mut second_profile = Profile::local("Database", LocalConfig::default());
        second_profile.group = Some(second.id);
        AppConfig {
            groups: vec![company, project, other, second],
            profiles: vec![first_profile, second_profile],
            ..AppConfig::default()
        }
    }

    #[test]
    fn collapsed_company_hides_its_subtree_but_keeps_recursive_count() {
        let config = library();
        let collapsed = LibraryFolds {
            normal: HashSet::from([Some(config.groups[0].id)]),
            ..Default::default()
        };
        let sections = library_sections(&config, &collapsed, "", None);
        assert_eq!(sections.len(), 3); // Company A, Company B, its project.
        assert_eq!(sections[0].count, 1);
        assert!(sections[0].collapsed);
        assert_eq!(sections[2].path, "Company B / Project");
        assert_eq!(sections[2].depth, 1);
        assert_eq!(sections[2].profiles[0].1.name, "Database");
    }

    #[test]
    fn filtering_matches_protocol_group_and_complete_ssh_or_rdp_addresses() {
        let mut config = library();
        config.profiles[0].connection = Connection::Ssh(rustterm::config::SshConfig {
            host: "app.example.test".into(),
            username: "deploy".into(),
            port: 2222,
            ..Default::default()
        });
        config.profiles[1].connection = Connection::Rdp(Box::new(rustterm::config::RdpConfig {
            host: "2001:db8::1".into(),
            username: "user".into(),
            domain: Some("LAB".into()),
            ..Default::default()
        }));
        let matches = |query: &str| {
            library_sections(&config, &LibraryFolds::default(), query, None)
                .into_iter()
                .flat_map(|section| section.profiles)
                .map(|(index, _)| index)
                .collect::<Vec<_>>()
        };
        assert_eq!(matches("deploy@app.example.test:2222"), [0]);
        assert_eq!(matches("ssh project app 2222"), [0]);
        assert_eq!(matches(r"project lab\user@[2001:db8::1]:3389"), [1]);
        assert!(matches("rdp deploy").is_empty());
    }

    #[test]
    fn search_uses_ancestor_paths_and_reveals_matches_in_collapsed_groups() {
        let config = library();
        let collapsed = LibraryFolds {
            normal: HashSet::from([Some(config.groups[0].id), Some(config.groups[1].id)]),
            ..Default::default()
        };
        for query in ["company a", "app server", "company a / project"] {
            let sections = library_sections(&config, &collapsed, query, None);
            assert_eq!(sections.len(), 2);
            assert_eq!(sections[0].name, "Company A");
            assert_eq!(sections[1].path, "Company A / Project");
            assert!(!sections[0].collapsed && !sections[1].collapsed);
            assert_eq!(sections[1].profiles[0].1.id, config.profiles[0].id);
        }
        let both = library_sections(&config, &collapsed, "project", None);
        assert_eq!(both.len(), 4);
        assert_ne!(both[1].path, both[3].path);
        assert_eq!(collapsed.normal.len(), 2); // Searching never changes saved collapse choices.
        assert!(library_sections(&config, &collapsed, "missing", None).is_empty());
    }
    #[test]
    fn type_filter_preserves_group_paths_and_reveals_collapsed_matches() {
        let mut config = library();
        config.profiles[0].connection = Connection::Ssh(Default::default());
        let collapsed = LibraryFolds {
            normal: HashSet::from([Some(config.groups[0].id), Some(config.groups[1].id)]),
            ..Default::default()
        };
        let sections = library_sections(&config, &collapsed, "", Some(ConnectionKind::Ssh));
        assert_eq!(sections.len(), 2);
        assert_eq!(sections[0].count, 1);
        assert!(!sections[0].collapsed && !sections[1].collapsed);
        assert_eq!(sections[1].path, "Company A / Project");
        assert_eq!(sections[1].profiles[0].1.id, config.profiles[0].id);
        assert!(
            library_sections(&config, &collapsed, "database", Some(ConnectionKind::Ssh)).is_empty()
        );
        assert!(library_sections(&config, &collapsed, "", Some(ConnectionKind::Rdp)).is_empty());
        let routes = RouteLabels::new(&config);
        assert!(profile_matches(&config.profiles[0], "", "ssh", &routes));
        assert!(profile_matches(
            &config.profiles[1],
            "",
            &ConnectionKind::Local.label().to_lowercase(),
            &routes
        ));
    }
}

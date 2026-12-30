use super::menus::{Menu, MenuAction};
use super::panes::ProfileOpen;
use super::viewport::RowScroll;
use super::{
    Workspace,
    connection_labels::{
        ConnectionRank, SavedLabels, address_label, describe_profile, login_address, target,
    },
};
use crate::app::connection_kind::ConnectionKind;
use crate::app::route_labels::{ConnectionQuery, RouteLabels, matches_terms};
use crate::app::ui;
use crate::app::ui::{Icon, icon, icon_button};
use crate::app::workspace::targets::PaneProfiles;
use gpui::prelude::*;
use gpui::{AnyElement, Context, FontWeight, KeyDownEvent, MouseButton, Window, div, px, rgb};
use rustterm::config::{AppConfig, Connection, Group, Profile, Uuid};
use rustterm::i18n::messages as i18n_key;
use rustterm::i18n::tr;
use std::{
    cell::{OnceCell, RefCell},
    collections::{HashMap, HashSet},
    rc::Rc,
};

mod drag;
pub(super) use drag::LibraryDragPreview;
mod search;
pub(super) use search::LibrarySearch;

#[cfg(test)]
thread_local! { static PROFILE_ROWS_BUILT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }
#[cfg(test)]
thread_local! { static SECTION_BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum LibraryItem {
    Group(Option<Uuid>),
    Profile(Uuid),
}

impl LibraryItem {
    // The ungrouped section owns loose profiles, never top-level groups.
    fn parent(self, config: &AppConfig) -> Option<Self> {
        match self {
            Self::Profile(id) => config
                .profiles
                .iter()
                .find(|p| p.id == id)
                .map(|p| Self::Group(p.group)),
            Self::Group(Some(id)) => config
                .groups
                .iter()
                .find(|g| g.id == id)
                .and_then(|g| g.parent)
                .map(|parent| Self::Group(Some(parent))),
            Self::Group(None) => None,
        }
    }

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
    fn capture(rows: &[LibraryRow], selection: Option<LibraryItem>, scroll: &RowScroll) -> Self {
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
    type_view: Option<TypeView>,
}

// Text search temporarily replaces the tree for the current protocol.
struct TypeView {
    kind: ConnectionKind,
    origin: Option<LibraryPosition>,
    collapsed: HashSet<Option<Uuid>>,
}

impl LibraryFolds {
    fn filtering(query: &str, kind: Option<ConnectionKind>) -> bool {
        !query.trim().is_empty() || kind.is_some()
    }

    fn active(&self, query: &str, kind: Option<ConnectionKind>) -> &HashSet<Option<Uuid>> {
        if Self::filtering(query, kind) {
            &self.filtered
        } else {
            &self.normal
        }
    }

    pub(super) fn forget(&mut self, group: Uuid) {
        self.normal.remove(&Some(group));
        self.filtered.remove(&Some(group));
        if let Some(view) = &mut self.type_view {
            view.collapsed.remove(&Some(group));
        }
    }
}

struct LibraryRow {
    item: LibraryItem,
    parent: Option<Uuid>,
    name: String,
}

struct LibrarySection {
    header: usize,
    id: Option<Uuid>,
    parent: Option<Uuid>,
    name: String,
    path: String,
    depth: usize,
    profiles: Vec<usize>,
    count: usize,
    matched: bool,
    visible: bool,
    collapsed: bool,
}

// Each section contributes one heading before its visible connections.
fn profile_rows<'a>(
    sections: &'a [LibrarySection],
    profiles: &'a [Profile],
) -> impl Iterator<Item = (usize, &'a Profile, &'a str)> {
    sections.iter().flat_map(move |section| {
        (section.header + 1..)
            .zip(&section.profiles)
            .map(move |(row, &index)| (row, &profiles[index], section.path.as_str()))
    })
}

fn open_panes_by_profile<'a, T>(
    pane_order: impl Iterator<Item = usize>,
    profiles: &PaneProfiles,
    pane_at: impl Fn(usize) -> Option<&'a T>,
) -> HashMap<Uuid, Vec<&'a T>> {
    let mut open = HashMap::<_, Vec<_>>::new();
    for id in pane_order {
        if let (Some(profile), Some(pane)) = (profiles.current(&id), pane_at(id)) {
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
fn repeated_names(profiles: &[Profile]) -> HashSet<Uuid> {
    let mut seen = HashMap::new();
    let mut repeated = HashSet::new();
    for profile in profiles {
        if let Some(other) = seen.insert((profile.group, &profile.name), profile.id) {
            repeated.extend([other, profile.id]);
        }
    }
    repeated
}

fn row_details(
    profile: &Profile,
    repeated: &HashSet<Uuid>,
    routes: &RouteLabels<'_>,
) -> (String, Option<String>) {
    if repeated.contains(&profile.id) {
        (
            login_address(&profile.connection, true),
            routes.via(profile),
        )
    } else {
        (target(&profile.connection), None)
    }
}

// Rendering and keyboard navigation share the same visible tree and row order.
fn library_sections(
    config: &AppConfig,
    folds: &LibraryFolds,
    query: &str,
    kind: Option<ConnectionKind>,
) -> Vec<LibrarySection> {
    indexed_sections(config, folds, query, kind, &mut SavedLabels::default())
}

fn indexed_sections(
    config: &AppConfig,
    folds: &LibraryFolds,
    query: &str,
    kind: Option<ConnectionKind>,
    labels: &mut SavedLabels,
) -> Vec<LibrarySection> {
    #[cfg(test)]
    SECTION_BUILDS.update(|n| n + 1);
    let routes = RouteLabels::new(config);
    let collapsed = folds.active(query, kind);
    let mut profiles: HashMap<_, Vec<_>> = HashMap::new();
    for (index, profile) in config
        .profiles
        .iter()
        .enumerate()
        .filter(|(_, p)| kind.is_none_or(|kind| ConnectionKind::of(&p.connection) == kind))
    {
        profiles.entry(profile.group).or_default().push(index);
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
                .filter(|&index| {
                    query.is_empty()
                        || labels
                            .get(&config.profiles[index], id.map(|_| path.as_str()), &routes)
                            .matches(&config.profiles[index], query)
                })
                .collect();
            let matched = !profiles.is_empty()
                || (kind.is_none()
                    && (query.is_empty() || matches_terms(&path.to_lowercase(), query)));
            LibrarySection {
                header: 0,
                id,
                parent,
                name,
                depth,
                count: profiles.len(),
                matched,
                visible: matched,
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
            sections[parent].visible |= sections[index].visible;
        }
    }
    let mut hidden_depth = None;
    let mut header = 0;
    sections.retain_mut(|section| {
        if section.id.is_none() && section.profiles.is_empty() {
            return false;
        }
        if hidden_depth.is_some_and(|depth| section.depth > depth) {
            return false;
        }
        hidden_depth = None;
        if !section.visible {
            return false;
        }
        if section.collapsed {
            hidden_depth = Some(section.depth);
            // Keep the recursive count, but omit hidden rows for all consumers.
            section.profiles.clear();
        }
        section.header = header;
        header += 1 + section.profiles.len();
        true
    });
    sections
}

// The cached tree only references profiles by index. Live session state and
// connection details are read from the workspace for the rows being painted.
#[derive(Default)]
pub(super) struct LibraryCache {
    pub(super) labels: RefCell<SavedLabels>,
    // A retry may restore the user's choice only while the same tree is displayed.
    pub(super) rejected_selection: Option<LibraryItem>,
    tree: RefCell<Option<Rc<LibraryTree>>>,
    repeated: OnceCell<HashSet<Uuid>>,
}

impl LibraryCache {
    fn invalidate_tree(&mut self) {
        self.tree.get_mut().take();
        self.rejected_selection = None;
    }
}

struct LibraryTree {
    details: bool,
    profiles: usize,
    has_profiles: bool,
    sections: Vec<LibrarySection>,
    positions: HashMap<LibraryItem, usize>,
    edges: Rc<[gpui::Pixels]>,
    rows: OnceCell<Rc<[LibraryRow]>>,
    matches: RefCell<Option<search::Matches>>,
}

impl LibraryTree {
    fn filter_choices(&self, current: Option<usize>) -> impl Iterator<Item = usize> {
        self.sections.iter().flat_map(move |section| {
            let header = section.header;
            // A folded heading stands in for hidden matches, including empty
            // subgroups when the search found no connections.
            let heading = current == Some(header)
                || (section.collapsed && section.count != 0)
                || (!self.has_profiles && (section.matched || section.collapsed));
            let start = if heading { header } else { header + 1 };
            start..header + 1 + section.profiles.len()
        })
    }
}

impl Workspace {
    fn library_tree(&self) -> Rc<LibraryTree> {
        let details = self.config.settings.sidebar_connection_details;
        let profiles = &self.config.profiles;
        let mut cache = self.library_cache.tree.borrow_mut();
        if let Some(tree) = cache.as_ref()
            && tree.details == details
            && tree.profiles == profiles.len()
        {
            return tree.clone();
        }
        let sections = indexed_sections(
            &self.config,
            &self.library_folds,
            &self.connection_query.text,
            self.connection_type,
            &mut self.library_cache.labels.borrow_mut(),
        );
        let mut positions = HashMap::new();
        let mut edges = vec![px(0.)];
        let mut top = px(0.);
        for section in &sections {
            let heading = LibraryItem::Group(section.id);
            let items = section
                .profiles
                .iter()
                .map(|&i| LibraryItem::Profile(profiles[i].id));
            for item in std::iter::once(heading).chain(items) {
                positions.insert(item, edges.len() - 1);
                top += item.height(details);
                edges.push(top);
            }
        }
        let tree = Rc::new(LibraryTree {
            details,
            profiles: profiles.len(),
            has_profiles: sections.iter().any(|section| section.count != 0),
            sections,
            positions,
            edges: edges.into(),
            rows: OnceCell::new(),
            matches: RefCell::default(),
        });
        *cache = Some(tree.clone());
        tree
    }

    fn active_folds(&mut self) -> &mut HashSet<Option<Uuid>> {
        self.library_cache.invalidate_tree();
        if LibraryFolds::filtering(&self.connection_query.text, self.connection_type) {
            &mut self.library_folds.filtered
        } else {
            &mut self.library_folds.normal
        }
    }

    fn toggle_library_group(&mut self, group: Option<Uuid>) {
        let folds = self.active_folds();
        if !folds.remove(&group) {
            folds.insert(group);
        }
    }

    pub(super) fn escape_connection_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let filter = self.session_filter.read(cx);
        // Keep typing in the field until Escape is pressed with no filters left.
        if !filter.value().is_empty() || filter.edit_rejected() {
            self.session_filter
                .update(cx, |input, cx| input.replace_value("", cx));
        } else if self.connection_type.is_some() {
            self.apply_connection_filter(None, cx);
            cx.notify();
        } else {
            self.leave_library(window, cx);
        }
    }

    pub(super) fn clear_connection_filter(&mut self, cx: &mut Context<Self>) {
        self.session_filter.update(cx, |input, cx| input.clear(cx));
        self.apply_connection_filter(None, cx);
    }

    fn reuse_type_view(&mut self) -> bool {
        let type_only = self.connection_query.text.is_empty();
        let previous = self.library_folds.type_view.take();
        let Some(kind) = self.connection_type else {
            return false;
        };
        let Some(mut view) = previous.filter(|view| view.kind == kind) else {
            // A protocol selected during a search has no previous tree to restore.
            self.library_folds.type_view = type_only.then(|| TypeView {
                kind,
                origin: None,
                collapsed: HashSet::new(),
            });
            return false;
        };
        if type_only {
            if let Some(origin) = view.origin.take() {
                self.library_folds.filtered = std::mem::take(&mut view.collapsed);
                self.restore_library_position(origin);
            }
        } else {
            view.origin.get_or_insert_with(|| {
                let rows = search::visible_rows(&self.config, &self.library_folds, "", Some(kind));
                view.collapsed = std::mem::take(&mut self.library_folds.filtered);
                LibraryPosition::capture(&rows, self.library_selection, &self.sidebar_scroll)
            });
        }
        self.library_folds.type_view = Some(view);
        type_only
    }

    pub(super) fn apply_connection_filter(
        &mut self,
        kind: Option<ConnectionKind>,
        cx: &mut Context<Self>,
    ) {
        let query = ConnectionQuery::new(self.session_filter.read(cx).value());
        if self.connection_type == kind && self.connection_query == query {
            if !self.session_filter.read(cx).edit_rejected()
                && let Some(item) = self.library_cache.rejected_selection.take()
            {
                self.library_selection.get_or_insert(item);
            }
            return;
        }
        self.connection_type = kind;
        self.connection_query = query;
        self.library_cache.invalidate_tree();
        if self.reuse_type_view() {
            return;
        }
        let query = self.connection_query.text.as_str();
        self.library_folds.filtered.clear();
        if LibraryFolds::filtering(query, self.connection_type) {
            self.library_filter_origin.get_or_insert_with(|| {
                // The input already contains the new query, but the scroll handle
                // still describes the unfiltered tree.
                let rows = search::visible_rows(&self.config, &self.library_folds, "", None);
                LibraryPosition::capture(&rows, self.library_selection, &self.sidebar_scroll)
            });
            let tree = self.library_tree();
            if !tree.has_profiles {
                self.reveal_library_row(&self.library_rows(), tree.filter_choices(None).next());
                return;
            }
            self.library_selection = profile_rows(&tree.sections, &self.config.profiles)
                .min_by_key(|(_, profile, path)| {
                    ConnectionRank::profile(profile, &self.connection_query)
                        .with_group(Some(path), query)
                })
                .map(|(index, profile, _)| {
                    self.sidebar_scroll.scroll_to_item(index);
                    LibraryItem::Profile(profile.id)
                });
        } else if let Some(origin) = self.library_filter_origin.take() {
            self.restore_library_position(origin);
        }
    }

    fn restore_library_position(&mut self, origin: LibraryPosition) {
        let tree = self.library_tree();
        self.library_selection = origin
            .selection
            .filter(|id| tree.positions.contains_key(id));
        let index = origin
            .top
            .and_then(|item| tree.positions.get(&item).copied())
            .unwrap_or(origin.index)
            .min(tree.edges.len() - 1);
        let offset = origin.offset - tree.edges[index];
        // Forget any pending scroll to a temporary search result.
        self.sidebar_scroll.set_offset(gpui::point(px(0.), offset));
    }

    fn move_filter_selection(&mut self, event: &KeyDownEvent) {
        let rows = self.library_rows();
        let current = self.library_index(None);
        let choices: Vec<_> = self.library_tree().filter_choices(current).collect();
        self.move_library_selection(&rows, current, Some(&choices), event);
    }

    fn library_index(&self, choices: Option<&[usize]>) -> Option<usize> {
        self.library_tree()
            .positions
            .get(&self.library_selection?)
            .copied()
            .filter(|index| choices.is_none_or(|indices| indices.binary_search(index).is_ok()))
    }

    fn move_library_selection(
        &mut self,
        rows: &[LibraryRow],
        current: Option<usize>,
        choices: Option<&[usize]>,
        event: &KeyDownEvent,
    ) {
        if !ui::can_move_selection(event, current) {
            return;
        }
        let key = event.keystroke.key.as_str();
        let page = self
            .sidebar_scroll
            .bottom_item()
            .saturating_sub(self.sidebar_scroll.top_item());
        let next = match choices {
            Some(matches) => ui::speed_search::destination(key, matches, current, page),
            None if key == "up" && current.is_none() => rows.len().checked_sub(1),
            None => ui::list_destination(key, current, rows.len(), page),
        };
        self.reveal_library_row(rows, next);
    }

    fn reveal_library_row(&mut self, rows: &[LibraryRow], index: Option<usize>) {
        self.library_selection = index.map(|index| rows[index].item);
        if let Some(index) = index {
            self.sidebar_scroll.scroll_to_item(index);
        }
    }

    fn click_library_row(
        &mut self,
        item: LibraryItem,
        event: &gpui::ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The OS counts nearby clicks even when the list moved between them.
        let previous = self.library_selection.replace(item);
        self.clear_library_search(cx);
        self.release_rdp_control(cx);
        self.focus_library(window, cx);
        if event.click_count() == 2 && previous == Some(item) {
            match item {
                LibraryItem::Group(group) => self.toggle_library_group(group),
                LibraryItem::Profile(id) => {
                    if let Some(profile) = self.config.profiles.iter().find(|p| p.id == id).cloned()
                    {
                        self.open_or_focus_profile(profile, window, cx);
                    }
                }
            }
        }
        window.refresh();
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
        let navigating_filter = (vertical || key == "enter")
            && filter.focus_handle().is_focused(window)
            && !filter.has_pending_input();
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
            || input.has_pending_input()
        {
            return false;
        }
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
        let field = if navigating_filter {
            &self.session_filter
        } else {
            &self.library_search.query
        };
        // Keep the original keyboard target until the drag is dropped or cancelled.
        if cx.has_active_drag() && key != "escape" {
            cx.stop_propagation();
            window.prevent_default();
            return true;
        }
        if ui::speed_search::handle_rejected_key(field, event, window, cx) {
            return true;
        }
        if navigating_filter && vertical {
            self.move_filter_selection(event);
            cx.stop_propagation();
            window.prevent_default();
            window.refresh();
            return true;
        }
        let input = self.library_search.query.read(cx);
        let query = input.value().trim();
        let searching = !query.is_empty() || input.edit_rejected();
        let moving = vertical || (!searching && matches!(key, "home" | "end"));
        if !moving
            && !context_menu
            && !matches!(key, "enter" | "escape" | "left" | "right" | "f2" | "delete")
        {
            return false;
        }
        let rows = self.library_rows();
        let matches = searching.then(|| self.library_matches(query));
        let activating = context_menu
            || key == "enter"
            || (!searching && matches!(key, "left" | "right" | "f2" | "delete"));
        let current = self.library_index(matches.as_deref()).filter(|&row| {
            !activating || (!event.is_held && self.sidebar_scroll.ensure_visible(row, window))
        });
        if moving {
            // An arrow can dismiss a rejected first paste and resume normal browsing.
            if !searching {
                self.library_search.origin = None;
            }
            self.move_library_selection(&rows, current, matches.as_deref(), event);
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
                    if let Some(index) = current {
                        let item = rows[index].item;
                        self.clear_library_search(cx);
                        match item {
                            LibraryItem::Group(group) if searching || navigating_filter => {
                                self.active_folds().remove(&group);
                            }
                            LibraryItem::Group(group) => self.toggle_library_group(group),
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
                                if self.active_folds().insert(group) => {}
                            ("right", LibraryItem::Group(group))
                                if self.active_folds().remove(&group) => {}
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
                        if next.is_some() {
                            self.reveal_library_row(&rows, next);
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
                                self.edit_profile(profile.into(), window, cx);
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
                            self.leave_library(window, cx);
                        }
                    }
                }
                _ => return false,
            }
        }
        cx.stop_propagation();
        window.prevent_default();
        window.refresh();
        true
    }

    // Use visible siblings, not config order. Removing a group also reparents
    // its children, so the same row number may belong to a different branch.
    pub(super) fn selection_after_deleting(
        &self,
        item: LibraryItem,
        cx: &gpui::App,
    ) -> Option<LibraryItem> {
        if self.library_selection != Some(item) {
            return self.library_selection;
        }
        let rows = self.library_rows();
        let index = self.library_index(None)?;
        // Speed search leaves unrelated rows visible. Follow its navigation order.
        let query = self.library_search.query.read(cx).accepted_value()?.trim();
        if !query.is_empty() {
            let matches = self.library_matches(query);
            let current = matches.binary_search(&index).ok()?;
            return matches
                .get(current + 1)
                .or_else(|| matches[..current].last())
                .map(|&row| rows[row].item);
        }
        rows[index + 1..]
            .iter()
            .chain(rows[..index].iter().rev())
            .find(|row| {
                row.parent == rows[index].parent
                    && matches!(
                        (item, row.item),
                        (LibraryItem::Profile(_), LibraryItem::Profile(_))
                            | (LibraryItem::Group(_), LibraryItem::Group(Some(_)))
                    )
            })
            .map(|row| row.item)
            .or_else(|| item.parent(&self.config))
    }

    pub(super) fn select_visible_library_item(&mut self, selection: Option<LibraryItem>) {
        // Removal shifts row positions and the saved actions' profile indices.
        self.invalidate_connection_results();
        if self.library_selection != selection {
            let rows = self.library_rows();
            let index = rows.iter().position(|row| Some(row.item) == selection);
            self.reveal_library_row(&rows, index);
        }
    }

    pub(super) fn reveal_library_item(&mut self, item: LibraryItem) {
        // Moving a group to the root changes its path even with no ancestors
        // to expand. Re-evaluate the active filter before selecting it.
        self.invalidate_connection_results();
        let parent = item.parent(&self.config);
        let mut ancestor = parent;
        for _ in 0..=self.config.groups.len() {
            let Some(LibraryItem::Group(group)) = ancestor else {
                break;
            };
            self.active_folds().remove(&group);
            ancestor = LibraryItem::Group(group).parent(&self.config);
        }
        // Renaming or moving can remove the filter match. Keep the query
        // and reveal the parent if it is still one of the visible rows.
        let rows = self.library_rows();
        let index = rows
            .iter()
            .position(|row| row.item == item)
            .or_else(|| rows.iter().position(|row| Some(row.item) == parent));
        self.reveal_library_row(&rows, index);
    }

    pub(super) fn library_input_pending(&self, cx: &gpui::App) -> bool {
        self.session_filter.read(cx).has_pending_input()
            || self.library_search.query.read(cx).has_pending_input()
    }

    fn preserve_library_input(
        &mut self,
        event: &gpui::MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(event.button, MouseButton::Left | MouseButton::Right)
            && self.library_input_pending(cx)
        {
            window.prevent_default();
            cx.stop_propagation();
        }
    }

    fn library_heading(
        &self,
        section: &LibrarySection,
        group_index: usize,
        indent: f32,
        speed_query: &str,
        cx: &Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let group = section.id;
        let parent = section.parent;
        let name = &section.name;
        let path = &section.path;
        let count = section.count;
        let collapsed = section.collapsed;
        let heading_path = path.clone();
        let heading = div()
            .id(group.map_or_else(
                || "ungrouped".into(),
                |id| gpui::ElementId::from((gpui::ElementId::from(id), "library-group")),
            ))
            .debug_selector(move || format!("group-row-{group_index}"))
            .relative()
            .h(LibraryItem::Group(group).height(false))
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
                            .debug_selector(move || format!("group-disclosure-{group_index}"))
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
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(ui::first_click(cx, move |this, window, cx| {
                                this.clear_library_search(cx);
                                this.library_selection = Some(LibraryItem::Group(group));
                                this.release_rdp_control(cx);
                                this.focus_library(window, cx);
                                this.toggle_library_group(group);
                                cx.stop_propagation();
                                window.refresh();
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
                                if self.connection_query.text.is_empty() {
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
                        self.draggable_library_row(
                            d,
                            LibraryItem::Group(Some(id)),
                            name.clone(),
                            cx,
                        )
                    })
                    .on_click(
                        cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                            this.click_library_row(LibraryItem::Group(group), event, window, cx);
                        }),
                    ),
            );
        self.library_drop_target(heading, LibraryItem::Group(group), parent, cx)
    }

    pub(super) fn render_sidebar(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        #[cfg(test)]
        PROFILE_ROWS_BUILT.set(0);
        let sidebar_id = ui::press_scope("connection-sidebar", window, cx);
        let query = self.connection_query.text.as_str();
        let speed_query = self.library_search.query.read(cx).value().trim();
        let selected = self.selected_library_profile();
        let show_details = self.config.settings.sidebar_connection_details;
        let filter_label = self
            .connection_type
            .map_or(tr(i18n_key::WORKSPACE_ALL_TYPES), ConnectionKind::label);
        let sidebar = div()
            .id(sidebar_id)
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
                    .capture_any_mouse_down(cx.listener(Self::preserve_library_input))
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
                    .min_h(px(32.))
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
                    .child(
                        div()
                            .debug_selector(|| "connection-filter-icon".into())
                            .pl_2()
                            .flex()
                            .items_center()
                            .h(px(30.))
                            .cursor_text()
                            .capture_any_mouse_down(cx.listener(Self::preserve_library_input))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, window, cx| {
                                    this.session_filter
                                        .read(cx)
                                        .focus_handle()
                                        .focus(window, cx);
                                    cx.stop_propagation();
                                }),
                            )
                            .child(icon(Icon::Search).size(px(12.))),
                    )
                    .child(div().flex_1().min_w_0().child(self.session_filter.clone()))
                    .child(
                        div()
                            .id("connection-type-filter")
                            .debug_selector(|| "connection-type-filter".into())
                            .capture_any_mouse_down(cx.listener(Self::preserve_library_input))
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
                    .when(LibraryFolds::filtering(query, self.connection_type), |d| {
                        d.child(
                            icon_button(
                                "clear-filter",
                                Icon::Close,
                                i18n_key::WORKSPACE_CLEAR_FILTER,
                            )
                            .debug_selector(|| "clear-filter".into())
                            .capture_any_mouse_down(cx.listener(Self::preserve_library_input))
                            .on_click(cx.listener(
                                |this, _, window, cx| {
                                    this.session_filter
                                        .update(cx, |input, cx| input.choose_value("", window, cx));
                                    this.apply_connection_filter(None, cx);
                                },
                            )),
                        )
                    }),
            );
        let library = self.library_tree();
        let sections = &library.sections;
        let has_matches = !sections.is_empty();
        let selected_row = self
            .library_selection
            .and_then(|item| library.positions.get(&item).copied());
        let search = self.render_library_search(selected_row, window, cx);
        let viewport = self.sidebar_scroll.bounds();
        let height = if viewport.is_empty() {
            window.viewport_size().height
        } else {
            viewport.size.height
        };
        let (tree, visible, after) =
            self.sidebar_scroll
                .layout(&library.edges, selected_row, height);
        let mut tree = tree
            .id("session-tree")
            .capture_any_mouse_down(cx.listener(Self::preserve_library_input))
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .map(ui::preserve_scroll_axes)
            .track_scroll(&self.sidebar_scroll.handle)
            .pb_2();
        let routes = RouteLabels::new(&self.config);
        let open_by_profile = std::cell::LazyCell::new(|| {
            open_panes_by_profile(
                self.all_tabs().flat_map(|tab| tab.layout.pane_ids()),
                &self.pane_profiles,
                |id| self.panes.get(&id),
            )
        });
        let first = sections
            .partition_point(|section| section.header + section.profiles.len() < visible.start);
        for (group_index, section) in sections.iter().enumerate().skip(first) {
            let header = section.header;
            let start = header + 1;
            if header >= visible.end {
                break;
            }
            let depth = section.depth;
            let indent = if query.is_empty() {
                (depth.min(12) as f32 * 14.).min(self.primary.ui.panels.sidebar_width * 0.2)
            } else {
                0.
            };
            if visible.contains(&header) {
                tree =
                    tree.child(self.library_heading(section, group_index, indent, speed_query, cx));
            }
            let path = &section.path;
            let skip = visible.start.saturating_sub(start);
            let take = visible.end.saturating_sub(start + skip);
            for &index in section.profiles.iter().skip(skip).take(take) {
                let profile = &self.config.profiles[index];
                #[cfg(test)]
                PROFILE_ROWS_BUILT.update(|count| count + 1);
                let id = profile.id;
                let glyph = Icon::for_connection(&profile.connection);
                let (address, route) = if show_details {
                    let repeated = self
                        .library_cache
                        .repeated
                        .get_or_init(|| repeated_names(&self.config.profiles));
                    let (address, route) = row_details(profile, repeated, &routes);
                    (Some(address), route)
                } else {
                    (None, None)
                };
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
                                .when_some(address, |row, address| {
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
                                            .child(address_label(address).flex_1().debug_selector(
                                                move || format!("profile-address-{index}"),
                                            )),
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
                                this.click_library_row(LibraryItem::Profile(id), event, window, cx);
                            }),
                        )
                        .map(|row| {
                            let item = LibraryItem::Profile(id);
                            let row =
                                self.draggable_library_row(row, item, profile.name.clone(), cx);
                            self.library_drop_target(row, item, profile.group, cx)
                        }),
                );
            }
        }
        if after > px(0.) {
            tree = tree.child(div().h(after));
        }
        if !library.has_profiles && (query.is_empty() || !has_matches) {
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
            .child(ui::scrollable(
                tree,
                Some(self.sidebar_scroll.handle.clone()),
            ))
            .child(search)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::workspace::test_support::workspace;
    use crate::app::{repeat_key, second_click};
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
    fn connection_filter_icon_takes_typing_from_the_library(app: &mut gpui::TestAppContext) {
        let (_dir, owner, ref mut cx) = filter_workspace(app, library());
        let group = cx.debug_bounds("group-name-2").unwrap().center();
        cx.simulate_click(group, Default::default());
        let icon = cx.debug_bounds("connection-filter-icon").unwrap().center();
        cx.simulate_click(icon, Default::default());
        cx.simulate_input("project");
        cx.run_until_parked();
        owner.read_with(cx, |ws, cx| {
            assert_eq!(ws.session_filter.read(cx).value(), "project");
            assert!(ws.selected_library_profile().is_some());
        });
    }

    #[gpui::test]
    fn escape_clears_the_filter_before_returning_input_to_the_session(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, ref mut cx) = filter_workspace(app, library());
        cx.simulate_input("project");
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        cx.update(|window, cx| {
            let field = owner.read(cx).session_filter.read(cx);
            assert!(field.value().is_empty());
            assert!(
                field.focus_handle().is_focused(window),
                "typing would go to the session"
            );
        });
        cx.simulate_keystrokes("ctrl-z");
        owner.read_with(cx, |ws, cx| {
            assert_eq!(ws.session_filter.read(cx).value(), "project")
        });
        cx.simulate_keystrokes("escape escape");
        cx.run_until_parked();
        cx.update(|window, cx| {
            assert!(owner.read(cx).session_focus(window, cx).is_focused(window))
        });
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
    fn library_search_prefers_the_complete_visible_name_and_keeps_other_matches_reachable(
        app: &mut gpui::TestAppContext,
    ) {
        let mut config = library();
        config.profiles[0].name = "Build-backup".into();
        config.profiles[1].name = "Build".into();
        let [backup, build] = [0, 1].map(|i| Some(LibraryItem::Profile(config.profiles[i].id)));
        let (_dir, owner, ref mut cx) = filter_workspace(app, config);
        owner.update_in(cx, |ws, window, cx| ws.focus_library(window, cx));
        cx.simulate_keystrokes("home");
        let selected =
            |cx: &gpui::VisualTestContext| owner.read_with(cx, |ws, _| ws.library_selection);
        let origin = selected(cx);
        cx.simulate_input("buil");
        assert_eq!(selected(cx), backup);
        cx.simulate_input("d");
        assert_eq!(selected(cx), build);
        cx.simulate_keystrokes("down");
        assert_eq!(selected(cx), backup);
        cx.simulate_keystrokes("up");
        assert_eq!(selected(cx), build);
        cx.simulate_keystrokes("escape");
        assert_eq!(selected(cx), origin);
    }

    #[gpui::test]
    fn library_search_reuses_matches_until_the_query_or_tree_changes(
        app: &mut gpui::TestAppContext,
    ) {
        let config = library();
        let group = |index: usize| Some(LibraryItem::Group(Some(config.groups[index].id)));
        let (_dir, owner, ref mut cx) = filter_workspace(app, config.clone());
        owner.update_in(cx, |ws, window, cx| ws.focus_library(window, cx));
        cx.simulate_keystrokes("home");
        let selected =
            |cx: &gpui::VisualTestContext| owner.read_with(cx, |ws, _| ws.library_selection);
        search::MATCH_SCANS.set(0);
        cx.simulate_input("j");
        assert_eq!(selected(cx), group(1));
        cx.simulate_keystrokes("down");
        assert_eq!(selected(cx), group(3));
        cx.simulate_keystrokes("up");
        assert_eq!(selected(cx), group(1));
        assert_eq!(
            search::MATCH_SCANS.get(),
            1,
            "navigation rescanned the tree"
        );

        owner.update(cx, |ws, cx| {
            ws.toggle_library_group(Some(config.groups[0].id));
            cx.notify();
        });
        cx.simulate_keystrokes("down");
        assert_eq!(selected(cx), group(3));
        assert_eq!(search::MATCH_SCANS.get(), 2);
        cx.simulate_input("x");
        assert_eq!(selected(cx), None);
        assert_eq!(search::MATCH_SCANS.get(), 3);
    }

    #[gpui::test]
    fn library_switching_windows_preserves_an_unmatched_search(app: &mut gpui::TestAppContext) {
        let config = library();
        let target = config.profiles[1].id;
        let (_dir, owner, ref mut cx) = filter_workspace(app, config);
        owner.update_in(cx, |ws, window, cx| ws.focus_library(window, cx));
        cx.simulate_input("data");
        assert_eq!(
            owner.read_with(cx, |ws, _| ws.selected_library_profile()),
            Some(target)
        );
        cx.simulate_input("x");
        cx.deactivate_window();
        cx.run_until_parked();
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        cx.simulate_keystrokes("shift-f10");
        owner.read_with(cx, |ws, _| assert!(ws.primary.ui.menu.open.is_none()));
        cx.simulate_keystrokes("backspace shift-f10");
        owner.read_with(cx, |ws, _| {
            assert_eq!(ws.primary.ui.menu.open, Some(Menu::Profile(target)));
        });
    }

    #[gpui::test]
    fn library_search_escape_restores_the_row_after_a_rejected_first_paste(
        app: &mut gpui::TestAppContext,
    ) {
        let config = library();
        let first = config.profiles[0].id;
        let last = config.profiles[1].id;
        let (_dir, owner, ref mut cx) = filter_workspace(app, config);
        owner.update_in(cx, |ws, window, cx| ws.focus_library(window, cx));
        cx.simulate_keystrokes("end");
        let selected = |cx: &gpui::VisualTestContext| {
            owner.read_with(cx, |ws, _| ws.selected_library_profile())
        };
        assert_eq!(selected(cx), Some(last));
        crate::app::text_input::paste_oversized_text(cx);
        assert_eq!(selected(cx), None);
        cx.simulate_keystrokes("escape");
        assert_eq!(selected(cx), Some(last));

        crate::app::text_input::paste_oversized_text(cx);
        cx.simulate_keystrokes("down down down");
        assert_eq!(selected(cx), Some(first));
        cx.simulate_input("database");
        assert_eq!(selected(cx), Some(last));
        cx.simulate_keystrokes("escape");
        assert_eq!(selected(cx), Some(first));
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
    fn sidebar_reuses_groups_while_scrolling_and_reloads_on_profile_change(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, ref mut cx) = filter_workspace(app, long_library());
        cx.run_until_parked();
        SECTION_BUILDS.set(0);
        owner.update(cx, |ws, cx| {
            ws.sidebar_scroll.scroll_to_item(72);
            cx.notify();
        });
        cx.run_until_parked();
        let bounds = cx.debug_bounds("profile-type-71").unwrap();
        assert!(ui::fully_visible(
            bounds,
            owner.read_with(cx, |ws, _| ws.sidebar_scroll.bounds())
        ));
        assert_eq!(SECTION_BUILDS.get(), 0);
        owner.update(cx, |ws, cx| {
            ws.config.profiles.truncate(1);
            ws.invalidate_connection_results();
            cx.notify();
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("profile-type-0").is_some());
        assert!(cx.debug_bounds("profile-type-71").is_none());
    }

    #[gpui::test]
    fn long_library_builds_only_visible_rows_when_jumping_between_groups(
        app: &mut gpui::TestAppContext,
    ) {
        let mut config = long_library();
        config.settings.sidebar_connection_details = true;
        for (index, profiles) in config.profiles.chunks_mut(12).enumerate() {
            let group = Group::new(format!("Site {index}"));
            for profile in profiles {
                profile.group = Some(group.id);
            }
            config.groups.push(group);
        }
        let (_dir, owner, ref mut cx) = filter_workspace(app, config);
        owner.update_in(cx, |ws, window, cx| ws.focus_library(window, cx));
        for (key, selector) in [
            ("home", "profile-type-0"),
            ("end", "profile-type-71"),
            ("home", "profile-type-0"),
        ] {
            cx.simulate_keystrokes(key);
            cx.run_until_parked();
            let viewport = owner.read_with(cx, |ws, _| ws.sidebar_scroll.bounds());
            let visible = (f32::from(viewport.size.height) / 32.).ceil() as usize;
            assert!(ui::fully_visible(
                cx.debug_bounds(selector).unwrap(),
                viewport
            ));
            let built = PROFILE_ROWS_BUILT.get();
            assert!(
                (1..=visible + 4).contains(&built),
                "{key}: built {built} rows"
            );
        }
    }

    #[gpui::test]
    fn library_scrollbar_and_wheel_repaint_distant_rows(app: &mut gpui::TestAppContext) {
        let mut config = long_library();
        config.settings.sidebar_connection_details = true;
        let (_dir, owner, ref mut cx) = filter_workspace(app, config);
        let scroll = owner.read_with(cx, |ws, _| ws.sidebar_scroll.clone());
        let viewport = scroll.bounds();
        let top = gpui::point(viewport.right() - px(6.), viewport.top() + px(8.));
        let bottom = gpui::point(top.x, viewport.bottom() - px(1.));
        cx.simulate_mouse_down(top, MouseButton::Left, Default::default());
        cx.simulate_mouse_move(bottom, MouseButton::Left, Default::default());
        cx.simulate_mouse_up(bottom, MouseButton::Left, Default::default());
        cx.run_until_parked();
        assert_eq!(scroll.offset().y, -scroll.handle.max_offset().y);
        assert!(ui::fully_visible(
            cx.debug_bounds("profile-type-71").unwrap(),
            viewport
        ));
        cx.simulate_event(gpui::ScrollEvent {
            position: viewport.center(),
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), scroll.handle.max_offset().y)),
            ..Default::default()
        });
        cx.run_until_parked();
        assert_eq!(scroll.offset().y, px(0.));
        assert!(ui::fully_visible(
            cx.debug_bounds("profile-type-0").unwrap(),
            viewport
        ));
    }

    #[gpui::test]
    fn saved_connection_is_selected_and_visible_at_the_end_of_a_long_group(
        app: &mut gpui::TestAppContext,
    ) {
        let mut config = long_library();
        let group = Group::new("Work");
        let id = group.id;
        for profile in &mut config.profiles {
            profile.group = Some(id);
        }
        config.groups.push(group);
        let (_dir, owner, ref mut cx) = filter_workspace(app, config);
        owner.update_in(cx, |ws, window, cx| {
            ws.focus_library(window, cx);
        });
        cx.simulate_keystrokes("home left");
        cx.run_until_parked();
        owner.update_in(cx, |ws, window, cx| {
            assert_eq!(ws.selected_library_group(), Some(id));
            assert_eq!(ws.library_rows().len(), 1);
            ws.edit_profile(ConnectionKind::Local.into(), window, cx);
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        owner.read_with(cx, |ws, _| {
            assert!(ws.primary.ui.dialog.modal.is_none());
            assert_eq!(ws.config.profiles.len(), 73);
            let added = ws.config.profiles.last().unwrap();
            assert_eq!(added.group, Some(id));
            assert_eq!(ws.selected_library_profile(), Some(added.id));
            let index = ws.library_index(None).unwrap();
            let scroll = &ws.sidebar_scroll;
            assert!(ui::fully_visible(
                scroll.bounds_for_item(index).unwrap() + scroll.offset(),
                scroll.bounds(),
            ));
        });
    }

    #[gpui::test]
    fn subgroup_editor_opens_the_branch_only_after_save(app: &mut gpui::TestAppContext) {
        let config = library();
        let parent = config.groups[0].id;
        let (_dir, owner, ref mut cx) = filter_workspace(app, config);
        owner.update_in(cx, |ws, window, cx| {
            ws.focus_library(window, cx);
        });
        cx.simulate_keystrokes("home left");
        cx.run_until_parked();
        let open = |cx: &mut gpui::VisualTestContext| {
            owner.update_in(cx, |ws, window, cx| {
                ws.edit_group(None, Some(parent), window, cx)
            });
            cx.run_until_parked();
        };
        open(cx);
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        owner.read_with(cx, |ws, _| {
            assert!(ws.primary.ui.dialog.modal.is_none());
            assert!(ws.library_folds.normal.contains(&Some(parent)));
        });
        open(cx);
        cx.simulate_input("Operations");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        owner.read_with(cx, |ws, _| {
            let group = ws
                .config
                .groups
                .iter()
                .find(|g| g.name == "Operations")
                .unwrap();
            assert_eq!(group.parent, Some(parent));
            assert_eq!(
                ws.library_selection,
                Some(LibraryItem::Group(Some(group.id)))
            );
            assert!(ws.library_index(None).is_some());
        });
    }

    fn scroll_past_selection(owner: &gpui::Entity<Workspace>, cx: &mut gpui::VisualTestContext) {
        owner.update(cx, |ws, cx| {
            ws.sidebar_scroll.handle.scroll_to_bottom();
            cx.notify();
        });
        cx.run_until_parked();
        owner.read_with(cx, |ws, _| {
            let index = ws.library_index(None).unwrap();
            let scroll = &ws.sidebar_scroll;
            let row = scroll.bounds_for_item(index).unwrap() + scroll.offset();
            assert!(row.bottom() < scroll.bounds().top());
        });
    }

    #[gpui::test]
    fn library_left_reveals_the_offscreen_group_before_collapsing_it(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, ref mut cx) = filter_workspace(app, long_library());
        owner.update_in(cx, |ws, window, cx| ws.focus_library(window, cx));
        cx.simulate_keystrokes("home");
        scroll_past_selection(&owner, cx);
        cx.simulate_keystrokes("left");
        repeat_key(cx, "left");
        owner.read_with(cx, |ws, _| {
            assert_eq!(ws.library_selection, Some(LibraryItem::Group(None)));
            assert!(ws.library_rows().len() > 1, "collapsed a hidden branch");
            let scroll = &ws.sidebar_scroll;
            let group = scroll.bounds_for_item(0).unwrap() + scroll.offset();
            assert!(ui::fully_visible(group, scroll.bounds()));
        });
        cx.simulate_keystrokes("left");
        owner.read_with(cx, |ws, _| assert_eq!(ws.library_rows().len(), 1));
        cx.simulate_keystrokes("right");
        owner.read_with(cx, |ws, _| assert!(ws.library_rows().len() > 1));
    }

    #[gpui::test]
    fn library_delete_keeps_the_nearest_filtered_connection_and_requires_a_fresh_press(
        app: &mut gpui::TestAppContext,
    ) {
        let mut config = long_library();
        let [first, middle, last] = [48, 50, 52].map(|index| {
            let profile = &mut config.profiles[index];
            profile.name = format!("Build {index}");
            profile.id
        });
        let (_dir, owner, ref mut cx) = filter_workspace(app, config);
        cx.simulate_input("Build");
        cx.simulate_keystrokes("down");
        owner.update_in(cx, |ws, window, cx| ws.focus_library(window, cx));
        cx.run_until_parked();
        for (answer, expected) in [
            (i18n_key::COMMON_CANCEL, Some(middle)),
            (i18n_key::WORKSPACE_DELETE_PROFILE_ONLY, Some(last)),
            (i18n_key::WORKSPACE_DELETE_PROFILE_ONLY, Some(first)),
            (i18n_key::WORKSPACE_DELETE_PROFILE_ONLY, None),
        ] {
            cx.simulate_keystrokes("delete");
            cx.cx.simulate_prompt_answer(tr(answer));
            cx.run_until_parked();
            repeat_key(cx, "delete");
            assert!(!cx.cx.has_pending_prompt());
            owner.read_with(cx, |ws, cx| {
                assert_eq!(ws.session_filter.read(cx).value(), "Build");
                assert_eq!(ws.library_selection, expected.map(LibraryItem::Profile));
            });
        }
    }

    #[gpui::test]
    fn library_search_delete_stays_with_matching_connections(app: &mut gpui::TestAppContext) {
        let mut config = long_library();
        config.profiles.truncate(26);
        let [first, middle, last] = [5, 15, 25].map(|i| config.profiles[i].id);
        let (_dir, owner, ref mut cx) = filter_workspace(app, config);
        owner.update_in(cx, |ws, window, cx| ws.focus_library(window, cx));
        cx.simulate_keystrokes("home");
        cx.simulate_input("5");
        for (keys, removed, expected) in [
            ("shift-f10 delete", first, Some(middle)),
            ("down shift-f10 delete", last, Some(middle)),
            ("shift-f10 delete", middle, None),
        ] {
            cx.simulate_keystrokes(keys);
            cx.cx
                .simulate_prompt_answer(tr(i18n_key::WORKSPACE_DELETE_PROFILE_ONLY));
            cx.run_until_parked();
            owner.read_with(cx, |ws, cx| {
                assert_eq!(ws.library_search.query.read(cx).value(), "5");
                assert!(!ws.config.profiles.iter().any(|p| p.id == removed));
                assert_eq!(ws.library_selection, expected.map(LibraryItem::Profile));
            });
        }
        cx.simulate_keystrokes("shift-f10");
        assert!(owner.read_with(cx, |ws, _| ws.primary.ui.menu.open.is_none()));
        cx.simulate_keystrokes("escape");
        owner.read_with(cx, |ws, _| {
            assert_eq!(ws.library_selection, Some(LibraryItem::Group(None)));
        });
    }

    #[gpui::test]
    fn library_delete_keeps_the_next_group_selected_when_children_move_up(
        app: &mut gpui::TestAppContext,
    ) {
        let config = library();
        let next = config.groups[2].id;
        let child = config.groups[3].id;
        let (_dir, owner, ref mut cx) = filter_workspace(app, config);
        owner.update_in(cx, |ws, window, cx| ws.focus_library(window, cx));
        cx.simulate_keystrokes("home left delete");
        cx.cx.simulate_prompt_answer(tr(i18n_key::COMMON_DELETE));
        cx.run_until_parked();
        owner.read_with(cx, |ws, _| {
            assert_eq!(ws.library_selection, Some(LibraryItem::Group(Some(next))));
            assert_eq!(ws.config.profiles.len(), 2);
        });
        cx.simulate_keystrokes("down");
        owner.read_with(cx, |ws, _| {
            assert_eq!(ws.library_selection, Some(LibraryItem::Group(Some(child))));
        });
    }

    #[gpui::test]
    fn library_hidden_selection_is_revealed_before_edit_delete_or_context_menu(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, ref mut cx) = filter_workspace(app, long_library());
        owner.update_in(cx, |ws, window, cx| ws.focus_library(window, cx));
        cx.simulate_keystrokes("home down");
        let id = owner.read_with(cx, |ws, _| ws.selected_library_profile().unwrap());
        for key in ["f2", "delete", "shift-f10"] {
            scroll_past_selection(&owner, cx);
            cx.simulate_keystrokes(key);
            repeat_key(cx, key);
            owner.read_with(cx, |ws, _| {
                assert!(
                    ws.primary.ui.dialog.modal.is_none(),
                    "{key} opened a dialog"
                );
                assert!(ws.primary.ui.menu.open.is_none(), "{key} opened a menu");
                assert!(!ws.primary.state.prompts.is_busy(), "{key} opened a prompt");
                assert_eq!(ws.selected_library_profile(), Some(id));
                let index = ws.library_index(None).unwrap();
                let scroll = &ws.sidebar_scroll;
                let row = scroll.bounds_for_item(index).unwrap() + scroll.offset();
                assert!(ui::fully_visible(row, scroll.bounds()));
            });
        }
        cx.simulate_keystrokes("shift-f10");
        owner.read_with(cx, |ws, _| {
            assert!(matches!(ws.primary.ui.menu.open, Some(Menu::Profile(p)) if p == id));
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn library_hidden_filter_match_waits_for_a_fresh_enter(app: &mut gpui::TestAppContext) {
        let mut config = long_library();
        let first = config.profiles[0].id;
        config.profiles[0].connection = Connection::Local(LocalConfig {
            shell: "/bin/true".into(),
            ..Default::default()
        });
        let (_dir, owner, ref mut cx) = filter_workspace(app, config);
        cx.simulate_input("node");
        scroll_past_selection(&owner, cx);
        let before = owner.update_in(cx, |ws, window, _| {
            (ws.window_focus(window), ws.panes.len())
        });
        cx.simulate_keystrokes("enter");
        repeat_key(cx, "enter");
        owner.update_in(cx, |ws, window, cx| {
            assert!(ws.session_filter.read(cx).focus_handle().is_focused(window));
            assert_eq!(ws.session_filter.read(cx).value(), "node");
            assert_eq!(ws.selected_library_profile(), Some(first));
            assert_eq!((ws.window_focus(window), ws.panes.len()), before);
        });
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        owner.update_in(cx, |ws, window, _| {
            let active = ws.window_focus(window);
            assert_eq!(ws.pane_profiles.current(&active).map(|p| p.id), Some(first));
        });
    }

    #[gpui::test]
    fn library_resize_preserves_the_visible_tree_or_speed_search_selection(
        app: &mut gpui::TestAppContext,
    ) {
        for search in [false, true] {
            let mut config = long_library();
            config.groups.push(Group::new("Last group"));
            let (_dir, owner, ref mut cx) = filter_workspace(app, config);
            owner.update_in(cx, |ws, window, cx| ws.focus_library(window, cx));
            if search {
                cx.simulate_input("Node 66");
            } else {
                cx.simulate_keystrokes("end");
            }
            let visible_selection = |cx: &gpui::VisualTestContext| {
                owner.read_with(cx, |ws, _| {
                    let rows = ws.library_rows();
                    let index = ws.library_index(None).unwrap();
                    let scroll = &ws.sidebar_scroll;
                    let row = scroll.bounds_for_item(index).unwrap() + scroll.offset();
                    assert!(
                        ui::fully_visible(row, scroll.bounds()),
                        "search={search}: {row:?} outside {:?}",
                        scroll.bounds()
                    );
                    rows[index].item
                })
            };
            let selection = visible_selection(cx);
            cx.simulate_resize(gpui::size(px(1080.), px(420.)));
            cx.run_until_parked();
            assert_eq!(visible_selection(cx), selection);
        }
    }

    #[gpui::test]
    fn library_resize_respects_manual_scrolling_past_a_filtered_selection(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, ref mut cx) = filter_workspace(app, long_library());
        cx.simulate_input("node");
        scroll_past_selection(&owner, cx);
        let before = owner.read_with(cx, |ws, _| ws.sidebar_scroll.offset().y);
        cx.simulate_resize(gpui::size(px(1080.), px(420.)));
        cx.run_until_parked();
        owner.read_with(cx, |ws, _| assert_eq!(ws.sidebar_scroll.offset().y, before));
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
        owner.read_with(cx, |ws, _| {
            assert_eq!(ws.selected_library_profile(), Some(selected));
            let index = ws.library_index(None).unwrap();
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
    fn library_clear_keeps_the_pending_filter_replacement(app: &mut gpui::TestAppContext) {
        let (_dir, owner, ref mut cx) = filter_workspace(app, long_library());
        cx.simulate_input("node 5");
        let copy = cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
        cx.simulate_keystrokes("ctrl-a ctrl-v");
        let clear = cx.debug_bounds("clear-filter").unwrap().center();
        cx.simulate_click(clear, Default::default());
        cx.update(|_, cx| copy.publish("node 07".into(), cx));
        cx.run_until_parked();
        owner.read_with(cx, |ws, cx| {
            assert_eq!(ws.session_filter.read(cx).value(), "node 07");
            assert_eq!(
                ws.selected_library_profile(),
                Some(ws.config.profiles[7].id)
            );
        });
    }

    #[gpui::test]
    fn library_clear_can_be_undone_in_the_filter(app: &mut gpui::TestAppContext) {
        for mouse in [false, true] {
            let (_dir, owner, ref mut cx) = filter_workspace(app, long_library());
            owner.update_in(cx, |ws, window, cx| {
                ws.menu_action(
                    MenuAction::FilterType(Some(ConnectionKind::Local)),
                    window,
                    cx,
                );
            });
            cx.simulate_input("node 07");
            if mouse {
                let clear = cx.debug_bounds("clear-filter").unwrap().center();
                cx.simulate_click(clear, Default::default());
            } else {
                cx.simulate_keystrokes("escape");
            }
            cx.run_until_parked();
            owner.read_with(cx, |ws, cx| {
                assert!(ws.session_filter.read(cx).value().is_empty());
            });
            cx.simulate_keystrokes("ctrl-z");
            cx.run_until_parked();
            owner.read_with(cx, |ws, cx| {
                assert_eq!(
                    ws.connection_type,
                    (!mouse).then_some(ConnectionKind::Local)
                );
                assert_eq!(ws.session_filter.read(cx).value(), "node 07");
                assert_eq!(
                    ws.selected_library_profile(),
                    Some(ws.config.profiles[7].id)
                );
            });
        }
    }

    #[gpui::test]
    fn switching_windows_during_a_filter_clear_keeps_the_browsed_connection(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, ref mut cx) = filter_workspace(app, long_library());
        cx.simulate_input("node 5");
        cx.simulate_keystrokes("down");
        crate::app::interrupt_click(cx, "clear-filter");
        owner.read_with(cx, |ws, cx| {
            assert_eq!(ws.session_filter.read(cx).value(), "node 5");
            assert_eq!(
                ws.selected_library_profile(),
                Some(ws.config.profiles[51].id)
            );
        });
        let clear = cx.debug_bounds("clear-filter").unwrap().center();
        cx.simulate_click(clear, Default::default());
        owner.read_with(cx, |ws, cx| {
            assert!(ws.session_filter.read(cx).value().is_empty())
        });
    }

    #[gpui::test]
    fn library_search_survives_dismissing_a_matching_rows_context_menu(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, ref mut cx) = filter_workspace(app, long_library());
        owner.update_in(cx, |ws, window, cx| ws.focus_library(window, cx));
        cx.simulate_keystrokes("home");
        cx.simulate_input("node 5");
        cx.simulate_keystrokes("down shift-f10");
        owner.read_with(cx, |ws, _| assert!(ws.primary.ui.menu.open.is_some()));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        owner.read_with(cx, |ws, cx| {
            assert!(ws.primary.ui.menu.open.is_none());
            assert_eq!(ws.library_search.query.read(cx).value(), "node 5");
            assert_eq!(
                ws.selected_library_profile(),
                Some(ws.config.profiles[51].id)
            );
        });
        cx.simulate_keystrokes("escape");
        owner.read_with(cx, |ws, _| {
            assert_eq!(ws.library_selection, Some(LibraryItem::Group(None)))
        });
    }

    #[gpui::test]
    fn leaving_the_matching_rows_menu_for_an_editor_ends_library_search(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, ref mut cx) = filter_workspace(app, long_library());
        owner.update_in(cx, |ws, window, cx| ws.focus_library(window, cx));
        cx.simulate_input("node 5");
        cx.simulate_keystrokes("shift-f10 f2");
        cx.run_until_parked();
        owner.read_with(cx, |ws, cx| {
            assert!(ws.primary.ui.dialog.modal.is_some());
            assert!(ws.library_search.query.read(cx).value().is_empty());
        });
    }

    #[gpui::test]
    fn library_header_actions_wait_for_the_filter_paste(app: &mut gpui::TestAppContext) {
        for (button, in_tree) in [
            ("application-menu", true),
            ("titlebar-settings", false),
            ("connection-type-filter", false),
            ("add-group", false),
            ("add-connection", false),
            ("add-connection", true),
        ] {
            let (_dir, owner, ref mut cx) = filter_workspace(app, long_library());
            if in_tree {
                owner.update_in(cx, |ws, window, cx| ws.focus_library(window, cx));
            }
            let copy =
                cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
            cx.simulate_keystrokes("ctrl-v");
            let point = cx.debug_bounds(button).unwrap().center();
            cx.simulate_click(point, Default::default());
            cx.run_until_parked();
            cx.update(|_, cx| copy.publish("node 05".into(), cx));
            cx.run_until_parked();
            cx.update(|window, cx| {
                let ws = owner.read(cx);
                let input = if in_tree {
                    ws.library_search.query.read(cx)
                } else {
                    ws.session_filter.read(cx)
                };
                assert_eq!(input.value(), "node 05", "{button}");
                assert!(input.focus_handle().is_focused(window));
                assert_eq!(
                    ws.selected_library_profile(),
                    Some(ws.config.profiles[5].id)
                );
                assert!(ws.menu_in(window).is_none() && ws.modal_in(window).is_none());
            });
            if in_tree {
                // The active quick search covers the sidebar heading.
                cx.simulate_keystrokes("escape");
                cx.run_until_parked();
            }
            let point = cx.debug_bounds(button).unwrap().center();
            cx.simulate_click(point, Default::default());
            cx.run_until_parked();
            cx.update(|window, cx| {
                let ws = owner.read(cx);
                assert!(
                    ws.menu_in(window).is_some() || ws.modal_in(window).is_some(),
                    "{button}"
                );
            });
        }
    }

    #[gpui::test]
    fn library_rows_wait_for_a_fresh_click_after_search_paste(app: &mut gpui::TestAppContext) {
        for (button, in_tree) in [
            (MouseButton::Left, false),
            (MouseButton::Right, false),
            (MouseButton::Left, true),
            (MouseButton::Right, true),
        ] {
            let (_dir, owner, ref mut cx) = filter_workspace(app, long_library());
            let input = owner.update_in(cx, |ws, window, cx| {
                if in_tree {
                    ws.focus_library(window, cx);
                    ws.library_search.query.clone()
                } else {
                    ws.session_filter.clone()
                }
            });
            cx.simulate_input("node");
            let copy =
                cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
            cx.simulate_keystrokes("ctrl-a ctrl-v");
            let point = owner.read_with(cx, |ws, cx| {
                assert!(input.read(cx).is_pasting());
                ws.sidebar_scroll.bounds_for_item(2).unwrap().center()
            });
            // Node 01 stays under the pointer even after the paste narrows the matches.
            cx.simulate_mouse_down(point, button, Default::default());
            cx.run_until_parked();
            cx.update(|_, cx| copy.publish("node 0".into(), cx));
            cx.run_until_parked();
            cx.simulate_mouse_up(point, button, Default::default());
            cx.run_until_parked();
            cx.update(|window, cx| {
                let ws = owner.read(cx);
                assert!(ws.menu_in(window).is_none());
                assert!(input.read(cx).focus_handle().is_focused(window));
                assert_eq!(input.read(cx).value(), "node 0");
                assert_eq!(
                    ws.selected_library_profile(),
                    Some(ws.config.profiles[0].id)
                );
            });
            cx.simulate_mouse_down(point, button, Default::default());
            cx.simulate_mouse_up(point, button, Default::default());
            cx.run_until_parked();
            owner.read_with(cx, |ws, _| {
                let id = ws.config.profiles[1].id;
                assert_eq!(ws.selected_library_profile(), Some(id));
                assert_eq!(
                    ws.primary.ui.menu.open,
                    (button == MouseButton::Right).then_some(Menu::Profile(id))
                );
            });
        }
    }

    #[gpui::test]
    fn switching_tabs_waits_for_the_connection_filter_paste(app: &mut gpui::TestAppContext) {
        check_tab_action_during_paste(app, TabAction::Shortcut);
    }

    #[gpui::test]
    fn clicking_a_tab_waits_for_the_connection_filter_paste(app: &mut gpui::TestAppContext) {
        check_tab_action_during_paste(app, TabAction::Select);
    }

    #[gpui::test]
    fn opening_a_tab_menu_waits_for_the_connection_filter_paste(app: &mut gpui::TestAppContext) {
        check_tab_action_during_paste(app, TabAction::Context);
    }

    #[gpui::test]
    fn new_tab_waits_for_the_connection_filter_paste(app: &mut gpui::TestAppContext) {
        check_tab_action_during_paste(app, TabAction::New);
    }

    #[gpui::test]
    fn tab_list_waits_for_the_connection_filter_paste(app: &mut gpui::TestAppContext) {
        check_tab_action_during_paste(app, TabAction::List);
    }

    enum TabAction {
        Shortcut,
        Select,
        Context,
        New,
        List,
    }

    fn check_tab_action_during_paste(app: &mut gpui::TestAppContext, action: TabAction) {
        let (_dir, owner, ref mut cx) = filter_workspace(app, long_library());
        let point = cx.debug_bounds("active-workspace-tab").unwrap().center();
        let origin = owner.update_in(cx, |ws, window, cx| {
            let profile = Profile::ssh("Target", Default::default());
            ws.config.profiles.push(profile.clone());
            for _ in 0..2 {
                let slot = ws.reserve_pane(None, None);
                ws.add_session(
                    profile.clone(),
                    Err(anyhow::anyhow!("offline")),
                    slot,
                    window,
                    cx,
                );
            }
            ws.toggle_tab_group(profile.id, window, cx);
            ws.session_filter.read(cx).focus_handle().focus(window, cx);
            ws.primary.focused()
        });
        cx.run_until_parked();
        let activate = |cx: &mut gpui::VisualTestContext| {
            let (pos, button) = match action {
                TabAction::Shortcut => return super::super::test_support::press_ctrl_tab(cx),
                TabAction::Select => (point, MouseButton::Left),
                TabAction::Context => (point, MouseButton::Right),
                TabAction::New => (
                    cx.debug_bounds("new-workspace-tab").unwrap().center(),
                    MouseButton::Left,
                ),
                TabAction::List => (
                    cx.debug_bounds("all-workspace-tabs").unwrap().center(),
                    MouseButton::Left,
                ),
            };
            cx.simulate_mouse_down(pos, button, Default::default());
            cx.simulate_mouse_up(pos, button, Default::default());
            cx.run_until_parked();
        };
        let copy = cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
        cx.simulate_keystrokes("ctrl-v");
        assert!(owner.read_with(cx, |ws, cx| ws.session_filter.read(cx).is_pasting()));
        activate(cx);
        cx.update(|_, cx| copy.publish("node 05".into(), cx));
        cx.run_until_parked();
        cx.update(|window, cx| {
            let ws = owner.read(cx);
            assert_eq!(ws.primary.focused(), origin);
            assert!(ws.menu_in(window).is_none());
            assert!(ws.session_filter.read(cx).focus_handle().is_focused(window));
            assert_eq!(ws.session_filter.read(cx).value(), "node 05");
            assert_eq!(
                ws.selected_library_profile(),
                Some(ws.config.profiles[5].id)
            );
        });
        activate(cx);
        owner.read_with(cx, |ws, _| match action {
            TabAction::List => assert!(matches!(ws.primary.ui.menu.open, Some(Menu::Tabs(_)))),
            TabAction::Context => assert!(matches!(ws.primary.ui.menu.open, Some(Menu::Tab(_)))),
            TabAction::New => assert_eq!(ws.primary.tabs.len(), 4),
            _ => assert_ne!(ws.primary.focused(), origin),
        });
    }

    #[gpui::test]
    fn library_filter_rejected_paste_does_not_open_the_old_match(app: &mut gpui::TestAppContext) {
        let mut config = library();
        config.profiles[0].connection = Connection::Rdp(Box::new(rustterm::config::RdpConfig {
            host: "reports.test".into(),
            ..Default::default()
        }));
        let target = config.profiles[0].id;
        for from_tree in [false, true] {
            let (_dir, owner, ref mut cx) = filter_workspace(app, config.clone());
            if from_tree {
                let heading = cx.debug_bounds("group-name-0").unwrap();
                cx.simulate_click(heading.center(), Default::default());
            }
            cx.simulate_input("app server");
            let selected = |cx: &gpui::VisualTestContext| {
                owner.read_with(cx, |ws, _| ws.selected_library_profile())
            };
            assert_eq!(selected(cx), Some(target));
            crate::app::text_input::paste_oversized_text(cx);
            repeat_key(cx, "down");
            cx.simulate_keystrokes("enter");
            cx.run_until_parked();
            assert!(cx.debug_bounds("connection-auth-dialog").is_none());
            assert!(cx.debug_bounds("input-validation-error").is_some());
            assert_eq!(selected(cx), None);
            cx.simulate_keystrokes("down");
            cx.run_until_parked();
            assert_eq!(selected(cx), Some(target));
            assert!(cx.debug_bounds("input-validation-error").is_none());
            cx.simulate_keystrokes("enter");
            assert!(cx.debug_bounds("connection-auth-dialog").is_some());
        }
    }

    #[gpui::test]
    fn library_filter_accepts_a_valid_retry_of_the_same_address_after_rejection(
        app: &mut gpui::TestAppContext,
    ) {
        let mut config = library();
        config.profiles[0].connection = Connection::Rdp(Box::new(rustterm::config::RdpConfig {
            host: "reports.test".into(),
            ..Default::default()
        }));
        for changed in [false, true] {
            let (_dir, owner, ref mut cx) = filter_workspace(app, config.clone());
            cx.simulate_input("reports.test");
            crate::app::text_input::paste_oversized_text(cx);
            cx.simulate_keystrokes("enter");
            cx.run_until_parked();
            assert!(cx.debug_bounds("input-validation-error").is_some());
            assert!(cx.debug_bounds("connection-auth-dialog").is_none());
            if changed {
                owner.update(cx, |ws, cx| {
                    let mut next = ws.config.clone();
                    let Connection::Rdp(rdp) = &mut next.profiles[0].connection else {
                        panic!("expected RDP");
                    };
                    rdp.port = 3390;
                    ws.adopt_committed_config(next, true, cx);
                });
            }
            cx.cx
                .write_to_clipboard(gpui::ClipboardItem::new_string("reports.test".into()));
            cx.simulate_keystrokes("ctrl-a ctrl-v");
            cx.run_until_parked();
            assert!(cx.debug_bounds("input-validation-error").is_none());
            cx.simulate_keystrokes("enter");
            cx.run_until_parked();
            assert_eq!(
                cx.debug_bounds("connection-auth-dialog").is_some(),
                !changed
            );
        }
    }

    #[gpui::test]
    fn library_filter_requires_a_new_choice_after_the_destination_changes(
        app: &mut gpui::TestAppContext,
    ) {
        let config = AppConfig {
            profiles: vec![Profile::rdp(
                "Reports",
                rustterm::config::RdpConfig {
                    host: "before.test".into(),
                    ..Default::default()
                },
            )],
            ..Default::default()
        };
        let (_dir, owner, ref mut cx) = filter_workspace(app, config);
        cx.simulate_input("reports");
        owner.update(cx, |ws, cx| {
            assert_eq!(
                ws.selected_library_profile(),
                Some(ws.config.profiles[0].id)
            );
            let mut next = ws.config.clone();
            next.profiles[0].connection = Connection::Rdp(Box::new(rustterm::config::RdpConfig {
                host: "after.test".into(),
                ..Default::default()
            }));
            ws.adopt_committed_config(next, true, cx);
        });
        cx.run_until_parked();
        repeat_key(cx, "down");
        cx.simulate_keystrokes("enter");
        assert!(cx.debug_bounds("connection-auth-dialog").is_none());
        cx.simulate_keystrokes("down enter");
        assert!(cx.debug_bounds("connection-auth-dialog").is_some());
    }

    #[gpui::test]
    fn library_double_click_requires_the_same_connection_under_both_clicks(
        app: &mut gpui::TestAppContext,
    ) {
        let mut config = long_library();
        for profile in &mut config.profiles {
            profile.connection = Connection::Rdp(Box::new(rustterm::config::RdpConfig {
                host: "example.invalid".into(),
                ..Default::default()
            }));
        }
        let second = config.profiles[1].id;
        let (_dir, owner, ref mut cx) = filter_workspace(app, config);
        let point = owner.read_with(cx, |ws, _| {
            ws.sidebar_scroll.bounds_for_item(1).unwrap().center()
        });
        cx.simulate_click(point, Default::default());
        owner.update(cx, |ws, cx| {
            ws.config.profiles.swap(0, 1);
            cx.notify();
        });
        cx.run_until_parked();
        second_click(cx, point);
        owner.read_with(cx, |ws, _| {
            assert_eq!(ws.selected_library_profile(), Some(second));
            assert!(
                ws.primary.ui.dialog.modal.is_none(),
                "opened the replacement row"
            );
        });
        cx.simulate_click(point, Default::default());
        second_click(cx, point);
        assert!(cx.debug_bounds("connection-auth-dialog").is_some());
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
            assert_eq!(form.read(cx).kind, ConnectionKind::Rdp);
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
            assert_eq!(form.kind, ConnectionKind::Local);
            assert_eq!(
                form.profile(&ws.config.profiles, cx).unwrap().group,
                Some(group)
            );
        });
    }

    #[test]
    fn duplicate_redis_routes_show_the_account_used_at_the_sentinel_endpoint() {
        use rustterm::config::{RedisConfig, RedisTopology};
        let profiles = ["monitor", "other"].map(|user| {
            Profile::redis(
                "Orders",
                RedisConfig {
                    topology: RedisTopology::Sentinel,
                    host: "sentinel.test".into(),
                    port: 26379,
                    username: Some("reader".into()),
                    sentinel_service: Some("orders".into()),
                    sentinel_username: Some(user.into()),
                    ..Default::default()
                },
            )
        });
        let routes = RouteLabels::from_profiles(&[], &profiles);
        let address = row_details(&profiles[0], &repeated_names(&profiles), &routes).0;
        assert_eq!(address, "monitor@sentinel.test:26379");
        use crate::app::workspace::connection_labels::SavedLabel;
        assert!(SavedLabel::new(&profiles[0], None, &routes).matches(&profiles[0], &address));
        assert!(!SavedLabel::new(&profiles[1], None, &routes).matches(&profiles[1], &address));
    }

    #[test]
    fn only_same_group_duplicate_names_show_the_login_in_the_sidebar() {
        let mut config = AppConfig {
            profiles: vec![],
            ..Default::default()
        };
        for login in ["deploy", "admin", "test"] {
            let mut profile = Profile::ssh(
                "Build",
                rustterm::config::SshConfig {
                    username: login.into(),
                    host: "2001:db8::1".into(),
                    port: 2200,
                    ..Default::default()
                },
            );
            if login == "test" {
                profile.group = Some(Uuid::new_v4());
            }
            config.profiles.push(profile);
        }
        let repeated = repeated_names(&config.profiles);
        let routes = RouteLabels::new(&config);
        let addresses: Vec<_> = config
            .profiles
            .iter()
            .map(|p| row_details(p, &repeated, &routes).0)
            .collect();
        assert_eq!(
            addresses,
            [
                "deploy@[2001:db8::1]:2200",
                "admin@[2001:db8::1]:2200",
                "[2001:db8::1]:2200"
            ]
        );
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
        ws.read_with(cx, |ws, cx| {
            assert!(!ws.modal_dirty(cx));
            assert_eq!(
                ws.primary.ui.dialog.inputs(cx)[0].read(cx).value(),
                "Company A"
            );
        });
        cx.simulate_input("Operations");
        ws.read_with(cx, |ws, cx| assert!(ws.modal_dirty(cx)));
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        ws.read_with(cx, |ws, _| {
            assert!(ws.primary.ui.dialog.modal.is_none());
            assert_eq!(ws.config.groups.len(), 4);
            assert_eq!(ws.config.groups[0].id, group);
            assert_eq!(ws.config.groups[0].name, "Operations");
            assert_eq!(ws.config.groups[1].parent, Some(group));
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
        let position = |ws: &Workspace, _: &gpui::App| {
            let (index, offset) = ws.sidebar_scroll.logical_scroll_top();
            (ws.library_rows()[index].item, offset)
        };
        let before = owner.read_with(cx, position);
        cx.simulate_input("missing");
        cx.run_until_parked();
        owner.update_in(cx, |ws, _, _| {
            assert!(ws.library_rows().is_empty());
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
    fn clearing_text_restores_the_type_filtered_branch_and_scroll(app: &mut gpui::TestAppContext) {
        let mut config = long_library();
        config.groups = vec![Group::new("Archive"), Group::new("Work")];
        for (index, profile) in config.profiles.iter_mut().enumerate() {
            profile.group = Some(config.groups[usize::from(index >= 10)].id);
        }
        let first = config.profiles[0].id;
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
        owner.update_in(cx, |ws, window, cx| {
            ws.session_filter.read(cx).focus_handle().focus(window, cx);
        });
        cx.simulate_keystrokes("down pagedown pagedown");
        cx.run_until_parked();
        let (selected, top) = owner.read_with(cx, |ws, _| {
            assert_eq!(ws.library_rows().len(), 64);
            assert!(ws.sidebar_scroll.offset().y < px(0.));
            (
                ws.selected_library_profile().unwrap(),
                ws.sidebar_scroll.logical_scroll_top(),
            )
        });
        for (query, clear) in [
            ("Node 00", "escape"),
            ("Node 00", "ctrl-a backspace"),
            ("  ", "ctrl-a backspace"),
        ] {
            cx.simulate_input(query);
            cx.run_until_parked();
            owner.read_with(cx, |ws, _| {
                let expected = if query.trim().is_empty() {
                    selected
                } else {
                    first
                };
                assert_eq!(ws.selected_library_profile(), Some(expected))
            });
            cx.simulate_keystrokes(clear);
            cx.run_until_parked();
            owner.update_in(cx, |ws, window, cx| {
                assert_eq!(ws.connection_type, Some(ConnectionKind::Local));
                assert!(ws.session_filter.read(cx).focus_handle().is_focused(window));
                assert_eq!(ws.selected_library_profile(), Some(selected), "{clear}");
                assert_eq!(ws.library_rows().len(), 64, "Archive must stay collapsed");
                assert_eq!(ws.sidebar_scroll.logical_scroll_top(), top);
            });
        }
    }

    #[gpui::test]
    fn clearing_text_cannot_restore_a_deleted_type_filtered_target(app: &mut gpui::TestAppContext) {
        let (_dir, owner, ref mut cx) = filter_workspace(app, library());
        owner.update_in(cx, |ws, window, cx| {
            ws.menu_action(
                MenuAction::FilterType(Some(ConnectionKind::Local)),
                window,
                cx,
            );
        });
        cx.simulate_keystrokes("down");
        owner.read_with(cx, |ws, _| {
            assert_eq!(
                ws.selected_library_profile(),
                Some(ws.config.profiles[1].id)
            );
        });
        cx.simulate_input("App server");
        owner.update(cx, |ws, cx| {
            let mut next = ws.config.clone();
            next.profiles.pop();
            next.groups.truncate(2);
            ws.adopt_committed_config(next, true, cx);
        });
        cx.simulate_keystrokes("escape enter");
        owner.update_in(cx, |ws, window, cx| {
            assert!(ws.session_filter.read(cx).focus_handle().is_focused(window));
            assert!(ws.library_selection.is_none());
            assert_eq!(ws.library_rows().len(), 3);
        });
        cx.simulate_keystrokes("down");
        owner.read_with(cx, |ws, _| {
            assert_eq!(
                ws.selected_library_profile(),
                Some(ws.config.profiles[0].id)
            );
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
        cx.simulate_keystrokes("shift-escape");
        cx.run_until_parked();
        cx.update(|window, cx| {
            let ws = owner.read(cx);
            let field = ws.session_filter.read(cx);
            assert_eq!(field.value(), "app");
            assert!(field.focus_handle().is_focused(window));
            assert_eq!(ws.connection_type, Some(ConnectionKind::Local));
        });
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
            assert!(ws.session_filter.read(cx).focus_handle().is_focused(window));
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
            assert_eq!(ws.library_rows().len(), 5);
        });
    }

    #[gpui::test]
    fn reselecting_the_active_connection_type_keeps_the_browsed_match(
        app: &mut gpui::TestAppContext,
    ) {
        let config = library();
        let second = config.profiles[1].id;
        let (_dir, owner, ref mut cx) = filter_workspace(app, config);
        cx.simulate_input("project");
        cx.simulate_keystrokes("down");
        cx.run_until_parked();
        assert_eq!(
            owner.read_with(cx, |ws, _| ws.selected_library_profile()),
            Some(second)
        );

        let filter = cx.debug_bounds("connection-type-filter").unwrap();
        cx.simulate_click(filter.center(), Default::default());
        cx.run_until_parked();
        assert!(owner.read_with(cx, |ws, _| ws.primary.ui.menu.open
            == Some(Menu::ConnectionType)));
        cx.simulate_keystrokes("home enter");
        cx.run_until_parked();
        owner.update_in(cx, |ws, window, cx| {
            assert!(ws.primary.ui.menu.open.is_none());
            assert!(ws.session_filter.read(cx).focus_handle().is_focused(window));
            assert_eq!(ws.selected_library_profile(), Some(second));
        });

        // Select Local, browse past the first result, then accept the checked type again.
        cx.simulate_click(filter.center(), Default::default());
        cx.simulate_keystrokes("end enter down");
        cx.run_until_parked();
        owner.read_with(cx, |ws, _| {
            assert_eq!(ws.connection_type, Some(ConnectionKind::Local));
            assert_eq!(ws.selected_library_profile(), Some(second));
        });
        cx.simulate_click(filter.center(), Default::default());
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        owner.update_in(cx, |ws, window, cx| {
            assert_eq!(ws.connection_type, Some(ConnectionKind::Local));
            assert_eq!(ws.selected_library_profile(), Some(second));
            assert!(ws.session_filter.read(cx).focus_handle().is_focused(window));
        });
    }

    #[gpui::test]
    fn filter_selects_empty_groups_for_their_first_connection(app: &mut gpui::TestAppContext) {
        let mut config = library();
        config.profiles.clear();
        let first = config.groups[1].id;
        let second = config.groups[3].id;
        let (_dir, owner, ref mut cx) = filter_workspace(app, config);
        cx.simulate_input("project");
        assert_eq!(
            owner.read_with(cx, |ws, _| ws.selected_library_group()),
            Some(first)
        );
        cx.simulate_keystrokes("down");
        owner.update_in(cx, |ws, window, cx| {
            assert_eq!(ws.selected_library_group(), Some(second));
            assert!(ws.session_filter.read(cx).focus_handle().is_focused(window));
        });
        let add = cx.debug_bounds("add-connection").unwrap();
        cx.simulate_click(add.center(), Default::default());
        cx.simulate_keystrokes("end enter enter");
        cx.run_until_parked();
        owner.read_with(cx, |ws, _| {
            assert_eq!(ws.config.profiles.len(), 1);
            assert_eq!(ws.config.profiles[0].group, Some(second));
        });
    }

    #[gpui::test]
    fn filter_arrows_reach_empty_groups_inside_folded_branches(app: &mut gpui::TestAppContext) {
        let mut config = library();
        config.profiles.clear();
        let company = config.groups[0].id;
        let project = config.groups[1].id;
        let other = config.groups[3].id;
        let (_dir, owner, ref mut cx) = filter_workspace(app, config);
        cx.simulate_input("project");
        let arrow = cx.debug_bounds("group-disclosure-0").unwrap();
        cx.simulate_click(arrow.center(), Default::default());
        owner.update_in(cx, |ws, window, cx| {
            ws.session_filter.read(cx).focus_handle().focus(window, cx);
        });
        for (keys, group) in [("down", other), ("up", company), ("enter down", project)] {
            cx.simulate_keystrokes(keys);
            assert_eq!(
                owner.read_with(cx, |ws, _| ws.selected_library_group()),
                Some(group),
                "after {keys}"
            );
        }
    }

    #[gpui::test]
    fn filter_arrows_continue_from_the_selected_group(app: &mut gpui::TestAppContext) {
        let config = library();
        let group = config.groups[2].id;
        let first = config.profiles[0].id;
        let second = config.profiles[1].id;
        let (_dir, owner, ref mut cx) = filter_workspace(app, config);
        cx.simulate_input("project");
        for (key, expected) in [("down", second), ("up", first)] {
            let heading = cx.debug_bounds("group-name-2").unwrap();
            cx.simulate_click(heading.center(), Default::default());
            owner.update_in(cx, |ws, window, cx| {
                assert_eq!(ws.library_selection, Some(LibraryItem::Group(Some(group))));
                ws.session_filter.read(cx).focus_handle().focus(window, cx);
            });
            cx.simulate_keystrokes(key);
            owner.read_with(cx, |ws, _| {
                assert_eq!(ws.selected_library_profile(), Some(expected), "{key}");
            });
        }
    }

    #[gpui::test]
    fn filter_arrows_reach_matches_inside_folded_branches(app: &mut gpui::TestAppContext) {
        let config = library();
        let company = config.groups[0].id;
        let other = config.groups[2].id;
        let first = config.profiles[0].id;
        let second = config.profiles[1].id;
        let (_dir, owner, ref mut cx) = filter_workspace(app, config);
        cx.simulate_input("project");
        for selector in ["group-disclosure-0", "group-disclosure-1"] {
            let arrow = cx.debug_bounds(selector).unwrap();
            cx.simulate_click(arrow.center(), Default::default());
        }
        owner.update_in(cx, |ws, window, cx| {
            assert_eq!(ws.library_rows().len(), 2);
            ws.session_filter.read(cx).focus_handle().focus(window, cx);
        });
        cx.simulate_keystrokes("up");
        owner.read_with(cx, |ws, _| {
            assert_eq!(ws.selected_library_group(), Some(company));
        });
        cx.simulate_keystrokes("enter down");
        owner.read_with(cx, |ws, _| {
            assert_eq!(ws.selected_library_profile(), Some(first));
        });
        cx.simulate_keystrokes("down");
        owner.read_with(cx, |ws, _| {
            assert_eq!(ws.selected_library_group(), Some(other));
        });
        cx.simulate_keystrokes("enter down");
        owner.update_in(cx, |ws, window, cx| {
            assert_eq!(ws.selected_library_profile(), Some(second));
            assert!(ws.session_filter.read(cx).focus_handle().is_focused(window));
            assert_eq!(ws.session_filter.read(cx).value(), "project");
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
        cx.simulate_input(" ");
        owner.update_in(cx, |ws, window, cx| {
            assert_eq!(ws.session_filter.read(cx).value(), "project ");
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
            assert_eq!(ws.session_filter.read(cx).value(), "project x");
            assert!(ws.selected_library_profile().is_none());
            assert!(ws.library_index(None).is_none());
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
        let original = owner.read_with(cx, |ws, _| ws.primary.focused());
        cx.simulate_input("App server");
        let copy = cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
        cx.simulate_keystrokes("ctrl-a ctrl-v enter");
        cx.run_until_parked();
        assert_eq!(owner.read_with(cx, |ws, _| ws.primary.focused()), original);
        cx.update(|_, cx| copy.publish("project".into(), cx));
        cx.run_until_parked();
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
            assert_eq!(ws.library_rows().len(), 4);
            ws.session_filter.read(cx).focus_handle().focus(window, cx);
        });
        cx.simulate_input("project");
        cx.run_until_parked();
        let arrow = owner.read_with(cx, |ws, _| {
            assert_eq!(ws.library_rows().len(), 6);
            let first = ws.sidebar_scroll.bounds_for_item(0).unwrap();
            gpui::point(
                first.left() + px(20.),
                first.center().y + ws.sidebar_scroll.offset().y,
            )
        });
        cx.simulate_click(arrow, Default::default());
        cx.run_until_parked();
        owner.read_with(cx, |ws, _| assert_eq!(ws.library_rows().len(), 4));
        cx.simulate_input("data");
        owner.read_with(cx, |ws, _| {
            assert_eq!(ws.selected_library_profile(), Some(second))
        });
        cx.simulate_keystrokes("escape home right down down left");
        owner.update_in(cx, |ws, window, cx| {
            assert_eq!(ws.library_rows().len(), 6);
            ws.session_filter.read(cx).focus_handle().focus(window, cx);
        });
        cx.simulate_keystrokes("escape");
        owner.read_with(cx, |ws, _| assert_eq!(ws.library_rows().len(), 4));
    }

    #[gpui::test]
    fn dropping_a_connection_into_ungrouped_reveals_it(app: &mut gpui::TestAppContext) {
        let mut config = library();
        config.profiles[0].group = None;
        let id = config.profiles[1].id;
        let (_dir, owner, ref mut cx) = filter_workspace(app, config);
        owner.update_in(cx, |ws, window, cx| ws.focus_library(window, cx));
        cx.simulate_keystrokes("home left");
        owner.update_in(cx, |ws, window, cx| {
            ws.move_library_item(LibraryItem::Profile(id), None, None, window, cx);
            assert_eq!(ws.selected_library_profile(), Some(id));
            assert!(ws.library_index(None).is_some());
        });
    }

    fn start_library_drag(cx: &mut gpui::VisualTestContext, from: gpui::Point<gpui::Pixels>) {
        cx.simulate_mouse_down(from, MouseButton::Left, Default::default());
        cx.simulate_mouse_move(
            from + gpui::point(px(6.), px(1.)),
            MouseButton::Left,
            Default::default(),
        );
        assert!(cx.update(|_, cx| cx.has_active_drag()));
    }

    fn drag_library_row(
        cx: &mut gpui::VisualTestContext,
        from: gpui::Point<gpui::Pixels>,
        to: gpui::Point<gpui::Pixels>,
    ) {
        start_library_drag(cx, from);
        cx.simulate_mouse_move(to, MouseButton::Left, Default::default());
        cx.simulate_mouse_up(to, MouseButton::Left, Default::default());
        cx.run_until_parked();
    }

    #[gpui::test]
    fn dragging_through_a_long_library_scrolls_only_at_the_edges(app: &mut gpui::TestAppContext) {
        let (_dir, owner, ref mut cx) = filter_workspace(app, long_library());
        let scroll = owner.read_with(cx, |ws, _| ws.sidebar_scroll.clone());
        let destination = scroll.bottom_item() + 1;
        let moved = owner.read_with(cx, |ws, _| ws.config.profiles[0].id);
        let viewport = scroll.bounds();
        let from = scroll.bounds_for_item(1).unwrap().center();
        let bottom = gpui::point(viewport.center().x, viewport.bottom() - px(4.));
        let top = gpui::point(viewport.center().x, viewport.top() + px(4.));
        let hover = |cx: &mut gpui::VisualTestContext, point| {
            cx.simulate_mouse_move(point, MouseButton::Left, Default::default());
            for _ in 0..12 {
                cx.background_executor
                    .advance_clock(std::time::Duration::from_millis(16));
                cx.update(|window, cx| window.simulate_next_frame(cx));
                cx.run_until_parked();
            }
            scroll.offset().y
        };
        start_library_drag(cx, from);
        let below = hover(cx, bottom);
        assert!(below < -px(44.), "held at bottom, offset {below:?}");
        assert_eq!(hover(cx, viewport.center()), below);
        assert!(hover(cx, top) > below);
        hover(cx, bottom);
        let row = scroll.bounds_for_item(destination).unwrap() + scroll.offset();
        let after = gpui::point(row.center().x, row.bottom() - px(2.));
        assert!(viewport.contains(&after));
        cx.simulate_mouse_move(after, MouseButton::Left, Default::default());
        cx.simulate_keystrokes("down");
        cx.simulate_mouse_up(after, MouseButton::Left, Default::default());
        cx.run_until_parked();
        owner.read_with(cx, |ws, _| {
            assert_eq!(ws.config.profiles[destination - 1].id, moved)
        });
        let stopped = scroll.offset();
        cx.background_executor
            .advance_clock(std::time::Duration::from_millis(50));
        cx.update(|window, cx| window.simulate_next_frame(cx));
        assert_eq!(scroll.offset(), stopped);
    }

    #[gpui::test]
    fn library_drag_cannot_act_on_the_previously_selected_connection(
        app: &mut gpui::TestAppContext,
    ) {
        let config = library();
        let previous = config.profiles[0].id;
        let moved = config.profiles[1].id;
        let destination = config.groups[0].id;
        let (_dir, owner, ref mut cx) = filter_workspace(app, config);
        let scroll = owner.read_with(cx, |ws, _| ws.sidebar_scroll.clone());
        cx.simulate_click(
            scroll.bounds_for_item(2).unwrap().center(),
            Default::default(),
        );
        start_library_drag(cx, scroll.bounds_for_item(5).unwrap().center());
        let to = cx.debug_bounds("group-name-0").unwrap().center();
        cx.simulate_mouse_move(to, MouseButton::Left, Default::default());
        for key in ["delete", "f2", "shift-f10"] {
            cx.simulate_keystrokes(key);
            owner.read_with(cx, |ws, cx| {
                assert!(cx.has_active_drag(), "{key} ended the drag");
                assert_eq!(ws.selected_library_profile(), Some(previous));
                assert!(!ws.primary.state.prompts.is_busy(), "{key} opened a prompt");
                assert!(
                    ws.primary.ui.dialog.modal.is_none(),
                    "{key} opened a dialog"
                );
                assert!(ws.primary.ui.menu.open.is_none(), "{key} opened a menu");
            });
        }
        cx.simulate_mouse_up(to, MouseButton::Left, Default::default());
        cx.run_until_parked();
        cx.simulate_keystrokes("shift-f10");
        owner.read_with(cx, |ws, _| {
            assert_eq!(ws.selected_library_group(), Some(destination));
            assert_eq!(ws.primary.ui.menu.open, Some(Menu::Profile(moved)));
        });
    }

    #[gpui::test]
    fn library_drag_cancel_preserves_the_original_keyboard_target(app: &mut gpui::TestAppContext) {
        let mut config = long_library();
        config.profiles.truncate(2);
        let original = config.profiles[0].id;
        let (_dir, owner, ref mut cx) = filter_workspace(app, config);
        let scroll = owner.read_with(cx, |ws, _| ws.sidebar_scroll.clone());
        cx.simulate_click(
            scroll.bounds_for_item(1).unwrap().center(),
            Default::default(),
        );
        let from = scroll.bounds_for_item(2).unwrap().center();
        start_library_drag(cx, from);
        cx.simulate_keystrokes("down escape");
        cx.simulate_mouse_up(from, MouseButton::Left, Default::default());
        cx.run_until_parked();
        owner.read_with(cx, |ws, _| {
            assert_eq!(ws.selected_library_profile(), Some(original));
        });
        cx.simulate_keystrokes("shift-f10");
        owner.read_with(cx, |ws, _| {
            assert_eq!(ws.primary.ui.menu.open, Some(Menu::Profile(original)));
        });
    }

    #[gpui::test]
    fn switching_windows_cancels_a_library_drag_before_drop(app: &mut gpui::TestAppContext) {
        let config = library();
        let moved = config.profiles[1].id;
        let original = config.profiles[1].group;
        let destination = Some(config.groups[0].id);
        let (_dir, owner, ref mut cx) = filter_workspace(app, config);
        let group = |cx: &gpui::VisualTestContext| {
            owner.read_with(cx, |ws, _| {
                ws.config
                    .profiles
                    .iter()
                    .find(|p| p.id == moved)
                    .unwrap()
                    .group
            })
        };
        let from = owner.read_with(cx, |ws, _| {
            ws.sidebar_scroll.bounds_for_item(5).unwrap().center()
        });
        let to = cx.debug_bounds("group-name-0").unwrap().center();
        start_library_drag(cx, from);
        cx.simulate_mouse_move(to, MouseButton::Left, Default::default());
        cx.deactivate_window();
        cx.run_until_parked();
        assert!(!cx.update(|_, cx| cx.has_active_drag()));
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        cx.simulate_mouse_up(to, MouseButton::Left, Default::default());
        cx.run_until_parked();
        assert_eq!(group(cx), original);
        drag_library_row(cx, from, to);
        assert_eq!(group(cx), destination);
    }

    #[gpui::test]
    fn escape_cancels_a_library_drag_before_mouse_release(app: &mut gpui::TestAppContext) {
        let mut config = long_library();
        config.profiles.truncate(2);
        let first = config.profiles[0].id;
        let (_dir, owner, ref mut cx) = filter_workspace(app, config);
        let scroll = owner.read_with(cx, |ws, _| ws.sidebar_scroll.clone());
        let from = scroll.bounds_for_item(1).unwrap().center();
        let target = scroll.bounds_for_item(2).unwrap();
        let to = gpui::point(target.center().x, target.bottom() - px(2.));
        start_library_drag(cx, from);
        cx.simulate_mouse_move(to, MouseButton::Left, Default::default());
        cx.simulate_keystrokes("escape");
        assert!(
            !cx.update(|_, cx| cx.has_active_drag()),
            "the drag is still active"
        );
        cx.simulate_mouse_move(to, MouseButton::Left, Default::default());
        cx.simulate_mouse_up(to, MouseButton::Left, Default::default());
        cx.run_until_parked();
        assert_eq!(owner.read_with(cx, |ws, _| ws.config.profiles[0].id), first);
        drag_library_row(cx, from, to);
        assert_eq!(owner.read_with(cx, |ws, _| ws.config.profiles[1].id), first);
    }

    #[gpui::test]
    fn library_rows_accept_drops_on_either_side_and_keep_the_moved_profile_selected(
        app: &mut gpui::TestAppContext,
    ) {
        let mut config = long_library();
        config.profiles.truncate(2);
        let moved = config.profiles[0].id;
        let (_dir, owner, ref mut cx) = filter_workspace(app, config);
        let row = |index, cx: &gpui::VisualTestContext| {
            owner.read_with(cx, |ws, _| {
                ws.sidebar_scroll.bounds_for_item(index).unwrap() + ws.sidebar_scroll.offset()
            })
        };
        for (from, to) in [(1, 2), (2, 1)] {
            let target = row(to, cx);
            let edge = if from < to {
                target.bottom() - px(2.)
            } else {
                target.top() + px(2.)
            };
            drag_library_row(
                cx,
                row(from, cx).center(),
                gpui::point(target.center().x, edge),
            );
            owner.read_with(cx, |ws, _| {
                assert_eq!(ws.config.profiles[to - 1].id, moved);
                assert_eq!(ws.selected_library_profile(), Some(moved));
            });
        }
    }

    #[gpui::test]
    fn filtered_drop_after_a_connection_places_it_before_the_next_hidden_sibling(
        app: &mut gpui::TestAppContext,
    ) {
        let mut config = long_library();
        config.profiles.truncate(4);
        let group = Group::new("Servers");
        for profile in &mut config.profiles[1..] {
            profile.group = Some(group.id);
        }
        config.profiles[2].name = "Other".into();
        let destination = Some(group.id);
        config.groups.push(group);
        let moved = config.profiles[0].id;
        let (_dir, owner, ref mut cx) = filter_workspace(app, config);
        cx.simulate_input("node");
        cx.run_until_parked();
        let (from, target) = owner.read_with(cx, |ws, _| {
            let scroll = &ws.sidebar_scroll;
            assert_eq!(ws.library_rows().len(), 5);
            (
                scroll.bounds_for_item(1).unwrap().center(),
                scroll.bounds_for_item(3).unwrap(),
            )
        });
        drag_library_row(
            cx,
            from,
            gpui::point(target.center().x, target.bottom() - px(2.)),
        );
        owner.read_with(cx, |ws, cx| {
            let order: Vec<_> = ws.config.profiles.iter().map(|p| &*p.name).collect();
            assert_eq!(order, ["Node 01", "Node 00", "Other", "Node 03"]);
            assert_eq!(ws.selected_library_profile(), Some(moved));
            assert_eq!(ws.selected_library_group(), destination);
            assert_eq!(ws.session_filter.read(cx).value(), "node");
        });
    }

    #[gpui::test]
    fn library_drop_reveals_the_connection_at_the_end_of_a_large_group(
        app: &mut gpui::TestAppContext,
    ) {
        let mut config = long_library();
        let group = Group::new("Servers");
        let destination = Some(group.id);
        config.groups.push(group);
        let moved = config.profiles[0].id;
        let previous = config.profiles.last().unwrap().id;
        for profile in &mut config.profiles[1..] {
            profile.group = destination;
        }
        let (_dir, owner, ref mut cx) = filter_workspace(app, config);
        let target = cx.debug_bounds("group-name-1").unwrap();
        cx.simulate_click(
            gpui::point(target.left() + px(8.), target.center().y),
            Default::default(),
        );
        let from = owner.read_with(cx, |ws, _| {
            assert_eq!(ws.library_rows().len(), 3);
            ws.sidebar_scroll.bounds_for_item(1).unwrap().center()
        });
        drag_library_row(cx, from, target.center());
        owner.read_with(cx, |ws, _| {
            assert_eq!(ws.selected_library_profile(), Some(moved));
            assert_eq!(ws.selected_library_group(), destination);
            let scroll = &ws.sidebar_scroll;
            let index = ws.library_index(None).unwrap();
            let row = scroll.bounds_for_item(index).unwrap() + scroll.offset();
            assert!(
                ui::fully_visible(row, scroll.bounds()),
                "drop left the moved row offscreen"
            );
        });
        cx.simulate_keystrokes("up");
        owner.read_with(cx, |ws, _| {
            assert_eq!(ws.selected_library_profile(), Some(previous))
        });
    }

    #[gpui::test]
    fn library_drop_selects_the_moved_group_and_keeps_the_filter(app: &mut gpui::TestAppContext) {
        let mut config = library();
        config.groups[1].name = "Backend".into();
        let moved = config.groups[1].id;
        let destination = config.groups[2].id;
        let (_dir, owner, ref mut cx) = filter_workspace(app, config);
        cx.simulate_input("company");
        let from = cx.debug_bounds("group-name-1").unwrap().center();
        let to = cx.debug_bounds("group-name-2").unwrap().center();
        drag_library_row(cx, from, to);
        owner.read_with(cx, |ws, cx| {
            let group = ws.config.groups.iter().find(|g| g.id == moved).unwrap();
            assert_eq!(group.parent, Some(destination));
            assert_eq!(ws.session_filter.read(cx).value(), "company");
            assert_eq!(ws.library_selection, Some(LibraryItem::Group(Some(moved))));
        });
        cx.simulate_keystrokes("right");
        owner.read_with(cx, |ws, _| {
            assert_eq!(
                ws.selected_library_profile(),
                Some(ws.config.profiles[0].id)
            );
        });
    }

    #[gpui::test]
    fn library_drop_before_a_sibling_preserves_keyboard_navigation(app: &mut gpui::TestAppContext) {
        let config = library();
        let moved = config.groups[2].id;
        let child = config.groups[3].id;
        let (_dir, owner, ref mut cx) = filter_workspace(app, config);
        let from = cx.debug_bounds("group-name-2").unwrap().center();
        let target = cx.debug_bounds("group-row-0").unwrap();
        drag_library_row(
            cx,
            from,
            gpui::point(target.center().x, target.top() + px(2.)),
        );
        owner.read_with(cx, |ws, _| {
            assert_eq!(ws.config.groups[0].id, moved);
            assert_eq!(ws.library_selection, Some(LibraryItem::Group(Some(moved))));
        });
        cx.simulate_keystrokes("down");
        owner.read_with(cx, |ws, _| {
            assert_eq!(ws.library_selection, Some(LibraryItem::Group(Some(child))));
        });
    }

    #[gpui::test]
    fn library_drop_after_the_last_group_keeps_both_branches_at_the_same_level(
        app: &mut gpui::TestAppContext,
    ) {
        let config = library();
        let moved = config.groups[0].id;
        let child = config.groups[1].id;
        let other = config.groups[2].id;
        let (_dir, owner, ref mut cx) = filter_workspace(app, config);
        let target = cx.debug_bounds("group-name-2").unwrap();
        cx.simulate_click(target.center(), Default::default());
        cx.simulate_keystrokes("left");
        let from = cx.debug_bounds("group-name-0").unwrap().center();
        let target = cx.debug_bounds("group-row-2").unwrap();
        drag_library_row(
            cx,
            from,
            gpui::point(target.center().x, target.bottom() - px(2.)),
        );
        owner.read_with(cx, |ws, _| {
            let headings: Vec<_> = ws
                .library_rows()
                .iter()
                .filter_map(|row| match row.item {
                    LibraryItem::Group(Some(id)) => Some((id, row.parent)),
                    _ => None,
                })
                .collect();
            assert_eq!(
                headings,
                [(other, None), (moved, None), (child, Some(moved))]
            );
            assert_eq!(ws.library_selection, Some(LibraryItem::Group(Some(moved))));
        });
    }

    #[gpui::test]
    fn filtered_drop_after_a_group_keeps_hidden_siblings_in_order(app: &mut gpui::TestAppContext) {
        let mut config = library();
        config.groups.push(Group::new("Other"));
        let (_dir, owner, ref mut cx) = filter_workspace(app, config);
        cx.simulate_input("company");
        let from = cx.debug_bounds("group-name-0").unwrap().center();
        let target = cx.debug_bounds("group-row-2").unwrap();
        drag_library_row(
            cx,
            from,
            gpui::point(target.center().x, target.bottom() - px(2.)),
        );
        owner.read_with(cx, |ws, _| {
            let roots: Vec<_> = ws
                .config
                .groups
                .iter()
                .filter(|group| group.parent.is_none())
                .map(|group| group.name.as_str())
                .collect();
            assert_eq!(roots, ["Company B", "Company A", "Other"]);
        });
    }

    #[gpui::test]
    fn library_drop_on_a_groups_upper_edge_also_accepts_connections(
        app: &mut gpui::TestAppContext,
    ) {
        let config = library();
        let moved = config.profiles[0].id;
        let destination = config.groups[2].id;
        let (_dir, owner, ref mut cx) = filter_workspace(app, config);
        let from = owner.read_with(cx, |ws, _| {
            ws.sidebar_scroll.bounds_for_item(2).unwrap().center()
        });
        let target = cx.debug_bounds("group-row-2").unwrap();
        drag_library_row(
            cx,
            from,
            gpui::point(target.center().x, target.top() + px(2.)),
        );
        owner.read_with(cx, |ws, _| {
            let profile = ws.config.profiles.iter().find(|p| p.id == moved).unwrap();
            assert_eq!(profile.group, Some(destination));
        });
    }

    #[gpui::test]
    fn library_drop_out_of_matching_path_keeps_the_destination_and_filter(
        app: &mut gpui::TestAppContext,
    ) {
        let config = library();
        let moved = config.profiles[0].id;
        let destination = config.groups[2].id;
        let (_dir, owner, ref mut cx) = filter_workspace(app, config);
        cx.simulate_input("project");
        let from = owner.read_with(cx, |ws, _| {
            ws.sidebar_scroll.bounds_for_item(2).unwrap().center()
        });
        let to = cx.debug_bounds("group-name-2").unwrap().center();
        drag_library_row(cx, from, to);
        owner.read_with(cx, |ws, cx| {
            let profile = ws.config.profiles.iter().find(|p| p.id == moved).unwrap();
            assert_eq!(profile.group, Some(destination));
            assert_eq!(ws.session_filter.read(cx).value(), "project");
            assert_eq!(
                ws.library_selection,
                Some(LibraryItem::Group(Some(destination)))
            );
        });
    }

    #[gpui::test]
    fn moving_a_group_out_of_a_filtered_path_releases_the_hidden_selection(
        app: &mut gpui::TestAppContext,
    ) {
        let config = library();
        let project = config.groups[1].id;
        let (_dir, owner, ref mut cx) = filter_workspace(app, config);
        cx.simulate_input("Company A");
        cx.run_until_parked();
        let at = cx.debug_bounds("group-name-1").unwrap().center();
        owner.update_in(cx, |ws, window, cx| {
            ws.open_group_menu(project, at, window, cx);
            assert_eq!(ws.selected_library_group(), Some(project));
            ws.menu_action(MenuAction::GroupToRoot, window, cx);
        });
        cx.run_until_parked();
        owner.read_with(cx, |ws, cx| {
            assert_eq!(ws.session_filter.read(cx).value(), "Company A");
            assert!(
                ws.config
                    .groups
                    .iter()
                    .any(|g| g.id == project && g.parent.is_none())
            );
            assert_eq!(ws.selected_library_group(), None);
        });
    }

    #[gpui::test]
    fn group_disclosure_toggles_once_per_gesture(app: &mut gpui::TestAppContext) {
        let (_dir, owner, ref mut cx) = filter_workspace(app, library());
        let heading = cx.debug_bounds("group-name-0").unwrap();
        let arrow = cx.debug_bounds("group-disclosure-0").unwrap().center();
        let rows =
            |cx: &gpui::VisualTestContext| owner.read_with(cx, |ws, _| ws.library_rows().len());
        cx.simulate_click(arrow, Default::default());
        assert_eq!(rows(cx), 4);
        second_click(cx, arrow);
        assert_eq!(rows(cx), 4);
        cx.simulate_click(heading.center(), Default::default());
        assert_eq!(rows(cx), 4);
        second_click(cx, heading.center());
        assert_eq!(rows(cx), 6);
    }

    #[gpui::test]
    fn group_disclosure_does_not_start_a_group_drag(app: &mut gpui::TestAppContext) {
        let (_dir, _owner, ref mut cx) = filter_workspace(app, library());
        let heading = cx.debug_bounds("group-name-0").unwrap();
        let arrow = cx.debug_bounds("group-disclosure-0").unwrap().center();
        cx.simulate_mouse_down(arrow, MouseButton::Left, Default::default());
        cx.simulate_mouse_move(heading.center(), MouseButton::Left, Default::default());
        assert!(!cx.update(|_, cx| cx.has_active_drag()));
        cx.simulate_mouse_up(heading.center(), MouseButton::Left, Default::default());
        start_library_drag(cx, heading.center());
        cx.simulate_mouse_up(heading.center(), MouseButton::Left, Default::default());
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
        owner.read_with(cx, |ws, _| assert_eq!(ws.library_rows().len(), 4));
        cx.simulate_keystrokes("down enter");
        owner.update_in(cx, |ws, window, cx| {
            assert_eq!(ws.library_rows().len(), 2);
            ws.menu_action(MenuAction::FilterType(None), window, cx);
            assert_eq!(ws.library_rows().len(), 7);
            ws.menu_action(
                MenuAction::FilterType(Some(ConnectionKind::Local)),
                window,
                cx,
            );
            assert_eq!(ws.library_rows().len(), 5);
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
        let open = open_panes_by_profile(order.into_iter(), &profiles, |id| panes.get(&id));
        assert_eq!(open.len(), 2);
        assert_eq!(open[&ssh.id], [&"running", &"stopped"]);
        assert_eq!(open[&other.id], [&"other"]);
        panes.remove(&3);
        let open = open_panes_by_profile(order.into_iter(), &profiles, |id| panes.get(&id));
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
        assert_eq!(config.profiles[sections[2].profiles[0]].name, "Database");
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
        for query in [
            "company a",
            "app server",
            "company a / project",
            "company a/project",
        ] {
            let sections = library_sections(&config, &collapsed, query, None);
            assert_eq!(sections.len(), 2);
            assert_eq!(sections[0].name, "Company A");
            assert_eq!(sections[1].path, "Company A / Project");
            assert!(!sections[0].collapsed && !sections[1].collapsed);
            assert_eq!(
                config.profiles[sections[1].profiles[0]].id,
                config.profiles[0].id
            );
        }
        let both = library_sections(&config, &collapsed, "project", None);
        assert_eq!(both.len(), 4);
        assert_ne!(both[1].path, both[3].path);
        assert_eq!(collapsed.normal.len(), 2); // Searching never changes saved collapse choices.
        assert!(library_sections(&config, &collapsed, "missing", None).is_empty());
    }

    #[test]
    fn a_group_is_searchable_by_path_before_adding_a_connection() {
        let mut config = library();
        config.profiles.clear();
        let sections =
            library_sections(&config, &LibraryFolds::default(), "company a/project", None);
        assert_eq!(sections.len(), 2);
        assert_eq!(sections[1].path, "Company A / Project");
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
        assert_eq!(
            config.profiles[sections[1].profiles[0]].id,
            config.profiles[0].id
        );
        assert!(
            library_sections(&config, &collapsed, "database", Some(ConnectionKind::Ssh)).is_empty()
        );
        assert!(library_sections(&config, &collapsed, "", Some(ConnectionKind::Rdp)).is_empty());
        assert!(!library_sections(&config, &collapsed, "ssh", None).is_empty());
        assert!(
            !library_sections(
                &config,
                &collapsed,
                &ConnectionKind::Local.label().to_lowercase(),
                None
            )
            .is_empty()
        );
    }
}

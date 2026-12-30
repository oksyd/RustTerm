use super::super::targets::saved_target_changed;
use super::{
    LibraryItem, LibraryPosition, LibraryRow, LibrarySection, Menu, Workspace, library_sections,
};
use crate::app::text_input::{InputEvent, TextInput};
use crate::app::ui;
use gpui::{AnyElement, App, Context, Entity, Subscription, Window};
use rustterm::config::Uuid;
use std::rc::Rc;
pub(super) use ui::speed_search::highlighted;
#[cfg(test)]
use ui::speed_search::match_ranges;

pub(in crate::app::workspace) struct LibrarySearch {
    pub(in crate::app::workspace) query: Entity<TextInput>,
    pub(super) origin: Option<LibraryPosition>,
    menu_focus: Option<Subscription>,
    _subscriptions: Vec<Subscription>,
}

// Row indices belong to one visible tree. Rebuilding it after a fold, filter
// or profile edit drops the previous matches with it.
pub(super) struct Matches {
    query: String,
    indices: Rc<[usize]>,
}

impl LibrarySearch {
    pub(in crate::app::workspace) fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let query = ui::speed_search::input(cx);
        let subscriptions = vec![
            cx.subscribe(&query, |this, _, event, cx| {
                if !this.lock_screen.locked {
                    match event {
                        InputEvent::Changed | InputEvent::Rejected(_) => {
                            this.update_library_match(cx)
                        }
                        InputEvent::Submit => {}
                    }
                }
            }),
            cx.on_blur(
                &query.read(cx).focus_handle(),
                window,
                Workspace::leave_library_search,
            ),
        ];
        Self {
            query,
            origin: None,
            menu_focus: None,
            _subscriptions: subscriptions,
        }
    }
}

impl Workspace {
    fn leave_library_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = self.library_search.query.read(cx);
        if input.focus_handle().is_focused(window) {
            self.library_search.menu_focus = None;
            return;
        }
        // A matching row's menu borrows focus. On dismissal, check whether
        // focus returned to the search or moved to an editor or session.
        let menu = &self.primary.ui.menu;
        if matches!(menu.open, Some(Menu::Group(_) | Menu::Profile(_)))
            && menu.focus.is_focused(window)
            && let Some(query) = input.accepted_value().map(str::trim)
            && !query.is_empty()
            && self
                .library_index(Some(&self.library_matches(query)))
                .is_some()
        {
            self.library_search
                .menu_focus
                .get_or_insert_with(|| cx.on_blur(&menu.focus, window, Self::leave_library_search));
        } else {
            self.clear_library_search(cx);
        }
    }

    pub(super) fn render_library_search(
        &self,
        selected: Option<usize>,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let input = self.library_search.query.read(cx);
        let active = ui::speed_search::active(&self.library_search.query, window, cx);
        let result = active.then(|| self.library_matches(input.value().trim()));
        let matches = result.as_deref().unwrap_or_default();
        let position = selected
            .and_then(|index| matches.binary_search(&index).ok())
            .map_or(0, |index| index + 1);
        ui::speed_search::field(
            ui::RenderPolicy::for_window(window, cx),
            &self.library_search.query,
            active,
            position,
            matches.len(),
            6.,
        )
    }

    pub(super) fn library_rows(&self) -> Rc<[LibraryRow]> {
        let tree = self.library_tree();
        tree.rows
            .get_or_init(|| {
                rows_for_sections(&self.config, &tree.sections, &self.connection_query.text).into()
            })
            .clone()
    }

    pub(super) fn library_matches(&self, query: &str) -> Rc<[usize]> {
        let tree = self.library_tree();
        let mut cached = tree.matches.borrow_mut();
        if let Some(matches) = cached.as_ref()
            && matches.query == query
        {
            return matches.indices.clone();
        }
        let indices = Rc::from(matching_rows(&self.library_rows(), query));
        *cached = Some(Matches {
            query: query.to_owned(),
            indices: Rc::clone(&indices),
        });
        indices
    }

    pub(in crate::app::workspace) fn focus_library(&self, window: &mut Window, cx: &mut App) {
        self.library_search
            .query
            .read(cx)
            .focus_handle()
            .focus(window, cx);
    }

    pub(in crate::app::workspace) fn reconcile_library_targets(
        &mut self,
        next: &rustterm::config::AppConfig,
    ) {
        // Esc must not restore a stale target saved before a filter or speed search.
        let reconcile = |selection: &mut Option<LibraryItem>| {
            if let Some(LibraryItem::Profile(id)) = selection
                && saved_target_changed(*id, &self.config.profiles, &next.profiles)
            {
                *selection = None;
            }
        };
        reconcile(&mut self.library_selection);
        for origin in [
            self.library_filter_origin.as_mut(),
            self.library_search.origin.as_mut(),
            self.library_folds
                .type_view
                .as_mut()
                .and_then(|view| view.origin.as_mut()),
        ]
        .into_iter()
        .flatten()
        {
            reconcile(&mut origin.selection);
        }
    }

    pub(super) fn cancel_library_search(&mut self, cx: &mut Context<Self>) {
        if let Some(origin) = self.library_search.origin.take() {
            self.restore_library_position(origin);
        }
        self.clear_library_search(cx);
    }

    // Explicit actions such as a click or Enter retain the chosen row.
    pub(in crate::app::workspace) fn clear_library_search(&mut self, cx: &mut Context<Self>) {
        self.library_search.menu_focus = None;
        self.library_search.origin = None;
        if let Some(tree) = self.library_cache.tree.get_mut() {
            tree.matches.take();
        }
        self.library_search
            .query
            .update(cx, |input, cx| input.clear(cx));
    }

    pub(in crate::app::workspace) fn selected_library_profile(&self) -> Option<Uuid> {
        match self.library_selection {
            Some(LibraryItem::Profile(id)) => Some(id),
            _ => None,
        }
    }

    pub(in crate::app::workspace) fn selected_library_group(&self) -> Option<Uuid> {
        match self.library_selection {
            Some(LibraryItem::Group(id)) => id,
            Some(LibraryItem::Profile(id)) => self
                .config
                .profiles
                .iter()
                .find(|p| p.id == id)
                .and_then(|p| p.group),
            None => None,
        }
    }

    fn update_library_match(&mut self, cx: &mut Context<Self>) {
        let query = self
            .library_search
            .query
            .read(cx)
            .accepted_value()
            .map(str::trim);
        if query == Some("") {
            self.cancel_library_search(cx);
            return;
        }
        let rows = self.library_rows();
        let origin = self.library_search.origin.get_or_insert_with(|| {
            LibraryPosition::capture(&rows, self.library_selection, &self.sidebar_scroll)
        });
        let anchor = self.library_selection.or(origin.selection);
        let selected = query.and_then(|query| {
            let cursor = anchor.and_then(|item| self.library_tree().positions.get(&item).copied());
            ui::speed_search::preferred_match(&self.library_matches(query), cursor, query, |i| {
                rows.get(i).map(|row| row.name.as_str())
            })
        });
        self.reveal_library_row(&rows, selected);
    }
}

pub(super) fn visible_rows(
    config: &rustterm::config::AppConfig,
    collapsed: &super::LibraryFolds,
    query: &str,
    kind: Option<super::ConnectionKind>,
) -> Vec<LibraryRow> {
    let sections = library_sections(config, collapsed, query, kind);
    rows_for_sections(config, &sections, query)
}

fn rows_for_sections(
    config: &rustterm::config::AppConfig,
    sections: &[LibrarySection],
    query: &str,
) -> Vec<LibraryRow> {
    let mut rows = Vec::new();
    for section in sections {
        rows.push(LibraryRow {
            item: LibraryItem::Group(section.id),
            parent: section.parent,
            name: if query.is_empty() {
                section.name.clone()
            } else {
                section.path.clone()
            },
        });
        rows.extend(section.profiles.iter().map(|&index| {
            let profile = &config.profiles[index];
            LibraryRow {
                item: LibraryItem::Profile(profile.id),
                parent: profile.group,
                name: profile.name.clone(),
            }
        }));
    }
    rows
}

pub(super) fn matching_rows(rows: &[LibraryRow], query: &str) -> Vec<usize> {
    #[cfg(test)]
    MATCH_SCANS.update(|n| n + 1);
    ui::speed_search::matching_names(rows.iter().map(|row| &row.name), query)
}

#[cfg(test)]
thread_local! {
    pub(super) static MATCH_SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
mod tests {
    use super::{LibraryItem, match_ranges, matching_rows, visible_rows};
    use std::collections::HashSet;

    #[test]
    fn speed_search_navigates_visible_names_without_filtering_or_expanding_the_tree() {
        let config = super::super::tests::library();
        let collapsed = super::super::LibraryFolds {
            normal: HashSet::from([Some(config.groups[0].id)]),
            ..Default::default()
        };
        let rows = visible_rows(&config, &collapsed, "", None);
        assert_eq!(
            rows.iter().map(|row| row.name.as_str()).collect::<Vec<_>>(),
            vec!["Company A", "Company B", "Project", "Database"]
        );
        assert_eq!(matching_rows(&rows, "COMPANY"), vec![0, 1]);
        assert_eq!(matching_rows(&rows, "project"), vec![2]);
        assert_eq!(rows[2].item, LibraryItem::Group(Some(config.groups[3].id)));
        assert_eq!(matching_rows(&rows, "database"), vec![3]);
        assert_eq!(rows[3].item, LibraryItem::Profile(config.profiles[1].id));
        assert!(matching_rows(&rows, "App server").is_empty());
        assert_eq!(collapsed.normal, HashSet::from([Some(config.groups[0].id)]));
        assert_eq!(
            rows.len(),
            4,
            "quick locate must keep non-matching rows visible"
        );
    }

    #[test]
    fn speed_search_respects_the_existing_text_and_connection_type_filters() {
        let mut config = super::super::tests::library();
        config.profiles[0].connection = rustterm::config::Connection::Ssh(Default::default());
        let rows = visible_rows(
            &config,
            &Default::default(),
            "app",
            Some(super::super::ConnectionKind::Ssh),
        );
        assert_eq!(rows.len(), 3);
        assert_eq!(matching_rows(&rows, "server"), vec![2]);
        assert!(matching_rows(&rows, "database").is_empty());
        assert!(
            matching_rows(&rows, "ssh").is_empty(),
            "quick locate matches displayed names, not hidden metadata"
        );
    }

    #[test]
    fn names_and_paths_match_without_case_sensitivity() {
        let path = "Company / Payments / Production";
        assert_eq!(match_ranges(path, "PAY"), vec![10..13]);
        assert_eq!(match_ranges(path, "company / pay"), vec![0..13]);
        assert!(match_ranges(path, "staging").is_empty());
        assert!(match_ranges(path, "").is_empty());
    }

    #[test]
    fn highlights_preserve_original_unicode_boundaries() {
        for (name, query, expected) in [
            ("公司 / 项目甲 / 项目乙", "项目", vec!["项目", "项目"]),
            ("🦀 / Équipe / İSTANBUL", "équipe", vec!["Équipe"]),
            ("🦀 / Équipe / İSTANBUL", "istanbul", vec![]),
            ("🦀 / İSTANBUL", "i", vec!["İ"]),
            ("İİ", "i", vec!["İİ"]),
            ("App / APP", "app", vec!["App", "APP"]),
        ] {
            let ranges = match_ranges(name, query);
            let actual: Vec<_> = ranges.iter().map(|range| &name[range.clone()]).collect();
            assert_eq!(actual, expected, "{name}: {query}");
        }
    }
}

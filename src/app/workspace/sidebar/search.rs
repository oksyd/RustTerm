use super::super::targets::saved_target_changed;
use super::{LibraryItem, LibraryPosition, LibraryRow, Workspace, library_sections};
use crate::app::text_input::{InputEvent, TextInput};
use crate::app::ui;
use gpui::{AnyElement, App, Context, Entity, Subscription, Window};
use rustterm::config::Uuid;
pub(super) use ui::speed_search::highlighted;
#[cfg(test)]
use ui::speed_search::match_ranges;

pub(in crate::app::workspace) struct LibrarySearch {
    pub(in crate::app::workspace) query: Entity<TextInput>,
    origin: Option<LibraryPosition>,
    _subscriptions: Vec<Subscription>,
}

impl LibrarySearch {
    pub(in crate::app::workspace) fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let query = ui::speed_search::input(cx);
        let subscriptions = vec![
            cx.subscribe(&query, |this, _, event, cx| {
                if !this.lock_screen.locked {
                    match event {
                        InputEvent::Changed => this.update_library_match(cx),
                        InputEvent::Rejected(_) => this.library_selection = None,
                        InputEvent::Submit => {}
                    }
                }
            }),
            // Preedit also reveals the temporary field; only committed text
            // changes the selection, so IME candidate navigation stays intact.
            cx.observe(&query, |_, _, cx| cx.notify()),
            cx.on_blur(&query.read(cx).focus_handle(), window, |this, _, cx| {
                this.clear_library_search(cx);
            }),
        ];
        Self {
            query,
            origin: None,
            _subscriptions: subscriptions,
        }
    }
}

impl Workspace {
    pub(super) fn render_library_search(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let input = self.library_search.query.read(cx);
        let active = ui::speed_search::active(&self.library_search.query, window, cx);
        let rows = if active {
            self.library_rows(cx)
        } else {
            Vec::new()
        };
        let matches = matching_rows(&rows, input.value().trim());
        let position = matches
            .iter()
            .position(|&index| Some(rows[index].item) == self.library_selection)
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

    pub(super) fn library_rows(&self, cx: &App) -> Vec<LibraryRow> {
        let query = self.session_filter.read(cx).value().trim().to_lowercase();
        visible_rows(
            &self.config,
            &self.library_folds,
            &query,
            self.connection_type,
        )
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
            self.restore_library_position(origin, cx);
        }
        self.clear_library_search(cx);
    }

    // Explicit actions such as a click or Enter retain the chosen row.
    pub(in crate::app::workspace) fn clear_library_search(&mut self, cx: &mut Context<Self>) {
        self.library_search.origin = None;
        self.library_search
            .query
            .update(cx, |input, cx| input.clear(cx));
        cx.notify();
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

    pub(super) fn update_library_match(&mut self, cx: &mut Context<Self>) {
        let query = self.library_search.query.read(cx).value().trim();
        if query.is_empty() {
            self.cancel_library_search(cx);
            return;
        }
        let rows = self.library_rows(cx);
        let origin = self.library_search.origin.get_or_insert_with(|| {
            LibraryPosition::capture(&rows, self.library_selection, &self.sidebar_scroll)
        });
        let matches = matching_rows(&rows, query);
        let anchor = self.library_selection.or(origin.selection);
        let cursor = rows.iter().position(|row| Some(row.item) == anchor);
        let selected = ui::speed_search::nearest_match(&matches, cursor);
        self.library_selection = selected.map(|index| rows[index].item);
        if let Some(index) = selected {
            self.sidebar_scroll.scroll_to_item(index);
        }
        cx.notify();
    }
}

pub(super) fn visible_rows(
    config: &rustterm::config::AppConfig,
    collapsed: &super::LibraryFolds,
    query: &str,
    kind: Option<super::ConnectionKind>,
) -> Vec<LibraryRow> {
    let mut rows = Vec::new();
    for section in library_sections(config, collapsed, query, kind) {
        rows.push(LibraryRow {
            item: LibraryItem::Group(section.id),
            parent: section.parent,
            name: if query.is_empty() {
                section.name
            } else {
                section.path
            },
        });
        rows.extend(section.profiles.into_iter().map(|(_, profile)| LibraryRow {
            item: LibraryItem::Profile(profile.id),
            parent: profile.group,
            name: profile.name.clone(),
        }));
    }
    rows
}

pub(super) fn matching_rows(rows: &[LibraryRow], query: &str) -> Vec<usize> {
    ui::speed_search::matching_names(rows.iter().map(|row| &row.name), query)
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

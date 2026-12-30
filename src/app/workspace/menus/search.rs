//! Search within a live list without changing the order of its rows.
use super::{ChildMenu, Menu, MenuAction, MenuItem, Workspace, ui};
use crate::app::route_labels::{ConnectionQuery, ConnectionRank, matches_terms};
use crate::app::text_input::TextInput;
use crate::app::workspace::{
    connection_labels::{SessionMatch, matches_connection, session_query},
    tab_windows::Sessions,
    targets::PaneProfiles,
    window_ui::MenuState,
};
use gpui::{App, Context, KeyDownEvent, Window};
use rustterm::config::Profile;

#[cfg(test)]
thread_local! {
    static MATCH_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl Menu {
    pub(super) fn searchable(self) -> bool {
        matches!(
            self,
            Self::Tabs(_) | Self::Transfers(_) | Self::Child(ChildMenu::RecentlyClosed(_))
        )
    }
}

pub(in crate::app::workspace) struct MenuSearch {
    pub(super) input: gpui::Entity<TextInput>,
    preview: Option<SearchPreview>,
}

struct SearchPreview {
    // Searching can expand a split into several rows. Remember the action, not its row.
    origin: MenuAction,
    offset: gpui::Point<gpui::Pixels>,
    query: String,
    matches: Vec<usize>,
    tabs: Option<(u64, Vec<MenuItem>)>,
}

impl MenuItem {
    fn opened_session<'a>(
        &self,
        profiles: &'a PaneProfiles,
    ) -> Option<(usize, std::borrow::Cow<'a, Profile>)> {
        let MenuAction::ActivateTab { pane, .. } = self.action else {
            return None;
        };
        Some((pane, self.tab()?.database.display(profiles.get(&pane)?)))
    }

    fn directory(&self) -> Option<&str> {
        self.details
            .get(self.tab()?.directory_line?)
            .map(String::as_str)
    }

    fn match_rank(
        &self,
        sessions: &Sessions<'_>,
        search: &ConnectionQuery,
    ) -> Option<SessionMatch> {
        #[cfg(test)]
        MATCH_VISITS.update(|count| count + 1);
        if let MenuAction::ReopenClosedTab(id) = self.action {
            return sessions
                .recovery
                .closed_match(id, search, &self.search_label());
        }
        // A session can have an alias or a number distinct from the saved profile name.
        let directory = self.directory();
        let query = &session_query(&search.text, directory);
        let Some((pane, profile)) = self.opened_session(sessions.profiles) else {
            return matches_terms(&self.search_label().to_lowercase(), query).then(|| {
                (
                    true,
                    ConnectionRank::name(&self.label, query)
                        .with_group(None, query)
                        .with_directory(directory, search),
                )
            });
        };
        if !matches_connection(query, &profile, &self.label, &self.details.join(" ")) {
            return None;
        }
        let name = ConnectionRank::name(&self.label, query);
        let rank = name
            .with_session_details(self.details.iter().map(String::as_str), query)
            .with_connection(&profile.connection, search);
        let group = self
            .tab()
            .and_then(|tab| tab.group_line)
            .and_then(|i| self.details.get(i));
        Some((
            !sessions.names.matches_number(pane, query),
            rank.with_group(group.map(String::as_str), query)
                .with_directory(directory, search),
        ))
    }

    fn search_label(&self) -> String {
        let mut label = self.label.to_string();
        for detail in &self.details {
            label.push(' ');
            label.push_str(detail);
        }
        label
    }
}

impl SearchPreview {
    // Reveal the best match on edits and preserve manual scrolling on refresh.
    fn update_matches(
        &mut self,
        menu: Menu,
        items: &[MenuItem],
        sessions: &Sessions<'_>,
        query: &str,
        current: usize,
    ) -> Option<usize> {
        // Filenames search literally. Even a single term can be a complete tab name or group path.
        if matches!(menu, Menu::Transfers(_)) {
            self.matches =
                ui::speed_search::matching_names(items.iter().map(MenuItem::search_label), query);
            if self.query != query {
                query.clone_into(&mut self.query);
                return ui::speed_search::preferred_match(
                    &self.matches,
                    Some(current),
                    query,
                    |i| match &items[i].context {
                        super::RowContext::File(name) => Some(name),
                        _ => None,
                    },
                );
            }
            return None;
        }
        let search = ConnectionQuery::new(query);
        let query = search.key();
        // Rows carry the live order, aliases and directories. The profile
        // revision covers searchable account fields omitted from a label.
        let revision = sessions.profiles.revision();
        let unchanged = self
            .tabs
            .as_ref()
            .is_some_and(|(last, rows)| *last == revision && rows == items);
        if !unchanged {
            self.tabs = Some((revision, items.to_vec()));
        } else if self.query == query {
            return None;
        }
        // Resolve ties from the opening tab, not an intermediate preview.
        let origin = items
            .iter()
            .position(|item| item.action == self.origin)
            .unwrap_or(current);
        self.matches.clear();
        let best = items
            .iter()
            .enumerate()
            .filter_map(|(index, item)| {
                let rank = item.match_rank(sessions, &search)?;
                self.matches.push(index);
                Some((rank, index < origin, index))
            })
            .min();
        // A refresh must respect the user's manual selection.
        if self.query == query {
            return None;
        }
        query.clone_into(&mut self.query);
        best.map(|(_, _, index)| index)
    }
}

impl MenuSearch {
    pub(super) fn clear(&self, cx: &mut App) -> bool {
        if self.input.read(cx).value().is_empty() && !self.input.read(cx).edit_rejected() {
            return false;
        }
        self.input
            .update(cx, |input, cx| input.replace_value("", cx));
        true
    }

    pub(super) fn edits_text(&self, event: &KeyDownEvent, cx: &App) -> bool {
        let input = self.input.read(cx);
        let key = event.keystroke.key.as_str();
        let modifiers = event.keystroke.modifiers;
        if input.has_pending_input() {
            return true;
        }
        if modifiers.control || modifiers.alt || modifiers.platform {
            return false;
        }
        match key {
            "escape" | "tab" | "enter" | "return" => false,
            "left" | "right" | "home" | "end" | "space" => !input.value().is_empty(),
            _ => !ui::speed_search::navigation_key(key),
        }
    }
}

impl MenuState {
    pub(super) fn tracked_index(
        &mut self,
        menu: Menu,
        items: &[MenuItem],
        sessions: &Sessions<'_>,
        cx: &App,
    ) -> Option<usize> {
        let action = self.tracked?;
        let position = |action| items.iter().position(|item| item.action == action);
        let scroll = self.scroll_for(menu).clone();
        let Some(search) = &mut self.search else {
            return position(action);
        };
        let query = search.input.read(cx).value();
        if query.is_empty() {
            if let Some(preview) = search.preview.take() {
                let index = position(preview.origin)?;
                scroll.set_offset(preview.offset);
                return Some(index);
            }
            return position(action);
        }
        let current = position(action)?;
        let preview = search.preview.get_or_insert_with(|| SearchPreview {
            origin: action,
            offset: scroll.offset(),
            query: String::new(),
            matches: Vec::new(),
            tabs: None,
        });
        if let Some(index) = preview.update_matches(menu, items, sessions, query, current) {
            // Refining a search can keep the same row after the user scrolled past it.
            scroll.scroll_to_item(index);
            return Some(index);
        }
        // A live refresh can remove the current row from the matches. Keep it
        // as the navigation anchor without accepting a different row on Enter.
        Some(current)
    }

    pub(in crate::app::workspace) fn has_pending_input(&self, cx: &App) -> bool {
        self.search
            .as_ref()
            .is_some_and(|search| search.input.read(cx).has_pending_input())
    }

    pub(in crate::app::workspace) fn searching(&self, window: &Window, cx: &App) -> bool {
        self.search
            .as_ref()
            .is_some_and(|search| ui::speed_search::active(&search.input, window, cx))
    }

    pub(super) fn focus_popup(&mut self, window: &mut Window, cx: &mut Context<Workspace>) {
        self.search = None;
        if self.open.is_some_and(Menu::searchable) {
            let input = if matches!(self.open, Some(Menu::Transfers(_))) {
                ui::speed_search::file_input(cx, rustterm::i18n::messages::SFTP_INVALID_INPUT)
            } else {
                ui::speed_search::input(cx)
            };
            input.read(cx).focus_handle().focus(window, cx);
            self.search = Some(MenuSearch {
                input,
                preview: None,
            });
        } else {
            self.focus.focus(window, cx);
        }
    }

    pub(super) fn match_indices(&self) -> Option<&[usize]> {
        Some(&self.search.as_ref()?.preview.as_ref()?.matches)
    }

    pub(super) fn matches_row(&self, index: usize) -> bool {
        self.match_indices()
            .is_none_or(|rows| rows.binary_search(&index).is_ok())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn overflow_navigation_reuses_matches_until_a_tab_changes(app: &mut gpui::TestAppContext) {
        let (_dir, owner, ref mut cx) =
            crate::app::workspace::test_support::workspace(app, Default::default());
        let first = owner.update_in(cx, |ws, window, cx| {
            // A shell reporting a new directory must invalidate the matches.
            // Keep all three rows stable while navigating with the keyboard.
            ws.remove_hosted_panes(&[ws.primary.focused()], window, cx);
            let [_, first] = ["Build", "Target Canary"].map(|name| {
                let slot = ws.reserve_pane(None, None);
                let profile = Profile::ssh(name, Default::default());
                ws.add_session(profile, Err(anyhow::anyhow!("offline")), slot, window, cx);
                slot.id
            });
            first
        });
        let origin = open_tab_list(&owner, cx);
        cx.simulate_input("target");
        cx.run_until_parked();
        MATCH_VISITS.set(0);
        cx.simulate_keystrokes("down");
        cx.run_until_parked();
        owner.read_with(cx, |ws, _| {
            assert!(matches!(ws.primary.ui.menu.tracked, Some(MenuAction::ActivateTab { pane, .. }) if pane == first));
            assert_eq!(ws.primary.ui.menu.match_indices(), Some([1, 2].as_slice()));
            assert_eq!(MATCH_VISITS.get(), 0, "repeated an unchanged tab search");
        });
        owner.update(cx, |ws, cx| {
            ws.session_names.set_alias(origin, "Target Canary");
            cx.notify();
        });
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_input("target canary");
        cx.run_until_parked();
        owner.read_with(cx, |ws, _| {
            assert_eq!(ws.primary.ui.menu.match_indices(), Some([1, 2].as_slice()));
            assert!(matches!(ws.primary.ui.menu.tracked, Some(MenuAction::ActivateTab { pane, .. }) if pane == origin));
        });
        owner.update(cx, |ws, cx| {
            ws.session_names.set_alias(origin, "Logs");
            cx.notify();
        });
        cx.run_until_parked();
        owner.read_with(cx, |ws, _| {
            assert_eq!(ws.primary.ui.menu.match_indices(), Some([1].as_slice()));
        });
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        owner.read_with(cx, |ws, _| {
            assert_eq!(
                ws.primary.focused(),
                origin,
                "refresh silently selected another session"
            );
            assert!(ws.primary.ui.menu.open.is_some());
        });
        cx.simulate_keystrokes("down enter");
        cx.run_until_parked();
        owner.read_with(cx, |ws, _| assert_eq!(ws.primary.focused(), first));
    }

    fn open_tab_list(owner: &gpui::Entity<Workspace>, cx: &mut gpui::VisualTestContext) -> usize {
        cx.simulate_resize(gpui::size(gpui::px(420.), gpui::px(440.)));
        let origin = owner.update_in(cx, |ws, window, cx| {
            window.activate_window();
            let slot = ws.reserve_pane(None, None);
            let profile = Profile::ssh("Target", Default::default());
            ws.add_session(profile, Err(anyhow::anyhow!("offline")), slot, window, cx);
            slot.id
        });
        cx.run_until_parked();
        let trigger = cx.debug_bounds("all-workspace-tabs").unwrap();
        cx.simulate_click(trigger.center(), Default::default());
        origin
    }

    #[gpui::test]
    fn overflow_search_distinguishes_same_name_local_shells(app: &mut gpui::TestAppContext) {
        let (_dir, owner, ref mut cx) =
            crate::app::workspace::test_support::workspace(app, Default::default());
        cx.simulate_resize(gpui::size(gpui::px(420.), gpui::px(440.)));
        let [target, origin] = owner.update_in(cx, |ws, window, cx| {
            window.activate_window();
            ["project-bash", "project-fish"].map(|shell| {
                let profile = Profile::local(
                    "Project",
                    rustterm::config::LocalConfig {
                        shell: shell.into(),
                        args: vec!["private-argument".into()],
                        ..Default::default()
                    },
                );
                let slot = ws.reserve_pane(None, None);
                ws.add_session(profile, Err(anyhow::anyhow!("offline")), slot, window, cx);
                slot.id
            })
        });
        cx.run_until_parked();
        let trigger = cx.debug_bounds("all-workspace-tabs").unwrap();
        cx.simulate_click(trigger.center(), Default::default());
        cx.run_until_parked();
        owner.read_with(cx, |ws, cx| {
            let menu = ws.primary.ui.menu.open.unwrap();
            let entries = ws.menu_items(menu, cx);
            let item = entries.iter().find(|item| {
                matches!(item.action, MenuAction::ActivateTab { pane, .. } if pane == target)
            }).unwrap();
            assert_eq!(item.label, "Project");
            assert!(item.search_label().contains("project-bash"));
            assert!(!item.search_label().contains("private-argument"));
        });
        cx.simulate_input("project-bash");
        cx.run_until_parked();
        assert_eq!(owner.read_with(cx, |ws, _| ws.primary.focused()), origin);
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(owner.read_with(cx, |ws, _| ws.primary.focused()), target);
    }

    #[gpui::test]
    fn overflow_search_finds_a_compact_group_path_and_prefers_the_complete_tab_name(
        app: &mut gpui::TestAppContext,
    ) {
        use rustterm::config::Group;
        let (_dir, owner, ref mut cx) =
            crate::app::workspace::test_support::workspace(app, Default::default());
        cx.simulate_resize(gpui::size(gpui::px(420.), gpui::px(440.)));
        let [target, backup] = owner.update_in(cx, |ws, window, cx| {
            window.activate_window();
            let company = Group::new("Company");
            let mut project = Group::new("Project");
            project.parent = Some(company.id);
            let group = project.id;
            ws.config.groups.extend([company, project]);
            ["api", "api-backup"].map(|name| {
                let mut profile = Profile::ssh(name, Default::default());
                profile.group = (name == "api").then_some(group);
                ws.config.profiles.push(profile.clone());
                let slot = ws.reserve_pane(None, None);
                ws.add_session(profile, Err(anyhow::anyhow!("offline")), slot, window, cx);
                slot.id
            })
        });
        cx.run_until_parked();
        let trigger = cx.debug_bounds("all-workspace-tabs").unwrap();
        cx.simulate_click(trigger.center(), Default::default());
        cx.simulate_input("API");
        cx.run_until_parked();
        let selected = |cx: &gpui::VisualTestContext| {
            owner.read_with(cx, |ws, _| match ws.primary.ui.menu.tracked {
                Some(MenuAction::ActivateTab { pane, .. }) => Some(pane),
                _ => None,
            })
        };
        assert_eq!(selected(cx), Some(target));
        cx.simulate_keystrokes("down");
        cx.run_until_parked();
        assert_eq!(selected(cx), Some(backup));
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_input("company/project");
        cx.run_until_parked();
        assert_eq!(owner.read_with(cx, |ws, _| ws.primary.focused()), backup);
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(owner.read_with(cx, |ws, _| ws.primary.focused()), target);
    }

    #[gpui::test]
    fn overflow_search_prefers_the_exact_nested_group_for_identical_tab_names(
        app: &mut gpui::TestAppContext,
    ) {
        use rustterm::config::Group;
        let (_dir, owner, ref mut cx) =
            crate::app::workspace::test_support::workspace(app, Default::default());
        cx.simulate_resize(gpui::size(gpui::px(420.), gpui::px(440.)));
        let [target, other] = owner.update_in(cx, |ws, window, cx| {
            window.activate_window();
            let company = Group::new("Company");
            let parent = company.id;
            ws.config.groups.push(company);
            // A saved connection name can look like a path without being its group.
            [
                ("Production", "Gateway"),
                ("Preproduction", "Production / Legacy"),
            ]
            .map(|(name, saved)| {
                let mut group = Group::new(name);
                group.parent = Some(parent);
                let mut profile = Profile::ssh(saved, Default::default());
                profile.group = Some(group.id);
                ws.config.groups.push(group);
                ws.config.profiles.push(profile.clone());
                let slot = ws.reserve_pane(None, None);
                ws.add_session(profile, Err(anyhow::anyhow!("offline")), slot, window, cx);
                if saved != "Gateway" {
                    ws.session_names.set_alias(slot.id, "Gateway");
                }
                slot.id
            })
        });
        cx.run_until_parked();
        let trigger = cx.debug_bounds("all-workspace-tabs").unwrap();
        cx.simulate_click(trigger.center(), Default::default());
        cx.simulate_input("production gateway");
        cx.run_until_parked();
        owner.read_with(cx, |ws, _| {
            assert_eq!(ws.primary.focused(), other);
            assert!(matches!(ws.primary.ui.menu.tracked,
                Some(MenuAction::ActivateTab { pane, .. }) if pane == target));
        });
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(owner.read_with(cx, |ws, _| ws.primary.focused()), target);
    }

    #[gpui::test]
    fn overflow_search_keeps_a_trailing_slash_literal_in_group_names(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, ref mut cx) =
            crate::app::workspace::test_support::workspace(app, Default::default());
        owner.update_in(cx, |ws, window, cx| {
            for name in ["/team", "/team/api"] {
                let group = rustterm::config::Group::new(name);
                let mut profile = Profile::ssh("Dev", Default::default());
                profile.group = Some(group.id);
                ws.config.groups.push(group);
                ws.config.profiles.push(profile.clone());
                let slot = ws.reserve_pane(None, None);
                ws.add_session(profile, Err(anyhow::anyhow!("offline")), slot, window, cx);
            }
        });
        open_tab_list(&owner, cx);
        cx.simulate_input("/team/");
        cx.run_until_parked();
        owner.read_with(cx, |ws, _| {
            assert_eq!(ws.primary.ui.menu.match_indices().unwrap().len(), 1);
        });
    }

    #[gpui::test]
    fn overflow_search_distinguishes_session_numbers_from_ssh_ports(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, ref mut cx) =
            crate::app::workspace::test_support::workspace(app, Default::default());
        cx.simulate_resize(gpui::size(gpui::px(480.), gpui::px(440.)));
        let [first, second] = owner.update_in(cx, |ws, window, cx| {
            window.activate_window();
            let profile = Profile::ssh(
                "Build",
                rustterm::config::SshConfig {
                    host: "build.example".into(),
                    username: "deploy".into(),
                    ..Default::default()
                },
            );
            let panes = [profile.clone(), profile].map(|profile| {
                let slot = ws.reserve_pane(None, None);
                ws.add_session(profile, Err(anyhow::anyhow!("offline")), slot, window, cx);
                slot.id
            });
            ws.session_names.set_alias(panes[1], "Logs");
            ws.focus_pane(panes[0], window, cx);
            panes
        });
        cx.run_until_parked();
        let trigger = cx.debug_bounds("all-workspace-tabs").unwrap();
        cx.simulate_click(trigger.center(), Default::default());
        for (query, expected) in [
            ("build.example:22", first),
            ("deploy :2", second),
            ("build :2", second),
        ] {
            cx.simulate_keystrokes("ctrl-a");
            cx.simulate_input(query);
            cx.run_until_parked();
            owner.read_with(cx, |ws, _| {
                assert!(matches!(ws.primary.ui.menu.tracked, Some(MenuAction::ActivateTab { pane, .. }) if pane == expected), "{query}");
                assert_eq!(ws.primary.focused(), first);
            });
        }
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(owner.read_with(cx, |ws, _| ws.primary.focused()), second);
    }

    #[gpui::test]
    fn overflow_search_preserves_original_ssh_name_when_qualified_by_host(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, ref mut cx) =
            crate::app::workspace::test_support::workspace(app, Default::default());
        cx.simulate_resize(gpui::size(gpui::px(420.), gpui::px(440.)));
        let [target, backup] = owner.update_in(cx, |ws, window, cx| {
            window.activate_window();
            let panes = ["api", "api-backup"].map(|name| {
                let profile = Profile::ssh(
                    name,
                    rustterm::config::SshConfig {
                        host: "build.example".into(),
                        username: "deploy".into(),
                        ..Default::default()
                    },
                );
                let slot = ws.reserve_pane(None, None);
                ws.add_session(profile, Err(anyhow::anyhow!("offline")), slot, window, cx);
                slot.id
            });
            ws.session_names.set_alias(panes[0], "Logs");
            panes
        });
        cx.run_until_parked();
        let trigger = cx.debug_bounds("all-workspace-tabs").unwrap();
        cx.simulate_click(trigger.center(), Default::default());
        for query in [
            "Logs build.example",
            "api build.example",
            "deploy@build.example api",
        ] {
            cx.simulate_keystrokes("ctrl-a");
            cx.simulate_input(query);
            cx.run_until_parked();
            owner.read_with(cx, |ws, _| {
                assert_eq!(ws.primary.focused(), backup);
                assert!(matches!(ws.primary.ui.menu.tracked, Some(MenuAction::ActivateTab { pane, .. }) if pane == target), "{query}");
            });
        }
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(owner.read_with(cx, |ws, _| ws.primary.focused()), target);
    }

    #[gpui::test]
    fn overflow_search_prefers_the_exact_live_login_and_accepts_the_copied_address(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, ref mut cx) =
            crate::app::workspace::test_support::workspace(app, Default::default());
        cx.simulate_resize(gpui::size(gpui::px(480.), gpui::px(440.)));
        let [target, other, backup] = owner.update_in(cx, |ws, window, cx| {
            window.activate_window();
            let panes = [("ops", 22), ("Ops", 22), ("devops", 2222)].map(|(username, port)| {
                let profile = Profile::ssh(
                    "Build",
                    rustterm::config::SshConfig {
                        host: "build.example".into(),
                        username: username.into(),
                        port,
                        ..Default::default()
                    },
                );
                let slot = ws.reserve_pane(None, None);
                ws.add_session(profile, Err(anyhow::anyhow!("offline")), slot, window, cx);
                slot.id
            });
            ws.session_names.set_alias(panes[2], "Build logs");
            panes
        });
        cx.run_until_parked();
        let trigger = cx.debug_bounds("all-workspace-tabs").unwrap();
        cx.simulate_click(trigger.center(), Default::default());
        cx.run_until_parked();
        for (query, expected, count) in [
            ("Build", target, 3),
            ("Build logs", backup, 1),
            ("ops@build.example:22", target, 3),
            ("ssh://devops@build.example:2222", backup, 1),
            ("ssh://Ops@build.example", other, 1),
            ("ssh://ops@build.example", target, 1),
        ] {
            cx.update(|_, cx| cx.write_to_clipboard(gpui::ClipboardItem::new_string(query.into())));
            cx.simulate_keystrokes("ctrl-a ctrl-v");
            cx.run_until_parked();
            owner.read_with(cx, |ws, _| {
                let menu = &ws.primary.ui.menu;
                assert_eq!(menu.match_indices().unwrap().len(), count, "{query}");
                assert!(
                    matches!(menu.tracked, Some(MenuAction::ActivateTab { pane, .. }) if pane == expected),
                    "{query}"
                );
                assert_eq!(ws.primary.focused(), backup);
            });
        }
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(owner.read_with(cx, |ws, _| ws.primary.focused()), target);
    }

    #[gpui::test]
    fn resizing_keeps_the_first_paste_in_tab_search(app: &mut gpui::TestAppContext) {
        let (_dir, owner, ref mut cx) =
            crate::app::workspace::test_support::workspace(app, Default::default());
        let origin = open_tab_list(&owner, cx);
        let copy = cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
        cx.simulate_keystrokes("ctrl-v");
        cx.simulate_resize(gpui::size(gpui::px(1460.), gpui::px(740.)));
        cx.run_until_parked();
        let tab = cx.debug_bounds("active-workspace-tab").unwrap();
        let mut previous = tab.center();
        previous.x -= tab.size.width;
        cx.simulate_click(previous, Default::default());
        cx.run_until_parked();
        owner.read_with(cx, |ws, _| assert_eq!(ws.primary.focused(), origin));
        owner.update_in(cx, |ws, window, cx| {
            let tab = ws.primary.selected().unwrap().id;
            ws.move_dragged_tab(tab, None, None, window, cx);
        });
        cx.run_until_parked();
        owner.read_with(cx, |ws, _| {
            assert!(ws.detached.is_empty(), "moved during search paste")
        });
        cx.update(|_, cx| copy.publish("Local".into(), cx));
        cx.run_until_parked();
        cx.update(|window, cx| {
            let ws = owner.read(cx);
            let menu = &ws.primary.ui.menu;
            assert!(menu.searching(window, cx));
            assert_eq!(
                menu.search.as_ref().unwrap().input.read(cx).value(),
                "Local"
            );
            assert_eq!(ws.primary.focused(), origin);
        });
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        owner.read_with(cx, |ws, _| {
            assert_ne!(ws.primary.focused(), origin);
            assert!(ws.primary.ui.menu.open.is_none());
        });
    }

    #[gpui::test]
    fn overflow_unmatched_enter_and_escape_keep_the_browsed_position(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, ref mut cx) =
            crate::app::workspace::test_support::workspace(app, Default::default());
        owner.update_in(cx, |ws, window, cx| {
            for n in 0..24 {
                let slot = ws.reserve_pane(None, None);
                ws.add_session(
                    Profile::ssh(format!("Node {n}"), Default::default()),
                    Err(anyhow::anyhow!("offline")),
                    slot,
                    window,
                    cx,
                );
            }
        });
        let origin = open_tab_list(&owner, cx);
        cx.simulate_keystrokes("end");
        cx.run_until_parked();
        let scroll = owner.read_with(cx, |ws, _| ws.primary.ui.menu.scroll.clone());
        let browse = |cx: &mut gpui::VisualTestContext| {
            cx.simulate_event(gpui::ScrollEvent {
                position: scroll.bounds().center(),
                delta: gpui::ScrollDelta::Pixels(gpui::point(
                    gpui::px(0.),
                    scroll.handle.max_offset().y / 2.,
                )),
                ..Default::default()
            });
            cx.run_until_parked();
            scroll.offset()
        };
        let bottom = scroll.offset();
        let before = browse(cx);
        assert_ne!(before, bottom);
        cx.simulate_input("z");
        cx.run_until_parked();
        owner.read_with(cx, |ws, _| {
            assert_eq!(ws.primary.ui.menu.match_indices(), Some(&[][..]))
        });
        assert_eq!(
            scroll.offset(),
            before,
            "an unmatched search moved the list"
        );
        let during = browse(cx);
        assert_ne!(before, during);
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(scroll.offset(), during, "Enter jumped to an unmatched tab");
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert_eq!(scroll.offset(), before);
        owner.read_with(cx, |ws, _| {
            assert_eq!(ws.primary.focused(), origin);
            assert!(ws.primary.ui.menu.open.is_some());
        });
    }

    #[gpui::test]
    fn undoing_a_cleared_tab_search_restores_the_match_before_switching(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, ref mut cx) =
            crate::app::workspace::test_support::workspace(app, Default::default());
        let local = owner.read_with(cx, |ws, _| ws.primary.focused());
        let origin = open_tab_list(&owner, cx);
        cx.simulate_input("Local");
        cx.run_until_parked();
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(owner.read_with(cx, |ws, _| ws.primary.ui.menu.match_indices().is_none()));
        cx.simulate_keystrokes("ctrl-z");
        cx.run_until_parked();
        owner.read_with(cx, |ws, cx| {
            let menu = &ws.primary.ui.menu;
            assert_eq!(
                menu.search.as_ref().unwrap().input.read(cx).value(),
                "Local"
            );
            assert_eq!(ws.primary.focused(), origin);
        });
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(owner.read_with(cx, |ws, _| ws.primary.focused()), local);
    }

    #[gpui::test]
    fn overflow_cancelled_click_preserves_the_keyboard_selection(app: &mut gpui::TestAppContext) {
        let (_dir, owner, ref mut cx) =
            crate::app::workspace::test_support::workspace(app, Default::default());
        let local = owner.read_with(cx, |ws, _| ws.primary.focused());
        let origin = open_tab_list(&owner, cx);
        cx.simulate_keystrokes("home");
        cx.run_until_parked();
        let selected = cx.debug_bounds("selected-tab-menu-row").unwrap().center();
        let other = owner.read_with(cx, |ws, _| {
            let scroll = &ws.primary.ui.menu.scroll;
            scroll.bounds_for_item(1).unwrap().center() + scroll.offset()
        });
        let button = gpui::MouseButton::Left;
        cx.simulate_mouse_down(selected, button, Default::default());
        cx.simulate_mouse_move(other, Some(button), Default::default());
        cx.simulate_mouse_up(other, button, Default::default());
        cx.run_until_parked();
        assert_eq!(owner.read_with(cx, |ws, _| ws.primary.focused()), origin);
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(owner.read_with(cx, |ws, _| ws.primary.focused()), local);
    }

    #[gpui::test]
    fn tab_search_does_not_click_a_stale_row_while_pasting(app: &mut gpui::TestAppContext) {
        let (_dir, owner, ref mut cx) =
            crate::app::workspace::test_support::workspace(app, Default::default());
        let origin = open_tab_list(&owner, cx);
        cx.simulate_input("Local");
        cx.run_until_parked();
        let old = cx.debug_bounds("selected-tab-menu-row").unwrap().center();
        let copy = cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
        cx.simulate_keystrokes("ctrl-a ctrl-v down pageup");
        cx.run_until_parked();
        cx.simulate_click(old, Default::default());
        cx.run_until_parked();
        owner.read_with(cx, |ws, _| {
            assert_eq!(ws.primary.focused(), origin);
            assert!(ws.primary.ui.menu.open.is_some());
        });
        cx.update(|_, cx| copy.publish("Target".into(), cx));
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        owner.read_with(cx, |ws, _| {
            assert_eq!(ws.primary.focused(), origin);
            assert!(ws.primary.ui.menu.open.is_none());
        });
    }

    #[gpui::test]
    fn lock_shortcut_interrupts_a_pending_tab_search_paste(app: &mut gpui::TestAppContext) {
        let (_dir, owner, ref mut cx) =
            crate::app::workspace::test_support::workspace(app, Default::default());
        owner.update(cx, |ws, _| {
            ws.config.app_lock.password_hash = Some("configured".into())
        });
        open_tab_list(&owner, cx);
        let copy = cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
        cx.simulate_keystrokes("ctrl-v");
        owner.read_with(cx, |ws, cx| {
            let search = ws.primary.ui.menu.search.as_ref().unwrap();
            assert!(search.input.read(cx).is_pasting());
        });
        cx.simulate_keystrokes("ctrl-shift-l");
        cx.run_until_parked();
        owner.read_with(cx, |ws, _| assert!(ws.lock_screen.locked));
        cx.update(|_, cx| copy.publish("late".into(), cx));
        cx.run_until_parked();
        owner.read_with(cx, |ws, _| {
            assert!(ws.primary.ui.menu.open.is_none());
            assert!(ws.lock_screen.locked);
        });
    }

    #[gpui::test]
    fn tab_switch_from_overflow_dismisses_search_only_when_committed(
        app: &mut gpui::TestAppContext,
    ) {
        use gpui::{Modifiers, px, size};
        let (_dir, owner, ref mut cx) =
            crate::app::workspace::test_support::workspace(app, Default::default());
        let origin = open_tab_list(&owner, cx);
        cx.simulate_input("tar");
        cx.run_until_parked();
        let switch = |cx: &mut gpui::VisualTestContext, keys: &str| {
            cx.simulate_modifiers_change(Modifiers::control());
            cx.simulate_keystrokes(keys);
            cx.simulate_modifiers_change(Default::default());
            cx.run_until_parked();
        };
        switch(cx, "ctrl-tab escape");
        cx.simulate_resize(size(px(1460.), px(740.)));
        cx.run_until_parked();
        cx.update(|window, cx| {
            let ws = owner.read(cx);
            let menu = &ws.primary.ui.menu;
            assert_eq!(ws.primary.focused(), origin);
            assert!(menu.searching(window, cx));
            assert_eq!(menu.search.as_ref().unwrap().input.read(cx).value(), "tar");
        });
        switch(cx, "ctrl-tab");
        cx.update(|window, cx| {
            let ws = owner.read(cx);
            assert_ne!(ws.primary.focused(), origin);
            assert!(
                ws.primary.ui.menu.open.is_none(),
                "stale menu covers the new terminal"
            );
            assert!(ws.session_focus(window, cx).contains_focused(window, cx));
        });
    }

    #[gpui::test]
    fn overflow_search_finds_hidden_splits_and_cancels_without_switching(
        app: &mut gpui::TestAppContext,
    ) {
        use crate::app::layout::Axis;
        use gpui::{px, size};
        let (_dir, owner, ref mut cx) =
            crate::app::workspace::test_support::workspace(app, Default::default());
        cx.simulate_resize(size(px(1380.), px(760.)));
        cx.run_until_parked();
        let (hidden, origin) = owner.update_in(cx, |ws, window, cx| {
            window.activate_window();
            let mut add = |name: &str, split| {
                let profile = Profile::ssh(
                    name,
                    rustterm::config::SshConfig {
                        host: format!("{name}.example"),
                        ..Default::default()
                    },
                );
                ws.config.profiles.push(profile.clone());
                let slot = ws.reserve_pane(None, split);
                ws.add_session(profile, Err(anyhow::anyhow!("offline")), slot, window, cx);
                slot.id
            };
            let hidden = add("logs", None);
            let origin = add("build", Some((hidden, Axis::Horizontal)));
            assert!(ws.primary.selected().unwrap().layout.is_split());
            ws.session_names.set_alias(hidden, "日志");
            (hidden, origin)
        });
        cx.simulate_resize(size(px(420.), px(440.)));
        cx.run_until_parked();
        let trigger = cx.debug_bounds("all-workspace-tabs").unwrap();
        cx.simulate_click(trigger.center(), Default::default());
        cx.simulate_input("日志");
        cx.run_until_parked();
        owner.read_with(cx, |ws, _| {
            assert_eq!(ws.primary.ui.menu.match_indices().unwrap().len(), 1);
            assert_eq!(ws.primary.focused(), origin);
        });
        let hint = std::rc::Rc::new(std::cell::RefCell::new(String::new()));
        let observed = hint.clone();
        let _observer = cx.update(|_, cx| {
            cx.observe_new::<ui::Tooltip>(move |tip, _, _| observed.borrow_mut().clone_from(&tip.0))
        });
        let row = cx.debug_bounds("selected-tab-menu-row").unwrap();
        cx.simulate_mouse_move(row.center(), None, Default::default());
        cx.run_until_parked();
        cx.background_executor
            .advance_clock(std::time::Duration::from_secs(1));
        cx.run_until_parked();
        assert!(
            hint.borrow().contains("日志") && hint.borrow().contains("logs.example"),
            "{hint:?}"
        );
        assert!(!hint.borrow().contains("build.example"), "{hint:?}");
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        owner.read_with(cx, |ws, _| {
            let menu = &ws.primary.ui.menu;
            assert!(matches!(menu.open, Some(Menu::Tabs(_))));
            assert_eq!(menu.index, ws.primary.active);
            assert_eq!(ws.primary.focused(), origin);
        });
        let copy = cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
        cx.simulate_keystrokes("ctrl-v enter");
        cx.run_until_parked();
        owner.read_with(cx, |ws, _| {
            assert!(matches!(ws.primary.ui.menu.open, Some(Menu::Tabs(_))));
            assert_eq!(ws.primary.focused(), origin);
        });
        cx.update(|_, cx| copy.publish("logs.example".into(), cx));
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        owner.read_with(cx, |ws, _| {
            assert!(ws.primary.ui.menu.open.is_none());
            assert_eq!(ws.primary.focused(), hidden);
            assert!(ws.primary.selected().unwrap().layout.contains(origin));
        });
    }

    #[gpui::test]
    fn overflow_search_switches_by_name_and_address_without_activating_a_miss(
        app: &mut gpui::TestAppContext,
    ) {
        use gpui::{px, size};
        let (_dir, owner, ref mut cx) =
            crate::app::workspace::test_support::workspace(app, Default::default());
        cx.simulate_resize(size(px(500.), px(330.)));
        owner.update_in(cx, |ws, window, cx| {
            window.activate_window();
            for i in 0..8 {
                let profile = Profile::ssh(
                    if i == 3 { "Staging" } else { "Build" },
                    rustterm::config::SshConfig {
                        host: format!("build-{i}.example"),
                        ..Default::default()
                    },
                );
                ws.config.profiles.push(profile.clone());
                let slot = ws.reserve_pane(None, None);
                ws.add_session(profile, Err(anyhow::anyhow!("offline")), slot, window, cx);
                if i == 3 {
                    ws.session_names.set_alias(slot.id, "预发布");
                }
            }
        });
        cx.run_until_parked();
        for (text, index) in [
            ("BUILD-1.example", 2),
            ("发布", 4),
            ("build-3.example", 4),
            ("staging", 4),
            ("staging build-3.example", 4),
            ("build-3.example 发布", 4),
        ] {
            let trigger = cx.debug_bounds("all-workspace-tabs").unwrap();
            cx.simulate_click(trigger.center(), Default::default());
            cx.run_until_parked();
            let original = owner.read_with(cx, |ws, _| ws.primary.active);
            cx.simulate_keystrokes("shift-z");
            cx.run_until_parked();
            cx.simulate_keystrokes("down enter");
            owner.read_with(cx, |ws, _| {
                assert_eq!(ws.primary.active, original);
                assert!(matches!(ws.primary.ui.menu.open, Some(Menu::Tabs(_))));
            });
            cx.simulate_keystrokes("ctrl-a");
            cx.simulate_input("build-");
            cx.simulate_keystrokes("down");
            owner.read_with(cx, |ws, _| {
                assert_eq!(
                    ws.primary.ui.menu.index,
                    if original == 8 { 1 } else { original + 1 }
                );
            });
            cx.simulate_keystrokes("ctrl-a");
            cx.simulate_input(text);
            cx.run_until_parked();
            owner.read_with(cx, |ws, _| {
                let menu = &ws.primary.ui.menu;
                assert_eq!(menu.match_indices(), Some([index].as_slice()), "{text}");
                let scroll = &menu.scroll;
                assert!(ui::fully_visible(
                    scroll.bounds_for_item(index).unwrap() + scroll.offset(),
                    scroll.bounds(),
                ));
            });
            cx.simulate_keystrokes("shift-enter");
            assert!(owner.read_with(cx, |ws, _| matches!(
                ws.primary.ui.menu.open,
                Some(Menu::Tabs(_))
            )));
            crate::app::text_input::paste_oversized_text(cx);
            cx.simulate_keystrokes("enter");
            cx.run_until_parked();
            assert!(owner.read_with(cx, |ws, _| matches!(
                ws.primary.ui.menu.open,
                Some(Menu::Tabs(_))
            )));
            assert!(cx.debug_bounds("input-validation-error").is_some());
            cx.simulate_keystrokes("down");
            cx.simulate_keystrokes("enter");
            cx.run_until_parked();
            owner.read_with(cx, |ws, _| {
                assert_eq!(ws.primary.active, index);
                assert!(ws.primary.ui.menu.open.is_none());
            });
        }
    }
}

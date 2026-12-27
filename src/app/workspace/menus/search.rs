//! Search within a live list without changing the order of its rows.
use super::{ChildMenu, Menu, MenuAction, MenuItem, Workspace, ui};
use crate::app::route_labels::{ConnectionRank, matches_terms};
use crate::app::text_input::TextInput;
use crate::app::workspace::window_ui::MenuState;
use gpui::{App, Context, KeyDownEvent, Window};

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
}

impl MenuItem {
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
    fn search(&mut self, menu: Menu, items: &[MenuItem], query: &str, current: usize) -> usize {
        let labels = items.iter().map(MenuItem::search_label);
        // A single fragment follows the current row. Filenames always search literally.
        if matches!(menu, Menu::Transfers(_)) || query.split_whitespace().nth(1).is_none() {
            self.query.clear();
            self.matches = ui::speed_search::matching_names(labels, query);
        } else {
            let query = query.to_lowercase();
            self.matches.clear();
            self.matches
                .extend(labels.enumerate().filter_map(|(i, label)| {
                    matches_terms(&label.to_lowercase(), &query).then_some(i)
                }));
            // Rank only on edits. Repainting must respect the user's arrow-key choice.
            if self.query != query {
                self.query = query;
                return self
                    .matches
                    .iter()
                    .copied()
                    .min_by_key(|&i| {
                        (
                            ConnectionRank::name(&items[i].label, &self.query),
                            i < current,
                        )
                    })
                    .unwrap_or(current);
            }
        }
        ui::speed_search::nearest_match(&self.matches, Some(current)).unwrap_or(current)
    }
}

impl MenuSearch {
    pub(super) fn clear(&self, cx: &mut App) -> bool {
        if self.input.read(cx).value().is_empty() && !self.input.read(cx).edit_rejected() {
            return false;
        }
        self.input.update(cx, |input, cx| input.clear(cx));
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
        });
        Some(preview.search(menu, items, query, current))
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
            let input = ui::speed_search::input(cx);
            cx.observe(&input, |_, _, cx| cx.notify()).detach();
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
    use rustterm::config::Profile;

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

//! The open and recently closed tab lists share type-to-search and keep their row order.
use super::{ChildMenu, Menu, MenuAction, MenuItem, Workspace, ui};
use crate::app::text_input::TextInput;
use crate::app::workspace::window_ui::MenuState;
use gpui::{App, Context, KeyDownEvent, Window};

pub(in crate::app::workspace) struct TabSearch {
    pub(super) input: gpui::Entity<TextInput>,
    // None means no query. An empty result must never activate the previous row.
    matches: Option<Vec<usize>>,
}

impl TabSearch {
    pub(in crate::app::workspace) fn composing(&self, cx: &App) -> bool {
        self.input.read(cx).is_composing()
    }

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
        if input.is_composing() {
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

    pub(super) fn locate(&mut self, items: &[MenuItem], current: usize, cx: &App) -> usize {
        let query = self.input.read(cx).value();
        if query.is_empty() {
            self.matches = None;
            return current;
        }
        let labels = items.iter().map(|item| {
            let mut label = item.label.to_string();
            for detail in &item.details {
                label.push(' ');
                label.push_str(detail);
            }
            label
        });
        let matches = ui::speed_search::matching_names(labels, query);
        let next = ui::speed_search::nearest_match(&matches, Some(current));
        self.matches = Some(matches);
        next.unwrap_or(current)
    }
}

impl MenuState {
    pub(super) fn tracked_index(&self, items: &[MenuItem], cx: &App) -> Option<usize> {
        let action = self.tracked?;
        // Only clearing the query folds pane rows into their owning tab. While
        // searching, a vanished pane must never redirect Enter to a sibling.
        if let MenuAction::ActivateTab { tab, .. } = action
            && let Some(search) = &self.search
            && search.matches.is_some()
            && search.input.read(cx).value().is_empty()
        {
            return items.iter().position(
                |item| matches!(item.action, MenuAction::ActivateTab { tab: id, .. } if id == tab),
            );
        }
        items.iter().position(|item| item.action == action)
    }

    pub(super) fn searching(&self, window: &Window, cx: &App) -> bool {
        self.search
            .as_ref()
            .is_some_and(|search| ui::speed_search::active(&search.input, window, cx))
    }

    pub(super) fn focus_popup(&mut self, window: &mut Window, cx: &mut Context<Workspace>) {
        self.search = None;
        if matches!(
            self.open,
            Some(Menu::Tabs(_) | Menu::Child(ChildMenu::RecentlyClosed(_)))
        ) {
            let input = ui::speed_search::input(cx);
            cx.observe(&input, |_, _, cx| cx.notify()).detach();
            input.read(cx).focus_handle().focus(window, cx);
            self.search = Some(TabSearch {
                input,
                matches: None,
            });
        } else {
            self.focus.focus(window, cx);
        }
    }

    pub(super) fn match_indices(&self) -> Option<&[usize]> {
        self.search.as_ref()?.matches.as_deref()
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

    #[gpui::test]
    fn tab_switch_from_overflow_dismisses_search_only_when_committed(
        app: &mut gpui::TestAppContext,
    ) {
        use gpui::{Modifiers, px, size};
        let (_dir, owner, ref mut cx) =
            crate::app::workspace::test_support::workspace(app, Default::default());
        cx.simulate_resize(size(px(420.), px(440.)));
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
        cx.simulate_input("tar");
        cx.run_until_parked();
        let switch = |cx: &mut gpui::VisualTestContext, keys: &str| {
            cx.simulate_modifiers_change(Modifiers::control());
            cx.simulate_keystrokes(keys);
            cx.simulate_modifiers_change(Default::default());
            cx.run_until_parked();
        };
        switch(cx, "ctrl-tab escape");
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
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        owner.read_with(cx, |ws, _| {
            let menu = &ws.primary.ui.menu;
            assert!(matches!(menu.open, Some(Menu::Tabs(_))));
            assert_eq!(menu.index, ws.primary.active);
            assert_eq!(ws.primary.focused(), origin);
        });
        cx.simulate_input("logs.example");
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

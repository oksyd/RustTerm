use super::inventory::state_label;
use super::*;
use gpui::{Anchor, AnyElement, Div, IntoElement, KeyDownEvent, Point, div, prelude::*, px, rgb};
use std::collections::BTreeSet;

#[derive(Clone)]
enum Facet {
    State(Option<VmStatus>),
    Node(Option<String>),
}

impl Facet {
    fn label(&self) -> String {
        match self {
            Self::State(s) => s.map_or(tr(msg::PVE_ALL_STATES), state_label).into(),
            Self::Node(n) => n.clone().unwrap_or_else(|| tr(msg::PVE_ALL_NODES).into()),
        }
    }
}

impl PveView {
    pub(super) fn menu_trigger(
        &self,
        menu: Menu,
        button: impl IntoElement,
        cx: &mut Context<Self>,
    ) -> Div {
        let trigger = div().relative().min_w_0().child(button);
        if self.menu != Some(menu) {
            return trigger;
        }
        let content = match menu {
            Menu::Filters => self.filter_menu(cx),
            Menu::Power | Menu::Links => {
                let Some(content) = self.guest_menu(menu, cx) else {
                    return trigger;
                };
                content
            }
        };
        let above = menu != Menu::Filters && !self.wide_detail();
        let (corner, gap) = if above {
            (Anchor::BottomRight, -3.)
        } else {
            (Anchor::TopRight, 3.)
        };
        // Keep the anchor in the button's layout and paint the menu above the pane.
        let anchor = div()
            .absolute()
            .right_0()
            .size_0()
            .when(above, |d| d.top_0())
            .when(!above, |d| d.bottom_0())
            .child(
                gpui::anchored()
                    .anchor(corner)
                    .offset(Point::new(px(0.), px(gap)))
                    .snap_to_window_with_margin(px(6.))
                    .child(div().track_focus(&self.menu_focus).child(content)),
            );
        trigger.child(gpui::deferred(anchor))
    }

    pub(super) fn toggle_menu(&mut self, menu: Menu, window: &mut Window, cx: &mut Context<Self>) {
        if self.menu == Some(menu) {
            self.close_menu(window, cx);
            return;
        }
        self.menu_return = window.focused(cx);
        self.menu = Some(menu);
        self.menu_focus.focus(window, cx);
        cx.notify();
    }

    pub(super) fn close_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        self.menu_return
            .take()
            .unwrap_or_else(|| self.inventory_focus.clone())
            .focus(window, cx);
        cx.notify();
    }

    pub(super) fn menu_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event.keystroke.key.as_str() {
            "escape" => self.close_menu(window, cx),
            "down" | "up" | "tab" => {
                let backwards = event.keystroke.key == "up"
                    || (event.keystroke.key == "tab" && event.keystroke.modifiers.shift);
                if backwards {
                    window.focus_prev(cx);
                } else {
                    window.focus_next(cx);
                }
                if !self.menu_focus.contains_focused(window, cx) {
                    self.close_menu(window, cx);
                }
            }
            _ => return,
        }
        window.prevent_default();
        cx.stop_propagation();
    }

    fn facet_row(&self, id: usize, facet: Facet, cx: &Context<Self>) -> impl IntoElement {
        let active = match &facet {
            Facet::Node(node) => self.node == *node,
            Facet::State(state) => self.state == *state,
        };
        ui::popup::row(("pve-facet", id), true, active)
            .tab_index(0)
            .focus(|row| row.bg(rgb(ui::colors().selected)))
            .debug_selector(move || format!("pve-facet-{id}"))
            .tooltip(ui::hint(facet.label()))
            .child(div().flex_1().min_w_0().truncate().child(facet.label()))
            .when(active, |row| {
                row.child(ui::icon(ui::Icon::Check).size(px(13.)))
            })
            .on_click(cx.listener(move |this, _, window, cx| {
                match &facet {
                    Facet::Node(node) => this.node.clone_from(node),
                    Facet::State(state) => this.state = *state,
                }
                this.close_menu(window, cx);
                this.filter_changed(cx);
            }))
    }

    fn filter_menu(&self, cx: &Context<Self>) -> AnyElement {
        let title = |label| {
            div()
                .px_3()
                .py_1()
                .text_xs()
                .text_color(rgb(ui::colors().muted))
                .child(tr(label))
        };
        let nodes: BTreeSet<_> = self
            .vms
            .iter()
            .map(|vm| vm.node.as_str())
            .chain(self.node.as_deref())
            .collect();
        let states = [
            None,
            Some(VmStatus::Running),
            Some(VmStatus::Stopped),
            Some(VmStatus::Paused),
            Some(VmStatus::Unknown),
        ];
        let node_list = div()
            .id("pve-filter-nodes")
            .flex_1()
            .min_w_0()
            .max_h(px(202.))
            .overflow_y_scroll()
            .child(title(msg::PVE_NODE))
            .children(
                std::iter::once(None)
                    .chain(nodes.into_iter().map(|node| Some(node.to_owned())))
                    .enumerate()
                    .map(|(i, node)| self.facet_row(i + states.len(), Facet::Node(node), cx)),
            );
        ui::popup::surface(self.window_state.rendering(cx), "pve-filter-menu")
            .w(px(280.))
            .tab_group()
            .child(
                div()
                    .flex()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .border_r_1()
                            .border_color(rgb(ui::colors().border))
                            .child(title(msg::PVE_STATE))
                            .children(
                                states
                                    .into_iter()
                                    .enumerate()
                                    .map(|(i, state)| self.facet_row(i, Facet::State(state), cx)),
                            ),
                    )
                    .child(node_list),
            )
            .into_any_element()
    }

    pub(super) fn menu_backdrop(&self, cx: &Context<Self>) -> Div {
        div()
            .absolute()
            .inset_0()
            .occlude()
            .on_any_mouse_down(cx.listener(|this, _, window, cx| {
                this.close_menu(window, cx);
                window.prevent_default();
                cx.stop_propagation();
            }))
    }
}

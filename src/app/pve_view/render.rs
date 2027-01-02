use super::*;
use crate::app::ui::{ButtonStyle, Icon};
use gpui::{Div, FontWeight, IntoElement, Render, div, prelude::*, px, rgb};

#[derive(Clone, Copy, PartialEq, Eq)]
enum EmptyInventory {
    Connecting,
    Disconnected,
    Loading,
    Failed,
    Empty,
    NoMatches,
}

impl PveView {
    fn empty_screen(&self) -> Option<EmptyInventory> {
        if !self.visible_rows.is_empty() {
            return None;
        }
        Some(if self.has_snapshot() {
            if self.vms.is_empty() {
                EmptyInventory::Empty
            } else {
                EmptyInventory::NoMatches
            }
        } else if self.client.is_none() {
            if self.loading.is_some() {
                EmptyInventory::Connecting
            } else {
                EmptyInventory::Disconnected
            }
        } else if self.error.is_some() {
            EmptyInventory::Failed
        } else {
            EmptyInventory::Loading
        })
    }

    fn connection_header(&self, cx: &mut Context<Self>) -> Div {
        crate::app::pane::header(self.index, self.show_close)
            .child(ui::connection_address(
                "pve-address",
                Icon::Pve,
                "Proxmox VE",
                self.config.endpoint.clone(),
                self.title.clone(),
            ))
            .when_some(
                self.client.as_ref().filter(|_| !self.compact()),
                |header, client| {
                    header.child(
                        div()
                            .text_xs()
                            .text_color(rgb(ui::colors().muted))
                            .child(format!("Proxmox VE {}", client.server_version())),
                    )
                },
            )
            .when(self.has_snapshot(), |header| {
                header.child(
                    ui::icon_button_with_reason(
                        "pve-refresh",
                        Icon::Refresh,
                        msg::COMMON_REFRESH,
                        self.loading
                            .is_some()
                            .then_some(msg::PVE_LOADING)
                            .or(self.power.is_some().then_some(msg::PVE_POWER_BUSY)),
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
                )
            })
            .when(self.is_running(), |header| {
                header.child(
                    ui::icon_button("pve-disconnect", Icon::Disconnect, msg::COMMON_DISCONNECT)
                        .debug_selector(|| "pve-session-control".into())
                        .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
                )
            })
            .when(self.show_close, |header| {
                header.child(
                    ui::icon_button("pve-close", Icon::Close, msg::TERMINAL_CLOSE_PANE).on_click(
                        cx.listener(|this, _, _, cx| cx.emit(PaneEvent::Close(this.index))),
                    ),
                )
            })
    }

    fn inventory_toolbar(&self, cx: &mut Context<Self>) -> Div {
        let total = self.vms.len();
        let count = if self.visible_rows.len() == total {
            total.to_string()
        } else {
            format!("{} / {total}", self.visible_rows.len())
        };
        let heading = div()
            .flex()
            .items_center()
            .gap_2()
            .flex_none()
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_size(px(ui::metrics::HEADING))
                    .child(tr(msg::PVE_INVENTORY)),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(ui::colors().muted))
                    .child(count),
            );
        let toolbar = div()
            .flex()
            .min_w_0()
            .flex_none()
            .px_3()
            .py_2()
            .gap_2()
            .border_b_1()
            .border_color(rgb(ui::colors().border));
        if total == 0 {
            return toolbar.child(heading);
        }
        let controls = div()
            .flex()
            .items_center()
            .flex_1()
            .min_w_0()
            .gap_2()
            .child(
                div()
                    .id("pve-search")
                    .debug_selector(|| "pve-filter".into())
                    .flex_1()
                    .min_w_0()
                    .child(self.search.clone()),
            )
            .child(
                self.menu_trigger(
                    Menu::Filters,
                    ui::text_button("pve-filters", msg::PVE_FILTERS, ButtonStyle::Neutral)
                        .flex_none()
                        .debug_selector(|| "pve-filters".into())
                        .child(ui::icon(Icon::ChevronDown).size(px(12.)))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.toggle_menu(Menu::Filters, window, cx)
                        })),
                    cx,
                ),
            );
        let active = self.node.is_some() || self.state.is_some();
        toolbar
            .when(self.compact(), |bar| bar.flex_col())
            .when(!self.compact(), |bar| bar.items_center())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .min_w_0()
                    .child(heading)
                    .when(self.compact() && active, |d| d.child(self.filter_tags(cx))),
            )
            .child(controls)
            .when(!self.compact() && active, |bar| {
                bar.child(self.filter_tags(cx))
            })
    }

    fn filter_tags(&self, cx: &Context<Self>) -> Div {
        let tag = |id: &'static str, text: String| {
            div()
                .id(id)
                .debug_selector(move || id.into())
                .min_w_0()
                .max_w(px(136.))
                .h(px(23.))
                .px_1()
                .rounded(px(4.))
                .flex()
                .items_center()
                .gap_1()
                .cursor_pointer()
                .bg(rgb(ui::colors().selected))
                .text_color(rgb(ui::colors().accent))
                .hover(|s| s.text_color(rgb(ui::colors().text)))
                .text_xs()
                .tooltip(ui::hint(text.clone()))
                .child(div().min_w_0().truncate().child(text))
                .child(ui::icon(Icon::Close).size(px(12.)).flex_none())
        };
        div()
            .flex()
            .items_center()
            .min_w_0()
            .gap_1()
            .when_some(self.node.as_ref(), |d, node| {
                d.child(tag("pve-remove-node", node.clone()).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.node = None;
                        this.filter_changed(cx);
                    },
                )))
            })
            .when_some(self.state, |d, state| {
                d.child(
                    tag("pve-remove-state", inventory::state_label(state).into()).on_click(
                        cx.listener(|this, _, _, cx| {
                            this.state = None;
                            this.filter_changed(cx);
                        }),
                    ),
                )
            })
    }

    fn search_key_down(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.input_composing(cx) || event.keystroke.modifiers.modified() {
            return;
        }
        match event.keystroke.key.as_str() {
            "escape" if !self.search.read(cx).value().is_empty() => {
                self.search.update(cx, |input, cx| input.clear(cx));
                self.filter_changed(cx);
            }
            "escape" | "down" if !self.visible_rows.is_empty() => {
                self.inventory_focus.focus(window, cx)
            }
            _ => return,
        }
        cx.stop_propagation();
        window.prevent_default();
    }

    fn clear_filters(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.node = None;
        self.state = None;
        self.search.update(cx, |input, cx| input.clear(cx));
        self.filter_changed(cx);
        self.search.read(cx).focus_handle().focus(window, cx);
    }

    fn empty_inventory(&self, screen: EmptyInventory, cx: &mut Context<Self>) -> Div {
        let (glyph, label) = match screen {
            EmptyInventory::Connecting => (Icon::Pve, msg::COMMON_CONNECTING_PROGRESS),
            EmptyInventory::Disconnected => (Icon::Disconnect, msg::COMMON_DISCONNECTED),
            EmptyInventory::Loading => (Icon::Pve, msg::PVE_LOADING),
            EmptyInventory::Failed => (Icon::Warning, msg::PVE_INVENTORY_UNAVAILABLE),
            EmptyInventory::NoMatches => (Icon::Search, msg::PVE_EMPTY),
            EmptyInventory::Empty => (Icon::Desktop, msg::PVE_NO_VMS),
        };
        ui::empty_state(glyph, tr(label))
            .flex_1()
            .min_h_0()
            .when(screen == EmptyInventory::Disconnected, |body| {
                body.child(
                    ui::text_button("pve-reconnect", msg::COMMON_RECONNECT, ButtonStyle::Neutral)
                        .debug_selector(|| "pve-session-control".into())
                        .on_click(cx.listener(|this, _, _, cx| this.disconnect_or_reconnect(cx))),
                )
            })
            .when(screen == EmptyInventory::Failed, |body| {
                body.child(
                    ui::text_button_with_reason(
                        "pve-retry",
                        msg::COMMON_RETRY,
                        ButtonStyle::Neutral,
                        self.loading.is_some().then_some(msg::PVE_LOADING),
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
                )
            })
            .when(screen == EmptyInventory::NoMatches, |body| {
                body.child(
                    ui::text_button(
                        "pve-clear-filters",
                        msg::PVE_CLEAR_FILTERS,
                        ButtonStyle::Neutral,
                    )
                    .debug_selector(|| "pve-clear-filters".into())
                    .on_click(cx.listener(|this, _, window, cx| this.clear_filters(window, cx))),
                )
            })
    }

    fn inventory_workspace(&self, cx: &mut Context<Self>) -> Div {
        let inventory = div()
            .debug_selector(|| "pve-inventory-content".into())
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .when(self.has_snapshot(), |list| {
                list.child(self.inventory_toolbar(cx))
            });
        let inventory = match self.empty_screen() {
            Some(screen) => inventory.child(self.empty_inventory(screen, cx)),
            None => inventory.child(self.inventory_list(cx)),
        };
        div()
            .flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .when(!self.wide_detail(), |pane| pane.flex_col())
            .child(inventory)
            .when_some(self.guest_actions(cx), |pane, actions| {
                let detail = div()
                    .id("pve-guest-detail")
                    .debug_selector(|| "pve-detail".into())
                    .min_w_0()
                    .min_h_0()
                    .border_color(rgb(ui::colors().border))
                    .bg(rgb(ui::colors().surface))
                    .when(self.wide_detail(), |d| {
                        d.w(px(288.)).flex_none().border_l_1()
                    })
                    .when(!self.wide_detail(), |d| {
                        d.max_h(gpui::relative(0.45)).border_t_1()
                    })
                    .overflow_y_scroll()
                    .child(actions);
                pane.child(detail)
            })
    }
}

#[cfg(all(test, target_os = "linux"))]
#[gpui::test]
fn resizing_keeps_the_guest_and_filter_menus_operable(app: &mut gpui::TestAppContext) {
    let (view, ref mut cx) = inventory_test_view(app);
    cx.update(|window, cx| {
        window.activate_window();
        view.update(cx, |view, cx| {
            let guests =
                [(101, VmStatus::Running), (102, VmStatus::Stopped)].map(|(id, status)| Vm {
                    id,
                    name: format!("guest-{id}"),
                    node: "cluster-a".into(),
                    status,
                    cpus: 2,
                    max_memory: 1024,
                });
            view.update_inventory(Ok(guests.to_vec()), cx);
        });
    });
    for width in [1140., 360.] {
        cx.simulate_resize(gpui::size(px(width), px(480.)));
        cx.update(|_, cx| view.update(cx, |view, cx| view.set_layout_width(width, cx)));
        cx.run_until_parked();
        let list = cx.debug_bounds("pve-inventory-content").unwrap();
        let details = cx.debug_bounds("pve-detail").unwrap();
        assert!(list.size.height > px(80.) && details.size.height > px(20.));
        assert!(details.right() <= px(width) && details.bottom() <= px(480.));
        if width == 1140. {
            assert!(list.right() <= details.left());
        } else {
            assert!(list.bottom() <= details.top());
        }
    }
    let filters = cx.debug_bounds("pve-filters").unwrap();
    cx.simulate_click(filters.center(), Default::default());
    cx.run_until_parked();
    let stopped = cx.debug_bounds("pve-facet-2").expect("stopped filter");
    assert!(stopped.top() >= filters.bottom() && stopped.right() <= px(360.));
    let previous_button = filters;
    cx.simulate_resize(gpui::size(px(480.), px(480.)));
    cx.run_until_parked();
    let filters = cx.debug_bounds("pve-filters").unwrap();
    let moved = cx.debug_bounds("pve-facet-2").unwrap();
    let delta = filters.right() - previous_button.right();
    assert_eq!(delta, px(120.), "button moved on resize");
    assert_eq!(
        moved.left() - stopped.left(),
        delta,
        "menu follows button {filters:?}"
    );
    cx.simulate_click(moved.center(), Default::default());
    cx.run_until_parked();
    cx.update(|_, cx| {
        assert_eq!(view.read(cx).selected, Some(102));
        assert_eq!(view.read(cx).visible_rows.len(), 1);
    });
    cx.simulate_click(filters.center(), Default::default());
    cx.run_until_parked();
    cx.simulate_keystrokes("down enter");
    cx.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse("enter").unwrap(),
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        assert!(view.read(cx).menu.is_none());
        assert_eq!(view.read(cx).state, None, "keyboard selects All statuses");
        assert_eq!(view.read(cx).selected, Some(102));
    });
}

impl Render for PveView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut panel = div()
            .id(("pve-inventory-pane", self.index))
            .track_focus(&self.focus)
            .size_full()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(rgb(ui::colors().bg))
            .text_color(rgb(ui::colors().text))
            .text_size(px(ui::metrics::BODY))
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                if this.menu.is_some() {
                    this.menu_key_down(event, window, cx);
                } else if this.search.read(cx).focus_handle().is_focused(window) {
                    this.search_key_down(event, window, cx);
                } else if this.inventory_focus.is_focused(window) || this.focus.is_focused(window) {
                    this.inventory_key_down(event, window, cx);
                }
            }))
            .child(self.connection_header(cx));
        if let Some(error) = &self.error
            && !self.failure_card_visible
        {
            panel = panel.child(
                ui::feedback(ui::copyable_error(error.render()), true)
                    .debug_selector(|| "service-error".into()),
            );
        }
        if let Some(issue) = &self.operation_error {
            let message = issue.render();
            panel = panel.child(
                ui::feedback(
                    div()
                        .min_w_0()
                        .flex()
                        .items_start()
                        .gap_1()
                        .child(ui::copyable_error(message).flex_1())
                        .child(
                            ui::icon_button(
                                "pve-dismiss-power-notice",
                                Icon::Close,
                                msg::COMMON_CLOSE,
                            )
                            .debug_selector(|| "pve-dismiss-power-notice".into())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.operation_error = None;
                                cx.notify();
                            })),
                        ),
                    true,
                )
                .id("pve-power-notice"),
            );
        }
        if let Some(message) = self.power_feedback() {
            panel = panel.child(ui::feedback(message, false));
        }
        panel
            .child(self.inventory_workspace(cx))
            .when(self.menu.is_some(), |panel| {
                panel.child(self.menu_backdrop(cx))
            })
    }
}

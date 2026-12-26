use super::*;
use crate::app::ui::{self, ButtonStyle, Icon};
use gpui::{AnyElement, Div, FontWeight, IntoElement, SharedString, div, prelude::*, px, rgb};

fn detail_row(label: &'static str, value: impl Into<SharedString>) -> Div {
    let value = value.into();
    div()
        .flex()
        .items_center()
        .gap_3()
        .justify_between()
        .child(
            div()
                .flex_shrink_0()
                .text_color(rgb(ui::colors().muted))
                .child(label),
        )
        .child(
            div()
                .id(label)
                .min_w_0()
                .truncate()
                .tooltip(ui::hint(value.clone()))
                .child(value),
        )
}

fn muted(text: &'static str) -> Div {
    div()
        .text_xs()
        .text_color(rgb(ui::colors().muted))
        .child(text)
}

impl PveView {
    pub(super) fn guest_actions(&self, cx: &mut Context<Self>) -> Option<Div> {
        let vm = self.selected_vm()?;
        let wide = self.wide_detail();
        let identity = div()
            .when(!wide && !self.compact(), |d| d.flex_1())
            .min_w_0()
            .flex()
            .flex_col()
            .gap_1()
            .child(inventory::guest_label(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .when(wide, |title| title.text_size(px(ui::metrics::HEADING))),
                vm.id,
                "pve-detail-name",
                vm.display_name(),
            ))
            .child(if wide {
                inventory::state_indicator(vm.status)
            } else {
                div()
                    .text_xs()
                    .text_color(rgb(ui::colors().muted))
                    .line_clamp(1)
                    .text_ellipsis()
                    .child(format!("#{} · {}", vm.id, vm.node))
            });
        let controls = self.guest_controls(vm, cx);
        let mut panel = div()
            .min_w_0()
            .flex()
            .gap_2()
            .text_size(px(ui::metrics::BODY));
        if wide {
            let mut facts = div()
                .flex()
                .flex_col()
                .gap_2()
                .py_3()
                .border_b_1()
                .border_color(rgb(ui::colors().border))
                .child(detail_row("VM ID", vm.id.to_string()))
                .child(detail_row(tr(msg::PVE_NODE), vm.node.clone()));
            if vm.cpus > 0 {
                facts = facts.child(detail_row("vCPU", vm.cpus.to_string()));
            }
            if vm.max_memory > 0 {
                facts = facts.child(detail_row(
                    tr(msg::PVE_MEMORY),
                    crate::app::file_transfer::format_bytes(vm.max_memory),
                ));
            }
            panel = panel
                .flex_col()
                .p_3()
                .child(identity)
                .child(facts)
                .child(controls);
        } else {
            panel = panel.flex_col().px_3().py_2().child(
                div()
                    .min_w_0()
                    .flex()
                    .gap_2()
                    .when(self.compact(), |row| row.flex_col())
                    .when(!self.compact(), |row| row.items_center().justify_between())
                    .child(identity)
                    .child(controls),
            );
        }
        if let Some(error) = &self.rights_error {
            panel = panel.child(ui::feedback(ui::copyable_error(error.render()), true));
        } else if self.permissions_pending() {
            panel = panel.child(muted(tr(msg::PVE_CHECKING_PERMISSIONS)));
        } else if self.inventory_current() && self.rights == Some(VmPermissions::default()) {
            panel = panel.child(muted(tr(msg::COMMON_READ_ONLY)));
        }
        Some(panel)
    }

    fn guest_controls(&self, vm: &Vm, cx: &mut Context<Self>) -> Div {
        let id = vm.id;
        let mut controls = div().min_w_0().flex().flex_wrap().items_center().gap_1();
        if self.can_console(vm) {
            controls = controls.child(
                ui::text_button("pve-open-console", msg::PVE_CONSOLE, ButtonStyle::Primary)
                    .debug_selector(|| "pve-open-console".into())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this
                            .selected_vm()
                            .is_some_and(|vm| vm.id == id && this.can_console(vm))
                        {
                            cx.emit(PaneEvent::PveConsole {
                                index: this.index,
                                vm_id: id,
                            });
                        }
                    })),
            );
        }
        if self.can_power(vm, PowerAction::Start) {
            controls = controls.child(
                ui::text_button("pve-start", msg::PVE_START, ButtonStyle::Primary)
                    .debug_selector(|| "pve-power".into())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.request_power(id, PowerAction::Start, window, cx);
                    })),
            );
        }
        if self.power_menu_entries(vm).next().is_some() {
            let button =
                ui::text_button("pve-power-menu", msg::PVE_GUEST_POWER, ButtonStyle::Neutral)
                    .debug_selector(|| "pve-power".into())
                    .gap_1()
                    .child(ui::icon(Icon::ChevronDown).size(px(12.)))
                    .on_click(
                        cx.listener(|this, _, window, cx| {
                            this.toggle_menu(Menu::Power, window, cx)
                        }),
                    );
            controls = controls.child(self.menu_trigger(Menu::Power, button, cx));
        }
        let link = self.guest_connection(vm.id, cx);
        if self.wide_detail() {
            div()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_3()
                .child(controls)
                .when_some(link, |body, link| {
                    body.child(
                        div()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .items_start()
                            .gap_1()
                            .child(muted(tr(msg::PVE_GUEST_LINK)))
                            .child(link),
                    )
                })
        } else {
            controls.when_some(link, |controls, link| controls.child(link))
        }
    }

    fn power_menu_entries(
        &self,
        vm: &Vm,
    ) -> impl Iterator<Item = (PowerAction, &'static str, &'static str)> {
        [
            (PowerAction::Shutdown, msg::PVE_SHUTDOWN, "pve-shutdown"),
            (PowerAction::Stop, msg::PVE_STOP, "pve-force-stop"),
        ]
        .into_iter()
        .filter(move |(action, _, _)| self.can_power(vm, *action))
    }

    pub(super) fn reconcile_power_menu(&mut self) {
        if self.menu == Some(Menu::Power)
            && !self
                .selected_vm()
                .is_some_and(|vm| self.power_menu_entries(vm).next().is_some())
        {
            self.menu = None;
            self.menu_return = None;
        }
    }

    pub(super) fn link_label(&self, id: u32) -> Option<&str> {
        let target = self.config.vm_connection(id)?;
        self.links
            .iter()
            .find(|(uid, _)| *uid == target)
            .map(|(_, name)| name.as_str())
    }

    fn guest_connection(&self, id: u32, cx: &mut Context<Self>) -> Option<Div> {
        if !self.links_editable {
            return None;
        }
        let unavailable = (!self.is_selected(id)).then_some(msg::PVE_REFRESH_REQUIRED);
        let mut row = div().min_w_0().max_w_full().flex().gap_1().items_center();
        if let Some(label) = self.link_label(id) {
            let openable = self.can_open_link(id);
            let hint = unavailable.unwrap_or(if openable {
                msg::PVE_OPEN_LINKED
            } else {
                msg::PVE_START_REQUIRED
            });
            let tooltip = format!("{label}\n{}", tr(hint));
            let open = ui::text_button_control(
                "pve-open-linked",
                label.to_owned(),
                ButtonStyle::Neutral,
                openable,
            )
            .min_w_0()
            .max_w(px(164.))
            .truncate()
            .debug_selector(|| "pve-open-linked".into())
            .tooltip(ui::hint(tooltip))
            .on_click(cx.listener(move |this, _, _, cx| {
                if this.can_open_link(id) {
                    cx.emit(PaneEvent::PveOpenLinked {
                        index: this.index,
                        vm_id: id,
                    });
                }
            }));
            let change = ui::icon_button_with_reason(
                "pve-change-link",
                Icon::ChevronDown,
                msg::PVE_CHANGE_LINK,
                unavailable,
            )
            .debug_selector(|| "pve-change-link".into())
            .on_click(cx.listener(|this, _, window, cx| this.toggle_menu(Menu::Links, window, cx)));
            row = row
                .child(open)
                .child(self.menu_trigger(Menu::Links, change, cx));
        } else {
            let link = ui::text_button_with_reason(
                "pve-choose-link",
                msg::PVE_LINK,
                ButtonStyle::Neutral,
                unavailable.or(self.links.is_empty().then_some(msg::PVE_NO_LINKS)),
            )
            .debug_selector(|| "pve-choose-link".into())
            .on_click(cx.listener(|this, _, window, cx| this.toggle_menu(Menu::Links, window, cx)));
            row = row.child(self.menu_trigger(Menu::Links, link, cx));
        }
        Some(row)
    }

    pub(super) fn guest_menu(&self, menu: Menu, cx: &mut Context<Self>) -> Option<AnyElement> {
        let vm = self.selected_vm().filter(|vm| self.is_selected(vm.id))?;
        let id = vm.id;
        let mut list = ui::popup::surface(self.window_state.rendering(cx), "pve-guest-menu")
            .w(px(218.))
            .max_h(px(232.))
            .overflow_y_scroll()
            .tab_group();
        match menu {
            Menu::Power => {
                for (action, key, selector) in self.power_menu_entries(vm) {
                    list = list.child(
                        ui::popup::row(selector, true, false)
                            .tab_index(0)
                            .focus(|s| s.bg(rgb(ui::colors().selected)))
                            .debug_selector(move || selector.into())
                            .when(action == PowerAction::Stop, |row| {
                                row.text_color(rgb(ui::colors().danger))
                            })
                            .child(tr(key))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.close_menu(window, cx);
                                this.request_power(id, action, window, cx)
                            })),
                    );
                }
            }
            Menu::Links if self.links_editable => {
                let current = self.config.vm_connection(id);
                for (target, name) in &self.links {
                    let target = *target;
                    let selected = current == Some(target);
                    list = list.child(
                        ui::popup::row(
                            SharedString::from(format!("pve-linked-profile-{target}")),
                            true,
                            selected,
                        )
                        .tab_index(0)
                        .focus(|s| s.bg(rgb(ui::colors().selected)))
                        .tooltip(ui::hint(name.clone()))
                        .child(div().flex_1().min_w_0().truncate().child(name.clone()))
                        .when(selected, |row| {
                            row.child(ui::icon(Icon::Check).size(px(14.)))
                        })
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.close_menu(window, cx);
                                cx.emit(PaneEvent::PveLink {
                                    index: this.index,
                                    vm_id: id,
                                    profile: Some(target),
                                });
                            },
                        )),
                    );
                }
                if current.is_some() {
                    list = list.child(
                        ui::popup::row("pve-unlink", true, false)
                            .tab_index(0)
                            .focus(|s| s.bg(rgb(ui::colors().selected)))
                            .debug_selector(|| "pve-unlink".into())
                            .border_t_1()
                            .border_color(rgb(ui::colors().border))
                            .child(tr(msg::PVE_UNLINK))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.close_menu(window, cx);
                                cx.emit(PaneEvent::PveLink {
                                    index: this.index,
                                    vm_id: id,
                                    profile: None,
                                });
                            })),
                    );
                }
                if current.is_none() && self.links.is_empty() {
                    list = list.child(div().p_2().child(muted(tr(msg::PVE_NO_LINKS))));
                }
            }
            _ => return None,
        }
        Some(list.into_any_element())
    }
}
#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use gpui::{Entity, TestAppContext, VisualTestContext, size};

    fn running_guest(app: &mut TestAppContext) -> (Entity<PveView>, VisualTestContext) {
        let (view, mut cx) = inventory_test_view(app);
        let ssh = Uuid::new_v4();
        view.update(&mut cx.cx, |view, cx| {
            let mut config = PveConfig::default();
            config.set_vm_connection(101, Some(ssh));
            view.sync_links(Some(&config), &[(ssh, "SSH · build".into())], cx);
            view.update_inventory(
                Ok(vec![Vm {
                    id: 101,
                    name: "build".into(),
                    node: "lab".into(),
                    status: VmStatus::Running,
                    cpus: 4,
                    max_memory: 8 << 30,
                }]),
                cx,
            );
        });
        cx.simulate_resize(size(px(430.), px(380.)));
        cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |view, cx| view.set_layout_width(430., cx));
        });
        cx.run_until_parked();
        (view, cx)
    }

    #[gpui::test]
    fn stale_inventory_explains_why_a_new_link_cannot_be_chosen(app: &mut TestAppContext) {
        let (view, ref mut cx) = running_guest(app);
        view.update(&mut cx.cx, |view, cx| {
            view.sync_links(
                Some(&PveConfig::default()),
                &[(Uuid::new_v4(), "SSH · build".into())],
                cx,
            );
            view.update_inventory(Err(PveError::Timeout), cx);
            cx.notify();
        });
        cx.run_until_parked();
        let link = cx.debug_bounds("pve-choose-link").unwrap().center();
        cx.simulate_mouse_move(link, None, Default::default());
        cx.run_until_parked();
        cx.background_executor
            .advance_clock(std::time::Duration::from_secs(1));
        cx.run_until_parked();
        assert!(cx.debug_bounds("ui-tooltip").is_some());
        cx.simulate_click(link, Default::default());
        assert!(view.read_with(cx, |view, _| view.menu.is_none()));
    }

    #[gpui::test]
    fn a_saved_guest_link_can_be_changed_without_opening_a_power_menu(app: &mut TestAppContext) {
        let (view, ref mut cx) = running_guest(app);
        let change = cx
            .debug_bounds("pve-change-link")
            .expect("change linked connection next to the open action");
        cx.simulate_click(change.center(), Default::default());
        cx.run_until_parked();
        let mut events = cx.cx.events(&view);
        let unlink = cx
            .debug_bounds("pve-unlink")
            .expect("unlink in the connection picker");
        cx.simulate_click(unlink.center(), Default::default());
        cx.run_until_parked();
        assert!(
            std::iter::from_fn(|| events.try_recv().ok()).any(|event| matches!(
                event,
                PaneEvent::PveLink {
                    vm_id: 101,
                    profile: None,
                    ..
                }
            ))
        );
        let open = cx.debug_bounds("pve-open-linked").expect("linked session");
        cx.simulate_click(open.center(), Default::default());
        assert!(
            std::iter::from_fn(|| events.try_recv().ok())
                .any(|event| matches!(event, PaneEvent::PveOpenLinked { vm_id: 101, .. }))
        );
    }

    #[gpui::test]
    fn force_stop_requires_power_permission_and_confirms_the_selected_guest(
        app: &mut TestAppContext,
    ) {
        let (view, ref mut cx) = running_guest(app);
        view.update(&mut cx.cx, |view, cx| {
            view.rights = Some(VmPermissions {
                console: true,
                power: false,
            });
            cx.notify();
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("pve-open-console").is_some());
        assert!(cx.debug_bounds("pve-power").is_none());

        view.update(&mut cx.cx, |view, cx| {
            view.rights = Some(VmPermissions {
                console: true,
                power: true,
            });
            cx.notify();
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("pve-force-stop").is_none());
        let power = cx.debug_bounds("pve-power").expect("power menu");
        cx.simulate_click(power.center(), Default::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds("pve-shutdown").is_some());
        let stop = cx.debug_bounds("pve-force-stop").expect("force stop");
        cx.simulate_click(stop.center(), Default::default());
        cx.run_until_parked();
        let (title, warning) = cx.cx.pending_prompt().expect("confirmation");
        assert!(
            title.contains("build") && title.contains("101"),
            "{title:?}"
        );
        assert_eq!(warning, tr(msg::PVE_STOP_WARNING));
        cx.cx.simulate_prompt_answer(tr(msg::COMMON_CANCEL));
        cx.run_until_parked();
        assert!(!cx.cx.has_pending_prompt());

        cx.simulate_click(power.center(), Default::default());
        cx.run_until_parked();
        cx.update(|_, cx| {
            view.update(cx, |view, cx| {
                assert!(view.menu == Some(Menu::Power));
                let mut updated = view.selected_vm().unwrap().clone();
                updated.status = VmStatus::Stopped;
                view.update_inventory(Ok(vec![updated]), cx);
            });
        });
        cx.run_until_parked();
        cx.update(|_, cx| assert!(view.read(cx).menu.is_none()));
    }
}

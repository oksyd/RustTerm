use super::*;
use gpui::{
    AnyElement, Div, FontWeight, KeyDownEvent, ScrollStrategy, SharedString, div, prelude::*, px,
    rgb, rgba, uniform_list,
};

pub(super) fn state_label(status: VmStatus) -> &'static str {
    tr(match status {
        VmStatus::Running => msg::PVE_RUNNING,
        VmStatus::Stopped => msg::PVE_STOPPED,
        VmStatus::Paused => msg::PVE_PAUSED,
        VmStatus::Unknown => msg::PVE_UNKNOWN,
    })
}

pub(super) fn state_color(status: VmStatus) -> u32 {
    match status {
        VmStatus::Running => ui::colors().success,
        VmStatus::Paused => ui::colors().warning,
        VmStatus::Stopped | VmStatus::Unknown => ui::colors().muted,
    }
}

pub(super) fn state_indicator(status: VmStatus) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(6.))
        .whitespace_nowrap()
        .text_size(px(ui::metrics::BODY))
        .child(
            div()
                .size(px(6.))
                .flex_none()
                .rounded_full()
                .bg(rgb(state_color(status))),
        )
        .child(state_label(status))
}

pub(super) fn guest_label(
    cell: Div,
    id: u32,
    region: &'static str,
    value: String,
) -> gpui::Stateful<Div> {
    let value = SharedString::from(value);
    let text = gpui::StyledText::new(value.clone());
    #[cfg(all(test, target_os = "linux"))]
    let cell = tests::observe_name(cell, (id, region), &text);
    // Flexible columns can be measured at zero width before their final layout.
    // A single clamped line lets GPUI reshape the ellipsis at the allocated width.
    cell.min_w_0()
        .line_clamp(1)
        .text_ellipsis()
        .id((region, id as usize))
        .debug_selector(move || format!("{region}-{id}"))
        .tooltip(move |_, cx| cx.new(|_| ui::Tooltip(value.to_string())).into())
        .child(text)
}

const ID_WIDTH: f32 = 76.;
const NODE_WIDTH: f32 = 112.;
const STATUS_WIDTH: f32 = 90.;

fn column(width: f32) -> Div {
    div().w(px(width)).flex_none().truncate()
}

fn columns() -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(ui::metrics::GAP))
        .px(px(ui::metrics::INSET))
}

fn headings() -> Div {
    let c = ui::colors();
    columns()
        .h(px(27.))
        .flex_none()
        .border_l_2()
        .border_color(rgba(0))
        .bg(rgb(c.surface))
        .text_size(px(ui::metrics::CAPTION))
        .text_color(rgb(c.muted))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .line_clamp(1)
                .text_ellipsis()
                .child(tr(msg::PVE_VM_NAME)),
        )
        .child(column(ID_WIDTH).child("VM ID"))
        .child(column(NODE_WIDTH).child(tr(msg::PVE_NODE)))
        .child(column(STATUS_WIDTH).child(tr(msg::PVE_STATE)))
}

impl PveView {
    pub(super) fn inventory_list(&self, compact: bool, cx: &mut Context<Self>) -> AnyElement {
        let list = uniform_list(
            "pve-inventory",
            self.visible_rows.len(),
            cx.processor(move |this, range: std::ops::Range<usize>, window, cx| {
                let focused = this.inventory_focus.is_focused(window);
                range
                    .filter_map(|row| {
                        let vm = this.vms.get(*this.visible_rows.get(row)?)?;
                        Some(this.inventory_row(vm, compact, focused, cx))
                    })
                    .collect()
            }),
        )
        .map(ui::preserve_scroll_axes)
        .track_scroll(self.scroll.clone())
        .size_full();
        div()
            .id("pve-list-focus")
            .track_focus(&self.inventory_focus)
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .when(!compact, |table| {
                table.child(headings().mr(px(ui::SCROLLBAR_WIDTH)))
            })
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .pr(px(ui::SCROLLBAR_WIDTH))
                    .child(list)
                    .child(ui::scrollbars(
                        "pve-inventory-scroll",
                        None,
                        Some(self.scroll.0.borrow().base_handle.clone()),
                    )),
            )
            .into_any_element()
    }

    fn inventory_row(
        &self,
        vm: &Vm,
        compact: bool,
        focused: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let c = ui::colors();
        let id = vm.id;
        let selected = self.selected == Some(id);
        let name = guest_label(
            div().line_height(px(17.)).font_weight(FontWeight::MEDIUM),
            id,
            "pve-vm-name",
            vm.display_name(),
        );
        let name_cell = div().flex_1().min_w_0().flex().flex_col().child(name);
        let row = columns()
            .id(("pve-vm", id as usize))
            .debug_selector(move || format!("pve-vm-{id}"))
            .w_full()
            .h(px(if compact { 48. } else { 36. }))
            .border_l_2()
            .border_color(if selected && focused {
                rgb(c.accent)
            } else {
                rgba(0)
            })
            .cursor_pointer()
            .when(selected, |r| r.bg(rgb(c.selected)))
            .when(!selected, |r| r.hover(|style| style.bg(rgb(c.hover))));
        let row = if compact {
            row.child(
                name_cell.child(guest_label(
                    div()
                        .text_size(px(ui::metrics::CAPTION))
                        .line_height(px(15.))
                        .text_color(rgb(c.muted)),
                    id,
                    "pve-vm-context",
                    format!("VM {} · {}", vm.id, vm.node),
                )),
            )
            .child(state_indicator(vm.status).flex_none())
        } else {
            row.child(name_cell)
                .child(
                    column(ID_WIDTH)
                        .debug_selector(move || format!("pve-vm-id-{id}"))
                        .text_color(rgb(c.muted))
                        .child(vm.id.to_string()),
                )
                .child(
                    column(NODE_WIDTH)
                        .debug_selector(move || format!("pve-vm-node-{id}"))
                        .text_color(rgb(c.muted))
                        .child(vm.node.clone()),
                )
                .child(
                    column(STATUS_WIDTH)
                        .debug_selector(move || format!("pve-vm-state-{id}"))
                        .child(state_indicator(vm.status)),
                )
        };
        row.on_click(cx.listener(move |this, _, window, cx| {
            this.inventory_focus.focus(window);
            this.select(Some(id), cx);
        }))
        .into_any_element()
    }

    pub(super) fn inventory_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.keystroke.modifiers.modified() || self.visible_rows.is_empty() {
            return;
        }
        let last = self.visible_rows.len() - 1;
        let (next, strategy) = match event.keystroke.key.as_str() {
            "home" => (0, ScrollStrategy::Top),
            "end" => (last, ScrollStrategy::Bottom),
            "up" => (
                self.selected_row().map_or(last, |i| i.saturating_sub(1)),
                ScrollStrategy::Top,
            ),
            "down" => (
                self.selected_row().map_or(0, |i| (i + 1).min(last)),
                ScrollStrategy::Bottom,
            ),
            _ => return,
        };
        if let Some(vm) = self.vms.get(self.visible_rows[next]) {
            self.inventory_focus.focus(window);
            self.select(Some(vm.id), cx);
            self.scroll.scroll_to_item(next, strategy);
            window.prevent_default();
            cx.stop_propagation();
            cx.notify();
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::super::*;
    use gpui::{TestAppContext, px, size};

    struct PaintedLabel {
        text: String,
        last_glyph: Option<usize>,
    }

    #[derive(Default)]
    struct PaintedNames(std::collections::BTreeMap<(u32, &'static str), PaintedLabel>);
    impl gpui::Global for PaintedNames {}

    pub(super) fn observe_name(
        cell: gpui::Div,
        id: (u32, &'static str),
        label: &gpui::StyledText,
    ) -> gpui::Div {
        let layout = label.layout().clone();
        cell.on_children_prepainted(move |_, window, cx| {
            if cx.has_global::<PaintedNames>() {
                let bounds = layout.bounds();
                let clip = window.content_mask().bounds;
                let visible = !bounds.is_empty() && clip.intersect(&bounds) == bounds;
                let text = if visible {
                    layout.text()
                } else {
                    String::new()
                };
                let last_glyph = layout.line_layout_for_index(0).and_then(|line| {
                    line.unwrapped_layout
                        .runs
                        .last()?
                        .glyphs
                        .last()
                        .map(|g| g.index)
                });
                cx.global_mut::<PaintedNames>()
                    .0
                    .insert(id, PaintedLabel { text, last_glyph });
            }
        })
    }

    #[gpui::test]
    fn compact_inventory_keeps_node_context_and_moves_the_selection_in_filtered_order(
        app: &mut TestAppContext,
    ) {
        const LONG_NAME: &str = "build-three-production-application-database-worker-backup";
        let (view, cx) = inventory_test_view(app);
        cx.update(|_, cx| cx.set_global(PaintedNames::default()));
        view.update(&mut cx.cx, |view, cx| {
            view.set_layout_width(360., cx);
            let vms = [(101, "build-one"), (102, "worker"), (103, LONG_NAME)]
                .into_iter()
                .map(|(id, name)| Vm {
                    id,
                    name: name.into(),
                    node: "pve-node".into(),
                    status: VmStatus::Running,
                    cpus: 2,
                    max_memory: 2 << 30,
                })
                .collect();
            view.update_inventory(Ok(vms), cx);
        });
        cx.simulate_resize(size(px(360.), px(520.)));
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        let search = cx.debug_bounds("pve-filter").unwrap().center();
        cx.simulate_click(search, Default::default());
        cx.simulate_input("build");
        cx.run_until_parked();
        let name = cx.debug_bounds("pve-vm-name-101").expect("guest name");
        let context = cx
            .debug_bounds("pve-vm-context-101")
            .expect("VM ID and node on the second line");
        assert!(context.top() >= name.bottom());
        cx.simulate_click(name.center(), Default::default());
        cx.simulate_keystrokes("end");
        cx.update(|_, cx| assert_eq!(view.read(cx).selected, Some(103)));
        cx.simulate_keystrokes("up");
        cx.update(|_, cx| assert_eq!(view.read(cx).selected, Some(101)));
        cx.simulate_keystrokes("down");
        cx.update(|_, cx| assert_eq!(view.read(cx).selected, Some(103)));
        cx.simulate_keystrokes("home");
        cx.update(|_, cx| assert_eq!(view.read(cx).selected, Some(101)));
        for width in [360., 619., 620., 959., 960., 1140.] {
            cx.simulate_resize(size(px(width), px(600.)));
            cx.update(|_, cx| view.update(cx, |view, cx| view.set_layout_width(width, cx)));
            cx.run_until_parked();
            let row = cx.debug_bounds("pve-vm-101").unwrap();
            let name = cx.debug_bounds("pve-vm-name-101").unwrap();
            cx.update(|_, cx| {
                let painted = &cx.global::<PaintedNames>().0;
                let title = &painted[&(101, "pve-vm-name")];
                assert_eq!(
                    title.text, "build-one",
                    "visible name at {width}px, cell {name:?}"
                );
                assert_eq!(
                    title.last_glyph,
                    Some("build-one".len() - 1),
                    "full name was shaped"
                );
                assert_eq!(
                    painted[&(101, "pve-detail-name")].text,
                    "build-one",
                    "selected guest title at {width}px"
                );
                if width < 620. {
                    assert_eq!(
                        painted[&(101, "pve-vm-context")].text,
                        "VM 101 · pve-node",
                        "compact VM identity"
                    );
                }
                let long = &painted[&(103, "pve-vm-name")].text;
                if width == 360. {
                    assert!(
                        long.starts_with("build-three") && long.ends_with('…'),
                        "compact long name: {long:?}"
                    );
                } else if width == 619. {
                    assert_eq!(long, LONG_NAME, "full name after growing the pane");
                }
            });
            assert!(row.left() >= px(0.) && row.right() <= px(width));
            if width < 620. {
                let context = cx.debug_bounds("pve-vm-context-101").unwrap();
                assert!(row.top() <= name.top() && context.top() >= name.bottom());
                assert!(context.bottom() <= row.bottom());
                assert_eq!(row.size.height, px(48.));
            } else {
                let columns = [
                    "pve-vm-name-101",
                    "pve-vm-id-101",
                    "pve-vm-node-101",
                    "pve-vm-state-101",
                ]
                .map(|column| cx.debug_bounds(column).expect("visible inventory column"));
                assert!(columns.iter().all(|col| col.size.width > px(0.)));
                assert!(
                    columns
                        .windows(2)
                        .all(|pair| pair[0].right() <= pair[1].left())
                );
                assert!(columns[3].right() <= row.right());
                assert_eq!(row.size.height, px(36.));
            }
        }
        cx.update(|_, cx| assert_eq!(view.read(cx).selected, Some(101)));
    }
}

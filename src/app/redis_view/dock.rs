//! Redis tools share the space below the active key. The chosen height
//! survives resizing, temporary maximization and switching documents.
use super::{
    layout::{Placement, Resize},
    operations::Section,
    *,
};
use crate::app::ui::{Icon, icon, icon_button};
use gpui::{AnyElement, CursorStyle, Div, MouseButton, div, prelude::*, px, rgb};

pub(super) const HEADER: f32 = 44.;
pub(super) const STRIP: f32 = 36.;
pub(super) const HANDLE: f32 = 5.;

impl RedisView {
    fn tool_tab(&self, section: Section, compact: bool, cx: &Context<Self>) -> AnyElement {
        let (id, label) = match section {
            Section::Console => ("redis-tool-console", i18n_key::REDIS_REDIS_CONSOLE),
            Section::Server => ("redis-tool-server", i18n_key::REDIS_OVERVIEW),
            Section::SlowLog => ("redis-tool-slow-log", i18n_key::REDIS_SLOW_QUERIES),
            Section::PubSub => ("redis-tool-pubsub", i18n_key::REDIS_PUB_SUB),
            Section::Keys => return div().into_any_element(),
        };
        let active = self.tool_visible() && self.workspace.selected() == section;
        let colors = ui::colors();
        div()
            .id(id)
            .debug_selector(move || id.into())
            .h_full()
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(px(6.))
            .px(px(if compact { 9. } else { 11. }))
            .cursor_pointer()
            .tab_index(0)
            .text_size(px(12.))
            .text_color(rgb(if active { colors.text } else { colors.muted }))
            .border_b_2()
            .border_color(if active {
                rgb(colors.accent)
            } else {
                gpui::rgba(0)
            })
            .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
            .focus(|s| s.bg(rgb(colors.hover)))
            .tooltip(ui::hint(tr(section.label())))
            .when(compact || section == Section::Console, |tab| {
                tab.child(icon(chrome::tool_icon(section)).size(px(15.)))
            })
            .when(!compact || active, |tab| {
                tab.child(
                    div()
                        .debug_selector(move || format!("{id}-name"))
                        .child(tr(label)),
                )
            })
            .when(section == Section::PubSub && self.ops.subscribed(), |tab| {
                tab.child(div().size(px(6.)).rounded_full().bg(rgb(colors.success)))
            })
            .on_click(cx.listener(move |this, _, window, cx| {
                this.select_section(if active { Section::Keys } else { section }, window, cx);
            }))
            .into_any_element()
    }

    pub(super) fn tool_strip(&self, cx: &mut Context<Self>) -> Div {
        let compact = self.detail_width() < 480.;
        let tools = [
            Section::Console,
            Section::Server,
            Section::SlowLog,
            Section::PubSub,
        ];
        let expanded = self.workspace.maximized();
        div()
            .debug_selector(|| "redis-tool-strip".into())
            .flex()
            .items_center()
            .h(px(STRIP))
            .flex_shrink_0()
            .min_w_0()
            .px(px(4.))
            .border_t_1()
            .border_b_1()
            .border_color(rgb(ui::colors().border))
            .bg(rgb(ui::colors().chrome))
            .children(tools.map(|section| self.tool_tab(section, compact, cx)))
            .child(div().flex_1())
            .when(self.tool_visible(), |bar| {
                bar.when(self.workspace.selected() == Section::Console, |bar| {
                    bar.child(self.console_actions(cx))
                })
                .when(self.can_split_tools(), |bar| {
                    bar.child(
                        icon_button(
                            "redis-maximize-tools",
                            if expanded {
                                Icon::Restore
                            } else {
                                Icon::Maximize
                            },
                            if expanded {
                                i18n_key::REDIS_RESTORE_TOOLS
                            } else {
                                i18n_key::REDIS_MAXIMIZE_TOOLS
                            },
                        )
                        .debug_selector(|| "redis-maximize-tools".into())
                        .on_click(cx.listener(|this, _, window, cx| {
                            if this.input_composing(cx) {
                                return;
                            }
                            this.workspace.toggle_maximized();
                            if this.workspace.maximized() {
                                this.focus_tool(window, cx);
                            }
                            cx.notify();
                        })),
                    )
                })
                .child(
                    icon_button(
                        "redis-collapse-tools",
                        Icon::ChevronDown,
                        i18n_key::REDIS_COLLAPSE_TOOLS,
                    )
                    .debug_selector(|| "redis-collapse-tools".into())
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.select_section(Section::Keys, window, cx)
                    })),
                )
            })
    }

    pub(super) fn focus_tool(&self, window: &mut Window, cx: &mut App) {
        if self.workspace.selected() == Section::Console {
            self.console.input.read(cx).focus_handle().focus(window, cx);
        } else {
            self.tool_focus.focus(window, cx);
        }
    }

    fn tool_divider(&self, height: f32, cx: &Context<Self>) -> impl IntoElement {
        div()
            .id("redis-tool-divider")
            .debug_selector(|| "redis-tool-divider".into())
            .h(px(HANDLE))
            .flex_shrink_0()
            .flex()
            .justify_center()
            .items_end()
            .cursor(CursorStyle::ResizeUpDown)
            .tooltip(ui::hint(tr(i18n_key::REDIS_RESIZE_TOOLS)))
            .hover(|s| s.bg(rgb(ui::colors().accent)))
            .child(
                div()
                    .w(px(36.))
                    .h(px(3.))
                    .rounded(px(2.))
                    .bg(rgb(ui::colors().muted)),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                    let drag = Resize::Tool {
                        origin: event.position.y,
                        height,
                    };
                    this.workspace.start_resize(drag, event.click_count == 2);
                    if event.click_count == 2 {
                        cx.notify();
                    }
                }),
            )
    }

    pub(super) fn docked_document(&self, cx: &mut Context<Self>) -> Div {
        let placement = self.tool_placement();
        let mut body = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_hidden();
        if self.key_pane_visible() {
            body = body.child(
                div()
                    .id("redis-key-panel")
                    .track_focus(&self.key_focus)
                    .debug_selector(|| "redis-key-panel".into())
                    .min_w_0()
                    .min_h_0()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .child(self.value_pane(cx)),
            );
        }
        if let Placement::Split(height) = placement {
            body = body.child(self.tool_divider(height, cx));
        }
        body = body.child(self.tool_strip(cx));
        if matches!(placement, Placement::Collapsed) {
            return body;
        }
        let content = match self.workspace.selected() {
            Section::Console => self.render_console(cx),
            Section::Server | Section::SlowLog | Section::PubSub => self.render_operations(cx),
            Section::Keys => return body,
        };
        let console = self.workspace.selected() == Section::Console;
        let tool = div()
            .id("redis-dock")
            .track_focus(&self.tool_focus)
            .debug_selector(move || {
                if console {
                    "redis-console-panel".into()
                } else {
                    "redis-report-panel".into()
                }
            })
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .overflow_hidden()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    this.focus_tool(window, cx);
                    cx.stop_propagation();
                }),
            )
            .child(content);
        body.child(match placement {
            Placement::Split(height) => tool.h(px(height)).flex_shrink_0(),
            _ => tool.flex_1(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::redis_view::tests::redis_pane;
    use gpui::{point, size};

    #[gpui::test]
    fn narrow_dock_names_the_active_tool_and_keeps_collapse_visible(
        app: &mut gpui::TestAppContext,
    ) {
        for (section, name) in [
            (Section::Server, "redis-tool-server-name"),
            (Section::SlowLog, "redis-tool-slow-log-name"),
            (Section::PubSub, "redis-tool-pubsub-name"),
            (Section::Console, "redis-tool-console-name"),
        ] {
            let (view, cx) = redis_pane(app);
            cx.simulate_resize(size(px(360.), px(580.)));
            view.update_in(cx, |view, window, cx| {
                view.set_layout_size((360., 580.), cx);
                view.state = ConnectionState::Connected;
                view.update_detail(
                    b"k".to_vec(),
                    KeyInfo {
                        kind: KeyType::String,
                        data: KeyData::String(vec![]),
                        ttl_ms: -1,
                        length: 0,
                        next: None,
                    },
                    PageRequest::default(),
                    vec![],
                );
                view.select_section(section, window, cx);
            });
            cx.run_until_parked();
            let label = cx
                .debug_bounds(name)
                .expect("active tool needs a text label");
            let close = cx.debug_bounds("redis-collapse-tools").unwrap();
            assert!(
                label.size.width > px(0.)
                    && label.right() <= close.left()
                    && close.right() <= px(360.)
            );
        }
    }

    #[gpui::test]
    fn browser_can_be_widened_by_hand_at_laptop_width(app: &mut gpui::TestAppContext) {
        let (view, cx) = redis_pane(app);
        cx.simulate_resize(size(px(795.), px(665.)));
        view.update_in(cx, |v, _, cx| v.set_layout_size((795., 665.), cx));
        cx.run_until_parked();
        let before = cx.debug_bounds("redis-key-panel").unwrap();
        let start = point(before.left() - px(2.), before.center().y);
        let end = start + point(px(75.), px(0.));
        cx.simulate_mouse_down(start, MouseButton::Left, Default::default());
        cx.simulate_mouse_move(end, MouseButton::Left, Default::default());
        cx.simulate_mouse_up(end, MouseButton::Left, Default::default());
        cx.run_until_parked();
        let after = cx.debug_bounds("redis-key-panel").unwrap();
        assert!(
            (after.left() - before.left() - px(75.)).abs() <= px(1.),
            "{before:?} -> {after:?}"
        );
        assert_eq!(after.right(), before.right());
    }

    #[gpui::test]
    fn resized_tools_restore_the_same_height_after_maximizing(app: &mut gpui::TestAppContext) {
        let (view, cx) = redis_pane(app);
        cx.simulate_resize(size(px(950.), px(650.)));
        view.update_in(cx, |v, window, cx| {
            v.set_layout_size((950., 650.), cx);
            v.state = ConnectionState::Connected;
            v.update_detail(
                b"demo".to_vec(),
                KeyInfo {
                    kind: KeyType::String,
                    data: KeyData::String(b"abc".to_vec()),
                    ttl_ms: -1,
                    length: 3,
                    next: None,
                },
                PageRequest::default(),
                vec![],
            );
            v.select_section(Section::Console, window, cx);
        });
        cx.run_until_parked();
        let start = cx.debug_bounds("redis-tool-divider").unwrap().center();
        let before = cx.debug_bounds("redis-console-panel").unwrap();
        let end = start - point(px(0.), px(57.));
        cx.simulate_mouse_down(start, MouseButton::Left, Default::default());
        cx.simulate_mouse_move(end, MouseButton::Left, Default::default());
        cx.simulate_mouse_up(end, MouseButton::Left, Default::default());
        cx.run_until_parked();
        let resized = cx.debug_bounds("redis-console-panel").unwrap();
        assert_eq!(resized.size.height, before.size.height + px(57.));
        for maximize in [true, false] {
            let button = cx.debug_bounds("redis-maximize-tools").unwrap();
            cx.simulate_click(button.center(), Default::default());
            cx.run_until_parked();
            let panel = cx.debug_bounds("redis-console-panel").unwrap();
            if maximize {
                assert!(panel.size.height > resized.size.height);
            } else {
                assert_eq!(panel, resized);
            }
        }
    }
}

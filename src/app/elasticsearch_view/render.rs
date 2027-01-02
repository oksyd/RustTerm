use super::*;
use crate::app::ui::{ButtonStyle, Icon};
use gpui::{AnyElement, IntoElement, MouseButton, Render, div, prelude::*, px, rgb};

pub(super) fn tab_bar() -> gpui::Div {
    ui::dock_toolbar()
        .h(px(36.))
        .px_2()
        .gap_0()
        .border_b_1()
        .border_color(rgb(ui::colors().border))
        .text_size(px(ui::metrics::BODY))
}

pub(super) fn tab(
    id: &'static str,
    label: &'static str,
    active: bool,
    enabled: bool,
) -> gpui::Stateful<gpui::Div> {
    let palette = ui::colors();
    div()
        .id(id)
        .debug_selector(move || id.into())
        .tab_index(0)
        .tab_stop(enabled)
        .h_full()
        .px_2()
        .flex_shrink_0()
        .flex()
        .items_center()
        .border_b_2()
        .border_color(gpui::rgba(0))
        .when(active, |tab| tab.border_color(rgb(palette.accent)))
        .text_color(rgb(if active { palette.text } else { palette.muted }))
        .when(enabled, |d| {
            d.cursor_pointer()
                .hover(|s| s.bg(rgb(palette.hover)))
                .focus(|s| s.border_color(rgb(palette.accent)))
        })
        .when(!enabled && !active, |d| d.opacity(0.55))
        .child(tr(label))
}

impl Render for ElasticsearchView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let compact = self.compact();
        let header = crate::app::pane::header(self.index, self.pane_close_visible)
            .min_w_0()
            .child(ui::connection_address(
                "es-address",
                Icon::Elasticsearch,
                "Elasticsearch",
                self.config.endpoint.clone(),
                self.title.clone(),
            ))
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(rgb(self.status_color()))
                    .child(self.status_text()),
            )
            .child(
                ui::icon_button("es-browser", Icon::Sidebar, msg::ES_INDICES).on_click(
                    cx.listener(|this, _, _, cx| {
                        this.set_browser_open(!this.browser_open());
                        cx.notify();
                    }),
                ),
            )
            .child(
                ui::icon_button(
                    "es-connection",
                    if self.is_running() {
                        Icon::Disconnect
                    } else {
                        Icon::Refresh
                    },
                    if self.is_running() {
                        msg::COMMON_DISCONNECT
                    } else {
                        msg::COMMON_RECONNECT
                    },
                )
                .on_click(cx.listener(|this, _, _, cx| this.disconnect_or_reconnect(cx))),
            )
            .when(self.pane_close_visible, |bar| {
                bar.child(
                    ui::icon_button("es-close", Icon::Close, msg::COMMON_CLOSE).on_click(
                        cx.listener(|this, _, _, cx| cx.emit(PaneEvent::Close(this.index))),
                    ),
                )
            });
        let mut body = div().flex().flex_1().min_h_0().min_w_0();
        if self.browser_open() {
            body = body.child(self.render_browser(cx));
        }
        if !compact || !self.browser_open() {
            body = body.child(self.render_query(cx));
        }
        div()
            .id(("es-pane", self.index))
            .size_full()
            .min_h_0()
            .min_w_0()
            .flex()
            .flex_col()
            .overflow_hidden()
            .track_focus(&self.focus)
            .bg(rgb(ui::colors().bg))
            .text_color(rgb(ui::colors().text))
            .text_size(px(13.))
            .capture_key_down(cx.listener(Self::browser_key_down))
            .on_key_down(cx.listener(Self::key_down))
            .on_mouse_move(cx.listener(Self::drag_editor))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.divider_offset = None),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.divider_offset = None),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    this.focus.focus(window, cx);
                    cx.emit(PaneEvent::Focused(this.index));
                }),
            )
            .child(header)
            .when_some(
                self.results
                    .error()
                    .or(self.error.as_ref().filter(|_| !self.failure_card_visible))
                    .cloned(),
                |panel, error| {
                    panel.child(
                        ui::feedback(ui::copyable_error(error.render()), true)
                            .id("es-error")
                            .debug_selector(|| "service-error".into())
                            .max_h(px(96.))
                            .overflow_y_scroll()
                            .map(ui::preserve_scroll_axes)
                            .map(|content| ui::scrollable(content, None)),
                    )
                },
            )
            .child(body)
    }
}

impl ElasticsearchView {
    fn can_resize_editor(&self) -> bool {
        self.editor_open
            && self.results.target == Target::Search
            && !self.closed
            && !self.window_state.is_locked()
            && !self.window_state.prompts.is_blocked()
    }

    fn start_editor_drag(&mut self, position: Option<f32>, cx: &mut Context<Self>) {
        if !self.can_resize_editor() {
            return;
        }
        self.divider_offset = position.map(|y| y - self.visible_editor_height());
        if position.is_none() {
            self.editor_height = None;
            self.update_editor_height(cx);
            cx.notify();
        }
    }

    fn drag_editor(
        &mut self,
        event: &gpui::MouseMoveEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(offset) = self.divider_offset else {
            return;
        };
        if event.pressed_button != Some(MouseButton::Left) || !self.can_resize_editor() {
            self.divider_offset = None;
            return;
        }
        let next = crate::app::data_workspace::editor_height(
            f32::from(event.position.y) - offset,
            self.viewport_size.1,
        );
        if (self.visible_editor_height() - next).abs() > 0.5 {
            self.editor_height = Some(next);
            self.update_editor_height(cx);
            cx.notify();
        }
    }

    fn request_path(&self) -> gpui::Stateful<gpui::Div> {
        let mapping = self.results.target == Target::Mapping;
        let method = if mapping { "GET" } else { "POST" };
        let api = if mapping { "_mapping" } else { "_search" };
        let path = self
            .selected
            .as_ref()
            .map(|name| format!("/{name}/{api}"))
            .unwrap_or_else(|| format!("/{api}"));
        div()
            .id("es-selected-index")
            .debug_selector(|| "es-selected-index".into())
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .gap_2()
            .tooltip(ui::hint(format!("{method} {path}")))
            .font_family(ui::MONOSPACE_FONT)
            .text_size(px(12.))
            .child(
                div()
                    .flex_shrink_0()
                    .text_color(rgb(ui::colors().teal))
                    .child(method),
            )
            .child(div().min_w_0().truncate().child(path))
    }
    fn editor_controls(&self, heading: gpui::Div, cx: &mut Context<Self>) -> gpui::Div {
        heading
            .when(self.editor_open, |d| {
                d.child(
                    ui::icon_button_with_reason(
                        "es-format",
                        Icon::FileJson,
                        msg::ES_FORMAT_QUERY,
                        self.query.read(cx).submission_blocker(),
                    )
                    .debug_selector(|| "es-format".into())
                    .map(ui::preserve_input_focus)
                    .on_click(cx.listener(|this, _, window, cx| this.format_query(window, cx))),
                )
            })
            .child(
                ui::icon_button(
                    "es-editor-toggle",
                    if self.editor_open {
                        Icon::ChevronUp
                    } else {
                        Icon::ChevronDown
                    },
                    if self.editor_open {
                        msg::ES_HIDE_EDITOR
                    } else {
                        msg::ES_SHOW_EDITOR
                    },
                )
                .debug_selector(|| "es-editor-toggle".into())
                .on_click(cx.listener(|this, _, window, cx| {
                    if this.editor_open {
                        this.editor_open = false;
                        this.focus.focus(window, cx);
                        cx.notify();
                    } else {
                        this.focus_query(window, cx);
                    }
                })),
            )
    }
    fn request_actions(&self, heading: gpui::Div, cx: &mut Context<Self>) -> gpui::Div {
        if self.task.is_some() {
            heading.child(
                ui::icon_button("es-cancel", Icon::Stop, msg::COMMON_CANCEL)
                    .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
            )
        } else if self.results.target == Target::Mapping {
            heading.child(
                ui::icon_button_with_reason(
                    "es-refresh-mapping",
                    Icon::Refresh,
                    msg::ES_REFRESH_MAPPING,
                    self.request_blocker(),
                )
                .on_click(cx.listener(|this, _, _, cx| this.run(Target::Mapping, cx))),
            )
        } else {
            let blocker = self.search_blocker(cx);
            heading.child(
                ui::text_button_with_reason("es-run", msg::ES_RUN, ButtonStyle::Primary, blocker)
                    .map(ui::preserve_input_focus)
                    .when(blocker.is_none(), |button| {
                        button.tooltip(ui::hint(format!("{} · Ctrl+Enter", tr(msg::ES_RUN))))
                    })
                    .on_click(cx.listener(|this, _, _, cx| this.run(Target::Search, cx))),
            )
        }
    }

    fn render_query(&self, cx: &mut Context<Self>) -> AnyElement {
        let mapping = self.results.target == Target::Mapping;
        let width = self.viewport_size.0
            - if self.browser_open() {
                browser::WIDTH
            } else {
                0.
            };
        let mut heading = tab_bar()
            .child(
                tab(
                    "es-search-tab",
                    msg::ES_QUERY,
                    !mapping,
                    self.results.pending.is_none(),
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    if this.results.pending.is_none() {
                        this.focus_query(window, cx);
                    }
                })),
            )
            .child(
                tab(
                    "es-mapping",
                    msg::ES_MAPPING,
                    mapping,
                    self.available()
                        || self.results.has_mapping() && self.results.pending.is_none(),
                )
                .on_click(cx.listener(|this, _, _, cx| this.open_mapping(cx))),
            );
        let narrow = width < 520.;
        let mut address = Some(
            div()
                .flex()
                .items_center()
                .flex_1()
                .min_w_0()
                .gap_1()
                .child(self.request_path())
                .when(!mapping, |d| d.children(self.draft_button(cx))),
        );
        if narrow {
            heading = heading.child(div().flex_1());
        } else if let Some(target) = address.take() {
            heading = heading.child(div().w(px(12.))).child(target);
        }

        if !mapping {
            heading = self.editor_controls(heading, cx);
        }
        let heading = self.request_actions(heading, cx);
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .child(heading)
            .when(!mapping && self.editor_open || narrow, |d| {
                d.child(div().h(px(8.)).flex_shrink_0())
            })
            .when_some(address, |panel, address| {
                panel.child(div().px_3().pb_2().flex().min_w_0().child(address))
            })
            .when(!mapping && self.editor_open, |panel| {
                panel
                    .child(
                        div()
                            .debug_selector(|| "es-editor".into())
                            .px_3()
                            .pb(px(5.))
                            .flex_shrink_0()
                            .min_w_0()
                            .child(self.query.clone()),
                    )
                    .child(crate::app::data_workspace::editor_divider(
                        "es-editor-divider",
                        cx,
                        Self::start_editor_drag,
                    ))
            })
            .child(self.render_results(cx))
            .into_any_element()
    }

    fn open_mapping(&mut self, cx: &mut Context<Self>) {
        if self.results.pending.is_some()
            || self.results.target == Target::Mapping
            || self.window_state.is_locked()
            || self.window_state.prompts.is_blocked()
        {
            return;
        }
        if self.results.has_mapping() {
            self.results.target = Target::Mapping;
            cx.notify();
        } else {
            self.run(Target::Mapping, cx);
        }
    }
}

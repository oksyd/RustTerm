use super::*;
use crate::app::ui::{Icon, icon};
use gpui::{
    CursorStyle, IntoElement, MouseButton, MouseMoveEvent, Render, div, prelude::*, px, rgb,
};

use operations::Section;

use layout::{DIVIDER_WIDTH, Resize};

impl RedisView {
    pub(super) fn enabled(&self) -> bool {
        self.disabled_reason().is_none()
    }

    pub(super) fn value_pane(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        if self.doc.info.is_none()
            && let Some(key) = self.pending_key()
        {
            return div()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .flex()
                .flex_col()
                .child(ui::dock_toolbar().child(browser::key_name("redis-reading-key", key)))
                .child(
                    div()
                        .p(px(12.))
                        .text_color(rgb(ui::colors().muted))
                        .child(tr(i18n_key::REDIS_READING_VALUE)),
                )
                .into_any_element();
        }
        self.render_detail(cx)
    }

    fn render_keys(&self, window: &mut Window, cx: &mut Context<Self>) -> gpui::Div {
        let body = div().flex_1().min_h_0().min_w_0().flex().overflow_hidden();
        if self.layout() == Layout::Browser {
            return body
                .flex_col()
                .child(self.browser_only_header(window, cx))
                .child(self.render_browser(window, cx))
                .child(self.tool_strip(cx));
        }
        let body = body.when(self.layout() == Layout::Split, |row| {
            row.child(
                div()
                    .w(px(self.browser_width()))
                    .flex_shrink_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    .child(self.browser_header(window, cx))
                    .child(self.render_browser(window, cx)),
            )
            .child(self.divider(cx))
        });
        body.child(
            div()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .flex()
                .flex_col()
                .child(self.render_header(window, cx))
                .child(self.docked_document(cx)),
        )
    }

    // A floating confirmation would cover either the action buttons or
    // the value being edited when the tool dock folds away.
    pub(super) fn success_feedback(&self, inline: bool) -> Option<gpui::Div> {
        let notice = self.success_notice.as_ref()?;
        if self.error.is_some() || self.window_state.is_locked() {
            return None;
        }
        let in_editor = !self.tool_visible()
            && self.key_pane_visible()
            && self
                .doc
                .editor
                .as_ref()
                .is_some_and(|editor| editor.action.surface() != editing::EditSurface::Header);
        if inline != in_editor {
            return None;
        }
        Some(
            div()
                .debug_selector(|| "redis-success".into())
                .min_w_0()
                .flex()
                .items_center()
                .gap_2()
                .text_size(px(ui::metrics::BODY))
                .text_color(rgb(ui::colors().text))
                .child(icon(Icon::Check).text_color(rgb(ui::colors().success)))
                .child(div().min_w_0().truncate().child(notice.render())),
        )
    }

    // Only a visible expiring key needs local redraws. Never poll Redis.
    fn update_ttl_tick(&mut self, cx: &mut Context<Self>) {
        let remaining = self
            .doc
            .info
            .as_ref()
            .filter(|_| {
                self.visible
                    && !self.closed
                    && !self.window_state.is_locked()
                    && self.is_running()
                    && self.key_pane_visible()
            })
            .map(|info| self.remaining_ttl_ms(info))
            .unwrap_or(0);
        if remaining <= 0 {
            self.ttl_tick = None;
        } else if self.ttl_tick.is_none() {
            let delay = Duration::from_millis(((remaining - 1) % 1000 + 1) as u64);
            let timer = cx.background_executor().timer(delay);
            self.ttl_tick = Some(cx.spawn(async move |this, cx| {
                timer.await;
                let _ = this.update(cx, |this, cx| {
                    this.ttl_tick = None;
                    if this.visible && !this.closed {
                        cx.notify();
                    }
                });
            }));
        }
    }

    fn divider(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let bar = div().flex_shrink_0().flex().items_center().justify_center();
        let line = div().bg(rgb(ui::colors().border));
        let bar = bar
            .id("redis-browser-divider")
            .w(px(DIVIDER_WIDTH))
            .h_full()
            .cursor(CursorStyle::ResizeLeftRight)
            .child(line.w(px(1.)).h_full());
        bar.hover(|s| s.bg(rgb(ui::colors().accent))).on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
                let drag = Resize::Browser {
                    origin: event.position.x,
                    width: this.browser_width(),
                };
                this.workspace.start_resize(drag, event.click_count == 2);
                if event.click_count == 2 {
                    this.reveal_tab();
                    cx.notify();
                }
            }),
        )
    }

    fn resize(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.pressed_button == Some(MouseButton::Left)
            && self.workspace.resize(event.position, self.doc.open())
        {
            if matches!(self.workspace.resizing, Some(Resize::Browser { .. })) {
                self.reveal_tab();
            }
            cx.notify();
        }
    }
}

impl Render for RedisView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.update_ttl_tick(cx);
        let entity = cx.entity();
        let mut panel = div()
            .id(("redis-pane", self.index))
            .size_full()
            .min_w_0()
            .min_h_0()
            .relative()
            .overflow_hidden()
            .flex()
            .flex_col()
            .bg(rgb(ui::colors().bg))
            .text_color(rgb(ui::colors().text))
            .text_size(px(13.))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    this.focus.focus(window, cx);
                    cx.stop_propagation();
                }),
            )
            .on_mouse_move(cx.listener(Self::resize))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.workspace.resizing = None),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.workspace.resizing = None),
            )
            .child(self.render_keys(window, cx));
        if let Some(error) = &self.error
            && !self.failure_card_visible
        {
            panel = panel.child(
                ui::feedback(error.render(), true)
                    .id("redis-error")
                    .debug_selector(|| "service-error".into())
                    .max_h(px(80.))
                    .overflow_y_scroll()
                    .map(ui::preserve_scroll_axes)
                    .map(|content| ui::scrollable(content, None)),
            );
        } else if let Some(busy) = self.busy.filter(|_| self.pending_key().is_none()) {
            panel = panel.child(
                div()
                    .px(px(10.))
                    .py(px(4.))
                    .flex_shrink_0()
                    .text_size(px(11.))
                    .text_color(rgb(ui::colors().muted))
                    .child(tr(busy)),
            );
        } else if let Some(notice) = &self.notice {
            panel = panel.child(
                div()
                    .px(px(10.))
                    .py(px(4.))
                    .flex_shrink_0()
                    .text_size(px(11.))
                    .text_color(rgb(ui::colors().muted))
                    .child(notice.render()),
            );
        }
        if let Some(notice) = self.success_feedback(false) {
            let reserved = match self.tool_placement() {
                layout::Placement::Collapsed => dock::STRIP,
                _ if matches!(
                    self.workspace.selected(),
                    Section::Console | Section::PubSub
                ) =>
                {
                    ui::metrics::DOCK_TOOLBAR
                }
                _ => 0.,
            };
            panel = panel.child(
                notice
                    .absolute()
                    .right(px(12.))
                    .bottom(px(reserved + 12.))
                    .max_w(px((self.workspace.size.0 - 24.).max(100.)))
                    .px_3()
                    .py_2()
                    .rounded(px(4.))
                    .border_1()
                    .border_color(rgb(ui::colors().border))
                    .bg(rgb(ui::colors().raised)),
            );
        }
        if let Some(menu) = self.render_menu(cx) {
            panel = panel.child(menu);
        }
        panel.child(
            gpui::canvas(
                move |bounds, _, cx| {
                    entity.update(cx, |this, _| this.bounds = Some(bounds));
                },
                |_, _, _, _| {},
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full(),
        )
    }
}

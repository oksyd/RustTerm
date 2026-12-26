use super::*;
use gpui::{Div, HighlightStyle, MouseButton, ScrollHandle, StyledText};
use std::{cell::Cell, ops::Range, rc::Rc};

pub(super) struct Find {
    pub(super) query: Entity<TextInput>,
    _changes: Subscription,
    matcher: Option<regex::Regex>,
    hits: Vec<Range<usize>>,
    active: usize,
    reveal: Rc<Cell<bool>>,
}

impl Find {
    fn new(cx: &mut Context<RedisView>) -> Self {
        let query = input(i18n_key::WORKSPACE_SEARCH_OUTPUT, "", cx);
        let changes = cx.subscribe(&query, |this, query, event, cx| {
            if !matches!(event, InputEvent::Changed) {
                return;
            }
            let Some(find) = &mut this.console.find else {
                return;
            };
            let text = query.read(cx).value();
            find.matcher = if text.is_empty() {
                None
            } else {
                regex::RegexBuilder::new(&regex::escape(text))
                    .case_insensitive(true)
                    .build()
                    .ok()
            };
            find.hits.clear();
            find.refresh(&this.console.output, 0);
            cx.notify();
        });
        Self {
            query,
            _changes: changes,
            matcher: None,
            hits: Vec::new(),
            active: 0,
            reveal: Rc::default(),
        }
    }

    pub(super) fn has_match(&self) -> bool {
        !self.hits.is_empty()
    }

    pub(super) fn refresh(&mut self, output: &str, discarded: usize) {
        let previous = self
            .hits
            .get(self.active)
            .map_or(0, |r| r.start.saturating_sub(discarded));
        self.hits.clear();
        self.active = 0;
        if let Some(matcher) = &self.matcher {
            self.hits
                .extend(matcher.find_iter(output).map(|m| m.range()));
            self.active = self
                .hits
                .partition_point(|r| r.start < previous)
                .min(self.hits.len().saturating_sub(1));
        }
        self.reveal.set(self.has_match());
    }

    pub(super) fn bar(&self, cx: &Context<RedisView>) -> Div {
        let actions = [
            (
                "redis-find-previous",
                Icon::ChevronUp,
                i18n_key::TERMINAL_PREVIOUS_MATCH,
                true,
            ),
            (
                "redis-find-next",
                Icon::ChevronDown,
                i18n_key::TERMINAL_NEXT_MATCH,
                false,
            ),
        ];
        ui::dock_toolbar()
            .h(px(32.))
            .bg(rgb(ui::colors().surface))
            .debug_selector(|| "redis-console-find".into())
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(self.query.clone())
                    .capture_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                        let modifiers = event.keystroke.modifiers;
                        if event.keystroke.key == "enter"
                            && !modifiers.control
                            && !modifiers.alt
                            && !modifiers.platform
                            && !view.input_composing(cx)
                        {
                            view.step_console_find(modifiers.shift, window, cx);
                            window.prevent_default();
                            cx.stop_propagation();
                        }
                    })),
            )
            .when(!self.query.read(cx).value().is_empty(), |row| {
                let current = if self.has_match() { self.active + 1 } else { 0 };
                row.child(
                    div()
                        .text_size(px(12.))
                        .text_color(rgb(if self.has_match() {
                            ui::colors().muted
                        } else {
                            ui::colors().danger
                        }))
                        .child(format!("{current} / {}", self.hits.len())),
                )
            })
            .children(actions.map(|(id, icon, label, backwards)| {
                icon_button_with_reason(
                    id,
                    icon,
                    label,
                    (!self.has_match()).then_some(i18n_key::REDIS_NO_RESULTS),
                )
                .debug_selector(move || id.into())
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.step_console_find(backwards, window, cx)
                }))
            }))
            .child(
                ui::icon_button(
                    "redis-close-console-find",
                    Icon::Close,
                    i18n_key::TERMINAL_CLOSE_SEARCH_ESCAPE,
                )
                .debug_selector(|| "redis-close-console-find".into())
                .on_click(cx.listener(|view, _, window, cx| {
                    view.close_console_find(window, cx);
                })),
            )
    }

    pub(super) fn text(&self, output: &str, scroll: &ScrollHandle) -> Div {
        let colors = ui::colors();
        // Bound styled runs even when nearly every byte in the transcript matches.
        let first = self.active.saturating_sub(512);
        let text = StyledText::new(output.to_owned()).with_highlights(
            self.hits
                .iter()
                .enumerate()
                .skip(first)
                .take(1024)
                .map(|(index, range)| {
                    let (fg, bg) = if index == self.active {
                        (colors.on_accent, colors.accent)
                    } else {
                        (colors.text, colors.selected)
                    };
                    (
                        range.clone(),
                        HighlightStyle {
                            color: Some(rgb(fg).into()),
                            background_color: Some(rgb(bg).into()),
                            ..Default::default()
                        },
                    )
                }),
        );
        let layout = text.layout().clone();
        let result = div().child(text);
        let Some(hit) = self.hits.get(self.active) else {
            return result;
        };
        let start = hit.start;
        let reveal = self.reveal.clone();
        let scroll = scroll.clone();
        // The layout includes soft wraps, so counting line breaks would miss long values.
        result.on_children_prepainted(move |_, window, _| {
            if !reveal.take() {
                return;
            }
            let Some(point) = layout.position_for_index(start) else {
                return;
            };
            let bounds = scroll.bounds();
            if point.y < bounds.top() || point.y + px(20.) > bounds.bottom() {
                let mut offset = scroll.offset();
                offset.y = (offset.y + bounds.center().y - point.y - px(10.))
                    .clamp(-scroll.max_offset().y, px(0.));
                scroll.set_offset(offset);
                window.request_animation_frame();
            }
        })
    }
}

impl RedisView {
    pub(in super::super) fn open_console_find(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let find = self.console.find.get_or_insert_with(|| Find::new(cx));
        find.query.update(cx, |input, cx| {
            input.focus_handle().focus(window, cx);
            input.select_all(cx);
        });
        cx.notify();
    }

    pub(in super::super) fn close_console_find(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.console.find.take().is_none() {
            return false;
        }
        self.console.input.read(cx).focus_handle().focus(window, cx);
        cx.notify();
        true
    }

    fn step_console_find(&mut self, backwards: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(find) = &mut self.console.find else {
            return;
        };
        let count = find.hits.len();
        if count == 0 {
            return;
        }
        find.active = if backwards {
            (find.active + count - 1) % count
        } else {
            (find.active + 1) % count
        };
        find.reveal.set(true);
        find.query.read(cx).focus_handle().focus(window, cx);
        cx.notify();
    }
}

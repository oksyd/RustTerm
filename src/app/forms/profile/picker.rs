//! The group and route fields share one transient picker. Filtering never
//! changes the profile draft. Only accepting a row applies its original index.
use super::super::FocusRow;
use super::{ProfileForm, TextInput, Uuid, input, ui};
use crate::app::route_labels::{
    ConnectionQuery, ConnectionRank, DestinationRank, matches_ssh_target, matches_terms,
};
use crate::app::text_input::InputEvent;
use gpui::{
    AnyElement, Bounds, Context, Entity, FocusHandle, KeyDownEvent, Pixels, ScrollStrategy,
    Subscription, UniformListScrollHandle, Window, div, prelude::*, px, rgb, size, uniform_list,
};
use rustterm::i18n::{messages as key, tr};
use ui::{Icon, metrics, popup};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Field {
    Group,
    Route,
}

impl Field {
    fn trigger(self) -> &'static str {
        match self {
            Self::Group => "profile-group",
            Self::Route => "ssh-tunnel",
        }
    }
}

pub(super) struct Choice {
    pub title: String,
    pub detail: Option<String>,
    pub address: Option<String>,
    pub group: Option<String>,
}

impl Choice {
    pub fn label(title: &str) -> Self {
        Self {
            title: title.into(),
            detail: None,
            address: None,
            group: None,
        }
    }

    pub fn caption(&self) -> String {
        match &self.detail {
            Some(detail) => format!("{} · {detail}", self.title),
            None => self.title.clone(),
        }
    }

    fn rank(&self, field: Field, search: &ConnectionQuery) -> DestinationRank {
        let query = search.text.as_str();
        let rank = ConnectionRank::name(&self.title, query);
        if field == Field::Group {
            // A group displays its full path, but users can also type just the project name.
            let rank = self.title.rsplit_once(" / ").map_or(rank, |(_, project)| {
                rank.min(ConnectionRank::name(project, query))
            });
            return rank.with_group(Some(&self.title), query);
        }
        self.address
            .as_deref()
            .map_or(rank, |address| rank.with_address(address, search))
            .with_group(self.group.as_deref(), query)
    }
}

#[derive(Default)]
pub(super) struct Pickers {
    area: Bounds<Pixels>,
    button: Bounds<Pixels>,
    open: Option<Picker>,
}

impl Pickers {
    pub(super) fn close(&mut self) {
        self.open = None;
    }
}

struct Picker {
    field: Field,
    query: Entity<TextInput>,
    _changes: Subscription,
    options: Vec<Choice>,
    last_query: String,
    visible: Vec<usize>,
    selected: Option<usize>,
    cursor: Option<usize>,
    scroll: UniformListScrollHandle,
}

impl Picker {
    fn candidate(&self) -> Option<usize> {
        self.cursor.and_then(|row| self.visible.get(row).copied())
    }

    fn highlight(&mut self, row: Option<usize>, strategy: ScrollStrategy) {
        self.cursor = row;
        if let Some(row) = row {
            self.scroll.scroll_to_item(row, strategy);
        }
    }

    fn filter(&mut self, query: &str) {
        let search = match self.field {
            Field::Group => ConnectionQuery::group(query),
            Field::Route => ConnectionQuery::new(query),
        };
        let query = search.text.as_str();
        // Keep a manual choice, but restore a match cleared by a rejected paste.
        if self.cursor.is_some() && self.last_query == search.key() {
            return;
        }
        let candidate = self.candidate();
        self.visible.clear();
        let cursor = if query.is_empty() {
            self.visible.extend(0..self.options.len());
            // Clearing a search restores the actual choice. A missing tunnel
            // must not silently turn into the first option (Direct).
            self.selected
        } else {
            let ssh = query
                .strip_prefix("ssh://")
                .filter(|_| self.field == Field::Route);
            self.visible
                .extend(self.options.iter().enumerate().filter_map(|(index, item)| {
                    let matches = match ssh {
                        Some(authority) => item
                            .address
                            .as_deref()
                            .is_some_and(|login| matches_ssh_target(login, authority)),
                        None => matches_terms(&item.caption().to_lowercase(), query),
                    };
                    matches.then_some(index)
                }));
            // Keep tree order. Prefer the current candidate among equally
            // ranked matches, but never over a more specific destination.
            self.visible
                .iter()
                .enumerate()
                .min_by_key(|&(_, &index)| {
                    (
                        self.options[index].rank(self.field, &search),
                        Some(index) != candidate,
                        Some(index) != self.selected,
                    )
                })
                .map(|(row, _)| row)
        };
        search.key().clone_into(&mut self.last_query);
        self.highlight(cursor, ScrollStrategy::Center);
    }

    fn navigate(&mut self, key: &str) {
        let len = self.visible.len();
        if len == 0 {
            return;
        }
        let next = match key {
            "up" => Some((self.cursor.unwrap_or(0) + len - 1) % len),
            "down" => Some(self.cursor.map_or(0, |row| (row + 1) % len)),
            _ => {
                let page = ui::page_rows(&self.scroll, self.row_height());
                ui::list_destination(key, self.cursor, len, page)
            }
        };
        self.highlight(next, ui::navigation_scroll(key));
    }

    fn row_height(&self) -> f32 {
        match self.field {
            Field::Group => metrics::ROW,
            Field::Route => 44.,
        }
    }
}

impl ProfileForm {
    pub(super) fn group_path(&self, group: Option<Uuid>) -> &str {
        group
            .and_then(|id| self.groups.iter().find(|(key, _)| *key == id))
            .map_or_else(|| tr(key::WORKSPACE_UNGROUPED), |(_, path)| path.as_str())
    }

    pub(super) fn group_picker(&self, cx: &mut Context<Self>) -> AnyElement {
        let label = self.group_path(self.group).to_owned();
        super::super::row(
            key::WORKSPACE_GROUP,
            self.picker_button(Field::Group, label, cx),
        )
        .into_any_element()
    }

    fn trigger_focus(&self, field: Field) -> &FocusHandle {
        match field {
            Field::Group => &self.group_focus,
            Field::Route => &self.tunnel_focus,
        }
    }

    fn open_picker(&mut self, field: Field, window: &mut Window, cx: &mut Context<Self>) {
        if self.page_navigation_blocked(cx) {
            return;
        }
        let (placeholder, options, selected) = match field {
            Field::Group => {
                let choices = std::iter::once(Choice::label(tr(key::WORKSPACE_UNGROUPED)))
                    .chain(self.groups.iter().map(|(_, path)| Choice::label(path)))
                    .collect();
                let selected = self
                    .group
                    .and_then(|id| self.groups.iter().position(|g| g.0 == id))
                    .map_or(0, |index| index + 1);
                (key::CONNECTIONS_FIND_GROUP, choices, Some(selected))
            }
            Field::Route => (
                key::WORKSPACE_FILTER_BY_NAME_HOST_OR_GROUP,
                self.route_choices(),
                self.selected_route_index(),
            ),
        };
        let query = input(placeholder, "", cx);
        let changes = cx.subscribe(&query, |this, query, event, cx| {
            let Some(open) = &mut this.picker.open else {
                return;
            };
            match event {
                InputEvent::Changed => open.filter(query.read(cx).value()),
                InputEvent::Rejected(reason) => {
                    open.cursor = None;
                    query.update(cx, |field, cx| field.show_rejection(reason, cx));
                }
                InputEvent::Submit => return,
            }
            cx.notify();
        });
        // Tab traverses the form before GPUI redraws the closed popup.
        query
            .read(cx)
            .focus_handle()
            .tab_stop(false)
            .focus(window, cx);
        let mut picker = Picker {
            field,
            query,
            _changes: changes,
            last_query: String::new(),
            visible: Vec::with_capacity(options.len()),
            options,
            selected,
            cursor: None,
            scroll: UniformListScrollHandle::new(),
        };
        picker.filter("");
        self.picker.open = Some(picker);
        cx.notify();
    }

    fn finish_picker(&mut self, index: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        // Until the filter commits, visible rows still represent the previous query.
        let Some(picker) = self
            .picker
            .open
            .take_if(|picker| index.is_none() || !picker.query.read(cx).has_pending_input())
        else {
            return;
        };
        if let Some(index) = index {
            match picker.field {
                Field::Group => {
                    self.group = index
                        .checked_sub(1)
                        .and_then(|i| self.groups.get(i))
                        .map(|g| g.0)
                }
                Field::Route => self.select_route(index, cx),
            }
        }
        self.trigger_focus(picker.field).focus(window, cx);
        cx.notify();
    }

    fn picker_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(picker) = &mut self.picker.open else {
            return;
        };
        if picker.query.read(cx).has_pending_input()
            || !ui::popup::accepts_modifiers(&event.keystroke)
        {
            return;
        }
        let key = event.keystroke.key.as_str();
        match key {
            "tab" => {
                self.finish_picker(None, window, cx);
                return; // Continue modal traversal from the trigger.
            }
            "home" | "end" if !picker.query.read(cx).value().is_empty() => return,
            "up" | "down" | "home" | "end" | "pageup" | "page-up" | "pagedown" | "page-down" => {
                if ui::can_move_selection(event, picker.cursor) {
                    picker
                        .query
                        .update(cx, |input, cx| input.clear_validation_error(cx));
                    picker.navigate(key);
                    cx.notify();
                }
            }
            // The first Escape may already have cancelled a pending filter paste.
            "escape" | "enter" | "return" if event.is_held => {}
            "escape" => self.finish_picker(None, window, cx),
            "enter" | "return" => {
                if let Some(row) = picker.cursor
                    && let Some(&index) = picker.visible.get(row)
                    && ui::ensure_uniform_selection_visible(
                        &picker.scroll,
                        row,
                        px(picker.row_height()),
                        cx,
                    )
                {
                    self.finish_picker(Some(index), window, cx);
                }
            }
            _ => return,
        }
        window.prevent_default();
        cx.stop_propagation();
    }

    pub(super) fn picker_button(
        &self,
        field: Field,
        label: String,
        cx: &Context<Self>,
    ) -> AnyElement {
        let open = self.picker.open.as_ref().is_some_and(|p| p.field == field);
        let button = div()
            .id(field.trigger())
            .debug_selector(move || field.trigger().into())
            .tooltip(ui::hint(label.clone()))
            .track_focus(self.trigger_focus(field))
            .tab_index(0)
            .map(ui::preserve_input_focus)
            .relative()
            .flex()
            .items_center()
            .gap_1()
            .h(px(metrics::INPUT))
            .px_2()
            .bg(rgb(ui::colors().input))
            .border_1()
            .border_color(rgb(if open {
                ui::colors().accent
            } else {
                ui::colors().border
            }))
            .rounded(px(metrics::RADIUS))
            .cursor_pointer()
            .focus(|style| style.border_color(rgb(ui::colors().accent)))
            .child(div().flex_1().min_w_0().truncate().child(label))
            .child(ui::icon(Icon::ChevronDown))
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                if !event.keystroke.modifiers.modified()
                    && matches!(
                        event.keystroke.key.as_str(),
                        "enter" | "space" | "up" | "down"
                    )
                {
                    if !event.is_held {
                        this.open_picker(field, window, cx);
                    }
                    window.prevent_default();
                    cx.stop_propagation();
                }
            }))
            .capture_key_up(|event, window, cx| {
                // Enter can return focus before GPUI synthesizes the trigger click.
                if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                    window.prevent_default();
                    cx.stop_propagation();
                }
            })
            .on_click(cx.listener(move |this, _, window, cx| this.open_picker(field, window, cx)));
        let trigger =
            div()
                .relative()
                .child(button)
                .child(popup::measure_button(cx, |this, bounds| {
                    let changed = this.picker.button != bounds;
                    this.picker.button = bounds;
                    changed && this.picker.open.is_some()
                }));
        FocusRow::new(field.trigger(), trigger, self.scroll_handle()).into_any_element()
    }

    pub(super) fn with_picker(
        &self,
        content: AnyElement,
        window: &Window,
        cx: &Context<Self>,
    ) -> gpui::Div {
        let body = div()
            .size_full()
            .relative()
            .child(content)
            .child(popup::measure_button(cx, |this, bounds| {
                let changed = this.picker.area != bounds;
                this.picker.area = bounds;
                changed && this.picker.open.is_some()
            }));
        let Some(picker) = &self.picker.open else {
            return body;
        };
        let area = self.picker.area;
        let button = self.picker.button;
        // Keep the search box stationary while the result list changes.
        let desired = size(
            button.size.width,
            px(48. + picker.options.len().min(6) as f32 * picker.row_height()),
        );
        let bounds = popup::at_button(button, desired, area, false);
        let origin = bounds.origin - area.origin;
        let popup = popup::surface(ui::RenderPolicy::for_window(window, cx), "profile-picker")
            .debug_selector(|| "profile-picker".into())
            .absolute()
            .left(origin.x)
            .top(origin.y)
            .w(bounds.size.width)
            .h(bounds.size.height)
            .overflow_hidden()
            .capture_key_down(cx.listener(Self::picker_key))
            .child(
                div()
                    .px_2()
                    .pb_1()
                    .flex_shrink_0()
                    .child(picker.query.clone()),
            )
            .child(self.choices(picker, cx));
        body.child(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .on_any_mouse_down(cx.listener(|this, _, window, cx| {
                    this.finish_picker(None, window, cx);
                    window.prevent_default();
                    cx.stop_propagation();
                }))
                .on_mouse_down_out(
                    cx.listener(|this, _, window, cx| this.finish_picker(None, window, cx)),
                )
                .on_scroll(|_, _, cx| cx.stop_propagation())
                .child(popup),
        )
    }

    fn choices(&self, picker: &Picker, cx: &Context<Self>) -> gpui::Div {
        let list = div().relative().flex().flex_col().flex_1().min_h_0();
        if picker.visible.is_empty() {
            return list
                .p_2()
                .text_color(rgb(ui::colors().muted))
                .child(tr(key::CONNECTIONS_PICKER_NO_MATCHES));
        }
        ui::keep_uniform_selection_visible(&picker.scroll, picker.cursor, px(picker.row_height()));
        let scroll = picker.scroll.0.borrow().base_handle.clone();
        list.pr(px(ui::SCROLLBAR_WIDTH))
            .child(
                uniform_list(
                    "profile-choices",
                    picker.visible.len(),
                    cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                        range
                            .filter_map(|row| this.picker_row(row, cx))
                            .collect::<Vec<_>>()
                    }),
                )
                .track_scroll(&picker.scroll)
                .map(ui::preserve_scroll_axes)
                .min_h_0()
                .flex_1(),
            )
            .child(ui::scrollbars("profile-picker-bars", None, Some(scroll)))
    }

    fn picker_row(&self, row: usize, cx: &Context<Self>) -> Option<AnyElement> {
        let picker = self.picker.open.as_ref()?;
        let &index = picker.visible.get(row)?;
        let item = picker.options.get(index)?;
        Some(
            popup::row(("profile-option", index), true, picker.cursor == Some(row))
                .debug_selector(move || format!("profile-option-{row}"))
                .h(px(picker.row_height()))
                .tooltip(ui::hint(item.caption()))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(div().truncate().child(item.title.clone()))
                        .when_some(item.detail.clone(), |d, detail| {
                            d.child(
                                div()
                                    .truncate()
                                    .text_size(px(metrics::CAPTION))
                                    .text_color(rgb(ui::colors().muted))
                                    .child(detail),
                            )
                        }),
                )
                .when(picker.selected == Some(index), |d| {
                    d.child(ui::icon(Icon::Check).text_color(rgb(ui::colors().accent)))
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.finish_picker(Some(index), window, cx)
                }))
                .into_any_element(),
        )
    }
}

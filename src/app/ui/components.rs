use super::{Icon, colors, icon, metrics};
use crate::app::text_input::TextInput;
use gpui::{Div, IntoElement, div, prelude::*, px, rgb};

/// Every tool owns its actions; shared chrome owns spacing, hierarchy and contrast.
pub fn panel_header() -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(metrics::GAP))
        .h(px(super::PANE_HEADER_HEIGHT))
        .flex_shrink_0()
        .px(px(metrics::INSET))
        .border_b_1()
        .border_color(rgb(colors().border))
        .bg(rgb(colors().chrome))
        .text_color(rgb(colors().text))
        .text_size(px(metrics::BODY))
}

/// A single strip of controls above a tool's scrolling content.
pub fn dock_toolbar() -> Div {
    div()
        .min_w_0()
        .h(px(metrics::DOCK_TOOLBAR))
        .flex_shrink_0()
        .px_3()
        .flex()
        .items_center()
        .gap_1()
}

pub fn dock_section(label: impl IntoElement, count: usize) -> Div {
    div()
        .min_w_0()
        .h(px(32.))
        .flex_shrink_0()
        .px_3()
        .flex()
        .items_center()
        .gap_2()
        .bg(rgb(colors().raised))
        .text_size(px(metrics::CAPTION))
        .child(
            div()
                .min_w_0()
                .truncate()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child(label),
        )
        .child(
            div()
                .flex_1()
                .text_color(rgb(colors().muted))
                .child(count.to_string()),
        )
}

pub fn dock_footer() -> Div {
    div()
        .min_w_0()
        .h(px(28.))
        .flex_shrink_0()
        .px_3()
        .flex()
        .items_center()
        .gap_2()
        .border_t_1()
        .border_color(rgb(colors().border))
        .text_size(px(metrics::CAPTION))
        .text_color(rgb(colors().muted))
}

pub(in crate::app) fn auth_field(label: impl IntoElement, input: &gpui::Entity<TextInput>) -> Div {
    let target = input.clone();
    div()
        .debug_selector(|| "connection-auth-field".into())
        .flex()
        .flex_col()
        .gap_1()
        .w_full()
        .min_w_0()
        .child(
            div()
                .whitespace_normal()
                .font_weight(gpui::FontWeight::MEDIUM)
                .child(label)
                .on_mouse_down(gpui::MouseButton::Left, move |_, window, cx| {
                    window.prevent_default();
                    target.read(cx).focus_handle().focus(window, cx);
                }),
        )
        .child(input.clone())
}

/// Keep the connection identity visible while a long authentication form scrolls.
pub fn auth_heading(title: impl Into<gpui::SharedString>, identity: String) -> Div {
    let title = title.into();
    let detail = identity.clone();
    let full_title = title.clone();
    div()
        .flex()
        .flex_col()
        .gap_1()
        .min_w_0()
        .flex_shrink_0()
        .child(
            div()
                .id("auth-connection-name")
                .min_w_0()
                .line_clamp(2)
                .tooltip(move |_, cx| cx.new(|_| super::Tooltip(full_title.to_string())).into())
                .text_size(px(metrics::HEADING))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child(title),
        )
        .child(
            div()
                .id("auth-connection-identity")
                .min_w_0()
                .line_clamp(2)
                .tooltip(move |_, cx| cx.new(|_| super::Tooltip(detail.clone())).into())
                .text_size(px(metrics::BODY))
                .text_color(rgb(colors().muted))
                .child(identity),
        )
}

pub fn dialog_surface(rendering: super::RenderPolicy) -> Div {
    div()
        .flex()
        .flex_col()
        .min_w_0()
        .min_h_0()
        .overflow_hidden()
        .bg(rgb(colors().surface))
        .text_color(rgb(colors().text))
        .text_size(px(metrics::BODY))
        .border_1()
        .border_color(rgb(colors().border))
        .rounded(px(metrics::DIALOG_RADIUS))
        .when(rendering.shadows(), |panel| panel.shadow_lg())
}

pub fn empty_state(glyph: Icon, message: impl IntoElement) -> Div {
    div()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(metrics::GAP))
        .p(px(metrics::SECTION))
        .min_w_0()
        .text_size(px(metrics::BODY))
        .text_color(rgb(colors().muted))
        .child(icon(glyph).size(px(24.)).text_color(rgb(colors().muted)))
        .child(
            div()
                .max_w(px(420.))
                .min_w_0()
                .whitespace_normal()
                .text_center()
                .child(message),
        )
}

pub fn feedback(message: impl IntoElement, error: bool) -> Div {
    div()
        .min_w_0()
        .flex_shrink_0()
        .px(px(metrics::INSET))
        .py(px(metrics::GAP))
        .rounded(px(metrics::RADIUS))
        .text_size(px(metrics::BODY))
        .whitespace_normal()
        .bg(rgb(if error {
            colors().danger_bg
        } else {
            colors().raised
        }))
        .text_color(rgb(if error {
            colors().danger
        } else {
            colors().muted
        }))
        .child(message)
}

/// Flex wrapping lets the *available field width* decide whether the control sits
/// beside or below its label, including forms inside split/overlay layouts.
pub fn form_row(label: impl IntoElement, control: impl IntoElement) -> Div {
    div()
        .flex()
        .flex_wrap()
        .items_start()
        .gap(px(metrics::GAP))
        .min_w_0()
        .child(
            div()
                .w(px(150.))
                .flex_shrink_0()
                .pt(px(7.))
                .text_size(px(metrics::BODY))
                .text_color(rgb(colors().muted))
                .whitespace_normal()
                .child(label),
        )
        .child(div().flex_1().min_w(px(280.)).max_w_full().child(control))
}

pub fn setting_row(
    label: impl IntoElement,
    description: Option<impl IntoElement>,
    control: impl IntoElement,
) -> Div {
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(metrics::INSET))
        .min_w_0()
        .min_h(px(52.))
        .py(px(10.))
        .border_b_1()
        .border_color(rgb(colors().border))
        .child(
            div()
                .flex_1()
                .min_w(px(200.))
                .flex()
                .flex_col()
                .gap(px(4.))
                .text_size(px(metrics::BODY))
                .whitespace_normal()
                .child(label)
                .when_some(description, |d, text| {
                    d.child(
                        div()
                            .text_size(px(metrics::CAPTION))
                            .text_color(rgb(colors().muted))
                            .child(text),
                    )
                }),
        )
        .child(control)
}

fn switch_indicator(selected: bool) -> Div {
    div()
        .w(px(34.))
        .h(px(20.))
        .flex()
        .items_center()
        .px(px(3.))
        .rounded(px(10.))
        .bg(rgb(if selected {
            colors().accent
        } else {
            colors().border
        }))
        .when(selected, |rail| rail.justify_end())
        .child(div().size(px(14.)).rounded(px(7.)).bg(rgb(if selected {
            colors().on_accent
        } else {
            colors().text
        })))
        .flex_shrink_0()
}

pub fn toggle_row(
    id: &'static str,
    label: impl IntoElement,
    description: Option<impl IntoElement>,
    selected: bool,
) -> gpui::Stateful<Div> {
    toggle_row_enabled(id, label, description, selected, None)
}

pub fn toggle_row_enabled(
    id: &'static str,
    label: impl IntoElement,
    description: Option<impl IntoElement>,
    selected: bool,
    unavailable: Option<&'static str>,
) -> gpui::Stateful<Div> {
    let enabled = unavailable.is_none();
    let indicator = switch_indicator(selected).when(!enabled, |switch| switch.opacity(0.5));
    setting_row(label, description, indicator)
        .id(id)
        .debug_selector(|| id.to_owned())
        .when_some(unavailable, |row, reason| {
            row.tooltip(super::hint(rustterm::i18n::tr(reason)))
        })
        .when(enabled, |row| {
            row.cursor_pointer()
                .tab_index(0)
                .map(super::ignore_activation_repeats)
                .hover(|style| style.bg(rgb(colors().hover)))
                .focus(|style| style.border_color(rgb(colors().accent)))
        })
}

pub fn checkbox(id: &'static str, label: &'static str, checked: bool) -> gpui::Stateful<Div> {
    let palette = colors();
    div()
        .id(id)
        .debug_selector(|| id.to_owned())
        .tab_index(0)
        .map(super::ignore_activation_repeats)
        .flex()
        .items_center()
        .gap_2()
        .min_h(px(metrics::CONTROL_COMPACT))
        .px_1()
        .rounded(px(metrics::RADIUS))
        .cursor_pointer()
        .border_1()
        .border_color(gpui::rgba(0))
        .hover(|s| s.bg(rgb(colors().hover)))
        .focus(|s| s.border_color(rgb(colors().accent)))
        .child(
            div()
                .debug_selector(move || format!("{id}-box"))
                .size(px(15.))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(3.))
                .border_1()
                .border_color(rgb(if checked {
                    palette.accent
                } else {
                    palette.muted
                }))
                .when(checked, |mark| {
                    mark.bg(rgb(palette.accent)).child(
                        icon(Icon::Check)
                            .size(px(12.))
                            .text_color(rgb(palette.on_accent)),
                    )
                }),
        )
        .child(
            div()
                .debug_selector(move || format!("{id}-label"))
                .flex_shrink_0()
                .whitespace_nowrap()
                .child(rustterm::i18n::tr(label)),
        )
}

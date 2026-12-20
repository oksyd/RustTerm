use super::{i18n_key as key, tr, ui};
use gpui::{Div, ScrollHandle, div, prelude::*, px, rgb};

pub(in crate::app) const DESKTOP_SHORTCUTS: &[(&str, &str)] = &[
    (key::SETTINGS_SHORTCUT_RELEASE, "Ctrl+Alt"),
    (key::SETTINGS_SHORTCUT_FOCUS_BAR, "Ctrl+Alt+Home"),
    (key::RDP_SEND_CTRL_ALT_DEL, "Ctrl+Alt+End"),
];

pub(super) fn reference() -> Div {
    let groups = [
        (key::RDP_SHORTCUTS_CONTROL, DESKTOP_SHORTCUTS),
        (
            key::RDP_SHORTCUTS_BAR,
            &[
                (key::RDP_SHORTCUTS_MOVE, "Tab / Shift+Tab"),
                (key::RDP_SHORTCUTS_RETURN, "Esc"),
            ],
        ),
        (
            key::RDP_SHORTCUTS_CLIPBOARD,
            &[
                (key::COMMON_PASTE, "Ctrl+V"),
                (key::RDP_SHORTCUTS_LINUX_COPY, "Ctrl+Shift+C"),
                (key::RDP_SHORTCUTS_LINUX_PASTE, "Ctrl+Shift+V"),
            ],
        ),
    ];
    let colors = ui::colors();
    div()
        .flex()
        .flex_col()
        .flex_shrink_0()
        .px(px(10.))
        .pb_1()
        .gap_2()
        .text_size(px(11.))
        .text_color(rgb(colors.text))
        .children(groups.into_iter().map(|(title, rows)| {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .pt_2()
                .border_t_1()
                .border_color(rgb(colors.border))
                .child(div().text_color(rgb(colors.muted)).child(tr(title)))
                .children(rows.iter().map(|&(label, chord)| {
                    div()
                        .debug_selector(move || format!("rdp-shortcut-{chord}"))
                        .flex()
                        .gap_2()
                        .items_center()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .whitespace_normal()
                                .child(tr(label)),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .rounded(px(3.))
                                .px_1()
                                .py(px(2.))
                                .bg(rgb(colors.input))
                                .child(chord),
                        )
                }))
        }))
}

pub(super) fn scroll(handle: &ScrollHandle, key: &str) -> bool {
    let mut offset = handle.offset();
    let page = handle.bounds().size.height;
    offset.y = match key {
        "up" => offset.y + px(24.),
        "down" => offset.y - px(24.),
        "pageup" => offset.y + page,
        "pagedown" => offset.y - page,
        "home" => px(0.),
        "end" => -handle.max_offset().height,
        _ => return false,
    };
    handle.set_offset(offset);
    true
}

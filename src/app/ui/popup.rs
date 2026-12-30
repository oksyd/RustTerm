use super::{colors, metrics};
use gpui::{
    Bounds, Div, ElementId, KeyDownEvent, Pixels, Point, Size, Stateful, div, point, prelude::*,
    px, rgb,
};

pub const PADDING: f32 = 5.;
pub const GAP: f32 = 4.;

fn consume_press(_: &gpui::MouseDownEvent, window: &mut gpui::Window, cx: &mut gpui::App) {
    window.prevent_default();
    cx.stop_propagation();
}

/// A right click may open the menu for another row. Other presses only dismiss it.
pub fn consume_dismiss_click(
    event: &gpui::MouseDownEvent,
    window: &mut gpui::Window,
    cx: &mut gpui::App,
) {
    if event.button != gpui::MouseButton::Right {
        consume_press(event, window, cx);
    }
}

/// Measure a trigger in window coordinates, including after a resize or dock change.
pub fn measure_button<T: 'static>(
    cx: &gpui::Context<T>,
    record: impl FnOnce(&mut T, Bounds<Pixels>) -> bool + 'static,
) -> gpui::Canvas<()> {
    let entity = cx.entity();
    gpui::canvas(
        move |bounds, window, cx| {
            if entity.update(cx, |this, _| record(this, bounds)) {
                // Layout for this frame already used the previous location.
                window.defer(cx, |window, _| window.refresh());
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .inset_0()
}

pub fn at_button(
    button: Bounds<Pixels>,
    mut requested: Size<Pixels>,
    limits: Bounds<Pixels>,
    align_right: bool,
) -> Bounds<Pixels> {
    let x = if align_right {
        button.right() - requested.width
    } else {
        button.left()
    };
    let below = (button.bottom() + px(GAP)).max(limits.top());
    let above = (button.top() - px(GAP)).min(limits.bottom());
    let down = (limits.bottom() - below).max(px(0.));
    let up = (above - limits.top()).max(px(0.));
    let y = if down < requested.height && up > down {
        requested.height = requested.height.min(up);
        above - requested.height
    } else {
        requested.height = requested.height.min(down);
        below
    };
    fit(point(x, y), requested, limits)
}

/// Return pane-local coordinates. Context menus pass the click separately.
pub fn in_pane(
    button: Option<Bounds<Pixels>>,
    click: Option<Point<Pixels>>,
    pane: Bounds<Pixels>,
    requested: Size<Pixels>,
) -> Bounds<Pixels> {
    let limits = Bounds::new(
        point(px(GAP), px(GAP)),
        gpui::size(
            (pane.size.width - px(2. * GAP)).max(px(0.)),
            (pane.size.height - px(2. * GAP)).max(px(0.)),
        ),
    );
    if let Some(position) = click {
        return fit(position, requested, limits);
    }
    let trigger = button.map_or_else(
        || {
            Bounds::new(
                point(limits.right(), px(super::PANE_HEADER_HEIGHT)),
                gpui::size(px(0.), px(0.)),
            )
        },
        |button| Bounds::new(button.origin - pane.origin, button.size),
    );
    at_button(trigger, requested, limits, true)
}

/// Clamp both size and origin; even a narrow split cannot push a popup outside it.
pub fn fit(
    anchor: Point<Pixels>,
    requested: Size<Pixels>,
    limits: Bounds<Pixels>,
) -> Bounds<Pixels> {
    let size = gpui::size(
        requested.width.min(limits.size.width).max(px(0.)),
        requested.height.min(limits.size.height).max(px(0.)),
    );
    Bounds::new(
        point(
            anchor.x.clamp(
                limits.left(),
                (limits.right() - size.width).max(limits.left()),
            ),
            anchor.y.clamp(
                limits.top(),
                (limits.bottom() - size.height).max(limits.top()),
            ),
        ),
        size,
    )
}

pub fn surface(rendering: super::RenderPolicy, id: impl Into<ElementId>) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_col()
        .min_w_0()
        .py(px(PADDING - 1.))
        .bg(rgb(colors().raised))
        .text_color(rgb(colors().text))
        .text_size(px(metrics::BODY))
        .border_1()
        .border_color(rgb(colors().border))
        .rounded(px(metrics::POPUP_RADIUS))
        .when(rendering.shadows(), |menu| menu.shadow_md())
        .occlude()
        .on_any_mouse_down(consume_press)
        .on_mouse_up(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_up(gpui::MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .on_mouse_up(gpui::MouseButton::Middle, |_, _, cx| cx.stop_propagation())
        .on_scroll(|_, _, cx| cx.stop_propagation())
}

/// Dragging away cancels a click. Only free pointer movement should retarget Enter.
pub fn select_on_hover<T: 'static>(
    cx: &gpui::Context<T>,
    select: impl Fn(&mut T, &mut gpui::Window, &mut gpui::Context<T>) + 'static,
) -> impl Fn(&gpui::MouseMoveEvent, &mut gpui::Window, &mut gpui::App) + 'static {
    cx.listener(move |view, event: &gpui::MouseMoveEvent, window, cx| {
        if event.pressed_button.is_none() {
            select(view, window, cx);
        }
    })
}

pub fn row(id: impl Into<ElementId>, enabled: bool, selected: bool) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(metrics::ROW))
        .flex_shrink_0()
        .px(px(metrics::INSET))
        .flex()
        .items_center()
        .gap(px(metrics::GAP))
        .text_size(px(metrics::BODY))
        .text_color(rgb(if enabled {
            colors().text
        } else {
            colors().faint
        }))
        .when(selected && enabled, |d| d.bg(rgb(colors().selected)))
        .when(enabled, |d| d.cursor_pointer())
        .when(enabled && !selected, |d| {
            d.hover(|s| s.bg(rgb(colors().hover)))
        })
        // A row can become enabled before release. Don't arm a click on a disabled row.
        .when(!enabled, |d| d.capture_any_mouse_down(consume_press))
}

/// A wheel gesture can leave the keyboard selection offscreen. Reveal it and
/// wait for a fresh key press before letting the caller activate the row.
pub fn ensure_selection_visible<T: 'static>(
    scroll: &gpui::ScrollHandle,
    row: usize,
    cx: &mut gpui::Context<T>,
) -> bool {
    let viewport = scroll.bounds();
    if !viewport.is_empty()
        && let Some(bounds) = scroll.bounds_for_item(row).map(|item| item + scroll.offset())
        // A wrapped command or an expanded rule can be taller than the viewport.
        && (super::fully_visible(bounds, viewport)
            || bounds.top() <= viewport.top() && bounds.bottom() >= viewport.bottom())
    {
        return true;
    }
    scroll.scroll_to_item(row);
    cx.notify();
    false
}

/// Scrolling, clicking or switching modifiers interrupts a held activation
/// even if the highlighted row is still visible when the key is released.
pub fn cancel_on_interrupt<T: 'static, E: InteractiveElement>(
    cx: &gpui::Context<T>,
    cancel: fn(&mut T, &gpui::Window),
) -> impl FnOnce(E) -> E {
    move |element| {
        element
            .capture_any_mouse_down(cx.listener(move |view, _, window, _| cancel(view, window)))
            .on_scroll(cx.listener(move |view, _, window, _| cancel(view, window)))
            .on_modifiers_changed(cx.listener(
                move |view, event: &gpui::ModifiersChangedEvent, window, _| {
                    if event.modifiers.modified() {
                        cancel(view, window);
                    }
                },
            ))
    }
}

/// Menu shortcuts must not be interpreted as plain navigation or activation.
pub fn accepts_modifiers(key: &gpui::Keystroke) -> bool {
    !key.modifiers.modified() || (key.key == "tab" && key.modifiers == gpui::Modifiers::shift())
}

/// Single-press actions must not fire from a shortcut or an auto-repeat.
/// Navigation keys may repeat, including Shift+Tab.
pub fn command_key(event: &KeyDownEvent) -> Option<&str> {
    let key = event.keystroke.key.as_str();
    if !accepts_modifiers(&event.keystroke)
        || (event.is_held
            && matches!(
                key,
                "enter" | "return" | "space" | "escape" | "delete" | "f2"
            ))
    {
        return None;
    }
    Some(key)
}

/// Shared navigation for menu variants. Disabled entries never receive activation.
pub fn next_index(event: &KeyDownEvent, current: usize, enabled: &[bool]) -> Option<usize> {
    command_key(event)?;
    navigation_index(&event.keystroke, current, enabled)
}

pub fn navigation_index(
    stroke: &gpui::Keystroke,
    current: usize,
    enabled: &[bool],
) -> Option<usize> {
    let key = stroke.key.as_str();
    let indices: Vec<_> = enabled
        .iter()
        .enumerate()
        .filter_map(|(i, enabled)| enabled.then_some(i))
        .collect();
    match key {
        "home" => indices.first().copied(),
        "end" => indices.last().copied(),
        "up" | "tab" if key == "up" || stroke.modifiers.shift => indices
            .iter()
            .rev()
            .find(|i| **i < current)
            .or(indices.last())
            .copied(),
        "down" | "tab" => indices
            .iter()
            .find(|i| **i > current)
            .or(indices.first())
            .copied(),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(value: &'static str) -> KeyDownEvent {
        KeyDownEvent {
            keystroke: gpui::Keystroke::parse(value).unwrap(),
            is_held: false,
            prefer_character_input: false,
        }
    }

    #[test]
    fn keyboard_navigation_skips_disabled_entries_in_both_directions() {
        let enabled = [false, true, false, true, false];
        for (key_name, current, expected) in [
            ("down", 1, 3),
            ("down", 3, 1),
            ("up", 1, 3),
            ("shift-tab", 3, 1),
            ("tab", 2, 3),
            ("home", 3, 1),
            ("end", 1, 3),
        ] {
            assert_eq!(
                next_index(&key(key_name), current, &enabled),
                Some(expected)
            );
        }
        assert_eq!(next_index(&key("down"), 0, &[false; 3]), None);
        assert_eq!(next_index(&key("home"), 0, &[]), None);
        assert_eq!(next_index(&key("enter"), 1, &enabled), None);
        for shortcut in ["ctrl-end", "ctrl-tab", "alt-up", "shift-down"] {
            assert_eq!(next_index(&key(shortcut), 1, &enabled), None, "{shortcut}");
        }
    }

    #[test]
    fn popups_keep_requested_size_but_shift_away_from_edges() {
        let limits = Bounds::new(point(px(40.), px(80.)), gpui::size(px(300.), px(200.)));
        let requested = gpui::size(px(100.), px(70.));
        let fitted = fit(point(px(320.), px(260.)), requested, limits);
        assert_eq!(fitted.size, requested);
        assert_eq!(fitted.origin, point(px(240.), px(210.)));
        assert_eq!(
            fit(point(px(50.), px(90.)), requested, limits).origin,
            point(px(50.), px(90.))
        );
    }
    #[test]
    fn oversized_popups_and_anchors_fit_small_panes() {
        let limits = Bounds::new(point(px(40.), px(80.)), gpui::size(px(120.), px(75.)));
        for anchor in [point(px(-20.), px(0.)), point(px(900.), px(600.))] {
            assert_eq!(fit(anchor, gpui::size(px(300.), px(200.)), limits), limits);
        }
    }

    #[test]
    fn split_pane_buttons_flip_above_but_context_menus_keep_the_pointer() {
        let pane = Bounds::new(point(px(360.), px(130.)), gpui::size(px(240.), px(180.)));
        let button = Bounds::new(point(px(530.), px(255.)), gpui::size(px(28.), px(28.)));
        let requested = gpui::size(px(160.), px(260.));
        let menu = in_pane(Some(button), None, pane, requested);
        assert_eq!(menu.right(), button.right() - pane.left());
        assert_eq!(menu.bottom(), button.top() - pane.top() - px(GAP));
        assert!(menu.top() >= px(GAP));
        let position = point(px(12.), px(50.));
        let popup = in_pane(
            Some(button),
            Some(position),
            pane,
            gpui::size(px(120.), px(60.)),
        );
        assert_eq!(popup.origin, position);
    }
}

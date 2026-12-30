//! One themed renderer for every existing window.prompt call on every platform.
mod certificate;
mod pve;
mod ssh;
mod trust;
use certificate::CertificateService;
pub(crate) use certificate::CertificateUse;
pub(crate) use pve::pve_certificate_prompt;
pub use ssh::{
    SshHostContext, changed_ssh_host_title, confirm_ssh_host, first_ssh_host_key,
    review_ssh_host_key, tunnel_trust,
};
pub(crate) use trust::{ServerTrust, TrustChoice, TrustOrigin};

use super::{ButtonStyle, colors, metrics, scrollable};
#[cfg(feature = "rdp-enterprise")]
use crate::app::text_input::TextInput;
use gpui::{
    AnyEntity, AnyWeakEntity, AnyWindowHandle, App, AppContext, ClipboardItem, Context, Entity,
    EventEmitter, FocusHandle, Focusable, Global, KeyDownEvent, PromptButton, PromptLevel,
    PromptResponse, Render, ScrollHandle, Window, div, prelude::*, px, rgb, rgba,
};
use rustterm::i18n::{messages as key, tr};
use std::collections::HashMap;

pub fn install(cx: &mut App) {
    install_with_fields(
        Vec::new(),
        #[cfg(feature = "rdp-enterprise")]
        None,
        cx,
    );
}

struct CancelAction {
    view: AnyWeakEntity,
    answer: usize,
    emit: fn(AnyEntity, usize, &mut App),
}

#[derive(Default)]
struct CancelablePrompts(HashMap<AnyWindowHandle, CancelAction>);

impl Global for CancelablePrompts {}

fn current_dialog(window: &Window, cx: &App) -> Option<Entity<Dialog>> {
    let action = cx
        .try_global::<CancelablePrompts>()?
        .0
        .get(&window.window_handle())?;
    action.view.upgrade()?.downcast::<Dialog>().ok()
}

#[cfg(test)]
pub(crate) fn open_detail(window: &Window, cx: &App) -> Option<String> {
    current_dialog(window, cx)?.read(cx).detail.clone()
}

pub(crate) fn register_cancel<V: EventEmitter<PromptResponse> + 'static>(
    view: &Entity<V>,
    cancel: usize,
    window: &Window,
    cx: &mut App,
) {
    let prompts = &mut cx.default_global::<CancelablePrompts>().0;
    prompts.retain(|_, action| action.view.is_upgradable());
    prompts.insert(
        window.window_handle(),
        CancelAction {
            view: view.downgrade().into(),
            answer: cancel,
            emit: |view, index, cx| {
                if let Ok(view) = view.downcast::<V>() {
                    view.update(cx, |_, cx| cx.emit(PromptResponse(index)));
                }
            },
        },
    );
}

/// Close only this window's prompt, using its explicit cancel action.
pub(crate) fn dismiss(window: &Window, cx: &mut App) -> bool {
    let action = cx
        .default_global::<CancelablePrompts>()
        .0
        .remove(&window.window_handle());
    if let Some(action) = action
        && let Some(view) = action.view.upgrade()
    {
        (action.emit)(view, action.answer, cx);
        true
    } else {
        false
    }
}

#[derive(Clone, PartialEq, Eq)]
struct CopyField {
    label: String,
    value: String,
}

fn install_with_fields(
    fields: Vec<CopyField>,
    #[cfg(feature = "rdp-enterprise")] pin: Option<Entity<TextInput>>,
    cx: &mut App,
) {
    cx.set_prompt_builder(move |level, message, detail, actions, handle, window, cx| {
        let explicit_cancel = cancel_index(actions);
        let cancel = explicit_cancel.or_else(|| (actions.len() == 1).then_some(0));
        let prompt = cx.new(|cx| Dialog {
            level,
            message: message.into(),
            detail: detail.map(str::to_owned),
            actions: actions.to_vec(),
            selected: fields.len() + cancel.unwrap_or(0),
            fields: fields.clone(),
            #[cfg(feature = "rdp-enterprise")]
            pin: pin.clone(),
            copied: None,
            cancel,
            focus: cx.focus_handle(),
            scroll: ScrollHandle::new(),
        });
        if let Some(index) = explicit_cancel {
            register_cancel(&prompt, index, window, cx);
        } else {
            cx.default_global::<CancelablePrompts>()
                .0
                .remove(&window.window_handle());
        }
        handle.with_view(prompt, window, cx)
    });
}

fn confirm_with_fields(
    title: &str,
    detail: &str,
    fields: Vec<CopyField>,
    confirm: &'static str,
    window: &mut Window,
    cx: &mut App,
) -> impl Future<Output = bool> + use<> {
    let answer = prompt_with_fields(
        PromptLevel::Critical,
        title,
        detail,
        fields,
        &[
            PromptButton::cancel(tr(key::COMMON_CANCEL)),
            PromptButton::new(tr(confirm)),
        ],
        window,
        cx,
    );
    async move { answer.await == Some(1) }
}

fn transfer_fields(error: Option<&str>) -> (PromptLevel, Vec<CopyField>) {
    let level = if error.is_some() {
        PromptLevel::Warning
    } else {
        PromptLevel::Info
    };
    let fields = error
        .filter(|text| !text.is_empty())
        .map(|text| CopyField {
            label: tr(key::COMMON_ERROR_DETAILS).to_owned(),
            value: text.to_owned(),
        })
        .into_iter()
        .collect();
    (level, fields)
}

pub(crate) fn transfer_details(
    title: &str,
    detail: &str,
    error: Option<&str>,
    window: &mut Window,
    cx: &mut App,
) -> impl Future<Output = Option<usize>> + use<> {
    let (level, fields) = transfer_fields(error);
    prompt_with_fields(
        level,
        title,
        detail,
        fields,
        &[PromptButton::cancel(tr(key::COMMON_CLOSE))],
        window,
        cx,
    )
}

/// Only the dialog that opened for this transfer may receive subsequent updates.
pub(crate) struct TransferDialog(gpui::WeakEntity<Dialog>);

impl TransferDialog {
    pub(crate) fn open(
        title: &str,
        detail: &str,
        error: Option<&str>,
        window: &mut Window,
        cx: &mut App,
    ) -> (impl Future<Output = Option<usize>> + use<>, Option<Self>) {
        let answer = transfer_details(title, detail, error, window, cx);
        let dialog = current_dialog(window, cx).map(|view| Self(view.downgrade()));
        (answer, dialog)
    }

    pub(crate) fn update(&self, detail: String, error: Option<&str>, cx: &mut App) {
        let _ = self.0.update(cx, |dialog, cx| {
            let (level, fields) = transfer_fields(error);
            if dialog.fields == fields
                && dialog.detail.as_ref() == Some(&detail)
                && dialog.level == level
            {
                return;
            }
            dialog.detail = Some(detail);
            dialog.level = level;
            if dialog.fields != fields {
                // If a failure adds a copy button, Enter must still mean Close.
                dialog.selected = fields.len();
                dialog.fields = fields;
                dialog.copied = None;
            }
            cx.notify();
        });
    }

    pub(crate) fn close(&self, cx: &mut App) {
        let _ = self.0.update(cx, |_, cx| cx.emit(PromptResponse(0)));
    }
}

fn prompt_with_fields(
    level: PromptLevel,
    title: &str,
    detail: &str,
    fields: Vec<CopyField>,
    actions: &[PromptButton],
    window: &mut Window,
    cx: &mut App,
) -> impl Future<Output = Option<usize>> + use<> {
    // GPUI constructs the view synchronously. Only this prompt owns the copyable fields.
    install_with_fields(
        fields,
        #[cfg(feature = "rdp-enterprise")]
        None,
        cx,
    );
    let answer = window.prompt(level, title, Some(detail), actions, cx);
    install(cx);
    async move { answer.await.ok() }
}

#[cfg(feature = "rdp-enterprise")]
pub(crate) fn security_key(
    rp: &str,
    action: rustterm::rdp::SecurityKeyUse,
    mut answer: tokio::sync::oneshot::Sender<Option<rustterm::config::Secret>>,
    window: &mut Window,
    cx: &mut App,
) {
    use rustterm::{config::Secret, rdp::SecurityKeyUse};
    let handle = window.window_handle();
    if answer.is_closed()
        || cx
            .default_global::<CancelablePrompts>()
            .0
            .get(&handle)
            .is_some_and(|a| a.view.is_upgradable())
    {
        return;
    }
    let (title, detail) = match action {
        SecurityKeyUse::Register => (key::RDP_KEY_REGISTER, key::RDP_KEY_USE),
        SecurityKeyUse::Sign => (key::RDP_KEY_SIGN, key::RDP_KEY_USE),
        SecurityKeyUse::List => (key::RDP_KEY_LIST, key::RDP_KEY_LIST_HELP),
        SecurityKeyUse::Pin => (key::RDP_KEY_PIN, key::RDP_KEY_PIN_HELP),
    };
    let pin = (action == SecurityKeyUse::Pin).then(|| cx.new(|cx| TextInput::new("", true, cx)));
    install_with_fields(Vec::new(), pin.clone(), cx);
    let response = window.prompt(
        PromptLevel::Warning,
        &rustterm::trf!(title, site = rp),
        Some(tr(detail)),
        &[
            PromptButton::cancel(tr(key::COMMON_CANCEL)),
            PromptButton::new(tr(key::COMMON_CONTINUE)),
        ],
        cx,
    );
    install(cx);
    let prompt = cx
        .default_global::<CancelablePrompts>()
        .0
        .get(&handle)
        .map(|a| a.view.clone());
    window
        .spawn(cx, async move |cx| {
            let accepted = tokio::select! {
                _=answer.closed()=>{
                    let _=cx.update(|window,cx|{
                        if prompt.as_ref().is_some_and(|p|p.is_upgradable()){
                            dismiss(window,cx);
                        }
                    });
                    return;
                },
                result=response=>result==Ok(1),
            };
            let secret = cx
                .update(|_, cx| {
                    let secret = pin.map(|input| {
                        input.update(cx, |input, cx| {
                            let value = Secret::new(input.value().into());
                            input.clear(cx);
                            value
                        })
                    });
                    if !accepted || secret.as_ref().is_some_and(|s| s.expose().is_empty()) {
                        return None;
                    }
                    Some(secret.unwrap_or_else(|| Secret::new(String::new())))
                })
                .ok()
                .flatten();
            let _ = answer.send(secret);
        })
        .detach();
}

fn cancel_index(actions: &[PromptButton]) -> Option<usize> {
    actions.iter().position(|action| {
        matches!(action, PromptButton::Cancel(_))
            || [
                key::COMMON_CANCEL,
                key::WORKSPACE_KEEP_EDITING,
                key::WORKSPACE_GO_BACK,
            ]
            .iter()
            .any(|label| action.label().as_ref() == tr(label))
    })
}

fn dangerous(label: &str) -> bool {
    [
        key::WORKSPACE_END_AND_CLOSE,
        key::WORKSPACE_CLOSE_ALL_TARGETS,
        key::WORKSPACE_QUIT,
        key::WORKSPACE_QUIT_ANYWAY,
        key::WORKSPACE_DISCARD_CHANGES,
        key::SFTP_CANCEL_ALL,
        key::COMMON_DELETE,
    ]
    .iter()
    .any(|key| label == tr(key))
}

struct Dialog {
    level: PromptLevel,
    message: String,
    detail: Option<String>,
    fields: Vec<CopyField>,
    #[cfg(feature = "rdp-enterprise")]
    pin: Option<Entity<TextInput>>,
    copied: Option<usize>,
    actions: Vec<PromptButton>,
    selected: usize,
    cancel: Option<usize>,
    focus: FocusHandle,
    scroll: ScrollHandle,
}

// Only use Home and End for scrolling when the body has no list selection.
pub(in crate::app) fn scroll_details(scroll: &ScrollHandle, event: &KeyDownEvent) -> bool {
    match super::popup::command_key(event) {
        Some("home") => scroll.set_offset(Default::default()),
        Some("end") => scroll.set_offset(-scroll.max_offset()),
        Some(key) => return page_body(scroll, key),
        None => return false,
    }
    true
}

pub(in crate::app) fn page_body(scroll: &ScrollHandle, key: &str) -> bool {
    let height = scroll.bounds().size.height;
    // Leave one row in view for continuity, even when the footer wraps.
    let page = (height - px(metrics::ROW)).max(height / 2.);
    let delta = match key {
        "pageup" | "page-up" => page,
        "pagedown" | "page-down" => -page,
        _ => return false,
    };
    let mut offset = scroll.offset();
    offset.y = (offset.y + delta).clamp(-scroll.max_offset().y, px(0.));
    scroll.set_offset(offset);
    true
}

impl Dialog {
    fn copy_field(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(field) = self.fields.get(index) {
            crate::app::clipboard::write(cx, ClipboardItem::new_string(field.value.clone()));
            self.copied = Some(index);
            cx.notify();
        }
    }

    fn choose(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.fields.len() {
            self.selected = index;
            self.copy_field(index, cx);
        } else {
            cx.emit(PromptResponse(index - self.fields.len()));
        }
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(feature = "rdp-enterprise")]
        if let Some(pin) = &self.pin
            && pin.read(cx).focus_handle().is_focused(window)
        {
            match event.keystroke.key.as_str() {
                "enter" | "return" if !pin.read(cx).is_composing() => {
                    window.prevent_default();
                    cx.stop_propagation();
                    if super::popup::command_key(event).is_some()
                        && !pin.read(cx).value().is_empty()
                    {
                        cx.emit(PromptResponse(1));
                    }
                    return;
                }
                "escape" => {}
                _ => return,
            }
        }
        // No keystroke from a confirmation can reach a terminal beneath it.
        window.prevent_default();
        cx.stop_propagation();
        if !event.is_held
            && crate::app::clipboard::copy_shortcut(
                &event.keystroke,
                event.keystroke.modifiers == gpui::Modifiers::secondary_key(cx),
            )
        {
            // With several fields, only an explicitly selected row can be copied.
            self.copy_field(
                if self.fields.len() == 1 {
                    0
                } else {
                    self.selected
                },
                cx,
            );
            return;
        }
        let Some(key) = super::popup::command_key(event) else {
            return;
        };
        let count = self.fields.len() + self.actions.len();
        if count == 0 {
            return;
        }
        match key {
            "escape" => {
                if let Some(index) = self.cancel {
                    cx.emit(PromptResponse(index));
                }
            }
            "enter" | "return" | "space" => self.choose(self.selected, cx),
            "left" | "up" | "tab"
                if event.keystroke.key != "tab" || event.keystroke.modifiers.shift =>
            {
                self.selected = (self.selected + count - 1) % count;
            }
            "right" | "down" | "tab" => self.selected = (self.selected + 1) % count,
            "home" => self.selected = 0,
            "end" => self.selected = count - 1,
            _ if page_body(&self.scroll, key) => return cx.notify(),
            _ => return,
        }
        // The copyable rows end the scrollable body. Actions stay in the footer.
        if self.selected < self.fields.len()
            && let Some(start) = self.scroll.children_count().checked_sub(self.fields.len())
        {
            self.scroll.scroll_to_item(start + self.selected);
        }
        cx.notify();
    }
}

impl Render for Dialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let viewport = window.viewport_size();
        let width = (f32::from(viewport.width) - 32.).clamp(1., 540.);
        let height = (f32::from(viewport.height) - 32.).max(1.);
        let stacked = width < 420. || self.actions.len() > 3;
        let footer_height = if stacked {
            self.actions.len() as f32 * 40. + 32.
        } else {
            64.
        };
        let mut body = div()
            .id("prompt-body")
            .min_w_0()
            .min_h_0()
            .max_h(px((height - footer_height).max(40.)))
            .overflow_y_scroll()
            .map(super::preserve_scroll_axes)
            .track_scroll(&self.scroll)
            .p(px(20.))
            .flex()
            .flex_col()
            .gap(px(metrics::INSET))
            .child(
                div()
                    .min_w_0()
                    .w_full()
                    .whitespace_normal()
                    .text_size(px(metrics::HEADING))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(self.message.clone()),
            )
            .when_some(self.detail.clone(), |body, detail| {
                body.child(
                    div()
                        .min_w_0()
                        .w_full()
                        .whitespace_normal()
                        .text_color(rgb(colors().muted))
                        .child(detail),
                )
            });
        #[cfg(feature = "rdp-enterprise")]
        if let Some(input) = &self.pin {
            body = body.child(input.clone());
        }
        for (index, field) in self.fields.iter().enumerate() {
            body = body.child(
                div()
                    .min_w_0()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_color(rgb(colors().muted))
                                    .child(field.label.clone()),
                            )
                            .child(
                                div()
                                    .whitespace_normal()
                                    .font_family(super::MONOSPACE_FONT)
                                    .text_size(px(12.))
                                    .child(field.value.clone()),
                            ),
                    )
                    .child(
                        super::icon_button(
                            ("prompt-copy", index),
                            if self.copied == Some(index) {
                                super::Icon::Check
                            } else {
                                super::Icon::Copy
                            },
                            key::COMMON_COPY,
                        )
                        .debug_selector(move || format!("prompt-copy-{index}"))
                        .when(self.selected == index, |button| {
                            button.border_1().border_color(rgb(colors().accent))
                        })
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                window.prevent_default();
                                cx.stop_propagation();
                                this.choose(index, cx);
                            },
                        )),
                    ),
            );
        }
        let mut actions = div()
            // Disarm held buttons when the window loses focus.
            .id(("prompt-actions", usize::from(window.is_window_active())))
            .flex()
            .gap(px(metrics::GAP))
            .p(px(metrics::SECTION))
            .flex_shrink_0()
            .border_t_1()
            .border_color(rgb(colors().border))
            .when(stacked, |d| d.flex_col())
            .when(!stacked, |d| d.justify_end());
        for (index, action) in self.actions.iter().enumerate() {
            let style = if Some(index) == self.cancel {
                ButtonStyle::Neutral
            } else if dangerous(action.label()) || self.level == PromptLevel::Critical {
                ButtonStyle::Danger
            } else {
                ButtonStyle::Primary
            };
            let (background, foreground) = match style {
                ButtonStyle::Neutral => (colors().hover, colors().text),
                ButtonStyle::Primary => (colors().accent, colors().on_accent),
                ButtonStyle::Danger => (colors().danger_bg, colors().danger),
            };
            actions = actions.child(
                div()
                    .id(("prompt-answer", index))
                    .debug_selector(move || format!("prompt-answer-{index}"))
                    .min_h(px(32.))
                    .min_w(px(88.))
                    .max_w_full()
                    .px(px(metrics::INSET))
                    .py(px(6.))
                    .rounded(px(metrics::RADIUS))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .border_1()
                    .border_color(if self.selected == self.fields.len() + index {
                        rgb(style.focus_border(colors()))
                    } else {
                        rgba(0)
                    })
                    .bg(rgb(background))
                    .text_color(rgb(foreground))
                    .whitespace_normal()
                    .hover(|s| s.border_color(rgb(style.focus_border(colors()))))
                    .child(action.label().clone())
                    .on_click(super::first_click(cx, move |_, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                        cx.emit(PromptResponse(index));
                    })),
            );
        }
        let root = div()
            .id("application-prompt")
            .size_full()
            .occlude()
            .bg(rgba(0x00000070))
            .flex()
            .items_center()
            .justify_center()
            .p(px(16.))
            .text_size(px(metrics::BODY))
            .text_color(rgb(colors().text))
            .track_focus(&self.focus)
            .capture_key_down(super::root_key_listener(cx, Self::key_down))
            .capture_key_up(|_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            })
            .on_any_mouse_down(|_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            })
            .on_mouse_up(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_up(gpui::MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_mouse_up(gpui::MouseButton::Middle, |_, _, cx| cx.stop_propagation())
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .child(
                super::dialog_surface(super::RenderPolicy::for_window(window, cx))
                    .w(px(width))
                    .max_h(px(height))
                    .child(scrollable(body, Some(self.scroll.clone())))
                    .child(actions),
            );
        #[cfg(feature = "rdp-enterprise")]
        let root = root.children(TextInput::prompt_menu(self.pin.iter(), window, cx));
        root
    }
}
impl EventEmitter<PromptResponse> for Dialog {}
impl Focusable for Dialog {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        #[cfg(feature = "rdp-enterprise")]
        if let Some(pin) = &self.pin {
            return pin.read(_cx).focus_handle();
        }
        self.focus.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::FutureExt;

    #[gpui::test]
    #[cfg(feature = "rdp-enterprise")]
    fn passkey_requests_default_to_deny_and_dismiss_when_the_remote_request_is_cancelled(
        app: &mut gpui::TestAppContext,
    ) {
        use rustterm::rdp::SecurityKeyUse;
        let cx = app.add_empty_window();
        let (answer, mut result) = tokio::sync::oneshot::channel();
        cx.update(|window, cx| {
            window.activate_window();
            install(cx);
            security_key("example.org", SecurityKeyUse::List, answer, window, cx);
        });
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(result.try_recv().unwrap().is_none());
        let (answer, result) = tokio::sync::oneshot::channel();
        cx.update(|window, cx| {
            security_key("example.org", SecurityKeyUse::Pin, answer, window, cx)
        });
        drop(result);
        cx.run_until_parked();
        assert!(!cx.update(|window, cx| dismiss(window, cx)));
        let (answer, mut result) = tokio::sync::oneshot::channel();
        cx.update(|window, cx| {
            security_key("example.org", SecurityKeyUse::Pin, answer, window, cx)
        });
        cx.run_until_parked();
        cx.simulate_input("1234");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(result.try_recv().unwrap().unwrap().expose(), "1234");
    }

    #[gpui::test]
    fn paging_a_compact_confirmation_never_skips_lines(app: &mut gpui::TestAppContext) {
        let cx = app.add_empty_window();
        cx.simulate_resize(gpui::size(px(340.), px(234.)));
        let answer = cx.update(|window, cx| {
            install(cx);
            window.prompt(
                PromptLevel::Warning,
                "Review files",
                Some(&"Selected document\n".repeat(60)),
                &[PromptButton::new("Replace"), PromptButton::cancel("Cancel")],
                cx,
            )
        });
        cx.run_until_parked();
        let scroll =
            cx.update(|window, cx| current_dialog(window, cx).unwrap().read(cx).scroll.clone());
        let visible = scroll.bounds().size.height;
        assert!(visible > px(0.) && scroll.max_offset().y > visible);
        cx.simulate_keystrokes("pagedown");
        cx.run_until_parked();
        let step = -scroll.offset().y;
        assert!(
            step > px(0.) && step <= visible,
            "moved {step:?} in {visible:?}"
        );
        cx.simulate_keystrokes("pageup");
        cx.run_until_parked();
        assert_eq!(scroll.offset().y, px(0.));
        cx.simulate_keystrokes("enter");
        assert_eq!(answer.now_or_never(), Some(Ok(1)));
    }

    #[gpui::test]
    fn overwrite_needs_a_fresh_unmodified_confirmation(app: &mut gpui::TestAppContext) {
        let cx = app.add_empty_window();
        for (key, held) in [
            ("ctrl-enter", false),
            ("alt-space", false),
            ("enter", true),
            ("space", true),
        ] {
            let mut answer = cx.update(|window, cx| {
                install(cx);
                window.prompt(
                    PromptLevel::Warning,
                    tr(key::SFTP_OVERWRITE_EXISTING_LOCAL_FILE),
                    None,
                    &[PromptButton::new("Replace"), PromptButton::cancel("Cancel")],
                    cx,
                )
            });
            cx.run_until_parked();
            cx.simulate_keystrokes("shift-tab");
            cx.simulate_event(KeyDownEvent {
                keystroke: gpui::Keystroke::parse(key).unwrap(),
                is_held: held,
                prefer_character_input: false,
            });
            cx.run_until_parked();
            assert!((&mut answer).now_or_never().is_none(), "{key} held={held}");
            cx.simulate_keystrokes("enter");
            assert_eq!(answer.now_or_never(), Some(Ok(0)));
        }
    }

    #[gpui::test]
    fn locking_cancels_an_overwrite_confirmation_without_activating_a_lone_ok_action(
        app: &mut gpui::TestAppContext,
    ) {
        let cx = app.add_empty_window();
        let overwrite = cx.update(|window, cx| {
            install(cx);
            window.prompt(
                PromptLevel::Warning,
                tr(key::SFTP_OVERWRITE_EXISTING_LOCAL_FILE),
                None,
                &[PromptButton::new("Replace"), PromptButton::cancel("Cancel")],
                cx,
            )
        });
        assert!(cx.update(|window, cx| dismiss(window, cx)));
        cx.run_until_parked();
        assert_eq!(overwrite.now_or_never(), Some(Ok(1)));
        let ok = cx.update(|window, cx| {
            window.prompt(
                PromptLevel::Info,
                "Continue",
                None,
                &[PromptButton::ok("Continue")],
                cx,
            )
        });
        assert!(!cx.update(|window, cx| dismiss(window, cx)));
        assert!(ok.now_or_never().is_none());
        cx.simulate_keystrokes("enter");
    }
    #[gpui::test]
    fn failure_keeps_close_selected_and_does_not_affect_the_next_transfer(
        app: &mut gpui::TestAppContext,
    ) {
        let cx = app.add_empty_window();
        let (answer, dialog) =
            cx.update(|w, cx| TransferDialog::open("Files", "Running", None, w, cx));
        let dialog = dialog.unwrap();
        cx.update(|_, cx| dialog.update("Failed".into(), Some("disk full"), cx));
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(answer.now_or_never(), Some(Some(0)));

        let next = cx.update(|w, cx| transfer_details("Files", "Next", None, w, cx));
        cx.update(|_, cx| {
            dialog.update("Late".into(), None, cx);
            dialog.close(cx);
        });
        cx.run_until_parked();
        assert_eq!(
            cx.update(|w, cx| open_detail(w, cx)).as_deref(),
            Some("Next")
        );
        cx.simulate_keystrokes("escape");
        assert_eq!(next.now_or_never(), Some(Some(0)));
    }

    #[gpui::test]
    fn copy_shortcut_copies_only_the_error_and_keeps_close_selected(
        app: &mut gpui::TestAppContext,
    ) {
        let cx = app.add_empty_window();
        for key in ["ctrl-c", "ctrl-insert"] {
            let answer = cx.update(|window, cx| {
                window.activate_window();
                transfer_details("Transfer failed", "private/path", Some(key), window, cx)
            });
            cx.run_until_parked();
            cx.simulate_keystrokes(key);
            cx.run_until_parked();
            assert_eq!(
                cx.read_from_clipboard()
                    .and_then(|item| item.text())
                    .as_deref(),
                Some(key)
            );
            cx.simulate_keystrokes("enter");
            assert_eq!(answer.now_or_never(), Some(Some(0)));
        }
    }

    #[gpui::test]
    fn copying_error_details_keeps_the_dialog_open_and_omits_context(
        app: &mut gpui::TestAppContext,
    ) {
        let cx = app.add_empty_window();
        let answer = cx.update(|window, cx| {
            transfer_details(
                "Transfer failed",
                "local/download.csv",
                Some("permission denied"),
                window,
                cx,
            )
        });
        let mut answer = std::pin::pin!(answer);
        cx.run_until_parked();
        cx.simulate_keystrokes("home enter");
        assert!(answer.as_mut().now_or_never().is_none());
        cx.update(|_, cx| {
            assert_eq!(
                cx.read_from_clipboard()
                    .and_then(|item| item.text())
                    .as_deref(),
                Some("permission denied")
            )
        });
        cx.simulate_keystrokes("escape");
        assert_eq!(answer.now_or_never(), Some(Some(0)));
    }

    #[test]
    fn cancel_is_found_by_intent_even_when_not_the_first_answer() {
        let actions = [PromptButton::new("Save"), PromptButton::cancel("取消")];
        assert_eq!(cancel_index(&actions), Some(1));
        assert_eq!(cancel_index(&[PromptButton::ok("Close")]), None);
        assert_eq!(cancel_index(&[]), None);
    }
}

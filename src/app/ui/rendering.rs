use gpui::{AnyWindowHandle, App, Global, Window, WindowId};
use std::collections::HashSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RenderPolicy {
    Standard,
    Software,
}

// Only the exceptional windows need an entry. Components that move between
// windows or outlive a settings form always consult their current host.
#[derive(Default)]
struct SoftwareWindows(HashSet<WindowId>);
impl Global for SoftwareWindows {}

impl RenderPolicy {
    // Query the adapter once at window creation. An unknown adapter keeps
    // standard rendering, including on virtual machines with accelerated GPUs.
    pub fn install(window: &Window, cx: &mut App) {
        if window
            .gpu_specs()
            .is_some_and(|gpu| gpu.is_software_emulated)
        {
            Self::mark_software(window, cx);
        }
    }

    pub fn mark_software(window: &Window, cx: &mut App) {
        if !cx.has_global::<SoftwareWindows>() {
            cx.on_window_closed(|cx| {
                let open = cx.windows();
                cx.global_mut::<SoftwareWindows>()
                    .0
                    .retain(|id| open.iter().any(|handle| handle.window_id() == *id));
            })
            .detach();
        }
        cx.default_global::<SoftwareWindows>()
            .0
            .insert(window.window_handle().window_id());
    }

    pub fn for_window(window: &Window, cx: &App) -> Self {
        Self::for_handle(window.window_handle(), cx)
    }

    pub fn for_handle(handle: AnyWindowHandle, cx: &App) -> Self {
        if cx
            .try_global::<SoftwareWindows>()
            .is_some_and(|windows| windows.0.contains(&handle.window_id()))
        {
            Self::Software
        } else {
            Self::Standard
        }
    }

    pub fn shadows(self) -> bool {
        self == Self::Standard
    }

    pub fn animations(self) -> bool {
        self == Self::Standard
    }

    pub fn avoid_overdraw(self) -> bool {
        self == Self::Software
    }
}

#[cfg(test)]
mod tests {
    use super::RenderPolicy;
    use crate::app::ui;
    use gpui::prelude::*;

    #[gpui::test]
    fn menus_and_dialogs_respect_their_own_windows_renderer(app: &mut gpui::TestAppContext) {
        for software in [true, false] {
            app.add_empty_window().update(|window, cx| {
                if software {
                    RenderPolicy::mark_software(window, cx);
                }
                let policy = RenderPolicy::for_window(window, cx);
                let mut dialog = ui::dialog_surface(policy);
                let mut popup = ui::popup::surface(policy, "sample-menu");
                for style in [dialog.style(), popup.style()] {
                    assert!(style.border_color.is_some());
                    assert_eq!(style.box_shadow.is_some(), !software);
                }
            });
        }
    }

    #[gpui::test]
    fn closing_a_window_only_forgets_that_windows_policy(app: &mut gpui::TestAppContext) {
        let software_window = |app: &mut gpui::TestAppContext| {
            app.add_empty_window().update(|window, cx| {
                RenderPolicy::mark_software(window, cx);
                window.window_handle()
            })
        };
        let first = software_window(app);
        let second = software_window(app);
        first
            .update(app, |_, window, _| window.remove_window())
            .unwrap();
        app.update(|cx| {
            assert_eq!(RenderPolicy::for_handle(first, cx), RenderPolicy::Standard);
            assert_eq!(RenderPolicy::for_handle(second, cx), RenderPolicy::Software);
        });
    }
}

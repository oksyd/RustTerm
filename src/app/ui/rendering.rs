use gpui::{AnyWindowHandle, App, Global, PowerMode, Window, WindowId};
use std::{collections::HashSet, time::Duration};

pub(crate) fn power_saving(cx: &App) -> bool {
    cx.power_mode() == PowerMode::LowPower
}

/// Pace work done *before* GPUI presents a frame. Read the current host on
/// demand so a tab can cross monitors or windows without carrying a stale rate.
pub(crate) fn frame_interval(window: &Window, cx: &App) -> Duration {
    presentation_interval(
        window.refresh_interval(cx),
        window.is_window_active(),
        power_saving(cx),
    )
}

pub(crate) fn presentation_interval(
    display: Option<Duration>,
    active: bool,
    saving: bool,
) -> Duration {
    let interval = display
        .filter(|d| !d.is_zero())
        .unwrap_or(Duration::from_secs(1) / 60);
    // Match GPUI's 30 Hz inactive and low-power limits. If both apply,
    // background progress only needs half as many updates.
    match (active, saving) {
        (true, false) => interval,
        (false, true) => interval.max(Duration::from_secs(1) / 15),
        _ => interval.max(Duration::from_secs(1) / 30),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RenderPolicy {
    Standard,
    LowPower,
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
        // A refresh-rate change alone does not cause a bounds or DPI event.
        window
            .observe_window_display(|window, _| window.refresh())
            .detach();
        if window
            .gpu_specs()
            .is_some_and(|gpu| gpu.is_software_emulated)
        {
            Self::mark_software(window, cx);
        }
    }

    pub fn mark_software(window: &Window, cx: &mut App) {
        if !cx.has_global::<SoftwareWindows>() {
            cx.on_window_closed(|cx, id| {
                cx.global_mut::<SoftwareWindows>().0.remove(&id);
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
        } else if power_saving(cx) {
            Self::LowPower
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
    use std::time::Duration;

    #[derive(Default)]
    struct DisplayProbe(Option<Duration>);

    impl Render for DisplayProbe {
        fn render(
            &mut self,
            window: &mut gpui::Window,
            cx: &mut Context<Self>,
        ) -> impl IntoElement {
            self.0 = Some(super::frame_interval(window, cx));
            gpui::div()
        }
    }

    #[test]
    fn saving_power_limits_background_work_without_replacing_slower_displays() {
        use super::presentation_interval;
        let hz = |rate| Duration::from_secs(1) / rate;
        for display in [None, Some(Duration::ZERO)] {
            assert_eq!(presentation_interval(display, true, false), hz(60));
        }
        for (active, saving, rate) in [
            (true, false, 144),
            (true, true, 30),
            (false, false, 30),
            (false, true, 15),
        ] {
            assert_eq!(
                presentation_interval(Some(hz(144)), active, saving),
                hz(rate)
            );
            assert_eq!(presentation_interval(Some(hz(12)), active, saving), hz(12));
        }
        assert!(!RenderPolicy::LowPower.animations());
        assert!(!RenderPolicy::LowPower.shadows());
        assert!(!RenderPolicy::LowPower.avoid_overdraw());
    }

    #[gpui::test]
    fn refresh_only_change_redraws_the_window_without_a_resize(app: &mut gpui::TestAppContext) {
        let (probe, cx) = app.add_window_view(|window, cx| {
            RenderPolicy::install(window, cx);
            DisplayProbe::default()
        });
        let id = cx.update(|window, cx| {
            window.activate_window();
            window.display(cx).unwrap().id()
        });
        for hz in [120, 144, 60] {
            let interval = Duration::from_secs(1) / hz;
            cx.simulate_display_refresh_interval_change(id, Some(interval));
            cx.run_until_parked();
            assert_eq!(probe.read_with(cx, |probe, _| probe.0), Some(interval));
        }
    }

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

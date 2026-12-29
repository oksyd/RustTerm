//! Render real, deterministic panes without a display server or remote desktop.
use crate::app::{
    interaction::WindowState,
    rdp_view::{RdpLaunch, RdpView, SessionAudio},
    terminal_view::TerminalView,
};
use anyhow::Result;
use gpui::{AnyWindowHandle, AppContext, HeadlessAppContext, px, size};
use gpui_renderer_wgpu::{CosmicTextSystem, WgpuHeadlessRenderer};
use image::RgbaImage;
use rustterm::config::{AppPaths, AppTheme, RdpConfig, RdpViewState, Secret, Settings};
use std::{ops::Range, sync::Arc};

fn headless() -> HeadlessAppContext {
    let app = HeadlessAppContext::with_platform(
        Arc::new(CosmicTextSystem::new("DejaVu Sans")),
        Arc::new(super::Assets),
        || Ok(Some(Box::new(WgpuHeadlessRenderer::new()?))),
    );
    app.allow_parking();
    app
}

fn capture(app: &mut HeadlessAppContext, window: AnyWindowHandle) -> Result<RgbaImage> {
    app.run_until_parked();
    app.update_window(window, |_, window, cx| window.draw(cx).clear(cx))?;
    app.capture_screenshot(window)
}

// Check physical pixels at 2x, allowing for font hinting and antialiasing.
fn ink(image: &RgbaImage, x: Range<u32>, y: Range<u32>) -> usize {
    let background = image.get_pixel(x.start, y.start);
    y.map(|row| {
        x.clone()
            .filter(|&col| {
                let pixel = image.get_pixel(col, row);
                pixel[1].abs_diff(background[1]) > 60
            })
            .count()
    })
    .sum()
}

#[test]
#[ignore = "requires a Vulkan adapter and DejaVu fonts"]
fn narrow_terminal_keeps_search_controls_clear_of_output() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let paths = AppPaths::discover(Some(dir.path().into()))?;
    let (_server, _, [session]) = crate::app::test_ssh::with_output(dir.path(), "READY\r\n");
    let mut app = headless();
    let pane = app.open_window(size(px(360.), px(200.)), |window, cx| {
        super::set_theme(AppTheme::Dark, cx);
        cx.new(|cx| {
            TerminalView::new(
                0,
                "Build".into(),
                Ok(session),
                &Settings::default(),
                WindowState::new(window, &paths),
                window,
                cx,
            )
        })
    })?;
    pane.update(&mut app, |view, window, cx| {
        window.activate_window();
        view.open_search(window, cx);
    })?;
    let image = capture(&mut app, pane.into())?;
    assert_eq!(image.dimensions(), (720, 400));
    assert!(ink(&image, 24..350, 84..118) > 150, "search prompt");
    // The compact bar has a 2px inset and four adjacent 24px controls at 2x.
    for (slot, name) in ["close", "next", "previous", "case"]
        .into_iter()
        .enumerate()
    {
        let center =
            image.width() - 4 - (slot as u32 * 2 + 1) * super::metrics::CONTROL_COMPACT as u32;
        let pixels = ink(&image, center - 21..center + 21, 80..122);
        assert!(
            pixels > 22,
            "{name} at {center} has only {pixels} visible pixels"
        );
    }
    assert_eq!(ink(&image, 0..720, 133..148), 0, "output overlaps search");
    assert!(ink(&image, 236..341, 150..184) > 120, "first output line");
    Ok(())
}

#[test]
#[ignore = "requires a Vulkan adapter and DejaVu fonts"]
fn fullscreen_desktop_shows_pinned_toolbar_above_the_frame() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let paths = AppPaths::discover(Some(dir.path().into()))?;
    let launch = RdpLaunch {
        reconnect: None,
        ssh: None,
        config: RdpConfig {
            host: "127.0.0.1".into(),
            username: "test".into(),
            ..Default::default()
        },
        secret: Secret::new(String::new()).into(),
        view: Some(RdpViewState {
            mode: rustterm::config::RdpViewMode::Dynamic,
            toolbar_pinned: true,
            ..Default::default()
        }),
    };
    let mut app = headless();
    let pane = app.open_window(size(px(640.), px(238.)), |window, cx| {
        super::set_theme(AppTheme::Light, cx);
        window.toggle_fullscreen();
        cx.new(|cx| {
            let mut view = RdpView::new(
                0,
                "Desktop".into(),
                launch,
                SessionAudio::default(),
                WindowState::new(window, &paths),
                window,
                cx,
            );
            view.simulate_desktop()(1, 255);
            view.set_visible(true, cx);
            view
        })
    })?;
    let image = capture(&mut app, pane.into())?;
    assert_eq!(image.dimensions(), (1280, 476));
    pane.update(&mut app, |view, _, cx| view.disconnect_if_running(cx))?;
    let disconnected = capture(&mut app, pane.into())?;
    for frame in [&image, &disconnected] {
        for (name, center) in [
            ("pin", 286),
            ("more", 856),
            ("minimize", 938),
            ("restore", 994),
        ] {
            assert!(ink(frame, center - 22..center + 22, 12..58) > 22, "{name}");
        }
        assert!(ink(frame, 319..480, 12..58) > 120, "desktop title");
    }
    // Only the live desktop has telemetry between the title and the menu.
    assert!(ink(&image, 550..820, 14..54) > 120, "live metrics");
    assert_eq!(ink(&disconnected, 550..820, 14..54), 0, "stale metrics");
    assert_eq!(image.get_pixel(640, 180).0, [0, 0, 255, 255]);
    assert_eq!(
        disconnected.get_pixel(220, 52),
        image.get_pixel(220, 52),
        "connection card overlaps the toolbar"
    );
    assert!(
        ink(&disconnected, 380..900, 123..178) > 180,
        "disconnected heading"
    );
    assert!(
        ink(&disconnected, 420..860, 299..390) > 500,
        "reconnect button"
    );
    Ok(())
}

#[test]
#[ignore = "requires a Vulkan adapter and DejaVu fonts"]
fn half_size_desktop_preserves_one_device_pixel_lines_at_tile_edges() -> Result<()> {
    use super::desktop::{padded_bgra, paint_tile, tile_bounds};
    use gpui::{Bounds, Context, Render, RenderImage, Window, canvas, point, prelude::*};

    struct Screen(Arc<RenderImage>);
    impl Render for Screen {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let image = self.0.clone();
            canvas(
                |_, _, _| (),
                move |area, (), window, _| {
                    for x in [0, 254] {
                        let tile = Bounds::new(point(x, 0), size(254, 64));
                        let core = tile_bounds(tile, area, (508, 64), window.scale_factor());
                        paint_tile(window, core, tile.size, image.clone()).unwrap();
                    }
                },
            )
            .size_full()
        }
    }

    let pixels = padded_bgra(size(254, 64), |_, row| {
        for x in 0..254 {
            let luma = if (2..252).contains(&x) { 0 } else { 255 };
            row.extend_from_slice(&[luma, luma, luma, 255]);
        }
    })
    .unwrap();
    let mut app = headless();
    let pane = app.open_window(size(px(127.), px(16.)), |_, cx| {
        cx.new(|_| Screen(Arc::new(RenderImage::new([image::Frame::new(pixels)]))))
    })?;
    let frame = capture(&mut app, pane.into())?;
    assert_eq!(frame.dimensions(), (254, 32));
    for x in 0..254 {
        let expected = if matches!(x, 0 | 126 | 127 | 253) {
            255
        } else {
            0
        };
        assert_eq!(frame.get_pixel(x, 16)[0], expected, "x={x}");
    }
    Ok(())
}

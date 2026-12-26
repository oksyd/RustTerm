use super::*;
use gpui::{DevicePixels, SharedString, Size, SvgRenderer, SvgSize};

/// Keep the badge beside the pointer, flipping it at the edge of the current display.
pub(super) fn offset_in_axis(pointer: i32, gap: i32, extent: i32, min: i32, max: i32) -> i32 {
    let last = max.saturating_sub(extent).max(min);
    let after = pointer.saturating_add(gap);
    if after <= last {
        after.max(min)
    } else {
        pointer
            .saturating_sub(gap)
            .saturating_sub(extent)
            .clamp(min, last)
    }
}

pub(super) fn start(title: &str, serial: u64, window: &Window, cx: &mut App) {
    #[cfg(target_os = "linux")]
    let with_pointer = match cx.compositor_name() {
        "Wayland" => true,
        "X11" => false,
        _ => return,
    };
    #[cfg(windows)]
    let with_pointer = {
        if windows::handle(window) == 0 {
            return;
        }
        false
    };
    let scale = if with_pointer {
        window.scale_factor().ceil()
    } else {
        window.scale_factor()
    };
    let artwork = PreviewArtwork::new(title, scale, with_pointer, window, cx);
    let renderer = cx.svg_renderer();
    // The first font lookup can enumerate system fonts. Keep mouse input and
    // release responsive while the immutable drag image is rasterized.
    let raster = cx
        .background_executor()
        .spawn(async move { artwork.render(renderer) });
    cx.spawn(async move |cx| {
        let Some(image) = raster.await else { return };
        cx.update(|cx| {
            let targets = cx.default_global::<Targets>();
            let Some(active) = targets.active.as_mut().filter(|a| a.serial == serial) else {
                return;
            };
            #[cfg(windows)]
            {
                active.preview = windows::Preview::new(&image, scale);
                active.native_preview_visible = active.preview.is_some();
            }
            #[cfg(target_os = "linux")]
            {
                active.native_preview_visible = targets.platform.show_preview(&image, scale);
                linux::await_preview(serial, cx);
            }
            cx.refresh_windows();
        });
    })
    .detach();
}

/// Immutable, top-down premultiplied BGRA in device pixels.
pub(super) struct PreviewImage {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) pixels: Vec<u8>,
}

struct PreviewArtwork {
    svg: String,
    size: Size<DevicePixels>,
}

impl PreviewArtwork {
    fn new(title: &str, scale: f32, with_pointer: bool, window: &Window, cx: &App) -> Self {
        let colors = ui::colors();
        let title: SharedString = title
            .chars()
            .take(256)
            .map(|c| match c {
                c if c.is_control() || matches!(c, '\u{fffe}' | '\u{ffff}') => ' ',
                c => c,
            })
            .collect::<String>()
            .into();
        let runs = [window.text_style().to_run(title.len())];
        let (title, runs) = cx
            .text_system()
            .line_wrapper(runs[0].font.clone(), px(13.))
            .truncate_line(title, px(184.), "…", &runs, gpui::TruncateFrom::End);
        let width = f32::from(
            window
                .text_system()
                .shape_line(title.clone(), px(13.), &runs, None)
                .width,
        )
        .ceil()
        .clamp(20., 184.) as u32
            + 22;
        let title = title
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        // wl_pointer renders both the arrow and the label on a single surface.
        // Other desktops keep drawing the user's system pointer separately.
        let (left, top, arrow) = if with_pointer {
            (
                12,
                16,
                r##"<path d="M1 1.5 1.3 17 5.3 13.2 8.4 20 11 18.8 7.9 12.1 13.1 12Z" fill="#202124" stroke="white" stroke-width="1.5" stroke-linejoin="round"/>"##,
            )
        } else {
            (0, 0, "")
        };
        let (w, h) = (left + width, top + 30);
        let (device_w, device_h) = (
            (w as f32 * scale).round() as u32,
            (h as f32 * scale).round() as u32,
        );
        let svg = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="{device_w}" height="{device_h}" viewBox="0 0 {w} {h}">
            <g transform="translate({left} {top})">
              <rect x=".5" y=".5" width="{inner}" height="29" rx="5" fill="#{bg:06x}" stroke="#{border:06x}"/>
              <text x="10" y="20" font-family="Segoe UI, Ubuntu, Cantarell, Noto Sans, DejaVu Sans, Liberation Sans, Arial, sans-serif" font-size="13" fill="#{fg:06x}">{title}</text>
            </g>{arrow}</svg>"##,
            inner = width - 1,
            bg = colors.selected,
            border = colors.border,
            fg = colors.text,
        );
        Self {
            svg,
            size: Size::new(DevicePixels(device_w as i32), DevicePixels(device_h as i32)),
        }
    }

    fn render(self, renderer: SvgRenderer) -> Option<PreviewImage> {
        let svg = renderer.parse_svg(self.svg.as_bytes()).ok()?;
        let raster = renderer
            .render_parsed(&svg, SvgSize::ExactSize(self.size))
            .ok()?;
        // Native drag surfaces require premultiplied BGRA. GPUI returns straight BGRA.
        let mut pixels = raster.as_bytes(0)?.to_vec();
        for [b, g, r, a] in pixels.as_chunks_mut::<4>().0 {
            for channel in [b, g, r] {
                *channel = ((u16::from(*channel) * u16::from(*a) + 127) / 255) as u8;
            }
        }
        Some(PreviewImage {
            width: self.size.width.0 as u32,
            height: self.size.height.0 as u32,
            pixels,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_flips_at_display_edges_including_negative_desktop_coordinates() {
        assert_eq!(offset_in_axis(-500, 12, 80, -1920, 0), -488);
        assert_eq!(offset_in_axis(-1, 12, 80, -1920, 0), -93);
        assert_eq!(offset_in_axis(1079, 12, 30, 0, 1080), 1037);
        assert_eq!(offset_in_axis(10, 12, 80, 0, 64), 0);
    }

    #[gpui::test]
    fn desktop_preview_paints_the_title_at_source_scale_and_adds_the_wayland_pointer(
        app: &mut gpui::TestAppContext,
    ) {
        let window = app.add_empty_window();
        window.update(|window, cx| {
            let render = |name, scale, pointer| {
                PreviewArtwork::new(name, scale, pointer, window, cx)
                    .render(cx.svg_renderer())
                    .unwrap()
            };
            let first = render("SSH <&> 068", 1., false);
            let second = render("SSH <&> 086", 1., false);
            assert_eq!((first.width, first.height), (second.width, second.height));
            assert!(
                first.pixels != second.pixels,
                "different titles must paint different glyphs"
            );
            assert!(
                first
                    .pixels
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .all(|[b, g, r, a]| b <= a && g <= a && r <= a)
            );
            let bg = ui::colors().selected.to_le_bytes();
            assert!(
                first
                    .pixels
                    .as_chunks::<4>()
                    .0
                    .contains(&[bg[0], bg[1], bg[2], 255])
            );
            let double = render("SSH <&> 068", 2., false);
            assert_eq!(
                (double.width, double.height),
                (2 * first.width, 2 * first.height)
            );
            let cursor = render("SSH <&> 068", 2., true);
            let pixel = |x, y| cursor.pixels[((cursor.width * y + x) * 4 + 3) as usize];
            assert!(cursor.width > double.width && cursor.height > double.height);
            assert!(
                pixel(4u32, 8u32) > 0,
                "the cursor hotspot needs a visible arrow"
            );
            assert_eq!(pixel(cursor.width - 1, 0), 0);
        });
    }
}

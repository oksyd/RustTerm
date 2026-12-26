use super::*;
use gpui::{
    AnyElement, ContentMask, CursorStyle, DevicePixels, ElementInputHandler, HitboxBehavior,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, canvas, div, point, px, rgb, size,
};
use rustterm::i18n::messages as i18n_key;
use rustterm::rdp::{RDP_TILE_SIZE, RdpTile};
use std::{sync::Weak, time::Instant};
use ui::Icon;

mod band;
use band::{Difference, RetainedBand};

#[derive(Default)]
pub(super) struct DesktopImages {
    sequence: Option<u64>,
    tiles: Vec<TileImage>,
}

struct TileImage {
    revision: u64,
    source: Weak<RdpTile>,
    region: Bounds<u16>,
    sprite: TileSprite,
    uploaded: bool,
    band: Option<RetainedBand>,
    // Removing the previous overlay can change visible pixels even if the new
    // band is offscreen or the update restores the original base.
    previous_band: Option<Bounds<u16>>,
}

enum TileSprite {
    Pending(Arc<RdpTile>),
    Ready(TilePaint),
}

#[derive(Clone)]
enum TilePaint {
    Solid(gpui::Rgba),
    Image(Arc<RenderImage>),
}

const DESKTOP_BACKGROUND: u32 = 0x151619;

// The RDP desktop is opaque. A software rasterizer would otherwise shade the
// entire viewport twice, even when the image covers every pixel.
fn desktop_background(
    viewport: Bounds<Pixels>,
    desktop: Bounds<Pixels>,
) -> impl Iterator<Item = Bounds<Pixels>> {
    let mut image = viewport.intersect(&desktop);
    if image.is_empty() {
        image = Bounds::new(viewport.origin, Default::default());
    }
    [
        Bounds::from_corners(viewport.origin, point(viewport.right(), image.top())),
        Bounds::from_corners(
            point(viewport.left(), image.bottom()),
            viewport.bottom_right(),
        ),
        Bounds::from_corners(
            point(viewport.left(), image.top()),
            point(image.left(), image.bottom()),
        ),
        Bounds::from_corners(
            point(image.right(), image.top()),
            point(viewport.right(), image.bottom()),
        ),
    ]
    .into_iter()
    .filter(|rect| !rect.is_empty())
}

fn opaque_fill(pixels: &[u8]) -> Option<gpui::Rgba> {
    let [blue, green, red, 255, rest @ ..] = pixels else {
        return None;
    };
    // In packed BGRA, equality one pixel apart covers every pixel in the tile.
    (rest == &pixels[..rest.len()]).then(|| rgb(u32::from_be_bytes([0, *red, *green, *blue])))
}

#[cfg(all(test, not(windows)))]
thread_local! {
    static SOURCE_CHECKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl TileImage {
    fn same_source(&self, tile: &Arc<RdpTile>) -> bool {
        #[cfg(all(test, not(windows)))]
        SOURCE_CHECKS.update(|count| count + 1);
        std::ptr::eq(self.source.as_ptr(), Arc::as_ptr(tile))
    }

    fn new(source: &Arc<RdpTile>, revision: u64) -> Result<Self, rustterm::rdp::RdpError> {
        validate_tile(source)?;
        Ok(Self {
            revision,
            source: Arc::downgrade(source),
            region: Bounds::new(point(source.x, source.y), size(source.width, source.height)),
            sprite: TileSprite::Pending(source.clone()),
            uploaded: false,
            band: None,
            previous_band: None,
        })
    }

    fn into_images(self) -> impl Iterator<Item = Arc<RenderImage>> {
        let primary = match self.sprite {
            TileSprite::Ready(TilePaint::Image(image)) => Some(image),
            _ => None,
        };
        primary.into_iter().chain(self.band.map(|band| band.base))
    }

    fn uploaded_base(&self) -> Option<&Arc<RenderImage>> {
        if let Some(band) = &self.band {
            Some(&band.base)
        } else if self.uploaded
            && let TileSprite::Ready(TilePaint::Image(image)) = &self.sprite
        {
            Some(image)
        } else {
            None
        }
    }

    fn replace(
        &mut self,
        source: &Arc<RdpTile>,
        revision: u64,
        native: bool,
        retired: &mut Vec<Arc<RenderImage>>,
    ) -> Result<(), rustterm::rdp::RdpError> {
        let previous = std::mem::replace(self, Self::new(source, revision)?);
        if native
            && source.width > 2
            && source.height > 2
            && self.region == previous.region
            && let Some(base) = previous.uploaded_base()
        {
            match band::difference(source, base) {
                Difference::Identical => {
                    self.sprite = TileSprite::Ready(TilePaint::Image(base.clone()));
                    self.uploaded = true;
                    if previous.band.is_none() {
                        self.revision = previous.revision;
                    }
                }
                Difference::Band(change) => {
                    self.band = Some(RetainedBand {
                        base: base.clone(),
                        change,
                        source: source.clone(),
                    })
                }
                Difference::Full => {}
            }
        }
        if self.uploaded_base().is_some() {
            self.previous_band = previous
                .band
                .as_ref()
                .map(|band| band.change.region(previous.region));
        }
        let retained = self.uploaded_base();
        retired.extend(
            previous
                .into_images()
                .filter(|image| retained.is_none_or(|base| !Arc::ptr_eq(base, image))),
        );
        Ok(())
    }

    fn restore_full_texture(&mut self, retired: &mut Vec<Arc<RenderImage>>) {
        if let Some(band) = self.band.take() {
            retired.push(band.base);
            let previous = std::mem::replace(&mut self.sprite, TileSprite::Pending(band.source));
            if let TileSprite::Ready(TilePaint::Image(image)) = previous {
                retired.push(image);
            }
            self.uploaded = false;
            self.previous_band = None;
        }
    }

    fn changed_in(
        &self,
        desktop: Bounds<Pixels>,
        visible: Bounds<Pixels>,
        dimensions: (u16, u16),
        scale: f32,
    ) -> bool {
        let band = self
            .band
            .as_ref()
            .map(|band| band.change.region(self.region));
        (band.is_none() && self.previous_band.is_none())
            || [band, self.previous_band]
                .into_iter()
                .flatten()
                .any(|region| tile_bounds(region, desktop, dimensions, scale).intersects(&visible))
    }

    fn prepare_visible(
        &mut self,
        bounds: Bounds<Pixels>,
        visible: Bounds<Pixels>,
        prepared: &mut performance::PreparedTiles,
    ) -> Result<Option<TilePaint>, rustterm::rdp::RdpError> {
        if bounds.is_empty() || !bounds.intersects(&visible) {
            return Ok(None);
        }
        let source = match &self.sprite {
            TileSprite::Ready(paint) => return Ok(Some(paint.clone())),
            TileSprite::Pending(source) => source,
        };
        let started = Instant::now();
        let (paint, bytes) = if let Some(color) = opaque_fill(&source.pixels) {
            (TilePaint::Solid(color), 0)
        } else {
            let buffer = if let Some(band) = &self.band {
                tile_region_buffer(source, band.change.region(self.region))?
            } else {
                tile_buffer(source)?
            };
            let bytes = buffer.as_raw().len();
            let image = Arc::new(RenderImage::new([image::Frame::new(buffer)]));
            (TilePaint::Image(image), bytes)
        };
        self.sprite = TileSprite::Ready(paint.clone());
        prepared.record(bytes, started.elapsed());
        Ok(Some(paint))
    }

    fn paint(
        &mut self,
        desktop: Bounds<Pixels>,
        visible: Bounds<Pixels>,
        dimensions: (u16, u16),
        scale: f32,
        window: &mut Window,
        prepared: &mut performance::PreparedTiles,
    ) -> anyhow::Result<Option<usize>> {
        let bounds = tile_bounds(self.region, desktop, dimensions, scale);
        if bounds.is_empty() || !bounds.intersects(&visible) {
            return Ok(None);
        }
        let (region, core) = if let Some(band) = &self.band {
            let region = band.change.region(self.region);
            let core = tile_bounds(region, desktop, dimensions, scale);
            let image_bounds = desktop_tile_image_bounds(bounds, self.region.size, scale);
            for clip in band.change.outside(bounds, core) {
                let clip = clip.intersect(&visible);
                if !clip.is_empty() {
                    window.with_content_mask(Some(ContentMask { bounds: clip }), |window| {
                        window.paint_image(
                            image_bounds,
                            image_bounds,
                            Default::default(),
                            band.base.clone(),
                            0,
                            false,
                        )
                    })?;
                }
            }
            (region, core)
        } else {
            (self.region, bounds)
        };
        match self.prepare_visible(core, visible, prepared)? {
            Some(TilePaint::Image(image)) => {
                let image_bounds = desktop_tile_image_bounds(core, region.size, scale);
                let bytes = if self.uploaded {
                    0
                } else {
                    image.as_bytes(0).map_or(0, <[u8]>::len)
                };
                window.with_content_mask(Some(ContentMask { bounds: core }), |window| {
                    window.paint_image(
                        image_bounds,
                        image_bounds,
                        Default::default(),
                        image,
                        0,
                        false,
                    )
                })?;
                self.uploaded = true;
                Ok(Some(bytes))
            }
            Some(TilePaint::Solid(color)) => {
                window.paint_quad(gpui::fill(core, color));
                Ok(Some(0))
            }
            None => Ok(Some(0)), // Only the retained portion was visible.
        }
    }
}

impl DesktopImages {
    fn visible_tile_indices(
        desktop: Bounds<Pixels>,
        visible: Bounds<Pixels>,
        dimensions: (u16, u16),
        device_scale: f32,
    ) -> impl Iterator<Item = usize> {
        let span = |clip: Range<Pixels>, origin: Pixels, length: Pixels, pixels: u16| {
            if clip.is_empty() {
                return 0..0;
            }
            let count = usize::from(pixels.div_ceil(RDP_TILE_SIZE));
            if clip.start <= origin && clip.end >= origin + length {
                return 0..count;
            }
            // tile_bounds snaps edges to device pixels. Include one physical
            // pixel on either side, then apply the exact clip at the tile.
            let margin = px(1. / device_scale);
            let tile = |position: Pixels| {
                f32::from(position - origin) / f32::from(length) * f32::from(pixels)
                    / f32::from(RDP_TILE_SIZE)
            };
            let start = tile(clip.start - margin).floor() as usize;
            let end = tile(clip.end + margin).ceil() as usize;
            start.min(count)..end.min(count)
        };
        let columns = span(
            visible.left()..visible.right(),
            desktop.left(),
            desktop.size.width,
            dimensions.0,
        );
        let rows = span(
            visible.top()..visible.bottom(),
            desktop.top(),
            desktop.size.height,
            dimensions.1,
        );
        let stride = usize::from(dimensions.0.div_ceil(RDP_TILE_SIZE));
        rows.flat_map(move |row| {
            let offset = row * stride;
            offset + columns.start..offset + columns.end
        })
    }

    pub(super) fn is_empty(&self) -> bool {
        self.tiles.is_empty()
    }

    fn update(
        &mut self,
        sequence: u64,
        tiles: &[Arc<RdpTile>],
        native: bool,
        retired: &mut Vec<Arc<RenderImage>>,
    ) -> Result<(), rustterm::rdp::RdpError> {
        let skipped = self
            .sequence
            .is_some_and(|previous| sequence.saturating_sub(previous) > 1);
        if tiles.len() < self.tiles.len() {
            retired.extend(
                self.tiles
                    .drain(tiles.len()..)
                    .flat_map(TileImage::into_images),
            );
        }
        for (index, tile) in tiles.iter().enumerate() {
            if let Some(current) = self.tiles.get_mut(index) {
                if current.same_source(tile) {
                    continue;
                }
                // An intermediate frame can change a tile and the newest one
                // restore it before paint. Keep the prepared sprite in that case.
                if skipped
                    && matches!(current.sprite, TileSprite::Ready(TilePaint::Image(_)))
                    && current.region.origin == point(tile.x, tile.y)
                    && current.region.size == size(tile.width, tile.height)
                    && current
                        .source
                        .upgrade()
                        .is_some_and(|old| old.pixels == tile.pixels)
                {
                    current.source = Arc::downgrade(tile);
                    if let Some(band) = &mut current.band {
                        band.source = tile.clone();
                    }
                    continue;
                }
                current.replace(tile, sequence, native, retired)?;
            } else {
                self.tiles.push(TileImage::new(tile, sequence)?);
            }
        }
        self.sequence = Some(sequence);
        Ok(())
    }
}

impl Render for RdpView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_frame_interval(window, cx);
        // The first frame (including after reconnect) determines whether to
        // lay out the status overlay. A live desktop can sample newer pixels
        // after layout, just before we place hitboxes for that same snapshot.
        let refresh_in_prepaint = self.has_live_desktop();
        if self.config.remote_app.is_none() && !refresh_in_prepaint {
            self.refresh_images(window);
            if self.has_live_desktop() {
                self.displays.first_frame = Default::default();
            }
        }
        let index = self.index;
        let fullscreen = window.is_fullscreen();
        #[cfg(target_os = "linux")]
        self.observe_monitor_fullscreen(fullscreen, window, cx);
        let immersive = fullscreen && self.config.remote_app.is_none();
        if self.fullscreen != immersive {
            self.menu_anchors.fill(None);
            self.windowed_fullscreen_button = None;
            let shortcuts = self.config.session.shortcuts;
            let reroute = self.captures_keyboard()
                && shortcuts.redirect(self.fullscreen) != shortcuts.redirect(immersive);
            self.fullscreen = immersive;
            if self.menu.is_some() {
                self.close_menu(window, cx);
            } else if self.toolbar_focus.focused(window).is_some() {
                self.return_from_toolbar(window, cx);
            } else if reroute {
                // Release held input before transferring ownership of system keys.
                self.drop_control();
                self.request_control(window, cx);
            }
            self.cancel_toolbar_drag();
            self.toolbar_hovered = false;
            self.show_fullscreen_bar(cx);
            self.hide_fullscreen_bar_later(cx);
            self.request_resize(cx);
        }
        self.sync_metrics_menu_anchor(window, cx);
        let bar_visible = self.fullscreen
            && (self.toolbar_visible
                || self.toolbar_pinned
                || self.menu.is_some()
                || self.toolbar_focus.focused(window).is_some());
        self.sync_live_metrics(bar_visible && self.show_toolbar_metrics(window), cx);
        #[cfg(target_os = "linux")]
        let fullscreen = fullscreen || self.monitor_windows.is_some();
        let header = crate::app::pane::header(self.index, self.pane_close_visible)
            .min_w_0()
            .when(self.menu.is_some(), |header| {
                header.on_any_mouse_down(cx.listener(|this, _, window, cx| {
                    this.return_from_menu(false, window, cx);
                    cx.stop_propagation();
                }))
            })
            .child(ui::connection_address(
                ("rdp-address", index),
                Icon::Desktop,
                "RDP",
                self.target(),
                self.title.clone(),
            ))
            .when(self.config.remote_app.is_none(), |header| {
                header.child(self.render_display_button(cx))
            })
            .child(self.render_menu_button(cx))
            .when(self.config.remote_app.is_none(), |header| {
                header.child(
                    ui::icon_button(
                        ("rdp-fullscreen", index),
                        if fullscreen {
                            Icon::ExitFullscreen
                        } else {
                            Icon::Maximize
                        },
                        if fullscreen {
                            i18n_key::WORKSPACE_EXIT_FULLSCREEN
                        } else {
                            i18n_key::WORKSPACE_ENTER_FULLSCREEN
                        },
                    )
                    .debug_selector(|| "rdp-enter-fullscreen".into())
                    .child(self.button_bounds(
                        |view, bounds| view.windowed_fullscreen_button = Some(bounds),
                        cx,
                    ))
                    .when(fullscreen, |button| button.bg(rgb(ui::colors().selected)))
                    .tab_index(0)
                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                    })
                    .on_click(cx.listener(Self::fullscreen_button_clicked)),
                )
            })
            .when(self.pane_close_visible, |header| {
                header.child(
                    ui::icon_button(
                        ("rdp-close", index),
                        Icon::Close,
                        i18n_key::TERMINAL_CLOSE_PANE_CTRL_SHIFT_W,
                    )
                    .tab_index(0)
                    .on_click(cx.listener(|this, _, _, cx| cx.emit(PaneEvent::Close(this.index)))),
                )
            });
        let entity = cx.entity();
        let paint_entity = entity.clone();
        let paint_desktop = self.config.remote_app.is_none() && self.surface_visible();
        let avoid_overdraw = self.window_state.rendering(cx).avoid_overdraw();
        let mut body = div()
            .id(("rdp-desktop", index))
            .relative()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .when(!avoid_overdraw || !paint_desktop, |d| {
                d.bg(rgb(DESKTOP_BACKGROUND))
            })
            .cursor(CursorStyle::Arrow);
        if paint_desktop {
            for &(local, button) in input::DESKTOP_MOUSE_BUTTONS {
                body = body
                    .on_mouse_down(
                        local,
                        cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                            if this.toolbar_position.is_pressed() {
                                window.prevent_default();
                                cx.stop_propagation();
                                return;
                            }
                            if !this.contains_desktop(event.position) {
                                this.release_control(cx);
                                return;
                            }
                            if !this.accept_desktop_press(button, event.modifiers, window, cx) {
                                window.prevent_default();
                                cx.stop_propagation();
                                return;
                            }
                            this.mouse_button(
                                button,
                                true,
                                event.position,
                                event.modifiers,
                                window,
                                cx,
                            );
                        }),
                    )
                    .on_mouse_up(
                        local,
                        cx.listener(move |this, event: &MouseUpEvent, window, cx| {
                            this.mouse_button(
                                button,
                                false,
                                event.position,
                                event.modifiers,
                                window,
                                cx,
                            );
                            // Wait until the compositor releases its implicit
                            // button grab before requesting a pointer lock.
                            if this.contains_desktop(event.position)
                                && this.physical_buttons.is_empty()
                            {
                                this.lock_pointer(window, cx);
                            }
                        }),
                    )
                    .on_mouse_up_out(
                        local,
                        cx.listener(move |this, event: &MouseUpEvent, window, cx| {
                            this.mouse_button(
                                button,
                                false,
                                event.position,
                                event.modifiers,
                                window,
                                cx,
                            );
                        }),
                    );
            }
            body = body
                .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, window, cx| {
                    this.mouse_move(event.position, cx);
                    this.defer_native_cursor(window, cx);
                }))
                .on_scroll(cx.listener(Self::scroll))
                .child(
                    canvas(
                        move |bounds, window, cx| {
                            let cursor_bounds = entity.update(cx, |this, cx| {
                                this.bounds = Some(bounds);
                                if refresh_in_prepaint {
                                    this.refresh_images(window);
                                    if !this.has_live_desktop() {
                                        window.request_animation_frame();
                                    }
                                }
                                this.desktop_has_cursor(cx)
                                    .then(|| this.visible_desktop_bounds(bounds).intersect(&bounds))
                            });
                            cursor_bounds
                                .map(|bounds| window.insert_hitbox(bounds, HitboxBehavior::Normal))
                        },
                        move |bounds, pointer_hitbox, window, cx| {
                            paint_entity.update(cx, |this, cx| {
                                this.cursor
                                    .track_hitbox(pointer_hitbox.map(|h| h.id), window);
                                this.capture_pointer_drag(window, cx);
                                if this.remote_input_enabled() {
                                    window.handle_input(
                                        &this.focus,
                                        ElementInputHandler::new(bounds, paint_entity.clone()),
                                        cx,
                                    );
                                }
                                this.paint_desktop(bounds, window, cx);
                                this.defer_native_cursor(window, cx);
                            });
                        },
                    )
                    .size_full(),
                );
        }
        if self.config.remote_app.is_some() && self.state == State::Connected {
            body = body.child(self.application_panel(cx));
        } else if !self.has_live_desktop() {
            body = body.child(self.render_connection_state(window, cx));
        }
        if !self.preedit.is_empty() {
            let mut composition = div()
                .id(("rdp-composition", index))
                .absolute()
                .bottom(px(8.))
                .left(px(8.))
                .right(px(8.))
                .px(px(8.))
                .py(px(5.))
                .rounded(px(3.))
                .bg(rgb(ui::colors().surface))
                .cursor(CursorStyle::Arrow)
                .occlude()
                .text_size(px(13.))
                .text_color(rgb(ui::colors().text))
                .on_scroll(|_, _, cx| cx.stop_propagation())
                .child(self.preedit.clone());
            for &(button, _) in input::DESKTOP_MOUSE_BUTTONS {
                composition = composition
                    .on_mouse_down(button, |_, _, cx| cx.stop_propagation())
                    .on_mouse_up(button, |_, _, cx| cx.stop_propagation());
            }
            body = body.child(composition);
        }
        let feedback = self.fullscreen_feedback(bar_visible, cx);
        let warning = self
            .tunnel_warning(window)
            .map(|warning| warning.when(feedback.is_some(), |w| w.mt(px(32.))));
        div()
            .id(("rdp-pane", index))
            .relative()
            .size_full()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .overflow_hidden()
            .when(!avoid_overdraw, |d| d.bg(rgb(ui::colors().bg)))
            .text_color(rgb(ui::colors().text))
            .text_size(px(13.))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .on_key_up(cx.listener(Self::key_up))
            .on_modifiers_changed(cx.listener(Self::modifiers_changed))
            .when(!self.fullscreen, |d| d.child(header))
            .child(body)
            .children(warning)
            .children(self.render_menu_backdrop(cx))
            .children(self.render_fullscreen_bar(bar_visible, feedback, window, cx))
            .children(self.render_menu(cx))
    }
}

impl RdpView {
    fn native_desktop_pixels(
        &self,
        bounds: Bounds<Pixels>,
        dimensions: (u16, u16),
        scale: f32,
    ) -> bool {
        let desktop = desktop_device_bounds(
            bounds,
            dimensions,
            self.zoom,
            self.pan_offset(bounds),
            scale,
        );
        #[cfg(target_os = "linux")]
        let desktop = self.monitor_region().map_or(desktop, |rect| {
            monitor_desktop_bounds(bounds, rect, dimensions, scale).to_device_pixels(scale)
        });
        self.device_scale == scale
            && desktop.size
                == size(
                    DevicePixels(i32::from(dimensions.0)),
                    DevicePixels(i32::from(dimensions.1)),
                )
    }

    pub(super) fn has_live_desktop(&self) -> bool {
        self.state == State::Connected && !self.images.is_empty() && !self.stale_desktop
    }

    fn desktop_has_cursor(&self, cx: &App) -> bool {
        !cx.has_active_drag()
            && self.state == State::Connected
            && !self.images.is_empty()
            && (self.hide_local_pointer || self.relative.captured())
    }

    fn desktop_owns_pointer(&self, cx: &App) -> bool {
        self.desktop_has_cursor(cx) && self.remote_input_enabled()
    }

    pub(super) fn defer_native_cursor(&self, window: &Window, cx: &mut Context<Self>) {
        if !self.cursor.needs_native_sync() {
            return;
        }
        cx.defer_in(window, |this, window, cx| {
            let desktop = (this.desktop_owns_pointer(cx)
                && !this.toolbar_hovered
                && !this.toolbar_position.is_pressed())
            .then_some(this.bounds)
            .flatten()
            .map(|bounds| this.visible_desktop_bounds(bounds));
            let visible = desktop
                .zip(this.bounds)
                .map(|(desktop, bounds)| desktop.intersect(&bounds));
            let absolute = desktop.filter(|_| !this.relative.captured());
            if this.cursor.sync_native(absolute, visible, window) {
                this.window_state.record_values(
                    "rdp-native-cursor",
                    [this.index as u64, u64::from(this.cursor.native_active()), 0],
                );
                cx.notify();
            }
        });
    }

    pub(super) fn fullscreen_button_clicked(
        &mut self,
        _: &gpui::ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.fullscreen && !self.local_action_available(window) {
            return;
        }
        // Keep the local control's return state until the window confirms the
        // change. Keyboard redirection depends on the resulting display mode.
        if self.menu.is_none() && self.toolbar_focus.focused(window).is_none() {
            self.focus.focus(window, cx);
        }
        self.toggle_desktop_fullscreen(window, cx);
        cx.emit(PaneEvent::Activity);
        cx.notify();
    }

    pub(super) fn render_menu_button(&self, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        ui::icon_button(
            ("rdp-menu", self.index),
            Icon::More,
            i18n_key::RDP_REMOTE_DESKTOP_ACTIONS,
        )
        .debug_selector(|| "rdp-actions".into())
        .tab_index(0)
        .when(self.menu_trigger() == Some(menu::Page::Actions), |button| {
            button.bg(rgb(ui::colors().selected))
        })
        .child(self.menu_anchor(menu::Page::Actions, cx))
        .on_mouse_down(MouseButton::Left, |_, window, cx| {
            window.prevent_default();
            cx.stop_propagation();
        })
        .on_click(
            cx.listener(|this, _, window, cx| this.toggle_menu(menu::Page::Actions, window, cx)),
        )
    }

    pub fn render_status(&mut self, compact: bool, cx: &mut Context<Self>) -> AnyElement {
        let feedback = self.feedback_row(cx);
        let has_feedback = feedback.is_some();
        let (control_label, control_color) = self.control_status();
        let tooltip = self.control_details();
        let resolution = format!("{} × {}", self.desktop_size.0, self.desktop_size.1);
        let status_details = format!(
            "{}\n{} · {}\n{}",
            self.title,
            self.status_text(),
            self.status_details(),
            tr(control_label),
        );
        div()
            .id(("rdp-statusbar", self.index))
            .h_full()
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .gap(px(8.))
            .px_3()
            .text_size(px(11.))
            .tooltip(move |_, cx| cx.new(|_| ui::Tooltip(status_details.clone())).into())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    if this.menu.is_some() {
                        this.return_from_menu(false, window, cx);
                    }
                    window.prevent_default();
                    cx.stop_propagation();
                }),
            )
            .child(
                ui::icon(if self.captures_keyboard() {
                    Icon::Key
                } else {
                    Icon::Desktop
                })
                .size(px(12.))
                .text_color(rgb(control_color)),
            )
            .when(self.state == State::Connected, |d| {
                d.child(
                    div()
                        .flex_shrink_0()
                        .text_color(rgb(control_color))
                        .child(tr(self.control_badge())),
                )
            })
            .children(feedback)
            .when(!has_feedback, |row| {
                row.child(
                    div()
                        .id(("rdp-control-details", self.index))
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(rgb(ui::colors().muted))
                        .tooltip(ui::hint(tooltip))
                        .when(self.state != State::Connected, |label| {
                            label.child(self.title.clone())
                        }),
                )
            })
            .when(
                !compact && !has_feedback && self.state == State::Connected,
                |context| {
                    context.child(
                        div()
                            .flex_shrink_0()
                            .font_family(ui::MONOSPACE_FONT)
                            .text_color(rgb(ui::colors().muted))
                            .child(resolution),
                    )
                },
            )
            .child(
                div()
                    .id(("rdp-status", self.index))
                    .flex_shrink_0()
                    .max_w(px(140.))
                    .truncate()
                    .text_color(rgb(self.status_color()))
                    .child(self.status_text()),
            )
            .into_any_element()
    }

    fn paint_desktop(&mut self, viewport: Bounds<Pixels>, window: &mut Window, cx: &Context<Self>) {
        #[cfg(any(windows, target_os = "linux"))]
        self.sync_touch_surface(viewport, window);
        let avoid_overdraw = self.window_state.rendering(cx).avoid_overdraw();
        if self.images.is_empty() || !self.surface_visible() {
            if avoid_overdraw {
                window.paint_quad(gpui::fill(viewport, rgb(DESKTOP_BACKGROUND)));
            }
            self.invalidate_frame_acknowledgements();
            return;
        }
        let desktop = self.visible_desktop_bounds(viewport);
        if avoid_overdraw {
            for rect in desktop_background(viewport, desktop) {
                window.paint_quad(gpui::fill(rect, rgb(DESKTOP_BACKGROUND)));
            }
        }
        let visible = desktop.intersect(&viewport);
        let device_scale = window.scale_factor();
        let native = self.native_desktop_pixels(viewport, self.image_size, device_scale);
        let mut retired = Vec::new();
        let started = Instant::now();
        let mut prepared = performance::PreparedTiles::default();
        let mut uploads = 0;
        let mut upload_bytes = 0;
        let mut errors = 0;
        let mut painted_revision = None;
        let mut painted = false;
        window.with_content_mask(Some(ContentMask { bounds: visible }), |window| {
            for index in
                DesktopImages::visible_tile_indices(desktop, visible, self.image_size, device_scale)
            {
                let Some(tile) = self.images.tiles.get_mut(index) else {
                    errors += 1;
                    continue;
                };
                if !native {
                    tile.restore_full_texture(&mut retired);
                }
                match tile.paint(
                    desktop,
                    visible,
                    self.image_size,
                    device_scale,
                    window,
                    &mut prepared,
                ) {
                    Ok(Some(bytes)) => {
                        painted = true;
                        if tile.changed_in(desktop, visible, self.image_size, device_scale) {
                            painted_revision = painted_revision.max(Some(tile.revision));
                        }
                        uploads += u64::from(bytes != 0);
                        upload_bytes += bytes as u64;
                    }
                    Ok(None) => {}
                    Err(_) => {
                        if avoid_overdraw {
                            let area =
                                tile_bounds(tile.region, desktop, self.image_size, device_scale);
                            window.paint_quad(gpui::fill(area, rgb(DESKTOP_BACKGROUND)));
                        }
                        errors += 1;
                    }
                }
            }
        });
        retire_images(window, retired);
        if self.state == State::Connected {
            if !self.relative.captured() {
                let cursor = self.cursor.paint(desktop, visible, window);
                self.performance.cursor_painted(cursor);
            }
            self.performance
                .painted(started.elapsed(), prepared, uploads, upload_bytes, errors);
            if painted && errors == 0 {
                if !self.stale_desktop
                    && let Some(revision) = painted_revision
                    && self
                        .cadence
                        .painted(revision, cx.background_executor().now())
                {
                    // GPUI runs this before deciding whether to redraw. A publication
                    // can beat the foreground watcher to that display refresh.
                    let view = cx.weak_entity();
                    window.on_next_frame(move |_, cx| {
                        let _ = view.update(cx, |view, cx| view.redraw_if_frame_ready(cx));
                    });
                }
                self.acknowledge_consumed_frame();
            } else {
                // Do not release server capacity for an incomplete desktop.
                self.invalidate_frame_acknowledgements();
            }
        }
    }

    fn redraw_if_frame_ready(&self, cx: &mut Context<Self>) {
        if !self.closed
            && self.surface_visible()
            && self.has_live_desktop()
            && self.should_redraw_desktop(false, cx)
        {
            cx.notify();
        }
    }

    pub(super) fn should_redraw_desktop(&self, metadata_changed: bool, cx: &gpui::App) -> bool {
        let Some(frames) = &self.frames else {
            return false;
        };
        frame_needs_redraw(frames, metadata_changed)
            && (metadata_changed
                || !self.window_state.rendering(cx).avoid_overdraw()
                || !self.defer_offscreen_frame(frames))
    }

    fn defer_offscreen_frame(&self, frames: &watch::Receiver<Option<Arc<RdpFrame>>>) -> bool {
        if self.zoom != Zoom::Actual || !self.has_live_desktop() || self.config.remote_app.is_some()
        {
            return false;
        }
        // A second monitor can be displaying tiles outside this viewport.
        #[cfg(target_os = "linux")]
        if self.monitor_windows.is_some() {
            return false;
        }
        let (Some(viewport), Some(sender)) = (self.bounds, &self.sender) else {
            return false;
        };
        let desktop = self.visible_desktop_bounds(viewport);
        let visible = desktop.intersect(&viewport);
        if visible == desktop || visible.is_empty() {
            return false;
        }
        // Each publication is a complete snapshot. Compare tile identities
        // against the last paint, so panning can sample all intervening edits.
        RdpFrame::defer_if(frames, sender, |frame| {
            self.image_size == (frame.width, frame.height)
                && self.images.tiles.len() == frame.tiles.len()
                && self.hide_local_pointer == self.frame_hides_pointer(frame)
                && DesktopImages::visible_tile_indices(
                    desktop,
                    visible,
                    self.image_size,
                    self.device_scale,
                )
                .all(|index| {
                    let Some((old, new)) = self.images.tiles.get(index).zip(frame.tiles.get(index))
                    else {
                        return false;
                    };
                    old.same_source(new)
                        || !tile_bounds(old.region, desktop, self.image_size, self.device_scale)
                            .intersects(&visible)
                })
        })
    }

    fn frame_hides_pointer(&self, frame: &RdpFrame) -> bool {
        self.cursor
            .hides_platform_cursor()
            .unwrap_or(frame.hide_local_pointer)
    }

    fn acknowledge_consumed_frame(&mut self) {
        #[cfg(target_os = "linux")]
        if self.native_monitor_renders_desktop() {
            return;
        }
        let Some(token) = &self.image_acknowledgement else {
            return;
        };
        if !token.requires_presentation() {
            return;
        }
        if self.consumed_acknowledgement.as_ref() == Some(token) {
            return;
        }
        let Some(sender) = self.sender.clone() else {
            return;
        };
        // Legacy Surface frames require presentation (MS-RDPRFX 2.2.3.1).
        // Graphics pipeline frames were already acknowledged when their output
        // bitmap was copied. GPU image retirement has its own frame callbacks.
        self.consumed_acknowledgement = Some(token.clone());
        #[cfg(target_os = "linux")]
        if self.report_monitor_presentation() {
            return;
        }
        sender.frame_presented(token.clone());
    }

    pub(super) fn invalidate_frame_acknowledgements(&mut self) {
        self.consumed_acknowledgement = None;
    }

    fn refresh_images(&mut self, window: &mut Window) {
        if !self.surface_visible() {
            return;
        }
        let renderer = self.sender.as_ref();
        #[cfg(target_os = "linux")]
        let renderer = renderer.filter(|_| !self.native_monitor_renders_desktop());
        let frame = self
            .frames
            .as_mut()
            .and_then(|frames| RdpFrame::take_latest(frames, renderer));
        let Some(frame) = frame else {
            return;
        };
        let started = Instant::now();
        let mut retired = Vec::new();
        let native = self.bounds.is_some_and(|bounds| {
            self.native_desktop_pixels(bounds, (frame.width, frame.height), window.scale_factor())
        });
        if self.stale_desktop {
            // Reuse the preview's textures, but their revisions belong to the old connection.
            self.images.sequence = None;
            for tile in &mut self.images.tiles {
                tile.revision = frame.sequence;
            }
        }
        if let Err(error) = self
            .images
            .update(frame.sequence, &frame.tiles, native, &mut retired)
        {
            self.window_state.record_with_context(
                error.diagnostic_code(),
                error.diagnostic_context(),
                self.index,
            );
            self.disconnect();
            self.state = State::Failed;
            self.error = Some(Message::from_error(error));
            self.clear_images(window);
            retire_images(window, retired);
            return;
        }
        self.image_size = (frame.width, frame.height);
        self.stale_desktop = false;
        self.image_acknowledgement = frame.acknowledgement.clone();
        self.hide_local_pointer = self.frame_hides_pointer(&frame);
        self.cursor.frame(frame.clone());
        retire_images(window, retired);
        self.performance.prepared(&frame, started.elapsed());
    }

    pub(super) fn clear_images(&mut self, window: &mut Window) {
        self.cursor.clear(window);
        let retired = std::mem::take(&mut self.images)
            .tiles
            .into_iter()
            .flat_map(TileImage::into_images)
            .collect();
        retire_images(window, retired);
        self.image_size = (0, 0);
        self.image_acknowledgement = None;
        self.invalidate_frame_acknowledgements();
    }

    fn visible_desktop_bounds(&self, viewport: Bounds<Pixels>) -> Bounds<Pixels> {
        #[cfg(target_os = "linux")]
        if let Some(region) = self.monitor_region() {
            return monitor_desktop_bounds(viewport, region, self.image_size, self.device_scale);
        }
        desktop_bounds(
            viewport,
            self.image_size,
            self.zoom,
            self.pan_offset(viewport),
            self.device_scale,
        )
    }

    pub(super) fn remote_position(&self, point: Point<Pixels>, clamp: bool) -> Option<(u16, u16)> {
        let viewport = self.bounds?;
        #[cfg(target_os = "linux")]
        if let Some([left, top, right, bottom]) = self.monitor_region() {
            if clamp
                && let Some(position) = self
                    .monitor_windows
                    .as_ref()
                    .and_then(|monitors| monitors.main_drag_position(point))
            {
                return Some(position);
            }
            let (x, y) = map_desktop_position(
                point,
                viewport,
                ((right - left) as u16, (bottom - top) as u16),
                Zoom::Fit,
                (0., 0.),
                self.device_scale,
                clamp,
            )?;
            return Some((x + left as u16, y + top as u16));
        }
        // The frame watcher and rendering consume independent revisions. Hit
        // testing must use the displayed frame, just like painting and the
        // cursor, rather than a desktop size reported before/after that frame.
        map_desktop_position(
            point,
            viewport,
            self.image_size,
            self.zoom,
            self.pan_offset(viewport),
            self.device_scale,
            clamp,
        )
    }
}

#[cfg(target_os = "linux")]
fn monitor_desktop_bounds(
    viewport: Bounds<Pixels>,
    [left, top, right, bottom]: [i32; 4],
    desktop: (u16, u16),
    device_scale: f32,
) -> Bounds<Pixels> {
    let (width, height) = ((right - left) as u16, (bottom - top) as u16);
    let visible =
        fitted_desktop_bounds(viewport, (width, height), device_scale).to_pixels(device_scale);
    let dx = visible.size.width / f32::from(width);
    let dy = visible.size.height / f32::from(height);
    Bounds::new(
        point(
            visible.left() - dx * left as f32,
            visible.top() - dy * top as f32,
        ),
        size(dx * f32::from(desktop.0), dy * f32::from(desktop.1)),
    )
}

fn frame_needs_redraw(
    frames: &watch::Receiver<Option<Arc<RdpFrame>>>,
    metadata_changed: bool,
) -> bool {
    // A local paint can consume a publication before the independent frame
    // watcher runs. Leave any newer publication unread until render takes it.
    metadata_changed || frames.borrow().has_changed()
}

// An image may have been painted in a synchronous draw that GPUI has not yet
// submitted. In particular, Blade queues atlas uploads until submission and
// reuses texture IDs after drop_image. Removing an image immediately can make
// those queued uploads target a different texture. Keep every retired batch
// alive through an intervening submission, including consecutive redraws.
pub(in crate::app) fn retire_images(window: &Window, images: Vec<Arc<RenderImage>>) {
    if images.is_empty() {
        return;
    }
    window.on_next_frame(move |window, _| {
        // GPUI presents a pending draw after these callbacks even when the
        // window is clean. The following callback runs after that submission.
        window.on_next_frame(move |window, _| {
            for image in images {
                let _ = window.drop_image(image);
            }
        });
    });
}

pub(super) fn desktop_bounds(
    viewport: Bounds<Pixels>,
    desktop: (u16, u16),
    zoom: Zoom,
    pan: (f32, f32),
    device_scale: f32,
) -> Bounds<Pixels> {
    let device_scale = device_scale.max(0.1);
    desktop_device_bounds(viewport, desktop, zoom, pan, device_scale).to_pixels(device_scale)
}

pub(super) fn desktop_device_bounds(
    viewport: Bounds<Pixels>,
    desktop: (u16, u16),
    zoom: Zoom,
    pan: (f32, f32),
    device_scale: f32,
) -> Bounds<DevicePixels> {
    match zoom {
        Zoom::Actual => actual_desktop_bounds(viewport, desktop, pan, device_scale),
        Zoom::Fit | Zoom::Dynamic => fitted_desktop_bounds(viewport, desktop, device_scale),
    }
}

fn fitted_desktop_bounds(
    viewport: Bounds<Pixels>,
    desktop: (u16, u16),
    device_scale: f32,
) -> Bounds<DevicePixels> {
    let vw = f32::from(viewport.size.width).max(1.);
    let vh = f32::from(viewport.size.height).max(1.);
    let width = f32::from(desktop.0).max(1.);
    let height = f32::from(desktop.1).max(1.);
    let scale = (vw / width).min(vh / height);
    let rendered = (width * scale, height * scale);
    let origin = viewport.origin + point(px((vw - rendered.0) / 2.), px((vh - rendered.1) / 2.));
    // The letterbox and the desktop meet at one physical pixel edge for
    // rendering, cursor placement and hit testing, including after a resize.
    let snap =
        |p: Point<Pixels>| p.map(|v| DevicePixels((f32::from(v) * device_scale).round() as i32));
    Bounds::from_corners(
        snap(origin),
        snap(origin + point(px(rendered.0), px(rendered.1))),
    )
}

// In 1:1 mode each remote pixel occupies exactly one device pixel. Compute
// the integer origin once in device space for both painting and hit-testing.
fn actual_desktop_bounds(
    viewport: Bounds<Pixels>,
    desktop: (u16, u16),
    pan: (f32, f32),
    device_scale: f32,
) -> Bounds<DevicePixels> {
    let dimensions = size(desktop.0, desktop.1).map(|n| DevicePixels(i32::from(n.max(1))));
    let origin = |start: Pixels, extent: Pixels, count: DevicePixels, pan: f32| {
        let spare = f32::from(extent).max(1.) * device_scale - count.0 as f32;
        let offset = if spare >= 0. {
            spare / 2.
        } else {
            -pan.clamp(0., -spare)
        };
        DevicePixels((f32::from(start) * device_scale + offset).round() as i32)
    };
    Bounds::new(
        point(
            origin(
                viewport.left(),
                viewport.size.width,
                dimensions.width,
                pan.0,
            ),
            origin(
                viewport.top(),
                viewport.size.height,
                dimensions.height,
                pan.1,
            ),
        ),
        dimensions,
    )
}

pub(super) fn tile_buffer(tile: &RdpTile) -> Result<image::RgbaImage, rustterm::rdp::RdpError> {
    validate_tile(tile)?;
    tile_region_buffer(
        tile,
        Bounds::new(point(tile.x, tile.y), size(tile.width, tile.height)),
    )
}

fn tile_region_buffer(
    tile: &RdpTile,
    region: Bounds<u16>,
) -> Result<image::RgbaImage, rustterm::rdp::RdpError> {
    let stride = usize::from(tile.width) * 4;
    let row_len = usize::from(region.size.width) * 4;
    let mut pixels = Vec::with_capacity((row_len + 8) * (usize::from(region.size.height) + 2));
    let first = region.top() - tile.y;
    let last = first + region.size.height - 1;
    // GPUI's atlas uses linear sampling without per-image UV clamping. Repeat
    // one pixel around the image so magnification cannot sample another tile.
    let x = usize::from(region.left() - tile.x) * 4;
    for y in std::iter::once(first)
        .chain(first..=last)
        .chain(std::iter::once(last))
    {
        let offset = usize::from(y) * stride + x;
        let row = &tile.pixels[offset..offset + row_len];
        pixels.extend_from_slice(&row[..4]);
        pixels.extend_from_slice(row);
        pixels.extend_from_slice(&row[row.len() - 4..]);
    }
    // Published tiles contain validated packed BGRA, which GPUI consumes
    // directly despite image's RgbaImage type name.
    image::RgbaImage::from_raw(
        u32::from(region.size.width) + 2,
        u32::from(region.size.height) + 2,
        pixels,
    )
    .ok_or(rustterm::rdp::RdpError::Protocol(
        "desktop tile pixel buffer",
    ))
}

fn validate_tile(tile: &RdpTile) -> Result<(), rustterm::rdp::RdpError> {
    let stride = usize::from(tile.width) * 4;
    if tile.width == 0
        || tile.height == 0
        || usize::from(tile.height).checked_mul(stride) != Some(tile.pixels.len())
        || usize::from(tile.width) * usize::from(tile.height) > rustterm::rdp::MAX_FRAME_PIXELS
    {
        return Err(rustterm::rdp::RdpError::Protocol(
            "desktop tile pixel buffer",
        ));
    }
    Ok(())
}

pub(super) fn tile_bounds(
    region: Bounds<u16>,
    desktop: Bounds<Pixels>,
    dimensions: (u16, u16),
    device_scale: f32,
) -> Bounds<Pixels> {
    // Transform shared edges from desktop coordinates, rather than accumulating
    // rounded tile widths: neighboring tiles must meet at fractional fit scales.
    let map = |point: Point<u16>| {
        let logical = desktop.origin
            + gpui::point(
                desktop.size.width * (f32::from(point.x) / f32::from(dimensions.0)),
                desktop.size.height * (f32::from(point.y) / f32::from(dimensions.1)),
            );
        (logical * device_scale).map(|coordinate| coordinate.round()) / device_scale
    };
    Bounds::from_corners(map(region.origin), map(region.bottom_right()))
}

pub(super) fn padded_tile_bounds(
    core: Bounds<Pixels>,
    dimensions: gpui::Size<u16>,
) -> Bounds<Pixels> {
    let gutter = point(
        core.size.width / f32::from(dimensions.width),
        core.size.height / f32::from(dimensions.height),
    );
    Bounds::from_corners(core.origin - gutter, core.bottom_right() + gutter)
}

pub(super) fn desktop_tile_image_bounds(
    core: Bounds<Pixels>,
    dimensions: gpui::Size<u16>,
    device_scale: f32,
) -> Bounds<Pixels> {
    // Tile edges already lie on the physical pixel grid. Compute the texture
    // gutter there too: a logical-pixel subtraction at 125% DPI can move a
    // nominally 1:1 texture left by a pixel when paint_image floors its origin.
    let axis = |origin: Pixels, length: Pixels, texels: u16| {
        let start = (f32::from(origin) * device_scale).round();
        let pixels = (f32::from(length) * device_scale).round();
        // GPUI snaps sprite bounds to device pixels. Use the same integer
        // gutter on both edges to keep the texture centered when scaled.
        let gutter = (pixels / f32::from(texels)).round();
        let start = start - gutter;
        let extent = pixels + 2. * gutter;
        // Return logical units on the safe side of GPUI's floor/ceil so the
        // round trip through the monitor scale preserves both physical values.
        (
            px((start / device_scale).next_up()),
            px((extent / device_scale).next_down()),
        )
    };
    let (x, width) = axis(core.left(), core.size.width, dimensions.width);
    let (y, height) = axis(core.top(), core.size.height, dimensions.height);
    Bounds::new(point(x, y), size(width, height))
}

pub(super) fn map_desktop_position(
    position: Point<Pixels>,
    viewport: Bounds<Pixels>,
    dimensions: (u16, u16),
    zoom: Zoom,
    pan: (f32, f32),
    device_scale: f32,
    clamp: bool,
) -> Option<(u16, u16)> {
    // GPUI represents a native pixel n as n / scale. Recover that integer
    // when the conversion round-trips, retaining genuine subpixel input.
    let device_scale = device_scale.max(0.1);
    let physical = |logical: Pixels| {
        let scaled = logical * device_scale;
        let nearest = scaled.round();
        if nearest / device_scale == logical {
            nearest
        } else {
            scaled
        }
    };
    let physical_viewport = Bounds::new(viewport.origin.map(physical), viewport.size.map(physical));
    let image = desktop_device_bounds(viewport, dimensions, zoom, pan, device_scale).to_pixels(1.);
    let position = position.map(physical);
    let (x, y) = map_position(position, physical_viewport, image, dimensions, clamp)?;
    // Native pointer coordinates can be whole device pixels. When fitting a larger
    // desktop, its first and last addressable device pixels must reach both edges.
    let edge = |p: Pixels, start: Pixels, length: Pixels, count: u16, mapped: u16| {
        if length >= px(f32::from(count)) {
            return mapped;
        }
        let first = start.ceil();
        let last = (start + length).ceil() - px(1.);
        if first >= last {
            mapped
        } else if p <= first {
            0
        } else if p >= last {
            count - 1
        } else {
            mapped
        }
    };
    Some((
        edge(position.x, image.left(), image.size.width, dimensions.0, x),
        edge(position.y, image.top(), image.size.height, dimensions.1, y),
    ))
}

pub(super) fn map_position(
    position: Point<Pixels>,
    viewport: Bounds<Pixels>,
    image: Bounds<Pixels>,
    desktop: (u16, u16),
    clamp: bool,
) -> Option<(u16, u16)> {
    let visible = viewport.intersect(&image);
    if visible.is_empty() || desktop.0 == 0 || desktop.1 == 0 {
        return None;
    }
    let axis = |p: Pixels, clip: Range<Pixels>, origin: Pixels, length: Pixels, count: u16| {
        if !clamp && !clip.contains(&p) {
            return None;
        }
        let scale = f64::from(count) / f64::from(f32::from(length));
        let project =
            |coord: Pixels| (f64::from(f32::from(coord)) - f64::from(f32::from(origin))) * scale;
        // Captured moves and button-up outside the view stay on the last
        // visible source pixel. A fractional edge may expose part of a pixel.
        let pixel = if p >= clip.end {
            project(clip.end).ceil() - 1.
        } else {
            project(p.max(clip.start)).floor()
        };
        Some(pixel.clamp(0., f64::from(count - 1)) as u16)
    };
    Some((
        axis(
            position.x,
            visible.left()..visible.right(),
            image.left(),
            image.size.width,
            desktop.0,
        )?,
        axis(
            position.y,
            visible.top()..visible.bottom(),
            image.top(),
            image.size.height,
            desktop.1,
        )?,
    ))
}

#[cfg(test)]
mod tests {
    #[test]
    fn software_desktop_background_covers_only_the_exposed_pixels() {
        use gpui::{Bounds, point, px, size};
        let rect = |x, y, w, h| Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
        let viewport = rect(3., 5., 12., 8.);
        for desktop in [
            viewport,
            rect(3., 7., 12., 4.),
            rect(6., 5., 6., 8.),
            rect(4., 6., 8., 5.),
            rect(-1., -2., 22., 20.),
            rect(1., 8., 8., 10.),
            rect(18., 8., 3., 3.),
        ] {
            let margins = super::desktop_background(viewport, desktop).collect::<Vec<_>>();
            assert!(
                margins
                    .iter()
                    .all(|r| !r.is_empty() && r.intersect(&viewport) == *r)
            );
            for y in 5..13 {
                for x in 3..15 {
                    let pixel = point(px(x as f32 + 0.5), px(y as f32 + 0.5));
                    let layers = margins.iter().filter(|r| r.contains(&pixel)).count();
                    assert_eq!(
                        layers,
                        usize::from(!desktop.contains(&pixel)),
                        "{desktop:?} at {pixel:?}"
                    );
                }
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn selected_monitor_uses_the_same_offset_for_pixels_and_pointer() {
        use gpui::{Bounds, point, px, size};
        let viewport = Bounds::new(point(px(0.), px(0.)), size(px(1280.), px(720.)));
        let desktop =
            super::monitor_desktop_bounds(viewport, [1920, 0, 3840, 1080], (3840, 1080), 1.5);
        assert_eq!(desktop.origin, point(px(-1280.), px(0.)));
        assert_eq!(desktop.size, size(px(2560.), px(720.)));
        assert_eq!(
            super::map_position(viewport.center(), viewport, desktop, (3840, 1080), false),
            Some((2880, 540))
        );
    }
    use super::*;

    #[gpui::test]
    fn desktop_refresh_tracks_the_host_display_and_window_activation(
        app: &mut gpui::TestAppContext,
    ) {
        use std::time::Duration;

        let (view, cx, _connection) = super::super::test_support::connected_desktop(app);
        let display = cx.update(|window, cx| {
            ui::RenderPolicy::install(window, cx);
            window.display(cx).unwrap().id()
        });
        let sender = view.read_with(cx, |view, _| view.sender.clone().unwrap());
        let fast = Duration::from_secs(1) / 144;
        cx.simulate_display_refresh_interval_change(display, Some(fast));
        cx.run_until_parked();
        assert_eq!(sender.display_interval(), Some(fast));
        cx.deactivate_window();
        cx.run_until_parked();
        assert_eq!(sender.display_interval(), Some(Duration::from_secs(1) / 30));
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        assert_eq!(sender.display_interval(), Some(fast));
    }

    #[gpui::test]
    fn desktop_cursor_yields_to_a_local_drag_and_returns_after_cancel(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx, connection) = super::super::test_support::connected_desktop(app);
        connection.paint_frame(&view, cx, 1, 77);
        let point = cx.update(|_, cx| {
            view.update(cx, |view, cx| {
                view.control = control::KeyboardControl::Limited(Message::new(
                    i18n_key::RDP_THE_DESKTOP_DID_NOT_GRANT_EXCLUSIVE_KEYBOARD_CONTROL,
                ));
                view.hide_local_pointer = true;
                assert!(view.desktop_owns_pointer(cx));
                view.bounds.unwrap().center()
            })
        });
        cx.simulate_event(gpui::FileDropEvent::Entered {
            position: point,
            paths: Default::default(),
        });
        cx.update(|_, cx| {
            assert!(cx.has_active_drag());
            assert!(!view.read(cx).desktop_owns_pointer(cx));
        });
        cx.simulate_event(gpui::FileDropEvent::Exited);
        cx.update(|_, cx| assert!(view.read(cx).desktop_owns_pointer(cx)));
    }

    fn frame(sequence: u8, hide_local_pointer: bool) -> Arc<RdpFrame> {
        Arc::new(RdpFrame {
            sequence: sequence.into(),
            published_at: Instant::now(),
            width: 1,
            height: 1,
            bits_per_pixel: 32,
            tiles: vec![Arc::new(RdpTile {
                x: 0,
                y: 0,
                width: 1,
                height: 1,
                pixels: vec![sequence, 0, 0, 255],
            })],
            remote_windows: vec![],
            acknowledgement: None,
            hide_local_pointer,
        })
    }

    #[cfg(not(windows))]
    #[gpui::test]
    fn software_desktop_defers_offscreen_tiles_until_pan_and_wakes_for_visible_damage(
        app: &mut gpui::TestAppContext,
    ) {
        use futures_util::{FutureExt, StreamExt};
        let (view, cx, connection) = super::super::test_support::connected_desktop(app);
        let tile = |x, shade| {
            Arc::new(RdpTile {
                x,
                y: 0,
                width: RDP_TILE_SIZE,
                height: 2,
                pixels: [shade, 0, 0, 255].repeat(usize::from(RDP_TILE_SIZE) * 2),
            })
        };
        let columns = 8;
        let send = |sequence, left, right| {
            let mut image = frame(sequence, false);
            let source = Arc::get_mut(&mut image).unwrap();
            source.width = RDP_TILE_SIZE * columns;
            source.height = 2;
            source.tiles = vec![left, right];
            source
                .tiles
                .extend((2..columns).map(|x| tile(x * RDP_TILE_SIZE, sequence)));
            connection.frames.send_replace(Some(image));
        };
        let left = tile(0, 10);
        let right = tile(RDP_TILE_SIZE, 42);
        let scale = cx.update(|window, _| window.scale_factor());
        cx.simulate_resize(size(px(f32::from(RDP_TILE_SIZE) / scale), px(200.)));
        send(2, left.clone(), tile(RDP_TILE_SIZE, 20));
        view.update(&mut cx.cx, |view, cx| {
            view.desktop_size = (RDP_TILE_SIZE * columns, 2);
            view.zoom = Zoom::Actual;
            cx.notify();
        });
        cx.run_until_parked();
        cx.update(|_, cx| {
            let images = &view.read(cx).images;
            assert_eq!(images.sequence, Some(2));
            assert!(matches!(images.tiles[1].sprite, TileSprite::Pending(_)));
        });
        let mut notifications = cx.cx.notifications(&view);
        send(3, left.clone(), right.clone());
        cx.update(|window, cx| {
            assert!(
                view.read(cx).should_redraw_desktop(false, cx),
                "hardware path"
            );
            ui::RenderPolicy::mark_software(window, cx);
        });
        view.update(&mut cx.cx, |view, cx| {
            assert!(
                view.should_redraw_desktop(true, cx),
                "desktop metadata changed"
            );
            SOURCE_CHECKS.set(0);
            view.redraw_if_frame_ready(cx);
            let checked = SOURCE_CHECKS.get();
            assert!(
                (1..=2).contains(&checked),
                "checked {checked} tiles for a one-tile viewport"
            );
        });
        assert!(
            notifications.next().now_or_never().is_none(),
            "offscreen damage redrew the window"
        );
        view.update(&mut cx.cx, |view, cx| {
            let limits = view.pan_limits(view.bounds.unwrap());
            assert!(view.pan.scroll((-f32::from(RDP_TILE_SIZE), 0.), limits));
            cx.notify();
        });
        cx.run_until_parked();
        cx.update(|_, cx| {
            let images = &view.read(cx).images;
            assert_eq!(images.sequence, Some(3));
            assert!(matches!(images.tiles[1].sprite, TileSprite::Ready(TilePaint::Solid(color)) if color == rgb(42)));
        });
        let mut after_pan = cx.cx.notifications(&view);
        send(4, left, tile(RDP_TILE_SIZE, 56));
        view.update(&mut cx.cx, |view, cx| view.redraw_if_frame_ready(cx));
        assert_eq!(after_pan.next().now_or_never(), Some(Some(())));
        cx.run_until_parked();
        cx.update(|_, cx| assert_eq!(view.read(cx).images.sequence, Some(4)));
    }

    // GPUI's test window has no HWND for the native Windows input hook.
    #[cfg(not(windows))]
    #[gpui::test]
    fn desktop_paints_the_latest_publication_at_refresh_and_during_layout(
        app: &mut gpui::TestAppContext,
    ) {
        let directory = tempfile::tempdir().unwrap();
        let paths = rustterm::config::AppPaths::discover(Some(directory.path().into())).unwrap();
        let (sender, frames) = watch::channel(None);
        sender.send_replace(Some(frame(1, false)));
        let (view, cx) = app.add_window_view(|window, cx| {
            let launch = RdpLaunch {
                reconnect: None,
                config: RdpConfig::default(),
                secret: rustterm::config::Secret::new(String::new()).into(),
                ssh: None,
                view: None,
            };
            let mut view = RdpView::new(
                0,
                String::new(),
                launch,
                SessionAudio {
                    muted: true,
                    ..Default::default()
                },
                WindowState::new(window, &paths),
                window,
                cx,
            );
            view.state = State::Connected;
            view.frames = Some(frames);
            view.visible = true;
            view
        });
        cx.update(|_, cx| assert_eq!(view.read(cx).images.sequence, Some(1)));
        // TestWindow has no compositor callback. Trigger its handler before
        // polling the connection watcher, as when a display refresh wins the race.
        use futures_util::{FutureExt, StreamExt};
        let mut notifications = cx.cx.notifications(&view);
        let mut display_tick = |cx: &mut gpui::VisualTestContext| {
            view.update(&mut cx.cx, |view, cx| view.redraw_if_frame_ready(cx));
            notifications.next().now_or_never() == Some(Some(()))
        };
        assert!(!display_tick(cx), "idle desktop");
        sender.send_replace(Some(frame(2, false)));
        view.update(&mut cx.cx, |view, _| view.visible = false);
        assert!(!display_tick(cx), "hidden desktop");
        view.update(&mut cx.cx, |view, _| view.visible = true);
        assert!(
            display_tick(cx),
            "the pending frame must invalidate this refresh"
        );
        cx.update(|_, cx| assert_eq!(view.read(cx).images.sequence, Some(2)));
        assert!(
            !display_tick(cx),
            "the same frame must not request another redraw"
        );
        sender.send_replace(Some(frame(3, false)));
        cx.draw(Point::default(), size(px(300.), px(200.)), |_, _| {
            let before_pixels = view.clone();
            div()
                .size_full()
                .child(canvas(
                    move |_, _, cx| {
                        assert_eq!(
                            before_pixels.read(cx).images.sequence,
                            Some(2),
                            "skip the superseded snapshot"
                        );
                        sender.send_replace(Some(frame(4, true)));
                    },
                    |_, _, _, _| (),
                ))
                .child(view.clone())
                .child(canvas(
                    |_, _, _| (),
                    move |_, _, _, cx| {
                        let view = view.read(cx);
                        assert_eq!(
                            view.images.sequence,
                            Some(4),
                            "newest snapshot in this draw"
                        );
                        assert!(matches!(
                            view.images.tiles[0].sprite,
                            TileSprite::Ready(TilePaint::Solid(_))
                        ));
                        assert!(view.hide_local_pointer);
                    },
                ))
        });
    }

    #[test]
    fn unchanged_desktop_tiles_keep_their_painted_revision_across_snapshots() {
        let tile = Arc::new(RdpTile {
            x: 0,
            y: 0,
            width: 1,
            height: 1,
            pixels: vec![1, 2, 3, 255],
        });
        let tiles = std::slice::from_ref(&tile);
        let mut images = DesktopImages::default();
        let mut retired = Vec::new();
        images.update(1, tiles, true, &mut retired).unwrap();
        images.update(2, tiles, true, &mut retired).unwrap();
        assert_eq!(images.tiles[0].revision, 1);
        let changed = Arc::new(RdpTile {
            pixels: vec![3, 2, 1, 255],
            ..(*tile).clone()
        });
        images.update(3, &[changed], true, &mut retired).unwrap();
        assert_eq!(images.tiles[0].revision, 3);
    }

    #[test]
    fn desktop_repaints_visit_only_tiles_near_the_visible_pixels() {
        let dimensions = (8192_u16, 4096_u16);
        let mut images = DesktopImages::default();
        for y in (0..dimensions.1).step_by(usize::from(RDP_TILE_SIZE)) {
            for x in (0..dimensions.0).step_by(usize::from(RDP_TILE_SIZE)) {
                images.tiles.push(TileImage {
                    revision: 1,
                    source: Weak::new(),
                    region: Bounds::new(
                        point(x, y),
                        size(
                            RDP_TILE_SIZE.min(dimensions.0 - x),
                            RDP_TILE_SIZE.min(dimensions.1 - y),
                        ),
                    ),
                    sprite: TileSprite::Ready(TilePaint::Solid(rgb(0))),
                    band: None,
                    previous_band: None,
                    uploaded: false,
                });
            }
        }

        for (zoom, scale, origin, extent, pan) in [
            (Zoom::Actual, 1., (0., 0.), (510., 510.), (510., 510.)),
            (
                Zoom::Actual,
                1.25,
                (3.2, 11.1),
                (814.7, 323.5),
                (509.75, 1020.2),
            ),
            (
                Zoom::Actual,
                1.5,
                (9.25, 2.8),
                (19.5, 6.75),
                (8162.75, 4085.75),
            ),
            (Zoom::Actual, 1.75, (0.8, 0.3), (1.1, 1.1), (509.5, 509.5)),
            (Zoom::Fit, 1.25, (13.7, 8.3), (821., 623.), (0., 0.)),
            (Zoom::Dynamic, 1.5, (5.3, 2.1), (1489., 716.), (0., 0.)),
        ] {
            let viewport = Bounds::new(
                point(px(origin.0), px(origin.1)),
                size(px(extent.0), px(extent.1)),
            );
            let desktop = desktop_bounds(viewport, dimensions, zoom, pan, scale);
            let visible = desktop.intersect(&viewport);
            let intersects = |tile: &TileImage| {
                let bounds = tile_bounds(tile.region, desktop, dimensions, scale);
                !bounds.is_empty() && bounds.intersects(&visible)
            };
            let expected: Vec<_> = images
                .tiles
                .iter()
                .filter(|tile| intersects(tile))
                .map(|tile| tile.region)
                .collect();
            let mut visited = 0;
            let painted: Vec<_> =
                DesktopImages::visible_tile_indices(desktop, visible, dimensions, scale)
                    .map(|i| &images.tiles[i])
                    .inspect(|_| visited += 1)
                    .filter(|tile| intersects(tile))
                    .map(|tile| tile.region)
                    .collect();
            assert!(!expected.is_empty());
            assert_eq!(painted, expected);
            if zoom == Zoom::Actual {
                assert!(visited <= 9, "visited {visited} tiles for a small viewport");
            } else {
                assert_eq!(painted.len(), images.tiles.len());
            }
        }
    }

    #[tokio::test]
    async fn local_repaints_reuse_the_prepared_snapshot_and_pick_up_the_latest_publication() {
        let (sender, mut frames) = watch::channel(None);
        let mut notifications = frames.clone();
        assert!(RdpFrame::take_latest(&mut frames, None).is_none());
        sender.send_replace(Some(frame(1, false)));
        notifications.changed().await.unwrap();
        assert!(frame_needs_redraw(&frames, false));
        assert_eq!(
            RdpFrame::take_latest(&mut frames, None).unwrap().sequence,
            1
        );
        assert!(
            RdpFrame::take_latest(&mut frames, None).is_none(),
            "local cursor repaint"
        );
        sender.send_replace(Some(frame(2, false)));
        sender.send_replace(Some(frame(3, false)));
        assert_eq!(
            RdpFrame::take_latest(&mut frames, None).unwrap().sequence,
            3
        );
        notifications.changed().await.unwrap();
        assert!(
            !frame_needs_redraw(&frames, false),
            "a cursor repaint already consumed the pending desktop publication"
        );
        assert!(frame_needs_redraw(&frames, true));
        sender.send_replace(Some(frame(4, false)));
        drop(sender);
        assert!(frame_needs_redraw(&frames, false));
        assert_eq!(
            RdpFrame::take_latest(&mut frames, None).unwrap().sequence,
            4
        );
        assert!(
            RdpFrame::take_latest(&mut frames, None).is_none(),
            "retained desktop repaint"
        );
    }

    #[test]
    fn native_desktop_uploads_only_the_changed_rows_of_a_painted_tile() {
        let mut source = RdpTile {
            x: 0,
            y: 0,
            width: 510,
            height: 510,
            pixels: [10, 20, 30, 255].repeat(510 * 510),
        };
        source.pixels[0] = 99;
        let mut images = DesktopImages::default();
        let mut retired = Vec::new();
        let bounds = Bounds::new(Point::default(), size(px(510.), px(510.)));
        let texture = |tile: &mut TileImage| {
            let Some(TilePaint::Image(image)) = tile
                .prepare_visible(bounds, bounds, &mut Default::default())
                .unwrap()
            else {
                panic!("expected textured image");
            };
            image
        };
        images
            .update(1, &[Arc::new(source.clone())], true, &mut retired)
            .unwrap();
        let base = texture(&mut images.tiles[0]);
        images.tiles[0].uploaded = true;
        source.pixels[(256 * 510 + 12) * 4] = 42;
        images
            .update(2, &[Arc::new(source)], true, &mut retired)
            .unwrap();
        let band = texture(&mut images.tiles[0]);
        assert_eq!(band.as_bytes(0).unwrap().len(), 512 * 3 * 4);
        assert!(retired.is_empty(), "still drawing the original texture");
        assert_ne!(base.id, band.id);
    }

    #[test]
    fn a_skipped_desktop_frame_that_reverts_pixels_keeps_the_displayed_texture() {
        let frame = |sequence, value| {
            Arc::new(RdpFrame {
                sequence,
                published_at: Instant::now(),
                width: 2,
                height: 1,
                bits_per_pixel: 32,
                tiles: vec![Arc::new(RdpTile {
                    x: 0,
                    y: 0,
                    width: 2,
                    height: 1,
                    pixels: vec![0, 0, 0, 255, value, 2, 3, 255],
                })],
                remote_windows: Vec::new(),
                acknowledgement: None,
                hide_local_pointer: false,
            })
        };
        let (publications, mut frames) = watch::channel(None);
        let mut images = DesktopImages::default();
        let mut retired = Vec::new();
        let bounds = Bounds::new(point(px(0.), px(0.)), size(px(2.), px(1.)));
        let prepare = |image: &mut TileImage| {
            let Some(TilePaint::Image(paint)) = image
                .prepare_visible(bounds, bounds, &mut Default::default())
                .unwrap()
            else {
                panic!("expected desktop texture");
            };
            paint
        };
        publications.send_replace(Some(frame(1, 5)));
        let first = RdpFrame::take_latest(&mut frames, None).unwrap();
        images
            .update(first.sequence, &first.tiles, true, &mut retired)
            .unwrap();
        let displayed = prepare(&mut images.tiles[0]);
        images.tiles[0].uploaded = true;
        for (sequence, value) in [(2, 17), (3, 5)] {
            publications.send_replace(Some(frame(sequence, value)));
        }
        let reverted = RdpFrame::take_latest(&mut frames, None).unwrap();
        assert_eq!(reverted.sequence, 3);
        assert!(!Arc::ptr_eq(&first.tiles[0], &reverted.tiles[0]));
        images
            .update(reverted.sequence, &reverted.tiles, true, &mut retired)
            .unwrap();
        assert!(Arc::ptr_eq(&displayed, &prepare(&mut images.tiles[0])));
        assert!(images.tiles[0].uploaded);
        assert!(std::ptr::eq(
            images.tiles[0].source.as_ptr(),
            Arc::as_ptr(&reverted.tiles[0])
        ));
        assert!(retired.is_empty());
        for (sequence, value) in [(4, 9), (5, 21)] {
            publications.send_replace(Some(frame(sequence, value)));
        }
        let changed = RdpFrame::take_latest(&mut frames, None).unwrap();
        images
            .update(changed.sequence, &changed.tiles, true, &mut retired)
            .unwrap();
        assert!(Arc::ptr_eq(&retired[0], &displayed));
        let updated = prepare(&mut images.tiles[0]);
        assert!(!images.tiles[0].uploaded);
        assert!(updated.as_bytes(0).unwrap().ends_with(&[21, 2, 3, 255]));
    }

    #[test]
    fn actual_pixels_and_pointer_coordinates_agree_at_fractional_display_scales() {
        let viewport = Bounds::new(point(px(0.), px(0.)), size(px(800.), px(400.)));
        for scale in [1., 1.25, 1.5, 2.] {
            let desktop = desktop_bounds(viewport, (1920, 1080), Zoom::Actual, (300., 100.), scale);
            assert!((f32::from(desktop.size.width) * scale - 1920.).abs() < 0.01);
            let remote = map_desktop_position(
                point(px(100.), px(50.)),
                viewport,
                (1920, 1080),
                Zoom::Actual,
                (300., 100.),
                scale,
                false,
            )
            .unwrap();
            assert_eq!(
                remote,
                ((300. + 100. * scale) as u16, (100. + 50. * scale) as u16)
            );
        }
    }

    #[test]
    fn actual_pixel_hits_follow_painted_pixels_after_fractional_panning_or_centering() {
        for dpi in [1., 1.2, 1.25, 1.5, 1.6, 1.75, 2.] {
            let logical = |physical: f32| px(physical / dpi);
            let viewport = Bounds::new(
                point(logical(2.), logical(1.)),
                size(logical(64.), logical(48.)),
            );
            for (dimensions, pan) in [
                ((80, 60), (0.75, 0.75)),
                ((80, 60), (1.5, 1.5)),
                ((80, 60), (12.5, 10.25)),
                ((80, 60), (30., 30.)),
                ((31, 23), (0., 0.)),
            ] {
                let desktop = desktop_bounds(viewport, dimensions, Zoom::Actual, pan, dpi);
                let painted = tile_bounds(
                    Bounds::new(Point::default(), size(dimensions.0, dimensions.1)),
                    desktop,
                    dimensions,
                    dpi,
                )
                .to_device_pixels(dpi);
                assert_eq!(
                    painted.size,
                    size(dimensions.0, dimensions.1).map(|s| gpui::DevicePixels(i32::from(s)))
                );
                for x in 2..66 {
                    for y in 1..49 {
                        let remote = (x - painted.left().0, y - painted.top().0);
                        let expected = ((0..i32::from(dimensions.0)).contains(&remote.0)
                            && (0..i32::from(dimensions.1)).contains(&remote.1))
                        .then_some((remote.0 as u16, remote.1 as u16));
                        for fraction in [0., 0.75] {
                            let mouse =
                                point(logical(x as f32 + fraction), logical(y as f32 + fraction));
                            assert_eq!(
                                map_desktop_position(
                                    mouse,
                                    viewport,
                                    dimensions,
                                    Zoom::Actual,
                                    pan,
                                    dpi,
                                    false
                                ),
                                expected,
                                "DPI {dpi}, pan {pan:?}, screen ({x}, {y}) + {fraction}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn one_to_one_drag_delivers_each_native_pixel_at_fractional_monitor_dpi() {
        for dpi in [1., 1.2, 1.25, 1.5, 1.6, 1.75, 2.] {
            let logical = |physical: f32| px(physical / dpi);
            let viewport = Bounds::new(
                point(logical(7.), logical(19.)),
                size(logical(600.), logical(320.)),
            );
            for (zoom, dimensions, (left, top)) in [
                (Zoom::Actual, (1021, 513), (42, 51)),
                (Zoom::Dynamic, (600, 320), (0, 0)),
            ] {
                let pan = (f32::from(left), f32::from(top));
                for x in 0..600u16 {
                    let y = x % 320;
                    // Win32 reports integer device pixels. Subpixel events inside the
                    // same pixel must also reach that target without rounding forward.
                    for fraction in [0., 0.75] {
                        let mouse = point(
                            logical(f32::from(7 + x) + fraction),
                            logical(f32::from(19 + y) + fraction),
                        );
                        assert_eq!(
                            map_desktop_position(mouse, viewport, dimensions, zoom, pan, dpi, true),
                            Some((left + x, top + y)),
                            "device scale {dpi}, physical offset ({x}, {y})"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn fitted_pointer_hits_the_first_and_last_painted_pixel_but_never_the_letterbox() {
        for dpi in [1., 1.25, 1.5, 2.] {
            let logical = |pixel: i32| px(pixel as f32 / dpi);
            for extent in [721, 722] {
                for (dimensions, (w, h)) in [
                    ((1920, 1080), (1281, extent)),
                    ((1080, 1920), (extent, 1281)),
                ] {
                    let viewport =
                        Bounds::new(point(logical(7), logical(13)), size(logical(w), logical(h)));
                    for zoom in [Zoom::Fit, Zoom::Dynamic] {
                        let desktop = desktop_bounds(viewport, dimensions, zoom, (0., 0.), dpi);
                        let painted = tile_bounds(
                            Bounds::new(Point::default(), size(dimensions.0, dimensions.1)),
                            desktop,
                            dimensions,
                            dpi,
                        );
                        let physical = |v: Pixels| (f32::from(v) * dpi).round() as i32;
                        let (left, top) = (physical(painted.left()), physical(painted.top()));
                        let (right, bottom) =
                            (physical(painted.right()), physical(painted.bottom()));
                        for (x, y, expected) in [
                            (left, top, Some((0, 0))),
                            (
                                right - 1,
                                bottom - 1,
                                Some((dimensions.0 - 1, dimensions.1 - 1)),
                            ),
                            (left - 1, top, None),
                            (left, top - 1, None),
                            (right, bottom - 1, None),
                            (right - 1, bottom, None),
                        ] {
                            assert_eq!(
                                map_desktop_position(
                                    point(logical(x), logical(y)),
                                    viewport,
                                    dimensions,
                                    zoom,
                                    (0., 0.),
                                    dpi,
                                    false
                                ),
                                expected,
                                "DPI {dpi}, desktop {dimensions:?}, pane {w}×{h}, point {x},{y}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn fitted_native_pointer_positions_reach_the_desktop_edges() {
        for dpi in [1., 1.25, 1.5, 2.] {
            let logical = |p: f32| px(p / dpi);
            // A physical 1280×720 image centered in 723 rows occupies y=12..732.
            let viewport = Bounds::new(
                point(logical(6.), logical(10.)),
                size(logical(1280.), logical(723.)),
            );
            for zoom in [Zoom::Fit, Zoom::Dynamic] {
                let sample = |x, y, drag| {
                    map_desktop_position(
                        point(logical(x), logical(y)),
                        viewport,
                        (3840, 2160),
                        zoom,
                        (0., 0.),
                        dpi,
                        drag,
                    )
                };
                assert_eq!(sample(1285., 731., false), Some((3839, 2159)));
                assert_eq!(sample(6., 12., false), Some((0, 0)));
                assert_eq!(sample(646., 372., false), Some((1920, 1080)));
                assert_eq!(sample(1286., 732., false), None);
                assert_eq!(sample(1286., 732., true), Some((3839, 2159)));
            }
        }
        let one_pixel = Bounds::new(point(px(0.), px(0.)), size(px(1.), px(1.)));
        assert_eq!(
            map_desktop_position(
                one_pixel.origin,
                one_pixel,
                (3, 3),
                Zoom::Fit,
                (0., 0.),
                1.,
                false
            ),
            Some((0, 0))
        );
    }

    #[test]
    fn resized_desktops_keep_the_center_and_edges_reachable_in_fit_modes() {
        for scale in [1., 1.25, 1.5, 2.] {
            for zoom in [Zoom::Fit, Zoom::Dynamic] {
                for dimensions in [(1920, 1080), (1080, 1920), (2560, 1440), (3840, 2160)] {
                    let viewport = Bounds::new(
                        point(px(20.), px(76.)),
                        size(px(1280. / scale), px(720. / scale)),
                    );
                    let desktop = desktop_bounds(viewport, dimensions, zoom, (0., 0.), scale);
                    // Choose centers of source pixels, avoiding ambiguous
                    // fractional boundaries between neighboring pixels.
                    for (x, y) in [
                        (0, 0),
                        (dimensions.0 / 2, dimensions.1 / 2),
                        (dimensions.0 - 1, dimensions.1 - 1),
                    ] {
                        let position = desktop.origin
                            + point(
                                desktop.size.width
                                    * ((f32::from(x) + 0.5) / f32::from(dimensions.0)),
                                desktop.size.height
                                    * ((f32::from(y) + 0.5) / f32::from(dimensions.1)),
                            );
                        assert_eq!(
                            map_desktop_position(
                                position,
                                viewport,
                                dimensions,
                                zoom,
                                (0., 0.),
                                scale,
                                false
                            ),
                            Some((x, y))
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn opaque_solid_desktop_tile_needs_no_atlas_image() {
        let source = Arc::new(RdpTile {
            x: 0,
            y: 0,
            width: 41,
            height: 19,
            pixels: [17, 53, 149, 255].repeat(41 * 19),
        });
        let mut tile = TileImage::new(&source, 1).unwrap();
        let bounds = Bounds::new(point(px(0.), px(0.)), size(px(41.), px(19.)));
        let mut prepared = performance::PreparedTiles::default();
        assert!(matches!(
            tile.prepare_visible(bounds, bounds, &mut prepared).unwrap(),
            Some(TilePaint::Solid(color)) if color == rgb(0x953511)
        ));
        assert!(
            tile.into_images().next().is_none(),
            "a solid fill allocated an atlas image"
        );
    }

    #[test]
    fn every_pixel_including_alpha_must_match_for_a_solid_fill() {
        let bounds = Bounds::new(point(px(0.), px(0.)), size(px(3.), px(2.)));
        for last_pixel in [[12, 23, 47, 255], [11, 23, 47, 254]] {
            let mut pixels = [11, 23, 47, 255].repeat(5);
            pixels.extend(last_pixel);
            let mut image = TileImage::new(
                &Arc::new(RdpTile {
                    x: 0,
                    y: 0,
                    width: 3,
                    height: 2,
                    pixels,
                }),
                1,
            )
            .unwrap();
            let Some(TilePaint::Image(sprite)) = image
                .prepare_visible(bounds, bounds, &mut Default::default())
                .unwrap()
            else {
                panic!("a differing last pixel was lost");
            };
            assert!(sprite.as_bytes(0).unwrap().ends_with(&last_pixel));
        }
    }

    #[test]
    fn unseen_tile_defers_its_padded_sprite_until_display() {
        let source = |pixel: [u8; 4]| {
            Arc::new(RdpTile {
                x: 2,
                y: 0,
                width: 1,
                height: 1,
                pixels: pixel.to_vec(),
            })
        };
        let mut images = DesktopImages::default();
        let mut retired = Vec::new();
        let mut prepared = performance::PreparedTiles::default();
        let bounds = Bounds::new(point(px(2.), px(0.)), size(px(1.), px(1.)));
        let viewport = Bounds::new(point(px(0.), px(0.)), size(px(2.), px(1.)));
        for (sequence, pixel) in [(1, [7, 8, 9, 128]), (2, [3, 5, 7, 128])] {
            images
                .update(sequence, &[source(pixel)], true, &mut retired)
                .unwrap();
            assert!(
                images.tiles[0]
                    .prepare_visible(bounds, viewport, &mut prepared)
                    .unwrap()
                    .is_none()
            );
            assert!(retired.is_empty(), "offscreen update retired a GPU image");
        }
        let viewport = Bounds::new(point(px(1.), px(0.)), size(px(2.), px(1.)));
        let Some(TilePaint::Image(image)) = images.tiles[0]
            .prepare_visible(bounds, viewport, &mut prepared)
            .unwrap()
        else {
            panic!("expected a translucent sprite");
        };
        assert_eq!(image.as_bytes(0).unwrap(), [3, 5, 7, 128].repeat(9));
        let Some(TilePaint::Image(repaint)) = images.tiles[0]
            .prepare_visible(bounds, viewport, &mut prepared)
            .unwrap()
        else {
            panic!("expected the prepared sprite");
        };
        assert!(Arc::ptr_eq(&image, &repaint));

        images.update(3, &[], true, &mut retired).unwrap();
        assert_eq!(retired.len(), 1);
        assert!(Arc::ptr_eq(&retired[0], &image));
    }

    #[test]
    fn fitted_tiles_share_edges_and_cover_partial_edge_tiles() {
        let dimensions = (1531, 1081);
        let device_scale = 1.25;
        let viewport = Bounds::new(point(px(20.5), px(76.25)), size(px(831.25), px(567.75)));
        let desktop = desktop_bounds(viewport, dimensions, Zoom::Fit, (0., 0.), 1.);
        let left = tile_bounds(
            Bounds::new(point(0, 0), size(510, 510)),
            desktop,
            dimensions,
            device_scale,
        );
        let next = tile_bounds(
            Bounds::new(point(510, 0), size(510, 510)),
            desktop,
            dimensions,
            device_scale,
        );
        let bottom = tile_bounds(
            Bounds::new(point(0, 510), size(510, 510)),
            desktop,
            dimensions,
            device_scale,
        );
        let last = tile_bounds(
            Bounds::new(point(1530, 1020), size(1, 61)),
            desktop,
            dimensions,
            device_scale,
        );
        let snap = |point: Point<Pixels>| {
            (point * device_scale).map(|coordinate| coordinate.round()) / device_scale
        };
        assert_eq!(left.origin, snap(desktop.origin));
        assert_eq!(left.right(), next.left());
        assert_eq!(left.bottom(), bottom.top());
        assert_eq!(last.bottom_right(), snap(desktop.bottom_right()));
    }

    #[test]
    fn invalid_tile_dimensions_and_buffers_are_rejected_before_sampling() {
        for (width, height, pixels) in [
            (0, 1, vec![]),
            (1, 0, vec![]),
            (2, 2, vec![0; 4]),
            (2, 1, vec![0; 12]),
            (u16::MAX, u16::MAX, vec![]),
        ] {
            let tile = RdpTile {
                x: 0,
                y: 0,
                width,
                height,
                pixels,
            };
            assert!(tile_buffer(&tile).is_err());
        }
    }

    #[test]
    fn tile_gutter_repeats_edges_and_corners() {
        let tile = RdpTile {
            x: 0,
            y: 0,
            width: 2,
            height: 2,
            pixels: vec![1, 2, 3, 255, 4, 5, 6, 255, 7, 8, 9, 255, 10, 11, 12, 255],
        };
        let buffer = tile_buffer(&tile).unwrap();
        assert_eq!(buffer.dimensions(), (4, 4));
        for y in 0..4 {
            for x in 0..4 {
                let source_x = usize::from(x >= 2);
                let source_y = usize::from(y >= 2);
                let offset = (source_y * 2 + source_x) * 4;
                assert_eq!(buffer.get_pixel(x, y).0, tile.pixels[offset..offset + 4]);
            }
        }
    }

    #[test]
    fn desktop_tiles_keep_one_to_one_texels_at_fractional_monitor_dpi() {
        let dimensions = (1021, 97);
        for dpi in [1., 1.2, 1.25, 1.5, 1.6, 1.75, 2.] {
            for x in [-513_i32, -82, -3, 0, 3, 7, 58, 82, 131] {
                let pan = (-x).max(0) as f32;
                let viewport = Bounds::new(
                    point(px(x.max(0) as f32 / dpi), px(7. / dpi)),
                    size(
                        px((f32::from(dimensions.0) - pan) / dpi),
                        px(f32::from(dimensions.1) / dpi),
                    ),
                );
                let desktop = desktop_bounds(viewport, dimensions, Zoom::Actual, (pan, 0.), dpi);
                for (left, width) in [(0, 510), (510, 510), (1020, 1)] {
                    let region = Bounds::new(point(left, 0), size(width, dimensions.1));
                    let core = tile_bounds(region, desktop, dimensions, dpi);
                    // GPUI snaps the image origin and size separately before rasterization.
                    let rendered = desktop_tile_image_bounds(core, region.size, dpi)
                        .scale(dpi)
                        .map_origin(|value| value.floor())
                        .map_size(|value| value.ceil());
                    let expected = Bounds::new(
                        point(px((x + i32::from(left) - 1) as f32), px(6.)),
                        size(px(f32::from(width) + 2.), px(f32::from(dimensions.1) + 2.)),
                    )
                    .scale(1.);
                    assert_eq!(
                        rendered, expected,
                        "DPI {dpi}, desktop origin {x}, tile {left}"
                    );
                }
            }
        }
    }

    #[test]
    fn fitted_tile_keeps_its_center_pixel_at_the_displayed_center() {
        let mut tile = RdpTile {
            x: 0,
            y: 0,
            width: 9,
            height: 9,
            pixels: [0, 0, 0, 255].repeat(81),
        };
        tile.pixels[(4 * 9 + 4) * 4] = 255;
        let texture = tile_buffer(&tile).unwrap();
        for dpi in [1., 1.25, 1.5] {
            for side in [3., 5., 9., 11., 19.] {
                let viewport = Bounds::new(
                    point(px(7. / dpi), px(17. / dpi)),
                    size(px(side / dpi), px(side / dpi)),
                );
                let desktop = desktop_bounds(viewport, (9, 9), Zoom::Fit, (0., 0.), dpi);
                let region = Bounds::new(point(0, 0), size(9, 9));
                let core = tile_bounds(region, desktop, (9, 9), dpi);
                let sprite = desktop_tile_image_bounds(core, region.size, dpi)
                    .scale(dpi)
                    .map_origin(|p| p.floor())
                    .map_size(|n| n.ceil());
                // GPUI linearly samples the padded texture across these device bounds.
                let source_x = ((px(7. + side / 2.).scale(1.) - sprite.left()) / sprite.size.width)
                    * texture.width() as f32
                    - 0.5;
                let source_y = ((px(17. + side / 2.).scale(1.) - sprite.top())
                    / sprite.size.height)
                    * texture.height() as f32
                    - 0.5;
                assert_eq!((source_x, source_y), (5., 5.), "DPI {dpi}, side {side}");
                assert_eq!(texture.get_pixel(source_x as u32, source_y as u32)[0], 255);
            }
        }
    }

    #[test]
    fn padded_images_cover_snapped_tiles_after_gpui_rounding() {
        let dimensions = (1531, 1081);
        for device_scale in [1., 1.2, 1.25, 1.5, 1.6, 1.75, 2.] {
            for zoom in [0.8 / 510., 0.3, 0.8, 1., 1.25, 2.6] {
                let desktop = Bounds::new(
                    point(px(0.8), px(0.8)),
                    size(
                        px(f32::from(dimensions.0) * zoom),
                        px(f32::from(dimensions.1) * zoom),
                    ),
                );
                for region in [
                    Bounds::new(point(0, 0), size(510, 510)),
                    Bounds::new(point(510, 510), size(510, 510)),
                    Bounds::new(point(1530, 1020), size(1, 61)),
                ] {
                    let core = tile_bounds(region, desktop, dimensions, device_scale);
                    if core.is_empty() {
                        continue;
                    }
                    let image = desktop_tile_image_bounds(core, region.size, device_scale)
                        .scale(device_scale)
                        .map_origin(|coordinate| coordinate.floor())
                        .map_size(|length| length.ceil());
                    let clip = core.scale(device_scale);
                    assert!(image.left() <= clip.left());
                    assert!(image.top() <= clip.top());
                    assert!(image.right() >= clip.right());
                    assert!(image.bottom() >= clip.bottom());
                }
            }
        }
    }

    #[test]
    fn subpixel_edge_tiles_can_collapse_without_painting() {
        let region = Bounds::new(point(510, 0), size(1, 510));
        let desktop = Bounds::new(point(px(0.), px(0.)), size(px(51.1), px(51.)));
        let core = tile_bounds(region, desktop, (511, 510), 1.);
        assert!(core.is_empty());
    }

    #[test]
    fn panned_tiles_exclude_offscreen_regions_and_clip_partial_tiles() {
        let dimensions = (1920, 1080);
        let viewport = Bounds::new(point(px(10.), px(20.)), size(px(800.), px(600.)));
        let desktop = desktop_bounds(viewport, dimensions, Zoom::Actual, (1000., 480.), 1.);
        let first = tile_bounds(
            Bounds::new(point(0, 0), size(512, 512)),
            desktop,
            dimensions,
            1.,
        );
        let last = tile_bounds(
            Bounds::new(point(1536, 1024), size(384, 56)),
            desktop,
            dimensions,
            1.,
        );
        let visible = desktop.intersect(&viewport);
        assert!(!first.intersects(&visible));
        assert!(last.intersects(&visible));
        assert_eq!(last.intersect(&visible).size, size(px(264.), px(56.)));
    }

    #[test]
    fn fit_coordinates_exclude_letterbox_and_include_viewport_origin() {
        let viewport = Bounds::new(point(px(20.), px(76.)), size(px(800.), px(600.)));
        let image = desktop_bounds(viewport, (1920, 1080), Zoom::Fit, (0., 0.), 1.);
        assert_eq!(image.origin, point(px(20.), px(151.)));
        assert_eq!(
            map_position(
                point(px(420.), px(376.)),
                viewport,
                image,
                (1920, 1080),
                false
            ),
            Some((960, 540))
        );
        assert_eq!(
            map_position(
                point(px(100.), px(80.)),
                viewport,
                image,
                (1920, 1080),
                false
            ),
            None
        );
        assert_eq!(
            map_position(
                point(px(1000.), px(1000.)),
                viewport,
                image,
                (1920, 1080),
                true
            ),
            Some((1919, 1079))
        );
    }

    #[test]
    fn captured_pointer_stays_on_the_visible_part_of_a_panned_desktop() {
        let viewport = Bounds::new(point(px(10.), px(20.)), size(px(320.), px(180.)));
        let dimensions = (1920, 1080);
        let pan = (200., 150.);
        // The horizontal clip ends at device x=412.5. The origin is painted
        // at -188, so device x=412 hits remote x=600 just before the edge.
        let dpi = 1.25;
        let desktop = desktop_bounds(viewport, dimensions, Zoom::Actual, pan, dpi);
        let tile = tile_bounds(
            Bounds::new(point(0, 0), size(512, 512)),
            desktop,
            dimensions,
            dpi,
        );
        assert_eq!(tile.to_device_pixels(dpi).left(), DevicePixels(-188));
        assert_eq!(
            map_desktop_position(
                point(px(412. / dpi), px(249. / dpi)),
                viewport,
                dimensions,
                Zoom::Actual,
                pan,
                dpi,
                false
            ),
            Some((600, 374))
        );
        for (position, expected) in [
            (point(px(-90.), px(-50.)), (200, 150)),
            (viewport.bottom_right(), (600, 374)),
            (point(px(830.), px(650.)), (600, 374)),
        ] {
            assert_eq!(
                map_desktop_position(
                    position,
                    viewport,
                    dimensions,
                    Zoom::Actual,
                    pan,
                    1.25,
                    true
                ),
                Some(expected)
            );
            assert_eq!(
                map_desktop_position(
                    position,
                    viewport,
                    dimensions,
                    Zoom::Actual,
                    pan,
                    1.25,
                    false
                ),
                None
            );
        }
        let partial = Bounds::new(viewport.origin, size(px(320.5), px(180.5)));
        assert_eq!(
            map_desktop_position(
                partial.bottom_right(),
                partial,
                dimensions,
                Zoom::Actual,
                pan,
                1.25,
                true
            ),
            Some((601, 375))
        );
    }

    #[test]
    fn actual_pixels_map_pan_without_losing_remote_coordinates() {
        let viewport = Bounds::new(point(px(10.), px(20.)), size(px(800.), px(600.)));
        let image = desktop_bounds(viewport, (1920, 1080), Zoom::Actual, (1000., 480.), 1.);
        assert_eq!(
            map_position(
                point(px(10.), px(20.)),
                viewport,
                image,
                (1920, 1080),
                false
            ),
            Some((1000, 480))
        );
        assert_eq!(
            map_position(
                point(px(810.), px(620.)),
                viewport,
                image,
                (1920, 1080),
                true
            ),
            Some((1799, 1079))
        );
    }
}

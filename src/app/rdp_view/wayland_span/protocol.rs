use super::{Callback, Output, ScreenMode, SpanEvent, State};
use wayland_client::{
    Connection, Dispatch, QueueHandle, WEnum, delegate_noop,
    protocol::{
        wl_buffer, wl_callback, wl_compositor, wl_output, wl_registry, wl_shm, wl_shm_pool,
        wl_surface,
    },
};
use wayland_protocols::{
    wp::viewporter::client::{wp_viewport, wp_viewporter},
    xdg::{
        shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base},
        xdg_output::zv1::client::{zxdg_output_manager_v1, zxdg_output_v1},
    },
};

impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => match interface.as_str() {
                "wl_compositor" if version >= 4 => {
                    state.compositor = Some(registry.bind(name, 4, qh, ()))
                }
                "xdg_wm_base" => state.wm = Some(registry.bind(name, version.min(6), qh, ())),
                "wl_shm" => state.shm = Some(registry.bind(name, 1, qh, ())),
                "wp_viewporter" => state.viewporter = Some(registry.bind(name, 1, qh, ())),
                "wp_cursor_shape_manager_v1" => state.cursor.bind_shape_manager(registry, name, qh),
                "zxdg_output_manager_v1" => {
                    state.descriptions = Some(registry.bind(name, version.min(3), qh, ()))
                }
                "wl_output" => {
                    state.outputs.insert(
                        name,
                        Output {
                            handle: registry.bind(name, version.min(4), qh, name),
                            connector: String::new(),
                            pixels: [0; 2],
                            interval: None,
                            rotated: false,
                            logical: None,
                            origin: None,
                        },
                    );
                }
                _ => state.input.global(registry, name, &interface, version, qh),
            },
            wl_registry::Event::GlobalRemove { name } => {
                let removed = state.outputs.remove(&name);
                if removed.is_some_and(|o| state.selected.contains_key(&o.connector))
                    || state.input.global_remove(name)
                {
                    state.events.push(SpanEvent::Exit)
                }
            }
            _ => (),
        }
    }
}
impl Dispatch<wl_callback::WlCallback, Callback> for State {
    fn event(
        state: &mut Self,
        _: &wl_callback::WlCallback,
        _: wl_callback::Event,
        kind: &Callback,
        conn: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match *kind {
            Callback::Registry => {
                if let Some(manager) = &state.descriptions {
                    for (&id, output) in &state.outputs {
                        manager.get_xdg_output(&output.handle, qh, id);
                    }
                }
                conn.display().sync(qh, Callback::Outputs);
            }
            Callback::Outputs => {
                if let Err(e) = state.create_screens(qh) {
                    state.error = Some(e)
                }
                for id in state.screens.iter().map(|s| s.output).collect::<Vec<_>>() {
                    state.mode_changed(id)
                }
            }
            Callback::Repaint(index) => {
                if let Some(s) = state.screens.get_mut(index) {
                    s.ready = true;
                    if let Some(token) = s.submitted.take() {
                        s.painted = Some(token)
                    }
                }
            }
        }
    }
}
impl Dispatch<wl_output::WlOutput, u32> for State {
    fn event(
        state: &mut Self,
        _: &wl_output::WlOutput,
        event: wl_output::Event,
        id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(o) = state.outputs.get_mut(id) else {
            return;
        };
        match event {
            wl_output::Event::Name { name } => o.connector = name,
            wl_output::Event::Mode {
                flags: WEnum::Value(flags),
                width,
                height,
                refresh,
            } if flags.contains(wl_output::Mode::Current) => {
                o.pixels = [width, height];
                // wl_output.mode reports millihertz, or zero for an unknown rate.
                o.interval =
                    (refresh > 0).then(|| std::time::Duration::from_secs(1000) / refresh as u32);
            }
            wl_output::Event::Geometry {
                transform: WEnum::Value(t),
                ..
            } => o.rotated = (t as u32) % 2 == 1,
            wl_output::Event::Done => state.mode_changed(*id),
            _ => (),
        }
    }
}
impl Dispatch<zxdg_output_v1::ZxdgOutputV1, u32> for State {
    fn event(
        state: &mut Self,
        _: &zxdg_output_v1::ZxdgOutputV1,
        event: zxdg_output_v1::Event,
        id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(o) = state.outputs.get_mut(id) else {
            return;
        };
        match event {
            zxdg_output_v1::Event::Name { name } => o.connector = name,
            zxdg_output_v1::Event::LogicalPosition { x, y } => o.origin = Some([x, y]),
            zxdg_output_v1::Event::LogicalSize { width, height } if width > 0 && height > 0 => {
                o.logical = Some([width, height])
            }
            _ => (),
        }
    }
}
impl Dispatch<xdg_wm_base::XdgWmBase, ()> for State {
    fn event(
        _: &mut Self,
        wm: &xdg_wm_base::XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm.pong(serial)
        }
    }
}
impl Dispatch<xdg_toplevel::XdgToplevel, usize> for State {
    fn event(
        state: &mut Self,
        _: &xdg_toplevel::XdgToplevel,
        event: xdg_toplevel::Event,
        index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(s) = state.screens.get_mut(*index) else {
            return;
        };
        match event {
            xdg_toplevel::Event::Close => state.events.push(SpanEvent::Exit),
            xdg_toplevel::Event::Configure {
                width,
                height,
                states,
            } => {
                let states = states.as_chunks::<4>().0;
                let contains =
                    |state: xdg_toplevel::State| states.contains(&(state as u32).to_ne_bytes());
                // A compositor can send several proposals before the
                // xdg_surface.configure serial commits the last one.
                let mode = if !contains(xdg_toplevel::State::Fullscreen) {
                    ScreenMode::Windowed
                } else if contains(xdg_toplevel::State::Suspended) {
                    ScreenMode::Suspended
                } else {
                    ScreenMode::Fullscreen
                };
                let size = if width > 0 && height > 0 {
                    [width, height]
                } else {
                    s.logical
                };
                s.pending = Some((size, mode));
            }
            _ => (),
        }
    }
}
impl Dispatch<xdg_surface::XdgSurface, usize> for State {
    fn event(
        state: &mut Self,
        surface: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        index: &usize,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event
            && let Some(s) = state.screens.get_mut(*index)
        {
            surface.ack_configure(serial);
            let Some((logical, mode)) = s.pending.take() else {
                return;
            };
            let previous = std::mem::replace(&mut s.mode, mode);
            if previous.fullscreen() && !mode.fullscreen() {
                state.error = Some(anyhow::anyhow!(
                    "Compositor left fullscreen on the selected display"
                ));
                return;
            }
            if logical != s.logical {
                s.logical = logical;
                s.sequence = None;
            }
            s.viewport.set_destination(s.logical[0], s.logical[1]);
            // Some compositors confirm fullscreen only after the first commit.
            // Map an opaque pixel first. No desktop pixels leave the client
            // until the compositor confirms fullscreen on the requested output.
            if previous == ScreenMode::Unmapped
                && let Some(shm) = &state.shm
            {
                let black = crate::app::wayland_bitmap::Argb8888 {
                    pixels: &[0, 0, 0, 255],
                    width: 1,
                    height: 1,
                    scale: 1,
                };
                match black.attach(shm, &s.surface, qh, ()) {
                    Ok(buffer) => buffer.destroy(),
                    Err(error) => state.error = Some(error),
                }
            }
        }
    }
}
impl Dispatch<wl_surface::WlSurface, ()> for State {
    fn event(
        state: &mut Self,
        surface: &wl_surface::WlSurface,
        event: wl_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(screen) = state.screens.iter_mut().find(|s| s.surface == *surface) else {
            return;
        };
        let Some(target) = state.outputs.get(&screen.output) else {
            return;
        };
        match event {
            wl_surface::Event::Enter { output } if output == target.handle => screen.entered = true,
            wl_surface::Event::Leave { output } if output == target.handle => {
                screen.entered = false
            }
            _ => {}
        }
    }
}
delegate_noop!(State: ignore wl_buffer::WlBuffer);
impl Dispatch<wl_buffer::WlBuffer, (usize, usize)> for State {
    fn event(
        state: &mut Self,
        _: &wl_buffer::WlBuffer,
        _: wl_buffer::Event,
        &(screen, slot): &(usize, usize),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let Some(b) = state
            .screens
            .get_mut(screen)
            .and_then(|s| s.buffers.get_mut(slot))
        {
            b.busy = false
        }
    }
}
delegate_noop!(State: ignore wl_compositor::WlCompositor);
delegate_noop!(State: ignore wl_shm::WlShm);
delegate_noop!(State: ignore wl_shm_pool::WlShmPool);
delegate_noop!(State: ignore wp_viewport::WpViewport);
delegate_noop!(State: ignore wp_viewporter::WpViewporter);
delegate_noop!(State: ignore zxdg_output_manager_v1::ZxdgOutputManagerV1);

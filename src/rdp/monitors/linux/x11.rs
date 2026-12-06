use super::Output;
use std::sync::{Arc, atomic::AtomicBool};
use x11rb::{
    connection::Connection,
    protocol::randr::{ConnectionExt, Rotation, SetConfig},
    resource_manager,
};

pub(super) fn outputs() -> Option<Vec<Output>> {
    let (conn, screen) =
        crate::x11_connection::connect_to_screen(&Arc::new(AtomicBool::new(false))).ok()?;
    let root = conn.setup().roots.get(screen)?.root;
    let resources = conn
        .randr_get_screen_resources_current(root)
        .ok()?
        .reply()
        .ok()?;
    let primary = conn
        .randr_get_output_primary(root)
        .ok()?
        .reply()
        .ok()?
        .output;
    // X11 desktop applications conventionally share one effective font DPI.
    // Millimetre EDID dimensions alone do not describe the user's chosen scale.
    let scale = resource_manager::new_from_resource_manager(&conn)
        .ok()
        .flatten()
        .and_then(|db| db.get_value::<f64>("Xft.dpi", "Xft.dpi").ok().flatten())
        .filter(|dpi| dpi.is_finite() && *dpi > 0.0)
        .map_or(100, |dpi| {
            (dpi * 100.0 / 96.0).round().clamp(100., 500.) as u32
        });
    let mut outputs = Vec::new();
    for crtc in resources.crtcs {
        let info = conn
            .randr_get_crtc_info(crtc, resources.config_timestamp)
            .ok()?
            .reply()
            .ok()?;
        if info.status != SetConfig::SUCCESS {
            return None;
        }
        if info.mode == 0 || info.outputs.is_empty() {
            continue;
        }
        let width = i32::from(info.width);
        let height = i32::from(info.height);
        for id in info.outputs {
            let output = conn
                .randr_get_output_info(id, resources.config_timestamp)
                .ok()?
                .reply()
                .ok()?;
            if output.status != SetConfig::SUCCESS {
                return None;
            }
            let name = String::from_utf8(output.name).ok()?;
            let rotation = info.rotation;
            let orientation = if rotation.contains(Rotation::ROTATE90) {
                270
            } else if rotation.contains(Rotation::ROTATE180) {
                180
            } else if rotation.contains(Rotation::ROTATE270) {
                90
            } else {
                0
            };
            outputs.push(Output {
                id: name.clone(),
                name,
                logical: [i32::from(info.x), i32::from(info.y), width, height],
                pixels: [width, height],
                orientation,
                scale,
                primary: primary == id,
            });
        }
    }
    Some(outputs)
}

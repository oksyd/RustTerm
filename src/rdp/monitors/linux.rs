use super::Display;
use std::collections::{HashSet, VecDeque};

mod wayland;
mod x11;

pub fn attached() -> Vec<Display> {
    snapshot().displays
}

pub(super) fn snapshot() -> super::Snapshot {
    // Match the desktop's compositor preference, including empty display names.
    let configured = |name| std::env::var_os(name).is_some_and(|value| !value.is_empty());
    let (outputs, wayland) = if configured("WAYLAND_DISPLAY") {
        wayland::outputs()
            .map(|(outputs, conn)| (outputs, Some(conn)))
            .unwrap_or_default()
    } else if configured("DISPLAY") {
        (x11::outputs().unwrap_or_default(), None)
    } else {
        Default::default()
    };
    super::Snapshot {
        displays: arrange(outputs),
        wayland,
    }
}

/// Wayland places outputs in logical coordinates but RDP monitors share a
/// physical-pixel coordinate space. Both rectangles are in desktop orientation.
struct Output {
    id: String,
    name: String,
    logical: [i32; 4], // x, y, width, height
    pixels: [i32; 2],
    orientation: u16,
    scale: u32,
    primary: bool,
}

fn arrange(mut outputs: Vec<Output>) -> Vec<Display> {
    outputs.retain(|output| {
        !output.id.is_empty()
            && output.pixels.iter().all(|size| *size > 0)
            && output.logical[2..].iter().all(|size| *size > 0)
    });
    outputs.sort_by(|a, b| {
        let key = |o: &Output| (!o.primary, o.logical[..2] != [0, 0], o.logical);
        key(a).cmp(&key(b)).then_with(|| a.id.cmp(&b.id))
    });
    // Mirrored connectors show the same logical monitor. Expose it once.
    let mut seen = HashSet::new();
    outputs.retain(|o| seen.insert(o.logical));
    let origins = pixel_origins(&outputs);
    outputs
        .into_iter()
        .zip(origins)
        .enumerate()
        .map(|(index, (output, [x, y]))| {
            let [w, h] = output.pixels;
            Some(Display {
                id: output.id,
                name: output.name,
                bounds: [
                    i32::try_from(x).ok()?,
                    i32::try_from(y).ok()?,
                    i32::try_from(x + i64::from(w)).ok()?,
                    i32::try_from(y + i64::from(h)).ok()?,
                ],
                primary: index == 0,
                scale: output.scale,
                orientation: output.orientation,
            })
        })
        .collect::<Option<Vec<_>>>()
        .unwrap_or_default()
}

fn pixel_origins(outputs: &[Output]) -> Vec<[i64; 2]> {
    if outputs.iter().all(|o| o.logical[2..] == o.pixels) {
        return outputs
            .iter()
            .map(|o| [i64::from(o.logical[0]), i64::from(o.logical[1])])
            .collect();
    }
    let mut origins = vec![None; outputs.len()];
    for (start, output) in outputs.iter().enumerate() {
        if origins[start].is_some() {
            continue;
        }
        // Disconnected logical islands cannot form one RDP selection. Retain
        // each for individual selection, keeping a gap between the islands.
        let x = origins
            .iter()
            .zip(outputs)
            .filter_map(|(p, o)| p.map(|p: [i64; 2]| p[0] + i64::from(o.pixels[0]) + 1))
            .max()
            .unwrap_or(i64::from(output.logical[0]));
        let origin = [x, i64::from(output.logical[1])];
        origins[start] = Some(origin);
        let mut pending = VecDeque::from([(start, origin)]);
        while let Some((from, pos)) = pending.pop_front() {
            for (index, next) in outputs.iter().enumerate() {
                if origins[index].is_none()
                    && let Some(origin) = adjacent_origin(&outputs[from], pos, next)
                {
                    origins[index] = Some(origin);
                    pending.push_back((index, origin));
                }
            }
        }
    }
    origins.into_iter().flatten().collect()
}

fn adjacent_origin(from: &Output, origin: [i64; 2], to: &Output) -> Option<[i64; 2]> {
    let a = from.logical.map(i64::from);
    let b = to.logical.map(i64::from);
    for axis in [0, 1] {
        let cross = 1 - axis;
        let end_a = a[cross] + a[cross + 2];
        let end_b = b[cross] + b[cross + 2];
        if end_a.min(end_b) <= a[cross].max(b[cross]) {
            continue;
        }
        let mut pos = origin;
        if b[axis] == a[axis] + a[axis + 2] {
            pos[axis] += i64::from(from.pixels[axis]);
        } else if a[axis] == b[axis] + b[axis + 2] {
            pos[axis] -= i64::from(to.pixels[axis]);
        } else {
            continue;
        }
        let offset = b[cross] - a[cross];
        pos[cross] += if offset != 0 && end_a == end_b {
            i64::from(from.pixels[cross]) - i64::from(to.pixels[cross])
        } else if offset >= 0 {
            offset * i64::from(from.pixels[cross]) / a[cross + 2]
        } else {
            offset * i64::from(to.pixels[cross]) / b[cross + 2]
        };
        return Some(pos);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rdp::monitors::PhysicalLayout;

    #[test]
    #[ignore = "requires a live Linux desktop with an RDP-sized output"]
    fn native_output_selection_matches_a_second_compositor_snapshot() {
        let displays = attached();
        let primary = displays.iter().find(|d| d.primary).expect("primary output");
        let layout = PhysicalLayout::resolve(&displays, std::slice::from_ref(&primary.id)).unwrap();
        assert!(layout.matches_attached(&attached()));
        eprintln!(
            "Connected outputs: {}, selected mode: {} × {}, scale: {}%",
            displays.len(),
            layout.size.0,
            layout.size.1,
            primary.scale
        );
    }

    fn output(id: &str, logical: [i32; 4], pixels: [i32; 2]) -> Output {
        Output {
            id: id.into(),
            name: id.into(),
            logical,
            pixels,
            orientation: 0,
            scale: (100 * pixels[0] / logical[2]) as u32,
            primary: id == "internal",
        }
    }

    #[test]
    fn selected_connectors_retain_native_resolution_and_shared_edges_at_different_scales() {
        let displays = arrange(vec![
            output("left", [-1920, -120, 1920, 1200], [1920, 1200]),
            output("internal", [0, 0, 1920, 1080], [3840, 2160]),
            output("right", [1920, 0, 2048, 1152], [2560, 1440]),
        ]);
        let layout =
            PhysicalLayout::resolve(&displays, &["right".into(), "internal".into()]).unwrap();
        assert_eq!(layout.size, (6400, 2160));
        assert_eq!(layout.monitors[1].left, -3840);
        assert_eq!(layout.monitors[0].scale, 125);
        assert_eq!(
            layout.client_rects().collect::<Vec<_>>(),
            [[3840, 0, 6400, 1440], [0, 0, 3840, 2160]]
        );
        assert!(PhysicalLayout::resolve(&displays, &["left".into(), "right".into()]).is_err());
        assert_eq!(
            displays.iter().find(|d| d.id == "left").unwrap().bounds,
            [-1920, 960, 0, 2160]
        );
    }

    #[test]
    fn mirrored_outputs_share_one_desktop_and_missing_outputs_are_not_substituted() {
        let displays = arrange(vec![
            output("external", [0, 0, 1920, 1080], [1920, 1080]),
            output("internal", [0, 0, 1920, 1080], [3840, 2160]),
        ]);
        assert_eq!(displays.len(), 1);
        assert_eq!(displays[0].id, "internal");
        assert!(PhysicalLayout::resolve(&displays, &["removed".into()]).is_err());
    }
}

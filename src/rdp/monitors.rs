//! Physical monitor selection for full desktop sessions. Display identities
//! persist in profiles. Re-read coordinates and DPI after a topology change.
use super::{RdpConfig, RdpError, Result};
use rustrdp::Monitor;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(windows)]
pub mod windows;

#[derive(Clone, Debug)]
pub struct Display {
    pub id: String,
    pub name: String,
    /// Desktop pixel coordinates, with exclusive right and bottom edges.
    /// For mixed-DPI Wayland outputs, these preserve logically shared edges.
    pub bounds: [i32; 4],
    pub primary: bool,
    pub scale: u32,
    pub orientation: u16,
}

/// Only full desktops with a physical display selection need a local query.
pub fn selection(config: &RdpConfig) -> Option<&[String]> {
    config
        .local_monitors
        .as_deref()
        .filter(|_| config.remote_app.is_none())
}

#[cfg(target_os = "linux")]
pub use linux::attached;
#[cfg(windows)]
pub use windows::attached;
#[cfg(not(any(windows, target_os = "linux")))]
pub fn attached() -> Vec<Display> {
    Vec::new()
}

/// A display query with an idle, event-driven watch. On Wayland the query owns
/// a dedicated connection bound only to the registry and output objects.
pub struct Snapshot {
    pub displays: Vec<Display>,
    #[cfg(target_os = "linux")]
    wayland: Option<wayland_client::Connection>,
}

impl Snapshot {
    pub fn capture() -> Self {
        #[cfg(target_os = "linux")]
        {
            linux::snapshot()
        }
        #[cfg(not(target_os = "linux"))]
        {
            Self {
                displays: attached(),
            }
        }
    }

    pub async fn changed(self, native: &mut tokio::sync::watch::Receiver<()>) -> bool {
        #[cfg(target_os = "linux")]
        if let Some(connection) = self.wayland
            && let Ok(source) = async_io::Async::new(connection)
        {
            // A fresh snapshot binds any newly added outputs and drops the
            // previous socket. No periodic compositor queries are needed.
            return tokio::select! {
                ready = source.readable() => ready.is_ok(),
                changed = native.changed() => changed.is_ok(),
            };
        }
        native.changed().await.is_ok()
    }
}

/// Horizontally aligned, equal-sized displays used by a virtual monitor profile.
pub fn virtual_layout(count: u8, width: u16, height: u16, scale: u32) -> Vec<Monitor> {
    (0..count)
        .map(|index| Monitor {
            left: i32::from(width) * i32::from(index),
            primary: index == 0,
            scale,
            ..Monitor::primary(width, height)
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PhysicalLayout {
    pub(super) monitors: Vec<Monitor>,
    display_ids: Vec<String>,
    /// Physical bounding rectangle in local virtual screen coordinates.
    bounds: [i32; 4],
    pub(super) size: (u16, u16),
}

impl PhysicalLayout {
    /// Follow hotplug without extending an explicit selection to other displays.
    /// The first remaining selected display becomes the temporary primary.
    pub fn connected(displays: &[Display], selected: &[String]) -> Result<Self> {
        if selected.is_empty() {
            return Self::resolve(displays, &[]);
        }
        let present: Vec<_> = selected
            .iter()
            .filter(|id| displays.iter().any(|display| display.id == **id))
            .cloned()
            .collect();
        if present.is_empty() {
            return Err(RdpError::MonitorSelection);
        }
        Self::resolve(displays, &present)
    }

    pub fn monitors(&self) -> &[Monitor] {
        &self.monitors
    }

    pub fn size(&self) -> (u16, u16) {
        self.size
    }

    pub fn primary_scale(&self) -> u32 {
        self.monitors.first().map_or(100, |primary| primary.scale)
    }

    /// Resolve in selection order. MS-RDPBCGR monitor coordinates are relative
    /// to the selected primary. Pointer and framebuffer coordinates instead
    /// start at the top-left of the combined bounding rectangle.
    pub fn resolve(displays: &[Display], selected: &[String]) -> Result<Self> {
        let chosen: Vec<_> = if selected.is_empty() {
            let mut chosen: Vec<_> = displays.iter().collect();
            chosen.sort_by_key(|display| !display.primary);
            chosen
        } else {
            selected
                .iter()
                .map(|id| {
                    displays
                        .iter()
                        .find(|display| &display.id == id)
                        .ok_or(RdpError::MonitorSelection)
                })
                .collect::<Result<_>>()?
        };
        let first = chosen.first().ok_or(RdpError::MonitorSelection)?;
        let [x, y, ..] = first.bounds;
        let mut left = x;
        let mut top = y;
        let mut monitors = Vec::with_capacity(chosen.len());
        let mut display_ids = Vec::with_capacity(chosen.len());
        for (index, display) in chosen.into_iter().enumerate() {
            let [l, t, r, b] = display.bounds;
            let width = u16::try_from(i64::from(r) - i64::from(l))
                .map_err(|_| RdpError::MonitorSelection)?;
            let height = u16::try_from(i64::from(b) - i64::from(t))
                .map_err(|_| RdpError::MonitorSelection)?;
            monitors.push(Monitor {
                left: l.checked_sub(x).ok_or(RdpError::MonitorSelection)?,
                top: t.checked_sub(y).ok_or(RdpError::MonitorSelection)?,
                width,
                height,
                primary: index == 0,
                scale: display.scale,
                orientation: display.orientation,
            });
            display_ids.push(display.id.clone());
            left = left.min(l);
            top = top.min(t);
        }
        let size = rustrdp::monitor::validate(&monitors, super::protocol::desktop_limits())
            .map_err(|_| RdpError::MonitorSelection)?;
        Ok(Self {
            monitors,
            display_ids,
            bounds: [left, top, left + i32::from(size.0), top + i32::from(size.1)],
            size,
        })
    }

    /// A topology change may put a different display at the same coordinates.
    /// Reuse a span only while every originally selected display is still there.
    pub fn matches_attached(&self, displays: &[Display]) -> bool {
        Self::resolve(displays, &self.display_ids).is_ok_and(|current| current == *self)
    }

    /// Exclusive bounds of the complete layout in desktop pixels.
    pub fn bounds(&self) -> [i32; 4] {
        self.bounds
    }

    /// Connector identities in the same order as the remote monitor rectangles.
    pub fn display_ids(&self) -> &[String] {
        &self.display_ids
    }

    /// Only anchor fullscreen controls to the remote primary when the local
    /// window actually spans the negotiated desktop.
    pub fn primary_viewport(&self, pixels: (u32, u32)) -> Option<[i32; 4]> {
        if pixels == (u32::from(self.size.0), u32::from(self.size.1)) {
            self.client_rects().next()
        } else {
            None
        }
    }

    /// Monitor rectangles in client pixels of the combined fullscreen window.
    pub fn client_rects(&self) -> impl Iterator<Item = [i32; 4]> + '_ {
        let x = self.monitors.iter().map(|m| m.left).min().unwrap_or(0);
        let y = self.monitors.iter().map(|m| m.top).min().unwrap_or(0);
        self.monitors.iter().map(move |m| {
            let (l, t) = (m.left - x, m.top - y);
            [l, t, l + i32::from(m.width), t + i32::from(m.height)]
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn display(id: &str, bounds: [i32; 4], scale: u32) -> Display {
        Display {
            id: id.into(),
            name: id.into(),
            bounds,
            primary: id == "laptop",
            orientation: 0,
            scale,
        }
    }

    #[test]
    fn only_physical_desktops_use_the_supplied_display_snapshot() {
        use crate::config::Secret;
        use crate::rdp::{RdpClient, RdpDirectories, RdpLocalDevices};
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        for physical in [false, true] {
            let config = RdpConfig {
                host: "127.0.0.1".into(),
                port: listener.local_addr().unwrap().port(),
                username: "test".into(),
                local_monitors: physical.then(|| vec!["laptop".into()]),
                ..Default::default()
            };
            let handle = RdpClient::connect_with_display_query(
                config,
                Secret::new(String::new()),
                RdpDirectories::default(),
                None,
                RdpLocalDevices::default(),
                None,
                || {
                    assert!(physical, "single-window launch queried local monitors");
                    vec![display("laptop", [0, 0, 1920, 1080], 125)]
                },
            )
            .unwrap();
            handle.close();
            assert_eq!(
                handle
                    .physical_layout
                    .map(|layout| (layout.size(), layout.primary_scale())),
                physical.then_some(((1920, 1080), 125))
            );
        }
    }

    #[test]
    fn fullscreen_selection_survives_unrelated_hotplug_but_rejects_a_missing_or_replaced_panel() {
        let mut displays = vec![
            display("laptop", [0, 0, 1920, 1080], 150),
            display("right", [1920, 0, 3840, 1080], 100),
        ];
        let layout = PhysicalLayout::resolve(&displays, &[]).unwrap();
        assert!(layout.matches_attached(&displays));
        displays.push(display("extra", [-1920, 0, 0, 1080], 100));
        assert!(layout.matches_attached(&displays));
        displays[1].id = "replacement".into();
        assert!(!layout.matches_attached(&displays));
        displays.remove(1);
        assert!(!layout.matches_attached(&displays));
    }

    #[test]
    fn a_live_selection_follows_the_remaining_panels_and_never_adds_an_unselected_one() {
        let laptop = display("laptop", [0, 0, 1920, 1080], 125);
        let left = display("left", [-1920, 0, 0, 1080], 100);
        let other = display("other", [1920, 0, 3840, 1080], 100);
        let selection = ["left".to_string(), "laptop".to_string()];
        let displays = [laptop, other, left];
        let full = PhysicalLayout::connected(&displays, &selection).unwrap();
        assert_eq!(full.display_ids(), selection);
        assert_eq!(full.size, (3840, 1080));
        let reduced = PhysicalLayout::connected(&displays[..2], &selection).unwrap();
        assert_eq!(reduced.display_ids(), ["laptop"]);
        assert_eq!(reduced.monitors[0].scale, 125);
        assert!(PhysicalLayout::connected(&displays[1..2], &selection).is_err());
        assert_eq!(
            PhysicalLayout::connected(&displays, &selection).unwrap(),
            full
        );
        assert_eq!(
            PhysicalLayout::connected(&displays, &[])
                .unwrap()
                .display_ids()
                .len(),
            3
        );
    }

    #[test]
    fn display_selection_preserves_actual_offsets_dpi_and_selected_primary() {
        let displays = [
            display("portrait", [-1440, -400, 0, 2160], 125),
            display("laptop", [0, 0, 1920, 1080], 150),
            display("right", [1920, 0, 3840, 1080], 100),
        ];
        let all = PhysicalLayout::resolve(&displays, &[]).unwrap();
        assert_eq!(all.bounds, [-1440, -400, 3840, 2160]);
        assert_eq!(all.size, (5280, 2560));
        assert_eq!(
            all.primary_viewport((5280, 2560)),
            Some([1440, 400, 3360, 1480])
        );
        assert_eq!(all.primary_viewport((1920, 1080)), None);
        assert_eq!(
            all.monitors[0],
            Monitor {
                scale: 150,
                ..Monitor::primary(1920, 1080)
            }
        );
        let subset =
            PhysicalLayout::resolve(&displays, &["right".into(), "laptop".into()]).unwrap();
        assert_eq!(subset.monitors[1].left, -1920);
        assert_eq!(subset.monitors[1].scale, 150);
        assert_eq!(
            subset.client_rects().collect::<Vec<_>>(),
            [[1920, 0, 3840, 1080], [0, 0, 1920, 1080]]
        );
        for selection in [
            ["portrait", "right"],
            ["right", "removed"],
            ["right", "right"],
        ] {
            assert_eq!(
                PhysicalLayout::resolve(&displays, &selection.map(String::from)),
                Err(RdpError::MonitorSelection)
            );
        }
    }
}

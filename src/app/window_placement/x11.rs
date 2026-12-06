//! EWMH identifies fullscreen monitors by Xinerama indices, not RandR output IDs.
use anyhow::{Result, ensure};
use rustterm::rdp::monitors::PhysicalLayout;
use x11rb::{
    connection::Connection,
    protocol::{
        randr::{ConnectionExt as _, NotifyMask},
        shape::{ConnectionExt as _, SK, SO},
        xinerama::ConnectionExt as _,
        xproto::{
            AtomEnum, ClientMessageEvent, ClipOrdering, ConnectionExt as _, EventMask, Rectangle,
        },
    },
};

type Rect = [i32; 4];

struct Target {
    edges: [u32; 4],
    region: Vec<Rectangle>,
}

impl Target {
    fn new(layout: &PhysicalLayout, screens: &[Rect]) -> Option<Self> {
        let [left, top, right, bottom] = layout.bounds();
        let mut edges = [None; 4];
        let mut region = Vec::new();
        for [x, y, r, b] in layout.client_rects() {
            let bounds = [left + x, top + y, left + r, top + b];
            let index = screens.iter().position(|screen| *screen == bounds)? as u32;
            for (edge, matches) in edges.iter_mut().zip([
                bounds[1] == top,
                bounds[3] == bottom,
                bounds[0] == left,
                bounds[2] == right,
            ]) {
                if matches {
                    edge.get_or_insert(index);
                }
            }
            region.push(Rectangle {
                x: x.try_into().ok()?,
                y: y.try_into().ok()?,
                width: (r - x).try_into().ok()?,
                height: (b - y).try_into().ok()?,
            });
        }
        Some(Self {
            edges: [edges[0]?, edges[1]?, edges[2]?, edges[3]?],
            region,
        })
    }
}

pub(super) struct Placement {
    root: u32,
    window: u32,
    atom: u32,
    original: Option<Rect>,
}

impl Placement {
    pub(super) fn new(conn: &impl Connection, window: u32) -> Result<Self> {
        let root = conn.get_geometry(window)?.reply()?.root;
        let atom = conn
            .intern_atom(true, b"_NET_WM_FULLSCREEN_MONITORS")?
            .reply()?
            .atom;
        let supported = conn.intern_atom(true, b"_NET_SUPPORTED")?.reply()?.atom;
        ensure!(
            atom != 0 && supported != 0,
            "fullscreen monitor selection unavailable"
        );
        let values = conn
            .get_property(false, root, supported, AtomEnum::ATOM, 0, 4096)?
            .reply()?;
        ensure!(
            values.value32().is_some_and(|mut v| v.any(|a| a == atom)),
            "fullscreen monitor selection unavailable"
        );
        conn.randr_select_input(
            root,
            NotifyMask::SCREEN_CHANGE | NotifyMask::OUTPUT_CHANGE | NotifyMask::CRTC_CHANGE,
        )?
        .check()?;
        Ok(Self {
            root,
            window,
            atom,
            original: None,
        })
    }

    fn send(&self, conn: &impl Connection, [top, bottom, left, right]: [u32; 4]) -> Result<()> {
        let event =
            ClientMessageEvent::new(32, self.window, self.atom, [top, bottom, left, right, 1]);
        conn.send_event(
            false,
            self.root,
            EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
            event,
        )?
        .check()?;
        Ok(())
    }

    fn bounds(&self, conn: &impl Connection) -> Result<Rect> {
        let geom = conn.get_geometry(self.window)?.reply()?;
        let pos = conn
            .translate_coordinates(self.window, self.root, 0, 0)?
            .reply()?;
        let left = i32::from(pos.dst_x);
        let top = i32::from(pos.dst_y);
        let right = left + i32::from(geom.width);
        let bottom = top + i32::from(geom.height);
        Ok([left, top, right, bottom])
    }
    pub(super) fn matches(&self, conn: &impl Connection, layout: &PhysicalLayout) -> Result<bool> {
        Ok(self.bounds(conn)? == layout.bounds())
    }
    fn current_screen(&self, conn: &impl Connection, screens: &[Rect]) -> Result<Option<Rect>> {
        let [left, top, right, bottom] = self.bounds(conn)?;
        Ok(screens.iter().copied().max_by_key(|[l, t, r, b]| {
            i64::from((right.min(*r) - left.max(*l)).max(0))
                * i64::from((bottom.min(*b) - top.max(*t)).max(0))
        }))
    }

    pub(super) fn apply(
        &mut self,
        conn: &impl Connection,
        layout: Option<&PhysicalLayout>,
    ) -> Result<()> {
        if self.original.is_none() && layout.is_none() {
            return Ok(());
        }
        let screens: Vec<_> = conn
            .xinerama_query_screens()?
            .reply()?
            .screen_info
            .into_iter()
            .map(|s| {
                let (x, y) = (i32::from(s.x_org), i32::from(s.y_org));
                [x, y, x + i32::from(s.width), y + i32::from(s.height)]
            })
            .collect();
        if let Some(layout) = layout {
            let target = Target::new(layout, &screens)
                .ok_or_else(|| anyhow::anyhow!("Selected Xinerama output is unavailable"))?;
            if self.original.is_none() {
                self.original = self.current_screen(conn, &screens)?;
            }
            self.send(conn, target.edges)?;
            // The default input shape intersects the bounding shape, so gaps
            // in an L-shaped selection remain visible and receive local clicks.
            conn.shape_rectangles(
                SO::SET,
                SK::BOUNDING,
                ClipOrdering::UNSORTED,
                self.window,
                0,
                0,
                &target.region,
            )?
            .check()?;
        } else if let Some(original) = self.original {
            conn.shape_mask(SO::SET, SK::BOUNDING, self.window, 0, 0, x11rb::NONE)?
                .check()?;
            let restore = screens
                .iter()
                .position(|rect| *rect == original)
                .unwrap_or(0);
            if !screens.is_empty() {
                self.send(conn, [restore as u32; 4])?;
            }
            self.original = None;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustterm::rdp::monitors::{Display, PhysicalLayout};

    #[test]
    fn fullscreen_uses_xinerama_indices_and_excludes_unselected_pixels() {
        let screens = [[200, 0, 400, 400], [0, 200, 200, 400], [0, 0, 200, 200]];
        let displays = screens
            .into_iter()
            .enumerate()
            .map(|(i, bounds)| Display {
                id: i.to_string(),
                name: i.to_string(),
                bounds,
                primary: i == 1,
                scale: 100,
                orientation: 0,
            })
            .collect::<Vec<_>>();
        let layout = PhysicalLayout::resolve(&displays, &["1".into(), "0".into()]).unwrap();
        let target = Target::new(&layout, &screens).unwrap();
        assert_eq!(target.edges, [0, 1, 1, 0]);
        assert_eq!(target.region.len(), 2);
        assert!(!target.region.iter().any(|r| r.x == 0 && r.y == 0));
        assert!(Target::new(&layout, &screens[1..]).is_none());
    }
}

#[cfg(test)]
#[path = "x11_tests.rs"]
mod native_tests;

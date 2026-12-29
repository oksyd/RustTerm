use super::*;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustterm::rdp::{RdpTile, monitors};

#[test]
fn pointer_grab_uses_logical_monitor_boundaries_when_crossing_different_scales() {
    let left = ([0, 0, 800, 600], [0, 0, 1200, 900]);
    let right = ([800, 0, 1024, 768], [1200, 0, 2224, 768]);
    assert_eq!(map_position([825., 10.], [left, right]), Some((1225, 10)));
    assert_eq!(map_position([799., 10.], [left, right]), Some((1198, 15)));
    assert_eq!(map_position([5000., 10.], [left, right]), Some((2223, 10)));
}

#[test]
fn main_surface_drag_crosses_into_a_left_monitor_with_independent_scale() {
    let secondary = ([-640, 80, 640, 480], [0, 120, 640, 600]);
    let main = ([0, 0, 800, 600], [640, 0, 1840, 900]);
    let drag = |at| map_external_grab(main.0, at, [secondary, main]);
    assert_eq!(drag([-25., 100.]), Some((615, 140)));
    assert_eq!(drag([-800., 100.]), Some((0, 140)));
    assert_eq!(
        drag([0., 100.]),
        None,
        "inside the window uses native GPUI hit testing"
    );
    assert_eq!(
        map_external_grab(secondary.0, [680., 100.], [secondary, main]),
        Some((700, 270))
    );
}

// Run against a private headless compositor with two virtual outputs. A normal
// unit-test run must never open fullscreen windows on the developer's desktop.
#[test]
#[ignore = "requires a private Wayland compositor with at least two outputs"]
fn presents_each_frame_crop_fullscreen_on_its_requested_wayland_output() {
    assert!(std::env::var_os("RUSTTERM_TEST_WAYLAND_SPAN").is_some());
    let displays = monitors::attached();
    assert!(
        displays.len() >= 2,
        "expected two virtual displays: {displays:?}"
    );
    let layout = PhysicalLayout::resolve(&displays, &[]).unwrap();
    let [l, t, r, b] = layout.bounds();
    let (width, height) = ((r - l) as u16, (b - t) as u16);
    let tiles = layout
        .client_rects()
        .enumerate()
        .map(|(index, [x, y, r, b])| {
            Arc::new(RdpTile {
                x: x as u16,
                y: y as u16,
                width: (r - x) as u16,
                height: (b - y) as u16,
                pixels: vec![100 + index as u8; ((r - x) * (b - y) * 4) as usize].into(),
            })
        })
        .collect();
    let snapshot = |sequence, tiles| {
        Arc::new(RdpFrame {
            sequence,
            published_at: Instant::now(),
            acknowledgement: None,
            width,
            height,
            bits_per_pixel: 32,
            tiles,
            hide_local_pointer: false,
            remote_windows: vec![],
        })
    };
    let frame = snapshot(4, tiles);
    let mut span =
        Span::connect(Connection::connect_to_env().unwrap(), &layout, None, true).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let events = span.update(Some(&frame)).unwrap();
        assert!(!events.iter().any(|e| matches!(e, SpanEvent::Exit)));
        if span.state.screens.len() == displays.len()
            && span
                .state
                .screens
                .iter()
                .all(|s| s.entered && s.ready && s.sequence == Some(4))
        {
            break;
        }
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .expect("timed out waiting for display");
        let mut fds = [PollFd::new(&span.connection, PollFlags::IN)];
        assert!(poll(&mut fds, Some(&Timespec::try_from(remaining).unwrap())).unwrap() > 0);
    }
    assert!(span.activity().visible());
    assert!(span.setup_deadline.is_none());
    for (i, s) in span.state.screens.iter().enumerate() {
        assert!(s.visible());
        assert_eq!(
            span.state.outputs[&s.output].connector,
            layout.display_ids()[i]
        );
        assert_eq!(
            span.state.remote_position(&s.surface, 0., 0.),
            Some((s.rect[0] as u16, s.rect[1] as u16))
        );
        assert_eq!(s.buffers[0].first_pixel(), [100 + i as u8; 4]);
    }
    let mut tiles = frame.tiles.clone();
    Arc::make_mut(&mut tiles[0]).pixels[0] ^= 255;
    let next = snapshot(5, tiles);
    span.update(Some(&next)).unwrap();
    for (index, screen) in span.state.screens.iter().enumerate() {
        assert_eq!(screen.sequence, Some(5));
        assert_eq!(
            screen.ready,
            index != 0,
            "only the first output has a new repaint pending"
        );
    }
    // An external compositor fixture can disable either output at this point.
    if std::env::var_os("RUSTTERM_TEST_WAYLAND_UNPLUG").is_some() {
        eprintln!("Ready for output removal");
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            let remaining = end
                .checked_duration_since(Instant::now())
                .expect("output was not removed");
            let mut fds = [PollFd::new(&span.connection, PollFlags::IN)];
            assert!(poll(&mut fds, Some(&Timespec::try_from(remaining).unwrap())).unwrap() > 0);
            if match span.update(None) {
                Err(_) => true,
                Ok(events) => events.iter().any(|e| matches!(e, SpanEvent::Exit)),
            } {
                break;
            }
        }
    }
}

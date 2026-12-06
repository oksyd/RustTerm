use super::*;
use rustterm::rdp::monitors::{Display, PhysicalLayout};
use std::time::{Duration, Instant};
use x11rb::protocol::xproto::{CreateWindowAux, WindowClass};

#[test]
#[ignore = "requires an isolated X11 window manager and two Xinerama outputs"]
fn fullscreen_monitor_messages_and_bounding_shape_restore_on_x11() {
    assert!(std::env::var_os("RUSTTERM_TEST_X11_SPAN").is_some());
    let (conn, screen) = x11rb::connect(None).unwrap();
    let root = conn.setup().roots[screen].root;
    let screens = conn
        .xinerama_query_screens()
        .unwrap()
        .reply()
        .unwrap()
        .screen_info;
    assert!(screens.len() >= 2);
    let target = screens[1];
    let (x, y) = (i32::from(target.x_org), i32::from(target.y_org));
    let display = Display {
        id: "test".into(),
        name: String::new(),
        bounds: [
            x,
            y,
            x + i32::from(target.width),
            y + i32::from(target.height),
        ],
        primary: true,
        scale: 100,
        orientation: 0,
    };
    let layout = PhysicalLayout::resolve(&[display], &[]).unwrap();
    let id = conn.generate_id().unwrap();
    conn.create_window(
        x11rb::COPY_DEPTH_FROM_PARENT,
        id,
        root,
        820,
        630,
        160,
        100,
        0,
        WindowClass::INPUT_OUTPUT,
        0,
        &CreateWindowAux::new(),
    )
    .unwrap()
    .check()
    .unwrap();
    conn.map_window(id).unwrap().check().unwrap();
    let atom = |name: &[u8]| conn.intern_atom(false, name).unwrap().reply().unwrap().atom;
    let wm_state = atom(b"_NET_WM_STATE");
    let fullscreen = atom(b"_NET_WM_STATE_FULLSCREEN");
    let wait = |phase: &str, test: &dyn Fn() -> bool| {
        let end = Instant::now() + Duration::from_secs(3);
        while !test() {
            assert!(Instant::now() < end, "window manager did not apply {phase}");
            std::thread::sleep(Duration::from_millis(10))
        }
    };
    wait("map", &|| {
        conn.query_tree(id).unwrap().reply().unwrap().parent != root
    });
    let request = ClientMessageEvent::new(32, id, wm_state, [1, fullscreen, 0, 1, 0]);
    conn.send_event(
        false,
        root,
        EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
        request,
    )
    .unwrap()
    .check()
    .unwrap();
    wait("fullscreen", &|| {
        conn.get_property(false, id, wm_state, AtomEnum::ATOM, 0, 32)
            .unwrap()
            .reply()
            .unwrap()
            .value32()
            .is_some_and(|mut atoms| atoms.any(|a| a == fullscreen))
    });
    let mut placement = Placement::new(&conn, id).unwrap();
    placement.apply(&conn, Some(&layout)).unwrap();
    let rects = conn
        .shape_get_rectangles(id, SK::BOUNDING)
        .unwrap()
        .reply()
        .unwrap()
        .rectangles;
    assert_eq!(
        rects
            .iter()
            .map(|r| (r.x, r.y, r.width, r.height))
            .collect::<Vec<_>>(),
        [(0, 0, target.width, target.height)]
    );

    wait("target geometry", &|| {
        let geom = conn.get_geometry(id).unwrap().reply().unwrap();
        (geom.width, geom.height) == (target.width, target.height)
    });
    assert!(placement.matches(&conn, &layout).unwrap());
    let extents = || conn.shape_query_extents(id).unwrap().reply().unwrap();
    assert!(extents().bounding_shaped);
    placement.apply(&conn, None).unwrap();
    assert!(!extents().bounding_shaped);
    let mut remove = request;
    remove.data = [0, fullscreen, 0, 1, 0].into();
    conn.send_event(
        false,
        root,
        EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
        remove,
    )
    .unwrap()
    .check()
    .unwrap();
    wait("restored window", &|| {
        conn.get_geometry(id).unwrap().reply().unwrap().width == 160
    });
    conn.destroy_window(id).unwrap().check().unwrap();
}

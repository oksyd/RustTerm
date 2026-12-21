use super::*;

// The original connection owns the surface, as GPUI does. All requests are
// flushed synchronously, so an empty socket really means no IME state change.
struct Peer {
    stream: UnixStream,
    original: Connection,
    queue: EventQueue<Original>,
    surface: wl_surface::WlSurface,
    registry: u32,
}

impl Peer {
    fn new(desktop: &str) -> (Self, Capture) {
        let (client, mut stream) = UnixStream::pair().unwrap();
        stream.set_nonblocking(true).unwrap();
        let (original, queue, surface, observer) =
            foreign_keyboard(client, Purpose::ObserveLocks, desktop);
        for _ in 0..3 {
            request(&mut stream); // GPUI registry, compositor, surface
        }
        let registry = word(&request(&mut stream).2, 0);
        (
            Self {
                stream,
                original,
                queue,
                surface,
                registry,
            },
            observer,
        )
    }

    fn dispatch(&mut self, observer: &mut Capture) {
        assert!(read_ready(&self.original, &mut self.queue, 0));
        observer.keyboard_locks();
    }

    fn expect_empty(&mut self) {
        assert_eq!(
            self.stream.read(&mut [0]).unwrap_err().kind(),
            ErrorKind::WouldBlock
        );
    }

    fn bind_seat(&mut self, observer: &mut Capture) -> (u32, u32) {
        global(&mut self.stream, self.registry, 2, "wl_seat", 7);
        global(
            &mut self.stream,
            self.registry,
            3,
            "zwp_text_input_manager_v3",
            1,
        );
        self.dispatch(observer);
        let mut bound = BTreeMap::new();
        for _ in 0..2 {
            let (id, opcode, payload) = request(&mut self.stream);
            assert_eq!((id, opcode), (self.registry, 0));
            bound.insert(word(&payload, 0), word(&payload, payload.len() / 4 - 1));
        }
        let seat = bound[&2];
        event(&mut self.stream, seat, 0, &words(&[2]));
        self.dispatch(observer);
        (seat, bound[&3])
    }

    fn take_control(&mut self, observer: &mut Capture) -> (u32, u32) {
        let (seat, manager) = self.bind_seat(observer);
        let (id, opcode, _) = request(&mut self.stream);
        assert_eq!((id, opcode), (seat, 1));
        self.expect_empty();
        observer.set_keyboard_mode(KeyboardMode::Remote);
        let (id, opcode, args) = request(&mut self.stream);
        assert_eq!((id, opcode, word(&args, 1)), (manager, 1, seat));
        self.expect_empty();
        (seat, word(&args, 0))
    }

    fn focus(&mut self, input: u32, enter: bool) {
        let surface = self.surface.id().protocol_id();
        event(
            &mut self.stream,
            input,
            u16::from(!enter),
            &words(&[surface]),
        );
    }

    fn pause(&mut self, observer: &mut Capture, input: u32) {
        self.focus(input, true);
        self.dispatch(observer);
        assert_eq!(request(&mut self.stream), (input, 2, vec![])); // disable
        assert_eq!(request(&mut self.stream), (input, 7, vec![])); // commit
        self.expect_empty();
    }
}

#[test]
fn password_setup_finishes_when_the_compositor_has_no_text_input_protocol() {
    let (mut peer, mut observer) = Peer::new("ubuntu:GNOME");
    observer.set_keyboard_mode(KeyboardMode::Password);
    assert!(observer.waiting_for_password_focus());
    let (id, opcode, payload) = request(&mut peer.stream);
    assert_eq!((id, opcode), (1, 0)); // asynchronous wl_display.sync
    let callback = word(&payload, 0);
    event(&mut peer.stream, callback, 0, &words(&[0]));
    event(&mut peer.stream, 1, 1, &words(&[callback]));
    assert!(read_ready(&peer.original, &mut peer.queue, 0));
    assert!(!observer.waiting_for_password_focus());
    observer.set_keyboard_mode(KeyboardMode::Observe);
    assert!(observer.needs_lock_dispatch());
    peer.expect_empty();
}

#[test]
fn password_blur_before_enter_never_disables_the_next_field() {
    let (mut peer, mut observer) = Peer::new("GNOME");
    observer.set_keyboard_mode(KeyboardMode::Inactive);
    let (_, manager) = peer.bind_seat(&mut observer);
    observer.set_keyboard_mode(KeyboardMode::Password);
    let (id, _, args) = request(&mut peer.stream);
    assert_eq!(id, manager);
    let input = word(&args, 0);
    peer.focus(input, true);
    assert!(read_ready(&peer.original, &mut peer.queue, 0));
    observer.set_keyboard_mode(KeyboardMode::Inactive);
    assert!(!observer.waiting_for_password_focus());
    assert_eq!(request(&mut peer.stream), (input, 0, vec![])); // destroy only
    peer.expect_empty();
}

#[test]
fn password_focus_pauses_only_text_input_and_reuses_the_same_seat() {
    let (mut peer, mut observer) = Peer::new("ubuntu:GNOME");
    observer.set_keyboard_mode(KeyboardMode::Inactive);
    let (seat, manager) = peer.bind_seat(&mut observer);
    peer.expect_empty();
    for _ in 0..2 {
        observer.set_keyboard_mode(KeyboardMode::Password);
        let (id, opcode, args) = request(&mut peer.stream);
        assert_eq!((id, opcode, word(&args, 1)), (manager, 1, seat));
        let input = word(&args, 0);
        peer.expect_empty(); // no wl_keyboard or shortcut inhibitor
        assert!(observer.waiting_for_password_focus());
        peer.pause(&mut observer, input);
        assert!(!observer.waiting_for_password_focus());
        observer.set_keyboard_mode(KeyboardMode::Inactive);
        assert_eq!(request(&mut peer.stream), (input, 1, vec![])); // enable
        assert_eq!(request(&mut peer.stream), (input, 5, words(&[0, 0])));
        assert_eq!(request(&mut peer.stream), (input, 7, vec![]));
        assert_eq!(request(&mut peer.stream), (input, 0, vec![])); // destroy
        peer.expect_empty();
    }
}

#[test]
fn remote_keyboard_pauses_composition_only_until_control_returns_to_local_widgets() {
    let (mut peer, mut observer) = Peer::new("ubuntu:GNOME");
    let (_, input) = peer.take_control(&mut observer);
    peer.pause(&mut observer, input);
    observer.set_keyboard_mode(KeyboardMode::Remote);
    observer.keyboard_locks();
    peer.expect_empty();
    observer.set_keyboard_mode(KeyboardMode::Inactive);
    assert_eq!(request(&mut peer.stream), (input, 1, vec![])); // enable
    assert_eq!(request(&mut peer.stream), (input, 5, words(&[0, 0]))); // normal
    assert_eq!(request(&mut peer.stream), (input, 7, vec![]));
    assert_eq!(request(&mut peer.stream), (input, 0, vec![])); // destroy
    assert_eq!(request(&mut peer.stream).1, 0); // wl_keyboard.release
    peer.expect_empty();
}

#[test]
fn a_queued_leave_preserves_text_input_in_the_next_window() {
    let (mut peer, mut observer) = Peer::new("GNOME");
    let (_, input) = peer.take_control(&mut observer);
    peer.focus(input, true);
    peer.focus(input, false);
    peer.dispatch(&mut observer);
    peer.expect_empty();
    peer.pause(&mut observer, input);
    peer.focus(input, false);
    assert!(read_ready(&peer.original, &mut peer.queue, 0));
    observer.set_keyboard_mode(KeyboardMode::Observe);
    assert_eq!(request(&mut peer.stream), (input, 0, vec![])); // no enable after leave
    peer.expect_empty();
}

#[test]
fn other_surfaces_on_the_same_display_keep_their_own_text_focus() {
    let (mut peer, mut observer) = Peer::new("ubuntu:GNOME");
    let (_, input) = peer.take_control(&mut observer);
    let handle = peer.queue.handle();
    let registry = peer.original.display().get_registry(&handle, ());
    let compositor = registry.bind::<wl_compositor::WlCompositor, _, _>(1, 4, &handle, ());
    let other = compositor.create_surface(&handle, ());
    peer.original.flush().unwrap();
    for _ in 0..3 {
        request(&mut peer.stream);
    }
    event(
        &mut peer.stream,
        input,
        0,
        &words(&[other.id().protocol_id()]),
    );
    peer.dispatch(&mut observer);
    peer.expect_empty();
    observer.set_keyboard_mode(KeyboardMode::Observe);
    assert_eq!(request(&mut peer.stream), (input, 0, vec![]));
    peer.expect_empty();
}

#[test]
fn replacing_the_keyboard_in_one_batch_keeps_text_focus_but_renews_the_keyboard() {
    let (mut peer, mut observer) = Peer::new("GNOME");
    let (seat, input) = peer.take_control(&mut observer);
    peer.pause(&mut observer, input);
    event(&mut peer.stream, seat, 0, &words(&[0]));
    event(&mut peer.stream, seat, 0, &words(&[2]));
    peer.dispatch(&mut observer);
    let (old, opcode, _) = request(&mut peer.stream);
    assert_eq!(opcode, 0); // wl_keyboard.release
    assert_ne!(old, input);
    let (id, opcode, args) = request(&mut peer.stream);
    assert_eq!((id, opcode), (seat, 1)); // wl_seat.get_keyboard
    assert_ne!(word(&args, 0), old);
    peer.expect_empty();
}

#[test]
fn a_compositor_with_independent_text_inputs_keeps_the_gpui_input_path() {
    let (mut peer, mut observer) = Peer::new("KDE");
    observer.set_keyboard_mode(KeyboardMode::Remote);
    global(
        &mut peer.stream,
        peer.registry,
        3,
        "zwp_text_input_manager_v3",
        1,
    );
    peer.dispatch(&mut observer);
    peer.expect_empty();
}

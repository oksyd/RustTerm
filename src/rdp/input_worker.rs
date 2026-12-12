//! Ordered input delivery independent of graphics decoding. Non-input commands
//! form barriers: the next input waits until their protocol outputs are queued.
use super::{commands, protocol, transport::WriterSender, *};
use std::time::Duration;
use tokio::{task::JoinHandle, time::Instant};

pub(super) struct CommandCompletion(Option<oneshot::Sender<()>>);
impl Drop for CommandCompletion {
    fn drop(&mut self) {
        if let Some(done) = self.0.take() {
            let _ = done.send(());
        }
    }
}

pub(super) struct InputWorker {
    pub commands: commands::Receiver,
    pub activity: watch::Receiver<Option<Instant>>,
    pub failures: mpsc::Receiver<RdpError>,
    // Also held while the protocol loop encodes and queues synthetic input.
    // Graphics decoding never takes this lock.
    pub order: Arc<tokio::sync::Mutex<()>>,
    latency: Arc<Mutex<RdpLatency>>,
    deactivated: watch::Sender<Option<std::time::Instant>>,
    stop: CancellationToken,
    task: Option<JoinHandle<commands::Receiver>>,
}

impl InputWorker {
    pub fn start(
        source: &mut commands::Receiver,
        encoder: rustrdp::InputController,
        writer: WriterSender,
        events: mpsc::Sender<RdpEvent>,
    ) -> Self {
        let mut source = std::mem::replace(source, commands::closed());
        let (forward, commands) = commands::channel(1, COMMAND_BYTE_LIMIT);
        let (activity_tx, activity) = watch::channel(None);
        let (failures_tx, failures) = mpsc::channel(1);
        let latency = Arc::new(Mutex::new(RdpLatency::default()));
        let measured = latency.clone();
        let stop = CancellationToken::new();
        let cancelled = stop.clone();
        let order = Arc::new(tokio::sync::Mutex::new(()));
        let input_order = order.clone();
        let (deactivated, mut generation) = watch::channel(None::<std::time::Instant>);
        let task = tokio::spawn(async move {
            let work = async {
                let mut rejection = None;
                let mut burst = 0;
                // Touch is ordered on the DVC worker. Its next release barrier
                // must also cancel contacts there, including after a mailbox overflow.
                let mut touched = false;
                while let Some(mut queued) = source.recv().await {
                    // The mailbox and writer may both stay ready during a burst.
                    // Give the transport a chance to flush accepted input.
                    if burst == 8 {
                        tokio::task::yield_now().await;
                        burst = 0;
                    }
                    burst += 1;
                    let awaiting_snapshot =
                        matches!(queued.command, RdpCommand::AwaitKeyboardSnapshot(_));
                    if let RdpCommand::AwaitKeyboardSnapshot(snapshot) = queued.command {
                        if generation
                            .borrow_and_update()
                            .is_some_and(|at| at >= queued.queued_at)
                        {
                            continue;
                        }
                        // Allow two UI dispatch intervals for Wayland's initial modifiers.
                        // Bound the wait from admission, including time already spent queued.
                        let deadline =
                            Instant::from_std(queued.queued_at) + Duration::from_millis(100);
                        let locks = tokio::select! {
                            biased;
                            _ = generation.changed() => continue,
                            result = tokio::time::timeout_at(deadline, snapshot) => match result {
                                Ok(Ok(locks)) => locks,
                                _ => continue,
                            },
                        };
                        queued.command = RdpCommand::SynchronizeKeyboard(locks);
                    }
                    let release_touches = matches!(queued.command, RdpCommand::ReleaseAll)
                        && std::mem::take(&mut touched);
                    if matches!(
                        queued.command,
                        RdpCommand::Touch { .. } | RdpCommand::Pen { .. }
                    ) {
                        touched = true;
                    }
                    if !queued.synchronize
                        && !release_touches
                        && matches!(
                            queued.command,
                            RdpCommand::Key { .. }
                                | RdpCommand::SynchronizeKeyboard(_)
                                | RdpCommand::PasteRemote(_)
                                | RdpCommand::Unicode(_)
                                | RdpCommand::RelativeMouse(_)
                                | RdpCommand::Pointer { .. }
                                | RdpCommand::MouseButton { .. }
                                | RdpCommand::Wheel { .. }
                                | RdpCommand::ReleaseAll
                        )
                    {
                        let _order = input_order.lock().await;
                        measured
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .record(queued.queued_at.elapsed());
                        let result = match queued.command {
                            RdpCommand::Pointer { x, y } => encoder.encode_pointer_motion(
                                queued.preceding_moves.make_contiguous(),
                                (x, y),
                            ),
                            command => protocol::encode_input(command, |input| {
                                encoder.encode_with_hover(input)
                            }),
                        };
                        match result {
                            Ok(Some((batch, is_hover))) => {
                                if awaiting_snapshot && generation.has_changed().unwrap_or(true) {
                                    continue;
                                }
                                writer.enqueue_input(batch, is_hover, queued.paste).await?;
                                rejection = None;
                                // One watch value coalesces pointer redraws and idle activity.
                                activity_tx.send_replace(Some(Instant::now()));
                            }
                            Ok(None) => {}
                            Err(
                                error @ (rustrdp::Error::Unsupported(_) | rustrdp::Error::Limit(_)),
                            ) => {
                                writer.end_hover();
                                protocol::notify_rejection(error, None, &events, &mut rejection)
                                    .await?;
                            }
                            Err(error) => return Err(RdpError::from(error)),
                        }
                    } else {
                        writer.end_hover();
                        let (done, finished) = oneshot::channel();
                        queued.completion = Some(CommandCompletion(Some(done)));
                        forward
                            .try_send(queued, None)
                            .map_err(|_| RdpError::Disconnected)?;
                        finished.await.map_err(|_| RdpError::Disconnected)?;
                    }
                }
                Ok(())
            };
            let result = tokio::select! {
                biased;
                _ = cancelled.cancelled() => Ok(()),
                result = work => result,
            };
            if let Err(error) = result {
                let _ = failures_tx.try_send(error);
            }
            source
        });
        Self {
            commands,
            activity,
            failures,
            order,
            latency,
            deactivated,
            stop,
            task: Some(task),
        }
    }

    pub fn desktop_deactivated(&self) {
        self.deactivated
            .send_replace(Some(std::time::Instant::now()));
    }

    pub fn take_latency(&self) -> RdpLatency {
        std::mem::take(&mut self.latency.lock().unwrap_or_else(|e| e.into_inner()))
    }

    pub async fn finish(&mut self, source: &mut commands::Receiver) -> Result<()> {
        self.stop.cancel();
        // Keep the join handle owned by self across await, so cancellation still
        // aborts it through Drop instead of detaching a second mailbox consumer.
        let Some(task) = &mut self.task else {
            return Ok(());
        };
        let recovered = task.await;
        self.task.take();
        *source = recovered.map_err(|_| RdpError::Runtime)?;
        Ok(())
    }
}

impl Drop for InputWorker {
    fn drop(&mut self) {
        self.stop.cancel();
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}

#[cfg(test)]
pub(super) fn test_session() -> rustrdp::Session {
    test_session_with_tail().0
}

#[cfg(test)]
pub(super) fn test_session_with_tail() -> (rustrdp::Session, &'static [u8]) {
    session_from_fixture(include_bytes!(
        "../../crates/rustrdp/examples/fixtures/server.rdp"
    ))
}

#[cfg(test)]
pub(super) fn session_from_fixture(bytes: &[u8]) -> (rustrdp::Session, &[u8]) {
    fixture_with_clipboard(bytes, false)
}

#[cfg(test)]
pub(super) fn fixture_with_clipboard(
    bytes: &[u8],
    clipboard_files: bool,
) -> (rustrdp::Session, &[u8]) {
    let config = rustrdp::ClientConfig {
        username: "offline-example".into(),
        auto_reconnect: true,
        touch_max_contacts: 1,
        pen_input: true,
        width: 320,
        height: 200,
        graphics_pipeline: true,
        clipboard_files,
        frame_acknowledgements: std::num::NonZeroU32::new(3),
        ..rustrdp::ClientConfig::default()
    };
    fixture_with_config(bytes, config)
}

#[cfg(test)]
pub(super) fn fixture_with_config(
    mut bytes: &[u8],
    config: rustrdp::ClientConfig,
) -> (rustrdp::Session, &[u8]) {
    let mut connector = rustrdp::Connector::new(config, rustrdp::SecurityProtocol::Hybrid)
        .unwrap()
        .with_pointer_composition(false);
    connector.start().unwrap();
    let mut session: Option<rustrdp::Session> = None;
    while !bytes.is_empty() {
        let (_, length) = rustrdp::wire::frame_size(bytes, 4 * 1024 * 1024)
            .unwrap()
            .unwrap();
        let (packet, rest) = bytes.split_at(length);
        bytes = rest;
        if let Some(active) = &mut session {
            active.process(packet).unwrap();
        } else {
            session = connector.advance(packet).unwrap().session;
        }
        if session.as_ref().is_some_and(rustrdp::Session::is_active) {
            return (session.unwrap(), bytes);
        }
    }
    panic!("offline fixture did not activate a desktop");
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{io::AsyncReadExt, time::timeout};

    fn packets(session: &mut rustrdp::Session, command: RdpCommand) -> Vec<u8> {
        session
            .input(protocol::input(command).unwrap())
            .unwrap()
            .into_iter()
            .flat_map(|event| {
                if let rustrdp::Event::Send(bytes) = event {
                    bytes
                } else {
                    Vec::new()
                }
            })
            .collect()
    }

    fn button(pressed: bool) -> RdpCommand {
        RdpCommand::MouseButton {
            button: RdpMouseButton::Left,
            pressed,
            x: 12,
            y: 20,
        }
    }

    #[tokio::test]
    async fn consecutive_remote_pastes_arrive_before_the_following_keystroke() {
        let (sender, mut commands) = super::super::tests::sender();
        for _ in 0..2 {
            sender
                .try_send(RdpCommand::PasteRemote(RdpPasteShortcut::CtrlShiftV))
                .unwrap();
        }
        let key = || RdpCommand::Key {
            scancode: 0x1e,
            pressed: true,
        };
        sender.try_send(key()).unwrap();

        let session = test_session();
        session.resume_input();
        let (client, peer) = tokio::io::duplex(4096);
        let writer = transport::Writer::new(transport::Framed::new(client), Duration::from_secs(2));
        let mut peer = transport::Framed::new(peer);
        let mut worker = InputWorker::start(
            &mut commands,
            session.input_controller(),
            writer.sender(),
            mpsc::channel(4).0,
        );
        let mut reference = test_session();
        for input in [
            rustrdp::Input::PasteWithShift,
            rustrdp::Input::PasteWithShift,
            protocol::input(key()).unwrap(),
        ] {
            let events = reference.input(input).unwrap();
            let [rustrdp::Event::Send(expected)] = &events[..] else {
                panic!("expected one keyboard packet")
            };
            let packet = timeout(Duration::from_secs(2), peer.read_pdu())
                .await
                .expect("ready remote input must not wait for a clipboard acknowledgement")
                .unwrap();
            assert_eq!(packet.as_ref(), expected);
        }
        worker.finish(&mut commands).await.unwrap();
    }

    #[tokio::test]
    async fn pending_keyboard_snapshot_precedes_queued_edges_and_always_releases_input() {
        for source in ["ready", "closed", "timeout"] {
            let (sender, mut commands) = super::super::tests::sender();
            let (snapshot, pending) = oneshot::channel();
            sender
                .try_send(RdpCommand::AwaitKeyboardSnapshot(pending))
                .unwrap();
            sender
                .try_send(RdpCommand::Key {
                    scancode: 0x47,
                    pressed: true,
                })
                .unwrap();
            sender.try_send(RdpCommand::ReleaseAll).unwrap();
            let session = test_session();
            session.resume_input();
            let (client, peer) = tokio::io::duplex(4096);
            let writer =
                transport::Writer::new(transport::Framed::new(client), Duration::from_secs(2));
            let mut peer = transport::Framed::new(peer);
            let mut worker = InputWorker::start(
                &mut commands,
                session.input_controller(),
                writer.sender(),
                mpsc::channel(4).0,
            );
            tokio::task::yield_now().await;
            let mut snapshot = Some(snapshot);
            if source == "ready" {
                snapshot
                    .take()
                    .unwrap()
                    .send(rustrdp::KeyboardLocks {
                        num_lock: true,
                        ..Default::default()
                    })
                    .unwrap();
                let packet = timeout(Duration::from_secs(2), peer.read_pdu())
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(packet.as_ref(), &[4, 3, 0x62]);
            } else if source == "closed" {
                drop(snapshot.take());
            }
            for flags in [0, 1] {
                let packet = timeout(Duration::from_secs(2), peer.read_pdu())
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(packet.as_ref(), &[4, 4, flags, 0x47]);
            }
            if let Some(late) = snapshot {
                assert!(late.send(Default::default()).is_err());
            }
            worker.finish(&mut commands).await.unwrap();
        }
    }

    #[tokio::test]
    async fn reactivated_input_rejects_a_previous_focus_snapshot() {
        let (sender, mut commands) = super::super::tests::sender();
        let session = test_session();
        session.resume_input();
        let (client, peer) = tokio::io::duplex(4096);
        let writer = transport::Writer::new(transport::Framed::new(client), Duration::from_secs(2));
        let mut peer = transport::Framed::new(peer);
        let mut worker = InputWorker::start(
            &mut commands,
            session.input_controller(),
            writer.sender(),
            mpsc::channel(4).0,
        );
        let (mut stale, pending) = oneshot::channel();
        sender
            .try_send(RdpCommand::AwaitKeyboardSnapshot(pending))
            .unwrap();
        tokio::task::yield_now().await;
        worker.desktop_deactivated();
        timeout(Duration::from_secs(2), stale.closed())
            .await
            .unwrap();
        assert!(stale.send(Default::default()).is_err());
        let (current, pending) = oneshot::channel();
        sender
            .try_send(RdpCommand::AwaitKeyboardSnapshot(pending))
            .unwrap();
        current
            .send(rustrdp::KeyboardLocks {
                scroll_lock: true,
                ..Default::default()
            })
            .unwrap();
        let packet = timeout(Duration::from_secs(2), peer.read_pdu())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(packet.as_ref(), &[4, 3, 0x61]);
        worker.finish(&mut commands).await.unwrap();
    }

    #[tokio::test]
    async fn acquiring_the_keyboard_sends_the_lock_snapshot_before_the_first_key() {
        let (sender, mut commands) = super::super::tests::sender();
        sender
            .try_send(RdpCommand::SynchronizeKeyboard(Default::default()))
            .unwrap();
        sender
            .try_send(RdpCommand::SynchronizeKeyboard(rustrdp::KeyboardLocks {
                caps_lock: true,
                num_lock: true,
                ..Default::default()
            }))
            .unwrap();
        sender
            .try_send(RdpCommand::Key {
                scancode: 0x1e,
                pressed: true,
            })
            .unwrap();
        let session = test_session();
        session.resume_input();
        let (client, peer) = tokio::io::duplex(4096);
        let writer = transport::Writer::new(transport::Framed::new(client), Duration::from_secs(2));
        let mut peer = transport::Framed::new(peer);
        let mut worker = InputWorker::start(
            &mut commands,
            session.input_controller(),
            writer.sender(),
            mpsc::channel(4).0,
        );
        for expected in [&[4, 3, 0x66][..], &[4, 4, 0, 0x1e][..]] {
            let packet = timeout(Duration::from_secs(2), peer.read_pdu())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(packet.as_ref(), expected);
        }
        worker.finish(&mut commands).await.unwrap();
    }

    #[tokio::test]
    async fn diagonal_scroll_sends_only_negotiated_axes_without_rejecting_the_gesture() {
        for horizontal_supported in [false, true] {
            let mut transcript =
                include_bytes!("../../crates/rustrdp/examples/fixtures/server.rdp").to_vec();
            let cap = transcript
                .windows(6)
                .position(|w| w == [13, 0, 88, 0, 0x35, 1])
                .unwrap();
            if !horizontal_supported {
                transcript[cap + 5] &= !1; // Clear TS_INPUT_FLAG_MOUSE_HWHEEL.
            }
            let session = session_from_fixture(&transcript).0;
            assert_eq!(session.info().horizontal_wheel(), horizontal_supported);
            session.resume_input();
            let wheel = |horizontal| RdpCommand::Wheel {
                horizontal,
                delta: 30,
                x: 11,
                y: 13,
            };
            let mut reference = session_from_fixture(&transcript).0;

            let (client, peer) = tokio::io::duplex(4096);
            let mut peer = transport::Framed::new(peer);
            let writer =
                transport::Writer::new(transport::Framed::new(client), Duration::from_secs(2));
            let (tx, mut source) = commands::channel(8, 4096);
            let (events, mut received) = mpsc::channel(8);
            let mut worker = InputWorker::start(
                &mut source,
                session.input_controller(),
                writer.sender(),
                events,
            );
            for horizontal in [true, false] {
                tx.try_send(QueuedCommand::new(wheel(horizontal), None), None)
                    .unwrap();
            }
            for axis in [true, false]
                .into_iter()
                .filter(|axis| !axis || horizontal_supported)
            {
                let packet = timeout(Duration::from_secs(2), peer.read_pdu())
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(packet.as_ref(), packets(&mut reference, wheel(axis)));
            }
            assert!(matches!(
                received.try_recv(),
                Err(mpsc::error::TryRecvError::Empty)
            ));
            worker.finish(&mut source).await.unwrap();
        }
    }

    #[tokio::test]
    async fn queued_motion_keeps_the_recent_drag_path_in_one_negotiated_input_packet() {
        for fast in [false, true] {
            let mut transcript =
                include_bytes!("../../crates/rustrdp/examples/fixtures/server.rdp").to_vec();
            if !fast {
                // Clear INPUT_FLAG_FASTPATH_INPUT and INPUT_FLAG_FASTPATH_INPUT2
                // in the offline server's TS_INPUT_CAPABILITYSET.
                let cap = transcript
                    .windows(6)
                    .position(|w| w == [13, 0, 88, 0, 0x35, 1])
                    .unwrap();
                transcript[cap + 4] &= !0x28;
            }
            let session = session_from_fixture(&transcript).0;
            assert_eq!(session.info().fastpath_input(), fast);
            session.resume_input();
            let mut reference = session_from_fixture(&transcript).0;
            let (tx, mut source) = commands::channel(5, 4096);
            let send = |command| {
                tx.try_send(QueuedCommand::new(command, None), None)
                    .unwrap()
            };
            let point = |x| RdpCommand::Pointer { x, y: x % 2 };
            for x in 0..9 {
                send(point(x));
            }
            send(button(true));
            for x in 9..29 {
                send(point(x));
            }
            send(button(false));
            for x in 29..36 {
                send(point(x));
            }
            assert_eq!(source.len(), 5);
            let (client, peer) = tokio::io::duplex(4096);
            let mut peer = transport::Framed::new(peer);
            let writer =
                transport::Writer::new(transport::Framed::new(client), Duration::from_secs(2));
            let (events, _received) = mpsc::channel(16);
            let mut worker = InputWorker::start(
                &mut source,
                session.input_controller(),
                writer.sender(),
                events,
            );
            let mut receive = async || {
                timeout(Duration::from_secs(2), peer.read_pdu())
                    .await
                    .unwrap()
                    .unwrap()
            };
            assert_eq!(receive().await, packets(&mut reference, point(8)));
            assert_eq!(receive().await, packets(&mut reference, button(true)));
            let drag = receive().await;
            let mut expected = Vec::new();
            for x in 9..29 {
                let one = packets(&mut reference, point(x));
                let event_bytes = if fast { 7 } else { 12 };
                expected.extend_from_slice(&one[one.len() - event_bytes..]);
            }
            if fast {
                assert_eq!(drag[0] >> 2, 0);
                assert_eq!(drag[3], 20);
            } else {
                assert!(drag.ends_with(&[&[20, 0, 0, 0][..], &expected].concat()));
            }
            assert!(drag.ends_with(&expected));
            assert_eq!(receive().await, packets(&mut reference, button(false)));
            assert_eq!(receive().await, packets(&mut reference, point(35)));
            worker.finish(&mut source).await.unwrap();
        }
    }

    #[tokio::test]
    async fn a_blocked_socket_keeps_the_latest_hover_but_all_drag_input() {
        let (client, mut peer) = tokio::io::duplex(1);
        let writer = transport::Writer::new(transport::Framed::new(client), Duration::from_secs(5));
        writer.enqueue(vec![0x55; 4], None, None).await.unwrap();
        assert_eq!(peer.read_u8().await.unwrap(), 0x55);

        let session = test_session();
        session.resume_input();
        let (source_tx, mut source) = commands::channel(16, 4096);
        let (events, _received) = mpsc::channel(16);
        let mut worker = InputWorker::start(
            &mut source,
            session.input_controller(),
            writer.sender(),
            events,
        );
        let mut reference = test_session();
        let mut expected = vec![0x55; 3];
        let mut send = async |command| {
            source_tx
                .try_send(QueuedCommand::new(command, None), None)
                .unwrap();
            // Wait until this input has left the GUI mailbox with the socket blocked.
            timeout(Duration::from_secs(2), worker.activity.changed())
                .await
                .unwrap()
                .unwrap();
        };
        for (x, pressed, keep) in [
            (10, None, false),
            (11, None, true),
            (12, Some(true), true),
            (14, None, true),
            (15, None, true),
            (12, Some(false), true),
            (16, None, false),
            (17, None, true),
        ] {
            let command = || match pressed {
                Some(pressed) => button(pressed),
                None => RdpCommand::Pointer { x, y: 20 },
            };
            let packet = packets(&mut reference, command());
            if keep {
                expected.extend(packet);
            }
            send(command()).await;
        }
        // A focus release with no held input is an ordering barrier even though
        // the protocol has no key-up or button-up packet to write.
        assert!(packets(&mut reference, RdpCommand::ReleaseAll).is_empty());
        send(RdpCommand::ReleaseAll).await;
        let after_focus = || RdpCommand::Pointer { x: 18, y: 20 };
        expected.extend(packets(&mut reference, after_focus()));
        send(after_focus()).await;
        writer.enqueue(vec![0x33], None, None).await.unwrap();
        expected.push(0x33);
        let mut actual = vec![0; expected.len()];
        timeout(Duration::from_secs(2), peer.read_exact(&mut actual))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(actual, expected);
        worker.finish(&mut source).await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn drag_input_reaches_the_wire_before_blocked_graphics_finishes() {
        let mut expected = [
            // Move to (12,20) and press, then drag through both samples.
            [8, 16, 0x20, 0, 8, 12, 0, 20, 0, 0x20, 0, 0x90, 12, 0, 20, 0],
            [8, 16, 0x20, 0, 8, 20, 0, 30, 0, 0x20, 0, 8, 30, 0, 40, 0],
            // The release's coordinates return to (12,20).
            [8, 16, 0x20, 0, 8, 12, 0, 20, 0, 0x20, 0, 0x10, 12, 0, 20, 0],
        ]
        .concat();
        // Start a second drag and leave the tab. The release must precede
        // input from the next interaction even while the desktop is decoding.
        expected.extend_from_slice(&[4, 9, 0x20, 0, 0x90, 12, 0, 20, 0]);
        expected.extend_from_slice(&[4, 9, 0x20, 0, 0x10, 12, 0, 20, 0]);
        expected.extend_from_slice(&[4, 9, 0x20, 0, 8, 7, 0, 8, 0]);
        let (source_tx, mut source) = commands::channel(16, 4096);
        for command in [
            button(true),
            RdpCommand::Pointer { x: 20, y: 30 },
            RdpCommand::Pointer { x: 30, y: 40 },
            button(false),
            button(true),
            RdpCommand::ReleaseAll,
            RdpCommand::Pointer { x: 7, y: 8 },
        ] {
            source_tx
                .try_send(QueuedCommand::new(command, None), None)
                .unwrap();
        }
        let mut session = test_session();
        session.resume_input();
        let input = session.input_controller();
        let (client, mut peer) = tokio::io::duplex(4096);
        let writer = transport::Writer::new(transport::Framed::new(client), Duration::from_secs(2));
        let (events, _received) = mpsc::channel(16);
        let (started_tx, started_rx) = oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let decoding = tokio::spawn(async move {
            protocol::decode_packet(|| {
                std::hint::black_box(&mut session);
                started_tx.send(()).unwrap();
                let _ = release_rx.recv_timeout(Duration::from_secs(3));
            });
            session
        });
        started_rx.await.unwrap();
        let mut worker = InputWorker::start(&mut source, input, writer.sender(), events);
        let mut received = vec![0; expected.len()];
        let read = timeout(Duration::from_millis(500), peer.read_exact(&mut received)).await;
        let independent = !decoding.is_finished();
        let _ = release_tx.send(());
        let _session = decoding.await.unwrap();
        read.unwrap().unwrap();
        assert!(independent, "drag input waited for graphics decoding");
        assert_eq!(received, expected);
        assert_eq!(worker.take_latency().samples, 6);
        worker.finish(&mut source).await.unwrap();
        worker.finish(&mut source).await.unwrap();
        source_tx
            .try_send(
                QueuedCommand::new(RdpCommand::Pointer { x: 9, y: 8 }, None),
                None,
            )
            .unwrap();
        assert!(matches!(
            source.recv().await.unwrap().command,
            RdpCommand::Pointer { x: 9, y: 8 }
        ));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn paste_cancelling_input_waits_for_protocol_cleanup() {
        let mut session = test_session();
        session.resume_input();
        let (tx, mut source) = commands::channel(16, 4096);
        let mut cancelling = QueuedCommand::new(button(true), None);
        cancelling.synchronize = true;
        tx.try_send(cancelling, None).unwrap();
        tx.try_send(QueuedCommand::new(button(false), None), None)
            .unwrap();
        let (client, mut peer) = tokio::io::duplex(4096);
        let writer = transport::Writer::new(transport::Framed::new(client), Duration::from_secs(2));
        let (events, _received) = mpsc::channel(16);
        let mut worker = InputWorker::start(
            &mut source,
            session.input_controller(),
            writer.sender(),
            events,
        );
        let mut command = timeout(Duration::from_secs(1), worker.commands.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            command.command,
            RdpCommand::MouseButton { pressed: true, .. }
        ));
        assert!(
            timeout(Duration::from_millis(20), peer.read_u8())
                .await
                .is_err()
        );
        let completion = command.completion.take();
        let first = packets(&mut session, command.command);
        writer.enqueue(first.clone(), None, None).await.unwrap();
        let mut expected_session = test_session();
        let mut expected = packets(&mut expected_session, button(true));
        assert_eq!(first, expected);
        expected.extend(packets(&mut expected_session, button(false)));
        drop(completion);
        let mut received = vec![0; expected.len()];
        timeout(Duration::from_secs(1), peer.read_exact(&mut received))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(received, expected);
        worker.finish(&mut source).await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn synthetic_input_is_queued_before_a_new_button_press() {
        let mut session = test_session();
        session.resume_input();
        let (tx, mut source) = commands::channel(16, 4096);
        let (client, mut peer) = tokio::io::duplex(4096);
        let writer = transport::Writer::new(transport::Framed::new(client), Duration::from_secs(2));
        let (events, _received) = mpsc::channel(16);
        let mut worker = InputWorker::start(
            &mut source,
            session.input_controller(),
            writer.sender(),
            events,
        );
        let order = worker.order.clone();
        let guard = order.lock().await;
        tx.try_send(QueuedCommand::new(button(true), None), None)
            .unwrap();
        assert!(
            timeout(Duration::from_millis(20), peer.read_u8())
                .await
                .is_err()
        );
        let awake = session.keep_awake().unwrap();
        let [rustrdp::Event::Send(packet)] = awake.as_slice() else {
            panic!("button changed input state before synthetic input was queued");
        };
        let mut expected = packet.clone();
        writer.enqueue(packet.clone(), None, None).await.unwrap();
        drop(guard);
        expected.extend(packets(&mut test_session(), button(true)));
        let mut received = vec![0; expected.len()];
        timeout(Duration::from_secs(1), peer.read_exact(&mut received))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(received, expected);
        assert!(session.keep_awake().unwrap().is_empty());
        worker.finish(&mut source).await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn paste_cancelling_focus_release_finishes_before_later_input() {
        let mut session = test_session();
        session.resume_input();
        let (tx, mut source) = commands::channel(16, 4096);
        for command in [
            RdpCommand::Key {
                scancode: 0x1d,
                pressed: true,
            },
            RdpCommand::ReleaseAll,
            RdpCommand::Pointer { x: 10, y: 11 },
        ] {
            let mut queued = QueuedCommand::new(command, None);
            queued.synchronize = matches!(queued.command, RdpCommand::ReleaseAll);
            tx.try_send(queued, None).unwrap();
        }
        let mut expected_session = test_session();
        let first = packets(
            &mut expected_session,
            RdpCommand::Key {
                scancode: 0x1d,
                pressed: true,
            },
        );
        let mut expected = packets(&mut expected_session, RdpCommand::ReleaseAll);
        expected.extend(packets(
            &mut expected_session,
            RdpCommand::Pointer { x: 10, y: 11 },
        ));
        let (client, mut peer) = tokio::io::duplex(4096);
        let writer = transport::Writer::new(transport::Framed::new(client), Duration::from_secs(2));
        let (events, _received) = mpsc::channel(16);
        let mut worker = InputWorker::start(
            &mut source,
            session.input_controller(),
            writer.sender(),
            events,
        );
        let mut command = timeout(Duration::from_secs(1), worker.commands.recv())
            .await
            .unwrap()
            .unwrap();
        let completion = command.completion.take();
        assert!(matches!(command.command, RdpCommand::ReleaseAll));
        let mut received = vec![0; first.len()];
        peer.read_exact(&mut received).await.unwrap();
        assert_eq!(received, first);
        assert!(
            timeout(Duration::from_millis(20), peer.read_u8())
                .await
                .is_err()
        );
        for event in session.input(rustrdp::Input::ReleaseAll).unwrap() {
            if let rustrdp::Event::Send(bytes) = event {
                writer.enqueue(bytes, None, None).await.unwrap();
            }
        }
        drop(completion);
        let mut received = vec![0; expected.len()];
        timeout(Duration::from_secs(1), peer.read_exact(&mut received))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(received, expected);
        worker.finish(&mut source).await.unwrap();
    }
}

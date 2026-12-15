use crate::session::tests::channel_packet;
use crate::{Channel, Event, GraphicsCodec, Input, MouseButton, Session, wire};

fn pdu(kind: u16, body: &[u8]) -> Vec<u8> {
    let mut bytes = kind.to_le_bytes().to_vec();
    bytes.extend([0, 0]);
    bytes.extend(((body.len() + 8) as u32).to_le_bytes());
    bytes.extend(body);
    bytes
}

fn graphics_packet(commands: impl IntoIterator<Item = Vec<u8>>) -> Vec<u8> {
    let mut bytes = vec![0x30, 7, 0xe0, 4];
    for command in commands {
        bytes.extend(command);
    }
    channel_packet(&bytes)
}

fn reset(width: u32, height: u32) -> Vec<u8> {
    let mut body = Vec::new();
    for value in [width, height, 0] {
        body.extend(value.to_le_bytes());
    }
    body.resize(332, 0);
    pdu(14, &body)
}

#[test]
fn graphics_reset_reports_layout_changes_at_unchanged_pixel_dimensions() {
    let mut session = session();
    let mut packet = reset(2, 2);
    for (chunk, value) in packet[16..]
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip([2i32, 0, 0, 1, 0, 1, 0, -1, 1, -1, 0])
    {
        chunk.copy_from_slice(&value.to_le_bytes());
    }
    assert!(
        session
            .process(&graphics_packet([packet]))
            .unwrap()
            .contains(&Event::ServerMonitorLayout(vec![
                [0, 1, 2, 2],
                [0, 0, 2, 1]
            ]))
    );
}

fn mouse_events(packet: &[u8], fastpath: bool) -> Vec<(u16, u16, u16)> {
    let mut slow = packet.to_vec();
    let (count, mut reader) = if fastpath {
        let mut reader = wire::Reader::new(packet);
        let count = (reader.u8().unwrap() >> 2) & 15;
        assert_ne!(count, 0);
        assert_eq!(wire::per_length(&mut reader).unwrap(), packet.len());
        (usize::from(count), reader)
    } else {
        slow[7] = 0x68;
        let mut reader = wire::Reader::new(wire::mcs_indication(&slow).unwrap().2);
        reader.skip(14).unwrap();
        assert_eq!(reader.u8().unwrap(), 28); // PDUTYPE2_INPUT
        reader.skip(3).unwrap();
        let count = usize::from(reader.u16_le().unwrap());
        reader.skip(2).unwrap();
        (count, reader)
    };
    let events = (0..count)
        .map(|_| {
            if fastpath {
                assert_eq!(reader.u8().unwrap(), 0x20); // FASTPATH_INPUT_EVENT_MOUSE
            } else {
                reader.skip(4).unwrap();
                assert_eq!(reader.u16_le().unwrap(), 0x8001); // INPUT_EVENT_MOUSE
            }
            (
                reader.u16_le().unwrap(),
                reader.u16_le().unwrap(),
                reader.u16_le().unwrap(),
            )
        })
        .collect();
    reader.finish().unwrap();
    events
}

fn frame(id: u32, pixel: [u8; 4]) -> Vec<Vec<u8>> {
    let mut begin = vec![0; 4];
    begin.extend(id.to_le_bytes());
    let mut bitmap = vec![1, 0, 0, 0, 0x20, 0, 0, 0, 0, 2, 0, 2, 0];
    bitmap.extend(16u32.to_le_bytes());
    for _ in 0..4 {
        bitmap.extend(pixel);
    }
    vec![pdu(11, &begin), pdu(1, &bitmap), pdu(12, &id.to_le_bytes())]
}

fn outgoing_dynamic(events: Vec<Event>) -> Vec<Vec<u8>> {
    events
        .into_iter()
        .map(|event| {
            let Event::Send(mut packet) = event else {
                panic!("expected graphics channel packet")
            };
            packet[7] = 0x68;
            let (initiator, channel, payload) = wire::mcs_indication(&packet).unwrap();
            assert_eq!((initiator, channel), (1001, 1004));
            let mut reader = wire::Reader::new(payload);
            let size = reader.u32_le().unwrap() as usize;
            assert_eq!(reader.u32_le().unwrap() & 3, 3);
            let bytes = reader.take(size).unwrap().to_vec();
            reader.finish().unwrap();
            bytes
        })
        .collect()
}

fn session() -> Session {
    session_with(0x000a_0701, 0x82, false)
}
fn session_with(version: u32, flags: u32, qoe: bool) -> Session {
    let baseline = crate::session::tests::session();
    let mut config = baseline.config;
    config.graphics_pipeline = true;
    config.graphics_qoe = qoe;
    config.allow_lossy_bitmaps = true;
    config.frame_acknowledgements = std::num::NonZeroU32::new(3);
    let mut info = baseline.info;
    info.channels.push(Channel {
        id: 1004,
        name: "drdynvc".into(),
    });
    assert!(!info.frame_acknowledgements);
    let mut session = Session::new(config, info).unwrap();
    session.process(&channel_packet(&[0x50, 0, 1, 0])).unwrap();
    let mut create = vec![0x10, 7];
    create.extend(b"Microsoft::Windows::RDS::Graphics\0");
    let responses = outgoing_dynamic(session.process(&channel_packet(&create)).unwrap());
    assert_eq!(responses.len(), 2);
    assert_eq!(responses[0], [0x10, 7, 0, 0, 0, 0]);
    assert_eq!(&responses[1][..4], &[0x30, 7, 0x12, 0]);

    let mut caps = Vec::new();
    for value in [version, 4, flags] {
        caps.extend(value.to_le_bytes());
    }
    session
        .process(&graphics_packet([
            pdu(19, &caps),
            reset(2, 2),
            pdu(9, &[1, 0, 2, 0, 2, 0, 0x20]),
            pdu(15, &[1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]),
        ]))
        .unwrap();
    session
}

#[test]
fn qoe_follows_regular_receipts_only_for_the_latest_supported_frame() {
    for (version, flags, enabled, expected) in [
        (0x0008_0004, 2, true, false),
        (0x000a_0701, 0x82, false, false),
        (0x000a_0701, 0x82, true, true),
    ] {
        let mut session = session_with(version, flags, enabled);
        let packet = graphics_packet(
            frame(70, [1, 2, 3, 0])
                .into_iter()
                .chain(frame(2, [4, 5, 6, 0])),
        );
        session.process(&packet).unwrap();
        let packets = outgoing_dynamic(session.acknowledge_all_graphics_output().unwrap());
        assert_eq!(packets.len(), 2 + usize::from(expected));
        assert_eq!(session.take_acknowledged_frame_count(), 2);
        assert_eq!(session.take_acknowledged_frame_count(), 0);
        assert_eq!(packets[0][2], 13);
        assert_eq!(packets[1][2], 13);
        if expected {
            assert_eq!(
                &packets[2][..14],
                &[0x30, 7, 0x16, 0, 0, 0, 20, 0, 0, 0, 2, 0, 0, 0]
            );
            assert_eq!(packets[2].len(), 22);
        }
        assert!(
            session
                .acknowledge_all_graphics_output()
                .unwrap()
                .is_empty()
        );
    }
}

#[test]
fn graphics_resize_updates_concurrent_mouse_bounds_without_reactivation() {
    for fastpath in [false, true] {
        let mut session = session();
        session.info.fastpath_input = fastpath;
        session
            .process(&graphics_packet([reset(1280, 720)]))
            .unwrap();
        session.resume_input();
        let input = session.input_controller();
        let held = input
            .encode(Input::MouseButton {
                button: MouseButton::Left,
                pressed: true,
                x: 1279,
                y: 719,
            })
            .unwrap()
            .unwrap();
        let mut previous = (1279, 719);
        for (width, height) in [(1920, 1080), (800, 600), (1600, 900)] {
            let events = session
                .process(&graphics_packet([reset(width, height)]))
                .unwrap();
            let (width, height) = (width as u16, height as u16);
            assert!(events.contains(&Event::Resized { width, height }));
            assert_eq!((session.info.width, session.info.height), (width, height));
            // RESETGRAPHICS keeps the session active; no resume_input call is
            // needed, and previously accepted button presses must survive.
            assert!(session.is_active());
            assert!(held.generation.is_valid());
            assert!(session.keep_awake().unwrap().is_empty());
            let release = input.encode(Input::ReleaseAll).unwrap().unwrap();
            assert_eq!(release.packets.len(), 1);
            assert_eq!(
                mouse_events(&release.packets[0], fastpath),
                [(
                    0x1000,
                    previous.0.min(width - 1),
                    previous.1.min(height - 1)
                )]
            );
            let motion = input
                .encode(Input::Pointer {
                    x: u16::MAX,
                    y: u16::MAX,
                })
                .unwrap()
                .unwrap();
            assert_eq!(motion.packets.len(), 1);
            assert_eq!(
                mouse_events(&motion.packets[0], fastpath),
                [(0x0800, width - 1, height - 1)]
            );
            session.sync_input_pointer().unwrap();
            assert_eq!(session.graphics.pointer_position(), (width - 1, height - 1));
            input
                .encode(Input::MouseButton {
                    button: MouseButton::Left,
                    pressed: true,
                    x: width - 1,
                    y: height - 1,
                })
                .unwrap()
                .unwrap();
            previous = (width - 1, height - 1);
        }
    }
}

#[test]
fn only_mapped_output_changes_request_redraw_but_every_completed_frame_can_be_acknowledged() {
    let mut session = session();
    session.take_graphics_damage();
    let [start, bitmap, end]: [_; 3] = frame(10, [1, 2, 3, 0]).try_into().unwrap();
    let initial_pixels = session.graphics().pixels().to_vec();
    for command in [start, bitmap] {
        let events = session.process(&graphics_packet([command])).unwrap();
        assert!(!events.contains(&Event::GraphicsChanged));
        assert_eq!(session.graphics().pixels(), initial_pixels);
    }
    let events = session.process(&graphics_packet([end])).unwrap();
    assert!(events.contains(&Event::GraphicsChanged));
    assert_eq!(&session.graphics().pixels()[..4], &[1, 2, 3, 255]);
    // Leave the previous damage unread. An empty frame still needs an ACK,
    // but it does not produce another desktop update.
    let [start, _, end]: [_; 3] = frame(11, [0; 4]).try_into().unwrap();
    let events = session.process(&graphics_packet([start, end])).unwrap();
    assert!(!events.contains(&Event::GraphicsChanged));
    let token = events
        .into_iter()
        .find_map(|event| match event {
            Event::GraphicsFrameEnd {
                acknowledgement, ..
            } => acknowledgement,
            _ => None,
        })
        .unwrap();
    assert_eq!(
        outgoing_dynamic(session.acknowledge_graphics_output(&token).unwrap()).len(),
        2
    );
}

#[test]
fn graphics_channel_frames_acknowledge_after_consumption_without_legacy_capability() {
    let mut session = session();
    let packet = graphics_packet(
        frame(70, [1, 2, 3, 0])
            .into_iter()
            .chain(frame(2, [4, 5, 6, 0])),
    );
    let mut frames = Vec::new();
    let events = session
        .process_with_frames(&packet, |frame| {
            frames.push((
                frame.id,
                frame.graphics.pixels().to_vec(),
                frame.acknowledgement.unwrap(),
            ));
        })
        .unwrap();
    assert_eq!(frames.len(), 2);
    assert_eq!(frames[0].0, 70);
    assert_eq!(&frames[0].1[..4], &[1, 2, 3, 255]);
    assert_eq!(frames[1].0, 2);
    assert_eq!(&frames[1].1[..4], &[4, 5, 6, 255]);
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, Event::Send(_) | Event::SendTunnel { .. }))
    );
    let receipts: Vec<_> = events
        .into_iter()
        .filter_map(|event| match event {
            Event::GraphicsFrameEnd {
                acknowledgement, ..
            } => acknowledgement,
            _ => None,
        })
        .collect();
    assert_eq!(receipts, [frames[0].2.clone(), frames[1].2.clone()]);
    assert_eq!(session.graphics_codec(), Some(GraphicsCodec::Raw));
    let packets = outgoing_dynamic(session.acknowledge_frame(&frames[1].2).unwrap());
    assert_eq!(packets.len(), 2);
    let pending = frame(2, [4, 5, 6, 0]).iter().map(Vec::len).sum::<usize>() as u32;
    for (packet, (id, total, queued)) in packets.iter().zip([(70u32, 1u32, pending), (2, 2, 0)]) {
        let mut expected = vec![0x30, 7];
        let mut ack = queued.to_le_bytes().to_vec();
        ack.extend(id.to_le_bytes());
        ack.extend(total.to_le_bytes());
        expected.extend(pdu(13, &ack));
        assert_eq!(packet, &expected);
    }
    assert!(session.acknowledge_frame(&frames[0].2).unwrap().is_empty());
    assert!(session.acknowledge_frame(&frames[1].2).unwrap().is_empty());
}

#[test]
fn copied_graphics_output_acknowledges_only_completed_frames_before_presentation() {
    let mut session = session();
    let mut next = frame(20, [8, 9, 10, 0]);
    let next_end = next.pop().unwrap();
    let pending = next.iter().map(Vec::len).sum::<usize>() as u32;
    let packet = graphics_packet(frame(19, [1, 2, 3, 0]).into_iter().chain(next));
    let mut output = None;
    session
        .process_with_frames(&packet, |frame| {
            output = Some((
                frame.graphics.pixels().to_vec(),
                frame.acknowledgement.unwrap(),
            ));
        })
        .unwrap();
    assert!(session.graphics_frame_in_progress());
    let (pixels, receipt) = output.unwrap();
    assert_eq!(&pixels[..4], &[1, 2, 3, 255]);
    let packets = outgoing_dynamic(session.acknowledge_graphics_output(&receipt).unwrap());
    let mut expected = vec![0x30, 7];
    let mut ack = pending.to_le_bytes().to_vec();
    ack.extend(19u32.to_le_bytes());
    ack.extend(1u32.to_le_bytes());
    expected.extend(pdu(13, &ack));
    assert_eq!(packets, [expected]);
    // Neither a duplicate output copy nor a later GUI paint sends a second ACK.
    assert!(
        session
            .acknowledge_graphics_output(&receipt)
            .unwrap()
            .is_empty()
    );
    assert!(session.acknowledge_frame(&receipt).unwrap().is_empty());
    let mut next_receipt = None;
    session
        .process_with_frames(&graphics_packet([next_end]), |frame| {
            assert_eq!(&frame.graphics.pixels()[..4], &[8, 9, 10, 255]);
            next_receipt = frame.acknowledgement;
        })
        .unwrap();
    assert_eq!(
        outgoing_dynamic(
            session
                .acknowledge_graphics_output(&next_receipt.unwrap())
                .unwrap()
        )
        .len(),
        1
    );
}

#[test]
fn closing_graphics_channel_discards_its_open_frame_and_pending_receipts() {
    let mut session = session();
    let events = session
        .process(&graphics_packet(frame(1, [3, 4, 5, 0])))
        .unwrap();
    let receipt = events
        .into_iter()
        .find_map(|event| match event {
            Event::GraphicsFrameEnd {
                acknowledgement, ..
            } => acknowledgement,
            _ => None,
        })
        .unwrap();
    let [start, _, _]: [_; 3] = frame(2, [0; 4]).try_into().unwrap();
    session.process(&graphics_packet([start])).unwrap();
    assert!(session.graphics_frame_in_progress());
    session.process(&channel_packet(&[0x40, 7])).unwrap();
    assert!(!session.graphics_frame_in_progress());
    assert_eq!(&session.graphics().pixels()[..4], &[3, 4, 5, 255]);
    assert!(session.acknowledge_frame(&receipt).unwrap().is_empty());
}

#[test]
fn closing_graphics_channel_preserves_surface_frames_on_the_main_connection() {
    use crate::session::tests::{fast, surface_marker};

    let mut session = session();
    session.info.surface_commands = 0x52;
    session.info.frame_acknowledgements = true;
    session.frame_acknowledgements.reset(true);
    let markers = [
        surface_marker(0, 7),
        surface_marker(1, 7),
        surface_marker(0, 8),
    ]
    .concat();
    let mut receipts = Vec::new();
    session
        .process_with_frames(&fast(&[(4, &markers)]), |frame| {
            receipts.push(frame.acknowledgement.unwrap());
        })
        .unwrap();
    session.process(&channel_packet(&[0x40, 7])).unwrap();
    assert!(session.is_active());
    let info = session.info();
    let expected = [7u32, 8].map(|id| {
        Event::Send(
            wire::share_data(
                info.user_id,
                info.io_channel_id,
                info.share_id,
                0x38,
                &id.to_le_bytes(),
            )
            .unwrap(),
        )
    });
    assert_eq!(
        session.acknowledge_frame(&receipts[0]).unwrap(),
        expected[..1]
    );
    session
        .process_with_frames(&fast(&[(4, &surface_marker(1, 8))]), |frame| {
            receipts.push(frame.acknowledgement.unwrap());
        })
        .unwrap();
    assert_eq!(receipts[1].frame_id(), 8);
    assert_eq!(
        session.acknowledge_frame(&receipts[1]).unwrap(),
        expected[1..]
    );
}

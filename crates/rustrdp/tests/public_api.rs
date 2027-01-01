//! Consumer-side checks: these tests can only use the published API.

use rustrdp::{ClientConfig, Connector, Error, Event, Input, SecurityProtocol, Session, wire};

const SERVER: &[u8] = include_bytes!("../examples/fixtures/server.rdp");
const CONFIRM: &[u8] = &[3, 0, 0, 19, 14, 0xd0, 0, 0, 0, 0, 0, 2, 0, 8, 0, 2, 0, 0, 0];

fn config() -> ClientConfig {
    ClientConfig {
        username: "offline-consumer".into(),
        width: 320,
        height: 200,
        ..ClientConfig::default()
    }
}

fn connector() -> Connector {
    let security = rustrdp::connection::parse_negotiation_response(CONFIRM).unwrap();
    assert_eq!(security, SecurityProtocol::Hybrid);
    Connector::new(config(), security).unwrap()
}

fn frames(mut remaining: &'static [u8]) -> impl Iterator<Item = &'static [u8]> {
    let limit = rustrdp::Limits::default().max_pdu;
    std::iter::from_fn(move || {
        if remaining.is_empty() {
            return None;
        }
        let (_, length) = wire::frame_size(remaining, limit)
            .unwrap()
            .expect("truncated frame header");
        let (frame, rest) = remaining.split_at(length);
        remaining = rest;
        Some(frame)
    })
}

fn establish(mut connector: Connector, transcript: impl Iterator<Item = &'static [u8]>) -> Session {
    assert!(!connector.start().unwrap().is_empty());
    for frame in transcript {
        let output = connector.advance(frame).unwrap();
        if let Some(session) = output.session {
            return session;
        }
    }
    panic!("transcript never activated a desktop");
}

#[test]
fn transport_chunk_boundaries_preserve_early_graphics_and_session_lifecycle() {
    for chunk_size in [1, 3, 47, SERVER.len()] {
        let mut connector = connector();
        let mut outbound = vec![connector.start().unwrap()];
        let mut session: Option<Session> = None;
        let mut buffer = Vec::new();
        let mut frame_count = 0;
        let mut early_graphics = 0;
        let mut disconnects = 0;
        for chunk in SERVER.chunks(chunk_size) {
            buffer.extend_from_slice(chunk);
            while let Some((_, length)) =
                wire::frame_size(&buffer, config().limits.max_pdu).unwrap()
            {
                if buffer.len() < length {
                    break;
                }
                let frame = &buffer[..length];
                let events = if let Some(session) = &mut session {
                    session.process(frame).unwrap()
                } else {
                    let output = connector.advance(frame).unwrap();
                    outbound.extend(output.packets);
                    if let Some(established) = output.session {
                        assert!(established.is_active());
                        assert_eq!(
                            (established.info().width(), established.info().height()),
                            (320, 200)
                        );
                        let graphics = established.graphics();
                        assert_eq!(graphics.pixels().len(), 320 * 200 * 4);
                        let pixel_offset = (4 * 320 + 3) * 4;
                        assert_eq!(
                            &graphics.pixels()[pixel_offset..pixel_offset + 8],
                            &[0x11, 0x22, 0x33, 255, 0x44, 0x55, 0x66, 255],
                        );
                        assert!(graphics.hide_local_pointer());
                        session = Some(established);
                    } else {
                        early_graphics += output
                            .events
                            .iter()
                            .filter(|event| matches!(event, Event::GraphicsChanged))
                            .count();
                    }
                    output.events
                };
                for event in events {
                    match event {
                        Event::Send(packet) => outbound.push(packet),
                        Event::Disconnected { reason } => {
                            assert_eq!(reason, 3);
                            disconnects += 1;
                        }
                        _ => {}
                    }
                }
                buffer.drain(..length);
                frame_count += 1;
            }
        }
        assert!(buffer.is_empty());
        assert_eq!(frame_count, 16);
        assert_eq!(early_graphics, 2);
        assert_eq!(disconnects, 1);
        for packet in outbound {
            assert_eq!(
                wire::frame_size(&packet, config().limits.max_pdu)
                    .unwrap()
                    .unwrap()
                    .1,
                packet.len()
            );
        }
        let mut session = session.unwrap();
        assert!(!session.is_active());
        assert!(!session.graphics().hide_local_pointer());
        assert!(session.input(Input::ReleaseAll).is_err());
        assert!(session.process(&[0, 5, 6, 0, 0]).is_err());
    }
}

#[test]
fn input_errors_leave_session_usable_but_protocol_errors_close_it() {
    let mut session = establish(connector(), frames(SERVER));
    assert_eq!(
        session.input(Input::Key {
            scancode: 0x1234,
            pressed: true
        }),
        Err(Error::Invalid("keyboard scan code")),
    );
    assert!(session.is_active());
    let pressed = session
        .input(Input::Key {
            scancode: 0x1e,
            pressed: true,
        })
        .unwrap();
    assert!(matches!(pressed.as_slice(), [Event::Send(_)]));
    assert!(matches!(
        session.input(Input::ReleaseAll).unwrap().as_slice(),
        [Event::Send(_)]
    ));
    assert!(session.input(Input::ReleaseAll).unwrap().is_empty());

    // Complete fast-path frame, incomplete pointer-position update.
    assert!(session.process(&[0, 6, 8, 1, 0, 0]).is_err());
    assert!(!session.is_active());
    assert!(session.set_clipboard("after failure".into()).is_err());
    assert!(session.resize(640, 480).is_err());
}

#[test]
fn truncated_frames_fail_terminally_at_every_connection_phase() {
    let transcript: Vec<_> = frames(SERVER).collect();
    for (index, frame) in transcript.iter().enumerate() {
        for length in 0..frame.len() {
            let mut connector = connector();
            let _initial = connector.start().unwrap();
            let mut session = None;
            for previous in &transcript[..index] {
                if let Some(active) = &mut session {
                    let _: Vec<Event> = Session::process(active, previous).unwrap();
                } else {
                    session = connector.advance(previous).unwrap().session;
                }
            }
            if let Some(mut session) = session {
                assert!(
                    session.process(&frame[..length]).is_err(),
                    "frame {index}, length {length}"
                );
                assert!(!session.is_active());
                assert!(session.process(frame).is_err());
            } else {
                assert!(
                    connector.advance(&frame[..length]).is_err(),
                    "frame {index}, length {length}"
                );
                assert!(connector.advance(frame).is_err());
            }
        }
    }
}

fn freerdp_clipboard_session() -> rustrdp::Result<(Session, impl Iterator<Item = &'static [u8]>)> {
    use rustrdp::connection::NegotiationMode;

    // FreeRDP 3.33.1 loopback. All server frames and the client's cliprdr
    // frames in wire order, without TLS records or client login data.
    let mut transcript = frames(include_bytes!("fixtures/freerdp-clipboard.rdp"));
    let negotiation = NegotiationMode::TlsOnly.response(transcript.next().unwrap())?;
    let config = ClientConfig {
        username: "loopback".into(),
        clipboard_files: true,
        ..ClientConfig::default()
    };
    let connector = Connector::from_negotiation(config, negotiation)?;
    Ok((establish(connector, transcript.by_ref()), transcript))
}

#[test]
fn closed_session_has_no_pending_clipboard_sizes() -> rustrdp::Result<()> {
    for graceful in [true, false] {
        let (mut session, mut transcript) = freerdp_clipboard_session()?;
        while session.pending_clipboard_file_sizes().is_none() {
            let frame = transcript.next().expect("missing file size query");
            for event in session.process(frame)? {
                if let Event::Send(bytes) = event {
                    assert_eq!(transcript.next(), Some(bytes.as_slice()));
                }
            }
        }
        if graceful {
            session.process(&rustrdp::connection::USER_DISCONNECT)?;
        } else {
            assert!(session.process(&[3]).is_err());
        }
        assert!(!session.is_active());
        assert!(!session.clipboard_file_streams_available());
        assert_eq!(session.pending_clipboard_file_sizes(), None);
    }
    Ok(())
}

#[test]
fn freerdp_clipboard_falls_back_and_accepts_the_next_copy() -> rustrdp::Result<()> {
    use std::collections::VecDeque;

    let (mut session, mut transcript) = freerdp_clipboard_session()?;
    let mut offer = 0;
    let mut released = Vec::new();
    let mut size_queries = Vec::new();
    let mut downloads = Vec::new();
    let mut texts = Vec::new();
    while let Some(frame) = transcript.next() {
        let mut events = VecDeque::from(session.process(frame)?);
        while let Some(event) = events.pop_front() {
            match event {
                // Check the exact request, including stream IDs, ranges and locks,
                // before giving the client the corresponding server response.
                Event::Send(bytes) => {
                    assert_eq!(transcript.next(), Some(bytes.as_slice()), "offer {offer}")
                }
                Event::ClipboardOffer => offer += 1,
                Event::ClipboardFiles { offer_id, files } => {
                    assert_eq!(offer, 1);
                    assert_eq!(files.len(), 1);
                    assert_eq!(files[0].name, "demo.txt");
                    assert!(!files[0].directory);
                    assert_eq!(files[0].size, 5); // Descriptor omitted FD_FILESIZE.
                    events.extend(session.request_clipboard_file(offer_id, 0, 0, 5)?);
                }
                Event::ClipboardFileContents { request, data } => {
                    downloads.push((offer, data));
                    events.extend(session.cancel_remote_files(request.offer_id)?);
                }
                Event::ClipboardRemoteFilesCancelled { .. } => released.push(offer),
                Event::ClipboardText(text) => texts.push((offer, text)),
                Event::ClipboardContent(_) => panic!("unexpected rich content on offer {offer}"),
                Event::RequestRejected(error) => panic!("offer {offer} rejected: {error:?}"),
                Event::Disconnected { reason } => panic!("disconnected: {reason}"),
                _ => {}
            }
        }
        if let Some((_, remaining)) = session.pending_clipboard_file_sizes() {
            size_queries.push((offer, remaining));
        }
    }
    assert_eq!(size_queries, [(1, 1), (2, 1)]);
    assert_eq!(offer, 5);
    assert_eq!(released, [1, 2, 3, 4]);
    assert_eq!(downloads, [(1, Some(b"hello".to_vec()))]);
    // Offer 4 has no alternative format. Offer 5 must still succeed.
    assert_eq!(
        texts,
        [
            (2, "size refused".into()),
            (3, "list refused".into()),
            (5, "still connected ✓".into()),
        ]
    );
    assert!(session.is_active());
    Ok(())
}

#[test]
fn clipboard_publication_completes_only_after_its_own_format_response() {
    let mut session = establish(connector(), frames(SERVER));
    // Fixed MCS SendDataIndication from server 1002 on cliprdr channel 1004,
    // carrying a complete eight-byte CLIPRDR message. No internal API is used.
    let message = |kind: u8, flags: u8| {
        [
            3, 0, 0, 30, 2, 0xf0, 0x80, 0x68, 0, 1, 3, 0xec, 0x70, 16, 8, 0, 0, 0, 3, 0, 0, 0,
            kind, 0, flags, 0, 0, 0, 0, 0,
        ]
    };
    session.process(&message(1, 0)).unwrap(); // Monitor ready; advertise empty list.
    session.set_clipboard("Ubuntu → Windows".into()).unwrap();
    assert!(!session.clipboard_ready());
    let outputs = session.process(&message(3, 1)).unwrap(); // Initial empty-list ACK.
    assert!(!outputs.contains(&Event::ClipboardPublished));
    assert!(!session.clipboard_ready());

    assert_eq!(
        session.process(&message(3, 1)).unwrap(),
        [Event::ClipboardPublished]
    );
    assert!(session.clipboard_ready());
    assert_eq!(
        session.set_clipboard("Ubuntu → Windows".into()).unwrap(),
        [Event::ClipboardPublished]
    );

    session.set_clipboard("later".into()).unwrap();
    let outputs = session.process(&message(2, 0)).unwrap(); // Remote ownership supersedes it.
    assert!(outputs.contains(&Event::ClipboardPublishRejected));
    assert!(!session.clipboard_ready());
    assert!(
        !session
            .process(&message(3, 1))
            .unwrap()
            .contains(&Event::ClipboardPublished)
    );
    assert!(session.is_active());
}

#[test]
fn framing_bounds_declared_bodies_before_allocating_them() {
    assert_eq!(wire::frame_size(&[3, 0, 0], 1024), Ok(None));
    assert_eq!(
        wire::frame_size(&[3, 0, 0, 19], 1024),
        Ok(Some((wire::FrameKind::X224, 19)))
    );
    assert!(matches!(
        wire::frame_size(&[3, 0, 0xff, 0xff], 1024),
        Err(Error::Limit(_))
    ));
    assert_eq!(wire::credssp_size(&[0x30, 0x82, 0x01], 1024), Ok(None));
    assert!(matches!(
        wire::credssp_size(&[0x30, 0x82, 0xff, 0xff], 1024),
        Err(Error::Limit(_))
    ));
}

#[cfg(feature = "licensing")]
#[test]
fn optional_license_client_accepts_servers_that_need_no_cal_exchange() {
    use rustrdp::connection::licensing::{LicenseEntropy, LicenseIdentity};

    // Fixed values are ONLY for this offline fixture. A live caller must supply
    // fresh CSPRNG output and an identity persisted with its server-bound CAL.
    let connector = connector()
        .with_licensing(
            LicenseIdentity {
                platform_id: 0x0401_0000,
                hardware_id: [1; 16],
            },
            LicenseEntropy::new([2; 32], [3; 48]),
            None,
        )
        .unwrap();
    assert!(establish(connector, frames(SERVER)).is_active());
}

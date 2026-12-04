use super::*;

#[test]
fn remote_sender_invitation_negotiates_a_receiver_before_file_selection_data() {
    let mut receiver = Protocol::download();
    let mut invitation = b"**\x18B00000000000000\r\n\x11".as_slice();
    let reply = receiver.step(&mut invitation).unwrap();
    assert!(matches!(reply, Action::Write(bytes) if bytes.starts_with(b"**\x18B01")));
}

fn header(kind: u8, position: u32) -> Vec<u8> {
    wire::encode_header(kind, position, Encoding::Hex, false)
}

fn poll(protocol: &mut Protocol, input: &mut &[u8]) -> Action {
    protocol.step(input).unwrap()
}

fn check_control(action: Action, kind: u8, position: u32) {
    let Action::Write(bytes) = action else {
        panic!("expected wire header, got {action:?}");
    };
    let decoded = Decoder::default()
        .header(&mut bytes.as_slice())
        .unwrap()
        .unwrap();
    assert_eq!((decoded.kind, decoded.position), (kind, position));
}

#[test]
fn negotiated_crc16_and_small_receiver_buffer_allow_progress_without_an_extra_peer_byte() {
    let mut sender = Protocol::upload(vec![Offer {
        name: b"log.bin".to_vec(),
        size: 9,
        modified: Some(0o12345670),
    }]);
    let init = header(ZRINIT, u32::from_le_bytes([3, 0, 0, ESCCTL]));
    let mut input = init.as_slice();
    let Action::Write(offer) = poll(&mut sender, &mut input) else {
        panic!("expected a file offer")
    };
    let mut offer = offer.as_slice();
    let mut decoder = Decoder::default();
    let zfile = decoder.header(&mut offer).unwrap().unwrap();
    assert_eq!(zfile.encoding, Encoding::Bin16);
    assert_eq!(zfile.position.to_le_bytes(), [0, 0, 7, 1]);
    assert_eq!(zfile.kind, ZFILE);
    let info = decoder.packet(&mut offer, zfile.encoding).unwrap().unwrap();
    assert_eq!(info.data, b"log.bin\x009 12345670 100600\0");
    assert_eq!(poll(&mut sender, &mut input), Action::Wait);
    let response = header(ZRPOS, 0);
    let mut input = response.as_slice();
    check_control(poll(&mut sender, &mut input), ZDATA, 0);
    assert_eq!(
        poll(&mut sender, &mut input),
        Action::Read {
            index: 0,
            offset: 0,
            len: 3
        }
    );
    sender.provide(&[0, 1, 2]).unwrap();
    let Action::Write(data) = poll(&mut sender, &mut input) else {
        panic!("expected file data")
    };
    assert!(!data.contains(&1));
    let chunk = decoder
        .packet(&mut data.as_slice(), Encoding::Bin16)
        .unwrap()
        .unwrap();
    assert_eq!(
        chunk,
        Packet {
            data: vec![0, 1, 2],
            end: End::EndAck
        }
    );
    assert_eq!(poll(&mut sender, &mut input), Action::Wait);

    // A stale ACK has no effect. A receiver can explicitly replay the file from
    // a different offset, even when the sender already filled its read window.
    assert_eq!(
        poll(&mut sender, &mut header(ZACK, 2).as_slice()),
        Action::Wait
    );
    let resync = header(ZRPOS, 1);
    let mut input = resync.as_slice();
    check_control(poll(&mut sender, &mut input), ZDATA, 1);
    assert_eq!(
        poll(&mut sender, &mut input),
        Action::Read {
            index: 0,
            offset: 1,
            len: 3
        }
    );
}

#[test]
fn download_retries_bad_crc_at_last_saved_offset_and_keeps_the_shell_tail() {
    let mut receiver = Protocol::download();
    let mut offer = wire::encode_header(ZFILE, 0, Encoding::Bin32, false);
    offer.extend(wire::encode_packet(
        b"log.txt\x006 0 100600\0",
        End::EndAck,
        Encoding::Bin32,
        false,
    ));
    let mut input = offer.as_slice();
    assert_eq!(
        poll(&mut receiver, &mut input),
        Action::BeginFile {
            name: b"log.txt".to_vec(),
            modified: None,
            size: Some(6)
        }
    );
    check_control(poll(&mut receiver, &mut input), ZRPOS, 0);
    assert_eq!(poll(&mut receiver, &mut input), Action::Wait);

    let mut data = wire::encode_header(ZDATA, 0, Encoding::Bin32, false);
    data.extend(wire::encode_packet(
        b"abc",
        End::ContinueAck,
        Encoding::Bin32,
        false,
    ));
    let mut bad = wire::encode_packet(b"def", End::End, Encoding::Bin32, false);
    bad[0] ^= 1;
    data.extend(bad);
    let mut input = data.as_slice();
    assert_eq!(
        poll(&mut receiver, &mut input),
        Action::Save(b"abc".to_vec())
    );
    check_control(poll(&mut receiver, &mut input), ZACK, 3);
    check_control(poll(&mut receiver, &mut input), ZRPOS, 3);
    assert_eq!(poll(&mut receiver, &mut input), Action::Wait);
    let mut repair = wire::encode_header(ZDATA, 3, Encoding::Bin16, false);
    repair.extend(wire::encode_packet(
        b"def",
        End::End,
        Encoding::Bin16,
        false,
    ));
    repair.extend(header(ZEOF, 6));
    repair.extend(header(ZFIN, 0));
    repair.extend(b"OO$ ");
    let mut input = repair.as_slice();
    assert_eq!(
        poll(&mut receiver, &mut input),
        Action::Save(b"def".to_vec())
    );
    assert_eq!(poll(&mut receiver, &mut input), Action::EndFile);
    check_control(
        poll(&mut receiver, &mut input),
        ZRINIT,
        u32::from_le_bytes([0, 0, 0, CANFDX | CANOVIO | CANFC32]),
    );
    check_control(poll(&mut receiver, &mut input), ZFIN, 0);
    assert_eq!(poll(&mut receiver, &mut input), Action::Finished);
    assert_eq!(input, b"$ ");
}

#[test]
fn malformed_metadata_and_remote_commands_cannot_start_a_file() {
    for metadata in [
        b"unclosed".as_slice(),
        b"x\0-1",
        b"x\x004294967296",
        b"x\0garbage",
        b"\0",
    ] {
        let mut receiver = Protocol::download();
        let mut offer = wire::encode_header(ZFILE, 0, Encoding::Bin16, false);
        offer.extend(wire::encode_packet(
            metadata,
            End::EndAck,
            Encoding::Bin16,
            false,
        ));
        assert!(
            receiver.step(&mut offer.as_slice()).is_err(),
            "{metadata:?}"
        );
    }
    let mut receiver = Protocol::download();
    assert!(receiver.step(&mut header(ZCOMMAND, 0).as_slice()).is_err());
}

#[test]
fn download_hands_back_the_shell_when_the_pty_discards_over_and_out() {
    let fin = header(ZFIN, 0);
    let invitation = header(ZRQINIT, 0);
    let banner = [vec![b'*'; 80], fin.clone()].concat();
    for terminal in [
        b"ready-mixed\r\n".as_slice(),
        b"OK\r\n",
        b"\x11O\x13K\r\n",
        b"** prompt",
        &invitation,
        &banner,
    ] {
        for split in 0..=terminal.len() {
            let mut receiver = Protocol::download();
            check_control(poll(&mut receiver, &mut fin.as_slice()), ZFIN, 0);
            let mut first = &terminal[..split];
            let action = poll(&mut receiver, &mut first);
            let tail = [first, &terminal[split..]].concat();
            let mut tail = tail.as_slice();
            if action == Action::Wait {
                assert_eq!(poll(&mut receiver, &mut tail), Action::Finished);
            } else {
                assert_eq!(action, Action::Finished);
            }
            assert_eq!(tail, terminal);
        }
    }
}

#[test]
fn download_accepts_flow_control_during_over_and_out() {
    let fin = header(ZFIN, 0);
    let reply = b"\x11O\x93O";
    for split in 0..=reply.len() {
        let mut receiver = Protocol::download();
        check_control(poll(&mut receiver, &mut fin.as_slice()), ZFIN, 0);
        let mut first = &reply[..split];
        let action = poll(&mut receiver, &mut first);
        if split != reply.len() {
            assert_eq!(action, Action::Wait);
        }
        let tail = [first, &reply[split..], b"$ "].concat();
        let mut tail = tail.as_slice();
        assert_eq!(poll(&mut receiver, &mut tail), Action::Finished);
        assert_eq!(tail, b"$ ");
    }
}

#[test]
fn download_acknowledges_repeated_fin_then_releases_a_silent_shell() {
    let fin = header(ZFIN, 0);
    for split in 1..fin.len() {
        let mut receiver = Protocol::download();
        check_control(poll(&mut receiver, &mut fin.as_slice()), ZFIN, 0);
        let mut first = &fin[..split];
        assert_eq!(poll(&mut receiver, &mut first), Action::Wait);
        let tail = [first, &fin[split..]].concat();
        check_control(poll(&mut receiver, &mut tail.as_slice()), ZFIN, 0);
        receiver.timeout().unwrap();
        assert_eq!(poll(&mut receiver, &mut &[][..]), Action::Finished);
    }
}

#[test]
fn finish_and_cancellation_tails_survive_every_split() {
    let fin = header(ZFIN, 0);
    for split in 0..=2 {
        let mut receiver = Protocol::download();
        check_control(poll(&mut receiver, &mut fin.as_slice()), ZFIN, 0);
        let mut first = &b"OO"[..split];
        let action = poll(&mut receiver, &mut first);
        if split != 2 {
            assert_eq!(action, Action::Wait);
        }
        let tail = [first, &b"OO"[split..], b"$ "].concat();
        let mut tail = tail.as_slice();
        assert_eq!(poll(&mut receiver, &mut tail), Action::Finished);
        assert_eq!(tail, b"$ ");
    }
    let abort = [vec![0x18; 8], vec![8; 8]].concat();
    for closing in [false, true] {
        for split in 0..=abort.len() {
            let mut receiver = Protocol::download();
            if closing {
                check_control(poll(&mut receiver, &mut fin.as_slice()), ZFIN, 0);
            }
            let mut first = &abort[..split];
            let action = poll(&mut receiver, &mut first);
            if split != abort.len() {
                assert_eq!(action, Action::Wait);
            }
            let tail = [first, &abort[split..], b"cancelled\r\n$ "].concat();
            let mut tail = tail.as_slice();
            assert_eq!(poll(&mut receiver, &mut tail), Action::PeerCancelled);
            assert_eq!(tail, b"cancelled\r\n$ ");
        }
    }
}

#[test]
fn file_checksums_and_skips_do_not_report_a_successful_upload() {
    let mut sender = Protocol::upload(vec![
        Offer {
            name: b"exists".to_vec(),
            modified: None,
            size: 3,
        },
        Offer {
            name: b"empty".to_vec(),
            modified: None,
            size: 0,
        },
    ]);
    let init = header(
        ZRINIT,
        u32::from_le_bytes([0, 0, 0, CANFC32 | CANOVIO | CANFDX]),
    );
    check_control(
        poll(&mut sender, &mut init.as_slice()),
        ZFILE,
        u32::from_le_bytes([0, 0, 7, 1]),
    );
    let mut empty = &[][..];
    let prefix = header(ZCRC, 2);
    let mut input = prefix.as_slice();
    assert_eq!(
        poll(&mut sender, &mut input),
        Action::Read {
            index: 0,
            offset: 0,
            len: 2
        }
    );
    assert!(!sender.provide(b"ab").unwrap());
    check_control(poll(&mut sender, &mut empty), ZCRC, wire::crc32(b"ab"));
    let skipped = header(ZSKIP, 0);
    let mut input = skipped.as_slice();
    assert_eq!(poll(&mut sender, &mut input), Action::Skipped { index: 0 });
    check_control(
        poll(&mut sender, &mut input),
        ZFILE,
        u32::from_le_bytes([0, 0, 7, 1]),
    );
    let ready = header(ZRPOS, 0);
    let mut input = ready.as_slice();
    check_control(poll(&mut sender, &mut input), ZDATA, 0);
    let Action::Write(end) = poll(&mut sender, &mut input) else {
        panic!("expected empty data and EOF")
    };
    let mut end = end.as_slice();
    let mut decoder = Decoder::default();
    assert_eq!(
        decoder.packet(&mut end, Encoding::Bin32).unwrap().unwrap(),
        Packet {
            data: vec![],
            end: End::End
        }
    );
    assert_eq!(decoder.header(&mut end).unwrap().unwrap().kind, ZEOF);
    let mut input = init.as_slice();
    assert_eq!(poll(&mut sender, &mut input), Action::Sent { index: 1 });
    check_control(poll(&mut sender, &mut input), ZFIN, 0);
    let mut end = header(ZFIN, 0);
    end.extend(b"remote$ ");
    let mut end = end.as_slice();
    assert_eq!(poll(&mut sender, &mut end), Action::Write(b"OO".to_vec()));
    assert_eq!(poll(&mut sender, &mut end), Action::Finished);
    assert_eq!(end, b"remote$ ");
}

#[test]
fn timeout_resends_boundedly_and_peer_cancel_without_trailer_exits_at_timeout() {
    let mut receiver = Protocol::download();
    for _ in 0..MAX_RETRIES {
        receiver.timeout().unwrap();
        check_control(
            poll(&mut receiver, &mut &[][..]),
            ZRINIT,
            u32::from_le_bytes([0, 0, 0, CANFDX | CANOVIO | CANFC32]),
        );
    }
    assert!(receiver.timeout().is_err());
    let mut receiver = Protocol::download();
    assert_eq!(poll(&mut receiver, &mut &[0x18; 5][..]), Action::Wait);
    receiver.timeout().unwrap();
    assert_eq!(poll(&mut receiver, &mut &[][..]), Action::PeerCancelled);
}

#[test]
fn peer_abort_answers_fin_and_reports_cancellation() {
    let mut sender = Protocol::upload(Vec::new());
    let abort = header(ZABORT, 0);
    let mut input = abort.as_slice();
    check_control(poll(&mut sender, &mut input), ZFIN, 0);
    assert_eq!(poll(&mut sender, &mut input), Action::Wait);
    let end = [header(ZFIN, 0), b"shell$ ".to_vec()].concat();
    let mut input = end.as_slice();
    assert_eq!(poll(&mut sender, &mut input), Action::Write(b"OO".to_vec()));
    assert_eq!(poll(&mut sender, &mut input), Action::PeerCancelled);
    assert_eq!(input, b"shell$ ");
}

#[test]
fn repeated_bad_payload_at_the_same_offset_exhausts_the_retry_limit() {
    let mut receiver = Protocol::download();
    let mut offer = header(ZFILE, 0);
    offer.extend(wire::encode_packet(
        b"x\x001\0",
        End::EndAck,
        Encoding::Hex,
        false,
    ));
    let mut offer = offer.as_slice();
    assert!(matches!(
        poll(&mut receiver, &mut offer),
        Action::BeginFile { .. }
    ));
    check_control(poll(&mut receiver, &mut offer), ZRPOS, 0);
    let mut bad_data = header(ZDATA, 0);
    let mut bad = wire::encode_packet(b"x", End::End, Encoding::Hex, false);
    bad[0] ^= 1;
    bad_data.extend(bad);
    for _ in 0..MAX_RETRIES {
        check_control(poll(&mut receiver, &mut bad_data.as_slice()), ZRPOS, 0);
    }
    assert!(receiver.step(&mut bad_data.as_slice()).is_err());
}

#[test]
fn skipped_download_does_not_request_data_and_the_next_offer_is_accepted() {
    let mut receiver = Protocol::download();
    for (name, skip) in [(b"exists".as_slice(), true), (b"new", false)] {
        let mut offer = header(ZFILE, 0);
        let metadata = [name, b"\x001 0\0"].concat();
        offer.extend(wire::encode_packet(
            &metadata,
            End::EndAck,
            Encoding::Hex,
            false,
        ));
        let mut input = offer.as_slice();
        assert_eq!(
            poll(&mut receiver, &mut input),
            Action::BeginFile {
                name: name.to_vec(),
                modified: None,
                size: Some(1)
            }
        );
        if skip {
            receiver.skip_download().unwrap();
        }
        check_control(
            poll(&mut receiver, &mut input),
            if skip { ZSKIP } else { ZRPOS },
            0,
        );
        assert_eq!(poll(&mut receiver, &mut input), Action::Wait);
    }
}

#[test]
fn full_duplex_receiver_with_unlimited_buffer_streams_to_eof_without_stop_and_wait() {
    let size = 160 * 1024;
    let mut sender = Protocol::upload(vec![Offer {
        name: b"db".to_vec(),
        modified: None,
        size,
    }]);
    let flags = CANFC32 | CANFDX | CANOVIO;
    let init = header(ZRINIT, u32::from_le_bytes([0, 0, 0, flags]));
    check_control(
        poll(&mut sender, &mut init.as_slice()),
        ZFILE,
        u32::from_le_bytes([0, 0, 7, 1]),
    );
    let response = header(ZRPOS, 0);
    let mut input = response.as_slice();
    check_control(poll(&mut sender, &mut input), ZDATA, 0);
    let mut position = 0;
    while position != size {
        let Action::Read { offset, len, .. } = poll(&mut sender, &mut input) else {
            panic!("unnecessary round trip at {position}")
        };
        assert_eq!(offset, position);
        assert!(sender.provide(&vec![42; len]).unwrap());
        assert!(matches!(poll(&mut sender, &mut input), Action::Write(_)));
        position += len as u32;
    }
    assert_eq!(poll(&mut sender, &mut input), Action::Wait);
}

#[test]
fn remote_file_offers_decode_optional_octal_unix_seconds() {
    for (fields, expected) in [
        ("1 12345670 100777", Some(0o12345670)),
        ("1 0 100777", None),
        ("1", None),
        ("1 77777777777777777", None),
        ("1 invalid", None),
        ("1 9", None),
        ("1\0 12345670", None),
    ] {
        let mut receiver = Protocol::download();
        let mut offer = header(ZFILE, 0);
        let payload = [b"name\0", fields.as_bytes(), b"\0"].concat();
        offer.extend(wire::encode_packet(
            &payload,
            End::EndAck,
            Encoding::Hex,
            false,
        ));
        assert_eq!(
            poll(&mut receiver, &mut offer.as_slice()),
            Action::BeginFile {
                name: b"name".to_vec(),
                size: Some(1),
                modified: expected
            },
            "{fields}"
        );
    }
}

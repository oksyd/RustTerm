use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

// Server SendDataIndication to the fixture's drdynvc channel (1005).
fn dynamic_packet(payload: &[u8]) -> tokio_util::bytes::Bytes {
    channel_fragment(1005, payload.len() as u32, 3, payload)
}

fn channel_fragment(
    channel: u16,
    total: u32,
    flags: u32,
    payload: &[u8],
) -> tokio_util::bytes::Bytes {
    let mut data = Vec::with_capacity(23 + payload.len());
    data.extend_from_slice(&[3, 0, 0, 0, 2, 0xf0, 0x80, 0x68, 0, 1]);
    data.extend_from_slice(&channel.to_be_bytes());
    data.push(0x70);
    let length = (payload.len() + 8) as u16;
    if length >= 128 {
        data.extend((length | 0x8000).to_be_bytes());
    } else {
        data.push(length as u8);
    }
    data.extend_from_slice(&total.to_le_bytes());
    data.extend_from_slice(&flags.to_le_bytes());
    data.extend_from_slice(payload);
    let length = (data.len() as u16).to_be_bytes();
    data[2..4].copy_from_slice(&length);
    data.into()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn clipboard_length_diagnostic_uses_the_complete_message_and_survives_a_fatal_error() {
    let (socket, _peer) = tokio::io::duplex(65536);
    let (_source, mut commands) = commands::channel(16, 65536);
    let (events, mut received) = mpsc::channel(16);
    let (_presenter, mut presented) = watch::channel(None);
    let mut sequence = 0;
    let frontend = Frontend {
        events: &events,
        frames: watch::channel(None).0,
        presented: &mut presented,
        frame_sequence: &mut sequence,
        redirection: redirection(watch::channel(None).0),
    };
    let mut worker = Worker::start(
        ready(crate::rdp::input_worker::test_session(), socket),
        &mut commands,
        frontend,
    )
    .await
    .unwrap();
    worker.clipboard_packet(1, 0, &[]).await;
    worker.clipboard_packet(3, 1, &[]).await;
    let mut list = [0; 36];
    list[0] = 13;
    worker.clipboard_packet(2, 0, &list).await;
    while received.try_recv().is_ok() {}

    let first = channel_fragment(1004, 14, 1, &[5, 0, 1, 0, 4, 0, 0, 0, b'A']);
    worker.process_packet(first, None).await.unwrap();
    assert!(received.try_recv().is_err());
    let last = channel_fragment(1004, 14, 2, &[0; 5]);
    worker.process_packet(last, None).await.unwrap();
    let Ok(RdpEvent::ClipboardLengthMismatch(issue)) = received.try_recv() else {
        panic!("missing clipboard length diagnostic");
    };
    assert_eq!(
        (issue.message_type, issue.flags, issue.format_id),
        (5, 1, Some(13))
    );
    assert_eq!((issue.declared, issue.received), (4, 6));
    assert!(worker.session.is_active());

    let short = channel_fragment(1004, 8, 3, &[2, 0, 0, 0, 36, 0, 0, 0]);
    assert!(worker.process_packet(short, None).await.is_err());
    assert!(matches!(
        received.try_recv(),
        Ok(RdpEvent::ClipboardLengthMismatch(issue))
            if issue.message_type == 2 && issue.declared == 36 && issue.received == 0
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn terminal_paste_preserves_shift_for_local_and_remote_clipboards() {
    let mut session = crate::rdp::input_worker::test_session();
    for (kind, flags) in [(1u16, 0u16), (3, 1)] {
        let mut body = kind.to_le_bytes().to_vec();
        body.extend(flags.to_le_bytes());
        body.extend([0; 4]);
        session
            .process(&channel_fragment(1004, 8, 3, &body))
            .unwrap();
    }
    let (socket, peer) = tokio::io::duplex(65536);
    let mut peer = Framed::new(peer);
    let (_source, mut commands) = commands::channel(16, 65536);
    let (events, _received) = mpsc::channel(16);
    let (frames, _) = watch::channel(None);
    let (_presented, mut presented) = watch::channel(None);
    let mut sequence = 0;
    let frontend = Frontend {
        events: &events,
        frames,
        presented: &mut presented,
        frame_sequence: &mut sequence,
        redirection: redirection(watch::channel(None).0),
    };
    let mut worker = Worker::start(ready(session, socket), &mut commands, frontend)
        .await
        .unwrap();
    let command = RdpCommand::Clipboard {
        revision: 1,
        action: RdpClipboardAction::PasteText("terminal text".into(), RdpPasteShortcut::CtrlShiftV),
    };
    let queued = QueuedCommand::new(command, Some(CancellationToken::new()));
    let Step::Outputs(offer) = worker.command(queued, Some(1)).await.unwrap() else {
        panic!("expected clipboard format list");
    };
    worker.output(offer, None, Some(1), false).await.unwrap();
    let formats = timeout(Duration::from_secs(2), peer.read_pdu())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(formats[0], 3); // TPKT clipboard format list
    assert!(worker.deliveries.is_empty());
    worker.clipboard_packet(3, 1, &[]).await;
    let expected = crate::rdp::input_worker::test_session()
        .input(Input::PasteWithShift)
        .unwrap();
    for remote in [false, true] {
        if remote {
            let queued = QueuedCommand::new(
                RdpCommand::PasteRemote(RdpPasteShortcut::CtrlShiftV),
                Some(CancellationToken::new()),
            );
            assert!(matches!(
                worker.command(queued, None).await.unwrap(),
                Step::Skip
            ));
        }
        let paste = timeout(Duration::from_secs(2), peer.read_pdu())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(&expected[..], [Event::Send(packet)] if packet[..] == paste[..]));
        if remote {
            assert!(worker.deliveries.is_empty());
        } else {
            assert_eq!(worker.deliveries.len(), 1);
            let delivered = worker.deliveries.join_next().await;
            worker.delivered(delivered).await.unwrap();
        }
    }
    worker.input_worker.finish(&mut commands).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pasting_a_single_image_file_offers_pixels_and_the_original_file_together() {
    paste_image_file(None).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn previous_clipboard_ack_cannot_trigger_a_file_paste_during_preparation() {
    paste_image_file(Some(1)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn previous_clipboard_rejection_cannot_cancel_a_file_paste_during_preparation() {
    paste_image_file(Some(2)).await;
}

async fn paste_image_file(previous_reply: Option<u16>) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clipboard-image");
    let mut png = std::io::Cursor::new(Vec::new());
    image::RgbaImage::from_pixel(2, 1, image::Rgba([0, 45, 230, 128]))
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let png = png.into_inner();
    std::fs::write(&path, &png).unwrap();

    let fixture = include_bytes!("../../../../crates/rustrdp/examples/fixtures/server.rdp");
    let mut session = crate::rdp::input_worker::fixture_with_clipboard(fixture, true).0;
    for (kind, flags, body) in [
        (
            7u16,
            0u16,
            &[1, 0, 0, 0, 1, 0, 12, 0, 2, 0, 0, 0, 6, 0, 0, 0][..],
        ),
        (1, 0, &[][..]),
        (3, 1, &[][..]),
    ] {
        let mut pdu = kind.to_le_bytes().to_vec();
        pdu.extend(flags.to_le_bytes());
        pdu.extend((body.len() as u32).to_le_bytes());
        pdu.extend(body);
        session
            .process(&channel_fragment(1004, pdu.len() as u32, 3, &pdu))
            .unwrap();
    }
    let (socket, peer) = tokio::io::duplex(65536);
    let mut peer = Framed::new(peer);
    let (_source, mut commands) = commands::channel(16, 65536);
    let (events, _received) = mpsc::channel(16);
    let (frames, _) = watch::channel(None);
    let (_, mut presented) = watch::channel(None);
    let mut sequence = 0;
    let frontend = Frontend {
        events: &events,
        frames,
        presented: &mut presented,
        frame_sequence: &mut sequence,
        redirection: redirection(watch::channel(None).0),
    };
    let mut connection = ready(session, socket);
    connection.config.clipboard_files = true;
    let mut worker = Worker::start(connection, &mut commands, frontend)
        .await
        .unwrap();
    if previous_reply.is_some() {
        let previous = RdpCommand::Clipboard {
            revision: 1,
            action: RdpClipboardAction::SendText("previous".into()),
        };
        let queued = QueuedCommand::new(previous, None);
        let Step::Outputs(offer) = worker.command(queued, Some(1)).await.unwrap() else {
            panic!("expected a text offer");
        };
        worker.output(offer, None, Some(1), false).await.unwrap();
        let formats = timeout(Duration::from_secs(2), peer.read_pdu())
            .await
            .unwrap()
            .unwrap();
        assert!(formats.ends_with(&[13, 0, 0, 0, 0, 0])); // CF_UNICODETEXT
    }
    let command = RdpCommand::Clipboard {
        revision: 2,
        action: RdpClipboardAction::PasteFiles(vec![path].into(), RdpPasteShortcut::CtrlV),
    };
    let queued = QueuedCommand::new(command, Some(CancellationToken::new()));
    assert!(matches!(
        worker.command(queued, Some(2)).await.unwrap(),
        Step::Skip
    ));
    // Deliver the old format-list reply before handing the file job back to the worker.
    if let Some(status) = previous_reply {
        worker.clipboard_packet(3, status, &[]).await;
        assert!(
            worker.deliveries.is_empty(),
            "pasted the previous clipboard"
        );
    }
    let prepared = worker.clipboard.files.next().await;
    let Step::Outputs(offer) = worker.file_completed(prepared).await.unwrap() else {
        panic!("expected a local clipboard offer");
    };
    worker.output(offer, None, Some(2), false).await.unwrap();
    let formats = timeout(Duration::from_secs(2), peer.read_pdu())
        .await
        .unwrap()
        .unwrap();
    let format_id = |name: &str| {
        let name: Vec<u8> = name
            .encode_utf16()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect();
        let offset = formats
            .windows(name.len())
            .position(|value| value == name)?;
        Some(u32::from_le_bytes(
            formats
                .get(offset.checked_sub(4)?..offset)?
                .try_into()
                .ok()?,
        ))
    };
    assert!(format_id("FileGroupDescriptorW").is_some());
    let png_id = format_id("PNG").expect("Chrome must also be offered the image");
    assert!(
        formats.windows(6).any(|bytes| bytes == [17, 0, 0, 0, 0, 0]),
        "expected CF_DIBV5"
    );
    worker.clipboard_packet(3, 1, &[]).await;
    let paste = timeout(Duration::from_secs(2), peer.read_pdu())
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(worker.session.input(Input::Paste).unwrap().as_slice(),
        [Event::Send(packet)] if packet[..] == paste[..])
    );
    worker.clipboard_packet(4, 0, &png_id.to_le_bytes()).await;
    let data = timeout(Duration::from_secs(2), peer.read_pdu())
        .await
        .unwrap()
        .unwrap();
    assert!(data.ends_with(&png));
    worker.input_worker.finish(&mut commands).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn declined_remote_file_list_delivers_text_to_the_ui_without_a_protocol_error() {
    exercise_file_offer(FileOffer::DeclinedWithText).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn zero_item_file_list_delivers_text_to_the_ui_without_a_protocol_error() {
    exercise_file_offer(FileOffer::EmptyWithText).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stalled_file_size_query_falls_back_to_text_and_ignores_late_reply() {
    exercise_file_offer(FileOffer::SizeTimeout).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_file_stream_requests_only_the_read_ranges_in_a_seven_gib_offer() {
    exercise_file_offer(FileOffer::Ranges).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "streams and verifies every byte of a 7 GiB file"]
async fn seven_gib_clipboard_stream_matches_the_source_sha256() {
    exercise_file_offer(FileOffer::Complete).await;
}

enum FileOffer {
    DeclinedWithText,
    EmptyWithText,
    SizeTimeout,
    Ranges,
    Complete,
}

async fn exercise_file_offer(offer: FileOffer) {
    let fixture = include_bytes!("../../../../crates/rustrdp/examples/fixtures/server.rdp");
    let session = crate::rdp::input_worker::fixture_with_clipboard(fixture, true).0;
    let (socket, _peer) = tokio::io::duplex(65536);
    let (_source, mut commands) = commands::channel(16, 65536);
    let (events, mut received) = mpsc::channel(16);
    let (frames, _) = watch::channel(None);
    let (_presented, mut presented) = watch::channel(None);
    let mut sequence = 0;
    let frontend = Frontend {
        events: &events,
        frames,
        presented: &mut presented,
        frame_sequence: &mut sequence,
        redirection: redirection(watch::channel(None).0),
    };
    let mut worker = Worker::start(ready(session, socket), &mut commands, frontend)
        .await
        .unwrap();
    let mut formats = 0xc001u32.to_le_bytes().to_vec();
    formats.extend(b"FileGroupDescriptorW");
    formats.resize(36, 0);
    for (kind, flags, body) in [
        (
            7,
            0,
            &[1, 0, 0, 0, 1, 0, 12, 0, 2, 0, 0, 0, 0x24, 0, 0, 0][..],
        ),
        (1, 0, &[][..]),
        (3, 1, &[][..]),
    ] {
        worker.clipboard_packet(kind, flags, body).await;
    }
    if matches!(
        offer,
        FileOffer::DeclinedWithText | FileOffer::EmptyWithText | FileOffer::SizeTimeout
    ) {
        formats.resize(72, 0);
        formats[36] = 13; // CF_UNICODETEXT
        worker.clipboard_packet(2, 4, &formats).await;
        if matches!(offer, FileOffer::SizeTimeout) {
            let mut list = rustrdp::encode_clipboard_file_descriptors(&[rustrdp::ClipboardFile {
                name: "unknown.bin".into(),
                size: 0,
                directory: false,
            }])
            .unwrap();
            list[4] &= !0x40; // FD_FILESIZE
            worker.clipboard_packet(5, 1, &list).await;
            assert!(worker.clipboard.download_deadline.is_some());
            let Step::Outputs(outputs) = worker
                .dispatch(Incoming::DownloadTimedOut, None)
                .await
                .unwrap()
            else {
                panic!("expected fallback request");
            };
            worker.output(outputs, None, None, true).await.unwrap();
            assert!(worker.clipboard.download_deadline.is_none());
            let mut late = 1u32.to_le_bytes().to_vec();
            late.extend(1u64.to_le_bytes());
            worker.clipboard_packet(9, 1, &late).await;
            assert!(worker.clipboard.remote_files.is_none());
        } else if matches!(offer, FileOffer::EmptyWithText) {
            worker.clipboard_packet(5, 1, &0u32.to_le_bytes()).await;
        } else {
            worker.clipboard_packet(5, 2, &[]).await;
        }
        while let Ok(event) = received.try_recv() {
            assert!(
                !matches!(
                    event,
                    RdpEvent::RequestRejected(_)
                        | RdpEvent::Clipboard {
                            event: RdpClipboardEvent::Rejected(_),
                            ..
                        }
                ),
                "declined file list reported to UI as an error"
            );
        }
        worker.clipboard_packet(5, 1, b"O\0K\0\0\0").await;
        assert!(matches!(received.try_recv(), Ok(RdpEvent::Clipboard {
            event: RdpClipboardEvent::Text(text), ..
        }) if text == "OK"));
        assert!(worker.session.is_active());
        worker.input_worker.finish(&mut commands).await.unwrap();
        return;
    }
    let size = (7u64 << 30) + 3;
    let descriptors = rustrdp::encode_clipboard_file_descriptors(&[rustrdp::ClipboardFile {
        name: "large.iso".into(),
        size,
        directory: false,
    }])
    .unwrap();
    worker.clipboard_packet(2, 4, &formats).await;
    worker.clipboard_packet(5, 1, &descriptors).await;
    let reader = next_file_offer(&mut received, size);
    assert!(worker.clipboard.download_deadline.is_none());
    assert!(!worker.clipboard.downloads.is_busy());
    if matches!(offer, FileOffer::Complete) {
        worker.verify_complete_copy(reader, size).await;
        worker.input_worker.finish(&mut commands).await.unwrap();
        return;
    }
    for (n, offset) in [(2u64 << 30) - 1, (4u64 << 30) - 1, size - 3, 2u64 << 30]
        .into_iter()
        .enumerate()
    {
        let task = tokio::spawn({
            let reader = reader.clone();
            async move { reader.read(0, offset, 3).await }
        });
        let requests = worker.next_file_request().await;
        let index = n as u32 + 1;
        let [Event::Send(request)] = requests.as_slice() else {
            panic!("expected one request")
        };
        let body = &request[request.len() - 24..];
        assert_eq!(body[..4], index.to_le_bytes());
        assert_eq!(body[4..8], 0u32.to_le_bytes());
        assert_eq!(body[8..12], 2u32.to_le_bytes()); // FILECONTENTS_RANGE
        assert_eq!(body[12..20], offset.to_le_bytes());
        assert_eq!(body[20..], 3u32.to_le_bytes());
        let mut response = index.to_le_bytes().to_vec();
        let failed = n == 3;
        if !failed {
            // A range may return fewer bytes than requested.
            response.extend(b"ok");
        }
        worker
            .clipboard_packet(9, if failed { 2 } else { 1 }, &response)
            .await;
        assert_eq!(
            task.await.unwrap(),
            if failed {
                Err(RdpError::FileRangeRejected { offset })
            } else {
                Ok(b"ok".to_vec())
            }
        );
    }
    assert_eq!(reader.read(0, 0, 1).await, Err(RdpError::FileCancelled));
    // A new copy can time out while reading the same file without closing the desktop.
    worker.clipboard_packet(2, 4, &formats).await;
    worker.clipboard_packet(5, 1, &descriptors).await;
    let reader = next_file_offer(&mut received, size);
    let offset = size - 1;
    let read = tokio::spawn(async move { reader.read(0, offset, 1).await });
    worker.next_file_request().await;
    worker
        .dispatch(Incoming::DownloadTimedOut, None)
        .await
        .unwrap();
    assert_eq!(
        read.await.unwrap(),
        Err(RdpError::FileRangeTimeout { offset })
    );
    assert!(
        matches!(received.try_recv(), Ok(RdpEvent::RemoteFilesFailed {
        error: RdpError::FileRangeTimeout { offset: at }, ..
    }) if at == offset)
    );
    assert!(worker.session.is_active());
    worker.clipboard_packet(2, 4, &formats).await;
    worker.clipboard_packet(5, 1, &descriptors).await;
    let reader = next_file_offer(&mut received, size);
    worker.verify_mixed_read_sizes().await;
    worker.verify_sequential_reads(size).await;
    worker.verify_staged_ranges().await;
    assert_eq!(reader.read(0, 0, 1).await, Err(RdpError::FileCancelled));
    worker.input_worker.finish(&mut commands).await.unwrap();
}

fn next_file_offer(events: &mut mpsc::Receiver<RdpEvent>, size: u64) -> RdpRemoteFileReader {
    loop {
        if let RdpEvent::RemoteFilesAvailable { reader, files, .. } = events.try_recv().unwrap() {
            assert_eq!(files[0].size, size);
            return reader;
        }
    }
}

impl Worker<'_, tokio::io::ReadHalf<tokio::io::DuplexStream>> {
    async fn verify_mixed_read_sizes(&mut self) {
        // A bulk read, a smaller probe, then a seek back to the header.
        // None should inherit a prefetch window from the previous operation.
        let bulk = rustrdp::MAX_CLIPBOARD_FILE_CHUNK;
        for (offset, length) in [(0, bulk), (4096, 1), (0, 1)] {
            let (reply, received) = tokio::sync::oneshot::channel();
            let Step::Outputs(outputs) = self.read_remote_file(RemoteFileRead {
                index: 0,
                offset,
                length,
                reply,
            }) else {
                panic!("expected explicit read")
            };
            let [Event::Send(packet)] = outputs.as_slice() else {
                panic!("expected one range")
            };
            let body = &packet[packet.len() - 24..];
            assert_eq!(body[12..20], offset.to_le_bytes());
            assert_eq!(body[20..], length.to_le_bytes());
            let mut response = body[..4].to_vec();
            let count = length.min(4096) as usize;
            response.resize(4 + count, 7);
            self.clipboard_packet(9, 1, &response).await;
            assert_eq!(received.await.unwrap().unwrap(), vec![7; count]);
        }
    }

    async fn verify_sequential_reads(&mut self, size: u64) {
        // Small sequential IStream reads near EOF, starting above 4 GiB.
        let start = size - 256 * 4096;
        let mut fetched = 0;
        let mut requests = 0;
        for n in 0..256 {
            let (reply, received) = tokio::sync::oneshot::channel();
            let step = self.read_remote_file(RemoteFileRead {
                index: 0,
                offset: start + n * 4096,
                length: 4096,
                reply,
            });
            if let Step::Outputs(outputs) = step {
                let [Event::Send(packet)] = outputs.as_slice() else {
                    panic!("expected one request")
                };
                let body = &packet[packet.len() - 24..];
                assert_eq!(body[12..20], (start + n * 4096).to_le_bytes());
                let length = u32::from_le_bytes(body[20..].try_into().unwrap());
                requests += 1;
                fetched += u64::from(length);
                assert!(
                    fetched <= 2 * (n + 1) * 4096,
                    "read {} bytes for {} small reads",
                    fetched,
                    n + 1
                );
                assert!(length <= 256 * 1024);
                assert_eq!(length % 4096, 0);
                let mut response = body[..4].to_vec();
                for block in n..n + u64::from(length) / 4096 {
                    response.extend(std::iter::repeat_n(block as u8, 4096));
                }
                self.clipboard_packet(9, 1, &response).await;
            } else {
                assert!(matches!(step, Step::Skip));
            }
            assert_eq!(received.await.unwrap().unwrap(), vec![n as u8; 4096]);
            assert!(self.clipboard.download_deadline.is_none());
        }
        assert_eq!(fetched, size - start);
        assert!(requests < 16, "sequential reads should still be batched");
    }

    async fn verify_staged_ranges(&mut self) {
        let root = tempfile::tempdir().unwrap();
        self.clipboard.downloads = Downloads::new(Some(root.path().join("cache")));
        let offer = self.clipboard.remote_files.as_ref().unwrap();
        let id = offer.id;
        self.clipboard
            .downloads
            .begin(id, offer.files.to_vec())
            .unwrap();
        let prepared = self.clipboard.downloads.next().await;
        let Step::Outputs(ranges) = self.download_completed(prepared).await.unwrap() else {
            panic!("expected range requests")
        };
        assert_eq!(ranges.len(), 4);
        // Reply to the last request first. Each response contains the stream
        // ID only, so the worker has to recover the correct absolute offset.
        let mut responses = Vec::new();
        for (n, packet) in ranges.into_iter().enumerate() {
            let Event::Send(packet) = packet else {
                panic!("expected file range")
            };
            let body = &packet[packet.len() - 24..];
            assert_eq!(body[12..20], ((n as u64) << 18).to_le_bytes());
            let mut response = body[..4].to_vec();
            response.push(n as u8);
            responses.push(response);
        }
        for response in responses.iter().rev() {
            self.clipboard_packet(9, 1, response).await;
        }
        let first = self.clipboard.downloads.next().await.unwrap();
        assert_eq!(first.bytes_received, 1);
        let Step::Outputs(missing) = self.download_completed(Some(first)).await.unwrap() else {
            panic!("expected the short range to resume")
        };
        let [Event::Send(packet)] = missing.as_slice() else {
            panic!("expected one range")
        };
        assert_eq!(
            packet[packet.len() - 12..packet.len() - 4],
            1u64.to_le_bytes()
        );
        self.media.locked.store(true, Ordering::Release);
        let mut response = packet[packet.len() - 24..packet.len() - 20].to_vec();
        response.push(1);
        self.clipboard_packet(9, 1, &response).await;
        assert!(self.clipboard.remote_files.is_none());
        assert!(self.clipboard.downloads.next().await.is_none());
        assert!(self.session.is_active());
    }

    async fn verify_complete_copy(&mut self, reader: RdpRemoteFileReader, size: u64) {
        use sha2::{Digest, Sha256};

        const MIB: u64 = 1 << 20;
        let copied = tokio::spawn(async move {
            let mut digest = Sha256::new();
            let mut offset = 0;
            while offset < size {
                let length = (size - offset).min(MIB) as u32;
                let data = reader.read(0, offset, length).await.unwrap();
                assert!(!data.is_empty());
                offset += data.len() as u64;
                digest.update(data);
            }
            assert_eq!(offset, size);
            hex::encode(digest.finalize())
        });
        for block in 0..size.div_ceil(MIB) {
            let request = self.next_file_request().await;
            let [Event::Send(packet)] = request.as_slice() else {
                panic!("expected one file range request")
            };
            let body = &packet[packet.len() - 24..];
            let offset = u64::from_le_bytes(body[12..20].try_into().unwrap());
            let length = u32::from_le_bytes(body[20..24].try_into().unwrap()) as usize;
            assert_eq!(offset, block * MIB);
            assert_eq!(length as u64, (size - offset).min(MIB));
            // In the source image each GiB has its own fill byte, and each
            // MiB starts with its absolute little-endian u64 block number.
            let mut response = body[..4].to_vec();
            response.extend_from_slice(&block.to_le_bytes()[..length.min(8)]);
            response.resize(4 + length, (offset >> 30) as u8);
            self.clipboard_packet(9, 1, &response).await;
        }
        // Independent OpenSSL SHA-256 of the source, including its three-byte tail.
        assert_eq!(
            copied.await.unwrap(),
            "e569989b1cdb0a11d47493a9b312d94677b987135d0506dada6958711aa08003"
        );
    }

    async fn clipboard_packet(&mut self, kind: u16, flags: u16, body: &[u8]) {
        let mut pdu = Vec::with_capacity(8 + body.len());
        pdu.extend_from_slice(&kind.to_le_bytes());
        pdu.extend_from_slice(&flags.to_le_bytes());
        pdu.extend_from_slice(&(body.len() as u32).to_le_bytes());
        pdu.extend_from_slice(body);
        let chunks = pdu.chunks(1600);
        let count = chunks.len();
        for (index, payload) in chunks.enumerate() {
            let flags = u32::from(index == 0) | (u32::from(index + 1 == count) << 1);
            let packet = channel_fragment(1004, pdu.len() as u32, flags, payload);
            let Step::Outputs(outputs) = self.process_packet(packet, None).await.unwrap() else {
                panic!("expected clipboard protocol events");
            };
            self.output(outputs, None, None, true).await.unwrap();
        }
    }

    async fn next_file_request(&mut self) -> Vec<Event> {
        let mut budget = InteractionBudget::new();
        loop {
            let incoming = self.next(&mut budget).await.unwrap().unwrap();
            let reading = matches!(incoming, Incoming::ReadRemoteFile(_));
            let step = self.dispatch(incoming, None).await.unwrap();
            if reading {
                let Step::Outputs(outputs) = step else {
                    panic!("expected a file range request");
                };
                return outputs;
            }
        }
    }
}

fn gfx_pdu(kind: u16, body: &[u8]) -> Vec<u8> {
    let mut data = kind.to_le_bytes().to_vec();
    data.extend([0, 0]);
    data.extend(((body.len() + 8) as u32).to_le_bytes());
    data.extend(body);
    data
}

fn gfx_packet(pdus: impl IntoIterator<Item = Vec<u8>>) -> tokio_util::bytes::Bytes {
    let mut message = vec![0x30, 7, 0xe0, 4]; // DVC DATA, uncompressed ZGFX segment
    message.extend(pdus.into_iter().flatten());
    dynamic_packet(&message)
}

fn surface_frames(frames: &[(u8, Option<u8>)]) -> tokio_util::bytes::Bytes {
    let mut surface = Vec::new();
    for &(id, blue) in frames {
        surface.extend([4, 0, 0, 0, id, 0, 0, 0]); // BEGIN
        if let Some(blue) = blue {
            surface.extend([1, 0, 0, 0, 0, 0, 1, 0, 1, 0]); // SET_SURFACE_BITS rectangle
            surface.extend([32, 0, 0, 0, 1, 0, 1, 0, 4, 0, 0, 0, blue, 0, 0, 0]);
        }
        surface.extend([4, 0, 1, 0, id, 0, 0, 0]); // END
    }
    let mut packet = vec![0, (surface.len() + 5) as u8, 4];
    packet.extend((surface.len() as u16).to_le_bytes());
    packet.extend(surface);
    packet.into()
}

fn unframed_bitmap(blue: u8) -> tokio_util::bytes::Bytes {
    // One unmarked TS_FP_UPDATE_BITMAP with a 1x1, bottom-up 24-bit bitmap.
    let mut packet = vec![0, 31, 1, 26, 0];
    for field in [1u16, 1, 0, 0, 0, 0, 1, 1, 24, 0, 4] {
        packet.extend(field.to_le_bytes());
    }
    packet.extend([blue, 0, 0, 0]);
    packet.into()
}

fn surface_session(acknowledge: bool) -> rustrdp::Session {
    let (recording, _) = surface_recording(acknowledge);
    crate::rdp::input_worker::session_from_fixture(&recording).0
}

fn surface_recording(acknowledge: bool) -> (Vec<u8>, std::ops::Range<usize>) {
    let mut recording =
        include_bytes!("../../../../crates/rustrdp/examples/fixtures/server.rdp").to_vec();
    // Add Surface Commands and optionally Frame Acknowledge to the recorded Demand Active.
    let mut caps = vec![28, 0, 12, 0, 0x52, 0, 0, 0, 0, 0, 0, 0];
    if acknowledge {
        caps.extend([30, 0, 8, 0, 3, 0, 0, 0]);
    }
    let mut offset = 0;
    while offset < recording.len() {
        let packet = &mut recording[offset..];
        let (_, size) = rustrdp::wire::frame_size(packet, 4096).unwrap().unwrap();
        if packet.get(29..33) == Some(b"RDP\0") {
            let extra = caps.len() as u16;
            packet[2..4].copy_from_slice(&(size as u16 + extra).to_be_bytes());
            let share_length = u16::from_le_bytes([packet[15], packet[16]]) + extra;
            packet[13..15].copy_from_slice(&(0x8000 | share_length).to_be_bytes());
            packet[15..17].copy_from_slice(&share_length.to_le_bytes());
            let caps_length = u16::from_le_bytes([packet[27], packet[28]]) + extra;
            packet[27..29].copy_from_slice(&caps_length.to_le_bytes());
            packet[33] += 1 + u8::from(acknowledge);
            recording.splice(offset + size - 4..offset + size - 4, caps);
            return (recording, offset..offset + size + usize::from(extra));
        }
        offset += size;
    }
    panic!("fixture has no Demand Active");
}

fn ready(
    session: rustrdp::Session,
    socket: tokio::io::DuplexStream,
) -> startup::Ready<tokio::io::DuplexStream> {
    let config = RdpConfig {
        width: 320,
        height: 200,
        timeout_secs: 2,
        audio_output: rustrdp::AudioOutput::Off,
        audio_input: false,
        ..RdpConfig::default()
    };
    startup::Ready {
        broker: Default::default(),
        peripherals: Default::default(),
        gateway_idle: None,
        config,
        bitmap_cache: None,
        session,
        framed: Framed::new(socket),
        sidebands: Sidebands::new(
            None,
            "offline.test".into(),
            String::new(),
            Duration::from_secs(2),
        ),
        startup_tunnels: Default::default(),
        last_rejection: None,
        startup_audio: Vec::new(),
        startup_events: Vec::new(),
        frame_snapshot: FrameSnapshot::with_audit(true).with_separate_pointer(true),
        completed_frame: None,
    }
}

fn redirection(
    pointer: watch::Sender<Option<rustrdp::graphics::PointerState>>,
) -> RedirectionState {
    RedirectionState {
        stop: CancellationToken::new(),
        reconnect: None,
        physical_layout: None,
        local_devices: Default::default(),
        tunnel: None,
        display_updates: watch::channel(DisplayUpdates::default()).1,
        pointer,
        directories: Default::default(),
        presentation: Arc::default(),
        audio_muted: Arc::new(AtomicBool::new(false)),
        microphone_enabled: Arc::new(AtomicBool::new(false)),
        locked: Arc::new(AtomicBool::new(false)),
        capture_transmission: Arc::new(Mutex::new(CancellationToken::new())),
    }
}

fn gfx_session(width: u16, height: u16) -> rustrdp::Session {
    let mut session = crate::rdp::input_worker::test_session();
    open_gfx(&mut session, width, height);
    session
}

fn open_gfx(session: &mut rustrdp::Session, width: u16, height: u16) {
    session.process(&dynamic_packet(&[0x50, 0, 1, 0])).unwrap();
    let mut create = vec![0x10, 7];
    create.extend(b"Microsoft::Windows::RDS::Graphics\0");
    session.process(&dynamic_packet(&create)).unwrap();
    let mut reset = vec![0u8; 332];
    reset[0..4].copy_from_slice(&u32::from(width).to_le_bytes());
    reset[4..8].copy_from_slice(&u32::from(height).to_le_bytes());
    let mut surface = vec![1, 0];
    surface.extend(width.to_le_bytes());
    surface.extend(height.to_le_bytes());
    surface.push(0x20);
    session
        .process(&gfx_packet([
            gfx_pdu(19, &[4, 0, 8, 0, 4, 0, 0, 0, 2, 0, 0, 0]), // v8, small cache
            gfx_pdu(14, &reset),
            gfx_pdu(9, &surface),
            gfx_pdu(15, &[1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]),
        ]))
        .unwrap();
}

#[test]
fn distant_gfx_updates_only_compare_touched_tiles_at_end_and_between_frames() {
    let (width, height) = (
        crate::rdp::RDP_TILE_SIZE * 2 + 1,
        crate::rdp::RDP_TILE_SIZE + 1,
    );
    let mut session = gfx_session(width, height);
    let mut snapshot = FrameSnapshot::with_audit(true);
    let initial = snapshot
        .capture(&mut session, None, false)
        .unwrap()
        .unwrap();
    assert_eq!(initial.tiles.len(), 6);
    let fill = |blue: u8| {
        let mut body = vec![1, 0, blue, 0, 0, 0, 2, 0];
        for coord in [0, 0, 1, 1, width - 1, height - 1, width, height] {
            body.extend(coord.to_le_bytes());
        }
        gfx_pdu(4, &body)
    };
    let mut framed = None;
    session
        .process_with_frames(
            &gfx_packet([
                gfx_pdu(11, &[0, 0, 0, 0, 1, 0, 0, 0]),
                fill(42),
                gfx_pdu(12, &[1, 0, 0, 0]),
                fill(99),
            ]),
            |frame| {
                assert_eq!(
                    frame.damage,
                    Some(rustrdp::graphics::Damage {
                        x: 0,
                        y: 0,
                        width,
                        height
                    })
                );
                framed = snapshot.capture_completed(frame).unwrap();
            },
        )
        .unwrap();
    let framed = snapshot.frame(framed.unwrap().acknowledgement);
    let finished = snapshot
        .capture(&mut session, None, false)
        .unwrap()
        .unwrap();
    for (before, after, blue) in [(&initial, &framed, 42), (&framed, &finished, 99)] {
        assert_eq!(after.tiles[0].pixels[..4], [blue, 0, 0, 255]);
        assert_eq!(after.tiles[5].pixels[..4], [blue, 0, 0, 255]);
        for index in 1..5 {
            assert!(Arc::ptr_eq(&before.tiles[index], &after.tiles[index]));
        }
    }
    let audit = snapshot.take_audit().unwrap();
    assert_eq!(audit.captures, 2);
    assert_eq!(audit.mismatched_tiles, 0);
    // Four of the six tiles in each capture lie outside the change regions.
    assert_eq!(audit.checked_tiles, 8);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mixed_startup_frames_acknowledge_copied_gfx_after_activation_in_either_order() {
    let (recording, range) = surface_recording(false);
    let demand = tokio_util::bytes::Bytes::copy_from_slice(&recording[range.clone()]);
    // The recording interleaves early fast-path graphics with the four
    // server finalization PDUs: Synchronize, Cooperate, Granted Control, Font Map.
    let mut remaining = &recording[range.end..];
    let mut finalization = Vec::new();
    while finalization.len() < 4 {
        let (kind, size) = rustrdp::wire::frame_size(remaining, 4096).unwrap().unwrap();
        let (packet, rest) = remaining.split_at(size);
        if kind == rustrdp::wire::FrameKind::X224 {
            finalization.push(tokio_util::bytes::Bytes::copy_from_slice(packet));
        }
        remaining = rest;
    }
    // Deactivate All on the recording's global I/O channel (1003), share ID 1.
    let deactivate = tokio_util::bytes::Bytes::from_static(&[
        3, 0, 0, 26, 2, 0xf0, 0x80, 0x68, 0, 1, 3, 0xeb, 0x70, 12, 12, 0, 22, 0, 0xea, 3, 1, 0, 0,
        0, 0, 0,
    ]);
    let gfx_frame = |id| {
        gfx_packet([
            gfx_pdu(11, &[0, 0, 0, 0, id, 0, 0, 0]),
            gfx_pdu(12, &[id, 0, 0, 0]),
        ])
    };
    let surface = tokio_util::bytes::Bytes::from_static(&[
        0, 21, 4, 16, 0, 4, 0, 0, 0, 9, 0, 0, 0, 4, 0, 1, 0, 9, 0, 0, 0,
    ]);
    let expected_ack = |id, count| gfx_pdu(13, &[0, 0, 0, 0, id, 0, 0, 0, count, 0, 0, 0]);

    for gfx_first in [true, false] {
        let (socket, mut peer) = tokio::io::duplex(65536);
        let mut session = surface_session(false);
        open_gfx(&mut session, 2, 2);
        let mut ready = ready(session, socket);
        let pair = |id| {
            if gfx_first {
                [gfx_frame(id), surface.clone()]
            } else {
                [surface.clone(), gfx_frame(id)]
            }
        };
        ready.session.process(&deactivate).unwrap();
        ready.session.process(&demand).unwrap();
        for packet in pair(1) {
            ready
                .session
                .process_with_frames(&packet, |frame| {
                    if let Some(frame) = ready.frame_snapshot.capture_completed(frame).unwrap() {
                        ready.completed_frame = Some(frame);
                    }
                })
                .unwrap();
        }
        for packet in &finalization {
            ready.session.process(packet).unwrap();
        }
        // While TCP activation finishes, the handshake can queue the next
        // graphics frame's START on an already authenticated sideband.
        let mut next_frame = vec![0x30, 7, 0xe0, 4];
        next_frame.extend(gfx_pdu(11, &[0, 0, 0, 0, 2, 0, 0, 0]));
        let tunnel = rustrdp::multitransport::TransportProtocol::Reliable;
        let pending =
            tokio_util::bytes::Bytes::from(rustrdp::multitransport::data_pdu(&next_frame).unwrap());
        ready.startup_tunnels.push_back((tunnel, pending.clone()));
        let (_source, mut commands) = commands::channel(16, 65536);
        let (events, mut received) = mpsc::channel(16);
        let (frames, displayed) = watch::channel(None);
        let (_presented_sender, mut presented) = watch::channel(None);
        let (pointer, _) = watch::channel(None);
        let mut sequence = 0;
        let frontend = Frontend {
            events: &events,
            frames,
            presented: &mut presented,
            frame_sequence: &mut sequence,
            redirection: redirection(pointer),
        };
        let locks = rustrdp::KeyboardLocks {
            caps_lock: true,
            ..Default::default()
        };
        ready.startup_events.push(Event::KeyboardIndicators(locks));
        let ime = rustrdp::KeyboardIme {
            open: true,
            conversion_mode: 9,
        };
        ready.startup_events.push(Event::KeyboardIme(ime));
        let mut worker = Worker::start(ready, &mut commands, frontend).await.unwrap();
        assert!(matches!(received.try_recv(), Ok(RdpEvent::Connected)));
        assert!(matches!(
            received.try_recv(),
            Ok(RdpEvent::RefreshReady(true))
        ));
        let mut budget = InteractionBudget::new();
        let Some(Incoming::Outputs(outgoing)) = worker.next(&mut budget).await.unwrap() else {
            panic!(
                "the already copied startup frame must be acknowledged before decoding the tunnel backlog"
            );
        };
        assert!(
            matches!(&outgoing[..], [Event::Send(packet), Event::KeyboardIndicators(_), Event::KeyboardIme(_)] if packet.ends_with(&expected_ack(1, 1))),
            "missing startup GFX ACK (GFX first: {gfx_first})"
        );
        worker.output(outgoing, None, None, false).await.unwrap();
        assert!(
            matches!(received.try_recv(), Ok(RdpEvent::KeyboardIndicators(state)) if state == locks)
        );
        assert!(matches!(received.try_recv(), Ok(RdpEvent::KeyboardIme(state)) if state == ime));
        let mut peer = Framed::new(&mut peer);
        assert!(
            timeout(Duration::from_secs(2), peer.read_pdu())
                .await
                .unwrap()
                .unwrap()
                .ends_with(&expected_ack(1, 1))
        );
        assert!(matches!(
            worker.next(&mut budget).await.unwrap(),
            Some(Incoming::Pdu { packet, tunnel: Some(protocol) })
                if packet == pending && protocol == tunnel
        ));
        // Hold the previous desktop's display deadline well past reactivation.
        // A complete frame for the new desktop must still reach the frontend.
        let now = Instant::now();
        worker.graphics.clock = FrameClock::new(Duration::from_secs(600), now);
        worker.graphics.clock.graphics_dirty(now);
        worker.publish_frame().await.unwrap();
        let previous = displayed.borrow().clone().unwrap();

        // Abort one activation with an unacknowledged GFX frame. Only the next
        // activation's receipt may reach the wire, even when IDs are reused.
        // The I/O channel may carry Deactivate All and the next Demand Active
        // in the same SendDataIndication. Its final session state is Activating.
        let mut combined = demand[..15].to_vec();
        combined.extend_from_slice(&deactivate[14..]);
        combined.extend_from_slice(&demand[15..]);
        let length = combined.len() as u16;
        combined[2..4].copy_from_slice(&length.to_be_bytes());
        combined[13..15].copy_from_slice(&(0x8000 | (length - 15)).to_be_bytes());
        let combined = tokio_util::bytes::Bytes::from(combined);
        let mut incoming = vec![
            deactivate.clone(),
            demand.clone(),
            gfx_frame(7),
            combined.clone(),
        ];
        incoming.extend(pair(7));
        incoming.extend_from_slice(&finalization);
        let mut acks = Vec::new();
        for packet in incoming {
            let deactivated = packet == deactivate || packet == combined;
            let expects_activation_responses = packet == demand || packet == combined;
            let Step::Outputs(outputs) = worker.process_packet(packet, None).await.unwrap() else {
                panic!("expected server output");
            };
            let mut notifications = Vec::new();
            for event in outputs {
                match event {
                    Event::Send(packet) if !expects_activation_responses => {
                        assert!(worker.session.is_active());
                        acks.push(packet);
                    }
                    Event::Send(_) => {}
                    event => notifications.push(event),
                }
            }
            worker
                .output(notifications, None, None, true)
                .await
                .unwrap();
            worker.activation().await.unwrap();
            if deactivated {
                assert!(worker.graphics.completed.is_none());
            }
            if !worker.session.is_active() {
                assert!(!worker.graphics.clock.is_due(Instant::now()));
                assert_eq!(
                    displayed.borrow().as_ref().unwrap().sequence,
                    previous.sequence
                );
            }
        }
        assert!(matches!(
            received.try_recv(),
            Ok(RdpEvent::KeyboardSyncRequired)
        ));
        worker.activation().await.unwrap();
        assert!(received.try_recv().is_err());
        // A pending image from the preceding activation was discarded. The
        // identical pixels received during reactivation must still be deliverable.
        assert!(
            worker.graphics.completed.is_some(),
            "missing reactivated desktop"
        );
        assert!(
            worker.graphics.clock.is_due(Instant::now()),
            "the first reactivated frame is waiting on the previous desktop"
        );
        let incoming = worker
            .next(&mut InteractionBudget::new())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(incoming, Incoming::Publish));
        worker.dispatch(incoming, None).await.unwrap();
        let current = displayed.borrow().clone().unwrap();
        assert_eq!(current.sequence, previous.sequence + 1);
        assert_eq!(current.tiles[0].pixels, previous.tiles[0].pixels);
        assert!(
            matches!(&acks[..], [packet] if packet.ends_with(&expected_ack(7, 3))),
            "wrong reactivation GFX ACKs: {acks:?}"
        );
        worker
            .output(
                acks.into_iter().map(Event::Send).collect(),
                None,
                None,
                false,
            )
            .await
            .unwrap();
        assert!(
            timeout(Duration::from_secs(2), peer.read_pdu())
                .await
                .unwrap()
                .unwrap()
                .ends_with(&expected_ack(7, 3))
        );
        worker.input_worker.finish(&mut commands).await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn activation_handoff_can_publish_the_completed_desktop_while_the_next_frame_is_open() {
    let (socket, _peer) = tokio::io::duplex(65536);
    let mut ready = ready(gfx_session(2, 2), socket);
    let start = |id| gfx_pdu(11, &[0, 0, 0, 0, id, 0, 0, 0]);
    let fill = |blue| gfx_pdu(4, &[1, 0, blue, 0, 0, 0, 1, 0, 0, 0, 0, 0, 2, 0, 2, 0]);
    ready
        .session
        .process_with_frames(
            &gfx_packet([
                start(1),
                fill(42),
                gfx_pdu(12, &[1, 0, 0, 0]),
                start(2),
                fill(99),
            ]),
            |completed| {
                ready.completed_frame = ready.frame_snapshot.capture_completed(completed).unwrap();
            },
        )
        .unwrap();
    assert!(ready.session.graphics_frame_in_progress());
    let (_source, mut commands) = commands::channel(16, 65536);
    let (events, _received) = mpsc::channel(16);
    let (frames, displayed) = watch::channel(None);
    let (_presented_sender, mut presented) = watch::channel(None);
    let (pointer, _) = watch::channel(None);
    let mut sequence = 0;
    let frontend = Frontend {
        events: &events,
        frames,
        presented: &mut presented,
        frame_sequence: &mut sequence,
        redirection: redirection(pointer),
    };
    let mut worker = Worker::start(ready, &mut commands, frontend).await.unwrap();
    worker.publish_frame().await.unwrap();
    let first = displayed
        .borrow()
        .clone()
        .expect("completed activation frame");
    assert_eq!(&first.tiles[0].pixels[..4], &[42, 0, 0, 255]);
    assert_eq!(first.acknowledgement.as_ref().unwrap().frame_id(), 1);
    worker.input_worker.finish(&mut commands).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn surface_end_exposes_due_pixels_before_the_next_frame_and_ack_waits_for_paint() {
    for acknowledge in [true, false] {
        let (socket, _peer) = tokio::io::duplex(65536);
        let (_source, mut commands) = commands::channel(16, 65536);
        let (events, _received) = mpsc::channel(16);
        let (frames, displayed) = watch::channel(None);
        let (_presented_sender, mut presented) = watch::channel(None);
        let (pointer, _) = watch::channel(None);
        let mut sequence = 0;
        let frontend = Frontend {
            events: &events,
            frames,
            presented: &mut presented,
            frame_sequence: &mut sequence,
            redirection: redirection(pointer),
        };
        let mut session = surface_session(acknowledge);
        open_gfx(&mut session, 2, 2);
        let mut worker = Worker::start(ready(session, socket), &mut commands, frontend)
            .await
            .unwrap();
        worker.graphics.clock = FrameClock::new(Duration::from_secs(600), Instant::now());
        worker.publish_frame().await.unwrap();
        // An empty, unacknowledged frame before the drag consumes no display slot.
        let frames = [(0, None), (1, Some(42)), (2, Some(99))];
        let packet = surface_frames(&frames[usize::from(acknowledge)..]);
        let Step::Outputs(events) = worker.process_packet(packet, None).await.unwrap() else {
            panic!("expected surface output");
        };
        assert!(!events.iter().any(|event| matches!(event, Event::Send(_))));
        let first = displayed.borrow().clone().unwrap();
        assert_eq!(&first.tiles[0].pixels[..4], &[42, 0, 0, 255]);
        assert_eq!(first.acknowledgement.is_some(), acknowledge);
        if let Some(receipt) = first.acknowledgement.clone() {
            assert!(receipt.requires_presentation());
            let Step::Outputs(events) = worker
                .dispatch(Incoming::Presented(Some(receipt)), None)
                .await
                .unwrap()
            else {
                panic!("expected presentation acknowledgement");
            };
            assert!(
                matches!(&events[..], [Event::Send(bytes)] if bytes.ends_with(&[0x38,0,0,0,1,0,0,0]))
            );
        }
        worker.publish_frame().await.unwrap();
        let second = displayed.borrow().clone().unwrap();
        assert_eq!(&second.tiles[0].pixels[..4], &[99, 0, 0, 255]);
        // A new GFX frame can be displayed immediately while the second Surface
        // receipt still awaits painting. Only the GFX output is acknowledged here.
        worker.graphics.clock = FrameClock::new(Duration::from_secs(600), Instant::now());
        let Step::Outputs(events) = worker
            .process_packet(
                gfx_packet([
                    gfx_pdu(11, &[0, 0, 0, 0, 3, 0, 0, 0]),
                    gfx_pdu(4, &[1, 0, 55, 0, 0, 0, 1, 0, 0, 0, 0, 0, 2, 0, 2, 0]),
                    gfx_pdu(12, &[3, 0, 0, 0]),
                ]),
                None,
            )
            .await
            .unwrap()
        else {
            panic!("expected graphics output");
        };
        let sent: Vec<_> = events
            .iter()
            .filter_map(|e| match e {
                Event::Send(packet) => Some(packet),
                _ => None,
            })
            .collect();
        let gfx_ack = gfx_pdu(13, &[0, 0, 0, 0, 3, 0, 0, 0, 1, 0, 0, 0]);
        assert!(matches!(&sent[..], [packet] if packet.ends_with(&gfx_ack)));
        let mixed = displayed.borrow().clone().unwrap();
        assert_eq!(&mixed.tiles[0].pixels[..4], &[55, 0, 0, 255]);
        let receipt = mixed.acknowledgement.clone().unwrap();
        assert_eq!(receipt.requires_presentation(), acknowledge);
        let Step::Outputs(events) = worker
            .dispatch(Incoming::Presented(Some(receipt)), None)
            .await
            .unwrap()
        else {
            panic!("expected presentation feedback");
        };
        if acknowledge {
            assert!(
                matches!(&events[..], [Event::Send(bytes)] if bytes.ends_with(&[0x38,0,0,0,2,0,0,0]))
            );
        } else {
            assert!(events.is_empty());
        }
        // A classic Surface that repeats the displayed pixel still needs
        // presentation feedback when the server negotiated Frame Acknowledgement.
        worker.graphics.clock = FrameClock::new(Duration::from_secs(600), Instant::now());
        let Step::Outputs(events) = worker
            .process_packet(surface_frames(&[(4, Some(55))]), None)
            .await
            .unwrap()
        else {
            panic!("expected repeated surface output");
        };
        assert!(!events.iter().any(|event| matches!(event, Event::Send(_))));
        let repeated = displayed.borrow().clone().unwrap();
        if acknowledge {
            assert_eq!(repeated.sequence, mixed.sequence + 1);
            assert!(Arc::ptr_eq(&repeated.tiles[0], &mixed.tiles[0]));
            let Step::Outputs(events) = worker
                .dispatch(Incoming::Presented(repeated.acknowledgement.clone()), None)
                .await
                .unwrap()
            else {
                panic!("expected surface presentation feedback");
            };
            assert!(
                matches!(&events[..], [Event::Send(bytes)] if bytes.ends_with(&[0x38,0,0,0,4,0,0,0]))
            );
            // Even when the next GFX frame restores the displayed desktop, its
            // presentation receipt must still carry the earlier Surface END.
            worker
                .process_packet(surface_frames(&[(5, Some(99))]), None)
                .await
                .unwrap();
            let Step::Outputs(events) = worker
                .process_packet(
                    gfx_packet([
                        gfx_pdu(11, &[0, 0, 0, 0, 6, 0, 0, 0]),
                        gfx_pdu(4, &[1, 0, 55, 0, 0, 0, 1, 0, 0, 0, 0, 0, 2, 0, 2, 0]),
                        gfx_pdu(12, &[6, 0, 0, 0]),
                    ]),
                    None,
                )
                .await
                .unwrap()
            else {
                panic!("expected graphics output");
            };
            let ack = gfx_pdu(13, &[0, 0, 0, 0, 6, 0, 0, 0, 2, 0, 0, 0]);
            assert!(
                events
                    .iter()
                    .any(|event| matches!(event, Event::Send(bytes) if bytes.ends_with(&ack)))
            );
            assert!(worker.graphics.clock.deadline().is_some());
            worker.publish_frame().await.unwrap();
            let restored = displayed.borrow().clone().unwrap();
            assert_eq!(restored.sequence, repeated.sequence + 1);
            assert!(Arc::ptr_eq(&restored.tiles[0], &repeated.tiles[0]));
            let receipt = restored.acknowledgement.clone().unwrap();
            assert!(receipt.requires_presentation());
            assert_eq!(receipt.frame_id(), 6);
            let Step::Outputs(events) = worker
                .dispatch(Incoming::Presented(Some(receipt)), None)
                .await
                .unwrap()
            else {
                panic!("expected surface presentation feedback");
            };
            assert!(
                matches!(&events[..], [Event::Send(bytes)] if bytes.ends_with(&[0x38,0,0,0,5,0,0,0]))
            );
        } else {
            assert!(Arc::ptr_eq(&repeated, &mixed));
        }
        worker.input_worker.finish(&mut commands).await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn graphics_ack_is_independent_of_a_reader_of_the_current_pointer() {
    let (socket, peer) = tokio::io::duplex(4096);
    let (_source, mut commands) = commands::channel(16, 65536);
    let (events, _received) = mpsc::channel(16);
    let (frames, displayed) = watch::channel(None);
    let (_presented_sender, mut presented) = watch::channel(None);
    let (pointer, mut cursor) = watch::channel(None);
    let mut sequence = 0;
    let frontend = Frontend {
        events: &events,
        frames,
        presented: &mut presented,
        frame_sequence: &mut sequence,
        redirection: redirection(pointer),
    };
    let mut worker = Worker::start(ready(gfx_session(2, 2), socket), &mut commands, frontend)
        .await
        .unwrap();
    let reader = cursor.clone();
    let (holding, held) = oneshot::channel();
    let on_wire = tokio::task::spawn_blocking(move || {
        let guard = reader.borrow();
        holding.send(()).unwrap();
        let ack = tokio::runtime::Handle::current().block_on(async {
            let mut wire = Framed::new(peer);
            timeout(Duration::from_secs(2), wire.read_pdu()).await
        });
        drop(guard);
        ack
    });
    held.await.unwrap();
    let packet = gfx_packet([
        gfx_pdu(11, &[0, 0, 0, 0, 1, 0, 0, 0]),
        gfx_pdu(4, &[1, 0, 42, 0, 0, 0, 1, 0, 0, 0, 0, 0, 2, 0, 2, 0]),
        gfx_pdu(12, &[1, 0, 0, 0]),
    ]);
    let Step::Outputs(outputs) = worker.process_packet(packet, None).await.unwrap() else {
        panic!("expected graphics output");
    };
    worker.output(outputs, None, None, true).await.unwrap();
    let ack = on_wire
        .await
        .unwrap()
        .expect("GFX ACK waited for cursor reader")
        .unwrap();
    assert!(ack.ends_with(&gfx_pdu(13, &[0, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0])));
    assert_eq!(displayed.borrow().as_ref().unwrap().tiles[0].pixels[0], 42);

    // Even a repeated server position is a new request to position the local pointer.
    for _ in 0..2 {
        cursor.borrow_and_update();
        worker
            .process_packet(
                tokio_util::bytes::Bytes::from_static(&[0, 9, 8, 4, 0, 1, 0, 1, 0]),
                None,
            )
            .await
            .unwrap();
        assert!(cursor.has_changed().unwrap());
        assert_eq!(cursor.borrow().as_ref().unwrap().position, (1, 1));
    }
    for code in [6, 5] {
        cursor.borrow_and_update();
        worker
            .process_packet(vec![0, 5, code, 0, 0].into(), None)
            .await
            .unwrap();
    }
    assert!(cursor.has_changed().unwrap());
    assert!(matches!(
        cursor.borrow().as_ref().unwrap().image,
        rustrdp::graphics::Pointer::Hidden
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unclaimed_desktop_slot_shows_the_last_complete_frame_without_another_publication() {
    let packet = |id, blue| {
        gfx_packet([
            gfx_pdu(11, &[0, 0, 0, 0, id, 0, 0, 0]),
            gfx_pdu(4, &[1, 0, blue, 0, 0, 0, 1, 0, 0, 0, 0, 0, 2, 0, 2, 0]),
            gfx_pdu(12, &[id, 0, 0, 0]),
        ])
    };
    let (socket, _peer) = tokio::io::duplex(4096);
    let (_source, mut commands) = commands::channel(16, 65536);
    let (events, _received) = mpsc::channel(16);
    let (frames, mut displayed) = watch::channel(None);
    let mut notifications = displayed.clone();
    let (_, mut presented) = watch::channel(None);
    let mut sequence = 0;
    let (renderer, _controls) = crate::rdp::tests::sender();
    renderer.set_desktop_renderer_visible(true);
    let frontend = Frontend {
        events: &events,
        frames,
        presented: &mut presented,
        frame_sequence: &mut sequence,
        redirection: RedirectionState {
            reconnect: None,
            physical_layout: None,
            local_devices: Default::default(),
            presentation: renderer.control.presentation.clone(),
            ..redirection(watch::channel(None).0)
        },
    };
    let mut worker = Worker::start(ready(gfx_session(2, 2), socket), &mut commands, frontend)
        .await
        .unwrap();
    let interval = Duration::from_secs(600);
    worker.graphics.clock = FrameClock::new(interval, Instant::now());
    worker.process_packet(packet(1, 42), None).await.unwrap();
    notifications.changed().await.unwrap();
    let slot = notifications.borrow().as_ref().unwrap().sequence;
    assert!(!RdpFrame::defer_if(&displayed, &renderer, |_| false));
    worker.process_packet(packet(2, 99), None).await.unwrap();
    // The second output has already awaited changed(). Its first draw must
    // claim the same snapshot the main output will paint, even if a newer RDP
    // packet arrives before the main output enters its own paint callback.
    let auxiliary = RdpFrame::current_for_presentation(&mut notifications, &renderer).unwrap();
    worker.process_packet(packet(3, 77), None).await.unwrap();
    let current = RdpFrame::take_latest(&mut displayed, Some(&renderer)).unwrap();
    assert!(Arc::ptr_eq(&current, &auxiliary));
    assert_eq!(
        current.tiles[0].pixels[0], 99,
        "new pixels must reach the pending draw"
    );
    assert_eq!(current.sequence, slot);
    assert_eq!(current.acknowledgement.as_ref().unwrap().frame_id(), 2);
    assert_eq!(worker.performance.acknowledged_frames, 3);
    assert!(!notifications.has_changed().unwrap(), "one redraw per slot");
    assert!(RdpFrame::take_latest(&mut displayed, Some(&renderer)).is_none());
    assert_eq!(displayed.borrow().as_ref().unwrap().tiles[0].pixels[0], 99);
    assert!(worker.graphics.completed.is_some());
    assert_eq!(worker.performance.replaced_frames, 1);
    assert_eq!(worker.performance.frames, 1);
    worker.publish_frame().await.unwrap();
    notifications.changed().await.unwrap();
    let outstanding = notifications.borrow().as_ref().unwrap().sequence;
    // The next publication is eligible while the draw for frame 3 is outstanding.
    worker.graphics.clock = FrameClock::new(interval, Instant::now());
    worker.process_packet(packet(4, 11), None).await.unwrap();
    assert!(
        !notifications.has_changed().unwrap(),
        "frame 4 can use the outstanding draw even after the deadline"
    );
    let current = RdpFrame::take_latest(&mut displayed, Some(&renderer)).unwrap();
    assert_eq!(current.sequence, outstanding);
    assert_eq!(current.tiles[0].pixels[0], 11);
    assert_eq!(current.acknowledgement.as_ref().unwrap().frame_id(), 4);

    // Once the renderer claims that draw, the elapsed slot belongs to frame 5.
    worker.process_packet(packet(5, 23), None).await.unwrap();
    assert!(notifications.has_changed().unwrap());
    let next = notifications.borrow_and_update().clone().unwrap();
    assert_eq!(next.sequence, outstanding + 1);
    assert_eq!(next.tiles[0].pixels[0], 23);
    assert_eq!(next.acknowledgement.as_ref().unwrap().frame_id(), 5);
    assert_eq!(worker.performance.acknowledged_frames, 5);
    let race_slot = notifications.borrow().as_ref().unwrap().sequence;
    let start = Arc::new(std::sync::Barrier::new(2));
    let draw = tokio::task::spawn_blocking({
        let start = start.clone();
        let renderer = renderer.clone();
        move || {
            start.wait();
            RdpFrame::take_latest(&mut displayed, Some(&renderer)).unwrap()
        }
    });
    start.wait();
    worker.process_packet(packet(6, 51), None).await.unwrap();
    let sampled = draw.await.unwrap();
    let retained = notifications.borrow().clone().unwrap();
    assert!(Arc::ptr_eq(&sampled, &retained));
    assert_eq!(retained.sequence, race_slot);
    assert!(!notifications.has_changed().unwrap());
    assert_eq!(
        sampled.tiles[0].pixels[0],
        if worker.graphics.completed.is_some() {
            23
        } else {
            51
        }
    );

    // No draw is pending after a publication only changed offscreen tiles.
    // A local pan can still sample it, and a later change must wake the view.
    let mut viewport = notifications.clone();
    worker.graphics.clock = FrameClock::new(interval, Instant::now());
    worker.process_packet(packet(7, 31), None).await.unwrap();
    notifications.borrow_and_update();
    assert!(RdpFrame::defer_if(&viewport, &renderer, |frame| frame
        .tiles[0]
        .pixels[0]
        == 31));
    assert!(viewport.has_changed().unwrap());
    worker.graphics.clock = FrameClock::new(interval, Instant::now());
    worker.process_packet(packet(8, 41), None).await.unwrap();
    assert!(notifications.has_changed().unwrap());
    let newest = RdpFrame::take_latest(&mut viewport, Some(&renderer)).unwrap();
    assert_eq!(newest.tiles[0].pixels[0], 41);
    assert!(!RdpFrame::defer_if(&viewport, &renderer, |_| true));
    worker.input_worker.finish(&mut commands).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hidden_desktops_remote_apps_and_legacy_receipts_keep_the_published_frame() {
    for (visible, remote_app, legacy) in [
        (false, false, false),
        (true, true, false),
        (true, false, true),
    ] {
        let (socket, _peer) = tokio::io::duplex(4096);
        let (_source, mut commands) = commands::channel(16, 65536);
        let (events, _received) = mpsc::channel(16);
        let (frames, displayed) = watch::channel(None);
        let (renderer, _controls) = crate::rdp::tests::sender();
        renderer.set_desktop_renderer_visible(true);
        let mut presented = renderer.presented.subscribe();
        let mut sequence = 0;
        let frontend = Frontend {
            events: &events,
            frames,
            presented: &mut presented,
            frame_sequence: &mut sequence,
            redirection: RedirectionState {
                reconnect: None,
                physical_layout: None,
                local_devices: Default::default(),
                presentation: renderer.control.presentation.clone(),
                ..redirection(watch::channel(None).0)
            },
        };
        let mut ready = ready(surface_session(legacy), socket);
        ready.config.max_fps = Some(30);
        ready.config.remote_app = remote_app.then(Default::default);
        let mut worker = Worker::start(ready, &mut commands, frontend).await.unwrap();
        worker
            .process_packet(surface_frames(&[(1, Some(42))]), None)
            .await
            .unwrap();
        if remote_app {
            worker.publish_frame().await.unwrap();
        }
        let baseline = displayed.borrow().clone().unwrap();
        if legacy {
            assert!(!RdpFrame::defer_if(&displayed, &renderer, |_| true));
        }
        renderer.set_desktop_renderer_visible(visible);
        // Move the last 30 Hz slot into the future so a descheduled runner
        // cannot accidentally reach the next deadline between these packets.
        let slot = Instant::now() + Duration::from_secs(600);
        worker.graphics.clock.graphics_dirty(slot);
        worker.graphics.clock.published(slot);
        worker
            .process_packet(surface_frames(&[(2, Some(99))]), None)
            .await
            .unwrap();
        assert!(Arc::ptr_eq(&baseline, displayed.borrow().as_ref().unwrap()));
        assert!(worker.graphics.completed.is_some());
        assert_eq!(
            worker.graphics.clock.deadline(),
            Some(slot + Duration::from_secs(1) / 30)
        );
        assert_eq!(worker.performance.replaced_frames, 0);
        if let Some(receipt) = baseline.acknowledgement.clone() {
            assert!(receipt.requires_presentation());
            assert!(worker.presented.borrow().is_none());
            worker
                .output(vec![Event::Deactivated], None, None, true)
                .await
                .unwrap();
            renderer.frame_presented(receipt);
            assert!(
                !worker.presented.has_changed().unwrap(),
                "a retired desktop cannot release an ACK"
            );
        }
        worker.input_worker.finish(&mut commands).await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restored_surface_frame_only_uses_a_display_slot_when_presentation_is_required() {
    for acknowledge in [false, true] {
        let (socket, _peer) = tokio::io::duplex(4096);
        let (_source, mut commands) = commands::channel(16, 65536);
        let (events, _received) = mpsc::channel(16);
        let (frames, displayed) = watch::channel(None);
        let (_, mut presented) = watch::channel(None);
        let mut sequence = 0;
        let frontend = Frontend {
            events: &events,
            frames,
            presented: &mut presented,
            frame_sequence: &mut sequence,
            redirection: redirection(watch::channel(None).0),
        };
        let mut worker = Worker::start(
            ready(surface_session(acknowledge), socket),
            &mut commands,
            frontend,
        )
        .await
        .unwrap();
        let interval = Duration::from_secs(600);
        worker.graphics.clock = FrameClock::new(interval, Instant::now());
        worker
            .process_packet(surface_frames(&[(1, Some(42)), (2, Some(99))]), None)
            .await
            .unwrap();
        let first = displayed.borrow().clone().unwrap();
        assert_eq!(first.tiles[0].pixels[0], 42);
        // The next slot is due just as the server restores the displayed
        // pixel, followed by a new color in the same Fast-Path packet.
        worker.graphics.clock = FrameClock::new(interval, Instant::now());
        let Step::Outputs(outputs) = worker
            .process_packet(surface_frames(&[(3, Some(42)), (4, Some(77))]), None)
            .await
            .unwrap()
        else {
            panic!("expected graphics output")
        };
        worker.output(outputs, None, None, true).await.unwrap();
        let current = displayed.borrow().clone().unwrap();
        assert_eq!(
            current.tiles[0].pixels[0],
            if acknowledge { 42 } else { 77 }
        );
        assert_eq!(current.sequence, first.sequence + 1);
        assert_eq!(
            current
                .acknowledgement
                .as_ref()
                .map(|token| token.frame_id()),
            acknowledge.then_some(3)
        );
        assert_eq!(worker.graphics.completed.is_some(), acknowledge);
        if let Some(receipt) = current.acknowledgement.clone() {
            let Step::Outputs(acks) = worker
                .dispatch(Incoming::Presented(Some(receipt)), None)
                .await
                .unwrap()
            else {
                panic!("expected presentation acknowledgements")
            };
            assert_eq!(acks.len(), 3);
            for (id, ack) in (1..=3).zip(&acks) {
                assert!(
                    matches!(ack, Event::Send(bytes) if bytes.ends_with(&[0x38,0,0,0,id,0,0,0]))
                );
            }
        } else {
            worker
                .process_packet(surface_frames(&[(5, Some(99))]), None)
                .await
                .unwrap();
            let Step::Outputs(outputs) = worker
                .process_packet(unframed_bitmap(77), None)
                .await
                .unwrap()
            else {
                panic!("expected bitmap output")
            };
            worker.output(outputs, None, None, true).await.unwrap();
            worker.publish_frame().await.unwrap();
            assert!(Arc::ptr_eq(&current, displayed.borrow().as_ref().unwrap()));
        }
        // While the next frame is open, only an earlier completed frame can be displayed.
        worker
            .process_packet(vec![0, 13, 4, 8, 0, 4, 0, 0, 0, 6, 0, 0, 0].into(), None)
            .await
            .unwrap();
        assert!(worker.session.graphics_frame_in_progress());
        worker.publish_frame().await.unwrap();
        let open = displayed.borrow().clone().unwrap();
        assert_eq!(open.tiles[0].pixels[0], 77);
        assert_eq!(open.sequence, current.sequence + u64::from(acknowledge));
        worker.input_worker.finish(&mut commands).await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn identical_unframed_bitmaps_do_not_publish_or_delay_the_next_changed_frame() {
    let (socket, _peer) = tokio::io::duplex(4096);
    let (_source, mut commands) = commands::channel(16, 65536);
    let (events, _received) = mpsc::channel(16);
    let (frames, displayed) = watch::channel(None);
    let (_presented_sender, mut presented) = watch::channel(None);
    let (pointer, _) = watch::channel(None);
    let mut sequence = 0;
    let frontend = Frontend {
        events: &events,
        frames,
        presented: &mut presented,
        frame_sequence: &mut sequence,
        redirection: redirection(pointer),
    };
    let mut worker = Worker::start(
        ready(crate::rdp::input_worker::test_session(), socket),
        &mut commands,
        frontend,
    )
    .await
    .unwrap();
    worker.graphics.clock = FrameClock::new(Duration::from_secs(600), Instant::now());
    worker.publish_frame().await.unwrap();
    let mut previous_deadline = None;
    for (index, (blue, expected_sequence)) in [(42, 2), (42, 2), (99, 3)].into_iter().enumerate() {
        let Step::Outputs(outputs) = worker
            .process_packet(unframed_bitmap(blue), None)
            .await
            .unwrap()
        else {
            panic!("expected bitmap output");
        };
        worker.output(outputs, None, None, true).await.unwrap();
        let deadline = worker.graphics.clock.deadline().unwrap();
        if index == 2 {
            assert_eq!(
                Some(deadline),
                previous_deadline,
                "repeated bitmap spent a display slot"
            );
        }
        previous_deadline = Some(deadline);
        worker.publish_frame().await.unwrap();
        assert!(worker.graphics.clock.deadline().is_none());
        let frame = displayed.borrow();
        let frame = frame.as_ref().unwrap();
        assert_eq!(frame.tiles[0].pixels[..4], [blue, 0, 0, 255]);
        assert_eq!(frame.sequence, expected_sequence);
    }
    worker.input_worker.finish(&mut commands).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn empty_graphics_frames_acknowledge_without_republishing_or_replacing_visible_output() {
    let session = gfx_session(2, 2);
    let (socket, _peer) = tokio::io::duplex(65536);
    let (_source, mut commands) = commands::channel(16, 65536);
    let (events, _received) = mpsc::channel(16);
    let (frames, displayed) = watch::channel(None);
    let (_presented_sender, mut presented) = watch::channel(None);
    let (pointer, mut cursor) = watch::channel(None);
    let mut sequence = 0;
    let frontend = Frontend {
        events: &events,
        frames,
        presented: &mut presented,
        frame_sequence: &mut sequence,
        redirection: redirection(pointer),
    };
    let mut worker = Worker::start(ready(session, socket), &mut commands, frontend)
        .await
        .unwrap();
    // Keep successive frames inside one publication interval, independently
    // of how long the test runner is descheduled between packets.
    let interval = Duration::from_secs(600);
    worker.graphics.clock = FrameClock::new(interval, Instant::now());
    worker.publish_frame().await.unwrap();
    let initial = displayed.borrow().clone().unwrap();
    let hidden = initial.hide_local_pointer;
    cursor.borrow_and_update();
    let code = if hidden { 6 } else { 5 };
    let Step::Outputs(outputs) = worker
        .process_packet(vec![0, 5, code, 0, 0].into(), None)
        .await
        .unwrap()
    else {
        panic!("expected pointer output");
    };
    worker.output(outputs, None, None, true).await.unwrap();
    assert!(cursor.has_changed().unwrap());
    assert_eq!(
        matches!(
            cursor.borrow().as_ref().unwrap().image,
            rustrdp::graphics::Pointer::Default
        ),
        hidden
    );
    let start = |id: u8| gfx_pdu(11, &[0, 0, 0, 0, id, 0, 0, 0]);
    let end = |id: u8| gfx_pdu(12, &[id, 0, 0, 0]);
    let fill = |blue: u8| gfx_pdu(4, &[1, 0, blue, 0, 0, 0, 1, 0, 0, 0, 0, 0, 2, 0, 2, 0]);
    // Queue depth counts the decoded GFX PDUs following this frame's END.
    for (id, queued, pdus) in [
        (1, 0, vec![start(1), end(1)]),
        (2, 16, vec![start(2), fill(42), end(2), start(3)]),
        (3, 40, vec![end(3), start(4), fill(99)]),
    ] {
        let Step::Outputs(outputs) = worker.process_packet(gfx_packet(pdus), None).await.unwrap()
        else {
            panic!("expected graphics output");
        };
        let ack = gfx_pdu(13, &[queued, 0, 0, 0, id, 0, 0, 0, id, 0, 0, 0]);
        assert!(
            outputs
                .iter()
                .any(|out| matches!(out, Event::Send(packet) if packet.ends_with(&ack)))
        );
        if id == 1 {
            // The independent pointer was delivered. Empty END must leave the
            // next presentation slot available for frame 2's changed pixels.
            assert_eq!(
                displayed.borrow().as_ref().unwrap().sequence,
                initial.sequence
            );
        } else if id == 2 {
            // The decoder reached END and started another frame in this same
            // message. The completed pixels are already available to the UI.
            let visible = displayed.borrow().clone().unwrap();
            assert_eq!(visible.tiles[0].pixels[..4], [42, 0, 0, 255]);
            assert_eq!(visible.hide_local_pointer, !hidden);
            assert_eq!(visible.acknowledgement.as_ref().unwrap().frame_id(), 2);
        }
        worker.output(outputs, None, None, true).await.unwrap();
        assert!(worker.graphics.clock.deadline().is_none());
        worker.activation().await.unwrap();
        assert!(worker.graphics.clock.deadline().is_none());
        assert_eq!(
            worker.graphics.snapshot.take_audit().unwrap().captures,
            u64::from(id == 2)
        );
    }
    // Frame 4 is incomplete. Frame 2 remains visible through empty frame 3.
    let frame = displayed.borrow().clone().unwrap();
    assert_eq!(frame.tiles[0].pixels[..4], [42, 0, 0, 255]);
    // Publishing frame 4 after END can use the snapshot already taken by the decoder.
    worker
        .process_packet(gfx_packet([end(4)]), None)
        .await
        .unwrap();
    assert_eq!(
        displayed.borrow().as_ref().unwrap().sequence,
        frame.sequence
    );
    let previously_hidden = worker.session.graphics().hide_local_pointer();
    let pointer_order = if previously_hidden { 6 } else { 5 };
    worker
        .process_packet(vec![0, 5, pointer_order, 0, 0].into(), None)
        .await
        .unwrap();
    worker.graphics.snapshot.take_audit();
    worker.publish_frame().await.unwrap();
    let frame = displayed.borrow().clone().unwrap();
    assert_eq!(frame.tiles[0].pixels[..4], [99, 0, 0, 255]);
    assert_eq!(frame.hide_local_pointer, !previously_hidden);
    assert_eq!(worker.graphics.snapshot.take_audit().unwrap().captures, 0);

    // A drawing order after END still belongs in the next published desktop.
    worker
        .process_packet(gfx_packet([start(5), fill(37), end(5), fill(88)]), None)
        .await
        .unwrap();
    worker.publish_frame().await.unwrap();
    let frame = displayed.borrow().clone().unwrap();
    assert_eq!(frame.tiles[0].pixels[..4], [88, 0, 0, 255]);

    // Both ENDs share one transport message. After idle, the first frame
    // is immediately visible, the second waits for its presentation slot.
    worker.graphics.clock = FrameClock::new(interval, Instant::now());
    worker
        .process_packet(
            gfx_packet([start(6), fill(61), end(6), start(7), fill(71), end(7)]),
            None,
        )
        .await
        .unwrap();
    let frame = displayed.borrow().clone().unwrap();
    assert_eq!(frame.tiles[0].pixels[..4], [61, 0, 0, 255]);
    assert_eq!(frame.acknowledgement.as_ref().unwrap().frame_id(), 6);
    assert!(!worker.graphics.clock.is_due(Instant::now()));
    worker.publish_frame().await.unwrap();
    let next = displayed.borrow().clone().unwrap();
    assert_eq!(next.sequence, frame.sequence + 1);
    assert_eq!(next.tiles[0].pixels[..4], [71, 0, 0, 255]);
    assert_eq!(next.acknowledgement.as_ref().unwrap().frame_id(), 7);
    // A repeated fill leaves the displayed pixels current. END still needs its
    // own GFX acknowledgement.
    let Step::Outputs(outputs) = worker
        .process_packet(gfx_packet([start(8), fill(71), end(8)]), None)
        .await
        .unwrap()
    else {
        panic!("expected graphics output");
    };
    let ack = gfx_pdu(13, &[0, 0, 0, 0, 8, 0, 0, 0, 8, 0, 0, 0]);
    assert!(
        outputs
            .iter()
            .any(|event| matches!(event, Event::Send(bytes) if bytes.ends_with(&ack)))
    );
    worker.output(outputs, None, None, true).await.unwrap();
    assert!(
        worker.graphics.clock.deadline().is_none(),
        "identical pixels scheduled a repaint"
    );
    assert!(Arc::ptr_eq(displayed.borrow().as_ref().unwrap(), &next));

    // Frame 8 was acknowledged without replacing frame 7 on screen. An
    // unframed drawing order with the same pixels must leave the next slot free.
    worker.graphics.clock = FrameClock::new(interval, Instant::now());
    let Step::Outputs(outputs) = worker
        .process_packet(gfx_packet([fill(71)]), None)
        .await
        .unwrap()
    else {
        panic!("expected unframed graphics output");
    };
    worker.output(outputs, None, None, true).await.unwrap();
    worker.publish_frame().await.unwrap();
    assert!(Arc::ptr_eq(displayed.borrow().as_ref().unwrap(), &next));
    worker
        .process_packet(gfx_packet([start(9), fill(91), end(9)]), None)
        .await
        .unwrap();
    let changed = displayed.borrow().clone().unwrap();
    assert_eq!(changed.sequence, next.sequence + 1);
    assert_eq!(changed.tiles[0].pixels[..4], [91, 0, 0, 255]);
    worker.input_worker.finish(&mut commands).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn coalesced_gfx_frames_that_restore_the_displayed_desktop_keep_the_next_slot_free() {
    let (socket, _peer) = tokio::io::duplex(65536);
    let (_sender, mut commands) = commands::channel(16, 65536);
    let (events, _received) = mpsc::channel(16);
    let (frames, displayed) = watch::channel(None);
    let (_, mut presented) = watch::channel(None);
    let mut sequence = 0;
    let frontend = Frontend {
        events: &events,
        frames,
        presented: &mut presented,
        frame_sequence: &mut sequence,
        redirection: redirection(watch::channel(None).0),
    };
    let width = crate::rdp::RDP_TILE_SIZE + 1;
    let mut worker = Worker::start(
        ready(gfx_session(width, 1), socket),
        &mut commands,
        frontend,
    )
    .await
    .unwrap();
    worker.graphics.clock = FrameClock::new(Duration::from_secs(600), Instant::now());
    let start = |id| gfx_pdu(11, &[0, 0, 0, 0, id, 0, 0, 0]);
    let end = |id| gfx_pdu(12, &[id, 0, 0, 0]);
    let fill = |x: u8, blue| gfx_pdu(4, &[1, 0, blue, 0, 0, 0, 1, 0, x, 0, 0, 0, x + 1, 0, 1, 0]);
    let Step::Outputs(mut outputs) = worker
        .process_packet(
            gfx_packet([start(1), fill(0, 42), end(1), start(2), fill(0, 99), end(2)]),
            None,
        )
        .await
        .unwrap()
    else {
        panic!("expected graphics output");
    };
    let next_slot = worker.graphics.clock.deadline().unwrap();
    let Step::Outputs(restored) = worker
        .process_packet(gfx_packet([start(3), fill(0, 42), end(3)]), None)
        .await
        .unwrap()
    else {
        panic!("expected graphics output");
    };
    outputs.extend(restored);
    // The first END precedes a 16-byte START, 24-byte fill and 12-byte END.
    for (id, queued) in [(1, 52), (2, 0), (3, 0)] {
        let ack = gfx_pdu(13, &[queued, 0, 0, 0, id, 0, 0, 0, id, 0, 0, 0]);
        assert!(
            outputs
                .iter()
                .any(|out| matches!(out, Event::Send(bytes) if bytes.ends_with(&ack)))
        );
    }
    let first = displayed.borrow().clone().unwrap();
    assert_eq!(first.acknowledgement.as_ref().unwrap().frame_id(), 1);
    assert_eq!(first.tiles[0].pixels[..8], [42, 0, 0, 255, 0, 0, 0, 255]);
    worker.output(outputs, None, None, true).await.unwrap();
    assert!(Arc::ptr_eq(displayed.borrow().as_ref().unwrap(), &first));
    assert!(worker.graphics.completed.is_none());
    assert!(worker.graphics.clock.deadline().is_none());

    // Only the published frame and the working snapshot need the unchanged tile.
    let retained = Arc::strong_count(&first.tiles[1]);
    // The last order restores one pixel but a different pixel was also changed.
    worker
        .process_packet(
            gfx_packet([
                start(4),
                fill(0, 99),
                fill(1, 77),
                end(4),
                start(5),
                fill(0, 42),
                end(5),
            ]),
            None,
        )
        .await
        .unwrap();
    assert_eq!(worker.graphics.clock.deadline(), Some(next_slot));
    assert_eq!(Arc::strong_count(&first.tiles[1]), retained);
    worker.publish_frame().await.unwrap();
    let changed = displayed.borrow().clone().unwrap();
    assert_eq!(changed.acknowledgement.as_ref().unwrap().frame_id(), 5);
    assert_eq!(changed.sequence, first.sequence + 1);
    assert!(!Arc::ptr_eq(&changed.tiles[0], &first.tiles[0]));
    assert_eq!(changed.tiles[0].pixels[..8], [42, 0, 0, 255, 77, 0, 0, 255]);

    // An unframed order can also restore a completed but unpublished GFX frame.
    let Step::Outputs(outputs) = worker
        .process_packet(
            gfx_packet([start(6), fill(1, 123), end(6), fill(1, 77)]),
            None,
        )
        .await
        .unwrap()
    else {
        panic!("expected graphics output");
    };
    worker.output(outputs, None, None, true).await.unwrap();
    worker.publish_frame().await.unwrap();
    assert!(Arc::ptr_eq(displayed.borrow().as_ref().unwrap(), &changed));
    assert!(worker.graphics.clock.deadline().is_none());

    // A slot can become due during decoding. The restoring END must leave it
    // available for a different image later in the same transport message.
    worker
        .process_packet(gfx_packet([start(7), fill(0, 99), end(7)]), None)
        .await
        .unwrap();
    assert!(worker.graphics.completed.is_some());
    let earlier = Instant::now() - Duration::from_secs(2);
    worker.graphics.clock = FrameClock::new(Duration::from_secs(1), earlier);
    worker.graphics.clock.graphics_dirty(earlier);
    worker.graphics.clock.published(earlier);
    worker.graphics.clock.graphics_dirty(Instant::now());
    assert!(worker.graphics.clock.is_due(Instant::now()));
    worker
        .process_packet(
            gfx_packet([
                start(8),
                fill(0, 42),
                end(8),
                start(9),
                fill(0, 111),
                end(9),
            ]),
            None,
        )
        .await
        .unwrap();
    let latest = displayed.borrow().clone().unwrap();
    assert_eq!(latest.sequence, changed.sequence + 1);
    assert_eq!(latest.acknowledgement.as_ref().unwrap().frame_id(), 9);
    assert_eq!(latest.tiles[0].pixels[..4], [111, 0, 0, 255]);
    assert!(worker.graphics.completed.is_none());
    worker.input_worker.finish(&mut commands).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hidden_desktop_finishes_in_flight_graphics_and_resumes_the_current_output() {
    async fn receive(
        worker: &mut Worker<'_, tokio::io::ReadHalf<tokio::io::DuplexStream>>,
        peer: &mut Framed<tokio::io::DuplexStream>,
    ) -> tokio_util::bytes::Bytes {
        timeout(Duration::from_secs(3), async {
            tokio::select! {
                result = worker.run() => panic!("session ended before display control reached the peer: {:?}", result.err()),
                packet = peer.read_pdu() => packet.unwrap(),
            }
        }).await.unwrap()
    }

    let mut session = gfx_session(13, 7);
    session
        .process(&gfx_packet([gfx_pdu(11, &[0, 0, 0, 0, 1, 0, 0, 0])]))
        .unwrap();
    let (socket, peer) = tokio::io::duplex(65536);
    let mut peer = Framed::new(peer);
    let (_sender, mut commands) = commands::channel(16, 65536);
    let (events, _received) = mpsc::channel(16);
    let (frames, _displayed) = watch::channel(None);
    let (_presented_sender, mut presented) = watch::channel(None);
    let (pointer, _) = watch::channel(None);
    let (renderer, _input) = crate::rdp::tests::sender();
    let display_updates = renderer.display_updates.subscribe();
    renderer.set_display_updates(false);
    let mut sequence = 0;
    let frontend = Frontend {
        events: &events,
        frames,
        presented: &mut presented,
        frame_sequence: &mut sequence,
        redirection: RedirectionState {
            reconnect: None,
            physical_layout: None,
            local_devices: Default::default(),
            display_updates,
            ..redirection(pointer)
        },
    };
    let mut worker = Worker::start(ready(session, socket), &mut commands, frontend)
        .await
        .unwrap();
    peer.write(&gfx_packet([gfx_pdu(12, &[1, 0, 0, 0])]))
        .await
        .unwrap();
    let ack = gfx_pdu(13, &[0, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0]);
    assert!(receive(&mut worker, &mut peer).await.ends_with(&ack));
    assert!(
        receive(&mut worker, &mut peer)
            .await
            .ends_with(&[35, 0, 0, 0, 0, 0, 0, 0])
    );

    // START can already be in flight when the peer receives SUPPRESS. Its END
    // may legitimately wait for the next ALLOW, however long the tab is hidden.
    let begin = gfx_packet([gfx_pdu(11, &[0, 0, 0, 0, 2, 0, 0, 0])]);
    let Step::Outputs(outputs) = worker.process_packet(begin, None).await.unwrap() else {
        panic!("expected the frame begin");
    };
    worker.output(outputs, None, None, true).await.unwrap();
    assert!(worker.session.graphics_frame_in_progress());
    worker.duration = Duration::from_millis(20);
    renderer.set_display_updates(true);
    assert!(
        receive(&mut worker, &mut peer)
            .await
            .ends_with(&[35, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 12, 0, 6, 0])
    );
    // Display updates have resumed. A slow server can keep this frame open
    // beyond the connection timeout before the final drawing commands arrive.
    assert!(
        timeout(worker.duration * 3, worker.run()).await.is_err(),
        "the live connection was closed while waiting for END_FRAME"
    );
    peer.write(&gfx_packet([gfx_pdu(12, &[2, 0, 0, 0])]))
        .await
        .unwrap();
    let ack = gfx_pdu(13, &[0, 0, 0, 0, 2, 0, 0, 0, 2, 0, 0, 0]);
    assert!(receive(&mut worker, &mut peer).await.ends_with(&ack));
    worker.input_worker.finish(&mut commands).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_monitor_switch_uses_server_limits_and_the_open_display_control_channel() {
    let mut session = crate::rdp::input_worker::test_session();
    session.process(&dynamic_packet(&[0x50, 0, 1, 0])).unwrap();
    let mut create = vec![0x10, 8];
    create.extend(b"Microsoft::Windows::RDS::DisplayControl\0");
    session.process(&dynamic_packet(&create)).unwrap();
    let (socket, _peer) = tokio::io::duplex(65536);
    let (_source, mut commands) = commands::channel(16, 65536);
    let (events, mut received) = mpsc::channel(16);
    let (frames, _) = watch::channel(None);
    let (_, mut presented) = watch::channel(None);
    let mut sequence = 0;
    let frontend = Frontend {
        events: &events,
        frames,
        presented: &mut presented,
        frame_sequence: &mut sequence,
        redirection: redirection(watch::channel(None).0),
    };
    let mut worker = Worker::start(ready(session, socket), &mut commands, frontend)
        .await
        .unwrap();
    assert!(matches!(received.try_recv(), Ok(RdpEvent::Connected)));
    assert!(matches!(
        received.try_recv(),
        Ok(RdpEvent::RefreshReady(true))
    ));
    assert!(!worker.session.display_control_ready());
    let mut caps = vec![0x30, 8];
    for field in [5_u32, 20, 2, 1920, 1080] {
        caps.extend(field.to_le_bytes());
    }
    worker.session.process(&dynamic_packet(&caps)).unwrap();
    worker.activation().await.unwrap();
    assert!(matches!(
        received.try_recv(),
        Ok(RdpEvent::DisplayControlReady(true))
    ));
    let too_many = monitors::virtual_layout(3, 800, 600, 100);
    let command = QueuedCommand::new(RdpCommand::SetMonitorLayout(too_many), None);
    assert!(matches!(
        worker.command(command, None).await.unwrap(),
        Step::Skip
    ));
    assert!(matches!(
        received.try_recv(),
        Ok(RdpEvent::MonitorLayoutRejected)
    ));
    let monitors = vec![
        rustrdp::Monitor::primary(1920, 1080),
        rustrdp::Monitor {
            left: -1280,
            primary: false,
            scale: 125,
            ..rustrdp::Monitor::primary(1280, 720)
        },
    ];
    let command = QueuedCommand::new(RdpCommand::SetMonitorLayout(monitors.clone()), None);
    let Step::Outputs(output) = worker.command(command, None).await.unwrap() else {
        panic!("expected DISPLAYCONTROL_MONITOR_LAYOUT_PDU");
    };
    assert!(matches!(
        received.try_recv(),
        Ok(RdpEvent::MonitorLayoutSubmitted)
    ));
    let mut expected = vec![0x30, 8];
    for field in [
        2_i32, 96, 40, 2, 1, 0, 0, 1920, 1080, 0, 0, 0, 100, 100, 0, -1280, 0, 1280, 720, 0, 0, 0,
        125, 100,
    ] {
        expected.extend(field.to_le_bytes());
    }
    assert!(matches!(output.as_slice(), [Event::Send(packet)] if packet.ends_with(&expected)));
    worker.session.process(&dynamic_packet(&[0x40, 8])).unwrap();
    worker.activation().await.unwrap();
    assert!(matches!(
        received.try_recv(),
        Ok(RdpEvent::DisplayControlReady(false))
    ));
    let command = QueuedCommand::new(RdpCommand::SetMonitorLayout(monitors), None);
    assert!(matches!(
        worker.command(command, None).await.unwrap(),
        Step::Skip
    ));
    assert!(matches!(
        received.try_recv(),
        Ok(RdpEvent::MonitorLayoutRejected)
    ));
    assert!(worker.session.is_active());
    worker.input_worker.finish(&mut commands).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pending_display_layout_sends_the_new_scale_with_the_monitor_dimensions() {
    let mut session = crate::rdp::input_worker::test_session();
    session.process(&dynamic_packet(&[0x50, 0, 1, 0])).unwrap();
    let mut create = vec![0x10, 8];
    create.extend(b"Microsoft::Windows::RDS::DisplayControl\0");
    session.process(&dynamic_packet(&create)).unwrap();
    // Force a partial write until the peer actually consumes the PDU.
    let (socket, peer) = tokio::io::duplex(16);
    let mut peer = Framed::new(peer);
    let (_source, mut commands) = commands::channel(16, 65536);
    let (events, mut received) = mpsc::channel(16);
    let (frames, _displayed) = watch::channel(None);
    let (_presented_sender, mut presented) = watch::channel(None);
    let (pointer, _) = watch::channel(None);
    let mut sequence = 0;
    let frontend = Frontend {
        events: &events,
        frames,
        presented: &mut presented,
        frame_sequence: &mut sequence,
        redirection: redirection(pointer),
    };
    let mut worker = Worker::start(ready(session, socket), &mut commands, frontend)
        .await
        .unwrap();
    let layout = RdpDesktopLayout {
        size: (1920, 1080),
        desktop_scale: 150,
    };
    while received.try_recv().is_ok() {}
    let command = QueuedCommand::new(RdpCommand::SetDesktopLayout(layout), None);
    assert!(
        matches!(worker.command(command, None).await.unwrap(), Step::Outputs(packets) if packets.is_empty())
    );
    let mut limited = vec![0x30, 8];
    for field in [5_u32, 20, 1, 1280, 720] {
        limited.extend(field.to_le_bytes());
    }
    assert!(received.is_empty());
    let rejected = worker.session.process(&dynamic_packet(&limited)).unwrap();
    worker.output(rejected, None, None, true).await.unwrap();
    assert!(matches!(
        received.try_recv(),
        Ok(RdpEvent::ViewportLimited(target)) if target == layout
    ));
    assert!(
        worker
            .session
            .process(&dynamic_packet(&limited))
            .unwrap()
            .is_empty()
    );
    worker.session.process(&dynamic_packet(&[0x40, 8])).unwrap();
    create[1] = 9;
    worker.session.process(&dynamic_packet(&create)).unwrap();
    let mut caps = vec![0x30, 9];
    for field in [5_u32, 20, 1, 3840, 2160] {
        caps.extend(field.to_le_bytes());
    }
    let events = worker.session.process(&dynamic_packet(&caps)).unwrap();
    // MS-RDPEDISP 2.2.2.2, including the complete primary monitor definition.
    let mut expected = vec![0x30, 9];
    for field in [2_u32, 56, 40, 1, 1, 0, 0, 1920, 1080, 0, 0, 0, 150, 100] {
        expected.extend(field.to_le_bytes());
    }
    worker.output(events, None, None, true).await.unwrap();
    assert!(received.is_empty());
    assert!(worker.deliveries.try_join_next().is_none());
    let packet = timeout(Duration::from_secs(2), peer.read_pdu())
        .await
        .unwrap()
        .unwrap();
    assert!(packet.ends_with(&expected));
    let delivered = timeout(Duration::from_secs(2), worker.deliveries.join_next())
        .await
        .unwrap();
    worker.delivered(delivered).await.unwrap();
    assert!(matches!(
        received.try_recv(),
        Ok(RdpEvent::ViewportSent(target)) if target == layout
    ));
    assert!(
        worker
            .session
            .process(&dynamic_packet(&caps))
            .unwrap()
            .is_empty()
    );

    // Switching to Fit and back can request the same layout while the first
    // write is still pending. Its receipt must not resolve the new request.
    let request = || QueuedCommand::new(RdpCommand::SetDesktopLayout(layout), None);
    let Step::Outputs(first) = worker.command(request(), None).await.unwrap() else {
        panic!("expected the first viewport update");
    };
    worker.output(first, None, None, false).await.unwrap();
    let cancel = QueuedCommand::new(RdpCommand::CancelDesktopLayout, None);
    worker.command(cancel, None).await.unwrap();
    let Step::Outputs(second) = worker.command(request(), None).await.unwrap() else {
        panic!("expected the second viewport update");
    };
    worker.output(second, None, None, false).await.unwrap();
    for latest in [false, true] {
        let packet = timeout(Duration::from_secs(2), peer.read_pdu())
            .await
            .unwrap()
            .unwrap();
        assert!(packet.ends_with(&expected));
        let delivered = timeout(Duration::from_secs(2), worker.deliveries.join_next())
            .await
            .unwrap();
        worker.delivered(delivered).await.unwrap();
        if latest {
            assert!(
                matches!(received.try_recv(), Ok(RdpEvent::ViewportSent(target)) if target == layout)
            );
        } else {
            assert!(
                received.is_empty(),
                "a cancelled viewport receipt was published"
            );
        }
    }
    worker.input_worker.finish(&mut commands).await.unwrap();
}

#[tokio::test]
async fn local_stop_on_an_idle_desktop_sends_user_disconnect_before_eof() {
    let (socket, mut peer) = tokio::io::duplex(8);
    let (_source, mut commands) = commands::channel(16, 65536);
    let (events, _received) = mpsc::channel(16);
    let (_presenter, mut presented) = watch::channel(None);
    let mut sequence = 0;
    let frontend = Frontend {
        events: &events,
        frames: watch::channel(None).0,
        presented: &mut presented,
        frame_sequence: &mut sequence,
        redirection: redirection(watch::channel(None).0),
    };
    let stop = frontend.redirection.stop.clone();
    let worker = Worker::start(
        ready(crate::rdp::input_worker::test_session(), socket),
        &mut commands,
        frontend,
    )
    .await
    .unwrap();
    stop.cancel();
    let close = async {
        assert!(
            worker
                .run_until_stopped(&stop, &mut commands)
                .await
                .unwrap()
                .is_none()
        );
    };
    let server = async {
        let mut data = Vec::new();
        peer.read_to_end(&mut data).await.unwrap();
        assert_eq!(data, [3, 0, 0, 9, 2, 0xf0, 0x80, 0x21, 0x80]);
        // The peer can still have a final disconnect and TLS close to send.
        peer.write_all(&data).await.unwrap();
        peer.shutdown().await.unwrap();
    };
    tokio::join!(close, server);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn runtime_preserves_early_pixels_input_and_fragmented_server_disconnect() {
    for remote_disconnect in [true, false] {
        let (session, tail) = crate::rdp::input_worker::test_session_with_tail();
        let (socket, mut peer) = tokio::io::duplex(65536);
        let ready = ready(session, socket);
        let (sender, mut commands) = commands::channel(16, 65536);
        let (events, mut received) = mpsc::channel(16);
        let (frames, mut displayed) = watch::channel(None);
        let (presented_sender, mut presented) = watch::channel(None);
        let (pointer, cursor) = watch::channel(None);
        let mut sequence = 40;
        let frontend = Frontend {
            events: &events,
            frames,
            presented: &mut presented,
            frame_sequence: &mut sequence,
            redirection: redirection(pointer),
        };
        let mut worker = Worker::start(ready, &mut commands, frontend).await.unwrap();
        assert!(matches!(received.try_recv(), Ok(RdpEvent::Connected)));
        assert!(matches!(
            received.try_recv(),
            Ok(RdpEvent::RefreshReady(true))
        ));
        assert!(cursor.borrow().is_some());
        let (finished, completion) = oneshot::channel();
        let run = async {
            let result = worker.run().await;
            let _ = finished.send(());
            worker.input_worker.finish(&mut commands).await.unwrap();
            assert!(
                matches!(result, Ok(None)),
                "runtime did not close cleanly (remote={remote_disconnect}): {:?}",
                result.as_ref().err()
            );
        };
        let user_and_server = async {
            displayed.changed().await.unwrap();
            {
                let frame = displayed.borrow();
                let frame = frame.as_ref().unwrap();
                assert_eq!((frame.width, frame.height, frame.sequence), (320, 200, 41));
                let tile = frame
                    .tiles
                    .iter()
                    .find(|tile| tile.x == 0 && tile.y == 0)
                    .unwrap();
                let offset = (4 * usize::from(tile.width) + 3) * 4;
                assert_eq!(
                    &tile.pixels[offset..offset + 8],
                    &[0x11, 0x22, 0x33, 255, 0x44, 0x55, 0x66, 255]
                );
            }
            // Verify bytes observed by the peer, not just admission to an input queue.
            let mut expected_session = crate::rdp::input_worker::test_session();
            let mut expected = Vec::new();
            for pressed in [true, false] {
                for event in expected_session
                    .input(Input::Key {
                        scancode: 0x1e,
                        pressed,
                    })
                    .unwrap()
                {
                    if let Event::Send(packet) = event {
                        expected.extend(packet);
                    }
                }
                sender
                    .try_send(
                        QueuedCommand::new(
                            RdpCommand::Key {
                                scancode: 0x1e,
                                pressed,
                            },
                            None,
                        ),
                        None,
                    )
                    .unwrap();
            }
            let mut delivered = vec![0; expected.len()];
            peer.read_exact(&mut delivered).await.unwrap();
            assert_eq!(delivered, expected);
            if remote_disconnect {
                // Feed the rest of the recording one byte at a time, including its
                // disconnect PDU; keep the transport open until the loop recognizes it.
                for byte in tail {
                    peer.write_all(&[*byte]).await.unwrap();
                }
                let _keep_transport_open = peer;
                completion.await.unwrap();
            } else {
                drop(presented_sender);
                let _keep_transport_open = peer;
                completion.await.unwrap();
            }
        };
        timeout(Duration::from_secs(3), async {
            tokio::join!(run, user_and_server);
        })
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn desktop_refresh_changes_retime_frames_without_suppressing_output() {
    use futures_util::FutureExt;

    let (socket, _peer) = tokio::io::duplex(4096);
    let (renderer, mut commands) = crate::rdp::tests::sender();
    let (events, _received) = mpsc::channel(8);
    let (frames, _displayed) = watch::channel(None);
    let (_presented, mut presented) = watch::channel(None);
    let mut sequence = 0;
    let frontend = Frontend {
        events: &events,
        frames,
        presented: &mut presented,
        frame_sequence: &mut sequence,
        redirection: RedirectionState {
            display_updates: renderer.display_updates.subscribe(),
            ..redirection(watch::channel(None).0)
        },
    };
    let ready = ready(crate::rdp::input_worker::test_session(), socket);
    let mut worker = Worker::start(ready, &mut commands, frontend).await.unwrap();
    worker.session.set_display_updates(true).unwrap();
    let slot = Instant::now() + Duration::from_secs(60);
    worker.graphics.clock.graphics_dirty(slot);
    worker.graphics.clock.published(slot);
    worker.graphics.clock.graphics_dirty(slot);
    let mut budget = InteractionBudget::new();
    for hz in [144, 30, 60] {
        let interval = Duration::from_secs(1) / hz;
        renderer.set_display_interval(interval);
        assert!(worker.next(&mut budget).now_or_never().is_none());
        assert_eq!(worker.graphics.clock.deadline(), Some(slot + interval));
        renderer.set_display_interval(interval);
        assert!(!worker.graphics.display_updates.has_changed().unwrap());
    }
}

#[tokio::test(start_paused = true)]
async fn silent_desktop_reports_input_and_delayed_writes_in_their_own_intervals() {
    // Leave the write incomplete until after the input has been reported.
    let (socket, peer) = tokio::io::duplex(1);
    let mut ready = ready(crate::rdp::input_worker::test_session(), socket);
    ready.config.timeout_secs = 30;
    let (sender, mut commands) = commands::channel(8, 4096);
    let (events, mut received) = mpsc::channel(8);
    let (_presenter, mut presented) = watch::channel(None);
    let mut sequence = 0;
    let frontend = Frontend {
        events: &events,
        frames: watch::channel(None).0,
        presented: &mut presented,
        frame_sequence: &mut sequence,
        redirection: redirection(watch::channel(None).0),
    };
    let mut worker = Worker::start(ready, &mut commands, frontend).await.unwrap();
    while received.try_recv().is_ok() {}
    let interval = Duration::from_secs(5);
    tokio::time::advance(interval).await;
    worker.report_performance().await.unwrap();
    assert!(received.try_recv().is_err(), "idle desktop sent an update");

    sender
        .try_send(
            QueuedCommand::new(RdpCommand::Pointer { x: 10, y: 20 }, None),
            None,
        )
        .unwrap();
    worker.input_worker.activity.changed().await.unwrap();
    // A busy frontend must not consume the samples or shorten the interval.
    let busy = events.try_reserve_many(events.max_capacity()).unwrap();
    tokio::time::advance(interval).await;
    worker.report_performance().await.unwrap();
    drop(busy);
    tokio::time::advance(interval).await;
    worker.report_performance().await.unwrap();
    let Ok(RdpEvent::Performance(input)) = received.try_recv() else {
        panic!("input on a silent desktop was not reported");
    };
    assert_eq!(input.interval, interval * 2);
    assert_eq!(input.packets, 0);
    assert_eq!(input.command_latency.samples, 1);
    assert_eq!(input.writer_latency.samples, 0);

    Framed::new(peer).read_pdu().await.unwrap();
    tokio::time::advance(interval).await;
    worker.report_performance().await.unwrap();
    let Ok(RdpEvent::Performance(write)) = received.try_recv() else {
        panic!("completed write on a silent desktop was not reported");
    };
    assert_eq!(write.interval, interval);
    assert_eq!(write.packets, 0);
    assert_eq!(write.command_latency.samples, 0);
    assert_eq!(write.writer_latency.samples, 1);
    tokio::time::advance(interval).await;
    worker.report_performance().await.unwrap();
    assert!(
        received.try_recv().is_err(),
        "idle desktop repeated a sample"
    );
    worker.input_worker.finish(&mut commands).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn desktop_input_reaches_the_wire_without_waking_the_graphics_worker() {
    use futures_util::FutureExt;

    let mut session = crate::rdp::input_worker::test_session();
    session.set_pointer_composition(false);
    let (socket, peer) = tokio::io::duplex(4096);
    let mut peer = Framed::new(peer);
    let mut ready = ready(session, socket);
    ready.config.prevent_idle = true;
    let (sender, mut commands) = commands::channel(8, 4096);
    let (events, _received) = mpsc::channel(8);
    let (frames, _displayed) = watch::channel(None);
    let (_presented, mut presented) = watch::channel(None);
    let (pointer, _cursor) = watch::channel(None);
    let mut sequence = 0;
    let frontend = Frontend {
        events: &events,
        frames,
        presented: &mut presented,
        frame_sequence: &mut sequence,
        redirection: redirection(pointer),
    };
    let mut worker = Worker::start(ready, &mut commands, frontend).await.unwrap();
    worker.graphics.clock.suspend();
    worker.session.set_display_updates(true).unwrap();
    let mut budget = InteractionBudget::new();
    let mut reference = crate::rdp::input_worker::test_session();
    let mut activity = worker.input_worker.activity.clone();
    for x in [10, 11, 12] {
        sender
            .try_send(
                QueuedCommand::new(RdpCommand::Pointer { x, y: 20 }, None),
                None,
            )
            .unwrap();
        let wire = timeout(Duration::from_secs(2), peer.read_pdu())
            .await
            .unwrap()
            .unwrap();
        let expected = reference.input(Input::Pointer { x, y: 20 }).unwrap();
        assert!(matches!(&expected[0], Event::Send(packet) if packet[..] == wire[..]));
        timeout(Duration::from_secs(2), activity.changed())
            .await
            .unwrap()
            .unwrap();
        assert!(
            worker.next(&mut budget).now_or_never().is_none(),
            "local motion woke the graphics worker"
        );
        if x == 11 {
            // A shape-only update keeps the position of the latest local move.
            worker
                .dispatch(
                    Incoming::Pdu {
                        packet: vec![0, 5, 6, 0, 0].into(),
                        tunnel: None,
                    },
                    None,
                )
                .await
                .unwrap();
            assert_eq!(worker.session.graphics().pointer().position, (11, 20));
        }
    }
    // An existing idle timer can expire before observing the newer local motion.
    worker.desktop_activity =
        crate::rdp::keepalive::DesktopActivity::new(true, Instant::now() - Duration::from_secs(31));
    assert!(matches!(
        worker
            .dispatch(Incoming::DesktopActivity, None)
            .await
            .unwrap(),
        Step::Skip
    ));
    assert!(worker.desktop_activity.deadline().unwrap() > Instant::now());
    assert_eq!(worker.session.graphics().pointer().position, (12, 20));
    worker.input_worker.finish(&mut commands).await.unwrap();
}

#[tokio::test]
async fn reconnect_ticket_is_returned_only_to_the_original_verified_endpoint_and_account() {
    let session = crate::rdp::input_worker::test_session();
    let (socket, _peer) = tokio::io::duplex(65536);
    let (_source, mut commands) = commands::channel(8, 4096);
    let (events, mut received) = mpsc::channel(16);
    let (frames, _) = watch::channel(None);
    let (_, mut presented) = watch::channel(None);
    let mut sequence = 0;
    let frontend = Frontend {
        events: &events,
        frames,
        presented: &mut presented,
        frame_sequence: &mut sequence,
        redirection: redirection(watch::channel(None).0),
    };
    let mut desktop = ready(session, socket);
    desktop.config.username = "first".into();
    desktop.config.host = "offline.test".into();
    desktop.sidebands = Sidebands::new(
        None,
        "offline.test".into(),
        "original-cert".into(),
        Duration::from_secs(2),
    );
    let config = desktop.config.clone();
    let mut worker = Worker::start(desktop, &mut commands, frontend)
        .await
        .unwrap();
    assert!(matches!(received.try_recv(), Ok(RdpEvent::Connected)));
    assert!(matches!(
        received.try_recv(),
        Ok(RdpEvent::RefreshReady(true))
    ));
    // MCS Send Data Indication on the fixture's global channel, Save Session
    // Info / INFOTYPE_LOGON_EXTENDED_INFO containing ARC_SC_PRIVATE_PACKET.
    let mut pdu = vec![
        3, 0, 2, 0x85, 2, 0xf0, 0x80, 0x68, 0, 1, 3, 0xeb, 0x70, 0x82, 0x76, 0x76, 2, 0x17, 0,
        0xea, 3, 1, 0, 0, 0, 0, 1, 0x68, 2, 38, 0, 0, 0, 3, 0, 0, 0, 0x60, 2, 1, 0, 0, 0, 28, 0, 0,
        0, 28, 0, 0, 0, 1, 0, 0, 0, 42, 0, 0, 0,
    ];
    pdu.extend_from_slice(&[0x55; 16]);
    pdu.extend_from_slice(&[0; 570]);
    let outputs = worker.session.process(&pdu).unwrap();
    worker.output(outputs, None, None, true).await.unwrap();
    let Ok(RdpEvent::ReconnectTicket(Some(ticket))) = received.try_recv() else {
        panic!("expected session ticket")
    };
    assert!(ticket.clone().for_peer(&config, "new-cert", None).is_none());
    assert!(
        ticket
            .clone()
            .for_peer(&config, "original-cert", Some(12))
            .is_none()
    );
    let mut target = ticket.clone();
    target.broker_session = Some(12);
    assert!(
        target
            .clone()
            .for_peer(&config, "original-cert", None)
            .is_none()
    );
    assert!(
        target
            .clone()
            .for_peer(&config, "original-cert", Some(13))
            .is_none()
    );
    assert!(
        target
            .for_peer(&config, "original-cert", Some(12))
            .is_some()
    );
    for change in [
        RdpConfig {
            username: "other".into(),
            ..config.clone()
        },
        RdpConfig {
            host: "other.test".into(),
            ..config.clone()
        },
        RdpConfig {
            port: 3390,
            ..config.clone()
        },
    ] {
        assert!(
            ticket
                .clone()
                .for_peer(&change, "original-cert", None)
                .is_none()
        );
    }
    assert!(ticket.for_peer(&config, "original-cert", None).is_some());
    worker.input_worker.finish(&mut commands).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn digitizer_frames_and_release_barriers_reach_the_negotiated_wire_in_order() {
    use rustrdp::{TouchContact, TouchFrame, TouchPhase};
    let session = crate::rdp::input_worker::test_session();
    let (socket, peer) = tokio::io::duplex(65536);
    let mut peer = Framed::new(peer);
    // One contact fits, two contacts in a single frame will trigger queue recovery.
    let (sender, mut commands) = commands::channel(8, size_of::<TouchContact>());
    let (events, mut received) = mpsc::channel(16);
    let (frames, _displayed) = watch::channel(None);
    let (presented_tx, mut presented) = watch::channel(None);
    let mut sequence = 0;
    let frontend = Frontend {
        events: &events,
        frames,
        presented: &mut presented,
        frame_sequence: &mut sequence,
        redirection: redirection(watch::channel(None).0),
    };
    let mut worker = Worker::start(ready(session, socket), &mut commands, frontend)
        .await
        .unwrap();
    assert!(matches!(received.try_recv(), Ok(RdpEvent::Connected)));
    assert!(matches!(
        received.try_recv(),
        Ok(RdpEvent::RefreshReady(true))
    ));
    let (finished, completion) = oneshot::channel();
    let run = async {
        let result = worker.run().await;
        let _ = finished.send(());
        worker.input_worker.finish(&mut commands).await.unwrap();
        assert!(matches!(result, Ok(None)));
    };
    let drive = async {
        for (payload, prefix) in [
            (&[0x50, 0, 1, 0][..], &[0x50, 0, 3, 0][..]),
            (
                b"\x10\x07Microsoft::Windows::RDS::Input\0",
                &[0x10, 7, 0, 0, 0, 0],
            ),
            (&[0x30, 7, 1, 0, 10, 0, 0, 0, 0, 0, 2, 0], &[0x30, 7, 2, 0]),
        ] {
            peer.write(&dynamic_packet(payload)).await.unwrap();
            let response = peer.read_pdu().await.unwrap();
            // TPKT, MCS SendDataRequest with one-byte PER length, static channel header.
            assert_eq!(response[10..12], 1005u16.to_be_bytes());
            assert!(
                response[22..].starts_with(prefix),
                "unexpected DVC response: {response:?}"
            );
        }
        let Some(RdpEvent::TouchReady {
            channel: Some(first),
            pen: 1,
        }) = received.recv().await
        else {
            panic!("expected negotiated touch availability");
        };
        let send = |command| sender.try_send(QueuedCommand::new(command, None), None);
        let finger = |id, x, phase| TouchContact {
            id,
            x,
            y: 9,
            phase,
            attributes: Default::default(),
        };
        let touch = |channel: &CancellationToken, contacts| RdpCommand::Touch {
            frame: TouchFrame {
                captured_at: std::time::Instant::now(),
                contacts,
            },
            channel: channel.clone(),
        };
        async fn check_touch(peer: &mut Framed<tokio::io::DuplexStream>, x: u8, flags: u8) {
            let packet = peer.read_pdu().await.unwrap();
            assert_eq!(packet[10..12], 1005u16.to_be_bytes());
            assert_eq!(packet[22..26], [0x30, 7, 3, 0]);
            assert!(
                packet.ends_with(&[0, 0, x, 9, flags]),
                "unexpected contact: {packet:?}"
            );
        }
        let pen = |phase| RdpCommand::Pen {
            channel: first.clone(),
            frame: rustrdp::PenFrame {
                device_id: 0,
                captured_at: std::time::Instant::now(),
                x: 5,
                y: 6,
                phase,
                attributes: rustrdp::PenAttributes {
                    pressure: Some(512),
                    ..Default::default()
                },
            },
        };
        send(pen(rustrdp::PenPhase::Hover)).unwrap();
        send(pen(rustrdp::PenPhase::Down)).unwrap();
        send(RdpCommand::ReleaseAll).unwrap();
        for flags in [0x0a, 0x19, 0x24] {
            let packet = peer.read_pdu().await.unwrap();
            assert_eq!(&packet[22..26], &[0x30, 7, 8, 0]);
            assert!(packet.ends_with(&[0, 3, 5, 6, flags, 0, 0x42, 0]));
        }
        for overflow in [false, true] {
            send(touch(&first, vec![finger(0, 11, TouchPhase::Down)])).unwrap();
            check_touch(&mut peer, 11, 0x19).await;
            send(touch(&first, vec![finger(0, 12, TouchPhase::Update)])).unwrap();
            check_touch(&mut peer, 12, 0x1a).await;
            if overflow {
                assert_eq!(
                    send(touch(
                        &first,
                        vec![
                            finger(0, 12, TouchPhase::Update),
                            finger(1, 14, TouchPhase::Down)
                        ]
                    )),
                    Err(commands::SendError::Full)
                );
            } else {
                send(RdpCommand::ReleaseAll).unwrap();
            }
            check_touch(&mut peer, 12, 0x24).await;
        }
        // An extra native finger exceeds this digitizer's advertised capacity.
        // It must release the previous finger so the next gesture starts cleanly.
        send(touch(&first, vec![finger(0, 12, TouchPhase::Down)])).unwrap();
        check_touch(&mut peer, 12, 0x19).await;
        send(touch(&first, vec![finger(1, 14, TouchPhase::Down)])).unwrap();
        check_touch(&mut peer, 12, 0x24).await;
        peer.write(&dynamic_packet(&[0x30, 7, 4, 0, 6, 0, 0, 0]))
            .await
            .unwrap();
        assert!(matches!(
            received.recv().await,
            Some(RdpEvent::TouchReady { channel: None, .. })
        ));
        assert!(first.is_cancelled());
        peer.write(&dynamic_packet(&[0x30, 7, 5, 0, 6, 0, 0, 0]))
            .await
            .unwrap();
        let Some(RdpEvent::TouchReady {
            channel: Some(current),
            ..
        }) = received.recv().await
        else {
            panic!("expected fresh touch availability after resume");
        };
        send(touch(&first, vec![finger(0, 15, TouchPhase::Down)])).unwrap();
        let mut reference = crate::rdp::input_worker::test_session();
        for (command, input) in [
            (
                RdpCommand::Pointer { x: 17, y: 20 },
                Input::Pointer { x: 17, y: 20 },
            ),
            (
                RdpCommand::Key {
                    scancode: 0x1e,
                    pressed: true,
                },
                Input::Key {
                    scancode: 0x1e,
                    pressed: true,
                },
            ),
        ] {
            send(command).unwrap();
            let packet = peer.read_pdu().await.unwrap();
            assert!(
                matches!(reference.input(input).unwrap().as_slice(), [Event::Send(bytes), ..] if bytes[..] == packet[..])
            );
        }
        send(touch(&current, vec![finger(0, 18, TouchPhase::Down)])).unwrap();
        check_touch(&mut peer, 18, 0x19).await;
        send(touch(&current, vec![finger(0, 18, TouchPhase::Up)])).unwrap();
        check_touch(&mut peer, 18, 0x04).await;
        drop(presented_tx);
        completion.await.unwrap();
    };
    timeout(Duration::from_secs(5), async {
        tokio::join!(run, drive);
    })
    .await
    .unwrap();
}

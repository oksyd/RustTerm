use super::{
    Event, Session,
    tests::{channel_packet, session},
};
use openh264::{encoder::Encoder, formats::YUVBuffer};

fn receive(s: &mut Session, payload: &[u8]) -> Vec<Event> {
    s.process(&channel_packet(payload)).unwrap()
}

fn desktop() -> Session {
    let base = session();
    let mut config = base.config;
    config.graphics_pipeline = true;
    config.frame_acknowledgements = std::num::NonZeroU32::new(2);
    config.allow_lossy_bitmaps = true;
    let mut info = base.info;
    info.channels.push(crate::Channel {
        id: 1004,
        name: "drdynvc".into(),
    });
    let mut session = Session::new(config, info).unwrap();
    receive(&mut session, &[0x50, 0, 1, 0]);
    let premature = receive(
        &mut session,
        b"\x10\x05Microsoft::Windows::RDS::Video::Control::v08.01\0",
    );
    assert!(matches!(premature.as_slice(),[Event::Send(reply)] if !reply.ends_with(&[0;4])));
    for (id, name) in [(7, "Geometry"), (5, "Video::Control"), (6, "Video::Data")] {
        if id == 5 {
            receive(&mut session, b"\x10\x04Microsoft::Windows::RDS::Graphics\0");
        }
        let mut open = vec![0x10, id];
        open.extend(format!("Microsoft::Windows::RDS::{name}::v08.01\0").bytes());
        assert!(
            matches!(receive(&mut session,&open).as_slice(),
            [Event::Send(reply)] if reply.ends_with(&[0x10,id,0,0,0,0])),
            "{name}"
        );
    }
    session.take_graphics_damage();
    session
}

fn request(command: u8) -> Vec<u8> {
    let mut p = vec![
        0x30, 5, 68, 0, 0, 0, 1, 0, 0, 0, 3, 1, command, 0, 0, 0, 0, 0,
    ];
    for value in [2u32, 2, 32, 32, 0, 0, 42, 0] {
        p.extend(value.to_le_bytes());
    }
    p.extend([
        0x48, 0x32, 0x36, 0x34, 0, 0, 0x10, 0, 0x80, 0, 0, 0xaa, 0, 0x38, 0x9b, 0x71,
    ]);
    p.extend([0; 4]);
    p
}

fn geometry(left: u32) -> Vec<u8> {
    let mut p = vec![0x30, 7];
    for value in [
        120u32, 1, 42, 0, 1, 0, 1, 0, 0, 0, 2, 2, left, 0, 2, 2, 2, 48, 32, 1, 1, 0, 0, 0, 1, 2, 0,
        0, 1, 2,
    ] {
        p.extend(value.to_le_bytes());
    }
    p.push(0);
    p
}

fn sample(number: u32, index: u16, bytes: &[u8]) -> Vec<u8> {
    let mut p = vec![0x30, 6];
    p.extend(((40 + bytes.len()) as u32).to_le_bytes());
    p.extend([4, 0, 0, 0, 3, 1, 2, 0]);
    p.extend([0; 16]);
    p.extend(index.to_le_bytes());
    p.extend([2, 0]);
    p.extend(number.to_le_bytes());
    p.extend((bytes.len() as u32).to_le_bytes());
    p.extend(bytes);
    p
}

#[test]
fn optimized_video_is_clipped_moves_and_restores_the_desktop() {
    let mut s = desktop();
    let initial = s.graphics().pixels().to_vec();
    receive(&mut s, &geometry(0));
    let accepted = receive(&mut s, &request(1));
    assert!(
        matches!(accepted.as_slice(), [Event::Send(packet)] if packet.ends_with(&[0x30,5,12,0,0,0,2,0,0,0,3,0,0,0]))
    );
    assert!(receive(&mut s, &request(1)).is_empty());
    let mut raw = vec![110; 32 * 32];
    raw.extend([128; 32 * 16]);
    let image = YUVBuffer::from_vec(raw, 32, 32);
    let bitstream = Encoder::new().unwrap().encode(&image).unwrap().to_vec();
    let (a, b) = bitstream.split_at(bitstream.len() / 2);
    assert!(receive(&mut s, &sample(1, 1, a)).is_empty());
    assert_eq!(receive(&mut s, &sample(1, 2, b)), [Event::GraphicsChanged]);
    assert_ne!(&s.graphics().pixels()[..4], &initial[..4]);
    assert_eq!(&s.graphics().pixels()[4..8], &initial[4..8]);
    assert!(s.take_graphics_damage().is_some());
    assert_eq!(receive(&mut s, &geometry(1)), [Event::GraphicsChanged]);
    assert_eq!(&s.graphics().pixels()[..4], &initial[..4]);
    assert_ne!(&s.graphics().pixels()[4..8], &initial[4..8]);
    assert_eq!(receive(&mut s, &request(2)), [Event::GraphicsChanged]);
    assert_eq!(s.graphics().pixels(), initial);
    assert!(receive(&mut s, &request(2)).is_empty());
}

#[test]
fn missing_video_packet_requests_a_keyframe_over_the_control_channel() {
    let mut s = desktop();
    receive(&mut s, &request(1));
    let events = receive(&mut s, &sample(1, 2, &[12, 34]));
    assert!(
        matches!(events.as_slice(),[Event::Send(packet)] if packet.ends_with(&[0x30,5,16,0,0,0,3,0,0,0,3,1,0,0,0,0,0,0]))
    );
    assert!(s.take_graphics_damage().is_none());
}

#[test]
fn malformed_video_terminates_the_optional_channel_without_losing_the_desktop() {
    let mut s = desktop();
    receive(&mut s, &request(1));
    let mut bad = sample(1, 1, &[7, 8]);
    bad[2] += 1;
    let events = receive(&mut s, &bad);
    assert!(
        events
            .iter()
            .any(|e| matches!(e,Event::Send(packet) if packet.ends_with(&[0x40,6])))
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Event::RequestRejected(_)))
    );
    assert!(receive(&mut s, &bad).is_empty());
    assert!(
        matches!(receive(&mut s,b"\x10\x08ECHO\0").as_slice(),[Event::Send(resp)] if resp.ends_with(&[0x10,8,0,0,0,0]))
    );
}

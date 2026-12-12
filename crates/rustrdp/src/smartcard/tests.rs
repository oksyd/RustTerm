use super::*;

fn request(code: u32, words: &[u32]) -> DriveRequest {
    let mut data = vec![0u8; 32];
    data[..4].copy_from_slice(&65536u32.to_le_bytes());
    data[8..12].copy_from_slice(&(0x90000 | code).to_le_bytes());
    data.extend([1, 16, 8, 0, 0xcc, 0xcc, 0xcc, 0xcc]);
    data.extend(((words.len() * 4).next_multiple_of(8) as u32).to_le_bytes());
    data.extend([0; 4]);
    data.extend(words.iter().flat_map(|w| w.to_le_bytes()));
    data.resize(data.len().next_multiple_of(8), 0);
    let n = data.len() - 32;
    data[4..8].copy_from_slice(&(n as u32).to_le_bytes());
    DriveRequest {
        generation: 1,
        device_id: 0x80000020,
        file_id: 0,
        completion_id: 29,
        major: 14,
        minor: 0,
        data,
    }
}

#[test]
fn establishes_opaque_context_and_rejects_truncated_serialization() {
    let r = request(0x14, &[2]);
    let (call, reply) = decode(&r).unwrap();
    assert!(matches!(call, Call::Establish(2)));
    let rsp = reply.complete(Ok(Value::Context(0xcd010000)));
    assert_eq!((rsp.status, rsp.completion_id, rsp.generation), (0, 29, 1));
    assert_eq!(
        &rsp.data[..20],
        &[
            40, 0, 0, 0, 1, 16, 8, 0, 204, 204, 204, 204, 24, 0, 0, 0, 0, 0, 0, 0
        ]
    );
    assert_eq!(
        &rsp.data[20..],
        &[
            0, 0, 0, 0, 4, 0, 0, 0, 0, 0, 2, 0, 4, 0, 0, 0, 0, 0, 1, 205, 0, 0, 0, 0
        ]
    );
    let mut bad = r;
    for end in (0..bad.data.len()).rev() {
        bad.data.truncate(end);
        assert!(decode(&bad).is_err());
    }
}

#[test]
fn unicode_reader_lists_report_bytes_but_respect_the_character_capacity() {
    let mut words = [4, 0x20000, 0, 0, 0, 4, 4, 44];
    let (call, reply) = decode(&request(0x2c, &words)).unwrap();
    assert!(matches!(call, Call::List { context: 44, .. }));
    let names = || Ok(Value::Names(vec!["读卡".into()]));
    let result = reply.complete(names());
    assert_eq!(&result.data[20..32], &[0, 0, 0, 0, 8, 0, 0, 0, 0, 0, 2, 0]);
    assert_eq!(&result.data[36..44], &[0xfb, 0x8b, 0x61, 0x53, 0, 0, 0, 0]);
    words[5] = 3;
    let (_, reply) = decode(&request(0x2c, &words)).unwrap();
    let result = reply.complete(names());
    assert_eq!(&result.data[20..24], &0x80100008u32.to_le_bytes());
    words[4] = 1;
    let (_, reply) = decode(&request(0x2c, &words)).unwrap();
    let result = reply.complete(names());
    assert_eq!(&result.data[20..32], &[0, 0, 0, 0, 8, 0, 0, 0, 0, 0, 0, 0]);
}

#[test]
fn connection_and_transmission_decode_deferred_pointers_in_field_order() {
    let (_, reply) = decode(&request(0xb0, &[1, 4, 2, 2, 3, 2, 0, 2, 0x41, 4, 7])).unwrap();
    let handle = Card { context: 7, id: 88 };
    let result = reply.complete(Ok(Value::Connected(handle, 2)));
    assert_eq!(
        &result.data[20..60],
        &[0, 4, 0x20000, 4, 0x20004, 2, 4, 7, 4, 88]
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect::<Vec<_>>()
    );
    let mut words = [
        4, 1, 4, 2, 2, 0, 0, 4, 3, 0, 0, 258, 4, 7, 4, 88, 4, 0x01020304,
    ];
    let (call, reply) = decode(&request(0xd0, &words)).unwrap();
    assert!(
        matches!(call, Call::Transmit{card,protocol:2,ref data,..} if card==handle && data==&[4,3,2,1])
    );
    let result = reply.complete(Ok(Value::Bytes(vec![0x90, 0])));
    assert_eq!(
        &result.data[20..42],
        &[
            0, 0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 0, 0, 2, 0, 2, 0, 0, 0, 0x90, 0
        ]
    );
    words[16] = 3;
    assert!(decode(&request(0xd0, &words)).is_err());
}

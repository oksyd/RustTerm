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
fn zero_capacity_reader_and_attribute_calls_return_only_required_sizes() {
    for (code, args, value, size) in [
        (
            0x24,
            vec![4, 1, 0, 0, 4, 7],
            Value::Names(vec!["A".into()]),
            6,
        ),
        (
            0x28,
            vec![4, 1, 0, 0, 0, 0, 4, 7],
            Value::Names(vec!["A".into()]),
            3,
        ),
        (
            0xd8,
            vec![4, 1, 4, 2, 3, 0, 0, 4, 7, 4, 8],
            Value::Bytes(vec![1, 2]),
            2,
        ),
    ] {
        let (_, reply) = decode(&request(code, &args)).unwrap();
        let result = reply.complete(Ok(value));
        assert_eq!(
            &result.data[20..],
            &[0, 0, 0, 0, size, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
        );
    }
}

#[test]
fn control_length_queries_ignore_output_capacity_and_return_no_bytes() {
    let args = [4, 1, 4, 2, 0x310000, 0, 0, 1, 0, 4, 7, 4, 8];
    let (call, reply) = decode(&request(0xd4, &args)).unwrap();
    assert!(matches!(
        call,
        Call::Control {
            capacity: MAX_TRANSFER,
            ..
        }
    ));
    let result = reply.complete(Ok(Value::Bytes(vec![1, 2, 3])));
    assert_eq!(
        &result.data[20..32],
        &[0, 3, 0].map(u32::to_le_bytes).concat()
    );
}

#[test]
fn attribute_length_queries_respect_the_ndr_range() {
    let args = [4, 1, 4, 2, 3, 1, 0, 4, 7, 4, 8];
    let (_, reply) = decode(&request(0xd8, &args)).unwrap();
    let result = reply.complete(Ok(Value::Bytes(vec![0; 65537])));
    assert_eq!(&result.data[20..24], &TOO_SMALL.to_le_bytes());
}

#[test]
fn state_queries_atr_size_but_status_ignores_the_unused_atr_capacity() {
    let status = || {
        Value::Status(Status {
            names: vec!["R".into()],
            state: 6,
            protocol: 2,
            atr: vec![0x3b, 0],
        })
    };
    let (_, reply) = decode(&request(0xc4, &[4, 1, 4, 2, 0, 0, 4, 7, 4, 8])).unwrap();
    let state = reply.complete(Ok(status()));
    assert_eq!(
        &state.data[20..40],
        &[0, 6, 2, 2, 0].map(u32::to_le_bytes).concat()
    );
    let (_, reply) = decode(&request(0xcc, &[4, 1, 4, 2, 0, 3, 0, 4, 7, 4, 8])).unwrap();
    let status = reply.complete(Ok(status()));
    assert_eq!(&status.data[20..24], &[0; 4]);
    assert_eq!(&status.data[40..42], &[0x3b, 0]);
    assert_eq!(&status.data[72..76], &2u32.to_le_bytes());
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

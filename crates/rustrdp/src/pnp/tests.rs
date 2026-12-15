use super::*;
fn words(values: &[u32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}

#[test]
fn pnpdr_waits_for_server_logon_and_withdraws_only_known_devices() {
    let mut info = Directory::default();
    let device = Device {
        id: 4,
        interfaces: vec![[1; 16]],
        hardware: vec![r"WUDF\LB".into()],
        compatible: vec![],
        description: "Ts Fake Device".into(),
    };
    assert!(info.receive(&words(&[8, 103])).is_err());
    assert!(info.synchronize(std::slice::from_ref(&device)).is_err());
    let version = words(&[20, 101, 1, 6, 1]);
    assert_eq!(info.receive(&version).unwrap(), Some(version));
    assert!(!info.ready());
    assert_eq!(info.receive(&words(&[8, 103])).unwrap(), None);
    let reply = info.synchronize(std::slice::from_ref(&device)).unwrap();
    let [add] = reply.as_slice() else { panic!() };
    // MS-RDPEPNP 4.2. DataSize counts the fields after ClientDeviceID and DataSize.
    assert_eq!(add.len(), 106);
    assert!(add.starts_with(&words(&[106, 102, 1, 4, 86, 16])));
    assert_eq!(&add[40..44], &18u32.to_le_bytes());
    assert!(add.ends_with(&words(&[4, 2])));
    assert!(info.contains(4));
    assert!(info.synchronize(&[device.clone(), device.clone()]).is_err());
    assert!(info.synchronize(&[device]).unwrap().is_empty());
    assert_eq!(info.synchronize(&[]).unwrap(), [words(&[12, 104, 4])]);
    assert!(!info.contains(4));
    assert!(info.synchronize(&[]).unwrap().is_empty());
}

#[test]
fn capabilities_one_device_per_channel_request_ids_and_cancellation() {
    let mut io = Channel::default();
    let create = words(&[0x80ab1234, 4, 4, 0xc0000000, 3, 3, 0x40000080]);
    assert!(io.receive(&create).is_err());
    let mut caps = words(&[31, 5]);
    caps.extend([6, 0]);
    assert_eq!(
        io.receive(&caps).unwrap(),
        Action::Reply([31, 0, 0, 0, 4, 0].to_vec())
    );
    let Action::Request(id, Operation::Open(open)) = io.receive(&create).unwrap() else {
        panic!()
    };
    assert_eq!(open.device_id, 4);
    assert_eq!(id, 0xab1234);
    assert!(io.receive(&create).is_err());
    assert_eq!(
        io.complete(id, Ok(Output::Opened)).unwrap(),
        words(&[id, 0])
    );
    assert!(io.receive(&create).is_err());
    let read = words(&[14, 0, 8, 0x70000001, u32::MAX]);
    assert_eq!(
        io.receive(&read).unwrap(),
        Action::Request(
            14,
            Operation::Read {
                length: 8,
                offset: 0x70000001ffffffff
            }
        )
    );
    assert!(io.receive(&read).is_err());
    assert_eq!(
        io.receive(&words(&[u32::MAX, 6, 14 << 8])).unwrap(),
        Action::Cancel(14)
    );
    assert_eq!(
        io.complete(14, Err(0x800703e3)).unwrap(),
        [words(&[14, 0x800703e3, 0]), vec![0]].concat()
    );
    assert!(io.complete(14, Ok(Output::Data(vec![]))).is_err());
    let mut write = words(&[15, 1, 3, 0, 1]);
    write.extend(b"abc\0");
    assert_eq!(
        io.receive(&write).unwrap(),
        Action::Request(
            15,
            Operation::Write {
                offset: 1,
                data: b"abc".to_vec()
            }
        )
    );
    assert_eq!(
        io.complete(15, Ok(Output::Written(3))).unwrap(),
        words(&[15, 0, 3])
    );
    assert!(io.receive(&words(&[16, 0, u32::MAX, 0, 0])).is_err());
}
#[test]
fn ioctl_allows_omitted_or_complete_output_and_sizes_its_reply() {
    let mut io = Channel::default();
    io.receive(&[0, 0, 0, 0, 5, 0, 0, 0, 4, 0]).unwrap();
    io.receive(&words(&[0, 4, 4, 0xc0000000, 3, 3, 128]))
        .unwrap();
    io.complete(0, Ok(Output::Opened)).unwrap();
    let mut msg = words(&[1, 2, 0x222440, 4, 4, 25]);
    msg.push(9);
    let Action::Request(
        1,
        Operation::Control {
            code,
            input,
            output,
        },
    ) = io.receive(&msg).unwrap()
    else {
        panic!()
    };
    assert_eq!((code, input, output), (0x222440, words(&[25]), vec![0; 4]));
    assert_eq!(
        io.complete(1, Ok(Output::Data(vec![5, 6]))).unwrap(),
        [words(&[1, 0, 2]), vec![5, 6, 0]].concat()
    );
    msg.push(2);
    assert_eq!(
        io.receive(&msg).unwrap(),
        Action::Reply([words(&[1, 0x8007007a, 0]), vec![0]].concat())
    );
    msg.extend([3, 4, 0]);
    assert!(
        matches!(io.receive(&msg).unwrap(),Action::Request(1,Operation::Control{output,..}) if output==[9,2,3,4])
    );
    assert!(io.complete(1, Ok(Output::Data(vec![0; 5]))).is_err());
}

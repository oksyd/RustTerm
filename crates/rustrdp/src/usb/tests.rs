use super::*;

#[derive(Default)]
struct Mock {
    active: bool,
    frame: Option<u32>,
    writes: Vec<u8>,
    alternate: u8,
    fail_iso: bool,
    overrun: bool,
    deny_alternate: bool,
}
impl Device for Mock {
    fn attach(&mut self) -> Option<Descriptor> {
        self.active = true;
        Some(Descriptor {
            vendor: 1,
            product: 2,
            revision: 0x101,
            container: [8; 16],
            configuration: 1,
            high_speed: true,
            interfaces: vec![
                Interface {
                    number: 0,
                    alternate: 0,
                    class: [255, 0, 1],
                    endpoints: vec![
                        Endpoint {
                            address: 0x82,
                            packet: 512,
                            interval: 0,
                            kind: PipeType::Bulk,
                        },
                        Endpoint {
                            address: 2,
                            packet: 512,
                            interval: 0,
                            kind: PipeType::Bulk,
                        },
                    ],
                },
                Interface {
                    number: 0,
                    alternate: 1,
                    class: [255, 0, 1],
                    endpoints: [0x82, 2]
                        .map(|address| Endpoint {
                            address,
                            packet: 8,
                            interval: 4,
                            kind: PipeType::Isochronous,
                        })
                        .to_vec(),
                },
            ],
        })
    }
    fn detach(&mut self) {
        self.active = false
    }
    fn current_frame(&mut self) -> Option<u32> {
        self.frame.take()
    }
    fn set_alternate(&mut self, number: u8, alternate: u8) -> std::result::Result<(), Fault> {
        assert_eq!(number, 0);
        if self.deny_alternate {
            return Err(Fault::Failure);
        }
        self.alternate = alternate;
        Ok(())
    }
    fn isochronous(
        &mut self,
        endpoint: Endpoint,
        packets: &mut [IsoPacket],
        data: &mut [u8],
    ) -> std::result::Result<u32, Fault> {
        assert!(self.active);
        assert_eq!(self.alternate, 1);
        let input = endpoint.address & 128 != 0;
        if input {
            for (i, b) in data.iter_mut().enumerate() {
                *b = i as u8;
            }
        } else {
            self.writes.extend_from_slice(data);
        }
        for (i, slot) in packets.iter_mut().enumerate() {
            let result = if self.fail_iso || input && i == 1 {
                Err(Fault::Stall)
            } else if self.overrun {
                Ok(slot.capacity() + 1)
            } else {
                Ok(if input {
                    slot.capacity().saturating_sub(2)
                } else {
                    slot.capacity()
                })
            };
            slot.complete(result);
        }
        Ok(73)
    }
    fn transfer(
        &mut self,
        operation: Operation,
        data: &mut [u8],
    ) -> std::result::Result<usize, Fault> {
        assert!(self.active);
        match operation {
            Operation::Pipe(e) if e.address == 0x82 => {
                for (i, b) in data.iter_mut().enumerate() {
                    *b = ((i / 4) as u32).to_le_bytes()[i % 4]
                }
            }
            Operation::Pipe(e) if e.address == 2 => self.writes.extend_from_slice(data),
            Operation::Control(Setup {
                kind: 128,
                request: 6,
                value: 256,
                index: 0,
            }) => {
                data[..2].copy_from_slice(&[18, 1]);
                return Ok(2);
            }
            _ => return Err(Fault::Stall),
        }
        Ok(data.len())
    }
}

fn packet(values: &[u32]) -> Vec<u8> {
    values.iter().flat_map(|n| n.to_le_bytes()).collect()
}
fn hello() -> Vec<u8> {
    packet(&[0x40000002, 0, 0x100, 1, 0, 0])
}
fn exchange(c: &mut Client<Mock>, id: u32) {
    assert_eq!(
        c.receive(id, &packet(&[0, 75, 256, 1])).unwrap(),
        [packet(&[0, 75, 1, 0])]
    );
}

#[test]
fn each_usb_channel_waits_for_its_own_capability_exchange() {
    let mut c = Client::new(Mock::default());
    for id in [11, 12] {
        c.open(id).unwrap();
        assert!(c.receive(id, &hello()).unwrap().is_empty());
        assert!(c.receive(id, &packet(&[0, 75, 256, 0])).unwrap().is_empty());
        assert!(c.receive(id, &hello()).unwrap().is_empty());
        exchange(&mut c, id);
        let replies = c.receive(id, &hello()).unwrap();
        assert_eq!(replies[0], packet(&[0x40000003, 0, 0x100, 1, 0, 0]));
        assert!(c.receive(id, &hello()).unwrap().is_empty());
    }
}

#[test]
fn invalid_channel_capabilities_do_not_discard_a_negotiated_version() {
    let mut c = Client::new(Mock::default());
    c.open(11).unwrap();
    exchange(&mut c, 11);
    let invalid = packet(&[0x40000002, 7, 0x100, 1, 0, 1]);
    assert!(c.receive(11, &invalid).unwrap().is_empty());
    assert!(c.open(12).is_err());
    assert!(
        c.receive(11, &hello())
            .unwrap()
            .contains(&packet(&[SINK, 0, 0x100]))
    );
    c.open(12).unwrap();
}

fn ready() -> Client<Mock> {
    let mut c = Client::new(Mock::default());
    c.open(11).unwrap();
    assert!(c.open(12).is_err());
    exchange(&mut c, 11);
    let messages = c.receive(11, &hello()).unwrap();
    assert_eq!(messages[0], packet(&[0x40000003, 0, 0x100, 1, 0, 0]));
    assert!(
        messages
            .iter()
            .any(|m| m == &packet(&[0x40000001, 0, 0x100]))
    );
    assert!(!c.slots.get_mut(&0).unwrap().device.active);
    c.open(12).unwrap();
    exchange(&mut c, 12);
    let messages = c.receive(12, &hello()).unwrap();
    assert!(
        messages
            .iter()
            .any(|m| m.starts_with(&packet(&[0x40000001, 0, 0x101, 1, 4])))
    );
    assert!(c.slots.get_mut(&0).unwrap().device.active);
    c
}

#[test]
fn usb_io_control_distinguishes_port_status_from_internal_bus_time() {
    let mut c = ready();
    c.receive(12, &packet(&[DEVICE_REQUEST, 0, 0x101, 1, 9]))
        .unwrap();
    c.slots.get_mut(&0).unwrap().device.frame = Some(0x1a5f4b53);
    let mut query = |function, code, size| {
        let request = packet(&[DEVICE_REQUEST, 5, function, code, 0, size, 17]);
        c.receive(12, &request).unwrap()
    };
    let reply = |fields: &[u32]| packet(&[&[0x40000009, 5, 0x100, 17][..], fields].concat());
    assert_eq!(query(0x102, 0x220013, 4), [reply(&[0, 4, 4, 3])]);
    for (function, code, size) in [
        (0x103, 0x220013, 4),
        (0x102, 0x224000, 4),
        (0x103, 0x224000, 3),
    ] {
        assert_eq!(query(function, code, size), [reply(&[NOT_SUPPORTED, 0, 0])]);
    }
    assert_eq!(query(0x103, 0x224000, 4), [reply(&[0, 4, 4, 0x1a5f4b53])]);
    assert_eq!(query(0x103, 0x224000, 4), [reply(&[NOT_SUPPORTED, 0, 0])]);
    c.receive(12, &packet(&[DEVICE_REQUEST, 6, 0x101, 0]))
        .unwrap();
    let request = packet(&[DEVICE_REQUEST, 7, 0x102, 0x220013, 0, 4, 18]);
    assert!(c.receive(12, &request).unwrap().is_empty());
}

#[test]
fn an_unsupported_interface_query_keeps_the_device_and_message_ids() {
    let mut c = ready();
    let query = packet(&[PROXY | DEVICE, 57, 2, 1, 2, 3, 4]);
    assert!(c.receive(12, &query[..27]).unwrap().is_empty());
    assert_eq!(
        c.receive(12, &query).unwrap(),
        [packet(&[STUB | DEVICE, 57])]
    );
    let text = packet(&[PROXY | DEVICE, 58, 0x104, 0, 0]);
    assert!(c.receive(12, &text).unwrap()[0].starts_with(&packet(&[STUB | DEVICE, 58])));
}

#[test]
fn exchange_and_claim_lifetime_follow_ms_rdpeusb_4_1_1() {
    let mut c = ready();
    assert!(c.open(13).is_err());
    assert!(c.receive(12, &hello()).unwrap().is_empty());
    c.close(12);
    assert!(!c.slots.get_mut(&0).unwrap().device.active);
    assert!(c.receive(12, &hello()).is_err());
    c.close(11);
    c.open(22).unwrap();
    exchange(&mut c, 22);
    assert!(
        c.receive(22, &packet(&[0x40000002, 0, 0x100, 2, 0, 0]))
            .is_err()
    );
}

fn select(c: &mut Client<Mock>) -> (u32, u32) {
    let mut req = packet(&[0x40000004, 0, 0x105, 37, 37, 1, 1, 1, 0x2000c, 0, 0]);
    req.extend([9, 2, 9, 0, 1, 1, 0, 128, 25]);
    req.extend([0; 4]);
    let reply = c.receive(12, &req).unwrap().remove(0);
    assert!(reply.starts_with(&packet(&[0x40000009, 0, 0x102, 1, 72, 72, 0])));
    let word = |n| u32::from_le_bytes(reply[n..n + 4].try_into().unwrap());
    (word(60), word(80))
}

#[test]
fn ms_rdpeusb_4_1_4_bulk_transfer_and_4_1_5_completion_use_negotiated_pipes() {
    let mut c = ready();
    c.receive(12, &packet(&[0x40000004, 0, 0x101, 1, 9]))
        .unwrap();
    let (input, output) = select(&mut c);
    let read = packet(&[0x40000004, 0, 0x105, 16, 0x00090010, 2, input, 3, 50]);
    let mut expected = packet(&[0x40000009, 0, 0x101, 2, 8, 8, 0, 0, 50]);
    for n in 0u32..=12 {
        expected.extend(n.to_le_bytes())
    }
    expected.truncate(86);
    assert_eq!(c.receive(12, &read).unwrap(), [expected]);
    let mut write = packet(&[0x40000004, 0, 0x106, 16, 0x00090010, 3, output, 0, 3]);
    write.extend(b"xyz");
    assert_eq!(
        c.receive(12, &write).unwrap(),
        [packet(&[0x40000009, 0, 0x102, 3, 8, 8, 0, 0, 3])]
    );
    c.receive(12, &packet(&[0x40000004, 0, 0x101, 0])).unwrap();
    assert!(c.receive(12, &write).unwrap().is_empty());
    assert_eq!(c.slots.get_mut(&0).unwrap().device.writes, b"xyz");
}

#[test]
fn malformed_or_unregistered_requests_never_touch_usb() {
    let mut c = ready();
    let get = packet(&[0x40000004, 7, 0x105, 12, 0x000b000c, 19, 0x0100, 18]);
    assert!(c.receive(12, &get).unwrap().is_empty());
    c.receive(12, &packet(&[0x40000004, 0, 0x101, 1, 9]))
        .unwrap();
    for len in 0..get.len() {
        assert!(c.receive(12, &get[..len]).unwrap().is_empty())
    }
    assert!(
        c.receive(12, &get)
            .unwrap()
            .remove(0)
            .ends_with(&[2, 0, 0, 0, 18, 1])
    );
    let bad = packet(&[0x40000004, 0, 0x105, 16, 0x00090010, 2, 0xdeadbeef, 3, 50]);
    let failure = c.receive(12, &bad).unwrap().remove(0);
    assert_ne!(failure[24..28], [0; 4]);
    assert_ne!(failure[28..32], [0; 4]);
}

fn isoch(input: bool, id: u32, pipe: u32, offsets: &[u32], length: u32) -> Vec<u8> {
    let size = 28 + 12 * offsets.len() as u32;
    let mut msg = packet(&[
        DEVICE_REQUEST,
        42,
        if input { 0x105 } else { 0x106 },
        size,
        0x000a0000 | size,
        id,
        pipe,
        4 | u32::from(input),
        0,
        offsets.len() as u32,
        0,
    ]);
    for &offset in offsets {
        msg.extend(packet(&[offset, 0, 0]));
    }
    msg.extend(length.to_le_bytes());
    if !input {
        msg.extend((0..length).map(|i| i as u8));
    }
    msg
}

#[test]
fn isochronous_requests_cannot_use_a_bulk_pipe() {
    let mut c = ready();
    c.receive(12, &packet(&[DEVICE_REQUEST, 0, 0x101, 1, 9]))
        .unwrap();
    let (_, output) = select(&mut c);
    let req = isoch(false, 9, output, &[0, 8], 16);
    let reply = c.receive(12, &req).unwrap().remove(0);
    assert_eq!(&reply[24..28], &0x80000300u32.to_le_bytes());
    assert!(c.slots.get_mut(&0).unwrap().device.writes.is_empty());
}

fn alternate(setting: u8) -> Vec<u8> {
    packet(&[
        DEVICE_REQUEST,
        0,
        0x105,
        24,
        0x10018,
        1,
        1,
        0x2000c,
        u32::from(setting) << 8,
        0,
        0,
    ])
}
fn streaming() -> (Client<Mock>, u32, u32) {
    let mut c = ready();
    c.receive(12, &packet(&[DEVICE_REQUEST, 0, 0x101, 1, 9]))
        .unwrap();
    let (old_in, _) = select(&mut c);
    let reply = c.receive(12, &alternate(1)).unwrap().remove(0);
    let word = |n| u32::from_le_bytes(reply[n..n + 4].try_into().unwrap());
    assert_eq!(word(24), 0);
    assert_eq!(word(48), 1);
    assert_eq!(word(68), 1);
    assert_ne!(old_in, word(52));
    (c, word(52), word(72))
}
#[test]
fn isochronous_in_preserves_offsets_and_only_packs_successful_data() {
    let (mut c, input, _) = streaming();
    let req = isoch(true, 19, input, &[0, 5, 12], 20);
    let mut expected = packet(&[
        0x40000009, 42, 0x101, 19, 56, 56, 0, 73, 3, 1, 0, 3, 0, 5, 0, 0xc0000004, 12, 6, 0, 0, 9,
    ]);
    expected.extend([0, 1, 2, 12, 13, 14, 15, 16, 17]);
    assert_eq!(c.receive(12, &req).unwrap(), [expected]);
    c.slots.get_mut(&0).unwrap().device.fail_iso = true;
    let reply = c.receive(12, &req).unwrap().remove(0);
    assert_eq!(&reply[24..40], &packet(&[0xc0000b00, 73, 3, 3]));
    assert_eq!(&reply[8..12], &0x102u32.to_le_bytes());
    assert_eq!(reply.len(), 84);
    c.slots.get_mut(&0).unwrap().device.fail_iso = false;
    c.slots.get_mut(&0).unwrap().device.overrun = true;
    assert!(c.receive(12, &req).is_err());
}
#[test]
fn isochronous_out_honors_no_ack_and_alternate_lifetime() {
    let (mut c, _, output) = streaming();
    let req = isoch(false, 19, output, &[0, 4], 10);
    let expected = packet(&[
        0x40000009, 42, 0x102, 19, 44, 44, 0, 73, 2, 0, 0, 0, 0, 4, 0, 0, 0, 10,
    ]);
    assert_eq!(c.receive(12, &req).unwrap(), [expected]);
    let silent = isoch(false, 0x80000013, output, &[0, 4], 10);
    assert!(c.receive(12, &silent).unwrap().is_empty());
    assert_eq!(
        c.slots.get_mut(&0).unwrap().device.writes,
        (0u8..10).cycle().take(20).collect::<Vec<_>>()
    );
    c.slots.get_mut(&0).unwrap().device.deny_alternate = true;
    let denied = c.receive(12, &alternate(0)).unwrap().remove(0);
    assert_ne!(&denied[24..28], &[0; 4]);
    assert_eq!(c.slots.get_mut(&0).unwrap().device.alternate, 1);
    c.slots.get_mut(&0).unwrap().device.deny_alternate = false;
    c.receive(12, &alternate(0)).unwrap();
    assert_eq!(c.slots.get_mut(&0).unwrap().device.alternate, 0);
    c.receive(12, &req).unwrap();
    assert_eq!(c.slots.get_mut(&0).unwrap().device.writes.len(), 20);
}
#[test]
fn malformed_isochronous_transfers_never_touch_the_device() {
    let (mut c, input, output) = streaming();
    for offsets in [&[][..], &[1, 7], &[0, 10], &[0, 7, 4], &[0, u32::MAX]] {
        let req = isoch(false, 1, output, offsets, 12);
        c.receive(12, &req).unwrap();
    }
    let req = isoch(false, 1, output, &[0, 8], 16);
    for n in 0..req.len() {
        c.receive(12, &req[..n]).unwrap();
    }
    c.receive(12, &isoch(false, 1, input, &[0, 8], 16)).unwrap();
    assert!(
        c.receive(12, &isoch(true, 0x80000000, input, &[0, 8], 16))
            .unwrap()
            .is_empty()
    );
    let mut scheduled = req;
    scheduled[28] = 0;
    c.receive(12, &scheduled).unwrap();
    assert!(c.slots.get_mut(&0).unwrap().device.writes.is_empty());
}

#[test]
fn device_advertises_no_ack_only_if_it_can_convey_isochronous_data() {
    let mut desc = Mock::default().attach().unwrap();
    assert!(
        desc.announce(DEVICE)
            .unwrap()
            .ends_with(&10u32.to_le_bytes())
    );
    for ep in &mut desc.interfaces[1].endpoints {
        ep.packet = 0;
    }
    assert!(desc.announce(DEVICE).unwrap().ends_with(&[0; 4]));
    desc.interfaces.truncate(1);
    assert!(desc.announce(DEVICE).unwrap().ends_with(&[0; 4]));
}

#[test]
fn alternate_setting_requires_one_default_and_unique_endpoints() {
    let mut desc = Mock::default().attach().unwrap();
    desc.interfaces[1].number = 1;
    assert!(desc.announce(DEVICE).is_none());
    desc.interfaces[1].number = 0;
    desc.interfaces[1].alternate = 0;
    assert!(desc.announce(DEVICE).is_none());
    desc.interfaces[1].alternate = 1;
    desc.interfaces[1].endpoints[0].address = 2;
    assert!(desc.announce(DEVICE).is_none());
    desc.interfaces[1].endpoints[0].address = 0;
    assert!(desc.announce(DEVICE).is_none());
}

#[test]
fn every_usb_device_gets_a_distinct_dvc_interface_and_release_lifetime() {
    let mut client = Client::multiple(vec![Mock::default(), Mock::default()]).unwrap();
    client.open(1).unwrap();
    exchange(&mut client, 1);
    let replies = client.receive(1, &hello()).unwrap();
    assert_eq!(
        replies
            .iter()
            .filter(|p| **p == packet(&[SINK, 0, 0x100]))
            .count(),
        2
    );
    client.open(2).unwrap();
    client.open(3).unwrap();
    exchange(&mut client, 3);
    exchange(&mut client, 2);
    assert!(client.open(4).is_err());
    let second = client.receive(3, &hello()).unwrap();
    let first = client.receive(2, &hello()).unwrap();
    assert!(first[2].starts_with(&packet(&[SINK, 0, 0x101, 1, 4])));
    assert!(second[2].starts_with(&packet(&[SINK, 0, 0x101, 1, 5])));
    let text = |interface| packet(&[PROXY | interface, 17, 0x104, 0, 0]);
    assert!(client.receive(3, &text(4)).unwrap().is_empty());
    assert!(client.receive(2, &text(5)).unwrap().is_empty());
    assert!(client.receive(3, &text(5)).unwrap()[0].starts_with(&packet(&[STUB | 5, 17])));
    client.close(2);
    assert!(client.receive(2, &text(4)).is_err());
    assert!(!client.receive(3, &text(5)).unwrap().is_empty());
    client.close(1);
    assert!(client.receive(3, &text(5)).is_err());
    assert!(Client::multiple(Vec::<Mock>::new()).is_err());
}

#[test]
fn combined_devices_can_register_independent_dvc_instances() {
    let client = crate::ClientConfig {
        dynamic_channels: vec![CHANNEL_NAME.into(); 48],
        ..Default::default()
    };
    assert!(client.validate().is_ok());
}

#[test]
fn hotplug_requires_a_new_channel_and_never_reuses_an_old_handle() {
    let mut client = ready();
    assert_eq!(client.remove(0), Some(12));
    assert!(client.receive(12, &hello()).is_err());
    assert_eq!(
        client.insert(0, Mock::default()).unwrap(),
        Some((11, packet(&[SINK, 0, 0x100])))
    );
    client.open(13).unwrap();
    exchange(&mut client, 13);
    assert!(client.receive(13, &hello()).is_ok());
    assert_eq!(client.remove(0), Some(13));
    assert_eq!(client.remove(0), None);
    client.insert(7, Mock::default()).unwrap();
    assert_eq!(client.remove(7), None);
    assert!(client.open(14).is_err());
    client.insert(3, Mock::default()).unwrap();
    client.open(15).unwrap();
    exchange(&mut client, 15);
    let replies = client.receive(15, &hello()).unwrap();
    assert!(replies[2].starts_with(&packet(&[SINK, 0, 0x101, 1, 7])));
}

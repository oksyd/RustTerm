use super::*;
use smoltcp::{
    phy::ChecksumCapabilities,
    wire::{
        IpProtocol, Ipv4Packet, Ipv4Repr, TcpControl, TcpPacket, TcpRepr, TcpSeqNumber, UdpPacket,
        UdpRepr,
    },
};
use std::{net::Ipv4Addr, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};

const LOCAL: Ipv4Addr = Ipv4Addr::new(10, 0, 0, 2);
const TARGET: Ipv4Addr = Ipv4Addr::new(10, 0, 1, 1);
const DNS: Ipv4Addr = Ipv4Addr::new(10, 0, 0, 53);

fn lease() -> crate::Lease {
    crate::Lease {
        routes: Default::default(),
        address: LOCAL,
        mtu: 1400,
        dns: vec![DNS],
        keepalive: None,
        dpd: None,
    }
}

async fn open(io: DuplexStream, config: crate::Lease, host: &str, port: u16) -> io::Result<Stream> {
    Session::start(io, config)?.open_tcp(host, port).await
}

async fn receive_frame(io: &mut (impl AsyncRead + Unpin)) -> (u8, Vec<u8>) {
    let mut header = [0; 8];
    io.read_exact(&mut header).await.unwrap();
    assert_eq!(&header[..4], b"STF\x01");
    let mut payload = vec![0; u16::from_be_bytes([header[4], header[5]]) as usize];
    io.read_exact(&mut payload).await.unwrap();
    (header[6], payload)
}

async fn send_frame(io: &mut (impl AsyncWrite + Unpin), kind: u8, payload: &[u8]) {
    let len = (payload.len() as u16).to_be_bytes();
    io.write_all(&[b'S', b'T', b'F', 1, len[0], len[1], kind, 0])
        .await
        .unwrap();
    io.write_all(payload).await.unwrap();
}

fn ip_reply(protocol: IpProtocol, source: Ipv4Addr, length: usize) -> Vec<u8> {
    let repr = Ipv4Repr {
        src_addr: source,
        dst_addr: LOCAL,
        next_header: protocol,
        payload_len: length,
        hop_limit: 64,
    };
    let mut bytes = vec![0; repr.buffer_len() + length];
    repr.emit(
        &mut Ipv4Packet::new_unchecked(&mut bytes[..]),
        &ChecksumCapabilities::default(),
    );
    bytes
}

fn tcp_reply(
    request: &TcpRepr<'_>,
    seq: TcpSeqNumber,
    control: TcpControl,
    payload: &[u8],
) -> Vec<u8> {
    let reply = TcpRepr {
        src_port: request.dst_port,
        dst_port: request.src_port,
        seq_number: seq,
        ack_number: Some(request.seq_number + request.segment_len()),
        control,
        payload,
        window_scale: None,
        max_seg_size: None,
        sack_permitted: false,
        sack_ranges: [None; 3],
        timestamp: None,
        window_len: 65535,
    };
    let mut response = ip_reply(IpProtocol::Tcp, TARGET, reply.buffer_len());
    let mut packet = Ipv4Packet::new_unchecked(&mut response[..]);
    reply.emit(
        &mut TcpPacket::new_unchecked(packet.payload_mut()),
        &TARGET.into(),
        &LOCAL.into(),
        &ChecksumCapabilities::default(),
    );
    response
}

fn dns_answer(query: &UdpPacket<&[u8]>) -> Vec<u8> {
    assert_eq!(query.dst_port(), 53);
    let mut dns = query.payload().to_owned();
    dns[2..4].copy_from_slice(&0x8180u16.to_be_bytes());
    dns[6..8].copy_from_slice(&1u16.to_be_bytes());
    dns.extend_from_slice(&[0xc0, 12, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4]);
    dns.extend_from_slice(&TARGET.octets());
    let reply = UdpRepr {
        src_port: 53,
        dst_port: query.src_port(),
    };
    let mut response = ip_reply(IpProtocol::Udp, DNS, reply.header_len() + dns.len());
    let mut packet = Ipv4Packet::new_unchecked(&mut response[..]);
    reply.emit(
        &mut UdpPacket::new_unchecked(packet.payload_mut()),
        &DNS.into(),
        &LOCAL.into(),
        dns.len(),
        |buf| buf.copy_from_slice(&dns),
        &ChecksumCapabilities::default(),
    );
    response
}

pub(crate) async fn serve_peer(mut wire: impl AsyncRead + AsyncWrite + Unpin, port: u16) {
    let checks = ChecksumCapabilities::default();
    let mut seq = TcpSeqNumber(100);
    let mut received = Vec::new();
    loop {
        let (kind, payload) = receive_frame(&mut wire).await;
        assert_eq!(kind, 0);
        let ip = Ipv4Packet::new_checked(payload.as_slice()).unwrap();
        assert_eq!(ip.src_addr(), LOCAL);
        assert_eq!(ip.dst_addr(), TARGET);
        let tcp = TcpPacket::new_checked(ip.payload()).unwrap();
        let repr = TcpRepr::parse(&tcp, &LOCAL.into(), &TARGET.into(), &checks).unwrap();
        assert_eq!(repr.dst_port, port);
        received.extend_from_slice(repr.payload);
        let control = repr.control;
        let reply_data = if control == TcpControl::Fin {
            &b"remote reply"[..]
        } else {
            &[]
        };
        let response = tcp_reply(
            &repr,
            seq,
            match control {
                TcpControl::Syn | TcpControl::Fin => control,
                _ => TcpControl::None,
            },
            reply_data,
        );
        seq += reply_data.len() + usize::from(matches!(control, TcpControl::Syn | TcpControl::Fin));
        send_frame(&mut wire, 0, &response).await;
        if control == TcpControl::Fin {
            assert_eq!(received.as_slice(), b"ssh request");
            // Keep the VPN alive until the client explicitly releases the stream.
            let mut remaining = Vec::new();
            if let Err(error) = wire.read_to_end(&mut remaining).await {
                assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
            }
            return;
        }
    }
}

#[tokio::test]
async fn ip_stream_carries_tcp_and_preserves_half_close() {
    tokio::time::timeout(Duration::from_secs(3), async {
        let (io, peer) = tokio::io::duplex(4096);
        let server = tokio::spawn(serve_peer(peer, 22));
        let mut stream = open(io, lease(), "10.0.1.1", 22).await.unwrap();
        stream.write_all(b"ssh request").await.unwrap();
        stream.shutdown().await.unwrap();
        let mut reply = Vec::new();
        stream.read_to_end(&mut reply).await.unwrap();
        assert_eq!(reply, b"remote reply");
        drop(stream);
        server.await.unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn internal_names_are_queried_inside_cstp_and_cancel_drops_the_tunnel() {
    tokio::time::timeout(Duration::from_secs(3), async {
        let (io, mut peer) = tokio::io::duplex(4096);
        let dial = tokio::spawn(open(io, lease(), "internal.invalid", 3389));
        let (kind, payload) = receive_frame(&mut peer).await;
        assert_eq!(kind, 0);
        let ip = Ipv4Packet::new_checked(payload.as_slice()).unwrap();
        assert_eq!(ip.dst_addr(), DNS);
        let udp = UdpPacket::new_checked(ip.payload()).unwrap();
        assert_eq!(udp.dst_port(), 53);
        assert!(
            udp.payload()
                .windows(18)
                .any(|w| w == b"\x08internal\x07invalid\x00")
        );
        send_frame(&mut peer, 3, b"").await;
        assert_eq!(receive_frame(&mut peer).await, (4, vec![]));
        dial.abort();
        assert!(dial.await.is_err());
        let (kind, reason) = receive_frame(&mut peer).await;
        assert_eq!(kind, 5);
        assert_eq!(reason.first(), Some(&0xb0));
        assert_eq!(peer.read(&mut [0; 1]).await.unwrap(), 0);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn hostnames_require_a_vpn_resolver() {
    let (io, _peer) = tokio::io::duplex(64);
    let mut config = lease();
    config.dns.clear();
    let err = open(io, config, "localhost", 22).await.err().unwrap();
    assert_eq!(err.kind(), io::ErrorKind::NotFound);
}

#[tokio::test(start_paused = true)]
async fn concurrent_streams_share_one_tunnel_and_idle_streams_survive() {
    let (io, mut peer) = tokio::io::duplex(4096);
    let session = Session::start(io, lease()).unwrap();
    let client = session.clone();
    let dial = tokio::spawn(async move {
        tokio::try_join!(
            client.open_tcp("db.internal", 22),
            client.open_tcp("10.0.1.1", 3389)
        )
    });
    let mut clients = BTreeSet::new();
    while clients.len() < 2 {
        let (kind, payload) = receive_frame(&mut peer).await;
        assert_eq!(kind, 0);
        let ip = Ipv4Packet::new_checked(payload.as_slice()).unwrap();
        if ip.next_header() == IpProtocol::Udp {
            assert_eq!(ip.dst_addr(), DNS);
            send_frame(
                &mut peer,
                0,
                &dns_answer(&UdpPacket::new_checked(ip.payload()).unwrap()),
            )
            .await;
        } else {
            assert_eq!(ip.dst_addr(), TARGET);
            let tcp = TcpPacket::new_checked(ip.payload()).unwrap();
            let req = TcpRepr::parse(
                &tcp,
                &LOCAL.into(),
                &TARGET.into(),
                &ChecksumCapabilities::default(),
            )
            .unwrap();
            if req.control == TcpControl::Syn {
                assert!(clients.insert(req.src_port));
                send_frame(
                    &mut peer,
                    0,
                    &tcp_reply(&req, TcpSeqNumber(100), TcpControl::Syn, &[]),
                )
                .await;
            }
        }
    }
    let (first, mut second) = dial.await.unwrap().unwrap();
    drop(first);
    tokio::time::advance(Duration::from_secs(300)).await;
    tokio::task::yield_now().await;
    second.write_all(b"after idle").await.unwrap();
    loop {
        let (_, bytes) = receive_frame(&mut peer).await;
        let ip = Ipv4Packet::new_checked(bytes.as_slice()).unwrap();
        let tcp = TcpPacket::new_checked(ip.payload()).unwrap();
        let req = TcpRepr::parse(
            &tcp,
            &LOCAL.into(),
            &TARGET.into(),
            &ChecksumCapabilities::default(),
        )
        .unwrap();
        if req.dst_port == 3389 && req.payload == b"after idle" {
            send_frame(
                &mut peer,
                0,
                &tcp_reply(&req, TcpSeqNumber(101), TcpControl::Rst, &[]),
            )
            .await;
            break;
        }
    }
    let err = second.read_u8().await.unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::ConnectionReset);
    assert!(!session.is_closed());
    drop(second);
    drop(session);
    peer.read_to_end(&mut Vec::new()).await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn sends_keepalive_and_fails_pending_connects_on_dead_peer() {
    let (io, mut peer) = tokio::io::duplex(4096);
    let mut config = lease();
    config.keepalive = Some(Duration::from_secs(5));
    config.dpd = Some(Duration::from_secs(10));
    let session = Session::start(io, config).unwrap();
    assert_eq!(receive_frame(&mut peer).await, (7, Vec::new()));
    assert_eq!(receive_frame(&mut peer).await, (3, Vec::new()));
    let error = session.open_tcp("10.0.1.1", 22).await.err().unwrap();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    assert!(session.is_closed());
}

#[tokio::test]
async fn cancelling_repeated_dials_releases_every_socket_on_a_shared_session() {
    tokio::time::timeout(Duration::from_secs(5), async {
        let (io, mut peer) = tokio::io::duplex(4096);
        let session = Session::start(io, lease()).unwrap();
        for _ in 0..(MAX_SOCKETS + 1) {
            let mut dial = Box::pin(session.open_tcp("10.0.1.1", 22));
            let (kind, data) = tokio::select! {
                result = &mut dial => panic!("unexpected connect result: {:?}", result.err()),
                frame = receive_frame(&mut peer) => frame,
            };
            assert_eq!(kind, 0);
            let ip = Ipv4Packet::new_checked(data.as_slice()).unwrap();
            let syn = TcpPacket::new_checked(ip.payload()).unwrap();
            assert!(syn.syn());
            drop(dial);
            let (kind, data) = receive_frame(&mut peer).await;
            assert_eq!(kind, 0);
            let ip = Ipv4Packet::new_checked(data.as_slice()).unwrap();
            let rst = TcpPacket::new_checked(ip.payload()).unwrap();
            assert!(rst.rst());
            assert_eq!(rst.src_port(), syn.src_port());
        }
        assert!(!session.is_closed());
    })
    .await
    .unwrap()
}

#[tokio::test(start_paused = true)]
async fn partial_wire_records_survive_heartbeat_wakeups() {
    let (io, mut peer) = tokio::io::duplex(4096);
    let mut config = lease();
    config.keepalive = Some(Duration::from_secs(1));
    let session = Session::start(io, config).unwrap();
    peer.write_all(b"STF").await.unwrap();
    assert_eq!(receive_frame(&mut peer).await, (7, vec![]));
    peer.write_all(b"\x01\x00\x01\x03\x00x").await.unwrap();
    assert_eq!(receive_frame(&mut peer).await, (4, vec![b'x']));
    drop(session);
}

#[tokio::test(start_paused = true)]
async fn last_handle_releases_a_stalled_gateway_writer_within_one_second() {
    let (io, mut peer) = tokio::io::duplex(1);
    let session = Session::start(io, lease()).unwrap();
    let worker = session.0.worker.abort_handle();
    drop(session);
    tokio::task::yield_now().await;
    tokio::time::advance(Duration::from_secs(1)).await;
    tokio::task::yield_now().await;
    assert!(worker.is_finished());
    let mut partial = Vec::new();
    peer.read_to_end(&mut partial).await.unwrap();
    assert_eq!(partial, b"S");
}

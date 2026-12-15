use super::super::{Arc, Datagram, Route};
use super::*;
use crate::rdp::tls;
use rtc_dtls::{config::ConfigBuilder, crypto::Certificate, crypto_provider};
use rustrdp::udp::Mode;

fn permission(port: u16) -> rustrdp::gateway::udp::Authorization {
    let (mut opening, _) = rustrdp::gateway::Opening::start("desk.example", 3390).unwrap();
    opening.enable_udp();
    let mut channel = vec![0, 0, 0, 0, 6, 0, 0, 0];
    channel.extend(port.to_le_bytes());
    channel.extend([3, 0, 9, 8, 7]);
    for (kind, data) in [
        (2, vec![0, 0, 0, 0, 1, 0, 0, 0, 0, 0]),
        (5, vec![0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 32, 0, 0, 0]),
        (7, vec![0; 8]),
        (9, channel),
    ] {
        let mut packet = vec![kind, 0, 0, 0, 8 + data.len() as u8, 0, 0, 0];
        packet.extend(data);
        opening.accept(&packet).unwrap();
    }
    opening.take_udp().unwrap()
}

#[tokio::test]
async fn gateway_datagrams_require_the_https_certificate_and_retry_the_cookie() {
    let provider = crypto_provider::default_provider().unwrap();
    let cert =
        Certificate::generate_self_signed(vec!["localhost".into()], provider.crypto()).unwrap();
    let pin = tls::fingerprint(cert.certificate[0].as_ref());
    let config = Arc::new(
        ConfigBuilder::default()
            .with_crypto_provider(provider)
            .with_certificates(vec![cert])
            .build(false, None)
            .unwrap(),
    );
    for valid in [false, true] {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = socket.local_addr().unwrap();
        let route = Route::Gateway(Arc::new(GatewayUdp::new(
            SocketAddr::new(addr.ip(), 443),
            "localhost".into(),
            if valid {
                pin.clone()
            } else {
                "different".into()
            },
            3390,
            permission(addr.port()),
        )));
        let server = async {
            let mut endpoint = Endpoint::new(
                addr,
                rtc_shared::TransportProtocol::UDP,
                Some(config.clone()),
            );
            let mut buf = [0; 4096];
            let mut requests = 0;
            loop {
                let (n, peer) = socket.recv_from(&mut buf).await.unwrap();
                let now = std::time::Instant::now();
                let events = endpoint
                    .read(now, peer, None, BytesMut::from(&buf[..n]))
                    .unwrap();
                let mut done = false;
                for event in events {
                    if let EndpointEvent::ApplicationData(bytes) = event {
                        assert!(valid);
                        if bytes[0] == 5 {
                            assert_eq!(&bytes[14..18], &[62, 13, 3, 0]);
                            assert_eq!(&bytes[30..33], &[9, 8, 7]);
                            requests += 1;
                            if requests == 2 {
                                endpoint
                                    .write(
                                        now,
                                        peer,
                                        &[2, 0, 12, 0, 208, 4, 208, 4, 10, 0, 0, 0, 0, 0, 0, 0],
                                    )
                                    .unwrap();
                            }
                        } else {
                            assert_eq!(&bytes[..], &[3, 0, 3, 0, 65, 66, 67]);
                            endpoint.write(now, peer, &[3, 0, 2, 0, 79, 75]).unwrap();
                            done = true;
                        }
                    }
                }
                while let Some(p) = endpoint.poll_transmit() {
                    socket.send_to(&p.message, peer).await.unwrap();
                }
                if done {
                    return;
                }
            }
        };
        let client = async {
            let result = Datagram::connect(
                route,
                Config {
                    initial_sequence: 42,
                    mode: Mode::Reliable,
                    cookie_hash: Some([7; 32]),
                },
            )
            .await;
            if !valid {
                assert!(result.is_err());
                return;
            }
            let (mut socket, connection) = result.unwrap();
            assert!(connection.is_established());
            socket.send(b"ABC").await.unwrap();
            let mut buf = [0; 32];
            let n = socket.recv(&mut buf).await.unwrap();
            assert_eq!(&buf[..n], b"OK");
        };
        tokio::time::timeout(Duration::from_secs(3), async {
            if valid {
                tokio::join!(server, client);
            } else {
                tokio::select! {_ = server=>panic!(), _ = client=>{}}
            }
        })
        .await
        .unwrap();
    }
}

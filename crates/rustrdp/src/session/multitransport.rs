use super::{Event, GraphicsFrame, Session, State};
use crate::{
    Error, Result,
    connection::Message,
    multitransport::{self, TransportProtocol, TunnelPdu},
    wire,
};

impl Session {
    pub(crate) fn initialize_multitransport(&mut self) -> Result<()> {
        for protocol in [TransportProtocol::Reliable, TransportProtocol::Lossy] {
            if self.multitransport.ready(protocol) {
                self.channels.tunnel_ready(
                    protocol,
                    self.info.multitransport_flags & multitransport::SOFT_SYNC != 0,
                )?;
            }
        }
        Ok(())
    }

    pub(super) fn receive_message_channel(&mut self, data: &[u8]) -> Result<Vec<Event>> {
        match self.message_channel.receive(data)? {
            Message::Multitransport(data) => {
                let request = self
                    .multitransport
                    .request(data, self.info.multitransport_flags)?;
                Ok(vec![Event::MultitransportRequest(request)])
            }
            Message::Response(data) => {
                let channel = self
                    .info
                    .message_channel_id
                    .ok_or(Error::Invalid("missing message channel"))?;
                Ok(vec![Event::Send(wire::mcs_send_data(
                    self.info.user_id,
                    channel,
                    &data,
                )?)])
            }
            Message::Accepted => Ok(Vec::new()),
        }
    }

    /// Reports the result of establishing and authenticating a requested tunnel.
    ///
    /// Pass zero only after a successful encrypted Tunnel Create Response.
    /// Failure HRESULTs leave all existing TCP channels available.
    pub fn complete_multitransport(&mut self, request_id: u32, status: u32) -> Result<Vec<Event>> {
        if matches!(self.state, State::Closed) {
            return Err(Error::Invalid("closed session"));
        }
        let channel = self
            .info
            .message_channel_id
            .ok_or(Error::Invalid("missing message channel"))?;
        let request = self.multitransport.complete(request_id, status)?;
        if status & 0x8000_0000 == 0 {
            self.channels.tunnel_ready(
                request.protocol,
                self.info.multitransport_flags & multitransport::SOFT_SYNC != 0,
            )?;
        }
        Ok(vec![Event::Send(wire::mcs_send_data(
            self.info.user_id,
            channel,
            &request.response(status),
        )?)])
    }

    /// Processes a decrypted tunnel PDU, exposing completed graphics frames.
    ///
    /// The host must authenticate the tunnel against the primary connection's
    /// certificate before calling this method. Errors terminate this session.
    pub fn process_tunnel_with_frames(
        &mut self,
        protocol: TransportProtocol,
        packet: &[u8],
        mut on_frame: impl FnMut(GraphicsFrame<'_>),
    ) -> Result<Vec<Event>> {
        self.viewport_submission = None;
        let result = (|| {
            if !self.multitransport.ready(protocol) || matches!(self.state, State::Closed) {
                return Err(Error::Invalid("unestablished multitransport tunnel"));
            }
            let TunnelPdu::Data { payload, .. } = multitransport::decode_pdu(packet)? else {
                return Err(Error::Invalid("unexpected tunnel create response"));
            };
            if payload.is_empty() {
                return Ok(Vec::new());
            }
            if !self.channels.tunnel_active(protocol) {
                self.multitransport.buffered_bytes = self
                    .multitransport
                    .buffered_bytes
                    .checked_add(payload.len())
                    .filter(|bytes| *bytes <= self.config.limits.max_channel_message)
                    .ok_or(Error::Backpressure)?;
                if self.multitransport.buffered.len() >= 4096 {
                    return Err(Error::Backpressure);
                }
                self.multitransport
                    .buffered
                    .push_back((protocol, payload.to_vec()));
                return Ok(Vec::new());
            }
            let actions = self.channels.receive_tunnel(protocol, payload)?;
            let mut events = Vec::new();
            self.channel_events_with_frames(actions, &mut events, &mut Some(&mut on_frame))?;
            self.sync_touch_readiness(&mut events)?;
            Ok(events)
        })();
        if result.is_err() {
            self.input.close();
            self.state = State::Closed;
            self.graphics.cancel_frame();
            self.frame_acknowledgements.reset(false);
        }
        result
    }

    pub(super) fn flush_multitransport(
        &mut self,
        events: &mut Vec<Event>,
        on_frame: &mut Option<&mut super::FrameCallback<'_>>,
    ) -> Result<()> {
        let count = self.multitransport.buffered.len();
        for _ in 0..count {
            let Some((protocol, bytes)) = self.multitransport.buffered.pop_front() else {
                break;
            };
            if !self.channels.tunnel_active(protocol) {
                self.multitransport.buffered.push_back((protocol, bytes));
                continue;
            }
            self.multitransport.buffered_bytes -= bytes.len();
            let actions = self.channels.receive_tunnel(protocol, &bytes)?;
            self.channel_events_with_frames(actions, events, on_frame)?;
            self.sync_touch_readiness(events)?;
        }
        Ok(())
    }

    /// Closes a transport which failed after, or while, being established.
    ///
    /// After channel migration, losing a tunnel is terminal: silently moving
    /// back to TCP would lose or duplicate unacknowledged channel messages.
    pub fn close_multitransport(&mut self, protocol: TransportProtocol) -> Result<Vec<Event>> {
        self.multitransport.close(protocol);
        if self.channels.tunnel_closed(protocol)? {
            self.input.close();
            self.state = State::Closed;
            return Err(Error::Invalid(
                "multitransport closed after channel migration",
            ));
        }
        Ok(Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::tests::{channel_packet, session};

    fn session_with_reliable_tunnel() -> Session {
        let base = session();
        let mut info = base.info;
        info.channels.push(crate::Channel {
            id: 1004,
            name: "drdynvc".into(),
        });
        info.message_channel_id = Some(1005);
        info.multitransport_flags = multitransport::CLIENT_FLAGS;
        info.suppress_output_supported = true;
        let mut session = Session::new(base.config, info).unwrap();
        let mut request = [0; 28];
        request[0] = 2; // SEC_TRANSPORT_REQ
        request[4] = 5; // RequestId
        request[8] = 1; // UDP-R
        session.receive_message_channel(&request).unwrap();
        session.complete_multitransport(5, 0).unwrap();
        session.process(&channel_packet(b"\x50\0\x01\0")).unwrap();
        session
    }

    fn flow_control(flags: u8) -> Vec<u8> {
        let mut packet = wire::mcs_send_data(1002, 1004, &[0, 0, 0, 0, flags, 0, 0, 0]).unwrap();
        packet[7] = 0x68;
        packet
    }

    #[test]
    fn soft_sync_flushes_early_udp_data_only_after_the_tcp_response() {
        let mut session = session_with_reliable_tunnel();
        session
            .process(&channel_packet(b"\x10\x01OPTIONAL\0"))
            .unwrap();
        session.process(&channel_packet(b"\x10\x02ECHO\0")).unwrap();
        let udp = TransportProtocol::Reliable;
        let echo = b"\x30\x02payload";
        let packet = multitransport::data_pdu(echo).unwrap();
        assert!(
            session
                .process_tunnel_with_frames(udp, &packet, |_| {})
                .unwrap()
                .is_empty()
        );
        let sync = [
            0x80, 0, 22, 0, 0, 0, 3, 0, 1, 0, 1, 0, 0, 0, 2, 0, 1, 0, 0, 0, 2, 0, 0, 0,
        ];
        let events = session.process(&channel_packet(&sync)).unwrap();
        assert!(matches!(events.as_slice(), [
            Event::MultitransportSynchronized { packets },
            Event::SendTunnel { protocol, payloads }
        ] if packets.len() == 1 && *protocol == udp && payloads == &[echo]));
        assert!(session.is_active());
    }

    #[test]
    fn a_deferred_viewport_follows_its_final_packet_on_the_reliable_tunnel() {
        let mut session = session_with_reliable_tunnel();
        session
            .process(&channel_packet(
                b"\x10\x02Microsoft::Windows::RDS::DisplayControl\0",
            ))
            .unwrap();
        let sync = [
            0x80, 0, 22, 0, 0, 0, 3, 0, 1, 0, 1, 0, 0, 0, 2, 0, 1, 0, 0, 0, 2, 0, 0, 0,
        ];
        session.process(&channel_packet(&sync)).unwrap();
        assert!(session.set_viewport(1920, 1080, 150).unwrap().is_empty());
        assert!(session.take_viewport_submission().is_none());
        let mut caps = vec![0x30, 2];
        for field in [5_u32, 20, 1, 3840, 2160] {
            caps.extend(field.to_le_bytes());
        }
        let events = session
            .process_tunnel_with_frames(
                TransportProtocol::Reliable,
                &multitransport::data_pdu(&caps).unwrap(),
                |_| {},
            )
            .unwrap();
        let (index, target) = session.take_viewport_submission().unwrap();
        assert!(matches!(events.get(index), Some(
            Event::SendTunnel { protocol: TransportProtocol::Reliable, payloads }
        ) if !payloads.is_empty()));
        assert_eq!(
            (target.width, target.height, target.scale),
            (1920, 1080, 150)
        );
        assert!(session.take_viewport_submission().is_none());
        // Suspending static-channel writes does not delay a tunneled PDU.
        session.process(&flow_control(0x20)).unwrap();
        assert!(matches!(
            session.set_viewport(1280, 720, 100).unwrap().as_slice(),
            [Event::SendTunnel { .. }]
        ));
        assert_eq!(
            session.take_viewport_submission(),
            Some((0, crate::Monitor::primary(1280, 720)))
        );
        session.process(&flow_control(0x40)).unwrap();
        assert!(session.take_viewport_submission().is_none());
    }

    #[test]
    fn hiding_and_restoring_the_desktop_preserves_mixed_channel_transports() {
        let mut session = session_with_reliable_tunnel();
        session.process(&channel_packet(b"\x10\x02ECHO\0")).unwrap();
        let sync = [0x80, 0, 8, 0, 0, 0, 1, 0, 1, 0];
        session.process(&channel_packet(&sync)).unwrap();
        assert!(session.set_display_updates(false).unwrap().is_some());
        let display = b"\x10\x03Microsoft::Windows::RDS::DisplayControl\0";
        session.process(&channel_packet(display)).unwrap();
        let mut caps = vec![0x30, 3];
        for value in [5_u32, 20, 1, 3840, 2160] {
            caps.extend(value.to_le_bytes());
        }
        session.process(&channel_packet(&caps)).unwrap();
        assert!(session.display_control_ready());
        assert!(session.set_display_updates(true).unwrap().is_some());
        assert!(matches!(
            session.set_viewport(1920, 1080, 100).unwrap().as_slice(),
            [Event::Send(_)]
        ));
        assert_eq!(
            session.take_viewport_submission(),
            Some((0, crate::Monitor::primary(1920, 1080)))
        );
        session.process(&flow_control(0x20)).unwrap();
        for (width, height) in [(1280, 720), (1600, 900), (1280, 720)] {
            assert!(session.set_viewport(width, height, 100).unwrap().is_empty());
            assert!(session.take_viewport_submission().is_none());
        }
        assert!(matches!(
            session.process(&flow_control(0x40)).unwrap().as_slice(),
            [Event::Send(_), Event::Send(_), Event::Send(_)]
        ));
        assert_eq!(
            session.take_viewport_submission(),
            Some((2, crate::Monitor::primary(1280, 720)))
        );
        let echo = b"\x30\x02after-resume";
        let packet = multitransport::data_pdu(echo).unwrap();
        let udp = TransportProtocol::Reliable;
        let events = session
            .process_tunnel_with_frames(udp, &packet, |_| {})
            .unwrap();
        assert!(matches!(events.as_slice(),
            [Event::SendTunnel { protocol, payloads }]
                if *protocol == udp && payloads == &[echo]));
    }
}

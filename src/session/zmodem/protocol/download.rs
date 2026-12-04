use super::*;

#[derive(Default)]
pub(super) struct Download {
    file: Option<ReceivingFile>,
    body: Option<(Body, Encoding)>,
    offered: bool,
}

enum Body {
    SenderInit,
    Metadata,
    Payload,
}

struct ReceivingFile {
    name: Vec<u8>,
    size: Option<u32>,
    offset: u32,
}

impl Download {
    pub(super) fn packet_encoding(&self) -> Option<Encoding> {
        self.body.as_ref().map(|(_, encoding)| *encoding)
    }

    pub(super) fn header(
        &mut self,
        header: Header,
        actions: &mut VecDeque<Action>,
    ) -> Result<Transition> {
        match header.kind {
            ZRQINIT => actions.push_back(receiver_init()),
            ZSINIT | ZFILE => {
                let body = if header.kind == ZSINIT {
                    Body::SenderInit
                } else {
                    Body::Metadata
                };
                self.body = Some((body, header.encoding));
                return Ok(Transition::Ignore);
            }
            ZDATA => {
                if self
                    .file
                    .as_ref()
                    .is_none_or(|file| file.offset != header.position)
                {
                    return Ok(Transition::Retry);
                }
                self.body = Some((Body::Payload, header.encoding));
                return Ok(Transition::Ignore);
            }
            ZEOF => {
                if let Some(file) = &self.file {
                    if file.offset != header.position {
                        return Ok(Transition::Retry);
                    }
                    ensure!(
                        file.size.is_none_or(|size| size == file.offset),
                        tr(key::TERMINAL_ZMODEM_INCOMPLETE_FILE)
                    );
                    self.file = None;
                    actions.push_back(Action::EndFile);
                }
                actions.push_back(receiver_init());
            }
            ZFIN => {
                ensure!(
                    self.file.is_none(),
                    tr(key::TERMINAL_ZMODEM_INCOMPLETE_FILE)
                );
                actions.push_back(control(ZFIN, 0));
                return Ok(Transition::ReceiveOverAndOut);
            }
            ZNAK => return Ok(Transition::Retry),
            _ => return Ok(Transition::Ignore),
        }
        Ok(Transition::Progress)
    }

    pub(super) fn packet(
        &mut self,
        packet: Packet,
        actions: &mut VecDeque<Action>,
    ) -> Result<Transition> {
        let Some((body, encoding)) = self.body.take() else {
            bail!("Unexpected ZMODEM subpacket");
        };
        match body {
            Body::SenderInit => {
                if packet.end != End::EndAck || packet.data.len() > 32 || !packet.data.contains(&0)
                {
                    return Ok(Transition::Retry);
                }
                // The SSH channel is full duplex; ZRPOS can interrupt the sender
                // directly. Do not write modem-specific attention bytes into a PTY.
                actions.push_back(control(ZACK, 0));
            }
            Body::Metadata => {
                if packet.end != End::EndAck {
                    return Ok(Transition::Retry);
                }
                let Metadata {
                    name,
                    size,
                    modified,
                } = metadata(&packet.data)?;
                if let Some(file) = &self.file {
                    ensure!(
                        file.name == name && file.size == size,
                        tr(key::TERMINAL_ZMODEM_CHANGED_OFFER)
                    );
                    actions.push_back(control(ZRPOS, file.offset));
                } else {
                    actions.push_back(Action::BeginFile {
                        name: name.to_vec(),
                        size,
                        modified,
                    });
                    self.file = Some(ReceivingFile {
                        name: name.to_vec(),
                        size,
                        offset: 0,
                    });
                    self.offered = true;
                }
            }
            Body::Payload => {
                let Some(file) = &mut self.file else {
                    return Ok(Transition::Retry);
                };
                let count = u32::try_from(packet.data.len())?;
                let offset = file.offset.checked_add(count).ok_or_else(|| {
                    anyhow::anyhow!(tr(
                        key::CONNECTIONS_EACH_ZMODEM_FILE_MUST_BE_SMALLER_THAN_4_GIB
                    ))
                })?;
                ensure!(
                    file.size.is_none_or(|size| offset <= size),
                    tr(key::TERMINAL_ZMODEM_SIZE_MISMATCH)
                );
                // This action precedes any ZACK: the driver has to write the
                // verified chunk successfully before acknowledging its offset.
                if !packet.data.is_empty() {
                    actions.push_back(Action::Save(packet.data));
                }
                file.offset = offset;
                if matches!(packet.end, End::Continue | End::ContinueAck) {
                    self.body = Some((Body::Payload, encoding));
                }
                if matches!(packet.end, End::ContinueAck | End::EndAck) {
                    actions.push_back(control(ZACK, offset));
                }
            }
        }
        Ok(Transition::Progress)
    }

    pub(super) fn accept_offer(&mut self) -> Option<Action> {
        std::mem::take(&mut self.offered).then(|| control(ZRPOS, 0))
    }

    pub(super) fn skip(&mut self, actions: &mut VecDeque<Action>) -> Result<()> {
        ensure!(
            std::mem::take(&mut self.offered),
            "No pending ZMODEM file offer"
        );
        self.file = None;
        actions.push_back(control(ZSKIP, 0));
        Ok(())
    }

    pub(super) fn retry(&mut self, actions: &mut VecDeque<Action>) {
        let body = self.body.take();
        let action = if let Some(file) = &self.file {
            control(ZRPOS, file.offset)
        } else if body.is_some() {
            control(ZNAK, 0)
        } else {
            receiver_init()
        };
        actions.push_back(action);
    }
}

fn receiver_init() -> Action {
    let flags = CANFDX | CANOVIO | CANFC32;
    control(ZRINIT, u32::from_le_bytes([0, 0, 0, flags]))
}

struct Metadata<'a> {
    name: &'a [u8],
    size: Option<u32>,
    modified: Option<u32>,
}

fn metadata(data: &[u8]) -> Result<Metadata<'_>> {
    let end = data.iter().position(|&byte| byte == 0).ok_or_else(|| {
        anyhow::anyhow!(tr(key::CONNECTIONS_UNSAFE_OR_UNSUPPORTED_ZMODEM_FILENAME))
    })?;
    let name = &data[..end];
    ensure!(
        !name.is_empty() && name.len() <= 255,
        tr(key::CONNECTIONS_UNSAFE_OR_UNSUPPORTED_ZMODEM_FILENAME)
    );
    let attributes = data[end + 1..]
        .split(|&byte| byte == 0)
        .next()
        .unwrap_or_default();
    let mut fields = attributes
        .split(u8::is_ascii_whitespace)
        .filter(|value| !value.is_empty());
    let size = match fields.next() {
        Some(value) => {
            ensure!(
                value.iter().all(u8::is_ascii_digit),
                tr(key::TERMINAL_ZMODEM_INVALID_SIZE)
            );
            Some(
                std::str::from_utf8(value)
                    .ok()
                    .and_then(|s| s.parse::<u32>().ok())
                    .ok_or_else(|| anyhow::anyhow!(tr(key::TERMINAL_ZMODEM_INVALID_SIZE)))?,
            )
        }
        None => None,
    };
    let modified = fields
        .next()
        .filter(|value| value.iter().all(|byte| matches!(byte, b'0'..=b'7')))
        .and_then(|value| std::str::from_utf8(value).ok())
        .and_then(|value| u32::from_str_radix(value, 8).ok())
        .filter(|&seconds| seconds != 0);
    Ok(Metadata {
        name,
        size,
        modified,
    })
}

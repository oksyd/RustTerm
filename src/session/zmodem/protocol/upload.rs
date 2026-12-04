use super::*;

const PACKET_SIZE: u32 = 1024;

#[derive(Clone, Copy)]
enum Phase {
    Init,
    Offer,
    Checksum { limit: u32, offset: u32, crc: u32 },
    Sending,
    Ack,
    Eof,
    Finish,
}

pub(super) struct Upload {
    files: Vec<Offer>,
    index: usize,
    phase: Phase,
    encoding: Encoding,
    escape: bool,
    window: u32,
    offset: u32,
    frame_start: u32,
    frame_limit: u32,
    // A dead peer must not trigger endless retransmission of the same offset.
    last_restart: Option<(u32, u8)>,
}

impl Upload {
    pub(super) fn new(files: Vec<Offer>) -> Self {
        Self {
            files,
            index: 0,
            phase: Phase::Init,
            encoding: Encoding::Bin16,
            escape: false,
            window: PACKET_SIZE,
            offset: 0,
            frame_start: 0,
            frame_limit: 0,
            last_restart: None,
        }
    }

    fn file(&self) -> Result<&Offer> {
        self.files
            .get(self.index)
            .ok_or_else(|| anyhow::anyhow!("ZMODEM file index is invalid"))
    }

    pub(super) fn header(
        &mut self,
        header: Header,
        actions: &mut VecDeque<Action>,
    ) -> Result<Transition> {
        match (header.kind, self.phase) {
            (ZRINIT, Phase::Init | Phase::Eof) => {
                if matches!(self.phase, Phase::Eof) {
                    actions.push_back(Action::Sent { index: self.index });
                    self.index += 1;
                }
                let [low, high, _, flags] = header.position.to_le_bytes();
                self.encoding = if flags & CANFC32 != 0 {
                    Encoding::Bin32
                } else {
                    Encoding::Bin16
                };
                self.escape = flags & ESCCTL != 0;
                let advertised = u32::from(u16::from_le_bytes([low, high]));
                self.window = match (advertised, flags & (CANFDX | CANOVIO) == (CANFDX | CANOVIO)) {
                    (0, true) => u32::MAX,
                    (0, false) => PACKET_SIZE,
                    (bytes, _) => bytes,
                };
                self.next_offer(actions)?;
            }
            (
                ZSKIP,
                Phase::Offer | Phase::Sending | Phase::Ack | Phase::Eof | Phase::Checksum { .. },
            ) => {
                self.close_frame(actions);
                actions.push_back(Action::Skipped { index: self.index });
                self.index += 1;
                self.next_offer(actions)?;
            }
            (
                ZRPOS,
                Phase::Offer | Phase::Sending | Phase::Ack | Phase::Eof | Phase::Checksum { .. },
            ) => {
                ensure!(
                    header.position <= self.file()?.size,
                    tr(key::TERMINAL_ZMODEM_INVALID_OFFSET)
                );
                let recovery = !matches!(self.phase, Phase::Offer | Phase::Checksum { .. });
                self.close_frame(actions);
                let retries = self
                    .last_restart
                    .filter(|(offset, _)| *offset == header.position)
                    .map_or(0, |(_, count)| count + 1);
                ensure!(retries <= MAX_RETRIES, tr(key::TERMINAL_ZMODEM_RETRY_LIMIT));
                self.last_restart = Some((header.position, retries));
                self.start_frame(header.position, recovery, actions);
            }
            (ZACK, Phase::Ack) if self.offset == header.position => {
                self.start_frame(self.offset, false, actions);
            }
            (ZCRC, Phase::Offer | Phase::Checksum { .. }) => {
                let size = self.file()?.size;
                let limit = if header.position == 0 {
                    size
                } else {
                    header.position.min(size)
                };
                if limit == 0 {
                    actions.push_back(control(ZCRC, wire::crc32(&[])));
                } else {
                    self.phase = Phase::Checksum {
                        limit,
                        offset: 0,
                        crc: u32::MAX,
                    };
                }
            }
            (ZFIN, Phase::Finish) => {
                actions.push_back(Action::Write(b"OO".to_vec()));
                return Ok(Transition::Finished);
            }
            (ZFIN, _) => bail!(tr(key::TERMINAL_ZMODEM_INCOMPLETE_BATCH)),
            (ZNAK, _) => return Ok(Transition::Retry),
            _ => return Ok(Transition::Ignore),
        }
        Ok(Transition::Progress)
    }

    fn next_offer(&mut self, actions: &mut VecDeque<Action>) -> Result<()> {
        self.last_restart = None;
        self.offset = 0;
        if self.index == self.files.len() {
            self.phase = Phase::Finish;
            actions.push_back(control(ZFIN, 0));
        } else {
            self.phase = Phase::Offer;
            self.offer(actions)?;
        }
        Ok(())
    }

    fn offer(&self, actions: &mut VecDeque<Action>) -> Result<()> {
        let file = self.file()?;
        ensure!(
            !file.name.is_empty() && file.name.len() <= 255 && !file.name.contains(&0),
            tr(key::CONNECTIONS_UNSAFE_OR_UNSUPPORTED_ZMODEM_FILENAME)
        );
        let mut metadata = file.name.clone();
        metadata.push(0);
        // Size is decimal; mtime and mode are octal. A regular-file mode explicitly
        // selects binary contents even on receivers configured for text mode.
        metadata.extend_from_slice(
            format!(
                "{} {:o} 100600",
                file.size,
                file.modified.unwrap_or_default()
            )
            .as_bytes(),
        );
        metadata.push(0);
        // ZP2 = ZF1 = ZMPROT, ZP3 = ZF0 = ZCBIN.
        let flags = u32::from_le_bytes([0, 0, 7, 1]);
        let mut bytes = wire::encode_header(ZFILE, flags, self.encoding, self.escape);
        bytes.extend(wire::encode_packet(
            &metadata,
            End::EndAck,
            self.encoding,
            self.escape,
        ));
        actions.push_back(Action::Write(bytes));
        Ok(())
    }

    fn close_frame(&self, actions: &mut VecDeque<Action>) {
        if matches!(self.phase, Phase::Sending) {
            actions.push_back(Action::Write(wire::encode_packet(
                &[],
                End::End,
                self.encoding,
                self.escape,
            )));
        }
    }

    fn start_frame(&mut self, offset: u32, recovering: bool, actions: &mut VecDeque<Action>) {
        self.offset = offset;
        self.frame_start = offset;
        let window = if recovering {
            self.window.min(PACKET_SIZE)
        } else {
            self.window
        };
        self.frame_limit = offset.saturating_add(window);
        self.phase = Phase::Sending;
        actions.push_back(Action::Write(wire::encode_header(
            ZDATA,
            offset,
            self.encoding,
            self.escape,
        )));
    }

    pub(super) fn next_action(&mut self) -> Result<Action> {
        let (offset, limit) = match self.phase {
            Phase::Sending => {
                let size = self.file()?.size;
                if self.offset == size {
                    self.phase = Phase::Eof;
                    let mut bytes = wire::encode_packet(&[], End::End, self.encoding, self.escape);
                    bytes.extend(wire::encode_header(
                        ZEOF,
                        self.offset,
                        self.encoding,
                        self.escape,
                    ));
                    return Ok(Action::Write(bytes));
                }
                (self.offset, size.min(self.frame_limit))
            }
            Phase::Checksum { offset, limit, .. } => (offset, limit),
            _ => return Ok(Action::Wait),
        };
        Ok(Action::Read {
            index: self.index,
            offset,
            len: (limit - offset).min(PACKET_SIZE) as usize,
        })
    }

    pub(super) fn provide(&mut self, data: &[u8], actions: &mut VecDeque<Action>) -> Result<bool> {
        let expected = self.next_action()?;
        ensure!(
            matches!(expected, Action::Read{len,..} if len == data.len()) && !data.is_empty(),
            tr(key::CONNECTIONS_THE_UPLOAD_FILE_CHANGED_DURING_PREPARATION_PLEASE_RETRY)
        );
        let count = u32::try_from(data.len())?;
        if let Phase::Checksum {
            limit,
            ref mut offset,
            ref mut crc,
        } = self.phase
        {
            *crc = wire::update_crc32(*crc, data);
            *offset += count;
            if *offset == limit {
                actions.push_back(control(ZCRC, !*crc));
                self.phase = Phase::Offer;
            }
            return Ok(false);
        }

        self.offset += count;
        let end = if self.offset == self.file()?.size {
            self.phase = Phase::Eof;
            End::End
        } else if self.offset == self.frame_limit {
            self.phase = Phase::Ack;
            End::EndAck
        } else {
            End::Continue
        };
        let mut bytes = wire::encode_packet(data, end, self.encoding, self.escape);
        if end == End::End {
            bytes.extend(wire::encode_header(
                ZEOF,
                self.offset,
                self.encoding,
                self.escape,
            ));
        }
        actions.push_back(Action::Write(bytes));
        Ok(true)
    }

    pub(super) fn retry(&mut self, actions: &mut VecDeque<Action>) -> Result<()> {
        match self.phase {
            Phase::Init => actions.push_back(control(ZRQINIT, 0)),
            Phase::Offer | Phase::Checksum { .. } => {
                self.phase = Phase::Offer;
                self.offer(actions)?;
            }
            Phase::Sending | Phase::Ack => {
                self.close_frame(actions);
                self.start_frame(self.frame_start, true, actions);
            }
            Phase::Eof => actions.push_back(Action::Write(wire::encode_header(
                ZEOF,
                self.offset,
                self.encoding,
                self.escape,
            ))),
            Phase::Finish => actions.push_back(control(ZFIN, 0)),
        }
        Ok(())
    }
}

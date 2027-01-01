use super::*;

const INVALID: Error = Error::Invalid("smart card NDR value");

/// Decode one MS-RDPEFS DR_CONTROL_REQ directed at the smart-card subsystem.
pub fn decode(req: &DriveRequest) -> Result<(Call, Completion)> {
    if req.major != 14 || req.device_id != crate::Peripheral::SmartCard.id() {
        return Err(Error::Invalid("smart card device control"));
    }
    let mut header = Reader::new(&req.data);
    let limit = header.u32_le()? as usize;
    let size = header.u32_le()? as usize;
    let code = header.u32_le()?;
    header.skip(20)?;
    if size != header.remaining_len() || size > 256 * 1024 || limit < 24 {
        return Err(Error::Invalid("smart card I/O length"));
    }
    let mut response = Completion {
        envelope: DriveCompletion {
            generation: req.generation,
            device_id: req.device_id,
            completion_id: req.completion_id,
            status: 0,
            data: Vec::new(),
        },
        limit,
        code,
        output: Buffer::default(),
        recv_protocol: None,
    };
    // AccessStartedEvent has a four-byte unused field instead of a serialized type.
    if code == 0x900e0 && size == 4 {
        return Ok((Call::AccessStarted, response));
    }
    if header.take(4)? != [1, 16, 8, 0] {
        return Err(Error::Invalid("smart card serialization header"));
    }
    header.skip(4)?;
    let bytes = header.u32_le()? as usize;
    header.skip(4)?;
    if bytes != header.remaining_len() || !bytes.is_multiple_of(8) {
        return Err(INVALID);
    }
    let mut input = Input(header);
    let call = input.call(&mut response)?;
    if !matches!(call, Call::Unsupported) && input.0.remaining_len() > 7 {
        return Err(Error::Invalid("trailing smart card parameters"));
    }
    Ok((call, response))
}

struct Input<'a>(Reader<'a>);

impl<'a> Input<'a> {
    fn word(&mut self) -> Result<u32> {
        self.0.u32_le()
    }
    fn count(&mut self, max: usize) -> Result<usize> {
        let n = self.word()? as usize;
        if n > max {
            return Err(Error::Limit("smart card parameter"));
        }
        Ok(n)
    }
    fn pointer(&mut self) -> Result<()> {
        if self.word()? == 0 {
            return Err(INVALID);
        }
        Ok(())
    }
    fn handle_header(&mut self) -> Result<()> {
        if self.word()? != 4 {
            return Err(INVALID);
        }
        self.pointer()
    }
    fn handle(&mut self) -> Result<u32> {
        if self.word()? != 4 {
            return Err(INVALID);
        }
        self.word()
    }
    fn card(&mut self) -> Result<Card> {
        Ok(Card {
            context: self.handle()?,
            id: self.handle()?,
        })
    }
    fn output(&mut self) -> Result<Buffer> {
        Ok(Buffer {
            query: self.word()? != 0,
            capacity: self.word()?,
        })
    }

    // Lists, State, Status and GetAttrib also support a non-NULL size probe.
    fn sized_output(&mut self) -> Result<Buffer> {
        let mut output = self.output()?;
        output.query |= output.capacity == 0;
        Ok(output)
    }
    fn padded(&mut self, n: usize) -> Result<&'a [u8]> {
        let bytes = self.0.take(n)?;
        self.0.skip(n.next_multiple_of(4) - n)?;
        Ok(bytes)
    }
    fn array_header(&mut self, max: usize) -> Result<Option<usize>> {
        let n = self.count(max)?;
        match (self.word()?, n) {
            (0, 0) => Ok(None),
            (0, _) => Err(INVALID),
            _ => Ok(Some(n)),
        }
    }
    fn count_array(&mut self, header: Option<usize>) -> Result<usize> {
        let Some(n) = header else {
            return Ok(0);
        };
        if self.word()? as usize != n {
            return Err(INVALID);
        }
        Ok(n)
    }
    fn bytes(&mut self, header: Option<usize>) -> Result<&'a [u8]> {
        let n = self.count_array(header)?;
        self.padded(n)
    }
    fn string(&mut self, wide: bool) -> Result<String> {
        let max = self.count(32_768)?;
        if self.word()? != 0 {
            return Err(INVALID);
        }
        let n = self.count(max)?;
        let text = text(self.padded(n * if wide { 2 } else { 1 })?, wide)?;
        let name = text.strip_suffix('\0').ok_or(INVALID)?;
        if name.contains('\0') || name.is_empty() {
            return Err(INVALID);
        }
        Ok(name.to_owned())
    }
    fn call(&mut self, r: &mut Completion) -> Result<Call> {
        let code = r.code;
        match code {
            0x90014 => Ok(Call::Establish(self.word()?)),
            0x90018 | 0x9001c | 0x900a8 => {
                self.handle_header()?;
                let ctx = self.handle()?;
                Ok(match code {
                    0x90018 => Call::Release(ctx),
                    0x9001c => Call::Validate(ctx),
                    _ => Call::Cancel(ctx),
                })
            }
            0x90020 | 0x90024 | 0x90028 | 0x9002c => {
                self.handle_header()?;
                let groups = code < 0x90028;
                let filter = if groups {
                    None
                } else {
                    self.array_header(65536)?
                };
                r.output = self.sized_output()?;
                let context = self.handle()?;
                let list = text(self.bytes(filter)?, code & 4 != 0)?;
                if !list.is_empty() && !list.ends_with('\0') {
                    return Err(INVALID);
                }
                let filter = list
                    .split_terminator('\0')
                    .take_while(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect();
                Ok(Call::List {
                    context,
                    groups,
                    filter,
                })
            }
            0x900a0 | 0x900a4 | 0x900e8 | 0x900ec => self.changes(code),
            0x900ac | 0x900b0 => {
                self.pointer()?;
                self.handle_header()?;
                let share = self.word()?;
                let protocols = self.word()?;
                let reader = self.string(code == 0x900b0)?;
                Ok(Call::Connect {
                    context: self.handle()?,
                    reader,
                    share,
                    protocols,
                })
            }
            0x900b4..=0x900dc | 0x90100 => self.card_call(r),
            0x900f0 | 0x900f4 | 0x900f8 | 0x900fc => self.cache(r),
            _ => Ok(Call::Unsupported),
        }
    }

    fn changes(&mut self, code: u32) -> Result<Call> {
        self.handle_header()?;
        let locate = code >= 0x900e8;
        let masks = if locate {
            self.array_header(1000)?
        } else {
            None
        };
        let timeout = if locate { 0 } else { self.word()? };
        let states = self.array_header(if locate { 10 } else { 11 })?;
        let context = self.handle()?;
        let mask_count = self.count_array(masks)?;
        let mut masks = Vec::with_capacity(mask_count);
        for _ in 0..mask_count {
            let n = self.count(36)?;
            masks.push(AtrMask {
                value: self.0.take(36)?[..n].to_vec(),
                mask: self.0.take(36)?[..n].to_vec(),
            });
        }
        let count = self.count_array(states)?;
        let mut readers = Vec::with_capacity(count);
        for _ in 0..count {
            self.pointer()?;
            let current = self.word()?;
            self.0.skip(4)?;
            self.count(36)?;
            self.0.skip(36)?;
            readers.push(ReaderState {
                name: String::new(),
                current,
            });
        }
        for reader in &mut readers {
            reader.name = self.string(code & 4 != 0)?;
        }
        Ok(Call::Changes {
            context,
            timeout,
            readers,
            masks,
        })
    }

    fn cache(&mut self, r: &mut Completion) -> Result<Call> {
        self.pointer()?;
        self.handle_header()?;
        self.pointer()?;
        let freshness = self.word()?;
        let write = r.code >= 0x900f8;
        let data = if write {
            self.array_header(65536)?
        } else {
            r.output = self.output()?;
            None
        };
        let name = self.string(r.code & 4 != 0)?;
        let context = self.handle()?;
        let id = self.0.take(16)?.try_into().map_err(|_| INVALID)?;
        if write {
            Ok(Call::WriteCache {
                context,
                id,
                name,
                freshness,
                data: self.bytes(data)?.to_vec(),
            })
        } else {
            Ok(Call::ReadCache {
                context,
                id,
                name,
                freshness,
            })
        }
    }

    fn card_call(&mut self, r: &mut Completion) -> Result<Call> {
        self.handle_header()?;
        self.handle_header()?;
        match r.code {
            0x900b4 => {
                let share = self.word()?;
                let protocols = self.word()?;
                let initialization = self.word()?;
                Ok(Call::Reconnect {
                    card: self.card()?,
                    share,
                    protocols,
                    initialization,
                })
            }
            0x900b8 | 0x900bc | 0x900c0 => {
                let disposition = self.word()?;
                let action = match r.code {
                    0x900b8 => Action::Disconnect,
                    0x900bc => Action::Begin,
                    _ => Action::End,
                };
                Ok(Call::Disposition {
                    card: self.card()?,
                    action,
                    disposition,
                })
            }
            0x900c4 | 0x900c8 | 0x900cc => {
                r.output = self.sized_output()?;
                if r.code != 0x900c4 {
                    self.0.skip(4)?; // MS-RDPESC 2.2.2.18: cbAtrLen is unused.
                }
                Ok(Call::Status(self.card()?))
            }
            0x900d0 => {
                let protocol = self.word()?;
                let extra = self.array_header(1024)?;
                let data = self.array_header(MAX_TRANSFER)?;
                let receive = self.word()? != 0;
                r.output = self.output()?;
                let card = self.card()?;
                let additional = self.bytes(extra)?;
                let data = self.bytes(data)?.to_vec();
                if receive {
                    self.word()?;
                    let extension = self.array_header(1024)?;
                    self.bytes(extension)?;
                    r.recv_protocol = Some(protocol);
                }
                if !additional.is_empty() || r.output.query {
                    return Ok(Call::Unsupported);
                }
                Ok(Call::Transmit {
                    card,
                    protocol,
                    data,
                    capacity: (r.output.capacity as usize).min(MAX_TRANSFER),
                })
            }
            0x900d4 => {
                let code = self.word()?;
                let data = self.array_header(MAX_TRANSFER)?;
                r.output = self.output()?;
                Ok(Call::Control {
                    card: self.card()?,
                    code,
                    data: self.bytes(data)?.to_vec(),
                    capacity: if r.output.query {
                        MAX_TRANSFER
                    } else {
                        (r.output.capacity as usize).min(MAX_TRANSFER)
                    },
                })
            }
            0x900d8 => {
                let id = self.word()?;
                r.output = self.sized_output()?;
                Ok(Call::GetAttribute {
                    card: self.card()?,
                    id,
                })
            }
            0x900dc => {
                let id = self.word()?;
                let data = self.array_header(65536)?;
                Ok(Call::SetAttribute {
                    card: self.card()?,
                    id,
                    data: self.bytes(data)?.to_vec(),
                })
            }
            0x90100 => Ok(Call::Count(self.card()?)),
            _ => Ok(Call::Unsupported),
        }
    }
}

fn text(data: &[u8], wide: bool) -> Result<String> {
    if wide {
        let (units, tail) = data.as_chunks::<2>();
        if !tail.is_empty() {
            return Err(INVALID);
        }
        char::decode_utf16(units.iter().copied().map(u16::from_le_bytes))
            .map(|ch| ch.map_err(|_| INVALID))
            .collect()
    } else {
        String::from_utf8(data.to_vec()).map_err(|_| INVALID)
    }
}

use super::*;

// NDR32 first lays out the fixed part. Pointed-to values follow the structure
// in pointer encounter order. Referents identify pointers, never native handles.
#[derive(Default)]
struct Writer {
    fixed: Vec<u8>,
    deferred: Vec<u8>,
    pointers: u32,
}
impl Writer {
    fn word(&mut self, value: u32) {
        self.fixed.extend(value.to_le_bytes());
    }
    fn pointer(&mut self) {
        self.word(0x20000 + self.pointers * 4);
        self.pointers += 1;
    }
    fn bytes(&mut self, bytes: &[u8], query: bool) {
        self.word(bytes.len() as u32);
        if query || bytes.is_empty() {
            self.word(0);
            return;
        }
        self.pointer();
        self.deferred.extend((bytes.len() as u32).to_le_bytes());
        self.deferred.extend(bytes);
        self.deferred
            .resize(self.deferred.len().next_multiple_of(4), 0);
    }
    fn finish(mut self) -> Vec<u8> {
        self.fixed.extend(self.deferred);
        self.fixed.resize(self.fixed.len().next_multiple_of(8), 0);
        let mut out = ((self.fixed.len() + 16) as u32).to_le_bytes().to_vec();
        out.extend([1, 16, 8, 0, 0xcc, 0xcc, 0xcc, 0xcc]);
        out.extend((self.fixed.len() as u32).to_le_bytes());
        out.extend([0; 4]);
        out.extend(self.fixed);
        out
    }
}

impl Completion {
    /// Build a DR_CONTROL_RSP retaining the request identity. PC/SC error codes
    /// belong inside the NDR response, separate from transport-level NTSTATUS.
    pub fn complete(mut self, result: std::result::Result<Value, u32>) -> DriveCompletion {
        let body = result
            .and_then(|v| self.encode(v))
            .unwrap_or_else(|error| self.failure(error))
            .finish();
        if body.len() - 4 > self.limit {
            self.envelope.status = 0xc0000023;
            self.envelope.data = vec![0; 4];
        } else {
            self.envelope.data = body;
        }
        self.envelope
    }

    fn failure(&self, code: u32) -> Writer {
        let mut out = Writer::default();
        out.word(code);
        let size = match self.code {
            0x90014 | 0x90020 | 0x90024 | 0x90028 | 0x9002c | 0x90098 | 0x9009c | 0x900a0
            | 0x900a4 | 0x900d4 | 0x900d8 | 0x900e8 | 0x900ec | 0x900f0 | 0x900f4 | 0x90104 => 12,
            0x900ac | 0x900b0 => 24,
            0x900c4 => 20,
            0x900c8 | 0x900cc => 56,
            0x900d0 => 16,
            _ => 8,
        };
        out.fixed.resize(size, 0);
        out
    }

    fn encode(&self, value: Value) -> std::result::Result<Writer, u32> {
        let mut out = Writer::default();
        out.word(0);
        match value {
            Value::Success => {}
            Value::Context(id) => out.bytes(&id.to_le_bytes(), false),
            Value::Connected(card, protocol) => {
                out.bytes(&card.context.to_le_bytes(), false);
                out.bytes(&card.id.to_le_bytes(), false);
                out.word(protocol);
            }
            Value::Number(value) => out.word(value),
            Value::Names(names) => self.names(&mut out, &names)?,
            Value::Changes(events) => {
                if events.len() > 11 {
                    return Err(TOO_SMALL);
                }
                let count = events.len() as u32;
                out.word(count);
                out.pointer();
                out.deferred.extend(count.to_le_bytes());
                for event in events {
                    if event.atr.len() > 36 {
                        return Err(TOO_SMALL);
                    }
                    out.deferred.extend(event.current.to_le_bytes());
                    out.deferred.extend(event.event.to_le_bytes());
                    out.deferred.extend((event.atr.len() as u32).to_le_bytes());
                    let mut atr = [0; 36];
                    atr[..event.atr.len()].copy_from_slice(&event.atr);
                    out.deferred.extend(atr);
                }
            }
            Value::Status(status) => {
                if self.code != 0x900c4 {
                    self.names(&mut out, &status.names)?;
                }
                out.word(status.state);
                out.word(status.protocol);
                if self.code == 0x900c4 {
                    self.check(status.atr.len(), 36)?;
                    out.bytes(&status.atr, self.output.query);
                } else {
                    let n = status.atr.len();
                    if n > 32 {
                        return Err(TOO_SMALL);
                    }
                    let mut atr = [0; 32];
                    atr[..n].copy_from_slice(&status.atr);
                    out.fixed.extend(atr);
                    out.word(n as u32);
                }
            }
            Value::Bytes(bytes) => {
                if self.code == 0x900d0 {
                    if let Some(protocol) = self.recv_protocol {
                        out.pointer();
                        out.deferred.extend(protocol.to_le_bytes());
                        out.deferred.extend([0; 8]);
                    } else {
                        out.word(0);
                    }
                }
                let limit = match self.code {
                    0x900d8 | 0x900f0 | 0x900f4 => 65536,
                    _ => MAX_TRANSFER,
                };
                self.check(bytes.len(), limit)?;
                out.bytes(&bytes, self.output.query);
            }
        }
        Ok(out)
    }

    fn check(&self, n: usize, limit: usize) -> std::result::Result<(), u32> {
        if n > limit || (!self.output.query && n > self.output.capacity as usize) {
            Err(TOO_SMALL)
        } else {
            Ok(())
        }
    }

    fn names(&self, out: &mut Writer, names: &[String]) -> std::result::Result<(), u32> {
        let wide = matches!(self.code, 0x90024 | 0x9002c | 0x900cc);
        let mut bytes = Vec::new();
        for name in names {
            if wide {
                bytes.extend(name.encode_utf16().chain([0]).flat_map(u16::to_le_bytes));
            } else {
                bytes.extend(name.as_bytes());
                bytes.push(0);
            }
            if bytes.len() > 65536 {
                return Err(TOO_SMALL);
            }
        }
        let units = if wide { 2 } else { 1 };
        bytes.resize(bytes.len() + units, 0);
        self.check(bytes.len() / units, 65536 / units)?;
        out.bytes(&bytes, self.output.query);
        Ok(())
    }
}

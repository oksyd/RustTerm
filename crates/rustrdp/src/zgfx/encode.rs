//! RDP8-Lite sender. Use only same-block matches, so a skipped or
//! incompressible block never creates a cross-channel history dependency.

struct Writer {
    bytes: Vec<u8>,
    bits: u32,
    used: u32,
}

impl Writer {
    fn push(&mut self, value: u32, width: u32) {
        self.bits = (self.bits << width) | value;
        self.used += width;
        while self.used >= 8 {
            self.used -= 8;
            self.bytes.push((self.bits >> self.used) as u8);
        }
    }

    fn align(&mut self) -> u8 {
        let padding = (8 - self.used) % 8;
        self.push(0, padding);
        padding as u8
    }

    fn unencoded(&mut self, bytes: &[u8]) {
        if !bytes.is_empty() {
            // Distance zero denotes an unencoded, byte-aligned run.
            self.push(0b10001_00000, 10);
            self.push(bytes.len() as u32, 15);
            self.align();
            self.bytes.extend_from_slice(bytes);
        }
    }

    fn matched(&mut self, distance: usize, length: usize) {
        // The largest possible distance within a 1600-byte DVC PDU is
        // represented by the fourth entry of MS-RDPEGFX 3.1.9.1.2.4.
        let (prefix, base, width) = match distance {
            1..32 => (17, 0, 5),
            32..160 => (18, 32, 7),
            160..672 => (19, 160, 9),
            _ => (20, 672, 10),
        };
        self.push(prefix, 5);
        self.push((distance - base) as u32, width);
        let width = length.ilog2();
        self.push((1 << width) - 2, width);
        self.push(length as u32 - (1 << width), width);
    }
}

pub(crate) fn encode_lite(data: &[u8]) -> Option<Vec<u8>> {
    // Descriptor, header, run, at least one byte, match and padding count.
    if data.len() < 11 || data.len() > 1600 {
        return None;
    }
    let mut words = [u16::MAX; 512];
    let mut writer = Writer {
        bytes: vec![0xe0, 0x26],
        bits: 0,
        used: 0,
    };
    let mut cursor = 0;
    let mut literal = 0;
    while let Some(bytes) = data[cursor..].first_chunk::<4>() {
        let slot = (u32::from_le_bytes(*bytes).wrapping_mul(0x9e37_79b1) >> 23) as usize;
        let previous = usize::from(std::mem::replace(&mut words[slot], cursor as u16));
        if previous >= cursor || data[previous..].first_chunk::<4>() != Some(bytes) {
            cursor += 1;
            continue;
        }
        let mut length = 4;
        while cursor + length < data.len() && data[previous + length] == data[cursor + length] {
            length += 1;
        }
        writer.unencoded(&data[literal..cursor]);
        writer.matched(cursor - previous, length);
        cursor += length;
        literal = cursor;
        if writer.bytes.len() >= data.len() {
            return None;
        }
    }
    if literal == 0 {
        return None;
    }
    writer.unencoded(&data[literal..]);
    let padding = writer.align();
    writer.bytes.push(padding);
    (writer.bytes.len() < data.len()).then_some(writer.bytes)
}

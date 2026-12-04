//! Fixed-header ZMODEM framing (Forsberg, chapters 7 and 10).
//! Each decoder call leaves the input positioned at the first unconsumed byte.

const ZDLE: u8 = 0x18;
const MAX_PACKET: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Encoding {
    Hex,
    Bin16,
    Bin32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Header {
    pub kind: u8,
    pub position: u32,
    pub encoding: Encoding,
}

pub(super) enum CloseReply {
    OverAndOut,
    Header(Header),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Marker {
    End,
    Continue,
    ContinueAck,
    EndAck,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Packet {
    pub data: Vec<u8>,
    pub end: Marker,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Error {
    Invalid,
    Cancelled,
    TooLong,
}

const XON: u8 = 0x11;

impl Encoding {
    fn checksum_len(self) -> usize {
        if self == Self::Bin32 { 4 } else { 2 }
    }
}

impl Marker {
    fn byte(self) -> u8 {
        match self {
            Self::End => b'h',
            Self::Continue => b'i',
            Self::ContinueAck => b'j',
            Self::EndAck => b'k',
        }
    }
}

#[derive(Default)]
enum HeaderStep {
    #[default]
    Search,
    Pad,
    Format,
    Hex,
    Binary(Encoding),
    LineEnding(Header),
    LineFeed(Header),
    Interrupted,
}

enum Symbol {
    Data(u8),
    End(Marker),
}

#[derive(Default)]
pub(super) struct Decoder {
    header: HeaderStep,
    // One ZDLE quotes the next byte. Five consecutive ZDLEs cancel a session.
    quoted: bool,
    can_run: u8,
    high_nibble: Option<u8>,
    // The longest fixed header is five bytes plus a four-byte FCS. Between
    // headers the same space holds the current data subpacket's FCS.
    fixed: [u8; 9],
    used: usize,
    data: Vec<u8>,
    end: Option<Marker>,
}

impl Decoder {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    fn next_byte(&mut self, input: &mut &[u8]) -> Result<Option<u8>, Error> {
        while let Some((&byte, tail)) = input.split_first() {
            *input = tail;
            if byte == ZDLE {
                self.can_run += 1;
                if self.can_run == 5 {
                    self.reset();
                    return Err(Error::Cancelled);
                }
            } else {
                self.can_run = 0;
                if matches!(byte & 0x7f, XON | 0x13) {
                    continue;
                }
            }
            return Ok(Some(byte));
        }
        Ok(None)
    }

    fn symbol(&mut self, byte: u8) -> Result<Option<Symbol>, Error> {
        if byte == ZDLE {
            self.quoted = true;
            return Ok(None);
        }
        if !std::mem::take(&mut self.quoted) {
            return Ok(Some(Symbol::Data(byte)));
        }
        let symbol = match byte {
            b'h' => Symbol::End(Marker::End),
            b'i' => Symbol::End(Marker::Continue),
            b'j' => Symbol::End(Marker::ContinueAck),
            b'k' => Symbol::End(Marker::EndAck),
            b'l' => Symbol::Data(0x7f),
            b'm' => Symbol::Data(0xff),
            _ if byte & 0x60 == 0x40 => Symbol::Data(byte ^ 0x40),
            _ => return Err(Error::Invalid),
        };
        Ok(Some(symbol))
    }

    pub fn header(&mut self, input: &mut &[u8]) -> Result<Option<Header>, Error> {
        self.decode(input, Self::header_byte)
    }

    /// At the shell boundary, accept only a trailer or header starting here.
    pub fn close_reply(input: &mut &[u8]) -> Result<Option<CloseReply>, Error> {
        enum Prefix {
            Start,
            FirstO,
            Header,
        }
        let mut prefix = Prefix::Start;
        Self::default().decode(input, |decoder, byte| {
            match (&prefix, byte) {
                (Prefix::Start, b'\r') => return Ok(None),
                (Prefix::Start, b'O') => {
                    prefix = Prefix::FirstO;
                    return Ok(None);
                }
                (Prefix::FirstO, b'O') => return Ok(Some(CloseReply::OverAndOut)),
                (Prefix::FirstO, _) => return Err(Error::Invalid),
                _ => prefix = Prefix::Header,
            }
            let header = decoder.header_byte(byte)?;
            if header.is_none() && matches!(decoder.header, HeaderStep::Search) && byte != ZDLE {
                return Err(Error::Invalid);
            }
            Ok(header.map(CloseReply::Header))
        })
    }

    fn decode<T>(
        &mut self,
        input: &mut &[u8],
        mut parse: impl FnMut(&mut Self, u8) -> Result<Option<T>, Error>,
    ) -> Result<Option<T>, Error> {
        while let Some(byte) = self.next_byte(input)? {
            match parse(self, byte) {
                Ok(None) => continue,
                Ok(item) => return Ok(item),
                Err(error) => {
                    self.reset();
                    return Err(error);
                }
            }
        }
        Ok(None)
    }

    fn header_byte(&mut self, byte: u8) -> Result<Option<Header>, Error> {
        // Only the text header and its leader are parity-insensitive.
        let ascii = byte & 0x7f;
        match self.header {
            HeaderStep::Search => {
                if ascii == b'*' {
                    self.header = HeaderStep::Pad;
                }
            }
            HeaderStep::Pad => match ascii {
                b'*' => {}
                ZDLE => self.header = HeaderStep::Format,
                _ => self.header = HeaderStep::Search,
            },
            HeaderStep::Format => {
                self.header = match ascii {
                    b'B' => HeaderStep::Hex,
                    b'A' => HeaderStep::Binary(Encoding::Bin16),
                    b'C' => HeaderStep::Binary(Encoding::Bin32),
                    b'*' => HeaderStep::Pad,
                    _ => HeaderStep::Search,
                };
            }
            HeaderStep::Hex
            | HeaderStep::LineEnding(_)
            | HeaderStep::LineFeed(_)
            | HeaderStep::Interrupted
                if byte == ZDLE =>
            {
                // Delay the framing error until five CANs can be distinguished
                // even when a peer cancels halfway through a hexadecimal header.
                self.header = HeaderStep::Interrupted;
            }
            HeaderStep::Interrupted => return Err(Error::Invalid),
            HeaderStep::Hex => {
                let digit = (ascii as char).to_digit(16).ok_or(Error::Invalid)? as u8;
                if let Some(high) = self.high_nibble.take() {
                    if let Some(header) = self.header_octet(high << 4 | digit, Encoding::Hex)? {
                        self.header = HeaderStep::LineEnding(header);
                    }
                } else {
                    self.high_nibble = Some(digit);
                }
            }
            HeaderStep::Binary(enc) => match self.symbol(byte)? {
                Some(Symbol::Data(data)) => {
                    if let Some(header) = self.header_octet(data, enc)? {
                        self.header = HeaderStep::Search;
                        return Ok(Some(header));
                    }
                }
                Some(Symbol::End(_)) => return Err(Error::Invalid),
                None => {}
            },
            HeaderStep::LineEnding(header) if ascii == b'\r' => {
                self.header = HeaderStep::LineFeed(header);
            }
            HeaderStep::LineEnding(header) | HeaderStep::LineFeed(header) => {
                if ascii != b'\n' {
                    return Err(Error::Invalid);
                }
                self.header = HeaderStep::Search;
                return Ok(Some(header));
            }
        }
        Ok(None)
    }

    fn header_octet(&mut self, byte: u8, encoding: Encoding) -> Result<Option<Header>, Error> {
        if !self.push_fixed(byte, 5 + encoding.checksum_len())? {
            return Ok(None);
        }
        let checksum = Checksum::new(encoding, &self.fixed[..5], None);
        if self.fixed[5..self.used] != *checksum.bytes() {
            return Err(Error::Invalid);
        }
        let [kind, a, b, c, d, ..] = self.fixed;
        self.used = 0;
        Ok(Some(Header {
            kind,
            position: u32::from_le_bytes([a, b, c, d]),
            encoding,
        }))
    }

    fn push_fixed(&mut self, byte: u8, required: usize) -> Result<bool, Error> {
        let slot = self.fixed[..required]
            .get_mut(self.used)
            .ok_or(Error::Invalid)?;
        *slot = byte;
        self.used += 1;
        Ok(self.used == required)
    }

    pub fn packet(
        &mut self,
        input: &mut &[u8],
        encoding: Encoding,
    ) -> Result<Option<Packet>, Error> {
        self.decode(input, |decoder, byte| match decoder.symbol(byte)? {
            Some(symbol) => decoder.packet_symbol(symbol, encoding),
            None => Ok(None),
        })
    }

    fn packet_symbol(
        &mut self,
        symbol: Symbol,
        encoding: Encoding,
    ) -> Result<Option<Packet>, Error> {
        match (self.end, symbol) {
            (None, Symbol::Data(byte)) => {
                if self.data.len() >= MAX_PACKET {
                    return Err(Error::TooLong);
                }
                self.data.push(byte);
            }
            (None, Symbol::End(end)) => self.end = Some(end),
            (Some(_), Symbol::End(_)) => return Err(Error::Invalid),
            (Some(end), Symbol::Data(byte)) => {
                if self.push_fixed(byte, encoding.checksum_len())? {
                    let checksum = Checksum::new(encoding, &self.data, Some(end));
                    if self.fixed[..self.used] != *checksum.bytes() {
                        return Err(Error::Invalid);
                    }
                    self.used = 0;
                    self.end = None;
                    return Ok(Some(Packet {
                        data: std::mem::take(&mut self.data),
                        end,
                    }));
                }
            }
        }
        Ok(None)
    }
}

enum Checksum {
    Short([u8; 2]),
    Long([u8; 4]),
}

impl Checksum {
    fn new(encoding: Encoding, bytes: &[u8], end: Option<Marker>) -> Self {
        let end = end.map(Marker::byte);
        let end = end.as_slice();
        if encoding == Encoding::Bin32 {
            let crc = update_crc32(!crc32(bytes), end);
            Self::Long((!crc).to_le_bytes())
        } else {
            Self::Short(update_crc16(crc16(bytes), end).to_be_bytes())
        }
    }
    fn bytes(&self) -> &[u8] {
        match self {
            Self::Long(bytes) => bytes,
            Self::Short(bytes) => bytes,
        }
    }
}

const fn crc16_table() -> [u16; 256] {
    let mut table = [0; 256];
    let mut index = 0;
    while index < table.len() {
        let mut value = (index as u16) << 8;
        let mut bit = 0;
        while bit < 8 {
            let carry = value & 0x8000 != 0;
            value <<= 1;
            if carry {
                value ^= 0x1021;
            }
            bit += 1;
        }
        table[index] = value;
        index += 1;
    }
    table
}

const fn crc32_table() -> [u32; 256] {
    let mut table = [0; 256];
    let mut index = 0;
    while index < table.len() {
        let mut value = index as u32;
        let mut bit = 0;
        while bit < 8 {
            let carry = value & 1 != 0;
            value >>= 1;
            if carry {
                value ^= 0xedb8_8320;
            }
            bit += 1;
        }
        table[index] = value;
        index += 1;
    }
    table
}

pub(super) fn crc16(bytes: &[u8]) -> u16 {
    update_crc16(0, bytes)
}

fn update_crc16(mut crc: u16, bytes: &[u8]) -> u16 {
    const TABLE: [u16; 256] = crc16_table();
    for &byte in bytes {
        crc = (crc << 8) ^ TABLE[usize::from((crc >> 8) as u8 ^ byte)];
    }
    crc
}

pub(super) fn update_crc32(mut crc: u32, bytes: &[u8]) -> u32 {
    const TABLE: [u32; 256] = crc32_table();
    for &byte in bytes {
        crc = (crc >> 8) ^ TABLE[usize::from(crc as u8 ^ byte)];
    }
    crc
}

pub(super) fn crc32(bytes: &[u8]) -> u32 {
    !update_crc32(u32::MAX, bytes)
}

fn put_quoted(out: &mut Vec<u8>, byte: u8, escape_control: bool) {
    let ascii = byte & 0x7f;
    if ascii == 0x7f {
        out.extend_from_slice(&[ZDLE, if byte == 0xff { b'm' } else { b'l' }]);
    } else if matches!(ascii, ZDLE | 0x10 | XON | 0x13 | b'\r') || (escape_control && ascii < 0x20)
    {
        out.extend_from_slice(&[ZDLE, byte ^ 0x40]);
    } else {
        out.push(byte);
    }
}

pub(super) fn encode_header(
    kind: u8,
    position: u32,
    encoding: Encoding,
    escape_control: bool,
) -> Vec<u8> {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let [a, b, c, d] = position.to_le_bytes();
    let data = [kind, a, b, c, d];
    let sum = Checksum::new(encoding, &data, None);
    let mut out = Vec::with_capacity(24);
    match encoding {
        Encoding::Hex => {
            out.extend_from_slice(b"**\x18B");
            for byte in data.iter().chain(sum.bytes()) {
                out.push(HEX[usize::from(byte >> 4)]);
                out.push(HEX[usize::from(byte & 0xf)]);
            }
            out.extend_from_slice(b"\r\n");
            if !matches!(kind, 3 | 8) {
                out.push(XON);
            }
        }
        Encoding::Bin16 | Encoding::Bin32 => {
            out.extend_from_slice(&[
                b'*',
                ZDLE,
                if encoding == Encoding::Bin16 {
                    b'A'
                } else {
                    b'C'
                },
            ]);
            for &byte in data.iter().chain(sum.bytes()) {
                put_quoted(&mut out, byte, escape_control);
            }
        }
    }
    out
}

pub(super) fn encode_packet(
    data: &[u8],
    end: Marker,
    encoding: Encoding,
    escape_control: bool,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 10);
    for &byte in data {
        put_quoted(&mut out, byte, escape_control);
    }
    out.extend_from_slice(&[ZDLE, end.byte()]);
    for &byte in Checksum::new(encoding, data, Some(end)).bytes() {
        put_quoted(&mut out, byte, escape_control);
    }
    if end == Marker::EndAck {
        out.push(XON);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn published_checksum_vectors_and_lrzsz_handshake() {
        assert_eq!(crc16(b"123456789"), 0x31c3);
        assert_eq!(crc32(b"123456789"), 0xcbf43926);
        let greeting = b"**\x18B0100000063f694\r\x8a\x11";
        let mut dec = Decoder::default();
        let got = dec.header(&mut greeting.as_slice()).unwrap().unwrap();
        assert_eq!(
            got,
            Header {
                kind: 1,
                position: 0x63000000,
                encoding: Encoding::Hex
            }
        );
        assert!(encode_header(1, 0x63000000, Encoding::Hex, false).starts_with(&greeting[..18]));
    }

    #[test]
    fn headers_and_packets_roundtrip_ordinary_and_escaped_octets_for_every_fragment_size() {
        let data: Vec<_> = (0..=255).collect();
        for encoding in [Encoding::Hex, Encoding::Bin16, Encoding::Bin32] {
            for escctl in [false, true] {
                let mut wire = encode_header(10, 0x18931190, encoding, escctl);
                for end in [
                    Marker::Continue,
                    Marker::ContinueAck,
                    Marker::End,
                    Marker::EndAck,
                ] {
                    wire.extend(encode_packet(&data, end, encoding, escctl));
                }
                for chunk_len in [1, 2, 3, 5, 7, 13, 257, 2048] {
                    let mut decoder = Decoder::default();
                    let mut seen_header = false;
                    let mut ends = Vec::new();
                    for mut input in wire.chunks(chunk_len) {
                        while !input.is_empty() {
                            let old = input.len();
                            if seen_header {
                                if let Some(packet) = decoder.packet(&mut input, encoding).unwrap()
                                {
                                    assert_eq!(packet.data, data);
                                    ends.push(packet.end);
                                }
                            } else if let Some(header) = decoder.header(&mut input).unwrap() {
                                assert_eq!(
                                    header,
                                    Header {
                                        kind: 10,
                                        position: 0x18931190,
                                        encoding
                                    }
                                );
                                seen_header = true;
                            }
                            assert!(input.len() < old);
                        }
                    }
                    assert_eq!(
                        ends,
                        [
                            Marker::Continue,
                            Marker::ContinueAck,
                            Marker::End,
                            Marker::EndAck
                        ]
                    );
                }
            }
        }
    }

    #[test]
    fn external_framing_vectors_include_end_marker_in_fcs_and_handle_both_byte_orders() {
        for (encoding, header, packet) in [
            (
                Encoding::Bin16,
                b"*\x18A\nxV4\x12\x96T".as_slice(),
                b"abc\x18k\x59\xd9\x11".as_slice(),
            ),
            (
                Encoding::Bin32,
                b"*\x18C\nxV4\x12\x72\xb7\xbb\x02".as_slice(),
                b"abc\x18k\x80\xd0\x3d\x7d\x11".as_slice(),
            ),
        ] {
            assert_eq!(encode_header(10, 0x12345678, encoding, false), header);
            assert_eq!(
                encode_packet(b"abc", Marker::EndAck, encoding, false),
                packet
            );
        }
    }

    #[test]
    fn remote_cancel_interrupts_an_incomplete_text_header() {
        for prefix in [
            b"**\x18B0123".as_slice(),
            b"**\x18B0100000063f694\r".as_slice(),
        ] {
            let mut decoder = Decoder::default();
            assert!(decoder.header(&mut &prefix[..]).unwrap().is_none());
            for _ in 0..4 {
                assert!(decoder.header(&mut [ZDLE].as_slice()).unwrap().is_none());
            }
            assert_eq!(
                decoder.header(&mut [ZDLE].as_slice()),
                Err(Error::Cancelled)
            );
        }
    }

    #[test]
    fn zfin_leaves_first_shell_byte_and_does_not_emit_flow_control() {
        for encoding in [Encoding::Hex, Encoding::Bin16, Encoding::Bin32] {
            let mut bytes = encode_header(8, 0, encoding, false);
            assert_ne!(bytes.last(), Some(&0x11));
            bytes.extend_from_slice(b"OOmy prompt$ ");
            let mut input = bytes.as_slice();
            assert_eq!(
                Decoder::default().header(&mut input).unwrap().unwrap().kind,
                8
            );
            assert_eq!(input, b"OOmy prompt$ ");
        }
    }

    #[test]
    fn invalid_data_is_never_delivered_and_parser_recovers_at_next_header() {
        let mut damaged = encode_packet(b"payloac", Marker::End, Encoding::Bin32, false);
        assert!(damaged.len() > 6);
        damaged[6] = b'd';
        damaged.extend(encode_header(9, 777, Encoding::Hex, false));
        let mut decoder = Decoder::default();
        let mut input = damaged.as_slice();
        assert_eq!(
            decoder.packet(&mut input, Encoding::Bin32),
            Err(Error::Invalid)
        );
        assert_eq!(decoder.header(&mut input).unwrap().unwrap().position, 777);
    }

    #[test]
    fn cancellation_works_at_byte_boundaries_and_unterminated_packets_are_bounded() {
        for at_header in [true, false] {
            let mut decoder = Decoder::default();
            for i in 1..=5 {
                let mut input = [ZDLE].as_slice();
                let result = if at_header {
                    decoder.header(&mut input).map(|_| ())
                } else {
                    decoder.packet(&mut input, Encoding::Bin16).map(|_| ())
                };
                assert_eq!(
                    result,
                    if i == 5 {
                        Err(Error::Cancelled)
                    } else {
                        Ok(())
                    }
                );
                assert!(input.is_empty());
            }
            decoder.reset();
            let bytes = vec![b'x'; MAX_PACKET + 1];
            assert_eq!(
                decoder.packet(&mut bytes.as_slice(), Encoding::Bin16),
                Err(Error::TooLong)
            );
        }
    }
}

//! RDP bulk decompression (MS-RDPBCGR §3.1.8, MS-RDPEGDI §3.1.8 and RFC 2118).
//!
//! One decoder belongs to one direction of a connection. Slow-path, fast-path
//! and static virtual-channel payloads share its history and must be submitted
//! in wire order, before their independent fragment reassembly.

mod ncrush;
mod xcrush;

use std::borrow::Cow;
use std::ops::Range;

use crate::{Error, Result};

const COMPRESSED: u8 = 0x20;
const AT_FRONT: u8 = 0x40;
const FLUSHED: u8 = 0x80;
const HISTORY_BYTES: usize = 65536;

/// Maximum supported bulk compression package advertised in Client Info.
/// The server chooses one package, up to this maximum, for the entire session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum BulkCompression {
    /// MPPC with an 8 KiB history window.
    Rdp4 = 0,
    /// MPPC with a 64 KiB history window, also permitting RDP 4.0 negotiation.
    Rdp5 = 1,
    /// RDP 6.0 bulk compression (NCrush), including earlier packages.
    Rdp6 = 2,
    /// RDP 6.1 chained compression (XCrush), including earlier packages.
    Rdp61 = 3,
}

impl BulkCompression {
    fn from_flags(flags: u8) -> Result<Self> {
        match flags & 15 {
            0 => Ok(Self::Rdp4),
            1 => Ok(Self::Rdp5),
            2 => Ok(Self::Rdp6),
            3 => Ok(Self::Rdp61),
            _ => Err(Error::Unsupported("bulk compression package")),
        }
    }
}

// Both levels of chained compression keep independent cursors and output bounds.
#[derive(Default)]
struct History {
    bytes: Vec<u8>,
    position: usize,
    retained_end: usize,
    max_output: usize,
    #[cfg(test)]
    match_copies: usize,
    #[cfg(test)]
    literal_writes: usize,
}

/// A bounded receive-side bulk compression context, independent of transport.
///
/// Uncompressed input is returned by reference and never enters the history.
/// A decode error is terminal: discard the decoder and its enclosing session.
pub struct BulkDecoder {
    history: History,
    offsets: [usize; 4],
    level2: History,
    algorithm: Option<BulkCompression>,
    freerdp_xcrush: bool,
    max_output: usize,
    failed: bool,
    #[cfg(test)]
    pub(crate) owned_packets: usize,
}

impl BulkDecoder {
    /// Creates a fresh decoder. History is allocated on the first compressed packet.
    ///
    /// `max_output` limits each decoded payload, including uncompressed input.
    /// The first compressed packet selects the package for this context, and
    /// changing the package later is an error. A zero limit accepts only empty
    /// output. Applications using [`crate::Session`] do not need a separate
    /// decoder: the session owns and drives its negotiated history.
    pub fn new(max_output: usize) -> Self {
        Self {
            history: History::default(),
            offsets: [0; 4],
            level2: History::default(),
            algorithm: None,
            freerdp_xcrush: false,
            max_output,
            failed: false,
            #[cfg(test)]
            owned_packets: 0,
        }
    }

    pub(crate) fn for_session(max_output: usize, info: &crate::ConnectionInfo) -> Self {
        // MS-RDPBCGR 3.3.1.5 fixes the server channel at 1002. FreeRDP's
        // server instead uses the attached user's ID as its MCS source.
        Self {
            freerdp_xcrush: info.server_id != 1002 && info.server_id == info.user_id,
            ..Self::new(max_output)
        }
    }

    /// Decompresses the payload using its compression-header flags byte.
    /// Pass `(channel_flags >> 16) as u8` for static virtual channel chunks.
    /// A successful result contains only this packet's uncompressed bytes.
    ///
    /// Bits 0–3 identify the package; `0x20` means compressed, `0x40` rewinds
    /// or slides history, and `0x80` clears history. Remove the outer transport
    /// and compression headers. RDP 6.1 payloads retain both inner flag bytes.
    /// Uncompressed bytes are borrowed; compressed results own their buffer.
    ///
    /// # Errors
    ///
    /// Malformed tokens, unsupported packages, package changes and output or
    /// history limits return an error and permanently invalidate this decoder.
    /// Do not reuse it after an error or share it between connections.
    ///
    /// ```
    /// use rustrdp::compression::BulkDecoder;
    /// let mut decoder = BulkDecoder::new(4096);
    /// // ASCII bytes below 0x80 are literal tokens in both MPPC packages.
    /// assert_eq!(decoder.decode(0x21, b"hello")?.as_ref(), b"hello");
    /// # Ok::<(), rustrdp::Error>(())
    /// ```
    pub fn decode<'a>(&mut self, flags: u8, payload: &'a [u8]) -> Result<Cow<'a, [u8]>> {
        Ok(match self.decode_packet(flags, payload)? {
            Some(range) => {
                #[cfg(test)]
                {
                    self.owned_packets += 1;
                }
                Cow::Owned(self.history.bytes[range].to_vec())
            }
            None => Cow::Borrowed(payload),
        })
    }

    pub(crate) fn decode_borrowed<'a>(
        &'a mut self,
        flags: u8,
        payload: &'a [u8],
    ) -> Result<&'a [u8]> {
        Ok(match self.decode_packet(flags, payload)? {
            Some(range) => &self.history.bytes[range],
            None => payload,
        })
    }

    fn decode_packet(&mut self, flags: u8, payload: &[u8]) -> Result<Option<Range<usize>>> {
        if self.failed {
            return Err(Error::Invalid("failed bulk decompressor"));
        }
        self.update_history(flags, payload)
            .inspect_err(|_| self.failed = true)
    }

    fn update_history(&mut self, flags: u8, payload: &[u8]) -> Result<Option<Range<usize>>> {
        if flags & 0x10 != 0 {
            return Err(Error::Invalid("bulk compression flags"));
        }
        if flags & AT_FRONT != 0 && flags & COMPRESSED == 0 {
            return Err(Error::Invalid("uncompressed PACKET_AT_FRONT"));
        }
        if flags & FLUSHED != 0 {
            self.history.flush();
            self.offsets.fill(0);
            self.level2.flush();
        }
        if flags & COMPRESSED == 0 {
            if payload.len() > self.max_output {
                return Err(Error::Limit("bulk output"));
            }
            return Ok(None);
        }
        let algorithm = BulkCompression::from_flags(flags)?;
        if self.algorithm.is_some_and(|selected| selected != algorithm) {
            return Err(Error::Invalid("changed bulk compression package"));
        }
        if self.algorithm.is_none() {
            self.algorithm = Some(algorithm);
            self.history = match algorithm {
                BulkCompression::Rdp4 => History::new(8192, self.max_output),
                BulkCompression::Rdp5 => History::new(HISTORY_BYTES, self.max_output),
                BulkCompression::Rdp6 => {
                    History::new(HISTORY_BYTES, self.max_output.min(HISTORY_BYTES - 1))
                }
                BulkCompression::Rdp61 => {
                    History::new(xcrush::HISTORY, self.max_output.min(xcrush::BLOCK))
                }
            };
        }
        match algorithm {
            BulkCompression::Rdp4 | BulkCompression::Rdp5 => self.history.mppc(flags, payload),
            BulkCompression::Rdp6 => self.history.ncrush(flags, payload, &mut self.offsets),
            BulkCompression::Rdp61 => {
                self.history
                    .xcrush(payload, &mut self.level2, self.freerdp_xcrush)
            }
        }
        .map(Some)
    }
}

impl History {
    fn new(size: usize, max_output: usize) -> Self {
        // Once initialized, even zero-filled bytes are valid match sources.
        Self {
            bytes: vec![0; size],
            max_output,
            ..Self::default()
        }
    }

    fn rewind(&mut self) {
        self.retained_end = self.retained_end.max(self.position);
        self.position = 0;
    }

    fn flush(&mut self) {
        // Clear all written bytes, including any tail retained across rewinds.
        // A short reset need not touch the rest of a 2 MB XCrush window.
        self.rewind();
        self.bytes[..self.retained_end].fill(0);
        self.retained_end = 0;
    }

    fn mppc(&mut self, flags: u8, payload: &[u8]) -> Result<Range<usize>> {
        let size = self.bytes.len();
        let large = size == HISTORY_BYTES;
        if flags & AT_FRONT != 0 {
            self.rewind();
        }
        let start = self.position;
        let mut bits = Bits::new(payload)?;
        // Every symbol needs at least eight bits. The final partial byte is
        // padding, never a zero literal and never a new match instruction.
        while bits.remaining() >= 8 {
            if bits.read(1)? == 0 {
                if bits.position % 8 == 1 {
                    // This literal began on a byte boundary. Stop scanning at the
                    // first byte that would exceed either output limit.
                    let room =
                        (size - self.position).min(self.max_output - (self.position - start));
                    self.append(bits.aligned_low_literals(room + 1), start)?;
                } else {
                    self.append(&[bits.read(7)? as u8], start)?;
                }
            } else if bits.read(1)? == 0 {
                let literal = 0x80 | bits.read(7)? as u8;
                self.append(&[literal], start)?;
            } else {
                let offset = copy_offset(&mut bits, large)?;
                let length = match_length(&mut bits, if large { 15 } else { 12 })?;
                self.copy_offset(offset, length, start)?;
            }
        }
        Ok(start..self.position)
    }

    fn copy_offset(&mut self, offset: usize, length: usize, start: usize) -> Result<()> {
        let size = self.bytes.len();
        if offset >= size {
            return Err(Error::Invalid("bulk copy offset"));
        }
        let source = self.position.wrapping_sub(offset) & (size - 1);
        self.copy_match(source, length, start)
    }

    fn copy_match(&mut self, source: usize, length: usize, start: usize) -> Result<()> {
        self.reserve_output(length, start)?;
        if length > self.bytes.len().saturating_sub(source) {
            return Err(Error::Invalid("bulk copy source"));
        }
        let end = self.position + length;
        while self.position < end {
            let remaining = end - self.position;
            // MS-RDPBCGR 3.1.8.2 requires a replicating copy. Each completed
            // block extends the available repetitions for the next copy.
            let count = if source < self.position {
                remaining.min(self.position - source)
            } else {
                remaining
            };
            self.bytes
                .copy_within(source..source + count, self.position);
            self.position += count;
            #[cfg(test)]
            {
                self.match_copies += 1;
            }
        }
        Ok(())
    }

    fn append(&mut self, literals: &[u8], start: usize) -> Result<()> {
        self.reserve_output(literals.len(), start)?;
        let end = self.position + literals.len();
        self.bytes[self.position..end].copy_from_slice(literals);
        self.position = end;
        #[cfg(test)]
        {
            self.literal_writes += 1;
        }
        Ok(())
    }

    fn reserve_output(&self, length: usize, start: usize) -> Result<()> {
        if length > self.bytes.len().saturating_sub(self.position) {
            return Err(Error::Limit("bulk history window"));
        }
        if length > self.max_output.saturating_sub(self.position - start) {
            return Err(Error::Limit("bulk output"));
        }
        Ok(())
    }
}

// The common leading `11` has already been consumed by the literal decoder.
fn copy_offset(bits: &mut Bits<'_>, large: bool) -> Result<usize> {
    if large && bits.read(1)? == 0 {
        Ok(2368 + bits.read(16)?)
    } else if bits.read(1)? == 0 {
        Ok(320 + bits.read(if large { 11 } else { 13 })?)
    } else if bits.read(1)? == 0 {
        Ok(64 + bits.read(8)?)
    } else {
        bits.read(6)
    }
}

fn match_length(bits: &mut Bits<'_>, maximum_bits: usize) -> Result<usize> {
    if bits.read(1)? == 0 {
        return Ok(3);
    }
    let mut width = 2;
    while bits.read(1)? != 0 {
        width += 1;
        if width > maximum_bits {
            return Err(Error::Invalid("bulk match length prefix"));
        }
    }
    Ok((1 << width) | bits.read(width)?)
}

struct Bits<'a> {
    bytes: &'a [u8],
    position: usize,
    length: usize,
}

impl<'a> Bits<'a> {
    fn new(bytes: &'a [u8]) -> Result<Self> {
        Ok(Self {
            bytes,
            position: 0,
            length: bytes
                .len()
                .checked_mul(8)
                .ok_or(Error::Limit("bulk input"))?,
        })
    }

    fn remaining(&self) -> usize {
        self.length - self.position
    }

    // The caller consumed the leading zero of a byte-aligned literal. In
    // both MPPC packages each following byte below 0x80 is another literal.
    fn aligned_low_literals(&mut self, limit: usize) -> &'a [u8] {
        let start = self.position / 8;
        let bytes = &self.bytes[start..];
        let end = bytes.len().min(limit);
        let count = bytes[1..end]
            .iter()
            .position(|byte| !byte.is_ascii())
            .map_or(end, |offset| 1 + offset);
        self.position = (start + count) * 8;
        &bytes[..count]
    }

    fn read(&mut self, mut count: usize) -> Result<usize> {
        if count > self.remaining() {
            return Err(Error::Truncated);
        }
        let mut value = 0;
        while count > 0 {
            let available = 8 - self.position % 8;
            let take = available.min(count);
            let mask = (1_usize << take) - 1;
            value = (value << take)
                | (usize::from(self.bytes[self.position / 8]) >> (available - take) & mask);
            self.position += take;
            count -= take;
        }
        Ok(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Fixed wire vectors derived from the example tokens in MS-RDPBCGR 3.1.8.2.3.
    const RDP4_EXAMPLE: &[u8] = &[
        0x66, 0x6f, 0x72, 0x2e, 0x77, 0x68, 0x6f, 0x6d, 0x2e, 0x74, 0x68, 0x65, 0x2e, 0x62, 0x65,
        0x6c, 0x6c, 0x2e, 0x74, 0x6f, 0x6c, 0x6c, 0x73, 0x2c, 0xf4, 0x37, 0x2e, 0xfa, 0x23, 0xd3,
        0x32, 0x90, 0x80,
    ];
    const RDP5_EXAMPLE: &[u8] = &[
        0x66, 0x6f, 0x72, 0x2e, 0x77, 0x68, 0x6f, 0x6d, 0x2e, 0x74, 0x68, 0x65, 0x2e, 0x62, 0x65,
        0x6c, 0x6c, 0x2e, 0x74, 0x6f, 0x6c, 0x6c, 0x73, 0x2c, 0xfa, 0x1b, 0x97, 0x7e, 0x88, 0xfa,
        0x66, 0x52, 0x10,
    ];

    fn wire(bits: &str) -> Vec<u8> {
        let mut bytes = vec![0; bits.len().div_ceil(8)];
        for (index, bit) in bits.bytes().enumerate() {
            assert!(matches!(bit, b'0' | b'1'));
            bytes[index / 8] |= (bit - b'0') << (7 - index % 8);
        }
        bytes
    }

    #[test]
    fn synchronous_consumers_read_decoded_packets_directly_from_shared_history() {
        for (flags, wire) in [(0x60, RDP4_EXAMPLE), (0x61, RDP5_EXAMPLE)] {
            let mut decoder = BulkDecoder::new(1024);
            let expected = b"for.whom.the.bell.tolls,.the.bell.tolls.for.thee!";
            let first = decoder.decode_borrowed(flags, wire).unwrap();
            assert_eq!(first, expected);
            let history = first.as_ptr();
            assert_eq!(history, decoder.history.bytes.as_ptr());
            let next = decoder.decode_borrowed(flags & !AT_FRONT, b".").unwrap();
            assert_eq!(next, b".");
            assert_eq!(next.as_ptr(), history.wrapping_add(expected.len()));
            let raw = b"plain";
            assert_eq!(
                decoder.decode_borrowed(0, raw).unwrap().as_ptr(),
                raw.as_ptr()
            );
        }
    }

    #[test]
    fn microsoft_example_decodes_with_both_packages() {
        let expected = b"for.whom.the.bell.tolls,.the.bell.tolls.for.thee!";
        for (flags, bytes) in [(0x60, RDP4_EXAMPLE), (0x61, RDP5_EXAMPLE)] {
            assert_eq!(
                BulkDecoder::new(1024)
                    .decode(flags, bytes)
                    .unwrap()
                    .as_ref(),
                expected
            );
        }
    }

    #[test]
    fn literal_high_bit_and_replicating_matches() {
        assert_eq!(
            BulkDecoder::new(32)
                .decode(0x60, &[0xb3, 0xab, 0])
                .unwrap()
                .as_ref(),
            &[0xe7, 0x56]
        );
        // X c d <offset=2, length=4> Y Z, with overlapping source and destination.
        let mut data = b"Xcd".to_vec();
        data.extend(wire("111100001010000101100101011010"));
        assert_eq!(
            BulkDecoder::new(32).decode(0x60, &data).unwrap().as_ref(),
            b"XcdcdcdYZ"
        );
    }

    #[test]
    fn aligned_literal_runs_copy_together_and_remain_available_to_the_next_packet() {
        for (flags, prefix) in [(0x20, "1111"), (0x21, "11111")] {
            let mut decoder = BulkDecoder::new(517);
            let literals: Vec<u8> = (0..=127).cycle().take(512).collect();
            let mut packet = literals.clone();
            // A nine-bit 0xe7, an unaligned eight-bit 0x56 and a three-byte match.
            packet.extend(wire(&format!("10110011101010110{prefix}0000110")));
            let mut expected = literals;
            expected.extend([0xe7, 0x56, 127, 0xe7, 0x56]);
            assert_eq!(decoder.decode_borrowed(flags, &packet).unwrap(), expected);
            let copy_last_three = wire(&format!("{prefix}0000110"));
            assert_eq!(
                decoder.decode_borrowed(flags, &copy_last_three).unwrap(),
                [127, 0xe7, 0x56]
            );
            assert_eq!(decoder.history.literal_writes, 3);
        }
    }

    #[test]
    fn long_mppc_matches_replicate_in_blocks_and_preserve_history() {
        for (flags, prefix) in [(0x20, "1111"), (0x21, "11111")] {
            let mut decoder = BulkDecoder::new(256);
            decoder.decode(flags | AT_FRONT, b"ABC").unwrap();
            // Offset 3, length 97: the last copy ends partway through a repetition.
            let token = wire(&format!("{prefix}000011111110100001"));
            let expected = b"ABC".repeat(33);
            assert_eq!(
                decoder.decode(flags, &token).unwrap().as_ref(),
                &expected[..97]
            );
            let copies = decoder.history.match_copies;
            let next = wire(&format!("{prefix}0000110"));
            assert_eq!(decoder.decode(flags, &next).unwrap().as_ref(), b"BCA");
            assert!(copies <= 6, "expanded 97 bytes in {copies} copy operations");
        }
    }

    #[test]
    fn rewound_mppc_match_can_overlap_a_source_ahead_of_the_cursor() {
        for (flags, offset) in [
            (0x60, format!("110{:013b}", 8191 - 320)),
            (0x61, format!("110{:016b}", 65535 - 2368)),
        ] {
            let mut decoder = BulkDecoder::new(32);
            decoder.decode(flags, b"ABCDEF").unwrap();
            let token = wire(&format!("{offset}1000")); // Copy four bytes from index one.
            assert_eq!(decoder.decode(flags, &token).unwrap().as_ref(), b"BCDE");
        }
    }

    #[test]
    fn uncompressed_payload_is_borrowed_without_altering_history() {
        let mut decoder = BulkDecoder::new(32);
        assert_eq!(decoder.decode(0x61, b"ABC").unwrap().as_ref(), b"ABC");
        let plain = b"raw";
        assert!(
            matches!(decoder.decode(0, plain).unwrap(), Cow::Borrowed(bytes) if std::ptr::eq(bytes.as_ptr(), plain.as_ptr()))
        );
        // RDP5 copy offset 3, length 3. Plain "raw" must not enter the history.
        assert_eq!(
            decoder.decode(0x21, &[0xf8, 0x60]).unwrap().as_ref(),
            b"ABC"
        );
    }

    #[test]
    fn at_front_preserves_history_but_flush_replaces_it_with_zeros() {
        let mut decoder = BulkDecoder::new(32);
        decoder.decode(0x61, b"ABC").unwrap();
        // Offset zero reads the still-valid previous contents at the new front.
        assert_eq!(decoder.decode(0x61, &[0xf8, 0]).unwrap().as_ref(), b"ABC");
        assert_eq!(
            decoder.decode(0x80, b"unencoded").unwrap().as_ref(),
            b"unencoded"
        );
        assert_eq!(decoder.decode(0x21, &[0xf8, 0]).unwrap().as_ref(), &[0; 3]);
        // Starting at zero can refer backwards to the valid zero-filled window tail.
        assert_eq!(
            decoder.decode(0xe1, &[0xf8, 0x60]).unwrap().as_ref(),
            &[0; 3]
        );
    }

    #[test]
    fn all_copy_offset_classes_and_large_match_lengths() {
        // Start with valid zero-filled history; each copy range fits the window.
        for (flags, bits) in [
            (0x60, "11110000110"),          // offset 3, length 3
            (0x60, "1110000000000"),        // offset 64, length 3
            (0x60, "11000000000000000"),    // offset 320, length 3
            (0x61, "111110000110"),         // offset 3, length 3
            (0x61, "11110000000000"),       // offset 64, length 3
            (0x61, "1110000000000000"),     // offset 320, length 3
            (0x61, "11000000000000000000"), // offset 2368, length 3
        ] {
            assert_eq!(
                BulkDecoder::new(1024)
                    .decode(flags, &wire(bits))
                    .unwrap()
                    .as_ref(),
                &[0; 3]
            );
        }
        // A single zero-offset match exercises the maximum RDP5 L-o-M encoding.
        let bits = "11111000000".to_owned() + "111111111111110" + "111111111111111";
        let decoded = BulkDecoder::new(HISTORY_BYTES)
            .decode(0x61, &wire(&bits))
            .unwrap()
            .into_owned();
        assert_eq!(decoded.len(), 65535);
        assert!(decoded.iter().all(|byte| *byte == 0));
    }

    #[test]
    fn output_and_history_limits_are_checked_before_writes() {
        for flags in [0x60, 0x61] {
            let mut decoder = BulkDecoder::new(3);
            assert_eq!(
                decoder.decode_borrowed(flags, b"abcd"),
                Err(Error::Limit("bulk output"))
            );
            assert!(decoder.decode_borrowed(flags, b"a").is_err());
        }
        let mut decoder = BulkDecoder::new(2);
        assert_eq!(
            decoder.decode(0x61, &[0xf8, 0]).unwrap_err(),
            Error::Limit("bulk output")
        );
        assert!(decoder.decode(0, b"a").is_err());
        let mut decoder = BulkDecoder::new(HISTORY_BYTES);
        decoder.decode(0x60, &vec![b'a'; 8191]).unwrap();
        assert_eq!(
            decoder.decode(0x20, b"bc").unwrap_err(),
            Error::Limit("bulk history window")
        );
        // Largest bit-encoded RDP4 offset exceeds the 8KiB history window.
        assert!(
            BulkDecoder::new(32)
                .decode(0x60, &wire("11011111111111110"))
                .is_err()
        );
        // A backwards reference may start in the tail but cannot read past it.
        assert!(BulkDecoder::new(32).decode(0x61, &[0xf8, 0x20]).is_err());
    }

    #[test]
    fn malformed_symbols_and_package_changes_fail_closed() {
        for data in [&[0x80][..], &[0xff], &[0xff, 0xff], &[0xc0]] {
            assert!(BulkDecoder::new(1024).decode(0x60, data).is_err());
        }
        for flags in [0x10, 0x40, 0x22, 0x23, 0x24] {
            assert!(BulkDecoder::new(1024).decode(flags, b"a").is_err());
        }
        let mut decoder = BulkDecoder::new(1024);
        decoder.decode(0x61, b"abc").unwrap();
        assert!(decoder.decode(0xe0, b"abc").is_err());
        assert!(decoder.decode(0x61, b"abc").is_err());
    }
}

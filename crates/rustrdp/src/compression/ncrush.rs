//! MS-RDPEGDI §3.1.8.1, RDP 6.0 bulk compression.

use super::{AT_FRONT, FLUSHED, HISTORY_BYTES, History};
use crate::{Error, Result};
use std::ops::Range;

// Canonical Huffman code lengths from MS-RDPEGDI §3.1.8.1.4, Tables 1 and 4.
// Expand at compile time so each symbol takes one lookup, shared by all sessions.
static LEC: [u16; 1 << 13] = huffman(&[
    6, 6, 6, 7, 7, 7, 7, 7, 7, 7, 7, 8, 8, 8, 8, 8, 8, 8, 9, 8, 9, 9, 9, 9, 8, 8, 9, 9, 9, 9, 9, 9,
    8, 9, 9, 10, 9, 9, 9, 9, 9, 9, 9, 10, 9, 10, 10, 10, 9, 9, 10, 9, 10, 9, 10, 9, 9, 9, 10, 10,
    9, 10, 9, 9, 8, 9, 9, 9, 9, 10, 10, 10, 9, 9, 10, 10, 10, 10, 10, 10, 9, 9, 10, 10, 10, 10, 10,
    10, 10, 9, 10, 10, 10, 10, 10, 10, 8, 10, 10, 10, 10, 10, 10, 10, 10, 10, 10, 10, 10, 10, 10,
    10, 9, 10, 10, 10, 10, 10, 10, 10, 9, 10, 10, 10, 10, 10, 10, 9, 7, 9, 9, 10, 9, 10, 10, 10, 9,
    10, 10, 10, 10, 10, 10, 10, 9, 10, 10, 10, 10, 10, 10, 10, 10, 10, 10, 10, 10, 10, 10, 10, 10,
    10, 10, 10, 10, 10, 10, 10, 10, 10, 10, 13, 10, 10, 10, 10, 10, 10, 11, 10, 10, 10, 10, 10, 10,
    10, 10, 10, 10, 10, 10, 10, 9, 10, 10, 10, 10, 10, 9, 10, 10, 10, 10, 10, 9, 10, 10, 10, 9, 10,
    10, 10, 10, 10, 10, 10, 10, 10, 10, 10, 10, 10, 10, 10, 9, 10, 10, 10, 10, 10, 10, 10, 10, 10,
    10, 10, 10, 10, 9, 10, 8, 9, 9, 10, 9, 10, 10, 10, 9, 10, 10, 10, 9, 9, 8, 7, 13, 13, 7, 7, 10,
    7, 7, 6, 6, 6, 6, 5, 6, 6, 6, 5, 6, 5, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 8, 5, 6, 7, 7,
]);
static LOM: [u16; 1 << 9] = huffman(&[
    4, 2, 3, 4, 3, 4, 4, 5, 4, 5, 5, 6, 6, 7, 7, 8, 7, 8, 8, 9, 9, 8, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9,
]);

// MS-RDPEGDI Table 6 gives the extra bit count and base length for each code.
// The last two Huffman codes have no defined length.
const LENGTHS: [(u8, usize); 30] = [
    (0, 2),
    (0, 3),
    (0, 4),
    (0, 5),
    (0, 6),
    (0, 7),
    (0, 8),
    (0, 9),
    (1, 10),
    (1, 12),
    (1, 14),
    (1, 16),
    (2, 18),
    (2, 22),
    (2, 26),
    (2, 30),
    (3, 34),
    (3, 42),
    (3, 50),
    (3, 58),
    (4, 66),
    (4, 82),
    (4, 98),
    (4, 114),
    (6, 130),
    (6, 194),
    (8, 258),
    (8, 514),
    (14, 2),
    (14, 2),
];

const fn huffman<const N: usize>(lengths: &[u8]) -> [u16; N] {
    let mut table = [0; N];
    let mut code = 0u16;
    let mut width = 1;
    while width <= N.ilog2() as u8 {
        code <<= 1;
        let mut symbol = 0;
        while symbol < lengths.len() {
            if lengths[symbol] == width {
                // Prefixes arrive least-significant bit first. Each unused high
                // bit can have either value without changing the current token.
                let mut index = (code.reverse_bits() >> (16 - width)) as usize;
                while index < N {
                    table[index] = ((symbol as u16) << 4) | (width as u16);
                    index += 1 << width;
                }
                code += 1;
            }
            symbol += 1;
        }
        width += 1;
    }
    table
}

impl History {
    pub(super) fn ncrush(
        &mut self,
        flags: u8,
        payload: &[u8],
        offsets: &mut [usize; 4],
    ) -> Result<Range<usize>> {
        if flags & (AT_FRONT | FLUSHED) == AT_FRONT {
            // Retain the most recent 32 KiB and leave the offset cache intact.
            let half = HISTORY_BYTES / 2;
            let begin = self
                .position
                .checked_sub(half)
                .ok_or(Error::Invalid("RDP 6.0 history slide"))?;
            self.bytes.copy_within(begin..self.position, 0);
            self.bytes[half..].fill(0);
            self.position = half;
        }
        let start = self.position;
        let mut stream = Stream {
            bytes: payload,
            bits: 0,
            available: 0,
        };
        loop {
            match stream.symbol(&LEC)? {
                byte @ 0..=255 => self.append(&[byte as u8], start)?,
                256 => return Ok(start..self.position),
                symbol => {
                    let offset = stream.offset(symbol, offsets)?;
                    let (width, base) = *LENGTHS
                        .get(stream.symbol(&LOM)?)
                        .ok_or(Error::Invalid("RDP 6.0 match length"))?;
                    let length = base + stream.read(width)?;
                    self.copy_offset(offset, length, start)?;
                }
            }
        }
    }
}

struct Stream<'a> {
    bytes: &'a [u8],
    bits: u32,
    available: u8,
}

impl Stream<'_> {
    fn offset(&mut self, symbol: usize, offsets: &mut [usize; 4]) -> Result<usize> {
        if symbol >= 289 {
            offsets.swap(0, symbol - 289);
        } else {
            // Table 3 groups offsets >= 4 into pairs of equally wide ranges.
            let index = symbol - 257;
            let offset = if index < 4 {
                index
            } else {
                let width = (index / 2 - 1) as u8;
                ((2 + index % 2) << width) + self.read(width)?
            };
            offsets.rotate_right(1);
            offsets[0] = offset;
        }
        Ok(offsets[0])
    }

    fn symbol<const N: usize>(&mut self, table: &[u16; N]) -> Result<usize> {
        // A short final code can be decoded with zero-padded lookahead, but
        // the entire code itself must be present on the wire.
        self.fill(N.ilog2() as u8);
        let entry = table[self.bits as usize & (N - 1)];
        if entry == 0 {
            return Err(Error::Invalid("RDP 6.0 Huffman code"));
        }
        self.read((entry & 15) as u8)?;
        Ok(usize::from(entry >> 4))
    }

    fn fill(&mut self, width: u8) {
        while self.available < width {
            let Some((&byte, rest)) = self.bytes.split_first() else {
                break;
            };
            self.bytes = rest;
            self.bits |= u32::from(byte) << self.available;
            self.available += 8;
        }
    }

    fn read(&mut self, width: u8) -> Result<usize> {
        self.fill(width);
        if width > self.available {
            return Err(Error::Truncated);
        }
        let value = self.bits & ((1 << width) - 1);
        self.bits >>= width;
        self.available -= width;
        Ok(value as usize)
    }
}

#[cfg(test)]
mod tests {
    use crate::{Error, compression::BulkDecoder};

    #[test]
    fn rdp6_freerdp_bells_stream() {
        // Interoperability vector from FreeRDP's TestFreeRDPCodecNCrush.
        let encoded = [
            0xfb, 0x1d, 0x7e, 0xe4, 0xda, 0xc7, 0x1d, 0x70, 0xf8, 0xa1, 0x6b, 0x1f, 0x7d, 0xc0,
            0xbe, 0x6b, 0xef, 0xb5, 0xef, 0x21, 0x87, 0xd0, 0xc5, 0xe1, 0x85, 0x71, 0xd4, 0x10,
            0x16, 0xe7, 0xda, 0xfb, 0x1d, 0x7e, 0xe4, 0xda, 0x47, 0x1f, 0xb0, 0xef, 0xbe, 0xbd,
            0xff, 0x2f,
        ];
        assert_eq!(
            BulkDecoder::new(1024)
                .decode_borrowed(0x22, &encoded)
                .unwrap(),
            b"for.whom.the.bell.tolls,.the.bell.tolls.for.thee!"
        );
    }

    #[test]
    fn cached_offsets_swap_with_the_front_across_packets() {
        let mut decoder = BulkDecoder::new(10);
        // Five literals, followed by matches (offset 5, len 3) and (offset 2, len 2).
        let seed = [0xe3, 0x27, 0x4c, 0x9c, 0xb4, 0x71, 0x21, 0xf9, 0xf8, 0xbf];
        assert_eq!(decoder.decode_borrowed(0x22, &seed).unwrap(), b"ABCDEABCBC");
        // Cache indices 1, 0, 1 must use offsets 5, 5, 2.
        let cached = [0xa1, 0xb0, 0xc2, 0xf8, 0xbf, 0];
        assert_eq!(
            decoder.decode_borrowed(0x22, &cached).unwrap(),
            b"ABCBCABCBC"
        );
        assert_eq!(decoder.decode_borrowed(0x82, b"raw").unwrap(), b"raw");
        // A flush must discard both the earlier text and the offset cache.
        let letters = [0xe3, 0x27, 0x4c, 0x9c, 0xb4, 0xf1, 0xff, 5];
        assert_eq!(decoder.decode_borrowed(0x22, &letters).unwrap(), b"ABCDE");
        assert_eq!(
            decoder
                .decode_borrowed(0x22, &[0x38, 0xfe, 0x2f, 0])
                .unwrap(),
            [0; 2]
        );
    }

    #[test]
    fn sliding_preserves_recent_bytes_and_cached_offsets() {
        let mut decoder = BulkDecoder::new(16387);
        // Five letters, followed by 16,382 more bytes copied with offset five.
        let seed = [
            0xe3, 0x27, 0x4c, 0x9c, 0xb4, 0x71, 0xe1, 0x1f, 0xfe, 0xff, 0xff, 2,
        ];
        let expected = b"ABCDE".repeat(6554);
        assert_eq!(
            decoder.decode_borrowed(0x22, &seed).unwrap(),
            &expected[..16387]
        );
        let repeat = [0xf8, 0x0f, 0xff, 0xff, 0x7f, 1];
        assert_eq!(
            decoder.decode_borrowed(0x22, &repeat).unwrap(),
            &expected[16387..32769]
        );
        assert_eq!(
            decoder
                .decode_borrowed(0x62, &[0x38, 0xfe, 0x2f, 0])
                .unwrap(),
            b"EA"
        );
    }

    #[test]
    fn invalid_codes_missing_end_and_impossible_slide_fail_closed() {
        for (flags, bytes) in [
            (0x22, &[0xff, 0xff][..]),         // unused prefix
            (0x22, &[5, 0xff, 0xfe, 0x2f]),    // undefined length code 30
            (0x22, &[5, 0xff, 0xff, 0x2f]),    // undefined length code 31
            (0x22, &[0x24, 0x41, 0x10, 0xff]), // truncated EOS
            (0x62, &[0x24, 0x41, 0x10, 0xff, 0x17, 0]),
        ] {
            let mut decoder = BulkDecoder::new(8);
            assert!(decoder.decode(flags, bytes).is_err());
            assert!(decoder.decode(0, b"ok").is_err());
        }
        assert_eq!(
            BulkDecoder::new(3).decode(0x22, &[0x24, 0x41, 0x10, 0xff, 0x17, 0]),
            Err(Error::Limit("bulk output"))
        );
    }
}

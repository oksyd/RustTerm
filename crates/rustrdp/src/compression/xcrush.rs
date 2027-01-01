//! MS-RDPEGDI §§2.2.2.4.1 and 3.1.8.2, RDP 6.1 chained compression.

use super::{AT_FRONT, COMPRESSED, FLUSHED, HISTORY_BYTES, History};
use crate::{Error, Result, wire::Reader};
use std::ops::Range;

pub(super) const HISTORY: usize = 2_000_000;
pub(super) const BLOCK: usize = 16_382;

const L1_COMPRESSED: u8 = 0x01;
const L1_NO_COMPRESSION: u8 = 0x02;
const L1_PACKET_AT_FRONT: u8 = 0x04;
const L1_INNER_COMPRESSION: u8 = 0x10;
const TYPE_64K: u8 = 0x01;

struct Block<'a> {
    matches: &'a [[u8; 8]],
    literals: &'a [u8],
}

impl<'a> Block<'a> {
    fn read(flags: u8, data: &'a [u8]) -> Result<Self> {
        let mut input = Reader::new(data);
        let count = match flags & !(L1_PACKET_AT_FRONT | L1_INNER_COMPRESSION) {
            L1_NO_COMPRESSION => 0,
            L1_COMPRESSED => {
                let count = usize::from(input.u16_le()?);
                if count == 0 {
                    return Err(Error::Invalid("RDP 6.1 match count"));
                }
                count
            }
            _ => return Err(Error::Invalid("RDP 6.1 compression flags")),
        };
        Ok(Self {
            matches: input.take(count * 8)?.as_chunks().0,
            literals: input.remaining(),
        })
    }

    fn output_len(&self) -> usize {
        self.matches.iter().fold(self.literals.len(), |n, m| {
            n.saturating_add(usize::from(u16::from_le_bytes([m[0], m[1]])))
        })
    }
}

impl History {
    pub(super) fn xcrush(
        &mut self,
        payload: &[u8],
        inner: &mut History,
        freerdp: bool,
    ) -> Result<Range<usize>> {
        let &[flags, level2_flags, ref data @ ..] = payload else {
            return Err(Error::Truncated);
        };
        // Level2ComprFlags has no meaning unless L1_INNER_COMPRESSION is set.
        let data = if flags & L1_INNER_COMPRESSION != 0 {
            inner.level2(level2_flags, data)?
        } else {
            data
        };
        let block = Block::read(flags, data)?;
        if flags & L1_PACKET_AT_FRONT != 0 {
            // MS-RDPEGDI 3.1.8.2.3 clears the window. FreeRDP 3.33.1's
            // xcrush_compress_l1 instead rewinds when the next block plus
            // eight bytes no longer fits, and can match the previous tail.
            if freerdp
                && flags & L1_INNER_COMPRESSION != 0
                && block.output_len().saturating_add(8) > HISTORY - self.position
            {
                self.rewind();
            } else {
                self.flush();
            }
        }
        let start = self.position;
        self.expand_block(block, start)?;
        Ok(start..self.position)
    }

    fn level2<'a>(&'a mut self, flags: u8, payload: &'a [u8]) -> Result<&'a [u8]> {
        if flags & !(COMPRESSED | AT_FRONT | FLUSHED | TYPE_64K) != 0
            || flags & COMPRESSED != 0 && flags & TYPE_64K == 0
            || flags & AT_FRONT != 0 && flags & COMPRESSED == 0
        {
            return Err(Error::Invalid("RDP 6.1 inner compression flags"));
        }
        if flags & FLUSHED != 0 {
            self.flush();
        }
        if flags & COMPRESSED == 0 {
            return Ok(payload);
        }
        if self.bytes.is_empty() {
            // The intermediate stream includes match descriptors, not just final output.
            *self = Self::new(HISTORY_BYTES, HISTORY_BYTES);
        }
        let range = self.mppc(flags, payload)?;
        Ok(&self.bytes[range])
    }

    fn expand_block(&mut self, block: Block<'_>, start: usize) -> Result<()> {
        let mut literals = Reader::new(block.literals);
        for detail in block.matches {
            let mut entry = Reader::new(detail);
            let length = usize::from(entry.u16_le()?);
            let output = usize::from(entry.u16_le()?);
            let source = entry.u32_le()? as usize;
            if length == 0 || output < self.position - start {
                return Err(Error::Invalid("RDP 6.1 match"));
            }
            let gap = output - (self.position - start);
            self.append(literals.take(gap)?, start)?;
            self.copy_match(source, length, start)?;
        }
        self.append(literals.remaining(), start)
    }
}

#[cfg(test)]
mod tests {
    use crate::{Error, compression::BulkDecoder};

    #[test]
    fn rdp61_microsoft_chained_packets() {
        // MS-RDPEGDI §4.7. The second level's input consists of MPPC low literals.
        let mut decoder = BulkDecoder::new(32);
        assert_eq!(
            decoder
                .decode_borrowed(0x23, b"\x16\x80abcdefghij")
                .unwrap(),
            b"abcdefghij"
        );
        let second = [
            0x11, 0x21, 2, 0, 9, 0, 5, 0, 3, 0, 0, 0, 4, 0, 14, 0, 0, 0, 0, 0, b'k', b'l', b'm',
            b'n', b'o', b'u',
        ];
        assert_eq!(
            decoder.decode(0x23, &second).unwrap().as_ref(),
            b"klmnodefghijklabcdu"
        );
    }

    #[test]
    fn freerdp_mppc_output_becomes_a_level_one_match() {
        // Two consecutive packets generated by FreeRDP's xcrush_compress.
        let packets: [&[u8]; 2] = [
            &[
                0x12, 0x61, 0x41, 0x42, 0x43, 0x44, 0x41, 0xf8, 0x95, 0xf2, 0x32, 0xfa, 0x1c, 0x5f,
                0x73, 0xbb, 0xf8, 0x7a, 0x5e, 0x10, 0xc5, 0x04,
            ],
            &[0x11, 0, 1, 0, 0x80, 0, 0, 0, 0, 0, 0, 0, b'B'],
        ];
        let mut decoder = BulkDecoder::new(129);
        for (packet, suffix) in packets.into_iter().zip(*b"AB") {
            let mut expected = b"ABCD".repeat(32);
            expected.push(suffix);
            assert_eq!(decoder.decode_borrowed(0x23, packet).unwrap(), expected);
        }
    }

    #[test]
    fn level_one_and_mppc_flush_independently() {
        let mut decoder = BulkDecoder::new(6);
        let copy_first = [1, 0xff, 1, 0, 3, 0, 0, 0, 0, 0, 0, 0];
        assert_eq!(
            decoder.decode_borrowed(0x23, b"\x12\x61ABC").unwrap(),
            b"ABC"
        );
        // The L1-only packet ignores its invalid Level2ComprFlags.
        assert_eq!(decoder.decode_borrowed(0x23, &copy_first).unwrap(), b"ABC");
        // An L1 reset preserves MPPC history. Copy offset 3, length 3.
        assert_eq!(
            decoder
                .decode_borrowed(0x23, &[0x16, 0x21, 0xf8, 0x60])
                .unwrap(),
            b"ABC"
        );
        assert_eq!(
            decoder
                .decode_borrowed(0x23, &[0x12, 0xa1, 0xf8, 0x60])
                .unwrap(),
            [0; 3]
        );
        assert_eq!(decoder.decode_borrowed(0x23, &copy_first).unwrap(), b"ABC");
        decoder.decode_borrowed(0x23, b"\x06\x00Z").unwrap();
        let mut copy_old = copy_first;
        copy_old[8] = 6; // Bytes 6..9 were populated before the L1 reset.
        assert_eq!(decoder.decode_borrowed(0x23, &copy_old).unwrap(), [0; 3]);
        decoder.decode_borrowed(0x83, b"raw").unwrap();
        assert_eq!(decoder.decode_borrowed(0x23, &copy_first).unwrap(), [0; 3]);
    }

    #[test]
    fn absolute_history_offsets_overlap_and_extend_beyond_64k() {
        let mut decoder = BulkDecoder::new(16_382);
        let mut literals = vec![2, 0];
        literals.resize(16_384, b'a');
        for _ in 0..5 {
            decoder.decode_borrowed(0x23, &literals).unwrap();
        }
        // Source 81,910 is the two literals in this same packet.
        let packet = [1, 0, 1, 0, 5, 0, 2, 0, 0xf6, 0x3f, 1, 0, b'Y', b'Z'];
        assert_eq!(decoder.decode_borrowed(0x23, &packet).unwrap(), b"YZYZYZY");
    }

    #[test]
    fn malformed_headers_and_out_of_bounds_matches_are_rejected() {
        for packet in [
            &[1][..],
            &[3, 0],
            &[0, 0],
            &[0x12, 0x23],
            &[0x12, 0x21, 0xf8],
            &[1, 0, 0, 0],
            &[1, 0, 0xff, 0xff],
            &[1, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            &[1, 0, 1, 0, 3, 0, 4, 0, 0, 0, 0, 0],
            &[1, 0, 1, 0, 3, 0, 0, 0, 0xff, 0xff, 0xff, 0xff],
            &[1, 0, 2, 0, 3, 0, 0, 0, 0, 0, 0, 0, 2, 0, 1, 0, 0, 0, 0, 0],
        ] {
            assert!(
                BulkDecoder::new(100).decode(0x23, packet).is_err(),
                "{packet:?}"
            );
        }
        for (limit, length) in [(usize::MAX, 16383u16), (9, 10)] {
            let [lo, hi] = length.to_le_bytes();
            assert_eq!(
                BulkDecoder::new(limit).decode(0x23, &[1, 0, 1, 0, lo, hi, 0, 0, 0, 0, 0, 0]),
                Err(Error::Limit("bulk output"))
            );
        }
    }
}

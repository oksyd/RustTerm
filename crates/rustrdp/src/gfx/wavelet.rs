//! Integer transforms shared by the RemoteFX and progressive bitmap codecs.

use crate::{Error, Result, wire::Reader};
#[cfg(test)]
mod tests;

#[cfg(test)]
thread_local! {
    pub(super) static CHROMA_TERMS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(super) type Quant = [u8; 10];
pub(super) const QUANT_ORDER: [usize; 10] = [8, 7, 9, 5, 4, 6, 2, 1, 3, 0];

pub(super) fn quant(reader: &mut Reader<'_>) -> Result<Quant> {
    let mut values = [0; 10];
    for pair in values.as_chunks_mut::<2>().0 {
        let byte = reader.u8()?;
        pair[0] = byte & 15;
        pair[1] = byte >> 4;
    }
    Ok(values)
}

pub(super) fn bands(extrapolate: bool) -> [(usize, usize); 10] {
    let sizes = if extrapolate {
        [1023, 1023, 961, 272, 272, 256, 72, 72, 64, 81]
    } else {
        [1024, 1024, 1024, 256, 256, 256, 64, 64, 64, 64]
    };
    let mut offset = 0;
    sizes.map(|length| {
        let band = (offset, length);
        offset += length;
        band
    })
}

pub(super) struct Bits<'a> {
    data: &'a [u8],
    // Unconsumed bits are left-aligned; unused low bits are always zero.
    word: u64,
    available: u32,
}
impl<'a> Bits<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            word: 0,
            available: 0,
        }
    }

    // Called with fewer than 31 cached bits. One refill suffices for every
    // fixed-width field; adjacent Rice, raw and SRL fields share the rest.
    fn refill(&mut self) {
        let (word, bytes) = if let Some((head, rest)) = self.data.split_first_chunk::<4>() {
            self.data = rest;
            (*head, 4)
        } else {
            let mut tail = [0; 4];
            let len = self.data.len();
            tail[..len].copy_from_slice(self.data);
            self.data = &[];
            (tail, len)
        };
        #[cfg(test)]
        tests::SOURCE_BYTE_READS.update(|n| n + bytes);
        self.word |= u64::from(u32::from_be_bytes(word)) << (32 - self.available);
        self.available += bytes as u32 * 8;
    }

    pub fn read(&mut self, count: u32) -> Result<u32> {
        if count == 0 {
            return Ok(0);
        }
        if count > 31 {
            return Err(Error::Truncated);
        }
        if count > self.available {
            if self.data.len() < (count - self.available).div_ceil(8) as usize {
                return Err(Error::Truncated);
            }
            self.refill();
        }
        let value = (self.word >> (64 - count)) as u32;
        self.word <<= count;
        self.available -= count;
        Ok(value)
    }
    pub fn remaining(&self) -> usize {
        self.data.len() * 8 + self.available as usize
    }

    fn rice_quotient(&mut self) -> Result<u32> {
        let mut quotient = 0;
        loop {
            if self.available == 0 {
                if self.data.is_empty() {
                    return Err(Error::Truncated);
                }
                self.refill();
            }
            let ones = self.word.leading_ones();
            quotient += ones;
            if quotient > 65535 {
                return Err(Error::Invalid("RemoteFX Rice code"));
            }
            if ones < self.available {
                self.word <<= ones + 1;
                self.available -= ones + 1;
                return Ok(quotient);
            }
            self.word = 0;
            self.available = 0;
        }
    }
}

fn rice(bits: &mut Bits<'_>, parameter: &mut u32) -> Result<u32> {
    let k = *parameter >> 3;
    let quotient = bits.rice_quotient()?;
    let value = (quotient << k) | bits.read(k)?;
    *parameter = if quotient == 0 {
        parameter.saturating_sub(2)
    } else if quotient > 1 {
        (*parameter + quotient).min(80)
    } else {
        *parameter
    };
    if value > 65535 {
        return Err(Error::Invalid("RemoteFX coefficient"));
    }
    Ok(value)
}

fn signed(value: u32) -> i32 {
    if value & 1 == 0 {
        (value / 2) as i32
    } else {
        -(value.div_ceil(2) as i32)
    }
}

/// Decode into a dense plane for callers that transform the coefficients in place.
pub(super) fn rlgr(data: &[u8], pair_mode: bool, output: &mut [i32]) -> Result<()> {
    if rlgr_plane(data, pair_mode, output)?.is_none() {
        output.fill(0);
    }
    Ok(())
}

/// MS-RDPRFX 3.1.8.1.7. Returns `None` without writing scratch when the first
/// zero run covers the entire plane. Any shorter first run emits a nonzero coefficient.
pub(super) fn rlgr_plane<'a>(
    data: &[u8],
    pair_mode: bool,
    output: &'a mut [i32],
) -> Result<Option<&'a mut [i32]>> {
    if data.is_empty() {
        return Err(Error::Truncated);
    }
    let mut bits = Bits::new(data);
    let mut index = 0usize;
    let mut run_parameter = 8u32;
    let mut rice_parameter = 8u32;
    while index < output.len() {
        let mut k = run_parameter >> 3;
        if k != 0 {
            let mut zeros = 0usize;
            loop {
                if bits.read(1)? == 1 {
                    zeros += bits.read(k)? as usize;
                    break;
                }
                zeros += 1usize << k;
                run_parameter = (run_parameter + 4).min(80);
                k = run_parameter >> 3;
                // A final all-zero run need not encode a nonzero coefficient.
                if zeros >= output.len() - index {
                    break;
                }
            }
            let end = index.saturating_add(zeros).min(output.len());
            if index == 0 && end == output.len() {
                return Ok(None);
            }
            output[index..end].fill(0);
            index = end;
            if index == output.len() {
                break;
            }
            let negative = bits.read(1)? != 0;
            let magnitude = rice(&mut bits, &mut rice_parameter)? + 1;
            if magnitude > 32768 {
                return Err(Error::Invalid("RemoteFX run coefficient"));
            }
            output[index] = if negative {
                -(magnitude as i32)
            } else {
                magnitude as i32
            };
            index += 1;
            run_parameter = run_parameter.saturating_sub(6);
        } else {
            let value = rice(&mut bits, &mut rice_parameter)?;
            if pair_mode {
                let first = bits.read(32 - value.leading_zeros())?;
                let second = value
                    .checked_sub(first)
                    .ok_or(Error::Invalid("RemoteFX coefficient pair"))?;
                run_parameter = if first == 0 && second == 0 {
                    (run_parameter + 6).min(80)
                } else if first != 0 && second != 0 {
                    run_parameter.saturating_sub(6)
                } else {
                    run_parameter
                };
                for value in [first, second] {
                    if index < output.len() {
                        output[index] = signed(value);
                        index += 1;
                    }
                }
            } else {
                run_parameter = if value == 0 {
                    (run_parameter + 3).min(80)
                } else {
                    run_parameter.saturating_sub(3)
                };
                output[index] = signed(value);
                index += 1;
            }
        }
    }
    Ok((index != 0).then_some(output))
}

pub(super) fn differential(values: &mut [i32], extrapolate: bool) -> Result<()> {
    let (start, length) = bands(extrapolate)[9];
    for index in start + 1..start + length {
        values[index] = values[index]
            .checked_add(values[index - 1])
            .ok_or(Error::Invalid("RemoteFX LL differential"))?;
    }
    Ok(())
}

pub(super) fn scale(value: i32, shift: u8) -> Result<i32> {
    let scaled = i64::from(value)
        .checked_shl(u32::from(shift))
        .ok_or(Error::Invalid("RemoteFX quantization shift"))?;
    i32::try_from(scaled).map_err(|_| Error::Invalid("RemoteFX quantized coefficient"))
}

pub(super) fn dequantize(values: &mut [i32], quant: Quant, extrapolate: bool) -> Result<()> {
    for (band, (start, length)) in bands(extrapolate).into_iter().enumerate() {
        let shift = quant[QUANT_ORDER[band]]
            .checked_sub(1)
            .ok_or(Error::Invalid("RemoteFX quantization"))?;
        for value in &mut values[start..start + length] {
            *value = scale(*value, shift)?;
        }
    }
    Ok(())
}

fn narrow(value: i64) -> i32 {
    value.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

fn synthesize(low: &[i32], high: &[i32], reduced: bool, output: &mut [i32]) {
    let half = |value: i64| if reduced { value / 2 } else { (value + 1) >> 1 };
    let even_count = output.len().div_ceil(2);
    for index in 0..even_count {
        let left = high[index.saturating_sub(1)];
        let right = high
            .get(index)
            .copied()
            .unwrap_or_else(|| if low.len() > high.len() + 1 { 0 } else { left });
        output[index * 2] =
            narrow(i64::from(low[index]) - half(i64::from(left) + i64::from(right)));
    }
    for index in 0..output.len() / 2 {
        let left = i64::from(output[index * 2]);
        if index == high.len() {
            output[index * 2 + 1] = narrow((left + i64::from(low[index + 1])) / 2);
        } else {
            let right = i64::from(
                output
                    .get(index * 2 + 2)
                    .copied()
                    .unwrap_or(output[index * 2]),
            );
            let middle = if reduced {
                (left + right) / 2
            } else {
                (left + right) >> 1
            };
            output[index * 2 + 1] = narrow(middle + 2 * i64::from(high[index]));
        }
    }
}

// With zero detail bands the lifting stages repeat a constant LL3 exactly.
pub(super) fn constant_level<const SHIFT: u32>(values: &[i32], extrapolate: bool) -> Option<i32> {
    let (details, ll3) = values.split_at(bands(extrapolate)[9].0);
    let level = ll3[0] >> SHIFT;
    (ll3.iter().all(|&value| value >> SHIFT == level)
        && details.iter().all(|&value| value >> SHIFT == 0))
    .then_some(level)
}

pub(super) fn inverse(
    values: &mut [i32],
    extrapolate: bool,
    intermediate: &mut Vec<i32>,
) -> Option<i32> {
    if let Some(level) = constant_level::<0>(values, extrapolate) {
        if level != 0 {
            values[..bands(extrapolate)[9].0].fill(level);
        }
        return Some(level);
    }
    inverse_varying(values, extrapolate, intermediate);
    None
}

pub(super) fn inverse_varying(values: &mut [i32], extrapolate: bool, intermediate: &mut Vec<i32>) {
    let stages = if extrapolate {
        [(3807, 9, 8), (3007, 17, 16), (0, 33, 31)]
    } else {
        [(3840, 8, 8), (3072, 16, 16), (0, 32, 32)]
    };
    intermediate.resize(4096, 0);
    for (start, low, high) in stages {
        let size = low + high;
        let source = &values[start..start + size * size];
        let lh = low * high;
        let hh = lh * 2;
        let ll = hh + high * high;
        for y in 0..size {
            let (low_start, high_start) = if y < low {
                (ll + y * low, y * high)
            } else {
                ((y - low) * low + lh, (y - low) * high + hh)
            };
            synthesize(
                &source[low_start..low_start + low],
                &source[high_start..high_start + high],
                extrapolate,
                &mut intermediate[y * size..(y + 1) * size],
            );
        }
        synthesize_vertical(
            &intermediate[..size * size],
            low,
            high,
            extrapolate,
            &mut values[start..start + size * size],
        );
    }
}

// Apply the vertical lifting steps across contiguous rows. Each lane has the
// same arithmetic as synthesize(), without gathering and scattering columns.
fn synthesize_vertical(input: &[i32], low: usize, high: usize, reduced: bool, output: &mut [i32]) {
    let size = low + high;
    let row = |y: usize| &input[y * size..(y + 1) * size];
    let zero = [0; 64];
    for y in 0..size.div_ceil(2) {
        let left = row(low + y.saturating_sub(1));
        let right = if y < high {
            row(low + y)
        } else if low > high + 1 {
            &zero[..size]
        } else {
            row(low + high - 1)
        };
        let even = &mut output[2 * y * size..(2 * y + 1) * size];
        for (((target, value), left), right) in even.iter_mut().zip(row(y)).zip(left).zip(right) {
            let sum = i64::from(*left) + i64::from(*right);
            let half = if reduced { sum / 2 } else { (sum + 1) >> 1 };
            *target = narrow(i64::from(*value) - half);
        }
    }
    for y in 0..size / 2 {
        let (before, rest) = output.split_at_mut((2 * y + 1) * size);
        let left = &before[before.len() - size..];
        let (odd, after) = rest.split_at_mut(size);
        if y == high {
            for ((target, left), extra) in odd.iter_mut().zip(left).zip(row(y + 1)) {
                *target = narrow((i64::from(*left) + i64::from(*extra)) / 2);
            }
        } else {
            let right = if after.is_empty() {
                left
            } else {
                &after[..size]
            };
            for (((target, left), right), detail) in
                odd.iter_mut().zip(left).zip(right).zip(row(low + y))
            {
                let sum = i64::from(*left) + i64::from(*right);
                let middle = if reduced { sum / 2 } else { sum >> 1 };
                *target = narrow(middle + 2 * i64::from(*detail));
            }
        }
    }
}

pub(super) fn render_tile(
    components: &mut [Vec<i32>; 3],
    extrapolate: bool,
    intermediate: &mut Vec<i32>,
    pixels: &mut Vec<u8>,
) {
    let levels = components
        .each_mut()
        .map(|values| inverse(values, extrapolate, intermediate));
    render_pixels(components, levels, pixels);
}

pub(super) fn render_pixels(
    components: &[Vec<i32>; 3],
    levels: [Option<i32>; 3],
    pixels: &mut Vec<u8>,
) {
    pixels.resize(4096 * 4, 0);
    let (pixels, _) = pixels.as_chunks_mut::<4>();
    let [luma, cb, cr] = components;
    if let [level, Some(cb), Some(cr)] = levels {
        let offsets = chroma_offsets(cb, cr);
        if let Some(y) = level {
            pixels.fill(opaque_bgra(y, offsets));
        } else {
            for (pixel, &y) in pixels.iter_mut().zip(luma.iter()) {
                *pixel = opaque_bgra(y, offsets);
            }
        }
        return;
    }
    for (((pixel, &y), &cb), &cr) in pixels
        .iter_mut()
        .zip(luma.iter())
        .zip(cb.iter())
        .zip(cr.iter())
    {
        *pixel = opaque_bgra(y, chroma_offsets(cb, cr));
    }
}

fn chroma_offsets(cb: i32, cr: i32) -> [i64; 3] {
    #[cfg(test)]
    CHROMA_TERMS.update(|count| count + 1);
    let (cb, cr) = (i64::from(cb), i64::from(cr));
    [116130 * cb, -22554 * cb - 46802 * cr, 91916 * cr]
}

fn opaque_bgra(y: i32, offsets: [i64; 3]) -> [u8; 4] {
    let y = (i64::from(y) + 4096) * 65536;
    let [b, g, r] = offsets.map(|offset| ((y + offset) >> 21).clamp(0, 255) as u8);
    [b, g, r, 255]
}

pub(super) fn block<'a>(reader: &mut Reader<'a>) -> Result<(u16, Reader<'a>)> {
    let kind = reader.u16_le()?;
    let length = reader.u32_le()? as usize;
    if length < 6 {
        return Err(Error::Invalid("RemoteFX block length"));
    }
    Ok((kind, Reader::new(reader.take(length - 6)?)))
}

//! Pixel-centred bilinear sampling for MS-RDPEGFX 2.2.2.22. Each axis is
//! computed once per mapping, with no intermediate desktop-sized image.

use crate::graphics::{Damage, DamageRegions};

pub(crate) struct Scale {
    x: Vec<Sample>,
    y: Vec<Sample>,
}

struct Sample {
    first: u16,
    last: u16,
    weight: u16,
}

fn axis(source: u16, target: u16) -> Vec<Sample> {
    let n = u64::from(source);
    let m = u64::from(target);
    (0..m)
        .map(|i| {
            // ((i + 0.5) * source / target - 0.5), rounded to 8 fractional bits.
            let position = (((2 * i + 1) * n * 128 + m / 2) / m)
                .saturating_sub(128)
                .min((n - 1) * 256);
            Sample {
                first: (position / 256) as u16,
                last: position.div_ceil(256) as u16,
                weight: (position % 256) as u16,
            }
        })
        .collect()
}

fn affected(axis: &[Sample], first: u16, length: u16) -> (u16, u16) {
    let start = axis.partition_point(|s| s.last < first);
    let end = axis.partition_point(|s| s.first < first + length);
    (start as u16, (end - start) as u16)
}

impl Scale {
    pub(super) fn new(source: (u16, u16), target: (u16, u16)) -> Self {
        Self {
            x: axis(source.0, target.0),
            y: axis(source.1, target.1),
        }
    }

    pub(crate) fn project(&self, source: &DamageRegions) -> DamageRegions {
        let mut output = DamageRegions::default();
        for d in source.regions() {
            let (x, width) = affected(&self.x, d.x, d.width);
            let (y, height) = affected(&self.y, d.y, d.height);
            output.add(Damage {
                x,
                y,
                width,
                height,
            });
        }
        output
    }

    pub(crate) fn row(
        &self,
        pixels: &[[u8; 4]],
        stride: usize,
        x: usize,
        y: usize,
        dest: &mut [[u8; 4]],
    ) {
        self.sample::<false>(pixels, stride, x, y, dest);
    }
    pub(super) fn sample<const ALPHA: bool>(
        &self,
        pixels: &[[u8; 4]],
        stride: usize,
        x: usize,
        y: usize,
        dest: &mut [[u8; 4]],
    ) {
        let row = &self.y[y];
        let top = &pixels[usize::from(row.first) * stride..];
        let bottom = &pixels[usize::from(row.last) * stride..];
        let wy = u32::from(row.weight);
        for (out, col) in dest.iter_mut().zip(&self.x[x..]) {
            let left = usize::from(col.first);
            let right = usize::from(col.last);
            let wx = u32::from(col.weight);
            for c in 0..if ALPHA { 4 } else { 3 } {
                let blend = |line: &[[u8; 4]]| {
                    u32::from(line[left][c]) * (256 - wx) + u32::from(line[right][c]) * wx
                };
                out[c] = ((blend(top) * (256 - wy) + blend(bottom) * wy + 32768) >> 16) as u8;
            }
            if !ALPHA {
                out[3] = 255;
            }
        }
    }
}

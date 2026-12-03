//! Stateful RemoteFX Progressive decoding, MS-RDPEGFX 2.2.4.2 and 3.3.8.2.

use std::collections::{BTreeMap, BTreeSet, btree_map::Entry};
use std::time::{Duration, Instant};

use super::{
    Rect,
    wavelet::{self, Bits, QUANT_ORDER, Quant},
};
use crate::{Error, Result, wire::Reader};

#[cfg(feature = "parallel")]
mod raster;

const TILE_BYTES: usize = 4096 * (3 * 4 + 4);
const PASS_BYTES: usize = 4096 * 3;
// Account for each persistent tile-to-codec association and its map entry.
const TILE_CONTEXT_BYTES: usize = 128;
const MAX_MASKS: usize = 65_536;
type Position = (u16, u16);

pub(super) struct Tile<'a> {
    pub x_idx: u16,
    pub y_idx: u16,
    pub pixels: &'a [u8],
    pub update_rectangles: &'a [Rect],
}

struct Pass {
    signs: [Vec<i8>; 3],
    positions: [Quant; 3],
}

struct StoredTile {
    // Q6 retains half-Q5 values when the base quantization factor is zero.
    // Reference coefficients must survive successive difference/upgrade passes.
    current: [Vec<i32>; 3],
    pixels: Vec<u8>,
    needs_render: bool,
    pass: Option<Pass>,
    extrapolate: bool,
    frame: Option<u64>,
}

impl StoredTile {
    fn take_dirty(&mut self, frame: u64) -> bool {
        self.frame == Some(frame) && std::mem::take(&mut self.needs_render)
    }

    fn render(&mut self, components: &mut [Vec<i32>; 3], intermediate: &mut Vec<i32>) {
        let levels = self
            .current
            .each_ref()
            .map(|values| wavelet::constant_level::<1>(values, self.extrapolate));
        let flat_chroma = levels[1].is_some() && levels[2].is_some();
        for ((values, reference), level) in components.iter_mut().zip(&self.current).zip(levels) {
            // With constant chroma the color transform consumes flat planes as scalars.
            // Mixed chroma uses three contiguous planes for the per-pixel conversion.
            values.clear();
            if let Some(level) = level {
                if !flat_chroma {
                    values.resize(reference.len(), level);
                }
            } else {
                values.extend(reference.iter().map(|value| value >> 1));
                wavelet::inverse_varying(values, self.extrapolate, intermediate);
            }
        }
        wavelet::render_pixels(components, levels, &mut self.pixels);
    }

    fn bytes(&self) -> usize {
        TILE_BYTES + usize::from(self.pass.is_some()) * PASS_BYTES
    }

    fn discard_pass(&mut self, bytes: &mut usize) {
        if self.pass.take().is_some() {
            *bytes -= PASS_BYTES;
        }
    }
}

struct Surface {
    width: u16,
    height: u16,
    tiles: BTreeMap<Position, StoredTile>,
    contexts: BTreeSet<u32>,
    masks: BTreeMap<Position, Vec<Rect>>,
    // Regions establish tile associations for the lifetime of a codec context.
    // A tile may be supplied by another context in a later graphics frame;
    // clipping masks and frame boundaries must not erase those associations.
    tile_contexts: BTreeMap<Position, BTreeSet<u32>>,
}

impl Surface {
    fn render(
        &mut self,
        frame: u64,
        components: &mut [Vec<i32>; 3],
        intermediate: &mut Vec<i32>,
        #[cfg(feature = "parallel")] pool: Option<&rayon_core::ThreadPool>,
        mut now: impl FnMut() -> Instant,
    ) -> (u64, Duration) {
        #[cfg(feature = "parallel")]
        if let Some(pool) = pool
            && let Some(mut batch) = self.raster_batch(frame)
        {
            if batch.is_empty() {
                return (0, Duration::ZERO);
            }
            let start = now();
            raster::draw(&mut batch, pool, components, intermediate);
            return (batch.len() as u64, now() - start);
        }
        let mut start = None;
        let mut count = 0;
        for position in self.masks.keys() {
            if let Some(tile) = self.tiles.get_mut(position)
                && tile.take_dirty(frame)
            {
                start.get_or_insert_with(&mut now);
                tile.render(components, intermediate);
                count += 1;
            }
        }
        (count, start.map(|start| now() - start).unwrap_or_default())
    }

    fn delete_context(&mut self, context: u32, bytes: &mut usize) {
        if !self.contexts.remove(&context) {
            return;
        }
        *bytes -= 64;
        self.tile_contexts.retain(|position, contexts| {
            if contexts.remove(&context) {
                *bytes -= TILE_CONTEXT_BYTES;
            }
            // MS-RDPEGFX 3.3.1.2: release refinement state with the last owner.
            if contexts.is_empty()
                && let Some(tile) = self.tiles.get_mut(position)
            {
                tile.discard_pass(bytes);
            }
            !contexts.is_empty()
        });
    }

    fn tile_context_bytes(&self) -> usize {
        self.tile_contexts
            .values()
            .map(BTreeSet::len)
            .sum::<usize>()
            * TILE_CONTEXT_BYTES
    }
}

pub(super) struct Decoder {
    surfaces: BTreeMap<u16, Surface>,
    components: [Vec<i32>; 3],
    intermediate: Vec<i32>,
    #[cfg(feature = "parallel")]
    raster_pool: Option<std::sync::Arc<rayon_core::ThreadPool>>,
    bytes: usize,
    max_bytes: usize,
    masks: usize,
    frame: u64,
    in_frame: bool,
}

impl Decoder {
    #[cfg(feature = "parallel")]
    pub(super) fn set_raster_pool(&mut self, pool: std::sync::Arc<rayon_core::ThreadPool>) {
        self.raster_pool = Some(pool);
    }

    pub(super) fn new(max_bitmap_bytes: usize) -> Self {
        Self {
            surfaces: BTreeMap::new(),
            components: Default::default(),
            intermediate: Vec::new(),
            #[cfg(feature = "parallel")]
            raster_pool: None,
            bytes: 0,
            // References, pixels and refinement signs need 19 bytes per pixel.
            // Five times the BGRA budget includes tile metadata; one additional
            // tile allows partial edge tiles even for a very small surface.
            max_bytes: max_bitmap_bytes
                .saturating_mul(5)
                .saturating_add(TILE_BYTES + PASS_BYTES + 256),
            masks: 0,
            frame: 1,
            in_frame: false,
        }
    }

    pub(super) fn begin_frame(&mut self) {
        self.clear_masks();
        self.frame = self.frame.wrapping_add(1);
        self.in_frame = true;
    }

    pub(super) fn end_frame(&mut self) {
        self.clear_masks();
        self.in_frame = false;
    }

    fn clear_masks(&mut self) {
        for surface in self.surfaces.values_mut() {
            surface.masks.clear();
        }
        self.masks = 0;
    }

    pub(super) fn delete_surface(&mut self, id: u16) {
        if let Some(surface) = self.surfaces.remove(&id) {
            self.bytes -= surface.tiles.values().map(StoredTile::bytes).sum::<usize>()
                + surface.contexts.len() * 64
                + surface.tile_context_bytes();
            self.masks -= surface.masks.values().map(Vec::len).sum::<usize>();
        }
    }

    pub(super) fn delete_context(&mut self, id: u16, context: u32) {
        if let Some(surface) = self.surfaces.get_mut(&id) {
            surface.delete_context(context, &mut self.bytes);
        }
    }

    #[cfg(test)]
    fn decode_bitmap(
        &mut self,
        id: u16,
        context: u32,
        width: u16,
        height: u16,
        data: &[u8],
    ) -> Result<Vec<Tile<'_>>> {
        self.decode_bitmap_with_clock(id, context, width, height, data, Instant::now)
            .map(|(tiles, _, _)| tiles)
    }

    pub(super) fn decode_bitmap_with_clock(
        &mut self,
        id: u16,
        context: u32,
        width: u16,
        height: u16,
        data: &[u8],
        now: impl FnMut() -> Instant,
    ) -> Result<(Vec<Tile<'_>>, u64, Duration)> {
        // A region mask applies to this bitmap only. Tile references survive
        // across frames, but replaying an earlier bitmap's mask here
        // would overwrite intervening updates made by other codecs.
        self.clear_masks();
        if !self.in_frame {
            self.frame = self.frame.wrapping_add(1);
        }
        if width == 0 || height == 0 {
            return Err(Error::Invalid("progressive surface dimensions"));
        }
        if !self.surfaces.contains_key(&id) && self.surfaces.len() >= 64 {
            return Err(Error::Limit("progressive surfaces"));
        }
        let mut surface = self.surfaces.remove(&id).unwrap_or_else(|| Surface {
            width,
            height,
            tiles: BTreeMap::new(),
            contexts: BTreeSet::new(),
            masks: BTreeMap::new(),
            tile_contexts: BTreeMap::new(),
        });
        let known_context = surface.contexts.contains(&context);
        let result = self.decode_surface(&mut surface, context, width, height, data);
        if result.is_err() && !known_context {
            // A rejected first upgrade must not make that ID valid on retry.
            surface.delete_context(context, &mut self.bytes);
        }
        let stored = self.surfaces.entry(id).or_insert(surface);
        result?;
        // A bitmap can refine one tile several times, or send coefficients before
        // its mask. Only the final pixels under this bitmap's masks reach the surface.
        let (rendered, elapsed) = stored.render(
            self.frame,
            &mut self.components,
            &mut self.intermediate,
            #[cfg(feature = "parallel")]
            self.raster_pool.as_deref(),
            now,
        );
        let tiles = stored
            .masks
            .iter()
            .filter_map(|(&position, masks)| {
                let tile = stored
                    .tiles
                    .get(&position)
                    .filter(|tile| tile.frame == Some(self.frame))?;
                Some(Tile {
                    x_idx: position.0,
                    y_idx: position.1,
                    pixels: &tile.pixels,
                    update_rectangles: masks,
                })
            })
            .collect();
        Ok((tiles, rendered, elapsed))
    }

    fn associate_tile(
        &mut self,
        surface: &mut Surface,
        position: Position,
        context: u32,
    ) -> Result<()> {
        if !surface
            .tile_contexts
            .get(&position)
            .is_some_and(|ids| ids.contains(&context))
        {
            self.reserve(TILE_CONTEXT_BYTES)?;
            surface
                .tile_contexts
                .entry(position)
                .or_default()
                .insert(context);
        }
        Ok(())
    }

    fn reserve(&mut self, bytes: usize) -> Result<()> {
        if bytes > self.max_bytes - self.bytes {
            return Err(Error::Limit("progressive tile state"));
        }
        self.bytes += bytes;
        Ok(())
    }

    fn decode_surface(
        &mut self,
        surface: &mut Surface,
        context: u32,
        width: u16,
        height: u16,
        data: &[u8],
    ) -> Result<()> {
        if (surface.width, surface.height) != (width, height) {
            return Err(Error::Invalid("progressive surface dimensions changed"));
        }
        // MS-RDPEGFX 3.3.5.2 creates the bitmap's codec context before decoding
        // its blocks. Refinement state belongs to shared surface tiles (3.3.1.2),
        // so a new context can use an existing tile's initialized state. Checking
        // whether the ID existed on entry would reject that valid association.
        if !surface.contexts.contains(&context) {
            if surface.contexts.len() >= 4096 {
                return Err(Error::Limit("progressive codec contexts"));
            }
            self.reserve(64)?;
            surface.contexts.insert(context);
        }
        let mut input = Reader::new(data);
        let mut inside = false;
        while !input.is_empty() {
            let (kind, mut block) = wavelet::block(&mut input)?;
            match kind {
                // MS-RDPEGFX explicitly says to ignore sync magic/version and
                // repeated end blocks, while validating their fixed lengths.
                0xccc0 => {
                    block.skip(6)?;
                }
                0xccc1 => {
                    if inside {
                        return Err(Error::Invalid("overlapping progressive frames"));
                    }
                    block.skip(6)?;
                    inside = true;
                }
                0xccc2 => {
                    inside = false;
                }
                0xccc3 => {
                    block.skip(1)?;
                    if block.u16_le()? != 64 {
                        return Err(Error::Invalid("progressive tile size"));
                    }
                    block.skip(1)?;
                }
                0xccc4 if inside => self.region(surface, context, &mut block)?,
                _ => {
                    block.skip(block.remaining_len())?;
                }
            }
            block.finish()?;
        }
        Ok(())
    }

    fn region(
        &mut self,
        surface: &mut Surface,
        context: u32,
        input: &mut Reader<'_>,
    ) -> Result<()> {
        if input.u8()? != 64 {
            return Err(Error::Invalid("progressive region tile size"));
        }
        let count = input.u16_le()?;
        let quant_count = input.u8()?;
        let progressive_count = input.u8()?;
        let extrapolate = input.u8()? & 1 != 0;
        let tiles = input.u16_le()?;
        let tile_bytes = input.u32_le()? as usize;
        if count == 0 || quant_count > 7 {
            return Err(Error::Invalid("progressive region tables"));
        }
        for _ in 0..count {
            let left = input.u16_le()?;
            let top = input.u16_le()?;
            let right = left
                .checked_add(input.u16_le()?)
                .ok_or(Error::Invalid("progressive rectangle"))?;
            let bottom = top
                .checked_add(input.u16_le()?)
                .ok_or(Error::Invalid("progressive rectangle"))?;
            let rect = Rect {
                left,
                top,
                right,
                bottom,
            }
            .checked(surface.width, surface.height)?;
            if rect.width() == 0 || rect.height() == 0 {
                return Err(Error::Invalid("empty progressive rectangle"));
            }
            for y in top / 64..=(bottom - 1) / 64 {
                for x in left / 64..=(right - 1) / 64 {
                    let position = (x, y);
                    let tile_rect = Rect {
                        left: x * 64,
                        top: y * 64,
                        right: (u32::from(x) * 64 + 64).min(u32::from(surface.width)) as u16,
                        bottom: (u32::from(y) * 64 + 64).min(u32::from(surface.height)) as u16,
                    };
                    let mask = rect
                        .intersect(tile_rect)
                        .ok_or(Error::Invalid("progressive tile mask"))?;
                    let masks = surface.masks.entry(position).or_default();
                    if masks
                        .iter()
                        .any(|previous| previous.intersect(mask).is_some())
                    {
                        return Err(Error::Invalid("overlapping progressive regions"));
                    }
                    if self.masks == MAX_MASKS {
                        return Err(Error::Limit("progressive frame regions"));
                    }
                    masks.push(mask);
                    self.masks += 1;
                    self.associate_tile(surface, position, context)?;
                }
            }
        }
        let tables = (0..quant_count)
            .map(|_| quant(input))
            .collect::<Result<Vec<_>>>()?;
        let mut progressive = Vec::with_capacity(usize::from(progressive_count));
        for _ in 0..progressive_count {
            input.skip(1)?; // The quality percentage is advisory.
            let values = [quant(input)?, quant(input)?, quant(input)?];
            if values.iter().flatten().any(|value| *value > 8) {
                return Err(Error::Invalid("progressive quantization table"));
            }
            progressive.push(values);
        }
        let mut payload = Reader::new(input.take(tile_bytes)?);
        for _ in 0..tiles {
            let (kind, mut block) = wavelet::block(&mut payload)?;
            if !matches!(kind, 0xccc5..=0xccc7) {
                return Err(Error::Invalid("progressive tile block"));
            }
            let indices = [block.u8()?, block.u8()?, block.u8()?];
            let base = [
                table(&tables, indices[0])?,
                table(&tables, indices[1])?,
                table(&tables, indices[2])?,
            ];
            let position = (block.u16_le()?, block.u16_le()?);
            if u32::from(position.0) * 64 >= u32::from(surface.width)
                || u32::from(position.1) * 64 >= u32::from(surface.height)
            {
                return Err(Error::Invalid("progressive tile coordinates"));
            }
            let difference = kind != 0xccc7 && block.u8()? & 1 != 0;
            let quality = if kind == 0xccc5 { 255 } else { block.u8()? };
            let extra = if quality == 255 {
                [[0; 10]; 3]
            } else {
                *progressive
                    .get(usize::from(quality))
                    .ok_or(Error::Invalid("progressive quality index"))?
            };
            let mut positions = base;
            for component in 0..3 {
                for band in 0..10 {
                    positions[component][band] += extra[component][band];
                }
            }
            let mut new_pass = false;
            let decoded = if kind == 0xccc7 {
                // Registering a bitmap context does not initialize a tile. Both
                // its coefficients and progressive state must already exist;
                // never substitute a blank tile or reuse a deleted pass.
                let tile = surface
                    .tiles
                    .get_mut(&position)
                    .ok_or(Error::Invalid("progressive upgrade without tile"))?;
                if tile.extrapolate != extrapolate {
                    return Err(Error::Invalid("progressive transform changed"));
                }
                let pass = tile
                    .pass
                    .as_ref()
                    .ok_or(Error::Invalid("progressive upgrade without tile state"))?;
                for (old, new) in pass
                    .positions
                    .iter()
                    .flatten()
                    .zip(positions.iter().flatten())
                {
                    if new > old || old - new > 15 {
                        return Err(Error::Invalid("progressive bit position"));
                    }
                }
                upgrade(tile, &mut block, positions)
            } else {
                let tile = match surface.tiles.entry(position) {
                    Entry::Occupied(entry) => entry.into_mut(),
                    Entry::Vacant(entry) => {
                        if difference {
                            return Err(Error::Invalid("progressive difference without reference"));
                        }
                        self.reserve(TILE_BYTES)?;
                        entry.insert(StoredTile {
                            current: std::array::from_fn(|_| vec![0; 4096]),
                            pixels: Vec::new(),
                            needs_render: false,
                            pass: None,
                            extrapolate,
                            frame: None,
                        })
                    }
                };
                if difference && tile.extrapolate != extrapolate {
                    return Err(Error::Invalid("progressive difference transform"));
                }
                if tile.pass.is_none() {
                    self.reserve(PASS_BYTES)?;
                    tile.pass = Some(Pass {
                        signs: std::array::from_fn(|_| vec![0; 4096]),
                        positions,
                    });
                    new_pass = true;
                }
                self.intermediate.resize(4096, 0);
                first(
                    tile,
                    &mut block,
                    positions,
                    difference,
                    extrapolate,
                    &mut self.intermediate,
                )
            };
            let decoded = decoded.and_then(|changed| {
                block.finish()?;
                self.associate_tile(surface, position, context)?;
                Ok(changed)
            });
            let tile = surface
                .tiles
                .get_mut(&position)
                .ok_or(Error::Invalid("progressive tile state"))?;
            let needs_render = decoded.inspect_err(|_| {
                // A rejected pass may already have modified some reference coefficients.
                tile.frame = None;
                if new_pass {
                    tile.discard_pass(&mut self.bytes);
                }
            })?;
            tile.needs_render |= needs_render || tile.frame.is_none();
            tile.frame = Some(self.frame);
        }
        payload.finish()?;
        Ok(())
    }
}

fn quant(input: &mut Reader<'_>) -> Result<Quant> {
    let mut values = wavelet::quant(input)?;
    for (a, b) in [(1, 2), (4, 5), (7, 8)] {
        values.swap(a, b);
    }
    Ok(values)
}

fn table(values: &[Quant], index: u8) -> Result<Quant> {
    values
        .get(usize::from(index))
        .copied()
        .ok_or(Error::Invalid("progressive quantization index"))
}

fn apply_band(
    current: &mut [i32],
    values: &[i32],
    position: u8,
    difference: bool,
    low_pass: bool,
) -> Result<bool> {
    let mut changed_bits = 0;
    if !difference && !low_pass && position <= 15 {
        // RLGR1 limits detail coefficients to ±32768. These shifts always fit i32.
        for (old, &value) in current.iter_mut().zip(values) {
            let next = value << position;
            changed_bits |= *old ^ next;
            *old = next;
        }
    } else {
        for (old, &value) in current.iter_mut().zip(values) {
            let decoded = wavelet::scale(value, position)?;
            let next = if difference {
                old.checked_add(decoded)
                    .ok_or(Error::Invalid("progressive coefficient overflow"))?
            } else {
                decoded
            };
            changed_bits |= *old ^ next;
            *old = next;
        }
    }
    // The inverse transform reads Q5; bit 0 is retained only for later refinement.
    Ok(changed_bits >> 1 != 0)
}

fn first(
    tile: &mut StoredTile,
    input: &mut Reader<'_>,
    positions: [Quant; 3],
    difference: bool,
    extrapolate: bool,
    values: &mut [i32],
) -> Result<bool> {
    let lengths = [input.u16_le()?, input.u16_le()?, input.u16_le()?];
    let tail = input.u16_le()?;
    let pass = tile
        .pass
        .as_mut()
        .ok_or(Error::Invalid("progressive first pass state"))?;
    // A first pass always replaces the signs, including when a difference
    // contains no change to the reference coefficients (MS-RDPEGFX 3.3.8.2.1).
    let mut changed = tile.extrapolate != extrapolate;
    for (component, length) in lengths.into_iter().enumerate() {
        let data = input.take(usize::from(length))?;
        let Some(values) = wavelet::rlgr_plane(data, false, values)? else {
            pass.signs[component].fill(0);
            if !difference {
                changed = changed || tile.current[component].iter().any(|value| value >> 1 != 0);
                tile.current[component].fill(0);
            }
            continue;
        };
        for (sign, value) in pass.signs[component].iter_mut().zip(values.iter()) {
            *sign = value.signum() as i8;
        }
        wavelet::differential(values, extrapolate)?;
        for (band, (start, length)) in wavelet::bands(extrapolate).into_iter().enumerate() {
            let position = positions[component][QUANT_ORDER[band]];
            changed |= apply_band(
                &mut tile.current[component][start..start + length],
                &values[start..start + length],
                position,
                difference,
                band == 9,
            )?;
        }
    }
    input.skip(usize::from(tail))?;
    pass.positions = positions;
    tile.extrapolate = extrapolate;
    Ok(changed)
}

fn upgrade(tile: &mut StoredTile, input: &mut Reader<'_>, positions: [Quant; 3]) -> Result<bool> {
    let lengths = [
        (input.u16_le()?, input.u16_le()?),
        (input.u16_le()?, input.u16_le()?),
        (input.u16_le()?, input.u16_le()?),
    ];
    let pass = tile
        .pass
        .as_mut()
        .ok_or(Error::Invalid("progressive upgrade without coefficients"))?;
    let mut changed = false;
    for (component, (srl_length, raw_length)) in lengths.into_iter().enumerate() {
        let mut srl = Srl::new(input.take(usize::from(srl_length))?);
        let mut raw = Bits::new(input.take(usize::from(raw_length))?);
        for (band, (start, length)) in wavelet::bands(tile.extrapolate).into_iter().enumerate() {
            let index = QUANT_ORDER[band];
            let next = positions[component][index];
            let count = u32::from(pass.positions[component][index] - next);
            if count == 0 {
                continue;
            }
            for offset in start..start + length {
                let sign = &mut pass.signs[component][offset];
                let value = if band == 9 {
                    raw.read(count)? as i32
                } else if *sign != 0 {
                    (raw.read(count)? as i32) * i32::from(*sign)
                } else {
                    let value = srl.next(count)?;
                    *sign = value.signum() as i8;
                    value
                };
                if value != 0 {
                    let old = &mut tile.current[component][offset];
                    let refined = old
                        .checked_add(wavelet::scale(value, next)?)
                        .ok_or(Error::Invalid("progressive upgrade overflow"))?;
                    changed |= (*old >> 1) != (refined >> 1);
                    *old = refined;
                }
            }
        }
        if raw.remaining() > 7 || srl.bits.remaining() > 15 {
            return Err(Error::Invalid("progressive trailing entropy data"));
        }
    }
    pass.positions = positions;
    Ok(changed)
}

struct Srl<'a> {
    bits: Bits<'a>,
    parameter: u32,
    zeros: usize,
    unary: bool,
}

impl<'a> Srl<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            bits: Bits::new(data),
            parameter: 8,
            zeros: 0,
            unary: false,
        }
    }

    fn next(&mut self, count: u32) -> Result<i32> {
        if self.zeros != 0 {
            self.zeros -= 1;
            return Ok(0);
        }
        if !self.unary {
            let k = self.parameter / 8;
            if self.bits.read(1)? == 0 {
                self.zeros = (1 << k) - 1;
                self.parameter = (self.parameter + 4).min(80);
                return Ok(0);
            }
            self.zeros = self.bits.read(k)? as usize;
            self.unary = true;
            if self.zeros != 0 {
                self.zeros -= 1;
                return Ok(0);
            }
        }
        self.unary = false;
        self.parameter = self.parameter.saturating_sub(6);
        let negative = self.bits.read(1)? != 0;
        let maximum = (1u32 << count) - 1;
        let mut magnitude = 1;
        while magnitude < maximum && self.bits.read(1)? == 0 {
            magnitude += 1;
        }
        Ok(if negative {
            -(magnitude as i32)
        } else {
            magnitude as i32
        })
    }
}

#[cfg(test)]
mod tests;

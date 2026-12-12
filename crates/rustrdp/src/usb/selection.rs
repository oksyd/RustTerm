//! Validate a complete selection before touching local interface settings.
//! A stale handle from a different alternate must not address the new pipe.
use super::*;
use std::collections::BTreeMap;

#[derive(Default)]
pub(super) struct Selection {
    settings: BTreeMap<u8, u8>,
    pipes: BTreeMap<u32, Endpoint>,
    active: bool,
}

fn handle(number: u8, alternate: u8, endpoint: Endpoint) -> u32 {
    u32::from_le_bytes([endpoint.address, 1, alternate, number])
}

impl Selection {
    pub(super) fn get(&self, handle: u32) -> Option<Endpoint> {
        self.pipes.get(&handle).copied()
    }

    fn interface(&mut self, r: &mut Reader<'_>, desc: &Descriptor) -> Option<Vec<u8>> {
        let size = usize::from(r.u16_le().ok()?);
        let expected = usize::from(r.u16_le().ok()?);
        let index = r.u8().ok()?;
        let alternate = r.u8().ok()?;
        r.skip(2).ok()?;
        let count = r.u32_le().ok()? as usize;
        if count > 30 || size != 12 + 12 * count || self.settings.insert(index, alternate).is_some()
        {
            return None;
        }
        let iface = desc
            .interfaces
            .iter()
            .find(|i| i.number == index && i.alternate == alternate)?;
        if expected != iface.endpoints.len() || count > expected {
            return None;
        }
        let mut out = ((16 + 20 * expected) as u16).to_le_bytes().to_vec();
        out.extend([index, alternate]);
        out.extend(iface.class);
        out.push(0);
        out.extend(words(&[u32::from(index) + 1, expected as u32]));
        for (i, &ep) in iface.endpoints.iter().enumerate() {
            let mut limit = MAX_TRANSFER as u32;
            let mut flags = 0;
            if i < count {
                r.skip(4).ok()?;
                let requested = r.u32_le().ok()?;
                if requested != 0 {
                    limit = limit.min(requested);
                }
                flags = r.u32_le().ok()?;
            }
            let key = handle(index, alternate, ep);
            if self.pipes.values().any(|p| p.address == ep.address) {
                return None;
            }
            self.pipes.insert(key, ep);
            out.extend(ep.packet.to_le_bytes());
            out.extend([ep.address, ep.interval]);
            out.extend(words(&[ep.kind as u32, key, limit, flags]));
        }
        Some(out)
    }

    fn parse(&self, single: bool, fields: &[u8], desc: &Descriptor) -> Option<(Self, Vec<u8>)> {
        let mut r = Reader::new(fields);
        let mut next = Self::default();
        if single {
            if !self.active || r.u32_le().ok()? != 1 {
                return None;
            }
            next.active = true;
            let result = next.interface(&mut r, desc)?;
            r.finish().ok()?;
            let (&index, _) = next.settings.first_key_value()?;
            next.settings
                .extend(self.settings.iter().filter(|&(&n, _)| n != index));
            for (&key, &ep) in &self.pipes {
                if key.to_le_bytes()[3] != index {
                    if next.pipes.values().any(|p| p.address == ep.address) {
                        return None;
                    }
                    next.pipes.insert(key, ep);
                }
            }
            return Some((next, result));
        }
        next.active = r.u8().ok()? != 0;
        r.skip(3).ok()?;
        let count = r.u32_le().ok()? as usize;
        if count > desc.interfaces.len() || (!next.active && count != 0) {
            return None;
        }
        let mut out = words(&[u32::from(next.active), count as u32]);
        for _ in 0..count {
            out.extend(next.interface(&mut r, desc)?);
            if out.len() > usize::from(u16::MAX) - 8 {
                return None;
            }
        }
        if next.active {
            let header = r.take(9).ok()?;
            if header[..2] != [9, 2] || header[5] != desc.configuration {
                return None;
            }
            let total = u16::from_le_bytes([header[2], header[3]]);
            if !r.is_empty() && usize::from(total) != 9 + r.remaining_len() {
                return None;
            }
        } else {
            r.finish().ok()?;
        }
        Some((next, out))
    }

    pub(super) fn apply(
        &mut self,
        device: &mut impl Device,
        desc: &Descriptor,
        single: bool,
        fields: &[u8],
    ) -> Result<std::result::Result<Vec<u8>, Fault>> {
        let Some((next, reply)) = self.parse(single, fields, desc) else {
            return Ok(Err(Fault::Unsupported));
        };
        let mut changed = Vec::new();
        for iface in desc.interfaces.iter().filter(|i| i.alternate == 0) {
            let index = iface.number;
            let old = self.settings.get(&index).copied().unwrap_or_default();
            let new = next.settings.get(&index).copied().unwrap_or_default();
            if old == new {
                continue;
            }
            if let Err(fault) = device.set_alternate(index, new) {
                for (number, alt) in changed.into_iter().rev() {
                    device
                        .set_alternate(number, alt)
                        .map_err(|_| Error::Invalid("USB alternate restore"))?;
                }
                return Ok(Err(fault));
            }
            changed.push((index, old));
        }
        *self = next;
        Ok(Ok(reply))
    }
}

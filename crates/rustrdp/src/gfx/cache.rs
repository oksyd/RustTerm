use super::{CachedBitmap, Gfx, pdu};
use crate::{Error, Result, wire::Reader};
use std::collections::BTreeSet;

impl Gfx {
    // A cache offer must fit in a single PDU and work even if the server
    // selects the smaller cache during capability negotiation.
    fn persistent_subset(
        &self,
        entries: impl IntoIterator<Item = CachedBitmap>,
    ) -> Vec<CachedBitmap> {
        let max = 4096.min(self.limits.max_channel_message.saturating_sub(10) / 12);
        let mut remaining = 4 * 1024 * 1024;
        let mut keys = BTreeSet::new();
        entries
            .into_iter()
            .filter(|item| {
                let bytes = item.pixels.len();
                if item.origin != crate::BitmapOrigin::Graphics
                    || bytes > remaining
                    || self.limits.frame_bytes(item.width, item.height).ok() != Some(bytes)
                    || !keys.insert(item.key)
                {
                    return false;
                }
                remaining -= bytes;
                true
            })
            .take(max)
            .collect()
    }

    pub(crate) fn take_bitmaps(&mut self) -> Vec<CachedBitmap> {
        self.cache_bytes = 0;
        let cache = std::mem::take(&mut self.cache);
        self.persistent_subset(cache.into_values())
    }

    pub(crate) fn offer_cache(&mut self, entries: Vec<CachedBitmap>) -> Option<Vec<u8>> {
        self.pending_import = self.persistent_subset(entries);
        if self.pending_import.is_empty() {
            return None;
        }
        let mut body = (self.pending_import.len() as u16).to_le_bytes().to_vec();
        for item in &self.pending_import {
            body.extend(item.key.to_le_bytes());
            body.extend((item.pixels.len() as u32).to_le_bytes());
        }
        Some(pdu(16, &body))
    }

    // MS-RDPEGFX CACHE_IMPORT_REPLY maps a prefix of the offer to new slots.
    // Validate the complete reply before mutating the live cache.
    pub(super) fn import_cache(&mut self, body: &mut Reader<'_>) -> Result<()> {
        let count = usize::from(body.u16_le()?);
        let entries = self
            .pending_import
            .get(..count)
            .ok_or(Error::Invalid("unoffered persistent graphics cache"))?;
        let (max_slots, max_bytes) = self.cache_size.limits();
        let mut slots = Vec::with_capacity(count);
        let mut unique = BTreeSet::new();
        let mut bytes = self.cache_bytes;
        for entry in entries {
            let slot = body.u16_le()?;
            if slot == 0 || slot > max_slots || !unique.insert(slot) {
                return Err(Error::Invalid("graphics import slot"));
            }
            bytes -= self.cache.get(&slot).map_or(0, |old| old.pixels.len());
            bytes += entry.pixels.len();
            slots.push(slot);
        }
        body.finish()?;
        if bytes > max_bytes {
            return Err(Error::Limit("graphics bitmap cache"));
        }
        self.cache.extend(
            slots
                .into_iter()
                .zip(std::mem::take(&mut self.pending_import)),
        );
        self.cache_bytes = bytes;
        Ok(())
    }
}

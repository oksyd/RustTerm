//! MS-RDPEGFX 2.2.2.20 and 2.2.2.23. Mappings contain window-local
//! coordinates. They must never paint through to the desktop buffer.
use super::{
    Error, Gfx, OutputMapping, Reader, Result, SCALEDMAP_DISABLE, VERSION_105, scale::Scale,
};
use crate::remote_app::WindowImage;

pub(super) struct Window {
    id: u32,
    image: Option<WindowImage>,
}

impl Gfx {
    pub(crate) fn window_image(&self, id: u32) -> Option<&WindowImage> {
        self.surfaces.values().find_map(|surface| {
            let window = surface.mapping.as_ref()?.window.as_ref()?;
            window.image.as_ref().filter(|_| window.id == id)
        })
    }
    pub(crate) fn forget_window(&mut self, id: u32) {
        for surface in self.surfaces.values_mut() {
            if surface
                .mapping
                .as_ref()
                .and_then(|m| m.window.as_ref())
                .is_some_and(|w| w.id == id)
            {
                surface.mapping = None;
            }
        }
    }
    pub(super) fn map_window(&mut self, body: &mut Reader<'_>, scaled: bool) -> Result<()> {
        if !self.remote_app
            || scaled
                && (self.version < Some(VERSION_105)
                    || self.confirmed_flags & SCALEDMAP_DISABLE != 0)
        {
            return Err(Error::Invalid("unnegotiated RemoteApp mapping"));
        }
        let surface_id = body.u16_le()?;
        let id = body.u32_le()?;
        if body.u32_le()? != 0 {
            return Err(Error::Invalid("RemoteApp window ID"));
        }
        let mut size = || -> Result<(u16, u16)> {
            let w = u16::try_from(body.u32_le()?).map_err(|_| Error::Limit("mapped width"))?;
            let h = u16::try_from(body.u32_le()?).map_err(|_| Error::Limit("mapped height"))?;
            self.limits.frame_bytes(w, h)?;
            Ok((w, h))
        };
        let source = size()?;
        let target = if scaled { size()? } else { source };
        body.finish()?;
        let surface = self.require_surface(surface_id)?;
        if source.0 > surface.width || source.1 > surface.height {
            return Err(Error::Invalid("RemoteApp mapped region"));
        }
        let mut bytes = self.limits.frame_bytes(target.0, target.1)?;
        for (&key, surface) in &self.surfaces {
            if key != surface_id
                && let Some(mapping) = &surface.mapping
                && mapping.window.as_ref().is_some_and(|w| w.id != id)
            {
                bytes = bytes.saturating_add(
                    self.limits
                        .frame_bytes(mapping.target.0, mapping.target.1)?,
                );
            }
        }
        if bytes > self.limits.max_bitmap_bytes.saturating_mul(4) {
            return Err(Error::Limit("RemoteApp window mappings"));
        }
        let image = self.window_image(id).cloned();
        self.forget_window(id);
        let surface = self
            .surfaces
            .get_mut(&surface_id)
            .ok_or(Error::Invalid("graphics surface ID"))?;
        surface.mapping = Some(OutputMapping {
            origin: (0, 0),
            target,
            scale: (source != target).then(|| Scale::new(source, target)),
            pending: true,
            window: Some(Window { id, image }),
        });
        Ok(())
    }
}
impl OutputMapping {
    pub(super) fn compose_window(&mut self, source: &[u8], width: u16, alpha: bool) -> Result<()> {
        let Some(window) = &mut self.window else {
            return Err(Error::Invalid("RemoteApp mapping"));
        };
        let (w, h) = self.target;
        let stride = usize::from(width);
        let size = usize::from(w) * usize::from(h) * 4;
        let mut pixels = window
            .image
            .take()
            .and_then(WindowImage::reuse)
            .unwrap_or_default();
        pixels
            .try_reserve_exact(size.saturating_sub(pixels.len()))
            .map_err(|_| Error::Limit("RemoteApp image"))?;
        pixels.resize(size, 0);
        for (y, row) in pixels.chunks_exact_mut(usize::from(w) * 4).enumerate() {
            if let Some(scale) = &self.scale {
                scale.sample::<true>(
                    source.as_chunks::<4>().0,
                    stride,
                    0,
                    y,
                    row.as_chunks_mut::<4>().0,
                );
            } else {
                let offset = y * stride * 4;
                row.copy_from_slice(&source[offset..offset + row.len()]);
            }
            if !alpha {
                for p in row.as_chunks_mut::<4>().0 {
                    p[3] = 255;
                }
            }
        }
        window.image = Some(WindowImage::new(w, h, pixels)?);
        Ok(())
    }
}

//! Upload an immutable, premultiplied ARGB cursor buffer to a Wayland surface.
use anyhow::{Result, ensure};
use std::{io::Write, os::fd::AsFd};
use wayland_client::{
    Dispatch, QueueHandle,
    protocol::{wl_buffer, wl_shm, wl_shm_pool, wl_surface},
};

pub(super) struct Argb8888<'a> {
    pub pixels: &'a [u8],
    pub width: u32,
    pub height: u32,
    pub scale: i32,
}

impl Argb8888<'_> {
    pub(super) fn attach<State, Key>(
        &self,
        shm: &wl_shm::WlShm,
        surface: &wl_surface::WlSurface,
        qh: &QueueHandle<State>,
        key: Key,
    ) -> Result<wl_buffer::WlBuffer>
    where
        State: Dispatch<wl_shm_pool::WlShmPool, ()> + Dispatch<wl_buffer::WlBuffer, Key> + 'static,
        Key: Send + Sync + 'static,
    {
        let (width, height) = (i32::try_from(self.width)?, i32::try_from(self.height)?);
        let bytes = i32::try_from(self.pixels.len())?;
        let stride = width.checked_mul(4);
        ensure!(
            self.scale > 0
                && width > 0
                && height > 0
                && width % self.scale == 0
                && height % self.scale == 0
                && stride.and_then(|n| n.checked_mul(height)) == Some(bytes),
            "Invalid Wayland cursor buffer dimensions"
        );
        // The compositor owns the transferred fd. Replacing a buffer cannot
        // overwrite pixels it may still be presenting on another output.
        let mut file = tempfile::tempfile()?;
        file.write_all(self.pixels)?;
        let pool = shm.create_pool(file.as_fd(), bytes, qh, ());
        let buffer = pool.create_buffer(
            0,
            width,
            height,
            width * 4,
            wl_shm::Format::Argb8888,
            qh,
            key,
        );
        pool.destroy();
        surface.set_buffer_scale(self.scale);
        surface.attach(Some(&buffer), 0, 0);
        surface.damage_buffer(0, 0, width, height);
        surface.commit();
        Ok(buffer)
    }
}

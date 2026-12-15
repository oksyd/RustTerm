//! MS-RDPERP 2.2.1.2.3 and 2.2.1.3.2. Icon caches are per session.
use super::{WindowImage, unicode};
use crate::{Error, Result, wire::Reader};
use std::collections::BTreeMap;

pub(crate) const CACHES: u8 = 3;
pub(crate) const ENTRIES: u16 = 64;

/// A notification icon is unique only within its owning window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct NotificationId {
    /// Server-side owner window. It need not have a user-visible counterpart.
    pub owner: u32,
    /// Identifier assigned by the remote application.
    pub icon: u32,
}

/// A notification independent of any local system tray.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Notification {
    /// The owning application and icon.
    pub id: NotificationId,
    /// Icon behavior version, 0, 3 or 4.
    pub version: u32,
    /// Tooltip for the notification icon.
    pub tooltip: String,
    /// Suppressed by its owner.
    pub hidden: bool,
    /// Most recently supplied icon, including resolved cache references.
    pub image: Option<WindowImage>,
    /// Most recent non-empty balloon, if any.
    pub balloon: Option<Balloon>,
}

/// Remote notification balloon. Text must be treated as untrusted plain text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Balloon {
    /// Remote title.
    pub title: String,
    /// Remote body.
    pub text: String,
    /// Requested visibility in milliseconds.
    pub timeout: u32,
    /// MS-RDPERP 2.2.1.3.2.2.3 information flags.
    pub flags: u32,
}

/// User interactions allowed by TS_RAIL_ORDER_NOTIFY_EVENT.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum NotifyAction {
    /// Left mouse button pressed.
    LeftDown = 0x201,
    /// Left mouse button released.
    LeftUp = 0x202,
    /// Double-click.
    DoubleClick = 0x203,
    /// Right mouse button pressed.
    RightDown = 0x204,
    /// Right mouse button released.
    RightUp = 0x205,
    /// Right mouse double-click.
    RightDoubleClick = 0x206,
    /// Keyboard context menu.
    ContextMenu = 0x7b,
    /// Mouse selection confirmed with Enter.
    Select = 0x400,
    /// Keyboard selection.
    KeySelect = 0x401,
    /// Balloon became visible.
    BalloonShow = 0x402,
    /// Balloon was hidden.
    BalloonHide = 0x403,
    /// Balloon timeout.
    BalloonTimeout = 0x404,
    /// Balloon activated.
    BalloonClick = 0x405,
}

impl Notification {
    pub(super) fn update(
        &mut self,
        flags: u32,
        r: &mut Reader<'_>,
        cache: &mut Icons,
    ) -> Result<()> {
        if flags & 8 != 0 {
            self.version = r.u32_le()?;
            if !matches!(self.version, 0 | 3 | 4) {
                return Err(Error::Invalid("notification icon version"));
            }
        }
        if flags & 1 != 0 {
            self.tooltip = unicode(r)?;
        }
        if flags & 2 != 0 {
            let timeout = r.u32_le()?;
            let flags = r.u32_le()?;
            let text = unicode(r)?;
            let title = unicode(r)?;
            self.balloon = (!text.is_empty()).then_some(Balloon {
                title,
                text,
                timeout,
                flags,
            });
        }
        if flags & 4 != 0 {
            self.hidden = r.u32_le()? & 1 != 0;
        }
        if flags & 0xc000_0000 != 0 {
            self.image = cache.read(flags, r)?;
        } else if flags & 0x1000_0000 != 0 {
            return Err(Error::Invalid("missing notification icon"));
        }
        r.finish()
    }

    pub(super) fn bytes(&self) -> usize {
        self.tooltip.len()
            + self
                .balloon
                .as_ref()
                .map_or(0, |b| b.title.len() + b.text.len())
            + self.image.as_ref().map_or(0, |i| i.pixels().len())
    }
}

#[derive(Default)]
pub(super) struct Icons(BTreeMap<(u8, u16), WindowImage>);

impl Icons {
    pub(super) fn read(&mut self, flags: u32, r: &mut Reader<'_>) -> Result<Option<WindowImage>> {
        let entry = r.u16_le()?;
        let id = r.u8()?;
        let key = (id, entry);
        match flags >> 30 {
            1 => {
                let image = decode(r)?;
                r.finish()?;
                if id < CACHES
                    && entry < ENTRIES
                    && let Some(image) = &image
                {
                    self.0.insert(key, image.clone());
                }
                Ok(image)
            }
            2 => {
                r.finish()?;
                Ok(self.0.get(&key).cloned())
            }
            _ => Err(Error::Invalid("ambiguous RemoteApp icon")),
        }
    }
}

fn stride(len: usize, min: usize, rows: usize) -> Result<usize> {
    let stride = len / rows;
    if stride * rows != len || stride < min || stride > min.next_multiple_of(4) {
        return Err(Error::Invalid("RemoteApp icon stride"));
    }
    Ok(stride)
}

fn decode(r: &mut Reader<'_>) -> Result<Option<WindowImage>> {
    let depth = r.u8()?;
    let width = r.u16_le()?;
    let height = r.u16_le()?;
    if !matches!(depth, 1 | 4 | 8 | 16 | 24 | 32) || width > 96 || height > 96 {
        return Err(Error::Invalid("RemoteApp icon dimensions"));
    }
    let table = if depth <= 8 {
        usize::from(r.u16_le()?)
    } else {
        0
    };
    let mask_len = usize::from(r.u16_le()?);
    let len = usize::from(r.u16_le()?);
    let mask = r.take(mask_len)?;
    let palette = r.take(table)?;
    let color = r.take(len)?;
    if len == 0 {
        return Ok(None);
    }
    if width == 0 || height == 0 {
        return Err(Error::Invalid("empty RemoteApp icon"));
    }
    let w = usize::from(width);
    let h = usize::from(height);
    let pitch = stride(len, (w * usize::from(depth)).div_ceil(8), h)?;
    let mask_pitch = if mask.is_empty() {
        0
    } else {
        stride(mask_len, w.div_ceil(8), h)?
    };
    let alpha = depth == 32 && color.as_chunks::<4>().0.iter().any(|p| p[3] != 0);
    let mut pixels = Vec::with_capacity(w * h * 4);
    for y in (0..h).rev() {
        let row = &color[y * pitch..(y + 1) * pitch];
        for x in 0..w {
            let mut pixel = sample(row, palette, x, depth)?;
            if !alpha {
                pixel[3] = if mask_pitch > 0 && mask[y * mask_pitch + x / 8] & (128 >> (x % 8)) != 0
                {
                    0
                } else {
                    255
                };
            }
            pixels.extend(pixel);
        }
    }
    WindowImage::new(width, height, pixels).map(Some)
}

fn sample(row: &[u8], palette: &[u8], x: usize, depth: u8) -> Result<[u8; 4]> {
    Ok(match depth {
        32 => row.as_chunks::<4>().0[x],
        24 => {
            let [b, g, r] = row.as_chunks::<3>().0[x];
            [b, g, r, 255]
        }
        16 => {
            let v = u16::from_le_bytes(row.as_chunks::<2>().0[x]);
            [
                (v % 32 * 255 / 31) as u8,
                ((v >> 5) % 64 * 255 / 63) as u8,
                ((v >> 11) * 255 / 31) as u8,
                255,
            ]
        }
        1 | 4 | 8 => {
            let bit = x * usize::from(depth);
            let index = usize::from(
                (row[bit / 8] >> (8 - usize::from(depth) - bit % 8)) & (255 >> (8 - depth)),
            );
            if depth == 1 && palette.is_empty() {
                return Ok([index as u8 * 255; 4]);
            }
            let step = if palette.len() == (1 << depth) * 3 {
                3
            } else {
                4
            };
            let entry = palette
                .get(index * step..index * step + 3)
                .ok_or(Error::Invalid("RemoteApp icon palette"))?;
            [entry[0], entry[1], entry[2], 255]
        }
        _ => return Err(Error::Invalid("RemoteApp icon depth")),
    })
}

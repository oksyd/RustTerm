use super::super::preview::{PreviewImage, offset_in_axis};
use std::ptr;
use windows_sys::Win32::{
    Foundation::{HWND, POINT, SIZE},
    Graphics::Gdi::{
        AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
        CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject,
        GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint, SelectObject,
    },
    UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, GetCursorPos, SW_SHOWNOACTIVATE, ShowWindow, ULW_ALPHA,
        UpdateLayeredWindow, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
        WS_EX_TRANSPARENT, WS_POPUP,
    },
};

/// A desktop drag image. Layered + transparent keeps pointer hit testing on
/// the windows under it while the source tab retains the mouse capture.
pub(in crate::app::workspace::chrome::tab_drag) struct Preview {
    hwnd: HWND,
    offset: i32,
    size: SIZE,
}

impl Preview {
    pub(in crate::app::workspace::chrome::tab_drag) fn new(
        image: &PreviewImage,
        scale: f32,
    ) -> Option<Self> {
        let mut cursor = POINT::default();
        // SAFETY: cursor is a writable desktop position.
        if unsafe { GetCursorPos(&mut cursor) } == 0 {
            return None;
        }
        Self::at(image, scale, cursor)
    }

    fn at(image: &PreviewImage, scale: f32, cursor: POINT) -> Option<Self> {
        let size = SIZE {
            cx: image.width.try_into().ok()?,
            cy: image.height.try_into().ok()?,
        };
        let byte_len = (size.cx as usize)
            .checked_mul(size.cy as usize)?
            .checked_mul(4)?;
        if byte_len == 0 || byte_len != image.pixels.len() {
            return None;
        }
        // SAFETY: the STATIC system class needs no custom callback, and this UI
        // thread owns the resulting top-level HWND.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_LAYERED
                    | WS_EX_TRANSPARENT
                    | WS_EX_NOACTIVATE
                    | WS_EX_TOOLWINDOW
                    | WS_EX_TOPMOST,
                windows_sys::core::w!("STATIC"),
                ptr::null(),
                WS_POPUP,
                0,
                0,
                0,
                0,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null(),
            )
        };
        if hwnd.is_null() {
            return None;
        }
        let preview = Self {
            hwnd,
            offset: (12. * scale).round() as i32,
            size,
        };
        if !preview.upload(image, preview.origin(cursor)) {
            return None;
        }
        // SAFETY: the HWND now has a complete image; showing it cannot activate it.
        unsafe { ShowWindow(hwnd, SW_SHOWNOACTIVATE) };
        Some(preview)
    }

    fn upload(&self, image: &PreviewImage, origin: POINT) -> bool {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: self.size.cx,
                biHeight: -self.size.cy,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..Default::default()
            },
            ..Default::default()
        };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        // SAFETY: the top-down 32-bit DIB has exactly image.pixels.len() writable bytes.
        // USER32 copies its pixels. Deleting the DC deselects the bitmap before
        // we delete it, including on an upload failure.
        unsafe {
            let dc = CreateCompatibleDC(ptr::null_mut());
            if dc.is_null() {
                return false;
            }
            let mut bits = ptr::null_mut();
            let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, ptr::null_mut(), 0);
            let mut uploaded = false;
            if !bitmap.is_null() && !bits.is_null() && !SelectObject(dc, bitmap).is_null() {
                ptr::copy_nonoverlapping(image.pixels.as_ptr(), bits.cast(), image.pixels.len());
                uploaded = UpdateLayeredWindow(
                    self.hwnd,
                    ptr::null_mut(),
                    &origin,
                    &self.size,
                    dc,
                    &POINT::default(),
                    0,
                    &blend,
                    ULW_ALPHA,
                ) != 0;
            }
            DeleteDC(dc);
            if !bitmap.is_null() {
                DeleteObject(bitmap);
            }
            uploaded
        }
    }

    fn origin(&self, cursor: POINT) -> POINT {
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: the monitor handle is borrowed only for this immediate query.
        let monitor = unsafe { MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST) };
        if !monitor.is_null() && unsafe { GetMonitorInfoW(monitor, &mut info) } != 0 {
            let rect = info.rcMonitor;
            return POINT {
                x: offset_in_axis(cursor.x, self.offset, self.size.cx, rect.left, rect.right),
                y: offset_in_axis(cursor.y, self.offset, self.size.cy, rect.top, rect.bottom),
            };
        }
        POINT {
            x: cursor.x.saturating_add(self.offset),
            y: cursor.y.saturating_add(self.offset),
        }
    }

    pub(in crate::app::workspace::chrome::tab_drag) fn follow(&self) {
        let mut position = POINT::default();
        // SAFETY: position is writable, in physical desktop coordinates.
        if unsafe { GetCursorPos(&mut position) } != 0 {
            self.move_to(position);
        }
    }

    fn move_to(&self, cursor: POINT) {
        // SAFETY: a null source DC moves the existing composited surface without
        // resending the image. All image parameters are null and flags are zero.
        unsafe {
            UpdateLayeredWindow(
                self.hwnd,
                ptr::null_mut(),
                &self.origin(cursor),
                ptr::null(),
                ptr::null_mut(),
                ptr::null(),
                0,
                ptr::null(),
                0,
            );
        }
    }
}

impl Drop for Preview {
    fn drop(&mut self) {
        // SAFETY: the drag owns this HWND on the same UI thread that created it.
        unsafe { DestroyWindow(self.hwnd) };
    }
}

#[cfg(test)]
mod tests;

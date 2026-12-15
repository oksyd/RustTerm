use super::{NativePen, State, sample_time};
use rustrdp::{PenAttributes, PenPhase};
use std::time::Instant;
use windows_sys::Win32::{
    Graphics::Gdi::ScreenToClient,
    System::SystemInformation::GetTickCount64,
    UI::{
        Input::Pointer::{
            GetPointerPenInfo, GetPointerPenInfoHistory, GetPointerType, POINTER_FLAG_CANCELED,
            POINTER_FLAG_DOWN, POINTER_FLAG_INCONTACT, POINTER_FLAG_INRANGE, POINTER_FLAG_UP,
            POINTER_PEN_INFO,
        },
        WindowsAndMessaging::{
            PEN_FLAG_BARREL, PEN_FLAG_ERASER, PEN_FLAG_INVERTED, PEN_MASK_PRESSURE,
            PEN_MASK_ROTATION, PEN_MASK_TILT_X, PEN_MASK_TILT_Y, PT_PEN, WM_POINTERCAPTURECHANGED,
            WM_POINTERDOWN, WM_POINTERENTER, WM_POINTERLEAVE, WM_POINTERUP, WM_POINTERUPDATE,
        },
    },
};

impl State {
    pub(super) fn pen_message(&self, message: u32, id: u32) -> Option<bool> {
        if !matches!(
            message,
            WM_POINTERDOWN
                | WM_POINTERUPDATE
                | WM_POINTERUP
                | WM_POINTERENTER
                | WM_POINTERLEAVE
                | WM_POINTERCAPTURECHANGED
        ) {
            return None;
        }
        if message == WM_POINTERCAPTURECHANGED {
            return self
                .pen
                .borrow_mut()
                .leave(id, true, &*self.send_pen)
                .then_some(true);
        }
        if !self.pen.borrow().owns(id) {
            if self.closing.get() || matches!(message, WM_POINTERUP | WM_POINTERLEAVE) {
                return None;
            }
            let mut kind = 0;
            if unsafe { GetPointerType(id, &mut kind) } == 0 || kind != PT_PEN {
                return None;
            }
        }
        let mut current = POINTER_PEN_INFO::default();
        if unsafe { GetPointerPenInfo(id, &mut current) } == 0 {
            let mut pen = self.pen.borrow_mut();
            if !pen.owns(id) {
                return None;
            }
            if matches!(message, WM_POINTERUP | WM_POINTERLEAVE) {
                pen.leave(id, true, &*self.send_pen);
            }
            return Some(true);
        }
        let mut pen = self.pen.borrow_mut();
        if message == WM_POINTERLEAVE
            && current.pointerInfo.pointerFlags & POINTER_FLAG_INCONTACT == 0
        {
            return Some(pen.leave(id, false, &*self.send_pen));
        }
        if self.closing.get() {
            if !pen.owns(id) {
                return Some(false);
            }
            if matches!(message, WM_POINTERUP | WM_POINTERDOWN) {
                pen.leave(id, true, &*self.send_pen);
            }
            return Some(message != WM_POINTERDOWN);
        }
        if let Some(handled) = pen.duplicate(id, current.pointerInfo.frameId) {
            return Some(handled);
        }
        let now = Instant::now();
        let ticks = unsafe { GetTickCount64() } as u32;
        let mut count = current.pointerInfo.historyCount.clamp(1, 4096);
        let mut history = Vec::new();
        if count > 1 {
            history.resize(count as usize, POINTER_PEN_INFO::default());
            if unsafe { GetPointerPenInfoHistory(id, &mut count, history.as_mut_ptr()) } == 0 {
                history.clear();
            } else {
                history.truncate(count as usize);
            }
        }
        if history.is_empty() {
            history.push(current);
        }
        let new_frames = history
            .iter()
            .position(|p| pen.duplicate(id, p.pointerInfo.frameId).is_some())
            .unwrap_or(history.len());
        let mut handled = false;
        for sample in history[..new_frames].iter().rev() {
            let info = &sample.pointerInfo;
            if info.hwndTarget != self.hwnd.get() {
                continue;
            }
            let mut pos = info.ptPixelLocation;
            if unsafe { ScreenToClient(self.hwnd.get(), &mut pos) } == 0 {
                continue;
            }
            let flags = info.pointerFlags;
            let phase = if flags & POINTER_FLAG_CANCELED != 0 {
                PenPhase::Cancel
            } else if flags & POINTER_FLAG_UP != 0 {
                if flags & POINTER_FLAG_INRANGE != 0 {
                    PenPhase::UpInRange
                } else {
                    PenPhase::Up
                }
            } else if flags & POINTER_FLAG_DOWN != 0 {
                PenPhase::Down
            } else if flags & POINTER_FLAG_INCONTACT != 0 {
                PenPhase::Update
            } else if flags & POINTER_FLAG_INRANGE != 0 {
                PenPhase::Hover
            } else {
                PenPhase::Leave
            };
            handled = pen.sample(
                info.frameId,
                NativePen {
                    id,
                    slot: 0,
                    x: pos.x,
                    y: pos.y,
                    phase,
                    captured_at: sample_time(now, ticks, info.dwTime),
                    attributes: measurements(sample),
                },
                &*self.send_pen,
            );
        }
        Some(handled)
    }
}

fn measurements(sample: &POINTER_PEN_INFO) -> PenAttributes {
    let fields = sample.penMask;
    PenAttributes {
        barrel: sample.penFlags & PEN_FLAG_BARREL != 0,
        eraser: sample.penFlags & PEN_FLAG_ERASER != 0,
        inverted: sample.penFlags & PEN_FLAG_INVERTED != 0,
        pressure: (fields & PEN_MASK_PRESSURE != 0 && sample.pressure <= 1024)
            .then_some(sample.pressure as u16),
        rotation: (fields & PEN_MASK_ROTATION != 0 && sample.rotation < 360)
            .then_some(sample.rotation as u16),
        tilt_x: (fields & PEN_MASK_TILT_X != 0 && (-90..=90).contains(&sample.tiltX))
            .then_some(sample.tiltX as i16),
        tilt_y: (fields & PEN_MASK_TILT_Y != 0 && (-90..=90).contains(&sample.tiltY))
            .then_some(sample.tiltY as i16),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pen_preserves_reported_zeroes_and_the_eraser_end() {
        let sample = POINTER_PEN_INFO {
            penFlags: PEN_FLAG_BARREL | PEN_FLAG_ERASER | PEN_FLAG_INVERTED,
            penMask: PEN_MASK_PRESSURE | PEN_MASK_ROTATION | PEN_MASK_TILT_X | PEN_MASK_TILT_Y,
            pressure: 0,
            rotation: 358,
            tiltX: -73,
            tiltY: 2,
            ..Default::default()
        };
        assert_eq!(
            measurements(&sample),
            PenAttributes {
                barrel: true,
                eraser: true,
                inverted: true,
                pressure: Some(0),
                rotation: Some(358),
                tilt_x: Some(-73),
                tilt_y: Some(2)
            }
        );
        assert_eq!(
            measurements(&POINTER_PEN_INFO::default()),
            PenAttributes::default()
        );
    }
}

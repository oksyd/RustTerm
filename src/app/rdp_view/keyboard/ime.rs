//! Keep server IME notifications scoped to the window while it owns RDP input.
use rustrdp::KeyboardIme;
use windows_sys::Win32::{
    Foundation::HWND,
    UI::Input::{
        Ime::{
            GCS_COMPSTR, HIMC, IME_CMODE_FULLSHAPE, IME_CMODE_KATAKANA, IME_CMODE_NATIVE,
            IME_CMODE_ROMAN, ImmAssociateContext, ImmCreateContext, ImmDestroyContext,
            ImmGetCompositionStringW, ImmGetContext, ImmGetConversionStatus, ImmGetOpenStatus,
            ImmIsIME, ImmReleaseContext, ImmSetConversionStatus, ImmSetOpenStatus,
        },
        KeyboardAndMouse::{GetFocus, GetKeyboardLayout},
    },
};

/// The default IMM context may be shared by every window on this thread.
/// Only change a private context and restore the original association on release.
pub(in crate::app::rdp_view) struct Context {
    hwnd: HWND,
    private: HIMC,
    previous: HIMC,
}

impl Context {
    pub(in crate::app::rdp_view) fn sync(slot: &mut Option<Self>, hwnd: HWND, status: KeyboardIme) {
        // SAFETY: called on the owning GPUI thread with its live window. We
        // never activate a different keyboard layout or create a background IME.
        if unsafe { GetFocus() != hwnd || ImmIsIME(GetKeyboardLayout(0)) == 0 } {
            return;
        }
        let Some((current, false)) = association(hwnd) else {
            return;
        };
        if slot
            .as_ref()
            .is_some_and(|ctx| ctx.hwnd != hwnd || ctx.private != current)
        {
            return;
        }
        if slot.is_none() {
            // SAFETY: the private context belongs exclusively to this UI thread.
            let private = unsafe { ImmCreateContext() };
            if private.is_null() {
                return;
            }
            // SAFETY: both the HWND and HIMC are owned by the current thread.
            let previous = unsafe { ImmAssociateContext(hwnd, private) };
            *slot = Some(Self {
                hwnd,
                private,
                previous,
            });
            if !matches!(association(hwnd), Some((active, false)) if active == private) {
                *slot = None;
                return;
            }
        }
        if let Some(ctx) = slot {
            ctx.apply(status);
        }
    }

    fn apply(&self, status: KeyboardIme) {
        // Only mirror language, width and transliteration. In particular a
        // peer must not be able to open the host's on-screen keyboard.
        const MODES: u32 =
            IME_CMODE_NATIVE | IME_CMODE_KATAKANA | IME_CMODE_FULLSHAPE | IME_CMODE_ROMAN;
        let mut mode = 0;
        let mut sentence = 0;
        // SAFETY: this is our associated context. Both output parameters are
        // writable and we preserve all unrelated settings and sentence mode.
        unsafe {
            if (ImmGetOpenStatus(self.private) != 0) != status.active() {
                ImmSetOpenStatus(self.private, i32::from(status.active()));
            }
            if status.active()
                && ImmGetConversionStatus(self.private, &mut mode, &mut sentence) != 0
            {
                let requested = (mode & !MODES) | (status.conversion_mode & MODES);
                if requested != mode {
                    ImmSetConversionStatus(self.private, requested, sentence);
                }
            }
        }
    }
}

fn association(hwnd: HWND) -> Option<(HIMC, bool)> {
    // SAFETY: the context is borrowed for a length query only. After release
    // its handle is used exclusively for identity comparison.
    unsafe {
        let context = ImmGetContext(hwnd);
        if context.is_null() {
            return None;
        }
        let composing = ImmGetCompositionStringW(context, GCS_COMPSTR, std::ptr::null_mut(), 0) > 0;
        ImmReleaseContext(hwnd, context);
        Some((context, composing))
    }
}

impl Drop for Context {
    fn drop(&mut self) {
        // SAFETY: GPUI releases keyboard control on the window's thread.
        // Do not replace an association the OS or another widget has changed.
        unsafe {
            if association(self.hwnd).is_some_and(|(active, _)| active == self.private) {
                ImmAssociateContext(self.hwnd, self.previous);
            }
            ImmDestroyContext(self.private);
        }
    }
}

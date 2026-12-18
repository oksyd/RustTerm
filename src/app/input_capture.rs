//! Native keyboard-shortcut inhibition for a single application window.
//!
//! A guard is owned by the RDP view and must be released before its window is
//! destroyed. It neither changes pointer confinement nor creates another GUI
//! connection. Pending requests are never reported as exclusive capture.

use crate::app::interaction::PromptGate;
use anyhow::Result;
#[cfg(not(windows))]
use anyhow::bail;
use gpui::Window;
#[cfg(target_os = "linux")]
use rustterm::i18n::messages as i18n_key;
use rustterm::rdp::RdpSender;

pub(crate) mod release_gesture;

#[cfg(target_os = "linux")]
pub(crate) mod linux_locks;

#[cfg(windows)]
pub(crate) fn keyboard_locks() -> Option<rustrdp::KeyboardLocks> {
    windows::keyboard_locks()
}

#[cfg(any(windows, test))]
mod windows;

#[cfg(target_os = "linux")]
mod wayland;
#[cfg(target_os = "linux")]
pub(crate) use wayland::{KeyboardIndicators, PhysicalReleaseGesture};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureStatus {
    Pending,
    Active,
    Denied,
}

pub struct InputCapture {
    #[cfg(target_os = "linux")]
    backend: wayland::Capture,
    #[cfg(windows)]
    backend: windows::Capture,
}

impl InputCapture {
    /// Request inhibition on the existing native window. The caller must keep
    /// the window alive until this guard has been dropped, including on shutdown.
    pub fn request(
        window: &Window,
        _sender: &RdpSender,
        _prompts: &PromptGate,
        _cx: &gpui::App,
    ) -> Result<Self> {
        #[cfg(target_os = "linux")]
        {
            // GPUI's X11 and test windows panic on raw handle access. Only the
            // active platform knows which backend actually owns this window.
            if _cx.compositor_name() != "Wayland" {
                bail!(rustterm::i18n::Message::new(
                    i18n_key::RDP_EXCLUSIVE_KEYBOARD_CONTROL_REQUIRES_A_NATIVE_WAYLAND_SESSION,
                ));
            }
            Ok(Self {
                backend: wayland::Capture::request(window)?,
            })
        }
        #[cfg(windows)]
        {
            Ok(Self {
                backend: windows::Capture::request(window, _sender, _prompts)?,
            })
        }
        #[cfg(not(any(target_os = "linux", windows)))]
        {
            let _ = window;
            bail!("Native keyboard capture is unavailable on this platform")
        }
    }

    /// Dispatch only already queued native events; never wait for the server.
    pub fn poll_status(&mut self) -> CaptureStatus {
        #[cfg(any(target_os = "linux", windows))]
        {
            self.backend.poll_status()
        }
        #[cfg(not(any(target_os = "linux", windows)))]
        {
            CaptureStatus::Denied
        }
    }

    /// Consume a physical release gesture after dispatching native events with
    /// poll_status. Both pending requests and active capture can be cancelled.
    pub fn take_release_request(&mut self) -> bool {
        #[cfg(target_os = "linux")]
        {
            self.backend.take_release_request()
        }
        #[cfg(not(target_os = "linux"))]
        {
            false
        }
    }

    /// Native physical keys held at the last poll, including the initial Enter
    /// snapshot. Wait for these to clear before switching system shortcut routing.
    pub fn has_held_keys(&self) -> bool {
        #[cfg(target_os = "linux")]
        {
            self.backend.has_held_keys()
        }
        #[cfg(not(target_os = "linux"))]
        {
            false
        }
    }

    /// Cancel the current gesture for an instantaneous local interaction such
    /// as scrolling. Ordinary GPUI KeyDown events must not call this: the native
    /// keyboard observer sees stable physical keys in their original order.
    pub fn interrupt_release_gesture(&mut self) {
        #[cfg(target_os = "linux")]
        self.backend.interrupt_release_gesture();
    }

    /// Keep gestures disabled while any pointer button or IME composition is
    /// held. This persists across native events until the caller clears it.
    pub fn set_release_blocked(&mut self, pointer_held: bool, composing: bool) {
        #[cfg(target_os = "linux")]
        self.backend.set_release_blocked(pointer_held || composing);
        #[cfg(windows)]
        self.backend.set_composing(composing);
        #[cfg(not(target_os = "linux"))]
        let _ = (pointer_held, composing);
    }

    #[cfg(windows)]
    pub fn modifiers_forwarded(&self, modifiers: gpui::Modifiers) {
        self.backend.modifiers_forwarded(modifiers);
    }

    #[cfg(windows)]
    pub fn reset_system_shortcuts(&self) {
        self.backend.reset_system_shortcuts();
    }

    #[cfg(windows)]
    pub fn chord_keys_held(&self) -> bool {
        self.backend.chord_keys_held()
    }

    #[cfg(windows)]
    pub fn take_gesture_interruption(&self) -> bool {
        self.backend.take_gesture_interruption()
    }

    #[cfg(windows)]
    pub fn key_press_generation(&self) -> u64 {
        self.backend.key_press_generation()
    }

    /// Win32 notifies the view when its hook loses ownership. Wayland needs
    /// periodic dispatch of its separate protocol event queue instead.
    pub fn revocation_signal(&self) -> Option<tokio_util::sync::CancellationToken> {
        #[cfg(windows)]
        {
            Some(self.backend.revocation_signal())
        }
        #[cfg(not(windows))]
        {
            None
        }
    }

    pub fn release(&mut self) {
        #[cfg(any(target_os = "linux", windows))]
        self.backend.release();
    }
}

impl Drop for InputCapture {
    fn drop(&mut self) {
        self.release();
    }
}

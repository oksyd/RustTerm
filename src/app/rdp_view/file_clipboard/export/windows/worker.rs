use super::{
    ExportError, Publication, ReadError, clipboard_sequence, ole::FileDataObject, open_clipboard,
};
use std::{
    ptr,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};
use tokio_util::sync::CancellationToken;
use windows::Win32::System::{
    Com::IDataObject,
    Ole::{OleInitialize, OleSetClipboard, OleUninitialize},
};
use windows::core::Interface;
use windows_sys::Win32::{
    Foundation::{GlobalFree, HGLOBAL, HWND},
    System::{
        DataExchange::{
            AddClipboardFormatListener, CloseClipboard, EmptyClipboard, GetClipboardOwner,
            OpenClipboard, SetClipboardData,
        },
        Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock},
    },
    UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, DispatchMessageW, GetMessageW, GetWindowThreadProcessId,
        HWND_MESSAGE, KillTimer, MSG, PostMessageW, SetTimer, WM_APP, WM_CLIPBOARDUPDATE, WM_TIMER,
    },
};

const PUBLISH: u32 = WM_APP + 1;
const REVOKE: u32 = WM_APP + 2;
// Clearing our expired virtual selection must not invalidate a subsequent
// remote copy whose snapshot was captured while the old offer was current.
static WITHDRAWAL: Mutex<Option<(u32, u32)>> = Mutex::new(None);

pub(super) fn matches_snapshot(sequence: u32) -> bool {
    let transition = WITHDRAWAL.lock();
    let current = clipboard_sequence();
    current == sequence || transition.is_ok_and(|t| *t == Some((sequence, current)))
}

const TIMEOUT: Duration = Duration::from_secs(4);

struct Publish {
    sequence: u32,
    content: Publication,
    cancelled: CancellationToken,
    pending: Arc<AtomicBool>,
    reply: mpsc::SyncSender<Result<(), ExportError>>,
}

pub(super) struct Publisher {
    window: usize,
    commands: mpsc::SyncSender<Publish>,
}

impl Publisher {
    pub(super) fn get() -> Result<&'static Self, ExportError> {
        static PUBLISHER: OnceLock<Result<Publisher, ExportError>> = OnceLock::new();
        PUBLISHER
            .get_or_init(Self::start)
            .as_ref()
            .map_err(|error| *error)
    }

    fn start() -> Result<Self, ExportError> {
        let (commands, incoming) = mpsc::sync_channel(1);
        let (ready, started) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("rdp-clipboard".into())
            .spawn(move || {
                // SAFETY: this new thread owns its STA and pumps it for the lifetime of the clipboard.
                if unsafe { OleInitialize(None) }.is_err() {
                    let _ = ready.send(Err(ExportError::Failed));
                    return;
                }
                let _ole = std::mem::DropGuard::new((), |()| unsafe { OleUninitialize() });
                let window = Window::new();
                match window {
                    Ok(window) => {
                        if ready.send(Ok(window.0 as usize)).is_ok() {
                            run(window, incoming);
                        }
                    }
                    Err(error) => {
                        let _ = ready.send(Err(error));
                    }
                }
            })
            .map_err(|_| ExportError::Failed)?;
        let window = started
            .recv_timeout(TIMEOUT)
            .map_err(|_| ExportError::Failed)??;
        Ok(Self { window, commands })
    }

    pub(super) fn owns_clipboard(&self) -> bool {
        // SAFETY: the window lives on the publication thread for application lifetime.
        owned_by_thread(self.window as HWND)
    }

    pub(super) fn revoke(&self) {
        // SAFETY: the worker inspects the current token and OLE identity on its STA.
        unsafe {
            PostMessageW(self.window as HWND, REVOKE, 0, 0);
        }
    }

    pub(super) fn publish(
        &self,
        sequence: u32,
        content: Publication,
        cancelled: CancellationToken,
    ) -> Result<(), ExportError> {
        let (reply, result) = mpsc::sync_channel(1);
        let pending = Arc::new(AtomicBool::new(true));
        self.commands
            .try_send(Publish {
                sequence,
                content,
                cancelled: cancelled.clone(),
                pending: pending.clone(),
                reply,
            })
            .map_err(|_| ExportError::Failed)?;
        // SAFETY: wake the owning message thread; no pointers cross through the message.
        if unsafe { PostMessageW(self.window as HWND, PUBLISH, 0, 0) } != 0
            && let Ok(outcome) = result.recv_timeout(TIMEOUT)
        {
            return outcome;
        }
        if pending.swap(false, Ordering::AcqRel) {
            cancelled.cancel();
            return Err(ExportError::Failed);
        }
        // The worker is committing. Its result determines whether the source
        // files must stay alive for Explorer even if the selection has changed.
        result.recv().map_err(|_| ExportError::Failed)?
    }
}

fn run(window: Window, incoming: mpsc::Receiver<Publish>) {
    let mut current: Option<(Option<IDataObject>, CancellationToken)> = None;
    let mut message = MSG::default();
    // SAFETY: this thread created the window and owns its message queue.
    while unsafe { GetMessageW(&mut message, ptr::null_mut(), 0, 0) } > 0 {
        match message.message {
            PUBLISH if message.hwnd == window.0 => {
                while let Ok(command) = incoming.try_recv() {
                    let result = write(
                        &window,
                        command.content,
                        command.sequence,
                        &command.cancelled,
                        &command.pending,
                    );
                    let result = result.map(|object| {
                        if let Some((_, previous)) =
                            current.replace((object, command.cancelled.clone()))
                        {
                            previous.cancel();
                        }
                    });
                    if result.is_err() {
                        command.cancelled.cancel();
                    }
                    let _ = command.reply.send(result);
                }
            }
            REVOKE | WM_TIMER
                if message.hwnd == window.0
                    && (message.message == REVOKE || message.wParam == REVOKE as usize) =>
            {
                unsafe {
                    KillTimer(window.0, REVOKE as usize);
                }
                if let Some((Some(object), token)) = &current
                    && token.is_cancelled()
                {
                    if withdraw(window.0, object) {
                        current = None;
                    } else {
                        // Another process can hold the clipboard while asking our STA for data.
                        // Leave the message pump available until the clipboard can be opened.
                        unsafe {
                            SetTimer(window.0, REVOKE as usize, 200, None);
                        }
                    }
                }
            }
            WM_CLIPBOARDUPDATE if message.hwnd == window.0 => {
                // Delayed rendering can change the sequence without replacing our clipboard object.
                if let Some((object, _)) = &current
                    && !match object {
                        // OleIsCurrentClipboard distinguishes S_OK from S_FALSE.
                        Some(object) => current_object(object),
                        None => unsafe { GetClipboardOwner() == window.0 },
                    }
                    && let Some((_, previous)) = current.take()
                {
                    previous.cancel();
                }
            }
            _ => unsafe {
                DispatchMessageW(&message);
            },
        }
    }
    if let Some((_, previous)) = current {
        previous.cancel();
    }
}

fn current_object(object: &IDataObject) -> bool {
    // SAFETY: invoked on the STA that called OleSetClipboard with this exact object.
    unsafe { windows_sys::Win32::System::Ole::OleIsCurrentClipboard(object.as_raw()) == 0 }
}

fn withdraw(window: HWND, object: &IDataObject) -> bool {
    let before = clipboard_sequence();
    if !current_object(object) {
        return true;
    }
    // SAFETY: recheck the sequence under the system clipboard lock. An external
    // copy between checking OLE identity and acquiring the lock must survive.
    unsafe {
        if OpenClipboard(window) == 0 {
            return false;
        }
        let _lock = std::mem::DropGuard::new((), |()| {
            CloseClipboard();
        });
        let Ok(mut transition) = WITHDRAWAL.lock() else {
            return false;
        };
        if clipboard_sequence() != before {
            return false;
        }
        if EmptyClipboard() == 0 {
            return false;
        }
        *transition = Some((before, clipboard_sequence()));
    }
    true
}

// OLE uses a private clipboard owner HWND in the publisher's apartment.
fn owned_by_thread(window: HWND) -> bool {
    // SAFETY: handle queries accept null or recently destroyed windows.
    unsafe {
        let thread = GetWindowThreadProcessId(window, ptr::null_mut());
        thread != 0 && GetWindowThreadProcessId(GetClipboardOwner(), ptr::null_mut()) == thread
    }
}

fn write(
    window: &Window,
    content: Publication,
    sequence: u32,
    cancelled: &CancellationToken,
    pending: &AtomicBool,
) -> Result<Option<IDataObject>, ExportError> {
    let operation = match &content {
        Publication::Content(_, operation) => operation.clone(),
        Publication::Files(_) => None,
    };
    let stopped = || {
        cancelled.is_cancelled()
            || operation
                .as_ref()
                .is_some_and(CancellationToken::is_cancelled)
    };
    let claim = || {
        if !matches_snapshot(sequence) || stopped() || !pending.swap(false, Ordering::AcqRel) {
            return Err(ExportError::Changed);
        }
        Ok(())
    };
    let buffers = match content {
        Publication::Files(files) => {
            let object: IDataObject = FileDataObject::new(files)?.into();
            claim()?;
            // SAFETY: OleSetClipboard retains the object in this message-pumping STA.
            unsafe { OleSetClipboard(&object) }.map_err(|_| ExportError::Failed)?;
            return Ok(Some(object));
        }
        Publication::Content(content, _) => content
            .0
            .into_iter()
            .map(|(format, bytes)| Buffer::new(&bytes).map(|buffer| (format, buffer)))
            .collect::<Result<Vec<_>, _>>()?,
    };
    let _lock = open_clipboard(window.0, stopped).map_err(|error| {
        if error == ReadError::Cancelled {
            ExportError::Changed
        } else {
            ExportError::Failed
        }
    })?;
    // Claim the commit before emptying the clipboard so a timeout that wins
    // this race leaves the old selection in place.
    claim()?;
    // SAFETY: this thread has the clipboard open with its own live HWND.
    if unsafe { EmptyClipboard() } == 0 {
        return Err(ExportError::Failed);
    }
    for (format, buffer) in buffers {
        buffer.publish(format)?;
    }
    // The next owner may copy immediately after this lock is released. The
    // payload has already been published, independently of later ownership.
    Ok(None)
}

struct Window(HWND);
impl Window {
    fn new() -> Result<Self, ExportError> {
        // SAFETY: STATIC is a system class. The message-only window never shows UI.
        let window = Self(unsafe {
            CreateWindowExW(
                0,
                windows_sys::w!("STATIC"),
                ptr::null(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null(),
            )
        });
        if window.0.is_null() || unsafe { AddClipboardFormatListener(window.0) } == 0 {
            return Err(ExportError::Failed);
        }
        Ok(window)
    }
}
impl Drop for Window {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: this thread owns the window; destruction removes its listener.
            unsafe {
                DestroyWindow(self.0);
            }
        }
    }
}

pub(super) struct Buffer(HGLOBAL);
impl Buffer {
    pub(super) fn into_raw(mut self) -> HGLOBAL {
        std::mem::replace(&mut self.0, ptr::null_mut())
    }
    pub(super) fn new(bytes: &[u8]) -> Result<Self, ExportError> {
        // SAFETY: this guard owns the allocation until transferred to Windows.
        unsafe {
            let memory = Self(GlobalAlloc(GMEM_MOVEABLE, bytes.len()));
            if memory.0.is_null() {
                return Err(ExportError::Failed);
            }
            let data = GlobalLock(memory.0);
            if data.is_null() {
                return Err(ExportError::Failed);
            }
            ptr::copy_nonoverlapping(bytes.as_ptr(), data.cast(), bytes.len());
            GlobalUnlock(memory.0);
            Ok(memory)
        }
    }

    fn publish(mut self, format: u32) -> Result<(), ExportError> {
        // SAFETY: the memory is unlocked and this thread owns the open clipboard.
        // Only success transfers the buffer to Windows.
        if format == 0 || unsafe { SetClipboardData(format, self.0) }.is_null() {
            return Err(ExportError::Failed);
        }
        self.0 = ptr::null_mut();
        Ok(())
    }
}
impl Drop for Buffer {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: only buffers not transferred to Windows remain non-null.
            unsafe {
                GlobalFree(self.0);
            }
        }
    }
}

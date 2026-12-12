//! One outstanding operation on an independent asynchronous directory handle.
use super::*;
use std::{cell::UnsafeCell, os::windows::io::OwnedHandle};
use windows_sys::Win32::{
    Foundation::{ERROR_IO_INCOMPLETE, ERROR_NOTIFY_ENUM_DIR},
    Storage::FileSystem::{FILE_FLAG_OVERLAPPED, FILE_LIST_DIRECTORY, ReadDirectoryChangesW},
    System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED},
    System::Threading::CreateEventW,
};

pub(in crate::rdp::shared_drives) struct Watch {
    dir: File,
    _event: OwnedHandle,
    overlapped: Box<UnsafeCell<OVERLAPPED>>,
    buffer: Box<UnsafeCell<[u32; 4096]>>,
    pending: bool,
}

impl Watch {
    pub(in crate::rdp::shared_drives) fn new(
        file: &File,
        subtree: bool,
        filter: u32,
    ) -> IoResult<Self> {
        // SAFETY: The original handle stays live. No user-provided path is resolved.
        let handle = unsafe {
            ReOpenFile(
                file.as_raw_handle(),
                FILE_LIST_DIRECTORY,
                SHARE_ALL,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_OVERLAPPED,
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(status(io::Error::last_os_error()));
        }
        // SAFETY: ReOpenFile returned an independently owned handle.
        let dir = unsafe { File::from_raw_handle(handle) };
        // SAFETY: A private manual-reset event for this single OVERLAPPED.
        let event = unsafe { CreateEventW(ptr::null(), 1, 0, ptr::null()) };
        if event.is_null() {
            return Err(status(io::Error::last_os_error()));
        }
        let mut watch = Self {
            dir,
            // SAFETY: CreateEventW returned a new, non-null handle.
            _event: unsafe { OwnedHandle::from_raw_handle(event) },
            overlapped: Box::new(UnsafeCell::new(OVERLAPPED {
                hEvent: event,
                ..Default::default()
            })),
            buffer: Box::new(UnsafeCell::new([0; 4096])),
            pending: false,
        };
        // SAFETY: Both allocations are stable, DWORD-aligned and retained until
        // completion, including cancellation. The handle has exactly one IRP.
        check(unsafe {
            ReadDirectoryChangesW(
                handle,
                watch.buffer.get().cast(),
                size_of::<[u32; 4096]>() as u32,
                i32::from(subtree),
                filter,
                ptr::null_mut(),
                watch.overlapped.get(),
                None,
            )
        })?;
        watch.pending = true;
        Ok(watch)
    }

    pub(in crate::rdp::shared_drives) fn poll(&mut self) -> Option<IoResult<Vec<u8>>> {
        let mut bytes = 0;
        // SAFETY: The OVERLAPPED and directory belong to this single request.
        let ok = unsafe {
            GetOverlappedResult(
                self.dir.as_raw_handle(),
                self.overlapped.get(),
                &mut bytes,
                0,
            )
        };
        if ok == 0 {
            let error = io::Error::last_os_error();
            let code = error.raw_os_error().map(|code| code as u32);
            if code == Some(ERROR_IO_INCOMPLETE) {
                return None;
            }
            self.pending = false;
            return Some(Err(if code == Some(ERROR_NOTIFY_ENUM_DIR) {
                NOTIFY_ENUM_DIR
            } else {
                status(error)
            }));
        }
        self.pending = false;
        if bytes == 0 || bytes as usize > size_of::<[u32; 4096]>() {
            return Some(Err(NOTIFY_ENUM_DIR));
        }
        // SAFETY: The completed buffer contains the same FILE_NOTIFY_INFORMATION
        // records required by MS-SMB2 CHANGE_NOTIFY, limited to the returned size.
        let data =
            unsafe { std::slice::from_raw_parts(self.buffer.get().cast::<u8>(), bytes as usize) };
        Some(Ok(data.to_vec()))
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        if self.pending {
            let handle = self.dir.as_raw_handle();
            let mut bytes = 0;
            // SAFETY: CancelIoEx does not wait. Drain the request before releasing
            // either allocation, even when completion races with cancellation.
            unsafe {
                CancelIoEx(handle, self.overlapped.get());
                GetOverlappedResult(handle, self.overlapped.get(), &mut bytes, 1);
            }
        }
    }
}

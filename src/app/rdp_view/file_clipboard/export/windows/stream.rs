use super::super::super::virtual_files::FileStream;
use std::{ffi::c_void, io::SeekFrom, ptr, sync::Mutex};
use windows::{
    Win32::{
        Foundation::{
            E_POINTER, S_FALSE, S_OK, STG_E_ACCESSDENIED, STG_E_INVALIDFUNCTION, STG_E_READFAULT,
            STG_E_SEEKERROR, STG_E_WRITEFAULT,
        },
        System::Com::{
            ISequentialStream_Impl, IStream, IStream_Impl, LOCKTYPE, STATFLAG, STATFLAG_NONAME,
            STATSTG, STGC, STGTY_STREAM, STREAM_SEEK, STREAM_SEEK_CUR, STREAM_SEEK_END,
            STREAM_SEEK_SET,
        },
    },
    core::{HRESULT, HSTRING, Ref, Result, implement},
};

#[implement(IStream)]
pub(super) struct RemoteStream(Mutex<FileStream>);

impl From<FileStream> for RemoteStream {
    fn from(source: FileStream) -> Self {
        Self(Mutex::new(source))
    }
}

impl ISequentialStream_Impl for RemoteStream_Impl {
    fn Read(&self, output: *mut c_void, count: u32, read: *mut u32) -> HRESULT {
        // SAFETY: OLE supplies count writable bytes and an optional output count.
        unsafe {
            if !read.is_null() {
                read.write(0);
            }
            if output.is_null() && count != 0 {
                return E_POINTER;
            }
            let Ok(mut stream) = self.0.lock() else {
                return STG_E_READFAULT;
            };
            let mut copied = 0usize;
            let result = stream.read(count, |data| {
                ptr::copy_nonoverlapping(
                    data.as_ptr(),
                    output.cast::<u8>().add(copied),
                    data.len(),
                );
                copied += data.len();
            });
            if !read.is_null() {
                read.write(copied as u32);
            }
            match result {
                Ok(n) if n == count => S_OK,
                Ok(_) => S_FALSE,
                Err(_) => STG_E_READFAULT,
            }
        }
    }

    fn Write(&self, _: *const c_void, _: u32, written: *mut u32) -> HRESULT {
        if !written.is_null() {
            // SAFETY: optional OLE output pointer.
            unsafe { written.write(0) };
        }
        STG_E_ACCESSDENIED
    }
}

impl IStream_Impl for RemoteStream_Impl {
    fn Seek(&self, delta: i64, origin: STREAM_SEEK, position: *mut u64) -> Result<()> {
        let origin = match origin {
            // IStream::Seek interprets the SET displacement as unsigned.
            STREAM_SEEK_SET => SeekFrom::Start(delta as u64),
            STREAM_SEEK_CUR => SeekFrom::Current(delta),
            STREAM_SEEK_END => SeekFrom::End(delta),
            _ => return Err(STG_E_INVALIDFUNCTION.into()),
        };
        let offset = self
            .0
            .lock()
            .map_err(|_| STG_E_READFAULT)?
            .seek(origin)
            .ok_or(STG_E_SEEKERROR)?;
        // SAFETY: caller may omit the resulting position.
        if !position.is_null() {
            unsafe { position.write(offset) };
        }
        Ok(())
    }

    fn SetSize(&self, _: u64) -> Result<()> {
        Err(STG_E_ACCESSDENIED.into())
    }

    fn CopyTo(
        &self,
        destination: Ref<'_, IStream>,
        count: u64,
        read: *mut u64,
        written: *mut u64,
    ) -> Result<()> {
        // SAFETY: both OLE output counts are optional and valid during the call.
        unsafe {
            if !read.is_null() {
                read.write(0);
            }
            if !written.is_null() {
                written.write(0);
            }
        }
        let destination = destination.ok()?;
        let mut copied = 0;
        let mut buffer = Vec::new();
        while copied < count {
            let length = (count - copied).min(u64::from(rustrdp::MAX_CLIPBOARD_FILE_CHUNK)) as u32;
            buffer.clear();
            self.0
                .lock()
                .map_err(|_| STG_E_READFAULT)?
                .read(length, |part| buffer.extend_from_slice(part))
                .map_err(|_| STG_E_READFAULT)?;
            // SAFETY: this chunk is initialized, and remains live during the synchronous write.
            unsafe {
                if !read.is_null() {
                    read.write(copied + buffer.len() as u64);
                }
                if buffer.is_empty() {
                    break;
                }
                let mut n = 0;
                let status =
                    destination.Write(buffer.as_ptr().cast(), buffer.len() as u32, Some(&mut n));
                status.ok()?;
                if n as usize != buffer.len() {
                    return Err(STG_E_WRITEFAULT.into());
                }
                copied += u64::from(n);
                if !written.is_null() {
                    written.write(copied);
                }
            }
        }
        Ok(())
    }

    fn Commit(&self, _: &STGC) -> Result<()> {
        Ok(())
    }
    fn Revert(&self) -> Result<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }
    fn LockRegion(&self, _: u64, _: u64, _: &LOCKTYPE) -> Result<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }
    fn UnlockRegion(&self, _: u64, _: u64, _: u32) -> Result<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }

    fn Stat(&self, stat: *mut STATSTG, flags: &STATFLAG) -> Result<()> {
        if stat.is_null() {
            return Err(E_POINTER.into());
        }
        let source = self.0.lock().map_err(|_| STG_E_READFAULT)?;
        // SAFETY: SHStrDupW returns a COM task allocation for the caller to free.
        let name = if flags.0 & STATFLAG_NONAME.0 == 0 {
            unsafe { windows::Win32::UI::Shell::SHStrDupW(&HSTRING::from(source.name.as_ref()))? }
        } else {
            Default::default()
        };
        // SAFETY: the caller owns this writable STATSTG output.
        unsafe {
            stat.write(STATSTG {
                r#type: STGTY_STREAM.0 as u32,
                cbSize: source.size,
                pwcsName: name,
                ..Default::default()
            })
        };
        Ok(())
    }

    fn Clone(&self) -> Result<IStream> {
        let source = self.0.lock().map_err(|_| STG_E_READFAULT)?.clone();
        Ok(RemoteStream::from(source).into())
    }
}

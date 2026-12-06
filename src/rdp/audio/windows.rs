//! WinMM routes WAVE_MAPPER playback to the current default output endpoint.
use super::RdpError;
use rustrdp::AudioFormat;
use std::{
    cell::UnsafeCell,
    collections::VecDeque,
    io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};
use windows_sys::Win32::{
    Foundation::WAIT_OBJECT_0,
    Media::Audio::{
        CALLBACK_FUNCTION, HWAVEOUT, WAVE_FORMAT_PCM, WAVE_MAPPER, WAVEFORMATEX, WAVEHDR,
        WAVERR_STILLPLAYING, waveOutClose, waveOutOpen, waveOutPrepareHeader, waveOutReset,
        waveOutUnprepareHeader, waveOutWrite,
    },
    Media::{MM_WOM_CLOSE, MM_WOM_DONE},
    System::Threading::{CreateEventW, INFINITE, SetEvent, WaitForSingleObject},
};

mod playback;
pub(super) use playback::{Completion, Playback};
mod microphone;
use microphone::CaptureDevice;
#[path = "capture.rs"]
mod capture;
pub(super) use capture::{Capture, Captured};

type Wake = Arc<OwnedHandle>;

fn wake_pair() -> io::Result<(Wake, Wake)> {
    // One worker consumes notifications from both WinMM and the protocol queue.
    let handle = unsafe { CreateEventW(ptr::null(), 0, 0, ptr::null()) };
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    let wake = Arc::new(unsafe { OwnedHandle::from_raw_handle(handle) });
    Ok((wake.clone(), wake))
}

fn wake(event: &Wake) {
    unsafe { SetEvent(event.as_raw_handle()) };
}

struct Device {
    wave: Option<Wave>,
    event: Wake,
    stopped: Arc<AtomicBool>,
}

impl Device {
    fn new(event: Wake, stopped: Arc<AtomicBool>) -> Self {
        Self {
            wave: None,
            event,
            stopped,
        }
    }

    fn play(
        &mut self,
        format: AudioFormat,
        data: &mut Vec<u8>,
        muted: &AtomicBool,
    ) -> Result<(), ()> {
        if self.wave.as_ref().is_none_or(|wave| wave.format != format) {
            self.close(muted)?;
            self.wave = Some(Wave::open(format, self.event.clone())?);
        }
        loop {
            if self.stopped.load(Ordering::Acquire) || muted.load(Ordering::Acquire) {
                self.reset();
                return Ok(());
            }
            let wave = self.wave.as_mut().ok_or(())?;
            wave.reap()?;
            // Keep about 100 ms available to the driver, with a hard bound on
            // header count even for servers sending very small blocks.
            if wave.bytes < format.sample_rate as usize * usize::from(format.channels) * 2 / 10
                && wave.buffers.len() < 32
            {
                return wave.submit(std::mem::take(data));
            }
            self.wait_event()?;
        }
    }

    fn reset(&mut self) {
        self.wave.take();
    }

    fn close(&mut self, muted: &AtomicBool) -> Result<(), ()> {
        while !self.stopped.load(Ordering::Acquire) && !muted.load(Ordering::Acquire) {
            let Some(wave) = &mut self.wave else { break };
            wave.reap()?;
            if wave.buffers.is_empty() {
                break;
            }
            self.wait_event()?;
        }
        self.reset();
        Ok(())
    }

    fn wait(&mut self, muted: &AtomicBool) -> Result<(), ()> {
        if muted.load(Ordering::Acquire) {
            self.reset();
        } else if let Some(wave) = &mut self.wave {
            wave.reap()?;
        }
        self.wait_event()
    }

    fn wait_event(&self) -> Result<(), ()> {
        if unsafe { WaitForSingleObject(self.event.as_raw_handle(), INFINITE) } == WAIT_OBJECT_0 {
            Ok(())
        } else {
            Err(())
        }
    }
}

// Both allocations remain at stable addresses from prepare until unprepare.
// WinMM updates the header asynchronously; only the API reads its status.
struct Buffer {
    header: Box<UnsafeCell<WAVEHDR>>,
    data: Vec<u8>,
}

struct Wave {
    handle: HWAVEOUT,
    completed: Arc<Returned>,
    format: AudioFormat,
    buffers: VecDeque<Buffer>,
    bytes: usize,
}

// WinMM returns audio buffers in playback order. Keep its callback context
// alive until the final close notification, including after an endpoint error.
struct Returned {
    count: AtomicUsize,
    event: Wake,
}

unsafe extern "system" fn wave_message(
    _: HWAVEOUT,
    message: u32,
    context: usize,
    _: usize,
    _: usize,
) {
    let address = context as *const Returned;
    match message {
        MM_WOM_DONE => {
            let completed = unsafe { &*address };
            completed.count.fetch_add(1, Ordering::Release);
            wake(&completed.event);
        }
        MM_WOM_CLOSE => drop(unsafe { Arc::from_raw(address) }),
        _ => {}
    }
}

const HEADER_SIZE: u32 = size_of::<WAVEHDR>() as u32;

impl Wave {
    fn open(format: AudioFormat, event: Wake) -> Result<Self, ()> {
        let alignment = format.channels * 2;
        let pcm = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: format.channels,
            nSamplesPerSec: format.sample_rate,
            nAvgBytesPerSec: format.sample_rate * u32::from(alignment),
            nBlockAlign: alignment,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        let completed = Arc::new(Returned {
            count: AtomicUsize::new(0),
            event,
        });
        let callback_context = Arc::into_raw(completed.clone());
        let mut handle = ptr::null_mut();
        if unsafe {
            waveOutOpen(
                &mut handle,
                WAVE_MAPPER,
                &pcm,
                wave_message as *const () as usize,
                callback_context as usize,
                CALLBACK_FUNCTION,
            )
        } != 0
        {
            drop(unsafe { Arc::from_raw(callback_context) });
            return Err(());
        }
        Ok(Self {
            handle,
            completed,
            format,
            buffers: VecDeque::new(),
            bytes: 0,
        })
    }

    fn submit(&mut self, mut data: Vec<u8>) -> Result<(), ()> {
        if data.is_empty() {
            return Ok(());
        }
        let header = Box::new(UnsafeCell::new(WAVEHDR {
            lpData: data.as_mut_ptr(),
            dwBufferLength: data.len().try_into().map_err(|_| ())?,
            ..WAVEHDR::default()
        }));
        let address = header.get();
        if unsafe { waveOutPrepareHeader(self.handle, address, HEADER_SIZE) } != 0 {
            return Err(());
        }
        self.bytes += data.len();
        self.buffers.push_back(Buffer { header, data });
        if unsafe { waveOutWrite(self.handle, address, HEADER_SIZE) } != 0 {
            return Err(());
        }
        Ok(())
    }

    fn reap(&mut self) -> Result<(), ()> {
        while self.completed.count.load(Ordering::Acquire) > 0 {
            let Some(buffer) = self.buffers.front() else {
                return Err(());
            };
            match unsafe { waveOutUnprepareHeader(self.handle, buffer.header.get(), HEADER_SIZE) } {
                0 => {
                    self.completed.count.fetch_sub(1, Ordering::Relaxed);
                    self.bytes -= buffer.data.len();
                    self.buffers.pop_front();
                }
                WAVERR_STILLPLAYING => break,
                _ => return Err(()),
            }
        }
        Ok(())
    }
}

impl Drop for Wave {
    fn drop(&mut self) {
        // Reset returns all outstanding buffers, including on cancellation.
        // Never free memory or a callback handle still owned by a broken driver.
        unsafe { waveOutReset(self.handle) };
        for buffer in self.buffers.drain(..) {
            if unsafe { waveOutUnprepareHeader(self.handle, buffer.header.get(), HEADER_SIZE) } != 0
            {
                std::mem::forget(buffer);
            }
        }
        unsafe { waveOutClose(self.handle) };
    }
}

#[cfg(test)]
mod tests;

//! Event-driven WASAPI capture on the default communications endpoint.
use super::{AudioFormat, Wake, playback::MAX_BYTES};
use std::{
    os::windows::io::AsRawHandle,
    ptr,
    sync::{Arc, atomic::AtomicBool},
};
use windows::Win32::{
    Foundation::HANDLE,
    Media::Audio::{
        AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY, AUDCLNT_BUFFERFLAGS_SILENT,
        AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
        AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
        IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator,
        WAVE_FORMAT_PCM, WAVEFORMATEX, eCapture, eCommunications,
    },
    System::Com::{
        CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
    },
};
use windows_sys::Win32::{
    Foundation::WAIT_OBJECT_0,
    System::Threading::{INFINITE, WaitForSingleObject},
};

pub(super) struct CaptureDevice {
    stream: Option<Stream>,
    com: bool,
    event: Wake,
}

struct Stream {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    align: usize,
}

impl Drop for Stream {
    fn drop(&mut self) {
        let _ = unsafe { self.client.Stop() };
    }
}
impl Drop for CaptureDevice {
    fn drop(&mut self) {
        self.reset();
        if self.com {
            unsafe { CoUninitialize() };
        }
    }
}

impl CaptureDevice {
    pub(super) fn new(event: Wake, _: Arc<AtomicBool>) -> Self {
        Self {
            event,
            stream: None,
            com: false,
        }
    }

    pub(super) fn open_microphone(&mut self, format: AudioFormat) -> Result<(), ()> {
        if self.stream.is_some() {
            return Ok(());
        }
        if !self.com {
            unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
                .ok()
                .map_err(|_| ())?;
            self.com = true;
        }
        let block = format.channels.checked_mul(2).ok_or(())?;
        let pcm = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: format.channels,
            nSamplesPerSec: format.sample_rate,
            nAvgBytesPerSec: format.sample_rate.checked_mul(u32::from(block)).ok_or(())?,
            nBlockAlign: block,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        // All interfaces are created, used and released on this capture thread.
        let open = || -> windows::core::Result<Stream> {
            unsafe {
                let enumerator: IMMDeviceEnumerator =
                    CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
                let device = enumerator.GetDefaultAudioEndpoint(eCapture, eCommunications)?;
                let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
                client.Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                        | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                        | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                    0,
                    0,
                    &pcm,
                    None,
                )?;
                client.SetEventHandle(HANDLE(self.event.as_raw_handle()))?;
                let capture = client.GetService::<IAudioCaptureClient>()?;
                client.Start()?;
                Ok(Stream {
                    client,
                    capture,
                    align: usize::from(block),
                })
            }
        };
        self.stream = Some(open().map_err(|_| ())?);
        Ok(())
    }

    pub(super) fn reset(&mut self) {
        self.stream = None;
    }

    pub(super) fn wait_for_capture_control(&mut self) -> Result<(), ()> {
        if unsafe { WaitForSingleObject(self.event.as_raw_handle(), INFINITE) } == WAIT_OBJECT_0 {
            Ok(())
        } else {
            Err(())
        }
    }

    pub(super) fn read_microphone(&mut self, bytes: &mut Vec<u8>) -> Result<bool, ()> {
        let stream = self.stream.as_ref().ok_or(())?;
        if unsafe { stream.capture.GetNextPacketSize() }.map_err(|_| ())? == 0 {
            self.wait_for_capture_control()?;
            return Ok(false);
        }
        let (mut source, mut frames, mut flags) = (ptr::null_mut(), 0, 0);
        unsafe {
            stream
                .capture
                .GetBuffer(&mut source, &mut frames, &mut flags, None, None)
        }
        .map_err(|_| ())?;
        let discontinuity = flags & AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32 != 0;
        if discontinuity {
            bytes.clear();
        }
        let count = (frames as usize).checked_mul(stream.align);
        let result = match count {
            Some(len) if len <= MAX_BYTES.saturating_sub(bytes.len()) => {
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 {
                    bytes.resize(bytes.len() + len, 0);
                    Ok(discontinuity)
                } else if len == 0 {
                    Ok(discontinuity)
                } else if source.is_null() {
                    Err(())
                } else {
                    // GetBuffer lends exactly this many PCM frames until ReleaseBuffer.
                    bytes.extend_from_slice(unsafe { std::slice::from_raw_parts(source, len) });
                    Ok(discontinuity)
                }
            }
            _ => Err(()),
        };
        unsafe { stream.capture.ReleaseBuffer(frames) }.map_err(|_| ())?;
        result
    }
}

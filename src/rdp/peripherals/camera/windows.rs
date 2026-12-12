use super::{Device, MAX_SAMPLE, MediaType, VideoFormat, device_id, modes};
use ::windows::Win32::{
    Media::MediaFoundation::*,
    System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize},
};
use libloading::os::windows::Library;
use std::{
    ffi::c_void,
    ptr,
    sync::mpsc::{self, Receiver, SyncSender},
    time::Duration,
};
use windows_core::{GUID, HRESULT, Interface};
use windows_sys::Win32::System::LibraryLoader::LOAD_LIBRARY_SEARCH_SYSTEM32;

const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

fn supported(subtype: GUID, size: u64, rate: u64) -> Option<MediaType> {
    let format = if subtype == MFVideoFormat_MJPG {
        VideoFormat::Mjpeg
    } else if subtype == MFVideoFormat_YUY2 {
        VideoFormat::Yuy2
    } else {
        return None;
    };
    let unpack = |value: u64| ((value >> 32) as u32, value as u32);
    MediaType::new(format, unpack(size), unpack(rate))
}

fn native_format(media: &IMFMediaType) -> Option<MediaType> {
    // SAFETY: Media Foundation supplies the native declaration and owns
    // the attribute store for the lifetime of the borrowed COM object.
    unsafe {
        let format = supported(
            media.GetGUID(&MF_MT_SUBTYPE).ok()?,
            media.GetUINT64(&MF_MT_FRAME_SIZE).ok()?,
            media.GetUINT64(&MF_MT_FRAME_RATE).ok()?,
        )?;
        if format.format() == VideoFormat::Yuy2 {
            let bytes = format.size().0.checked_mul(2)?;
            if media.GetUINT32(&MF_MT_DEFAULT_STRIDE).unwrap_or(bytes) != bytes {
                return None;
            }
        }
        Some(format)
    }
}

fn attribute(device: &IMFActivate, key: &GUID) -> Option<String> {
    // SAFETY: GetString receives a buffer with room for the terminator.
    unsafe {
        let len = device.GetStringLength(key).ok()? as usize;
        if !(1..=32767).contains(&len) {
            return None;
        }
        let mut value = vec![0u16; len + 1];
        device.GetString(key, &mut value, None).ok()?;
        String::from_utf16(&value[..len]).ok()
    }
}

// A symbolic link can be reused by a replacement camera in the same USB
// port. Virtual sources without a PnP devnode keep their MF identity.
fn arrival(link: &str) -> Option<u64> {
    use windows_sys::Win32::Devices::{
        DeviceAndDriverInstallation::{
            CM_Get_DevNode_PropertyW, CM_Get_Device_Interface_PropertyW, CM_LOCATE_DEVNODE_NORMAL,
            CM_Locate_DevNodeW, CR_SUCCESS, MAX_DEVICE_ID_LEN,
        },
        Properties::{
            DEVPKEY_Device_InstanceId, DEVPKEY_Device_LastArrivalDate, DEVPROP_TYPE_FILETIME,
            DEVPROP_TYPE_STRING,
        },
    };
    let path: Vec<u16> = link.encode_utf16().chain([0]).collect();
    let mut instance = [0u16; MAX_DEVICE_ID_LEN as usize];
    let mut kind = 0;
    let mut size = std::mem::size_of_val(&instance) as u32;
    let mut node = 0;
    let mut date = 0u64;
    // SAFETY: CM receives the respective byte sizes of two aligned output
    // buffers. Check the string and FILETIME shapes before consuming them.
    unsafe {
        if CM_Get_Device_Interface_PropertyW(
            path.as_ptr(),
            &DEVPKEY_Device_InstanceId,
            &mut kind,
            instance.as_mut_ptr().cast(),
            &mut size,
            0,
        ) != CR_SUCCESS
            || kind != DEVPROP_TYPE_STRING
            || instance[0] == 0
            || !instance.contains(&0)
            || CM_Locate_DevNodeW(&mut node, instance.as_ptr(), CM_LOCATE_DEVNODE_NORMAL)
                != CR_SUCCESS
        {
            return None;
        }
        size = std::mem::size_of_val(&date) as u32;
        if CM_Get_DevNode_PropertyW(
            node,
            &DEVPKEY_Device_LastArrivalDate,
            &mut kind,
            ptr::from_mut(&mut date).cast(),
            &mut size,
            0,
        ) != CR_SUCCESS
            || kind != DEVPROP_TYPE_FILETIME
            || size != 8
        {
            return None;
        }
    }
    Some(date)
}

fn identity(device: &IMFActivate) -> Option<Device> {
    let link = attribute(
        device,
        &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK,
    )?;
    Some(Device {
        id: device_id(link.as_bytes()),
        generation: arrival(&link),
    })
}

pub(super) fn devices() -> Vec<(Device, String)> {
    let Some(platform) = Platform::load() else {
        return Vec::new();
    };
    platform
        .devices()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|device| {
            let id = identity(&device)?;
            let name = attribute(&device, &MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME)
                .unwrap_or_else(|| "Camera".into());
            Some((id, name))
        })
        .collect()
}

type Startup = unsafe extern "system" fn(u32, u32) -> HRESULT;
type Shutdown = unsafe extern "system" fn() -> HRESULT;
type Attributes = unsafe extern "system" fn(*mut *mut c_void, u32) -> HRESULT;
type Enumerate =
    unsafe extern "system" fn(*mut c_void, *mut *mut Option<IMFActivate>, *mut u32) -> HRESULT;
type CreateReader =
    unsafe extern "system" fn(*mut c_void, *mut c_void, *mut *mut c_void) -> HRESULT;

// Keep Media Foundation optional on Windows N. This object lives on the
// peripheral worker and outlives every activation, reader and callback.
struct Platform {
    _libraries: [Library; 3],
    shutdown: Shutdown,
    attributes: Attributes,
    enumerate: Enumerate,
    reader: CreateReader,
}

impl Platform {
    fn load() -> Option<Self> {
        unsafe {
            let plat = Library::load_with_flags("mfplat.dll", LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
            let mf = Library::load_with_flags("mf.dll", LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
            let read =
                Library::load_with_flags("mfreadwrite.dll", LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
            let start = *plat.get::<Startup>(b"MFStartup\0").ok()?;
            let shutdown = *plat.get::<Shutdown>(b"MFShutdown\0").ok()?;
            let attributes = *plat.get::<Attributes>(b"MFCreateAttributes\0").ok()?;
            let enumerate = *mf.get::<Enumerate>(b"MFEnumDeviceSources\0").ok()?;
            let reader = *read
                .get::<CreateReader>(b"MFCreateSourceReaderFromMediaSource\0")
                .ok()?;
            CoInitializeEx(None, COINIT_MULTITHREADED).ok().ok()?;
            if start(MF_VERSION, MFSTARTUP_FULL).is_err() {
                CoUninitialize();
                return None;
            }
            Some(Self {
                _libraries: [plat, mf, read],
                shutdown,
                attributes,
                enumerate,
                reader,
            })
        }
    }

    fn attributes(&self) -> Option<IMFAttributes> {
        unsafe {
            let mut raw = ptr::null_mut();
            (self.attributes)(&mut raw, 3).ok().ok()?;
            (!raw.is_null()).then(|| IMFAttributes::from_raw(raw))
        }
    }

    fn devices(&self) -> Option<Vec<IMFActivate>> {
        let attributes = self.attributes()?;
        unsafe {
            attributes
                .SetGUID(
                    &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
                    &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
                )
                .ok()?;
            let mut raw = ptr::null_mut();
            let mut count = 0;
            (self.enumerate)(attributes.as_raw(), &mut raw, &mut count)
                .ok()
                .ok()?;
            if raw.is_null() {
                return None;
            }
            // MFEnumDeviceSources transfers one reference per entry and a
            // separate CoTaskMem allocation for the array.
            let devices = std::slice::from_raw_parts_mut(raw, count as usize);
            let handles = devices.iter_mut().filter_map(Option::take).collect();
            CoTaskMemFree(Some(raw.cast()));
            Some(handles)
        }
    }

    fn create_reader(&self, device: &IMFActivate) -> Option<Reader> {
        let attributes = self.attributes()?;
        let (tx, rx) = mpsc::sync_channel(1);
        let callback: IMFSourceReaderCallback = Sink(tx).into();
        unsafe {
            attributes
                .SetUnknown(&MF_SOURCE_READER_ASYNC_CALLBACK, &callback)
                .ok()?;
            attributes
                .SetUINT32(&MF_READWRITE_DISABLE_CONVERTERS, 1)
                .ok()?;
            attributes
                .SetUINT32(&MF_SOURCE_READER_DISCONNECT_MEDIASOURCE_ON_SHUTDOWN, 1)
                .ok()?;
            let source: IMFMediaSource = device.ActivateObject().ok()?;
            let mut raw = ptr::null_mut();
            (self.reader)(source.as_raw(), attributes.as_raw(), &mut raw)
                .ok()
                .ok()?;
            if raw.is_null() {
                return None;
            }
            let stream = IMFSourceReader::from_raw(raw);
            stream
                .SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)
                .ok()?;
            stream.SetStreamSelection(VIDEO, true).ok()?;
            Some(Reader { stream, rx })
        }
    }
}

impl Drop for Platform {
    fn drop(&mut self) {
        unsafe {
            let _ = (self.shutdown)();
            CoUninitialize();
        }
    }
}

struct Reader {
    stream: IMFSourceReader,
    rx: Receiver<Read>,
}

impl Reader {
    fn read(&self) -> Option<Read> {
        // Submit only one read per server request. Do not let a disconnected
        // or stalled camera block the peripheral worker indefinitely.
        unsafe {
            self.stream
                .ReadSample(VIDEO, 0, None, None, None, None)
                .ok()?;
        }
        self.rx.recv_timeout(Duration::from_secs(2)).ok()
    }

    fn media_types(&self) -> impl Iterator<Item = (MediaType, IMFMediaType)> + '_ {
        (0..512)
            .map_while(|index| {
                // SAFETY: the stream owns each native type until its COM reference is released.
                unsafe { self.stream.GetNativeMediaType(VIDEO, index).ok() }
            })
            .filter_map(|media| Some((native_format(&media)?, media)))
    }

    fn configure(&self, requested: MediaType) -> bool {
        self.media_types().any(|(mode, media)| {
            mode == requested
                && unsafe {
                    self.stream.SetCurrentMediaType(VIDEO, None, &media).is_ok()
                        && self
                            .stream
                            .GetCurrentMediaType(VIDEO)
                            .as_ref()
                            .ok()
                            .and_then(native_format)
                            == Some(requested)
                }
        })
    }
}

pub(super) struct Source {
    reader: Option<Reader>,
    device: IMFActivate,
    platform: Platform,
    current: Option<MediaType>,
    selected: Device,
}

impl Source {
    pub(super) fn open(selected: &Device) -> Option<(Self, Vec<MediaType>)> {
        let platform = Platform::load()?;
        let device = selected.reopen(
            platform
                .devices()?
                .into_iter()
                .filter_map(|device| Some((identity(&device)?, device))),
        )?;
        let mut source = Self {
            reader: None,
            device,
            platform,
            current: None,
            selected: selected.clone(),
        };
        let reader = source.create_reader()?;
        let available = modes(reader.media_types().map(|(mode, _)| mode).collect());
        source.reader = Some(reader);
        Some((source, available))
    }

    fn create_reader(&self) -> Option<Reader> {
        if identity(&self.device).as_ref() != Some(&self.selected) {
            return None;
        }
        let reader = self
            .platform
            .create_reader(&self.device)
            .filter(|_| identity(&self.device).as_ref() == Some(&self.selected));
        if reader.is_none() {
            let _ = unsafe { self.device.ShutdownObject() };
        }
        reader
    }

    pub(super) fn start(&mut self, mode: MediaType) -> bool {
        if identity(&self.device).as_ref() != Some(&self.selected) {
            self.stop();
            return false;
        }
        if self.current == Some(mode) {
            return true;
        }
        if self.current.is_some() {
            self.stop();
        }
        if self.reader.is_none() {
            self.reader = self.create_reader();
        }
        if self
            .reader
            .as_ref()
            .is_some_and(|reader| reader.configure(mode))
        {
            self.current = Some(mode);
            true
        } else {
            self.stop();
            false
        }
    }

    pub(super) fn frame(&mut self) -> Option<Vec<u8>> {
        let reader = self.reader.as_ref()?;
        match reader.read() {
            Some(Read::Frame(bytes)) => return Some(bytes),
            Some(Read::Tick) => return Some(Vec::new()),
            Some(Read::Changed) => {
                let current = unsafe { reader.stream.GetCurrentMediaType(VIDEO) };
                if current.as_ref().ok().and_then(native_format) == self.current {
                    return Some(Vec::new());
                }
            }
            Some(Read::Ended) | None => {}
        }
        self.stop();
        None
    }

    pub(super) fn stop(&mut self) {
        self.current = None;
        if self.reader.take().is_some() {
            let _ = unsafe { self.device.ShutdownObject() };
        }
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        self.stop();
    }
}

enum Read {
    Frame(Vec<u8>),
    Tick,
    Changed,
    Ended,
}

#[windows_core::implement(IMFSourceReaderCallback)]
struct Sink(SyncSender<Read>);

impl IMFSourceReaderCallback_Impl for Sink_Impl {
    fn OnReadSample(
        &self,
        status: HRESULT,
        _: u32,
        flags: u32,
        _: i64,
        sample: windows_core::Ref<'_, IMFSample>,
    ) -> windows_core::Result<()> {
        let ended = MF_SOURCE_READERF_ERROR.0 | MF_SOURCE_READERF_ENDOFSTREAM.0;
        let changed = MF_SOURCE_READERF_NATIVEMEDIATYPECHANGED.0
            | MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0;
        let frame = if status.is_err() || flags & (ended as u32) != 0 {
            Read::Ended
        } else if flags & (changed as u32) != 0 {
            Read::Changed
        } else {
            sample
                .as_ref()
                .and_then(copy_sample)
                .map_or(Read::Tick, Read::Frame)
        };
        let _ = self.0.try_send(frame);
        Ok(())
    }

    fn OnFlush(&self, _: u32) -> windows_core::Result<()> {
        Ok(())
    }
    fn OnEvent(&self, _: u32, _: windows_core::Ref<'_, IMFMediaEvent>) -> windows_core::Result<()> {
        Ok(())
    }
}

fn copy_sample(sample: &IMFSample) -> Option<Vec<u8>> {
    unsafe {
        let buffer = sample.ConvertToContiguousBuffer().ok()?;
        let mut data = ptr::null_mut();
        let (mut capacity, mut size) = (0, 0);
        buffer
            .Lock(&mut data, Some(&mut capacity), Some(&mut size))
            .ok()?;
        let result =
            (!data.is_null() && size <= capacity && (1..=MAX_SAMPLE).contains(&(size as usize)))
                .then(|| std::slice::from_raw_parts(data, size as usize).to_vec());
        buffer.Unlock().ok()?;
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn callback_distinguishes_an_empty_tick_from_a_lost_stream() {
        let (tx, rx) = mpsc::sync_channel(1);
        let callback: IMFSourceReaderCallback = Sink(tx).into();
        let notify = |flag: MF_SOURCE_READER_FLAG| unsafe {
            callback
                .OnReadSample(HRESULT(0), 0, flag.0 as u32, 0, None)
                .unwrap();
            rx.try_recv().unwrap()
        };
        assert!(matches!(notify(MF_SOURCE_READERF_STREAMTICK), Read::Tick));
        assert!(matches!(notify(MF_SOURCE_READERF_ENDOFSTREAM), Read::Ended));
        assert!(matches!(notify(MF_SOURCE_READERF_ERROR), Read::Ended));
        assert!(matches!(
            notify(MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED),
            Read::Changed
        ));
    }

    #[test]
    fn camera_advertises_only_exact_native_frame_sizes_and_rates() {
        let size = (1280u64 << 32) | 720;
        let rate = (30000u64 << 32) | 1001;
        let fractional = supported(MFVideoFormat_MJPG, size, rate).unwrap();
        assert_eq!(fractional.size(), (1280, 720));
        assert_eq!(fractional.rate(), (30000, 1001));
        let packed = supported(
            MFVideoFormat_YUY2,
            (1920u64 << 32) | 1080,
            (30u64 << 32) | 1,
        )
        .unwrap();
        assert_eq!(packed.size(), (1920, 1080));
        assert_eq!(packed.format(), VideoFormat::Yuy2);
        assert_eq!(supported(MFVideoFormat_YUY2, size, 0), None);
        assert_eq!(supported(MFVideoFormat_YUY2, size, 30u64 << 32), None);
        assert_eq!(supported(MFVideoFormat_YUY2, 720, rate), None);
        assert_eq!(supported(MFVideoFormat_NV12, size, rate), None);
    }
}

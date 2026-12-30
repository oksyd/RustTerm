use super::{Damage, DxgiOutput, FrameLayout};
use libloading::os::windows::Library;
use rustrdp::{Avc420Output, Limits};
use std::{ffi::c_void, mem::ManuallyDrop, ptr};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::{
    Foundation::{E_FAIL, HMODULE},
    Graphics::{Direct3D::D3D_DRIVER_TYPE_HARDWARE, Direct3D11::*},
    Media::MediaFoundation::*,
    System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
        CoUninitialize,
    },
};
use windows_core::{Error, HRESULT, Interface, Result};

pub(super) struct Apartment;
impl Apartment {
    pub(super) fn open() -> Result<Self> {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok()? };
        Ok(Self)
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() }
    }
}

type Create = unsafe extern "system" fn(*mut *mut c_void) -> HRESULT;
type CreateBuffer = unsafe extern "system" fn(u32, *mut *mut c_void) -> HRESULT;
type CreateManager = unsafe extern "system" fn(*mut u32, *mut *mut c_void) -> HRESULT;
type Startup = unsafe extern "system" fn(u32, u32) -> HRESULT;
type Shutdown = unsafe extern "system" fn() -> HRESULT;

// Windows N can lack mfplat.dll altogether. Resolve only these entry points
// from System32 so the portable executable still starts without Media Feature Pack.
pub(super) struct Platform {
    _dll: Library,
    shutdown: Shutdown,
    media_type: Create,
    sample: Create,
    buffer: CreateBuffer,
    manager: CreateManager,
}
impl Platform {
    pub(super) fn start() -> Result<Self> {
        use windows_sys::Win32::System::LibraryLoader::LOAD_LIBRARY_SEARCH_SYSTEM32;
        unsafe {
            let dll = Library::load_with_flags("mfplat.dll", LOAD_LIBRARY_SEARCH_SYSTEM32)
                .map_err(|_| Error::from_hresult(E_FAIL))?;
            unsafe fn entry<T: Copy>(dll: &Library, name: &[u8]) -> Result<T> {
                unsafe { dll.get::<T>(name) }
                    .map(|symbol| *symbol)
                    .map_err(|_| Error::from_hresult(E_FAIL))
            }
            let start: Startup = entry(&dll, b"MFStartup\0")?;
            let shutdown = entry(&dll, b"MFShutdown\0")?;
            let media_type = entry(&dll, b"MFCreateMediaType\0")?;
            let sample = entry(&dll, b"MFCreateSample\0")?;
            let buffer = entry(&dll, b"MFCreateMemoryBuffer\0")?;
            let manager = entry(&dll, b"MFCreateDXGIDeviceManager\0")?;
            start(MF_VERSION, MFSTARTUP_LITE).ok()?;
            Ok(Self {
                _dll: dll,
                shutdown,
                media_type,
                sample,
                buffer,
                manager,
            })
        }
    }
}
impl Drop for Platform {
    fn drop(&mut self) {
        let _ = unsafe { (self.shutdown)() };
    }
}

// Each creation function returns one owned interface on success.
unsafe fn object<T: Interface>(create: impl FnOnce(*mut *mut c_void) -> HRESULT) -> Result<T> {
    let mut value = ptr::null_mut();
    create(&mut value).ok()?;
    if value.is_null() {
        return Err(Error::from_hresult(E_FAIL));
    }
    Ok(unsafe { T::from_raw(value) })
}

pub(super) struct Decoder {
    transform: IMFTransform,
    _manager: IMFDXGIDeviceManager,
    limits: Limits,
    output: Option<DxgiOutput>,
    pts: i64,
    staging: Vec<u8>,
}

impl Decoder {
    pub(super) fn open(api: &Platform, limits: Limits) -> Result<Self> {
        unsafe {
            let mut device = None;
            let mut context = None;
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?;
            let device = device.ok_or(E_FAIL)?;
            let context = context.ok_or(E_FAIL)?;
            let protection: ID3D11Multithread = context.cast()?;
            let _ = protection.SetMultithreadProtected(true);

            let mut token = 0;
            let manager: IMFDXGIDeviceManager = object(|out| (api.manager)(&mut token, out))?;
            manager.ResetDevice(&device, token)?;
            let transform: IMFTransform =
                CoCreateInstance(&CLSID_MSH264DecoderMFT, None, CLSCTX_INPROC_SERVER)?;
            let attrs = transform.GetAttributes()?;
            if attrs.GetUINT32(&MF_SA_D3D11_AWARE)? == 0 {
                return Err(E_FAIL.into());
            }
            // The inbox H.264 codec uses VT_UI4 for this property. DXVA
            // itself is enabled by the device manager, not a DirectShow flag.
            let codec: ICodecAPI = transform.cast()?;
            codec.SetValue(&CODECAPI_AVLowLatencyMode, &VARIANT::from(1u32))?;
            transform.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)?;
            let input: IMFMediaType = object(|out| (api.media_type)(out))?;
            input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            input.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
            transform.SetInputType(0, &input, 0)?;
            let mut decoder = Self {
                transform,
                _manager: manager,
                limits,
                output: None,
                pts: 0,
                staging: Vec::new(),
            };
            decoder.select_nv12()?;
            decoder
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            decoder
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(decoder)
        }
    }

    fn select_nv12(&mut self) -> Result<()> {
        unsafe {
            // The inbox H.264 MFT offers a placeholder before the first SPS and
            // signals STREAM_CHANGE when the bitstream establishes its dimensions.
            for index in 0..32 {
                let media = self.transform.GetOutputAvailableType(0, index)?;
                if media.GetGUID(&MF_MT_SUBTYPE)? != MFVideoFormat_NV12 {
                    continue;
                }
                self.transform.SetOutputType(0, &media, 0)?;
                // The provisional type can omit MF_MT_FRAME_SIZE. Read the
                // current type when the MFT actually delivers a picture.
                self.output = None;
                return Ok(());
            }
            Err(E_FAIL.into())
        }
    }

    pub(super) fn decode(
        &mut self,
        api: &Platform,
        bytes: &[u8],
        pixels: &mut Vec<u8>,
        regions: Option<&[Damage]>,
    ) -> Result<Avc420Output> {
        unsafe {
            let len = u32::try_from(bytes.len()).map_err(|_| E_FAIL)?;
            let buffer: IMFMediaBuffer = object(|out| (api.buffer)(len, out))?;
            let mut data = ptr::null_mut();
            buffer.Lock(&mut data, None, None)?;
            // MFCreateMemoryBuffer reserves exactly len bytes; the sample owns
            // them after Unlock, independent of the caller's Annex B buffer.
            ptr::copy_nonoverlapping(bytes.as_ptr(), data, bytes.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(len)?;
            let sample: IMFSample = object(|out| (api.sample)(out))?;
            sample.AddBuffer(&buffer)?;
            // Correlate each output picture to its own RDP region metadata.
            const SAMPLE_DURATION: i64 = 166_667; // Media Foundation units of 100 ns.
            self.pts += SAMPLE_DURATION;
            sample.SetSampleTime(self.pts)?;
            sample.SetSampleDuration(SAMPLE_DURATION)?;
            self.transform.ProcessInput(0, &sample, 0)?;
            for _ in 0..2 {
                let mut output = MFT_OUTPUT_DATA_BUFFER::default();
                let result =
                    self.transform
                        .ProcessOutput(0, std::slice::from_mut(&mut output), &mut 0);
                // ProcessOutput transfers both references even on a stream change.
                let picture = ManuallyDrop::take(&mut output.pSample);
                drop(ManuallyDrop::take(&mut output.pEvents));
                match result {
                    Err(error) if error.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                        self.select_nv12()?
                    }
                    Err(error) if error.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => {
                        return Ok(Avc420Output::NoPicture);
                    }
                    other => {
                        other?;
                        let picture = picture.ok_or(E_FAIL)?;
                        if picture.GetSampleTime()? != self.pts {
                            return Err(E_FAIL.into());
                        }
                        return self.readback(&picture, pixels, regions);
                    }
                }
            }
            Err(E_FAIL.into())
        }
    }

    fn current_output(&mut self) -> Result<&mut DxgiOutput> {
        if let Some(ref mut output) = self.output {
            return Ok(output);
        }
        let media = unsafe { self.transform.GetOutputCurrentType(0)? };
        let size = unsafe { media.GetUINT64(&MF_MT_FRAME_SIZE)? };
        let width = u16::try_from(size >> 32).map_err(|_| E_FAIL)?;
        let height = u16::try_from(size as u32).map_err(|_| E_FAIL)?;
        self.limits.frame_bytes(width, height).map_err(|_| E_FAIL)?;
        let aperture = display_aperture(&media)?.unwrap_or([0, 0, width, height]);
        let layout = FrameLayout::new((width, height), aperture).ok_or(E_FAIL)?;
        Ok(self.output.insert(DxgiOutput::new(layout)))
    }

    fn readback(
        &mut self,
        sample: &IMFSample,
        pixels: &mut Vec<u8>,
        regions: Option<&[Damage]>,
    ) -> Result<Avc420Output> {
        unsafe {
            let buffer = sample.GetBufferByIndex(0)?;
            // Keep DXGI access and the lifetime of its mapping on the MTA.
            let _: IMFDXGIBuffer = buffer.cast()?;
            let image: IMF2DBuffer = buffer.cast()?;
            let output = self.current_output()?;
            let layout = output.frame;
            if image.GetContiguousLength()? as usize != layout.bytes() {
                return Err(E_FAIL.into());
            }
            if let Some(mapping) = output.mapping()
                && let Ok(image) = image.cast::<IMF2DBuffer2>()
                && let Some(picture) = read_mapped(&image, mapping, pixels, regions)?
            {
                return Ok(picture);
            }
            // Older drivers can expose only IMF2DBuffer or hidden plane padding.
            self.staging.resize(layout.bytes(), 0);
            image.ContiguousCopyTo(&mut self.staging)?;
            layout
                .planar(|span| &self.staging[span], regions, pixels)
                .ok_or_else(|| E_FAIL.into())
        }
    }
}

fn read_mapped(
    image: &IMF2DBuffer2,
    output: &mut DxgiOutput,
    pixels: &mut Vec<u8>,
    regions: Option<&[Damage]>,
) -> Result<Option<Avc420Output>> {
    let (mut row, mut base) = (ptr::null_mut(), ptr::null_mut());
    let (mut pitch, mut bytes) = (0, 0);
    unsafe {
        if image
            .Lock2DSize(
                MF2DBuffer_LockFlags_Read,
                &mut row,
                &mut pitch,
                &mut base,
                &mut bytes,
            )
            .is_err()
        {
            return Ok(None);
        }
        // NV12 has the same pitch for Y and UV. Validate the complete mapping
        // before borrowing individual rows, never the uninitialized padding.
        let result = output
            .validate_mapping(pitch, bytes, row == base)
            .and_then(|mapped| mapped.read_mapping(row, bytes as usize, regions, pixels));
        image.Unlock2D()?;
        Ok(result)
    }
}

fn display_aperture(media: &IMFMediaType) -> Result<Option<[u16; 4]>> {
    let mut bytes = [0u8; size_of::<MFVideoArea>()];
    let mut size = 0;
    match unsafe { media.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, &mut bytes, Some(&mut size)) } {
        Err(e) if e.code() == MF_E_ATTRIBUTENOTFOUND => return Ok(None),
        other => other?,
    }
    if size as usize != bytes.len() {
        return Err(E_FAIL.into());
    }
    // MFVideoArea contains only integer fields. MF attributes supply bytes
    // with no alignment guarantee, in native Windows byte order.
    let area = unsafe { bytes.as_ptr().cast::<MFVideoArea>().read_unaligned() };
    if area.OffsetX.fract != 0 || area.OffsetY.fract != 0 {
        return Err(E_FAIL.into());
    }
    let convert = |v| u16::try_from(v).map_err(|_| Error::from_hresult(E_FAIL));
    Ok(Some([
        convert(i32::from(area.OffsetX.value))?,
        convert(i32::from(area.OffsetY.value))?,
        convert(area.Area.cx)?,
        convert(area.Area.cy)?,
    ]))
}

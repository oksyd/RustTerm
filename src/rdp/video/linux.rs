//! Optional GStreamer 1.x VA-API and NVDEC. One live pipeline per surface.
//! Only the Annex B entropy decoder changes. rustrdp owns reference recovery,
//! AVC444 reconstruction, colour conversion and the software fallback.
use super::{Damage, FrameLayout};
use libloading::Library;
use rustrdp::{Avc420Decoder, Avc420Output, Limits};
use std::{
    ffi::{CStr, c_char, c_void},
    ptr,
    sync::{Arc, LazyLock},
};

type Handle = *mut c_void;

// GstMapInfo, including the ABI-reserved fields in gstmemory.h.
#[repr(C)]
#[derive(Default)]
struct MapInfo {
    memory: Handle,
    flags: u32,
    data: *mut u8,
    size: usize,
    max_size: usize,
    user_data: [Handle; 4],
    reserved: [Handle; 4],
}

// Public prefix of GstBuffer through GST_BUFFER_PTS from gstbuffer.h.
// GStreamer exposes timestamps only through C macros. We never dereference
// the embedded GstMiniObject or read its concurrently updated refcounts.
#[repr(C)]
struct Buffer {
    type_id: usize,
    ref_count: i32,
    lock_state: i32,
    flags: u32,
    callbacks: [Handle; 3],
    private_number: u32,
    private_data: Handle,
    pool: Handle,
    pts: u64,
    dts: u64,
}

macro_rules! bindings {
    ($($name:ident: $signature:ty),+ $(,)?) => {
        struct Api { $($name: $signature,)+ _library: Library }
        impl Api {
            fn load() -> Option<Self> {
                // dlsym also resolves the GStreamer core symbols from gstapp's
                // dependencies. Keep the handle alive for the process lifetime.
                unsafe {
                    let library = Library::new("libgstapp-1.0.so.0").ok()?;
                    $(let $name = *library.get::<$signature>(concat!(stringify!($name), "\0").as_bytes()).ok()?;)+
                    let api = Self { $($name,)+ _library: library };
                    ((api.gst_init_check)(ptr::null_mut(), ptr::null_mut(), ptr::null_mut()) != 0).then_some(api)
                }
            }
        }
    }
}

bindings! {
    gst_init_check: unsafe extern "C" fn(*mut i32, *mut *mut *mut c_char, *mut Handle) -> i32,
    gst_parse_launch_full: unsafe extern "C" fn(*const c_char, Handle, u32, *mut Handle) -> Handle,
    gst_bin_get_by_name: unsafe extern "C" fn(Handle, *const c_char) -> Handle,
    gst_element_set_state: unsafe extern "C" fn(Handle, i32) -> i32,
    gst_element_get_bus: unsafe extern "C" fn(Handle) -> Handle,
    gst_bus_set_flushing: unsafe extern "C" fn(Handle, i32),
    gst_object_unref: unsafe extern "C" fn(Handle),
    gst_buffer_new_allocate: unsafe extern "C" fn(Handle, usize, Handle) -> *mut Buffer,
    gst_buffer_fill: unsafe extern "C" fn(*mut Buffer, usize, *const u8, usize) -> usize,
    gst_buffer_get_size: unsafe extern "C" fn(*mut Buffer) -> usize,
    gst_buffer_map: unsafe extern "C" fn(*mut Buffer, *mut MapInfo, u32) -> i32,
    gst_buffer_unmap: unsafe extern "C" fn(*mut Buffer, *mut MapInfo),
    gst_buffer_unref: unsafe extern "C" fn(*mut Buffer),
    gst_app_src_push_buffer: unsafe extern "C" fn(Handle, *mut Buffer) -> i32,
    gst_app_sink_try_pull_sample: unsafe extern "C" fn(Handle, u64) -> Handle,
    gst_sample_get_buffer: unsafe extern "C" fn(Handle) -> *mut Buffer,
    gst_sample_get_caps: unsafe extern "C" fn(Handle) -> Handle,
    gst_sample_unref: unsafe extern "C" fn(Handle),
    gst_caps_get_structure: unsafe extern "C" fn(Handle, u32) -> Handle,
    gst_structure_get_int: unsafe extern "C" fn(Handle, *const c_char, *mut i32) -> i32,
}

static GST: LazyLock<Option<Api>> = LazyLock::new(Api::load);

struct Decoder {
    api: &'static Api,
    pipeline: Handle,
    source: Handle,
    sink: Handle,
    limits: Limits,
    pts: u64,
}

// GStreamer objects are thread-safe and independently refcounted. Rust only
// permits submission or shutdown with exclusive access to this decoder.
unsafe impl Send for Decoder {}
unsafe impl Sync for Decoder {}

impl Drop for Decoder {
    fn drop(&mut self) {
        // Stop streaming threads before releasing any of our three references.
        unsafe {
            (self.api.gst_element_set_state)(self.pipeline, 1); // GST_STATE_NULL
            for object in [self.sink, self.source, self.pipeline] {
                if !object.is_null() {
                    (self.api.gst_object_unref)(object);
                }
            }
        }
    }
}

pub(in crate::rdp) fn create(limits: Limits) -> Option<Box<dyn Avc420Decoder>> {
    // A live source disables NVDEC's extra display queue. GstH264Decoder's
    // default still holds some High-profile P pictures for reordering, so
    // request immediate DPB output and verify each returned timestamp.
    let api = GST.as_ref()?;
    [
        "vah264dec compliance=flexible",
        "nvh264dec compliance=flexible",
        "vaapih264dec low-latency=true",
    ]
        .into_iter()
        .find_map(|element| {
            let pipeline = std::ffi::CString::new(format!(
                "appsrc name=source is-live=true format=time caps=video/x-h264,stream-format=byte-stream,alignment=au,parsed=true \
                ! {element} ! appsink name=sink sync=false async=false max-buffers=1 enable-last-sample=false caps=video/x-raw,format=NV12"
            )).ok()?;
            Decoder::open(api, limits, &pipeline)
        })
        .map(|decoder| Box::new(decoder) as Box<dyn Avc420Decoder>)
}

impl Decoder {
    fn open(api: &'static Api, limits: Limits, description: &CStr) -> Option<Self> {
        // Only fixed, application-supplied launch strings are used. Do not
        // accept a partial graph when a required element is unavailable.
        const GST_PARSE_FLAG_FATAL_ERRORS: u32 = 1;
        const GST_STATE_PLAYING: i32 = 4;
        unsafe {
            let pipeline = (api.gst_parse_launch_full)(
                description.as_ptr(),
                ptr::null_mut(),
                GST_PARSE_FLAG_FATAL_ERRORS,
                ptr::null_mut(),
            );
            if pipeline.is_null() {
                return None;
            }
            let decoder = Self {
                api,
                pipeline,
                limits,
                source: (api.gst_bin_get_by_name)(pipeline, c"source".as_ptr()),
                sink: (api.gst_bin_get_by_name)(pipeline, c"sink".as_ptr()),
                pts: 0,
            };
            if decoder.source.is_null()
                || decoder.sink.is_null()
                || (api.gst_element_set_state)(pipeline, GST_STATE_PLAYING) == 0
            {
                return None;
            }
            // No GLib main loop. Avoid retaining unconsumed bus messages.
            let bus = (api.gst_element_get_bus)(pipeline);
            if !bus.is_null() {
                (api.gst_bus_set_flushing)(bus, 1);
                (api.gst_object_unref)(bus);
            }
            Some(decoder)
        }
    }

    fn submit(&mut self, sample: &[u8]) -> bool {
        let api = self.api;
        // The source takes ownership even on failure. Its streaming thread
        // can outlive the caller's slice, so the input must be self-contained.
        unsafe {
            let buffer =
                (api.gst_buffer_new_allocate)(ptr::null_mut(), sample.len(), ptr::null_mut());
            if buffer.is_null() {
                return false;
            }
            if (api.gst_buffer_fill)(buffer, 0, sample.as_ptr(), sample.len()) != sample.len() {
                (api.gst_buffer_unref)(buffer);
                return false;
            }
            self.pts += 16_666_667;
            (*buffer).pts = self.pts;
            (*buffer).dts = self.pts;
            (api.gst_app_src_push_buffer)(self.source, buffer) == 0
        }
    }

    fn readback(
        &self,
        sample: Handle,
        pixels: &mut Vec<u8>,
        regions: Option<&[Damage]>,
    ) -> Option<Avc420Output> {
        let api = self.api;
        // The sample owns these borrowed pointers until gst_sample_unref.
        // A delayed picture cannot be paired with a different RDP region list.
        unsafe {
            let buffer = (api.gst_sample_get_buffer)(sample);
            let caps = (api.gst_sample_get_caps)(sample);
            if buffer.is_null() || caps.is_null() || (*buffer).pts != self.pts {
                return None;
            }
            let fields = (api.gst_caps_get_structure)(caps, 0);
            let dimension = |key: &CStr| {
                let mut value = 0;
                if fields.is_null()
                    || (api.gst_structure_get_int)(fields, key.as_ptr(), &mut value) == 0
                {
                    return None;
                }
                u16::try_from(value).ok()
            };
            let width = dimension(c"width")?;
            let height = dimension(c"height")?;
            let layout = nv12_layout(
                width,
                height,
                (api.gst_buffer_get_size)(buffer),
                self.limits,
            )?;
            const GST_MAP_READ: u32 = 1;
            let mut map = MapInfo::default();
            if (api.gst_buffer_map)(buffer, &mut map, GST_MAP_READ) == 0 {
                return None;
            }
            // The sample owns this read-only mapping through conversion.
            let result = layout.read_mapping(map.data, map.size, regions, pixels);
            (api.gst_buffer_unmap)(buffer, &mut map);
            result
        }
    }

    fn decode_sample(
        &mut self,
        sample: &[u8],
        pixels: &mut Vec<u8>,
        regions: Option<&[Damage]>,
    ) -> Avc420Output {
        // A timeout triggers rustrdp's reference-chain replay through OpenH264.
        let timeout_ns = if self.pts == 0 {
            250_000_000
        } else {
            50_000_000
        };
        if !self.submit(sample) {
            return Avc420Output::Unavailable;
        }
        unsafe {
            let output = (self.api.gst_app_sink_try_pull_sample)(self.sink, timeout_ns);
            if output.is_null() {
                return Avc420Output::NoPicture;
            }
            let result = self.readback(output, pixels, regions);
            (self.api.gst_sample_unref)(output);
            result.unwrap_or(Avc420Output::Unavailable)
        }
    }
}

// appsink requests plain video/x-raw with no custom video alignment.
// GStreamer's NV12 default layout uses RU4(width) for both plane strides.
fn nv12_layout(width: u16, height: u16, bytes: usize, limits: Limits) -> Option<FrameLayout> {
    if width > limits.max_width
        || height > limits.max_height
        || usize::from(width) * usize::from(height) > limits.max_bitmap_bytes / 4
    {
        return None;
    }
    let stride = width.checked_next_multiple_of(4)?;
    let layout = FrameLayout::new((stride, height), [0, 0, width, height])?;
    (layout.bytes() == bytes).then_some(layout)
}

impl Avc420Decoder for Decoder {
    fn decode(&mut self, sample: Arc<[u8]>, pixels: &mut Vec<u8>) -> Avc420Output {
        self.decode_sample(&sample, pixels, None)
    }

    fn decode_regions(
        &mut self,
        sample: Arc<[u8]>,
        pixels: &mut Vec<u8>,
        regions: Vec<Damage>,
    ) -> Avc420Output {
        self.decode_sample(&sample, pixels, Some(&regions))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_unexpected_layouts_and_oversized_surfaces_before_readback() {
        let limits = Limits {
            max_width: 8,
            max_height: 4,
            max_bitmap_bytes: 48,
            ..Limits::default()
        };
        assert!(nv12_layout(6, 2, 24, limits).is_some());
        for (width, height, bytes) in [
            (0, 2, 0),
            (6, 2, 18),
            (6, 2, 48),
            (5, 2, 24),
            (6, 3, 36),
            (10, 2, 36),
            (2, 6, 36),
            (8, 2, 24),
        ] {
            assert!(nv12_layout(width, height, bytes, limits).is_none());
        }
    }

    // Exercises the real appsrc, streaming thread, caps, timestamps and
    // appsink path with raw NV12 in place of the optional decoder plugin.
    const RAW: &CStr = c"appsrc name=source is-live=true format=time caps=video/x-raw,format=NV12,width=6,height=2 ! appsink name=sink sync=false async=false enable-last-sample=false max-buffers=1";

    #[test]
    #[ignore = "requires GStreamer 1.x and the app plugin"]
    fn gstreamer_rejects_missing_plugins_and_delayed_pictures() {
        let api = GST.as_ref().unwrap();
        let limits = Limits::default();
        assert!(
            Decoder::open(
                api,
                limits,
                c"appsrc name=source ! missing-decoder-rustterm ! appsink name=sink"
            )
            .is_none()
        );
        let mut decoder = Decoder::open(api, limits, RAW).unwrap();
        let sample = [0; 24];
        assert!(decoder.submit(&sample));
        assert!(matches!(
            decoder.decode(sample.as_slice().into(), &mut Vec::new()),
            Avc420Output::Unavailable
        ));
    }

    #[test]
    #[ignore = "requires GStreamer 1.x and the app plugin"]
    fn gstreamer_reads_only_masked_samples_including_shared_chroma() {
        let mut decoder = Decoder::open(GST.as_ref().unwrap(), Limits::default(), RAW).unwrap();
        let mut pixels = vec![99; 18];
        let regions = vec![rustrdp::graphics::Damage {
            x: 1,
            y: 1,
            width: 2,
            height: 1,
        }];
        assert!(matches!(
            decoder.decode_regions((0..24).collect::<Vec<u8>>().into(), &mut pixels, regions),
            Avc420Output::Picture(6, 2)
        ));
        assert_eq!(
            pixels,
            [
                99, 99, 99, 99, 99, 99, 99, 9, 10, 99, 99, 99, 16, 18, 99, 17, 19, 99
            ]
        );
    }

    #[test]
    #[ignore = "requires GStreamer 1.x and the app plugin"]
    fn gstreamer_maps_consecutive_padded_nv12_samples_and_rejects_truncation() {
        let mut decoder = Decoder::open(GST.as_ref().unwrap(), Limits::default(), RAW).unwrap();
        let mut pixels = Vec::new();
        for start in [0, 30] {
            let bytes = (start..start + 24).collect::<Vec<u8>>();
            assert!(matches!(
                decoder.decode(bytes.into(), &mut pixels),
                Avc420Output::Picture(6, 2)
            ));
            let expected = [
                0, 1, 2, 3, 4, 5, 8, 9, 10, 11, 12, 13, 16, 18, 20, 17, 19, 21,
            ];
            assert_eq!(pixels, expected.map(|value| value + start));
        }
        assert!(matches!(
            decoder.decode(vec![0; 23].into(), &mut pixels),
            Avc420Output::Unavailable
        ));
    }
}

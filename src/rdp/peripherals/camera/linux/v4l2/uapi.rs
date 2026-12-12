//! The single-planar subset of linux/videodev2.h used here. Kernel types
//! contain only scalars, except for the pointer-aligned unions represented by
//! zero-length alignment fields. libc computes each target's ioctl number.
use super::{MediaType, VideoFormat, fourcc};
use std::{fs::File, io, os::fd::AsRawFd};

const VIDEO_CAPTURE: u32 = 1;
const MMAP: u32 = 1;
const PROGRESSIVE: u32 = 1;
const VIDEO: u32 = b'V' as u32;

macro_rules! request {
    ($name:ident, $number:literal, $ty:ty) => {
        pub(super) fn $name(file: &File, arg: &mut $ty) -> io::Result<()> {
            // SAFETY: encode the exact C argument type passed by exclusive
            // reference. These ioctls do not retain any userspace pointer.
            let rc =
                unsafe { libc::ioctl(file.as_raw_fd(), libc::_IOWR::<$ty>(VIDEO, $number), arg) };
            if rc < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            }
        }
    };
}
request!(set_format, 5, Format);
request!(request_buffers, 8, RequestBuffers);
request!(query_buffer, 9, Buffer);
request!(queue_buffer, 15, Buffer);
request!(dequeue_buffer, 17, Buffer);
request!(set_parameters, 22, Parameters);
request!(enum_sizes, 74, FrameSize);
request!(enum_intervals, 75, FrameInterval);

pub(super) fn stream(file: &File, on: bool) -> io::Result<()> {
    let op = libc::_IOW::<libc::c_int>(VIDEO, if on { 18 } else { 19 });
    let kind = VIDEO_CAPTURE as libc::c_int;
    // SAFETY: STREAMON and STREAMOFF each read one int during the call.
    if unsafe { libc::ioctl(file.as_raw_fd(), op, &kind) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[repr(C)]
#[derive(Default)]
pub(super) struct FrameSize {
    pub index: u32,
    pub format: u32,
    pub kind: u32,
    pub values: [u32; 6],
    pub reserved: [u32; 2],
}

#[repr(C)]
#[derive(Default)]
pub(super) struct FrameInterval {
    pub index: u32,
    pub format: u32,
    pub width: u32,
    pub height: u32,
    pub kind: u32,
    pub values: [u32; 6],
    pub reserved: [u32; 2],
}

#[repr(C)]
pub(super) struct Format {
    kind: u32,
    _align: [usize; 0],
    pub width: u32,
    height: u32,
    code: u32,
    field: u32,
    pub stride: u32,
    reserved: [u32; 45],
}

impl Format {
    pub(super) fn new(mode: MediaType) -> Self {
        let (width, height) = mode.size();
        Self {
            kind: VIDEO_CAPTURE,
            _align: [],
            width,
            height,
            code: fourcc(mode.format()),
            field: PROGRESSIVE,
            stride: 0,
            reserved: [0; 45],
        }
    }
    pub(super) fn accepts(&self, mode: MediaType) -> bool {
        self.kind == VIDEO_CAPTURE
            && (self.width, self.height) == mode.size()
            && self.code == fourcc(mode.format())
            && self.field == PROGRESSIVE
            && (mode.format() != VideoFormat::Yuy2
                || self.stride == 0
                || self.width.checked_mul(2) == Some(self.stride))
    }
}

#[repr(C)]
pub(super) struct Parameters {
    kind: u32,
    capability: u32,
    capture_mode: u32,
    pub interval: [u32; 2],
    reserved: [u32; 46],
}

impl Parameters {
    pub(super) fn new(mode: MediaType) -> Self {
        let (n, d) = mode.rate();
        Self {
            kind: VIDEO_CAPTURE,
            capability: 0,
            capture_mode: 0,
            interval: [d, n],
            reserved: [0; 46],
        }
    }
    pub(super) fn accepts(&self, mode: MediaType) -> bool {
        let [n, d] = self.interval;
        let (fps, unit) = mode.rate();
        self.kind == VIDEO_CAPTURE
            && n != 0
            && d != 0
            && u64::from(n) * u64::from(fps) == u64::from(d) * u64::from(unit)
    }
}

#[repr(C)]
pub(super) struct RequestBuffers {
    pub count: u32,
    kind: u32,
    memory: u32,
    capabilities: u32,
    flags_reserved: u32,
}

impl RequestBuffers {
    pub(super) fn new() -> Self {
        Self {
            count: 2,
            kind: VIDEO_CAPTURE,
            memory: MMAP,
            capabilities: 0,
            flags_reserved: 0,
        }
    }
}

#[repr(C)]
pub(super) struct Buffer {
    pub index: u32,
    kind: u32,
    pub bytes_used: u32,
    pub flags: u32,
    field: u32,
    timestamp: libc::timeval,
    timecode: [u32; 4],
    sequence: u32,
    memory: u32,
    _align: [usize; 0],
    pub offset: u32,
    _end_union: [usize; 0],
    pub length: u32,
    reserved2: u32,
    request_fd: i32,
}

impl Buffer {
    pub(super) fn new(index: u32) -> Self {
        // SAFETY: all fields, including the two timeval scalars, permit zero.
        let mut buffer: Self = unsafe { std::mem::zeroed() };
        buffer.kind = VIDEO_CAPTURE;
        buffer.memory = MMAP;
        buffer.index = index;
        buffer
    }
}

const _: () = {
    use std::mem::{offset_of, size_of};
    assert!(size_of::<FrameSize>() == 44);
    assert!(size_of::<FrameInterval>() == 52);
    assert!(size_of::<RequestBuffers>() == 20);
    assert!(size_of::<Parameters>() == 204);
    assert!(offset_of!(Parameters, interval) == 12);
    assert!(size_of::<Format>() == 200 + size_of::<usize>());
    assert!(offset_of!(Format, width) == size_of::<usize>());
    assert!(offset_of!(Buffer, length) - offset_of!(Buffer, offset) == size_of::<usize>());
    if size_of::<usize>() == 8 {
        assert!(size_of::<Buffer>() == 88 && offset_of!(Buffer, offset) == 64);
    } else if size_of::<libc::timeval>() == 8 {
        assert!(size_of::<Buffer>() == 68 && offset_of!(Buffer, offset) == 52);
    }
};

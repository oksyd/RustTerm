//! Single-planar V4L2 capture. The descriptor is nonblocking throughout,
//! including after poll indicates readiness and when a driver drops a frame.
mod uapi;

use super::{MAX_SAMPLE, MediaType, Pair, VideoFormat, fourcc};
use memmap2::{MmapOptions, MmapRaw};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use std::{
    fs::{File, OpenOptions},
    io,
    os::unix::fs::OpenOptionsExt,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};
use uapi::{Buffer, Format, FrameInterval, FrameSize, Parameters, RequestBuffers};

pub(super) enum Values {
    Discretes(Vec<Pair>),
    Stepwise { min: Pair, max: Pair, step: Pair },
}

pub(super) struct Node(File);

impl Node {
    pub(super) fn open(number: u32) -> Option<Self> {
        OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
            .open(format!("/dev/video{number}"))
            .ok()
            .map(Self)
    }

    pub(super) fn resolutions(&self, format: VideoFormat) -> Values {
        let mut sizes = Vec::new();
        for index in 0..256 {
            let mut item = FrameSize {
                index,
                format: fourcc(format),
                ..Default::default()
            };
            if uapi::enum_sizes(&self.0, &mut item).is_err() {
                break;
            }
            let [x, y, a, b, c, d] = item.values;
            match item.kind {
                1 => sizes.push((x, y)),
                2 | 3 => {
                    return Values::Stepwise {
                        min: (x, b),
                        max: (y, c),
                        step: if item.kind == 2 { (1, 1) } else { (a, d) },
                    };
                }
                _ => break,
            }
        }
        Values::Discretes(sizes)
    }

    pub(super) fn intervals(&self, format: VideoFormat, (width, height): Pair) -> Values {
        let mut times = Vec::new();
        for index in 0..64 {
            let mut item = FrameInterval {
                index,
                format: fourcc(format),
                width,
                height,
                ..Default::default()
            };
            if uapi::enum_intervals(&self.0, &mut item).is_err() {
                break;
            }
            let [n, d, max_n, max_d, x, y] = item.values;
            match item.kind {
                1 => times.push((n, d)),
                2 | 3 => {
                    return Values::Stepwise {
                        min: (n, d),
                        max: (max_n, max_d),
                        step: if item.kind == 2 { (0, 0) } else { (x, y) },
                    };
                }
                _ => break,
            }
        }
        Values::Discretes(times)
    }

    pub(super) fn start(self, mode: MediaType) -> io::Result<Stream> {
        let file = self.0;
        let mut format = Format::new(mode);
        uapi::set_format(&file, &mut format)?;
        let mut params = Parameters::new(mode);
        uapi::set_parameters(&file, &mut params)?;
        if !format.accepts(mode) || !params.accepts(mode) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut request = RequestBuffers::new();
        uapi::request_buffers(&file, &mut request)?;
        if !(1..=8).contains(&request.count) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut maps = Vec::new();
        for index in 0..request.count {
            let mut buffer = Buffer::new(index);
            uapi::query_buffer(&file, &mut buffer)?;
            // The maximum mapped length can exceed the actual MJPEG payload.
            if buffer.index != index || !(1..=16 * 1024 * 1024).contains(&buffer.length) {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let memory = MmapOptions::new()
                .len(buffer.length as usize)
                .offset(u64::from(buffer.offset))
                .map_raw(&file)?;
            maps.push(memory);
            uapi::queue_buffer(&file, &mut Buffer::new(index))?;
        }
        uapi::stream(&file, true)?;
        Ok(Stream { maps, file })
    }
}

pub(super) struct Stream {
    // After STREAMOFF, unmap the buffers before closing their owner.
    maps: Vec<MmapRaw>,
    file: File,
}

impl Drop for Stream {
    fn drop(&mut self) {
        let _ = uapi::stream(&self.file, false);
    }
}

fn wait_ready(file: &File, stopped: &AtomicBool, deadline: Instant) -> io::Result<()> {
    let mut fds = [PollFd::new(file, PollFlags::IN)];
    loop {
        if stopped.load(Ordering::Acquire) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            return Err(io::ErrorKind::TimedOut.into());
        };
        let timeout = Timespec::try_from(remaining.min(Duration::from_millis(25)))
            .map_err(|_| io::ErrorKind::InvalidInput)?;
        match poll(&mut fds, Some(&timeout)) {
            Ok(0) | Err(rustix::io::Errno::INTR) => continue,
            Err(error) => return Err(error.into()),
            Ok(_) => {}
        }
        let flags = fds[0].revents();
        if flags.intersects(PollFlags::ERR | PollFlags::HUP | PollFlags::NVAL) {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        if flags.contains(PollFlags::IN) && !stopped.load(Ordering::Acquire) {
            return Ok(());
        }
    }
}

impl Buffer {
    fn copy_sample(&self, maps: &[MmapRaw]) -> io::Result<Vec<u8>> {
        let memory = maps
            .get(self.index as usize)
            .ok_or(io::ErrorKind::InvalidData)?;
        let length = self.bytes_used as usize;
        if length > memory.len() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        // V4L2_BUF_FLAG_ERROR is a recoverable per-frame error.
        if length == 0 || length > MAX_SAMPLE || self.flags & 0x40 != 0 {
            return Ok(Vec::new());
        }
        // SAFETY: a successful DQBUF grants us exclusive access until QBUF.
        // The bounds-checked slice is copied while the mapping is live and
        // no reference into driver-owned memory escapes this function.
        Ok(unsafe { std::slice::from_raw_parts(memory.as_ptr(), length) }.to_vec())
    }
}

impl Stream {
    pub(super) fn frame(&mut self, stopped: &AtomicBool) -> io::Result<Vec<u8>> {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            wait_ready(&self.file, stopped, deadline)?;
            let mut buf = Buffer::new(0);
            match uapi::dequeue_buffer(&self.file, &mut buf) {
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) =>
                {
                    continue;
                }
                Err(e) => return Err(e),
                Ok(()) => {}
            }
            let bytes = buf.copy_sample(&self.maps)?;
            uapi::queue_buffer(&self.file, &mut Buffer::new(buf.index))?;
            return Ok(bytes);
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::Write,
        os::{fd::OwnedFd, unix::net::UnixStream},
    };

    #[test]
    fn waiting_for_a_stalled_camera_times_out_and_revocation_interrupts_the_wait() {
        let (reader, mut writer) = UnixStream::pair().unwrap();
        let reader = File::from(OwnedFd::from(reader));
        let stopped = AtomicBool::new(false);
        let deadline = Instant::now() + Duration::from_millis(25);
        assert_eq!(
            wait_ready(&reader, &stopped, deadline).unwrap_err().kind(),
            io::ErrorKind::TimedOut
        );
        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(30));
                stopped.store(true, Ordering::Release);
            });
            let end = Instant::now() + Duration::from_secs(2);
            assert_eq!(
                wait_ready(&reader, &stopped, end).unwrap_err().kind(),
                io::ErrorKind::Interrupted
            );
        });
        writer.write_all(&[1]).unwrap();
        let end = Instant::now() + Duration::from_secs(1);
        assert!(wait_ready(&reader, &stopped, end).is_err());
        stopped.store(false, Ordering::Release);
        wait_ready(&reader, &stopped, end).unwrap();
        drop(writer);
        assert!(wait_ready(&reader, &stopped, end).is_err());
    }

    #[test]
    fn kernel_buffers_check_bytes_used_and_error_flags_before_access() {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(&[1, 2, 3, 4]).unwrap();
        let maps = [MmapOptions::new().len(4).map_raw(&file).unwrap()];
        let mut buf = Buffer::new(0);
        buf.bytes_used = 3;
        assert_eq!(buf.copy_sample(&maps).unwrap(), [1, 2, 3]);
        buf.flags = 0x40;
        assert!(buf.copy_sample(&maps).unwrap().is_empty());
        buf.flags = 0;
        buf.bytes_used = 5;
        assert!(buf.copy_sample(&maps).is_err());
        buf.bytes_used = 3;
        buf.index = 1;
        assert!(buf.copy_sample(&maps).is_err());
    }

    #[test]
    fn driver_format_and_rate_changes_are_rejected() {
        let mode = MediaType::new(VideoFormat::Yuy2, (1280, 720), (30000, 1001)).unwrap();
        let mut format = Format::new(mode);
        let mut params = Parameters::new(mode);
        assert!(format.accepts(mode));
        assert!(params.accepts(mode));
        format.stride = 3000;
        assert!(!format.accepts(mode));
        format.stride = 2560;
        format.width = 640;
        assert!(!format.accepts(mode));
        params.interval = [1, 30];
        assert!(!params.accepts(mode));
        params.interval = [2002, 60000];
        assert!(params.accepts(mode));
    }
}

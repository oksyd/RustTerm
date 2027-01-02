//! MS-RDPECAM v1. A single colour stream is enabled only after enumeration,
//! activation and acceptance of the exact advertised native format.
use crate::{Error, Result};

/// Device enumeration dynamic channel.
pub const ENUMERATOR: &str = "RDCamera_Device_Enumerator";
/// Client-selected DVC name for the local capture device.
pub const DEVICE: &str = "RDCamera_RustTerm_0";

/// Native pixel or compressed video format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoFormat {
    /// Motion JPEG, decoded on the remote host.
    Mjpeg,
    /// Packed YUY2.
    Yuy2,
}

/// One native, square-pixel mode in the MS-RDPECAM media type list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MediaType {
    format: VideoFormat,
    size: (u32, u32),
    rate: (u32, u32),
}

impl MediaType {
    /// Size is (width, height). Rate is frames per second as a numerator and
    /// denominator. Keep the exact pair so fractional rates survive a round trip.
    pub fn new(format: VideoFormat, size: (u32, u32), rate: (u32, u32)) -> Option<Self> {
        if size.0 == 0
            || size.1 == 0
            || rate.0 == 0
            || rate.1 == 0
            || (format == VideoFormat::Yuy2 && !size.0.is_multiple_of(2))
        {
            return None;
        }
        Some(Self { format, size, rate })
    }

    /// The selected codec.
    pub fn format(self) -> VideoFormat {
        self.format
    }
    /// Width and height in pixels.
    pub fn size(self) -> (u32, u32) {
        self.size
    }
    /// Frame rate as a rational number.
    pub fn rate(self) -> (u32, u32) {
        self.rate
    }

    fn descriptor(self) -> [u8; 26] {
        let mut bytes = [0; 26];
        bytes[0] = match self.format {
            VideoFormat::Mjpeg => 2,
            VideoFormat::Yuy2 => 3,
        };
        for (dest, field) in bytes[1..25].as_chunks_mut::<4>().0.iter_mut().zip([
            self.size.0,
            self.size.1,
            self.rate.0,
            self.rate.1,
            1,
            1,
        ]) {
            *dest = field.to_le_bytes();
        }
        bytes[25] = u8::from(self.format == VideoFormat::Mjpeg);
        bytes
    }
}

/// Commands that need local operating system access or an immediate response.
#[derive(Debug, PartialEq, Eq)]
pub enum Request {
    /// Send the enclosed PDU.
    Reply(Vec<u8>),
    /// Open and query the selected device.
    Activate,
    /// Close the capture device.
    Deactivate,
    /// Start the selected stream.
    Start(MediaType),
    /// Stop capture.
    Stop,
    /// Supply exactly one video sample.
    Frame(MediaType),
}

#[derive(Debug, PartialEq, Eq)]
enum Stream {
    Ready,
    Starting(MediaType),
    Streaming,
}

impl Stream {
    fn request(&mut self, data: &[u8], modes: &[MediaType], current: MediaType) -> Request {
        match data {
            [1, 9] => Request::Reply(vec![1, 10, 1, 0, 1, 1, 0]),
            [1, 11, 0] => {
                let mut msg = vec![1, 12];
                for mode in modes {
                    msg.extend(mode.descriptor());
                }
                Request::Reply(msg)
            }
            [1, 13, 0] => {
                let mut msg = vec![1, 14];
                msg.extend(current.descriptor());
                Request::Reply(msg)
            }
            [1, 15, entries @ ..] => self.start(entries, modes),
            [1, 16] => self.stop(),
            [1, 17, index] => self.sample(*index, current),
            [1, 11 | 13, _] => Request::Reply(error(5)),
            _ => Request::Reply(error(2)),
        }
    }

    fn stop(&mut self) -> Request {
        match self {
            // MS-RDPECAM 3.1.1 permits STOP throughout activation, even before START.
            Self::Ready => Request::Reply(Response::Success.encode()),
            Self::Starting(_) => Request::Reply(error(4)),
            Self::Streaming => {
                *self = Self::Ready;
                Request::Stop
            }
        }
    }

    fn sample(&self, index: u8, current: MediaType) -> Request {
        match (self, index) {
            (Self::Streaming, 0) => Request::Frame(current),
            (Self::Streaming, _) => Request::Reply(sample_error(index, 5)),
            _ => Request::Reply(error(4)),
        }
    }
    fn start(&mut self, data: &[u8], modes: &[MediaType]) -> Request {
        // MS-RDPECAM 2.2.3.11. Each entry is a stream index and a 26-byte mode.
        let (entries, tail) = data.as_chunks::<27>();
        if !tail.is_empty() || !(1..=255).contains(&entries.len()) {
            return Request::Reply(error(2));
        }
        // Our stream list advertises exactly one stream, at index zero.
        if entries.iter().any(|entry| entry[0] != 0) {
            return Request::Reply(error(5));
        }
        let [entry] = entries else {
            return Request::Reply(error(2));
        };
        let Some(mode) = modes.iter().find(|mode| entry[1..] == mode.descriptor()) else {
            return Request::Reply(Response::InvalidMediaType.encode());
        };
        *self = Self::Starting(*mode);
        Request::Start(*mode)
    }
}

#[derive(Default, Debug, PartialEq, Eq)]
enum State {
    #[default]
    Closed,
    Negotiating,
    Idle,
    Active {
        modes: Vec<MediaType>,
        current: MediaType,
        stream: Stream,
        activations: u32,
    },
}

/// Negotiated state for one camera and its enumeration channel.
#[derive(Default)]
pub struct Camera(State);

/// Device responses to operations performed by the host.
pub enum Response {
    /// The requested change took effect.
    Success,
    /// The local camera could not be activated.
    NotInitialized,
    /// The requested capture mode is unavailable.
    InvalidMediaType,
    /// The device could not provide the requested sample.
    SampleUnavailable,
}

impl Response {
    /// Encode a complete device-channel message for the current protocol version.
    pub fn encode(self) -> Vec<u8> {
        match self {
            Self::Success => vec![1, 1],
            Self::NotInitialized => error(3),
            Self::InvalidMediaType => error(6),
            Self::SampleUnavailable => sample_error(0, 1),
        }
    }
}

fn error(code: u8) -> Vec<u8> {
    vec![1, 2, code, 0, 0, 0]
}

fn sample_error(index: u8, code: u8) -> Vec<u8> {
    vec![1, 19, index, code, 0, 0, 0]
}

impl Camera {
    /// Start version negotiation on the enumeration channel.
    pub fn begin(&mut self) -> [u8; 2] {
        self.0 = State::Negotiating;
        [1, 3]
    }
    /// Announce a camera using a private, session-scoped channel name.
    pub fn enumerate(&mut self, data: &[u8]) -> Result<Vec<u8>> {
        self.enumerate_at(data, 0)
    }
    /// Session-scoped channel name for one selected camera (MS-RDPECAM 2.1).
    pub fn channel(index: usize) -> String {
        format!("RDCamera_RustTerm_{index}")
    }
    /// Announce one member of a multi-camera enumeration. No local device paths
    /// or identifiers are included in the device-added message.
    pub fn enumerate_at(&mut self, data: &[u8], index: usize) -> Result<Vec<u8>> {
        if data != [1, 4] || self.0 != State::Negotiating {
            return Err(Error::Invalid("camera version"));
        }
        self.0 = State::Idle;
        let mut msg = vec![1, 5];
        msg.extend(
            format!("RustTerm Camera {}", index.saturating_add(1))
                .encode_utf16()
                .chain([0])
                .flat_map(u16::to_le_bytes),
        );
        msg.extend(Self::channel(index).as_bytes());
        msg.push(0);
        Ok(msg)
    }
    /// Whether the host may accept a device-channel open.
    pub fn announced(&self) -> bool {
        matches!(self.0, State::Idle | State::Active { .. })
    }
    /// Register the verified capture modes. The first one is the initial selection.
    pub fn activated(&mut self, modes: Vec<MediaType>) -> Result<()> {
        let current = *modes
            .first()
            .ok_or(Error::Invalid("empty camera mode list"))?;
        if self.0 != State::Idle {
            return Err(Error::Invalid("camera activation"));
        }
        self.0 = State::Active {
            modes,
            current,
            stream: Stream::Ready,
            activations: 1,
        };
        Ok(())
    }
    /// Report the result of the pending Start Streams request. The current
    /// media type changes only when the driver accepted that exact request.
    pub fn complete_start(&mut self, mode: MediaType, success: bool) -> Result<Response> {
        let State::Active {
            current, stream, ..
        } = &mut self.0
        else {
            return Err(Error::Invalid("camera not active"));
        };
        if *stream != Stream::Starting(mode) {
            return Err(Error::Invalid("unexpected camera start"));
        }
        if !success {
            *stream = Stream::Ready;
            return Ok(Response::InvalidMediaType);
        }
        *current = mode;
        *stream = Stream::Streaming;
        Ok(Response::Success)
    }
    /// Close the device while keeping it listed in the enumerator.
    pub fn release(&mut self) {
        if self.announced() {
            self.0 = State::Idle;
        }
    }
    /// Handle a complete device channel PDU.
    pub fn device(&mut self, data: &[u8]) -> Result<Request> {
        if !self.announced() {
            return Err(Error::Invalid("camera not enumerated"));
        }
        if data == [1, 7] && self.0 == State::Idle {
            return Ok(Request::Activate);
        }
        let State::Active {
            modes,
            current,
            stream,
            activations,
        } = &mut self.0
        else {
            return Ok(Request::Reply(Response::NotInitialized.encode()));
        };
        Ok(match data {
            // MS-RDPECAM 3.1.1 requires matching deactivations for repeat opens.
            [1, 7] => {
                let Some(count) = activations.checked_add(1) else {
                    return Ok(Request::Reply(error(4)));
                };
                *activations = count;
                Request::Reply(Response::Success.encode())
            }
            [1, 8] if *activations > 1 => {
                *activations -= 1;
                Request::Reply(Response::Success.encode())
            }
            [1, 8] => {
                self.release();
                Request::Deactivate
            }
            _ => stream.request(data, modes, *current),
        })
    }
    /// Form a Sample Response on stream zero.
    pub fn sample(frame: &[u8]) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(frame.len() + 3);
        bytes.extend([1, 18, 0]);
        bytes.extend(frame);
        bytes
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn server_can_only_choose_an_advertised_mode_and_a_failed_switch_keeps_the_current_type() {
        let mut camera = Camera::default();
        camera.begin();
        camera.enumerate(&[1, 4]).unwrap();
        assert_eq!(camera.device(&[1, 7]).unwrap(), Request::Activate);
        let vga = MediaType::new(VideoFormat::Yuy2, (640, 480), (30, 1)).unwrap();
        let hd = MediaType::new(VideoFormat::Mjpeg, (1280, 720), (30000, 1001)).unwrap();
        assert!(camera.activated(vec![]).is_err());
        camera.activated(vec![vga, hd]).unwrap();
        assert!(camera.complete_start(hd, true).is_err());
        let Request::Reply(list) = camera.device(&[1, 11, 0]).unwrap() else {
            panic!()
        };
        assert_eq!(list.len(), 2 + 2 * 26);
        let sd_packet = [
            3, 128, 2, 0, 0, 224, 1, 0, 0, 30, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 0,
        ];
        let hd_packet = [
            2, 0, 5, 0, 0, 208, 2, 0, 0, 48, 117, 0, 0, 233, 3, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1,
        ];
        assert_eq!(list, [&[1, 12][..], &sd_packet, &hd_packet].concat());
        let start = [&[1, 15, 0][..], &hd_packet].concat();
        assert_eq!(camera.device(&start).unwrap(), Request::Start(hd));
        assert!(camera.complete_start(vga, true).is_err());
        assert_eq!(
            camera.device(&[1, 13, 0]).unwrap(),
            Request::Reply([&[1, 14][..], &sd_packet].concat())
        );
        assert_ne!(camera.device(&[1, 17, 0]).unwrap(), Request::Frame(hd));
        camera.complete_start(hd, true).unwrap();
        assert!(camera.complete_start(hd, true).is_err());
        assert_eq!(
            camera.device(&[1, 13, 0]).unwrap(),
            Request::Reply([&[1, 14][..], &hd_packet].concat())
        );
        let mut bad = start.clone();
        bad[4] = 1;
        assert_eq!(
            camera.device(&bad).unwrap(),
            Request::Reply(vec![1, 2, 6, 0, 0, 0])
        );
        assert_eq!(camera.device(&[1, 17, 0]).unwrap(), Request::Frame(hd));
        assert_eq!(camera.device(&[1, 16]).unwrap(), Request::Stop);
        let retry = [&[1, 15, 0][..], &sd_packet].concat();
        assert_eq!(camera.device(&retry).unwrap(), Request::Start(vga));
        assert_eq!(
            camera.device(&[1, 13, 0]).unwrap(),
            Request::Reply([&[1, 14][..], &hd_packet].concat())
        );
        assert_eq!(
            camera.complete_start(vga, false).unwrap().encode(),
            vec![1, 2, 6, 0, 0, 0]
        );
        assert!(camera.complete_start(vga, true).is_err());
        assert_eq!(camera.device(&retry).unwrap(), Request::Start(vga));
        camera.complete_start(vga, true).unwrap();
        assert_eq!(camera.device(&[1, 17, 0]).unwrap(), Request::Frame(vga));
    }

    #[test]
    fn excludes_invalid_native_formats() {
        for mode in [
            ((0, 480), (30, 1)),
            ((640, 0), (30, 1)),
            ((640, 480), (30, 0)),
            ((640, 480), (0, 1)),
            ((641, 480), (30, 1)),
        ] {
            assert!(MediaType::new(VideoFormat::Yuy2, mode.0, mode.1).is_none());
        }
    }

    fn activated_camera() -> (Camera, MediaType) {
        let mut camera = Camera::default();
        camera.begin();
        camera.enumerate(&[1, 4]).unwrap();
        assert_eq!(camera.device(&[1, 7]).unwrap(), Request::Activate);
        let mode = MediaType::new(VideoFormat::Mjpeg, (640, 480), (30, 1)).unwrap();
        camera.activated(vec![mode]).unwrap();
        (camera, mode)
    }

    #[test]
    fn activation_lasts_until_the_matching_deactivation() {
        let (mut camera, _) = activated_camera();
        assert_eq!(camera.device(&[1, 7]).unwrap(), Request::Reply(vec![1, 1]));
        assert_eq!(camera.device(&[1, 8]).unwrap(), Request::Reply(vec![1, 1]));
        assert!(
            matches!(camera.device(&[1, 11, 0]).unwrap(), Request::Reply(bytes) if bytes.len()==28)
        );
        assert_eq!(camera.device(&[1, 8]).unwrap(), Request::Deactivate);
        assert_eq!(
            camera.device(&[1, 11, 0]).unwrap(),
            Request::Reply(vec![1, 2, 3, 0, 0, 0])
        );
    }

    #[test]
    fn camera_enumeration_assigns_each_selected_device_a_distinct_private_channel() {
        let mut cameras = [Camera::default(), Camera::default()];
        for (index, camera) in cameras.iter_mut().enumerate() {
            assert_eq!(camera.begin(), [1, 3]);
            let message = camera.enumerate_at(&[1, 4], index).unwrap();
            assert!(message.ends_with(format!("RDCamera_RustTerm_{index}\0").as_bytes()));
            assert!(camera.enumerate_at(&[1, 4], index).is_err());
        }
        let mode = MediaType::new(VideoFormat::Mjpeg, (320, 240), (25, 1)).unwrap();
        cameras[1].activated(vec![mode]).unwrap();
        assert_ne!(
            cameras[0].device(&[1, 9]).unwrap(),
            cameras[1].device(&[1, 9]).unwrap()
        );
    }

    #[test]
    fn start_streams_checks_the_whole_array_before_selecting_a_mode() {
        let (mut camera, mode) = activated_camera();
        let start = [&[1, 15, 0][..], &mode.descriptor()].concat();
        let second = [&[1][..], &mode.descriptor()].concat();
        for (pdu, code) in [
            (vec![1, 11, 1], 5),
            (vec![1, 13, 1], 5),
            (vec![1, 20], 2), // Property requests require version 2.
            (vec![1, 15], 2),
            (start[..start.len() - 1].to_vec(), 2),
            ([start.as_slice(), &[0]].concat(), 2),
            ([start.as_slice(), &start[2..]].concat(), 2),
            ([start.as_slice(), &second].concat(), 5),
        ] {
            assert_eq!(
                camera.device(&pdu).unwrap(),
                Request::Reply(vec![1, 2, code, 0, 0, 0])
            );
            assert_eq!(camera.device(&[1, 16]).unwrap(), Request::Reply(vec![1, 1]));
        }
        assert_eq!(camera.device(&start).unwrap(), Request::Start(mode));
        assert_eq!(
            camera.device(&[1, 16]).unwrap(),
            Request::Reply(vec![1, 2, 4, 0, 0, 0])
        );
        assert_eq!(camera.complete_start(mode, true).unwrap().encode(), [1, 1]);
    }

    #[test]
    fn stopping_an_activated_camera_is_idempotent_and_keeps_it_available() {
        let (mut camera, mode) = activated_camera();
        let stop = [1, 16];
        let start = [&[1, 15, 0][..], &mode.descriptor()].concat();
        for _ in 0..2 {
            assert_eq!(camera.device(&stop).unwrap(), Request::Reply(vec![1, 1]));
            assert_eq!(
                camera.device(&[1, 17, 0]).unwrap(),
                Request::Reply(vec![1, 2, 4, 0, 0, 0])
            );
            assert_eq!(camera.device(&start).unwrap(), Request::Start(mode));
            camera.complete_start(mode, true).unwrap();
            assert_eq!(camera.device(&[1, 17, 0]).unwrap(), Request::Frame(mode));
            assert_eq!(camera.device(&stop).unwrap(), Request::Stop);
        }
    }

    #[test]
    fn video_requires_enumeration_activation_and_an_offered_format() {
        let mut camera = Camera::default();
        assert!(camera.device(&[1, 7]).is_err());
        assert_eq!(camera.begin(), [1, 3]);
        let packet = camera.enumerate(&[1, 4]).unwrap();
        assert!(packet.starts_with(&[1, 5, b'R', 0]));
        assert!(packet.ends_with(b"RDCamera_RustTerm_0\0"));
        assert_eq!(
            camera.device(&[1, 16]).unwrap(),
            Request::Reply(vec![1, 2, 3, 0, 0, 0])
        );
        assert_eq!(camera.device(&[1, 7]).unwrap(), Request::Activate);
        let mode = MediaType::new(VideoFormat::Mjpeg, (640, 480), (30, 1)).unwrap();
        camera.activated(vec![mode]).unwrap();
        assert_eq!(
            camera.device(&[1, 9]).unwrap(),
            Request::Reply(vec![1, 10, 1, 0, 1, 1, 0])
        );
        let Request::Reply(types) = camera.device(&[1, 11, 0]).unwrap() else {
            panic!()
        };
        assert_eq!(types.len(), 28);
        let mut start = vec![1, 15, 0];
        start.extend_from_slice(&types[2..]);
        assert_eq!(camera.device(&start).unwrap(), Request::Start(mode));
        camera.complete_start(mode, true).unwrap();
        assert_eq!(camera.device(&[1, 17, 0]).unwrap(), Request::Frame(mode));
        assert_eq!(
            camera.device(&[1, 17, 1]).unwrap(),
            Request::Reply(vec![1, 19, 1, 5, 0, 0, 0])
        );
        assert_eq!(Camera::sample(&[1, 2]), [1, 18, 0, 1, 2]);
        start[4] ^= 1;
        assert!(matches!(camera.device(&start),Ok(Request::Reply(v)) if v==[1,2,6,0,0,0]));
        assert_eq!(camera.device(&[1, 16]).unwrap(), Request::Stop);
        assert_ne!(camera.device(&[1, 17, 0]).unwrap(), Request::Frame(mode));
    }
}

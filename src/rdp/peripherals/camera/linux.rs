mod v4l2;
use super::{Device, MAX_SAMPLE, MediaType, VideoFormat, device_id, modes};
use std::sync::atomic::AtomicBool;
use std::{
    fs,
    os::unix::fs::{FileTypeExt, MetadataExt},
    path::Path,
};
use v4l2::Values;

// Read existing device metadata only. Browsing the settings page must not open
// any capture devices. udev identifies metadata-only nodes and USB serials.
fn identity(data: &str, parent: &str, index: &str, name: &str) -> Option<String> {
    let field = |prefix: &str| data.lines().find_map(|line| line.strip_prefix(prefix));
    if field("E:ID_V4L_CAPABILITIES=").is_some_and(|caps| !caps.contains(":capture:")) {
        return None;
    }
    let interface = field("E:ID_USB_INTERFACE_NUM=").unwrap_or("");
    let serial = field("E:ID_SERIAL_SHORT=").filter(|v| !v.is_empty());
    let key = if let Some(serial) = serial {
        let model = field("E:ID_SERIAL=").unwrap_or(name);
        format!("usb\0{model}\0{serial}\0{interface}\0{index}")
    } else {
        format!("video\0{parent}\0{name}\0{index}")
    };
    Some(device_id(key.as_bytes()))
}

const SYS: &str = "/sys/class/video4linux";

fn info(number: u32) -> Option<(Device, String)> {
    let node = format!("video{number}");
    let sys = Path::new(SYS).join(&node);
    let path = Path::new("/dev").join(&node);
    let metadata = fs::symlink_metadata(path).ok()?;
    if !metadata.file_type().is_char_device() {
        return None;
    }
    let name = fs::read_to_string(sys.join("name")).ok()?;
    let major_minor = fs::read_to_string(sys.join("dev")).ok()?;
    let data =
        fs::read_to_string(format!("/run/udev/data/c{}", major_minor.trim())).unwrap_or_default();
    let index = fs::read_to_string(sys.join("index")).ok()?;
    let path = fs::canonicalize(sys).ok()?;
    let parent = path.parent()?.to_str()?;
    let id = identity(&data, parent, index.trim(), name.trim())?;
    let generation = data
        .lines()
        .find_map(|line| line.strip_prefix("I:")?.parse().ok())
        .unwrap_or_else(|| metadata.ino());
    Some((
        Device {
            id,
            generation: Some(generation),
        },
        name.trim().to_owned(),
    ))
}

fn enumerate() -> impl Iterator<Item = (Device, (u32, String))> {
    let mut numbers: Vec<u32> = fs::read_dir(SYS)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|item| {
            item.file_name()
                .to_str()?
                .strip_prefix("video")?
                .parse()
                .ok()
        })
        .collect();
    numbers.sort_unstable();
    numbers.into_iter().filter_map(|number| {
        let (device, name) = info(number)?;
        Some((device, (number, name)))
    })
}

pub(super) fn devices() -> Vec<(Device, String)> {
    enumerate()
        .map(|(device, (_, name))| (device, name))
        .collect()
}

fn open_selected(device: &Device) -> Option<v4l2::Node> {
    let (number, _) = device.reopen(enumerate())?;
    let camera = v4l2::Node::open(number)?;
    // A hotplug may have reassigned the node between enumeration and open.
    (info(number)?.0 == *device).then_some(camera)
}

type Pair = (u32, u32);

fn resolutions(info: Values) -> Vec<Pair> {
    match info {
        Values::Discretes(values) => values,
        Values::Stepwise { min, max, step } => {
            let fits = |v: u32, low, high, step: u32| {
                (low..=high).contains(&v) && (v - low).is_multiple_of(step.max(1))
            };
            [
                min,
                max,
                (320, 240),
                (640, 480),
                (800, 600),
                (960, 540),
                (1024, 768),
                (1280, 720),
                (1280, 960),
                (1600, 900),
                (1920, 1080),
                (2560, 1440),
                (3840, 2160),
            ]
            .into_iter()
            .filter(|&(w, h)| fits(w, min.0, max.0, step.0) && fits(h, min.1, max.1, step.1))
            .collect()
        }
    }
}

fn intervals(info: Values) -> Vec<Pair> {
    match info {
        Values::Discretes(values) => values,
        Values::Stepwise { min, max, step } => {
            let product = |a, b| u128::from(a) * u128::from(b);
            if min.1 == 0 || max.1 == 0 {
                return Vec::new();
            }
            [
                min,
                max,
                (1, 60),
                (1001, 60000),
                (1, 50),
                (1, 30),
                (1001, 30000),
                (1, 25),
                (1, 24),
                (1, 20),
                (1, 15),
                (1, 10),
                (1, 5),
            ]
            .into_iter()
            .filter(|&(n, d)| {
                let Some(diff) = product(n, min.1).checked_sub(product(min.0, d)) else {
                    return false;
                };
                product(n, max.1) <= product(max.0, d)
                    && (step.0 == 0
                        || step.1 == 0
                        || (diff * u128::from(step.1))
                            .is_multiple_of(product(step.0, min.1) * u128::from(d)))
            })
            .collect()
        }
    }
}

fn fourcc(format: VideoFormat) -> u32 {
    u32::from_le_bytes(match format {
        VideoFormat::Mjpeg => *b"MJPG",
        VideoFormat::Yuy2 => *b"YUYV",
    })
}

fn native_mode(format: VideoFormat, size: Pair, interval: Pair) -> Option<MediaType> {
    MediaType::new(format, size, (interval.1, interval.0))
}

pub(super) struct Source {
    device: Device,
    stream: Option<v4l2::Stream>,
}

impl Source {
    pub(super) fn open(device: &Device) -> Option<(Self, Vec<MediaType>)> {
        let camera = open_selected(device)?;
        let mut available = Vec::new();
        for format in [VideoFormat::Mjpeg, VideoFormat::Yuy2] {
            for size in resolutions(camera.resolutions(format)) {
                available.extend(
                    intervals(camera.intervals(format, size))
                        .into_iter()
                        .filter_map(|time| native_mode(format, size, time)),
                );
            }
        }
        Some((
            Self {
                device: device.clone(),
                stream: None,
            },
            modes(available),
        ))
    }
    pub(super) fn start(&mut self, mode: MediaType) -> bool {
        self.stop();
        self.stream = open_selected(&self.device).and_then(|node| node.start(mode).ok());
        self.stream.is_some()
    }
    pub(super) fn frame(&mut self, stopped: &AtomicBool) -> Option<Vec<u8>> {
        match self.stream.as_mut()?.frame(stopped) {
            Ok(bytes) => Some(bytes),
            Err(_) => {
                self.stop();
                None
            }
        }
    }
    pub(super) fn stop(&mut self) {
        self.stream = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linux_camera_identity_follows_the_serial_and_ignores_node_renumbering() {
        let data = "E:ID_SERIAL_SHORT=A001\nE:ID_SERIAL=Acme_A001\nE:ID_USB_INTERFACE_NUM=01\nE:ID_V4L_CAPABILITIES=:capture:";
        let id = identity(data, "/usb/1", "0", "webcam").unwrap();
        assert_eq!(Some(&id), identity(data, "/usb/2", "0", "webcam").as_ref());
        assert_ne!(
            Some(&id),
            identity(&data.replace("A001", "B002"), "/usb/1", "0", "webcam").as_ref()
        );
        assert!(
            identity(
                &data.replace("capture", "metadata"),
                "/usb/1",
                "1",
                "webcam"
            )
            .is_none()
        );
        assert_ne!(
            identity("", "/usb/1", "0", "camera"),
            identity("", "/usb/2", "0", "camera")
        );
    }

    #[test]
    fn stepwise_dimensions_and_frame_intervals_only_offer_supported_values() {
        let sizes = resolutions(Values::Stepwise {
            min: (320, 240),
            max: (1920, 1080),
            step: (16, 16),
        });
        assert!(sizes.contains(&(1280, 720)));
        assert!(!sizes.contains(&(1920, 1080)));
        let rates = intervals(Values::Stepwise {
            min: (1, 60),
            max: (1, 10),
            step: (1, 60),
        });
        assert!(rates.contains(&(1, 30)));
        assert!(!rates.contains(&(1, 24)));
        assert!(
            intervals(Values::Stepwise {
                min: (0, 0),
                max: (0, 0),
                step: (0, 0)
            })
            .is_empty()
        );
    }

    #[test]
    fn linux_fractional_intervals_convert_to_fps_and_back_exactly() {
        let mode = native_mode(VideoFormat::Mjpeg, (1920, 1080), (1001, 30_000)).unwrap();
        assert_eq!(mode.rate(), (30_000, 1001));
        assert_eq!(mode.size(), (1920, 1080));
        assert_eq!(fourcc(mode.format()).to_le_bytes(), *b"MJPG");
        assert!(native_mode(VideoFormat::Mjpeg, (640, 480), (0, 1)).is_none());
    }
}

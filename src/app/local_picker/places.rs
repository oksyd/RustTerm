#[cfg(target_os = "linux")]
use std::path::Path;
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PlaceKind {
    Home,
    Downloads,
    #[cfg(not(windows))]
    Root,
    Volume,
}

#[derive(Debug, Clone)]
pub(crate) struct Place {
    pub kind: PlaceKind,
    pub label: String,
    pub path: PathBuf,
}

/// Enumerates navigation destinations without reading the contents of each volume.
pub(crate) fn places() -> Vec<Place> {
    let mut places = Vec::new();
    for (kind, path) in [
        (PlaceKind::Home, dirs::home_dir()),
        (PlaceKind::Downloads, dirs::download_dir()),
    ] {
        if let Some(path) =
            path.filter(|p| p.is_dir() && !places.iter().any(|x: &Place| x.path == *p))
        {
            places.push(Place {
                kind,
                label: String::new(),
                path,
            });
        }
    }
    #[cfg(not(windows))]
    places.push(Place {
        kind: PlaceKind::Root,
        label: String::new(),
        path: PathBuf::from("/"),
    });
    places.extend(volumes());
    places
}

#[cfg(windows)]
fn volumes() -> Vec<Place> {
    // No arguments or pointers. The bitmask includes mapped drives without
    // probing their network paths or waking removable media.
    let drives = unsafe { windows_sys::Win32::Storage::FileSystem::GetLogicalDrives() };
    (b'A'..=b'Z')
        .enumerate()
        .filter(|(index, _)| drives & (1 << index) != 0)
        .map(|(_, letter)| {
            let drive = format!("{}:", char::from(letter));
            let label = fixed_drive_label(letter)
                .map(|name| format!("{name} ({drive})"))
                .unwrap_or_else(|| drive.clone());
            Place {
                kind: PlaceKind::Volume,
                path: PathBuf::from(format!(r"{drive}\")),
                label,
            }
        })
        .collect()
}

#[cfg(windows)]
fn fixed_drive_label(letter: u8) -> Option<String> {
    use std::ptr::null_mut;
    use windows_sys::Win32::{
        Storage::FileSystem::{GetDriveTypeW, GetVolumeInformationW},
        System::WindowsProgramming::DRIVE_FIXED,
    };
    let root = [u16::from(letter), u16::from(b':'), u16::from(b'\\'), 0];
    // SAFETY: root is a NUL-terminated drive-root path for both calls.
    if unsafe { GetDriveTypeW(root.as_ptr()) } != DRIVE_FIXED {
        return None;
    }
    let mut label = [0u16; 261];
    // SAFETY: only the label is requested, into a buffer of the supplied capacity.
    if unsafe {
        GetVolumeInformationW(
            root.as_ptr(),
            label.as_mut_ptr(),
            label.len() as u32,
            null_mut(),
            null_mut(),
            null_mut(),
            null_mut(),
            0,
        )
    } == 0
    {
        return None;
    }
    let end = label.iter().position(|c| *c == 0)?;
    (end != 0).then(|| String::from_utf16_lossy(&label[..end]))
}

#[cfg(target_os = "linux")]
fn volumes() -> Vec<Place> {
    std::fs::read("/proc/self/mountinfo")
        .map(|mounts| mounted_volumes(&mounts))
        .unwrap_or_default()
        .into_iter()
        .map(volume)
        .collect()
}

#[cfg(target_os = "macos")]
fn volumes() -> Vec<Place> {
    std::fs::read_dir("/Volumes")
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|entry| volume(entry.path()))
        .collect()
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn volumes() -> Vec<Place> {
    Vec::new()
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn volume(path: PathBuf) -> Place {
    let label = path
        .file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned();
    Place {
        kind: PlaceKind::Volume,
        path,
        label,
    }
}

#[cfg(target_os = "linux")]
fn mounted_volumes(mounts: &[u8]) -> Vec<PathBuf> {
    use std::collections::BTreeSet;

    let mut paths = BTreeSet::new();
    for line in mounts.split(|b| *b == b'\n') {
        let mut fields = line.split(|b| *b == b' ');
        let Some(root) = fields.nth(3) else { continue };
        let Some(mount) = fields.next() else { continue };
        if !fields.any(|f| f == b"-") {
            continue;
        }
        let (Some(kind), Some(source)) = (fields.next(), fields.next()) else {
            continue;
        };
        let path = mount_path(mount);
        if is_user_volume(&path, root, kind, source) {
            paths.insert(path);
        }
    }
    paths.into_iter().collect()
}

#[cfg(target_os = "linux")]
fn is_user_volume(path: &Path, root: &[u8], kind: &[u8], source: &[u8]) -> bool {
    if ["/media", "/run/media", "/mnt"]
        .iter()
        .any(|p| path.starts_with(p))
    {
        return true;
    }
    let storage = source.starts_with(b"/dev/")
        || matches!(kind, b"cifs" | b"nfs" | b"nfs4" | b"zfs" | b"fuse.sshfs");
    let system = [
        "/boot", "/dev", "/efi", "/etc", "/proc", "/run", "/snap", "/sys", "/usr", "/var",
    ];
    storage
        && (root == b"/" || kind == b"btrfs")
        && path != Path::new("/")
        && !system.iter().any(|p| path.starts_with(p))
}

#[cfg(target_os = "linux")]
fn mount_path(mut input: &[u8]) -> PathBuf {
    use std::{ffi::OsString, os::unix::ffi::OsStringExt};
    let mut raw = Vec::with_capacity(input.len());
    while let Some((&byte, rest)) = input.split_first() {
        if byte == b'\\'
            && let Some((octal, suffix)) = rest.split_at_checked(3)
            && let [a @ b'0'..=b'3', b @ b'0'..=b'7', c @ b'0'..=b'7'] = octal
        {
            raw.push((a - b'0') << 6 | (b - b'0') << 3 | (c - b'0'));
            input = suffix;
        } else {
            raw.push(byte);
            input = rest;
        }
    }
    OsString::from_vec(raw).into()
}

#[test]
#[cfg(target_os = "linux")]
fn lists_user_volumes_including_escaped_names_and_excludes_system_mounts() {
    let mounts = b"1 0 8:1 / / rw - ext4 /dev/sda1 rw\n\
        2 1 8:2 / /boot rw - vfat /dev/sda2 rw\n\
        3 1 0:1 / /sys rw - sysfs sysfs rw\n\
        4 1 8:3 / /media/user/My\\040Drive rw - exfat /dev/sdb1 rw\n\
        5 1 0:2 / /mnt/team rw - cifs //server/team rw\n\
        6 1 8:4 / /data rw - ext4 /dev/sdc1 rw\n\
        7 1 8:4 /etc/hosts /etc/hosts rw - ext4 /dev/sdc1 rw\n";
    assert_eq!(
        mounted_volumes(mounts),
        [
            PathBuf::from("/data"),
            PathBuf::from("/media/user/My Drive"),
            PathBuf::from("/mnt/team")
        ]
    );
}

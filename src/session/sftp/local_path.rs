use std::{
    ffi::OsStr,
    io,
    path::{Path, PathBuf},
};

/// Resolve a transfer basename as one child of its chosen local directory.
pub fn local_transfer_path(directory: &Path, name: &str) -> io::Result<PathBuf> {
    if name.contains('\0') || Path::new(name).file_name() != Some(OsStr::new(name)) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    #[cfg(windows)]
    {
        if !crate::windows_filename::valid_component(name) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        // Also honor any additional device names recognized by this Windows version.
        let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
        // SAFETY: wide is NUL-terminated and name cannot contain embedded NULs.
        if unsafe { windows_sys::Wdk::Storage::FileSystem::RtlIsDosDeviceName_U(wide.as_ptr()) }
            != 0
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
    }
    Ok(directory.join(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downloads_accept_only_a_single_local_filename() {
        let base = Path::new("destination");
        for invalid in [
            "",
            ".",
            "..",
            "../file",
            "a/b",
            "a/",
            "a/.",
            "/file",
            "bad\0name",
        ] {
            assert!(local_transfer_path(base, invalid).is_err(), "{invalid:?}");
        }
        for valid in [".profile", "a..b", "报告 2026.txt"] {
            assert_eq!(local_transfer_path(base, valid).unwrap(), base.join(valid));
        }
    }

    #[test]
    fn names_from_posix_servers_follow_local_filename_rules() {
        let base = Path::new("chosen");
        for name in [
            r"..\parent",
            r"C:\other",
            "D:report",
            "report:stream",
            "NUL.txt",
            "COM¹.log",
            "trailing.",
            "report ",
        ] {
            let result = local_transfer_path(base, name);
            #[cfg(windows)]
            assert!(result.is_err(), "{name}");
            #[cfg(unix)]
            assert_eq!(result.unwrap(), base.join(name));
        }
    }
}

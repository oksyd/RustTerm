use std::io;

use gpui::{App, Task};
use rustterm::{i18n::messages as i18n_key, session::DownloadLocation};

pub(super) fn label(location: &DownloadLocation) -> &'static str {
    match location {
        DownloadLocation::File(_) => i18n_key::COMMON_SHOW_DOWNLOAD_IN_FOLDER,
        DownloadLocation::Directory(_) => i18n_key::COMMON_OPEN_DOWNLOAD_FOLDER,
    }
}

pub(super) fn show(location: &DownloadLocation, cx: &App) -> Task<io::Result<()>> {
    let location = location.clone();
    let checked = cx
        .background_executor()
        .spawn(async move { checked_location(location) });
    #[cfg(windows)]
    {
        cx.background_executor()
            .spawn(async move { windows::show(checked.await?).await })
    }
    #[cfg(not(windows))]
    cx.spawn(async move |cx| {
        let location = checked.await?;
        cx.update(|cx| match location {
            DownloadLocation::File(path) => cx.reveal_path(&path),
            // A final "/." keeps this a directory request if the path is replaced.
            DownloadLocation::Directory(path) => cx.open_with_system(&path.join(".")),
        })
        .map_err(io::Error::other)
    })
}

fn checked_location(location: DownloadLocation) -> io::Result<DownloadLocation> {
    let path = match &location {
        DownloadLocation::File(path) | DownloadLocation::Directory(path) => {
            std::path::absolute(path)?
        }
    };
    let metadata = path.metadata()?;
    match location {
        DownloadLocation::File(_) if metadata.is_file() => Ok(DownloadLocation::File(path)),
        DownloadLocation::Directory(_) if metadata.is_dir() => {
            Ok(DownloadLocation::Directory(path))
        }
        DownloadLocation::Directory(_) => Err(io::ErrorKind::NotADirectory.into()),
        DownloadLocation::File(_) => Err(io::ErrorKind::InvalidInput.into()),
    }
}

#[cfg(windows)]
mod windows {
    use super::*;
    use std::{os::windows::ffi::OsStrExt, ptr};
    use windows_sys::{
        Win32::{
            System::Com::{
                COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoTaskMemFree,
                CoUninitialize,
            },
            UI::{
                Shell::{SHOpenFolderAndSelectItems, SHParseDisplayName, ShellExecuteW},
                WindowsAndMessaging::SW_SHOWNORMAL,
            },
        },
        core::w,
    };

    pub(super) async fn show(location: DownloadLocation) -> io::Result<()> {
        // Shell extensions can require STA; a shared worker may already be MTA.
        let (send, receive) = tokio::sync::oneshot::channel();
        std::thread::Builder::new()
            .name("download-location".into())
            .spawn(move || {
                let _ = send.send(show_in_explorer(location));
            })?;
        receive.await.map_err(io::Error::other)?
    }

    fn show_in_explorer(location: DownloadLocation) -> io::Result<()> {
        let path = match &location {
            DownloadLocation::File(path) | DownloadLocation::Directory(path) => path,
        };
        let path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let apartment = (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32;
        // SAFETY: this fresh thread owns its apartment until the shell operation returns.
        succeeded(unsafe { CoInitializeEx(ptr::null(), apartment) })?;
        let result = match location {
            DownloadLocation::File(_) => select_file(&path),
            DownloadLocation::Directory(_) => {
                // SAFETY: both strings are NUL-terminated and live throughout the call.
                // The explicit folder verb never dispatches a file's default handler.
                let status = unsafe {
                    ShellExecuteW(
                        ptr::null_mut(),
                        w!("explore"),
                        path.as_ptr(),
                        ptr::null(),
                        ptr::null(),
                        SW_SHOWNORMAL,
                    )
                } as isize;
                if status > 32 {
                    Ok(())
                } else {
                    Err(io::Error::last_os_error())
                }
            }
        };
        // SAFETY: the successful CoInitializeEx above is balanced on the same thread.
        unsafe { CoUninitialize() };
        result
    }

    fn select_file(path: &[u16]) -> io::Result<()> {
        let mut item = ptr::null_mut();
        // SAFETY: path is a NUL-terminated native path; the shell initializes item on success.
        succeeded(unsafe {
            SHParseDisplayName(
                path.as_ptr(),
                ptr::null_mut(),
                &mut item,
                0,
                ptr::null_mut(),
            )
        })?;
        // With cidl=0 the absolute PIDL selects the file inside its parent folder.
        // SAFETY: item is owned until CoTaskMemFree immediately after the call.
        let result = unsafe { SHOpenFolderAndSelectItems(item, 0, ptr::null(), 0) };
        unsafe { CoTaskMemFree(item.cast()) };
        succeeded(result)
    }

    fn succeeded(hr: i32) -> io::Result<()> {
        if hr >= 0 {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(hr))
        }
    }
}

pub(super) fn show_from<V: 'static>(
    location: &DownloadLocation,
    cx: &mut gpui::Context<V>,
    report: impl FnOnce(&mut V, rustterm::i18n::Message) + 'static,
) {
    let task = show(location, cx);
    cx.spawn(async move |view, cx| {
        if let Err(error) = task.await {
            let _ = view.update(cx, |view, cx| {
                report(
                    view,
                    rustterm::i18n::Message::with_arg(
                        i18n_key::COMMON_DOWNLOAD_LOCATION_ERROR,
                        "error",
                        rustterm::i18n::Message::from_error(error),
                    ),
                );
                cx.notify();
            });
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    async fn show_rejects_deleted_or_replaced_downloads(cx: &mut gpui::TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("空 格 & #.cmd");
        let file = DownloadLocation::File(path.clone());
        let folder = DownloadLocation::Directory(path.clone());
        assert_eq!(
            cx.update(|cx| show(&file, cx)).await.unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        std::fs::create_dir(&path).unwrap();
        assert_eq!(checked_location(folder.clone()).unwrap(), folder);
        assert!(cx.update(|cx| show(&file, cx)).await.is_err());
        std::fs::remove_dir(&path).unwrap();
        std::fs::write(&path, b"").unwrap();
        assert_eq!(checked_location(file.clone()).unwrap(), file);
        assert!(cx.update(|cx| show(&folder, cx)).await.is_err());
    }
}

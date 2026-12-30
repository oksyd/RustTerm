use russh_sftp::protocol::{
    Attrs, File, FileAttributes, Handle, Name, SftpHandle, Status, StatusCode,
};
use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex},
};

#[derive(Clone, Default)]
pub(super) struct Files {
    // Each request opens a new channel, but directory mutations outlive it.
    folders: Arc<Mutex<BTreeSet<String>>>,
    listed: bool,
}

fn ok(id: u32) -> Status {
    Status {
        id,
        status_code: StatusCode::Ok,
        error_message: String::new(),
        language_tag: String::new(),
    }
}

impl russh_sftp::server::Handler for Files {
    type Error = StatusCode;
    fn unimplemented(&self) -> StatusCode {
        StatusCode::OpUnsupported
    }

    async fn realpath(&mut self, id: u32, path: String) -> Result<Name, StatusCode> {
        let path = match path.as_str() {
            "." => "/srv/build",
            "/srv/build" | "/data" | "/data/report.txt" | "/other" | "/" => &path,
            _ if self.folders.lock().unwrap().contains(&path) => &path,
            _ => return Err(StatusCode::NoSuchFile),
        };
        Ok(Name {
            id,
            files: vec![File::dummy(path)],
        })
    }

    async fn stat(&mut self, id: u32, path: String) -> Result<Attrs, StatusCode> {
        let permissions = if path == "/data/report.txt" {
            0o100600
        } else {
            0o40700
        };
        Ok(Attrs {
            id,
            attrs: FileAttributes {
                permissions: Some(permissions),
                ..FileAttributes::empty()
            },
        })
    }

    async fn lstat(&mut self, id: u32, path: String) -> Result<Attrs, StatusCode> {
        if path == "/data/report.txt" || self.folders.lock().unwrap().contains(&path) {
            self.stat(id, path).await
        } else {
            Err(StatusCode::NoSuchFile)
        }
    }

    async fn mkdir(
        &mut self,
        id: u32,
        path: String,
        _: FileAttributes,
    ) -> Result<Status, StatusCode> {
        if path == "/data/report.txt" || !self.folders.lock().unwrap().insert(path) {
            return Err(StatusCode::Failure);
        }
        Ok(ok(id))
    }

    async fn rmdir(&mut self, id: u32, path: String) -> Result<Status, StatusCode> {
        let mut folders = self.folders.lock().unwrap();
        let prefix = format!("{path}/");
        if folders.iter().any(|folder| folder.starts_with(&prefix)) || !folders.remove(&path) {
            return Err(StatusCode::Failure);
        }
        Ok(ok(id))
    }

    async fn rename(&mut self, id: u32, old: String, new: String) -> Result<Status, StatusCode> {
        let mut folders = self.folders.lock().unwrap();
        if new == "/data/report.txt" || folders.contains(&new) || !folders.remove(&old) {
            return Err(StatusCode::Failure);
        }
        folders.insert(new);
        Ok(ok(id))
    }

    async fn opendir(&mut self, id: u32, path: String) -> Result<Handle, StatusCode> {
        if path == "/data/report.txt" {
            return Err(StatusCode::Failure);
        }
        self.listed = false;
        Ok(Handle {
            id,
            handle: path.into_bytes().into(),
        })
    }

    async fn readdir(&mut self, id: u32, path: SftpHandle) -> Result<Name, StatusCode> {
        if std::mem::replace(&mut self.listed, true) {
            return Err(StatusCode::Eof);
        }
        let mut files = Vec::new();
        if path.as_bytes() == b"/data" {
            let mut report = File::dummy("report.txt");
            report.attrs = self.stat(id, "/data/report.txt".into()).await?.attrs;
            files.push(report);
        }
        for folder in self.folders.lock().unwrap().iter() {
            if let Some((parent, name)) = folder.rsplit_once('/')
                && parent.as_bytes() == path.as_bytes()
            {
                let mut file = File::dummy(name);
                file.attrs.permissions = Some(0o40700);
                files.push(file);
            }
        }
        if files.is_empty() {
            return Err(StatusCode::Eof);
        }
        Ok(Name { id, files })
    }

    async fn close(&mut self, id: u32, _: SftpHandle) -> Result<Status, StatusCode> {
        Ok(ok(id))
    }
}

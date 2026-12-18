use russh_sftp::protocol::{
    Attrs, File, FileAttributes, Handle, Name, SftpHandle, Status, StatusCode,
};

#[derive(Default)]
pub(super) struct Files {
    listed: bool,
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
        if path == "/data/report.txt" {
            self.stat(id, path).await
        } else {
            Err(StatusCode::NoSuchFile)
        }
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
        if path.as_bytes() != b"/data" || std::mem::replace(&mut self.listed, true) {
            return Err(StatusCode::Eof);
        }
        Ok(Name {
            id,
            files: vec![File::dummy("report.txt")],
        })
    }

    async fn close(&mut self, id: u32, _: SftpHandle) -> Result<Status, StatusCode> {
        Ok(Status {
            id,
            status_code: StatusCode::Ok,
            error_message: String::new(),
            language_tag: String::new(),
        })
    }
}

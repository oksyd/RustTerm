use super::ExportError;
use rustrdp::{ClipboardFile, MAX_CLIPBOARD_FILE_CHUNK};
use std::{io::SeekFrom, sync::Arc};

type ReadRange = dyn Fn(u32, u64, u32) -> Result<Vec<u8>, ExportError> + Send + Sync;

pub(super) struct VirtualFiles {
    pub(super) files: Arc<[ClipboardFile]>,
    read: Arc<ReadRange>,
}

impl VirtualFiles {
    pub(super) fn new(
        files: Arc<[ClipboardFile]>,
        read: impl Fn(u32, u64, u32) -> Result<Vec<u8>, ExportError> + Send + Sync + 'static,
    ) -> Self {
        Self {
            files,
            read: Arc::new(read),
        }
    }

    pub(super) fn stream(&self, index: u32) -> Option<FileStream> {
        let file = self.files.get(index as usize)?;
        (!file.directory).then(|| FileStream {
            index,
            size: file.size,
            name: Arc::from(file.name.as_str()),
            position: 0,
            read: self.read.clone(),
        })
    }
}

#[derive(Clone)]
pub(super) struct FileStream {
    index: u32,
    pub(super) size: u64,
    pub(super) name: Arc<str>,
    position: u64,
    read: Arc<ReadRange>,
}

impl FileStream {
    pub(super) fn seek(&mut self, to: SeekFrom) -> Option<u64> {
        self.position = match to {
            SeekFrom::Start(offset) => offset,
            SeekFrom::Current(delta) => self.position.checked_add_signed(delta)?,
            SeekFrom::End(delta) => self.size.checked_add_signed(delta)?,
        };
        Some(self.position)
    }

    pub(super) fn read(
        &mut self,
        count: u32,
        mut copy: impl FnMut(&[u8]),
    ) -> Result<u32, ExportError> {
        let mut read = 0;
        while read < count && self.position < self.size {
            let length = (self.size - self.position)
                .min(u64::from((count - read).min(MAX_CLIPBOARD_FILE_CHUNK)))
                as u32;
            let data = (self.read)(self.index, self.position, length)?;
            if data.is_empty() || data.len() > length as usize {
                return Err(ExportError::Invalid);
            }
            copy(&data);
            self.position += data.len() as u64;
            read += data.len() as u32;
        }
        Ok(read)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn file_selection_and_seeks_are_lazy_and_cloned_streams_have_separate_offsets() {
        let size = (7_u64 << 30) + 3;
        let files = Arc::from([
            rustrdp::ClipboardFile {
                name: "dir".into(),
                size: 0,
                directory: true,
            },
            rustrdp::ClipboardFile {
                name: "dir\\big.bin".into(),
                size,
                directory: false,
            },
        ]);
        let calls = Arc::new(Mutex::new(Vec::new()));
        let captured = calls.clone();
        let offer = VirtualFiles::new(files, move |index, offset, length| {
            captured.lock().unwrap().push((index, offset, length));
            Ok(vec![9; length.min(2) as usize])
        });
        assert!(offer.stream(0).is_none());
        assert!(offer.stream(2).is_none());
        let mut input = offer.stream(1).unwrap();
        assert_eq!(input.name.as_ref(), "dir\\big.bin");
        let mut clone = input.clone();
        assert_eq!(input.seek(std::io::SeekFrom::End(-3)).unwrap(), size - 3);
        assert!(calls.lock().unwrap().is_empty());
        let mut bytes = Vec::new();
        assert_eq!(
            input
                .read(16, |data| bytes.extend_from_slice(data))
                .unwrap(),
            3
        );
        assert_eq!(bytes, [9; 3]);
        assert_eq!(input.read(1, |_| panic!("past EOF")).unwrap(), 0);
        assert_eq!(clone.read(1, |_| ()).unwrap(), 1);
        assert_eq!(
            *calls.lock().unwrap(),
            [(1, size - 3, 3), (1, size - 1, 1), (1, 0, 1)]
        );
    }

    #[test]
    fn premature_empty_or_oversized_response_fails_the_paste() {
        for reply in [vec![], vec![1, 2, 3]] {
            let files = Arc::from([rustrdp::ClipboardFile {
                name: "partial.bin".into(),
                size: 2,
                directory: false,
            }]);
            let offer = VirtualFiles::new(files, move |_, _, _| Ok(reply.clone()));
            let mut stream = offer.stream(0).unwrap();
            assert!(stream.read(2, |_| panic!("invalid response")).is_err());
            assert_eq!(stream.position, 0);
        }
    }
}

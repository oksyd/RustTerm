//! Bounded background file work; the protocol driver remains responsive during disk I/O.

use super::{RdpClipboardFiles, RdpError, RdpEvent, RdpFileStage, Result, files::OpenFiles};
use rustrdp::{ClipboardContent, ClipboardFileRequest};
use std::{collections::BTreeMap, sync::Arc};
use tokio::task::{JoinError, JoinSet};
use tokio_util::sync::CancellationToken;

const MAX_JOBS: usize = 16;

pub(super) enum Completed {
    Prepared {
        revision: u64,
        result: Result<Prepared>,
    },
    Read {
        request: ClipboardFileRequest,
        result: Result<Vec<u8>>,
    },
}

pub(super) enum Prepared {
    Files {
        sources: Arc<OpenFiles>,
        image: ClipboardContent,
    },
    Image(ClipboardContent),
}

pub(super) struct PublishedFiles {
    sources: Arc<OpenFiles>,
    expects_read: bool,
}

impl Prepared {
    fn open(selection: RdpClipboardFiles, cancel: CancellationToken) -> Result<Self> {
        let image = selection.image.map(|content| *content);
        let sources = match OpenFiles::open(selection.paths, cancel.clone()) {
            Ok(sources) => sources,
            Err(error) => {
                // A clipboard owner may offer pixels even after its temporary file is gone.
                return match image {
                    Some(image) if !cancel.is_cancelled() => Ok(Self::Image(image)),
                    _ => Err(error),
                };
            }
        };
        let image = match image {
            Some(image) => Some(image),
            None => sources.clipboard_image(&cancel)?,
        };
        Ok(Self::Files {
            sources: Arc::new(sources),
            image: image.unwrap_or_default(),
        })
    }

    pub fn publish(
        self,
        session: &mut rustrdp::Session,
        revision: u64,
    ) -> rustrdp::Result<(Vec<rustrdp::Event>, Option<PublishedFiles>)> {
        match self {
            Self::Files { sources, image }
                if session.clipboard_file_streams_available() || image.is_empty() =>
            {
                let files = sources.descriptions();
                // Empty entries need only descriptors. An image can be consumed
                // entirely through its pixel format without a file range request.
                let expects_read = image.is_empty() && files.iter().any(|file| file.size > 0);
                let events = session.set_clipboard_files_with_content(revision, files, image)?;
                Ok((
                    events,
                    Some(PublishedFiles {
                        sources,
                        expects_read,
                    }),
                ))
            }
            Self::Files { image, .. } | Self::Image(image) => {
                Ok((session.set_clipboard_content(image)?, None))
            }
        }
    }
}

struct Offer {
    files: Option<Arc<OpenFiles>>,
    file_count: usize,
    cancel: CancellationToken,
    bytes_sent: u64,
    reads: usize,
    deliveries: usize,
}

impl Offer {
    fn progress(&self, offer_id: u64) -> RdpEvent {
        let stage = if self.files.is_none() && self.deliveries == 0 {
            RdpFileStage::Released
        } else if self.reads > 0 || self.deliveries > 0 {
            RdpFileStage::Reading
        } else {
            RdpFileStage::Idle
        };
        RdpEvent::FileTransfer {
            offer_id,
            files: self.file_count,
            bytes_sent: self.bytes_sent,
            stage,
        }
    }
}

pub(super) struct Transfers {
    jobs: JoinSet<Completed>,
    preparing: Option<CancellationToken>,
    offers: BTreeMap<u64, Offer>,
    stop: CancellationToken,
}

impl Transfers {
    pub fn new() -> Self {
        Self {
            jobs: JoinSet::new(),
            preparing: None,
            offers: BTreeMap::new(),
            stop: CancellationToken::new(),
        }
    }

    pub fn is_busy(&self) -> bool {
        !self.jobs.is_empty()
    }

    pub fn is_preparing(&self) -> bool {
        self.preparing.is_some()
    }

    pub async fn next(&mut self) -> Option<std::result::Result<Completed, JoinError>> {
        self.jobs.join_next().await
    }

    pub fn cancel_preparation(&mut self) {
        if let Some(cancel) = self.preparing.take() {
            cancel.cancel();
        }
    }

    pub fn prepare(&mut self, revision: u64, selection: RdpClipboardFiles) -> Result<()> {
        self.cancel_preparation();
        if self.jobs.len() >= MAX_JOBS {
            return Err(RdpError::FileUnavailable);
        }
        let cancel = self.stop.child_token();
        self.preparing = Some(cancel.clone());
        self.jobs.spawn_blocking(move || Completed::Prepared {
            revision,
            result: Prepared::open(selection, cancel),
        });
        Ok(())
    }

    pub fn retain(&mut self, revision: u64, files: PublishedFiles) -> RdpEvent {
        let count = files.sources.file_count();
        self.offers.insert(
            revision,
            Offer {
                files: Some(files.sources),
                file_count: count,
                cancel: self.stop.child_token(),
                bytes_sent: 0,
                reads: 0,
                deliveries: 0,
            },
        );
        RdpEvent::FileTransfer {
            offer_id: revision,
            files: count,
            bytes_sent: 0,
            stage: RdpFileStage::Offered {
                expects_read: files.expects_read,
            },
        }
    }

    pub fn request(&mut self, request: ClipboardFileRequest) -> Option<RdpEvent> {
        let offer = self.offers.get_mut(&request.offer_id)?;
        if self.jobs.len() >= MAX_JOBS || offer.cancel.is_cancelled() {
            return None;
        }
        let files = offer.files.clone()?;
        offer.reads += 1;
        let cancel = offer.cancel.clone();
        self.jobs.spawn_blocking(move || Completed::Read {
            request,
            result: files.read(&request, &cancel),
        });
        Some(offer.progress(request.offer_id))
    }

    pub fn read_complete(&mut self, offer_id: u64) -> bool {
        let Some(offer) = self.offers.get_mut(&offer_id) else {
            return false;
        };
        let Some(reads) = offer.reads.checked_sub(1) else {
            return false;
        };
        offer.reads = reads;
        offer.files.is_some() && !offer.cancel.is_cancelled()
    }

    pub fn queued(&mut self, offer_id: u64) -> bool {
        let Some(offer) = self.offers.get_mut(&offer_id) else {
            return false;
        };
        if offer.files.is_none() {
            return false;
        }
        offer.deliveries += 1;
        true
    }

    pub fn sent(&mut self, offer_id: u64, bytes: u64) -> Option<RdpEvent> {
        let offer = self.offers.get_mut(&offer_id)?;
        if offer.deliveries == 0 {
            return None;
        }
        offer.deliveries -= 1;
        offer.bytes_sent = offer.bytes_sent.saturating_add(bytes);
        let event = offer.progress(offer_id);
        if offer.files.is_none() && offer.deliveries == 0 {
            self.offers.remove(&offer_id);
        }
        Some(event)
    }

    pub fn release(&mut self, offer_id: u64) -> Option<RdpEvent> {
        let offer = self.offers.get_mut(&offer_id)?;
        offer.cancel.cancel();
        // Already queued responses own their byte buffers. Only progress needs
        // to survive until receipt; retaining file descriptors would leak a
        // growing number of old offers during a slow network upload.
        offer.files = None;
        if offer.deliveries != 0 {
            return None;
        }
        let event = offer.progress(offer_id);
        self.offers.remove(&offer_id);
        Some(event)
    }

    pub fn cancel(&mut self) {
        self.cancel_preparation();
        for offer in self.offers.values() {
            offer.cancel.cancel();
        }
    }
}

impl Drop for Transfers {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opened(directory: &tempfile::TempDir) -> PublishedFiles {
        let path = directory.path().join("file");
        std::fs::write(&path, b"123456789").unwrap();
        PublishedFiles {
            sources: Arc::new(OpenFiles::open(vec![path], CancellationToken::new()).unwrap()),
            expects_read: true,
        }
    }

    #[test]
    fn clipboard_owner_pixels_remain_available_after_its_temporary_file_disappears() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("photo");
        let mut pixels = std::io::Cursor::new(Vec::new());
        image::RgbaImage::new(1, 1)
            .write_to(&mut pixels, image::ImageFormat::Png)
            .unwrap();
        let image = super::super::clipboard_content_from_image(pixels.into_inner()).unwrap();
        let selection = || RdpClipboardFiles {
            paths: vec![path.clone()],
            image: Some(Box::new(image.clone())),
        };
        let cancel = CancellationToken::new();
        std::fs::write(&path, b"original file bytes").unwrap();
        let Prepared::Files {
            sources,
            image: supplied,
        } = Prepared::open(selection(), cancel.clone()).unwrap()
        else {
            panic!("expected both formats");
        };
        assert_eq!(supplied, image);
        assert_eq!(sources.file_count(), 1);
        drop(sources);
        std::fs::remove_file(&path).unwrap();
        let Prepared::Image(supplied) = Prepared::open(selection(), cancel.clone()).unwrap() else {
            panic!("expected the owner's image");
        };
        assert_eq!(supplied, image);
        cancel.cancel();
        assert!(matches!(
            Prepared::open(selection(), cancel),
            Err(RdpError::FileCancelled)
        ));
    }

    #[tokio::test]
    async fn ranges_are_active_until_the_last_write_and_repeated_reads_count_only_served_bytes() {
        let directory = tempfile::tempdir().unwrap();
        let mut transfers = Transfers::new();
        let offer = transfers.retain(7, opened(&directory));
        assert!(matches!(
            offer,
            RdpEvent::FileTransfer {
                stage: RdpFileStage::Offered { expects_read: true },
                bytes_sent: 0,
                ..
            }
        ));
        for id in [1, 2] {
            let event = transfers.request(ClipboardFileRequest {
                id,
                offer_id: 7,
                index: 0,
                offset: 0,
                length: 9,
            });
            assert!(matches!(
                event,
                Some(RdpEvent::FileTransfer {
                    stage: RdpFileStage::Reading,
                    bytes_sent: 0,
                    ..
                })
            ));
        }
        for (total, stage) in [(9, RdpFileStage::Reading), (18, RdpFileStage::Idle)] {
            let Some(Ok(Completed::Read { request, result })) = transfers.next().await else {
                panic!("missing file read")
            };
            assert!(transfers.read_complete(request.offer_id));
            assert!(transfers.queued(request.offer_id));
            assert!(matches!(transfers.sent(7, result.unwrap().len() as u64),
                Some(RdpEvent::FileTransfer { stage: actual, bytes_sent, .. })
                    if actual == stage && bytes_sent == total
            ));
        }
        assert!(transfers.release(7).is_some());
    }

    #[test]
    fn released_sources_close_while_progress_waits_for_the_last_delivery() {
        let directory = tempfile::tempdir().unwrap();
        let files = opened(&directory);
        let weak = Arc::downgrade(&files.sources);
        let mut transfers = Transfers::new();
        transfers.retain(7, files);
        assert!(transfers.queued(7));
        assert!(transfers.queued(7));
        assert!(transfers.release(7).is_none());
        assert!(weak.upgrade().is_none());

        assert!(
            transfers
                .request(ClipboardFileRequest {
                    id: 1,
                    offer_id: 7,
                    index: 0,
                    offset: 0,
                    length: 1
                })
                .is_none()
        );
        assert!(matches!(
            transfers.sent(7, 4),
            Some(RdpEvent::FileTransfer {
                offer_id: 7,
                files: 1,
                bytes_sent: 4,
                stage: RdpFileStage::Reading
            })
        ));
        assert!(matches!(
            transfers.sent(7, 5),
            Some(RdpEvent::FileTransfer {
                offer_id: 7,
                files: 1,
                bytes_sent: 9,
                stage: RdpFileStage::Released
            })
        ));
        assert!(transfers.sent(7, 1).is_none());
        assert!(!transfers.offers.contains_key(&7));
    }

    #[tokio::test]
    async fn delivered_offer_remains_readable_until_protocol_releases_it() {
        let directory = tempfile::tempdir().unwrap();
        let mut transfers = Transfers::new();
        transfers.retain(8, opened(&directory));
        assert!(transfers.queued(8));
        assert!(matches!(
            transfers.sent(8, 9),
            Some(RdpEvent::FileTransfer {
                bytes_sent: 9,
                stage: RdpFileStage::Idle,
                ..
            })
        ));

        let request = ClipboardFileRequest {
            id: 2,
            offer_id: 8,
            index: 0,
            offset: 2,
            length: 3,
        };
        assert!(transfers.request(request).is_some());
        let Some(Ok(Completed::Read { result, .. })) = transfers.next().await else {
            panic!("expected another read from the retained file");
        };
        assert_eq!(result.unwrap(), b"345");
        assert!(transfers.read_complete(8));
        assert!(transfers.queued(8));
        assert!(transfers.sent(8, 3).is_some());
        assert!(matches!(
            transfers.release(8),
            Some(RdpEvent::FileTransfer {
                offer_id: 8,
                bytes_sent: 12,
                stage: RdpFileStage::Released,
                ..
            })
        ));
        assert!(!transfers.queued(8));
    }
}

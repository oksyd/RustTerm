use super::*;
use tokio_util::bytes::Bytes;

impl Clipboard {
    fn take_publication(&mut self) -> Option<ClipboardRequest> {
        // Until the file job submits its format list, an untagged reply
        // still belongs to the previous publication.
        self.request
            .take_if(|request| !self.files.is_preparing() && !request.paste_cancelled())
    }
}

// One sequential cursor per offer. A first read or a seek asks only for
// the caller's range, so probing a file does not start a bulk transfer.
pub(super) struct ReadAhead {
    index: u32,
    next: u64,
    block: u32,
    fetched: u32,
    remaining: Bytes,
}

impl ReadAhead {
    fn reply(mut self, read: RemoteFileRead) -> Option<Self> {
        let count = self.remaining.len().min(read.length as usize);
        let bytes = self.remaining.split_to(count);
        self.next += count as u64;
        if self.remaining.is_empty() {
            self.remaining = Bytes::new();
        }
        read.reply.send(Ok(bytes.into())).ok()?;
        Some(self)
    }
}

impl<R: tokio::io::AsyncRead + Unpin> Worker<'_, R> {
    pub(super) fn queue_upload_progress(&mut self, offer_id: u64, event: RdpEvent) {
        self.clipboard.progress.insert((false, offer_id), event);
        self.clipboard
            .progress_deadline
            .get_or_insert_with(|| Instant::now() + Duration::from_millis(100));
    }

    async fn reject_file_offer(&mut self, revision: u64, error: RdpError) -> Result<Step> {
        self.clipboard.request = None;
        notify_rejection(error, Some(revision), self.events, &mut self.last_rejection).await?;
        Ok(Step::Skip)
    }

    pub(super) async fn file_completed(
        &mut self,
        value: Option<std::result::Result<FileCompleted, tokio::task::JoinError>>,
    ) -> Result<Step> {
        let outputs = match value {
            Some(Ok(FileCompleted::Prepared { revision, result })) => {
                if revision != self.clipboard.revision
                    || self.clipboard.request.as_ref().is_none_or(|request| {
                        request.revision != revision
                            || request.paste_cancelled()
                            || Instant::now() >= request.deadline
                    })
                {
                    return Ok(Step::Skip);
                }
                self.clipboard.files.cancel_preparation();
                let prepared = match result {
                    Ok(prepared) => prepared,
                    Err(error) => return self.reject_file_offer(revision, error).await,
                };
                let (outputs, files) = match prepared.publish(&mut self.session, revision) {
                    Ok(offer) => offer,
                    Err(
                        error @ (rustrdp::Error::Unsupported(_)
                        | rustrdp::Error::Limit(_)
                        | rustrdp::Error::Invalid(_)),
                    ) => {
                        return self.reject_file_offer(revision, error.into()).await;
                    }
                    Err(error) => return Err(error.into()),
                };
                if let Some(files) = files {
                    let event = self.clipboard.files.retain(revision, files);
                    self.events
                        .send(event)
                        .await
                        .map_err(|_| RdpError::Disconnected)?;
                }
                outputs
            }
            Some(Ok(FileCompleted::Read { request, result })) => {
                if !self.clipboard.files.read_complete(request.offer_id) {
                    return Ok(Step::Skip);
                }
                match result {
                    Ok(data) => {
                        let bytes = data.len() as u64;
                        let response = self
                            .session
                            .clipboard_file_contents(request.id, Some(data))?;
                        let last_packet = response
                            .iter()
                            .rposition(|event| matches!(event, Event::Send(_)));
                        let mut outputs = Vec::new();
                        for (index, event) in response.into_iter().enumerate() {
                            match event {
                                Event::Send(packet) if Some(index) == last_packet => {
                                    send_with_receipt(
                                        &self.writer,
                                        &mut self.deliveries,
                                        packet,
                                        None,
                                        Delivery::File {
                                            offer_id: request.offer_id,
                                            bytes,
                                        },
                                    )
                                    .await?;
                                    self.clipboard.files.queued(request.offer_id);
                                }
                                Event::Send(packet) => {
                                    self.writer.enqueue(packet, None, None).await?
                                }
                                event => outputs.push(event),
                            }
                        }
                        outputs
                    }
                    Err(error) => {
                        let outputs = self.session.clipboard_file_contents(request.id, None)?;
                        self.clipboard.progress.remove(&(false, request.offer_id));
                        notify_rejection(
                            error,
                            Some(request.offer_id),
                            self.events,
                            &mut self.last_rejection,
                        )
                        .await?;
                        outputs
                    }
                }
            }
            Some(Err(_)) => {
                self.clipboard.files.cancel();
                notify_rejection(
                    RdpError::FileUnavailable,
                    None,
                    self.events,
                    &mut self.last_rejection,
                )
                .await?;
                self.session.cancel_clipboard_files()?
            }
            None => return Ok(Step::Skip),
        };
        Ok(Step::Outputs(outputs))
    }
    pub(super) async fn download_completed(
        &mut self,
        value: Option<DownloadCompleted>,
    ) -> Result<Step> {
        let Some(completed) = value else {
            return Ok(Step::Skip);
        };
        let offer_id = completed.offer_id;
        if self
            .clipboard
            .remote_files
            .as_ref()
            .is_none_or(|offer| offer.id != offer_id)
        {
            return Ok(Step::Skip);
        }
        let result = if self.media.locked.load(Ordering::Acquire) {
            Err(RdpError::FileCancelled)
        } else if self
            .clipboard
            .download_deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            Err(RdpError::Timeout)
        } else {
            completed.result
        };
        let outputs = match result {
            Ok(DownloadNext::Requests(requests)) => {
                self.clipboard.download_deadline = Some(Instant::now() + self.duration);
                self.clipboard.progress.insert(
                    (true, offer_id),
                    RdpEvent::RemoteFilesProgress {
                        offer_id,
                        bytes_received: completed.bytes_received,
                        total_bytes: completed.total_bytes,
                    },
                );
                self.clipboard
                    .progress_deadline
                    .get_or_insert_with(|| Instant::now() + Duration::from_millis(100));
                let mut outputs = Vec::new();
                for (index, offset, length) in requests {
                    match self
                        .session
                        .request_clipboard_file(offer_id, index, offset, length)
                    {
                        Ok(events) => outputs.extend(events),
                        Err(error) => {
                            return Ok(Step::Outputs(self.fail_remote_files(error.into()).await?));
                        }
                    }
                }
                outputs
            }
            Ok(DownloadNext::Ready { directory, paths }) => {
                self.clipboard.remote_files = None;
                self.clipboard.download_deadline = None;
                self.clipboard.progress.remove(&(true, offer_id));
                self.events
                    .send(RdpEvent::RemoteFilesReady {
                        offer_id,
                        directory,
                        paths,
                    })
                    .await
                    .map_err(|_| RdpError::Disconnected)?;
                self.session.cancel_remote_files(offer_id)?
            }
            Err(error) => self.fail_remote_files(error).await?,
        };
        Ok(Step::Outputs(outputs))
    }

    pub(super) async fn fail_remote_files(&mut self, error: RdpError) -> Result<Vec<Event>> {
        self.clipboard.downloads.cancel();
        self.clipboard.download_deadline = None;
        let Some(offer) = self.clipboard.remote_files.take() else {
            return Ok(Vec::new());
        };
        let offer_id = offer.id;
        if let Some(read) = offer.read {
            let _ = read.reply.send(Err(error.clone()));
        }
        self.clipboard.progress.remove(&(true, offer_id));
        self.events
            .send(RdpEvent::RemoteFilesFailed { offer_id, error })
            .await
            .map_err(|_| RdpError::Disconnected)?;
        Ok(self.session.cancel_remote_files(offer_id)?)
    }

    pub(super) fn read_remote_file(&mut self, read: RemoteFileRead) -> Step {
        let Some(offer) = &mut self.clipboard.remote_files else {
            return Step::Skip;
        };
        if read.reply.is_closed() || self.media.locked.load(Ordering::Acquire) {
            return Step::Skip;
        }
        let mut length = read.length;
        if let Some(ahead) = offer.ahead.take()
            && (ahead.index, ahead.next) == (read.index, read.offset)
            && let Some(file) = offer.files.get(read.index as usize)
            && let Some(left) = file.size.checked_sub(read.offset)
            && u64::from(length) <= left
        {
            if !ahead.remaining.is_empty() {
                offer.ahead = ahead.reply(read);
                return Step::Skip;
            }
            // Grow only after the previous range was consumed at a steady
            // block size. Never throttle a larger explicit request.
            if ahead.block == read.length {
                let window = (ahead.fetched * 2).min(downloads::CHUNK_BYTES);
                length = length.max(left.min(u64::from(window)) as u32);
            }
        }
        match self
            .session
            .request_clipboard_file(offer.id, read.index, read.offset, length)
        {
            Ok(outputs) => {
                offer.read = Some(read);
                self.clipboard.download_deadline = Some(Instant::now() + self.duration);
                Step::Outputs(outputs)
            }
            Err(error) => {
                let _ = read.reply.send(Err(error.into()));
                Step::Skip
            }
        }
    }
    pub(super) async fn publish_progress(&mut self) -> Result<Step> {
        // Coalesce byte counters and reserve UI capacity for clipboard
        // handshakes. Retry the last update even when no more bytes arrive.
        while self.events.capacity() > 8 {
            let Some((offer_id, event)) = self.clipboard.progress.pop_first() else {
                break;
            };
            match self.events.try_send(event) {
                Ok(()) => {}
                Err(mpsc::error::TrySendError::Full(event)) => {
                    self.clipboard.progress.insert(offer_id, event);
                    break;
                }
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    return Err(RdpError::Disconnected);
                }
            }
        }
        self.clipboard.progress_deadline = (!self.clipboard.progress.is_empty())
            .then(|| Instant::now() + Duration::from_millis(100));
        Ok(Step::Skip)
    }
    pub(super) async fn clipboard_timeout(&mut self) -> Result<Step> {
        self.clipboard.files.cancel_preparation();
        if self
            .clipboard
            .request
            .as_ref()
            .is_some_and(ClipboardRequest::paste_cancelled)
        {
            return Ok(Step::Skip);
        }
        if let Some(request) = self.clipboard.request.take() {
            notify_rejection(
                RdpError::ClipboardUnavailable,
                Some(request.revision),
                self.events,
                &mut self.last_rejection,
            )
            .await?;
        }
        Ok(Step::Skip)
    }
    pub(super) async fn clipboard_output(
        &mut self,
        event: Event,
        outputs: &mut std::collections::VecDeque<Event>,
    ) -> Result<()> {
        match event {
            Event::ClipboardFileRequest(request) => {
                if let Some(event) = self.clipboard.files.request(request) {
                    self.queue_upload_progress(request.offer_id, event);
                } else {
                    outputs.extend(self.session.clipboard_file_contents(request.id, None)?);
                }
            }
            Event::ClipboardFilesReleased { offer_id } => {
                if let Some(event) = self.clipboard.files.release(offer_id) {
                    self.clipboard.progress.remove(&(false, offer_id));
                    self.events
                        .send(event)
                        .await
                        .map_err(|_| RdpError::Disconnected)?;
                }
            }
            Event::ClipboardFiles {
                offer_id,
                files: offered,
            } => {
                let total_bytes = match downloads::validate_metadata(&offered) {
                    Ok(total) => total,
                    Err(error) => {
                        self.events
                            .send(RdpEvent::RemoteFilesFailed { offer_id, error })
                            .await
                            .map_err(|_| RdpError::Disconnected)?;
                        outputs.extend(self.session.cancel_remote_files(offer_id)?);
                        return Ok(());
                    }
                };
                let files: Arc<[_]> = offered.into();
                let (requests, reads) = mpsc::channel(1);
                self.clipboard.remote_files = Some(RemoteOffer {
                    id: offer_id,
                    files: files.clone(),
                    requests: reads,
                    read: None,
                    ahead: None,
                });
                self.events
                    .send(RdpEvent::RemoteFilesAvailable {
                        revision: self.clipboard.revision,
                        offer_id,
                        files,
                        total_bytes,
                        reader: RdpRemoteFileReader { requests },
                    })
                    .await
                    .map_err(|_| RdpError::Disconnected)?;
            }
            Event::ClipboardFileContents { request, data } => {
                let Some(offer) = self
                    .clipboard
                    .remote_files
                    .as_mut()
                    .filter(|offer| offer.id == request.offer_id)
                else {
                    return Ok(());
                };
                if offer.read.is_none()
                    && self.clipboard.downloads.active_offer() != Some(request.offer_id)
                {
                    return Ok(());
                }
                let result = if self.media.locked.load(Ordering::Acquire) {
                    Err(RdpError::FileCancelled)
                } else if self
                    .clipboard
                    .download_deadline
                    .is_some_and(|deadline| Instant::now() >= deadline)
                {
                    Err(RdpError::FileRangeTimeout {
                        offset: request.offset,
                    })
                } else {
                    data.ok_or(RdpError::FileRangeRejected {
                        offset: request.offset,
                    })
                };
                match result {
                    Ok(data) => {
                        if let Some(read) = offer.read.take() {
                            self.clipboard.download_deadline = None;
                            offer.ahead = ReadAhead {
                                index: read.index,
                                next: read.offset,
                                block: read.length,
                                fetched: data.len() as u32,
                                remaining: data.into(),
                            }
                            .reply(read);
                        } else if let Err(error) = self.clipboard.downloads.accept(request, data) {
                            outputs.extend(self.fail_remote_files(error).await?);
                        } else {
                            self.clipboard.download_deadline = Some(Instant::now() + self.duration);
                        }
                    }
                    Err(error) => outputs.extend(self.fail_remote_files(error).await?),
                }
            }
            Event::ClipboardRemoteFilesCancelled { offer_id } => {
                if self
                    .clipboard
                    .remote_files
                    .as_ref()
                    .is_some_and(|offer| offer.id == offer_id)
                {
                    self.clipboard.remote_files = None;
                    self.clipboard.downloads.cancel();
                    self.clipboard.download_deadline = None;
                    self.clipboard.progress.remove(&(true, offer_id));
                    self.events
                        .send(RdpEvent::RemoteFilesCancelled { offer_id })
                        .await
                        .map_err(|_| RdpError::Disconnected)?;
                }
            }
            Event::ClipboardOffer => self
                .events
                .send(RdpEvent::Clipboard {
                    revision: self.clipboard.revision,
                    event: RdpClipboardEvent::Offer,
                })
                .await
                .map_err(|_| RdpError::Disconnected)?,
            Event::ClipboardText(text) => self
                .events
                .send(RdpEvent::Clipboard {
                    revision: self.clipboard.revision,
                    event: RdpClipboardEvent::Text(text),
                })
                .await
                .map_err(|_| RdpError::Disconnected)?,
            Event::ClipboardContent(content) => self
                .events
                .send(RdpEvent::Clipboard {
                    revision: self.clipboard.revision,
                    event: RdpClipboardEvent::Content(content),
                })
                .await
                .map_err(|_| RdpError::Disconnected)?,
            Event::ClipboardUnavailable => self
                .events
                .send(RdpEvent::Clipboard {
                    revision: self.clipboard.revision,
                    event: RdpClipboardEvent::Unavailable,
                })
                .await
                .map_err(|_| RdpError::Disconnected)?,
            Event::ClipboardPublished => {
                let Some(request) = self.clipboard.take_publication() else {
                    return Ok(());
                };
                if Instant::now() >= request.deadline
                    || (request.paste.is_some() && !self.session.clipboard_ready())
                {
                    notify_rejection(
                        RdpError::ClipboardUnavailable,
                        Some(request.revision),
                        self.events,
                        &mut self.last_rejection,
                    )
                    .await?;
                } else {
                    self.last_rejection = None;
                    if let Some(paste) = request.paste {
                        self.send_paste(paste, request.revision).await?;
                    } else {
                        self.events
                            .send(RdpEvent::Clipboard {
                                revision: request.revision,
                                event: RdpClipboardEvent::Published,
                            })
                            .await
                            .map_err(|_| RdpError::Disconnected)?;
                    }
                }
            }
            Event::ClipboardPublishRejected => {
                if let Some(request) = self.clipboard.take_publication() {
                    notify_rejection(
                        RdpError::ClipboardUnavailable,
                        Some(request.revision),
                        self.events,
                        &mut self.last_rejection,
                    )
                    .await?;
                }
            }
            _ => return Err(RdpError::Protocol("unexpected clipboard event")),
        }
        Ok(())
    }
}

//! Drive bounded rounds of protocol and file I/O off the terminal's async executor.
use super::{
    CANCEL_BYTES, Direction, Event, IO_TIMEOUT, Outcome, OutcomeKind, Progress, Request, Selection,
    files::{Downloads, Uploads},
    protocol::{Action, Offer, Protocol},
};
use crate::i18n::{messages as key, tr};
use anyhow::{Context as _, Result, anyhow, bail, ensure};
use std::{path::PathBuf, time::Duration};
use tokio::{
    sync::{mpsc, watch},
    time::Instant,
};
use tokio_util::sync::CancellationToken;

const RETRY_INTERVAL: Duration = Duration::from_secs(10);
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);
const RATE_INTERVAL: Duration = Duration::from_secs(1);
const ROUND_BYTES: usize = 32 * 1024;

enum Storage {
    Upload {
        sources: Uploads,
        sent: Vec<PathBuf>,
        confirmed_bytes: u64,
    },
    Download(Downloads),
}

struct Batch {
    protocol: Protocol,
    storage: Storage,
    progress: Progress,
    payload_bytes: u64,
    skipped_files: Vec<String>,
}

enum Next {
    Continue,
    Wait,
    End,
    PeerCancelled,
}

struct Round {
    output: Vec<u8>,
    next: Next,
}

impl Batch {
    fn new(selection: Selection) -> Result<Self> {
        let (protocol, storage, progress) = match selection {
            Selection::UploadFiles(paths) => {
                let sources = Uploads::new(paths)?;
                let offers = (0..sources.len())
                    .map(|index| {
                        let (name, size, modified) = sources.info(index)?;
                        Ok(Offer {
                            name: name.to_vec(),
                            size,
                            modified,
                        })
                    })
                    .collect::<Result<Vec<_>>>()?;
                let progress = Progress {
                    total_files: Some(sources.len()),
                    total_bytes: Some(sources.total()),
                    current_file: Some(String::from_utf8_lossy(sources.info(0)?.0).into_owned()),
                    ..Progress::new(Direction::Upload)
                };
                (
                    Protocol::upload(offers),
                    Storage::Upload {
                        sources,
                        sent: Vec::new(),
                        confirmed_bytes: 0,
                    },
                    progress,
                )
            }
            Selection::DownloadDirectory(dir) => (
                Protocol::download(),
                Storage::Download(Downloads::new(dir)?),
                Progress::new(Direction::Download),
            ),
        };
        Ok(Self {
            protocol,
            storage,
            progress,
            payload_bytes: 0,
            skipped_files: Vec::new(),
        })
    }

    fn advance(&mut self, input: &mut &[u8], cancel: &CancellationToken) -> Result<Round> {
        let mut output = Vec::new();
        let mut work = 0;
        let next = loop {
            ensure!(
                !cancel.is_cancelled(),
                "{}",
                tr(key::CONNECTIONS_ZMODEM_CANCELLED)
            );
            if work >= ROUND_BYTES || output.len() >= ROUND_BYTES {
                break Next::Continue;
            }
            match self.protocol.step(input)? {
                Action::Write(bytes) => output.extend(bytes),
                Action::Wait => break Next::Wait,
                Action::PeerCancelled => break Next::PeerCancelled,
                Action::Finished => break Next::End,
                action => work += self.file_action(action)?,
            }
        };
        Ok(Round { output, next })
    }

    fn file_action(&mut self, action: Action) -> Result<usize> {
        match (action, &mut self.storage) {
            (
                Action::Read { index, offset, len },
                Storage::Upload {
                    sources,
                    confirmed_bytes,
                    ..
                },
            ) => {
                let mut data = vec![0; len];
                let mut filled = 0;
                while filled < len {
                    let at = offset
                        .checked_add(u32::try_from(filled)?)
                        .context("ZMODEM file offset overflow")?;
                    let count = sources.read(index, at, &mut data[filled..])?;
                    ensure!(
                        count > 0,
                        "{}",
                        tr(key::CONNECTIONS_THE_LOCAL_FILE_SHRANK_DURING_UPLOAD)
                    );
                    filled += count;
                }
                if self.protocol.provide(&data)? {
                    self.payload_bytes += len as u64;
                    self.progress.bytes_transferred = self
                        .progress
                        .bytes_transferred
                        .max(*confirmed_bytes + u64::from(offset) + len as u64);
                }
                Ok(len)
            }
            (
                action @ (Action::Sent { index } | Action::Skipped { index }),
                Storage::Upload {
                    sources,
                    sent,
                    confirmed_bytes,
                    ..
                },
            ) => {
                let (name, size, _) = sources.info(index)?;
                let size = u64::from(size);
                if matches!(action, Action::Sent { .. }) {
                    *confirmed_bytes += size;
                    sent.push(sources.path(index)?.to_owned());
                    self.progress.files_completed = sent.len();
                } else {
                    self.skipped_files
                        .push(String::from_utf8_lossy(name).into_owned());
                    self.progress.files_skipped = self.skipped_files.len();
                    self.progress.total_bytes = self.progress.total_bytes.map(|total| total - size);
                }
                self.progress.bytes_transferred = *confirmed_bytes;
                if index + 1 < sources.len() {
                    self.progress.current_file =
                        Some(String::from_utf8_lossy(sources.info(index + 1)?.0).into_owned());
                }
                Ok(1)
            }
            (
                Action::BeginFile {
                    name,
                    size,
                    modified,
                },
                Storage::Download(dir),
            ) => {
                let accepted = dir.begin(&name, size, modified)?;
                self.progress.current_file = Some(String::from_utf8_lossy(&name).into_owned());
                if !accepted {
                    self.protocol.skip_download()?;
                    self.skipped_files
                        .push(String::from_utf8_lossy(&name).into_owned());
                    self.progress.files_skipped = self.skipped_files.len();
                }
                Ok(1)
            }
            (Action::Save(bytes), Storage::Download(dir)) => {
                dir.write(&bytes)?;
                self.progress.bytes_transferred += bytes.len() as u64;
                self.payload_bytes += bytes.len() as u64;
                Ok(bytes.len())
            }
            (Action::EndFile, Storage::Download(dir)) => {
                dir.finish()?;
                self.progress.files_completed += 1;
                Ok(1)
            }
            _ => bail!(
                "{}",
                tr(key::CONNECTIONS_THE_SELECTED_FILES_DO_NOT_MATCH_THE_ZMODEM_TRANSFER_DIRECTION)
            ),
        }
    }

    fn finish(&mut self, cancel: &CancellationToken) -> Result<()> {
        if let Storage::Download(dir) = &mut self.storage
            && (self.progress.files_completed != 0 || self.progress.files_skipped == 0)
        {
            dir.publish(cancel)?;
        }
        Ok(())
    }

    fn saved(&self) -> &[PathBuf] {
        match &self.storage {
            Storage::Upload { sent, .. } => sent,
            Storage::Download(dir) => dir.published(),
        }
    }
}

struct Worker {
    input: mpsc::Receiver<Vec<u8>>,
    events: mpsc::Sender<Event>,
    cancel: CancellationToken,
    // The remaining bytes are terminal output only after a confirmed close.
    tail: Option<Vec<u8>>,
    files: Vec<PathBuf>,
    skipped_files: Vec<String>,
    peer_cancelled: bool,
}

struct ProgressReports {
    last: Option<(Instant, Progress)>,
    sampled_at: Instant,
    sampled_bytes: u64,
}

impl ProgressReports {
    fn new(now: Instant) -> Self {
        Self {
            last: None,
            sampled_at: now,
            sampled_bytes: 0,
        }
    }

    fn update(
        &mut self,
        progress: &mut Progress,
        payload_bytes: u64,
        now: Instant,
        force: bool,
    ) -> Option<Progress> {
        let elapsed = now - self.sampled_at;
        if elapsed >= RATE_INTERVAL {
            let bytes = payload_bytes - self.sampled_bytes;
            let rate = (bytes as f64 / elapsed.as_secs_f64()) as u64;
            progress.bytes_per_second = (rate > 0).then_some(rate);
            self.sampled_at = now;
            self.sampled_bytes = payload_bytes;
        }
        if self
            .last
            .as_ref()
            .is_some_and(|(at, last)| last == progress || (!force && now - *at < PROGRESS_INTERVAL))
        {
            return None;
        }
        self.last = Some((now, progress.clone()));
        Some(progress.clone())
    }

    /// A peer can pause immediately after a file offer or data packet. Publish the
    /// pending update and expire stale throughput even when no more bytes arrive.
    fn next_update(&self, progress: &Progress, payload_bytes: u64) -> Option<Instant> {
        if let Some((at, last)) = &self.last
            && last != progress
        {
            return Some(*at + PROGRESS_INTERVAL);
        }
        (payload_bytes != self.sampled_bytes || progress.bytes_per_second.is_some())
            .then_some(self.sampled_at + RATE_INTERVAL)
    }
}

struct Exchange {
    input: Vec<u8>,
    consumed: usize,
    retry_at: Instant,
    reports: ProgressReports,
}

impl Worker {
    async fn send(&self, event: Event) -> Result<()> {
        tokio::select! {
            biased;
            _ = self.cancel.cancelled() => bail!("{}",tr(key::CONNECTIONS_ZMODEM_CANCELLED)),
            result = tokio::time::timeout(IO_TIMEOUT, self.events.send(event)) => {
                result.context(tr(key::CONNECTIONS_ZMODEM_OUTPUT_TIMED_OUT))?.map_err(|_| anyhow!(tr(key::CONNECTIONS_THE_ZMODEM_EVENT_CHANNEL_IS_CLOSED)))
            }
        }
    }

    async fn exchange(
        &mut self,
        exchange: &mut Exchange,
        batch: &mut Batch,
        round: Round,
        prior_bytes: u64,
    ) -> Result<bool> {
        if !round.output.is_empty() || prior_bytes != batch.progress.bytes_transferred {
            exchange.retry_at = Instant::now() + RETRY_INTERVAL;
        }
        if !round.output.is_empty() {
            self.send(Event::Write(round.output)).await?;
        }
        if let Some(progress) = exchange.reports.update(
            &mut batch.progress,
            batch.payload_bytes,
            Instant::now(),
            matches!(round.next, Next::End | Next::PeerCancelled),
        ) {
            self.send(Event::Progress(progress)).await?;
        }
        match round.next {
            Next::End => {
                self.tail = Some(exchange.input.split_off(exchange.consumed));
                return Ok(true);
            }
            Next::PeerCancelled => {
                self.peer_cancelled = true;
                self.tail = Some(exchange.input.split_off(exchange.consumed));
                bail!("{}", tr(key::CONNECTIONS_ZMODEM_CANCELLED));
            }
            Next::Continue => {
                if exchange.consumed == exchange.input.len()
                    && let Ok(incoming) = self.input.try_recv()
                {
                    exchange.input = incoming;
                    exchange.consumed = 0;
                }
            }
            Next::Wait => {
                let update = exchange
                    .reports
                    .next_update(&batch.progress, batch.payload_bytes);
                tokio::select! {
                    biased;
                    _ = self.cancel.cancelled() => bail!("{}", tr(key::CONNECTIONS_ZMODEM_CANCELLED)),
                    _ = tokio::time::sleep_until(exchange.retry_at) => {
                        batch.protocol.timeout()?;
                        exchange.retry_at = Instant::now() + RETRY_INTERVAL;
                    }
                    incoming = self.input.recv() => {
                        let incoming = incoming.context(tr(key::CONNECTIONS_THE_ZMODEM_RECEIVE_CHANNEL_IS_CLOSED))?;
                        if exchange.consumed == exchange.input.len() {
                            exchange.input = incoming;
                        } else {
                            exchange.input.drain(..exchange.consumed);
                            exchange.input.extend(incoming);
                        }
                        exchange.consumed = 0;
                    }
                    _ = tokio::time::sleep_until(update.unwrap_or(exchange.retry_at)), if update.is_some() => {}
                }
            }
        }
        Ok(false)
    }

    async fn transfer(&mut self, request: Request, selection: Selection) -> Result<()> {
        let mut batch = tokio::task::spawn_blocking(move || Batch::new(selection)).await??;
        let now = Instant::now();
        let mut exchange = Exchange {
            input: request.initial,
            consumed: 0,
            reports: ProgressReports::new(now),
            retry_at: now + RETRY_INTERVAL,
        };
        let result = loop {
            let prior_bytes = batch.progress.bytes_transferred;
            let cancel = self.cancel.clone();
            let (next_batch, next_exchange, result) = tokio::task::spawn_blocking(move || {
                let mut input = &exchange.input[exchange.consumed..];
                let result = batch.advance(&mut input, &cancel);
                exchange.consumed = exchange.input.len() - input.len();
                (batch, exchange, result)
            })
            .await?;
            batch = next_batch;
            exchange = next_exchange;
            let step = match result {
                Ok(round) => {
                    self.exchange(&mut exchange, &mut batch, round, prior_bytes)
                        .await
                }
                Err(error) => Err(error),
            };
            match step {
                Ok(false) => continue,
                done => break done,
            }
        };
        let cancel = self.cancel.clone();
        let (result, files, skipped, mut progress) = tokio::task::spawn_blocking(move || {
            let result = result.and_then(|_| batch.finish(&cancel));
            (
                result,
                batch.saved().to_vec(),
                batch.skipped_files,
                batch.progress,
            )
        })
        .await?;
        self.files = files;
        self.skipped_files = skipped;
        if result.is_err() {
            progress.files_completed = self.files.len();
            let _ = self.events.send(Event::Progress(progress)).await;
        }
        result
    }

    async fn finish(mut self, result: Result<()>, done: watch::Sender<Option<bool>>) {
        self.input.close();
        let terminal = self.tail.is_some();
        let cancelled = self.cancel.is_cancelled() || self.peer_cancelled;
        if let Some(tail) = self.tail.take() {
            if !tail.is_empty() {
                let _ = self.events.send(Event::Terminal(tail)).await;
            }
            while let Some(bytes) = self.input.recv().await {
                if self.events.send(Event::Terminal(bytes)).await.is_err() {
                    break;
                }
            }
        } else {
            let _ = self.events.send(Event::Write(CANCEL_BYTES.to_vec())).await;
        }
        let (kind, message) = match result {
            Ok(()) if self.skipped_files.is_empty() => (
                OutcomeKind::Completed,
                crate::trf!(
                    key::TERMINAL_ZMODEM_COMPLETED_FILES,
                    count = self.files.len()
                ),
            ),
            Ok(()) => (
                OutcomeKind::CompletedWithSkips,
                crate::trf!(
                    key::CONNECTIONS_ZMODEM_FILES_SKIPPED,
                    count = self.skipped_files.len()
                ),
            ),
            Err(error) => {
                let (kind, mut message) = if cancelled {
                    (OutcomeKind::Cancelled, tr(key::CONNECTIONS_ZMODEM_CANCELLED_UNFINISHED_TEMPORARY_FILES_WERE_CLEANED_UP).to_owned())
                } else {
                    (
                        OutcomeKind::Failed,
                        format!("{error:#}")
                            .chars()
                            .filter(|ch| !ch.is_control())
                            .take(1024)
                            .collect(),
                    )
                };
                if !self.files.is_empty() {
                    message.push_str(&crate::trf!(
                        key::TERMINAL_COMPLETED_FILES_RETAINED,
                        count = self.files.len()
                    ));
                }
                (kind, message)
            }
        };
        let _ = self
            .events
            .send(Event::Finished(Outcome {
                kind,
                message,
                files: self.files,
                skipped_files: self.skipped_files,
            }))
            .await;
        done.send_replace(Some(terminal));
    }
}

pub(super) async fn run(
    request: Request,
    selection: Selection,
    input: mpsc::Receiver<Vec<u8>>,
    events: mpsc::Sender<Event>,
    done: watch::Sender<Option<bool>>,
    cancel: CancellationToken,
) {
    let mut worker = Worker {
        input,
        events,
        cancel,
        tail: None,
        files: Vec::new(),
        skipped_files: Vec::new(),
        peer_cancelled: false,
    };
    let result = worker.transfer(request, selection).await;
    worker.finish(result, done).await;
}

#[cfg(test)]
mod tests {
    use super::super::{
        protocol::{ZRINIT, ZRPOS},
        wire::{Encoding, encode_header},
    };
    use super::*;

    #[test]
    fn retransmitting_payload_does_not_move_the_file_progress_backwards_or_count_it_twice() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("file.bin");
        std::fs::write(&source, [0; 4096]).unwrap();
        let mut batch = Batch::new(Selection::UploadFiles(vec![source])).unwrap();
        for (kind, position, logical_bytes, payload_bytes) in [
            (ZRINIT, 2048, 0, 0),
            (ZRPOS, 0, 2048, 2048),
            (ZRPOS, 0, 2048, 3072),
        ] {
            let header = encode_header(kind, position, Encoding::Hex, false);
            batch
                .advance(&mut header.as_slice(), &CancellationToken::new())
                .unwrap();
            assert_eq!(batch.progress.bytes_transferred, logical_bytes);
            assert_eq!(batch.payload_bytes, payload_bytes);
        }
    }

    #[test]
    fn paused_transfers_deliver_the_pending_update_and_clear_the_rate_without_polling() {
        let start = Instant::now();
        let mut reports = ProgressReports::new(start);
        let mut progress = Progress::new(Direction::Download);
        assert!(reports.update(&mut progress, 0, start, false).is_some());
        progress.current_file = Some("file.bin".into());
        progress.bytes_transferred = 1024;
        assert!(reports.update(&mut progress, 1024, start, false).is_none());
        let report_at = reports.next_update(&progress, 1024).unwrap();
        assert_eq!(report_at, start + PROGRESS_INTERVAL);
        let report = reports
            .update(&mut progress, 1024, report_at, false)
            .unwrap();
        assert_eq!(report.current_file.as_deref(), Some("file.bin"));
        assert_eq!(report.bytes_per_second, None);
        let sample_at = reports.next_update(&progress, 1024).unwrap();
        assert_eq!(sample_at, start + RATE_INTERVAL);
        assert_eq!(
            reports
                .update(&mut progress, 1024, sample_at, false)
                .unwrap()
                .bytes_per_second,
            Some(1024)
        );
        let idle_at = reports.next_update(&progress, 1024).unwrap();
        assert_eq!(
            reports
                .update(&mut progress, 1024, idle_at, false)
                .unwrap()
                .bytes_per_second,
            None
        );
        assert_eq!(reports.next_update(&progress, 1024), None);
    }
}

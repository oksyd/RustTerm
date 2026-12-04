//! ZMODEM autostart and native batch transfer over the active terminal byte stream.
mod files;
#[cfg(test)]
mod interop;
mod protocol;
mod session;
mod wire;
mod worker;
pub(super) use session::Transfer;
pub use session::{ZmodemPhase, ZmodemStatus};

use crate::i18n::messages as i18n_key;
use anyhow::{Result, bail};
use std::{path::PathBuf, time::Duration};
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

const HEX_PREFIX: &[u8] = b"**\x18B";
const HEADER_LEN: usize = 20;
const QUEUE_CAPACITY: usize = 16;
const CHUNK_BYTES: usize = 64 * 1024;
const IO_TIMEOUT: Duration = Duration::from_secs(2);
const CANCEL_BYTES: &[u8] = b"\x18\x18\x18\x18\x18\x18\x18\x18\x08\x08\x08\x08\x08\x08\x08\x08";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Download,
    Upload,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub direction: Direction,
    /// The complete validated header and all following bytes from the same read.
    pub initial: Vec<u8>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Detection {
    pub visible: Vec<u8>,
    pub request: Option<Request>,
}

#[derive(Debug, Default)]
pub struct Detector {
    pending: Vec<u8>,
}

impl Detector {
    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    /// A full ZHEX prefix is present, but its CRC-checked header is incomplete.
    /// Give these candidates more time than an ordinary trailing '*' to arrive.
    pub fn pending_header(&self) -> bool {
        self.pending.starts_with(HEX_PREFIX)
    }

    pub fn feed(&mut self, bytes: &[u8]) -> Detection {
        self.pending.extend_from_slice(bytes);
        let mut offset = 0;
        while let Some(relative) = find_prefix(&self.pending[offset..]) {
            let start = offset + relative;
            if self.pending.len() - start < HEADER_LEN {
                let visible = self.pending.drain(..start).collect();
                return Detection {
                    visible,
                    request: None,
                };
            }
            let direction = match hex_header(&self.pending[start..]) {
                Some(0) => Some(Direction::Download),
                Some(1) => Some(Direction::Upload),
                _ => None,
            };
            if let Some(direction) = direction {
                let initial = self.pending.split_off(start);
                let visible = std::mem::take(&mut self.pending);
                return Detection {
                    visible,
                    request: Some(Request { direction, initial }),
                };
            }
            offset = start + 1;
        }
        let keep = prefix_suffix_len(&self.pending);
        let visible = self.pending.drain(..self.pending.len() - keep).collect();
        Detection {
            visible,
            request: None,
        }
    }

    pub fn flush(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.pending)
    }
}

fn find_prefix(bytes: &[u8]) -> Option<usize> {
    bytes
        .windows(HEX_PREFIX.len())
        .position(|window| window == HEX_PREFIX)
}

fn prefix_suffix_len(bytes: &[u8]) -> usize {
    (1..HEX_PREFIX.len())
        .rev()
        .find(|&len| bytes.ends_with(&HEX_PREFIX[..len]))
        .unwrap_or(0)
}

fn hex_header(bytes: &[u8]) -> Option<u8> {
    if bytes.len() < HEADER_LEN
        || !bytes.starts_with(HEX_PREFIX)
        || bytes[18] & 0x7f != b'\r'
        || bytes[19] & 0x7f != b'\n'
    {
        return None;
    }
    let mut decoded = [0_u8; 7];
    for (index, pair) in bytes[4..18].as_chunks::<2>().0.iter().enumerate() {
        decoded[index] = hex_digit(pair[0])? << 4 | hex_digit(pair[1])?;
    }
    let expected = u16::from_be_bytes([decoded[5], decoded[6]]);
    (wire::crc16(&decoded[..5]) == expected).then_some(decoded[0])
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Selection {
    DownloadDirectory(PathBuf),
    UploadFiles(Vec<PathBuf>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Progress {
    pub direction: Direction,
    /// File progress across the batch. Replayed upload offsets are counted once.
    pub bytes_transferred: u64,
    /// Planned upload bytes, excluding skipped files. Download batch size is unknown.
    pub total_bytes: Option<u64>,
    pub files_completed: usize,
    pub files_skipped: usize,
    pub total_files: Option<usize>,
    /// Basename of the active or most recently processed file.
    pub current_file: Option<String>,
    /// Recent payload throughput, excluding framing and checksum reads.
    pub bytes_per_second: Option<u64>,
}

impl Progress {
    pub fn new(direction: Direction) -> Self {
        Self {
            direction,
            bytes_transferred: 0,
            total_bytes: None,
            files_completed: 0,
            files_skipped: 0,
            total_files: None,
            current_file: None,
            bytes_per_second: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutcomeKind {
    Completed,
    CompletedWithSkips,
    Cancelled,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    pub kind: OutcomeKind,
    pub message: String,
    /// Published downloads or peer-confirmed uploads, including partial batches.
    pub files: Vec<PathBuf>,
    /// Offered basenames skipped by the receiver, in batch order.
    pub skipped_files: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Write(Vec<u8>),
    /// Ordinary terminal output after the final protocol boundary.
    Terminal(Vec<u8>),
    Progress(Progress),
    Finished(Outcome),
}

#[derive(Debug)]
pub struct FeedError {
    /// The suffix that was not accepted by the transfer worker.
    pub bytes: Vec<u8>,
    /// True only after the final protocol boundary was validated. The actor can
    /// render this suffix directly; false means it must suppress protocol data.
    pub terminal: bool,
    pub message: String,
}

impl std::fmt::Display for FeedError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.message.fmt(formatter)
    }
}

impl std::error::Error for FeedError {}

struct Engine {
    input: mpsc::Sender<Vec<u8>>,
    // Sent after all accepted input and the final outcome have reached the actor.
    ended: watch::Receiver<Option<bool>>,
    cancel: CancellationToken,
}

impl Engine {
    #[cfg(test)]
    fn finalized_fixture(handshake_complete: bool) -> Self {
        let (input, _) = mpsc::channel(1);
        let (_, ended) = watch::channel(Some(handshake_complete));
        Self {
            input,
            ended,
            cancel: CancellationToken::new(),
        }
    }

    fn start(
        request: Request,
        selection: Selection,
        events: mpsc::Sender<Event>,
        cancel: CancellationToken,
    ) -> Result<Self> {
        if !matches!(
            (&request.direction, &selection),
            (Direction::Download, Selection::DownloadDirectory(_))
                | (Direction::Upload, Selection::UploadFiles(_))
        ) {
            bail!(crate::i18n::tr(
                i18n_key::CONNECTIONS_THE_SELECTED_FILES_DO_NOT_MATCH_THE_ZMODEM_TRANSFER_DIRECTION
            ));
        }
        let (input, receive) = mpsc::channel(QUEUE_CAPACITY);
        let (done, ended) = watch::channel(None);
        let cancel = cancel.child_token();
        tokio::spawn(worker::run(
            request,
            selection,
            receive,
            events,
            done,
            cancel.clone(),
        ));
        Ok(Self {
            input,
            ended,
            cancel,
        })
    }

    async fn feed(&self, bytes: Vec<u8>) -> std::result::Result<(), FeedError> {
        for (index, chunk) in bytes.chunks(CHUNK_BYTES).enumerate() {
            let result = tokio::time::timeout(IO_TIMEOUT, self.input.send(chunk.to_vec())).await;
            if matches!(result, Ok(Ok(()))) {
                continue;
            }
            let (terminal, message) = if result.is_err() {
                (false, i18n_key::CONNECTIONS_ZMODEM_INPUT_TIMED_OUT)
            } else {
                let mut ended = self.ended.clone();
                let terminal = ended
                    .wait_for(Option::is_some)
                    .await
                    .ok()
                    .and_then(|flag| *flag)
                    .unwrap_or(false);
                (terminal, i18n_key::CONNECTIONS_ZMODEM_HAS_ENDED)
            };
            return Err(FeedError {
                bytes: bytes[index * CHUNK_BYTES..].to_vec(),
                terminal,
                message: crate::i18n::tr(message).into(),
            });
        }
        Ok(())
    }

    fn cancel(&self) {
        self.cancel.cancel();
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(kind: u8, flags: u8) -> Vec<u8> {
        let data = [kind, 0, 0, 0, flags];
        let mut result = HEX_PREFIX.to_vec();
        for byte in data {
            result.extend_from_slice(format!("{byte:02x}").as_bytes());
        }
        result.extend_from_slice(format!("{:04x}\r\n", wire::crc16(&data)).as_bytes());
        result
    }

    #[test]
    fn zmodem_detects_crc_checked_headers_at_every_chunk_boundary() {
        // Captured from Ubuntu's unmodified lrzsz 0.12.21rc rz helper.
        let handshake = b"**\x18B0100000063f694\r\x8a\x11";
        for split in 0..=handshake.len() {
            let mut detector = Detector::default();
            let first = detector.feed(&handshake[..split]);
            let second = detector.feed(&handshake[split..]);
            let request = first.request.or(second.request).expect("valid autostart");
            assert_eq!(request.direction, Direction::Upload);
            assert!(first.visible.is_empty());
            if split < HEADER_LEN {
                assert_eq!(request.initial, handshake);
            }
        }
    }

    #[test]
    fn zmodem_rejects_bad_crc_and_preserves_terminal_bytes() {
        let mut invalid = header(0, 0);
        invalid[15] = b'1';
        let mut detector = Detector::default();
        let mut visible = Vec::new();
        for byte in b"prompt **"
            .iter()
            .chain(invalid.iter())
            .chain(b"tail *".iter())
        {
            let result = detector.feed(&[*byte]);
            assert!(result.request.is_none());
            assert!(detector.pending.len() < HEADER_LEN);
            visible.extend(result.visible);
        }
        visible.extend(detector.flush());
        let expected = [b"prompt **".as_slice(), &invalid, b"tail *"].concat();
        assert_eq!(visible, expected);
    }
}

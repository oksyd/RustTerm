//! ZMODEM over an existing full-duplex terminal stream. The caller owns all I/O.
use super::wire::{self, Decoder, Encoding, Header, Marker as End, Packet};
use crate::i18n::{messages as key, tr};
use anyhow::{Result, bail, ensure};
use std::collections::VecDeque;

mod download;
#[cfg(test)]
mod tests;
mod upload;

use download::Download;
use upload::Upload;

// Fixed-length ZMODEM frame types, from Forsberg's protocol specification, chapter 11.
const ZRQINIT: u8 = 0;
pub(super) const ZRINIT: u8 = 1;
const ZSINIT: u8 = 2;
const ZACK: u8 = 3;
const ZFILE: u8 = 4;
const ZSKIP: u8 = 5;
const ZNAK: u8 = 6;
const ZABORT: u8 = 7;
const ZFIN: u8 = 8;
pub(super) const ZRPOS: u8 = 9;
const ZDATA: u8 = 10;
const ZEOF: u8 = 11;
const ZFERR: u8 = 12;
const ZCRC: u8 = 13;
const ZCHALLENGE: u8 = 14;
const ZCAN: u8 = 16;
const ZCOMMAND: u8 = 18;

const CANFDX: u8 = 0x01;
const CANOVIO: u8 = 0x02;
const CANFC32: u8 = 0x20;
const ESCCTL: u8 = 0x40;
const MAX_RETRIES: u8 = 10;

#[derive(Debug)]
pub(super) struct Offer {
    pub name: Vec<u8>,
    pub size: u32,
    pub modified: Option<u32>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Action {
    Write(Vec<u8>),
    Read {
        index: usize,
        offset: u32,
        len: usize,
    },
    BeginFile {
        name: Vec<u8>,
        size: Option<u32>,
        modified: Option<u32>,
    },
    Save(Vec<u8>),
    EndFile,
    Sent {
        index: usize,
    },
    Skipped {
        index: usize,
    },
    Wait,
    Finished,
    PeerCancelled,
}

enum Role {
    Download(Download),
    Upload(Upload),
}

#[derive(Default)]
enum Closing {
    #[default]
    Open,
    OverAndOut,
    AbortHandshake,
    CancelTrailer {
        cans: usize,
        backspaces: usize,
    },
    Cancelled,
    Finished,
}

enum Transition {
    Progress,
    Ignore,
    Retry,
    ReceiveOverAndOut,
    Finished,
}

pub(super) struct Protocol {
    role: Role,
    decoder: Decoder,
    outgoing: VecDeque<Action>,
    closing: Closing,
    retries: u8,
}

impl Protocol {
    pub(super) fn upload(files: Vec<Offer>) -> Self {
        Self::new(Role::Upload(Upload::new(files)))
    }

    pub(super) fn download() -> Self {
        Self::new(Role::Download(Download::default()))
    }

    fn new(role: Role) -> Self {
        Self {
            role,
            decoder: Decoder::default(),
            outgoing: VecDeque::new(),
            closing: Closing::Open,
            retries: 0,
        }
    }

    /// Consume at most one complete action before handing control back to the
    /// caller. After ZFIN, Wait can leave an ambiguous trailer prefix in the
    /// slice. Present it again with the next bytes so shell output stays intact.
    pub(super) fn step(&mut self, input: &mut &[u8]) -> Result<Action> {
        loop {
            if let Some(action) = self.outgoing.pop_front() {
                return Ok(action);
            }
            if let Role::Download(download) = &mut self.role
                && let Some(reply) = download.accept_offer()
            {
                return Ok(reply);
            }
            if !matches!(self.closing, Closing::Open) {
                if let Some(action) = self.closing_step(input)? {
                    return Ok(action);
                }
                continue;
            }
            if input.is_empty() {
                return match &mut self.role {
                    Role::Upload(upload) => upload.next_action(),
                    Role::Download(_) => Ok(Action::Wait),
                };
            }
            let transition = if let Role::Download(download) = &mut self.role
                && let Some(encoding) = download.packet_encoding()
            {
                match self.decoder.packet(input, encoding) {
                    Ok(Some(packet)) => download.packet(packet, &mut self.outgoing)?,
                    Ok(None) => return Ok(Action::Wait),
                    Err(error) => {
                        self.wire_error(error)?;
                        continue;
                    }
                }
            } else {
                match self.decoder.header(input) {
                    Ok(Some(header)) => self.header(header)?,
                    // A partial control header or trailing XON may be all that's
                    // left while the upload already has more work ready to send.
                    Ok(None) => continue,
                    Err(error) => {
                        self.wire_error(error)?;
                        continue;
                    }
                }
            };
            match transition {
                Transition::Progress => self.retries = 0,
                Transition::Ignore => {}
                Transition::Retry => self.retry()?,
                Transition::ReceiveOverAndOut => {
                    self.closing = Closing::OverAndOut;
                }
                Transition::Finished => self.closing = Closing::Finished,
            }
        }
    }

    fn closing_step(&mut self, input: &mut &[u8]) -> Result<Option<Action>> {
        match &mut self.closing {
            Closing::Cancelled => return Ok(Some(Action::PeerCancelled)),
            Closing::Finished => return Ok(Some(Action::Finished)),
            Closing::AbortHandshake => match self.decoder.header(input) {
                Ok(Some(header)) if header.kind == ZFIN => {
                    self.closing = Closing::Cancelled;
                    return Ok(Some(Action::Write(b"OO".to_vec())));
                }
                Ok(Some(_)) => {}
                Ok(None) => return Ok(Some(Action::Wait)),
                Err(error) => self.wire_error(error)?,
            },
            Closing::CancelTrailer { cans, backspaces } => {
                while let Some((&byte, rest)) = input.split_first() {
                    match byte {
                        0x18 if *backspaces == 0 => *cans = cans.saturating_add(1),
                        0x08 => *backspaces = backspaces.saturating_add(1),
                        _ => break,
                    }
                    *input = rest;
                }
                if input.is_empty() && *backspaces < *cans {
                    return Ok(Some(Action::Wait));
                }
                self.closing = Closing::Cancelled;
            }
            Closing::OverAndOut => return self.over_and_out(input),
            Closing::Open => {}
        }
        Ok(None)
    }

    fn over_and_out(&mut self, input: &mut &[u8]) -> Result<Option<Action>> {
        // lrzsz flushes the PTY as it restores its settings, so OO can be
        // missing even after both sides exchanged ZFIN. Peek before consuming.
        // A quoted fixed header takes at most 21 bytes, plus optional padding.
        const MAX_TRAILER_PREFIX: usize = 64;
        let limit = input.len().min(MAX_TRAILER_PREFIX);
        let mut candidate = &input[..limit];
        let reply = Decoder::close_reply(&mut candidate);
        let rest = &input[limit - candidate.len()..];
        match reply {
            Ok(Some(wire::CloseReply::OverAndOut)) => *input = rest,
            Ok(Some(wire::CloseReply::Header(header))) if header.kind == ZFIN => {
                *input = rest;
                self.count_retry()?;
                return Ok(Some(control(ZFIN, 0)));
            }
            Err(wire::Error::Cancelled) => {
                *input = rest;
                self.wire_error(wire::Error::Cancelled)?;
                return Ok(None);
            }
            Ok(None) if limit < MAX_TRAILER_PREFIX => return Ok(Some(Action::Wait)),
            _ => {}
        }
        self.closing = Closing::Finished;
        Ok(None)
    }

    fn header(&mut self, header: Header) -> Result<Transition> {
        match header.kind {
            ZCHALLENGE => self.outgoing.push_back(control(ZACK, header.position)),
            ZABORT if matches!(self.role, Role::Upload(_)) => {
                self.closing = Closing::AbortHandshake;
                self.outgoing.push_back(control(ZFIN, 0));
            }
            ZABORT | ZCAN => self.closing = Closing::Cancelled,
            ZFERR => bail!(tr(key::TERMINAL_ZMODEM_REMOTE_FILE_ERROR)),
            ZCOMMAND => bail!(tr(key::TERMINAL_ZMODEM_REMOTE_COMMAND_DISABLED)),
            _ => {
                return match &mut self.role {
                    Role::Download(download) => download.header(header, &mut self.outgoing),
                    Role::Upload(upload) => upload.header(header, &mut self.outgoing),
                };
            }
        }
        Ok(Transition::Ignore)
    }

    /// Returns true for payload reads and false for a ZCRC checksum calculation.
    pub(super) fn provide(&mut self, bytes: &[u8]) -> Result<bool> {
        let Role::Upload(upload) = &mut self.role else {
            bail!("Unexpected local ZMODEM file data");
        };
        upload.provide(bytes, &mut self.outgoing)
    }

    pub(super) fn timeout(&mut self) -> Result<()> {
        if matches!(self.closing, Closing::OverAndOut) {
            self.closing = Closing::Finished;
            return Ok(());
        }
        if matches!(self.closing, Closing::CancelTrailer { .. }) {
            self.closing = Closing::Cancelled;
            return Ok(());
        }
        if matches!(self.closing, Closing::AbortHandshake) && self.retries == MAX_RETRIES {
            self.closing = Closing::Cancelled;
            return Ok(());
        }
        self.retry()
    }

    /// Decline the offer just presented as BeginFile, before any payload is requested.
    pub(super) fn skip_download(&mut self) -> Result<()> {
        let Role::Download(download) = &mut self.role else {
            bail!("Unexpected local ZMODEM skip");
        };
        download.skip(&mut self.outgoing)
    }

    fn wire_error(&mut self, error: wire::Error) -> Result<()> {
        match error {
            wire::Error::Cancelled => {
                self.closing = Closing::CancelTrailer {
                    cans: 5,
                    backspaces: 0,
                };
                Ok(())
            }
            wire::Error::Invalid | wire::Error::TooLong => self.retry(),
        }
    }

    fn count_retry(&mut self) -> Result<()> {
        ensure!(
            self.retries < MAX_RETRIES,
            tr(key::TERMINAL_ZMODEM_RETRY_LIMIT)
        );
        self.retries += 1;
        Ok(())
    }

    fn retry(&mut self) -> Result<()> {
        self.count_retry()?;
        self.decoder.reset();
        match &mut self.closing {
            Closing::AbortHandshake => self.outgoing.push_back(control(ZFIN, 0)),
            Closing::Open => match &mut self.role {
                Role::Download(download) => download.retry(&mut self.outgoing),
                Role::Upload(upload) => upload.retry(&mut self.outgoing)?,
            },
            _ => {}
        }
        Ok(())
    }
}

fn control(kind: u8, position: u32) -> Action {
    Action::Write(wire::encode_header(kind, position, Encoding::Hex, false))
}

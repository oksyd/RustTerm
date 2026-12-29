//! A single SFTP handle can have several disjoint ranges in flight. Only
//! consume replies in offset order so a retry always starts at a known prefix.

use super::{
    CHUNK, ProtocolError, REQUEST_TIMEOUT, RawSftpSession, SftpError, SftpHandle, StatusCode,
    TransferState, bounded, i18n_key,
};
use futures_util::{StreamExt, stream};
use std::{collections::VecDeque, pin::pin};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

// At most 512 KiB in flight per transfer, including out-of-order replies.
pub(super) const WINDOW: usize = 16;

fn advance(offset: u64, count: usize) -> Result<u64, SftpError> {
    offset.checked_add(count as u64).ok_or_else(|| {
        SftpError::Remote(crate::i18n::tr(i18n_key::CONNECTIONS_THE_FILE_IS_TOO_LARGE).into())
    })
}

pub(super) async fn upload(
    raw: &RawSftpSession,
    handle: &SftpHandle,
    input: &mut tokio::fs::File,
    state: &TransferState,
    window: usize,
    confirmed: &mut u64,
) -> Result<(), SftpError> {
    state.advance(*confirmed)?;
    let mut pending = VecDeque::with_capacity(window);
    let mut buffer = vec![0; CHUNK];
    let mut next = *confirmed;
    let mut draining = false;
    loop {
        while !draining && pending.len() < window {
            let count = bounded(&state.cancel, REQUEST_TIMEOUT, input.read(&mut buffer)).await?;
            draining = count < CHUNK;
            if count == 0 {
                break;
            }
            let end = advance(next, count)?;
            let reply = raw.write_nowait(handle, next, &buffer[..count])?;
            pending.push_back((end, reply));
            next = end;
        }
        let Some((end, reply)) = pending.pop_front() else {
            return Ok(());
        };
        bounded(&state.cancel, REQUEST_TIMEOUT, reply).await?;
        state.advance(end - *confirmed)?;
        *confirmed = end;
        // Recheck after a short read. A source can grow while the final
        // writes await acknowledgement.
        if pending.is_empty() {
            draining = false;
        }
    }
}

async fn read_block(
    raw: &RawSftpSession,
    handle: &SftpHandle,
    state: &TransferState,
    offset: u64,
) -> Result<Vec<u8>, SftpError> {
    let mut data = Vec::new();
    // Short DATA is not EOF. Fill this range before exposing later offsets.
    while data.len() < CHUNK {
        let position = advance(offset, data.len())?;
        let remaining = CHUNK - data.len();
        let read = async {
            match raw.read(handle, position, remaining as u32).await {
                Ok(packet) if !packet.data.is_empty() && packet.data.len() <= remaining => {
                    Ok(Some(packet.data))
                }
                Ok(_) => Err(SftpError::Remote(
                    crate::i18n::tr(
                        i18n_key::CONNECTIONS_THE_SERVER_RETURNED_AN_INVALID_FILE_DATA_LENGTH,
                    )
                    .into(),
                )),
                Err(ProtocolError::Status(status)) if status.status_code == StatusCode::Eof => {
                    Ok(None)
                }
                Err(error) => Err(error.into()),
            }
        };
        let Some(bytes) = bounded(&state.cancel, REQUEST_TIMEOUT, read).await? else {
            break;
        };
        if data.is_empty() {
            data = bytes;
        } else {
            data.extend(bytes);
        }
    }
    Ok(data)
}

pub(super) async fn download(
    raw: &RawSftpSession,
    handle: &SftpHandle,
    output: &mut tokio::fs::File,
    state: &TransferState,
    window: usize,
    confirmed: &mut u64,
    size: Option<u64>,
) -> Result<(), SftpError> {
    state.advance(*confirmed)?;
    // Size bounds speculation only. Files can grow or report a stale size.
    let ranges = (*confirmed..size.unwrap_or_default()).step_by(CHUNK);
    let reads = stream::iter(ranges)
        .map(|offset| read_block(raw, handle, state, offset))
        .buffered(window);
    let mut reads = pin!(reads);
    loop {
        let bytes = match reads.next().await {
            Some(result) => result?,
            None => read_block(raw, handle, state, *confirmed).await?,
        };
        if !bytes.is_empty() {
            bounded(&state.cancel, REQUEST_TIMEOUT, async {
                output.write_all(&bytes).await?;
                // Tokio queues writes on a worker. Flush waits for that
                // write's result, without syncing the disk on each block.
                output.flush().await
            })
            .await?;
            *confirmed = advance(*confirmed, bytes.len())?;
            state.advance(bytes.len() as u64)?;
        }
        if bytes.len() < CHUNK {
            return Ok(());
        }
    }
}

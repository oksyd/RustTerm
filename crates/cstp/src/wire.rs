//! CSTP v1 records over the authenticated TLS stream.
use std::io;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub(crate) async fn read(stream: &mut (impl AsyncRead + Unpin)) -> io::Result<(u8, Vec<u8>)> {
    let mut header = [0; 8];
    stream.read_exact(&mut header).await?;
    if header[..4] != *b"STF\x01" || header[7] != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid CSTP record header",
        ));
    }
    let length = usize::from(u16::from_be_bytes([header[4], header[5]]));
    let mut payload = vec![0; length];
    stream.read_exact(&mut payload).await?;
    Ok((header[6], payload))
}

pub(crate) async fn write(
    stream: &mut (impl AsyncWrite + Unpin),
    kind: u8,
    payload: &[u8],
) -> io::Result<()> {
    let size = u16::try_from(payload.len()).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "CSTP record exceeds 65535 bytes",
        )
    })?;
    let [hi, lo] = size.to_be_bytes();
    let mut frame = Vec::with_capacity(8 + payload.len());
    frame.extend_from_slice(&[b'S', b'T', b'F', 1, hi, lo, kind, 0]);
    frame.extend_from_slice(payload);
    stream.write_all(&frame).await?;
    stream.flush().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;

    #[tokio::test]
    async fn frames_survive_fragmentation_and_coalescing() {
        let (mut sender, mut receiver) = tokio::io::duplex(3);
        let producer = tokio::spawn(async move {
            sender
                .write_all(b"STF\x01\x00\x03\x03\x00abc")
                .await
                .unwrap();
            write(&mut sender, 4, b"abc").await.unwrap();
            write(&mut sender, 7, &[]).await.unwrap();
        });
        assert_eq!(read(&mut receiver).await.unwrap(), (3, b"abc".to_vec()));
        assert_eq!(read(&mut receiver).await.unwrap(), (4, b"abc".to_vec()));
        assert_eq!(read(&mut receiver).await.unwrap(), (7, vec![]));
        producer.await.unwrap();
    }

    #[tokio::test]
    async fn refuses_invalid_headers_and_oversize_payloads() {
        for bytes in [
            b"STF\x02\0\0\x07\0",
            b"STF\x01\0\0\x07\x01",
            b"TSF\x01\0\0\x07\0",
        ] {
            assert_eq!(
                read(&mut &bytes[..]).await.unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
        }
        let mut bytes = Vec::new();
        assert!(write(&mut bytes, 0, &vec![0; 65536]).await.is_err());
        assert!(bytes.is_empty());
    }
}

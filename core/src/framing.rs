use serde::{de::DeserializeOwned, Serialize};
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

#[derive(Debug, Error)]
pub enum FramingError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("frame size {size} exceeds maximum allowed {max}")]
    FrameTooLarge { size: usize, max: usize },
    #[error("bincode error: {0}")]
    Bincode(#[from] bincode::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("unexpected EOF while reading frame")]
    Eof,
}

/// Escreve uma mensagem serializada com `bincode` precedida por seu tamanho `u32` big-endian.
pub async fn write_bincode_frame<W, T>(
    writer: &mut W,
    msg: &T,
    max_len: usize,
) -> Result<(), FramingError>
where
    W: AsyncWrite + Unpin,
    T: Serialize,
{
    let payload = bincode::serialize(msg)?;
    if payload.len() > max_len {
        return Err(FramingError::FrameTooLarge {
            size: payload.len(),
            max: max_len,
        });
    }
    let len_bytes = (payload.len() as u32).to_be_bytes();
    writer.write_all(&len_bytes).await?;
    writer.write_all(&payload).await?;
    writer.flush().await?;
    Ok(())
}

/// Lê uma mensagem serializada com `bincode` precedida por seu tamanho `u32` big-endian.
pub async fn read_bincode_frame<R, T>(reader: &mut R, max_len: usize) -> Result<T, FramingError>
where
    R: AsyncRead + Unpin,
    T: DeserializeOwned,
{
    let mut len_buf = [0u8; 4];
    match reader.read_exact(&mut len_buf).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Err(FramingError::Eof),
        Err(e) => return Err(FramingError::Io(e)),
    }
    let len = u32::from_be_bytes(len_buf) as usize;
    if len > max_len {
        return Err(FramingError::FrameTooLarge {
            size: len,
            max: max_len,
        });
    }
    let mut payload = vec![0u8; len];
    reader.read_exact(&mut payload).await?;
    let msg = bincode::deserialize(&payload)?;
    Ok(msg)
}

/// Escreve um frame JSON length-prefixed (`u32` big-endian) usado no Unix socket IPC.
pub async fn write_json_frame<W, T>(
    writer: &mut W,
    msg: &T,
    max_len: usize,
) -> Result<(), FramingError>
where
    W: AsyncWrite + Unpin,
    T: Serialize,
{
    let payload = serde_json::to_vec(msg)?;
    if payload.len() > max_len {
        return Err(FramingError::FrameTooLarge {
            size: payload.len(),
            max: max_len,
        });
    }
    let len_bytes = (payload.len() as u32).to_be_bytes();
    writer.write_all(&len_bytes).await?;
    writer.write_all(&payload).await?;
    writer.flush().await?;
    Ok(())
}

/// Lê um frame JSON length-prefixed (`u32` big-endian) usado no Unix socket IPC.
pub async fn read_json_frame<R, T>(reader: &mut R, max_len: usize) -> Result<T, FramingError>
where
    R: AsyncRead + Unpin,
    T: DeserializeOwned,
{
    let mut len_buf = [0u8; 4];
    match reader.read_exact(&mut len_buf).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Err(FramingError::Eof),
        Err(e) => return Err(FramingError::Io(e)),
    }
    let len = u32::from_be_bytes(len_buf) as usize;
    if len > max_len {
        return Err(FramingError::FrameTooLarge {
            size: len,
            max: max_len,
        });
    }
    let mut payload = vec![0u8; len];
    reader.read_exact(&mut payload).await?;
    let msg = serde_json::from_slice(&payload)?;
    Ok(msg)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{InputFrame, RawInputEvent};
    use tokio::io::duplex;

    #[tokio::test]
    async fn bincode_roundtrip() {
        let (mut a, mut b) = duplex(1024);
        let frame = InputFrame {
            seq: 42,
            events: vec![
                RawInputEvent {
                    event_type: 2,
                    code: 0,
                    value: -15,
                },
                RawInputEvent {
                    event_type: 2,
                    code: 1,
                    value: 8,
                },
            ],
        };

        write_bincode_frame(&mut a, &frame, 1024).await.unwrap();
        let decoded: InputFrame = read_bincode_frame(&mut b, 1024).await.unwrap();
        assert_eq!(frame, decoded);
    }

    #[tokio::test]
    async fn rejects_oversized_frame() {
        let (mut a, mut b) = duplex(1024);
        let msg = "x".repeat(200);
        let err = write_bincode_frame(&mut a, &msg, 64).await.unwrap_err();
        assert!(matches!(err, FramingError::FrameTooLarge { .. }));

        // Also test read side enforcement
        use tokio::io::AsyncWriteExt;
        a.write_all(&1000u32.to_be_bytes()).await.unwrap();
        let err = read_bincode_frame::<_, String>(&mut b, 64)
            .await
            .unwrap_err();
        assert!(matches!(err, FramingError::FrameTooLarge { .. }));
    }
}

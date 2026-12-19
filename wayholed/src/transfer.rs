use anyhow::{Context, Result};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::fs::File;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{watch, Mutex};
use tracing::{info, warn};
use wayhole_core::framing::{read_bincode_frame, write_bincode_frame};
use wayhole_core::protocol::{
    FileOfferHeader, FileTrailer, FileTransferAck, FILE_CHUNK_SIZE, MAX_FILE_HEADER_BYTES,
};
use wayhole_core::{StreamKind, TransferDirection, TransferState, TransferStatus};

static NEXT_TRANSFER_ID: AtomicU64 = AtomicU64::new(1);

pub fn next_transfer_id() -> u64 {
    NEXT_TRANSFER_ID.fetch_add(1, Ordering::Relaxed)
}

/// Controlador de cancelamento para transferências ativas.
#[derive(Clone, Default)]
pub struct TransferCancellationRegistry {
    tokens: Arc<Mutex<HashMap<u64, watch::Sender<bool>>>>,
}

impl TransferCancellationRegistry {
    pub async fn register(&self, transfer_id: u64) -> watch::Receiver<bool> {
        let (tx, rx) = watch::channel(false);
        self.tokens.lock().await.insert(transfer_id, tx);
        rx
    }

    pub async fn cancel(&self, transfer_id: u64) -> bool {
        if let Some(tx) = self.tokens.lock().await.get(&transfer_id) {
            let _ = tx.send(true);
            true
        } else {
            false
        }
    }

    pub async fn unregister(&self, transfer_id: u64) {
        self.tokens.lock().await.remove(&transfer_id);
    }
}

/// Envia um arquivo em streaming assíncrono direto do disco sobre um stream QUIC dedicado
/// (`StreamKind::FileTransfer`, baixa prioridade), calculando o hash BLAKE3 incrementalmente
/// sem nunca carregar o arquivo inteiro na RAM.
#[allow(clippy::too_many_arguments)]
pub async fn send_file_streaming<F>(
    conn: quinn::Connection,
    transfer_id: u64,
    peer_id: String,
    peer_name: String,
    path: PathBuf,
    cancel_rx: watch::Receiver<bool>,
    on_progress: F,
) -> Result<TransferStatus>
where
    F: Fn(TransferStatus) + Send + Sync,
{
    let metadata = tokio::fs::metadata(&path)
        .await
        .with_context(|| format!("não foi possível ler metadados de {}", path.display()))?;
    if !metadata.is_file() {
        anyhow::bail!("apenas arquivos regulares são suportados: {}", path.display());
    }
    let total_size = metadata.len();
    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("arquivo.bin")
        .to_string();

    let (mut send, mut recv) = conn.open_bi().await?;
    // Prioridade baixa: garante que uploads grandes NUNCA atrasem o stream Input (prioridade 100).
    let _ = send.set_priority(StreamKind::FileTransfer.quic_priority());

    // Tag de identificação do canal
    send.write_all(&[StreamKind::FileTransfer as u8]).await?;

    let header = FileOfferHeader {
        transfer_id,
        file_name: file_name.clone(),
        total_size,
        chunk_size: FILE_CHUNK_SIZE as u32,
    };
    write_bincode_frame(&mut send, &header, MAX_FILE_HEADER_BYTES).await?;

    let mut file = File::open(&path)
        .await
        .with_context(|| format!("falha ao abrir {}", path.display()))?;

    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; FILE_CHUNK_SIZE];
    let mut sent_bytes: u64 = 0;
    let started_at = Instant::now();
    let mut last_emit = Instant::now() - Duration::from_secs(1);

    let emit_status = |state: TransferState,
                       bytes: u64,
                       blake3_hex: Option<String>,
                       error: Option<String>| {
        let elapsed = started_at.elapsed().as_secs_f64().max(0.001);
        let speed = (bytes as f64 / elapsed) as u64;
        TransferStatus {
            transfer_id,
            peer_id: peer_id.clone(),
            peer_name: peer_name.clone(),
            file_name: file_name.clone(),
            direction: TransferDirection::Upload,
            bytes_transferred: bytes,
            total_bytes: total_size,
            speed_bytes_per_sec: speed,
            state,
            blake3_hex,
            saved_path: Some(path.clone()),
            error,
        }
    };

    on_progress(emit_status(TransferState::InProgress, 0, None, None));

    loop {
        if *cancel_rx.borrow() {
            let _ = send.reset(1u32.into());
            let status = emit_status(
                TransferState::Cancelled,
                sent_bytes,
                None,
                Some("Cancelado pelo usuário".to_string()),
            );
            on_progress(status.clone());
            return Ok(status);
        }

        let n = file.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        send.write_all(&buf[..n]).await?;
        sent_bytes += n as u64;

        if last_emit.elapsed() >= Duration::from_millis(100) {
            on_progress(emit_status(TransferState::InProgress, sent_bytes, None, None));
            last_emit = Instant::now();
        }
    }

    let final_hash = *hasher.finalize().as_bytes();
    let hash_hex = hex::encode(final_hash);

    on_progress(emit_status(
        TransferState::Verifying,
        sent_bytes,
        Some(hash_hex.clone()),
        None,
    ));

    let trailer = FileTrailer {
        blake3_hash: final_hash,
        bytes_sent: sent_bytes,
    };
    write_bincode_frame(&mut send, &trailer, MAX_FILE_HEADER_BYTES).await?;
    send.finish()?;

    // Aguarda confirmação de integridade BLAKE3 do receptor.
    let ack: FileTransferAck = read_bincode_frame(&mut recv, MAX_FILE_HEADER_BYTES).await?;
    let final_status = if ack.verified && ack.computed_hash == final_hash {
        info!(
            "upload concluído e verificado (BLAKE3={}): {} ({} bytes)",
            &hash_hex[..16],
            file_name,
            sent_bytes
        );
        emit_status(
            TransferState::Completed,
            sent_bytes,
            Some(hash_hex),
            None,
        )
    } else {
        let err_msg = ack
            .error
            .unwrap_or_else(|| "Falha na verificação BLAKE3 no destino".to_string());
        warn!("upload falhou na verificação BLAKE3: {}", err_msg);
        emit_status(
            TransferState::Failed,
            sent_bytes,
            Some(hash_hex),
            Some(err_msg),
        )
    };
    on_progress(final_status.clone());
    Ok(final_status)
}

/// Recebe um arquivo em streaming direto para disco (`downloads_dir`), validando o hash BLAKE3
/// incrementalmente antes de renomear o arquivo `.wayhole.part` para o nome final.
pub async fn receive_file_streaming<F>(
    mut send: quinn::SendStream,
    mut recv: quinn::RecvStream,
    peer_id: String,
    peer_name: String,
    downloads_dir: PathBuf,
    cancel_registry: TransferCancellationRegistry,
    on_progress: F,
) -> Result<TransferStatus>
where
    F: Fn(TransferStatus) + Send + Sync,
{
    let header: FileOfferHeader = read_bincode_frame(&mut recv, MAX_FILE_HEADER_BYTES).await?;
    let local_transfer_id = next_transfer_id();
    let cancel_rx = cancel_registry.register(local_transfer_id).await;

    tokio::fs::create_dir_all(&downloads_dir).await?;
    let safe_name = sanitize_file_name(&header.file_name);
    let final_path = unique_destination_path(&downloads_dir, &safe_name);
    let part_path = downloads_dir.join(format!(
        ".{}.{}.wayhole.part",
        safe_name, local_transfer_id
    ));

    let started_at = Instant::now();
    let mut last_emit = Instant::now() - Duration::from_secs(1);

    let emit_status = |state: TransferState,
                       bytes: u64,
                       blake3_hex: Option<String>,
                       saved: Option<PathBuf>,
                       error: Option<String>| {
        let elapsed = started_at.elapsed().as_secs_f64().max(0.001);
        let speed = (bytes as f64 / elapsed) as u64;
        TransferStatus {
            transfer_id: local_transfer_id,
            peer_id: peer_id.clone(),
            peer_name: peer_name.clone(),
            file_name: safe_name.clone(),
            direction: TransferDirection::Download,
            bytes_transferred: bytes,
            total_bytes: header.total_size,
            speed_bytes_per_sec: speed,
            state,
            blake3_hex,
            saved_path: saved,
            error,
        }
    };

    on_progress(emit_status(TransferState::InProgress, 0, None, None, None));

    let result: Result<TransferStatus> = async {
        let mut out_file = File::create(&part_path)
            .await
            .with_context(|| format!("falha ao criar arquivo temporário {}", part_path.display()))?;

        let chunk_size = (header.chunk_size as usize).clamp(4096, 256 * 1024);
        let mut buf = vec![0u8; chunk_size];
        let mut hasher = blake3::Hasher::new();
        let mut remaining = header.total_size;
        let mut received_bytes: u64 = 0;

        while remaining > 0 {
            if *cancel_rx.borrow() {
                let _ = out_file.shutdown().await;
                let _ = tokio::fs::remove_file(&part_path).await;
                let ack = FileTransferAck {
                    transfer_id: header.transfer_id,
                    verified: false,
                    computed_hash: [0u8; 32],
                    saved_file_name: None,
                    error: Some("Cancelado no receptor".to_string()),
                };
                let _ = write_bincode_frame(&mut send, &ack, MAX_FILE_HEADER_BYTES).await;
                let _ = send.finish();
                let st = emit_status(
                    TransferState::Cancelled,
                    received_bytes,
                    None,
                    None,
                    Some("Cancelado pelo usuário".to_string()),
                );
                on_progress(st.clone());
                return Ok(st);
            }

            let to_read = (remaining as usize).min(buf.len());
            let n = recv.read(&mut buf[..to_read]).await?;
            match n {
                Some(0) | None => {
                    anyhow::bail!(
                        "EOF prematuro durante download ({received_bytes}/{} bytes)",
                        header.total_size
                    );
                }
                Some(n) => {
                    hasher.update(&buf[..n]);
                    out_file.write_all(&buf[..n]).await?;
                    received_bytes += n as u64;
                    remaining -= n as u64;

                    if last_emit.elapsed() >= Duration::from_millis(100) {
                        on_progress(emit_status(
                            TransferState::InProgress,
                            received_bytes,
                            None,
                            None,
                            None,
                        ));
                        last_emit = Instant::now();
                    }
                }
            }
        }

        out_file.flush().await?;
        out_file.sync_data().await?;
        drop(out_file);

        on_progress(emit_status(
            TransferState::Verifying,
            received_bytes,
            None,
            None,
            None,
        ));

        let trailer: FileTrailer = read_bincode_frame(&mut recv, MAX_FILE_HEADER_BYTES).await?;
        let computed = *hasher.finalize().as_bytes();
        let computed_hex = hex::encode(computed);

        let verified = computed == trailer.blake3_hash && received_bytes == trailer.bytes_sent;
        if verified {
            tokio::fs::rename(&part_path, &final_path).await?;
            let saved_name = final_path
                .file_name()
                .and_then(|s| s.to_str())
                .map(|s| s.to_string());
            let ack = FileTransferAck {
                transfer_id: header.transfer_id,
                verified: true,
                computed_hash: computed,
                saved_file_name: saved_name,
                error: None,
            };
            write_bincode_frame(&mut send, &ack, MAX_FILE_HEADER_BYTES).await?;
            send.finish()?;

            info!(
                "download concluído e verificado (BLAKE3={}): {}",
                &computed_hex[..16],
                final_path.display()
            );
            let st = emit_status(
                TransferState::Completed,
                received_bytes,
                Some(computed_hex),
                Some(final_path),
                None,
            );
            on_progress(st.clone());
            Ok(st)
        } else {
            let _ = tokio::fs::remove_file(&part_path).await;
            let err_msg = "Hash BLAKE3 divergente — arquivo corrompido descartado".to_string();
            let ack = FileTransferAck {
                transfer_id: header.transfer_id,
                verified: false,
                computed_hash: computed,
                saved_file_name: None,
                error: Some(err_msg.clone()),
            };
            let _ = write_bincode_frame(&mut send, &ack, MAX_FILE_HEADER_BYTES).await;
            let _ = send.finish();
            let st = emit_status(
                TransferState::Failed,
                received_bytes,
                Some(computed_hex),
                None,
                Some(err_msg),
            );
            on_progress(st.clone());
            Ok(st)
        }
    }
    .await;

    cancel_registry.unregister(local_transfer_id).await;

    if let Err(e) = &result {
        let _ = tokio::fs::remove_file(&part_path).await;
        on_progress(emit_status(
            TransferState::Failed,
            0,
            None,
            None,
            Some(e.to_string()),
        ));
    }

    result
}

/// Remove qualquer tentativa de path traversal do nome recebido pela rede.
pub fn sanitize_file_name(raw: &str) -> String {
    let base = Path::new(raw)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("arquivo.bin");
    let cleaned: String = base
        .chars()
        .filter(|&c| c != '/' && c != '\\' && c != '\0')
        .collect();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        "arquivo.bin".to_string()
    } else {
        cleaned
    }
}

fn unique_destination_path(dir: &Path, file_name: &str) -> PathBuf {
    let candidate = dir.join(file_name);
    if !candidate.exists() {
        return candidate;
    }
    let stem = Path::new(file_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(file_name);
    let ext = Path::new(file_name)
        .extension()
        .and_then(|s| s.to_str());

    for i in 1..=9999 {
        let name = match ext {
            Some(e) => format!("{stem} ({i}).{e}"),
            None => format!("{stem} ({i})"),
        };
        let next = dir.join(name);
        if !next.exists() {
            return next;
        }
    }
    dir.join(format!("{file_name}.new"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tls::{build_client_config, build_server_config, extract_peer_fingerprint, LocalIdentity};
    use std::net::SocketAddr;

    #[test]
    fn sanitizes_path_traversal() {
        assert_eq!(sanitize_file_name("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_file_name("normal-file.iso"), "normal-file.iso");
        assert_eq!(sanitize_file_name(".."), "arquivo.bin");
    }

    #[tokio::test]
    async fn quic_mtls_and_blake3_streaming_file_transfer() {
        let base = std::env::temp_dir().join(format!("wayhole-test-{}", uuid::Uuid::new_v4()));
        let id_srv_dir = base.join("id-srv");
        let id_cli_dir = base.join("id-cli");
        let downloads_dir = base.join("downloads");
        let src_file = base.join("payload.bin");
        tokio::fs::create_dir_all(&downloads_dir).await.unwrap();

        // Cria arquivo de teste de 512 KiB (8 chunks de 64 KiB)
        let payload: Vec<u8> = (0..(512 * 1024)).map(|i| (i % 251) as u8).collect();
        let expected_hash = hex::encode(blake3::hash(&payload).as_bytes());
        tokio::fs::write(&src_file, &payload).await.unwrap();

        let srv_id = LocalIdentity::load_or_generate(&id_srv_dir, "srv-1", "server-host").unwrap();
        let cli_id = LocalIdentity::load_or_generate(&id_cli_dir, "cli-1", "client-host").unwrap();

        let srv_cfg = build_server_config(&srv_id).unwrap();
        let cli_cfg = build_client_config(&cli_id).unwrap();

        let srv_ep = quinn::Endpoint::server(srv_cfg, "127.0.0.1:0".parse::<SocketAddr>().unwrap()).unwrap();
        let srv_addr = srv_ep.local_addr().unwrap();

        let mut cli_ep = quinn::Endpoint::client("127.0.0.1:0".parse::<SocketAddr>().unwrap()).unwrap();
        cli_ep.set_default_client_config(cli_cfg);

        let expected_cli_fp = cli_id.fingerprint_sha256.clone();
        let dl_dir_clone = downloads_dir.clone();
        let srv_task = tokio::spawn(async move {
            let incoming = srv_ep.accept().await.unwrap();
            let conn = incoming.await.unwrap();
            let peer_fp = extract_peer_fingerprint(&conn).unwrap();
            assert_eq!(peer_fp, expected_cli_fp);

            let (send, mut recv) = conn.accept_bi().await.unwrap();
            let mut tag = [0u8; 1];
            recv.read_exact(&mut tag).await.unwrap();
            assert_eq!(StreamKind::from_byte(tag[0]), Some(StreamKind::FileTransfer));

            let status = receive_file_streaming(
                send,
                recv,
                "cli-1".to_string(),
                "client-host".to_string(),
                dl_dir_clone,
                TransferCancellationRegistry::default(),
                |_| {},
            )
            .await
            .unwrap();
            // Mantém a conexão viva até o cliente concluir a leitura do FileTransferAck.
            (status, conn, srv_ep)
        });

        let cli_conn = cli_ep.connect(srv_addr, "localhost").unwrap().await.unwrap();
        let seen_srv_fp = extract_peer_fingerprint(&cli_conn).unwrap();
        assert_eq!(seen_srv_fp, srv_id.fingerprint_sha256);

        let (_tx, cancel_rx) = watch::channel(false);
        let upload_status = send_file_streaming(
            cli_conn.clone(),
            1,
            "srv-1".to_string(),
            "server-host".to_string(),
            src_file.clone(),
            cancel_rx,
            |_| {},
        )
        .await
        .unwrap();

        let (download_status, _srv_conn, _srv_ep) = srv_task.await.unwrap();
        assert_eq!(upload_status.state, TransferState::Completed);
        assert_eq!(download_status.state, TransferState::Completed);
        assert_eq!(upload_status.blake3_hex.as_deref(), Some(expected_hash.as_str()));
        assert_eq!(download_status.blake3_hex.as_deref(), Some(expected_hash.as_str()));

        let saved_path = download_status.saved_path.unwrap();
        let downloaded_bytes = tokio::fs::read(&saved_path).await.unwrap();
        assert_eq!(downloaded_bytes, payload);

        let _ = tokio::fs::remove_dir_all(&base).await;
    }
}

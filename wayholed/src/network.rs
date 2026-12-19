use anyhow::{Context, Result};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc;
use tracing::{debug, info, warn};
use wayhole_core::framing::{read_bincode_frame, write_bincode_frame};
use wayhole_core::protocol::{
    ClipboardHeader, ControlMessage, InputFrame, MAX_CLIPBOARD_HEADER_BYTES,
    MAX_CONTROL_FRAME_BYTES, MAX_INPUT_FRAME_BYTES,
};
use wayhole_core::{ClipboardMime, StreamKind, PROTOCOL_VERSION};

use crate::daemon::{DaemonHub, PeerConnectionHandle, TrustCheckResult};
use crate::tls::{build_client_config, build_server_config, extract_peer_fingerprint, LocalIdentity};
use crate::transfer::receive_file_streaming;

pub struct QuicNetwork {
    pub endpoint: quinn::Endpoint,
    client_config: quinn::ClientConfig,
}

impl QuicNetwork {
    pub fn bind(listen_port: u16, identity: &LocalIdentity) -> Result<Self> {
        let server_config = build_server_config(identity)?;
        let client_config = build_client_config(identity)?;

        let bind_addr: SocketAddr = format!("0.0.0.0:{listen_port}").parse()?;
        let mut endpoint = quinn::Endpoint::server(server_config, bind_addr)
            .with_context(|| format!("falha ao abrir socket UDP/QUIC em {bind_addr}"))?;
        endpoint.set_default_client_config(client_config.clone());

        info!("servidor QUIC (TLS 1.3 + mTLS) escutando em udp://{bind_addr}");
        Ok(Self {
            endpoint,
            client_config,
        })
    }

    /// Aceita conexões QUIC recebidas em background.
    pub fn spawn_accept_loop(&self, hub: Arc<DaemonHub>) {
        let endpoint = self.endpoint.clone();
        tokio::spawn(async move {
            while let Some(incoming) = endpoint.accept().await {
                let hub_clone = hub.clone();
                tokio::spawn(async move {
                    match incoming.await {
                        Ok(conn) => {
                            if let Err(e) = handle_connection(conn, true, hub_clone).await {
                                debug!("conexão QUIC recebida encerrada: {e}");
                            }
                        }
                        Err(e) => {
                            debug!("falha no handshake QUIC recebido: {e}");
                        }
                    }
                });
            }
        });
    }

    /// Inicia uma conexão QUIC de saída para `addr` (`ip:porta`).
    pub fn connect_peer(&self, addr: SocketAddr, hub: Arc<DaemonHub>) {
        let endpoint = self.endpoint.clone();
        let client_cfg = self.client_config.clone();
        tokio::spawn(async move {
            info!("iniciando conexão QUIC para {addr}");
            let connecting = match endpoint.connect_with(client_cfg, addr, "localhost") {
                Ok(c) => c,
                Err(e) => {
                    hub.emit_notice("warn", format!("Erro ao conectar em {addr}: {e}"))
                        .await;
                    return;
                }
            };
            match connecting.await {
                Ok(conn) => {
                    if let Err(e) = handle_connection(conn, false, hub.clone()).await {
                        debug!("conexão QUIC de saída para {addr} encerrada: {e}");
                    }
                }
                Err(e) => {
                    hub.emit_notice("warn", format!("Falha ao conectar em {addr}: {e}"))
                        .await;
                }
            }
        });
    }
}

async fn handle_connection(
    conn: quinn::Connection,
    incoming: bool,
    hub: Arc<DaemonHub>,
) -> Result<()> {
    let remote_addr = conn.remote_address().to_string();
    let Some(fingerprint) = extract_peer_fingerprint(&conn) else {
        conn.close(1u32.into(), b"missing mTLS certificate");
        anyhow::bail!("peer {remote_addr} não apresentou certificado mTLS");
    };

    // 1. Estabelece stream de controle (`StreamKind::Control`) e realiza handshake `Hello`/`HelloAck`.
    let (mut ctrl_send, mut ctrl_recv, peer_id, peer_hostname, local_trusted, remote_trusted) =
        if incoming {
            let (mut send, mut recv) = conn.accept_bi().await?;
            let _ = send.set_priority(StreamKind::Control.quic_priority());
            let mut tag = [0u8; 1];
            recv.read_exact(&mut tag).await?;
            if StreamKind::from_byte(tag[0]) != Some(StreamKind::Control) {
                conn.close(2u32.into(), b"expected control stream");
                anyhow::bail!("primeiro stream não é Control");
            }
            let hello: ControlMessage =
                read_bincode_frame(&mut recv, MAX_CONTROL_FRAME_BYTES).await?;
            let (peer_id, peer_hostname, version) = match hello {
                ControlMessage::Hello {
                    protocol_version,
                    device_id,
                    hostname,
                } => (device_id, hostname, protocol_version),
                _ => {
                    conn.close(2u32.into(), b"expected Hello");
                    anyhow::bail!("mensagem inicial inválida");
                }
            };
            if version != PROTOCOL_VERSION {
                let ack = ControlMessage::HelloAck {
                    trusted: false,
                    pairing_pending: false,
                    device_id: hub.device_id().await,
                    hostname: hub.hostname().await,
                    reason: Some(format!("versão incompatível ({version} != {PROTOCOL_VERSION})")),
                };
                let _ = write_bincode_frame(&mut send, &ack, MAX_CONTROL_FRAME_BYTES).await;
                conn.close(3u32.into(), b"protocol mismatch");
                anyhow::bail!("versão de protocolo incompatível");
            }

            let trust_check = hub
                .evaluate_peer_trust(&peer_id, &peer_hostname, &remote_addr, &fingerprint, true)
                .await;

            match trust_check {
                TrustCheckResult::Mismatch => {
                    let ack = ControlMessage::HelloAck {
                        trusted: false,
                        pairing_pending: false,
                        device_id: hub.device_id().await,
                        hostname: hub.hostname().await,
                        reason: Some("SHA-256 fingerprint mismatch".to_string()),
                    };
                    let _ = write_bincode_frame(&mut send, &ack, MAX_CONTROL_FRAME_BYTES).await;
                    conn.close(4u32.into(), b"fingerprint mismatch");
                    anyhow::bail!("fingerprint SHA-256 divergente para peer {peer_id}");
                }
                TrustCheckResult::Trusted => {
                    let ack = ControlMessage::HelloAck {
                        trusted: true,
                        pairing_pending: false,
                        device_id: hub.device_id().await,
                        hostname: hub.hostname().await,
                        reason: None,
                    };
                    write_bincode_frame(&mut send, &ack, MAX_CONTROL_FRAME_BYTES).await?;
                    (send, recv, peer_id, peer_hostname, true, true)
                }
                TrustCheckResult::PendingPairing => {
                    let ack = ControlMessage::HelloAck {
                        trusted: false,
                        pairing_pending: true,
                        device_id: hub.device_id().await,
                        hostname: hub.hostname().await,
                        reason: Some("Aguardando aprovação de pareamento na GUI".to_string()),
                    };
                    write_bincode_frame(&mut send, &ack, MAX_CONTROL_FRAME_BYTES).await?;
                    // No lado servidor, ainda aguardamos saber se o cliente já confia em nós
                    // (ele enviará PairingApproved ou já nos considerará trusted após o HelloAck).
                    (send, recv, peer_id, peer_hostname, false, false)
                }
            }
        } else {
            let (mut send, mut recv) = conn.open_bi().await?;
            let _ = send.set_priority(StreamKind::Control.quic_priority());
            send.write_all(&[StreamKind::Control as u8]).await?;

            let hello = ControlMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
                device_id: hub.device_id().await,
                hostname: hub.hostname().await,
            };
            write_bincode_frame(&mut send, &hello, MAX_CONTROL_FRAME_BYTES).await?;

            let ack: ControlMessage =
                read_bincode_frame(&mut recv, MAX_CONTROL_FRAME_BYTES).await?;
            let (remote_trusted, remote_pending, peer_id, peer_hostname, reason) = match ack {
                ControlMessage::HelloAck {
                    trusted,
                    pairing_pending,
                    device_id,
                    hostname,
                    reason,
                } => (trusted, pairing_pending, device_id, hostname, reason),
                _ => {
                    conn.close(2u32.into(), b"expected HelloAck");
                    anyhow::bail!("resposta HelloAck inválida");
                }
            };

            if !remote_trusted && !remote_pending {
                conn.close(4u32.into(), b"rejected by remote");
                anyhow::bail!(
                    "conexão rejeitada pelo peer remoto: {}",
                    reason.unwrap_or_default()
                );
            }

            let trust_check = hub
                .evaluate_peer_trust(&peer_id, &peer_hostname, &remote_addr, &fingerprint, false)
                .await;

            match trust_check {
                TrustCheckResult::Mismatch => {
                    conn.close(4u32.into(), b"fingerprint mismatch");
                    anyhow::bail!("fingerprint SHA-256 divergente para peer {peer_id}");
                }
                TrustCheckResult::Trusted => {
                    // Se nós já confiamos no peer mas o peer está em pareamento conosco,
                    // informamos explicitamente que deste lado já está aprovado.
                    if remote_pending {
                        let _ = write_bincode_frame(
                            &mut send,
                            &ControlMessage::PairingApproved,
                            MAX_CONTROL_FRAME_BYTES,
                        )
                        .await;
                    }
                    (send, recv, peer_id, peer_hostname, true, remote_trusted)
                }
                TrustCheckResult::PendingPairing => {
                    (send, recv, peer_id, peer_hostname, false, remote_trusted)
                }
            }
        };

    // 2. Registra canais dedicados de saída para `Control` e `Input` (isolados de Clipboard e FileTransfer!).
    let (ctrl_tx, mut ctrl_rx) = mpsc::unbounded_channel::<ControlMessage>();
    let (input_tx, mut input_rx) = mpsc::channel::<InputFrame>(512);

    let handle = PeerConnectionHandle {
        peer_id: peer_id.clone(),
        hostname: peer_hostname.clone(),
        remote_addr: remote_addr.clone(),
        fingerprint_sha256: fingerprint.clone(),
        conn: conn.clone(),
        ctrl_tx: ctrl_tx.clone(),
        input_tx,
        local_trusted,
        remote_trusted,
    };
    hub.register_connection(handle).await;

    // Task dedicada de escrita do stream `Control` + heartbeat periódico (RTT).
    let ctrl_write_task = tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(5));
        loop {
            tokio::select! {
                Some(msg) = ctrl_rx.recv() => {
                    if write_bincode_frame(&mut ctrl_send, &msg, MAX_CONTROL_FRAME_BYTES).await.is_err() {
                        break;
                    }
                }
                _ = ticker.tick() => {
                    let ts = now_millis();
                    let ping = ControlMessage::Heartbeat { timestamp_ms: ts };
                    if write_bincode_frame(&mut ctrl_send, &ping, MAX_CONTROL_FRAME_BYTES).await.is_err() {
                        break;
                    }
                }
                else => break,
            }
        }
    });

    // Task dedicada EXCLUSIVA do canal `Input` (`StreamKind::Input`, prioridade máxima 100).
    let input_conn = conn.clone();
    let input_hub = hub.clone();
    let input_peer_id = peer_id.clone();
    let input_write_task = tokio::spawn(async move {
        let mut active_stream: Option<quinn::SendStream> = None;
        while let Some(frame) = input_rx.recv().await {
            if !input_hub.is_peer_fully_trusted(&input_peer_id).await {
                continue;
            }
            if active_stream.is_none() {
                match input_conn.open_uni().await {
                    Ok(mut s) => {
                        let _ = s.set_priority(StreamKind::Input.quic_priority());
                        if s.write_all(&[StreamKind::Input as u8]).await.is_ok() {
                            active_stream = Some(s);
                        } else {
                            continue;
                        }
                    }
                    Err(e) => {
                        debug!("erro ao abrir stream Input para {}: {}", input_peer_id, e);
                        break;
                    }
                }
            }
            if let Some(stream) = active_stream.as_mut() {
                if write_bincode_frame(stream, &frame, MAX_INPUT_FRAME_BYTES)
                    .await
                    .is_err()
                {
                    active_stream = None;
                }
            }
        }
    });

    // Task de recepção de streams unidirecionais (`Input` e `Clipboard` — cada um no seu stream!).
    let uni_conn = conn.clone();
    let uni_hub = hub.clone();
    let uni_peer_id = peer_id.clone();
    let uni_peer_name = peer_hostname.clone();
    let uni_accept_task = tokio::spawn(async move {
        while let Ok(mut recv) = uni_conn.accept_uni().await {
            let hub_c = uni_hub.clone();
            let pid = uni_peer_id.clone();
            let pname = uni_peer_name.clone();
            tokio::spawn(async move {
                let mut tag = [0u8; 1];
                if recv.read_exact(&mut tag).await.is_err() {
                    return;
                }
                let Some(kind) = StreamKind::from_byte(tag[0]) else {
                    return;
                };
                // Bloqueia rigorosamente qualquer dado antes do pareamento SHA-256 estar completo!
                if !hub_c.is_peer_fully_trusted(&pid).await {
                    warn!("stream {:?} rejeitado de peer não confiado ({})", kind, pid);
                    return;
                }
                match kind {
                    StreamKind::Input => {
                        loop {
                            match read_bincode_frame::<_, InputFrame>(
                                &mut recv,
                                MAX_INPUT_FRAME_BYTES,
                            )
                            .await
                            {
                                Ok(frame) => {
                                    hub_c.inject_remote_input(frame).await;
                                }
                                Err(_) => break,
                            }
                        }
                        // Garante que nenhuma tecla fique presa se o stream Input fechar.
                        hub_c.release_all_uinput_keys().await;
                    }
                    StreamKind::Clipboard => {
                        if let Err(e) = handle_incoming_clipboard(recv, &hub_c, &pname).await {
                            debug!("falha ao receber clipboard de {}: {}", pname, e);
                        }
                    }
                    _ => {
                        debug!("stream unidirecional inesperado: {:?}", kind);
                    }
                }
            });
        }
    });

    // Task de recepção de streams bidirecionais (`FileTransfer` em streaming direto para disco).
    let bi_conn = conn.clone();
    let bi_hub = hub.clone();
    let bi_peer_id = peer_id.clone();
    let bi_peer_name = peer_hostname.clone();
    let bi_accept_task = tokio::spawn(async move {
        while let Ok((send, mut recv)) = bi_conn.accept_bi().await {
            let hub_c = bi_hub.clone();
            let pid = bi_peer_id.clone();
            let pname = bi_peer_name.clone();
            tokio::spawn(async move {
                let mut tag = [0u8; 1];
                if recv.read_exact(&mut tag).await.is_err() {
                    return;
                }
                if StreamKind::from_byte(tag[0]) != Some(StreamKind::FileTransfer) {
                    return;
                }
                if !hub_c.is_peer_fully_trusted(&pid).await {
                    warn!("FileTransfer rejeitado de peer não confiado ({})", pid);
                    return;
                }
                let downloads_dir = hub_c.downloads_dir().await;
                let cancel_reg = hub_c.cancel_registry();
                let progress_hub = hub_c.clone();
                let _ = receive_file_streaming(
                    send,
                    recv,
                    pid,
                    pname,
                    downloads_dir,
                    cancel_reg,
                    move |status| {
                        let h = progress_hub.clone();
                        tokio::spawn(async move {
                            h.record_transfer_status(status).await;
                        });
                    },
                )
                .await;
            });
        }
    });

    // Loop de leitura do stream `Control`.
    loop {
        match read_bincode_frame::<_, ControlMessage>(&mut ctrl_recv, MAX_CONTROL_FRAME_BYTES).await
        {
            Ok(msg) => match msg {
                ControlMessage::PairingApproved => {
                    info!("peer {} ({}) aprovou o pareamento", peer_hostname, peer_id);
                    hub.mark_remote_trusted(&peer_id).await;
                }
                ControlMessage::PairingRejected { reason } => {
                    warn!(
                        "peer {} ({}) rejeitou o pareamento: {}",
                        peer_hostname, peer_id, reason
                    );
                    hub.emit_notice(
                        "warn",
                        format!("Pareamento rejeitado por {peer_hostname}: {reason}"),
                    )
                    .await;
                    conn.close(5u32.into(), b"pairing rejected");
                    break;
                }
                ControlMessage::FocusGrant => {
                    debug!("recebendo controle remoto de {}", peer_hostname);
                }
                ControlMessage::FocusRelease | ControlMessage::ReleaseAllKeys => {
                    hub.release_all_uinput_keys().await;
                }
                ControlMessage::Heartbeat { timestamp_ms } => {
                    let _ = ctrl_tx.send(ControlMessage::HeartbeatAck { timestamp_ms });
                }
                ControlMessage::HeartbeatAck { timestamp_ms } => {
                    let rtt = now_millis().saturating_sub(timestamp_ms) as u32;
                    hub.update_peer_rtt(&peer_id, rtt).await;
                }
                ControlMessage::Hello { .. } | ControlMessage::HelloAck { .. } => {}
            },
            Err(_) => break,
        }
    }

    // Limpeza garantida ao encerrar conexão.
    ctrl_write_task.abort();
    input_write_task.abort();
    uni_accept_task.abort();
    bi_accept_task.abort();
    hub.unregister_connection(&peer_id).await;
    Ok(())
}

/// Envia payload de clipboard em um stream dedicado (`StreamKind::Clipboard`, prioridade 20),
/// totalmente isolado do stream `Input` e das transferências de arquivo.
pub async fn send_clipboard_over_quic(
    conn: quinn::Connection,
    origin_device_id: String,
    mime: ClipboardMime,
    blake3_hash: [u8; 32],
    data: Vec<u8>,
) -> Result<()> {
    let mut send = conn.open_uni().await?;
    let _ = send.set_priority(StreamKind::Clipboard.quic_priority());
    send.write_all(&[StreamKind::Clipboard as u8]).await?;

    let header = ClipboardHeader {
        origin_device_id,
        mime,
        blake3_hash,
        byte_len: data.len() as u64,
    };
    write_bincode_frame(&mut send, &header, MAX_CLIPBOARD_HEADER_BYTES).await?;
    send.write_all(&data).await?;
    send.finish()?;
    Ok(())
}

async fn handle_incoming_clipboard(
    mut recv: quinn::RecvStream,
    hub: &Arc<DaemonHub>,
    peer_name: &str,
) -> Result<()> {
    let header: ClipboardHeader = read_bincode_frame(&mut recv, MAX_CLIPBOARD_HEADER_BYTES).await?;
    let max_bytes = hub.clipboard_max_bytes().await as u64;
    if header.byte_len > max_bytes {
        anyhow::bail!(
            "clipboard recebido excede limite máximo ({} > {})",
            header.byte_len,
            max_bytes
        );
    }

    let mut data = vec![0u8; header.byte_len as usize];
    recv.read_exact(&mut data).await?;

    let computed = *blake3::hash(&data).as_bytes();
    if computed != header.blake3_hash {
        anyhow::bail!("hash BLAKE3 do clipboard divergente");
    }

    hub.apply_remote_clipboard(header.mime, &data, computed, peer_name.to_string())
        .await
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

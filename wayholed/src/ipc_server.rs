use anyhow::{Context, Result};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::net::UnixListener;
use tokio::sync::broadcast;
use tracing::{debug, info, warn};
use wayhole_core::framing::{read_json_frame, write_json_frame};
use wayhole_core::ipc::MAX_IPC_FRAME_BYTES;
use wayhole_core::{IpcEvent, IpcRequest};

use crate::daemon::DaemonHub;

/// Inicia o servidor IPC em Unix domain socket para comunicação com a GUI sem privilégios.
pub async fn start_ipc_server(socket_path: PathBuf, hub: Arc<DaemonHub>) -> Result<()> {
    if let Some(parent) = socket_path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    if socket_path.exists() {
        let _ = tokio::fs::remove_file(&socket_path).await;
    }

    let listener = UnixListener::bind(&socket_path)
        .with_context(|| format!("falha ao abrir Unix socket em {}", socket_path.display()))?;

    // Permite conexão do usuário local / grupo wayhole se configurado.
    let _ = std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o660));
    info!("servidor IPC Unix socket ativo em {}", socket_path.display());

    tokio::spawn(async move {
        loop {
            match listener.accept().await {
                Ok((stream, _addr)) => {
                    let hub_clone = hub.clone();
                    tokio::spawn(async move {
                        if let Err(e) = handle_ipc_client(stream, hub_clone).await {
                            debug!("cliente IPC desconectado: {e}");
                        }
                    });
                }
                Err(e) => {
                    warn!("erro ao aceitar cliente IPC: {e}");
                }
            }
        }
    });

    Ok(())
}

async fn handle_ipc_client(
    stream: tokio::net::UnixStream,
    hub: Arc<DaemonHub>,
) -> Result<()> {
    let (mut reader, mut writer) = stream.into_split();
    let mut events_rx = hub.subscribe_ipc();

    // Envia snapshot inicial imediatamente ao conectar.
    let snapshot = hub.build_snapshot().await;
    write_json_frame(&mut writer, &IpcEvent::StateSnapshot(snapshot), MAX_IPC_FRAME_BYTES).await?;

    let write_task = tokio::spawn(async move {
        loop {
            match events_rx.recv().await {
                Ok(event) => {
                    if write_json_frame(&mut writer, &event, MAX_IPC_FRAME_BYTES)
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(n)) => {
                    debug!("cliente IPC atrasado em {n} eventos; continuando");
                }
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    });

    loop {
        match read_json_frame::<_, IpcRequest>(&mut reader, MAX_IPC_FRAME_BYTES).await {
            Ok(req) => {
                hub.handle_ipc_request(req).await;
            }
            Err(_) => break,
        }
    }

    write_task.abort();
    Ok(())
}

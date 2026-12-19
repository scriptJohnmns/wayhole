mod clipboard;
mod daemon;
mod discovery;
mod input;
mod ipc_server;
mod network;
mod tls;
mod transfer;

use anyhow::Result;
use clap::Parser;
use std::path::PathBuf;
use std::sync::Arc;
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;
use wayhole_core::WayholeConfig;

use crate::daemon::DaemonHub;
use crate::discovery::start_mdns;
use crate::ipc_server::start_ipc_server;
use crate::network::QuicNetwork;
use crate::tls::LocalIdentity;

#[derive(Debug, Parser)]
#[command(
    name = "wayholed",
    about = "Daemon privilegiado do wayhole (evdev + EVIOCGRAB + uinput, QUIC, mDNS, clipboard e streaming BLAKE3)"
)]
struct Cli {
    /// Caminho do arquivo de configuração TOML.
    #[arg(long)]
    config: Option<PathBuf>,

    /// Sobrescreve a porta UDP/QUIC de escuta.
    #[arg(long)]
    port: Option<u16>,

    /// Sobrescreve o caminho do Unix domain socket IPC.
    #[arg(long)]
    socket: Option<PathBuf>,

    /// Sobrescreve o diretório de identidade TLS (cert.der / key.pkcs8.der).
    #[arg(long)]
    identity_dir: Option<PathBuf>,

    /// Sobrescreve o diretório de downloads recebidos.
    #[arg(long)]
    downloads_dir: Option<PathBuf>,

    /// Sobrescreve o hostname anunciado via mDNS/QUIC.
    #[arg(long)]
    hostname: Option<String>,

    /// Desabilita captura evdev e injeção uinput (útil para testes sem acesso a /dev/input).
    #[arg(long)]
    no_evdev: bool,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let cli = Cli::parse();
    let config_path = cli
        .config
        .unwrap_or_else(WayholeConfig::default_config_path);
    let mut config = WayholeConfig::load_or_create(&config_path)?;

    if let Some(port) = cli.port {
        config.listen_port = port;
    }
    if let Some(sock) = cli.socket {
        config.socket_path = sock;
    }
    if let Some(id_dir) = cli.identity_dir {
        config.identity_dir = id_dir;
    }
    if let Some(dl_dir) = cli.downloads_dir {
        config.downloads_dir = dl_dir;
    }
    if let Some(host) = cli.hostname {
        config.hostname = host;
    }

    let identity =
        LocalIdentity::load_or_generate(&config.identity_dir, &config.device_id, &config.hostname)?;

    info!(
        "wayholed iniciando | host='{}' | id={} | fingerprint={} ({})",
        config.hostname,
        &config.device_id[..8.min(config.device_id.len())],
        identity.fingerprint_sha256,
        identity.short_code
    );

    let listen_port = config.listen_port;
    let socket_path = config.socket_path.clone();
    let local_id = config.device_id.clone();
    let hostname = config.hostname.clone();
    let short_code = identity.short_code.clone();

    let (hub, mut capture_rx, mut clip_rx) =
        DaemonHub::new(config, config_path, identity.clone(), cli.no_evdev);

    // 1. Transporte QUIC (TLS 1.3 + mTLS)
    let quic = Arc::new(QuicNetwork::bind(listen_port, &identity)?);
    hub.set_network(quic.clone()).await;
    quic.spawn_accept_loop(hub.clone());

    // 2. Descoberta na LAN via mDNS (_wayhole._udp.local.)
    let mdns_handle = match start_mdns(local_id, hostname, listen_port, short_code) {
        Ok((handle, mut disc_rx)) => {
            let disc_hub = hub.clone();
            tokio::spawn(async move {
                while let Some(ev) = disc_rx.recv().await {
                    disc_hub.handle_discovery_event_arc(ev).await;
                }
            });
            Some(handle)
        }
        Err(e) => {
            warn!("mDNS indisponível ({e}); conexões manuais por IP:porta continuam ativas");
            None
        }
    };

    // 3. Servidor IPC Unix domain socket para `wayhole-gui` sem privilégios
    start_ipc_server(socket_path.clone(), hub.clone()).await?;

    // 4. Loop de eventos evdev (hotkeys + frames de input no canal QUIC dedicado)
    let input_hub = hub.clone();
    tokio::spawn(async move {
        while let Some(ev) = capture_rx.recv().await {
            input_hub.handle_capture_event(ev).await;
        }
    });

    // 5. Loop de propagação de clipboard local (com anti-eco BLAKE3 e filtro de senhas)
    let clip_hub = hub.clone();
    tokio::spawn(async move {
        while let Some(change) = clip_rx.recv().await {
            clip_hub.broadcast_local_clipboard(change).await;
        }
    });

    // Aguarda sinal de encerramento (SIGINT ou SIGTERM) garantindo liberação de EVIOCGRAB.
    wait_for_shutdown_signal().await;
    info!("sinal de encerramento recebido; liberando dispositivos e conexões...");

    hub.shutdown().await;
    if let Some(h) = mdns_handle {
        h.shutdown();
    }
    let _ = tokio::fs::remove_file(&socket_path).await;
    info!("wayholed encerrado com segurança.");
    Ok(())
}

async fn wait_for_shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}

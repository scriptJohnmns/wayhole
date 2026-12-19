mod app;
mod breeze_theme;
mod drop_widget;
mod ipc_client;

use anyhow::{bail, Result};
use clap::Parser;
use eframe::egui;
use std::fs;
use std::path::PathBuf;
use tracing_subscriber::EnvFilter;
use wayhole_core::WayholeConfig;

use crate::app::WayholeApp;

#[derive(Debug, Parser)]
#[command(
    name = "wayhole-gui",
    about = "Interface gráfica sem privilégios do wayhole (painel de controle + Drop Widget flutuante)"
)]
struct Cli {
    /// Caminho do Unix domain socket exposto pelo `wayholed`.
    #[arg(long)]
    socket: Option<PathBuf>,

    /// Abre diretamente como Drop Widget flutuante compacto (Always-On-Top).
    #[arg(long)]
    drop_widget: bool,
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    // Restrição obrigatória de segurança: NUNCA rodar a GUI com privilégios de root.
    let input_group_warning = verify_unprivileged_gui()?;

    let cli = Cli::parse();
    let socket_path = cli.socket.unwrap_or_else(resolve_default_socket_path);

    let viewport = if cli.drop_widget {
        egui::ViewportBuilder::default()
            .with_title("wayhole Drop")
            .with_inner_size([210.0, 215.0])
            .with_min_inner_size([190.0, 195.0])
            .with_always_on_top()
            .with_decorations(false)
            .with_transparent(true)
    } else {
        egui::ViewportBuilder::default()
            .with_title("wayhole")
            .with_inner_size([680.0, 480.0])
            .with_min_inner_size([560.0, 400.0])
    };

    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    let standalone_drop = cli.drop_widget;
    eframe::run_native(
        "wayhole",
        options,
        Box::new(move |cc| {
            Ok(Box::new(WayholeApp::new(
                cc,
                socket_path,
                standalone_drop,
                input_group_warning,
            )))
        }),
    )
    .map_err(|e| anyhow::anyhow!("falha ao iniciar interface gráfica egui/eframe: {e}"))
}

/// Garante que `wayhole-gui` nunca rode como `root` e detecta se o grupo `input` está ativo.
fn verify_unprivileged_gui() -> Result<Option<String>> {
    let status = fs::read_to_string("/proc/self/status").unwrap_or_default();
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("Uid:") {
            let mut parts = rest.split_whitespace();
            let _ruid = parts.next();
            let euid = parts.next().and_then(|s| s.parse::<u32>().ok());
            if euid == Some(0) {
                bail!(
                    "PROIBIDO executar `wayhole-gui` como root (euid=0). \
                     Execute apenas o daemon `wayholed` com acesso a evdev/uinput e rode `wayhole-gui` como usuário comum."
                );
            }
        }
    }

    if let Some(input_gid) = lookup_group_gid("input") {
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("Groups:") {
                let has_input = rest
                    .split_whitespace()
                    .filter_map(|s| s.parse::<u32>().ok())
                    .any(|gid| gid == input_gid);
                if has_input {
                    return Ok(Some(
                        "Aviso de segurança: este processo de GUI herdou o grupo 'input'. \
                         Para isolamento estrito, rode `wayholed` via systemd com usuário dedicado e remova seu usuário gráfico do grupo 'input'."
                            .to_string(),
                    ));
                }
            }
        }
    }

    Ok(None)
}

fn resolve_default_socket_path() -> PathBuf {
    let system_sock = PathBuf::from("/run/wayhole/wayholed.sock");
    if system_sock.exists()
        || PathBuf::from("/run/wayhole").exists()
        || PathBuf::from("/etc/systemd/system/wayholed.service").exists()
    {
        return system_sock;
    }
    WayholeConfig::default_socket_path()
}

fn lookup_group_gid(group_name: &str) -> Option<u32> {
    let content = fs::read_to_string("/etc/group").ok()?;
    for line in content.lines() {
        let mut parts = line.split(':');
        let name = parts.next()?;
        let _pw = parts.next()?;
        let gid = parts.next()?.parse::<u32>().ok()?;
        if name == group_name {
            return Some(gid);
        }
    }
    None
}

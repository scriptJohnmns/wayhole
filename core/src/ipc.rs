use crate::config::ScreenLayout;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Limite de tamanho de frame JSON no Unix socket local IPC (4 MiB).
pub const MAX_IPC_FRAME_BYTES: usize = 4 * 1024 * 1024;

/// Comandos enviados pela GUI sem privilégios (`wayhole-gui`) ao daemon (`wayholed`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum IpcRequest {
    GetSnapshot,
    /// Alterna o foco KVM para `Some(peer_id)` ou retorna para a máquina local (`None`).
    SwitchFocus {
        target_peer_id: Option<String>,
    },
    /// Solta imediatamente `EVIOCGRAB`, zera teclas presas e retorna o foco para local.
    EmergencyRelease,
    /// Inicia conexão QUIC manual para um endereço `ip:porta`.
    ConnectPeer {
        addr: String,
    },
    /// Aprova e pina o fingerprint SHA-256 de um peer em pareamento pendente.
    ApprovePairing {
        peer_id: String,
        fingerprint_sha256: String,
    },
    /// Rejeita um peer em pareamento pendente e encerra a conexão.
    RejectPairing {
        peer_id: String,
        fingerprint_sha256: String,
    },
    /// Remove um peer da lista de confiança e desconecta.
    RevokePeer {
        peer_id: String,
    },
    /// Envia arquivos em streaming direto do disco para o peer especificado.
    SendFiles {
        peer_id: String,
        paths: Vec<PathBuf>,
    },
    /// Cancela uma transferência de arquivo em andamento.
    CancelTransfer {
        transfer_id: u64,
    },
    /// Liga ou desliga a sincronização de clipboard compartilhado.
    SetClipboardEnabled {
        enabled: bool,
    },
    /// Liga ou desliga o filtro de senhas no clipboard.
    SetPasswordFilterEnabled {
        enabled: bool,
    },
    /// Atualiza papel (Host/Cliente) e posicionamento espacial dos monitores/peers.
    UpdateLayout {
        layout: ScreenLayout,
    },
    /// Informa ao daemon as variáveis da sessão gráfica Wayland do usuário para `wl-paste`/`wl-copy`.
    RegisterSessionEnv {
        wayland_display: Option<String>,
        xdg_runtime_dir: Option<String>,
    },
}

/// Eventos transmitidos em tempo real do daemon (`wayholed`) para a GUI (`wayhole-gui`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum IpcEvent {
    StateSnapshot(DaemonState),
    PeerUpdated(PeerInfo),
    PeerRemoved { peer_id: String },
    PairingRequested(PendingPairing),
    PairingResolved { peer_id: String, approved: bool },
    FocusChanged { active_target_peer_id: Option<String> },
    TransferProgress(TransferStatus),
    ClipboardSynced(ClipboardEventInfo),
    SettingsUpdated {
        clipboard_enabled: bool,
        password_filter_enabled: bool,
    },
    LayoutUpdated(ScreenLayout),
    Notice {
        level: String,
        message: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct DaemonState {
    pub device_id: String,
    pub hostname: String,
    pub listen_port: u16,
    pub local_fingerprint_sha256: String,
    pub local_short_code: String,
    pub switch_hotkey: String,
    pub emergency_hotkey: String,
    pub active_focus_peer_id: Option<String>,
    pub clipboard_enabled: bool,
    pub password_filter_enabled: bool,
    pub downloads_dir: PathBuf,
    pub layout: ScreenLayout,
    pub input_status: InputBackendStatus,
    pub peers: Vec<PeerInfo>,
    pub pending_pairings: Vec<PendingPairing>,
    pub transfers: Vec<TransferStatus>,
    pub recent_clipboard: Vec<ClipboardEventInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct InputBackendStatus {
    pub evdev_devices_found: usize,
    pub uinput_ready: bool,
    pub grabbed: bool,
    pub warning: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PeerTrustState {
    Discovered,
    PendingPairing,
    Trusted,
    FingerprintMismatch,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeerInfo {
    pub peer_id: String,
    pub hostname: String,
    pub addresses: Vec<String>,
    pub connected: bool,
    pub trust: PeerTrustState,
    pub fingerprint_sha256: Option<String>,
    pub short_code: Option<String>,
    pub rtt_ms: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingPairing {
    pub peer_id: String,
    pub hostname: String,
    pub remote_addr: String,
    pub fingerprint_sha256: String,
    pub short_code: String,
    pub incoming: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TransferDirection {
    Upload,
    Download,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TransferState {
    InProgress,
    Verifying,
    Completed,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransferStatus {
    pub transfer_id: u64,
    pub peer_id: String,
    pub peer_name: String,
    pub file_name: String,
    pub direction: TransferDirection,
    pub bytes_transferred: u64,
    pub total_bytes: u64,
    pub speed_bytes_per_sec: u64,
    pub state: TransferState,
    pub blake3_hex: Option<String>,
    pub saved_path: Option<PathBuf>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClipboardEventInfo {
    pub mime: String,
    pub bytes: usize,
    pub direction: TransferDirection,
    pub peer_name: String,
    pub timestamp_unix: u64,
    pub blake3_prefix: String,
}

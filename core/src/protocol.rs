use serde::{Deserialize, Serialize};

/// Versão atual do protocolo de rede do `wayhole`.
pub const PROTOCOL_VERSION: u16 = 1;

/// Identificador ALPN negociado no handshake TLS 1.3 / QUIC.
pub const ALPN_WAYHOLE: &[u8] = b"wayhole/1";

/// Serviço mDNS anunciado na LAN.
pub const MDNS_SERVICE_TYPE: &str = "_wayhole._udp.local.";

/// Tamanho fixo de chunk para streaming de arquivos direto do disco (64 KiB).
pub const FILE_CHUNK_SIZE: usize = 64 * 1024;

/// Limites máximos de frame por tipo de canal.
pub const MAX_CONTROL_FRAME_BYTES: usize = 256 * 1024;
pub const MAX_INPUT_FRAME_BYTES: usize = 64 * 1024;
pub const MAX_CLIPBOARD_HEADER_BYTES: usize = 64 * 1024;
pub const MAX_FILE_HEADER_BYTES: usize = 64 * 1024;
pub const DEFAULT_MAX_CLIPBOARD_BYTES: usize = 32 * 1024 * 1024; // 32 MiB

/// Separação estrita de canais QUIC.
///
/// Cada stream aberto em uma conexão QUIC começa com 1 byte indicando `StreamKind`,
/// garantindo isolamento total entre eventos de mouse/teclado (`Input`), controle (`Control`),
/// clipboard (`Clipboard`) e transferências de arquivo (`FileTransfer`).
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StreamKind {
    /// Handshake, pareamento, troca de foco e heartbeat.
    Control = 1,
    /// Canal EXCLUSIVO de ultra-baixa latência para eventos evdev (mouse/teclado).
    Input = 2,
    /// Canal dedicado para sincronização de clipboard (texto UTF-8 e imagens PNG).
    Clipboard = 3,
    /// Canal dedicado de baixa prioridade para streaming de arquivos com hash BLAKE3.
    FileTransfer = 4,
}

impl StreamKind {
    /// Prioridade QUIC associada a cada canal.
    /// `Input` sempre tem a maior prioridade para o cursor nunca travar durante uploads grandes.
    pub fn quic_priority(self) -> i32 {
        match self {
            StreamKind::Input => 100,
            StreamKind::Control => 80,
            StreamKind::Clipboard => 20,
            StreamKind::FileTransfer => -10,
        }
    }

    pub fn from_byte(b: u8) -> Option<Self> {
        match b {
            1 => Some(Self::Control),
            2 => Some(Self::Input),
            3 => Some(Self::Clipboard),
            4 => Some(Self::FileTransfer),
            _ => None,
        }
    }
}

/// Mensagens trafegadas no stream `StreamKind::Control`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ControlMessage {
    Hello {
        protocol_version: u16,
        device_id: String,
        hostname: String,
    },
    HelloAck {
        trusted: bool,
        pairing_pending: bool,
        device_id: String,
        hostname: String,
        reason: Option<String>,
    },
    /// Informa que o pareamento deste lado foi aprovado pelo usuário.
    PairingApproved,
    /// Informa que o pareamento foi rejeitado pelo usuário.
    PairingRejected { reason: String },
    /// Informa ao peer remoto que ele está recebendo controle de teclado/mouse.
    FocusGrant,
    /// Informa ao peer remoto que o controle voltou ao host local.
    FocusRelease,
    /// Instrui o peer remoto a soltar imediatamente todas as teclas/botões pressionados no uinput.
    ReleaseAllKeys,
    /// Medição de latência e keep-alive lógico.
    Heartbeat { timestamp_ms: u64 },
    HeartbeatAck { timestamp_ms: u64 },
}

/// Evento `evdev` bruto compacto (espelha `input_event` do kernel Linux).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawInputEvent {
    pub event_type: u16,
    pub code: u16,
    pub value: i32,
}

/// Lote atômico de eventos `evdev` até `SYN_REPORT`, trafegado exclusivamente no stream `Input`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputFrame {
    pub seq: u64,
    pub events: Vec<RawInputEvent>,
}

/// MIME types suportados no clipboard compartilhado.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClipboardMime {
    TextUtf8,
    ImagePng,
}

impl ClipboardMime {
    pub fn as_mime_str(self) -> &'static str {
        match self {
            ClipboardMime::TextUtf8 => "text/plain;charset=utf-8",
            ClipboardMime::ImagePng => "image/png",
        }
    }

    pub fn from_mime_str(mime: &str) -> Option<Self> {
        let lower = mime.trim().to_ascii_lowercase();
        if lower == "image/png" {
            Some(Self::ImagePng)
        } else if lower.starts_with("text/plain") || lower == "utf8_string" {
            Some(Self::TextUtf8)
        } else {
            None
        }
    }
}

/// Cabeçalho enviado no início de um stream `StreamKind::Clipboard`.
/// Seguido diretamente por `byte_len` bytes crus do payload (sem dupla serialização).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClipboardHeader {
    pub origin_device_id: String,
    pub mime: ClipboardMime,
    pub blake3_hash: [u8; 32],
    pub byte_len: u64,
}

/// Cabeçalho enviado no início de um stream `StreamKind::FileTransfer`.
/// Seguido por `total_size` bytes em streaming direto do disco, e depois por `FileTrailer`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileOfferHeader {
    pub transfer_id: u64,
    pub file_name: String,
    pub total_size: u64,
    pub chunk_size: u32,
}

/// Trailer enviado após o último byte do arquivo com o hash BLAKE3 calculado durante o streaming.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileTrailer {
    pub blake3_hash: [u8; 32],
    pub bytes_sent: u64,
}

/// Resposta enviada pelo receptor no stream bidirecional `FileTransfer` após validar o BLAKE3.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileTransferAck {
    pub transfer_id: u64,
    pub verified: bool,
    pub computed_hash: [u8; 32],
    pub saved_file_name: Option<String>,
    pub error: Option<String>,
}

//! `wayhole-core`: protocolo binário, framing, bitmask de teclas, IPC e configuração
//! compartilhados entre `wayholed` (daemon) e `wayhole-gui` (interface sem privilégios).

pub mod config;
pub mod framing;
pub mod ipc;
pub mod keymask;
pub mod protocol;

pub use config::{
    detect_primary_screen_resolution, format_fingerprint, sha256_fingerprint,
    short_verification_code, DeviceRole, ScreenEdge, ScreenLayout, TrustedPeer, WayholeConfig,
};
pub use ipc::{
    ClipboardEventInfo, DaemonState, InputBackendStatus, IpcEvent, IpcRequest, PeerInfo,
    PeerTrustState, PendingPairing, TransferDirection, TransferState, TransferStatus,
};
pub use keymask::{HotkeyBinding, KeyStateMask, Modifier};
pub use protocol::{
    ClipboardHeader, ClipboardMime, ControlMessage, FileOfferHeader, FileTrailer, FileTransferAck,
    InputFrame, RawInputEvent, StreamKind, ALPN_WAYHOLE, MDNS_SERVICE_TYPE, PROTOCOL_VERSION,
};

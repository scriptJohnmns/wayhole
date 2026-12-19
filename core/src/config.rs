use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use thiserror::Error;
use uuid::Uuid;

pub const DEFAULT_PORT: u16 = 42420;

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("failed to parse config TOML: {0}")]
    TomlDe(#[from] toml::de::Error),
    #[error("failed to serialize config TOML: {0}")]
    TomlSer(#[from] toml::ser::Error),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrustedPeer {
    pub peer_id: String,
    pub hostname: String,
    pub fingerprint_sha256: String,
    pub added_at_unix: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ScreenEdge {
    Left,
    Right,
    Top,
    Bottom,
}

impl ScreenEdge {
    pub fn opposite(self) -> Self {
        match self {
            ScreenEdge::Left => ScreenEdge::Right,
            ScreenEdge::Right => ScreenEdge::Left,
            ScreenEdge::Top => ScreenEdge::Bottom,
            ScreenEdge::Bottom => ScreenEdge::Top,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ScreenEdge::Left => "Esquerda",
            ScreenEdge::Right => "Direita",
            ScreenEdge::Top => "Acima",
            ScreenEdge::Bottom => "Abaixo",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum DeviceRole {
    /// Pode enviar input (Host/Servidor) e também receber input de outros peers (Cliente).
    #[default]
    HostAndClient,
    /// Apenas envia teclado/mouse físico para os clientes configurados.
    HostOnly,
    /// Apenas recebe teclado/mouse remoto via `/dev/uinput`.
    ClientOnly,
}

/// Posicionamento espacial dos peers ao redor desta máquina (estilo Barrier / Input Leap).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenLayout {
    #[serde(default)]
    pub role: DeviceRole,
    #[serde(default = "default_true")]
    pub edge_switching_enabled: bool,
    #[serde(default = "detect_primary_screen_width")]
    pub screen_width: u32,
    #[serde(default = "detect_primary_screen_height")]
    pub screen_height: u32,
    #[serde(default = "default_edge_resistance")]
    pub edge_resistance_px: u32,
    #[serde(default)]
    pub left_peer_id: Option<String>,
    #[serde(default)]
    pub right_peer_id: Option<String>,
    #[serde(default)]
    pub top_peer_id: Option<String>,
    #[serde(default)]
    pub bottom_peer_id: Option<String>,
}

fn default_true() -> bool {
    true
}

fn default_edge_resistance() -> u32 {
    35
}

impl Default for ScreenLayout {
    fn default() -> Self {
        let (w, h) = detect_primary_screen_resolution();
        Self {
            role: DeviceRole::HostAndClient,
            edge_switching_enabled: true,
            screen_width: w,
            screen_height: h,
            edge_resistance_px: default_edge_resistance(),
            left_peer_id: None,
            right_peer_id: None,
            top_peer_id: None,
            bottom_peer_id: None,
        }
    }
}

impl ScreenLayout {
    pub fn peer_at(&self, edge: ScreenEdge) -> Option<&str> {
        match edge {
            ScreenEdge::Left => self.left_peer_id.as_deref(),
            ScreenEdge::Right => self.right_peer_id.as_deref(),
            ScreenEdge::Top => self.top_peer_id.as_deref(),
            ScreenEdge::Bottom => self.bottom_peer_id.as_deref(),
        }
    }

    pub fn set_peer_at(&mut self, edge: ScreenEdge, peer_id: Option<String>) {
        // Evita o mesmo peer duplicado em duas bordas ao mesmo tempo.
        if let Some(ref pid) = peer_id {
            if self.left_peer_id.as_deref() == Some(pid.as_str()) {
                self.left_peer_id = None;
            }
            if self.right_peer_id.as_deref() == Some(pid.as_str()) {
                self.right_peer_id = None;
            }
            if self.top_peer_id.as_deref() == Some(pid.as_str()) {
                self.top_peer_id = None;
            }
            if self.bottom_peer_id.as_deref() == Some(pid.as_str()) {
                self.bottom_peer_id = None;
            }
        }
        match edge {
            ScreenEdge::Left => self.left_peer_id = peer_id,
            ScreenEdge::Right => self.right_peer_id = peer_id,
            ScreenEdge::Top => self.top_peer_id = peer_id,
            ScreenEdge::Bottom => self.bottom_peer_id = peer_id,
        }
    }

    pub fn edge_of_peer(&self, peer_id: &str) -> Option<ScreenEdge> {
        if self.left_peer_id.as_deref() == Some(peer_id) {
            Some(ScreenEdge::Left)
        } else if self.right_peer_id.as_deref() == Some(peer_id) {
            Some(ScreenEdge::Right)
        } else if self.top_peer_id.as_deref() == Some(peer_id) {
            Some(ScreenEdge::Top)
        } else if self.bottom_peer_id.as_deref() == Some(peer_id) {
            Some(ScreenEdge::Bottom)
        } else {
            None
        }
    }
}

/// Detecta a resolução do monitor principal diretamente pelo sysfs DRM do kernel Linux
/// (`/sys/class/drm/card*-*/modes`), sem nenhuma dependência de X11/Wayland/portal.
pub fn detect_primary_screen_resolution() -> (u32, u32) {
    if let Ok(entries) = fs::read_dir("/sys/class/drm") {
        let mut best: Option<(u32, u32)> = None;
        for entry in entries.flatten() {
            let modes_path = entry.path().join("modes");
            if let Ok(content) = fs::read_to_string(modes_path) {
                if let Some(first_line) = content.lines().next() {
                    if let Some((w_str, h_str)) = first_line.trim().split_once('x') {
                        if let (Ok(w), Ok(h)) = (w_str.parse::<u32>(), h_str.parse::<u32>()) {
                            if w >= 640 && h >= 480 {
                                best = Some((w, h));
                                break;
                            }
                        }
                    }
                }
            }
        }
        if let Some(res) = best {
            return res;
        }
    }
    (1920, 1080)
}

fn detect_primary_screen_width() -> u32 {
    detect_primary_screen_resolution().0
}

fn detect_primary_screen_height() -> u32 {
    detect_primary_screen_resolution().1
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WayholeConfig {
    pub device_id: String,
    pub hostname: String,
    pub listen_port: u16,
    pub socket_path: PathBuf,
    pub downloads_dir: PathBuf,
    pub identity_dir: PathBuf,
    pub switch_hotkey: String,
    pub emergency_hotkey: String,
    pub clipboard_enabled: bool,
    pub password_filter_enabled: bool,
    pub clipboard_max_bytes: usize,
    #[serde(default)]
    pub layout: ScreenLayout,
    #[serde(default)]
    pub trusted_peers: Vec<TrustedPeer>,
}

impl WayholeConfig {
    pub fn default_config_path() -> PathBuf {
        dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("wayhole")
            .join("config.toml")
    }

    pub fn default_socket_path() -> PathBuf {
        if let Ok(runtime_dir) = std::env::var("XDG_RUNTIME_DIR") {
            if !runtime_dir.trim().is_empty() {
                return PathBuf::from(runtime_dir)
                    .join("wayhole")
                    .join("wayholed.sock");
            }
        }
        PathBuf::from("/tmp/wayhole/wayholed.sock")
    }

    pub fn default_downloads_dir() -> PathBuf {
        dirs::download_dir()
            .unwrap_or_else(|| dirs::home_dir().unwrap_or_else(|| PathBuf::from(".")))
            .join("wayhole")
    }

    pub fn default_identity_dir() -> PathBuf {
        dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("wayhole")
            .join("identity")
    }

    pub fn new_default() -> Self {
        let hostname = detect_hostname();
        Self {
            device_id: Uuid::new_v4().to_string(),
            hostname,
            listen_port: DEFAULT_PORT,
            socket_path: Self::default_socket_path(),
            downloads_dir: Self::default_downloads_dir(),
            identity_dir: Self::default_identity_dir(),
            switch_hotkey: "ScrollLock".to_string(),
            emergency_hotkey: "Ctrl+Alt+Esc".to_string(),
            clipboard_enabled: true,
            password_filter_enabled: true,
            clipboard_max_bytes: crate::protocol::DEFAULT_MAX_CLIPBOARD_BYTES,
            layout: ScreenLayout::default(),
            trusted_peers: Vec::new(),
        }
    }

    pub fn load_or_create(path: &Path) -> Result<Self, ConfigError> {
        if path.exists() {
            let content = fs::read_to_string(path)?;
            let cfg: Self = toml::from_str(&content)?;
            Ok(cfg)
        } else {
            let mut cfg = Self::new_default();
            if let Some(parent) = path.parent() {
                if !parent.as_os_str().is_empty() {
                    cfg.identity_dir = parent.join("identity");
                }
            }
            cfg.save(path)?;
            Ok(cfg)
        }
    }

    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let serialized = toml::to_string_pretty(self)?;
        let tmp = path.with_extension("toml.tmp");
        fs::write(&tmp, serialized)?;
        fs::rename(&tmp, path)?;
        Ok(())
    }

    pub fn find_trusted_by_peer_id(&self, peer_id: &str) -> Option<&TrustedPeer> {
        self.trusted_peers.iter().find(|p| p.peer_id == peer_id)
    }

    pub fn find_trusted_by_fingerprint(&self, fp: &str) -> Option<&TrustedPeer> {
        self.trusted_peers
            .iter()
            .find(|p| p.fingerprint_sha256.eq_ignore_ascii_case(fp))
    }

    pub fn upsert_trusted_peer(&mut self, peer: TrustedPeer) {
        if let Some(existing) = self
            .trusted_peers
            .iter_mut()
            .find(|p| p.peer_id == peer.peer_id)
        {
            *existing = peer;
        } else {
            self.trusted_peers.push(peer);
        }
    }

    pub fn remove_trusted_peer(&mut self, peer_id: &str) -> bool {
        let before = self.trusted_peers.len();
        self.trusted_peers.retain(|p| p.peer_id != peer_id);
        self.trusted_peers.len() != before
    }
}

fn detect_hostname() -> String {
    if let Ok(raw) = fs::read_to_string("/etc/hostname") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    std::env::var("HOSTNAME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "linux-host".to_string())
}

/// Calcula o digest SHA-256 (32 bytes) de um certificado DER.
pub fn sha256_fingerprint(der: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(der);
    let result = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&result);
    out
}

/// Formata um SHA-256 em pares hexadecimais separados por `:` (ex: `A1:B2:...`).
pub fn format_fingerprint(digest: &[u8; 32]) -> String {
    digest
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(":")
}

/// Gera um código curto de 8 caracteres hexadecimais (`XXXX-XXXX`) para verificação rápida na GUI.
pub fn short_verification_code(fingerprint_colon_hex: &str) -> String {
    let clean: String = fingerprint_colon_hex
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .take(8)
        .collect();
    if clean.len() == 8 {
        format!("{}-{}", &clean[..4], &clean[4..8]).to_ascii_uppercase()
    } else {
        clean.to_ascii_uppercase()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_formatting_and_short_code() {
        let fp = sha256_fingerprint(b"wayhole-test-cert");
        let formatted = format_fingerprint(&fp);
        assert_eq!(formatted.split(':').count(), 32);
        let short = short_verification_code(&formatted);
        assert_eq!(short.len(), 9);
        assert_eq!(&short[4..5], "-");
    }
}

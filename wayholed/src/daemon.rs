use anyhow::Result;
use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::{broadcast, mpsc, Mutex, RwLock};
use tracing::{debug, info, warn};
use wayhole_core::{
    short_verification_code, ClipboardEventInfo, ClipboardMime, ControlMessage, DaemonState,
    DeviceRole, HotkeyBinding, InputBackendStatus, InputFrame, IpcEvent, IpcRequest, PeerInfo,
    PeerTrustState, PendingPairing, ScreenEdge, TransferDirection, TransferStatus, TrustedPeer,
    WayholeConfig,
};

use crate::clipboard::{ClipboardManager, LocalClipboardChange};
use crate::discovery::DiscoveryEvent;
use crate::input::capture::EvdevCaptureController;
use crate::input::uinput::VirtualInputInjector;
use crate::input::CaptureEvent;
use crate::network::{send_clipboard_over_quic, QuicNetwork};
use crate::tls::LocalIdentity;
use crate::transfer::{next_transfer_id, send_file_streaming, TransferCancellationRegistry};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrustCheckResult {
    Trusted,
    PendingPairing,
    Mismatch,
}

#[derive(Clone)]
pub struct PeerConnectionHandle {
    pub peer_id: String,
    pub hostname: String,
    pub remote_addr: String,
    pub fingerprint_sha256: String,
    pub conn: quinn::Connection,
    pub ctrl_tx: mpsc::UnboundedSender<ControlMessage>,
    pub input_tx: mpsc::Sender<InputFrame>,
    pub local_trusted: bool,
    pub remote_trusted: bool,
}

impl PeerConnectionHandle {
    pub fn is_fully_trusted(&self) -> bool {
        self.local_trusted && self.remote_trusted
    }
}

struct DiscoveredPeer {
    hostname: String,
    addresses: Vec<String>,
    short_fp: Option<String>,
}

struct InnerState {
    config: WayholeConfig,
    config_path: PathBuf,
    discovered: HashMap<String, DiscoveredPeer>,
    connections: HashMap<String, PeerConnectionHandle>,
    pending_pairings: HashMap<String, PendingPairing>,
    peer_rtts: HashMap<String, u32>,
    active_focus_peer_id: Option<String>,
    last_focus_peer_id: Option<String>,
    transfers: VecDeque<TransferStatus>,
    recent_clipboard: VecDeque<ClipboardEventInfo>,
    input_status: InputBackendStatus,
}

pub struct DaemonHub {
    identity: LocalIdentity,
    state: RwLock<InnerState>,
    ipc_tx: broadcast::Sender<IpcEvent>,
    clipboard: ClipboardManager,
    cancel_registry: TransferCancellationRegistry,
    capture: Mutex<Option<EvdevCaptureController>>,
    uinput: Mutex<Option<VirtualInputInjector>>,
    network: RwLock<Option<Arc<QuicNetwork>>>,
}

impl DaemonHub {
    pub fn new(
        config: WayholeConfig,
        config_path: PathBuf,
        identity: LocalIdentity,
        no_evdev: bool,
    ) -> (Arc<Self>, mpsc::UnboundedReceiver<CaptureEvent>, mpsc::UnboundedReceiver<LocalClipboardChange>) {
        let (ipc_tx, _) = broadcast::channel(512);
        let clipboard = ClipboardManager::new(
            config.clipboard_enabled,
            config.password_filter_enabled,
            config.clipboard_max_bytes,
        );

        let (capture_tx, capture_rx) = mpsc::unbounded_channel();
        let (clip_tx, clip_rx) = mpsc::unbounded_channel();

        let mut input_status = InputBackendStatus::default();
        let mut capture_ctrl = None;
        let mut uinput_inj = None;

        if !no_evdev {
            let sw_hk = HotkeyBinding::parse(&config.switch_hotkey)
                .unwrap_or_else(|_| HotkeyBinding::parse("ScrollLock").unwrap());
            let em_hk = HotkeyBinding::parse(&config.emergency_hotkey)
                .unwrap_or_else(|_| HotkeyBinding::parse("Ctrl+Alt+Esc").unwrap());

            match EvdevCaptureController::start(sw_hk, em_hk, config.layout.clone(), capture_tx) {
                Ok(ctrl) => {
                    input_status.evdev_devices_found = ctrl.device_count;
                    if ctrl.device_count == 0 {
                        input_status.warning = Some(
                            "Nenhum dispositivo /dev/input/event* acessível. Adicione o usuário ao grupo 'input'."
                                .to_string(),
                        );
                    }
                    capture_ctrl = Some(ctrl);
                }
                Err(e) => {
                    warn!("evdev indisponível: {e}");
                    input_status.warning = Some(format!("evdev indisponível: {e}"));
                }
            }

            match VirtualInputInjector::open() {
                Ok(inj) => {
                    input_status.uinput_ready = true;
                    uinput_inj = Some(inj);
                }
                Err(e) => {
                    warn!("/dev/uinput indisponível: {e}");
                    let msg = format!("/dev/uinput indisponível: {e}");
                    input_status.warning = Some(match input_status.warning {
                        Some(prev) => format!("{prev} | {msg}"),
                        None => msg,
                    });
                }
            }
        } else {
            input_status.warning = Some("Modo --no-evdev ativo (KVM de kernel desabilitado)".to_string());
        }

        clipboard.spawn_watcher(clip_tx);

        let hub = Arc::new(Self {
            identity,
            state: RwLock::new(InnerState {
                config,
                config_path,
                discovered: HashMap::new(),
                connections: HashMap::new(),
                pending_pairings: HashMap::new(),
                peer_rtts: HashMap::new(),
                active_focus_peer_id: None,
                last_focus_peer_id: None,
                transfers: VecDeque::with_capacity(64),
                recent_clipboard: VecDeque::with_capacity(32),
                input_status,
            }),
            ipc_tx,
            clipboard,
            cancel_registry: TransferCancellationRegistry::default(),
            capture: Mutex::new(capture_ctrl),
            uinput: Mutex::new(uinput_inj),
            network: RwLock::new(None),
        });

        (hub, capture_rx, clip_rx)
    }

    pub async fn set_network(&self, net: Arc<QuicNetwork>) {
        *self.network.write().await = Some(net);
    }

    pub fn subscribe_ipc(&self) -> broadcast::Receiver<IpcEvent> {
        self.ipc_tx.subscribe()
    }

    pub fn cancel_registry(&self) -> TransferCancellationRegistry {
        self.cancel_registry.clone()
    }

    pub async fn device_id(&self) -> String {
        self.state.read().await.config.device_id.clone()
    }

    pub async fn hostname(&self) -> String {
        self.state.read().await.config.hostname.clone()
    }

    pub async fn downloads_dir(&self) -> PathBuf {
        self.state.read().await.config.downloads_dir.clone()
    }

    pub async fn clipboard_max_bytes(&self) -> usize {
        self.state.read().await.config.clipboard_max_bytes
    }

    pub async fn emit_notice(&self, level: &str, message: String) {
        let _ = self.ipc_tx.send(IpcEvent::Notice {
            level: level.to_string(),
            message,
        });
    }

    /// Constrói um snapshot completo do estado para sincronização inicial da GUI.
    pub async fn build_snapshot(&self) -> DaemonState {
        let st = self.state.read().await;
        let peers = collect_peer_infos(&st);
        let mut input_status = st.input_status.clone();
        if let Ok(cap) = self.capture.try_lock() {
            input_status.grabbed = cap.as_ref().map(|c| c.is_grabbed()).unwrap_or(false);
        }
        DaemonState {
            device_id: st.config.device_id.clone(),
            hostname: st.config.hostname.clone(),
            listen_port: st.config.listen_port,
            local_fingerprint_sha256: self.identity.fingerprint_sha256.clone(),
            local_short_code: self.identity.short_code.clone(),
            switch_hotkey: st.config.switch_hotkey.clone(),
            emergency_hotkey: st.config.emergency_hotkey.clone(),
            active_focus_peer_id: st.active_focus_peer_id.clone(),
            clipboard_enabled: st.config.clipboard_enabled,
            password_filter_enabled: st.config.password_filter_enabled,
            downloads_dir: st.config.downloads_dir.clone(),
            layout: st.config.layout.clone(),
            input_status,
            peers,
            pending_pairings: st.pending_pairings.values().cloned().collect(),
            transfers: st.transfers.iter().cloned().collect(),
            recent_clipboard: st.recent_clipboard.iter().cloned().collect(),
        }
    }

    /// Avalia o fingerprint SHA-256 do peer contra a tabela `trusted_peers` persistida.
    pub async fn evaluate_peer_trust(
        &self,
        peer_id: &str,
        hostname: &str,
        remote_addr: &str,
        fingerprint_sha256: &str,
        incoming: bool,
    ) -> TrustCheckResult {
        let mut st = self.state.write().await;
        if let Some(trusted) = st.config.find_trusted_by_peer_id(peer_id) {
            if trusted
                .fingerprint_sha256
                .eq_ignore_ascii_case(fingerprint_sha256)
            {
                return TrustCheckResult::Trusted;
            } else {
                warn!(
                    "ALERTA DE SEGURANÇA: fingerprint SHA-256 divergente para {} ({})! Esperado {}, recebido {}",
                    hostname, peer_id, trusted.fingerprint_sha256, fingerprint_sha256
                );
                drop(st);
                self.emit_notice(
                    "error",
                    format!(
                        "Fingerprint SHA-256 divergente para {hostname}! Conexão bloqueada por segurança."
                    ),
                )
                .await;
                return TrustCheckResult::Mismatch;
            }
        }

        // Peer novo -> cria solicitação de pareamento para confirmação na GUI.
        let pending = PendingPairing {
            peer_id: peer_id.to_string(),
            hostname: hostname.to_string(),
            remote_addr: remote_addr.to_string(),
            fingerprint_sha256: fingerprint_sha256.to_string(),
            short_code: short_verification_code(fingerprint_sha256),
            incoming,
        };
        st.pending_pairings.insert(peer_id.to_string(), pending.clone());
        drop(st);

        let _ = self.ipc_tx.send(IpcEvent::PairingRequested(pending));
        TrustCheckResult::PendingPairing
    }

    pub async fn register_connection(&self, handle: PeerConnectionHandle) {
        let peer_id = handle.peer_id.clone();
        let peer_info = {
            let mut st = self.state.write().await;
            st.connections.insert(peer_id.clone(), handle);
            build_single_peer_info(&st, &peer_id)
        };
        if let Some(info) = peer_info {
            let _ = self.ipc_tx.send(IpcEvent::PeerUpdated(info));
        }
    }

    pub async fn unregister_connection(&self, peer_id: &str) {
        let mut need_release_focus = false;
        let peer_info = {
            let mut st = self.state.write().await;
            st.connections.remove(peer_id);
            st.pending_pairings.remove(peer_id);
            st.peer_rtts.remove(peer_id);
            if st.active_focus_peer_id.as_deref() == Some(peer_id) {
                st.active_focus_peer_id = None;
                need_release_focus = true;
            }
            build_single_peer_info(&st, peer_id)
        };

        if need_release_focus {
            if let Some(cap) = self.capture.lock().await.as_ref() {
                cap.set_grabbed(false);
            }
            let _ = self.ipc_tx.send(IpcEvent::FocusChanged {
                active_target_peer_id: None,
            });
            self.emit_notice(
                "warn",
                "Peer ativo desconectou; foco KVM restaurado para a máquina local.".to_string(),
            )
            .await;
        }

        // Também garante que o uinput local não retenha teclas caso estivéssemos recebendo input dele.
        self.release_all_uinput_keys().await;

        if let Some(info) = peer_info {
            let _ = self.ipc_tx.send(IpcEvent::PeerUpdated(info));
        } else {
            let _ = self.ipc_tx.send(IpcEvent::PeerRemoved {
                peer_id: peer_id.to_string(),
            });
        }
    }

    pub async fn is_peer_fully_trusted(&self, peer_id: &str) -> bool {
        let st = self.state.read().await;
        st.connections
            .get(peer_id)
            .map(|c| c.is_fully_trusted())
            .unwrap_or(false)
    }

    pub async fn mark_remote_trusted(&self, peer_id: &str) {
        let peer_info = {
            let mut st = self.state.write().await;
            if let Some(conn) = st.connections.get_mut(peer_id) {
                conn.remote_trusted = true;
            }
            build_single_peer_info(&st, peer_id)
        };
        if let Some(info) = peer_info {
            let _ = self.ipc_tx.send(IpcEvent::PeerUpdated(info));
        }
    }

    pub async fn update_peer_rtt(&self, peer_id: &str, rtt_ms: u32) {
        let peer_info = {
            let mut st = self.state.write().await;
            st.peer_rtts.insert(peer_id.to_string(), rtt_ms);
            build_single_peer_info(&st, peer_id)
        };
        if let Some(info) = peer_info {
            let _ = self.ipc_tx.send(IpcEvent::PeerUpdated(info));
        }
    }

    /// Conecta automaticamente em peers já confiados recém-descobertos via mDNS.
    pub async fn handle_discovery_event_arc(self: &Arc<Self>, event: DiscoveryEvent) {
        match event {
            DiscoveryEvent::PeerFound {
                peer_id,
                hostname,
                addresses,
                short_fp,
            } => {
                let (peer_info, auto_connect_addr) = {
                    let mut st = self.state.write().await;
                    let should_autoconnect = st.config.find_trusted_by_peer_id(&peer_id).is_some()
                        && !st.connections.contains_key(&peer_id)
                        && st.config.device_id < peer_id;
                    let first_addr = if should_autoconnect {
                        addresses.first().and_then(|a| a.parse::<SocketAddr>().ok())
                    } else {
                        None
                    };
                    st.discovered.insert(
                        peer_id.clone(),
                        DiscoveredPeer {
                            hostname,
                            addresses,
                            short_fp,
                        },
                    );
                    (build_single_peer_info(&st, &peer_id), first_addr)
                };
                if let Some(info) = peer_info {
                    let _ = self.ipc_tx.send(IpcEvent::PeerUpdated(info));
                }
                if let Some(addr) = auto_connect_addr {
                    if let Some(net) = self.network.read().await.clone() {
                        net.connect_peer(addr, self.clone());
                    }
                }
            }
            DiscoveryEvent::PeerLost { fullname } => {
                debug!("serviço mDNS removido: {fullname}");
            }
        }
    }

    /// Processa eventos vindos da captura `evdev` (hotkeys e frames de mouse/teclado).
    pub async fn handle_capture_event(&self, event: CaptureEvent) {
        match event {
            CaptureEvent::EmergencyReleaseHotkey => {
                self.emergency_release().await;
            }
            CaptureEvent::ToggleFocusHotkey => {
                self.toggle_focus().await;
            }
            CaptureEvent::EdgeSwitchTo(edge) => {
                let target_peer = {
                    let st = self.state.read().await;
                    st.config.layout.peer_at(edge).map(|s| s.to_string())
                };
                if let Some(pid) = target_peer {
                    self.switch_focus_with_edge(Some(pid), Some(edge)).await;
                }
            }
            CaptureEvent::EdgeReturnLocal => {
                self.switch_focus_with_edge(None, None).await;
            }
            CaptureEvent::RemoteInputFrame(frame) => {
                let target_tx = {
                    let st = self.state.read().await;
                    st.active_focus_peer_id
                        .as_deref()
                        .and_then(|pid| st.connections.get(pid))
                        .filter(|c| c.is_fully_trusted())
                        .map(|c| c.input_tx.clone())
                };
                if let Some(tx) = target_tx {
                    let _ = tx.try_send(frame);
                }
            }
        }
    }

    pub async fn inject_remote_input(&self, frame: InputFrame) {
        if self.state.read().await.config.layout.role == DeviceRole::HostOnly {
            return;
        }
        let mut guard = self.uinput.lock().await;
        if let Some(inj) = guard.as_mut() {
            if let Err(e) = inj.inject_frame(&frame) {
                debug!("erro ao injetar frame uinput: {e}");
            }
        }
    }

    pub async fn release_all_uinput_keys(&self) {
        let mut guard = self.uinput.lock().await;
        if let Some(inj) = guard.as_mut() {
            let _ = inj.release_all_keys();
        }
    }

    /// Alterna o foco entre a máquina local e o último/primeiro peer confiável conectado.
    pub async fn toggle_focus(&self) {
        let next_target = {
            let st = self.state.read().await;
            if st.active_focus_peer_id.is_some() {
                None
            } else if let Some(last) = &st.last_focus_peer_id {
                if st
                    .connections
                    .get(last)
                    .map(|c| c.is_fully_trusted())
                    .unwrap_or(false)
                {
                    Some(last.clone())
                } else {
                    st.connections
                        .values()
                        .find(|c| c.is_fully_trusted())
                        .map(|c| c.peer_id.clone())
                }
            } else {
                st.connections
                    .values()
                    .find(|c| c.is_fully_trusted())
                    .map(|c| c.peer_id.clone())
            }
        };

        self.switch_focus(next_target).await;
    }

    pub async fn switch_focus(&self, target_peer_id: Option<String>) {
        let edge = match &target_peer_id {
            Some(pid) => self.state.read().await.config.layout.edge_of_peer(pid),
            None => None,
        };
        self.switch_focus_with_edge(target_peer_id, edge).await;
    }

    pub async fn switch_focus_with_edge(
        &self,
        target_peer_id: Option<String>,
        exit_edge: Option<ScreenEdge>,
    ) {
        let (prev_ctrl, next_ctrl, validated_target, prev_edge) = {
            let mut st = self.state.write().await;
            if target_peer_id.is_some() && st.config.layout.role == DeviceRole::ClientOnly {
                drop(st);
                self.emit_notice(
                    "warn",
                    "Este PC esta configurado como 'Somente Cliente' no Layout.".to_string(),
                )
                .await;
                return;
            }

            let prev_edge = st
                .active_focus_peer_id
                .as_deref()
                .and_then(|pid| st.config.layout.edge_of_peer(pid));
            let prev_ctrl = st
                .active_focus_peer_id
                .as_deref()
                .and_then(|pid| st.connections.get(pid))
                .map(|c| c.ctrl_tx.clone());

            match target_peer_id {
                Some(pid) => {
                    let next_info = st
                        .connections
                        .get(&pid)
                        .map(|conn| (conn.is_fully_trusted(), conn.ctrl_tx.clone()));
                    if let Some((trusted, next_tx)) = next_info {
                        if !trusted {
                            drop(st);
                            self.emit_notice(
                                "warn",
                                "Peer ainda não está pareado/confiado.".to_string(),
                            )
                            .await;
                            return;
                        }
                        st.active_focus_peer_id = Some(pid.clone());
                        st.last_focus_peer_id = Some(pid.clone());
                        (prev_ctrl, Some(next_tx), Some(pid), prev_edge)
                    } else {
                        drop(st);
                        self.emit_notice("warn", "Peer não está conectado.".to_string())
                            .await;
                        return;
                    }
                }
                None => {
                    st.active_focus_peer_id = None;
                    (prev_ctrl, None, None, prev_edge)
                }
            }
        };

        if let Some(prev) = prev_ctrl {
            let _ = prev.send(ControlMessage::ReleaseAllKeys);
            let _ = prev.send(ControlMessage::FocusRelease);
        }

        if let Some(next) = next_ctrl {
            let _ = next.send(ControlMessage::FocusGrant);
            if let Some(cap) = self.capture.lock().await.as_ref() {
                cap.set_grabbed_with_edge(true, exit_edge).await;
            }
            info!("foco KVM alternado para peer remoto {:?}", validated_target);
        } else {
            if let Some(cap) = self.capture.lock().await.as_ref() {
                cap.set_grabbed_with_edge(false, prev_edge).await;
            }
            info!("foco KVM retornado para a máquina local");
        }

        let _ = self.ipc_tx.send(IpcEvent::FocusChanged {
            active_target_peer_id: validated_target,
        });
    }

    pub async fn emergency_release(&self) {
        if let Some(cap) = self.capture.lock().await.as_ref() {
            cap.set_grabbed(false);
        }
        self.switch_focus(None).await;
        self.release_all_uinput_keys().await;
        self.emit_notice(
            "info",
            "Emergência acionada: EVIOCGRAB liberado e todas as teclas soltas.".to_string(),
        )
        .await;
    }

    /// Propaga mudança local de clipboard para todos os peers confiáveis conectados em paralelo,
    /// usando stream dedicado `StreamKind::Clipboard` (nunca no stream de input!).
    pub async fn broadcast_local_clipboard(&self, change: LocalClipboardChange) {
        let (origin_id, targets): (String, Vec<(String, quinn::Connection)>) = {
            let st = self.state.read().await;
            if !st.config.clipboard_enabled {
                return;
            }
            let targets = st
                .connections
                .values()
                .filter(|c| c.is_fully_trusted())
                .map(|c| (c.hostname.clone(), c.conn.clone()))
                .collect();
            (st.config.device_id.clone(), targets)
        };

        if targets.is_empty() {
            return;
        }

        let hash_prefix = hex::encode(&change.blake3_hash[..6]);
        for (peer_name, conn) in targets {
            let oid = origin_id.clone();
            let data = change.data.clone();
            let mime = change.mime;
            let hash = change.blake3_hash;
            let bytes_len = data.len();
            let ipc = self.ipc_tx.clone();
            let hp = hash_prefix.clone();

            tokio::spawn(async move {
                match send_clipboard_over_quic(conn, oid, mime, hash, data).await {
                    Ok(()) => {
                        let ev = ClipboardEventInfo {
                            mime: mime.as_mime_str().to_string(),
                            bytes: bytes_len,
                            direction: TransferDirection::Upload,
                            peer_name,
                            timestamp_unix: now_unix(),
                            blake3_prefix: hp,
                        };
                        let _ = ipc.send(IpcEvent::ClipboardSynced(ev));
                    }
                    Err(e) => {
                        debug!("falha ao enviar clipboard para {}: {}", peer_name, e);
                    }
                }
            });
        }
    }

    pub async fn apply_remote_clipboard(
        &self,
        mime: ClipboardMime,
        data: &[u8],
        hash: [u8; 32],
        peer_name: String,
    ) -> Result<()> {
        self.clipboard
            .apply_remote_clipboard(mime, data, hash)
            .await?;

        let info = ClipboardEventInfo {
            mime: mime.as_mime_str().to_string(),
            bytes: data.len(),
            direction: TransferDirection::Download,
            peer_name,
            timestamp_unix: now_unix(),
            blake3_prefix: hex::encode(&hash[..6]),
        };
        {
            let mut st = self.state.write().await;
            st.recent_clipboard.push_front(info.clone());
            while st.recent_clipboard.len() > 25 {
                st.recent_clipboard.pop_back();
            }
        }
        let _ = self.ipc_tx.send(IpcEvent::ClipboardSynced(info));
        Ok(())
    }

    pub async fn record_transfer_status(&self, status: TransferStatus) {
        {
            let mut st = self.state.write().await;
            if let Some(existing) = st
                .transfers
                .iter_mut()
                .find(|t| t.transfer_id == status.transfer_id)
            {
                *existing = status.clone();
            } else {
                st.transfers.push_front(status.clone());
                while st.transfers.len() > 50 {
                    st.transfers.pop_back();
                }
            }
        }
        let _ = self.ipc_tx.send(IpcEvent::TransferProgress(status));
    }

    /// Processa requisições IPC vindas da GUI sem privilégios (`wayhole-gui`).
    pub async fn handle_ipc_request(self: &Arc<Self>, req: IpcRequest) {
        match req {
            IpcRequest::GetSnapshot => {
                let snap = self.build_snapshot().await;
                let _ = self.ipc_tx.send(IpcEvent::StateSnapshot(snap));
            }
            IpcRequest::SwitchFocus { target_peer_id } => {
                self.switch_focus(target_peer_id).await;
            }
            IpcRequest::EmergencyRelease => {
                self.emergency_release().await;
            }
            IpcRequest::ConnectPeer { addr } => match addr.trim().parse::<SocketAddr>() {
                Ok(sock_addr) => {
                    if let Some(net) = self.network.read().await.clone() {
                        net.connect_peer(sock_addr, self.clone());
                    }
                }
                Err(_) => {
                    self.emit_notice(
                        "warn",
                        format!("Endereço inválido '{addr}'. Use o formato IP:PORTA (ex: 192.168.1.20:42420)."),
                    )
                    .await;
                }
            },
            IpcRequest::ApprovePairing {
                peer_id,
                fingerprint_sha256,
            } => {
                let (ctrl_tx, peer_info) = {
                    let mut st = self.state.write().await;
                    let hostname = st
                        .pending_pairings
                        .remove(&peer_id)
                        .map(|p| p.hostname)
                        .or_else(|| st.connections.get(&peer_id).map(|c| c.hostname.clone()))
                        .unwrap_or_else(|| "peer".to_string());

                    st.config.upsert_trusted_peer(TrustedPeer {
                        peer_id: peer_id.clone(),
                        hostname,
                        fingerprint_sha256: fingerprint_sha256.clone(),
                        added_at_unix: now_unix(),
                    });
                    if let Err(e) = st.config.save(&st.config_path) {
                        warn!("erro ao salvar config com peer confiado: {e}");
                    }
                    let ctrl = if let Some(conn) = st.connections.get_mut(&peer_id) {
                        conn.local_trusted = true;
                        Some(conn.ctrl_tx.clone())
                    } else {
                        None
                    };
                    (ctrl, build_single_peer_info(&st, &peer_id))
                };

                if let Some(tx) = ctrl_tx {
                    let _ = tx.send(ControlMessage::PairingApproved);
                }
                let _ = self.ipc_tx.send(IpcEvent::PairingResolved {
                    peer_id: peer_id.clone(),
                    approved: true,
                });
                if let Some(info) = peer_info {
                    let _ = self.ipc_tx.send(IpcEvent::PeerUpdated(info));
                }
            }
            IpcRequest::RejectPairing { peer_id, .. } => {
                let conn_to_close = {
                    let mut st = self.state.write().await;
                    st.pending_pairings.remove(&peer_id);
                    st.connections.get(&peer_id).cloned()
                };
                if let Some(handle) = conn_to_close {
                    let _ = handle.ctrl_tx.send(ControlMessage::PairingRejected {
                        reason: "Rejeitado pelo usuário".to_string(),
                    });
                    handle.conn.close(5u32.into(), b"pairing rejected");
                }
                let _ = self.ipc_tx.send(IpcEvent::PairingResolved {
                    peer_id,
                    approved: false,
                });
            }
            IpcRequest::RevokePeer { peer_id } => {
                let conn_to_close = {
                    let mut st = self.state.write().await;
                    st.config.remove_trusted_peer(&peer_id);
                    let _ = st.config.save(&st.config_path);
                    st.connections.get(&peer_id).cloned()
                };
                if let Some(handle) = conn_to_close {
                    handle.conn.close(6u32.into(), b"peer revoked");
                }
                self.emit_notice("info", "Confiança do peer revogada.".to_string())
                    .await;
            }
            IpcRequest::SendFiles { peer_id, paths } => {
                let target = {
                    let st = self.state.read().await;
                    st.connections
                        .get(&peer_id)
                        .filter(|c| c.is_fully_trusted())
                        .cloned()
                };
                let Some(handle) = target else {
                    self.emit_notice(
                        "warn",
                        "Não é possível enviar arquivos: peer não conectado ou não pareado."
                            .to_string(),
                    )
                    .await;
                    return;
                };

                for path in paths {
                    let hub_c = self.clone();
                    let conn = handle.conn.clone();
                    let pid = handle.peer_id.clone();
                    let pname = handle.hostname.clone();
                    let tid = next_transfer_id();
                    let cancel_reg = self.cancel_registry.clone();

                    tokio::spawn(async move {
                        let cancel_rx = cancel_reg.register(tid).await;
                        let prog_hub = hub_c.clone();
                        let res = send_file_streaming(
                            conn,
                            tid,
                            pid,
                            pname,
                            path.clone(),
                            cancel_rx,
                            move |status| {
                                let h = prog_hub.clone();
                                tokio::spawn(async move {
                                    h.record_transfer_status(status).await;
                                });
                            },
                        )
                        .await;
                        cancel_reg.unregister(tid).await;
                        if let Err(e) = res {
                            hub_c
                                .emit_notice(
                                    "error",
                                    format!("Falha ao enviar {}: {e}", path.display()),
                                )
                                .await;
                        }
                    });
                }
            }
            IpcRequest::CancelTransfer { transfer_id } => {
                self.cancel_registry.cancel(transfer_id).await;
            }
            IpcRequest::SetClipboardEnabled { enabled } => {
                self.clipboard.set_enabled(enabled).await;
                let pw_enabled = {
                    let mut st = self.state.write().await;
                    st.config.clipboard_enabled = enabled;
                    let _ = st.config.save(&st.config_path);
                    st.config.password_filter_enabled
                };
                let _ = self.ipc_tx.send(IpcEvent::SettingsUpdated {
                    clipboard_enabled: enabled,
                    password_filter_enabled: pw_enabled,
                });
            }
            IpcRequest::SetPasswordFilterEnabled { enabled } => {
                self.clipboard.set_password_filter_enabled(enabled).await;
                let clip_enabled = {
                    let mut st = self.state.write().await;
                    st.config.password_filter_enabled = enabled;
                    let _ = st.config.save(&st.config_path);
                    st.config.clipboard_enabled
                };
                let _ = self.ipc_tx.send(IpcEvent::SettingsUpdated {
                    clipboard_enabled: clip_enabled,
                    password_filter_enabled: enabled,
                });
            }
            IpcRequest::UpdateLayout { layout } => {
                {
                    let mut st = self.state.write().await;
                    st.config.layout = layout.clone();
                    if let Err(e) = st.config.save(&st.config_path) {
                        warn!("erro ao salvar layout na config: {e}");
                    }
                }
                if let Some(cap) = self.capture.lock().await.as_ref() {
                    cap.update_layout(layout.clone()).await;
                }
                let _ = self.ipc_tx.send(IpcEvent::LayoutUpdated(layout));
            }
            IpcRequest::RegisterSessionEnv {
                wayland_display,
                xdg_runtime_dir,
            } => {
                self.clipboard
                    .update_session_env(wayland_display, xdg_runtime_dir)
                    .await;
            }
        }
    }

    pub async fn shutdown(&self) {
        if let Some(cap) = self.capture.lock().await.as_ref() {
            cap.shutdown();
        }
        self.release_all_uinput_keys().await;
        let conns: Vec<PeerConnectionHandle> = {
            let st = self.state.read().await;
            st.connections.values().cloned().collect()
        };
        for c in conns {
            let _ = c.ctrl_tx.send(ControlMessage::ReleaseAllKeys);
            c.conn.close(0u32.into(), b"wayholed shutdown");
        }
    }
}

fn collect_peer_infos(st: &InnerState) -> Vec<PeerInfo> {
    let mut ids: Vec<String> = Vec::new();
    for id in st.discovered.keys() {
        if !ids.contains(id) {
            ids.push(id.clone());
        }
    }
    for id in st.connections.keys() {
        if !ids.contains(id) {
            ids.push(id.clone());
        }
    }
    for tp in &st.config.trusted_peers {
        if !ids.contains(&tp.peer_id) {
            ids.push(tp.peer_id.clone());
        }
    }
    ids.into_iter()
        .filter_map(|id| build_single_peer_info(st, &id))
        .collect()
}

fn build_single_peer_info(st: &InnerState, peer_id: &str) -> Option<PeerInfo> {
    let disc = st.discovered.get(peer_id);
    let conn = st.connections.get(peer_id);
    let trusted = st.config.find_trusted_by_peer_id(peer_id);

    if disc.is_none() && conn.is_none() && trusted.is_none() {
        return None;
    }

    let hostname = conn
        .map(|c| c.hostname.clone())
        .or_else(|| disc.map(|d| d.hostname.clone()))
        .or_else(|| trusted.map(|t| t.hostname.clone()))
        .unwrap_or_else(|| "unknown".to_string());

    let mut addresses = disc.map(|d| d.addresses.clone()).unwrap_or_default();
    if let Some(c) = conn {
        if !addresses.contains(&c.remote_addr) {
            addresses.insert(0, c.remote_addr.clone());
        }
    }

    let fingerprint_sha256 = conn
        .map(|c| c.fingerprint_sha256.clone())
        .or_else(|| trusted.map(|t| t.fingerprint_sha256.clone()));

    let short_code = fingerprint_sha256
        .as_deref()
        .map(short_verification_code)
        .or_else(|| disc.and_then(|d| d.short_fp.clone()));

    let trust = if let Some(c) = conn {
        if c.is_fully_trusted() {
            PeerTrustState::Trusted
        } else {
            PeerTrustState::PendingPairing
        }
    } else if trusted.is_some() {
        PeerTrustState::Trusted
    } else {
        PeerTrustState::Discovered
    };

    Some(PeerInfo {
        peer_id: peer_id.to_string(),
        hostname,
        addresses,
        connected: conn.is_some(),
        trust,
        fingerprint_sha256,
        short_code,
        rtt_ms: st.peer_rtts.get(peer_id).copied(),
    })
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

use eframe::egui::{self, Color32, CornerRadius, RichText, Sense, Stroke, Vec2};
use std::collections::VecDeque;
use std::path::PathBuf;
use wayhole_core::{
    DaemonState, DeviceRole, IpcEvent, IpcRequest, PeerTrustState, ScreenEdge, TransferDirection,
    TransferState,
};

use crate::breeze_theme::{apply_breeze_theme, BreezePalette};
use crate::drop_widget::{format_bytes, format_speed, render_drop_widget_ui};
use crate::ipc_client::{IpcClientHandle, IpcClientMessage};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActivePage {
    Devices,
    Layout,
    Transfers,
    Settings,
}

impl ActivePage {
    fn title(self) -> &'static str {
        match self {
            ActivePage::Devices => "Dispositivos",
            ActivePage::Layout => "Layout de Monitores",
            ActivePage::Transfers => "Transferencias",
            ActivePage::Settings => "Configuracoes",
        }
    }
}

pub struct WayholeApp {
    pal: BreezePalette,
    ipc: IpcClientHandle,
    connected: bool,
    connection_status: String,
    state: DaemonState,
    page: ActivePage,
    manual_addr: String,
    selected_peer_id: Option<String>,
    show_drop_widget: bool,
    standalone_drop_widget: bool,
    notices: VecDeque<(String, String)>,
    input_group_warning: Option<String>,
    copied_fp: bool,
}

impl WayholeApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        socket_path: PathBuf,
        standalone_drop_widget: bool,
        input_group_warning: Option<String>,
    ) -> Self {
        let pal = BreezePalette::load_from_kde_or_default();
        apply_breeze_theme(&cc.egui_ctx, &pal);
        let ipc = IpcClientHandle::spawn(socket_path, cc.egui_ctx.clone());

        Self {
            pal,
            ipc,
            connected: false,
            connection_status: "Conectando ao wayholed...".to_string(),
            state: DaemonState::default(),
            page: ActivePage::Devices,
            manual_addr: String::new(),
            selected_peer_id: None,
            show_drop_widget: false,
            standalone_drop_widget,
            notices: VecDeque::with_capacity(4),
            input_group_warning,
            copied_fp: false,
        }
    }

    fn process_ipc_messages(&mut self) {
        for msg in self.ipc.drain_messages() {
            match msg {
                IpcClientMessage::Connected => {
                    self.connected = true;
                    self.connection_status = "Conectado".to_string();
                }
                IpcClientMessage::Disconnected(reason) => {
                    self.connected = false;
                    self.connection_status = reason;
                }
                IpcClientMessage::Event(ev) => self.apply_event(ev),
            }
        }
    }

    fn apply_event(&mut self, ev: IpcEvent) {
        match ev {
            IpcEvent::StateSnapshot(snap) => self.state = snap,
            IpcEvent::PeerUpdated(peer) => {
                if let Some(existing) = self
                    .state
                    .peers
                    .iter_mut()
                    .find(|p| p.peer_id == peer.peer_id)
                {
                    *existing = peer;
                } else {
                    self.state.peers.push(peer);
                }
            }
            IpcEvent::PeerRemoved { peer_id } => {
                self.state.peers.retain(|p| p.peer_id != peer_id);
            }
            IpcEvent::PairingRequested(req) => {
                self.state
                    .pending_pairings
                    .retain(|p| p.peer_id != req.peer_id);
                self.state.pending_pairings.push(req);
                self.page = ActivePage::Devices;
            }
            IpcEvent::PairingResolved { peer_id, .. } => {
                self.state
                    .pending_pairings
                    .retain(|p| p.peer_id != peer_id);
            }
            IpcEvent::FocusChanged {
                active_target_peer_id,
            } => {
                self.state.input_status.grabbed = active_target_peer_id.is_some();
                self.state.active_focus_peer_id = active_target_peer_id;
            }
            IpcEvent::TransferProgress(tr) => {
                if let Some(existing) = self
                    .state
                    .transfers
                    .iter_mut()
                    .find(|t| t.transfer_id == tr.transfer_id)
                {
                    *existing = tr;
                } else {
                    self.state.transfers.insert(0, tr);
                    if self.state.transfers.len() > 40 {
                        self.state.transfers.truncate(40);
                    }
                }
            }
            IpcEvent::ClipboardSynced(ev_info) => {
                self.state.recent_clipboard.insert(0, ev_info);
                if self.state.recent_clipboard.len() > 20 {
                    self.state.recent_clipboard.truncate(20);
                }
            }
            IpcEvent::SettingsUpdated {
                clipboard_enabled,
                password_filter_enabled,
            } => {
                self.state.clipboard_enabled = clipboard_enabled;
                self.state.password_filter_enabled = password_filter_enabled;
            }
            IpcEvent::LayoutUpdated(layout) => {
                self.state.layout = layout;
            }
            IpcEvent::Notice { level, message } => {
                self.notices.push_front((level, message));
                while self.notices.len() > 3 {
                    self.notices.pop_back();
                }
            }
        }
    }

    fn show_floating_drop_viewport(&mut self, ctx: &egui::Context) {
        if !self.show_drop_widget {
            return;
        }
        let vp_id = egui::ViewportId::from_hash_of("wayhole_floating_drop_widget");
        let builder = egui::ViewportBuilder::default()
            .with_title("wayhole Drop")
            .with_inner_size([210.0, 220.0])
            .with_min_inner_size([190.0, 200.0])
            .with_always_on_top()
            .with_decorations(false)
            .with_transparent(true);

        let pal = self.pal;
        let peers = self.state.peers.clone();
        let transfers = self.state.transfers.clone();
        let mut selected = self.selected_peer_id.clone();
        let mut drop_actions = Default::default();

        ctx.show_viewport_immediate(vp_id, builder, |vp_ctx, _class| {
            drop_actions =
                render_drop_widget_ui(vp_ctx, &pal, &peers, &mut selected, &transfers, false);
            if vp_ctx.input(|i| i.viewport().close_requested()) {
                drop_actions.close_requested = true;
            }
        });

        self.selected_peer_id = selected;
        if let Some((peer_id, paths)) = drop_actions.files_to_send {
            self.ipc.send(IpcRequest::SendFiles { peer_id, paths });
        }
        if drop_actions.close_requested {
            self.show_drop_widget = false;
        }
    }

    fn default_transfer_target(&self) -> Option<String> {
        if let Some(sel) = &self.selected_peer_id {
            if self
                .state
                .peers
                .iter()
                .any(|p| &p.peer_id == sel && p.connected && p.trust == PeerTrustState::Trusted)
            {
                return Some(sel.clone());
            }
        }
        self.state
            .peers
            .iter()
            .find(|p| p.connected && p.trust == PeerTrustState::Trusted)
            .map(|p| p.peer_id.clone())
    }

    fn render_devices_page(&mut self, ui: &mut egui::Ui) {
        let pal = self.pal;

        // Banner Kirigami.InlineMessage para pareamentos pendentes
        for pending in self.state.pending_pairings.clone() {
            inline_banner(ui, pal.accent, |ui| {
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new(format!("Solicitacao de pareamento: {}", pending.hostname))
                                .strong()
                                .color(pal.text),
                        );
                        ui.label(
                            RichText::new(format!(
                                "Codigo {}  |  {}",
                                pending.short_code, pending.remote_addr
                            ))
                            .monospace()
                            .size(11.5)
                            .color(pal.text_muted),
                        );
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("Recusar").clicked() {
                            self.ipc.send(IpcRequest::RejectPairing {
                                peer_id: pending.peer_id.clone(),
                                fingerprint_sha256: pending.fingerprint_sha256.clone(),
                            });
                        }
                        if accent_button(ui, &pal, "Aceitar").clicked() {
                            self.ipc.send(IpcRequest::ApprovePairing {
                                peer_id: pending.peer_id.clone(),
                                fingerprint_sha256: pending.fingerprint_sha256.clone(),
                            });
                        }
                    });
                });
            });
            ui.add_space(8.0);
        }

        // Lista estilo QListView / Kirigami FormCard
        form_card(ui, &pal, |ui| {
            if self.state.peers.is_empty() {
                ui.add_space(14.0);
                ui.vertical_centered(|ui| {
                    ui.label(
                        RichText::new("Nenhum dispositivo encontrado na rede local")
                            .color(pal.text),
                    );
                    ui.label(
                        RichText::new("Descoberta mDNS ativa (_wayhole._udp.local.) ou conecte por IP abaixo.")
                            .size(11.5)
                            .color(pal.text_muted),
                    );
                });
                ui.add_space(14.0);
            } else {
                let peers = self.state.peers.clone();
                for (idx, peer) in peers.iter().enumerate() {
                    if idx > 0 {
                        ui.separator();
                    }
                    let is_focused =
                        self.state.active_focus_peer_id.as_deref() == Some(peer.peer_id.as_str());

                    ui.horizontal(|ui| {
                        let dot_col = match (peer.connected, peer.trust) {
                            (true, PeerTrustState::Trusted) => pal.positive,
                            (true, PeerTrustState::PendingPairing) => pal.warning,
                            (_, PeerTrustState::FingerprintMismatch) => pal.negative,
                            _ => pal.text_muted,
                        };
                        status_dot(ui, dot_col);

                        ui.vertical(|ui| {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(&peer.hostname).strong().color(pal.text));
                                if let Some(edge) = self.state.layout.edge_of_peer(&peer.peer_id) {
                                    ui.label(
                                        RichText::new(format!("[{}]", edge.label()))
                                            .size(11.0)
                                            .color(pal.accent),
                                    );
                                }
                                if let Some(rtt) = peer.rtt_ms {
                                    ui.label(
                                        RichText::new(format!("{rtt} ms"))
                                            .size(11.0)
                                            .color(pal.text_muted),
                                    );
                                }
                            });
                            let sub = match (peer.connected, peer.trust) {
                                (true, PeerTrustState::Trusted) => peer
                                    .addresses
                                    .first()
                                    .cloned()
                                    .unwrap_or_else(|| "Conectado".to_string()),
                                (true, PeerTrustState::PendingPairing) => {
                                    "Aguardando confirmacao de pareamento".to_string()
                                }
                                (false, PeerTrustState::Trusted) => "Offline".to_string(),
                                (_, PeerTrustState::FingerprintMismatch) => {
                                    "Fingerprint SHA-256 divergente".to_string()
                                }
                                _ => peer
                                    .addresses
                                    .first()
                                    .cloned()
                                    .unwrap_or_else(|| "Descoberto via mDNS".to_string()),
                            };
                            ui.label(RichText::new(sub).size(11.5).color(pal.text_muted));
                        });

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if peer.trust == PeerTrustState::Trusted
                                && ui
                                    .button("Revogar")
                                    .on_hover_text("Remover confianca SHA-256")
                                    .clicked()
                            {
                                self.ipc.send(IpcRequest::RevokePeer {
                                    peer_id: peer.peer_id.clone(),
                                });
                            }

                            if peer.connected && peer.trust == PeerTrustState::Trusted {
                                if is_focused {
                                    if ui.button("Voltar Local").clicked() {
                                        self.ipc.send(IpcRequest::SwitchFocus {
                                            target_peer_id: None,
                                        });
                                    }
                                } else if accent_button(ui, &pal, "Controlar").clicked() {
                                    self.ipc.send(IpcRequest::SwitchFocus {
                                        target_peer_id: Some(peer.peer_id.clone()),
                                    });
                                }
                            } else if !peer.connected {
                                if let Some(addr) = peer.addresses.first() {
                                    if ui.button("Conectar").clicked() {
                                        self.ipc.send(IpcRequest::ConnectPeer {
                                            addr: addr.clone(),
                                        });
                                    }
                                }
                            }
                        });
                    });
                }
            }
        });

        ui.add_space(10.0);

        // Conexão manual estilo QLineEdit + QPushButton
        form_card(ui, &pal, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Conexao manual:").color(pal.text_muted));
                let enter = ui
                    .add(
                        egui::TextEdit::singleline(&mut self.manual_addr)
                            .hint_text("192.168.1.20:42420")
                            .desired_width(ui.available_width() - 92.0),
                    )
                    .lost_focus()
                    && ui.input(|i| i.key_pressed(egui::Key::Enter));

                if (ui.button("Conectar").clicked() || enter) && !self.manual_addr.trim().is_empty()
                {
                    self.ipc.send(IpcRequest::ConnectPeer {
                        addr: self.manual_addr.trim().to_string(),
                    });
                    self.manual_addr.clear();
                }
            });
        });
    }

    fn render_layout_page(&mut self, ui: &mut egui::Ui) {
        let pal = self.pal;
        let mut layout = self.state.layout.clone();
        let mut changed = false;

        // Papel do dispositivo (QRadioButton style)
        form_card(ui, &pal, |ui| {
            ui.label(RichText::new("Modo de operacao").strong().color(pal.text));
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                if ui
                    .radio_value(&mut layout.role, DeviceRole::HostAndClient, "Host + Cliente")
                    .changed()
                {
                    changed = true;
                }
                if ui
                    .radio_value(&mut layout.role, DeviceRole::HostOnly, "Servidor (Host)")
                    .changed()
                {
                    changed = true;
                }
                if ui
                    .radio_value(&mut layout.role, DeviceRole::ClientOnly, "Cliente")
                    .changed()
                {
                    changed = true;
                }
            });
            let hint = match layout.role {
                DeviceRole::HostAndClient => {
                    "Envia teclado/mouse pelas bordas e tambem pode ser controlado por outro PC."
                }
                DeviceRole::HostOnly => {
                    "Compartilha o teclado e mouse deste PC com os clientes abaixo."
                }
                DeviceRole::ClientOnly => {
                    "Recebe teclado e mouse via /dev/uinput (nao captura bordas locais)."
                }
            };
            ui.label(RichText::new(hint).size(11.5).color(pal.text_muted));
        });

        ui.add_space(10.0);

        // Grade 3x3 estilo KDE Display Configuration / Barrier
        let selectable_peers: Vec<(String, String, bool)> = self
            .state
            .peers
            .iter()
            .map(|p| {
                (
                    p.peer_id.clone(),
                    p.hostname.clone(),
                    p.connected && p.trust == PeerTrustState::Trusted,
                )
            })
            .collect();

        let local_name = if self.state.hostname.is_empty() {
            "Este PC".to_string()
        } else {
            self.state.hostname.clone()
        };
        let local_res = format!("{}x{}", layout.screen_width, layout.screen_height);

        form_card(ui, &pal, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Disposicao dos PCs").strong().color(pal.text));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        RichText::new("Clique em uma borda para atribuir (dir. limpa)")
                            .size(11.0)
                            .color(pal.text_muted),
                    );
                });
            });
            ui.add_space(8.0);

            let gap = 8.0_f32;
            let tile_w = ((ui.available_width() - gap * 2.0) / 3.0).max(96.0);
            let tile_h = 64.0_f32;
            let tile_size = Vec2::new(tile_w, tile_h);

            // Linha 1
            ui.horizontal(|ui| {
                ui.allocate_exact_size(tile_size, Sense::hover());
                ui.add_space(gap);
                if render_edge_slot(
                    ui,
                    &pal,
                    tile_size,
                    ScreenEdge::Top,
                    &mut layout,
                    &selectable_peers,
                ) {
                    changed = true;
                }
                ui.add_space(gap);
                ui.allocate_exact_size(tile_size, Sense::hover());
            });
            ui.add_space(gap);

            // Linha 2
            ui.horizontal(|ui| {
                if render_edge_slot(
                    ui,
                    &pal,
                    tile_size,
                    ScreenEdge::Left,
                    &mut layout,
                    &selectable_peers,
                ) {
                    changed = true;
                }
                ui.add_space(gap);

                // Monitor central (Este PC)
                let (rect, _) = ui.allocate_exact_size(tile_size, Sense::hover());
                let painter = ui.painter();
                painter.rect(
                    rect,
                    CornerRadius::same(4),
                    pal.selection_fill(),
                    Stroke::new(1.5_f32, pal.accent),
                    egui::StrokeKind::Inside,
                );
                painter.text(
                    rect.center() - Vec2::new(0.0, 8.0),
                    egui::Align2::CENTER_CENTER,
                    &local_name,
                    egui::FontId::proportional(13.0),
                    pal.text,
                );
                painter.text(
                    rect.center() + Vec2::new(0.0, 10.0),
                    egui::Align2::CENTER_CENTER,
                    format!("Este PC ({local_res})"),
                    egui::FontId::proportional(10.5),
                    pal.text_muted,
                );

                ui.add_space(gap);
                if render_edge_slot(
                    ui,
                    &pal,
                    tile_size,
                    ScreenEdge::Right,
                    &mut layout,
                    &selectable_peers,
                ) {
                    changed = true;
                }
            });
            ui.add_space(gap);

            // Linha 3
            ui.horizontal(|ui| {
                ui.allocate_exact_size(tile_size, Sense::hover());
                ui.add_space(gap);
                if render_edge_slot(
                    ui,
                    &pal,
                    tile_size,
                    ScreenEdge::Bottom,
                    &mut layout,
                    &selectable_peers,
                ) {
                    changed = true;
                }
                ui.add_space(gap);
                ui.allocate_exact_size(tile_size, Sense::hover());
            });
        });

        ui.add_space(10.0);

        // Opções de borda estilo QFormLayout
        form_card(ui, &pal, |ui| {
            if ui
                .checkbox(
                    &mut layout.edge_switching_enabled,
                    "Trocar automaticamente ao encostar na borda da tela",
                )
                .changed()
            {
                changed = true;
            }

            ui.separator();

            ui.horizontal(|ui| {
                ui.label(RichText::new("Resolucao da tela:").color(pal.text_muted));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add(
                            egui::DragValue::new(&mut layout.screen_height)
                                .range(480..=4320)
                                .speed(10),
                        )
                        .changed()
                    {
                        changed = true;
                    }
                    ui.label("x");
                    if ui
                        .add(
                            egui::DragValue::new(&mut layout.screen_width)
                                .range(640..=7680)
                                .speed(10),
                        )
                        .changed()
                    {
                        changed = true;
                    }
                });
            });

            ui.horizontal(|ui| {
                ui.label(RichText::new("Resistencia da borda:").color(pal.text_muted));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add(
                            egui::Slider::new(&mut layout.edge_resistance_px, 10..=120)
                                .suffix(" px"),
                        )
                        .changed()
                    {
                        changed = true;
                    }
                });
            });
        });

        if changed {
            self.state.layout = layout.clone();
            self.ipc.send(IpcRequest::UpdateLayout { layout });
        }
    }

    fn render_transfers_page(&mut self, ui: &mut egui::Ui) {
        let pal = self.pal;
        let trusted: Vec<_> = self
            .state
            .peers
            .iter()
            .filter(|p| p.connected && p.trust == PeerTrustState::Trusted)
            .cloned()
            .collect();

        let hovering = ui.ctx().input(|i| !i.raw.hovered_files.is_empty());

        // Zona de Drop
        let drop_stroke = if hovering { pal.accent } else { pal.border };
        egui::Frame::new()
            .fill(if hovering { pal.selection_fill() } else { pal.view_bg })
            .stroke(Stroke::new(1.0_f32, drop_stroke))
            .corner_radius(CornerRadius::same(4))
            .inner_margin(egui::Margin::same(14))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.vertical_centered(|ui| {
                    ui.label(
                        RichText::new(if hovering {
                            "Solte os arquivos para iniciar o envio"
                        } else {
                            "Arraste arquivos para esta janela ou abra o Drop Widget"
                        })
                        .color(if hovering { pal.accent } else { pal.text }),
                    );
                    ui.add_space(6.0);
                    if trusted.is_empty() {
                        ui.label(
                            RichText::new("Nenhum dispositivo pareado conectado")
                                .size(11.5)
                                .color(pal.text_muted),
                        );
                    } else {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Destino:").color(pal.text_muted));
                            let cur = self.default_transfer_target();
                            let cur_name = trusted
                                .iter()
                                .find(|p| Some(&p.peer_id) == cur.as_ref())
                                .map(|p| p.hostname.as_str())
                                .unwrap_or("-");
                            egui::ComboBox::from_id_salt("breeze_drop_target")
                                .selected_text(cur_name)
                                .show_ui(ui, |ui| {
                                    for p in &trusted {
                                        ui.selectable_value(
                                            &mut self.selected_peer_id,
                                            Some(p.peer_id.clone()),
                                            &p.hostname,
                                        );
                                    }
                                });
                        });
                    }
                });
            });

        ui.add_space(10.0);

        form_card(ui, &pal, |ui| {
            if self.state.transfers.is_empty() {
                ui.add_space(10.0);
                ui.vertical_centered(|ui| {
                    ui.label(
                        RichText::new("Nenhuma transferencia registrada")
                            .size(12.0)
                            .color(pal.text_muted),
                    );
                });
                ui.add_space(10.0);
            } else {
                let list = self.state.transfers.clone();
                for (idx, tr) in list.iter().take(12).enumerate() {
                    if idx > 0 {
                        ui.separator();
                    }
                    let frac = if tr.total_bytes > 0 {
                        (tr.bytes_transferred as f32 / tr.total_bytes as f32).clamp(0.0, 1.0)
                    } else {
                        1.0
                    };
                    let dir = match tr.direction {
                        TransferDirection::Upload => "Enviando para",
                        TransferDirection::Download => "Recebendo de",
                    };

                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.label(RichText::new(&tr.file_name).strong().color(pal.text));
                            ui.label(
                                RichText::new(format!(
                                    "{dir} {}  |  {} / {}",
                                    tr.peer_name,
                                    format_bytes(tr.bytes_transferred),
                                    format_bytes(tr.total_bytes)
                                ))
                                .size(11.0)
                                .color(pal.text_muted),
                            );
                        });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            match tr.state {
                                TransferState::InProgress => {
                                    if ui.button("Cancelar").clicked() {
                                        self.ipc.send(IpcRequest::CancelTransfer {
                                            transfer_id: tr.transfer_id,
                                        });
                                    }
                                    ui.label(
                                        RichText::new(format_speed(tr.speed_bytes_per_sec))
                                            .size(11.5)
                                            .color(pal.text_muted),
                                    );
                                }
                                TransferState::Verifying => {
                                    ui.label(
                                        RichText::new("Verificando BLAKE3...")
                                            .size(11.5)
                                            .color(pal.accent),
                                    );
                                }
                                TransferState::Completed => {
                                    ui.label(
                                        RichText::new("Verificado (BLAKE3)")
                                            .size(11.5)
                                            .color(pal.positive),
                                    );
                                }
                                TransferState::Cancelled => {
                                    ui.label(
                                        RichText::new("Cancelado")
                                            .size(11.5)
                                            .color(pal.text_muted),
                                    );
                                }
                                TransferState::Failed => {
                                    ui.label(
                                        RichText::new("Falhou")
                                            .size(11.5)
                                            .color(pal.negative),
                                    );
                                }
                            }
                        });
                    });

                    ui.add_space(4.0);
                    breeze_progress_bar(ui, &pal, frac, tr.state == TransferState::Completed);

                    if let Some(err) = &tr.error {
                        ui.label(RichText::new(err).size(11.0).color(pal.negative));
                    }
                }
            }
        });
    }

    fn render_settings_page(&mut self, ui: &mut egui::Ui) {
        let pal = self.pal;

        // Clipboard
        form_card(ui, &pal, |ui| {
            ui.label(RichText::new("Area de transferencia (Wayland)").strong().color(pal.text));
            ui.add_space(4.0);

            let mut clip_en = self.state.clipboard_enabled;
            if ui
                .checkbox(
                    &mut clip_en,
                    "Compartilhar texto UTF-8 e imagens PNG (anti-eco BLAKE3)",
                )
                .changed()
            {
                self.ipc
                    .send(IpcRequest::SetClipboardEnabled { enabled: clip_en });
            }

            let mut pw_en = self.state.password_filter_enabled;
            if ui
                .checkbox(
                    &mut pw_en,
                    "Filtrar senhas (x-kde-passwordManagerHint / KeePassXC / Bitwarden)",
                )
                .changed()
            {
                self.ipc
                    .send(IpcRequest::SetPasswordFilterEnabled { enabled: pw_en });
            }
        });

        ui.add_space(10.0);

        // Identidade & Rede
        form_card(ui, &pal, |ui| {
            ui.label(RichText::new("Identidade e atalhos").strong().color(pal.text));
            ui.add_space(4.0);

            kv_row(
                ui,
                &pal,
                "Nome do host:",
                if self.state.hostname.is_empty() {
                    "-"
                } else {
                    &self.state.hostname
                },
            );
            kv_row(ui, &pal, "Porta QUIC (UDP):", &self.state.listen_port.to_string());
            kv_row(
                ui,
                &pal,
                "Atalho alternar foco:",
                if self.state.switch_hotkey.is_empty() {
                    "ScrollLock"
                } else {
                    &self.state.switch_hotkey
                },
            );
            kv_row(
                ui,
                &pal,
                "Atalho emergencia:",
                if self.state.emergency_hotkey.is_empty() {
                    "Ctrl+Alt+Esc"
                } else {
                    &self.state.emergency_hotkey
                },
            );
            kv_row(
                ui,
                &pal,
                "Pasta de downloads:",
                &self.state.downloads_dir.display().to_string(),
            );

            ui.separator();

            ui.horizontal(|ui| {
                ui.label(RichText::new("Fingerprint TLS:").color(pal.text_muted));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let lbl = if self.copied_fp {
                        "Copiado"
                    } else {
                        "Copiar SHA-256"
                    };
                    if ui.button(lbl).clicked() && !self.state.local_fingerprint_sha256.is_empty() {
                        ui.ctx()
                            .copy_text(self.state.local_fingerprint_sha256.clone());
                        self.copied_fp = true;
                    }
                    ui.label(
                        RichText::new(&self.state.local_short_code)
                            .monospace()
                            .color(pal.text),
                    );
                });
            });
        });

        ui.add_space(10.0);

        // Backend de kernel
        form_card(ui, &pal, |ui| {
            ui.label(RichText::new("Dispositivos do kernel").strong().color(pal.text));
            ui.add_space(4.0);
            kv_row(
                ui,
                &pal,
                "evdev:",
                &format!("{} dispositivo(s)", self.state.input_status.evdev_devices_found),
            );
            kv_row(
                ui,
                &pal,
                "/dev/uinput:",
                if self.state.input_status.uinput_ready {
                    "pronto"
                } else {
                    "indisponivel"
                },
            );
            if let Some(w) = &self.state.input_status.warning {
                ui.add_space(4.0);
                ui.label(RichText::new(w).size(11.5).color(pal.warning));
            }
            if let Some(w) = &self.input_group_warning {
                ui.add_space(4.0);
                ui.label(RichText::new(w).size(11.5).color(pal.warning));
            }
        });
    }
}

impl eframe::App for WayholeApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        if self.standalone_drop_widget {
            [0.0, 0.0, 0.0, 0.0]
        } else {
            let c = self.pal.window_bg;
            [
                c.r() as f32 / 255.0,
                c.g() as f32 / 255.0,
                c.b() as f32 / 255.0,
                1.0,
            ]
        }
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.process_ipc_messages();

        if self.standalone_drop_widget {
            let actions = render_drop_widget_ui(
                ctx,
                &self.pal,
                &self.state.peers,
                &mut self.selected_peer_id,
                &self.state.transfers,
                true,
            );
            if let Some((peer_id, paths)) = actions.files_to_send {
                self.ipc.send(IpcRequest::SendFiles { peer_id, paths });
            }
            return;
        }

        // Arrastar arquivos em qualquer área da janela principal
        let dropped_main: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .filter_map(|f| f.path.clone())
                .collect()
        });
        if !dropped_main.is_empty() {
            if let Some(peer_id) = self.default_transfer_target() {
                self.ipc.send(IpcRequest::SendFiles {
                    peer_id,
                    paths: dropped_main,
                });
                self.page = ActivePage::Transfers;
            }
        }

        self.show_floating_drop_viewport(ctx);

        let pal = self.pal;

        // Barra de status fina no rodapé (estilo QStatusBar)
        egui::TopBottomPanel::bottom("qt_status_bar")
            .exact_height(26.0)
            .frame(
                egui::Frame::new()
                    .fill(pal.alt_view_bg)
                    .stroke(Stroke::new(1.0_f32, pal.separator))
                    .inner_margin(egui::Margin::symmetric(10, 4)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let dot = if !self.connected {
                        pal.negative
                    } else if self.state.active_focus_peer_id.is_some() {
                        pal.warning
                    } else {
                        pal.positive
                    };
                    status_dot(ui, dot);

                    let focus_txt = if !self.connected {
                        self.connection_status.clone()
                    } else if let Some(pid) = &self.state.active_focus_peer_id {
                        let name = self
                            .state
                            .peers
                            .iter()
                            .find(|p| &p.peer_id == pid)
                            .map(|p| p.hostname.as_str())
                            .unwrap_or("Remoto");
                        format!("Foco KVM: {name}")
                    } else {
                        "Foco KVM: Local".to_string()
                    };
                    ui.label(RichText::new(focus_txt).size(11.5).color(pal.text_muted));

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            RichText::new(format!(
                                "{}  |  Emergencia: {}",
                                if self.state.switch_hotkey.is_empty() {
                                    "ScrollLock"
                                } else {
                                    &self.state.switch_hotkey
                                },
                                if self.state.emergency_hotkey.is_empty() {
                                    "Ctrl+Alt+Esc"
                                } else {
                                    &self.state.emergency_hotkey
                                }
                            ))
                            .size(11.0)
                            .color(pal.text_muted),
                        );
                    });
                });
            });

        // Sidebar esquerda estilo KDE System Settings / Kirigami
        egui::SidePanel::left("kde_sidebar")
            .exact_width(164.0)
            .resizable(false)
            .frame(
                egui::Frame::new()
                    .fill(pal.view_bg)
                    .stroke(Stroke::new(1.0_f32, pal.separator))
                    .inner_margin(egui::Margin::same(10)),
            )
            .show(ctx, |ui| {
                ui.add_space(2.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("wayhole").strong().size(15.5).color(pal.text));
                });
                ui.label(
                    RichText::new(if self.state.hostname.is_empty() {
                        "KVM & Drop"
                    } else {
                        &self.state.hostname
                    })
                    .size(11.0)
                    .color(pal.text_muted),
                );
                ui.add_space(8.0);
                ui.separator();
                ui.add_space(6.0);

                let pending = self.state.pending_pairings.len();
                let dev_lbl = if pending > 0 {
                    format!("Dispositivos ({pending})")
                } else {
                    "Dispositivos".to_string()
                };
                sidebar_item(ui, &pal, &dev_lbl, self.page == ActivePage::Devices, || {
                    self.page = ActivePage::Devices;
                });
                sidebar_item(ui, &pal, "Layout", self.page == ActivePage::Layout, || {
                    self.page = ActivePage::Layout;
                });

                let active_tr = self
                    .state
                    .transfers
                    .iter()
                    .filter(|t| t.state == TransferState::InProgress)
                    .count();
                let tr_lbl = if active_tr > 0 {
                    format!("Transferencias ({active_tr})")
                } else {
                    "Transferencias".to_string()
                };
                sidebar_item(ui, &pal, &tr_lbl, self.page == ActivePage::Transfers, || {
                    self.page = ActivePage::Transfers;
                });
                sidebar_item(
                    ui,
                    &pal,
                    "Configuracoes",
                    self.page == ActivePage::Settings,
                    || {
                        self.page = ActivePage::Settings;
                    },
                );

                // Ações rápidas fixas na base da sidebar
                ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
                    let drop_lbl = if self.show_drop_widget {
                        "Fechar Drop Widget"
                    } else {
                        "Abrir Drop Widget"
                    };
                    if ui
                        .add_sized([ui.available_width(), 28.0], egui::Button::new(drop_lbl))
                        .clicked()
                    {
                        self.show_drop_widget = !self.show_drop_widget;
                    }

                    if self.state.active_focus_peer_id.is_some() {
                        ui.add_space(4.0);
                        if ui
                            .add_sized(
                                [ui.available_width(), 28.0],
                                egui::Button::new(
                                    RichText::new("Soltar KVM").color(Color32::WHITE),
                                )
                                .fill(pal.negative)
                                .stroke(Stroke::NONE),
                            )
                            .clicked()
                        {
                            self.ipc.send(IpcRequest::EmergencyRelease);
                        }
                    }
                });
            });

        // Painel principal (KCM page)
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(pal.window_bg)
                    .inner_margin(egui::Margin::same(16)),
            )
            .show(ctx, |ui| {
                ui.label(RichText::new(self.page.title()).heading().color(pal.text));
                ui.add_space(4.0);
                ui.separator();
                ui.add_space(10.0);

                egui::ScrollArea::vertical().show(ui, |ui| {
                    if !self.connected {
                        inline_banner(ui, pal.negative, |ui| {
                            ui.label(
                                RichText::new(&self.connection_status)
                                    .size(12.0)
                                    .color(pal.text),
                            );
                        });
                        ui.add_space(8.0);
                    }

                    if let Some((lvl, msg)) = self.notices.front() {
                        let col = match lvl.as_str() {
                            "error" => pal.negative,
                            "warn" => pal.warning,
                            _ => pal.accent,
                        };
                        inline_banner(ui, col, |ui| {
                            ui.label(RichText::new(msg).size(12.0).color(pal.text));
                        });
                        ui.add_space(8.0);
                    }

                    match self.page {
                        ActivePage::Devices => self.render_devices_page(ui),
                        ActivePage::Layout => self.render_layout_page(ui),
                        ActivePage::Transfers => self.render_transfers_page(ui),
                        ActivePage::Settings => self.render_settings_page(ui),
                    }
                });
            });
    }
}

fn sidebar_item(
    ui: &mut egui::Ui,
    pal: &BreezePalette,
    label: &str,
    selected: bool,
    on_click: impl FnOnce(),
) {
    let desired = Vec2::new(ui.available_width(), 30.0);
    let (rect, resp) = ui.allocate_exact_size(desired, Sense::click());
    let hovered = resp.hovered();

    let bg = if selected {
        pal.selection_fill()
    } else if hovered {
        Color32::from_rgba_unmultiplied(pal.text.r(), pal.text.g(), pal.text.b(), 14)
    } else {
        Color32::TRANSPARENT
    };

    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(4), bg);
    if selected {
        let bar = egui::Rect::from_min_size(rect.min, Vec2::new(3.0, rect.height()));
        painter.rect_filled(bar, CornerRadius::same(1), pal.accent);
    }

    painter.text(
        egui::pos2(rect.min.x + 12.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        egui::FontId::proportional(13.0),
        if selected { pal.text } else { pal.text_muted },
    );

    if resp.clicked() {
        on_click();
    }
}

fn form_card(ui: &mut egui::Ui, pal: &BreezePalette, content: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new()
        .fill(pal.view_bg)
        .stroke(Stroke::new(1.0_f32, pal.separator))
        .corner_radius(CornerRadius::same(4))
        .inner_margin(egui::Margin::same(12))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            content(ui);
        });
}

fn inline_banner(
    ui: &mut egui::Ui,
    accent: Color32,
    content: impl FnOnce(&mut egui::Ui),
) {
    let bg = Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 28);
    egui::Frame::new()
        .fill(bg)
        .stroke(Stroke::new(1.0_f32, accent))
        .corner_radius(CornerRadius::same(4))
        .inner_margin(egui::Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            content(ui);
        });
}

fn accent_button(ui: &mut egui::Ui, pal: &BreezePalette, label: &str) -> egui::Response {
    ui.add(
        egui::Button::new(RichText::new(label).color(pal.accent_text))
            .fill(pal.accent)
            .stroke(Stroke::new(1.0_f32, pal.accent))
            .corner_radius(CornerRadius::same(4)),
    )
}

fn status_dot(ui: &mut egui::Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
    ui.painter().circle_filled(rect.center(), 3.8, color);
}

fn breeze_progress_bar(ui: &mut egui::Ui, pal: &BreezePalette, frac: f32, done: bool) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 5.0), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(2), pal.button_bg);
    let mut fill = rect;
    fill.max.x = rect.min.x + rect.width() * frac.clamp(0.0, 1.0);
    let col = if done { pal.positive } else { pal.accent };
    painter.rect_filled(fill, CornerRadius::same(2), col);
}

fn render_edge_slot(
    ui: &mut egui::Ui,
    pal: &BreezePalette,
    size: Vec2,
    edge: ScreenEdge,
    layout: &mut wayhole_core::ScreenLayout,
    peers: &[(String, String, bool)],
) -> bool {
    let assigned_id = layout.peer_at(edge).map(|s| s.to_string());
    let assigned_peer = assigned_id
        .as_deref()
        .and_then(|id| peers.iter().find(|(pid, _, _)| pid == id));

    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let hovered = resp.hovered();

    let (fill, border) = if assigned_id.is_some() {
        let online = assigned_peer.map(|(_, _, on)| *on).unwrap_or(false);
        (
            if hovered { pal.button_hover_bg } else { pal.button_bg },
            if online { pal.positive } else { pal.border },
        )
    } else {
        (
            if hovered { pal.button_bg } else { pal.alt_view_bg },
            if hovered { pal.accent } else { pal.separator },
        )
    };

    let painter = ui.painter();
    painter.rect(
        rect,
        CornerRadius::same(4),
        fill,
        Stroke::new(1.0_f32, border),
        egui::StrokeKind::Inside,
    );

    if let Some((_pid, name, online)) = assigned_peer {
        let dot_col = if *online { pal.positive } else { pal.text_muted };
        painter.circle_filled(
            egui::pos2(rect.min.x + 11.0, rect.min.y + 12.0),
            3.5,
            dot_col,
        );
        painter.text(
            rect.center() - Vec2::new(0.0, 6.0),
            egui::Align2::CENTER_CENTER,
            name,
            egui::FontId::proportional(12.5),
            pal.text,
        );
        painter.text(
            rect.center() + Vec2::new(0.0, 11.0),
            egui::Align2::CENTER_CENTER,
            edge.label(),
            egui::FontId::proportional(10.5),
            pal.text_muted,
        );
    } else if assigned_id.is_some() {
        painter.text(
            rect.center() - Vec2::new(0.0, 6.0),
            egui::Align2::CENTER_CENTER,
            "Peer salvo",
            egui::FontId::proportional(12.0),
            pal.text_muted,
        );
        painter.text(
            rect.center() + Vec2::new(0.0, 11.0),
            egui::Align2::CENTER_CENTER,
            edge.label(),
            egui::FontId::proportional(10.5),
            pal.text_muted,
        );
    } else {
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            format!("+ {}", edge.label()),
            egui::FontId::proportional(11.5),
            if hovered { pal.text } else { pal.text_muted },
        );
    }

    let mut changed = false;
    if resp.clicked() {
        if peers.is_empty() {
            if assigned_id.is_some() {
                layout.set_peer_at(edge, None);
                changed = true;
            }
        } else {
            let next = match assigned_id.as_deref() {
                None => Some(peers[0].0.clone()),
                Some(cur) => match peers.iter().position(|(pid, _, _)| pid == cur) {
                    Some(idx) if idx + 1 < peers.len() => Some(peers[idx + 1].0.clone()),
                    _ => None,
                },
            };
            layout.set_peer_at(edge, next);
            changed = true;
        }
    }
    if resp.secondary_clicked() && assigned_id.is_some() {
        layout.set_peer_at(edge, None);
        changed = true;
    }

    resp.on_hover_text(if peers.is_empty() {
        "Conecte ou descubra um dispositivo primeiro em Dispositivos"
    } else {
        "Clique para escolher/alternar o PC nesta borda (clique direito limpa)"
    });

    changed
}

fn kv_row(ui: &mut egui::Ui, pal: &BreezePalette, key: &str, val: &str) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(key).color(pal.text_muted));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(RichText::new(val).color(pal.text));
        });
    });
}

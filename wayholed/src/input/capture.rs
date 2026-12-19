use anyhow::Result;
use evdev::{Device, EventType, Key, RelativeAxisType};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::sync::{mpsc, watch, Mutex};
use tracing::{debug, info, warn};
use wayhole_core::{HotkeyBinding, InputFrame, KeyStateMask, RawInputEvent, ScreenEdge, ScreenLayout};

use super::edge::{EdgeAction, EdgeTracker};
use super::{CaptureEvent, VIRTUAL_DEVICE_NAME};

const SYN_REPORT: u16 = 0;

/// Controlador de captura de teclado/mouse diretamente via `/dev/input/event*` + `EVIOCGRAB`.
///
/// Funciona nativamente em Wayland (KDE Plasma + NVIDIA), X11 e TTY, sem qualquer dependência
/// de X11, XWayland, `libei` ou `xdg-desktop-portal`.
pub struct EvdevCaptureController {
    grab_tx: watch::Sender<bool>,
    shutdown_tx: watch::Sender<bool>,
    edge_tracker: Arc<Mutex<EdgeTracker>>,
    pub device_count: usize,
}

impl EvdevCaptureController {
    /// Abre todos os teclados e mouses físicos disponíveis (ignorando o dispositivo virtual
    /// do próprio `wayhole`) e inicia a captura assíncrona via `evdev::EventStream`.
    pub fn start(
        switch_hotkey: HotkeyBinding,
        emergency_hotkey: HotkeyBinding,
        initial_layout: ScreenLayout,
        event_tx: mpsc::UnboundedSender<CaptureEvent>,
    ) -> Result<Self> {
        let mut candidates: Vec<(PathBuf, Device)> = Vec::new();

        for (path, device) in evdev::enumerate() {
            let name = device.name().unwrap_or("unknown");
            if name == VIRTUAL_DEVICE_NAME {
                debug!(
                    "ignorando dispositivo virtual próprio: {} ({})",
                    name,
                    path.display()
                );
                continue;
            }
            if is_keyboard_or_mouse(&device) {
                info!(
                    "evdev capturando dispositivo físico: '{}' ({})",
                    name,
                    path.display()
                );
                candidates.push((path, device));
            }
        }

        let device_count = candidates.len();
        let (grab_tx, grab_rx) = watch::channel(false);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);

        let shared_mask = Arc::new(Mutex::new(KeyStateMask::new()));
        let edge_tracker = Arc::new(Mutex::new(EdgeTracker::new(initial_layout)));
        let seq_counter = Arc::new(AtomicU64::new(1));

        for (path, device) in candidates {
            let name = device.name().unwrap_or("unknown").to_string();
            let mut dev_grab_rx = grab_rx.clone();
            let mut dev_shutdown_rx = shutdown_rx.clone();
            let tx = event_tx.clone();
            let mask = shared_mask.clone();
            let tracker = edge_tracker.clone();
            let seq = seq_counter.clone();
            let sw_hk = switch_hotkey.clone();
            let em_hk = emergency_hotkey.clone();

            tokio::spawn(async move {
                let mut stream = match device.into_event_stream() {
                    Ok(s) => s,
                    Err(e) => {
                        warn!(
                            "falha ao abrir EventStream em {} ({}): {}",
                            name,
                            path.display(),
                            e
                        );
                        return;
                    }
                };

                let mut is_grabbed = false;
                let mut pending_batch: Vec<RawInputEvent> = Vec::with_capacity(16);

                loop {
                    tokio::select! {
                        biased;

                        _ = dev_shutdown_rx.changed() => {
                            if *dev_shutdown_rx.borrow() {
                                if is_grabbed {
                                    let _ = stream.device_mut().ungrab();
                                }
                                break;
                            }
                        }

                        changed = dev_grab_rx.changed() => {
                            if changed.is_err() {
                                if is_grabbed {
                                    let _ = stream.device_mut().ungrab();
                                }
                                break;
                            }
                            let want_grab = *dev_grab_rx.borrow();
                            if want_grab && !is_grabbed {
                                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                                match stream.device_mut().grab() {
                                    Ok(()) => {
                                        is_grabbed = true;
                                        pending_batch.clear();
                                        debug!("EVIOCGRAB ativado em '{}'", name);
                                    }
                                    Err(e) => {
                                        warn!("falha ao ativar EVIOCGRAB em '{}': {}", name, e);
                                    }
                                }
                            } else if !want_grab && is_grabbed {
                                match stream.device_mut().ungrab() {
                                    Ok(()) => {
                                        is_grabbed = false;
                                        pending_batch.clear();
                                        debug!("EVIOCGRAB liberado em '{}'", name);
                                    }
                                    Err(e) => {
                                        warn!("falha ao liberar EVIOCGRAB em '{}': {}", name, e);
                                        is_grabbed = false;
                                    }
                                }
                            }
                        }

                        ev_res = stream.next_event() => {
                            let ev = match ev_res {
                                Ok(ev) => ev,
                                Err(e) => {
                                    warn!("dispositivo evdev '{}' desconectado ou erro: {}", name, e);
                                    if is_grabbed {
                                        let _ = stream.device_mut().ungrab();
                                    }
                                    break;
                                }
                            };

                            let ev_type = ev.event_type();
                            let code = ev.code();
                            let value = ev.value();

                            // Atualiza bitmask global de teclas e testa hotkeys em qualquer modo.
                            if ev_type == EventType::KEY {
                                let mut m = mask.lock().await;
                                let hit_emergency = em_hk.matches_press(&m, code, value);
                                let hit_switch = !hit_emergency && sw_hk.matches_press(&m, code, value);
                                m.apply_evdev(code, value);
                                drop(m);

                                if hit_emergency {
                                    info!("hotkey de EMERGÊNCIA acionada ({})!", em_hk.display);
                                    if is_grabbed {
                                        let _ = stream.device_mut().ungrab();
                                        is_grabbed = false;
                                    }
                                    pending_batch.clear();
                                    let _ = tx.send(CaptureEvent::EmergencyReleaseHotkey);
                                    continue;
                                }
                                if hit_switch {
                                    info!("hotkey de alternância KVM acionada ({})", sw_hk.display);
                                    pending_batch.clear();
                                    let _ = tx.send(CaptureEvent::ToggleFocusHotkey);
                                    continue;
                                }
                            }

                            // Rastreamento de bordas virtuais em REL_X / REL_Y (estilo Barrier/Input Leap).
                            if ev_type == EventType::RELATIVE {
                                let (dx, dy) = if code == RelativeAxisType::REL_X.0 {
                                    (value, 0)
                                } else if code == RelativeAxisType::REL_Y.0 {
                                    (0, value)
                                } else {
                                    (0, 0)
                                };
                                if dx != 0 || dy != 0 {
                                    let action = {
                                        let mut tr = tracker.lock().await;
                                        tr.apply_delta(dx, dy, is_grabbed)
                                    };
                                    match action {
                                        Some(EdgeAction::SwitchToEdge(edge)) => {
                                            info!("borda {} atingida; alternando foco KVM", edge.label());
                                            pending_batch.clear();
                                            let _ = tx.send(CaptureEvent::EdgeSwitchTo(edge));
                                            continue;
                                        }
                                        Some(EdgeAction::ReturnToLocal) => {
                                            info!("borda de retorno atingida; voltando para o PC local");
                                            pending_batch.clear();
                                            let _ = tx.send(CaptureEvent::EdgeReturnLocal);
                                            continue;
                                        }
                                        None => {}
                                    }
                                }
                            }

                            // Apenas encaminha eventos para o peer remoto quando estamos em modo grabbed.
                            if !is_grabbed {
                                continue;
                            }

                            if matches!(
                                ev_type,
                                EventType::KEY | EventType::RELATIVE | EventType::SYNCHRONIZATION
                            ) {
                                pending_batch.push(RawInputEvent {
                                    event_type: ev_type.0,
                                    code,
                                    value,
                                });

                                if ev_type == EventType::SYNCHRONIZATION && code == SYN_REPORT {
                                    if pending_batch.len() > 1 {
                                        let frame = InputFrame {
                                            seq: seq.fetch_add(1, Ordering::Relaxed),
                                            events: std::mem::take(&mut pending_batch),
                                        };
                                        let _ = tx.send(CaptureEvent::RemoteInputFrame(frame));
                                    } else {
                                        pending_batch.clear();
                                    }
                                }
                            }
                        }
                    }
                }
            });
        }

        Ok(Self {
            grab_tx,
            shutdown_tx,
            edge_tracker,
            device_count,
        })
    }

    pub async fn update_layout(&self, layout: ScreenLayout) {
        self.edge_tracker.lock().await.update_layout(layout);
    }

    pub async fn set_grabbed_with_edge(&self, grabbed: bool, edge: Option<ScreenEdge>) {
        if grabbed {
            self.edge_tracker.lock().await.enter_remote(edge);
        } else {
            self.edge_tracker
                .lock()
                .await
                .enter_local(edge.map(|e| e.opposite()));
        }
        let _ = self.grab_tx.send(grabbed);
    }

    pub fn set_grabbed(&self, grabbed: bool) {
        let _ = self.grab_tx.send(grabbed);
    }

    pub fn is_grabbed(&self) -> bool {
        *self.grab_tx.borrow()
    }

    pub fn shutdown(&self) {
        let _ = self.grab_tx.send(false);
        let _ = self.shutdown_tx.send(true);
    }
}

impl Drop for EvdevCaptureController {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn is_keyboard_or_mouse(device: &Device) -> bool {
    let has_keyboard_keys = device
        .supported_keys()
        .map(|keys| keys.contains(Key::KEY_ENTER) && keys.contains(Key::KEY_A))
        .unwrap_or(false);

    let has_mouse_axes = device
        .supported_relative_axes()
        .map(|axes| axes.contains(RelativeAxisType::REL_X) && axes.contains(RelativeAxisType::REL_Y))
        .unwrap_or(false);

    let has_mouse_buttons = device
        .supported_keys()
        .map(|keys| keys.contains(Key::BTN_LEFT))
        .unwrap_or(false);

    has_keyboard_keys || (has_mouse_axes && has_mouse_buttons)
}

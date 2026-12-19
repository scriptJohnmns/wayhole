use eframe::egui;
use std::path::PathBuf;
use std::sync::mpsc as std_mpsc;
use std::time::Duration;
use tokio::net::UnixStream;
use tokio::sync::mpsc as tokio_mpsc;
use tracing::{debug, info, warn};
use wayhole_core::framing::{read_json_frame, write_json_frame};
use wayhole_core::ipc::MAX_IPC_FRAME_BYTES;
use wayhole_core::{IpcEvent, IpcRequest};

#[derive(Debug, Clone)]
pub enum IpcClientMessage {
    Connected,
    Disconnected(String),
    Event(IpcEvent),
}

pub struct IpcClientHandle {
    req_tx: tokio_mpsc::UnboundedSender<IpcRequest>,
    ev_rx: std_mpsc::Receiver<IpcClientMessage>,
}

impl IpcClientHandle {
    pub fn spawn(socket_path: PathBuf, ctx: egui::Context) -> Self {
        let (req_tx, mut req_rx) = tokio_mpsc::unbounded_channel::<IpcRequest>();
        let (ev_tx, ev_rx) = std_mpsc::channel::<IpcClientMessage>();

        std::thread::Builder::new()
            .name("wayhole-ipc-client".to_string())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("failed to build tokio runtime for IPC client");

                rt.block_on(async move {
                    loop {
                        match UnixStream::connect(&socket_path).await {
                            Ok(stream) => {
                                info!("conectado ao wayholed em {}", socket_path.display());
                                let _ = ev_tx.send(IpcClientMessage::Connected);
                                ctx.request_repaint();

                                let (mut reader, mut writer) = stream.into_split();

                                // Registra o ambiente Wayland da sessão gráfica para que o
                                // daemon possa operar wl-paste/wl-copy sem privilégios na GUI.
                                let env_req = IpcRequest::RegisterSessionEnv {
                                    wayland_display: std::env::var("WAYLAND_DISPLAY").ok(),
                                    xdg_runtime_dir: std::env::var("XDG_RUNTIME_DIR").ok(),
                                };
                                let _ = write_json_frame(&mut writer, &env_req, MAX_IPC_FRAME_BYTES)
                                    .await;

                                loop {
                                    tokio::select! {
                                        read_res = read_json_frame::<_, IpcEvent>(&mut reader, MAX_IPC_FRAME_BYTES) => {
                                            match read_res {
                                                Ok(event) => {
                                                    if ev_tx.send(IpcClientMessage::Event(event)).is_err() {
                                                        return;
                                                    }
                                                    ctx.request_repaint();
                                                }
                                                Err(e) => {
                                                    debug!("leitura IPC encerrada: {e}");
                                                    break;
                                                }
                                            }
                                        }
                                        maybe_req = req_rx.recv() => {
                                            match maybe_req {
                                                Some(req) => {
                                                    if let Err(e) = write_json_frame(&mut writer, &req, MAX_IPC_FRAME_BYTES).await {
                                                        warn!("erro ao enviar requisição IPC: {e}");
                                                        break;
                                                    }
                                                }
                                                None => return,
                                            }
                                        }
                                    }
                                }

                                let _ = ev_tx.send(IpcClientMessage::Disconnected(
                                    "Conexão perdida com wayholed; reconectando...".to_string(),
                                ));
                                ctx.request_repaint();
                            }
                            Err(e) => {
                                let _ = ev_tx.send(IpcClientMessage::Disconnected(format!(
                                    "Aguardando wayholed em {} ({})",
                                    socket_path.display(),
                                    e
                                )));
                                ctx.request_repaint();
                            }
                        }

                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                });
            })
            .expect("failed to spawn IPC thread");

        Self { req_tx, ev_rx }
    }

    pub fn send(&self, req: IpcRequest) {
        let _ = self.req_tx.send(req);
    }

    pub fn drain_messages(&self) -> Vec<IpcClientMessage> {
        let mut out = Vec::new();
        while let Ok(msg) = self.ev_rx.try_recv() {
            out.push(msg);
        }
        out
    }
}

use anyhow::{Context, Result};
use std::collections::HashSet;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{mpsc, RwLock};
use tracing::{debug, info, warn};
use wayhole_core::ClipboardMime;

/// MIME types usados por gerenciadores de senha no KDE Plasma / Wayland para marcar segredos.
const SENSITIVE_MIME_HINTS: &[&str] = &[
    "x-kde-passwordmanagerhint",
    "application/x-kde-passwordmanagerhint",
    "x-keepassxc-password",
    "x-bitwarden",
    "text/x-password",
    "sensitive",
    "application/x-gnome-password",
];

#[derive(Debug, Clone, Default)]
pub struct WaylandSessionEnv {
    pub wayland_display: Option<String>,
    pub xdg_runtime_dir: Option<String>,
}

impl WaylandSessionEnv {
    pub fn from_process_env() -> Self {
        Self {
            wayland_display: std::env::var("WAYLAND_DISPLAY").ok().filter(|s| !s.is_empty()),
            xdg_runtime_dir: std::env::var("XDG_RUNTIME_DIR").ok().filter(|s| !s.is_empty()),
        }
    }
}

#[derive(Debug, Clone)]
pub struct LocalClipboardChange {
    pub mime: ClipboardMime,
    pub data: Vec<u8>,
    pub blake3_hash: [u8; 32],
}

#[derive(Debug, Default)]
struct EchoGuard {
    /// Último hash BLAKE3 gravado vindo da rede (para suprimir eco local).
    last_remote_hash: Option<[u8; 32]>,
    last_remote_at: Option<Instant>,
    /// Último hash BLAKE3 lido e já propagado localmente (evita duplicatas repetidas).
    last_propagated_hash: Option<[u8; 32]>,
}

/// Gerenciador de clipboard Wayland (`wl-paste` / `wl-copy`) com proteção anti-eco BLAKE3
/// e filtro de senhas compatível com KDE Plasma / KeePassXC / Bitwarden.
#[derive(Clone)]
pub struct ClipboardManager {
    session_env: Arc<RwLock<WaylandSessionEnv>>,
    echo_guard: Arc<RwLock<EchoGuard>>,
    enabled: Arc<RwLock<bool>>,
    password_filter_enabled: Arc<RwLock<bool>>,
    max_bytes: usize,
}

impl ClipboardManager {
    pub fn new(enabled: bool, password_filter_enabled: bool, max_bytes: usize) -> Self {
        Self {
            session_env: Arc::new(RwLock::new(WaylandSessionEnv::from_process_env())),
            echo_guard: Arc::new(RwLock::new(EchoGuard::default())),
            enabled: Arc::new(RwLock::new(enabled)),
            password_filter_enabled: Arc::new(RwLock::new(password_filter_enabled)),
            max_bytes,
        }
    }

    pub async fn update_session_env(
        &self,
        wayland_display: Option<String>,
        xdg_runtime_dir: Option<String>,
    ) {
        let mut env = self.session_env.write().await;
        if let Some(wd) = wayland_display.filter(|s| !s.is_empty()) {
            env.wayland_display = Some(wd);
        }
        if let Some(xrd) = xdg_runtime_dir.filter(|s| !s.is_empty()) {
            env.xdg_runtime_dir = Some(xrd);
        }
        debug!(
            "Clipboard Wayland env atualizado: display={:?}, runtime={:?}",
            env.wayland_display, env.xdg_runtime_dir
        );
    }

    pub async fn set_enabled(&self, enabled: bool) {
        *self.enabled.write().await = enabled;
    }

    pub async fn set_password_filter_enabled(&self, enabled: bool) {
        *self.password_filter_enabled.write().await = enabled;
    }

    pub async fn is_enabled(&self) -> bool {
        *self.enabled.read().await
    }

    /// Inicia o observador contínuo do clipboard Wayland em background.
    ///
    /// Usa `wl-paste --watch` quando disponível para latência quase zero, com reinício
    /// automático caso a sessão Wayland seja recriada ou `WAYLAND_DISPLAY` chegue depois via IPC.
    pub fn spawn_watcher(&self, tx: mpsc::UnboundedSender<LocalClipboardChange>) {
        let manager = self.clone();
        tokio::spawn(async move {
            loop {
                if !manager.is_enabled().await {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    continue;
                }

                let env_snapshot = manager.session_env.read().await.clone();
                if env_snapshot.wayland_display.is_none() {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    continue;
                }

                // Usa `wl-paste --watch sh -c 'echo CHANGED'` para acordar apenas quando o
                // compositor Wayland sinalizar uma nova seleção de clipboard.
                let mut cmd = Command::new("wl-paste");
                cmd.args(["--watch", "echo", "CHANGED"])
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .kill_on_drop(true);
                apply_wayland_env(&mut cmd, &env_snapshot);

                match cmd.spawn() {
                    Ok(mut child) => {
                        info!("watcher de clipboard Wayland iniciado (wl-paste --watch)");
                        if let Some(stdout) = child.stdout.take() {
                            let mut lines = BufReader::new(stdout).lines();
                            while let Ok(Some(_line)) = lines.next_line().await {
                                if !manager.is_enabled().await {
                                    continue;
                                }
                                if let Err(e) = manager.inspect_and_emit(&tx).await {
                                    debug!("clipboard inspect ignorado: {e}");
                                }
                            }
                        }
                        let _ = child.wait().await;
                        debug!("wl-paste --watch encerrou; reiniciando em 1s");
                    }
                    Err(e) => {
                        warn!(
                            "não foi possível iniciar wl-paste --watch ({e}); tentando novamente em 3s"
                        );
                        tokio::time::sleep(Duration::from_secs(3)).await;
                        continue;
                    }
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        });
    }

    /// Aplica conteúdo recebido de um peer remoto no clipboard local via `wl-copy`,
    /// registrando o hash BLAKE3 antes da escrita para eliminar qualquer loop/eco.
    pub async fn apply_remote_clipboard(
        &self,
        mime: ClipboardMime,
        data: &[u8],
        blake3_hash: [u8; 32],
    ) -> Result<()> {
        if !self.is_enabled().await {
            return Ok(());
        }
        if data.len() > self.max_bytes {
            anyhow::bail!(
                "clipboard remoto excede limite máximo ({} > {})",
                data.len(),
                self.max_bytes
            );
        }

        // Registra o hash ANTES de invocar wl-copy para que o evento gerado no wl-paste --watch
        // seja reconhecido imediatamente como eco e descartado.
        {
            let mut guard = self.echo_guard.write().await;
            guard.last_remote_hash = Some(blake3_hash);
            guard.last_remote_at = Some(Instant::now());
            guard.last_propagated_hash = Some(blake3_hash);
        }

        let env_snapshot = self.session_env.read().await.clone();
        let mut cmd = Command::new("wl-copy");
        cmd.arg("--type")
            .arg(mime.as_mime_str())
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        apply_wayland_env(&mut cmd, &env_snapshot);

        let mut child = cmd.spawn().context("failed to spawn wl-copy")?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(data).await?;
            stdin.shutdown().await?;
        }

        // `wl-copy` faz fork para servir a seleção em Wayland e retorna rapidamente.
        let status = tokio::time::timeout(Duration::from_secs(3), child.wait()).await;
        match status {
            Ok(Ok(exit)) if exit.success() => {
                debug!(
                    "clipboard remoto aplicado ({}, {} bytes)",
                    mime.as_mime_str(),
                    data.len()
                );
                Ok(())
            }
            Ok(Ok(exit)) => anyhow::bail!("wl-copy falhou com código {exit}"),
            Ok(Err(e)) => Err(e.into()),
            Err(_) => {
                debug!("wl-copy ainda ativo servindo seleção; prosseguindo");
                Ok(())
            }
        }
    }

    async fn inspect_and_emit(
        &self,
        tx: &mpsc::UnboundedSender<LocalClipboardChange>,
    ) -> Result<()> {
        let env_snapshot = self.session_env.read().await.clone();
        let types = list_clipboard_types(&env_snapshot).await?;
        if types.is_empty() {
            return Ok(());
        }

        // Filtro de senhas (KDE Plasma / KeePassXC / Bitwarden / etc.)
        if *self.password_filter_enabled.read().await && is_sensitive_clipboard(&types, &env_snapshot).await {
            info!("clipboard bloqueado pelo filtro de senhas (MIME sensível detectado)");
            return Ok(());
        }

        // Prioriza image/png se disponível, senão text/plain;charset=utf-8
        let chosen_mime = if types.iter().any(|t| t.eq_ignore_ascii_case("image/png")) {
            ClipboardMime::ImagePng
        } else if types.iter().any(|t| {
            let l = t.to_ascii_lowercase();
            l.starts_with("text/plain") || l == "utf8_string"
        }) {
            ClipboardMime::TextUtf8
        } else {
            return Ok(());
        };

        let data = read_clipboard_bytes(&env_snapshot, chosen_mime).await?;
        if data.is_empty() || data.len() > self.max_bytes {
            return Ok(());
        }

        let hash = *blake3::hash(&data).as_bytes();

        // Proteção contra eco / loop infinito
        {
            let mut guard = self.echo_guard.write().await;
            if guard.last_remote_hash == Some(hash) {
                if let Some(at) = guard.last_remote_at {
                    if at.elapsed() < Duration::from_secs(30) {
                        debug!("eco de clipboard suprimido (hash BLAKE3 idêntico ao remoto)");
                        return Ok(());
                    }
                }
            }
            if guard.last_propagated_hash == Some(hash) {
                return Ok(());
            }
            guard.last_propagated_hash = Some(hash);
        }

        let _ = tx.send(LocalClipboardChange {
            mime: chosen_mime,
            data,
            blake3_hash: hash,
        });
        Ok(())
    }
}

fn apply_wayland_env(cmd: &mut Command, env: &WaylandSessionEnv) {
    if let Some(wd) = &env.wayland_display {
        cmd.env("WAYLAND_DISPLAY", wd);
    }
    if let Some(xrd) = &env.xdg_runtime_dir {
        cmd.env("XDG_RUNTIME_DIR", xrd);
    }
}

async fn list_clipboard_types(env: &WaylandSessionEnv) -> Result<HashSet<String>> {
    let mut cmd = Command::new("wl-paste");
    cmd.arg("--list-types")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    apply_wayland_env(&mut cmd, env);

    let out = tokio::time::timeout(Duration::from_secs(2), cmd.output())
        .await
        .context("timeout listing clipboard types")??;
    if !out.status.success() {
        return Ok(HashSet::new());
    }
    let text = String::from_utf8_lossy(&out.stdout);
    Ok(text
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect())
}

async fn read_clipboard_bytes(env: &WaylandSessionEnv, mime: ClipboardMime) -> Result<Vec<u8>> {
    let mut cmd = Command::new("wl-paste");
    cmd.arg("--no-newline")
        .arg("--type")
        .arg(mime.as_mime_str())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    apply_wayland_env(&mut cmd, env);

    let out = tokio::time::timeout(Duration::from_secs(3), cmd.output())
        .await
        .context("timeout reading clipboard content")??;
    if !out.status.success() {
        anyhow::bail!("wl-paste retornou erro para {}", mime.as_mime_str());
    }
    Ok(out.stdout)
}

/// Verifica se os MIME types anunciados indicam conteúdo de senha/segredo.
pub fn has_sensitive_mime_type(types: &HashSet<String>) -> bool {
    types.iter().any(|t| {
        let lower = t.to_ascii_lowercase();
        SENSITIVE_MIME_HINTS.iter().any(|hint| lower.contains(hint))
    })
}

async fn is_sensitive_clipboard(types: &HashSet<String>, env: &WaylandSessionEnv) -> bool {
    if !has_sensitive_mime_type(types) {
        return false;
    }
    // No KDE Plasma/Klipper, `x-kde-passwordManagerHint` normalmente tem valor "secret".
    // Se o MIME estiver presente e não disser explicitamente "public"/"false", bloqueamos por segurança.
    if let Some(kde_mime) = types
        .iter()
        .find(|t| t.to_ascii_lowercase().contains("x-kde-passwordmanagerhint"))
    {
        let mut cmd = Command::new("wl-paste");
        cmd.arg("--no-newline")
            .arg("--type")
            .arg(kde_mime)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        apply_wayland_env(&mut cmd, env);
        if let Ok(Ok(out)) = tokio::time::timeout(Duration::from_secs(1), cmd.output()).await {
            let val = String::from_utf8_lossy(&out.stdout).trim().to_ascii_lowercase();
            if val == "false" || val == "0" || val == "public" {
                return false;
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_kde_and_password_manager_mimes() {
        let mut types = HashSet::new();
        types.insert("text/plain;charset=utf-8".to_string());
        assert!(!has_sensitive_mime_type(&types));

        types.insert("x-kde-passwordManagerHint".to_string());
        assert!(has_sensitive_mime_type(&types));
    }
}

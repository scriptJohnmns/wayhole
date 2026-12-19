# wayhole

**`wayhole`** é um aplicativo **Linux-only** escrito em **Rust** que unifica em um sistema modular:

1. **KVM de software a nível de kernel** (`evdev` + `EVIOCGRAB` + `/dev/uinput`) — funciona nativamente em **Wayland (KDE Plasma + NVIDIA)**, X11 e TTY, **sem** depender de X11, XWayland, `libei` ou `xdg-desktop-portal`.
2. **Clipboard compartilhado em tempo real** (`text/plain;charset=utf-8` e `image/png`) via `wl-paste` / `wl-copy`, com proteção anti-eco por hash **BLAKE3** e filtro de senhas compatível com KDE Plasma/KeePassXC (`x-kde-passwordManagerHint`).
3. **Transferência de arquivos via Drop Widget flutuante animado** (`egui`/`eframe`) com **streaming assíncrono direto do disco** (uso constante de RAM em chunks de 64 KiB), verificação de integridade **BLAKE3** e descoberta automática na LAN via **mDNS** (`_wayhole._udp.local.`).

---

## Arquitetura do Workspace

```text
wayhole/
├── Cargo.toml
├── core/          # Protocolo binário, framing, bitmask de teclas (1024 bits), IPC e config
├── wayholed/      # Daemon: evdev + EVIOCGRAB + uinput, QUIC (quinn), mDNS, clipboard, streaming BLAKE3
├── wayhole-gui/   # GUI sem privilégios: egui/eframe + Drop Widget flutuante animado via Unix socket
└── packaging/     # Regra udev (/dev/uinput) e unit systemd com isolamento de privilégios
```

### Isolamento de Canais QUIC (Prioridades)
Cada stream na conexão QUIC (TLS 1.3 + mTLS com certificado autoassinado e pinning SHA-256) é isolado por um cabeçalho `StreamKind`:
- `Input` (`priority = 100`): stream exclusivo para eventos `evdev` (mouse/teclado), garantindo que uploads pesados nunca travem o cursor.
- `Control` (`priority = 80`): pareamento, troca de foco, `ReleaseAllKeys` e heartbeat/RTT.
- `Clipboard` (`priority = 20`): stream dedicado por sincronização de texto UTF-8 ou PNG.
- `FileTransfer` (`priority = -10`): stream bidirecional dedicado em streaming direto de/para disco com trailer e ACK BLAKE3.

---

## Início Rápido (1 Comando)

### 1. Testar agora no mesmo PC (2 máquinas simuladas + Drop Widget)
```bash
./scripts/demo.sh
```
Compila automaticamente, abre dois daemons (`PC-A` e `PC-B`) e duas janelas do `wayhole-gui` para você testar pareamento SHA-256, Drop Widget animado e transferência BLAKE3 sem alterar nada no sistema.

### 2. Instalar pronto para uso real (KVM `evdev`/`uinput` + systemd + menu KDE)
```bash
./scripts/install.sh
```
Compila em `--release`, instala `/usr/local/bin/wayholed` e `/usr/local/bin/wayhole-gui`, cria o usuário isolado `wayhole` (grupo `input`), configura `/dev/uinput` via `udev`, inicia o serviço `wayholed.service`, libera a porta UDP `42420` + mDNS no `firewalld` e cria os atalhos **wayhole** e **wayhole Drop Widget** no menu do KDE Plasma.

Para desinstalar depois:
```bash
./scripts/uninstall.sh
```

---

## Compilação Manual

```bash
cargo build --release
```

Os binários gerados ficam em:
- `target/release/wayholed`
- `target/release/wayhole-gui`

---

## Configuração de Permissões (Isolamento de Privilégios)

A interface gráfica (`wayhole-gui`) **recusa executar como `root`** e não precisa de acesso a `/dev/input` nem `/dev/uinput`.

### Opção Recomendada (Systemd + usuário dedicado `wayhole`)
```bash
sudo useradd --system --no-create-home --user-group wayhole
sudo usermod -aG wayhole "$USER"
sudo cp packaging/99-wayhole-uinput.rules /etc/udev/rules.d/
sudo udevadm control --reload-rules && sudo udevadm trigger
sudo modprobe uinput
sudo install -m 0755 target/release/wayholed /usr/local/bin/wayholed
sudo install -m 0755 target/release/wayhole-gui /usr/local/bin/wayhole-gui
sudo cp packaging/wayholed.service /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl enable --now wayholed
```
Depois, abra a GUI como usuário normal (sem `sudo`):
```bash
wayhole-gui --socket /run/wayhole/wayholed.sock
# ou diretamente no modo Drop Widget flutuante:
wayhole-gui --socket /run/wayhole/wayholed.sock --drop-widget
```

### Modo Rápido de Desenvolvimento / Teste Local
Para testar comunicação QUIC, pareamento SHA-256, clipboard e Drop Widget sem precisar de `/dev/input`:
```bash
# Terminal 1 (daemon)
cargo run -p wayholed -- --no-evdev

# Terminal 2 (GUI sem privilégios)
cargo run -p wayhole-gui
```

---

## Atalhos Padrão (evdev)
- **Alternar foco KVM:** `ScrollLock` (configurável em `config.toml`, ex: `Ctrl+Alt+Shift+S`)
- **Emergência (soltar `EVIOCGRAB` e todas as teclas presas):** `Ctrl+Alt+Esc`

## Pareamento Seguro (TLS 1.3 + Pinning SHA-256)
Na primeira conexão entre duas máquinas:
1. Ambas exibem o código curto (`XXXX-XXXX`) e o fingerprint SHA-256 completo na janela do `wayhole-gui`.
2. Enquanto o pareamento não for aceito nos dois lados, **nenhum** stream de input, clipboard ou arquivo é permitido.
3. Após clicar em **Aceitar e Pinar**, o fingerprint SHA-256 é salvo em `config.toml`; conexões futuras com fingerprint divergente são bloqueadas automaticamente.

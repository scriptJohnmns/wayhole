#!/usr/bin/env bash
# Compila o wayhole em modo release e instala tudo no sistema:
#  - binários em /usr/local/bin/wayholed e /usr/local/bin/wayhole-gui
#  - usuário isolado 'wayhole' (grupo 'input' para evdev/uinput; GUI continua 100% sem privilégios)
#  - regra udev para /dev/uinput
#  - serviço systemd wayholed.service + ACL imediata no socket para seu usuário
#  - atalhos no menu do KDE Plasma (wayhole + wayhole Drop Widget)
#  - abertura opcional de porta 42420/udp + mDNS no firewalld (Fedora)
set -euo pipefail

if [[ "${EUID}" -eq 0 ]]; then
    echo "Execute este script como seu usuário normal (NÃO use 'sudo ./scripts/install.sh')." >&2
    echo "O script pedirá sudo apenas nas etapas de instalação no sistema." >&2
    exit 1
fi

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

TARGET_USER="$USER"

if [[ -f "$HOME/.cargo/env" ]]; then
    # shellcheck disable=SC1091
    source "$HOME/.cargo/env"
fi

if ! command -v cargo >/dev/null 2>&1; then
    echo "Erro: 'cargo' não encontrado. Instale o Rust primeiro via https://rustup.rs" >&2
    exit 1
fi

echo "==> [1/6] Compilando binários otimizados (--release)..."
cargo build --release --workspace

echo "==> [2/6] Criando usuário de sistema isolado 'wayhole'..."
if ! id -u wayhole >/dev/null 2>&1; then
    sudo useradd --system --no-create-home --user-group wayhole
fi
sudo usermod -aG wayhole "$TARGET_USER"

echo "==> [3/6] Instalando binários e atalhos no menu de aplicativos..."
sudo install -Dm755 target/release/wayholed /usr/local/bin/wayholed
sudo install -Dm755 target/release/wayhole-gui /usr/local/bin/wayhole-gui
sudo install -Dm644 packaging/wayhole.svg /usr/local/share/icons/hicolor/scalable/apps/wayhole.svg
sudo install -Dm644 packaging/wayhole.desktop /usr/local/share/applications/wayhole.desktop
sudo install -Dm644 packaging/wayhole-drop.desktop /usr/local/share/applications/wayhole-drop.desktop
if command -v update-desktop-database >/dev/null 2>&1; then
    sudo update-desktop-database /usr/local/share/applications 2>/dev/null || true
fi

echo "==> [4/6] Instalando regra udev (/dev/uinput) e carregando módulo do kernel..."
sudo install -Dm644 packaging/99-wayhole-uinput.rules /etc/udev/rules.d/99-wayhole-uinput.rules
sudo modprobe uinput || true
sudo udevadm control --reload-rules
sudo udevadm trigger --subsystem-match=misc --sysname-match=uinput || true

echo "==> [5/6] Instalando e iniciando serviço systemd (wayholed.service)..."
sudo install -Dm644 packaging/wayholed.service /etc/systemd/system/wayholed.service

# Permite que o usuário atual converse com /run/wayhole/wayholed.sock e acesse downloads
# imediatamente, mesmo antes de fazer logout/login para ativar o grupo 'wayhole' na sessão.
if command -v setfacl >/dev/null 2>&1; then
    sudo mkdir -p /etc/systemd/system/wayholed.service.d
    sudo tee /etc/systemd/system/wayholed.service.d/user-acl.conf >/dev/null <<'EOF'
[Service]
ExecStartPost=+/usr/bin/bash -c 'i=0; while [ $i -lt 50 ]; do [ -S /run/wayhole/wayholed.sock ] && break; sleep 0.1; i=$((i+1)); done; /usr/bin/setfacl -m u:__TARGET_USER__:rx /run/wayhole; /usr/bin/setfacl -m u:__TARGET_USER__:rw /run/wayhole/wayholed.sock; /usr/bin/mkdir -p /var/lib/wayhole/downloads; /usr/bin/setfacl -m u:__TARGET_USER__:rwx,d:u:__TARGET_USER__:rwx /var/lib/wayhole/downloads'
EOF
    sudo sed -i "s/__TARGET_USER__/${TARGET_USER}/g" /etc/systemd/system/wayholed.service.d/user-acl.conf
fi

# Atalho amigável na pasta Downloads do usuário (se ainda não existir)
if [[ -d "$HOME/Downloads" && ! -e "$HOME/Downloads/wayhole" ]]; then
    ln -s /var/lib/wayhole/downloads "$HOME/Downloads/wayhole" || true
fi

sudo systemctl daemon-reload
sudo systemctl restart wayholed.service
sudo systemctl enable wayholed.service

echo "==> [6/6] Verificando firewall (firewalld)..."
if command -v firewall-cmd >/dev/null 2>&1 && systemctl is-active --quiet firewalld; then
    sudo firewall-cmd --add-port=42420/udp --permanent >/dev/null || true
    sudo firewall-cmd --add-service=mdns --permanent >/dev/null || true
    sudo firewall-cmd --reload >/dev/null || true
    echo "    Porta 42420/udp e mDNS liberados no firewalld."
else
    echo "    firewalld não detectado/ativo; lembre-se de liberar UDP 42420 e mDNS (UDP 5353) se usar firewall."
fi

echo ""
echo "======================================================================"
echo "  wayhole instalado e ativo!"
echo "======================================================================"
echo "  Status do daemon : systemctl status wayholed"
echo "  Abrir painel GUI : wayhole-gui  (ou pelo menu do KDE Plasma)"
echo "  Abrir Drop Widget: wayhole-gui --drop-widget"
echo "  Atalhos KVM      : ScrollLock (alternar) | Ctrl+Alt+Esc (emergência)"
echo "======================================================================"

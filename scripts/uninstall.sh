#!/usr/bin/env bash
# Remove completamente os binários, serviço systemd, regra udev e atalhos do wayhole.
set -euo pipefail

echo "==> Parando e removendo serviço wayholed..."
sudo systemctl disable --now wayholed.service 2>/dev/null || true
sudo rm -rf /etc/systemd/system/wayholed.service /etc/systemd/system/wayholed.service.d
sudo systemctl daemon-reload

echo "==> Removendo binários, regra udev e atalhos..."
sudo rm -f /usr/local/bin/wayholed /usr/local/bin/wayhole-gui
sudo rm -f /etc/udev/rules.d/99-wayhole-uinput.rules
sudo rm -f /usr/local/share/applications/wayhole.desktop /usr/local/share/applications/wayhole-drop.desktop
sudo rm -f /usr/local/share/icons/hicolor/scalable/apps/wayhole.svg

sudo udevadm control --reload-rules 2>/dev/null || true
echo "==> wayhole removido. (Os arquivos de configuração em /var/lib/wayhole e ~/.config/wayhole foram preservados.)"

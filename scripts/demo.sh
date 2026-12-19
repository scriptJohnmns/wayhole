#!/usr/bin/env bash
# Sobe uma demonstração local completa (2 máquinas simuladas: PC-A e PC-B)
# com 1 único comando — ideal para testar pareamento SHA-256, Drop Widget e BLAKE3.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

if [[ -f "$HOME/.cargo/env" ]]; then
    # shellcheck disable=SC1091
    source "$HOME/.cargo/env"
fi

if ! command -v cargo >/dev/null 2>&1; then
    echo "Erro: 'cargo' não encontrado no PATH. Instale o Rust via https://rustup.rs" >&2
    exit 1
fi

echo "==> Compilando wayholed e wayhole-gui..."
cargo build --workspace

DEMO_DIR="$(mktemp -d /tmp/wayhole-demo.XXXXXX)"
mkdir -p "$DEMO_DIR/a/downloads" "$DEMO_DIR/b/downloads"

PIDS=()
cleanup() {
    echo ""
    echo "==> Encerrando demonstração e limpando arquivos temporários..."
    for pid in "${PIDS[@]:-}"; do
        kill "$pid" 2>/dev/null || true
    done
    wait 2>/dev/null || true
    rm -rf "$DEMO_DIR"
    echo "==> Tudo encerrado."
}
trap cleanup EXIT INT TERM

echo "==> Iniciando daemon PC-A (porta 42420)..."
./target/debug/wayholed \
    --no-evdev \
    --hostname PC-A \
    --port 42420 \
    --config "$DEMO_DIR/a/config.toml" \
    --socket "$DEMO_DIR/a/wayholed.sock" \
    >"$DEMO_DIR/a/daemon.log" 2>&1 &
PIDS+=("$!")

echo "==> Iniciando daemon PC-B (porta 42421)..."
./target/debug/wayholed \
    --no-evdev \
    --hostname PC-B \
    --port 42421 \
    --config "$DEMO_DIR/b/config.toml" \
    --socket "$DEMO_DIR/b/wayholed.sock" \
    >"$DEMO_DIR/b/daemon.log" 2>&1 &
PIDS+=("$!")

# Aguarda os Unix sockets ficarem prontos
for sock in "$DEMO_DIR/a/wayholed.sock" "$DEMO_DIR/b/wayholed.sock"; do
    for _ in $(seq 1 40); do
        [[ -S "$sock" ]] && break
        sleep 0.1
    done
done

echo "==> Abrindo GUI do PC-A e GUI do PC-B..."
./target/debug/wayhole-gui --socket "$DEMO_DIR/a/wayholed.sock" &
PIDS+=("$!")
./target/debug/wayhole-gui --socket "$DEMO_DIR/b/wayholed.sock" &
PIDS+=("$!")

cat <<'EOF'

======================================================================
  wayhole DEMO LOCAL NO AR! (PC-A :42420  <-->  PC-B :42421)
======================================================================
  Como testar agora:
   1. Na janela do PC-A, conecte em: 127.0.0.1:42421
      (ou clique em "Conectar & Parear" no peer descoberto via mDNS).
   2. Clique em "Aceitar e Pinar" nas DUAS janelas após conferir o código.
   3. Clique em "✦ Abrir Drop Widget" e arraste qualquer arquivo para
      dentro do portal animado!
   4. Feche as janelas ou pressione Ctrl+C aqui para encerrar tudo.
======================================================================
EOF

wait "${PIDS[2]}" "${PIDS[3]}" 2>/dev/null || true

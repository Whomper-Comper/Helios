#!/usr/bin/env bash
set -euo pipefail

# Initial setup for Oracle Linux ARM64 (Ampere aarch64) running HvN Elo directly on port 80.
APP_USER="hvn-elo"
APP_DIR="/opt/hvn-elo"
REPO_DIR="${1:-$(pwd)}"

if [[ $EUID -ne 0 ]]; then
  echo "Run as root (sudo bash deploy/setup-vm.sh)" >&2
  exit 1
fi

echo "==> Installing build and runtime dependencies..."
dnf install -y gcc git curl sqlite

if ! id -u "$APP_USER" >/dev/null 2>&1; then
  useradd --system --no-create-home --shell /sbin/nologin "$APP_USER"
fi

mkdir -p "$APP_DIR/bin" "$APP_DIR/public"

if ! command -v cargo >/dev/null 2>&1; then
  echo "==> Installing Rust toolchain..."
  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
  export PATH="$HOME/.cargo/bin:$PATH"
fi

echo "==> Building release binary natively on ARM64..."
cd "$REPO_DIR"
cargo build --release

install -m 0755 target/release/hvn-elo "$APP_DIR/bin/hvn-elo"
rm -rf "$APP_DIR/public"
cp -r public "$APP_DIR/public"
chown -R "$APP_USER:$APP_USER" "$APP_DIR"

echo "==> Installing systemd service..."
install -m 0644 deploy/hvn-elo.service /etc/systemd/system/hvn-elo.service
systemctl daemon-reload
systemctl enable --now hvn-elo.service

if command -v firewall-cmd >/dev/null 2>&1 && systemctl is-active --quiet firewalld; then
  echo "==> Opening HTTP port 80 in firewalld..."
  firewall-cmd --permanent --add-service=http
  firewall-cmd --reload
fi

echo "==> Verifying /api/health on port 80..."
sleep 1
curl -fsS http://127.0.0.1/api/health
echo ""
echo "HvN Elo setup complete."

#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BRIDGE_SCRIPT="$SCRIPT_DIR/gmessages-bridge.mjs"
PORT="${GX470_GMESSAGES_PORT:-18480}"
TOKEN="${GX470_GMESSAGES_TOKEN:-}"
PRINT_ONLY=0

for arg in "$@"; do
  case "$arg" in
    --print-only) PRINT_ONLY=1 ;;
  esac
done

if ! command -v node >/dev/null 2>&1; then
  echo "Node.js 18+ is required on the home Linux server." >&2
  exit 1
fi

NODE_BIN="$(command -v node)"
TAILSCALE_HOST="$(hostname -s 2>/dev/null || echo home-server)"
if command -v tailscale >/dev/null 2>&1; then
  TS_IP="$(tailscale ip -4 2>/dev/null | head -n 1 || true)"
  if [ -n "$TS_IP" ]; then
    TAILSCALE_HOST="$TS_IP"
  fi
fi

UNIT_CONTENT="[Unit]
Description=GX 470 Google Messages Tailscale Bridge
After=network-online.target

[Service]
Type=simple
WorkingDirectory=$HOME/.local/share/gx470-comms-bridge
ExecStart=$NODE_BIN $BRIDGE_SCRIPT --port $PORT
Environment=GX470_GMESSAGES_PORT=$PORT
Environment=GX470_GMESSAGES_TOKEN=$TOKEN
Restart=on-failure
RestartSec=3

[Install]
WantedBy=default.target
"

if [ "$PRINT_ONLY" = "1" ] || [ "$(uname -s)" != "Linux" ]; then
  echo "# --- gx470-comms-bridge.service ---"
  printf '%s' "$UNIT_CONTENT"
else
  mkdir -p "$HOME/.config/systemd/user" "$HOME/.local/share/gx470-comms-bridge"
  UNIT_PATH="$HOME/.config/systemd/user/gx470-comms-bridge.service"
  printf '%s' "$UNIT_CONTENT" > "$UNIT_PATH"
  systemctl --user daemon-reload
  systemctl --user enable --now gx470-comms-bridge.service
  echo "Installed and started $UNIT_PATH"
fi

echo ""
echo "Add to Pi 5 gx470-ui environment (or paste URL into Settings -> Communications & Bridges):"
echo "  export GX470_GMESSAGES_URL=\"http://$TAILSCALE_HOST:$PORT\""
if [ -n "$TOKEN" ]; then
  echo "  export GX470_GMESSAGES_TOKEN=\"$TOKEN\""
fi

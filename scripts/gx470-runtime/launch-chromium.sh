#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
PROFILE_DIR="${GX470_CHROMIUM_PROFILE:-$HOME/.local/share/gx470/chromium-profile}"
EXT_DIR="$REPO_ROOT/gx470/chromium-ext/ytm-bridge"
MAP_URL="${GX470_MAP_URL:-http://127.0.0.1:18470/map}"
YTM_URL="https://music.youtube.com"

YTM_ONLY=0
APP_MODE=0
SIGNIN_MODE=0
for arg in "$@"; do
  case "$arg" in
    --ytm-only) YTM_ONLY=1 ;;
    --app) APP_MODE=1 ;;
    --signin) SIGNIN_MODE=1 ;;
  esac
done

mkdir -p "$PROFILE_DIR"

CHROME_BIN="${GX470_CHROMIUM_BIN:-}"
if [ -z "$CHROME_BIN" ]; then
  for cand in chromium chromium-browser google-chrome "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome" "/Applications/Chromium.app/Contents/MacOS/Chromium"; do
    if command -v "$cand" >/dev/null 2>&1 || [ -x "$cand" ]; then
      CHROME_BIN="$cand"
      break
    fi
  done
fi

if [ -z "$CHROME_BIN" ]; then
  echo "No Chromium/Chrome binary found. Set GX470_CHROMIUM_BIN." >&2
  exit 1
fi

FLAGS=(
  "--user-data-dir=$PROFILE_DIR"
  "--load-extension=$EXT_DIR"
  "--no-first-run"
  "--no-default-browser-check"
  "--autoplay-policy=no-user-gesture-required"
  "--disable-features=MediaSessionService"
)

if [ "$(uname -s)" = "Linux" ]; then
  FLAGS+=(
    "--ozone-platform-hint=auto"
    "--use-gl=angle"
    "--use-angle=gles"
    "--ignore-gpu-blocklist"
  )
fi

if [ "$SIGNIN_MODE" -eq 1 ]; then
  exec "$CHROME_BIN" "${FLAGS[@]}" "--window-size=960,1280" "--app=https://accounts.google.com/ServiceLogin?service=youtube&continue=https%3A%2F%2Fmusic.youtube.com%2F"
elif [ "$APP_MODE" -eq 1 ]; then
  exec "$CHROME_BIN" "${FLAGS[@]}" "--app=$YTM_URL"
elif [ "$YTM_ONLY" -eq 1 ]; then
  exec "$CHROME_BIN" "${FLAGS[@]}" "$YTM_URL"
else
  exec "$CHROME_BIN" "${FLAGS[@]}" "$MAP_URL" "$YTM_URL"
fi

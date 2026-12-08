#!/usr/bin/env bash
set -euo pipefail

DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$DIR"
export PATH="$HOME/.local/bin:$PATH"

"$DIR/sync-drive.sh" pull

if systemctl --user list-unit-files fb-reup.service >/dev/null 2>&1; then
  systemctl --user start fb-reup.service
  echo "Đã bật dịch vụ FB Reup Studio tại http://127.0.0.1:3000"
  command -v xdg-open >/dev/null && xdg-open "http://127.0.0.1:3000" >/dev/null 2>&1 || true
  exit 0
fi

mkdir -p data
PID_FILE="$DIR/data/fb-reup.pid"
LOG_FILE="$DIR/data/fb-reup.log"
BIN="$DIR/target/release/fb-reup"
if [ ! -x "$BIN" ]; then
  BIN="$DIR/target/debug/fb-reup"
fi

nohup "$BIN" ui --port 3000 >>"$LOG_FILE" 2>&1 &
echo "$!" > "$PID_FILE"
echo "Đã khởi động FB Reup Studio tại http://127.0.0.1:3000"
command -v xdg-open >/dev/null && xdg-open "http://127.0.0.1:3000" >/dev/null 2>&1 || true

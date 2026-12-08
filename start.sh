#!/usr/bin/env bash
set -euo pipefail

DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$DIR"
export PATH="$HOME/.local/bin:$PATH"

mkdir -p data
PID_FILE="$DIR/data/fb-reup.pid"
LOG_FILE="$DIR/data/fb-reup.log"
BIN="$DIR/target/release/fb-reup"

if [ ! -x "$BIN" ]; then
  BIN="$DIR/target/debug/fb-reup"
fi

if [ -f "$PID_FILE" ]; then
  OLD_PID="$(cat "$PID_FILE" 2>/dev/null || true)"
  if [ -n "$OLD_PID" ] && kill -0 "$OLD_PID" 2>/dev/null; then
    echo "FB Reup Studio đang chạy sẵn (PID $OLD_PID)."
    command -v xdg-open >/dev/null && xdg-open "http://127.0.0.1:3000" >/dev/null 2>&1 || true
    exit 0
  fi
fi

nohup "$BIN" ui --port 3000 >>"$LOG_FILE" 2>&1 &
NEW_PID=$!
echo "$NEW_PID" > "$PID_FILE"

sleep 1
if kill -0 "$NEW_PID" 2>/dev/null; then
  echo "Đã khởi động FB Reup Studio (PID $NEW_PID) tại http://127.0.0.1:3000"
  command -v notify-send >/dev/null && notify-send "FB Reup Studio" "Đã khởi động tại http://127.0.0.1:3000" || true
  command -v xdg-open >/dev/null && xdg-open "http://127.0.0.1:3000" >/dev/null 2>&1 || true
else
  echo "Khởi động thất bại! Xem log tại $LOG_FILE"
  rm -f "$PID_FILE"
  exit 1
fi

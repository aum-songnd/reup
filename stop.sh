#!/usr/bin/env bash
set -euo pipefail

DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PID_FILE="$DIR/data/fb-reup.pid"

if [ ! -f "$PID_FILE" ]; then
  if pkill -f "fb-reup ui" 2>/dev/null; then
    echo "Đã tắt FB Reup Studio."
    command -v notify-send >/dev/null && notify-send "FB Reup Studio" "Đã tắt server" || true
  else
    echo "FB Reup Studio hiện không chạy."
  fi
  exit 0
fi

PID="$(cat "$PID_FILE" 2>/dev/null || true)"
if [ -n "$PID" ] && kill -0 "$PID" 2>/dev/null; then
  kill "$PID"
  rm -f "$PID_FILE"
  echo "Đã tắt FB Reup Studio (PID $PID)."
  command -v notify-send >/dev/null && notify-send "FB Reup Studio" "Đã tắt server" || true
else
  rm -f "$PID_FILE"
  echo "FB Reup Studio đã tắt từ trước."
fi

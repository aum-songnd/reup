#!/usr/bin/env bash
set -euo pipefail

DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PID_FILE="$DIR/data/fb-reup.pid"

if systemctl --user list-unit-files fb-reup.service >/dev/null 2>&1; then
  systemctl --user stop fb-reup.service || true
  echo "Đã tắt dịch vụ FB Reup Studio."
else
  if [ -f "$PID_FILE" ]; then
    PID="$(cat "$PID_FILE" 2>/dev/null || true)"
    if [ -n "$PID" ] && kill -0 "$PID" 2>/dev/null; then
      kill "$PID"
    fi
    rm -f "$PID_FILE"
  fi
  pkill -f "fb-reup ui" 2>/dev/null || true
  echo "Đã tắt FB Reup Studio."
  "$DIR/sync-drive.sh" push
fi

#!/usr/bin/env bash
set -euo pipefail

DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ACTION="${1:-}"
RCLONE_DEST="${RCLONE_DEST:-gdrive:fb-reup/data}"
RCLONE_REMOTE="${RCLONE_DEST%%:*}:"

if ! command -v rclone >/dev/null 2>&1; then
  exit 0
fi

if ! rclone listremotes 2>/dev/null | grep -qx "$RCLONE_REMOTE"; then
  exit 0
fi

case "$ACTION" in
  pull)
    echo "Đang đồng bộ dữ liệu từ Google Drive ($RCLONE_DEST)..."
    mkdir -p "$DIR/data"
    rclone copy "$RCLONE_DEST" "$DIR/data" --update --exclude "*.log" --exclude "*.pid" \
      || echo "[Cảnh báo] Không đồng bộ được từ Drive, tiếp tục dùng dữ liệu local."
    ;;
  push)
    echo "Đang đẩy dữ liệu lên Google Drive ($RCLONE_DEST)..."
    rclone copy "$DIR/data" "$RCLONE_DEST" --exclude "*.log" --exclude "*.pid" \
      && echo "Đã đồng bộ xong lên Google Drive." \
      || echo "[Cảnh báo] Đẩy dữ liệu lên Drive thất bại."
    ;;
  *)
    echo "Cách dùng: $0 {pull|push}"
    exit 1
    ;;
esac

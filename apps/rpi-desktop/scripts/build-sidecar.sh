#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DESKTOP_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
REPO_ROOT="$(cd "$DESKTOP_DIR/../.." && pwd)"

TARGET_TRIPLE="${1:-$(rustc -vV | sed -n 's/^host: //p')}"
EXT=""
case "$TARGET_TRIPLE" in
  *windows*) EXT=".exe" ;;
esac

echo "Building rpi release binary for $TARGET_TRIPLE..."
cargo build --manifest-path "$REPO_ROOT/Cargo.toml" -p rpi-cli --release --locked

SRC_BIN="$REPO_ROOT/target/release/rpi${EXT}"
DST_DIR="$DESKTOP_DIR/src-tauri/binaries"
DST_BIN="$DST_DIR/rpi-${TARGET_TRIPLE}${EXT}"

mkdir -p "$DST_DIR"
cp "$SRC_BIN" "$DST_BIN"
chmod +x "$DST_BIN"
echo "Staged Tauri sidecar at $DST_BIN"

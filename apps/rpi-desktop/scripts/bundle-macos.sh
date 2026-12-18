#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DESKTOP_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"

"$SCRIPT_DIR/build-sidecar.sh"

cd "$DESKTOP_DIR"
"$DESKTOP_DIR/ui/node_modules/.bin/tauri" build --config "$DESKTOP_DIR/src-tauri/tauri.bundle.conf.json" "$@"

#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DESKTOP_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
REPO_ROOT="$(cd "$DESKTOP_DIR/../.." && pwd)"
UI_DIR="$DESKTOP_DIR/ui"

TMP_SPEC="$(mktemp "${TMPDIR:-/tmp}/rpi-openapi.XXXXXX.json")"
trap 'rm -f "$TMP_SPEC"' EXIT

echo "Exporting OpenAPI 3.1 contract from rpi-cli..."
cargo run --manifest-path "$REPO_ROOT/Cargo.toml" -p rpi-cli --locked -- serve openapi --out "$TMP_SPEC"

mkdir -p "$UI_DIR/src/protocol"
echo "Generating TypeScript schema into $UI_DIR/src/protocol/schema.d.ts..."
(
  cd "$UI_DIR"
  npx --no-install openapi-typescript "$TMP_SPEC" -o src/protocol/schema.d.ts
)
echo "Done."

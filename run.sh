#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")"

ISO="${B3_ISO:-Burnout 3 - Takedown.iso}"
MANIFEST="generated/symbols/manifest.toml"
BIN="generated/lifted/target/debug/b3-lifted-runner"

if [[ ! -f "$ISO" ]]; then
  echo "error: ISO not found: $ISO" >&2
  exit 1
fi

BUILD=0
ARGS=()
for arg in "$@"; do
  if [[ "$arg" == "--build" ]]; then
    BUILD=1
  else
    ARGS+=("$arg")
  fi
done

if [[ "$BUILD" -eq 1 || ! -x "$BIN" ]]; then
  cargo build --manifest-path generated/lifted/Cargo.toml -p b3-lifted-runner
fi

exec "$BIN" --iso "$ISO" --manifest "$MANIFEST" --stop-on-trap "${ARGS[@]+"${ARGS[@]}"}"

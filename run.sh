#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")"

ISO="${B3_ISO:-Burnout 3 - Takedown.iso}"
MANIFEST="generated/symbols/manifest.toml"
LIFTED_TOML="generated/lifted/Cargo.toml"
RUNNER_TOML="generated/lifted/b3-lifted-runner/Cargo.toml"
BIN="generated/lifted/target/debug/b3-lifted-runner"

BUILD=0
CODEGEN=0
ARGS=()
while [[ $# -gt 0 ]]; do
  case "$1" in
    --build)
      BUILD=1
      shift
      ;;
    --codegen)
      CODEGEN=1
      shift
      ;;
    --iso)
      ISO="${2:?missing value for --iso}"
      shift 2
      ;;
    --iso=*)
      ISO="${1#--iso=}"
      shift
      ;;
    -*)
      ARGS+=("$1")
      shift
      ;;
    *)
      if [[ "$ISO" == "${B3_ISO:-Burnout 3 - Takedown.iso}" && ! -f "$ISO" ]] || [[ -f "$1" ]]; then
        ISO="$1"
      else
        ARGS+=("$1")
      fi
      shift
      ;;
  esac
done

if [[ ! -f "$ISO" ]]; then
  echo "error: ISO not found: $ISO" >&2
  echo "usage: ./run.sh [path/to/Burnout 3 - Takedown.iso] [--codegen] [--build] [runner flags...]" >&2
  exit 1
fi

if [[ "$CODEGEN" -eq 1 || ! -f "$MANIFEST" || ! -f "$LIFTED_TOML" || ! -f "$RUNNER_TOML" ]]; then
  echo "==> Generating lifted workspace from $ISO ..."
  cargo xtask codegen --iso "$ISO"
  BUILD=1
fi

if [[ "$BUILD" -eq 1 || ! -x "$BIN" ]]; then
  echo "==> Building b3-lifted-runner ..."
  cargo build --manifest-path "$LIFTED_TOML" -p b3-lifted-runner
fi

exec "$BIN" --iso "$ISO" --manifest "$MANIFEST" --stop-on-trap "${ARGS[@]+"${ARGS[@]}"}"

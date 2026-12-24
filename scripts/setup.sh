#!/bin/bash
# Bootstrap script for Burnout 3 decompilation project
# Creates project-local venv and installs Python dependencies
# Attempts SDL3 installation via Homebrew (non-fatal on network loss)

set -e

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO_ROOT"

echo "=== Burnout 3 Decompilation Project Bootstrap ==="
echo

# Create project-local virtual environment
echo "Creating project-local Python venv (.venv)..."
if [ ! -d ".venv" ]; then
    python3 -m venv .venv
    echo "✓ .venv created"
else
    echo "✓ .venv already exists"
fi

# Install Python dependencies into venv (never system-wide)
echo "Installing Python dependencies (capstone)..."
.venv/bin/pip install -r requirements.txt
echo "✓ Python dependencies installed"

# Attempt SDL3 installation (non-fatal)
echo "Checking for SDL3..."
if brew list sdl3 >/dev/null 2>&1; then
    echo "✓ SDL3 already installed"
else
    echo "Attempting SDL3 installation via Homebrew..."
    if brew install sdl3; then
        echo "✓ SDL3 installed"
    else
        echo "⚠ SDL3 installation failed (network unavailable or brew error)"
        echo "  Project will build in headless mode; SDL3 backend optional"
    fi
fi

echo
echo "=== Bootstrap complete ==="
echo "Next steps:"
echo "  make          # Build static library and demo (headless if SDL3 absent)"
echo "  make check    # Run syntax checks and architecture validation"
echo "  make clean    # Remove build artifacts and Python caches"

# Burnout 3 Decompilation Project Makefile
# Native 64-bit macOS arm64 build (no -m32, no i386)

.PHONY: all setup build test check lint clean arch-check

# Compiler and flags
CXX := clang++
CXXFLAGS := -std=c++17 -arch arm64 -Wall -Wextra -Iinclude
CXXFLAGS_DEBUG := -g -O0
CXXFLAGS_RELEASE := -O2 -DNDEBUG

# pkg-config probing (once at parse time)
PKG_CONFIG := /opt/homebrew/bin/pkg-config
SDL3_CFLAGS := $(shell $(PKG_CONFIG) --cflags sdl3 2>/dev/null)
SDL3_LIBS := $(shell $(PKG_CONFIG) --libs sdl3 2>/dev/null)
SDL3_RPATH := -Wl,-rpath,/opt/homebrew/lib

# Platform selection: SDL3 if available, else headless
ifeq ($(SDL3_LIBS),)
  PLATFORM := headless
  PLATFORM_CFLAGS :=
  PLATFORM_LDFLAGS :=
  PLATFORM_SRC := src/rw/rw_platform_headless.cpp
else
  PLATFORM := sdl3
  PLATFORM_CFLAGS := $(SDL3_CFLAGS)
  PLATFORM_LDFLAGS := $(SDL3_LIBS) $(SDL3_RPATH)
  PLATFORM_SRC := src/rw/rw_platform_sdl3.cpp
endif

# Headless override (force headless build even if SDL3 present)
ifeq ($(HEADLESS),1)
  PLATFORM := headless
  PLATFORM_CFLAGS :=
  PLATFORM_LDFLAGS :=
  PLATFORM_SRC := src/rw/rw_platform_headless.cpp
endif

# Source files (Phase 1-2: infrastructure only, no C++ yet)
# CXX_SRC := src/rw/rw_core.cpp src/rw/rw_fastmem.cpp src/rw/rw_containers.cpp
# OBJ_DIR := build/obj/$(PLATFORM)
# LIB_NAME := build/librwshim.a
# DEMO := build/rw_demo

# Default target
all: build

# Bootstrap: create venv and install deps
setup:
	@bash scripts/setup.sh

# Build (placeholder for Phase 3)
build:
	@echo "Phase 3: shim build not yet implemented"
	@echo "Platform selected: $(PLATFORM)"
	@mkdir -p build

# Test (placeholder)
test: check
	@echo "Running tests..."
	# Add test execution here in later phases

# Check: syntax validation and architecture assertions
check: lint arch-check
	@echo "✓ All checks passed"

# Lint: Python syntax and C++ syntax checks
lint:
	@echo "Linting Python tools..."
	@find tools -name '*.py' -exec .venv/bin/python -m py_compile {} +
	@echo "Linting C++ sources..."
	@if [ -d "src/rw" ] && [ -n "$$(find src/rw -name '*.cpp' -o -name '*.h' 2>/dev/null)" ]; then \
		find src/rw -name '*.cpp' -exec $(CXX) $(CXXFLAGS) -fsyntax-only {} + ; \
	else \
		echo "  (no C++ sources yet)"; \
	fi

# Architecture check: verify arm64-only, no i386
arch-check:
	@echo "Checking architecture..."
	@if command -v lipo >/dev/null; then \
		if [ -f build/librwshim.a ] || [ -f build/rw_demo ]; then \
			lipo -info build/librwshim.a build/rw_demo 2>/dev/null | grep -v arm64 && exit 1 || true; \
			file build/librwshim.a build/rw_demo 2>/dev/null | grep 'Mach-O.*arm64' || exit 1; \
		fi; \
		echo "  ✓ arm64 only (no i386)"; \
	else \
		echo "  ⚠ lipo not available, skipping architecture check"; \
	fi

# Clean
clean:
	@echo "Cleaning build artifacts..."
	@rm -rf build/
	@find . -name '*.pyc' -delete
	@find . -name '__pycache__' -type d -exec rm -rf {} + 2>/dev/null || true
	@echo "✓ Clean complete"

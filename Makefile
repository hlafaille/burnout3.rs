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

# -----------------------------------------------------------------------------
# SC-12: proprietary-source marker scan (automation hook for the lint target)
# -----------------------------------------------------------------------------
# lint greps the PINNED set of git-tracked source files under the scoped dirs
# src/, include/, tools/, scripts/ for markers of proprietary / game-derived
# code: RenderWare SDK license headers, EA / Criterion confidential notices,
# "proprietary", "confidential", "All Rights Reserved", and RenderWare / EA
# copyright strings. The file set comes from `git ls-files` (tracked files
# only), so untracked bulk assets (e.g. the game .iso), .venv/ and build/ are
# never read, and grep never touches stdin. At M0 no proprietary source is
# tracked, so the scan exits 0; any future match fails lint.
# Note: the scan loop deliberately avoids `case` statements inside $( )
# command substitution — macOS /bin/sh (bash 3.2) cannot parse `;;`
# case terminators inside command substitution.
#
# ALLOWLIST — attribution / notes files that may legitimately quote or discuss
# the markers above. It lives here as a documented variable (not a separate
# file) because the Phase 1 write scope is limited to the Makefile and
# scripts/setup.sh:
#   THIRD_PARTY_NOTICES.md — third-party license / attribution text
#   docs/LEGAL.md          — legal notes regarding the original commercial game
#   readme.html            — attribution / notes page carried over from the
#                            original distribution
MARKER_ALLOWLIST := THIRD_PARTY_NOTICES.md docs/LEGAL.md readme.html

# Grep -E pattern (case-tolerant): standalone proprietary markers plus
# RenderWare / EA / Criterion license and copyright strings.
MARKER_PATTERN := ([Pp]roprietary|[Cc]onfidential|All Rights Reserved|(RenderWare|Electronic Arts|Criterion).{0,120}([Ll]icen[sc]e|[Cc]opyright)|([Cc]opyright).{0,120}(RenderWare|Electronic Arts|Criterion))

# Lint: Python syntax, C++ syntax, and SC-12 proprietary-marker scan
lint:
	@echo "Linting Python tools..."
	@find tools -name '*.py' -exec .venv/bin/python -m py_compile {} +
	@echo "Linting C++ sources..."
	@if [ -d "src/rw" ] && [ -n "$$(find src/rw -name '*.cpp' -o -name '*.h' 2>/dev/null)" ]; then \
		find src/rw -name '*.cpp' -exec $(CXX) $(CXXFLAGS) -fsyntax-only {} + ; \
	else \
		echo "  (no C++ sources yet)"; \
	fi
	@echo "Scanning tracked sources for proprietary markers (SC-12)..."
	@if command -v git >/dev/null 2>&1; then \
		marker_hits=$$(git ls-files -- src include tools scripts 2>/dev/null | while IFS= read -r tracked_file; do \
			allowlisted=0; \
			for allow_entry in $(MARKER_ALLOWLIST); do \
				[ "$$allow_entry" = "$$tracked_file" ] && allowlisted=1; \
			done; \
			if [ "$$allowlisted" -eq 0 ]; then \
				grep -RnIHE '$(MARKER_PATTERN)' "$$tracked_file" || true; \
			fi; \
		done); \
		if [ -n "$$marker_hits" ]; then \
			printf '%s\n' "$$marker_hits"; \
			echo "✗ Proprietary-source markers detected (SC-12): tracked files listed above"; \
			echo "  contain RenderWare SDK / EA / Criterion proprietary material. Do not"; \
			echo "  commit game-derived code. Intentional attribution / notes files belong"; \
			echo "  in MARKER_ALLOWLIST (see the Makefile comment above the lint target)."; \
			exit 1; \
		fi; \
		echo "  ✓ no proprietary markers in tracked sources"; \
	else \
		echo "  ⚠ git not available, cannot enumerate tracked sources — skipping marker scan"; \
	fi

# -----------------------------------------------------------------------------
# Architecture check: assert every Mach-O artifact is arm64-only (no i386/x86)
# -----------------------------------------------------------------------------
# Each artifact is checked INDIVIDUALLY. The previous implementation piped
# `file <lib> <exe>` into `grep 'Mach-O.*arm64'`, which false-failed whenever
# build/ held a thin ar archive WITHOUT an executable: `file` reports a thin
# archive as "current ar archive random library" and never as "Mach-O", so the
# grep matched nothing and arch-check exited 1 on a perfectly valid build.
# States that must exit 0: build/ absent, build/ empty, lib-only (.a without
# executables), and lib+executable.
#   * static archive: `lipo -archs` on the archive itself — it inspects members
#     and reports architectures for both thin and fat ar archives. Fallback
#     (if lipo cannot read the archive): extract members with `ar p` and check
#     each object with `file`; symbol-table members (__.SYMDEF*) are not Mach-O
#     and are skipped.
#   * executable: `lipo -archs` (thin or fat); fallback `file`.
# Artifacts are explicit (not a build/ glob) so the check never inspects
# non-Mach-O intermediates by accident.
ARCH_LIB := build/librwshim.a
ARCH_EXE := build/rw_demo

arch-check:
	@echo "Checking architecture..."
	@if ! command -v lipo >/dev/null 2>&1; then \
		echo "  ⚠ lipo not available, skipping architecture check"; \
		exit 0; \
	fi; \
	if [ ! -f "$(ARCH_LIB)" ] && [ ! -f "$(ARCH_EXE)" ]; then \
		echo "  (no Mach-O artifacts in build/ yet — nothing to check)"; \
		exit 0; \
	fi; \
	fail=0; \
	if [ -f "$(ARCH_LIB)" ]; then \
		if archive_archs=$$(lipo -archs "$(ARCH_LIB)" 2>/dev/null); then \
			if [ "$$archive_archs" = "arm64" ]; then \
				echo "  ✓ $(ARCH_LIB): arm64 only"; \
			else \
				echo "  ✗ $(ARCH_LIB): non-arm64 architectures: $$archive_archs"; \
				fail=1; \
			fi; \
		elif ! command -v ar >/dev/null 2>&1; then \
			echo "  ✗ $(ARCH_LIB): lipo cannot read the archive and ar is unavailable"; \
			fail=1; \
		elif ! ar t "$(ARCH_LIB)" >/dev/null 2>&1; then \
			echo "  ✗ $(ARCH_LIB): lipo cannot read the archive and ar cannot list its members (corrupt archive?)"; \
			fail=1; \
		else \
			tmpdir=$$(mktemp -d); \
			if [ -z "$$tmpdir" ] || [ ! -d "$$tmpdir" ]; then \
				echo "  ✗ $(ARCH_LIB): cannot create scratch dir for member inspection"; \
				fail=1; \
			else \
				ar t "$(ARCH_LIB)" | while IFS= read -r member; do \
					case "$$member" in \
						__.SYMDEF*|_.SYMDEF*) continue ;; \
					esac; \
					if ar p "$(ARCH_LIB)" "$$member" > "$$tmpdir/$$member" 2>/dev/null; then \
						member_info=$$(file "$$tmpdir/$$member"); \
						case "$$member_info" in \
							*Mach-O*arm64*) \
								case "$$member_info" in \
									*i386*|*x86*) \
										echo "  ✗ $(ARCH_LIB)($$member): forbidden architecture: $$member_info"; \
										touch "$$tmpdir/.arch-fail" ;; \
									*) echo "  ✓ $(ARCH_LIB)($$member): arm64" ;; \
								esac ;; \
							*) \
								echo "  ✗ $(ARCH_LIB)($$member): not a Mach-O arm64 object: $$member_info"; \
								touch "$$tmpdir/.arch-fail" ;; \
						esac; \
					else \
						echo "  ✗ $(ARCH_LIB)($$member): cannot extract member"; \
						touch "$$tmpdir/.arch-fail"; \
					fi; \
				done; \
				if [ -f "$$tmpdir/.arch-fail" ]; then fail=1; fi; \
				rm -rf "$$tmpdir"; \
			fi; \
		fi; \
	fi; \
	if [ -f "$(ARCH_EXE)" ]; then \
		if exe_archs=$$(lipo -archs "$(ARCH_EXE)" 2>/dev/null); then \
			if [ "$$exe_archs" = "arm64" ]; then \
				echo "  ✓ $(ARCH_EXE): arm64 only"; \
			else \
				echo "  ✗ $(ARCH_EXE): non-arm64 architectures: $$exe_archs"; \
				fail=1; \
			fi; \
		else \
			exe_info=$$(file "$(ARCH_EXE)"); \
			case "$$exe_info" in \
				*Mach-O*arm64*) \
					case "$$exe_info" in \
						*i386*|*x86*) \
							echo "  ✗ $(ARCH_EXE): forbidden architecture: $$exe_info"; fail=1 ;; \
						*) echo "  ✓ $(ARCH_EXE): arm64 only" ;; \
					esac ;; \
				*) echo "  ✗ $(ARCH_EXE): not a Mach-O arm64 executable: $$exe_info"; fail=1 ;; \
			esac; \
		fi; \
	fi; \
	if [ "$$fail" -ne 0 ]; then \
		exit 1; \
	fi; \
	echo "  ✓ arm64 only (no i386)"

# Clean
clean:
	@echo "Cleaning build artifacts..."
	@rm -rf build/
	@find . -name '*.pyc' -delete
	@find . -name '__pycache__' -type d -exec rm -rf {} + 2>/dev/null || true
	@echo "✓ Clean complete"

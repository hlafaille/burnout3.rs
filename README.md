# burnout-decomp

> Because waiting for EA to remaster *Burnout 3: Takedown* felt like a long-term commitment, and xemu really, *really* wishes you owned an NVIDIA GPU.

An unofficial, 100% Rust, OS-agnostic **static recompilation + clean-room RenderWare 3.6 / Xbox HLE runtime** for *Burnout 3: Takedown* (Xbox, 2004).

No x86 interpreter. No JIT. No Xbox BIOS. No proprietary SDK headers. No copyrighted game assets. Just your legally obtained ISO, `iced-x86`, `naga`, `SDL3`, and an alarming amount of `TrapStub` burndown.

---

## Current Status

**Started:** last night.  
**Somehow already done:**
- 18-crate Cargo workspace (Edition 2024) with zero OS-specific APIs (`cargo xtask check-portability` enforces it).
- Full static analysis & 32-shard x86/x87/SSE-to-Rust lifting pipeline (`24,794` functions, `147` kernel imports, `67` RenderWare modules, `2,195` symbols).
- Clean-room shims for the Xbox kernel, D3D8/NV097 pushbuffers, DirectSound, XPP input, XMV playback, and Criterion RenderWare 3.6.
- `b3-gpu-bridge` → WGSL → `naga` (runtime MSL on macOS / SPIR-V on Linux) → `SDL_GPU` swapchain submission.
- Intro movies, title screen, profile loading, menus and **Single Event → Race**. The garage and chase cameras follow the game. The car paint and glass reflect the surrounding scene, including during takedowns and crashes.

The [garage and Race checks](docs/RE_NOTES.md#reproducing-the-garage-and-race) cover one scripted event on Metal. Other events, tracks and GPU backends still need testing.

---

## How It Works (Architecture)

```text
Your own Burnout 3 ISO
  └── b3-xiso + b3-xbe       Mount D:/T:/Z: VFS and parse default.xbe
        └── b3-analyze       Discover CFG, jump tables, RW 3.6 & Xbox symbols
              └── b3-recomp  Lift x86/x87/SSE → 32 numbered shards plus optimized loops

At runtime (b3-lifted-runner):
  Lifted Rust game code (b3-lifted-00..1f, -hot, -xmv) + b3-runtime (4 GiB guest RAM arena)
    ├── b3-xbox-kernel   → Host threads, VFS, memory, timers, IRQL, RTL
    ├── b3-xbox-d3d8     → Intercept D3D8 & NV097 pushbuffers
    ├── b3-rw-shim       → Criterion RenderWare 3.6 driver & PowerPipe nodes
    │     └── b3-gpu-bridge → Unswizzle Xbox textures, combiners & vsh 1.1 → WGSL
    │           └── b3-platform-sdl3 → naga (WGSL → MSL/SPIR-V) → SDL_GPU
    ├── b3-xbox-dsound   → ADPCM / XWB mixer → SDL_Audio
    └── b3-xbox-xpp      → Gamepad → SDL_Gamepad
```

When the game calls something we haven't implemented yet, it does **not** quietly lie and return `0`. It hits a `TrapStub`, writes a JSON snapshot (`target/trap-reports/last_trap.json`) with registers, stack args, and a call backtrace, and politely asks us to go write more Rust.

---

## Requirements

- **Rust** (`1.85+`, Edition 2024)
- **SDL3** (`3.x`, resolvable via `pkg-config`)
- **Your own legally obtained *Burnout 3: Takedown* Xbox ISO** (for running the game — unit tests work without it)

---

## Quick Start

### 1. Build, test, and verify portability (no ISO required)

```bash
cargo test --workspace
cargo xtask check-portability
```

### 2. Run with your own ISO (one command)

On a fresh clone, `./run.sh` automatically runs `cargo xtask codegen` if `generated/` is missing, builds `b3-lifted-runner`, and launches the game:

```bash
./run.sh "Burnout 3 - Takedown.iso"
```

**Upgrading an existing build?** Run `./run.sh --codegen` once to pick up the
[Race optimizations](docs/RE_NOTES.md#race-frame-time). Afterward, launch
with `./run.sh` as usual. To log frame times every 30 presentations, use
`B3_PERF=1 ./run.sh`.

Useful flags:
- `--codegen` — force regenerating `generated/` from the ISO.
- `--build` — force rebuilding `b3-lifted-runner`.
- `--headless` — skip creating a window (great for CI/bringup).
- `--trace-shims` — watch the game's kernel/D3D8/DSound/RW calls scroll by before it inevitably asks for one more function.
- `--stop-on-trap` — halt immediately on the first unimplemented boundary call (default in `run.sh`).

### Manual steps (equivalent)

```bash
# Analyze & lift locally into gitignored generated/
cargo xtask codegen --iso "Burnout 3 - Takedown.iso"

# Run the generated runner (not the root `burnout3` stub binary)
cargo run --manifest-path generated/lifted/Cargo.toml -p b3-lifted-runner -- \
  --iso "Burnout 3 - Takedown.iso" \
  --manifest generated/symbols/manifest.toml

# Headless trap-burndown loop
cargo xtask next-trap --headless
```

### Contributing notes (what not to do)
- Do **not** edit files under `generated/` directly — `generated/lifted/b3-lifted-runner/src/main.rs` is a thin auto-generated glue binary and is overwritten by `cargo xtask codegen`. Put bringup shims in [lifted_shims.rs](bins/burnout3/src/lifted_shims.rs) or the relevant crate under `crates/`.
- Do **not** hardcode absolute machine paths in generated `Cargo.toml` files; `b3-recomp::emit_sharded_workspace` emits relative paths into `generated/lifted/`.
- Do **not** commit `generated/`, ISOs, extracted `.xbe`/assets, or compiled `b3-lifted-runner` binaries.

---

## Crate Layout

| Crate | Job |
|---|---|
| `b3-runtime` | `GuestMemory`, `CpuContext`, `DispatchTable`, ABI glue, `TrapReport` |
| `b3-platform`, `b3-platform-headless`, `b3-platform-sdl3` | Platform traits, headless backend, SDL3 (`SDL_GPU` / Audio / Gamepad) + `naga` |
| `b3-xiso`, `b3-xbe` | XISO reader / `D:\`/`T:\`/`Z:\` VFS and XBE parser + ordinal table |
| `b3-analyze`, `b3-recomp` | CFG / jump-table analysis, RW 3.6 classifier, `iced-x86` lifter, 32-shard codegen |
| `b3-gpu-bridge` | Xbox texture unswizzle/DXT, NV097 register combiners, `vsh 1.1` → WGSL |
| `b3-xbox-kernel`, `b3-xbox-d3d8`, `b3-xbox-dsound`, `b3-xbox-xpp`, `b3-xbox-xmv` | Clean-room Xbox OS/API HLE shims |
| `b3-rw-shim`, `b3-oracle` | RenderWare 3.6 Xbox driver/PowerPipe shims & differential guest-RAM verifier |
| `bins/burnout3`, `xtask` | Host runner library/CLI and automation (`analyze`, `codegen`, `next-trap`, `check-portability`) |

---

## Roadmap Dreams (After It's Playable)

- Check the garage and Race on a Vulkan device against the Metal captures.
- A drop-in `mods/` overlay on `b3-xiso::VirtualFileSystem` (no ISO repacking required).
- Code/behavior hooks via `DispatchTable`.
- Replacing `XNET` / `XONLINE` stubs with real UDP LAN/P2P (and maybe custom lobbies) so we never have to ask permission from Xbox Live again.

---

## Legal Disclaimer

This project is an **unofficial, clean-room compatibility and static recompilation tool**. It is **not** affiliated with, endorsed by, or sponsored by Electronic Arts, Criterion Games, or Microsoft.

- **No copyrighted game data is included in this repository.** No ISOs, no `default.xbe`, no extracted assets, and no `generated/` XBE-derived Rust shards.
- **Bring your own copy.** You must supply your own legally obtained *Burnout 3: Takedown* Xbox ISO to analyze, lift, and run the game locally.
- **Never commit or redistribute `generated/`** or compiled `b3-lifted-runner` binaries.

License: MIT (see `Cargo.toml` and `THIRD_PARTY_NOTICES.md`).

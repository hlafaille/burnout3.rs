# Burnout 3 Criterion RenderWare Shim — Master Subagent Roadmap & Orchestration Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use `superpowers:subagent-driven-development` and `superpowers:dispatching-parallel-agents` to orchestrate parallel subagents across the phase plans indexed below. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Orchestrate fleets of focused subagents across 7 modular implementation plans to build a 100% Rust, OS-agnostic static recompilation + Criterion RenderWare 3.6 / Xbox HLE shim running *Burnout 3: Takedown* on macOS and Linux via SDL3.

**Architecture:** One Cargo workspace pre-scaffolded in Wave 0 so subsequent subagents own disjoint crates and per-module `.rs` files without root `Cargo.toml` merge collisions. Execution combines ahead-of-time x86-to-Rust static recompilation (`b3-recomp`) over a 4 GiB 32-bit guest RAM arena (`b3-runtime`) with proactive parallel SDL3/GPU/Xbox/RW-driver crates and demand-driven `TrapStub` exception catching, followed by Oracle-verified (`b3-oracle`) promotion of portable `RW36Active` modules into native Rust.

**Tech Stack:** Rust (`rustc 1.85+`, Edition 2024), `sdl3` (`SDL_GPU`, `SDL_Audio`, `SDL_Gamepad`), `naga` (WGSL → runtime MSL/SPIR-V), `iced-x86`, `glam`, `bytemuck`, `serde` + `toml`.

**Spec:** `docs/superpowers/specs/2026-12-24-burnout3-rw-shim-design.md`

## Global Constraints

- **100% Rust Workspace:** All tools, analyzers, code generators, runtime, HLE shims, and `xtask` automation are written in Rust (`Edition 2024`). No C/C++ or Python build scripts.
- **Zero OS-Specific APIs:** `#[cfg(target_os = ...)]`, `#[cfg(target_family = ...)]`, `objc2`, `metal`, OS Vulkan surface crates, `core-audio`, `alsa`, `winapi`, and `libc::mmap`/`sigaction` are strictly forbidden. Enforce via `cargo xtask check-portability` on every wave gate.
- **No Silent Stubs:** Every unimplemented RenderWare or Xbox boundary symbol MUST register as `DispatchMode::TrapStub` (halting cleanly with a `TrapReport` JSON + stderr trace). Only audited functions (`XONLINE`/`XNET` offline status, `DbgPrint`, Stage-1 `XMV` skip) may use `DispatchMode::IntentionalStub`.
- **Symbolic Binding Only:** Shim crates NEVER hardcode raw `.text` hex VAs in `.rs` source; all bindings register by canonical symbol key (e.g. `"xboxkrnl::ordinal_187"`, `"rw::driver_xbox::xbraster::create"`, `"rw::pipe_xbox::XboxAtomicAllInOne"`) resolved at startup via `SymbolManifest`.
- **Non-Redistribution:** Never commit `Burnout 3 - Takedown.iso`, `default.xbe`, extracted game files, or `generated/` XBE-derived Rust shards. All unit tests in committed crates MUST pass via `cargo test --workspace` without requiring the retail ISO on disk.

---

## Plan Suite Index

| Plan ID | File | Scope | Tasks |
|---|---|---|---|
| **Plan 01** | `docs/superpowers/plans/2026-12-24-01-workspace-and-runtime.md` | Legacy cleanup, Cargo workspace pre-scaffolding, portability gate, `GuestMemory`, `CpuContext`, `DispatchTable`/ABI/`TrapReport`, `PlatformBackend` + `HeadlessBackend` | 5 |
| **Plan 02** | `docs/superpowers/plans/2026-12-24-02-binary-pipeline-and-recompiler.md` | `b3-xiso` VFS (`D:\`/`T:\`/`Z:\`), `b3-xbe` parser, `b3-analyze` CFG & `RW36Active` classifier, `b3-recomp` `iced-x86` lifter & 32-shard generator | 6 |
| **Plan 03** | `docs/superpowers/plans/2026-12-24-03-sdl3-and-gpu-bridge.md` | `naga` runtime MSL/SPIR-V compiler, `b3-platform-sdl3` (`SDL_GPU`/Audio/Gamepad/Window), `b3-gpu-bridge` Xbox unswizzle/DXT, NV097 combiners & `vsh 1.1` → WGSL, draw encoder | 5 |
| **Plan 04** | `docs/superpowers/plans/2026-12-24-04-xbox-kernel-and-boot-bringup.md` | 147 `XBOXKRNL` ordinals across disjoint files (XBE loader/memory, VFS I/O, threads/TLS/sync, timers/AV/RTL) + `bins/burnout3` & `xtask next-trap` boot to `RwEngineInit` | 5 |
| **Plan 05** | `docs/superpowers/plans/2026-12-24-05-d3d8-rw-driver-and-2d-menus.md` | `b3-xbox-xpp` input, Stage-1 `b3-xbox-xmv`, `b3-xbox-d3d8` (79 entry points + `NV097` pushbuffer consumer), `b3-rw-shim::driver_xbox` (`xbdevice`/`xbraster`/`xb2drend`) → 2D menus | 5 |
| **Plan 06** | `docs/superpowers/plans/2026-12-24-06-powerpipe-3d-world-and-audio.md` | `b3-rw-shim::pipe_xbox` (4 `.csl` PowerPipe 3D nodes: Immediate, SubmitNoLight, Atomic, WorldSector), `b3-xbox-dsound` ADPCM/XWB 64-voice mixer → playable 3D gameplay | 5 |
| **Plan 07** | `docs/superpowers/plans/2026-12-24-07-portable-rw36-rust-promotion.md` | `b3-oracle` differential guest-RAM verifier + 4 module-flip waves (`plcore`, `core`, `world`, `pipe_core`) replacing called portable RW 3.6 functions in Rust + Stage-2 `XMV` | 5 |

---

## Parallel Subagent Dispatch DAG (Zero File-Conflict Waves)

A parent coordinator agent MUST execute **Wave 0** first (single subagent), then fan out each subsequent wave in parallel (`invoke_subagent` with `Workspace: "share"` or isolated git worktrees, merging cleanly because every task in the same wave owns non-overlapping directories/files):

```mermaid
flowchart TD
    W0["Wave 0 (1 agent):
    • P01-T1 Workspace Pre-Scaffold & Portability Gate"]
    W1["Wave 1 (6 parallel agents — disjoint crates):
    • P01-T2 GuestMemory
    • P01-T5 Platform Trait + HeadlessBackend
    • P02-T1 b3-xiso + VFS
    • P02-T2 b3-xbe Parser
    • P03-T3 Xbox Texture Unswizzle/DXT
    • P06-T4 DSound ADPCM + XWB + Mixer"]
    W2["Wave 2 (4 parallel agents — disjoint files):
    • P01-T3 CpuContext
    • P02-T3 b3-analyze CFG & JumpTables
    • P03-T1 naga MSL/SPIR-V Compiler
    • P03-T4 NV097 Combiners + vsh1.1 WGSL"]
    W3["Wave 3 (3 parallel agents — disjoint crates):
    • P01-T4 DispatchTable + ABI + TrapReport
    • P03-T2 b3-platform-sdl3 Backend
    • P03-T5 b3-gpu-bridge Draw Encoder"]
    W4["Wave 4 (8 parallel agents — disjoint crates):
    • P02-T4 b3-analyze RW36/Xbox Classifier
    • P02-T5 b3-recomp x86 Lifter Core
    • P04-T1 Kernel State, Loader & Memory
    • P05-T1 XPP Gamepad + XMV Stage-1
    • P05-T2 D3D8 Device, Surfaces & State
    • P05-T4 RW driver_xbox Device & RenderState
    • P06-T5 DSound 48 Entry Points
    • P07-T1 b3-oracle Differential Harness"]
    W5["Wave 5 (7 parallel agents — disjoint module files):
    • P02-T6 32-Shard Codegen & xtask Pipeline
    • P04-T2 Kernel io_vfs.rs
    • P04-T3 Kernel threads.rs
    • P04-T4 Kernel timers_av_rtl.rs
    • P05-T3 D3D8 Draw + NV097 Pushbuffer Ring
    • P05-T5 RW driver_xbox Rasters, TXD & Im2D
    • P06-T1 RW pipe_xbox Im3D & vtxfmt"]
    W6["Wave 6 (3 parallel agents + Boot/Menu/3D Trap Loops):
    • P04-T5 burnout3 Runner & xtask next-trap
    • P06-T2 RW pipe_xbox AtomicAllInOne
    • P06-T3 RW pipe_xbox WorldSectorAllInOne"]
    W7["Wave 7 (Oracle-Verified Portable RW Promotion — fan out per .rs module):
    • P07-T2 RW plcore Math/Memory/Color
    • P07-T3 RW plcore Streams/Chunks/Plugin Toolkit
    • P07-T4 RW core Frame/Camera/Raster/Texture
    • P07-T5 RW world + pipe_core + XMV Stage-2"]

    W0 --> W1 --> W2 --> W3 --> W4 --> W5 --> W6 --> W7
```

## Coordinator Protocol Between Waves

- [ ] **Gate 1 (Build & Unit Tests):** Run `cargo test --workspace` after integrating all subagents in a wave; require 0 warnings and 100% passing tests.
- [ ] **Gate 2 (Portability & Legal Cleanliness):** Run `cargo xtask check-portability`; verify zero `target_os` uses, clean Linux `cargo metadata --filter-platform` resolution (`x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`), and zero proprietary SDK headers.
- [ ] **Gate 3 (ISO Integration from Wave 4 onward):** When `Burnout 3 - Takedown.iso` is present at repo root, run `cargo xtask analyze --iso "Burnout 3 - Takedown.iso"`, `cargo xtask codegen --iso "Burnout 3 - Takedown.iso"`, and `cargo xtask next-trap --headless` to drive runtime trap-frontier burndown with subagents.

# Master Orchestration Status — 2026-12-24

Parent orchestrator tracking checklist for executing Waves 0–7 per `2026-12-24-00-master-roadmap.md`.

**Current wave: 0 (DISPATCHED 2026-12-24 — P01-T1 scaffold agent running as background session `ses_d578740e6ffeA0c9a63YJul1Lt` in the shared working dir).** NOTE: no subagent types are registered in this runtime (built-ins `build`/`plan` refuse subagent role; `general`/`explore` disabled; superpowers/swarm agents not loaded) — orchestration uses same-directory background sessions via `opencode.session.create` as the delegation mechanism, which is equivalent to `Workspace: "share"`.
NOTE 2: session-based delegation ALSO proved non-functional (child sessions `ses_d578…`/`ses_d577…` never generated — 404 on every session API lookup, zero "sending session generation request" events in opencode.log despite `delivered:true`). FALLBACK: orchestrator executes each wave's exact task blocks in-session with full TDD/gate/commit discipline; waves remain disjoint-file scoped so a future delegation-capable harness could replay them. Verified env: rustc/cargo 1.100.1, SDL 3.4.22 via pkg-config, crates.io reachable. Registry pins: sdl3 0.24.0, naga 31.0.1, iced-x86 1.22.0, glam 0.34.4, bytemuck 1.25.2, serde 1.0.230, serde_json 1.0.157, toml 1.2.3, thiserror 2.0.24, anyhow 1.0.105, bitflags 2.13.2.

## Global Invariants (enforced on every subagent + gate)
- 100% Rust, Edition 2024; zero C/C++/Python build scripts.
- Zero OS-specific APIs (`target_os`/`target_family` cfgs, `objc2`, `metal`, OS Vulkan crates, `core-audio`, `alsa`, `winapi`, `libc::mmap`) — enforced by `cargo xtask check-portability`.
- Every unimplemented RW/Xbox boundary symbol = `DispatchMode::TrapStub` (TrapReport JSON + trace). Only audited symbols may be `IntentionalStub`.
- Never commit `Burnout 3 - Takedown.iso`, `.xbe`, extracted assets, or `generated/` shards.
- Subagents NEVER run `git` commands; the orchestrator commits per wave.

## Wave 0 — Scaffold (1 agent)
- [ ] P01-T1 Workspace pre-scaffold + portability gate (xtask check-portability, .gitignore, ci.yml, 18 crate stubs with pre-wired Cargo DAG)
- [ ] GATE: `cargo test --workspace` green + `cargo xtask check-portability` exit 0 + commit

## Wave 1 (6 parallel)
- [ ] P01-T2 GuestMemory (b3-runtime/src/memory.rs)
- [ ] P01-T5 PlatformBackend traits + HeadlessBackend (b3-platform, b3-platform-headless)
- [ ] P02-T1 b3-xiso reader + D:/T:/Z: VFS
- [ ] P02-T2 b3-xbe parser + ordinal table
- [ ] P03-T3 Xbox texture unswizzle/DXT (b3-gpu-bridge/src/texture.rs)
- [ ] P06-T4 DSound ADPCM + XWB + mixer (b3-xbox-dsound adpcm/xwb/mixer)
- [ ] GATE: workspace tests + check-portability + commit

## Wave 2 (4 parallel)
- [ ] P01-T3 CpuContext (b3-runtime/src/cpu.rs)
- [ ] P02-T3 b3-analyze CFG + jump tables (cfg.rs, jumptable.rs)
- [ ] P03-T1 naga WGSL→MSL/SPIR-V compiler (b3-platform-sdl3/src/shader_compiler.rs)
- [ ] P03-T4 NV097 combiners + vsh1.1 → WGSL (b3-gpu-bridge combiners/vsh11/fixed_func)
- [ ] GATE: workspace tests + check-portability + commit

## Wave 3 (3 parallel)
- [ ] P01-T4 DispatchTable + ABI + call_guest + TrapReport (b3-runtime symbols/abi/dispatch/trap)
- [ ] P03-T2 Sdl3Backend (b3-platform-sdl3 gpu/audio/input/window)
- [ ] P03-T5 GpuBridge draw encoder + topology converter (b3-gpu-bridge/src/encoder.rs)
- [ ] GATE: workspace tests + check-portability + commit

## Wave 4 (8 parallel)
- [ ] P02-T4 b3-analyze classify.rs (RW36/.csl/Xbox classifier)
- [ ] P02-T5 b3-recomp lifter (lifter.rs, fpu_sse.rs)
- [ ] P04-T1 kernel state.rs + memory.rs + stub files + lib.rs
- [ ] P05-T1 b3-xbox-xpp + b3-xbox-xmv Stage-1
- [ ] P05-T2 b3-xbox-d3d8 device/resources/state
- [ ] P05-T4 b3-rw-shim driver_xbox (mod/xbdevice/xbrendst/osintf/xbmemory)
- [ ] P06-T5 b3-xbox-dsound device/buffer/stream (boot.rs wiring deferred to P04-T5)
- [ ] P07-T1 b3-oracle snapshot/diff + xtask flip-rw-module
- [ ] GATE: workspace tests + check-portability (+ xtask analyze/codegen smoke if ISO present)

## Wave 5 (7 parallel)
- [ ] P02-T6 32-shard codegen + xtask analyze/codegen
- [ ] P04-T2 kernel io_vfs.rs
- [ ] P04-T3 kernel threads.rs
- [ ] P04-T4 kernel timers_av_rtl.rs + register_all
- [ ] P05-T3 d3d8 draw/pushbuffer/shaders
- [ ] P05-T5 rw driver_xbox rasters/txd/2d (xbraster/xbtexdic/xbconvrt/xb2drend/xbsprite/xbcache)
- [ ] P06-T1 rw pipe_xbox mod/im3d/vtxfmt
- [ ] GATE: workspace tests + check-portability + codegen verify

## Wave 6 (3 parallel + trap-frontier loop)
- [ ] P04-T5 bins/burnout3 boot.rs + runner + xtask next-trap
- [ ] P06-T2 rw pipe_xbox atomic_all_in_one/lights/pixelshader
- [ ] P06-T3 rw pipe_xbox world_sector_all_in_one/native_world
- [ ] GATE: workspace tests + check-portability
- [ ] TRAP LOOP: `cargo xtask analyze --iso` / `codegen --iso` / `next-trap` → dispatch trap subagents (bounded rounds)

## Wave 7 (4 parallel — Oracle-verified portable RW promotion)
- [ ] P07-T2 plcore A (bavector/bamatrix/bacolor/bamemory/baerr/rwstring)
- [ ] P07-T3 plcore B (bastream/babinary/bafsys/batkreg/batkbin)
- [ ] P07-T4 core (badevice/baframe/bacamera/baraster/batextur/baimage/babbox)
- [ ] P07-T5 world (baclump/bageomet/bamateri/balight/baworld) + pipe_core + b3-xbox-xmv/src/decoder.rs
- [ ] GATE: workspace tests + check-portability + flip-rw-module oracle passes + final commit

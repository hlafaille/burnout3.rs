# Burnout 3: Takedown — Cross-Platform Rust Static Recompilation & Progressive Criterion RenderWare 3.6 Shim Design

- **Date:** 2026-12-24
- **Status:** Ready for User Approval (Builder Check Completed)
- **Target Platforms:** macOS (`aarch64`, `x86_64`) and Linux (`x86_64`, `aarch64`)
- **Implementation Language:** 100% Rust (Cargo workspace, zero OS-specific APIs)

---

## 1. Intent and Why

The goal of this project is to get the retail original Xbox release of **Burnout 3: Takedown** (`Title ID 0x4541005b`, XDK `1.0.5849`) running natively on **macOS** and **Linux** without platform-specific APIs, CPU emulation overhead, or manual decompilation of 4.3 MB of game C++ before first boot.

Much like Proton translates Windows APIs to native Linux equivalents at runtime boundaries, we statically recompile Burnout 3's 32-bit x86 game logic into native Rust ahead of time and intercept execution at the **RenderWare 3.6** and **Xbox middleware/kernel** boundaries. Unimplemented boundary functions start as automated **trap-on-call stubs** (`TrapStub`) that throw/halt with structured callsite and argument diagnostics when reached, while core known subsystems are built proactively in parallel onto a unified, cross-platform **SDL3** (`SDL_GPU`, `SDL_Audio`, `SDL_Gamepad`, `SDL_Window`) + pure-Rust virtual filesystem backend.

Equally important, the architecture and all resulting implementation plans are explicitly structured into small, decoupled Rust crates and module slices in the repository so **many smaller subagents** can implement, test, and verify work in parallel without merge collisions.

---

## 2. Verified Ground-Truth Binary & Disc Facts

Direct inspection of the user-supplied local `Burnout 3 - Takedown.iso` established the following hard facts that govern this design:

1. **XISO Image Layout:**
   - Size: `2,476,867,584` bytes; XISO superblock at `0x10000` (`MICROSOFT*XBOX*MEDIA`), root directory sector `0x108` (`0x84000`), sector size `0x800`.
   - Contents: **55 directories, 716 files**, all with standard `0x20` file attributes (**zero compressed extents**).
   - Asset mix: `111` `.rws` (RenderWare streams), `111` `.dat`, `109` `.xmv` (FMV video), `67` `.bgv`/`.hwd`/`.lwd`, `40` `.btv`/`.awd`, `36` `.bgd`, `33` `.xwb` (Xbox Wave Banks), `2` `.txd`.
2. **`default.xbe` Layout:**
   - Located at sector `0x7077` (byte offset `0x383b800`), `4,308,992` bytes (`0x41c000`), magic `XBEH`.
   - Base VA: `0x00010000`, image virtual size `0x00768200` (~7.41 MB).
   - Decoded retail entry point: `0x001d2807` (`raw ^ 0xA8FC57AB`).
   - Decoded `XBOXKRNL` thunk table: `0x0036b7c0` (`raw ^ 0x5B6D40B6`), importing **147** Xbox kernel ordinals.
   - TLS directory at `0x0036bf7c`: `data = 0..0`, `index_va = 0x0041a7d4`, `zerofill = 0x90` (144 bytes per thread), zero TLS callbacks (`cb_va = 0`).
3. **17 XBE Sections Isolating Game/RW Code from Xbox Middleware:**
   - `.text` (`0x00011000..0x002cc200`, 2.73 MB): Burnout 3 game code (`CG1Code`) + statically linked **RenderWare 3.6 Active** + MSVC CRT (`LIBCMT`/`LIBCPMT`/`LIBC` 1.0.5849).
   - `XMV` (`0x002cc200..0x002f3f34`): FMV playback (**6** unique targets called from `.text`, 7 call sites).
   - `DSOUND` (`0x002f3f40..0x00300cfc`), `WMADEC` (`0x00300d00`), `DOLBY` (`0x0076b940`): Xbox DirectSound (**48** unique targets called from `.text`, 151 call sites).
   - `XONLINE` (`0x0031aa80`) & `XNET` (`0x003391e0`): Xbox Live / networking.
   - `D3D` (`0x0034c2e0..0x00360a54`, `D3D8LTCG`) & `XGRPH` (`0x00360a60`): Xbox Direct3D8 (**79** unique targets called from `.text`, 768 call sites).
   - `XPP` (`0x00362ae0..0x0036b7b4`): Xbox peripheral/gamepad input (**10** unique targets called from `.text`, 17 call sites).
   - `.rdata` (`0x0036b7c0..0x003b2354`), `.data` (`0x003b2360..0x0076b93c`, 3.72 MB virtual / 417 KB initialized), `.data1`, `XON_RD`, `$$XTIMAGE`, `$$XSIMAGE`, `.XTLID`.
4. **Confirmed RenderWare Version & Modules (`RW36Active`):**
   - `default.xbe` embeds **67** exact Perforce `$Id:` tags from `//RenderWare/RW36Active/rwsdk/...`:
     - **48–50 portable CPU-side RW modules:**
       - `src/plcore/*`: `bamemory`, `bastream`, `bamatrix`, `bavector`, `batkreg`, `batkbin`, `baerr`, `bafsys`, `baresour`, `bacolor`, `rwstring`, `babinary`, `resmem`.
       - `src/*`: `badevice`, `baframe`, `bacamera`, `baraster`, `batextur`, `baimage`, `baimras`, `babbox`, `basync`, `batypehf`, `baresamp`, `babinfrm`, `babincam`, `babintex`.
       - `src/pipe/p2/*`: `bapipe`, `baim3d`, `p2core`, `p2heap`, `p2renderstate`, `p2dep`, `p2resort`.
       - `driver/common/*`: `palquant`.
       - `world/*`: `baworld`, `baclump`, `basector`, `bamesh`, `bameshop`, `baworobj`, `bamatlst`, `babinwor`, `balight`, `bageomet`, `bamateri`, `world/pipe/p2/bapipew`.
     - **17–19 Xbox hardware/driver & PowerPipe modules:** `driver/xbox/{xbdevice,xbraster,xbrendst,xb2drend,xbtexdic,xbsprite,xbmemory,xbconvrt,xbcache}.c`, `os/xbox/osintf.c`, `src/pipe/p2/xbox/{im3dpipe,nodeXBoxSubmitNoLight}.c`, and `world/pipe/p2/xbox/{wrldpipe,native,xbvtxfmt,xbpixelshader,nodeXBoxWorldSectorAllInOne,xblights,nodeXBoxAtomicAllInOne,xbpipe}.c`.
   - Named PowerPipe node descriptors survive verbatim in `.rdata`/`.data`: `ImmInstance.csl`, `XboxSubmitNoLight.csl`, `XboxAtomicAllInOne.csl`, and `XboxWorldSectorAllInOne.csl`, pointing directly to their `RxNodeMethods` function tables.
5. **Three Binary Realities Addressed by This Design:**
   - **Direct `D3D` calls outside RenderWare:** ~353 of the 768 `.text -> D3D` call sites originate in Criterion's `CG1Code` (`0x00020000..0x00060000`) for custom vehicle shaders, post-processing, and effects. Shimming RenderWare alone without `D3D` would break rendering.
   - **Inline NV2A pushbuffer writes (`D3D8LTCG`):** 18 sites in `.text` (`0x00036ab7..0x0004444a` in `CG1Code` and `0x001dde23..0x001ebd4d` in RW `xbox/` pipes) write `NV097_*` pushbuffer command headers (`0x000417fc` = `NV097_SET_BEGIN_END`) into `pDevice->m_pPush` obtained from `D3DDevice_BeginPush`. Our `D3D` shim backs `pDevice->m_pPush` with a real guest-RAM ring buffer and parses pushed `NV097_*` packets on `EndPush`/flush into the same GPU backend.
   - **Inlined RW C macros & Criterion plugins:** Recompiled game code reads raw 32-bit byte offsets inside `RwFrame`, `RwCamera`, `RwRaster`, `RpAtomic`, and `RWSRCGLOBAL`, and appends custom Criterion plugin data via `batkreg.c`. All RW objects exposed to guest code live in the 32-bit guest RAM arena with `RW36Active`-compatible `#[repr(C)]` layouts.

---

## 3. Goals, Non-Goals, and Anti-Goals

### Goals
- **G1. Cross-Platform Pure-Rust Stack:** Build and run identically via `cargo` on macOS and Linux using only OS-agnostic Rust crates (`sdl3`, `naga`, `glam`, `iced-x86`, `bytemuck`, etc.).
- **G2. Offline XISO/XBE & Static Recompiler Pipeline:** Read `Burnout 3 - Takedown.iso` directly in Rust, decode `default.xbe`, discover function boundaries, CFGs, jump tables, thunks, and `RW36Active` modules, emit symbolic manifests (`config/symbols/*.toml`), and generate sharded static-recompiled Rust crates (`b3-lifted-00..1f`) into gitignored local build output.
- **G3. 32-Bit Guest Memory & Multi-Threaded Runtime:** Provide a zero-OS-API 4 GiB 32-bit guest virtual memory arena (`std::alloc::alloc_zeroed`), Xbox `CpuContext` (GPRs, EFLAGS, x87, SSE1, `fs:` TIB/TLS), guest-to-host ABI marshaling, and reentrant host-to-guest callback execution.
- **G4. Three-Mode Dispatch & Proactive Parallel + Trap-Catch-All Workflow [Decided]:**
  - Route every function entry point through `Recompiled`, `TrapStub`, `IntentionalStub`, or `NativeRust`.
  - Proactively build parallel subagent waves for the core subsystems known to be hit (`XBOXKRNL` VFS/threads/sync/memory, `XPP` gamepad, `D3D8` device/pushbuffer, `DSOUND` mixer, and RW's Xbox driver + 4 `.csl` PowerPipe nodes), while **every** remaining boundary function starts as a throwing `TrapStub` so runtime execution traps catch the long tail with full callsite + argument diagnostics.
- **G5. Unified SDL3 Backend:** Route all graphics (`SDL_GPU` -> Metal on macOS, Vulkan on Linux, with pure-Rust `naga` shader translation to MSL/SPIR-V), audio (`SDL_Audio`), windowing/events (`SDL_Window`), and input (`SDL_Gamepad` + keyboard) through one backend trait, paired with a deterministic `HeadlessBackend` for automated subagent tests and CI.
- **G6. Progressive Portable RenderWare 3.6 Replacement (Called-Only via Module Trap-Flip) [Decided]:**
  - Once the RW Xbox driver + Xbox HLE seam boots and runs, flip all ~50 portable CPU-side `RW36Active` modules (including `plcore`, `core`, `world`, and portable PowerPipe `pipe_core`) from `Recompiled` -> `TrapStub` in structured waves.
  - Subagents reimplement **every portable RW function Burnout 3 actually calls** in `NativeRust`—verified byte-for-byte against the `Recompiled` original via `b3-oracle`—while leaving uncalled dead RW SDK functions permanently as `TrapStub`s.
- **G7. Subagent-Ready Repository Plans:** Output self-contained, dependency-ordered plans in the repository covering **all Phases 0–6** so fleets of smaller subagents can execute tasks in parallel without merge conflicts.

### Non-Goals
- **NG1. Asset or Binary Redistribution:** Never commit `Burnout 3 - Takedown.iso`, `default.xbe`, extracted game assets, or XBE-derived generated Rust code to git. Users supply their own retail ISO locally; `cargo xtask` generates lifted code locally under gitignored `generated/`.
- **NG2. Xbox Live / Online Servers:** `XONLINE` and `XNET` entry points are intentionally stubbed (`IntentionalStub`) to report clean offline/no-link status so all single-player, World Tour, Road Rage, Crash, and local split-screen paths work without external servers.
- **NG3. Dead RW SDK Surface Completion:** Functions inside the 50 portable `RW36Active` modules that Burnout 3 never invokes at runtime remain `TrapStub`s rather than being speculatively implemented without runtime/oracle call coverage.
- **NG4. Low-Level Hardware PCI/MMIO Emulation:** Execution is ahead-of-time lifted Rust + HLE shims, not cycle-accurate CPU or NV2A/MCPX register emulation.

### Anti-Goals (Failure Conditions Even If It Runs)
- **AG1. OS-Specific APIs or Conditional Compilation:** Using `#[cfg(target_os = ...)]`, `objc2`, `metal`, OS-specific Vulkan surface crates, `core-audio`, `alsa`, `winapi`, or raw `libc::mmap`/`sigaction` anywhere in workspace crates.
- **AG2. Silent No-Op Stubs Hiding Unimplemented Logic:** Silently returning `0` from unverified RenderWare or Xbox functions. Every unimplemented function MUST start as `TrapStub`; only explicitly audited functions (`XOnline` offline checks, debug output, initial `XMV` skip mode) may be marked `IntentionalStub` with structured trace logging.
- **AG3. Monolithic Source Files or Hardcoded Hex VAs Blocking Parallel Subagents:** Putting thousands of shims into single `.rs` files, or scattering raw `.text` hex VAs across crate sources instead of symbolic `config/symbols/*.toml` bindings.
- **AG4. Leaked SDK Contamination:** Copying proprietary RenderWare SDK or Xbox XDK source/headers. Clean-room references are restricted to binary observation, public specs (`xemu`/`nxdk` hardware/kernel docs), and MIT-licensed `aap/librw` (with attribution in `THIRD_PARTY_NOTICES.md`).

---

## 4. Constraints & Verification Gates

- **Toolchain:** Rust stable (`rustc 1.85+`, Edition 2024; verified `rustc 1.100.1` locally) + SDL 3.4+ (`3.4.22` verified via `pkg-config`). All repo automation uses `cargo xtask` (pure Rust; no Python/Makefile/Bash build requirements).
- **Legacy Cleanup [Decided]:** `.swarm` and `.swarm-worktrees` have already been removed; Phase 0 removes the remaining deleted legacy tracked Python/Makefile files (`Makefile`, `readme.html`, `requirements.txt`, `scripts/`, `tools/`, `.venv`) so the repository is a clean Rust Cargo workspace.
- **Linux & macOS Portability Gate [Builder Call]:**
  1. `cargo xtask check-portability` fails locally and in CI if any workspace `.rs` or `Cargo.toml` file contains `target_os`, `target_family`, or banned OS-specific crates, AND verifies dependency graph resolution for Linux offline via `cargo metadata --filter-platform x86_64-unknown-linux-gnu` and `aarch64-unknown-linux-gnu`.
  2. `.github/workflows/ci.yml` runs `cargo xtask check-portability` and `cargo test --workspace` on both `macos-latest` and `ubuntu-latest` using synthetic x86 fixtures, `HeadlessBackend`, and SDL3's built-in `SDL_VIDEODRIVER=dummy` / `SDL_AUDIODRIVER=dummy` drivers (requiring no proprietary ISO in CI).

---

## 5. Architectural Approaches Considered

### Approach 1: Full RenderWare 3.6 + Xbox Boundary Trap-Shim from Day 1
Trap-stub every function across all 67 `RW36Active` modules plus `D3D`, `DSOUND`, `XPP`, `XMV`, and `XBOXKRNL` immediately before first boot.
- **Pros:** Produces a standalone Rust RW implementation linearly from boot.
- **Cons:** Blocks early boot and visual bring-up on reverse-engineering exact 32-bit guest struct layouts and Criterion plugin-tail allocations for all 50 portable RW modules before a single frame renders; no recompiled oracle to diff struct mutations against.

### Approach 2: RW Xbox-Driver (`xb*`) + Xbox Section Trap-Shim Only
Leave all 50 portable CPU-side RW modules running permanently as statically recompiled x86->Rust code, and shim only RenderWare's Xbox driver/PowerPipe files + the isolated Xbox sections (`D3D`, `DSOUND`, `XPP`, `XMV`, `XBOXKRNL`) onto SDL3.
- **Pros:** ~3x smaller manual surface; zero risk of portable RW struct-offset drift.
- **Cons:** Leaves CPU-side RenderWare permanently as opaque lifted assembly rather than idiomatic Rust.

### Approach 3: Progressive Hybrid with Recompiled Differential Oracle *(Selected)*
Equip the runtime function dispatcher with per-function modes—`Recompiled`, `TrapStub`, `IntentionalStub`, and `NativeRust` (with optional `OracleVerify` differential checking):
1. **Proactive Parallel Core + Trap Catch-All (Phases 3–5):** Proactively build the core `XBOXKRNL`, `D3D` (+ `NV097` pushbuffer ring), `DSOUND`, `XPP`, `XMV`, and RW Xbox driver/PowerPipe subsystems in parallel subagent waves while registering **every** other boundary symbol as `TrapStub` (leaving portable RW in `Recompiled` mode initially). Integration runs hit `TrapStub` exceptions for any remaining long-tail functions, which subagents implement on demand until Burnout 3 boots through menus into 3D gameplay on SDL3.
2. **Wave-Based Portable RW Promotion (Phase 6):** Flip portable `RW36Active` modules from `Recompiled` -> `TrapStub` in waves (`plcore` -> `core` -> `world` -> `pipe_core`), reimplementing every called function in `NativeRust` and verifying guest-RAM/return-value parity against the `Recompiled` original via `b3-oracle`.

---

## 6. System Architecture

*(Tags: **[Decided]** = agreed with user; **[Builder Call]** = concrete engineering decision made to satisfy constraints cleanly.)*

```
Burnout 3 - Takedown.iso (User-Supplied, Gitignored)
   │
   ├─► b3-xiso (Pure-Rust XISO Reader & Runtime D:\ VFS)
   │      └─► streams default.xbe + 716 game files (.rws, .xwb, .xmv, .dat...)
   │
   ├─► b3-xbe & b3-analyze (Offline Binary Analyzer)
   │      └─► Sections, 147 Kernel Thunks, CFG/Jump Tables, 67 RW36Active Module Spans
   │      └─► Emits symbolic manifests -> config/symbols/*.toml (or generated/symbols/)
   │
   └─► b3-recomp (x86 -> Sharded Rust Static Recompiler via iced-x86)
          └─► Generates gitignored generated/lifted/b3-lifted-{00..1f} crates
                 │
                 ▼
       ┌──────────────────────────────────────────────────────────────┐
       │                 b3-runtime (Execution Core)                  │
       │  • 4 GiB GuestMemory (std::alloc::alloc_zeroed, 32-bit VAs)  │
       │  • CpuContext (GPRs, EFLAGS, x87, SSE1, FS TIB/TLS @0x90B)   │
       │  • DispatchTable: Recompiled | TrapStub | NativeRust(+Oracle)│
       │  • Symbolic Binding (resolves symbol IDs via symbols TOML)   │
       │  • ABI Adapters (cdecl/stdcall/thiscall/fastcall + Callbacks)│
       └─────────┬──────────────────────┬─────────────────────┬───────┘
                 │                      │                     │
                 ▼                      ▼                     ▼
     ┌───────────────────┐  ┌───────────────────────┐  ┌──────────────┐
     │     b3-rw-shim    │  │   Xbox Boundary HLE   │  │ b3-oracle    │
     │ • driver_xbox     │  │ • b3-xbox-kernel (VFS,│  │ Differential │
     │ • pipe_xbox       │  │   threads, sync, mem) │  │ Guest-RAM    │
     │ • plcore          │  │ • b3-xbox-d3d8 (+NV097│  │ Snapshot     │
     │ • core            │  │   pushbuffer parser)  │  │ Verifier     │
     │ • world           │  │ • b3-xbox-dsound/xwb  │  └──────────────┘
     │ • pipe_core       │  │ • b3-xbox-xpp (input) │
     └─────────┬─────────┘  │ • b3-xbox-xmv (video) │
               │            └───────────┬───────────┘
               └────────────┬───────────┘
                            ▼
             ┌──────────────────────────────┐
             │   b3-platform (Trait Layer)  │
             ├──────────────┬───────────────┤
             │ Sdl3Backend  │HeadlessBackend│
             │ • SDL_GPU +  │ • Deterministic│
             │   naga (MSL/ │   offscreen   │
             │   SPIR-V)    │   RGBA/WAV +  │
             │ • SDL_Audio  │   scripted    │
             │ • SDL_Gamepad│   input for   │
             │ • SDL_Window │   CI & tests  │
             └──────────────┴───────────────┘
```

### 6.1 Symbolic Binding (Decoupling Subagent Code from Raw `.text` VAs) **[Builder Call]**
Because exact `.text` function VAs inside `default.xbe` are discovered by `b3-analyze` in Phase 1 (while `XBOXKRNL` ordinals `1..366` and `.csl` PowerPipe descriptors are static), shim crates NEVER hardcode raw `.text` hex addresses in `.rs` files. Instead:
- Shims register handlers against **canonical symbol keys** (e.g., `"xboxkrnl::ordinal_187"`, `"d3d8::Direct3D_CreateDevice"`, `"rw::pipe_xbox::XboxAtomicAllInOne"`, `"rw::baframe::RwFrameCreate"`).
- At startup, `b3-runtime` loads the symbol map produced by `b3-analyze` and binds every mapped VA to its registered `NativeRust` handler—or automatically to `TrapStub` if no `NativeRust` handler is registered yet.
- This allows **all Phases 0–6 subagent plans and Rust modules to be authored and unit-tested independently** without guessing raw `.text` VAs upfront.

### 6.2 Cargo Workspace Organization **[Builder Call]**
Each subsystem lives in its own crate and splits submodules into **one module per `.rs` file** so parallel subagents own completely disjoint file paths:

- `xtask/`: `cargo xtask` CLI (`extract`, `analyze`, `codegen`, `run`, `next-trap`, `flip-rw-module`, `oracle-test`, `check-portability`).
- `crates/b3-xiso/`: Pure-Rust XISO 9660/Xbox disc parser and read-only streaming Virtual File System (`D:\`), plus local writable host folders mapped as `T:\` (saves/persistent title data) and `Z:\` (utility cache).
- `crates/b3-xbe/`: `XBEH` binary parser (retail XOR keys, 17 sections, TLS directory, 147 kernel ordinal thunks, library version headers).
- `crates/b3-analyze/`: `iced-x86` CFG/jump-table/vtable function recovery, `$Id:` + `.csl` + signature-based symbol classifier for `D3D`, `DSOUND`, `XPP`, `XMV`, and all 67 `RW36Active` translation units.
- `crates/b3-recomp/`: Static x86-to-Rust lifter emitting 32 parallel-compilable shard crates (`generated/lifted/b3-lifted-00..1f`) plus synthetic x86-snippet lifting in unit tests so `cargo test` passes without an ISO.
- `crates/b3-runtime/`:
  - `GuestMemory`: Contiguous `4 GiB + 16 B` zero-initialized virtual buffer via `std::alloc::alloc_zeroed` **[Builder Call]** (demand-paged by macOS/Linux kernels; branchless `u32` pointer indexing + optional debug page-permission bitmap catching null-page derefs and `.rdata` writes).
  - `CpuContext`: 32-bit GPRs, lazy EFLAGS, x87 FPU stack, SSE1 `XMM0..7`, and `fs_base` pointing to per-thread guest KTHREAD/TIB + `0x90`-byte TLS block.
  - `DispatchTable`, ABI adapters (`cdecl`, `stdcall`, `thiscall`, `fastcall`, plus `D3D8LTCG` custom register-arg adapters where `b3-analyze` detects non-standard register parameters), reentrant `call_guest_*` callback invoker, and `TrapReport` JSON/terminal serializer.
- `crates/b3-platform/`: OS-agnostic `PlatformBackend` trait (`GpuDevice`, `AudioSink`, `InputSource`, `WindowHost`) **[Decided]**:
  - `crates/b3-platform-sdl3/`: `sdl3` crate backend. Queries `SDL_GetGPUShaderFormats` at runtime and uses pure-Rust `naga` to emit **MSL** (macOS Metal) or **SPIR-V** (Linux Vulkan) dynamically with zero `cfg(target_os)` **[Builder Call]**. Drives `SDL_AudioStream`, `SDL_Gamepad` + keyboard, and main-thread `SDL_Window` event pumping (running the guest main Xbox thread on a worker thread or cooperative frame pump so main-thread windowing works identically on macOS and Linux **[Builder Call]**).
  - `crates/b3-platform-headless/`: Deterministic offscreen framebuffer/RGBA hash, WAV capture, and scripted controller inputs.
- `crates/b3-gpu-bridge/`: Shared graphics translation layer consumed by both `b3-rw-shim` and `b3-xbox-d3d8`: Xbox Morton texture unswizzling + DXT1/3/5/paletted decoding, dynamic vertex/index ring buffers, fixed-function / NV2A register-combiner -> WGSL synthesis, and Xbox `vsh 1.1` vertex microcode -> WGSL translation via `naga`.
- `crates/b3-xbox-kernel/`: 147 `XBOXKRNL` ordinals split across `io_vfs.rs`, `memory.rs`, `threads.rs`, `sync.rs`, `timers.rs`, `av_display.rs`, `rtl.rs`, and `hal_stubs.rs`.
- `crates/b3-xbox-d3d8/`: 79 `D3D` entry points + guest `D3DDevice` struct + `BeginPush`/`EndPush` `NV097_*` pushbuffer ring parser (`device.rs`, `state.rs`, `resources.rs`, `draw.rs`, `pushbuffer.rs`, `shaders.rs`).
- `crates/b3-xbox-dsound/`: 48 `DSOUND` entry points + Xbox ADPCM / PCM 64-voice mixer + `.xwb` wave bank streaming (`device.rs`, `buffer.rs`, `stream.rs`, `adpcm.rs`, `mixer.rs`).
- `crates/b3-xbox-xpp/`: 10 `XPP` gamepad entry points + keyboard fallback mapping.
- `crates/b3-xbox-xmv/`: 6 `XMV` movie entry points (Stage 1 completion skip-stub; Stage 2 pure-Rust XMV/WMV2 audio-video decoder).
- `crates/b3-rw-shim/`: Criterion RenderWare 3.6 (`RW36Active`) Rust shim **[Decided]**, covering all 67 modules across 6 directories:
  - `driver_xbox/`: `xbdevice`, `xbraster`, `xbrendst`, `xb2drend`, `xbtexdic`, `xbsprite`, `xbmemory`, `xbconvrt`, `xbcache`, `osintf`.
  - `pipe_xbox/`: `im3dpipe`, `ImmInstance`, `XboxSubmitNoLight`, `XboxAtomicAllInOne`, `XboxWorldSectorAllInOne`, `wrldpipe`, `native`, `xbvtxfmt`, `xbpixelshader`, `xblights`, `xbpipe`.
  - `plcore/`: `bamemory`, `bastream`, `bamatrix`, `bavector`, `batkreg`, `batkbin`, `baerr`, `bafsys`, `baresour`, `bacolor`, `rwstring`, `babinary`, `resmem`.
  - `core/`: `badevice`, `baframe`, `bacamera`, `baraster`, `batextur`, `baimage`, `baimras`, `babbox`, `basync`, `batypehf`, `baresamp`, `babinfrm`, `babincam`, `babintex`, `palquant`.
  - `world/`: `baworld`, `baclump`, `basector`, `bamesh`, `bameshop`, `baworobj`, `bamatlst`, `babinwor`, `balight`, `bageomet`, `bamateri`.
  - `pipe_core/`: `bapipe`, `baim3d`, `p2core`, `p2heap`, `p2renderstate`, `p2dep`, `p2resort`, `bapipew`.
- `crates/b3-oracle/`: Differential snapshot-and-compare verifier testing `NativeRust` RW implementations against `Recompiled` x86 functions on identical 32-bit guest RAM states.
- `bins/burnout3/`: CLI runner (`--iso`, `--headless`, `--stop-on-trap`, `--oracle`, `--trace-shims`).

### 6.3 Master Plan Structure in Repository (`docs/superpowers/plans/`) **[Decided]**
Once this design is approved, we will write a comprehensive suite of subagent-ready plans into `docs/superpowers/plans/`:
- `00-master-roadmap.md`: Dependency DAG, parallel wave schedule, file-ownership matrix, and subagent dispatch playbook.
- `phase-0-workspace-and-runtime.md`: Clean legacy files, Cargo workspace + CI/portability gate, `GuestMemory`, `CpuContext`, `DispatchTable`, ABI marshaling, `TrapReport`, and `PlatformBackend` + `HeadlessBackend`.
- `phase-1-binary-pipeline-and-recompiler.md`: `b3-xiso`, `b3-xbe`, `b3-analyze` (CFG, `D3D8LTCG` custom-ABI detector, `RW36Active` module/symbol mapper), and `b3-recomp` (32-shard `iced-x86` lifter + ISA conformance suite).
- `phase-2-sdl3-and-gpu-bridge.md`: `b3-platform-sdl3` (`SDL_GPU` + `naga` MSL/SPIR-V, `SDL_Audio`, `SDL_Gamepad`, main-thread window pump) and `b3-gpu-bridge` (Xbox unswizzle/DXT, state/draw encoder, `NV097` combiner & `vsh 1.1` -> WGSL translators).
- `phase-3-xbox-kernel-and-boot-bringup.md`: Proactive parallel implementation of `b3-xbox-kernel` (`D:\`/`T:\`/`Z:\` VFS, memory, threads, sync, timers, AV/RTL), full `TrapStub` registration across all boundaries, and trap-frontier integration loop from `0x001d2807` CRT entry to `RwEngineInit`.
- `phase-4-d3d8-rw-driver-and-2d-menus.md`: Proactive parallel implementation of `b3-xbox-d3d8` (+ `BeginPush`/`EndPush` `NV097` consumer), `b3-rw-shim::driver_xbox`, `b3-xbox-xpp` input, and `b3-xbox-xmv` Stage-1 stub, plus trap-frontier integration to interactive 2D frontend menus.
- `phase-5-powerpipe-3d-world-and-audio.md`: Proactive parallel implementation of `b3-rw-shim::pipe_xbox` (the 4 `.csl` PowerPipe nodes + Xbox lighting/shaders), Criterion post-FX `D3D8` passes, and `b3-xbox-dsound` (`.xwb`/ADPCM mixer), plus trap-frontier integration to playable 3D races/Crash mode.
- `phase-6-portable-rw36-rust-promotion.md`: `b3-oracle` differential harness + 4 parallel module-flip waves (`plcore` -> `core` -> `world` -> `pipe_core`) flipping all ~50 portable `RW36Active` modules to `TrapStub` and reimplementing every called function in Oracle-verified `NativeRust` (plus optional Stage-2 `XMV` video decode).

---

## 7. What Is Left to the Builder / Subagent Tasks

- Exact `iced-x86` instruction-lowering helpers (e.g. dead-flag elimination optimizations on x86 EFLAGS).
- Exact schema details of `config/symbols/*.toml` and `target/trap-reports/last_trap.json`.
- Exact crate versions in `[workspace.dependencies]` compatible with `rustc 1.100.1` and `SDL 3.4.22`.

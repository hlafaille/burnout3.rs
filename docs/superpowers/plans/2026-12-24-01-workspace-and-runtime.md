# Workspace Scaffolding, Core Runtime & Platform Trait Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Establish a clean, OS-agnostic Rust Cargo workspace with automated portability enforcement, the 4 GiB 32-bit `GuestMemory` arena, Xbox x86 `CpuContext`, three-mode `DispatchTable` + ABI marshaling + `TrapReport`, and the `PlatformBackend` trait with a deterministic `HeadlessBackend`.

**Architecture:** Pre-scaffold all 18 workspace crates in Task 1 so parallel subagents across Plans 01–07 never contend on root `Cargo.toml`. `b3-runtime` provides safe, zero-OS-API guest memory (`std::alloc::alloc_zeroed`), CPU state, and symbolic function dispatch (`Recompiled`, `TrapStub`, `IntentionalStub`, `NativeRust`), while `b3-platform` isolates rendering, audio, input, and windowing behind pure Rust traits.

**Tech Stack:** Rust (`Edition 2024`), `bytemuck`, `glam`, `serde`, `serde_json`, `toml`, `thiserror`.

**Spec:** `docs/superpowers/specs/2026-12-24-burnout3-rw-shim-design.md`

## Global Constraints

- **100% Rust (`Edition 2024`, `rustc 1.85+`):** No C/C++ sources, Python scripts, or Makefiles.
- **Zero OS-Specific APIs:** No `#[cfg(target_os = ...)]`, `#[cfg(target_family = ...)]`, `libc::mmap`, `objc2`, `metal`, `winapi`, or OS-specific audio/window crates.
- **No Silent Stubs:** Unimplemented symbols default to `DispatchMode::TrapStub` and emit structured `TrapReport` diagnostics on first call.
- **Non-Redistribution:** `.gitignore` MUST ignore `*.iso`, `*.xbe`, `generated/`, and `target/`. All tests pass without the retail ISO.

## Review Focus

1. **32-bit guest pointer wrap-around at `0xFFFF_FFFC..=0xFFFF_FFFF`:** Reading a `u32` or `u128` SSE value at `0xFFFF_FFFC` must read into the 16-byte guard tail of `GuestMemory` rather than panicking or reading out-of-bounds host heap memory (pinned in Task 2).
2. **Null-page (`0x0000_0000..0x0001_0000`) and `.rdata` write traps:** Game or buggy shim dereferencing guest `NULL` (`0x0000_0014`) or mutating read-only `.rdata` constants must return `Err(MemFault)` deterministically rather than silently reading/writing zeroed memory (pinned in Task 2).
3. **`Stdcall` / `Thiscall` stack cleanup mismatch on host shims:** Returning from a `Stdcall { stack_bytes: 12 }` `NativeRust` shim must pop the 4-byte return address *plus* 12 argument bytes (`esp += 16`), whereas `Cdecl` pops only the 4-byte return address (`esp += 4`) (pinned in Task 4).
4. **Reentrant Host → Guest → Host callback termination:** When a `NativeRust` RW function invokes a guest callback via `call_guest_cdecl`, nested guest `call`/`ret` instructions must execute normally and stop *only* when `ret` pops `SENTINEL_RETURN_VA` (`0x7FFF_FFF0`) (pinned in Task 4).
5. **Sneaky `cfg(target_os)` inside comments/strings vs real attributes, and transitive OS-only crates:** `cargo xtask check-portability` must catch `#[cfg(target_os` / `cfg!(target_os` across all workspace `.rs` files AND run `cargo metadata --filter-platform` for Linux and macOS targets (pinned in Task 1).

---

### Task 1: Legacy Cleanup, Pre-Scaffolded Cargo Workspace & Portability Gate

**Files:**
- Delete: `Makefile`, `readme.html`, `requirements.txt`, `scripts/setup.sh`, `tools/dirent.py`, `tools/dirprobe.py`, `tools/scan.py`, `tools/xbedump.py`, `tools/xiso.py`
- Create: `Cargo.toml`, `.gitignore`, `.github/workflows/ci.yml`, `THIRD_PARTY_NOTICES.md`
- Create: `xtask/Cargo.toml`, `xtask/src/main.rs`, `xtask/src/portability.rs`
- Create: minimal `Cargo.toml` + `src/lib.rs` stubs for `crates/{b3-runtime,b3-platform,b3-platform-headless,b3-platform-sdl3,b3-xiso,b3-xbe,b3-analyze,b3-recomp,b3-gpu-bridge,b3-xbox-kernel,b3-xbox-d3d8,b3-xbox-dsound,b3-xbox-xpp,b3-xbox-xmv,b3-rw-shim,b3-oracle}` and `bins/burnout3/{Cargo.toml,src/main.rs}`
- Create: `.cargo/config.toml` (defining `alias.xtask = "run --package xtask --"`)

**Interfaces:**
- Consumes: Clean Rust toolchain (`rustc`/`cargo`).
- Produces:
  - Workspace CLI alias `cargo xtask check-portability` exiting `0` on clean workspace and non-zero on forbidden `target_os` / banned crate / Proprietary SDK markers.
  - `xtask::portability::scan_source_text(path: &Path, content: &str) -> Vec<PortabilityViolation>`

- [ ] **Step 1: Remove deleted legacy C++/Python files and write failing `portability` unit test**

Remove any remaining legacy tracked files (`git rm -f --ignore-unmatch Makefile readme.html requirements.txt scripts/setup.sh tools/*.py` and `rm -rf .venv` if present). Scaffold root `Cargo.toml` (`resolver = "2"`, `[workspace.package] edition = "2024"`), `.cargo/config.toml`, empty `src/lib.rs` stubs for all 16 library crates + `bins/burnout3`, and write the failing test in `xtask/src/portability.rs`:

```rust
#[test]
fn rejects_target_os_cfg_and_proprietary_markers() {
    let bad = "#[cfg(target_os = \"macos\")]\nfn foo() {}\n// EA Confidential\n";
    let violations = scan_source_text(std::path::Path::new("crates/foo/src/lib.rs"), bad);
    assert_eq!(violations.len(), 2);
    let clean = "pub fn portable_add(a: u32, b: u32) -> u32 { a + b }\n";
    assert!(scan_source_text(std::path::Path::new("crates/foo/src/lib.rs"), clean).is_empty());
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p xtask`
Expected: FAIL (`scan_source_text` unimplemented / stubbed).

- [ ] **Step 3: Implement `xtask` CLI (`check-portability`), `.gitignore`, and `.github/workflows/ci.yml`**

Implement `scan_source_text` and `run_portability_check(workspace_root: &Path) -> anyhow::Result<()>` in `xtask/src/portability.rs`:
1. Walk `crates/`, `bins/`, and `xtask/src/` (excluding `xtask/src/portability.rs`'s own pattern constants) rejecting `target_os`, `target_family`, `libc::mmap`, `objc2`, `winapi`, and proprietary markers (`EA Confidential`, `Proprietary and confidential`, `RenderWare(TM) Graphics SDK` license headers).
2. Run `cargo metadata --format-version 1 --filter-platform x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`, and `aarch64-apple-darwin` to verify offline cross-platform dependency resolution.
Configure `.gitignore` (`/*.iso`, `/*.xbe`, `/target/`, `/generated/`, `/.venv/`, `.DS_Store`) and `.github/workflows/ci.yml` running `cargo xtask check-portability` and `SDL_VIDEODRIVER=dummy SDL_AUDIODRIVER=dummy cargo test --workspace` on `macos-latest` and `ubuntu-latest`.

- [ ] **Step 4: Run tests and portability gate to verify they pass**

Run: `cargo test --workspace && cargo xtask check-portability`
Expected: PASS with exit code `0`.

- [ ] **Step 5: Commit**

```bash
git add -A && git status --short
git commit -m "chore: initialize cross-platform Rust Cargo workspace and portability gate"
```

---

### Task 2: 4 GiB Demand-Paged `GuestMemory` Arena & Page Permissions (`b3-runtime::memory`)

**Files:**
- Create: `crates/b3-runtime/src/memory.rs`
- Modify: `crates/b3-runtime/src/lib.rs`

**Interfaces:**
- Consumes: `bytemuck::{Pod, Zeroable}`, `thiserror::Error`
- Produces (`b3_runtime::memory`):
  - `pub const GUEST_SPACE_SIZE: usize = 1usize << 32;`
  - `pub const PAGE_SIZE: usize = 4096;`
  - `#[repr(transparent)] pub struct GuestPtr<T>(pub u32, PhantomData<fn() -> T>);`
  - `bitflags! / u8 PagePerm { NONE = 0, READ = 1, WRITE = 2, EXEC = 4 }`
  - `pub enum MemFault { UnmappedRead { va: u32, size: usize }, UnmappedWrite { va: u32, size: usize } }`
  - `pub struct GuestMemory` with:
    - `pub fn new() -> Self` (allocates `(1usize << 32) + 16` zeroed bytes via `std::alloc::alloc_zeroed`, marks page `0x0000_0000..0x0001_0000` `PagePerm::NONE` and remaining pages configurable; `Drop` deallocates with identical `Layout`)
    - `pub fn set_permissions(&self, start_va: u32, len: usize, perm: PagePerm)`
    - `pub fn read_u8/u16/u32/u64/u128/f32(&self, va: u32) -> Result<..., MemFault>` & `write_*(&self, va: u32, val: ...) -> Result<(), MemFault>`
    - `pub fn read_struct<T: Pod>(&self, ptr: GuestPtr<T>) -> Result<T, MemFault>` & `write_struct<T: Pod>(&self, ptr: GuestPtr<T>, val: &T) -> Result<(), MemFault>`
    - `pub fn read_bytes(&self, va: u32, dst: &mut [u8]) -> Result<(), MemFault>` & `write_bytes(&self, va: u32, src: &[u8]) -> Result<(), MemFault>`
    - `pub fn read_cstring(&self, va: u32, max_len: usize) -> Result<String, MemFault>`
    - `pub fn atomic_cmpxchg_u32(&self, va: u32, expected: u32, desired: u32) -> Result<u32, MemFault>`
    - `pub fn atomic_fetch_add_u32(&self, va: u32, delta: u32) -> Result<u32, MemFault>`

- [ ] **Step 1: Write failing tests for null-page faults, read-only `.rdata` faults, atomic ops, and `0xFFFF_FFFC` boundary access**

```rust
#[test]
fn guest_memory_enforces_null_page_rdata_and_top_boundary() {
    let mem = GuestMemory::new();
    assert!(matches!(mem.read_u32(0x0000_0014), Err(MemFault::UnmappedRead { va: 0x14, .. })));

    mem.set_permissions(0x0036_B000, 0x1000, PagePerm::READ | PagePerm::WRITE);
    mem.write_u32(0x0036_B7C0, 0xDEAD_BEEF).unwrap();
    mem.set_permissions(0x0036_B000, 0x1000, PagePerm::READ);
    assert_eq!(mem.read_u32(0x0036_B7C0).unwrap(), 0xDEAD_BEEF);
    assert!(matches!(mem.write_u32(0x0036_B7C0, 1), Err(MemFault::UnmappedWrite { .. })));

    mem.set_permissions(0xFFFF_F000, 0x1000, PagePerm::READ | PagePerm::WRITE);
    mem.write_u32(0xFFFF_FFFC, 0x1122_3344).unwrap();
    assert_eq!(mem.read_u32(0xFFFF_FFFC).unwrap(), 0x1122_3344);
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p b3-runtime memory`
Expected: FAIL (module/types missing).

- [ ] **Step 3: Implement `GuestMemory` using `std::alloc::alloc_zeroed` and atomic `AtomicU8` permission table**

Store permissions in `Box<[AtomicU8; 1 << 20]>` (1 MiB — 1 byte per 4 KiB page) so `GuestMemory` is safely `Send + Sync` across guest threads (`Arc<GuestMemory>`). Use unaligned little-endian pointer reads/writes for non-atomic loads/stores and `AtomicU32::from_ptr` (requiring 4-byte alignment check) for `atomic_*` operations.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p b3-runtime && cargo xtask check-portability`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/b3-runtime/
git commit -m "feat(runtime): add 4 GiB demand-paged GuestMemory with page permissions and atomics"
```

---

### Task 3: Xbox x86 `CpuContext` — GPRs, EFLAGS, x87 Stack, SSE1 & `FS:` TIB (`b3-runtime::cpu`)

**Files:**
- Create: `crates/b3-runtime/src/cpu.rs`
- Modify: `crates/b3-runtime/src/lib.rs`

**Interfaces:**
- Consumes: `crate::memory::{GuestMemory, MemFault}`
- Produces (`b3_runtime::cpu`):
  - `#[derive(Clone, Debug, PartialEq)] pub struct CpuContext` with fields:
    - `pub eax: u32, pub ecx: u32, pub edx: u32, pub ebx: u32, pub esp: u32, pub ebp: u32, pub esi: u32, pub edi: u32, pub eip: u32`
    - `pub cf: bool, pub pf: bool, pub af: bool, pub zf: bool, pub sf: bool, pub of: bool, pub df: bool`
    - `pub fpu: FpuState` (`regs: [f64; 8]`, `top: u8`, `control_word: u16`, `status_word: u16`, `push/pop/st(i)/set_st(i)/compare`)
    - `pub xmm: [[u32; 4]; 8]`, `pub mxcsr: u32`
    - `pub fs_base: u32`, `pub thread_id: u32`
  - Sub-register helpers (`al/ah/ax`, `set_al/set_ah/set_ax`, etc.), `eflags_u32() / set_eflags_u32(u32)`, arithmetic flag updaters (`add32`, `adc32`, `sub32`, `sbb32`, `cmp32`, `logic32`), stack helpers (`push32`, `pop32`), and `read_fs_u32(&self, mem: &GuestMemory, offset: u32) -> Result<u32, MemFault>`.

- [ ] **Step 1: Write failing tests for sub-register aliasing, `sub32`/`cmp32` borrow/overflow flags, x87 stack rotation, and `fs:` reads**

```rust
#[test]
fn cpu_context_flags_subregs_fpu_and_fs_tib() {
    let mut ctx = CpuContext::new(0x001D_2807, 0x700F_FFF0);
    ctx.eax = 0x1234_5678;
    ctx.set_ah(0xAB);
    assert_eq!(ctx.eax, 0x1234_AB78);

    let res = ctx.sub32(0x8000_0000, 1);
    assert_eq!(res, 0x7FFF_FFFF);
    assert!(ctx.of && !ctx.sf && !ctx.cf);

    ctx.fpu.push(3.5);
    ctx.fpu.push(2.0);
    assert_eq!(ctx.fpu.st(0), 2.0);
    assert_eq!(ctx.fpu.st(1), 3.5);
    assert_eq!(ctx.fpu.pop(), 2.0);
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p b3-runtime cpu`
Expected: FAIL.

- [ ] **Step 3: Implement `CpuContext` and `FpuState` in `crates/b3-runtime/src/cpu.rs`**

Ensure 8/16-bit register setters preserve upper bits of 32-bit GPRs (matching x86 semantics), `parity8` computes even parity of the low byte, and `FpuState` wraps `top = top.wrapping_sub(1) & 7` on `push`.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p b3-runtime`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/b3-runtime/
git commit -m "feat(runtime): implement Xbox x86 CpuContext with EFLAGS, x87, SSE1, and FS TIB"
```

---

### Task 4: Symbolic `DispatchTable`, ABI Adapters, Reentrant `call_guest` & `TrapReport` (`b3-runtime::dispatch`, `abi`)

**Files:**
- Create: `crates/b3-runtime/src/symbols.rs`, `crates/b3-runtime/src/abi.rs`, `crates/b3-runtime/src/dispatch.rs`, `crates/b3-runtime/src/trap.rs`
- Modify: `crates/b3-runtime/src/lib.rs`

**Interfaces:**
- Consumes: `CpuContext`, `GuestMemory`, `MemFault`, `serde`, `serde_json`, `toml`
- Produces (`b3_runtime`):
  - `pub const SENTINEL_RETURN_VA: u32 = 0x7FFF_FFF0;`
  - `pub const SYNTHETIC_THUNK_BASE: u32 = 0x7F00_0000;`
  - `pub type GuestFn = fn(&mut CpuContext, &GuestMemory, &DispatchTable) -> Result<(), ExecTrap>;`
  - `pub type NativeShimFn = dyn Fn(&mut CpuContext, &GuestMemory, &DispatchTable) -> Result<(), ExecTrap> + Send + Sync;`
  - `pub enum Abi { Cdecl, Stdcall { stack_bytes: u16 }, Thiscall { stack_bytes: u16 }, Fastcall { stack_bytes: u16 }, CustomRegs { reg_mask: u8, stack_bytes: u16 } }`
  - `pub struct SymbolDef { pub key: String, pub va: u32, pub size: u32, pub module: String, pub abi: Abi, pub default_mode: DefaultMode }`
  - `pub enum ExecTrap { UnimplementedShim(TrapReport), UnmappedIndirectCall { target_va: u32, caller_va: u32 }, Memory(MemFault), Halted { exit_code: i32 } }`
  - `pub struct DispatchTable` with `register_recompiled`, `register_native_symbol`, `register_intentional_stub`, `bind_manifest(&mut self, &SymbolManifest)` (any manifest symbol with `default_mode == TrapStub` and no registered native handler becomes a throwing `TrapStub`!), `alloc_synthetic_thunk`, `call(&self, ctx, mem, target_va)`, and `call_guest(&self, ctx, mem, abi, target_va, args: &[u32]) -> Result<u32, ExecTrap>`.

- [ ] **Step 1: Write failing tests for `TrapStub` diagnostics, `Cdecl` vs `Stdcall` stack cleanup, and reentrant Host → Guest → Host callbacks**

```rust
#[test]
fn dispatch_handles_stdcall_cleanup_trap_report_and_reentrant_guest_callback() {
    // 1. Verify TrapStub returns ExecTrap::UnimplementedShim with decoded stack args & caller VA.
    // 2. Verify Stdcall { stack_bytes: 8 } pops return_va + 8 bytes (esp += 12) and sets eax.
    // 3. Verify NativeRust calling table.call_guest(..., guest_fn_va, &[40, 2]) runs nested guest calls and stops cleanly at SENTINEL_RETURN_VA returning 42.
}
```
Write concrete assertions for all three behaviors in `crates/b3-runtime/src/dispatch.rs` tests.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p b3-runtime dispatch`
Expected: FAIL.

- [ ] **Step 3: Implement `SymbolManifest`, `Abi` marshaling helpers, `TrapReport` JSON serializer, and `DispatchTable`**

Include `TrapReport::write_json(&self, path: &Path)` and `TrapReport::format_human(&self) -> String` (annotating any stack `u32` that points to readable ASCII in `GuestMemory` with its string literal!). In `call_guest`, push arguments right-to-left (putting `arg0` in `ecx` for `Thiscall`, `arg0/arg1` in `ecx/edx` for `Fastcall`), push `SENTINEL_RETURN_VA`, invoke `self.call(ctx, mem, target_va)`, and return `Ok(ctx.eax)`.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p b3-runtime && cargo xtask check-portability`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/b3-runtime/
git commit -m "feat(runtime): add symbolic DispatchTable, ABI adapters, call_guest, and TrapReport"
```

---

### Task 5: Cross-Platform `PlatformBackend` Traits & Deterministic `HeadlessBackend` (`b3-platform`, `b3-platform-headless`)

**Files:**
- Create: `crates/b3-platform/src/lib.rs`, `crates/b3-platform/src/gpu.rs`, `crates/b3-platform/src/audio.rs`, `crates/b3-platform/src/input.rs`, `crates/b3-platform/src/window.rs`
- Create: `crates/b3-platform-headless/src/lib.rs`

**Interfaces:**
- Consumes: `bytemuck`, `glam`
- Produces (`b3_platform`):
  - Handle newtypes: `TextureId(pub u64)`, `BufferId(pub u64)`, `ShaderId(pub u64)`, `PipelineId(pub u64)`, `RenderTargetId(pub u64)`
  - `pub enum ShaderFormatCap { SpirV, Msl }`
  - `pub struct GamepadState { pub buttons: u16, pub analog_buttons: [u8; 8], pub thumb_lx: i16, pub thumb_ly: i16, pub thumb_rx: i16, pub thumb_ry: i16 }`
  - Traits: `GpuDevice`, `AudioSink` (`push_stereo_f32(&self, samples: &[f32])`), `InputSource` (`poll_gamepad(&self, port: u8) -> Option<GamepadState>`), `WindowHost` (`poll_events(&mut self) -> WindowControl`, `swapchain_size(&self) -> (u32, u32)`)
  - Super-trait/bundle `pub trait PlatformBackend: Send` providing access to `window`, `gpu`, `audio`, and `input`.
- Produces (`b3_platform_headless::HeadlessBackend`):
  - Software clear/triangle rasterizer (RGBA8 framebuffer), FNV-1a/SHA-like deterministic `frame_checksum(&self) -> u64`, `recorded_draws(&self) -> &[RecordedDraw]`, `captured_audio_samples(&self) -> Vec<f32>`, and `enqueue_gamepad_state(port: u8, state: GamepadState)`.

- [ ] **Step 1: Write failing test in `crates/b3-platform-headless/src/lib.rs` exercising clear, draw recording, framebuffer checksum, audio capture, and scripted gamepad**

```rust
#[test]
fn headless_backend_records_frame_checksum_audio_and_scripted_input() {
    let mut backend = HeadlessBackend::new(640, 480);
    let empty_hash = backend.frame_checksum();
    backend.gpu_mut().clear_color([0.1, 0.2, 0.4, 1.0]);
    backend.gpu_mut().present();
    assert_ne!(backend.frame_checksum(), empty_hash);

    backend.audio().push_stereo_f32(&[0.25, -0.25, 0.5, -0.5]);
    assert_eq!(backend.captured_audio_samples().len(), 4);

    let mut pad = GamepadState::default();
    pad.analog_buttons[0] = 255; // Xbox 'A' button
    backend.enqueue_gamepad_state(0, pad);
    assert_eq!(backend.input().poll_gamepad(0).unwrap().analog_buttons[0], 255);
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p b3-platform-headless`
Expected: FAIL.

- [ ] **Step 3: Implement `b3-platform` traits/descriptors and `HeadlessBackend`**

Define clean, backend-neutral descriptors (`TextureFormat::Rgba8Unorm | Bc1RgbaUnorm | Bc2RgbaUnorm | Bc3RgbaUnorm | Depth24PlusStencil8`, `CompareOp`, `BlendFactor`, `CullMode`, `VertexAttribute`, `DrawCall`) with zero SDL or graphics API imports in `b3-platform`.

- [ ] **Step 4: Run full workspace test suite and portability gate**

Run: `cargo test --workspace && cargo xtask check-portability`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/b3-platform/ crates/b3-platform-headless/
git commit -m "feat(platform): define OS-agnostic PlatformBackend traits and deterministic HeadlessBackend"
```

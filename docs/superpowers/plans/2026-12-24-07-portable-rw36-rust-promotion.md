# Differential Oracle & Portable RenderWare 3.6 Rust Promotion Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Build the `b3-oracle` differential guest-RAM verifier and flip all ~50 portable `RW36Active` modules from `Recompiled` → `TrapStub` in four parallelizable waves (`plcore` math/memory, `plcore` streams/plugins, `core` scene/textures, `world` + `pipe_core`), reimplementing every function Burnout 3 calls in Oracle-verified `NativeRust` (plus optional Stage-2 `XMV` video decode).

**Architecture:** `b3-oracle` snapshots dirty 4 KiB pages of `GuestMemory` and `CpuContext`, executes both the `Recompiled` x86 function and the candidate `NativeRust` replacement on identical inputs, and asserts exact return/struct-mutation parity (within configurable ULP float epsilon). Uncalled dead RW SDK functions remain `TrapStub`s per spec `NG3`.

**Tech Stack:** Rust (`Edition 2024`), `b3-runtime`, `b3-rw-shim`, `glam`, `bytemuck`.

**Spec:** `docs/superpowers/specs/2026-12-24-burnout3-rw-shim-design.md`

## Global Constraints

- **Called-Only via Module Trap-Flip:** Flip an entire `RW36Active` module from `Recompiled` to `TrapStub` via `cargo xtask flip-rw-module <module>`, reimplement the functions Burnout 3 actually calls in `NativeRust`, and leave uncalled dead RW functions as `TrapStub`s.
- **100% Oracle Parity:** Every promoted portable RW function MUST pass `b3-oracle` differential comparison against its `Recompiled` counterpart on guest RAM struct layouts before its `Recompiled` fallback is retired.
- **Zero OS-Specific APIs:** Pass `cargo xtask check-portability`.

## Review Focus

1. **RenderWare `RwMatrix` internal optimization flags (`rwMATRIXTYPENORMAL | rwMATRIXTYPEORTHOGONAL | rwMATRIXTYPEMASK` at offset `0x10`):** `RwMatrix` is NOT a plain `[[f32; 4]; 4]`! Its 64 bytes store `{ right: RwV3d, flags: u32, up: RwV3d, pad1: u32, at: RwV3d, pad2: u32, pos: RwV3d, pad3: u32 }`—overwriting `flags` at `+0x0C` with `0.0` or `1.0` homogeneous `W` breaks `RwMatrixMultiply` and `RwFrameGetLTM` dirty-flag checks (pinned in Task 2).
2. **Criterion custom RW Plugin Toolkit tail allocations (`batkreg.c` / `batkbin.c`):** `RwFrameCreate`, `RwCameraCreate`, `RpAtomicCreate`, and `RpClumpCreate` allocate `sizeof(BaseStruct) + pluginRegistry.sizeOfStruct` bytes in guest RAM and invoke registered guest constructor/stream-read callbacks via `dispatch.call_guest`; allocating only `sizeof(BaseStruct)` corrupts Criterion's vehicle/track plugin data immediately (pinned in Task 3).
3. **`RwFrame` lazy hierarchy LTM propagation (`rwFRAMEPRIVATEHIERARCHYSYNCLTM`):** Mutating a parent `RwFrame`'s modelling matrix marks descendant frames dirty in the `RwObjectHasFrame` / `RwLinkList` ring without recomputing LTMs until `RwFrameUpdateObjects` / `RwFrameGetLTM` runs (pinned in Task 4).
4. **Floating-point x87 80-bit intermediate rounding vs IEEE-754 `f32` (`glam`):** `b3-oracle` byte-for-byte integer comparison on `f32` guest fields will false-fail on `1–2 ULP` (`~1e-6`) differences in `sin`/`cos`/matrix inverse unless float struct fields support configurable ULP/absolute tolerance while pointer/flag integers stay bit-exact (pinned in Task 1).
5. **`RwStream` custom callback streams (`rwSTREAMCUSTOM`):** Burnout 3's `.bgv` / `.dat` bigfile packer feeds RenderWare via `rwSTREAMCUSTOM` function pointers in guest RAM (`sfnread`, `sfnwrite`, `sfnskip`, `sfnclose`), requiring reentrant `dispatch.call_guest` inside `RwStreamRead` (pinned in Task 3).

---

### Task 1: Differential Guest-RAM Snapshot Oracle (`b3-oracle`) & `xtask flip-rw-module`

**Files:**
- Create: `crates/b3-oracle/src/lib.rs`, `crates/b3-oracle/src/snapshot.rs`, `crates/b3-oracle/src/diff.rs`
- Modify: `crates/b3-oracle/Cargo.toml`, `xtask/src/main.rs`

**Interfaces:**
- Consumes: `b3_runtime::{GuestMemory, CpuContext, DispatchTable, GuestFn, NativeShimFn}`
- Produces (`b3_oracle`):
  - `pub struct OracleTolerance { pub float_abs_eps: f32, pub float_ulps: u32, pub float_ranges: Vec<(u32, u32)> }`
  - `pub struct OracleDiff { pub reg_mismatches: Vec<String>, pub mem_mismatches: Vec<MemWordDiff> }`
  - `pub fn run_differential_oracle(mem: &GuestMemory, base_ctx: &CpuContext, dispatch: &DispatchTable, recompiled_fn: GuestFn, native_fn: &NativeShimFn, watched_ranges: &[(u32, usize)], tol: &OracleTolerance) -> Result<(), OracleDiff>`
  - `cargo xtask flip-rw-module <module_prefix> --mode trap|oracle|native` updating `generated/symbols/manifest.toml` (or overlay `config/rw_overrides.toml`).

- [ ] **Step 1: Write failing tests verifying `run_differential_oracle` passes on a `1 ULP` `f32` matrix result within `float_ranges`, catches a 1-byte integer flag corruption at `+0x0C`, and restores `GuestMemory` cleanly between runs**

```rust
#[test]
fn oracle_catches_flag_corruption_allows_configured_float_ulp_and_restores_guest_ram() {
    // Run a mock Recompiled vs NativeRust pair writing RwMatrix { right, flags, ... };
    // assert 1-ULP float diff in right.x passes, whereas flags mismatch (0x20003 vs 0) returns Err(OracleDiff).
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p b3-oracle`
Expected: FAIL.

- [ ] **Step 3: Implement `snapshot.rs`, `diff.rs`, live `DispatchTable` oracle hook, and `xtask flip-rw-module`**

Snapshot/restore only `watched_ranges` plus the active guest stack window (`esp - 4096 .. esp + 256`) so each differential check runs in microseconds.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p b3-oracle && cargo xtask check-portability`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/b3-oracle/ xtask/
git commit -m "feat(oracle,xtask): implement differential guest-RAM Oracle verifier and flip-rw-module CLI"
```

---

### Task 2: Portable RW Wave 1 — `plcore` Math, Color, Strings, FreeLists & Error (`b3-rw-shim::plcore` Part A)

**Files:**
- Create: `crates/b3-rw-shim/src/plcore/mod.rs`, `crates/b3-rw-shim/src/plcore/bavector.rs`, `crates/b3-rw-shim/src/plcore/bamatrix.rs`, `crates/b3-rw-shim/src/plcore/bacolor.rs`, `crates/b3-rw-shim/src/plcore/bamemory.rs`, `crates/b3-rw-shim/src/plcore/baerr.rs`, `crates/b3-rw-shim/src/plcore/rwstring.rs`
- Modify: `crates/b3-rw-shim/src/lib.rs`

**Interfaces:**
- Consumes: `b3_runtime::*`, `b3_oracle::*`, `glam::{Vec3, Mat3, Affine3A}`
- Produces (`b3_rw_shim::plcore`):
  - Exact 32-bit `#[repr(C)]` guest structs: `RwV2d` (8 B), `RwV3d` (12 B), `RwMatrix` (64 B preserving `flags` at `+0x0C` & pads at `+0x1C/+0x2C/+0x3C`), `RwRGBA` (4 B), `RwRGBAReal` (16 B), `RwLinkList` / `RwLLLink` (8 B), `RwFreeList`
  - Called `NativeRust` shims across `bavector`, `bamatrix`, `bacolor`, `bamemory`, `resmem`, `baresour`, `baerr`, `rwstring`.

- [ ] **Step 1: Write failing tests for 64-byte `RwMatrix` layout (`offset_of!(RwMatrix, flags) == 0x0C`), `RwMatrixMultiply` / `RwMatrixRotate` / `RwMatrixInvert` flag preservation, `RwV3dTransformPoints`, and `RwFreeListCreate`/`Alloc`/`Free` in `GuestMemory`**

```rust
#[test]
fn rw_matrix_preserves_flags_at_0x0c_and_transforms_points_accurately() {
    assert_eq!(std::mem::size_of::<RwMatrix>(), 64);
    assert_eq!(std::mem::offset_of!(RwMatrix, flags), 0x0C);
    // Multiply translation(10, 20, 30) * scale(2, 2, 2) -> verify pos and rwMATRIXTYPE flags.
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p b3-rw-shim plcore`
Expected: FAIL.

- [ ] **Step 3: Implement `bavector.rs`, `bamatrix.rs`, `bacolor.rs`, `bamemory.rs`, `baerr.rs`, and `rwstring.rs`**

Verify every called function against `b3-oracle` when the ISO/lifted workspace is present; keep uncalled functions in these modules as `TrapStub`s.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p b3-rw-shim plcore && cargo xtask check-portability`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/b3-rw-shim/src/{lib.rs,plcore/}
git commit -m "feat(rw-shim): promote RW36 plcore vector, matrix, color, freelist, and error modules to Rust"
```

---

### Task 3: Portable RW Wave 2 — `plcore` Streams, Chunk Headers & Plugin Toolkit (`b3-rw-shim::plcore` Part B)

**Files:**
- Create: `crates/b3-rw-shim/src/plcore/bastream.rs`, `crates/b3-rw-shim/src/plcore/babinary.rs`, `crates/b3-rw-shim/src/plcore/bafsys.rs`, `crates/b3-rw-shim/src/plcore/batkreg.rs`, `crates/b3-rw-shim/src/plcore/batkbin.rs`
- Modify: `crates/b3-rw-shim/src/plcore/mod.rs`

**Interfaces:**
- Consumes: `b3_runtime::*`, `b3_oracle::*`, `crate::plcore::*`
- Produces:
  - `RwStreamOpen`, `RwStreamClose`, `RwStreamRead`, `RwStreamSkip` supporting `rwSTREAMFILENAME`, `rwSTREAMMEMORY`, and `rwSTREAMCUSTOM` (invoking guest `sfnread`/`sfnskip` callbacks via `dispatch.call_guest`)
  - `RwStreamFindChunk` & RW 3.6 library-ID version decoder (`((lib_id >> 14) & 0x3FF00) + 0x30000 | ((lib_id >> 16) & 0x3F)`)
  - `RwPluginRegistry` (`RegisterPlugin`, `RegisterPluginStream`, `InitObject`, `DeInitObject`, `CopyObject`, `ReadDataChunks`) allocating plugin tail bytes and invoking Criterion's custom guest plugin callbacks.

- [ ] **Step 1: Write failing tests reading nested 12-byte RW chunks (`0x0010` inside `0x0016`) over a `rwSTREAMCUSTOM` guest callback and running `PluginRegistry` object construct + stream-chunk dispatch into a guest Criterion plugin**

```rust
#[test]
fn rw_stream_custom_and_plugin_registry_invoke_guest_criterion_callbacks() {
    // Register a 16-byte Criterion plugin at tail offset sizeof(Base) -> construct object ->
    // feed custom stream containing plugin chunk ID -> assert guest plugin read callback wrote tail bytes!
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p b3-rw-shim bastream`
Expected: FAIL.

- [ ] **Step 3: Implement `bastream.rs`, `babinary.rs`, `bafsys.rs`, `batkreg.rs`, and `batkbin.rs`**

Mirror the `RwPluginRegistry` linked list in 32-bit guest RAM so any portable or game helper inspecting `tkList.sizeOfStruct` sees identical byte sizes.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p b3-rw-shim && cargo xtask check-portability`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/b3-rw-shim/src/plcore/
git commit -m "feat(rw-shim): promote RW36 streams, chunk finder, and Criterion plugin toolkit to Rust"
```

---

### Task 4: Portable RW Wave 3 — `core` Engine, `RwFrame` Hierarchy, `RwCamera`, `RwRaster` & `RwTexture` (`b3-rw-shim::core`)

**Files:**
- Create: `crates/b3-rw-shim/src/core/mod.rs`, `crates/b3-rw-shim/src/core/badevice.rs`, `crates/b3-rw-shim/src/core/baframe.rs`, `crates/b3-rw-shim/src/core/bacamera.rs`, `crates/b3-rw-shim/src/core/baraster.rs`, `crates/b3-rw-shim/src/core/batextur.rs`, `crates/b3-rw-shim/src/core/baimage.rs`, `crates/b3-rw-shim/src/core/babbox.rs`
- Modify: `crates/b3-rw-shim/src/lib.rs`

**Interfaces:**
- Consumes: `crate::{plcore::*, driver_xbox::*}`, `b3_runtime::*`, `b3_oracle::*`
- Produces (`b3_rw_shim::core`):
  - Called `NativeRust` shims across the 15 `core` modules (`RwEngineInit`/`Open`/`Start`/`Stop`/`Close`/`Term`, `RwFrameCreate`/`Destroy`/`Translate`/`Rotate`/`Transform`/`AddChild`/`RemoveChild`/`ForAllChildren`/`UpdateObjects`/`GetLTM`, `RwCameraCreate`/`BeginUpdate`/`EndUpdate`/`SetViewWindow`/`SetNearClipPlane`/`SetFarClipPlane`/`FrustumTestSphere`, `RwRaster*`, `RwTexture*`, `RwTexDictionary*` stream read & lookup, `RwBBox*`).

- [ ] **Step 1: Write failing tests for 3-level `RwFrame` parent→child→grandchild dirty LTM propagation, `RwFrameForAllChildren` guest callback iteration, and `RwCameraFrustumTestSphere` culling**

```rust
#[test]
fn rw_frame_hierarchy_propagates_ltm_lazily_and_frustum_culls_spheres() {
    // Translate root by (10, 0, 0), child by (0, 5, 0) -> RwFrameGetLTM(child).pos == (10, 5, 0);
    // verify sphere inside view frustum returns rwSPHEREINSIDE and behind near plane returns rwSPHEREOUTSIDE.
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p b3-rw-shim core`
Expected: FAIL.

- [ ] **Step 3: Implement `core/` modules with `RwPluginRegistry` tail initialization and `b3-oracle` parity checks**

Ensure `RwCameraBeginUpdate` computes the 6 world-space frustum planes and view matrix in the guest `RwCamera` struct at exact `RW36Active` offsets before invoking the driver's `cameraBeginUpdate` standard callback.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p b3-rw-shim core && cargo xtask check-portability`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/b3-rw-shim/src/{lib.rs,core/}
git commit -m "feat(rw-shim): promote RW36 core engine, frame hierarchy, camera frustum, and textures to Rust"
```

---

### Task 5: Portable RW Wave 4 — `world`, `pipe_core` & Stage-2 `XMV` Video Decoder (`b3-rw-shim::world`, `pipe_core`, `b3-xbox-xmv`)

**Files:**
- Create: `crates/b3-rw-shim/src/world/mod.rs`, `crates/b3-rw-shim/src/world/baclump.rs`, `crates/b3-rw-shim/src/world/bageomet.rs`, `crates/b3-rw-shim/src/world/bamateri.rs`, `crates/b3-rw-shim/src/world/balight.rs`, `crates/b3-rw-shim/src/world/baworld.rs`
- Create: `crates/b3-rw-shim/src/pipe_core/mod.rs`
- Create: `crates/b3-xbox-xmv/src/decoder.rs`
- Modify: `crates/b3-rw-shim/src/lib.rs`, `crates/b3-xbox-xmv/src/lib.rs`

**Interfaces:**
- Consumes: `crate::{plcore::*, core::*, pipe_xbox::*}`, `b3_runtime::*`, `b3_oracle::*`, `b3_gpu_bridge::encoder::GpuBridge`
- Produces:
  - Called `NativeRust` shims across `world/*` (`RpWorldPluginAttach`, `RpWorldStreamRead`, `RpWorldRender`, `RpWorldAddClump`/`AddAtomic`/`AddLight`/`AddCamera`, `RpClumpCreate`/`Destroy`/`StreamRead`/`Render`/`ForAllAtomics`, `RpAtomicCreate`/`Render`/`SetGeometry`, `RpGeometryStreamRead`, `RpMaterial*`, `RpMatList*`, `RpLight*`) and `pipe_core/*` (`RxPipelineExecute`, `RwIm3DTransform`/`RenderIndexedPrimitive`/`End`)
  - Pure-Rust Stage-2 `.xmv` packet demuxer + WMV2 intra/inter macroblock & Xbox ADPCM audio decoder in `b3-xbox-xmv/src/decoder.rs` uploading decoded RGBA video frames into the caller's guest `D3DSurface`.

- [ ] **Step 1: Write failing tests reading a binary `rwID_CLUMP` (`0x0010`/`0x001C`) stream with `RpAtomic` + `RpMaterialList` + `RwFrameList`, executing `RpClumpRender` through `RxPipelineExecute` onto `HeadlessBackend`, and demuxing an `.xmv` packet header**

```rust
#[test]
fn rp_clump_stream_read_and_pipeline_execute_render_atomics_end_to_end() {
    // Parse binary RpClump chunk -> attach frames -> call RpClumpRender ->
    // verify XboxAtomicAllInOne node executes via pipe_core::RxPipelineExecute and records draw on HeadlessBackend!
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p b3-rw-shim world && cargo test -p b3-xbox-xmv`
Expected: FAIL.

- [ ] **Step 3: Implement `world/`, `pipe_core/`, and `b3-xbox-xmv/src/decoder.rs`**

Use `cargo xtask flip-rw-module rw::world --mode oracle` and `rw::pipe_core --mode oracle` during local ISO testing to confirm 100% of called portable RenderWare functions run in native Rust with zero `OracleDiff` mismatches while uncalled dead RW functions remain `TrapStub`s.

- [ ] **Step 4: Run full workspace test suite and portability gate**

Run: `cargo test --workspace && cargo xtask check-portability`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/b3-rw-shim/ crates/b3-xbox-xmv/
git commit -m "feat(rw-shim,xmv): complete Oracle-verified RW36 world/pipe_core promotion and XMV decoder"
```

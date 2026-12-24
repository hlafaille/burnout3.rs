# Xbox D3D8, Input, XMV Skip-Stub, RW Xbox Driver & 2D Menus Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Implement `b3-xbox-xpp` gamepad input, Stage-1 `b3-xbox-xmv` FMV completion stub, `b3-xbox-d3d8` (79 entry points + `NV097` inline pushbuffer ring consumer), and `b3-rw-shim::driver_xbox` (`xbdevice`, `xbraster`, `xbtexdic`, `xbrendst`, `xb2drend`) so Burnout 3 boots past EA/Criterion splash screens into interactive 2D frontend menus on macOS and Linux.

**Architecture:** Both Criterion's direct `D3D8LTCG` calls (~353 call sites + 18 inline `BeginPush`/`EndPush` `NV097` sites) and RenderWare 3.6's Xbox driver (`driver/xbox/*`) converge onto `Arc<Mutex<GpuBridge>>`. Parallel subagents own separate crates/modules (`b3-xbox-xpp`, `b3-xbox-xmv`, `b3-xbox-d3d8`, and `b3-rw-shim/src/driver_xbox/`).

**Tech Stack:** Rust (`Edition 2024`), `b3-runtime`, `b3-platform`, `b3-gpu-bridge`, `glam`, `bytemuck`.

**Spec:** `docs/superpowers/specs/2026-12-24-burnout3-rw-shim-design.md`

## Global Constraints

- **Zero OS-Specific APIs:** All rendering/input flows through `GpuBridge` and `PlatformBackend`.
- **Symbolic Binding Only:** Bind via `SymbolManifest` keys; unimplemented long-tail symbols remain `TrapStub`.
- **Guest-RAM Struct Fidelity:** `D3DDevice` (`m_pPush` / `m_pPushLimit`), `D3DResource` headers, and `RwRaster` / `RwDevice` tables live in `GuestMemory` at valid 32-bit VAs so inlined guest C/x86 field reads never fault.

## Review Focus

1. **Inlined `D3DDevice` pushbuffer pointer writes (`pDevice->m_pPush`):** Guest code in `0x00036ab7..0x0004444a` and `0x001dde23..0x001ebd4d` writes `0x000417fc` (`NV097_SET_BEGIN_END`) directly to `[pDevice + 0]` (`m_pPush`) and checks `m_pPushLimit` (`[pDevice + 4]`); if `m_pPush` is `0`, guest code faults before calling any D3D function (pinned in Task 3).
2. **`NV097` non-increasing (`0x4000_0000` bit) vs increasing method headers in pushbuffers:** Inline vertex data streams use non-increasing method headers `(0x4000_0000 | (count << 18) | NV097_INLINE_ARRAY)` whereas state packets increment `method + i*4` (pinned in Task 3).
3. **RenderWare Xbox Native Texture Dictionary (`0x0010` `rwID_TEXTURENATIVE`, platform ID `5`):** Burnout 3 `.rws` and `.txd` streams store pre-swizzled/DXT Xbox textures with mip chains inside `xbtexdic.c` native chunks; misparsing header stride or mip count shifts stream offsets and fails `RwStreamFindChunk` (pinned in Task 5).
4. **RenderWare `Im2D` screen-space coordinates & reciprocal W (`rhw = 1/w`):** `RwIm2DVertex` carries pixel-space `(x, y, z)` (`0..640`, `0..480`) rather than NDC `-1..+1`; `xb2drend` must convert `(x / width * 2 - 1, 1 - y / height * 2)` cleanly (pinned in Task 5).
5. **Xbox analog face buttons (`A, B, X, Y, Black, White` are `u8` `0..=255`, NOT bits in `wButtons`!):** On original Xbox `XINPUT_GAMEPAD`, `wButtons` holds only D-Pad, Start, Back, LThumb, RThumb; `bAnalogButtons[0..8]` holds `A/B/X/Y/Black/White/LTrigger/RTrigger`! Putting `A` (confirm menu!) in `wButtons` instead of `bAnalogButtons[0]` makes menus completely unresponsive (pinned in Task 1).

---

### Task 1: Xbox Gamepad (`b3-xbox-xpp`) & Stage-1 FMV Skip-Stub (`b3-xbox-xmv`)

**Files:**
- Create: `crates/b3-xbox-xpp/src/lib.rs`
- Create: `crates/b3-xbox-xmv/src/lib.rs`
- Modify: `crates/b3-xbox-xpp/Cargo.toml`, `crates/b3-xbox-xmv/Cargo.toml`

**Interfaces:**
- Consumes: `b3_runtime::*`, `b3_platform::{InputSource, GamepadState}`
- Produces:
  - `b3_xbox_xpp::register_all(table: &mut DispatchTable, input: Arc<dyn InputSource>)` covering the 10 `XPP` functions (`XInitDevices`, `XGetDevices`, `XGetDeviceChanges`, `XInputOpen`, `XInputClose`, `XInputGetState`, `XInputSetState`, `XInputGetCapabilities`, `XGetDeviceEnumerationStatus`, `XInputPoll`).
  - `b3_xbox_xmv::register_stage1_stubs(table: &mut DispatchTable)` covering the 6 `XMV` functions (`XMVDecoder_CreateDecoderForFile`, `XMVDecoder_CreateDecoderForPackets`, `XMVDecoder_GetVideoDescriptor`, `XMVDecoder_GetNextFrame`, `XMVDecoder_CloseDecoder`, `XMVDecoder_TerminatePlayback`) with `IntentionalStub` logging and clean `XMV_PLAYBACK_FINISHED` status so boot advances past `.xmv` movies.

- [ ] **Step 1: Write failing tests verifying `XGetDevices` reports port 0 connected (`0x0001`), `XInputGetState` writes monotonic `dwPacketNumber` + `bAnalogButtons[0] = 255` for `A`, and `XMVDecoder_GetNextFrame` signals clean end-of-playback**

```rust
#[test]
fn xinput_get_state_writes_xbox_analog_buttons_and_xmv_signals_eof() {
    // Poll XInputGetState into guest XINPUT_STATE struct (22 bytes);
    // assert bAnalogButtons[0] == 255 when A is pressed and dwPacketNumber increments on change.
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p b3-xbox-xpp -p b3-xbox-xmv`
Expected: FAIL.

- [ ] **Step 3: Implement `b3-xbox-xpp` (`#[repr(C, packed)] XInputStateGuest`) and `b3-xbox-xmv` Stage-1 skip decoder**

Allocate a valid dummy `XMVDecoder` struct in guest RAM (returning `640x480` descriptor from `GetVideoDescriptor` and setting `*pResult = 2` / playback-complete on `GetNextFrame` after 1 frame).

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p b3-xbox-xpp -p b3-xbox-xmv && cargo xtask check-portability`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/b3-xbox-xpp/ crates/b3-xbox-xmv/
git commit -m "feat(xpp,xmv): implement Xbox gamepad input HLE and Stage-1 XMV completion stubs"
```

---

### Task 2: Xbox `D3D8` Device, Guest Surfaces/Textures/Buffers & Render States (`b3-xbox-d3d8::device`, `resources`, `state`)

**Files:**
- Create: `crates/b3-xbox-d3d8/src/device.rs`, `crates/b3-xbox-d3d8/src/resources.rs`, `crates/b3-xbox-d3d8/src/state.rs`
- Modify: `crates/b3-xbox-d3d8/src/lib.rs`, `crates/b3-xbox-d3d8/Cargo.toml`

**Interfaces:**
- Consumes: `b3_runtime::*`, `b3_gpu_bridge::encoder::GpuBridge`, `b3_xbox_kernel::XboxKernelState`
- Produces (`b3_xbox_d3d8`):
  - `pub struct D3d8HleState` holding guest `p_device_va: u32`, 2 MiB guest pushbuffer ring (`push_base_va..push_limit_va`), `[u32; 192]` render states, `[[u32; 32]; 4]` texture-stage states, active render target / depth stencil, bound textures `[u32; 4]`, and locked resource ranges.
  - Core D3D8 functions: `Direct3D_CreateDevice`, `D3DDevice_GetBackBuffer`, `D3DDevice_GetDepthStencilSurface`, `D3DDevice_SetRenderTarget`, `D3DDevice_Clear`, `D3DDevice_Present`, `D3DDevice_Swap`, `D3DDevice_CreateTexture`, `D3DDevice_CreateVertexBuffer`, `D3DDevice_CreateIndexBuffer`, `D3DDevice_SetTexture`, `D3DDevice_SetStreamSource`, `D3DDevice_SetIndices`, `D3DDevice_SetRenderState_*`, `D3DDevice_SetTextureStageState_*`, `D3DDevice_SetTransform`, `D3DDevice_SetViewport`, `D3DDevice_SetScissors`, `D3DResource_AddRef`/`Release`, `D3DTexture_LockRect`/`UnlockRect`, `D3DVertexBuffer_Lock`/`Unlock`.

- [ ] **Step 1: Write failing tests creating the guest `D3DDevice` (verifying `[p_device_va]` holds valid `m_pPush < m_pPushLimit`), locking/filling a guest DXT1 `D3DTexture`, clearing color, and calling `Present` onto `HeadlessBackend`**

```rust
#[test]
fn d3d8_device_initializes_guest_pushbuffer_locks_textures_and_presents() {
    // Call Direct3D_CreateDevice -> verify D3D__pDevice global & m_pPush ring are non-null in GuestMemory;
    // Clear(0xFF102030) + Present -> verify HeadlessBackend recorded clear color and presented 1 frame.
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p b3-xbox-d3d8 device`
Expected: FAIL.

- [ ] **Step 3: Implement `D3d8HleState`, Xbox `D3DResource` 20-byte guest headers (`Common`, `Data`, `Lock`, `Format`, `Size`), state tables, and resource lock/unlock invalidation**

When `UnlockRect` is called on a guest texture, call `gpu_bridge.invalidate_guest_range(data_va, byte_len)` so dynamic UI/font textures re-upload cleanly.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p b3-xbox-d3d8 && cargo xtask check-portability`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/b3-xbox-d3d8/src/{lib.rs,device.rs,resources.rs,state.rs} crates/b3-xbox-d3d8/Cargo.toml
git commit -m "feat(xbox-d3d8): implement D3D8 device, guest resource headers, state tables, and Present"
```

---

### Task 3: Xbox `D3D8` Draw Calls, Shaders & `NV097` Pushbuffer Ring Consumer (`b3-xbox-d3d8::draw`, `pushbuffer`, `shaders`)

**Files:**
- Create: `crates/b3-xbox-d3d8/src/draw.rs`, `crates/b3-xbox-d3d8/src/pushbuffer.rs`, `crates/b3-xbox-d3d8/src/shaders.rs`
- Modify: `crates/b3-xbox-d3d8/src/lib.rs`

**Interfaces:**
- Consumes: `crate::D3d8HleState`, `b3_gpu_bridge::{encoder::GpuBridge, combiners::CombinerState, vsh11::translate_xbox_vsh11_to_wgsl}`
- Produces:
  - `pub fn consume_nv097_pushbuffer_words(words: &[u32], state: &mut D3d8HleState, bridge: &mut GpuBridge) -> Result<(), PushbufferError>`
  - `D3DDevice_BeginPush`, `D3DDevice_EndPush`, `D3DDevice_DrawVertices`, `D3DDevice_DrawIndexedVertices`, `D3DDevice_DrawVerticesUP`, `D3DDevice_DrawIndexedVerticesUP`, `D3DDevice_CreateVertexShader`, `D3DDevice_SetVertexShader`, `D3DDevice_SetVertexShaderConstant*`, `D3DDevice_CreatePixelShader` (`D3DPIXELSHADERDEF` NV097 combiner words), `D3DDevice_SetPixelShader`, `D3DDevice_SetPixelShaderConstant`.

- [ ] **Step 1: Write failing tests decoding an `NV097` pushbuffer stream (`0x000417fc` `SET_BEGIN_END(QUADS)` + non-increasing `0x4030_1818` `INLINE_ARRAY` 12 float words + `0x000417fc` `SET_BEGIN_END(END)`) into a `GpuBridge` draw on `HeadlessBackend`**

```rust
#[test]
fn parses_inline_nv097_begin_end_quad_pushbuffer_into_gpu_bridge_draw() {
    let mut pb = vec![0x0004_17FC, 8]; // NV097_SET_BEGIN_END = QUADS (8)
    pb.push(0x4000_0000 | (12 << 18) | 0x1818); // 4 vertices * 3 floats non-increasing INLINE_ARRAY
    pb.extend_from_slice(&[0u32; 12]);
    pb.extend_from_slice(&[0x0004_17FC, 0]); // END (0)
    // Consume pb and assert HeadlessBackend recorded 1 indexed triangle-list draw of 6 indices!
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p b3-xbox-d3d8 pushbuffer`
Expected: FAIL.

- [ ] **Step 3: Implement `consume_nv097_pushbuffer_words`, `BeginPush`/`EndPush` ring wrap-around, `Draw*Vertices*`, and vertex/pixel shader binding**

Also flush any pending guest pushbuffer delta (`guest_m_pPush > last_consumed_push_va`) automatically before every `Draw*`, `Clear`, `SetRenderTarget`, and `Present` call in case guest code wrote directly to `pDevice->m_pPush` without calling a non-inlined `EndPush`!

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p b3-xbox-d3d8 && cargo xtask check-portability`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/b3-xbox-d3d8/
git commit -m "feat(xbox-d3d8): add DrawVertices, vsh1.1/combiner shaders, and NV097 pushbuffer consumer"
```

---

### Task 4: RenderWare 3.6 Xbox Device System & RenderState Shims (`b3-rw-shim::driver_xbox` Core)

**Files:**
- Create: `crates/b3-rw-shim/src/driver_xbox/mod.rs`, `crates/b3-rw-shim/src/driver_xbox/xbdevice.rs`, `crates/b3-rw-shim/src/driver_xbox/xbrendst.rs`, `crates/b3-rw-shim/src/driver_xbox/osintf.rs`, `crates/b3-rw-shim/src/driver_xbox/xbmemory.rs`
- Modify: `crates/b3-rw-shim/src/lib.rs`, `crates/b3-rw-shim/Cargo.toml`

**Interfaces:**
- Consumes: `b3_runtime::*`, `b3_gpu_bridge::encoder::GpuBridge`
- Produces (`b3_rw_shim::driver_xbox`):
  - `RwDevice` guest-table builder populating `fpSystem`, `fpRenderStateSet`, `fpRenderStateGet`, `fpIm2DRenderLine`, `fpIm2DRenderTriangle`, `fpIm2DRenderPrimitive`, `fpIm2DRenderIndexedPrimitive`, and the 29 `RwStandardFunc` thunks (`rwDEVICESYSTEMSTANDARDS`).
  - Complete `RwRenderState` (`1..=30`: `TEXTURERASTER`, `TEXTUREADDRESS`, `TEXTUREFILTER`, `ZTESTENABLE`, `ZWRITEENABLE`, `SRCBLEND`, `DESTBLEND`, `VERTEXALPHAENABLE`, `FOGENABLE`, `FOGCOLOR`, `CULLMODE`, `ALPHATESTFUNCTION`, `ALPHATESTFUNCTIONREF`) translator onto `GpuBridge`.

- [ ] **Step 1: Write failing tests for `_rwXboxDeviceSystem` (`rwDEVICESYSTEMOPEN`, `rwDEVICESYSTEMSTANDARDS`, `rwDEVICESYSTEMGETNUMMODES`) and `RwRenderStateSet`/`Get` round-tripping all blend/depth/alpha/texture states**

```rust
#[test]
fn rw_xbox_device_populates_standard_table_and_roundtrips_render_states() {
    // Verify rwDEVICESYSTEMSTANDARDS writes synthetic thunk VAs into the 29-entry guest standards array
    // and setting rwRENDERSTATESRCBLEND(rwBLENDSRCALPHA=5) updates both GpuBridge state and RwRenderStateGet.
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p b3-rw-shim driver_xbox`
Expected: FAIL.

- [ ] **Step 3: Implement `xbdevice.rs`, `xbrendst.rs`, `osintf.rs`, and `xbmemory.rs`**

Ensure `zBufferNear = 0.0`, `zBufferFar = 1.0` in the guest `RwDevice` struct (at exact `RW36Active` offsets `0x04` and `0x08`) so portable `RwCamera` / `Im2D` depth scaling never collapses to zero!

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p b3-rw-shim && cargo xtask check-portability`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/b3-rw-shim/
git commit -m "feat(rw-shim): implement RW36 Xbox device open, standard callback table, and render states"
```

---

### Task 5: RW Xbox Rasters, Native `.txd` Streams & `Im2D` Screen-Space Renderer (`b3-rw-shim::driver_xbox` Rasters & 2D)

**Files:**
- Create: `crates/b3-rw-shim/src/driver_xbox/xbraster.rs`, `crates/b3-rw-shim/src/driver_xbox/xbtexdic.rs`, `crates/b3-rw-shim/src/driver_xbox/xbconvrt.rs`, `crates/b3-rw-shim/src/driver_xbox/xb2drend.rs`, `crates/b3-rw-shim/src/driver_xbox/xbsprite.rs`, `crates/b3-rw-shim/src/driver_xbox/xbcache.rs`
- Modify: `crates/b3-rw-shim/src/driver_xbox/mod.rs`

**Interfaces:**
- Consumes: `crate::driver_xbox::*`, `b3_gpu_bridge::{encoder::GpuBridge, texture::*}`, `b3_runtime::*`
- Produces:
  - Standard raster callbacks: `RasterCreate`, `RasterDestroy`, `RasterLock`, `RasterUnlock`, `RasterLockPalette`, `RasterUnlockPalette`, `RasterClear`, `RasterRender*`, `CameraClear`, `CameraBeginUpdate`, `CameraEndUpdate`, `RasterShowRaster`, `ImageToRaster`, `NativeTextureRead` (platform ID `5`), `NativeTextureGetSize`
  - `Im2D` renderer: `RwIm2DRenderPrimitive`, `RwIm2DRenderIndexedPrimitive`, `RwIm2DRenderLine`, `RwIm2DRenderTriangle` converting 28-byte Xbox `RwIm2DVertex { x, y, z, rhw, emissiveColor, u, v }` to `GpuBridge::submit_im2d`.

- [ ] **Step 1: Write failing tests parsing a binary `rwID_TEXTURENATIVE` (Xbox platform `5`, DXT1 `64x64` + 2 mip levels) chunk and rendering a textured `RwIm2D` UI quad (`0,0`..`640,480`) onto `HeadlessBackend`**

```rust
#[test]
fn reads_xbox_native_txd_chunk_and_renders_im2d_textured_menu_quad() {
    // Feed binary Xbox TextureNative stream -> verify guest RwTexture/RwRaster width=64, height=64;
    // call CameraBeginUpdate -> RwIm2DRenderPrimitive(TRISTRIP, 4 verts) -> CameraEndUpdate -> RasterShowRaster;
    // assert HeadlessBackend framebuffer center pixel matches expected decoded DXT1 texel!
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p b3-rw-shim xbraster`
Expected: FAIL.

- [ ] **Step 3: Implement `xbraster.rs`, `xbtexdic.rs`, `xbconvrt.rs`, `xb2drend.rs`, `xbsprite.rs`, and `xbcache.rs`**

Store Xbox raster extension metadata (format, swizzle flag, DXT code, guest pixel buffer VA, host `TextureId`) in a side-table keyed by raster guest VA *and* mirror width/height/depth/stride into the guest `RwRaster` struct fields so game macros (`RwRasterGetWidth`, `RwRasterGetStride`) read exact values.

- [ ] **Step 4: Run workspace tests (and run `cargo xtask next-trap` with ISO if present to verify menu bring-up progress)**

Run: `cargo test --workspace && cargo xtask check-portability`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/b3-rw-shim/
git commit -m "feat(rw-shim): implement Xbox rasters, native TXD stream reader, and Im2D menu renderer"
```

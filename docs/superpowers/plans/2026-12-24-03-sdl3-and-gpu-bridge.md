# Cross-Platform SDL3 Backend & GPU Bridge Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Implement the OS-agnostic `Sdl3Backend` (`SDL_GPU` + `naga` runtime MSL/SPIR-V shaders, `SDL_AudioStream`, `SDL_Gamepad`, `SDL_Window`) and `b3-gpu-bridge` translating Xbox Morton-swizzled/DXT textures, `NV097` register combiners, `vsh 1.1` vertex microcode, and primitive topologies (`QuadList`, `TriangleFan`) onto `PlatformBackend`.

**Architecture:** `b3-platform-sdl3` queries `SDL_GetGPUShaderFormats` at runtime—emitting MSL for Metal on macOS and SPIR-V for Vulkan on Linux in pure Rust via `naga` with zero `cfg(target_os)`. `b3-gpu-bridge` sits above `PlatformBackend` so both `b3-rw-shim` and `b3-xbox-d3d8` share one texture cache, shader synthesizer, and dynamic vertex/index ring encoder, testable headlessly without a GPU.

**Tech Stack:** Rust (`Edition 2024`), `sdl3` (`0.14+` / SDL `3.4+` with `gpu` feature), `naga` (`wgsl-in`, `msl-out`, `spv-out`), `glam`, `bytemuck`.

**Spec:** `docs/superpowers/specs/2026-12-24-burnout3-rw-shim-design.md`

## Global Constraints

- **Zero OS-Specific APIs:** No `#[cfg(target_os)]`, Metal/Vulkan/OpenGL headers, or OS audio/window crates. Query `SDL_GPU` shader format flags dynamically at runtime.
- **Headless / Dummy Driver Testability:** All `b3-platform-sdl3` tests run cleanly under `SDL_VIDEODRIVER=dummy SDL_AUDIODRIVER=dummy` (gracefully skipping only physical GPU swapchain acquisition when SDL reports no hardware GPU driver in headless CI), and all `b3-gpu-bridge` tests run deterministically against `HeadlessBackend`.

## Review Focus

1. **Both MSL and SPIR-V codegen validity from identical WGSL:** A WGSL shader synthesized for NV2A register combiners or `vsh 1.1` might pass `wgsl-in` validation yet fail `naga::back::msl` binding numbers on macOS or `naga::back::spv` capabilities on Linux; tests must compile *both* targets on every host (pinned in Task 1).
2. **Non-square Morton-swizzled Xbox textures (`width != height`, e.g. `256x64` HUD banners):** Naive interleaved Morton `x/y` bits corrupt rectangular textures once `x` or `y` exceeds `min(width, height)`—must switch to linear bit packing along the longer axis (pinned in Task 3).
3. **Xbox `D3DPT_QUADLIST` and `D3DPT_TRIANGLEFAN` topologies:** RenderWare `Im2D` UI sprites and Burnout 3 particles submit quads and fans, which neither Metal nor Vulkan (`SDL_GPU`) supports natively; `GpuBridge` must expand them into indexed `TriangleList` batches cleanly (pinned in Task 5).
4. **Xbox `vsh 1.1` paired MAC + ILU dual-issue instructions writing the same register or `a0.x` relative constant indexing `c[a0.x + offset]`:** Dual-issued vector + scalar ops read pre-instruction inputs before committing writes (pinned in Task 4).
5. **Audio underrun / sample-rate mismatch (`44.1 kHz` / `22.05 kHz` voices vs `48 kHz` host output):** `Sdl3AudioSink` must use `SDL_AudioStream` resampling cleanly without blocking the render thread (pinned in Task 2).

---

### Task 1: Pure-Rust `naga` WGSL → Runtime MSL / SPIR-V Compiler (`b3-platform-sdl3::shader_compiler`)

**Files:**
- Create: `crates/b3-platform-sdl3/src/shader_compiler.rs`
- Modify: `crates/b3-platform-sdl3/src/lib.rs`, `crates/b3-platform-sdl3/Cargo.toml`

**Interfaces:**
- Consumes: `b3_platform::gpu::{ShaderFormatCap, ShaderStage}`, `naga`
- Produces (`b3_platform_sdl3::shader_compiler`):
  - `pub enum CompiledShaderArtifact { SpirV(Vec<u32>), Msl { source: String, entry_point: String } }`
  - `pub struct NagaShaderCompiler` with `compile_wgsl(&mut self, wgsl: &str, stage: ShaderStage, entry: &str, target: ShaderFormatCap) -> Result<CompiledShaderArtifact, ShaderCompileError>` (content-hash cached).

- [ ] **Step 1: Write failing test compiling a textured + vertex-colored WGSL shader into BOTH `ShaderFormatCap::Msl` and `ShaderFormatCap::SpirV` on the same host**

```rust
#[test]
fn compiles_wgsl_to_both_msl_and_spirv_without_os_cfg() {
    let mut compiler = NagaShaderCompiler::new();
    let msl = compiler.compile_wgsl(TEST_WGSL, ShaderStage::Vertex, "vs_main", ShaderFormatCap::Msl).unwrap();
    let spv = compiler.compile_wgsl(TEST_WGSL, ShaderStage::Vertex, "vs_main", ShaderFormatCap::SpirV).unwrap();
    assert!(matches!(msl, CompiledShaderArtifact::Msl { source, .. } if source.contains("vertex")));
    assert!(matches!(spv, CompiledShaderArtifact::SpirV(words) if words[0] == 0x0723_0203));
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p b3-platform-sdl3 shader_compiler`
Expected: FAIL.

- [ ] **Step 3: Implement `NagaShaderCompiler` using `naga::front::wgsl`, `naga::valid::Validator`, `naga::back::msl`, and `naga::back::spv`**

Map uniform/texture/sampler resource bindings deterministically so `SDL_CreateGPUShader` `num_samplers` / `num_uniform_buffers` metadata matches the emitted MSL buffer/texture indices and SPIR-V descriptor sets.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p b3-platform-sdl3 shader_compiler && cargo xtask check-portability`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/b3-platform-sdl3/
git commit -m "feat(platform-sdl3): add pure-Rust naga WGSL to MSL/SPIR-V runtime shader compiler"
```

---

### Task 2: `Sdl3Backend` — `SDL_GPU`, `SDL_AudioStream`, `SDL_Gamepad` & Window Host (`b3-platform-sdl3`)

**Files:**
- Create: `crates/b3-platform-sdl3/src/gpu.rs`, `crates/b3-platform-sdl3/src/audio.rs`, `crates/b3-platform-sdl3/src/input.rs`, `crates/b3-platform-sdl3/src/window.rs`
- Modify: `crates/b3-platform-sdl3/src/lib.rs`, `crates/b3-platform-sdl3/Cargo.toml`

**Interfaces:**
- Consumes: `b3_platform::*`, `crate::shader_compiler::NagaShaderCompiler`, `sdl3`
- Produces (`b3_platform_sdl3`):
  - `pub struct Sdl3Config { pub title: String, pub width: u32, pub height: u32, pub vsync: bool }`
  - `pub struct Sdl3Backend` implementing `PlatformBackend` (`new(cfg: Sdl3Config) -> Result<Self, Sdl3BackendError>`)
  - Default keyboard-to-Xbox controller fallback mapping (WASD / Arrow steering & throttle, Space = Boost `B` / `A`, Shift = Drift/Brake, Enter = Start, Backspace = Back) merged with physical `SDL_Gamepad` state.

- [ ] **Step 1: Write failing test initializing SDL3 audio/video/events under dummy drivers, pushing stereo audio samples, and polling keyboard-mapped `GamepadState`**

```rust
#[test]
fn sdl3_audio_and_input_work_under_dummy_drivers() {
    // Set SDL_SetHint("SDL_VIDEODRIVER", "dummy") & SDL_SetHint("SDL_AUDIODRIVER", "dummy") via sdl3::hint;
    // verify Sdl3AudioSink accepts 1024 stereo f32 samples and Sdl3InputSource maps key state cleanly.
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p b3-platform-sdl3`
Expected: FAIL.

- [ ] **Step 3: Implement `Sdl3WindowHost`, `Sdl3GpuDevice`, `Sdl3AudioSink`, and `Sdl3InputSource`**

In `Sdl3GpuDevice`, request both `SPIRV` and `MSL` shader format flags in `SDL_CreateGPUDevice`, inspect `SDL_GetGPUShaderFormats` to choose `ShaderFormatCap`, manage GPU texture/buffer/pipeline tables by handle ID, and record upload + render passes per frame.

- [ ] **Step 4: Run tests to verify they pass**

Run: `SDL_VIDEODRIVER=dummy SDL_AUDIODRIVER=dummy cargo test -p b3-platform-sdl3 && cargo xtask check-portability`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/b3-platform-sdl3/
git commit -m "feat(platform-sdl3): implement cross-platform Sdl3Backend for GPU, audio, input, and windowing"
```

---

### Task 3: Xbox NV2A Texture Unswizzler & DXT / Paletted Format Decoder (`b3-gpu-bridge::texture`)

**Files:**
- Create: `crates/b3-gpu-bridge/src/texture.rs`
- Modify: `crates/b3-gpu-bridge/src/lib.rs`, `crates/b3-gpu-bridge/Cargo.toml`

**Interfaces:**
- Consumes: `bytemuck`
- Produces (`b3_gpu_bridge::texture`):
  - `pub enum XboxTexFormat { A8R8G8B8, X8R8G8B8, R5G6B5, A1R5G5B5, A4R4G4B4, P8, Dxt1, Dxt3, Dxt5, LinearA8R8G8B8, LinearR5G6B5, Yuy2 }`
  - `pub fn unswizzle_rect(src: &[u8], width: u32, height: u32, bytes_per_pixel: usize) -> Vec<u8>`
  - `pub fn decode_xbox_texture_to_rgba8(src: &[u8], width: u32, height: u32, fmt: XboxTexFormat, palette_bgra: Option<&[[u8; 4]; 256]>) -> Result<Vec<u8>, TexDecodeError>`

- [ ] **Step 1: Write failing tests for rectangular (`8x2` and `4x8`) NV2A Morton unswizzling, `P8` palette lookup, `A8R8G8B8` BGRA→RGBA channel swizzle, and DXT1/DXT5 block decoding**

```rust
#[test]
fn unswizzles_non_square_xbox_textures_and_decodes_dxt1_and_p8() {
    // Construct an 8x2 4-bpp swizzled grid with distinct texel IDs (x + y*8);
    // verify unswizzle_rect recovers exact row-major linear order without out-of-bounds or axis transpose.
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p b3-gpu-bridge texture`
Expected: FAIL.

- [ ] **Step 3: Implement `unswizzle_rect` (generalized non-square NV2A Morton mask stepping) and `decode_xbox_texture_to_rgba8`**

Compute `mask_x` and `mask_y` bit masks interleaving bits up to `min(width, height)` and placing higher bits sequentially for the longer dimension (matching NV2A hardware swizzling). Decode DXT1/DXT3/DXT5 4x4 blocks to RGBA8 (or pass compressed blocks straight through when `GpuDevice` advertises `Bc1..3` support).

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p b3-gpu-bridge texture`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/b3-gpu-bridge/
git commit -m "feat(gpu-bridge): implement rectangular NV2A Morton unswizzler and DXT/P8 texture decoders"
```

---

### Task 4: Xbox `NV097` Register Combiners & `vsh 1.1` Vertex Microcode → WGSL Translators (`b3-gpu-bridge::shaders`)

**Files:**
- Create: `crates/b3-gpu-bridge/src/combiners.rs`, `crates/b3-gpu-bridge/src/vsh11.rs`, `crates/b3-gpu-bridge/src/fixed_func.rs`
- Modify: `crates/b3-gpu-bridge/src/lib.rs`

**Interfaces:**
- Consumes: `naga` (for WGSL validation in tests), `glam`
- Produces (`b3_gpu_bridge`):
  - `pub struct CombinerState` (8 general combiner stages `icw`/`ocw` + final combiner `A*B + (1-A)*C + D` + alpha test + fog) → `pub fn build_fragment_wgsl(state: &CombinerState) -> String`
  - `pub struct FixedFuncVertexKey` (pre-transformed `XYZRHW` 2D vs 3D world-view-proj, vertex color, 0–4 UV sets, directional/point lighting, fog) → `pub fn build_fixed_vertex_wgsl(key: &FixedFuncVertexKey) -> String`
  - `pub fn translate_xbox_vsh11_to_wgsl(insns: &[[u32; 4]]) -> Result<String, VshTranslateError>`

- [ ] **Step 1: Write failing tests validating generated WGSL via `naga::front::wgsl::parse_str` (and MSL/SPIR-V) for fixed-function 2D/3D, 2-stage NV097 combiner, and a dual-issue `vsh 1.1` (`dp4` + `rsq` + `c[a0.x + 4]`) program**

```rust
#[test]
fn translates_vsh11_dual_issue_and_nv097_combiners_to_valid_naga_wgsl() {
    let wgsl_vs = translate_xbox_vsh11_to_wgsl(&SAMPLE_CAR_VSH11).unwrap();
    let module = naga::front::wgsl::parse_str(&wgsl_vs).unwrap();
    naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::empty())
        .validate(&module)
        .unwrap();
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p b3-gpu-bridge shaders`
Expected: FAIL.

- [ ] **Step 3: Implement `build_fixed_vertex_wgsl`, `build_fragment_wgsl`, and `translate_xbox_vsh11_to_wgsl`**

In `translate_xbox_vsh11_to_wgsl`, decode each 128-bit Xbox vertex shader slot (`ilu`, `mac`, `const_idx`, `v_reg`, `a/b/c` swizzled/negated inputs, output mux), evaluate MAC and ILU into temporaries `mac_out` / `ilu_out` *before* writing destination registers `r0..r12` / `oPos` / `oD0..1` / `oT0..3` / `a0x` to preserve hardware dual-issue semantics.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p b3-gpu-bridge && cargo xtask check-portability`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/b3-gpu-bridge/
git commit -m "feat(gpu-bridge): add NV097 register combiner, fixed-function, and Xbox vsh 1.1 WGSL translators"
```

---

### Task 5: Stateful `GpuBridge` Draw Encoder & Topology Converter (`b3-gpu-bridge::encoder`)

**Files:**
- Create: `crates/b3-gpu-bridge/src/encoder.rs`
- Modify: `crates/b3-gpu-bridge/src/lib.rs`

**Interfaces:**
- Consumes: `b3_platform::{PlatformBackend, gpu::*}`, `crate::{texture::*, combiners::*, vsh11::*, fixed_func::*}`
- Produces (`b3_gpu_bridge::encoder`):
  - `pub enum XboxPrimitiveType { PointList, LineList, LineLoop, LineStrip, TriangleList, TriangleStrip, TriangleFan, QuadList, QuadStrip }`
  - `pub fn convert_topology_to_triangles(prim: XboxPrimitiveType, indices: Option<&[u16]>, vertex_count: u32) -> (PrimitiveTopology, Vec<u32>)`
  - `pub struct GpuBridge` managing guest-texture hash caching (`upload_or_get_guest_texture`), pipeline state caching, dynamic per-frame vertex/index staging buffers, `submit_im2d`, `submit_3d_batch`, `clear`, and `present`.

- [ ] **Step 1: Write failing tests for `QuadList` (`4 -> 6` indices) and `TriangleFan` (`5 -> 9` indices) expansion and end-to-end `GpuBridge` draw submission onto `HeadlessBackend`**

```rust
#[test]
fn expands_quads_and_fans_and_submits_cached_pipeline_draws_to_headless() {
    let (_, quad_idx) = convert_topology_to_triangles(XboxPrimitiveType::QuadList, None, 8);
    assert_eq!(quad_idx, vec![0, 1, 2, 0, 2, 3, 4, 5, 6, 4, 6, 7]);

    let (_, fan_idx) = convert_topology_to_triangles(XboxPrimitiveType::TriangleFan, None, 5);
    assert_eq!(fan_idx, vec![0, 1, 2, 0, 2, 3, 0, 3, 4]);
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p b3-gpu-bridge encoder`
Expected: FAIL.

- [ ] **Step 3: Implement `convert_topology_to_triangles` and `GpuBridge`**

Cache compiled shader/pipeline IDs by `(VertexShaderHash, FragmentShaderHash, RenderStateKey, VertexLayoutKey)` and cache guest textures by `(guest_va, byte_len, fnv1a_64_sample_or_full_hash)` with explicit `invalidate_guest_range(va, len)` when a raster/surface is unlocked.

- [ ] **Step 4: Run tests across workspace**

Run: `cargo test --workspace && cargo xtask check-portability`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/b3-gpu-bridge/
git commit -m "feat(gpu-bridge): add GpuBridge draw encoder, guest texture cache, and quad/fan topology expansion"
```

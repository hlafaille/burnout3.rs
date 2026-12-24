# RenderWare Xbox PowerPipe 3D Nodes, DSound Mixer & 3D Gameplay Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Implement RenderWare 3.6's four Xbox PowerPipe 3D `.csl` render nodes (`ImmInstance.csl`, `XboxSubmitNoLight.csl`, `XboxAtomicAllInOne.csl`, `XboxWorldSectorAllInOne.csl` + lighting/native serialization) and `b3-xbox-dsound` (48 entry points + Xbox ADPCM / `.xwb` 64-voice mixer) to reach playable 3D tracks, vehicles, crash physics, and audio on macOS and Linux.

**Architecture:** Tasks 1–3 implement disjoint files under `crates/b3-rw-shim/src/pipe_xbox/` decoding Xbox-instanced `RpAtomic` vehicle meshes and `RpWorldSector` track geometry onto `GpuBridge`. Tasks 4–5 implement `crates/b3-xbox-dsound/` in parallel onto `PlatformBackend::AudioSink`, followed by runtime trap-frontier closure in `bins/burnout3`.

**Tech Stack:** Rust (`Edition 2024`), `b3-runtime`, `b3-gpu-bridge`, `b3-platform`, `glam`, `bytemuck`.

**Spec:** `docs/superpowers/specs/2026-12-24-burnout3-rw-shim-design.md`

## Global Constraints

- **Zero OS-Specific APIs:** All 3D draws submit via `GpuBridge`; all audio pushes stereo `f32` frames via `PlatformBackend::AudioSink`.
- **No Silent Stubs:** Unhandled PowerPipe / DSound extensions trap with full `TrapReport` diagnostics.
- **Parallel File Ownership:** Tasks 1, 2, 3, and 4 touch non-overlapping files and run concurrently.

## Review Focus

1. **Xbox packed vertex normals (`D3DVSDT_NORMPACKED3` / `11-11-10` signed bitfield):** Xbox native `RpGeometry` and `RpWorldSector` pack 3D vertex normals into a single 32-bit signed integer (`x: 11 bits, y: 11 bits, z: 10 bits`); treating normals as `3x f32` misaligns vertex strides by 8 bytes and scrambles car/track meshes (pinned in Task 2).
2. **Pre-instanced Xbox native geometry (`rpGEOMETRYNATIVE` = `0x0100_0000`):** Burnout 3 `.rws` vehicle and track files store *pre-instanced* Xbox vertex/index buffers with zero CPU `xyz` float arrays (`geom->morphTarget[0].verts == NULL`)! PowerPipe nodes must read the native Xbox `RxXboxInstanceData` header directly rather than dereferencing `morphTarget->verts` (pinned in Tasks 2 & 3).
3. **Xbox IMA ADPCM 36-byte block framing (4-byte header per channel, 8-sample 32-bit nibble words):** Xbox ADPCM interleaves left/right 4-byte (`predictor: i16, step_index: u8, reserved: u8`) headers followed by eight 32-bit words per channel (`64` samples/block), differing from standard WAV 4-byte-interleaved IMA ADPCM (pinned in Task 4).
4. **`DirectSound` millibel attenuation (`DSBVOLUME_MIN = -10000` to `0` dB*100):** Passing raw negative `lVolume` (e.g. `-1200` = `-12 dB`) linearly instead of `10.0_f32.powf(vol as f32 / 2000.0)` inverts phase or mutes engine/crash SFX (pinned in Task 4).
5. **`IDirectSoundStream` packet completion callbacks (`LPFNXMEDIAOBJECTCALLBACK`):** Burnout 3's EA Trax music and engine-loop streamer waits on packet status (`XMEDIAPACKET_STATUS_COMPLETED`) or invokes guest completion callbacks via `DirectSoundDoWork`; never retiring submitted packets stalls audio streaming threads (pinned in Task 5).

---

### Task 1: Immediate 3D Pipeline (`ImmInstance.csl`, `XboxSubmitNoLight.csl`, `im3dpipe`) (`b3-rw-shim::pipe_xbox::im3d`)

**Files:**
- Create: `crates/b3-rw-shim/src/pipe_xbox/mod.rs`, `crates/b3-rw-shim/src/pipe_xbox/im3d.rs`, `crates/b3-rw-shim/src/pipe_xbox/vtxfmt.rs`
- Modify: `crates/b3-rw-shim/src/lib.rs`

**Interfaces:**
- Consumes: `b3_runtime::*`, `b3_gpu_bridge::encoder::{GpuBridge, XboxPrimitiveType}`
- Produces (`b3_rw_shim::pipe_xbox::im3d`):
  - `ImmInstance.csl` (`nodeBody`) and `XboxSubmitNoLight.csl` (`nodeBody`) handlers registered against `SymbolManifest` keys `"rw::pipe_xbox::ImmInstance::node_body"` and `"rw::pipe_xbox::XboxSubmitNoLight::node_body"`.
  - Vertex format decoder (`vtxfmt.rs`) unpacking 36-byte Xbox `RwIm3DVertex { objVertex: [f32; 3], objNormal: [f32; 3], color: u32, u: f32, v: f32 }` and packed Xbox stream descriptors.

- [ ] **Step 1: Write failing test transforming & submitting a 3D `RwIm3D` triangle batch with a guest model-view-projection `RwMatrix` onto `HeadlessBackend`**

```rust
#[test]
fn im3d_submit_no_light_transforms_vertices_and_records_3d_draw() {
    // Populate guest RxPacket / Im3D pool with 3 RwIm3DVertex items + LTM matrix;
    // invoke ImmInstance + XboxSubmitNoLight node bodies and assert HeadlessBackend recorded 1 3D draw.
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p b3-rw-shim im3d`
Expected: FAIL.

- [ ] **Step 3: Implement `vtxfmt.rs` and `im3d.rs` (`ImmInstance` + `XboxSubmitNoLight` node bodies)**

Read active camera view/projection matrices from `RWSRCGLOBAL(curCamera)`, combine with the packet's optional `RwMatrix` object-to-world transform, and submit unlit vertex-colored/textured primitives through `GpuBridge::submit_3d_batch`.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p b3-rw-shim im3d && cargo xtask check-portability`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/b3-rw-shim/src/{lib.rs,pipe_xbox/mod.rs,pipe_xbox/im3d.rs,pipe_xbox/vtxfmt.rs}
git commit -m "feat(rw-shim): implement Xbox Im3D ImmInstance and XboxSubmitNoLight PowerPipe nodes"
```

---

### Task 2: `XboxAtomicAllInOne.csl`, `11-11-10` Packed Normals, Xbox Lights & Car Reflections (`b3-rw-shim::pipe_xbox::atomic`)

**Files:**
- Create: `crates/b3-rw-shim/src/pipe_xbox/atomic_all_in_one.rs`, `crates/b3-rw-shim/src/pipe_xbox/lights.rs`, `crates/b3-rw-shim/src/pipe_xbox/pixelshader.rs`

**Interfaces:**
- Consumes: `b3_runtime::*`, `b3_gpu_bridge::encoder::GpuBridge`, `crate::pipe_xbox::vtxfmt::*`
- Produces:
  - `pub fn unpack_xbox_normpacked3(packed: u32) -> [f32; 3]`
  - `"rw::pipe_xbox::XboxAtomicAllInOne::node_body"` handler decoding native-instanced (`rpGEOMETRYNATIVE`) and non-native `RpAtomic` -> `RpGeometry` -> `RpMeshHeader` + per-mesh `RpMaterial` (base texture, surface props, Criterion envmap/specular material extension), accumulating `RpLight` ambient/directional lights from the owning `RpWorld`, and submitting draws to `GpuBridge`.

- [ ] **Step 1: Write failing tests for `unpack_xbox_normpacked3` signed `11-11-10` boundary values (`+1.0`, `-1.0`, `0.0`) and `XboxAtomicAllInOne` rendering a pre-instanced (`rpGEOMETRYNATIVE`, `verts == NULL`) two-material vehicle mesh**

```rust
#[test]
fn unpacks_11_11_10_normals_and_renders_native_instanced_atomic_meshes() {
    let n = unpack_xbox_normpacked3((1023u32) | (0 << 11) | (0 << 22)); // +X normal
    assert!((n[0] - 1.0).abs() < 0.002 && n[1].abs() < 0.002 && n[2].abs() < 0.004);
    // Also verify native RpAtomic with 2 RpMesh sub-batches submits 2 material draws onto HeadlessBackend.
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p b3-rw-shim atomic_all_in_one`
Expected: FAIL.

- [ ] **Step 3: Implement `unpack_xbox_normpacked3`, `lights.rs`, `pixelshader.rs`, and `atomic_all_in_one.rs`**

Fetch the atomic's `RwFrame` LTM matrix (`RwFrameGetLTM`), extract active directional/ambient `RpLight`s, bind each submesh's `RpMaterial` texture + alpha/specular combiner state (`pixelshader.rs`), and submit indexed strips/lists via `GpuBridge`.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p b3-rw-shim atomic_all_in_one && cargo xtask check-portability`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/b3-rw-shim/src/pipe_xbox/{atomic_all_in_one.rs,lights.rs,pixelshader.rs}
git commit -m "feat(rw-shim): implement XboxAtomicAllInOne PowerPipe node, 11-11-10 normals, and RpLight"
```

---

### Task 3: `XboxWorldSectorAllInOne.csl` & Native World Sector Stream Deserialization (`b3-rw-shim::pipe_xbox::world_sector`)

**Files:**
- Create: `crates/b3-rw-shim/src/pipe_xbox/world_sector_all_in_one.rs`, `crates/b3-rw-shim/src/pipe_xbox/native_world.rs`
- Modify: `crates/b3-rw-shim/src/pipe_xbox/mod.rs`

**Interfaces:**
- Consumes: `b3_runtime::*`, `b3_gpu_bridge::encoder::GpuBridge`, `crate::pipe_xbox::{vtxfmt::*, lights::*, pixelshader::*}`
- Produces:
  - `"rw::pipe_xbox::XboxWorldSectorAllInOne::node_body"` + `wrldpipe` / `native.c` Xbox `RpWorldSector` native platform (`5`) binary chunk deserialization and static track sector submission (dual-UV lightmaps + prelit vertex colors + multi-material submeshes).

- [ ] **Step 1: Write failing test rendering a native-serialized Xbox `RpWorldSector` with base texture + UV1 lightmap onto `HeadlessBackend`**

```rust
#[test]
fn renders_native_xbox_world_sector_with_dual_uv_lightmap() {
    // Construct guest RpWorldSector + Xbox native resEntry header with 2 UV sets;
    // invoke XboxWorldSectorAllInOne nodeBody -> assert HeadlessBackend recorded multi-tex draw.
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p b3-rw-shim world_sector`
Expected: FAIL.

- [ ] **Step 3: Implement `native_world.rs`, `world_sector_all_in_one.rs`, and `b3_rw_shim::pipe_xbox::register_all`**

Support identity world matrix (world sectors are already in world space), dual-texture lightmap combiner setup when `sector` carries lightmap UVs, and vertex-alpha road reflection/skidmark blending.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p b3-rw-shim && cargo xtask check-portability`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/b3-rw-shim/src/pipe_xbox/
git commit -m "feat(rw-shim): implement XboxWorldSectorAllInOne PowerPipe node and native sector reader"
```

---

### Task 4: Xbox IMA ADPCM Decoder, `.xwb` WaveBank Reader & 64-Voice Audio Mixer (`b3-xbox-dsound::mixer`)

**Files:**
- Create: `crates/b3-xbox-dsound/src/adpcm.rs`, `crates/b3-xbox-dsound/src/xwb.rs`, `crates/b3-xbox-dsound/src/mixer.rs`
- Modify: `crates/b3-xbox-dsound/src/lib.rs`, `crates/b3-xbox-dsound/Cargo.toml`

**Interfaces:**
- Consumes: `bytemuck`
- Produces (`b3_xbox_dsound`):
  - `pub fn decode_xbox_adpcm_block(block: &[u8], channels: usize, out_interleaved_i16: &mut Vec<i16>) -> Result<(), AdpcmError>` (`36 * channels` bytes → `65` PCM frames per block)
  - `pub fn db_hundredths_to_gain(millibels: i32) -> f32` (`-10_000 => 0.0`, `0 => 1.0`, `-600 => ~0.501`)
  - `pub struct XwbBank` (`parse_header`) & `pub struct AudioMixer` mixing up to 64 active PCM16 / Xbox-ADPCM voices (with pitch ratio `freq / 48_000.0` linear interpolation, loop regions, headroom, and stereo mixbin gains) into `48_000 Hz` stereo `f32`.

- [ ] **Step 1: Write failing tests for stereo 72-byte Xbox IMA ADPCM block decoding (`65` stereo frames), millibel dB conversion (`0 -> 1.0`, `-600 -> ~0.5012`, `-10000 -> 0.0`), and pitched voice mixing**

```rust
#[test]
fn decodes_xbox_adpcm_blocks_converts_millibels_and_mixes_looping_voices() {
    assert!((db_hundredths_to_gain(0) - 1.0).abs() < 1e-6);
    assert!((db_hundredths_to_gain(-600) - 0.501187).abs() < 1e-4);
    assert_eq!(db_hundredths_to_gain(-10_000), 0.0);

    let mut pcm = Vec::new();
    decode_xbox_adpcm_block(&[0u8; 72], 2, &mut pcm).unwrap();
    assert_eq!(pcm.len(), 65 * 2);
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p b3-xbox-dsound`
Expected: FAIL.

- [ ] **Step 3: Implement `adpcm.rs`, `xwb.rs`, and `mixer.rs`**

Clamp IMA step index to `0..=88` and predictor to `i16::MIN..=i16::MAX` on every nibble; decode the initial predictor sample from the 4-byte channel header plus the 64 nibble-deltas from the eight 32-bit words (`1 + 64 = 65` samples/block).

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p b3-xbox-dsound && cargo xtask check-portability`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/b3-xbox-dsound/
git commit -m "feat(xbox-dsound): implement Xbox IMA ADPCM decoder, XWB parser, and 64-voice mixer"
```

---

### Task 5: Xbox `DSOUND` 48 Entry Points, Packet Callbacks & 3D Gameplay Integration (`b3-xbox-dsound`, `bins/burnout3`)

**Files:**
- Create: `crates/b3-xbox-dsound/src/device.rs`, `crates/b3-xbox-dsound/src/buffer.rs`, `crates/b3-xbox-dsound/src/stream.rs`
- Modify: `crates/b3-xbox-dsound/src/lib.rs`, `bins/burnout3/src/boot.rs`, `bins/burnout3/Cargo.toml`

**Interfaces:**
- Consumes: `crate::mixer::AudioMixer`, `b3_platform::AudioSink`, `b3_runtime::*`
- Produces:
  - `b3_xbox_dsound::register_all(table: &mut DispatchTable, sink: Arc<dyn AudioSink>)` implementing `DirectSoundCreate`, `DirectSoundDoWork`, `IDirectSound_*` (`CreateSoundBuffer`, `CreateSoundStream`, `SetListener*`, `CommitDeferredSettings`, `GetTime`), `IDirectSoundBuffer_*` (`SetBufferData`, `SetPlayRegion`, `Lock`, `Play`, `Stop`, `GetStatus`, `SetCurrentPosition`, `SetFrequency`, `SetVolume`, `SetHeadroom`, `SetMixBins`), and `IDirectSoundStream_*` (`Process`, `Flush`, `Discontinuity`, `GetInfo`, `GetStatus` + packet completion writeback & optional guest callback via `dispatch.call_guest`).

- [ ] **Step 1: Write failing test submitting two `XMEDIAPACKET` ADPCM packets to `IDirectSoundStream_Process`, running `DirectSoundDoWork`, and verifying `HeadlessBackend` captured non-empty audio AND `*pdwStatus == XMEDIAPACKET_STATUS_COMPLETED` (`0`) with guest callback invoked**

```rust
#[test]
fn dsound_stream_processes_packets_pushes_audio_and_fires_guest_completion_callback() {
    // Submit XMEDIAPACKET -> advance DirectSoundDoWork -> assert packet status written to guest RAM == 0
    // and guest callback counter incremented!
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p b3-xbox-dsound stream`
Expected: FAIL.

- [ ] **Step 3: Implement `device.rs`, `buffer.rs`, `stream.rs`, and wire `b3-xbox-d3d8` + `b3-xbox-xpp` + `b3-xbox-xmv` + `b3-xbox-dsound` + `b3-rw-shim` into `bins/burnout3/src/boot.rs`**

Pump `DirectSoundDoWork` / mixer quantum once per frame (or on a 5 ms audio tick) and invoke packet completion callbacks on the calling guest thread inside `DirectSoundDoWork` (matching retail Xbox XDK threading expectations!).

- [ ] **Step 4: Run full workspace test suite and portability gate**

Run: `cargo test --workspace && cargo xtask check-portability`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/b3-xbox-dsound/ bins/burnout3/
git commit -m "feat(xbox-dsound,burnout3): wire 48 DSound entry points, RW PowerPipe 3D nodes, and full runtime"
```

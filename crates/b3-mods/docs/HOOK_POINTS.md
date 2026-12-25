# Verified Hook Points (No Hooks Wired Yet)

Inventory of existing modules, structs, functions, and verified guest VAs across the workspace where future `b3-mods` hooks can attach cleanly.

> **Important:** None of these files have been modified by the `b3-mods` bootstrap.

---

## 1. `b3-xiso` — Virtual File System Overlay

- File: `crates/b3-xiso/src/vfs.rs`
- Struct: `VirtualFileSystem`
- Existing mounts:
  - `d_drive: Option<ReadOnlySource>` (read-only ISO or directory)
  - `t_drive: Option<PathBuf>` (writable scratch)
  - `u_drive: Option<PathBuf>` (writable savegame partition)
  - `z_drive: Option<PathBuf>` (writable utility drive)
- Existing helper: `normalize_xbox_path(raw: &str) -> Option<(char, String)>`
  - Already handles `\??\`, `\Device\CdRom0\`, `<drive>:\`, forward/backslashes, and lowercasing.
- Exact methods to layer overlays in front of `d_drive`:
  - `exists(&self, xbox_path: &str) -> bool`
  - `file_size(&self, xbox_path: &str) -> Option<u64>`
  - `is_dir(&self, xbox_path: &str) -> bool`
  - `read_range(&self, xbox_path: &str, offset: u64, buf: &mut [u8]) -> Result<usize, XisoError>`
  - `read_all(&self, xbox_path: &str) -> Result<Vec<u8>, XisoError>`
  - `list_dir(&self, xbox_path: &str) -> Result<Vec<XisoEntry>, XisoError>`
- **Why this is the highest-leverage first hook:** zero game-code reverse engineering required. Any file read via `NtCreateFile` / `NtReadFile` (`crates/b3-xbox-kernel/src/io_vfs.rs`) or RenderWare `bafsys` / `bastream` flows through `VirtualFileSystem`.

---

## 2. `b3-runtime` — Function Interception & Symbol Dispatch

- File: `crates/b3-runtime/src/dispatch.rs`
- Struct: `DispatchTable`
- Key APIs:
  - `register_recompiled(&mut self, va: u32, f: GuestFn)`
  - `register_native_symbol(&mut self, key: impl Into<String>, f: Arc<NativeShimFn>)`
  - `register_native_va(&mut self, va: u32, key: impl Into<String>, f: Arc<NativeShimFn>)`
  - `bind_va_to_symbol(&mut self, va: u32, key: &str) -> bool`
  - `bind_manifest(&mut self, manifest: &SymbolManifest)`
  - `call(&self, ctx: &mut CpuContext, mem: &GuestMemory, target_va: u32) -> Result<(), ExecTrap>`
  - `call_guest(&self, ctx: &mut CpuContext, mem: &GuestMemory, abi: Abi, target_va: u32, args: &[u32]) -> Result<u32, ExecTrap>`
- **Performance rule:** do **not** put `b3-mods` logic inside `b3-runtime`. Wrap individual target VAs/symbols during startup in `bins/burnout3/src/boot.rs` (after `bind_manifest` and `register_lifted`) so untouched functions stay at full native speed.
- **Hot-path note:** `DispatchTable::call` already maintains a thread-local 20-entry `CALL_RING` for trap backtraces. Keep any future pre/post hook strictly opt-in per VA.

---

## 3. `bins/burnout3` — Host Lifecycle & Main Loop

- File: `bins/burnout3/src/boot.rs`
- Entry point: `run_xbe_image(xbe, vfs, manifest, cfg, register_lifted)`
- Clean lifecycle seams already present:
  - **Before `register_lifted(&mut dispatch)`:** load `ModRegistry`, attach VFS overlays, register any mod-provided native hooks.
  - **Inside the non-headless main loop** (lines ~356–370): currently polls `window_mut().poll_events()`, mixes 768 audio frames via `dsound_state.lock().unwrap().mix_frames(768)`, and sleeps 16 ms. Good seam for future hot-reload file watcher ticks and low-priority script housekeeping.
  - **On `D3DDevice_Swap` (`0x00351090`):** best seam for deterministic per-frame `ScriptEvent::Frame { frame_index, dt_seconds }`.

---

## 4. `b3-rw-shim` — RenderWare 3.6 Asset & Rendering Seams

Total current size: ~14k lines across `plcore`, `core`, `world`, `driver_xbox`, `pipe_core`, `pipe_xbox`.

| Subsystem | Module / File | Key Types & Functions | Future Mod Use |
| --- | --- | --- | --- |
| Binary streams | `plcore/bastream.rs` | `RwStreamType`, `RwStreamState`, `rw_stream_open`, `rw_stream_read`, `rw_stream_skip` | Intercept RW stream reads / inject custom chunks |
| Plugin extensions | `plcore/batkbin.rs`, `plcore/batkreg.rs` | `register_plugin_stream`, `read_data_chunks`, `RwPluginRegistry` | Attach mod-defined RW extension chunks |
| Textures / TXD | `driver_xbox/xbtexdic.rs` | `ParsedXboxTexture`, `read_xbox_native_texture`, `build_xbox_native_texture_chunk`, `d3dformat_to_xbox_tex_format` | Texture dump, hot-reload, high-res PNG/DDS override |
| 2D / HUD | `driver_xbox/xb2drend.rs` | `RwIm2DVertex`, `render_im2d_primitive`, `render_im2d_indexed_primitive` | Custom Lua HUD overlays, speedometers, debug graphs |
| Device / states | `driver_xbox/mod.rs` | `RwDriverState`, `register_core`, `render_states[32]` | Inspect/override RW render states, resolution/aspect |
| Clumps / frames | `world/baclump.rs` | `RpClump`, `RpAtomic`, `RwFrameRecord`, `parse_clump_bytes` | Car/prop model inspection & replacement |
| Geometry | `world/bageomet.rs` | `RpGeometry`, `RpGeometryHeader` | Custom mesh injection / LOD tweaks |
| Materials / lights | `world/bamateri.rs`, `world/balight.rs` | `RpMaterial`, `RpMatList`, `RpLight` | Material tinting, custom lighting |
| Worlds | `world/baworld.rs` | `RpWorld`, `WorldState` | Custom world/sector loading |
| Xbox pipelines | `pipe_xbox/mod.rs` | `PipeXboxContext` (`bridge`, `gpu`, `view_proj`, `default_state`) | Camera/FOV override, custom post/shader hooks |
| Pipeline nodes | `pipe_xbox/im3d.rs`, `atomic_all_in_one.rs`, `world_sector_all_in_one.rs` | `register`, `IM3D_VERTEX_WGSL`, `IM3D_FRAGMENT_WGSL` | Custom 3D debug draw, custom shader substitution |

---

## 5. `b3-gpu-bridge` — Textures & WGSL Shaders

- File: `crates/b3-gpu-bridge/src/lib.rs`
- Key exports:
  - `GpuBridge`, `GuestTextureKey`, `RenderStateKey`, `Im2dVertex`, `XboxPrimitiveType`
  - `XboxTexFormat`, `decode_xbox_texture_to_rgba8`, `swizzle_rect`, `unswizzle_rect`
  - `CombinerState`, `build_fragment_wgsl`
  - `FixedFuncVertexKey`, `build_fixed_vertex_wgsl`
  - `translate_xbox_vsh11_to_wgsl`
- Future mod use:
  - Substitute decoded RGBA8 textures keyed by `GuestTextureKey` (or content hash) for HD texture packs without changing Xbox guest RAM sizes.
  - Inject custom WGSL shaders for effects/materials while staying 100% portable via `naga` (MSL/SPIR-V).

---

## 6. `b3-xbox-dsound` — Audio Mixing & WaveBanks

- File: `crates/b3-xbox-dsound/src/lib.rs`
- Key exports: `DSoundHleState`, `AudioMixer` (`MAX_VOICES`), `XwbBank`, `parse_xwb_header`, `decode_xbox_adpcm_stream`
- Verified retail audio VAs (from `docs/RE_NOTES.md`):
  - `0x002F7432` — `DirectSoundCreate`
  - `0x002F7479` — `DirectSoundCreateStream` (44.1 kHz, 2ch, 16-bit PCM)
  - `0x002F6750` — `IDirectSoundBuffer_SetBufferData`
  - `0x002F6734` — `IDirectSoundBuffer_SetFormat`
  - `0x002F5674` — `IDirectSoundBuffer_Play`
  - `0x002F56B0` — `IDirectSoundBuffer_StopEx`
  - `0x001CEB10` — `audio_stream_pump_001ceb10` (streams `D:\tracks\_EATrax1.xwb` & `D:\ovid\movie.xwb`)
- Future mod use: custom SFX/engine note overrides, custom soundtrack playback mixed directly into `AudioMixer` as PCM/f32 without needing Xbox IMA ADPCM encoding.

---

## 7. `b3-xbox-xpp` — Controller Input

- File: `crates/b3-xbox-xpp/src/lib.rs`
- Structs: `XInputGamepadGuest` (18 bytes), `XInputStateGuest` (22 bytes)
- Verified retail VAs (from `docs/RE_NOTES.md`):
  - `0x00363C24` — `XInputOpen`
  - `0x00363C86` — `XInputGetState`
  - `0x00363CF9` — `XInputSetState`
  - `0x00363DB1` — `XGetDeviceChanges`
- Future mod use: input remapping, macro/TAS replay, Lua `on_input` filtering, and hotkeys (e.g. toggling mod debug overlays or triggering hot reload).

---

## 8. Verified Retail `D3DDevice` & XDK VAs Useful for Mods

From `docs/RE_NOTES.md`:
- `0x00351090` — `D3DDevice_Swap` (frame boundary / `OnFrame`)
- `0x0034DCA0` — `D3DDevice_SetTexture` (stage texture tracking)
- `0x0034DE60` — `D3DDevice_SetPalette` (paletted `P8` textures)
- `0x0034FD80` — `D3DDevice_DrawVerticesUP` (2D UI / video quads; 24-byte vertex format at shader `0x08`)
- `0x0035FB48` — `g_pDevice` (`D3DDevice*`)
- `0x004A1B78` — active retail 2D/UI `D3DTexture*` fallback
- `0x007592EC`, `0x007592F8`, `0x00759310`, `0x00759338` — RenderWare `stdFunc` raster table slots

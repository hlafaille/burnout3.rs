# Burnout 3 Assets & Formats (Investigation Dump)

Documents what is **already verified** in this repository and what **still needs live-run / ISO inspection** before implementing custom car and track loaders.

> **Clean-room note:** Do not commit extracted ISO assets, `default.xbe`, or `generated/` outputs.

---

## 1. Binary Analysis Snapshot (from local `generated/symbols/summary.json`)

- Sections in retail `default.xbe`: `17`
- Kernel imports: `147`
- Discovered functions: `24,794`
- RenderWare 3.6 modules identified: `67`
- Inline pushbuffer sites: `18`
- Total manifest symbols: `2,195`
  - `xonline`: 563
  - `dsound`: 485
  - `xnet`: 385
  - `xpp`: 256
  - `d3d8`: 238
  - `xboxkrnl`: 147
  - `xmv`: 121

---

## 2. Verified RenderWare 3.6 Chunk / Object Support in `b3-rw-shim`

### Streams & Plugins (`plcore/`)
- `bastream.rs`: `RwStreamType`, `RwStreamAccessType`, `RwStreamCustomCallbacks`, `rw_stream_open`, `rw_stream_read`, `rw_stream_skip`.
- `batkreg.rs` / `batkbin.rs`: Plugin registration and `rwID_EXTENSION` child chunk dispatch (`register_plugin_stream`, `read_data_chunks`).

### World & Scene Graph (`world/`)
- `bamateri.rs`: `RwChunkHeader` (`RW_CHUNK_HEADER_SIZE`), `RW_ID_STRUCT`, `RW_ID_STRING`, `RW_ID_EXTENSION`, `RW_ID_TEXTURE`, `RW_ID_MATERIAL`, `RW_ID_MATLIST`, `RpMaterial`, `RpMatList`, `RwRgba`, `RwSurfaceProperties`.
- `bageomet.rs`: `RW_ID_GEOMETRY`, `RW_ID_GEOMETRYLIST`, `RpGeometry`, `RpGeometryHeader`, flags (`POSITIONS`, `NORMALS`, `PRELIT`, `TEXTURED`, `TEXTURED2`, `TRISTRIP`, `NATIVE`, `LIGHT`, `MODULATEMATERIALCOLOR`).
- `baclump.rs`: `RW_ID_CLUMP`, `RW_ID_FRAMELIST`, `RW_ID_ATOMIC`, `RpClump`, `RpAtomic`, `RwFrameRecord`, `parse_clump_bytes`.
- `balight.rs`: `RpLight` (ambient, directional, point, spot, spot-soft).
- `baworld.rs`: `RpWorld`, `WorldState`.

### Textures & Native Xbox Formats (`driver_xbox/xbtexdic.rs` + `docs/RE_NOTES.md`)
- `D3DTexture` header layout:
  - `+0x00`: `Common` (bits `0x000C0000` indicate texture resource)
  - `+0x04`: `Data` (guest VA of pixel bytes)
  - `+0x08`: `Lock`
  - `+0x0C`: `Format` (`color_fmt = (fmt >> 8) & 0xFF`, `w = 1 << ((fmt >> 20) & 0xF)`, `h = 1 << ((fmt >> 24) & 0xF)`)
- `D3DPalette` header layout:
  - `+0x00`: `Common` (`0x00030001` — no `Format` or `Size` fields)
  - `+0x04`: `Data` (256 × 4-byte BGRA entries)
- Observed retail formats during boot/title/loading:
  - `DXT1` (`0x0C`)
  - `DXT5` (`0x0F`)
  - `P8` (`0x0B`, paletted 8-bit)
- `b3-gpu-bridge/src/texture.rs` already provides `decode_xbox_texture_to_rgba8`, `swizzle_rect`, and `unswizzle_rect`.

---

## 3. Verified Audio & Video Files Referenced in `docs/RE_NOTES.md`

- `D:\tracks\_EATrax1.xwb` — Xbox WaveBank v3 (`WBND`), parsed by `b3-xbox-dsound::xwb::parse_xwb_header`.
- `D:\ovid\movie.xwb` — movie audio WaveBank.
- `Sound/DSP/B3XboxFx.bin` — Xbox DSP effects binary (currently bypassed in bringup at `0x0020A3F0`).
- `englis30.xmv` (and other intro `.xmv` movies) — currently skipped via Stage-1 `b3-xbox-xmv` stubs.
- `U:\` — savegame partition (host-backed at `target/xbox-fs/U` during bringup).

---

## 4. Open RE Items Needed for Full Custom Cars & Tracks

These have **not** yet been verified inside `burnout-decomp` and should be mapped once bringup reaches the garage and 3D gameplay:

1. **Exact ISO directory tree & extensions** for vehicles, tracks, global textures, localization strings, and handling/physics tables (can be dumped read-only via `b3-xiso`).
2. **Vehicle database struct layout & max car count** — where stock cars are indexed, whether arrays are statically sized, and what fields cover handling, boost, weight, damage, audio bank ID, and UI display name.
3. **Car model/damage structure** — how body mesh, wheels, glass, deformation/morph states, LODs, lights, and license/decal textures are grouped.
4. **Track streaming & sector format** — static vs streamed world sectors, draw distance/PVS, reflections, and skybox loading.
5. **Track collision & gameplay metadata** — collision triangle/mesh format, road splines / AI racing lines, traffic lanes, spawn points, lap/checkpoint triggers, wall/barrier types, crash-junction triggers, and takedown zones.
6. **Checksums / TOC tables** — whether Burnout 3 validates file sizes or CRCs against a master index when loading overridden files.

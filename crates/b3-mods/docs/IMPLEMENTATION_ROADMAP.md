# `b3-mods` Implementation Roadmap

Ordered phases with clear prerequisites so modding work never blocks or complicates core Burnout 3 bringup.

## Phase 0 — Bootstrap (DONE)
- [x] Create `crates/b3-mods` in the root workspace (`Cargo.toml`).
- [x] Define `ModManifest` (`mod.toml` parsing + validation + path safety).
- [x] Define `ModRegistry` (deterministic priority sort + conflict detection).
- [x] Define `api.rs` planned types (`ModCapabilities`, `OverlayRule`, `CarSlotSpec`, `TrackSpec`, `HookPoint`, `ScriptEvent`, `ModHostApi`).
- [x] Define `script.rs` (`ScriptEngine`, `UnimplementedScriptEngine` — no silent no-ops).
- [x] Write investigation & design docs under `crates/b3-mods/docs/`.
- [x] Zero hooks inserted into existing crates.

## Phase 1 — Prerequisite: Core Bringup to Playable 3D
- [ ] Profile saving verified end-to-end on `U:\`.
- [ ] Reach garage / car selection and 3D race / Crash mode in `b3-lifted-runner`.
- [ ] Document actual Burnout 3 vehicle DB, track loader, collision, and AI spline structures in `docs/RE_NOTES.md` and update [ASSETS_AND_FORMATS.md](ASSETS_AND_FORMATS.md).

## Phase 2 — Read-Only VFS Overlay (`mods/`)
- [ ] Add an optional overlay stack to `b3-xiso::VirtualFileSystem` (for `D:\` lookups only; never override `U:\` saves silently).
- [ ] Scan `mods/*/mod.toml` via `b3-mods::ModRegistry` in `bins/burnout3`.
- [ ] Log load order and any `ModConflict::OverlayTarget` warnings at startup.
- [ ] Add unit tests proving overlay precedence, case-insensitive normalization, and fallback to ISO.

## Phase 3 — Lua Scripting Host
- [ ] Decide VM backend: start with pure-Rust `piccolo` (keeps `cargo xtask check-portability` and zero-C invariant intact).
- [ ] Implement `ScriptEngine` backend with fuel/instruction budgeting and error isolation.
- [ ] Wire minimal lifecycle events: `Boot`, `Frame` (at `D3DDevice_Swap` `0x00351090`), `Shutdown`.
- [ ] Expose `b3.log`, `b3.frame_count`, `b3.vfs` (capability-gated), `b3.hud` (`xb2drend`), and `b3.input` (`b3-xbox-xpp`).
- [ ] Add a sample `mods/hello_lua` test mod (synthetically tested in unit tests without needing the ISO).

## Phase 4 — Asset Inspection & Hot Reload
- [ ] Add texture dump / PNG override hook in `b3-gpu-bridge` / `b3-rw-shim::driver_xbox::xbtexdic`.
- [ ] Add script hot reload hotkey (clean unload → reload → `Boot`).
- [ ] Expose camera FOV / transform hook via `PipeXboxContext`.

## Phase 5 — Custom Car Slots
- [ ] Verify stock vehicle DB struct and car-select UI registration in lifted game code.
- [ ] Implement cloning from `class_slot` archetype + overriding stats/name/textures.
- [ ] Add host-side glTF `.glb` → `RpClump` / `GpuBridge` loader for custom car meshes (body + 4 wheels + lights).
- [ ] Isolate mod unlock/selection state under `U:\b3-mods\`.

## Phase 6 — Custom EA Trax
- [ ] Map stock EA Trax track table, end-of-track advance callback, and volume ducking around `0x001CEB10`.
- [ ] Add a pure-Rust audio decoder (e.g. `symphonia`) behind a dedicated music voice in `b3-xbox-dsound::AudioMixer`.
- [ ] Support `[[ea_trax]]` manifest entries (plus an optional zero-config `mods/ea_trax/` drop folder with tag reading).
- [ ] Store custom track toggles under `U:\b3-mods\ea_trax.toml` to keep vanilla saves safe.

## Phase 7 — Custom Levels / Tracks
- [ ] Map collision mesh, AI racing spline, traffic lane, and checkpoint/lap trigger structures in lifted game code.
- [ ] Load `world.glb` + `collision.toml` directly into `b3-rw-shim` / `b3-gpu-bridge` and register a custom track entry.
- [ ] Build/document a minimal Blender export convention (curves → splines, mesh name prefixes → collision flags).

## Invariants for Every Phase
- Keep `cargo test --workspace` green (headless, no ISO required).
- Keep `cargo xtask check-portability` clean (no OS-specific `cfg` attributes or banned crate names, even in comments).
- Never commit `Burnout 3 - Takedown.iso`, extracted assets, or `generated/`.
- Never make `b3-runtime` depend on `b3-mods`.

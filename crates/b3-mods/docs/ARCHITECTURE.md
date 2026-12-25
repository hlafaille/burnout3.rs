# `b3-mods` Architecture

## Goals

1. **Non-invasive modding** — no ISO repacking, no binary patching of `default.xbe`, and zero changes to copyrighted assets.
2. **Lua scripting** — sandboxed event-driven scripting with hot reload and per-frame execution budgets.
3. **Asset overrides first, new content next** — start with `mods/` VFS overlays, then support texture/geometry replacement, then brand-new car slots and custom tracks.
4. **Cross-platform by construction** — honor the workspace portability gate (`cargo xtask check-portability`): no OS-specific conditional compilation or platform-only crates.
5. **RenderWare-friendly layering** — keep generic RenderWare 3.6 hooks separate from Burnout 3-specific Criterion extensions and retail `default.xbe` virtual addresses so the design can stay clean and potentially reusable.

## Planned Layering

```text
mods/<mod-id>/
  ├── mod.toml                # Validated by b3-mods::ModManifest
  ├── scripts/main.lua        # Loaded by ScriptEngine backend
  └── assets/...              # Mapped via OverlayRule / car / track specs

Runtime host (future wiring in bins/burnout3):
  ModRegistry
    ├── VFS Overlay Layer     ──► b3-xiso::VirtualFileSystem (D:\ read-only overrides)
    ├── ScriptEngine (Lua)    ──► b3-mods::ModHostApi (events, HUD, camera, input, audio)
    ├── RW Asset Hooks        ──► b3-rw-shim (xbtexdic, baclump, baworld, xb2drend)
    ├── GPU Bridge Hooks      ──► b3-gpu-bridge (custom textures / WGSL shaders)
    └── Dispatch Hooks        ──► b3-runtime::DispatchTable (pre/post VA interception)
```

## Crate Dependency Direction

Keep `b3-mods` from creating cycles or forcing heavy rebuilds of the 32 lifted shards:

- **Never depend on `b3-mods` from `b3-runtime`**, because all 32 `b3-lifted-*` shards depend on `b3-runtime`. Editing `b3-runtime` triggers a full shard rebuild.
- Instead, define small hook callbacks or observer traits in `bins/burnout3` (or optional narrow seams in `b3-xiso` / `b3-rw-shim` / `b3-xbox-xpp`), and wire `b3-mods` in the host runner (`bins/burnout3` / `b3-lifted-runner`).

## Mod Package Layout & Load Order

Expected directory layout (gitignored in user workspace):

```text
mods/
  ├── neon_pack/
  │     ├── mod.toml
  │     ├── scripts/main.lua
  │     └── assets/...
  └── custom_coupe/
        ├── mod.toml
        └── cars/coupe/...
```

`ModRegistry::register` sorts mods deterministically by `(priority ascending, id ascending)`.

- **VFS overlays:** higher priority (later entry in `ModRegistry::mods()`) wins. Shadowed targets are surfaced via `ModConflict::OverlayTarget`.
- **Car/track IDs:** collisions are surfaced via `ModConflict::CarId` and `ModConflict::TrackId` so the loader can warn or reject ambiguous IDs.
- **No silent failures:** unimplemented backends (e.g. `UnimplementedScriptEngine`) return explicit `ScriptError::NotImplemented`.

## Capability Model (Opt-in Sandboxing)

`ModCapabilities` in `mod.toml` defaults every privilege to `false`:

| Flag | Allows |
| --- | --- |
| `vfs_override` | Overriding read-only `D:\` files via the future overlay layer. |
| `hud_draw_2d` | Submitting custom 2D primitives/text through `xb2drend`. |
| `input_hook` | Reading or overriding controller state during `XInputGetState`. |
| `camera_hook` | Reading or modifying the active RenderWare camera / view-projection matrix. |
| `audio_hook` | Playing custom audio or overriding volumes/banks. |
| `guest_memory_write` | Direct guest RAM writes (high-trust, off by default; never needed for normal asset/Lua mods). |

All paths declared in `mod.toml` are validated by `ModManifest::validate` to reject absolute paths, drive prefixes, and `..` traversal.

## Hot Reload (Future)

Design target for developer ergonomics:
1. Watch `mods/` for file changes (or trigger via a debug hotkey).
2. Re-parse `mod.toml`, validate, and rebuild the affected overlay table.
3. For Lua scripts: call `unload_mod(id)`, reload script source, call `load_mod_script(...)`, and emit `ScriptEvent::Boot` so scripts can re-register state cleanly.
4. For textures/models: invalidate cached entries in `b3-gpu-bridge` / `b3-rw-shim::driver_xbox::xbtexdic` on next bind.

## Open Architectural Questions

- **Pure-Rust Lua vs `mlua`:** see [LUA_API_DESIGN.md](LUA_API_DESIGN.md).
- **Custom tracks format:** pack into Criterion's native binary formats vs bypass via glTF + TOML metadata loaded directly by host Rust code — see [CUSTOM_CARS_AND_TRACKS.md](CUSTOM_CARS_AND_TRACKS.md).
- **Multiplayer determinism:** if LAN/P2P netplay is added later, script mods that mutate gameplay state should be hashed/manifest-matched across peers, while client-only visual/audio overlays stay unrestricted.

# `b3-mods` Documentation Dump

This directory holds the research and design documentation for the future *Burnout 3: Takedown* modding framework, Lua scripting host, and custom car/track pipeline.

**Current status:** `b3-mods` is **bootstrapped only**. No hooks have been inserted into `b3-runtime`, `b3-xiso`, `b3-rw-shim`, `b3-gpu-bridge`, `b3-xbox-*`, or `bins/burnout3`.

## Documents

- [ARCHITECTURE.md](ARCHITECTURE.md) — High-level architecture, crate boundaries, mod lifecycle, sandboxing, and pure-Rust invariants.
- [HOOK_POINTS.md](HOOK_POINTS.md) — Concrete inventory of existing structs, functions, and verified guest VAs where future hooks can attach.
- [LUA_API_DESIGN.md](LUA_API_DESIGN.md) — Pure-Rust vs optional C Lua VM evaluation, proposed Lua API surface, budgeting, and hot reload.
- [ASSETS_AND_FORMATS.md](ASSETS_AND_FORMATS.md) — RenderWare 3.6 chunk/stream architecture verified in `b3-rw-shim`, Xbox texture/palette formats, XWB audio banks, and open RE questions.
- [CUSTOM_CARS_AND_TRACKS.md](CUSTOM_CARS_AND_TRACKS.md) — Technical plan for VFS replacement mods, brand-new car slots, and custom levels/tracks (including the glTF bypass idea).
- [EA_TRAX.md](EA_TRAX.md) — Design and RE notes for custom EA Trax soundtracks (`.xwb` overlays and drop-in audio streaming via `AudioMixer`).
- [IMPLEMENTATION_ROADMAP.md](IMPLEMENTATION_ROADMAP.md) — Phased implementation checklist, prerequisites, and acceptance criteria.

## Related Project References

- [../../../docs/RE_NOTES.md](../../../docs/RE_NOTES.md) — Live retail `default.xbe` VA map, D3D8/XMV/DSound/XPP notes, and boot bringup status.
- [../../../README.md](../../../README.md) — Workspace overview and quick start.

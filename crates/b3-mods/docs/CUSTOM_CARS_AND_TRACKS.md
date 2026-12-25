# Custom Cars & Tracks Design

Adding brand-new cars and levels is split into **three progressive tiers**, so each tier delivers playable value before the next one starts.

---

## Tier 1: Replacement Mods (VFS Overlay Only)

Once `VirtualFileSystem` supports a read-only overlay stack:
- Swap textures, audio banks (`.xwb`), localization, or stock car/track archives by placing matching files in `mods/<id>/assets/` and declaring `[[overlays]]` in `mod.toml`.
- Zero changes to Burnout 3's internal databases or limits.
- Great for skin packs, HD texture packs, soundtrack replacements, and visual track edits.

**Key risk to verify:** check whether the game maintains hardcoded byte offsets/sizes inside any master archive index (TOC) when a file changes size.

---

## Tier 2: New Car Slots (Without Overwriting Stock Cars)

To add a brand-new selectable car:

### A. Visual Layer (`b3-rw-shim` + `b3-gpu-bridge`)
- Either pack the car into Burnout 3's native RW/Xbox format **or** load a modern format (e.g. **glTF 2.0 / `.glb`**) in host Rust code and convert meshes/materials/textures into `RpClump` / `RpGeometry` / `GpuBridge` resources.
- Map expected sub-objects / attachment frames:
  - Chassis / body mesh (with optional damage states / deformation morphs)
  - 4 wheel frames (FL, FR, RL, RR)
  - Glass / headlight / brakelight materials
  - LODs (optional; can reuse LOD0 initially)
- Texture overrides can be fed straight through `decode_xbox_texture_to_rgba8` bypasses in `b3-gpu-bridge` so artists author standard PNGs instead of swizzled DXT5.

### B. Game Data Layer (Requires Live Bringup RE)
Once Burnout 3 boots into the garage/menus, locate and hook:
1. **Vehicle registry table** — clone a stock `class_slot` archetype (compact/muscle/coupe/etc.) as defaults so new cars drive reasonably on day one.
2. **Garage / car-select UI list** — append custom `CarSlotSpec` entries (display name, class, preview camera).
3. **Handling / physics params** — expose top speed, acceleration, grip, drift, mass, and boost capacity in `mod.toml` or Lua.
4. **Audio bank mapping** — start by reusing a stock engine bank ID, then allow custom `.wav`/`.ogg` sample overrides via `b3-xbox-dsound::AudioMixer`.
5. **Savegame safety** — never write custom mod car IDs directly into stock `U:\` profile structs in a way that corrupts vanilla saves; store mod unlock/selection state in a sidecar file under `U:\b3-mods\`.

---

## Tier 3: Custom Levels / Tracks

A playable Burnout 3 track needs **both** visuals and gameplay metadata.

### A. Visual World: glTF Bypass vs. Native Format
- **Recommended long-term path:** author in Blender → export **glTF `.glb`** for visuals (road, buildings, props, skybox) + a structured **`collision.toml` / binary metadata file** for gameplay data. The host runtime bridges the visuals directly into `b3-rw-shim` / `b3-gpu-bridge`, avoiding brittle proprietary Xbox track packers.
- **Compatibility path:** reverse-engineer Criterion's native track stream format so existing stock tracks can be round-tripped, inspected, and edited in Blender.

### B. Required Gameplay Metadata (to map during 3D bringup)
A track is not playable until these match Burnout 3's internal expectations:
- **Collision geometry** — drivable road surface, walls/barriers, curbs, ramps, friction/surface tags (asphalt, dirt, grass).
- **Road splines & AI racing lines** — centerline + width, curvature, boost/brake hints, shortcut branches.
- **Traffic lanes** — bidirectional lane splines, spawn density, intersection rules.
- **Race triggers** — start grid positions, checkpoints, lap line, wrong-way detector, finish line.
- **Out-of-bounds / reset volumes** — respawn splines & fall-off planes.
- **Camera / atmosphere** — lighting direction, ambient color, fog, skybox, reflection map.
- **Streaming sectors** (optional for small custom tracks) — keep small tracks resident in memory at first before tackling dynamic sector streaming.

### C. Blender Workflow (Future Tooling)
A small Blender export addon can write:
- `world.glb` — tagged meshes (`road_`, `wall_`, `prop_`, `glass_`, `sky_`)
- `collision.toml` (or `.b3col`) — exported collision tris + surface flags
- splines for AI, traffic, and respawn exported directly from Blender curve objects
- `mod.toml` snippet referencing `world_asset` and `collision_asset`

# Lua Scripting API Design & VM Evaluation

## 1. Lua VM Choice vs. Workspace Invariants

This repository enforces **100% pure Rust (Edition 2024) with zero C/C++ build scripts** and passes `cargo xtask check-portability`.

| Option | Pure Rust? | Lua Compatibility | Maturity / Ecosystem | Notes |
| --- | --- | --- | --- | --- |
| **`piccolo`** | Yes | Lua 5.4 subset (GC'd stackless VM, resumable fuel/budgets built in!) | Good for embedding & sandboxing | Best fit if keeping the workspace 100% pure Rust with zero C toolchain needed. Built-in fuel metering prevents infinite loops. |
| **`mlua` (feature-gated)** | No (compiles C Lua / LuaJIT / Luau) | Full Lua 5.4 / Luau | Industry standard, very fast | Would need to live behind an optional feature (e.g. `--features mods-lua`) so default builds stay pure Rust. Also check `cc`/cross-compile ergonomics on Windows/macOS/Linux. |
| **Rhai** (non-Lua alternative) | Yes | Rust-like, *not* Lua | Mature | Doesn't satisfy the Lua goal, listed only as a fallback reference. |

### Recommendation

Because `b3-mods::script::ScriptEngine` abstracts the VM behind a trait, we can:
1. Start with a pure-Rust **`piccolo`** backend as the default (zero C build scripts, built-in sandboxing and execution fuel).
2. Optionally add a feature-gated **`mlua`** backend later if community scripts outgrow `piccolo` or need full Lua 5.4/Luau compatibility and JIT speed.

---

## 2. Proposed Lua API Surface (`b3` global table)

### Logging & Meta
```lua
b3.log("hello from my mod")
b3.warn("something looks off")
b3.mod_id()      --> string
b3.frame_count() --> integer
b3.api_version() --> integer (currently 1)
```

### Event Subscriptions
```lua
b3.on("boot", function() end)
b3.on("frame", function(frame_index, dt) end)
b3.on("texture_load", function(tex_va, w, h) end)
b3.on("clump_load", function(clump_va) end)
b3.on("world_load", function(world_va) end)
b3.on("event_start", function(name) end)
b3.on("event_end", function(name) end)
b3.on("shutdown", function() end)
```

### VFS (requires `vfs_override` or read-only capability)
```lua
b3.vfs.exists("D:\\tracks\\_EATrax1.xwb") --> boolean
local bytes = b3.vfs.read_all("D:\\...")    --> string (binary-safe)
b3.vfs.overlay("D:\\...", "assets/override.bin")
```

### 2D / HUD Drawing (requires `hud_draw_2d`)
```lua
b3.hud.rect(x, y, w, h, argb_color)
b3.hud.line(x1, y1, x2, y2, argb_color, thickness)
b3.hud.text(x, y, "BOOST x2", argb_color, scale)
```

### Input (requires `input_hook`)
```lua
local pad = b3.input.get_pad(0) -- { buttons, a, b, x, y, lt, rt, lx, ly, rx, ry }
b3.input.on_poll(0, function(pad)
    -- optionally return modified pad table
    return pad
end)
```

### Camera & Rendering (requires `camera_hook`)
```lua
local cam = b3.camera.get()     -- { pos = {x,y,z}, fwd = {x,y,z}, up = {x,y,z}, fov = deg }
b3.camera.set_fov(85.0)
b3.render.set_wireframe(true)   -- debug helper
```

### Audio (requires `audio_hook`)
```lua
b3.audio.play_wav("assets/horn.wav", { volume = 0.8, loop = false })
b3.audio.set_master_volume(0.5)
```

### High-Trust Guest Memory (requires `guest_memory_write`, off by default)
```lua
local v = b3.mem.read_u32(0x004D4008)
b3.mem.write_u32(addr, val) -- gated, bounds-checked, logs warning on enable
```

---

## 3. Sandboxing & Budgeting

- Disable Lua `io`, `os.execute`, `package.loadlib`, and arbitrary host filesystem access.
- All file reads go through `ModHostApi` constrained to either:
  - the mod's own package directory (validated relative paths only), or
  - read-only normalized Xbox VFS paths.
- Enforce a per-frame instruction/fuel budget per mod:
  - On overrun, return `ScriptError::BudgetExceeded`, log once, and optionally disable that mod's frame callback so one buggy script cannot freeze the game.
- Never allow a Lua error to panic the Rust host — catch and log with `mod_id` and Lua stack trace.

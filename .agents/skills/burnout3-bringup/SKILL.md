---
name: burnout3-bringup
description: Workflow, invariants, build/debug commands, and retail Xbox XDK 5849 notes for working on burnout-decomp (pure-Rust static recompilation of Burnout 3: Takedown). Use whenever debugging traps, editing D3D8/XMV/kernel/recomp crates, or updating the lifted runner.
---

# Burnout 3 Bringup & Development Guide

Read [docs/RE_NOTES.md](../../../docs/RE_NOTES.md) for the live retail `default.xbe` virtual-address map, struct layouts, texture formats, and boot state machines. Update `docs/RE_NOTES.md` whenever you verify a new VA, ABI signature, struct offset, or milestone.

## Hard Architectural Invariants
1. **100% pure Rust (`Edition 2024`)**: Zero C/C++ or Python build scripts.
2. **OS-agnostic**: Never add platform-specific conditional compilation attributes or platform-specific graphics/audio/window crates. Everything runs via `sdl3` (`SDL_GPU`, `SDL_Audio`, `SDL_Gamepad`) + pure-Rust `naga` (MSL/SPIR-V). Run `cargo xtask check-portability` before committing — it scans comments too, so do not mention banned attribute names even in prose/comments.
3. **Zero silent no-op stubs**: Unimplemented RenderWare or Xbox boundary symbols must register as `DispatchMode::TrapStub`.
4. **Never commit copyrighted or generated artifacts**: Keep `Burnout 3 - Takedown.iso`, extracted `.xbe`/assets, and `generated/` strictly gitignored.
5. **Avoid touching `b3-runtime` for routine shim fixes**: All 32 `b3-lifted-*` shards depend on `b3-runtime`, so editing it forces a full shard rebuild.

## Fast Build, Test, and Run Commands
- **Unit tests (headless):**
  ```sh
  SDL_VIDEODRIVER=dummy SDL_AUDIODRIVER=dummy cargo test --workspace --quiet
  ```
- **Portability gate:**
  ```sh
  cargo xtask check-portability
  ```
- **Fast runner rebuild (after editing handwritten crates or `b3-lifted-runner`):**
  ```sh
  cargo build --manifest-path generated/lifted/Cargo.toml -p b3-lifted-runner --quiet
  ```
- **Launch live window:**
  ```sh
  generated/lifted/target/debug/b3-lifted-runner --iso "Burnout 3 - Takedown.iso" --manifest generated/symbols/manifest.toml --stop-on-trap
  ```
- **Launch headless (for quick trap captures):**
  ```sh
  generated/lifted/target/debug/b3-lifted-runner --iso "Burnout 3 - Takedown.iso" --manifest generated/symbols/manifest.toml --headless --stop-on-trap
  ```
- **Fresh clone / one-command boot:**
  ```sh
  ./run.sh "Burnout 3 - Takedown.iso"
  ```
  Automatically runs `cargo xtask codegen --iso <iso>` if `generated/` is missing, builds `b3-lifted-runner` if needed, and launches it. Pass `--codegen` or `--build` to force either step.
- **After running `cargo xtask codegen`:**
  `shard_gen.rs` emits `b3-lifted-00..1f`, `b3-lifted-index`, `b3-lifted-xmv` (`opt-level = 3`), and the thin `b3-lifted-runner` glue crate with relative paths when writing to `generated/lifted/`. It uses `write_if_changed` and sets `debug = 0` per generated shard package so only changed shards recompile. No manual edits to `generated/lifted/Cargo.toml` are needed.

## What Not To Do
- **Do NOT put handwritten shims, overrides, or CLI logic in `generated/lifted/b3-lifted-runner/src/main.rs`.** It is gitignored and overwritten by `cargo xtask codegen`. Put bringup overrides in `bins/burnout3/src/lifted_shims.rs` or the appropriate `crates/` crate.
- **Do NOT manually edit `generated/lifted/Cargo.toml` or create sidecar crates inside `generated/lifted/`.** `b3-lifted-index`, `b3-lifted-xmv`, and `b3-lifted-runner` must all be emitted by `crates/b3-recomp/src/shard_gen.rs`.
- **Do NOT hardcode absolute repo paths** (e.g. `/Users/...`) in generated `Cargo.toml` files; `shard_gen.rs` emits relative paths (`../../crates/...`, `../../bins/...`) when generating into `generated/lifted/`.
- **Do NOT assume a user has anything inside `generated/` after cloning.** A fresh clone + the user's own ISO must work end-to-end via `./run.sh <iso>` (or `cargo xtask codegen --iso <iso>`).

## Trap Debugging Playbook
1. Check both `TRAP BACKTRACE (...)` (last 20 calls from thread-local ring) and whether the trap came from a background thread (`THREAD TRAP (start=..., ctx1=...)`).
2. Locate the faulting function in the shards:
   ```sh
   grep -rn "pub fn sub_00XXXXXX" generated/lifted/b3-lifted-*/
   ```
3. Verify the exact ABI (`stack_bytes`) by reading the function's epilogue (`ctx.esp = ctx.esp.wrapping_add(N); return Ok(());`) before registering a shim.
4. For complex functions or jump tables skipped by CFG discovery, Ghidra headless is installed at `/Users/hunterlafaille/ghidra/ghidra_12.2_PUBLIC/support/analyzeHeadless`.
5. Keep handwritten crate fixes in `crates/` (with unit tests) and any temporary retail bringup overrides in `bins/burnout3/src/lifted_shims.rs` — never in `generated/lifted/b3-lifted-runner/src/main.rs`.

## Self-Driving 3D & UI Debug Harness (Zero Manual Ping-Pong)
All four controls are 100% pure Rust, OS-agnostic, and zero-overhead when unset:

- **`B3_INPUT_SCRIPT="f450:start,f600:a:12,f750:down:6"`** (`crates/b3-xbox-xpp/src/lib.rs`)
  - Frame-triggered virtual Xbox gamepad input merged OR-style with real controllers.
  - Format: comma-separated `f<start_frame>:<button>[:<duration_frames>]` (default duration `10` frames).
  - Buttons: `up`, `down`, `left`, `right`, `start`, `back`, `lthumb`, `rthumb`, `a`, `b`, `x`, `y`, `white`/`lb`, `black`/`rb`, `lt`, `rt`.
  - Forces port 0 connected even when no physical controller is attached.
- **`B3_DUMP_FRAME=<frame>:<path.ppm>`** (`crates/b3-platform-sdl3/src/gpu.rs`)
  - On frame `<frame>`, renders into an offscreen target, copies to the swapchain, downloads via `SDL_DownloadFromGPUTexture`, writes a binary `P6` PPM, and prints:
    `DUMP_FRAME f=<n> path=<path> size=<w>x<h> non_black=<pct>% mean_rgb=(r,g,b)`.
  - Convert to PNG with `sips -s format png <path.ppm> --out <path.png>` on macOS (or open directly) and inspect with `read_file`.
- **`B3_DUMP_3D=<draw_idx>:<path.txt>`** (`crates/b3-xbox-d3d8/src/draw.rs`)
  - On `DrawIndexedVertices` call `<draw_idx>`, writes: render states, bound textures, global matrices `0x004D6670..0x004D67B0`, non-zero `D3D__VertexShaderConstants` (`0x0035FDF8`), uploaded WGSL `wvp` matrix, first 6 vertices with **CPU-transformed clip/NDC coordinates** (`IN_NDC` vs `CLIPPED`), first 12 indices, `VS_OBJ +0x100..+0x240` microcode, and generated `vs_wgsl`/`fs_wgsl`.
  - Prints `DUMP_3D draw=<n> path=<path> in_ndc=<k>/<m>`.
- **`--exit-after-frame <N>`** (or **`B3_EXIT_AFTER_FRAME=<N>`**, `bins/burnout3/src/lifted_shims.rs`)
  - Exits cleanly with status `0` right after presenting frame `N` (checked inside `rw::RasterShowRaster` at `0x7F10_001C`, not `0x00351090`).

Fast unattended garage capture (~25–30s; `DrawIndexedVertices(#0..#4000)` fires around `frame ~1520`):
```sh
B3_INPUT_SCRIPT="f1400:start:15,f1500:start:15" \
B3_DUMP_FRAME=1530:target/debug_garage.ppm \
B3_DUMP_3D=4000:target/debug_draw4000.txt \
B3_EXIT_AFTER_FRAME=1550 \
./run.sh > target/debug_run.log 2>&1
```
*(Tip: `a` skips intro movies, and navigating `Singleplayer -> Race` reaches 3D scenes faster than World Tour. Always convert `.ppm` with `sips -s format png <in>.ppm --out <out>.png` before inspecting with `read_file`.)*

## Indirect-Call & Camera/D3D8 Tracing Pattern
When debugging missing or overwritten state (e.g. `D3DDevice_SetTransform`, `RwCameraBeginUpdate`), prefer surgical non-destructive wrappers in `bins/burnout3/src/lifted_shims.rs` over modifying lifted shards:
1. **Tail-call / vtable wrappers**: For one-line forwarders (like `RwCameraBeginUpdate` at `0x001D9290` → `jmp [cam+0x18]`), resolve the target inside `register_native_va`, print `caller`, object pointer, and inner callback (`[*(0x0041B2FC) + cam + 0x10]` for RW plugin wrappers like `0x001EF850`), then forward via `table.call(ctx, mem, target)` (preserves the caller's return address on `[esp]`).
2. **Filter known noisy callers**: In high-frequency hooks like `D3DDevice_SetTransform` (`0x0034D410`), explicitly exclude known helper callers (e.g. cubemap renderer `0x0003FFA8 | 0x00040251 | 0x0004063C`) so rare main-scene callers always surface in logs.
3. **Keep `pDev` (`*(0x0035FB48)`) in sync**: Lifted game code reads retail XDK 5849 `D3DDevice` fields directly (e.g. `sub_00040660` copies `pDev+0x0C60` View, `pDev+0x0CA0` Proj, and `pDev+0x0EE0` Viewport). Any HLE override of a D3D8 setter (`SetViewport`, `SetTransform`, `SetStreamSource`, etc.) must mirror writes back into `pDev` and `D3D__DirtyFlags` (`0x0035FB50`).
4. **Search all shards for raw offsets**: Use `grep -rn "0x00000C60\|0x00000CA0" generated/lifted/b3-lifted-*/src/` (excluding noisy shards with `grep -v`) to find every direct write/read bypassing the D3D8 API.
5. **Fast incremental rebuilds**: `generated/lifted/Cargo.toml` compiles `b3-runtime` at `opt-level = 3` and `burnout3` at `opt-level = 2` (keeping `ConvertYUVToSurface_fast` at ~0.5ms/frame during movies). Rebuilding `b3-lifted-runner` after shim edits takes ~2–5s.

## Known Pitfalls Already Solved
- **Dispatch registration order:** `register_offline_network_stubs` and `dispatch.bind_manifest` must run **before** `register_lifted` in `bins/burnout3/src/boot.rs` so manifest stubs do not clobber verified overrides.
- **`XMVVIDEO_DESC` size:** Retail XDK `1.0.5849` uses **16 bytes** (4 DWORDs), not 20 bytes. Writing 20 bytes overwrites the caller's saved return address on the stack.
- **Per-movie XMV frame counter:** Reset the frame counter inside `XMVDecoder_CreateDecoderForPackets` (`0x002CC53A`). Return `1` (frame ready) for the initial frame(s) of each movie, then `2` (`END_OF_FILE`).
- **`SetTexture` vs `SetPalette`:** `0x0034DCA0` is `D3DDevice_SetTexture` (`pDev+0x0F88`); `0x0034DE60` is `D3DDevice_SetPalette` (`pDev+0x0F98`). A `D3DPalette` header has `Common=0x00030001` and no `Format`/`Size` fields.
- **Active 2D/UI texture fallback:** Burnout 3 places active UI/font textures at `0x004A1B78`. Always fall back to `0x004A1B78` if `st.bound_textures[0]` does not resolve to a valid texture format.
- **Pushbuffer wrap (`0x003518E0`):** Reset `m_pPush` (`[pDev+0x00]`) to `m_pPushBase` (`[pDev+0x24]`) inside `D3DDevice_MakeSpace_inner` so long idle runs do not exhaust the 2 MiB ring and dereference a null `pControlDma` (`pDev+0x30`).
- **Keep `b3-lifted-runner` traces bounded:** Never print unconditionally on every `GetNextFrame` or `DrawVerticesUP` call.

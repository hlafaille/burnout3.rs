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
- **After running `cargo xtask codegen`:**
  Re-add `"b3-lifted-runner",` to `generated/lifted/Cargo.toml` if it is missing from the workspace members list. `shard_gen.rs` uses `write_if_changed` and sets `debug = 0` per generated shard package so only changed shards recompile.

## Trap Debugging Playbook
1. Check both `TRAP BACKTRACE (...)` (last 20 calls from thread-local ring) and whether the trap came from a background thread (`THREAD TRAP (start=..., ctx1=...)`).
2. Locate the faulting function in the shards:
   ```sh
   grep -rn "pub fn sub_00XXXXXX" generated/lifted/b3-lifted-*/
   ```
3. Verify the exact ABI (`stack_bytes`) by reading the function's epilogue (`ctx.esp = ctx.esp.wrapping_add(N); return Ok(());`) before registering a shim.
4. For complex functions or jump tables skipped by CFG discovery, Ghidra headless is installed at `/Users/hunterlafaille/ghidra/ghidra_12.2_PUBLIC/support/analyzeHeadless`.
5. Keep handwritten crate fixes in `crates/` (with unit tests) and mirror temporary bringup bindings in `generated/lifted/b3-lifted-runner/src/main.rs` until verified.

## Known Pitfalls Already Solved
- **Dispatch registration order:** `register_offline_network_stubs` and `dispatch.bind_manifest` must run **before** `register_lifted` in `bins/burnout3/src/boot.rs` so manifest stubs do not clobber verified overrides.
- **`XMVVIDEO_DESC` size:** Retail XDK `1.0.5849` uses **16 bytes** (4 DWORDs), not 20 bytes. Writing 20 bytes overwrites the caller's saved return address on the stack.
- **Per-movie XMV frame counter:** Reset the frame counter inside `XMVDecoder_CreateDecoderForPackets` (`0x002CC53A`). Return `1` (frame ready) for the initial frame(s) of each movie, then `2` (`END_OF_FILE`).
- **`SetTexture` vs `SetPalette`:** `0x0034DCA0` is `D3DDevice_SetTexture` (`pDev+0x0F88`); `0x0034DE60` is `D3DDevice_SetPalette` (`pDev+0x0F98`). A `D3DPalette` header has `Common=0x00030001` and no `Format`/`Size` fields.
- **Active 2D/UI texture fallback:** Burnout 3 places active UI/font textures at `0x004A1B78`. Always fall back to `0x004A1B78` if `st.bound_textures[0]` does not resolve to a valid texture format.
- **Pushbuffer wrap (`0x003518E0`):** Reset `m_pPush` (`[pDev+0x00]`) to `m_pPushBase` (`[pDev+0x24]`) inside `D3DDevice_MakeSpace_inner` so long idle runs do not exhaust the 2 MiB ring and dereference a null `pControlDma` (`pDev+0x30`).
- **Keep `b3-lifted-runner` traces bounded:** Never print unconditionally on every `GetNextFrame` or `DrawVerticesUP` call.

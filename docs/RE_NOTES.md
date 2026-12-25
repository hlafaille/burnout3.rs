# Burnout 3: Takedown — Reverse Engineering & Bringup Notes

Living reference for retail **Burnout 3: Takedown** (Xbox, Title ID `0x4541005b`, XDK `1.0.5849`).
All addresses are guest virtual addresses from `D:\default.xbe`.

## Verified Retail XDK `1.0.5849` Symbol Map

### Direct3D 8 (`d3d8`)
| Guest VA | Symbol | ABI / Signature | Notes |
| --- | --- | --- | --- |
| `0x0034C2E0` | `D3DDevice_Clear` | `stdcall(24)` | `(Count, pRects, Flags, Color, Z, Stencil)` |
| `0x0034C8A0` | `D3DResource_Release` | `stdcall(4)` | `(pResource)` |
| `0x0034CAF0` | `D3DDevice_GetDisplayMode` | `stdcall(4)` | Writes `640, 480, 60, 0, 0x12` (`D3DFMT_LIN_X8R8G8B8`) |
| `0x0034D530` | `D3DDevice_SetViewport` | `stdcall(4)` | `(pViewport)` |
| `0x0034DCA0` | `D3DDevice_SetTexture` | `stdcall(8)` | `(Stage, pTexture)`. Writes `pDev + 0x0F88 + stage*4`. |
| `0x0034DE60` | `D3DDevice_SetPalette` | `stdcall(8)` | `(Stage, pPalette)`. Writes `pDev + 0x0F98 + stage*4`. |
| `0x0034E0E0` | `D3DDevice_SetTile` | `stdcall(0)` | Stubbed ok |
| `0x0034F6D0` | `D3DDevice_SetPixelShader` | `stdcall(4)` | |
| `0x0034F9A0` | `D3DDevice_SetVertexShader` | `stdcall(4)` | Handle `0x00000008` = pre-transformed 2D (`stride=24`) |
| `0x0034FD80` | `D3DDevice_DrawVerticesUP` | `stdcall(16)` | `(PrimitiveType, VertexCount, pData, Stride)` |
| `0x00351090` | `D3DDevice_Swap` | `stdcall(4)` | `(Flags)` |
| `0x00351490` | `D3DDevice_MakeSpace` | `stdcall(4)` | Returns `m_pPush` |
| `0x00351770` | `D3DDevice_BlockOnTime` | `stdcall(4)` | Stubbed ok |
| `0x003518E0` | `D3DDevice_MakeSpace_inner` | `stdcall(8)` | Resets `m_pPush` (`[pDev+0x00]`) to `m_pPushBase` (`[pDev+0x24]`) |
| `0x00351A30` | `D3DDevice_KickOff` | `stdcall(0)` | Stubbed ok |
| `0x00351BD0` | `D3DDevice_BlockUntilIdle` | `stdcall(0)` | Stubbed ok |
| `0x00351D00` | `Direct3D_CreateDevice` | `stdcall(24)` | Writes `*ppDevice` and global `0x0035FB48` |
| `0x00355390` | `D3DDevice_SetRenderState_Simple` | `stdcall(8)` | `(State, Value)` |
| `0x003558A0` | `FlushPixelShaderState` | `stdcall(0)` | Stubbed ok |
| `0x00355F50` | `LazySetState` | `stdcall(0)` | Stubbed ok |
| `0x003568C5` | `CMiniport_DestroyTile` | `stdcall(8)` | Stubbed ok |

### XMV (Xbox Movie Player)
| Guest VA | Symbol | ABI / Signature | Notes |
| --- | --- | --- | --- |
| `0x002CC30D` | `XMVDecoder_CreateDecoderForFile` | `stdcall(12)` | Calls `0x002CC53A` internally |
| `0x002CC53A` | `XMVDecoder_CreateDecoderForPackets` | `stdcall(24)` | `(Flags, pPacket, PacketSize, pfnGetNext, pfnRelease, ppDecoder)` (`ppDecoder` is arg 5) |
| `0x002CC851` | `XMVDecoder_CloseDecoder` | `stdcall(4)` | `(pDecoder)` |
| `0x002CC935` | `XMVDecoder_GetVideoDescriptor` | `stdcall(8)` | `(pDecoder, pDesc)`. **`XMVVIDEO_DESC` is 16 bytes** (4 DWORDs), NOT 20! |
| `0x002CC951` | `XMVDecoder_TerminatePlayback` | `stdcall(4)` | `(pDecoder)` |
| `0x002CCB1C` | `XMVDecoder_GetNextFrame` | `stdcall(16)` | `(pDecoder, pSurface, pResult, pTime)`. `pResult=1` sets frame-ready (`+0x63`), `pResult=2` sets EOF (`+0x61`). |

> **Important:** Return `pResult = 1` for the first frame(s) of **each** movie (reset counter in `CreateDecoderForPackets`), then `2` (`END_OF_FILE`). Returning `2` on call #0 loops forever on `LOADING`; returning `2` without resetting between movies stalls movie #1 (`englis30.xmv` -> EA -> Criterion).

### DirectSound (`dsound`)
| Guest VA | Symbol | ABI / Signature | Notes |
| --- | --- | --- | --- |
| `0x002F4217` | `IDirectSoundBuffer_Release` | `stdcall(4)` | Bound to `b3-xbox-dsound` |
| `0x002F422D` | `DirectSoundUseFullHRTF` | `stdcall(0)` | Returns `S_OK` |
| `0x002F5620` | `IDirectSoundBuffer_SetHeadroom` | `stdcall(8)` | Bound to `b3-xbox-dsound` |
| `0x002F563C` | `IDirectSoundBuffer_SetVolume` | `stdcall(8)` | Bound to `b3-xbox-dsound` |
| `0x002F5674` | `IDirectSoundBuffer_Play` | `stdcall(16)` | `(pBuf, 0, dwPriority, dwFlags)`. Bound to `b3-xbox-dsound` |
| `0x002F56B0` | `IDirectSoundBuffer_StopEx` | `stdcall(16)` | `(pBuf, rtTimeStampLo, rtTimeStampHi, dwFlags)`. Bound to `b3-xbox-dsound` |
| `0x002F56D4` | `IDirectSoundBuffer_SetLoopRegion` | `stdcall(12)` | Bound to `b3-xbox-dsound` |
| `0x002F5730` | `IDirectSoundBuffer_SetCurrentPosition` | `stdcall(8)` | Bound to `b3-xbox-dsound` |
| `0x002F574C` | `IDirectSoundStream_SetVolume` | `stdcall(8)` | `(pStream, lVolume)`. Bound to `b3-xbox-dsound` |
| `0x002F5756` | `IDirectSoundStream_SetMixBinVolumes` | `stdcall(8)` | `(pStream, pMixBinVolumePairs)` |
| `0x002F575B` | `IDirectSoundStream_Pause` | `stdcall(8)` | `(pStream, dwPause)` (`1` = pause, `0` = resume). Bound to `b3-xbox-dsound` |
| `0x002F5760` | `IDirectSoundStream_FlushEx` | `stdcall(16)` | `(pStream, rtTimeStamp, dwFlags)` |
| `0x002F6038` | `IDirectSoundBuffer_SetFrequency` | `stdcall(8)` | Bound to `b3-xbox-dsound` |
| `0x002F60F0` | `IDirectSoundBuffer_SetPlayRegion` | `stdcall(12)` | Bound to `b3-xbox-dsound` (offset + length inside bank) |
| `0x002F6734` | `IDirectSoundBuffer_SetFormat` | `stdcall(8)` | `(pBuf, pWaveFormatEx)` (`0x0069` Xbox ADPCM or `0x0001` PCM). Bound to `b3-xbox-dsound` |
| `0x002F6750` | `IDirectSoundBuffer_SetBufferData` | `stdcall(12)` | `(pBuf, pvBankBase, dwBankBytes)`. Bound to `b3-xbox-dsound` |
| `0x002F6110` | `IDirectSoundStream_SetMixBins` | `stdcall(8)` | `(pStream, pMixBins)`. Bound to `b3-xbox-dsound` |
| `0x002F6770` | `IDirectSoundStream_SetFormat` | `stdcall(8)` | `(pStream, pWaveFormatEx)`. Bound to `b3-xbox-dsound` |
| `0x002F6C30` | `IDirectSound_CommitDeferredSettings` | `stdcall(4)` | Returns `S_OK` |
| `0x002F7128` | `IDirectSound_CreateSoundBuffer` | `stdcall` | Bound to `b3-xbox-dsound` |
| `0x002F7170` | `IDirectSound_SetDistanceFactor` | `stdcall(12)` | Returns `S_OK` |
| `0x002F7194` | `IDirectSound_SetOrientation` | `stdcall(32)` | Returns `S_OK` |
| `0x002F7237` | `IDirectSound_SetPosition` | `stdcall(20)` | Returns `S_OK` |
| `0x002F7432` | `DirectSoundCreate` | `stdcall(12)` | Bound to `b3-xbox-dsound` |
| `0x002F7479` | `DirectSoundCreateStream` | `stdcall(8)` | `(pStreamDesc, ppStream)` (44.1 kHz, 2ch, 16-bit PCM, callback `0x001CE260` / `0x00155CA0`). Previously misbound as `CreateSoundBuffer` |
| `0x002FE3D7` | `CMcpxApu::Initialize` | `stdcall(0)` | Skips raw MCPX MMIO init, returns `S_OK` |
| `0x00301023` | `XFileMediaObject::GetStatus` | `stdcall(8)` | Returns `2` (`XMO_STATUSF_ACCEPT_OUTPUT_DATA`) for callers `0x001CE7C7`, `0x001CEB33`, `0x00155A2E` |
| `0x001CEB10` | `audio_stream_pump_001ceb10` | `cdecl` | Main music/movie streamer (`D:\tracks\_EATrax1.xwb` & `D:\ovid\movie.xwb`) — un-bypassed! |

### XNet / XAPI / XPP / Game Helpers
| Guest VA | Symbol | ABI / Signature | Notes |
| --- | --- | --- | --- |
| `0x001CFCCB` | `XMountUtilityDrive` | `stdcall(4)` | Returns `1` (`Z:\` is host-backed) |
| `0x001CFDD0` | `XGetDiskSectorSizeA` | `stdcall(4)` | `2048` for `D:\`, `512` otherwise |
| `0x002004B0` | `rw::sub_002004b0` | custom (`eax=esi`) | Skipped by CFG discovery (jump table at `0x0020052C`) |
| `0x0020A3F0` | `audio_load_0020a3f0` | `cdecl` | Skips DSP binary load (`Sound/DSP/B3XboxFx.bin`), returns `1` |
| `0x00339722` | `XNetStartup` | `stdcall(4)` | Returns `0` (offline) |
| `0x00339739` | `WSAStartup` | `stdcall(8)` | Writes version + `0x0202`, returns `0` |
| `0x0033BB1C` | `xnet::sub_0033bb1c` | `stdcall(4)` | Returns `0` |
| `0x0033E4DF` | `CXn_DoWork` | `thiscall(0)` | Returns `0` |
| `0x001CFF88` | `XLaunchNewImage_entry` | `stdcall(8)` | Checks `0x003BFDE0` hook table, then calls `0x001D3970` / `0x0031B0EF` |
| `0x001CFFCA` | `XSetLaunchData` | `stdcall` | Allocates `LaunchDataPage` (`0x0036B834`) |
| `0x001D00AB` | `XLaunchNewImageA` | `stdcall` | Calls `HalReturnToFirmware(2)` (`0x0036B838`). Note: reads `KPCR+0x20 -> +0x250` before rebooting |
| `0x00363C24` | `XInputOpen` | `stdcall(16)` | `(DeviceType, dwPort, dwSlot, pPollingParams)`. Bound to `b3-xbox-xpp` |
| `0x00363C7A` | `XInputClose` | `stdcall(4)` | `(hDevice)` |
| `0x00363C86` | `XInputGetState` | `stdcall(8)` | `(hDevice, pState)`. Bound to `b3-xbox-xpp` |
| `0x00363CF9` | `XInputSetState` | `stdcall(8)` | `(hDevice, pFeedback)`. Bound to `b3-xbox-xpp` |
| `0x00363D8A` | `XInitDevices` | `stdcall(8)` | Returns `0` (SDL_Gamepad replaces XPP USB) |
| `0x00363DB1` | `XGetDeviceChanges` | `stdcall(12)` | `(DeviceType, pdwInsertions, pdwRemovals)`. Bound to `b3-xbox-xpp` |

## Key Guest Globals & Struct Layouts

### Key Globals
- `0x0035FB48`: `D3DDevice* g_pDevice`
- `0x004A1B78`: Active retail 2D/UI `D3DTexture*` (used when `bound_textures[0]` is empty or uninitialized)
- `0x007591E4`: Game's pointer to `D3DDevice*`
- `0x007592EC`, `0x007592F8`, `0x00759310`, `0x00759338`: RenderWare `stdFunc` raster table slots

### `D3DDevice` Offsets (XDK `1.0.5849`)
- `+0x0000`: `m_pPush`
- `+0x0004`: `m_pPushLimit`
- `+0x0024`: `m_pPushBase`
- `+0x0028`: `m_pPushMax`
- `+0x0030`: `pControlDma` (must be non-null if lifted `MakeSpace` runs)
- `+0x0794`: `m_pPixelShader`
- `+0x0F88`: `m_pTextures[4]`
- `+0x0F98`: `m_pPalettes[4]`
- `+0x1A04`: `m_pBackBuffer`
- `+0x1A08`: `m_pDepthStencil`
- `+0x1A14` / `+0x1A18`: Front/back buffer pointers (`bb_va + 0x10` stores `(height-1)<<12 | (width-1)`)

### `D3DTexture` / `D3DPalette` Headers
- `D3DTexture`:
  - `+0x00`: `Common` (bits `0x000C0000` indicate texture resource)
  - `+0x04`: `Data` (guest VA of pixel bytes)
  - `+0x08`: `Lock`
  - `+0x0C`: `Format` (`color_fmt = (fmt >> 8) & 0xFF`, `w = 1 << ((fmt >> 20) & 0xF)`, `h = 1 << ((fmt >> 24) & 0xF)`)
- `D3DPalette`:
  - `+0x00`: `Common` (`0x00030001` — no `Format` or `Size` fields)
  - `+0x04`: `Data` (guest VA of 256 × 4-byte BGRA entries)

### `DrawVerticesUP` 24-Byte Vertex Format (`active_vertex_shader == 0x08`)
- `+0x00`: `x` (`f32`)
- `+0x04`: `y` (`f32`)
- `+0x08`: `u` (`f32`, normalized on font atlases or texel-space `0..w` on video quads)
- `+0x0C`: `v` (`f32`, normalized or texel-space `0..h`)
- `+0x10`: `color` (`u32` ARGB)
- `+0x14`: `pad` (`u32`)

### Observed Title / Loading Texture Formats
- `0x08810F29`: `256×256 DXT5` (`0x0F`) — font atlas (`0x003C9C38`)
- `0x07710F29`: `128×128 DXT5` (`0x0F`) — background arc/graphics (`0x0111AB00`)
- `0x05510F29`: `32×32 DXT5` (`0x0F`) — UI accents/lines (`0x0124CF80`)
- `0x05610C29`: `64×32 DXT1` (`0x0C`) — tiled grid background (`0x0111A680`)
- `0x05610B29`: `64×32 P8` (`0x0B`) — paletted 8-bit logo/sprites (`0x011F1980`)

## Boot State Machines
- `0x004D4008 + 0x238` (`s238`): reaches `23` when boot loading finishes
- `0x004115E8 + 0x5F0` (`s5f0`): reaches `23`
- `0x004115E8 + 0x544` (`s544`): reaches `2`
- `0x0040B318 + 0x24` (`st24`): reaches `10`
- Movie player sub-object at `0x004D4008 + 0x1D0`:
  - `+0x60`: `started` (`u8`)
  - `+0x61`: `eof` (`u8`, set when `GetNextFrame` returns `2`)
  - `+0x63`: `has_frame` (`u8`, set when `GetNextFrame` returns `1`)
  - `+0x6C` (`0x004D4008 + 0x23C`): movie state (`2` = playing, `0x17` = ready to close, `0x18` = closed)

## Current Bringup Status
- **Working:** Full boot past all 42 boot/track files, past all 3 intro movies (`#0`, `#1`, `#2`), live **title screen**, **main menu with working navigation**, **working Burnout 3 SFX**, **crystal-clear EA Trax & movie/menu WMA background music** (lifted Microsoft WMA decoder `0x00302272..0x0030C900` in `b3-lifted-1d`/`1e`; fixing the `iced-x86` `fxch st(1)` lifter bug in `sub_0030B61B`'s FFT twiddle generator jumped lag-1 autocorrelation from `-0.017` to `+0.986` and dropped `mean|dL|` from `5138.5` to `594.6`), host-backed **`U:\` savegame partition** (`target/xbox-fs/U`) with pure-Rust FIPS 180-4 SHA-1 (`XcSHAInit`/`Update`/`Final` ordinals `335`/`336`/`337`), crisp fonts/text, `D3DDevice_SetPalette` (`0x0034DE60`) + `D3DFMT_P8` (`0x0B`), `D3DDevice_MakeSpace_inner` (`0x003518E0`), aspect-ratio-preserving resizable window scaling, and monotonic clock-driven 48 kHz `SDL_AudioStream` pump (50 ms prebuffer).
- **Note on `fxch st(1)` fix (`46dd59e`):** `crates/b3-recomp/src/fpu_sse.rs` is fixed, and shards `b3-lifted-05`, `06`, `1d`, and `1e` are patched in-place. Shards `04`, `07`, `08`, `09`, `0a`, and `1f` still have pre-fix `fxch st(1)` lines until regenerated or patched.
- **Next:** Push into **3D gameplay** (Single Event / Race / Crash mode) and consider lifting/handling `0xF000_0000` write-combining alias & `D3DDevice_GetDisplayFieldStatus` (`0x0034E0A0`) directly in the runtime/D3D8 shim crates so newly regenerated runners get XMV playback automatically.

## XMV Video Playback Findings (Real Lifted Decoder in `b3-lifted-1d`)
- All 74 Xbox XMV (WMV2) decoder functions (`0x002CC53A..0x002Dxxxx`) run unmodified in `b3-lifted-1d` with zero traps once the 5 skip stubs are removed.
- Key functions:
  - `0x002CC53A`: `XMVDecoder_CreateDecoderForPackets`
  - `0x002CC935`: `XMVDecoder_GetVideoDescriptor`
  - `0x002CCB1C`: `XMVDecoder_GetNextFrame`
  - `0x002CDC6D`: `ConvertYUVToSurface(pDecoder, pSurface)` — calls `0x0034FB80` (`D3DSurface_GetDesc` → `0x003521F0`) and `0x0034FBA0` (`D3DSurface_LockRect` → `0x003524D0`), then dispatches by `desc.Format`: `0x12` (`LIN_A8R8G8B8`) → `0x002CDA91`, `0x1E` → `0x002CD6B6`, `0x24` (`YUY2`) → `0x002CD36E`.
  - `0x0034E0A0`: `D3DDevice_GetDisplayFieldStatus` — reads `VBlankCount` from `*(u32*)(0x0035FB48) + 0x1DE8`. Without a 60 Hz clock advancing it, `sub_002CCB1C` sees `elapsed == 0` forever and stops decoding after frame 1.
  - `0x003524D0`: `D3DSurface_LockRect` — when `D3DLOCK_TILED` (`0x40`) is passed, ORs `pBits` with `0xF000_0000` (Xbox write-combining alias). On our flat 4 GiB arena without `0xF000_0000` → `0x0000_0000` mirroring, `sub_002CDA91` wrote all `307,200` ARGB pixels to `0xF21B1400`/`0xF22DD400` while D3D8 sampled all-zero `0x021B1400`/`0x022DD400`.
- Mirroring `0xF000_0000 | surf_data` → `surf_data` after `sub_002CDC6D` and advancing `0x0034E0A0` at 60 Hz from a monotonic clock produces live double-buffered `640×480` `LinearA8R8G8B8` video frames (`nz=333,263`, `alpha_nz=307,200`, `max=255`).
- Added missing MMX instructions `psubw` (21 sites) and `paddb` (1 site at `0x002D2DFF`) to `crates/b3-recomp/src/fpu_sse.rs` and regenerated `b3-lifted-1d` (0 `psubw`/`paddb` traps remaining across all 32 shards).
- Fixed a post-movie `RtlFreeHeap` `__SEH_finally` trap (`0x001D6063`) reading `0x00000580` when `ebx == 0` by falling back to the saved `hHeap` at `[ebp-0x24]`.
- Replaced the slow lifted `0x002CDC6D` MMX YUV→ARGB loop (~76,800 indirect dispatches + 1.2 MB WC copy per frame) with a pure-Rust BT.601 I420→`LinearA8R8G8B8` converter (`xmv::ConvertYUVToSurface_fast`) writing straight to `surf_data`, lifting playback to 720+ frames in 45 s with continuous movie audio (`peak=0.3602`) and zero traps.
- Extracted the 101 XMV/WMV2 decoder functions (`mod_000.rs` + lines `1..9980` of `mod_001.rs`, `0x002CBF30..0x002D43F5`) into a small `generated/lifted/b3-lifted-xmv` crate compiled at `opt-level = 3` (avoiding the giant `sub_002E002E`..`sub_002E6467` functions in `b3-lifted-1d` that stalled LLVM), plus `opt-level = 3` on `b3-gpu-bridge` and `opt-level = 2` on `b3-lifted-runner`. On real Metal (`B3_PERF=1`), active movie decode dropped from `73.27 ms` avg (`203.44 ms` max, `11.1–17.6 FPS`) to **`0.33–1.06 ms` avg (`120.0 FPS` locked!)** with `present` copy=`0.03 ms`, submit=`0.02 ms`, `live_tex=5`, `live_buf=4`.

## 3D Rendering Pipeline Upgrades (Ready for Gameplay)
- **`crates/b3-platform-sdl3/src/gpu.rs`**: Added dynamic depth-stencil format negotiation (`D24UnormS8Uint` → `D32FloatS8Uint` → `D32Float` → `D16Unorm`), auto-resized depth-stencil attachment in `SDL_BeginGPURenderPass`, real `depth_test`/`depth_write`/`depth_op` pipeline state, and matching alpha blend factors.
- **`crates/b3-xbox-d3d8/src/lib.rs` & `shaders.rs`**: Moved `vertex_shaders`, `pixel_shaders`, `vs_constants[192]`, and `ps_constants[16]` onto `D3d8HleState` (with odd handles for programmable shaders), and updated `parse_pixel_shader_def` to read all 8 `D3DPIXELSHADERDEF` combiner stages (`PSAlphaInputs`, `PSRGBInputs`, `PSCombinerCount`, `PSTextureModes`, `PSFinalCombinerInputsABCD/EFG`, `PSAlphaOutputs`, `PSRGBOutputs`).
- **`crates/b3-xbox-d3d8/src/pushbuffer.rs` & `draw.rs`**: Added `build_fixed_vertex_uniforms` (208-byte `FixedVertexUniforms`, row-major D3D directly matching column-major WGSL layout), `vertex_layout_from_fvf`, and `resolve_bound_textures` (with `D3DFMT_P8` palette support). Wired real transforms, textures, FVF layouts, and active programmable shaders into `DrawVertices`, `DrawIndexedVertices`, `DrawIndexedVerticesUP`, and non-Im2D `DrawVerticesUP`.

## Race Mode XDK 1.0.5849 Bringup Notes
- **Vertex descriptor / WGSL parity:** `default_vs_wgsl(state, &layout)` in `crates/b3-xbox-d3d8/src/pushbuffer.rs` derives `FixedFuncVertexKey` (`lit`, `has_color`, `num_uv_sets`) strictly from `layout.attributes` instead of raw FVF bits, eliminating Metal `Vertex attribute color(2) is missing from the vertex descriptor` pipeline failures.
- **Retail D3D8 pushbuffer globals & shims (`bins/burnout3/src/lifted_shims.rs`):**
  - `0x0035D6A0` / `0x0035D6A4`: inline global pushbuffer cursor/limit synced by `D3DDevice_MakeSpace_inner` (`0x003518E0`).
  - `0x0034E1B0`: `D3DDevice_SetScissors` (`stdcall(12)`).
  - `0x0034CAF0`: `D3DDevice_GetDisplayMode` (`stdcall(4)`).
  - `0x0034CBF0`: `D3DDevice_SetRenderTarget` (`stdcall(8)`).
  - `0x0034E9A0`: `D3DDevice_SetPixelShaderConstant_xdk` (`stdcall(4)`).
  - `0x00350000`: `D3DDevice_DrawIndexedVertices`.
  - `0x003553F0`: `D3DDevice_SetTextureState_TexCoordIndex` (`stdcall(8)`, updates `0x0035D508 + (stage << 7)`).
  - `0x00355570`: `D3DDevice_SetTextureState_BorderColor` (`stdcall(8)`, updates `0x0035D50C + (stage << 7)`).
  - `0x003555C0`: `D3DDevice_SetTextureState_ColorKeyColor` (`stdcall(8)`, updates `0x0035D510 + (stage << 7)`).
  - `0x00355610`: `D3DDevice_SetTextureStageState_NotInline` (`stdcall(12)`).
  - `0x00358FB0`: `D3DDevice_LazySetState_core` (`stdcall(0)`, clears `D3D__DirtyFlags` `0x0035FB50 &= 0xC000_0070` and skips the 8 raw NV097 hardware state flushers including `0x00358A30` `FlushVertexShaderState`).
  - `0x0034EDB0`: `D3DDevice_SetStreamSource` (`stdcall(12)`, updates `D3D__Streams[]` at `0x0035D2C0`, 12 bytes/entry: `stride`, `offset`, `pVB`).
  - `0x0034F8A0`: `D3DDevice_SetVertexShaderConstant1Fast` (fastcall `ecx=reg, edx=pData`, `stdcall(0)`).
  - `0x0034F8F0`: `D3DDevice_SetVertexShaderConstant4` (fastcall `ecx=reg, edx=pData`, 64 bytes, `stdcall(0)`).
  - `0x0034F9A0`: `D3DDevice_SetVertexShaderConstantNotInlineFast` (fastcall `ecx=reg, edx=pData`, `[esp+4]=dwords`, `stdcall(4)`).
- **Retail `D3D__VertexShaderConstants` (`0x0035FDF8`, 192×`vec4<f32>`):**
  - `c[96]` (`0x60`): light/shadow vector (per-shader slot; SH matrix on some draws)
  - `c[97]` (`0x61`): normalized key light direction `[-0.5, -0.707, 0.5, 0]`
  - `c[98]` (`0x62`): ambient light
  - `c[108]` (`0x6C`): camera eye position
  - `c[112..115]` (`0x70..0x73`, `0x004D6730`): perspective projection matrix (`near=0.2, far=10000`, `m22=1.00002, m32=-0.20000`, X-forward basis)
  - `c[116..119]` (`0x74..0x77`): object/world model-view matrix
- **Garage 3D mesh format (`vs=0x0101EB31`, `stride=28`):** `+0..12` `Float3` pos, `+12..16` packed normal (`NORMPACKED3`), `+16..20` `Unorm8x4` diffuse color, `+20..28` `Float2` `uv0`.
- **Milestone achieved:** Full-brightness, textured, depth-buffered, perspective-projected 3D garage geometry (`in_ndc=6/6`, `non_black=92.2%`) renders live (`target/g11.png`: garage wall, pillars, ceiling beams, yellow floor trim) via `default_fs_wgsl` (`r0 = t0 * 1.0`) and `proj (c[112..115]) * mv (c[116..119])`.
- **`D3DVertexShader` object layout (`0x0101EB30`):** `+0x00` `RefCount`, `+0x04` `Flags`, `+0x08` `ProgramOffset`, `+0x0C` `InstructionCount`; `+0x10..+0x110` = 16 attribute slots × 16 bytes (slot 0 pos `0x32` `FLOAT3`, slot 3 normal `0x40` `NORMPACKED3`, slot 9 uv0 `0x22` `FLOAT2` at offset `0x14`). VSH 1.1 microcode follows at `+0x110`.
- **Movie lag regression fixed (`60×` speedup):** Adding `[profile.dev.package.b3-runtime] opt-level = 3` and `[profile.dev.package.burnout3] opt-level = 2` (`debug-assertions = false, overflow-checks = false`) in `generated/lifted/Cargo.toml` dropped `XMV_GetNextFrame` from `19–43 ms` (`3.2–11.1 FPS`) to **`0.45–0.73 ms` avg (`120.0 FPS` locked, `16s` for 1,450 frames)**.
- **Global camera matrices decoded (`target/g15_draw4000.txt`):**
  - `0x004D6670` (64B): `View` matrix (row-major; `r0=[0,0,1,0], r1=[0,1,0,0], r2=[-1,0,0,0], r3=[0,-0.81170,0,1]`).
  - `0x004D66B0` (64B): `Proj` matrix (row-major; 90° FOV 1:1 aspect, `near=0.2, far=10000`).
  - `0x004D66F0` (64B): `View * Proj` (row-major; multiplied in `b3-lifted-00/src/mod_012.rs:1340`).
  - `0x004D6730` (64B): `transpose(View * Proj)` (uploaded to `c[112..115]` for NV2A `dp4`).
  - Note: `0x004D6670..0x004D6730` stays fixed at eye `(0, 0.81170, 0)` facing `+X` (looks like a 90° FOV 1:1 reflection/shadow/track-space camera), while `c[108]` holds the real garage camera eye `[-0.51872, 1.14547, 7.54243]`. Next: locate the main garage `RwCamera` `View * Proj` (check `0x004D6500..0x004D6670` or `0x004D6770+` and `b3-lifted-07`/`08` before `DrawIndexedVertices`).





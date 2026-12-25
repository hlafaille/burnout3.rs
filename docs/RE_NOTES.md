# Burnout 3: Takedown — Reverse Engineering & Bringup Notes

Living reference for retail **Burnout 3: Takedown** (Xbox, Title ID `0x4541005b`, XDK `1.0.5849`).
All addresses are guest virtual addresses from `D:\default.xbe`.

## Verified Retail XDK `1.0.5849` Symbol Map

### Direct3D 8 (`d3d8`)
| Guest VA | Symbol | ABI / Signature | Notes |
| --- | --- | --- | --- |
| `0x0034C2E0` | `D3DDevice_Clear` | `stdcall(24)` | `(Count, pRects, Flags, Color, Z, Stencil)` |
| `0x0034C860` | `D3DResource_AddRef` | `stdcall(4)` | `(pResource)` returns the low 16 bits of Common |
| `0x0034C8A0` | `D3DResource_Release` | `stdcall(4)` | `(pResource)` |
| `0x0034CAF0` | `D3DDevice_GetDisplayMode` | `stdcall(4)` | Writes `640, 480, 60, 0, 0x12` (`D3DFMT_LIN_X8R8G8B8`) |
| `0x0034CBF0` | `D3DDevice_SetRenderTarget` | `stdcall(8)` | Color and depth surfaces |
| `0x0034D410` | `D3DDevice_SetTransform` | `stdcall(8)` | State 0 for View and 1 for Proj |
| `0x0034D530` | `D3DDevice_SetViewport` | `stdcall(4)` | `(pViewport)` |
| `0x0034DCA0` | `D3DDevice_SetTexture` | `stdcall(8)` | `(Stage, pTexture)`. Writes `pDev + 0x0F88 + stage*4`. |
| `0x0034DE60` | `D3DDevice_SetPalette` | `stdcall(8)` | `(Stage, pPalette)`. Writes `pDev + 0x0F98 + stage*4`. |
| `0x0034E0E0` | `D3DDevice_SetTile` | `stdcall(0)` | Stubbed ok |
| `0x0034E790` | `D3DDevice_SetPixelShader` | `stdcall(4)` | Pixel shader handle |
| `0x0034F6D0` | `D3DDevice_SetVertexShader` | `stdcall(4)` | FVF or tagged VS pointer |
| `0x0034F840` | `D3DDevice_SetVertexShaderConstant1` | `fastcall` | ECX register, EDX data |
| `0x0034F9A0` | `D3DDevice_SetVertexShaderConstantNotInlineFast` | `fastcall`, pops 4 | ECX register, EDX data, DWORD count on stack |
| `0x0034FBC0` | `D3DDevice_CreateVertexBuffer` helper | `stdcall(4)` | Takes the byte count and returns the resource header in EAX |
| `0x0034FD80` | `D3DDevice_DrawVerticesUP` | `stdcall(16)` | `(PrimitiveType, VertexCount, pData, Stride)` |
| `0x0034FF30` | `D3DDevice_DrawVertices` | `stdcall(12)` | (PrimitiveType, StartVertex, VertexCount) |
| `0x00350000` | `D3DDevice_DrawIndexedVertices` | `stdcall(12)` | (PrimitiveType, IndexCount, pIndexData) |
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
- `0x007592E8` holds the RenderWare standard-function table. See [Main camera and cubemap order](#main-camera-and-cubemap-order).

### `D3DDevice` Offsets (XDK `1.0.5849`)
- `+0x0000`: `m_pPush`
- `+0x0004`: `m_pPushLimit`
- `+0x0024`: `m_pPushBase`
- `+0x0028`: `m_pPushMax`
- `+0x0030`: `pControlDma` (must be non-null if lifted `MakeSpace` runs)
- `+0x0794`: `m_pPixelShader`
- `+0x0C60` and `+0x0CA0` hold the current View and Proj matrices.
- `+0x0EE0` holds the 24-byte `D3DVIEWPORT8` (four integers and two floats).
- `+0x0F88`: `m_pTextures[4]`
- `+0x0F98`: `m_pPalettes[4]`
- `+0x1A04` holds the currently bound color surface.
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

### `DrawVerticesUP` 24-Byte Im2D Vertex Format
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
- **Working:** Full boot past all 42 boot/track files, past all 3 intro movies (`#0`, `#1`, `#2`), live **title screen**, **main menu with working navigation**, **working Burnout 3 SFX**, **crystal-clear EA Trax & movie/menu WMA background music** (lifted Microsoft WMA decoder `0x00302272..0x0030C900` now in `b3-lifted-hot` after regeneration. Fixing the `iced-x86` `fxch st(1)` lifter bug in `sub_0030B61B`'s FFT twiddle generator jumped lag-1 autocorrelation from `-0.017` to `+0.986` and dropped `mean|dL|` from `5138.5` to `594.6`), host-backed **`U:\` savegame partition** (`target/xbox-fs/U`) with pure-Rust FIPS 180-4 SHA-1 (`XcSHAInit`/`Update`/`Final` ordinals `335`/`336`/`337`), crisp fonts/text, `D3DDevice_SetPalette` (`0x0034DE60`) + `D3DFMT_P8` (`0x0B`), `D3DDevice_MakeSpace_inner` (`0x003518E0`), aspect-ratio-preserving resizable window scaling, and monotonic clock-driven 48 kHz `SDL_AudioStream` pump (50 ms prebuffer).
- The `fxch st(1)` fix (`46dd59e`) is in `crates/b3-recomp/src/fpu_sse.rs`. Regenerate from the retail image to apply it across shards.
- **3D cameras and shading** — Single Event → Race now shows a rotating car in the garage, the starting-grid camera and the live chase view with other cars and the HUD. Rendered cube faces feed the car paint and glass. The scene composite and Race speed blur run before the HUD. See [the capture procedure](#reproducing-the-garage-and-race).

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

## 3D Rendering Pipeline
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
- **Movie lag regression fixed (`60×` speedup):** Adding `[profile.dev.package.b3-runtime] opt-level = 3` and `[profile.dev.package.burnout3] opt-level = 2` (`debug-assertions = false, overflow-checks = false`) in `generated/lifted/Cargo.toml` dropped `XMV_GetNextFrame` from `19–43 ms` (`3.2–11.1 FPS`) to **`0.45–0.73 ms` avg (`120.0 FPS` locked, `16s` for 1,450 frames)**.

### Main camera and cubemap order

The XDK device-creation shim used to install one always-successful callback at
`0x7F10000C` for camera begin, camera end and raster creation. This left the
device matrices empty before the first cubemap save. The lifted code already
contains the real callbacks. `install_camera_standards` fills only empty entries
from the standard-function table built by `sub_001DE190`.

| Slot at `0x007592E8 + 4 * i` | Address | Callback | Purpose |
| --- | --- | --- | --- |
| 1 | `0x007592EC` | `0x001DD910` | Begin camera update |
| 4 | `0x007592F8` | `0x001DCB70` | Create the raster and initialize its driver extension |
| 10 | `0x00759310` | `0x001DDAE0` | End camera update |
| 12 | `0x00759318` | `0x001DCF50` | Set up a subraster |
| 20 | `0x00759338` | `0x7F10001C` | Present via the host and advance scripted input |

1. `RwCameraBeginUpdate` at `0x001D9290` jumps through `[cam + 0x18]`.
   The observed plugin wrapper at `0x001EF850` forwards through
   `[cam + *(0x0041B2FC) + 0x10]` to **`0x001D91B0`**. That routine dispatches
   slot 1 with `(0, cam, 0)` using the C calling convention.
2. `0x001DD910` uses `0x001DD7F0` to set up the raster and viewport. It derives
   View from the camera frame and writes Proj to `0x003C0A90`. The two
   `SetTransform` return addresses are `0x001DD9A2` and `0x001DDAAC`. The
   driver tracks the active camera at `0x00759280`. The end callback clears it.
   The guest fields are View at `pDev + 0x0C60`, Proj at `pDev + 0x0CA0`
   and the viewport at `pDev + 0x0EE0`.
   The transform setter ORs `*(0x0035BEB4 + 4 * state)` into `0x0035FB50`.
   The viewport setter copies all 24 bytes and ORs `0x100` into that same word.
3. At `0x001AE732` the garage renderer calls `0x0003FEE0` to render six
   environment faces. `0x0003FE10` saves the camera block beginning at
   `0x004D6670` to `0x004D6850`. The first face looks down +X from
   `(0, 0.81170, 0)` with a square 90° projection and near plane 0.2.
   The restore path copies View back directly and restores Proj through
   `SetTransform` (return `0x00040251`). `0x0004063C` belongs to the separate
   restore helper at `0x000405F0`.
4. The caller begins the main camera at `0x001AE73C` and calls
   `0x00040660(0x004D6170)` at `0x001AE75C`. This reads the **guest device**
   transforms and viewport. Each entry below occupies 64 bytes.

| Guest VA | Matrix |
| --- | --- |
| `0x004D6670` | View, row-major |
| `0x004D66B0` | Proj, row-major |
| `0x004D66F0` | View × Proj |
| `0x004D6730` | Transpose of View × Proj |
| `0x004D6770` | Viewport-dependent matrix |

### Position constants and vertex declarations

The 192 float4 vertex constants start at `0x0035FDF8`. The observed world
and car programs compute clip position with four `dp4` instructions against
**`c[112..115]`**. On scenery these rows are the transpose of View × Proj.
On car meshes they already include the object transform. The car program
uses `c[116..119]` separately for lighting and environment lookup. Those rows
can still describe a wheel in the next scenery draw. A second multiplication
displaces the model. The fixed-function fallback transposes the four rows
once for WGSL matrix storage and uses device transforms when the rows are
zero, unreadable or non-finite. Large finite translations are valid.

`c[96..98]` are shader-dependent. The main eye can remain in `c[108]` during
a cube pass. Identify the camera by the bound color surface and View/Proj.
`B3_DUMP_3D` writes one dump, including device surfaces, streams, VS
object, constants, and the shader sources selected for that draw.

| Selector before `:<path>` | First matching indexed draw |
| --- | --- |
| `4000` | Exact zero-based call number, including invisible passes |
| `4000@0x004D6A00` | Drawable batch on the named surface at or after that call |
| `f2090@0x004D6A00@0x0101DCC1` | On or after present 2090, restricted to that surface and tagged VS |

The VS filter is optional. `data_va` is the first uploaded vertex.
`vertex_offset` records the smallest index in the batch. The index list
preserves the guest values. `frame` counts completed presents, so
`present=2090` and `frame=2089` refer to the same upcoming image.
The VS handle is a pointer tagged in bit 0. The object holds reference
count, flags, instruction count and packet DWORD count at offsets 0, 4,
8 and 12. Each of sixteen declarations at `+0x10 + slot * 16` has stream
at `+4`, byte offset at `+8` and type at `+12`. The packet list begins at
`+0x114`. The world program uses 9 instructions in 38 DWORDs, including
two NV097 `SET_TRANSFORM_PROGRAM` headers. Decode through the final
instruction even when the program spans several packets.

| Stream | Stride | Inputs observed, with byte offsets |
| --- | --- | --- |
| Im2D | 24 | xy at 0, UV at 8, color at 16 |
| Shadow and some scenery | 20 | xyz at 0, UV at 12 |
| Car | 24 | xyz at 0, packed normal at 12, UV at 16 |
| Damaged car, stream 1 | 8 | SHORT2 matrix offsets at 0, BYTE4 weights at 4 |
| World | 28 | xyz at 0, packed normal at 12, color at 16, UV at 20 |
| Sky quad | 24 | xyz at 0, color at 12, UV at 16 |
| Sky dome | 32 | xyz at 0, color at 12, UVs at 16 and 24 |
| Race blur (`0x444`) | 52 | XYZRHW at 0, color at 16, four UV pairs from 20 |

The 32-instruction car VS at `0x0101DCC0` uses `v0` for position,
`v2` for a signed [11:11:10 normal](https://xboxdevwiki.net/NV2A/Vertex_attributes)
and `v9` for UV. The 50-instruction damage VS at `0x0101E000` also
uses `v4` and `v5` with relative constant indexing. The shim reads
both streams at the same base vertex and interleaves them. Color needs
a red/blue swap, while weights keep byte order. The translator decodes
[NV2A instructions](https://xboxdevwiki.net/NV2A/Vertex_Shader) and evaluates
paired MAC and ILU instructions before committing either masked write.
Temporary `r12` aliases `oPos`. The host rasterizer handles perspective
division and viewport mapping, so the XDK scale/bias epilogue using
`c[58]` and `c[59]` is omitted.

The sky dome uses a dynamic vertex buffer. The code at `0x001A9FC5` stores
its handle in `0x004A1CF8` and the index pointer `0x0045BC18` in
`0x004A1CFC`. The allocator at `0x0034FBC0` initializes Common to
`0x01000001` and Data to the low 28 bits of the allocation. The lock path
at `0x00032020` / `0x00032078` writes through `Data | 0x80000000`.
The sampled 8,448 bytes were all zero at the low address and populated at
the high address. Packed mesh buffers with Common = 1 use Data directly.
HLE-created resources carry their mapped address in the resource table.

### Render targets and depth

`0x0003C810` saves the current surfaces from the XDK device. `SetRenderTarget`
preserves the color binding on a null color argument and detaches depth on
a null depth argument. The original back buffer stays available to
`GetBackBuffer`. A frame can include a 64×32 sky texture, six separate
128×128 cube faces, another 128×128 environment surface, the 640×480 scene
at `0x004D6A00` and smaller postprocessing surfaces. The sky draw samples
the earlier color attachment by guest pixel address and dimensions. The
bridge checks for that attachment before reading any guest pixels. It
excludes the current attachment to avoid sampling its own output.
The SDL GPU backend preserves pass order. The 640×480 scene needs
its own sampleable color surface even when its dimensions match the
display. Xbox `Clear` uses `0xF0` for color,
`0x01` for depth and `0x02` for stencil. A `0x03` clear preserves color.

The XDK state table begins at `0x0035FB58`. The NV097 method table at
`0x003A8190` maps slots `0x39` (depth comparison), `0x3B` (blend enable),
`0x3E/0x3F` (source and destination factors) and `0x40` (depth write).
`0x8F` controls depth testing. The eight-vertex car shadow uses a 128×128
DXT5 texture, `0x0302/0x0303` alpha blending and disabled depth writes.

Race also calls `RwD3D8DrawPrimitive` at `0x001D7D30`, which reaches
`0x0034FF30` with three arguments. This uses the non-indexed D3D8 shim.
Both lazy setters (`0x00358FB0` and `0x00359040`) restore a null push
cursor from the ring base at `pDev + 0x24` when the ring is valid.
A live cursor must survive the setters so pending commands stay intact.

### Shaders and screen passes

The game creates the retail objects itself. `material.rs` translates
the instruction packets and the 60-DWORD pixel definition at `[ps + 8]`.
The cache keys include the instruction words and input declaration, or
the combiners and texture modes. A level load can reuse an address.
The bridge keeps the full 192-row vertex bank and the per-draw pixel
constants separate. `SetPixelShader` at `0x0034E790` reloads the packed
C0/C1 values for each stage and the final pair. The XDK constant setter
at `0x0034E9A0` takes the first register in ECX, the number of float4s in
EAX and one pointer on the stack. Mapping nibbles at `+0xE4`, `+0xE8`
and `+0xEC` select the source registers. Register 15 is valid.

The observed car material pairs a paletted albedo with a cube map and
runs eight combiners. The cube parent at `0x01022BA0` has six 128×128
layers starting at Data `0x030C5000`, spaced `0x10000` bytes apart.
The face surface points back to its parent at `+0x14`. Each face renders
into one layer of the same texture with its own depth attachment.
The reflection vector uses all three components of `oT1`. The same
path supports projective UVs, signed V8U8 bump offsets, alpha testing
and linear distance fog. Texture-stage state controls addressing,
filters, mip selection and bias. During impact effects a position-only
program writes `c[96]` to diffuse color. With no pixel shader and
[`COLOROP` disabled at index 12](https://github.com/Cxbx-Reloaded/Cxbx-Reloaded/blob/master/src/core/hle/D3D8/XbD3D8Types.h#L857),
the final combiner forwards diffuse even if the preceding texture is
still bound. The backend pairs texture and sampler slots according to [SDL GPU shader bindings](https://wiki.libsdl.org/SDL3/SDL_CreateGPUShader).
The garage car, Race car, damaged car and scenery programs compiled to
both MSL and SPIR-V with matching resource counts. MSL ran on hardware.
The SPIR-V path has compiler and binding tests.

Race sprites have a FLOAT4 position (type `0x42`), diffuse at byte 16
and UV at byte 20. In the 32-byte case the declared second UV at byte 28
does not fit. The only write to that output is a MOV and the pixel program
samples just stage zero. Skip that write only when the stage is unused.
The program at `0x01022710` adds `c[97]` and multiplies by `c[98]` to
produce screen XY and 24-bit Z. The 48-byte two-texture program at
`0x01021470` receives Z in the same units. Convert both outputs to clip
coordinates using the active surface size and reciprocal W. The fixed
light sprite at FVF `0x144` instead supplies normalized Z. Its
[MODULATE2X](https://learn.microsoft.com/en-us/windows/win32/direct3d9/d3dtextureop)
stage selects texture color for both inputs and forwards texture alpha.

The renderer emits [NV097 methods](https://raw.githubusercontent.com/XboxDev/nxdk/master/lib/pbkit/nv_regs.h)
directly for the last four screen passes. `BEGIN_END` brackets the
draw. `SET_VERTEX_DATA2F_M` supplies texel pairs in `v9..v12` followed
by screen XY in `v0`. The write to `0x1884` commits a vertex. Consume
pending packets before rebinding textures, palettes, shaders, constants or targets.
If the device clears or rewinds its push cursor, discard the old read
boundary. It may fall inside a new packet's floating-point payload.

| Output surface | Size | Inputs and purpose |
| --- | --- | --- |
| `0x004D6A18` | 320×240 | Four samples of `0x004D6A00` extract highlights |
| `0x004D6A30` | 160×120 | Four taps of `0x004D6A18` for the vertical filter |
| `0x004D6A48` | 160×120 | Three taps of `0x004D6A30` for the horizontal filter. Method `0x0210` changes the color address to `0x03090000` without a new SetRenderTarget |
| Back buffer | 640×480 | The screen quad covers y = 16 through 463. The RGB combiner computes `2 × (scene + highlights × c0.a)` before clamping |

Race reads the resulting back buffer four times into the 320×240
surface, then blends offset taps back with a separate mask at speed.
The `0x444` FVF draws use texel coordinates on the linear inputs
and normalized UVs on the mask. The HUD uses the inset viewport.
The final display copy uses the full framebuffer so the viewport
is applied once.

### Reproducing the garage and Race

These inputs assume a saved Profile 1, the default Single Event options and
no controller input. The early A presses advance the intros. Then Start loads
the profile, Down selects Single Event and A selects Race and its defaults.

```sh
cargo xtask codegen --iso "Burnout 3 - Takedown.iso"
cargo build --manifest-path generated/lifted/Cargo.toml -p b3-lifted-runner --quiet
garage='f245:a:12,f295:a:12,f345:a:12,f395:a:12,f445:a:12,f495:a:12,f545:a:12,f595:a:12,f645:a:12,f695:a:12,f745:a:12,f795:a:12,f845:a:12,f895:a:12,f945:a:12,f995:a:12,f1045:a:12,f1095:a:12,f1300:start:15,f1420:start:15,f1540:start:15,f1660:start:15,f1750:down:9,f1800:a:12,f1880:a:12,f1960:a:12'
B3_INPUT_SCRIPT="$garage" B3_DUMP_FRAME=2090:target/garage.ppm \
  B3_DUMP_3D=f2090@0x004D6A00@0x0101DCC1:target/garage-draw.txt B3_EXIT_AFTER_FRAME=2100 ./run.sh
```

In the original indexed trace draw #4000 belonged to a cube face. Draw #4225 was the
main car on `0x004D6A00`, with all six sampled vertices inside the frustum.
Its projection diagonal is `(2.41421, 3.21895)` (45° horizontal FOV, 4:3),
near plane 0.5. The sampled eye is `(-0.47483, 1.14547, 7.54531)`.
The body has a world Y offset of 0.31170. In `c[113].w` the result is
`-0.81365 + 0.31170 × 3.19644 ≈ 0.18270`, which verifies that the object
transform is already present. Use the dump's target, stride and constants to
identify passes if the indices or guest heap addresses change.

To check a vehicle change, use `B3_INPUT_SCRIPT="${garage},f2110:down:9"`
with `B3_DUMP_FRAME=2260:target/garage-alt.ppm` and
`B3_EXIT_AFTER_FRAME=2270`. The second car was a blue Compact Type 2
with gold wheels. The windows ending at 2130 through 2250 held 60 FPS.

To drive the original Compact Type 1, continue with the same profile and
the `garage` variable from above. The right trigger stays held during the race.

```sh
race="${garage},f2110:a:12,f2310:a:12,f2470:start:15,f2600:a:12,f2950:a:12,f3250:a:12,f3600:a:12,f3950:a:12,f4300:a:12,f4650:a:12,f5000:a:12,f5350:a:12,f5700:a:12,f6050:a:12,f6400:a:12,f6850:a:12,f7200:a:12,f7500:rt:12000"
B3_INPUT_SCRIPT="$race" B3_DUMP_FRAME=10400:target/race.ppm \
  B3_DUMP_3D=f10400@0x004D6A00@0x0101DCC1:target/race-draw.txt \
  B3_EXIT_AFTER_FRAME=15510 ./run.sh
```

Race Training is a movie. Check for a live position, lap and speed display
after loading. In the scripted run above, the car was centered at 89 mph on
present 10400. A takedown cutaway at 10700 and impact camera at 11000
returned to the chase view by 11600. The car entered the tunnel at 117 mph
on 14400. The run exited at 15510. Movie duration and draw counts vary.

The filtered car draws at 2090 and 10400 both used a 24-byte stream and
`0x0101E690` as the pixel shader. All six sampled vertices in each draw
were inside the frustum. The uploaded rows matched `c[112..115]` exactly.
The largest difference between those rows and the product of the matrix
at `0x004D6730` with `c[116..119]` was 0.00023 or less. The eyes from
`c[108]` agreed with inverse View to within 0.001 world units.

| Present | Eye | Horizontal FOV | Aspect |
| --- | --- | --- | --- |
| Garage 2090 | (3.28237, 1.14547, 6.81053) | 45° | 4:3 |
| Race 10400 | (5102.84912, 150.37515, 1902.81152) | 90° | 4:3 |

A temporary count at material selection recorded 302 successful resolutions
in 302 attempts at 2090, including 16 with a cubemap. Across 11 sampled
Race frames from 10100 to 15100 it recorded 9,897 successes in 9,897
attempts, including 347 with a cubemap. This excludes Im2D. Other
declarations and texture modes can still select the fallback.

Draw #433278 landed on the cubemap surface `0x01022C00` in an earlier run.
On a different run the surface filter selected a 28-byte scenery draw at
index 433278 on frame 11187. Both the garage and Race samples used color
`0x004D6A00`, depth `0x7032F040` and a 640×480 viewport. This chase
projection has diagonal `(1.00000, 1.33333)` (90° horizontal FOV, 4:3),
near plane 0.5. A separate starting-grid sample had `(1.73205, 2.30940)`
(60° horizontal FOV). The view changes as the car moves.

For that chase draw, `c[112..115]` matched `0x004D6730` and the uploaded
matrix exactly at dump precision. Its last column was
`(-3724.48535, -6.94896, 4065.85278, 4066.14966)`. All six sampled
vertices were inside the frustum. The large translations are necessary.
The old cutoff of 100 discarded a valid matrix. `c[108].xyz` was
`(5142.87402, 150.47353, 1984.24951)`, about 0.43 units from the inverse
View origin in this moving sample. Use the position dot products for clipping.

### Race frame time

Regenerate once after updating the recompiler. An existing runner can still
use the old compiler settings until `./run.sh --codegen` or the two Cargo
commands above run. Subsequent shim changes need only `./run.sh --build`.

- The generated dev profile compiles the graphics and audio paths with
  optimizations. Race samples showed substantial time in guest reads and
  writes inside the simulation and rendering loops. Eight entry points
  select their containing shards. Four use level 2 and four use level 1.
  At level 2 the compiler crashed in loop analysis on the shard containing
  `0x00110AD0`. Level 1 built and ran successfully. Naga runs at level 2.
  The SDL backend compiles and reflects one validated module per shader.
- The same samples identified tight loops in scene submission and the
  decoder called through `0x003019D6`. The generator puts these lifted
  functions in `b3-lifted-hot` at level 3, preserving the other functions'
  module assignments. Each function still has a single dispatch entry.
- Indexed draws upload the range between their smallest and largest
  index, using the same base on the damage stream. Logical vertex and index
  buffers share a 16-byte-aligned staging area. One
  [cycled GPU buffer upload](https://wiki.libsdl.org/SDL3/SDL_UploadToGPUBuffer)
  publishes the ranges in draw order. The bridge releases the ranges after
  presentation.
- Repeated binds reuse a scratch buffer. For chains up to 64 KiB the cache
  compares the original bytes and palette before decoding. Larger textures
  retain the existing sampled content hash. The bridge queues all uploads
  ahead of rendering. If two cars use the same P8 image with different
  palettes, each version needs a separate texture until presentation.
  On one run at frame 11430, `0x02AD6B80` used palettes `0x02AF7000`,
  `0x02AF7480` and `0x02AF6B80`. A second run can allocate different
  addresses. Versions can be reused after presentation. Render targets
  and cube faces still use GPU attachments.

For timing, use the same saved profile and `race` script as above. Run one
instance at a time with captures disabled. The dummy output driver keeps
the audio mixer running without playing sound.

```sh
SDL_AUDIO_DRIVER=dummy B3_PERF=1 B3_INPUT_SCRIPT="$race" \
  B3_EXIT_AFTER_FRAME=15600 ./run.sh >target/race-perf.log 2>&1
```

Each `PERF f=` line covers 30 presentations. `frame_ms` includes game work
between presents. `present_ms` includes waiting for the display in `acq`.
`p95_ms` and `max_ms` show slow frames within that window. `draws`, `buf`
and `geom_kb` are totals. To compare frames 10231–10800, use the 19 rows
ending at 10260 through 10800 and divide 1000 by the mean `frame_ms`.
Check the draw counts and scene before comparing because loading time varies.

Local SDL_GPU measurements used the generated dev runner with Metal,
a 640×480 display surface and the dummy audio driver. Both builds ran the
game's camera, reflective car materials and Race speed blur. The baseline
was taken after bringing up those passes, before optimizing the runner
and uploads. The same input script reached slightly different points in
the race in each run, as the draw counts show.

| Presents 10231–10800 | Mean frame time | FPS | Draws per frame | Copy time per frame | Display wait per frame |
| --- | ---: | ---: | ---: | ---: | ---: |
| Before optimization | 152.27 ms | 6.57 | 1,132 | 3.83 ms | 0.03 ms |
| Optimized | 16.67 ms | 60.00 | 1,190 | 0.11 ms | 6.97 ms |

`copy` measures CPU time preparing and recording the copy pass. The wait
for the display accounts for much of the optimized present time. A separate
comparison measured the effect of retaining palettes. In the window ending at 10200 both
runs issued 40,875 draws. Texture uploads fell from 142 (71 MiB) to 2
(1 MiB) when the bridge retained simultaneous palette variants.

The garage averaged 60.0 FPS over presents 2011–2130. Its preceding
loading window reached 41.16 ms for one frame. The transition into Race
uploaded 720 textures over presents 9901–9930 and peaked at 70.47 ms.
After that, the 5,670 presentations from 9931 through 15600 averaged
59.99 FPS. The slowest 30-frame window averaged 57.7 FPS. The longest
single interval was 33.23 ms in the window ending at 11280. These
measurements include display pacing and apply to this run and backend.

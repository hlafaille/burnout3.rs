# Custom EA Trax Design

Burnout 3's soundtrack ("EA Trax") is one of the best candidates for host-side modding because `b3-xbox-dsound` already mixes stereo `f32` audio on the host (`AudioMixer` at 48 kHz into `SDL_AudioStream`).

**Current status:** design + manifest schema (`EaTraxSpec`) only. No hooks wired yet.

---

## 1. What Is Already Verified in This Repo

From `docs/RE_NOTES.md` and `crates/b3-xbox-dsound/`:
- Retail soundtrack bank: **`D:\tracks\_EATrax1.xwb`** (Xbox XACT WaveBank v1–v3, `"WBND"` magic).
- Header parser already implemented: `b3-xbox-dsound::xwb::parse_xwb_header` (`XwbBank`, `XwbEntry`).
- Stream pump function in lifted code: **`0x001CEB10`** (`audio_stream_pump_001ceb10`), which streams `D:\tracks\_EATrax1.xwb` & `D:\ovid\movie.xwb`.
- DirectSound stream creation: **`0x002F7479`** (`DirectSoundCreateStream`, 44.1 kHz, 2ch, 16-bit PCM).
- Host mixer: `b3-xbox-dsound::AudioMixer` (`MAX_VOICES` = 64, 48 kHz stereo `f32`).
- Existing `b3-xbox-dsound` already decodes Xbox IMA ADPCM (`0x0069`) and uncompressed PCM (`0x0001`).

---

## 2. Two Implementation Tiers

### Tier A — Replacing `_EATrax1.xwb` (VFS Overlay)
- Drop a repacked `.xwb` under `mods/<id>/assets/_EATrax1.xwb` and declare an `[[overlays]]` rule targeting `D:\tracks\_EATrax1.xwb`.
- Works as soon as the `b3-xiso::VirtualFileSystem` overlay exists.
- Limitation: users have to pack Xbox WaveBanks / ADPCM externally, and stock track count/titles remain fixed.

### Tier B — Native Custom EA Trax (Drop-In Audio Files + Appended Playlist)
The ideal user experience: drop `.ogg` / `.flac` / `.wav` / `.mp3` files into a mod folder and declare them in `mod.toml`:

```toml
[[ea_trax]]
id = "custom_anthem"
title = "Redline Anthem"
artist = "The Test Band"
album = "Demo EP"
audio_asset = "music/redline.ogg"
gain = 0.85
enabled_in_race = true
enabled_in_menu = true
```

Or even simpler later: a zero-config drop folder like `mods/ea_trax/*.ogg` that auto-reads ID3/Vorbis tags and synthesizes `EaTraxSpec` entries.

How the host runtime would play them **without packing `.xwb` or Xbox ADPCM**:
1. **Pure-Rust audio decoding:** decode host audio files (e.g. via pure-Rust decoders such as `symphonia` — keeping the zero-C portability invariant intact!) into resampled 48 kHz stereo PCM/`f32` streamed chunks.
2. **Host mixer injection:** reserve a dedicated music voice in `b3-xbox-dsound::AudioMixer` so custom EA Trax mixes cleanly alongside SFX, respects volume/headroom, and pauses/ducks on menu/pause/crash events.
3. **Playlist hook:** hook the game's EA Trax track selector (to be mapped around callers of `0x001CEB10` once live gameplay bringup reaches races & the EA Trax menu):
   - When the game selects a **stock** song index, play normally from `_EATrax1.xwb` (unless replaced by `replaces = "..."`).
   - When it selects a **custom** song index, mute/suppress the stock stream pump for that track and feed the host-decoded audio stream instead; notify the game when the song finishes so it advances to the next track seamlessly.
4. **Menu / Now-Playing UI:**
   - Either inject custom `title` / `artist` entries into the EA Trax menu table (once mapped), **or** render a matching clean now-playing popup via `b3-rw-shim::driver_xbox::xb2drend` (works immediately even before menu table RE is complete).
5. **Savegame safety:** store custom EA Trax enable/disable toggles in a sidecar file under `U:\b3-mods\ea_trax.toml` so vanilla `U:\` profile saves stay untouched and uncorrupted.

---

## 3. Lua API Integration (Planned)

Once `b3-mods` Lua scripting is live:
```lua
b3.on("trax_change", function(track_id, title, artist) end)
b3.trax.skip()
b3.trax.current() --> { id, title, artist, position_sec, duration_sec }
b3.trax.set_volume(0.8)
```

---

## 4. Open RE Items for EA Trax

To be mapped once `b3-lifted-runner` reaches the EA Trax menu & live racing:
1. Track table location in `default.xbe` (count, title/artist string pointers, XWB entry index, menu/race eligibility flags).
2. Callers of `audio_stream_pump_001ceb10` and how end-of-track transitions trigger the next song.
3. Where the game stores the user's on/off toggles for each song and how "skip track" (controller button) dispatches.
4. Whether EA Trax uses a separate volume ducking factor during Stricker/DJ voiceovers, crashes, or pause menus.

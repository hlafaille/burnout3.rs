//! Planned host-to-script API surface and data declarations for `b3-mods`.
//!
//! Nothing in this module is wired into `b3-runtime`, `b3-xiso`, or `b3-rw-shim`
//! yet. These types establish the contract that the future mod loader and Lua
//! runtime will implement.

use serde::{Deserialize, Serialize};

use crate::script::ScriptError;

/// Opt-in permissions declared in a mod's `mod.toml`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModCapabilities {
    /// May override read-only `D:\` files via the future VFS overlay layer.
    #[serde(default)]
    pub vfs_override: bool,
    /// May submit custom 2D/HUD draw commands through the RW 2D renderer.
    #[serde(default)]
    pub hud_draw_2d: bool,
    /// May read/override controller input state.
    #[serde(default)]
    pub input_hook: bool,
    /// May read/override the active camera transform.
    #[serde(default)]
    pub camera_hook: bool,
    /// May trigger or adjust audio playback/volume.
    #[serde(default)]
    pub audio_hook: bool,
    /// May write to guest RAM (high-trust / unsafe capability, disabled by default).
    #[serde(default)]
    pub guest_memory_write: bool,
}

/// Maps a file inside a mod package onto a normalized Xbox VFS target path.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverlayRule {
    /// Relative path inside the mod directory.
    pub source: String,
    /// Guest Xbox path to override (e.g. `D:\tracks\...` or `D:\Sound\...`).
    pub target: String,
}

/// Declarative metadata for a custom vehicle slot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CarSlotSpec {
    /// Unique mod-scoped car identifier (slug).
    pub id: String,
    /// Display name shown in menus/debug UI.
    pub name: String,
    /// Optional relative path to replacement or new geometry (e.g. glTF or RW clump).
    #[serde(default)]
    pub model_asset: Option<String>,
    /// Optional relative path to texture dictionary or image bundle.
    #[serde(default)]
    pub texture_asset: Option<String>,
    /// Optional base Burnout 3 vehicle class/archetype to clone defaults from.
    #[serde(default)]
    pub class_slot: Option<String>,
    /// Optional existing stock car ID to replace instead of appending a new slot.
    #[serde(default)]
    pub replaces: Option<String>,
}

/// Declarative metadata for a custom track / level slot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackSpec {
    /// Unique mod-scoped track identifier (slug).
    pub id: String,
    /// Display name shown in menus/debug UI.
    pub name: String,
    /// Optional relative path to visual world geometry (e.g. glTF or RW world stream).
    #[serde(default)]
    pub world_asset: Option<String>,
    /// Optional relative path to collision/spline/spawn metadata.
    #[serde(default)]
    pub collision_asset: Option<String>,
    /// Optional default lap count.
    #[serde(default)]
    pub laps: Option<u32>,
    /// Optional existing stock track ID to replace instead of adding a new slot.
    #[serde(default)]
    pub replaces: Option<String>,
}

/// Declarative metadata for a custom EA Trax soundtrack entry.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EaTraxSpec {
    /// Unique mod-scoped song identifier (slug).
    pub id: String,
    /// Song title shown in the EA Trax menu / now-playing popup.
    pub title: String,
    /// Artist name shown in the EA Trax menu / now-playing popup.
    pub artist: String,
    /// Optional album name shown in the EA Trax menu.
    #[serde(default)]
    pub album: Option<String>,
    /// Relative path inside the mod package to the audio file (e.g. `music/song.ogg`).
    pub audio_asset: String,
    /// Optional relative path to cover art / thumbnail image.
    #[serde(default)]
    pub art_asset: Option<String>,
    /// Optional existing stock EA Trax index/ID to replace instead of appending.
    #[serde(default)]
    pub replaces: Option<String>,
    /// Whether the song is eligible in both menus and racing (`true` by default).
    #[serde(default = "default_true")]
    pub enabled_in_race: bool,
    /// Whether the song is eligible in menus (`true` by default).
    #[serde(default = "default_true")]
    pub enabled_in_menu: bool,
    /// Optional gain multiplier (e.g. `1.0` = nominal, `0.8` = slightly quieter).
    #[serde(default)]
    pub gain: Option<f32>,
}

fn default_true() -> bool {
    true
}

/// Planned lifecycle and interception hook points inside the host runtime.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HookPoint {
    /// Invoked once after mod discovery and before guest entry point dispatch.
    OnBoot,
    /// Invoked once per presented frame (`D3DDevice_Swap`).
    OnFrame,
    /// Invoked before an Xbox VFS read resolves against `D:\`.
    OnVfsLookup,
    /// Invoked after a RenderWare texture dictionary or texture header loads.
    OnTextureLoad,
    /// Invoked after a RenderWare clump (`RpClump`) loads.
    OnClumpLoad,
    /// Invoked after a RenderWare world (`RpWorld`) loads.
    OnWorldLoad,
    /// Invoked during controller polling (`XInputGetState`).
    OnInputPoll,
    /// Invoked when a race or crash event starts.
    OnEventStart,
    /// Invoked when a race or crash event ends.
    OnEventEnd,
    /// Invoked cleanly during host shutdown.
    OnShutdown,
}

/// High-level event payload delivered to scripting callbacks in the future runtime.
#[derive(Clone, Debug, PartialEq)]
pub enum ScriptEvent {
    Boot,
    Frame {
        frame_index: u64,
        dt_seconds: f32,
    },
    TextureLoaded {
        texture_va: u32,
        width: u32,
        height: u32,
    },
    ClumpLoaded {
        clump_va: u32,
    },
    WorldLoaded {
        world_va: u32,
    },
    EventStarted {
        name: String,
    },
    EventEnded {
        name: String,
    },
    Shutdown,
}

/// Trait representing the host services exposed to a scripting engine.
///
/// Future implementation will back this with `b3-xiso::VirtualFileSystem`,
/// `b3-rw-shim`, `b3-xbox-dsound`, `b3-xbox-xpp`, and `b3-runtime::DispatchTable`.
pub trait ModHostApi: Send {
    /// Emits a structured log line tagged with the calling mod ID.
    fn log(&mut self, mod_id: &str, message: &str);

    /// Returns the total number of frames presented so far.
    fn frame_count(&self) -> u64;

    /// Checks whether a normalized Xbox VFS path exists.
    fn vfs_exists(&self, xbox_path: &str) -> Result<bool, ScriptError>;

    /// Reads a read-only asset file from the VFS (subject to mod capabilities).
    fn vfs_read_all(&self, mod_id: &str, xbox_path: &str) -> Result<Vec<u8>, ScriptError>;
}

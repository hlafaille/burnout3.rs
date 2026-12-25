//! `b3-mods` — future modding framework, Lua scripting host, and custom
//! car/track registration crate for *Burnout 3: Takedown* (`burnout-decomp`).
//!
//! # Current Status
//!
//! This crate is currently **bootstrapped only**: it defines the manifest
//! schema, pure metadata registry, conflict detection, and planned trait
//! boundaries for scripting and host integration. **No hooks are wired into
//! `b3-runtime`, `b3-xiso`, `b3-rw-shim`, or `bins/burnout3` yet.**
//!
//! See `crates/b3-mods/docs/README.md` for the full architectural research
//! dump, verified hook points, Lua VM trade-offs, RenderWare asset findings,
//! and phased implementation roadmap.

pub mod api;
pub mod manifest;
pub mod registry;
pub mod script;

pub use api::{
    CarSlotSpec, EaTraxSpec, HookPoint, ModCapabilities, ModHostApi, OverlayRule, ScriptEvent,
    TrackSpec,
};
pub use manifest::{MOD_API_VERSION, ManifestError, ModManifest};
pub use registry::{ModConflict, ModRegistry, RegistryError};
pub use script::{ScriptEngine, ScriptError, ScriptValue, UnimplementedScriptEngine};

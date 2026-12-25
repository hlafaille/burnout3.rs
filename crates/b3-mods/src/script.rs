//! Script engine abstraction for `b3-mods`.
//!
//! No Lua VM crate is linked yet — see `crates/b3-mods/docs/LUA_API_DESIGN.md`
//! for the pure-Rust (`piccolo`) vs optional feature-gated (`mlua`) evaluation.

use thiserror::Error;

use crate::api::{ModHostApi, ScriptEvent};

/// Minimal runtime value representation across the Rust <-> script boundary.
#[derive(Clone, Debug, PartialEq)]
pub enum ScriptValue {
    Nil,
    Bool(bool),
    Int(i64),
    Float(f64),
    String(String),
}

/// Errors produced by a script engine backend.
#[derive(Debug, Error)]
pub enum ScriptError {
    #[error("no script backend compiled in yet (requested: {operation})")]
    NotImplemented { operation: &'static str },
    #[error("permission denied for mod `{mod_id}`: missing capability `{capability}`")]
    PermissionDenied {
        mod_id: String,
        capability: &'static str,
    },
    #[error("script runtime error in mod `{mod_id}`: {message}")]
    Runtime { mod_id: String, message: String },
    #[error("script budget exceeded in mod `{mod_id}`")]
    BudgetExceeded { mod_id: String },
}

/// Interface implemented by any future Lua (or alternate) scripting backend.
pub trait ScriptEngine: Send {
    /// Human-readable backend name (e.g. `"piccolo"`, `"mlua-lua54"`, `"unimplemented"`).
    fn backend_name(&self) -> &'static str;

    /// Loads and initializes a mod's entry script source.
    fn load_mod_script(
        &mut self,
        mod_id: &str,
        script_source: &str,
        host: &mut dyn ModHostApi,
    ) -> Result<(), ScriptError>;

    /// Dispatches a lifecycle or gameplay event to all loaded scripts.
    fn dispatch_event(
        &mut self,
        event: &ScriptEvent,
        host: &mut dyn ModHostApi,
    ) -> Result<(), ScriptError>;

    /// Unloads a mod and drops its script state.
    fn unload_mod(&mut self, mod_id: &str) -> Result<(), ScriptError>;
}

/// Explicit placeholder backend that refuses to silently no-op.
#[derive(Clone, Copy, Debug, Default)]
pub struct UnimplementedScriptEngine;

impl ScriptEngine for UnimplementedScriptEngine {
    fn backend_name(&self) -> &'static str {
        "unimplemented"
    }

    fn load_mod_script(
        &mut self,
        _mod_id: &str,
        _script_source: &str,
        _host: &mut dyn ModHostApi,
    ) -> Result<(), ScriptError> {
        Err(ScriptError::NotImplemented {
            operation: "load_mod_script",
        })
    }

    fn dispatch_event(
        &mut self,
        _event: &ScriptEvent,
        _host: &mut dyn ModHostApi,
    ) -> Result<(), ScriptError> {
        Err(ScriptError::NotImplemented {
            operation: "dispatch_event",
        })
    }

    fn unload_mod(&mut self, _mod_id: &str) -> Result<(), ScriptError> {
        Err(ScriptError::NotImplemented {
            operation: "unload_mod",
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct DummyHost;

    impl ModHostApi for DummyHost {
        fn log(&mut self, _mod_id: &str, _message: &str) {}
        fn frame_count(&self) -> u64 {
            0
        }
        fn vfs_exists(&self, _xbox_path: &str) -> Result<bool, ScriptError> {
            Ok(false)
        }
        fn vfs_read_all(&self, mod_id: &str, _xbox_path: &str) -> Result<Vec<u8>, ScriptError> {
            Err(ScriptError::PermissionDenied {
                mod_id: mod_id.to_owned(),
                capability: "vfs_override",
            })
        }
    }

    #[test]
    fn unimplemented_engine_returns_explicit_errors() {
        let mut engine = UnimplementedScriptEngine;
        let mut host = DummyHost;
        assert_eq!(engine.backend_name(), "unimplemented");
        assert!(matches!(
            engine.load_mod_script("demo", "return 1", &mut host),
            Err(ScriptError::NotImplemented {
                operation: "load_mod_script"
            })
        ));
        assert!(matches!(
            engine.dispatch_event(&ScriptEvent::Boot, &mut host),
            Err(ScriptError::NotImplemented {
                operation: "dispatch_event"
            })
        ));
        assert!(matches!(
            engine.unload_mod("demo"),
            Err(ScriptError::NotImplemented {
                operation: "unload_mod"
            })
        ));
    }
}

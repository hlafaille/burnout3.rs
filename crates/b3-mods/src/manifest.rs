//! Declarative `mod.toml` manifest schema and validation for `b3-mods`.

use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::api::{CarSlotSpec, EaTraxSpec, ModCapabilities, OverlayRule, TrackSpec};

/// Current modding API schema version expected by this crate.
pub const MOD_API_VERSION: u32 = 1;

/// Errors returned when loading or validating a [`ModManifest`].
#[derive(Debug, Error)]
pub enum ManifestError {
    #[error("failed to read manifest `{path}`: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to parse TOML manifest: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("invalid manifest field `{field}`: {reason}")]
    Invalid {
        field: &'static str,
        reason: String,
    },
    #[error("unsupported api_version {found} (this build supports {supported})")]
    UnsupportedApiVersion { found: u32, supported: u32 },
}

fn default_api_version() -> u32 {
    MOD_API_VERSION
}

/// Top-level descriptor loaded from a mod's `mod.toml`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ModManifest {
    /// Stable unique identifier (lowercase ASCII, digits, `-`, `_`).
    pub id: String,
    /// Human-readable display name.
    pub name: String,
    /// Mod version string (semver recommended).
    pub version: String,
    /// Optional author or team name.
    #[serde(default)]
    pub author: String,
    /// Optional short description.
    #[serde(default)]
    pub description: String,
    /// Target `b3-mods` API version.
    #[serde(default = "default_api_version")]
    pub api_version: u32,
    /// Load-order priority (higher values override lower values on conflict).
    #[serde(default)]
    pub priority: i32,
    /// Optional relative path to the mod's Lua entry script (e.g. `scripts/main.lua`).
    #[serde(default)]
    pub entry_script: Option<String>,
    /// Explicit capability flags requested by this mod.
    #[serde(default)]
    pub capabilities: ModCapabilities,
    /// Asset overlay rules mapping mod-local files onto Xbox VFS paths (`D:\...`).
    #[serde(default)]
    pub overlays: Vec<OverlayRule>,
    /// Custom vehicle slot declarations.
    #[serde(default)]
    pub cars: Vec<CarSlotSpec>,
    /// Custom level/track declarations.
    #[serde(default)]
    pub tracks: Vec<TrackSpec>,
    /// Custom EA Trax soundtrack entries.
    #[serde(default)]
    pub ea_trax: Vec<EaTraxSpec>,
}

impl ModManifest {
    /// Parses a `mod.toml` string and validates all invariants.
    pub fn parse_toml(source: &str) -> Result<Self, ManifestError> {
        let manifest: Self = toml::from_str(source)?;
        manifest.validate()?;
        Ok(manifest)
    }

    /// Reads, parses, and validates a `mod.toml` file from disk.
    pub fn load_toml(path: impl AsRef<Path>) -> Result<Self, ManifestError> {
        let path_ref = path.as_ref();
        let text = fs::read_to_string(path_ref).map_err(|source| ManifestError::Io {
            path: path_ref.display().to_string(),
            source,
        })?;
        Self::parse_toml(&text)
    }

    /// Validates identifier syntax, API version, relative paths, and item declarations.
    pub fn validate(&self) -> Result<(), ManifestError> {
        if self.api_version != MOD_API_VERSION {
            return Err(ManifestError::UnsupportedApiVersion {
                found: self.api_version,
                supported: MOD_API_VERSION,
            });
        }
        validate_slug("id", &self.id)?;
        if self.name.trim().is_empty() {
            return Err(ManifestError::Invalid {
                field: "name",
                reason: "must not be empty".to_owned(),
            });
        }
        if self.version.trim().is_empty() {
            return Err(ManifestError::Invalid {
                field: "version",
                reason: "must not be empty".to_owned(),
            });
        }
        if let Some(script) = &self.entry_script {
            validate_safe_rel_path("entry_script", script)?;
        }
        for overlay in &self.overlays {
            validate_safe_rel_path("overlays.source", &overlay.source)?;
            if overlay.target.trim().is_empty() {
                return Err(ManifestError::Invalid {
                    field: "overlays.target",
                    reason: "must not be empty".to_owned(),
                });
            }
        }
        for car in &self.cars {
            validate_slug("cars.id", &car.id)?;
            if car.name.trim().is_empty() {
                return Err(ManifestError::Invalid {
                    field: "cars.name",
                    reason: "must not be empty".to_owned(),
                });
            }
            if let Some(model) = &car.model_asset {
                validate_safe_rel_path("cars.model_asset", model)?;
            }
            if let Some(tex) = &car.texture_asset {
                validate_safe_rel_path("cars.texture_asset", tex)?;
            }
        }
        for track in &self.tracks {
            validate_slug("tracks.id", &track.id)?;
            if track.name.trim().is_empty() {
                return Err(ManifestError::Invalid {
                    field: "tracks.name",
                    reason: "must not be empty".to_owned(),
                });
            }
            if let Some(world) = &track.world_asset {
                validate_safe_rel_path("tracks.world_asset", world)?;
            }
            if let Some(collision) = &track.collision_asset {
                validate_safe_rel_path("tracks.collision_asset", collision)?;
            }
        }
        for song in &self.ea_trax {
            validate_slug("ea_trax.id", &song.id)?;
            if song.title.trim().is_empty() {
                return Err(ManifestError::Invalid {
                    field: "ea_trax.title",
                    reason: "must not be empty".to_owned(),
                });
            }
            if song.artist.trim().is_empty() {
                return Err(ManifestError::Invalid {
                    field: "ea_trax.artist",
                    reason: "must not be empty".to_owned(),
                });
            }
            validate_safe_rel_path("ea_trax.audio_asset", &song.audio_asset)?;
            if let Some(art) = &song.art_asset {
                validate_safe_rel_path("ea_trax.art_asset", art)?;
            }
            if let Some(gain) = song.gain
                && (!gain.is_finite() || gain < 0.0)
            {
                return Err(ManifestError::Invalid {
                    field: "ea_trax.gain",
                    reason: "must be a finite non-negative number".to_owned(),
                });
            }
        }
        Ok(())
    }
}

fn validate_slug(field: &'static str, value: &str) -> Result<(), ManifestError> {
    if value.is_empty() {
        return Err(ManifestError::Invalid {
            field,
            reason: "must not be empty".to_owned(),
        });
    }
    let valid = value
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_');
    if !valid {
        return Err(ManifestError::Invalid {
            field,
            reason: format!("`{value}` must contain only lowercase ASCII, digits, '-', or '_'"),
        });
    }
    Ok(())
}

fn validate_safe_rel_path(field: &'static str, path: &str) -> Result<(), ManifestError> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err(ManifestError::Invalid {
            field,
            reason: "path must not be empty".to_owned(),
        });
    }
    if trimmed.starts_with('/') || trimmed.starts_with('\\') || trimmed.contains(':') {
        return Err(ManifestError::Invalid {
            field,
            reason: format!("`{path}` must be a relative path inside the mod directory"),
        });
    }
    if trimmed
        .replace('\\', "/")
        .split('/')
        .any(|seg| seg == "..")
    {
        return Err(ManifestError::Invalid {
            field,
            reason: format!("`{path}` must not contain parent-directory traversal (`..`)"),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_mod_manifest_with_overlays_cars_and_tracks() {
        let toml_src = r#"
id = "neon_pack"
name = "Neon Pack"
version = "0.1.0"
author = "Modder"
priority = 10
entry_script = "scripts/main.lua"

[capabilities]
vfs_override = true
hud_draw_2d = true

[[overlays]]
source = "assets/car_custom.txd"
target = 'D:\vehicles\car01.txd'

[[cars]]
id = "custom_coupe"
name = "Custom Coupe"
model_asset = "cars/coupe/model.glb"
texture_asset = "cars/coupe/textures.txd"
class_slot = "coupe"

[[tracks]]
id = "midnight_dock"
name = "Midnight Dock"
world_asset = "tracks/dock/world.glb"
collision_asset = "tracks/dock/collision.toml"
laps = 3

[[ea_trax]]
id = "custom_anthem"
title = "Redline Anthem"
artist = "The Test Band"
audio_asset = "music/redline.ogg"
gain = 0.85
"#;

        let manifest = ModManifest::parse_toml(toml_src).expect("manifest should parse");
        assert_eq!(manifest.id, "neon_pack");
        assert_eq!(manifest.api_version, MOD_API_VERSION);
        assert_eq!(manifest.priority, 10);
        assert!(manifest.capabilities.vfs_override);
        assert!(manifest.capabilities.hud_draw_2d);
        assert!(!manifest.capabilities.guest_memory_write);
        assert_eq!(manifest.overlays.len(), 1);
        assert_eq!(manifest.cars.len(), 1);
        assert_eq!(manifest.tracks.len(), 1);
        assert_eq!(manifest.tracks[0].laps, Some(3));
        assert_eq!(manifest.ea_trax.len(), 1);
        assert_eq!(manifest.ea_trax[0].title, "Redline Anthem");
        assert!(manifest.ea_trax[0].enabled_in_race);
        assert!(manifest.ea_trax[0].enabled_in_menu);
    }

    #[test]
    fn rejects_parent_traversal_and_invalid_ids() {
        let bad_path = r#"
id = "bad_mod"
name = "Bad"
version = "0.1.0"
entry_script = "../escape.lua"
"#;
        assert!(ModManifest::parse_toml(bad_path).is_err());

        let bad_id = r#"
id = "Bad Mod!"
name = "Bad"
version = "0.1.0"
"#;
        assert!(ModManifest::parse_toml(bad_id).is_err());

        let bad_api = r#"
id = "future_mod"
name = "Future"
version = "0.1.0"
api_version = 999
"#;
        assert!(matches!(
            ModManifest::parse_toml(bad_api),
            Err(ManifestError::UnsupportedApiVersion { found: 999, .. })
        ));
    }
}

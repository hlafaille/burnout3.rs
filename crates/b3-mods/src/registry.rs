//! Pure in-memory registry for validated [`ModManifest`] entries, deterministic
//! load-order sorting, and conflict detection across VFS overlays, cars, and tracks.

use std::collections::HashMap;

use thiserror::Error;

use crate::manifest::ModManifest;

/// Errors returned when adding a mod to [`ModRegistry`].
#[derive(Debug, Error)]
pub enum RegistryError {
    #[error("duplicate mod id `{0}`")]
    DuplicateModId(String),
}

/// Describes a collision between two loaded mods.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModConflict {
    /// Two mods override the same normalized Xbox VFS path.
    OverlayTarget {
        target: String,
        winner_mod: String,
        shadowed_mod: String,
    },
    /// Two mods declare the same custom car ID.
    CarId {
        car_id: String,
        first_mod: String,
        second_mod: String,
    },
    /// Two mods declare the same custom track ID.
    TrackId {
        track_id: String,
        first_mod: String,
        second_mod: String,
    },
    /// Two mods declare the same custom EA Trax song ID.
    EaTraxId {
        trax_id: String,
        first_mod: String,
        second_mod: String,
    },
}

/// Pure metadata registry holding enabled mods in deterministic priority order.
#[derive(Clone, Debug, Default)]
pub struct ModRegistry {
    mods: Vec<ModManifest>,
}

impl ModRegistry {
    /// Creates an empty registry.
    pub fn new() -> Self {
        Self { mods: Vec::new() }
    }

    /// Registers a validated [`ModManifest`], rejecting duplicate mod IDs.
    ///
    /// Entries are kept sorted by `(priority ascending, id ascending)` so that
    /// later entries take precedence when resolving conflicts.
    pub fn register(&mut self, manifest: ModManifest) -> Result<(), RegistryError> {
        if self.mods.iter().any(|m| m.id == manifest.id) {
            return Err(RegistryError::DuplicateModId(manifest.id));
        }
        self.mods.push(manifest);
        self.mods
            .sort_by(|a, b| a.priority.cmp(&b.priority).then_with(|| a.id.cmp(&b.id)));
        Ok(())
    }

    /// Returns registered mods in ascending load order (last wins on overlays).
    pub fn mods(&self) -> &[ModManifest] {
        &self.mods
    }

    /// Computes non-fatal conflicts (shadowed overlays, duplicate car/track IDs).
    pub fn detect_conflicts(&self) -> Vec<ModConflict> {
        let mut conflicts = Vec::new();
        let mut overlay_owner: HashMap<String, String> = HashMap::new();
        let mut car_owner: HashMap<String, String> = HashMap::new();
        let mut track_owner: HashMap<String, String> = HashMap::new();
        let mut trax_owner: HashMap<String, String> = HashMap::new();

        for m in &self.mods {
            for overlay in &m.overlays {
                let normalized = normalize_target_key(&overlay.target);
                if let Some(prev) = overlay_owner.insert(normalized.clone(), m.id.clone()) {
                    conflicts.push(ModConflict::OverlayTarget {
                        target: normalized,
                        winner_mod: m.id.clone(),
                        shadowed_mod: prev,
                    });
                }
            }
            for car in &m.cars {
                if let Some(prev) = car_owner.get(&car.id) {
                    conflicts.push(ModConflict::CarId {
                        car_id: car.id.clone(),
                        first_mod: prev.clone(),
                        second_mod: m.id.clone(),
                    });
                } else {
                    car_owner.insert(car.id.clone(), m.id.clone());
                }
            }
            for track in &m.tracks {
                if let Some(prev) = track_owner.get(&track.id) {
                    conflicts.push(ModConflict::TrackId {
                        track_id: track.id.clone(),
                        first_mod: prev.clone(),
                        second_mod: m.id.clone(),
                    });
                } else {
                    track_owner.insert(track.id.clone(), m.id.clone());
                }
            }
            for song in &m.ea_trax {
                if let Some(prev) = trax_owner.get(&song.id) {
                    conflicts.push(ModConflict::EaTraxId {
                        trax_id: song.id.clone(),
                        first_mod: prev.clone(),
                        second_mod: m.id.clone(),
                    });
                } else {
                    trax_owner.insert(song.id.clone(), m.id.clone());
                }
            }
        }

        conflicts
    }
}

fn normalize_target_key(raw: &str) -> String {
    raw.trim().replace('\\', "/").to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_mod(id: &str, priority: i32, overlay_target: &str) -> ModManifest {
        let src = format!(
            r#"
id = "{id}"
name = "{id}"
version = "0.1.0"
priority = {priority}

[[overlays]]
source = "a.bin"
target = '{overlay_target}'
"#
        );
        ModManifest::parse_toml(&src).unwrap()
    }

    #[test]
    fn sorts_by_priority_and_reports_shadowed_overlay_conflicts() {
        let mut reg = ModRegistry::new();
        reg.register(sample_mod("high_mod", 20, r"D:\tracks\foo.bin"))
            .unwrap();
        reg.register(sample_mod("low_mod", 1, r"d:/TRACKS/FOO.BIN"))
            .unwrap();

        let order: Vec<&str> = reg.mods().iter().map(|m| m.id.as_str()).collect();
        assert_eq!(order, vec!["low_mod", "high_mod"]);

        let conflicts = reg.detect_conflicts();
        assert_eq!(conflicts.len(), 1);
        assert_eq!(
            conflicts[0],
            ModConflict::OverlayTarget {
                target: "d:/tracks/foo.bin".to_owned(),
                winner_mod: "high_mod".to_owned(),
                shadowed_mod: "low_mod".to_owned(),
            }
        );

        assert!(matches!(
            reg.register(sample_mod("low_mod", 5, r"D:\other.bin")),
            Err(RegistryError::DuplicateModId(_))
        ));
    }
}

//! Symbolic function manifest definitions and TOML serialization.

use std::fmt;
use std::fs;
use std::io;
use std::path::Path;

use serde::de::{self, EnumAccess, MapAccess, SeqAccess, VariantAccess, Visitor};
use serde::ser::{SerializeMap, SerializeStruct, SerializeStructVariant};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Guest x86 calling convention metadata for a symbol.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Abi {
    /// Caller cleans stack arguments (`esp += 4` on callee return).
    Cdecl,
    /// Callee cleans `stack_bytes` of stack arguments (`esp += 4 + stack_bytes`).
    Stdcall { stack_bytes: u16 },
    /// `arg0` passed in `ecx`; callee cleans `stack_bytes` of remaining stack arguments.
    Thiscall { stack_bytes: u16 },
    /// `arg0` in `ecx`, `arg1` in `edx`; callee cleans `stack_bytes` of remaining stack arguments.
    Fastcall { stack_bytes: u16 },
    /// Custom register convention described by `reg_mask`; callee cleans `stack_bytes`.
    CustomRegs { reg_mask: u8, stack_bytes: u16 },
}

impl Serialize for Abi {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match *self {
            Abi::Cdecl => serializer.serialize_unit_variant("Abi", 0, "Cdecl"),
            Abi::Stdcall { stack_bytes } => {
                let mut sv = serializer.serialize_struct_variant("Abi", 1, "Stdcall", 1)?;
                sv.serialize_field("stack_bytes", &stack_bytes)?;
                sv.end()
            }
            Abi::Thiscall { stack_bytes } => {
                let mut sv = serializer.serialize_struct_variant("Abi", 2, "Thiscall", 1)?;
                sv.serialize_field("stack_bytes", &stack_bytes)?;
                sv.end()
            }
            Abi::Fastcall { stack_bytes } => {
                let mut sv = serializer.serialize_struct_variant("Abi", 3, "Fastcall", 1)?;
                sv.serialize_field("stack_bytes", &stack_bytes)?;
                sv.end()
            }
            Abi::CustomRegs {
                reg_mask,
                stack_bytes,
            } => {
                let mut sv = serializer.serialize_struct_variant("Abi", 4, "CustomRegs", 2)?;
                sv.serialize_field("reg_mask", &reg_mask)?;
                sv.serialize_field("stack_bytes", &stack_bytes)?;
                sv.end()
            }
        }
    }
}

struct StackBytesVisitor;

impl<'de> Visitor<'de> for StackBytesVisitor {
    type Value = u16;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("struct with field stack_bytes")
    }

    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<u16, M::Error> {
        let mut stack_bytes = None;
        while let Some(key) = map.next_key::<String>()? {
            if key == "stack_bytes" {
                if stack_bytes.is_some() {
                    return Err(de::Error::duplicate_field("stack_bytes"));
                }
                stack_bytes = Some(map.next_value()?);
            } else {
                let _: de::IgnoredAny = map.next_value()?;
            }
        }
        stack_bytes.ok_or_else(|| de::Error::missing_field("stack_bytes"))
    }
}

struct CustomRegsVisitor;

impl<'de> Visitor<'de> for CustomRegsVisitor {
    type Value = (u8, u16);

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("struct with fields reg_mask and stack_bytes")
    }

    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<(u8, u16), M::Error> {
        let mut reg_mask = None;
        let mut stack_bytes = None;
        while let Some(key) = map.next_key::<String>()? {
            match key.as_str() {
                "reg_mask" => {
                    if reg_mask.is_some() {
                        return Err(de::Error::duplicate_field("reg_mask"));
                    }
                    reg_mask = Some(map.next_value()?);
                }
                "stack_bytes" => {
                    if stack_bytes.is_some() {
                        return Err(de::Error::duplicate_field("stack_bytes"));
                    }
                    stack_bytes = Some(map.next_value()?);
                }
                _ => {
                    let _: de::IgnoredAny = map.next_value()?;
                }
            }
        }
        let reg_mask = reg_mask.ok_or_else(|| de::Error::missing_field("reg_mask"))?;
        let stack_bytes = stack_bytes.ok_or_else(|| de::Error::missing_field("stack_bytes"))?;
        Ok((reg_mask, stack_bytes))
    }
}

impl<'de> Deserialize<'de> for Abi {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        const VARIANTS: &[&str] = &["Cdecl", "Stdcall", "Thiscall", "Fastcall", "CustomRegs"];

        struct AbiVisitor;

        impl<'de> Visitor<'de> for AbiVisitor {
            type Value = Abi;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("enum Abi")
            }

            fn visit_enum<A: EnumAccess<'de>>(self, data: A) -> Result<Abi, A::Error> {
                let (variant, access): (String, _) = data.variant()?;
                match variant.as_str() {
                    "Cdecl" => {
                        access.unit_variant()?;
                        Ok(Abi::Cdecl)
                    }
                    "Stdcall" => {
                        let stack_bytes = access.struct_variant(&["stack_bytes"], StackBytesVisitor)?;
                        Ok(Abi::Stdcall { stack_bytes })
                    }
                    "Thiscall" => {
                        let stack_bytes = access.struct_variant(&["stack_bytes"], StackBytesVisitor)?;
                        Ok(Abi::Thiscall { stack_bytes })
                    }
                    "Fastcall" => {
                        let stack_bytes = access.struct_variant(&["stack_bytes"], StackBytesVisitor)?;
                        Ok(Abi::Fastcall { stack_bytes })
                    }
                    "CustomRegs" => {
                        let (reg_mask, stack_bytes) = access
                            .struct_variant(&["reg_mask", "stack_bytes"], CustomRegsVisitor)?;
                        Ok(Abi::CustomRegs {
                            reg_mask,
                            stack_bytes,
                        })
                    }
                    other => Err(de::Error::unknown_variant(other, VARIANTS)),
                }
            }
        }

        deserializer.deserialize_enum("Abi", VARIANTS, AbiVisitor)
    }
}

/// Default dispatch mode for a symbol entry in a [`SymbolManifest`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DefaultMode {
    Recompiled,
    TrapStub,
    IntentionalStub,
    NativeRust,
    OracleVerify,
}

impl Serialize for DefaultMode {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let (idx, name) = match self {
            DefaultMode::Recompiled => (0, "Recompiled"),
            DefaultMode::TrapStub => (1, "TrapStub"),
            DefaultMode::IntentionalStub => (2, "IntentionalStub"),
            DefaultMode::NativeRust => (3, "NativeRust"),
            DefaultMode::OracleVerify => (4, "OracleVerify"),
        };
        serializer.serialize_unit_variant("DefaultMode", idx, name)
    }
}

impl<'de> Deserialize<'de> for DefaultMode {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        const VARIANTS: &[&str] = &[
            "Recompiled",
            "TrapStub",
            "IntentionalStub",
            "NativeRust",
            "OracleVerify",
        ];

        struct DefaultModeVisitor;

        impl<'de> Visitor<'de> for DefaultModeVisitor {
            type Value = DefaultMode;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("enum DefaultMode")
            }

            fn visit_str<E: de::Error>(self, v: &str) -> Result<DefaultMode, E> {
                match v {
                    "Recompiled" => Ok(DefaultMode::Recompiled),
                    "TrapStub" => Ok(DefaultMode::TrapStub),
                    "IntentionalStub" => Ok(DefaultMode::IntentionalStub),
                    "NativeRust" => Ok(DefaultMode::NativeRust),
                    "OracleVerify" => Ok(DefaultMode::OracleVerify),
                    other => Err(E::unknown_variant(other, VARIANTS)),
                }
            }

            fn visit_enum<A: EnumAccess<'de>>(self, data: A) -> Result<DefaultMode, A::Error> {
                let (variant, access): (String, _) = data.variant()?;
                access.unit_variant()?;
                self.visit_str(&variant)
            }
        }

        deserializer.deserialize_enum("DefaultMode", VARIANTS, DefaultModeVisitor)
    }
}

/// Metadata for a single guest or library symbol.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SymbolDef {
    pub key: String,
    pub va: u32,
    pub size: u32,
    pub module: String,
    pub abi: Abi,
    pub default_mode: DefaultMode,
}

impl Serialize for SymbolDef {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut s = serializer.serialize_struct("SymbolDef", 6)?;
        s.serialize_field("key", &self.key)?;
        s.serialize_field("va", &self.va)?;
        s.serialize_field("size", &self.size)?;
        s.serialize_field("module", &self.module)?;
        s.serialize_field("abi", &self.abi)?;
        s.serialize_field("default_mode", &self.default_mode)?;
        s.end()
    }
}

impl<'de> Deserialize<'de> for SymbolDef {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        const FIELDS: &[&str] = &["key", "va", "size", "module", "abi", "default_mode"];

        struct SymbolDefVisitor;

        impl<'de> Visitor<'de> for SymbolDefVisitor {
            type Value = SymbolDef;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("struct SymbolDef")
            }

            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<SymbolDef, M::Error> {
                let mut key = None;
                let mut va = None;
                let mut size = None;
                let mut module = None;
                let mut abi = None;
                let mut default_mode = None;

                while let Some(field) = map.next_key::<String>()? {
                    match field.as_str() {
                        "key" => key = Some(map.next_value()?),
                        "va" => va = Some(map.next_value()?),
                        "size" => size = Some(map.next_value()?),
                        "module" => module = Some(map.next_value()?),
                        "abi" => abi = Some(map.next_value()?),
                        "default_mode" => default_mode = Some(map.next_value()?),
                        _ => {
                            let _: de::IgnoredAny = map.next_value()?;
                        }
                    }
                }

                Ok(SymbolDef {
                    key: key.ok_or_else(|| de::Error::missing_field("key"))?,
                    va: va.ok_or_else(|| de::Error::missing_field("va"))?,
                    size: size.ok_or_else(|| de::Error::missing_field("size"))?,
                    module: module.ok_or_else(|| de::Error::missing_field("module"))?,
                    abi: abi.ok_or_else(|| de::Error::missing_field("abi"))?,
                    default_mode: default_mode
                        .ok_or_else(|| de::Error::missing_field("default_mode"))?,
                })
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<SymbolDef, A::Error> {
                Ok(SymbolDef {
                    key: seq
                        .next_element()?
                        .ok_or_else(|| de::Error::invalid_length(0, &self))?,
                    va: seq
                        .next_element()?
                        .ok_or_else(|| de::Error::invalid_length(1, &self))?,
                    size: seq
                        .next_element()?
                        .ok_or_else(|| de::Error::invalid_length(2, &self))?,
                    module: seq
                        .next_element()?
                        .ok_or_else(|| de::Error::invalid_length(3, &self))?,
                    abi: seq
                        .next_element()?
                        .ok_or_else(|| de::Error::invalid_length(4, &self))?,
                    default_mode: seq
                        .next_element()?
                        .ok_or_else(|| de::Error::invalid_length(5, &self))?,
                })
            }
        }

        deserializer.deserialize_struct("SymbolDef", FIELDS, SymbolDefVisitor)
    }
}

/// Collection of symbolic function descriptors loaded from or saved to TOML.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SymbolManifest {
    pub symbols: Vec<SymbolDef>,
}

impl Serialize for SymbolManifest {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut s = serializer.serialize_map(Some(1))?;
        s.serialize_entry("symbols", &self.symbols)?;
        s.end()
    }
}

impl<'de> Deserialize<'de> for SymbolManifest {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        const FIELDS: &[&str] = &["symbols"];

        struct SymbolManifestVisitor;

        impl<'de> Visitor<'de> for SymbolManifestVisitor {
            type Value = SymbolManifest;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("struct SymbolManifest")
            }

            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<SymbolManifest, M::Error> {
                let mut symbols = None;
                while let Some(field) = map.next_key::<String>()? {
                    if field == "symbols" {
                        symbols = Some(map.next_value()?);
                    } else {
                        let _: de::IgnoredAny = map.next_value()?;
                    }
                }
                Ok(SymbolManifest {
                    symbols: symbols.unwrap_or_default(),
                })
            }
        }

        deserializer.deserialize_struct("SymbolManifest", FIELDS, SymbolManifestVisitor)
    }
}

impl SymbolManifest {
    /// Creates an empty symbol manifest.
    pub fn new() -> Self {
        Self::default()
    }

    /// Finds the first symbol matching `key`.
    pub fn by_key(&self, key: &str) -> Option<&SymbolDef> {
        self.symbols.iter().find(|s| s.key == key)
    }

    /// Finds the first symbol located at virtual address `va`.
    pub fn by_va(&self, va: u32) -> Option<&SymbolDef> {
        self.symbols.iter().find(|s| s.va == va)
    }

    /// Serializes this manifest to a TOML string.
    pub fn to_toml_string(&self) -> Result<String, toml::ser::Error> {
        toml::to_string_pretty(self)
    }

    /// Deserializes a manifest from a TOML string.
    pub fn from_toml_str(s: &str) -> Result<Self, toml::de::Error> {
        toml::from_str(s)
    }

    /// Loads a manifest from a TOML file on disk.
    pub fn load_toml(path: &Path) -> Result<Self, io::Error> {
        let content = fs::read_to_string(path)?;
        Self::from_toml_str(&content).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }

    /// Saves this manifest to a TOML file on disk.
    pub fn save_toml(&self, path: &Path) -> Result<(), io::Error> {
        let content = self
            .to_toml_string()
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        fs::write(path, content)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn symbol_manifest_toml_roundtrip_and_lookup() {
        let manifest = SymbolManifest {
            symbols: vec![
                SymbolDef {
                    key: "kernel::NtAllocateVirtualMemory".into(),
                    va: 0x8001_0000,
                    size: 0x40,
                    module: "xboxkrnl".into(),
                    abi: Abi::Stdcall { stack_bytes: 24 },
                    default_mode: DefaultMode::TrapStub,
                },
                SymbolDef {
                    key: "libc::printf".into(),
                    va: 0x0010_2000,
                    size: 0x10,
                    module: "xbe".into(),
                    abi: Abi::Cdecl,
                    default_mode: DefaultMode::NativeRust,
                },
                SymbolDef {
                    key: "d3d::Method".into(),
                    va: 0x0010_3000,
                    size: 0x20,
                    module: "d3d8".into(),
                    abi: Abi::Thiscall { stack_bytes: 8 },
                    default_mode: DefaultMode::IntentionalStub,
                },
            ],
        };

        let toml_text = manifest.to_toml_string().unwrap();
        let parsed = SymbolManifest::from_toml_str(&toml_text).unwrap();
        assert_eq!(parsed, manifest);
        assert_eq!(parsed.by_key("libc::printf").unwrap().va, 0x0010_2000);
        assert_eq!(
            parsed.by_va(0x8001_0000).unwrap().key,
            "kernel::NtAllocateVirtualMemory"
        );
        assert!(parsed.by_key("missing").is_none());
        assert!(parsed.by_va(0xDEAD_BEEF).is_none());
    }
}

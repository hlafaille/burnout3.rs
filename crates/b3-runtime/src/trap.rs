//! Structured execution traps and diagnostic reports for unimplemented shims.

use std::fmt;
use std::fs;
use std::io;
use std::path::Path;

use serde::de::{self, MapAccess, SeqAccess, Visitor};
use serde::ser::SerializeStruct;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use thiserror::Error;

use crate::abi::{read_ret_addr, read_stack_arg};
use crate::cpu::CpuContext;
use crate::memory::{GuestMemory, MemFault};

/// Maximum number of stack arguments captured into a [`TrapReport`].
const MAX_TRAP_STACK_ARGS: usize = 8;

/// Maximum number of bytes inspected when annotating a stack argument as ASCII.
const MAX_ANNOTATED_STRING_LEN: usize = 128;

/// Structured diagnostic snapshot captured when execution traps on a symbol.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrapReport {
    pub symbol_key: String,
    pub module: String,
    pub target_va: u32,
    pub caller_va: u32,
    pub eax: u32,
    pub ecx: u32,
    pub edx: u32,
    pub esp: u32,
    pub stack_args: Vec<u32>,
    pub stack_arg_strings: Vec<Option<String>>,
    pub reason: String,
}

impl Serialize for TrapReport {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut s = serializer.serialize_struct("TrapReport", 11)?;
        s.serialize_field("symbol_key", &self.symbol_key)?;
        s.serialize_field("module", &self.module)?;
        s.serialize_field("target_va", &self.target_va)?;
        s.serialize_field("caller_va", &self.caller_va)?;
        s.serialize_field("eax", &self.eax)?;
        s.serialize_field("ecx", &self.ecx)?;
        s.serialize_field("edx", &self.edx)?;
        s.serialize_field("esp", &self.esp)?;
        s.serialize_field("stack_args", &self.stack_args)?;
        s.serialize_field("stack_arg_strings", &self.stack_arg_strings)?;
        s.serialize_field("reason", &self.reason)?;
        s.end()
    }
}

impl<'de> Deserialize<'de> for TrapReport {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        const FIELDS: &[&str] = &[
            "symbol_key",
            "module",
            "target_va",
            "caller_va",
            "eax",
            "ecx",
            "edx",
            "esp",
            "stack_args",
            "stack_arg_strings",
            "reason",
        ];

        struct TrapReportVisitor;

        impl<'de> Visitor<'de> for TrapReportVisitor {
            type Value = TrapReport;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("struct TrapReport")
            }

            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<TrapReport, M::Error> {
                let mut symbol_key = None;
                let mut module = None;
                let mut target_va = None;
                let mut caller_va = None;
                let mut eax = None;
                let mut ecx = None;
                let mut edx = None;
                let mut esp = None;
                let mut stack_args = None;
                let mut stack_arg_strings = None;
                let mut reason = None;

                while let Some(field) = map.next_key::<String>()? {
                    match field.as_str() {
                        "symbol_key" => symbol_key = Some(map.next_value()?),
                        "module" => module = Some(map.next_value()?),
                        "target_va" => target_va = Some(map.next_value()?),
                        "caller_va" => caller_va = Some(map.next_value()?),
                        "eax" => eax = Some(map.next_value()?),
                        "ecx" => ecx = Some(map.next_value()?),
                        "edx" => edx = Some(map.next_value()?),
                        "esp" => esp = Some(map.next_value()?),
                        "stack_args" => stack_args = Some(map.next_value()?),
                        "stack_arg_strings" => stack_arg_strings = Some(map.next_value()?),
                        "reason" => reason = Some(map.next_value()?),
                        _ => {
                            let _: de::IgnoredAny = map.next_value()?;
                        }
                    }
                }

                Ok(TrapReport {
                    symbol_key: symbol_key.ok_or_else(|| de::Error::missing_field("symbol_key"))?,
                    module: module.ok_or_else(|| de::Error::missing_field("module"))?,
                    target_va: target_va.ok_or_else(|| de::Error::missing_field("target_va"))?,
                    caller_va: caller_va.ok_or_else(|| de::Error::missing_field("caller_va"))?,
                    eax: eax.ok_or_else(|| de::Error::missing_field("eax"))?,
                    ecx: ecx.ok_or_else(|| de::Error::missing_field("ecx"))?,
                    edx: edx.ok_or_else(|| de::Error::missing_field("edx"))?,
                    esp: esp.ok_or_else(|| de::Error::missing_field("esp"))?,
                    stack_args: stack_args.ok_or_else(|| de::Error::missing_field("stack_args"))?,
                    stack_arg_strings: stack_arg_strings
                        .ok_or_else(|| de::Error::missing_field("stack_arg_strings"))?,
                    reason: reason.ok_or_else(|| de::Error::missing_field("reason"))?,
                })
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<TrapReport, A::Error> {
                Ok(TrapReport {
                    symbol_key: seq
                        .next_element()?
                        .ok_or_else(|| de::Error::invalid_length(0, &self))?,
                    module: seq
                        .next_element()?
                        .ok_or_else(|| de::Error::invalid_length(1, &self))?,
                    target_va: seq
                        .next_element()?
                        .ok_or_else(|| de::Error::invalid_length(2, &self))?,
                    caller_va: seq
                        .next_element()?
                        .ok_or_else(|| de::Error::invalid_length(3, &self))?,
                    eax: seq
                        .next_element()?
                        .ok_or_else(|| de::Error::invalid_length(4, &self))?,
                    ecx: seq
                        .next_element()?
                        .ok_or_else(|| de::Error::invalid_length(5, &self))?,
                    edx: seq
                        .next_element()?
                        .ok_or_else(|| de::Error::invalid_length(6, &self))?,
                    esp: seq
                        .next_element()?
                        .ok_or_else(|| de::Error::invalid_length(7, &self))?,
                    stack_args: seq
                        .next_element()?
                        .ok_or_else(|| de::Error::invalid_length(8, &self))?,
                    stack_arg_strings: seq
                        .next_element()?
                        .ok_or_else(|| de::Error::invalid_length(9, &self))?,
                    reason: seq
                        .next_element()?
                        .ok_or_else(|| de::Error::invalid_length(10, &self))?,
                })
            }
        }

        deserializer.deserialize_struct("TrapReport", FIELDS, TrapReportVisitor)
    }
}

/// Attempts to decode a NUL-terminated printable ASCII string at `va`.
fn try_read_ascii_string(mem: &GuestMemory, va: u32) -> Option<String> {
    if va == 0 {
        return None;
    }
    let mut bytes = Vec::new();
    for i in 0..MAX_ANNOTATED_STRING_LEN {
        let addr = va.checked_add(i as u32)?;
        let b = mem.read_u8(addr).ok()?;
        if b == 0 {
            break;
        }
        if !b.is_ascii_graphic() && b != b' ' && b != b'\t' && b != b'\r' && b != b'\n' {
            return None;
        }
        bytes.push(b);
    }
    if bytes.is_empty() {
        return None;
    }
    String::from_utf8(bytes).ok()
}

impl TrapReport {
    /// Captures a diagnostic [`TrapReport`] from the current CPU and memory state.
    pub fn from_context(
        symbol_key: impl Into<String>,
        module: impl Into<String>,
        target_va: u32,
        ctx: &CpuContext,
        mem: &GuestMemory,
        reason: impl Into<String>,
    ) -> Self {
        let caller_va = read_ret_addr(ctx, mem).unwrap_or(0);
        let mut stack_args = Vec::with_capacity(MAX_TRAP_STACK_ARGS);
        let mut stack_arg_strings = Vec::with_capacity(MAX_TRAP_STACK_ARGS);

        for index in 0..MAX_TRAP_STACK_ARGS {
            let Ok(arg) = read_stack_arg(ctx, mem, index) else {
                break;
            };
            stack_args.push(arg);
            stack_arg_strings.push(try_read_ascii_string(mem, arg));
        }

        Self {
            symbol_key: symbol_key.into(),
            module: module.into(),
            target_va,
            caller_va,
            eax: ctx.eax,
            ecx: ctx.ecx,
            edx: ctx.edx,
            esp: ctx.esp,
            stack_args,
            stack_arg_strings,
            reason: reason.into(),
        }
    }

    /// Writes this report as pretty-printed JSON to `path`.
    pub fn write_json(&self, path: &Path) -> io::Result<()> {
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        fs::write(path, json)
    }

    /// Formats this report as a readable multi-line diagnostic string.
    pub fn format_human(&self) -> String {
        use std::fmt::Write;
        let mut out = String::new();
        let _ = writeln!(
            out,
            "TRAP: {} [module={}] target={:#010x} caller={:#010x}",
            self.symbol_key, self.module, self.target_va, self.caller_va
        );
        let _ = writeln!(out, "  reason: {}", self.reason);
        let _ = writeln!(
            out,
            "  regs:   eax={:#010x} ecx={:#010x} edx={:#010x} esp={:#010x}",
            self.eax, self.ecx, self.edx, self.esp
        );
        for (idx, arg) in self.stack_args.iter().enumerate() {
            match self.stack_arg_strings.get(idx).and_then(|s| s.as_deref()) {
                Some(s) => {
                    let _ = writeln!(out, "  arg[{idx}]: {arg:#010x} -> \"{s}\"");
                }
                None => {
                    let _ = writeln!(out, "  arg[{idx}]: {arg:#010x}");
                }
            }
        }
        out
    }
}

impl fmt::Display for TrapReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.format_human())
    }
}

/// Execution trap returned by guest code, native shims, or the dispatch table.
#[derive(Clone, Debug, Error)]
pub enum ExecTrap {
    /// Call reached an unimplemented shim or trap stub.
    #[error("unimplemented shim: {0}")]
    UnimplementedShim(TrapReport),
    /// Recompiled code encountered an unimplemented instruction.
    #[error("unimplemented instruction `{mnemonic}` at {va:#010x}")]
    UnimplementedInstruction { va: u32, mnemonic: String },
    /// Indirect call targeted an unmapped or unregistered virtual address.
    #[error("unmapped indirect call to {target_va:#010x} from {caller_va:#010x}")]
    UnmappedIndirectCall { target_va: u32, caller_va: u32 },
    /// Guest memory access faulted.
    #[error(transparent)]
    Memory(#[from] MemFault),
    /// Guest execution requested a clean halt.
    #[error("guest halted with exit code {exit_code}")]
    Halted { exit_code: i32 },
}

//! Differential CPU and guest-RAM snapshot comparison and oracle runner.

use std::fmt;

use b3_runtime::{CpuContext, DispatchTable, GuestFn, GuestMemory, NativeShimFn};

use crate::snapshot::MemorySnapshot;

/// Active stack window captured below `ESP` (in bytes).
const STACK_WINDOW_BELOW: u32 = 4096;
/// Active stack window captured at and above `ESP` (in bytes).
const STACK_WINDOW_ABOVE: usize = 256;

/// Tolerance policy applied during snapshot comparison.
///
/// Memory words outside `float_ranges` are always compared bit-for-bit.
/// Words whose start VA falls inside any `(start_va, end_va)` range in
/// `float_ranges` are compared as IEEE-754 `f32` values using
/// `float_abs_eps` and `float_ulps`.
#[derive(Clone, Debug, Default)]
pub struct OracleTolerance {
    pub float_abs_eps: f32,
    pub float_ulps: u32,
    pub float_ranges: Vec<(u32, u32)>,
}

impl OracleTolerance {
    /// Returns `true` if `va` falls within any configured half-open float range.
    #[inline]
    pub fn is_float_va(&self, va: u32) -> bool {
        self.float_ranges
            .iter()
            .any(|&(start, end)| va >= start && va < end)
    }
}

/// Mismatch for a single 32-bit guest memory word.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemWordDiff {
    pub va: u32,
    pub expected: u32,
    pub actual: u32,
    pub is_float: bool,
}

/// Differences collected between expected and actual CPU/RAM snapshots.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OracleDiff {
    pub reg_mismatches: Vec<String>,
    pub mem_mismatches: Vec<MemWordDiff>,
}

impl OracleDiff {
    /// Returns `true` when no register, flag, or memory mismatches were found.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.reg_mismatches.is_empty() && self.mem_mismatches.is_empty()
    }
}

impl fmt::Display for OracleDiff {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_empty() {
            return write!(f, "no oracle differences");
        }
        let mut first = true;
        for msg in &self.reg_mismatches {
            if !first {
                writeln!(f)?;
            }
            first = false;
            write!(f, "reg mismatch: {msg}")?;
        }
        for mem in &self.mem_mismatches {
            if !first {
                writeln!(f)?;
            }
            first = false;
            if mem.is_float {
                write!(
                    f,
                    "mem float mismatch at {:#010x}: expected {:#010x} ({}), actual {:#010x} ({})",
                    mem.va,
                    mem.expected,
                    f32::from_bits(mem.expected),
                    mem.actual,
                    f32::from_bits(mem.actual),
                )?;
            } else {
                write!(
                    f,
                    "mem mismatch at {:#010x}: expected {:#010x}, actual {:#010x}",
                    mem.va, mem.expected, mem.actual,
                )?;
            }
        }
        Ok(())
    }
}

/// Maps IEEE-754 `f32` bit patterns to a monotonically ordered `u32` key.
#[inline]
fn ordered_f32_key(bits: u32) -> u32 {
    if (bits & 0x8000_0000) != 0 {
        !bits
    } else {
        bits | 0x8000_0000
    }
}

/// Returns `true` when two `f32` bit patterns match within `tol`.
fn floats_within_tolerance(expected_bits: u32, actual_bits: u32, tol: &OracleTolerance) -> bool {
    if expected_bits == actual_bits {
        return true;
    }
    let expected = f32::from_bits(expected_bits);
    let actual = f32::from_bits(actual_bits);
    if expected.is_nan() && actual.is_nan() {
        return true;
    }
    if expected.is_nan() || actual.is_nan() {
        return false;
    }
    if tol.float_abs_eps > 0.0 && (expected - actual).abs() <= tol.float_abs_eps {
        return true;
    }
    if tol.float_ulps > 0 {
        if expected == 0.0 && actual == 0.0 {
            return true;
        }
        if expected.is_finite() && actual.is_finite() {
            let ulp_diff = ordered_f32_key(expected_bits).abs_diff(ordered_f32_key(actual_bits));
            if ulp_diff <= tol.float_ulps {
                return true;
            }
        }
    }
    false
}

/// Reads a little-endian `u32` from `bytes[offset..]`, zero-padding if fewer
/// than 4 bytes remain.
#[inline]
fn read_word_le(bytes: &[u8], offset: usize) -> u32 {
    let mut word = [0u8; 4];
    let avail = bytes.len().saturating_sub(offset).min(4);
    word[..avail].copy_from_slice(&bytes[offset..offset + avail]);
    u32::from_le_bytes(word)
}

fn format_flag_diff(expected: &CpuContext, actual: &CpuContext) -> String {
    let mut names = Vec::new();
    if expected.cf != actual.cf {
        names.push("CF");
    }
    if expected.pf != actual.pf {
        names.push("PF");
    }
    if expected.af != actual.af {
        names.push("AF");
    }
    if expected.zf != actual.zf {
        names.push("ZF");
    }
    if expected.sf != actual.sf {
        names.push("SF");
    }
    if expected.df != actual.df {
        names.push("DF");
    }
    if expected.of != actual.of {
        names.push("OF");
    }
    names.join(",")
}

/// Compares GPRs, `EIP`, `EFLAGS`, and captured guest memory words between two snapshots.
pub fn compare_snapshots(
    expected_ctx: &CpuContext,
    actual_ctx: &CpuContext,
    expected_mem: &MemorySnapshot,
    actual_mem: &MemorySnapshot,
    tol: &OracleTolerance,
) -> OracleDiff {
    let mut diff = OracleDiff::default();

    let regs = [
        ("eax", expected_ctx.eax, actual_ctx.eax),
        ("ecx", expected_ctx.ecx, actual_ctx.ecx),
        ("edx", expected_ctx.edx, actual_ctx.edx),
        ("ebx", expected_ctx.ebx, actual_ctx.ebx),
        ("esp", expected_ctx.esp, actual_ctx.esp),
        ("ebp", expected_ctx.ebp, actual_ctx.ebp),
        ("esi", expected_ctx.esi, actual_ctx.esi),
        ("edi", expected_ctx.edi, actual_ctx.edi),
        ("eip", expected_ctx.eip, actual_ctx.eip),
    ];
    for (name, exp, act) in regs {
        if exp != act {
            diff.reg_mismatches.push(format!(
                "{name}: expected {exp:#010x}, actual {act:#010x}"
            ));
        }
    }

    let exp_flags = expected_ctx.eflags_u32();
    let act_flags = actual_ctx.eflags_u32();
    if exp_flags != act_flags {
        let changed = format_flag_diff(expected_ctx, actual_ctx);
        diff.reg_mismatches.push(format!(
            "eflags: expected {exp_flags:#010x}, actual {act_flags:#010x} (diff: {changed})"
        ));
    }

    if expected_mem.ranges.len() != actual_mem.ranges.len() {
        diff.reg_mismatches.push(format!(
            "snapshot range count mismatch: expected {}, actual {}",
            expected_mem.ranges.len(),
            actual_mem.ranges.len()
        ));
    }

    for (exp_range, act_range) in expected_mem.ranges.iter().zip(actual_mem.ranges.iter()) {
        if exp_range.start_va != act_range.start_va || exp_range.bytes.len() != act_range.bytes.len()
        {
            diff.reg_mismatches.push(format!(
                "snapshot range mismatch: expected ({:#010x}, {}), actual ({:#010x}, {})",
                exp_range.start_va,
                exp_range.bytes.len(),
                act_range.start_va,
                act_range.bytes.len()
            ));
            continue;
        }

        let len = exp_range.bytes.len();
        let mut offset = 0usize;
        while offset < len {
            let exp_word = read_word_le(&exp_range.bytes, offset);
            let act_word = read_word_le(&act_range.bytes, offset);
            if exp_word != act_word {
                let va = exp_range.start_va.wrapping_add(offset as u32);
                let is_float = tol.is_float_va(va);
                let within_tol = is_float && floats_within_tolerance(exp_word, act_word, tol);
                if !within_tol {
                    diff.mem_mismatches.push(MemWordDiff {
                        va,
                        expected: exp_word,
                        actual: act_word,
                        is_float,
                    });
                }
            }
            offset += 4;
        }
    }

    diff
}

/// Runs `recompiled_fn` and `native_fn` against identical cloned contexts and
/// guest RAM snapshots, always restoring original guest RAM before returning.
pub fn run_differential_oracle(
    mem: &GuestMemory,
    base_ctx: &CpuContext,
    dispatch: &DispatchTable,
    recompiled_fn: GuestFn,
    native_fn: &NativeShimFn,
    watched_ranges: &[(u32, usize)],
    tol: &OracleTolerance,
) -> Result<(), OracleDiff> {
    let mut all_ranges = Vec::with_capacity(watched_ranges.len() + 1);
    all_ranges.extend_from_slice(watched_ranges);
    let stack_start = base_ctx.esp.saturating_sub(STACK_WINDOW_BELOW);
    let stack_len = (STACK_WINDOW_BELOW as usize) + STACK_WINDOW_ABOVE;
    all_ranges.push((stack_start, stack_len));

    let orig_mem = MemorySnapshot::capture(mem, &all_ranges).map_err(|err| OracleDiff {
        reg_mismatches: vec![format!("failed to capture baseline snapshot: {err}")],
        mem_mismatches: Vec::new(),
    })?;

    // Run recompiled reference implementation.
    let mut recomp_ctx = base_ctx.clone();
    let recomp_res = recompiled_fn(&mut recomp_ctx, mem, dispatch);
    let recomp_mem_res = MemorySnapshot::capture(mem, &all_ranges);
    let restore_after_recomp = orig_mem.restore(mem);

    if let Err(err) = restore_after_recomp {
        return Err(OracleDiff {
            reg_mismatches: vec![format!(
                "failed to restore guest RAM after recompiled run: {err}"
            )],
            mem_mismatches: Vec::new(),
        });
    }
    if let Err(trap) = recomp_res {
        return Err(OracleDiff {
            reg_mismatches: vec![format!("recompiled function trapped: {trap}")],
            mem_mismatches: Vec::new(),
        });
    }
    let recomp_mem = recomp_mem_res.map_err(|err| OracleDiff {
        reg_mismatches: vec![format!("failed to capture recompiled snapshot: {err}")],
        mem_mismatches: Vec::new(),
    })?;

    // Run native Rust shim candidate.
    let mut native_ctx = base_ctx.clone();
    let native_res = native_fn(&mut native_ctx, mem, dispatch);
    let native_mem_res = MemorySnapshot::capture(mem, &all_ranges);
    let restore_after_native = orig_mem.restore(mem);

    if let Err(err) = restore_after_native {
        return Err(OracleDiff {
            reg_mismatches: vec![format!(
                "failed to restore guest RAM after native run: {err}"
            )],
            mem_mismatches: Vec::new(),
        });
    }
    if let Err(trap) = native_res {
        return Err(OracleDiff {
            reg_mismatches: vec![format!("native shim trapped: {trap}")],
            mem_mismatches: Vec::new(),
        });
    }
    let native_mem = native_mem_res.map_err(|err| OracleDiff {
        reg_mismatches: vec![format!("failed to capture native snapshot: {err}")],
        mem_mismatches: Vec::new(),
    })?;

    let diff = compare_snapshots(&recomp_ctx, &native_ctx, &recomp_mem, &native_mem, tol);
    if diff.is_empty() {
        Ok(())
    } else {
        Err(diff)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use b3_runtime::{ExecTrap, PagePerm};

    #[test]
    fn oracle_catches_flag_corruption_allows_configured_float_ulp_and_restores_guest_ram() {
        let mem = GuestMemory::new();
        let data_va: u32 = 0x0050_0000;
        let float_va: u32 = 0x0050_0004;
        let stack_base: u32 = 0x0060_0000;
        let initial_esp: u32 = stack_base + 0x2000;

        mem.set_permissions(data_va, 0x1000, PagePerm::READ | PagePerm::WRITE);
        mem.set_permissions(stack_base, 0x4000, PagePerm::READ | PagePerm::WRITE);

        let orig_int: u32 = 0x1234_5678;
        let orig_float: f32 = 1.5;
        let orig_stack_word: u32 = 0xCAFE_BABE;
        mem.write_u32(data_va, orig_int).unwrap();
        mem.write_f32(float_va, orig_float).unwrap();
        mem.write_u32(initial_esp - 4, orig_stack_word).unwrap();

        let base_ctx = CpuContext::new(0x0040_1000, initial_esp);
        let dispatch = DispatchTable::new();
        let watched = [(data_va, 8usize)];

        let tol = OracleTolerance {
            float_abs_eps: 0.0,
            float_ulps: 1,
            float_ranges: vec![(float_va, float_va + 4)],
        };

        // Case 1: 1-ULP float difference inside float_ranges succeeds, RAM restored.
        fn recomp_ok(
            ctx: &mut CpuContext,
            mem: &GuestMemory,
            _dispatch: &DispatchTable,
        ) -> Result<(), ExecTrap> {
            mem.write_u32(0x0050_0000, 0xDEAD_BEEF)?;
            mem.write_f32(0x0050_0004, 1.5)?;
            mem.write_u32(ctx.esp - 4, 0x1111_2222)?;
            ctx.eax = 42;
            ctx.zf = true;
            Ok(())
        }

        let native_one_ulp =
            |ctx: &mut CpuContext, mem: &GuestMemory, _dispatch: &DispatchTable| {
                mem.write_u32(0x0050_0000, 0xDEAD_BEEF)?;
                let one_ulp = f32::from_bits(1.5f32.to_bits() + 1);
                mem.write_f32(0x0050_0004, one_ulp)?;
                mem.write_u32(ctx.esp - 4, 0x1111_2222)?;
                ctx.eax = 42;
                ctx.zf = true;
                Ok(())
            };

        let ok_res = run_differential_oracle(
            &mem,
            &base_ctx,
            &dispatch,
            recomp_ok,
            &native_one_ulp,
            &watched,
            &tol,
        );
        assert!(ok_res.is_ok(), "expected 1-ULP float match, got {ok_res:?}");
        assert_eq!(mem.read_u32(data_va).unwrap(), orig_int);
        assert_eq!(mem.read_u32(float_va).unwrap(), orig_float.to_bits());
        assert_eq!(mem.read_u32(initial_esp - 4).unwrap(), orig_stack_word);

        // Case 2: Flag corruption + 2-ULP float drift are both caught, RAM still restored.
        let native_bad_flags_and_float =
            |ctx: &mut CpuContext, mem: &GuestMemory, _dispatch: &DispatchTable| {
                mem.write_u32(0x0050_0000, 0xDEAD_BEEF)?;
                let two_ulps = f32::from_bits(1.5f32.to_bits() + 2);
                mem.write_f32(0x0050_0004, two_ulps)?;
                mem.write_u32(ctx.esp - 4, 0x1111_2222)?;
                ctx.eax = 42;
                ctx.zf = false; // corrupted flag
                Ok(())
            };

        let diff = run_differential_oracle(
            &mem,
            &base_ctx,
            &dispatch,
            recomp_ok,
            &native_bad_flags_and_float,
            &watched,
            &tol,
        )
        .expect_err("expected flag and 2-ULP float mismatch");

        assert!(
            diff.reg_mismatches
                .iter()
                .any(|msg| msg.contains("eflags") && msg.contains("ZF")),
            "expected ZF flag mismatch in {diff}"
        );
        assert_eq!(diff.mem_mismatches.len(), 1);
        assert_eq!(diff.mem_mismatches[0].va, float_va);
        assert!(diff.mem_mismatches[0].is_float);

        // Verify Display formatting works.
        let rendered = diff.to_string();
        assert!(rendered.contains("eflags"));
        assert!(rendered.contains("0x00500004"));

        // Guest RAM must be restored cleanly even after a mismatch.
        assert_eq!(mem.read_u32(data_va).unwrap(), orig_int);
        assert_eq!(mem.read_u32(float_va).unwrap(), orig_float.to_bits());
        assert_eq!(mem.read_u32(initial_esp - 4).unwrap(), orig_stack_word);
    }
}

//! Guest-RAM range snapshot capture and restore helpers.

use b3_runtime::{GuestMemory, MemFault};

/// Captured byte slice for a single contiguous guest virtual address range.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RangeSnapshot {
    pub start_va: u32,
    pub bytes: Vec<u8>,
}

/// Captured snapshot of one or more guest virtual address ranges.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MemorySnapshot {
    pub ranges: Vec<RangeSnapshot>,
}

impl MemorySnapshot {
    /// Captures the bytes of each `(start_va, len)` range from `mem`.
    pub fn capture(mem: &GuestMemory, ranges: &[(u32, usize)]) -> Result<Self, MemFault> {
        let mut out = Vec::with_capacity(ranges.len());
        for &(start_va, len) in ranges {
            let mut bytes = vec![0u8; len];
            mem.read_bytes(start_va, &mut bytes)?;
            out.push(RangeSnapshot { start_va, bytes });
        }
        Ok(Self { ranges: out })
    }

    /// Restores every captured range back into `mem`.
    pub fn restore(&self, mem: &GuestMemory) -> Result<(), MemFault> {
        for range in &self.ranges {
            mem.write_bytes(range.start_va, &range.bytes)?;
        }
        Ok(())
    }
}

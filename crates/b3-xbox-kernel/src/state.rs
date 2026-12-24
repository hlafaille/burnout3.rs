//! Core Xbox kernel state, synchronization primitives, and guest heap allocator.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Instant;

use b3_runtime::ExecTrap;

use b3_xiso::VirtualFileSystem;

/// NTSTATUS indicating successful completion.
pub const NTSTATUS_SUCCESS: u32 = 0x0000_0000;
/// NTSTATUS indicating an invalid handle value was supplied.
pub const NTSTATUS_INVALID_HANDLE: u32 = 0xC000_0008;
/// NTSTATUS indicating an invalid parameter was supplied.
pub const NTSTATUS_INVALID_PARAMETER: u32 = 0xC000_000D;
/// NTSTATUS indicating insufficient memory to complete the request.
pub const NTSTATUS_NO_MEMORY: u32 = 0xC000_0017;
/// NTSTATUS indicating a requested object name could not be found.
pub const NTSTATUS_OBJECT_NAME_NOT_FOUND: u32 = 0xC000_0034;

/// Guest virtual address base for exported Xbox kernel data structures.
pub const KERNEL_DATA_BASE_VA: u32 = 0x7E00_0000;
/// Start of the guest virtual/contiguous heap arena managed by [`GuestAllocator`].
pub const GUEST_HEAP_BASE_VA: u32 = 0x0100_0000;
/// Exclusive upper bound of the guest virtual/contiguous heap arena.
pub const GUEST_HEAP_LIMIT_VA: u32 = 0x6FFF_0000;

/// Kernel object variants stored behind guest `HANDLE` values.
#[derive(Debug, Clone)]
pub enum KernelObject {
    File {
        path: String,
        cursor: u64,
        is_dir: bool,
    },
    Event {
        signaled: bool,
        manual_reset: bool,
    },
    Mutant {
        owner_tid: Option<u32>,
        count: u32,
    },
    Semaphore {
        count: i32,
        max_count: i32,
    },
    Thread {
        tid: u32,
        exit_code: u32,
        done: bool,
    },
}

/// Thread-safe kernel object wrapper with a condition variable for blocking waits.
pub struct SyncPrimitive {
    pub state: Mutex<KernelObject>,
    pub cvar: Condvar,
}

impl SyncPrimitive {
    /// Wraps `obj` in a new [`SyncPrimitive`].
    pub fn new(obj: KernelObject) -> Self {
        Self {
            state: Mutex::new(obj),
            cvar: Condvar::new(),
        }
    }
}

/// Aligned bump + coalescing freelist allocator over a guest virtual address range.
#[derive(Debug)]
pub struct GuestAllocator {
    base: u32,
    limit: u32,
    cursor: u32,
    free_list: Vec<(u32, u32)>,
    allocations: HashMap<u32, u32>,
}

impl GuestAllocator {
    /// Creates a new allocator managing `[base, limit)`.
    pub fn new(base: u32, limit: u32) -> Self {
        debug_assert!(base <= limit);
        Self {
            base,
            limit,
            cursor: base,
            free_list: Vec::new(),
            allocations: HashMap::new(),
        }
    }

    /// Allocates `size` bytes aligned to `align` (rounded up to a power of two).
    ///
    /// Checks the freelist first (first-fit with alignment split), then bumps the cursor.
    /// Returns `None` if `size == 0` or the arena lacks a fitting block.
    pub fn alloc(&mut self, size: u32, align: u32) -> Option<u32> {
        if size == 0 {
            return None;
        }
        let align = align.max(1).next_power_of_two();

        for idx in 0..self.free_list.len() {
            let (blk_start, blk_size) = self.free_list[idx];
            let blk_end = blk_start.checked_add(blk_size)?;
            let aligned = align_up(blk_start, align)?;
            let alloc_end = aligned.checked_add(size)?;
            if alloc_end <= blk_end {
                self.free_list.remove(idx);
                if aligned > blk_start {
                    self.free_list.push((blk_start, aligned - blk_start));
                }
                if blk_end > alloc_end {
                    self.free_list.push((alloc_end, blk_end - alloc_end));
                }
                self.free_list.sort_unstable_by_key(|&(start, _)| start);
                self.allocations.insert(aligned, size);
                return Some(aligned);
            }
        }

        let aligned = align_up(self.cursor, align)?;
        let alloc_end = aligned.checked_add(size)?;
        if alloc_end > self.limit {
            return None;
        }
        self.cursor = alloc_end;
        self.allocations.insert(aligned, size);
        Some(aligned)
    }

    /// Frees a block previously returned by [`Self::alloc`], returning its size.
    ///
    /// Adjacent free blocks are coalesced immediately.
    pub fn free(&mut self, base_va: u32) -> Option<u32> {
        let size = self.allocations.remove(&base_va)?;
        self.free_list.push((base_va, size));
        self.free_list.sort_unstable_by_key(|&(start, _)| start);
        self.coalesce_free_list();
        Some(size)
    }

    /// Queries the tracked size of a live allocation starting at `base_va`.
    pub fn query_size(&self, base_va: u32) -> Option<u32> {
        self.allocations.get(&base_va).copied()
    }

    /// Returns the total bytes currently held by live allocations.
    pub fn total_allocated(&self) -> u32 {
        self.allocations
            .values()
            .copied()
            .fold(0u32, u32::saturating_add)
    }

    /// Returns the total arena span in bytes (`limit - base`).
    pub fn total_capacity(&self) -> u32 {
        self.limit.saturating_sub(self.base)
    }

    /// Returns approximate free bytes remaining in the arena.
    pub fn available_bytes(&self) -> u32 {
        self.total_capacity()
            .saturating_sub(self.total_allocated())
    }

    fn coalesce_free_list(&mut self) {
        if self.free_list.len() < 2 {
            return;
        }
        let mut merged: Vec<(u32, u32)> = Vec::with_capacity(self.free_list.len());
        for (start, size) in self.free_list.drain(..) {
            if let Some(last) = merged.last_mut()
                && last.0.checked_add(last.1) == Some(start)
            {
                last.1 = last.1.saturating_add(size);
                continue;
            }
            merged.push((start, size));
        }
        self.free_list = merged;
    }
}

/// Shared mutable state for the emulated Xbox kernel.
pub struct XboxKernelState {
    pub vfs: Arc<VirtualFileSystem>,
    pub allocator: Mutex<GuestAllocator>,
    pub handles: Mutex<HashMap<u32, Arc<SyncPrimitive>>>,
    pub next_handle: AtomicU32,
    pub symlinks: Mutex<HashMap<String, String>>,
    pub start_instant: Instant,
    pub ke_tick_count_va: AtomicU32,
    pub tls_zero_size: AtomicU32,
    pub tls_index_va: AtomicU32,
    pub next_tid: AtomicU32,
    pub display_fb_va: AtomicU32,
    pub spawned_threads: Mutex<Vec<JoinHandle<()>>>,
    pub last_thread_trap: Mutex<Option<ExecTrap>>,
}

impl XboxKernelState {
    /// Initializes kernel state with default Xbox drive symlinks (`D:`, `T:`, `Z:`).
    pub fn new(vfs: Arc<VirtualFileSystem>) -> Self {
        let mut symlinks = HashMap::new();
        symlinks.insert(r"\??\D:".to_string(), r"\Device\CdRom0".to_string());
        symlinks.insert(
            r"\??\T:".to_string(),
            r"\Device\Harddisk0\Partition1\TDATA\4541005b".to_string(),
        );
        symlinks.insert(
            r"\??\Z:".to_string(),
            r"\Device\Harddisk0\Partition2".to_string(),
        );

        Self {
            vfs,
            allocator: Mutex::new(GuestAllocator::new(
                GUEST_HEAP_BASE_VA,
                GUEST_HEAP_LIMIT_VA,
            )),
            handles: Mutex::new(HashMap::new()),
            next_handle: AtomicU32::new(0x100),
            symlinks: Mutex::new(symlinks),
            start_instant: Instant::now(),
            ke_tick_count_va: AtomicU32::new(0),
            tls_zero_size: AtomicU32::new(0),
            tls_index_va: AtomicU32::new(0),
            next_tid: AtomicU32::new(2),
            display_fb_va: AtomicU32::new(0),
            spawned_threads: Mutex::new(Vec::new()),
            last_thread_trap: Mutex::new(None),
        }
    }

    /// Inserts `obj` into the handle table and returns its newly assigned guest handle.
    pub fn insert_handle(&self, obj: KernelObject) -> u32 {
        let handle = self.next_handle.fetch_add(4, Ordering::Relaxed);
        let prim = Arc::new(SyncPrimitive::new(obj));
        self.handles.lock().unwrap().insert(handle, prim);
        handle
    }

    /// Looks up a live kernel handle.
    pub fn get_handle(&self, handle: u32) -> Option<Arc<SyncPrimitive>> {
        self.handles.lock().unwrap().get(&handle).cloned()
    }

    /// Removes a handle from the handle table, returning `true` if it existed.
    pub fn close_handle(&self, handle: u32) -> bool {
        self.handles.lock().unwrap().remove(&handle).is_some()
    }

    /// Returns elapsed milliseconds since kernel startup, wrapping at `u32::MAX`.
    pub fn tick_count_ms(&self) -> u32 {
        self.start_instant.elapsed().as_millis() as u32
    }

    /// Resolves a symlink prefix if present; otherwise returns `path` unchanged.
    pub fn resolve_symlink(&self, path: &str) -> String {
        let symlinks = self.symlinks.lock().unwrap();
        let lower = path.to_ascii_lowercase();
        for (link, target) in symlinks.iter() {
            let link_lower = link.to_ascii_lowercase();
            if lower == link_lower {
                return target.clone();
            }
            if let Some(rest) = lower.strip_prefix(&link_lower)
                && (rest.starts_with('\\') || rest.starts_with('/'))
            {
                let suffix = &path[link.len()..];
                return format!("{target}{suffix}");
            }
        }
        path.to_string()
    }
}

#[inline]
pub(crate) fn align_up(value: u32, align: u32) -> Option<u32> {
    if align <= 1 {
        return Some(value);
    }
    let mask = align - 1;
    value.checked_add(mask).map(|v| v & !mask)
}

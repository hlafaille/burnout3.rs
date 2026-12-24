//! 4 GiB demand-paged guest memory arena and per-page permission tracking.

use std::alloc::{Layout, alloc_zeroed, dealloc, handle_alloc_error};
use std::fmt;
use std::hash::{Hash, Hasher};
use std::marker::PhantomData;
use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicU8, AtomicU32, Ordering};

use bitflags::bitflags;
use bytemuck::Pod;
use thiserror::Error;

/// Total size of the 32-bit Xbox guest virtual address space (4 GiB).
pub const GUEST_SPACE_SIZE: usize = 1usize << 32;

/// Guest page size in bytes (4 KiB).
pub const PAGE_SIZE: usize = 4096;

const PAGE_SHIFT: u32 = 12;
const NUM_PAGES: usize = GUEST_SPACE_SIZE / PAGE_SIZE;

/// Extra zeroed guard bytes appended after `0xFFFF_FFFF` so unaligned scalar
/// reads/writes up to 16 bytes (`u128`) at `0xFFFF_FFFC..=0xFFFF_FFFF` never
/// go out of bounds.
const GUARD_TAIL_SIZE: usize = 16;
const ARENA_SIZE: usize = GUEST_SPACE_SIZE + GUARD_TAIL_SIZE;
const ARENA_ALIGN: usize = 16;

/// Null-page guard region (`0x0000_0000..0x0001_0000`), initialized to `PagePerm::NONE`.
const NULL_GUARD_END: u32 = 0x0001_0000;

/// Typed 32-bit guest virtual pointer.
#[repr(transparent)]
pub struct GuestPtr<T>(pub u32, PhantomData<fn() -> T>);

impl<T> GuestPtr<T> {
    /// Creates a new guest pointer from a 32-bit virtual address.
    #[inline]
    pub const fn new(addr: u32) -> Self {
        Self(addr, PhantomData)
    }

    /// Returns the raw 32-bit guest virtual address.
    #[inline]
    pub const fn addr(self) -> u32 {
        self.0
    }

    /// Returns `true` if the guest address is zero.
    #[inline]
    pub const fn is_null(self) -> bool {
        self.0 == 0
    }

    /// Advances the pointer by `count` elements of `T`, wrapping modulo `2^32`.
    #[inline]
    pub const fn add(self, count: u32) -> Self {
        let byte_offset = count.wrapping_mul(std::mem::size_of::<T>() as u32);
        Self::new(self.0.wrapping_add(byte_offset))
    }
}

impl<T> fmt::Debug for GuestPtr<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "GuestPtr({:#010x})", self.0)
    }
}

impl<T> Clone for GuestPtr<T> {
    #[inline]
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for GuestPtr<T> {}

impl<T> PartialEq for GuestPtr<T> {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

impl<T> Eq for GuestPtr<T> {}

impl<T> Hash for GuestPtr<T> {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.hash(state);
    }
}

bitflags! {
    /// Per-page guest memory permission flags.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub struct PagePerm: u8 {
        /// No access permitted.
        const NONE  = 0;
        /// Read access permitted.
        const READ  = 1;
        /// Write access permitted.
        const WRITE = 2;
        /// Execute access permitted.
        const EXEC  = 4;
    }
}

/// Fault returned when a guest memory access violates page permissions or bounds.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum MemFault {
    /// Attempted to read from a page lacking `PagePerm::READ` (or out of arena bounds).
    #[error("unmapped read at guest VA {va:#010x} (size {size})")]
    UnmappedRead { va: u32, size: usize },
    /// Attempted to write to a page lacking `PagePerm::WRITE` (or misaligned/out-of-bounds atomic).
    #[error("unmapped write at guest VA {va:#010x} (size {size})")]
    UnmappedWrite { va: u32, size: usize },
}

/// 4 GiB flat guest virtual address space with a 16-byte guard tail and
/// per-4 KiB-page permission table.
pub struct GuestMemory {
    base: NonNull<u8>,
    perms: Box<[AtomicU8; NUM_PAGES]>,
}

// SAFETY: `GuestMemory` owns the backing allocation exclusively and synchronizes
// permission updates via atomics; callers access guest data via `&self` with the
// same concurrency contract as shared physical RAM.
unsafe impl Send for GuestMemory {}
unsafe impl Sync for GuestMemory {}

impl Default for GuestMemory {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for GuestMemory {
    fn drop(&mut self) {
        // SAFETY: `self.base` was allocated with `Self::arena_layout()` in `Self::new()`.
        unsafe {
            dealloc(self.base.as_ptr(), Self::arena_layout());
        }
    }
}

impl GuestMemory {
    /// Allocates a zero-initialized 4 GiB + 16-byte guest memory arena.
    ///
    /// Pages in `0x0000_0000..0x0001_0000` are initialized to [`PagePerm::NONE`]
    /// to catch null-pointer dereferences; all remaining pages start as
    /// `PagePerm::READ | PagePerm::WRITE`.
    pub fn new() -> Self {
        let layout = Self::arena_layout();
        // SAFETY: `layout` has non-zero size and power-of-two alignment.
        let raw = unsafe { alloc_zeroed(layout) };
        let Some(base) = NonNull::new(raw) else {
            handle_alloc_error(layout);
        };

        let perms = Self::alloc_perms();
        Self { base, perms }
    }

    fn arena_layout() -> Layout {
        Layout::from_size_align(ARENA_SIZE, ARENA_ALIGN).expect("valid GuestMemory layout")
    }

    fn alloc_perms() -> Box<[AtomicU8; NUM_PAGES]> {
        let mut vec = Vec::with_capacity(NUM_PAGES);
        let null_pages = (NULL_GUARD_END as usize) / PAGE_SIZE;
        let rw = (PagePerm::READ | PagePerm::WRITE).bits();
        let none = PagePerm::NONE.bits();
        for page in 0..NUM_PAGES {
            vec.push(AtomicU8::new(if page < null_pages { none } else { rw }));
        }
        vec.into_boxed_slice()
            .try_into()
            .unwrap_or_else(|_| unreachable!())
    }

    /// Sets permissions for all 4 KiB pages overlapping `[start_va, start_va + len)`.
    pub fn set_permissions(&self, start_va: u32, len: usize, perm: PagePerm) {
        if len == 0 {
            return;
        }
        let first_page = (start_va as usize) >> PAGE_SHIFT;
        let last_byte = (start_va as usize)
            .saturating_add(len - 1)
            .min(GUEST_SPACE_SIZE - 1);
        let last_page = last_byte >> PAGE_SHIFT;
        let bits = perm.bits();
        for page in first_page..=last_page {
            self.perms[page].store(bits, Ordering::Release);
        }
    }

    /// Returns the permissions of the 4 KiB page containing `va`.
    #[inline]
    pub fn get_permissions(&self, va: u32) -> PagePerm {
        let page = (va as usize) >> PAGE_SHIFT;
        PagePerm::from_bits_truncate(self.perms[page].load(Ordering::Acquire))
    }

    #[inline]
    fn check_range(&self, va: u32, size: usize, required: PagePerm) -> bool {
        if size == 0 {
            return true;
        }
        let Some(end) = (va as usize).checked_add(size) else {
            return false;
        };
        if end > ARENA_SIZE {
            return false;
        }
        let first_page = (va as usize) >> PAGE_SHIFT;
        let last_byte = (end - 1).min(GUEST_SPACE_SIZE - 1);
        let last_page = last_byte >> PAGE_SHIFT;
        for page in first_page..=last_page {
            let perm = PagePerm::from_bits_truncate(self.perms[page].load(Ordering::Acquire));
            if !perm.contains(required) {
                return false;
            }
        }
        true
    }

    #[inline]
    fn check_read(&self, va: u32, size: usize) -> Result<(), MemFault> {
        if self.check_range(va, size, PagePerm::READ) {
            Ok(())
        } else {
            Err(MemFault::UnmappedRead { va, size })
        }
    }

    #[inline]
    fn check_write(&self, va: u32, size: usize) -> Result<(), MemFault> {
        if self.check_range(va, size, PagePerm::WRITE) {
            Ok(())
        } else {
            Err(MemFault::UnmappedWrite { va, size })
        }
    }

    #[inline]
    fn read_array<const N: usize>(&self, va: u32) -> Result<[u8; N], MemFault> {
        self.check_read(va, N)?;
        // SAFETY: `check_read` verified both permissions and `va + N <= ARENA_SIZE`.
        let val = unsafe {
            let src = self.base.as_ptr().add(va as usize).cast::<[u8; N]>();
            src.read_unaligned()
        };
        Ok(val)
    }

    #[inline]
    fn write_array<const N: usize>(&self, va: u32, bytes: [u8; N]) -> Result<(), MemFault> {
        self.check_write(va, N)?;
        // SAFETY: `check_write` verified both permissions and `va + N <= ARENA_SIZE`.
        unsafe {
            let dst = self.base.as_ptr().add(va as usize).cast::<[u8; N]>();
            dst.write_unaligned(bytes);
        }
        Ok(())
    }

    #[inline]
    pub fn read_u8(&self, va: u32) -> Result<u8, MemFault> {
        Ok(u8::from_le_bytes(self.read_array::<1>(va)?))
    }

    #[inline]
    pub fn read_u16(&self, va: u32) -> Result<u16, MemFault> {
        Ok(u16::from_le_bytes(self.read_array::<2>(va)?))
    }

    #[inline]
    pub fn read_u32(&self, va: u32) -> Result<u32, MemFault> {
        Ok(u32::from_le_bytes(self.read_array::<4>(va)?))
    }

    #[inline]
    pub fn read_u64(&self, va: u32) -> Result<u64, MemFault> {
        Ok(u64::from_le_bytes(self.read_array::<8>(va)?))
    }

    #[inline]
    pub fn read_u128(&self, va: u32) -> Result<u128, MemFault> {
        Ok(u128::from_le_bytes(self.read_array::<16>(va)?))
    }

    #[inline]
    pub fn read_f32(&self, va: u32) -> Result<f32, MemFault> {
        Ok(f32::from_le_bytes(self.read_array::<4>(va)?))
    }

    #[inline]
    pub fn write_u8(&self, va: u32, val: u8) -> Result<(), MemFault> {
        self.write_array(va, val.to_le_bytes())
    }

    #[inline]
    pub fn write_u16(&self, va: u32, val: u16) -> Result<(), MemFault> {
        self.write_array(va, val.to_le_bytes())
    }

    #[inline]
    pub fn write_u32(&self, va: u32, val: u32) -> Result<(), MemFault> {
        self.write_array(va, val.to_le_bytes())
    }

    #[inline]
    pub fn write_u64(&self, va: u32, val: u64) -> Result<(), MemFault> {
        self.write_array(va, val.to_le_bytes())
    }

    #[inline]
    pub fn write_u128(&self, va: u32, val: u128) -> Result<(), MemFault> {
        self.write_array(va, val.to_le_bytes())
    }

    #[inline]
    pub fn write_f32(&self, va: u32, val: f32) -> Result<(), MemFault> {
        self.write_array(va, val.to_le_bytes())
    }

    /// Reads a plain-old-data struct `T` from guest address `ptr`.
    pub fn read_struct<T: Pod>(&self, ptr: GuestPtr<T>) -> Result<T, MemFault> {
        let mut out = T::zeroed();
        self.read_bytes(ptr.addr(), bytemuck::bytes_of_mut(&mut out))?;
        Ok(out)
    }

    /// Writes a plain-old-data struct `T` to guest address `ptr`.
    pub fn write_struct<T: Pod>(&self, ptr: GuestPtr<T>, val: &T) -> Result<(), MemFault> {
        self.write_bytes(ptr.addr(), bytemuck::bytes_of(val))
    }

    /// Copies `dst.len()` bytes starting at `va` into `dst`.
    ///
    /// Checks all spanned pages before copying.
    pub fn read_bytes(&self, va: u32, dst: &mut [u8]) -> Result<(), MemFault> {
        let len = dst.len();
        self.check_read(va, len)?;
        if len == 0 {
            return Ok(());
        }
        // SAFETY: `check_read` verified permissions and `va + len <= ARENA_SIZE`.
        unsafe {
            let src = self.base.as_ptr().add(va as usize);
            ptr::copy_nonoverlapping(src, dst.as_mut_ptr(), len);
        }
        Ok(())
    }

    /// Copies `src` into guest memory starting at `va`.
    ///
    /// Checks all spanned pages before writing so a fault never partially mutates memory.
    pub fn write_bytes(&self, va: u32, src: &[u8]) -> Result<(), MemFault> {
        let len = src.len();
        self.check_write(va, len)?;
        if len == 0 {
            return Ok(());
        }
        // SAFETY: `check_write` verified permissions and `va + len <= ARENA_SIZE`.
        unsafe {
            let dst = self.base.as_ptr().add(va as usize);
            ptr::copy_nonoverlapping(src.as_ptr(), dst, len);
        }
        Ok(())
    }

    /// Reads a NUL-terminated string starting at `va`, reading at most `max_len` bytes.
    pub fn read_cstring(&self, va: u32, max_len: usize) -> Result<String, MemFault> {
        let mut buf = Vec::new();
        for i in 0..max_len {
            let addr = va.wrapping_add(i as u32);
            let b = self.read_u8(addr)?;
            if b == 0 {
                break;
            }
            buf.push(b);
        }
        Ok(String::from_utf8_lossy(&buf).into_owned())
    }

    /// Performs an atomic 32-bit compare-and-exchange at `va`.
    ///
    /// Requires 4-byte alignment and both `PagePerm::READ` and `PagePerm::WRITE`.
    /// Returns the previous value stored at `va`.
    pub fn atomic_cmpxchg_u32(
        &self,
        va: u32,
        expected: u32,
        desired: u32,
    ) -> Result<u32, MemFault> {
        let atomic = self.atomic_u32_ref(va)?;
        let prev = match atomic.compare_exchange(
            expected,
            desired,
            Ordering::SeqCst,
            Ordering::SeqCst,
        ) {
            Ok(v) | Err(v) => v,
        };
        Ok(prev)
    }

    /// Performs an atomic 32-bit fetch-and-add at `va`.
    ///
    /// Requires 4-byte alignment and both `PagePerm::READ` and `PagePerm::WRITE`.
    /// Returns the previous value stored at `va`.
    pub fn atomic_fetch_add_u32(&self, va: u32, delta: u32) -> Result<u32, MemFault> {
        let atomic = self.atomic_u32_ref(va)?;
        Ok(atomic.fetch_add(delta, Ordering::SeqCst))
    }

    #[inline]
    fn atomic_u32_ref(&self, va: u32) -> Result<&AtomicU32, MemFault> {
        self.check_read(va, 4)?;
        self.check_write(va, 4)?;
        if va & 3 != 0 {
            return Err(MemFault::UnmappedWrite { va, size: 4 });
        }
        // SAFETY: `self.base` is 16-byte aligned and `va` is 4-byte aligned, so `ptr` is
        // 4-byte aligned. Permissions and bounds were checked above.
        unsafe {
            let ptr = self.base.as_ptr().add(va as usize).cast::<u32>();
            Ok(AtomicU32::from_ptr(ptr))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytemuck::{Pod, Zeroable};

    #[test]
    fn guest_memory_enforces_null_page_rdata_and_top_boundary() {
        let mem = GuestMemory::new();
        assert!(matches!(
            mem.read_u32(0x0000_0014),
            Err(MemFault::UnmappedRead { va: 0x14, .. })
        ));

        mem.set_permissions(0x0036_B000, 0x1000, PagePerm::READ | PagePerm::WRITE);
        mem.write_u32(0x0036_B7C0, 0xDEAD_BEEF).unwrap();
        mem.set_permissions(0x0036_B000, 0x1000, PagePerm::READ);
        assert_eq!(mem.read_u32(0x0036_B7C0).unwrap(), 0xDEAD_BEEF);
        assert!(matches!(
            mem.write_u32(0x0036_B7C0, 1),
            Err(MemFault::UnmappedWrite { .. })
        ));

        mem.set_permissions(0xFFFF_F000, 0x1000, PagePerm::READ | PagePerm::WRITE);
        mem.write_u32(0xFFFF_FFFC, 0x1122_3344).unwrap();
        assert_eq!(mem.read_u32(0xFFFF_FFFC).unwrap(), 0x1122_3344);
    }

    #[test]
    fn u128_at_top_boundary_uses_guard_tail() {
        let mem = GuestMemory::new();
        mem.set_permissions(0xFFFF_F000, 0x1000, PagePerm::READ | PagePerm::WRITE);
        let value: u128 = 0x0102_0304_0506_0708_1112_1314_1516_1718;
        mem.write_u128(0xFFFF_FFFC, value).unwrap();
        assert_eq!(mem.read_u128(0xFFFF_FFFC).unwrap(), value);
        assert_eq!(mem.read_u32(0xFFFF_FFFC).unwrap(), 0x1516_1718);
    }

    #[test]
    fn read_cstring_handles_nul_max_len_and_fault() {
        let mem = GuestMemory::new();
        let base = 0x0020_0000;
        mem.write_bytes(base, b"Burnout 3\0trailing").unwrap();
        assert_eq!(mem.read_cstring(base, 32).unwrap(), "Burnout 3");
        assert_eq!(mem.read_cstring(base, 7).unwrap(), "Burnout");
        assert!(matches!(
            mem.read_cstring(0x0000_0000, 8),
            Err(MemFault::UnmappedRead { va: 0, size: 1 })
        ));
    }

    #[test]
    fn read_and_write_struct_roundtrip() {
        #[repr(C)]
        #[derive(Debug, Clone, Copy, PartialEq, Pod, Zeroable)]
        struct TestHeader {
            magic: u32,
            version: u16,
            flags: u16,
            scale: f32,
        }

        let mem = GuestMemory::new();
        let ptr = GuestPtr::<TestHeader>::new(0x0021_0004);
        let expected = TestHeader {
            magic: 0x3045_4258,
            version: 1,
            flags: 0x0042,
            scale: 2.5,
        };
        mem.write_struct(ptr, &expected).unwrap();
        assert_eq!(mem.read_struct(ptr).unwrap(), expected);
        assert_eq!(ptr.add(2).addr(), 0x0021_0004 + 24);
        assert!(!ptr.is_null());
        assert!(GuestPtr::<u8>::new(0).is_null());
    }

    #[test]
    fn atomic_ops_update_and_check_alignment_and_perms() {
        let mem = GuestMemory::new();
        let addr = 0x0022_0000;
        mem.write_u32(addr, 10).unwrap();

        assert_eq!(mem.atomic_cmpxchg_u32(addr, 99, 20).unwrap(), 10);
        assert_eq!(mem.read_u32(addr).unwrap(), 10);

        assert_eq!(mem.atomic_cmpxchg_u32(addr, 10, 20).unwrap(), 10);
        assert_eq!(mem.read_u32(addr).unwrap(), 20);

        assert_eq!(mem.atomic_fetch_add_u32(addr, 5).unwrap(), 20);
        assert_eq!(mem.read_u32(addr).unwrap(), 25);

        // Misaligned atomic fails.
        assert!(matches!(
            mem.atomic_cmpxchg_u32(addr + 2, 0, 1),
            Err(MemFault::UnmappedWrite { va, size: 4 }) if va == addr + 2
        ));
        assert!(matches!(
            mem.atomic_fetch_add_u32(addr + 1, 1),
            Err(MemFault::UnmappedWrite { va, size: 4 }) if va == addr + 1
        ));

        // Read-only page fails atomic write.
        mem.set_permissions(addr, PAGE_SIZE, PagePerm::READ);
        assert!(matches!(
            mem.atomic_fetch_add_u32(addr, 1),
            Err(MemFault::UnmappedWrite { va, size: 4 }) if va == addr
        ));
    }

    #[test]
    fn multi_page_bytes_crossing_read_only_boundary() {
        let mem = GuestMemory::new();
        let rw_page = 0x0030_0000;
        let ro_page = rw_page + PAGE_SIZE as u32;

        mem.write_u32(rw_page + 0x0FF8, 0xAAAA_BBBB).unwrap();
        mem.write_u32(ro_page, 0xCCCC_DDDD).unwrap();
        mem.set_permissions(ro_page, PAGE_SIZE, PagePerm::READ);

        let start = rw_page + 0x0FF8;
        let mut buf = [0u8; 16];
        mem.read_bytes(start, &mut buf).unwrap();
        assert_eq!(&buf[0..4], &0xAAAA_BBBBu32.to_le_bytes());
        assert_eq!(&buf[8..12], &0xCCCC_DDDDu32.to_le_bytes());

        // Write crossing into the read-only page must fail without modifying `rw_page`.
        let payload = [0x5Au8; 16];
        assert!(matches!(
            mem.write_bytes(start, &payload),
            Err(MemFault::UnmappedWrite { va, size: 16 }) if va == start
        ));
        assert_eq!(mem.read_u32(start).unwrap(), 0xAAAA_BBBB);
        assert_eq!(mem.read_u32(ro_page).unwrap(), 0xCCCC_DDDD);
    }

    #[test]
    fn scalar_helpers_roundtrip() {
        let mem = GuestMemory::new();
        let base = 0x0024_0000;
        mem.write_u8(base, 0xAB).unwrap();
        mem.write_u16(base + 1, 0xCDEF).unwrap();
        mem.write_u64(base + 3, 0x0123_4567_89AB_CDEF).unwrap();
        mem.write_f32(base + 11, 3.25).unwrap();

        assert_eq!(mem.read_u8(base).unwrap(), 0xAB);
        assert_eq!(mem.read_u16(base + 1).unwrap(), 0xCDEF);
        assert_eq!(mem.read_u64(base + 3).unwrap(), 0x0123_4567_89AB_CDEF);
        assert_eq!(mem.read_f32(base + 11).unwrap(), 3.25);
        assert_eq!(mem.get_permissions(0x0000_0000), PagePerm::NONE);
        assert_eq!(
            mem.get_permissions(base),
            PagePerm::READ | PagePerm::WRITE
        );
    }
}

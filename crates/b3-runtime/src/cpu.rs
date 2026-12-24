//! Xbox x86 CPU execution context: GPRs, EFLAGS, x87 FPU stack, SSE1 state, and `FS:` TIB access.

use std::cmp::Ordering;

use crate::memory::{GuestMemory, MemFault};

/// x87 FPU status word condition code bits.
const FPU_C0: u16 = 1 << 8;
const FPU_C2: u16 = 1 << 10;
const FPU_C3: u16 = 1 << 14;
const FPU_CC_MASK: u16 = FPU_C0 | FPU_C2 | FPU_C3;

/// Default x87 control word (all exceptions masked, 64-bit precision, round-to-nearest).
const DEFAULT_FPU_CONTROL_WORD: u16 = 0x037F;

/// Default SSE MXCSR value (all exceptions masked, round-to-nearest).
const DEFAULT_MXCSR: u32 = 0x1F80;

/// EFLAGS bit positions.
const EFLAGS_CF: u32 = 1 << 0;
const EFLAGS_RESERVED_1: u32 = 1 << 1;
const EFLAGS_PF: u32 = 1 << 2;
const EFLAGS_AF: u32 = 1 << 4;
const EFLAGS_ZF: u32 = 1 << 6;
const EFLAGS_SF: u32 = 1 << 7;
const EFLAGS_DF: u32 = 1 << 10;
const EFLAGS_OF: u32 = 1 << 11;

/// x87 floating-point register stack and control/status state.
#[derive(Clone, Debug, PartialEq)]
pub struct FpuState {
    /// Physical x87 register file (ST(i) maps to `regs[(top + i) & 7]`).
    pub regs: [f64; 8],
    /// Stack top pointer (`0..=7`).
    pub top: u8,
    /// x87 control word.
    pub control_word: u16,
    /// x87 status word.
    pub status_word: u16,
    /// x87 tag word.
    pub tag_word: u16,
}

impl Default for FpuState {
    fn default() -> Self {
        Self::new()
    }
}

impl FpuState {
    /// Creates a new x87 FPU state with control word `0x037F`, status word `0`, and top `0`.
    pub fn new() -> Self {
        Self {
            regs: [0.0; 8],
            top: 0,
            control_word: DEFAULT_FPU_CONTROL_WORD,
            status_word: 0,
            tag_word: 0xFFFF,
        }
    }

    /// Decrements `top` modulo 8 and writes `val` to the new `ST(0)`.
    #[inline]
    pub fn push(&mut self, val: f64) {
        self.top = self.top.wrapping_sub(1) & 7;
        self.regs[self.top as usize] = val;
    }

    /// Reads `ST(0)` and increments `top` modulo 8.
    #[inline]
    pub fn pop(&mut self) -> f64 {
        let val = self.regs[self.top as usize];
        self.top = self.top.wrapping_add(1) & 7;
        val
    }

    /// Reads `ST(idx)` relative to the current `top`.
    #[inline]
    pub fn st(&self, idx: usize) -> f64 {
        self.regs[(self.top as usize + idx) & 7]
    }

    /// Writes `val` to `ST(idx)` relative to the current `top`.
    #[inline]
    pub fn set_st(&mut self, idx: usize, val: f64) {
        self.regs[(self.top as usize + idx) & 7] = val;
    }

    /// Compares `a` against `b` and updates the C3/C2/C0 condition bits in `status_word`.
    ///
    /// - `a > b`: `C3=0, C2=0, C0=0`
    /// - `a < b`: `C3=0, C2=0, C0=1`
    /// - `a == b`: `C3=1, C2=0, C0=0`
    /// - unordered (`NaN`): `C3=1, C2=1, C0=1`
    #[inline]
    pub fn compare(&mut self, a: f64, b: f64) {
        let cc = match a.partial_cmp(&b) {
            Some(Ordering::Greater) => 0,
            Some(Ordering::Less) => FPU_C0,
            Some(Ordering::Equal) => FPU_C3,
            None => FPU_C3 | FPU_C2 | FPU_C0,
        };
        self.status_word = (self.status_word & !FPU_CC_MASK) | cc;
    }
}

/// 32-bit Xbox x86 CPU execution context for recompiled guest threads.
#[derive(Clone, Debug, PartialEq)]
pub struct CpuContext {
    pub eax: u32,
    pub ecx: u32,
    pub edx: u32,
    pub ebx: u32,
    pub esp: u32,
    pub ebp: u32,
    pub esi: u32,
    pub edi: u32,
    pub eip: u32,

    pub cf: bool,
    pub pf: bool,
    pub af: bool,
    pub zf: bool,
    pub sf: bool,
    pub of: bool,
    pub df: bool,

    pub fpu: FpuState,

    pub xmm: [[u32; 4]; 8],
    pub mm: [u64; 8],
    pub mxcsr: u32,

    pub fs_base: u32,
    pub thread_id: u32,
}

impl CpuContext {
    /// Creates a new CPU context positioned at `entry_eip` with stack pointer `initial_esp`.
    pub fn new(entry_eip: u32, initial_esp: u32) -> Self {
        Self {
            eax: 0,
            ecx: 0,
            edx: 0,
            ebx: 0,
            esp: initial_esp,
            ebp: 0,
            esi: 0,
            edi: 0,
            eip: entry_eip,
            cf: false,
            pf: false,
            af: false,
            zf: false,
            sf: false,
            of: false,
            df: false,
            fpu: FpuState::new(),
            xmm: [[0; 4]; 8],
            mm: [0; 8],
            mxcsr: DEFAULT_MXCSR,
            fs_base: 0,
            thread_id: 0,
        }
    }

    // --- 8-bit and 16-bit sub-register accessors (preserving upper bits) ---

    #[inline]
    pub fn al(&self) -> u8 {
        self.eax as u8
    }

    #[inline]
    pub fn ah(&self) -> u8 {
        (self.eax >> 8) as u8
    }

    #[inline]
    pub fn ax(&self) -> u16 {
        self.eax as u16
    }

    #[inline]
    pub fn set_al(&mut self, val: u8) {
        self.eax = (self.eax & 0xFFFF_FF00) | (val as u32);
    }

    #[inline]
    pub fn set_ah(&mut self, val: u8) {
        self.eax = (self.eax & 0xFFFF_00FF) | ((val as u32) << 8);
    }

    #[inline]
    pub fn set_ax(&mut self, val: u16) {
        self.eax = (self.eax & 0xFFFF_0000) | (val as u32);
    }

    #[inline]
    pub fn cl(&self) -> u8 {
        self.ecx as u8
    }

    #[inline]
    pub fn ch(&self) -> u8 {
        (self.ecx >> 8) as u8
    }

    #[inline]
    pub fn cx(&self) -> u16 {
        self.ecx as u16
    }

    #[inline]
    pub fn set_cl(&mut self, val: u8) {
        self.ecx = (self.ecx & 0xFFFF_FF00) | (val as u32);
    }

    #[inline]
    pub fn set_ch(&mut self, val: u8) {
        self.ecx = (self.ecx & 0xFFFF_00FF) | ((val as u32) << 8);
    }

    #[inline]
    pub fn set_cx(&mut self, val: u16) {
        self.ecx = (self.ecx & 0xFFFF_0000) | (val as u32);
    }

    #[inline]
    pub fn dl(&self) -> u8 {
        self.edx as u8
    }

    #[inline]
    pub fn dh(&self) -> u8 {
        (self.edx >> 8) as u8
    }

    #[inline]
    pub fn dx(&self) -> u16 {
        self.edx as u16
    }

    #[inline]
    pub fn set_dl(&mut self, val: u8) {
        self.edx = (self.edx & 0xFFFF_FF00) | (val as u32);
    }

    #[inline]
    pub fn set_dh(&mut self, val: u8) {
        self.edx = (self.edx & 0xFFFF_00FF) | ((val as u32) << 8);
    }

    #[inline]
    pub fn set_dx(&mut self, val: u16) {
        self.edx = (self.edx & 0xFFFF_0000) | (val as u32);
    }

    #[inline]
    pub fn bl(&self) -> u8 {
        self.ebx as u8
    }

    #[inline]
    pub fn bh(&self) -> u8 {
        (self.ebx >> 8) as u8
    }

    #[inline]
    pub fn bx(&self) -> u16 {
        self.ebx as u16
    }

    #[inline]
    pub fn set_bl(&mut self, val: u8) {
        self.ebx = (self.ebx & 0xFFFF_FF00) | (val as u32);
    }

    #[inline]
    pub fn set_bh(&mut self, val: u8) {
        self.ebx = (self.ebx & 0xFFFF_00FF) | ((val as u32) << 8);
    }

    #[inline]
    pub fn set_bx(&mut self, val: u16) {
        self.ebx = (self.ebx & 0xFFFF_0000) | (val as u32);
    }

    #[inline]
    pub fn sp(&self) -> u16 {
        self.esp as u16
    }

    #[inline]
    pub fn set_sp(&mut self, val: u16) {
        self.esp = (self.esp & 0xFFFF_0000) | (val as u32);
    }

    #[inline]
    pub fn bp(&self) -> u16 {
        self.ebp as u16
    }

    #[inline]
    pub fn set_bp(&mut self, val: u16) {
        self.ebp = (self.ebp & 0xFFFF_0000) | (val as u32);
    }

    #[inline]
    pub fn si(&self) -> u16 {
        self.esi as u16
    }

    #[inline]
    pub fn set_si(&mut self, val: u16) {
        self.esi = (self.esi & 0xFFFF_0000) | (val as u32);
    }

    #[inline]
    pub fn di(&self) -> u16 {
        self.edi as u16
    }

    #[inline]
    pub fn set_di(&mut self, val: u16) {
        self.edi = (self.edi & 0xFFFF_0000) | (val as u32);
    }

    // --- EFLAGS packing/unpacking ---

    /// Packs the modeled flags into a 32-bit `EFLAGS` value (bit 1 is always set).
    #[inline]
    pub fn eflags_u32(&self) -> u32 {
        let mut flags = EFLAGS_RESERVED_1;
        if self.cf {
            flags |= EFLAGS_CF;
        }
        if self.pf {
            flags |= EFLAGS_PF;
        }
        if self.af {
            flags |= EFLAGS_AF;
        }
        if self.zf {
            flags |= EFLAGS_ZF;
        }
        if self.sf {
            flags |= EFLAGS_SF;
        }
        if self.df {
            flags |= EFLAGS_DF;
        }
        if self.of {
            flags |= EFLAGS_OF;
        }
        flags
    }

    /// Unpacks a 32-bit `EFLAGS` value into the modeled flag fields.
    #[inline]
    pub fn set_eflags_u32(&mut self, flags: u32) {
        self.cf = (flags & EFLAGS_CF) != 0;
        self.pf = (flags & EFLAGS_PF) != 0;
        self.af = (flags & EFLAGS_AF) != 0;
        self.zf = (flags & EFLAGS_ZF) != 0;
        self.sf = (flags & EFLAGS_SF) != 0;
        self.df = (flags & EFLAGS_DF) != 0;
        self.of = (flags & EFLAGS_OF) != 0;
    }

    // --- Arithmetic & flag helpers ---

    /// Returns `true` if `val` has an even number of set bits (x86 parity flag).
    #[inline]
    pub fn parity8(val: u8) -> bool {
        (val.count_ones() & 1) == 0
    }

    #[inline]
    fn set_szp32(&mut self, res: u32) {
        self.zf = res == 0;
        self.sf = (res & 0x8000_0000) != 0;
        self.pf = Self::parity8(res as u8);
    }

    /// Computes `a + b` (wrapping modulo `2^32`) and updates CF, PF, AF, ZF, SF, OF.
    #[inline]
    pub fn add32(&mut self, a: u32, b: u32) -> u32 {
        let sum = (a as u64) + (b as u64);
        let res = sum as u32;
        self.cf = sum > (u32::MAX as u64);
        self.of = (((a ^ res) & (b ^ res)) & 0x8000_0000) != 0;
        self.af = ((a ^ b ^ res) & 0x10) != 0;
        self.set_szp32(res);
        res
    }

    /// Computes `a + b + CF` (wrapping modulo `2^32`) and updates CF, PF, AF, ZF, SF, OF.
    #[inline]
    pub fn adc32(&mut self, a: u32, b: u32) -> u32 {
        let carry_in = self.cf as u64;
        let sum = (a as u64) + (b as u64) + carry_in;
        let res = sum as u32;
        self.cf = sum > (u32::MAX as u64);
        self.of = (((a ^ res) & (b ^ res)) & 0x8000_0000) != 0;
        self.af = ((a ^ b ^ res) & 0x10) != 0;
        self.set_szp32(res);
        res
    }

    /// Computes `a - b` (wrapping modulo `2^32`) and updates CF, PF, AF, ZF, SF, OF.
    #[inline]
    pub fn sub32(&mut self, a: u32, b: u32) -> u32 {
        let res = a.wrapping_sub(b);
        self.cf = a < b;
        self.of = (((a ^ b) & (a ^ res)) & 0x8000_0000) != 0;
        self.af = ((a ^ b ^ res) & 0x10) != 0;
        self.set_szp32(res);
        res
    }

    /// Computes `a - b - CF` (wrapping modulo `2^32`) and updates CF, PF, AF, ZF, SF, OF.
    #[inline]
    pub fn sbb32(&mut self, a: u32, b: u32) -> u32 {
        let borrow_in = self.cf as u64;
        let rhs = (b as u64) + borrow_in;
        let res = (a as u64).wrapping_sub(rhs) as u32;
        self.cf = (a as u64) < rhs;
        self.of = (((a ^ b) & (a ^ res)) & 0x8000_0000) != 0;
        self.af = ((a ^ b ^ res) & 0x10) != 0;
        self.set_szp32(res);
        res
    }

    /// Compares `a` and `b` by computing `a - b` for flags without returning the difference.
    #[inline]
    pub fn cmp32(&mut self, a: u32, b: u32) {
        let _ = self.sub32(a, b);
    }

    /// Updates flags for a 32-bit bitwise logic operation: clears CF/OF and sets PF/ZF/SF.
    #[inline]
    pub fn logic32(&mut self, result: u32) -> u32 {
        self.cf = false;
        self.of = false;
        self.set_szp32(result);
        result
    }

    // --- Stack helpers ---

    /// Decrements `esp` by 4 and writes `val` to guest memory at the new `esp`.
    #[inline]
    pub fn push32(&mut self, mem: &GuestMemory, val: u32) -> Result<(), MemFault> {
        let new_esp = self.esp.wrapping_sub(4);
        mem.write_u32(new_esp, val)?;
        self.esp = new_esp;
        Ok(())
    }

    /// Reads a 32-bit value from guest memory at `esp` and increments `esp` by 4.
    #[inline]
    pub fn pop32(&mut self, mem: &GuestMemory) -> Result<u32, MemFault> {
        let val = mem.read_u32(self.esp)?;
        self.esp = self.esp.wrapping_add(4);
        Ok(val)
    }

    // --- `FS:` TIB segment helpers ---

    #[inline]
    pub fn read_fs_u8(&self, mem: &GuestMemory, offset: u32) -> Result<u8, MemFault> {
        mem.read_u8(self.fs_base.wrapping_add(offset))
    }

    #[inline]
    pub fn read_fs_u16(&self, mem: &GuestMemory, offset: u32) -> Result<u16, MemFault> {
        mem.read_u16(self.fs_base.wrapping_add(offset))
    }

    #[inline]
    pub fn read_fs_u32(&self, mem: &GuestMemory, offset: u32) -> Result<u32, MemFault> {
        mem.read_u32(self.fs_base.wrapping_add(offset))
    }

    #[inline]
    pub fn write_fs_u8(&self, mem: &GuestMemory, offset: u32, val: u8) -> Result<(), MemFault> {
        mem.write_u8(self.fs_base.wrapping_add(offset), val)
    }

    #[inline]
    pub fn write_fs_u16(&self, mem: &GuestMemory, offset: u32, val: u16) -> Result<(), MemFault> {
        mem.write_u16(self.fs_base.wrapping_add(offset), val)
    }

    #[inline]
    pub fn write_fs_u32(&self, mem: &GuestMemory, offset: u32, val: u32) -> Result<(), MemFault> {
        mem.write_u32(self.fs_base.wrapping_add(offset), val)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_context_flags_subregs_fpu_and_fs_tib() {
        let mut ctx = CpuContext::new(0x001D_2807, 0x700F_FFF0);
        ctx.eax = 0x1234_5678;
        ctx.set_ah(0xAB);
        assert_eq!(ctx.eax, 0x1234_AB78);

        let res = ctx.sub32(0x8000_0000, 1);
        assert_eq!(res, 0x7FFF_FFFF);
        assert!(ctx.of && !ctx.sf && !ctx.cf);

        ctx.fpu.push(3.5);
        ctx.fpu.push(2.0);
        assert_eq!(ctx.fpu.st(0), 2.0);
        assert_eq!(ctx.fpu.st(1), 3.5);
        assert_eq!(ctx.fpu.pop(), 2.0);
    }

    #[test]
    fn subregister_helpers_preserve_upper_bits() {
        let mut ctx = CpuContext::new(0, 0);
        ctx.eax = 0x1122_3344;
        ctx.set_al(0xAA);
        assert_eq!(ctx.eax, 0x1122_33AA);
        assert_eq!(ctx.al(), 0xAA);
        assert_eq!(ctx.ah(), 0x33);
        ctx.set_ax(0xBEEF);
        assert_eq!(ctx.eax, 0x1122_BEEF);
        assert_eq!(ctx.ax(), 0xBEEF);

        ctx.ecx = 0x2233_4455;
        ctx.set_cl(0x01);
        ctx.set_ch(0x02);
        assert_eq!(ctx.cx(), 0x0201);
        assert_eq!(ctx.cl(), 0x01);
        assert_eq!(ctx.ch(), 0x02);
        assert_eq!(ctx.ecx, 0x2233_0201);
        ctx.set_cx(0xCAFE);
        assert_eq!(ctx.ecx, 0x2233_CAFE);

        ctx.edx = 0x3344_5566;
        ctx.set_dl(0x11);
        ctx.set_dh(0x22);
        assert_eq!(ctx.dx(), 0x2211);
        assert_eq!(ctx.dl(), 0x11);
        assert_eq!(ctx.dh(), 0x22);
        assert_eq!(ctx.edx, 0x3344_2211);
        ctx.set_dx(0xBABE);
        assert_eq!(ctx.edx, 0x3344_BABE);

        ctx.ebx = 0x4455_6677;
        ctx.set_bl(0xFE);
        ctx.set_bh(0xDC);
        assert_eq!(ctx.bx(), 0xDCFE);
        assert_eq!(ctx.bl(), 0xFE);
        assert_eq!(ctx.bh(), 0xDC);
        assert_eq!(ctx.ebx, 0x4455_DCFE);
        ctx.set_bx(0x1234);
        assert_eq!(ctx.ebx, 0x4455_1234);

        ctx.esp = 0x700F_0000;
        ctx.set_sp(0xFFF0);
        assert_eq!(ctx.esp, 0x700F_FFF0);
        assert_eq!(ctx.sp(), 0xFFF0);

        ctx.ebp = 0x1234_0000;
        ctx.set_bp(0x5678);
        assert_eq!(ctx.ebp, 0x1234_5678);
        assert_eq!(ctx.bp(), 0x5678);

        ctx.esi = 0xAABB_0000;
        ctx.set_si(0xCCDD);
        assert_eq!(ctx.esi, 0xAABB_CCDD);
        assert_eq!(ctx.si(), 0xCCDD);

        ctx.edi = 0xDEAD_0000;
        ctx.set_di(0xBEEF);
        assert_eq!(ctx.edi, 0xDEAD_BEEF);
        assert_eq!(ctx.di(), 0xBEEF);
    }

    #[test]
    fn eflags_pack_and_unpack_roundtrip() {
        let mut ctx = CpuContext::new(0, 0);
        // Bit 1 is always set even when all flags are false.
        assert_eq!(ctx.eflags_u32(), EFLAGS_RESERVED_1);

        let all_modeled = EFLAGS_CF
            | EFLAGS_RESERVED_1
            | EFLAGS_PF
            | EFLAGS_AF
            | EFLAGS_ZF
            | EFLAGS_SF
            | EFLAGS_DF
            | EFLAGS_OF;
        ctx.set_eflags_u32(all_modeled);
        assert!(ctx.cf && ctx.pf && ctx.af && ctx.zf && ctx.sf && ctx.df && ctx.of);
        assert_eq!(ctx.eflags_u32(), all_modeled);

        // Clearing bit 1 in input still yields bit 1 set in `eflags_u32()`.
        ctx.set_eflags_u32(0);
        assert!(!ctx.cf && !ctx.pf && !ctx.af && !ctx.zf && !ctx.sf && !ctx.df && !ctx.of);
        assert_eq!(ctx.eflags_u32(), EFLAGS_RESERVED_1);
    }

    #[test]
    fn arithmetic_and_logic_flags() {
        let mut ctx = CpuContext::new(0, 0);

        // add32 signed overflow and auxiliary carry.
        let r = ctx.add32(0x7FFF_FFFF, 1);
        assert_eq!(r, 0x8000_0000);
        assert!(ctx.of && ctx.sf && !ctx.cf && !ctx.zf && ctx.af && ctx.pf);

        // add32 unsigned carry to zero.
        let r = ctx.add32(0xFFFF_FFFF, 1);
        assert_eq!(r, 0);
        assert!(ctx.cf && ctx.zf && !ctx.sf && !ctx.of && ctx.af && ctx.pf);

        // adc32 uses carry-in.
        assert!(ctx.cf);
        let r = ctx.adc32(0xFFFF_FFFF, 0);
        assert_eq!(r, 0);
        assert!(ctx.cf && ctx.zf && !ctx.of);

        let r = ctx.adc32(10, 20);
        assert_eq!(r, 31);
        assert!(!ctx.cf && !ctx.zf && !ctx.sf && !ctx.of);

        // sbb32 with borrow-in.
        ctx.cf = true;
        let r = ctx.sbb32(0, 0xFFFF_FFFF);
        assert_eq!(r, 0);
        assert!(ctx.cf && ctx.zf && !ctx.of && !ctx.sf);

        // sbb32 edge case: a=0, b=0, CF=1 -> 0xFFFF_FFFF, CF=1, SF=1, OF=0.
        ctx.cf = true;
        let r = ctx.sbb32(0, 0);
        assert_eq!(r, 0xFFFF_FFFF);
        assert!(ctx.cf && ctx.sf && !ctx.of && !ctx.zf && ctx.af && ctx.pf);

        // cmp32 sets flags like sub32.
        ctx.cmp32(5, 5);
        assert!(ctx.zf && !ctx.cf && !ctx.sf && !ctx.of);
        ctx.cmp32(3, 5);
        assert!(ctx.cf && ctx.sf && !ctx.zf && !ctx.of);

        // logic32 clears CF/OF and sets PF/ZF/SF.
        ctx.cf = true;
        ctx.of = true;
        let r = ctx.logic32(0);
        assert_eq!(r, 0);
        assert!(!ctx.cf && !ctx.of && ctx.zf && !ctx.sf && ctx.pf);

        let r = ctx.logic32(0x8000_0001);
        assert_eq!(r, 0x8000_0001);
        assert!(!ctx.cf && !ctx.of && !ctx.zf && ctx.sf && !ctx.pf);
    }

    #[test]
    fn fpu_compare_sets_condition_codes() {
        let mut fpu = FpuState::new();
        assert_eq!(fpu.control_word, 0x037F);
        assert_eq!(fpu.status_word, 0);
        assert_eq!(fpu.top, 0);

        // Preserve unrelated status word bits.
        fpu.status_word = 0x0021;

        fpu.compare(5.0, 2.0);
        assert_eq!(fpu.status_word & FPU_CC_MASK, 0);
        assert_eq!(fpu.status_word & !FPU_CC_MASK, 0x0021);

        fpu.compare(1.0, 2.0);
        assert_eq!(fpu.status_word & FPU_CC_MASK, FPU_C0);

        fpu.compare(2.0, 2.0);
        assert_eq!(fpu.status_word & FPU_CC_MASK, FPU_C3);

        fpu.compare(f64::NAN, 1.0);
        assert_eq!(fpu.status_word & FPU_CC_MASK, FPU_C3 | FPU_C2 | FPU_C0);

        fpu.set_st(0, 42.0);
        assert_eq!(fpu.st(0), 42.0);
    }

    #[test]
    fn push32_pop32_and_fault_safety() {
        let mem = GuestMemory::new();
        let mut ctx = CpuContext::new(0x0010_0000, 0x0020_1000);

        ctx.push32(&mem, 0xDEAD_BEEF).unwrap();
        ctx.push32(&mem, 0xCAFE_BABE).unwrap();
        assert_eq!(ctx.esp, 0x0020_0FF8);

        assert_eq!(ctx.pop32(&mem).unwrap(), 0xCAFE_BABE);
        assert_eq!(ctx.pop32(&mem).unwrap(), 0xDEAD_BEEF);
        assert_eq!(ctx.esp, 0x0020_1000);

        // Faulting push/pop must not modify `esp`.
        ctx.esp = 0x0000_0010;
        assert!(matches!(
            ctx.push32(&mem, 1),
            Err(MemFault::UnmappedWrite { va: 0x0000_000C, size: 4 })
        ));
        assert_eq!(ctx.esp, 0x0000_0010);

        assert!(matches!(
            ctx.pop32(&mem),
            Err(MemFault::UnmappedRead { va: 0x0000_0010, size: 4 })
        ));
        assert_eq!(ctx.esp, 0x0000_0010);
    }

    #[test]
    fn fs_tib_read_and_write_helpers() {
        let mem = GuestMemory::new();
        let mut ctx = CpuContext::new(0, 0);
        ctx.fs_base = 0x0030_0000;

        ctx.write_fs_u8(&mem, 0x04, 0x5A).unwrap();
        ctx.write_fs_u16(&mem, 0x08, 0x1234).unwrap();
        ctx.write_fs_u32(&mem, 0x20, 0x89AB_CDEF).unwrap();

        assert_eq!(ctx.read_fs_u8(&mem, 0x04).unwrap(), 0x5A);
        assert_eq!(ctx.read_fs_u16(&mem, 0x08).unwrap(), 0x1234);
        assert_eq!(ctx.read_fs_u32(&mem, 0x20).unwrap(), 0x89AB_CDEF);

        assert_eq!(mem.read_u32(0x0030_0020).unwrap(), 0x89AB_CDEF);
    }
}

//! Symbolic dispatch table for recompiled guest code, native shims, and trap stubs.

use std::collections::HashMap;
use std::sync::Arc;

use crate::abi::{push_args_for_abi, read_ret_addr, return_with_abi};
use crate::cpu::CpuContext;
use crate::memory::GuestMemory;
use crate::symbols::{Abi, DefaultMode, SymbolManifest};
use crate::trap::{ExecTrap, TrapReport};

/// Sentinel return address pushed by [`DispatchTable::call_guest`] so nested
/// guest calls unwind cleanly back to the Rust caller.
pub const SENTINEL_RETURN_VA: u32 = 0x7FFF_FFF0;

/// Base virtual address for monotonically allocated synthetic thunk VAs.
pub const SYNTHETIC_THUNK_BASE: u32 = 0x7F00_0000;

/// Function pointer signature for statically recompiled guest functions.
pub type GuestFn = fn(&mut CpuContext, &GuestMemory, &DispatchTable) -> Result<(), ExecTrap>;

/// Thread-safe closure signature for native Rust shims and trap handlers.
pub type NativeShimFn =
    dyn Fn(&mut CpuContext, &GuestMemory, &DispatchTable) -> Result<(), ExecTrap> + Send + Sync;

#[derive(Clone)]
enum DispatchTarget {
    Recompiled(GuestFn),
    Native(Arc<NativeShimFn>),
}

/// Maps guest virtual addresses and symbolic keys to recompiled functions,
/// native Rust shims, intentional stubs, or throwing trap stubs.
#[derive(Default)]
pub struct DispatchTable {
    by_va: HashMap<u32, DispatchTarget>,
    native_by_key: HashMap<String, Arc<NativeShimFn>>,
    next_thunk_va: u32,
}

impl DispatchTable {
    /// Creates an empty dispatch table starting synthetic thunks at [`SYNTHETIC_THUNK_BASE`].
    pub fn new() -> Self {
        Self {
            by_va: HashMap::new(),
            native_by_key: HashMap::new(),
            next_thunk_va: SYNTHETIC_THUNK_BASE,
        }
    }

    /// Registers a statically recompiled guest function at `va`.
    pub fn register_recompiled(&mut self, va: u32, f: GuestFn) {
        self.by_va.insert(va, DispatchTarget::Recompiled(f));
    }

    /// Registers a native Rust shim under symbolic `key`.
    pub fn register_native_symbol(&mut self, key: impl Into<String>, f: Arc<NativeShimFn>) {
        self.native_by_key.insert(key.into(), f);
    }

    /// Registers a native Rust shim under both symbolic `key` and virtual address `va`.
    pub fn register_native_va(&mut self, va: u32, key: impl Into<String>, f: Arc<NativeShimFn>) {
        self.native_by_key.insert(key.into(), Arc::clone(&f));
        self.by_va.insert(va, DispatchTarget::Native(f));
    }

    /// Binds virtual address `va` to an already-registered native shim symbol `key`.
    /// Returns `true` if `key` was found and bound.
    pub fn bind_va_to_symbol(&mut self, va: u32, key: &str) -> bool {
        if let Some(handler) = self.native_by_key.get(key) {
            self.by_va
                .insert(va, DispatchTarget::Native(Arc::clone(handler)));
            true
        } else {
            false
        }
    }

    /// Registers an intentional stub returning `retval` using `abi` under `key`.
    pub fn register_intentional_stub(&mut self, key: impl Into<String>, abi: Abi, retval: u32) {
        let shim: Arc<NativeShimFn> = Arc::new(move |ctx, mem, _table| {
            return_with_abi(ctx, mem, abi, retval)?;
            Ok(())
        });
        self.native_by_key.insert(key.into(), shim);
    }

    /// Binds all symbols from `manifest` into this table.
    ///
    /// - If a native shim or intentional stub is already registered for `sym.key`,
    ///   it is bound at `sym.va`.
    /// - Otherwise, symbols with `DefaultMode::IntentionalStub` bind to a clean
    ///   no-op returning `0` with `sym.abi` (unless `sym.va` is already bound).
    /// - Symbols with `DefaultMode::TrapStub` (or any unimplemented `NativeRust` /
    ///   `OracleVerify` symbol with no registered handler) bind to a throwing
    ///   trap stub that emits a [`TrapReport`].
    pub fn bind_manifest(&mut self, manifest: &SymbolManifest) {
        for sym in &manifest.symbols {
            if let Some(handler) = self.native_by_key.get(&sym.key) {
                self.by_va
                    .insert(sym.va, DispatchTarget::Native(Arc::clone(handler)));
                continue;
            }

            if self.by_va.contains_key(&sym.va) {
                continue;
            }

            match sym.default_mode {
                DefaultMode::IntentionalStub => {
                    let abi = sym.abi;
                    let shim: Arc<NativeShimFn> = Arc::new(move |ctx, mem, _table| {
                        return_with_abi(ctx, mem, abi, 0)?;
                        Ok(())
                    });
                    self.by_va.insert(sym.va, DispatchTarget::Native(shim));
                }
                DefaultMode::TrapStub | DefaultMode::NativeRust | DefaultMode::OracleVerify => {
                    let key = sym.key.clone();
                    let module = sym.module.clone();
                    let target_va = sym.va;
                    let trap_shim: Arc<NativeShimFn> = Arc::new(move |ctx, mem, _table| {
                        let report = TrapReport::from_context(
                            key.clone(),
                            module.clone(),
                            target_va,
                            ctx,
                            mem,
                            "unimplemented trap stub",
                        );
                        Err(ExecTrap::UnimplementedShim(report))
                    });
                    self.by_va
                        .insert(sym.va, DispatchTarget::Native(trap_shim));
                }
                DefaultMode::Recompiled => {}
            }
        }
    }

    /// Allocates a monotonically increasing, 4-byte-aligned synthetic thunk VA
    /// from [`SYNTHETIC_THUNK_BASE`], binding any pre-registered native handler
    /// for `key` (or a throwing trap stub if none is registered).
    pub fn alloc_synthetic_thunk(&mut self, key: impl Into<String>) -> u32 {
        let key = key.into();
        let va = self.next_thunk_va;
        self.next_thunk_va = self.next_thunk_va.wrapping_add(4);

        if let Some(handler) = self.native_by_key.get(&key) {
            self.by_va
                .insert(va, DispatchTarget::Native(Arc::clone(handler)));
        } else {
            let trap_key = key.clone();
            let trap_shim: Arc<NativeShimFn> = Arc::new(move |ctx, mem, _table| {
                let report = TrapReport::from_context(
                    trap_key.clone(),
                    "synthetic",
                    va,
                    ctx,
                    mem,
                    "unimplemented synthetic thunk",
                );
                Err(ExecTrap::UnimplementedShim(report))
            });
            self.by_va.insert(va, DispatchTarget::Native(trap_shim));
        }

        va
    }

    /// Dispatches a call to `target_va`.
    ///
    /// Returns `Ok(())` cleanly when `target_va == SENTINEL_RETURN_VA`.
    pub fn call(
        &self,
        ctx: &mut CpuContext,
        mem: &GuestMemory,
        target_va: u32,
    ) -> Result<(), ExecTrap> {
        if target_va == SENTINEL_RETURN_VA {
            return Ok(());
        }

        thread_local! {
            static CALL_RING: std::cell::RefCell<std::collections::VecDeque<u32>> =
                std::cell::RefCell::new(std::collections::VecDeque::with_capacity(24));
            static TRACE_DUMPED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        }
        CALL_RING.with(|r| {
            let mut q = r.borrow_mut();
            if q.len() >= 20 {
                q.pop_front();
            }
            q.push_back(target_va);
        });

        let res = match self.by_va.get(&target_va) {
            Some(DispatchTarget::Recompiled(f)) => f(ctx, mem, self),
            Some(DispatchTarget::Native(f)) => f(ctx, mem, self),
            None => {
                let caller_va = read_ret_addr(ctx, mem).unwrap_or(0);
                Err(ExecTrap::UnmappedIndirectCall {
                    target_va,
                    caller_va,
                })
            }
        };
        if let Err(ref trap) = res {
            if !TRACE_DUMPED.with(|d| d.replace(true)) {
                CALL_RING.with(|r| {
                    let q = r.borrow();
                    let list: Vec<String> = q.iter().map(|va| format!("{va:#010X}")).collect();
                    eprintln!("TRAP BACKTRACE ({trap}): recent=[{}]", list.join(" -> "));
                });
            }
        }
        res
    }

    /// Reentrantly calls guest function `target_va` with `args` using `abi`.
    ///
    /// Pushes `args` according to `abi` followed by [`SENTINEL_RETURN_VA`],
    /// invokes [`Self::call`], restores the caller's `eip` (and cleans up
    /// caller-owned stack arguments for [`Abi::Cdecl`]), and returns `ctx.eax`.
    pub fn call_guest(
        &self,
        ctx: &mut CpuContext,
        mem: &GuestMemory,
        abi: Abi,
        target_va: u32,
        args: &[u32],
    ) -> Result<u32, ExecTrap> {
        let saved_eip = ctx.eip;
        push_args_for_abi(ctx, mem, abi, args)?;
        ctx.push32(mem, SENTINEL_RETURN_VA)?;
        ctx.eip = target_va;

        let res = self.call(ctx, mem, target_va);
        if matches!(abi, Abi::Cdecl) && res.is_ok() {
            let cleanup = (args.len() as u32).wrapping_mul(4);
            ctx.esp = ctx.esp.wrapping_add(cleanup);
        }
        ctx.eip = saved_eip;
        res?;
        Ok(ctx.eax)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::abi::read_stack_arg;
    use crate::symbols::SymbolDef;

    #[test]
    fn dispatch_handles_stdcall_cleanup_trap_report_and_reentrant_guest_callback() {
        let mem = GuestMemory::new();
        let mut table = DispatchTable::new();

        // 1. Verify TrapStub returns ExecTrap::UnimplementedShim with decoded stack args,
        //    ASCII string annotation, & caller VA.
        let trap_va = 0x0010_0000;
        let stdcall_va = 0x0010_0100;
        let cdecl_va = 0x0010_0200;
        let guest_add_va = 0x0010_0300;
        let native_caller_va = 0x0010_0400;

        let manifest = SymbolManifest {
            symbols: vec![SymbolDef {
                key: "xboxkrnl::DbgPrint".into(),
                va: trap_va,
                size: 0x10,
                module: "xboxkrnl".into(),
                abi: Abi::Cdecl,
                default_mode: DefaultMode::TrapStub,
            }],
        };
        table.bind_manifest(&manifest);

        let str_va = 0x0020_0000;
        mem.write_bytes(str_va, b"hello burnout\0").unwrap();

        let mut ctx = CpuContext::new(0x0040_0000, 0x0030_0000);
        ctx.eax = 0x11;
        ctx.ecx = 0x22;
        ctx.edx = 0x33;
        ctx.push32(&mem, 1234).unwrap();
        ctx.push32(&mem, str_va).unwrap();
        ctx.push32(&mem, 0x001D_2807).unwrap();

        let err = table.call(&mut ctx, &mem, trap_va).unwrap_err();
        match err {
            ExecTrap::UnimplementedShim(report) => {
                assert_eq!(report.symbol_key, "xboxkrnl::DbgPrint");
                assert_eq!(report.module, "xboxkrnl");
                assert_eq!(report.target_va, trap_va);
                assert_eq!(report.caller_va, 0x001D_2807);
                assert_eq!(report.eax, 0x11);
                assert_eq!(report.ecx, 0x22);
                assert_eq!(report.edx, 0x33);
                assert_eq!(report.stack_args[0], str_va);
                assert_eq!(report.stack_args[1], 1234);
                assert_eq!(
                    report.stack_arg_strings[0].as_deref(),
                    Some("hello burnout")
                );
                assert_eq!(report.stack_arg_strings[1], None);
                assert!(report.format_human().contains("hello burnout"));
            }
            other => panic!("expected UnimplementedShim, got {other:?}"),
        }

        // 2. Verify Stdcall { stack_bytes: 8 } pops return_va + 8 bytes (esp += 12) and sets eax.
        table.register_intentional_stub(
            "test::stdcall_fn",
            Abi::Stdcall { stack_bytes: 8 },
            0xCAFE_BABE,
        );
        let thunk_stdcall = table.alloc_synthetic_thunk("test::stdcall_fn");
        assert_eq!(thunk_stdcall, SYNTHETIC_THUNK_BASE);
        table.register_native_va(
            stdcall_va,
            "test::stdcall_va",
            Arc::new(|ctx, mem, _table| {
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 8 }, 0xCAFE_BABE)?;
                Ok(())
            }),
        );

        let mut ctx2 = CpuContext::new(0, 0x0030_1000);
        ctx2.push32(&mem, 2).unwrap();
        ctx2.push32(&mem, 1).unwrap();
        ctx2.push32(&mem, 0x0050_0000).unwrap();
        let esp_before = ctx2.esp;
        table.call(&mut ctx2, &mem, stdcall_va).unwrap();
        assert_eq!(ctx2.esp, esp_before + 12);
        assert_eq!(ctx2.eip, 0x0050_0000);
        assert_eq!(ctx2.eax, 0xCAFE_BABE);

        // 3. Verify Cdecl pops only return_va (esp += 4).
        table.register_native_va(
            cdecl_va,
            "test::cdecl_va",
            Arc::new(|ctx, mem, _table| {
                return_with_abi(ctx, mem, Abi::Cdecl, 0xDEAD_BEEF)?;
                Ok(())
            }),
        );

        let mut ctx3 = CpuContext::new(0, 0x0030_2000);
        ctx3.push32(&mem, 2).unwrap();
        ctx3.push32(&mem, 1).unwrap();
        ctx3.push32(&mem, 0x0060_0000).unwrap();
        let esp_before_cdecl = ctx3.esp;
        table.call(&mut ctx3, &mem, cdecl_va).unwrap();
        assert_eq!(ctx3.esp, esp_before_cdecl + 4);
        assert_eq!(ctx3.eip, 0x0060_0000);
        assert_eq!(ctx3.eax, 0xDEAD_BEEF);

        // 4. Verify NativeRust calling table.call_guest(..., guest_fn_va, &[40, 2])
        //    runs nested guest calls and stops cleanly at SENTINEL_RETURN_VA returning 42.
        fn guest_add(
            ctx: &mut CpuContext,
            mem: &GuestMemory,
            table: &DispatchTable,
        ) -> Result<(), ExecTrap> {
            let a = read_stack_arg(ctx, mem, 0)?;
            let b = read_stack_arg(ctx, mem, 1)?;
            let sum = a.wrapping_add(b);
            return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 8 }, sum)?;
            let next = ctx.eip;
            table.call(ctx, mem, next)
        }

        table.register_recompiled(guest_add_va, guest_add);
        table.register_native_va(
            native_caller_va,
            "test::native_caller",
            Arc::new(move |ctx, mem, table| {
                let result = table.call_guest(
                    ctx,
                    mem,
                    Abi::Stdcall { stack_bytes: 8 },
                    guest_add_va,
                    &[40, 2],
                )?;
                return_with_abi(ctx, mem, Abi::Cdecl, result)?;
                Ok(())
            }),
        );

        let mut ctx4 = CpuContext::new(0x0070_0000, 0x0030_3000);
        ctx4.push32(&mem, 0x0080_0000).unwrap();
        let esp_before_nested = ctx4.esp;
        table.call(&mut ctx4, &mem, native_caller_va).unwrap();
        assert_eq!(ctx4.eax, 42);
        assert_eq!(ctx4.eip, 0x0080_0000);
        assert_eq!(ctx4.esp, esp_before_nested + 4);
    }
}

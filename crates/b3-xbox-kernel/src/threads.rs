//! Xbox kernel thread, TLS/TIB, recursive critical section, and synchronization shims.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use b3_runtime::{
    Abi, CpuContext, DispatchTable, GuestMemory, PAGE_SIZE, PagePerm, read_stack_arg,
    return_with_abi,
};

use crate::state::{
    KernelObject, NTSTATUS_INVALID_HANDLE, NTSTATUS_INVALID_PARAMETER, NTSTATUS_NO_MEMORY,
    NTSTATUS_SUCCESS, SyncPrimitive, XboxKernelState, align_up,
};

/// Minimum TLS block size allocated per Xbox guest thread (in bytes).
pub const MIN_TLS_SIZE: u32 = 0x90;

/// Size of the emulated KPCR/TIB block at `fs_base`.
const KPCR_SIZE: u32 = 0x100;
/// Size of the emulated KTHREAD block pointed to by `fs:[0x24]`.
const KTHREAD_SIZE: u32 = 0x200;
/// Default stack size used when `PsCreateSystemThreadEx` passes `0`.
const DEFAULT_THREAD_STACK_SIZE: u32 = 64 * 1024;
/// Offset inside our emulated KTHREAD where the guest thread ID is stored.
const KTHREAD_TID_OFFSET: u32 = 0x10;
/// Offset inside our emulated KTHREAD where the TLS data pointer is stored.
const KTHREAD_TLS_OFFSET: u32 = 0x28;

// Wait status codes.
const NTSTATUS_WAIT_0: u32 = 0x0000_0000;
const NTSTATUS_TIMEOUT: u32 = 0x0000_0102;

// EventType values.
const EVENT_TYPE_NOTIFICATION: u32 = 0;

// WaitType values.
const WAIT_TYPE_ALL: u32 = 0;

// RTL_CRITICAL_SECTION guest field offsets.
const CS_OFF_LOCK_COUNT: u32 = 0x04;
const CS_OFF_RECURSION_COUNT: u32 = 0x08;
const CS_OFF_OWNING_THREAD: u32 = 0x0C;

// Kernel export ordinals handled in this module (21 total).
const ORD_KE_CLEAR_EVENT: u16 = 96;
const ORD_KE_DELAY_EXECUTION_THREAD: u16 = 99;
const ORD_KE_RESET_EVENT: u16 = 113;
const ORD_KE_SET_EVENT: u16 = 145;
const ORD_KE_SET_PRIORITY_THREAD: u16 = 148;
const ORD_KE_WAIT_FOR_MULTIPLE_OBJECTS: u16 = 158;
const ORD_KE_WAIT_FOR_SINGLE_OBJECT: u16 = 159;
const ORD_NT_CLEAR_EVENT: u16 = 186;
const ORD_NT_CREATE_EVENT: u16 = 189;
const ORD_NT_CREATE_MUTANT: u16 = 192;
const ORD_NT_CREATE_SEMAPHORE: u16 = 193;
const ORD_NT_RELEASE_MUTANT: u16 = 221;
const ORD_NT_RELEASE_SEMAPHORE: u16 = 222;
const ORD_NT_SET_EVENT: u16 = 225;
const ORD_NT_YIELD_EXECUTION: u16 = 238;
const ORD_PS_CREATE_SYSTEM_THREAD_EX: u16 = 255;
const ORD_PS_TERMINATE_SYSTEM_THREAD: u16 = 258;
const ORD_RTL_ENTER_CRITICAL_SECTION: u16 = 277;
const ORD_RTL_INITIALIZE_CRITICAL_SECTION: u16 = 291;
const ORD_RTL_LEAVE_CRITICAL_SECTION: u16 = 294;
const ORD_RTL_TRY_ENTER_CRITICAL_SECTION: u16 = 306;

/// Fallback thread ID generator for host threads that have no guest KTHREAD/TIB.
static NEXT_FALLBACK_TID: AtomicU32 = AtomicU32::new(0x8000_0001);

thread_local! {
    static FALLBACK_TID: u32 = NEXT_FALLBACK_TID.fetch_add(1, Ordering::Relaxed);
}

#[derive(Default)]
struct CritSecInner {
    owner_tid: u32,
    recursion_count: i32,
}

struct CritSecState {
    inner: Mutex<CritSecInner>,
    cvar: Condvar,
}

impl CritSecState {
    fn new() -> Self {
        Self {
            inner: Mutex::new(CritSecInner::default()),
            cvar: Condvar::new(),
        }
    }
}

#[derive(Default)]
struct CritSecTable {
    entries: Mutex<HashMap<u32, Arc<CritSecState>>>,
}

impl CritSecTable {
    fn init(&self, cs_va: u32) {
        self.entries
            .lock()
            .unwrap()
            .insert(cs_va, Arc::new(CritSecState::new()));
    }

    fn get_or_create(&self, cs_va: u32) -> Arc<CritSecState> {
        let mut guard = self.entries.lock().unwrap();
        guard
            .entry(cs_va)
            .or_insert_with(|| Arc::new(CritSecState::new()))
            .clone()
    }
}

/// Raw-pointer bridge allowing `PsCreateSystemThreadEx` to run a guest start
/// routine on a real `std::thread` sharing the caller's `GuestMemory` and
/// `DispatchTable`.
///
/// # Safety
/// The caller must ensure `GuestMemory` and `DispatchTable` outlive any
/// spawned guest thread (for example by waiting on the returned thread handle
/// via `KeWaitForSingleObject`).
struct ThreadEnvPtrs {
    mem_ptr: usize,
    table_ptr: usize,
}

unsafe impl Send for ThreadEnvPtrs {}

/// Allocates a KPCR/TIB, KTHREAD, and zeroed TLS block (at least `0x90` bytes)
/// in guest RAM, initializes `ctx.fs_base`, writes the standard Xbox TIB fields,
/// zeroes `[tls_index_va]` when non-zero, and returns the KTHREAD guest VA.
pub fn init_guest_thread_tib_and_tls(
    mem: &GuestMemory,
    kernel: &XboxKernelState,
    ctx: &mut CpuContext,
    tls_zero_size: u32,
    tls_index_va: u32,
) -> u32 {
    let tid = kernel.next_tid.fetch_add(1, Ordering::Relaxed);
    init_guest_thread_tib_and_tls_with_tid(mem, kernel, ctx, tls_zero_size, tls_index_va, tid)
}

fn init_guest_thread_tib_and_tls_with_tid(
    mem: &GuestMemory,
    kernel: &XboxKernelState,
    ctx: &mut CpuContext,
    tls_zero_size: u32,
    tls_index_va: u32,
    tid: u32,
) -> u32 {
    let tls_size = align_up(tls_zero_size.max(MIN_TLS_SIZE), 16).unwrap_or(MIN_TLS_SIZE);
    let total_size = KPCR_SIZE
        .saturating_add(KTHREAD_SIZE)
        .saturating_add(tls_size);
    let alloc_size = align_up(total_size, PAGE_SIZE as u32).unwrap_or(PAGE_SIZE as u32);

    let kpcr_va = kernel
        .allocator
        .lock()
        .unwrap()
        .alloc(alloc_size, PAGE_SIZE as u32)
        .expect("guest RAM exhausted while allocating thread TIB/KTHREAD/TLS");

    mem.set_permissions(kpcr_va, alloc_size as usize, PagePerm::READ | PagePerm::WRITE);

    let zero_buf = vec![0u8; alloc_size as usize];
    mem.write_bytes(kpcr_va, &zero_buf)
        .expect("failed to zero-initialize thread TIB/KTHREAD/TLS");

    let kthread_va = kpcr_va.wrapping_add(KPCR_SIZE);
    let tls_data_va = kthread_va.wrapping_add(KTHREAD_SIZE);

    let stack_top = ctx.esp;
    let stack_limit = stack_top.saturating_sub(DEFAULT_THREAD_STACK_SIZE);

    ctx.fs_base = kpcr_va;

    // Populate KPCR/TIB fields.
    mem.write_u32(kpcr_va, 0xFFFF_FFFF)
        .expect("failed to write TIB SEH end");
    mem.write_u32(kpcr_va.wrapping_add(0x04), stack_top)
        .expect("failed to write TIB stack top");
    mem.write_u32(kpcr_va.wrapping_add(0x08), stack_limit)
        .expect("failed to write TIB stack limit");
    mem.write_u32(kpcr_va.wrapping_add(0x20), kpcr_va)
        .expect("failed to write KPCR self pointer");
    mem.write_u32(kpcr_va.wrapping_add(0x24), kthread_va)
        .expect("failed to write KPCR KTHREAD pointer");
    mem.write_u32(kpcr_va.wrapping_add(0x28), kthread_va)
        .expect("failed to write KPCR CurrentThread (KTHREAD) pointer");

    // Record minimal KTHREAD metadata used by synchronization and retail TLS startup shims.
    // Retail Xbox XDK code reads KTHREAD from fs:[0x28] and TlsData from [KTHREAD + 0x28].
    mem.write_u32(kthread_va.wrapping_add(KTHREAD_TID_OFFSET), tid)
        .expect("failed to write KTHREAD tid");
    mem.write_u32(kthread_va.wrapping_add(KTHREAD_TLS_OFFSET), tls_data_va)
        .expect("failed to write KTHREAD TLS pointer");
    mem.write_u32(kthread_va.wrapping_add(0x28), tls_data_va)
        .expect("failed to write KTHREAD+0x28 TlsData pointer");

    if tls_index_va != 0 {
        let _ = mem.write_u32(tls_index_va, 0);
    }

    kthread_va
}

fn current_tid(ctx: &CpuContext, mem: &GuestMemory) -> u32 {
    if ctx.fs_base != 0
        && let Ok(kthread_va) = mem.read_u32(ctx.fs_base.wrapping_add(0x24))
        && kthread_va != 0
        && let Ok(tid) = mem.read_u32(kthread_va.wrapping_add(KTHREAD_TID_OFFSET))
        && tid != 0
    {
        return tid;
    }
    FALLBACK_TID.with(|&tid| tid)
}

fn write_cs_guest_fields(
    mem: &GuestMemory,
    cs_va: u32,
    lock_count: i32,
    recursion_count: i32,
    owning_thread: u32,
) -> Result<(), b3_runtime::MemFault> {
    mem.write_u32(cs_va.wrapping_add(CS_OFF_LOCK_COUNT), lock_count as u32)?;
    mem.write_u32(
        cs_va.wrapping_add(CS_OFF_RECURSION_COUNT),
        recursion_count as u32,
    )?;
    mem.write_u32(cs_va.wrapping_add(CS_OFF_OWNING_THREAD), owning_thread)?;
    Ok(())
}

enum WaitTimeout {
    Infinite,
    Immediate,
    Relative(Duration),
}

fn read_wait_timeout(mem: &GuestMemory, timeout_va: u32) -> Result<WaitTimeout, b3_runtime::MemFault> {
    if timeout_va == 0 {
        return Ok(WaitTimeout::Infinite);
    }
    let raw = mem.read_u64(timeout_va)? as i64;
    if raw == 0 {
        Ok(WaitTimeout::Immediate)
    } else if raw < 0 {
        let nanos = raw.unsigned_abs().saturating_mul(100);
        Ok(WaitTimeout::Relative(Duration::from_nanos(nanos)))
    } else {
        Ok(WaitTimeout::Immediate)
    }
}

fn is_signaled(obj: &KernelObject, tid: u32) -> bool {
    match obj {
        KernelObject::Event { signaled, .. } => *signaled,
        KernelObject::Mutant { owner_tid, .. } => {
            owner_tid.is_none() || *owner_tid == Some(tid)
        }
        KernelObject::Semaphore { count, .. } => *count > 0,
        KernelObject::Thread { done, .. } => *done,
        KernelObject::File { .. } => true,
    }
}

fn try_acquire(obj: &mut KernelObject, tid: u32) -> bool {
    match obj {
        KernelObject::Event {
            signaled,
            manual_reset,
        } => {
            if *signaled {
                if !*manual_reset {
                    *signaled = false;
                }
                true
            } else {
                false
            }
        }
        KernelObject::Mutant { owner_tid, count } => {
            if owner_tid.is_none() || *owner_tid == Some(tid) {
                *owner_tid = Some(tid);
                *count = count.saturating_add(1);
                true
            } else {
                false
            }
        }
        KernelObject::Semaphore { count, .. } => {
            if *count > 0 {
                *count -= 1;
                true
            } else {
                false
            }
        }
        KernelObject::Thread { done, .. } => *done,
        KernelObject::File { .. } => true,
    }
}

fn wait_single_primitive(prim: &Arc<SyncPrimitive>, tid: u32, timeout: WaitTimeout) -> u32 {
    let deadline = match timeout {
        WaitTimeout::Relative(dur) => Some(Instant::now() + dur),
        _ => None,
    };

    let mut guard = prim.state.lock().unwrap();
    loop {
        if try_acquire(&mut guard, tid) {
            return NTSTATUS_WAIT_0;
        }
        match timeout {
            WaitTimeout::Immediate => return NTSTATUS_TIMEOUT,
            WaitTimeout::Infinite => {
                guard = prim.cvar.wait(guard).unwrap();
            }
            WaitTimeout::Relative(_) => {
                let target = deadline.unwrap();
                let now = Instant::now();
                if now >= target {
                    return NTSTATUS_TIMEOUT;
                }
                let (next_guard, _res) = prim
                    .cvar
                    .wait_timeout(guard, target.saturating_duration_since(now))
                    .unwrap();
                guard = next_guard;
            }
        }
    }
}

fn mark_thread_done(kernel: &XboxKernelState, tid: u32, exit_code: u32) {
    let prim = {
        let handles = kernel.handles.lock().unwrap();
        handles.values().find_map(|p| {
            let guard = p.state.lock().unwrap();
            if matches!(*guard, KernelObject::Thread { tid: t, .. } if t == tid) {
                Some(Arc::clone(p))
            } else {
                None
            }
        })
    };

    if let Some(p) = prim {
        let mut guard = p.state.lock().unwrap();
        if let KernelObject::Thread {
            exit_code: ec,
            done,
            ..
        } = &mut *guard
        {
            *ec = exit_code;
            *done = true;
        }
        p.cvar.notify_all();
    }
}

/// Registers all 21 Xbox kernel thread, critical section, and synchronization
/// ordinal handlers into `table`.
pub fn register(table: &mut DispatchTable, kernel: Arc<XboxKernelState>) {
    let crit_secs = Arc::new(CritSecTable::default());

    // PsCreateSystemThreadEx (255): stdcall(10) = 40 bytes
    // (ThreadHandle, ThreadExtensionSize, KernelStackSize, TlsDataSize, ThreadId,
    //  StartContext1, StartContext2, Suspended, DebugStack, StartRoutine)
    {
        let k = Arc::clone(&kernel);
        table.register_native_symbol(
            format!("xboxkrnl::ordinal_{ORD_PS_CREATE_SYSTEM_THREAD_EX}"),
            Arc::new(move |ctx, mem, table| {
                let thread_handle_ptr = read_stack_arg(ctx, mem, 0)?;
                let kernel_stack_size = read_stack_arg(ctx, mem, 2)?;
                let tls_data_size = read_stack_arg(ctx, mem, 3)?;
                let thread_id_ptr = read_stack_arg(ctx, mem, 4)?;
                let start_ctx1 = read_stack_arg(ctx, mem, 5)?;
                let start_ctx2 = read_stack_arg(ctx, mem, 6)?;
                let start_routine = read_stack_arg(ctx, mem, 9)?;

                if thread_handle_ptr == 0 || start_routine == 0 {
                    return_with_abi(
                        ctx,
                        mem,
                        Abi::Stdcall { stack_bytes: 40 },
                        NTSTATUS_INVALID_PARAMETER,
                    )?;
                    return Ok(());
                }

                let stack_size = align_up(
                    kernel_stack_size.max(DEFAULT_THREAD_STACK_SIZE),
                    PAGE_SIZE as u32,
                )
                .unwrap_or(DEFAULT_THREAD_STACK_SIZE);
                let Some(stack_base) = k
                    .allocator
                    .lock()
                    .unwrap()
                    .alloc(stack_size, PAGE_SIZE as u32)
                else {
                    return_with_abi(
                        ctx,
                        mem,
                        Abi::Stdcall { stack_bytes: 40 },
                        NTSTATUS_NO_MEMORY,
                    )?;
                    return Ok(());
                };
                mem.set_permissions(
                    stack_base,
                    stack_size as usize,
                    PagePerm::READ | PagePerm::WRITE,
                );
                let stack_top = stack_base.wrapping_add(stack_size);

                let tid = k.next_tid.fetch_add(1, Ordering::Relaxed);
                let handle = k.insert_handle(KernelObject::Thread {
                    tid,
                    exit_code: 0,
                    done: false,
                });
                let prim = k
                    .get_handle(handle)
                    .expect("newly inserted thread handle must exist");

                let mut child_ctx = CpuContext::new(start_routine, stack_top);
                let effective_tls = if tls_data_size != 0 {
                    tls_data_size
                } else {
                    k.tls_zero_size.load(Ordering::Relaxed)
                };
                let tls_index_va = k.tls_index_va.load(Ordering::Relaxed);
                init_guest_thread_tib_and_tls_with_tid(
                    mem,
                    &k,
                    &mut child_ctx,
                    effective_tls,
                    tls_index_va,
                    tid,
                );

                mem.write_u32(thread_handle_ptr, handle)?;
                if thread_id_ptr != 0 {
                    mem.write_u32(thread_id_ptr, tid)?;
                }

                let env = ThreadEnvPtrs {
                    mem_ptr: mem as *const GuestMemory as usize,
                    table_ptr: table as *const DispatchTable as usize,
                };
                let k_thread = Arc::clone(&k);
                let jh = thread::spawn(move || {
                    let env = env;
                    // SAFETY: GuestMemory and DispatchTable outlive spawned guest threads
                    // coordinated via thread handle waits / join_spawned_threads.
                    let mem_ref = unsafe { &*(env.mem_ptr as *const GuestMemory) };
                    let table_ref = unsafe { &*(env.table_ptr as *const DispatchTable) };
                    let res = table_ref.call_guest(
                        &mut child_ctx,
                        mem_ref,
                        Abi::Stdcall { stack_bytes: 8 },
                        start_routine,
                        &[start_ctx1, start_ctx2],
                    );
                    let code = match res {
                        Ok(ret) => ret,
                        Err(trap) => {
                            eprintln!(
                                "THREAD TRAP (start={start_routine:#010X}, ctx1={start_ctx1:#010X}): {trap}"
                            );
                            let mut slot = k_thread.last_thread_trap.lock().unwrap();
                            if slot.is_none() {
                                *slot = Some(trap);
                            }
                            child_ctx.eax
                        }
                    };
                    let mut guard = prim.state.lock().unwrap();
                    if let KernelObject::Thread {
                        exit_code, done, ..
                    } = &mut *guard
                    {
                        *exit_code = code;
                        *done = true;
                    }
                    prim.cvar.notify_all();
                });
                k.spawned_threads.lock().unwrap().push(jh);

                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 40 }, NTSTATUS_SUCCESS)?;
                Ok(())
            }),
        );
    }

    // PsTerminateSystemThread (258): stdcall(1) = 4 bytes
    {
        let k = Arc::clone(&kernel);
        table.register_native_symbol(
            format!("xboxkrnl::ordinal_{ORD_PS_TERMINATE_SYSTEM_THREAD}"),
            Arc::new(move |ctx, mem, _table| {
                let exit_status = read_stack_arg(ctx, mem, 0)?;
                let tid = current_tid(ctx, mem);
                mark_thread_done(&k, tid, exit_status);
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 4 }, exit_status)?;
                Ok(())
            }),
        );
    }

    // KeSetPriorityThread (148): stdcall(2) = 8 bytes
    table.register_native_symbol(
        format!("xboxkrnl::ordinal_{ORD_KE_SET_PRIORITY_THREAD}"),
        Arc::new(move |ctx, mem, _table| {
            return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 8 }, 8)?;
            Ok(())
        }),
    );

    // RtlInitializeCriticalSection (291): stdcall(1) = 4 bytes
    {
        let cs_table = Arc::clone(&crit_secs);
        table.register_native_symbol(
            format!("xboxkrnl::ordinal_{ORD_RTL_INITIALIZE_CRITICAL_SECTION}"),
            Arc::new(move |ctx, mem, _table| {
                let cs_va = read_stack_arg(ctx, mem, 0)?;
                if cs_va != 0 {
                    cs_table.init(cs_va);
                    write_cs_guest_fields(mem, cs_va, -1, 0, 0)?;
                }
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 4 }, 0)?;
                Ok(())
            }),
        );
    }

    // RtlEnterCriticalSection (277): stdcall(1) = 4 bytes
    {
        let cs_table = Arc::clone(&crit_secs);
        table.register_native_symbol(
            format!("xboxkrnl::ordinal_{ORD_RTL_ENTER_CRITICAL_SECTION}"),
            Arc::new(move |ctx, mem, _table| {
                let cs_va = read_stack_arg(ctx, mem, 0)?;
                if cs_va != 0 {
                    let tid = current_tid(ctx, mem);
                    let state = cs_table.get_or_create(cs_va);
                    let rec = {
                        let mut guard = state.inner.lock().unwrap();
                        while guard.owner_tid != 0 && guard.owner_tid != tid {
                            guard = state.cvar.wait(guard).unwrap();
                        }
                        guard.owner_tid = tid;
                        guard.recursion_count += 1;
                        guard.recursion_count
                    };
                    write_cs_guest_fields(mem, cs_va, rec - 1, rec, tid)?;
                }
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 4 }, 0)?;
                Ok(())
            }),
        );
    }

    // RtlLeaveCriticalSection (294): stdcall(1) = 4 bytes
    {
        let cs_table = Arc::clone(&crit_secs);
        table.register_native_symbol(
            format!("xboxkrnl::ordinal_{ORD_RTL_LEAVE_CRITICAL_SECTION}"),
            Arc::new(move |ctx, mem, _table| {
                let cs_va = read_stack_arg(ctx, mem, 0)?;
                if cs_va != 0 {
                    let tid = current_tid(ctx, mem);
                    let state = cs_table.get_or_create(cs_va);
                    let update = {
                        let mut guard = state.inner.lock().unwrap();
                        if guard.owner_tid == tid && guard.recursion_count > 0 {
                            guard.recursion_count -= 1;
                            if guard.recursion_count == 0 {
                                guard.owner_tid = 0;
                                Some((-1, 0, 0, true))
                            } else {
                                Some((
                                    guard.recursion_count - 1,
                                    guard.recursion_count,
                                    tid,
                                    false,
                                ))
                            }
                        } else {
                            None
                        }
                    };
                    if let Some((lock_cnt, rec_cnt, owner, notify)) = update {
                        write_cs_guest_fields(mem, cs_va, lock_cnt, rec_cnt, owner)?;
                        if notify {
                            state.cvar.notify_one();
                        }
                    }
                }
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 4 }, 0)?;
                Ok(())
            }),
        );
    }

    // RtlTryEnterCriticalSection (306): stdcall(1) = 4 bytes
    {
        let cs_table = Arc::clone(&crit_secs);
        table.register_native_symbol(
            format!("xboxkrnl::ordinal_{ORD_RTL_TRY_ENTER_CRITICAL_SECTION}"),
            Arc::new(move |ctx, mem, _table| {
                let cs_va = read_stack_arg(ctx, mem, 0)?;
                let acquired = if cs_va != 0 {
                    let tid = current_tid(ctx, mem);
                    let state = cs_table.get_or_create(cs_va);
                    let rec_opt = {
                        let mut guard = state.inner.lock().unwrap();
                        if guard.owner_tid == 0 || guard.owner_tid == tid {
                            guard.owner_tid = tid;
                            guard.recursion_count += 1;
                            Some(guard.recursion_count)
                        } else {
                            None
                        }
                    };
                    if let Some(rec) = rec_opt {
                        write_cs_guest_fields(mem, cs_va, rec - 1, rec, tid)?;
                        1
                    } else {
                        0
                    }
                } else {
                    0
                };
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 4 }, acquired)?;
                Ok(())
            }),
        );
    }

    // NtCreateEvent (189): stdcall(4) = 16 bytes
    {
        let k = Arc::clone(&kernel);
        table.register_native_symbol(
            format!("xboxkrnl::ordinal_{ORD_NT_CREATE_EVENT}"),
            Arc::new(move |ctx, mem, _table| {
                let handle_ptr = read_stack_arg(ctx, mem, 0)?;
                let event_type = read_stack_arg(ctx, mem, 2)?;
                let initial_state = read_stack_arg(ctx, mem, 3)?;
                let status = if handle_ptr == 0 {
                    NTSTATUS_INVALID_PARAMETER
                } else {
                    let handle = k.insert_handle(KernelObject::Event {
                        signaled: initial_state != 0,
                        manual_reset: event_type == EVENT_TYPE_NOTIFICATION,
                    });
                    mem.write_u32(handle_ptr, handle)?;
                    NTSTATUS_SUCCESS
                };
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 16 }, status)?;
                Ok(())
            }),
        );
    }

    // KeSetEvent (145): stdcall(3) = 12 bytes
    {
        let k = Arc::clone(&kernel);
        table.register_native_symbol(
            format!("xboxkrnl::ordinal_{ORD_KE_SET_EVENT}"),
            Arc::new(move |ctx, mem, _table| {
                let event_handle = read_stack_arg(ctx, mem, 0)?;
                let prev = if let Some(prim) = k.get_handle(event_handle) {
                    let mut guard = prim.state.lock().unwrap();
                    if let KernelObject::Event {
                        signaled,
                        manual_reset,
                    } = &mut *guard
                    {
                        let old = if *signaled { 1 } else { 0 };
                        *signaled = true;
                        if *manual_reset {
                            prim.cvar.notify_all();
                        } else {
                            prim.cvar.notify_one();
                        }
                        old
                    } else {
                        0
                    }
                } else {
                    0
                };
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 12 }, prev)?;
                Ok(())
            }),
        );
    }

    // KeResetEvent (113): stdcall(1) = 4 bytes
    {
        let k = Arc::clone(&kernel);
        table.register_native_symbol(
            format!("xboxkrnl::ordinal_{ORD_KE_RESET_EVENT}"),
            Arc::new(move |ctx, mem, _table| {
                let event_handle = read_stack_arg(ctx, mem, 0)?;
                let prev = if let Some(prim) = k.get_handle(event_handle) {
                    let mut guard = prim.state.lock().unwrap();
                    if let KernelObject::Event { signaled, .. } = &mut *guard {
                        let old = if *signaled { 1 } else { 0 };
                        *signaled = false;
                        old
                    } else {
                        0
                    }
                } else {
                    0
                };
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 4 }, prev)?;
                Ok(())
            }),
        );
    }

    // KeClearEvent (96): stdcall(1) = 4 bytes
    {
        let k = Arc::clone(&kernel);
        table.register_native_symbol(
            format!("xboxkrnl::ordinal_{ORD_KE_CLEAR_EVENT}"),
            Arc::new(move |ctx, mem, _table| {
                let event_handle = read_stack_arg(ctx, mem, 0)?;
                if let Some(prim) = k.get_handle(event_handle) {
                    let mut guard = prim.state.lock().unwrap();
                    if let KernelObject::Event { signaled, .. } = &mut *guard {
                        *signaled = false;
                    }
                }
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 4 }, 0)?;
                Ok(())
            }),
        );
    }

    // NtSetEvent (225): stdcall(2) = 8 bytes
    {
        let k = Arc::clone(&kernel);
        table.register_native_symbol(
            format!("xboxkrnl::ordinal_{ORD_NT_SET_EVENT}"),
            Arc::new(move |ctx, mem, _table| {
                let event_handle = read_stack_arg(ctx, mem, 0)?;
                let prev_ptr = read_stack_arg(ctx, mem, 1)?;
                let status = if let Some(prim) = k.get_handle(event_handle) {
                    let mut guard = prim.state.lock().unwrap();
                    if let KernelObject::Event {
                        signaled,
                        manual_reset,
                    } = &mut *guard
                    {
                        let old = if *signaled { 1u32 } else { 0u32 };
                        *signaled = true;
                        if *manual_reset {
                            prim.cvar.notify_all();
                        } else {
                            prim.cvar.notify_one();
                        }
                        if prev_ptr != 0 {
                            mem.write_u32(prev_ptr, old)?;
                        }
                        NTSTATUS_SUCCESS
                    } else {
                        NTSTATUS_INVALID_HANDLE
                    }
                } else {
                    NTSTATUS_INVALID_HANDLE
                };
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 8 }, status)?;
                Ok(())
            }),
        );
    }

    // NtClearEvent (185): stdcall(1) = 4 bytes
    {
        let k = Arc::clone(&kernel);
        table.register_native_symbol(
            format!("xboxkrnl::ordinal_{ORD_NT_CLEAR_EVENT}"),
            Arc::new(move |ctx, mem, _table| {
                let event_handle = read_stack_arg(ctx, mem, 0)?;
                let status = if let Some(prim) = k.get_handle(event_handle) {
                    let mut guard = prim.state.lock().unwrap();
                    if let KernelObject::Event { signaled, .. } = &mut *guard {
                        *signaled = false;
                        NTSTATUS_SUCCESS
                    } else {
                        NTSTATUS_INVALID_HANDLE
                    }
                } else {
                    NTSTATUS_INVALID_HANDLE
                };
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 4 }, status)?;
                Ok(())
            }),
        );
    }

    // NtCreateMutant (192): stdcall(3) = 12 bytes
    {
        let k = Arc::clone(&kernel);
        table.register_native_symbol(
            format!("xboxkrnl::ordinal_{ORD_NT_CREATE_MUTANT}"),
            Arc::new(move |ctx, mem, _table| {
                let handle_ptr = read_stack_arg(ctx, mem, 0)?;
                let initial_owner = read_stack_arg(ctx, mem, 2)?;
                let status = if handle_ptr == 0 {
                    NTSTATUS_INVALID_PARAMETER
                } else {
                    let (owner_tid, count) = if initial_owner != 0 {
                        (Some(current_tid(ctx, mem)), 1)
                    } else {
                        (None, 0)
                    };
                    let handle = k.insert_handle(KernelObject::Mutant { owner_tid, count });
                    mem.write_u32(handle_ptr, handle)?;
                    NTSTATUS_SUCCESS
                };
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 12 }, status)?;
                Ok(())
            }),
        );
    }

    // NtReleaseMutant (221): stdcall(2) = 8 bytes
    {
        let k = Arc::clone(&kernel);
        table.register_native_symbol(
            format!("xboxkrnl::ordinal_{ORD_NT_RELEASE_MUTANT}"),
            Arc::new(move |ctx, mem, _table| {
                let handle = read_stack_arg(ctx, mem, 0)?;
                let prev_ptr = read_stack_arg(ctx, mem, 1)?;
                let status = if let Some(prim) = k.get_handle(handle) {
                    let mut guard = prim.state.lock().unwrap();
                    if let KernelObject::Mutant { owner_tid, count } = &mut *guard {
                        let old = *count;
                        if *count > 0 {
                            *count -= 1;
                            if *count == 0 {
                                *owner_tid = None;
                                prim.cvar.notify_one();
                            }
                        }
                        if prev_ptr != 0 {
                            mem.write_u32(prev_ptr, old)?;
                        }
                        NTSTATUS_SUCCESS
                    } else {
                        NTSTATUS_INVALID_HANDLE
                    }
                } else {
                    NTSTATUS_INVALID_HANDLE
                };
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 8 }, status)?;
                Ok(())
            }),
        );
    }

    // NtCreateSemaphore (193): stdcall(4) = 16 bytes
    {
        let k = Arc::clone(&kernel);
        table.register_native_symbol(
            format!("xboxkrnl::ordinal_{ORD_NT_CREATE_SEMAPHORE}"),
            Arc::new(move |ctx, mem, _table| {
                let handle_ptr = read_stack_arg(ctx, mem, 0)?;
                let initial_count = read_stack_arg(ctx, mem, 2)? as i32;
                let max_count = read_stack_arg(ctx, mem, 3)? as i32;
                let status = if handle_ptr == 0
                    || max_count <= 0
                    || initial_count < 0
                    || initial_count > max_count
                {
                    NTSTATUS_INVALID_PARAMETER
                } else {
                    let handle = k.insert_handle(KernelObject::Semaphore {
                        count: initial_count,
                        max_count,
                    });
                    mem.write_u32(handle_ptr, handle)?;
                    NTSTATUS_SUCCESS
                };
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 16 }, status)?;
                Ok(())
            }),
        );
    }

    // NtReleaseSemaphore (222): stdcall(3) = 12 bytes
    {
        let k = Arc::clone(&kernel);
        table.register_native_symbol(
            format!("xboxkrnl::ordinal_{ORD_NT_RELEASE_SEMAPHORE}"),
            Arc::new(move |ctx, mem, _table| {
                let handle = read_stack_arg(ctx, mem, 0)?;
                let release_count = read_stack_arg(ctx, mem, 1)? as i32;
                let prev_ptr = read_stack_arg(ctx, mem, 2)?;
                let status = if release_count <= 0 {
                    NTSTATUS_INVALID_PARAMETER
                } else if let Some(prim) = k.get_handle(handle) {
                    let mut guard = prim.state.lock().unwrap();
                    if let KernelObject::Semaphore { count, max_count } = &mut *guard {
                        let old = *count;
                        *count = count.saturating_add(release_count).min(*max_count);
                        prim.cvar.notify_all();
                        if prev_ptr != 0 {
                            mem.write_u32(prev_ptr, old as u32)?;
                        }
                        NTSTATUS_SUCCESS
                    } else {
                        NTSTATUS_INVALID_HANDLE
                    }
                } else {
                    NTSTATUS_INVALID_HANDLE
                };
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 12 }, status)?;
                Ok(())
            }),
        );
    }

    // KeWaitForSingleObject (159): stdcall(5) = 20 bytes
    {
        let k = Arc::clone(&kernel);
        table.register_native_symbol(
            format!("xboxkrnl::ordinal_{ORD_KE_WAIT_FOR_SINGLE_OBJECT}"),
            Arc::new(move |ctx, mem, _table| {
                let handle = read_stack_arg(ctx, mem, 0)?;
                let timeout_va = read_stack_arg(ctx, mem, 4)?;
                let timeout = read_wait_timeout(mem, timeout_va)?;
                let status = if let Some(prim) = k.get_handle(handle) {
                    let tid = current_tid(ctx, mem);
                    wait_single_primitive(&prim, tid, timeout)
                } else {
                    NTSTATUS_INVALID_HANDLE
                };
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 20 }, status)?;
                Ok(())
            }),
        );
    }

    // NtWaitForSingleObject (233): stdcall(3) = 12 bytes
    // (HANDLE Handle, BOOLEAN Alertable, PLARGE_INTEGER Timeout)
    {
        let k = Arc::clone(&kernel);
        table.register_native_symbol(
            "xboxkrnl::ordinal_233",
            Arc::new(move |ctx, mem, _table| {
                let handle = read_stack_arg(ctx, mem, 0)?;
                let timeout_va = read_stack_arg(ctx, mem, 2)?;
                let timeout = read_wait_timeout(mem, timeout_va)?;
                let status = if let Some(prim) = k.get_handle(handle) {
                    let tid = current_tid(ctx, mem);
                    wait_single_primitive(&prim, tid, timeout)
                } else {
                    NTSTATUS_INVALID_HANDLE
                };
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 12 }, status)?;
                Ok(())
            }),
        );
    }

    // NtWaitForSingleObjectEx (234): stdcall(4) = 16 bytes
    // (HANDLE Handle, KPROCESSOR_MODE WaitMode, BOOLEAN Alertable, PLARGE_INTEGER Timeout)
    {
        let k = Arc::clone(&kernel);
        table.register_native_symbol(
            "xboxkrnl::ordinal_234",
            Arc::new(move |ctx, mem, _table| {
                let handle = read_stack_arg(ctx, mem, 0)?;
                let timeout_va = read_stack_arg(ctx, mem, 3)?;
                let timeout = read_wait_timeout(mem, timeout_va)?;
                let status = if let Some(prim) = k.get_handle(handle) {
                    let tid = current_tid(ctx, mem);
                    wait_single_primitive(&prim, tid, timeout)
                } else {
                    NTSTATUS_INVALID_HANDLE
                };
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 16 }, status)?;
                Ok(())
            }),
        );
    }

    // KeWaitForMultipleObjects (158): stdcall(8) = 32 bytes
    {
        let k = Arc::clone(&kernel);
        table.register_native_symbol(
            format!("xboxkrnl::ordinal_{ORD_KE_WAIT_FOR_MULTIPLE_OBJECTS}"),
            Arc::new(move |ctx, mem, _table| {
                let count = read_stack_arg(ctx, mem, 0)?;
                let objects_ptr = read_stack_arg(ctx, mem, 1)?;
                let wait_type = read_stack_arg(ctx, mem, 2)?;
                let timeout_va = read_stack_arg(ctx, mem, 6)?;

                if count == 0 || objects_ptr == 0 {
                    return_with_abi(
                        ctx,
                        mem,
                        Abi::Stdcall { stack_bytes: 32 },
                        NTSTATUS_INVALID_PARAMETER,
                    )?;
                    return Ok(());
                }

                let timeout = read_wait_timeout(mem, timeout_va)?;
                let mut prims = Vec::with_capacity(count as usize);
                for idx in 0..count {
                    let handle = mem.read_u32(objects_ptr.wrapping_add(idx.wrapping_mul(4)))?;
                    let Some(prim) = k.get_handle(handle) else {
                        return_with_abi(
                            ctx,
                            mem,
                            Abi::Stdcall { stack_bytes: 32 },
                            NTSTATUS_INVALID_HANDLE,
                        )?;
                        return Ok(());
                    };
                    prims.push(prim);
                }

                let tid = current_tid(ctx, mem);
                let deadline = match timeout {
                    WaitTimeout::Relative(dur) => Some(Instant::now() + dur),
                    _ => None,
                };

                let status = loop {
                    if wait_type == WAIT_TYPE_ALL {
                        let all_ready = prims.iter().all(|p| {
                            let guard = p.state.lock().unwrap();
                            is_signaled(&guard, tid)
                        });
                        if all_ready {
                            for p in &prims {
                                let mut guard = p.state.lock().unwrap();
                                try_acquire(&mut guard, tid);
                            }
                            break NTSTATUS_WAIT_0;
                        }
                    } else if let Some((idx, _)) = prims.iter().enumerate().find(|(_, p)| {
                        let mut guard = p.state.lock().unwrap();
                        try_acquire(&mut guard, tid)
                    }) {
                        break NTSTATUS_WAIT_0 + idx as u32;
                    }

                    match timeout {
                        WaitTimeout::Immediate => break NTSTATUS_TIMEOUT,
                        WaitTimeout::Infinite => thread::sleep(Duration::from_millis(1)),
                        WaitTimeout::Relative(_) => {
                            if Instant::now() >= deadline.unwrap() {
                                break NTSTATUS_TIMEOUT;
                            }
                            thread::sleep(Duration::from_millis(1));
                        }
                    }
                };

                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 32 }, status)?;
                Ok(())
            }),
        );
    }

    // KeDelayExecutionThread (99): stdcall(3) = 12 bytes
    table.register_native_symbol(
        format!("xboxkrnl::ordinal_{ORD_KE_DELAY_EXECUTION_THREAD}"),
        Arc::new(move |ctx, mem, _table| {
            let interval_va = read_stack_arg(ctx, mem, 2)?;
            if interval_va != 0 {
                let raw = mem.read_u64(interval_va)? as i64;
                if raw < 0 {
                    let nanos = raw.unsigned_abs().saturating_mul(100);
                    thread::sleep(Duration::from_nanos(nanos));
                }
            }
            return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 12 }, NTSTATUS_SUCCESS)?;
            Ok(())
        }),
    );

    // NtYieldExecution (238): stdcall(0) = 0 bytes
    table.register_native_symbol(
        format!("xboxkrnl::ordinal_{ORD_NT_YIELD_EXECUTION}"),
        Arc::new(move |ctx, mem, _table| {
            thread::yield_now();
            return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 0 }, NTSTATUS_SUCCESS)?;
            Ok(())
        }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use b3_runtime::{ExecTrap, PagePerm};
    use b3_xiso::VirtualFileSystem;

    #[test]
    fn recursive_critical_section_and_system_thread_tls_work_across_threads() {
        let mem = GuestMemory::new();
        let vfs = Arc::new(VirtualFileSystem::new());
        let kernel = Arc::new(XboxKernelState::new(vfs));
        kernel.tls_zero_size.store(0xB0, Ordering::Relaxed);

        let mut dispatch = DispatchTable::new();
        register(&mut dispatch, Arc::clone(&kernel));

        let thunk_init_cs = dispatch.alloc_synthetic_thunk("xboxkrnl::ordinal_291");
        let thunk_enter_cs = dispatch.alloc_synthetic_thunk("xboxkrnl::ordinal_277");
        let thunk_leave_cs = dispatch.alloc_synthetic_thunk("xboxkrnl::ordinal_294");
        let thunk_try_enter_cs = dispatch.alloc_synthetic_thunk("xboxkrnl::ordinal_306");
        let thunk_create_thread = dispatch.alloc_synthetic_thunk("xboxkrnl::ordinal_255");
        let thunk_wait_single = dispatch.alloc_synthetic_thunk("xboxkrnl::ordinal_159");
        let thunk_create_event = dispatch.alloc_synthetic_thunk("xboxkrnl::ordinal_189");
        let thunk_set_event = dispatch.alloc_synthetic_thunk("xboxkrnl::ordinal_145");

        // Allocate scratch region for CS, handles, TLS index, and main thread stack.
        let scratch = 0x0080_0000;
        let stack_top = 0x0090_0000;
        mem.set_permissions(scratch, 0x2000, PagePerm::READ | PagePerm::WRITE);
        mem.set_permissions(stack_top - 0x10000, 0x10000, PagePerm::READ | PagePerm::WRITE);

        let tls_index_va = scratch;
        mem.write_u32(tls_index_va, 0xDEAD_BEEF).unwrap();
        kernel.tls_index_va.store(tls_index_va, Ordering::Relaxed);

        let mut main_ctx = CpuContext::new(0, stack_top);
        let main_kthread = init_guest_thread_tib_and_tls(
            &mem,
            &kernel,
            &mut main_ctx,
            0x90,
            tls_index_va,
        );
        assert_ne!(main_ctx.fs_base, 0);
        assert_eq!(mem.read_u32(main_ctx.fs_base).unwrap(), 0xFFFF_FFFF);
        assert_eq!(mem.read_u32(main_ctx.fs_base + 0x04).unwrap(), stack_top);
        assert_eq!(
            mem.read_u32(main_ctx.fs_base + 0x08).unwrap(),
            stack_top - DEFAULT_THREAD_STACK_SIZE
        );
        assert_eq!(mem.read_u32(main_ctx.fs_base + 0x20).unwrap(), main_ctx.fs_base);
        assert_eq!(mem.read_u32(main_ctx.fs_base + 0x24).unwrap(), main_kthread);
        let main_tls = mem.read_u32(main_ctx.fs_base + 0x28).unwrap();
        assert_ne!(main_tls, 0);
        assert_eq!(mem.read_u32(main_tls + 0x8C).unwrap(), 0);
        assert_eq!(mem.read_u32(tls_index_va).unwrap(), 0);

        // Initialize and recursively enter a critical section on the main thread.
        let cs_va = scratch + 0x100;
        let done_event_ptr = scratch + 0x200;
        let child_handle_ptr = scratch + 0x204;
        let child_tid_ptr = scratch + 0x208;
        let child_fs_out_va = scratch + 0x210;
        let child_tls_out_va = scratch + 0x214;
        let child_try_while_locked_va = scratch + 0x218;
        let child_acquired_after_unlock_va = scratch + 0x21C;

        dispatch
            .call_guest(
                &mut main_ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 4 },
                thunk_init_cs,
                &[cs_va],
            )
            .unwrap();
        assert_eq!(mem.read_u32(cs_va + CS_OFF_LOCK_COUNT).unwrap(), 0xFFFF_FFFF);
        assert_eq!(mem.read_u32(cs_va + CS_OFF_RECURSION_COUNT).unwrap(), 0);
        assert_eq!(mem.read_u32(cs_va + CS_OFF_OWNING_THREAD).unwrap(), 0);

        // First & second recursive enters succeed on the same thread.
        dispatch
            .call_guest(
                &mut main_ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 4 },
                thunk_enter_cs,
                &[cs_va],
            )
            .unwrap();
        dispatch
            .call_guest(
                &mut main_ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 4 },
                thunk_enter_cs,
                &[cs_va],
            )
            .unwrap();
        assert_eq!(mem.read_u32(cs_va + CS_OFF_LOCK_COUNT).unwrap(), 1);
        assert_eq!(mem.read_u32(cs_va + CS_OFF_RECURSION_COUNT).unwrap(), 2);

        let main_tid = current_tid(&main_ctx, &mem);
        assert_eq!(mem.read_u32(cs_va + CS_OFF_OWNING_THREAD).unwrap(), main_tid);

        // Create an event to observe the child thread starting.
        let st = dispatch
            .call_guest(
                &mut main_ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 16 },
                thunk_create_event,
                &[done_event_ptr, 0, EVENT_TYPE_NOTIFICATION, 0],
            )
            .unwrap();
        assert_eq!(st, NTSTATUS_SUCCESS);
        let started_event = mem.read_u32(done_event_ptr).unwrap();

        // Register a synthetic guest start routine invoked on the spawned system thread.
        let start_routine_va = 0x0020_0000;
        let child_fn: Arc<b3_runtime::NativeShimFn> = Arc::new(move |ctx, mem, table| {
            let ctx1 = read_stack_arg(ctx, mem, 0)?; // cs_va
            let ctx2 = read_stack_arg(ctx, mem, 1)?; // started_event

            // Record child TIB & TLS pointers (must differ from main thread).
            let tls_ptr = mem.read_u32(ctx.fs_base + 0x28)?;
            mem.write_u32(child_fs_out_va, ctx.fs_base)?;
            mem.write_u32(child_tls_out_va, tls_ptr)?;

            // Confirm TryEnter fails while main thread holds the CS.
            let try_res = table.call_guest(
                ctx,
                mem,
                Abi::Stdcall { stack_bytes: 4 },
                thunk_try_enter_cs,
                &[ctx1],
            )?;
            mem.write_u32(child_try_while_locked_va, try_res)?;

            // Signal main thread that we are about to block on EnterCriticalSection.
            table.call_guest(
                ctx,
                mem,
                Abi::Stdcall { stack_bytes: 12 },
                thunk_set_event,
                &[ctx2, 0, 0],
            )?;

            // Block until main thread unwinds both recursive locks.
            table.call_guest(
                ctx,
                mem,
                Abi::Stdcall { stack_bytes: 4 },
                thunk_enter_cs,
                &[ctx1],
            )?;
            let owner = mem.read_u32(ctx1 + CS_OFF_OWNING_THREAD)?;
            mem.write_u32(child_acquired_after_unlock_va, owner)?;

            table.call_guest(
                ctx,
                mem,
                Abi::Stdcall { stack_bytes: 4 },
                thunk_leave_cs,
                &[ctx1],
            )?;

            return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 8 }, 0x42)?;
            Ok::<(), ExecTrap>(())
        });
        dispatch.register_native_va(start_routine_va, "test::child_thread", child_fn);

        // Spawn real system thread via PsCreateSystemThreadEx.
        let st = dispatch
            .call_guest(
                &mut main_ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 40 },
                thunk_create_thread,
                &[
                    child_handle_ptr,
                    0,
                    0,
                    0,
                    child_tid_ptr,
                    cs_va,
                    started_event,
                    0,
                    0,
                    start_routine_va,
                ],
            )
            .unwrap();
        assert_eq!(st, NTSTATUS_SUCCESS);
        let child_handle = mem.read_u32(child_handle_ptr).unwrap();
        let child_tid = mem.read_u32(child_tid_ptr).unwrap();
        assert_ne!(child_tid, main_tid);

        // Wait until child thread has tried and is about to block on the CS.
        let wait_started = dispatch
            .call_guest(
                &mut main_ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 20 },
                thunk_wait_single,
                &[started_event, 0, 0, 0, 0],
            )
            .unwrap();
        assert_eq!(wait_started, NTSTATUS_WAIT_0);
        assert_eq!(mem.read_u32(child_try_while_locked_va).unwrap(), 0);

        // Give the child thread a moment to block inside EnterCriticalSection.
        thread::sleep(Duration::from_millis(15));
        assert_eq!(mem.read_u32(child_acquired_after_unlock_va).unwrap(), 0);

        // First leave drops recursion 2 -> 1; CS is still owned by main thread.
        dispatch
            .call_guest(
                &mut main_ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 4 },
                thunk_leave_cs,
                &[cs_va],
            )
            .unwrap();
        assert_eq!(mem.read_u32(cs_va + CS_OFF_LOCK_COUNT).unwrap(), 0);
        assert_eq!(mem.read_u32(cs_va + CS_OFF_RECURSION_COUNT).unwrap(), 1);
        assert_eq!(mem.read_u32(cs_va + CS_OFF_OWNING_THREAD).unwrap(), main_tid);

        // Second leave releases ownership and wakes the child thread.
        dispatch
            .call_guest(
                &mut main_ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 4 },
                thunk_leave_cs,
                &[cs_va],
            )
            .unwrap();

        // Wait for the child thread handle to become signaled.
        let wait_done = dispatch
            .call_guest(
                &mut main_ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 20 },
                thunk_wait_single,
                &[child_handle, 0, 0, 0, 0],
            )
            .unwrap();
        assert_eq!(wait_done, NTSTATUS_WAIT_0);

        let child_fs = mem.read_u32(child_fs_out_va).unwrap();
        let child_tls = mem.read_u32(child_tls_out_va).unwrap();
        assert_ne!(child_fs, 0);
        assert_ne!(child_fs, main_ctx.fs_base);
        assert_ne!(child_tls, 0);
        assert_ne!(child_tls, main_tls);
        assert_eq!(mem.read_u32(child_acquired_after_unlock_va).unwrap(), child_tid);
        assert_eq!(mem.read_u32(cs_va + CS_OFF_LOCK_COUNT).unwrap(), 0xFFFF_FFFF);
        assert_eq!(mem.read_u32(cs_va + CS_OFF_RECURSION_COUNT).unwrap(), 0);
        assert_eq!(mem.read_u32(cs_va + CS_OFF_OWNING_THREAD).unwrap(), 0);
    }
}

# Xbox Kernel HLE & Boot-to-RW-Init Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Implement HLE shims for Burnout 3's 147 `XBOXKRNL` import ordinals across disjoint module files (`memory.rs`, `io_vfs.rs`, `threads.rs`, `timers_av_rtl.rs`) and wire the `bins/burnout3` + `cargo xtask next-trap` runner to boot retail entry `0x001d2807` through MSVC CRT initialization into `RwEngineInit`.

**Architecture:** Tasks 1–4 own non-overlapping submodule files inside `crates/b3-xbox-kernel/src/` sharing a thread-safe `Arc<XboxKernelState>` (handle table, physical/virtual bump+freelist allocator, `VirtualFileSystem`, `std::sync` wait objects, and KTHREAD/TLS blocks). Unimplemented rare kernel ordinals automatically register as throwing `TrapStub`s, while `XONLINE`/`XNET` register as clean offline `IntentionalStub`s.

**Tech Stack:** Rust (`Edition 2024`), `b3-runtime`, `b3-xbe`, `b3-xiso`, `b3-platform`.

**Spec:** `docs/superpowers/specs/2026-12-24-burnout3-rw-shim-design.md`

## Global Constraints

- **Zero OS-Specific APIs:** Guest threads use `std::thread`, guest wait primitives use `std::sync::{Mutex, Condvar}`, and guest `D:\`/`T:\`/`Z:\` I/O uses `b3_xiso::VirtualFileSystem`.
- **No Silent Stubs:** Every one of the 147 `XBOXKRNL` ordinals not explicitly implemented in Tasks 1–4 MUST remain a `TrapStub` so unexpected kernel calls halt loudly with ordinal name + decoded args.
- **Disjoint File Ownership:** Tasks 1, 2, 3, and 4 touch separate files in `crates/b3-xbox-kernel/src/` so four subagents can build them concurrently.

## Review Focus

1. **Kernel data exports vs function thunks (`XboxHardwareInfo`, `KeTickCount`, `LaunchDataPage`):** Several `XBOXKRNL` ordinals (`322` `XboxHardwareInfo`, `156` `KeTickCount`, `164` `LaunchDataPage`, `324` `XboxKrnlVersion`) are *data pointers* dereferenced directly from the thunk slot, not called as functions! Writing a synthetic code thunk VA without backing guest-RAM struct data causes immediate garbage reads in CRT startup (pinned in Task 1).
2. **`NtReadFile` asynchronous `Event` + `IO_STATUS_BLOCK` signaling:** Burnout 3's streaming engine passes an event handle to `NtReadFile` and calls `KeWaitForSingleObject`—`NtReadFile` must populate `IoStatusBlock.{Status = 0, Information = bytes_read}` *and* signal the optional event object (pinned in Task 2).
3. **`RTL_CRITICAL_SECTION` recursive locking by the same guest thread:** MSVC CRT and RenderWare lock the same `RTL_CRITICAL_SECTION` recursively on one thread (`LockCount` / `RecursionCount` / `OwningThread` fields inside guest RAM); non-recursive mutexes deadlock immediately during `malloc` / `RwEngineInit` (pinned in Task 3).
4. **TLS `0x90`-byte zero-fill & `[0x0041a7d4]` TLS index initialization on BOTH main and worker threads:** Every thread spawned by `PsCreateSystemThreadEx` needs its own `0x90`-byte zeroed TLS block pointed to by its guest KTHREAD/TIB (`fs:[0x28]`) (pinned in Task 3).
5. **Xbox `NTSTATUS` sign bit (`STATUS_OBJECT_NAME_NOT_FOUND = 0xC000_0034`):** Missing optional save/cache files in `T:\` or `Z:\` must return proper negative `NTSTATUS` codes (not host panics!) because Burnout 3 probes `T:\` for existing profiles on boot (pinned in Task 2).

---

### Task 1: XBE Guest Loader, Kernel Data Exports & Guest Heap/Contiguous Allocators (`b3-xbox-kernel::memory`)

**Files:**
- Create: `crates/b3-xbox-kernel/src/state.rs`, `crates/b3-xbox-kernel/src/memory.rs`
- Create stub files: `crates/b3-xbox-kernel/src/{io_vfs.rs,threads.rs,timers_av_rtl.rs}` (empty `pub fn register(...) {}` stubs so Tasks 2–4 edit disjoint files without touching `lib.rs`)
- Modify: `crates/b3-xbox-kernel/src/lib.rs`, `crates/b3-xbox-kernel/Cargo.toml`

**Interfaces:**
- Consumes: `b3_runtime::{GuestMemory, PagePerm, DispatchTable, CpuContext, ExecTrap}`, `b3_xbe::XbeImage`
- Produces (`b3_xbox_kernel::memory`):
  - `pub fn map_xbe_into_guest(mem: &GuestMemory, xbe: &XbeImage, kernel: &XboxKernelState, dispatch: &mut DispatchTable) -> Result<(), KernelLoadError>`
  - Allocator ordinals registered by symbol key: `NtAllocateVirtualMemory` (`184`), `NtFreeVirtualMemory` (`199`), `MmAllocateContiguousMemory` (`165`), `MmAllocateContiguousMemoryEx` (`166`), `MmFreeContiguousMemory` (`171`), `MmQueryAllocationSize` (`178`), `MmQueryAddressProtect` (`177`), `MmSetAddressProtect` (`182`), `MmPersistContiguousMemory` (`175`), `MmQueryStatistics` (`179`)
  - Kernel data export initializer populating guest structs for data ordinals (`KeTickCount` `156`, `LaunchDataPage` `164`, `XboxHardwareInfo` `322`, `XboxKrnlVersion` `324`, `XeImageFileName` `356`).

- [ ] **Step 1: Write failing tests mapping a synthetic XBE, enforcing `.rdata` read-only permissions, dereferencing data-ordinal `XboxKrnlVersion`, and allocating/freeing aligned contiguous blocks**

```rust
#[test]
fn maps_xbe_sections_populates_data_ordinals_and_allocates_aligned_guest_ram() {
    // Map synthetic XBE with .rdata + ordinal 324 (XboxKrnlVersion) and ordinal 166 (MmAllocateContiguousMemoryEx);
    // verify [thunk_slot_324] points to u16[4] = [1, 0, 5849, 1] in guest RAM, and 4096-aligned alloc succeeds.
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p b3-xbox-kernel memory`
Expected: FAIL.

- [ ] **Step 3: Implement `XboxKernelState`, `map_xbe_into_guest`, data-ordinal table, and guest region freelist allocator (`0x0100_0000..0x6FFF_0000`)**

Reserve `0x7E00_0000..0x7E01_0000` for kernel exported global data structs; write guest VAs of data ordinals directly into their XBE thunk slots, and allocate synthetic code thunk VAs (`dispatch.alloc_synthetic_thunk`) for function ordinals.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p b3-xbox-kernel memory && cargo xtask check-portability`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/b3-xbox-kernel/src/{lib.rs,state.rs,memory.rs} crates/b3-xbox-kernel/Cargo.toml
git commit -m "feat(xbox-kernel): implement XBE guest loader, data ordinals, and virtual/contiguous allocators"
```

---

### Task 2: Kernel File / Directory / Symbolic-Link I/O over `VirtualFileSystem` (`b3-xbox-kernel::io_vfs`)

**Files:**
- Create: `crates/b3-xbox-kernel/src/io_vfs.rs`

**Interfaces:**
- Consumes: `b3_xiso::VirtualFileSystem`, `crate::state::XboxKernelState`, `b3_runtime::*`
- Produces (`b3_xbox_kernel::io_vfs::register`):
  - `NtCreateFile` (`187`), `NtOpenFile` (`202`), `NtReadFile` (`219`), `NtWriteFile` (`236`), `NtClose` (`186`), `NtQueryInformationFile` (`211`), `NtSetInformationFile` (`226`), `NtQueryVolumeInformationFile` (`218`), `NtQueryDirectoryFile` (`207`), `NtFlushBuffersFile` (`196`), `IoCreateSymbolicLink` (`67`), `IoDeleteSymbolicLink` (`69`), `ObReferenceObjectByHandle` (`246`), `ObfDereferenceObject` (`250`).

- [ ] **Step 1: Write failing tests opening `\??\D:\default.xbe` via guest `OBJECT_ATTRIBUTES`, reading slices with `IO_STATUS_BLOCK` + signaled Event handle, creating a save file in `\??\T:\profile.dat`, and returning `0xC000_0034` on missing files**

```rust
#[test]
fn nt_create_read_write_file_handles_vfs_paths_io_status_and_missing_files() {
    // Populate guest OBJECT_ATTRIBUTES -> ANSI_STRING("\\??\\D:\\Tracks\\test.rws");
    // call NtCreateFile + NtReadFile; assert eax == 0 (STATUS_SUCCESS), IoStatusBlock.Information == len,
    // and missing T:\nonexistent.sav returns 0xC000_0034 without trapping.
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p b3-xbox-kernel io_vfs`
Expected: FAIL.

- [ ] **Step 3: Implement `io_vfs.rs` (`Stdcall` ordinals, guest `OBJECT_ATTRIBUTES`/`ANSI_STRING`/`FILE_NETWORK_OPEN_INFORMATION` structs, per-handle file cursor, and symlink table)**

Pre-seed default Xbox symlinks (`\??\D:` → `\Device\CdRom0`, `\??\T:` → `\Device\Harddisk0\Partition1\TDATA\4541005b`, `\??\Z:` → `\Device\Harddisk0\Partition2`).

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p b3-xbox-kernel io_vfs && cargo xtask check-portability`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/b3-xbox-kernel/src/io_vfs.rs
git commit -m "feat(xbox-kernel): implement NtCreateFile/NtReadFile/NtWriteFile VFS ordinals"
```

---

### Task 3: Guest KTHREAD, `0x90`-Byte TLS, Multi-Threading & Recursive Synchronization (`b3-xbox-kernel::threads`)

**Files:**
- Create: `crates/b3-xbox-kernel/src/threads.rs`

**Interfaces:**
- Consumes: `crate::state::XboxKernelState`, `b3_runtime::*`, `std::thread`, `std::sync::{Mutex, Condvar}`
- Produces (`b3_xbox_kernel::threads::register`):
  - `init_guest_thread_tib_and_tls(mem: &GuestMemory, kernel: &XboxKernelState, ctx: &mut CpuContext, tls_zero_size: u32, tls_index_va: u32) -> u32`
  - Ordinals: `PsCreateSystemThreadEx` (`255`), `PsTerminateSystemThread` (`258`), `KeSetPriorityThread` (`148`), `RtlInitializeCriticalSection` (`291`), `RtlEnterCriticalSection` (`277`), `RtlLeaveCriticalSection` (`294`), `RtlTryEnterCriticalSection` (`306`), `NtCreateEvent` (`189`), `KeSetEvent` (`145`), `KeResetEvent` (`113`), `KeClearEvent` (`96`), `NtSetEvent` (`225`), `NtClearEvent` (`185`), `NtCreateMutant` (`192`), `NtReleaseMutant` (`221`), `NtCreateSemaphore` (`193`), `NtReleaseSemaphore` (`222`), `KeWaitForSingleObject` (`159`), `KeWaitForMultipleObjects` (`158`), `KeDelayExecutionThread` (`99`), `NtYieldExecution` (`238`).

- [ ] **Step 1: Write failing tests for recursive `RtlEnterCriticalSection` on the same thread + blocking contention across two `std::thread` guest contexts + `PsCreateSystemThreadEx` TLS isolation**

```rust
#[test]
fn recursive_critical_section_and_system_thread_tls_work_across_threads() {
    // 1. Enter same RTL_CRITICAL_SECTION twice on tid 1 -> succeeds with RecursionCount == 2;
    // 2. Spawn worker thread via PsCreateSystemThreadEx -> worker has distinct zeroed 0x90-byte TLS at fs:[0x28] and signals NtCreateEvent.
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p b3-xbox-kernel threads`
Expected: FAIL.

- [ ] **Step 3: Implement guest KPCR/KTHREAD + TLS setup, recursive `RTL_CRITICAL_SECTION` backed by host `Condvar` wait queues, kernel waitable objects, and `PsCreateSystemThreadEx`**

Ensure `fs:[0x00]` = `0xFFFF_FFFF` (SEH end), `fs:[0x04]` = stack top, `fs:[0x08]` = stack limit, `fs:[0x20]` = KPCR self, `fs:[0x24]` / `fs:[0x28]` = KTHREAD / TLS data pointer, and `[tls_index_va] = 0`.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p b3-xbox-kernel threads && cargo xtask check-portability`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/b3-xbox-kernel/src/threads.rs
git commit -m "feat(xbox-kernel): implement KTHREAD/TLS, PsCreateSystemThreadEx, and recursive sync ordinals"
```

---

### Task 4: Timers, Display/AV Mode, `Rtl*` String/Exception Helpers & Offline `XONLINE` Stubs (`b3-xbox-kernel::timers_av_rtl`)

**Files:**
- Create: `crates/b3-xbox-kernel/src/timers_av_rtl.rs`
- Modify: `crates/b3-xbox-kernel/src/lib.rs`

**Interfaces:**
- Consumes: `crate::{state::XboxKernelState, memory, io_vfs, threads}`, `b3_runtime::*`
- Produces (`b3_xbox_kernel::register_all(table: &mut DispatchTable, kernel: Arc<XboxKernelState>)`):
  - Registers Tasks 1–3 plus: `KeQueryPerformanceCounter` (`126`), `KeQueryPerformanceFrequency` (`127`, `733_333_333` Hz / Xbox ACPI `3_375_000` Hz), `KeQuerySystemTime` (`128`), `HalReadSMCTrayState` (`49`, media-detect = DVD present), `HalReturnToFirmware` (`40`), `AvGetSavedDataAddress` (`1`), `AvSetSavedDataAddress` (`3`), `AvSendTVEncoderOption` (`2`), `AvSetDisplayMode` (`4`), `RtlInitAnsiString` (`289`), `RtlAnsiStringToUnicodeString` (`260`), `RtlUnicodeStringToAnsiString` (`308`), `RtlFreeUnicodeString` (`286`), `RtlNtStatusToDosError` (`301`), `RtlUnwind` (`312`), `DbgPrint` (`8`), `ExAllocatePool` / `ExAllocatePoolWithTag` (`14`/`15`), `ExFreePool` (`17`), `PhyGetLinkState` (`252` → `0` unplugged), and marks `XONLINE` / `XNET` manifest symbols as clean offline `IntentionalStub`s.

- [ ] **Step 1: Write failing tests for monotonic `KeQueryPerformanceCounter`, `RtlInitAnsiString`, `HalReadSMCTrayState` reporting closed tray with game disc (`0x60`), and unimplemented ordinal trapping**

```rust
#[test]
fn timers_ansi_strings_tray_state_and_unimplemented_ordinal_trap_work() {
    // Verify KeQueryPerformanceCounter advances monotonically, RtlInitAnsiString sets Length & MaximumLength = len+1,
    // and calling an unregistered rare ordinal produces ExecTrap::UnimplementedShim("xboxkrnl::ordinal_...").
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p b3-xbox-kernel`
Expected: FAIL.

- [ ] **Step 3: Implement `timers_av_rtl.rs` and `b3_xbox_kernel::register_all`**

Use `std::time::Instant` anchored at VM creation for `KeQueryPerformanceCounter` and background-update the `KeTickCount` (1 ms ticks) guest memory export on timer queries.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p b3-xbox-kernel && cargo xtask check-portability`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/b3-xbox-kernel/
git commit -m "feat(xbox-kernel): add timers, AV/SMC/RTL ordinals, and top-level kernel registration"
```

---

### Task 5: `bins/burnout3` Runner & `cargo xtask next-trap` Boot Bring-Up (`bins/burnout3`, `xtask`)

**Files:**
- Modify: `bins/burnout3/Cargo.toml`, `bins/burnout3/src/main.rs`, `xtask/src/main.rs`
- Create: `bins/burnout3/src/boot.rs`

**Interfaces:**
- Consumes: `b3_runtime`, `b3_xiso`, `b3_xbe`, `b3_xbox_kernel`, `b3_platform_headless`, `b3_platform_sdl3`
- Produces:
  - `burnout3 --iso <path> [--headless] [--max-steps N] [--stop-on-trap] [--trace-shims]`
  - `cargo xtask next-trap [--iso <path>]` running `burnout3 --headless --stop-on-trap`, capturing `target/trap-reports/last_trap.json`, and printing a concise subagent action brief (trapped symbol key, module, VA, caller VA, stack args).

- [ ] **Step 1: Write failing boot test in `bins/burnout3/src/boot.rs` executing a mini lifted XBE that calls `RtlInitializeCriticalSection` → `NtCreateFile` → hits a `d3d8::Direct3D_CreateDevice` `TrapStub` and writes `last_trap.json`**

```rust
#[test]
fn boot_pipeline_runs_crt_kernel_calls_and_emits_structured_first_graphics_trap() {
    let outcome = boot_synthetic_xbe_until_trap().unwrap_err();
    assert!(matches!(outcome, ExecTrap::UnimplementedShim(rep) if rep.symbol_key == "d3d8::Direct3D_CreateDevice"));
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p burnout3`
Expected: FAIL.

- [ ] **Step 3: Implement `boot.rs`, CLI flags in `bins/burnout3/src/main.rs`, and `xtask next-trap`**

Allocate main thread stack (`0x7000_0000..0x7010_0000`, `esp = 0x700F_FFF0`), initialize main KTHREAD/TLS, bind `SymbolManifest` (setting all unimplemented `d3d8::*`, `dsound::*`, `xpp::*`, `xmv::*`, and `rw::driver_xbox::*` / `rw::pipe_xbox::*` symbols to `TrapStub`), and invoke `xbe.entry_point_va()`.

- [ ] **Step 4: Run workspace tests (and if local ISO + lifted crate exist, run `cargo xtask next-trap` to confirm CRT reaches the first expected graphics/RW trap)**

Run: `cargo test --workspace && cargo xtask check-portability`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add bins/burnout3/ xtask/
git commit -m "feat(burnout3,xtask): wire XBE boot runner and next-trap subagent diagnostic loop"
```

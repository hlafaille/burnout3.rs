//! XBE guest loader, kernel data exports, and virtual/contiguous memory shims.

use std::error::Error;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use b3_runtime::{
    Abi, DispatchTable, GuestMemory, PAGE_SIZE, PagePerm, read_stack_arg, return_with_abi,
};
use b3_xbe::XbeImage;

use crate::state::{
    KERNEL_DATA_BASE_VA, NTSTATUS_INVALID_PARAMETER, NTSTATUS_NO_MEMORY, NTSTATUS_SUCCESS,
    XboxKernelState, align_up,
};

const SECTION_FLAG_WRITABLE: u32 = 0x0000_0001;
const SECTION_FLAG_EXECUTABLE: u32 = 0x0000_0004;

// Offsets inside KERNEL_DATA_BASE_VA for exported kernel data symbols.
const OFF_KE_TICK_COUNT: u32 = 0x0000;
const OFF_LAUNCH_DATA_PAGE: u32 = 0x0004;
const OFF_XBOX_HARDWARE_INFO: u32 = 0x0010;
const OFF_XBOX_KRNL_VERSION: u32 = 0x0020;
const OFF_XE_IMAGE_FILE_NAME: u32 = 0x0030;
const OFF_XE_IMAGE_FILE_NAME_BUF: u32 = 0x0040;
const OFF_XBOX_HD_KEY: u32 = 0x0100;
const OFF_XBOX_SIGNATURE_KEY: u32 = 0x0110;
const OFF_XBOX_ALT_SIGNATURE_KEYS: u32 = 0x0120;

const XBOX_HD_KEY_BYTES: [u8; 16] = *b"Burnout3HDKey\x01\x02\x03";
const XBOX_SIGNATURE_KEY_BYTES: [u8; 16] = *b"Burnout3SigKey01";

const XBOX_IMAGE_NAME: &[u8] = br"\??\D:\default.xbe";

// Standard Xbox/NT PAGE_* protection flags.
const PAGE_NOACCESS: u32 = 0x01;
const PAGE_READONLY: u32 = 0x02;
const PAGE_READWRITE: u32 = 0x04;
const PAGE_EXECUTE: u32 = 0x10;
const PAGE_EXECUTE_READ: u32 = 0x20;
const PAGE_EXECUTE_READWRITE: u32 = 0x40;

// Xbox MM_STATISTICS size (10 x u32 = 0x28).
const MM_STATISTICS_SIZE: u32 = 0x28;
const XBOX_TOTAL_PHYSICAL_PAGES: u32 = (64 * 1024 * 1024) / PAGE_SIZE as u32;

// Kernel export ordinals handled in this module.
const ORD_KE_TICK_COUNT: u16 = 156;
const ORD_LAUNCH_DATA_PAGE: u16 = 164;
const ORD_MM_ALLOCATE_CONTIGUOUS_MEMORY: u16 = 165;
const ORD_MM_ALLOCATE_CONTIGUOUS_MEMORY_EX: u16 = 166;
const ORD_MM_FREE_CONTIGUOUS_MEMORY: u16 = 171;
const ORD_MM_PERSIST_CONTIGUOUS_MEMORY: u16 = 175;
const ORD_MM_QUERY_ADDRESS_PROTECT: u16 = 177;
const ORD_MM_QUERY_ALLOCATION_SIZE: u16 = 178;
const ORD_MM_QUERY_STATISTICS: u16 = 179;
const ORD_MM_SET_ADDRESS_PROTECT: u16 = 182;
const ORD_NT_ALLOCATE_VIRTUAL_MEMORY: u16 = 184;
const ORD_NT_FREE_VIRTUAL_MEMORY: u16 = 199;
const ORD_XBOX_HARDWARE_INFO: u16 = 322;
const ORD_XBOX_HD_KEY: u16 = 323;
const ORD_XBOX_KRNL_VERSION: u16 = 324;
const ORD_XBOX_SIGNATURE_KEY: u16 = 325;
const ORD_XBOX_ALT_SIGNATURE_KEYS: u16 = 354;
const ORD_XE_IMAGE_FILE_NAME: u16 = 356;

/// Error returned when mapping an [`XbeImage`] or kernel export table into guest memory fails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KernelLoadError(pub String);

impl fmt::Display for KernelLoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Error for KernelLoadError {}

/// Maps all sections of `xbe` into `mem`, initializes exported kernel data structs
/// at [`KERNEL_DATA_BASE_VA`], populates every thunk slot in the XBE's kernel import
/// table, and enforces per-section page permissions.
pub fn map_xbe_into_guest(
    mem: &GuestMemory,
    xbe: &XbeImage,
    kernel: &XboxKernelState,
    dispatch: &mut DispatchTable,
) -> Result<(), KernelLoadError> {
    let raw = xbe.raw_bytes();
    let mut section_perms: Vec<(u32, usize, PagePerm)> = Vec::with_capacity(xbe.sections().len());

    // 0. Map XBE headers (base_addr..base_addr+size_of_headers) as RW because retail
    // Xbox CRT startup inspects and patches the certificate header size in place.
    let header_len = if raw.len() >= 0x10C {
        let size_of_headers = u32::from_le_bytes([raw[0x108], raw[0x109], raw[0x10A], raw[0x10B]]);
        (size_of_headers as usize).min(raw.len())
    } else {
        raw.len().min(PAGE_SIZE)
    };
    if header_len > 0 {
        let base_va = xbe.base_addr();
        mem.set_permissions(base_va, header_len, PagePerm::READ | PagePerm::WRITE);
        mem.write_bytes(base_va, &raw[..header_len])
            .map_err(|e| KernelLoadError(format!("failed to copy XBE headers: {e}")))?;
    }

    // 1. Zero-fill virtual size and copy raw section contents while pages are RW.
    let zero_chunk = [0u8; PAGE_SIZE];
    for sec in xbe.sections() {
        let vsize = sec.vsize as usize;
        if vsize == 0 {
            continue;
        }
        mem.set_permissions(sec.vaddr, vsize, PagePerm::READ | PagePerm::WRITE);

        let mut remaining = vsize;
        let mut cursor = sec.vaddr;
        while remaining > 0 {
            let chunk = remaining.min(zero_chunk.len());
            mem.write_bytes(cursor, &zero_chunk[..chunk])
                .map_err(|e| KernelLoadError(format!("failed to zero section {}: {e}", sec.name)))?;
            cursor = cursor.wrapping_add(chunk as u32);
            remaining -= chunk;
        }

        let copy_len = (sec.raw_size as usize).min(vsize);
        if copy_len > 0 {
            let start = sec.raw_addr as usize;
            let end = start.checked_add(copy_len).ok_or_else(|| {
                KernelLoadError(format!("section {} raw range overflows", sec.name))
            })?;
            let src = raw.get(start..end).ok_or_else(|| {
                KernelLoadError(format!(
                    "section {} raw range [{start:#x}..{end:#x}] exceeds XBE length {:#x}",
                    sec.name,
                    raw.len()
                ))
            })?;
            mem.write_bytes(sec.vaddr, src)
                .map_err(|e| KernelLoadError(format!("failed to copy section {}: {e}", sec.name)))?;
        }

        section_perms.push((sec.vaddr, vsize, section_perm_for(sec.name.as_str(), sec.flags)));
    }

    // 2. Record TLS directory metadata if present.
    if let Some(tls) = xbe.tls() {
        kernel
            .tls_zero_size
            .store(tls.zero_fill_size, Ordering::Release);
        kernel.tls_index_va.store(tls.index_va, Ordering::Release);
    }

    // 3. Populate exported kernel data structures at KERNEL_DATA_BASE_VA.
    let ke_tick_count_va = KERNEL_DATA_BASE_VA + OFF_KE_TICK_COUNT;
    let launch_data_page_va = KERNEL_DATA_BASE_VA + OFF_LAUNCH_DATA_PAGE;
    let xbox_hw_info_va = KERNEL_DATA_BASE_VA + OFF_XBOX_HARDWARE_INFO;
    let xbox_krnl_version_va = KERNEL_DATA_BASE_VA + OFF_XBOX_KRNL_VERSION;
    let xe_image_file_name_va = KERNEL_DATA_BASE_VA + OFF_XE_IMAGE_FILE_NAME;
    let xe_image_file_name_buf_va = KERNEL_DATA_BASE_VA + OFF_XE_IMAGE_FILE_NAME_BUF;
    let xbox_hd_key_va = KERNEL_DATA_BASE_VA + OFF_XBOX_HD_KEY;
    let xbox_sig_key_va = KERNEL_DATA_BASE_VA + OFF_XBOX_SIGNATURE_KEY;
    let xbox_alt_sig_keys_va = KERNEL_DATA_BASE_VA + OFF_XBOX_ALT_SIGNATURE_KEYS;

    mem.set_permissions(KERNEL_DATA_BASE_VA, PAGE_SIZE, PagePerm::READ | PagePerm::WRITE);
    kernel
        .ke_tick_count_va
        .store(ke_tick_count_va, Ordering::Release);

    mem.write_u32(ke_tick_count_va, kernel.tick_count_ms())
        .map_err(|e| KernelLoadError(format!("failed to write KeTickCount: {e}")))?;
    mem.write_u32(launch_data_page_va, 0)
        .map_err(|e| KernelLoadError(format!("failed to write LaunchDataPage: {e}")))?;

    // XboxHardwareInfo (16 bytes: Flags, GpuRevision, McpRevision, Reserved).
    mem.write_u32(xbox_hw_info_va, 0x0000_0000)
        .map_err(|e| KernelLoadError(format!("failed to write XboxHardwareInfo.Flags: {e}")))?;
    mem.write_u8(xbox_hw_info_va + 4, 0xA3)
        .map_err(|e| KernelLoadError(format!("failed to write XboxHardwareInfo.GpuRevision: {e}")))?;
    mem.write_u8(xbox_hw_info_va + 5, 0xD4)
        .map_err(|e| KernelLoadError(format!("failed to write XboxHardwareInfo.McpRevision: {e}")))?;
    mem.write_u16(xbox_hw_info_va + 6, 0)
        .map_err(|e| KernelLoadError(format!("failed to write XboxHardwareInfo.Reserved: {e}")))?;
    mem.write_u64(xbox_hw_info_va + 8, 0)
        .map_err(|e| KernelLoadError(format!("failed to write XboxHardwareInfo tail: {e}")))?;

    // XboxKrnlVersion: [1, 0, 5849, 1].
    let krnl_ver: [u16; 4] = [1, 0, 5849, 1];
    for (i, part) in krnl_ver.iter().enumerate() {
        mem.write_u16(xbox_krnl_version_va + (i as u32) * 2, *part)
            .map_err(|e| KernelLoadError(format!("failed to write XboxKrnlVersion: {e}")))?;
    }

    // XeImageFileName (ANSI_STRING: u16 length, u16 max_length, u32 buffer_va).
    let name_len = XBOX_IMAGE_NAME.len() as u16;
    mem.write_u16(xe_image_file_name_va, name_len)
        .map_err(|e| KernelLoadError(format!("failed to write XeImageFileName.Length: {e}")))?;
    mem.write_u16(xe_image_file_name_va + 2, name_len + 1)
        .map_err(|e| KernelLoadError(format!("failed to write XeImageFileName.MaximumLength: {e}")))?;
    mem.write_u32(xe_image_file_name_va + 4, xe_image_file_name_buf_va)
        .map_err(|e| KernelLoadError(format!("failed to write XeImageFileName.Buffer: {e}")))?;
    mem.write_bytes(xe_image_file_name_buf_va, XBOX_IMAGE_NAME)
        .map_err(|e| KernelLoadError(format!("failed to write XeImageFileName bytes: {e}")))?;
    mem.write_u8(xe_image_file_name_buf_va + XBOX_IMAGE_NAME.len() as u32, 0)
        .map_err(|e| KernelLoadError(format!("failed to terminate XeImageFileName: {e}")))?;

    // Deterministic non-zero console keys so savegame HMAC-SHA1 signatures match across restarts.
    mem.write_bytes(xbox_hd_key_va, &XBOX_HD_KEY_BYTES)
        .map_err(|e| KernelLoadError(format!("failed to write XboxHDKey: {e}")))?;
    mem.write_bytes(xbox_sig_key_va, &XBOX_SIGNATURE_KEY_BYTES)
        .map_err(|e| KernelLoadError(format!("failed to write XboxSignatureKey: {e}")))?;
    for i in 0u32..16 {
        let mut alt = XBOX_SIGNATURE_KEY_BYTES;
        alt[15] = alt[15].wrapping_add(i as u8);
        mem.write_bytes(xbox_alt_sig_keys_va + i * 16, &alt)
            .map_err(|e| KernelLoadError(format!("failed to write XboxAlternateSignatureKeys[{i}]: {e}")))?;
    }

    // 4. Patch kernel thunk slots before locking read-only sections.
    for imp in xbe.kernel_imports() {
        let target_va = match imp.ordinal {
            ORD_KE_TICK_COUNT => ke_tick_count_va,
            ORD_LAUNCH_DATA_PAGE => launch_data_page_va,
            ORD_XBOX_HARDWARE_INFO => xbox_hw_info_va,
            ORD_XBOX_HD_KEY => xbox_hd_key_va,
            ORD_XBOX_KRNL_VERSION => xbox_krnl_version_va,
            ORD_XBOX_SIGNATURE_KEY => xbox_sig_key_va,
            ORD_XBOX_ALT_SIGNATURE_KEYS => xbox_alt_sig_keys_va,
            ORD_XE_IMAGE_FILE_NAME => xe_image_file_name_va,
            ord => dispatch.alloc_synthetic_thunk(format!("xboxkrnl::ordinal_{ord}")),
        };
        mem.write_u32(imp.thunk_slot_va, target_va).map_err(|e| {
            KernelLoadError(format!(
                "failed to patch thunk slot {:#010x} (ordinal {}): {e}",
                imp.thunk_slot_va, imp.ordinal
            ))
        })?;
    }

    // 5. Enforce final section permissions.
    for (vaddr, vsize, perm) in section_perms {
        mem.set_permissions(vaddr, vsize, perm);
    }

    Ok(())
}

/// Registers Xbox virtual and contiguous memory management kernel ordinals.
pub fn register(table: &mut DispatchTable, kernel: Arc<XboxKernelState>) {
    // MmGetPhysicalAddress (173): stdcall(1) = 4 bytes -> physical address
    table.register_native_symbol(
        "xboxkrnl::ordinal_173",
        Arc::new(move |ctx, mem, _table| {
            let va = read_stack_arg(ctx, mem, 0)?;
            return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 4 }, va & 0x0FFF_FFFF)?;
            Ok(())
        }),
    );

    // MmQueryAllocationSize (180): retail Xbox ordinal 180, stdcall(1) = 4 bytes
    {
        let k = Arc::clone(&kernel);
        table.register_native_symbol(
            "xboxkrnl::ordinal_180",
            Arc::new(move |ctx, mem, _table| {
                let va = read_stack_arg(ctx, mem, 0)?;
                let sz = if va != 0 {
                    k.allocator.lock().unwrap().query_size(va).unwrap_or(0)
                } else {
                    0
                };
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 4 }, sz)?;
                Ok(())
            }),
        );
    }

    // MmClaimGpuInstanceMemory (168): stdcall(2) = 8 bytes
    // (SIZE_T NumberOfBytes, SIZE_T *NumberOfPaddingBytes) -> PVOID
    {
        let k = Arc::clone(&kernel);
        table.register_native_symbol(
            "xboxkrnl::ordinal_168",
            Arc::new(move |ctx, mem, _table| {
                let bytes = read_stack_arg(ctx, mem, 0)?;
                let padding_ptr = read_stack_arg(ctx, mem, 1)?;
                let alloc_size = align_up(bytes.max(PAGE_SIZE as u32), PAGE_SIZE as u32)
                    .unwrap_or(bytes.max(PAGE_SIZE as u32));
                let va = k
                    .allocator
                    .lock()
                    .unwrap()
                    .alloc(alloc_size, PAGE_SIZE as u32)
                    .unwrap_or(0);
                if va != 0 {
                    mem.set_permissions(va, alloc_size as usize, PagePerm::READ | PagePerm::WRITE);
                }
                if padding_ptr != 0 {
                    mem.write_u32(padding_ptr, 0)?;
                }
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 8 }, va)?;
                Ok(())
            }),
        );
    }

    // NtAllocateVirtualMemory (184): Xbox stdcall(5) = 20 bytes
    // (*BaseAddress, ZeroBits, *RegionSize, AllocationType, Protect)
    {
        let k = Arc::clone(&kernel);
        table.register_native_symbol(
            format!("xboxkrnl::ordinal_{ORD_NT_ALLOCATE_VIRTUAL_MEMORY}"),
            Arc::new(move |ctx, mem, _table| {
                let base_ptr_va = read_stack_arg(ctx, mem, 0)?;
                let size_ptr_va = read_stack_arg(ctx, mem, 2)?;
                let alloc_type = read_stack_arg(ctx, mem, 3)?;
                let protect = read_stack_arg(ctx, mem, 4)?;

                const MEM_COMMIT: u32 = 0x1000;
                const MEM_RESERVE: u32 = 0x2000;

                let status = if base_ptr_va == 0 || size_ptr_va == 0 {
                    NTSTATUS_INVALID_PARAMETER
                } else {
                    let requested_base = mem.read_u32(base_ptr_va)?;
                    let req_size = mem.read_u32(size_ptr_va)?;
                    match align_up(req_size, PAGE_SIZE as u32) {
                        Some(aligned_size) if aligned_size > 0 => {
                            // In-place MEM_COMMIT on an already-reserved region must keep
                            // *BaseAddress intact (RtlCreateHeap relies on this).
                            if requested_base != 0
                                && (alloc_type & MEM_COMMIT) != 0
                                && (alloc_type & MEM_RESERVE) == 0
                            {
                                let page_base = requested_base & !(PAGE_SIZE as u32 - 1);
                                let end = requested_base.saturating_add(aligned_size);
                                let commit_len = end.saturating_sub(page_base) as usize;
                                mem.set_permissions(
                                    page_base,
                                    commit_len,
                                    protect_to_page_perm(protect),
                                );
                                mem.write_u32(base_ptr_va, page_base)?;
                                mem.write_u32(size_ptr_va, commit_len as u32)?;
                                NTSTATUS_SUCCESS
                            } else {
                                let alloc = k
                                    .allocator
                                    .lock()
                                    .unwrap()
                                    .alloc(aligned_size, PAGE_SIZE as u32);
                                if let Some(va) = alloc {
                                    mem.set_permissions(
                                        va,
                                        aligned_size as usize,
                                        protect_to_page_perm(protect),
                                    );
                                    mem.write_u32(base_ptr_va, va)?;
                                    mem.write_u32(size_ptr_va, aligned_size)?;
                                    NTSTATUS_SUCCESS
                                } else {
                                    NTSTATUS_NO_MEMORY
                                }
                            }
                        }
                        _ => NTSTATUS_INVALID_PARAMETER,
                    }
                };
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 20 }, status)?;
                Ok(())
            }),
        );
    }

    // NtFreeVirtualMemory (199): stdcall(4) = 16 bytes
    // (ProcessHandle, *BaseAddress, *RegionSize, FreeType)
    {
        let k = Arc::clone(&kernel);
        table.register_native_symbol(
            format!("xboxkrnl::ordinal_{ORD_NT_FREE_VIRTUAL_MEMORY}"),
            Arc::new(move |ctx, mem, _table| {
                let base_ptr_va = read_stack_arg(ctx, mem, 1)?;
                let size_ptr_va = read_stack_arg(ctx, mem, 2)?;

                let status = if base_ptr_va == 0 {
                    NTSTATUS_INVALID_PARAMETER
                } else {
                    let base_va = mem.read_u32(base_ptr_va)?;
                    if let Some(freed_size) = k.allocator.lock().unwrap().free(base_va) {
                        if size_ptr_va != 0 {
                            mem.write_u32(size_ptr_va, freed_size)?;
                        }
                        NTSTATUS_SUCCESS
                    } else {
                        NTSTATUS_INVALID_PARAMETER
                    }
                };
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 16 }, status)?;
                Ok(())
            }),
        );
    }

    // MmAllocateContiguousMemory (165): stdcall(1) = 4 bytes
    // (NumberOfBytes) -> guest VA or 0
    {
        let k = Arc::clone(&kernel);
        table.register_native_symbol(
            format!("xboxkrnl::ordinal_{ORD_MM_ALLOCATE_CONTIGUOUS_MEMORY}"),
            Arc::new(move |ctx, mem, _table| {
                let size = read_stack_arg(ctx, mem, 0)?;
                let result = align_up(size, PAGE_SIZE as u32)
                    .filter(|&s| s > 0)
                    .and_then(|aligned_size| {
                        let va = k
                            .allocator
                            .lock()
                            .unwrap()
                            .alloc(aligned_size, PAGE_SIZE as u32)?;
                        mem.set_permissions(va, aligned_size as usize, PagePerm::READ | PagePerm::WRITE);
                        Some(va)
                    })
                    .unwrap_or(0);
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 4 }, result)?;
                Ok(())
            }),
        );
    }

    // MmAllocateContiguousMemoryEx (166): stdcall(5) = 20 bytes
    // (NumberOfBytes, LowestAcceptableAddress, HighestAcceptableAddress, Alignment, Protect)
    {
        let k = Arc::clone(&kernel);
        table.register_native_symbol(
            format!("xboxkrnl::ordinal_{ORD_MM_ALLOCATE_CONTIGUOUS_MEMORY_EX}"),
            Arc::new(move |ctx, mem, _table| {
                let size = read_stack_arg(ctx, mem, 0)?;
                let requested_align = read_stack_arg(ctx, mem, 3)?;
                let protect = read_stack_arg(ctx, mem, 4)?;
                let align = requested_align.max(PAGE_SIZE as u32).next_power_of_two();

                let result = align_up(size, PAGE_SIZE as u32)
                    .filter(|&s| s > 0)
                    .and_then(|aligned_size| {
                        let va = k.allocator.lock().unwrap().alloc(aligned_size, align)?;
                        mem.set_permissions(
                            va,
                            aligned_size as usize,
                            protect_to_page_perm(protect),
                        );
                        Some(va)
                    })
                    .unwrap_or(0);
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 20 }, result)?;
                Ok(())
            }),
        );
    }

    // MmFreeContiguousMemory (171): stdcall(1) = 4 bytes
    // (BaseAddress) -> void
    {
        let k = Arc::clone(&kernel);
        table.register_native_symbol(
            format!("xboxkrnl::ordinal_{ORD_MM_FREE_CONTIGUOUS_MEMORY}"),
            Arc::new(move |ctx, mem, _table| {
                let base_va = read_stack_arg(ctx, mem, 0)?;
                if base_va != 0 {
                    k.allocator.lock().unwrap().free(base_va);
                }
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 4 }, 0)?;
                Ok(())
            }),
        );
    }

    // MmQueryAllocationSize (178): stdcall(1) = 4 bytes
    // (BaseAddress) -> size in bytes
    {
        let k = Arc::clone(&kernel);
        table.register_native_symbol(
            format!("xboxkrnl::ordinal_{ORD_MM_QUERY_ALLOCATION_SIZE}"),
            Arc::new(move |ctx, mem, _table| {
                let base_va = read_stack_arg(ctx, mem, 0)?;
                let size = k
                    .allocator
                    .lock()
                    .unwrap()
                    .query_size(base_va)
                    .unwrap_or(0);
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 4 }, size)?;
                Ok(())
            }),
        );
    }

    // MmQueryAddressProtect (177): stdcall(1) = 4 bytes
    // (VirtualAddress) -> PAGE_*
    table.register_native_symbol(
        format!("xboxkrnl::ordinal_{ORD_MM_QUERY_ADDRESS_PROTECT}"),
        Arc::new(move |ctx, mem, _table| {
            let va = read_stack_arg(ctx, mem, 0)?;
            let prot = page_perm_to_protect(mem.get_permissions(va));
            return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 4 }, prot)?;
            Ok(())
        }),
    );

    // MmSetAddressProtect (182): stdcall(3) = 12 bytes
    // (BaseAddress, NumberOfBytes, NewProtect) -> void
    table.register_native_symbol(
        format!("xboxkrnl::ordinal_{ORD_MM_SET_ADDRESS_PROTECT}"),
        Arc::new(move |ctx, mem, _table| {
            let base_va = read_stack_arg(ctx, mem, 0)?;
            let size = read_stack_arg(ctx, mem, 1)?;
            let new_protect = read_stack_arg(ctx, mem, 2)?;
            mem.set_permissions(base_va, size as usize, protect_to_page_perm(new_protect));
            return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 12 }, 0)?;
            Ok(())
        }),
    );

    // MmPersistContiguousMemory (175): stdcall(3) = 12 bytes
    // (BaseAddress, NumberOfBytes, Persist) -> void (no-op in emulator)
    table.register_native_symbol(
        format!("xboxkrnl::ordinal_{ORD_MM_PERSIST_CONTIGUOUS_MEMORY}"),
        Arc::new(move |ctx, mem, _table| {
            return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 12 }, 0)?;
            Ok(())
        }),
    );

    // MmQueryStatistics (179): stdcall(1) = 4 bytes
    // (PMM_STATISTICS MemoryStatistics) -> NTSTATUS
    {
        let k = Arc::clone(&kernel);
        table.register_native_symbol(
            format!("xboxkrnl::ordinal_{ORD_MM_QUERY_STATISTICS}"),
            Arc::new(move |ctx, mem, _table| {
                let stats_va = read_stack_arg(ctx, mem, 0)?;
                let status = if stats_va == 0 {
                    NTSTATUS_INVALID_PARAMETER
                } else {
                    let alloc_bytes = k.allocator.lock().unwrap().total_allocated();
                    let used_pages = alloc_bytes / PAGE_SIZE as u32;
                    let avail_pages = XBOX_TOTAL_PHYSICAL_PAGES.saturating_sub(used_pages);

                    mem.write_u32(stats_va, MM_STATISTICS_SIZE)?;
                    mem.write_u32(stats_va + 0x04, XBOX_TOTAL_PHYSICAL_PAGES)?;
                    mem.write_u32(stats_va + 0x08, avail_pages)?;
                    mem.write_u32(stats_va + 0x0C, alloc_bytes)?;
                    mem.write_u32(stats_va + 0x10, alloc_bytes)?;
                    mem.write_u32(stats_va + 0x14, 0)?;
                    mem.write_u32(stats_va + 0x18, 0)?;
                    mem.write_u32(stats_va + 0x1C, 0)?;
                    mem.write_u32(stats_va + 0x20, 0)?;
                    mem.write_u32(stats_va + 0x24, 0)?;
                    NTSTATUS_SUCCESS
                };
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 4 }, status)?;
                Ok(())
            }),
        );
    }
}

fn section_perm_for(name: &str, flags: u32) -> PagePerm {
    if name == ".text" {
        return PagePerm::READ | PagePerm::EXEC;
    }
    if name == ".rdata" || name == ".xdata" {
        return PagePerm::READ;
    }
    if name.starts_with(".data") || name == "DOLBY" {
        return PagePerm::READ | PagePerm::WRITE | PagePerm::EXEC;
    }
    let mut perm = PagePerm::READ;
    if (flags & SECTION_FLAG_WRITABLE) != 0 {
        perm |= PagePerm::WRITE;
    }
    if (flags & SECTION_FLAG_EXECUTABLE) != 0 {
        perm |= PagePerm::EXEC;
    }
    perm
}

fn protect_to_page_perm(protect: u32) -> PagePerm {
    match protect & 0xFF {
        PAGE_NOACCESS => PagePerm::NONE,
        PAGE_READONLY => PagePerm::READ,
        PAGE_READWRITE => PagePerm::READ | PagePerm::WRITE,
        PAGE_EXECUTE => PagePerm::EXEC,
        PAGE_EXECUTE_READ => PagePerm::READ | PagePerm::EXEC,
        PAGE_EXECUTE_READWRITE => PagePerm::READ | PagePerm::WRITE | PagePerm::EXEC,
        _ => PagePerm::READ | PagePerm::WRITE,
    }
}

fn page_perm_to_protect(perm: PagePerm) -> u32 {
    let r = perm.contains(PagePerm::READ);
    let w = perm.contains(PagePerm::WRITE);
    let x = perm.contains(PagePerm::EXEC);
    match (x, w, r) {
        (true, true, _) => PAGE_EXECUTE_READWRITE,
        (true, false, true) => PAGE_EXECUTE_READ,
        (true, false, false) => PAGE_EXECUTE,
        (false, true, _) => PAGE_READWRITE,
        (false, false, true) => PAGE_READONLY,
        (false, false, false) => PAGE_NOACCESS,
    }
}

//! `b3-xbox-kernel` — Xbox kernel (XK) emulation and boot bring-up.

pub mod io_vfs;
pub mod memory;
pub mod state;
pub mod threads;
pub mod timers_av_rtl;

use std::sync::Arc;

use b3_runtime::DispatchTable;

pub use memory::{KernelLoadError, map_xbe_into_guest};
pub use state::{
    GUEST_HEAP_BASE_VA, GUEST_HEAP_LIMIT_VA, GuestAllocator, KERNEL_DATA_BASE_VA, KernelObject,
    NTSTATUS_INVALID_HANDLE, NTSTATUS_INVALID_PARAMETER, NTSTATUS_NO_MEMORY,
    NTSTATUS_OBJECT_NAME_NOT_FOUND, NTSTATUS_SUCCESS, SyncPrimitive, XboxKernelState,
};

/// Registers all implemented Xbox kernel ordinal handlers into `table`.
pub fn register_all(table: &mut DispatchTable, kernel: Arc<XboxKernelState>) {
    memory::register(table, Arc::clone(&kernel));
    io_vfs::register(table, Arc::clone(&kernel));
    threads::register(table, Arc::clone(&kernel));
    timers_av_rtl::register(table, kernel);
}

#[cfg(test)]
mod tests {
    use super::*;
    use b3_runtime::{CpuContext, GuestMemory, MemFault, PagePerm};
    use b3_xbe::{RETAIL_ENTRY_XOR, RETAIL_THUNK_XOR, XBE_MAGIC, XbeImage};
    use b3_xiso::VirtualFileSystem;

    fn put_u32(buf: &mut [u8], offset: usize, value: u32) {
        buf[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn build_test_xbe(ordinals: &[u16]) -> XbeImage {
        const BASE_ADDR: u32 = 0x0001_0000;
        const SIZE_OF_HEADERS: u32 = 0x1000;
        const SECTION_HEADERS_VA: u32 = BASE_ADDR + 0x0200;
        const SECTION_NAME_TEXT_VA: u32 = BASE_ADDR + 0x0280;
        const SECTION_NAME_RDATA_VA: u32 = BASE_ADDR + 0x0290;
        const SECTION_NAME_DATA_VA: u32 = BASE_ADDR + 0x02A0;

        const TEXT_VA: u32 = 0x001D_0000;
        const TEXT_VSIZE: u32 = 0x1000;
        const TEXT_RAW_ADDR: u32 = 0x1000;
        const TEXT_RAW_SIZE: u32 = 0x0100;

        const RDATA_VA: u32 = 0x001E_0000;
        const RDATA_VSIZE: u32 = 0x1000;
        const RDATA_RAW_ADDR: u32 = 0x1100;
        const RDATA_RAW_SIZE: u32 = 0x0100;

        const DATA_VA: u32 = 0x001F_0000;
        const DATA_VSIZE: u32 = 0x2000;
        const DATA_RAW_ADDR: u32 = 0x1200;
        const DATA_RAW_SIZE: u32 = 0x0100;

        const ENTRY_VA: u32 = TEXT_VA + 0x10;
        const THUNK_VA: u32 = RDATA_VA;

        let mut raw = vec![0u8; (DATA_RAW_ADDR + DATA_RAW_SIZE) as usize];
        raw[0..4].copy_from_slice(XBE_MAGIC);
        put_u32(&mut raw, 0x104, BASE_ADDR);
        put_u32(&mut raw, 0x108, SIZE_OF_HEADERS);
        put_u32(&mut raw, 0x10C, DATA_VA - BASE_ADDR + DATA_VSIZE);
        put_u32(&mut raw, 0x118, 0); // cert
        put_u32(&mut raw, 0x11C, 3); // num_sections
        put_u32(&mut raw, 0x120, SECTION_HEADERS_VA);
        put_u32(&mut raw, 0x128, ENTRY_VA ^ RETAIL_ENTRY_XOR);
        put_u32(&mut raw, 0x12C, 0); // tls
        put_u32(&mut raw, 0x158, THUNK_VA ^ RETAIL_THUNK_XOR);

        let name_text = (SECTION_NAME_TEXT_VA - BASE_ADDR) as usize;
        raw[name_text..name_text + 6].copy_from_slice(b".text\0");
        let name_rdata = (SECTION_NAME_RDATA_VA - BASE_ADDR) as usize;
        raw[name_rdata..name_rdata + 7].copy_from_slice(b".rdata\0");
        let name_data = (SECTION_NAME_DATA_VA - BASE_ADDR) as usize;
        raw[name_data..name_data + 6].copy_from_slice(b".data\0");

        let sh0 = (SECTION_HEADERS_VA - BASE_ADDR) as usize;
        put_u32(&mut raw, sh0, 0x0000_0004); // executable
        put_u32(&mut raw, sh0 + 0x04, TEXT_VA);
        put_u32(&mut raw, sh0 + 0x08, TEXT_VSIZE);
        put_u32(&mut raw, sh0 + 0x0C, TEXT_RAW_ADDR);
        put_u32(&mut raw, sh0 + 0x10, TEXT_RAW_SIZE);
        put_u32(&mut raw, sh0 + 0x14, SECTION_NAME_TEXT_VA);

        let sh1 = sh0 + 56;
        put_u32(&mut raw, sh1, 0x0000_0000); // read-only
        put_u32(&mut raw, sh1 + 0x04, RDATA_VA);
        put_u32(&mut raw, sh1 + 0x08, RDATA_VSIZE);
        put_u32(&mut raw, sh1 + 0x0C, RDATA_RAW_ADDR);
        put_u32(&mut raw, sh1 + 0x10, RDATA_RAW_SIZE);
        put_u32(&mut raw, sh1 + 0x14, SECTION_NAME_RDATA_VA);

        let sh2 = sh1 + 56;
        put_u32(&mut raw, sh2, 0x0000_0001); // writable
        put_u32(&mut raw, sh2 + 0x04, DATA_VA);
        put_u32(&mut raw, sh2 + 0x08, DATA_VSIZE);
        put_u32(&mut raw, sh2 + 0x0C, DATA_RAW_ADDR);
        put_u32(&mut raw, sh2 + 0x10, DATA_RAW_SIZE);
        put_u32(&mut raw, sh2 + 0x14, SECTION_NAME_DATA_VA);

        // Code pattern in .text.
        raw[(TEXT_RAW_ADDR + 0x10) as usize..(TEXT_RAW_ADDR + 0x14) as usize]
            .copy_from_slice(&[0x55, 0x8B, 0xEC, 0xC3]);

        // Initialized dword in .data.
        put_u32(&mut raw, DATA_RAW_ADDR as usize, 0x1234_5678);

        // Kernel thunk table in .rdata.
        for (i, &ord) in ordinals.iter().enumerate() {
            put_u32(&mut raw, RDATA_RAW_ADDR as usize + i * 4, 0x8000_0000 | u32::from(ord));
        }
        put_u32(&mut raw, RDATA_RAW_ADDR as usize + ordinals.len() * 4, 0);

        XbeImage::parse(raw).expect("valid synthetic XBE")
    }

    #[test]
    fn maps_xbe_sections_populates_data_ordinals_and_allocates_aligned_guest_ram() {
        let mem = GuestMemory::new();
        let vfs = Arc::new(VirtualFileSystem::new());
        let kernel = Arc::new(XboxKernelState::new(vfs));
        let mut dispatch = DispatchTable::new();
        register_all(&mut dispatch, Arc::clone(&kernel));

        // Verify pre-seeded default symlinks.
        assert_eq!(kernel.resolve_symlink(r"\??\D:"), r"\Device\CdRom0");
        assert_eq!(
            kernel.resolve_symlink(r"\??\T:\save.bin"),
            r"\Device\Harddisk0\Partition1\TDATA\4541005b\save.bin"
        );
        assert_eq!(kernel.resolve_symlink(r"\??\Z:"), r"\Device\Harddisk0\Partition2");

        // Data ordinals (156, 164, 322, 324, 356) + function ordinals (165, 166, 171, 177, 178, 179, 182, 184, 199).
        let ordinals = [156, 164, 322, 324, 356, 165, 166, 171, 177, 178, 179, 182, 184, 199];
        let xbe = build_test_xbe(&ordinals);

        map_xbe_into_guest(&mem, &xbe, &kernel, &mut dispatch).unwrap();

        // Check section mappings and permissions.
        let mut code = [0u8; 4];
        mem.read_bytes(0x001D_0010, &mut code).unwrap();
        assert_eq!(code, [0x55, 0x8B, 0xEC, 0xC3]);
        assert_eq!(mem.get_permissions(0x001D_0000), PagePerm::READ | PagePerm::EXEC);
        assert_eq!(mem.get_permissions(0x001E_0000), PagePerm::READ);
        assert!(matches!(
            mem.write_u32(0x001E_0100, 0xDEAD_BEEF),
            Err(MemFault::UnmappedWrite { .. })
        ));
        assert_eq!(
            mem.get_permissions(0x001F_0000),
            PagePerm::READ | PagePerm::WRITE | PagePerm::EXEC
        );
        assert_eq!(mem.read_u32(0x001F_0000).unwrap(), 0x1234_5678);
        assert_eq!(mem.read_u32(0x001F_1500).unwrap(), 0); // zero-filled BSS tail

        // Check data ordinal thunk slots point into KERNEL_DATA_BASE_VA.
        let slot_tick = mem.read_u32(0x001E_0000).unwrap();
        let slot_launch = mem.read_u32(0x001E_0004).unwrap();
        let slot_hw = mem.read_u32(0x001E_0008).unwrap();
        let slot_ver = mem.read_u32(0x001E_000C).unwrap();
        let slot_img = mem.read_u32(0x001E_0010).unwrap();
        assert_eq!(slot_tick, KERNEL_DATA_BASE_VA);
        assert_eq!(slot_launch, KERNEL_DATA_BASE_VA + 0x0004);
        assert_eq!(slot_hw, KERNEL_DATA_BASE_VA + 0x0010);
        assert_eq!(slot_ver, KERNEL_DATA_BASE_VA + 0x0020);
        assert_eq!(slot_img, KERNEL_DATA_BASE_VA + 0x0030);

        // XboxKrnlVersion = [1, 0, 5849, 1].
        let ver = [
            mem.read_u16(slot_ver).unwrap(),
            mem.read_u16(slot_ver + 2).unwrap(),
            mem.read_u16(slot_ver + 4).unwrap(),
            mem.read_u16(slot_ver + 6).unwrap(),
        ];
        assert_eq!(ver, [1, 0, 5849, 1]);

        // XeImageFileName ANSI_STRING points to "\??\D:\default.xbe".
        let img_buf = mem.read_u32(slot_img + 4).unwrap();
        assert_eq!(mem.read_cstring(img_buf, 64).unwrap(), r"\??\D:\default.xbe");

        // Function thunk VAs for MmAllocateContiguousMemory (165), MmAllocateContiguousMemoryEx (166),
        // MmFreeContiguousMemory (171), MmQueryAddressProtect (177), MmQueryAllocationSize (178),
        // MmQueryStatistics (179), MmSetAddressProtect (182), NtAllocateVirtualMemory (184),
        // NtFreeVirtualMemory (199).
        let thunk_mm_alloc = mem.read_u32(0x001E_0014).unwrap();
        let thunk_mm_alloc_ex = mem.read_u32(0x001E_0018).unwrap();
        let thunk_mm_free = mem.read_u32(0x001E_001C).unwrap();
        let thunk_mm_query_prot = mem.read_u32(0x001E_0020).unwrap();
        let thunk_mm_query_size = mem.read_u32(0x001E_0024).unwrap();
        let thunk_mm_stats = mem.read_u32(0x001E_0028).unwrap();
        let thunk_mm_set_prot = mem.read_u32(0x001E_002C).unwrap();
        let thunk_nt_alloc = mem.read_u32(0x001E_0030).unwrap();
        let thunk_nt_free = mem.read_u32(0x001E_0034).unwrap();

        let mut ctx = CpuContext::new(0, 0x0090_0000);

        // MmAllocateContiguousMemory(0x1500) -> 0x2000-byte page-aligned allocation.
        let p1 = dispatch
            .call_guest(&mut ctx, &mem, b3_runtime::Abi::Stdcall { stack_bytes: 4 }, thunk_mm_alloc, &[0x1500])
            .unwrap();
        assert_eq!(p1, GUEST_HEAP_BASE_VA);
        assert_eq!(p1 % 0x1000, 0);

        // MmQueryAllocationSize(p1) -> 0x2000.
        let sz = dispatch
            .call_guest(&mut ctx, &mem, b3_runtime::Abi::Stdcall { stack_bytes: 4 }, thunk_mm_query_size, &[p1])
            .unwrap();
        assert_eq!(sz, 0x2000);

        // MmAllocateContiguousMemoryEx(0x1000, 0, 0xFFFF_FFFF, 0x10000, PAGE_READWRITE).
        let p2 = dispatch
            .call_guest(
                &mut ctx,
                &mem,
                b3_runtime::Abi::Stdcall { stack_bytes: 20 },
                thunk_mm_alloc_ex,
                &[0x1000, 0, 0xFFFF_FFFF, 0x10000, 0x04],
            )
            .unwrap();
        assert_eq!(p2 % 0x10000, 0);
        assert!(p2 >= p1 + 0x2000);

        // MmSetAddressProtect(p2, 0x1000, PAGE_READONLY=0x02) & MmQueryAddressProtect(p2).
        dispatch
            .call_guest(
                &mut ctx,
                &mem,
                b3_runtime::Abi::Stdcall { stack_bytes: 12 },
                thunk_mm_set_prot,
                &[p2, 0x1000, 0x02],
            )
            .unwrap();
        let prot = dispatch
            .call_guest(
                &mut ctx,
                &mem,
                b3_runtime::Abi::Stdcall { stack_bytes: 4 },
                thunk_mm_query_prot,
                &[p2],
            )
            .unwrap();
        assert_eq!(prot, 0x02);

        // NtAllocateVirtualMemory (Xbox 5-arg stdcall(5)) -> returns NTSTATUS_SUCCESS and populates *BaseAddress & *RegionSize.
        let scratch = 0x0080_0000;
        mem.write_u32(scratch, 0).unwrap();
        mem.write_u32(scratch + 4, 0x3000).unwrap();
        let status = dispatch
            .call_guest(
                &mut ctx,
                &mem,
                b3_runtime::Abi::Stdcall { stack_bytes: 20 },
                thunk_nt_alloc,
                &[scratch, 0, scratch + 4, 0x3000, 0x04],
            )
            .unwrap();
        assert_eq!(status, NTSTATUS_SUCCESS);
        let p3 = mem.read_u32(scratch).unwrap();
        assert_eq!(p3 % 0x1000, 0);
        assert_eq!(mem.read_u32(scratch + 4).unwrap(), 0x3000);

        // MmQueryStatistics.
        let stats_va = 0x0080_0100;
        let st = dispatch
            .call_guest(
                &mut ctx,
                &mem,
                b3_runtime::Abi::Stdcall { stack_bytes: 4 },
                thunk_mm_stats,
                &[stats_va],
            )
            .unwrap();
        assert_eq!(st, NTSTATUS_SUCCESS);
        assert_eq!(mem.read_u32(stats_va).unwrap(), 0x28);
        assert_eq!(mem.read_u32(stats_va + 0x0C).unwrap(), 0x6000);

        // Free p1 and p3, confirm MmFreeContiguousMemory & NtFreeVirtualMemory succeed.
        dispatch
            .call_guest(&mut ctx, &mem, b3_runtime::Abi::Stdcall { stack_bytes: 4 }, thunk_mm_free, &[p1])
            .unwrap();
        let sz_after_free = dispatch
            .call_guest(&mut ctx, &mem, b3_runtime::Abi::Stdcall { stack_bytes: 4 }, thunk_mm_query_size, &[p1])
            .unwrap();
        assert_eq!(sz_after_free, 0);

        let free_status = dispatch
            .call_guest(
                &mut ctx,
                &mem,
                b3_runtime::Abi::Stdcall { stack_bytes: 16 },
                thunk_nt_free,
                &[0xFFFF_FFFF, scratch, scratch + 4, 0x8000],
            )
            .unwrap();
        assert_eq!(free_status, NTSTATUS_SUCCESS);
    }
}

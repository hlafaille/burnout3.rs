//! `b3-xbe` — Xbox executable (`XBEH`) binary parser and kernel ordinal thunk extractor.

pub mod header;
pub mod ordinals;

pub use header::{
    DEBUG_ENTRY_XOR, DEBUG_THUNK_XOR, KernelImport, RETAIL_ENTRY_XOR, RETAIL_THUNK_XOR,
    XBE_MAGIC, XbeError, XbeImage, XbeSection, XbeTls,
};

#[cfg(test)]
mod tests {
    use super::*;

    fn put_u32(buf: &mut [u8], offset: usize, value: u32) {
        buf[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn put_u16(buf: &mut [u8], offset: usize, value: u16) {
        buf[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
    }

    fn build_synthetic_xbe_with_keys(
        entry_point_va: u32,
        ordinals: &[u16],
        entry_xor: u32,
        thunk_xor: u32,
    ) -> Vec<u8> {
        const BASE_ADDR: u32 = 0x0001_0000;
        const SIZE_OF_HEADERS: u32 = 0x1000;
        const CERT_VA: u32 = BASE_ADDR + 0x0180;
        const SECTION_HEADERS_VA: u32 = BASE_ADDR + 0x0200;
        const SECTION_NAME_TEXT_VA: u32 = BASE_ADDR + 0x0280;
        const SECTION_NAME_RDATA_VA: u32 = BASE_ADDR + 0x0290;

        const TEXT_VA: u32 = 0x001D_0000;
        const TEXT_VSIZE: u32 = 0x4000;
        const TEXT_RAW_ADDR: u32 = 0x1000;
        const TEXT_RAW_SIZE: u32 = 0x0200;

        const RDATA_VA: u32 = 0x001E_0000;
        const RDATA_VSIZE: u32 = 0x1000;
        const RDATA_RAW_ADDR: u32 = 0x1200;
        const RDATA_RAW_SIZE: u32 = 0x0200;

        const TLS_VA: u32 = RDATA_VA + 0x0080;
        const THUNK_VA: u32 = RDATA_VA;
        const SIZE_OF_IMAGE: u32 = 0x001E_0000 - BASE_ADDR + RDATA_VSIZE;

        let mut raw = vec![0u8; (RDATA_RAW_ADDR + RDATA_RAW_SIZE) as usize];

        // Magic + core header fields.
        raw[0..4].copy_from_slice(XBE_MAGIC);
        put_u32(&mut raw, 0x104, BASE_ADDR);
        put_u32(&mut raw, 0x108, SIZE_OF_HEADERS);
        put_u32(&mut raw, 0x10C, SIZE_OF_IMAGE);
        put_u32(&mut raw, 0x118, CERT_VA);
        put_u32(&mut raw, 0x11C, 2); // num_sections
        put_u32(&mut raw, 0x120, SECTION_HEADERS_VA);
        put_u32(&mut raw, 0x128, entry_point_va ^ entry_xor);
        put_u32(&mut raw, 0x12C, TLS_VA);
        put_u32(&mut raw, 0x158, THUNK_VA ^ thunk_xor);

        // Certificate: title_id at +0x08, UTF-16LE title_name[40] at +0x0C.
        let cert_off = (CERT_VA - BASE_ADDR) as usize;
        put_u32(&mut raw, cert_off + 0x08, 0x4541_005B);
        for (i, ch) in "Burnout 3".encode_utf16().enumerate() {
            put_u16(&mut raw, cert_off + 0x0C + i * 2, ch);
        }

        // Section names.
        let text_name_off = (SECTION_NAME_TEXT_VA - BASE_ADDR) as usize;
        raw[text_name_off..text_name_off + 6].copy_from_slice(b".text\0");
        let rdata_name_off = (SECTION_NAME_RDATA_VA - BASE_ADDR) as usize;
        raw[rdata_name_off..rdata_name_off + 7].copy_from_slice(b".rdata\0");

        // Section header 0: .text (executable).
        let sh0 = (SECTION_HEADERS_VA - BASE_ADDR) as usize;
        put_u32(&mut raw, sh0, 0x0000_0004); // executable
        put_u32(&mut raw, sh0 + 0x04, TEXT_VA);
        put_u32(&mut raw, sh0 + 0x08, TEXT_VSIZE);
        put_u32(&mut raw, sh0 + 0x0C, TEXT_RAW_ADDR);
        put_u32(&mut raw, sh0 + 0x10, TEXT_RAW_SIZE);
        put_u32(&mut raw, sh0 + 0x14, SECTION_NAME_TEXT_VA);

        // Section header 1: .rdata (non-executable).
        let sh1 = sh0 + 56;
        put_u32(&mut raw, sh1, 0x0000_0000);
        put_u32(&mut raw, sh1 + 0x04, RDATA_VA);
        put_u32(&mut raw, sh1 + 0x08, RDATA_VSIZE);
        put_u32(&mut raw, sh1 + 0x0C, RDATA_RAW_ADDR);
        put_u32(&mut raw, sh1 + 0x10, RDATA_RAW_SIZE);
        put_u32(&mut raw, sh1 + 0x14, SECTION_NAME_RDATA_VA);

        // Sample bytes at entry point in .text.
        let entry_off = (TEXT_RAW_ADDR + (entry_point_va - TEXT_VA)) as usize;
        if entry_off + 4 <= raw.len() {
            raw[entry_off..entry_off + 4].copy_from_slice(&[0x55, 0x8B, 0xEC, 0xC3]);
        }

        // Null-terminated kernel ordinal thunk table at .rdata + 0.
        let thunk_off = RDATA_RAW_ADDR as usize;
        for (i, &ord) in ordinals.iter().enumerate() {
            put_u32(&mut raw, thunk_off + i * 4, 0x8000_0000 | u32::from(ord));
        }
        put_u32(&mut raw, thunk_off + ordinals.len() * 4, 0);

        // TLS directory at .rdata + 0x80.
        let tls_off = (RDATA_RAW_ADDR + 0x0080) as usize;
        put_u32(&mut raw, tls_off, 0x0020_0000);
        put_u32(&mut raw, tls_off + 0x04, 0x0020_0040);
        put_u32(&mut raw, tls_off + 0x08, 0x0020_0044);
        put_u32(&mut raw, tls_off + 0x0C, 0x001D_0100);
        put_u32(&mut raw, tls_off + 0x10, 0x0000_0010);
        put_u32(&mut raw, tls_off + 0x14, 0x0000_0000);

        raw
    }

    fn build_synthetic_xbe(entry_point_va: u32, ordinals: &[u16]) -> Vec<u8> {
        build_synthetic_xbe_with_keys(entry_point_va, ordinals, RETAIL_ENTRY_XOR, RETAIL_THUNK_XOR)
    }

    #[test]
    fn decodes_retail_xbe_headers_sections_tls_and_kernel_ordinals() {
        let raw = build_synthetic_xbe(0x001D_2807, &[187, 219]);
        let xbe = XbeImage::parse(raw).unwrap();
        assert_eq!(xbe.entry_point_va(), 0x001D_2807);
        assert_eq!(xbe.kernel_imports()[0].ordinal, 187);
        assert_eq!(xbe.kernel_imports()[0].name, "NtCreateFile");
        assert_eq!(xbe.kernel_imports()[1].ordinal, 219);
        assert_eq!(xbe.kernel_imports()[1].name, "NtReadFile");
        assert!(!xbe.is_debug());
        assert_eq!(xbe.base_addr(), 0x0001_0000);
        assert_eq!(xbe.title_id(), 0x4541_005B);
        assert_eq!(xbe.title_name(), "Burnout 3");
        assert_eq!(xbe.sections().len(), 2);
        assert_eq!(xbe.section_by_name(".text").unwrap().vaddr, 0x001D_0000);
        assert_eq!(
            xbe.tls().unwrap(),
            &XbeTls {
                data_start: 0x0020_0000,
                data_end: 0x0020_0040,
                index_va: 0x0020_0044,
                callback_va: 0x001D_0100,
                zero_fill_size: 0x0000_0010,
                characteristics: 0,
            }
        );
    }

    #[test]
    fn falls_back_to_debug_xor_keys() {
        let raw = build_synthetic_xbe_with_keys(
            0x001D_0040,
            &[8, 186],
            DEBUG_ENTRY_XOR,
            DEBUG_THUNK_XOR,
        );
        let xbe = XbeImage::parse(raw).unwrap();
        assert!(xbe.is_debug());
        assert_eq!(xbe.entry_point_va(), 0x001D_0040);
        assert_eq!(xbe.kernel_imports().len(), 2);
        assert_eq!(xbe.kernel_imports()[0].name, "DbgPrint");
        assert_eq!(xbe.kernel_imports()[1].name, "NtClose");
    }

    #[test]
    fn maps_virtual_addresses_and_slices() {
        let raw = build_synthetic_xbe(0x001D_0010, &[187]);
        let xbe = XbeImage::parse(raw).unwrap();
        assert_eq!(xbe.va_to_offset(0x0001_0000), Some(0));
        assert_eq!(xbe.va_to_offset(0x001D_0010), Some(0x1010));
        assert_eq!(xbe.slice_va(0x001D_0010, 4), Some(&[0x55, 0x8B, 0xEC, 0xC3][..]));
        assert_eq!(xbe.va_to_offset(0xDEAD_BEEF), None);
        assert_eq!(xbe.slice_va(0x001D_01FF, 4), None);
        assert_eq!(xbe.raw_bytes()[0..4], *XBE_MAGIC);
    }

    #[test]
    fn rejects_invalid_magic() {
        let mut raw = build_synthetic_xbe(0x001D_0010, &[]);
        raw[0..4].copy_from_slice(b"NOPE");
        assert_eq!(
            XbeImage::parse(raw),
            Err(XbeError::InvalidMagic { found: *b"NOPE" })
        );
    }

    #[test]
    fn rejects_out_of_bounds_section() {
        let mut raw = build_synthetic_xbe(0x001D_0010, &[]);
        // Section 1 raw_size at sh1 + 0x10.
        put_u32(&mut raw, 0x0200 + 56 + 0x10, 0x1000);
        let err = XbeImage::parse(raw).unwrap_err();
        assert!(matches!(err, XbeError::SectionOutOfBounds { .. }));
    }

    #[test]
    fn unknown_ordinal_falls_back() {
        assert_eq!(ordinals::xboxkrnl_ordinal_name(999), "unknown_ordinal");
    }
}

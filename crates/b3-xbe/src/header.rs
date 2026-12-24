//! Xbox executable (`XBEH`) header, section, TLS, certificate, and kernel thunk parser.

use serde::Serialize;
use thiserror::Error;

use crate::ordinals::xboxkrnl_ordinal_name;

/// Magic signature at offset `0x000` of every valid XBE image.
pub const XBE_MAGIC: &[u8; 4] = b"XBEH";
/// Retail XOR mask for the entry point virtual address.
pub const RETAIL_ENTRY_XOR: u32 = 0xA8FC_57AB;
/// Retail XOR mask for the kernel thunk table virtual address.
pub const RETAIL_THUNK_XOR: u32 = 0x5B6D_40B6;
/// Debug XOR mask for the entry point virtual address.
pub const DEBUG_ENTRY_XOR: u32 = 0x9485_9D4B;
/// Debug XOR mask for the kernel thunk table virtual address.
pub const DEBUG_THUNK_XOR: u32 = 0xEFB1_F152;

const MIN_HEADER_LEN: usize = 0x15C;
const OFF_BASE_ADDR: usize = 0x104;
const OFF_SIZE_OF_HEADERS: usize = 0x108;
const OFF_SIZE_OF_IMAGE: usize = 0x10C;
const OFF_CERT_ADDR: usize = 0x118;
const OFF_NUM_SECTIONS: usize = 0x11C;
const OFF_SECTION_HEADERS_ADDR: usize = 0x120;
const OFF_ENTRY_POINT_ENCODED: usize = 0x128;
const OFF_TLS_ADDR: usize = 0x12C;
const OFF_KERNEL_THUNK_ADDR_ENCODED: usize = 0x158;

const SECTION_HEADER_SIZE: usize = 56;
const SECTION_FLAG_EXECUTABLE: u32 = 0x0000_0004;

const CERT_OFF_TITLE_ID: usize = 0x08;
const CERT_OFF_TITLE_NAME: usize = 0x0C;
const CERT_TITLE_NAME_CHARS: usize = 40;
const CERT_MIN_LEN: usize = CERT_OFF_TITLE_NAME + CERT_TITLE_NAME_CHARS * 2;

const TLS_DIR_LEN: usize = 24;
const THUNK_ORDINAL_MASK: u32 = 0x8000_0000;

/// Errors returned while parsing an `XBEH` binary.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum XbeError {
    #[error("XBE image too short: got {len} bytes, need at least {min}")]
    TooShort { len: usize, min: usize },
    #[error("invalid XBE magic: expected \"XBEH\", got {found:?}")]
    InvalidMagic { found: [u8; 4] },
    #[error("invalid section table at VA {va:#010x} (count={count})")]
    InvalidSectionTable { va: u32, count: u32 },
    #[error(
        "section \"{name}\" raw range [{raw_addr:#x}..+{raw_size:#x}] exceeds file length {file_len:#x}"
    )]
    SectionOutOfBounds {
        name: String,
        raw_addr: u32,
        raw_size: u32,
        file_len: usize,
    },
    #[error("invalid {field} virtual address {va:#010x}")]
    InvalidHeaderField { field: &'static str, va: u32 },
    #[error("decoded entry point is outside executable sections (retail={retail:#010x}, debug={debug:#010x})")]
    InvalidEntryPoint { retail: u32, debug: u32 },
    #[error("unterminated or unmapped kernel thunk table at VA {va:#010x}")]
    InvalidKernelThunkTable { va: u32 },
}

/// Parsed XBE section header.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct XbeSection {
    pub name: String,
    pub flags: u32,
    pub vaddr: u32,
    pub vsize: u32,
    pub raw_addr: u32,
    pub raw_size: u32,
}

/// Parsed XBE TLS directory.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct XbeTls {
    pub data_start: u32,
    pub data_end: u32,
    pub index_va: u32,
    pub callback_va: u32,
    pub zero_fill_size: u32,
    pub characteristics: u32,
}

/// A decoded Xbox kernel thunk import entry.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct KernelImport {
    pub thunk_slot_va: u32,
    pub ordinal: u16,
    pub name: &'static str,
}

/// Parsed Xbox executable (`XBEH`) image backed by its raw file bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XbeImage {
    bytes: Vec<u8>,
    base_addr: u32,
    size_of_headers: u32,
    size_of_image: u32,
    entry_point_va: u32,
    is_debug: bool,
    sections: Vec<XbeSection>,
    kernel_imports: Vec<KernelImport>,
    tls: Option<XbeTls>,
    title_id: u32,
    title_name: String,
}

impl XbeImage {
    /// Parses an `XBEH` image from raw bytes.
    pub fn parse(bytes: Vec<u8>) -> Result<Self, XbeError> {
        if bytes.len() < MIN_HEADER_LEN {
            return Err(XbeError::TooShort {
                len: bytes.len(),
                min: MIN_HEADER_LEN,
            });
        }

        let magic: [u8; 4] = bytes[0..4].try_into().expect("slice len is 4");
        if &magic != XBE_MAGIC {
            return Err(XbeError::InvalidMagic { found: magic });
        }

        let base_addr = read_u32_le(&bytes, OFF_BASE_ADDR);
        let size_of_headers = read_u32_le(&bytes, OFF_SIZE_OF_HEADERS);
        let size_of_image = read_u32_le(&bytes, OFF_SIZE_OF_IMAGE);
        let cert_addr = read_u32_le(&bytes, OFF_CERT_ADDR);
        let num_sections = read_u32_le(&bytes, OFF_NUM_SECTIONS);
        let section_headers_addr = read_u32_le(&bytes, OFF_SECTION_HEADERS_ADDR);
        let entry_point_encoded = read_u32_le(&bytes, OFF_ENTRY_POINT_ENCODED);
        let tls_addr = read_u32_le(&bytes, OFF_TLS_ADDR);
        let kernel_thunk_addr_encoded = read_u32_le(&bytes, OFF_KERNEL_THUNK_ADDR_ENCODED);

        let header_file_end = (size_of_headers as usize).min(bytes.len());
        let sections = parse_sections(
            &bytes,
            base_addr,
            header_file_end,
            num_sections,
            section_headers_addr,
        )?;

        let retail_entry = entry_point_encoded ^ RETAIL_ENTRY_XOR;
        let debug_entry = entry_point_encoded ^ DEBUG_ENTRY_XOR;
        let (entry_point_va, thunk_table_va, is_debug) =
            if is_in_executable_section(retail_entry, &sections) {
                (
                    retail_entry,
                    kernel_thunk_addr_encoded ^ RETAIL_THUNK_XOR,
                    false,
                )
            } else if is_in_executable_section(debug_entry, &sections) {
                (
                    debug_entry,
                    kernel_thunk_addr_encoded ^ DEBUG_THUNK_XOR,
                    true,
                )
            } else {
                return Err(XbeError::InvalidEntryPoint {
                    retail: retail_entry,
                    debug: debug_entry,
                });
            };

        let (title_id, title_name) =
            parse_certificate(&bytes, base_addr, header_file_end, &sections, cert_addr)?;
        let tls = parse_tls(&bytes, base_addr, header_file_end, &sections, tls_addr)?;
        let kernel_imports = parse_kernel_thunks(
            &bytes,
            base_addr,
            header_file_end,
            &sections,
            thunk_table_va,
        )?;

        Ok(Self {
            bytes,
            base_addr,
            size_of_headers,
            size_of_image,
            entry_point_va,
            is_debug,
            sections,
            kernel_imports,
            tls,
            title_id,
            title_name,
        })
    }

    #[must_use]
    pub fn base_addr(&self) -> u32 {
        self.base_addr
    }

    #[must_use]
    pub fn size_of_image(&self) -> u32 {
        self.size_of_image
    }

    #[must_use]
    pub fn entry_point_va(&self) -> u32 {
        self.entry_point_va
    }

    #[must_use]
    pub fn is_debug(&self) -> bool {
        self.is_debug
    }

    #[must_use]
    pub fn sections(&self) -> &[XbeSection] {
        &self.sections
    }

    #[must_use]
    pub fn section_by_name(&self, name: &str) -> Option<&XbeSection> {
        self.sections.iter().find(|s| s.name == name)
    }

    /// Translates a virtual address inside headers or a section's raw data to a file offset.
    #[must_use]
    pub fn va_to_offset(&self, va: u32) -> Option<usize> {
        let header_file_end = (self.size_of_headers as usize).min(self.bytes.len());
        va_to_offset_in(
            self.bytes.len(),
            self.base_addr,
            header_file_end,
            &self.sections,
            va,
        )
    }

    /// Returns a slice of `len` bytes starting at virtual address `va` if mapped in the file.
    #[must_use]
    pub fn slice_va(&self, va: u32, len: usize) -> Option<&[u8]> {
        let header_file_end = (self.size_of_headers as usize).min(self.bytes.len());
        slice_va_in(
            &self.bytes,
            self.base_addr,
            header_file_end,
            &self.sections,
            va,
            len,
        )
    }

    #[must_use]
    pub fn raw_bytes(&self) -> &[u8] {
        &self.bytes
    }

    #[must_use]
    pub fn kernel_imports(&self) -> &[KernelImport] {
        &self.kernel_imports
    }

    #[must_use]
    pub fn tls(&self) -> Option<&XbeTls> {
        self.tls.as_ref()
    }

    #[must_use]
    pub fn title_id(&self) -> u32 {
        self.title_id
    }

    #[must_use]
    pub fn title_name(&self) -> &str {
        &self.title_name
    }
}

fn read_u32_le(bytes: &[u8], offset: usize) -> u32 {
    let raw: [u8; 4] = bytes[offset..offset + 4]
        .try_into()
        .expect("caller verified bounds");
    u32::from_le_bytes(raw)
}

fn read_u16_le(bytes: &[u8], offset: usize) -> u16 {
    let raw: [u8; 2] = bytes[offset..offset + 2]
        .try_into()
        .expect("caller verified bounds");
    u16::from_le_bytes(raw)
}

fn va_to_offset_header(file_len: usize, base_addr: u32, header_file_end: usize, va: u32) -> Option<usize> {
    if va >= base_addr {
        let rel = (va - base_addr) as usize;
        if rel < header_file_end && rel < file_len {
            return Some(rel);
        }
    }
    None
}

fn va_to_offset_in(
    file_len: usize,
    base_addr: u32,
    header_file_end: usize,
    sections: &[XbeSection],
    va: u32,
) -> Option<usize> {
    if let Some(off) = va_to_offset_header(file_len, base_addr, header_file_end, va) {
        return Some(off);
    }

    for sec in sections {
        if va >= sec.vaddr {
            let rel = va - sec.vaddr;
            if rel < sec.raw_size {
                let off = (sec.raw_addr as usize).checked_add(rel as usize)?;
                if off < file_len {
                    return Some(off);
                }
            }
        }
    }

    None
}

fn slice_va_in<'a>(
    bytes: &'a [u8],
    base_addr: u32,
    header_file_end: usize,
    sections: &[XbeSection],
    va: u32,
    len: usize,
) -> Option<&'a [u8]> {
    if va >= base_addr {
        let rel = (va - base_addr) as usize;
        if rel < header_file_end || (len == 0 && rel == header_file_end) {
            let end = rel.checked_add(len)?;
            if end <= header_file_end && end <= bytes.len() {
                return bytes.get(rel..end);
            }
        }
    }

    for sec in sections {
        if va >= sec.vaddr {
            let rel = va - sec.vaddr;
            let raw_size = sec.raw_size as usize;
            let rel_usize = rel as usize;
            if rel_usize < raw_size || (len == 0 && rel_usize == raw_size) {
                let off = (sec.raw_addr as usize).checked_add(rel_usize)?;
                let end = off.checked_add(len)?;
                let sec_raw_end = (sec.raw_addr as usize).checked_add(raw_size)?;
                if end <= sec_raw_end && end <= bytes.len() {
                    return bytes.get(off..end);
                }
            }
        }
    }

    None
}

fn read_cstr_va(
    bytes: &[u8],
    base_addr: u32,
    header_file_end: usize,
    sections: &[XbeSection],
    va: u32,
) -> Option<String> {
    if va == 0 {
        return Some(String::new());
    }
    let start = va_to_offset_in(bytes.len(), base_addr, header_file_end, sections, va)?;
    let tail = bytes.get(start..)?;
    let nul = tail.iter().position(|&b| b == 0).unwrap_or(tail.len());
    Some(String::from_utf8_lossy(&tail[..nul]).into_owned())
}

fn parse_sections(
    bytes: &[u8],
    base_addr: u32,
    header_file_end: usize,
    num_sections: u32,
    section_headers_addr: u32,
) -> Result<Vec<XbeSection>, XbeError> {
    let table_len = (num_sections as usize)
        .checked_mul(SECTION_HEADER_SIZE)
        .ok_or(XbeError::InvalidSectionTable {
            va: section_headers_addr,
            count: num_sections,
        })?;

    if num_sections == 0 {
        return Ok(Vec::new());
    }

    let table_start = va_to_offset_header(bytes.len(), base_addr, header_file_end, section_headers_addr)
        .ok_or(XbeError::InvalidSectionTable {
            va: section_headers_addr,
            count: num_sections,
        })?;
    let table_end = table_start
        .checked_add(table_len)
        .filter(|&end| end <= bytes.len())
        .ok_or(XbeError::InvalidSectionTable {
            va: section_headers_addr,
            count: num_sections,
        })?;
    let table = &bytes[table_start..table_end];

    let mut sections = Vec::with_capacity(num_sections as usize);
    for i in 0..num_sections as usize {
        let base = i * SECTION_HEADER_SIZE;
        let flags = read_u32_le(table, base);
        let vaddr = read_u32_le(table, base + 0x04);
        let vsize = read_u32_le(table, base + 0x08);
        let raw_addr = read_u32_le(table, base + 0x0C);
        let raw_size = read_u32_le(table, base + 0x10);
        let name_addr = read_u32_le(table, base + 0x14);

        let name = read_cstr_va(bytes, base_addr, header_file_end, &[], name_addr)
            .unwrap_or_default();

        let raw_end = (raw_addr as usize)
            .checked_add(raw_size as usize)
            .ok_or_else(|| XbeError::SectionOutOfBounds {
                name: name.clone(),
                raw_addr,
                raw_size,
                file_len: bytes.len(),
            })?;
        if raw_end > bytes.len() {
            return Err(XbeError::SectionOutOfBounds {
                name,
                raw_addr,
                raw_size,
                file_len: bytes.len(),
            });
        }

        sections.push(XbeSection {
            name,
            flags,
            vaddr,
            vsize,
            raw_addr,
            raw_size,
        });
    }

    Ok(sections)
}

fn is_in_executable_section(va: u32, sections: &[XbeSection]) -> bool {
    sections.iter().any(|sec| {
        (sec.flags & SECTION_FLAG_EXECUTABLE) != 0
            && va >= sec.vaddr
            && (va - sec.vaddr) < sec.vsize
    })
}

fn parse_certificate(
    bytes: &[u8],
    base_addr: u32,
    header_file_end: usize,
    sections: &[XbeSection],
    cert_addr: u32,
) -> Result<(u32, String), XbeError> {
    if cert_addr == 0 {
        return Ok((0, String::new()));
    }

    let cert = slice_va_in(bytes, base_addr, header_file_end, sections, cert_addr, CERT_MIN_LEN)
        .ok_or(XbeError::InvalidHeaderField {
            field: "certificate",
            va: cert_addr,
        })?;

    let title_id = read_u32_le(cert, CERT_OFF_TITLE_ID);
    let mut utf16 = Vec::with_capacity(CERT_TITLE_NAME_CHARS);
    for i in 0..CERT_TITLE_NAME_CHARS {
        let ch = read_u16_le(cert, CERT_OFF_TITLE_NAME + i * 2);
        if ch == 0 {
            break;
        }
        utf16.push(ch);
    }
    let title_name = String::from_utf16_lossy(&utf16);
    Ok((title_id, title_name))
}

fn parse_tls(
    bytes: &[u8],
    base_addr: u32,
    header_file_end: usize,
    sections: &[XbeSection],
    tls_addr: u32,
) -> Result<Option<XbeTls>, XbeError> {
    if tls_addr == 0 {
        return Ok(None);
    }

    let tls = slice_va_in(bytes, base_addr, header_file_end, sections, tls_addr, TLS_DIR_LEN)
        .ok_or(XbeError::InvalidHeaderField {
            field: "tls",
            va: tls_addr,
        })?;

    Ok(Some(XbeTls {
        data_start: read_u32_le(tls, 0x00),
        data_end: read_u32_le(tls, 0x04),
        index_va: read_u32_le(tls, 0x08),
        callback_va: read_u32_le(tls, 0x0C),
        zero_fill_size: read_u32_le(tls, 0x10),
        characteristics: read_u32_le(tls, 0x14),
    }))
}

fn parse_kernel_thunks(
    bytes: &[u8],
    base_addr: u32,
    header_file_end: usize,
    sections: &[XbeSection],
    thunk_table_va: u32,
) -> Result<Vec<KernelImport>, XbeError> {
    if thunk_table_va == 0 {
        return Ok(Vec::new());
    }

    let mut imports = Vec::new();
    let mut slot_va = thunk_table_va;

    loop {
        let entry_bytes = slice_va_in(bytes, base_addr, header_file_end, sections, slot_va, 4)
            .ok_or(XbeError::InvalidKernelThunkTable { va: slot_va })?;
        let entry = read_u32_le(entry_bytes, 0);
        if entry == 0 {
            break;
        }
        if (entry & THUNK_ORDINAL_MASK) != 0 {
            let ordinal = (entry & !THUNK_ORDINAL_MASK) as u16;
            imports.push(KernelImport {
                thunk_slot_va: slot_va,
                ordinal,
                name: xboxkrnl_ordinal_name(ordinal),
            });
        }
        slot_va = slot_va
            .checked_add(4)
            .ok_or(XbeError::InvalidKernelThunkTable { va: slot_va })?;
    }

    Ok(imports)
}

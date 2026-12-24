//! XACT WaveBank (`.xwb`) header reader supporting `"WBND"` LE v1..v3 banks.

use std::fmt;

/// Magic bytes at the start of an Xbox XACT WaveBank file.
const XWB_MAGIC: &[u8; 4] = b"WBND";

/// Byte size of one `WAVEBANKENTRY` record in standard v1..v3 entry metadata tables.
const XWB_ENTRY_SIZE: usize = 24;

/// A single wave entry inside an `.xwb` bank.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XwbEntry {
    pub flags: u32,
    pub format_tag: u32,
    pub channels: u16,
    pub sample_rate: u32,
    pub block_align: u16,
    pub offset: u32,
    pub length: u32,
    pub loop_start: u32,
    pub loop_length: u32,
}

/// Parsed `.xwb` WaveBank header and entry table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XwbBank {
    pub version: u32,
    pub bank_name: String,
    pub entries: Vec<XwbEntry>,
}

/// Errors returned while parsing an `.xwb` WaveBank header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum XwbError {
    TruncatedHeader {
        expected: usize,
        actual: usize,
    },
    BadMagic([u8; 4]),
    UnsupportedVersion(u32),
    InvalidSegment {
        name: &'static str,
        offset: u32,
        length: u32,
        data_len: usize,
    },
    InvalidEntryTable {
        entry_count: u32,
        entry_size: usize,
        segment_len: usize,
    },
}

impl fmt::Display for XwbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TruncatedHeader { expected, actual } => {
                write!(
                    f,
                    "truncated XWB header: expected at least {expected} bytes, got {actual}"
                )
            }
            Self::BadMagic(magic) => write!(f, "invalid XWB magic: {magic:?}"),
            Self::UnsupportedVersion(ver) => write!(f, "unsupported XWB version: {ver}"),
            Self::InvalidSegment {
                name,
                offset,
                length,
                data_len,
            } => write!(
                f,
                "invalid XWB {name} segment ({offset}..+{length}) for buffer of {data_len} bytes"
            ),
            Self::InvalidEntryTable {
                entry_count,
                entry_size,
                segment_len,
            } => write!(
                f,
                "invalid XWB entry table: {entry_count} entries * {entry_size} bytes > {segment_len} bytes"
            ),
        }
    }
}

impl std::error::Error for XwbError {}

#[inline]
fn read_u32_le(data: &[u8], offset: usize) -> Result<u32, XwbError> {
    let end = offset.checked_add(4).ok_or(XwbError::TruncatedHeader {
        expected: usize::MAX,
        actual: data.len(),
    })?;
    let bytes: [u8; 4] = data
        .get(offset..end)
        .and_then(|s| s.try_into().ok())
        .ok_or(XwbError::TruncatedHeader {
            expected: end,
            actual: data.len(),
        })?;
    Ok(u32::from_le_bytes(bytes))
}

#[inline]
fn read_segment<'a>(
    data: &'a [u8],
    name: &'static str,
    offset: u32,
    length: u32,
) -> Result<&'a [u8], XwbError> {
    let start = offset as usize;
    let end = start.checked_add(length as usize).ok_or(XwbError::InvalidSegment {
        name,
        offset,
        length,
        data_len: data.len(),
    })?;
    data.get(start..end).ok_or(XwbError::InvalidSegment {
        name,
        offset,
        length,
        data_len: data.len(),
    })
}

fn parse_cstr(bytes: &[u8]) -> String {
    let len = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..len]).into_owned()
}

/// Parses an `.xwb` WaveBank header (`"WBND"` LE, versions 1..=3).
pub fn parse_xwb_header(data: &[u8]) -> Result<XwbBank, XwbError> {
    if data.len() < 40 {
        return Err(XwbError::TruncatedHeader {
            expected: 40,
            actual: data.len(),
        });
    }

    let magic: [u8; 4] = data[0..4].try_into().expect("slice len is 4");
    if &magic != XWB_MAGIC {
        return Err(XwbError::BadMagic(magic));
    }

    let version = read_u32_le(data, 4)?;
    if !(1..=3).contains(&version) {
        return Err(XwbError::UnsupportedVersion(version));
    }

    // Header segment descriptors: (offset, length) pairs starting at byte 8.
    let bank_data_off = read_u32_le(data, 8)?;
    let bank_data_len = read_u32_le(data, 12)?;
    let meta_off = read_u32_le(data, 16)?;
    let meta_len = read_u32_le(data, 20)?;

    let bank_data = read_segment(data, "BankData", bank_data_off, bank_data_len)?;
    let meta_data = read_segment(data, "EntryMetaData", meta_off, meta_len)?;

    // BankData layout:
    //   0..4: dwFlags
    //   4..8: dwEntryCount
    //   8..:  szBankName (16 bytes in v1, 64 bytes in v2/v3)
    let name_len = if version == 1 { 16 } else { 64 };
    let min_bank_data_len = 8 + name_len;
    if bank_data.len() < min_bank_data_len {
        return Err(XwbError::InvalidSegment {
            name: "BankData",
            offset: bank_data_off,
            length: bank_data_len,
            data_len: data.len(),
        });
    }

    let _bank_flags = read_u32_le(bank_data, 0)?;
    let entry_count = read_u32_le(bank_data, 4)?;
    let bank_name = parse_cstr(&bank_data[8..8 + name_len]);

    let entry_size = if bank_data.len() >= min_bank_data_len + 4 {
        let reported = read_u32_le(bank_data, min_bank_data_len)? as usize;
        if reported >= XWB_ENTRY_SIZE {
            reported
        } else {
            XWB_ENTRY_SIZE
        }
    } else {
        XWB_ENTRY_SIZE
    };

    let required_meta = (entry_count as usize)
        .checked_mul(entry_size)
        .ok_or(XwbError::InvalidEntryTable {
            entry_count,
            entry_size,
            segment_len: meta_data.len(),
        })?;
    if required_meta > meta_data.len() {
        return Err(XwbError::InvalidEntryTable {
            entry_count,
            entry_size,
            segment_len: meta_data.len(),
        });
    }

    let mut entries = Vec::with_capacity(entry_count as usize);
    for i in 0..(entry_count as usize) {
        let base = i * entry_size;
        let rec = &meta_data[base..base + XWB_ENTRY_SIZE];
        let flags = u32::from_le_bytes(rec[0..4].try_into().expect("4 bytes"));
        let packed_format = u32::from_le_bytes(rec[4..8].try_into().expect("4 bytes"));
        let offset = u32::from_le_bytes(rec[8..12].try_into().expect("4 bytes"));
        let length = u32::from_le_bytes(rec[12..16].try_into().expect("4 bytes"));
        let loop_start = u32::from_le_bytes(rec[16..20].try_into().expect("4 bytes"));
        let loop_length = u32::from_le_bytes(rec[20..24].try_into().expect("4 bytes"));

        // Standard WAVEBANKMINIWAVEFORMAT bit layout:
        //   bits  0..2  : format_tag (2 bits)
        //   bits  2..5  : channels (3 bits)
        //   bits  5..23 : sample_rate (18 bits)
        //   bits 23..31 : block_align (8 bits)
        let format_tag = packed_format & 0x3;
        let channels = ((packed_format >> 2) & 0x7) as u16;
        let sample_rate = (packed_format >> 5) & 0x3_FFFF;
        let block_align = ((packed_format >> 23) & 0xFF) as u16;

        entries.push(XwbEntry {
            flags,
            format_tag,
            channels,
            sample_rate,
            block_align,
            offset,
            length,
            loop_start,
            loop_length,
        });
    }

    Ok(XwbBank {
        version,
        bank_name,
        entries,
    })
}

impl XwbBank {
    /// Parses an `.xwb` WaveBank header (`"WBND"` LE, versions 1..=3).
    pub fn parse_xwb_header(data: &[u8]) -> Result<Self, XwbError> {
        parse_xwb_header(data)
    }
}

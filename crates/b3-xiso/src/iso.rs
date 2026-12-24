use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};

use thiserror::Error;

use crate::vfs::{normalize_rel_path, normalize_xbox_path};

pub const XISO_SECTOR_SIZE: u64 = 0x800;
pub const XISO_MAGIC_OFFSET: u64 = 0x10000;
pub const XISO_MAGIC: &[u8; 20] = b"MICROSOFT*XBOX*MEDIA";
pub const XISO_ATTR_DIRECTORY: u8 = 0x10;

const SUPERBLOCK_SIZE: usize = 28; // 20-byte magic + root_dir_sector (u32) + root_dir_size (u32)
const DIR_ENTRY_HEADER_SIZE: usize = 14;
const PADDING_SENTINEL: u16 = 0xFFFF;

#[derive(Debug, Error)]
pub enum XisoError {
    #[error("invalid XISO magic at offset 0x10000")]
    InvalidMagic,
    #[error("entry not found: {0}")]
    EntryNotFound(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("corrupt XISO directory: {0}")]
    CorruptDirectory(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XisoEntry {
    pub path: String,
    pub start_sector: u32,
    pub size: u32,
    pub attributes: u8,
    pub is_dir: bool,
}

pub struct XisoReader<R: Read + Seek> {
    reader: R,
    entries: Vec<XisoEntry>,
    index: HashMap<String, usize>,
}

impl<R: Read + Seek> XisoReader<R> {
    pub fn open(mut reader: R) -> Result<Self, XisoError> {
        reader.seek(SeekFrom::Start(XISO_MAGIC_OFFSET))?;
        let mut header = [0u8; SUPERBLOCK_SIZE];
        reader.read_exact(&mut header)?;

        if &header[0..20] != XISO_MAGIC {
            return Err(XisoError::InvalidMagic);
        }

        let root_dir_sector = u32::from_le_bytes(header[20..24].try_into().unwrap());
        let root_dir_size = u32::from_le_bytes(header[24..28].try_into().unwrap());

        let mut entries = Vec::new();
        let mut visited_dirs = HashSet::new();
        parse_directory(
            &mut reader,
            root_dir_sector,
            root_dir_size,
            "",
            &mut entries,
            &mut visited_dirs,
        )?;

        entries.sort_by(|a, b| a.path.cmp(&b.path));
        let index = entries
            .iter()
            .enumerate()
            .map(|(i, e)| (e.path.clone(), i))
            .collect();

        Ok(Self {
            reader,
            entries,
            index,
        })
    }

    pub fn entries(&self) -> &[XisoEntry] {
        &self.entries
    }

    pub fn find(&self, xbox_path: &str) -> Option<&XisoEntry> {
        let rel = match normalize_xbox_path(xbox_path) {
            Some((_drive, rel)) => rel,
            None => normalize_rel_path(xbox_path),
        };
        let &idx = self.index.get(&rel)?;
        self.entries.get(idx)
    }

    pub fn read_range(
        &mut self,
        entry: &XisoEntry,
        offset: u64,
        buf: &mut [u8],
    ) -> Result<usize, XisoError> {
        if entry.is_dir {
            return Err(XisoError::CorruptDirectory(format!(
                "cannot read directory entry: {}",
                entry.path
            )));
        }
        if buf.is_empty() || offset >= u64::from(entry.size) {
            return Ok(0);
        }

        let remaining = u64::from(entry.size) - offset;
        let to_read = remaining.min(buf.len() as u64) as usize;
        let abs_offset = u64::from(entry.start_sector)
            .checked_mul(XISO_SECTOR_SIZE)
            .and_then(|base| base.checked_add(offset))
            .ok_or_else(|| XisoError::CorruptDirectory("file offset overflow".to_string()))?;

        self.reader.seek(SeekFrom::Start(abs_offset))?;
        self.reader.read_exact(&mut buf[..to_read])?;
        Ok(to_read)
    }

    pub fn read_all(&mut self, xbox_path: &str) -> Result<Vec<u8>, XisoError> {
        let entry = self
            .find(xbox_path)
            .ok_or_else(|| XisoError::EntryNotFound(xbox_path.to_string()))?
            .clone();
        let mut buf = vec![0u8; entry.size as usize];
        self.read_range(&entry, 0, &mut buf)?;
        Ok(buf)
    }
}

fn parse_directory<R: Read + Seek>(
    reader: &mut R,
    sector: u32,
    size: u32,
    prefix: &str,
    entries: &mut Vec<XisoEntry>,
    visited_dirs: &mut HashSet<(u32, u32)>,
) -> Result<(), XisoError> {
    if size == 0 {
        return Ok(());
    }
    if !visited_dirs.insert((sector, size)) {
        return Err(XisoError::CorruptDirectory(format!(
            "directory cycle detected at sector {sector} (size {size})"
        )));
    }

    let table_offset = u64::from(sector)
        .checked_mul(XISO_SECTOR_SIZE)
        .ok_or_else(|| XisoError::CorruptDirectory("directory offset overflow".to_string()))?;

    reader.seek(SeekFrom::Start(table_offset))?;
    let mut table = vec![0u8; size as usize];
    reader.read_exact(&mut table)?;

    let mut stack = vec![0usize];
    let mut visited_offsets = HashSet::new();
    let mut subdirs = Vec::new();

    while let Some(off) = stack.pop() {
        if off + DIR_ENTRY_HEADER_SIZE > table.len() {
            return Err(XisoError::CorruptDirectory(format!(
                "entry offset {off} out of bounds (table size {})",
                table.len()
            )));
        }
        if !visited_offsets.insert(off) {
            return Err(XisoError::CorruptDirectory(format!(
                "cycle detected at directory entry offset {off}"
            )));
        }

        let left = u16::from_le_bytes([table[off], table[off + 1]]);
        let right = u16::from_le_bytes([table[off + 2], table[off + 3]]);

        if left == PADDING_SENTINEL && right == PADDING_SENTINEL {
            continue;
        }

        let start_sector = u32::from_le_bytes(table[off + 4..off + 8].try_into().unwrap());
        let file_size = u32::from_le_bytes(table[off + 8..off + 12].try_into().unwrap());
        let attributes = table[off + 12];
        let name_len = table[off + 13] as usize;

        let name_start = off + DIR_ENTRY_HEADER_SIZE;
        let name_end = name_start + name_len;
        if name_end > table.len() {
            return Err(XisoError::CorruptDirectory(format!(
                "entry name at offset {off} overflows table (len {name_len}, table size {})",
                table.len()
            )));
        }

        if name_len > 0 {
            let raw_name = String::from_utf8_lossy(&table[name_start..name_end]);
            let norm_name = raw_name.replace('\\', "/").to_ascii_lowercase();
            let full_path = if prefix.is_empty() {
                norm_name
            } else {
                format!("{prefix}/{norm_name}")
            };
            let is_dir = (attributes & XISO_ATTR_DIRECTORY) != 0;

            entries.push(XisoEntry {
                path: full_path.clone(),
                start_sector,
                size: file_size,
                attributes,
                is_dir,
            });

            if is_dir && file_size > 0 {
                subdirs.push((start_sector, file_size, full_path));
            }
        }

        if right != 0 && right != PADDING_SENTINEL {
            stack.push(usize::from(right) * 4);
        }
        if left != 0 && left != PADDING_SENTINEL {
            stack.push(usize::from(left) * 4);
        }
    }

    for (sub_sector, sub_size, sub_prefix) in subdirs {
        parse_directory(
            reader,
            sub_sector,
            sub_size,
            &sub_prefix,
            entries,
            visited_dirs,
        )?;
    }

    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::io::Cursor;

    #[derive(Default)]
    struct DirNode {
        files: BTreeMap<String, Vec<u8>>,
        dirs: BTreeMap<String, DirNode>,
    }

    enum RawEntry {
        File { name: String, data: Vec<u8> },
        Dir { name: String, node: DirNode },
    }

    impl RawEntry {
        fn name(&self) -> &str {
            match self {
                RawEntry::File { name, .. } | RawEntry::Dir { name, .. } => name,
            }
        }
    }

    fn align_up(value: usize, align: usize) -> usize {
        value.div_ceil(align) * align
    }

    fn pad_to_sector(buf: &mut Vec<u8>, fill: u8) {
        let sector = XISO_SECTOR_SIZE as usize;
        let rem = buf.len() % sector;
        if rem != 0 {
            buf.resize(buf.len() + (sector - rem), fill);
        }
    }

    fn emit_directory(img: &mut Vec<u8>, node: DirNode) -> (u32, u32) {
        let mut items = Vec::new();
        for (name, data) in node.files {
            items.push(RawEntry::File { name, data });
        }
        for (name, sub) in node.dirs {
            items.push(RawEntry::Dir { name, node: sub });
        }
        items.sort_by(|a, b| a.name().to_ascii_lowercase().cmp(&b.name().to_ascii_lowercase()));

        // Emit children first so we know their start sectors and sizes.
        let mut meta: Vec<(String, u32, u32, u8)> = Vec::new();
        for item in items {
            match item {
                RawEntry::File { name, data } => {
                    pad_to_sector(img, 0);
                    let start_sector = (img.len() as u64 / XISO_SECTOR_SIZE) as u32;
                    let size = data.len() as u32;
                    img.extend_from_slice(&data);
                    pad_to_sector(img, 0);
                    meta.push((name, start_sector, size, 0));
                }
                RawEntry::Dir { name, node } => {
                    let (sub_sector, sub_size) = emit_directory(img, node);
                    meta.push((name, sub_sector, sub_size, XISO_ATTR_DIRECTORY));
                }
            }
        }

        // Precompute 4-byte-aligned offsets for each entry in the directory table.
        let mut offsets = Vec::with_capacity(meta.len());
        let mut cursor = 0usize;
        for (name, _, _, _) in &meta {
            offsets.push(cursor);
            let entry_len = DIR_ENTRY_HEADER_SIZE + name.len();
            cursor = align_up(cursor + entry_len, 4);
        }

        // Fill table with 0xFF to verify parser ignores 0xFFFF padding.
        let table_size = align_up(cursor.max(16), XISO_SECTOR_SIZE as usize);
        let mut table = vec![0xFFu8; table_size];

        if !meta.is_empty() {
            // Simple linear chain using right pointers (root at offset 0).
            for (i, (name, start_sector, size, attrs)) in meta.iter().enumerate() {
                let off = offsets[i];
                let left: u16 = 0;
                let right: u16 = if i + 1 < meta.len() {
                    (offsets[i + 1] / 4) as u16
                } else {
                    0
                };
                table[off..off + 2].copy_from_slice(&left.to_le_bytes());
                table[off + 2..off + 4].copy_from_slice(&right.to_le_bytes());
                table[off + 4..off + 8].copy_from_slice(&start_sector.to_le_bytes());
                table[off + 8..off + 12].copy_from_slice(&size.to_le_bytes());
                table[off + 12] = *attrs;
                table[off + 13] = name.len() as u8;
                table[off + 14..off + 14 + name.len()].copy_from_slice(name.as_bytes());
            }
        }

        pad_to_sector(img, 0);
        let dir_sector = (img.len() as u64 / XISO_SECTOR_SIZE) as u32;
        img.extend_from_slice(&table);
        (dir_sector, table_size as u32)
    }

    pub(crate) fn build_synthetic_xiso(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut root = DirNode::default();
        for (path, data) in files {
            let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
            let mut cur = &mut root;
            for dir in &parts[..parts.len() - 1] {
                cur = cur.dirs.entry((*dir).to_string()).or_default();
            }
            if let Some(file_name) = parts.last() {
                cur.files.insert((*file_name).to_string(), data.to_vec());
            }
        }

        // Reserve space past the superblock sector.
        let mut img = vec![0u8; (XISO_MAGIC_OFFSET + XISO_SECTOR_SIZE) as usize];
        let (root_sector, root_size) = emit_directory(&mut img, root);

        let magic_off = XISO_MAGIC_OFFSET as usize;
        img[magic_off..magic_off + 20].copy_from_slice(XISO_MAGIC);
        img[magic_off + 20..magic_off + 24].copy_from_slice(&root_sector.to_le_bytes());
        img[magic_off + 24..magic_off + 28].copy_from_slice(&root_size.to_le_bytes());
        img
    }

    #[test]
    fn parses_xiso_tree_ignores_ff_padding_and_resolves_case_insensitive_xbox_paths() {
        let img = build_synthetic_xiso(&[
            ("default.xbe", b"XBEH_MOCK"),
            ("Tracks/Waterfr1.xmv", b"XMV_DATA"),
        ]);
        let mut xiso = XisoReader::open(Cursor::new(img)).unwrap();
        assert_eq!(xiso.entries().len(), 3); // 1 dir + 2 files
        assert_eq!(xiso.read_all(r"d:\TRACKS\waterfr1.xmv").unwrap(), b"XMV_DATA");
        assert_eq!(xiso.read_all(r"\??\D:\DEFAULT.XBE").unwrap(), b"XBEH_MOCK");
        assert_eq!(
            xiso.read_all(r"\Device\CdRom0\Tracks\waterfr1.xmv")
                .unwrap(),
            b"XMV_DATA"
        );
    }

    #[test]
    fn read_range_reads_partial_slices_and_clamps_to_eof() {
        let img = build_synthetic_xiso(&[("data.bin", b"0123456789ABCDEF")]);
        let mut xiso = XisoReader::open(Cursor::new(img)).unwrap();
        let entry = xiso.find(r"D:\data.bin").unwrap().clone();

        let mut buf = [0u8; 4];
        let n = xiso.read_range(&entry, 4, &mut buf).unwrap();
        assert_eq!(n, 4);
        assert_eq!(&buf, b"4567");

        let mut tail = [0u8; 8];
        let n = xiso.read_range(&entry, 12, &mut tail).unwrap();
        assert_eq!(n, 4);
        assert_eq!(&tail[..4], b"CDEF");

        assert_eq!(xiso.read_range(&entry, 16, &mut tail).unwrap(), 0);
    }

    #[test]
    fn rejects_invalid_magic() {
        let bad = vec![0u8; (XISO_MAGIC_OFFSET + XISO_SECTOR_SIZE) as usize];
        let err = XisoReader::open(Cursor::new(bad)).err().unwrap();
        assert!(matches!(err, XisoError::InvalidMagic));
    }

    #[test]
    fn detects_directory_entry_cycle() {
        let mut img = build_synthetic_xiso(&[("a.bin", b"abc")]);
        let magic_off = XISO_MAGIC_OFFSET as usize;
        let root_sector = u32::from_le_bytes(img[magic_off + 20..magic_off + 24].try_into().unwrap());
        let dir_off = (u64::from(root_sector) * XISO_SECTOR_SIZE) as usize;
        // Point right child back to offset 0 (unit 0 would mean none, so use a second node).
        // Create node 1 at offset 20 pointing back to node 1 (offset 20 / 4 = 5).
        let self_ref: u16 = 5;
        img[dir_off + 2..dir_off + 4].copy_from_slice(&self_ref.to_le_bytes());
        img[dir_off + 20..dir_off + 22].copy_from_slice(&self_ref.to_le_bytes());
        img[dir_off + 22..dir_off + 24].copy_from_slice(&0u16.to_le_bytes());
        img[dir_off + 32] = 0; // attributes
        img[dir_off + 33] = 1; // name_len
        img[dir_off + 34] = b'b';

        let err = XisoReader::open(Cursor::new(img)).err().unwrap();
        assert!(matches!(err, XisoError::CorruptDirectory(_)));
    }
}

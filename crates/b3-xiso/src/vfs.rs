use std::fs::{self, File, OpenOptions};
use std::io::{Error, ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::iso::{XISO_ATTR_DIRECTORY, XisoEntry, XisoError, XisoReader};

/// Normalizes an Xbox path such as `\??\D:\foo/bar`, `\Device\CdRom0\foo\bar`,
/// or `d:\TRACKS\waterfr1.xmv` into `(DRIVE_UPPER, lowercase_slash_rel_path)`.
pub fn normalize_xbox_path(raw: &str) -> Option<(char, String)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    let unified = trimmed.replace('\\', "/");
    let lower = unified.to_ascii_lowercase();

    // Strip NT object manager prefix `\??\` (now `/??/`).
    let rest = if let Some(after) = lower.strip_prefix("/??/") {
        &unified[unified.len() - after.len()..]
    } else {
        unified.as_str()
    };

    let rest_lower = rest.to_ascii_lowercase();

    // Handle `\Device\CdRom0\...` -> drive `D`.
    if rest_lower == "/device/cdrom0" {
        return Some(('D', String::new()));
    }
    if let Some(after) = rest_lower.strip_prefix("/device/cdrom0/") {
        let rel = normalize_rel_path(&rest[rest.len() - after.len()..]);
        return Some(('D', rel));
    }

    // Handle `<drive>:\...` or `<drive>:/...` or `<drive>:`.
    let bytes = rest.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let drive = (bytes[0] as char).to_ascii_uppercase();
        let after_drive = &rest[2..];
        if !after_drive.is_empty() && !after_drive.starts_with('/') {
            return None;
        }
        return Some((drive, normalize_rel_path(after_drive)));
    }

    None
}

pub(crate) fn normalize_rel_path(raw: &str) -> String {
    let mut parts: Vec<String> = Vec::new();
    for segment in raw.replace('\\', "/").split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other.to_ascii_lowercase()),
        }
    }
    parts.join("/")
}

enum ReadOnlySource {
    Iso(Mutex<XisoReader<File>>),
    Dir(PathBuf),
}

pub struct VirtualFileSystem {
    d_drive: Option<ReadOnlySource>,
    t_drive: Option<PathBuf>,
    u_drive: Option<PathBuf>,
    z_drive: Option<PathBuf>,
}

impl Default for VirtualFileSystem {
    fn default() -> Self {
        Self::new()
    }
}

impl VirtualFileSystem {
    pub fn new() -> Self {
        Self {
            d_drive: None,
            t_drive: None,
            u_drive: None,
            z_drive: None,
        }
    }

    pub fn mount_d_iso(&mut self, path: impl AsRef<Path>) -> Result<(), XisoError> {
        let file = File::open(path)?;
        let reader = XisoReader::open(file)?;
        self.d_drive = Some(ReadOnlySource::Iso(Mutex::new(reader)));
        Ok(())
    }

    pub fn mount_d_dir(&mut self, path: impl AsRef<Path>) -> Result<(), XisoError> {
        let p = path.as_ref().to_path_buf();
        if !p.is_dir() {
            return Err(XisoError::EntryNotFound(p.display().to_string()));
        }
        self.d_drive = Some(ReadOnlySource::Dir(p));
        Ok(())
    }

    pub fn mount_t_dir(&mut self, path: impl AsRef<Path>) -> Result<(), XisoError> {
        let p = path.as_ref().to_path_buf();
        fs::create_dir_all(&p)?;
        self.t_drive = Some(p);
        Ok(())
    }

    pub fn mount_u_dir(&mut self, path: impl AsRef<Path>) -> Result<(), XisoError> {
        let p = path.as_ref().to_path_buf();
        fs::create_dir_all(&p)?;
        self.u_drive = Some(p);
        Ok(())
    }

    pub fn mount_z_dir(&mut self, path: impl AsRef<Path>) -> Result<(), XisoError> {
        let p = path.as_ref().to_path_buf();
        fs::create_dir_all(&p)?;
        self.z_drive = Some(p);
        Ok(())
    }

    pub fn exists(&self, xbox_path: &str) -> bool {
        let Some((drive, rel)) = normalize_xbox_path(xbox_path) else {
            return false;
        };
        match drive {
            'D' => match &self.d_drive {
                Some(ReadOnlySource::Iso(iso)) => {
                    if rel.is_empty() {
                        return true;
                    }
                    let guard = iso.lock().unwrap_or_else(|e| e.into_inner());
                    guard.find(&rel).is_some()
                }
                Some(ReadOnlySource::Dir(root)) => resolve_host_path(root, &rel, true).is_some(),
                None => false,
            },
            'T' => self
                .t_drive
                .as_deref()
                .is_some_and(|root| resolve_host_path(root, &rel, true).is_some()),
            'U' => self
                .u_drive
                .as_deref()
                .is_some_and(|root| resolve_host_path(root, &rel, true).is_some()),
            'Z' => self
                .z_drive
                .as_deref()
                .is_some_and(|root| resolve_host_path(root, &rel, true).is_some()),
            _ => false,
        }
    }

    pub fn file_size(&self, xbox_path: &str) -> Option<u64> {
        let (drive, rel) = normalize_xbox_path(xbox_path)?;
        match drive {
            'D' => match &self.d_drive {
                Some(ReadOnlySource::Iso(iso)) => {
                    let guard = iso.lock().unwrap_or_else(|e| e.into_inner());
                    let entry = guard.find(&rel)?;
                    if entry.is_dir {
                        None
                    } else {
                        Some(u64::from(entry.size))
                    }
                }
                Some(ReadOnlySource::Dir(root)) => {
                    let p = resolve_host_path(root, &rel, true)?;
                    let meta = fs::metadata(p).ok()?;
                    if meta.is_file() {
                        Some(meta.len())
                    } else {
                        None
                    }
                }
                None => None,
            },
            'T' | 'U' | 'Z' => {
                let root = self.writable_dir(drive)?;
                let p = resolve_host_path(root, &rel, true)?;
                let meta = fs::metadata(p).ok()?;
                if meta.is_file() {
                    Some(meta.len())
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    pub fn is_dir(&self, xbox_path: &str) -> bool {
        let Some((drive, rel)) = normalize_xbox_path(xbox_path) else {
            return false;
        };
        match drive {
            'D' => match &self.d_drive {
                Some(ReadOnlySource::Iso(iso)) => {
                    if rel.is_empty() {
                        return true;
                    }
                    let guard = iso.lock().unwrap_or_else(|e| e.into_inner());
                    guard.find(&rel).is_some_and(|e| e.is_dir)
                }
                Some(ReadOnlySource::Dir(root)) => {
                    resolve_host_path(root, &rel, true).is_some_and(|p| p.is_dir())
                }
                None => false,
            },
            'T' | 'U' | 'Z' => self
                .writable_dir(drive)
                .and_then(|root| resolve_host_path(root, &rel, true))
                .is_some_and(|p| p.is_dir()),
            _ => false,
        }
    }

    pub fn read_range(
        &self,
        xbox_path: &str,
        offset: u64,
        buf: &mut [u8],
    ) -> Result<usize, XisoError> {
        let (drive, rel) = normalize_xbox_path(xbox_path)
            .ok_or_else(|| XisoError::EntryNotFound(xbox_path.to_string()))?;
        match drive {
            'D' => match &self.d_drive {
                Some(ReadOnlySource::Iso(iso)) => {
                    let mut guard = iso.lock().unwrap_or_else(|e| e.into_inner());
                    let entry = guard
                        .find(&rel)
                        .ok_or_else(|| XisoError::EntryNotFound(xbox_path.to_string()))?
                        .clone();
                    guard.read_range(&entry, offset, buf)
                }
                Some(ReadOnlySource::Dir(root)) => {
                    read_host_range(root, &rel, xbox_path, offset, buf)
                }
                None => Err(XisoError::EntryNotFound(xbox_path.to_string())),
            },
            'T' | 'U' | 'Z' => {
                let root = self
                    .writable_dir(drive)
                    .ok_or_else(|| XisoError::EntryNotFound(xbox_path.to_string()))?;
                read_host_range(root, &rel, xbox_path, offset, buf)
            }
            _ => Err(XisoError::EntryNotFound(xbox_path.to_string())),
        }
    }

    pub fn read_all(&self, xbox_path: &str) -> Result<Vec<u8>, XisoError> {
        let (drive, rel) = normalize_xbox_path(xbox_path)
            .ok_or_else(|| XisoError::EntryNotFound(xbox_path.to_string()))?;
        match drive {
            'D' => match &self.d_drive {
                Some(ReadOnlySource::Iso(iso)) => {
                    let mut guard = iso.lock().unwrap_or_else(|e| e.into_inner());
                    guard.read_all(&rel)
                }
                Some(ReadOnlySource::Dir(root)) => {
                    let p = resolve_host_path(root, &rel, true)
                        .ok_or_else(|| XisoError::EntryNotFound(xbox_path.to_string()))?;
                    Ok(fs::read(p)?)
                }
                None => Err(XisoError::EntryNotFound(xbox_path.to_string())),
            },
            'T' | 'U' | 'Z' => {
                let root = self
                    .writable_dir(drive)
                    .ok_or_else(|| XisoError::EntryNotFound(xbox_path.to_string()))?;
                let p = resolve_host_path(root, &rel, true)
                    .ok_or_else(|| XisoError::EntryNotFound(xbox_path.to_string()))?;
                Ok(fs::read(p)?)
            }
            _ => Err(XisoError::EntryNotFound(xbox_path.to_string())),
        }
    }

    pub fn write_all(&self, xbox_path: &str, data: &[u8]) -> Result<(), XisoError> {
        let host_path = self.resolve_writable_target(xbox_path)?;
        if let Some(parent) = host_path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(host_path, data)?;
        Ok(())
    }

    pub fn create_dir(&self, xbox_path: &str) -> Result<(), XisoError> {
        let (drive, rel) = normalize_xbox_path(xbox_path)
            .ok_or_else(|| XisoError::EntryNotFound(xbox_path.to_string()))?;
        if drive == 'D' {
            return Err(XisoError::Io(Error::new(
                ErrorKind::PermissionDenied,
                "D:\\ is read-only",
            )));
        }
        let root = self
            .writable_dir(drive)
            .ok_or_else(|| XisoError::EntryNotFound(xbox_path.to_string()))?;
        let host_path = if rel.is_empty() {
            root.to_path_buf()
        } else {
            resolve_host_path(root, &rel, false)
                .ok_or_else(|| XisoError::EntryNotFound(xbox_path.to_string()))?
        };
        fs::create_dir_all(host_path)?;
        Ok(())
    }

    pub fn write_range(&self, xbox_path: &str, offset: u64, data: &[u8]) -> Result<(), XisoError> {
        let host_path = self.resolve_writable_target(xbox_path)?;
        if let Some(parent) = host_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(host_path)?;
        file.seek(SeekFrom::Start(offset))?;
        file.write_all(data)?;
        Ok(())
    }

    pub fn list_dir(&self, xbox_path: &str) -> Result<Vec<XisoEntry>, XisoError> {
        let (drive, rel) = normalize_xbox_path(xbox_path)
            .ok_or_else(|| XisoError::EntryNotFound(xbox_path.to_string()))?;
        match drive {
            'D' => match &self.d_drive {
                Some(ReadOnlySource::Iso(iso)) => {
                    let guard = iso.lock().unwrap_or_else(|e| e.into_inner());
                    if !rel.is_empty() && !guard.find(&rel).is_some_and(|e| e.is_dir) {
                        return Err(XisoError::EntryNotFound(xbox_path.to_string()));
                    }
                    let prefix = if rel.is_empty() {
                        String::new()
                    } else {
                        format!("{rel}/")
                    };
                    let mut out: Vec<XisoEntry> = guard
                        .entries()
                        .iter()
                        .filter(|e| {
                            if prefix.is_empty() {
                                !e.path.contains('/')
                            } else if let Some(rest) = e.path.strip_prefix(&prefix) {
                                !rest.is_empty() && !rest.contains('/')
                            } else {
                                false
                            }
                        })
                        .cloned()
                        .collect();
                    out.sort_by(|a, b| a.path.cmp(&b.path));
                    Ok(out)
                }
                Some(ReadOnlySource::Dir(root)) => list_host_dir(root, &rel, xbox_path),
                None => Err(XisoError::EntryNotFound(xbox_path.to_string())),
            },
            'T' | 'U' | 'Z' => {
                let root = self
                    .writable_dir(drive)
                    .ok_or_else(|| XisoError::EntryNotFound(xbox_path.to_string()))?;
                list_host_dir(root, &rel, xbox_path)
            }
            _ => Err(XisoError::EntryNotFound(xbox_path.to_string())),
        }
    }

    fn writable_dir(&self, drive: char) -> Option<&Path> {
        match drive {
            'T' => self.t_drive.as_deref(),
            'U' => self.u_drive.as_deref(),
            'Z' => self.z_drive.as_deref(),
            _ => None,
        }
    }

    fn resolve_writable_target(&self, xbox_path: &str) -> Result<PathBuf, XisoError> {
        let (drive, rel) = normalize_xbox_path(xbox_path)
            .ok_or_else(|| XisoError::EntryNotFound(xbox_path.to_string()))?;
        if drive == 'D' {
            return Err(XisoError::Io(Error::new(
                ErrorKind::PermissionDenied,
                "D:\\ is read-only",
            )));
        }
        let root = self
            .writable_dir(drive)
            .ok_or_else(|| XisoError::EntryNotFound(xbox_path.to_string()))?;
        if rel.is_empty() {
            return Err(XisoError::Io(Error::new(
                ErrorKind::InvalidInput,
                "cannot write to drive root",
            )));
        }
        resolve_host_path(root, &rel, false)
            .ok_or_else(|| XisoError::EntryNotFound(xbox_path.to_string()))
    }
}

fn resolve_host_path(root: &Path, rel: &str, must_exist: bool) -> Option<PathBuf> {
    if rel.is_empty() {
        return Some(root.to_path_buf());
    }
    let mut cur = root.to_path_buf();
    for part in rel.split('/').filter(|s| !s.is_empty()) {
        let direct = cur.join(part);
        if direct.exists() {
            cur = direct;
            continue;
        }
        if cur.is_dir() {
            let mut matched = None;
            if let Ok(read_dir) = fs::read_dir(&cur) {
                for entry in read_dir.flatten() {
                    if let Some(name) = entry.file_name().to_str()
                        && name.eq_ignore_ascii_case(part)
                    {
                        matched = Some(entry.path());
                        break;
                    }
                }
            }
            if let Some(found) = matched {
                cur = found;
                continue;
            }
        }
        if must_exist {
            return None;
        }
        cur.push(part);
    }
    Some(cur)
}

fn read_host_range(
    root: &Path,
    rel: &str,
    xbox_path: &str,
    offset: u64,
    buf: &mut [u8],
) -> Result<usize, XisoError> {
    let p = resolve_host_path(root, rel, true)
        .ok_or_else(|| XisoError::EntryNotFound(xbox_path.to_string()))?;
    let mut file = File::open(p)?;
    if buf.is_empty() {
        return Ok(0);
    }
    file.seek(SeekFrom::Start(offset))?;
    let mut total = 0usize;
    while total < buf.len() {
        let n = file.read(&mut buf[total..])?;
        if n == 0 {
            break;
        }
        total += n;
    }
    Ok(total)
}

fn list_host_dir(root: &Path, rel: &str, xbox_path: &str) -> Result<Vec<XisoEntry>, XisoError> {
    let dir_path = resolve_host_path(root, rel, true)
        .ok_or_else(|| XisoError::EntryNotFound(xbox_path.to_string()))?;
    if !dir_path.is_dir() {
        return Err(XisoError::EntryNotFound(xbox_path.to_string()));
    }
    let mut out = Vec::new();
    for entry in fs::read_dir(dir_path)? {
        let entry = entry?;
        let meta = entry.metadata()?;
        let is_dir = meta.is_dir();
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        let full_path = if rel.is_empty() {
            name
        } else {
            format!("{rel}/{name}")
        };
        let size = if is_dir {
            0
        } else {
            u32::try_from(meta.len()).unwrap_or(u32::MAX)
        };
        let attributes = if is_dir { XISO_ATTR_DIRECTORY } else { 0 };
        out.push(XisoEntry {
            path: full_path,
            start_sector: 0,
            size,
            attributes,
            is_dir,
        });
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::iso::tests::build_synthetic_xiso;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn make_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("b3_xiso_{label}_{}_{nanos}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn normalizes_xbox_paths() {
        assert_eq!(
            normalize_xbox_path(r"\??\D:\foo/bar"),
            Some(('D', "foo/bar".to_string()))
        );
        assert_eq!(
            normalize_xbox_path(r"\Device\CdRom0\foo\bar"),
            Some(('D', "foo/bar".to_string()))
        );
        assert_eq!(
            normalize_xbox_path(r"d:\TRACKS\waterfr1.xmv"),
            Some(('D', "tracks/waterfr1.xmv".to_string()))
        );
        assert_eq!(
            normalize_xbox_path(r"t:\save\profile.dat"),
            Some(('T', "save/profile.dat".to_string()))
        );
        assert_eq!(
            normalize_xbox_path(r"Z:/cache/"),
            Some(('Z', "cache".to_string()))
        );
        assert_eq!(normalize_xbox_path("relative/no/drive"), None);
    }

    #[test]
    fn vfs_mounts_iso_and_rw_t_and_z_dirs() {
        let tmp = make_temp_dir("vfs");
        let iso_path = tmp.join("test.iso");
        let t_dir = tmp.join("t");
        let z_dir = tmp.join("z");

        let img = build_synthetic_xiso(&[
            ("default.xbe", b"XBEH_MOCK"),
            ("Tracks/Waterfr1.xmv", b"XMV_DATA"),
        ]);
        fs::write(&iso_path, img).unwrap();

        let mut vfs = VirtualFileSystem::new();
        vfs.mount_d_iso(&iso_path).unwrap();
        vfs.mount_t_dir(&t_dir).unwrap();
        vfs.mount_z_dir(&z_dir).unwrap();

        // Verify Send + Sync
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<VirtualFileSystem>();

        // D:\ read-only ISO operations
        assert!(vfs.exists(r"D:\default.xbe"));
        assert!(vfs.exists(r"\Device\CdRom0\TRACKS\waterfr1.xmv"));
        assert!(vfs.is_dir(r"d:\tracks"));
        assert!(!vfs.is_dir(r"d:\default.xbe"));
        assert_eq!(vfs.file_size(r"D:\default.xbe"), Some(9));
        assert_eq!(vfs.read_all(r"d:\TRACKS\waterfr1.xmv").unwrap(), b"XMV_DATA");

        let mut partial = [0u8; 3];
        assert_eq!(
            vfs.read_range(r"d:\default.xbe", 5, &mut partial).unwrap(),
            3
        );
        assert_eq!(&partial, b"MOC");

        let root_list = vfs.list_dir(r"D:\").unwrap();
        assert_eq!(root_list.len(), 2);

        // Writing to D:\ is denied.
        assert!(vfs.write_all(r"D:\nope.bin", b"fail").is_err());

        // T:\ read/write operations
        vfs.write_all(r"T:\Save\slot0.bin", b"HELLO_WORLD").unwrap();
        assert!(vfs.exists(r"t:\save\SLOT0.BIN"));
        assert_eq!(vfs.file_size(r"T:\save\slot0.bin"), Some(11));
        assert_eq!(vfs.read_all(r"T:\SAVE\slot0.bin").unwrap(), b"HELLO_WORLD");

        vfs.write_range(r"T:\save\slot0.bin", 6, b"XBOX!").unwrap();
        assert_eq!(vfs.read_all(r"T:\save\slot0.bin").unwrap(), b"HELLO_XBOX!");

        let t_list = vfs.list_dir(r"T:\save").unwrap();
        assert_eq!(t_list.len(), 1);
        assert_eq!(t_list[0].path, "save/slot0.bin");

        // Z:\ read/write operations
        vfs.write_all(r"Z:\tmp.dat", b"CACHE").unwrap();
        assert_eq!(vfs.read_all(r"z:\TMP.DAT").unwrap(), b"CACHE");

        let _ = fs::remove_dir_all(&tmp);
    }
}

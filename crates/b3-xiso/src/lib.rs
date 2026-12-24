//! Pure-Rust XISO image reader and `D:\` / `T:\` / `Z:\` virtual file system.

mod iso;
mod vfs;

pub use iso::{
    XISO_ATTR_DIRECTORY, XISO_MAGIC, XISO_MAGIC_OFFSET, XISO_SECTOR_SIZE, XisoEntry, XisoError,
    XisoReader,
};
pub use vfs::{VirtualFileSystem, normalize_xbox_path};

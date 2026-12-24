//! Xbox kernel file, directory, and symbolic-link I/O ordinal shims over `VirtualFileSystem`.

use std::sync::Arc;

use b3_runtime::{
    Abi, DispatchTable, GuestMemory, MemFault, read_stack_arg, return_with_abi,
};

use crate::state::{
    KernelObject, NTSTATUS_INVALID_HANDLE, NTSTATUS_INVALID_PARAMETER,
    NTSTATUS_OBJECT_NAME_NOT_FOUND, NTSTATUS_SUCCESS, XboxKernelState,
};

// Additional NTSTATUS codes used by file and directory I/O.
const NTSTATUS_END_OF_FILE: u32 = 0xC000_0011;
const NTSTATUS_ACCESS_DENIED: u32 = 0xC000_0022;
const NTSTATUS_NO_MORE_FILES: u32 = 0x8000_0006;

// CreateDisposition values for NtCreateFile.
const FILE_SUPERSEDE: u32 = 0;
const FILE_OPEN: u32 = 1;
const FILE_CREATE: u32 = 2;
const FILE_OPEN_IF: u32 = 3;
const FILE_OVERWRITE: u32 = 4;
const FILE_OVERWRITE_IF: u32 = 5;

// CreateOptions / OpenOptions flags.
const FILE_DIRECTORY_FILE: u32 = 0x0000_0001;

// IO_STATUS_BLOCK.Information values for NtCreateFile / NtOpenFile.
const FILE_SUPERSEDED: u32 = 0;
const FILE_OPENED: u32 = 1;
const FILE_CREATED: u32 = 2;
const FILE_OVERWRITTEN: u32 = 3;
const FILE_DOES_NOT_EXIST: u32 = 5;

// FILE_INFORMATION_CLASS values.
const FILE_DIRECTORY_INFORMATION: u32 = 1;
const FILE_STANDARD_INFORMATION: u32 = 5;
const FILE_POSITION_INFORMATION: u32 = 14;
const FILE_NETWORK_OPEN_INFORMATION: u32 = 34;

// FS_INFORMATION_CLASS values.
const FILE_FS_SIZE_INFORMATION: u32 = 3;
const FILE_FS_DEVICE_INFORMATION: u32 = 4;
const FILE_FS_ATTRIBUTE_INFORMATION: u32 = 5;

// File attribute constants.
const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0000_0010;
const FILE_ATTRIBUTE_NORMAL: u32 = 0x0000_0080;

// Kernel export ordinals handled in this module.
const ORD_IO_CREATE_SYMBOLIC_LINK: u16 = 67;
const ORD_IO_DELETE_SYMBOLIC_LINK: u16 = 69;
const ORD_NT_CLOSE: u16 = 187;
const ORD_NT_CREATE_FILE: u16 = 190;
const ORD_NT_FLUSH_BUFFERS_FILE: u16 = 198;
const ORD_NT_OPEN_FILE: u16 = 202;
const ORD_NT_QUERY_DIRECTORY_FILE: u16 = 207;
const ORD_NT_QUERY_INFORMATION_FILE: u16 = 211;
const ORD_NT_QUERY_VOLUME_INFORMATION_FILE: u16 = 218;
const ORD_NT_READ_FILE: u16 = 219;
const ORD_NT_SET_INFORMATION_FILE: u16 = 226;
const ORD_NT_WRITE_FILE: u16 = 236;
const ORD_OB_REFERENCE_OBJECT_BY_HANDLE: u16 = 246;
const ORD_OBF_DEREFERENCE_OBJECT: u16 = 250;

/// Reads a guest `ANSI_STRING { Length: u16, MaximumLength: u16, Buffer: u32 }`.
fn read_ansi_string(mem: &GuestMemory, ansi_str_va: u32) -> Result<String, MemFault> {
    if ansi_str_va == 0 {
        return Ok(String::new());
    }
    let length = mem.read_u16(ansi_str_va)? as usize;
    let buf_va = mem.read_u32(ansi_str_va.wrapping_add(4))?;
    if length == 0 || buf_va == 0 {
        return Ok(String::new());
    }
    let mut bytes = vec![0u8; length];
    mem.read_bytes(buf_va, &mut bytes)?;
    if let Some(nul) = bytes.iter().position(|&b| b == 0) {
        bytes.truncate(nul);
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Reads retail Xbox 12-byte `OBJECT_ATTRIBUTES`:
/// `{ RootDirectory: u32 (+0x00), ObjectName: u32 (+0x04), Attributes: u32 (+0x08) }`
/// and resolves the path through `kernel.symlinks` to a VFS path (`D:\`, `T:\`, `Z:\`).
fn read_and_resolve_object_attributes(
    mem: &GuestMemory,
    kernel: &XboxKernelState,
    obj_attr_va: u32,
) -> Result<Option<String>, MemFault> {
    if obj_attr_va == 0 {
        return Ok(None);
    }
    let root_handle = mem.read_u32(obj_attr_va)?;
    let name_ptr = mem.read_u32(obj_attr_va.wrapping_add(4))?;
    if name_ptr == 0 {
        return Ok(None);
    }
    let raw_name = read_ansi_string(mem, name_ptr)?;
    if raw_name.is_empty() {
        return Ok(None);
    }

    let combined = if root_handle != 0
        && !raw_name.starts_with('\\')
        && !raw_name.starts_with('/')
        && !(raw_name.len() >= 2 && raw_name.as_bytes()[1] == b':')
    {
        if let Some(prim) = kernel.get_handle(root_handle) {
            let guard = prim.state.lock().unwrap();
            if let KernelObject::File { path, .. } = &*guard {
                let sep = if path.ends_with('\\') || path.ends_with('/') {
                    ""
                } else {
                    "\\"
                };
                format!("{path}{sep}{raw_name}")
            } else {
                raw_name
            }
        } else {
            raw_name
        }
    } else {
        raw_name
    };

    Ok(Some(resolve_xbox_device_path(kernel, &combined)))
}

/// Resolves symlinks (up to a small hop limit) and maps Xbox NT device prefixes to drive letters.
fn resolve_xbox_device_path(kernel: &XboxKernelState, raw: &str) -> String {
    let mut current = raw.to_string();
    for _ in 0..4 {
        let next = kernel.resolve_symlink(&current);
        if next == current {
            break;
        }
        current = next;
    }

    let lower = current.to_ascii_lowercase();
    let mappings: &[(&str, &str)] = &[
        (r"\device\cdrom0", r"D:"),
        (r"\device\harddisk0\partition1\tdata\4541005b", r"T:"),
        (r"\device\harddisk0\partition1", r"T:"),
        (r"\device\harddisk0\partition2", r"Z:"),
    ];

    for &(prefix, drive) in mappings {
        if lower == prefix {
            return format!(r"{drive}\");
        }
        if let Some(rest) = lower.strip_prefix(prefix)
            && (rest.starts_with('\\') || rest.starts_with('/'))
        {
            return format!("{drive}{}", &current[prefix.len()..]);
        }
    }

    current
}

fn write_io_status_block(
    mem: &GuestMemory,
    iosb_va: u32,
    status: u32,
    information: u32,
) -> Result<(), MemFault> {
    if iosb_va != 0 {
        mem.write_u32(iosb_va, status)?;
        mem.write_u32(iosb_va.wrapping_add(4), information)?;
    }
    Ok(())
}

fn signal_optional_event(kernel: &XboxKernelState, event_handle: u32) {
    if event_handle == 0 {
        return;
    }
    if let Some(prim) = kernel.get_handle(event_handle) {
        let mut guard = prim.state.lock().unwrap();
        if let KernelObject::Event { signaled, .. } = &mut *guard {
            *signaled = true;
            prim.cvar.notify_all();
        }
    }
}

fn is_writable_drive(path: &str) -> bool {
    let upper = path.to_ascii_uppercase();
    upper.starts_with("T:")
        || upper.starts_with("U:")
        || upper.starts_with("Z:")
        || upper.starts_with(r"\??\T:")
        || upper.starts_with(r"\??\U:")
        || upper.starts_with(r"\??\Z:")
}

fn is_cdrom_drive(path: &str) -> bool {
    let upper = path.to_ascii_uppercase();
    upper.starts_with("D:")
        || upper.starts_with(r"\??\D:")
        || upper.starts_with(r"\DEVICE\CDROM0")
}

fn read_i64(mem: &GuestMemory, va: u32) -> Result<i64, MemFault> {
    let mut buf = [0u8; 8];
    mem.read_bytes(va, &mut buf)?;
    Ok(i64::from_le_bytes(buf))
}

fn write_i64(mem: &GuestMemory, va: u32, value: i64) -> Result<(), MemFault> {
    mem.write_bytes(va, &value.to_le_bytes())
}

fn zero_guest(mem: &GuestMemory, va: u32, len: usize) -> Result<(), MemFault> {
    if len == 0 || va == 0 {
        return Ok(());
    }
    let zeros = vec![0u8; len];
    mem.write_bytes(va, &zeros)
}

fn matches_mask(name: &str, mask: &str) -> bool {
    if mask.is_empty() || mask == "*" || mask == "*.*" {
        return true;
    }
    wildcard_match(
        name.to_ascii_lowercase().as_bytes(),
        mask.to_ascii_lowercase().as_bytes(),
    )
}

fn wildcard_match(text: &[u8], pattern: &[u8]) -> bool {
    let (mut ti, mut pi) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti = 0usize;

    while ti < text.len() {
        if pi < pattern.len() && (pattern[pi] == b'?' || pattern[pi] == text[ti]) {
            ti += 1;
            pi += 1;
        } else if pi < pattern.len() && pattern[pi] == b'*' {
            star_pi = Some(pi);
            pi += 1;
            star_ti = ti;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }

    while pi < pattern.len() && pattern[pi] == b'*' {
        pi += 1;
    }
    pi == pattern.len()
}

fn open_or_create_file(
    mem: &GuestMemory,
    kernel: &XboxKernelState,
    file_handle_ptr: u32,
    obj_attr_va: u32,
    iosb_va: u32,
    disposition: u32,
    options: u32,
) -> Result<u32, MemFault> {
    if file_handle_ptr == 0 || obj_attr_va == 0 {
        return Ok(NTSTATUS_INVALID_PARAMETER);
    }

    let Some(resolved) = read_and_resolve_object_attributes(mem, kernel, obj_attr_va)? else {
        write_io_status_block(mem, iosb_va, NTSTATUS_OBJECT_NAME_NOT_FOUND, FILE_DOES_NOT_EXIST)?;
        return Ok(NTSTATUS_OBJECT_NAME_NOT_FOUND);
    };

    let exists = kernel.vfs.exists(&resolved);
    let wants_dir = (options & FILE_DIRECTORY_FILE) != 0;
    let writable = is_writable_drive(&resolved);

    let (is_dir, info) = match disposition {
        FILE_OPEN => {
            if !exists {
                write_io_status_block(
                    mem,
                    iosb_va,
                    NTSTATUS_OBJECT_NAME_NOT_FOUND,
                    FILE_DOES_NOT_EXIST,
                )?;
                return Ok(NTSTATUS_OBJECT_NAME_NOT_FOUND);
            }
            (kernel.vfs.is_dir(&resolved), FILE_OPENED)
        }
        FILE_OVERWRITE => {
            if !exists {
                write_io_status_block(
                    mem,
                    iosb_va,
                    NTSTATUS_OBJECT_NAME_NOT_FOUND,
                    FILE_DOES_NOT_EXIST,
                )?;
                return Ok(NTSTATUS_OBJECT_NAME_NOT_FOUND);
            }
            let dir = kernel.vfs.is_dir(&resolved);
            if !dir && writable {
                let _ = kernel.vfs.write_all(&resolved, &[]);
            } else if !dir && !writable {
                write_io_status_block(mem, iosb_va, NTSTATUS_ACCESS_DENIED, 0)?;
                return Ok(NTSTATUS_ACCESS_DENIED);
            }
            (dir, FILE_OVERWRITTEN)
        }
        FILE_CREATE => {
            if !writable {
                if !exists {
                    write_io_status_block(
                        mem,
                        iosb_va,
                        NTSTATUS_OBJECT_NAME_NOT_FOUND,
                        FILE_DOES_NOT_EXIST,
                    )?;
                    return Ok(NTSTATUS_OBJECT_NAME_NOT_FOUND);
                }
                (kernel.vfs.is_dir(&resolved), FILE_OPENED)
            } else if wants_dir {
                if kernel.vfs.create_dir(&resolved).is_err() {
                    write_io_status_block(mem, iosb_va, NTSTATUS_ACCESS_DENIED, 0)?;
                    return Ok(NTSTATUS_ACCESS_DENIED);
                }
                (true, FILE_CREATED)
            } else {
                if kernel.vfs.write_all(&resolved, &[]).is_err() {
                    write_io_status_block(mem, iosb_va, NTSTATUS_ACCESS_DENIED, 0)?;
                    return Ok(NTSTATUS_ACCESS_DENIED);
                }
                (false, FILE_CREATED)
            }
        }
        FILE_OPEN_IF => {
            if exists {
                (kernel.vfs.is_dir(&resolved), FILE_OPENED)
            } else if !writable {
                write_io_status_block(
                    mem,
                    iosb_va,
                    NTSTATUS_OBJECT_NAME_NOT_FOUND,
                    FILE_DOES_NOT_EXIST,
                )?;
                return Ok(NTSTATUS_OBJECT_NAME_NOT_FOUND);
            } else if wants_dir {
                if kernel.vfs.create_dir(&resolved).is_err() {
                    write_io_status_block(mem, iosb_va, NTSTATUS_ACCESS_DENIED, 0)?;
                    return Ok(NTSTATUS_ACCESS_DENIED);
                }
                (true, FILE_CREATED)
            } else {
                if kernel.vfs.write_all(&resolved, &[]).is_err() {
                    write_io_status_block(mem, iosb_va, NTSTATUS_ACCESS_DENIED, 0)?;
                    return Ok(NTSTATUS_ACCESS_DENIED);
                }
                (false, FILE_CREATED)
            }
        }
        FILE_SUPERSEDE | FILE_OVERWRITE_IF => {
            let info_code = if exists {
                if disposition == FILE_SUPERSEDE {
                    FILE_SUPERSEDED
                } else {
                    FILE_OVERWRITTEN
                }
            } else {
                FILE_CREATED
            };
            if !writable {
                if !exists {
                    write_io_status_block(
                        mem,
                        iosb_va,
                        NTSTATUS_OBJECT_NAME_NOT_FOUND,
                        FILE_DOES_NOT_EXIST,
                    )?;
                    return Ok(NTSTATUS_OBJECT_NAME_NOT_FOUND);
                }
                (kernel.vfs.is_dir(&resolved), FILE_OPENED)
            } else if wants_dir {
                if kernel.vfs.create_dir(&resolved).is_err() {
                    write_io_status_block(mem, iosb_va, NTSTATUS_ACCESS_DENIED, 0)?;
                    return Ok(NTSTATUS_ACCESS_DENIED);
                }
                (true, info_code)
            } else {
                if kernel.vfs.write_all(&resolved, &[]).is_err() {
                    write_io_status_block(mem, iosb_va, NTSTATUS_ACCESS_DENIED, 0)?;
                    return Ok(NTSTATUS_ACCESS_DENIED);
                }
                (false, info_code)
            }
        }
        _ => {
            if !exists {
                write_io_status_block(
                    mem,
                    iosb_va,
                    NTSTATUS_OBJECT_NAME_NOT_FOUND,
                    FILE_DOES_NOT_EXIST,
                )?;
                return Ok(NTSTATUS_OBJECT_NAME_NOT_FOUND);
            }
            (kernel.vfs.is_dir(&resolved), FILE_OPENED)
        }
    };

    let handle = kernel.insert_handle(KernelObject::File {
        path: resolved,
        cursor: 0,
        is_dir,
    });
    mem.write_u32(file_handle_ptr, handle)?;
    write_io_status_block(mem, iosb_va, NTSTATUS_SUCCESS, info)?;
    Ok(NTSTATUS_SUCCESS)
}

/// Registers all 14 Xbox kernel file, directory, and symbolic-link I/O ordinal handlers.
pub fn register(table: &mut DispatchTable, kernel: Arc<XboxKernelState>) {
    // NtCreateFile (187): stdcall(9) = 36 bytes
    // (FileHandle, DesiredAccess, ObjectAttributes, IoStatusBlock, AllocationSize,
    //  FileAttributes, ShareAccess, CreateDisposition, CreateOptions)
    {
        let k = Arc::clone(&kernel);
        table.register_native_symbol(
            format!("xboxkrnl::ordinal_{ORD_NT_CREATE_FILE}"),
            Arc::new(move |ctx, mem, _table| {
                let file_handle_ptr = read_stack_arg(ctx, mem, 0)?;
                let obj_attr_va = read_stack_arg(ctx, mem, 2)?;
                let iosb_va = read_stack_arg(ctx, mem, 3)?;
                let disposition = read_stack_arg(ctx, mem, 7)?;
                let options = read_stack_arg(ctx, mem, 8)?;

                let status = open_or_create_file(
                    mem,
                    &k,
                    file_handle_ptr,
                    obj_attr_va,
                    iosb_va,
                    disposition,
                    options,
                )?;
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 36 }, status)?;
                Ok(())
            }),
        );
    }

    // NtOpenFile (202): stdcall(6) = 24 bytes
    // (FileHandle, DesiredAccess, ObjectAttributes, IoStatusBlock, ShareAccess, OpenOptions)
    {
        let k = Arc::clone(&kernel);
        table.register_native_symbol(
            format!("xboxkrnl::ordinal_{ORD_NT_OPEN_FILE}"),
            Arc::new(move |ctx, mem, _table| {
                let file_handle_ptr = read_stack_arg(ctx, mem, 0)?;
                let obj_attr_va = read_stack_arg(ctx, mem, 2)?;
                let iosb_va = read_stack_arg(ctx, mem, 3)?;
                let options = read_stack_arg(ctx, mem, 5)?;

                let status = open_or_create_file(
                    mem,
                    &k,
                    file_handle_ptr,
                    obj_attr_va,
                    iosb_va,
                    FILE_OPEN,
                    options,
                )?;
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 24 }, status)?;
                Ok(())
            }),
        );
    }

    // NtReadFile (219): stdcall(8) = 32 bytes
    // (FileHandle, Event, ApcRoutine, ApcContext, IoStatusBlock, Buffer, Length, ByteOffset)
    {
        let k = Arc::clone(&kernel);
        table.register_native_symbol(
            format!("xboxkrnl::ordinal_{ORD_NT_READ_FILE}"),
            Arc::new(move |ctx, mem, _table| {
                let file_handle = read_stack_arg(ctx, mem, 0)?;
                let event_handle = read_stack_arg(ctx, mem, 1)?;
                let iosb_va = read_stack_arg(ctx, mem, 4)?;
                let buffer_va = read_stack_arg(ctx, mem, 5)?;
                let length = read_stack_arg(ctx, mem, 6)?;
                let byte_offset_va = read_stack_arg(ctx, mem, 7)?;

                let status = if let Some(prim) = k.get_handle(file_handle) {
                    let (path, cursor) = {
                        let guard = prim.state.lock().unwrap();
                        match &*guard {
                            KernelObject::File { path, cursor, .. } => (path.clone(), *cursor),
                            _ => {
                                return_with_abi(
                                    ctx,
                                    mem,
                                    Abi::Stdcall { stack_bytes: 32 },
                                    NTSTATUS_INVALID_HANDLE,
                                )?;
                                return Ok(());
                            }
                        }
                    };

                    let read_offset = if byte_offset_va != 0 {
                        let raw_off = read_i64(mem, byte_offset_va)?;
                        if raw_off >= 0 {
                            raw_off as u64
                        } else {
                            cursor
                        }
                    } else {
                        cursor
                    };

                    let mut buf = vec![0u8; length as usize];
                    match k.vfs.read_range(&path, read_offset, &mut buf) {
                        Ok(n) => {
                            if n > 0 && buffer_va != 0 {
                                mem.write_bytes(buffer_va, &buf[..n])?;
                            }
                            {
                                let mut guard = prim.state.lock().unwrap();
                                if let KernelObject::File { cursor, .. } = &mut *guard {
                                    *cursor = read_offset.saturating_add(n as u64);
                                }
                            }
                            let st = if length > 0 && n == 0 {
                                NTSTATUS_END_OF_FILE
                            } else {
                                NTSTATUS_SUCCESS
                            };
                            write_io_status_block(mem, iosb_va, st, n as u32)?;
                            signal_optional_event(&k, event_handle);
                            st
                        }
                        Err(_) => {
                            write_io_status_block(mem, iosb_va, NTSTATUS_OBJECT_NAME_NOT_FOUND, 0)?;
                            NTSTATUS_OBJECT_NAME_NOT_FOUND
                        }
                    }
                } else {
                    NTSTATUS_INVALID_HANDLE
                };

                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 32 }, status)?;
                Ok(())
            }),
        );
    }

    // NtWriteFile (236): stdcall(8) = 32 bytes
    // (FileHandle, Event, ApcRoutine, ApcContext, IoStatusBlock, Buffer, Length, ByteOffset)
    {
        let k = Arc::clone(&kernel);
        table.register_native_symbol(
            format!("xboxkrnl::ordinal_{ORD_NT_WRITE_FILE}"),
            Arc::new(move |ctx, mem, _table| {
                let file_handle = read_stack_arg(ctx, mem, 0)?;
                let event_handle = read_stack_arg(ctx, mem, 1)?;
                let iosb_va = read_stack_arg(ctx, mem, 4)?;
                let buffer_va = read_stack_arg(ctx, mem, 5)?;
                let length = read_stack_arg(ctx, mem, 6)?;
                let byte_offset_va = read_stack_arg(ctx, mem, 7)?;

                let status = if let Some(prim) = k.get_handle(file_handle) {
                    let (path, cursor) = {
                        let guard = prim.state.lock().unwrap();
                        match &*guard {
                            KernelObject::File { path, cursor, .. } => (path.clone(), *cursor),
                            _ => {
                                return_with_abi(
                                    ctx,
                                    mem,
                                    Abi::Stdcall { stack_bytes: 32 },
                                    NTSTATUS_INVALID_HANDLE,
                                )?;
                                return Ok(());
                            }
                        }
                    };

                    let write_offset = if byte_offset_va != 0 {
                        let raw_off = read_i64(mem, byte_offset_va)?;
                        if raw_off == -2 {
                            k.vfs.file_size(&path).unwrap_or(cursor)
                        } else if raw_off >= 0 {
                            raw_off as u64
                        } else {
                            cursor
                        }
                    } else {
                        cursor
                    };

                    let mut buf = vec![0u8; length as usize];
                    if length > 0 && buffer_va != 0 {
                        mem.read_bytes(buffer_va, &mut buf)?;
                    }

                    match k.vfs.write_range(&path, write_offset, &buf) {
                        Ok(()) => {
                            {
                                let mut guard = prim.state.lock().unwrap();
                                if let KernelObject::File { cursor, .. } = &mut *guard {
                                    *cursor = write_offset.saturating_add(u64::from(length));
                                }
                            }
                            write_io_status_block(mem, iosb_va, NTSTATUS_SUCCESS, length)?;
                            signal_optional_event(&k, event_handle);
                            NTSTATUS_SUCCESS
                        }
                        Err(_) => {
                            write_io_status_block(mem, iosb_va, NTSTATUS_ACCESS_DENIED, 0)?;
                            NTSTATUS_ACCESS_DENIED
                        }
                    }
                } else {
                    NTSTATUS_INVALID_HANDLE
                };

                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 32 }, status)?;
                Ok(())
            }),
        );
    }

    // NtClose (186): stdcall(1) = 4 bytes
    {
        let k = Arc::clone(&kernel);
        table.register_native_symbol(
            format!("xboxkrnl::ordinal_{ORD_NT_CLOSE}"),
            Arc::new(move |ctx, mem, _table| {
                let handle = read_stack_arg(ctx, mem, 0)?;
                let status = if k.close_handle(handle) {
                    NTSTATUS_SUCCESS
                } else {
                    NTSTATUS_INVALID_HANDLE
                };
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 4 }, status)?;
                Ok(())
            }),
        );
    }

    // NtQueryInformationFile (211): stdcall(5) = 20 bytes
    // (FileHandle, IoStatusBlock, FileInformation, Length, FileInformationClass)
    {
        let k = Arc::clone(&kernel);
        table.register_native_symbol(
            format!("xboxkrnl::ordinal_{ORD_NT_QUERY_INFORMATION_FILE}"),
            Arc::new(move |ctx, mem, _table| {
                let file_handle = read_stack_arg(ctx, mem, 0)?;
                let iosb_va = read_stack_arg(ctx, mem, 1)?;
                let info_va = read_stack_arg(ctx, mem, 2)?;
                let length = read_stack_arg(ctx, mem, 3)?;
                let info_class = read_stack_arg(ctx, mem, 4)?;

                let status = if let Some(prim) = k.get_handle(file_handle) {
                    let (path, cursor, is_dir) = {
                        let guard = prim.state.lock().unwrap();
                        match &*guard {
                            KernelObject::File {
                                path,
                                cursor,
                                is_dir,
                            } => (path.clone(), *cursor, *is_dir),
                            _ => {
                                return_with_abi(
                                    ctx,
                                    mem,
                                    Abi::Stdcall { stack_bytes: 20 },
                                    NTSTATUS_INVALID_HANDLE,
                                )?;
                                return Ok(());
                            }
                        }
                    };

                    if info_va == 0 {
                        NTSTATUS_INVALID_PARAMETER
                    } else {
                        let file_size = if is_dir {
                            0u64
                        } else {
                            k.vfs.file_size(&path).unwrap_or(0)
                        };
                        let written = match info_class {
                            FILE_STANDARD_INFORMATION => {
                                if length < 24 {
                                    return_with_abi(
                                        ctx,
                                        mem,
                                        Abi::Stdcall { stack_bytes: 20 },
                                        NTSTATUS_INVALID_PARAMETER,
                                    )?;
                                    return Ok(());
                                }
                                let alloc_size = file_size.div_ceil(2048) * 2048;
                                zero_guest(mem, info_va, 24)?;
                                write_i64(mem, info_va, alloc_size as i64)?;
                                write_i64(mem, info_va.wrapping_add(0x08), file_size as i64)?;
                                mem.write_u32(info_va.wrapping_add(0x10), 1)?;
                                mem.write_bytes(info_va.wrapping_add(0x14), &[0, u8::from(is_dir)])?;
                                24u32
                            }
                            FILE_POSITION_INFORMATION => {
                                if length < 8 {
                                    return_with_abi(
                                        ctx,
                                        mem,
                                        Abi::Stdcall { stack_bytes: 20 },
                                        NTSTATUS_INVALID_PARAMETER,
                                    )?;
                                    return Ok(());
                                }
                                write_i64(mem, info_va, cursor as i64)?;
                                8u32
                            }
                            FILE_NETWORK_OPEN_INFORMATION => {
                                if length < 56 {
                                    return_with_abi(
                                        ctx,
                                        mem,
                                        Abi::Stdcall { stack_bytes: 20 },
                                        NTSTATUS_INVALID_PARAMETER,
                                    )?;
                                    return Ok(());
                                }
                                let alloc_size = file_size.div_ceil(2048) * 2048;
                                let attrs = if is_dir {
                                    FILE_ATTRIBUTE_DIRECTORY
                                } else {
                                    FILE_ATTRIBUTE_NORMAL
                                };
                                zero_guest(mem, info_va, 56)?;
                                write_i64(mem, info_va.wrapping_add(0x20), alloc_size as i64)?;
                                write_i64(mem, info_va.wrapping_add(0x28), file_size as i64)?;
                                mem.write_u32(info_va.wrapping_add(0x30), attrs)?;
                                56u32
                            }
                            _ => {
                                zero_guest(mem, info_va, length as usize)?;
                                length
                            }
                        };
                        write_io_status_block(mem, iosb_va, NTSTATUS_SUCCESS, written)?;
                        NTSTATUS_SUCCESS
                    }
                } else {
                    NTSTATUS_INVALID_HANDLE
                };

                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 20 }, status)?;
                Ok(())
            }),
        );
    }

    // NtSetInformationFile (226): stdcall(5) = 20 bytes
    // (FileHandle, IoStatusBlock, FileInformation, Length, FileInformationClass)
    {
        let k = Arc::clone(&kernel);
        table.register_native_symbol(
            format!("xboxkrnl::ordinal_{ORD_NT_SET_INFORMATION_FILE}"),
            Arc::new(move |ctx, mem, _table| {
                let file_handle = read_stack_arg(ctx, mem, 0)?;
                let iosb_va = read_stack_arg(ctx, mem, 1)?;
                let info_va = read_stack_arg(ctx, mem, 2)?;
                let length = read_stack_arg(ctx, mem, 3)?;
                let info_class = read_stack_arg(ctx, mem, 4)?;

                let status = if let Some(prim) = k.get_handle(file_handle) {
                    let mut guard = prim.state.lock().unwrap();
                    match &mut *guard {
                        KernelObject::File { cursor, .. } => {
                            if info_class == FILE_POSITION_INFORMATION {
                                if info_va == 0 || length < 8 {
                                    NTSTATUS_INVALID_PARAMETER
                                } else {
                                    let pos = read_i64(mem, info_va)?;
                                    *cursor = pos.max(0) as u64;
                                    write_io_status_block(mem, iosb_va, NTSTATUS_SUCCESS, 0)?;
                                    NTSTATUS_SUCCESS
                                }
                            } else {
                                write_io_status_block(mem, iosb_va, NTSTATUS_SUCCESS, 0)?;
                                NTSTATUS_SUCCESS
                            }
                        }
                        _ => NTSTATUS_INVALID_HANDLE,
                    }
                } else {
                    NTSTATUS_INVALID_HANDLE
                };

                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 20 }, status)?;
                Ok(())
            }),
        );
    }

    // NtQueryVolumeInformationFile (218): stdcall(5) = 20 bytes
    // (FileHandle, IoStatusBlock, FsInformation, Length, FsInformationClass)
    {
        let k = Arc::clone(&kernel);
        table.register_native_symbol(
            format!("xboxkrnl::ordinal_{ORD_NT_QUERY_VOLUME_INFORMATION_FILE}"),
            Arc::new(move |ctx, mem, _table| {
                let file_handle = read_stack_arg(ctx, mem, 0)?;
                let iosb_va = read_stack_arg(ctx, mem, 1)?;
                let info_va = read_stack_arg(ctx, mem, 2)?;
                let length = read_stack_arg(ctx, mem, 3)?;
                let info_class = read_stack_arg(ctx, mem, 4)?;

                let status = if let Some(prim) = k.get_handle(file_handle) {
                    let path = {
                        let guard = prim.state.lock().unwrap();
                        match &*guard {
                            KernelObject::File { path, .. } => path.clone(),
                            _ => {
                                return_with_abi(
                                    ctx,
                                    mem,
                                    Abi::Stdcall { stack_bytes: 20 },
                                    NTSTATUS_INVALID_HANDLE,
                                )?;
                                return Ok(());
                            }
                        }
                    };
                    if info_va == 0 {
                        NTSTATUS_INVALID_PARAMETER
                    } else {
                        let written = match info_class {
                            FILE_FS_SIZE_INFORMATION => {
                                if length < 24 {
                                    return_with_abi(
                                        ctx,
                                        mem,
                                        Abi::Stdcall { stack_bytes: 20 },
                                        NTSTATUS_INVALID_PARAMETER,
                                    )?;
                                    return Ok(());
                                }
                                let total_units = 65536i64;
                                let avail_units = if is_cdrom_drive(&path) { 0i64 } else { 32768i64 };
                                write_i64(mem, info_va, total_units)?;
                                write_i64(mem, info_va.wrapping_add(0x08), avail_units)?;
                                mem.write_u32(info_va.wrapping_add(0x10), 32)?;
                                mem.write_u32(info_va.wrapping_add(0x14), 512)?;
                                24u32
                            }
                            FILE_FS_DEVICE_INFORMATION => {
                                if length < 8 {
                                    return_with_abi(
                                        ctx,
                                        mem,
                                        Abi::Stdcall { stack_bytes: 20 },
                                        NTSTATUS_INVALID_PARAMETER,
                                    )?;
                                    return Ok(());
                                }
                                let (dev_type, chars) = if is_cdrom_drive(&path) {
                                    (0x02u32, 0x01u32) // FILE_DEVICE_CD_ROM, FILE_REMOVABLE_MEDIA
                                } else {
                                    (0x07u32, 0x00u32) // FILE_DEVICE_DISK
                                };
                                mem.write_u32(info_va, dev_type)?;
                                mem.write_u32(info_va.wrapping_add(0x04), chars)?;
                                8u32
                            }
                            FILE_FS_ATTRIBUTE_INFORMATION => {
                                let len = (length as usize).min(12);
                                zero_guest(mem, info_va, len)?;
                                if len >= 8 {
                                    mem.write_u32(info_va.wrapping_add(0x04), 255)?;
                                }
                                len as u32
                            }
                            _ => {
                                zero_guest(mem, info_va, length as usize)?;
                                length
                            }
                        };
                        write_io_status_block(mem, iosb_va, NTSTATUS_SUCCESS, written)?;
                        NTSTATUS_SUCCESS
                    }
                } else {
                    NTSTATUS_INVALID_HANDLE
                };

                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 20 }, status)?;
                Ok(())
            }),
        );
    }

    // NtQueryDirectoryFile (207): stdcall(10) = 40 bytes
    // (FileHandle, Event, ApcRoutine, ApcContext, IoStatusBlock, FileInformation,
    //  Length, FileInformationClass, FileMask, RestartScan)
    {
        let k = Arc::clone(&kernel);
        table.register_native_symbol(
            format!("xboxkrnl::ordinal_{ORD_NT_QUERY_DIRECTORY_FILE}"),
            Arc::new(move |ctx, mem, _table| {
                let file_handle = read_stack_arg(ctx, mem, 0)?;
                let event_handle = read_stack_arg(ctx, mem, 1)?;
                let iosb_va = read_stack_arg(ctx, mem, 4)?;
                let info_va = read_stack_arg(ctx, mem, 5)?;
                let length = read_stack_arg(ctx, mem, 6)?;
                let info_class = read_stack_arg(ctx, mem, 7)?;
                let mask_va = read_stack_arg(ctx, mem, 8)?;
                let restart_scan = read_stack_arg(ctx, mem, 9)? & 0xFF;

                let status = if let Some(prim) = k.get_handle(file_handle) {
                    let (path, mut cursor) = {
                        let guard = prim.state.lock().unwrap();
                        match &*guard {
                            KernelObject::File { path, cursor, .. } => (path.clone(), *cursor),
                            _ => {
                                return_with_abi(
                                    ctx,
                                    mem,
                                    Abi::Stdcall { stack_bytes: 40 },
                                    NTSTATUS_INVALID_HANDLE,
                                )?;
                                return Ok(());
                            }
                        }
                    };
                    if restart_scan != 0 {
                        cursor = 0;
                    }

                    let mask = read_ansi_string(mem, mask_va)?;
                    match k.vfs.list_dir(&path) {
                        Ok(entries) => {
                            let filtered: Vec<_> = entries
                                .into_iter()
                                .filter(|e| {
                                    let base = e.path.rsplit('/').next().unwrap_or(&e.path);
                                    matches_mask(base, &mask)
                                })
                                .collect();

                            let idx = cursor as usize;
                            if idx >= filtered.len() {
                                write_io_status_block(mem, iosb_va, NTSTATUS_NO_MORE_FILES, 0)?;
                                NTSTATUS_NO_MORE_FILES
                            } else {
                                let entry = &filtered[idx];
                                let base_name =
                                    entry.path.rsplit('/').next().unwrap_or(&entry.path);
                                let name_bytes = base_name.as_bytes();
                                let header_size = 0x40usize;
                                let needed = header_size + name_bytes.len();
                                if info_va == 0 || (length as usize) < header_size {
                                    NTSTATUS_INVALID_PARAMETER
                                } else {
                                    let _ = info_class; // default FILE_DIRECTORY_INFORMATION (1)
                                    let copy_name_len =
                                        name_bytes.len().min((length as usize) - header_size);
                                    zero_guest(mem, info_va, header_size)?;
                                    mem.write_u32(info_va.wrapping_add(0x04), idx as u32)?;
                                    let size64 = u64::from(entry.size);
                                    write_i64(mem, info_va.wrapping_add(0x28), size64 as i64)?;
                                    write_i64(mem, info_va.wrapping_add(0x30), size64 as i64)?;
                                    let attrs = if entry.is_dir {
                                        FILE_ATTRIBUTE_DIRECTORY
                                    } else {
                                        FILE_ATTRIBUTE_NORMAL
                                    };
                                    mem.write_u32(info_va.wrapping_add(0x38), attrs)?;
                                    mem.write_u32(
                                        info_va.wrapping_add(0x3C),
                                        copy_name_len as u32,
                                    )?;
                                    if copy_name_len > 0 {
                                        mem.write_bytes(
                                            info_va.wrapping_add(0x40),
                                            &name_bytes[..copy_name_len],
                                        )?;
                                    }

                                    let mut guard = prim.state.lock().unwrap();
                                    if let KernelObject::File { cursor, .. } = &mut *guard {
                                        *cursor = (idx + 1) as u64;
                                    }
                                    let written = needed.min(length as usize) as u32;
                                    write_io_status_block(mem, iosb_va, NTSTATUS_SUCCESS, written)?;
                                    signal_optional_event(&k, event_handle);
                                    let _ = FILE_DIRECTORY_INFORMATION;
                                    NTSTATUS_SUCCESS
                                }
                            }
                        }
                        Err(_) => {
                            write_io_status_block(mem, iosb_va, NTSTATUS_OBJECT_NAME_NOT_FOUND, 0)?;
                            NTSTATUS_OBJECT_NAME_NOT_FOUND
                        }
                    }
                } else {
                    NTSTATUS_INVALID_HANDLE
                };

                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 40 }, status)?;
                Ok(())
            }),
        );
    }

    // NtFlushBuffersFile (196): stdcall(2) = 8 bytes
    // (FileHandle, IoStatusBlock)
    {
        let k = Arc::clone(&kernel);
        table.register_native_symbol(
            format!("xboxkrnl::ordinal_{ORD_NT_FLUSH_BUFFERS_FILE}"),
            Arc::new(move |ctx, mem, _table| {
                let file_handle = read_stack_arg(ctx, mem, 0)?;
                let iosb_va = read_stack_arg(ctx, mem, 1)?;

                let status = if k.get_handle(file_handle).is_some() {
                    write_io_status_block(mem, iosb_va, NTSTATUS_SUCCESS, 0)?;
                    NTSTATUS_SUCCESS
                } else {
                    NTSTATUS_INVALID_HANDLE
                };
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 8 }, status)?;
                Ok(())
            }),
        );
    }

    // NtDuplicateObject (197): Xbox stdcall(3) = 12 bytes
    // (HANDLE SourceHandle, PHANDLE TargetHandle, ULONG Options)
    {
        let k = Arc::clone(&kernel);
        table.register_native_symbol(
            "xboxkrnl::ordinal_197",
            Arc::new(move |ctx, mem, _table| {
                let src_handle = read_stack_arg(ctx, mem, 0)?;
                let target_ptr = read_stack_arg(ctx, mem, 1)?;
                let _options = read_stack_arg(ctx, mem, 2)?;
                let status = if target_ptr == 0 {
                    NTSTATUS_INVALID_PARAMETER
                } else if src_handle == 0xFFFF_FFFE {
                    // NtCurrentThread() pseudo-handle.
                    let h = k.insert_handle(KernelObject::Thread {
                        tid: ctx.thread_id,
                        exit_code: 0,
                        done: false,
                    });
                    mem.write_u32(target_ptr, h)?;
                    NTSTATUS_SUCCESS
                } else if let Some(prim) = k.get_handle(src_handle) {
                    let obj = prim.state.lock().unwrap().clone();
                    let h = k.insert_handle(obj);
                    mem.write_u32(target_ptr, h)?;
                    NTSTATUS_SUCCESS
                } else {
                    NTSTATUS_INVALID_HANDLE
                };
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 12 }, status)?;
                Ok(())
            }),
        );
    }

    // NtOpenSymbolicLinkObject (203): Xbox stdcall(2) = 8 bytes
    // (PHANDLE LinkHandle, POBJECT_ATTRIBUTES ObjectAttributes)
    {
        let k = Arc::clone(&kernel);
        table.register_native_symbol(
            "xboxkrnl::ordinal_203",
            Arc::new(move |ctx, mem, _table| {
                let handle_ptr = read_stack_arg(ctx, mem, 0)?;
                let oa_va = read_stack_arg(ctx, mem, 1)?;
                let status = if handle_ptr == 0 || oa_va == 0 {
                    NTSTATUS_INVALID_PARAMETER
                } else {
                    let name_ptr = mem.read_u32(oa_va.wrapping_add(4))?;
                    let link_name = read_ansi_string(mem, name_ptr)?;
                    let exists = k
                        .symlinks
                        .lock()
                        .unwrap()
                        .keys()
                        .any(|key| key.eq_ignore_ascii_case(&link_name));
                    if exists {
                        let h = k.insert_handle(KernelObject::File {
                            path: link_name,
                            cursor: 0,
                            is_dir: false,
                        });
                        mem.write_u32(handle_ptr, h)?;
                        NTSTATUS_SUCCESS
                    } else {
                        NTSTATUS_OBJECT_NAME_NOT_FOUND
                    }
                };
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 8 }, status)?;
                Ok(())
            }),
        );
    }

    // NtQuerySymbolicLinkObject (215): Xbox stdcall(3) = 12 bytes
    // (HANDLE LinkHandle, POBJECT_STRING LinkTarget, PULONG ReturnedLength)
    {
        let k = Arc::clone(&kernel);
        table.register_native_symbol(
            "xboxkrnl::ordinal_215",
            Arc::new(move |ctx, mem, _table| {
                let handle = read_stack_arg(ctx, mem, 0)?;
                let target_str_va = read_stack_arg(ctx, mem, 1)?;
                let ret_len_va = read_stack_arg(ctx, mem, 2)?;
                let status = match k.get_handle(handle) {
                    Some(prim) => {
                        let link_name = match &*prim.state.lock().unwrap() {
                            KernelObject::File { path, .. } => path.clone(),
                            _ => String::new(),
                        };
                        let resolved = k
                            .symlinks
                            .lock()
                            .unwrap()
                            .iter()
                            .find(|(key, _)| key.eq_ignore_ascii_case(&link_name))
                            .map(|(_, val)| val.clone());
                        match resolved {
                            Some(target) if target_str_va != 0 => {
                                let max_len = mem.read_u16(target_str_va.wrapping_add(2))? as usize;
                                let buf_va = mem.read_u32(target_str_va.wrapping_add(4))?;
                                let bytes = target.as_bytes();
                                let copy_len = bytes.len().min(max_len);
                                if buf_va != 0 && copy_len > 0 {
                                    mem.write_bytes(buf_va, &bytes[..copy_len])?;
                                }
                                mem.write_u16(target_str_va, copy_len as u16)?;
                                if ret_len_va != 0 {
                                    mem.write_u32(ret_len_va, bytes.len() as u32)?;
                                }
                                NTSTATUS_SUCCESS
                            }
                            _ => NTSTATUS_OBJECT_NAME_NOT_FOUND,
                        }
                    }
                    None => NTSTATUS_INVALID_HANDLE,
                };
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 12 }, status)?;
                Ok(())
            }),
        );
    }

    // IoCreateSymbolicLink (67): stdcall(2) = 8 bytes
    // (SymbolicLinkName, DeviceName)
    {
        let k = Arc::clone(&kernel);
        table.register_native_symbol(
            format!("xboxkrnl::ordinal_{ORD_IO_CREATE_SYMBOLIC_LINK}"),
            Arc::new(move |ctx, mem, _table| {
                let link_va = read_stack_arg(ctx, mem, 0)?;
                let target_va = read_stack_arg(ctx, mem, 1)?;
                let status = if link_va == 0 || target_va == 0 {
                    NTSTATUS_INVALID_PARAMETER
                } else {
                    let link = read_ansi_string(mem, link_va)?;
                    let target = read_ansi_string(mem, target_va)?;
                    if link.is_empty() || target.is_empty() {
                        NTSTATUS_INVALID_PARAMETER
                    } else {
                        k.symlinks.lock().unwrap().insert(link, target);
                        NTSTATUS_SUCCESS
                    }
                };
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 8 }, status)?;
                Ok(())
            }),
        );
    }

    // IoDeleteSymbolicLink (69): stdcall(1) = 4 bytes
    // (SymbolicLinkName)
    {
        let k = Arc::clone(&kernel);
        table.register_native_symbol(
            format!("xboxkrnl::ordinal_{ORD_IO_DELETE_SYMBOLIC_LINK}"),
            Arc::new(move |ctx, mem, _table| {
                let link_va = read_stack_arg(ctx, mem, 0)?;
                let status = if link_va == 0 {
                    NTSTATUS_INVALID_PARAMETER
                } else {
                    let link = read_ansi_string(mem, link_va)?;
                    let link_lower = link.to_ascii_lowercase();
                    k.symlinks
                        .lock()
                        .unwrap()
                        .retain(|key, _| key.to_ascii_lowercase() != link_lower);
                    NTSTATUS_SUCCESS
                };
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 4 }, status)?;
                Ok(())
            }),
        );
    }

    // ObReferenceObjectByHandle (246): stdcall(4) = 16 bytes
    // (Handle, ObjectType, Object, ...)
    {
        let k = Arc::clone(&kernel);
        table.register_native_symbol(
            format!("xboxkrnl::ordinal_{ORD_OB_REFERENCE_OBJECT_BY_HANDLE}"),
            Arc::new(move |ctx, mem, _table| {
                // Xbox signature: ObReferenceObjectByHandle(Handle, ObjectType, *Object) -> stdcall(3)
                let handle = read_stack_arg(ctx, mem, 0)?;
                let out_obj_ptr = read_stack_arg(ctx, mem, 2)?;
                let status = if handle == 0xFFFF_FFFE || k.get_handle(handle).is_some() {
                    if out_obj_ptr != 0 {
                        mem.write_u32(out_obj_ptr, handle)?;
                    }
                    NTSTATUS_SUCCESS
                } else {
                    NTSTATUS_INVALID_HANDLE
                };
                return_with_abi(ctx, mem, Abi::Stdcall { stack_bytes: 12 }, status)?;
                Ok(())
            }),
        );
    }

    // ObfDereferenceObject (250): Xbox @ObfDereferenceObject@4 fastcall (Object in ECX, 0 stack bytes)
    {
        table.register_native_symbol(
            format!("xboxkrnl::ordinal_{ORD_OBF_DEREFERENCE_OBJECT}"),
            Arc::new(move |ctx, mem, _table| {
                let _obj = ctx.ecx;
                return_with_abi(ctx, mem, Abi::Cdecl, NTSTATUS_SUCCESS)?;
                Ok(())
            }),
        );
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    use b3_runtime::{CpuContext, GuestMemory, PagePerm};
    use b3_xiso::VirtualFileSystem;

    use super::*;

    fn make_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "b3_xbox_kernel_{label}_{}_{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_ansi_string(mem: &GuestMemory, struct_va: u32, buf_va: u32, text: &str) {
        let bytes = text.as_bytes();
        mem.write_bytes(buf_va, bytes).unwrap();
        mem.write_u16(struct_va, bytes.len() as u16).unwrap();
        mem.write_u16(struct_va + 2, (bytes.len() + 1) as u16)
            .unwrap();
        mem.write_u32(struct_va + 4, buf_va).unwrap();
    }

    fn write_object_attributes(mem: &GuestMemory, oa_va: u32, root_handle: u32, name_va: u32) {
        // Retail Xbox 12-byte OBJECT_ATTRIBUTES: { RootDirectory, ObjectName, Attributes }.
        mem.write_u32(oa_va, root_handle).unwrap();
        mem.write_u32(oa_va + 4, name_va).unwrap();
        mem.write_u32(oa_va + 8, 0).unwrap();
    }

    fn alloc_ord(table: &mut DispatchTable, ord: u16) -> u32 {
        table.alloc_synthetic_thunk(format!("xboxkrnl::ordinal_{ord}"))
    }

    #[test]
    fn nt_create_read_write_file_handles_vfs_paths_io_status_and_missing_files() {
        let tmp = make_temp_dir("io_vfs");
        let d_dir = tmp.join("d");
        let t_dir = tmp.join("t");
        let z_dir = tmp.join("z");
        fs::create_dir_all(&d_dir).unwrap();
        fs::write(d_dir.join("hello.bin"), b"HelloXboxVFS!").unwrap();

        let mut vfs = VirtualFileSystem::new();
        vfs.mount_d_dir(&d_dir).unwrap();
        vfs.mount_t_dir(&t_dir).unwrap();
        vfs.mount_z_dir(&z_dir).unwrap();

        let kernel = Arc::new(XboxKernelState::new(Arc::new(vfs)));
        let mut table = DispatchTable::new();
        register(&mut table, Arc::clone(&kernel));

        let mem = GuestMemory::new();
        let scratch: u32 = 0x0080_0000;
        mem.set_permissions(scratch, 0x4000, PagePerm::READ | PagePerm::WRITE);
        let mut ctx = CpuContext::new(0, 0x0090_0000);

        let fn_create = alloc_ord(&mut table, ORD_NT_CREATE_FILE);
        let fn_open = alloc_ord(&mut table, ORD_NT_OPEN_FILE);
        let fn_read = alloc_ord(&mut table, ORD_NT_READ_FILE);
        let fn_write = alloc_ord(&mut table, ORD_NT_WRITE_FILE);
        let fn_close = alloc_ord(&mut table, ORD_NT_CLOSE);
        let fn_query_info = alloc_ord(&mut table, ORD_NT_QUERY_INFORMATION_FILE);
        let fn_set_info = alloc_ord(&mut table, ORD_NT_SET_INFORMATION_FILE);
        let fn_query_vol = alloc_ord(&mut table, ORD_NT_QUERY_VOLUME_INFORMATION_FILE);
        let fn_query_dir = alloc_ord(&mut table, ORD_NT_QUERY_DIRECTORY_FILE);
        let fn_flush = alloc_ord(&mut table, ORD_NT_FLUSH_BUFFERS_FILE);
        let fn_sym_create = alloc_ord(&mut table, ORD_IO_CREATE_SYMBOLIC_LINK);
        let fn_sym_delete = alloc_ord(&mut table, ORD_IO_DELETE_SYMBOLIC_LINK);
        let fn_ob_ref = alloc_ord(&mut table, ORD_OB_REFERENCE_OBJECT_BY_HANDLE);
        let fn_ob_deref = alloc_ord(&mut table, ORD_OBF_DEREFERENCE_OBJECT);

        let handle_ptr = scratch;
        let iosb_ptr = scratch + 0x10;
        let oa_ptr = scratch + 0x20;
        let ansi_ptr = scratch + 0x40;
        let str_buf = scratch + 0x60;
        let io_buf = scratch + 0x100;
        let info_buf = scratch + 0x200;

        // 1. Missing file returns NTSTATUS_OBJECT_NAME_NOT_FOUND without panicking.
        write_ansi_string(&mem, ansi_ptr, str_buf, r"\??\D:\missing.bin");
        write_object_attributes(&mem, oa_ptr, 0, ansi_ptr);
        let st = table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 24 },
                fn_open,
                &[handle_ptr, 0, oa_ptr, iosb_ptr, 0, 0],
            )
            .unwrap();
        assert_eq!(st, NTSTATUS_OBJECT_NAME_NOT_FOUND);
        assert_eq!(mem.read_u32(iosb_ptr).unwrap(), NTSTATUS_OBJECT_NAME_NOT_FOUND);

        // 2. Open existing file on D:\, read with Event handle, query info, seek, close.
        let event_handle = kernel.insert_handle(KernelObject::Event {
            signaled: false,
            manual_reset: true,
        });
        write_ansi_string(&mem, ansi_ptr, str_buf, r"\??\D:\hello.bin");
        write_object_attributes(&mem, oa_ptr, 0, ansi_ptr);
        let st = table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 24 },
                fn_open,
                &[handle_ptr, 0, oa_ptr, iosb_ptr, 0, 0],
            )
            .unwrap();
        assert_eq!(st, NTSTATUS_SUCCESS);
        let d_handle = mem.read_u32(handle_ptr).unwrap();
        assert_eq!(mem.read_u32(iosb_ptr + 4).unwrap(), FILE_OPENED);

        // ObReferenceObjectByHandle + ObfDereferenceObject
        let obj_out = scratch + 0x300;
        let st = table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 16 },
                fn_ob_ref,
                &[d_handle, 0, obj_out, 0],
            )
            .unwrap();
        assert_eq!(st, NTSTATUS_SUCCESS);
        assert_eq!(mem.read_u32(obj_out).unwrap(), d_handle);
        let st = table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 4 },
                fn_ob_deref,
                &[d_handle],
            )
            .unwrap();
        assert_eq!(st, NTSTATUS_SUCCESS);

        // NtReadFile (first 5 bytes) and verify Event is signaled.
        let st = table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 32 },
                fn_read,
                &[d_handle, event_handle, 0, 0, iosb_ptr, io_buf, 5, 0],
            )
            .unwrap();
        assert_eq!(st, NTSTATUS_SUCCESS);
        assert_eq!(mem.read_u32(iosb_ptr).unwrap(), NTSTATUS_SUCCESS);
        assert_eq!(mem.read_u32(iosb_ptr + 4).unwrap(), 5);
        let mut out5 = [0u8; 5];
        mem.read_bytes(io_buf, &mut out5).unwrap();
        assert_eq!(&out5, b"Hello");
        {
            let prim = kernel.get_handle(event_handle).unwrap();
            let guard = prim.state.lock().unwrap();
            assert!(matches!(*guard, KernelObject::Event { signaled: true, .. }));
        }

        // NtQueryInformationFile: Position (14), Standard (5), NetworkOpen (34).
        let st = table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 20 },
                fn_query_info,
                &[d_handle, iosb_ptr, info_buf, 8, FILE_POSITION_INFORMATION],
            )
            .unwrap();
        assert_eq!(st, NTSTATUS_SUCCESS);
        assert_eq!(read_i64(&mem, info_buf).unwrap(), 5);

        let st = table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 20 },
                fn_query_info,
                &[d_handle, iosb_ptr, info_buf, 24, FILE_STANDARD_INFORMATION],
            )
            .unwrap();
        assert_eq!(st, NTSTATUS_SUCCESS);
        assert_eq!(read_i64(&mem, info_buf + 0x08).unwrap(), 13);

        let st = table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 20 },
                fn_query_info,
                &[
                    d_handle,
                    iosb_ptr,
                    info_buf,
                    56,
                    FILE_NETWORK_OPEN_INFORMATION,
                ],
            )
            .unwrap();
        assert_eq!(st, NTSTATUS_SUCCESS);
        assert_eq!(read_i64(&mem, info_buf + 0x28).unwrap(), 13);
        assert_eq!(mem.read_u32(info_buf + 0x30).unwrap(), FILE_ATTRIBUTE_NORMAL);

        // NtSetInformationFile: seek to offset 9, read remaining 4 bytes ("VFS!").
        write_i64(&mem, info_buf, 9).unwrap();
        let st = table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 20 },
                fn_set_info,
                &[d_handle, iosb_ptr, info_buf, 8, FILE_POSITION_INFORMATION],
            )
            .unwrap();
        assert_eq!(st, NTSTATUS_SUCCESS);
        let st = table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 32 },
                fn_read,
                &[d_handle, 0, 0, 0, iosb_ptr, io_buf, 4, 0],
            )
            .unwrap();
        assert_eq!(st, NTSTATUS_SUCCESS);
        let mut out4 = [0u8; 4];
        mem.read_bytes(io_buf, &mut out4).unwrap();
        assert_eq!(&out4, b"VFS!");

        // NtQueryVolumeInformationFile (FileFsSizeInformation = 3).
        let st = table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 20 },
                fn_query_vol,
                &[d_handle, iosb_ptr, info_buf, 24, FILE_FS_SIZE_INFORMATION],
            )
            .unwrap();
        assert_eq!(st, NTSTATUS_SUCCESS);
        assert_eq!(mem.read_u32(info_buf + 0x14).unwrap(), 512);

        // NtClose
        assert_eq!(
            table
                .call_guest(
                    &mut ctx,
                    &mem,
                    Abi::Stdcall { stack_bytes: 4 },
                    fn_close,
                    &[d_handle],
                )
                .unwrap(),
            NTSTATUS_SUCCESS
        );
        assert_eq!(
            table
                .call_guest(
                    &mut ctx,
                    &mem,
                    Abi::Stdcall { stack_bytes: 4 },
                    fn_close,
                    &[d_handle],
                )
                .unwrap(),
            NTSTATUS_INVALID_HANDLE
        );

        // 3. Create & write file on T:\, flush, read back.
        let write_ev = kernel.insert_handle(KernelObject::Event {
            signaled: false,
            manual_reset: true,
        });
        write_ansi_string(&mem, ansi_ptr, str_buf, r"\??\T:\save.dat");
        write_object_attributes(&mem, oa_ptr, 0, ansi_ptr);
        let st = table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 36 },
                fn_create,
                &[handle_ptr, 0, oa_ptr, iosb_ptr, 0, 0, 0, FILE_CREATE, 0],
            )
            .unwrap();
        assert_eq!(st, NTSTATUS_SUCCESS);
        let t_handle = mem.read_u32(handle_ptr).unwrap();
        assert_eq!(mem.read_u32(iosb_ptr + 4).unwrap(), FILE_CREATED);

        mem.write_bytes(io_buf, b"SAVE_1234").unwrap();
        let st = table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 32 },
                fn_write,
                &[t_handle, write_ev, 0, 0, iosb_ptr, io_buf, 9, 0],
            )
            .unwrap();
        assert_eq!(st, NTSTATUS_SUCCESS);
        assert_eq!(mem.read_u32(iosb_ptr + 4).unwrap(), 9);
        {
            let prim = kernel.get_handle(write_ev).unwrap();
            let guard = prim.state.lock().unwrap();
            assert!(matches!(*guard, KernelObject::Event { signaled: true, .. }));
        }

        let st = table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 8 },
                fn_flush,
                &[t_handle, iosb_ptr],
            )
            .unwrap();
        assert_eq!(st, NTSTATUS_SUCCESS);

        // Seek back to 0 and read from T:\.
        write_i64(&mem, info_buf, 0).unwrap();
        table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 20 },
                fn_set_info,
                &[t_handle, iosb_ptr, info_buf, 8, FILE_POSITION_INFORMATION],
            )
            .unwrap();
        let st = table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 32 },
                fn_read,
                &[t_handle, 0, 0, 0, iosb_ptr, io_buf + 0x40, 9, 0],
            )
            .unwrap();
        assert_eq!(st, NTSTATUS_SUCCESS);
        let mut read_back = [0u8; 9];
        mem.read_bytes(io_buf + 0x40, &mut read_back).unwrap();
        assert_eq!(&read_back, b"SAVE_1234");

        // 4. IoCreateSymbolicLink + NtOpenFile via custom symlink + IoDeleteSymbolicLink.
        let target_ansi = scratch + 0x80;
        let target_buf = scratch + 0xA0;
        write_ansi_string(&mem, ansi_ptr, str_buf, r"\??\C:");
        write_ansi_string(&mem, target_ansi, target_buf, r"\??\Z:");
        let st = table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 8 },
                fn_sym_create,
                &[ansi_ptr, target_ansi],
            )
            .unwrap();
        assert_eq!(st, NTSTATUS_SUCCESS);
        assert_eq!(kernel.resolve_symlink(r"\??\C:\cache.bin"), r"\??\Z:\cache.bin");

        let st = table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 4 },
                fn_sym_delete,
                &[ansi_ptr],
            )
            .unwrap();
        assert_eq!(st, NTSTATUS_SUCCESS);
        assert_eq!(kernel.resolve_symlink(r"\??\C:\cache.bin"), r"\??\C:\cache.bin");

        // 5. NtQueryDirectoryFile on D:\ returns hello.bin then NTSTATUS_NO_MORE_FILES.
        write_ansi_string(&mem, ansi_ptr, str_buf, r"\??\D:\");
        write_object_attributes(&mem, oa_ptr, 0, ansi_ptr);
        let st = table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 24 },
                fn_open,
                &[handle_ptr, 0, oa_ptr, iosb_ptr, 0, FILE_DIRECTORY_FILE],
            )
            .unwrap();
        assert_eq!(st, NTSTATUS_SUCCESS);
        let dir_handle = mem.read_u32(handle_ptr).unwrap();

        let st = table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 40 },
                fn_query_dir,
                &[
                    dir_handle,
                    0,
                    0,
                    0,
                    iosb_ptr,
                    info_buf,
                    0x100,
                    FILE_DIRECTORY_INFORMATION,
                    0,
                    1,
                ],
            )
            .unwrap();
        assert_eq!(st, NTSTATUS_SUCCESS);
        let name_len = mem.read_u32(info_buf + 0x3C).unwrap() as usize;
        let mut fname = vec![0u8; name_len];
        mem.read_bytes(info_buf + 0x40, &mut fname).unwrap();
        assert_eq!(&fname, b"hello.bin");

        let st = table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 40 },
                fn_query_dir,
                &[
                    dir_handle,
                    0,
                    0,
                    0,
                    iosb_ptr,
                    info_buf,
                    0x100,
                    FILE_DIRECTORY_INFORMATION,
                    0,
                    0,
                ],
            )
            .unwrap();
        assert_eq!(st, NTSTATUS_NO_MORE_FILES);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn u_drive_allows_creating_directories_and_writing_saves() {
        let tmp = make_temp_dir("io_vfs_u_drive");
        let u_dir = tmp.join("u");

        let mut vfs = VirtualFileSystem::new();
        vfs.mount_u_dir(&u_dir).unwrap();

        let kernel = Arc::new(XboxKernelState::new(Arc::new(vfs)));
        let mut table = DispatchTable::new();
        register(&mut table, Arc::clone(&kernel));

        let mem = GuestMemory::new();
        let scratch: u32 = 0x0080_0000;
        mem.set_permissions(scratch, 0x4000, PagePerm::READ | PagePerm::WRITE);
        let mut ctx = CpuContext::new(0, 0x0090_0000);

        let fn_create = alloc_ord(&mut table, ORD_NT_CREATE_FILE);
        let fn_write = alloc_ord(&mut table, ORD_NT_WRITE_FILE);
        let fn_close = alloc_ord(&mut table, ORD_NT_CLOSE);

        let handle_ptr = scratch;
        let iosb_ptr = scratch + 0x10;
        let oa_ptr = scratch + 0x20;
        let ansi_ptr = scratch + 0x40;
        let str_buf = scratch + 0x60;
        let io_buf = scratch + 0x100;

        // 1. Create a save subdirectory on U:\ with FILE_DIRECTORY_FILE.
        write_ansi_string(&mem, ansi_ptr, str_buf, r"\??\U:\Profile0");
        write_object_attributes(&mem, oa_ptr, 0, ansi_ptr);
        let st = table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 36 },
                fn_create,
                &[
                    handle_ptr,
                    0,
                    oa_ptr,
                    iosb_ptr,
                    0,
                    0,
                    0,
                    FILE_OPEN_IF,
                    FILE_DIRECTORY_FILE,
                ],
            )
            .unwrap();
        assert_eq!(st, NTSTATUS_SUCCESS);
        assert!(u_dir.join("profile0").is_dir());
        let dir_handle = mem.read_u32(handle_ptr).unwrap();
        table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 4 },
                fn_close,
                &[dir_handle],
            )
            .unwrap();

        // 2. Create and write a save file inside U:\Profile0\.
        write_ansi_string(&mem, ansi_ptr, str_buf, r"\??\U:\Profile0\profile.dat");
        write_object_attributes(&mem, oa_ptr, 0, ansi_ptr);
        let st = table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 36 },
                fn_create,
                &[handle_ptr, 0, oa_ptr, iosb_ptr, 0, 0, 0, FILE_CREATE, 0],
            )
            .unwrap();
        assert_eq!(st, NTSTATUS_SUCCESS);
        let file_handle = mem.read_u32(handle_ptr).unwrap();

        mem.write_bytes(io_buf, b"B3SAVE").unwrap();
        let st = table
            .call_guest(
                &mut ctx,
                &mem,
                Abi::Stdcall { stack_bytes: 32 },
                fn_write,
                &[file_handle, 0, 0, 0, iosb_ptr, io_buf, 6, 0],
            )
            .unwrap();
        assert_eq!(st, NTSTATUS_SUCCESS);
        assert_eq!(fs::read(u_dir.join("profile0/profile.dat")).unwrap(), b"B3SAVE");

        let _ = fs::remove_dir_all(&tmp);
    }
}

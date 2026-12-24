//! RenderWare 3.6 binary chunk headers and library-ID version decoding (`babinary`).

use std::sync::{Arc, Mutex};

use b3_runtime::{
    Abi, CpuContext, DispatchTable, ExecTrap, GuestMemory, read_stack_arg, return_with_abi,
};

use super::bastream::{RwStreamState, rw_stream_read, rw_stream_skip};

/// Byte size of an encoded RenderWare binary chunk header (`type`, `length`, `libraryID`).
pub const RW_CHUNK_HEADER_SIZE: u32 = 12;

/// Well-known RenderWare core chunk IDs.
pub const RW_ID_NAOBJECT: u32 = 0x00;
pub const RW_ID_STRUCT: u32 = 0x01;
pub const RW_ID_STRING: u32 = 0x02;
pub const RW_ID_EXTENSION: u32 = 0x03;
pub const RW_ID_CAMERA: u32 = 0x05;
pub const RW_ID_TEXTURE: u32 = 0x06;
pub const RW_ID_MATERIAL: u32 = 0x07;
pub const RW_ID_MATLIST: u32 = 0x08;
pub const RW_ID_ATOMICSECT: u32 = 0x09;
pub const RW_ID_PLANESECT: u32 = 0x0A;
pub const RW_ID_WORLD: u32 = 0x0B;
pub const RW_ID_FRAMELIST: u32 = 0x0E;
pub const RW_ID_GEOMETRY: u32 = 0x0F;
pub const RW_ID_CLUMP: u32 = 0x10;
pub const RW_ID_ATOMIC: u32 = 0x14;
pub const RW_ID_TEXTURENATIVE: u32 = 0x15;
pub const RW_ID_TEXDICTIONARY: u32 = 0x16;
pub const RW_ID_GEOMETRYLIST: u32 = 0x1A;

/// Decoded RenderWare binary chunk header (`RwChunkHeaderInfo`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RwChunkHeaderInfo {
    pub chunk_type: u32,
    pub length: u32,
    pub version: u32,
    pub build_num: u32,
    pub is_complex: bool,
}

/// Decodes a packed RenderWare 3.6 `libraryID` into `(version, build_num)`.
#[inline]
pub fn decode_rw_library_id(lib_id: u32) -> (u32, u32) {
    let version = (((lib_id >> 14) & 0x3FF00) + 0x30000) | ((lib_id >> 16) & 0x3F);
    let build_num = lib_id & 0xFFFF;
    (version, build_num)
}

/// Returns `true` for container chunk IDs that wrap child chunks.
#[inline]
pub fn is_complex_chunk_type(chunk_type: u32) -> bool {
    matches!(
        chunk_type,
        RW_ID_EXTENSION
            | RW_ID_CAMERA
            | RW_ID_TEXTURE
            | RW_ID_MATERIAL
            | RW_ID_MATLIST
            | RW_ID_ATOMICSECT
            | RW_ID_PLANESECT
            | RW_ID_WORLD
            | RW_ID_FRAMELIST
            | RW_ID_GEOMETRY
            | RW_ID_CLUMP
            | RW_ID_ATOMIC
            | RW_ID_TEXTURENATIVE
            | RW_ID_TEXDICTIONARY
            | RW_ID_GEOMETRYLIST
    )
}

/// Reads and decodes the next 12-byte chunk header from `stream_va`.
///
/// Uses a temporary 12-byte slot below `ctx.esp` so both `rwSTREAMMEMORY` and
/// `rwSTREAMCUSTOM` read callbacks work identically.
pub fn read_chunk_header(
    state: &Arc<Mutex<RwStreamState>>,
    ctx: &mut CpuContext,
    mem: &GuestMemory,
    dispatch: &DispatchTable,
    stream_va: u32,
) -> Result<Option<RwChunkHeaderInfo>, ExecTrap> {
    let saved_esp = ctx.esp;
    let scratch_va = saved_esp.wrapping_sub(16);
    ctx.esp = scratch_va;

    let read_res = rw_stream_read(
        state,
        ctx,
        mem,
        dispatch,
        stream_va,
        scratch_va,
        RW_CHUNK_HEADER_SIZE,
    );
    ctx.esp = saved_esp;

    let bytes_read = read_res?;
    if bytes_read < RW_CHUNK_HEADER_SIZE {
        return Ok(None);
    }

    let chunk_type = mem.read_u32(scratch_va)?;
    let length = mem.read_u32(scratch_va.wrapping_add(4))?;
    let lib_id = mem.read_u32(scratch_va.wrapping_add(8))?;
    let (version, build_num) = decode_rw_library_id(lib_id);

    Ok(Some(RwChunkHeaderInfo {
        chunk_type,
        length,
        version,
        build_num,
        is_complex: is_complex_chunk_type(chunk_type),
    }))
}

/// Advances `stream_va` until a chunk with `chunk_type == target_type` is found.
///
/// On match, leaves the stream positioned immediately after the matching header
/// and returns `Ok(Some(info))`. Returns `Ok(None)` on EOF or read/skip failure.
pub fn find_chunk(
    state: &Arc<Mutex<RwStreamState>>,
    ctx: &mut CpuContext,
    mem: &GuestMemory,
    dispatch: &DispatchTable,
    stream_va: u32,
    target_type: u32,
) -> Result<Option<RwChunkHeaderInfo>, ExecTrap> {
    loop {
        let Some(header) = read_chunk_header(state, ctx, mem, dispatch, stream_va)? else {
            return Ok(None);
        };
        if header.chunk_type == target_type {
            return Ok(Some(header));
        }
        let skipped = rw_stream_skip(state, ctx, mem, dispatch, stream_va, header.length)?;
        if skipped == 0 {
            return Ok(None);
        }
    }
}

/// Registers `rw::plcore::RwStreamReadChunkHeaderInfo` and `rw::plcore::RwStreamFindChunk`.
pub fn register(table: &mut DispatchTable, state: Arc<Mutex<RwStreamState>>) {
    let hdr_state = Arc::clone(&state);
    table.register_native_symbol(
        "rw::plcore::RwStreamReadChunkHeaderInfo",
        Arc::new(move |ctx, mem, dispatch| {
            let stream_va = read_stack_arg(ctx, mem, 0)?;
            let out_va = read_stack_arg(ctx, mem, 1)?;
            let header = read_chunk_header(&hdr_state, ctx, mem, dispatch, stream_va)?;
            if let Some(info) = header {
                if out_va != 0 {
                    mem.write_u32(out_va, info.chunk_type)?;
                    mem.write_u32(out_va.wrapping_add(4), info.length)?;
                    mem.write_u32(out_va.wrapping_add(8), info.version)?;
                    mem.write_u32(out_va.wrapping_add(12), info.build_num)?;
                    mem.write_u32(out_va.wrapping_add(16), u32::from(info.is_complex))?;
                }
                return_with_abi(ctx, mem, Abi::Cdecl, out_va.max(1))?;
            } else {
                return_with_abi(ctx, mem, Abi::Cdecl, 0)?;
            }
            Ok(())
        }),
    );

    let find_state = Arc::clone(&state);
    table.register_native_symbol(
        "rw::plcore::RwStreamFindChunk",
        Arc::new(move |ctx, mem, dispatch| {
            let stream_va = read_stack_arg(ctx, mem, 0)?;
            let target_type = read_stack_arg(ctx, mem, 1)?;
            let length_out_va = read_stack_arg(ctx, mem, 2)?;
            let version_out_va = read_stack_arg(ctx, mem, 3)?;
            let found = find_chunk(&find_state, ctx, mem, dispatch, stream_va, target_type)?;
            if let Some(info) = found {
                if length_out_va != 0 {
                    mem.write_u32(length_out_va, info.length)?;
                }
                if version_out_va != 0 {
                    mem.write_u32(version_out_va, info.version)?;
                }
                return_with_abi(ctx, mem, Abi::Cdecl, 1)?;
            } else {
                return_with_abi(ctx, mem, Abi::Cdecl, 0)?;
            }
            Ok(())
        }),
    );
}

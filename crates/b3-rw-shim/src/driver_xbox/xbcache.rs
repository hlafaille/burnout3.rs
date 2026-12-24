//! Guest raster GPU cache invalidation helpers for RenderWare 3.6 Xbox rasters.

use b3_gpu_bridge::encoder::GpuBridge;
use b3_platform::gpu::GpuDevice;

use super::xbraster::XboxRasterTable;

/// Marks a single raster dirty, destroys any attached GPU texture handle, and evicts
/// overlapping entries from [`GpuBridge`].
pub fn invalidate_raster(
    rasters: &mut XboxRasterTable,
    bridge: &mut GpuBridge,
    gpu: &mut dyn GpuDevice,
    raster_va: u32,
) {
    let mut range_to_evict = None;
    if let Some(ext) = rasters.get_mut(raster_va) {
        ext.dirty = true;
        if let Some(tex_id) = ext.gpu_texture.take() {
            gpu.destroy_texture(tex_id);
        }
        if ext.lock_va != 0 && !ext.pixels.is_empty() {
            range_to_evict = Some((ext.lock_va, ext.pixels.len()));
        }
    }
    if let Some((va, len)) = range_to_evict {
        bridge.invalidate_guest_range(gpu, va, len);
    }
}

/// Invalidates all rasters whose locked guest staging range overlaps `[start_va, start_va + len)`
/// and evicts matching entries from [`GpuBridge`].
pub fn invalidate_guest_raster_range(
    rasters: &mut XboxRasterTable,
    bridge: &mut GpuBridge,
    gpu: &mut dyn GpuDevice,
    start_va: u32,
    len: usize,
) {
    if len == 0 {
        return;
    }
    let range_start = u64::from(start_va);
    let range_end = range_start.saturating_add(len as u64);

    for (_va, ext) in rasters.iter_mut() {
        if ext.lock_va == 0 || ext.pixels.is_empty() {
            continue;
        }
        let tex_start = u64::from(ext.lock_va);
        let tex_end = tex_start.saturating_add(ext.pixels.len() as u64);
        if tex_start < range_end && range_start < tex_end {
            ext.dirty = true;
            if let Some(tex_id) = ext.gpu_texture.take() {
                gpu.destroy_texture(tex_id);
            }
        }
    }

    bridge.invalidate_guest_range(gpu, start_va, len);
}

/// Marks every tracked raster dirty and destroys all attached GPU texture handles.
pub fn invalidate_all_rasters(
    rasters: &mut XboxRasterTable,
    bridge: &mut GpuBridge,
    gpu: &mut dyn GpuDevice,
) {
    for (_va, ext) in rasters.iter_mut() {
        ext.dirty = true;
        if let Some(tex_id) = ext.gpu_texture.take() {
            gpu.destroy_texture(tex_id);
        }
    }
    bridge.invalidate_guest_range(gpu, 0, u32::MAX as usize);
}

/// Counts how many tracked rasters currently have their `dirty` flag set.
pub fn dirty_raster_count(rasters: &XboxRasterTable) -> usize {
    rasters.iter().filter(|(_, ext)| ext.dirty).count()
}

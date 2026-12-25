//! Translate the programs stored in retail XDK 5849 shader objects.
//! The game creates these objects itself, bypassing both HLE creation calls.

use std::collections::HashMap;

use b3_gpu_bridge::combiners::{CombinerState, TextureProgram, build_programmable_fragment_wgsl};
use b3_gpu_bridge::encoder::{CachedShader, GpuBridge, GuestSurface};
use b3_gpu_bridge::vsh11::{
    MAX_VSH11_INSTRUCTIONS, pretransformed_vertex_wgsl, translate_declared_vsh11,
    translate_screen_vsh11,
};
use b3_platform::gpu::{TextureId, VertexAttribute, VertexFormat, VertexLayout};
use b3_runtime::GuestMemory;

use crate::D3d8HleState;
use crate::shaders::PixelProgram;

pub const VERTEX_BANK_BYTES: usize = 192 * 16;
const CONSTANTS: u32 = 0x0035_FDF8;

#[derive(PartialEq, Eq, Hash)]
struct VertexKey {
    program: Option<Vec<[u32; 4]>>,
    inputs: Vec<VertexAttribute>,
    screen: Option<((u32, u32), u8)>,
}

/// Contents, not guest addresses, identify programs across level loads.
#[derive(Default)]
pub(crate) struct MaterialCache {
    vertex: HashMap<VertexKey, Option<CachedShader>>,
    pixel: HashMap<(CombinerState, TextureProgram), CachedShader>,
}

pub(crate) struct Material {
    pub vs_wgsl: CachedShader,
    pub fs_wgsl: CachedShader,
    pub uniforms: Vec<u8>,
    pub stages: u8,
    pub cube: Option<TextureId>,
}

/// The instruction stream is split into SET_TRANSFORM_PROGRAM packets
/// containing up to eight 128-bit instructions each.
fn read_program(mem: &GuestMemory, obj: u32) -> Option<Vec<[u32; 4]>> {
    let instructions = mem.read_u32(obj.checked_add(8)?).ok()? as usize;
    let count = mem.read_u32(obj.checked_add(12)?).ok()? as usize;
    if !(1..=MAX_VSH11_INSTRUCTIONS).contains(&instructions)
        || count < instructions * 4 + 1
        || count > instructions * 5
    {
        return None;
    }
    let mut bytes = [0u8; MAX_VSH11_INSTRUCTIONS * 20];
    mem.read_bytes(obj.checked_add(0x114)?, &mut bytes[..count * 4])
        .ok()?;
    let word = |i: usize| u32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap());
    let mut code = Vec::with_capacity(instructions);
    let mut cursor = 0;
    while cursor < count {
        let header = word(cursor);
        cursor += 1;
        let n = ((header >> 18) & 0x7ff) as usize;
        if header & 0x1fff != 0x0B00
            || n == 0
            || n > 32
            || !n.is_multiple_of(4)
            || cursor + n > count
        {
            return None;
        }
        for _ in 0..n / 4 {
            let op = std::array::from_fn(|j| word(cursor + j));
            code.push(op);
            cursor += 4;
            if op[3] & 1 != 0 && cursor != count {
                return None;
            }
        }
    }
    (code.len() == instructions && code.last()?[3] & 1 != 0).then_some(code)
}

/// 5849 deferred states 0x5C through 0x5F carry enable, mode, start and
/// end. The world shader writes a distance to oFog. The final combiner
/// reads the resulting visibility through the fog register's alpha.
fn fog_uniforms(st: &D3d8HleState) -> [[f32; 4]; 2] {
    let rs = &st.render_states;
    let color = [16, 8, 0, 24].map(|shift| ((rs[0x8a] >> shift) & 255) as f32 / 255.0);
    let start = f32::from_bits(rs[0x5e]);
    let end = f32::from_bits(rs[0x5f]);
    let span = end - start;
    let params = if rs[0x5c] != 0 && rs[0x5d] == 3 && span.is_finite() && span > f32::EPSILON {
        [end / span, -1.0 / span, 0.0, 0.0]
    } else {
        [1.0, 0.0, 0.0, 0.0]
    };
    [color, params]
}

fn uniforms(
    mem: &GuestMemory,
    st: &D3d8HleState,
    pixel: &PixelProgram,
    check_wvp: bool,
) -> Option<Vec<u8>> {
    let mut data = Vec::with_capacity(VERTEX_BANK_BYTES + 22 * 16);
    data.resize(VERTEX_BANK_BYTES, 0);
    mem.read_bytes(CONSTANTS, &mut data).ok()?;
    // XYZRHW passes supply their own position and can run before the
    // first camera upload. The world programs require a usable matrix.
    if check_wvp {
        let mut nonzero = false;
        for row in data[112 * 16..116 * 16].as_chunks::<4>().0 {
            let f = f32::from_le_bytes(*row);
            if !f.is_finite() {
                return None;
            }
            nonzero |= f != 0.0;
        }
        if !nonzero {
            return None;
        }
    }
    let constants = pixel.constants(st);
    let [fog_color, fog_params] = fog_uniforms(st);
    // BUMPENVMAT00, 01, 11, 10 in texture stage state order.
    let bump = [22, 23, 25, 24].map(|i| f32::from_bits(st.tex_stage_states[1][i]));
    let alpha_ref = [pixel.state.alpha_ref as f32 / 255.0, 0.0, 0.0, 0.0];
    for vector in constants
        .into_iter()
        .chain([fog_color, fog_params, alpha_ref, bump])
    {
        for value in vector {
            data.extend_from_slice(&value.to_le_bytes());
        }
    }
    Some(data)
}

pub(crate) fn resolve(
    mem: &GuestMemory,
    st: &mut D3d8HleState,
    layout: &VertexLayout,
    bridge: &GpuBridge,
) -> Option<Material> {
    let vs = st.active_vertex_shader;
    let ps = st.active_pixel_shader;
    let blur = vs == crate::draw::FVF_SCREEN && layout.stride == 52;
    let sprite = vs == 0x144 && layout.stride == 48;
    if !blur && !sprite && (vs & 1 == 0 || vs < 0x10000) {
        return None;
    }
    let mut pixel = if ps == 0 {
        PixelProgram::fixed_stage(&st.tex_stage_states[0])?
    } else {
        if ps < 0x10000 || ps & 3 != 0 {
            return None;
        }
        let def = mem.read_u32(ps.checked_add(8)?).ok()?;
        let pixel = PixelProgram::read(mem, def)?;
        if pixel.state.num_stages == 0 {
            return None;
        }
        pixel
    };
    if pixel.state.final_cw0 == 0 && pixel.state.final_cw1 == 0 {
        // The un-fogged fixed final combiner forwards r0, including its alpha.
        pixel.state.final_cw0 = 0x0000_0c00;
        pixel.state.final_cw1 = 0x0000_1c80;
    }
    let mut modes = match pixel.modes {
        0 if ps == 0 => TextureProgram::Projective,
        1 | 0x21 | 0x421 | 0x8421 => TextureProgram::Projective,
        0xc1 => TextureProgram::BumpEnv,
        4 => {
            pixel.state.bound_textures = 0;
            TextureProgram::PassThrough
        }
        _ => return None,
    };
    // The 5849 simple-state table maps these to NV097 SET_ALPHA_FUNC,
    // SET_ALPHA_TEST_ENABLE and SET_ALPHA_REF respectively.
    let rs = &st.render_states;
    if rs[0x3c] != 0 && (0x0200..=0x0207).contains(&rs[0x3a]) {
        pixel.state.alpha_test_enabled = true;
        pixel.state.alpha_func = (rs[0x3a] & 7) as u8;
        pixel.state.alpha_ref = rs[0x3d] as u8;
    }
    // A deliberately unbound stage still runs the combiner. In the garage
    // floor pass the final alpha comes from a constant, independent of t0.
    for (stage, texture) in st.bound_textures.iter().enumerate() {
        if *texture == 0 {
            pixel.state.bound_textures &= !(1 << stage);
        }
    }
    let stages = pixel.state.bound_textures;
    let mut cube = None;
    for (stage, &tex) in st.bound_textures.iter().enumerate() {
        if stages & (1 << stage) == 0 {
            continue;
        }
        let fmt = mem.read_u32(tex.checked_add(12)?).ok()?;
        if fmt & 4 != 0 {
            if stage != 1 {
                return None;
            }
            let surface = GuestSurface {
                data: mem.read_u32(tex.checked_add(4)?).ok()?,
                width: 1 << ((fmt >> 20) & 15),
                height: 1 << ((fmt >> 24) & 15),
                cube: true,
            };
            cube = Some(bridge.sample_render_target(surface)?);
            modes = TextureProgram::Cube;
        }
    }
    let key = VertexKey {
        program: if blur || sprite {
            None
        } else {
            Some(read_program(mem, vs & !1)?)
        },
        inputs: layout.attributes.clone(),
        // The blur vertices have already been converted with their four
        // independent texture coordinate scales. Sprite XY is still in pixels.
        screen: (!blur
            && layout
                .attributes
                .iter()
                .any(|a| a.location == 0 && a.format == VertexFormat::Float4))
        .then(|| (bridge.target_size(), stages)),
    };
    let uniforms = uniforms(mem, st, &pixel, !blur && key.screen.is_none())?;
    let cache = &mut st.materials;
    let vs_wgsl = cache
        .vertex
        .entry(key)
        .or_insert_with_key(|k| {
            match (k.program.as_deref(), k.screen) {
                (code, Some((size, stages))) => translate_screen_vsh11(code, layout, size, stages),
                (Some(code), None) => translate_declared_vsh11(code, layout),
                (None, None) => pretransformed_vertex_wgsl(layout),
            }
            .ok()
            .map(CachedShader::from)
        })
        .clone()?;
    let fs_wgsl = cache
        .pixel
        .entry((pixel.state, modes))
        .or_insert_with_key(|(state, modes)| {
            CachedShader::from(build_programmable_fragment_wgsl(state, *modes))
        })
        .clone();
    Some(Material {
        vs_wgsl,
        fs_wgsl,
        uniforms,
        stages,
        cube,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use b3_runtime::PagePerm;

    const VS: u32 = 0x0020_0000;
    const PS: u32 = VS + 0x400;
    const DEF: u32 = PS + 12;
    const PROGRAM: u32 = VS + 0x114;
    const HEADER: u32 = (4 << 18) | 0x0B00;

    fn fixture() -> GuestMemory {
        let mem = GuestMemory::new();
        mem.set_permissions(VS, 4096, PagePerm::READ | PagePerm::WRITE);
        mem.set_permissions(
            CONSTANTS,
            VERTEX_BANK_BYTES,
            PagePerm::READ | PagePerm::WRITE,
        );
        mem.write_f32(CONSTANTS + 112 * 16, 2.25).unwrap();
        mem.write_u32(VS + 8, 2).unwrap();
        mem.write_u32(VS + 12, 10).unwrap();
        // Two packets. MOV oPos, v0 and a terminating NOP.
        for (i, word) in [HEADER, 0, 0x0020_001b, 2 << 26, 0xF800, HEADER, 0, 0, 0, 1]
            .into_iter()
            .enumerate()
        {
            mem.write_u32(PROGRAM + 4 * i as u32, word).unwrap();
        }
        mem.write_u32(PS + 8, DEF).unwrap();
        mem.write_u32(DEF + 0xd4, 1).unwrap();
        mem.write_u32(DEF + 0xd8, 1).unwrap();
        mem.write_u32(DEF + 0x24, 0x1100).unwrap();
        mem
    }

    #[test]
    fn linear_fog_uses_scene_distances_and_disables_without_a_valid_range() {
        let mut st = D3d8HleState::new();
        st.render_states[0x5c..=0x5f].copy_from_slice(&[1, 3, 50f32.to_bits(), 3850f32.to_bits()]);
        st.render_states[0x8a] = 0xff6f_5b45;
        let [color, params] = fog_uniforms(&st);
        assert_eq!(color, [111. / 255., 91. / 255., 69. / 255., 1.]);
        for (z, weight) in [(50., 1.), (1950., 0.5), (3850., 0.)] {
            assert!((params[0] + params[1] * z - weight).abs() < 1e-6);
        }
        st.render_states[0x5f] = 50f32.to_bits();
        assert_eq!(fog_uniforms(&st)[1], [1., 0., 0., 0.]);
        st.render_states[0x5c] = 0;
        st.render_states[0x5f] = 100f32.to_bits();
        assert_eq!(fog_uniforms(&st)[1], [1., 0., 0., 0.]);
    }

    #[test]
    fn reads_split_programs_and_rejects_invalid_headers_and_end_flags() {
        let mem = fixture();
        let code = read_program(&mem, VS).unwrap();
        assert_eq!(code.len(), 2);
        assert_eq!(code[0][3], 0xf800);
        for (address, word) in [
            (PROGRAM, 0x0010_0B04),
            (PROGRAM, (3 << 18) | 0xB00),
            (PROGRAM + 20, (8 << 18) | 0xB00),
            (PROGRAM + 16, 0xF801),
            (PROGRAM + 36, 0),
            (VS + 8, MAX_VSH11_INSTRUCTIONS as u32 + 1),
            (VS + 12, 9),
        ] {
            let before = mem.read_u32(address).unwrap();
            mem.write_u32(address, word).unwrap();
            assert!(read_program(&mem, VS).is_none());
            mem.write_u32(address, before).unwrap();
        }
        assert!(read_program(&mem, u32::MAX).is_none());
    }

    #[test]
    fn screen_light_uses_texture_squared_and_needs_no_camera_upload() {
        let mem = fixture();
        mem.write_f32(CONSTANTS + 112 * 16, 0.0).unwrap();
        let mut st = D3d8HleState::new();
        st.active_vertex_shader = 0x144;
        st.bound_textures[0] = VS + 0x800;
        mem.write_u32(VS + 0x80c, 0x0871_0b29).unwrap();
        st.tex_stage_states[0][12..20].copy_from_slice(&[5, 1, 2, 2, 2, 1, 2, 2]);
        let layout = VertexLayout {
            stride: 48,
            attributes: vec![
                VertexAttribute {
                    location: 0,
                    offset: 0,
                    format: VertexFormat::Float4,
                },
                VertexAttribute {
                    location: 2,
                    offset: 16,
                    format: VertexFormat::Unorm8x4,
                },
                VertexAttribute {
                    location: 3,
                    offset: 20,
                    format: VertexFormat::Float2,
                },
            ],
        };
        for width in [640, 320, 640] {
            let bridge = GpuBridge::new(width, 480);
            let m = resolve(&mem, &mut st, &layout, &bridge).unwrap();
            assert_eq!(m.stages, 1);
            assert!(m.vs_wgsl.as_ref().contains(&format!("2.0 / {width}.0")));
            let fs = m.fs_wgsl.as_ref();
            assert!(fs.contains("textureSample("));
            assert!(fs.matches("t0.rgb").count() >= 2);
            assert!(fs.contains("s_rgb_ab * 2.0"));
            assert!(fs.contains("t0.a"));
        }
        assert_eq!(st.materials.vertex.len(), 2);
        assert_eq!(st.materials.pixel.len(), 1);
    }

    #[test]
    fn disabling_the_first_texture_stage_keeps_the_vertex_program_and_diffuse_color() {
        let mem = fixture();
        let mut st = D3d8HleState::new();
        st.active_vertex_shader = VS | 1;
        st.bound_textures[0] = 0x1234;
        st.tex_stage_states[0][12] = 1;
        let layout = VertexLayout {
            stride: 12,
            attributes: vec![VertexAttribute {
                location: 0,
                offset: 0,
                format: VertexFormat::Float3,
            }],
        };
        let bridge = GpuBridge::new(640, 480);
        let m = resolve(&mem, &mut st, &layout, &bridge).unwrap();
        assert_eq!(m.stages, 0);
        assert!(!m.fs_wgsl.as_ref().contains("textureSample("));
        assert!(m.fs_wgsl.as_ref().contains("v0.rgb"));
        assert!(m.fs_wgsl.as_ref().contains("v0.a"));
    }

    #[test]
    fn unbound_texture_preserves_program_alpha_and_refreshes_constants() {
        let mem = fixture();
        let mut st = D3d8HleState::new();
        st.active_vertex_shader = VS | 1;
        st.active_pixel_shader = PS;
        st.render_states[0x3a] = 0x0204;
        st.render_states[0x3c] = 1;
        st.render_states[0x3d] = 64;
        st.ps_constants_written = 1;
        let layout = VertexLayout {
            stride: 12,
            attributes: vec![VertexAttribute {
                location: 0,
                offset: 0,
                format: VertexFormat::Float3,
            }],
        };
        let bridge = GpuBridge::new(640, 480);
        let m = resolve(&mem, &mut st, &layout, &bridge).unwrap();
        assert_eq!(m.stages, 0);
        assert!(m.fs_wgsl.as_ref().contains("uniforms.constants[16u].a"));
        assert!(m.fs_wgsl.as_ref().contains("out_alpha > alpha_thresh"));
        assert!(!m.fs_wgsl.as_ref().contains("textureSample("));
        let read = |buf: &[u8], i: usize| f32::from_le_bytes(buf[i..i + 4].try_into().unwrap());
        assert_eq!(read(&m.uniforms, 112 * 16), 2.25);
        assert_eq!(read(&m.uniforms, VERTEX_BANK_BYTES + 16 * 16 + 12), 0.0);
        assert_eq!(read(&m.uniforms, VERTEX_BANK_BYTES + 20 * 16), 64.0 / 255.0);
        mem.write_f32(CONSTANTS + 112 * 16, 1.5).unwrap();
        st.ps_constants[0][3] = 0.5;
        let m = resolve(&mem, &mut st, &layout, &bridge).unwrap();
        assert_eq!(read(&m.uniforms, 112 * 16), 1.5);
        assert_eq!(read(&m.uniforms, VERTEX_BANK_BYTES + 16 * 16 + 12), 0.5);
        assert_eq!(st.materials.vertex.len(), 1);
        assert_eq!(st.materials.pixel.len(), 1);
        mem.write_f32(CONSTANTS + 112 * 16, f32::NAN).unwrap();
        assert!(resolve(&mem, &mut st, &layout, &bridge).is_none());
    }
}

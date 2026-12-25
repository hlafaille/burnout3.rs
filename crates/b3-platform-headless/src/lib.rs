//! `b3-platform-headless` — deterministic software/recording [`PlatformBackend`].

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};

use b3_platform::{
    AudioSink, BufferId, ColorTarget, DrawCall, GamepadState, GpuDevice, InputSource, PipelineDesc,
    PipelineId, PlatformBackend, ShaderFormatCap, ShaderId, ShaderStage, TextureDesc, TextureId,
    WindowControl, WindowHost,
};

const FNV1A_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV1A_PRIME: u64 = 0x0000_0100_0000_01b3;
const MAX_GAMEPAD_PORTS: usize = 4;

/// Draw call snapshot captured by [`HeadlessBackend`].
#[derive(Clone, Debug, PartialEq)]
pub struct RecordedDraw {
    pub call: DrawCall,
    pub render_target: Option<ColorTarget>,
    pub viewport: [f32; 6],
    pub scissor: (i32, i32, u32, u32),
}

struct HeadlessWindow {
    width: u32,
    height: u32,
    quit_requested: bool,
}

impl WindowHost for HeadlessWindow {
    fn poll_events(&mut self) -> WindowControl {
        if self.quit_requested {
            WindowControl::Quit
        } else {
            WindowControl::Continue
        }
    }

    fn swapchain_size(&self) -> (u32, u32) {
        (self.width, self.height)
    }
}

struct HeadlessGpu {
    framebuffer: Vec<u8>,
    render_target: Option<ColorTarget>,
    last_clear_color: [f32; 4],
    last_clear_depth: f32,
    last_clear_stencil: u8,
    viewport: [f32; 6],
    scissor: (i32, i32, u32, u32),
    frame_count: u64,
    next_id: u64,
    textures: BTreeMap<u64, TextureDesc>,
    texture_data: BTreeMap<u64, BTreeMap<u32, Vec<u8>>>,
    buffers: BTreeMap<u64, Vec<u8>>,
    shaders: BTreeMap<u64, (ShaderStage, String)>,
    pipelines: BTreeMap<u64, PipelineDesc>,
    recorded_draws: Vec<RecordedDraw>,
}

impl HeadlessGpu {
    fn new(width: u32, height: u32) -> Self {
        let pixel_bytes = (width as usize)
            .checked_mul(height as usize)
            .and_then(|pixels| pixels.checked_mul(4))
            .expect("framebuffer dimensions overflow usize");
        Self {
            framebuffer: vec![0; pixel_bytes],
            render_target: None,
            last_clear_color: [0.0; 4],
            last_clear_depth: 1.0,
            last_clear_stencil: 0,
            viewport: [0.0, 0.0, width as f32, height as f32, 0.0, 1.0],
            scissor: (0, 0, width, height),
            frame_count: 0,
            next_id: 1,
            textures: BTreeMap::new(),
            texture_data: BTreeMap::new(),
            buffers: BTreeMap::new(),
            shaders: BTreeMap::new(),
            pipelines: BTreeMap::new(),
            recorded_draws: Vec::new(),
        }
    }

    fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn frame_checksum(&self) -> u64 {
        let mut hash = FNV1A_OFFSET_BASIS;
        for &byte in &self.framebuffer {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(FNV1A_PRIME);
        }
        hash
    }
}

impl GpuDevice for HeadlessGpu {
    fn shader_format_cap(&self) -> ShaderFormatCap {
        ShaderFormatCap::SpirV
    }

    fn create_texture(&mut self, desc: TextureDesc) -> TextureId {
        let id = self.alloc_id();
        self.textures.insert(id, desc);
        self.texture_data.insert(id, BTreeMap::new());
        TextureId(id)
    }

    fn upload_texture_data(&mut self, id: TextureId, mip_level: u32, data: &[u8]) {
        if let Some(mips) = self.texture_data.get_mut(&id.0) {
            mips.insert(mip_level, data.to_vec());
        }
    }

    fn destroy_texture(&mut self, id: TextureId) {
        self.textures.remove(&id.0);
        self.texture_data.remove(&id.0);
    }

    fn create_buffer(&mut self, size: usize) -> BufferId {
        let id = self.alloc_id();
        self.buffers.insert(id, vec![0; size]);
        BufferId(id)
    }

    fn upload_buffer_data(&mut self, id: BufferId, offset: usize, data: &[u8]) {
        if let Some(buf) = self.buffers.get_mut(&id.0) {
            let end = offset.saturating_add(data.len());
            if end > buf.len() {
                buf.resize(end, 0);
            }
            buf[offset..end].copy_from_slice(data);
        }
    }

    fn destroy_buffer(&mut self, id: BufferId) {
        self.buffers.remove(&id.0);
    }

    fn create_shader_wgsl(&mut self, stage: ShaderStage, wgsl_source: &str) -> ShaderId {
        let id = self.alloc_id();
        self.shaders.insert(id, (stage, wgsl_source.to_owned()));
        ShaderId(id)
    }

    fn create_pipeline(&mut self, desc: PipelineDesc) -> PipelineId {
        let id = self.alloc_id();
        self.pipelines.insert(id, desc);
        PipelineId(id)
    }

    fn set_render_target(&mut self, target: Option<ColorTarget>) {
        self.render_target = target;
    }

    fn clear_color(&mut self, rgba: [f32; 4]) {
        let dst = if let Some(ColorTarget { texture: id, layer }) = self.render_target {
            let desc = self.textures[&id.0];
            let bytes = self
                .texture_data
                .entry(id.0)
                .or_default()
                .entry(layer * desc.mip_levels)
                .or_default();
            bytes.resize(desc.width as usize * desc.height as usize * 4, 0);
            bytes
        } else {
            self.last_clear_color = rgba;
            &mut self.framebuffer
        };
        let pixel = [
            float_to_unorm8(rgba[0]),
            float_to_unorm8(rgba[1]),
            float_to_unorm8(rgba[2]),
            float_to_unorm8(rgba[3]),
        ];
        dst.as_chunks_mut::<4>().0.fill(pixel);
    }

    fn clear_depth_stencil(&mut self, depth: f32, stencil: u8) {
        self.last_clear_depth = depth;
        self.last_clear_stencil = stencil;
    }

    fn set_viewport(
        &mut self,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        min_depth: f32,
        max_depth: f32,
    ) {
        self.viewport = [x, y, width, height, min_depth, max_depth];
    }

    fn set_scissor(&mut self, x: i32, y: i32, width: u32, height: u32) {
        self.scissor = (x, y, width, height);
    }

    fn draw(&mut self, call: &DrawCall) {
        self.recorded_draws.push(RecordedDraw {
            call: call.clone(),
            render_target: self.render_target,
            viewport: self.viewport,
            scissor: self.scissor,
        });
    }

    fn present(&mut self) {
        self.frame_count += 1;
    }
}

fn float_to_unorm8(value: f32) -> u8 {
    (value.clamp(0.0, 1.0) * 255.0).round() as u8
}

#[derive(Clone, Default)]
struct HeadlessAudio {
    samples: Arc<Mutex<Vec<f32>>>,
}

impl AudioSink for HeadlessAudio {
    fn push_stereo_f32(&self, samples: &[f32]) {
        let mut guard = self.samples.lock().expect("headless audio mutex poisoned");
        guard.extend_from_slice(samples);
    }
}

#[derive(Clone, Default)]
struct HeadlessInput {
    queues: Arc<Mutex<[VecDeque<GamepadState>; MAX_GAMEPAD_PORTS]>>,
}

impl HeadlessInput {
    fn enqueue(&self, port: u8, state: GamepadState) {
        let index = usize::from(port);
        if index < MAX_GAMEPAD_PORTS {
            let mut guard = self.queues.lock().expect("headless input mutex poisoned");
            guard[index].push_back(state);
        }
    }
}

impl InputSource for HeadlessInput {
    fn poll_gamepad(&self, port: u8) -> Option<GamepadState> {
        let index = usize::from(port);
        if index >= MAX_GAMEPAD_PORTS {
            return None;
        }
        let mut guard = self.queues.lock().expect("headless input mutex poisoned");
        guard[index].pop_front()
    }
}

/// Deterministic headless platform backend for tests and offline verification.
pub struct HeadlessBackend {
    window: HeadlessWindow,
    gpu: HeadlessGpu,
    audio: HeadlessAudio,
    input: HeadlessInput,
}

impl HeadlessBackend {
    /// Creates a new headless backend with an RGBA8 software framebuffer.
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            window: HeadlessWindow {
                width,
                height,
                quit_requested: false,
            },
            gpu: HeadlessGpu::new(width, height),
            audio: HeadlessAudio::default(),
            input: HeadlessInput::default(),
        }
    }

    /// Computes a deterministic 64-bit FNV-1a checksum over the RGBA8 framebuffer.
    pub fn frame_checksum(&self) -> u64 {
        self.gpu.frame_checksum()
    }

    /// Returns the raw RGBA8 software framebuffer bytes.
    pub fn framebuffer(&self) -> &[u8] {
        &self.gpu.framebuffer
    }

    /// Returns the number of presented frames.
    pub fn frame_count(&self) -> u64 {
        self.gpu.frame_count
    }

    /// Returns all recorded draw calls along with active viewport/scissor state.
    pub fn recorded_draws(&self) -> &[RecordedDraw] {
        &self.gpu.recorded_draws
    }

    /// Returns the most recent clear color passed to [`GpuDevice::clear_color`].
    pub fn last_clear_color(&self) -> [f32; 4] {
        self.gpu.last_clear_color
    }

    /// Returns a copy of all captured stereo `f32` audio samples.
    pub fn captured_audio_samples(&self) -> Vec<f32> {
        self.audio
            .samples
            .lock()
            .expect("headless audio mutex poisoned")
            .clone()
    }

    /// Queues a scripted gamepad state snapshot for the specified port (`0..4`).
    pub fn enqueue_gamepad_state(&self, port: u8, state: GamepadState) {
        self.input.enqueue(port, state);
    }

    /// Signals that subsequent [`WindowHost::poll_events`] calls return [`WindowControl::Quit`].
    pub fn request_quit(&mut self) {
        self.window.quit_requested = true;
    }
}

impl PlatformBackend for HeadlessBackend {
    fn window(&self) -> &dyn WindowHost {
        &self.window
    }

    fn window_mut(&mut self) -> &mut dyn WindowHost {
        &mut self.window
    }

    fn gpu(&self) -> &dyn GpuDevice {
        &self.gpu
    }

    fn gpu_mut(&mut self) -> &mut dyn GpuDevice {
        &mut self.gpu
    }

    fn audio(&self) -> &dyn AudioSink {
        &self.audio
    }

    fn input(&self) -> &dyn InputSource {
        &self.input
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use b3_platform::{
        BlendFactor, CompareOp, CullMode, PrimitiveTopology, TextureFormat, VertexAttribute,
        VertexFormat, VertexLayout,
    };

    #[test]
    fn clearing_a_texture_does_not_clear_the_display() {
        let mut gpu = HeadlessGpu::new(8, 8);
        gpu.clear_color([1.0; 4]);
        let original = gpu.frame_checksum();
        let id = gpu.create_texture(TextureDesc {
            width: 2,
            height: 4,
            format: b3_platform::TextureFormat::DisplayColor,
            mip_levels: 1,
        });
        gpu.set_render_target(Some(ColorTarget {
            texture: id,
            layer: 0,
        }));
        gpu.clear_color([0.0, 0.0, 0.0, 1.0]);
        assert_eq!(gpu.frame_checksum(), original);
        assert_eq!(gpu.texture_data[&id.0][&0], [0, 0, 0, 255].repeat(8));
        gpu.set_render_target(None);
        gpu.clear_color([0.0; 4]);
        assert_ne!(gpu.frame_checksum(), original);
    }

    #[test]
    fn headless_backend_records_frame_checksum_audio_and_scripted_input() {
        let mut backend = HeadlessBackend::new(640, 480);
        let empty_hash = backend.frame_checksum();
        backend.gpu_mut().clear_color([0.1, 0.2, 0.4, 1.0]);
        backend.gpu_mut().present();
        assert_ne!(backend.frame_checksum(), empty_hash);
        assert_eq!(backend.frame_count(), 1);
        assert_eq!(backend.last_clear_color(), [0.1, 0.2, 0.4, 1.0]);
        assert_eq!(backend.framebuffer().len(), 640 * 480 * 4);

        backend.audio().push_stereo_f32(&[0.25, -0.25, 0.5, -0.5]);
        assert_eq!(backend.captured_audio_samples().len(), 4);

        let mut pad = GamepadState::default();
        pad.analog_buttons[0] = 255; // Xbox 'A' button
        backend.enqueue_gamepad_state(0, pad);
        assert_eq!(
            backend.input().poll_gamepad(0).unwrap().analog_buttons[0],
            255
        );
        assert!(backend.input().poll_gamepad(0).is_none());
    }

    #[test]
    fn headless_backend_tracks_resources_draws_and_quit() {
        let mut backend = HeadlessBackend::new(320, 240);
        assert_eq!(backend.window().swapchain_size(), (320, 240));
        assert_eq!(backend.window_mut().poll_events(), WindowControl::Continue);

        let gpu = backend.gpu_mut();
        assert_eq!(gpu.shader_format_cap(), ShaderFormatCap::SpirV);

        let tex = gpu.create_texture(TextureDesc {
            width: 4,
            height: 4,
            format: TextureFormat::Rgba8Unorm,
            mip_levels: 1,
        });
        gpu.upload_texture_data(tex, 0, &[255; 4 * 4 * 4]);

        let vbuf = gpu.create_buffer(48);
        gpu.upload_buffer_data(vbuf, 0, &[1u8; 48]);

        let vs = gpu.create_shader_wgsl(ShaderStage::Vertex, "@vertex fn main() {}");
        let fs = gpu.create_shader_wgsl(ShaderStage::Fragment, "@fragment fn main() {}");

        let pipeline = gpu.create_pipeline(PipelineDesc {
            vertex_shader: vs,
            fragment_shader: fs,
            layout: VertexLayout {
                stride: 16,
                attributes: vec![VertexAttribute {
                    location: 0,
                    offset: 0,
                    format: VertexFormat::Float4,
                }],
            },
            topology: PrimitiveTopology::TriangleList,
            cull: CullMode::Back,
            depth_test: true,
            depth_write: true,
            depth_op: CompareOp::LessEqual,
            blend_enabled: false,
            src_blend: BlendFactor::One,
            dst_blend: BlendFactor::Zero,
        });

        gpu.clear_depth_stencil(0.5, 1);
        gpu.set_viewport(0.0, 0.0, 320.0, 240.0, 0.0, 1.0);
        gpu.set_scissor(10, 20, 100, 80);

        let call = DrawCall {
            samplers: Vec::new(),
            pipeline,
            vertex_buffer: vbuf,
            index_buffer: None,
            textures: vec![tex],
            uniform_bytes: vec![0, 1, 2, 3],
            vertex_count: 3,
            index_count: 0,
            first_vertex: 0,
            first_index: 0,
        };
        gpu.draw(&call);
        gpu.destroy_texture(tex);
        gpu.destroy_buffer(vbuf);

        let draws = backend.recorded_draws();
        assert_eq!(draws.len(), 1);
        assert_eq!(draws[0].call, call);
        assert_eq!(draws[0].viewport, [0.0, 0.0, 320.0, 240.0, 0.0, 1.0]);
        assert_eq!(draws[0].scissor, (10, 20, 100, 80));

        backend.request_quit();
        assert_eq!(backend.window_mut().poll_events(), WindowControl::Quit);
    }
}

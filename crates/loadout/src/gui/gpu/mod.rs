//! The GUI's graphics-accelerated renderer: wgpu (Metal, Vulkan, DX12, GL) drawing the same layers
//! as [`super::paint::paint`], in the same order: the base background, the slot images, then the
//! [`Op`]s (explicit cell backgrounds, glyphs, underlines, sized text and links).
//!
//! - Glyphs and sized text come from the same [`super::font::Fonts`] masks as the CPU painter, kept in
//!   an `R8` atlas; each op is one instanced quad, blended in submission order as the CPU paints.
//! - A slot image is its CPU raster (`rasterize_slot`, unchanged) in an `Rgba8Uint` texture, uploaded
//!   when the raster changes. The per-frame time-map warp runs in the fragment shader from a small
//!   column table: per destination column the source column and the 8-bit weight of the next one,
//!   exactly the [`ColumnMap`] the CPU warp reads, mixed in linear light with the same integer
//!   arithmetic and tables as `blend_packed`. So both renderers show the same pixels and no warp or
//!   blit runs on the CPU.
//! - Everything draws into an `Rgba8Unorm` frame texture (bytes / 255, no sRGB conversion, as the CPU
//!   canvas works on bytes); presenting copies it to the window surface, and a screenshot reads it
//!   back.

use std::collections::HashMap;
use std::io;
use std::rc::Rc;
use std::sync::{Arc, OnceLock};

use bytemuck::{Pod, Zeroable};
use wgpu::util::DeviceExt;

use super::font::{CellMetrics, Mask};
use super::paint::{Canvas, Look, MaskKey, Op, image_rects, pack};
use crate::gfx::{ColumnMap, SlotImage};

const SHADER: &str = include_str!("shader.wgsl");
const PRESENT: &str = include_str!("present.wgsl");
/// Columns per row of the column table (shader `COLUMN_ROW`).
const COLUMN_ROW: u32 = 1024;
/// Entries per row of the linear-light tables (shader `LUT_ROW`).
const LUT_ROW: u32 = 256;
/// Atlas side in texels at first; a frame whose masks don't fit grows it (up to the device's limit).
const ATLAS: u32 = 2048;

/// Which renderer the GUI uses: `LOADOUT_GUI_RENDERER=cpu|gpu` forces one (a forced `gpu` that
/// cannot start is an error, never the CPU path); unset picks the GPU when an adapter works.
pub const RENDERER_ENV: &str = "LOADOUT_GUI_RENDERER";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    Auto,
    Cpu,
    Gpu,
}

/// The renderer choice from [`RENDERER_ENV`]; an unknown value is an error.
pub fn choice() -> io::Result<Choice> {
    parse_choice(std::env::var(RENDERER_ENV).ok().as_deref())
}

fn parse_choice(v: Option<&str>) -> io::Result<Choice> {
    match v {
        None | Some("") => Ok(Choice::Auto),
        Some("cpu") => Ok(Choice::Cpu),
        Some("gpu") => Ok(Choice::Gpu),
        Some(v) => Err(io::Error::other(format!("{RENDERER_ENV}={v}: expected cpu or gpu"))),
    }
}

fn gpu_error(what: &str, e: impl std::fmt::Display) -> io::Error {
    io::Error::other(format!("gpu: {what}: {e}"))
}

/// What the dump reports: `gpu <backend> <adapter>`.
pub fn describe(info: &wgpu::AdapterInfo) -> String {
    format!("gpu {:?} {}", info.backend, info.name)
}

/// The backends tried in turn, each on its own instance. On Windows DX12 comes before Vulkan: its
/// DirectComposition swapchain composites alpha (`windowOpacity`), Vulkan's Win32 surfaces opaque only.
/// GL comes last, only when nothing before it has a usable adapter: an instance with GL probes EGL,
/// which makes Mesa print warnings to stderr wherever its DRI2 screen fails (a KMS VM) even when
/// Vulkan works.
const TIERS: &[wgpu::Backends] = if cfg!(windows) {
    &[wgpu::Backends::DX12, wgpu::Backends::VULKAN, wgpu::Backends::GL]
} else {
    &[wgpu::Backends::METAL.union(wgpu::Backends::VULKAN), wgpu::Backends::GL]
};

/// Every backend the GUI may use.
fn backends() -> wgpu::Backends {
    TIERS.iter().fold(wgpu::Backends::empty(), |all, &b| all | b)
}

/// The process-wide wgpu instance for `TIERS[tier]`, made on first use and never dropped. Renderers,
/// devices and surfaces come and go; the instance does not, because dropping the last one makes the
/// Vulkan loader unload the driver (on Windows NVIDIA's nvoglv64.dll), and a driver worker thread
/// another instance just started then runs freed code: an access violation seen with parallel GPU
/// tests on an NVIDIA T550, and possible in the GUI whenever its renderer is dropped.
fn instance(tier: usize) -> &'static wgpu::Instance {
    static INSTANCES: [OnceLock<wgpu::Instance>; 3] = [const { OnceLock::new() }; 3];
    INSTANCES[tier].get_or_init(|| {
        let mut desc = wgpu::InstanceDescriptor {
            backends: TIERS[tier],
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        };
        // a swapchain on a composition visual: the only DX12 surface with an alpha mode but opaque
        desc.backend_options.dx12.presentation_system = wgpu::Dx12SwapchainKind::DxgiFromVisual;
        wgpu::Instance::new(desc)
    })
}

/// Opens a device with `try_open` on each tier's instance in turn until one works; the error names
/// every adapter seen.
fn open_any<T>(mut try_open: impl FnMut(&'static wgpu::Instance) -> io::Result<T>) -> io::Result<T> {
    let mut errors = Vec::new();
    for (tier, backends) in TIERS.iter().enumerate() {
        let instance = instance(tier);
        match try_open(instance) {
            Ok(v) => return Ok(v),
            Err(e) => errors.push(format!("{backends:?}: {e}, adapters: {}", adapters_report(instance))),
        }
    }
    Err(io::Error::other(errors.join("; ")))
}

/// A device on the best adapter `instance` offers that can present to `surface` (any, without one):
/// a real GPU when there is one, else the fallback (software) adapter — lavapipe, llvmpipe, WARP.
fn open(instance: &'static wgpu::Instance, surface: Option<&wgpu::Surface<'_>>) -> io::Result<Device> {
    let request = |fallback: bool| {
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            force_fallback_adapter: fallback,
            compatible_surface: surface,
            ..Default::default()
        }))
    };
    let adapter = match request(false) {
        Ok(a) => a,
        Err(first) => request(true).map_err(|e| gpu_error("no adapter", format!("{first}; fallback: {e}")))?,
    };
    let info = adapter.get_info();
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("loadout"),
        required_limits: adapter.limits(),
        ..Default::default()
    }))
    .map_err(|e| gpu_error("device", e))?;
    // an error nobody waited for, or a lost device (driver reset, sleep), panics by default: here it
    // marks the renderer failed, and the GUI goes on with the CPU painter
    let failed = Arc::new(Failure::default());
    let f = failed.clone();
    device.on_uncaptured_error(Arc::new(move |e: wgpu::Error| f.set(format!("gpu error: {e}"))));
    let f = failed.clone();
    device.set_device_lost_callback(move |reason, msg| f.set(format!("gpu device lost ({reason:?}): {msg}")));
    Ok(Device {
        instance,
        adapter,
        device,
        queue,
        info,
        failed,
    })
}

/// Every adapter `instance` sees, for a report when none could be opened.
fn adapters_report(instance: &wgpu::Instance) -> String {
    let all = pollster::block_on(instance.enumerate_adapters(backends()));
    if all.is_empty() {
        return "no adapters".into();
    }
    all.iter()
        .map(|a| {
            let i = a.get_info();
            format!("{:?} {} ({:?})", i.backend, i.name, i.device_type)
        })
        .collect::<Vec<_>>()
        .join("; ")
}

pub struct Device {
    /// the process-wide instance the device came from ([`instance`]), which outlives it
    instance: &'static wgpu::Instance,
    pub adapter: wgpu::Adapter,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub info: wgpu::AdapterInfo,
    failed: Arc<Failure>,
}

/// Why the GPU stopped working, set from wgpu's callbacks (any thread); the first reason wins.
#[derive(Default)]
pub struct Failure {
    reason: std::sync::Mutex<Option<String>>,
    /// wakes the event loop when the GPU fails, so the switch to the CPU painter happens at once
    /// even while nothing else would redraw
    wake: std::sync::Mutex<Option<Waker>>,
}

/// Wakes the GUI's event loop (from any thread).
pub type Waker = Arc<dyn Fn() + Send + Sync>;

impl Failure {
    pub fn set(&self, reason: String) {
        let first = match self.reason.lock() {
            Ok(mut r) => {
                let first = r.is_none();
                r.get_or_insert(reason);
                first
            }
            Err(_) => false,
        };
        if first
            && let Ok(w) = self.wake.lock()
            && let Some(w) = w.as_ref()
        {
            w();
        }
    }

    fn set_waker(&self, wake: Waker) {
        if let Ok(mut w) = self.wake.lock() {
            *w = Some(wake);
        }
    }

    pub fn get(&self) -> Option<String> {
        self.reason.lock().ok().and_then(|r| r.clone())
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct Quad {
    rect: [f32; 4],
    uv: [f32; 2],
    /// 0 a fill, 1 a glyph, 2 a glyph composited as macOS kitty's
    kind: f32,
    color: [f32; 4],
    /// a glyph's background
    under: [f32; 4],
}

/// A pass drawing into `view` of the frame.
fn frame_pass<'e>(
    enc: &'e mut wgpu::CommandEncoder,
    view: &wgpu::TextureView,
    load: wgpu::LoadOp<wgpu::Color>,
) -> wgpu::RenderPass<'e> {
    enc.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("frame"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load,
                store: wgpu::StoreOp::Store,
            },
        })],
        ..Default::default()
    })
}

/// Consecutive quads of one kind, in order: (fills, instance range). Fills and masks draw with
/// different blending, and the order between them is the painting order.
fn runs(quads: &[Quad]) -> Vec<(bool, std::ops::Range<u32>)> {
    let mut out: Vec<(bool, std::ops::Range<u32>)> = Vec::new();
    for (i, q) in quads.iter().enumerate() {
        let (fill, i) = (q.kind < 0.5, i as u32);
        match out.last_mut() {
            Some((f, r)) if *f == fill => r.end = i + 1,
            _ => out.push((fill, i..i + 1)),
        }
    }
    out
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct ViewUniform {
    size: [f32; 2],
    pad: [f32; 2],
}

/// A glyph atlas: masks packed in shelves, kept by [`MaskKey`]. A full atlas is emptied and the
/// frame's masks are packed again.
struct Atlas {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    side: u32,
    /// where each mask sits; the `Rc` keeps a shared mask's address from being reused
    slots: HashMap<MaskKey, ([u32; 2], Rc<Mask>)>,
    shelf: (u32, u32, u32),
}

impl Atlas {
    fn new(device: &wgpu::Device, side: u32) -> Self {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("glyph atlas"),
            size: wgpu::Extent3d {
                width: side,
                height: side,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        Self {
            texture,
            view,
            side,
            slots: HashMap::new(),
            shelf: (0, 0, 0),
        }
    }

    /// The atlas position of `mask`, uploading it first if new; `None` when it does not fit even in
    /// an empty atlas (or the atlas is full this frame: the caller empties it and retries).
    fn place(&mut self, queue: &wgpu::Queue, key: MaskKey, mask: &Rc<Mask>) -> Option<[u32; 2]> {
        if let Some((at, _)) = self.slots.get(&key) {
            return Some(*at);
        }
        let (w, h) = (mask.width as u32, mask.height as u32);
        if w == 0 || h == 0 {
            return Some([0, 0]);
        }
        let side = self.side;
        if w > side || h > side {
            return None;
        }
        let (mut x, mut y, mut row_h) = self.shelf;
        if x + w > side {
            (x, y, row_h) = (0, y + row_h, 0);
        }
        if y + h > side {
            return None;
        }
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &self.texture,
                mip_level: 0,
                origin: wgpu::Origin3d { x, y, z: 0 },
                aspect: wgpu::TextureAspect::All,
            },
            &mask.data,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(w),
                rows_per_image: Some(h),
            },
            wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
        );
        self.shelf = (x + w + 1, y, row_h.max(h + 1));
        self.slots.insert(key, ([x, y], mask.clone()));
        Some([x, y])
    }

    fn clear(&mut self) {
        self.slots.clear();
        self.shelf = (0, 0, 0);
    }
}

/// One slot image on the GPU: its raster, its column table and their bind group.
/// A vertex buffer kept across frames, grown (doubled) when a frame needs more.
struct Reused {
    label: &'static str,
    buf: Option<wgpu::Buffer>,
}

impl Reused {
    const fn new(label: &'static str) -> Self {
        Self { label, buf: None }
    }

    /// The buffer holding `data` (at least 16 bytes, so it is never empty).
    fn write(&mut self, gpu: &Device, data: &[u8]) -> wgpu::Buffer {
        let need = (data.len() as u64).max(16);
        if self.buf.as_ref().is_none_or(|b| b.size() < need) {
            let size = need.next_power_of_two();
            self.buf = Some(gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(self.label),
                size,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }));
        }
        let buf = self.buf.clone().expect("made above");
        if !data.is_empty() {
            gpu.queue.write_buffer(&buf, 0, data);
        }
        buf
    }
}

struct ImageTex {
    raster: u64,
    size: (u32, u32),
    raster_tex: wgpu::Texture,
    columns_tex: wgpu::Texture,
    columns_len: u32,
    bind: wgpu::BindGroup,
}

/// The column table of `map`: per destination column `(x0 << 8) | weight`, or `u32::MAX` for none,
/// `COLUMN_ROW` (1024) columns per row.
pub fn column_codes(map: &ColumnMap) -> Vec<u32> {
    let n = map.x0.len();
    let rows = n.div_ceil(COLUMN_ROW as usize).max(1);
    let mut codes = vec![u32::MAX; rows * COLUMN_ROW as usize];
    for (i, (&x0, &w)) in map.x0.iter().zip(&map.w1).enumerate() {
        if x0 != u32::MAX {
            codes[i] = (x0 << 8) | u32::from(w);
        }
    }
    codes
}

/// The warp's linear-light tables ([`crate::gfx::LinearLut`]) for the shader, [`LUT_ROW`] entries per
/// row: row 0 sRGB byte → linear, rows 1.. linear → sRGB byte.
fn lut_texture(device: &wgpu::Device, queue: &wgpu::Queue) -> wgpu::TextureView {
    let lut = crate::gfx::linear_lut();
    let texels: Vec<u32> = lut
        .to_linear
        .iter()
        .map(|&l| u32::from(l))
        .chain(lut.to_srgb.iter().map(|&c| u32::from(c)))
        .collect();
    let rows = texels.len() as u32 / LUT_ROW;
    let size = wgpu::Extent3d {
        width: LUT_ROW,
        height: rows,
        depth_or_array_layers: 1,
    };
    let texture = device.create_texture_with_data(
        queue,
        &wgpu::TextureDescriptor {
            label: Some("linear light"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R32Uint,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        },
        wgpu::util::TextureDataOrder::LayerMajor,
        bytemuck::cast_slice(&texels),
    );
    texture.create_view(&wgpu::TextureViewDescriptor::default())
}

/// The drawing state of one GUI: pipelines, the atlas, slot image textures and the frame target.
pub struct Renderer {
    gpu: Device,
    quad_pipeline: wgpu::RenderPipeline,
    fill_pipeline: wgpu::RenderPipeline,
    image_pipeline: wgpu::RenderPipeline,
    blit_module: wgpu::ShaderModule,
    blit_layout: wgpu::BindGroupLayout,
    image_layout: wgpu::BindGroupLayout,
    /// [`lut_texture`]
    lut: wgpu::TextureView,
    view_buf: wgpu::Buffer,
    main_bind: wgpu::BindGroup,
    main_layout: wgpu::BindGroupLayout,
    atlas: Atlas,
    /// the atlas could not hold a frame's masks even after growing: reported once
    overflowed: bool,
    rect_buf: Reused,
    quad_buf: Reused,
    /// the present pass's bind group, for the frame texture it was made for
    present_bind: Option<(wgpu::TextureView, wgpu::BindGroup)>,
    images: HashMap<usize, ImageTex>,
    frame: Option<(wgpu::Texture, wgpu::TextureView, (u32, u32))>,
    /// the frame's [`FRAME_SRGB`] view
    frame_srgb: Option<wgpu::TextureView>,
    blits: HashMap<(wgpu::TextureFormat, u32), wgpu::RenderPipeline>,
}

const FRAME_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
/// The frame's other view, which glyphs draw through.
const FRAME_SRGB: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8UnormSrgb;

impl Renderer {
    pub fn new(gpu: Device) -> Self {
        let device = &gpu.device;
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("gui"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let blit_module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("gui present"),
            source: wgpu::ShaderSource::Wgsl(PRESENT.into()),
        });
        let tex_entry = |binding: u32, sample_type: wgpu::TextureSampleType| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type,
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let float = wgpu::TextureSampleType::Float { filterable: false };
        let main_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("view + atlas"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                tex_entry(1, float),
            ],
        });
        let image_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("raster + columns"),
            entries: &[
                tex_entry(0, wgpu::TextureSampleType::Uint),
                tex_entry(1, wgpu::TextureSampleType::Uint),
                tex_entry(2, wgpu::TextureSampleType::Uint),
            ],
        });
        let blit_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("frame"),
            entries: &[tex_entry(0, float)],
        });
        let view_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("view"),
            contents: bytemuck::bytes_of(&ViewUniform {
                size: [1.0, 1.0],
                pad: [0.0; 2],
            }),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        let atlas = Atlas::new(device, ATLAS.min(device.limits().max_texture_dimension_2d));
        let lut = lut_texture(device, &gpu.queue);
        let main_bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("view + atlas"),
            layout: &main_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: view_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&atlas.view),
                },
            ],
        });
        let target = [Some(wgpu::ColorTargetState {
            format: FRAME_FORMAT,
            blend: Some(wgpu::BlendState::ALPHA_BLENDING),
            write_mask: wgpu::ColorWrites::ALL,
        })];
        let quad_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("quads"),
            bind_group_layouts: &[Some(&main_layout)],
            immediate_size: 0,
        });
        let quad_attrs =
            wgpu::vertex_attr_array![0 => Float32x4, 1 => Float32x2, 2 => Float32, 3 => Float32x4, 4 => Float32x4];
        let quads_with = |entry: &str, format: wgpu::TextureFormat, blend: Option<wgpu::BlendState>| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("quads"),
                layout: Some(&quad_layout),
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some("vs_quad"),
                    compilation_options: Default::default(),
                    buffers: &[Some(wgpu::VertexBufferLayout {
                        array_stride: std::mem::size_of::<Quad>() as u64,
                        step_mode: wgpu::VertexStepMode::Instance,
                        attributes: &quad_attrs,
                    })],
                },
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some(entry),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        // glyphs blend in linear light through the frame's sRGB view
        let quad_pipeline = quads_with("fs_text", FRAME_SRGB, Some(wgpu::BlendState::ALPHA_BLENDING));
        // a fill replaces colour and opacity alike, as the CPU canvas's does
        let fill_pipeline = quads_with("fs_fill", FRAME_FORMAT, None);
        let image_pl_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("images"),
            bind_group_layouts: &[Some(&main_layout), Some(&image_layout)],
            immediate_size: 0,
        });
        let image_attrs = wgpu::vertex_attr_array![0 => Float32x4];
        let image_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("images"),
            layout: Some(&image_pl_layout),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs_image"),
                compilation_options: Default::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: 16,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &image_attrs,
                })],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs_image"),
                compilation_options: Default::default(),
                targets: &target,
            }),
            multiview_mask: None,
            cache: None,
        });
        Self {
            gpu,
            quad_pipeline,
            fill_pipeline,
            image_pipeline,
            blit_module,
            blit_layout,
            image_layout,
            lut,
            view_buf,
            main_bind,
            main_layout,
            atlas,
            overflowed: false,
            rect_buf: Reused::new("image rects"),
            quad_buf: Reused::new("quads"),
            present_bind: None,
            images: HashMap::new(),
            frame: None,
            frame_srgb: None,
            blits: HashMap::new(),
        }
    }

    pub fn info(&self) -> &wgpu::AdapterInfo {
        &self.gpu.info
    }

    /// The process-wide instance this renderer's device came from.
    pub fn instance(&self) -> &'static wgpu::Instance {
        self.gpu.instance
    }

    /// Why this renderer stopped working (an uncaptured GPU error, a lost device), if it did. Polls
    /// the device first, which runs a pending device-lost callback.
    pub fn failure(&self) -> Option<String> {
        if let Err(e) = self.gpu.device.poll(wgpu::PollType::Poll) {
            self.gpu.failed.set(format!("gpu device lost: {e}"));
        }
        self.gpu.failed.get()
    }

    /// Marks the renderer failed (a present or read back that errored).
    pub fn fail(&self, reason: String) {
        self.gpu.failed.set(reason);
    }

    /// Calls `wake` (once) when the renderer fails: an uncaptured error or a lost device arrive on
    /// wgpu's callbacks, maybe while the GUI sleeps.
    pub fn on_failure(&self, wake: Waker) {
        self.gpu.failed.set_waker(wake);
    }

    /// Destroys the device as a driver reset would (the `LOADOUT_GUI_FAIL_GPU_AFTER` test seam).
    pub fn destroy_device(&self) {
        self.gpu.device.destroy();
        let _ = self.gpu.device.poll(wgpu::PollType::wait_indefinitely());
    }

    pub fn device(&self) -> &Device {
        &self.gpu
    }

    fn frame_target(&mut self, size: (u32, u32)) -> wgpu::TextureView {
        if let Some((_, view, s)) = &self.frame
            && *s == size
        {
            return view.clone();
        }
        let texture = self.gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("frame"),
            size: wgpu::Extent3d {
                width: size.0,
                height: size.1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: FRAME_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[FRAME_SRGB],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        self.frame_srgb = Some(texture.create_view(&wgpu::TextureViewDescriptor {
            format: Some(FRAME_SRGB),
            ..Default::default()
        }));
        self.frame = Some((texture, view.clone(), size));
        view
    }

    /// The texture of slot `index` for `si`, (re)made when its raster or size changed; the column
    /// table is written every frame (a few KB).
    fn image(&mut self, index: usize, si: &SlotImage<'_>) -> Option<&ImageTex> {
        let (w, h) = (si.width, si.height());
        if w == 0 || h == 0 {
            return None;
        }
        let device = &self.gpu.device;
        let queue = &self.gpu.queue;
        let codes = column_codes(si.map);
        let rows = (codes.len() / COLUMN_ROW as usize) as u32;
        let stale = self
            .images
            .get(&index)
            .is_none_or(|t| t.raster != si.raster || t.size != (w, h) || t.columns_len != rows);
        if stale {
            let tex = |label, width, height, format| {
                device.create_texture(&wgpu::TextureDescriptor {
                    label: Some(label),
                    size: wgpu::Extent3d {
                        width,
                        height,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                    view_formats: &[],
                })
            };
            let raster_tex = tex("slot raster", w, h, wgpu::TextureFormat::Rgba8Uint);
            let columns_tex = tex("slot columns", COLUMN_ROW, rows, wgpu::TextureFormat::R32Uint);
            queue.write_texture(
                raster_tex.as_image_copy(),
                bytemuck::cast_slice(si.px),
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(4 * w),
                    rows_per_image: Some(h),
                },
                wgpu::Extent3d {
                    width: w,
                    height: h,
                    depth_or_array_layers: 1,
                },
            );
            let rv = raster_tex.create_view(&wgpu::TextureViewDescriptor::default());
            let cv = columns_tex.create_view(&wgpu::TextureViewDescriptor::default());
            let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("slot image"),
                layout: &self.image_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&rv),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&cv),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::TextureView(&self.lut),
                    },
                ],
            });
            self.images.insert(
                index,
                ImageTex {
                    raster: si.raster,
                    size: (w, h),
                    raster_tex,
                    columns_tex,
                    columns_len: rows,
                    bind,
                },
            );
        }
        let t = self.images.get(&index)?;
        queue.write_texture(
            t.columns_tex.as_image_copy(),
            bytemuck::cast_slice(&codes),
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(4 * COLUMN_ROW),
                rows_per_image: Some(rows),
            },
            wgpu::Extent3d {
                width: COLUMN_ROW,
                height: rows,
                depth_or_array_layers: 1,
            },
        );
        let _ = &t.raster_tex;
        Some(t)
    }

    /// An empty atlas of side `side` in place of the current one.
    fn new_atlas(&mut self, side: u32) {
        self.atlas = Atlas::new(&self.gpu.device, side);
        self.main_bind = self.gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("view + atlas"),
            layout: &self.main_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.view_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&self.atlas.view),
                },
            ],
        });
    }

    /// The quads of `ops` with their masks in the atlas. A full atlas is emptied and this frame's
    /// masks packed alone; still too many, it doubles (up to the device's texture limit) and they
    /// are packed again; past that the masks that fit are drawn and the overflow is reported once.
    fn frame_quads(&mut self, ops: &[Op], coretext: bool) -> Vec<Quad> {
        let (quads, all) = self.quads(ops, coretext);
        if all {
            return quads;
        }
        self.atlas.clear();
        let max = self.gpu.device.limits().max_texture_dimension_2d;
        loop {
            let (quads, all) = self.quads(ops, coretext);
            if all {
                return quads;
            }
            if self.atlas.side >= max {
                if !std::mem::replace(&mut self.overflowed, true) {
                    eprintln!(
                        "loadout: gui glyph atlas full at {0}x{0}: some text is not drawn",
                        self.atlas.side
                    );
                }
                return quads;
            }
            self.new_atlas((self.atlas.side * 2).min(max));
        }
    }

    /// The quads of `ops`, their masks placed in the atlas, and whether every mask fitted (the ones
    /// that did not are left out).
    fn quads(&mut self, ops: &[Op], coretext: bool) -> (Vec<Quad>, bool) {
        let mut all = true;
        let color = |rgb: [u8; 3]| {
            [
                f32::from(rgb[0]) / 255.0,
                f32::from(rgb[1]) / 255.0,
                f32::from(rgb[2]) / 255.0,
                1.0,
            ]
        };
        let mut out = Vec::with_capacity(ops.len());
        for op in ops {
            match op {
                Op::Fill { x, y, w, h, rgb, alpha } => out.push(Quad {
                    rect: [*x as f32, *y as f32, *w as f32, *h as f32],
                    uv: [0.0; 2],
                    kind: 0.0,
                    color: [
                        color(*rgb)[0],
                        color(*rgb)[1],
                        color(*rgb)[2],
                        f32::from(*alpha) / 255.0,
                    ],
                    under: [0.0; 4],
                }),
                Op::Mask {
                    x,
                    y,
                    mask,
                    rgb,
                    under,
                    key,
                } => {
                    if mask.width == 0 || mask.height == 0 {
                        continue;
                    }
                    let Some(at) = self.atlas.place(&self.gpu.queue, *key, mask) else {
                        all = false;
                        continue;
                    };
                    out.push(Quad {
                        rect: [*x as f32, *y as f32, mask.width as f32, mask.height as f32],
                        uv: [at[0] as f32, at[1] as f32],
                        kind: if coretext { 2.0 } else { 1.0 },
                        color: color(*rgb),
                        under: color(*under),
                    });
                }
            }
        }
        (out, all)
    }

    /// Draws one frame of `size` device px into the frame texture: the base background, `images`
    /// warped at their column maps, then `ops` in order.
    pub fn render(&mut self, size: (u32, u32), look: Look, images: &[SlotImage<'_>], ops: &[Op], m: &CellMetrics) {
        // a failed device draws nothing more: the GUI switches to the CPU painter before the next frame
        if self.failure().is_some() {
            return;
        }
        let size = (size.0.max(1), size.1.max(1));
        let target = self.frame_target(size);
        self.gpu.queue.write_buffer(
            &self.view_buf,
            0,
            bytemuck::bytes_of(&ViewUniform {
                size: [size.0 as f32, size.1 as f32],
                pad: [0.0; 2],
            }),
        );
        let quads = self.frame_quads(ops, look.coretext);
        let (base, opacity) = (look.bg, look.opacity);
        let rects = image_rects(images, m, size);
        let mut draws = Vec::new();
        for (i, (si, r)) in images.iter().zip(&rects).enumerate() {
            if r.2 == 0 || r.3 == 0 {
                continue;
            }
            if self.image(i, si).is_some() {
                draws.push((i, [r.0 as f32, r.1 as f32, r.2 as f32, r.3 as f32]));
            }
        }
        self.images.retain(|i, _| *i < images.len());
        let rects: Vec<[f32; 4]> = draws.iter().map(|d| d.1).collect();
        let rect_buf = self.rect_buf.write(&self.gpu, bytemuck::cast_slice(&rects));
        let quad_buf = self.quad_buf.write(&self.gpu, bytemuck::cast_slice(&quads));
        let device = &self.gpu.device;
        let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("frame") });
        let srgb = self.frame_srgb.clone().expect("made with the frame");
        let c = |v: u8| f64::from(v) / 255.0;
        let clear = wgpu::Color {
            r: c(base[0]),
            g: c(base[1]),
            b: c(base[2]),
            a: c(opacity),
        };
        // one pass per view: the base, the images and the fills on the frame, glyphs on its sRGB view
        {
            let mut pass = frame_pass(&mut enc, &target, wgpu::LoadOp::Clear(clear));
            pass.set_bind_group(0, &self.main_bind, &[]);
            if !draws.is_empty() {
                pass.set_pipeline(&self.image_pipeline);
                pass.set_vertex_buffer(0, rect_buf.slice(..));
                for (k, (i, _)) in draws.iter().enumerate() {
                    if let Some(t) = self.images.get(i) {
                        pass.set_bind_group(1, &t.bind, &[]);
                        pass.draw(0..6, k as u32..k as u32 + 1);
                    }
                }
            }
        }
        for (fill, run) in runs(&quads) {
            let mut pass = frame_pass(&mut enc, if fill { &target } else { &srgb }, wgpu::LoadOp::Load);
            pass.set_bind_group(0, &self.main_bind, &[]);
            pass.set_vertex_buffer(0, quad_buf.slice(..));
            pass.set_pipeline(if fill { &self.fill_pipeline } else { &self.quad_pipeline });
            pass.draw(0..6, run);
        }
        self.gpu.queue.submit([enc.finish()]);
    }

    /// Waits until the GPU finished every submitted frame.
    pub fn wait_idle(&self) {
        let _ = self.gpu.device.poll(wgpu::PollType::wait_indefinitely());
    }

    /// The last rendered frame read back from the GPU, as a canvas.
    pub fn read_back(&self) -> io::Result<Canvas> {
        if let Some(reason) = self.failure() {
            return Err(io::Error::other(reason));
        }
        let Some((texture, _, (w, h))) = &self.frame else {
            return Ok(Canvas::new(0, 0));
        };
        let (w, h) = (*w, *h);
        let row = (4 * w).div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT) * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let device = &self.gpu.device;
        let buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("read back"),
            size: u64::from(row) * u64::from(h),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("read back"),
        });
        enc.copy_texture_to_buffer(
            texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buf,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(row),
                    rows_per_image: Some(h),
                },
            },
            wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
        );
        self.gpu.queue.submit([enc.finish()]);
        let (tx, rx) = std::sync::mpsc::channel();
        buf.slice(..).map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        device
            .poll(wgpu::PollType::wait_indefinitely())
            .map_err(|e| gpu_error("poll", e))?;
        rx.recv()
            .map_err(|e| gpu_error("map", e))?
            .map_err(|e| gpu_error("map", e))?;
        let mut canvas = Canvas::new(w, h);
        let mut alpha = vec![255u8; canvas.pixels.len()];
        {
            let data = buf.slice(..).get_mapped_range().map_err(|e| gpu_error("map", e))?;
            for y in 0..h as usize {
                let src = &data[y * row as usize..y * row as usize + 4 * w as usize];
                for (x, p) in src.as_chunks::<4>().0.iter().enumerate() {
                    canvas.pixels[y * w as usize + x] = pack([p[0], p[1], p[2]]);
                    alpha[y * w as usize + x] = p[3];
                }
            }
        }
        buf.unmap();
        if alpha.iter().any(|&a| a < 255) {
            canvas.alpha = alpha;
        }
        Ok(canvas)
    }

    fn blit_pipeline(&mut self, format: wgpu::TextureFormat, alpha: u32) -> wgpu::RenderPipeline {
        if let Some(p) = self.blits.get(&(format, alpha)) {
            return p.clone();
        }
        let device = &self.gpu.device;
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("present"),
            bind_group_layouts: &[Some(&self.blit_layout)],
            immediate_size: 0,
        });
        let p = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("present"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &self.blit_module,
                entry_point: Some("vs_full"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &self.blit_module,
                entry_point: Some(if format.is_srgb() { "fs_blit_srgb" } else { "fs_blit" }),
                compilation_options: wgpu::PipelineCompilationOptions {
                    constants: &[("ALPHA", f64::from(alpha))],
                    ..Default::default()
                },
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        self.blits.insert((format, alpha), p.clone());
        p
    }

    /// Copies the frame texture onto `target` (a surface texture of `format` composited as `alpha`).
    fn present_to(&mut self, target: &wgpu::TextureView, format: wgpu::TextureFormat, alpha: wgpu::CompositeAlphaMode) {
        if self.failure().is_some() {
            return;
        }
        let Some((_, frame_view, _)) = &self.frame else {
            return;
        };
        let frame_view = frame_view.clone();
        let pipeline = self.blit_pipeline(format, present_alpha(alpha, self.info().backend));
        let device = &self.gpu.device;
        if self.present_bind.as_ref().is_none_or(|(v, _)| *v != frame_view) {
            let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("present"),
                layout: &self.blit_layout,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&frame_view),
                }],
            });
            self.present_bind = Some((frame_view.clone(), bind));
        }
        let bind = self.present_bind.as_ref().map(|(_, b)| b.clone()).expect("made above");
        let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("present") });
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("present"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            pass.set_pipeline(&pipeline);
            pass.set_bind_group(0, &bind, &[]);
            pass.draw(0..3, 0..1);
        }
        self.gpu.queue.submit([enc.finish()]);
    }
}

/// A window's surface: presents a [`Renderer`]'s frame.
pub struct Presenter {
    surface: wgpu::Surface<'static>,
    config: Option<wgpu::SurfaceConfiguration>,
    /// the window was made translucent, so the surface may show the frame's opacity
    translucent: bool,
}

/// The GPU renderer and presenter for a window `target`, or why not.
pub fn for_window(
    window: std::sync::Arc<winit::window::Window>,
    translucent: bool,
) -> io::Result<(Renderer, Presenter)> {
    open_any(|instance| {
        let surface = instance
            .create_surface(window.clone())
            .map_err(|e| gpu_error("surface", e))?;
        let gpu = open(instance, Some(&surface))?;
        Ok((
            Renderer::new(gpu),
            Presenter {
                surface,
                config: None,
                translucent,
            },
        ))
    })
}

impl Presenter {
    /// Presents `renderer`'s last frame at `size` device px. `Ok(false)`: the surface had no texture
    /// this time (occluded, timeout, reconfigured); the caller presents again later. `vsync`: the surface
    /// waits for vsync (FIFO), which blocks the thread acquiring a texture until one frees up at the next
    /// vsync; without it the caller paces the presents itself (a display link).
    pub fn present(&mut self, renderer: &mut Renderer, size: (u32, u32), vsync: bool) -> io::Result<bool> {
        let size = (size.0.max(1), size.1.max(1));
        let mode = if vsync {
            wgpu::PresentMode::AutoVsync
        } else {
            wgpu::PresentMode::AutoNoVsync
        };
        if self
            .config
            .as_ref()
            .is_none_or(|c| (c.width, c.height) != size || c.present_mode != mode)
        {
            let gpu = renderer.device();
            let caps = self.surface.get_capabilities(&gpu.adapter);
            // a non-sRGB format shows the frame's bytes as they are; an sRGB one gets them decoded
            let format = caps
                .formats
                .iter()
                .copied()
                .find(|f| !f.is_srgb())
                .or_else(|| caps.formats.first().copied())
                .ok_or_else(|| gpu_error("surface", "no formats"))?;
            let config = wgpu::SurfaceConfiguration {
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                format,
                color_space: wgpu::SurfaceColorSpace::Auto,
                width: size.0,
                height: size.1,
                present_mode: mode,
                desired_maximum_frame_latency: 2,
                alpha_mode: alpha_mode(&caps.alpha_modes, self.translucent),
                view_formats: vec![],
            };
            self.surface.configure(&gpu.device, &config);
            self.config = Some(config);
        }
        let (texture, suboptimal) = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(t) => (t, false),
            wgpu::CurrentSurfaceTexture::Suboptimal(t) => (t, true),
            wgpu::CurrentSurfaceTexture::Timeout | wgpu::CurrentSurfaceTexture::Occluded => return Ok(false),
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                self.config = None;
                return Ok(false);
            }
            wgpu::CurrentSurfaceTexture::Validation => return Err(gpu_error("surface", "validation error")),
        };
        let (format, alpha) = self
            .config
            .as_ref()
            .map_or((FRAME_FORMAT, wgpu::CompositeAlphaMode::Opaque), |c| {
                (c.format, c.alpha_mode)
            });
        let view = texture.texture.create_view(&wgpu::TextureViewDescriptor::default());
        renderer.present_to(&view, format, alpha);
        renderer.device().queue.present(texture);
        if suboptimal {
            // still shown, but the surface changed under it: configure afresh for the next frame
            self.config = None;
        }
        Ok(true)
    }
}

impl Presenter {
    /// Whether the window shows the frame's opacity: a translucent window on a surface that composites
    /// alpha. Known once the first frame configured the surface.
    pub fn translucent(&self) -> bool {
        self.config.as_ref().is_some_and(|c| composites(c.alpha_mode))
    }

    /// Whether the surface can show a translucent window's opacity, known before the first frame.
    pub fn can_be_translucent(&self, renderer: &Renderer) -> bool {
        let caps = self.surface.get_capabilities(&renderer.device().adapter);
        composites(alpha_mode(&caps.alpha_modes, true))
    }
}

/// Whether a surface in `mode` composites the frame's alpha.
fn composites(mode: wgpu::CompositeAlphaMode) -> bool {
    !matches!(
        mode,
        wgpu::CompositeAlphaMode::Opaque | wgpu::CompositeAlphaMode::Auto | wgpu::CompositeAlphaMode::Inherit
    )
}

/// The surface's alpha mode: one that composites the frame's opacity when the window is
/// translucent and the surface offers it (premultiplied first), else the first offered.
fn alpha_mode(offered: &[wgpu::CompositeAlphaMode], translucent: bool) -> wgpu::CompositeAlphaMode {
    use wgpu::CompositeAlphaMode as M;
    let pick = [M::PreMultiplied, M::PostMultiplied]
        .into_iter()
        .find(|m| translucent && offered.contains(m));
    pick.or_else(|| offered.first().copied()).unwrap_or(M::Auto)
}

/// The present shader's `ALPHA` for a surface alpha mode on `backend`: 0 opaque, 1 premultiplied,
/// 2 straight. Core Animation composites a Metal layer's contents as premultiplied, whatever the mode
/// is called (measured: straight colour came out divided by the alpha once more than kitty's).
fn present_alpha(mode: wgpu::CompositeAlphaMode, backend: wgpu::Backend) -> u32 {
    match mode {
        wgpu::CompositeAlphaMode::PreMultiplied => 1,
        wgpu::CompositeAlphaMode::PostMultiplied if backend == wgpu::Backend::Metal => 1,
        wgpu::CompositeAlphaMode::PostMultiplied => 2,
        _ => 0,
    }
}

/// A headless renderer for tests and budgets: the best adapter, no surface.
pub fn headless() -> io::Result<Renderer> {
    open_any(|instance| open(instance, None).map(Renderer::new))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `n` distinct `side`×`side` masks in a row at y = 0, every one fully covered.
    fn masks(n: usize, side: usize) -> Vec<Op> {
        (0..n)
            .map(|i| Op::Mask {
                x: (i * side) as i64,
                y: 0,
                mask: Rc::new(Mask {
                    width: side,
                    height: side,
                    data: vec![255; side * side],
                    ..Mask::default()
                }),
                rgb: [255, 255, 255],
                under: [0, 0, 0],
                key: MaskKey::Shared(i),
            })
            .collect()
    }

    #[test]
    fn a_translucent_window_gets_a_compositing_alpha_mode() {
        use wgpu::CompositeAlphaMode as M;
        assert_eq!(
            alpha_mode(&[M::Opaque, M::PostMultiplied, M::PreMultiplied], true),
            M::PreMultiplied
        );
        assert_eq!(alpha_mode(&[M::Opaque, M::PostMultiplied], true), M::PostMultiplied);
        assert_eq!(alpha_mode(&[M::Opaque, M::PreMultiplied], false), M::Opaque);
        assert_eq!(alpha_mode(&[M::Opaque], true), M::Opaque);
        assert_eq!(alpha_mode(&[], true), M::Auto);
        assert_eq!(
            [M::Opaque, M::Auto, M::Inherit, M::PreMultiplied, M::PostMultiplied]
                .map(|m| present_alpha(m, wgpu::Backend::Vulkan)),
            [0, 0, 0, 1, 2]
        );
        assert_eq!(
            [M::Opaque, M::PreMultiplied, M::PostMultiplied].map(|m| present_alpha(m, wgpu::Backend::Metal)),
            [0, 1, 1],
            "Core Animation composites premultiplied"
        );
    }

    #[test]
    fn fills_and_masks_draw_in_order_runs() {
        let q = |kind: f32| Quad {
            rect: [0.0; 4],
            uv: [0.0; 2],
            kind,
            color: [0.0; 4],
            under: [0.0; 4],
        };
        let quads = [q(0.0), q(0.0), q(1.0), q(1.0), q(1.0), q(0.0), q(1.0)];
        assert_eq!(
            runs(&quads),
            vec![(true, 0..2), (false, 2..5), (true, 5..6), (false, 6..7)]
        );
        assert!(runs(&[]).is_empty());
    }

    /// kitty's rule: the default background and the listed colours at the window opacity, other
    /// fills and all text opaque; text over a translucent fill is opaque where it is ink.
    #[test]
    fn the_frame_carries_kittys_opacity() {
        use crate::gui::paint::bg_alpha;
        const DEFAULT_BG: [u8; 3] = [0x12, 0x07, 0x01];
        let look = Look {
            opacity: 217,
            ..Look::on(DEFAULT_BG)
        };
        let mut r = crate::gui::golden::test_renderer();
        let m = crate::gui::font::Fonts::load().unwrap().metrics(1.0);
        let fill = |x: i64, rgb: [u8; 3]| Op::Fill {
            x,
            y: 0,
            w: 20,
            h: 20,
            rgb,
            alpha: bg_alpha(rgb, look),
        };
        let mut ops = vec![fill(20, [0x2b, 0x21, 0x1c]), fill(40, [0x7a, 0x2c, 0x10])];
        ops.extend(masks(1, 10));
        r.render((60, 20), look, &[], &ops, &m);
        let c = r.read_back().unwrap();
        let a = |x: u32, y: u32| c.alpha[(y * c.width + x) as usize];
        assert_eq!(
            (c.get(15, 15), a(15, 15)),
            (Some(DEFAULT_BG), 217),
            "default background"
        );
        assert_eq!(
            (c.get(30, 15), a(30, 15)),
            (Some([0x2b, 0x21, 0x1c]), 217),
            "a listed colour"
        );
        assert_eq!(
            (c.get(50, 15), a(50, 15)),
            (Some([0x7a, 0x2c, 0x10]), 255),
            "any other fill"
        );
        assert_eq!((c.get(5, 5), a(5, 5)), (Some([255, 255, 255]), 255), "ink");
        let png = c.to_png().unwrap();
        let info = png::Decoder::new(std::io::Cursor::new(png))
            .read_info()
            .unwrap()
            .info()
            .color_type;
        assert_eq!(info, png::ColorType::Rgba, "a screenshot keeps the opacity");
        // fully opaque: no alpha plane, an RGB screenshot
        r.render((60, 20), Look::on(DEFAULT_BG), &[], &masks(1, 10), &m);
        assert!(r.read_back().unwrap().alpha.is_empty());
    }

    #[test]
    fn a_full_atlas_grows_and_every_mask_is_drawn() {
        let mut r = crate::gui::golden::test_renderer();
        // a 64 px atlas holds two 30 px masks per row, four in all: twelve need it to grow twice
        r.new_atlas(64);
        let ops = masks(12, 30);
        let m = crate::gui::font::Fonts::load().unwrap().metrics(1.0);
        r.render((12 * 30, 30), Look::on([0, 0, 0]), &[], &ops, &m);
        assert!(r.atlas.side >= 128, "grew to {}", r.atlas.side);
        assert!(!r.overflowed);
        let c = r.read_back().unwrap();
        for i in 0..12u32 {
            assert_eq!(c.get(i * 30 + 15, 15), Some([255, 255, 255]), "mask {i} drawn");
        }
    }

    #[test]
    fn masks_past_the_device_limit_are_left_out_and_the_rest_drawn() {
        let mut r = crate::gui::golden::test_renderer();
        let max = r.gpu.device.limits().max_texture_dimension_2d as usize;
        let m = crate::gui::font::Fonts::load().unwrap().metrics(1.0);
        // a mask wider than any atlas can be, between two that fit
        let mut ops = masks(1, 20);
        ops.push(Op::Mask {
            x: 20,
            y: 0,
            mask: Rc::new(Mask {
                width: max + 1,
                height: 1,
                data: vec![255; max + 1],
                ..Mask::default()
            }),
            rgb: [255, 0, 0],
            under: [0, 0, 0],
            key: MaskKey::Shared(99),
        });
        ops.push(Op::Fill {
            x: 40,
            y: 0,
            w: 20,
            h: 20,
            rgb: [0, 255, 0],
            alpha: 255,
        });
        r.render((60, 20), Look::on([0, 0, 0]), &[], &ops, &m);
        assert!(r.overflowed, "reported");
        let c = r.read_back().unwrap();
        assert_eq!(c.get(10, 10), Some([255, 255, 255]), "the mask that fits");
        assert_eq!(c.get(50, 10), Some([0, 255, 0]), "the fill after it");
    }

    #[test]
    fn every_renderer_shares_the_process_wide_instance() {
        // the instance is made once and kept: dropping a renderer never drops it, so the driver it
        // loaded stays loaded (see `instance`)
        let a = crate::gui::golden::test_renderer();
        let b = crate::gui::golden::test_renderer();
        assert!(std::ptr::eq(a.instance(), b.instance()), "one instance for both");
        let kept = a.instance();
        drop(a);
        drop(b);
        let c = crate::gui::golden::test_renderer();
        assert!(
            std::ptr::eq(kept, c.instance()),
            "the same instance after the others were dropped"
        );
        assert!(
            (0..TIERS.len()).any(|t| std::ptr::eq(c.instance(), instance(t))),
            "one of the process-wide instances"
        );
    }

    #[test]
    fn renderer_choice() {
        assert_eq!(parse_choice(None).unwrap(), Choice::Auto);
        assert_eq!(parse_choice(Some("")).unwrap(), Choice::Auto);
        assert_eq!(parse_choice(Some("cpu")).unwrap(), Choice::Cpu);
        assert_eq!(parse_choice(Some("gpu")).unwrap(), Choice::Gpu);
        assert!(
            parse_choice(Some("vulkan")).is_err(),
            "an unknown value is an error, not a guess"
        );
    }

    #[test]
    fn column_codes_encode_the_column_map() {
        let map = ColumnMap::new(&[0.0, 1.5, f32::NAN, 2.25], 4);
        let codes = column_codes(&map);
        assert_eq!(codes.len(), COLUMN_ROW as usize);
        assert_eq!(&codes[..4], &[0, (1 << 8) | 128, u32::MAX, (2 << 8) | 64]);
        assert!(codes[4..].iter().all(|&c| c == u32::MAX));
    }
}

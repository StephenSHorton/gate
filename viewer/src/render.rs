//! The renderer (design sections 3 and 4): wgpu, one code path for the window and `--shot`.
//!
//! Three layers, so the window can share the middle one:
//! 1. **Device:** [`new_instance`] + [`request_gpu`]: DX12 on Windows, Metal on Mac (no gles,
//!    no vulkan: S2's only setup that made no window at all), hardware or the software adapter
//!    (WARP on Windows), reported as [`AdapterInfo`]. The window passes its surface.
//! 2. **Drawing:** [`Renderer::new`] for a target format and sample count, [`Renderer::upload`]
//!    a [`Scene`] once, [`Renderer::draw`] into views the caller owns (an offscreen texture or
//!    a surface texture). Each mesh is uploaded once and instanced; opaque first, then transparent
//!    parts sorted back to front with blending. The light is the scene's (`lighting.rs`): a sun
//!    with soft shadows (one shadow map fitted to the whole scene, so shadows don't swim as the
//!    camera moves), a fill from above, beside and below, and lamps; a place also has a sky.
//! 3. **Offscreen:** [`Offscreen`] renders into a texture of a given size and reads back RGBA
//!    (rows unpadded), [`encode_png`], and the one-call [`render_png`].
//!
//! Images: a mesh with its own uvs samples its [`Skin`] in the part's own draw. A `Decal` or
//! `Texture` is a second draw of the same triangles at the same depth, blended over the part:
//! each pixel works out its place on the face (`faces.rs`) and is dropped when it is off it.
//! An image is uploaded once, with its small sizes, and stays there for the next scene.
//!
//! A part without an image shows its material (`materials.rs`), worked out for every pixel from
//! where it is on the part. One with a `SurfaceAppearance` shows its four maps ([`Surface`]).
//! The shaders are `parts.wgsl` and `materials.wgsl`.
//!
//! Colours: part colours are sRGB bytes, converted to linear for the shader; targets are
//! `*Srgb` formats, so the hardware converts back. A window surface without an sRGB format
//! needs the conversion in the shader instead.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};

use glam::{Mat4, Vec3};
use serde::Serialize;
use wgpu::util::DeviceExt;

use crate::camera::Camera;
use crate::faces::{Alpha, Bend, FaceImage, Surface};
use crate::lighting::{chosen, Lamp, LampRaw, Light, LAMPS_MOST};
use crate::materials;
use crate::mesh::{Shape, TriMesh, Vertex};
use crate::picture::Picture;
use crate::scene::{Bounds, Draw, Scene};

/// Offscreen colour format.
pub const COLOR_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8UnormSrgb;
pub const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
/// Background of a model shot (sRGB).
pub const BACKGROUND_SRGB: [u8; 3] = [206, 214, 224];

const SHADOW_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
/// Shadow map pixels each way, for scenes up to [`SHADOW_SMALL_STUDS`] across and larger ones.
const SHADOW_SIZE: [u32; 2] = [2048, 4096];
const SHADOW_SMALL_STUDS: f32 = 128.0;

/// Which adapter to ask for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AdapterPref {
    /// Hardware, else the software adapter.
    #[default]
    Auto,
    Hardware,
    /// The software adapter (WARP on Windows): golden tests, or when VRAM is short.
    Software,
}

impl AdapterPref {
    pub fn parse(s: &str) -> Option<AdapterPref> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" | "" => Some(AdapterPref::Auto),
            "hardware" | "gpu" => Some(AdapterPref::Hardware),
            "software" | "cpu" | "warp" => Some(AdapterPref::Software),
            _ => None,
        }
    }
}

/// The JSON's `adapter`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AdapterInfo {
    pub name: String,
    /// `dx12`, `metal`.
    pub backend: String,
    pub software: bool,
}

/// The backends compiled in for this OS.
pub fn backends() -> wgpu::Backends {
    if cfg!(target_os = "macos") {
        wgpu::Backends::METAL
    } else {
        wgpu::Backends::DX12
    }
}

/// A wgpu instance on [`backends`]. Headless needs no display handle; the window creates its
/// surface from this same instance.
pub fn new_instance() -> wgpu::Instance {
    let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
    desc.backends = backends();
    wgpu::Instance::new(desc)
}

/// Adapter, device and queue.
pub struct Gpu {
    pub adapter: wgpu::Adapter,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub info: AdapterInfo,
}

/// Picks an adapter by `pref` (compatible with `surface` when given) and opens a device.
/// `hints`: `MemoryHints::MemoryUsage` for shots (S2: 16 MB reserved instead of 256 MB).
pub fn request_gpu(instance: &wgpu::Instance, pref: AdapterPref, surface: Option<&wgpu::Surface<'_>>, hints: wgpu::MemoryHints) -> Result<Gpu, String> {
    let ask = |soft: bool| {
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            force_fallback_adapter: soft,
            compatible_surface: surface,
            apply_limit_buckets: false,
        }))
        .ok()
    };
    let adapter = match pref {
        AdapterPref::Hardware => ask(false),
        AdapterPref::Software => ask(true),
        AdapterPref::Auto => ask(false).or_else(|| ask(true)),
    };
    let adapter = adapter.ok_or_else(|| {
        let what = match pref {
            AdapterPref::Software => "the software adapter (WARP)",
            AdapterPref::Hardware => "a hardware GPU adapter",
            AdapterPref::Auto => "any GPU adapter, hardware or software",
        };
        format!("no {what} found ({:?}); update the graphics driver, or try --adapter software", backends())
    })?;
    let ai = adapter.get_info();
    let info = AdapterInfo {
        name: ai.name.clone(),
        backend: format!("{:?}", ai.backend).to_ascii_lowercase(),
        software: ai.device_type == wgpu::DeviceType::Cpu,
    };
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("gate-view"),
        memory_hints: hints,
        ..Default::default()
    }))
    .map_err(|e| format!("couldn't open the GPU device on {}: {e}", info.name))?;
    Ok(Gpu { adapter, device, queue, info })
}

/// The highest of 4 or 1 samples the adapter supports for `format`.
pub fn pick_sample_count(adapter: &wgpu::Adapter, format: wgpu::TextureFormat) -> u32 {
    let f = adapter.get_texture_format_features(format);
    if f.flags.sample_count_supported(4) && adapter.get_texture_format_features(DEPTH_FORMAT).flags.sample_count_supported(4) {
        4
    } else {
        1
    }
}

pub(crate) fn srgb_to_linear(c: u8) -> f32 {
    let c = c as f32 / 255.0;
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

pub(crate) fn linear_to_srgb(c: f32) -> u8 {
    let c = c.clamp(0.0, 1.0);
    let s = if c <= 0.0031308 { c * 12.92 } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 };
    (s * 255.0).round() as u8
}

/// The clear colour as wgpu wants it for an sRGB target (linear).
pub fn background() -> wgpu::Color {
    let [r, g, b] = BACKGROUND_SRGB.map(|c| srgb_to_linear(c) as f64);
    wgpu::Color { r, g, b, a: 1.0 }
}

/// The sun's orthographic view of `points`, and one shadow map pixel's size in studs.
fn sun_view(sun: Vec3, points: &[Vec3], px: impl Fn(f32) -> u32) -> (Mat4, u32, f32) {
    let up = if sun.y.abs() > 0.999 { Vec3::Z } else { Vec3::Y };
    let view = glam::camera::rh::view::look_at_mat4(Vec3::ZERO, -sun, up);
    let (lo, hi) = match Bounds::from_points(points.iter().map(|p| view.transform_point3(*p))) {
        Some(b) => (Vec3::from(b.min), Vec3::from(b.max)),
        None => (Vec3::NEG_ONE, Vec3::ONE),
    };
    let across = (hi - lo).truncate().max_element().max(0.1);
    let size = px(across);
    // Room for the filter around the edge, and for depth bias at both ends.
    let half = across * 0.5 * (1.0 + 16.0 / size as f32);
    let (c, dz) = ((lo + hi) * 0.5, (hi.z - lo.z).max(across) * 0.02);
    let proj = glam::camera::rh::proj::directx::orthographic(c.x - half, c.x + half, c.y - half, c.y + half, -hi.z - dz, -lo.z + dz);
    (proj * view, size, 2.0 * half / size as f32)
}

/// CPU mirror of the shader: the sRGB colour an unshadowed opaque face with world normal `normal`
/// shows in a model (tests compare pixels against it).
pub fn lit(color: [u8; 3], normal: Vec3) -> [u8; 3] {
    Light::model().on(color, normal)
}

const SHADER: &str = concat!(include_str!("parts.wgsl"), include_str!("materials.wgsl"));

#[repr(C)]
#[derive(Debug, Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Uniforms {
    view_proj: [f32; 16],
    sun_view_proj: [f32; 16],
    /// As the shader's `U` has them.
    rest: [[f32; 4]; 13],
}

/// Per-part instance data: the part's axes and place in rows, its scale, linear colour with
/// alpha = 1 - Transparency. The scale's spare number holds, from the lowest bit: 1 to multiply
/// the mesh's colours in, three bits for how a material lies on it ([`lies`]), and the material.
#[repr(C)]
#[derive(Debug, Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct InstanceRaw {
    rows: [[f32; 4]; 3],
    scale: [f32; 4],
    color: [f32; 4],
}

impl InstanceRaw {
    fn new(d: &Draw) -> InstanceRaw {
        let rows = std::array::from_fn(|k| {
            let [x, y, z] = d.rotation[k];
            [x, y, z, d.position[k]]
        });
        let what = u32::from(d.vertex_colors) | lies(d.shape) << 1 | u32::from(d.material) << 4;
        let [r, g, b] = d.color.map(srgb_to_linear);
        InstanceRaw { rows, scale: Vec3::from(d.scale).extend(what as f32).to_array(), color: [r, g, b, 1.0 - d.transparency] }
    }
}

/// The shader's `kind` of `place_on`.
fn lies(shape: Shape) -> u32 {
    match shape {
        Shape::Block | Shape::Truss | Shape::Mesh | Shape::Water => 0,
        Shape::Ball => 1,
        Shape::Cylinder => 2,
        Shape::UprightCylinder | Shape::Head => 3,
        Shape::Wedge | Shape::CornerWedge => 4,
        Shape::Terrain => 5,
    }
}

const INSTANCE_ATTRS: [wgpu::VertexAttribute; 5] = wgpu::vertex_attr_array![2 => Float32x4, 3 => Float32x4, 4 => Float32x4, 5 => Float32x4, 9 => Float32x4];
const VERTEX_ATTRS: [wgpu::VertexAttribute; 4] = wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3, 11 => Float32x2, 10 => Unorm8x4];

/// The rest of an instance that has an image. On a mesh's uvs: the tint in `a`, and for a
/// `SurfaceAppearance` what its alpha does. On a face:
/// right, up, normal and bend of its `FaceMap`, with tiles across and down and the offsets
/// in tiles in the spare numbers.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, bytemuck::Pod, bytemuck::Zeroable)]
struct ImageRaw([[f32; 4]; 4]);

const IMAGE_ATTRS: [wgpu::VertexAttribute; 4] = wgpu::vertex_attr_array![12 => Float32x4, 13 => Float32x4, 14 => Float32x4, 15 => Float32x4];

impl ImageRaw {
    fn face(f: &FaceImage) -> ImageRaw {
        let m = f.map;
        let bend = match m.bend {
            Bend::Flat => Vec3::ZERO,
            Bend::Round(axes) => axes,
            Bend::Quarter => Vec3::NEG_X,
        };
        let [tu, tv, ou, ov] = f.tiles.unwrap_or([1.0, 1.0, 0.0, 0.0]);
        let normal = if f.sheet.is_some() { Vec3::ZERO } else { m.normal };
        ImageRaw([m.right.extend(tu).to_array(), m.up.extend(tv).to_array(), normal.extend(ou).to_array(), bend.extend(ov).to_array()])
    }
}

/// `Color3` and `VertexColor` numbers, which can be over 1.
fn tint(c: [f32; 3]) -> [f32; 3] {
    c.map(|c| crate::lighting::linear(c.min(100.0)))
}

/// Meshes are packed into buffers of about this many bytes: one buffer each would cost 64 KB
/// for the smallest, and one for all could pass the adapter's limit.
const POOL_BYTES: usize = 32 << 20;

/// Where a mesh is in a scene's buffers.
#[derive(Debug, Clone, Copy)]
struct MeshAt {
    pool: usize,
    first_index: u32,
    end_index: u32,
    base_vertex: i32,
}

struct Pool {
    vertices: wgpu::Buffer,
    indices: wgpu::Buffer,
}

/// Packs `meshes`: the pools, and where each mesh went.
fn pack(device: &wgpu::Device, meshes: &[&TriMesh]) -> (Vec<Pool>, Vec<MeshAt>) {
    let (mut pools, mut at) = (vec![], vec![]);
    let (mut vertices, mut indices): (Vec<Vertex>, Vec<u32>) = Default::default();
    for (i, m) in meshes.iter().enumerate() {
        let first = indices.len() as u32;
        at.push(MeshAt { pool: pools.len(), first_index: first, end_index: first + m.indices.len() as u32, base_vertex: vertices.len() as i32 });
        vertices.extend_from_slice(&m.vertices);
        indices.extend_from_slice(&m.indices);
        if i + 1 == meshes.len() || std::mem::size_of_val(&vertices[..]).max(std::mem::size_of_val(&indices[..])) >= POOL_BYTES {
            let buffer = |label, contents, usage| device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some(label), contents, usage });
            pools.push(Pool {
                vertices: buffer("vertices", bytemuck::cast_slice(&vertices), wgpu::BufferUsages::VERTEX),
                indices: buffer("indices", bytemuck::cast_slice(&indices), wgpu::BufferUsages::INDEX),
            });
            vertices.clear();
            indices.clear();
        }
    }
    (pools, at)
}

/// What the renderer draws with, one a pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Pass {
    Opaque,
    Blended,
    PatternOpaque,
    PatternBlended,
    SkinOpaque,
    SkinBlended,
    SurfaceOpaque,
    SurfaceCut,
    SurfaceBlended,
    Face,
    Sky,
    Shadow,
    ShadowCut,
}

/// Each pipeline is built the first time a scene needs it: building one takes a good part of a
/// second on some drivers, and most scenes need few.
struct Pipelines {
    device: wgpu::Device,
    shader: wgpu::ShaderModule,
    layouts: [wgpu::PipelineLayout; 5],
    format: wgpu::TextureFormat,
    sample_count: u32,
    made: [OnceLock<wgpu::RenderPipeline>; 13],
}

impl Pipelines {
    fn get(&self, pass: Pass) -> &wgpu::RenderPipeline {
        self.made[pass as usize].get_or_init(|| self.make(pass))
    }

    /// Every pass not built yet, one after another.
    const ALL: [Pass; 13] = [
        Pass::Opaque,
        Pass::Blended,
        Pass::PatternOpaque,
        Pass::PatternBlended,
        Pass::SkinOpaque,
        Pass::SkinBlended,
        Pass::SurfaceOpaque,
        Pass::SurfaceCut,
        Pass::SurfaceBlended,
        Pass::Face,
        Pass::Sky,
        Pass::Shadow,
        Pass::ShadowCut,
    ];

    /// Builds these at the same time.
    fn ready(&self, passes: &HashSet<Pass>) {
        std::thread::scope(|s| {
            for p in passes.iter().filter(|p| self.made[**p as usize].get().is_none()) {
                s.spawn(|| self.get(*p));
            }
        });
    }

    fn make(&self, pass: Pass) -> wgpu::RenderPipeline {
        let [layout, image_pass_layout, surface_pass_layout, shadow_pass_layout, holes_layout] = &self.layouts;
        let buffers = [
            Some(wgpu::VertexBufferLayout { array_stride: std::mem::size_of::<Vertex>() as u64, step_mode: wgpu::VertexStepMode::Vertex, attributes: &VERTEX_ATTRS }),
            Some(wgpu::VertexBufferLayout { array_stride: std::mem::size_of::<InstanceRaw>() as u64, step_mode: wgpu::VertexStepMode::Instance, attributes: &INSTANCE_ATTRS }),
            Some(wgpu::VertexBufferLayout { array_stride: std::mem::size_of::<ImageRaw>() as u64, step_mode: wgpu::VertexStepMode::Instance, attributes: &IMAGE_ATTRS }),
        ];
        let shadow = |holes: bool| {
            self.device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("shadow"),
                layout: Some(if holes { holes_layout } else { shadow_pass_layout }),
                vertex: wgpu::VertexState {
                    module: &self.shader,
                    entry_point: Some(if holes { "vs_holes" } else { "vs_shadow" }),
                    compilation_options: Default::default(),
                    buffers: &buffers[..2],
                },
                primitive: wgpu::PrimitiveState { cull_mode: Some(wgpu::Face::Back), ..Default::default() },
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: SHADOW_FORMAT,
                    depth_write_enabled: Some(true),
                    depth_compare: Some(wgpu::CompareFunction::LessEqual),
                    stencil: Default::default(),
                    bias: wgpu::DepthBiasState { constant: 2, slope_scale: 2.0, clamp: 0.0 },
                }),
                multisample: Default::default(),
                fragment: holes.then(|| wgpu::FragmentState { module: &self.shader, entry_point: Some("fs_holes"), compilation_options: Default::default(), targets: &[] }),
                multiview_mask: None,
                cache: None,
            })
        };
        let pipeline = |fragment: &str, blend: bool, cut: bool| {
            let (image, sky) = (!matches!(fragment, "fs" | "fs_simple" | "fs_sky"), fragment == "fs_sky");
            self.device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(if blend { "parts-blended" } else { "parts-opaque" }),
                layout: Some(match fragment {
                    "fs_surface" => surface_pass_layout,
                    _ if image => image_pass_layout,
                    _ => layout,
                }),
                vertex: wgpu::VertexState {
                    module: &self.shader,
                    entry_point: Some(match fragment {
                        "fs" | "fs_simple" => "vs",
                        "fs_sky" => "vs_sky",
                        _ => "vs_image",
                    }),
                    compilation_options: Default::default(),
                    buffers: &buffers[..if sky { 0 } else { 2 + usize::from(image) }],
                },
                primitive: wgpu::PrimitiveState { cull_mode: (!sky).then_some(wgpu::Face::Back), ..Default::default() },
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: DEPTH_FORMAT,
                    depth_write_enabled: Some(!blend && !sky),
                    depth_compare: Some(wgpu::CompareFunction::GreaterEqual),
                    stencil: Default::default(),
                    bias: Default::default(),
                }),
                multisample: wgpu::MultisampleState { count: self.sample_count, alpha_to_coverage_enabled: cut && self.sample_count > 1, ..Default::default() },
                fragment: Some(wgpu::FragmentState {
                    module: &self.shader,
                    entry_point: Some(fragment),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: self.format,
                        blend: Some(match (blend, cut) {
                            (true, _) => wgpu::BlendState::ALPHA_BLENDING,
                            // A hole's edge covers a pixel in part; the picture stays solid.
                            (_, true) => wgpu::BlendState {
                                alpha: wgpu::BlendComponent { src_factor: wgpu::BlendFactor::Zero, dst_factor: wgpu::BlendFactor::One, operation: wgpu::BlendOperation::Add },
                                ..wgpu::BlendState::REPLACE
                            },
                            _ => wgpu::BlendState::REPLACE,
                        }),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        match pass {
            Pass::Opaque => pipeline("fs_simple", false, false),
            Pass::Blended => pipeline("fs_simple", true, false),
            Pass::PatternOpaque => pipeline("fs", false, false),
            Pass::PatternBlended => pipeline("fs", true, false),
            Pass::SkinOpaque => pipeline("fs_skin", false, false),
            Pass::SkinBlended => pipeline("fs_skin", true, false),
            Pass::SurfaceOpaque => pipeline("fs_surface", false, false),
            Pass::SurfaceCut => pipeline("fs_surface", false, true),
            Pass::SurfaceBlended => pipeline("fs_surface", true, false),
            Pass::Face => pipeline("fs_face", true, false),
            Pass::Sky => pipeline("fs_sky", false, false),
            Pass::Shadow => shadow(false),
            Pass::ShadowCut => shadow(true),
        }
    }
}

/// Pipelines for one target format and sample count.
pub struct Renderer {
    format: wgpu::TextureFormat,
    sample_count: u32,
    pipelines: Arc<Pipelines>,
    shadow_layout: wgpu::BindGroupLayout,
    shadow_sampler: wgpu::Sampler,
    image_layout: wgpu::BindGroupLayout,
    surface_layout: wgpu::BindGroupLayout,
    /// What a `SurfaceAppearance` has where it names no map: nothing over the part's colour,
    /// flat, rather rough, no metal.
    no_maps: [Arc<Picture>; 4],
    /// Stretched once over a face, and tiled.
    image_samplers: [wgpu::Sampler; 2],
    /// Images on the GPU by the picture's address, for as long as someone holds the picture.
    images: Mutex<HashMap<usize, (Weak<Picture>, GpuImage)>>,
    bind_group: wgpu::BindGroup,
    uniforms: wgpu::Buffer,
    lamps: wgpu::Buffer,
}

/// An uploaded image, alone and bound with each sampler.
#[derive(Clone)]
struct GpuImage {
    view: wgpu::TextureView,
    bound: [wgpu::BindGroup; 2],
}

/// How a run of instances is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum How {
    Plain,
    /// With a material's pattern.
    Pattern,
    /// With an image on the mesh's uvs.
    Skin(usize),
    /// With a `SurfaceAppearance`; true where its image cuts holes.
    Surface(usize, bool),
    /// An image on a face, stretched or tiled.
    Face(usize, bool),
}

impl How {
    /// Without an image.
    fn bare(self) -> bool {
        matches!(self, How::Plain | How::Pattern)
    }

    fn pass(self, blend: bool) -> Pass {
        match (self, blend) {
            (How::Plain, false) => Pass::Opaque,
            (How::Plain, true) => Pass::Blended,
            (How::Pattern, false) => Pass::PatternOpaque,
            (How::Pattern, true) => Pass::PatternBlended,
            (How::Skin(_), false) => Pass::SkinOpaque,
            (How::Skin(_), true) => Pass::SkinBlended,
            (How::Surface(_, false), false) => Pass::SurfaceOpaque,
            (How::Surface(_, true), false) => Pass::SurfaceCut,
            (How::Surface(..), true) => Pass::SurfaceBlended,
            (How::Face(..), _) => Pass::Face,
        }
    }
}

/// Instances that share a mesh and an image: a run of the instance buffers.
struct Group {
    how: How,
    mesh: usize,
    parts: Range<u32>,
    /// Parts that cast a shadow come first, up to here.
    casts: u32,
}

struct Item {
    how: How,
    mesh: usize,
    casts: bool,
    part: InstanceRaw,
    image: ImageRaw,
}

/// Instances on the GPU, in the order they are drawn.
#[derive(Default)]
struct Batch {
    groups: Vec<Group>,
    parts: Option<wgpu::Buffer>,
    /// None when no instance has an image.
    images: Option<wgpu::Buffer>,
}

impl Batch {
    fn new(device: &wgpu::Device, items: &[Item]) -> Batch {
        if items.is_empty() {
            return Batch::default();
        }
        let buffer = |contents| device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("instances"), contents, usage: wgpu::BufferUsages::VERTEX });
        let parts: Vec<InstanceRaw> = items.iter().map(|i| i.part).collect();
        let images: Option<Vec<ImageRaw>> = items.iter().any(|i| !i.how.bare()).then(|| items.iter().map(|i| i.image).collect());
        Batch { groups: groups(items), parts: Some(buffer(bytemuck::cast_slice(&parts))), images: images.as_ref().map(|i| buffer(bytemuck::cast_slice(i))) }
    }
}

/// Runs of items next to each other that one draw can take.
fn groups<'a>(items: impl IntoIterator<Item = &'a Item>) -> Vec<Group> {
    let mut out: Vec<Group> = vec![];
    for (k, i) in items.into_iter().enumerate() {
        let k = k as u32;
        match out.last_mut() {
            Some(g) if (g.how, g.mesh) == (i.how, i.mesh) => g.parts.end = k + 1,
            _ => out.push(Group { how: i.how, mesh: i.mesh, parts: k..k + 1, casts: k }),
        }
        let g = out.last_mut().expect("just pushed");
        if i.casts && g.casts == k {
            g.casts = k + 1;
        }
    }
    out
}

/// A see-through part, or one that is only its images: drawn as a whole, back to front.
struct SeeThrough {
    /// Terrain's water goes first: it is big, and what stands in or over it is in front.
    water: bool,
    centre: Vec3,
    items: Vec<Item>,
}

/// A scene on the GPU: its meshes and images, and instance buffers for the opaque parts;
/// transparent parts are sorted per camera at draw time into their own.
pub struct GpuScene {
    pools: Vec<Pool>,
    meshes: Vec<MeshAt>,
    images: Vec<GpuImage>,
    surfaces: Vec<wgpu::BindGroup>,
    light: Light,
    lamps: Vec<Lamp>,
    /// Plain parts, then those with an image on their mesh.
    opaque: [Batch; 2],
    /// Images on faces of opaque parts.
    faces: Batch,
    shadow_view: wgpu::TextureView,
    shadow_group: wgpu::BindGroup,
    sun_view_proj: Mat4,
    shadow_px: f32,
    /// Whether parts cast shadows.
    pub shadows: bool,
    transparent: Vec<SeeThrough>,
    /// Parts and images of `transparent`, rewritten for each camera.
    transparent_buf: Option<[wgpu::Buffer; 2]>,
    pub bounds: Option<Bounds>,
}

impl Renderer {
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat, sample_count: u32) -> Renderer {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("parts"), source: wgpu::ShaderSource::Wgsl(SHADER.into()) });
        let uniform = |label, size: usize| {
            device.create_buffer(&wgpu::BufferDescriptor { label: Some(label), size: size as u64, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false })
        };
        let uniforms = uniform("uniforms", std::mem::size_of::<Uniforms>());
        let lamps = uniform("lamps", LAMPS_MOST * std::mem::size_of::<LampRaw>());
        let table = device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("materials"), contents: bytemuck::cast_slice(&materials::rows()), usage: wgpu::BufferUsages::UNIFORM });
        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("uniforms"),
            entries: &[0, 1, 2].map(|binding| wgpu::BindGroupLayoutEntry {
                binding,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                count: None,
            }),
        });
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("uniforms"),
            layout: &bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: uniforms.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: table.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: lamps.as_entire_binding() },
            ],
        });
        let shadow_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("shadow map"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Depth, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Comparison),
                    count: None,
                },
            ],
        });
        let shadow_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("shadow map"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            compare: Some(wgpu::CompareFunction::LessEqual),
            ..Default::default()
        });
        let image_entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: match binding {
                1 => wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                _ => wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
            },
            count: None,
        };
        let image_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some("image"), entries: &[0, 1].map(image_entry) });
        let surface_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some("surface"), entries: &[0, 1, 2, 3, 4].map(image_entry) });
        let no_maps = [[0; 4], [128, 128, 255, 255], [204, 204, 204, 255], [0, 0, 0, 255]].map(|c: [u8; 4]| Arc::new(Picture::new(1, 1, c.to_vec(), 1, true).expect("one pixel")));
        let image_samplers = [wgpu::AddressMode::ClampToEdge, wgpu::AddressMode::Repeat].map(|wrap| {
            device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some("image"),
                address_mode_u: wrap,
                address_mode_v: wrap,
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                mipmap_filter: wgpu::MipmapFilterMode::Linear,
                anisotropy_clamp: 8,
                ..Default::default()
            })
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("parts"), bind_group_layouts: &[Some(&bgl), Some(&shadow_layout)], immediate_size: 0 });
        let image_pass_layout =
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("images"), bind_group_layouts: &[Some(&bgl), Some(&shadow_layout), Some(&image_layout)], immediate_size: 0 });
        let surface_pass_layout =
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("surfaces"), bind_group_layouts: &[Some(&bgl), Some(&shadow_layout), Some(&surface_layout)], immediate_size: 0 });
        let holes_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("holes"), bind_group_layouts: &[Some(&bgl), None, Some(&surface_layout)], immediate_size: 0 });
        let shadow_pass_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("shadow"), bind_group_layouts: &[Some(&bgl)], immediate_size: 0 });
        let pipelines = Arc::new(Pipelines {
            device: device.clone(),
            shader,
            layouts: [layout, image_pass_layout, surface_pass_layout, shadow_pass_layout, holes_layout],
            format,
            sample_count,
            made: Default::default(),
        });
        Renderer {
            format,
            sample_count,
            pipelines,
            shadow_layout,
            shadow_sampler,
            image_layout,
            surface_layout,
            no_maps,
            image_samplers,
            images: Default::default(),
            bind_group,
            uniforms,
            lamps,
        }
    }

    pub fn format(&self) -> wgpu::TextureFormat {
        self.format
    }

    pub fn sample_count(&self) -> u32 {
        self.sample_count
    }

    /// An image on the GPU, uploaded the first time it is asked for.
    fn image(&self, device: &wgpu::Device, queue: &wgpu::Queue, picture: &Arc<Picture>) -> GpuImage {
        let mut images = self.images.lock().unwrap_or_else(PoisonError::into_inner);
        let (_, image) = images.entry(Arc::as_ptr(picture) as usize).or_insert_with(|| {
            let size = |l: &crate::picture::Level| wgpu::Extent3d { width: l.width as u32, height: l.height as u32, depth_or_array_layers: 1 };
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("image"),
                size: size(&picture.levels[0]),
                mip_level_count: picture.levels.len() as u32,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: if picture.data { wgpu::TextureFormat::Rgba8Unorm } else { wgpu::TextureFormat::Rgba8UnormSrgb },
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            for (n, l) in picture.levels.iter().enumerate() {
                queue.write_texture(
                    wgpu::TexelCopyTextureInfo { texture: &texture, mip_level: n as u32, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                    &l.rgba,
                    wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(l.width as u32 * 4), rows_per_image: None },
                    size(l),
                );
            }
            let view = texture.create_view(&Default::default());
            let bound = [0, 1].map(|k| {
                device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("image"),
                    layout: &self.image_layout,
                    entries: &[
                        wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) },
                        wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.image_samplers[k]) },
                    ],
                })
            });
            (Arc::downgrade(picture), GpuImage { view, bound })
        });
        image.clone()
    }

    /// Builds the pipelines no scene has needed yet on a thread of their own, so a later scene
    /// (a file's images arriving, a reload) doesn't stop the window while they are built. For
    /// the window only: shots build just what they draw.
    pub fn warm_up(&self) {
        let pipelines = self.pipelines.clone();
        let _ = std::thread::Builder::new().name("pipelines".into()).spawn(move || {
            for p in Pipelines::ALL {
                pipelines.get(p);
            }
        });
    }

    /// Puts a scene's parts into GPU buffers (once per scene; the scene can be dropped after).
    pub fn upload(&self, device: &wgpu::Device, queue: &wgpu::Queue, scene: &Scene) -> GpuScene {
        // Images nobody holds any more. While one is in the map its address can't be reused
        // for another: a `Weak` keeps it.
        self.images.lock().unwrap_or_else(PoisonError::into_inner).retain(|_, (held, _)| held.strong_count() > 0);
        let (mut images, mut image_at): (Vec<GpuImage>, HashMap<*const Picture, usize>) = Default::default();
        let mut image = |p: &Arc<Picture>| {
            *image_at.entry(Arc::as_ptr(p)).or_insert_with(|| {
                images.push(self.image(device, queue, p));
                images.len() - 1
            })
        };
        let (mut surfaces, mut surface_at): (Vec<[usize; 4]>, HashMap<[usize; 4], usize>) = Default::default();
        // Each mesh once: the built-in shapes first, then in the order they appear.
        let mut first: HashMap<*const TriMesh, (Shape, usize, usize, &TriMesh)> = HashMap::new();
        for (i, d) in scene.draws.iter().enumerate() {
            for (k, m) in std::iter::once(&d.mesh).chain(d.faces.iter().filter_map(|f| f.sheet.as_ref())).enumerate() {
                first.entry(Arc::as_ptr(m)).or_insert((d.shape, i, k, m));
            }
        }
        let mut order: Vec<_> = first.into_values().collect();
        order.sort_unstable_by_key(|(shape, i, k, _)| (*shape, *i, *k));
        let meshes: Vec<&TriMesh> = order.iter().map(|m| m.3).collect();
        let index: HashMap<*const TriMesh, usize> = meshes.iter().enumerate().map(|(k, m)| (*m as *const TriMesh, k)).collect();
        let (mut opaque, mut faces, mut transparent) = ([vec![], vec![]], vec![], vec![]);
        for d in &scene.draws {
            let part = InstanceRaw::new(d);
            let mesh = index[&Arc::as_ptr(&d.mesh)];
            let tinted = |c, alpha| {
                let [r, g, b] = tint(c);
                ImageRaw([[r, g, b, alpha], [0.0; 4], [0.0; 4], [0.0; 4]])
            };
            let (how, extra) = match (&d.surface, &d.skin) {
                (Some(Surface { maps, alpha, color }), _) => {
                    let maps = [0, 1, 2, 3].map(|k| image(maps[k].as_ref().unwrap_or(&self.no_maps[k])));
                    let at = *surface_at.entry(maps).or_insert_with(|| {
                        surfaces.push(maps);
                        surfaces.len() - 1
                    });
                    (How::Surface(at, *alpha == Alpha::Holes), tinted(*color, *alpha as u32 as f32))
                }
                (None, Some(s)) => (How::Skin(image(&s.picture)), tinted(s.color, 0.0)),
                (None, None) => {
                    let simple = !matches!(d.shape, Shape::Terrain) && materials::is_simple(d.material);
                    (if simple { How::Plain } else { How::Pattern }, ImageRaw::default())
                }
            };
            let own = Item { how, mesh, casts: d.cast_shadow, part, image: extra };
            let on_faces = d.faces.iter().enumerate().map(|(layer, f)| {
                let [r, g, b] = tint(f.color);
                let part = InstanceRaw { color: [r, g, b, 1.0 - f.transparency], ..part };
                let mesh = f.sheet.as_ref().map_or(mesh, |s| index[&Arc::as_ptr(s)]);
                (layer, Item { how: How::Face(image(&f.picture), f.tiles.is_some()), mesh, casts: false, part, image: ImageRaw::face(f) })
            });
            if d.transparency > 0.0 || (how.bare() && materials::is_shell(d.material)) {
                // At 1 there is nothing but the images.
                let items = (d.transparency < 1.0).then_some(own).into_iter().chain(on_faces.map(|f| f.1)).collect();
                transparent.push(SeeThrough { water: d.shape == Shape::Water, centre: d.model_matrix().transform_point3((d.mesh.min + d.mesh.max) * 0.5), items });
            } else {
                opaque[usize::from(!how.bare())].push(own);
                faces.extend(on_faces);
            }
        }
        for items in &mut opaque {
            items.sort_by_key(|i| (i.mesh, i.how, !i.casts));
        }
        // Layer by layer: a part's own images keep their order, and parts share draws.
        faces.sort_by_key(|(layer, i): &(usize, Item)| (*layer, i.mesh, i.how));
        let faces: Vec<Item> = faces.into_iter().map(|f| f.1).collect();
        let (pools, meshes) = pack(device, &meshes);
        let many: usize = transparent.iter().map(|t| t.items.len()).sum();
        let transparent_buf = (many > 0).then(|| {
            [std::mem::size_of::<InstanceRaw>(), std::mem::size_of::<ImageRaw>()].map(|size| {
                device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("transparent instances"),
                    size: (many * size) as u64,
                    usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                })
            })
        });
        let points: Vec<Vec3> = scene.draws.iter().flat_map(|d| d.corners()).collect();
        let (sun_view_proj, size, shadow_px) = sun_view(scene.light.dir, &points, |across| if points.is_empty() { 1 } else { SHADOW_SIZE[usize::from(across > SHADOW_SMALL_STUDS)] });
        let shadow_view = device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("shadow map"),
                size: wgpu::Extent3d { width: size, height: size, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: SHADOW_FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
            .create_view(&Default::default());
        let shadow_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("shadow map"),
            layout: &self.shadow_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&shadow_view) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.shadow_sampler) },
            ],
        });
        let passes = |items: &[Item], blend: bool| items.iter().map(|i| i.how.pass(blend)).collect::<Vec<_>>();
        let mut needed: HashSet<Pass> = [&opaque[0], &opaque[1], &faces].into_iter().flat_map(|items| passes(items, false)).collect();
        needed.extend(transparent.iter().flat_map(|t| passes(&t.items, true)));
        if scene.light.place {
            needed.insert(Pass::Sky);
        }
        if scene.light.shadows {
            needed.extend(opaque.iter().flatten().filter(|i| i.casts).map(|i| if matches!(i.how, How::Surface(_, true)) { Pass::ShadowCut } else { Pass::Shadow }));
        }
        self.pipelines.ready(&needed);
        let surfaces = surfaces
            .iter()
            .map(|maps| {
                let view = |k: usize| wgpu::BindingResource::TextureView(&images[maps[k]].view);
                device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("surface"),
                    layout: &self.surface_layout,
                    entries: &[
                        wgpu::BindGroupEntry { binding: 0, resource: view(0) },
                        wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.image_samplers[1]) },
                        wgpu::BindGroupEntry { binding: 2, resource: view(1) },
                        wgpu::BindGroupEntry { binding: 3, resource: view(2) },
                        wgpu::BindGroupEntry { binding: 4, resource: view(3) },
                    ],
                })
            })
            .collect();
        GpuScene {
            pools,
            meshes,
            images,
            surfaces,
            light: scene.light,
            lamps: scene.lamps.clone(),
            opaque: [Batch::new(device, &opaque[0]), Batch::new(device, &opaque[1])],
            faces: Batch::new(device, &faces),
            shadow_view,
            shadow_group,
            sun_view_proj,
            shadow_px,
            shadows: scene.light.shadows,
            transparent,
            transparent_buf,
            bounds: scene.bounds,
        }
    }

    /// Records one frame into `encoder`: clears to `clear`, draws `gs` from `camera`.
    /// `color` is the render attachment (multisampled when the renderer is), `resolve` the
    /// single-sample texture to resolve into (None when `sample_count` is 1), `depth` a
    /// [`DEPTH_FORMAT`] view with the same sample count. Writes this camera's uniforms and
    /// transparent order through `queue` now: submit before drawing another camera.
    #[allow(clippy::too_many_arguments)]
    pub fn draw(
        &self,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        color: &wgpu::TextureView,
        resolve: Option<&wgpu::TextureView>,
        depth: &wgpu::TextureView,
        gs: &GpuScene,
        camera: &Camera,
        aspect: f32,
        clear: wgpu::Color,
    ) {
        let view_proj = camera.view_proj(aspect, gs.bounds.as_ref());
        let lamps = chosen(&gs.lamps, camera, &view_proj);
        // The camera's axes, across and up as long as half the picture is at 1 stud.
        let to_world = camera.view().inverse();
        let tall = (camera.fov.to_radians() * 0.5).tan();
        let l = &gs.light;
        let v = |v: Vec3, w: f32| v.extend(w).to_array();
        let u = Uniforms {
            view_proj: view_proj.to_cols_array(),
            sun_view_proj: gs.sun_view_proj.to_cols_array(),
            rest: [
                v(l.dir, gs.shadow_px),
                v(l.sun, f32::from(u8::from(l.place))),
                v(l.away, 0.0),
                v(l.up, 0.0),
                v(l.side, 0.0),
                v(l.down, 0.0),
                v(l.sky[0], 0.0),
                v(l.sky[1], 0.0),
                v(l.sky[2], 0.0),
                v(camera.pos, lamps.len() as f32),
                (to_world.x_axis * tall * aspect).to_array(),
                (to_world.y_axis * tall).to_array(),
                (-to_world.z_axis).to_array(),
            ],
        };
        queue.write_buffer(&self.uniforms, 0, bytemuck::bytes_of(&u));
        if !lamps.is_empty() {
            queue.write_buffer(&self.lamps, 0, bytemuck::cast_slice(&lamps.iter().map(Lamp::raw).collect::<Vec<_>>()));
        }
        // Some parts of one mesh, from the instance buffer set before.
        let draw = |rp: &mut wgpu::RenderPass<'_>, mesh: usize, parts: Range<u32>| {
            let m = gs.meshes[mesh];
            let pool = &gs.pools[m.pool];
            rp.set_vertex_buffer(0, pool.vertices.slice(..));
            rp.set_index_buffer(pool.indices.slice(..), wgpu::IndexFormat::Uint32);
            rp.draw_indexed(m.first_index..m.end_index, m.base_vertex, parts);
        };
        // Back to front by the part's centre's distance from the camera.
        let mut order: Vec<&SeeThrough> = gs.transparent.iter().collect();
        order.sort_by(|a, b| b.water.cmp(&a.water).then(b.centre.distance_squared(camera.pos).total_cmp(&a.centre.distance_squared(camera.pos))));
        let mut see_through: Vec<Group> = vec![];
        if let Some([parts, images]) = &gs.transparent_buf {
            let items = || order.iter().flat_map(|t| &t.items);
            queue.write_buffer(parts, 0, bytemuck::cast_slice(&items().map(|i| i.part).collect::<Vec<_>>()));
            queue.write_buffer(images, 0, bytemuck::cast_slice(&items().map(|i| i.image).collect::<Vec<_>>()));
            see_through = groups(items());
        }
        {
            let mut rp = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("shadow"),
                color_attachments: &[],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &gs.shadow_view,
                    depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Store }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            rp.set_bind_group(0, &self.bind_group, &[]);
            // See-through parts cast none.
            for batch in gs.opaque.iter().filter(|_| gs.shadows) {
                let Some(parts) = &batch.parts else { continue };
                rp.set_vertex_buffer(1, parts.slice(..));
                for g in batch.groups.iter().filter(|g| g.casts > g.parts.start) {
                    if let How::Surface(s, true) = g.how {
                        rp.set_pipeline(self.pipelines.get(Pass::ShadowCut));
                        rp.set_bind_group(2, &gs.surfaces[s], &[]);
                    } else {
                        rp.set_pipeline(self.pipelines.get(Pass::Shadow));
                    }
                    draw(&mut rp, g.mesh, g.parts.start..g.casts);
                }
            }
        }
        let mut rp = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("parts"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: color,
                depth_slice: None,
                resolve_target: resolve,
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(clear), store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: depth,
                depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(0.0), store: wgpu::StoreOp::Discard }),
                stencil_ops: None,
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        rp.set_bind_group(0, &self.bind_group, &[]);
        rp.set_bind_group(1, &gs.shadow_group, &[]);
        let run = |rp: &mut wgpu::RenderPass<'_>, groups: &[Group], parts: &wgpu::Buffer, images: Option<&wgpu::Buffer>, blend: bool| {
            rp.set_vertex_buffer(1, parts.slice(..));
            if let Some(i) = images {
                rp.set_vertex_buffer(2, i.slice(..));
            }
            for g in groups {
                let image = match g.how {
                    How::Plain | How::Pattern => None,
                    How::Skin(i) => Some(&gs.images[i].bound[1]),
                    How::Surface(s, _) => Some(&gs.surfaces[s]),
                    How::Face(i, tiled) => Some(&gs.images[i].bound[usize::from(tiled)]),
                };
                rp.set_pipeline(self.pipelines.get(g.how.pass(blend)));
                if let Some(image) = image {
                    rp.set_bind_group(2, image, &[]);
                }
                draw(rp, g.mesh, g.parts.clone());
            }
        };
        for batch in [&gs.opaque[0], &gs.opaque[1], &gs.faces] {
            if let Some(parts) = &batch.parts {
                run(&mut rp, &batch.groups, parts, batch.images.as_ref(), false);
            }
        }
        if l.place {
            rp.set_pipeline(self.pipelines.get(Pass::Sky));
            rp.draw(0..3, 0..1);
        }
        if let Some([parts, images]) = &gs.transparent_buf {
            run(&mut rp, &see_through, parts, Some(images), true);
        }
    }
}

/// Headless rendering: a device, a renderer for [`COLOR_FORMAT`], render targets per call.
pub struct Offscreen {
    pub gpu: Gpu,
    pub renderer: Renderer,
}

impl Offscreen {
    /// Opens the adapter (`MemoryHints::MemoryUsage`) and builds the pipelines.
    pub fn new(pref: AdapterPref) -> Result<Offscreen, String> {
        let instance = new_instance();
        let gpu = request_gpu(&instance, pref, None, wgpu::MemoryHints::MemoryUsage)?;
        let samples = pick_sample_count(&gpu.adapter, COLOR_FORMAT);
        let renderer = Renderer::new(&gpu.device, COLOR_FORMAT, samples);
        Ok(Offscreen { gpu, renderer })
    }

    pub fn adapter(&self) -> &AdapterInfo {
        &self.gpu.info
    }

    pub fn upload(&self, scene: &Scene) -> GpuScene {
        self.renderer.upload(&self.gpu.device, &self.gpu.queue, scene)
    }

    /// Renders `gs` from `camera` at `width` x `height`; RGBA8 sRGB rows, top row first.
    pub fn render_rgba(&self, gs: &GpuScene, camera: &Camera, width: u32, height: u32) -> Result<Vec<u8>, String> {
        let max = self.gpu.device.limits().max_texture_dimension_2d;
        if width == 0 || height == 0 || width > max || height > max {
            return Err(format!("image size {width}x{height} out of range: 1 to {max} each way"));
        }
        let dev = &self.gpu.device;
        let size = wgpu::Extent3d { width, height, depth_or_array_layers: 1 };
        let tex = |format, samples, usage| {
            dev.create_texture(&wgpu::TextureDescriptor {
                label: None,
                size,
                mip_level_count: 1,
                sample_count: samples,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage,
                view_formats: &[],
            })
        };
        let samples = self.renderer.sample_count();
        let out = tex(COLOR_FORMAT, 1, wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC);
        let msaa = (samples > 1).then(|| tex(COLOR_FORMAT, samples, wgpu::TextureUsages::RENDER_ATTACHMENT));
        let depth = tex(DEPTH_FORMAT, samples, wgpu::TextureUsages::RENDER_ATTACHMENT);
        let out_view = out.create_view(&Default::default());
        let msaa_view = msaa.as_ref().map(|t| t.create_view(&Default::default()));
        let depth_view = depth.create_view(&Default::default());
        let mut enc = dev.create_command_encoder(&Default::default());
        let (color, resolve) = match &msaa_view {
            Some(m) => (m, Some(&out_view)),
            None => (&out_view, None),
        };
        self.renderer.draw(&self.gpu.queue, &mut enc, color, resolve, &depth_view, gs, camera, width as f32 / height as f32, background());
        let padded = (width * 4).div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT) * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let readback = dev.create_buffer(&wgpu::BufferDescriptor {
            label: Some("readback"),
            size: (padded * height) as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        enc.copy_texture_to_buffer(
            out.as_image_copy(),
            wgpu::TexelCopyBufferInfo { buffer: &readback, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(padded), rows_per_image: None } },
            size,
        );
        self.gpu.queue.submit([enc.finish()]);
        let slice = readback.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        dev.poll(wgpu::PollType::wait_indefinitely()).map_err(|e| format!("GPU wait failed: {e}"))?;
        rx.recv().map_err(|_| "GPU readback never finished".to_string())?.map_err(|e| format!("GPU readback failed: {e}"))?;
        let data = slice.get_mapped_range().map_err(|e| format!("GPU readback failed: {e}"))?;
        let row = (width * 4) as usize;
        let mut px = Vec::with_capacity(row * height as usize);
        for r in data.chunks(padded as usize).take(height as usize) {
            px.extend_from_slice(&r[..row]);
        }
        Ok(px)
    }

    pub fn render_png(&self, gs: &GpuScene, camera: &Camera, width: u32, height: u32) -> Result<Vec<u8>, String> {
        Ok(encode_png(&self.render_rgba(gs, camera, width, height)?, width, height))
    }
}

/// RGBA8 rows -> PNG bytes.
pub fn encode_png(rgba: &[u8], width: u32, height: u32) -> Vec<u8> {
    let mut out = vec![];
    {
        let mut e = png::Encoder::new(&mut out, width, height);
        e.set_color(png::ColorType::Rgba);
        e.set_depth(png::BitDepth::Eight);
        let mut w = e.write_header().expect("PNG header into memory");
        w.write_image_data(rgba).expect("PNG data into memory");
    }
    out
}

/// One shot: opens the adapter, renders, encodes. For several views use [`Offscreen`] once.
pub fn render_png(scene: &Scene, camera: &Camera, size: (u32, u32), pref: AdapterPref) -> Result<(Vec<u8>, AdapterInfo), String> {
    let off = Offscreen::new(pref)?;
    let gs = off.upload(scene);
    let png = off.render_png(&gs, camera, size.0, size.1)?;
    Ok((png, off.gpu.info.clone()))
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::camera::{frame, View};
    use crate::load::Kind;
    use crate::mesh::{unit, Shape};
    use crate::scene::Counts;
    use crate::lighting::MODEL_SUN;
    use std::collections::BTreeMap;

    fn one_block(color: [u8; 3]) -> Scene {
        let d = Draw {
            path: "B".into(),
            class: "Part".into(),
            shape: Shape::Block,
            mesh: unit(Shape::Block),
            scale: [4.0, 4.0, 4.0],
            position: [0.0; 3],
            rotation: [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]],
            color,
            vertex_colors: false,
            material: 0,
            surface: None,
            skin: None,
            faces: vec![],
            transparency: 0.0,
            cast_shadow: true,
            approximated: None,
        };
        let bounds = Bounds::from_points(d.corners());
        Scene {
            kind: Kind::Model,
            draws: vec![d],
            counts: Counts { instances: 1, parts: 1, drawn: 1, ..Default::default() },
            approximations: vec![],
            assets: Default::default(),
            not_drawn_totals: BTreeMap::new(),
            bounds,
            warnings: vec![],
            parts: None,
            terrain: vec![],
            ..Default::default()
        }
    }

    fn px(rgba: &[u8], w: u32, x: u32, y: u32) -> [u8; 3] {
        let i = ((y * w + x) * 4) as usize;
        [rgba[i], rgba[i + 1], rgba[i + 2]]
    }

    fn close(a: [u8; 3], b: [u8; 3], tol: u8) -> bool {
        a.iter().zip(b).all(|(x, y)| x.abs_diff(y) <= tol)
    }

    /// Software adapter only (never the hardware GPU in a test): one block, front view.
    #[test]
    fn render_block_software_centre_lit_corner_background() {
        let color = [200, 40, 40];
        let scene = one_block(color);
        let off = Offscreen::new(AdapterPref::Software).expect("software adapter (WARP)");
        assert!(off.adapter().software, "{:?}", off.adapter());
        assert_eq!(off.adapter().backend, "dx12");
        assert_eq!(off.renderer.sample_count(), 4, "WARP does 4x MSAA");
        let gs = off.upload(&scene);
        let expect_front = lit(color, -Vec3::Z);
        let bg = BACKGROUND_SRGB;
        // 64 wide is exactly 256 bytes a row; 70 wide needs the row padding taken out.
        for (w, h) in [(64u32, 64u32), (70, 50)] {
            let cam = frame(View::Front, scene.bounds.as_ref(), w as f32 / h as f32, 70.0);
            let rgba = off.render_rgba(&gs, &cam, w, h).unwrap();
            assert_eq!(rgba.len(), (w * h * 4) as usize);
            let c = px(&rgba, w, w / 2, h / 2);
            assert!(close(c, expect_front, 2), "{w}x{h} centre {c:?}, expected the lit front face {expect_front:?}");
            for (x, y) in [(0, 0), (w - 1, 0), (0, h - 1), (w - 1, h - 1)] {
                let p = px(&rgba, w, x, y);
                assert!(close(p, bg, 1), "{w}x{h} corner ({x},{y}) {p:?}, expected background {bg:?}");
            }
            assert!(rgba.chunks(4).all(|p| p[3] == 255), "opaque image");
        }
        // A slab over a wider floor shades the floor's middle, not its corner; not with CastShadow off.
        for casts in [true, false] {
            let mut s = one_block(color);
            s.draws[0].scale = [20.0, 1.0, 20.0];
            let mut roof = s.draws[0].clone();
            (roof.scale, roof.position, roof.cast_shadow) = ([6.0, 1.0, 6.0], [0.0, 6.0, 0.0], casts);
            s.draws.push(roof);
            s.bounds = Bounds::from_points(s.draws.iter().flat_map(|d| d.corners()));
            // Where the sun through the roof's middle meets the floor's top (5.5 studs lower).
            let gs = off.upload(&s);
            assert_eq!((gs.meshes.len(), gs.opaque[0].groups.len(), gs.opaque[0].groups[0].parts.clone()), (1, 1, 0..2), "one mesh, one draw");
            let hit = Vec3::new(0.0, 0.5, 0.0) - Vec3::new(MODEL_SUN[0], 0.0, MODEL_SUN[2]) * 5.5;
            let at = |p: Vec3| {
                let cam = Camera::looking(p + Vec3::new(4.0, 3.0, 4.0), p, 20.0);
                px(&off.render_rgba(&gs, &cam, 32, 32).unwrap(), 32, 16, 16)
            };
            let (under, open) = (at(hit), at(Vec3::new(-9.0, 0.5, -9.0)));
            assert!(close(open, lit(color, Vec3::Y), 2), "open floor {open:?}");
            if casts {
                assert!(under[0] + 40 < open[0], "shaded {under:?}, open {open:?}");
            } else {
                assert!(close(under, open, 2), "no shadow {under:?}, open {open:?}");
            }
        }
        // The PNG wrapper decodes to the same size.
        let cam = frame(View::Iso, scene.bounds.as_ref(), 1.0, 70.0);
        let png = off.render_png(&gs, &cam, 32, 32).unwrap();
        let info = png::Decoder::new(std::io::Cursor::new(png)).read_info().unwrap().info().clone();
        assert_eq!((info.width, info.height), (32, 32));
    }

    /// The window's warm-up builds every pipeline beside a scene that needs some of them, each
    /// once, and the scene draws as without it.
    #[test]
    fn render_warm_up_builds_every_pipeline_beside_an_upload() {
        let off = Offscreen::new(AdapterPref::Software).expect("software adapter (WARP)");
        let mut scene = one_block([200, 40, 40]);
        scene.draws[0].material = crate::materials::named("Brick").unwrap();
        off.renderer.warm_up();
        let gs = off.upload(&scene);
        let cam = frame(View::Front, scene.bounds.as_ref(), 1.0, 70.0);
        let c = px(&off.render_rgba(&gs, &cam, 32, 32).unwrap(), 32, 16, 16);
        assert!(c[0] > c[1] + 40, "brick red {c:?}");
        let pipelines = off.renderer.pipelines.clone();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
        while Pipelines::ALL.iter().any(|p| pipelines.made[*p as usize].get().is_none()) {
            assert!(std::time::Instant::now() < deadline, "the warm-up never finished");
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }

    /// Many parts with one mesh and one image: each is uploaded once, and drawn in one go. And a
    /// mesh read from a file looks as the same shape of gate's own does, stretched and turned.
    #[test]
    fn render_read_meshes_share_an_upload_and_are_lit_like_gates_own() {
        use crate::assets::Library;
        use crate::scene::{build_scene, SceneOptions};
        use rbx_dom_weak::types::{CFrame, Content, Matrix3, Vector3};
        use rbx_dom_weak::{InstanceBuilder, WeakDom};
        let library = Arc::new(Library::by_hand());
        library.put(1, Ok(crate::filemesh::files::v2(&unit(Shape::Wedge))));
        library.put(2, Ok(crate::picture::tests::four_corners(64)));
        let opts = SceneOptions { library, ..Default::default() };
        let scene = |parts: Vec<InstanceBuilder>| {
            let dom = WeakDom::new(InstanceBuilder::new("DataModel").with_child(InstanceBuilder::new("Model").with_children(parts)));
            build_scene(&dom, Kind::Model, &opts)
        };
        // A third of a turn about the diagonal.
        let turned = Matrix3::new(Vector3::new(0., 0., 1.), Vector3::new(1., 0., 0.), Vector3::new(0., 1., 0.));
        let part = |class: &str, x: f32| {
            InstanceBuilder::new(class).with_property("Size", Vector3::new(2., 6., 3.)).with_property("CFrame", CFrame::new(Vector3::new(x, 0., 0.), turned))
        };
        let mesh = |x: f32| part("MeshPart", x).with_property("MeshContent", Content::from("rbxassetid://1")).with_property("InitialSize", Vector3::new(1., 1., 1.));
        let off = Offscreen::new(AdapterPref::Software).expect("software adapter (WARP)");

        let many = scene((0..500).map(|i| mesh(i as f32).with_property("TextureContent", Content::from("rbxassetid://2"))).collect());
        assert!(many.approximations.is_empty());
        for _ in 0..2 {
            let gs = off.upload(&many);
            assert_eq!((gs.meshes.len(), gs.images.len(), gs.opaque[1].groups.len(), gs.opaque[1].groups[0].parts.clone()), (1, 1, 1, 0..500));
            assert_eq!(off.renderer.images.lock().unwrap().len(), 1, "the next scene has it already");
        }

        let picture = |s: &Scene, view| off.render_rgba(&off.upload(s), &frame(view, s.bounds.as_ref(), 1.0, 70.0), 64, 64).unwrap();
        let (read, own) = (scene(vec![mesh(0.)]), scene(vec![part("WedgePart", 0.)]));
        for view in [View::Iso, View::Front, View::Back, View::Left, View::Right, View::Top, View::Bottom] {
            assert!(picture(&read, view) == picture(&own, view), "{view:?}");
        }
    }
}

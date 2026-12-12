//! The viewer window (phase 1a; design sections 1 and 4.5): winit + egui over the core
//! [`Renderer`], read-only.
//!
//! - Opens on the file, frames everything from `iso` (or the `--select` instance). Studio's
//!   camera: right drag looks around, WASD and Q/E fly (Shift: slower), arrows move and turn,
//!   middle drag pans, the wheel moves toward the cursor, a click selects a part, `F` goes to it
//!   (else frames everything). Left drag orbits what is in the middle of the picture.
//! - A top bar: buttons (reset, named views, focus, reload, shadows, speed), file name, kind, counts, how many parts are drawn as boxes until meshes are
//!   supported (phase 4), warnings. A file that doesn't load still opens the window, with the
//!   error in it (a double-clicked gate-view has no console). Only "no GPU at all" falls
//!   back to a message box.
//!
//! On a Mac, files double-clicked in Finder arrive while the app runs (`mac_open.rs`), so
//! one process can hold several windows ([`Windows`]): each [`App`] is one, with its own file,
//! camera and GPU device. The process ends with its last window.
//!
//! Each frame is two passes ([`record_frame`]): the core renderer's (clears, MSAA, resolves
//! into the target) and egui's (loads, draws the bar on the single-sample target). Both draw
//! to an sRGB view of the surface (`*Srgb` format, or a non-sRGB surface with an sRGB view
//! format), so the core's colours and egui's both come out right.
//!
//! Tests compile this module and unit-test its pure parts and [`record_frame`] offscreen on
//! the software adapter. Nothing here is ever run by a test with a real window: no test shows
//! a window, takes focus or sends input.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use glam::{Vec3, Vec4Swizzles};

use winit::application::ApplicationHandler;
use winit::event::{DeviceEvent, DeviceId, ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{KeyCode, PhysicalKey};
use winit::window::{CursorGrabMode, Window, WindowId};

use crate::camera::{frame_centred, Orbit, View, DEFAULT_FOV};
use crate::cli::{Args, Failure, Mode, EXIT_ERROR, EXIT_OK};
use crate::render::{background, pick_sample_count, request_gpu, AdapterPref, GpuScene, Renderer, DEPTH_FORMAT};
use crate::scene::{Bounds, Draw, Scene, SceneOptions, Why};

/// `gate-view <file> [--select <path>] [--wait]`. Returns when the window closes.
pub fn run(args: &Args) -> Result<serde_json::Value, Failure> {
    let Mode::Window { file, select, .. } = &args.mode else { unreachable!("window::run takes the window mode") };
    let mut content = load_content(file, select.as_deref());
    // Reads the registry only (never in tests: they call load_content).
    if let Some(w) = crate::assoc::stale_warning() {
        content.notes.push(w);
    }
    open(content, args.adapter, Some((file.clone(), select.clone()))).map(|_| serde_json::json!({}))
}

/// gate-view started with no arguments: a window that says how to open a file. On a Mac that is
/// also how a double-clicked file starts it; then the file's window opens instead.
pub fn run_without_file() -> i32 {
    let c = Content {
        title: "Gate Viewer".into(),
        file_name: String::new(),
        scene: None,
        error: Some("No file to show. Open a .rbxm or .rbxmx: run `gate view --register` once, then double-click the file; or `gate view <file>`.".into()),
        select: None,
        notes: vec![],
    };
    match open(c, AdapterPref::Auto, None) {
        Ok(()) => EXIT_OK,
        Err(_) => EXIT_ERROR,
    }
}

/// What the window shows.
#[derive(Debug, Clone)]
pub struct Content {
    pub title: String,
    pub file_name: String,
    pub scene: Option<Scene>,
    /// The file couldn't be shown: said in the window.
    pub error: Option<String>,
    /// `--select`'s bounds, framed on load and by `F`.
    pub select: Option<Bounds>,
    /// Warnings for the bar (`--select` matched nothing, a stale association, ...).
    pub notes: Vec<String>,
}

/// Loads `file` into what the window shows; errors become content, never a failure.
pub fn load_content(file: &Path, select: Option<&str>) -> Content {
    let file_name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| file.display().to_string());
    let mut c = Content { title: format!("{file_name} - Gate Viewer"), file_name, scene: None, error: None, select: None, notes: vec![] };
    match crate::load::load_path(file) {
        Ok(loaded) => {
            let scene = crate::scene::scene_of(&loaded, &SceneOptions::default());
            drop(loaded);
            if let Some(path) = select {
                match select_bounds(&scene, path) {
                    Ok(b) => c.select = Some(b),
                    Err(e) => c.notes.push(e),
                }
            }
            c.notes.extend(scene.warnings.iter().cloned());
            c.scene = Some(scene);
        }
        Err(e) => c.error = Some(format!("Couldn't open {}: {e}", file.display())),
    }
    c
}

/// `--select`: the bounds of what is drawn at or under `path`.
pub fn select_bounds(scene: &Scene, path: &str) -> Result<Bounds, String> {
    scene.bounds_under(path).ok_or_else(|| format!("--select {path}: nothing drawn at or under that path (dot path from the file's root, e.g. Workspace.Map)"))
}

/// The top bar's lines: (summary, approximation line if any).
pub fn bar_text(file_name: &str, scene: &Scene) -> (String, Option<String>) {
    let c = &scene.counts;
    let kind = match scene.kind {
        crate::load::Kind::Place => "place",
        crate::load::Kind::Model => "model",
    };
    let summary = format!("{file_name}   {kind}, {} instances, {} parts, {} drawn", c.instances, c.parts, c.drawn + c.approximated);
    let boxes = scene.approximations.iter().filter(|a| matches!(a.why, Why::MeshAsBox | Why::UnionAsBox)).count();
    let other = scene.approximations.len() - boxes;
    let mut parts = vec![];
    if boxes > 0 {
        parts.push(format!("{boxes} part{} drawn as boxes until meshes are supported", if boxes == 1 { "" } else { "s" }));
    }
    if other > 0 {
        parts.push(format!("{other} other approximation{}", if other == 1 { "" } else { "s" }));
    }
    (summary, (!parts.is_empty()).then(|| parts.join("; ")))
}

/// Mouse drag in pixels -> orbit (yaw, pitch) in radians: a drag across the view's height
/// turns half a circle, and what is near the camera follows the mouse.
pub fn drag_to_orbit(dx: f32, dy: f32, height: f32) -> (f32, f32) {
    let k = std::f32::consts::PI / height.max(1.0);
    (dx * k, -dy * k)
}

/// Right drag in mouse counts -> look (yaw, pitch) in radians.
pub fn drag_to_look(dx: f32, dy: f32) -> (f32, f32) {
    let k = 0.25f32.to_radians();
    (dx * k, -dy * k)
}

/// The flying keys: what is held -> direction (x right, y up, z forward; at most 1 long) and
/// how fast the arrows turn.
pub fn fly_input(held: &HashSet<KeyCode>) -> (Vec3, f32) {
    use KeyCode::*;
    let axis = |plus: &[KeyCode], minus: &[KeyCode]| {
        let on = |keys: &[KeyCode]| f32::from(u8::from(keys.iter().any(|k| held.contains(k))));
        on(plus) - on(minus)
    };
    let dir = Vec3::new(axis(&[KeyD], &[KeyA]), axis(&[KeyE], &[KeyQ]), axis(&[KeyW, ArrowUp], &[KeyS, ArrowDown]));
    (dir.clamp_length_max(1.0), axis(&[ArrowRight], &[ArrowLeft]))
}

/// Flying speed in studs a second at slider 1: by the size of what is shown.
pub fn fly_speed(bounds: Option<&Bounds>) -> f32 {
    (bounds.map_or(0.0, |b| Vec3::from(b.size).length()) * 0.3).clamp(8.0, 120.0)
}

/// The nearest part a ray from `from` (unit `dir`) meets, by its box: (index, distance).
pub fn pick(draws: &[Draw], from: Vec3, dir: Vec3) -> Option<(usize, f32)> {
    let hit = |d: &Draw| {
        let m = d.model_matrix().inverse();
        let (o, v) = (m.transform_point3(from), m.transform_vector3(dir));
        let (a, b) = ((Vec3::splat(-0.5) - o) / v, (Vec3::splat(0.5) - o) / v);
        let (near, far) = (a.min(b).max_element(), a.max(b).min_element());
        (near.is_finite() && near <= far && near > 0.0).then_some(near)
    };
    draws.iter().enumerate().filter_map(|(i, d)| hit(d).map(|t| (i, t))).min_by(|a, b| a.1.total_cmp(&b.1))
}

/// The edges of a part's box on a picture of `size`, cut off at the camera.
pub fn outline(d: &Draw, orbit: &Orbit, size: (f32, f32)) -> Vec<[(f32, f32); 2]> {
    let aspect = size.0 / size.1.max(1.0);
    let cam = orbit.camera();
    let vp = cam.projection(aspect, 0.05, 1.0e5) * cam.view();
    let c = d.corners().map(|p| vp * p.extend(1.0));
    let mut out = vec![];
    for i in 0..8usize {
        for bit in [1, 2, 4] {
            let j = i | bit;
            if j == i {
                continue;
            }
            let (mut a, mut b) = (c[i], c[j]);
            if a.w.min(b.w) < 0.05 {
                if a.w.max(b.w) < 0.05 {
                    continue;
                }
                let cut = a + (b - a) * ((0.05 - a.w) / (b.w - a.w));
                if a.w < 0.05 {
                    a = cut;
                } else {
                    b = cut;
                }
            }
            out.push([a, b].map(|p| {
                let n = p.xyz() / p.w;
                ((n.x * 0.5 + 0.5) * size.0, (0.5 - n.y * 0.5) * size.1)
            }));
        }
    }
    out
}

/// What the bar's buttons ask for.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Action {
    Reset,
    Face(View),
    Focus,
    Reload,
}

/// The window's own state that the bar shows and changes.
#[derive(Debug, Clone)]
pub struct UiState {
    /// The speed slider: times [`fly_speed`].
    pub speed: f32,
    pub shadows: bool,
    /// The selected part's path.
    pub selected: Option<String>,
    /// Its outline, in egui points.
    pub outline: Vec<[(f32, f32); 2]>,
    /// Whether there is a file to reload.
    pub can_reload: bool,
    pub action: Option<Action>,
}

impl Default for UiState {
    fn default() -> UiState {
        UiState { speed: 1.0, shadows: true, selected: None, outline: vec![], can_reload: false, action: None }
    }
}

fn buttons(ui: &mut egui::Ui, st: &mut UiState, has_scene: bool) {
    ui.horizontal_wrapped(|ui| {
        if has_scene {
            if ui.button("Reset view").on_hover_text("Back to how the file opened").clicked() {
                st.action = Some(Action::Reset);
            }
            ui.menu_button("View", |ui| {
                for (v, name) in [(View::Front, "Front"), (View::Back, "Back"), (View::Left, "Left"), (View::Right, "Right"), (View::Top, "Top"), (View::Bottom, "Bottom")] {
                    if ui.button(name).clicked() {
                        st.action = Some(Action::Face(v));
                        ui.close();
                    }
                }
            });
            if ui.button("Focus").on_hover_text("Go to the selected part, or everything (F)").clicked() {
                st.action = Some(Action::Focus);
            }
        }
        if st.can_reload && ui.button("Reload").on_hover_text("Read the file again").clicked() {
            st.action = Some(Action::Reload);
        }
        if has_scene {
            ui.checkbox(&mut st.shadows, "Shadows");
            ui.label("Speed");
            ui.add(egui::Slider::new(&mut st.speed, 0.1..=10.0).logarithmic(true).show_value(false)).on_hover_text("How fast the keys fly");
        }
    });
}

/// Mouse drag in pixels -> pan in fractions of the view height (what `Orbit::pan` takes).
pub fn drag_to_pan(dx: f32, dy: f32, height: f32) -> (f32, f32) {
    (dx / height.max(1.0), dy / height.max(1.0))
}

/// Wheel lines (positive = away from you = closer) -> zoom factor.
pub fn wheel_factor(lines: f32) -> f32 {
    0.85f32.powf(lines.clamp(-20.0, 20.0))
}

/// The orbit the window opens with: everything (or the selection) from `iso`.
pub fn initial_orbit(content: &Content, aspect: f32) -> Orbit {
    let bounds = content.select.or(content.scene.as_ref().and_then(|s| s.bounds));
    Orbit::from_camera(&frame_centred(View::Iso, bounds.as_ref(), aspect, DEFAULT_FOV))
}

/// The egui part of a frame: the top bar and, for a file that didn't open, the error.
pub fn ui(ctx: &egui::Context, input: egui::RawInput, content: &Content, st: &mut UiState) -> egui::FullOutput {
    ctx.run_ui(input, |ui| {
        let painter = ui.ctx().layer_painter(egui::LayerId::background());
        for [a, b] in &st.outline {
            painter.line_segment([egui::pos2(a.0, a.1), egui::pos2(b.0, b.1)], egui::Stroke::new(1.5, egui::Color32::from_rgb(0, 162, 255)));
        }
        egui::Panel::top("bar").show(ui, |ui| {
            buttons(ui, st, content.scene.is_some());
            match &content.scene {
                Some(scene) => {
                    let (summary, approx) = bar_text(&content.file_name, scene);
                    ui.label(egui::RichText::new(summary).strong());
                    if let Some(a) = approx {
                        ui.label(a);
                    }
                    if let Some(s) = &st.selected {
                        ui.label(format!("Selected: {s}"));
                    }
                }
                None => {
                    ui.label(egui::RichText::new(if content.file_name.is_empty() { "Gate Viewer".to_string() } else { content.file_name.clone() }).strong());
                }
            }
            for n in content.notes.iter().take(5) {
                ui.label(egui::RichText::new(n).color(egui::Color32::from_rgb(150, 90, 0)));
            }
            if content.notes.len() > 5 {
                ui.label(format!("and {} more warnings (gate view <file> --info --json lists them)", content.notes.len() - 5));
            }
        });
        if let Some(e) = &content.error {
            egui::CentralPanel::no_frame().show(ui, |ui| {
                ui.centered_and_justified(|ui| {
                    ui.label(egui::RichText::new(e).size(16.0).color(egui::Color32::from_rgb(140, 20, 20)));
                });
            });
        }
    })
}

/// Render targets of one frame: `color` is the core renderer's attachment (multisampled
/// when it is), `target` the single-sample view the frame ends in (the surface's), `depth`
/// matches `color`'s sample count.
pub struct Targets<'a> {
    pub color: &'a wgpu::TextureView,
    pub target: &'a wgpu::TextureView,
    pub depth: &'a wgpu::TextureView,
    pub size: (u32, u32),
}

/// Records a whole frame: the scene (or just the background), then egui on top.
#[allow(clippy::too_many_arguments)]
pub fn record_frame(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    renderer: &Renderer,
    scene: Option<&GpuScene>,
    orbit: &Orbit,
    egui_renderer: &mut egui_wgpu::Renderer,
    egui_ctx: &egui::Context,
    full: egui::FullOutput,
    t: &Targets,
) -> wgpu::CommandEncoder {
    let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("frame") });
    let aspect = t.size.0 as f32 / t.size.1.max(1) as f32;
    let multisampled = renderer.sample_count() > 1;
    match scene {
        Some(gs) => {
            let resolve = multisampled.then_some(t.target);
            let color = if multisampled { t.color } else { t.target };
            renderer.draw(queue, &mut enc, color, resolve, t.depth, gs, &orbit.camera(), aspect, background());
        }
        None => {
            enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("clear"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: t.target,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(background()), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
        }
    }
    let screen = egui_wgpu::ScreenDescriptor { size_in_pixels: [t.size.0, t.size.1], pixels_per_point: full.pixels_per_point };
    let jobs = egui_ctx.tessellate(full.shapes, full.pixels_per_point);
    let mut textures = full.textures_delta;
    for (id, deltas) in textures.set.drain() {
        for delta in &deltas {
            egui_renderer.update_texture(device, queue, id, delta);
        }
    }
    let extra = egui_renderer.update_buffers(device, queue, &mut enc, &jobs, &screen);
    if !extra.is_empty() {
        queue.submit(extra);
    }
    {
        let rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("egui"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: t.target,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        let mut rp = rp.forget_lifetime();
        egui_renderer.render(&mut rp, &jobs, &screen);
    }
    for id in textures.free.drain() {
        egui_renderer.free_texture(&id);
    }
    enc
}

/// The sRGB format to draw in for a surface offering `formats`: an sRGB one if listed, else
/// the first one's sRGB view (`(surface format, view format)`).
pub fn pick_surface_format(formats: &[wgpu::TextureFormat]) -> Option<(wgpu::TextureFormat, wgpu::TextureFormat)> {
    if let Some(f) = formats.iter().find(|f| f.is_srgb()) {
        return Some((*f, *f));
    }
    let f = *formats.first()?;
    Some((f, f.add_srgb_suffix()))
}

fn texture(device: &wgpu::Device, format: wgpu::TextureFormat, size: (u32, u32), samples: u32) -> wgpu::TextureView {
    device
        .create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d { width: size.0.max(1), height: size.1.max(1), depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: samples,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        })
        .create_view(&Default::default())
}

// ---- the live window (never run by tests) ----

struct Live {
    window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    view_format: wgpu::TextureFormat,
    device: wgpu::Device,
    queue: wgpu::Queue,
    renderer: Renderer,
    gs: Option<GpuScene>,
    msaa: Option<wgpu::TextureView>,
    depth: wgpu::TextureView,
    egui_ctx: egui::Context,
    egui_state: egui_winit::State,
    egui_renderer: egui_wgpu::Renderer,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum DragMode {
    Look,
    Orbit,
    Pan,
}

#[derive(Default)]
struct Input {
    /// What a drag does, and the button that ends it.
    drag: Option<(DragMode, MouseButton)>,
    /// Where the left button went down, until the mouse moves away: a click.
    click: Option<(f64, f64)>,
    cursor: (f64, f64),
    mods: winit::keyboard::ModifiersState,
    held: HashSet<KeyCode>,
    /// The last flying frame.
    tick: Option<Instant>,
}

struct App {
    content: Content,
    adapter: AdapterPref,
    live: Option<Live>,
    orbit: Option<Orbit>,
    input: Input,
    ui: UiState,
    selected: Option<usize>,
    /// The file and `--select`, to reload.
    source: Option<(PathBuf, Option<String>)>,
}

/// Every open window of this process: one, and on a Mac one more per file Finder opens.
struct Windows {
    open: Vec<App>,
    adapter: AdapterPref,
    /// The first window couldn't start: the process's error.
    failed: Option<String>,
}

fn open(content: Content, adapter: AdapterPref, source: Option<(PathBuf, Option<String>)>) -> Result<(), Failure> {
    let event_loop = EventLoop::new().map_err(|e| fatal(format!("couldn't start the window: {e}")))?;
    event_loop.set_control_flow(ControlFlow::Wait);
    #[allow(unused_mut)]
    let mut content = content;
    #[cfg(target_os = "macos")]
    if let Err(e) = crate::mac_open::install(&event_loop) {
        content.notes.push(format!("files double-clicked in Finder won't open here ({e}); use gate view <file>"));
    }
    let mut windows = Windows { open: vec![App::new(content, adapter, source)], adapter, failed: None };
    event_loop.run_app(&mut windows).map_err(|e| fatal(format!("the window failed: {e}")))?;
    match windows.failed {
        Some(e) => Err(fatal(e)),
        None => Ok(()),
    }
}

/// An error with no window to show it in: a message box (gate-view has no console when
/// double-clicked), and the failure for `gate view --wait`'s stderr.
fn fatal(msg: String) -> Failure {
    error_box(&msg);
    Failure::error(msg)
}

#[cfg(windows)]
fn error_box(msg: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
    let w = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
    unsafe { MessageBoxW(std::ptr::null_mut(), w(msg).as_ptr(), w("Gate Viewer").as_ptr(), MB_OK | MB_ICONERROR) };
}

#[cfg(target_os = "macos")]
use crate::mac_open::error_box;

#[cfg(not(any(windows, target_os = "macos")))]
fn error_box(_msg: &str) {}

/// Files macOS asked this process to open since the last call; none elsewhere.
fn take_opened() -> Vec<PathBuf> {
    #[cfg(target_os = "macos")]
    return crate::mac_open::take_opened();
    #[cfg(not(target_os = "macos"))]
    vec![]
}

impl App {
    fn new(content: Content, adapter: AdapterPref, source: Option<(PathBuf, Option<String>)>) -> App {
        let ui = UiState { can_reload: source.is_some(), ..Default::default() };
        App { content, adapter, live: None, orbit: None, input: Input::default(), ui, selected: None, source }
    }

    /// Opens the window; `nth` others are open already (it steps aside from them).
    fn start(&mut self, el: &ActiveEventLoop, nth: usize) -> Result<(), String> {
        #[allow(unused_mut)]
        let mut attrs = Window::default_attributes().with_title(self.content.title.clone()).with_inner_size(winit::dpi::LogicalSize::new(1280.0, 800.0));
        #[cfg(windows)]
        {
            use winit::platform::windows::IconExtWindows;
            // Resource 1 is the icon the build script embeds (viewer/assets/gate-view.ico).
            if let Ok(icon) = winit::window::Icon::from_resource(1, None) {
                attrs = attrs.with_window_icon(Some(icon));
            }
        }
        let window = Arc::new(el.create_window(attrs).map_err(|e| format!("couldn't open the window: {e}"))?);
        if let (1.., Ok(at)) = (nth, window.outer_position()) {
            let step = (28.0 * (nth % 8) as f64 * window.scale_factor()) as i32;
            window.set_outer_position(winit::dpi::PhysicalPosition::new(at.x + step, at.y + step));
        }
        let instance = crate::render::new_instance();
        let surface = instance.create_surface(window.clone()).map_err(|e| format!("couldn't draw into the window: {e}"))?;
        let gpu = request_gpu(&instance, self.adapter, Some(&surface), wgpu::MemoryHints::default())?;
        let caps = surface.get_capabilities(&gpu.adapter);
        let (format, view_format) = pick_surface_format(&caps.formats).ok_or("the GPU offers no format to draw into the window; update the graphics driver")?;
        let size = window.inner_size();
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            color_space: Default::default(),
            width: size.width.max(1),
            height: size.height.max(1),
            desired_maximum_frame_latency: 2,
            present_mode: wgpu::PresentMode::AutoVsync,
            alpha_mode: caps.alpha_modes.first().copied().unwrap_or(wgpu::CompositeAlphaMode::Auto),
            view_formats: if view_format != format { vec![view_format] } else { vec![] },
        };
        surface.configure(&gpu.device, &config);
        let samples = pick_sample_count(&gpu.adapter, view_format);
        let renderer = Renderer::new(&gpu.device, view_format, samples);
        let gs = self.content.scene.as_ref().map(|s| renderer.upload(&gpu.device, s));
        let egui_ctx = egui::Context::default();
        egui_ctx.set_visuals(egui::Visuals::light());
        let max_side = gpu.device.limits().max_texture_dimension_2d as usize;
        let egui_state = egui_winit::State::new(egui_ctx.clone(), egui::ViewportId::ROOT, &window, Some(window.scale_factor() as f32), None, Some(max_side));
        let egui_renderer = egui_wgpu::Renderer::new(&gpu.device, view_format, egui_wgpu::RendererOptions::default());
        let aspect = config.width as f32 / config.height as f32;
        self.orbit = Some(initial_orbit(&self.content, aspect));
        let (msaa, depth) = attachments(&gpu.device, view_format, (config.width, config.height), samples);
        window.request_redraw();
        self.live = Some(Live { window, surface, config, view_format, device: gpu.device, queue: gpu.queue, renderer, gs, msaa, depth, egui_ctx, egui_state, egui_renderer });
        Ok(())
    }

    fn redraw(&mut self) {
        let flying = self.fly();
        let (Some(l), Some(orbit)) = (self.live.as_mut(), self.orbit) else { return };
        if let Some(gs) = l.gs.as_mut() {
            gs.shadows = self.ui.shadows;
        }
        let part = self.selected.and_then(|i| self.content.scene.as_ref()?.draws.get(i));
        self.ui.selected = part.map(|d| d.path.clone());
        let ppp = l.egui_ctx.pixels_per_point();
        self.ui.outline = part.map(|d| outline(d, &orbit, (l.config.width as f32 / ppp, l.config.height as f32 / ppp))).unwrap_or_default();
        let frame = match l.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(f) | wgpu::CurrentSurfaceTexture::Suboptimal(f) => f,
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                l.surface.configure(&l.device, &l.config);
                l.window.request_redraw();
                return;
            }
            _ => return,
        };
        let target = frame.texture.create_view(&wgpu::TextureViewDescriptor { format: Some(l.view_format), ..Default::default() });
        let input = l.egui_state.take_egui_input(&l.window);
        let full = ui(&l.egui_ctx, input, &self.content, &mut self.ui);
        // The bar has nothing to type in: keep the keys flying after a click on it.
        l.egui_ctx.memory_mut(|m| m.stop_text_input());
        let platform = full.platform_output.clone();
        // egui asks for another frame at once (an animation, a hover change): give it one.
        let again = full.viewport_output.get(&egui::ViewportId::ROOT).is_some_and(|v| v.repaint_delay.is_zero());
        let size = (l.config.width, l.config.height);
        let color = l.msaa.as_ref().unwrap_or(&target);
        let t = Targets { color, target: &target, depth: &l.depth, size };
        let enc = record_frame(&l.device, &l.queue, &l.renderer, l.gs.as_ref(), &orbit, &mut l.egui_renderer, &l.egui_ctx, full, &t);
        l.queue.submit([enc.finish()]);
        l.window.pre_present_notify();
        l.queue.present(frame);
        l.egui_state.handle_platform_output(&l.window, platform);
        if again || flying {
            l.window.request_redraw();
        }
        if let Some(a) = self.ui.action.take() {
            self.act(a);
        }
    }

    /// Moves the camera for the keys held since the last frame; whether any is.
    fn fly(&mut self) -> bool {
        let (dir, turn) = fly_input(&self.input.held);
        let Some(o) = self.orbit.as_mut().filter(|_| dir != Vec3::ZERO || turn != 0.0) else {
            self.input.tick = None;
            return false;
        };
        let now = Instant::now();
        let dt = self.input.tick.map_or(1.0 / 60.0, |t| (now - t).as_secs_f32().min(0.1));
        self.input.tick = Some(now);
        let slow = if self.input.mods.shift_key() { 0.25 } else { 1.0 };
        let speed = fly_speed(self.content.scene.as_ref().and_then(|s| s.bounds).as_ref()) * self.ui.speed * slow;
        o.fly(dir * speed * dt);
        o.look(turn * dt * 1.5, 0.0);
        true
    }

    fn aspect(&self) -> f32 {
        self.live.as_ref().map_or(1.0, |l| l.config.width as f32 / l.config.height.max(1) as f32)
    }

    /// The direction through the cursor (or the middle of the picture) and the part there.
    fn under(&self, cursor: bool) -> Option<(Vec3, Option<(usize, f32)>)> {
        let (l, o) = (self.live.as_ref()?, self.orbit?);
        let (w, h) = (f64::from(l.config.width), f64::from(l.config.height));
        let at = if cursor { self.input.cursor } else { (w / 2.0, h / 2.0) };
        let dir = o.ray(((at.0 / w * 2.0 - 1.0) as f32, (1.0 - at.1 / h * 2.0) as f32), self.aspect());
        Some((dir, self.content.scene.as_ref().and_then(|s| pick(&s.draws, o.camera().pos, dir))))
    }

    /// Orbit around, or pan as fast as, what is in the middle of the picture (else the model).
    fn set_pivot(&mut self) {
        let hit = self.under(false).and_then(|(_, h)| h).map(|h| h.1);
        let centre = self.content.scene.as_ref().and_then(|s| s.bounds).map(|b| b.center());
        if let Some(o) = self.orbit.as_mut() {
            let ahead = centre.map(|c| (c - o.camera().pos).dot(o.axes().2)).filter(|d| *d > 1.0);
            o.pivot_at(hit.or(ahead).unwrap_or(o.distance));
        }
    }

    fn act(&mut self, a: Action) {
        let aspect = self.aspect();
        let all = self.content.scene.as_ref().and_then(|s| s.bounds);
        match a {
            Action::Reset => self.orbit = Some(initial_orbit(&self.content, aspect)),
            Action::Face(v) => {
                if let (Some(o), Some(b)) = (self.orbit.as_mut(), all) {
                    o.face(v);
                    o.frame(&b, aspect);
                }
            }
            Action::Focus => {
                let part = self.selected.and_then(|i| Bounds::from_points(self.content.scene.as_ref()?.draws.get(i)?.corners()));
                if let (Some(o), Some(b)) = (self.orbit.as_mut(), part.or(self.content.select).or(all)) {
                    o.frame(&b, aspect);
                }
            }
            Action::Reload => {
                if let Some((file, select)) = &self.source {
                    let had = self.content.scene.is_some();
                    let path = self.ui.selected.take();
                    self.content = load_content(file, select.as_deref());
                    self.selected = path.and_then(|p| self.content.scene.as_ref()?.draws.iter().position(|d| d.path == p));
                    if let Some(l) = self.live.as_mut() {
                        l.gs = self.content.scene.as_ref().map(|s| l.renderer.upload(&l.device, s));
                    }
                    if !had {
                        self.orbit = Some(initial_orbit(&self.content, aspect));
                    }
                }
            }
        }
        self.request_redraw();
    }

    fn request_redraw(&self) {
        if let Some(l) = &self.live {
            l.window.request_redraw();
        }
    }

    /// While looking around, the cursor stays where it is, out of sight.
    fn grab_cursor(&self, on: bool) {
        let Some(l) = &self.live else { return };
        l.window.set_cursor_visible(!on);
        if !on {
            let _ = l.window.set_cursor_grab(CursorGrabMode::None);
        } else if l.window.set_cursor_grab(CursorGrabMode::Locked).is_err() {
            let _ = l.window.set_cursor_grab(CursorGrabMode::Confined);
        }
    }

    fn end_drag(&mut self) {
        if let Some((DragMode::Look, _)) = self.input.drag.take() {
            self.grab_cursor(false);
        }
    }

    fn mouse_button(&mut self, button: MouseButton, down: bool, on_egui: bool) {
        if !down {
            if self.input.drag.is_some_and(|d| d.1 == button) {
                self.end_drag();
            }
            if button == MouseButton::Left && self.input.click.take().is_some() {
                self.selected = self.under(true).and_then(|(_, h)| h).map(|h| h.0);
                self.request_redraw();
            }
            return;
        }
        if on_egui || self.input.drag.is_some() {
            return;
        }
        let mode = match button {
            MouseButton::Right => DragMode::Look,
            MouseButton::Middle => DragMode::Pan,
            MouseButton::Left if self.input.mods.shift_key() => DragMode::Pan,
            MouseButton::Left => DragMode::Orbit,
            _ => return,
        };
        self.input.click = (button == MouseButton::Left).then_some(self.input.cursor);
        self.input.drag = Some((mode, button));
        match mode {
            DragMode::Look => self.grab_cursor(true),
            _ => self.set_pivot(),
        }
    }

    fn cursor_moved(&mut self, p: (f64, f64)) {
        let last = std::mem::replace(&mut self.input.cursor, p);
        if let Some(c) = self.input.click {
            if (p.0 - c.0).hypot(p.1 - c.1) < 4.0 {
                return;
            }
            self.input.click = None;
        }
        let (Some(l), Some(o), Some((mode, _))) = (self.live.as_ref(), self.orbit.as_mut(), self.input.drag) else { return };
        let (dx, dy, height) = ((p.0 - last.0) as f32, (p.1 - last.1) as f32, l.config.height as f32);
        match mode {
            // by raw mouse movement (device_event): the cursor is held still
            DragMode::Look => return,
            DragMode::Orbit => {
                let (a, b) = drag_to_orbit(dx, dy, height);
                o.rotate(a, b);
            }
            DragMode::Pan => {
                let (a, b) = drag_to_pan(dx, dy, height);
                o.pan(a, b);
            }
        }
        l.window.request_redraw();
    }

    /// The wheel moves along the cursor's ray, by a part of the way to what is there.
    fn wheel(&mut self, lines: f32) {
        let Some((dir, hit)) = self.under(true) else { return };
        if let Some(o) = self.orbit.as_mut() {
            let reach = hit.map_or(o.distance, |h| h.1);
            o.target += dir * (reach * (1.0 - wheel_factor(lines.abs()))).max(0.5) * lines.signum();
        }
        self.request_redraw();
    }

    fn key(&mut self, code: KeyCode, down: bool, on_egui: bool) {
        if !down {
            self.input.held.remove(&code);
            return;
        }
        let m = self.input.mods;
        if on_egui || m.control_key() || m.alt_key() || m.super_key() {
            return;
        }
        if code == KeyCode::KeyF {
            self.act(Action::Focus);
        } else {
            self.input.held.insert(code);
            self.request_redraw();
        }
    }

    fn resize(&mut self, w: u32, h: u32) {
        let Some(l) = self.live.as_mut() else { return };
        if w == 0 || h == 0 {
            return;
        }
        l.config.width = w;
        l.config.height = h;
        l.surface.configure(&l.device, &l.config);
        let (msaa, depth) = attachments(&l.device, l.view_format, (w, h), l.renderer.sample_count());
        l.msaa = msaa;
        l.depth = depth;
        l.window.request_redraw();
    }
}

fn attachments(device: &wgpu::Device, format: wgpu::TextureFormat, size: (u32, u32), samples: u32) -> (Option<wgpu::TextureView>, wgpu::TextureView) {
    let msaa = (samples > 1).then(|| texture(device, format, size, samples));
    (msaa, texture(device, DEPTH_FORMAT, size, samples))
}

impl App {
    fn event(&mut self, event: WindowEvent) {
        let Some(l) = self.live.as_mut() else { return };
        let r = l.egui_state.on_window_event(&l.window, &event);
        if r.repaint {
            l.window.request_redraw();
        }
        let on_egui = r.consumed || l.egui_ctx.egui_wants_pointer_input();
        match event {
            WindowEvent::Resized(s) => self.resize(s.width, s.height),
            WindowEvent::RedrawRequested => self.redraw(),
            WindowEvent::ModifiersChanged(m) => self.input.mods = m.state(),
            // Releases that happen elsewhere never arrive.
            WindowEvent::Focused(false) => {
                self.end_drag();
                self.input.held.clear();
                self.input.click = None;
            }
            WindowEvent::MouseInput { state, button, .. } => self.mouse_button(button, state == ElementState::Pressed, on_egui),
            WindowEvent::CursorMoved { position, .. } => self.cursor_moved((position.x, position.y)),
            WindowEvent::MouseWheel { delta, .. } if !on_egui => self.wheel(match delta {
                MouseScrollDelta::LineDelta(_, y) => y,
                MouseScrollDelta::PixelDelta(p) => p.y as f32 / 40.0,
            }),
            WindowEvent::KeyboardInput { event, .. } => {
                if let PhysicalKey::Code(code) = event.physical_key {
                    self.key(code, event.state == ElementState::Pressed, r.consumed);
                }
            }
            _ => {}
        }
    }

    fn mouse_motion(&mut self, delta: (f64, f64)) {
        if let (Some((DragMode::Look, _)), Some(o)) = (self.input.drag, self.orbit.as_mut()) {
            let (a, b) = drag_to_look(delta.0 as f32, delta.1 as f32);
            o.look(a, b);
            self.request_redraw();
        }
    }
}

impl Windows {
    /// A window per file Finder asked for. A file that can't be shown gets an error box and no
    /// window. The "no file to show" window gives way to the first that opens, and is never
    /// shown when the app was started by a double-click.
    fn open_files(&mut self, files: Vec<PathBuf>) {
        if files.is_empty() {
            return;
        }
        let mut opened = vec![];
        for file in files {
            let content = load_content(&file, None);
            match &content.error {
                Some(e) => error_box(e),
                None => opened.push(App::new(content, self.adapter, Some((file, None)))),
            }
        }
        let any = !opened.is_empty();
        self.open.retain(|w| w.source.is_some() || (w.live.is_some() && !any));
        self.open.extend(opened);
    }

    /// Shows the windows that aren't yet; ends the process when none is left.
    fn show(&mut self, el: &ActiveEventLoop) {
        let mut i = 0;
        while i < self.open.len() {
            if self.open[i].live.is_none() {
                if let Err(e) = self.open[i].start(el, i) {
                    self.open.remove(i);
                    if self.open.is_empty() {
                        self.failed = Some(e);
                    } else {
                        error_box(&e);
                    }
                    continue;
                }
            }
            i += 1;
        }
        if self.open.is_empty() {
            el.exit();
        }
    }
}

impl ApplicationHandler for Windows {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        self.open_files(take_opened());
        self.show(el);
    }

    /// `mac_open` woke the loop: Finder opened files.
    fn user_event(&mut self, el: &ActiveEventLoop, _: ()) {
        self.open_files(take_opened());
        self.show(el);
    }

    fn window_event(&mut self, el: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        let Some(i) = self.open.iter().position(|w| w.live.as_ref().is_some_and(|l| l.window.id() == id)) else { return };
        if event == WindowEvent::CloseRequested {
            self.open.remove(i);
            if self.open.is_empty() {
                el.exit();
            }
            return;
        }
        self.open[i].event(event);
    }

    fn device_event(&mut self, _el: &ActiveEventLoop, _id: DeviceId, event: DeviceEvent) {
        if let DeviceEvent::MouseMotion { delta } = event {
            for w in &mut self.open {
                w.mouse_motion(delta);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::load::Kind;
    use crate::mesh::Shape;
    use crate::scene::{Approximation, Counts, Draw};
    use std::collections::BTreeMap;

    fn block(path: &str, pos: [f32; 3], why: Option<Why>) -> Draw {
        Draw {
            path: path.into(),
            class: if why.is_some() { "MeshPart".into() } else { "Part".into() },
            shape: Shape::Block,
            size: [4.0, 4.0, 4.0],
            position: pos,
            rotation: [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]],
            color: [200, 60, 40],
            transparency: 0.0,
            cast_shadow: true,
            approximated: why,
        }
    }

    fn scene() -> Scene {
        let draws = vec![block("M.A", [0.0; 3], None), block("M.Sub.B", [20.0, 0.0, 0.0], Some(Why::MeshAsBox)), block("M.Sub.C", [30.0, 0.0, 0.0], Some(Why::MaterialApprox))];
        let bounds = Bounds::from_points(draws.iter().flat_map(|d| d.corners()));
        Scene {
            kind: Kind::Model,
            approximations: draws.iter().filter_map(|d| d.approximated.map(|why| Approximation { path: d.path.clone(), class: d.class.clone(), why, detail: None })).collect(),
            draws,
            counts: Counts { instances: 5, parts: 3, drawn: 1, approximated: 2, not_drawn: 2 },
            not_drawn_totals: BTreeMap::new(),
            bounds,
            warnings: vec![],
        }
    }

    #[test]
    fn window_bar_text_counts_and_boxes() {
        let s = scene();
        let (summary, approx) = bar_text("harbor.rbxm", &s);
        assert_eq!(summary, "harbor.rbxm   model, 5 instances, 3 parts, 3 drawn");
        assert_eq!(approx.as_deref(), Some("1 part drawn as boxes until meshes are supported; 1 other approximation"));
        let mut exact = s.clone();
        exact.approximations.clear();
        assert_eq!(bar_text("a.rbxm", &exact).1, None);
    }

    #[test]
    fn window_select_frames_the_subtree_and_input_maps_to_orbit() {
        let s = scene();
        let b = select_bounds(&s, "M.Sub").unwrap();
        assert_eq!((b.min[0], b.max[0]), (18.0, 32.0));
        assert!(select_bounds(&s, "M.Nope").unwrap_err().contains("--select M.Nope"));
        assert!(select_bounds(&s, "M.Su").is_err(), "a prefix of a name isn't a path");

        let c = Content { title: String::new(), file_name: "m.rbxm".into(), scene: Some(s.clone()), error: None, select: Some(b), notes: vec![] };
        let o = initial_orbit(&c, 1.5);
        assert!((o.target - b.center()).length() < 1e-3, "frames the selection: {:?}", o.target);
        let all = initial_orbit(&Content { select: None, ..c }, 1.5);
        assert!((all.target - s.bounds.unwrap().center()).length() < 1e-3);
        assert!(all.distance > o.distance);

        // A drag across the full height turns half a circle.
        let (yaw, pitch) = drag_to_orbit(600.0, 0.0, 600.0);
        assert!((yaw - std::f32::consts::PI).abs() < 1e-5 && pitch == 0.0);
        assert_eq!(drag_to_pan(30.0, -60.0, 600.0), (0.05, -0.1));
        assert!(wheel_factor(1.0) < 1.0 && wheel_factor(-1.0) > 1.0 && wheel_factor(0.0) == 1.0);
        assert_eq!(wheel_factor(1000.0), wheel_factor(20.0));

        use KeyCode::*;
        assert_eq!(fly_input(&HashSet::from([KeyW, KeyS, KeyE])), (Vec3::Y, 0.0));
        let (d, turn) = fly_input(&HashSet::from([KeyW, KeyD, ArrowLeft]));
        assert!((d.length() - 1.0).abs() < 1e-5 && d.x > 0.0 && d.z > 0.0 && turn == -1.0);
        assert_eq!(fly_input(&HashSet::from([ArrowUp])).0, Vec3::Z);
        assert_eq!(fly_input(&HashSet::from([KeyR])), (Vec3::ZERO, 0.0));

        // The nearest part along the ray, none behind it; the outline is around it.
        assert_eq!(pick(&s.draws, Vec3::new(50.0, 0.0, 0.0), -Vec3::X), Some((2, 18.0)));
        assert_eq!(pick(&s.draws, Vec3::new(10.0, 0.0, 0.0), -Vec3::X), Some((0, 8.0)));
        assert_eq!(pick(&s.draws, Vec3::new(50.0, 0.0, 0.0), Vec3::X), None);
        let mut o = all;
        o.frame(&Bounds::from_points(s.draws[0].corners()).unwrap(), 1.5);
        let lines = outline(&s.draws[0], &o, (300.0, 200.0));
        assert_eq!(lines.len(), 12);
        assert!(lines.iter().flatten().all(|p| p.0 > 0.0 && p.0 < 300.0 && p.1 > 0.0 && p.1 < 200.0), "{lines:?}");
        o.fly(Vec3::new(0.0, 0.0, o.distance));
        assert!(outline(&s.draws[0], &o, (300.0, 200.0)).iter().flatten().all(|p| p.0.is_finite() && p.1.is_finite()), "from inside it");
    }

    /// Finder's files become windows (nothing is shown here: no window is started).
    #[test]
    fn window_files_from_finder_replace_the_no_file_window() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/world");
        let empty = || App::new(Content { title: String::new(), file_name: String::new(), scene: None, error: Some("No file".into()), select: None, notes: vec![] }, AdapterPref::Auto, None);
        let mut w = Windows { open: vec![empty()], adapter: AdapterPref::Software, failed: None };
        w.open_files(vec![]);
        assert_eq!(w.open.len(), 1, "no file asked for: the window that says how to open one stays");
        w.open_files(vec![dir.join("b1.rbxm"), dir.join("b2.rbxm")]);
        let names = |w: &Windows| w.open.iter().map(|a| a.content.file_name.clone()).collect::<Vec<_>>();
        assert_eq!(names(&w), ["b1.rbxm", "b2.rbxm"]);
        assert!(w.open.iter().all(|a| a.ui.can_reload && a.adapter == AdapterPref::Software));
        w.open_files(vec![dir.join("b1.rbxm")]);
        assert_eq!(names(&w), ["b1.rbxm", "b2.rbxm", "b1.rbxm"], "a later file gets its own window");
    }

    #[test]
    fn window_surface_format_is_srgb() {
        use wgpu::TextureFormat::*;
        assert_eq!(pick_surface_format(&[Bgra8Unorm, Bgra8UnormSrgb]), Some((Bgra8UnormSrgb, Bgra8UnormSrgb)));
        assert_eq!(pick_surface_format(&[Bgra8Unorm, Rgba16Float]), Some((Bgra8Unorm, Bgra8UnormSrgb)));
        assert_eq!(pick_surface_format(&[]), None);
    }

    #[test]
    fn window_load_error_is_content_not_failure() {
        let dir = std::env::temp_dir().join(format!("gate-view-window-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("broken.rbxm");
        std::fs::write(&f, b"<roblox!\x89\xff\x0d\x0a\x1a\x0a\0\0junk").unwrap();
        let c = load_content(&f, None);
        assert!(c.scene.is_none());
        assert!(c.error.as_deref().unwrap().starts_with("Couldn't open"), "{:?}", c.error);
        assert_eq!(c.title, "broken.rbxm - Gate Viewer");
        let c = load_content(&dir.join("missing.rbxm"), None);
        assert!(c.error.is_some());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Renders one whole frame (scene pass + egui pass) offscreen on the software adapter:
    /// RGBA rows, and any wgpu validation errors.
    #[cfg(windows)]
    fn render_test_frame(content: &Content, size: (u32, u32)) -> (Vec<u8>, Vec<String>) {
        let fmt = wgpu::TextureFormat::Rgba8UnormSrgb;
        let gpu = request_gpu(&crate::render::new_instance(), AdapterPref::Software, None, wgpu::MemoryHints::MemoryUsage).unwrap();
        assert!(gpu.info.software);
        let errors = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let e2 = errors.clone();
        gpu.device.on_uncaptured_error(Arc::new(move |e| e2.lock().unwrap().push(e.to_string())));
        let samples = pick_sample_count(&gpu.adapter, fmt);
        let renderer = Renderer::new(&gpu.device, fmt, samples);
        let gs = content.scene.as_ref().map(|s| renderer.upload(&gpu.device, s));
        let orbit = initial_orbit(content, size.0 as f32 / size.1 as f32);
        let ctx = egui::Context::default();
        ctx.set_visuals(egui::Visuals::light());
        let mut er = egui_wgpu::Renderer::new(&gpu.device, fmt, egui_wgpu::RendererOptions::default());
        let input = || egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(size.0 as f32, size.1 as f32))), ..Default::default() };
        let out = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: fmt,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let target = out.create_view(&Default::default());
        let (msaa, depth) = attachments(&gpu.device, fmt, size, samples);
        let t = Targets { color: msaa.as_ref().unwrap_or(&target), target: &target, depth: &depth, size };
        let mut st = UiState::default();
        // Two frames, as the window does: egui sizes its panels from the frame before.
        let full = ui(&ctx, input(), content, &mut st);
        let first = record_frame(&gpu.device, &gpu.queue, &renderer, gs.as_ref(), &orbit, &mut er, &ctx, full, &t);
        gpu.queue.submit([first.finish()]);
        let full = ui(&ctx, input(), content, &mut st);
        let mut enc = record_frame(&gpu.device, &gpu.queue, &renderer, gs.as_ref(), &orbit, &mut er, &ctx, full, &t);
        let padded = (size.0 * 4).div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT) * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let buf = gpu.device.create_buffer(&wgpu::BufferDescriptor { label: None, size: (padded * size.1) as u64, usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ, mapped_at_creation: false });
        enc.copy_texture_to_buffer(
            out.as_image_copy(),
            wgpu::TexelCopyBufferInfo { buffer: &buf, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(padded), rows_per_image: None } },
            wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
        );
        gpu.queue.submit([enc.finish()]);
        let slice = buf.slice(..);
        slice.map_async(wgpu::MapMode::Read, |_| {});
        gpu.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        let data = slice.get_mapped_range().unwrap();
        let mut px = vec![];
        for r in data.chunks(padded as usize).take(size.1 as usize) {
            px.extend_from_slice(&r[..(size.0 * 4) as usize]);
        }
        let errs = errors.lock().unwrap().clone();
        (px, errs)
    }

    /// The whole frame offscreen on the software adapter: no validation error, the bar (and
    /// its text) drawn over the top, the part in the middle; a load error draws its message.
    #[cfg(windows)]
    #[test]
    fn window_frame_renders_offscreen_on_software_adapter() {
        let mut s = scene();
        s.draws.truncate(1);
        s.bounds = Bounds::from_points(s.draws[0].corners());
        let content = Content { title: String::new(), file_name: "m.rbxm".into(), scene: Some(s), error: None, select: None, notes: vec![] };
        let size = (400u32, 300u32);
        let (data, errors) = render_test_frame(&content, size);
        assert_eq!(errors, Vec::<String>::new());
        let px = |x: u32, y: u32| -> [u8; 3] {
            let i = ((y * size.0 + x) * 4) as usize;
            [data[i], data[i + 1], data[i + 2]]
        };
        let bg = crate::render::BACKGROUND_SRGB;
        let near = |a: [u8; 3], b: [u8; 3]| a.iter().zip(b).all(|(x, y)| x.abs_diff(y) <= 3);
        // Bottom corner: background. Centre (below the bar): the part, not background.
        assert!(near(px(2, size.1 - 2), bg), "bottom-left {:?}", px(2, size.1 - 2));
        assert!(!near(px(size.0 / 2, size.1 * 2 / 3), bg), "the part isn't drawn: {:?}", px(size.0 / 2, size.1 * 2 / 3));
        // Top row: egui's panel fill, not the background.
        assert!(!near(px(size.0 - 3, 2), bg), "the bar isn't drawn: {:?}", px(size.0 - 3, 2));
        // And its text: dark pixels in the bar's first rows (no fonts = blank labels).
        let dark = |data: &[u8], w: u32, rows: std::ops::Range<u32>| rows.flat_map(|y| (0..w).map(move |x| (x, y))).filter(|(x, y)| data[((y * w + x) * 4) as usize..][..3].iter().all(|c| *c < 90)).count();
        assert!(dark(&data, size.0, 0..20) > 10, "no text in the bar");

        // A file that didn't open: background plus the error text in the middle.
        let err = Content { title: String::new(), file_name: "bad.rbxm".into(), scene: None, error: Some("Couldn't open bad.rbxm: not a Roblox file".into()), select: None, notes: vec![] };
        let (data, errors) = render_test_frame(&err, size);
        assert_eq!(errors, Vec::<String>::new());
        let reddish = (size.1 / 3..size.1 * 2 / 3).flat_map(|y| (0..size.0).map(move |x| (x, y))).filter(|(x, y)| {
            let i = ((y * size.0 + x) * 4) as usize;
            data[i] > 100 && data[i + 1] < 80 && data[i + 2] < 80
        });
        assert!(reddish.count() > 10, "no error text in the middle");
    }
}

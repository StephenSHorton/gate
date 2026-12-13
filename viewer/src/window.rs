//! The viewer window (phase 1a; design sections 1 and 4.5): winit + egui over the core
//! [`Renderer`], read-only.
//!
//! - Opens on the file, frames everything from `iso` (or the `--select` instance). Studio's
//!   camera: right drag looks around, WASD and Q/E fly (Shift: slower), arrows move and turn,
//!   middle drag pans, the wheel moves toward the cursor, a click selects a part, `F` goes to it
//!   (else frames everything). Left drag orbits what is in the middle of the picture.
//! - A top bar: buttons (reset, named views, focus, reload, shadows, speed, the side panels),
//!   file name, kind, counts, how many parts are drawn as boxes (a click lists them),
//!   warnings. A file that doesn't load still opens the window,
//!   with the error in it (a double-clicked gate-view has no console). Only "no GPU at all"
//!   falls back to a message box.
//! - Side panels ([`crate::explorer`]): the instance tree, and the selection's properties. The
//!   picture goes on under them; framing keeps to the part between them.
//!
//! On a Mac, files double-clicked in Finder arrive while the app runs (`mac_open.rs`), so
//! one process can hold several windows ([`Windows`]): each [`App`] is one, with its own file,
//! camera and GPU device. The process ends with its last window.
//!
//! Meshes and images ([`crate::stock`]): the window opens at once with boxes in their place, a
//! thread reads and fetches them, and each better scene takes the place of the one before
//! ([`App::swap`]), with the camera and the selection where they were. Nobody signed in, or no
//! network: the boxes stay, and the bar counts them.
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
use std::time::{Duration, Instant};

use glam::{Mat4, Vec3, Vec4Swizzles};

use winit::application::ApplicationHandler;
use winit::event::{DeviceEvent, DeviceId, ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{KeyCode, PhysicalKey};
use winit::window::{CursorGrabMode, Window, WindowId};

use crate::camera::{frame_centred, Orbit, View, DEFAULT_FOV};
use crate::cli::{Args, Assets, Failure, Mode, EXIT_ERROR, EXIT_OK};
use crate::explorer::{self, Explorer, Objects};
use crate::render::{background, pick_sample_count, request_gpu, AdapterPref, GpuScene, Renderer, DEPTH_FORMAT};
use crate::scene::{Bounds, Draw, Scene, SceneOptions, SceneRefs, Why};
use crate::stock::Loader;

/// `gate-view <file> [--select <path>] [--wait]`. Returns when the window closes.
pub fn run(args: &Args) -> Result<serde_json::Value, Failure> {
    let Mode::Window { file, select, .. } = &args.mode else { unreachable!("window::run takes the window mode") };
    let mut content = load_content_run(file, select.as_deref(), args.run.as_deref().map(|p| (p, 0)));
    // Reads the registry only (never in tests: they call load_content).
    if let Some(w) = crate::assoc::stale_warning() {
        content.notes.push(w);
    }
    open(content, args.adapter, args.assets, Some((file.clone(), select.clone()))).map(|_| serde_json::json!({}))
}

/// gate-view started with no arguments: a window that says how to open a file. On a Mac that is
/// also how a double-clicked file starts it; then the file's window opens instead.
pub fn run_without_file() -> i32 {
    let c = Content {
        title: "Gate Viewer".into(),
        file_name: String::new(),
        scene: None,
        objects: None,
        error: Some("No file to show. Open a .rbxm or .rbxmx: run `gate view --register` once, then double-click the file; or `gate view <file>`.".into()),
        select: None,
        notes: vec![],
        ran: None,
    };
    match open(c, AdapterPref::Auto, Assets::Fetch, None) {
        Ok(()) => EXIT_OK,
        Err(_) => EXIT_ERROR,
    }
}

/// What the window shows.
#[derive(Debug)]
pub struct Content {
    pub title: String,
    pub file_name: String,
    pub scene: Option<Scene>,
    /// The file's instances, for the side panels.
    pub objects: Option<Objects>,
    /// The file couldn't be shown: said in the window.
    pub error: Option<String>,
    /// `--select`'s bounds, framed on load and by `F`.
    pub select: Option<Bounds>,
    /// Warnings for the bar (`--select` matched nothing, a stale association, ...).
    pub notes: Vec<String>,
    /// How the last run of code went (`--run`, the Run button): the line, and whether it ran.
    pub ran: Option<(String, bool)>,
}

/// Loads `file` into what the window shows; errors become content, never a failure.
pub fn load_content(file: &Path, select: Option<&str>) -> Content {
    load_content_run(file, select, None)
}

/// [`load_content`], after running the code at `run` (a path, and which of the instances
/// with that path) in a sandbox. Nothing is written back to the file.
pub fn load_content_run(file: &Path, select: Option<&str>, run: Option<(&str, usize)>) -> Content {
    let own_name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| file.display().to_string());
    let file_name = if file.is_dir() { crate::world::title(file) } else { own_name };
    let mut c = Content { title: format!("{file_name} - Gate Viewer"), file_name, scene: None, objects: None, error: None, select: None, notes: vec![], ran: None };
    let read = match run {
        Some((path, nth)) => crate::run::run_path(file, path, nth).map(|(l, ran)| {
            c.ran = Some((ran.line(), ran.ok));
            c.notes.extend(ran.notes.iter().take(20).cloned());
            l
        }),
        None => crate::load::load_path(file),
    };
    match read {
        Ok(loaded) => {
            let (scene, refs) = crate::scene::scene_with_refs(&loaded, &SceneOptions::default());
            c.objects = Some(Objects::new(loaded, &refs));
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
        crate::load::Kind::World => "world folder",
    };
    let summary = format!("{file_name}   {kind}, {} instances, {} parts, {} drawn", c.instances, c.parts, c.drawn + c.approximated);
    let boxes = scene.approximations.iter().filter(|a| matches!(a.why, Why::MeshAsBox | Why::UnionAsBox)).count();
    let images = scene.approximations.iter().filter(|a| matches!(a.why, Why::TextureMissing | Why::DecalMissing)).count();
    let other = scene.approximations.len() - boxes - images;
    let mut parts = vec![];
    if boxes > 0 {
        parts.push(format!("{boxes} part{}", if boxes == 1 { " drawn as a box" } else { "s drawn as boxes" }));
    }
    if images > 0 {
        parts.push(format!("{images} part{} without an image", if images == 1 { "" } else { "s" }));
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

/// The nearest part a ray from `from` (unit `dir`) meets, by its triangles: (index, distance).
pub fn pick(draws: &[Draw], from: Vec3, dir: Vec3) -> Option<(usize, f32)> {
    let hit = |d: &Draw| {
        // A mesh child can flatten a part to nothing on an axis, which has no inverse.
        let s = Vec3::from(d.scale);
        let scale = Vec3::select(s.abs().cmplt(Vec3::splat(1e-6)), Vec3::splat(1e-6), s);
        let m = (Mat4::from_translation(d.position.into()) * Mat4::from_mat3(d.rotation_mat3()) * Mat4::from_scale(scale)).inverse();
        d.mesh.hit_side(m.transform_point3(from), m.transform_vector3(dir), scale.x.signum() * scale.y.signum() * scale.z.signum())
    };
    draws.iter().enumerate().filter_map(|(i, d)| hit(d).map(|t| (i, t))).min_by(|a, b| a.1.total_cmp(&b.1))
}

/// The edges of a box on a picture of `size`, cut off at the camera.
pub fn outline(corners: [Vec3; 8], orbit: &Orbit, size: (f32, f32)) -> Vec<[(f32, f32); 2]> {
    let aspect = size.0 / size.1.max(1.0);
    let cam = orbit.camera();
    let vp = cam.projection(aspect, 0.05, 1.0e5) * cam.view();
    let c = corners.map(|p| vp * p.extend(1.0));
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
    /// Runs the selected ProceduralModel, Script or ModuleScript.
    Run,
}

/// The window's own state that the bar shows and changes.
#[derive(Debug, Clone)]
pub struct UiState {
    /// The speed slider: times [`fly_speed`].
    pub speed: f32,
    pub shadows: bool,
    /// The tree and the selection.
    pub explorer: Explorer,
    pub show_explorer: bool,
    pub show_properties: bool,
    pub show_approximations: bool,
    /// How wide the side panels are, in points: left, right.
    pub sides: [f32; 2],
    /// The selection's outline, in egui points.
    pub outline: Vec<[(f32, f32); 2]>,
    /// Whether there is a file to reload.
    pub can_reload: bool,
    /// Whether the selection is code that can be run, and whether a run is going.
    pub can_run: bool,
    pub running: bool,
    pub action: Option<Action>,
}

impl Default for UiState {
    fn default() -> UiState {
        UiState {
            speed: 1.0,
            shadows: true,
            explorer: Explorer::default(),
            show_explorer: true,
            show_properties: true,
            show_approximations: false,
            sides: SIDES,
            outline: vec![],
            can_reload: false,
            can_run: false,
            running: false,
            action: None,
        }
    }
}

impl UiState {
    /// The aspect ratio to frame things in, in a window of this many points: what fits it
    /// around the picture's middle is clear of the side panels.
    pub fn clear_aspect(&self, width: f32, height: f32) -> f32 {
        let side = |on: bool, w: f32| if on { w.min(width * MAX_SIDE) } else { 0.0 };
        let covered = side(self.show_explorer, self.sides[0]).max(side(self.show_properties, self.sides[1]));
        (width - 2.0 * covered) / height.max(1.0)
    }
}

/// How wide the side panels open, in points, and the most of the window one takes.
const SIDES: [f32; 2] = [270.0, 300.0];
const MAX_SIDE: f32 = 0.35;

/// egui's look and manners here: light, a still text cursor (frames are drawn only when
/// something changes), labels that a drag doesn't select.
fn style(ctx: &egui::Context) {
    ctx.set_visuals(egui::Visuals::light());
    ctx.all_styles_mut(|s| {
        s.visuals.text_cursor.blink = false;
        s.interaction.selectable_labels = false;
    });
}

/// Only a text field keeps the keyboard, so the keys fly after a click on anything else; while
/// one has it, nothing flies.
fn share_keys(ctx: &egui::Context, held: &mut HashSet<KeyCode>) {
    if ctx.text_edit_focused() {
        held.clear();
    } else {
        ctx.memory_mut(|m| m.stop_text_input());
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
        if st.running {
            ui.add_enabled(false, egui::Button::new("Running..."));
        } else if st.can_reload && st.can_run && ui.button("Run").on_hover_text("Run the selected code in a sandbox and show what it makes. The file isn't changed").clicked() {
            st.action = Some(Action::Run);
        }
        if has_scene {
            ui.checkbox(&mut st.shadows, "Shadows");
            ui.label("Speed");
            ui.add(egui::Slider::new(&mut st.speed, 0.1..=10.0).logarithmic(true).show_value(false)).on_hover_text("How fast the keys fly");
            ui.toggle_value(&mut st.show_explorer, "Explorer");
            ui.toggle_value(&mut st.show_properties, "Properties");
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
    let bounds = content.select.or(content.scene.as_ref().and_then(Scene::framed));
    Orbit::from_camera(&frame_centred(View::Iso, bounds.as_ref(), aspect, DEFAULT_FOV))
}

/// The egui part of a frame: the top bar, the side panels and, for a file that didn't open,
/// the error.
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
                        if ui.link(a).clicked() {
                            st.show_approximations = !st.show_approximations;
                        }
                    }
                    if let Some(d) = st.explorer.details().filter(|_| !st.show_properties) {
                        ui.label(format!("Selected: {}", d.path));
                    }
                }
                None => {
                    ui.label(egui::RichText::new(if content.file_name.is_empty() { "Gate Viewer".to_string() } else { content.file_name.clone() }).strong());
                }
            }
            if let Some((line, ok)) = &content.ran {
                let colour = if *ok { egui::Color32::from_rgb(40, 110, 40) } else { egui::Color32::from_rgb(170, 40, 30) };
                ui.label(egui::RichText::new(line).color(colour));
            }
            for n in content.notes.iter().take(5) {
                ui.label(egui::RichText::new(n).color(egui::Color32::from_rgb(150, 90, 0)));
            }
            if content.notes.len() > 5 {
                ui.label(format!("and {} more warnings (gate view <file> --info --json lists them)", content.notes.len() - 5));
            }
        });
        if let (Some(o), Some(scene)) = (&content.objects, &content.scene) {
            let most = ui.ctx().content_rect().width() * MAX_SIDE;
            let side = |p: egui::Panel, size: f32| p.default_size(size.min(most)).min_size(120f32.min(most)).max_size(most);
            let ex = &mut st.explorer;
            if st.show_explorer {
                st.sides[0] = side(egui::Panel::left("explorer"), SIDES[0]).show(ui, |ui| explorer::tree(ui, o, scene, ex)).response.rect.width();
            }
            if st.show_properties {
                st.sides[1] = side(egui::Panel::right("properties"), SIDES[1]).show(ui, |ui| explorer::properties(ui, o, scene, ex)).response.rect.width();
            }
            if st.show_approximations && !scene.approximations.is_empty() {
                explorer::approximations(ui.ctx(), o, scene, ex, &mut st.show_approximations);
            }
        }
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
    /// `--assets`, and how a loader wakes the window; None until it opens, so never in a test.
    assets: Option<(Assets, EventLoopProxy<()>)>,
    /// Brings scenes with more of their assets.
    loader: Option<Loader>,
    live: Option<Live>,
    orbit: Option<Orbit>,
    input: Input,
    ui: UiState,
    /// The file and `--select`, to reload.
    source: Option<(PathBuf, Option<String>)>,
    /// A run of code on its own thread: what it shows when done.
    running: Option<std::sync::mpsc::Receiver<Content>>,
}

/// Every open window of this process: one, and on a Mac one more per file Finder opens.
struct Windows {
    open: Vec<App>,
    adapter: AdapterPref,
    assets: Assets,
    /// Wakes the loop from a loader's thread; None in tests.
    proxy: Option<EventLoopProxy<()>>,
    /// The first window couldn't start: the process's error.
    failed: Option<String>,
}

fn open(content: Content, adapter: AdapterPref, assets: Assets, source: Option<(PathBuf, Option<String>)>) -> Result<(), Failure> {
    let event_loop = EventLoop::new().map_err(|e| fatal(format!("couldn't start the window: {e}")))?;
    event_loop.set_control_flow(ControlFlow::Wait);
    #[allow(unused_mut)]
    let mut content = content;
    #[cfg(target_os = "macos")]
    if let Err(e) = crate::mac_open::install(&event_loop) {
        content.notes.push(format!("files double-clicked in Finder won't open here ({e}); use gate view <file>"));
    }
    let proxy = Some(event_loop.create_proxy());
    let mut windows = Windows { open: vec![App::new(content, adapter, source)], adapter, assets, proxy, failed: None };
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
        let mut ui = UiState { can_reload: source.is_some(), ..Default::default() };
        if let (Some(o), Some(scene)) = (&content.objects, &content.scene) {
            ui.explorer = Explorer::new(o);
            let select = source.as_ref().and_then(|s| s.1.as_deref());
            ui.explorer.go_to(o, scene, select.and_then(|p| o.find(p)));
        }
        let mut a = App { content, adapter, assets: None, loader: None, live: None, orbit: None, input: Input::default(), ui, source, running: None };
        a.runnable();
        a
    }

    /// Starts reading and fetching the file's assets, instead of any such work before.
    fn load_assets(&mut self) {
        self.loader = match (&self.assets, &self.content.objects, &self.content.scene) {
            (Some((assets, proxy)), Some(o), Some(s)) if *assets != Assets::Off => {
                let proxy = proxy.clone();
                Some(Loader::start(o.dom.clone(), s.kind, *assets, move || {
                    let _ = proxy.send_event(());
                }))
            }
            _ => None,
        };
    }

    /// Whether the selection is code the Run button runs: (path, which of that path).
    fn selected_code(&self) -> Option<(String, usize)> {
        let o = self.content.objects.as_ref()?;
        let r = self.ui.explorer.selected_ref(o)?;
        let class = o.dom.get_by_ref(r)?.class;
        if !crate::run::runnable(&class) {
            return None;
        }
        let path = crate::run::path_of(&o.dom, r);
        let nth = crate::run::find_path(&o.dom, &path).iter().position(|x| *x == r)?;
        Some((path, nth))
    }

    /// Runs every frame: the class alone (the path is worked out when Run is pressed).
    fn runnable(&mut self) {
        let class = || {
            let o = self.content.objects.as_ref()?;
            Some(o.dom.get_by_ref(self.ui.explorer.selected_ref(o)?)?.class)
        };
        self.ui.can_run = class().is_some_and(|c| crate::run::runnable(&c));
        self.ui.running = self.running.is_some();
    }

    /// Takes in what the file shows now (read again, or after a run): the camera, open rows
    /// and selection stay where they can.
    fn take(&mut self, content: Content) {
        let aspect = self.clear_aspect();
        let had = self.content.scene.is_some();
        let before = std::mem::take(&mut self.ui.explorer);
        let kept = self.content.objects.take().map(|o| before.keep(&o));
        self.content = content;
        if let (Some(o), Some(scene)) = (&self.content.objects, &self.content.scene) {
            self.ui.explorer = kept.map_or_else(|| Explorer::new(o), |k| Explorer::reloaded(k, o, scene));
        }
        self.load_assets();
        // A moment for what is on this computer, so nothing turns to boxes and back.
        if let Some((scene, refs)) = self.loader.as_ref().and_then(|l| l.first(Duration::from_millis(300))) {
            self.swap(scene, &refs);
        } else if let Some(l) = self.live.as_mut() {
            l.gs = self.content.scene.as_ref().map(|s| l.renderer.upload(&l.device, &l.queue, s));
        }
        if !had {
            self.orbit = Some(initial_orbit(&self.content, aspect));
        }
        self.runnable();
    }

    /// Takes a finished run in.
    fn poll_run(&mut self) -> bool {
        let Some(got) = self.running.as_ref().map(|r| r.try_recv()) else { return false };
        match got {
            Ok(content) => {
                self.running = None;
                self.take(content);
                true
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => false,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.running = None;
                self.content.ran = Some(("The run stopped without an answer. Shown as saved".into(), false));
                self.runnable();
                true
            }
        }
    }

    /// Shows the newest scene the loader has, if any.
    fn poll(&mut self) {
        if self.poll_run() {
            self.request_redraw();
        }
        if let Some((scene, refs)) = self.loader.as_ref().and_then(Loader::newest) {
            self.swap(scene, &refs);
        }
    }

    /// Takes another scene of the same file: the camera, the tree and the selection stay.
    fn swap(&mut self, mut scene: Scene, refs: &SceneRefs) {
        let (Some(o), Some(old)) = (&mut self.content.objects, &self.content.scene) else { return };
        scene.warnings = old.warnings.clone();
        o.drawn_by(refs);
        self.ui.explorer.redrawn(o, &scene);
        if self.content.select.is_some() {
            let path = self.source.as_ref().and_then(|s| s.1.as_deref());
            self.content.select = path.and_then(|p| select_bounds(&scene, p).ok()).or(self.content.select);
        }
        if let Some(l) = self.live.as_mut() {
            l.gs = Some(l.renderer.upload(&l.device, &l.queue, &scene));
        }
        self.content.scene = Some(scene);
        self.request_redraw();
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
        // What was on this computer may be ready by now: no boxes to flash then.
        self.poll();
        let gs = self.content.scene.as_ref().map(|s| renderer.upload(&gpu.device, &gpu.queue, s));
        // After the first picture's own: it isn't held up by them.
        renderer.warm_up();
        let egui_ctx = egui::Context::default();
        style(&egui_ctx);
        let max_side = gpu.device.limits().max_texture_dimension_2d as usize;
        let egui_state = egui_winit::State::new(egui_ctx.clone(), egui::ViewportId::ROOT, &window, Some(window.scale_factor() as f32), None, Some(max_side));
        let egui_renderer = egui_wgpu::Renderer::new(&gpu.device, view_format, egui_wgpu::RendererOptions::default());
        let scale = window.scale_factor() as f32;
        self.orbit = Some(initial_orbit(&self.content, self.ui.clear_aspect(config.width as f32 / scale, config.height as f32 / scale)));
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
        let ppp = l.egui_ctx.pixels_per_point();
        self.ui.outline = self.ui.explorer.corners().map(|c| outline(c, &orbit, (l.config.width as f32 / ppp, l.config.height as f32 / ppp))).unwrap_or_default();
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
        share_keys(&l.egui_ctx, &mut self.input.held);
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
        // The Run button follows the selection.
        let could = self.ui.can_run;
        self.runnable();
        if could != self.ui.can_run {
            self.request_redraw();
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
        let speed = fly_speed(self.content.scene.as_ref().and_then(Scene::framed).as_ref()) * self.ui.speed * slow;
        o.fly(dir * speed * dt);
        o.look(turn * dt * 1.5, 0.0);
        true
    }

    fn aspect(&self) -> f32 {
        self.live.as_ref().map_or(1.0, |l| l.config.width as f32 / l.config.height.max(1) as f32)
    }

    /// What to frame in: the part of the window between the side panels.
    fn clear_aspect(&self) -> f32 {
        self.live.as_ref().map_or(1.0, |l| {
            let ppp = l.egui_ctx.pixels_per_point();
            self.ui.clear_aspect(l.config.width as f32 / ppp, l.config.height as f32 / ppp)
        })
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
        let centre = self.content.scene.as_ref().and_then(Scene::framed).map(|b| b.center());
        if let Some(o) = self.orbit.as_mut() {
            let ahead = centre.map(|c| (c - o.camera().pos).dot(o.axes().2)).filter(|d| *d > 1.0);
            o.pivot_at(hit.or(ahead).unwrap_or(o.distance));
        }
    }

    fn act(&mut self, a: Action) {
        let aspect = self.clear_aspect();
        let all = self.content.scene.as_ref().and_then(Scene::framed);
        match a {
            Action::Reset => self.orbit = Some(initial_orbit(&self.content, aspect)),
            Action::Face(v) => {
                if let (Some(o), Some(b)) = (self.orbit.as_mut(), all) {
                    o.face(v);
                    o.frame(&b, aspect);
                }
            }
            Action::Focus => {
                let selected = self.ui.explorer.corners().and_then(Bounds::from_points);
                if let (Some(o), Some(b)) = (self.orbit.as_mut(), selected.or(self.content.select).or(all)) {
                    o.frame(&b, aspect);
                }
            }
            Action::Reload => {
                if let Some((file, select)) = &self.source {
                    let c = load_content(file, select.as_deref());
                    self.take(c);
                }
            }
            Action::Run => {
                if let (Some((file, select)), Some((path, nth)), None) = (self.source.clone(), self.selected_code(), &self.running) {
                    // The file is read again and run on its own thread; the window stays live.
                    let (send, got) = std::sync::mpsc::channel();
                    let wake = self.assets.as_ref().map(|a| a.1.clone());
                    let started = std::thread::Builder::new().name("gate-view run".into()).spawn(move || {
                        let _ = send.send(load_content_run(&file, select.as_deref(), Some((&path, nth))));
                        if let Some(w) = wake {
                            let _ = w.send_event(());
                        }
                    });
                    if started.is_ok() {
                        self.running = Some(got);
                    }
                    self.runnable();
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
                let hit = self.under(true).and_then(|(_, h)| h).map(|h| h.0);
                if let (Some(o), Some(scene)) = (&self.content.objects, &self.content.scene) {
                    self.ui.explorer.go_to(o, scene, hit.and_then(|i| o.of_draw(i)));
                }
                self.request_redraw();
            }
            return;
        }
        if on_egui || self.input.drag.is_some() {
            return;
        }
        // Back to flying, when a text field had the keys.
        if let Some(l) = &self.live {
            l.egui_ctx.memory_mut(|m| m.stop_text_input());
            l.window.request_redraw();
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
                self.open[i].assets = self.proxy.clone().map(|p| (self.assets, p));
                self.open[i].load_assets();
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

    /// `mac_open` woke the loop (Finder opened files), or a loader did.
    fn user_event(&mut self, el: &ActiveEventLoop, _: ()) {
        self.open.iter_mut().for_each(App::poll);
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

    /// The process ends after this (on a Mac without returning from the loop): never in the
    /// middle of renewing gate's sign-in.
    fn exiting(&mut self, _el: &ActiveEventLoop) {
        self.open.clear();
        std::mem::forget(crate::fetch::settle());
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
    use crate::explorer::tests::{opened, part};
    use crate::load::Kind;
    use crate::mesh::{unit, Shape};
    use crate::scene::{Approximation, Counts, Draw};
    use std::collections::BTreeMap;

    fn block(path: &str, pos: [f32; 3], why: Option<Why>) -> Draw {
        Draw {
            path: path.into(),
            class: if why.is_some() { "MeshPart".into() } else { "Part".into() },
            shape: Shape::Block,
            mesh: unit(Shape::Block),
            scale: [4.0, 4.0, 4.0],
            position: pos,
            rotation: [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]],
            color: [200, 60, 40],
            vertex_colors: false,
            material: 0,
            surface: None,
            skin: None,
            faces: vec![],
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
            approximations: draws.iter().filter_map(|d| d.approximated.map(|why| Approximation { path: d.path.clone(), class: d.class.clone(), why, detail: None, asset: None, reason: None })).collect(),
            draws,
            counts: Counts { instances: 5, parts: 3, drawn: 1, approximated: 2, not_drawn: 2 },
            not_drawn_totals: BTreeMap::new(),
            assets: Default::default(),
            bounds,
            warnings: vec![],
            parts: None,
            terrain: vec![],
            ..Default::default()
        }
    }

    /// A better scene takes the place of the first: what the person set stays.
    #[test]
    fn window_swaps_in_a_scene_with_assets() {
        use crate::assets::{Library, Missing};
        let dir = std::env::temp_dir().join(format!("gate-view-swap-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("m.rbxm");
        let dom = crate::stock::tests::model();
        let mut bytes = vec![];
        rbx_binary::to_writer(&mut bytes, &dom, dom.root().children()).unwrap();
        std::fs::write(&file, bytes).unwrap();
        let mut a = App::new(load_content(&file, Some("M.B")), AdapterPref::Software, Some((file.clone(), Some("M.B".into()))));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(a.loader.is_none(), "nothing is loaded before the window opens");
        let bar = |a: &App| bar_text("m.rbxm", a.content.scene.as_ref().unwrap()).1;
        assert_eq!(bar(&a).as_deref(), Some("2 parts drawn as boxes; 1 part without an image"));
        a.content.scene.as_mut().unwrap().warnings.push("from the decoder".into());
        a.orbit = Some(Orbit { distance: 77.0, ..initial_orbit(&a.content, 1.0) });
        let (before, orbit) = (a.ui.explorer.corners(), a.orbit);
        assert!(before.is_some());

        let library = Arc::new(Library::by_hand());
        let opts = SceneOptions { library: library.clone(), ..Default::default() };
        let dom = a.content.objects.as_ref().unwrap().dom.clone();
        let again = |a: &mut App| {
            let (scene, refs) = crate::scene::scene_of_dom(&dom, Kind::Model, &opts);
            a.swap(scene, &refs);
        };
        again(&mut a);
        // Only B's mesh, which is 3 long, off its middle; then the rest but for one image.
        let tall = crate::mesh::TriMesh::new(unit(Shape::Block).vertices.iter().map(|v| crate::mesh::Vertex { pos: [v.pos[0], v.pos[1] * 3.0 + 1.0, v.pos[2]], ..*v }).collect(), unit(Shape::Block).indices.clone());
        library.put(2, Ok(crate::filemesh::files::v2(&tall)));
        again(&mut a);
        assert_eq!(bar(&a).as_deref(), Some("1 part drawn as a box; 2 parts without an image"));
        assert_ne!(a.ui.explorer.corners(), before, "the outline is the mesh's now");
        assert_eq!((a.orbit, a.ui.explorer.details().map(|d| d.path.clone())), (orbit, Some("M.B".into())));
        assert_eq!(a.content.scene.as_ref().unwrap().warnings, ["from the decoder"]);
        assert_eq!(a.content.select.map(|b| b.max), a.content.scene.as_ref().unwrap().bounds_under("M.B").map(|b| b.max));
        library.put(1, Ok(crate::filemesh::files::v2(&tall)));
        library.put(3, Ok(crate::picture::tests::four_corners(8)));
        library.put(4, Err(Missing::NoAccess));
        again(&mut a);
        assert_eq!(bar(&a).as_deref(), Some("1 part without an image"));
        let o = a.content.objects.as_ref().unwrap();
        assert_eq!(o.of_draw(2), Some(3), "the approximation and the draws still name their instances");
        library.put(4, Ok(crate::picture::tests::four_corners(8)));
        again(&mut a);
        assert_eq!(bar(&a), None);
    }

    #[test]
    fn window_bar_text_counts_and_boxes() {
        let s = scene();
        let (summary, approx) = bar_text("harbor.rbxm", &s);
        assert_eq!(summary, "harbor.rbxm   model, 5 instances, 3 parts, 3 drawn");
        assert_eq!(approx.as_deref(), Some("1 part drawn as a box; 1 other approximation"));
        let mut exact = s.clone();
        exact.approximations.clear();
        assert_eq!(bar_text("a.rbxm", &exact).1, None);
        let mut two = s.clone();
        two.approximations = vec![s.approximations[0].clone(); 2];
        assert_eq!(bar_text("a.rbxm", &two).1.as_deref(), Some("2 parts drawn as boxes"));
    }

    #[test]
    fn window_select_frames_the_subtree_and_input_maps_to_orbit() {
        let s = scene();
        let b = select_bounds(&s, "M.Sub").unwrap();
        assert_eq!((b.min[0], b.max[0]), (18.0, 32.0));
        assert!(select_bounds(&s, "M.Nope").unwrap_err().contains("--select M.Nope"));
        assert!(select_bounds(&s, "M.Su").is_err(), "a prefix of a name isn't a path");

        let c = Content { title: String::new(), file_name: "m.rbxm".into(), scene: Some(s.clone()), objects: None, error: None, select: Some(b), notes: vec![], ran: None };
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
        // A mesh off its own middle is hit where it is drawn, not in its part's box.
        let up = crate::mesh::TriMesh::new(unit(Shape::Block).vertices.iter().map(|v| crate::mesh::Vertex { pos: [v.pos[0], v.pos[1] + 5.0, v.pos[2]], ..*v }).collect(), unit(Shape::Block).indices.clone());
        let off = Draw { mesh: Arc::new(up), scale: [2.0, 3.0, 2.0], position: [0.0; 3], ..s.draws[0].clone() };
        assert_eq!(pick(std::slice::from_ref(&off), Vec3::new(9.0, 15.0, 0.0), -Vec3::X), Some((0, 8.0)));
        assert_eq!(pick(&[off], Vec3::new(9.0, 0.0, 0.0), -Vec3::X), None);
        // A part as flat as a sheet of paper, and flatter.
        let mut flat = s.draws[0].clone();
        flat.scale = [4.0, 0.0, 4.0];
        let (i, t) = pick(&[flat], Vec3::new(0.5, 10.0, 1.0), -Vec3::Y).unwrap();
        assert!(i == 0 && (t - 10.0).abs() < 1e-3, "{t}");
        let mut o = all;
        o.frame(&Bounds::from_points(s.draws[0].corners()).unwrap(), 1.5);
        let lines = outline(s.draws[0].corners(), &o, (300.0, 200.0));
        assert_eq!(lines.len(), 12);
        assert!(lines.iter().flatten().all(|p| p.0 > 0.0 && p.0 < 300.0 && p.1 > 0.0 && p.1 < 200.0), "{lines:?}");
        o.fly(Vec3::new(0.0, 0.0, o.distance));
        assert!(outline(s.draws[0].corners(), &o, (300.0, 200.0)).iter().flatten().all(|p| p.0.is_finite() && p.1.is_finite()), "from inside it");
    }

    /// Finder's files become windows (nothing is shown here: no window is started).
    #[test]
    fn window_files_from_finder_replace_the_no_file_window() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/world");
        let empty = || App::new(Content { title: String::new(), file_name: String::new(), scene: None, objects: None, error: Some("No file".into()), select: None, notes: vec![], ran: None }, AdapterPref::Auto, None);
        let mut w = Windows { open: vec![empty()], adapter: AdapterPref::Software, assets: Assets::Off, proxy: None, failed: None };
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
    fn window_select_and_reload_keep_the_selection() {
        let file = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/world/b1.rbxm");
        let all = load_content(&file, None);
        let path = all.scene.as_ref().unwrap().draws.last().unwrap().path.clone();
        let mut a = App::new(load_content(&file, Some(&path)), AdapterPref::Software, Some((file, Some(path.clone()))));
        let selected = |a: &App| a.ui.explorer.details().map(|d| d.path.clone());
        assert_eq!(selected(&a), Some(path.clone()));
        a.act(Action::Reload);
        assert_eq!(selected(&a), Some(path));
        assert!(a.ui.explorer.corners().is_some());
    }

    #[test]
    fn window_run_button_runs_the_selected_code_on_a_thread() {
        let dir = std::env::temp_dir().join(format!("gate-view-window-run-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("stairs.rbxm");
        let l = crate::run::tests::staircase_file(true);
        let mut bytes = vec![];
        rbx_binary::to_writer(&mut bytes, &l.dom, l.dom.root().children()).unwrap();
        std::fs::write(&file, bytes).unwrap();
        let mut a = App::new(load_content(&file, Some("Code")), AdapterPref::Software, Some((file.clone(), Some("Code".into()))));
        assert!(!a.ui.can_run, "a Folder isn't code");
        let mut a2 = App::new(load_content(&file, Some("Stairs")), AdapterPref::Software, Some((file.clone(), Some("Stairs".into()))));
        assert!(a2.ui.can_run && a2.content.ran.is_none(), "nothing runs until asked");
        assert_eq!(a2.content.scene.as_ref().unwrap().counts.parts, 1);
        a2.act(Action::Run);
        assert!(a2.ui.running);
        let start = std::time::Instant::now();
        while a2.running.is_some() && start.elapsed() < Duration::from_secs(30) {
            a2.poll();
            std::thread::sleep(Duration::from_millis(20));
        }
        let (line, ok) = a2.content.ran.clone().expect("the run answered");
        assert!(ok && line.starts_with("Ran Stairs in"), "{line}");
        assert_eq!(a2.content.scene.as_ref().unwrap().counts.parts, 4);
        assert_eq!(a2.ui.explorer.details().map(|d| d.path.clone()).as_deref(), Some("Stairs"), "the selection stays");
        // Reload shows the file as saved again.
        a2.act(Action::Reload);
        assert_eq!((a2.content.scene.as_ref().unwrap().counts.parts, a2.content.ran.is_none()), (1, true));
        a.act(Action::Run);
        assert!(a.running.is_none(), "the button does nothing for a Folder");
        let _ = std::fs::remove_dir_all(&dir);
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

    /// A crane with 60 planks, a script and one part drawn as a box.
    fn crane() -> Content {
        use rbx_dom_weak::types::{Attributes, Color3uint8, Tags};
        use rbx_dom_weak::InstanceBuilder;
        let mut tags = Tags::new();
        tags.push("Solid");
        let planks = (0..60).map(|i| part("Part", &format!("Plank {i}"), i as f32 * 5.0).with_property("Color", Color3uint8::new(170, 120, 60)));
        let hook = part("MeshPart", "Hook", 305.0)
            .with_property("Color", Color3uint8::new(200, 60, 40))
            .with_property("Anchored", true)
            .with_property("Tags", tags)
            .with_property("Attributes", Attributes::new().with("Weight", 5.5f64));
        let dock = InstanceBuilder::new("Model").with_name("Dock").with_children(planks);
        let (objects, scene) = opened(vec![InstanceBuilder::new("Model").with_name("Harbor").with_children([dock, hook, InstanceBuilder::new("Script").with_name("Spin")])]);
        Content { title: String::new(), file_name: "harbor.rbxm".into(), scene: Some(scene), objects: Some(objects), error: None, select: None, notes: vec![], ran: None }
    }

    fn input(size: (u32, u32), events: Vec<egui::Event>) -> egui::RawInput {
        egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(size.0 as f32, size.1 as f32))), events, ..Default::default() }
    }

    /// The window without a window: frames of egui, and what they wrote where.
    struct Panels {
        ctx: egui::Context,
        content: Content,
        st: UiState,
        held: HashSet<KeyCode>,
        texts: Vec<(String, egui::Rect)>,
        /// What the frames asked egui-winit to put on the clipboard (nothing does, here).
        copied: Vec<String>,
    }

    impl Panels {
        fn new(content: Content) -> Panels {
            let ctx = egui::Context::default();
            style(&ctx);
            let app = App::new(content, AdapterPref::Software, None);
            let mut p = Panels { ctx, content: app.content, st: app.ui, held: HashSet::new(), texts: vec![], copied: vec![] };
            p.frame(vec![]);
            p.frame(vec![]);
            p
        }

        fn frame(&mut self, events: Vec<egui::Event>) {
            fn texts(s: &egui::Shape, clip: egui::Rect, out: &mut Vec<(String, egui::Rect)>) {
                match s {
                    egui::Shape::Text(t) if clip.intersects(t.visual_bounding_rect()) => out.push((t.galley.text().to_string(), t.visual_bounding_rect())),
                    egui::Shape::Vec(v) => v.iter().for_each(|s| texts(s, clip, out)),
                    _ => {}
                }
            }
            let mut full = ui(&self.ctx, input((1280, 800), events), &self.content, &mut self.st);
            full.textures_delta.clear();
            self.copied.extend(full.platform_output.commands.iter().filter_map(|c| match c {
                egui::OutputCommand::CopyText(t) => Some(t.clone()),
                _ => None,
            }));
            share_keys(&self.ctx, &mut self.held);
            self.texts.clear();
            full.shapes.iter().for_each(|c| texts(&c.shape, c.clip_rect, &mut self.texts));
        }

        fn click_at(&mut self, pos: egui::Pos2) {
            self.press_at(pos, egui::PointerButton::Primary);
        }

        /// Right-clicks `text`, then the menu's `item`; what that copied.
        fn copy(&mut self, text: &str, item: &str) -> Vec<String> {
            let pos = self.at(text).unwrap_or_else(|| panic!("no {text:?} in {:?}", self.texts));
            self.press_at(pos, egui::PointerButton::Secondary);
            self.click(item);
            assert!(self.at(item).is_none(), "the menu closes");
            std::mem::take(&mut self.copied)
        }

        fn press_at(&mut self, pos: egui::Pos2, button: egui::PointerButton) {
            let button = |pressed| egui::Event::PointerButton { pos, button, pressed, modifiers: Default::default() };
            self.frame(vec![egui::Event::PointerMoved(pos)]);
            self.frame(vec![button(true)]);
            self.frame(vec![button(false)]);
            // What was clicked shows, and scrolls, in the next.
            self.frame(vec![]);
            self.frame(vec![]);
        }

        fn at(&self, text: &str) -> Option<egui::Pos2> {
            self.texts.iter().find(|t| t.0 == text).map(|t| t.1.center())
        }

        /// Whether the tree has a row of this name on screen.
        fn row(&self, text: &str) -> bool {
            self.texts.iter().any(|t| t.0 == text && t.1.left() < 260.0)
        }

        fn click(&mut self, text: &str) {
            let pos = self.at(text).unwrap_or_else(|| panic!("no {text:?} in {:?}", self.texts));
            self.click_at(pos);
        }

        fn selected(&self) -> Option<&str> {
            self.st.explorer.details().map(|d| d.path.as_str())
        }
    }

    #[test]
    fn window_panels_select_search_and_reveal() {
        let mut p = Panels::new(crane());
        assert!(p.row("Dock") && !p.row("Plank 0"));
        p.click("Hook");
        assert_eq!(p.selected(), Some("Harbor.Hook"));
        let name = p.texts.iter().find(|t| t.0 == "Anchored").unwrap().1;
        assert!(name.left() < 1000.0, "the panel was empty first, and kept its width: {name:?}");
        for t in ["Anchored", "true", "200, 60, 40", "Attributes", "Weight", "5.5", "Solid"] {
            assert!(p.at(t).is_some(), "{t} isn't in the properties: {:?}", p.texts);
        }
        assert!(p.st.explorer.corners().is_some());
        // The arrow beside a name opens it.
        let dock = p.texts.iter().find(|t| t.0 == "Dock").unwrap().1;
        p.click_at(egui::pos2(dock.left() - 9.0, dock.center().y));
        assert!(p.row("Plank 0") && !p.row("Plank 59"), "only the rows on screen are drawn");
        assert_eq!(p.selected(), Some("Harbor.Hook"), "opening isn't selecting");
        // A part picked in the picture: its row comes into view.
        let (o, scene) = (p.content.objects.as_ref().unwrap(), p.content.scene.as_ref().unwrap());
        p.st.explorer.go_to(o, scene, o.of_draw(59));
        p.frame(vec![]);
        p.frame(vec![]);
        assert!(p.row("Plank 59") && !p.row("Plank 0"), "{:?}", p.texts);
        // The search, then a match.
        p.click("Search");
        p.frame(vec![egui::Event::Text("plank 7".into())]);
        p.frame(vec![]);
        assert!(p.row("Plank 7") && !p.row("Plank 59") && !p.row("Spin"));
        let wide = p.st.sides;
        (0..5).for_each(|_| p.frame(vec![]));
        assert_eq!(p.st.sides, wide, "the panels keep their width");
        p.click("Plank 7");
        assert_eq!(p.selected(), Some("Harbor.Dock.Plank 7"));
        // Hidden, the panels are gone and the bar says what is selected.
        p.click("Explorer");
        p.click("Properties");
        assert!(!p.row("Plank 7") && p.at("CFrame").is_none());
        assert!(p.at("Selected: Harbor.Dock.Plank 7").is_some());
    }

    #[test]
    fn window_tree_scrolls_to_a_row_deep_in_a_closed_tree() {
        use rbx_dom_weak::InstanceBuilder;
        let deep = (0..40).rev().fold(part("Part", "Bottom", 0.0), |b, i| InstanceBuilder::new("Model").with_name(format!("Level {i}")).with_child(b));
        let rest = (0..200).map(|i| InstanceBuilder::new("Folder").with_name(format!("Folder {i}")));
        let (objects, scene) = opened(vec![InstanceBuilder::new("Model").with_name("Top").with_children(rest.chain([deep]))]);
        let mut p = Panels::new(Content { title: String::new(), file_name: "deep.rbxm".into(), scene: Some(scene), objects: Some(objects), error: None, select: None, notes: vec![], ran: None });
        assert!(p.row("Folder 0"));
        let (o, scene) = (p.content.objects.as_ref().unwrap(), p.content.scene.as_ref().unwrap());
        p.st.explorer.go_to(o, scene, o.of_draw(0));
        p.frame(vec![]);
        p.frame(vec![]);
        assert!(p.row("Bottom") && !p.row("Folder 0"), "{:?}", p.texts);
        assert_eq!(p.selected().map(|s| s.len() > 300), Some(true));
    }

    #[test]
    fn window_approximations_open_from_the_bar_and_select() {
        let mut p = Panels::new(crane());
        let count = "1 part drawn as a box";
        assert!(p.at("Approximations").is_none());
        p.click(count);
        assert!(p.at("Approximations").is_some());
        p.click("Harbor.Hook  (MeshPart)");
        assert_eq!(p.selected(), Some("Harbor.Hook"));
        p.click(count);
        assert!(p.at("Approximations").is_none());
    }

    /// Read from egui's output: the PC's clipboard isn't touched.
    #[test]
    fn window_right_click_copies_the_whole_value() {
        let mut p = Panels::new(crane());
        assert_eq!(p.copy("Dock", "Copy path"), ["Harbor.Dock"]);
        assert_eq!(p.selected(), None, "a right-click selects nothing");
        p.click("Hook");
        assert_eq!(p.copy("CFrame", "Copy value"), ["305, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1"], "on the name");
        assert_eq!(p.copy("200, 60, 40", "Copy value"), ["200, 60, 40"], "on the value");
        assert_eq!(p.copy("Weight", "Copy value"), ["5.5"]);
        assert_eq!(p.copy("Solid", "Copy value"), ["Solid"]);
        assert_eq!(p.copy("Harbor.Hook", "Copy value"), ["Harbor.Hook"]);
        assert_eq!(p.selected(), Some("Harbor.Hook"));
        // Paste, as egui-winit hands it over.
        p.click("Search");
        p.frame(vec![egui::Event::Paste("plank 12".into())]);
        p.frame(vec![]);
        assert_eq!(p.st.explorer.query, "plank 12");
        assert!(p.row("Plank 12"));
    }

    #[test]
    fn window_typing_in_the_search_never_flies_the_camera() {
        let mut p = Panels::new(crane());
        let keys = |p: &Panels| p.ctx.egui_wants_keyboard_input();
        assert!(!keys(&p), "nothing has the keys at first");
        for t in ["Hook", "Shadows", "Properties", "Properties"] {
            p.click(t);
            assert!(!keys(&p), "a click on {t} keeps the keys");
        }
        p.held.insert(KeyCode::KeyW);
        p.frame(vec![]);
        assert_eq!(p.held.len(), 1, "flying goes on");
        p.click("Search");
        assert!(keys(&p) && p.held.is_empty(), "the search has the keys, and flying stops");
        p.frame(vec![egui::Event::Text("a".into())]);
        assert!(keys(&p));
        assert_eq!(p.st.explorer.query, "a");
        p.click("Harbor");
        assert!(!keys(&p), "back to flying");
        // The panels take the pointer, what is between them doesn't.
        for (x, over) in [(50.0, true), (640.0, false), (1200.0, true)] {
            p.frame(vec![egui::Event::PointerMoved(egui::pos2(x, 500.0))]);
            assert_eq!(p.ctx.egui_wants_pointer_input(), over, "at {x}");
        }
    }

    #[test]
    fn window_frames_clear_of_the_side_panels() {
        let mut st = UiState::default();
        assert_eq!(st.clear_aspect(1200.0, 600.0), 1.0, "the wider panel's width off both sides");
        st.show_properties = false;
        assert_eq!(st.clear_aspect(1140.0, 600.0), 1.0);
        st.show_explorer = false;
        assert_eq!(st.clear_aspect(1200.0, 600.0), 2.0);
        assert!(UiState::default().clear_aspect(200.0, 600.0) > 0.0, "a narrow window");
    }

    /// A place of 100k instances: run with --nocapture for the times.
    #[test]
    fn window_panels_stay_quick_with_100k_instances() {
        use rbx_dom_weak::InstanceBuilder;
        let models = (0..100).map(|m| InstanceBuilder::new("Model").with_name(format!("Model {m}")).with_children((0..1000).map(|i| part("Part", &format!("Part {i}"), (m * 1000 + i) as f32 * 5.0))));
        let dom = rbx_dom_weak::WeakDom::new(InstanceBuilder::new("DataModel").with_child(InstanceBuilder::new("Workspace").with_name("Workspace").with_children(models)));
        let loaded = crate::load::Loaded { dom, format: crate::load::Format::Binary, kind: Kind::Place, warnings: vec![] };
        let (scene, refs) = crate::scene::scene_with_refs(&loaded, &SceneOptions::default());
        let t = Instant::now();
        let objects = Objects::new(loaded, &refs);
        println!("index {} instances: {:?}", objects.len(), t.elapsed());
        assert_eq!(objects.len(), 100_101);
        let mut p = Panels::new(Content { title: String::new(), file_name: "big.rbxl".into(), scene: Some(scene), objects: Some(objects), error: None, select: None, notes: vec![], ran: None });
        let timed = |what: &str, p: &mut Panels, events: Vec<egui::Event>| {
            let t = Instant::now();
            p.frame(events);
            println!("{what}: {:?}", t.elapsed());
            assert!(p.texts.len() < 400, "{what}: {} texts drawn", p.texts.len());
        };
        let open_all = |p: &mut Panels, what: &str| {
            let (o, scene) = (p.content.objects.as_ref().unwrap(), p.content.scene.as_ref().unwrap());
            let t = Instant::now();
            for m in 0..100 {
                p.st.explorer.go_to(o, scene, o.of_draw(m * 1000 + 999));
            }
            println!("{what}: {:?}", t.elapsed());
        };
        open_all(&mut p, "select a part and open its model, 100 times");
        timed("frame that makes the row list again, every model open", &mut p, vec![]);
        timed("next frame", &mut p, vec![]);
        timed("next frame", &mut p, vec![]);
        assert!(p.row("Part 999"));
        p.click("Search");
        timed("frame after typing \"9\"", &mut p, vec![egui::Event::Text("9".into())]);
        timed("next frame", &mut p, vec![]);
        timed("frame after typing \"99\"", &mut p, vec![egui::Event::Text("9".into())]);
        let (o, scene) = (p.content.objects.as_ref().unwrap(), p.content.scene.as_ref().unwrap());
        let t = Instant::now();
        p.st.explorer.go_to(o, scene, o.find("Workspace"));
        println!("select Workspace: {:?}", t.elapsed());
        assert!(p.st.explorer.corners().is_some());
    }

    /// The Run button looks at the selection's class each frame, cheaply; which of many
    /// instances with one path is worked out when it is pressed.
    #[test]
    fn window_run_button_picks_the_selected_one_of_many_same_paths() {
        use rbx_dom_weak::InstanceBuilder;
        let scripts = (0..100_000).map(|_| InstanceBuilder::new("Script").with_name("S"));
        let dom = rbx_dom_weak::WeakDom::new(InstanceBuilder::new("DataModel").with_child(InstanceBuilder::new("Workspace").with_name("Workspace").with_child(InstanceBuilder::new("Model").with_name("M").with_children(scripts))));
        let loaded = crate::load::Loaded { dom, format: crate::load::Format::Binary, kind: Kind::Place, warnings: vec![] };
        let (scene, refs) = crate::scene::scene_with_refs(&loaded, &SceneOptions::default());
        let objects = Objects::new(loaded, &refs);
        let last = (objects.len() - 1) as u32;
        let mut a = App::new(Content { title: String::new(), file_name: "big.rbxl".into(), scene: Some(scene), objects: Some(objects), error: None, select: None, notes: vec![], ran: None }, AdapterPref::Software, None);
        assert!(!a.ui.can_run);
        let (o, sc) = (a.content.objects.as_ref().unwrap(), a.content.scene.as_ref().unwrap());
        a.ui.explorer.go_to(o, sc, Some(last));
        let t = Instant::now();
        for _ in 0..100 {
            a.runnable();
        }
        println!("100 frames' checks: {:?}", t.elapsed());
        assert!(a.ui.can_run);
        assert_eq!(a.selected_code(), Some(("Workspace.M.S".to_string(), 99_999)));
    }

    /// Renders a whole frame (scene pass + egui pass) offscreen on the software adapter:
    /// RGBA rows, and any wgpu validation errors.
    #[cfg(windows)]
    fn render_test_frame(content: &Content, size: (u32, u32), st: &mut UiState) -> (Vec<u8>, Vec<String>) {
        let fmt = wgpu::TextureFormat::Rgba8UnormSrgb;
        let gpu = request_gpu(&crate::render::new_instance(), AdapterPref::Software, None, wgpu::MemoryHints::MemoryUsage).unwrap();
        assert!(gpu.info.software);
        let errors = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let e2 = errors.clone();
        gpu.device.on_uncaptured_error(Arc::new(move |e| e2.lock().unwrap().push(e.to_string())));
        let samples = pick_sample_count(&gpu.adapter, fmt);
        let renderer = Renderer::new(&gpu.device, fmt, samples);
        let gs = content.scene.as_ref().map(|s| renderer.upload(&gpu.device, &gpu.queue, s));
        let points = (size.0 as f32, size.1 as f32);
        let orbit = initial_orbit(content, if content.objects.is_some() { st.clear_aspect(points.0, points.1) } else { points.0 / points.1 });
        st.outline = st.explorer.corners().map(|c| outline(c, &orbit, points)).unwrap_or_default();
        let ctx = egui::Context::default();
        style(&ctx);
        let mut er = egui_wgpu::Renderer::new(&gpu.device, fmt, egui_wgpu::RendererOptions::default());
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
        // More than one frame, as the window does: egui sizes its panels from the frame
        // before, and scrolls to a row in the next.
        for _ in 0..3 {
            let full = ui(&ctx, input(size, vec![]), content, st);
            let enc = record_frame(&gpu.device, &gpu.queue, &renderer, gs.as_ref(), &orbit, &mut er, &ctx, full, &t);
            gpu.queue.submit([enc.finish()]);
        }
        let full = ui(&ctx, input(size, vec![]), content, st);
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

    /// Both panels and the list over the picture, offscreen. `GATE_VIEW_PANELS_PNG=<file>`
    /// keeps the picture.
    #[cfg(windows)]
    #[test]
    fn window_panels_render_offscreen_on_software_adapter() {
        let content = crane();
        let app = App::new(content, AdapterPref::Software, None);
        let (content, mut st) = (app.content, app.ui);
        let (o, scene) = (content.objects.as_ref().unwrap(), content.scene.as_ref().unwrap());
        st.explorer.go_to(o, scene, o.find("Harbor.Hook"));
        let size = (1280u32, 800u32);
        let (data, errors) = render_test_frame(&content, size, &mut st);
        assert_eq!(errors, Vec::<String>::new());
        if let Some(to) = std::env::var_os("GATE_VIEW_PANELS_PNG") {
            std::fs::write(to, crate::render::encode_png(&data, size.0, size.1)).unwrap();
        }
        let dark = |x: std::ops::Range<u32>| (64..size.1).flat_map(|y| x.clone().map(move |x| (x, y))).filter(|(x, y)| data[((y * size.0 + x) * 4) as usize..][..3].iter().all(|c| *c < 110)).count();
        assert!(dark(0..260) > 100, "no text in the tree");
        assert!(dark(1000..1270) > 100, "no text in the properties");
        let bg = crate::render::BACKGROUND_SRGB;
        let at = ((size.1 - 4) * size.0 + size.0 / 2) as usize * 4;
        assert!(data[at..at + 3].iter().zip(bg).all(|(a, b)| a.abs_diff(b) <= 3), "the picture shows between them");
    }

    /// The whole frame offscreen on the software adapter: no validation error, the bar (and
    /// its text) drawn over the top, the part in the middle; a load error draws its message.
    #[cfg(windows)]
    #[test]
    fn window_frame_renders_offscreen_on_software_adapter() {
        let mut s = scene();
        s.draws.truncate(1);
        s.bounds = Bounds::from_points(s.draws[0].corners());
        let content = Content { title: String::new(), file_name: "m.rbxm".into(), scene: Some(s), objects: None, error: None, select: None, notes: vec![], ran: None };
        let size = (400u32, 300u32);
        let (data, errors) = render_test_frame(&content, size, &mut UiState::default());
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
        let err = Content { title: String::new(), file_name: "bad.rbxm".into(), scene: None, objects: None, error: Some("Couldn't open bad.rbxm: not a Roblox file".into()), select: None, notes: vec![], ran: None };
        let (data, errors) = render_test_frame(&err, size, &mut UiState::default());
        assert_eq!(errors, Vec::<String>::new());
        let reddish = (size.1 / 3..size.1 * 2 / 3).flat_map(|y| (0..size.0).map(move |x| (x, y))).filter(|(x, y)| {
            let i = ((y * size.0 + x) * 4) as usize;
            data[i] > 100 && data[i + 1] < 80 && data[i + 2] < 80
        });
        assert!(reddish.count() > 10, "no error text in the middle");
    }
}

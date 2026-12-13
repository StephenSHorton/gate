//! `WeakDom -> Scene` (design section 4, "Scene build"): a pure function with no GPU code.
//! The `Scene` owns everything it needs, so `--shot`/`--shots`/`--info` can drop the
//! `WeakDom` before any GPU work (S1); the window keeps the DOM for its inspector.
//!
//! What is drawn: every `BasePart` under the roots (model) or under `Workspace` (place, world
//! folder), and the voxels of `Terrain` there, or of a `TerrainRegion` in a model. Counting
//! rules (the design's JSON
//! example satisfies them): `drawn` = parts drawn exactly, `approximated` = parts drawn
//! approximately (or that would be, if a clear part's only images were here) and terrain, once
//! however many draws it takes or when it couldn't be read (`terrainSkipped`), `notDrawn` = every other instance (scripts, services, a place's parts
//! outside `Workspace`, parts with `Transparency` 1, under a `--hide` path or with a mesh
//! child Studio draws as nothing, empty terrain, and lights, which shine on the rest), and
//! `not_drawn_totals` sums to it, so `drawn + approximated + notDrawn == instances`. `parts` counts the `BasePart`s in scope
//! (Terrain excepted), drawn or not.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use glam::{Mat3, Mat4, Vec3};
use rbx_dom_weak::types::{Color3uint8, Ref, Variant};
use rbx_dom_weak::{Instance, WeakDom};
use rbx_reflection::ReflectionDatabase;
use serde::Serialize;

use crate::assets::{self, Library, Missing, Source, Tally};
use crate::faces::{face_map, sheet, Alpha, FaceImage, Skin, Surface};
use crate::lighting::{self, Cone, Lamp, LampReport, Light, LightingReport};
use crate::materials;
use crate::load::Kind;
use crate::mesh::{mesh_scale, truss, unit, Shape, TriMesh, TrussStyle, TRUSS_MAX_CELLS};
use crate::solid::{self, Solid};
use crate::terrain::{self, Colors as SlotColors};
use crate::terrain_mesh::{self, made, Made};

/// How many approximation entries, and missing assets of each reason, the report lists; the
/// totals count all of them.
pub const APPROXIMATED_LISTED: usize = 50;

/// The least transparency a `NegateOperation` is drawn with (blended pass).
pub const NEGATE_TRANSPARENCY: f32 = 0.7;

/// The colours of the slots of a `TerrainRegion` or a `.vox`, which hold none: what `load.rs`
/// finds in the `slots.json` beside the file, kept on the instance under that name.
pub const SLOTS_BESIDE: &str = "slots.json";

/// Why a part is drawn other than exactly (design section 1, `why`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Why {
    MeshAsBox,
    UnionAsBox,
    TextureMissing,
    DecalMissing,
    MaterialApprox,
    SpecialMeshApprox,
    TerrainApprox,
    TerrainSkipped,
    UnsupportedShape,
}

impl Why {
    pub fn as_str(self) -> &'static str {
        match self {
            Why::MeshAsBox => "meshAsBox",
            Why::UnionAsBox => "unionAsBox",
            Why::TextureMissing => "textureMissing",
            Why::DecalMissing => "decalMissing",
            Why::MaterialApprox => "materialApprox",
            Why::SpecialMeshApprox => "specialMeshApprox",
            Why::TerrainApprox => "terrainApprox",
            Why::TerrainSkipped => "terrainSkipped",
            Why::UnsupportedShape => "unsupportedShape",
        }
    }
}

/// One part to draw: a mesh, scaled and placed by the part's CFrame.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Draw {
    /// Dot path from the file's root (`Harbor.Crane.Hook`, `Workspace.Map.Harbor`).
    pub path: String,
    pub class: String,
    pub shape: Shape,
    /// The shape's triangles, shared by every part drawn with them.
    #[serde(skip)]
    pub mesh: Arc<TriMesh>,
    /// `mesh` -> studs, on the part's axes. Negative where a `FileMesh` is mirrored: with an odd
    /// number of those only its inside is seen, as in Studio.
    pub scale: [f32; 3],
    /// Where the mesh's origin is: the CFrame's position, moved by a mesh child's `Offset`.
    pub position: [f32; 3],
    /// CFrame rotation, rows as Roblox stores them (R00 R01 R02 / R10 ... ): column k is
    /// the part's local axis k in world space (`RightVector` = column 0).
    pub rotation: [[f32; 3]; 3],
    /// sRGB, 0-255.
    pub color: [u8; 3],
    /// The mesh's own colours are multiplied in.
    #[serde(skip)]
    pub vertex_colors: bool,
    /// Its row in `materials.rs`.
    #[serde(skip)]
    pub material: u8,
    /// The image on the mesh's own uvs.
    #[serde(skip)]
    pub skin: Option<Skin>,
    /// In the place of `skin`.
    #[serde(skip)]
    pub surface: Option<Surface>,
    /// `Decal`s and `Texture`s, the lowest first.
    #[serde(skip)]
    pub faces: Vec<FaceImage>,
    /// 0 opaque .. 1; a part at 1 is drawn only for its `faces`.
    pub transparency: f32,
    /// The part's `CastShadow`.
    #[serde(skip)]
    pub cast_shadow: bool,
    /// Set when the part is drawn approximately.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approximated: Option<Why>,
}

impl Draw {
    /// Rotation as a glam matrix (columns = the part's axes).
    pub fn rotation_mat3(&self) -> Mat3 {
        let r = self.rotation;
        Mat3::from_cols(
            Vec3::new(r[0][0], r[1][0], r[2][0]),
            Vec3::new(r[0][1], r[1][1], r[2][1]),
            Vec3::new(r[0][2], r[1][2], r[2][2]),
        )
    }

    /// Mesh -> world: translate * rotate * scale.
    pub fn model_matrix(&self) -> Mat4 {
        Mat4::from_translation(Vec3::from(self.position)) * Mat4::from_mat3(self.rotation_mat3()) * Mat4::from_scale(Vec3::from(self.scale))
    }

    /// Mesh normal -> world, any length: the inverse transpose of [`Draw::model_matrix`],
    /// times its determinant, so a flat part (a scale of 0) has one too.
    pub fn normal_matrix(&self) -> Mat3 {
        let s = Vec3::from(self.scale);
        // Over the largest first: the products of a big part stay small. A mirrored mesh shows its
        // inside, and the sign of the products turns its normals to who sees that.
        let s = s / s.abs().max_element().max(f32::MIN_POSITIVE);
        self.rotation_mat3() * Mat3::from_diagonal(Vec3::new(s.y * s.z, s.x * s.z, s.x * s.y))
    }

    /// The eight corners, in world space, of the box around the mesh's own vertices: smaller
    /// than the `Size` box for a Ball or Cylinder in a non-uniform `Size`, and off its centre
    /// for a mesh that is, so bounds and framing cover what is drawn, not empty space.
    pub fn corners(&self) -> [Vec3; 8] {
        let (rot, pos, scale) = (self.rotation_mat3(), Vec3::from(self.position), Vec3::from(self.scale));
        box_corners(self.mesh.min, self.mesh.max).map(|c| pos + rot * (c * scale))
    }
}

fn box_corners(lo: Vec3, hi: Vec3) -> [Vec3; 8] {
    std::array::from_fn(|k| Vec3::select(glam::BVec3::new(k & 1 == 0, k & 2 == 0, k & 4 == 0), lo, hi))
}

/// How far from the origin, in studs, a point may be and still count for bounds and framing.
pub const FRAME_LIMIT: f32 = 1.0e7;

/// An axis-aligned box in world studs.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Bounds {
    pub min: [f32; 3],
    pub max: [f32; 3],
    pub size: [f32; 3],
}

impl Bounds {
    pub fn from_points(points: impl IntoIterator<Item = Vec3>) -> Option<Bounds> {
        // Points past FRAME_LIMIT studs (a damaged file, or a run's 1e30) are left out: the
        // camera's math overflows there and the picture would come out blank.
        let mut it = points.into_iter().filter(|p| p.is_finite() && p.abs().max_element() <= FRAME_LIMIT);
        let first = it.next()?;
        let (lo, hi) = it.fold((first, first), |(lo, hi), p| (lo.min(p), hi.max(p)));
        Some(Bounds { min: lo.to_array(), max: hi.to_array(), size: (hi - lo).to_array() })
    }
    pub fn center(&self) -> Vec3 {
        (Vec3::from(self.min) + Vec3::from(self.max)) * 0.5
    }
    pub fn corners(&self) -> [Vec3; 8] {
        box_corners(self.min.into(), self.max.into())
    }
}

/// One approximated part, as the JSON lists it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Approximation {
    pub path: String,
    pub class: String,
    pub why: Why,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// The asset it is about, and why that isn't drawn.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asset: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<Missing>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Counts {
    pub instances: u64,
    pub parts: u64,
    pub drawn: u64,
    pub approximated: u64,
    pub not_drawn: u64,
}

/// Scene build options.
#[derive(Debug, Clone, Default)]
pub struct SceneOptions {
    /// Dot paths whose subtrees aren't drawn (`--hide`).
    pub hide: Vec<String>,
    /// Where meshes and images come from; by default nowhere.
    pub library: Arc<Library>,
}

/// What to draw, in a deterministic order (depth first, the file's child order).
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Scene {
    pub kind: Kind,
    pub draws: Vec<Draw>,
    pub counts: Counts,
    /// Every approximation (the report lists the first [`APPROXIMATED_LISTED`]).
    pub approximations: Vec<Approximation>,
    pub not_drawn_totals: BTreeMap<String, u64>,
    /// The assets the drawn parts use.
    pub assets: Tally,
    /// Of everything drawn; None when nothing is.
    pub bounds: Option<Bounds>,
    pub warnings: Vec<String>,
    /// What to frame instead of `bounds`, where there is terrain: see [`Scene::framed`].
    #[serde(skip)]
    pub parts: Option<Bounds>,
    /// Held so the next scene of the same file needn't mesh it again (`terrain_mesh::made`).
    #[serde(skip)]
    pub terrain: Vec<Arc<Made>>,
    #[serde(skip)]
    pub light: Light,
    /// What `light` is made from; None is a model's fixed one.
    #[serde(skip)]
    pub lighting: Option<LightingReport>,
    /// `PointLight`s, `SpotLight`s and `SurfaceLight`s that shine.
    #[serde(skip)]
    pub lamps: Vec<Lamp>,
    /// How many parts show each material as gate's own pattern.
    #[serde(skip)]
    pub materials: BTreeMap<&'static str, u64>,
    /// What isn't drawn as in Studio and isn't about one part.
    #[serde(skip)]
    pub notes: Vec<String>,
}

/// The design's JSON (section 1) minus `shots` and `adapter`, which the shot modes add.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    pub file: String,
    pub kind: Kind,
    pub bounds: Option<Bounds>,
    pub counts: Counts,
    pub approximated: Vec<Approximation>,
    pub approximated_totals: BTreeMap<Why, u64>,
    pub not_drawn_totals: BTreeMap<String, u64>,
    pub assets: AssetReport,
    pub lighting: LightingReport,
    pub lights: LampReport,
    /// Parts by material, where they show gate's own pattern for it and not Studio's texture.
    pub materials: BTreeMap<&'static str, u64>,
    /// What isn't drawn as in Studio and isn't about one part.
    pub notes: Vec<String>,
    pub warnings: Vec<String>,
}

/// The JSON's `assets`: meshes, images and old unions on Roblox that the drawn parts use.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetReport {
    /// Ready to draw; `fetched` of them downloaded by this run.
    pub drawn: usize,
    pub fetched: usize,
    /// Ids by reason, at most [`APPROXIMATED_LISTED`] each.
    pub missing: BTreeMap<Missing, Vec<u64>>,
    pub missing_totals: BTreeMap<Missing, usize>,
}

impl Scene {
    /// The JSON report for `file` (as the person gave it).
    pub fn report(&self, file: &str) -> Report {
        let mut totals = BTreeMap::new();
        for a in &self.approximations {
            *totals.entry(a.why).or_insert(0) += 1;
        }
        Report {
            file: file.to_string(),
            kind: self.kind,
            bounds: self.bounds,
            counts: self.counts,
            approximated: self.approximations.iter().take(APPROXIMATED_LISTED).cloned().collect(),
            approximated_totals: totals,
            not_drawn_totals: self.not_drawn_totals.clone(),
            assets: AssetReport {
                drawn: self.assets.drawn,
                fetched: self.assets.fetched,
                missing: self.assets.missing.iter().map(|(why, ids)| (*why, ids.iter().copied().take(APPROXIMATED_LISTED).collect())).collect(),
                missing_totals: self.assets.missing.iter().map(|(why, ids)| (*why, ids.len())).collect(),
            },
            lighting: self.lighting.clone().unwrap_or_else(LightingReport::fixed),
            lights: LampReport::of(self.lamps.len()),
            materials: self.materials.clone(),
            notes: self.notes.clone(),
            warnings: self.warnings.clone(),
        }
    }

    /// What the pictures frame when nothing says otherwise: everything drawn, but with terrain
    /// only the parts, when there are any. Ground goes on far past what stands on it, and a
    /// small model on it would be a speck. A `SpawnLocation` alone isn't what a map is about.
    pub fn framed(&self) -> Option<Bounds> {
        self.parts.or(self.bounds)
    }

    /// Bounds of what is drawn at or under `path` (`--focus`); None when nothing is.
    pub fn bounds_under(&self, path: &str) -> Option<Bounds> {
        Bounds::from_points(self.draws.iter().filter(|d| path_is_under(&d.path, path)).flat_map(|d| d.corners()))
    }
}

/// `path` is `root` or inside it (dot paths).
pub fn path_is_under(path: &str, root: &str) -> bool {
    path == root || (path.len() > root.len() && path.starts_with(root) && path.as_bytes()[root.len()] == b'.')
}

fn db() -> &'static ReflectionDatabase<'static> {
    rbx_reflection_database::get().expect("the built-in reflection database loads")
}

fn is_a(class: &str, base: &str) -> bool {
    let d = db();
    match d.classes.get(class) {
        Some(c) => d.superclasses_iter(c).any(|s| s.name == base),
        None => false,
    }
}

/// The property, else the class's default from the reflection database.
fn prop<'a>(inst: &'a Instance, name: &str) -> Option<&'a Variant> {
    if let Some(v) = inst.properties.get(&rbx_dom_weak::ustr(name)) {
        return Some(v);
    }
    let d = db();
    d.classes.get(inst.class.as_str()).and_then(|c| d.find_default_property(c, name))
}

fn vec3(inst: &Instance, name: &str, fallback: Vec3) -> Vec3 {
    match prop(inst, name) {
        Some(Variant::Vector3(v)) => Vec3::new(v.x, v.y, v.z),
        _ => fallback,
    }
}

fn float(inst: &Instance, name: &str) -> Option<f32> {
    match prop(inst, name) {
        Some(Variant::Float32(f)) => Some(*f),
        Some(Variant::Float64(f)) => Some(*f as f32),
        _ => None,
    }
}

/// An sRGB colour as numbers, which can be over 1.
fn color3(inst: &Instance, name: &str) -> Option<[f32; 3]> {
    match prop(inst, name)? {
        Variant::Color3(c) => Some([c.r, c.g, c.b]),
        Variant::Color3uint8(c) => Some([c.r, c.g, c.b].map(|x| f32::from(x) / 255.0)),
        _ => None,
    }
}

fn is_set(inst: &Instance, name: &str, or: bool) -> bool {
    match prop(inst, name) {
        Some(Variant::Bool(b)) => *b,
        _ => or,
    }
}

fn color(inst: &Instance) -> [u8; 3] {
    let c8 = |c: Color3uint8| [c.r, c.g, c.b];
    let from = |v: &Variant| match v {
        Variant::Color3uint8(c) => Some(c8(*c)),
        Variant::Color3(c) => Some([c.r, c.g, c.b].map(|x| (x.clamp(0.0, 1.0) * 255.0).round() as u8)),
        Variant::BrickColor(b) => Some(c8(b.to_color3uint8())),
        _ => None,
    };
    // `Color` first; old files carry only `BrickColor`.
    for name in ["Color", "BrickColor"] {
        if let Some(c) = inst.properties.get(&rbx_dom_weak::ustr(name)).and_then(from) {
            return c;
        }
    }
    prop(inst, "Color").and_then(from).unwrap_or([163, 162, 165])
}

/// (position, rotation rows)
fn cframe(inst: &Instance) -> ([f32; 3], [[f32; 3]; 3]) {
    match prop(inst, "CFrame") {
        Some(Variant::CFrame(cf)) => {
            let o = cf.orientation;
            ([cf.position.x, cf.position.y, cf.position.z], [[o.x.x, o.x.y, o.x.z], [o.y.x, o.y.y, o.y.z], [o.z.x, o.z.y, o.z.z]])
        }
        _ => ([0.0; 3], [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]]),
    }
}

fn enum_value(inst: &Instance, prop_name: &str) -> Option<u32> {
    match prop(inst, prop_name)? {
        Variant::Enum(e) => Some(e.to_u32()),
        Variant::EnumItem(e) => Some(e.value),
        _ => None,
    }
}

/// The name of an enum property's item (`Shape` -> `"Ball"`), by the reflection database's
/// item names, never hard-coded numbers; the class default when the file omits it.
fn enum_item(inst: &Instance, prop_name: &str, enum_name: &str) -> Option<&'static str> {
    let value = enum_value(inst, prop_name)?;
    db().enums.get(enum_name)?.items.iter().find(|(_, v)| **v == value).map(|(k, _)| *k)
}

/// `Part.Shape`, or the number of one gate doesn't know.
fn part_shape(inst: &Instance) -> Result<Shape, u32> {
    // Newer than the reflection database: Capsule, which Studio 0.750 draws as a block (S8).
    const CAPSULE: u32 = 5;
    let Some(value) = enum_value(inst, "Shape") else { return Ok(Shape::Block) };
    match enum_item(inst, "Shape", "PartType") {
        Some("Block" | "Capsule") => Ok(Shape::Block),
        Some("Ball") => Ok(Shape::Ball),
        Some("Cylinder") => Ok(Shape::Cylinder),
        Some("Wedge") => Ok(Shape::Wedge),
        Some("CornerWedge") => Ok(Shape::CornerWedge),
        _ if value == CAPSULE => Ok(Shape::Block),
        _ => Err(value),
    }
}

/// How a BasePart is drawn.
struct Look {
    shape: Shape,
    mesh: Arc<TriMesh>,
    scale: Vec3,
    /// In studs on the part's axes.
    offset: Vec3,
    colors: Colors,
    skin: Option<Skin>,
    surface: Option<Surface>,
    faces: Vec<FaceImage>,
    wrap: Wrap,
    /// Why it is approximate: one reason per part, the first that applies: the part's class
    /// (mesh, union, truss, unsupported shape), then a mesh child (`specialMeshApprox`), then
    /// its own image or a map of its `SurfaceAppearance` (`textureMissing`), then its `Decal`s
    /// and `Texture`s from the lowest (`decalMissing`, `textureMissing`), then its material
    /// (`materialApprox`).
    approx: Option<Approx>,
}

/// How a decal lies on a look.
#[derive(Clone, Copy, PartialEq)]
enum Wrap {
    /// By the shape (`face_map`).
    Shape,
    /// Over the bounds of the whole mesh: a MeshPart.
    Mesh,
    /// Over each face's own triangles: a union.
    Union,
    /// A `FileMesh`: not measured.
    Unknown,
}

/// What the mesh's own colours do.
#[derive(Clone, Copy, PartialEq)]
enum Colors {
    Nothing,
    /// Multiply the part's colour.
    Times,
    /// Are the part's colour.
    Own,
}

struct Approx {
    why: Why,
    detail: String,
    /// The asset's id, when it has one, and why it isn't drawn.
    asset: Option<(Option<u64>, Missing)>,
}

impl Look {
    /// A shape with a unit mesh, in a box of `size`.
    fn unit(shape: Shape, size: Vec3) -> Look {
        Look { shape, mesh: unit(shape), scale: mesh_scale(shape, size), offset: Vec3::ZERO, colors: Colors::Nothing, skin: None, surface: None, faces: vec![], wrap: Wrap::Shape, approx: None }
    }
    fn approx(self, why: Why, detail: impl Into<String>) -> Look {
        Look { approx: self.approx.or_else(|| Some(Approx { why, detail: detail.into(), asset: None })), ..self }
    }
    /// With the asset that is missing, as [`Meshes::asset`] says it.
    fn without(self, why: Why, what: &str, no: No) -> Look {
        Look { approx: self.approx.or_else(|| Some(Approx { why, detail: format!("{what}: {}", no.text), asset: no.asset })), ..self }
    }
}

/// Why an asset isn't here.
#[derive(Debug, PartialEq)]
struct No {
    text: String,
    /// The asset's id, when it has one, and why it isn't drawn.
    asset: Option<(Option<u64>, Missing)>,
}

/// A mesh kept so that its address stays its own, and its triangles on one face.
type Sheet = (Arc<TriMesh>, Option<Arc<TriMesh>>);

/// The meshes made for one scene: parts that look the same share one.
struct Meshes<'a> {
    library: &'a Library,
    /// Asset ids asked of the library.
    used: BTreeSet<u64>,
    /// By the hash of the file's bytes: thousands of unions can share a few meshes.
    unions: HashMap<Vec<u8>, Result<Solid, String>>,
    trusses: HashMap<(u32, usize, TrussStyle), Arc<TriMesh>>,
    /// The triangles of a mesh on one of its faces, for decals: by the mesh, the
    /// face, and whether the image covers the whole mesh.
    sheets: HashMap<(*const TriMesh, &'static str, bool), Sheet>,
    /// Corners of the file's union meshes still allowed in memory, of any read mesh drawn, and
    /// of `sheets`.
    room: [usize; 3],
}

const TOO_MANY: &str = "the file's meshes have more triangles than gate draws";

impl<'a> Meshes<'a> {
    /// 3 million triangles read and 20 million drawn, far over the places at hand (50 thousand
    /// and 650 thousand): a small file can unpack to far more, or draw one big mesh thousands
    /// of times. WARP takes about 10 s to upload a million triangles.
    fn new(library: &'a Library) -> Meshes<'a> {
        Meshes { library, used: BTreeSet::new(), unions: HashMap::new(), trusses: HashMap::new(), sheets: HashMap::new(), room: [9_000_000, 60_000_000, 9_000_000] }
    }

    /// The asset a property points at, through `get`. None when the property is empty.
    fn asset<T>(&mut self, inst: &Instance, names: &[&str], what: &str, get: impl Fn(&Library, u64) -> Result<T, Missing>) -> Option<Result<T, No>> {
        let no = |text: &str| Some(Err(No { text: text.into(), asset: Some((None, Missing::NotFound)) }));
        match assets::source(inst, names) {
            Source::Nothing => None,
            Source::Elsewhere => no(&format!("its {what} is a file that comes with Studio, or an address gate doesn't know")),
            Source::Object => no(&format!("its {what} was made in Studio and never saved to Roblox")),
            Source::Id(id) => {
                self.used.insert(id);
                Some(get(self.library, id).map_err(|why| No { text: format!("{what} {id}: {}", self.library.text(why)), asset: Some((Some(id), why)) }))
            }
        }
    }

    fn picture(&mut self, inst: &Instance, names: &[&str]) -> Option<Result<Arc<crate::picture::Picture>, No>> {
        self.asset(inst, names, "image", |l, id| l.picture(id))
    }

    /// Counts a mesh as drawn once more; false when there are too many.
    fn draws(&mut self, mesh: &TriMesh) -> bool {
        let left = self.room[1].checked_sub(mesh.indices.len());
        self.room[1] = left.unwrap_or(self.room[1]);
        left.is_some()
    }

    /// The triangles of `mesh` on `face`; Ok(None) when it has none, Err when there are too many.
    fn sheet(&mut self, mesh: &Arc<TriMesh>, face: &'static str, whole: bool) -> Result<Option<Arc<TriMesh>>, ()> {
        let key = (Arc::as_ptr(mesh), face, whole);
        if !self.sheets.contains_key(&key) {
            // Looking through a mesh costs as well, whatever is found.
            self.room[2] = self.room[2].checked_sub(mesh.indices.len()).ok_or(())?;
            self.sheets.insert(key, (mesh.clone(), sheet(mesh, face, whole).map(Arc::new)));
        }
        match self.sheets[&key].1.clone() {
            Some(s) if !self.draws(&s) => Err(()),
            s => Ok(s),
        }
    }
}

/// How `inst` is drawn; None when Studio draws nothing for it (S8).
fn look(dom: &WeakDom, inst: &Instance, size: Vec3, meshes: &mut Meshes) -> Option<Look> {
    let class = inst.class.as_str();
    let block = || Look::unit(Shape::Block, size);
    let children: Vec<&Instance> = inst.children().iter().filter_map(|r| dom.get_by_ref(*r)).collect();
    if is_a(class, "MeshPart") {
        let l = mesh_part_look(inst, size, &children, meshes);
        return Some(with_faces(l, &children, meshes));
    }
    let mesh_child = children.iter().find(|c| is_a(c.class.as_str(), "DataModelMesh"));
    let own = if class == "TrussPart" {
        match truss_look(inst, size, meshes) {
            Some(l) => l,
            None => return Some(block().approx(Why::MaterialApprox, "a truss of this Size is drawn as a solid box")),
        }
    } else if is_a(class, "PartOperation") {
        match union_look(inst, size, meshes) {
            Ok(l) => l,
            Err(no) => {
                let see_through = if class == "NegateOperation" { "see-through " } else { "" };
                return Some(block().without(Why::UnionAsBox, &format!("drawn as a {see_through}box of its Size"), no));
            }
        }
    } else {
        // A mesh child takes the place of the part's own shape.
        let child = mesh_child.map(|m| child_look(m, size, meshes));
        match child {
            Some(ChildLook::Nothing) => return None,
            Some(ChildLook::Drawn(l)) => return Some(with_faces(l, &children, meshes)),
            Some(ChildLook::Unknown(_)) | None => {}
        }
        let shape = match class {
            "WedgePart" => Look::unit(Shape::Wedge, size),
            "CornerWedgePart" => Look::unit(Shape::CornerWedge, size),
            // A BasePart of its own (not a Part), a box in Studio.
            "VehicleSeat" => block(),
            _ if is_a(class, "Part") => match part_shape(inst) {
                Ok(s) => Look::unit(s, size),
                Err(n) => return Some(block().approx(Why::UnsupportedShape, format!("Shape {n} drawn as a block"))),
            },
            _ => return Some(block().approx(Why::UnsupportedShape, format!("{class} drawn as a block"))),
        };
        match child {
            Some(ChildLook::Unknown(Some(no))) => return Some(shape.without(Why::SpecialMeshApprox, "drawn as the part's own shape at its Size", no)),
            _ => shape,
        }
    };
    Some(match mesh_child {
        Some(m) => {
            let what = match enum_item(m, "MeshType", "MeshType") {
                Some(t) => format!("{} MeshType {t}", m.class),
                None => m.class.to_string(),
            };
            own.approx(Why::SpecialMeshApprox, format!("{what} not applied: drawn as the part's own shape at its Size"))
        }
        None => with_faces(own, &children, meshes),
    })
}

/// Puts the `Decal`s and `Texture`s in `children` on a look, as S8 and S11 saw them in Studio,
/// the lowest first: by `ZIndex`, then `Texture`s below `Decal`s, then in the file's order. On a
/// `FileMesh` they weren't measured, so they are named instead.
fn with_faces(mut look: Look, children: &[&Instance], meshes: &mut Meshes) -> Look {
    let mut images: Vec<(i64, bool, &Instance)> = children
        .iter()
        .filter(|c| is_a(c.class.as_str(), "Decal"))
        .map(|c| {
            let z = match prop(c, "ZIndex") {
                Some(Variant::Int32(z)) => i64::from(*z),
                Some(Variant::Int64(z)) => *z,
                _ => 1,
            };
            (z, !is_a(c.class.as_str(), "Texture"), *c)
        })
        .collect();
    images.sort_by_key(|i| (i.0, i.1));
    for (_, over, c) in images {
        // `Texture` is a `Decal` subclass.
        let tiled = !over;
        let why = if tiled { Why::TextureMissing } else { Why::DecalMissing };
        let transparency = float(c, "Transparency").unwrap_or(0.0);
        let Some(face) = enum_item(c, "Face", "NormalId") else { continue };
        // Nothing to see, in Studio either.
        if transparency >= 1.0 || assets::source(c, assets::DECAL_IMAGE) == Source::Nothing {
            continue;
        }
        let what = format!("{} on the {face} face not drawn", c.class);
        if look.wrap == Wrap::Unknown {
            look = look.approx(why, format!("{what}: gate doesn't know yet where one goes on a FileMesh"));
            continue;
        }
        let on_mesh = look.shape == Shape::Mesh;
        // Studio draws none there.
        let Some(map) = face_map(if on_mesh { Shape::Block } else { look.shape }, face) else { continue };
        let picture = match meshes.picture(c, assets::DECAL_IMAGE) {
            Some(Ok(p)) => p,
            Some(Err(no)) => {
                look = look.without(why, &what, no);
                continue;
            }
            None => continue,
        };
        let sheet = match on_mesh.then(|| meshes.sheet(&look.mesh, face, look.wrap == Wrap::Mesh)) {
            None => None,
            // No triangle faces that way, so Studio draws none either.
            Some(Ok(None)) => continue,
            Some(Ok(s)) => s,
            Some(Err(())) => {
                look = look.approx(why, format!("{what}: {TOO_MANY}"));
                continue;
            }
        };
        let number = |name: &str, or: f32| float(c, name).filter(|v| v.is_finite()).unwrap_or(or);
        let tiles = tiled.then(|| {
            let per = ["StudsPerTileU", "StudsPerTileV"].map(|n| number(n, 2.0).max(0.01));
            let [across, down] = map.studs(look.scale * if on_mesh { look.mesh.max - look.mesh.min } else { Vec3::ONE });
            // On a mesh a tile's border runs through the middle of the image's place.
            let start = if on_mesh { 0.5 } else { 0.0 };
            let off = |name: &str| number(name, 0.0);
            [across / per[0], down / per[1], (off("OffsetStudsU") - start * across) / per[0], (off("OffsetStudsV") - start * down) / per[1]]
        });
        let color = match prop(c, "Color3") {
            Some(Variant::Color3(c)) => [c.r, c.g, c.b],
            _ => [1.0; 3],
        };
        look.faces.push(FaceImage { picture, map, sheet, color, transparency: transparency.clamp(0.0, 1.0), tiles });
        if let Some(turned) = turned(c) {
            look = look.approx(why, format!("{} on the {face} face drawn without its {turned}", c.class));
        }
    }
    look
}

/// A newer property that turns or moves a decal's image, when it is set: not measured yet.
fn turned(c: &Instance) -> Option<&'static str> {
    let vec2 = |name: &str, or: f32| match c.properties.get(&rbx_dom_weak::ustr(name)) {
        Some(Variant::Vector2(v)) => (v.x, v.y) != (or, or),
        _ => false,
    };
    let rotated = c.properties.contains_key(&rbx_dom_weak::ustr("Rotation")) && float(c, "Rotation").is_some_and(|r| r != 0.0);
    [("Rotation", rotated), ("UVOffset", vec2("UVOffset", 0.0)), ("UVScale", vec2("UVScale", 1.0))].into_iter().find(|p| p.1).map(|p| p.0)
}

/// `size` over the size the mesh was made at, when those numbers make sense: a damaged
/// `InitialSize` can blow a mesh up past any number. (Not a number fails this too.)
fn read_scale(inst: &Instance, size: Vec3, mesh: &TriMesh, most: f32) -> Result<Vec3, No> {
    // Not the class's default, which is no mesh's: without one, the mesh's own size.
    let initial = match inst.properties.get(&rbx_dom_weak::ustr("InitialSize")) {
        Some(Variant::Vector3(v)) if [v.x, v.y, v.z].iter().all(|k| k.is_finite() && *k > 0.0) => Vec3::new(v.x, v.y, v.z),
        _ => mesh.max - mesh.min,
    };
    // A flat mesh stays flat.
    let scale = Vec3::select(initial.cmpgt(Vec3::ZERO), size / initial, Vec3::ONE);
    match size.is_finite() && size.min_element() >= 0.0 && (mesh.min.abs().max(mesh.max.abs()) * scale).cmple(size.max(Vec3::splat(0.05)) * most).all() {
        true => Ok(scale),
        false => Err(No { text: "its Size or InitialSize is damaged".into(), asset: None }),
    }
}

/// A MeshPart: its mesh at `Size / InitialSize` about the mesh's own origin, never recentred
/// (S8), with `TextureID` on its uvs over the part's colour.
fn mesh_part_look(inst: &Instance, size: Vec3, children: &[&Instance], meshes: &mut Meshes) -> Look {
    let double = matches!(prop(inst, "DoubleSided"), Some(Variant::Bool(true)));
    let mesh = meshes.asset(inst, assets::MESH, "mesh", |l, id| l.mesh(id, double)).unwrap_or_else(|| Err(No { text: "it names no mesh".into(), asset: None }));
    let made = mesh.and_then(|m| {
        let scale = read_scale(inst, size, &m.mesh, 1000.0)?;
        match meshes.draws(&m.mesh) {
            true => Ok((m, scale)),
            false => Err(No { text: TOO_MANY.into(), asset: None }),
        }
    });
    let (Solid { mesh, colored }, scale) = match made {
        Ok(m) => m,
        Err(no) => {
            return Look::unit(Shape::Block, size).without(Why::MeshAsBox, "drawn as a box of its Size, which is off when the mesh isn't centred on the part", no);
        }
    };
    let colors = if colored { Colors::Times } else { Colors::Nothing };
    let look = Look { mesh, scale, colors, wrap: Wrap::Mesh, ..Look::unit(Shape::Mesh, size) };
    match children.iter().find(|c| c.class == "SurfaceAppearance") {
        Some(c) => with_surface(look, inst, c, meshes),
        None => with_skin(look, inst, [1.0; 3], meshes),
    }
}

/// A `SurfaceAppearance` in the place of the part's own image. Without its colour map the part
/// shows what it would without one; the other maps can be missing.
fn with_surface(look: Look, part: &Instance, inst: &Instance, meshes: &mut Meshes) -> Look {
    const NAMES: [&str; 4] = ["ColorMap", "NormalMap", "RoughnessMap", "MetalnessMap"];
    let mut look = look;
    let (mut maps, mut no_color) = ([None, None, None, None], false);
    for (k, name) in NAMES.iter().enumerate() {
        match meshes.asset(inst, assets::SURFACE[k], "image", |l, id| if k == 0 { l.picture(id) } else { l.data(id) }) {
            None => {}
            Some(Ok(p)) => maps[k] = Some(p),
            Some(Err(no)) => {
                no_color |= k == 0;
                look = look.without(Why::TextureMissing, &format!("{name} of its SurfaceAppearance isn't drawn"), no);
            }
        }
    }
    if no_color {
        return with_skin(look, part, [1.0; 3], meshes);
    }
    if maps.iter().all(Option::is_none) {
        look = look.approx(Why::MaterialApprox, "its SurfaceAppearance names no image gate can draw");
        return with_skin(look, part, [1.0; 3], meshes);
    }
    if assets::source(inst, &["EmissiveMaskContent"]) != assets::Source::Nothing {
        look = look.approx(Why::MaterialApprox, "its SurfaceAppearance's EmissiveMask isn't drawn");
    }
    let alpha = match enum_item(inst, "AlphaMode", "AlphaMode") {
        // With no colour map the part's colour shows.
        _ if maps[0].is_none() => Alpha::Overlay,
        Some("Transparency") => Alpha::Holes,
        Some("TintMask") => Alpha::Tint,
        Some("Opaque") => Alpha::Nothing,
        _ => Alpha::Overlay,
    };
    Look { surface: Some(Surface { maps, alpha, color: color3(inst, "Color").unwrap_or([1.0; 3]) }), ..look }
}

/// The material a part shows, and what of it gate draws otherwise: its row in `materials.rs`.
fn with_material(look: Look, inst: &Instance) -> (Look, u8) {
    let number = enum_value(inst, "Material").unwrap_or(0);
    let found = materials::index(number);
    // An image on the mesh covers it.
    if look.skin.is_some() || look.surface.is_some() {
        return (look, found.unwrap_or(0));
    }
    let variant = ["MaterialVariantSerialized", "MaterialVariant"].iter().find_map(|n| match prop(inst, n) {
        Some(Variant::String(s)) if !s.is_empty() => Some(s.chars().take(100).collect::<String>()),
        _ => None,
    });
    let look = match (variant, found) {
        (Some(v), k) => look.approx(Why::MaterialApprox, format!("MaterialVariant {v} not drawn: shown as {}", materials::name(k.unwrap_or(0)))),
        (None, None) if number != 0 => look.approx(Why::MaterialApprox, format!("Material {number} is one gate doesn't know: shown plain")),
        (None, Some(k)) if materials::is_shell(k) => look.approx(Why::MaterialApprox, "ForceField drawn as a see-through shell, without its moving pattern"),
        _ => look,
    };
    (look, found.unwrap_or(0))
}

/// The light of a place: what its `Lighting` says, and for what it doesn't, Studio's Baseplate.
fn lighting_of(inst: Option<&Instance>) -> (Light, LightingReport, Vec<String>) {
    let mut s = lighting::Settings::default();
    // A world folder's project often gives Lighting nothing; the place's own light is then unknown.
    const BASEPLATE: &str = "the file gives Lighting no time, sun or ambient: lit as a new Baseplate, which may not be the place's own light";
    let Some(inst) = inst else {
        let (l, r) = lighting::of_place(&s);
        return (l, r, vec![BASEPLATE.to_string()]);
    };
    let own = |name: &str| inst.properties.get(&rbx_dom_weak::ustr(name));
    let said = ["ClockTime", "TimeOfDay", "GeographicLatitude", "Brightness", "Ambient", "OutdoorAmbient"].iter().any(|n| own(n).is_some());
    let number = |name: &str, or: f32| own(name).and_then(|_| float(inst, name)).unwrap_or(or);
    let tint = |name: &str, or: [f32; 3]| own(name).and_then(|_| color3(inst, name)).unwrap_or(or);
    let time = match own("TimeOfDay") {
        Some(Variant::String(t)) => lighting::hours(t),
        _ => None,
    };
    s.clock = number("ClockTime", time.unwrap_or(s.clock));
    s.latitude = number("GeographicLatitude", s.latitude);
    s.brightness = number("Brightness", s.brightness);
    s.environment = number("EnvironmentDiffuseScale", s.environment);
    s.ambient = tint("Ambient", s.ambient);
    s.outdoor = tint("OutdoorAmbient", s.outdoor);
    s.shift_top = tint("ColorShift_Top", s.shift_top);
    s.shift_bottom = tint("ColorShift_Bottom", s.shift_bottom);
    if let Some(Variant::Bool(b)) = own("GlobalShadows") {
        s.shadows = *b;
    }
    let (light, report) = lighting::of_place(&s);
    let mut notes = vec![];
    if !said {
        notes.push(BASEPLATE.to_string());
    }
    if s.shift_top != [0.0; 3] || s.shift_bottom != [0.0; 3] {
        notes.push("Lighting's ColorShift is drawn by guess: how strong it is in Studio wasn't measured".to_string());
    }
    if number("ExposureCompensation", 0.0) != 0.0 {
        notes.push("Lighting's ExposureCompensation isn't drawn".to_string());
    }
    (light, report, notes)
}

/// Where an attachment or a part is: place and rotation. `rows` as [`Draw::rotation`].
fn frame_of(dom: &WeakDom, inst: &Instance) -> Option<(Vec3, Mat3)> {
    let frame = |i: &Instance| {
        let (p, r) = cframe(i);
        (Vec3::from(p), Mat3::from_cols_array_2d(&r).transpose())
    };
    if is_a(inst.class.as_str(), "BasePart") {
        return Some(frame(inst));
    }
    if !is_a(inst.class.as_str(), "Attachment") {
        return None;
    }
    let parent = dom.get_by_ref(inst.parent()).filter(|p| is_a(p.class.as_str(), "BasePart"))?;
    let ((p, r), (q, s)) = (frame(parent), frame(inst));
    Some((p + r * q, r * s))
}

/// A `PointLight`, `SpotLight` or `SurfaceLight` in a part or an attachment; None when it gives
/// no light.
fn lamp_of(dom: &WeakDom, inst: &Instance) -> Option<Lamp> {
    if !is_set(inst, "Enabled", true) {
        return None;
    }
    let parent = dom.get_by_ref(inst.parent())?;
    let (at, turn) = frame_of(dom, parent)?;
    let cone = |size: Vec3| {
        let (dir, a, b) = match enum_item(inst, "Face", "NormalId") {
            Some("Right") => (Vec3::X, Vec3::Y, Vec3::Z),
            Some("Left") => (Vec3::NEG_X, Vec3::Y, Vec3::Z),
            Some("Top") => (Vec3::Y, Vec3::X, Vec3::Z),
            Some("Bottom") => (Vec3::NEG_Y, Vec3::X, Vec3::Z),
            Some("Back") => (Vec3::Z, Vec3::X, Vec3::Y),
            _ => (Vec3::NEG_Z, Vec3::X, Vec3::Y),
        };
        let half = size * 0.5;
        let cone = Cone { dir: turn * dir, angle: float(inst, "Angle").unwrap_or(90.0), face: [turn * (a * half), turn * (b * half)] };
        (turn * (dir * half), cone)
    };
    let (moved, cone) = match inst.class.as_str() {
        "PointLight" => (Vec3::ZERO, None),
        // From the middle of the part, whatever its Face.
        "SpotLight" => (Vec3::ZERO, Some(cone(Vec3::ZERO).1)),
        "SurfaceLight" => {
            let (to_face, c) = cone(if is_a(parent.class.as_str(), "BasePart") { vec3(parent, "Size", Vec3::ZERO) } else { Vec3::ZERO });
            (to_face, Some(c))
        }
        _ => return None,
    };
    Lamp::new(at + moved, float(inst, "Range").unwrap_or(16.0), float(inst, "Brightness").unwrap_or(1.0), color3(inst, "Color").unwrap_or([1.0; 3]), cone)
}

/// What a place holds that changes the whole picture and isn't drawn. Studio takes the sky,
/// haze and effects only from `Lighting` (effects from a `Camera` too) and clouds from
/// `Terrain`: one kept elsewhere changes nothing there either.
fn note_of(dom: &WeakDom, inst: &Instance) -> Option<String> {
    let class = inst.class.as_str();
    let parent = dom.get_by_ref(inst.parent()).map_or("", |p| p.class.as_str());
    let at = match class {
        "Clouds" => parent == "Terrain",
        "MaterialService" => true,
        _ if is_a(class, "PostEffect") => parent == "Lighting" || parent == "Camera",
        _ => parent == "Lighting",
    };
    if !at {
        return None;
    }
    match class {
        "Atmosphere" => Some("Atmosphere's haze isn't drawn".into()),
        "Clouds" => is_set(inst, "Enabled", true).then(|| "Clouds aren't drawn".into()),
        "Sky" => Some("the Sky's own pictures aren't drawn: the sky is plain".into()),
        "MaterialService" => {
            let given = |(name, v): (&rbx_dom_weak::Ustr, &Variant)| match v {
                Variant::String(s) => name.as_str().strip_suffix("Name").is_some_and(|m| !m.is_empty() && !s.is_empty() && s != m),
                _ => false,
            };
            inst.properties.iter().any(given).then(|| "MaterialService gives some materials a variant of the place's own, which isn't drawn".into())
        }
        _ if is_a(class, "PostEffect") => is_set(inst, "Enabled", true).then(|| format!("{class} isn't drawn")),
        _ => None,
    }
}

/// The image a mesh names for its own uvs.
fn with_skin(look: Look, inst: &Instance, color: [f32; 3], meshes: &mut Meshes) -> Look {
    match meshes.picture(inst, assets::TEXTURE) {
        None => look,
        Some(Ok(picture)) => Look { skin: Some(Skin { picture, color }), ..look },
        Some(Err(no)) => look.without(Why::TextureMissing, "drawn in its part's colour", no),
    }
}

enum ChildLook {
    Drawn(Look),
    Nothing,
    /// A FileMesh without its asset, or a type gate doesn't know.
    Unknown(Option<No>),
}

/// What a part with the mesh child `m` looks like (S8): `Size` times the child's `Scale`,
/// moved by its `Offset`, whatever the part's class and shape (S11).
fn child_look(m: &Instance, size: Vec3, meshes: &mut Meshes) -> ChildLook {
    let shape = match m.class.as_str() {
        "BlockMesh" => Shape::Block,
        "CylinderMesh" => Shape::UprightCylinder,
        "SpecialMesh" => match enum_item(m, "MeshType", "MeshType") {
            Some("Brick" | "Torso") => Shape::Block,
            Some("Wedge") => Shape::Wedge,
            Some("CornerWedge") => Shape::CornerWedge,
            Some("Sphere") => Shape::Ball,
            Some("Cylinder") => Shape::Cylinder,
            Some("Head") => Shape::Head,
            Some("Prism" | "Pyramid" | "ParallelRamp" | "RightAngleRamp") => return ChildLook::Nothing,
            Some("FileMesh") => Shape::Mesh,
            _ => return ChildLook::Unknown(None),
        },
        "FileMesh" => Shape::Mesh,
        _ => return ChildLook::Unknown(None),
    };
    // Studio takes a negative Scale's size on its own meshes (S11), and mirrors a file's.
    let k = vec3(m, "Scale", Vec3::ONE);
    let s = size * k.abs();
    let mut look = match shape {
        // The mesh as it was made, whatever the part's Size.
        Shape::Mesh => match meshes.asset(m, assets::MESH, "mesh", |l, id| l.mesh(id, false)) {
            None => return ChildLook::Unknown(None),
            Some(Err(no)) => return ChildLook::Unknown(Some(no)),
            Some(Ok(_)) if !k.is_finite() => return ChildLook::Unknown(Some(No { text: "its Scale is damaged".into(), asset: None })),
            Some(Ok(read)) if !meshes.draws(&read.mesh) => return ChildLook::Unknown(Some(No { text: TOO_MANY.into(), asset: None })),
            Some(Ok(Solid { mesh, colored })) => {
                let colors = if colored { Colors::Times } else { Colors::Nothing };
                let look = Look { mesh, scale: k, colors, wrap: Wrap::Unknown, ..Look::unit(Shape::Mesh, Vec3::ONE) };
                with_skin(look, m, vec3(m, "VertexColor", Vec3::ONE).to_array(), meshes)
            }
        },
        // An ellipsoid, not the Ball's rule.
        Shape::Ball => Look { scale: s, ..Look::unit(shape, s) },
        // Studio draws a tall head as a plain cylinder; it changes between 2.75 and 2.85.
        Shape::Head if s.y > 2.8 * s.x.max(s.z) => Look::unit(Shape::UprightCylinder, s),
        _ => Look::unit(shape, s),
    };
    look.offset = vec3(m, "Offset", Vec3::ZERO);
    ChildLook::Drawn(look)
}

/// A truss as bars; None for a `Size` Studio wouldn't give one.
fn truss_look(inst: &Instance, size: Vec3, meshes: &mut Meshes) -> Option<Look> {
    let axis = if size.x > size.y.max(size.z) {
        0
    } else if size.z > size.y {
        2
    } else {
        1
    };
    let cells = (size[axis] / 2.0).round();
    if !(1.0..=TRUSS_MAX_CELLS as f32).contains(&cells) {
        return None;
    }
    let mut want = Vec3::splat(2.0);
    want[axis] = cells * 2.0;
    let scale = size / want;
    if !scale.abs_diff_eq(Vec3::ONE, 0.01) {
        return None;
    }
    let style = match enum_item(inst, "style", "Style") {
        Some("BridgeStyleSupports") => TrussStyle::Bridge,
        Some("NoSupports") => TrussStyle::NoSupports,
        _ => TrussStyle::Alternating,
    };
    let mesh = meshes.trusses.entry((cells as u32, axis, style)).or_insert_with_key(|(n, axis, style)| Arc::new(truss(*n, *axis, *style))).clone();
    Some(Look { mesh, scale, ..Look::unit(Shape::Truss, size) })
}

/// A union from the mesh the file holds, else from its asset, else why not. S5: the mesh is as
/// it was at `InitialSize`, and holds the colours of the parts it was made of. Studio shows those
/// without `UsePartColor`, and only the part's own colour with it (S11).
fn union_look(inst: &Instance, size: Vec3, meshes: &mut Meshes) -> Result<Look, No> {
    let no = |text: &str| No { text: text.into(), asset: None };
    let (bytes, hash) = match prop(inst, "SolidMeshHolder") {
        Some(Variant::NetAssetRef(r)) => (r.data(), r.hash().as_bytes().to_vec()),
        Some(Variant::SharedString(s)) => (s.data(), s.hash().as_bytes().to_vec()),
        _ => (&[][..], vec![]),
    };
    let Solid { mesh, colored } = if bytes.is_empty() {
        // Older unions keep it on Roblox.
        meshes.asset(inst, assets::UNION, "union", |l, id| l.union(id)).unwrap_or_else(|| Err(no("the file doesn't hold its mesh")))?
    } else {
        if !meshes.unions.contains_key(&hash) {
            if meshes.room[0] == 0 {
                return Err(no(TOO_MANY));
            }
            let read = solid::read(bytes).map_err(|e| format!("gate can't read its mesh: {e}"));
            let corners = read.as_ref().map_or(0, |s| s.mesh.indices.len());
            meshes.room[0] = meshes.room[0].saturating_sub(corners);
            meshes.unions.insert(hash.clone(), read);
        }
        meshes.unions[&hash].clone().map_err(|e| no(&e))?
    };
    // Every union seen fills its Size around its centre.
    let scale = read_scale(inst, size, &mesh, 10.0)?;
    if !meshes.draws(&mesh) {
        return Err(no(TOO_MANY));
    }
    let own = colored && !matches!(prop(inst, "UsePartColor"), Some(Variant::Bool(true)));
    Ok(Look { mesh, scale, colors: if own { Colors::Own } else { Colors::Nothing }, wrap: Wrap::Union, ..Look::unit(Shape::Mesh, size) })
}

/// What is left for terrain, of which a small file can hold any number. The first that is too
/// big ends it: each would take as long to refuse as the most takes to draw.
struct Room {
    /// Bytes of voxels to read, whatever comes of them: 100,000 chunks of air take 27 MB.
    blobs: usize,
    /// Of [`terrain_mesh::MOST`]. The same voxels again are drawn again, so they count again.
    triangles: usize,
    /// Bytes of `Draw`s: each chunk's holds the path.
    draws: usize,
}

impl Room {
    const ALL: Room = Room { blobs: 64 << 20, triangles: terrain_mesh::MOST, draws: 64 << 20 };
}

/// Terrain's draws, a chunk each, and how it is drawn other than in Studio; None when there is
/// none. Its colours: `Terrain.Materials` by slot, else `MaterialColors`, else Studio's own.
fn terrain_look(inst: &Instance, path: &str, kind: Kind, s: &mut Scene, room: &mut Room) -> Option<Approx> {
    let approx = |why, detail: String| Some(Approx { why, detail, asset: None });
    let too_much = || approx(Why::TerrainSkipped, "not drawn: the file holds more terrain than gate draws".into());
    let get = |name: &str| inst.properties.get(&rbx_dom_weak::ustr(name));
    let blob: &[u8] = match get("SmoothGrid") {
        Some(Variant::BinaryString(b)) => b.as_ref(),
        Some(Variant::SharedString(b)) => b.data(),
        _ => return None,
    };
    // A version and a size, and no chunks.
    if blob.len() <= 2 {
        return None;
    }
    match room.blobs.checked_sub(blob.len()) {
        Some(left) if room.triangles > 0 => room.blobs = left,
        _ => {
            room.triangles = 0;
            return too_much();
        }
    }
    let mut colors = match get("MaterialColors") {
        Some(Variant::MaterialColors(m)) => SlotColors::of_materials(m),
        _ => SlotColors::STUDIO,
    };
    for name in ["Materials", SLOTS_BESIDE] {
        let slots = match get(name) {
            Some(Variant::SharedString(b)) => terrain::read_slots(b.data()),
            Some(Variant::BinaryString(b)) => terrain::read_slots(b.as_ref()),
            _ => continue,
        };
        match slots {
            Ok(slots) => colors = colors.with(&slots),
            Err(e) => s.warnings.push(format!("{path}: gate can't read its material slots ({e}), so slots have their usual colours")),
        }
    }
    let made = made(blob, &colors, room.triangles);
    s.terrain.push(made.clone());
    let surface = match &*made {
        Ok(surface) if surface.pieces.is_empty() => return None,
        Ok(surface) => surface,
        Err(e) => {
            if e == terrain::TOO_MUCH {
                room.triangles = 0;
                return too_much();
            }
            return approx(Why::TerrainSkipped, format!("not drawn: {e}"));
        }
    };
    let draws = surface.pieces.len() * (std::mem::size_of::<Draw>() + path.len());
    let (Some(triangles), Some(draws)) = (room.triangles.checked_sub(surface.size()), room.draws.checked_sub(draws)) else {
        room.triangles = 0;
        return too_much();
    };
    (room.triangles, room.draws) = (triangles, draws);
    if !surface.unknown.is_empty() {
        let list: Vec<String> = surface.unknown.iter().map(u8::to_string).collect();
        s.warnings.push(format!("{path}: no colour for material slot {}: drawn grey", list.join(", ")));
    }
    let water = match prop(inst, "WaterColor") {
        Some(Variant::Color3(c)) => [c.r, c.g, c.b].map(|x| (x.clamp(0.0, 1.0) * 255.0).round() as u8),
        Some(Variant::Color3uint8(c)) => [c.r, c.g, c.b],
        _ => [12, 84, 92],
    };
    // Studio shows the surface of the clearest water too, and the ground under the darkest.
    let clear = float(inst, "WaterTransparency").filter(|t| t.is_finite()).unwrap_or(0.3).clamp(0.1, 0.9);
    s.draws.extend(surface.pieces.iter().map(|p| Draw {
        path: path.to_string(),
        class: inst.class.to_string(),
        shape: if p.water { Shape::Water } else { Shape::Terrain },
        mesh: p.mesh.clone(),
        scale: [1.0; 3],
        position: [0.0; 3],
        rotation: Mat3::IDENTITY.to_cols_array_2d(),
        color: if p.water { water } else { [255; 3] },
        vertex_colors: !p.water,
        material: 0,
        surface: None,
        skin: None,
        faces: vec![],
        transparency: if p.water { clear } else { 0.0 },
        cast_shadow: true,
        approximated: Some(Why::TerrainApprox),
    }));
    let [ground, wet] = surface.triangles();
    let count = |n: usize, what: &str| format!("{n} {what}{}", if n == 1 { "" } else { "s" });
    let mut detail = format!(
        "drawn from its voxels ({}, {}{}) with gate's own patterns for its materials: its shape follows Studio's as measured on a few materials (Rock is rougher there), and Studio's textures and soft edges, grass and the look of water aren't drawn as in Studio",
        count(surface.chunks, "chunk"),
        count(ground, "triangle"),
        if wet > 0 { format!(" and {wet} of water") } else { String::new() }
    );
    if inst.class != "Terrain" || kind == Kind::World {
        detail += if kind == Kind::World { "; it ends in a wall where the folder has no more boxes" } else { "; it ends in a wall where the region does" };
    }
    approx(Why::TerrainApprox, detail)
}

/// The scene of a loaded file, the decoder's warnings first in `warnings` (so they survive
/// dropping the `Loaded`). What the modes call.
pub fn scene_of(loaded: &crate::load::Loaded, opts: &SceneOptions) -> Scene {
    scene_with_refs(loaded, opts).0
}

/// Which instance each of a scene's `draws` and `approximations` is, in their order: paths
/// can repeat. For the window's explorer.
#[derive(Debug, Default)]
pub struct SceneRefs {
    pub draws: Vec<Ref>,
    pub approximations: Vec<Ref>,
}

/// [`scene_of`], and which instances it drew.
pub fn scene_with_refs(loaded: &crate::load::Loaded, opts: &SceneOptions) -> (Scene, SceneRefs) {
    let (mut s, refs) = scene_of_dom(&loaded.dom, loaded.kind, opts);
    let mut w = loaded.warnings.clone();
    w.append(&mut s.warnings);
    s.warnings = w;
    (s, refs)
}

/// The scene of a decoded file, and which instances it drew, without the decoder's warnings.
pub fn scene_of_dom(dom: &WeakDom, kind: Kind, opts: &SceneOptions) -> (Scene, SceneRefs) {
    let mut refs = SceneRefs::default();
    let s = build(dom, kind, opts, &mut refs);
    (s, refs)
}

/// Builds the scene of a decoded file.
pub fn build_scene(dom: &WeakDom, kind: Kind, opts: &SceneOptions) -> Scene {
    build(dom, kind, opts, &mut SceneRefs::default())
}

fn build(dom: &WeakDom, kind: Kind, opts: &SceneOptions, refs: &mut SceneRefs) -> Scene {
    let mut s = Scene { kind, ..Default::default() };
    if kind != Kind::Model {
        let service = dom.root().children().iter().filter_map(|r| dom.get_by_ref(*r)).find(|i| i.class == "Lighting");
        let (light, report, notes) = lighting_of(service);
        (s.light, s.lighting, s.notes) = (light, Some(report), notes);
    }
    let mut noted = BTreeSet::new();
    let mut room = Room::ALL;
    let mut meshes = Meshes::new(&opts.library);
    let mut hide_hit = vec![false; opts.hide.len()];
    // (ref, path, in drawing scope, hidden)
    let mut stack: Vec<(Ref, String, bool, bool)> = dom
        .root()
        .children()
        .iter()
        .rev()
        .filter_map(|r| {
            let inst = dom.get_by_ref(*r)?;
            let scope = kind == Kind::Model || inst.class == "Workspace";
            Some((*r, inst.name.clone(), scope, false))
        })
        .collect();
    while let Some((r, path, scope, hidden_above)) = stack.pop() {
        let Some(inst) = dom.get_by_ref(r) else { continue };
        let mut hidden = hidden_above;
        for (k, h) in opts.hide.iter().enumerate() {
            if *h == path {
                hidden = true;
                hide_hit[k] = true;
            }
        }
        s.counts.instances += 1;
        let class = inst.class.as_str();
        let drawable = scope && class != "Terrain" && is_a(class, "BasePart");
        let mut drew = false;
        // Studio shows no region that lies in a place; one in a model is what was asked for.
        if scope && !hidden && (class == "Terrain" || (class == "TerrainRegion" && kind == Kind::Model)) {
            if let Some(Approx { why, detail, .. }) = terrain_look(inst, &path, kind, &mut s, &mut room) {
                s.approximations.push(Approximation { path: path.clone(), class: class.to_string(), why, detail: Some(detail), asset: None, reason: None });
                drew = true;
                s.counts.approximated += 1;
            }
        }
        // A model has the fixed light: its sky and effects change nothing.
        if kind != Kind::Model && !hidden {
            noted.extend(note_of(dom, inst));
        }
        if scope && !hidden && is_a(class, "Light") {
            if let Some(lamp) = lamp_of(dom, inst) {
                s.lamps.push(lamp);
            }
        }
        if drawable {
            s.counts.parts += 1;
            let mut transparency = float(inst, "Transparency").unwrap_or(0.0).clamp(0.0, 1.0);
            let size = vec3(inst, "Size", Vec3::new(4.0, 1.0, 2.0));
            let clear = transparency >= 1.0;
            // A clear part's images still show.
            let seen = !hidden && (!clear || inst.children().iter().filter_map(|c| dom.get_by_ref(*c)).any(|c| is_a(c.class.as_str(), "Decal")));
            let look = if seen { look(dom, inst, size, &mut meshes) } else { None };
            let (look, bare) = match look {
                Some(l) if clear && l.faces.is_empty() => (None, l.approx.filter(|a| a.why == Why::DecalMissing || (a.why == Why::TextureMissing && l.shape != Shape::Mesh))),
                l => (l, None),
            };
            if let Some(Approx { why, detail, asset }) = bare {
                // Nothing to draw, but Studio shows an image here.
                s.approximations.push(Approximation { path: path.clone(), class: class.to_string(), why, detail: Some(detail), asset: asset.and_then(|a| a.0), reason: asset.map(|a| a.1) });
                s.counts.approximated += 1;
                drew = true;
            }
            if let Some(look) = look {
                let (look, material) = if clear { (look, 0) } else { with_material(look, inst) };
                if !clear && look.skin.is_none() && look.surface.is_none() && !materials::is_plain(material) {
                    *s.materials.entry(materials::name(material)).or_insert(0) += 1;
                }
                if class == "NegateOperation" {
                    // Studio shows a loose negate part see-through (and it's invisible in game),
                    // never as a solid block hiding what it cuts away.
                    transparency = transparency.max(NEGATE_TRANSPARENCY);
                }
                let (position, rotation) = cframe(inst);
                let why = look.approx.as_ref().map(|a| a.why);
                if let Some(Approx { why, detail, asset }) = look.approx {
                    s.approximations.push(Approximation { path: path.clone(), class: class.to_string(), why, detail: Some(detail), asset: asset.and_then(|a| a.0), reason: asset.map(|a| a.1) });
                    s.counts.approximated += 1;
                } else {
                    s.counts.drawn += 1;
                }
                let mut draw = Draw {
                    path: path.clone(),
                    class: class.to_string(),
                    shape: look.shape,
                    mesh: look.mesh,
                    scale: look.scale.to_array(),
                    position,
                    rotation,
                    color: if look.colors == Colors::Own { [255; 3] } else { color(inst) },
                    vertex_colors: look.colors != Colors::Nothing,
                    material,
                    skin: look.skin,
                    surface: look.surface,
                    faces: look.faces,
                    transparency,
                    cast_shadow: !matches!(prop(inst, "CastShadow"), Some(Variant::Bool(false))),
                    approximated: why,
                };
                draw.position = (Vec3::from(position) + draw.rotation_mat3() * look.offset).to_array();
                s.draws.push(draw);
                drew = true;
            }
        }
        refs.draws.resize(s.draws.len(), r);
        refs.approximations.resize(s.approximations.len(), r);
        if !drew {
            s.counts.not_drawn += 1;
            *s.not_drawn_totals.entry(class.to_string()).or_insert(0) += 1;
        }
        for c in inst.children().iter().rev() {
            if let Some(ci) = dom.get_by_ref(*c) {
                stack.push((*c, format!("{path}.{}", ci.name), scope, hidden));
            }
        }
    }
    for (k, hit) in hide_hit.iter().enumerate() {
        if !hit {
            s.warnings.push(format!("--hide {}: no instance at that path", opts.hide[k]));
        }
    }
    s.notes.extend(noted);
    if s.materials.contains_key("Neon") {
        s.notes.push("Neon's glow around it isn't drawn".into());
    }
    if ["Metal", "DiamondPlate", "Foil"].iter().any(|m| s.materials.contains_key(m)) {
        s.notes.push("metal mirrors a plain sky, not what stands around it".into());
    }
    if !s.lamps.is_empty() {
        s.notes.push("lights shine through walls: their shadows aren't drawn, nor the Soft style's wider, blurred light".into());
    }
    if s.lighting.as_ref().is_some_and(|l| l.raised) {
        s.notes.push("the place is so dark that gate adds light to it, so the picture can be read".into());
    }
    if s.lighting.as_ref().is_some_and(|l| l.lit_by == Some("moon")) {
        s.notes.push("the night sky is drawn lighter than Studio's".into());
    }
    s.assets = opts.library.tally(&meshes.used);
    s.bounds = Bounds::from_points(s.draws.iter().flat_map(|d| d.corners()));
    let ground = |d: &Draw| matches!(d.shape, Shape::Terrain | Shape::Water);
    if s.draws.iter().any(ground) {
        s.parts = Bounds::from_points(s.draws.iter().filter(|d| !ground(d) && d.class != "SpawnLocation").flat_map(|d| d.corners()));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::load::{load_bytes, Format};
    use crate::filemesh::{files, tests as filemesh_tests};
    use crate::mesh::Vertex;
    use crate::picture::{tests::four_corners, Picture};
    use rbx_dom_weak::types::{CFrame, Color3, Color3uint8, Content, ContentId, Enum, Matrix3, Vector2, Vector3};
    use rbx_dom_weak::InstanceBuilder;

    fn shape_value(name: &str) -> u32 {
        *db().enums.get("PartType").unwrap().items.get(name).unwrap()
    }

    fn part(class: &str, name: &str, pos: (f32, f32, f32), size: (f32, f32, f32)) -> InstanceBuilder {
        InstanceBuilder::new(class)
            .with_name(name)
            .with_property("Size", Vector3::new(size.0, size.1, size.2))
            .with_property("CFrame", CFrame::new(Vector3::new(pos.0, pos.1, pos.2), Matrix3::identity()))
            .with_property("Color", Color3uint8::new(10, 20, 30))
    }

    fn uri(id: u64) -> Content {
        Content::from(format!("rbxassetid://{id}"))
    }

    fn decal(face: &str, image: u64) -> InstanceBuilder {
        InstanceBuilder::new("Decal").with_property("TextureContent", uri(image)).with_property("Face", Enum::from_u32(item("NormalId", face)))
    }

    /// [`one_model`] with these assets at hand.
    fn with_assets(assets: Vec<(u64, Vec<u8>)>, f: impl FnOnce(&mut WeakDom, Ref)) -> Scene {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let top = dom.root_ref();
        let m = dom.insert(top, InstanceBuilder::new("Model").with_name("M"));
        f(&mut dom, m);
        let l = load_bytes(&write(&dom, &[m])).unwrap();
        let library = Library::by_hand();
        assets.into_iter().for_each(|(id, b)| library.put(id, Ok(b)));
        build_scene(&l.dom, l.kind, &SceneOptions { library: Arc::new(library), ..Default::default() })
    }

    /// A box from 0 to (2, 4, 2): off its own middle, as a mesh can be.
    fn corner_box() -> Vec<u8> {
        let b = unit(Shape::Block);
        let v = b.vertices.iter().map(|v| Vertex { pos: ((Vec3::from(v.pos) + 0.5) * Vec3::new(2., 4., 2.)).to_array(), ..*v }).collect();
        files::v2(&TriMesh::new(v, b.indices.clone()))
    }

    fn mesh_part(name: &str, size: (f32, f32, f32)) -> InstanceBuilder {
        part("MeshPart", name, (10.0, 0.0, 0.0), size).with_property("MeshContent", uri(1))
    }

    fn bounds_of(d: &Draw) -> ([f32; 3], [f32; 3]) {
        let b = Bounds::from_points(d.corners()).unwrap();
        (b.min, b.max)
    }

    #[test]
    fn scene_mesh_parts_scale_about_the_meshs_own_origin() {
        let s = with_assets(vec![(1, corner_box()), (2, four_corners(8))], |dom, m| {
            dom.insert(m, mesh_part("AsMade", (2., 4., 2.)).with_property("InitialSize", Vector3::new(2., 4., 2.)));
            dom.insert(m, mesh_part("Bigger", (4., 4., 6.)).with_property("InitialSize", Vector3::new(2., 4., 2.)).with_property("TextureContent", uri(2)));
            // Without an InitialSize: the mesh's own size.
            dom.insert(m, mesh_part("NoInitial", (4., 4., 6.)));
            dom.insert(m, mesh_part("Both", (2., 4., 2.)).with_property("DoubleSided", true));
            dom.insert(m, mesh_part("Old", (2., 4., 2.)).with_property("TextureID", ContentId::from("http://www.roblox.com/asset/?id=2")));
            dom.insert(m, mesh_part("Damaged", (2., 4., 2.)).with_property("InitialSize", Vector3::new(1e-30, 4., 2.)));
        });
        assert_eq!(bounds_of(&s.draws[0]), ([10., 0., 0.], [12., 4., 2.]), "from the part's middle, not around it");
        for k in [1, 2] {
            assert_eq!(bounds_of(&s.draws[k]), ([10., 0., 0.], [14., 4., 6.]), "{k}");
        }
        assert!(s.draws[..5].iter().all(|d| d.shape == Shape::Mesh && d.approximated.is_none()));
        assert!(Arc::ptr_eq(&s.draws[0].mesh, &s.draws[1].mesh), "read once");
        assert_eq!(s.draws.iter().map(|d| d.skin.is_some()).collect::<Vec<_>>(), [false, true, false, false, true, false]);
        assert_eq!(s.draws[3].mesh.indices.len(), 2 * s.draws[0].mesh.indices.len());
        assert_eq!((s.draws[5].shape, s.draws[5].approximated), (Shape::Block, Some(Why::MeshAsBox)));
        assert!(s.approximations[0].detail.as_ref().unwrap().contains("damaged"), "{:?}", s.approximations);
        assert_eq!((s.assets.drawn, s.assets.missing.len()), (2, 0));
    }

    #[test]
    fn scene_mesh_parts_name_what_they_go_without() {
        let s = with_assets(vec![(1, corner_box())], |dom, m| {
            dom.insert(m, mesh_part("NoMesh", (2., 2., 2.)).with_property("MeshContent", uri(404)));
            dom.insert(m, mesh_part("NoImage", (2., 2., 2.)).with_property("TextureContent", uri(405)));
            let a = dom.insert(m, mesh_part("Appearance", (2., 2., 2.)));
            dom.insert(a, InstanceBuilder::new("SurfaceAppearance"));
            let d = dom.insert(m, mesh_part("Decal", (2., 2., 2.)));
            dom.insert(d, decal("Front", 406));
            dom.insert(m, mesh_part("Made", (2., 2., 2.)).with_property("MeshContent", Content::none()));
        });
        let got: Vec<_> = s.approximations.iter().map(|a| (a.path.as_str(), a.why, a.asset, a.reason)).collect();
        let no = Some(Missing::NotCached);
        assert_eq!(
            got,
            [
                ("M.NoMesh", Why::MeshAsBox, Some(404), no),
                ("M.NoImage", Why::TextureMissing, Some(405), no),
                ("M.Appearance", Why::MaterialApprox, None, None),
                ("M.Decal", Why::DecalMissing, Some(406), no),
                ("M.Made", Why::MeshAsBox, None, None)
            ]
        );
        assert_eq!(s.draws[1].shape, Shape::Mesh, "the mesh is drawn without its image");
        let j = serde_json::to_value(s.report("m.rbxm")).unwrap();
        assert_eq!(j["assets"], serde_json::json!({"drawn": 1, "fetched": 0, "missing": {"notCached": [404, 405, 406]}, "missingTotals": {"notCached": 3}}));
        assert_eq!((&j["approximated"][0]["asset"], &j["approximated"][0]["reason"]), (&404.into(), &"notCached".into()));
        assert!(j["approximated"][2].get("asset").is_none());
        assert_eq!(s.counts.drawn + s.counts.approximated + s.counts.not_drawn, s.counts.instances);
    }

    #[test]
    fn scene_file_meshes_ignore_the_parts_size() {
        let file_mesh = |id: u64, k: [f32; 3]| mesh_child("SpecialMesh", k, [0., 1., 0.]).with_property("MeshType", Enum::from_u32(item("MeshType", "FileMesh"))).with_property("MeshContent", uri(id));
        let s = with_assets(vec![(1, corner_box()), (2, four_corners(8))], |dom, m| {
            for (name, mesh) in [
                ("Plain", file_mesh(1, [1.; 3])),
                ("Scaled", file_mesh(1, [2., 1., 1.]).with_property("TextureContent", uri(2)).with_property("VertexColor", Vector3::new(1., 0.5, 2.))),
                ("Negative", file_mesh(1, [-1., 1., 1.])),
                ("Missing", file_mesh(9, [1.; 3])),
                ("Damaged", file_mesh(1, [f32::NAN, 1., 1.])),
            ] {
                let p = dom.insert(m, part("Part", name, (0., 0., 0.), (9., 9., 9.)));
                dom.insert(p, mesh);
            }
        });
        assert_eq!(bounds_of(&s.draws[0]), ([0., 1., 0.], [2., 5., 2.]), "as made, moved by Offset");
        assert_eq!(bounds_of(&s.draws[1]), ([0., 1., 0.], [4., 5., 2.]));
        assert_eq!(s.draws[1].skin.as_ref().unwrap().color, [1., 0.5, 2.]);
        let got: Vec<_> = s.draws.iter().map(|d| (d.shape, d.approximated)).collect();
        let approx = Some(Why::SpecialMeshApprox);
        assert_eq!(got, [(Shape::Mesh, None), (Shape::Mesh, None), (Shape::Mesh, None), (Shape::Block, approx), (Shape::Block, approx)]);
        assert_eq!((s.approximations[0].asset, s.approximations[0].reason), (Some(9), Some(Missing::NotCached)));
        assert_eq!(bounds_of(&s.draws[2]), ([-2., 1., 0.], [0., 5., 2.]), "mirrored");
        assert_eq!(bounds_of(&s.draws[3]), ([-4.5; 3], [4.5; 3]));
    }

    #[test]
    fn scene_decals_and_textures_go_on_their_faces() {
        let texture = |u: f32, v: f32| {
            InstanceBuilder::new("Texture")
                .with_property("TextureContent", uri(7))
                .with_property("Face", Enum::from_u32(item("NormalId", "Front")))
                .with_property("StudsPerTileU", u)
                .with_property("StudsPerTileV", v)
                .with_property("OffsetStudsU", 1f32)
                .with_property("OffsetStudsV", 0.5f32)
        };
        let s = with_assets(vec![(7, four_corners(8)), (8, four_corners(4))], |dom, m| {
            let a = dom.insert(m, part("Part", "A", (0., 0., 0.), (4., 6., 10.)));
            dom.insert(a, decal("Front", 7).with_property("ZIndex", 3i32).with_property("Color3", Color3::new(1., 0.5, 0.)).with_property("Transparency", 0.25f32));
            dom.insert(a, decal("Front", 8));
            dom.insert(a, decal("Top", 8).with_property("Transparency", 1f32));
            let b = dom.insert(m, part("Part", "B", (0., 0., 0.), (4., 6., 10.)));
            dom.insert(b, texture(2., 3.));
            let head = dom.insert(m, part("Part", "Head", (0., 0., 0.), (2., 2., 2.)));
            dom.insert(head, special("Head", [1.; 3]));
            dom.insert(head, decal("Front", 7));
            // Studio draws one only on the front.
            dom.insert(head, decal("Back", 999));
            // A part nobody sees, with a sign on it, and one whose sign is missing.
            let clear = dom.insert(m, part("Part", "Clear", (0., 0., 0.), (4., 6., 10.)).with_property("Transparency", 1f32));
            dom.insert(clear, decal("Back", 7));
            let gone = dom.insert(m, part("Part", "Gone", (0., 0., 0.), (4., 6., 10.)).with_property("Transparency", 1f32));
            dom.insert(gone, decal("Back", 9));
            let turned = dom.insert(m, part("Part", "Turned", (0., 0., 0.), (4., 6., 10.)));
            dom.insert(turned, decal("Back", 7).with_property("UVScale", Vector2::new(2., 1.)));
        });
        let names: Vec<_> = s.draws.iter().map(|d| (d.path.as_str(), d.faces.len(), d.approximated)).collect();
        assert_eq!(names, [("M.A", 2, None), ("M.B", 1, None), ("M.Head", 1, None), ("M.Clear", 1, None), ("M.Turned", 1, Some(Why::DecalMissing))]);
        let [below, above] = &s.draws[0].faces[..] else { panic!() };
        assert_eq!((below.picture.levels[0].width, above.picture.levels[0].width), (4, 8), "by ZIndex");
        assert_eq!((above.color, above.transparency, above.tiles), ([1., 0.5, 0.], 0.25, None));
        assert_eq!(s.draws[1].faces[0].tiles, Some([2., 2., 0.5, 0.5 / 3.]), "4 by 6 studs");
        assert!(Arc::ptr_eq(&s.draws[1].faces[0].picture, &above.picture), "one image, however often it is used");
        assert_eq!(s.draws[3].transparency, 1.0);
        let got: Vec<_> = s.approximations.iter().map(|a| (a.path.as_str(), a.why, a.asset)).collect();
        assert_eq!(got, [("M.Gone", Why::DecalMissing, Some(9)), ("M.Turned", Why::DecalMissing, None)]);
        assert_eq!(s.assets.missing, BTreeMap::from([(Missing::NotCached, vec![9])]));
        assert_eq!(s.counts.drawn + s.counts.approximated + s.counts.not_drawn, s.counts.instances);
        let _: &Picture = &below.picture;
    }

    /// On a MeshPart over the whole mesh, on a union over the face's own triangles; tiles count
    /// from the middle. And which one is on top (S11).
    #[test]
    fn scene_decals_on_meshes_and_their_order() {
        use crate::solid::holder::{cuboid, holder};
        // Two boxes side by side, one lower: their Fronts reach all edges but the top right.
        let mut faces = cuboid([-2., -1., -1.], [0., 1., 1.], [1.; 3]);
        faces.extend(cuboid([0., -1., 0.], [2., 0., 1.], [1.; 3]));
        let blob = holder(&faces);
        let texture = |image: u64| InstanceBuilder::new("Texture").with_property("TextureContent", uri(image)).with_property("Face", Enum::from_u32(item("NormalId", "Front")));
        let s = with_assets(vec![(1, corner_box()), (7, four_corners(8)), (8, four_corners(4))], |dom, m| {
            let p = dom.insert(m, mesh_part("Mesh", (2., 4., 6.)).with_property("InitialSize", Vector3::new(2., 4., 2.)));
            dom.insert(p, decal("Right", 7));
            dom.insert(p, texture(8).with_property("StudsPerTileU", 1f32).with_property("StudsPerTileV", 3f32).with_property("OffsetStudsU", 0.25f32));
            let u = dom.insert(m, union("UnionOperation", "U", blob, true).with_property("Size", Vector3::new(4., 2., 2.)).with_property("InitialSize", Vector3::new(4., 2., 2.)));
            dom.insert(u, decal("Left", 7));
            dom.insert(u, decal("Front", 999));
            let order = dom.insert(m, part("Part", "Order", (0., 0., 0.), (4., 4., 4.)));
            for (image, z, tiled) in [(7, 1, false), (8, 1, true), (8, 1, false), (7, 2, true), (8, -1, false)] {
                dom.insert(order, if tiled { texture(image) } else { decal("Front", image) }.with_property("ZIndex", z));
            }
        });
        let [mesh, u, order] = &s.draws[..] else { panic!() };
        let sheet = |d: &Draw, k: usize| d.faces[k].sheet.clone().unwrap();
        assert_eq!((mesh.faces.len(), sheet(mesh, 0).indices.len()), (2, 6), "its own two triangles");
        assert_eq!(mesh.faces[0].tiles, Some([2., 4. / 3., 0.25 - 1., -2. / 3.]), "the Texture is below");
        assert_eq!((u.faces.len(), u.approximated), (1, Some(Why::DecalMissing)));
        let sides: Vec<[f32; 2]> = sheet(u, 0).vertices.iter().map(|v| v.uv).collect();
        assert!(sides.contains(&[0., 0.]) && sides.contains(&[1., 1.]), "{sides:?}");
        let got: Vec<_> = order.faces.iter().map(|f| (f.picture.levels[0].width, f.tiles.is_some())).collect();
        assert_eq!(got, [(4, false), (4, true), (8, false), (4, false), (8, true)]);
        // Too many triangles: named, not drawn.
        let library = Library::off();
        let mut meshes = Meshes { room: [0, 100, 40], ..Meshes::new(&library) };
        let block = unit(Shape::Block);
        assert!(matches!(meshes.sheet(&block, "Front", true), Ok(Some(_))));
        assert!(matches!(meshes.sheet(&block, "Front", true), Ok(Some(_))), "found again for free");
        assert!(meshes.sheet(&block, "Back", true).is_err());
    }

    #[test]
    fn scene_old_unions_come_from_their_asset() {
        let s = with_assets(vec![(5, filemesh_tests::union_file())], |dom, m| {
            let old = |name: &str, id: u64| part("UnionOperation", name, (0., 0., 0.), (8., 4., 1.)).with_property("Content", uri(id));
            dom.insert(m, old("Here", 5).with_property("UsePartColor", true));
            dom.insert(m, old("OwnColors", 5));
            dom.insert(m, old("Missing", 6));
        });
        let got: Vec<_> = s.draws.iter().map(|d| (d.shape, d.color, d.vertex_colors, d.approximated)).collect();
        assert_eq!(got, [(Shape::Mesh, [10, 20, 30], false, None), (Shape::Mesh, [255; 3], true, None), (Shape::Block, [10, 20, 30], false, Some(Why::UnionAsBox))]);
        assert_eq!((s.draws[0].scale, s.approximations[0].asset), ([2., 1., 1.], Some(6)));
    }

    /// 90 degrees about Y as Roblox's CFrame.Angles(0, math.pi/2, 0): rows of R_y.
    fn ry90() -> Matrix3 {
        Matrix3::new(Vector3::new(0., 0., 1.), Vector3::new(0., 1., 0.), Vector3::new(-1., 0., 0.))
    }

    fn write(dom: &WeakDom, roots: &[Ref]) -> Vec<u8> {
        let mut out = vec![];
        rbx_binary::to_writer(&mut out, dom, roots).unwrap();
        out
    }

    /// A model: Root (Model) > one Part of each shape, a WedgePart, CornerWedgePart, TrussPart,
    /// a nested Model > Inner (rotated) + a half transparent part + an invisible one, a MeshPart,
    /// a UnionOperation, a Script.
    fn fixture() -> Vec<u8> {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let top = dom.root_ref();
        let m = dom.insert(top, InstanceBuilder::new("Model").with_name("Root"));
        for (k, s) in ["Block", "Ball", "Cylinder", "Wedge", "CornerWedge"].iter().enumerate() {
            dom.insert(m, part("Part", s, (k as f32 * 10.0, 0.0, 0.0), (4.0, 2.0, 3.0)).with_property("Shape", Enum::from_u32(shape_value(s))));
        }
        dom.insert(m, part("WedgePart", "W", (0.0, 10.0, 0.0), (2.0, 2.0, 2.0)));
        dom.insert(m, part("CornerWedgePart", "CW", (0.0, 20.0, 0.0), (2.0, 2.0, 2.0)));
        dom.insert(m, part("TrussPart", "T", (0.0, 30.0, 0.0), (2.0, 10.0, 2.0)));
        let inner = dom.insert(m, InstanceBuilder::new("Model").with_name("Nested"));
        dom.insert(
            inner,
            part("Part", "Inner", (0.0, 0.0, 50.0), (8.0, 1.0, 2.0)).with_property("CFrame", CFrame::new(Vector3::new(0.0, 0.0, 50.0), ry90())),
        );
        dom.insert(inner, part("Part", "Glass", (0.0, 0.0, -5.0), (1.0, 1.0, 1.0)).with_property("Transparency", 0.5f32));
        dom.insert(inner, part("Part", "Ghost", (0.0, 0.0, -500.0), (1.0, 1.0, 1.0)).with_property("Transparency", 1.0f32));
        dom.insert(m, part("MeshPart", "Mesh", (0.0, -10.0, 0.0), (3.0, 3.0, 3.0)));
        let u = dom.insert(m, part("UnionOperation", "Union", (0.0, -20.0, 0.0), (3.0, 3.0, 3.0)));
        dom.insert(u, InstanceBuilder::new("Script").with_name("Spin"));
        write(&dom, &[m])
    }

    #[test]
    fn scene_refs_name_the_instance_of_each_draw_and_approximation() {
        let l = load_bytes(&fixture()).unwrap();
        let (s, refs) = scene_with_refs(&l, &SceneOptions::default());
        let name = |r: &Ref| l.dom.get_by_ref(*r).unwrap().name.as_str();
        let last = |p: &str| p.rsplit('.').next().unwrap().to_string();
        assert_eq!(refs.draws.iter().map(name).collect::<Vec<_>>(), s.draws.iter().map(|d| last(&d.path)).collect::<Vec<_>>());
        assert_eq!(refs.approximations.iter().map(name).collect::<Vec<_>>(), s.approximations.iter().map(|a| last(&a.path)).collect::<Vec<_>>());
    }

    #[test]
    fn scene_builds_every_shape_with_counts_and_order() {
        let l = load_bytes(&fixture()).unwrap();
        assert_eq!((l.format, l.kind), (Format::Binary, Kind::Model));
        let s = build_scene(&l.dom, l.kind, &SceneOptions::default());
        let names: Vec<(&str, Shape, Option<Why>)> = s.draws.iter().map(|d| (d.path.as_str(), d.shape, d.approximated)).collect();
        assert_eq!(
            names,
            vec![
                ("Root.Block", Shape::Block, None),
                ("Root.Ball", Shape::Ball, None),
                ("Root.Cylinder", Shape::Cylinder, None),
                ("Root.Wedge", Shape::Wedge, None),
                ("Root.CornerWedge", Shape::CornerWedge, None),
                ("Root.W", Shape::Wedge, None),
                ("Root.CW", Shape::CornerWedge, None),
                ("Root.T", Shape::Truss, None),
                ("Root.Nested.Inner", Shape::Block, None),
                ("Root.Nested.Glass", Shape::Block, None),
                ("Root.Mesh", Shape::Block, Some(Why::MeshAsBox)),
                ("Root.Union", Shape::Block, Some(Why::UnionAsBox)),
            ]
        );
        // Root, 8 parts, Nested, Inner, Glass, Ghost, Mesh, Union, Spin.
        assert_eq!(s.counts, Counts { instances: 16, parts: 13, drawn: 10, approximated: 2, not_drawn: 4 });
        assert_eq!(s.counts.drawn + s.counts.approximated + s.counts.not_drawn, s.counts.instances);
        let nd: Vec<(&str, u64)> = s.not_drawn_totals.iter().map(|(k, v)| (k.as_str(), *v)).collect();
        assert_eq!(nd, vec![("Model", 2), ("Part", 1), ("Script", 1)]);
        let glass = s.draws.iter().find(|d| d.path.ends_with("Glass")).unwrap();
        assert_eq!((glass.transparency, glass.color), (0.5, [10, 20, 30]));

        let r = s.report("root.rbxm");
        let j = serde_json::to_value(&r).unwrap();
        assert_eq!(j["kind"], "model");
        assert_eq!(j["counts"], serde_json::json!({"instances": 16, "parts": 13, "drawn": 10, "approximated": 2, "notDrawn": 4}));
        assert_eq!(j["approximatedTotals"], serde_json::json!({"meshAsBox": 1, "unionAsBox": 1}));
        assert_eq!(j["approximated"][0]["why"], "meshAsBox");
        assert_eq!(j["approximated"][1]["path"], "Root.Union");
        assert!(j["approximated"][1]["detail"].as_str().unwrap().contains("the file doesn't hold its mesh"), "{j}");
        assert_eq!(j["notDrawnTotals"]["Script"], 1);
        assert!(j.get("shots").is_none() && j.get("adapter").is_none());
        // Same file, same JSON.
        let again = build_scene(&load_bytes(&fixture()).unwrap().dom, Kind::Model, &SceneOptions::default());
        assert_eq!(serde_json::to_string(&again).unwrap(), serde_json::to_string(&s).unwrap());
    }

    #[test]
    fn scene_rotated_cframe_bounds() {
        let l = load_bytes(&fixture()).unwrap();
        let s = build_scene(&l.dom, l.kind, &SceneOptions::default());
        let inner = s.draws.iter().find(|d| d.path == "Root.Nested.Inner").unwrap();
        // Its local X (length 8) now runs along world -Z; R_y(90) takes +X to -Z.
        let right = inner.rotation_mat3() * Vec3::X;
        assert!((right - Vec3::new(0., 0., -1.)).length() < 1e-5, "{right}");
        let b = s.bounds_under("Root.Nested.Inner").unwrap();
        assert_eq!(b.min, [-1.0, -0.5, 46.0]);
        assert_eq!(b.max, [1.0, 0.5, 54.0]);
        // Nested covers Inner and Glass; Ghost (invisible) doesn't count.
        let n = s.bounds_under("Root.Nested").unwrap();
        assert_eq!((n.min[2], n.max[2]), (-5.5, 54.0));
        assert!(s.bounds_under("Root.Nest").is_none(), "prefix of a name isn't a path");
        let all = s.bounds.unwrap();
        assert_eq!(all.max[1], 35.0); // truss top
        assert_eq!(all.min[1], -21.5); // union bottom
        // A model matrix maps the unit box onto the part: (0.5, 0, 0) -> the +X end of a 4-stud block.
        let block = &s.draws[0];
        assert_eq!(block.model_matrix().transform_point3(Vec3::new(0.5, 0.0, 0.0)), Vec3::new(2.0, 0.0, 0.0));
    }

    #[test]
    fn scene_hide_paths_and_place_scope() {
        let l = load_bytes(&fixture()).unwrap();
        let opts = SceneOptions { hide: vec!["Root.Nested".into(), "Root.Nope".into()], ..Default::default() };
        let s = build_scene(&l.dom, l.kind, &opts);
        assert!(s.draws.iter().all(|d| !d.path.starts_with("Root.Nested")));
        assert_eq!(s.counts.drawn + s.counts.approximated + s.counts.not_drawn, s.counts.instances);
        assert_eq!(s.warnings, vec!["--hide Root.Nope: no instance at that path".to_string()]);
        // Decoder warnings come first and outlive the Loaded.
        let mut l = l;
        l.warnings.push("Unsupported prop type X, skipping property".into());
        let s = scene_of(&l, &opts);
        drop(l);
        assert_eq!(s.warnings[0], "Unsupported prop type X, skipping property");
        assert_eq!(s.report("f.rbxm").warnings.len(), 2);

        // A place draws only under Workspace.
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let top = dom.root_ref();
        let ws = dom.insert(top, InstanceBuilder::new("Workspace").with_name("Workspace"));
        dom.insert(ws, part("Part", "Floor", (0.0, 0.0, 0.0), (10.0, 1.0, 10.0)));
        dom.insert(ws, InstanceBuilder::new("Terrain").with_name("Terrain"));
        let ss = dom.insert(top, InstanceBuilder::new("ServerStorage").with_name("ServerStorage"));
        dom.insert(ss, part("Part", "Stored", (0.0, 0.0, 0.0), (1.0, 1.0, 1.0)));
        let bytes = write(&dom, &[ws, ss]);
        let p = load_bytes(&bytes).unwrap();
        assert_eq!(p.kind, Kind::Place);
        let s = build_scene(&p.dom, p.kind, &SceneOptions::default());
        assert_eq!(s.draws.iter().map(|d| d.path.as_str()).collect::<Vec<_>>(), vec!["Workspace.Floor"]);
        assert_eq!(s.counts, Counts { instances: 5, parts: 1, drawn: 1, approximated: 0, not_drawn: 4 });
        assert_eq!(s.not_drawn_totals.get("Terrain"), Some(&1));
        assert_eq!(s.not_drawn_totals.get("Part"), Some(&1));
    }

    fn terrain(class: &str, blob: Vec<u8>) -> InstanceBuilder {
        InstanceBuilder::new(class).with_name("Terrain").with_property("SmoothGrid", Variant::BinaryString(blob.into()))
    }

    fn place(parts: Vec<InstanceBuilder>) -> crate::load::Loaded {
        let ws = InstanceBuilder::new("Workspace").with_name("Workspace").with_children(parts);
        let dom = WeakDom::new(InstanceBuilder::new("DataModel").with_child(ws));
        load_bytes(&write(&dom, dom.root().children())).unwrap()
    }

    /// A part with a light in it, and the lamp it makes.
    fn lamp(class: &str, props: Vec<(&'static str, Variant)>, at: CFrame) -> Option<Lamp> {
        let light = props.into_iter().fold(InstanceBuilder::new(class), |l, (k, v)| l.with_property(k, v));
        let p = part("Part", "P", (0.0, 0.0, 0.0), (2.0, 4.0, 6.0)).with_property("CFrame", at).with_child(light);
        let s = build_scene(&place(vec![p]).dom, Kind::Place, &SceneOptions::default());
        assert!(s.lamps.len() <= 1);
        s.lamps.first().copied()
    }

    #[test]
    fn scene_lights_shine_from_their_part() {
        let plain = CFrame::new(Vector3::new(1., 2., 3.), Matrix3::identity());
        let l = lamp("PointLight", vec![("Range", 8.0f32.into()), ("Brightness", 2.0f32.into()), ("Color", Color3::new(1., 0., 0.).into())], plain).unwrap();
        assert_eq!((l.at, l.range, l.color, l.cone), (Vec3::new(1., 2., 3.), 8., Vec3::new(2., 0., 0.), None));
        let face = |f: &str| ("Face", Variant::Enum(Enum::from_u32(item("NormalId", f))));
        // Every face, on a part turned a quarter about Y: its own -Z looks along world -X.
        let turned = CFrame::new(Vector3::new(0., 0., 0.), Matrix3::new(Vector3::new(0., 0., 1.), Vector3::new(0., 1., 0.), Vector3::new(-1., 0., 0.)));
        for (f, to, far) in [("Front", -Vec3::X, 3.), ("Back", Vec3::X, 3.), ("Right", -Vec3::Z, 1.), ("Left", Vec3::Z, 1.), ("Top", Vec3::Y, 2.), ("Bottom", -Vec3::Y, 2.)] {
            let spot = lamp("SpotLight", vec![face(f), ("Angle", 60.0f32.into())], turned).unwrap();
            let c = spot.cone.unwrap();
            assert_eq!((c.dir, c.angle, c.face, spot.at), (to, 60., [Vec3::ZERO; 2], Vec3::ZERO), "{f}");
            let wide = lamp("SurfaceLight", vec![face(f)], turned).unwrap();
            assert_eq!((wide.at, wide.cone.unwrap().dir), (to * far, to), "{f}");
            let sides: Vec3 = wide.cone.unwrap().face.iter().map(|v| v.abs()).sum();
            assert_eq!(sides + to.abs() * far, Vec3::new(3., 2., 1.), "{f}: half the part each way");
        }
        for off in [("Enabled", Variant::Bool(false)), ("Brightness", 0.0f32.into()), ("Range", 0.0f32.into()), ("Range", f32::NAN.into()), ("Color", Color3::new(0., 0., 0.).into())] {
            assert_eq!(lamp("PointLight", vec![off.clone()], plain), None, "{off:?}");
        }
    }

    #[test]
    fn scene_lights_in_attachments_count_and_hidden_ones_dont() {
        let spot = || InstanceBuilder::new("PointLight");
        let held = InstanceBuilder::new("Attachment").with_property("CFrame", CFrame::new(Vector3::new(0., 5., 0.), Matrix3::identity())).with_child(spot());
        // An unseen part's light still shines; one in a Folder or outside Workspace has nowhere to.
        let unseen = part("Part", "Unseen", (0., 1., 0.), (1., 1., 1.)).with_property("Transparency", 1.0f32).with_child(spot()).with_child(held);
        let l = place(vec![unseen, InstanceBuilder::new("Folder").with_child(spot())]);
        let s = build_scene(&l.dom, l.kind, &SceneOptions::default());
        assert_eq!(s.lamps.iter().map(|l| l.at.y).collect::<Vec<_>>(), [1., 6.]);
        // Lights are no shape: counted as not drawn, shining or not, so the totals add up.
        assert_eq!(s.not_drawn_totals.get("PointLight"), Some(&3));
        assert_eq!(s.not_drawn_totals.values().sum::<u64>(), s.counts.not_drawn);
        assert!(s.notes.iter().any(|n| n.contains("shine through walls")));
        let j = serde_json::to_value(s.report("p.rbxl")).unwrap();
        assert_eq!(j["lights"], serde_json::json!({"count": 2, "atOnce": 64, "over": 0, "shadows": false}));
        let hidden = build_scene(&l.dom, l.kind, &SceneOptions { hide: vec!["Workspace.Unseen".into()], ..Default::default() });
        assert!(hidden.lamps.is_empty());
    }

    #[test]
    fn scene_places_have_their_own_light_and_models_the_fixed_one() {
        let with = |class: &str, l: InstanceBuilder| {
            let top = InstanceBuilder::new(class).with_name(class).with_child(part("Part", "P", (0., 0., 0.), (1., 1., 1.)));
            let dom = WeakDom::new(InstanceBuilder::new("DataModel").with_child(top).with_child(l));
            let l = load_bytes(&write(&dom, dom.root().children())).unwrap();
            build_scene(&l.dom, l.kind, &SceneOptions::default())
        };
        let lighting = || InstanceBuilder::new("Lighting").with_property("TimeOfDay", "06:30:00").with_property("GeographicLatitude", 23.5f32);
        let s = with("Workspace", lighting());
        let r = s.lighting.clone().unwrap();
        assert_eq!((r.clock_time, r.latitude, r.lit_by, r.from), (Some(6.5), Some(23.5), Some("sun"), "place"));
        assert!(s.light.place && s.light.dir.x > 0.9 && s.light.dir.y > 0.1);
        // What shapes the whole picture and isn't drawn is said once.
        let s = with("Workspace", lighting().with_property("ColorShift_Top", Color3::new(1., 0., 0.)).with_child(InstanceBuilder::new("Atmosphere")).with_child(InstanceBuilder::new("BloomEffect")));
        for word in ["Atmosphere", "BloomEffect", "ColorShift"] {
            assert_eq!(s.notes.iter().filter(|n| n.contains(word)).count(), 1, "{word}: {:?}", s.notes);
        }
        // Kept anywhere but where Studio takes them from, they change nothing.
        let stored = InstanceBuilder::new("Folder").with_child(InstanceBuilder::new("Atmosphere")).with_child(InstanceBuilder::new("BloomEffect")).with_child(InstanceBuilder::new("Sky"));
        let s = with("Workspace", lighting().with_child(stored));
        assert!(s.notes.is_empty(), "{:?}", s.notes);
        // Nothing said: Studio's Baseplate.
        let s = build_scene(&place(vec![]).dom, Kind::Place, &SceneOptions::default());
        assert_eq!(s.lighting.unwrap().clock_time, Some(14.5));
        assert_eq!(s.notes.iter().filter(|n| n.contains("new Baseplate")).count(), 1, "{:?}", s.notes);
        let s = with("Workspace", InstanceBuilder::new("Lighting"));
        assert!(s.notes.iter().any(|n| n.contains("new Baseplate")), "{:?}", s.notes);
        assert!(!with("Workspace", lighting()).notes.iter().any(|n| n.contains("Baseplate")));
        let s = with_assets(vec![], |dom, m| {
            dom.insert(m, part("Part", "P", (0., 0., 0.), (1., 1., 1.)));
        });
        assert_eq!((s.light, s.lighting.is_none()), (Light::model(), true));
        assert_eq!(serde_json::to_value(s.report("m.rbxm")).unwrap()["lighting"], serde_json::json!({"from": "fixed", "raised": false}));
    }

    #[test]
    fn scene_materials_are_counted_and_only_what_differs_is_approximated() {
        let of = |name: &str| Variant::Enum(Enum::from_u32(item("Material", name)));
        let s = with_assets(vec![(1, corner_box()), (2, four_corners(8))], |dom, m| {
            for (name, material) in [("A", "Brick"), ("B", "Brick"), ("C", "Neon"), ("D", "SmoothPlastic"), ("E", "ForceField")] {
                dom.insert(m, part("Part", name, (0., 0., 0.), (1., 1., 1.)).with_property("Material", of(material)));
            }
            dom.insert(m, part("Part", "Own", (0., 0., 0.), (1., 1., 1.)).with_property("Material", of("Wood")).with_property("MaterialVariantSerialized", "Oak"));
            dom.insert(m, part("Part", "New", (0., 0., 0.), (1., 1., 1.)).with_property("Material", Enum::from_u32(4_000_000)));
            dom.insert(m, part("Part", "Clear", (0., 0., 0.), (1., 1., 1.)).with_property("Material", of("Brick")).with_property("Transparency", 1.0f32));
            // An image covers the material.
            dom.insert(m, mesh_part("Skinned", (2., 2., 2.)).with_property("TextureContent", uri(2)).with_property("Material", of("Brick")));
        });
        let counts: Vec<_> = s.materials.iter().map(|(k, n)| (*k, *n)).collect();
        assert_eq!(counts, [("Brick", 2), ("ForceField", 1), ("Neon", 1), ("Wood", 1)]);
        let got: Vec<_> = s.approximations.iter().map(|a| (a.path.as_str(), a.why)).collect();
        assert_eq!(got, [("M.E", Why::MaterialApprox), ("M.Own", Why::MaterialApprox), ("M.New", Why::MaterialApprox)]);
        assert_eq!(s.approximations[1].detail.as_deref().unwrap(), "MaterialVariant Oak not drawn: shown as Wood");
        assert!(s.notes.iter().any(|n| n.starts_with("Neon's glow")));
        assert_eq!(serde_json::to_value(s.report("m.rbxm")).unwrap()["materials"]["Brick"], 2);
    }

    #[test]
    fn scene_surface_appearances_are_drawn_from_their_maps() {
        let sa = |maps: &[(&'static str, u64)], mode: &str| {
            let b = InstanceBuilder::new("SurfaceAppearance").with_property("AlphaMode", Enum::from_u32(item("AlphaMode", mode)));
            maps.iter().fold(b, |b, (k, id)| b.with_property(*k, uri(*id)))
        };
        let s = with_assets(vec![(1, corner_box()), (2, four_corners(8)), (3, b"no image".to_vec())], |dom, m| {
            for (name, sa) in [
                ("All", sa(&[("ColorMapContent", 2), ("NormalMapContent", 2), ("RoughnessMapContent", 2), ("MetalnessMapContent", 2)], "Transparency")),
                ("Color", sa(&[("ColorMapContent", 2)], "TintMask")),
                ("NoColor", sa(&[("ColorMapContent", 9), ("NormalMapContent", 2)], "Overlay")),
                ("NoNormal", sa(&[("ColorMapContent", 2), ("NormalMapContent", 3)], "Overlay")),
                ("OnlyNormal", sa(&[("NormalMapContent", 2)], "Transparency")),
            ] {
                dom.insert(m, mesh_part(name, (2., 2., 2.)).with_property("TextureContent", uri(2)).with_child(sa));
            }
        });
        let maps = |k: usize| s.draws[k].surface.as_ref().map(|s| (s.maps.each_ref().map(Option::is_some), s.alpha));
        assert_eq!(maps(0), Some(([true; 4], Alpha::Holes)));
        assert!(s.draws[0].skin.is_none());
        let of = |k: usize| s.draws[0].surface.as_ref().unwrap().maps[k].as_ref().unwrap().data;
        assert_eq!([0, 1, 2, 3].map(of), [false, true, true, true], "only the colour map holds colours");
        assert_eq!(maps(1), Some(([true, false, false, false], Alpha::Tint)));
        assert_eq!((maps(2), s.draws[2].skin.is_some()), (None, true), "without its colour map, the part's own image");
        assert_eq!(maps(3), Some(([true, false, false, false], Alpha::Overlay)));
        assert_eq!(maps(4), Some(([false, true, false, false], Alpha::Overlay)), "no colour map, so nothing to cut holes with");
        let got: Vec<_> = s.approximations.iter().map(|a| (a.path.as_str(), a.why, a.asset, a.reason)).collect();
        assert_eq!(got, [("M.NoColor", Why::TextureMissing, Some(9), Some(Missing::NotCached)), ("M.NoNormal", Why::TextureMissing, Some(3), Some(Missing::Unreadable))]);
    }

    #[test]
    fn scene_draws_terrain_as_one_approximated_thing() {
        use crate::terrain::{encode, tests::grid, write_slots, Slot};
        // Two chunks of ground with a pond, and a slot of the place's own.
        let blob = encode(&grid([[0, 0, 0], [1, 0, 0]], |[x, y, z]| match y {
            0..8 if !((8..24).contains(&x) && (8..24).contains(&z) && y > 3) => (if x < 32 { 2 } else { 30 }, 255, 0),
            4..7 => (0, 0, 255),
            _ => (0, 0, 0),
        }));
        let slots = write_slots(&[Slot { slot: 30, color: [1, 2, 3], material: 816, variant: String::new() }]);
        let t = || {
            terrain("Terrain", blob.clone())
                .with_property("Materials", Variant::SharedString(rbx_dom_weak::types::SharedString::new(slots.clone())))
                .with_property("WaterColor", Color3::new(0.0, 0.0, 1.0))
                .with_property("WaterTransparency", 1.0f32)
        };
        let l = place(vec![t(), part("Part", "Hut", (20.0, 34.0, 20.0), (4.0, 4.0, 4.0))]);
        let (s, refs) = scene_with_refs(&l, &SceneOptions::default());
        let ground: Vec<&Draw> = s.draws.iter().filter(|d| d.shape == Shape::Terrain).collect();
        let water: Vec<&Draw> = s.draws.iter().filter(|d| d.shape == Shape::Water).collect();
        assert!(ground.len() >= 2 && water.len() == 1, "{} {}", ground.len(), water.len());
        assert_eq!((water[0].color, water[0].transparency), ([0, 0, 255], 0.9));
        let colors: std::collections::BTreeSet<[u8; 4]> = ground.iter().flat_map(|d| d.mesh.vertices.iter().map(|v| v.color)).collect();
        assert_eq!(colors.into_iter().collect::<Vec<_>>(), [[1, 2, 3, materials::named("Concrete").unwrap()], [111, 126, 62, materials::named("Grass").unwrap()]]);
        assert_eq!(s.counts, Counts { instances: 3, parts: 1, drawn: 1, approximated: 1, not_drawn: 1 });
        let [a] = &s.approximations[..] else { panic!("{:?}", s.approximations) };
        assert_eq!((a.path.as_str(), a.why), ("Workspace.Terrain", Why::TerrainApprox));
        assert!(a.detail.as_ref().unwrap().contains("2 chunks"), "{a:?}");
        assert!(refs.draws.len() == s.draws.len() && refs.draws.iter().filter(|r| **r == refs.draws[0]).count() == s.draws.len() - 1);
        assert!(s.warnings.is_empty(), "{:?}", s.warnings);
        // Its ground is in the bounds, the part alone is what is framed, and its path frames it.
        let b = s.bounds.unwrap();
        assert_eq!((b.max[0], b.min[1]), (258.0, -2.0));
        assert_eq!((s.framed().unwrap().min, s.framed().unwrap().max), ([18.0, 32.0, 18.0], [22.0, 36.0, 22.0]));
        assert!(s.bounds_under("Workspace.Terrain").unwrap().max[0] > 255.9);
        // The next scene has the same meshes.
        assert!(Arc::ptr_eq(&build_scene(&l.dom, l.kind, &SceneOptions::default()).draws[0].mesh, &s.draws[0].mesh));
        // Alone, or with no more than a spawn, the ground is what there is to frame.
        for rest in [vec![], vec![part("SpawnLocation", "Spawn", (20.0, 34.0, 20.0), (4.0, 1.0, 4.0))]] {
            let l = place(std::iter::once(t()).chain(rest).collect());
            let s = scene_of(&l, &SceneOptions::default());
            assert_eq!(s.framed(), s.bounds);
        }
        let hidden = scene_of(&l, &SceneOptions { hide: vec!["Workspace.Terrain".into()], ..Default::default() });
        assert_eq!((hidden.draws.len(), hidden.approximations.len(), hidden.framed()), (1, 0, hidden.bounds));
    }

    /// A small file can hold many terrains, and one name many chunks would each copy.
    #[test]
    fn scene_terrain_is_held_to_one_limit_together() {
        use crate::terrain::{encode, tests::grid};
        let region = |slot: u8| {
            let blob = encode(&grid([[0, 0, 0], [1, 0, 0]], |[_, y, _]| if y < 5 { (slot, 255, 0) } else { (0, 0, 0) }));
            let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
            let r = dom.insert(dom.root_ref(), terrain("TerrainRegion", blob));
            (dom, r)
        };
        let empty = || build_scene(&WeakDom::new(InstanceBuilder::new("DataModel")), Kind::Model, &SceneOptions::default());
        let room = |triangles, draws| Room { triangles, draws, ..Room::ALL };
        let (a, b) = (region(2), region(3));
        let look = |(dom, r): &(WeakDom, Ref), path: &str, s: &mut Scene, room: &mut Room| terrain_look(dom.get_by_ref(*r).unwrap(), path, Kind::Model, s, room).unwrap().why;
        let mut s = empty();
        look(&a, "A", &mut s, &mut room(terrain_mesh::MOST, 1 << 20));
        let (one, pieces) = (s.terrain[0].as_ref().as_ref().unwrap().size(), s.draws.len());
        assert!(one > 8000 && pieces > 1);

        // Room for two and a half, the same ones or not: the third is too much, and so is all
        // that comes after.
        let (mut s, mut left) = (empty(), room(one * 5 / 2, 1 << 20));
        let got: Vec<Why> = [&a, &a, &b, &a].map(|r| look(r, "R", &mut s, &mut left)).to_vec();
        assert_eq!(got, [Why::TerrainApprox, Why::TerrainApprox, Why::TerrainSkipped, Why::TerrainSkipped]);
        assert_eq!(s.draws.len(), 2 * pieces);

        // Voxels that come to nothing are read too: each takes of the room.
        let air = WeakDom::new(InstanceBuilder::new("DataModel").with_children((0..3).map(|_| terrain("TerrainRegion", [&[1, 5][..], &[0; 12], &[128, 255].repeat(128)].concat()))));
        let (mut s, mut left) = (empty(), Room { blobs: 600, ..Room::ALL });
        let got = air.root().children().iter().map(|r| terrain_look(air.get_by_ref(*r).unwrap(), "R", Kind::Model, &mut s, &mut left).map(|a| a.why));
        assert_eq!(got.collect::<Vec<_>>(), [None, None, Some(Why::TerrainSkipped)]);

        let long = "n".repeat(300_000);
        let mut s = empty();
        assert_eq!(look(&a, &long, &mut s, &mut room(terrain_mesh::MOST, 500_000)), Why::TerrainSkipped);
        assert!(s.draws.is_empty());
    }

    #[test]
    fn scene_says_when_terrain_cant_be_drawn() {
        use crate::terrain::{encode, tests::grid};
        let of = |blob: Vec<u8>| scene_of(&place(vec![terrain("Terrain", blob)]), &SceneOptions::default());
        for (blob, says) in [(vec![2, 5, 0], "version 2"), (vec![1, 5, 9, 9], "ends in the middle"), (vec![1, 5, 0], "ends in the middle")] {
            let s = of(blob);
            assert_eq!((s.draws.len(), s.approximations[0].why, s.counts.approximated), (0, Why::TerrainSkipped, 1));
            assert!(s.approximations[0].detail.as_ref().unwrap().contains(says), "{:?}", s.approximations);
            assert_eq!(s.counts.drawn + s.counts.approximated + s.counts.not_drawn, s.counts.instances);
        }
        let s = of(vec![1, 5]);
        assert!(s.approximations.is_empty() && s.not_drawn_totals.get("Terrain") == Some(&1), "empty terrain is nothing to draw");
        // A region: drawn from a model, not from a place, where Studio shows none.
        let blob = encode(&grid([[0, 0, 0]], |[_, y, _]| if y < 5 { (3, 255, 0) } else { (0, 0, 0) }));
        let region = || terrain("TerrainRegion", blob.clone());
        assert!(scene_of(&place(vec![region()]), &SceneOptions::default()).draws.is_empty());
        let dom = WeakDom::new(InstanceBuilder::new("DataModel").with_child(region()));
        let l = load_bytes(&write(&dom, dom.root().children())).unwrap();
        let s = scene_of(&l, &SceneOptions::default());
        assert_eq!((s.counts.approximated, s.approximations[0].why), (1, Why::TerrainApprox));
        assert!(s.approximations[0].detail.as_ref().unwrap().contains("ends in a wall"));
        // Kept as a shared string, it is the same terrain.
        let shared = InstanceBuilder::new("TerrainRegion").with_property("SmoothGrid", Variant::SharedString(rbx_dom_weak::types::SharedString::new(blob.clone())));
        let dom = WeakDom::new(InstanceBuilder::new("DataModel").with_child(shared));
        assert_eq!(build_scene(&dom, Kind::Model, &SceneOptions::default()).draws.len(), s.draws.len());
        // An XML file holds the same.
        let mut xml = vec![];
        rbx_xml::to_writer_default(&mut xml, &l.dom, l.dom.root().children()).unwrap();
        assert_eq!(scene_of(&load_bytes(&xml).unwrap(), &SceneOptions::default()).draws.len(), s.draws.len());
    }

    #[test]
    fn scene_from_xml_matches_binary() {
        let bin = load_bytes(&fixture()).unwrap();
        let mut xml = vec![];
        rbx_xml::to_writer_default(&mut xml, &bin.dom, bin.dom.root().children()).unwrap();
        let x = load_bytes(&xml).unwrap();
        assert_eq!((x.format, x.kind), (Format::Xml, Kind::Model));
        let a = build_scene(&bin.dom, bin.kind, &SceneOptions::default());
        let b = build_scene(&x.dom, x.kind, &SceneOptions::default());
        assert_eq!(serde_json::to_value(&a).unwrap(), serde_json::to_value(&b).unwrap());
    }

    #[test]
    fn scene_defaults_for_omitted_properties() {
        // A tool-written part with almost nothing set: defaults from the reflection database.
        let xml = br#"<roblox version="4"><Item class="Part" referent="RBX0"><Properties>
            <string name="Name">Bare</string></Properties></Item>
            <Item class="Part" referent="RBX1"><Properties><string name="Name">Old</string>
            <int name="BrickColor">21</int></Properties></Item></roblox>"#;
        let l = load_bytes(xml).unwrap();
        let s = build_scene(&l.dom, l.kind, &SceneOptions::default());
        assert_eq!(s.draws.len(), 2);
        let bare = &s.draws[0];
        assert_eq!(bare.shape, Shape::Block);
        assert!(bare.scale.iter().all(|v| *v > 0.0), "{:?}", bare.scale);
        assert_eq!(bare.position, [0.0; 3]);
        // BrickColor 21 is Bright red (196, 40, 28).
        assert_eq!(s.draws[1].color, [196, 40, 28]);
    }

    fn item(enum_name: &str, item: &str) -> u32 {
        *db().enums.get(enum_name).unwrap().items.get(item).unwrap()
    }

    fn one_model(build: impl FnOnce(&mut WeakDom, Ref)) -> Scene {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let top = dom.root_ref();
        let m = dom.insert(top, InstanceBuilder::new("Model").with_name("M"));
        build(&mut dom, m);
        let l = load_bytes(&write(&dom, &[m])).unwrap();
        build_scene(&l.dom, l.kind, &SceneOptions::default())
    }

    #[test]
    fn scene_vehicle_seat_is_an_exact_block() {
        // VehicleSeat is a BasePart of its own, not a Part (the reflection database says so).
        assert!(is_a("VehicleSeat", "BasePart") && !is_a("VehicleSeat", "Part"));
        let s = one_model(|dom, m| {
            dom.insert(m, part("VehicleSeat", "Seat", (0.0, 0.0, 0.0), (4.0, 1.0, 4.0)));
        });
        assert_eq!(s.draws.len(), 1);
        assert_eq!((s.draws[0].shape, s.draws[0].approximated), (Shape::Block, None));
        assert_eq!((s.counts.drawn, s.counts.approximated), (1, 0));
        assert!(s.approximations.is_empty());
    }

    #[test]
    fn scene_file_mesh_decal_and_texture_children_are_approximated() {
        assert!(is_a("Texture", "Decal"), "Texture must be matched before Decal");
        let s = one_model(|dom, m| {
            let h = dom.insert(m, part("Part", "Handle", (0.0, 0.0, 0.0), (2.0, 2.0, 2.0)));
            dom.insert(h, InstanceBuilder::new("SpecialMesh").with_property("MeshType", Enum::from_u32(item("MeshType", "FileMesh"))));
            dom.insert(h, decal("Top", 7));
            let sign = dom.insert(m, part("Part", "Sign", (10.0, 0.0, 0.0), (6.0, 3.0, 0.2)));
            dom.insert(sign, decal("Front", 7));
            // Without an image there is nothing to see, in Studio either.
            dom.insert(sign, InstanceBuilder::new("Decal"));
            let wall = dom.insert(m, part("Part", "Wall", (20.0, 0.0, 0.0), (6.0, 3.0, 1.0)));
            dom.insert(wall, InstanceBuilder::new("Texture").with_property("Texture", ContentId::from("rbxasset://textures/x.png")).with_property("Face", Enum::from_u32(item("NormalId", "Back"))));
            // Studio draws no decal on a truss.
            let t = dom.insert(m, part("TrussPart", "Truss", (30.0, 0.0, 0.0), (2.0, 10.0, 2.0)));
            dom.insert(t, decal("Front", 7));
            // Other children (a script, a weld) change nothing.
            let plain = dom.insert(m, part("Part", "Plain", (40.0, 0.0, 0.0), (1.0, 1.0, 1.0)));
            dom.insert(plain, InstanceBuilder::new("Script"));
        });
        let got: Vec<(&str, Option<Why>)> = s.draws.iter().map(|d| (d.path.as_str(), d.approximated)).collect();
        assert_eq!(
            got,
            vec![
                ("M.Handle", Some(Why::SpecialMeshApprox)),
                ("M.Sign", Some(Why::DecalMissing)),
                ("M.Wall", Some(Why::TextureMissing)),
                ("M.Truss", None),
                ("M.Plain", None),
            ]
        );
        assert_eq!((s.counts.drawn, s.counts.approximated), (2, 3));
        assert_eq!(s.counts.drawn + s.counts.approximated + s.counts.not_drawn, s.counts.instances);
        let detail = |p: &str| s.approximations.iter().find(|a| a.path == p).unwrap().detail.clone().unwrap();
        assert!(detail("M.Handle").contains("SpecialMesh MeshType FileMesh"), "{}", detail("M.Handle"));
        assert!(detail("M.Sign").contains("Front face"), "{}", detail("M.Sign"));
        assert!(detail("M.Wall").contains("Back face") && detail("M.Wall").contains("comes with Studio"), "{}", detail("M.Wall"));
        let wall = s.approximations.iter().find(|a| a.path == "M.Wall").unwrap();
        assert_eq!((wall.asset, wall.reason), (None, Some(Missing::NotFound)));
        let j = serde_json::to_value(s.report("m.rbxm")).unwrap();
        assert_eq!(
            j["approximatedTotals"],
            serde_json::json!({"specialMeshApprox": 1, "decalMissing": 1, "textureMissing": 1})
        );
    }

    #[test]
    fn scene_negate_operation_drawn_see_through() {
        let s = one_model(|dom, m| {
            dom.insert(m, part("NegateOperation", "Door", (0.0, 0.0, 0.0), (2.0, 4.0, 2.0)));
            dom.insert(m, part("UnionOperation", "U", (5.0, 0.0, 0.0), (2.0, 2.0, 2.0)));
            dom.insert(m, part("NegateOperation", "Gone", (9.0, 0.0, 0.0), (2.0, 2.0, 2.0)).with_property("Transparency", 1.0f32));
        });
        let door = s.draws.iter().find(|d| d.path == "M.Door").unwrap();
        assert_eq!((door.transparency, door.approximated), (NEGATE_TRANSPARENCY, Some(Why::UnionAsBox)));
        let u = s.draws.iter().find(|d| d.path == "M.U").unwrap();
        assert_eq!(u.transparency, 0.0);
        assert!(s.draws.iter().all(|d| d.path != "M.Gone"));
        assert!(s.approximations[0].detail.as_deref().unwrap().contains("see-through"));
    }

    #[test]
    fn scene_bounds_follow_drawn_ball_and_cylinder() {
        let s = one_model(|dom, m| {
            dom.insert(m, part("Part", "B", (0.0, 0.0, 0.0), (20.0, 2.0, 2.0)).with_property("Shape", Enum::from_u32(shape_value("Ball"))));
        });
        let b = s.bounds.unwrap();
        assert_eq!((b.min, b.max), ([-1.0; 3], [1.0; 3]));
        let s = one_model(|dom, m| {
            dom.insert(m, part("Part", "C", (0.0, 0.0, 0.0), (2.0, 10.0, 1.0)).with_property("Shape", Enum::from_u32(shape_value("Cylinder"))));
        });
        // Along X (length 2), diameter min(Y, Z) = 1.
        let b = s.bounds.unwrap();
        assert_eq!((b.min, b.max), ([-1.0, -0.5, -0.5], [1.0, 0.5, 0.5]));
        assert_eq!(s.bounds_under("M.C"), s.bounds);
    }

    fn mesh_child(class: &str, scale: [f32; 3], offset: [f32; 3]) -> InstanceBuilder {
        let v = |v: [f32; 3]| Vector3::new(v[0], v[1], v[2]);
        InstanceBuilder::new(class).with_property("Scale", v(scale)).with_property("Offset", v(offset))
    }

    fn special(mesh_type: &str, scale: [f32; 3]) -> InstanceBuilder {
        mesh_child("SpecialMesh", scale, [0.; 3]).with_property("MeshType", Enum::from_u32(item("MeshType", mesh_type)))
    }

    /// What S8 saw in Studio, on a Part of Size (4, 6, 10).
    #[test]
    fn scene_mesh_children_as_studio_draws_them() {
        let k = [0.5, 1., 1.5];
        let cases = [
            (special("Brick", k), Some((Shape::Block, [2., 6., 15.]))),
            (special("Torso", [1.; 3]), Some((Shape::Block, [4., 6., 10.]))),
            (special("Wedge", k), Some((Shape::Wedge, [2., 6., 15.]))),
            (special("CornerWedge", k), Some((Shape::CornerWedge, [2., 6., 15.]))),
            (special("Sphere", k), Some((Shape::Ball, [2., 6., 15.]))),
            (special("Cylinder", [1., 2., 0.5]), Some((Shape::Cylinder, [4., 5., 5.]))),
            (special("Head", [1.; 3]), Some((Shape::Head, [4., 6., 4.]))),
            (mesh_child("BlockMesh", k, [0.; 3]), Some((Shape::Block, [2., 6., 15.]))),
            (mesh_child("CylinderMesh", [3., 1., 0.3], [0.; 3]), Some((Shape::UprightCylinder, [3., 6., 3.]))),
            (special("Prism", [1.; 3]), None),
            (special("Pyramid", [1.; 3]), None),
            (special("ParallelRamp", [1.; 3]), None),
            (special("RightAngleRamp", [1.; 3]), None),
        ];
        for (child, want) in cases {
            let name = format!("{child:?}");
            let s = one_model(|dom, m| {
                // The mesh takes the place of the part's own shape.
                let p = dom.insert(m, part("Part", "P", (0., 0., 0.), (4., 6., 10.)).with_property("Shape", Enum::from_u32(shape_value("Ball"))));
                dom.insert(p, child);
            });
            assert_eq!(s.draws.first().map(|d| (d.shape, d.scale.map(|x| (x * 1e4).round() / 1e4))), want, "{name}");
            assert!(s.approximations.is_empty(), "{name}");
            let n = u64::from(want.is_some());
            assert_eq!(s.counts, Counts { instances: 3, parts: 1, drawn: n, approximated: 0, not_drawn: 3 - n }, "{name}");
        }
        // The Offset is along the part's axes, in studs whatever the Scale; a decal still counts.
        let s = one_model(|dom, m| {
            let p = dom.insert(m, part("Part", "P", (0., 0., 0.), (4., 6., 10.)).with_property("CFrame", CFrame::new(Vector3::new(100., 0., 0.), ry90())));
            dom.insert(p, mesh_child("BlockMesh", [0.5, 1., 1.5], [1., 2., 3.]));
            dom.insert(p, decal("Front", 7));
        });
        let b = s.bounds.unwrap();
        assert!((b.center() - Vec3::new(103., 2., -1.)).length() < 1e-4 && (Vec3::from(b.size) - Vec3::new(15., 6., 2.)).length() < 1e-4, "{b:?}");
        assert_eq!(s.draws[0].approximated, Some(Why::DecalMissing));
        // Of a negative Scale the size counts. A mesh child on a truss wasn't measured.
        let s = one_model(|dom, m| {
            let p = dom.insert(m, part("Part", "P", (0., 0., 0.), (4., 6., 10.)));
            dom.insert(p, special("Wedge", [-1., 1., 1.]));
            let t = dom.insert(m, part("TrussPart", "T", (9., 0., 0.), (2., 6., 2.)));
            dom.insert(t, special("Brick", [1.; 3]));
        });
        let got: Vec<_> = s.draws.iter().map(|d| (d.shape, d.scale, d.approximated)).collect();
        let why = Some(Why::SpecialMeshApprox);
        assert_eq!(got, [(Shape::Wedge, [4., 6., 10.], None), (Shape::Truss, [1.; 3], why)]);
    }

    /// The sizes S8 tried around the change from the rounded head to the plain cylinder.
    #[test]
    fn scene_tall_head_is_a_plain_cylinder() {
        for (size, flat) in [((2., 5.5, 2.), false), ((2., 5.7, 2.), true), ((2., 7., 3.), false), ((2., 7., 6.), false), ((3., 7., 2.), false), ((6., 7., 2.), false)] {
            let s = one_model(|dom, m| {
                let p = dom.insert(m, part("Part", "P", (0., 0., 0.), size));
                dom.insert(p, special("Head", [1.; 3]));
            });
            assert_eq!(s.draws[0].shape == Shape::UprightCylinder, flat, "{size:?}");
        }
        let s = one_model(|dom, m| {
            let p = dom.insert(m, part("Part", "P", (0., 0., 0.), (4., 7., 2.)));
            dom.insert(p, special("Head", [0.5, 1., 1.]));
        });
        assert_eq!(s.draws[0].shape, Shape::UprightCylinder, "by its scaled size");
    }

    #[test]
    fn scene_capsule_is_a_block_and_a_new_shape_names_its_number() {
        let s = one_model(|dom, m| {
            dom.insert(m, part("Part", "Capsule", (0., 0., 0.), (4., 6., 10.)).with_property("Shape", Enum::from_u32(5)));
            dom.insert(m, part("Part", "New", (9., 0., 0.), (4., 6., 10.)).with_property("Shape", Enum::from_u32(99)));
        });
        assert_eq!((s.draws[0].shape, s.draws[0].approximated), (Shape::Block, None));
        assert_eq!((s.draws[1].approximated, s.approximations[0].detail.as_deref()), (Some(Why::UnsupportedShape), Some("Shape 99 drawn as a block")));
    }

    #[test]
    fn scene_truss_by_size_and_style() {
        use crate::mesh::truss as truss_mesh;
        let truss = |name: &str, size| part("TrussPart", name, (0., 0., 0.), size);
        let s = one_model(|dom, m| {
            dom.insert(m, truss("Tall", (2., 10., 2.)));
            dom.insert(m, truss("Same", (2., 10., 2.)));
            dom.insert(m, truss("Long", (6., 2., 2.)));
            dom.insert(m, truss("Bridge", (2., 2., 8.)).with_property("style", Enum::from_u32(item("Style", "BridgeStyleSupports"))));
            dom.insert(m, truss("Fat", (4., 10., 2.)));
            dom.insert(m, truss("Endless", (2., 1.0e9, 2.)));
        });
        let got: Vec<_> = s.draws.iter().map(|d| (d.shape, d.mesh.max.to_array(), d.approximated)).collect();
        let boxed = (Shape::Block, [0.5; 3], Some(Why::MaterialApprox));
        assert_eq!(got, [(Shape::Truss, [1., 5., 1.], None), (Shape::Truss, [1., 5., 1.], None), (Shape::Truss, [3., 1., 1.], None), (Shape::Truss, [1., 1., 4.], None), boxed, boxed]);
        assert_eq!(s.draws[3].mesh, Arc::new(truss_mesh(4, 2, TrussStyle::Bridge)));
        assert!(Arc::ptr_eq(&s.draws[0].mesh, &s.draws[1].mesh), "one mesh for both");
    }

    fn union(class: &str, name: &str, holder: Vec<u8>, part_color: bool) -> InstanceBuilder {
        part(class, name, (10., 0., 0.), (2., 8., 4.))
            .with_property("InitialSize", Vector3::new(2., 4., 4.))
            .with_property("SolidMeshHolder", rbx_dom_weak::types::NetAssetRef::new(holder))
            .with_property("UsePartColor", part_color)
    }

    #[test]
    fn scene_unions_are_drawn_from_the_mesh_in_the_file() {
        use crate::solid::holder::{cuboid, holder};
        // Two colours; off its centre, which is kept.
        let mut faces = cuboid([-1., -2., -2.], [1., 0., 2.], [1., 0., 0.]);
        faces.extend(cuboid([-1., 0., -2.], [0., 2., 0.], [0., 1., 0.]));
        let good = holder(&faces);
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let top = dom.root_ref();
        let m = dom.insert(top, InstanceBuilder::new("Model").with_name("M"));
        dom.insert(m, union("UnionOperation", "Part colour", good.clone(), true));
        dom.insert(m, union("IntersectOperation", "Own colours", good.clone(), false));
        dom.insert(m, union("NegateOperation", "Negate", good.clone(), true));
        dom.insert(m, union("UnionOperation", "Cut", good[..good.len() - 5].to_vec(), true));
        dom.insert(m, union("UnionOperation", "No size", good, true).with_property("InitialSize", Vector3::new(0., 0., f32::NAN)));
        let mut xml = vec![];
        rbx_xml::to_writer_default(&mut xml, &dom, &[m]).unwrap();
        for bytes in [write(&dom, &[m]), xml] {
            let l = load_bytes(&bytes).unwrap();
            let s = build_scene(&l.dom, l.kind, &SceneOptions::default());
            let got: Vec<_> = s.draws.iter().map(|d| (d.shape, d.scale, d.vertex_colors, d.approximated)).collect();
            let k = [1., 2., 1.];
            assert_eq!(
                got,
                [
                    (Shape::Mesh, k, false, None),
                    (Shape::Mesh, k, true, None),
                    (Shape::Mesh, k, false, None),
                    (Shape::Block, [2., 8., 4.], false, Some(Why::UnionAsBox)),
                    (Shape::Mesh, k, false, None),
                ]
            );
            assert_eq!(s.draws[2].transparency, NEGATE_TRANSPARENCY);
            assert!(s.draws.iter().filter(|d| d.shape == Shape::Mesh).all(|d| Arc::ptr_eq(&d.mesh, &s.draws[0].mesh)), "one mesh for all");
            assert_eq!(s.approximations[0].detail.as_deref(), Some("drawn as a box of its Size: gate can't read its mesh: it says 569 bytes and has 564"));
            assert_eq!((s.counts.drawn, s.counts.approximated), (4, 1));
        }
    }

    /// A small file can hold huge meshes, or one big one for thousands of unions.
    #[test]
    fn scene_unions_past_the_triangle_limits_are_boxes() {
        use crate::solid::holder::{cuboid, holder};
        let blob = |x: f32| holder(&cuboid([-x; 3], [x; 3], [1.; 3]));
        let [a, b] = [1., 2.].map(|x| union("UnionOperation", "U", blob(x), true));
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let top = dom.root_ref();
        let [a, b] = [a, b].map(|u| dom.insert(top, u));
        // A box has 36 corners.
        let library = Library::off();
        let mut meshes = Meshes { room: [36, 36 * 3, 0], ..Meshes::new(&library) };
        let mut ok = |r| union_look(dom.get_by_ref(r).unwrap(), Vec3::ONE, &mut meshes).map(|l| l.mesh.indices.len());
        let full = || Err(No { text: TOO_MANY.into(), asset: None });
        assert_eq!([ok(a), ok(b), ok(a), ok(a), ok(a)], [Ok(36), full(), Ok(36), Ok(36), full()]);
    }

    #[test]
    fn scene_unions_with_damaged_sizes_are_boxes() {
        use crate::solid::holder::{cuboid, holder};
        let blob = holder(&cuboid([-1.; 3], [1.; 3], [1.; 3]));
        let s = one_model(|dom, m| {
            for (size, initial) in [([1.; 3], [1e-38; 3]), ([-2.; 3], [2.; 3]), ([f32::NAN; 3], [2.; 3]), ([f32::INFINITY, 1., 1.], [2.; 3]), ([1e30; 3], [1e-30; 3]), ([2.; 3], [2.; 3])] {
                let v = |v: [f32; 3]| Vector3::new(v[0], v[1], v[2]);
                dom.insert(m, union("UnionOperation", "U", blob.clone(), true).with_property("Size", v(size)).with_property("InitialSize", v(initial)));
            }
        });
        assert_eq!(s.draws.iter().map(|d| d.shape == Shape::Mesh).collect::<Vec<_>>(), [false, false, false, false, false, true]);
        assert_eq!(s.approximations[0].detail.as_deref(), Some("drawn as a box of its Size: its Size or InitialSize is damaged"));
        assert_eq!(s.counts.drawn + s.counts.approximated + s.counts.not_drawn, s.counts.instances);
        let b = s.bounds.unwrap();
        assert!(Vec3::from(b.min).is_finite() && Vec3::from(b.max).is_finite(), "{b:?}");
    }

    #[test]
    fn scene_normals_of_scaled_and_flat_parts_stay_square_to_the_face() {
        let s = one_model(|dom, m| {
            dom.insert(m, part("WedgePart", "W", (0., 0., 0.), (2., 3., 12.)).with_property("CFrame", CFrame::new(Vector3::new(0., 0., 0.), ry90())));
            let p = dom.insert(m, part("Part", "Flat", (0., 0., 0.), (4., 6., 10.)));
            dom.insert(p, mesh_child("BlockMesh", [1., 0., 1.], [0.; 3]));
        });
        let d = &s.draws[0];
        let (m, nm) = (d.model_matrix(), d.normal_matrix());
        for t in d.mesh.indices.chunks(3) {
            let [a, b, c] = [0, 1, 2].map(|k| m.transform_point3(d.mesh.vertices[t[k] as usize].pos.into()));
            let n = nm * Vec3::from(d.mesh.vertices[t[0] as usize].normal);
            assert!((b - a).cross(c - a).normalize().dot(n.normalize()) > 0.9999, "{n}");
        }
        assert_eq!((s.draws[1].normal_matrix() * Vec3::Y).normalize(), Vec3::Y);
    }
}

#[cfg(test)]
mod far_tests {
    use super::*;
    use crate::camera::{frame, View};

    #[test]
    fn bounds_leave_out_points_too_far_to_frame() {
        let b = Bounds::from_points([Vec3::ZERO, Vec3::ONE, Vec3::new(1.0e30, 0.0, 0.0)]).unwrap();
        assert_eq!((b.min, b.max), ([0.0; 3], [1.0; 3]));
        assert_eq!(Bounds::from_points([Vec3::new(0.0, -1.0e30, 0.0)]), None);
        let edge = Bounds::from_points([Vec3::splat(-FRAME_LIMIT), Vec3::splat(FRAME_LIMIT)]).unwrap();
        let c = frame(View::Iso, Some(&edge), 1.0, 50.0);
        assert!(c.pos.is_finite() && c.look.is_finite(), "{c:?}");
    }
}

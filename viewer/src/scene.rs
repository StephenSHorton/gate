//! `WeakDom -> Scene` (design section 4, "Scene build"): a pure function with no GPU code.
//! The `Scene` owns everything it needs, so `--shot`/`--shots`/`--info` can drop the
//! `WeakDom` before any GPU work (S1); the window keeps the DOM for its inspector.
//!
//! What is drawn: every `BasePart` under the roots (model) or under `Workspace` (place).
//! `Terrain` is a `BasePart` but is not drawn (phase 5). Counting rules (the design's JSON
//! example satisfies them): `drawn` = parts drawn exactly, `approximated` = parts drawn
//! approximately, `notDrawn` = every other instance (scripts, services, a place's parts
//! outside `Workspace`, parts with `Transparency` 1, under a `--hide` path or with a mesh
//! child Studio draws as nothing), so `drawn + approximated + notDrawn == instances`. `parts` counts the `BasePart`s in scope
//! (Terrain excepted), drawn or not.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use glam::{Mat3, Mat4, Vec3};
use rbx_dom_weak::types::{Color3uint8, Ref, Variant};
use rbx_dom_weak::{Instance, WeakDom};
use rbx_reflection::ReflectionDatabase;
use serde::Serialize;

use crate::load::Kind;
use crate::mesh::{mesh_scale, truss, unit, Shape, TriMesh, TrussStyle, TRUSS_MAX_CELLS};
use crate::solid::{self, Solid};

/// How many approximation entries the report lists; the totals count all of them.
pub const APPROXIMATED_LISTED: usize = 50;

/// The least transparency a `NegateOperation` is drawn with (blended pass).
pub const NEGATE_TRANSPARENCY: f32 = 0.7;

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
    /// `mesh` -> studs, on the part's axes.
    pub scale: [f32; 3],
    /// Where the mesh's origin is: the CFrame's position, moved by a mesh child's `Offset`.
    pub position: [f32; 3],
    /// CFrame rotation, rows as Roblox stores them (R00 R01 R02 / R10 ... ): column k is
    /// the part's local axis k in world space (`RightVector` = column 0).
    pub rotation: [[f32; 3]; 3],
    /// sRGB, 0-255.
    pub color: [u8; 3],
    /// The mesh's own colours are drawn instead of `color`.
    #[serde(skip)]
    pub vertex_colors: bool,
    /// 0 opaque .. <1; parts at 1 aren't drawn.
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
        // Over the largest first: the products of a big part stay small.
        let s = s / s.max_element().max(f32::MIN_POSITIVE);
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

/// An axis-aligned box in world studs.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Bounds {
    pub min: [f32; 3],
    pub max: [f32; 3],
    pub size: [f32; 3],
}

impl Bounds {
    pub fn from_points(points: impl IntoIterator<Item = Vec3>) -> Option<Bounds> {
        let mut it = points.into_iter().filter(|p| p.is_finite());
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
}

/// What to draw, in a deterministic order (depth first, the file's child order).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Scene {
    pub kind: Kind,
    pub draws: Vec<Draw>,
    pub counts: Counts,
    /// Every approximation (the report lists the first [`APPROXIMATED_LISTED`]).
    pub approximations: Vec<Approximation>,
    pub not_drawn_totals: BTreeMap<String, u64>,
    /// Of everything drawn; None when nothing is.
    pub bounds: Option<Bounds>,
    pub warnings: Vec<String>,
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
    pub warnings: Vec<String>,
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
            warnings: self.warnings.clone(),
        }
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
    vertex_colors: bool,
    /// Why it is approximate and a detail: one reason per part, the first that applies: the
    /// part's class (mesh, union, truss, unsupported shape), then a mesh child
    /// (`specialMeshApprox`), then a `Decal` (`decalMissing`), then a `Texture`
    /// (`textureMissing`).
    approx: Option<(Why, String)>,
}

impl Look {
    /// A shape with a unit mesh, in a box of `size`.
    fn unit(shape: Shape, size: Vec3) -> Look {
        Look { shape, mesh: unit(shape), scale: mesh_scale(shape, size), offset: Vec3::ZERO, vertex_colors: false, approx: None }
    }
    fn approx(self, why: Why, detail: impl Into<String>) -> Look {
        Look { approx: Some((why, detail.into())), ..self }
    }
}

/// The meshes made for one scene: parts that look the same share one.
struct Meshes {
    /// By the hash of the file's bytes: thousands of unions can share a few meshes.
    unions: HashMap<Vec<u8>, Result<Solid, String>>,
    trusses: HashMap<(u32, usize, TrussStyle), Arc<TriMesh>>,
    /// Corners of union meshes still allowed in memory, and drawn over all unions.
    room: [usize; 2],
}

impl Default for Meshes {
    /// 3 million triangles read and 20 million drawn, far over the places at hand (50 thousand
    /// and 650 thousand): a small file can unpack to far more, or draw one big mesh thousands
    /// of times. WARP takes about 10 s to upload a million triangles.
    fn default() -> Meshes {
        Meshes { unions: HashMap::new(), trusses: HashMap::new(), room: [9_000_000, 60_000_000] }
    }
}

/// How `inst` is drawn; None when Studio draws nothing for it (S8).
fn look(dom: &WeakDom, inst: &Instance, size: Vec3, meshes: &mut Meshes) -> Option<Look> {
    let class = inst.class.as_str();
    let block = || Look::unit(Shape::Block, size);
    if is_a(class, "MeshPart") {
        return Some(block().approx(Why::MeshAsBox, "drawn as a box of its Size: meshes aren't loaded yet, and one that isn't centred on its part sits elsewhere"));
    }
    let children: Vec<&Instance> = inst.children().iter().filter_map(|r| dom.get_by_ref(*r)).collect();
    let mesh_child = children.iter().find(|c| is_a(c.class.as_str(), "DataModelMesh"));
    let own = if class == "TrussPart" {
        match truss_look(inst, size, meshes) {
            Some(l) => l,
            None => return Some(block().approx(Why::MaterialApprox, "a truss of this Size is drawn as a solid box")),
        }
    } else if is_a(class, "PartOperation") {
        match union_look(inst, size, meshes) {
            Ok(l) => l,
            Err(why) => {
                let see_through = if class == "NegateOperation" { "see-through " } else { "" };
                return Some(block().approx(Why::UnionAsBox, format!("drawn as a {see_through}box of its Size: {why}")));
            }
        }
    } else {
        // A mesh child takes the place of the part's own shape.
        match mesh_child.map(|m| child_look(m, size)) {
            Some(ChildLook::Nothing) => return None,
            Some(ChildLook::Drawn(l)) if l.approx.is_some() => return Some(l),
            Some(ChildLook::Drawn(l)) => return Some(with_faces(l, &children)),
            Some(ChildLook::Unknown) | None => {}
        }
        match class {
            "WedgePart" => Look::unit(Shape::Wedge, size),
            "CornerWedgePart" => Look::unit(Shape::CornerWedge, size),
            // A BasePart of its own (not a Part), a box in Studio.
            "VehicleSeat" => block(),
            _ if is_a(class, "Part") => match part_shape(inst) {
                Ok(s) => Look::unit(s, size),
                Err(n) => return Some(block().approx(Why::UnsupportedShape, format!("Shape {n} drawn as a block"))),
            },
            _ => return Some(block().approx(Why::UnsupportedShape, format!("{class} drawn as a block"))),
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
        // S8 saw no decal on a truss.
        None if class == "TrussPart" => own,
        None => with_faces(own, &children),
    })
}

/// A `Decal` or `Texture` child, which isn't drawn yet, makes a part approximate.
fn with_faces(look: Look, children: &[&Instance]) -> Look {
    let face = |c: &Instance| enum_item(c, "Face", "NormalId").unwrap_or("?");
    // `Texture` is a `Decal` subclass: match the class exactly first.
    if let Some(d) = children.iter().find(|c| c.class != "Texture" && is_a(c.class.as_str(), "Decal")) {
        return look.approx(Why::DecalMissing, format!("{} on the {} face not drawn", d.class, face(d)));
    }
    if let Some(t) = children.iter().find(|c| is_a(c.class.as_str(), "Texture")) {
        return look.approx(Why::TextureMissing, format!("Texture on the {} face not drawn", face(t)));
    }
    look
}

enum ChildLook {
    Drawn(Look),
    Nothing,
    /// A FileMesh, which needs its asset, or a type gate doesn't know.
    Unknown,
}

/// What a part with the mesh child `m` looks like (S8): `Size` times the child's `Scale`,
/// moved by its `Offset`. Measured on `Part`s.
fn child_look(m: &Instance, size: Vec3) -> ChildLook {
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
            _ => return ChildLook::Unknown,
        },
        _ => return ChildLook::Unknown,
    };
    // A negative Scale wasn't measured; as it is, it would turn the mesh inside out.
    let k = vec3(m, "Scale", Vec3::ONE);
    let s = size * k.abs();
    let mut look = match shape {
        // An ellipsoid, not the Ball's rule.
        Shape::Ball => Look { scale: s, ..Look::unit(shape, s) },
        // Studio draws a tall head as a plain cylinder; it changes between 2.75 and 2.85.
        Shape::Head if s.y > 2.8 * s.x.max(s.z) => Look::unit(Shape::UprightCylinder, s),
        _ => Look::unit(shape, s),
    };
    look.offset = vec3(m, "Offset", Vec3::ZERO);
    if k.cmplt(Vec3::ZERO).any() {
        look = look.approx(Why::SpecialMeshApprox, format!("{} with a negative Scale drawn as with a positive one", m.class));
    }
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

/// A union from the mesh the file holds, else why not. S5: the mesh is as it was at
/// `InitialSize`, and holds the colours of the parts it was made of, which Studio shows only
/// without `UsePartColor`.
fn union_look(inst: &Instance, size: Vec3, meshes: &mut Meshes) -> Result<Look, String> {
    let (bytes, hash) = match prop(inst, "SolidMeshHolder") {
        Some(Variant::NetAssetRef(r)) => (r.data(), r.hash().as_bytes().to_vec()),
        Some(Variant::SharedString(s)) => (s.data(), s.hash().as_bytes().to_vec()),
        _ => (&[][..], vec![]),
    };
    if bytes.is_empty() {
        let older = if inst.class == "NegateOperation" { "" } else { " (older unions keep it on Roblox, and gate doesn't download it yet)" };
        return Err(format!("the file doesn't hold its mesh{older}"));
    }
    const TOO_MANY: &str = "the file's unions have more triangles than gate draws";
    if !meshes.unions.contains_key(&hash) {
        if meshes.room[0] == 0 {
            return Err(TOO_MANY.into());
        }
        let read = solid::read(bytes).map_err(|e| format!("gate can't read its mesh: {e}"));
        let corners = read.as_ref().map_or(0, |s| s.mesh.indices.len());
        meshes.room[0] = meshes.room[0].saturating_sub(corners);
        meshes.unions.insert(hash.clone(), read);
    }
    let Solid { mesh, colored } = meshes.unions[&hash].clone()?;
    // Not the class's default, which is no union's: without one, the mesh's own size.
    let initial = match inst.properties.get(&rbx_dom_weak::ustr("InitialSize")) {
        Some(Variant::Vector3(v)) if [v.x, v.y, v.z].iter().all(|k| k.is_finite() && *k > 0.0) => Vec3::new(v.x, v.y, v.z),
        _ => mesh.max - mesh.min,
    };
    // A flat mesh stays flat.
    let scale = Vec3::select(initial.cmpgt(Vec3::ZERO), size / initial, Vec3::ONE);
    // Every union seen fills its Size around its centre; a damaged InitialSize can blow the
    // mesh up past any number. (Not a number fails this too.)
    if !size.is_finite() || !(mesh.min.abs().max(mesh.max.abs()) * scale).cmple(size * 10.0).all() {
        return Err("its Size or InitialSize is damaged".into());
    }
    meshes.room[1] = meshes.room[1].checked_sub(mesh.indices.len()).ok_or(TOO_MANY)?;
    let vertex_colors = colored && !matches!(prop(inst, "UsePartColor"), Some(Variant::Bool(true)));
    Ok(Look { shape: Shape::Mesh, mesh, scale, offset: Vec3::ZERO, vertex_colors, approx: None })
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
    let mut refs = SceneRefs::default();
    let mut s = build(&loaded.dom, loaded.kind, opts, &mut refs);
    let mut w = loaded.warnings.clone();
    w.append(&mut s.warnings);
    s.warnings = w;
    (s, refs)
}

/// Builds the scene of a decoded file.
pub fn build_scene(dom: &WeakDom, kind: Kind, opts: &SceneOptions) -> Scene {
    build(dom, kind, opts, &mut SceneRefs::default())
}

fn build(dom: &WeakDom, kind: Kind, opts: &SceneOptions, refs: &mut SceneRefs) -> Scene {
    let mut s = Scene {
        kind,
        draws: vec![],
        counts: Counts::default(),
        approximations: vec![],
        not_drawn_totals: BTreeMap::new(),
        bounds: None,
        warnings: vec![],
    };
    let mut meshes = Meshes::default();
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
        if drawable {
            s.counts.parts += 1;
            let mut transparency = float(inst, "Transparency").unwrap_or(0.0).clamp(0.0, 1.0);
            let size = vec3(inst, "Size", Vec3::new(4.0, 1.0, 2.0));
            let look = if !hidden && transparency < 1.0 { look(dom, inst, size, &mut meshes) } else { None };
            if let Some(look) = look {
                if class == "NegateOperation" {
                    // Studio shows a loose negate part see-through (and it's invisible in game),
                    // never as a solid block hiding what it cuts away.
                    transparency = transparency.max(NEGATE_TRANSPARENCY);
                }
                let (position, rotation) = cframe(inst);
                let why = look.approx.as_ref().map(|a| a.0);
                if let Some((why, detail)) = look.approx {
                    s.approximations.push(Approximation { path: path.clone(), class: class.to_string(), why, detail: Some(detail) });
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
                    color: color(inst),
                    vertex_colors: look.vertex_colors,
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
    s.bounds = Bounds::from_points(s.draws.iter().flat_map(|d| d.corners()));
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::load::{load_bytes, Format};
    use rbx_dom_weak::types::{CFrame, Color3uint8, Enum, Matrix3, Vector3};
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
        let opts = SceneOptions { hide: vec!["Root.Nested".into(), "Root.Nope".into()] };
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
            dom.insert(h, InstanceBuilder::new("Decal").with_property("Face", Enum::from_u32(item("NormalId", "Top"))));
            let sign = dom.insert(m, part("Part", "Sign", (10.0, 0.0, 0.0), (6.0, 3.0, 0.2)));
            dom.insert(sign, InstanceBuilder::new("Decal").with_property("Face", Enum::from_u32(item("NormalId", "Front"))));
            let wall = dom.insert(m, part("Part", "Wall", (20.0, 0.0, 0.0), (6.0, 3.0, 1.0)));
            dom.insert(wall, InstanceBuilder::new("Texture").with_property("Face", Enum::from_u32(item("NormalId", "Back"))));
            // Studio draws no decal on a truss.
            let t = dom.insert(m, part("TrussPart", "Truss", (30.0, 0.0, 0.0), (2.0, 10.0, 2.0)));
            dom.insert(t, InstanceBuilder::new("Decal"));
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
        assert!(detail("M.Wall").contains("Back face"), "{}", detail("M.Wall"));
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
            dom.insert(p, InstanceBuilder::new("Decal"));
        });
        let b = s.bounds.unwrap();
        assert!((b.center() - Vec3::new(103., 2., -1.)).length() < 1e-4 && (Vec3::from(b.size) - Vec3::new(15., 6., 2.)).length() < 1e-4, "{b:?}");
        assert_eq!(s.draws[0].approximated, Some(Why::DecalMissing));
        // Not measured: a negative Scale, and a mesh child on a truss.
        let s = one_model(|dom, m| {
            let p = dom.insert(m, part("Part", "P", (0., 0., 0.), (4., 6., 10.)));
            dom.insert(p, special("Wedge", [-1., 1., 1.]));
            let t = dom.insert(m, part("TrussPart", "T", (9., 0., 0.), (2., 6., 2.)));
            dom.insert(t, special("Brick", [1.; 3]));
        });
        let got: Vec<_> = s.draws.iter().map(|d| (d.shape, d.scale, d.approximated)).collect();
        let why = Some(Why::SpecialMeshApprox);
        assert_eq!(got, [(Shape::Wedge, [4., 6., 10.], why), (Shape::Truss, [1.; 3], why)]);
        assert_eq!(s.approximations[0].detail.as_deref(), Some("SpecialMesh with a negative Scale drawn as with a positive one"));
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
        let mut meshes = Meshes { room: [36, 36 * 3], ..Default::default() };
        let mut ok = |r| union_look(dom.get_by_ref(r).unwrap(), Vec3::ONE, &mut meshes).map(|l| l.mesh.indices.len());
        let full = Err("the file's unions have more triangles than gate draws".to_string());
        assert_eq!([ok(a), ok(b), ok(a), ok(a), ok(a)], [Ok(36), full.clone(), Ok(36), Ok(36), full]);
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

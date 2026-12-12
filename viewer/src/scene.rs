//! `WeakDom -> Scene` (design section 4, "Scene build"): a pure function with no GPU code.
//! The `Scene` owns everything it needs, so `--shot`/`--shots`/`--info` can drop the
//! `WeakDom` before any GPU work (S1); the window keeps the DOM for its inspector.
//!
//! What is drawn: every `BasePart` under the roots (model) or under `Workspace` (place).
//! `Terrain` is a `BasePart` but is not drawn (phase 5). Counting rules (the design's JSON
//! example satisfies them): `drawn` = parts drawn exactly, `approximated` = parts drawn
//! approximately, `notDrawn` = every other instance (scripts, services, a place's parts
//! outside `Workspace`, parts with `Transparency` 1 or under a `--hide` path), so
//! `drawn + approximated + notDrawn == instances`. `parts` counts the `BasePart`s in scope
//! (Terrain excepted), drawn or not.

use std::collections::BTreeMap;

use glam::{Mat3, Mat4, Vec3};
use rbx_dom_weak::types::{Color3uint8, Ref, Variant};
use rbx_dom_weak::{Instance, WeakDom};
use rbx_reflection::ReflectionDatabase;
use serde::Serialize;

use crate::load::Kind;
use crate::mesh::{mesh_scale, Shape};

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

/// One part to draw: a unit mesh of `shape`, scaled (see [`mesh_scale`]) and placed by the
/// part's CFrame.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Draw {
    /// Dot path from the file's root (`Harbor.Crane.Hook`, `Workspace.Map.Harbor`).
    pub path: String,
    pub class: String,
    pub shape: Shape,
    /// The part's `Size` in studs.
    pub size: [f32; 3],
    /// CFrame position.
    pub position: [f32; 3],
    /// CFrame rotation, rows as Roblox stores them (R00 R01 R02 / R10 ... ): column k is
    /// the part's local axis k in world space (`RightVector` = column 0).
    pub rotation: [[f32; 3]; 3],
    /// sRGB, 0-255.
    pub color: [u8; 3],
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

    /// Unit mesh -> world: translate * rotate * scale.
    pub fn model_matrix(&self) -> Mat4 {
        let scale = mesh_scale(self.shape, Vec3::from(self.size));
        Mat4::from_translation(Vec3::from(self.position)) * Mat4::from_mat3(self.rotation_mat3()) * Mat4::from_scale(scale)
    }

    /// The eight corners of the box around what is drawn, in world space: the `Size` box
    /// for most shapes, smaller for a Ball or Cylinder in a non-uniform `Size` (see
    /// [`mesh_scale`]), so bounds and framing cover the drawn shape, not empty space.
    pub fn corners(&self) -> [Vec3; 8] {
        let rot = self.rotation_mat3();
        let half = mesh_scale(self.shape, Vec3::from(self.size)) * 0.5;
        let pos = Vec3::from(self.position);
        let mut out = [Vec3::ZERO; 8];
        for (k, c) in out.iter_mut().enumerate() {
            let s = Vec3::new(
                if k & 1 == 0 { -1. } else { 1. },
                if k & 2 == 0 { -1. } else { 1. },
                if k & 4 == 0 { -1. } else { 1. },
            );
            *c = pos + rot * (half * s);
        }
        out
    }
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
        let (lo, hi) = (Vec3::from(self.min), Vec3::from(self.max));
        let mut out = [Vec3::ZERO; 8];
        for (k, c) in out.iter_mut().enumerate() {
            *c = Vec3::new(
                if k & 1 == 0 { lo.x } else { hi.x },
                if k & 2 == 0 { lo.y } else { hi.y },
                if k & 4 == 0 { lo.z } else { hi.z },
            );
        }
        out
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

/// The name of an enum property's item (`Shape` -> `"Ball"`), by the reflection database's
/// item names, never hard-coded numbers; the class default when the file omits it.
fn enum_item(inst: &Instance, prop_name: &str, enum_name: &str) -> Option<&'static str> {
    let value = match prop(inst, prop_name)? {
        Variant::Enum(e) => e.to_u32(),
        Variant::EnumItem(e) => e.value,
        _ => return None,
    };
    db().enums.get(enum_name)?.items.iter().find(|(_, v)| **v == value).map(|(k, _)| *k)
}

/// `Part.Shape`, by the `PartType` enum's item names in the reflection database.
fn part_shape(inst: &Instance) -> Option<Shape> {
    if prop(inst, "Shape").is_none() {
        return Some(Shape::Block);
    }
    match enum_item(inst, "Shape", "PartType")? {
        "Block" => Some(Shape::Block),
        "Ball" => Some(Shape::Ball),
        "Cylinder" => Some(Shape::Cylinder),
        "Wedge" => Some(Shape::Wedge),
        "CornerWedge" => Some(Shape::CornerWedge),
        _ => None,
    }
}

/// How a BasePart is drawn: shape and, when approximate, why and a detail. One reason per
/// part, the first that applies: the part's class (mesh, union, truss, unsupported shape),
/// then a mesh child (`specialMeshApprox`), then a `Decal` (`decalMissing`), then a `Texture`
/// (`textureMissing`).
fn classify(dom: &WeakDom, inst: &Instance) -> (Shape, Option<(Why, Option<String>)>) {
    let (shape, approx) = classify_class(inst);
    if approx.is_some() {
        return (shape, approx);
    }
    (shape, child_approximation(dom, inst))
}

fn classify_class(inst: &Instance) -> (Shape, Option<(Why, Option<String>)>) {
    let class = inst.class.as_str();
    if is_a(class, "MeshPart") {
        return (Shape::Block, Some((Why::MeshAsBox, Some("drawn as its bounding box: meshes aren't loaded yet".into()))));
    }
    if class == "NegateOperation" {
        return (Shape::Block, Some((Why::UnionAsBox, Some("negate part drawn see-through as its bounding box, as Studio shows one not yet unioned".into()))));
    }
    if is_a(class, "PartOperation") {
        return (Shape::Block, Some((Why::UnionAsBox, Some("drawn as its bounding box: union geometry isn't loaded yet".into()))));
    }
    match class {
        "WedgePart" => return (Shape::Wedge, None),
        "CornerWedgePart" => return (Shape::CornerWedge, None),
        "TrussPart" => return (Shape::Block, Some((Why::MaterialApprox, Some("truss drawn as a solid box".into())))),
        // A BasePart of its own (not a Part), a box in Studio.
        "VehicleSeat" => return (Shape::Block, None),
        _ => {}
    }
    if is_a(class, "Part") {
        return match part_shape(inst) {
            Some(s) => (s, None),
            None => (Shape::Block, Some((Why::UnsupportedShape, Some(format!("Shape {:?} drawn as a block", prop(inst, "Shape")))))),
        };
    }
    (Shape::Block, Some((Why::UnsupportedShape, Some(format!("{class} drawn as a block")))))
}

/// A direct child that changes how the part looks and isn't drawn yet: a mesh
/// (`SpecialMesh`, `BlockMesh`, `CylinderMesh`, `FileMesh`), else a `Decal`, else a `Texture`.
fn child_approximation(dom: &WeakDom, inst: &Instance) -> Option<(Why, Option<String>)> {
    let children: Vec<&Instance> = inst.children().iter().filter_map(|r| dom.get_by_ref(*r)).collect();
    if let Some(m) = children.iter().find(|c| is_a(c.class.as_str(), "DataModelMesh")) {
        let what = match enum_item(m, "MeshType", "MeshType") {
            Some(t) => format!("{} MeshType {t}", m.class),
            None => m.class.to_string(),
        };
        return Some((Why::SpecialMeshApprox, Some(format!("{what} not applied: drawn as the part's own shape at its Size"))));
    }
    // `Texture` is a `Decal` subclass: match the class exactly first.
    let face = |c: &Instance| enum_item(c, "Face", "NormalId").unwrap_or("?");
    if let Some(d) = children.iter().find(|c| c.class != "Texture" && is_a(c.class.as_str(), "Decal")) {
        return Some((Why::DecalMissing, Some(format!("{} on the {} face not drawn", d.class, face(d)))));
    }
    if let Some(t) = children.iter().find(|c| is_a(c.class.as_str(), "Texture")) {
        return Some((Why::TextureMissing, Some(format!("Texture on the {} face not drawn", face(t)))));
    }
    None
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
            if !hidden && transparency < 1.0 {
                if class == "NegateOperation" {
                    // Studio shows a loose negate part see-through (and it's invisible in game),
                    // never as a solid block hiding what it cuts away.
                    transparency = transparency.max(NEGATE_TRANSPARENCY);
                }
                let (shape, approx) = classify(dom, inst);
                let (position, rotation) = cframe(inst);
                let size = vec3(inst, "Size", Vec3::new(4.0, 1.0, 2.0));
                if let Some((why, detail)) = &approx {
                    s.approximations.push(Approximation { path: path.clone(), class: class.to_string(), why: *why, detail: detail.clone() });
                    s.counts.approximated += 1;
                } else {
                    s.counts.drawn += 1;
                }
                s.draws.push(Draw {
                    path: path.clone(),
                    class: class.to_string(),
                    shape,
                    size: size.to_array(),
                    position,
                    rotation,
                    color: color(inst),
                    transparency,
                    cast_shadow: !matches!(prop(inst, "CastShadow"), Some(Variant::Bool(false))),
                    approximated: approx.map(|a| a.0),
                });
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
                ("Root.T", Shape::Block, Some(Why::MaterialApprox)),
                ("Root.Nested.Inner", Shape::Block, None),
                ("Root.Nested.Glass", Shape::Block, None),
                ("Root.Mesh", Shape::Block, Some(Why::MeshAsBox)),
                ("Root.Union", Shape::Block, Some(Why::UnionAsBox)),
            ]
        );
        // Root, 8 parts, Nested, Inner, Glass, Ghost, Mesh, Union, Spin.
        assert_eq!(s.counts, Counts { instances: 16, parts: 13, drawn: 9, approximated: 3, not_drawn: 4 });
        assert_eq!(s.counts.drawn + s.counts.approximated + s.counts.not_drawn, s.counts.instances);
        let nd: Vec<(&str, u64)> = s.not_drawn_totals.iter().map(|(k, v)| (k.as_str(), *v)).collect();
        assert_eq!(nd, vec![("Model", 2), ("Part", 1), ("Script", 1)]);
        let glass = s.draws.iter().find(|d| d.path.ends_with("Glass")).unwrap();
        assert_eq!((glass.transparency, glass.color), (0.5, [10, 20, 30]));

        let r = s.report("root.rbxm");
        let j = serde_json::to_value(&r).unwrap();
        assert_eq!(j["kind"], "model");
        assert_eq!(j["counts"], serde_json::json!({"instances": 16, "parts": 13, "drawn": 9, "approximated": 3, "notDrawn": 4}));
        assert_eq!(j["approximatedTotals"], serde_json::json!({"meshAsBox": 1, "unionAsBox": 1, "materialApprox": 1}));
        assert_eq!(j["approximated"][0]["path"], "Root.T");
        assert_eq!(j["approximated"][1]["why"], "meshAsBox");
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
        assert!(bare.size.iter().all(|v| *v > 0.0), "{:?}", bare.size);
        assert_eq!(bare.position, [0.0; 3]);
        // BrickColor 21 is Bright red (196, 40, 28).
        assert_eq!(s.draws[1].color, [196, 40, 28]);
    }

    fn enum_value(enum_name: &str, item: &str) -> u32 {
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
    fn scene_mesh_decal_and_texture_children_are_approximated() {
        assert!(is_a("Texture", "Decal"), "Texture must be matched before Decal");
        let s = one_model(|dom, m| {
            let h = dom.insert(m, part("Part", "Handle", (0.0, 0.0, 0.0), (2.0, 2.0, 2.0)));
            dom.insert(h, InstanceBuilder::new("SpecialMesh").with_property("MeshType", Enum::from_u32(enum_value("MeshType", "FileMesh"))));
            dom.insert(h, InstanceBuilder::new("Decal").with_property("Face", Enum::from_u32(enum_value("NormalId", "Top"))));
            let b = dom.insert(m, part("Part", "Brick", (5.0, 0.0, 0.0), (2.0, 2.0, 2.0)));
            dom.insert(b, InstanceBuilder::new("BlockMesh"));
            let sign = dom.insert(m, part("Part", "Sign", (10.0, 0.0, 0.0), (6.0, 3.0, 0.2)));
            dom.insert(sign, InstanceBuilder::new("Decal").with_property("Face", Enum::from_u32(enum_value("NormalId", "Front"))));
            let wall = dom.insert(m, part("Part", "Wall", (20.0, 0.0, 0.0), (6.0, 3.0, 1.0)));
            dom.insert(wall, InstanceBuilder::new("Texture").with_property("Face", Enum::from_u32(enum_value("NormalId", "Back"))));
            // A truss keeps its class reason; a decal on it doesn't add a second entry.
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
                ("M.Brick", Some(Why::SpecialMeshApprox)),
                ("M.Sign", Some(Why::DecalMissing)),
                ("M.Wall", Some(Why::TextureMissing)),
                ("M.Truss", Some(Why::MaterialApprox)),
                ("M.Plain", None),
            ]
        );
        assert_eq!((s.counts.drawn, s.counts.approximated), (1, 5));
        assert_eq!(s.counts.drawn + s.counts.approximated + s.counts.not_drawn, s.counts.instances);
        let detail = |p: &str| s.approximations.iter().find(|a| a.path == p).unwrap().detail.clone().unwrap();
        assert!(detail("M.Handle").contains("SpecialMesh MeshType FileMesh"), "{}", detail("M.Handle"));
        assert!(detail("M.Brick").contains("BlockMesh"), "{}", detail("M.Brick"));
        assert!(detail("M.Sign").contains("Front face"), "{}", detail("M.Sign"));
        assert!(detail("M.Wall").contains("Back face"), "{}", detail("M.Wall"));
        let j = serde_json::to_value(s.report("m.rbxm")).unwrap();
        assert_eq!(
            j["approximatedTotals"],
            serde_json::json!({"specialMeshApprox": 2, "decalMissing": 1, "textureMissing": 1, "materialApprox": 1})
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
        assert!(s.approximations[0].detail.as_deref().unwrap().contains("negate"));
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
}

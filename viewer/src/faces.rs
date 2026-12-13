//! Where a `Decal` or `Texture` goes on a part's shape, measured in Studio 0.750 (spikes S8 and
//! S11, design section 4.7).
//!
//! An image is laid on a face by the point's place in the unit mesh, worked out for every
//! pixel (`render.rs`), so a face needs no triangles of its own: a Wedge's slope carries both
//! its Front and its Top image, and a round shape's faces meet inside its triangles. No image
//! is mirrored; each covers its whole face. On a mesh from a file each triangle belongs to one
//! face, so there the face's triangles are a mesh of their own ([`sheet`]).

use std::sync::Arc;

use glam::Vec3;

use crate::mesh::{Shape, TriMesh, Vertex};
use crate::picture::Picture;

/// How one face maps the unit mesh to an image: across is `0.5 + right . p`, down is
/// `0.5 - up . p`, for a point `p` of the mesh whose normal leans toward `normal`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FaceMap {
    pub normal: Vec3,
    pub right: Vec3,
    pub up: Vec3,
    pub bend: Bend,
}

/// How a face follows a round shape.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Bend {
    /// Flat, seen straight on.
    Flat,
    /// The quarter turn around `normal`: on the axes with a 1, `p` over its depth along
    /// `normal` (the cube around a ball; the four sides of a cylinder).
    Round(Vec3),
    /// Flat, but only on the quarter turn around `normal` (a Head).
    Quarter,
}

/// An image on one face of a part.
#[derive(Debug, Clone, PartialEq)]
pub struct FaceImage {
    pub picture: Arc<Picture>,
    pub map: FaceMap,
    /// On a mesh from a file: the face's own triangles, with the image's place as their uvs.
    pub sheet: Option<Arc<TriMesh>>,
    /// `Color3`, sRGB 0 to 1 (or more).
    pub color: [f32; 3],
    pub transparency: f32,
    /// A `Texture`: how many tiles the face has across and down, and the offset in tiles.
    pub tiles: Option<[f32; 4]>,
}

/// An image on a mesh's own uvs, over the part's colour where it is clear.
#[derive(Debug, Clone, PartialEq)]
pub struct Skin {
    pub picture: Arc<Picture>,
    /// `VertexColor` of a `SpecialMesh`.
    pub color: [f32; 3],
}

/// A `SurfaceAppearance` on a mesh's own uvs.
#[derive(Debug, Clone, PartialEq)]
pub struct Surface {
    /// Colour, normal, roughness and metalness; None where it names none.
    pub maps: [Option<Arc<Picture>>; 4],
    pub alpha: Alpha,
    /// Its `Color`, over the colour map.
    pub color: [f32; 3],
}

/// What the colour map's alpha does (`AlphaMode`). The shader knows them by number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Alpha {
    /// Where it is clear the part's colour shows.
    Overlay = 0,
    /// Where it is clear there is a hole.
    Holes = 1,
    /// Where it is solid the part's colour tints it.
    Tint = 2,
    Nothing = 3,
}

/// The map of face `face` (a `NormalId` name) on `shape`; None where Studio draws no image.
pub fn face_map(shape: Shape, face: &str) -> Option<FaceMap> {
    let (x, y, z) = (Vec3::X, Vec3::Y, Vec3::Z);
    let (normal, right, up) = match face {
        "Front" => (-z, -x, y),
        "Back" => (z, x, y),
        "Right" => (x, -z, y),
        "Left" => (-x, z, y),
        // Two shapes turn one of these half round.
        "Top" if shape == Shape::CornerWedge => (y, x, -z),
        "Top" => (y, -x, z),
        "Bottom" if matches!(shape, Shape::Ball | Shape::Cylinder) => (-y, -x, -z),
        "Bottom" => (-y, x, z),
        _ => return None,
    };
    let bend = |axis: Vec3| if normal.dot(axis) == 0.0 { Bend::Round(Vec3::ONE - axis) } else { Bend::Flat };
    let map = |bend| Some(FaceMap { normal, right, up, bend });
    match shape {
        Shape::Block | Shape::Wedge | Shape::CornerWedge => map(Bend::Flat),
        Shape::Ball => map(Bend::Round(Vec3::ONE)),
        Shape::Cylinder => map(bend(x)),
        Shape::UprightCylinder => map(bend(y)),
        // The image is as large as the head, which is a little smaller than its box.
        Shape::Head if face == "Front" => Some(FaceMap { normal, right: right / 0.962, up: up / 0.962, bend: Bend::Quarter }),
        Shape::Head | Shape::Truss | Shape::Mesh | Shape::Terrain | Shape::Water => None,
    }
}

impl FaceMap {
    /// Where `p`, a point of the unit mesh with normal `n`, is in the image (from its top
    /// left), if this face has it. The shader does the same.
    pub fn uv(&self, p: Vec3, n: Vec3) -> Option<[f32; 2]> {
        let depth = p.dot(self.normal);
        let q = match self.bend {
            Bend::Round(axes) => p * (Vec3::ONE - axes) + p * axes / (2.0 * depth),
            _ => p,
        };
        let uv = [0.5 + q.dot(self.right), 0.5 - q.dot(self.up)];
        let on = match self.bend {
            Bend::Flat => true,
            Bend::Round(_) => depth > 0.0 && uv.iter().all(|c| (-0.001..=1.001).contains(c)),
            Bend::Quarter => p.dot(self.right).abs() * 0.962 <= depth,
        };
        (on && n.dot(self.normal) > 0.01).then_some(uv)
    }

    /// The face's size in studs on a mesh scaled by `scale`: across, down.
    pub fn studs(&self, scale: Vec3) -> [f32; 2] {
        [self.right, self.up].map(|a| Vec3::select(a.cmpne(Vec3::ZERO), scale.abs(), Vec3::ZERO).max_element())
    }
}

/// Which face of a mesh a triangle with normal `n` (of any length, before `Size`) belongs to:
/// the normal's largest axis. At 45 degrees X comes before the others, then Bottom, then Front
/// and Back, then Top.
pub fn mesh_face(n: Vec3) -> &'static str {
    let a = n.abs();
    let least = a.max_element() * (1.0 - 1e-3);
    match () {
        _ if a.x >= least => if n.x > 0.0 { "Right" } else { "Left" },
        _ if a.y >= least && n.y < 0.0 => "Bottom",
        _ if a.z >= least => if n.z > 0.0 { "Back" } else { "Front" },
        _ => "Top",
    }
}

/// The triangles of `mesh` on one face, where the image lies straight over them: over the
/// bounds of the whole mesh, or (a union) of these triangles alone. None when there are none.
pub fn sheet(mesh: &TriMesh, face: &str, whole: bool) -> Option<TriMesh> {
    let map = face_map(Shape::Block, face)?;
    let at = |i: &u32| Vec3::from(mesh.vertices[*i as usize].pos);
    let on = |t: &&[u32]| {
        let n = (at(&t[1]) - at(&t[0])).cross(at(&t[2]) - at(&t[0]));
        n != Vec3::ZERO && n.is_finite() && mesh_face(n) == face
    };
    let own: Vec<u32> = mesh.indices.chunks_exact(3).filter(on).flatten().copied().collect();
    let first = at(own.first()?);
    let (lo, hi) = match whole {
        true => (mesh.min, mesh.max),
        false => own.iter().map(at).fold((first, first), |(lo, hi), p| (lo.min(p), hi.max(p))),
    };
    let size = (hi - lo).max(Vec3::splat(1e-6));
    // One vertex for each used: a face can be a few triangles of a big mesh.
    let (mut seen, mut vertices) = (std::collections::HashMap::new(), vec![]);
    let indices = own.iter().map(|i| {
        *seen.entry(*i).or_insert_with(|| {
            let p = (at(i) - (lo + hi) * 0.5) / size;
            vertices.push(Vertex { uv: [0.5 + p.dot(map.right), 0.5 - p.dot(map.up)], ..mesh.vertices[*i as usize] });
            vertices.len() as u32 - 1
        })
    });
    let indices = indices.collect();
    Some(TriMesh::new(vertices, indices))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FACES: [&str; 6] = ["Front", "Back", "Right", "Left", "Top", "Bottom"];

    /// The table of S8: which way an image's right and up go on each shape's faces.
    #[test]
    fn faces_turn_as_studio_turns_them() {
        let way = |s: Shape, f: &str| face_map(s, f).map(|m| (m.right, m.up));
        let (x, y, z) = (Vec3::X, Vec3::Y, Vec3::Z);
        for s in [Shape::Block, Shape::Wedge, Shape::CornerWedge, Shape::Ball, Shape::Cylinder, Shape::UprightCylinder] {
            assert_eq!(way(s, "Front"), Some((-x, y)), "{s:?}");
            assert_eq!(way(s, "Back"), Some((x, y)), "{s:?}");
            assert_eq!(way(s, "Right"), Some((-z, y)), "{s:?}");
            assert_eq!(way(s, "Left"), Some((z, y)), "{s:?}");
            assert_eq!(way(s, "Top"), Some(if s == Shape::CornerWedge { (x, -z) } else { (-x, z) }), "{s:?}");
            let turned = matches!(s, Shape::Ball | Shape::Cylinder);
            assert_eq!(way(s, "Bottom"), Some(if turned { (-x, -z) } else { (x, z) }), "{s:?}");
            for f in FACES {
                let m = face_map(s, f).unwrap();
                assert!(m.right.cross(m.up).abs_diff_eq(m.normal, 1e-6), "{s:?} {f} isn't mirrored");
            }
        }
        assert!(FACES.iter().all(|f| face_map(Shape::Truss, f).is_none() && face_map(Shape::Mesh, f).is_none()));
        assert_eq!(FACES.iter().filter(|f| face_map(Shape::Head, f).is_some()).count(), 1);
    }

    /// Every point of every shape's mesh is on the faces Studio gives it, inside the image.
    #[test]
    fn faces_cover_each_shape_once_and_slopes_twice() {
        for s in Shape::UNIT {
            let mesh = crate::mesh::unit(s);
            for t in mesh.indices.chunks(3) {
                let v = [0, 1, 2].map(|k| mesh.vertices[t[k] as usize]);
                let p = v.iter().map(|v| Vec3::from(v.pos)).sum::<Vec3>() / 3.0;
                let n = (v.iter().map(|v| Vec3::from(v.normal)).sum::<Vec3>() / 3.0).normalize();
                let on: Vec<(&str, [f32; 2])> = FACES.iter().filter_map(|f| Some((*f, face_map(s, f)?.uv(p, n)?))).collect();
                assert!(on.iter().all(|(_, uv)| uv.iter().all(|c| (-0.001..=1.001).contains(c))), "{s:?} {p} {on:?}");
                let slope = matches!(s, Shape::Wedge | Shape::CornerWedge) && n.abs().max_element() < 0.99;
                let many = if slope { 2 } else { 1 };
                match s {
                    Shape::Head => assert_eq!(on.len(), usize::from(p.x.abs() <= -p.z && n.z < -0.01), "{p} {n} {on:?}"),
                    _ => assert_eq!(on.len(), many, "{s:?} {p} {on:?}"),
                }
            }
        }
        let names = |s: Shape, p: Vec3, n: Vec3| FACES.into_iter().filter(|f| face_map(s, f).unwrap().uv(p, n).is_some()).collect::<Vec<_>>();
        assert_eq!(names(Shape::Wedge, Vec3::ZERO, Vec3::new(0., 1., -1.)), ["Front", "Top"]);
        assert_eq!(names(Shape::CornerWedge, Vec3::ZERO, Vec3::new(-1., 1., 0.)), ["Left", "Top"]);
        assert_eq!(names(Shape::CornerWedge, Vec3::ZERO, Vec3::new(0., 1., 1.)), ["Back", "Top"]);
    }

    /// S11's rules for meshes: every triangle on one face, ties at 45 degrees, and the image over
    /// the whole mesh or over the face's own triangles.
    #[test]
    fn faces_of_meshes_take_triangles_by_their_normal() {
        for (n, face) in [
            ((1., 1., 1.), "Right"),
            ((-1., -1., 0.), "Left"),
            ((0., -1., 1.), "Bottom"),
            ((0., 1., -1.), "Front"),
            ((0., 1., 1.), "Back"),
            ((0., 1.1, 1.), "Top"),
            ((0.1, -2., 1.), "Bottom"),
        ] {
            assert_eq!(mesh_face(n.into()), face, "{n:?}");
        }
        // A wedge is a mesh whose slope (45 degrees) is its Front; it has no Top.
        let wedge = crate::mesh::unit(Shape::Wedge);
        let of = |f: &str, whole| sheet(&wedge, f, whole);
        assert!(of("Top", true).is_none());
        let front = of("Front", true).unwrap();
        assert_eq!(front.indices.len(), 6);
        let uv = |m: &TriMesh, p: [f32; 3]| m.vertices.iter().find(|v| v.pos == p).unwrap().uv;
        // As on a Block's Front: the image's left is at +X.
        assert_eq!((uv(&front, [0.5, 0.5, 0.5]), uv(&front, [-0.5, -0.5, -0.5])), ([0., 0.], [1., 1.]));
        assert_eq!(FACES.iter().filter_map(|f| of(f, true)).map(|m| m.indices.len()).sum::<usize>(), wedge.indices.len(), "each triangle once");
        // Two steps: the Top of the lower one alone, or within the whole.
        let mut v = wedge.vertices.clone();
        v.retain(|v| v.normal == [0., -1., 0.]);
        v.iter_mut().for_each(|v| v.normal = [0., 1., 0.]);
        v.iter_mut().for_each(|v| v.pos = [v.pos[0] * 0.5, 0.0, v.pos[2]]);
        v.reverse();
        let far = Vertex { pos: [1.5, 0., 0.], ..v[0] };
        v.extend([far, Vertex { pos: [1.5, 0.1, 0.], ..far }, Vertex { pos: [1.5, 0., 0.1], ..far }]);
        let n = v.len() as u32;
        let m = TriMesh::new(v, (0..n).collect());
        let span = |whole| sheet(&m, "Top", whole).unwrap().vertices.iter().map(|v| v.uv[0]).fold((2f32, -2f32), |(a, b), u| (a.min(u), b.max(u)));
        assert_eq!(span(false), (0., 1.));
        let (a, b) = span(true);
        assert!((a - 1.25 / 1.75).abs() < 1e-5 && (b - 1.0).abs() < 1e-5, "{a} {b}");
    }

    #[test]
    fn faces_of_round_shapes_bend_the_image() {
        // 30 degrees up from the Front axis of a ball: tan 30 = 0.577 of the way to the edge.
        let p = Vec3::new(0.0, 0.25, -0.433_012_7);
        let [u, v] = face_map(Shape::Ball, "Front").unwrap().uv(p, p).unwrap();
        assert!((u - 0.5).abs() < 1e-5 && (v - (0.5 - 0.5 * 0.577_350_3)).abs() < 1e-5, "{u} {v}");
        // A cylinder bends it around X only.
        let p = Vec3::new(-0.25, 0.25, -0.433_012_7);
        let [u, v] = face_map(Shape::Cylinder, "Front").unwrap().uv(p, Vec3::new(0., 0.5, -0.866)).unwrap();
        assert!((u - 0.75).abs() < 1e-5 && (v - 0.211_324_9).abs() < 1e-5, "{u} {v}");
        assert_eq!(face_map(Shape::Cylinder, "Front").unwrap().studs(Vec3::new(8., 6., 6.)), [8.0, 6.0]);
        assert_eq!(face_map(Shape::Head, "Front").unwrap().studs(Vec3::new(2., 3., 2.)), [2.0, 3.0]);
    }
}

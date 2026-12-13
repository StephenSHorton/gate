//! Triangle meshes, and every bit of part-shape geometry: the unit meshes, the truss, and how
//! a part's `Size` scales them. Union meshes come from `solid.rs`.
//!
//! **Measured in Studio 0.750** (spikes S8 and S11, design section 4.1), by raycasts for the part
//! shapes and from pictures for the mesh children and the truss: Cylinder along X with its diameter
//! from the smaller of Y/Z; Ball the sphere inscribed in the smallest axis; Wedge full height
//! at the back (+Z), sloping down to the bottom-front edge (-Z, the front face); CornerWedge
//! with its apex above the (+X, -Z) corner.

use std::sync::{Arc, LazyLock};

use glam::Vec3;
use serde::Serialize;

/// A part's drawn shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Shape {
    Block,
    Ball,
    Cylinder,
    Wedge,
    CornerWedge,
    /// A `CylinderMesh`, or a tall `Head`: a cylinder along Y.
    UprightCylinder,
    /// `MeshType` Head: an upright cylinder with rounded edges, a little smaller than its box.
    Head,
    /// Bars, see [`truss`].
    Truss,
    /// Triangles from the file (a union).
    Mesh,
    /// A chunk of terrain, in world studs (`terrain_mesh.rs`), and of its water.
    Terrain,
    Water,
}

impl Shape {
    /// The ones with a unit mesh, in the enum's order.
    pub const UNIT: [Shape; 7] = [Shape::Block, Shape::Ball, Shape::Cylinder, Shape::Wedge, Shape::CornerWedge, Shape::UprightCylinder, Shape::Head];
}

/// The scale applied to the unit mesh to fill a box of `size`. A `MeshType` Sphere doesn't
/// follow Ball's rule (`scene.rs`).
pub fn mesh_scale(shape: Shape, size: Vec3) -> Vec3 {
    match shape {
        Shape::Ball => Vec3::splat(size.min_element()),
        Shape::Cylinder => {
            let d = size.y.min(size.z);
            Vec3::new(size.x, d, d)
        }
        Shape::UprightCylinder | Shape::Head => {
            let d = size.x.min(size.z);
            Vec3::new(d, size.y, d)
        }
        _ => size,
    }
}

/// One vertex of a mesh.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Vertex {
    pub pos: [f32; 3],
    pub normal: [f32; 3],
    /// Where an image goes on a mesh from a file, from its top left; 0 on the others
    /// (`faces.rs` puts decals on them).
    pub uv: [f32; 2],
    /// sRGB; counts only in a part with `Draw::vertex_colors`.
    pub color: [u8; 4],
}

/// A triangle list, counter-clockwise seen from outside. Shared by every part that uses it.
#[derive(Clone, PartialEq)]
pub struct TriMesh {
    pub vertices: Vec<Vertex>,
    /// Three a triangle, each below `vertices.len()`.
    pub indices: Vec<u32>,
    /// The box around the vertices.
    pub min: Vec3,
    pub max: Vec3,
}

impl std::fmt::Debug for TriMesh {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "TriMesh({} triangles, {} to {})", self.indices.len() / 3, self.min, self.max)
    }
}

impl TriMesh {
    /// `indices` must fit `vertices` (whoever reads them from a file checks).
    pub fn new(vertices: Vec<Vertex>, indices: Vec<u32>) -> TriMesh {
        let (mut min, mut max) = (Vec3::INFINITY, Vec3::NEG_INFINITY);
        for v in &vertices {
            (min, max) = (min.min(v.pos.into()), max.max(v.pos.into()));
        }
        if vertices.is_empty() {
            (min, max) = (Vec3::ZERO, Vec3::ZERO);
        }
        TriMesh { vertices, indices, min, max }
    }

    /// The mesh seen from both sides (`DoubleSided`): every triangle again, turned round.
    pub fn both_sides(&self) -> TriMesh {
        let n = self.vertices.len() as u32;
        let back = self.vertices.iter().map(|v| Vertex { normal: v.normal.map(|c| -c), ..*v });
        let turned = self.indices.chunks_exact(3).flat_map(|t| [t[0] + n, t[2] + n, t[1] + n]);
        TriMesh {
            vertices: self.vertices.iter().copied().chain(back).collect(),
            indices: self.indices.iter().copied().chain(turned).collect(),
            ..*self
        }
    }

    /// How far along `dir` (in its lengths) a ray first enters the mesh, if it does. Only
    /// faces seen from outside count, as only they are drawn.
    pub fn hit(&self, from: Vec3, dir: Vec3) -> Option<f32> {
        self.hit_side(from, dir, 1.0)
    }

    /// [`TriMesh::hit`], or with `side` -1 only the faces seen from inside: what is drawn of a
    /// mirrored mesh.
    pub fn hit_side(&self, from: Vec3, dir: Vec3, side: f32) -> Option<f32> {
        // The box first: most parts end here. Padded, as a flat mesh has a box of no depth.
        let pad = Vec3::splat(1e-4) + (self.max - self.min) * 1e-4;
        let (a, b) = ((self.min - pad - from) / dir, (self.max + pad - from) / dir);
        let (near, far) = (a.min(b).max_element(), a.max(b).min_element());
        if !near.is_finite() || near > far || far < 0.0 {
            return None;
        }
        let at = |i: u32| Vec3::from(self.vertices[i as usize].pos);
        self.indices
            .chunks_exact(3)
            .filter_map(|t| {
                let a = at(t[0]);
                let (e1, e2, s) = (at(t[1]) - a, at(t[2]) - a, from - a);
                let p = dir.cross(e2);
                let det = e1.dot(p);
                let q = s.cross(e1);
                let (u, v, t) = (s.dot(p) / det, dir.dot(q) / det, e2.dot(q) / det);
                // A hair over the edge counts, so no ray slips between two triangles.
                (det * side > 0.0 && u >= -1e-5 && v >= -1e-5 && u + v <= 1.0 + 1e-5 && t > 0.0).then_some(t)
            })
            .min_by(f32::total_cmp)
    }
}

/// The shape's unit mesh, in [-0.5, 0.5]^3, made once. A shape without one gives the block.
pub fn unit(shape: Shape) -> Arc<TriMesh> {
    static UNITS: LazyLock<Vec<Arc<TriMesh>>> = LazyLock::new(|| Shape::UNIT.iter().map(|s| Arc::new(Mesh(unit_mesh(*s)).done())).collect());
    UNITS[Shape::UNIT.iter().position(|s| *s == shape).unwrap_or(0)].clone()
}

/// `TrussPart.Style`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TrussStyle {
    Alternating,
    Bridge,
    NoSupports,
}

/// The longest truss drawn as bars, in cells of 2 studs.
pub const TRUSS_MAX_CELLS: u32 = 64;

/// A truss as bars of 0.25 studs: `cells` cells of 2 studs along `axis` (0 X, 1 Y, 2 Z), each
/// framed by the 12 edges of its cube, with diagonals by `style`. In studs, centred.
///
/// As S11 saw them in Studio: `Alternating` has one diagonal on each side, all turning at every
/// cell, counted from the minus end; `Bridge` only on two sides, turning once, halfway, and
/// none in a truss of one cell.
pub fn truss(cells: u32, axis: usize, style: TrussStyle) -> TriMesh {
    const BAR: f32 = 0.25;
    let mut m = Mesh::default();
    // Built along Y, then turned by moving every axis one place round, which keeps the winding.
    let turn = |p: Vec3| match axis {
        0 => Vec3::new(p.y, p.z, p.x),
        2 => Vec3::new(p.z, p.x, p.y),
        _ => p,
    };
    let half = cells as f32;
    // The four long bars, whole; the bars across fit between them, so no two faces overlap.
    for (x, z) in [(-1., -1.), (1., -1.), (1., 1.), (-1., 1.)] {
        let c = Vec3::new(x, 0., z) * (1.0 - BAR / 2.0);
        m.box_at(c, Vec3::new(BAR / 2.0, half, BAR / 2.0), [true; 3], turn);
    }
    let inner = 1.0 - BAR;
    for k in 0..=cells {
        // Between two cells their bars touch: one of twice the width.
        let (lo, hi) = (if k == 0 { 0.0 } else { -BAR }, if k == cells { 0.0 } else { BAR });
        let (y, hy) = (k as f32 * 2.0 - half + (lo + hi) / 2.0, (hi - lo) / 2.0);
        for s in [-1., 1.] {
            let c = s * (1.0 - BAR / 2.0);
            m.box_at(Vec3::new(c, y, 0.), Vec3::new(BAR / 2.0, hy, inner), [true, true, false], turn);
            m.box_at(Vec3::new(0., y, c), Vec3::new(inner, hy, BAR / 2.0), [false, true, true], turn);
        }
    }
    for k in 0..cells {
        let y = k as f32 * 2.0 + 1.0 - half;
        for (side, s) in [(Vec3::X, -1.), (Vec3::X, 1.), (Vec3::Z, -1.), (Vec3::Z, 1.)] {
            // Going up toward the back on an X side, toward the right on a Z side.
            let rising = match style {
                TrussStyle::NoSupports => continue,
                // Upright, the X sides. Lying down, the sides that stand, so it rises to the
                // middle like a roof.
                TrussStyle::Bridge if cells == 1 || (side == Vec3::Z) != (axis == 2) => continue,
                TrussStyle::Bridge => (k >= cells / 2) == (axis == 1),
                TrussStyle::Alternating => (k % 2 == 0) == ((s > 0.) == (side == Vec3::X)),
            };
            let across = Vec3::new(side.z, 0., side.x) * if rising { 1. } else { -1. };
            // The bar from corner to corner of the opening, cut off at its frame.
            let (a, b) = (inner, inner - BAR * std::f32::consts::SQRT_2 / 2.0);
            let ring = [(-a, -a), (-b, -a), (a, b), (a, a), (b, a), (-a, -b)].map(|(u, v)| across * u + Vec3::Y * (v + y));
            let (out, back) = (side * s, side * s * inner);
            for (at, n) in [(out, out), (back, -out)] {
                let p = ring.map(|r| r + at);
                for t in 1..5 {
                    m.flat_tri([p[0], p[t], p[t + 1]].map(turn), turn(n));
                }
            }
            for (p, q) in [(ring[1], ring[2]), (ring[4], ring[5])] {
                let n = ((p + q) / 2.0 - Vec3::Y * y).normalize();
                m.flat_quad([p + out, q + out, q + back, p + back].map(turn), turn(n));
            }
        }
    }
    m.done()
}

/// The unit mesh of a shape, three vertices a triangle.
fn unit_mesh(shape: Shape) -> Vec<Vertex> {
    let mut m = Mesh::default();
    let h = 0.5;
    match shape {
        Shape::Block => {
            for n in [Vec3::X, -Vec3::X, Vec3::Y, -Vec3::Y, Vec3::Z, -Vec3::Z] {
                let up = if n.y.abs() > 0.5 { Vec3::Z } else { Vec3::Y };
                let r = up.cross(n);
                let c = |a: f32, b: f32| (n + r * a + up * b) * h;
                m.flat_quad([c(-1., -1.), c(1., -1.), c(1., 1.), c(-1., 1.)], n);
            }
        }
        Shape::Wedge => {
            let v = |x: f32, y: f32, z: f32| Vec3::new(x, y, z) * h;
            m.flat_quad([v(-1., -1., -1.), v(1., -1., -1.), v(1., -1., 1.), v(-1., -1., 1.)], -Vec3::Y);
            m.flat_quad([v(-1., -1., 1.), v(1., -1., 1.), v(1., 1., 1.), v(-1., 1., 1.)], Vec3::Z);
            m.flat_quad([v(-1., 1., 1.), v(1., 1., 1.), v(1., -1., -1.), v(-1., -1., -1.)], Vec3::new(0., 1., -1.).normalize());
            for x in [-1., 1.] {
                m.flat_tri([v(x, -1., -1.), v(x, -1., 1.), v(x, 1., 1.)], Vec3::X * x);
            }
        }
        Shape::CornerWedge => {
            let v = |x: f32, y: f32, z: f32| Vec3::new(x, y, z) * h;
            let apex = v(1., 1., -1.);
            m.flat_quad([v(-1., -1., -1.), v(1., -1., -1.), v(1., -1., 1.), v(-1., -1., 1.)], -Vec3::Y);
            m.flat_tri([v(1., -1., -1.), v(1., -1., 1.), apex], Vec3::X);
            m.flat_tri([v(-1., -1., -1.), v(1., -1., -1.), apex], -Vec3::Z);
            let back = [v(-1., -1., 1.), v(1., -1., 1.), apex];
            m.flat_tri(back, face_normal(back, Vec3::new(0., 1., 1.)));
            let left = [v(-1., -1., -1.), v(-1., -1., 1.), apex];
            m.flat_tri(left, face_normal(left, Vec3::new(-1., 1., 0.)));
        }
        Shape::Ball => {
            let (rings, segs) = (16, 24);
            let p = |i: usize, j: usize| {
                let th = std::f32::consts::PI * i as f32 / rings as f32;
                let ph = std::f32::consts::TAU * j as f32 / segs as f32;
                Vec3::new(th.sin() * ph.cos(), th.cos(), th.sin() * ph.sin())
            };
            for i in 0..rings {
                for j in 0..segs {
                    let (a, b, c, d) = (p(i, j), p(i + 1, j), p(i + 1, j + 1), p(i, j + 1));
                    if i != 0 {
                        m.smooth_tri([a * h, b * h, d * h], [a, b, d]);
                    }
                    if i != rings - 1 {
                        m.smooth_tri([b * h, c * h, d * h], [b, c, d]);
                    }
                }
            }
        }
        Shape::UprightCylinder => {
            // The one along X with every axis moved one place round, which keeps the winding.
            let up = |[x, y, z]: [f32; 3]| [z, x, y];
            return unit_mesh(Shape::Cylinder).into_iter().map(|v| Vertex { pos: up(v.pos), normal: up(v.normal), ..v }).collect();
        }
        Shape::Head => {
            // Studio's own head.mesh: edges rounded by a quarter circle of radius R.
            const R: f32 = 0.2405;
            let segs = 36;
            let ring = |j: usize| {
                let a = (5.0 + 360.0 * j as f32 / segs as f32).to_radians();
                Vec3::new(a.sin(), 0., a.cos())
            };
            // (angle up, height of the circle's centre), from the bottom's edge to the top's.
            let quarter = [0., 22.5, 45., 67.5, 90.].map(f32::to_radians);
            let steps: Vec<(f32, f32)> = quarter.iter().rev().map(|a| (-a, -R)).chain(quarter.iter().map(|a| (*a, R))).collect();
            let at = |(a, y): (f32, f32), r: Vec3| (r * (R + R * a.cos()) + Vec3::Y * (y + R * a.sin()), r * a.cos() + Vec3::Y * a.sin());
            for j in 0..segs {
                let (r0, r1) = (ring(j), ring(j + 1));
                for s in steps.windows(2) {
                    let [(a, na), (b, nb), (c, nc), (d, nd)] = [at(s[0], r0), at(s[0], r1), at(s[1], r1), at(s[1], r0)];
                    m.smooth_tri([a, b, c], [na, nb, nc]);
                    m.smooth_tri([a, c, d], [na, nc, nd]);
                }
                for s in [-1., 1.] {
                    let c = Vec3::Y * (2.0 * R * s);
                    m.flat_tri([c, c + r0 * R, c + r1 * R], Vec3::Y * s);
                }
            }
        }
        // Not unit meshes.
        Shape::Truss | Shape::Mesh | Shape::Terrain | Shape::Water => {}
        Shape::Cylinder => {
            let segs = 32;
            let ring = |j: usize| {
                let a = std::f32::consts::TAU * j as f32 / segs as f32;
                Vec3::new(0., a.cos(), a.sin())
            };
            for j in 0..segs {
                let (r0, r1) = (ring(j), ring(j + 1));
                let (a0, a1) = (r0 * h - Vec3::X * h, r1 * h - Vec3::X * h);
                let (b0, b1) = (r0 * h + Vec3::X * h, r1 * h + Vec3::X * h);
                m.smooth_tri([a0, b0, b1], [r0, r0, r1]);
                m.smooth_tri([a0, b1, a1], [r0, r1, r1]);
                m.flat_tri([-Vec3::X * h, a0, a1], -Vec3::X);
                m.flat_tri([Vec3::X * h, b0, b1], Vec3::X);
            }
        }
    }
    m.0
}

fn face_normal(t: [Vec3; 3], outward: Vec3) -> Vec3 {
    let n = (t[1] - t[0]).cross(t[2] - t[0]).normalize();
    if n.dot(outward) < 0.0 {
        -n
    } else {
        n
    }
}

#[derive(Default)]
struct Mesh(Vec<Vertex>);

impl Mesh {
    /// A triangle, wound counter-clockwise as seen from the side `outward` points to.
    fn tri(&mut self, mut p: [Vec3; 3], mut n: [Vec3; 3], outward: Vec3) {
        if (p[1] - p[0]).cross(p[2] - p[0]).dot(outward) < 0.0 {
            p.swap(1, 2);
            n.swap(1, 2);
        }
        for k in 0..3 {
            self.0.push(Vertex { pos: p[k].to_array(), normal: n[k].normalize().to_array(), uv: [0.0; 2], color: [255; 4] });
        }
    }
    fn flat_tri(&mut self, p: [Vec3; 3], n: Vec3) {
        self.tri(p, [n; 3], n);
    }
    fn smooth_tri(&mut self, p: [Vec3; 3], n: [Vec3; 3]) {
        self.tri(p, n, n[0] + n[1] + n[2]);
    }
    fn flat_quad(&mut self, q: [Vec3; 4], n: Vec3) {
        self.flat_tri([q[0], q[1], q[2]], n);
        self.flat_tri([q[0], q[2], q[3]], n);
    }
    /// A box by its centre and half size, with its two faces on each axis `faces` names.
    fn box_at(&mut self, c: Vec3, half: Vec3, faces: [bool; 3], turn: impl Fn(Vec3) -> Vec3) {
        for (axis, _) in Vec3::AXES.into_iter().zip(faces).filter(|f| f.1) {
            let (u, v) = (Vec3::new(axis.y, axis.z, axis.x), Vec3::new(axis.z, axis.x, axis.y));
            for n in [axis, -axis] {
                let q = [(-1., -1.), (1., -1.), (1., 1.), (-1., 1.)].map(|(a, b)| turn(c + (n + u * a + v * b) * half));
                self.flat_quad(q, turn(n));
            }
        }
    }
    fn done(self) -> TriMesh {
        let n = self.0.len() as u32;
        TriMesh::new(self.0, (0..n).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mesh_shapes_fit_the_unit_box_and_face_outward() {
        for shape in Shape::UNIT {
            let m = unit_mesh(shape);
            assert!(!m.is_empty() && m.len().is_multiple_of(3), "{shape:?}");
            let (mut lo, mut hi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
            for t in m.chunks(3) {
                let p: Vec<Vec3> = t.iter().map(|v| Vec3::from(v.pos)).collect();
                for q in &p {
                    lo = lo.min(*q);
                    hi = hi.max(*q);
                }
                // Wound counter-clockwise from outside: the winding normal points away from the
                // shape's centre (every unit mesh is convex and contains the origin's side).
                let wn = (p[1] - p[0]).cross(p[2] - p[0]);
                let c = (p[0] + p[1] + p[2]) / 3.0;
                let inner = match shape {
                    Shape::Wedge => Vec3::new(0., -0.25, 0.25),
                    Shape::CornerWedge => Vec3::new(0.25, -0.35, -0.25),
                    _ => Vec3::ZERO,
                };
                assert!(wn.dot(c - inner) > 0.0, "{shape:?} triangle {p:?} winds inward");
            }
            assert!(lo.cmpge(Vec3::splat(-0.5001)).all() && hi.cmple(Vec3::splat(0.5001)).all(), "{shape:?} {lo} {hi}");
            // A Head is 0.962 of its box.
            let span = if shape == Shape::Head { 0.957 } else { 0.99 };
            assert!((hi - lo).cmpgt(Vec3::splat(span)).all(), "{shape:?} spans the box: {lo} {hi}");
        }
        assert_eq!(mesh_scale(Shape::Ball, Vec3::new(4., 2., 3.)), Vec3::splat(2.));
        assert_eq!(mesh_scale(Shape::Cylinder, Vec3::new(6., 2., 3.)), Vec3::new(6., 2., 2.));
        assert_eq!(mesh_scale(Shape::Wedge, Vec3::new(6., 2., 3.)), Vec3::new(6., 2., 3.));
    }

    #[test]
    fn mesh_head_has_studios_profile() {
        let m = unit(Shape::Head);
        let mut rings: Vec<(f32, f32)> = m.vertices.iter().filter(|v| v.pos[0] != 0.).map(|v| (v.pos[1].abs(), v.pos[0].hypot(v.pos[2]))).collect();
        rings.sort_by(|a, b| a.0.total_cmp(&b.0));
        rings.dedup_by(|a, b| (a.0 - b.0).abs() < 1e-4);
        let want = [(0.2405, 0.481), (0.3325, 0.4626), (0.4106, 0.4106), (0.4626, 0.3325), (0.481, 0.2405)];
        assert_eq!(rings.len(), want.len(), "{rings:?}");
        assert!(rings.iter().zip(want).all(|(a, b)| (a.0 - b.0).abs() < 2e-4 && (a.1 - b.1).abs() < 2e-4), "{rings:?}");
    }

    #[test]
    fn mesh_truss_is_bars_along_its_axis() {
        for axis in 0..3 {
            let turned = |v: [f32; 3]| Vec3::from_array([[v[1], v[2], v[0]], v, [v[2], v[0], v[1]]][axis]);
            for style in [TrussStyle::NoSupports, TrussStyle::Bridge, TrussStyle::Alternating] {
                let m = truss(4, axis, style);
                assert_eq!((m.min, m.max), (turned([-1., -4., -1.]), turned([1., 4., 1.])), "{axis} {style:?}");
                // Where a ray from `from` along `dir` meets it, in the truss's own turn.
                let hit = |from: [f32; 3], dir: [f32; 3]| m.hit(turned(from), turned(dir)).map(|t| (t * 1e3).round() / 1e3);
                let (x, z) = ([-1., 0., 0.], [0., 0., -1.]);
                assert_eq!(hit([9., 1., 0.9], x), Some(8.0), "a long bar");
                assert_eq!(hit([9., 0.2, 0.], x), Some(8.0), "a bar across, as wide on both sides of a joint");
                assert_eq!(hit([9., 1.3, 0.], x), None, "above the middle of an opening");
                assert_eq!(hit([0., 9., 0.], [0., -1., 0.]), None, "open along its length");
            }
        }
    }

    /// The directions S11 read off its pictures, in the truss's own axes.
    #[test]
    fn mesh_truss_diagonals_go_as_studio_has_them() {
        let (x, y, z) = (Vec3::X, Vec3::Y, Vec3::Z);
        // Which way the diagonal of cell `k` goes on `side`, towards + along the truss.
        let way = |cells: u32, axis: usize, style, k: u32, side: Vec3| {
            let (m, along) = (truss(cells, axis, style), Vec3::AXES[axis]);
            let across = along.cross(side);
            let at = |a: Vec3| m.hit(side * 9.0 + along * (k as f32 * 2.0 + 1.0 - cells as f32 + 0.4) + a * 0.4, -side) == Some(8.0);
            match (at(across), at(-across)) {
                (true, false) => Some(across),
                (false, true) => Some(-across),
                (false, false) => None,
                _ => panic!("two diagonals"),
            }
        };
        let even = [[(y, -z), (-y, z), (z, y), (-z, -y)], [(x, z), (-x, -z), (z, -x), (-z, x)], [(x, -y), (-x, y), (y, x), (-y, -x)]];
        for (axis, sides) in even.into_iter().enumerate() {
            for (side, goes) in sides {
                for k in 0..3 {
                    let want = if k % 2 == 0 { goes } else { -goes };
                    assert_eq!(way(3, axis, TrussStyle::Alternating, k, side), Some(want), "{axis} {side} {k}");
                }
                assert_eq!(way(3, axis, TrussStyle::NoSupports, 0, side), None);
            }
        }
        // Bridge: the two sides that have one, and where it goes in the lower half.
        for (axis, (has, lower), none) in [(0, (z, y), y), (1, (x, -z), z), (2, (x, y), y)] {
            for cells in [2, 3, 4, 5] {
                for k in 0..cells {
                    let want = if k < cells / 2 { lower } else { -lower };
                    assert_eq!([has, -has].map(|s| way(cells, axis, TrussStyle::Bridge, k, s)), [Some(want); 2], "{axis} {k} of {cells}");
                    assert_eq!(way(cells, axis, TrussStyle::Bridge, k, none), None);
                }
            }
            assert_eq!(way(1, axis, TrussStyle::Bridge, 0, has), None, "a single cell has none");
        }
    }

    #[test]
    fn mesh_ray_meets_triangles_not_the_box() {
        let w = unit(Shape::Wedge);
        // Over the slope's low front: in the box, past the wedge.
        assert_eq!(w.hit(Vec3::new(2., 0.4, -0.4), -Vec3::X), None);
        assert!((w.hit(Vec3::new(2., -0.4, 0.4), -Vec3::X).unwrap() - 1.5).abs() < 1e-5);
        assert_eq!(w.hit(Vec3::new(2., -0.4, 0.4), Vec3::X), None, "behind");
        assert_eq!(unit(Shape::Block).hit(Vec3::ZERO, Vec3::X), None, "from inside");
        // Straight at the line two triangles share.
        assert_eq!(unit(Shape::Block).hit(Vec3::new(0., 0., 2.), -Vec3::Z), Some(1.5));
    }
}

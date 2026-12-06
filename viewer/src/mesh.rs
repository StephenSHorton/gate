//! Every bit of part-shape geometry lives here: the unit meshes and how a part's `Size`
//! scales them.
//!
//! **Unverified until spike S8** (design section 4.1): these follow memory of Studio, not a
//! measurement. Cylinder along X with its diameter from the smaller of Y/Z; Ball the sphere
//! inscribed in the smallest axis; Wedge full height at the back (+Z), sloping down to the
//! bottom-front edge (-Z, the front face); CornerWedge with its apex above the (+X, -Z)
//! corner. The goldens (`viewer/tests/goldens`) pin this convention; S8 compares them with
//! Studio screenshots, and what differs is fixed here and re-blessed.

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
}

impl Shape {
    pub const ALL: [Shape; 5] = [Shape::Block, Shape::Ball, Shape::Cylinder, Shape::Wedge, Shape::CornerWedge];

    pub fn index(self) -> usize {
        self as usize
    }
}

/// The scale applied to the unit mesh for a part of this `Size`.
pub fn mesh_scale(shape: Shape, size: Vec3) -> Vec3 {
    match shape {
        Shape::Ball => Vec3::splat(size.min_element()),
        Shape::Cylinder => {
            let d = size.y.min(size.z);
            Vec3::new(size.x, d, d)
        }
        Shape::Block | Shape::Wedge | Shape::CornerWedge => size,
    }
}

/// One vertex of a unit mesh: position in [-0.5, 0.5]^3 and its normal.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Vertex {
    pub pos: [f32; 3],
    pub normal: [f32; 3],
}

/// The unit mesh of a shape, as a triangle list, counter-clockwise seen from outside.
pub fn unit_mesh(shape: Shape) -> Vec<Vertex> {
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
            self.0.push(Vertex { pos: p[k].to_array(), normal: n[k].normalize().to_array() });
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mesh_shapes_fit_the_unit_box_and_face_outward() {
        for shape in Shape::ALL {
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
                // shape's centre (all five shapes are convex and contain the origin's side).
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
            assert!((hi - lo).cmpgt(Vec3::splat(0.99)).all(), "{shape:?} spans the box: {lo} {hi}");
        }
        assert_eq!(mesh_scale(Shape::Ball, Vec3::new(4., 2., 3.)), Vec3::splat(2.));
        assert_eq!(mesh_scale(Shape::Cylinder, Vec3::new(6., 2., 3.)), Vec3::new(6., 2., 2.));
        assert_eq!(mesh_scale(Shape::Wedge, Vec3::new(6., 2., 3.)), Vec3::new(6., 2., 3.));
    }
}

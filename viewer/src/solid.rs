//! The render mesh of a union, as current files carry it in `SolidMeshHolder` (spike S5,
//! design section 4.7): no network. Little-endian:
//!
//! ```text
//! u8 3, u8 1, u32 len, u32 0, u32 len, then len bytes:
//! "SolidMesh", u32 0
//! 4 tables, u64 count then data: positions f32x3, normals f32x3, uvs f32x2 (empty in every
//!   file seen), colours f32x3 (RGB, 0 to 1)
//! 4 index streams in that order, u64 corners then each index as a step from the one before
//!   (the first from 0): a byte 0-63 is +n, 64-127 is n-128, from 128 on it is the top of
//!   three big-endian bytes holding a signed 23-bit step. An empty table has an empty stream.
//! ```
//!
//! Files can be hostile or damaged: every count is checked against the bytes that are left
//! before anything is reserved, and every index against its table.

use std::collections::HashMap;
use std::sync::Arc;

use glam::Vec3;

use crate::mesh::{TriMesh, Vertex};

/// More corners than this isn't drawn. Studio's own limit for a union is far lower.
pub const MAX_CORNERS: usize = 3_000_000;

/// A mesh from a file, and whether it holds colours.
#[derive(Debug, Clone)]
pub struct Solid {
    pub mesh: Arc<TriMesh>,
    pub colored: bool,
}

/// Reads from the front of the bytes that are left.
pub(crate) struct Reader<'a>(pub(crate) &'a [u8]);

impl<'a> Reader<'a> {
    pub(crate) fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        let (a, b) = self.0.split_at_checked(n).ok_or_else(|| "it ends too soon".to_string())?;
        self.0 = b;
        Ok(a)
    }
    pub(crate) fn array<const N: usize>(&mut self) -> Result<[u8; N], String> {
        Ok(self.take(N)?.try_into().expect("N bytes"))
    }
    pub(crate) fn u16(&mut self) -> Result<u16, String> {
        Ok(u16::from_le_bytes(self.array()?))
    }
    pub(crate) fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_le_bytes(self.array()?))
    }
    /// A `u32` count of things of `size` bytes each, all of which must still be there.
    pub(crate) fn count32(&mut self, size: usize) -> Result<usize, String> {
        let n = self.u32()? as usize;
        match n <= self.0.len() / size {
            true => Ok(n),
            false => Err(format!("it names {n} entries and is too short for them")),
        }
    }
    /// A count of things of at least `size` bytes each, all of which must still be there.
    fn count(&mut self, size: usize) -> Result<usize, String> {
        let n = u64::from_le_bytes(self.array()?);
        if n > (self.0.len() / size) as u64 {
            return Err(format!("it names {n} entries and is too short for them"));
        }
        Ok(n as usize)
    }
    fn vec3s(&mut self, what: &str) -> Result<Vec<Vec3>, String> {
        let n = self.count(12)?;
        let v: Vec<Vec3> = self.take(n * 12)?.chunks_exact(12).map(bytemuck::pod_read_unaligned::<[f32; 3]>).map(Vec3::from).collect();
        match v.iter().all(|p| p.is_finite()) {
            true => Ok(v),
            false => Err(format!("it has {what} that aren't numbers")),
        }
    }
    fn indices(&mut self, table: usize) -> Result<Vec<u32>, String> {
        let n = self.count(1)?;
        if n > MAX_CORNERS {
            return Err(format!("it has {} triangles, more than gate draws", n / 3));
        }
        let mut at = 0i64;
        (0..n)
            .map(|_| {
                let [a] = self.array()?;
                at += match a {
                    0..=63 => i64::from(a),
                    64..=127 => i64::from(a) - 128,
                    _ => {
                        let [b, c] = self.array()?;
                        // 23 bits, signed.
                        i64::from(i32::from_be_bytes([a << 1 | b >> 7, b << 1 | c >> 7, c << 1, 0]) >> 9)
                    }
                };
                u32::try_from(at).ok().filter(|i| (*i as usize) < table).ok_or_else(|| "an index points outside its table".to_string())
            })
            .collect()
    }
}

/// Reads a `SolidMeshHolder`. The error is a clause for "can't read its mesh: ...".
pub fn read(bytes: &[u8]) -> Result<Solid, String> {
    let mut r = Reader(bytes);
    let (kind, len, zero, len2) = (r.array::<2>()?, r.u32()?, r.u32()?, r.u32()?);
    if kind != [3, 1] || zero != 0 || len != len2 {
        return Err("a newer format than gate knows".into());
    }
    if len as usize != r.0.len() {
        return Err(format!("it says {len} bytes and has {}", r.0.len()));
    }
    if r.take(9)? != b"SolidMesh" || r.u32()? != 0 {
        return Err("a newer format than gate knows".into());
    }
    let (positions, normals) = (r.vec3s("positions")?, r.vec3s("normals")?);
    let uvs = r.count(8)?;
    r.take(uvs * 8)?;
    let colors = r.vec3s("colours")?;
    let at = r.indices(positions.len())?;
    let normal_at = r.indices(normals.len())?;
    let uv_at = r.indices(uvs)?;
    let color_at = r.indices(colors.len())?;
    let n = at.len();
    if !r.0.is_empty() || n % 3 != 0 || [&normal_at, &uv_at, &color_at].iter().any(|s| !s.is_empty() && s.len() != n) {
        return Err("its tables don't fit together".into());
    }
    if n == 0 {
        return Err("it has no triangles".into());
    }

    // One vertex for each distinct corner.
    let mut seen = HashMap::with_capacity(positions.len());
    let (mut vertices, mut indices) = (vec![], Vec::with_capacity(n));
    for t in 0..n / 3 {
        let p = [0, 1, 2].map(|k| positions[at[t * 3 + k] as usize]);
        for k in 0..3 {
            let c = t * 3 + k;
            let color = color_at.get(c).map_or([255; 4], |i| {
                let q = (colors[*i as usize] * 255.0).round();
                [q.x as u8, q.y as u8, q.z as u8, 255]
            });
            let stored = normal_at.get(c).and_then(|i| normals[*i as usize].try_normalize());
            // A corner without a normal takes its triangle's.
            let normal = stored.or_else(|| (p[1] - p[0]).cross(p[2] - p[0]).try_normalize()).unwrap_or(Vec3::Y);
            let normal = normal.to_array();
            let key = (at[c], normal.map(f32::to_bits), color);
            indices.push(*seen.entry(key).or_insert_with(|| {
                vertices.push(Vertex { pos: p[k].to_array(), normal, uv: [0.0; 2], color });
                vertices.len() as u32 - 1
            }));
        }
    }
    Ok(Solid { mesh: Arc::new(TriMesh::new(vertices, indices)), colored: !color_at.is_empty() })
}

#[cfg(test)]
#[path = "../tests/common/holder.rs"]
pub(crate) mod holder;

#[cfg(test)]
mod tests {
    use super::holder::{cuboid, holder, raw};
    use super::*;

    #[test]
    fn solid_reads_a_holder_with_shared_corners_and_colours() {
        let mut faces = cuboid([-1., -2., -3.], [1., 0., 3.], [1., 0., 0.]);
        faces.extend(cuboid([-1., 0., -3.], [0., 2., 3.], [0.2, 0.4, 0.6]));
        let s = read(&holder(&faces)).unwrap();
        assert_eq!((s.mesh.min, s.mesh.max, s.colored), (Vec3::new(-1., -2., -3.), Vec3::new(1., 2., 3.), true));
        assert_eq!((s.mesh.indices.len(), s.mesh.vertices.len()), (24 * 3, 48), "four corners a side");
        for (f, t) in faces.iter().zip(s.mesh.indices.chunks(3)) {
            let v = [0, 1, 2].map(|k| s.mesh.vertices[t[k] as usize]);
            assert_eq!(v.map(|v| v.pos), f.0);
            assert!(v.iter().all(|v| v.color == f.1.map(|c| (c * 255f32).round() as u8)[..].iter().copied().chain([255]).collect::<Vec<_>>()[..]));
            let [a, b, c] = v.map(|v| Vec3::from(v.pos));
            assert!((b - a).cross(c - a).dot(Vec3::from(v[0].normal)) > 0.0, "outward");
        }
    }

    #[test]
    fn solid_index_steps_of_one_and_three_bytes() {
        // 70000 points; steps past 63 and back past -64 take three bytes.
        let points: Vec<[f32; 3]> = (0..70_000).map(|i| [i as f32, (i % 7) as f32, 0.]).collect();
        let at = vec![0, 63, 64, 69_999, 0, 69_936, 69_872, 69_809, 69_744];
        // The colours are stored and no corner uses them.
        let s = read(&raw(&[points, vec![], vec![], vec![[1., 0., 0.]]], &[at.clone(), vec![], vec![], vec![]])).unwrap();
        assert_eq!(s.mesh.indices.iter().map(|i| s.mesh.vertices[*i as usize].pos[0] as i32).collect::<Vec<_>>(), at);
        assert!(!s.colored);
        assert!(s.mesh.vertices.iter().all(|v| Vec3::from(v.normal).is_normalized()), "no normals stored: the triangle's");
    }

    /// Every cut and every changed byte reads or is refused; nothing panics or reserves much.
    #[test]
    fn solid_damaged_bytes_never_panic() {
        let good = holder(&cuboid([-1.; 3], [1.; 3], [0.5; 3]));
        read(&good).unwrap();
        for n in 0..good.len() {
            assert!(read(&good[..n]).is_err(), "cut at {n}");
            for v in [0, 1, 0x3f, 0x40, 0x7f, 0x80, 0xff, good[n] ^ 1] {
                let mut b = good.clone();
                b[n] = v;
                if let Ok(s) = read(&b) {
                    assert!(s.mesh.indices.iter().all(|i| (*i as usize) < s.mesh.vertices.len()));
                    assert!(s.mesh.min.is_finite() && s.mesh.max.is_finite());
                }
            }
        }
        // A count of everything: refused before anything is reserved.
        let mut b = good;
        b[27..35].copy_from_slice(&u64::MAX.to_le_bytes());
        assert!(read(&b).unwrap_err().contains("too short"));
    }
}

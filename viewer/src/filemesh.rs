//! Roblox mesh files (`version N.NN`) and the meshes of old unions, from bytes someone else
//! wrote (spike S5, design section 4.6). `rbx_mesh` reads versions 1 to 5 and old unions;
//! versions 6 and 7 are chunks read here, with `draco-core` for a packed one.
//!
//! Files can be hostile or damaged, and `rbx_mesh` reserves what some counts in the file ask
//! for, so those are checked against the bytes there are before it sees them ([`trim`]).
//! Only LOD 0 is kept.

use std::io::Cursor;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::Arc;

use glam::Vec3;
use rbx_dom_weak::types::Variant;
use rbx_mesh::mesh as rm;
use rbx_mesh::union_graphics::{Mesh2, UnionGraphics};

use crate::mesh::{TriMesh, Vertex};
use crate::solid::{Reader, Solid, MAX_CORNERS};

const TOO_SHORT: &str = "it names more than it holds";
const TOO_BIG: &str = "it has more triangles than gate draws";
const NEW: &str = "a newer format than gate knows";

/// The most an asset that is a model file (an old union, a decal) may unpack to.
pub(crate) const UNPACKED: usize = 128 << 20;

/// What the readers fill in: normals, uvs and colours may be empty.
#[derive(Default)]
struct Raw {
    positions: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    uvs: Vec<[f32; 2]>,
    colors: Vec<[u8; 4]>,
    indices: Vec<u32>,
    /// Face numbers where each LOD starts, and the last one's end.
    lods: Vec<u32>,
}

/// Runs a decoder that isn't ours. None of them should panic; if one does, that is an error.
pub(crate) fn guarded<T>(f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|_| Err("the reader failed on it".into()))
}

/// Reads a mesh file. The error is a clause for "gate can't read its mesh: ...".
pub fn read(bytes: &[u8]) -> Result<Solid, String> {
    let version = bytes.strip_prefix(b"version ").and_then(|r| r.get(..4)).ok_or("it isn't a Roblox mesh")?;
    guarded(|| match version[0] {
        b'6' | b'7' => chunks(bytes),
        b'1'..=b'5' => old(bytes),
        _ => Err(NEW.into()),
    })?
    .done()
}

/// Reads the model file an old union's asset is: its mesh is in a `PartOperationAsset`.
pub fn read_union(bytes: &[u8]) -> Result<Solid, String> {
    let file = guarded(|| crate::load::load_bytes_within(bytes, UNPACKED).map_err(|_| "it isn't a Roblox model".into()))?;
    let data = file.dom.descendants().find_map(|i| match i.properties.get(&rbx_dom_weak::ustr("MeshData")) {
        Some(Variant::BinaryString(b)) if i.class == "PartOperationAsset" => Some(b.clone().into_vec()),
        _ => None,
    });
    read_mesh_data(&data.ok_or("it holds no mesh")?)
}

/// `MeshData` of an old union.
fn read_mesh_data(b: &[u8]) -> Result<Solid, String> {
    check_csgmdl5(b)?;
    let of = |m: Mesh2| {
        let mut r = Raw::default();
        for v in m.vertices {
            r.positions.push(v.pos);
            r.normals.push(v.norm);
            r.uvs.push(v.tex);
            r.colors.push(v.color);
        }
        r.indices = m.faces.into_iter().flatten().map(|i| i.0).collect();
        r
    };
    guarded(|| match rbx_mesh::read_union_graphics_versioned(Cursor::new(b)).map_err(short)? {
        UnionGraphics::CSGK(_) => Err("it holds no mesh".into()),
        UnionGraphics::V2(m) => Ok(of(m.mesh)),
        UnionGraphics::V4(m) => Ok(of(m.mesh)),
        UnionGraphics::V5(m) => Ok(Raw {
            positions: m.positions,
            normals: m.normals.into_iter().map(|n| n.0).collect(),
            uvs: m.tex,
            colors: m.colors,
            indices: m.faces.indices,
            lods: vec![],
        }),
    })?
    .done()
}

/// `CSGMDL` 5 holds two counts `rbx_mesh` reserves by: the index bytes, and the indices packed
/// in them (at least a byte each).
fn check_csgmdl5(b: &[u8]) -> Result<(), String> {
    let Some(rest) = b.strip_prefix(b"\x15\x7d\x29\x15\x75\x6c\x35\x04\x34\x69") else { return Ok(()) };
    let mut r = Reader(rest);
    // Tables: the size of an entry, and whether its byte length follows the count.
    for (size, sized) in [(12, false), (6, true), (4, false), (1, false), (8, false), (6, true)] {
        let n = usize::from(r.u16()?);
        r.take(if sized { 4 } else { 0 })?;
        r.take(n * size)?;
    }
    let (corners, len) = (r.u32()?, r.u32()?);
    if corners > len || len as usize > r.0.len() {
        return Err(TOO_SHORT.into());
    }
    Ok(())
}

/// The first line of a decoder's error: the rest is a backtrace of fields.
fn short(e: rbx_mesh::mesh::Error) -> String {
    let s = e.to_string();
    s.lines().find(|l| !l.trim().is_empty()).unwrap_or("it is damaged").trim().chars().take(120).collect()
}

/// Versions 1 to 5.
fn old(bytes: &[u8]) -> Result<Raw, String> {
    let bytes = trim(bytes)?;
    let mut r = Raw::default();
    let v2 = |r: &mut Raw, v: Vec<rm::Vertex2>| {
        for v in v {
            r.positions.push(v.pos);
            r.normals.push(v.norm);
            r.uvs.push(v.tex);
            r.colors.push(v.color);
        }
    };
    let vertices = |r: &mut Raw, v: rm::Vertices2| match v {
        rm::Vertices2::Full(v) => v2(r, v),
        rm::Vertices2::Truncated(v) => {
            for v in v {
                r.positions.push(v.pos);
                r.normals.push(v.norm);
                r.uvs.push(v.tex);
            }
        }
    };
    let faces = |f: Vec<rm::Face2>| f.into_iter().flat_map(|f| f.0.map(|i| i.0)).collect();
    let lods = |l: Vec<rm::Lod3>| l.into_iter().map(|l| l.0).collect();
    match rbx_mesh::read_mesh_versioned(Cursor::new(&bytes[..])).map_err(short)? {
        rm::Mesh::V1(m) => {
            for v in m.vertices {
                r.indices.push(r.positions.len() as u32);
                r.positions.push(v.pos);
                r.normals.push(v.norm);
                r.uvs.push([v.tex[0], v.tex[1]]);
            }
        }
        rm::Mesh::V2(m) => {
            vertices(&mut r, m.vertices);
            r.indices = faces(m.faces);
        }
        rm::Mesh::V3(m) => {
            vertices(&mut r, m.vertices);
            r.indices = faces(m.faces);
            r.lods = lods(m.lods);
        }
        rm::Mesh::V4(m) => {
            v2(&mut r, m.vertices);
            r.indices = faces(m.faces);
            r.lods = lods(m.lods);
        }
        // `trim` made it a version 4.
        rm::Mesh::V5(_) => return Err(NEW.into()),
    }
    Ok(r)
}

/// Checks every count in a version 1 to 5 file against its length, and cuts a version 4 or 5
/// down to a plain version 4 with its vertices, faces and LODs: bones, names and faces' poses
/// aren't drawn, and their counts are where `rbx_mesh` reserves gigabytes.
fn trim(bytes: &[u8]) -> Result<std::borrow::Cow<'_, [u8]>, String> {
    if bytes[8] == b'1' {
        // "version 1.01\n<faces>\n[..][..][..]...": a face is three vertices of at least 21 characters.
        let mut lines = bytes.splitn(3, |c| *c == b'\n');
        let count = lines.nth(1).and_then(|l| std::str::from_utf8(l).ok()).and_then(|l| l.trim().parse::<usize>().ok()).ok_or("it names no face count")?;
        check_corners(count)?;
        return match count * 63 <= bytes.len() {
            true => Ok(bytes.into()),
            false => Err(TOO_SHORT.into()),
        };
    }
    let mut r = Reader(bytes.get(13..).ok_or(TOO_SHORT)?);
    let header = r.u16()?;
    if matches!(bytes[8], b'2' | b'3') {
        let [vertex, _face] = r.array::<2>()?;
        let lods = if bytes[8] == b'3' {
            r.u16()?;
            usize::from(r.u16()?)
        } else {
            0
        };
        let (vertices, faces) = (r.u32()? as usize, r.u32()? as usize);
        check_corners(faces)?;
        check_vertices(vertices)?;
        return match vertices * usize::from(vertex) + faces * 12 + lods * 4 <= r.0.len() {
            true => Ok(bytes.into()),
            false => Err(TOO_SHORT.into()),
        };
    }
    if header != if bytes[8] == b'4' { 24 } else { 32 } {
        return Err(NEW.into());
    }
    let lod_type = r.array::<2>()?;
    let (vertices, faces) = (r.array::<4>()?, r.array::<4>()?);
    let (lods, bones) = (r.array::<2>()?, r.u16()?);
    r.take(usize::from(header) - 16)?;
    let (n, m) = (u32::from_le_bytes(vertices) as usize, u32::from_le_bytes(faces) as usize);
    check_corners(m)?;
    check_vertices(n)?;
    let vertex_bytes = r.take(n * 40)?;
    if bones > 0 {
        r.take(n * 8)?;
    }
    let face_bytes = r.take(m * 12)?;
    let lod_bytes = r.take(usize::from(u16::from_le_bytes(lods)) * 4)?;
    let mut out = Vec::with_capacity(bytes.len() - r.0.len());
    out.extend_from_slice(b"version 4.01\n");
    out.extend_from_slice(&24u16.to_le_bytes());
    for part in [&lod_type[..], &vertices, &faces, &lods] {
        out.extend_from_slice(part);
    }
    // No bones, no names, no subsets, and two bytes nothing here reads.
    out.extend_from_slice(&[0; 10]);
    for part in [vertex_bytes, face_bytes, lod_bytes] {
        out.extend_from_slice(part);
    }
    Ok(out.into())
}

fn check_corners(faces: usize) -> Result<(), String> {
    match faces <= MAX_CORNERS / 3 {
        true => Ok(()),
        false => Err(TOO_BIG.into()),
    }
}

fn check_vertices(n: usize) -> Result<(), String> {
    match n <= MAX_CORNERS {
        true => Ok(()),
        false => Err(TOO_BIG.into()),
    }
}

/// Versions 6 and 7: after the version line, chunks of `char[8]` name, `u32` version, `u32`
/// size and that many bytes, to the end of the file. Ones gate doesn't draw are stepped over.
fn chunks(bytes: &[u8]) -> Result<Raw, String> {
    let mut file = Reader(bytes.get(13..).ok_or(TOO_SHORT)?);
    let mut mesh = None;
    let mut lods = vec![];
    while !file.0.is_empty() {
        let (name, version, size) = (file.array::<8>()?, file.u32()?, file.u32()?);
        let mut r = Reader(file.take(size as usize)?);
        match (&name, version) {
            (b"COREMESH", 1) => mesh = Some(core(&mut r)?),
            (b"COREMESH", 2) => {
                let n = r.u32()? as usize;
                mesh = Some(draco(r.take(n)?)?);
            }
            (b"COREMESH", _) => return Err(NEW.into()),
            (b"LODS\0\0\0\0", 1) => {
                r.take(3)?;
                let n = r.count32(4)?;
                lods = r.take(n * 4)?.chunks_exact(4).map(|b| u32::from_le_bytes(b.try_into().expect("4 bytes"))).collect();
            }
            _ => {}
        }
    }
    let mesh = mesh.ok_or("it holds no mesh")?;
    Ok(Raw { lods, ..mesh })
}

/// An unpacked `COREMESH`: position, normal, uv, tangent and colour a vertex, then the faces.
fn core(r: &mut Reader) -> Result<Raw, String> {
    let n = r.count32(40)?;
    check_vertices(n)?;
    let mut m = Raw::default();
    for v in r.take(n * 40)?.chunks_exact(40) {
        let f: [f32; 8] = bytemuck::pod_read_unaligned(&v[..32]);
        m.positions.push([f[0], f[1], f[2]]);
        m.normals.push([f[3], f[4], f[5]]);
        m.uvs.push([f[6], f[7]]);
        m.colors.push(v[36..].try_into().expect("4 bytes"));
    }
    let faces = r.count32(12)?;
    check_corners(faces)?;
    m.indices = r.take(faces * 12)?.chunks_exact(4).map(|b| u32::from_le_bytes(b.try_into().expect("4 bytes"))).collect();
    Ok(m)
}

/// A Draco stream. Roblox numbers its attributes: 0 position, 1 normal, 2 uv, 4 colour (normal
/// and tangent have the same Draco type, so the number is what tells them apart).
fn draco(stream: &[u8]) -> Result<Raw, String> {
    use draco_core::{geometry_indices::PointIndex, DecodeLimits, DecoderBuffer, Mesh, MeshDecoder};
    let limits = DecodeLimits::default().with_max_points(MAX_CORNERS as u64).with_max_faces(MAX_CORNERS as u64 / 3).with_max_decoded_bytes(256 << 20);
    let mut buffer = DecoderBuffer::new(stream).with_limits(limits);
    let mut mesh = Mesh::new();
    MeshDecoder::new().decode(&mut buffer, &mut mesh).map_err(|_| "its packed mesh is damaged".to_string())?;
    let n = mesh.num_points();
    check_vertices(n)?;
    let read = |id: u32, size: usize| -> Result<Option<Vec<u8>>, String> {
        let Some(a) = mesh.attribute_by_unique_id(id) else { return Ok(None) };
        let (stride, data) = (a.byte_stride() as usize, a.buffer().data());
        if a.num_components() as usize * a.data_type().byte_length() != size {
            return Err(NEW.into());
        }
        let mut out = Vec::with_capacity(n * size);
        for p in 0..n {
            let at = (a.mapped_index(PointIndex(p as u32)).0 as usize).checked_mul(stride).ok_or(TOO_SHORT)?;
            out.extend_from_slice(at.checked_add(size).and_then(|end| data.get(at..end)).ok_or(TOO_SHORT)?);
        }
        Ok(Some(out))
    };
    fn cast<const N: usize>(b: Option<Vec<u8>>) -> Vec<[f32; N]>
    where
        [f32; N]: bytemuck::Pod,
    {
        b.map_or_else(Vec::new, |b| b.chunks_exact(N * 4).map(bytemuck::pod_read_unaligned).collect())
    }
    Ok(Raw {
        positions: cast(read(0, 12)?),
        normals: cast(read(1, 12)?),
        uvs: cast(read(2, 8)?),
        colors: read(4, 4)?.map_or_else(Vec::new, |b| b.chunks_exact(4).map(|c| c.try_into().expect("4 bytes")).collect()),
        indices: mesh.faces().iter().flat_map(|t| t.iter().map(|p| p.0)).collect(),
        lods: vec![],
    })
}

impl Raw {
    /// LOD 0 as a mesh, every index checked. LOD offsets that name no face at all (`[0, 0]` is in
    /// real files) mean every face.
    fn done(self) -> Result<Solid, String> {
        let Raw { positions, normals, uvs, colors, indices, lods } = self;
        let all = indices.len() / 3;
        let faces = match lods[..] {
            [a, b, ..] if a < b && b as usize <= all => a as usize..b as usize,
            _ => 0..all,
        };
        let indices = &indices[faces.start * 3..faces.end * 3];
        if indices.is_empty() {
            return Err("it has no triangles".into());
        }
        if indices.len() > MAX_CORNERS {
            return Err(TOO_BIG.into());
        }
        // Only the vertices this LOD uses.
        let mut place = vec![u32::MAX; positions.len()];
        let (mut vertices, mut out) = (Vec::<Vertex>::new(), Vec::with_capacity(indices.len()));
        let mut bare = false;
        for i in indices {
            let i = *i as usize;
            let at = place.get_mut(i).ok_or("a triangle points outside its vertices")?;
            if *at == u32::MAX {
                *at = vertices.len() as u32;
                if !Vec3::from(positions[i]).is_finite() {
                    return Err("it has positions that aren't numbers".into());
                }
                let normal = normals.get(i).and_then(|n| Vec3::from(*n).try_normalize()).unwrap_or(Vec3::ZERO);
                bare |= normal == Vec3::ZERO;
                let uv = uvs.get(i).copied().filter(|uv| uv.iter().all(|c| c.is_finite())).unwrap_or_default();
                vertices.push(Vertex { pos: positions[i], normal: normal.to_array(), uv, color: colors.get(i).copied().unwrap_or([255; 4]) });
            }
            out.push(*at);
        }
        if bare {
            // A vertex without a normal takes its triangles'.
            let mut sums = vec![Vec3::ZERO; vertices.len()];
            for t in out.chunks_exact(3) {
                let [a, b, c] = [0, 1, 2].map(|k| Vec3::from(vertices[t[k] as usize].pos));
                let n = (b - a).cross(c - a);
                t.iter().for_each(|i| sums[*i as usize] += n);
            }
            for (v, n) in vertices.iter_mut().zip(sums).filter(|(v, _)| v.normal == [0.0; 3]) {
                v.normal = n.try_normalize().unwrap_or(Vec3::Y).to_array();
            }
        }
        let colored = vertices.iter().any(|v| v.color[..3] != [255; 3]);
        Ok(Solid { mesh: Arc::new(TriMesh::new(vertices, out)), colored })
    }
}

/// Mesh files written for tests.
#[cfg(test)]
pub(crate) mod files {
    use crate::mesh::TriMesh;

    /// A position, normal, uv, tangent and colour, the 40 bytes every version from 2 on holds.
    fn vertices(m: &TriMesh) -> Vec<u8> {
        let mut b = vec![];
        for v in &m.vertices {
            v.pos.iter().chain(&v.normal).chain(&v.uv).for_each(|f| b.extend(f.to_le_bytes()));
            b.extend([0, 0, 0, 0]);
            b.extend(v.color);
        }
        b
    }
    fn indices(m: &TriMesh) -> Vec<u8> {
        m.indices.iter().flat_map(|i| i.to_le_bytes()).collect()
    }
    fn counts(m: &TriMesh) -> [[u8; 4]; 2] {
        [(m.vertices.len() as u32).to_le_bytes(), (m.indices.len() as u32 / 3).to_le_bytes()]
    }

    /// Text, with v counted from the image's bottom.
    pub fn v1(m: &TriMesh) -> Vec<u8> {
        let mut s = format!("version 1.01\n{}\n", m.indices.len() / 3);
        for i in &m.indices {
            let v = &m.vertices[*i as usize];
            let t = |f: [f32; 3]| format!("[{:.6},{:.6},{:.6}]", f[0], f[1], f[2]);
            s += &(t(v.pos) + &t(v.normal) + &t([v.uv[0], 1.0 - v.uv[1], 0.0]));
        }
        s.into_bytes()
    }

    pub fn v2(m: &TriMesh) -> Vec<u8> {
        let mut b = b"version 2.00\n\x0c\x00\x28\x0c".to_vec();
        b.extend(counts(m).as_flattened());
        b.extend(vertices(m));
        b.extend(indices(m));
        b
    }

    pub fn v3(m: &TriMesh, lods: &[u32]) -> Vec<u8> {
        let mut b = b"version 3.00\n\x10\x00\x28\x0c\x04\x00".to_vec();
        b.extend((lods.len() as u16).to_le_bytes());
        b.extend(counts(m).as_flattened());
        b.extend(vertices(m));
        b.extend(indices(m));
        lods.iter().for_each(|l| b.extend(l.to_le_bytes()));
        b
    }

    /// Version 4 or 5, with one bone, its name and a subset, and for 5 some pose bytes: all of
    /// it stepped over.
    pub fn v4(m: &TriMesh, five: bool, lods: &[u32]) -> Vec<u8> {
        let mut b = if five { b"version 5.00\n\x20\x00".to_vec() } else { b"version 4.01\n\x18\x00".to_vec() };
        b.extend([1, 0]);
        b.extend(counts(m).as_flattened());
        b.extend((lods.len() as u16).to_le_bytes());
        // bones, the names' length, subsets, high quality LODs, unused
        b.extend([1, 0, 5, 0, 0, 0, 1, 0, 1, 0]);
        if five {
            b.extend([1, 0, 0, 0, 12, 0, 0, 0]);
        }
        b.extend(vertices(m));
        b.extend(vec![0; m.vertices.len() * 8]);
        b.extend(indices(m));
        lods.iter().for_each(|l| b.extend(l.to_le_bytes()));
        b.extend([0; 60]);
        b.extend(b"Bone\0");
        b.extend([0; 72]);
        b.extend(if five { &[7; 12][..] } else { &[] });
        b
    }

    /// Version 6 or 7 with an unpacked mesh, a chunk nobody knows, and the LODs.
    pub fn v7(m: &TriMesh, lods: &[u32]) -> Vec<u8> {
        let mut b = b"version 7.00\n".to_vec();
        let mut chunk = |name: &[u8; 8], version: u32, body: Vec<u8>| {
            b.extend(name);
            b.extend(version.to_le_bytes());
            b.extend((body.len() as u32).to_le_bytes());
            b.extend(body);
        };
        let [v, f] = counts(m);
        chunk(b"COREMESH", 1, [&v[..], &vertices(m), &f, &indices(m)].concat());
        chunk(b"NEWCHUNK", 9, vec![1, 2, 3]);
        let mut l = vec![1, 0, 1];
        l.extend((lods.len() as u32).to_le_bytes());
        lods.iter().for_each(|o| l.extend(o.to_le_bytes()));
        chunk(b"LODS\0\0\0\0", 1, l);
        b
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// test-gate's own two files: a plain 1x1x1 hull standing on its corner (version 7,
    /// unpacked), and a spike packed with Draco.
    const HULL: &[u8] = include_bytes!("../tests/fixtures/hull.mesh");
    const SPIKE: &[u8] = include_bytes!("../tests/fixtures/spike.mesh");

    /// Two triangles off centre, with uvs and a red corner.
    fn two() -> TriMesh {
        let v = |x: f32, y: f32, color| Vertex { pos: [x, y, 3.0], normal: [0., 0., 1.], uv: [x / 4.0, 1.0 - y / 4.0], color };
        TriMesh::new(vec![v(0., 0., [255, 0, 0, 255]), v(4., 0., [255; 4]), v(4., 4., [255; 4]), v(0., 4., [255; 4])], vec![0, 1, 2, 0, 2, 3])
    }

    fn all(m: &TriMesh) -> Vec<(&'static str, Vec<u8>)> {
        vec![("1", files::v1(m)), ("2", files::v2(m)), ("3", files::v3(m, &[0, 2])), ("4", files::v4(m, false, &[0, 2])), ("5", files::v4(m, true, &[0, 2])), ("7", files::v7(m, &[0, 2]))]
    }

    #[test]
    fn filemesh_reads_every_version() {
        let want = two();
        for (name, bytes) in all(&want) {
            let s = read(&bytes).unwrap_or_else(|e| panic!("{name}: {e}"));
            let corners = |m: &TriMesh| m.indices.iter().map(|i| m.vertices[*i as usize]).map(|v| (v.pos, v.normal, v.uv)).collect::<Vec<_>>();
            assert_eq!(corners(&s.mesh), corners(&want), "{name}");
            assert_eq!((s.mesh.min, s.mesh.max), (Vec3::new(0., 0., 3.), Vec3::new(4., 4., 3.)), "{name}: not recentred");
            assert_eq!(s.colored, name != "1", "{name}: version 1 has no colours");
        }
        assert!(read(b"version 8.00\n").unwrap_err().contains("newer"));
        assert!(read(b"<roblox!").is_err() && read(b"").is_err() && read(b"version ").is_err() && read(b"version 7.00").is_err());
    }

    #[test]
    fn filemesh_reads_roblox_own_files() {
        let hull = read(HULL).unwrap();
        assert_eq!((hull.mesh.min, hull.mesh.max), (Vec3::ZERO, Vec3::ONE));
        let spike = read(SPIKE).unwrap();
        assert_eq!((spike.mesh.min, spike.mesh.max), (Vec3::new(-1., -1., -1.), Vec3::new(1., 3., 1.)));
        for m in [&hull.mesh, &spike.mesh] {
            assert!(m.vertices.iter().all(|v| Vec3::from(v.normal).is_normalized()));
            let out = m.indices.chunks(3).filter(|t| {
                let [a, b, c] = [0, 1, 2].map(|k| Vec3::from(m.vertices[t[k] as usize].pos));
                (b - a).cross(c - a).dot(Vec3::from(m.vertices[t[0] as usize].normal)) > 0.0
            });
            assert_eq!(out.count() * 3, m.indices.len(), "counter-clockwise from outside");
        }
    }

    #[test]
    fn filemesh_keeps_lod_0_and_reads_0_0_as_everything() {
        let m = two();
        type Write = fn(&TriMesh, &[u32]) -> Vec<u8>;
        let writers: [Write; 4] = [files::v3, |m: &TriMesh, l: &[u32]| files::v4(m, false, l), |m: &TriMesh, l: &[u32]| files::v4(m, true, l), files::v7];
        for f in writers {
            let corners = |l: &[u32]| read(&f(&m, l)).unwrap().mesh.indices.len();
            assert_eq!((corners(&[0, 1, 2]), corners(&[0, 2])), (3, 6));
            // Real files hold [0, 0]; others are damage.
            for odd in [&[0, 0][..], &[], &[0], &[2, 1], &[0, 99], &[u32::MAX, u32::MAX]] {
                assert_eq!(corners(odd), 6, "{odd:?}");
            }
        }
        assert_eq!(read(&files::v7(&m, &[0, 1, 2])).unwrap().mesh.vertices.len(), 3, "only what LOD 0 uses");
    }

    #[test]
    fn filemesh_missing_normals_come_from_the_triangles() {
        let mut m = two();
        m.vertices.iter_mut().for_each(|v| v.normal = [0.0; 3]);
        assert!(read(&files::v2(&m)).unwrap().mesh.vertices.iter().all(|v| v.normal == [0., 0., 1.]));
        m.vertices[1].normal = [f32::NAN; 3];
        assert_eq!(read(&files::v2(&m)).unwrap().mesh.vertices[1].normal, [0., 0., 1.]);
        m.vertices[1].pos = [f32::NAN; 3];
        assert!(read(&files::v2(&m)).is_err());
    }

    /// Every cut and every changed byte reads or is refused: no panic, no hang.
    #[test]
    fn filemesh_damaged_bytes_never_panic() {
        let m = two();
        for (name, good) in all(&m).into_iter().chain([("hull", HULL.to_vec()), ("spike", SPIKE.to_vec()), ("union", union_data())]) {
            let read = |b: &[u8]| if name == "union" { read_mesh_data(b) } else { read(b) };
            assert!(read(&good).is_ok(), "{name}");
            for n in 0..good.len() {
                let _ = read(&good[..n]);
                for v in [0, 1, 0x7f, 0x80, 0xff, good[n] ^ 1] {
                    let mut b = good.clone();
                    b[n] = v;
                    let _ = read(&b);
                }
            }
        }
    }

    /// Counts no file backs are refused before anything is reserved for them.
    #[test]
    fn filemesh_huge_counts_are_refused_first() {
        let m = two();
        let put = |mut b: Vec<u8>, at: usize, v: &[u8]| {
            b[at..at + v.len()].copy_from_slice(v);
            b
        };
        for n in [1_000_000u32, 0x4000_0000, u32::MAX] {
            let n = n.to_le_bytes();
            for (bytes, vertices) in [(files::v2(&m), 17), (files::v3(&m, &[0, 2]), 21), (files::v4(&m, false, &[0, 2]), 17), (files::v4(&m, true, &[0, 2]), 17), (files::v7(&m, &[0, 2]), 29)] {
                assert!(trim_or_chunks(&put(bytes.clone(), vertices, &n)).is_err());
                if bytes[8] != b'7' {
                    assert!(trim_or_chunks(&put(bytes, vertices + 4, &n)).is_err());
                }
            }
            // The bytes of bone names, the gigabyte trap: cut out, so the mesh still reads.
            assert!(read(&put(files::v4(&m, false, &[0, 2]), 29, &n)).is_ok());
        }
        for n in ["99999999", "18446744073709551615", "9999999999999999999999", "-1", "x", "6148914691236517206"] {
            assert!(read(format!("version 1.00\n{n}\n[0,0,0][0,0,0][0,0,0]").as_bytes()).is_err(), "{n}");
        }
    }

    fn trim_or_chunks(b: &[u8]) -> Result<(), String> {
        match b[8] {
            b'7' => chunks(b).map(drop),
            _ => trim(b).map(drop),
        }
    }

    /// `MeshData` version 2 holding `two()`, masked as Studio masks it.
    fn union_data() -> Vec<u8> {
        let m = two();
        let mut b = b"CSGMDL".to_vec();
        b.extend(2u32.to_le_bytes());
        b.extend([0; 32]);
        b.extend((m.vertices.len() as u32).to_le_bytes());
        b.extend(84u32.to_le_bytes());
        for v in &m.vertices {
            v.pos.iter().chain(&v.normal).for_each(|f| b.extend(f.to_le_bytes()));
            b.extend(v.color);
            b.extend(5u32.to_le_bytes());
            v.uv.iter().for_each(|f| b.extend(f.to_le_bytes()));
            b.extend([0; 84 - 40]);
        }
        b.extend((m.indices.len() as u32).to_le_bytes());
        m.indices.iter().for_each(|i| b.extend(i.to_le_bytes()));
        const MASK: [u8; 31] = [86, 46, 110, 88, 49, 32, 48, 4, 52, 105, 12, 119, 12, 1, 94, 0, 26, 96, 55, 105, 29, 82, 43, 7, 79, 36, 89, 101, 83, 4, 122];
        b.iter().enumerate().map(|(i, b)| b ^ MASK[i % 31]).collect()
    }

    /// The file an old union's asset is.
    pub fn union_file() -> Vec<u8> {
        use rbx_dom_weak::{types::BinaryString, InstanceBuilder, WeakDom};
        let part = InstanceBuilder::new("PartOperationAsset").with_property("MeshData", BinaryString::from(union_data()));
        let dom = WeakDom::new(InstanceBuilder::new("DataModel").with_child(part));
        let mut out = vec![];
        rbx_binary::to_writer(&mut out, &dom, dom.root().children()).unwrap();
        out
    }

    #[test]
    fn filemesh_reads_an_old_unions_asset() {
        let s = read_union(&union_file()).unwrap();
        assert_eq!((s.mesh.indices.len(), s.mesh.min, s.mesh.max, s.colored), (6, Vec3::new(0., 0., 3.), Vec3::new(4., 4., 3.), true));
        assert!(read_union(HULL).is_err() && read_mesh_data(b"").is_err());
    }

    /// The fifth format's counts, which the reader reserves by, against the bytes there are.
    #[test]
    fn filemesh_csgmdl5_counts_are_checked() {
        let head = b"\x15\x7d\x29\x15\x75\x6c\x35\x04\x34\x69";
        for tail in [&[0xff; 40][..], &[0; 16], &[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff, 0xff, 0x7f, 0xff, 0xff, 0xff, 0x7f]] {
            let b = [&head[..], tail].concat();
            assert!(check_csgmdl5(&b).is_err(), "{tail:?}");
            assert!(read_mesh_data(&b).is_err());
        }
    }
}

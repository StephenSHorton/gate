//! Terrain voxels to triangles: surface nets, a mesh for each chunk, ground and water apart.
//! The rule is Studio's as spike S11 measured it with rays on a box of ours: exact for the
//! materials it tried but Rock, whose surface Studio roughens.
//!
//! A voxel's level counts at its middle, and the surface is wherever some meets none, however
//! little it is: `level` x 4 studs from the first one's middle towards the empty one's. So full
//! ground reaches 2 studs past its voxels. Each of those crossings gives one quad, in the
//! colour of its ground, between the four cells around it, with one corner in each cell, the
//! middle of the cell's crossings. Water is the same, 2 studs lower. A chunk makes the quads
//! whose lower end is in it and reads three voxels past its edges, so chunks meet with no crack
//! and no quad twice. The ground is closed; the water isn't where it runs into ground.

use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, PoisonError, Weak};

use glam::Vec3;

use crate::mesh::{TriMesh, Vertex};
use crate::terrain::{self, at, Chunk, Colors, Grid, Plane, N, STUDS};

/// The colour of a slot nothing names.
const UNKNOWN: [u8; 3] = [140, 140, 140];
/// The most triangles, and corners, of a scene's terrain. Flat ground has 2048 a chunk, so this is
/// about 8000 studs each way.
pub const MOST: usize = 8_000_000;

/// The surface of one chunk.
#[derive(Debug, Clone, PartialEq)]
pub struct Piece {
    pub water: bool,
    /// In world studs.
    pub mesh: Arc<TriMesh>,
}

/// A terrain's surface.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Surface {
    /// By where the chunks are, ground before water.
    pub pieces: Vec<Piece>,
    /// How many chunks the file holds.
    pub chunks: usize,
    /// The slots of the ground that no colour was found for.
    pub unknown: Vec<u8>,
}

impl Surface {
    /// Triangles of ground and of water.
    pub fn triangles(&self) -> [usize; 2] {
        [false, true].map(|w| self.pieces.iter().filter(|p| p.water == w).map(|p| p.mesh.indices.len() / 3).sum())
    }

    /// What it takes of [`MOST`].
    pub fn size(&self) -> usize {
        self.pieces.iter().map(|p| size(&p.mesh)).sum()
    }
}

fn size(m: &TriMesh) -> usize {
    m.vertices.len().max(m.indices.len() / 3)
}

/// What a `SmoothGrid` looks like, or a clause on why it can't be drawn.
pub type Made = Result<Surface, String>;

/// Reads and meshes a blob, up to `most` triangles. A scene built again as its assets arrive
/// gets the same meshes, or the same refusal, for as long as the scene before holds them.
pub fn made(blob: &[u8], colors: &Colors, most: usize) -> Arc<Made> {
    type Held = HashMap<blake3::Hash, (usize, Weak<Made>)>;
    static MADE: LazyLock<Mutex<Held>> = LazyLock::new(Default::default);
    let key = blake3::Hasher::new().update(blob).update(format!("{colors:?}").as_bytes()).finalize();
    let held = || MADE.lock().unwrap_or_else(PoisonError::into_inner);
    let before = held().get(&key).and_then(|(within, m)| Some((*within, m.upgrade()?)));
    if let Some((_, m)) = before.filter(|(within, m)| *within == most || m.is_ok()) {
        return m;
    }
    let new = Arc::new(terrain::decode(blob).and_then(|g| surface_within(&g, colors, most)));
    let mut held = held();
    // Now and then, as a file can hold many.
    if held.len().is_power_of_two() {
        held.retain(|_, m| m.1.strong_count() > 0);
    }
    held.insert(key, (most, Arc::downgrade(&new)));
    new
}

/// Meshes a grid on as many threads as help.
pub fn surface(grid: &Grid, colors: &Colors) -> Made {
    surface_within(grid, colors, MOST)
}

fn surface_within(grid: &Grid, colors: &Colors, most: usize) -> Made {
    // The quads between a chunk and what is below it are that one's, in the file or not.
    let below = |p: [i32; 3], a: usize| {
        let mut p = p;
        p[a] -= 1;
        p
    };
    let targets: BTreeSet<[i32; 3]> = grid.chunks.keys().flat_map(|p| [*p, below(*p, 0), below(*p, 1), below(*p, 2)]).collect();
    let targets: Vec<[i32; 3]> = targets.into_iter().collect();
    let (next, total) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let work = || {
        let (mut w, mut out) = (Work::new(), vec![]);
        while let Some((i, p)) = { let i = next.fetch_add(1, Ordering::Relaxed); targets.get(i).map(|p| (i, *p)) } {
            if total.load(Ordering::Relaxed) > most {
                break;
            }
            if !w.gather(grid, p) {
                continue;
            }
            for water in [false, true] {
                if let Some(mesh) = w.mesh(p, water, colors) {
                    total.fetch_add(size(&mesh), Ordering::Relaxed);
                    out.push(((i, water), Piece { water, mesh: Arc::new(mesh) }));
                }
            }
        }
        (out, w.used)
    };
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(8).min(targets.len().div_ceil(4)).max(1);
    let done: Vec<_> = std::thread::scope(|s| {
        // Without another thread, this one does it.
        let others: Vec<_> = (1..threads).filter_map(|_| std::thread::Builder::new().spawn_scoped(s, work).ok()).collect();
        let own = work();
        others.into_iter().map(|t| t.join().expect("a mesher doesn't panic")).chain([own]).collect()
    });
    if total.into_inner() > most {
        return Err(terrain::TOO_MUCH.into());
    }
    let unknown = (2..64u8).filter(|s| colors.0[usize::from(*s)].is_none() && done.iter().any(|d| d.1[usize::from(*s)])).collect();
    let mut pieces: Vec<_> = done.into_iter().flat_map(|d| d.0).collect();
    pieces.sort_unstable_by_key(|p| p.0);
    Ok(Surface { pieces: pieces.into_iter().map(|p| p.1).collect(), chunks: grid.chunks.len(), unknown })
}

/// Voxels read past a chunk's edge: one for the surface, one for the way its corners face, one
/// to carry water into the ground.
const EDGE: usize = 3;
const P: usize = N + 2 * EDGE;
/// How far apart neighbours along x, y and z are in a [`Work`].
const STEP: [usize; 3] = [1, P * P, P];
const FULL: u8 = 255;
const NONE: u32 = u32::MAX;
/// How far below its crossings water is drawn, in studs.
const WATER_DOWN: f32 = 2.0;

/// Where the surface is in a cell (the cube between eight voxels' middles).
struct Corner {
    pos: Vec3,
    /// The way out of the surface, as long as the quads around it are big.
    out: Vec3,
    /// Its vertex in each slot that has one.
    vertices: Vec<(u8, u32)>,
}

struct Quad {
    corners: [u32; 4],
    slot: u8,
    turned: bool,
}

/// A chunk with its edges, and room to mesh it; used again for the next one.
struct Work {
    slot: Vec<u8>,
    solid: Vec<u8>,
    liquid: Vec<u8>,
    /// `liquid`, carried into the ground beside it.
    water: Vec<u8>,
    /// Which of `corners` a cell has.
    corner: Vec<u32>,
    corners: Vec<Corner>,
    /// The chunk's own quads: their corners, facing out, and slot.
    quads: Vec<Quad>,
    /// The slots seen on the ground's surface.
    used: [bool; 64],
}

impl Work {
    fn new() -> Work {
        let v = || vec![0u8; P * P * P];
        Work { slot: v(), solid: v(), liquid: v(), water: v(), corner: vec![NONE; P * P * P], corners: vec![], quads: vec![], used: [false; 64] }
    }

    /// Takes in chunk `p` and what is around it; false when it has no surface.
    fn gather(&mut self, grid: &Grid, p: [i32; 3]) -> bool {
        const AIR: Chunk = Chunk { slot: Plane::Same(0), solid: Plane::Same(0), liquid: Plane::Same(0) };
        let near: [&Chunk; 27] = std::array::from_fn(|k| {
            let d = [k % 3, k / 3 % 3, k / 9].map(|d| d as i32 - 1);
            grid.chunks.get(&std::array::from_fn(|a| p[a] + d[a])).unwrap_or(&AIR)
        });
        // Ground alike all round and water alike all round: nothing starts or ends here.
        let even = |plane: fn(&Chunk) -> &Plane| matches!(plane(near[0]), Plane::Same(_)) && near.iter().all(|c| plane(c) == plane(near[0]));
        if even(|c| &c.solid) && even(|c| &c.liquid) {
            return false;
        }
        // Where row or layer `v` is: the chunk along that axis, and the voxel in it.
        let side = |v: usize| match v {
            _ if v < EDGE => (0, N + v - EDGE),
            _ if v < EDGE + N => (1, v - EDGE),
            _ => (2, v - EDGE - N),
        };
        for y in 0..P {
            for z in 0..P {
                let ((cy, iy), (cz, iz)) = (side(y), side(z));
                let row = P * z + P * P * y;
                for (cx, ix, from, len) in [(0, N - EDGE, 0, EDGE), (1, 0, EDGE, N), (2, 0, EDGE + N, EDGE)] {
                    let (c, i, to) = (near[cx + 3 * cy + 9 * cz], at(ix, iy, iz), row + from..row + from + len);
                    c.slot.copy(i, &mut self.slot[to.clone()]);
                    c.solid.copy(i, &mut self.solid[to.clone()]);
                    c.liquid.copy(i, &mut self.liquid[to]);
                }
            }
        }
        self.water.copy_from_slice(&self.liquid);
        // Full ground holds no water, so the water's surface would curl down in front of a
        // shore. Carried one voxel sideways into the ground, it stays level, as in Studio.
        if near.iter().any(|c| c.liquid != Plane::Same(0)) {
            for (y, z, x) in (1..P - 1).flat_map(|y| (1..P - 1).flat_map(move |z| (1..P - 1).map(move |x| (y, z, x)))) {
                let i = x + P * z + P * P * y;
                if self.liquid[i] == 0 && self.solid[i] > 0 {
                    let row = |i: usize| self.liquid[i - 1].max(self.liquid[i]).max(self.liquid[i + 1]);
                    self.water[i] = row(i - P).max(row(i)).max(row(i + P));
                }
            }
        }
        true
    }

    /// The surface of the ground or the water in the chunk gathered last.
    fn mesh(&mut self, p: [i32; 3], water: bool, colors: &Colors) -> Option<TriMesh> {
        let level = if water { &self.water } else { &self.solid };
        self.corner.fill(NONE);
        self.corners.clear();
        self.quads.clear();
        // One more each way than the chunk's own, so its corners face as the next chunk's do.
        let own = EDGE..EDGE + N;
        let all = || own.start - 1..own.end + 1;
        for (y, z, x) in all().flat_map(|y| all().flat_map(move |z| all().map(move |x| (y, z, x)))) {
            let i = x + P * z + P * P * y;
            for a in 0..3 {
                let j = i + STEP[a];
                if (level[i] > 0) == (level[j] > 0) {
                    continue;
                }
                let (full, empty) = if level[i] > 0 { (i, j) } else { (j, i) };
                // Water against full ground is inside it, but for low water under a ceiling.
                if water && self.solid[empty] == FULL && !(a == 1 && full == i && level[i] < 128) {
                    continue;
                }
                let (b, c) = (STEP[(a + 1) % 3], STEP[(a + 2) % 3]);
                let corners = [i - b - c, i - c, i, i - b].map(|cell| {
                    if self.corner[cell] == NONE {
                        self.corner[cell] = self.corners.len() as u32;
                        self.corners.push(Corner { pos: corner(level, cell, p, if water { WATER_DOWN } else { 0.0 }), out: Vec3::ZERO, vertices: vec![] });
                    }
                    self.corner[cell]
                });
                let [q0, q1, q2, q3] = corners.map(|c| self.corners[c as usize].pos);
                let up = (q2 - q0).cross(q3 - q1);
                for c in corners {
                    self.corners[c as usize].out += if full == i { up } else { -up };
                }
                if [x, y, z].iter().all(|v| own.contains(v)) {
                    let slot = if water { 1 } else { self.slot[full] & 63 };
                    self.used[usize::from(slot)] |= !water;
                    self.quads.push(Quad { corners, slot, turned: full == j });
                }
            }
        }
        let patterns = colors.patterns();
        let (mut vertices, mut indices) = (Vec::with_capacity(self.corners.len()), Vec::with_capacity(6 * self.quads.len()));
        for q in &self.quads {
            // A corner is a vertex in each slot it touches, all in one place, so the ground
            // stays closed where slots meet.
            let mut v = q.corners.map(|c| {
                let c = &mut self.corners[c as usize];
                if let Some(v) = c.vertices.iter().find(|v| v.0 == q.slot) {
                    return v.1;
                }
                let [r, g, b] = colors.0[usize::from(q.slot)].unwrap_or(UNKNOWN);
                let normal = c.out.try_normalize().unwrap_or(Vec3::Y).to_array();
                vertices.push(Vertex { pos: c.pos.to_array(), normal, uv: [0.0; 2], color: [r, g, b, patterns[usize::from(q.slot)]] });
                c.vertices.push((q.slot, vertices.len() as u32 - 1));
                vertices.len() as u32 - 1
            });
            // Cut between corners 1 and 3, for level ground from (-x, +z) to (+x, -z): as
            // Studio does, but on Sand it often takes the other way; why isn't known.
            match q.turned {
                false => indices.extend([v[0], v[1], v[3], v[1], v[2], v[3]]),
                true => {
                    v.reverse();
                    indices.extend([v[0], v[1], v[2], v[0], v[2], v[3]]);
                }
            }
        }
        (!indices.is_empty()).then(|| TriMesh::new(vertices, indices))
    }
}

/// The corner of the surface in a cell of chunk `p`: the middle of the places where some meets
/// none on the cell's edges, in studs and `lower`.
fn corner(level: &[u8], cell: usize, p: [i32; 3], lower: f32) -> Vec3 {
    let f: [f32; 8] = std::array::from_fn(|k| f32::from(level[cell + (0..3).map(|a| (k >> a & 1) * STEP[a]).sum::<usize>()]) / 255.0);
    let (mut sum, mut n) = (Vec3::ZERO, 0.0);
    for a in 0..3 {
        for (k, l) in (0..8).filter(|k| k >> a & 1 == 0).map(|k| (k, k | 1 << a)).filter(|(k, l)| (f[*k] > 0.0) != (f[*l] > 0.0)) {
            let mut at = Vec3::from_array(std::array::from_fn(|b| (k >> b & 1) as f32));
            at[a] = if f[k] > 0.0 { f[k] } else { 1.0 - f[l] };
            sum += at;
            n += 1.0;
        }
    }
    let t = sum / n;
    // The cell in whole numbers first: two chunks that share it get the same bits, or a hair
    // of a crack shows.
    let q = [cell % P, cell / (P * P), cell / P % P];
    let mut pos: [f32; 3] = std::array::from_fn(|a| (p[a] * N as i32 + q[a] as i32 - EDGE as i32) as f32 * STUDS + (t[a] + 0.5) * STUDS);
    pos[1] -= lower;
    pos.into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terrain::tests::{grid, region, PAIRS};
    use crate::terrain::{box_id, decode, read_vox};
    use std::collections::HashMap;

    /// How many edges of the triangles have no partner going the other way; 0 is closed.
    fn open_edges<'a>(meshes: impl IntoIterator<Item = &'a TriMesh>) -> usize {
        let (mut ids, mut edges) = (HashMap::<[u32; 3], usize>::new(), HashMap::<(usize, usize), i32>::new());
        for m in meshes {
            let v: Vec<usize> = m.vertices.iter().map(|v| { let n = ids.len(); *ids.entry(v.pos.map(|c| (c + 0.0).to_bits())).or_insert(n) }).collect();
            for t in m.indices.chunks_exact(3) {
                for (a, b) in [(0, 1), (1, 2), (2, 0)].map(|(a, b)| (v[t[a] as usize], v[t[b] as usize])) {
                    *edges.entry((a.min(b), a.max(b))).or_default() += (a < b) as i32 - (a > b) as i32;
                }
            }
        }
        edges.values().filter(|n| **n != 0).count()
    }

    fn defaults() -> Colors {
        Colors::STUDIO
    }

    fn ground(s: &Surface) -> impl Iterator<Item = &TriMesh> {
        s.pieces.iter().filter(|p| !p.water).map(|p| &*p.mesh)
    }

    /// The highest point of the triangles over (x, z).
    fn top(meshes: &[&TriMesh], x: f32, z: f32) -> Option<f32> {
        let over = |m: &&TriMesh| {
            let hit = |t: &[u32]| {
                let [a, b, c] = [0, 1, 2].map(|k| m.vertices[t[k] as usize].pos);
                let d = (b[2] - c[2]) * (a[0] - c[0]) + (c[0] - b[0]) * (a[2] - c[2]);
                let l = ((b[2] - c[2]) * (x - c[0]) + (c[0] - b[0]) * (z - c[2])) / d;
                let k = ((c[2] - a[2]) * (x - c[0]) + (a[0] - c[0]) * (z - c[2])) / d;
                (d.abs() > 1e-6 && l.min(k).min(1.0 - l - k) >= -1e-5).then(|| l * a[1] + k * b[1] + (1.0 - l - k) * c[1])
            };
            m.indices.chunks_exact(3).filter_map(hit).reduce(f32::max)
        };
        meshes.iter().filter_map(over).reduce(f32::max)
    }

    /// Against Studio: the height of ground and water at every second stud of our test box
    /// (grass, a sand-ringed lake, five pits with water at five levels, a rock hill), from rays
    /// cast there (spike S11).
    #[test]
    fn terrain_surface_is_where_studios_rays_hit_it() {
        #[derive(serde::Deserialize)]
        struct Rays {
            solid: Vec<Vec<f32>>,
            water: Vec<Vec<f32>>,
        }
        let rays: Rays = serde_json::from_slice(&crate::terrain::tests::vox("viewer/tests/fixtures/terrain/30_0_30.rays.json.gz")).unwrap();
        let g = decode(&region("30_0_30")).unwrap();
        let s = surface(&g, &defaults()).unwrap();
        // In the box's own studs, as floats are finer there.
        let home = |m: &TriMesh| TriMesh::new(m.vertices.iter().map(|v| Vertex { pos: [v.pos[0] - 3840.0, v.pos[1], v.pos[2] - 3840.0], ..*v }).collect(), m.indices.clone());
        let of = |water: bool| s.pieces.iter().filter(|p| p.water == water).map(|p| home(&p.mesh)).collect::<Vec<_>>();
        let (ground, water) = (of(false), of(true));
        let (ground, water): (Vec<_>, Vec<_>) = (ground.iter().collect(), water.iter().collect());
        let c = &g.chunks[&[30, 0, 30]];
        // Under or beside a ray.
        let near = |x: usize, z: usize, slots: &[u8]| (0..N).any(|y| [x / 4, (x + 1) / 4, (x - 3) / 4].iter().any(|x| [z / 4, (z + 1) / 4, (z - 3) / 4].iter().any(|z| slots.contains(&c.slot.get(at(*x, y, *z))))));
        // Rock (slot 40 is Rock too): Studio roughens it.
        let rock = |x: usize, z: usize| near(x, z, &[8, 40]);
        let (mut n, mut cut, mut wet) = (0, 0, 0);
        for (x, z) in (5..124).step_by(2).flat_map(|x| (5..124).step_by(2).map(move |z| (x, z))) {
            let got = top(&ground, x as f32, z as f32).unwrap();
            let studio = rays.solid[z / 2][x / 2];
            if !rock(x, z) {
                n += 1;
                let off = (got - studio).abs() > 0.02;
                cut += usize::from(off);
                assert!(!off || near(x, z, &[6]), "off without Sand at {x}, {z}: {got}, in Studio {studio}");
                // Off by no more than the other way to cut the quad makes, and on Sand alone.
                assert!((got - studio).abs() < 0.45, "ground at {x}, {z}: {got}, in Studio {studio}");
            }
            let (got, studio) = (top(&water, x as f32, z as f32).filter(|y| *y > got), rays.water[z / 2][x / 2]);
            assert_eq!(got.is_some(), studio > 0.0, "water at {x}, {z}: {got:?}, in Studio {studio}");
            if let Some(y) = got {
                wet += 1;
                assert!((y - studio).abs() < 0.02, "water at {x}, {z}: {y}, in Studio {studio}");
            }
        }
        assert!(n > 3000 && cut * 20 < n && wet == 260, "{cut} of {n} off, {wet} wet");
    }

    #[test]
    fn terrain_surface_is_closed() {
        for (name, water) in [("18_2_10", true), ("22_2_10", true), ("12_2_10", false), ("13_2_10", false), ("30_0_30", true)] {
            let s = surface(&decode(&region(name)).unwrap(), &defaults()).unwrap();
            assert!(!water || s.triangles()[1] > 0, "{name}");
            assert_eq!(open_edges(ground(&s)), 0, "{name}");
            for t in ground(&s).flat_map(|m| m.indices.chunks_exact(3).map(move |t| (m, t))) {
                assert!(t.1.iter().all(|i| (*i as usize) < t.0.vertices.len()));
            }
        }
    }

    #[test]
    fn terrain_chunks_meet_without_a_crack() {
        // A wavy hill over 3 x 2 x 3 chunks, each made on whatever thread.
        let chunks = (0..18).map(|k| [k % 3 - 1, k / 9 - 1, k / 3 % 3 - 1]);
        let g = grid(chunks, |[x, y, z]| {
            let h = 5.0 + 9.0 * (x as f32 * 0.11).sin() + 7.0 * (z as f32 * 0.07).cos();
            let full = ((h - y as f32).clamp(0.0, 1.0) * 255.0) as u8;
            (if full == 0 { 0 } else { 2 + (x.rem_euclid(5) as u8) }, full, 0)
        });
        let s = surface(&g, &defaults()).unwrap();
        assert!(s.pieces.len() > 6);
        assert_eq!(open_edges(ground(&s)), 0);
        // Left out of the file, air is still air: the same surface.
        assert_eq!(surface(&decode(&terrain::encode(&g)).unwrap(), &defaults()).unwrap().pieces, s.pieces);
        // The triangles face out: they hold ground, they don't cut it away. And so do the normals.
        let (mut volume, mut turned, mut n) = (0.0f64, 0, 0);
        for m in ground(&s) {
            for t in m.indices.chunks_exact(3) {
                let v = |k: usize| m.vertices[t[k] as usize];
                let at = |k: usize| Vec3::from(v(k).pos);
                let out: Vec3 = (0..3).map(|k| Vec3::from(v(k).normal)).sum();
                volume += f64::from(at(0).dot(at(1).cross(at(2)))) / 6.0;
                turned += usize::from((at(1) - at(0)).cross(at(2) - at(0)).dot(out) < 0.0);
                n += 1;
            }
        }
        let mut at: HashMap<[u32; 3], [f32; 3]> = HashMap::new();
        for v in ground(&s).flat_map(|m| &m.vertices) {
            let n = *at.entry(v.pos.map(|c| (c + 0.0).to_bits())).or_insert(v.normal);
            assert!(Vec3::from(n).abs_diff_eq(v.normal.into(), 1e-3), "a seam in the light at {:?}", v.pos);
        }
        assert!(volume > 384.0 * 384.0 * 100.0 && turned * 1000 < n, "{volume} {turned} of {n}");
    }

    #[test]
    fn terrain_ground_is_where_the_voxels_say() {
        // Two chunks of ground 8 voxels deep: 2 studs past its voxels on every side, as in Studio.
        let g = grid([[0, 0, 0], [1, 0, 0]], |[_, y, _]| if y < 8 { (6, 255, 0) } else { (0, 0, 0) });
        let s = surface(&g, &defaults()).unwrap();
        let all: Vec<&Vertex> = ground(&s).flat_map(|m| &m.vertices).collect();
        let (lo, hi) = all.iter().fold((Vec3::INFINITY, Vec3::NEG_INFINITY), |(l, h), v| (l.min(v.pos.into()), h.max(v.pos.into())));
        assert_eq!((lo, hi), (Vec3::splat(-2.0), Vec3::new(258.0, 34.0, 130.0)));
        let sand = crate::materials::named("Sand").unwrap();
        assert!(all.iter().all(|v| v.color == [207, 203, 167, sand]), "Sand");
        let top = all.iter().filter(|v| v.pos[0] > 8.0 && v.pos[0] < 248.0 && v.pos[2] > 8.0 && v.pos[2] < 120.0 && v.pos[1] > 16.0);
        assert!(top.clone().count() > 500 && top.clone().all(|v| v.pos[1] == 34.0 && v.normal == [0.0, 1.0, 0.0]));
        // One thin layer still shows: a plate 4 studs x its level each way from its middle.
        let thin = surface(&grid([[0, 0, 0]], |[_, y, _]| if y == 5 { (6, 51, 0) } else { (0, 0, 0) }), &defaults()).unwrap();
        let ys: Vec<f32> = ground(&thin).flat_map(|m| &m.vertices).filter(|v| v.pos[0] > 8.0 && v.pos[0] < 120.0 && v.pos[2] > 8.0 && v.pos[2] < 120.0).map(|v| v.pos[1]).collect();
        assert!(ys.len() > 1000 && ys.iter().all(|y| ((y - 22.0).abs() - 0.8).abs() < 1e-3), "{:?}", ys.first());
    }

    #[test]
    fn terrain_from_a_vox_is_the_region_s() {
        let (name, file) = PAIRS[2];
        let vox = Grid { chunks: [(box_id(name).unwrap(), read_vox(&terrain::tests::vox(file)).unwrap())].into() };
        assert_eq!(surface(&vox, &defaults()), surface(&decode(&region(name)).unwrap(), &defaults()));
    }

    #[test]
    fn terrain_water_lies_flat_and_meets_its_shore() {
        // A pond 4 voxels deep in ground 8 deep, its water to the middle of the last.
        let g = grid([[0, 0, 0]], |[x, y, z]| {
            let pond = (8..24).contains(&x) && (8..24).contains(&z) && y >= 4;
            match y {
                0..8 if !pond => (2, 255, 0),
                4..7 => (0, 0, 255),
                7 => (0, 0, 128),
                _ => (0, 0, 0),
            }
        });
        let s = surface(&g, &defaults()).unwrap();
        let water: Vec<&Vertex> = s.pieces.iter().filter(|p| p.water).flat_map(|p| &p.mesh.vertices).collect();
        assert!(!water.is_empty());
        let inner = water.iter().filter(|v| v.pos[0] > 40.0 && v.pos[0] < 88.0 && v.pos[2] > 40.0 && v.pos[2] < 88.0);
        assert!(inner.clone().count() > 100 && inner.clone().all(|v| (v.pos[1] - 30.0).abs() < 0.02), "only its top shows, at 7.5 x 4 studs");
        // Level into the bank, whose ground stands at x = 34.
        let reach = water.iter().filter(|v| (v.pos[1] - 30.0).abs() < 0.02).map(|v| v.pos[0]).fold(f32::INFINITY, f32::min);
        assert!(reach < 34.0, "{reach}");
    }

    #[test]
    fn terrain_even_chunks_cost_nothing_and_too_many_triangles_are_refused() {
        // A block of 5^3 full chunks: only its outside is meshed.
        let g = grid((0..125).map(|k| [k % 5, k / 5 % 5, k / 25]), |_| (8, 255, 0));
        let s = surface(&g, &defaults()).unwrap();
        assert_eq!(s.triangles(), [6 * 2 * 160 * 160, 0]);
        assert_eq!(open_edges(ground(&s)), 0);
        assert!(surface_within(&g, &defaults(), 100_000).unwrap_err() == terrain::TOO_MUCH);
        // A slot without a colour is named.
        let odd = grid([[0, 0, 0]], |[_, y, _]| if y < 4 { (50, 255, 0) } else { (0, 0, 0) });
        let s = surface(&odd, &defaults()).unwrap();
        assert_eq!(s.unknown, [50]);
        assert_eq!(ground(&s).next().unwrap().vertices[0].color, [140, 140, 140, 0]);
    }

    #[test]
    fn terrain_is_made_once_while_a_scene_holds_it() {
        let blob = region("12_2_10");
        let made = |blob: &[u8], most| made(blob, &defaults(), most);
        let a = made(&blob, MOST);
        assert!(Arc::ptr_eq(&a, &made(&blob, MOST)) && Arc::ptr_eq(&a, &made(&blob, 5)), "it is there already");
        let other = super::made(&blob, &Colors([None; 64], [0; 64]), MOST);
        assert!(!Arc::ptr_eq(&a, &other), "other colours");
        // A refusal is held too, but only for as much room as it had.
        drop(a);
        let no = made(&blob, 5);
        assert!(no.is_err() && Arc::ptr_eq(&no, &made(&blob, 5)));
        assert!(made(&blob, MOST).is_ok());
        assert!(made(&blob[..50], MOST).is_err());
    }
}

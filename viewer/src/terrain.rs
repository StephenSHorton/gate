//! Terrain voxels, as three kinds of file hold them: `SmoothGrid` (a place's `Terrain` and a
//! `TerrainRegion` hold the same blob), gate's own `.vox` box (`src/world/terrain.rs`, "The
//! `.vox` layout"), and the colours by slot. Pure, and the files are not trusted.
//!
//! **`SmoothGrid`** (the format description in rbx-dom PR #444, `docs/smooth-grid.md`, an MIT
//! draft, put right by real files in spike S9; no code from it):
//!
//! ```text
//! u8 version = 1, u8 log2(chunk edge) = 5, then chunks to the end; air chunks are left out
//! chunk: 12 bytes, 3 x i32 big-endian, interleaved (X0 Y0 Z0 X1 Y1 Z1 ...): how far it is from
//!        the chunk before (the first from 0, 0, 0); then runs until 32^3 voxels are filled,
//!        x fastest, then z, then y
//! run:   u8 flag: slot (bits 0-5) | 0x40 a solid byte follows | 0x80 a count byte follows
//!        [u8 b]      how full: min(b + 1, 255) / 255; without it, full
//!        [u8 count]  count + 1 voxels
//!        [u8 liquid] only after a count of 0: how full of water, of 255
//! ```
//!
//! Slot 0 is air, 1 water (how full goes to the water), 2-63 the place's material slots. A
//! chunk covers 128 studs: chunk (1, 0, 0) starts at x = 128.

use std::collections::BTreeMap;

use serde::Deserialize;

use crate::materials;

/// Voxels along a chunk's edge, and in a chunk.
pub const N: usize = 32;
pub const VOXELS: usize = N * N * N;
/// Studs along a voxel's edge.
pub const STUDS: f32 = 4.0;
/// A `.vox` file's length: slots, then how full of ground, then of water (`f32`s).
pub const VOX_LEN: usize = VOXELS * 9;
/// The furthest chunk from the origin, each way: a million studs. Past what Studio makes.
const FURTHEST: i32 = 8192;
/// The most chunks read, and the most of them that aren't one voxel throughout: up to 96 KB
/// each in memory, for as little as 300 bytes of file.
const MOST: usize = 131_072;
const MOST_MIXED: usize = 8192;

/// Why terrain past a limit isn't drawn.
pub const TOO_MUCH: &str = "it holds more terrain than gate draws";

/// Where a voxel is in a chunk: the blob's own order.
pub fn at(x: usize, y: usize, z: usize) -> usize {
    x + N * z + N * N * y
}

/// One number for each voxel of a chunk, small when it is the same for all.
#[derive(Debug, Clone, PartialEq)]
pub enum Plane {
    Same(u8),
    Each(Box<[u8]>),
}

impl Plane {
    fn new(v: &[u8]) -> Plane {
        // (Each with the next one: compared as blocks of memory, so quick.)
        match v[1..] == v[..v.len() - 1] {
            true => Plane::Same(v[0]),
            false => Plane::Each(v.into()),
        }
    }

    pub fn get(&self, i: usize) -> u8 {
        match self {
            Plane::Same(v) => *v,
            Plane::Each(v) => v[i],
        }
    }

    /// Voxels `from..` in a row along x.
    pub fn copy(&self, from: usize, to: &mut [u8]) {
        match self {
            Plane::Same(v) => to.fill(*v),
            Plane::Each(v) => to.copy_from_slice(&v[from..from + to.len()]),
        }
    }
}

/// 32^3 voxels. A slot is 0 where there is no ground (water alone too); how full of ground and
/// of water is of 255, each on its own.
#[derive(Debug, Clone, PartialEq)]
pub struct Chunk {
    pub slot: Plane,
    pub solid: Plane,
    pub liquid: Plane,
}

impl Chunk {
    fn new(slot: &[u8], solid: &[u8], liquid: &[u8]) -> Chunk {
        Chunk { slot: Plane::new(slot), solid: Plane::new(solid), liquid: Plane::new(liquid) }
    }

    /// One voxel throughout.
    pub fn is_even(&self) -> bool {
        matches!((&self.slot, &self.solid, &self.liquid), (Plane::Same(_), Plane::Same(_), Plane::Same(_)))
    }

    pub fn is_air(&self) -> bool {
        (&self.solid, &self.liquid) == (&Plane::Same(0), &Plane::Same(0))
    }
}

/// Chunks by where they are, in chunks.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Grid {
    pub chunks: BTreeMap<[i32; 3], Chunk>,
}

/// Reads a `SmoothGrid`. The error is a clause: "can't be read: ...".
pub fn decode(b: &[u8]) -> Result<Grid, String> {
    decode_within(b, MOST_MIXED)
}

fn decode_within(b: &[u8], most_mixed: usize) -> Result<Grid, String> {
    const SHORT: &str = "it ends in the middle of a chunk";
    let mut grid = Grid::default();
    let [version, size, rest @ ..] = b else { return if b.is_empty() { Ok(grid) } else { Err(SHORT.into()) } };
    if (*version, *size) != (1, 5) {
        return Err(format!("it is of a kind gate doesn't know (version {version}, chunks of 2^{size})"));
    }
    let mut rest = rest;
    let byte = |rest: &mut &[u8]| -> Result<u8, String> {
        let (v, after) = rest.split_first().ok_or(SHORT)?;
        *rest = after;
        Ok(*v)
    };
    let (mut pos, mut mixed) = ([0i32; 3], 0);
    let (mut slots, mut solids, mut liquids) = (vec![0u8; VOXELS], vec![0u8; VOXELS], vec![0u8; VOXELS]);
    while !rest.is_empty() {
        let (head, after) = rest.split_at_checked(12).ok_or(SHORT)?;
        rest = after;
        for a in 0..3 {
            pos[a] = pos[a].wrapping_add(i32::from_be_bytes([head[a], head[a + 3], head[a + 6], head[a + 9]]));
        }
        if pos.iter().any(|p| !(-FURTHEST..=FURTHEST).contains(p)) {
            return Err("a chunk of it is too far away".into());
        }
        let mut i = 0;
        while i < VOXELS {
            let flag = byte(&mut rest)?;
            let mut solid = if flag & 64 != 0 { byte(&mut rest)?.saturating_add(1) } else { 255 };
            let (mut n, mut liquid) = (1, 0);
            if flag & 128 != 0 {
                n = usize::from(byte(&mut rest)?) + 1;
                if n == 1 {
                    liquid = byte(&mut rest)?;
                }
            }
            if i + n > VOXELS {
                return Err("a chunk of it holds too many voxels".into());
            }
            let mut slot = flag & 63;
            if slot < 2 {
                if slot == 1 {
                    liquid = liquid.max(solid);
                }
                (slot, solid) = (0, 0);
            }
            slots[i..i + n].fill(slot);
            solids[i..i + n].fill(solid);
            liquids[i..i + n].fill(liquid);
            i += n;
        }
        let chunk = Chunk::new(&slots, &solids, &liquids);
        mixed += usize::from(!chunk.is_even());
        if grid.chunks.len() >= MOST || mixed > most_mixed {
            return Err(TOO_MUCH.into());
        }
        if grid.chunks.insert(pos, chunk).is_some() {
            return Err("it holds a chunk twice".into());
        }
    }
    Ok(grid)
}

/// The `SmoothGrid` of a grid, in the bytes Studio writes for it: a `.vox` file and a world
/// folder's boxes become a `Terrain` like any other, and reading a blob and writing it again
/// is the test that it was understood.
pub fn encode(grid: &Grid) -> Vec<u8> {
    let mut out = vec![1u8, 5];
    let mut last = [0i32; 3];
    for (pos, c) in grid.chunks.iter().filter(|(_, c)| !c.is_air()) {
        let d: [[u8; 4]; 3] = std::array::from_fn(|a| pos[a].wrapping_sub(last[a]).to_be_bytes());
        for k in 0..4 {
            out.extend(d.map(|d| d[k]));
        }
        last = *pos;
        // Slot, how full, water: as the blob has them.
        let voxel = |i: usize| match (c.slot.get(i), c.solid.get(i), c.liquid.get(i)) {
            (_, 0, 0) => (0, 255, 0),
            (_, 0, liquid) => (1, liquid, 0),
            v => v,
        };
        let mut i = 0;
        while i < VOXELS {
            let (slot, full, liquid) = voxel(i);
            let mut n = 1;
            while liquid == 0 && n < 256 && i + n < VOXELS && voxel(i + n) == (slot, full, 0) {
                n += 1;
            }
            let level = full != 255 || liquid > 0;
            let count = n > 1 || liquid > 0;
            out.push(slot | u8::from(level) << 6 | u8::from(count) << 7);
            if level {
                out.push(full - 1);
            }
            if count {
                out.push((n - 1) as u8);
            }
            if liquid > 0 {
                out.push(liquid);
            }
            i += n;
        }
    }
    out
}

/// A box's id, `x_y_z` in chunks, as gate names its files (`BoxId` in `src/world/terrain.rs`).
pub fn box_id(s: &str) -> Option<[i32; 3]> {
    let mut parts = s.split('_').map(|p| p.parse::<i32>().ok().filter(|v| v.unsigned_abs() <= 1023));
    let id = [parts.next()??, parts.next()??, parts.next()??];
    parts.next().is_none().then_some(id)
}

/// Reads a `.vox`. The error is a clause.
pub fn read_vox(b: &[u8]) -> Result<Chunk, String> {
    if b.len() != VOX_LEN {
        return Err(format!("a .vox of gate's is {VOX_LEN} bytes, this is {}", b.len()));
    }
    let level = |plane: usize, i: usize| {
        let o = VOXELS + 4 * (VOXELS * plane + i);
        let v = f32::from_le_bytes(b[o..o + 4].try_into().expect("4 bytes"));
        match (0.0..=1.0).contains(&v) {
            true => Ok((v * 255.0).round() as u8),
            false => Err(format!("a voxel of it is {v} full, and 0 to 1 is all there is")),
        }
    };
    let (mut slots, mut solids, mut liquids) = (vec![0u8; VOXELS], vec![0u8; VOXELS], vec![0u8; VOXELS]);
    for y in 0..N {
        for z in 0..N {
            for x in 0..N {
                // A .vox goes x, then y, then z.
                let (i, to) = (x + N * y + N * N * z, at(x, y, z));
                let (slot, solid, liquid) = (b[i], level(0, i)?, level(1, i)?);
                (slots[to], solids[to], liquids[to]) = match slot {
                    2..=63 if solid > 0 => (slot, solid, liquid),
                    0 | 2..=63 => (0, 0, liquid),
                    1 => (0, 0, liquid.max(solid)),
                    _ => return Err(format!("a voxel of it has slot {slot}, and 63 is the last")),
                };
            }
        }
    }
    Ok(Chunk::new(&slots, &solids, &liquids))
}

/// A colour for each slot that has one, and its `Enum.Material` number where a file gives one
/// (else 0). Slots 0 and 1 are never ground.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Colors(pub [Option<[u8; 3]>; 64], pub [u32; 64]);

/// What the slots every place starts with are, from 2 on.
const USUAL: [&str; 21] = [
    "Grass", "Slate", "Concrete", "Brick", "Sand", "WoodPlanks", "Rock", "Glacier", "Snow", "Sandstone", "Mud", "Basalt", "Ground", "CrackedLava", "Asphalt", "Cobblestone", "Ice", "LeafyGrass", "Salt",
    "Limestone", "Pavement",
];

impl Colors {
    /// What Studio gives the slots every place starts with, 2 to 22 (read from it, spike S9;
    /// rbx-dom's own defaults are older).
    pub const STUDIO: Colors = {
        const START: [[u8; 3]; 21] = [
            [111, 126, 62],  // Grass
            [88, 89, 86],    // Slate
            [152, 152, 152], // Concrete
            [138, 97, 73],   // Brick
            [207, 203, 167], // Sand
            [172, 148, 108], // WoodPlanks
            [99, 100, 102],  // Rock
            [221, 228, 229], // Glacier
            [235, 253, 255], // Snow
            [148, 124, 95],  // Sandstone
            [121, 112, 98],  // Mud
            [75, 74, 74],    // Basalt
            [140, 130, 104], // Ground
            [255, 24, 67],   // CrackedLava
            [80, 84, 84],    // Asphalt
            [134, 134, 118], // Cobblestone
            [204, 210, 223], // Ice
            [106, 134, 64],  // LeafyGrass
            [255, 255, 254], // Salt
            [255, 243, 192], // Limestone
            [143, 144, 135], // Pavement
        ];
        let (mut c, mut i) = ([None; 64], 0);
        while i < START.len() {
            c[i + 2] = Some(START[i]);
            i += 1;
        }
        Colors(c, [0; 64])
    };

    /// `MaterialColors`, which names those same slots, in their order.
    pub fn of_materials(m: &rbx_dom_weak::types::MaterialColors) -> Colors {
        let (mut c, bytes) = ([None; 64], m.encode());
        for (slot, rgb) in c[2..].iter_mut().zip(bytes.get(6..).unwrap_or_default().chunks_exact(3)) {
            *slot = Some([rgb[0], rgb[1], rgb[2]]);
        }
        Colors(c, [0; 64])
    }

    /// These slots' colours in the place of the ones before.
    pub fn with(mut self, slots: &[Slot]) -> Colors {
        for s in slots {
            self.0[usize::from(s.slot)] = Some(s.color);
            self.1[usize::from(s.slot)] = s.material;
        }
        self
    }

    /// Each slot's row in `materials.rs`; 0 is plain.
    pub fn patterns(&self) -> [u8; 64] {
        std::array::from_fn(|slot| match self.1[slot] {
            0 => slot.checked_sub(2).and_then(|k| USUAL.get(k)).and_then(|n| materials::named(n)).unwrap_or(0),
            n => materials::index(n).unwrap_or(0),
        })
    }
}

/// A material slot of a place.
#[derive(Debug, Clone, PartialEq)]
pub struct Slot {
    /// 2 to 63.
    pub slot: u8,
    pub color: [u8; 3],
    /// `Enum.Material`'s number.
    pub material: u32,
    pub variant: String,
}

/// Reads `Terrain.Materials`: u32 version 1, u32 count, then for each slot u32 slot, 3 bytes
/// colour, u32 material, u32 length and the variant's name (seen empty only), little-endian.
pub fn read_slots(b: &[u8]) -> Result<Vec<Slot>, String> {
    struct Walk<'a>(&'a [u8]);
    impl<'a> Walk<'a> {
        fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
            let (head, rest) = self.0.split_at_checked(n).ok_or("it ends too soon")?;
            self.0 = rest;
            Ok(head)
        }
        fn int(&mut self) -> Result<u32, String> {
            Ok(u32::from_le_bytes(self.take(4)?.try_into().expect("4 bytes")))
        }
    }
    let mut w = Walk(b);
    let version = w.int()?;
    if version != 1 {
        return Err(format!("it is version {version}, which gate doesn't know"));
    }
    let mut out = vec![];
    for _ in 0..w.int()? {
        let slot = w.int()?;
        let color = w.take(3)?.try_into().expect("3 bytes");
        let material = w.int()?;
        let len = w.int()? as usize;
        let variant = String::from_utf8_lossy(w.take(len)?).into_owned();
        if let Some(slot) = u8::try_from(slot).ok().filter(|s| (2..64).contains(s)) {
            out.push(Slot { slot, color, material, variant });
        }
    }
    Ok(out)
}

/// [`read_slots`]' bytes.
pub fn write_slots(slots: &[Slot]) -> Vec<u8> {
    let mut out = vec![];
    let int = |out: &mut Vec<u8>, n: u32| out.extend(n.to_le_bytes());
    int(&mut out, 1);
    int(&mut out, slots.len() as u32);
    for s in slots {
        int(&mut out, u32::from(s.slot));
        out.extend(s.color);
        int(&mut out, s.material);
        int(&mut out, s.variant.len() as u32);
        out.extend(s.variant.as_bytes());
    }
    out
}

/// Reads a world folder's `terrain/slots.json`.
pub fn read_slots_json(text: &str) -> Result<Vec<Slot>, String> {
    #[derive(Deserialize)]
    struct File {
        slots: Vec<Entry>,
    }
    #[derive(Deserialize)]
    struct Entry {
        slot: u8,
        material: String,
        #[serde(default)]
        variant: String,
        color: [f32; 3],
    }
    let f: File = serde_json::from_str(text).map_err(|e| e.to_string())?;
    let materials = rbx_reflection_database::get().ok().and_then(|d| d.enums.get("Material"));
    f.slots
        .into_iter()
        .map(|e| {
            if !(2..64).contains(&e.slot) {
                return Err(format!("slot {} isn't 2 to 63", e.slot));
            }
            let material = materials.and_then(|m| m.items.get(e.material.as_str())).copied().unwrap_or(0);
            Ok(Slot { slot: e.slot, color: e.color.map(|c| (c.clamp(0.0, 1.0) * 255.0).round() as u8), material, variant: e.variant })
        })
        .collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use rbx_dom_weak::types::Variant;
    use std::io::Read;
    use std::path::PathBuf;

    /// Studio's own captures of one scripted box each (spike W8): the region and the `.vox` of
    /// the same voxels. `base`: ground, balls and a rock. `trap`: water in voxels all but full.
    /// `lake`: a hill, a road cut into it, a lake. `dense`: random, every level, slots 2-22, 40.
    pub const PAIRS: [(&str, &str); 4] = [
        ("12_2_10", "viewer/tests/fixtures/terrain/12_2_10.vox.gz"),
        ("13_2_10", "tests/fixtures/world/terrain/trap.vox.gz"),
        ("18_2_10", "viewer/tests/fixtures/terrain/18_2_10.vox.gz"),
        ("22_2_10", "tests/fixtures/world/terrain/dense.vox.gz"),
    ];

    fn repo() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
    }

    pub fn region_file(name: &str) -> Vec<u8> {
        std::fs::read(repo().join(format!("viewer/tests/fixtures/terrain/{name}.rbxm"))).unwrap()
    }

    pub fn region(name: &str) -> Vec<u8> {
        let dom = rbx_binary::from_reader(&region_file(name)[..]).unwrap();
        let r = dom.get_by_ref(dom.root().children()[0]).unwrap();
        match r.properties.get(&rbx_dom_weak::ustr("SmoothGrid")) {
            Some(Variant::BinaryString(b)) => { let b: &[u8] = b.as_ref(); b.to_vec() },
            v => panic!("{v:?}"),
        }
    }

    pub fn vox(file: &str) -> Vec<u8> {
        let mut b = vec![];
        flate2::read::GzDecoder::new(std::fs::File::open(repo().join(file)).unwrap()).read_to_end(&mut b).unwrap();
        b
    }

    /// A grid from what each voxel is: (slot, ground, water) at a voxel of the world.
    pub fn grid(chunks: impl IntoIterator<Item = [i32; 3]>, f: impl Fn([i32; 3]) -> (u8, u8, u8)) -> Grid {
        let chunks = chunks.into_iter().map(|p| {
            let mut v = [(); 3].map(|_| vec![0; VOXELS]);
            for (y, z, x) in (0..N).flat_map(|y| (0..N).flat_map(move |z| (0..N).map(move |x| (y, z, x)))) {
                let q = [x, y, z];
                let (s, g, w) = f(std::array::from_fn(|a| p[a] * N as i32 + q[a] as i32));
                let i = at(x, y, z);
                (v[0][i], v[1][i], v[2][i]) = (s, g, w);
            }
            (p, Chunk::new(&v[0], &v[1], &v[2]))
        });
        Grid { chunks: chunks.collect() }
    }

    #[test]
    fn terrain_reads_studios_regions_as_its_vox_says_and_writes_their_exact_bytes() {
        for (name, file) in PAIRS {
            let (blob, vox) = (region(name), vox(file));
            let g = decode(&blob).unwrap();
            assert_eq!(g.chunks.keys().collect::<Vec<_>>(), [&box_id(name).unwrap()], "{name}");
            assert_eq!(encode(&g), blob, "{name}: not Studio's bytes");
            let c = g.chunks.values().next().unwrap();
            assert_eq!(read_vox(&vox).unwrap(), *c, "{name}");
            // Bit for bit, against the floats Studio gave.
            let f = |o: usize| u32::from_le_bytes(vox[o..o + 4].try_into().unwrap());
            for (i, slot) in vox[..VOXELS].iter().enumerate() {
                let to = at(i % N, i / N % N, i / (N * N));
                let bits = |v: u8| (f32::from(v) / 255.0).to_bits();
                let got = (c.slot.get(to), bits(c.solid.get(to)), bits(c.liquid.get(to)));
                assert_eq!(got, (*slot, f(VOXELS + 4 * i), f(5 * VOXELS + 4 * i)), "{name}: voxel {i}");
            }
        }
    }

    /// Spike S11's box, which gate exported itself.
    #[test]
    fn terrain_writes_the_bytes_of_a_box_gate_exported() {
        let blob = region("30_0_30");
        assert_eq!(encode(&decode(&blob).unwrap()), blob);
    }

    #[test]
    fn terrain_even_chunks_are_small_and_air_is_left_out() {
        let g = grid([[-2, 0, 1], [0, 0, 0], [0, 3, 0], [1, -1, 5]], |[_, y, _]| match y {
            _ if y < 0 => (7, 255, 0),
            0..32 => (0, 0, 255),
            _ => (0, 0, 0),
        });
        assert!(g.chunks.values().all(Chunk::is_even));
        let b = encode(&g);
        // 12 bytes, and 128 runs of 256 voxels: a flag and a count each, as the levels are full.
        assert_eq!(b.len(), 2 + 3 * (12 + 2 * 128));
        let mut want = g.clone();
        want.chunks.remove(&[0, 3, 0]);
        assert_eq!(decode(&b).unwrap(), want);
        assert_eq!(decode(&[1, 5]).unwrap(), Grid::default());
        assert_eq!(decode(&[]).unwrap(), Grid::default());
    }

    #[test]
    fn terrain_damage_is_an_error_never_a_panic() {
        let blob = region("22_2_10");
        for end in (1..blob.len()).step_by(997) {
            assert!(end == 2 || decode(&blob[..end]).is_err(), "cut at {end}");
        }
        let small = region("12_2_10");
        for i in (0..small.len()).filter(|i| *i < 40 || i % 17 == 0) {
            for v in [0, 64, 128, 255] {
                let mut b = small.clone();
                b[i] = v;
                if let Ok(g) = decode(&b) {
                    assert!(g.chunks.len() <= small.len() / 12);
                }
            }
        }
        // A chunk twice, and one too far away.
        let even = |d: i32| [0u8, 0, 0, 0, 0, 0, 0, 0, 0].into_iter().chain([d as u8, 0, 0]).chain([130u8, 255].repeat(128)).collect::<Vec<_>>();
        let of = |chunks: &[Vec<u8>]| [&[1u8, 5][..], &chunks.concat()].concat();
        assert_eq!(decode(&of(&[even(1), even(1)])).unwrap().chunks.len(), 2);
        assert!(decode(&of(&[even(1), even(0)])).unwrap_err().contains("twice"));
        let mut far = even(0);
        far[0] = 0x7f;
        assert!(decode(&of(&[far])).unwrap_err().contains("far"));
        assert!(decode(&[2, 5, 0]).unwrap_err().contains("version 2"));
    }

    #[test]
    fn terrain_past_the_limit_is_refused_before_it_fills_memory() {
        // Chunks that aren't even, 271 bytes each.
        let mut one = vec![0u8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0];
        one.extend([130, 254, 3]);
        one.extend([130, 255].repeat(127));
        let b = [&[1u8, 5][..], &one.repeat(41)].concat();
        assert_eq!(decode_within(&b, 41).unwrap().chunks.len(), 41);
        assert_eq!(decode_within(&b, 40).unwrap_err(), TOO_MUCH.to_string());
    }

    #[test]
    fn terrain_vox_refuses_what_studio_never_wrote() {
        let good = vox(PAIRS[0].1);
        assert!(read_vox(&good[1..]).unwrap_err().contains("294912 bytes"));
        let with = |at: usize, bytes: &[u8]| {
            let mut b = good.clone();
            b[at..at + bytes.len()].copy_from_slice(bytes);
            read_vox(&b)
        };
        assert!(with(5, &[64]).unwrap_err().contains("slot 64"));
        assert!(with(VOXELS, &f32::NAN.to_le_bytes()).is_err());
        assert!(with(5 * VOXELS, &1.5f32.to_le_bytes()).is_err());
        for (s, id) in [("0_0_0", Some([0, 0, 0])), ("-1_2_1023", Some([-1, 2, 1023])), ("0_0", None), ("0_0_0_0", None), ("1024_0_0", None), ("a_0_0", None), ("", None), ("-2147483648_0_0", None)] {
            assert_eq!(box_id(s), id, "{s}");
        }
    }

    #[test]
    fn terrain_slots_from_a_place_a_world_folder_and_the_defaults() {
        let none = Colors::STUDIO;
        assert_eq!((none.0[1], none.0[2], none.0[22], none.0[23]), (None, Some([111, 126, 62]), Some([143, 144, 135]), None));
        // MaterialColors names the same slots.
        use rbx_dom_weak::types::{Color3uint8, MaterialColors, TerrainMaterials};
        let mut m = MaterialColors::new();
        for (slot, name) in [(2, TerrainMaterials::Grass), (8, TerrainMaterials::Rock), (22, TerrainMaterials::Pavement)] {
            m.set_color(name, Color3uint8::new(1, 2, slot));
            assert_eq!(Colors::of_materials(&m).0[usize::from(slot)], Some([1, 2, slot]));
        }
        let json = r#"{"slots": [{"slot":2,"material":"Grass","variant":"","color":[1,0,0.5]}, {"slot":40,"material":"Slate","variant":"Red","color":[0.2,0.4,0.6]}]}"#;
        let slots = read_slots_json(json).unwrap();
        assert_eq!(slots[1], Slot { slot: 40, color: [51, 102, 153], material: 800, variant: "Red".into() });
        assert_eq!(read_slots(&write_slots(&slots)).unwrap(), slots);
        let c = none.with(&slots);
        assert_eq!((c.0[2], c.0[3], c.0[40]), (Some([255, 0, 128]), none.0[3], Some([51, 102, 153])));
        let of = |c: &Colors, slot: usize| materials::name(c.patterns()[slot]);
        assert_eq!((of(&c, 2), of(&c, 22), of(&c, 40), of(&c, 41)), ("Grass", "Pavement", "Slate", "Plastic"));
        assert!(read_slots_json(r#"{"slots": [{"slot":64,"material":"Grass","color":[1,1,1]}]}"#).is_err());
        // Damage: every cut, and lengths far past the end.
        let b = write_slots(&slots);
        for end in 0..b.len() {
            assert!(read_slots(&b[..end]).is_err(), "{end}");
        }
        for i in 0..b.len() {
            let mut b = b.clone();
            b[i] = 255;
            let _ = read_slots(&b);
        }
    }
}

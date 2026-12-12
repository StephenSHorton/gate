//! Terrain boxes in git (design `docs/design/world.md` section 6, build step W7): the files
//! and the voxels, pure. `terrain_cli` moves them in copies, `terrain_land` into the shared place.
//!
//! Terrain is one instance holding a voxel grid, so it lives in git as **boxes**: 128-stud cubes
//! on the 4-stud voxel grid, 32 x 32 x 32 voxels each. A box's id is its corner in box units,
//! `<x>_<y>_<z>` (negative allowed: `-1_0_2`), so box `1_0_-2` covers studs x 128..256,
//! y 0..128, z -256..-128 and voxels x 32..63, y 0..31, z -64..-33.
//!
//! ```text
//! world/terrain/
//!   terrain.json          {"ranges": ["0_0_0..1_0_1", ...]}: the boxes this repo owns
//!                         (declared by `gate world add terrain:<range>`, so a box with no file yet
//!                         is still declared)
//!   slots.json            {"slots": [{slot, material, variant, color}]}: the material slots 2-63
//!                         that aren't empty, as `Terrain:GetMaterialSlot` gives them (colour per
//!                         slot: `Terrain.MaterialColors` isn't scriptable)
//!   <x>_<y>_<z>.rbxm      the box as a `TerrainRegion` (`CopyRegion`), Studio's bytes kept exactly
//!   <x>_<y>_<z>.vox       the box's voxel channels, packed ([`Vox`]): what gate compares
//! ```
//!
//! **The `.vox` layout** (fixed; the plugin packs it, Rust reads it, the fake plugin in
//! `tests/world.rs` and the stand-in in `tests/plugin/prelude.luau` agree with it):
//! 294,912 bytes, three planes one after another, no header:
//! 1. `SolidMaterialIndex`: 32,768 bytes, one `u8` per voxel (0 air, 1 water, 2-63 the slots);
//! 2. `SolidOccupancy`: 32,768 `f32` little-endian;
//! 3. `LiquidOccupancy`: 32,768 `f32` little-endian.
//!
//! Voxel `(x, y, z)` inside the box (each 0..31, along the world's X, Y, Z) is entry
//! `x + 32*y + 1024*z` of each plane: x fastest, then y, then z. `ReadVoxelChannels` answers
//! `[x][y][z]` arrays (1-based in Luau), which the plugin walks into that order.
//!
//! Rust never writes the `.rbxm` or the `.vox` into a place: the plugin pastes Studio's region
//! bytes (`PasteRegion(region, corner, true)`) and reads the channels back, and gate compares the
//! read-back `.vox` with the file byte for byte.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Voxels along a box edge.
pub const CELLS: usize = 32;
/// Voxels in a box.
pub const VOXELS: usize = CELLS * CELLS * CELLS;
/// A `.vox` file's length: 1 + 4 + 4 bytes per voxel.
pub const VOX_LEN: usize = VOXELS * 9;
/// Studs along a voxel edge and a box edge.
pub const VOXEL_STUDS: i64 = 4;
pub const BOX_STUDS: i64 = 128;
/// The largest |box coordinate|: a box's last voxel must fit a `Vector3int16` (1023*32+31 = 32767).
pub const BOX_LIMIT: i32 = 1023;
/// At most this many boxes declared in one world: every box is a 295 KB `.vox` read whole on
/// every pull, push and status.
pub const MAX_BOXES: usize = 1024;
/// At most this many boxes in one world job (the plugin yields between boxes; serve holds every
/// upload of a job in memory).
pub const BOXES_PER_JOB: usize = 32;
/// The selector prefix on the command line.
pub const PREFIX: &str = "terrain";

/// One box, by its corner in box units.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BoxId {
    pub x: i32,
    pub y: i32,
    pub z: i32,
}

impl BoxId {
    /// `x_y_z`.
    pub fn parse(s: &str) -> Result<BoxId, String> {
        let bad = || format!("{s:?} isn't a terrain box: give its corner in box units (128 studs), x_y_z, e.g. 0_0_0 or -1_0_2");
        let parts: Vec<&str> = s.split('_').collect();
        if parts.len() != 3 {
            return Err(bad());
        }
        let mut v = [0i32; 3];
        for (k, p) in parts.iter().enumerate() {
            v[k] = p.parse::<i32>().map_err(|_| bad())?;
            if v[k].abs() > BOX_LIMIT {
                return Err(format!("box {s}: a coordinate is past {BOX_LIMIT} boxes from the origin, where terrain ends (Vector3int16 voxels)"));
            }
        }
        Ok(BoxId { x: v[0], y: v[1], z: v[2] })
    }

    /// `x_y_z`: the box's file name without extension.
    pub fn name(&self) -> String {
        format!("{}_{}_{}", self.x, self.y, self.z)
    }

    /// The box's first voxel (what `PasteRegion` takes as its corner).
    pub fn corner(&self) -> [i32; 3] {
        [self.x * CELLS as i32, self.y * CELLS as i32, self.z * CELLS as i32]
    }

    /// The box's lowest corner in studs.
    pub fn min_studs(&self) -> [i64; 3] {
        [self.x as i64 * BOX_STUDS, self.y as i64 * BOX_STUDS, self.z as i64 * BOX_STUDS]
    }

    /// What a world job carries for the box.
    pub fn spec(&self) -> Value {
        json!({"id": self.name(), "corner": self.corner()})
    }
}

/// A box range, both ends inclusive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Range {
    pub min: BoxId,
    pub max: BoxId,
}

impl Range {
    /// `x0_y0_z0..x1_y1_z1` (either corner first), or one box `x_y_z`.
    pub fn parse(s: &str) -> Result<Range, String> {
        let (a, b) = match s.split_once("..") {
            Some((a, b)) => (BoxId::parse(a)?, BoxId::parse(b)?),
            None => {
                let a = BoxId::parse(s)?;
                (a, a)
            }
        };
        let r = Range { min: BoxId { x: a.x.min(b.x), y: a.y.min(b.y), z: a.z.min(b.z) }, max: BoxId { x: a.x.max(b.x), y: a.y.max(b.y), z: a.z.max(b.z) } };
        if r.count() > MAX_BOXES {
            return Err(format!("terrain:{s} is {} boxes; at most {MAX_BOXES} can be declared (each is a 295 KB .vox read on every pull and push): declare a smaller range", r.count()));
        }
        Ok(r)
    }

    pub fn count(&self) -> usize {
        let n = |a: i32, b: i32| (b as i64 - a as i64 + 1) as usize;
        n(self.min.x, self.max.x) * n(self.min.y, self.max.y) * n(self.min.z, self.max.z)
    }

    /// Every box, x fastest, then y, then z.
    pub fn boxes(&self) -> Vec<BoxId> {
        let mut out = Vec::with_capacity(self.count());
        for z in self.min.z..=self.max.z {
            for y in self.min.y..=self.max.y {
                for x in self.min.x..=self.max.x {
                    out.push(BoxId { x, y, z });
                }
            }
        }
        out
    }

    /// The studs it spans: its lowest corner, and its highest (where the next box begins).
    pub fn studs(&self) -> ([i64; 3], [i64; 3]) {
        (self.min.min_studs(), self.max.min_studs().map(|v| v + BOX_STUDS))
    }

    /// [`studs`](Range::studs) in words.
    pub fn studs_words(&self) -> String {
        let (lo, hi) = self.studs();
        format!("x {}..{}, y {}..{}, z {}..{}", lo[0], hi[0], lo[1], hi[1], lo[2], hi[2])
    }

    pub fn contains(&self, b: BoxId) -> bool {
        (self.min.x..=self.max.x).contains(&b.x) && (self.min.y..=self.max.y).contains(&b.y) && (self.min.z..=self.max.z).contains(&b.z)
    }

    pub fn overlaps(&self, o: &Range) -> bool {
        self.min.x <= o.max.x && o.min.x <= self.max.x && self.min.y <= o.max.y && o.min.y <= self.max.y && self.min.z <= o.max.z && o.min.z <= self.max.z
    }

    /// `min..max`, or the one box.
    pub fn text(&self) -> String {
        if self.min == self.max {
            self.min.name()
        } else {
            format!("{}..{}", self.min.name(), self.max.name())
        }
    }
}

/// A command-line selector: `terrain` (every declared box) or `terrain:<range>`. `None` when `s`
/// isn't about terrain (a unit id).
pub fn selector(s: &str) -> Option<Result<Option<Range>, String>> {
    if s == PREFIX {
        return Some(Ok(None));
    }
    let rest = s.strip_prefix("terrain:")?;
    Some(Range::parse(rest).map(Some))
}

/// `world/terrain/terrain.json`.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Decl {
    #[serde(default)]
    pub ranges: Vec<String>,
}

impl Decl {
    /// Parses and checks the declaration: ranges that read, don't overlap and stay under
    /// [`MAX_BOXES`] together.
    pub fn parse(text: &str, label: &str) -> Result<Decl, String> {
        let d: Decl = serde_json::from_str(text).map_err(|e| format!("{label} isn't a terrain declaration ({e}): it holds {{\"ranges\": [\"x0_y0_z0..x1_y1_z1\", ...]}}; fix it by hand or take it from main"))?;
        let ranges = d.parsed().map_err(|e| format!("{label}: {e}"))?;
        for (i, a) in ranges.iter().enumerate() {
            if let Some(b) = ranges[..i].iter().find(|b| b.overlaps(a)) {
                return Err(format!("{label}: terrain ranges {} and {} overlap; keep one (a box is declared once)", b.text(), a.text()));
            }
        }
        let n: usize = ranges.iter().map(Range::count).sum();
        if n > MAX_BOXES {
            return Err(format!("{label} declares {n} terrain boxes; at most {MAX_BOXES}: drop a range"));
        }
        Ok(d)
    }

    pub fn parsed(&self) -> Result<Vec<Range>, String> {
        self.ranges.iter().map(|r| Range::parse(r)).collect()
    }

    /// Every declared box, sorted.
    pub fn boxes(&self) -> Vec<BoxId> {
        let mut out: Vec<BoxId> = self.parsed().unwrap_or_default().iter().flat_map(Range::boxes).collect();
        out.sort();
        out.dedup();
        out
    }

    /// Adds `r`: `Ok(false)` when exactly that range is declared already; an error (refusal)
    /// when it overlaps another one or makes too many boxes.
    pub fn add(&mut self, r: Range) -> Result<bool, String> {
        let have = self.parsed()?;
        if have.contains(&r) {
            return Ok(false);
        }
        if let Some(o) = have.iter().find(|o| o.overlaps(&r)) {
            return Err(format!(
                "terrain:{} overlaps the declared range terrain:{}: a box is declared once. Pull a part of it with gate world pull terrain:<range>, or declare only the boxes outside it",
                r.text(),
                o.text()
            ));
        }
        let n: usize = have.iter().map(Range::count).sum::<usize>() + r.count();
        if n > MAX_BOXES {
            return Err(format!("declaring terrain:{} would make {n} terrain boxes; at most {MAX_BOXES} (each is a 295 KB .vox read on every pull and push)", r.text()));
        }
        self.ranges.push(r.text());
        Ok(true)
    }

    pub fn text(&self) -> String {
        let lines: Vec<String> = self.ranges.iter().map(|r| format!("    {}", serde_json::to_string(r).unwrap())).collect();
        if lines.is_empty() {
            return "{\n  \"ranges\": []\n}\n".into();
        }
        format!("{{\n  \"ranges\": [\n{}\n  ]\n}}\n", lines.join(",\n"))
    }
}

/// The terrain folder of a world (`world/terrain`).
#[derive(Clone, Debug)]
pub struct Files {
    pub dir: PathBuf,
}

impl Files {
    pub fn of(world_dir: &Path) -> Files {
        Files { dir: world_dir.join("terrain") }
    }

    pub fn decl_file(&self) -> PathBuf {
        self.dir.join("terrain.json")
    }

    pub fn slots_file(&self) -> PathBuf {
        self.dir.join("slots.json")
    }

    pub fn vox_file(&self, b: BoxId) -> PathBuf {
        self.dir.join(format!("{}.vox", b.name()))
    }

    pub fn rbxm_file(&self, b: BoxId) -> PathBuf {
        self.dir.join(format!("{}.rbxm", b.name()))
    }

    /// The declaration; none yet is empty.
    pub fn load_decl(&self) -> Result<Decl, String> {
        let f = self.decl_file();
        match std::fs::read_to_string(&f) {
            Ok(t) => Decl::parse(&t, &f.display().to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Decl::default()),
            Err(e) => Err(format!("read {}: {e}", f.display())),
        }
    }

    pub fn save_decl(&self, d: &Decl) -> Result<(), String> {
        write_if_changed(&self.decl_file(), d.text().as_bytes())
    }

    /// `slots.json`, `None` when there is none yet.
    pub fn load_slots(&self) -> Result<Option<Vec<Slot>>, String> {
        let f = self.slots_file();
        match std::fs::read_to_string(&f) {
            Ok(t) => parse_slots(&t).map(Some).map_err(|e| format!("{}: {e}", f.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("read {}: {e}", f.display())),
        }
    }

    /// A box's `.vox` bytes, `None` when there is no file.
    pub fn read_vox(&self, b: BoxId) -> Result<Option<Vec<u8>>, String> {
        read_opt(&self.vox_file(b))
    }

    pub fn read_rbxm(&self, b: BoxId) -> Result<Option<Vec<u8>>, String> {
        read_opt(&self.rbxm_file(b))
    }

    /// The slots (2-63) the `.vox` files of `boxes` use, each with the first box that does.
    /// Boxes without a readable file are skipped.
    pub fn slots_used(&self, boxes: &[BoxId]) -> BTreeMap<u8, BoxId> {
        let mut out = BTreeMap::new();
        for b in boxes {
            if let Some(v) = self.read_vox(*b).ok().flatten().and_then(|v| Vox::decode(&v).ok()) {
                for n in v.slots_used() {
                    out.entry(n).or_insert(*b);
                }
            }
        }
        out
    }
}

fn read_opt(f: &Path) -> Result<Option<Vec<u8>>, String> {
    match std::fs::read(f) {
        Ok(b) => Ok(Some(b)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("read {}: {e}", f.display())),
    }
}

/// Writes `bytes` to `f` unless it already holds them (so an unchanged file keeps its time).
pub fn write_if_changed(f: &Path, bytes: &[u8]) -> Result<(), String> {
    if std::fs::read(f).ok().as_deref() == Some(bytes) {
        return Ok(());
    }
    if let Some(p) = f.parent() {
        std::fs::create_dir_all(p).map_err(|e| format!("create {}: {e}", p.display()))?;
    }
    std::fs::write(f, bytes).map_err(|e| format!("write {}: {e}", f.display()))
}

/// The plugin's fingerprint of a buffer (FNV-1a 32 over the bytes, then the length), the same
/// function as `fingerprint` in `plugin/Gate.server.luau`. The copy's stamps hold it. It guards
/// writes (compare-and-swap), tells edits in the copy apart, and saves uploads: a read or pull
/// sends the file's as `have`, and the plugin uploads a `.vox` only when its own differs.
pub fn fp(b: &[u8]) -> String {
    let mut h: u32 = 2166136261;
    for &x in b {
        h ^= x as u32;
        h = h.wrapping_mul(16777619);
    }
    format!("{h:08x}-{}", b.len())
}

/// A box's voxel channels.
#[derive(Clone, Debug, PartialEq)]
pub struct Vox {
    pub material: Vec<u8>,
    pub solid: Vec<f32>,
    pub liquid: Vec<f32>,
}

/// Entry of voxel `(x, y, z)` inside a box.
pub fn index(x: usize, y: usize, z: usize) -> usize {
    x + CELLS * y + CELLS * CELLS * z
}

impl Vox {
    pub fn air() -> Vox {
        Vox { material: vec![0; VOXELS], solid: vec![0.0; VOXELS], liquid: vec![0.0; VOXELS] }
    }

    pub fn decode(b: &[u8]) -> Result<Vox, String> {
        if b.len() != VOX_LEN {
            return Err(format!("a .vox is {VOX_LEN} bytes (32^3 voxels x 9), this is {}: pull the box again (gate world pull terrain:<box>) or take the file from main", b.len()));
        }
        let f = |at: usize| f32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]);
        let solid: Vec<f32> = (0..VOXELS).map(|i| f(VOXELS + 4 * i)).collect();
        let liquid: Vec<f32> = (0..VOXELS).map(|i| f(5 * VOXELS + 4 * i)).collect();
        // Studio wraps an occupancy outside 0..1 instead of clamping it (W8 spike): a file holding
        // one wasn't read from Studio, and no write of it would read back as it says
        for (what, plane) in [("solid", &solid), ("liquid", &liquid)] {
            if let Some(i) = plane.iter().position(|v| !(0.0..=1.0).contains(v)) {
                let (x, y, z) = (i % CELLS, i / CELLS % CELLS, i / (CELLS * CELLS));
                return Err(format!(
                    "voxel ({x}, {y}, {z}) holds {what} occupancy {}, outside 0..1 (Studio would wrap it), so this .vox wasn't read from Studio: pull the box again (gate world pull terrain:<box>) or take the file from main",
                    plane[i]
                ));
            }
        }
        Ok(Vox { material: b[..VOXELS].to_vec(), solid, liquid })
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(VOX_LEN);
        out.extend_from_slice(&self.material);
        for v in &self.solid {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for v in &self.liquid {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out
    }

    pub fn is_solid(&self, i: usize) -> bool {
        self.solid[i] > 0.0 && self.material[i] != 0
    }

    pub fn is_water(&self, i: usize) -> bool {
        self.liquid[i] > 0.0
    }

    /// Solid voxels, water voxels, and solid voxels per material index.
    pub fn stats(&self) -> Stats {
        self.stats_in(0..VOXELS)
    }

    fn stats_in(&self, it: impl Iterator<Item = usize>) -> Stats {
        let mut s = Stats::default();
        for i in it {
            if self.is_solid(i) {
                s.solid += 1;
                *s.materials.entry(self.material[i]).or_default() += 1;
                if self.solid[i] < 1.0 {
                    s.partial += 1;
                }
            }
            if self.is_water(i) {
                s.water += 1;
            }
        }
        s
    }

    /// The slot indices (2-63) the box's solid voxels use.
    pub fn slots_used(&self) -> Vec<u8> {
        self.stats().materials.keys().copied().filter(|m| *m >= 2).collect()
    }

    /// Voxels that differ from `other` (any channel, bit for bit), and their bounds inside the box.
    pub fn diff(&self, other: &Vox) -> VoxDiff {
        let mut d = VoxDiff::default();
        for z in 0..CELLS {
            for y in 0..CELLS {
                for x in 0..CELLS {
                    let i = index(x, y, z);
                    if self.material[i] != other.material[i] || self.solid[i].to_bits() != other.solid[i].to_bits() || self.liquid[i].to_bits() != other.liquid[i].to_bits() {
                        d.changed += 1;
                        let (lo, hi) = d.bounds.get_or_insert(([x, y, z], [x, y, z]));
                        for (k, v) in [x, y, z].into_iter().enumerate() {
                            lo[k] = lo[k].min(v);
                            hi[k] = hi[k].max(v);
                        }
                    }
                }
            }
        }
        d
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub solid: usize,
    pub water: usize,
    /// Solid voxels not wholly filled.
    pub partial: usize,
    pub materials: BTreeMap<u8, usize>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VoxDiff {
    pub changed: usize,
    /// First and last voxel (inclusive) inside the box.
    pub bounds: Option<([usize; 3], [usize; 3])>,
}

impl VoxDiff {
    /// The changed voxels' bounds in world studs (`box` placed): `(lo, hi)` corners.
    pub fn studs(&self, b: BoxId) -> Option<([i64; 3], [i64; 3])> {
        let (lo, hi) = self.bounds?;
        let m = b.min_studs();
        Some((
            [m[0] + lo[0] as i64 * VOXEL_STUDS, m[1] + lo[1] as i64 * VOXEL_STUDS, m[2] + lo[2] as i64 * VOXEL_STUDS],
            [m[0] + (hi[0] as i64 + 1) * VOXEL_STUDS, m[1] + (hi[1] as i64 + 1) * VOXEL_STUDS, m[2] + (hi[2] as i64 + 1) * VOXEL_STUDS],
        ))
    }
}

/// One material slot (2-63) as `GetMaterialSlot` gives it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Slot {
    pub slot: u8,
    /// The `Enum.Material` name (`Grass`).
    pub material: String,
    /// The `MaterialVariant` name; "" for none.
    #[serde(default)]
    pub variant: String,
    /// `Color3` components, 0-1.
    pub color: [f64; 3],
}

impl Slot {
    /// Same material, variant and colour (colours within 1e-6: Studio keeps them as float32).
    pub fn same(&self, o: &Slot) -> bool {
        self.slot == o.slot && self.material == o.material && self.variant == o.variant && self.color.iter().zip(o.color.iter()).all(|(a, b)| (a - b).abs() <= 1e-6)
    }

    /// The slot's name in words: the variant, else the material.
    pub fn label(&self) -> String {
        if self.variant.is_empty() {
            self.material.clone()
        } else {
            format!("{} ({})", self.variant, self.material)
        }
    }

    pub fn words(&self) -> String {
        let c = self.color.map(|v| (v * 255.0).round() as i64);
        format!("{} RGB({}, {}, {})", self.label(), c[0], c[1], c[2])
    }
}

/// Parses `slots.json` (or a list the plugin sent: a bare array works too). Checks slot numbers.
pub fn parse_slots(text: &str) -> Result<Vec<Slot>, String> {
    let v: Value = serde_json::from_str(text).map_err(|e| format!("isn't JSON ({e}); fix it by hand (merge markers: keep the slots of both sides) or take it from main, or have gate world pull terrain rewrite it from the copy's slot table"))?;
    slots_of(if v.is_array() { &v } else { &v["slots"] })
}

/// A slot list from JSON (an array of slots).
pub fn slots_of(v: &Value) -> Result<Vec<Slot>, String> {
    let list: Vec<Slot> = serde_json::from_value(if v.is_null() { json!([]) } else { v.clone() }).map_err(|e| format!("isn't a list of material slots ({e})"))?;
    let mut seen = std::collections::HashSet::new();
    for s in &list {
        if !(2..=63).contains(&s.slot) {
            return Err(format!("slot {} isn't 2-63 (0 is air and 1 water, never set by gate)", s.slot));
        }
        if !seen.insert(s.slot) {
            return Err(format!("slot {} is listed twice", s.slot));
        }
    }
    let mut list = list;
    list.sort_by_key(|s| s.slot);
    Ok(list)
}

/// `slots.json`'s text: sorted, one slot per line.
pub fn slots_text(slots: &[Slot]) -> String {
    let mut list = slots.to_vec();
    list.sort_by_key(|s| s.slot);
    let lines: Vec<String> = list.iter().map(|s| format!("    {}", serde_json::to_string(s).unwrap())).collect();
    if lines.is_empty() {
        return "{\n  \"slots\": []\n}\n".into();
    }
    format!("{{\n  \"slots\": [\n{}\n  ]\n}}\n", lines.join(",\n"))
}

pub fn slot_in(list: &[Slot], n: u8) -> Option<&Slot> {
    list.iter().find(|s| s.slot == n)
}

/// Two slot tables, per slot in words (`a` before, `b` after).
pub fn slot_changes(a: &[Slot], b: &[Slot]) -> Vec<String> {
    let mut out = vec![];
    for n in 2..=63u8 {
        match (slot_in(a, n), slot_in(b, n)) {
            (Some(x), Some(y)) if !x.same(y) => out.push(format!("slot {n}: {} -> {}", x.words(), y.words())),
            (None, Some(y)) => out.push(format!("slot {n}: empty -> {}", y.words())),
            (Some(x), None) => out.push(format!("slot {n}: {} -> empty", x.words())),
            _ => {}
        }
    }
    out
}

/// Slot `n` is the same in both tables (empty in both counts).
pub fn slot_agrees(a: Option<&Slot>, b: Option<&Slot>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a.same(b),
        (None, None) => true,
        _ => false,
    }
}

/// A slot in words, `empty` for none.
pub fn slot_words(s: Option<&Slot>) -> String {
    s.map_or("empty".into(), Slot::words)
}

/// What a pull makes of `slots.json`: the table is place-wide, so it is merged per slot and a
/// pull of one box never undoes a slot that came from `main`.
#[derive(Clone, Debug, Default)]
pub struct SlotMerge {
    /// The new `slots.json`.
    pub table: Vec<Slot>,
    /// Slots where the file's value stays although the copy holds another: the file is ahead
    /// of the copy, or (no stamp) nothing tells which side changed.
    pub kept: Vec<u8>,
    /// Slots both the file and the copy changed since the last pull or push, to different values.
    pub conflicts: Vec<u8>,
}

/// Merges the copy's table `live` into `file`; `stamp` is the table as the last pull or push
/// left it in the copy. Per slot: the copy's value when only the copy changed it, the file's
/// when only the file did, a conflict when both did. Without a stamp the copy's value is taken
/// only for slots the file doesn't have.
pub fn merge_slots(file: &[Slot], stamp: Option<&[Slot]>, live: &[Slot]) -> SlotMerge {
    let mut m = SlotMerge::default();
    for n in 2..=63u8 {
        let (f, l) = (slot_in(file, n), slot_in(live, n));
        let take = if slot_agrees(f, l) {
            f
        } else {
            match stamp {
                None if f.is_none() => l,
                Some(s) if slot_agrees(slot_in(s, n), l) => {
                    m.kept.push(n);
                    f
                }
                Some(s) if slot_agrees(slot_in(s, n), f) => l,
                Some(_) => {
                    m.conflicts.push(n);
                    f
                }
                None => {
                    m.kept.push(n);
                    f
                }
            }
        };
        m.table.extend(take.cloned());
    }
    m
}

/// A material index's name: air, water, else the slot's from `slots` (`slot N` when unknown).
pub fn material_name(slots: &[Slot], m: u8) -> String {
    match m {
        0 => "air".into(),
        1 => "water".into(),
        n => match slot_in(slots, n) {
            Some(s) => format!("slot {n} {}", s.label()),
            None => format!("slot {n}"),
        },
    }
}

/// What changed in a box, in words (`old` the file, `new` what the copy holds).
pub fn box_changes(b: BoxId, old: Option<&Vox>, new: &Vox, slots: &[Slot]) -> Vec<String> {
    let ns = new.stats();
    let Some(old) = old else {
        return vec![format!("new box: {} solid voxels, {} water{}", ns.solid, ns.water, materials_words(&ns, slots).map(|m| format!(" ({m})")).unwrap_or_default())];
    };
    let d = old.diff(new);
    if d.changed == 0 {
        return vec![];
    }
    let os = old.stats();
    let mut out = vec![];
    if let Some((lo, hi)) = d.studs(b) {
        out.push(format!("{} voxel(s) changed in studs ({}, {}, {}) to ({}, {}, {})", d.changed, lo[0], lo[1], lo[2], hi[0], hi[1], hi[2]));
    }
    if os.solid != ns.solid {
        out.push(format!("solid voxels {} -> {}", os.solid, ns.solid));
    }
    if os.water != ns.water {
        out.push(format!("water voxels {} -> {}", os.water, ns.water));
    }
    let keys: std::collections::BTreeSet<u8> = os.materials.keys().chain(ns.materials.keys()).copied().collect();
    for m in keys {
        let (a, c) = (os.materials.get(&m).copied().unwrap_or(0), ns.materials.get(&m).copied().unwrap_or(0));
        if a != c {
            out.push(format!("{}: {a} -> {c} voxels", material_name(slots, m)));
        }
    }
    out
}

fn materials_words(s: &Stats, slots: &[Slot]) -> Option<String> {
    if s.materials.is_empty() {
        return None;
    }
    Some(s.materials.iter().map(|(m, n)| format!("{} {n}", material_name(slots, *m))).collect::<Vec<_>>().join(", "))
}

/// The textconv dump of a `.vox`: totals, voxels per material, then one line per horizontal
/// layer (4 studs) that holds anything, with a short hash of that layer's bytes. Each line is
/// stable, so `git diff` shows which materials and layers a change touched. Slot names come
/// from `slots` (`slot N` without).
pub fn dump(v: &Vox, slots: &[Slot]) -> String {
    let s = v.stats();
    let mut t = format!("terrain box (.vox): {} solid voxels ({} partly filled), {} water voxels\n", s.solid, s.partial, s.water);
    for (m, n) in &s.materials {
        t.push_str(&format!("  {}: {n} voxels\n", material_name(slots, *m)));
    }
    let b = v.encode();
    for y in 0..CELLS {
        let layer: Vec<usize> = (0..CELLS).flat_map(|z| (0..CELLS).map(move |x| index(x, y, z))).collect();
        let ls = v.stats_in(layer.iter().copied());
        if ls.solid == 0 && ls.water == 0 {
            continue;
        }
        let mut bytes = Vec::with_capacity(layer.len() * 9);
        for &i in &layer {
            bytes.push(b[i]);
            bytes.extend_from_slice(&b[VOXELS + 4 * i..VOXELS + 4 * i + 4]);
            bytes.extend_from_slice(&b[5 * VOXELS + 4 * i..5 * VOXELS + 4 * i + 4]);
        }
        let h = &fp(&bytes)[..8];
        t.push_str(&format!("layer y {:>2} (studs +{}..+{}): {} solid, {} water [{}] #{h}\n", y, y as i64 * VOXEL_STUDS, (y as i64 + 1) * VOXEL_STUDS, ls.solid, ls.water, materials_words(&ls, slots).unwrap_or_default()));
    }
    t
}

/// The slot table a textconv names materials by: the `slots.json` of the one world under the
/// current folder (a `*.project.json` up to 3 folders down whose `gate.world` has one). git runs
/// textconv at the repo's top and hands it old versions as temporary files, so the file's own
/// path can't decide: both sides of a diff must use the same names, or every line differs. No
/// such world, or several: an empty table (`slot N`). Never fails.
pub fn slots_here(top: &Path) -> Vec<Slot> {
    fn walk(d: &Path, depth: usize, out: &mut std::collections::BTreeSet<PathBuf>) {
        let Ok(rd) = std::fs::read_dir(d) else { return };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            let p = e.path();
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                if depth > 0 && !name.starts_with('.') && name != "node_modules" && name != "target" {
                    walk(&p, depth - 1, out);
                }
            } else if name.ends_with(".project.json") {
                if let Ok(w) = super::files::World::find(&p) {
                    let f = Files::of(&w.dir).slots_file();
                    if f.is_file() {
                        out.insert(crate::server::canonical(&f).unwrap_or(f));
                    }
                }
            }
        }
    }
    let mut found = std::collections::BTreeSet::new();
    walk(top, 3, &mut found);
    match found.iter().collect::<Vec<_>>().as_slice() {
        [one] => std::fs::read_to_string(one).ok().and_then(|t| parse_slots(&t).ok()).unwrap_or_default(),
        _ => vec![],
    }
}

/// textconv for a `.vox` (told by its length, whatever the name: git hands old versions as
/// temporary files) as [`dump`]. `None`: not one (the caller dumps it as a unit, or says it
/// can't read it).
pub fn textconv(b: &[u8]) -> Option<String> {
    if b.len() != VOX_LEN || b.starts_with(b"<roblox") {
        return None;
    }
    Vox::decode(b).ok().map(|v| dump(&v, &slots_here(Path::new("."))))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A box unlike itself along every axis: a grass floor at y 0-1, a rock column at x 3 z 5,
    /// half-filled sand at (31, 2, 0), water over (0..4, 2, 30).
    pub fn sample() -> Vox {
        let mut v = Vox::air();
        for z in 0..CELLS {
            for x in 0..CELLS {
                for y in 0..2 {
                    let i = index(x, y, z);
                    v.material[i] = 2;
                    v.solid[i] = 1.0;
                }
            }
        }
        for y in 2..10 {
            let i = index(3, y, 5);
            v.material[i] = 7;
            v.solid[i] = 1.0;
        }
        let i = index(31, 2, 0);
        v.material[i] = 9;
        v.solid[i] = 0.5;
        for x in 0..4 {
            v.liquid[index(x, 2, 30)] = 1.0;
        }
        v
    }

    #[test]
    fn boxes_and_ranges_parse_and_count() {
        let b = BoxId::parse("1_0_-2").unwrap();
        assert_eq!((b.corner(), b.min_studs(), b.name()), ([32, 0, -64], [128, 0, -256], "1_0_-2".to_string()));
        assert!(BoxId::parse("1_0").is_err() && BoxId::parse("a_0_0").is_err() && BoxId::parse("1024_0_0").is_err());
        let r = Range::parse("1_0_1..0_0_0").unwrap();
        assert_eq!((r.min, r.max, r.count(), r.text()), (BoxId { x: 0, y: 0, z: 0 }, BoxId { x: 1, y: 0, z: 1 }, 4, "0_0_0..1_0_1".to_string()));
        assert_eq!(r.boxes().iter().map(BoxId::name).collect::<Vec<_>>(), ["0_0_0", "1_0_0", "0_0_1", "1_0_1"]);
        assert_eq!(Range::parse("2_2_2").unwrap().count(), 1);
        assert_eq!(Range::parse("47_0_47").unwrap().studs_words(), "x 6016..6144, y 0..128, z 6016..6144");
        assert_eq!(Range::parse("-1_0_-2..0_1_-2").unwrap().studs(), ([-128, 0, -256], [128, 256, -128]));
        assert!(Range::parse("0_0_0..20_20_20").unwrap_err().contains("at most"));
        assert!(matches!(selector("terrain"), Some(Ok(None))));
        assert!(matches!(selector("terrain:0_0_0"), Some(Ok(Some(_)))));
        assert!(matches!(selector("terrain:x"), Some(Err(_))));
        assert!(selector("harbor").is_none());
    }

    #[test]
    fn declaration_refuses_overlaps_and_keeps_a_repeat() {
        let mut d = Decl::default();
        assert_eq!(d.add(Range::parse("0_0_0..1_0_1").unwrap()), Ok(true));
        assert_eq!(d.add(Range::parse("1_0_1..0_0_0").unwrap()), Ok(false));
        assert!(d.add(Range::parse("1_0_1..2_0_2").unwrap()).unwrap_err().contains("overlaps the declared range terrain:0_0_0..1_0_1"));
        assert_eq!(d.add(Range::parse("2_0_0").unwrap()), Ok(true));
        let back = Decl::parse(&d.text(), "t").unwrap();
        assert_eq!(back, d);
        assert_eq!(back.boxes().len(), 5);
        assert!(Decl::parse(r#"{"ranges":["0_0_0..1_0_0","1_0_0"]}"#, "t").unwrap_err().contains("overlap"));
    }

    #[test]
    fn vox_round_trips_in_the_fixed_layout() {
        let v = sample();
        let b = v.encode();
        assert_eq!(b.len(), VOX_LEN);
        // planes: material bytes, then solid f32 LE, then liquid f32 LE; x fastest, then y, then z
        assert_eq!(b[index(3, 5, 5)], 7);
        assert_eq!(b[index(3, 5, 5) + 1], 0);
        assert_eq!(&b[VOXELS + 4 * index(31, 2, 0)..][..4], &0.5f32.to_le_bytes());
        assert_eq!(&b[5 * VOXELS + 4 * index(1, 2, 30)..][..4], &1.0f32.to_le_bytes());
        assert_eq!(index(1, 0, 0), 1);
        assert_eq!(index(0, 1, 0), 32);
        assert_eq!(index(0, 0, 1), 1024);
        assert_eq!(Vox::decode(&b).unwrap(), v);
        assert!(Vox::decode(&b[1..]).is_err());
        let s = v.stats();
        assert_eq!((s.solid, s.water, s.partial), (2 * 1024 + 8 + 1, 4, 1));
        assert_eq!(v.slots_used(), [2, 7, 9]);
    }

    /// The plugin's `fingerprint` gives these too (`tests/plugin/terrain.luau`).
    #[test]
    fn fingerprint_matches_the_plugins() {
        assert_eq!(fp(b""), "811c9dc5-0");
        assert_eq!(fp(b"abc"), "1a47e90b-3");
        assert_eq!(fp(&sample().encode()), SAMPLE_FP);
    }
    const SAMPLE_FP: &str = "220d93c3-294912";

    /// `tests/fixtures/world/terrain/sample.vox.gz` is [`sample`] packed (synthetic: see the
    /// README there).
    #[test]
    fn fixture_is_the_sample_packed() {
        use std::io::Read;
        let gz = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/world/terrain/sample.vox.gz")).unwrap();
        let mut b = vec![];
        flate2::read::GzDecoder::new(&gz[..]).read_to_end(&mut b).unwrap();
        assert_eq!(fp(&b), SAMPLE_FP);
        assert_eq!(Vox::decode(&b).unwrap(), sample());
    }

    fn studio_capture(name: &str) -> Vec<u8> {
        use std::io::Read;
        let gz = std::fs::read(format!("{}/tests/fixtures/world/terrain/{name}.vox.gz", env!("CARGO_MANIFEST_DIR"))).unwrap();
        let mut b = vec![];
        flate2::read::GzDecoder::new(&gz[..]).read_to_end(&mut b).unwrap();
        b
    }

    /// Real Studio captures (W8 spike) decode as they are: every occupancy level, mixed water,
    /// and `trap`'s solid 1.0 with liquid 1.0 (what Studio reads for solid 255/256 in water; a
    /// land compares fingerprints of what Studio reads after PasteRegion, which keeps both, so
    /// it is never normalised).
    #[test]
    fn studio_captures_decode_and_wrapped_occupancies_refuse() {
        let (dense, trap) = (studio_capture("dense"), studio_capture("trap"));
        let v = Vox::decode(&trap).unwrap();
        let i = index(3, 30, 3);
        assert_eq!((v.material[i], v.solid[i], v.liquid[i]), (8, 1.0, 1.0));
        assert_eq!(v.encode(), trap, "kept bit for bit");
        assert!(Vox::decode(&dense).unwrap().stats().water > 0);
        for (plane, bad) in [(1, 1.5f32), (1, -1.0), (5, 1.0001), (5, f32::NAN)] {
            let mut b = dense.clone();
            let at = plane * VOXELS + 4 * index(4, 5, 6);
            b[at..at + 4].copy_from_slice(&bad.to_le_bytes());
            let e = Vox::decode(&b).unwrap_err();
            assert!(e.contains("voxel (4, 5, 6) holds") && e.contains("outside 0..1") && e.contains("pull the box again"), "{bad}: {e}");
        }
    }

    #[test]
    fn changes_and_dump_read_in_words() {
        let a = sample();
        let mut b = a.clone();
        // a tunnel through the rock column, and a road
        for y in 2..5 {
            b.material[index(3, y, 5)] = 0;
            b.solid[index(3, y, 5)] = 0.0;
        }
        for x in 10..12 {
            b.material[index(x, 1, 20)] = 12;
        }
        let slots = vec![Slot { slot: 2, material: "Grass".into(), variant: String::new(), color: [0.2, 0.5, 0.1] }, Slot { slot: 12, material: "Asphalt".into(), variant: "Road".into(), color: [0.1, 0.1, 0.1] }];
        let bx = BoxId { x: 1, y: 0, z: 0 };
        let w = box_changes(bx, Some(&a), &b, &slots);
        assert_eq!(w[0], "5 voxel(s) changed in studs (140, 4, 20) to (176, 20, 84)", "{w:?}");
        assert!(w.contains(&"solid voxels 2057 -> 2054".to_string()), "{w:?}");
        assert!(w.contains(&"slot 2 Grass: 2048 -> 2046 voxels".to_string()) && w.contains(&"slot 12 Road (Asphalt): 0 -> 2 voxels".to_string()), "{w:?}");
        assert!(box_changes(bx, Some(&a), &a, &slots).is_empty());
        let d = dump(&b, &slots);
        assert!(d.starts_with("terrain box (.vox): 2054 solid voxels (1 partly filled), 4 water voxels\n"), "{d}");
        assert!(d.contains("  slot 12 Road (Asphalt): 2 voxels\n") && d.contains("  slot 7: 5 voxels\n"), "{d}");
        assert!(d.contains("layer y  1 (studs +4..+8): 1024 solid, 0 water [slot 2 Grass 1022, slot 12 Road (Asphalt) 2] #"), "{d}");
        // a layer the change didn't touch reads the same in both dumps
        let line = |s: &str, y: &str| s.lines().find(|l| l.starts_with(&format!("layer y {y} "))).unwrap().to_string();
        let da = dump(&a, &slots);
        assert_eq!(line(&da, " 0"), line(&d, " 0"));
        assert_ne!(line(&da, " 1"), line(&d, " 1"));
        assert_eq!(textconv(&b.encode()).unwrap().lines().next(), d.lines().next());
        assert!(textconv(b"<roblox!xx").is_none() && textconv(b"{}").is_none());
    }

    /// Names come from the one world under the folder, also when the project sits in a subfolder
    /// (so both sides of a diff get the same); with two worlds, none.
    #[test]
    fn slot_names_come_from_the_one_world_below() {
        let d = std::env::temp_dir().join(format!("gate-terrain-slots-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let world = |at: &str| {
            let p = d.join(at);
            std::fs::create_dir_all(p.join("world/terrain")).unwrap();
            std::fs::write(p.join("default.project.json"), r#"{"name":"g","gate":{"world":"world"},"tree":{}}"#).unwrap();
            let s = [Slot { slot: 5, material: "Mud".into(), variant: String::new(), color: [0.1, 0.1, 0.1] }];
            std::fs::write(p.join("world/terrain/slots.json"), slots_text(&s)).unwrap();
        };
        world("places/gym");
        assert_eq!(material_name(&slots_here(&d), 5), "slot 5 Mud");
        world("places/arena");
        assert_eq!(material_name(&slots_here(&d), 5), "slot 5");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The file moves only by what the copy changed since its stamp.
    #[test]
    fn slots_merge_per_slot() {
        let s = |slot: u8, m: &str| Slot { slot, material: m.into(), variant: String::new(), color: [0.5, 0.5, 0.5] };
        let names = |t: &[Slot]| t.iter().map(|s| format!("{}{}", s.slot, s.material)).collect::<Vec<_>>().join(" ");
        // main added 12, recoloured 3 and dropped 5; the copy added 9, changed 4 and emptied 6
        let stamp = [s(2, "Grass"), s(3, "Rock"), s(4, "Sand"), s(5, "Mud"), s(6, "Ice")];
        let file = [s(2, "Grass"), s(3, "Slate"), s(4, "Sand"), s(6, "Ice"), s(12, "Asphalt")];
        let live = [s(2, "Grass"), s(3, "Rock"), s(4, "Brick"), s(5, "Mud"), s(9, "Snow")];
        let m = merge_slots(&file, Some(&stamp), &live);
        assert_eq!((names(&m.table).as_str(), &m.kept[..], m.conflicts.len()), ("2Grass 3Slate 4Brick 9Snow 12Asphalt", &[3, 5, 12][..], 0));
        // both changed slot 3, differently (a conflict) or alike (nothing to do)
        let m = merge_slots(&[s(3, "Slate")], Some(&[s(3, "Rock")]), &[s(3, "Brick")]);
        assert_eq!((names(&m.table).as_str(), &m.conflicts[..]), ("3Slate", &[3][..]));
        assert!(merge_slots(&[s(3, "Slate")], Some(&[s(3, "Rock")]), &[s(3, "Slate")]).conflicts.is_empty());
        // no stamp: only slots the file lacks come from the copy
        let m = merge_slots(&[s(3, "Slate"), s(12, "Asphalt")], None, &[s(3, "Rock"), s(9, "Snow")]);
        assert_eq!((names(&m.table).as_str(), &m.kept[..], m.conflicts.len()), ("3Slate 9Snow 12Asphalt", &[3, 12][..], 0));
    }

    #[test]
    fn slots_parse_compare_and_print() {
        let t = slots_text(&[Slot { slot: 5, material: "Ground".into(), variant: "Mud".into(), color: [0.5, 0.25, 0.0] }, Slot { slot: 2, material: "Grass".into(), variant: String::new(), color: [0.2, 0.5, 0.1] }]);
        let back = parse_slots(&t).unwrap();
        assert_eq!(back.iter().map(|s| s.slot).collect::<Vec<_>>(), [2, 5]);
        assert_eq!(slots_text(&back), t);
        let mut other = back.clone();
        other[1].variant = String::new();
        other.remove(0);
        assert_eq!(slot_changes(&back, &other), ["slot 2: Grass RGB(51, 128, 26) -> empty", "slot 5: Mud (Ground) RGB(128, 64, 0) -> Ground RGB(128, 64, 0)"]);
        assert!(parse_slots(r#"{"slots":[{"slot":1,"material":"Water","color":[0,0,0]}]}"#).is_err());
        assert!(parse_slots(r#"[{"slot":3,"material":"Rock","color":[0,0,0]},{"slot":3,"material":"Rock","color":[0,0,0]}]"#).is_err());
    }
}

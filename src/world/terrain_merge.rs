//! The voxel three-way of a terrain box (W8; design `world.md` section 6), pure: base (the `.vox`
//! the last land delivered), ours (main's `.vox`) and live (what the shared place holds), each a
//! [`Vox`]. `terrain_land` plans with it; the plugin writes what it says.
//!
//! Per voxel, whole voxels (never channels: a mixed voxel can be a state Studio normalises away),
//! after [`norm`]:
//! - ours == base: live's stays (counted in `kept` when live changed it);
//! - live == base: ours' is written (the **write set**);
//! - ours == live: nothing to do (the same change on both sides);
//! - else a **conflict**.
//!
//! The write set goes to the plugin as **runs** ([`runs`]): 1 x 1 x k voxels along z, written with
//! `WriteVoxelChannels`, never the whole box (a whole-box write throws on one voxel of an empty
//! slot anywhere in it, and can drop water or round 255/256 in voxels nobody changed: W8 spike).
//! [`expected`] is the box the plugin must read back: live, with the write set's voxels as Studio
//! stores ours' (normalised).

use super::terrain::{BoxId, Vox, CELLS, VOXELS, VOXEL_STUDS};
use std::collections::BTreeSet;

/// One voxel as compared: material index and the occupancies' bits.
pub type Voxel = (u8, u32, u32);

/// A voxel as Studio stores it after a write (W8 spike): solid 1.0 with any liquid drops the
/// liquid (the engine's solid 255/256 reads as 1.0, and with water as (1.0, 1.0), which no write
/// can make again), and a voxel with no solid (index 0 or occupancy 0) is air with its water.
pub fn norm(m: u8, s: f32, l: f32) -> (u8, f32, f32) {
    if m == 0 || s == 0.0 {
        return (0, 0.0, l);
    }
    if s == 1.0 && l > 0.0 {
        return (m, 1.0, 0.0);
    }
    (m, s, l)
}

/// Voxel `i` of `v`, normalised, as bits.
pub fn voxel(v: &Vox, i: usize) -> Voxel {
    let (m, s, l) = norm(v.material[i], v.solid[i], v.liquid[i]);
    (m, s.to_bits(), l.to_bits())
}

/// Air with no water.
fn empty(x: Voxel) -> bool {
    x.0 == 0 && f32::from_bits(x.2) == 0.0
}

/// What the three-way found in one box.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Merge {
    /// Voxels ours changed and live didn't, ascending.
    pub write: Vec<usize>,
    /// Voxels live changed and ours didn't, ascending: the people's paint the merge keeps.
    pub kept: Vec<usize>,
    /// Voxels both changed, to different values, ascending.
    pub conflicts: Vec<usize>,
    /// Of `conflicts`, those where ours is empty and live changed only the material (painted
    /// over a cut): the usual refusal is paint over a road's path.
    pub ours_empty_repainted: usize,
}

/// The three-way of one box.
pub fn three_way(base: &Vox, ours: &Vox, live: &Vox) -> Merge {
    let mut m = Merge::default();
    for i in 0..VOXELS {
        let (b, o, l) = (voxel(base, i), voxel(ours, i), voxel(live, i));
        if o == b {
            if l != b {
                m.kept.push(i);
            }
        } else if l == b {
            m.write.push(i);
        } else if o != l {
            m.conflicts.push(i);
            if empty(o) && l.1 == b.1 && l.2 == b.2 && l.0 != b.0 {
                m.ours_empty_repainted += 1;
            }
        }
    }
    m
}

/// The base when an earlier land set out to write `marked` (main's `.vox` then) and never said
/// whether it did: a voxel live holds as `marked` does is gate's own write, so that is its base;
/// every other voxel keeps `base`'s.
pub fn with_marked(base: &Vox, marked: &Vox, live: &Vox) -> Vox {
    let mut out = base.clone();
    for i in 0..VOXELS {
        if voxel(live, i) == voxel(marked, i) {
            (out.material[i], out.solid[i], out.liquid[i]) = (marked.material[i], marked.solid[i], marked.liquid[i]);
        }
    }
    out
}

/// Voxel `i`'s place in the box.
pub fn at(i: usize) -> [usize; 3] {
    [i % CELLS, i / CELLS % CELLS, i / (CELLS * CELLS)]
}

/// First and last voxel (inclusive) of `list` inside the box.
pub fn bounds(list: &[usize]) -> Option<([usize; 3], [usize; 3])> {
    let mut out: Option<([usize; 3], [usize; 3])> = None;
    for &i in list {
        let p = at(i);
        let (lo, hi) = out.get_or_insert((p, p));
        for k in 0..3 {
            lo[k] = lo[k].min(p[k]);
            hi[k] = hi[k].max(p[k]);
        }
    }
    out
}

/// `bounds` in world studs, box `b` placed.
pub fn studs(b: BoxId, bounds: ([usize; 3], [usize; 3])) -> ([i64; 3], [i64; 3]) {
    let (lo, hi) = bounds;
    let m = b.min_studs();
    let s = |k: usize, v: usize| m[k] + v as i64 * VOXEL_STUDS;
    ([s(0, lo[0]), s(1, lo[1]), s(2, lo[2])], [s(0, hi[0] + 1), s(1, hi[1] + 1), s(2, hi[2] + 1)])
}

/// The material indices (2-63, slots) the voxels `list` of `v` are painted with.
pub fn slots_in(v: &Vox, list: &[usize]) -> BTreeSet<u8> {
    list.iter().map(|&i| voxel(v, i).0).filter(|m| *m >= 2).collect()
}

/// Live with the voxels `write` as ours' (normalised): what the box must read back as.
pub fn expected(live: &Vox, ours: &Vox, write: &[usize]) -> Vox {
    let mut out = live.clone();
    for &i in write {
        (out.material[i], out.solid[i], out.liquid[i]) = norm(ours.material[i], ours.solid[i], ours.liquid[i]);
    }
    out
}

/// Bytes of one run's head: x, y, first z, voxel count.
const RUN_HEAD: usize = 4;
/// Bytes per voxel in a run: material index, solid f32 LE, liquid f32 LE.
const RUN_VOXEL: usize = 9;

/// The write set as the plugin takes it (`<box>.runs`): runs of voxels along z (same x and y,
/// consecutive z), each `[x u8, y u8, z u8, k u8]` (box-local voxels, k 1-32) and then k voxels
/// of `[material u8, solid f32 LE, liquid f32 LE]`, ours' values normalised. Runs go x, then y,
/// then z ascending. Empty for an empty write set.
pub fn runs(ours: &Vox, write: &[usize]) -> Vec<u8> {
    let mut order: Vec<usize> = write.to_vec();
    order.sort_by_key(|&i| (i % (CELLS * CELLS), i / (CELLS * CELLS)));
    let mut out = vec![];
    let mut k = 0;
    while k < order.len() {
        let [x, y, z] = at(order[k]);
        let mut n = 1;
        while k + n < order.len() && at(order[k + n]) == [x, y, z + n] {
            n += 1;
        }
        out.extend_from_slice(&[x as u8, y as u8, z as u8, n as u8]);
        for &i in &order[k..k + n] {
            let (m, s, l) = norm(ours.material[i], ours.solid[i], ours.liquid[i]);
            out.push(m);
            out.extend_from_slice(&s.to_le_bytes());
            out.extend_from_slice(&l.to_le_bytes());
        }
        k += n;
    }
    out
}

/// One run read back: its first voxel's index and its voxels (material, solid, liquid).
pub type Run = (usize, Vec<(u8, f32, f32)>);

/// A `<box>.runs` read back: per run its first voxel's index and its voxels.
pub fn decode_runs(b: &[u8]) -> Result<Vec<Run>, String> {
    let mut out = vec![];
    let mut at = 0;
    while at < b.len() {
        let head = b.get(at..at + RUN_HEAD).ok_or("a run's head is cut short")?;
        let (x, y, z, n) = (head[0] as usize, head[1] as usize, head[2] as usize, head[3] as usize);
        if x >= CELLS || y >= CELLS || n == 0 || z + n > CELLS {
            return Err(format!("a run at ({x}, {y}, {z}) of {n} voxels isn't inside the box"));
        }
        at += RUN_HEAD;
        let body = b.get(at..at + n * RUN_VOXEL).ok_or("a run's voxels are cut short")?;
        let f = |o: usize| f32::from_le_bytes([body[o], body[o + 1], body[o + 2], body[o + 3]]);
        let vs = (0..n).map(|k| (body[k * RUN_VOXEL], f(k * RUN_VOXEL + 1), f(k * RUN_VOXEL + 5))).collect();
        out.push((x + CELLS * y + CELLS * CELLS * z, vs));
        at += n * RUN_VOXEL;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::terrain::{fp, index};

    fn fixture(dir: &str, name: &str) -> Vox {
        use std::io::Read;
        let gz = std::fs::read(format!("{}/tests/fixtures/{dir}/{name}.vox.gz", env!("CARGO_MANIFEST_DIR"))).unwrap();
        let mut b = vec![];
        flate2::read::GzDecoder::new(&gz[..]).read_to_end(&mut b).unwrap();
        Vox::decode(&b).unwrap()
    }

    fn w8(name: &str) -> Vox {
        fixture("terrain-w8", name)
    }

    /// The W8 spike's road in the copy and grass painted live: the merge Studio read back.
    #[test]
    fn road_and_live_grass_merge_to_the_spikes_box() {
        let (base, ours, live) = (w8("base"), w8("ours"), w8("live"));
        let m = three_way(&base, &ours, &live);
        assert_eq!((m.write.len(), m.conflicts.len()), (786, 0));
        // results.md: 9,065 voxels live changed, none the same change as ours
        assert_eq!(m.kept.len(), 9065);
        let got = expected(&live, &ours, &m.write);
        assert_eq!(fp(&got.encode()), fp(&w8("merged").encode()), "the merged box, byte for byte");
        // the runs carry exactly the write set
        let r = decode_runs(&runs(&ours, &m.write)).unwrap();
        let mut back: Vec<usize> = r.iter().flat_map(|(i, vs)| (0..vs.len()).map(move |k| i + k * CELLS * CELLS)).collect();
        back.sort();
        assert_eq!(back, m.write);
        let mut again = live.clone();
        for (i, vs) in &r {
            for (k, v) in vs.iter().enumerate() {
                let j = i + k * CELLS * CELLS;
                (again.material[j], again.solid[j], again.liquid[j]) = *v;
            }
        }
        assert_eq!(again, got);
    }

    /// Grass painted over the road's whole path: most of ours conflicts, refused with bounds.
    #[test]
    fn paint_over_the_road_conflicts_with_bounds() {
        let (base, ours, live) = (w8("base"), w8("ours"), w8("live_overlap"));
        let m = three_way(&base, &ours, &live);
        assert_eq!((m.write.len(), m.conflicts.len()), (132, 654));
        assert_eq!(bounds(&m.conflicts), Some(([0, 4, 9], [27, 14, 25])));
        // results.md: in 324 of them ours is empty and live changed only the material
        assert_eq!(m.ours_empty_repainted, 324);
        let b = BoxId { x: 1, y: 0, z: -1 };
        assert_eq!(studs(b, bounds(&m.conflicts).unwrap()), ([128, 16, -92], [240, 60, -24]));
        assert!(!slots_in(&live, &m.conflicts).is_empty());
    }

    #[test]
    fn identical_change_on_both_sides_is_clean() {
        let (base, ours) = (w8("base"), w8("ours"));
        let m = three_way(&base, &ours, &ours);
        assert_eq!(m, Merge::default());
        // and a voxel both changed alike beside one only ours changed
        let mut o = base.clone();
        let mut l = base.clone();
        for v in [&mut o, &mut l] {
            let i = index(1, 2, 3);
            (v.material[i], v.solid[i]) = (5, 1.0);
        }
        let j = index(4, 5, 6);
        (o.material[j], o.solid[j]) = (6, 0.5);
        let m = three_way(&base, &o, &l);
        assert_eq!((m.write, m.conflicts.len(), m.kept.len()), (vec![j], 0, 0));
    }

    /// Solid 1.0 with water (Studio's solid 255/256 in water) is solid 1.0 without it: such a
    /// voxel in ours or live is no change, and ours' is written without the water.
    #[test]
    fn trap_voxel_counts_as_solid_without_water() {
        let base = w8("base");
        let trap = fixture("world/terrain", "trap");
        let i = index(3, 30, 3);
        assert_eq!((trap.material[i], trap.solid[i], trap.liquid[i]), (8, 1.0, 1.0));
        let mut dry = trap.clone();
        dry.liquid[i] = 0.0;
        assert_eq!(three_way(&trap, &dry, &trap), Merge::default());
        assert_eq!(three_way(&dry, &trap, &dry), Merge::default());
        // trap's voxel is ours' only change: written as solid 1.0 liquid 0, and live's own trap
        // voxel elsewhere stays as read
        let m = three_way(&base, &trap, &base);
        assert_eq!(m.write, vec![i]);
        let r = decode_runs(&runs(&trap, &m.write)).unwrap();
        assert_eq!(r, vec![(i, vec![(8, 1.0, 0.0)])]);
        let e = expected(&trap, &trap, &[]);
        assert_eq!((e.solid[i], e.liquid[i]), (1.0, 1.0));
        assert_eq!(norm(0, 0.4, 0.5), (0, 0.0, 0.5));
        assert_eq!(norm(3, 0.0, 0.0), (0, 0.0, 0.0));
    }

    /// A merge that never reported, then main takes its change back: the voxels gate wrote are
    /// gate's, so they go back too, and a person's paint since stays.
    #[test]
    fn marked_voxels_live_holds_are_gates_own() {
        let (base, ours, live) = (w8("base"), w8("ours"), w8("live"));
        let m = three_way(&base, &ours, &live);
        let mut now = expected(&live, &ours, &m.write);
        let p = index(30, 30, 30);
        (now.material[p], now.solid[p]) = (3, 1.0);
        // main back at base: against the stamp alone the road would look like live paint
        assert!(three_way(&base, &base, &now).write.is_empty());
        let b = with_marked(&base, &ours, &now);
        let back = three_way(&b, &base, &now);
        assert!(back.conflicts.is_empty() && m.write.iter().all(|i| back.write.contains(i)), "{} of {}", back.write.len(), m.write.len());
        assert!(back.kept.contains(&p));
    }

    #[test]
    fn runs_split_along_z_and_refuse_garbage() {
        let mut o = Vox::air();
        let list: Vec<usize> = [(0, 0, 0), (0, 0, 1), (0, 0, 2), (0, 0, 5), (31, 31, 31), (1, 0, 0)].iter().map(|&(x, y, z)| index(x, y, z)).collect();
        for &i in &list {
            (o.material[i], o.solid[i]) = (2, 1.0);
        }
        let mut sorted = list.clone();
        sorted.sort();
        let r = runs(&o, &sorted);
        let d = decode_runs(&r).unwrap();
        assert_eq!(d.iter().map(|(i, v)| (at(*i), v.len())).collect::<Vec<_>>(), [([0, 0, 0], 3), ([0, 0, 5], 1), ([1, 0, 0], 1), ([31, 31, 31], 1)]);
        assert_eq!(r.len(), 4 * 4 + 6 * 9);
        assert!(decode_runs(&r[..r.len() - 1]).is_err());
        assert!(decode_runs(&[0, 0, 31, 2]).is_err());
        assert!(runs(&o, &[]).is_empty());
    }
}

//! What each `Enum.Material` looks like (design section 4.4): gate's own patterns, worked out
//! for every pixel, not Studio's textures. Plastic and SmoothPlastic stay clean.
//!
//! One shader (`materials.wgsl`) draws them all from a row of numbers per material ([`Row`]): soft noise, fine
//! grain, thin lines, a second colour, a layout of bricks, tiles or stones, and how it shines.
//! Sizes are in studs. A pattern lies on each face of the part from that face's top left, as in
//! Studio (spike S11), so it never stretches; on terrain it lies in the world. Everything finer
//! than a pixel fades to its average, so nothing flickers from far away.
//!
//! The numbers are tuned against S11's pictures: how bright each material is next to
//! SmoothPlastic, which parts of it keep their own colour, how large its pattern is.

use std::sync::LazyLock;

/// One material. The shader's `Material` is the same, four numbers to a vector.
#[repr(C)]
#[derive(Debug, Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Row {
    /// Times the part's colour.
    tint: f32,
    /// How much the noise lightens and darkens it, and how far it bulges, in studs.
    amp: f32,
    relief: f32,
    layout: f32,
    /// Noise waves a stud along the pattern's own axes.
    freq: [f32; 2],
    /// Studs the noise is pushed about by.
    warp: f32,
    /// 1 folds the noise into ridges.
    ridge: f32,
    grain: f32,
    grain_freq: f32,
    grain_relief: f32,
    /// Waves a stud of what pushes the noise.
    warp_freq: f32,
    /// Lines where the noise crosses a level: how many levels, half their width in studs, how
    /// much lighter (or darker, below 0) they are.
    veins: f32,
    vein_width: f32,
    vein: f32,
    /// The noise's axes turned, in radians.
    turn: f32,
    /// A colour of its own, whatever the part's, and how much of it shows.
    second: [f32; 3],
    second_amount: f32,
    /// Where the noise (or with `second_grain` 1 the grain) is over this, give or take `soft`.
    second_at: f32,
    second_soft: f32,
    second_grain: f32,
    /// How much a cell's `shade` leans warm or cold.
    hue: f32,
    /// A layout's cell in studs, half its joint's width, and how much cells differ in lightness.
    cell: [f32; 2],
    joint: f32,
    shade: f32,
    joint_color: [f32; 3],
    /// How much of the part's colour the joint takes.
    joint_tint: f32,
    /// The rounded edge of a cell: its width in studs and its steepness.
    bevel: f32,
    slope: f32,
    /// 1 moves every other row by half a cell; `jitter` moves rows or points at random.
    stagger: f32,
    jitter: f32,
    /// How strong a highlight is, how small, how much of the sky it mirrors instead of its own
    /// light, and 1 for what glows (with a layout: its joints).
    gloss: f32,
    shine: f32,
    mirror: f32,
    glow: f32,
    /// How strong each finer size of noise is next to the one before: low is smooth.
    gain: f32,
    spare: [f32; 3],
}

const NONE: f32 = 0.0;
/// Bricks, planks, shingles, tiles.
const ROWS: f32 = 1.0;
const HERRINGBONE: f32 = 2.0;
/// Round stones, flakes, cracks: the nearest of scattered points.
const STONES: f32 = 3.0;
/// Raised bars, every other one turned.
const BARS: f32 = 4.0;
const ROOF_TILES: f32 = 5.0;
const THREADS: f32 = 6.0;

const PLAIN: Row = Row {
    tint: 1.0, amp: 0.0, relief: 0.0, layout: NONE,
    freq: [1.0, 1.0], warp: 0.0, ridge: 0.0,
    grain: 0.0, grain_freq: 8.0, grain_relief: 0.0, warp_freq: 0.5,
    veins: 0.0, vein_width: 0.02, vein: 0.0, turn: 0.0,
    second: [0.0; 3], second_amount: 0.0,
    second_at: 0.0, second_soft: 0.2, second_grain: 0.0, hue: 0.0,
    cell: [1.0, 1.0], joint: 0.0, shade: 0.0,
    joint_color: [0.0; 3], joint_tint: 0.0,
    bevel: 0.1, slope: 0.0, stagger: 0.0, jitter: 0.0,
    gloss: 0.0, shine: 30.0, mirror: 0.0, glow: 0.0,
    gain: 0.5, spare: [0.0; 3],
};

/// By `Enum.Material` name. The first row is also what a material gate doesn't know gets.
#[rustfmt::skip]
static TABLE: &[(&str, Row)] = &[
    ("Plastic", PLAIN),
    ("SmoothPlastic", PLAIN),
    ("Neon", Row { glow: 1.0, ..PLAIN }),
    ("Wood", Row { tint: 0.74, amp: 0.25, relief: 0.004, freq: [0.22, 2.6], warp: 0.12, warp_freq: 0.6, veins: 6.0, vein_width: 0.013, vein: -0.5, grain: 0.05, grain_freq: 12.0, ..PLAIN }),
    ("WoodPlanks", Row { tint: 0.68, amp: 0.35, relief: 0.004, freq: [0.3, 2.2], warp: 0.1, grain: 0.06, grain_freq: 11.0, layout: ROWS, cell: [8.0, 1.0], joint: 0.018, shade: 0.2, joint_color: [0.12, 0.11, 0.1], joint_tint: 0.4, bevel: 0.05, slope: 0.35, jitter: 1.0, hue: 0.04, gloss: 0.05, shine: 20.0, ..PLAIN }),
    ("Marble", Row { tint: 0.42, amp: 0.3, freq: [1.1, 1.1], warp: 0.2, warp_freq: 1.2, veins: 2.5, vein_width: 0.014, vein: 0.55, gloss: 0.5, shine: 260.0, gain: 0.3, ..PLAIN }),
    ("Slate", Row { tint: 0.9, amp: 0.25, relief: 0.1, freq: [0.45, 1.1], warp: 0.35, turn: 0.2, ridge: 0.6, gain: 0.4, ..PLAIN }),
    ("Concrete", Row { tint: 0.75, amp: 0.14, freq: [0.5, 0.5], grain: 0.05, grain_freq: 9.0, grain_relief: 0.002, ..PLAIN }),
    ("Granite", Row { tint: 0.6, amp: 0.8, freq: [3.0, 3.0], warp: 0.0, warp_freq: 2.0, grain: 0.4, grain_freq: 7.0, gloss: 0.35, shine: 200.0, gain: 0.8, ..PLAIN }),
    ("Brick", Row { tint: 0.86, amp: 0.2, relief: 0.01, freq: [1.5, 1.5], grain: 0.1, grain_freq: 9.0, layout: ROWS, cell: [1.1429, 0.5], joint: 0.032, shade: 0.28, hue: 0.1, joint_color: [0.5, 0.47, 0.4], joint_tint: 0.08, bevel: 0.05, slope: 0.6, stagger: 1.0, jitter: 0.12, ..PLAIN }),
    ("Pebble", Row { tint: 0.85, amp: 0.1, freq: [2.0, 2.0], layout: STONES, cell: [0.42, 0.42], joint: 0.026, shade: 0.35, joint_color: [0.13, 0.13, 0.13], joint_tint: 0.1, bevel: 0.16, slope: 0.7, jitter: 0.85, ..PLAIN }),
    ("Cobblestone", Row { tint: 0.86, amp: 0.25, relief: 0.03, freq: [1.2, 1.2], layout: STONES, cell: [1.15, 0.8], joint: 0.035, shade: 0.38, joint_color: [0.1, 0.1, 0.1], joint_tint: 0.45, bevel: 0.08, slope: 0.8, jitter: 1.0, warp: 0.1, warp_freq: 1.5, ..PLAIN }),
    ("Rock", Row { tint: 0.75, amp: 1.5, relief: 0.3, freq: [0.5, 0.75], warp: 0.5, turn: -0.7, grain: 0.25, grain_freq: 5.0, grain_relief: 0.015, ridge: 0.35, gain: 0.6, ..PLAIN }),
    ("Sandstone", Row { tint: 0.9, amp: 0.18, relief: 0.1, freq: [0.5, 0.8], warp: 0.4, ridge: 0.5, second: [0.42, 0.36, 0.3], second_amount: 0.12, second_at: -2.0, veins: 1.0, vein_width: 0.016, vein: -0.25, ..PLAIN }),
    ("CorrodedMetal", Row { tint: 0.78, amp: 0.25, relief: 0.015, freq: [0.9, 0.9], warp: 0.25, warp_freq: 1.5, grain: 0.2, grain_freq: 6.0, second: [0.42, 0.155, 0.045], second_amount: 0.75, second_at: -0.02, second_soft: 0.3, gain: 0.7, ..PLAIN }),
    ("DiamondPlate", Row { layout: BARS, cell: [0.4444, 0.4444], bevel: 0.035, slope: 1.0, gloss: 0.5, shine: 60.0, mirror: 0.85, amp: 0.0, ..PLAIN }),
    ("Foil", Row { relief: 0.09, freq: [0.8, 1.6], warp: 0.35, ridge: 1.0, gloss: 0.7, shine: 60.0, mirror: 0.85, ..PLAIN }),
    ("Metal", Row { amp: 0.05, freq: [0.15, 9.0], gloss: 0.5, shine: 60.0, mirror: 0.85, ..PLAIN }),
    ("Grass", Row { tint: 0.6, amp: 0.4, relief: 0.05, freq: [1.1, 1.1], grain: 0.55, grain_freq: 6.5, grain_relief: 0.02, second: [0.4, 0.38, 0.26], second_amount: 0.15, second_at: 0.55, second_soft: 0.15, second_grain: 1.0, ..PLAIN }),
    ("LeafyGrass", Row { tint: 0.82, amp: 0.5, freq: [0.8, 0.8], layout: STONES, cell: [0.28, 0.28], joint: 0.01, shade: 0.6, hue: 0.05, joint_color: [0.02, 0.02, 0.02], joint_tint: 0.3, bevel: 0.12, slope: 0.9, jitter: 1.0, ..PLAIN }),
    ("Sand", Row { tint: 0.78, amp: 0.1, relief: 0.16, freq: [0.28, 1.0], warp: 0.35, warp_freq: 0.5, turn: 0.08, ridge: 0.5, second: [0.38, 0.34, 0.26], second_amount: 0.12, second_at: -2.0, grain: 0.06, grain_freq: 10.0, gain: 0.25, ..PLAIN }),
    ("Fabric", Row { tint: 0.75, amp: 0.1, freq: [1.2, 0.2], grain: 0.1, grain_freq: 9.0, layout: THREADS, cell: [0.16, 0.0], slope: 0.16, ..PLAIN }),
    ("Snow", Row { tint: 0.88, amp: 0.08, relief: 0.06, freq: [0.7, 0.9], grain_freq: 7.0, grain_relief: 0.008, turn: -0.4, ..PLAIN }),
    ("Mud", Row { tint: 0.55, amp: 0.35, relief: 0.13, freq: [1.0, 1.0], warp: 0.3, warp_freq: 1.2, gloss: 0.16, shine: 25.0, gain: 0.45, ..PLAIN }),
    ("Ground", Row { tint: 0.42, amp: 0.4, relief: 0.07, freq: [0.8, 1.0], turn: 0.6, grain: 0.35, grain_freq: 5.5, grain_relief: 0.025, second: [0.15, 0.135, 0.1], second_amount: 0.4, second_at: 0.1, second_soft: 0.2, ..PLAIN }),
    ("Asphalt", Row { tint: 0.88, grain: 0.35, grain_freq: 9.0, grain_relief: 0.01, second: [0.36, 0.36, 0.36], second_amount: 0.4, second_at: 0.0, second_soft: 0.3, second_grain: 1.0, ..PLAIN }),
    ("Salt", Row { tint: 0.92, relief: 0.04, freq: [1.3, 1.3], layout: STONES, cell: [0.62, 0.45], joint: 0.01, joint_color: [0.3, 0.3, 0.3], joint_tint: 0.9, bevel: 0.07, slope: 0.4, jitter: 1.0, warp: 0.12, warp_freq: 2.5, ..PLAIN }),
    ("Ice", Row { tint: 0.84, amp: 0.15, freq: [0.5, 0.5], warp: 0.4, warp_freq: 1.5, grain: 0.1, grain_freq: 4.0, second: [0.5, 0.6, 0.66], second_amount: 0.3, second_at: 0.12, second_soft: 0.4, gloss: 0.5, shine: 120.0, ..PLAIN }),
    ("Glacier", Row { tint: 0.85, amp: 0.25, relief: 0.45, freq: [0.3, 0.75], warp: 0.5, warp_freq: 0.45, turn: 0.6, second: [0.45, 0.58, 0.64], second_amount: 0.35, second_at: 0.15, second_soft: 0.3, gloss: 0.5, shine: 40.0, gain: 0.25, ..PLAIN }),
    ("Glass", Row { tint: 0.97, gloss: 1.0, shine: 500.0, ..PLAIN }),
    ("ForceField", Row { glow: 2.0, ..PLAIN }),
    ("Air", PLAIN),
    ("Water", PLAIN),
    ("Cardboard", Row { tint: 0.36, amp: 0.1, freq: [0.15, 4.0], grain: 0.04, grain_freq: 6.0, ..PLAIN }),
    ("Carpet", Row { tint: 0.8, amp: 0.1, freq: [1.0, 1.0], grain: 0.25, grain_freq: 8.0, grain_relief: 0.02, layout: THREADS, cell: [0.14, 0.14], slope: 0.25, second: [0.3, 0.3, 0.3], second_amount: 0.3, second_at: 0.0, second_soft: 0.4, second_grain: 1.0, ..PLAIN }),
    ("CeramicTiles", Row { tint: 0.86, layout: ROWS, cell: [0.5, 0.5], joint: 0.012, shade: 0.06, joint_color: [0.5, 0.5, 0.5], joint_tint: 0.2, bevel: 0.025, slope: 0.3, gloss: 0.45, shine: 250.0, ..PLAIN }),
    ("ClayRoofTiles", Row { tint: 0.6, amp: 0.15, freq: [1.0, 1.0], layout: ROOF_TILES, cell: [1.0, 1.0], shade: 0.22, hue: 0.08, joint_color: [0.14, 0.14, 0.14], joint_tint: 0.7, slope: 1.0, ..PLAIN }),
    ("RoofShingles", Row { tint: 0.68, amp: 0.06, freq: [2.0, 2.0], grain: 0.08, grain_freq: 10.0, layout: ROWS, cell: [1.0, 0.5], joint: 0.02, shade: 0.22, joint_color: [0.1, 0.1, 0.1], joint_tint: 0.6, bevel: 0.04, slope: 0.3, stagger: 0.6, jitter: 1.0, ..PLAIN }),
    ("Leather", Row { tint: 0.74, amp: 0.08, relief: 0.045, freq: [0.7, 1.1], warp: 0.3, ridge: 1.0, turn: -0.5, gloss: 0.1, shine: 20.0, ..PLAIN }),
    ("Plaster", Row { tint: 0.73, amp: 0.08, relief: 0.035, freq: [1.2, 1.5], warp: 0.2, grain_relief: 0.006, grain_freq: 6.0, ..PLAIN }),
    ("Rubber", Row { tint: 0.53, amp: 0.1, freq: [1.8, 1.8], gloss: 0.05, shine: 12.0, ..PLAIN }),
    ("Basalt", Row { tint: 0.43, amp: 0.25, relief: 0.14, freq: [0.6, 0.7], warp: 0.4, ridge: 0.5, veins: 1.0, vein_width: 0.025, vein: -0.5, turn: 0.5, ..PLAIN }),
    ("CrackedLava", Row { relief: 0.08, freq: [1.3, 1.3], second: [0.018, 0.021, 0.027], second_amount: 1.0, second_at: -2.0, layout: STONES, cell: [1.5, 1.3], joint: 0.024, shade: 0.4, joint_color: [1.0, 1.0, 1.0], joint_tint: 1.0, bevel: 0.18, slope: 0.9, jitter: 1.0, glow: 1.0, warp: 0.22, warp_freq: 1.3, tint: 1.0, ..PLAIN }),
    ("Limestone", Row { tint: 0.92, amp: 0.12, relief: 0.2, freq: [0.5, 0.65], warp: 0.5, ridge: 0.35, grain_relief: 0.01, grain_freq: 5.0, second: [0.45, 0.42, 0.36], second_amount: 0.12, second_at: -2.0, ..PLAIN }),
    ("Pavement", Row { tint: 0.84, amp: 0.1, freq: [1.5, 1.5], grain: 0.08, grain_freq: 10.0, layout: HERRINGBONE, cell: [0.6667, 0.6667], joint: 0.03, shade: 0.1, joint_color: [0.09, 0.09, 0.1], joint_tint: 0.1, bevel: 0.035, slope: 0.4, ..PLAIN }),
];

/// Rows the shader has room for; one past [`TABLE`] so a test can tell it is full.
pub const ROWS_MAX: usize = 48;

/// `Enum.Material` number to row, by the reflection database's names.
static NUMBERS: LazyLock<Vec<(u32, u8)>> = LazyLock::new(|| {
    let items = rbx_reflection_database::get().ok().and_then(|d| d.enums.get("Material").map(|e| &e.items));
    TABLE.iter().enumerate().filter_map(|(k, (name, _))| Some((*items?.get(name)?, k as u8))).collect()
});

/// A material's row; None for one gate doesn't know.
pub fn index(material: u32) -> Option<u8> {
    NUMBERS.iter().find(|(n, _)| *n == material).map(|(_, k)| *k)
}

/// The row of the material called `name`.
pub fn named(name: &str) -> Option<u8> {
    TABLE.iter().position(|(n, _)| *n == name).map(|k| k as u8)
}

pub fn name(index: u8) -> &'static str {
    TABLE.get(usize::from(index)).map_or("", |(n, _)| n)
}

/// Drawn as the bare colour: nothing in the row does anything.
pub fn is_plain(index: u8) -> bool {
    TABLE.get(usize::from(index)).is_none_or(|(_, r)| bytemuck::bytes_of(r) == bytemuck::bytes_of(&PLAIN))
}

/// Drawn without a pattern: the clean ones, Neon and ForceField.
pub fn is_simple(index: u8) -> bool {
    is_plain(index) || TABLE[usize::from(index)].1.glow > 0.0 && TABLE[usize::from(index)].1.layout == NONE
}

/// Drawn see-through whatever its Transparency: only ForceField.
pub fn is_shell(index: u8) -> bool {
    TABLE.get(usize::from(index)).is_some_and(|(_, r)| r.glow > 1.0)
}

/// The shader's table.
pub(crate) fn rows() -> Vec<Row> {
    let mut rows: Vec<Row> = TABLE.iter().map(|(_, r)| *r).collect();
    rows.resize(ROWS_MAX, PLAIN);
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every material Roblox has a name for has a row, and only the clean ones are plain.
    #[test]
    fn materials_cover_the_enum() {
        let items = &rbx_reflection_database::get().unwrap().enums["Material"].items;
        for (item, value) in items {
            let k = index(*value).unwrap_or_else(|| panic!("{item} has no row"));
            assert_eq!(name(k), *item);
            assert_eq!(named(item), Some(k));
        }
        assert_eq!(TABLE.len(), items.len(), "a row for a material that isn't one");
        assert!(TABLE.len() < ROWS_MAX);
        assert!(include_str!("materials.wgsl").contains(&format!("array<Material, {ROWS_MAX}>")));
        assert_eq!(std::mem::size_of::<Row>(), 11 * 16);
        let plain: Vec<_> = (0..TABLE.len() as u8).filter(|k| is_plain(*k)).map(name).collect();
        assert_eq!(plain, ["Plastic", "SmoothPlastic", "Air", "Water"]);
        assert_eq!(["Neon", "ForceField", "Plastic", "CrackedLava", "Glass"].map(|n| is_simple(named(n).unwrap())), [true, true, true, false, false]);
        assert!(is_simple(255) && is_plain(255) && index(1).is_none() && name(255).is_empty());
        assert!(is_shell(named("ForceField").unwrap()) && !is_shell(named("Neon").unwrap()));
    }

    #[test]
    fn materials_are_sane_numbers() {
        for (name, r) in TABLE {
            let n: &[f32] = bytemuck::cast_slice(std::slice::from_ref(r));
            assert!(n.iter().all(|x| x.is_finite()), "{name}");
            assert!(r.freq.iter().chain([&r.grain_freq, &r.warp_freq, &r.bevel, &r.shine]).all(|x| *x > 0.0), "{name}");
            assert!(r.layout == NONE || r.cell[0] > 0.0, "{name}");
        }
    }
}

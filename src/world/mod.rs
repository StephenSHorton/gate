//! World units: instance subtrees that live in git as the rbxm Studio wrote (design
//! `docs/design/world.md`, steps W2 and W3).
//!
//! - `files`: the `world/` folder a project names (`"gate": {"world": "world"}`), `units.json`,
//!   `units/<id>.rbxm`, the `.gitattributes` line and the textconv driver.
//! - `rbxm`: the chunk walk and the hash (sha256 over the header and every chunk unpacked, so a
//!   change of compressor isn't a change).
//! - `tree`: a unit read for diffing, keyed by `GateId`; every `PROP` chunk is either decoded to
//!   values or kept as an opaque chunk compared by its bytes.
//! - `text`: the textconv dump `git diff` shows, and changes in words.
//! - `ids`: ids given out at pull (ordinal inheritance from base, duplicates resolved).
//! - `value`: tagged JSON for the values ops carry (floats as exact decimal strings).
//! - `diff`: what changed between two trees, and the op plan that makes a copy's unit match a
//!   file.
//! - `cli`: `gate world ...`.
//! - `built`: built units, their declared inputs, the `.built.json` records and staleness
//!   (`gate world stale`, the land check; design `docs/design/built-units.md`).
//! - `assets`: `world/assets.json`, the creator setting and upload words (`gate world assets`,
//!   W9-assets route A; the land's assets checks are in `land`).
//! - `gitmerge`: `gate world merge <unit>`: a git conflict on a unit file resolved in the copy
//!   (design 4.4), with `merge`'s exact mode.
//! - `merge`: the three-way merge a land plans per unit (base, ours, live; W4).
//! - `live`: live reads of units in the real shared place (settled bytes and sidecars), the
//!   base `pull --from shared`, the world mirror and `copy refresh --paths` build on.
//! - `refresh`: `gate copy refresh --paths`, live shared units swapped into a running copy.
//! - `land`: units landed into the shared place by `gate land` (W4a whole, W4 merged).
//! - `terrain`: terrain boxes in git (`world/terrain/`, the `.vox` layout, slots, textconv; W7).
//! - `terrain_cli`: `gate world add terrain:<range>` and the terrain half of pull, push, status
//!   (copies only).
//! - `terrain_land`: terrain boxes landed into the shared place by `gate land`.
//! - `terrain_merge`: the voxel three-way of a box a land merges (base, ours, live; W8).
//! - `terrain_adopt`: `gate world adopt terrain:<range> --shared`, the shared place's boxes into git.
//!
//! gate never writes an rbxm from Rust: the bytes in git are the bytes Studio serialized.

pub mod accessory;
pub mod assets;
pub mod built;
pub mod cli;
pub mod copies_status;
pub mod diff;
pub mod files;
pub mod gitmerge;
pub mod ids;
pub mod land;
pub mod live;
pub mod merge;
pub mod mirror;
pub mod rbxm;
pub mod refresh;
pub mod terrain;
pub mod terrain_adopt;
pub mod terrain_cli;
pub mod terrain_land;
pub mod terrain_merge;
pub mod text;
pub mod tree;
pub mod unpulled;
pub mod value;

/// The attribute that names an instance inside a unit.
pub const GATE_ID: &str = "GateId";
/// The attribute (and tag) on a unit's root: its unit id.
pub const GATE_UNIT: &str = "GateUnit";
/// What gate serve's refusal of a shared terrain job says when the plugin there lacks
/// `terrainLand`: the land then lands code and units and leaves the terrain (`terrain_land`).
pub const NO_TERRAIN_LAND: &str = "can't land terrain boxes";
pub mod retire;

//! gate-view: the model and place viewer (design `docs/design/viewer.md`). Read-only: it
//! never writes a model or place file, and never talks to Studio, serve or a place.
//!
//! - [`load`]: file bytes -> `WeakDom`, format by header, model vs place.
//! - [`world`]: a gate project's world folder -> `WeakDom`, as if it were one place file.
//! - [`scene`]: `WeakDom` -> [`scene::Scene`] (draw list, counts, approximations, bounds) and
//!   its JSON [`scene::Report`]. No GPU.
//! - [`mesh`]: triangle meshes and every part-shape geometry (unit meshes, the truss, how
//!   `Size` scales them); [`solid`] reads a union's mesh from the file.
//! - [`assets`]: meshes and images from Roblox by id, read by [`filemesh`] and [`picture`];
//!   [`cache`] keeps them on disk, [`fetch`] gets them. [`faces`] puts images on part shapes.
//!   [`stock`] builds the scene again as they arrive.
//! - [`terrain`]: terrain voxels, as a place, a region and gate's `.vox` hold them;
//!   [`terrain_mesh`] makes triangles of them.
//! - [`materials`]: a row of numbers for every `Enum.Material`, which `materials.wgsl` draws its
//!   pattern from. [`lighting`]: the sun, fill, sky and lamps of a scene (`parts.wgsl`).
//! - [`camera`]: named views, explicit cameras, orbit math. No GPU.
//! - [`render`]: wgpu device, renderer (shared by the window and shots), offscreen + PNG.
//! - [`explorer`]: the window's instance tree and its panels; [`props`] formats properties.
//! - [`cli`]: the flags, the modes, exit codes; `dispatch` hands each mode to its module:
//!   [`window`] (phase 1a), [`shots`] (`--shot`/`--shots`/`--info`, phase 1b), [`assoc`]
//!   (`--register`/`--unregister`/`--status`, phase 1a; [`assoc_mac`] on a Mac).
//! - `mac_open` (Mac only): the files Finder asks the running app to open.

pub mod assets;
pub mod assoc;
pub mod assoc_mac;
pub mod cache;
pub mod camera;
pub mod cli;
pub mod counts;
pub mod explorer;
pub mod faces;
pub mod fetch;
pub mod filemesh;
pub mod lighting;
pub mod load;
#[cfg(target_os = "macos")]
pub mod mac_open;
pub mod materials;
pub mod mesh;
pub mod picture;
pub mod props;
pub mod render;
pub mod run;
pub mod scene;
pub mod shots;
pub mod solid;
pub mod stock;
pub mod terrain;
pub mod terrain_mesh;
pub mod window;
pub mod world;

//! gate-view: the model and place viewer (design `docs/design/viewer.md`). Read-only: it
//! never writes a model or place file, and never talks to Studio, serve or a place.
//!
//! - [`load`]: file bytes -> `WeakDom`, format by header, model vs place.
//! - [`scene`]: `WeakDom` -> [`scene::Scene`] (draw list, counts, approximations, bounds) and
//!   its JSON [`scene::Report`]. No GPU.
//! - [`mesh`]: triangle meshes and every part-shape geometry (unit meshes, the truss, how
//!   `Size` scales them); [`solid`] reads a union's mesh from the file.
//! - [`camera`]: named views, explicit cameras, orbit math. No GPU.
//! - [`render`]: wgpu device, renderer (shared by the window and shots), offscreen + PNG.
//! - [`explorer`]: the window's instance tree and its panels; [`props`] formats properties.
//! - [`cli`]: the flags, the modes, exit codes; `dispatch` hands each mode to its module:
//!   [`window`] (phase 1a), [`shots`] (`--shot`/`--shots`/`--info`, phase 1b), [`assoc`]
//!   (`--register`/`--unregister`/`--status`, phase 1a; [`assoc_mac`] on a Mac).
//! - `mac_open` (Mac only): the files Finder asks the running app to open.

pub mod assoc;
pub mod assoc_mac;
pub mod camera;
pub mod cli;
pub mod explorer;
pub mod load;
#[cfg(target_os = "macos")]
pub mod mac_open;
pub mod mesh;
pub mod props;
pub mod render;
pub mod scene;
pub mod shots;
pub mod solid;
pub mod window;

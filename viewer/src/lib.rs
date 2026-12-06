//! gate-view: the model and place viewer (design `docs/design/viewer.md`). Read-only: it
//! never writes a model or place file, and never talks to Studio, serve or a place.
//!
//! - [`load`]: file bytes -> `WeakDom`, format by header, model vs place.
//! - [`scene`]: `WeakDom` -> [`scene::Scene`] (draw list, counts, approximations, bounds) and
//!   its JSON [`scene::Report`]. No GPU.
//! - [`mesh`]: every part-shape geometry (unit meshes, how `Size` scales them).
//! - [`camera`]: named views, explicit cameras, orbit math. No GPU.
//! - [`render`]: wgpu device, renderer (shared by the window and shots), offscreen + PNG.
//! - [`cli`]: the flags, the modes, exit codes.

pub mod camera;
pub mod cli;
pub mod load;
pub mod mesh;
pub mod render;
pub mod scene;

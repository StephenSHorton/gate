//! Headless modes (phase 1b): `--shot`, `--shots`, `--info` and their JSON. Not built yet.
//!
//! The pieces: [`crate::load::load_path`] -> [`crate::scene::scene_of`] (then drop the
//! `Loaded` before any GPU work, S1) -> [`crate::scene::Scene::report`] plus `shots` and
//! `adapter`; cameras from [`crate::camera::resolve`] (`--focus` bounds from
//! [`crate::scene::Scene::bounds_under`]); one [`crate::render::Offscreen`] per process,
//! [`crate::render::Offscreen::render_png`] per view.

use crate::cli::{not_built, Args, Failure, Mode};

/// `--shot`, `--shots` or `--info`.
pub fn run(args: &Args) -> Result<serde_json::Value, Failure> {
    match &args.mode {
        Mode::Shot { .. } => Err(not_built("--shot")),
        Mode::Shots { .. } => Err(not_built("--shots")),
        Mode::Info { .. } => Err(not_built("--info")),
        _ => unreachable!("shots::run takes --shot, --shots or --info"),
    }
}

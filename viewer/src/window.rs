//! The viewer window (phase 1a: winit + egui over [`crate::render::Renderer`], orbit camera
//! from [`crate::camera::Orbit`], frame-all on load). Not built yet.
//!
//! Tests may compile and unit-test this module but must never show a window, take focus or
//! send input: the window is only ever opened by a person (double-click, `gate view <file>`).

use crate::cli::{not_built, Args, Failure, Mode};

/// `gate-view <file> [--select <path>] [--wait]`.
pub fn run(args: &Args) -> Result<serde_json::Value, Failure> {
    let Mode::Window { .. } = &args.mode else { unreachable!("window::run takes the window mode") };
    Err(not_built("the viewer window"))
}

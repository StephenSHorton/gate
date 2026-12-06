//! File association (phase 1a on Windows, phase 2 on Mac; design section 2): `--register`,
//! `--unregister`, `--status`. Not built yet.
//!
//! The registry goes through a store trait; tests use an in-memory store, and the one
//! real-registry test a scratch root under `HKCU\Software` it makes and deletes (section 2,
//! "Tests"). No test ever touches `Software\Classes` on this PC.

use crate::cli::{not_built, Args, Failure, Mode};

/// `--register`, `--unregister` or `--status`.
pub fn run(args: &Args) -> Result<serde_json::Value, Failure> {
    match &args.mode {
        Mode::Register { .. } => Err(not_built("--register")),
        Mode::Unregister => Err(not_built("--unregister")),
        Mode::Status => Err(not_built("--status")),
        _ => unreachable!("assoc::run takes --register, --unregister or --status"),
    }
}

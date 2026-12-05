//! Timing trace for profiling (`GATE_TRACE=<file>`): every process (CLI and serve) appends
//! `<epoch ms> <pid> <ms> <what>` lines to that file, so one test's CLI runs, serve and git
//! spawns line up on one clock. Off (one env read) unless set. See `docs/design/test-speed.md`.

use std::io::Write;
use std::sync::OnceLock;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

fn file() -> Option<&'static std::path::Path> {
    static F: OnceLock<Option<std::path::PathBuf>> = OnceLock::new();
    F.get_or_init(|| std::env::var_os("GATE_TRACE").filter(|v| !v.is_empty()).map(Into::into)).as_deref()
}

/// Whether tracing is on.
pub fn on() -> bool {
    file().is_some()
}

/// Appends one line: `what` took `since.elapsed()`.
pub fn took(since: Instant, what: impl FnOnce() -> String) {
    let Some(path) = file() else { return };
    let ms = since.elapsed().as_secs_f64() * 1000.0;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    let line = format!("{now} {} {ms:.0} {}\n", std::process::id(), what());
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = f.write_all(line.as_bytes());
    }
}

/// Appends one mark (a phase reached).
pub fn mark(what: impl FnOnce() -> String) {
    took(Instant::now(), what)
}

//! gate's macOS layer: hidden Roblox Studios, held the way a job object holds them on Windows
//! (design `docs/design/mac-studios.md`). gate uses it only on macOS; `src/runner/mac.rs` there
//! is the glue.
//!
//! Every Studio has one **holder** process (`gate __hold`, module `hold`): it starts the Studio,
//! keeps it hidden, follows its children, caps its memory, and kills the lot when the serve that
//! asked for it is gone, however that serve died. Serve holds a `job::Job`, a thin client of the
//! holder. What was started is written down in a record per Studio ([`record`]), so a Studio whose
//! holder and serve both died is found and ended by the next `sweep`.
//!
//! The decisions are pure and compiled on every OS, so the PC can test them: [`record`] (what may
//! be signalled), [`hide`] (what to do about a window), [`wire`] (who the holder is tied to, and
//! the messages), [`tree`] (which processes are the Studio's), [`mem`] (free RAM, reading
//! arguments) and [`route`] (how a Studio is started), and [`app_copy`] (gate's own copy of the Studio app, through a seam). The rest is macOS only.

pub mod app_copy;
pub mod hide;
pub mod mem;
pub mod record;
pub mod route;
pub mod sign_in;
pub mod tree;
pub mod wire;

#[cfg(target_os = "macos")]
pub mod file_lock;
#[cfg(target_os = "macos")]
pub mod hold;
#[cfg(target_os = "macos")]
pub mod job;
#[cfg(target_os = "macos")]
mod launch;
#[cfg(target_os = "macos")]
mod screen;
#[cfg(target_os = "macos")]
pub mod sweep;
#[cfg(target_os = "macos")]
pub mod sys;

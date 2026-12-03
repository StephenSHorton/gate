//! Gate: git for a live Team Create place.
//!
//! Phase 0 (this crate today) is the read-only mirror: the Studio plugin sends every script's
//! text to `gate serve`, which lays the scripts out as files (Script Sync naming) and commits
//! them to a `studio/<placeId>` branch. Nothing is ever written into Studio.

pub mod layout;
pub mod mirror;
pub mod server;

/// Wire protocol version shared with `plugin/Gate.server.luau`.
pub const PROTOCOL: u64 = 1;

/// Default localhost port. Rojo uses 34872; this stays clear of it.
pub const DEFAULT_PORT: u16 = 34880;

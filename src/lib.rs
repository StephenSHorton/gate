//! Gate: git for a live Team Create place.
//!
//! - The mirror: the Studio plugin sends every script's text to `gate serve`, which can commit
//!   it to a `studio/<placeId>` branch (`--mirror`).
//! - Delivery: `gate push` reads a Rojo-format project and writes it into Studio script by
//!   script, merging or refusing where Studio was edited (see `deliver`). It replaces Rojo.

pub mod deliver;
pub mod layout;
pub mod mirror;
pub mod project;
pub mod server;

/// Wire protocol version shared with `plugin/Gate.server.luau`.
pub const PROTOCOL: u64 = 2;

/// Default localhost port. Rojo uses 34872; this stays clear of it.
pub const DEFAULT_PORT: u16 = 34880;

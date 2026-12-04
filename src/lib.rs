//! Gate: git for a live Team Create place.
//!
//! - The mirror: the Studio plugin sends every script's text to `gate serve`, which can commit
//!   it to a `studio/<placeId>` branch (`--mirror`).
//! - Delivery: `gate push` reads a Rojo-format project and writes it into Studio script by
//!   script, merging or refusing where Studio was edited (see `deliver`). It replaces Rojo.
//! - Roblox access: `gate login` signs in with Roblox (OAuth + PKCE, see `auth`) so
//!   `gate place download` can fetch a place file (see `place`); an API key also works.
//! - Copies: `gate copy new` makes a local, marked `.rbxl` of a place for an agent (see
//!   `copies`, and `rbxl` for the marker).

pub mod auth;
pub mod copies;
pub mod deliver;
pub mod land;
pub mod layout;
pub mod mirror;
pub mod place;
pub mod project;
pub mod rbxl;
pub mod record;
pub mod runner;
pub mod server;
pub mod settings_guard;
pub mod studios;
pub mod testrun;

/// Wire protocol version shared with `plugin/Gate.server.luau`.
pub const PROTOCOL: u64 = 6;

/// Default localhost port. Rojo uses 34872; this stays clear of it.
pub const DEFAULT_PORT: u16 = 34880;

/// The Studio plugin, built into the binary so `gate plugin install` needs no checkout.
pub const PLUGIN_SOURCE: &str = include_str!("../plugin/Gate.server.luau");

/// File name the plugin gets in Studio's Plugins folder.
pub const PLUGIN_FILE: &str = "Gate.lua";

/// Studio's local plugins folder: `%LOCALAPPDATA%\Roblox\Plugins` on Windows,
/// `~/Documents/Roblox/Plugins` on macOS. Other systems have no Studio.
pub fn plugins_dir() -> Result<std::path::PathBuf, String> {
    use std::path::PathBuf;
    if cfg!(windows) {
        let base = std::env::var_os("LOCALAPPDATA").ok_or("LOCALAPPDATA isn't set; pass --path <Studio's Plugins folder>")?;
        Ok(PathBuf::from(base).join("Roblox").join("Plugins"))
    } else if cfg!(target_os = "macos") {
        let home = std::env::var_os("HOME").ok_or("HOME isn't set; pass --path <Studio's Plugins folder>")?;
        Ok(PathBuf::from(home).join("Documents").join("Roblox").join("Plugins"))
    } else {
        Err("Roblox Studio runs on Windows and macOS only; pass --path <Studio's Plugins folder>".into())
    }
}

/// What `install_plugin` did.
#[derive(Debug, PartialEq, Eq)]
pub enum Installed {
    New,
    Updated,
    AlreadyCurrent,
}

/// Writes the plugin into `dir` (created if missing). Returns the file and what changed.
pub fn install_plugin(dir: &std::path::Path) -> Result<(std::path::PathBuf, Installed), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    let file = dir.join(PLUGIN_FILE);
    let what = match std::fs::read(&file) {
        Ok(old) if old == PLUGIN_SOURCE.as_bytes() => return Ok((file, Installed::AlreadyCurrent)),
        Ok(_) => Installed::Updated,
        Err(_) => Installed::New,
    };
    std::fs::write(&file, PLUGIN_SOURCE).map_err(|e| format!("write {}: {e}", file.display()))?;
    Ok((file, what))
}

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
pub mod boot;
pub mod copies;
pub mod copytest;
pub mod deliver;
pub mod doctor;
pub mod engine;
pub mod events;
pub mod http1;
pub mod land;
pub mod layout;
pub mod mirror;
pub mod mute;
pub mod models;
pub mod place;
pub mod project;
pub mod props;
pub mod queue;
pub mod touch;
pub mod rbxl;
pub mod record;
pub mod recovery;
pub mod requester;
pub mod runner;
pub mod server;
pub mod settings_guard;
pub mod studio_dir;
pub mod studio_log;
pub mod studios;
pub mod testrun;
pub mod trace;
pub mod upload;
pub mod view;
pub mod world;

/// How much longer than its defaults gate waits on a slow machine: `GATE_TIME_SCALE` (at least
/// 1, default 1), or `set_time_scale` (tests, for the serve they run in-process). Scales
/// the safety limits only (HTTP reads, busy and apply waits, the serve's job and session
/// timeouts), never what a wait means (leases, settle waits, Studio boot budgets), so a busy PC
/// makes gate (and its tests) slower, never fail. See `docs/design/test-speed.md`.
pub fn time_scale() -> f64 {
    use std::sync::atomic::Ordering;
    let set = f64::from_bits(TIME_SCALE.load(Ordering::Relaxed));
    if set >= 1.0 {
        return set;
    }
    static ENV: std::sync::OnceLock<f64> = std::sync::OnceLock::new();
    *ENV.get_or_init(|| std::env::var("GATE_TIME_SCALE").ok().and_then(|v| v.trim().parse::<f64>().ok()).filter(|v| v.is_finite()).unwrap_or(1.0).clamp(1.0, 1000.0))
}

static TIME_SCALE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// For tests: `time_scale` for this whole process (over `GATE_TIME_SCALE`).
pub fn set_time_scale(scale: f64) {
    TIME_SCALE.store(scale.clamp(1.0, 1000.0).to_bits(), std::sync::atomic::Ordering::Relaxed);
}

/// `d` scaled by `time_scale`.
pub fn patience(d: std::time::Duration) -> std::time::Duration {
    d.mul_f64(time_scale())
}

/// How long a command keeps asking serve again while it answers `retry`: while the copy's Studio
/// boots as long as serve gives it (`waitSecs` in the answer), so no command gives up before serve
/// does, and the usual time for a busy copy counts only from when it had booted.
pub struct BusyWait {
    began: std::time::Instant,
    booted: std::time::Instant,
}

impl BusyWait {
    #[allow(clippy::new_without_default)]
    pub fn new() -> BusyWait {
        let now = std::time::Instant::now();
        BusyWait { began: now, booted: now }
    }

    /// Whether to ask again after the `retry` answer `v`; `busy`: the usual time.
    pub fn again(&mut self, v: &serde_json::Value, busy: std::time::Duration) -> bool {
        self.again_at(v, busy, std::time::Instant::now())
    }

    fn again_at(&mut self, v: &serde_json::Value, busy: std::time::Duration, now: std::time::Instant) -> bool {
        let Some(secs) = v["waitSecs"].as_u64() else { return now.duration_since(self.booted) < patience(busy) };
        self.booted = now;
        now.duration_since(self.began) < patience(busy.max(std::time::Duration::from_secs(secs)))
    }
}

#[cfg(test)]
mod busy_wait_tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn a_slow_boot_doesnt_use_up_the_wait_for_a_busy_copy() {
        let s = |n: u64| patience(Duration::from_secs(n));
        let busy = Duration::from_secs(120);
        let (boots, plain) = (serde_json::json!({"retry": true, "waitSecs": 480}), serde_json::json!({"retry": true}));
        let mut w = BusyWait::new();
        let t = w.began;
        assert!(w.again_at(&boots, busy, t + s(1)) && w.again_at(&boots, busy, t + s(170)));
        // up after 170 s: its first upload and push get their own time
        assert!(w.again_at(&plain, busy, t + s(171)) && w.again_at(&plain, busy, t + s(289)));
        assert!(!w.again_at(&plain, busy, t + s(290)));
        assert!(!w.again_at(&boots, busy, t + s(480)), "serve has given it up by then");
        // no boot at all: as ever
        let mut w = BusyWait::new();
        let t = w.began;
        assert!(w.again_at(&plain, busy, t + s(119)) && !w.again_at(&plain, busy, t + s(120)));
    }
}

/// Wire protocol version shared with `plugin/Gate.server.luau`.
pub const PROTOCOL: u64 = 11;

/// The oldest gate that knows properties and data files (protocol 8). An older one doesn't see
/// `.txt`, `.json` or `.model.json` files, so it deletes the scripts gate made for them, and
/// `GateMinGate` can only keep it out because this gate's version is newer.
pub const PROPS_MIN_GATE: &str = "0.6.0";

/// The oldest gate that delivers model files and localization tables (`.rbxm`, `.rbxmx`, `.csv`;
/// protocol 11). An older one skips them but still records `main` as landed, so a later land of
/// the same `main` stops at `alreadyLanded` without delivering them; `GateMinGate` keeps it out.
pub const MODELS_MIN_GATE: &str = "1.1.0";

/// Default localhost port. Rojo uses 34872; this stays clear of it.
pub const DEFAULT_PORT: u16 = 34880;

/// The Studio plugin, built into the binary so `gate plugin install` needs no checkout.
pub const PLUGIN_SOURCE: &str = include_str!("../plugin/Gate.server.luau");

/// The protocol a Gate plugin's source speaks (its `local PROTOCOL = N` line), or `None` when it
/// has no such line.
pub fn plugin_protocol(src: &[u8]) -> Option<u64> {
    let src = std::str::from_utf8(src).ok()?;
    src.lines().find_map(|l| l.strip_prefix("local PROTOCOL = ")).and_then(|n| n.trim().parse().ok())
}

/// File name the plugin gets in Studio's Plugins folder.
pub const PLUGIN_FILE: &str = "Gate.lua";

/// Moves [`plugins_dir`] (`gate plugin install` and `gate doctor [--fix]`): tests point it at a
/// scratch folder, and doctor names it when it can't find Studio's Plugins folder. Empty counts as
/// unset.
pub const PLUGINS_DIR_ENV: &str = "GATE_PLUGINS_DIR";

/// Studio's local plugins folder: `%LOCALAPPDATA%\Roblox\Plugins` on Windows,
/// `~/Documents/Roblox/Plugins` on macOS, or `GATE_PLUGINS_DIR` when set. Other systems have no
/// Studio.
/// The advice ending every [`plugins_dir`] error (for `gate plugin install`); `gate doctor`, which
/// has no `--path`, cuts it off and says its own.
pub const PLUGINS_DIR_PATH_ADVICE: &str = "; pass --path <Studio's Plugins folder>";

pub fn plugins_dir() -> Result<std::path::PathBuf, String> {
    use std::path::PathBuf;
    if let Some(p) = std::env::var_os(PLUGINS_DIR_ENV).filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(p));
    }
    if cfg!(windows) {
        let base = std::env::var_os("LOCALAPPDATA").ok_or_else(|| format!("LOCALAPPDATA isn't set{PLUGINS_DIR_PATH_ADVICE}"))?;
        Ok(PathBuf::from(base).join("Roblox").join("Plugins"))
    } else if cfg!(target_os = "macos") {
        let home = std::env::var_os("HOME").ok_or_else(|| format!("HOME isn't set{PLUGINS_DIR_PATH_ADVICE}"))?;
        Ok(PathBuf::from(home).join("Documents").join("Roblox").join("Plugins"))
    } else {
        Err(format!("Roblox Studio runs on Windows and macOS only{PLUGINS_DIR_PATH_ADVICE}"))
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

/// The `roblox-gate` agent skill (`skill/`), built in so `gate skill install` needs no checkout:
/// each file's path inside the skill folder and its text.
pub const SKILL_FILES: &[(&str, &str)] = &[
    ("SKILL.md", include_str!("../skill/SKILL.md")),
    ("scripts/AgentCoord.luau", include_str!("../skill/scripts/AgentCoord.luau")),
    ("scripts/LintGeometry.luau", include_str!("../skill/scripts/LintGeometry.luau")),
];

/// The skill's folder name, which is also its `name`.
pub const SKILL_NAME: &str = "roblox-gate";

/// Where Claude Code looks for personal skills: `~/.claude/skills/roblox-gate`.
pub fn skill_dir() -> Result<std::path::PathBuf, String> {
    let home = if cfg!(windows) { std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) } else { std::env::var_os("HOME") };
    let home = home.ok_or("can't find your home folder (USERPROFILE/HOME isn't set); pass --path <skill folder>")?;
    Ok(std::path::PathBuf::from(home).join(".claude").join("skills").join(SKILL_NAME))
}

/// Writes every skill file into `dir` (created if missing), leaving files already current alone.
/// Files in `dir` that aren't the skill's are kept. Returns each file and what changed.
pub fn install_skill(dir: &std::path::Path) -> Result<Vec<(std::path::PathBuf, Installed)>, String> {
    let mut out = Vec::new();
    for (rel, text) in SKILL_FILES {
        let file = dir.join(rel);
        if let Some(parent) = file.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
        }
        let what = match std::fs::read(&file) {
            Ok(old) if old == text.as_bytes() => {
                out.push((file, Installed::AlreadyCurrent));
                continue;
            }
            Ok(_) => Installed::Updated,
            Err(_) => Installed::New,
        };
        std::fs::write(&file, text).map_err(|e| format!("write {}: {e}", file.display()))?;
        out.push((file, what));
    }
    Ok(out)
}

#[cfg(test)]
mod skill_tests {
    use super::*;

    #[test]
    fn this_gate_passes_the_props_floor_and_older_ones_do_not() {
        // a place that sets GateMinGate to PROPS_MIN_GATE must keep out pre-props gates and
        // still let this one in
        assert_eq!(crate::record::min_gate_refusal(Some(PROPS_MIN_GATE), env!("CARGO_PKG_VERSION")), None);
        assert!(crate::record::min_gate_refusal(Some(PROPS_MIN_GATE), "0.5.0").is_some());
    }

    #[test]
    fn this_gate_passes_the_models_floor_and_older_ones_do_not() {
        // a place that sets GateMinGate to MODELS_MIN_GATE keeps out gates that skip model files
        // and still lets this one in
        assert_eq!(crate::record::min_gate_refusal(Some(MODELS_MIN_GATE), env!("CARGO_PKG_VERSION")), None);
        assert!(crate::record::min_gate_refusal(Some(MODELS_MIN_GATE), "1.0.0").is_some());
    }

    /// The skill keeps `gate studio up --wait` (the queue) and warns that an idle copy may be
    /// reclaimed, of the play guard, and that the MCP hook is the person's to install.
    #[test]
    fn skill_keeps_wait_and_warns_of_reclaim() {
        let skill = SKILL_FILES[0].1.replace("\r\n", "\n");
        assert!(skill.contains("gate studio up <card> --wait"), "the skill keeps --wait");
        assert!(skill.contains("reclaimed for <who>") && skill.contains("pull world edits early"), "the skill warns of reclaim");
        assert!(skill.contains("Don't push while your copy plays"), "the skill names the play guard");
        assert!(skill.contains("GATE_AGENT") && skill.contains("GATE_CARD"), "the skill names the identity variables");
        assert!(skill.contains("gate touch --hook") && skill.contains("Never install it"), "the hook is opt-in");
    }

    #[test]
    fn skill_frontmatter_names_it() {
        // a checkout may have turned the file's line ends into CRLF
        let skill = SKILL_FILES[0].1.replace("\r\n", "\n");
        assert!(skill.starts_with("---\nname: roblox-gate\ndescription: "), "{}", &skill[..60]);
        assert!(skill[4..].contains("\n---\n"));
    }

    #[test]
    fn skill_uses_only_commands_gate_has() {
        let skill = SKILL_FILES[0].1;
        // design-only commands and flags, and Coord's own playtest lock (Hearth's PlayLock hold replaced it).
        // D32: `gate auth` (gate login covers it) and `copy new --up` (copy new, then studio up) are
        // not coming, so they aren't kept reserved here
        for gone in ["--set-min-gate", "lockPlaytest("] {
            assert!(!skill.contains(gone), "SKILL.md mentions {gone:?}");
        }
        for cmd in ["gate copy new --id <card>", "gate copy new --id <card> --tests", "gate test --copy", "gate studio up <card> --wait", "gate-<card>.rbxl", "gate push", "gate test", "gate land", "gate copy rm <card>", "gate copy prune", "gate copy refresh <card>", "gate copy refresh <card> --paths", "EndTest", "gate world add", "gate world pull", "gate world push", "gate world status", "gate world adopt <unit> --shared", "gate world pull <unit> --from shared", "gate world merge <unit>", "gate world assets", "gate world assets <unit> --dry-run", "gate upload <file>", "gate upload record <file> --asset-id <id>", "~/RobloxUploads", "--take-ours", "PlayLock.<COMPUTER>", "gate view world/units/<unit>.rbxm --shots", "gate doctor", "gate doctor --fix", "gate world coord", "gate view --copy", "gate world status --shared", "gate serve --mirror <repo>", "\"worldMirror\": true", "gate world stale", "gate world stamp", "--allow-stale", "gate-inputs.json", "gate world pull <unit>", "--tier engine --json", "--then-studio", "gate engine install", "gate engine status"] {
            assert!(skill.contains(cmd), "SKILL.md lacks {cmd:?}");
        }
    }

    #[test]
    fn skill_sends_agents_to_coord_only_where_the_place_keeps_it() {
        // W10-coord-retire: the skill is one static file for every place, so it tells agents to
        // check the place's switch before any live world edit, says how a retired place works,
        // and still keeps Coord for hot-fixes there
        let skill = SKILL_FILES[0].1.replace("\r\n", "\n");
        let front = skill.split("\n---\n").next().unwrap();
        assert!(front.contains("unless the place retired Coord (`gate world coord`)"), "the description doesn't name the switch");
        assert!(skill.contains("\"coordRetired\": true"), "SKILL.md doesn't name the project file switch");
        assert!(skill.contains("### Places that retired Coord"));
        let edits = skill.split("## World edits").nth(1).expect("a World edits section");
        let check = edits.find("**Check first: `gate world coord`**").expect("World edits doesn't start with the check");
        assert!(check < edits.find("under Coord claims").unwrap(), "the check comes after the Coord instructions");
        // W10-skill: with gate world, live edits are left for places without it and for
        // hot-fixes the person says yes to
        let no_live = edits.find("**In a place with gate world, make no live world edits.**").expect("World edits doesn't say a world place takes no live edits");
        assert!(no_live < edits.find("under Coord claims").unwrap(), "the no-live rule comes after the Coord instructions");
        for words in ["**A place without gate world**", "**A hot-fix the person says yes to:**"] {
            assert!(edits.contains(words), "World edits lacks {words:?}");
        }
        assert!(front.contains("only for places without gate world and for hot-fixes the person says yes to"), "the description doesn't say when live edits are left");
        let retired = edits.split("### Places that retired Coord").nth(1).unwrap().split("\n### ").next().unwrap();
        for words in ["Take no Coord claims and make no live world edits", "Coord stays in the place for hot-fixes", "the person says yes", "gate world adopt <unit> --shared", "`AgentTools.Coord` is not deleted"] {
            assert!(retired.contains(words), "Places that retired Coord lacks {words:?}");
        }
        // setting up a new place: no Coord install where the place retires it from the start
        let setup = skill.split("## Setting up a new place for gate").nth(1).unwrap();
        let line = setup.lines().find(|l| l.contains("scripts/AgentCoord.luau")).unwrap();
        assert!(line.contains("coordRetired"), "{line}");
    }

    #[test]
    fn skill_asks_before_adopting_shared_terrain() {
        // D11: agents propose, the person says yes per range
        let skill = SKILL_FILES[0].1;
        let at: Vec<&str> = skill.lines().filter(|l| l.contains("gate world adopt terrain:")).collect();
        assert!(at.len() >= 4, "{at:?}");
        for l in &at {
            assert!(l.contains("yes"), "no word of the person's yes: {l}");
        }
        assert!(at.iter().any(|l| l.starts_with("9. ")), "rule 9 doesn't name it");
        assert!(at.iter().any(|l| l.contains("Merge the adopt commit into `main`")), "{at:?}");
    }

    #[test]
    fn install_skill_writes_updates_and_keeps_current() {
        let dir = std::env::temp_dir().join(format!("gate-skill-unit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let r = install_skill(&dir).unwrap();
        assert_eq!(r.len(), SKILL_FILES.len());
        assert!(r.iter().all(|(_, w)| *w == Installed::New));
        for (rel, text) in SKILL_FILES {
            assert_eq!(std::fs::read_to_string(dir.join(rel)).unwrap(), *text);
        }
        std::fs::write(dir.join("SKILL.md"), "old").unwrap();
        std::fs::write(dir.join("notes.md"), "mine").unwrap();
        let r = install_skill(&dir).unwrap();
        assert_eq!(r[0].1, Installed::Updated);
        assert!(r[1..].iter().all(|(_, w)| *w == Installed::AlreadyCurrent));
        assert_eq!(std::fs::read_to_string(dir.join("notes.md")).unwrap(), "mine");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod plugin_tests {
    use super::*;

    #[test]
    fn the_plugin_speaks_this_gates_protocol() {
        // serve refuses a plugin whose protocol differs; every fake sends gate::PROTOCOL, so
        // only this reads the plugin's own constant
        let n = plugin_protocol(PLUGIN_SOURCE.as_bytes()).expect("no `local PROTOCOL = N` line in the plugin");
        assert_eq!(n, PROTOCOL, "plugin/Gate.server.luau says PROTOCOL {n}, src/lib.rs PROTOCOL is {PROTOCOL}: bump both");
    }
}

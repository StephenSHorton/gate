//! `gate doctor`: is this computer ready for gate? Read-only checks of Studio, its sign-in, the
//! Gate plugin, gate's own sign-in or API key, the hidden-Studio budget and free RAM, the serve,
//! and the other plugins in Studio's Plugins folder.
//!
//! The checks change nothing and never read a secret: the sign-in and API key are checked for
//! presence only (`~/.gate/.env` is never opened, no token is loaded or refreshed, credential
//! store entries are asked for their attributes), and no value is ever printed.
//!
//! `gate doctor --fix` ([`fix`], roadmap D20 (b)) changes three things and deletes nothing: it
//! moves the plugins [`check_plugins`] flags as in the way (Rojo's, JestRobloxRunner) out of
//! Studio's Plugins folder into `~/.gate/plugins-moved/<UTC time>/` (with a `moved.json` naming
//! where each came from), and writes the Gate plugin (`gate plugin install`) when it is missing
//! or stale ([`PluginState`]); a newer gate's plugin is left alone; and it moves the
//! auto-recovery files ended copies left in Studio's AutoSaves folder ([`check_recovery`]) into
//! `~/.gate/recovery-moved/<UTC time>/` ([`fix_recovery`]), where [`recovery::prune`] deletes them
//! after [`recovery::KEEP_DAYS`] days without changes. Anything gate doesn't know stays where
//! it is. Every move is printed with how to move it back, so agents may run it.
//!
//! [`gather`] reads the computer into [`Inputs`]; [`checks`] is pure over them, so tests feed
//! scratch folders and fake answers. [`fix`], [`fix_recovery`] and [`run`] take their folders as arguments: only
//! `main` names the real ones.

use crate::recovery::{self, Leftovers};
use crate::runner::{self, Budget};
use crate::studio_log::{self, sign_in_of, SignIn};
use serde::Serialize;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// How a check came out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Level {
    Ok,
    /// Worth knowing, but gate can work: doesn't fail `gate doctor`.
    Warn,
    /// Gate can't do its work until it is fixed: `gate doctor` exits 1.
    Fail,
}

/// One check: what it found and, unless it is fine, what to do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Check {
    pub name: &'static str,
    /// Not failed (a warning is still `ok`).
    pub ok: bool,
    pub level: Level,
    pub detail: String,
    pub fix: Option<String>,
    /// Extra facts for agents (the log file read, the plugin list, the budget numbers).
    #[serde(skip_serializing_if = "Value::is_null")]
    pub data: Value,
}

fn check(name: &'static str, level: Level, detail: impl Into<String>, fix: Option<String>) -> Check {
    Check { name, ok: level != Level::Fail, level, detail: detail.into(), fix, data: Value::Null }
}

impl Check {
    fn with(mut self, data: Value) -> Check {
        self.data = data;
        self
    }
}

/// gate's own Roblox access, as presence only.
#[derive(Debug, Clone)]
pub struct Creds {
    /// Where a sign-in is stored, if one is; Err when the credential store couldn't be asked.
    pub signed_in: Result<Option<String>, String>,
    /// `ROBLOX_API_KEY` is set and not empty in this process's environment.
    pub env_key: bool,
    /// `~/.gate/.env`, when that file exists (never opened: it may hold a key).
    pub dotenv: Option<PathBuf>,
    /// The `gate-opencloud` credential exists.
    pub key_credential: Result<bool, String>,
}

impl Default for Creds {
    fn default() -> Self {
        Creds { signed_in: Ok(None), env_key: false, dotenv: None, key_credential: Ok(false) }
    }
}

/// Where Studio's auto-recovery files are, and the Studios running now.
#[derive(Debug, Clone)]
pub struct AutoSaves {
    /// None when gate knows no such folder here.
    pub dir: Option<PathBuf>,
    /// [`recovery::studio_lines`].
    pub studios: Result<Vec<String>, String>,
    /// This gate home's copies whose lock says a Studio has them open ([`recovery::open_copies`]).
    pub open: Result<Vec<String>, String>,
}

impl AutoSaves {
    /// This computer's, for the gate home `home`.
    pub fn here(home: &Path) -> AutoSaves {
        AutoSaves { dir: recovery::autosaves_here(home), studios: recovery::studio_lines(None), open: recovery::open_copies(home) }
    }

    /// The copies' files in the folder: None when there is no folder to look in.
    fn leftovers(&self) -> Option<Result<Leftovers, String>> {
        let dir = self.dir.as_ref()?;
        Some(match (&self.studios, &self.open) {
            (Ok(lines), Ok(open)) => recovery::leftovers(dir, lines, open),
            (Err(e), _) | (_, Err(e)) => Err(format!("can't tell which copies a Studio has open ({e})")),
        })
    }
}

/// Everything the checks look at.
pub struct Inputs {
    pub studio_exe: Result<PathBuf, String>,
    /// gate's copies of the Studio app (macOS only: `None` elsewhere).
    pub app_copies: Option<Result<Vec<AppCopy>, String>>,
    /// Studio's log folder.
    pub logs_dir: Option<PathBuf>,
    /// Studio's local Plugins folder.
    pub plugins_dir: Result<PathBuf, String>,
    pub autosaves: AutoSaves,
    pub creds: Creds,
    /// The budget from `~/.gate/budget.json` over the defaults, or why it can't be read.
    pub budget: Result<Budget, String>,
    pub free_ram_mb: Result<u64, String>,
    pub port: u16,
    /// `GET /gate/status` on `port`: the answer's status and body, or why nothing answered.
    pub serve: Result<(u16, Value), String>,
    /// gate's own Studio folder (`studio_dir::root`) and the version folders in it: None where
    /// copies aren't muted (not Windows, or `GATE_STUDIO_EXE` names a stand-in).
    pub studio_folder: Option<(PathBuf, Result<Vec<String>, String>)>,
}

/// Every check, in the order `gate doctor` prints them.
pub fn checks(i: &Inputs) -> Vec<Check> {
    let serve = serve_status(i);
    vec![
        check_studio(&i.studio_exe, i.app_copies.as_ref()),
        check_studio_sign_in(i.logs_dir.as_deref(), serve),
        check_gate_plugin(&i.plugins_dir),
        check_credentials(&i.creds),
        check_budget(&i.budget, &i.free_ram_mb, serve.as_ref().and_then(|v| v.get("budget")).filter(|b| !b.is_null())),
        check_serve(i.port, &i.serve),
        check_plugins(&i.plugins_dir),
        check_recovery(&i.autosaves),
        check_sound(i.studio_folder.as_ref(), serve.and_then(|v| v.get("copies"))),
    ]
}

/// The whole answer: `{ok, checks, exitCode}`; exit 1 when any check failed.
pub fn report(checks: &[Check]) -> (i32, Value) {
    let ok = checks.iter().all(|c| c.ok);
    let code = if ok { 0 } else { 1 };
    (code, json!({"ok": ok, "checks": checks, "exitCode": code}))
}

/// The answer after `--fix` (`checks` read after the fix): [`report`] plus `fixed`; exit 1 also
/// when a fix step failed.
pub fn report_fixed(checks: &[Check], fixed: &Fixed) -> (i32, Value) {
    let (code, mut v) = report(checks);
    let code = if fixed.errors.is_empty() { code } else { 1 };
    v["ok"] = json!(code == 0);
    v["exitCode"] = json!(code);
    v["fixed"] = json!(fixed);
    (code, v)
}

/// The checks as text, one line each, with the fix under it.
pub fn text(checks: &[Check]) -> String {
    let mut out = String::new();
    for c in checks {
        let tag = match c.level {
            Level::Ok => "ok  ",
            Level::Warn => "warn",
            Level::Fail => "FAIL",
        };
        out += &format!("{tag}  {:<13} {}\n", c.name, c.detail);
        if let Some(f) = &c.fix {
            out += &format!("      {:<13} fix: {f}\n", "");
        }
    }
    out
}

fn serve_status(i: &Inputs) -> Option<&Value> {
    match &i.serve {
        Ok((200, v)) if v.get("gate").is_some() => Some(v),
        _ => None,
    }
}

// ---------------------------------------------------------------------------------------------
// The checks

/// One of gate's own copies of the Studio app on a Mac (`~/.gate/studio-apps/<version>`, made
/// by `gate-mac`'s `app_copy`), as its `copy.json` notes say.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppCopy {
    pub version: String,
    /// The copy's folder.
    pub dir: PathBuf,
    /// Why the guard refused it for good (it became the default app for places), if it did.
    pub refused: Option<String>,
}

/// gate's copies of the Studio app in `root` (`~/.gate/studio-apps`), from their notes only:
/// none when the folder isn't there (gate makes a copy at the first launch). A refusal by gate
/// 1.3.0 (notes without `after`) isn't one: that copy is made again. Pure over the folder.
pub fn app_copies(root: &Path) -> Result<Vec<AppCopy>, String> {
    let entries = match std::fs::read_dir(root) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(format!("can't read {}: {e}", root.display())),
    };
    let mut out = vec![];
    for e in entries.flatten() {
        let dir = e.path();
        if e.file_name().to_string_lossy().starts_with(".new-") {
            continue; // a copy being made
        }
        let notes = dir.join("copy.json");
        let Ok(bytes) = std::fs::read(&notes) else { continue };
        let v: Value = serde_json::from_slice(&bytes).map_err(|e| format!("{} is damaged ({e}): delete {} to have gate make the copy again", notes.display(), dir.display()))?;
        let version = v.get("version").and_then(Value::as_str).unwrap_or_default().to_string();
        let after = v.get("after").and_then(Value::as_array).is_some_and(|a| !a.is_empty());
        let refused = v.pointer("/guard/refused/why").and_then(Value::as_str).filter(|_| after).map(str::to_string);
        out.push(AppCopy { version, dir, refused });
    }
    out.sort_by(|a, b| a.version.cmp(&b.version));
    Ok(out)
}

/// The Studio gate would start. On a Mac (`copies` given) a real Studio starts only from gate's
/// own copy of that app: the copies are listed, and one the guard refused warns, since gate
/// starts nothing from it while its version is the installed one. The installed version isn't
/// read here, so a missing or older copy is fine: gate makes the copy at the next launch.
pub fn check_studio(exe: &Result<PathBuf, String>, copies: Option<&Result<Vec<AppCopy>, String>>) -> Check {
    const NAME: &str = "studio";
    let p = match exe {
        Ok(p) if p.is_file() => p,
        Ok(p) => {
            return check(
                NAME,
                Level::Fail,
                format!("{} doesn't exist", p.display()),
                Some(format!("install Roblox Studio and open it once, or unset {} if it points somewhere old", crate::studios::STUDIO_EXE_ENV)),
            )
        }
        Err(e) => return check(NAME, Level::Fail, e.clone(), Some("install Roblox Studio and open it once".into())),
    };
    let Some(copies) = copies else {
        return check(NAME, Level::Ok, p.display().to_string(), None);
    };
    match copies {
        Err(e) => check(NAME, Level::Warn, format!("{}; gate's copies of the app: {e}", p.display()), Some("delete the damaged copy's folder; gate makes it again at the next launch".into())),
        Ok(list) => {
            let data = json!({"appCopies": list});
            let refused: Vec<&AppCopy> = list.iter().filter(|c| c.refused.is_some()).collect();
            if let Some(r) = refused.first() {
                let why = r.refused.as_deref().unwrap_or_default();
                let said = refused.iter().map(|c| c.version.as_str()).collect::<Vec<_>>().join(", ");
                return check(
                    NAME,
                    Level::Warn,
                    format!("{}; gate refused its copy of Studio {said} ({why}): no hidden Studio starts from that version", p.display()),
                    Some(format!("make Roblox Studio in /Applications the app for places again, then delete {} to let gate try again", r.dir.display())),
                )
                .with(data);
            }
            let have = if list.is_empty() { "none yet, made at the first launch".to_string() } else { list.iter().map(|c| c.version.as_str()).collect::<Vec<_>>().join(", ") };
            check(NAME, Level::Ok, format!("{}; gate's copies of the app: {have}", p.display()), None).with(data)
        }
    }
}

/// The newest Studio log in `dir` (not the player's `_Player_` ones), by modified time.
pub fn newest_studio_log(dir: &Path) -> Option<(PathBuf, SystemTime)> {
    std::fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .filter(|e| e.path().extension().is_some_and(|x| x.eq_ignore_ascii_case("log")))
        .filter(|e| !e.file_name().to_string_lossy().contains("_Player_"))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .max_by_key(|(m, _)| *m)
        .map(|(m, p)| (p, m))
}

/// Whether the newest Studio log shows a signed-in Studio. A serve that stopped a hidden
/// Studio at the sign-in page (`signedOut` in its status) says so first. Only the sign-in markers
/// are looked for in the log (`studio_log::sign_in_of`); no line of it is printed.
pub fn check_studio_sign_in(logs: Option<&Path>, serve: Option<&Value>) -> Check {
    const NAME: &str = "studioSignIn";
    let sign_in = "open Roblox Studio yourself and sign in (hidden Studios share that sign-in)".to_string();
    // The serve saw a hidden Studio at the sign-in page and no sign-in since.
    if let Some(out) = serve.map(|v| &v["signedOut"]).filter(|o| o.is_object()) {
        return check(NAME, Level::Fail, out["message"].as_str().unwrap_or(crate::studios::SIGNED_OUT), Some(sign_in)).with(json!({"signedOut": out}));
    }
    let Some(dir) = logs else {
        return check(NAME, Level::Warn, "can't tell: no Studio log folder (LOCALAPPDATA isn't set)", Some(format!("set {} to Studio's log folder", crate::studios::STUDIO_LOGS_ENV)));
    };
    let Some((log, modified)) = newest_studio_log(dir) else {
        return check(NAME, Level::Warn, format!("can't tell: no Studio log in {}", dir.display()), Some("open Roblox Studio once and sign in".into()));
    };
    let Some(text) = studio_log::read(&log) else {
        return check(NAME, Level::Warn, format!("can't tell: can't read {}", log.display()), None);
    };
    let age = SystemTime::now().duration_since(modified).unwrap_or(Duration::ZERO).as_secs();
    let name = log.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let data = json!({"log": log.display().to_string(), "ageSecs": age});
    let said = format!("the newest Studio log ({name}, written {} ago)", ago(age));
    match sign_in_of(&text) {
        SignIn::Yes => check(NAME, Level::Ok, format!("{said} shows Studio signed in"), None),
        SignIn::SignedOut => check(NAME, Level::Fail, format!("{}: {said} shows the sign-in page", crate::studios::SIGNED_OUT), Some(sign_in)),
        SignIn::No => check(NAME, Level::Warn, format!("{said} shows no sign-in yet (a Studio still starting, or signed out)"), Some(sign_in)),
        SignIn::Unknown => check(NAME, Level::Warn, format!("can't tell: {said} has no sign-in line"), None),
    }
    .with(data)
}

fn ago(secs: u64) -> String {
    match secs {
        0..=119 => format!("{secs} s"),
        120..=7199 => format!("{} min", secs / 60),
        _ => format!("{} h", secs / 3600),
    }
}

/// What the Gate plugin in Studio's Plugins folder is to this gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginState {
    /// Byte for byte this gate's.
    Current,
    Missing,
    /// Another gate's that speaks this gate's protocol or an older one (or names none): this gate
    /// may replace it. A newer gate's plugin with the same protocol can't be told apart from an
    /// older one, and is replaced too; serve speaks with either.
    Stale,
    /// A newer gate's: it speaks this protocol (a higher one). Never replaced by `--fix`.
    Newer(u64),
}

/// Reads `dir`'s Gate plugin into a [`PluginState`] (one place, so the check and `--fix` agree).
pub fn plugin_state(dir: &Path) -> Result<PluginState, std::io::Error> {
    match std::fs::read(dir.join(crate::PLUGIN_FILE)) {
        Ok(b) if b == crate::PLUGIN_SOURCE.as_bytes() => Ok(PluginState::Current),
        Ok(b) => Ok(match crate::plugin_protocol(&b) {
            Some(p) if p > crate::PROTOCOL => PluginState::Newer(p),
            _ => PluginState::Stale,
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(PluginState::Missing),
        Err(e) => Err(e),
    }
}

/// What to do about a newer gate's plugin, for the check and `--fix`.
fn newer_plugin_fix() -> String {
    format!(
        "run the newer gate (this one is {}): update this gate, or run gate plugin install only if you mean to go back to this gate's older plugin",
        env!("CARGO_PKG_VERSION")
    )
}

/// The Gate plugin in Studio's Plugins folder is this gate's.
pub fn check_gate_plugin(dir: &Result<PathBuf, String>) -> Check {
    const NAME: &str = "gatePlugin";
    let install = Some("gate plugin install (or gate doctor --fix), then restart any open Studio".to_string());
    let dir = match dir {
        Ok(d) => d,
        Err(e) => return check(NAME, Level::Fail, e.clone(), None),
    };
    let file = dir.join(crate::PLUGIN_FILE);
    let (version, protocol) = (env!("CARGO_PKG_VERSION"), crate::PROTOCOL);
    match plugin_state(dir) {
        Ok(PluginState::Current) => check(NAME, Level::Ok, format!("{} is this gate's ({version})", file.display()), None),
        Ok(PluginState::Stale) => check(NAME, Level::Fail, format!("{} is another gate's plugin (not {version}'s; protocol {protocol} or older)", file.display()), install),
        Ok(PluginState::Newer(p)) => check(
            NAME,
            Level::Fail,
            format!("{} is a newer gate's plugin (protocol {p}; gate {version} speaks {protocol})", file.display()),
            Some(newer_plugin_fix()),
        ),
        Ok(PluginState::Missing) => check(NAME, Level::Fail, format!("no Gate plugin: {} is missing", file.display()), install),
        Err(e) => check(NAME, Level::Fail, format!("can't read {} ({e})", file.display()), None),
    }
}

/// gate can download places: a sign-in or an API key is there. Presence only.
pub fn check_credentials(c: &Creds) -> Check {
    const NAME: &str = "signIn";
    let mut keys: Vec<&str> = vec![];
    if c.env_key {
        keys.push("ROBLOX_API_KEY environment variable");
    }
    if matches!(c.key_credential, Ok(true)) {
        keys.push("credential gate-opencloud");
    }
    let data = json!({
        "signedIn": matches!(c.signed_in, Ok(Some(_))),
        "envKey": c.env_key,
        "keyCredential": matches!(c.key_credential, Ok(true)),
        "dotenv": c.dotenv.as_ref().map(|p| p.display().to_string()),
    });
    let notes = credential_notes(c.signed_in.as_ref().err().map(String::as_str), c.key_credential.as_ref().err().map(String::as_str));
    let tail = |s: String| if notes.is_empty() { s } else { format!("{s} ({})", notes.join("; ")) };
    let out = if let Ok(Some(at)) = &c.signed_in {
        let also = if keys.is_empty() { String::new() } else { format!("; API key also in the {}", keys.join(" and ")) };
        check(NAME, Level::Ok, tail(format!("a gate sign-in is stored in {at}{also} (not checked with Roblox: gate whoami does)")), None)
    } else if !keys.is_empty() {
        check(NAME, Level::Ok, tail(format!("no gate sign-in; an API key is in the {}", keys.join(" and "))), None)
    } else if matches!(&c.signed_in, Err(e) if e == crate::auth::MAC_KEYCHAIN_UNASKED) {
        check(NAME, Level::Warn, tail("no API key found, and the sign-in store couldn't be checked".into()), Some("gate whoami checks the sign-in; gate login signs in".into()))
    } else if let Some(p) = &c.dotenv {
        check(
            NAME,
            Level::Warn,
            tail(format!("no gate sign-in and no API key found; {} exists (doctor doesn't read it: it may hold ROBLOX_API_KEY)", p.display())),
            Some("gate whoami says whether gate has a key there; gate login signs in".into()),
        )
    } else {
        check(NAME, Level::Fail, tail("no gate sign-in and no API key".into()), Some("gate login (signs in with Roblox in the browser), or set ROBLOX_API_KEY".into()))
    };
    out.with(data)
}

/// The bracketed notes of the signIn check for the credential stores that couldn't be asked.
/// The same reason for both (macOS's `MAC_KEYCHAIN_UNASKED`) is said once.
pub fn credential_notes(signed_in: Option<&str>, key_credential: Option<&str>) -> Vec<String> {
    match (signed_in, key_credential) {
        (Some(a), Some(b)) if a == b && a == crate::auth::MAC_KEYCHAIN_UNASKED => vec![a.to_string()],
        (Some(a), Some(b)) if a == b => vec![format!("the sign-in store and credential gate-opencloud couldn't be asked: {a}")],
        (a, b) => {
            let mut notes = vec![];
            if let Some(e) = a {
                notes.push(format!("the sign-in store couldn't be asked: {e}"));
            }
            if let Some(e) = b {
                notes.push(format!("credential gate-opencloud couldn't be asked: {e}"));
            }
            notes
        }
    }
}

/// The hidden-Studio budget is valid and RAM has room for one more Studio. With a serve that
/// runs copies, its own numbers (held Studios, `ramAlarm`); else this gate's from free RAM.
pub fn check_budget(budget: &Result<Budget, String>, free: &Result<u64, String>, serve_budget: Option<&Value>) -> Check {
    const NAME: &str = "budget";
    let b = match budget {
        Ok(b) => b,
        Err(e) => return check(NAME, Level::Fail, e.clone(), Some("fix ~/.gate/budget.json or delete it (the defaults then apply)".into())),
    };
    if let Some(sb) = serve_budget {
        let n = |k: &str| sb[k].as_u64();
        let free_mb = n("freeRamMb");
        let detail = format!(
            "serve: {} of {} copy Studios, {} test Studios, {} MB free RAM, RAM for {} more hidden Studios",
            n("studios").unwrap_or(0),
            n("maxStudios").unwrap_or(0),
            n("testStudios").unwrap_or(0),
            free_mb.map(|m| m.to_string()).unwrap_or_else(|| "?".into()),
            n("fitsTests").map(|m| m.to_string()).unwrap_or_else(|| "?".into()),
        );
        let level = if !sb["ramAlarm"].is_null() {
            Level::Fail
        } else if n("fitsTests") == Some(0) {
            Level::Warn
        } else {
            Level::Ok
        };
        let fix = match level {
            Level::Fail => Some(format!("{}. Stop copies you're done with (gate studio down <id>) or close other programs", sb["ramAlarm"]["message"].as_str().unwrap_or("RAM is low"))),
            Level::Warn => Some("no RAM for another hidden Studio now: stop a copy you're done with (gate studio down <id>) or close other programs".into()),
            Level::Ok => None,
        };
        return check(NAME, level, detail, fix).with(sb.clone());
    }
    let free_mb = match free {
        Ok(f) => *f,
        Err(e) => return check(NAME, Level::Warn, format!("can't read free RAM: {e}"), None),
    };
    let room = runner::room(b, free_mb, &[]);
    let data = crate::studios::budget_json(b, 0, 0, Some(room));
    let detail = format!("{free_mb} MB free RAM, room for {} hidden Studios of about {} MB (maxStudios {})", room.fit_ram, room.per_studio_mb, b.max_studios);
    match runner::admit_ram(&room) {
        Ok(()) => check(NAME, Level::Ok, detail, None),
        Err(r) => check(NAME, Level::Warn, detail, Some(r.error)),
    }
    .with(data)
}

/// A gate serve answers on the port, and is this gate's version.
pub fn check_serve(port: u16, serve: &Result<(u16, Value), String>) -> Check {
    const NAME: &str = "serve";
    let start = "start one in the project folder: gate serve --project default.project.json (push, test, copies and land need it)".to_string();
    match serve {
        Err(e) => check(NAME, Level::Warn, format!("no gate serve on 127.0.0.1:{port} ({e})"), Some(start)),
        Ok((200, v)) if v.get("gate").is_some() => {
            let theirs = v["gate"].as_str().unwrap_or("?");
            let mine = env!("CARGO_PKG_VERSION");
            let data = json!({"gate": theirs, "protocol": v["protocol"], "connected": v["connected"]});
            let connected = if v["connected"] == json!(true) { "a Studio connected" } else { "no Studio connected" };
            if theirs != mine || v["protocol"].as_u64() != Some(crate::PROTOCOL) {
                check(
                    NAME,
                    Level::Warn,
                    format!("gate serve {theirs} (protocol {}) on 127.0.0.1:{port}, {connected}; this gate is {mine} (protocol {})", v["protocol"], crate::PROTOCOL),
                    Some("restart serve with this gate: gate serve stop --handover, then gate serve".into()),
                )
            } else {
                check(NAME, Level::Ok, format!("gate serve {theirs} on 127.0.0.1:{port}, {connected}"), None)
            }
            .with(data)
        }
        Ok((code, _)) => check(NAME, Level::Warn, format!("something on 127.0.0.1:{port} answered {code}, not a gate serve"), Some(format!("{start}, or pass --port"))),
    }
}

/// What gate knows about a plugin file in Studio's Plugins folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginKind {
    /// The Gate plugin.
    Gate,
    /// Known harmless (Studio MCP's plugin).
    Harmless,
    /// Known to get in the way of hidden Studios (Rojo's managed plugin, JestRobloxRunner):
    /// they poll ports and add boot time.
    InTheWay,
    Unknown,
}

/// Name prefixes (lowercase) of plugins gate knows.
const KNOWN_PLUGINS: &[(&str, PluginKind)] =
    &[("gate.lua", PluginKind::Gate), ("mcpstudioplugin", PluginKind::Harmless), ("rojo", PluginKind::InTheWay), ("jestrobloxrunner", PluginKind::InTheWay)];

/// What `name` (a Plugins folder entry) is. Pure.
pub fn plugin_kind(name: &str) -> PluginKind {
    let low = name.to_ascii_lowercase();
    KNOWN_PLUGINS.iter().find(|(p, _)| low.starts_with(p)).map(|(_, k)| *k).unwrap_or(PluginKind::Unknown)
}

/// Lists Studio's Plugins folder: hidden Studios load every plugin there. Flags the ones known
/// to get in the way and any gate doesn't know.
pub fn check_plugins(dir: &Result<PathBuf, String>) -> Check {
    const NAME: &str = "plugins";
    let dir = match dir {
        Ok(d) => d,
        Err(e) => return check(NAME, Level::Warn, e.clone(), None),
    };
    let names = match plugin_names(dir) {
        Ok(n) => n,
        Err(e) => return check(NAME, Level::Warn, e, None),
    };
    let of = |k: PluginKind| names.iter().filter(|n| plugin_kind(n) == k).cloned().collect::<Vec<_>>();
    let (in_the_way, unknown) = (of(PluginKind::InTheWay), of(PluginKind::Unknown));
    let data = json!({"folder": dir.display().to_string(), "plugins": names, "inTheWay": in_the_way, "unknown": unknown});
    let mut said = vec![];
    if !in_the_way.is_empty() {
        said.push(format!("{}: these poll ports and slow every hidden Studio's boot", in_the_way.join(", ")));
    }
    if !unknown.is_empty() {
        said.push(format!("unknown to gate (every hidden Studio loads them too): {}", unknown.join(", ")));
    }
    if said.is_empty() {
        return check(NAME, Level::Ok, format!("{} plugin(s) in {}, none in the way", names.len(), dir.display()), None).with(data);
    }
    let fix = if in_the_way.is_empty() {
        "remove any you don't use from that folder".to_string()
    } else {
        format!(
            "if you don't use them: gate doctor --fix moves {} out of {} into {} (nothing is deleted; it prints how to move them back)",
            in_the_way.join(" and "),
            dir.display(),
            MOVED_DIR_SAID
        )
    };
    check(NAME, Level::Warn, said.join("; "), Some(fix)).with(data)
}

/// The auto-recovery files copies left in Studio's AutoSaves folder: gate moves a copy's away when
/// its Studio ends, so these are from an older gate, or from Studios that ended with their serve. The
/// person's own Studio may offer to recover them.
pub fn check_recovery(a: &AutoSaves) -> Check {
    const NAME: &str = "recoveryFiles";
    let (Some(found), Some(dir)) = (a.leftovers(), &a.dir) else {
        return check(NAME, Level::Ok, "no folder of Studio's auto-recovery files is known here", None);
    };
    let l = match found {
        Ok(l) => l,
        Err(e) => return check(NAME, Level::Warn, e, None),
    };
    let names = |f: &[recovery::Found]| f.iter().map(|f| f.name.clone()).collect::<Vec<_>>();
    let data = json!({"folder": dir.display().to_string(), "left": names(&l.left), "inUse": names(&l.held), "notGates": names(&l.other)});
    let not_gates = match l.other.len() {
        0 => String::new(),
        n => format!("; {n} named like a copy's without its mark, left alone"),
    };
    if l.left.is_empty() {
        return check(NAME, Level::Ok, format!("no auto-recovery files of ended copies in {}{not_gates}", dir.display()), None).with(data);
    }
    let detail = format!("{} auto-recovery files of ended copies in {} (Studio may offer to recover them){not_gates}", l.left.len(), dir.display());
    let fix = format!("gate doctor --fix moves them into {RECOVERY_DIR_SAID} (it prints how to move them back; gate deletes them there after {} days without changes)", recovery::KEEP_DAYS);
    check(NAME, Level::Warn, detail, Some(fix)).with(data)
}

/// Whether hidden copies are muted (design "Sound"): on Windows they start from gate's own Studio
/// folder and serve mutes them; a running copy that isn't muted warns, with serve's reason.
/// `copies`: the running serve's copies (`gate status`), when one answered.
pub fn check_sound(folder: Option<&(PathBuf, Result<Vec<String>, String>)>, copies: Option<&Value>) -> Check {
    const NAME: &str = "sound";
    let Some((root, versions)) = folder else {
        let why = if cfg!(windows) { "GATE_STUDIO_EXE names a stand-in Studio" } else { "gate mutes copies on Windows only" };
        return check(NAME, Level::Ok, format!("copies aren't muted here ({why}): a copy can be heard if its game plays sound"), None);
    };
    let versions = match versions {
        Ok(v) => v.clone(),
        Err(e) => return check(NAME, Level::Warn, format!("can't read gate's own Studio folder {} ({e})", root.display()), None),
    };
    let rows: Vec<&Value> = copies.and_then(Value::as_array).into_iter().flatten().filter(|c| c["sound"].is_string()).collect();
    let data = json!({
        "folder": root.display().to_string(), "versions": versions,
        "copies": rows.iter().map(|c| json!({"id": c["id"], "sound": c["sound"], "soundNote": c["soundNote"]})).collect::<Vec<_>>(),
    });
    let made = if versions.is_empty() { "made at the next copy start".to_string() } else { format!("for {}", versions.join(", ")) };
    let count = |s: &str| rows.iter().filter(|c| c["sound"] == s).count();
    let loud: Vec<String> = rows
        .iter()
        .filter(|c| c["sound"] == "notMuted")
        .map(|c| format!("{}: {}", c["id"].as_str().unwrap_or("?"), c["soundNote"].as_str().unwrap_or("?")))
        .collect();
    let running = match rows.len() {
        0 => String::new(),
        _ => format!("; running: {} muted, {} not muted yet (no audio), {} with sound (--sound), {} NOT muted", count("muted"), count("pending"), count("on"), loud.len()),
    };
    let detail = format!("copies start muted from gate's own Studio folder {} ({made}){running}", root.display());
    if loud.is_empty() {
        return check(NAME, Level::Ok, detail, None).with(data);
    }
    let fix = format!(
        "{}. gate studio down <id>, then gate studio up <id> starts it again; serve's log says more (gate status)",
        loud.join("; ")
    );
    check(NAME, Level::Warn, detail, Some(fix)).with(data)
}

/// The version folders in gate's own Studio folder `root` that hold gate's notes; none when it
/// isn't there yet.
pub fn studio_versions(root: &Path) -> Result<Vec<String>, String> {
    let entries = match std::fs::read_dir(root) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(e.to_string()),
    };
    let mut out: Vec<String> = entries
        .flatten()
        .filter(|e| e.path().join(crate::studio_dir::NOTES).is_file())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    out.sort();
    Ok(out)
}

/// The entries of Studio's Plugins folder `dir`, sorted; none when it isn't there.
fn plugin_names(dir: &Path) -> Result<Vec<String>, String> {
    let mut names: Vec<String> = match std::fs::read_dir(dir) {
        Ok(rd) => rd.filter_map(Result::ok).map(|e| e.file_name().to_string_lossy().into_owned()).collect(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => vec![],
        Err(e) => return Err(format!("can't list {} ({e})", dir.display())),
    };
    names.sort();
    Ok(names)
}

// ---------------------------------------------------------------------------------------------
// --fix

/// `~/.gate/plugins-moved`, where `--fix` moves plugins to, as messages name it.
const MOVED_DIR_SAID: &str = "~/.gate/plugins-moved";
/// Its folder under `~/.gate`.
pub const MOVED_DIR: &str = "plugins-moved";
/// The note `--fix` leaves in each backup folder: what came from where.
pub const MOVED_NOTE: &str = "moved.json";

/// `~/.gate/recovery-moved`, where copies' auto-recovery files are moved to, as messages name it.
const RECOVERY_DIR_SAID: &str = "~/.gate/recovery-moved";
/// Its folder under `~/.gate`.
pub const RECOVERY_DIR: &str = "recovery-moved";

/// One file `--fix` moved: a plugin out of the Plugins folder, or a copy's auto-recovery file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Moved {
    pub name: String,
    pub from: PathBuf,
    pub to: PathBuf,
    /// A command that moves it back (PowerShell on Windows, sh on a Mac).
    pub restore: String,
}

/// The Gate plugin `--fix` replaced: where it is kept, and the command that puts it back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PluginBackup {
    pub file: PathBuf,
    pub restore: String,
}

/// What `gate doctor --fix` did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Fixed {
    /// Plugins.
    pub moved: Vec<Moved>,
    /// The folder they went to, when anything moved.
    pub backup: Option<PathBuf>,
    /// Auto-recovery files of ended copies.
    pub recovery: Vec<Moved>,
    /// The folder those went to, when anything moved.
    pub recovery_backup: Option<PathBuf>,
    /// The Gate plugin written: `new` or `updated` (it was stale); null when it already was this
    /// gate's, or was a newer gate's (left alone, with an entry in `errors`).
    pub plugin: Option<&'static str>,
    /// The stale plugin it replaced, kept in `~/.gate/plugin-backup` (as `gate plugin install`
    /// keeps it); null when nothing was replaced.
    pub plugin_backup: Option<PluginBackup>,
    /// Steps that didn't work, each saying what to do; any makes `gate doctor` exit 1.
    pub errors: Vec<String>,
}

/// `gate doctor --fix`: moves every plugin [`plugin_kind`] calls in the way out of `plugins`
/// (Studio's Plugins folder) into a new `home/plugins-moved/<UTC time of now>/`, and writes the
/// Gate plugin there when it is missing or stale (never over a newer gate's). Deletes nothing,
/// overwrites nothing in the backup, makes no backup folder when nothing moves, and leaves every
/// other plugin alone. A move that fails leaves that plugin where it was and says why.
pub fn fix(plugins: &Result<PathBuf, String>, home: &Path, now: u64) -> Fixed {
    let mut out = Fixed::default();
    let dir = match plugins {
        Ok(d) => d,
        Err(e) => {
            out.errors.push(format!("can't find Studio's Plugins folder: {e}"));
            return out;
        }
    };
    match plugin_names(dir) {
        Err(e) => out.errors.push(e),
        Ok(names) => {
            let in_the_way: Vec<String> = names.into_iter().filter(|n| plugin_kind(n) == PluginKind::InTheWay).collect();
            if !in_the_way.is_empty() {
                (out.moved, out.backup) = move_out(dir, &in_the_way, &home.join(MOVED_DIR), now, false, &mut out.errors);
            }
        }
    }
    match plugin_state(dir) {
        Ok(PluginState::Current) => {}
        Ok(PluginState::Newer(p)) => out.errors.push(format!(
            "left {} alone: it is a newer gate's plugin (protocol {p}, this gate speaks {}); {}",
            dir.join(crate::PLUGIN_FILE).display(),
            crate::PROTOCOL,
            newer_plugin_fix()
        )),
        // missing, stale, or unreadable (the write then says why it can't)
        Ok(PluginState::Missing | PluginState::Stale) | Err(_) => match crate::install_plugin(dir, Some(&home.join(crate::PLUGIN_BACKUP_DIR)), now) {
            Ok(i) => {
                out.plugin = match i.what {
                    crate::Installed::New => Some("new"),
                    crate::Installed::Updated => Some("updated"),
                    crate::Installed::AlreadyCurrent => None,
                };
                out.plugin_backup = i.backup.map(|b| PluginBackup { restore: crate::plugin_restore_command(&b, &i.file), file: b });
            }
            Err(e) if e.contains("left as it was") => out.errors.push(format!("didn't replace the stale Gate plugin: {e}")),
            Err(e) => out.errors.push(format!("couldn't write the Gate plugin ({e}): close Studio and run gate plugin install")),
        },
    }
    out
}

/// `gate doctor --fix`: moves the auto-recovery files ended copies left ([`check_recovery`]'s
/// `left`, and nothing else) into a new `home/recovery-moved/<UTC time of now>/`. Deletes nothing.
pub fn fix_recovery(a: &AutoSaves, home: &Path, now: u64, out: &mut Fixed) {
    let (Some(found), Some(dir)) = (a.leftovers(), &a.dir) else { return };
    match found {
        Ok(l) if l.left.is_empty() => {}
        Ok(l) => {
            let names: Vec<String> = l.left.into_iter().map(|f| f.name).collect();
            (out.recovery, out.recovery_backup) = move_out(dir, &names, &home.join(RECOVERY_DIR), now, false, &mut out.errors);
        }
        Err(e) => out.errors.push(format!("left the auto-recovery files in {}: {e}", dir.display())),
    }
}

/// A new backup folder under `root` named for `now`, made here (a second run in the same second
/// gets `-2`, `-3`...).
fn new_backup(root: &Path, now: u64) -> Result<PathBuf, String> {
    std::fs::create_dir_all(root).map_err(|e| format!("can't make {} ({e})", root.display()))?;
    let stamp = crate::auth::iso(now).replace(['-', ':'], "");
    for n in 1..1000 {
        let d = if n == 1 { root.join(&stamp) } else { root.join(format!("{stamp}-{n}")) };
        match std::fs::create_dir(&d) {
            Ok(()) => return Ok(d),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("can't make {} ({e})", d.display())),
        }
    }
    Err(format!("too many backup folders named {stamp} in {}", root.display()))
}

/// Moves `names` out of `dir` into a new folder under `root`, with a [`MOVED_NOTE`] there. Returns
/// what moved and that folder (none when nothing moved); what didn't is in `errors`. `auto`: gate
/// does it by itself ([`recovery::clear`]), not because someone ran `--fix`; the note says so.
pub(crate) fn move_out(dir: &Path, names: &[String], root: &Path, now: u64, auto: bool, errors: &mut Vec<String>) -> (Vec<Moved>, Option<PathBuf>) {
    let backup = match new_backup(root, now) {
        Ok(b) => b,
        Err(e) => {
            errors.push(format!("moved nothing out of {}: {e}", dir.display()));
            return (vec![], None);
        }
    };
    let mut moved = vec![];
    for name in names {
        let (from, to) = (dir.join(name), backup.join(name));
        match move_entry(&from, &to) {
            Ok(()) => moved.push(Moved { name: name.clone(), restore: restore_command(&to, &from), from, to }),
            Err(e) => errors.push(format!("{name} stays in {}: {e}. Close Studio and run gate doctor --fix", dir.display())),
        }
    }
    if moved.is_empty() {
        let _ = std::fs::remove_dir(&backup);
        return (moved, None);
    }
    let note = json!({"movedAt": crate::auth::iso(now), "by": format!("gate {}{}", env!("CARGO_PKG_VERSION"), if auto { "" } else { " doctor --fix" }), "auto": auto, "moved": moved});
    if let Err(e) = std::fs::write(backup.join(MOVED_NOTE), serde_json::to_vec_pretty(&note).unwrap_or_default()) {
        errors.push(format!("moved files out of {} but couldn't write {} ({e}); they keep their names", dir.display(), backup.join(MOVED_NOTE).display()));
    }
    (moved, Some(backup))
}

/// Moves `from` to `to` (which doesn't exist). A rename; across drives a file is copied, checked
/// byte for byte and only then removed (a copy left behind by a failure is removed, never the
/// original).
fn move_entry(from: &Path, to: &Path) -> Result<(), String> {
    if to.exists() {
        return Err(format!("{} is already there", to.display()));
    }
    let renamed = match std::fs::rename(from, to) {
        Ok(()) => return Ok(()),
        Err(e) => e,
    };
    if !from.is_file() {
        return Err(format!("can't move it ({renamed})"));
    }
    let copied = std::fs::copy(from, to).map_err(|e| format!("can't move it ({renamed}) or copy it ({e})"));
    let same = copied.and_then(|_| match (std::fs::read(from), std::fs::read(to)) {
        (Ok(a), Ok(b)) if a == b => Ok(()),
        _ => Err("its copy didn't match".to_string()),
    });
    let done = same.and_then(|()| std::fs::remove_file(from).map_err(|e| format!("can't remove it after copying ({e})")));
    if done.is_err() {
        let _ = std::fs::remove_file(to);
    }
    done
}

/// A command that moves `to` back to `from`: PowerShell on Windows, sh elsewhere.
pub fn restore_command(to: &Path, from: &Path) -> String {
    if cfg!(windows) {
        let q = |p: &Path| format!("'{}'", p.display().to_string().replace('\'', "''"));
        format!("Move-Item -LiteralPath {} -Destination {}", q(to), q(from))
    } else {
        let q = |p: &Path| format!("'{}'", p.display().to_string().replace('\'', "'\\''"));
        format!("mv -n {} {}", q(to), q(from))
    }
}

/// A command that moves every place file in `from` back to `to`.
fn restore_all_command(from: &Path, to: &Path) -> String {
    if cfg!(windows) {
        let q = |p: &Path| format!("'{}'", p.display().to_string().replace('\'', "''"));
        format!("Get-ChildItem -LiteralPath {} -Filter *.rbxl | Move-Item -Destination {}", q(from), q(to))
    } else {
        let q = |p: &Path| format!("'{}'", p.display().to_string().replace('\'', "'\\''"));
        format!("mv -n {}/*.rbxl {}", q(from), q(to))
    }
}

/// What `--fix` did as text, before the checks.
pub fn fixed_text(f: &Fixed) -> String {
    let mut out = String::new();
    for m in &f.moved {
        out += &format!("moved {}\n  from {}\n  to   {}\n  move it back: {}\n", m.name, m.from.display(), m.to.display(), m.restore);
    }
    if let Some(b) = &f.backup {
        out += &format!("{} in {} lists what moved; restart any open Studio (it loaded its plugins when it started)\n", MOVED_NOTE, b.display());
    }
    match f.plugin {
        Some("new") => out += "installed the Gate plugin; restart any open Studio\n",
        Some(_) => out += "updated the stale Gate plugin to this gate's; restart any open Studio\n",
        None => {}
    }
    if let Some(b) = &f.plugin_backup {
        out += &format!("  kept the old plugin at {}\n  put it back: {}\n", b.file.display(), b.restore);
    }
    if let (Some(b), Some(dir)) = (&f.recovery_backup, f.recovery.first().and_then(|m| m.from.parent())) {
        out += &format!(
            "moved {} auto-recovery files of ended copies\n  from {}\n  to   {}\n  move them back: {}\n  gate deletes them there after {} days without changes\n",
            f.recovery.len(),
            dir.display(),
            b.display(),
            restore_all_command(b, dir),
            recovery::KEEP_DAYS
        );
    }
    if f.moved.is_empty() && f.plugin.is_none() && f.recovery.is_empty() && f.errors.is_empty() {
        out += "nothing to fix: no plugin in the way, the Gate plugin is this gate's, and no ended copy left auto-recovery files\n";
    }
    for e in &f.errors {
        out += &format!("FIX FAILED: {e}\n");
    }
    out + "\n"
}

/// `gate::plugins_dir()` as doctor says it: its reason without `--path` advice (doctor has no
/// `--path`), and what to do instead.
pub fn doctor_plugins_dir(dir: Result<PathBuf, String>) -> Result<PathBuf, String> {
    dir.map_err(|e| {
        let reason = e.strip_suffix(crate::PLUGINS_DIR_PATH_ADVICE).unwrap_or(&e).to_string();
        if reason.contains("isn't set") {
            format!("{reason}: set it, or set GATE_PLUGINS_DIR to Studio's Plugins folder, and run gate doctor again")
        } else {
            format!("{reason}: run gate doctor on the Windows or macOS computer that has Studio, or set GATE_PLUGINS_DIR to Studio's Plugins folder")
        }
    })
}

/// `gate doctor [--fix] [--json]` without the printing: with `fix`, fixes `plugins` (Studio's
/// Plugins folder) and `autosaves` first and only then calls `gather`, so the checks show the computer as it is
/// after the fix. Returns the exit code and what to print on stdout: the JSON answer (with
/// `fixed` only after `--fix`), or the text of the fix followed by the checks.
pub fn run(plugins: &Result<PathBuf, String>, autosaves: &AutoSaves, home: &Path, now: u64, fix_first: bool, json: bool, gather: impl FnOnce() -> Inputs) -> (i32, String) {
    let fixed = fix_first.then(|| {
        let mut f = fix(plugins, home, now);
        fix_recovery(autosaves, home, now, &mut f);
        f
    });
    let checks = checks(&gather());
    let (code, v) = match &fixed {
        Some(f) => report_fixed(&checks, f),
        None => report(&checks),
    };
    if json {
        return (code, format!("{v}\n"));
    }
    let mut out = fixed.as_ref().map(fixed_text).unwrap_or_default();
    out += &text(&checks);
    (code, out)
}

// ---------------------------------------------------------------------------------------------
// Reading this computer

/// Reads an environment variable (`std::env::var_os`, or a fake in tests).
pub type Env<'a> = &'a dyn Fn(&str) -> Option<std::ffi::OsString>;

/// `k` from `env`, an empty value counting as unset (as serve reads `GATE_STUDIO_EXE`).
fn set(env: Env, k: &str) -> Option<std::ffi::OsString> {
    env(k).filter(|v| !v.is_empty())
}

/// The Studio gate would start: `GATE_STUDIO_EXE` when set, else the newest installed one.
pub fn studio_exe(env: Env) -> Result<PathBuf, String> {
    match set(env, crate::studios::STUDIO_EXE_ENV) {
        Some(p) => Ok(PathBuf::from(p)),
        None => runner::studio_exe(),
    }
}

/// gate's Roblox access in `home` (`~/.gate`), presence only: nothing secret is read (the
/// environment's key is only tested for being non-blank; `.env` only for existing). The
/// credential store's answers come in (`auth::sign_in_present`, `auth::key_credential_present`).
pub fn creds(home: &Path, env: Env, signed_in: Result<Option<String>, String>, key_credential: Result<bool, String>) -> Creds {
    Creds {
        signed_in,
        env_key: env("ROBLOX_API_KEY").is_some_and(|v| !v.to_string_lossy().trim().is_empty()),
        dotenv: Some(home.join(".env")).filter(|p| p.is_file()),
        key_credential,
    }
}

/// Reads this computer (`home` is `~/.gate`) and asks the serve on `port`.
pub fn gather(home: &Path, port: u16) -> Inputs {
    let env = |k: &str| std::env::var_os(k);
    let serve = crate::http1::request(port, "GET", "/gate/status", b"", crate::patience(Duration::from_secs(10)))
        .map(|(code, body)| (code, serde_json::from_slice(&body).unwrap_or(Value::Null)))
        .map_err(|e| e.to_string());
    Inputs {
        studio_exe: studio_exe(&env),
        app_copies: cfg!(target_os = "macos").then(|| app_copies(&home.join("studio-apps"))),
        logs_dir: crate::studios::studio_logs_dir(),
        // where `gate plugin install` writes; `GATE_ROBLOX_DIR` is serve's settings folder only
        plugins_dir: doctor_plugins_dir(crate::plugins_dir()),
        autosaves: AutoSaves::here(home),
        creds: creds(home, &env, crate::auth::sign_in_present(home), crate::auth::key_credential_present()),
        budget: crate::studios::Config::load(home).map(|c| c.budget),
        free_ram_mb: runner::free_ram_mb(),
        port,
        serve,
        studio_folder: (cfg!(windows) && set(&env, crate::studios::STUDIO_EXE_ENV).is_none()).then(|| {
            let root = crate::studio_dir::root(home);
            let versions = studio_versions(&root);
            (root, versions)
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    static N: AtomicU32 = AtomicU32::new(0);

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("gate-doctor-{name}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn by<'a>(cs: &'a [Check], name: &str) -> &'a Check {
        cs.iter().find(|c| c.name == name).unwrap_or_else(|| panic!("no check {name}"))
    }

    /// Scratch AutoSaves in `root` (not made), with no Studio running.
    fn autosaves(root: &Path) -> AutoSaves {
        AutoSaves { dir: Some(root.join("AutoSaves")), studios: Ok(vec![]), open: Ok(vec![]) }
    }

    /// A ready computer in `root`: a fake Studio exe, a signed-in log, the current plugin.
    fn ready(root: &Path) -> Inputs {
        let exe = root.join("RobloxStudioBeta.exe");
        std::fs::write(&exe, b"fake").unwrap();
        let logs = root.join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::write(logs.join("0.750_20261211T233425Z_Studio_6904F_last.log"), "a\n[FLog::StudioTimingLog] Authenticated : NO\nb\n[FLog::StudioTimingLog] Authenticated : YES\nc\n").unwrap();
        let plugins = root.join("roblox").join("Plugins");
        std::fs::create_dir_all(&plugins).unwrap();
        std::fs::write(plugins.join(crate::PLUGIN_FILE), crate::PLUGIN_SOURCE).unwrap();
        Inputs {
            studio_exe: Ok(exe),
            app_copies: None,
            logs_dir: Some(logs),
            plugins_dir: Ok(plugins),
            autosaves: autosaves(root),
            creds: Creds { signed_in: Ok(Some("Windows Credential Manager".into())), key_credential: Ok(false), ..Creds::default() },
            budget: Ok(Budget::default()),
            free_ram_mb: Ok(64 * 1024),
            port: 1,
            serve: Ok((
                200,
                json!({"gate": env!("CARGO_PKG_VERSION"), "protocol": crate::PROTOCOL, "connected": true,
                    "budget": {"studios": 1, "maxStudios": 3, "testStudios": 0, "freeRamMb": 40000, "fitsTests": 2, "ramAlarm": null},
                    "copies": [{"id": "gym", "sound": "muted", "soundNote": null}]}),
            )),
            studio_folder: Some((root.join("studio-win"), Ok(vec!["version-abc".into()]))),
        }
    }

    /// A copy serve couldn't mute warns with serve's reason; muted, pending and --sound copies
    /// don't; where copies aren't muted at all it says so without a warning.
    #[test]
    fn doctor_warns_of_a_copy_that_isnt_muted() {
        let root = scratch("sound");
        let mut i = ready(&root);
        let cs = checks(&i);
        let ok = by(&cs, "sound");
        assert_eq!(ok.level, Level::Ok, "{ok:?}");
        assert!(ok.detail.contains("version-abc") && ok.detail.contains("1 muted"), "{ok:?}");
        let why = "gate couldn't make its own Studio folder (disk full)";
        i.serve.as_mut().unwrap().1["copies"] = json!([
            {"id": "gym", "sound": "notMuted", "soundNote": why},
            {"id": "s8", "sound": "on", "soundNote": "started with --sound"},
            {"id": "down", "sound": null}
        ]);
        let cs = checks(&i);
        let w = by(&cs, "sound");
        assert_eq!(w.level, Level::Warn, "{w:?}");
        assert!(w.detail.contains("1 NOT muted") && w.detail.contains("1 with sound"), "{w:?}");
        assert!(w.fix.as_deref().unwrap().contains(&format!("gym: {why}")), "{w:?}");
        assert!(w.ok, "a warning doesn't fail doctor");
        let none = check_sound(None, None);
        assert_eq!(none.level, Level::Ok);
        assert!(none.detail.contains("aren't muted"), "{none:?}");
    }

    #[test]
    fn doctor_passes_a_ready_computer() {
        let root = scratch("ready");
        let cs = checks(&ready(&root));
        let names: Vec<&str> = cs.iter().map(|c| c.name).collect();
        assert_eq!(names, ["studio", "studioSignIn", "gatePlugin", "signIn", "budget", "serve", "plugins", "recoveryFiles", "sound"]);
        for c in &cs {
            assert_eq!(c.level, Level::Ok, "{c:?}");
            assert!(c.fix.is_none(), "{c:?}");
        }
        let (code, v) = report(&cs);
        assert_eq!(code, 0);
        assert_eq!(v["ok"], true);
        assert_eq!(v["checks"][0]["name"], "studio");
        assert_eq!(v["checks"][0]["level"], "ok");
        // the budget came from serve's numbers
        assert_eq!(by(&cs, "budget").data["studios"], 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_unasked_sign_in_store_warns_and_never_claims_no_sign_in() {
        let c = Creds { signed_in: Err(crate::auth::MAC_KEYCHAIN_UNASKED.into()), env_key: false, dotenv: None, key_credential: Err(crate::auth::MAC_KEYCHAIN_UNASKED.into()) };
        let r = check_credentials(&c);
        let v = serde_json::to_value(&r).unwrap();
        assert_eq!(v["level"], "warn", "{v}");
        let words = v.to_string();
        assert!(words.contains("couldn't be checked") && words.contains("gate whoami"), "{words}");
        // with an API key it's still ok
        let k = Creds { env_key: true, ..c };
        assert_eq!(serde_json::to_value(check_credentials(&k)).unwrap()["level"], "ok");
    }

    #[test]
    fn credential_notes_say_a_shared_reason_once() {
        let mac = crate::auth::MAC_KEYCHAIN_UNASKED;
        assert_eq!(credential_notes(Some(mac), Some(mac)), vec![mac.to_string()]);
        assert_eq!(credential_notes(Some("locked"), Some("locked")), vec!["the sign-in store and credential gate-opencloud couldn't be asked: locked".to_string()]);
        assert_eq!(
            credential_notes(Some("a"), Some("b")),
            vec!["the sign-in store couldn't be asked: a".to_string(), "credential gate-opencloud couldn't be asked: b".to_string()]
        );
        assert_eq!(credential_notes(None, Some("b")), vec!["credential gate-opencloud couldn't be asked: b".to_string()]);
        assert!(credential_notes(None, None).is_empty());
        // the whole check, as macOS builds it: the reason appears once
        let c = Creds { signed_in: Err(mac.into()), env_key: false, dotenv: None, key_credential: Err(mac.into()) };
        let detail = serde_json::to_value(check_credentials(&c)).unwrap()["detail"].as_str().unwrap().to_string();
        assert_eq!(detail.matches("on macOS reading the keychain").count(), 1, "{detail}");
        assert_eq!(detail, format!("no API key found, and the sign-in store couldn't be checked ({mac})"));
    }

    #[test]
    fn doctor_fails_what_gate_cant_work_without_and_says_what_to_do() {
        let root = scratch("broken");
        let mut i = ready(&root);
        i.studio_exe = Ok(root.join("gone.exe"));
        let plugins = i.plugins_dir.clone().unwrap();
        std::fs::write(plugins.join(crate::PLUGIN_FILE), "-- an older gate").unwrap();
        i.creds = Creds { signed_in: Ok(None), key_credential: Ok(false), ..Creds::default() };
        i.budget = Err("budget.json isn't valid JSON".into());
        i.serve = Err("connection refused".into());
        let cs = checks(&i);
        for name in ["studio", "gatePlugin", "signIn", "budget"] {
            let c = by(&cs, name);
            assert_eq!(c.level, Level::Fail, "{c:?}");
            assert!(!c.ok && c.fix.is_some(), "{c:?}");
        }
        assert!(by(&cs, "gatePlugin").fix.as_deref().unwrap().contains("gate plugin install"));
        assert!(by(&cs, "signIn").fix.as_deref().unwrap().contains("gate login"));
        // no serve is worth knowing, never a failure
        let s = by(&cs, "serve");
        assert_eq!(s.level, Level::Warn);
        assert!(s.ok && s.fix.as_deref().unwrap().contains("gate serve"), "{s:?}");
        assert_eq!(report(&cs).0, 1);
        // a missing plugin fails the same way
        std::fs::remove_file(plugins.join(crate::PLUGIN_FILE)).unwrap();
        let c = check_gate_plugin(&Ok(plugins));
        assert!(c.level == Level::Fail && c.detail.contains("missing"), "{c:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn doctor_reads_studio_sign_in_from_the_last_line_of_the_newest_studio_log() {
        assert_eq!(sign_in_of("Authenticated : NO\nx\nAuthenticated : YES\n"), SignIn::Yes);
        assert_eq!(sign_in_of("Authenticated : NO\n"), SignIn::No);
        assert_eq!(sign_in_of("Authenticated : NO\nRBX::Studio::LoginDialog show\n"), SignIn::SignedOut);
        assert_eq!(sign_in_of("Authenticated : YES\nRBX::Studio::LoginDialog show\n"), SignIn::SignedOut);
        assert_eq!(sign_in_of("RBX::Studio::LoginDialog\nAuthenticated : YES\n"), SignIn::Yes);
        assert_eq!(sign_in_of("nothing\n"), SignIn::Unknown);

        let logs = scratch("logs");
        assert_eq!(check_studio_sign_in(Some(&logs), None).level, Level::Warn, "no log: can't tell");
        let old = logs.join("0.749_20261210T100000Z_Studio_aaaa_last.log");
        std::fs::write(&old, "Authenticated : YES\n").unwrap();
        std::fs::File::options().write(true).open(&old).unwrap().set_modified(SystemTime::now() - Duration::from_secs(600)).unwrap();
        let newer = logs.join("0.750_20261211T100000Z_Studio_bbbb_last.log");
        std::fs::write(&newer, "Authenticated : NO\nRBX::Studio::LoginDialog\n").unwrap();
        // the player's log, written last, isn't Studio's
        let player = logs.join("0.750_20261211T110000Z_Player_cccc_last.log");
        std::fs::write(&player, "Authenticated : YES\n").unwrap();
        std::fs::File::options().write(true).open(&player).unwrap().set_modified(SystemTime::now() + Duration::from_secs(60)).unwrap();
        let c = check_studio_sign_in(Some(&logs), None);
        assert_eq!(c.level, Level::Fail, "{c:?}");
        assert!(c.detail.contains("bbbb") && c.fix.as_deref().unwrap().contains("sign in"), "{c:?}");
        assert_eq!(c.data["log"], newer.display().to_string());
        // the newer Studio's sign-in page (made-up line)
        std::fs::write(&newer, "Authenticated : NO\n[FLog::QuickSignInUtil] Starting awaitQuickSignIn: code=MADEUP\n").unwrap();
        let c = check_studio_sign_in(Some(&logs), None);
        assert!(c.level == Level::Fail && c.detail.starts_with(crate::studios::SIGNED_OUT) && !format!("{c:?}").contains("MADEUP"), "{c:?}");
        // a serve that knows says it, whatever the newest log is; one that knows nothing doesn't
        std::fs::write(&newer, "Authenticated : YES\n").unwrap();
        let told = json!({"signedOut": {"message": "Studio is signed out: x", "copy": "a"}});
        let c = check_studio_sign_in(Some(&logs), Some(&told));
        assert!(c.level == Level::Fail && c.detail == "Studio is signed out: x" && c.fix.is_some(), "{c:?}");
        assert_eq!(check_studio_sign_in(Some(&logs), Some(&json!({"copies": []}))).level, Level::Ok);
        let _ = std::fs::remove_dir_all(&logs);
    }

    #[test]
    fn doctor_lists_plugins_and_flags_the_ones_in_the_way_and_unknown() {
        assert_eq!(plugin_kind("Gate.lua"), PluginKind::Gate);
        assert_eq!(plugin_kind("JestRobloxRunner.cli-g2-0.4.12-91ffba10.rbxm"), PluginKind::InTheWay);
        assert_eq!(plugin_kind("RojoManagedPlugin.rbxm"), PluginKind::InTheWay);
        assert_eq!(plugin_kind("MCPStudioPlugin.rbxm"), PluginKind::Harmless);
        assert_eq!(plugin_kind("Mystery.rbxmx"), PluginKind::Unknown);

        let root = scratch("plugins");
        let dir = root.join("Plugins");
        // no folder yet: nothing in the way
        assert_eq!(check_plugins(&Ok(dir.clone())).level, Level::Ok);
        std::fs::create_dir_all(&dir).unwrap();
        for f in ["Gate.lua", "MCPStudioPlugin.rbxm"] {
            std::fs::write(dir.join(f), b"x").unwrap();
        }
        assert_eq!(check_plugins(&Ok(dir.clone())).level, Level::Ok);
        for f in ["JestRobloxRunner.cli-g2-0.4.12-91ffba10.rbxm", "RojoManagedPlugin.rbxm", "Mystery.rbxmx"] {
            std::fs::write(dir.join(f), b"x").unwrap();
        }
        let c = check_plugins(&Ok(dir.clone()));
        assert_eq!(c.level, Level::Warn, "plugins never fail doctor: {c:?}");
        assert_eq!(c.data["inTheWay"], json!(["JestRobloxRunner.cli-g2-0.4.12-91ffba10.rbxm", "RojoManagedPlugin.rbxm"]));
        assert_eq!(c.data["unknown"], json!(["Mystery.rbxmx"]));
        assert_eq!(c.data["plugins"].as_array().unwrap().len(), 5);
        assert!(c.fix.as_deref().unwrap().contains("gate doctor --fix"), "{c:?}");
        // doctor only reads: every file is still there
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 5);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn doctor_checks_sign_in_and_keys_by_presence_and_never_shows_a_value() {
        let home = scratch("creds");
        let dotenv = home.join(".env");
        std::fs::write(&dotenv, "ROBLOX_API_KEY=SENTINEL-DOTENV-VALUE\n").unwrap();
        let cases = [
            (Creds { signed_in: Ok(Some("Windows Credential Manager".into())), env_key: true, dotenv: Some(dotenv.clone()), key_credential: Ok(true) }, Level::Ok),
            (Creds { signed_in: Ok(None), env_key: true, dotenv: None, key_credential: Ok(false) }, Level::Ok),
            (Creds { signed_in: Ok(None), env_key: false, dotenv: None, key_credential: Ok(true) }, Level::Ok),
            (Creds { signed_in: Ok(None), env_key: false, dotenv: Some(dotenv.clone()), key_credential: Ok(false) }, Level::Warn),
            (Creds { signed_in: Err("store locked".into()), env_key: false, dotenv: None, key_credential: Err("store locked".into()) }, Level::Fail),
        ];
        for (c, want) in cases {
            let got = check_credentials(&c);
            assert_eq!(got.level, want, "{c:?}: {got:?}");
            let all = format!("{} {}", text(std::slice::from_ref(&got)), serde_json::to_string(&got).unwrap());
            assert!(!all.contains("SENTINEL"), "{all}");
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn doctor_reads_studio_exe_and_keys_from_its_env() {
        let home = scratch("env");
        let fake = home.join("fake-studio.exe");
        std::fs::write(&fake, b"x").unwrap();
        let f = fake.clone();
        let env = move |k: &str| match k {
            "GATE_STUDIO_EXE" => Some(f.clone().into_os_string()),
            "ROBLOX_API_KEY" => Some("SENTINEL-ENV-VALUE".into()),
            _ => None,
        };
        assert_eq!(studio_exe(&env).unwrap(), fake);
        assert_eq!(check_studio(&studio_exe(&env), None).level, Level::Ok);
        // an empty GATE_STUDIO_EXE is unset, as serve reads it; a blank one is a path (serve too)
        let empty = |_: &str| Some(std::ffi::OsString::new());
        assert_eq!(set(&empty, crate::studios::STUDIO_EXE_ENV), None);
        let spaces = |_: &str| Some(std::ffi::OsString::from("  "));
        assert_eq!(set(&spaces, crate::studios::STUDIO_EXE_ENV), Some("  ".into()));
        assert_eq!(studio_exe(&spaces).unwrap(), PathBuf::from("  "));
        // a blank key is no key
        assert!(!creds(&home, &spaces, Ok(None), Ok(false)).env_key);
        assert!(!creds(&home, &empty, Ok(None), Ok(false)).env_key);
        // .env holds a key: seen as a file, never read
        std::fs::write(home.join(".env"), "ROBLOX_API_KEY=SENTINEL-DOTENV-VALUE\n").unwrap();
        let c = creds(&home, &env, Ok(None), Ok(false));
        assert!(c.env_key);
        assert_eq!(c.dotenv, Some(home.join(".env")));
        let got = check_credentials(&c);
        assert_eq!(got.level, Level::Ok, "{got:?}");
        let all = format!("{c:?} {got:?} {} {}", text(std::slice::from_ref(&got)), serde_json::to_string(&got).unwrap());
        assert!(!all.contains("SENTINEL"), "{all}");
        let none = |_: &str| None;
        let c = creds(&home, &none, Ok(None), Ok(false));
        let got = check_credentials(&c);
        assert_eq!(got.level, Level::Warn, "only .env: can't tell: {got:?}");
        let all = format!("{c:?} {} {}", text(std::slice::from_ref(&got)), serde_json::to_string(&got).unwrap());
        assert!(!all.contains("SENTINEL"), "{all}");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn doctor_lists_mac_app_copies_and_warns_on_a_refused_one() {
        let home = scratch("appcopies");
        let exe = home.join("RobloxStudio");
        std::fs::write(&exe, b"x").unwrap();
        let root = home.join("studio-apps");
        // no folder yet: fine, gate makes the copy at the first launch
        let none = app_copies(&root);
        assert_eq!(none, Ok(vec![]));
        let c = check_studio(&Ok(exe.clone()), Some(&none));
        assert_eq!(c.level, Level::Ok, "{c:?}");
        assert!(c.detail.contains("first launch"), "{c:?}");
        // without copies (Windows) the check is as before
        assert_eq!(check_studio(&Ok(exe.clone()), None).data, Value::Null);
        let note = |v: &str, guard: Value, after: Value| {
            let d = root.join(v);
            std::fs::create_dir_all(&d).unwrap();
            let n = json!({"version": v, "source": "/Applications/RobloxStudio.app", "app": d.join("RobloxStudio.app"), "guard": guard, "before": [], "after": after, "handed": 0});
            std::fs::write(d.join("copy.json"), serde_json::to_vec(&n).unwrap()).unwrap();
        };
        note("0.700", json!("clean"), json!([]));
        // refused by 1.3.0 (no `after`): no verdict, made again
        note("0.690", json!({"refused": {"why": "old"}}), json!([]));
        std::fs::create_dir_all(root.join("probe")).unwrap();
        let got = app_copies(&root).unwrap();
        assert_eq!(got.iter().map(|c| (c.version.as_str(), c.refused.is_some())).collect::<Vec<_>>(), [("0.690", false), ("0.700", false)]);
        let c = check_studio(&Ok(exe.clone()), Some(&Ok(got)));
        assert_eq!(c.level, Level::Ok, "{c:?}");
        assert_eq!(c.data["appCopies"].as_array().map(Vec::len), Some(2));
        // refused for good: warns, says which folder to delete
        note("0.710", json!({"refused": {"why": "became the default app for rbxl"}}), json!([{"kind": "rbxl", "app": "x"}]));
        let c = check_studio(&Ok(exe.clone()), Some(&app_copies(&root)));
        assert_eq!(c.level, Level::Warn, "{c:?}");
        assert!(c.ok);
        assert!(c.detail.contains("0.710") && c.detail.contains("default app for rbxl"), "{c:?}");
        assert!(c.fix.as_deref().unwrap().contains(&root.join("0.710").display().to_string()), "{c:?}");
        // damaged notes: warns, never fails
        std::fs::write(root.join("0.700").join("copy.json"), b"{not json").unwrap();
        let c = check_studio(&Ok(exe), Some(&app_copies(&root)));
        assert_eq!(c.level, Level::Warn, "{c:?}");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn doctor_budget_from_free_ram_without_a_serve_and_from_serve_with_one() {
        let b = Budget::default();
        // no serve: plenty of RAM, then too little for one more Studio
        let c = check_budget(&Ok(b), &Ok(64 * 1024), None);
        assert_eq!(c.level, Level::Ok, "{c:?}");
        assert!(c.data["fitsTests"].as_u64().unwrap() > 0);
        let c = check_budget(&Ok(b), &Ok(6 * 1024), None);
        assert_eq!(c.level, Level::Warn, "{c:?}");
        assert!(c.fix.is_some());
        assert_eq!(check_budget(&Ok(b), &Err("no".into()), None).level, Level::Warn);
        // serve's RAM alarm fails it
        let sb = json!({"studios": 3, "maxStudios": 3, "testStudios": 1, "freeRamMb": 2000, "fitsTests": 0,
            "ramAlarm": {"level": "critical", "message": "RAM CRITICALLY LOW"}});
        let c = check_budget(&Ok(b), &Ok(64 * 1024), Some(&sb));
        assert_eq!(c.level, Level::Fail, "{c:?}");
        assert!(c.fix.as_deref().unwrap().contains("RAM CRITICALLY LOW"));
    }

    #[test]
    fn doctor_serve_check_names_a_version_mismatch_and_a_stranger_on_the_port() {
        let c = check_serve(9, &Ok((200, json!({"gate": "0.0.1", "protocol": 1, "connected": false}))));
        assert_eq!(c.level, Level::Warn);
        assert!(c.detail.contains("0.0.1") && c.fix.as_deref().unwrap().contains("--handover"), "{c:?}");
        let c = check_serve(9, &Ok((404, Value::Null)));
        assert!(c.level == Level::Warn && c.detail.contains("not a gate serve"), "{c:?}");
    }

    /// A Plugins folder in `root` holding `files` (name, bytes).
    fn plugins_with(root: &Path, files: &[(&str, &[u8])]) -> PathBuf {
        let dir = root.join("roblox").join("Plugins");
        std::fs::create_dir_all(&dir).unwrap();
        for (n, b) in files {
            std::fs::write(dir.join(n), b).unwrap();
        }
        dir
    }

    fn listing(dir: &Path) -> Vec<String> {
        plugin_names(dir).unwrap()
    }

    /// 2026-12-11T23:34:25Z
    const NOW: u64 = 1_797_032_065;

    #[test]
    fn doctor_fix_moves_only_the_plugins_in_the_way_and_deletes_nothing() {
        let root = scratch("fix");
        let home = root.join(".gate");
        let jest = "JestRobloxRunner.cli-g2-0.4.12-91ffba10.rbxm";
        let dir = plugins_with(
            &root,
            &[(crate::PLUGIN_FILE, crate::PLUGIN_SOURCE.as_bytes()), ("MCPStudioPlugin.rbxm", b"mcp"), ("Mystery.rbxmx", b"mine"), (jest, b"jest bytes"), ("RojoManagedPlugin.rbxm", b"rojo bytes")],
        );
        let fixed = fix(&Ok(dir.clone()), &home, NOW);
        assert!(fixed.errors.is_empty(), "{fixed:?}");
        assert_eq!(fixed.plugin, None, "the Gate plugin was current: left alone");
        let backup = home.join(MOVED_DIR).join("20261211T233425Z");
        assert_eq!(fixed.backup.as_deref(), Some(backup.as_path()));
        assert_eq!(fixed.moved.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(), [jest, "RojoManagedPlugin.rbxm"]);
        // the rest stays; nothing is deleted: the moved bytes are in the backup, as they were
        assert_eq!(listing(&dir), [crate::PLUGIN_FILE, "MCPStudioPlugin.rbxm", "Mystery.rbxmx"]);
        assert_eq!(std::fs::read(backup.join(jest)).unwrap(), b"jest bytes");
        assert_eq!(std::fs::read(backup.join("RojoManagedPlugin.rbxm")).unwrap(), b"rojo bytes");
        assert_eq!(std::fs::read(dir.join("Mystery.rbxmx")).unwrap(), b"mine");
        for m in &fixed.moved {
            assert_eq!(m.from, dir.join(&m.name));
            assert_eq!(m.to, backup.join(&m.name));
            assert!(m.restore.contains(&m.to.display().to_string()) && m.restore.contains(&m.from.display().to_string()), "{m:?}");
        }
        // the note in the backup says where each came from
        let note: Value = serde_json::from_slice(&std::fs::read(backup.join(MOVED_NOTE)).unwrap()).unwrap();
        assert_eq!(note["moved"][1]["from"], dir.join("RojoManagedPlugin.rbxm").display().to_string());
        assert_eq!(note["movedAt"], "2026-12-11T23:34:25Z");
        // the text names every move and how to move it back; the JSON carries `fixed`
        let t = fixed_text(&fixed);
        for m in &fixed.moved {
            assert!(t.contains(&m.from.display().to_string()) && t.contains(&m.to.display().to_string()) && t.contains(&m.restore), "{t}");
        }
        assert!(t.contains("move it back") && t.contains("restart any open Studio"), "{t}");
        let cs = vec![check_plugins(&Ok(dir.clone()))];
        assert_eq!(cs[0].data["inTheWay"], json!([]), "nothing in the way after the fix: {:?}", cs[0]);
        assert_eq!(cs[0].data["unknown"], json!(["Mystery.rbxmx"]), "the unknown one stays (and still warns): {:?}", cs[0]);
        let (code, v) = report_fixed(&cs, &fixed);
        assert_eq!(code, 0);
        assert_eq!(v["fixed"]["moved"][0]["name"], jest);
        assert_eq!(v["fixed"]["backup"], backup.display().to_string());
        assert_eq!(v["fixed"]["plugin"], Value::Null);
        // moving it back the way it says restores the folder
        std::fs::rename(backup.join(jest), dir.join(jest)).unwrap();
        assert_eq!(check_plugins(&Ok(dir.clone())).level, Level::Warn);
        std::fs::rename(dir.join(jest), backup.join(jest)).unwrap();
        // a second run has nothing to do and makes no folder
        let again = fix(&Ok(dir.clone()), &home, NOW + 1);
        assert_eq!(again, Fixed::default());
        assert!(fixed_text(&again).contains("nothing to fix"));
        assert_eq!(listing(&home.join(MOVED_DIR)), ["20261211T233425Z"]);
        assert_eq!(listing(&dir).len(), 3);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn doctor_fix_installs_a_stale_or_missing_gate_plugin_and_never_overwrites_a_backup() {
        let root = scratch("fixplugin");
        let home = root.join(".gate");
        let dir = plugins_with(&root, &[(crate::PLUGIN_FILE, b"-- an older gate"), ("RojoManagedPlugin.rbxm", b"new rojo")]);
        // a backup from earlier in the same second: kept as it was, this one goes beside it
        let earlier = home.join(MOVED_DIR).join("20261211T233425Z");
        std::fs::create_dir_all(&earlier).unwrap();
        std::fs::write(earlier.join("RojoManagedPlugin.rbxm"), b"old rojo").unwrap();
        let fixed = fix(&Ok(dir.clone()), &home, NOW);
        assert!(fixed.errors.is_empty(), "{fixed:?}");
        assert_eq!(fixed.plugin, Some("updated"));
        assert_eq!(std::fs::read(dir.join(crate::PLUGIN_FILE)).unwrap(), crate::PLUGIN_SOURCE.as_bytes());
        assert_eq!(check_gate_plugin(&Ok(dir.clone())).level, Level::Ok);
        let second = home.join(MOVED_DIR).join("20261211T233425Z-2");
        assert_eq!(fixed.backup.as_deref(), Some(second.as_path()));
        assert_eq!(std::fs::read(earlier.join("RojoManagedPlugin.rbxm")).unwrap(), b"old rojo");
        assert_eq!(std::fs::read(second.join("RojoManagedPlugin.rbxm")).unwrap(), b"new rojo");
        assert!(fixed_text(&fixed).contains("updated the stale Gate plugin"));
        // the stale plugin it replaced is kept, as gate plugin install keeps it, with the way back
        let kept = fixed.plugin_backup.clone().unwrap();
        assert_eq!(kept.file.parent(), Some(home.join(crate::PLUGIN_BACKUP_DIR).as_path()));
        assert_eq!(std::fs::read(&kept.file).unwrap(), b"-- an older gate");
        assert!(fixed_text(&fixed).contains(&format!("put it back: {}", kept.restore)), "{}", fixed_text(&fixed));
        // a missing plugin is written; nothing in the way makes no backup folder
        std::fs::remove_file(dir.join(crate::PLUGIN_FILE)).unwrap();
        let fixed = fix(&Ok(dir.clone()), &home, NOW + 5);
        assert_eq!((fixed.plugin, fixed.backup.clone(), fixed.moved.len(), fixed.plugin_backup.clone()), (Some("new"), None, 0, None), "{fixed:?}");
        assert_eq!(listing(&home.join(MOVED_DIR)).len(), 2);
        // no Plugins folder known: says so, changes nothing, exits 1
        let fixed = fix(&Err("LOCALAPPDATA isn't set".into()), &home, NOW + 9);
        assert!(fixed.errors[0].contains("LOCALAPPDATA"), "{fixed:?}");
        assert_eq!(report_fixed(&[], &fixed).0, 1);
        assert!(fixed_text(&fixed).contains("FIX FAILED"));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// `PLUGIN_SOURCE` with its `PROTOCOL` line saying `p`.
    fn plugin_speaking(p: u64) -> String {
        let line = format!("local PROTOCOL = {}", crate::PROTOCOL);
        assert!(crate::PLUGIN_SOURCE.contains(&line));
        crate::PLUGIN_SOURCE.replacen(&line, &format!("local PROTOCOL = {p}"), 1)
    }

    #[test]
    fn doctor_fix_leaves_a_newer_gates_plugin_alone_and_updates_an_older_one() {
        let root = scratch("fixnewer");
        let home = root.join(".gate");
        let newer = plugin_speaking(crate::PROTOCOL + 1);
        let dir = plugins_with(&root, &[(crate::PLUGIN_FILE, newer.as_bytes())]);
        assert_eq!(plugin_state(&dir).unwrap(), PluginState::Newer(crate::PROTOCOL + 1));
        // the check names it and never tells anyone to downgrade it with --fix
        let c = check_gate_plugin(&Ok(dir.clone()));
        assert!(c.level == Level::Fail && c.detail.contains("newer gate's plugin"), "{c:?}");
        let f = c.fix.as_deref().unwrap();
        assert!(f.contains("update this gate") && !f.contains("doctor --fix"), "{c:?}");
        // --fix leaves its bytes, writes nothing, and says why (exit 1)
        let fixed = fix(&Ok(dir.clone()), &home, NOW);
        assert_eq!(fixed.plugin, None, "{fixed:?}");
        assert_eq!(std::fs::read(dir.join(crate::PLUGIN_FILE)).unwrap(), newer.as_bytes());
        assert_eq!(fixed.errors.len(), 1, "{fixed:?}");
        assert!(fixed.errors[0].contains("left") && fixed.errors[0].contains("newer gate's plugin"), "{fixed:?}");
        let t = fixed_text(&fixed);
        assert!(!t.contains("updated") && !t.contains("installed") && t.contains("FIX FAILED"), "{t}");
        assert_eq!(report_fixed(&[], &fixed).0, 1);
        // an older protocol, and this protocol with other bytes, are stale: updated
        for (what, src) in [("older protocol", plugin_speaking(crate::PROTOCOL - 1)), ("same protocol", format!("{}\n-- another build\n", crate::PLUGIN_SOURCE))] {
            std::fs::write(dir.join(crate::PLUGIN_FILE), &src).unwrap();
            assert_eq!(plugin_state(&dir).unwrap(), PluginState::Stale, "{what}");
            let fixed = fix(&Ok(dir.clone()), &home, NOW);
            assert!(fixed.errors.is_empty() && fixed.plugin == Some("updated"), "{what}: {fixed:?}");
            assert_eq!(plugin_state(&dir).unwrap(), PluginState::Current, "{what}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn doctor_plugins_dir_errors_say_what_doctor_can_do_not_pass_path() {
        for (e, wants) in [
            ("LOCALAPPDATA isn't set", "LOCALAPPDATA isn't set: set it, or set GATE_PLUGINS_DIR"),
            ("HOME isn't set", "HOME isn't set: set it"),
            ("Roblox Studio runs on Windows and macOS only", "on the Windows or macOS computer that has Studio"),
        ] {
            // as plugins_dir() says it, its --path advice included
            let said = doctor_plugins_dir(Err(format!("{e}{}", crate::PLUGINS_DIR_PATH_ADVICE))).unwrap_err();
            assert!(!said.contains("--path") && said.contains(wants) && said.contains("GATE_PLUGINS_DIR"), "{said}");
            let c = check_gate_plugin(&Err(said.clone()));
            assert!(c.level == Level::Fail && !c.detail.contains("--path"), "{c:?}");
            assert!(!fixed_text(&fix(&Err(said), Path::new("unused"), NOW)).contains("--path"));
        }
        // what plugins_dir really says on this computer, whatever it is, never reaches doctor with --path
        if let Err(e) = doctor_plugins_dir(crate::plugins_dir()) {
            assert!(!e.contains("--path"), "{e}");
        }
        assert_eq!(doctor_plugins_dir(Ok(PathBuf::from("p"))), Ok(PathBuf::from("p")));
    }

    #[test]
    fn doctor_run_fixes_before_it_checks_and_reports_what_it_fixed() {
        let root = scratch("run");
        let home = root.join(".gate");
        let dir = plugins_with(&root, &[(crate::PLUGIN_FILE, b"-- an older gate"), ("RojoManagedPlugin.rbxm", b"rojo")]);
        // the rest of a ready computer, with the Plugins folder under test
        let inputs = |dir: &Path| {
            let computer = root.join("computer");
            std::fs::create_dir_all(&computer).unwrap();
            let mut i = ready(&computer);
            i.plugins_dir = Ok(dir.to_path_buf());
            i
        };
        // without --fix: read only, no `fixed`, the stale plugin fails it
        let (code, out) = run(&Ok(dir.clone()), &autosaves(&root), &home, NOW, false, true, || inputs(&dir));
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!((code, v["exitCode"].as_i64(), v.get("fixed").is_none()), (1, Some(1), true), "{v}");
        assert!(dir.join("RojoManagedPlugin.rbxm").exists() && !home.join(MOVED_DIR).exists());
        // --fix: the fix runs before gather, so the checks see the fixed folder and pass
        let gathered_after_fix = std::cell::Cell::new(false);
        let (code, out) = run(&Ok(dir.clone()), &autosaves(&root), &home, NOW, true, true, || {
            gathered_after_fix.set(!dir.join("RojoManagedPlugin.rbxm").exists() && plugin_state(&dir).unwrap() == PluginState::Current);
            inputs(&dir)
        });
        assert!(gathered_after_fix.get(), "gather ran before the fix");
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(code, 0, "{v}");
        assert_eq!(v["fixed"]["moved"][0]["name"], "RojoManagedPlugin.rbxm");
        assert_eq!(v["fixed"]["plugin"], "updated");
        let level = |name: &str| v["checks"].as_array().unwrap().iter().find(|c| c["name"] == name).unwrap()["level"].clone();
        assert_eq!((level("plugins"), level("gatePlugin")), (json!("ok"), json!("ok")), "{v}");
        // text: what moved first, then the checks
        std::fs::write(dir.join("RojoManagedPlugin.rbxm"), b"rojo again").unwrap();
        let (code, out) = run(&Ok(dir.clone()), &autosaves(&root), &home, NOW + 1, true, false, || inputs(&dir));
        assert_eq!(code, 0, "{out}");
        let (moved, check) = (out.find("moved RojoManagedPlugin.rbxm").unwrap(), out.find("plugins").unwrap());
        assert!(moved < out.find("move it back").unwrap() && out.find("move it back").unwrap() < out.find("ok    studio").unwrap(), "{out}");
        assert!(moved < check, "{out}");
        // a fix step that fails exits 1 even when every check passes after it
        std::fs::write(dir.join("RojoManagedPlugin.rbxm"), b"rojo once more").unwrap();
        let not_a_folder = root.join("home-is-a-file");
        std::fs::write(&not_a_folder, b"").unwrap();
        let (code, out) = run(&Ok(dir.clone()), &autosaves(&root), &not_a_folder, NOW + 2, true, true, || inputs(&dir));
        let v: Value = serde_json::from_str(&out).unwrap();
        assert!(v["checks"].as_array().unwrap().iter().all(|c| c["ok"] == true), "{v}");
        assert_eq!((code, v["exitCode"].as_i64(), v["ok"].as_bool()), (1, Some(1), Some(false)), "{v}");
        assert!(v["fixed"]["errors"][0].as_str().unwrap().contains("moved nothing"), "{v}");
        assert!(dir.join("RojoManagedPlugin.rbxm").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A plugin Studio holds open stays where it was, with its bytes; the rest still move.
    #[cfg(windows)]
    #[test]
    fn doctor_fix_leaves_a_plugin_held_open_where_it_was_and_fails() {
        use std::os::windows::fs::OpenOptionsExt;
        let root = scratch("fixheld");
        let home = root.join(".gate");
        let jest = "JestRobloxRunner.rbxm";
        let dir = plugins_with(&root, &[(crate::PLUGIN_FILE, crate::PLUGIN_SOURCE.as_bytes()), (jest, b"jest bytes"), ("RojoManagedPlugin.rbxm", b"rojo bytes")]);
        let hold = |n: &str| std::fs::OpenOptions::new().read(true).share_mode(0).open(dir.join(n)).unwrap();
        let held = hold(jest);
        let fixed = fix(&Ok(dir.clone()), &home, NOW);
        assert_eq!(fixed.moved.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(), ["RojoManagedPlugin.rbxm"]);
        assert_eq!(fixed.errors.len(), 1, "{fixed:?}");
        assert!(fixed.errors[0].contains(jest) && fixed.errors[0].contains("Close Studio"), "{fixed:?}");
        let backup = fixed.backup.clone().unwrap();
        assert!(!backup.join(jest).exists(), "no partial copy left in the backup");
        let note: Value = serde_json::from_slice(&std::fs::read(backup.join(MOVED_NOTE)).unwrap()).unwrap();
        assert_eq!(note["moved"].as_array().unwrap().len(), 1);
        assert_eq!(report_fixed(&[], &fixed).0, 1);
        drop(held);
        assert_eq!(std::fs::read(dir.join(jest)).unwrap(), b"jest bytes");
        // every one held: nothing moved, no backup folder left behind
        std::fs::write(dir.join("RojoManagedPlugin.rbxm"), b"rojo again").unwrap();
        let (a, b) = (hold(jest), hold("RojoManagedPlugin.rbxm"));
        let fixed = fix(&Ok(dir.clone()), &home, NOW + 60);
        assert!(fixed.moved.is_empty() && fixed.backup.is_none() && fixed.errors.len() == 2, "{fixed:?}");
        assert_eq!(listing(&home.join(MOVED_DIR)), ["20261211T233425Z"]);
        drop((a, b));
        assert_eq!(listing(&dir), [crate::PLUGIN_FILE, jest, "RojoManagedPlugin.rbxm"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Only the files ended copies left move, each with its bytes, into a new folder with a note;
    /// a running copy's, a person's and an unmarked file stay.
    #[test]
    fn doctor_fix_moves_the_recovery_files_ended_copies_left() {
        let root = scratch("recovery");
        let home = root.join(".gate");
        let mut a = autosaves(&root);
        let dir = a.dir.clone().unwrap();
        let quiet = check_recovery(&a);
        assert_eq!((quiet.level, quiet.fix.is_none()), (Level::Ok, true), "no folder yet: {quiet:?}");
        std::fs::create_dir_all(&dir).unwrap();
        let files = [
            ("gate-gym_AutoRecovery_0.rbxl", recovery::marked("gym")),
            ("gate-test-3_AutoRecovery_0.rbxl", b"cut off by the kill".to_vec()),
            ("gate-gym-2_AutoRecovery_0.rbxl", recovery::marked("gym-2")), // its Studio runs
            ("gate-house_AutoRecovery_0.rbxl", recovery::PLACE.to_vec()),  // a person's place
            ("gate-hand_AutoRecovery_0.rbxl", recovery::marked("hand")), // open by hand: its lock is held
            ("96587548194166_AutoRecovery_0.rbxl", recovery::marked("gym")),
            ("gate-gym_AutoRecovery_0_AutoRecovery_0.rbxl", recovery::marked("gym")),
        ];
        for (name, bytes) in &files {
            std::fs::write(dir.join(name), bytes).unwrap();
        }
        // a lock gate can't read counts as held
        let copies = crate::copies::Copies::new(&home);
        for (id, lock) in [("hand", Some(&b"?"[..])), ("gym", None)] {
            let place = copies.file(id);
            std::fs::create_dir_all(place.parent().unwrap()).unwrap();
            if let Some(b) = lock {
                std::fs::write(crate::copies::lock_file(&place), b).unwrap();
            }
            let e: crate::copies::CopyEntry = serde_json::from_value(json!({"id": id, "file": place, "sourcePlace": 5, "version": null, "base": "00",
                "worktree": null, "commit": null, "created": "2026-12-12T00:00:00Z"})).unwrap();
            copies.update(|reg| { reg.copies.push(e); Ok(()) }).unwrap();
        }
        a.open = recovery::open_copies(&home);
        assert_eq!(a.open, Ok(vec!["hand".to_string()]));
        a.studios = Ok(vec![r"studio.exe d:\elsewhere\gate-gym-2.rbxl".into()]);
        let c = check_recovery(&a);
        assert_eq!((c.level, c.ok), (Level::Warn, true), "{c:?}");
        assert_eq!(c.data["left"], json!(["gate-gym_AutoRecovery_0.rbxl", "gate-test-3_AutoRecovery_0.rbxl"]), "{c:?}");
        assert_eq!((&c.data["inUse"], &c.data["notGates"]), (&json!(["gate-gym-2_AutoRecovery_0.rbxl", "gate-hand_AutoRecovery_0.rbxl"]), &json!(["gate-house_AutoRecovery_0.rbxl"])), "{c:?}");
        assert!(c.fix.as_deref().unwrap().contains("gate doctor --fix"), "{c:?}");

        // gate can't list the Studios: nothing moves
        let blind = AutoSaves { studios: Err("no process list".into()), ..a.clone() };
        let mut fixed = Fixed::default();
        fix_recovery(&blind, &home, NOW, &mut fixed);
        assert!(fixed.recovery.is_empty() && fixed.errors[0].contains("no process list") && !home.join(RECOVERY_DIR).exists(), "{fixed:?}");

        let mut fixed = Fixed::default();
        fix_recovery(&a, &home, NOW, &mut fixed);
        assert!(fixed.errors.is_empty() && fixed.moved.is_empty() && fixed.backup.is_none(), "{fixed:?}");
        let backup = fixed.recovery_backup.clone().unwrap();
        assert_eq!(backup.parent().unwrap(), home.join(RECOVERY_DIR));
        for (i, (name, bytes)) in files.iter().enumerate() {
            let at = if i < 2 { backup.join(name) } else { dir.join(name) };
            assert_eq!(&std::fs::read(&at).unwrap(), bytes, "{name}");
            assert_eq!(dir.join(name).exists(), i >= 2, "{name}");
        }
        let note: Value = serde_json::from_slice(&std::fs::read(backup.join(MOVED_NOTE)).unwrap()).unwrap();
        assert_eq!(note["moved"].as_array().unwrap().len(), 2, "{note}");
        let t = fixed_text(&fixed);
        assert!(t.contains("moved 2 auto-recovery files") && t.contains(&backup.display().to_string()) && t.contains("move them back"), "{t}");
        assert_eq!(check_recovery(&a).level, Level::Ok);

        // again: nothing to move, no new folder
        let mut again = Fixed::default();
        fix_recovery(&a, &home, NOW + 1, &mut again);
        assert_eq!(again, Fixed::default());
        assert!(fixed_text(&again).contains("nothing to fix"));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The printed command really moves them back.
    #[cfg(windows)]
    #[test]
    fn the_command_that_moves_recovery_files_back_works() {
        let root = scratch("it's back");
        let a = autosaves(&root);
        let dir = a.dir.clone().unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("gate-gym_AutoRecovery_0.rbxl"), recovery::marked("gym")).unwrap();
        let mut fixed = Fixed::default();
        fix_recovery(&a, &root.join(".gate"), NOW, &mut fixed);
        assert!(!dir.join("gate-gym_AutoRecovery_0.rbxl").exists());
        use std::os::windows::process::CommandExt;
        let out = std::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", &restore_all_command(fixed.recovery_backup.as_deref().unwrap(), &dir)])
            .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        assert!(dir.join("gate-gym_AutoRecovery_0.rbxl").exists());
        let _ = std::fs::remove_dir_all(&root);
    }
}

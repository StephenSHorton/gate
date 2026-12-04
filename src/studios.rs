//! The copy supervisor inside `gate serve`: starts and stops each copy's hidden Studio through
//! `runner`, holds every job handle (so copies die with serve), applies the low-RAM watchdog,
//! the boot timeout and the heartbeat check every 5 s, and sweeps orphan copy Studios when serve
//! starts. Design: docs/design/place-copies.md section 3.
//!
//! Endpoints (CLI):
//! - `POST /gate/studio/up {id}` -> `{id, pid, studioName, state, file, alreadyUp, bootMs, note}`;
//!   404 no such copy, 409 another Studio holds the file, 409 `retry: true` no slot or RAM
//!   (`gate studio up --wait` retries), 500 the launch failed.
//! - `POST /gate/studio/down {id}` -> `{id, stopped, quitAsked, closedBy, quitReport}` (stopped
//!   false: it wasn't running). When the copy's plugin is connected, serve first asks it to close
//!   Studio (outbox op `quit`) and waits up to `quitWaitSecs` (15) for Studio to exit or its
//!   `<file>.lock` to go; then it kills the job either way. `closedBy`: `plugin` or `kill`.
//! - `GET  /gate/copies` -> `{copies:[...], budget:{studios, maxStudios, freeRamMb, ...}}`.
//!
//! The plugin side (protocol 5, see `server`): a copy's plugin `begin`s with `copy:{id}`, which
//! calls [`Studios::copy_began`] (state `up`, `bootMs`); every request from its session is a
//! heartbeat ([`Studios::heartbeat`]); pushes and edits reset idle time ([`Studios::touch`]).
//! A copy still `booting` after `bootTimeoutSecs` (45) is killed with the tail of Studio's
//! newest log in `lastKill`; an `up` copy whose plugin went quiet for `stuckAfterSecs` (30)
//! while Studio lives is `stuck` until the plugin is heard again.

use crate::copies::{copy_json, CopyEntry, CopyState, Copies};
use crate::runner::{self, Budget, LaunchOptions, Orphan, Running, Stop, StudioJob};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

/// How often serve runs the watchdog, by default.
pub const WATCHDOG_EVERY: Duration = Duration::from_secs(5);

/// Env var naming the Studio executable to start instead of the newest installed one. Tests
/// set it to the fake Studio (`examples/gate-fake-studio.rs`); people shouldn't need it.
pub const STUDIO_EXE_ENV: &str = "GATE_STUDIO_EXE";
/// Env var naming the hidden desktop (default `gate-studio`); tests use their own.
pub const STUDIO_DESKTOP_ENV: &str = "GATE_STUDIO_DESKTOP";
/// Env var naming the folder of Studio's logs (default `%LOCALAPPDATA%\Roblox\logs`).
pub const STUDIO_LOGS_ENV: &str = "GATE_STUDIO_LOGS";

/// Lines of Studio's log a boot timeout reports.
const LOG_TAIL_LINES: usize = 15;

const BOOTING_NOTE: &str = "booting: waiting for the Gate plugin in the copy to connect (usually about 8 s). Once it does, the copy is up and serve pushes the copy's project into it";

/// Free physical RAM in MB, injectable for tests.
pub type FreeRam = Arc<dyn Fn() -> Result<u64, String> + Send + Sync>;

/// How the supervisor starts and watches Studios.
#[derive(Clone)]
pub struct Config {
    /// Studio to start; None = the newest `%LOCALAPPDATA%\Roblox\Versions\*\RobloxStudioBeta.exe`
    /// at each launch.
    pub exe: Option<PathBuf>,
    pub desktop: String,
    pub budget: Budget,
    pub free_ram: FreeRam,
    /// A copy whose plugin hasn't begun this long after launch is killed.
    pub boot_timeout: Duration,
    /// An `up` copy whose plugin hasn't been heard from this long is `stuck`.
    pub stuck_after: Duration,
    /// How long a stop waits for Studio to close after asking the plugin (`quit`).
    pub quit_wait: Duration,
    /// How often serve runs [`Studios::tick`].
    pub watchdog_every: Duration,
    /// Studio's log folder, for the boot-timeout report. None = `%LOCALAPPDATA%\Roblox\logs`.
    pub log_dir: Option<PathBuf>,
}

/// The timing fields `~/.gate/budget.json` may also set (seconds).
const TIMING_FIELDS: [&str; 3] = ["bootTimeoutSecs", "stuckAfterSecs", "quitWaitSecs"];

impl Config {
    /// Defaults: no exe override, the `gate-studio` desktop, boot timeout 45 s, stuck after
    /// 30 s without a heartbeat (the plugin sends one at least every 10 s), quit wait 15 s.
    pub fn new(budget: Budget, free_ram: FreeRam) -> Config {
        Config {
            exe: None,
            desktop: runner::DESKTOP_NAME.into(),
            budget,
            free_ram,
            boot_timeout: Duration::from_secs(45),
            stuck_after: Duration::from_secs(30),
            quit_wait: Duration::from_secs(15),
            watchdog_every: WATCHDOG_EVERY,
            log_dir: None,
        }
    }

    /// Defaults, then `~/.gate/budget.json` (any of the `Budget` fields, camelCase, plus
    /// `bootTimeoutSecs`, `stuckAfterSecs`, `quitWaitSecs`), then the `GATE_STUDIO_*` env vars.
    pub fn load(home: &Path) -> Result<Config, String> {
        let mut cfg = Config::new(Budget::default(), Arc::new(runner::free_ram_mb));
        let f = home.join("budget.json");
        if let Ok(text) = std::fs::read(&f) {
            let mut v: Value = serde_json::from_slice(&text).map_err(|e| format!("{} isn't valid JSON ({e}). Fix or delete it", f.display()))?;
            if let Some(o) = v.as_object_mut() {
                for k in TIMING_FIELDS {
                    let Some(x) = o.remove(k) else { continue };
                    let n = x.as_u64().ok_or_else(|| format!("{}: {k} must be a whole number", f.display()))?;
                    let d = Duration::from_secs(n);
                    match k {
                        "bootTimeoutSecs" => cfg.boot_timeout = d,
                        "stuckAfterSecs" => cfg.stuck_after = d,
                        _ => cfg.quit_wait = d,
                    }
                }
            }
            apply_budget(&mut cfg.budget, &v).map_err(|e| format!("{}: {e}", f.display()))?;
        }
        cfg.exe = std::env::var_os(STUDIO_EXE_ENV).filter(|v| !v.is_empty()).map(PathBuf::from);
        if let Some(d) = std::env::var(STUDIO_DESKTOP_ENV).ok().filter(|v| !v.is_empty()) {
            cfg.desktop = d;
        }
        cfg.log_dir = std::env::var_os(STUDIO_LOGS_ENV).filter(|v| !v.is_empty()).map(PathBuf::from);
        Ok(cfg)
    }

    fn logs(&self) -> Option<PathBuf> {
        self.log_dir.clone().or_else(|| std::env::var_os("LOCALAPPDATA").map(|l| PathBuf::from(l).join("Roblox").join("logs")))
    }
}

/// Makes this process the gate serve that runs copies: takes `~/.gate/copies-serve.lock`
/// (held while the returned file stays open; the OS lets go when the process dies) and notes
/// `port` in `copies-serve.port`. Err (with where copies are run) when another serve holds it.
pub fn own_copies(home: &Path, port: u16) -> Result<std::fs::File, String> {
    std::fs::create_dir_all(home).map_err(|e| format!("create {}: {e}", home.display()))?;
    let lf = home.join("copies-serve.lock");
    let f = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lf)
        .map_err(|e| format!("open {}: {e}", lf.display()))?;
    let pf = home.join("copies-serve.port");
    match f.try_lock() {
        Ok(()) => {
            let _ = std::fs::write(&pf, port.to_string());
            Ok(f)
        }
        Err(std::fs::TryLockError::WouldBlock) => {
            let at = std::fs::read_to_string(&pf).ok().map(|p| format!(" (127.0.0.1:{})", p.trim())).unwrap_or_default();
            Err(format!(
                "another gate serve{at} runs the copy Studios (one serve per PC does), so this one doesn't. Use that serve's --port for gate studio/copy commands, or stop it and start this one again"
            ))
        }
        Err(std::fs::TryLockError::Error(e)) => Err(format!("lock {}: {e}", lf.display())),
    }
}

/// Overrides budget fields from a JSON object such as `{"maxStudios": 2}`.
pub fn apply_budget(b: &mut Budget, v: &Value) -> Result<(), String> {
    let Some(o) = v.as_object() else { return Err("expected a JSON object such as {\"maxStudios\": 2}".into()) };
    for (k, x) in o {
        let n = x.as_u64().ok_or_else(|| format!("{k} must be a whole number"))?;
        match k.as_str() {
            "maxStudios" => b.max_studios = n as usize,
            "minFreeAfterLaunchMb" => b.min_free_after_launch_mb = n,
            "launchEstimateMb" => b.launch_estimate_mb = n,
            "processMemoryCapMb" => b.process_memory_cap_mb = n,
            "watchdogFloorMb" => b.watchdog_floor_mb = n,
            "idleAfterSecs" => b.idle_after_secs = n,
            _ => return Err(format!("unknown budget field {k}")),
        }
    }
    Ok(())
}

/// The last `n` non-blank lines of the newest `*.log` in `dir` written since `since` (Studio
/// writes one log per start). None when there is none. With several Studios starting at once
/// the newest log may be another one's; the report says which file it read.
pub fn newest_log_tail(dir: &Path, since: SystemTime, n: usize) -> Option<(PathBuf, Vec<String>)> {
    use std::io::{Read, Seek, SeekFrom};
    let since = since.checked_sub(Duration::from_secs(2)).unwrap_or(since);
    let newest = std::fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .filter(|e| e.path().extension().is_some_and(|x| x.eq_ignore_ascii_case("log")))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .filter(|(m, _)| *m >= since)
        .max_by_key(|(m, _)| *m)?
        .1;
    let mut f = std::fs::File::open(&newest).ok()?;
    let len = f.metadata().ok()?.len();
    f.seek(SeekFrom::Start(len.saturating_sub(64 * 1024))).ok()?;
    let mut buf = vec![];
    f.read_to_end(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf);
    let lines: Vec<String> = text.lines().filter(|l| !l.trim().is_empty()).map(String::from).collect();
    let tail = lines[lines.len().saturating_sub(n)..].to_vec();
    Some((newest, tail))
}

/// One Studio serve started and holds.
struct Held {
    job: StudioJob,
    seq: u64,
    started: Instant,
    started_at: SystemTime,
    /// Last sign of use (a push, an edit); idle seconds count from here.
    active: Instant,
    state: CopyState,
    /// Launch to the plugin's first `begin`.
    boot_ms: Option<u64>,
    /// Last request from the copy's plugin session (the heartbeat).
    seen: Option<Instant>,
    /// When serve asked the plugin to close Studio (`quit`).
    quit_asked: Option<Instant>,
    /// What the plugin said about closing (`POST /gate/quitting`).
    quit_report: Option<Value>,
    /// The push serve makes into the copy when its plugin first connects: None until then.
    first_push: Option<Value>,
}

impl Held {
    fn plugin_live(&self, stuck_after: Duration) -> bool {
        self.state == CopyState::Up && self.seen.is_some_and(|t| t.elapsed() < stuck_after)
    }
}

#[derive(Default)]
struct Inner {
    held: BTreeMap<String, Held>,
    seq: u64,
    /// Why gate last stopped something of a copy (low RAM, exited by itself, boot timeout).
    last_kill: BTreeMap<String, String>,
    /// What the orphan sweep at serve start found.
    orphans: Vec<Value>,
    /// The last watchdog plan that stopped anything.
    last_watchdog: Option<Value>,
}

pub struct Studios {
    pub copies: Copies,
    pub cfg: Config,
    inner: Mutex<Inner>,
}

/// An HTTP status and JSON body.
pub type Reply = (u16, Value);

fn err(code: u16, msg: impl Into<String>) -> Reply {
    (code, json!({"error": msg.into()}))
}

fn mb(bytes: u64) -> u64 {
    bytes.div_ceil(1024 * 1024)
}

/// Whether serve holds a Studio for a copy, as push routing needs it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hold {
    /// None runs, or one someone opened by hand.
    NotHeld,
    Booting,
    Running,
}

impl Studios {
    pub fn new(copies: Copies, cfg: Config) -> Studios {
        Studios { copies, cfg, inner: Mutex::new(Inner::default()) }
    }

    /// Serve start: every registry state a dead serve left (booting/up/stuck) goes back to down,
    /// since nothing of an earlier serve survives it.
    pub fn reset_registry(&self) -> Result<(), String> {
        if !self.copies.registry_file().exists() {
            return Ok(());
        }
        self.copies.update(|reg| {
            for c in &mut reg.copies {
                c.state = CopyState::Down;
                c.pid = None;
            }
            Ok(())
        })
    }

    fn inner(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn studio_exe(&self) -> Result<PathBuf, String> {
        match &self.cfg.exe {
            Some(p) => Ok(p.clone()),
            None => runner::find_studio(&runner::default_versions_root()?),
        }
    }

    /// The executable name the orphan sweep looks for.
    fn exe_name(&self) -> String {
        self.cfg.exe.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| runner::STUDIO_EXE.into())
    }

    /// Starts copy `id`'s hidden Studio, or reports the one already running.
    pub fn up(&self, id: &str) -> Reply {
        let entry = match self.copies.get(id) {
            Ok(Some(e)) => e,
            Ok(None) => return err(404, format!("no copy {id}. gate copy list shows the copies there are; gate copy new makes one")),
            Err(e) => return err(500, e),
        };
        let mut inner = self.inner();
        self.reap(&mut inner);
        if let Some(h) = inner.held.get(id) {
            return (200, up_reply(&entry, h, true));
        }
        if !entry.file.is_file() {
            return err(409, format!("{} is missing. Remove the copy (gate copy rm {id}) and make it again (gate copy new)", entry.file.display()));
        }
        if entry.lock_file().exists() {
            return err(
                409,
                format!(
                    "another Studio has {} open ({} exists), not one gate started. Close it first; one Studio per copy",
                    entry.file.display(),
                    entry.lock_file().display()
                ),
            );
        }
        let free = match (self.cfg.free_ram)() {
            Ok(f) => f,
            Err(e) => return err(500, e),
        };
        if let Err(e) = runner::admit(&self.cfg.budget, inner.held.len(), free) {
            return (409, json!({"error": e, "retry": true}));
        }
        let exe = match self.studio_exe() {
            Ok(x) => x,
            Err(e) => return err(500, e),
        };
        let mut opts = LaunchOptions::new(exe, runner::interactive_args(&entry.file));
        opts.desktop = self.cfg.desktop.clone();
        opts.process_memory_cap_mb = Some(self.cfg.budget.process_memory_cap_mb);
        opts.cwd = entry.file.parent().map(Path::to_path_buf);
        let started_at = SystemTime::now();
        let job = match runner::launch(&opts) {
            Ok(j) => j,
            Err(e) => return err(500, format!("couldn't start a hidden Studio for {id}: {e}")),
        };
        inner.seq += 1;
        let now = Instant::now();
        let h = Held {
            job,
            seq: inner.seq,
            started: now,
            started_at,
            active: now,
            state: CopyState::Booting,
            boot_ms: None,
            seen: None,
            quit_asked: None,
            quit_report: None,
            first_push: None,
        };
        if let Err(e) = self.copies.set_state(id, CopyState::Booting, Some(h.job.pid())) {
            eprintln!("gate: copy {id}: couldn't record its state: {e}");
        }
        inner.last_kill.remove(id);
        let reply = up_reply(&entry, &h, false);
        inner.held.insert(id.to_string(), h);
        (200, reply)
    }

    /// Stops copy `id`'s Studio, if serve holds one: asks its plugin to close Studio first when
    /// it is connected, then kills the job. The file stays.
    pub fn down(&self, id: &str) -> Reply {
        match self.stop_gracefully(id, None) {
            Some(mut v) => {
                v["id"] = json!(id);
                v["stopped"] = json!(true);
                (200, v)
            }
            None => (200, json!({"id": id, "stopped": false, "quitAsked": false, "closedBy": null, "quitReport": null})),
        }
    }

    /// Asks the copy's plugin to close Studio (when it is connected), waits up to
    /// `cfg.quit_wait` for Studio to exit or its lock file to go, then kills the job. Never holds
    /// the supervisor's lock while it waits (the plugin's outbox poll needs it). None when serve
    /// holds no Studio for `id`.
    fn stop_gracefully(&self, id: &str, why: Option<&str>) -> Option<Value> {
        let lock = crate::copies::lock_file(&self.copies.file(id));
        let ask = {
            let mut inner = self.inner();
            let h = inner.held.get_mut(id)?;
            let live = h.plugin_live(self.cfg.stuck_after) && h.job.is_alive();
            if live {
                h.quit_asked = Some(Instant::now());
            }
            live
        };
        let had_lock = lock.exists();
        let mut closed = false;
        if ask {
            let t = Instant::now();
            while t.elapsed() < self.cfg.quit_wait {
                std::thread::sleep(Duration::from_millis(100));
                let alive = self.inner().held.get(id).map(|h| h.job.is_alive());
                match alive {
                    None => break, // stopped by someone else meanwhile
                    Some(false) => {
                        closed = true;
                        break;
                    }
                    Some(true) if had_lock && !lock.exists() => {
                        closed = true;
                        break;
                    }
                    _ => {}
                }
            }
        }
        let mut inner = self.inner();
        let report = inner.held.get(id).and_then(|h| h.quit_report.clone());
        if !self.stop(&mut inner, id, why) {
            return None;
        }
        Some(json!({
            "quitAsked": ask,
            "closedBy": if closed { "plugin" } else { "kill" },
            "quitReport": report,
        }))
    }

    /// Kills and forgets one held Studio; true if there was one.
    fn stop(&self, inner: &mut Inner, id: &str, why: Option<&str>) -> bool {
        let Some(h) = inner.held.remove(id) else { return false };
        let _ = h.job.kill();
        let _ = h.job.wait(Duration::from_secs(10));
        // Closes the job handle (the stub off Windows has nothing to close).
        #[cfg_attr(not(windows), allow(dropping_copy_types, clippy::drop_non_drop))]
        drop(h);
        // A killed Studio leaves its lock file behind: it would block `copy rm` and the next `up`.
        let lock = crate::copies::lock_file(&self.copies.file(id));
        let _ = std::fs::remove_file(lock);
        if let Some(w) = why {
            inner.last_kill.insert(id.to_string(), w.to_string());
        }
        let _ = self.copies.set_state(id, CopyState::Down, None);
        true
    }

    /// Forgets Studios that exited by themselves (closed, crashed, killed from outside).
    fn reap(&self, inner: &mut Inner) {
        let gone: Vec<(String, Option<u32>, bool)> = inner
            .held
            .iter()
            .filter(|(_, h)| !h.job.is_alive())
            .map(|(id, h)| (id.clone(), h.job.exit_code(), h.quit_asked.is_some()))
            .collect();
        for (id, code, asked) in gone {
            let code = code.map(|c| c.to_string()).unwrap_or_else(|| "?".into());
            let why = if asked {
                format!("Studio closed when gate asked it to (exit code {code})")
            } else {
                format!("Studio exited by itself (exit code {code})")
            };
            self.stop(inner, &id, Some(&why));
        }
    }

    /// Whether serve holds a Studio for copy `id`, and whether it is still booting.
    pub fn hold(&self, id: &str) -> Hold {
        match self.inner().held.get(id) {
            None => Hold::NotHeld,
            Some(h) if h.state == CopyState::Booting => Hold::Booting,
            Some(_) => Hold::Running,
        }
    }

    /// The plugin in copy `id`'s Studio began a session (it read `ServerStorage.GateCopy`), so
    /// the copy is up. Returns false when serve didn't start it (someone opened the file by hand).
    pub fn copy_began(&self, id: &str) -> bool {
        let mut inner = self.inner();
        let Some(h) = inner.held.get_mut(id) else { return false };
        h.state = CopyState::Up;
        h.active = Instant::now();
        h.seen = Some(Instant::now());
        h.boot_ms.get_or_insert(h.started.elapsed().as_millis() as u64);
        let pid = h.job.pid();
        let _ = self.copies.set_state(id, CopyState::Up, Some(pid));
        true
    }

    /// A request from copy `id`'s plugin session: it is alive. A `stuck` copy is `up` again.
    pub fn heartbeat(&self, id: &str) {
        let mut inner = self.inner();
        let Some(h) = inner.held.get_mut(id) else { return };
        h.seen = Some(Instant::now());
        if h.state == CopyState::Stuck {
            h.state = CopyState::Up;
            let pid = h.job.pid();
            let _ = self.copies.set_state(id, CopyState::Up, Some(pid));
        }
    }

    /// A push, test, play or edit in copy `id` (resets its idle time).
    pub fn touch(&self, id: &str) {
        if let Some(h) = self.inner().held.get_mut(id) {
            h.active = Instant::now();
        }
    }

    /// Whether serve has asked copy `id`'s plugin to close Studio (the outbox then says `quit`).
    pub fn quit_wanted(&self, id: &str) -> bool {
        self.inner().held.get(id).is_some_and(|h| h.quit_asked.is_some())
    }

    /// What the plugin said when it tried to close Studio.
    pub fn quit_reported(&self, id: &str, report: Value) {
        if let Some(h) = self.inner().held.get_mut(id) {
            h.quit_report = Some(report);
        }
    }

    /// True once per launch, for the plugin's first full upload: serve then pushes the copy's
    /// project into it.
    pub fn take_first_push(&self, id: &str) -> bool {
        let mut inner = self.inner();
        let Some(h) = inner.held.get_mut(id) else { return false };
        if h.first_push.is_some() {
            return false;
        }
        h.first_push = Some(json!({"state": "planning"}));
        true
    }

    /// Records how the first push into copy `id` went (shown as `firstPush`).
    pub fn set_first_push(&self, id: &str, v: Value) {
        if let Some(h) = self.inner().held.get_mut(id) {
            h.first_push = Some(v);
        }
    }

    /// One watchdog pass: forget exited Studios; kill copies that never booted (with the log
    /// tail); mark ones whose plugin went quiet `stuck`; then, below the RAM floor, stop what
    /// the runner's policy picks. Serve calls it every `cfg.watchdog_every`.
    pub fn tick(&self) {
        let mut stops: Vec<(String, String)> = vec![];
        {
            let mut inner = self.inner();
            self.reap(&mut inner);
            // Boot timeout: Studio started but the plugin never began.
            let late: Vec<(String, SystemTime)> = inner
                .held
                .iter()
                .filter(|(_, h)| h.state == CopyState::Booting && h.started.elapsed() >= self.cfg.boot_timeout)
                .map(|(id, h)| (id.clone(), h.started_at))
                .collect();
            for (id, since) in late {
                let why = self.boot_timeout_message(since);
                eprintln!("gate: copy {id}: {why}");
                self.stop(&mut inner, &id, Some(&why));
            }
            // Stuck: Studio lives but its plugin stopped reporting.
            for (id, h) in inner.held.iter_mut() {
                if h.state == CopyState::Up && h.seen.is_none_or(|t| t.elapsed() >= self.cfg.stuck_after) && h.job.is_alive() {
                    h.state = CopyState::Stuck;
                    let _ = self.copies.set_state(id, CopyState::Stuck, Some(h.job.pid()));
                }
            }
            if inner.held.is_empty() {
                return;
            }
            let Ok(free) = (self.cfg.free_ram)() else { return };
            let running: Vec<Running> = inner
                .held
                .iter()
                .map(|(id, h)| Running {
                    id: id.clone(),
                    started_seq: h.seq,
                    interactive: true,
                    idle_secs: h.active.elapsed().as_secs(),
                    main_pid: h.job.pid(),
                    processes: h.job.memory().unwrap_or_default(),
                })
                .collect();
            let plan = runner::watchdog(&self.cfg.budget, free, &running);
            if plan.stops.is_empty() && plan.still_short_mb == 0 {
                return;
            }
            for s in &plan.stops {
                match s {
                    Stop::Studio { id, reason } => stops.push((id.clone(), reason.clone())),
                    Stop::Children { id, pids, reason } => {
                        eprintln!("gate: killing copy {id}'s test processes {pids:?}: {reason}");
                        if let Some(h) = inner.held.get(id) {
                            for pid in pids {
                                let _ = h.job.kill_process(*pid);
                            }
                        }
                        inner.last_kill.insert(id.clone(), format!("{reason}; its multiplayer test processes were killed"));
                    }
                }
            }
            inner.last_watchdog = Some(json!({"at": crate::auth::iso(crate::auth::now()), "freeRamMb": free, "plan": plan}));
        }
        // Outside the lock: a graceful stop waits for the plugin, whose outbox poll needs it.
        for (id, reason) in stops {
            eprintln!("gate: stopping copy {id}'s Studio: {reason}");
            self.stop_gracefully(&id, Some(&reason));
        }
    }

    fn boot_timeout_message(&self, since: SystemTime) -> String {
        let secs = self.cfg.boot_timeout.as_secs_f64();
        let mut why = format!(
            "boot timeout: the Gate plugin in the copy didn't connect within {secs} s, so gate killed its Studio. Usually Studio isn't signed in, a dialog is waiting on the hidden desktop, or the Gate plugin isn't installed (gate plugin install) or lacks HTTP permission"
        );
        match self.cfg.logs().and_then(|d| newest_log_tail(&d, since, LOG_TAIL_LINES)) {
            Some((file, lines)) => why += &format!(". Last lines of Studio's newest log ({}):\n{}", file.display(), lines.join("\n")),
            None => why += ". No Studio log written since the launch was found",
        }
        why
    }

    /// Serve start: finds Studios running a `gate-*.rbxl` that this serve doesn't hold, and
    /// kills those whose command line names a file under `~/.gate/copies` (an earlier serve's
    /// copies) and that have no window on the caller's (the person's) desktop. Others are only
    /// reported. Returns what it found.
    pub fn sweep(&self) -> Result<Vec<Value>, String> {
        let held: Vec<u32> = self.inner().held.values().flat_map(|h| h.job.processes().unwrap_or_default()).collect();
        let found = runner::sweep_orphans_named(&self.exe_name(), &held)?;
        let root = self.copies.home.join("copies");
        let out: Vec<Value> = found
            .into_iter()
            .map(|o| {
                let ours = names_file_under(&o, &root);
                // A copy file someone opened in a Studio on their own screen (double-click) is
                // theirs, unsaved work and all: only Studios off-screen (a dead serve's, on the
                // hidden desktop) are killed.
                let on_screen = ours && runner::has_window_on_this_desktop(o.pid);
                let killed = ours && !on_screen && runner::kill_pid(o.pid).is_ok();
                json!({"pid": o.pid, "file": o.file, "gateCopy": ours, "onScreen": on_screen, "killed": killed})
            })
            .collect();
        self.inner().orphans = out.clone();
        Ok(out)
    }

    /// Stops every held Studio (serve is stopping and can't answer a plugin any more: kill).
    pub fn stop_all(&self) {
        let mut inner = self.inner();
        let ids: Vec<String> = inner.held.keys().cloned().collect();
        for id in ids {
            self.stop(&mut inner, &id, None);
        }
    }

    /// The budget now: `{studios, maxStudios, freeRamMb, ...the limits}`.
    pub fn budget(&self) -> Value {
        let studios = self.inner().held.len();
        budget_json(&self.cfg.budget, studios, (self.cfg.free_ram)().ok())
    }

    /// Every registered copy with its live state.
    pub fn list(&self) -> Reply {
        let reg = match self.copies.load() {
            Ok(r) => r,
            Err(e) => return err(500, e),
        };
        let mut inner = self.inner();
        self.reap(&mut inner);
        let copies: Vec<Value> = reg.copies.iter().map(|c| live_json(c, inner.held.get(&c.id), inner.last_kill.get(&c.id))).collect();
        let budget = budget_json(&self.cfg.budget, inner.held.len(), (self.cfg.free_ram)().ok());
        let mut v = json!({"copies": copies, "budget": budget, "serve": true});
        if !inner.orphans.is_empty() {
            v["orphans"] = json!(inner.orphans);
        }
        if let Some(w) = &inner.last_watchdog {
            v["lastWatchdog"] = w.clone();
        }
        (200, v)
    }

    /// Routes a CLI request; None if `path` isn't one of the supervisor's.
    pub fn handle(&self, method: &str, path: &str, body: &[u8]) -> Option<Reply> {
        let id = || -> Result<String, Reply> {
            let v: Value = serde_json::from_slice(body).map_err(|e| err(400, format!("bad request: {e}")))?;
            v.get("id").and_then(Value::as_str).map(String::from).ok_or_else(|| err(400, "the request names no copy id"))
        };
        Some(match (method, path) {
            ("GET", "/gate/copies") => self.list(),
            ("POST", "/gate/studio/up") => match id() {
                Ok(id) => self.up(&id),
                Err(e) => e,
            },
            ("POST", "/gate/studio/down") => match id() {
                Ok(id) => self.down(&id),
                Err(e) => e,
            },
            _ => return None,
        })
    }
}

impl Drop for Studios {
    fn drop(&mut self) {
        self.stop_all();
    }
}

/// The supervisor's routes (`GET /gate/copies`, `POST /gate/studio/up|down`).
pub fn is_route(method: &str, path: &str) -> bool {
    matches!((method, path), ("GET", "/gate/copies") | ("POST", "/gate/studio/up") | ("POST", "/gate/studio/down"))
}

fn names_file_under(o: &Orphan, root: &Path) -> bool {
    let norm = |s: &str| s.replace('/', "\\").to_ascii_lowercase();
    let root = norm(&root.to_string_lossy());
    let root = root.trim_start_matches(r"\\?\");
    let line = norm(&o.command_line);
    let file = norm(&o.file);
    line.contains(&format!("{root}\\")) && line.contains(&file)
}

pub fn budget_json(b: &Budget, studios: usize, free: Option<u64>) -> Value {
    json!({
        "studios": studios, "maxStudios": b.max_studios, "freeRamMb": free,
        "minFreeAfterLaunchMb": b.min_free_after_launch_mb, "launchEstimateMb": b.launch_estimate_mb,
        "processMemoryCapMb": b.process_memory_cap_mb, "watchdogFloorMb": b.watchdog_floor_mb,
        "idleAfterSecs": b.idle_after_secs,
    })
}

/// A copy's state when serve holds no Studio for it: `orphan` when its worktree is gone,
/// else `down`.
pub fn resting_state(c: &CopyEntry) -> CopyState {
    match &c.worktree {
        Some(w) if !w.exists() => CopyState::Orphan,
        _ => CopyState::Down,
    }
}

fn state_note(h: &Held) -> Option<String> {
    match h.state {
        CopyState::Booting => Some(BOOTING_NOTE.into()),
        CopyState::Stuck => Some(format!(
            "stuck: Studio runs but its Gate plugin hasn't reported for {} s (a dialog on the hidden desktop, or a script hanging Studio?). gate studio down, then up, restarts it",
            h.seen.map(|t| t.elapsed().as_secs()).unwrap_or(0)
        )),
        _ => None,
    }
}

fn live_json(c: &CopyEntry, h: Option<&Held>, last_kill: Option<&String>) -> Value {
    let mut v = copy_json(c);
    v["lastKill"] = json!(last_kill);
    match h {
        Some(h) => {
            let procs = h.job.memory().unwrap_or_default();
            v["state"] = json!(h.state.as_str());
            v["pid"] = json!(h.job.pid());
            v["ramMb"] = json!(mb(procs.iter().map(|p| p.private_bytes).sum()));
            v["workingSetMb"] = json!(mb(procs.iter().map(|p| p.working_set_bytes).sum()));
            v["processes"] = json!(procs.len());
            v["idleSecs"] = json!(h.active.elapsed().as_secs());
            v["upSecs"] = json!(h.started.elapsed().as_secs());
            v["bootMs"] = json!(h.boot_ms);
            v["secondsSinceSeen"] = json!(h.seen.map(|t| t.elapsed().as_secs()));
            v["firstPush"] = h.first_push.clone().unwrap_or(Value::Null);
            v["note"] = json!(state_note(h));
        }
        None => {
            v["state"] = json!(resting_state(c).as_str());
            v["pid"] = Value::Null;
            v["ramMb"] = Value::Null;
            v["idleSecs"] = Value::Null;
            v["bootMs"] = Value::Null;
            v["firstPush"] = Value::Null;
        }
    }
    v
}

fn up_reply(c: &CopyEntry, h: &Held, already: bool) -> Value {
    json!({
        "id": c.id, "pid": h.job.pid(), "studioName": c.studio_name(), "state": h.state.as_str(),
        "file": crate::copies::display_path(&c.file), "alreadyUp": already, "bootMs": h.boot_ms,
        "desktop": h.job.desktop(), "project": c.project.as_deref().map(crate::copies::display_path),
        "note": state_note(h),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budget_overrides() {
        let mut b = Budget::default();
        apply_budget(&mut b, &json!({"maxStudios": 1, "watchdogFloorMb": 10})).unwrap();
        assert_eq!((b.max_studios, b.watchdog_floor_mb), (1, 10));
        assert!(apply_budget(&mut b, &json!({"nope": 1})).unwrap_err().contains("unknown"));
        assert!(apply_budget(&mut b, &json!({"maxStudios": "x"})).unwrap_err().contains("whole number"));
        assert!(apply_budget(&mut b, &json!([1])).is_err());
    }

    #[test]
    fn orphan_kill_only_under_copies() {
        let root = Path::new(r"C:\Users\x\.gate\copies");
        let o = |line: &str| Orphan { pid: 1, file: runner::gate_place_file(line).unwrap(), command_line: line.into() };
        assert!(names_file_under(&o(r#""C:\S\RobloxStudioBeta.exe" "C:\Users\X\.gate\copies\a\gate-a.rbxl""#), root));
        assert!(names_file_under(&o(r#"Studio.exe C:/Users/x/.gate/copies/a/gate-a.rbxl"#), root));
        assert!(!names_file_under(&o(r#"Studio.exe "D:\elsewhere\gate-a.rbxl""#), root));
        assert!(!names_file_under(&o(r#"Studio.exe "C:\Users\x\.gate\copies-old\gate-a.rbxl""#), root));
    }

    #[test]
    fn resting_state_marks_lost_worktrees() {
        let mut c: CopyEntry = serde_json::from_value(json!({
            "id": "a", "file": "x", "sourcePlace": 1, "version": null, "base": "", "worktree": null,
            "commit": null, "created": ""
        }))
        .unwrap();
        assert_eq!(resting_state(&c), CopyState::Down);
        c.worktree = Some(PathBuf::from("Z:/surely/not/here/gate-test"));
        assert_eq!(resting_state(&c), CopyState::Orphan);
        c.worktree = Some(std::env::temp_dir());
        assert_eq!(resting_state(&c), CopyState::Down);
    }
}

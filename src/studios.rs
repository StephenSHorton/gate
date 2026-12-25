//! The copy supervisor inside `gate serve`: starts and stops each copy's hidden Studio through
//! `runner`, holds every job handle (so copies die with serve), applies the low-RAM watchdog,
//! the boot timeout and the heartbeat check every 5 s, and sweeps orphan copy Studios when serve
//! starts. Design: docs/design/place-copies.md section 3.
//!
//! Endpoints (CLI):
//! - `POST /gate/studio/up {id, sound?, force?}` -> `{id, pid, studioName, state, file, alreadyUp, bootMs, note,
//!   sound, soundNote}`; `sound: true` (`gate studio up --sound`) starts it from Studio's normal
//!   folder and never mutes it;
//!   409 `signedOut: true` while Studio is known to be signed out (see below; `force: true` tries
//!   anyway), 404 no such copy, 409 another Studio holds the file, 409 `retry: true` no slot or RAM,
//!   with `waitingFor` (`slot`, `memory`, `serve`, `install`: Studio's folder changed in the last minute, `stop`: the copy's Studio is being stopped, `sign-in`: another Studio is signing in) and `room` (`runner::Room`: free RAM, the
//!   measured per-Studio size, what held Studios will still grow into) (`gate studio up --wait`
//!   retries), 500 the launch failed.
//! - `POST /gate/studio/down {id}` -> `{id, stopped}` (stopped false: it wasn't running). Serve
//!   kills the job at once, or once its sign-in is over (see "Signing in"): a plugin can't close
//!   Studio (`game:Shutdown()` lacks the capability, S3), so there is nothing else to wait for.
//!   The copy's file stays.
//! - `POST /gate/copy/refresh {id, sha256, version, saved?}` (`gate copy refresh`, after it put the
//!   newer base in `~/.gate/bases/<placeId>/<sha256>.rbxl`) -> `{id, changed, stopped,
//!   restarted, up, base, previousBase, pid, state, note}`: rewrites the copy's file from that
//!   base (marker kept) and, if serve held its Studio, stops it and starts it again in one lock
//!   hold, so the first push on connect re-applies the branch. 409 `inUse: true` while the
//!   copy plays, runs a multiplayer test or (serve's route thread, `Gate::begin_refresh`) a
//!   push or world job, which also can't start in it until the refresh is over; 409 with
//!   nothing changed while a Studio can't be started again (sign-in, handover, can't hide);
//!   409 for a `gate test` place or a base not cached.
//! - `GET  /gate/copies` -> `{copies:[...], budget:{studios, testStudios, maxStudios, freeRamMb,
//!   perStudioMb, measuredMb, reserveMb, fits, fitsTests, ...}}`;
//!   each copy has `stale` (`gate copy prune` removes those) and `behindSecs` (seconds since its
//!   base was saved, from `baseSaved`; null when unknown).
//! - `POST /gate/activity {id}` (the Gate plugin in Play's server DataModel of copy `id`, every
//!   5 s while Play runs) -> `{id, held}`: the copy is playing, so it isn't idle.
//!
//! The plugin side (protocol 5, see `server`): a copy's plugin `begin`s with `copy:{id}`, which
//! calls [`Studios::copy_began`] (state `up`, `bootMs`); every request from its session is a
//! heartbeat ([`Studios::heartbeat`]); pushes, edits and play reset idle time
//! ([`Studios::touch`], [`Studios::playing`]). The plugin reports Play and edits in its
//! `scripts` posts and from Play's server DataModel (`POST /gate/activity`); each watchdog pass
//! also counts a copy whose job holds a second Studio process (a multiplayer test) as in use.
//! A copy still `booting` after `bootTimeoutSecs` (45) with no sign that it moves (`boot`: new steps
//! in its own log, or a PC whose CPU is full) is stuck: it is killed and started once more; stuck
//! again, it is killed for good with the tail of Studio's newest log since the first launch in
//! `lastKill`. One that still moves gets more time, up to `bootMaxSecs` (180), and is then killed
//! with no retry. There is no retry either when serve refused the plugin's `begin`. An `up`
//! copy whose plugin went quiet for `stuckAfterSecs` (30)
//! while Studio lives is `stuck` until the plugin is heard again.
//!
//! Signed out: each pass reads every booting Studio's own log (`studio_log::own`). One that shows
//! the sign-in page is stopped, with no retry, and serve remembers it ([`SignedOut`]): it starts no
//! Studio, and says why at once ([`SIGNED_OUT`]), until a Studio log shows a later sign-in, a
//! copy started later connects, or `sign_in_probe` has gone by since the last try (then the next
//! `up` may try once). Only in memory: a new serve finds out at its first boot. On a Mac such a
//! boot is stopped too (`gate_mac::sign_in`), without the memory.
//!
//! Signing in (Windows; a Mac's kill waits by itself, `gate_mac::sign_in`): Studio's refresh token is
//! used up as Studio renews it, so one killed before the new token is saved can sign the person out of
//! every Studio. gate therefore never stops a Studio whose own log, read at that moment, says a login
//! is under way or went through less than `Config.sign_in_settle` (2 s) ago (`studio_log::busy`); nor
//! one with a multiplayer test's server or client that logs in. It waits at most `Config.sign_in_cap`
//! (15 s) from when the stop was first wanted, below the hard RAM floor [`CRITICAL_CAP`] (5 s). What
//! someone asked for ([`Studios::stop_these`], refresh, serve stopping) waits without the Studios
//! lock, and an `up` meanwhile waits for it and starts a new Studio; the watchdog puts the stop off to a
//! later pass ([`Studios::put_off`]). A Studio without a log
//! is stopped at once. Handed over copies aren't stopped. Nothing can guard a serve that is itself
//! killed (Ctrl-C, its window closed): Windows ends its jobs with it.
//!
//! One start at a time: two Studios that renew that token at once sign the person out too. So no start
//! (`up`, a boot retry, the restart of a refresh) goes through while another Studio, gate's or the
//! person's, may be signing in ([`Studios::signing_in`]; `Config.start_turns` on Windows): `409 retry`
//! with `waitingFor: "sign-in"`, which the CLI waits for without `--wait` too. The first in line
//! starts next. gate can't hold back the person's own starts, nor the server and clients of a
//! multiplayer test, which Studio starts together.
//!
//! Handover (design "Serve without restarts"): `gate serve stop --handover` calls
//! [`Studios::hand_over`], which leaves every copy's job handle inside its own Studio
//! (`runner::StudioJob::hand_off`) and writes `~/.gate/handover.json`; the next serve calls
//! [`Studios::adopt_handover`] before its registry reset and orphan sweep, takes the jobs back
//! (`runner::adopt`) and holds those copies as if it had started them. `gate test` places are
//! killed, never handed over (their run lives in the old serve).
//!
//! Sound (design "Sound"): on Windows a Studio starts from gate's own Studio folder
//! (`studio_dir`, `Config.studio_root`), and serve's mute thread ([`mute_loop`]) mutes the audio
//! sessions of every process in its job (`mute`); each copy reports `sound` (`on`, `pending`,
//! `muted`, `notMuted` with `soundNote`). gate never starts a Studio with sound by its own choice: a
//! boot retry starts from gate's folder again, after a look whether that folder is broken (then a
//! new one is made, [`Studios::mend`]); where no folder can be made the start fails and says why.
//! Only `--sound` starts from Studio's normal folder. Nothing about it is remembered: every start
//! tries gate's folder anew.
//!
//! Settings guard (`settings_guard`): before a launch serve snapshots the person's Studio
//! settings files; when a copy's Studio closes by itself it puts back what that copy wrote as it
//! closed (a Studio gate kills writes nothing), and each watchdog pass keeps older changes as
//! the person's.

use crate::boot::{Boot, Limits, Sign, Verdict};
use crate::copies::{copy_json, CopyEntry, CopyState, Copies};
use crate::mute::{Mixer, Sound};
use crate::queue::{Entry, Need};
use crate::requester::Requester;
use crate::recovery::Cleared;
use crate::runner::{self, Budget, Handoff, LaunchOptions, Measured, Orphan, Room, Running, Stop, StudioJob};
use crate::settings_guard::SettingsGuard;
use crate::studio_log::{self, SignIn};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime};

/// How often serve runs the watchdog, by default.
pub const WATCHDOG_EVERY: Duration = Duration::from_secs(5);

/// Env var naming the Studio executable to start instead of the newest installed one. Tests
/// set it to the fake Studio (`examples/gate-fake-studio.rs`); people shouldn't need it.
pub const STUDIO_EXE_ENV: &str = "GATE_STUDIO_EXE";
/// Env var naming the hidden desktop (default `gate-studio`); tests use their own.
pub const STUDIO_DESKTOP_ENV: &str = "GATE_STUDIO_DESKTOP";
/// Env var naming the folder of Studio's logs (default `%LOCALAPPDATA%\Roblox\logs`; on a Mac `~/Library/Logs/Roblox`).
pub const STUDIO_LOGS_ENV: &str = "GATE_STUDIO_LOGS";
/// Env var naming the folder of the person's Studio settings files the guard keeps (default
/// `%LOCALAPPDATA%\Roblox`). Tests that start serve set it to a temporary folder.
pub const ROBLOX_DIR_ENV: &str = "GATE_ROBLOX_DIR";

/// What gate says wherever a Studio didn't start because nobody is signed in to Studio.
pub const SIGNED_OUT: &str = if cfg!(target_os = "macos") {
    "Studio is signed out: sign in to Roblox Studio on this Mac"
} else {
    "Studio is signed out: sign in to Roblox Studio on this PC"
};

/// Lines of Studio's log a boot timeout reports.
const LOG_TAIL_LINES: usize = 15;

const BOOTING_NOTE: &str = "booting: waiting for the Gate plugin in the copy to connect (usually about 8 s). Once it does, the copy is up and serve pushes the copy's project into it";

/// Where nobody sees a hidden Studio's dialog.
const HIDDEN: &str = if cfg!(target_os = "macos") { "in the hidden Studio" } else { "on the hidden desktop" };

/// The longest a stop waits for a sign-in below the hard RAM floor. Running out of memory takes every
/// Studio down, so it waits less than elsewhere, but it still waits: 99% of 1,687 logins took under
/// 5 s, and a Studio at its login holds little yet.
const CRITICAL_CAP: Duration = Duration::from_secs(5);

/// The longest a waiter in the queue sleeps before it judges again by itself (it is woken
/// sooner by every stop, launch, queue change and watchdog pass).
const QUEUE_LOOK: Duration = Duration::from_secs(1);

/// A waiter no request has held for this long gets no reclaim (its CLI asks again at once, so
/// it has gone; its place lapses at `queue_keep`).
const RECLAIM_DETACHED: Duration = Duration::from_secs(2);

/// A place in line nobody waits on and nobody renewed for [`RECLAIM_DETACHED`]: its CLI went
/// away (a CLI asks again at once). It neither holds back those behind it nor gets a reclaim.
fn detached(e: &Entry) -> bool {
    e.attached == 0 && e.renewed.elapsed() >= RECLAIM_DETACHED
}

/// A `waitingFor` word as a `&'static str` for the queue.
fn waiting_word(w: &str) -> &'static str {
    match w {
        "slot" => "slot",
        "memory" => "memory",
        "sign-in" => "sign-in",
        "serve" => "serve",
        "install" => "install",
        "stop" => "stop",
        _ => "other",
    }
}

/// A reclaim round's snapshot ([`Studios::reclaim_wanted`]).
struct Want {
    /// The waiter it is for.
    id: String,
    need: Need,
    by: Option<Requester>,
    label: String,
    waiting_for: &'static str,
    waited: Duration,
    idle: Vec<runner::Idle>,
    copy_studios: usize,
    room: Room,
}

/// The Gate's half of a reclaim round (lock order Gate -> Studios: neither half is ever called
/// under the Studios lock). Serve's is `server::GateReclaim`; [`NoGate`] has no gate work.
pub trait ReclaimGate: Send + Sync {
    /// In one hold of the Gate lock: drops the `candidates` (in reclaim order) with gate work in
    /// them (a job queued or sent, a `gate test --copy` run, a `gate world` hold, a refresh, a
    /// reclaim already), lets `pick` choose from the rest, and marks what it chose as being
    /// reclaimed (every job into those copies is refused with `retry` until [`ReclaimGate::release`]).
    fn claim(&self, candidates: &[String], pick: &mut dyn FnMut(&[String]) -> Vec<String>) -> Vec<String>;
    /// Takes the marks off `ids` and ends the sessions of the ones `stopped`, in one hold.
    fn release(&self, ids: &[String], stopped: &[String]);
    /// Whether stopping claimed copy `id` would lose world edits not pulled to disk (design
    /// shared-studios.md, "After review"): its plugin reads the worktree's declared units and
    /// terrain, waiting at most `wait` for the answer, never under the Studios lock. A verdict that
    /// isn't [`WorldCheck::Clean`] is remembered, so `claim` passes the copy over until a world job
    /// goes into it, its Studio starts again, or the verdict ages out.
    fn world_check(&self, id: &str, wait: Duration) -> WorldCheck;
}

/// A claimed copy's world as reclaim's check found it ([`ReclaimGate::world_check`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorldCheck {
    /// Nothing unpulled, or no world folder to look at: may be stopped.
    Clean,
    /// These units (`terrain:<box>`, `terrain:slots`) hold edits not pulled to disk.
    Unpulled(Vec<String>),
    /// Couldn't tell (no answer in time, a plugin without world jobs, a job in the way, a world
    /// that doesn't read): kept running.
    Unknown(String),
}

impl WorldCheck {
    /// Why it keeps the copy running (`reclaimSkipped`'s `why`), or None when clean.
    pub fn why(&self) -> Option<String> {
        match self {
            WorldCheck::Clean => None,
            WorldCheck::Unpulled(u) => Some(format!("unpulled world: {}", u.join(", "))),
            WorldCheck::Unknown(w) => Some(format!("world unknown: {w}")),
        }
    }
}

/// A [`ReclaimGate`] with no gate work (tests of the Studios half alone).
pub struct NoGate;

impl ReclaimGate for NoGate {
    fn claim(&self, candidates: &[String], pick: &mut dyn FnMut(&[String]) -> Vec<String>) -> Vec<String> {
        pick(candidates)
    }
    fn release(&self, _: &[String], _: &[String]) {}
    fn world_check(&self, _: &str, _: Duration) -> WorldCheck {
        WorldCheck::Clean
    }
}

/// A reclaim round's marks ([`ReclaimGate::claim`]): dropped, even by a panic or an early
/// return, it takes them off and ends the sessions of the copies it stopped, so a copy never
/// stays closed to jobs.
pub struct ReclaimMark {
    pub gate: Arc<dyn ReclaimGate>,
    pub ids: Vec<String>,
    pub stopped: Vec<String>,
}

impl Drop for ReclaimMark {
    fn drop(&mut self) {
        self.gate.release(&self.ids, &self.stopped);
    }
}

/// The end of a reclaim round's stops (its thread, [`Studios::reclaim_round`]): dropped, even by
/// a panic, it ends the round, takes the waiter's `reclaiming` off, opens the victims it didn't
/// stop again (`stopping` off, same Studio only) and wakes the waiters. Takes the Studios lock:
/// never dropped while a Studios guard is alive.
struct RoundEnd {
    st: Arc<Studios>,
    waiter: String,
    victims: Vec<(String, u64)>,
}

impl Drop for RoundEnd {
    fn drop(&mut self) {
        let mut inner = self.st.inner();
        for (id, seq) in &self.victims {
            if let Some(h) = inner.held.get_mut(id).filter(|h| h.seq == *seq) {
                h.stopping = false;
            }
        }
        if let Some(e) = inner.queue.get_mut(&self.waiter) {
            e.reclaiming = None;
        }
        if let Some(r) = inner.round.as_mut() {
            r.ended = true;
        }
        drop(inner);
        self.st.queue_cv.notify_all();
    }
}

/// What a sign-in-safe stop does with a Studio still signing in once `sign_in_cap` is up: an
/// asked-for stop ([`Studios::stop_these`]) stops it anyway; gate's own choice (a reclaim) leaves
/// it running, as the watchdog's [`Studios::put_off`] does.
#[derive(Clone, Copy, PartialEq, Eq)]
enum AtCap {
    Stop,
    Leave,
}

/// One waiter on a place in line ([`Studios::wait_in_line`]): dropped, even by a panic, it counts
/// itself off the place (`attached`) and renews it, so a place nobody waits on lapses at
/// `queue_keep`. Takes the Studios lock: never dropped while a Studios guard is alive.
struct Attached<'a> {
    st: &'a Studios,
    id: String,
}

impl Drop for Attached<'_> {
    fn drop(&mut self) {
        let mut inner = self.st.inner();
        if let Some(e) = inner.queue.get_mut(&self.id) {
            e.attached = e.attached.saturating_sub(1);
            e.renewed = Instant::now();
        }
    }
}

/// What [`Studios::judge`] says: answer this, or start that.
enum Judged {
    Reply(Reply),
    Start(Box<CopyEntry>),
}

/// How often a stop someone asked for looks whether the sign-in it waits for is over.
const SIGN_IN_POLL: Duration = Duration::from_millis(100);

/// How long past the longest sign-in wait a stop may take (the kill itself gets 10 s).
const STOP_GRACE: Duration = Duration::from_secs(15);

/// A search for a Studio's log that found none holds this long.
const LOOK_HOLDS: Duration = Duration::from_secs(1);

/// Studios log in within this after they start, on a full CPU too (the server and clients of
/// multiplayer tests within 78 s in 110 logs).
const LOGINS: Duration = Duration::from_secs(180);

/// Studios ended because their window wouldn't stay hidden before serve starts no more (macOS).
const MAX_SHOW_KILLS: u32 = 2;

/// Free physical RAM in MB, injectable for tests.
pub type FreeRam = Arc<dyn Fn() -> Result<u64, String> + Send + Sync>;

/// Whether the system says memory is short (`runner::memory_pressure`), injectable for tests.
pub type Pressure = Arc<dyn Fn() -> bool + Send + Sync>;

/// How busy the PC's CPU was since the last call, in percent (`runner::cpu_meter`), injectable for
/// tests. None: unknown.
pub type CpuLoad = Arc<dyn Fn() -> Option<f64> + Send + Sync>;

/// Studios take turns to start, as two that renew the sign-in at once sign the person out
/// (`studio_log::starting`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StartTurns {
    /// The longest a Studio holds up the next start, from its own, if its log never says how its login
    /// went.
    pub limit: Duration,
    /// How long after its login went through the next one may start: the next reads the token this one
    /// saves, and no line of its log says when that is.
    pub settle: Duration,
}

impl Default for StartTurns {
    /// As long as on a Mac (`gate_mac::sign_in`).
    fn default() -> StartTurns {
        StartTurns { limit: Duration::from_secs(30), settle: Duration::from_secs(5) }
    }
}

/// How the supervisor starts and watches Studios.
#[derive(Clone)]
pub struct Config {
    /// Studio to start; None = the newest installed one (`runner::studio_exe`) at each launch.
    pub exe: Option<PathBuf>,
    pub desktop: String,
    pub budget: Budget,
    pub free_ram: FreeRam,
    /// Checked besides `free_ram` when a Studio is to start; stops nothing that runs.
    /// `Config::new` never says short, `Config::load` asks the system.
    pub pressure: Pressure,
    /// Asked once a watchdog pass: a full CPU is why a boot may be slow. `Config::new` never knows,
    /// `Config::load` asks the system.
    pub cpu_load: CpuLoad,
    /// A copy whose plugin hasn't begun this long after launch is killed, unless it still moves
    /// (`boot`).
    pub boot_timeout: Duration,
    /// The most a boot that still moves gets.
    pub boot_max: Duration,
    /// An `up` copy whose plugin hasn't been heard from this long is `stuck`.
    pub stuck_after: Duration,
    /// How often serve runs [`Studios::tick`].
    pub watchdog_every: Duration,
    /// While Studio is known to be signed out, how long after the last try the next `up` may try
    /// again without a sign-in seen in a log.
    pub sign_in_probe: Duration,
    /// The longest a stop waits for a Studio that signs in, from when it was first wanted.
    pub sign_in_cap: Duration,
    /// How long after a login went through its new token may still be unsaved (Studio's log doesn't
    /// say when it is).
    pub sign_in_settle: Duration,
    /// When a start waits for another Studio's sign-in. None: never (`Config::new`, a stand-in Studio;
    /// a Mac goes by `gate_mac::sign_in` instead). `Config::load` sets it on Windows.
    pub start_turns: Option<StartTurns>,
    /// Studio's log folder, for the sign-in and the boot-timeout report. None = [`default_logs`].
    pub log_dir: Option<PathBuf>,
    /// Folder of the person's Studio settings files (`%LOCALAPPDATA%\Roblox`) that
    /// `settings_guard` keeps copies from changing. None: the guard is off (`Config::new`, so
    /// tests never touch the real files); `Config::load` sets it.
    pub roblox_dir: Option<PathBuf>,
    /// gate's own Studio folder (`studio_dir::root`, `~/.gate/studio-win`): copy Studios start
    /// from a folder of links there, and only those are muted (`mute`). None: they start from
    /// the exe itself and nothing is muted (`Config::new`, and serves whose `GATE_STUDIO_EXE`
    /// names a stand-in, so tests never make audio calls). `Config::load` sets it on Windows.
    pub studio_root: Option<PathBuf>,
    /// How long Studio's own folder must have been left alone before gate makes its folder from
    /// it (`studio_dir::QUIET`, set by `Config::load`; zero in `Config::new`, as tests make their
    /// stand-in Studio just before).
    pub studio_quiet: Duration,
    /// When an idle copy may be stopped for a waiter (`reclaim*` in `~/.gate/budget.json`, in
    /// seconds; kept here in milliseconds so tests run fast). `linger_ms` 0: reclaim off.
    pub reclaim: runner::ReclaimLimits,
    /// A queue entry nobody waits on and nobody renewed for this long is cancelled (its CLI went
    /// away).
    pub queue_keep: Duration,
    /// The longest serve holds a `gate studio up --wait` request before it answers (the CLI then
    /// asks again at once).
    pub queue_poll: Duration,
    /// How long a reclaim round waits for a claimed copy's plugin to answer the world check
    /// ([`ReclaimGate::world_check`]); no answer by then keeps the copy running.
    pub reclaim_check_wait: Duration,
    /// How long a `gate test` Studio has to start the run: its plugin to take the `test` op, then
    /// (plugin feature `testStart`) its run mode to say it began; waits while the CPU is busy.
    /// Past it the run ends as not started instead of at `--timeout`.
    pub test_start: Duration,
}

/// The timing fields `~/.gate/budget.json` may also set (seconds). `quitWaitSecs` is accepted
/// and ignored: stops no longer wait for the plugin (S3).
const TIMING_FIELDS: [&str; 4] = ["bootTimeoutSecs", "bootMaxSecs", "stuckAfterSecs", "quitWaitSecs"];

/// The reclaim fields `~/.gate/budget.json` may set (seconds; design shared-studios.md part 4).
/// A gate older than this refuses them (`unknown budget field`).
pub const RECLAIM_FIELDS: [&str; 3] = ["reclaimLingerSecs", "reclaimPlayIdleSecs", "reclaimWorldQuietSecs"];

/// Takes the `reclaim*` fields out of a budget object into `out` (milliseconds).
pub fn apply_reclaim(out: &mut runner::ReclaimLimits, o: &mut serde_json::Map<String, Value>) -> Result<(), String> {
    for k in RECLAIM_FIELDS {
        let Some(x) = o.remove(k) else { continue };
        let n = x.as_u64().ok_or_else(|| format!("{k} must be a whole number of seconds"))?.saturating_mul(1000);
        match k {
            "reclaimLingerSecs" => out.linger_ms = n,
            "reclaimPlayIdleSecs" => out.play_idle_ms = n,
            _ => out.world_quiet_ms = n,
        }
    }
    Ok(())
}

impl Config {
    /// Defaults: no exe override, the `gate-studio` desktop, boot timeout 45 s (at most
    /// 180 s for a boot that moves), stuck after 30 s without a heartbeat (the plugin sends one at least every 10 s), settings guard off.
    pub fn new(budget: Budget, free_ram: FreeRam) -> Config {
        Config {
            exe: None,
            desktop: runner::DESKTOP_NAME.into(),
            budget,
            free_ram,
            pressure: Arc::new(|| false),
            cpu_load: Arc::new(|| None),
            boot_timeout: Duration::from_secs(45),
            boot_max: Duration::from_secs(180),
            stuck_after: Duration::from_secs(30),
            watchdog_every: WATCHDOG_EVERY,
            sign_in_probe: Duration::from_secs(300),
            sign_in_cap: Duration::from_secs(15),
            sign_in_settle: Duration::from_secs(2),
            start_turns: None,
            log_dir: None,
            roblox_dir: None,
            studio_root: None,
            studio_quiet: Duration::ZERO,
            reclaim: runner::ReclaimLimits::default(),
            queue_keep: Duration::from_secs(10),
            queue_poll: Duration::from_secs(15),
            reclaim_check_wait: Duration::from_secs(60),
            test_start: Duration::from_secs(180),
        }
    }

    /// Defaults (`runner::default_budget`), then `~/.gate/budget.json` (any of the `Budget` fields, camelCase, plus
    /// `bootTimeoutSecs`, `bootMaxSecs`, `stuckAfterSecs`), then the `GATE_STUDIO_*` env vars and
    /// `GATE_ROBLOX_DIR` (else `%LOCALAPPDATA%\Roblox`) for the settings guard.
    pub fn load(home: &Path) -> Result<Config, String> {
        let mut cfg = Config::new(runner::default_budget(), Arc::new(runner::free_ram_mb));
        cfg.pressure = Arc::new(runner::memory_pressure);
        cfg.cpu_load = Arc::new(runner::cpu_meter());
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
                        "bootMaxSecs" => cfg.boot_max = d,
                        "stuckAfterSecs" => cfg.stuck_after = d,
                        _ => {} // quitWaitSecs: no longer used
                    }
                }
                apply_reclaim(&mut cfg.reclaim, o).map_err(|e| format!("{}: {e}", f.display()))?;
            }
            apply_budget(&mut cfg.budget, &v).map_err(|e| format!("{}: {e}", f.display()))?;
        }
        cfg.exe = std::env::var_os(STUDIO_EXE_ENV).filter(|v| !v.is_empty()).map(PathBuf::from);
        if let Some(d) = std::env::var(STUDIO_DESKTOP_ENV).ok().filter(|v| !v.is_empty()) {
            cfg.desktop = d;
        }
        cfg.log_dir = std::env::var_os(STUDIO_LOGS_ENV).filter(|v| !v.is_empty()).map(PathBuf::from);
        cfg.roblox_dir = std::env::var_os(ROBLOX_DIR_ENV)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("LOCALAPPDATA").filter(|_| cfg!(windows)).map(|l| PathBuf::from(l).join("Roblox")));
        // Real Studio only: a stand-in (`GATE_STUDIO_EXE`) starts as it is, unmuted.
        cfg.studio_root = (cfg!(windows) && cfg.exe.is_none()).then(|| crate::studio_dir::root(home));
        cfg.start_turns = (cfg!(windows) && cfg.exe.is_none()).then(StartTurns::default);
        cfg.studio_quiet = crate::studio_dir::QUIET;
        Ok(cfg)
    }

    /// How long one start may take.
    pub fn boot_limits(&self) -> Limits {
        Limits::new(self.boot_timeout, self.boot_max)
    }

    /// The longest serve takes to bring a copy up or give it up: two starts, each up to the hard limit,
    /// and room for a put-off stop, the stop itself and a new Studio folder in between.
    pub fn boot_wait(&self) -> Duration {
        self.boot_limits().max * 2 + Duration::from_secs(120)
    }

    fn logs(&self) -> Option<PathBuf> {
        self.log_dir.clone().or_else(|| default_logs(cfg!(target_os = "macos"), |k| std::env::var_os(k)))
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
/// The floors must keep their order, hardFloorMb <= watchdogFloorMb <= minFreeAfterLaunchMb, so
/// a start that just passed admission never trips the watchdog (minFreeAfterLaunchMb 0: no
/// headroom, the RAM check off as tests use it). A refused object changes nothing.
pub fn apply_budget(out: &mut Budget, v: &Value) -> Result<(), String> {
    let Some(o) = v.as_object() else { return Err("expected a JSON object such as {\"maxStudios\": 2}".into()) };
    let mut b = *out;
    for (k, x) in o {
        let n = x.as_u64().ok_or_else(|| format!("{k} must be a whole number"))?;
        match k.as_str() {
            "maxStudios" => b.max_studios = n as usize,
            "minFreeAfterLaunchMb" => b.min_free_after_launch_mb = n,
            "launchEstimateMb" => b.launch_estimate_mb = n,
            "processMemoryCapMb" => b.process_memory_cap_mb = n,
            "watchdogFloorMb" => b.watchdog_floor_mb = n,
            "hardFloorMb" => b.hard_floor_mb = n,
            "idleAfterSecs" => b.idle_after_secs = n,
            "cpuCapPercent" if n > 100 => {
                return Err(format!("cpuCapPercent is a share of the whole machine: 1-100, or 0 for no cap (got {n})"))
            }
            "cpuCapPercent" => b.cpu_cap_percent = n,
            "cpuWeight" if n > 9 => {
                return Err(format!("cpuWeight is a job's share while the CPU is busy: 1 (lowest) to 9, or 0 for none (got {n})"))
            }
            "cpuWeight" => b.cpu_weight = n,
            _ => return Err(format!("unknown budget field {k}")),
        }
    }
    let order = "the floors go hardFloorMb <= watchdogFloorMb <= minFreeAfterLaunchMb, so a Studio that just started never trips the low-RAM watchdog";
    if b.hard_floor_mb > b.watchdog_floor_mb {
        return Err(format!(
            "hardFloorMb {} is above watchdogFloorMb {}: {order}. Lower hardFloorMb or raise watchdogFloorMb",
            b.hard_floor_mb, b.watchdog_floor_mb
        ));
    }
    if b.min_free_after_launch_mb > 0 && b.min_free_after_launch_mb < b.watchdog_floor_mb {
        return Err(format!(
            "minFreeAfterLaunchMb {} is below watchdogFloorMb {}: {order}. Raise minFreeAfterLaunchMb or lower watchdogFloorMb",
            b.min_free_after_launch_mb, b.watchdog_floor_mb
        ));
    }
    *out = b;
    Ok(())
}

/// Where Studio writes its logs: `%LOCALAPPDATA%\Roblox\logs`, on a Mac `~/Library/Logs/Roblox`.
fn default_logs(mac: bool, env: impl Fn(&str) -> Option<std::ffi::OsString>) -> Option<PathBuf> {
    if mac {
        return env("HOME").map(|h| PathBuf::from(h).join("Library").join("Logs").join("Roblox"));
    }
    env("LOCALAPPDATA").map(|l| PathBuf::from(l).join("Roblox").join("logs"))
}

/// Studio's log folder as serve would use it: `GATE_STUDIO_LOGS`, else the default
/// ([`default_logs`]). For `gate doctor`.
pub fn studio_logs_dir() -> Option<PathBuf> {
    std::env::var_os(STUDIO_LOGS_ENV).filter(|v| !v.is_empty()).map(PathBuf::from).or_else(|| default_logs(cfg!(target_os = "macos"), |k| std::env::var_os(k)))
}

/// `lastActivity` for a `POST /gate/activity` (the plugin in Play's server DataModel).
pub const PLAY_FROM_TEST_SERVER: &str = "play (test server)";

/// A play report this recent means the copy is still playing (the plugin reports at least
/// every 10 s while Play runs).
const PLAYING_FRESH: Duration = Duration::from_secs(25);

/// One Studio serve started and holds.
struct Held {
    job: StudioJob,
    seq: u64,
    started: Instant,
    started_at: SystemTime,
    /// Last sign of use (a push, an edit, play, a multiplayer test); idle seconds count from here.
    active: Instant,
    /// What that last sign of use was (`push`, `edit`, `play`, `multiplayer test`).
    activity: Option<&'static str>,
    /// Last sign of work: pushes, world jobs, plugin-reported edits, MCP touches, a multiplayer
    /// test, `gate test --copy`; never a play report, so a play nobody touches ages (reclaim).
    worked: Instant,
    /// Last world job into the copy or edit its plugin reported: state that may not be in git
    /// (reclaim waits `reclaim.world_quiet_ms` after it).
    world_seen: Option<Instant>,
    /// Who touched it last ([`Studios::touch_by`]), for the log.
    touched_by: Option<String>,
    /// Last report that the copy is in a play session (from its plugin).
    play_seen: Option<Instant>,
    /// Other Studio processes in the job at the last watchdog pass (multiplayer test server
    /// and clients).
    test_processes: usize,
    state: CopyState,
    /// Launch to the plugin's first `begin`.
    boot_ms: Option<u64>,
    /// Last request from the copy's plugin session (the heartbeat).
    seen: Option<Instant>,
    /// The push serve makes into the copy when its plugin first connects: None until then.
    first_push: Option<Value>,
    /// A one-shot `gate test` place: never stopped as idle by the watchdog.
    test: bool,
    /// Why serve refused the copy plugin's last `begin` (an old plugin, say): told with a boot
    /// timeout, since nobody sees the hidden Studio's own message.
    refused: Option<String>,
    /// When the first launch of this boot began: set on the automatic retry after a boot timeout,
    /// and where its boot timeout reads Studio's log from.
    retry_of: Option<SystemTime>,
    /// Which start of this boot it is: 1, or 2 (the boot retry).
    start_no: u8,
    /// What was seen of this start so far.
    boot: Boot,
    /// It got more than the boot timeout: why, and up to when.
    slow_note: Option<String>,
    /// Started by an earlier serve and handed over to this one (`gate serve stop --handover`).
    adopted: bool,
    /// How often its window had shown at the last pass: while it started, and after (macOS).
    shown: (u32, u32),
    /// Another Studio under it was warned of (macOS).
    warned_another: bool,
    /// Started with `--sound`: from Studio's normal folder, never muted.
    hear: bool,
    /// Whether gate mutes it (started from gate's own Studio folder, or adopted).
    mute: bool,
    /// What its sound is now.
    sound: Sound,
    /// gate's own Studio folder this serve started it from.
    own_dir: Option<PathBuf>,
    /// While it boots: its own log, once found, and what that said of its sign-in at the last pass.
    log: Option<PathBuf>,
    sign_in: SignIn,
    /// Once it is up: the logs that name its file, made lately (its own and a multiplayer test's),
    /// as last searched for.
    test_logs: Vec<PathBuf>,
    /// When its logs were last searched for.
    looked: Option<Instant>,
    /// A stop the watchdog put off.
    put_off: Option<PutOff>,
    /// A stop someone asked for waits for its sign-in ([`Studios::stop_these`]): it ends for certain.
    stopping: bool,
}

/// A stop the watchdog wants but puts off while the Studio signs in ([`Studios::put_off`]).
struct PutOff {
    /// When it was first wanted, and when the waiting ends whatever the log says.
    since: Instant,
    until: Instant,
    /// Whether the current pass still wants it.
    wanted: bool,
}

/// Whether a Studio may be stopped now, by its logs ([`Studios::signs_in`]).
#[derive(PartialEq, Eq)]
enum Signs {
    No,
    Yes,
    /// Its logs have to be searched for first ([`Studios::find_logs`]).
    Unknown,
}

/// A hidden Studio stopped at the sign-in page, and no sign-in seen since.
struct SignedOut {
    /// When the latest Studio that was stopped so had started: only a later sign-in counts (it may
    /// have come while that Studio booted, too late for it).
    since: SystemTime,
    /// When serve first noticed (ISO), and at which copy.
    at: String,
    copy: String,
    /// The last such stop, or the last try since ([`Config::sign_in_probe`]).
    tried: Instant,
    /// Looks for that sign-in in Studio's logs.
    watch: studio_log::Watch,
}

/// `~/.gate/handover.json`: what a serve stopping with `--handover` left running for the next.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Handover {
    pub from_pid: u32,
    pub gate: String,
    pub at: String,
    pub copies: Vec<HandedOver>,
}

/// One copy Studio in a [`Handover`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HandedOver {
    pub id: String,
    #[serde(flatten)]
    pub job: Handoff,
    pub state: CopyState,
    pub seq: u64,
    pub boot_ms: Option<u64>,
    pub first_push: Option<Value>,
    pub up_secs: u64,
    pub activity: Option<String>,
    /// Started with `--sound` (absent from older serves: false).
    #[serde(default)]
    pub sound: bool,
    /// Reclaim's clocks, in seconds before the handover: since the last sign of use
    /// (`active`), of work (`worked`) and of world work or edits (`world_seen`; None: none). An
    /// older serve's file has none of them: the copy then counts as worked and edited at
    /// adoption, so the next serve never reclaims it for edits it can't know about.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worked_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub world_secs: Option<u64>,
}

/// The handover file in a gate home.
pub fn handover_file(home: &Path) -> PathBuf {
    home.join("handover.json")
}

struct Inner {
    held: BTreeMap<String, Held>,
    seq: u64,
    /// Why gate last stopped something of a copy (low RAM, exited by itself, boot timeout).
    last_kill: BTreeMap<String, String>,
    /// What the orphan sweep at serve start found.
    orphans: Vec<Value>,
    /// The last watchdog plan that stopped anything.
    last_watchdog: Option<Value>,
    /// When serve last warned that RAM stays below the floor with nothing more it may stop
    /// (the warning repeats every `RAM_ALARM_EVERY` while it lasts, and at once when it turns
    /// critical), and whether that was critical.
    ram_alarm: Option<RamAlarm>,
    /// The person's Studio settings, kept from copies.
    guard: SettingsGuard,
    /// `gate test` runs in progress (their place may be waiting for RAM, not held yet): never
    /// stale.
    live_tests: std::collections::BTreeSet<String>,
    /// Studios ended because their window wouldn't stay hidden (macOS).
    show_kills: u32,
    /// Set once a handover went through or serve is stopping its Studios to exit: no Studio may
    /// start any more (it would die with serve, in the middle of its sign-in perhaps).
    stopping: bool,
    /// Set while Studio is known to be signed out: no Studio starts ([`Studios::signed_out`]).
    signed_out: Option<SignedOut>,
    /// Who waits for a Studio, in arrival order ([`crate::queue`]).
    queue: crate::queue::Queue,
    /// Studio MCP's studio ids as `gate touch --hook` learned them: id -> copy id, or "" for a
    /// Studio that isn't a copy. Not kept across serves.
    studio_ids: BTreeMap<String, String>,
    /// The PC's CPU load the watchdog last read (`Config.cpu_load`), for [`Studios::cpu_busy`].
    cpu: Option<f64>,
    /// The reclaim round in flight or just ended ([`Studios::reclaim_round`]).
    round: Option<Round>,
}

/// A reclaim round: the copies it stops, and how far it got.
struct Round {
    /// Its stops are over.
    ended: bool,
    /// Watchdog passes since it ended: the next round waits for one (RAM measured after it).
    passes_after: u32,
}

pub struct Studios {
    pub copies: Copies,
    pub cfg: Config,
    inner: Mutex<Inner>,
    /// Paired with `inner`: waiters in the queue sleep on it (`wait_timeout` lets the lock go, so
    /// nobody holds the Studios lock while waiting); stops, launches, queue changes and every
    /// watchdog pass wake them.
    queue_cv: Condvar,
    /// Why gate's own Studio folder couldn't be made for that Studio, from the last
    /// `ready_own_folder` (outside the Studios lock), for the refusal of the muted start that
    /// follows. Its own lock, never held while waiting.
    own_err: Mutex<Option<(PathBuf, String)>>,
    /// When the next watchdog pass is due at the latest, for a stop that was put off.
    pass_by: Mutex<Option<Instant>>,
    /// The logs of the Studios that started lately, whoever started them: by process, with when it
    /// started ([`Studios::look_at_starts`]). Its own lock, never held while searching for them.
    start_logs: Mutex<BTreeMap<u32, (SystemTime, PathBuf)>>,
    /// Serve's event log (`GET /gate/events`), shared with the Gate (see `Gate::events`).
    pub events: std::sync::Arc<crate::events::Events>,
}

/// A copy or test place, as the event log names it.
fn noun(id: &str) -> String {
    if id.starts_with("test-") { format!("test place {id}") } else { format!("copy {id}") }
}

/// The first line of a long reason (a boot timeout carries Studio's log tail), cut short.
fn first_line(why: &str) -> String {
    let line = why.lines().next().unwrap_or("");
    if line.chars().count() > 300 { line.chars().take(300).collect::<String>() + "..." } else { line.to_string() }
}

/// A saved version as people read it.
fn ver(v: Option<u64>) -> String {
    v.map(|n| n.to_string()).unwrap_or_else(|| "?".into())
}

/// Why a held copy Studio is in use, so that restarting it (`gate copy refresh`) would end
/// someone's work: a play session its plugin reports, or a multiplayer test (more Studio
/// processes in its job, as of the last count). A recent push or edit doesn't count: the agent
/// that refreshes has usually just pushed, and the branch is pushed again on connect.
fn in_use(h: &Held) -> Option<String> {
    if h.play_seen.is_some_and(|t| t.elapsed() < PLAYING_FRESH) {
        return Some(format!("its plugin reports a play session ({})", h.activity.unwrap_or("play")));
    }
    if h.test_processes > 0 {
        return Some(format!("a multiplayer test runs in it ({} more Studio processes)", h.test_processes));
    }
    None
}

/// An HTTP status and JSON body.
pub type Reply = (u16, Value);

fn err(code: u16, msg: impl Into<String>) -> Reply {
    (code, json!({"error": msg.into()}))
}

/// When process `pid` started, where gate can tell.
fn created_at(_pid: u32) -> Option<SystemTime> {
    #[cfg(windows)]
    return runner::process_created(_pid).ok();
    #[cfg(not(windows))]
    None
}

/// How long ago process `pid` started: the clock of its log's lines (`studio_log::busy`).
fn age_of(pid: u32) -> Option<Duration> {
    created_at(pid)?.elapsed().ok()
}

fn mb(bytes: u64) -> u64 {
    bytes.div_ceil(1024 * 1024)
}

/// How one Studio is to start.
struct Start {
    /// `--sound`: from Studio's normal folder, never muted.
    hear: bool,
    /// Which start of this boot: 1, or 2 for the boot retry (`Held::start_no`).
    no: u8,
}

/// A boot that ran out of time at a watchdog pass, judged before the Studios lock was let go.
struct Late {
    id: String,
    seq: u64,
    /// When the first start of this boot began.
    first: SystemTime,
    no: u8,
    hear: bool,
    /// gate's own Studio folder it started from; None for `--sound`, an adopted one, no own folder.
    own: Option<PathBuf>,
    /// Muted, as far as gate chose.
    muted: bool,
    /// Why serve refused its plugin.
    refused: Option<String>,
    files_missing: bool,
    /// The seconds it had.
    secs: f64,
    /// Set when it ran into the hard limit while it still moved: what the last sign was.
    too_slow: Option<Sign>,
    load: Option<f64>,
}

impl Late {
    /// Whether it is started once more: stuck the first time. Not after a refused `begin` (a retry
    /// meets the same refusal), nor one that was only slow (a retry starts over and makes a busy PC
    /// busier).
    fn again(&self) -> bool {
        self.no == 1 && self.refused.is_none() && self.too_slow.is_none()
    }
}

/// Why no Studio was started: gate couldn't start it muted, and never starts one with sound unasked.
fn cant_mute(root: &Path, e: &str) -> String {
    format!(
        "gate can't start this hidden Studio muted, so it started none (its game could play into the person's speakers): gate's own Studio folder couldn't be made: {e}. \
         Nothing is remembered: start it again once that is fixed. {} holds only what gate made (links to Studio's files), so with no copy running it can be moved away: the next start makes it anew. Only if the person asks to hear it: --sound",
        root.display()
    )
}

/// Told to whoever starts or lists a Studio that can be heard.
fn loud(id: &str, sound: &Sound) -> Option<String> {
    let how = match sound {
        Sound::On => "starts with sound, as asked (--sound)".to_string(),
        Sound::NotMuted(why) => format!("is NOT muted ({why})"),
        Sound::Muted | Sound::Pending => return None,
    };
    let stop = if id.starts_with("test-") { String::new() } else { format!(" gate studio down {id} stops it.") };
    Some(format!("{}'s hidden Studio {how}: its game can be heard on this computer.{stop}", noun(id)))
}

/// Why copies aren't muted on this computer, when serve has no own Studio folder.
fn no_mute_here(cfg: &Config) -> String {
    if cfg!(target_os = "macos") {
        "gate has no mute on a Mac yet: a copy can be heard if its game plays sound".into()
    } else if !cfg!(windows) {
        "gate has no mute on this computer".into()
    } else if let Some(exe) = &cfg.exe {
        format!("this serve starts {} ({STUDIO_EXE_ENV}), not from gate's own Studio folder, so it mutes nothing", exe.display())
    } else {
        "gate's own Studio folder is off in this serve, so it mutes nothing".into()
    }
}

/// The refusal once Studios keep showing their windows (macOS). No `retry`: waiting doesn't help.
fn cant_hide(inner: &Inner) -> Option<Reply> {
    (inner.show_kills >= MAX_SHOW_KILLS).then(|| {
        err(
            409,
            format!("gate can't keep Studio hidden on this Mac: {} Studios were stopped because their window wouldn't stay hidden. It starts no more until gate serve is restarted", inner.show_kills),
        )
    })
}

/// Why serve starts no Studio for `id` now, whatever the copy: it is stopping,
/// or Studios won't stay hidden ([`cant_hide`]). [`Studios::launch`] refuses with it, and
/// `gate copy refresh` checks it before it stops the Studio it would start again.
fn cant_start(inner: &Inner, id: &str) -> Option<Reply> {
    if inner.stopping {
        return Some((
            409,
            json!({"error": format!("gate serve is stopping, so it starts no Studio for {id}. Run this again once the next gate serve is up"), "retry": true, "waitingFor": "serve"}),
        ));
    }
    cant_hide(inner)
}

/// Dead, and not by gate's own supervision: only such a Studio may have written settings as it
/// closed.
fn exited_itself(job: &StudioJob) -> bool {
    !job.is_alive() && runner::ended_why(job).is_none()
}

/// Held copy Studios: what `maxStudios` counts. `gate test` Studios don't take a slot.
fn copy_studios(held: &BTreeMap<String, Held>) -> usize {
    held.values().filter(|h| !h.test).count()
}

/// Every held Studio's working set now, for admission (`runner::room`): what it holds, and
/// whether it is still booting (not grown yet).
fn measure(held: &BTreeMap<String, Held>) -> Vec<Measured> {
    // a Studio that died holds nothing and will grow into nothing (until `reap` drops it)
    held.values()
        .filter(|h| h.job.is_alive())
        .map(|h| Measured::of(h.job.pid(), &h.job.memory().unwrap_or_default(), h.state == CopyState::Booting))
        .collect()
}

/// RAM below the watchdog floor with nothing more gate may stop: what serve warns about, and
/// what `gate copy list` / `gate status` show as `ramAlarm` while it lasts.
struct RamAlarm {
    /// When serve last said it (the warning repeats every `RAM_ALARM_EVERY`).
    warned: Instant,
    /// When it began (ISO), kept across repeats.
    since: String,
    /// Below the hard floor as of the latest pass (what `level` shows).
    critical: bool,
    /// Whether the last warning said critical: RAM hovering at the hard floor warns again at
    /// once only the first time it turns critical, not on every dip.
    warned_critical: bool,
    /// Free RAM and the message as of the latest watchdog pass.
    free_mb: u64,
    message: String,
}

impl RamAlarm {
    fn json(&self) -> Value {
        json!({"level": if self.critical { "critical" } else { "low" }, "since": self.since, "freeRamMb": self.free_mb, "message": self.message})
    }
}

/// How often serve repeats its warning while RAM stays below the floor with nothing gate may
/// stop.
const RAM_ALARM_EVERY: Duration = Duration::from_secs(60);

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
        let inner = Inner {
            held: BTreeMap::new(),
            seq: 0,
            last_kill: BTreeMap::new(),
            orphans: vec![],
            last_watchdog: None,
            ram_alarm: None,
            live_tests: Default::default(),
            show_kills: 0,
            stopping: false,
            signed_out: None,
            guard: SettingsGuard::new(cfg.roblox_dir.clone()),
            queue: Default::default(),
            studio_ids: BTreeMap::new(),
            cpu: None,
            round: None,
        };
        Studios {
            copies,
            cfg,
            inner: Mutex::new(inner),
            queue_cv: Condvar::new(),
            own_err: Mutex::new(None),
            pass_by: Mutex::new(None),
            start_logs: Default::default(),
            events: Default::default(),
        }
    }

    /// Serve start: every registry state a dead serve left (booting/up/stuck) goes back to down,
    /// since nothing of an earlier serve survives it, except copies this serve adopted from a
    /// handover ([`Studios::adopt_handover`], called first).
    pub fn reset_registry(&self) -> Result<(), String> {
        if !self.copies.registry_file().exists() {
            return Ok(());
        }
        let held: Vec<String> = self.inner().held.keys().cloned().collect();
        self.copies.update(|reg| {
            for c in &mut reg.copies {
                if held.contains(&c.id) {
                    continue;
                }
                c.state = CopyState::Down;
                c.pid = None;
            }
            Ok(())
        })
    }

    /// Upgrade without killing copies (`gate serve stop --handover`): leaves every copy
    /// Studio's job handle inside the Studio itself (so the jobs outlive this serve, limits and
    /// kill-on-close intact), writes `~/.gate/handover.json` for the next serve, and lets go of
    /// them. `gate test` Studios are killed (their run lives here), once the file is written.
    /// Serve exits right after; no Studio starts from then on. On a failure to write the file
    /// every Studio is taken back and serve keeps running, its test runs untouched.
    pub fn hand_over(&self) -> Result<Value, String> {
        let mut inner = self.inner();
        self.reap(&mut inner);
        let tests: Vec<String> = inner.held.iter().filter(|(_, h)| h.test).map(|(id, _)| id.clone()).collect();
        // what a `gate studio down` still waits for is stopped all the same
        let ending: Vec<String> = inner.held.iter().filter(|(_, h)| !h.test && h.stopping).map(|(id, _)| id.clone()).collect();
        let mut copies = vec![];
        let mut failed = vec![];
        for (id, h) in inner.held.iter().filter(|(_, h)| !h.test && !h.stopping) {
            match h.job.hand_off() {
                Ok(job) => copies.push(HandedOver {
                    id: id.clone(),
                    job,
                    state: h.state,
                    seq: h.seq,
                    boot_ms: h.boot_ms,
                    first_push: h.first_push.clone(),
                    up_secs: h.started.elapsed().as_secs(),
                    activity: h.activity.map(String::from),
                    sound: h.hear,
                    idle_secs: Some(h.active.elapsed().as_secs()),
                    worked_secs: Some(h.worked.elapsed().as_secs()),
                    world_secs: h.world_seen.map(|t| t.elapsed().as_secs()),
                }),
                Err(e) => failed.push((id.clone(), e)),
            }
        }
        let file = handover_file(&self.copies.home);
        let doc = Handover { from_pid: std::process::id(), gate: env!("CARGO_PKG_VERSION").into(), at: crate::auth::iso(crate::auth::now()), copies };
        let written = serde_json::to_vec_pretty(&doc).map_err(|e| e.to_string()).and_then(|b| crate::copies::write_atomic(&file, &b));
        if let Err(e) = written {
            for c in &doc.copies {
                if let Some(h) = inner.held.get(&c.id) {
                    let _ = h.job.take_back(&c.job);
                }
            }
            return Err(format!("couldn't write {}: {e}. Nothing was handed over; serve keeps running", file.display()));
        }
        inner.stopping = true;
        self.end_queue(&mut inner);
        // Let go: closing this serve's handles no longer ends the jobs.
        for c in &doc.copies {
            inner.held.remove(&c.id);
        }
        drop(inner);
        let test = |id: &String| (id.clone(), Some("serve was handed over (gate serve stop --handover): a gate test run can't move to the next serve".to_string()));
        // A copy whose handle couldn't be handed over dies with this serve, as before.
        let left = failed.iter().map(|(id, e)| (id.clone(), Some(format!("couldn't hand it over to the next serve: {e}"))));
        self.stop_these(tests.iter().map(test).chain(left).chain(ending.into_iter().map(|id| (id, None))).collect());
        self.events.info(format!("handed {} copy Studio(s) over to the next serve", doc.copies.len()));
        Ok(json!({
            "handedOver": doc.copies.iter().map(|c| c.id.clone()).collect::<Vec<_>>(),
            "killedTests": tests,
            "failed": failed.iter().map(|(id, e)| json!({"id": id, "error": e})).collect::<Vec<_>>(),
            "file": crate::copies::display_path(&file),
        }))
    }

    /// Serve start, before [`Studios::reset_registry`] and the orphan sweep: takes over the
    /// copy Studios an earlier serve handed over (`~/.gate/handover.json`, deleted once read so
    /// a later start never adopts stale pids). Each is checked (still registered, same process,
    /// its command line names the copy's file, the handle is its job) and comes back `up` with
    /// its first push carried over (`booting` ones boot on with a fresh boot timeout), under this
    /// serve's CPU cap. What can't be adopted is left to the orphan sweep. Returns one line per copy.
    pub fn adopt_handover(&self) -> Vec<Value> {
        let file = handover_file(&self.copies.home);
        let Ok(bytes) = std::fs::read(&file) else { return vec![] };
        let _ = std::fs::remove_file(&file);
        let doc: Handover = match serde_json::from_slice(&bytes) {
            Ok(d) => d,
            Err(e) => return vec![json!({"error": format!("{} isn't a handover gate can read ({e}); its Studios are left to the orphan sweep", file.display())})],
        };
        let lines = runner::list_processes_named(&self.exe_name()).unwrap_or_default();
        let mut inner = self.inner();
        let mut out = vec![];
        for c in doc.copies {
            let id = c.id.clone();
            let refuse = |why: String| json!({"id": id, "pid": c.job.pid, "adopted": false, "error": why});
            let entry = match self.copies.get(&c.id) {
                Ok(Some(e)) => e,
                _ => {
                    out.push(refuse("no such copy any more (removed meanwhile)".into()));
                    continue;
                }
            };
            let names_it = lines
                .iter()
                .find(|(p, _)| *p == c.job.pid)
                .and_then(|(_, l)| runner::gate_place_file(l))
                .is_some_and(|f| f.eq_ignore_ascii_case(&entry.studio_name()));
            if !names_it {
                out.push(refuse(format!("process {} isn't a Studio on {} any more", c.job.pid, entry.studio_name())));
                continue;
            }
            let job = match runner::adopt_in(&c.job, &runner::record_dir(&self.copies.home)) {
                Ok(j) => j,
                Err(e) => {
                    out.push(refuse(e));
                    continue;
                }
            };
            let shown = runner::shown(&job);
            let booting = c.state == CopyState::Booting;
            if !booting {
                // Replaces whatever the old serve set (an old hard cap included), or clears it.
                limit_cpu(&job, &self.cfg.budget, &id);
            }
            let held = inner.held.len();
            inner.guard.before_launch(held);
            let now = Instant::now();
            let up_for = Duration::from_secs(c.up_secs);
            let first_push = match c.first_push {
                Some(v) if v["state"] == "planning" => Some(json!({"state": "failed", "error": "serve was handed over during the copy's first push: push yourself (gate push)"})),
                other => other,
            };
            let state = if booting { CopyState::Booting } else { CopyState::Up };
            // reclaim's clocks go on from the old serve's; an older serve's file has none, so
            // the copy counts as worked and edited now (never reclaimed for edits unseen here)
            let ago = |secs: u64| now.checked_sub(Duration::from_secs(secs)).unwrap_or(now);
            let (active, worked, world_seen) = match c.worked_secs {
                Some(w) => (ago(c.idle_secs.unwrap_or(0)), ago(w), c.world_secs.map(ago)),
                None => (now, now, Some(now)),
            };
            let h = Held {
                job,
                worked,
                world_seen,
                touched_by: None,
                seq: c.seq,
                // A booting copy gets a fresh boot timeout; `upSecs` goes on from the old serve.
                started: if booting { now } else { now.checked_sub(up_for).unwrap_or(now) },
                started_at: SystemTime::now().checked_sub(up_for).unwrap_or_else(SystemTime::now),
                active,
                activity: Some("adopted"),
                play_seen: None,
                test_processes: 0,
                state,
                boot_ms: c.boot_ms,
                seen: (!booting).then_some(now),
                first_push,
                test: false,
                refused: None,
                retry_of: None,
                start_no: 1,
                boot: Boot::default(),
                slow_note: None,
                adopted: true,
                shown,
                warned_another: false,
                hear: c.sound,
                // The guard decides: a Studio an older serve started from the normal folder
                // reads `notMuted` with that path. A serve with no own Studio folder runs no
                // mute thread, so it says so rather than `pending` for ever.
                mute: !c.sound && self.cfg.studio_root.is_some(),
                sound: match (c.sound, self.cfg.studio_root.is_some()) {
                    (true, _) => Sound::On,
                    (false, true) => Sound::Pending,
                    (false, false) => Sound::NotMuted(no_mute_here(&self.cfg)),
                },
                own_dir: None,
                log: None,
                sign_in: SignIn::Unknown,
                test_logs: vec![],
                looked: None,
                put_off: None,
                stopping: false,
            };
            inner.seq = inner.seq.max(c.seq);
            let _ = self.copies.set_state(&id, state, Some(c.job.pid));
            inner.last_kill.remove(&id);
            self.events.info(format!("{}: Studio adopted from the previous serve (gate {})", noun(&id), doc.gate));
            out.push(json!({"id": id, "pid": c.job.pid, "adopted": true, "state": state.as_str()}));
            inner.held.insert(id, h);
        }
        out
    }

    fn inner(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn studio_exe(&self) -> Result<PathBuf, String> {
        match &self.cfg.exe {
            Some(p) => Ok(p.clone()),
            None => runner::studio_exe(),
        }
    }

    /// The executable name the orphan sweep looks for.
    fn exe_name(&self) -> String {
        self.cfg.exe.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| runner::STUDIO_PROCESS.into())
    }

    /// Starts copy `id`'s hidden Studio, muted, or reports the one already running.
    pub fn up(&self, id: &str) -> Reply {
        self.up_with(id, false, false)
    }

    /// [`Studios::up`]; `hear` (`--sound`): from Studio's normal folder, never muted. `force`: even
    /// while Studio is known to be signed out. With no place in line: judged behind everyone
    /// waiting ([`runner::admit_queue`]), and refused with the old `409 retry` when it doesn't fit.
    pub fn up_with(&self, id: &str, hear: bool, force: bool) -> Reply {
        self.up_as(id, hear, force, None)
    }

    /// [`Studios::up_with`] for a requester (`POST /gate/studio/up` without `wait`, an older CLI's
    /// `--wait` poll, `gate test` without `--wait`). Every refusal goes to the studio log.
    pub fn up_as(&self, id: &str, hear: bool, force: bool, by: Option<&Requester>) -> Reply {
        // Made before the lock: the first start of a Studio version links its folder.
        if !hear {
            self.ready_own_folder();
        }
        self.look_at_starts();
        let mut inner = match self.once_stopped(id) {
            Ok(i) => i,
            Err(no) => return no,
        };
        self.reap(&mut inner);
        let r = match self.judge(&mut inner, id, hear, force, false) {
            Judged::Reply(r) => r,
            Judged::Start(entry) => self.launch(&mut inner, &entry, None, Start { hear, no: 1 }),
        };
        if r.0 != 200 {
            self.note_refusal(&inner, id, by, &r);
        }
        r
    }

    /// Logs a refused start (`refuse`): every one to the studio log, the ring and stderr once a
    /// minute per copy and reason, so an older CLI's 2 s polls don't flood the panel.
    fn note_refusal(&self, inner: &Inner, id: &str, by: Option<&Requester>, r: &Reply) {
        let why = r.1["waitingFor"].as_str().unwrap_or(if r.1["signedOut"] == true { "signedOut" } else { "error" }).to_string();
        let label = crate::requester::label_of(by);
        let text = format!("refused studio up {id} for {label}: {why} ({})", first_line(r.1["error"].as_str().unwrap_or("?")));
        let fields = self.log_fields(inner, id, by, json!({"status": r.0, "waitingFor": why, "retry": r.1["retry"] == true}));
        self.events.record("info", "refuse", text, fields, Some(format!("{id} {why}")));
    }

    /// The fields every studio-log line carries: the requester, the RAM numbers and the counts.
    fn log_fields(&self, inner: &Inner, id: &str, by: Option<&Requester>, extra: Value) -> Value {
        let studios = copy_studios(&inner.held);
        let room = (self.cfg.free_ram)().ok().map(|f| runner::room(&self.cfg.budget, f, &measure(&inner.held)));
        let mut v = json!({
            "id": id, "requester": by.map(Requester::json).unwrap_or_else(|| json!({"label": crate::requester::OLDER_CLI})),
            "freeRamMb": room.map(|r| r.free_mb), "perStudioMb": room.map(|r| r.per_studio_mb),
            "studios": studios, "testStudios": inner.held.len() - studios, "queued": inner.queue.entries.len(),
        });
        if let (Some(o), Some(x)) = (v.as_object_mut(), extra.as_object()) {
            o.extend(x.clone());
        }
        v
    }

    /// Whether copy `id` may start now, under the Studios lock (the caller waited for a stop and
    /// reaped): what to answer, or the entry to launch. `in_line`: `id` has a place in the queue
    /// and is judged there; else as if appended last, so it never passes anyone waiting.
    fn judge(&self, inner: &mut Inner, id: &str, hear: bool, force: bool, in_line: bool) -> Judged {
        let entry = match self.copies.get(id) {
            Ok(Some(e)) => e,
            Ok(None) => return Judged::Reply(err(404, format!("no copy {id}. gate copy list shows the copies there are; gate copy new makes one"))),
            Err(e) => return Judged::Reply(err(500, e)),
        };
        if let Some(h) = inner.held.get(id) {
            if h.stopping {
                return Judged::Reply((409, json!({"error": format!("copy {id}'s Studio is still being stopped. Run this again in a moment"), "retry": true, "waitingFor": "stop"})));
            }
            let mut v = self.up_reply(&entry, h, true);
            if h.hear != hear {
                let (now, other) = if h.hear { ("with sound (--sound)", "muted: gate studio down {id}, then gate studio up {id}") } else { ("muted", "with sound: gate studio down {id}, then gate studio up {id} --sound") };
                v["note"] = json!(format!("copy {id}'s Studio already runs {now}; it was left as it is. To start it {}", other.replace("{id}", id)));
            }
            return Judged::Reply((200, v));
        }
        if let Some(no) = cant_start(inner, id) {
            return Judged::Reply(no);
        }
        if let Some(no) = self.refuse_signed_out(inner, force) {
            return Judged::Reply(no);
        }
        if !entry.file.is_file() {
            return Judged::Reply(err(409, format!("{} is missing. Remove the copy (gate copy rm {id}) and make it again (gate copy new)", entry.file.display())));
        }
        // On a Mac a lock nothing holds, left by a killed Studio, is removed instead.
        #[cfg(target_os = "macos")]
        {
            let free = || !crate::copies::studio_has_file(&self.copies.home, &entry.file) && gate_mac::file_lock::clear(&runner::record_dir(&self.copies.home), None, &entry.file);
            if entry.lock_file().exists() && !free() {
                return Judged::Reply(err(
                    409,
                    format!(
                        "another Studio has {} open ({} exists), not one gate started. Close it first; one Studio per copy",
                        entry.file.display(),
                        entry.lock_file().display()
                    ),
                ));
            }
        }
        // Elsewhere a lock whose Studio is gone (a killed serve's) is removed; one gate can't
        // prove stale still refuses (`copies::lock_state`).
        #[cfg(not(target_os = "macos"))]
        if let Err(why) = crate::copies::clear_stale_lock(&self.copies.home, &entry.file) {
            return Judged::Reply(err(409, format!("another Studio may have {} open, not one gate started: {why}. One Studio per copy", entry.file.display())));
        }
        let free = match (self.cfg.free_ram)() {
            Ok(f) => f,
            Err(e) => return Judged::Reply(err(500, e)),
        };
        // Sizes are measured from the Studios running now, and every held Studio (booting or
        // not yet grown into Play) keeps what it will still grow into, so several starts in one
        // moment don't all see the same free RAM.
        let room = runner::room(&self.cfg.budget, free, &measure(&inner.held));
        let need = if crate::testrun::is_test(&entry) { Need::Test } else { Need::Copy };
        // a place whose CLI went away holds no slot or RAM from those behind it (it lapses at
        // `queue_keep`); the asker's own place always counts
        let live: Vec<usize> = inner.queue.entries.iter().enumerate().filter(|(_, e)| e.id == id || !detached(e)).map(|(i, _)| i).collect();
        let mut needs: Vec<Need> = live.iter().map(|&i| inner.queue.entries[i].need).collect();
        let at = match inner.queue.position(id).filter(|_| in_line).and_then(|p| live.iter().position(|&i| i == p)) {
            Some(i) => i,
            None => {
                needs.push(need);
                needs.len() - 1
            }
        };
        let studios = copy_studios(&inner.held);
        if let runner::QueueVerdict::Wait { waiting_for } = runner::admit_queue(&self.cfg.budget, studios, &room, &needs)[at] {
            // the budget's own words when it refuses by itself; else the line is why
            let own = if need == Need::Test { runner::admit_ram(&room) } else { runner::admit(&self.cfg.budget, studios, &room) };
            let error = match own {
                Err(r) => r.error,
                Ok(()) => {
                    let what = if waiting_for == "slot" { "a copy slot" } else { "memory" };
                    format!(
                        "{at} request(s) ahead of this one wait for a Studio and get {what} first (gate copy list shows the line). gate studio up --wait and gate test --wait wait in line; or stop a copy you're done with (gate studio down <id>)"
                    )
                }
            };
            let queue = if in_line { inner.queue.place_json(id) } else { inner.queue.behind_json() };
            return Judged::Reply((409, json!({"error": error, "retry": true, "waitingFor": waiting_for, "room": room, "queue": queue})));
        }
        // Off with the RAM check (both 0).
        let ram_check = self.cfg.budget.min_free_after_launch_mb > 0 || self.cfg.budget.launch_estimate_mb > 0;
        if ram_check && (self.cfg.pressure)() {
            let e = format!(
                "the system reports memory pressure, so gate starts no hidden Studio now ({free} MB read as free). \
                 Stop a copy you're done with (gate studio down <id>) or close something, or wait for memory (--wait)."
            );
            return Judged::Reply((409, json!({"error": e, "retry": true, "waitingFor": "memory", "room": room})));
        }
        if let Some(pid) = self.signing_in(None) {
            let e = format!(
                "another Studio (pid {pid}) is still signing in to Roblox. Two that sign in at once can sign the person out, \
                 so gate starts {id} once that is over, usually in a few seconds. Run this again, or use --wait."
            );
            return Judged::Reply((409, json!({"error": e, "retry": true, "waitingFor": runner::SIGN_IN})));
        }
        // First come, first served: one ahead that waited for the same looks again within QUEUE_LOOK.
        let mut ahead = live[..at].iter().map(|&i| &inner.queue.entries[i]);
        if let Some(e) = ahead.find(|e| e.id != id && e.waiting_for == runner::SIGN_IN) {
            let e = format!(
                "{} is ahead in line. Studios start one after another, as two that sign in at once can sign the person out, \
                 so gate starts {id} after it. Run this again, or use --wait.",
                noun(&e.id)
            );
            return Judged::Reply((409, json!({"error": e, "retry": true, "waitingFor": runner::SIGN_IN})));
        }
        Judged::Start(Box::new(entry))
    }

    /// `gate studio up --wait` (`POST /gate/studio/up {wait: true}`): takes a place in the queue
    /// (or joins the copy's place there) and waits on it for at most `queue_poll`, answering as
    /// soon as the copy starts, its place or reason changes, or a refusal that isn't worth waiting
    /// for comes. A `409 retry` carries `queue` (`{position, of, waitingFor, since, ahead}`); the
    /// CLI asks again at once, which renews the place. A place nobody asks for again is cancelled
    /// after `queue_keep` ([`Studios::tick`]).
    pub fn up_wait(&self, id: &str, hear: bool, force: bool, by: Option<Requester>) -> Reply {
        self.up_wait_for(id, hear, force, by, None)
    }

    /// [`Studios::up_wait`] held at most `hold` (the CLI's `holdMs`: what is left of its
    /// `--wait-secs`), and never more than `queue_poll`.
    pub fn up_wait_for(&self, id: &str, hear: bool, force: bool, by: Option<Requester>, hold: Option<Duration>) -> Reply {
        let hold = hold.map_or(self.cfg.queue_poll, |h| h.min(self.cfg.queue_poll));
        self.wait_in_line(id, hear, force, by, Some(hold), &|| true, &|_| {})
    }

    /// A `gate test --wait` place's Studio (`testrun::drive`'s own thread): waits in line until it
    /// starts, a refusal not worth waiting for comes, or `alive` says the CLI stopped asking
    /// (then the place is cancelled and the answer is `409 {cancelled: true}`). `on_wait` gets
    /// each `409 retry` with its `queue`, for the run's JSON.
    pub fn up_in_line(&self, id: &str, hear: bool, force: bool, by: Option<Requester>, alive: &dyn Fn() -> bool, on_wait: &dyn Fn(&Value)) -> Reply {
        self.wait_in_line(id, hear, force, by, None, alive, on_wait)
    }

    #[allow(clippy::too_many_arguments)]
    fn wait_in_line(&self, id: &str, hear: bool, force: bool, by: Option<Requester>, hold: Option<Duration>, alive: &dyn Fn() -> bool, on_wait: &dyn Fn(&Value)) -> Reply {
        if !hear {
            self.ready_own_folder();
        }
        self.look_at_starts();
        let asked = Instant::now();
        // Declared before `inner`, so it drops after it (it takes the Studios lock): the place
        // counts this waiter off however the wait ends, a panic included, and lapses later.
        let mut _attached: Option<Attached> = None;
        let mut inner = match self.once_stopped(id) {
            Ok(i) => i,
            Err(no) => return no,
        };
        self.reap(&mut inner);
        let need = match self.copies.get(id) {
            Ok(Some(e)) if crate::testrun::is_test(&e) => Need::Test,
            Ok(Some(_)) => Need::Copy,
            Ok(None) => return err(404, format!("no copy {id}. gate copy list shows the copies there are; gate copy new makes one")),
            Err(e) => return err(500, e),
        };
        let new = inner.queue.add(Entry::new(id, need, by.clone(), hear, force));
        if let Some(e) = inner.queue.get_mut(id) {
            e.attached += 1;
            e.renewed = Instant::now();
            _attached = Some(Attached { st: self, id: id.to_string() });
        }
        self.queue_cv.notify_all();
        // (reason, position) as first judged: a change is answered at once
        let mut first: Option<(&'static str, usize)> = None;
        let out: Reply = loop {
            self.reap(&mut inner);
            let judged = self.judge(&mut inner, id, hear, force, true);
            let r = match judged {
                Judged::Start(entry) => self.launch(&mut inner, &entry, None, Start { hear, no: 1 }),
                Judged::Reply(r) => r,
            };
            if r.0 == 200 {
                let mut v = r.1;
                if let Some(e) = inner.queue.remove(id) {
                    let waited = e.since.elapsed();
                    v["waitedMs"] = json!(waited.as_millis() as u64);
                    v["queuedAt"] = json!(crate::auth::iso(e.since_at.duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)));
                    if v["alreadyUp"] != true {
                        let was = first.map(|(_, p)| format!(" (was {} in line)", p + 1)).unwrap_or_default();
                        let text = format!("admitted {} for {} after {:.1} s{was}", noun(id), e.label(), waited.as_secs_f64());
                        let fields = self.log_fields(&inner, id, e.by.as_ref(), json!({"waitedMs": waited.as_millis() as u64, "kind": e.need.as_str(), "reclaims": e.reclaims}));
                        self.events.record("info", "admit", text, fields, None);
                    }
                }
                self.queue_cv.notify_all();
                break (200, v);
            }
            if r.0 != 409 || r.1["retry"] != true || inner.stopping {
                // not worth waiting for: the place goes
                if let Some(e) = inner.queue.remove(id) {
                    let why = first_line(r.1["error"].as_str().unwrap_or("?"));
                    let text = format!("cancelled {} for {} after {:.0} s: {why}", noun(id), e.label(), e.since.elapsed().as_secs_f64());
                    let fields = self.log_fields(&inner, id, e.by.as_ref(), json!({"kind": e.need.as_str(), "why": why, "waitedMs": e.since.elapsed().as_millis() as u64}));
                    self.events.record("warn", "cancel", text, fields, None);
                }
                self.queue_cv.notify_all();
                break r;
            }
            let Some(pos) = inner.queue.position(id) else {
                // taken out meanwhile: serve is stopping its Studios
                break (409, json!({"error": format!("gate serve is stopping, so it starts no Studio for {id}. Run this again once the next gate serve is up"), "retry": true, "waitingFor": "serve"}));
            };
            let waiting_for = waiting_word(r.1["waitingFor"].as_str().unwrap_or("memory"));
            {
                let e = &mut inner.queue.entries[pos];
                e.waiting_for = waiting_for;
                e.error = r.1["error"].as_str().unwrap_or("").to_string();
            }
            let mut v = r.1;
            v["queue"] = inner.queue.place_json(id);
            match first {
                None => {
                    first = Some((waiting_for, pos));
                    if new {
                        let e = &inner.queue.entries[pos];
                        let text = format!("queued {} for {} at {} of {}: {waiting_for}", noun(id), e.label(), pos + 1, inner.queue.entries.len());
                        let fields = self.log_fields(&inner, id, e.by.as_ref(), json!({"kind": e.need.as_str(), "waitingFor": waiting_for, "position": pos + 1}));
                        self.events.record("info", "enqueue", text, fields, None);
                    }
                    on_wait(&v);
                    // a new place in line is answered at once, so the CLI says what it waits
                    // for; its next ask is held
                    if new && hold.is_some() {
                        break (409, v);
                    }
                }
                Some(f) if f != (waiting_for, pos) => {
                    on_wait(&v);
                    if hold.is_some() {
                        break (409, v);
                    }
                    first = Some((waiting_for, pos));
                }
                Some(_) => {}
            }
            if hold.is_some_and(|h| asked.elapsed() >= h) {
                break (409, v);
            }
            if !alive() {
                let (label, kind, since) = inner.queue.remove(id).map(|e| (e.label(), e.need.as_str(), e.since)).unwrap_or_else(|| (crate::requester::label_of(by.as_ref()), need.as_str(), asked));
                let text = format!("cancelled {} for {label} after {:.0} s: the CLI went away", noun(id), since.elapsed().as_secs_f64());
                let fields = self.log_fields(&inner, id, by.as_ref(), json!({"kind": kind, "why": "the CLI went away", "waitedMs": since.elapsed().as_millis() as u64}));
                self.events.record("warn", "cancel", text, fields, None);
                self.queue_cv.notify_all();
                return (409, json!({"error": format!("the CLI stopped asking while {} waited for {waiting_for}", noun(id)), "cancelled": true, "waitingFor": waiting_for}));
            }
            let left = hold.map_or(QUEUE_LOOK, |h| h.saturating_sub(asked.elapsed()).min(QUEUE_LOOK)).max(Duration::from_millis(10));
            inner = self.queue_cv.wait_timeout(inner, left).map(|(g, _)| g).unwrap_or_else(|e| e.into_inner().0);
            if waiting_for == runner::SIGN_IN {
                drop(inner);
                self.look_at_starts();
                inner = self.inner();
            }
        };
        drop(inner);
        out
    }

    fn up_reply(&self, c: &CopyEntry, h: &Held, already: bool) -> Value {
        json!({
            "id": c.id, "pid": h.job.pid(), "studioName": c.studio_name(), "state": h.state.as_str(),
            "file": crate::copies::display_path(&c.file), "alreadyUp": already, "bootMs": h.boot_ms,
            "desktop": h.job.desktop(), "project": c.project.as_deref().map(crate::copies::display_path),
            "note": state_note(h), "sound": h.sound.as_str(), "soundNote": h.sound.note(), "signIn": self.sign_in_word(h),
            "warnings": loud(&c.id, &h.sound).into_iter().collect::<Vec<_>>(),
        })
    }

    /// How a held Studio's sign-in goes: `checking` while it boots and its log says nothing yet,
    /// `signedIn` from then on; None where no log is read for it (a stand-in Studio, a Mac).
    fn sign_in_word(&self, h: &Held) -> Option<&'static str> {
        let done = h.state != CopyState::Booting || h.sign_in == SignIn::Yes;
        self.reads_sign_in().then_some(if done { "signedIn" } else { "checking" })
    }

    /// Whether held Studios' logs are read for their sign-in: not a stand-in's, nor on a Mac.
    fn reads_sign_in(&self) -> bool {
        !cfg!(target_os = "macos") && (self.cfg.exe.is_none() || self.cfg.log_dir.is_some())
    }

    /// Whether some process of a held Studio may be signing in, so that its logs matter: it boots or
    /// has only just connected, or a multiplayer test runs in it.
    fn may_sign_in(&self, h: &Held) -> bool {
        let just_up = || h.boot_ms.is_some_and(|ms| h.started.elapsed() < Duration::from_millis(ms) + self.cfg.sign_in_settle);
        h.state == CopyState::Booting || just_up() || h.job.processes().is_ok_and(|p| p.len() > 1)
    }

    /// Searches Studio's log folder for the logs of the held Studios `which` picks, where they matter
    /// and aren't known. Never under the Studios lock: the folder holds thousands.
    fn find_logs(&self, which: impl Fn(&str, &Held) -> bool) {
        let Some(dir) = self.cfg.logs() else { return };
        let wanted: Vec<(String, u64, bool, SystemTime)> = {
            let inner = self.inner();
            let unknown = |h: &Held| if h.state == CopyState::Booting { h.log.is_none() } else { self.reads_sign_in() && self.may_sign_in(h) };
            let held = inner.held.iter().filter(|(id, h)| which(id, h) && unknown(h));
            held.map(|(id, h)| {
                // (when an earlier serve started an adopted one is only known from its process)
                let began = if h.adopted { created_at(h.job.pid()).unwrap_or(h.started_at) } else { h.started_at };
                let boots = h.state == CopyState::Booting;
                let lately = SystemTime::now().checked_sub(LOGINS).unwrap_or(began);
                (id.clone(), h.seq, boots, if boots { began } else { began.max(lately) })
            })
            .collect()
        };
        for (id, seq, boots, since) in wanted {
            let looked = Instant::now();
            let file = self.copies.file(&id);
            let found: Vec<PathBuf> = studio_log::named(&dir, &file, since).take(if boots { 1 } else { usize::MAX }).collect();
            let mut inner = self.inner();
            let Some(h) = inner.held.get_mut(&id).filter(|h| h.seq == seq) else { continue };
            h.looked = Some(looked);
            if boots {
                h.log = found.into_iter().next();
            } else {
                h.test_logs = found;
            }
        }
    }

    /// Whether a held Studio, or a multiplayer test's in it, is signing in or only just has
    /// (`studio_log::busy`), by what its logs say now: the start of each is read here, so ask right
    /// before the stop.
    fn signs_in(&self, h: &Held) -> Signs {
        if !self.reads_sign_in() || self.cfg.logs().is_none() || !self.may_sign_in(h) {
            return Signs::No;
        }
        let boots = h.state == CopyState::Booting;
        let logs: Vec<&PathBuf> = h.log.iter().chain(h.test_logs.iter().filter(|_| !boots)).collect();
        if (!boots || logs.is_empty()) && h.looked.is_none_or(|t| t.elapsed() >= LOOK_HOLDS) {
            return Signs::Unknown;
        }
        let main = h.job.pid();
        let pids = h.job.processes().unwrap_or_else(|_| vec![main]);
        let busy = |p: &PathBuf| {
            let Some(text) = studio_log::read_start(p) else { return false };
            let pid = studio_log::pid_of(&text).unwrap_or(main);
            let age = age_of(pid).unwrap_or_else(|| h.started.elapsed());
            // (the log of a process that has ended says nothing any more)
            pids.contains(&pid) && studio_log::busy(&text, age, self.cfg.sign_in_settle)
        };
        if logs.into_iter().any(busy) { Signs::Yes } else { Signs::No }
    }

    /// Searches for copy `id`'s logs if that is needed to tell whether it signs in, letting the lock
    /// go meanwhile.
    fn look_again<'a>(&'a self, inner: std::sync::MutexGuard<'a, Inner>, id: &str) -> std::sync::MutexGuard<'a, Inner> {
        if !inner.held.get(id).is_some_and(|h| self.signs_in(h) == Signs::Unknown) {
            return inner;
        }
        drop(inner);
        self.find_logs(|i, _| i == id);
        self.inner()
    }

    /// Whether the watchdog leaves a stop it wants to a later pass, as copy `id` signs in: for `cap`
    /// at most since it first wanted it ([`Studios::pass_due`] brings that pass on time).
    fn put_off(&self, inner: &mut Inner, id: &str, cap: Duration) -> bool {
        let Some(h) = inner.held.get_mut(id) else { return false };
        let now = Instant::now();
        let since = h.put_off.as_ref().map_or(now, |p| p.since);
        let signs = self.signs_in(h);
        if now.duration_since(since) >= cap || signs == Signs::No {
            return false;
        }
        if h.put_off.is_none() && signs == Signs::Yes {
            self.events.info(format!("{}: its Studio is signing in, so gate stops it only after that (within {} s)", noun(id), cap.as_secs_f64()));
        }
        h.put_off = Some(PutOff { since, until: since + cap, wanted: true });
        true
    }

    /// The Studios lock, once copy `id` has no Studio any more that a stop waits for
    /// ([`Studios::stop_these`]): whoever comes after a `down` finds the copy without it. Waits without
    /// the lock. Err: serve is stopping, or (no such stop takes that long) the Studio is still there.
    fn once_stopped(&self, id: &str) -> Result<std::sync::MutexGuard<'_, Inner>, Reply> {
        let asked = Instant::now();
        loop {
            let inner = self.inner();
            if !inner.held.get(id).is_some_and(|h| h.stopping) {
                return Ok(inner);
            }
            if let Some(no) = cant_start(&inner, id) {
                return Err(no);
            }
            if asked.elapsed() >= self.cfg.sign_in_cap + STOP_GRACE {
                return Err((409, json!({"error": format!("copy {id}'s Studio is still being stopped. Run this again in a moment"), "retry": true, "waitingFor": "stop"})));
            }
            drop(inner);
            std::thread::sleep(SIGN_IN_POLL);
        }
    }

    /// Stops these Studios (each with its `why`, as [`Studios::stop`]): at once, but one that signs in
    /// only once that is over, `sign_in_cap` at most in all. Waits without the Studios lock; they are
    /// marked `stopping` from the start, and one started on a copy later is left alone. What became of
    /// the ones that ran.
    fn stop_these(&self, which: Vec<(String, Option<String>)>) -> BTreeMap<String, Cleared> {
        let asked = Instant::now();
        let left: Vec<(String, u64, Option<String>)> = {
            let mut inner = self.inner();
            let mark = |(id, why): (String, Option<String>)| {
                let h = inner.held.get_mut(&id)?;
                h.stopping = true;
                Some((id, h.seq, why))
            };
            which.into_iter().filter_map(mark).collect()
        };
        self.stop_marked(left, asked)
    }

    /// The waiting half of [`Studios::stop_these`], for Studios already marked `stopping` (with
    /// the `seq` they were marked at): each stops at once, or once its sign-in is over,
    /// `sign_in_cap` from `asked` at most. Never under the Studios lock.
    fn stop_marked(&self, left: Vec<(String, u64, Option<String>)>, asked: Instant) -> BTreeMap<String, Cleared> {
        self.stop_marked_as(left, asked, AtCap::Stop).0
    }

    /// [`Studios::stop_marked`], with what becomes of a Studio still not known to be done signing
    /// in at the cap (`at_cap`): with [`AtCap::Leave`] it isn't stopped, and its `stopping` mark
    /// comes off (it is open again). What became of the ones stopped, and the ids left running.
    fn stop_marked_as(&self, mut left: Vec<(String, u64, Option<String>)>, asked: Instant, at_cap: AtCap) -> (BTreeMap<String, Cleared>, Vec<String>) {
        let mut out = BTreeMap::new();
        let mut kept = vec![];
        let mut said = false;
        loop {
            self.find_logs(|id, _| left.iter().any(|(l, ..)| l == id));
            let mut inner = self.inner();
            let mut signing: Vec<String> = vec![];
            left.retain(|(id, seq, why)| {
                let Some(h) = inner.held.get(id).filter(|h| h.seq == *seq) else { return false };
                let signs = self.signs_in(h);
                if signs != Signs::No {
                    if asked.elapsed() < self.cfg.sign_in_cap {
                        signing.extend((signs == Signs::Yes).then(|| id.clone()));
                        return true;
                    }
                    if at_cap == AtCap::Leave {
                        if let Some(h) = inner.held.get_mut(id) {
                            h.stopping = false;
                        }
                        kept.push(id.clone());
                        return false;
                    }
                }
                if let Some(c) = self.stop(&mut inner, id, why.as_deref()) {
                    out.insert(id.clone(), c);
                }
                false
            });
            drop(inner);
            if left.is_empty() {
                return (out, kept);
            }
            if !said {
                said = !signing.is_empty();
                for id in &signing {
                    let then = if at_cap == AtCap::Leave { ", else it leaves it running" } else { "" };
                    self.events.info(format!("{}: its Studio is signing in, so gate stops it only after that (within {} s{then})", noun(id), self.cfg.sign_in_cap.as_secs_f64()));
                }
            }
            std::thread::sleep(SIGN_IN_POLL);
        }
    }

    /// Makes gate's own Studio folder for the Studio to start, when it isn't there yet, and
    /// prunes older version folders no Studio runs from. Never under the Studios lock (a make
    /// takes seconds, and waits on another). An error is kept for the launch, which refuses the
    /// muted start with it.
    fn ready_own_folder(&self) {
        let Some(root) = &self.cfg.studio_root else { return };
        let Ok(normal) = self.studio_exe() else { return };
        let made = crate::studio_dir::prepare(&normal, root, self.cfg.studio_quiet);
        *self.own_err.lock().unwrap_or_else(|e| e.into_inner()) = made.as_ref().err().map(|e| (normal.clone(), e.clone()));
        let Ok(r) = made else { return };
        if r.made {
            self.events.info(format!("made gate's own Studio folder {}{}", r.dir.display(), if r.copied { " (files copied: it is on another drive than Studio)" } else { "" }));
        }
        // Every start looks again: an old folder kept while a Studio ran from it goes once none does.
        if !crate::studio_dir::others(root, &r.dir) {
            return;
        }
        let name = r.exe.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        for p in crate::studio_dir::prune(root, &r.dir, || runner::image_paths_named(&name)) {
            match &p.kept {
                None => self.events.info(format!("removed gate's old Studio folder {}", p.dir.display())),
                Some(why) if r.made => eprintln!("gate: kept the old Studio folder {}: {why}", p.dir.display()),
                Some(_) => {}
            }
        }
    }

    /// The program a Studio starts from, how its sound starts and gate's own Studio folder when it
    /// starts (muted) from there. `--sound` starts from Studio's normal folder. Anything else starts
    /// from gate's own (`studio_dir`) or not at all: Err when that isn't ready. (A serve with no
    /// own folder, a Mac or a stand-in Studio, has no mute: the normal one, saying so.) Runs under
    /// the Studios lock, so it never makes the folder or waits for one being made
    /// (`studio_dir::ready` only reads): `ready_own_folder` makes it before the lock, for a boot retry
    /// in `pass`.
    fn pick_exe(&self, start: &Start) -> Result<(PathBuf, Sound, Option<PathBuf>), String> {
        let normal = self.studio_exe()?;
        if start.hear {
            return Ok((normal, Sound::On, None));
        }
        let Some(root) = &self.cfg.studio_root else {
            return Ok((normal, Sound::NotMuted(no_mute_here(&self.cfg)), None));
        };
        let r = crate::studio_dir::ready(&normal, root).map_err(|not_ready| {
            // the make's own reason, when the last one for this Studio failed
            let made_err = self.own_err.lock().unwrap_or_else(|e| e.into_inner()).clone();
            cant_mute(root, &made_err.filter(|(exe, _)| *exe == normal).map_or(not_ready, |(_, e)| e))
        })?;
        Ok((r.exe, Sound::Pending, Some(r.dir)))
    }

    /// Looks whether gate's own Studio folder is why these boots failed (Studio's log says its files
    /// aren't there, or the folder isn't what Studio's own holds any more) and if so makes a new one
    /// for the retry, or for the next start: what was wrong, per copy. Walks and links 20,000 files, so never under the
    /// Studios lock; the old Studios are still held meanwhile, and the new folder goes beside theirs.
    fn mend(&self, late: &[Late]) -> BTreeMap<String, String> {
        let mut looked: BTreeMap<&Path, Option<String>> = BTreeMap::new();
        let mut out = BTreeMap::new();
        let Some(root) = &self.cfg.studio_root else { return out };
        for l in late.iter().filter(|l| l.refused.is_none()) {
            let Some(dir) = l.own.as_deref() else { continue };
            let why = looked.entry(dir).or_insert_with(|| crate::studio_dir::check(dir).err());
            // (not after the retry too: a new folder didn't help then)
            if why.is_none() && l.files_missing && l.again() {
                *why = Some("Studio's log says it didn't find its files there".into());
            }
            let Some(why) = why else { continue };
            let made = self.studio_exe().and_then(|exe| crate::studio_dir::renew(&exe, root, dir, why, self.cfg.studio_quiet));
            match made {
                Ok(r) => self.events.warn(format!("gate's own Studio folder {} was broken ({why}); {} {}", dir.display(), if r.made { "made a new one," } else { "using" }, r.dir.display())),
                // `ready_own_folder` tries again before a retry, which says why it can't start
                Err(e) => {
                    self.events.warn(format!("gate's own Studio folder {} is broken ({why}) and no new one could be made: {e}", dir.display()));
                    continue;
                }
            }
            out.insert(l.id.clone(), why.clone());
        }
        out
    }

    fn start_logs(&self) -> std::sync::MutexGuard<'_, BTreeMap<u32, (SystemTime, PathBuf)>> {
        self.start_logs.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The Studio processes young enough to log in ([`LOGINS`]) and so to hold up a start
    /// (`Config.start_turns`), gate's, the person's and another serve's, with when each started. Of
    /// stand-ins only those on this gate home's files: tests run side by side.
    fn young_studios(&self) -> Vec<(u32, SystemTime)> {
        if self.cfg.start_turns.is_none() {
            return vec![];
        }
        let name = self.exe_name();
        let pids: Vec<u32> = if self.cfg.exe.is_none() {
            runner::pids_named(&name).unwrap_or_default()
        } else {
            let home = self.copies.home.to_string_lossy().into_owned();
            let all = runner::list_processes_named(&name).unwrap_or_default();
            all.into_iter().filter(|(_, line)| line.contains(&home)).map(|(pid, _)| pid).collect()
        };
        // (one from the future: the clock was set back, and that holds nothing up)
        let young = |at: &SystemTime| at.elapsed().is_ok_and(|age| age < LOGINS);
        pids.into_iter().filter_map(|pid| Some((pid, created_at(pid).filter(young)?))).collect()
    }

    /// Finds the logs of the Studios that started lately, for [`Studios::signing_in`]. Never under the
    /// Studios lock: the folder holds thousands.
    fn look_at_starts(&self) {
        let young = self.young_studios();
        let unknown: Vec<(u32, SystemTime)> = {
            let mut logs = self.start_logs();
            logs.retain(|pid, (at, _)| young.contains(&(*pid, *at)));
            young.into_iter().filter(|(pid, _)| !logs.contains_key(pid)).collect()
        };
        let Some(dir) = self.cfg.logs().filter(|_| !unknown.is_empty()) else { return };
        let found = studio_log::of_processes(&dir, &unknown);
        let started = |pid: u32| unknown.iter().find(|(p, _)| *p == pid).map(|(_, at)| *at);
        self.start_logs().extend(found.into_iter().filter_map(|(pid, log)| Some((pid, (started(pid)?, log)))));
    }

    /// A Studio that may still be renewing its sign-in, so that no other may start
    /// (`studio_log::starting`): any on this computer but `but`, going by the young ones' logs as they
    /// are now. One whose log [`Studios::look_at_starts`] hasn't found (yet) counts. On a Mac by
    /// `gate_mac::sign_in`.
    fn signing_in(&self, but: Option<u32>) -> Option<u32> {
        #[cfg(target_os = "macos")]
        {
            // (there `but` counts too: nothing else has a refresh wait for its login)
            let _ = but;
            self.studio_exe().ok().and_then(|exe| gate_mac::sign_in::starting_now(&exe, &self.exe_name()))
        }
        #[cfg(not(target_os = "macos"))]
        {
            let turns = self.cfg.start_turns?;
            let young = self.young_studios();
            let logs = self.start_logs();
            let starting = |(pid, at): &(u32, SystemTime)| {
                let log = logs.get(pid).filter(|(t, _)| t == at).and_then(|(_, p)| studio_log::read_start(p));
                at.elapsed().is_ok_and(|age| studio_log::starting(log.as_deref(), age, turns.limit, turns.settle))
            };
            young.iter().filter(|(pid, _)| Some(*pid) != but).find(|s| starting(s)).map(|(pid, _)| *pid)
        }
    }

    /// Looks at every booting Studio: its own log ([`Studios::find_logs`]; others may be booting too)
    /// for the sign-in and for signs that it moves, and the PC's CPU load.
    fn watch_boots(&self, inner: &mut Inner) {
        let load = (self.cfg.cpu_load)();
        inner.cpu = load;
        if !inner.held.values().any(|h| h.state == CopyState::Booting) {
            return;
        }
        for h in inner.held.values_mut().filter(|h| h.state == CopyState::Booting) {
            let text = h.log.as_deref().and_then(studio_log::read);
            h.boot.look(text.as_deref().map_or(0, studio_log::steps), load, Instant::now());
            let Some(text) = text else { continue };
            h.sign_in = studio_log::sign_in_of(&text);
            h.boot.files_missing = self.cfg.studio_root.as_deref().is_some_and(|root| h.own_dir.is_some() && studio_log::files_missing(&text, root));
        }
    }

    /// Stops the booting Studios that show the sign-in page, which a retry would meet too
    /// ([`Studios::watch_boots`] read it in each one's log: a slow one isn't signed out).
    #[cfg(not(target_os = "macos"))]
    fn stop_signed_out(&self, inner: &mut Inner) {
        let at_page = |h: &Held| h.state == CopyState::Booting && h.sign_in == SignIn::SignedOut;
        let out: Vec<(String, SystemTime)> = inner.held.iter().filter(|(_, h)| at_page(h)).map(|(id, h)| (id.clone(), h.started_at)).collect();
        for (id, started) in out {
            if self.put_off(inner, &id, self.cfg.sign_in_cap) {
                continue; // another login began there since
            }
            let why = format!("{SIGNED_OUT}. gate stopped this hidden Studio at the sign-in page and doesn't start it again by itself");
            eprintln!("gate: {}: {why}", noun(&id));
            self.stop(inner, &id, Some(&why));
            let now = Instant::now();
            match &mut inner.signed_out {
                Some(s) => {
                    s.since = s.since.max(started);
                    s.tried = now;
                }
                None => inner.signed_out = Some(SignedOut { since: started, at: crate::auth::iso(crate::auth::now()), copy: id, tried: now, watch: Default::default() }),
            }
        }
    }

    /// macOS: stops the booting Studios that show the login dialog, which a retry would meet too.
    #[cfg(target_os = "macos")]
    fn stop_signed_out(&self, inner: &mut Inner) {
        let out = |h: &Held| h.state == CopyState::Booting && gate_mac::sign_in::at_login(h.job.pid());
        let ids: Vec<String> = inner.held.iter().filter(|(_, h)| out(h)).map(|(id, _)| id.clone()).collect();
        for id in ids {
            let why = "Studio is signed out of Roblox, so gate stopped the copy's hidden Studio. Ask the person to open Roblox Studio themselves and sign in; then start the copy again";
            eprintln!("gate: copy {id}: {why}");
            self.stop(inner, &id, Some(why));
        }
    }

    /// Forgets that Studio is signed out once some Studio's log shows a later sign-in.
    fn note_sign_in(&self, inner: &mut Inner) {
        let Some(s) = &mut inner.signed_out else { return };
        if self.cfg.logs().is_some_and(|dir| s.watch.signed_in_since(&dir, s.since)) {
            self.signed_in_again(inner);
        }
    }

    fn signed_in_again(&self, inner: &mut Inner) {
        if inner.signed_out.take().is_some() {
            // nobody should read that Studio "is" signed out any more
            for why in inner.last_kill.values_mut().filter(|w| w.starts_with(SIGNED_OUT)) {
                *why = format!("Studio was signed out when this Studio started. It is signed in now: start it again. (gate said then: {})", why.replacen(SIGNED_OUT, "signed out", 1));
            }
            self.events.info("Studio is signed in again: hidden Studios may start");
        }
    }

    /// The refusal to start a Studio while Studio is known to be signed out. None: it may start
    /// (signed in since, `force`, or the last try is `sign_in_probe` ago).
    fn refuse_signed_out(&self, inner: &mut Inner, force: bool) -> Option<Reply> {
        self.note_sign_in(inner);
        let s = inner.signed_out.as_ref()?;
        let left = self.cfg.sign_in_probe.saturating_sub(s.tried.elapsed());
        (!force && !left.is_zero()).then(|| (409, json!({"error": self.signed_out_words(s), "signedOut": true})))
    }

    fn signed_out_words(&self, s: &SignedOut) -> String {
        let left = self.cfg.sign_in_probe.saturating_sub(s.tried.elapsed()).as_secs();
        let next = if left == 0 { "the next start may try once".to_string() } else { format!("without one the next try is allowed in {left} s") };
        format!(
            "{SIGNED_OUT}. {}'s hidden Studio stopped at the sign-in page, so gate starts no Studio until a Studio log shows a sign-in (gate sees it by itself; {next}; gate studio up <copy> --force or gate test --force tries now)",
            noun(&s.copy)
        )
    }

    /// Why copy `id` has no Studio, when that is because Studio is signed out (as of the last
    /// watchdog pass): for what needs one, instead of "start it".
    pub fn signed_out(&self, id: &str) -> Option<String> {
        let inner = self.inner();
        inner.signed_out.as_ref().filter(|_| !inner.held.contains_key(id)).map(|s| self.signed_out_words(s))
    }

    /// Starts a hidden Studio on `entry` and holds it (`up` checked the slot and RAM first; a
    /// boot-timeout retry takes the slot of the Studio it replaces). `retry_of`: the first
    /// launch's start, on that retry.
    fn launch(&self, inner: &mut Inner, entry: &CopyEntry, retry_of: Option<SystemTime>, start: Start) -> Reply {
        let id = entry.id.as_str();
        if let Some(no) = cant_start(inner, id) {
            return no;
        }
        let (exe, sound, own_dir) = match self.pick_exe(&start) {
            Ok(x) => x,
            Err(e) if crate::studio_dir::settling(&e) => return (409, json!({"error": e, "retry": true, "waitingFor": "install"})),
            Err(e) => return err(500, e),
        };
        let mut opts = LaunchOptions::new(exe, runner::interactive_args(&entry.file));
        opts.desktop = self.cfg.desktop.clone();
        opts.process_memory_cap_mb = Some(self.cfg.budget.process_memory_cap_mb);
        // The CPU limit goes on once the plugin connected (`copy_began`): Studio boots
        // unrestricted, so a slow limited boot can never run into the boot timeout.
        opts.cpu_cap_percent = None;
        opts.cwd = entry.file.parent().map(Path::to_path_buf);
        opts.record_dir = Some(runner::record_dir(&self.copies.home));
        opts.copy = Some(entry.id.clone());
        opts.file = Some(entry.file.clone());
        let held = inner.held.len();
        inner.guard.before_launch(held);
        let started_at = SystemTime::now();
        let job = match runner::launch(&opts) {
            Ok(j) => j,
            Err(e) => return err(500, format!("couldn't start a hidden Studio for {id}: {e}")),
        };
        inner.seq += 1;
        let now = Instant::now();
        if let Some(s) = &mut inner.signed_out {
            s.tried = now; // one try at a time
        }
        let h = Held {
            job,
            worked: now,
            world_seen: None,
            touched_by: None,
            seq: inner.seq,
            started: now,
            started_at,
            active: now,
            activity: None,
            play_seen: None,
            test_processes: 0,
            state: CopyState::Booting,
            boot_ms: None,
            seen: None,
            first_push: None,
            test: crate::testrun::is_test(entry),
            refused: None,
            retry_of,
            start_no: start.no,
            boot: Boot::default(),
            slow_note: None,
            adopted: false,
            shown: (0, 0),
            warned_another: false,
            hear: start.hear,
            mute: own_dir.is_some(),
            sound,
            own_dir,
            log: None,
            sign_in: SignIn::Unknown,
            test_logs: vec![],
            looked: None,
            put_off: None,
            stopping: false,
        };
        if let Err(e) = self.copies.set_state(id, CopyState::Booting, Some(h.job.pid())) {
            eprintln!("gate: copy {id}: couldn't record its state: {e}");
        }
        if retry_of.is_none() {
            // a retry keeps the boot timeout it follows in `lastKill`
            inner.last_kill.remove(id);
        }
        // a folder is named only where this serve has gate's own one (none on a Mac or with a
        // stand-in Studio)
        let again = match start.no {
            1 => String::new(),
            n if start.hear => format!(" again (boot retry, start {n}, --sound)"),
            n if self.cfg.studio_root.is_none() => format!(" again (boot retry, start {n})"),
            n => format!(" again (boot retry, start {n}, from gate's own Studio folder, muted)"),
        };
        self.events.info(format!("{}: Studio starting{again}", noun(id)));
        if let Some(w) = loud(id, &h.sound).filter(|_| start.hear || self.cfg.studio_root.is_some()) {
            self.events.warn(w);
        }
        let reply = self.up_reply(entry, &h, false);
        inner.held.insert(id.to_string(), h);
        self.queue_cv.notify_all();
        (200, reply)
    }

    /// Makes a `gate test` place with `make` and marks its run live in the same step (under the
    /// Studios lock), so no copy list in between can call the new place stale.
    pub fn new_test_place(&self, make: impl FnOnce() -> Result<CopyEntry, String>) -> Result<CopyEntry, String> {
        let mut inner = self.inner();
        let entry = make()?;
        inner.live_tests.insert(entry.id.clone());
        Ok(entry)
    }

    /// A `gate test` run starts (`true`) or ends (`false`) on test place `id`.
    pub fn test_run(&self, id: &str, live: bool) {
        let mut inner = self.inner();
        if live {
            inner.live_tests.insert(id.to_string());
        } else {
            inner.live_tests.remove(id);
        }
    }

    /// Stops copy `id`'s Studio, if serve holds one: kills its job at once (a plugin can't
    /// close Studio, S3), or once its sign-in is over ([`Studios::stop_these`]). The file stays.
    pub fn down(&self, id: &str) -> Reply {
        let stopped = self.stop_these(vec![(id.to_string(), None)]).remove(id);
        let moved = stopped.as_ref().and_then(|c| c.to.as_deref()).map(crate::copies::display_path);
        (200, json!({"id": id, "stopped": stopped.is_some(), "recoveryMoved": moved}))
    }

    /// `gate copy refresh <id>`: rewrites copy `id` from the cached base `sha256` (the newer
    /// save the CLI just downloaded) and, when serve held its Studio, restarts it, so the first
    /// push on connect puts the worktree's branch back. Stop, rewrite and start happen in one
    /// hold of the Studios lock (the restart takes the slot the old Studio had, like the boot
    /// retry). Refused while the copy is in use ([`in_use`]) and for `gate test` places; the
    /// same base again changes nothing.
    pub fn refresh(&self, id: &str, sha256: &str, version: Option<u64>) -> Reply {
        self.refresh_saved(id, sha256, version, None)
    }

    /// [`Studios::refresh`]; `saved`: when Roblox says that version was saved (the CLI's
    /// `saved`), recorded as the copy's `baseSaved`.
    pub fn refresh_saved(&self, id: &str, sha256: &str, version: Option<u64>, saved: Option<String>) -> Reply {
        let entry = match self.copies.get(id) {
            Ok(Some(e)) => e,
            Ok(None) => return err(404, format!("no copy {id}. gate copy list shows the copies there are; gate copy new makes one")),
            Err(e) => return err(500, e),
        };
        if crate::testrun::is_test(&entry) {
            return err(409, format!("{id} is a gate test place, made and removed by its run: there is nothing to refresh"));
        }
        let base = match self.copies.base_by_sha(entry.source_place, sha256, version) {
            Ok(b) => crate::copies::Base { saved: saved.filter(|t| crate::auth::parse_iso(t).is_some()), ..b },
            Err(e) => return err(409, e),
        };
        let old = json!({"sha256": entry.base, "version": entry.version});
        if base.sha256 == entry.base {
            // already on the newest save: only its save time may be new (a copy made before it was recorded)
            if let Some(at) = &base.saved {
                if let Err(e) = self.copies.note_base_saved(id, &base.sha256, at) {
                    eprintln!("gate: copy {id}: couldn't record its base's save time: {e}");
                }
            }
            let held = self.inner().held.contains_key(id);
            return (200, json!({"id": id, "changed": false, "stopped": false, "restarted": false, "up": held, "base": old, "previousBase": old, "studioName": entry.studio_name()}));
        }
        // gate's own Studio folder too (a Studio update since the copy started means a new one,
        // and across drives that is a copy of Studio's files): never under the Studios lock.
        self.ready_own_folder();
        // the marked file is made before the lock: a place can be tens of MB
        let marked = match Copies::marked_base(id, entry.source_place, &base, crate::copies::for_tests(&entry)) {
            Ok(m) => m,
            Err(e) => return err(500, e),
        };
        let began = Instant::now();
        // when this first wanted to stop the Studio there is now (`Held::seq`)
        let mut asked = (0, Instant::now());
        let (mut inner, held, hear) = loop {
            self.find_logs(|i, _| i == id);
            self.look_at_starts();
            // (one a `down` stops isn't started again: the copy is refreshed without)
            let mut inner = match self.once_stopped(id) {
                Ok(i) => i,
                Err(no) => return no,
            };
            self.reap(&mut inner);
            let held = inner.held.contains_key(id);
            let hear = inner.held.get(id).is_some_and(|h| h.hear);
            if held {
                self.note_test_processes(&mut inner);
                if let Some(why) = inner.held.get(id).and_then(in_use) {
                    return (409, json!({"error": format!("copy {id} is in use: {why}. Refreshing restarts its Studio, which would end that. Run gate copy refresh {id} again once it is done"), "inUse": true}));
                }
                // the restart is a start: never while another Studio signs in, as `up`. That is
                // usually over in seconds, so it waits for it as for this one's own below
                if let Some(pid) = self.signing_in(inner.held.get(id).map(|h| h.job.pid())) {
                    if began.elapsed() < self.cfg.sign_in_cap {
                        drop(inner);
                        std::thread::sleep(SIGN_IN_POLL);
                        continue;
                    }
                    let e = format!("another Studio (pid {pid}) is still signing in to Roblox, so gate doesn't restart copy {id}'s Studio now; nothing was changed. Run gate copy refresh {id} again in a moment");
                    return (409, json!({"error": e, "retry": true, "waitingFor": runner::SIGN_IN}));
                }
                // nor when it couldn't start again: the Studio keeps running, nothing changed
                if let Some((code, mut no)) = cant_start(&inner, id) {
                    no["error"] = json!(format!("{}. Nothing was changed: copy {id}'s Studio keeps running on the old file", no["error"].as_str().unwrap_or("?")));
                    return (code, no);
                }
                // (not even as the spaced try: that would end a Studio that works)
                self.note_sign_in(&mut inner);
                if let Some(s) = &inner.signed_out {
                    let e = format!("{}. Nothing was changed: copy {id}'s Studio keeps running on the old file", self.signed_out_words(s));
                    return (409, json!({"error": e, "signedOut": true}));
                }
                if let Err(e) = self.pick_exe(&Start { hear, no: 1 }) {
                    return err(500, format!("{e}. Nothing was changed: copy {id}'s Studio keeps running on the old file"));
                }
                // a Studio that signs in gets its time, and then everything is checked again
                let seq = inner.held.get(id).map_or(0, |h| h.seq);
                if asked.0 != seq {
                    asked = (seq, Instant::now());
                }
                if asked.1.elapsed() < self.cfg.sign_in_cap && inner.held.get(id).is_some_and(|h| self.signs_in(h) != Signs::No) {
                    drop(inner);
                    std::thread::sleep(SIGN_IN_POLL);
                    continue;
                }
                self.stop(&mut inner, id, None);
            }
            break (inner, held, hear);
        };
        let (_, now) = match self.copies.refresh(id, &base, entry.source_place, &marked) {
            Ok(r) => r,
            Err(e) => {
                // `id` with `stopped`: serve's route thread ends the old plugin session, so a
                // `gate studio up` afterwards isn't refused as a second Studio for the copy
                let mut v = json!({"id": id, "error": e.to_string(), "stopped": held});
                if held {
                    v["error"] = json!(format!("{e}. Its Studio was stopped; gate studio up {id} starts it again on the old file"));
                }
                return (if matches!(e, crate::copies::RemoveError::NotFound(_)) { 404 } else { 409 }, v);
            }
        };
        let base_json = json!({"sha256": now.base, "version": now.version});
        self.events.info(format!("{}: refreshed from a newer base (version {} -> {})", noun(id), ver(entry.version), ver(now.version)));
        let mut v = json!({"id": id, "changed": true, "stopped": held, "restarted": false, "up": false, "base": base_json, "previousBase": old,
                           "file": crate::copies::display_path(&now.file), "studioName": now.studio_name(), "refreshed": now.refreshed});
        if held {
            match self.launch(&mut inner, &now, None, Start { hear, no: 1 }) {
                (200, up) => {
                    v["restarted"] = json!(true);
                    v["up"] = json!(true);
                    v["pid"] = up["pid"].clone();
                    v["state"] = up["state"].clone();
                    v["warnings"] = up["warnings"].clone();
                }
                (_, e) => {
                    v["note"] = json!(format!(
                        "the copy was refreshed, but its Studio couldn't start again: {}. gate studio up {id} --wait starts it",
                        e["error"].as_str().unwrap_or("?")
                    ));
                }
            }
        }
        (200, v)
    }

    /// Kills and forgets one held Studio: what became of its auto-recovery files, or None when there
    /// was no Studio. `why` (None: someone asked) goes into `lastKill`, with where those files are.
    fn stop(&self, inner: &mut Inner, id: &str, why: Option<&str>) -> Option<Cleared> {
        let mut h = inner.held.remove(id)?;
        self.warn_shown(id, &mut h);
        // Exit times of Studios that closed by themselves: this one if it already had, and any
        // other held one found dead too (reaped next), so the guard judges a write against all
        // of them. A Studio gate kills writes nothing (S3), so a kill adds none.
        let mut exits: Vec<SystemTime> =
            inner.held.values().filter(|o| exited_itself(&o.job)).filter_map(|o| o.job.exit_time()).collect();
        let by_itself = exited_itself(&h.job);
        if runner::ended_for_showing(&h.job) {
            inner.show_kills += 1;
        }
        let _ = h.job.kill();
        let _ = h.job.wait(Duration::from_secs(10));
        if by_itself {
            exits.push(h.job.exit_time().unwrap_or_else(SystemTime::now));
        }
        let dead = !h.job.is_alive();
        #[cfg(target_os = "macos")]
        let key = h.job.key().to_string();
        // Closes the job handle (the stub off Windows has nothing to close).
        #[cfg_attr(not(windows), allow(dropping_copy_types, clippy::drop_non_drop))]
        drop(h);
        // A killed Studio leaves its lock file behind: it would block `copy rm` and the next `up`.
        // Never the lock of a Studio that runs: the person may have opened the file since.
        let file = self.copies.file(id);
        #[cfg(not(target_os = "macos"))]
        let lock_doubt = {
            use crate::copies::LockState;
            let state = crate::copies::lock_after(&file, &self.exe_name());
            if !matches!(state, LockState::Held(_)) {
                let _ = std::fs::remove_file(crate::copies::lock_file(&file));
            }
            match state {
                LockState::Absent | LockState::Stale(_) => None,
                LockState::Held(why) | LockState::Unsure(why) => Some(format!("its lock: {why}")),
            }
        };
        #[cfg(target_os = "macos")]
        let lock_doubt = (dead && !gate_mac::file_lock::clear(&runner::record_dir(&self.copies.home), Some(&key), &file))
            .then(|| "something still has its file or lock".to_string());
        let doubt = if dead { lock_doubt } else { Some("its Studio didn't end".to_string()) };
        let cleared = self.clear_recovery(id, doubt);
        let said = cleared.said();
        let note = |sep: &str| said.as_ref().map(|s| format!("{sep}{s}")).unwrap_or_default();
        if said.is_some() {
            eprintln!("gate: {}{}", noun(id), note(": "));
        }
        match why {
            Some(w) => {
                inner.last_kill.insert(id.to_string(), format!("{w}{}", note("\n")));
                self.events.warn(format!("{}: Studio stopped: {}{}", noun(id), first_line(w), note("; ")));
            }
            None => self.events.info(format!("{}: Studio stopped{}", noun(id), note("; "))),
        }
        let _ = self.copies.set_state(id, CopyState::Down, None);
        // a slot and RAM are free: the queue judges again
        self.queue_cv.notify_all();
        let left = inner.held.len();
        for d in inner.guard.copy_exited(id, &exits, left) {
            eprintln!("gate: copy {id}'s Studio exited: Studio setting file {} {}", d["file"].as_str().unwrap_or("?"), d["action"].as_str().unwrap_or("?"));
        }
        Some(cleared)
    }

    /// Moves the auto-recovery files copy `id`'s Studio left to `~/.gate/recovery-moved`, now that
    /// it has ended (`crate::recovery::clear`).
    fn clear_recovery(&self, id: &str, doubt: Option<String>) -> Cleared {
        let Some(dir) = &self.copies.autosaves else { return Cleared::default() };
        let cleared = crate::recovery::clear(dir, &self.copies.home, id, doubt, Some(&self.exe_name()), crate::auth::now());
        self.say_pruned(cleared.pruned);
        cleared
    }

    /// Serve start: deletes the moved auto-recovery files past their limits
    /// (`crate::recovery::prune`).
    pub fn prune_recovery(&self) {
        if self.copies.autosaves.is_some() {
            self.say_pruned(crate::recovery::prune(&self.copies.home, Some(&self.exe_name()), crate::auth::now()));
        }
    }

    fn say_pruned(&self, n: usize) {
        if n > 0 {
            self.events.info(format!("deleted {n} old auto-recovery files from ~/.gate/recovery-moved"));
        }
    }

    /// Forgets Studios that died: closed, crashed or killed from outside, or ended by gate's own
    /// supervision (`runner::ended_why`).
    fn reap(&self, inner: &mut Inner) {
        let why = |job: &StudioJob| {
            runner::ended_why(job).unwrap_or_else(|| {
                let exit = job.exit_code();
                let code = exit.map(|c| format!("{c:#x}")).unwrap_or_else(|| "?".into());
                match runner::crash_note(exit, cfg!(target_os = "macos")) {
                    Some(note) => format!("Studio exited by itself (exit code {code}); {note}"),
                    None => format!("Studio exited by itself (exit code {code})"),
                }
            })
        };
        let gone: Vec<(String, String)> =
            inner.held.iter().filter(|(_, h)| !h.job.is_alive()).map(|(id, h)| (id.clone(), why(&h.job))).collect();
        for (id, why) in gone {
            self.stop(inner, &id, Some(&why));
        }
    }

    /// Whether the PC's CPU was busy ([`crate::boot::BUSY`]) when the watchdog last looked: a
    /// Studio then starts things slowly, so a start's limit waits (`gate test`'s run start).
    pub fn cpu_busy(&self) -> bool {
        self.inner().cpu.is_some_and(|p| p >= crate::boot::BUSY)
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
        if h.state == CopyState::Booting {
            limit_cpu(&h.job, &self.cfg.budget, id);
        }
        h.refused = None;
        h.state = CopyState::Up;
        h.active = Instant::now();
        h.seen = Some(Instant::now());
        h.boot_ms.get_or_insert(h.started.elapsed().as_millis() as u64);
        let pid = h.job.pid();
        let started_at = h.started_at;
        // Its place opens only once Studio is signed in.
        if inner.signed_out.as_ref().is_some_and(|s| started_at > s.since) {
            self.signed_in_again(&mut inner);
        }
        let _ = self.copies.set_state(id, CopyState::Up, Some(pid));
        true
    }

    /// Whether a mute pass has anything to do: (some held Studio gate mutes, one of them still
    /// booting). Serve's mute thread passes every 250 ms while one boots, else on the watchdog tick.
    pub fn mute_wanted(&self) -> (bool, bool) {
        let inner = self.inner();
        let muted = || inner.held.values().filter(|h| h.mute);
        (muted().next().is_some(), muted().any(|h| h.state == CopyState::Booting))
    }

    /// One mute pass (`mute::pass`) over the held Studios gate mutes (only the booting ones with
    /// `booting_only`): every process in each one's job, on `mixer` (Windows' sessions; a fake in
    /// tests). The Studios lock is let go while the mixer is asked. A copy whose sessions went
    /// away stays `muted` (Windows keeps the mute for its program).
    pub fn mute_pass(&self, mixer: Result<&mut dyn Mixer, String>, booting_only: bool) {
        let targets: Vec<(crate::mute::Target, u64)> = {
            let inner = self.inner();
            inner
                .held
                .iter()
                .filter(|(_, h)| h.mute && (!booting_only || h.state == CopyState::Booting))
                .map(|(id, h)| {
                    let pids = h.job.processes().unwrap_or_else(|_| vec![h.job.pid()]);
                    (crate::mute::Target { id: id.clone(), pids }, h.seq)
                })
                .collect()
        };
        if targets.is_empty() {
            return;
        }
        let folder = match &self.cfg.studio_root {
            Some(root) => crate::mute::folder_of(root),
            None => Err(no_mute_here(&self.cfg)),
        };
        let list: Vec<crate::mute::Target> = targets.iter().map(|(t, _)| t.clone()).collect();
        let out = crate::mute::pass(mixer, folder.as_ref().map_err(Clone::clone), &list);
        let mut inner = self.inner();
        for ((id, sound), (_, seq)) in out.into_iter().zip(&targets) {
            let Some(h) = inner.held.get_mut(&id).filter(|h| h.seq == *seq) else { continue };
            let sound = if sound == Sound::Pending && h.sound == Sound::Muted { Sound::Muted } else { sound };
            if sound != h.sound {
                match &sound {
                    Sound::Muted => self.events.info(format!("{}: muted", noun(&id))),
                    Sound::NotMuted(why) if !matches!(h.sound, Sound::NotMuted(_)) => self.events.warn(format!("{}: not muted: {why}", noun(&id))),
                    _ => {}
                }
            }
            h.sound = sound;
        }
    }

    /// Serve refused copy `id`'s plugin `begin` with `why` (kept for the boot timeout's message).
    pub fn begin_refused(&self, id: &str, why: &str) {
        if let Some(h) = self.inner().held.get_mut(id) {
            h.refused = Some(why.to_string());
        }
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

    /// A push, test, play or edit in copy `id` (resets its idle time); `what` is shown as
    /// `lastActivity`.
    pub fn touch(&self, id: &str, what: &'static str) {
        self.touch_by(id, what, None);
    }

    /// [`Studios::touch`], noting who (`by`, a requester's label). Sets the idle clock and the
    /// work clock; a `world` job or a plugin-reported `edit` also the world clock (state that may
    /// not be in git, which reclaim leaves alone for `reclaim.world_quiet_ms`). False: not held.
    pub fn touch_by(&self, id: &str, what: &'static str, by: Option<String>) -> bool {
        let mut inner = self.inner();
        let Some(h) = inner.held.get_mut(id) else { return false };
        let now = Instant::now();
        h.active = now;
        h.activity = Some(what);
        h.worked = now;
        if matches!(what, "world" | "edit") {
            h.world_seen = Some(now);
        }
        if by.is_some() {
            h.touched_by = by;
        }
        true
    }

    /// Copy `id`'s plugin says it is in a play session (Play, Run or a test): in use. `from`
    /// names which plugin said so (shown as `lastActivity`). False when serve holds no Studio
    /// for it.
    pub fn playing(&self, id: &str, from: &'static str) -> bool {
        let mut inner = self.inner();
        let Some(h) = inner.held.get_mut(id) else { return false };
        let now = Instant::now();
        h.active = now;
        h.activity = Some(from);
        h.play_seen = Some(now);
        true
    }

    /// Copy `id`'s edit plugin says no play session runs: `playing` reads false at once
    /// (idle time still counts from the last activity).
    pub fn play_ended(&self, id: &str) {
        if let Some(h) = self.inner().held.get_mut(id) {
            h.play_seen = None;
        }
    }

    /// Counts the other Studio processes in each held job (a multiplayer test's server and
    /// clients run as more Studio processes in the copy's job) and treats a copy with
    /// any as in use. Only processes with Studio's own image count, so a helper of another
    /// kind (a crash handler) never keeps a copy busy. Skipped when the process list can't be
    /// read.
    fn note_test_processes(&self, inner: &mut Inner) {
        let Ok(studios) = runner::pids_named(&self.exe_name()) else { return };
        let now = Instant::now();
        for h in inner.held.values_mut() {
            let main = h.job.pid();
            let n = h.job.processes().unwrap_or_default().iter().filter(|p| **p != main && studios.contains(p)).count();
            h.test_processes = n;
            if n > 0 {
                h.active = now;
                h.worked = now;
                h.activity = Some("multiplayer test");
            }
        }
    }

    /// Warns of a hidden Studio whose window showed since the last pass, and once of another
    /// Studio under it (macOS).
    fn note_shown(&self, inner: &mut Inner) {
        for (id, h) in inner.held.iter_mut() {
            self.warn_shown(id, h);
        }
    }

    fn warn_shown(&self, id: &str, h: &mut Held) {
        let (starting, later) = runner::shown(&h.job);
        let (had_starting, had_later) = std::mem::replace(&mut h.shown, (starting, later));
        let times = |n: u32| if n == 1 { "once".to_string() } else { format!("{n} times") };
        let warn = |message: String| {
            eprintln!("gate: {message}");
            self.events.warn(message);
        };
        if starting > had_starting {
            warn(format!("{}: its Studio's window showed on the screen while it started ({} so far); gate hid it", noun(id), times(starting)));
        }
        if later > had_later {
            warn(format!("{}: its Studio's window showed on the screen after it had started ({} so far); gate hid it", noun(id), times(later)));
        }
        if let (Some(pid), false) = (runner::another_studio(&h.job), h.warned_another) {
            h.warned_another = true;
            warn(format!(
                "{}: its Studio started another one (pid {pid}). It may be yours (macOS gives a file you open to the Studio that is running), so gate leaves it alone; if it isn't, close it by hand",
                noun(id)
            ));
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

    /// Why copy `id`'s Studio is in use (a play session, a multiplayer test), as plain `gate copy
    /// refresh` refuses it; `None` when it isn't held or isn't in use.
    /// Why copy `id` was last stopped by a reclaim (its `lastKill`), while it is down.
    pub fn reclaimed(&self, id: &str) -> Option<String> {
        let inner = self.inner();
        if inner.held.contains_key(id) {
            return None;
        }
        inner.last_kill.get(id).filter(|k| k.starts_with("reclaimed for ")).cloned()
    }

    /// Copy `id`'s Studio launch (`seq`) and when it was last worked in: a world job, a
    /// plugin-reported edit, a push, an MCP touch or a multiplayer test (the later of the world
    /// and work clocks). Reclaim's world check reuses a clean verdict only while both hold. None
    /// when serve holds no Studio for it.
    pub fn world_clock(&self, id: &str) -> Option<(u64, Option<Instant>)> {
        self.inner().held.get(id).map(|h| (h.seq, Some(h.world_seen.map_or(h.worked, |w| w.max(h.worked)))))
    }

    pub fn in_use(&self, id: &str) -> Option<String> {
        self.inner().held.get(id).and_then(in_use)
    }

    /// How long ago copy `id`'s last play report came, while it still counts as playing. None:
    /// no play report counts (or serve holds no Studio for it).
    pub fn play_age(&self, id: &str) -> Option<Duration> {
        self.inner().held.get(id).and_then(|h| h.play_seen).map(|t| t.elapsed()).filter(|a| *a < PLAYING_FRESH)
    }

    /// Tests: dates copy `id`'s last play report `ago`.
    #[cfg(test)]
    pub(crate) fn play_seen_ago(&self, id: &str, ago: Duration) {
        if let Some(h) = self.inner().held.get_mut(id) {
            h.play_seen = Instant::now().checked_sub(ago);
        }
    }

    /// Why `gate test --copy` can't start in copy `id`'s Studio now, as an error: another
    /// session plays in it, or (`retry`) its first push is still being planned.
    pub fn test_refusal(&self, id: &str) -> Option<Reply> {
        let inner = self.inner();
        let h = inner.held.get(id)?;
        if let Some(why) = in_use(h) {
            return Some(err(409, format!("copy {id} is in use: {why}. gate test --copy needs it in edit mode: stop that play (EndTest, or start_stop_play), then run it again")));
        }
        let planning = h.first_push.as_ref().is_some_and(|p| p["state"] == "planning");
        planning.then(|| (409, json!({"error": format!("the first push into copy {id} is still being planned"), "retry": true})))
    }

    /// Records how the first push into copy `id` went (shown as `firstPush`).
    pub fn set_first_push(&self, id: &str, v: Value) {
        if let Some(h) = self.inner().held.get_mut(id) {
            h.first_push = Some(v);
        }
    }

    /// The booting Studios that are out of time now (`boot::Boot::judge`). One past the boot timeout
    /// that still moves gets more, and serve says so once.
    fn late_boots(&self, inner: &mut Inner) -> Vec<Late> {
        let (limits, now) = (self.cfg.boot_limits(), Instant::now());
        let mut out = vec![];
        // (one that a `down` waits for ends by that, with no retry)
        for (id, h) in inner.held.iter_mut().filter(|(_, h)| h.state == CopyState::Booting && !h.stopping) {
            let elapsed = h.started.elapsed();
            let verdict = match h.boot.judge(elapsed, now, &limits) {
                // its plugin came and was refused: more time changes nothing
                Verdict::Slow(_) | Verdict::TooSlow(_) if h.refused.is_some() => Verdict::Stuck,
                v => v,
            };
            let too_slow = match verdict {
                Verdict::Wait => continue,
                Verdict::Slow(sign) => {
                    if h.slow_note.is_none() {
                        let note = format!(
                            "still booting after {} s, but {}: gate gives it up to {} s",
                            limits.timeout.as_secs_f64(),
                            sign.say(),
                            limits.max.as_secs_f64()
                        );
                        self.events.info(format!("{}: {note}", noun(id)));
                        h.slow_note = Some(note);
                    }
                    continue;
                }
                Verdict::TooSlow(sign) => Some(sign),
                Verdict::Stuck => None,
            };
            let longer = h.slow_note.is_some() || too_slow.is_some();
            out.push(Late {
                id: id.clone(),
                seq: h.seq,
                first: h.retry_of.unwrap_or(h.started_at),
                no: h.start_no,
                hear: h.hear,
                own: h.own_dir.clone(),
                muted: h.mute && !h.adopted,
                refused: h.refused.clone(),
                files_missing: h.boot.files_missing,
                secs: if longer { elapsed.as_secs_f64().round() } else { limits.timeout.as_secs_f64() },
                too_slow,
                load: h.boot.load,
            });
        }
        out
    }

    /// Whether `l` is to start once more and can't yet: that is a start too, so it waits, on its old
    /// Studio, while another one signs in.
    fn retry_waits(&self, inner: &Inner, l: &Late) -> bool {
        l.again() && inner.signed_out.is_none() && self.signing_in(inner.held.get(&l.id).map(|h| h.job.pid())).is_some()
    }

    /// Kills the Studios that ran out of time booting, and starts each that hung for the first time
    /// once more (the first start of a newly updated Studio can hang loading plugins; the retry then
    /// boots in seconds), in the same lock hold, so nothing in between sees the copy without a
    /// Studio. The retry goes where the first start went: muted from gate's own Studio folder (a new
    /// one if that was broken: `mended`), never to the normal folder; `--sound` stays `--sound`. None
    /// while Studio is known to be signed out. One that signs in is left to a later pass.
    fn end_boots<'a>(&'a self, mut inner: std::sync::MutexGuard<'a, Inner>, late: Vec<Late>, mended: &BTreeMap<String, String>) -> std::sync::MutexGuard<'a, Inner> {
        for l in late {
            let id = &l.id;
            inner = self.look_again(inner, id);
            // it may have connected, or gone, or been stopped, while gate looked at its folder
            if !inner.held.get(id).is_some_and(|h| h.seq == l.seq && h.state == CopyState::Booting && !h.stopping) {
                continue;
            }
            if self.put_off(&mut inner, id, self.cfg.sign_in_cap) {
                continue;
            }
            if self.retry_waits(&inner, &l) {
                continue;
            }
            let again = l.again() && inner.signed_out.is_none();
            let mut why = self.boot_timeout_message(&l, again);
            if let Some(m) = mended.get(id) {
                why += &format!(". gate's own Studio folder was broken ({m}), so gate made a new one");
            }
            if let Some(s) = inner.signed_out.as_ref().filter(|_| l.refused.is_none()) {
                why = format!("{SIGNED_OUT} ({}'s hidden Studio stopped at the sign-in page), so gate doesn't start this one again. {why}", noun(&s.copy));
            }
            eprintln!("gate: copy {id}: {why}");
            self.stop(&mut inner, id, Some(&why));
            if !again {
                continue;
            }
            let why = inner.last_kill.get(id).cloned().unwrap_or(why); // with where the recovery files are
            let entry = match self.copies.get(id) {
                Ok(Some(e)) => e,
                _ => continue, // removed meanwhile: nothing to start
            };
            // where this start was and where the next goes
            let this = if l.muted { ", from gate's own Studio folder, muted" } else { "" };
            let how = match (l.muted, mended.contains_key(id)) {
                (true, true) => "once more, from a new folder of gate's own, so it stays muted",
                (true, false) => "once more, from gate's own Studio folder again, so it stays muted",
                _ => "once more",
            };
            self.events.warn(format!("{}: boot timeout after {} s (start 1{this}); starting it {how} (start 2)", noun(id), l.secs));
            eprintln!("gate: copy {id}: after the boot timeout, starting its Studio {how} (start 2)");
            let (code, v) = self.launch(&mut inner, &entry, Some(l.first), Start { hear: l.hear, no: 2 });
            if code == 200 {
                let said = match v["sound"].as_str() {
                    _ if self.cfg.studio_root.is_none() => "",
                    Some("on") => ", from Studio's normal folder with --sound",
                    _ => ", from gate's own Studio folder, muted",
                };
                inner.last_kill.insert(id.clone(), format!("{why}\n(gate started Studio once more after this boot timeout: start 2{said})"));
            } else {
                let e = v["error"].as_str().unwrap_or("?").to_string();
                inner.last_kill.insert(id.clone(), format!("{why}. The retry after the boot timeout (start 2) couldn't start: {e}"));
                self.events.warn(format!("{}: the boot retry (start 2) couldn't start: {}", noun(id), first_line(&e)));
            }
        }
        inner
    }

    /// One watchdog pass: forget exited Studios; kill copies that never booted (with the log
    /// tail); mark ones whose plugin went quiet `stuck`; then, below the RAM floor, stop what
    /// the runner's policy picks. A stop due while the Studio signs in is put off. Serve calls it
    /// whenever it is [`Studios::pass_due`].
    pub fn tick(&self) {
        self.find_logs(|_, h| h.state == CopyState::Booting);
        if self.inner().held.values().any(|h| h.state == CopyState::Booting) {
            self.look_at_starts(); // for a boot retry
        }
        self.pass();
        let mut inner = self.inner();
        for h in inner.held.values_mut() {
            // one no longer wanted starts anew should it be wanted again
            h.put_off = h.put_off.take().filter(|p| p.wanted).map(|p| PutOff { wanted: false, ..p });
        }
        *self.pass_by.lock().unwrap_or_else(|e| e.into_inner()) = inner.held.values().filter_map(|h| h.put_off.as_ref()).map(|p| p.until).min();
        self.queue_pass(&mut inner);
    }

    /// The queue's part of a watchdog pass: cancels places whose CLI went away (nobody waits on
    /// them and nobody asked again for `queue_keep`), counts the pass for every waiter (reclaim
    /// waits for one) and for an ended reclaim round, and wakes the waiters (RAM moves by itself).
    fn queue_pass(&self, inner: &mut Inner) {
        for e in inner.queue.expire(self.cfg.queue_keep) {
            let text = format!("cancelled {} for {} after {:.0} s: the CLI went away", noun(&e.id), e.label(), e.since.elapsed().as_secs_f64());
            let fields = self.log_fields(inner, &e.id, e.by.as_ref(), json!({"kind": e.need.as_str(), "why": "the CLI went away", "waitedMs": e.since.elapsed().as_millis() as u64, "waitingFor": e.waiting_for}));
            self.events.record("warn", "cancel", text, fields, None);
        }
        for e in &mut inner.queue.entries {
            e.passes = e.passes.saturating_add(1);
        }
        if let Some(r) = inner.round.as_mut().filter(|r| r.ended) {
            r.passes_after += 1;
        }
        self.queue_cv.notify_all();
    }

    /// Ends every place in the queue (serve is stopping or handed over): each waiter is answered
    /// `409 {retry, waitingFor: "serve"}` and asks the next serve.
    fn end_queue(&self, inner: &mut Inner) {
        let gone = std::mem::take(&mut inner.queue.entries);
        for e in gone {
            let text = format!("cancelled {} for {} after {:.0} s: gate serve is stopping", noun(&e.id), e.label(), e.since.elapsed().as_secs_f64());
            self.events.record("warn", "cancel", text, json!({"id": e.id, "kind": e.need.as_str(), "why": "serve stopping"}), None);
        }
        self.queue_cv.notify_all();
    }

    /// The queue as `gate copy list` / `gate status` show it (`queue`).
    pub fn queue_json(&self) -> Value {
        self.inner().queue.json()
    }

    /// Whether the next watchdog pass is due, the last one having begun at `last`: every
    /// `cfg.watchdog_every`, or sooner when the time of a put-off stop is up.
    pub fn pass_due(&self, last: Instant) -> bool {
        let by = *self.pass_by.lock().unwrap_or_else(|e| e.into_inner());
        last.elapsed() >= self.cfg.watchdog_every || by.is_some_and(|t| Instant::now() >= t)
    }

    fn pass(&self) {
        let mut inner = self.inner();
        {
            self.note_shown(&mut inner);
            self.reap(&mut inner);
            // Every held Studio is alive now: older settings changes are the person's.
            for d in inner.guard.settle(SystemTime::now()) {
                eprintln!("gate: Studio setting file {} changed outside any copy's exit: kept", d["file"].as_str().unwrap_or("?"));
            }
            self.watch_boots(&mut inner);
            self.stop_signed_out(&mut inner);
            self.note_sign_in(&mut inner);
            let mut late = self.late_boots(&mut inner);
            for l in &late {
                inner = self.look_again(inner, &l.id);
            }
            late.retain(|l| !self.put_off(&mut inner, &l.id, self.cfg.sign_in_cap));
            // a retry whose turn hasn't come is for a later pass, folder and all
            late.retain(|l| !self.retry_waits(&inner, l));
            // Looking at gate's Studio folder takes a while: not under the lock.
            // A muted retry needs the folder of the Studio that is current now: the first start may have
            // been an older one's, or an earlier serve's that had none (adopted).
            let retry = self.cfg.studio_root.is_some() && late.iter().any(|l| l.again() && !l.hear);
            if inner.signed_out.is_none() && (retry || late.iter().any(|l| l.refused.is_none() && l.own.is_some())) {
                drop(inner);
                let mended = self.mend(&late);
                if retry {
                    self.ready_own_folder();
                }
                inner = self.inner();
                self.reap(&mut inner);
                inner = self.end_boots(inner, late, &mended);
            } else {
                inner = self.end_boots(inner, late, &BTreeMap::new());
            }
            // Stuck: Studio lives but its plugin stopped reporting.
            for (id, h) in inner.held.iter_mut() {
                if h.state == CopyState::Up && h.seen.is_none_or(|t| t.elapsed() >= self.cfg.stuck_after) && h.job.is_alive() {
                    h.state = CopyState::Stuck;
                    let _ = self.copies.set_state(id, CopyState::Stuck, Some(h.job.pid()));
                    self.events.warn(format!("{}: stuck (its Gate plugin stopped reporting)", noun(id)));
                }
            }
            if inner.held.is_empty() {
                inner.ram_alarm = None;
                return;
            }
            self.note_test_processes(&mut inner);
            let Ok(free) = (self.cfg.free_ram)() else { return };
            let running: Vec<Running> = inner
                .held
                .iter()
                .map(|(id, h)| Running {
                    id: id.clone(),
                    started_seq: h.seq,
                    interactive: !h.test,
                    idle_secs: h.active.elapsed().as_secs(),
                    main_pid: h.job.pid(),
                    processes: h.job.memory().unwrap_or_default(),
                })
                .collect();
            let plan = runner::watchdog(&self.cfg.budget, free, &running);
            if plan.stops.is_empty() && plan.still_short_mb == 0 {
                if free >= self.cfg.budget.watchdog_floor_mb && inner.ram_alarm.take().is_some() {
                    self.events.info(format!("RAM back above the {} MB floor: {free} MB free", self.cfg.budget.watchdog_floor_mb));
                }
                return;
            }
            let hard = free < self.cfg.budget.hard_floor_mb.min(self.cfg.budget.watchdog_floor_mb);
            let cap = if hard { self.cfg.sign_in_cap.min(CRITICAL_CAP) } else { self.cfg.sign_in_cap };
            let mut put_off = vec![];
            for s in &plan.stops {
                let (Stop::Studio { id, .. } | Stop::Children { id, .. }) = s;
                inner = self.look_again(inner, id);
                // (gone, or another Studio, if the lock was let go)
                if !running.iter().any(|r| r.id == *id && inner.held.get(id).is_some_and(|h| h.seq == r.started_seq)) {
                    continue;
                }
                if self.put_off(&mut inner, id, cap) {
                    put_off.push(id);
                    continue;
                }
                match s {
                    Stop::Studio { id, reason } => {
                        eprintln!("gate: stopping copy {id}'s Studio: {reason}");
                        self.stop(&mut inner, id, Some(reason));
                    }
                    Stop::Children { id, pids, reason } => {
                        eprintln!("gate: killing copy {id}'s test processes {pids:?}: {reason}");
                        if let Some(h) = inner.held.get(id) {
                            for pid in pids {
                                let _ = h.job.kill_process(*pid);
                            }
                        }
                        inner.last_kill.insert(id.clone(), format!("{reason}; its multiplayer test processes were killed"));
                        self.events.warn(format!("{}: multiplayer test processes killed: {reason}", noun(id)));
                    }
                }
            }
            inner.last_watchdog = Some(json!({"at": crate::auth::iso(crate::auth::now()), "freeRamMb": free, "plan": plan, "putOff": put_off}));
            // Nothing more gate may stop and RAM still below the floor: say so loudly (every
            // copy left is in use; the rest of the RAM is other programs'), rather than let the
            // machine run out quietly.
            if plan.still_short_mb > 0 {
                let b = &self.cfg.budget;
                let level = if plan.critical {
                    format!("RAM CRITICALLY LOW: {free} MB free, below the {} MB hard floor", b.hard_floor_mb.min(b.watchdog_floor_mb))
                } else {
                    format!("RAM LOW: {free} MB free, below the {} MB floor", b.watchdog_floor_mb)
                };
                let left = measure(&inner.held);
                let held_mb: u64 = left.iter().map(|m| m.job_mb).sum();
                let stopped = if plan.stops.is_empty() { String::new() } else { format!(" after stopping {} things", plan.stops.len()) };
                let message = format!(
                    "{level}{stopped}; gate's {} Studios left hold {held_mb} MB and are all in use (or running a gate test above the hard floor), so gate stops nothing more. \
                     Close other programs (a test suite, a game) or stop a copy you're done with (gate studio down <id>); \
                     new copies wait for memory",
                    left.len()
                );
                // said at once, again every RAM_ALARM_EVERY, and at once when it turns
                // critical; the numbers in `ramAlarm` follow every pass
                let warn = inner.ram_alarm.as_ref().is_none_or(|a| a.warned.elapsed() >= RAM_ALARM_EVERY || (plan.critical && !a.warned_critical));
                let since = inner.ram_alarm.as_ref().map(|a| a.since.clone()).unwrap_or_else(|| crate::auth::iso(crate::auth::now()));
                let (warned, warned_critical) = match &inner.ram_alarm {
                    Some(a) if !warn => (a.warned, a.warned_critical),
                    _ => (Instant::now(), plan.critical),
                };
                inner.ram_alarm = Some(RamAlarm { warned, since, critical: plan.critical, warned_critical, free_mb: free, message: message.clone() });
                if warn {
                    eprintln!("gate: {message}");
                    self.events.warn(message);
                }
            }
        }
    }

    /// What a boot that ran out of time leaves in `lastKill`; `more`: a retry follows (then without
    /// the advice for a final kill). A retry's message reads Studio's log from the first start on.
    fn boot_timeout_message(&self, l: &Late, more: bool) -> String {
        let (secs, no) = (l.secs, l.no);
        let didnt = format!("boot timeout: the Gate plugin in the copy didn't connect within {secs} s");
        let tail = format!("Usually a dialog is waiting {HIDDEN}, Studio isn't signed in, or the Gate plugin isn't installed (gate plugin install) or lacks HTTP permission: gate doctor checks what it can");
        // what nobody should read as "start it with sound then"
        let muted = match self.cfg.studio_root.as_deref().filter(|_| l.muted) {
            Some(root) => format!(". gate never starts it with sound by itself (its own Studio folder in {} is made again when it doesn't match Studio's; if no copy starts though Studio opens fine by hand, move that folder away with no copy running and start one again)", root.display()),
            None => String::new(),
        };
        let from = if l.muted { ", from gate's own Studio folder, muted" } else { "" };
        let mut why = match (&l.refused, l.too_slow) {
            (Some(r), _) => format!("boot timeout: the Gate plugin in the copy connected within {secs} s but gate serve refused it, so gate killed its Studio: {r}"),
            (None, Some(sign)) => {
                let load = match (sign, l.load) {
                    (Sign::Log, Some(p)) if p >= crate::boot::BUSY => format!(" and the PC's CPU was {p:.0}% busy"),
                    _ => String::new(),
                };
                format!(
                    "{didnt}, the most one start gets (bootMaxSecs), though {}{load}, so gate killed its Studio. It was slow rather than stuck, so gate doesn't start it again by itself: start it again when the PC is less busy, or raise bootMaxSecs in ~/.gate/budget.json. If the PC wasn't busy: {}",
                    sign.say(),
                    tail.replacen("Usually", "usually", 1)
                )
            }
            (None, None) if more => format!("{didnt} (start {no}{from}), so gate killed its Studio"),
            (None, None) if no == 2 => format!("{didnt}, twice (gate started Studio once more after the first timeout{from}), so gate killed its Studio{muted}. {tail}"),
            (None, None) => format!("{didnt}, so gate killed its Studio{muted}. {tail}"),
        };
        let (id, since) = (&l.id, l.first);
        match self.cfg.logs().and_then(|d| studio_log::tail(&d, &self.copies.file(id), since, LOG_TAIL_LINES)) {
            Some((file, lines)) => why += &format!(". Last lines of its Studio's newest log ({}):\n{}", file.display(), lines.join("\n")),
            None => why += ". No Studio log written since the launch was found",
        }
        why
    }

    /// Serve start: finds Studios running a `gate-*.rbxl` that this serve doesn't hold, and
    /// kills those whose command line names a file under `~/.gate/copies` (an earlier serve's
    /// copies) and that have no window on the caller's (the person's) desktop. Others are only
    /// reported. Returns what it found.
    #[cfg(not(target_os = "macos"))]
    pub fn sweep(&self) -> Result<Vec<Value>, String> {
        let held: Vec<u32> = self.inner().held.values().flat_map(|h| h.job.processes().unwrap_or_default()).collect();
        let found = runner::sweep_orphans_named(&self.exe_name(), &held)?;
        let root = self.copies.home.join("copies");
        let asked = Instant::now();
        let out: Vec<Value> = found
            .into_iter()
            .map(|o| {
                let ours = names_file_under(&o, &root);
                // A copy file someone opened in a Studio on their own screen (double-click) is
                // theirs, unsaved work and all: only Studios off-screen (a dead serve's, on the
                // hidden desktop) are killed.
                let on_screen = ours && runner::has_window_on_this_desktop(o.pid);
                let killed = ours && !on_screen && {
                    while asked.elapsed() < self.cfg.sign_in_cap && self.orphan_signs_in(&o) {
                        std::thread::sleep(SIGN_IN_POLL);
                    }
                    runner::kill_pid(o.pid).is_ok()
                };
                json!({"pid": o.pid, "file": o.file, "gateCopy": ours, "onScreen": on_screen, "killed": killed})
            })
            .collect();
        self.inner().orphans = out.clone();
        Ok(out)
    }

    /// Whether a Studio on a copy's file that serve doesn't hold is signing in (one whose handover
    /// couldn't be taken up may still be booting), by its log.
    #[cfg(not(target_os = "macos"))]
    fn orphan_signs_in(&self, o: &Orphan) -> bool {
        let id = o.file.get("gate-".len()..o.file.len().saturating_sub(".rbxl".len()));
        let (Some(id), Some(dir), Some(age)) = (id, self.cfg.logs().filter(|_| self.reads_sign_in()), age_of(o.pid)) else { return false };
        let since = SystemTime::now().checked_sub(age).unwrap_or_else(SystemTime::now);
        let mine = |t: &String| studio_log::pid_of(t).is_none_or(|p| p == o.pid);
        let text = studio_log::named(&dir, &self.copies.file(id), since).filter_map(|p| studio_log::read_start(&p)).find(mine);
        text.is_some_and(|t| studio_log::busy(&t, age, self.cfg.sign_in_settle))
    }

    /// Serve start, once it owns the copies and has adopted what was handed over: ends the
    /// Studios an earlier serve left, going by their records (`gate_mac::sweep`), never by a
    /// command line. Any other Studio on a `gate-*.rbxl` is only reported: it may be the
    /// person's. Returns what it found, with a `note` where something is to be done by hand.
    #[cfg(target_os = "macos")]
    pub fn sweep(&self) -> Result<Vec<Value>, String> {
        use gate_mac::record::Sweeper;
        let (keys, held): (Vec<String>, Vec<u32>) = {
            let inner = self.inner();
            let jobs = || inner.held.values().map(|h| &h.job);
            (jobs().map(|j| j.key().to_string()).collect(), jobs().flat_map(|j| j.processes().unwrap_or_default()).collect())
        };
        let swept = gate_mac::sweep::sweep(&runner::record_dir(&self.copies.home), Sweeper::Serve, &keys)?;
        let done: Vec<u32> = swept.iter().filter_map(|s| s.pid).chain(held).collect();
        let mut out: Vec<Value> = swept
            .into_iter()
            .map(|s| {
                let file = s.file.as_deref().and_then(Path::file_name).map(|n| n.to_string_lossy().into_owned());
                json!({"pid": s.pid, "file": file, "gateCopy": true, "onScreen": false, "killed": s.killed, "note": s.note})
            })
            .collect();
        let root = self.copies.home.join("copies");
        let lines: Vec<(u32, String)> =
            gate_mac::sys::list_named(&self.exe_name())?.into_iter().map(|(pid, args)| (pid, args.join(" "))).collect();
        out.extend(runner::orphan_candidates(&lines, &done).into_iter().map(|o| {
            json!({"pid": o.pid, "file": o.file, "gateCopy": names_file_under(&o, &root), "onScreen": false, "killed": false,
                   "note": "gate has no record of starting it; close it by hand"})
        }));
        self.inner().orphans = out.clone();
        Ok(out)
    }

    /// Serve start, after the handover adoption and the orphan sweep: deletes the lock files
    /// Studios gone without a clean exit left on registered copies this serve doesn't hold (a
    /// serve killed hard takes its Studios with it, and their locks stay). A lock gate can't
    /// prove stale stays, as does one a live Studio wrote (another serve's, or the person's).
    /// Returns one line per lock found: `{id, lock, cleared, why}`.
    #[cfg(windows)]
    pub fn clear_stale_locks(&self) -> Vec<Value> {
        let Ok(reg) = self.copies.load() else { return vec![] };
        let inner = self.inner();
        let mut out = vec![];
        for c in reg.copies.iter().filter(|c| !inner.held.contains_key(&c.id)) {
            let lock = c.lock_file();
            if !lock.exists() {
                continue;
            }
            let r = crate::copies::clear_stale_lock(&self.copies.home, &c.file);
            let why = r.as_ref().err().cloned();
            if r.is_ok() {
                self.events.info(format!("{}: removed the lock a Studio gone without a clean exit left", noun(&c.id)));
            }
            out.push(json!({"id": c.id, "lock": crate::copies::display_path(&lock), "cleared": r.is_ok(), "why": why}));
        }
        out
    }

    /// Off Windows nothing is cleared at serve start (macOS removes a dead Studio's lock in `up`).
    #[cfg(not(windows))]
    pub fn clear_stale_locks(&self) -> Vec<Value> {
        vec![]
    }

    /// Stops every held Studio (serve is stopping and can't answer a plugin any more: kill), each as
    /// [`Studios::stop_these`] does. None starts from then on.
    pub fn stop_all(&self) {
        let mut inner = self.inner();
        inner.stopping = true;
        self.end_queue(&mut inner);
        // On a Mac each kill may wait some seconds (`gate_mac::sign_in`): all at once.
        #[cfg(target_os = "macos")]
        std::thread::scope(|s| {
            for h in inner.held.values() {
                let job = &h.job;
                s.spawn(move || job.kill());
            }
        });
        let ids = inner.held.keys().map(|id| (id.clone(), None)).collect();
        drop(inner);
        self.stop_these(ids);
    }

    /// The budget now: `{studios, testStudios, maxStudios, freeRamMb, ...the limits}`.
    pub fn budget(&self) -> Value {
        let inner = self.inner();
        budget_with_tests(&self.cfg, &inner, (self.cfg.free_ram)().ok())
    }

    /// What to tell of the Studio held for `id` while it can be heard: started with `--sound`, or
    /// not muted. None: muted, or none held.
    pub fn audible(&self, id: &str) -> Option<String> {
        self.inner().held.get(id).and_then(|h| loud(id, &h.sound))
    }

    /// Every registered copy with its live state.
    pub fn list(&self) -> Reply {
        let reg = match self.copies.load() {
            Ok(r) => r,
            Err(e) => return err(500, e),
        };
        let mut inner = self.inner();
        self.reap(&mut inner);
        let copies: Vec<Value> = reg
            .copies
            .iter()
            .map(|c| {
                let h = inner.held.get(&c.id);
                let mut v = live_json(c, h, inner.last_kill.get(&c.id));
                v["signIn"] = json!(h.and_then(|h| self.sign_in_word(h)));
                v["stale"] = json!(h.is_none() && is_stale(c, inner.live_tests.contains(&c.id)));
                v
            })
            .collect();
        let budget = budget_with_tests(&self.cfg, &inner, (self.cfg.free_ram)().ok());
        let mut v = json!({"copies": copies, "budget": budget, "serve": true, "queue": inner.queue.json()});
        v["audible"] = inner.held.iter().filter_map(|(id, h)| loud(id, &h.sound).map(|w| json!({"id": id, "sound": h.sound.as_str(), "message": w}))).collect();
        if !inner.orphans.is_empty() {
            v["orphans"] = json!(inner.orphans);
        }
        if let Some(w) = &inner.last_watchdog {
            v["lastWatchdog"] = w.clone();
        }
        if let Some(s) = &inner.signed_out {
            let next = self.cfg.sign_in_probe.saturating_sub(s.tried.elapsed()).as_secs();
            v["signedOut"] = json!({"message": self.signed_out_words(s), "since": s.at, "copy": s.copy, "nextTrySecs": next});
        }
        let guard = inner.guard.status();
        if !guard.is_null() {
            v["settingsGuard"] = guard;
        }
        (200, v)
    }

    /// `POST /gate/activity/touch` (`gate touch`, the opt-in Claude Code hook): a Studio MCP call
    /// counts as use of the copy it went to. The copy is found by, in order, `copy`, `studioId`
    /// (learned from earlier `learn` pairs; one known not to be a copy touches nothing), a `names`
    /// entry `gate-<id>.rbxl`, then `cwd` (the held copy whose registered worktree holds it,
    /// longest first). `{touched: [ids], via: copy|studioId|name|cwd|none}`.
    pub fn touch_request(&self, v: &Value) -> Reply {
        let by = Requester::of(v);
        let label = by.as_ref().map(Requester::label);
        let studio_id = v["studioId"].as_str().filter(|s| !s.is_empty());
        let names: Vec<String> = v["names"].as_array().into_iter().flatten().filter_map(Value::as_str).filter_map(crate::copies::copy_of_name).take(8).collect();
        {
            let mut inner = self.inner();
            for l in v["learn"].as_array().into_iter().flatten().take(64) {
                let (Some(sid), Some(name)) = (l["studioId"].as_str().filter(|s| !s.is_empty()), l["name"].as_str()) else { continue };
                let copy = crate::copies::copy_of_name(name).unwrap_or_default();
                inner.studio_ids.insert(sid.chars().take(200).collect(), copy);
            }
            if inner.studio_ids.len() > 1024 {
                inner.studio_ids.clear(); // ids of Studios long gone: `cwd` covers until learned again
            }
        }
        let (ids, via): (Vec<String>, &str) = if let Some(c) = v["copy"].as_str().filter(|c| !c.is_empty()) {
            (vec![c.to_string()], "copy")
        } else if let Some(known) = studio_id.and_then(|sid| self.inner().studio_ids.get(sid).cloned()) {
            (if known.is_empty() { vec![] } else { vec![known] }, "studioId")
        } else if !names.is_empty() {
            if let (Some(sid), [one]) = (studio_id, names.as_slice()) {
                self.inner().studio_ids.insert(sid.to_string(), one.clone());
            }
            (names, "name")
        } else if let Some(cwd) = v["cwd"].as_str().filter(|c| !c.is_empty()).map(PathBuf::from).or_else(|| by.as_ref().and_then(|b| b.cwd.clone())) {
            let held: Vec<String> = self.inner().held.iter().filter(|(_, h)| !h.test).map(|(id, _)| id.clone()).collect();
            // the registry is read outside the Studios lock
            let reg = self.copies.load().map(|r| r.copies).unwrap_or_default();
            let trees: Vec<(&str, &Path)> = reg.iter().filter(|c| held.contains(&c.id)).filter_map(|c| Some((c.id.as_str(), c.worktree.as_deref()?))).collect();
            match crate::requester::by_cwd(&cwd, trees) {
                Some(id) => (vec![id], "cwd"),
                None => (vec![], "none"),
            }
        } else {
            (vec![], "none")
        };
        let touched: Vec<String> = ids.into_iter().filter(|id| self.touch_by(id, "mcp", label.clone())).collect();
        (200, json!({"touched": touched, "via": via}))
    }

    /// One reclaim round (design shared-studios.md part 4), after a watchdog pass: when the first
    /// waiter the queue doesn't admit has waited a pass for a slot or memory, the copies idle
    /// longest that are safe to stop and make it fit are stopped, sign-in safe, on a thread of
    /// their own (the returned handle). `gate` drops copies with gate work in flight and marks the
    /// rest closed to jobs until the round ends (serve's [`ReclaimGate`]; tests without a Gate pass
    /// [`NoGate`]). One round at a time; the next only after a pass measured RAM after it.
    pub fn reclaim_round(self: &Arc<Self>, gate: Arc<dyn ReclaimGate>) -> Option<std::thread::JoinHandle<()>> {
        let want = {
            let mut inner = self.inner();
            self.reclaim_wanted(&mut inner)?
        };
        let cfg = self.cfg.reclaim;
        let order: Vec<String> = {
            let mut c: Vec<&runner::Idle> = want.idle.iter().filter(|i| runner::reclaimable(&cfg, i)).collect();
            c.sort_by_key(|i| (std::cmp::Reverse(if i.playing { i.worked_ms } else { i.idle_ms }), i.seq));
            c.into_iter().map(|i| i.id.clone()).collect()
        };
        // Studio's job holds its crash handler too, so `may_sign_in` holds for every up copy and
        // `signs_in` needs the logs looked at lately: looked for here, outside the lock, before
        // the mark (`mark_reclaim` refuses on `Unknown`)
        self.find_logs(|id, _| order.iter().any(|o| o == id));
        let mut pick = |left: &[String]| -> Vec<String> {
            let rest: Vec<runner::Idle> = want.idle.iter().filter(|i| left.contains(&i.id)).cloned().collect();
            runner::reclaim(&cfg, &self.cfg.budget, want.copy_studios, &want.room, want.need, want.waiting_for, &rest)
        };
        let claimed = gate.claim(&order, &mut pick);
        // the claim may have waited on the Gate lock: a look that has aged is taken again for
        // the claimed (`signs_in` trusts one for `LOOK_HOLDS`)
        self.find_logs(|id, h| claimed.iter().any(|c| c == id) && h.looked.is_none_or(|t| t.elapsed() >= LOOK_HOLDS / 2));
        if claimed.is_empty() {
            let r = &want.room;
            let text = format!(
                "reclaim wouldn't make room for {} ({} {}, waiting {} s for {}): {} MB free, {} MB held for growth, a Studio takes {} MB and {} MB stay free; {} idle copies may be stopped",
                want.label, want.need.as_str(), want.id, want.waited.as_secs(), want.waiting_for, r.free_mb, r.reserve_mb, r.per_studio_mb, r.keep_free_mb, order.len()
            );
            let fields = json!({"id": want.id, "waitingFor": want.waiting_for, "freeRamMb": r.free_mb, "perStudioMb": r.per_studio_mb, "candidates": order});
            self.events.record("info", "noRoom", text, fields, Some(want.id.clone()));
            return None;
        }
        let mut mark = ReclaimMark { gate: gate.clone(), ids: claimed.clone(), stopped: vec![] };
        // world edits not pulled to disk: the claimed copies' plugins read the declared units and
        // terrain (jobs into them are refused meanwhile, so nothing gate does changes them); one
        // that holds unpulled edits, or can't say, is kept, and `claim` passes it over next time
        // (side by side: the waiter waits for the slowest copy, not for their sum)
        let wait = self.cfg.reclaim_check_wait;
        let kept: Vec<(String, String)> = std::thread::scope(|s| {
            let checks: Vec<_> = claimed.iter().map(|id| (id, s.spawn(|| gate.world_check(id, wait)))).collect();
            checks
                .into_iter()
                .filter_map(|(id, h)| {
                    let verdict = h.join().unwrap_or_else(|_| WorldCheck::Unknown("its world check panicked".into()));
                    verdict.why().map(|w| (id.clone(), w))
                })
                .collect()
        });
        if !kept.is_empty() {
            for (id, why) in &kept {
                let text = format!("reclaim for {} ({} {}) left {} running: {why}", want.label, want.need.as_str(), want.id, noun(id));
                let fields = json!({"id": want.id, "victim": id, "why": why});
                self.events.record("info", "reclaimSkipped", text, fields, Some(format!("reclaimSkipped {id} {why}")));
            }
            return None; // `mark` comes off as it drops
        }
        // the check took its time (a settled serialization per unit): `signs_in` trusts a look
        // for `LOOK_HOLDS` only, so a claimed copy's look that has aged is taken again
        self.find_logs(|id, h| claimed.iter().any(|c| c == id) && h.looked.is_none_or(|t| t.elapsed() >= LOOK_HOLDS / 2));
        let victims = {
            let mut inner = self.inner();
            self.mark_reclaim(&mut inner, &want, &claimed)
        };
        let victims = match victims {
            Ok(v) => v,
            Err(why) => {
                // said once a minute per waiter: a copy may stay unsure for many rounds
                let text = format!("reclaim for {} ({} {}) stopped nothing: {why}", want.label, want.need.as_str(), want.id);
                self.events.record("info", "reclaimSkipped", text, json!({"id": want.id, "candidates": claimed, "why": why}), Some(format!("reclaimSkipped {}", want.id)));
                return None; // `mark` comes off as it drops
            }
        };
        let st = self.clone();
        Some(std::thread::spawn(move || {
            // Declared before any Studios guard of this thread, so they drop after it: the round
            // ends (and the waiter's mark comes off, victims not stopped are open again) however
            // this thread ends, a panic included; then the Gate marks come off (`mark`, the Gate
            // lock: never while a Studios guard is alive).
            let _end = RoundEnd { st: st.clone(), waiter: want.id.clone(), victims: victims.iter().map(|(id, seq, _)| (id.clone(), *seq)).collect() };
            let asked = Instant::now();
            let left: Vec<(String, u64, Option<String>)> = victims.iter().map(|(id, seq, why)| (id.clone(), *seq, Some(why.clone()))).collect();
            let (stopped, signing) = st.stop_marked_as(left, asked, AtCap::Leave);
            mark.stopped = stopped.keys().cloned().collect();
            drop(mark);
            let mut inner = st.inner();
            for (id, _, why) in &victims {
                if signing.contains(id) {
                    let text = format!("reclaim for {} left {} running: its Studio was still signing in when the wait for it ran out ({} s); a later round may take it", want.label, noun(id), st.cfg.sign_in_cap.as_secs_f64());
                    let fields = st.log_fields(&inner, &want.id, want.by.as_ref(), json!({"victim": id, "why": "still signing in"}));
                    st.events.record("warn", "reclaimSkipped", text, fields, None);
                    if let Some(e) = inner.queue.get_mut(&want.id) {
                        e.reclaims.retain(|r| r != id);
                    }
                    continue;
                }
                let idle = why.split("idle ").nth(1).map(|t| t.split(" s").next().unwrap_or("?")).unwrap_or("?");
                let text = format!("reclaimed {} (idle {idle} s) for {} waiting {} s for {}", noun(id), want.label, want.waited.as_secs(), want.waiting_for);
                let fields = st.log_fields(&inner, &want.id, want.by.as_ref(), json!({"victim": id, "waitingFor": want.waiting_for, "why": why, "stopped": stopped.contains_key(id)}));
                st.events.record("warn", "reclaim", text, fields, None);
            }
        }))
    }

    /// Under the Studios lock: what a reclaim round needs to know, when one is due (see
    /// [`Studios::reclaim_round`]).
    fn reclaim_wanted(&self, inner: &mut Inner) -> Option<Want> {
        if self.cfg.reclaim.linger_ms == 0 || inner.stopping {
            return None;
        }
        match &inner.round {
            Some(r) if !r.ended || r.passes_after < 1 => return None,
            Some(_) => inner.round = None,
            None => {}
        }
        if inner.queue.entries.is_empty() {
            return None;
        }
        self.reap(inner);
        // a Studio being stopped (a `gate studio down`, a refresh) gives its slot and RAM back
        // in a moment: nobody's idle copy is stopped for a slot about to free
        if inner.held.values().any(|h| h.stopping) {
            return None;
        }
        let free = (self.cfg.free_ram)().ok()?;
        let room = runner::room(&self.cfg.budget, free, &measure(&inner.held));
        let studios = copy_studios(&inner.held);
        // a waiter whose CLI went away holds no place for this (its entry lapses at `queue_keep`)
        let live: Vec<usize> = inner.queue.entries.iter().enumerate().filter(|(_, e)| !detached(e)).map(|(i, _)| i).collect();
        let needs: Vec<Need> = live.iter().map(|&i| inner.queue.entries[i].need).collect();
        let verdicts = runner::admit_queue(&self.cfg.budget, studios, &room, &needs);
        let at = verdicts.iter().position(|v| *v != runner::QueueVerdict::Admit)?;
        let runner::QueueVerdict::Wait { waiting_for } = verdicts[at] else { return None };
        let e = &inner.queue.entries[live[at]];
        // waited a whole pass: one that joined just before this pass's tick hasn't (two ticks,
        // or a watchdog interval since it joined)
        if !matches!(waiting_for, "slot" | "memory") || (e.passes < 2 && e.since.elapsed() < self.cfg.watchdog_every) {
            return None;
        }
        let idle = inner.held.iter().filter_map(|(id, h)| self.idle_of(id, h, room.per_studio_mb)).collect();
        Some(Want {
            id: e.id.clone(),
            need: e.need,
            by: e.by.clone(),
            label: e.label(),
            waiting_for,
            waited: e.since.elapsed(),
            idle,
            copy_studios: studios,
            room,
        })
    }

    /// A held copy Studio as reclaim judges it: None for test places and Studios that boot or
    /// are being stopped.
    fn idle_of(&self, id: &str, h: &Held, per_studio_mb: u64) -> Option<runner::Idle> {
        if h.test || h.stopping || !matches!(h.state, CopyState::Up | CopyState::Stuck) {
            return None;
        }
        let m = Measured::of(h.job.pid(), &h.job.memory().unwrap_or_default(), false);
        Some(runner::Idle {
            id: id.to_string(),
            seq: h.seq,
            idle_ms: h.active.elapsed().as_millis() as u64,
            worked_ms: h.worked.elapsed().as_millis() as u64,
            playing: h.play_seen.is_some_and(|t| t.elapsed() < PLAYING_FRESH),
            test_processes: h.test_processes,
            world_ms: h.world_seen.map(|t| t.elapsed().as_millis() as u64),
            job_mb: m.job_mb,
            reserve_mb: per_studio_mb.saturating_sub(m.job_mb),
        })
    }

    /// Under the Studios lock, in one hold: checks each claimed copy again with the clocks as
    /// they are now (an MCP touch or edit may have come in), that it is the same Studio, and that
    /// it doesn't sign in; only when all pass are they marked `stopping` (the round's stops) and
    /// noted on the waiter. `(id, seq, why)` per victim, or none.
    fn mark_reclaim(&self, inner: &mut Inner, want: &Want, ids: &[String]) -> Result<Vec<(String, u64, String)>, String> {
        if inner.stopping {
            return Err("gate serve is stopping or handing over".into());
        }
        let per = want.room.per_studio_mb;
        let mut out = vec![];
        for id in ids {
            let Some(h) = inner.held.get(id) else { return Err(format!("{} has no Studio any more", noun(id))) };
            let seq = want.idle.iter().find(|i| i.id == *id).map(|i| i.seq);
            if seq != Some(h.seq) {
                return Err(format!("{} has another Studio now", noun(id)));
            }
            let now = self.idle_of(id, h, per);
            if !now.as_ref().is_some_and(|i| runner::reclaimable(&self.cfg.reclaim, i)) {
                return Err(format!("{} is in use again", noun(id)));
            }
            match self.signs_in(h) {
                Signs::No => {}
                Signs::Yes => return Err(format!("{}'s Studio is signing in; a later round may take it", noun(id))),
                Signs::Unknown => return Err(format!("gate couldn't tell whether {}'s Studio is signing in (its logs weren't read in time); a later round tries again", noun(id))),
            }
            let idle = now.map_or(0, |i| if i.playing { i.worked_ms } else { i.idle_ms }) / 1000;
            let since = h.activity.unwrap_or("its start");
            let why = format!(
                "reclaimed for {} (waiting {} s for {}): idle {idle} s since {since}. The file is kept: gate studio up {id} --wait starts it again, and the first push puts the worktree's branch back",
                want.label,
                want.waited.as_secs(),
                if want.waiting_for == "slot" { "a slot" } else { "memory" },
            );
            out.push((id.clone(), h.seq, why));
        }
        for (id, ..) in &out {
            if let Some(h) = inner.held.get_mut(id) {
                h.stopping = true;
            }
        }
        if let Some(e) = inner.queue.get_mut(&want.id) {
            e.reclaims.extend(out.iter().map(|(id, ..)| id.clone()));
            e.reclaiming = out.first().map(|(id, ..)| id.clone());
        }
        inner.round = Some(Round { ended: false, passes_after: 0 });
        Ok(out)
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
                Ok(id) => {
                    let v: Value = serde_json::from_slice(body).unwrap_or_default();
                    let by = Requester::of(&v);
                    if v["wait"] == true {
                        let hold = v["holdMs"].as_u64().map(Duration::from_millis);
                        self.up_wait_for(&id, v["sound"] == true, v["force"] == true, by, hold)
                    } else {
                        self.up_as(&id, v["sound"] == true, v["force"] == true, by.as_ref())
                    }
                }
                Err(e) => e,
            },
            ("POST", "/gate/activity/touch") => match serde_json::from_slice::<Value>(body) {
                Ok(v) => self.touch_request(&v),
                Err(e) => err(400, format!("bad request: {e}")),
            },
            ("POST", "/gate/studio/down") => match id() {
                Ok(id) => self.down(&id),
                Err(e) => e,
            },
            ("POST", "/gate/copy/refresh") => {
                let v: Value = match serde_json::from_slice(body) {
                    Ok(v) => v,
                    Err(e) => return Some(err(400, format!("bad request: {e}"))),
                };
                match (v["id"].as_str(), v["sha256"].as_str()) {
                    (Some(id), Some(sha)) => self.refresh_saved(id, sha, v["version"].as_u64(), v["saved"].as_str().map(String::from)),
                    _ => err(400, "the request names no copy id or base sha256"),
                }
            }
            // The plugin in a copy's Play server DataModel: the copy is playing.
            ("POST", "/gate/activity") => match id() {
                Ok(id) => {
                    let held = self.playing(&id, PLAY_FROM_TEST_SERVER);
                    // Studio is alive and running a test: if the edit DataModel's plugin goes
                    // quiet during Play, the copy still isn't `stuck`.
                    self.heartbeat(&id);
                    (200, json!({"id": id, "held": held}))
                }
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

/// Serve's mute thread (Windows): every 250 ms while a muted copy boots, else on the watchdog
/// tick, one [`Studios::mute_pass`] on Windows' own sessions, through one COM apartment on this
/// thread. Runs only when serve has its own Studio folder (`Config.studio_root`).
#[cfg(windows)]
pub fn mute_loop(st: &Studios, stop: &std::sync::atomic::AtomicBool) {
    use std::sync::atomic::Ordering;
    let mut mixer: Option<Result<crate::mute::WinMixer, String>> = None;
    let mut last: Option<Instant> = None;
    while !stop.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(250));
        let full = last.is_none_or(|t| t.elapsed() >= st.cfg.watchdog_every);
        let (any, booting) = st.mute_wanted();
        if full {
            last = Some(Instant::now());
        }
        if !any || !(full || booting) {
            continue;
        }
        if !matches!(mixer, Some(Ok(_))) {
            mixer = Some(crate::mute::WinMixer::new());
        }
        let m: Result<&mut dyn Mixer, String> = match mixer.as_mut() {
            Some(Ok(m)) => Ok(m),
            Some(Err(e)) => Err(e.clone()),
            None => Err("no mixer".into()),
        };
        st.mute_pass(m, !full);
    }
}

/// The supervisor's routes (`GET /gate/copies`, `POST /gate/studio/up|down`,
/// `POST /gate/copy/refresh`, and the plugin's `POST /gate/activity`).
pub fn is_route(method: &str, path: &str) -> bool {
    matches!(
        (method, path),
        ("GET", "/gate/copies")
            | ("POST", "/gate/studio/up")
            | ("POST", "/gate/studio/down")
            | ("POST", "/gate/copy/refresh")
            | ("POST", "/gate/activity")
            | ("POST", "/gate/activity/touch")
    )
}

fn names_file_under(o: &Orphan, root: &Path) -> bool {
    let norm = |s: &str| s.replace('/', "\\").to_ascii_lowercase();
    let root = norm(&root.to_string_lossy());
    let root = root.trim_start_matches(r"\\?\");
    let line = norm(&o.command_line);
    let file = norm(&o.file);
    line.contains(&format!("{root}\\")) && line.contains(&file)
}

/// `studios`: copy Studios, the ones `maxStudios` limits; `testStudios`: `gate test` Studios
/// running now (RAM only, no slot).
/// `ramAlarm`: RAM below the watchdog floor with nothing more gate may stop (`{level, since,
/// freeRamMb, message}`), null when clear.
/// `queued`: places in the queue; `reclaimLingerSecs`, `reclaimPlayIdleSecs`,
/// `reclaimWorldQuietSecs`: when an idle copy may be reclaimed (linger 0: off).
fn budget_with_tests(cfg: &Config, inner: &Inner, free: Option<u64>) -> Value {
    let (b, held) = (&cfg.budget, &inner.held);
    let studios = copy_studios(held);
    let mut v = budget_json(b, studios, held.len() - studios, free.map(|f| runner::room(b, f, &measure(held))));
    v["ramAlarm"] = inner.ram_alarm.as_ref().map(RamAlarm::json).unwrap_or(Value::Null);
    v["queued"] = json!(inner.queue.entries.len());
    v["reclaimLingerSecs"] = json!(cfg.reclaim.linger_ms / 1000);
    v["reclaimPlayIdleSecs"] = json!(cfg.reclaim.play_idle_ms / 1000);
    v["reclaimWorldQuietSecs"] = json!(cfg.reclaim.world_quiet_ms / 1000);
    v
}

/// The budget as `gate copy list` / `gate status` show it: the limits, and with free RAM known
/// (`room`) what memory allows now: `perStudioMb` (the size one more Studio is expected to take,
/// `measuredMb` the biggest running one), `reserveMb` (what held Studios will still grow into),
/// `fits` (more copy Studios that may start now: slots and RAM) and `fitsTests` (RAM only).
pub fn budget_json(b: &Budget, studios: usize, test_studios: usize, room: Option<Room>) -> Value {
    json!({
        "studios": studios, "testStudios": test_studios, "maxStudios": b.max_studios,
        "freeRamMb": room.map(|r| r.free_mb),
        "perStudioMb": room.map(|r| r.per_studio_mb), "measuredMb": room.and_then(|r| r.measured_mb),
        "reserveMb": room.map(|r| r.reserve_mb),
        "fits": room.map(|r| r.fit_copies(b, studios)), "fitsTests": room.map(|r| r.fit_ram),
        "minFreeAfterLaunchMb": b.min_free_after_launch_mb, "launchEstimateMb": b.launch_estimate_mb,
        "processMemoryCapMb": b.process_memory_cap_mb, "watchdogFloorMb": b.watchdog_floor_mb,
        "hardFloorMb": b.hard_floor_mb, "idleAfterSecs": b.idle_after_secs,
        // What a copy's job gets: a hard cap wins, so the weight reads null then.
        "cpuCapPercent": match runner::cpu_limit(b) { Some(runner::CpuLimit::Cap(p)) => json!(p), _ => Value::Null },
        "cpuWeight": match runner::cpu_limit(b) { Some(runner::CpuLimit::Weight(w)) => json!(w), _ => Value::Null },
    })
}

/// Puts the budget's CPU limit ([`runner::cpu_limit`]) on a copy's running job, replacing what
/// it held; with none in the budget, turns rate control off. A failure is only logged.
fn limit_cpu(job: &StudioJob, b: &Budget, id: &str) {
    if let Err(e) = job.set_cpu_limit(runner::cpu_limit(b)) {
        eprintln!("gate: copy {id}: {e}");
    }
}

/// Whether a copy serve holds no Studio for is left over, for `gate copy prune`: its worktree
/// is gone (`orphan`), or it is a `gate test` place whose run has ended (`live_test` false;
/// without a serve no run is live).
pub fn is_stale(c: &CopyEntry, live_test: bool) -> bool {
    resting_state(c) == CopyState::Orphan || (crate::testrun::is_test(c) && !live_test)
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
        CopyState::Booting => Some(h.slow_note.clone().unwrap_or_else(|| BOOTING_NOTE.into())),
        CopyState::Stuck => Some(format!(
            "stuck: Studio runs but its Gate plugin hasn't reported for {} s (a dialog {HIDDEN}, or a script hanging Studio?). gate studio down, then up, restarts it",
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
            v["playing"] = json!(h.play_seen.is_some_and(|t| t.elapsed() < PLAYING_FRESH));
            v["lastActivity"] = json!(h.activity);
            v["testProcesses"] = json!(h.test_processes);
            v["cpuCapPercent"] = json!(h.job.cpu_cap_percent().ok().flatten());
            v["cpuWeight"] = json!(h.job.cpu_weight().ok().flatten());
            v["cpuSecs"] = json!(h.job.cpu_time().ok().map(|d| (d.as_secs_f64() * 10.0).round() / 10.0));
            v["upSecs"] = json!(h.started.elapsed().as_secs());
            v["bootMs"] = json!(h.boot_ms);
            v["secondsSinceSeen"] = json!(h.seen.map(|t| t.elapsed().as_secs()));
            v["firstPush"] = h.first_push.clone().unwrap_or(Value::Null);
            v["note"] = json!(state_note(h));
            v["adopted"] = json!(h.adopted);
            v["sound"] = json!(h.sound.as_str());
            v["soundNote"] = json!(h.sound.note());
            if cfg!(target_os = "macos") {
                let (starting, later) = runner::shown(&h.job);
                v["shown"] = json!(starting + later);
                v["shownStarting"] = json!(starting);
            }
        }
        None => {
            v["state"] = json!(resting_state(c).as_str());
            v["pid"] = Value::Null;
            v["ramMb"] = Value::Null;
            v["idleSecs"] = Value::Null;
            v["playing"] = json!(false);
            v["lastActivity"] = Value::Null;
            v["testProcesses"] = Value::Null;
            v["cpuCapPercent"] = Value::Null;
            v["cpuWeight"] = Value::Null;
            v["cpuSecs"] = Value::Null;
            v["bootMs"] = Value::Null;
            v["firstPush"] = Value::Null;
            v["sound"] = Value::Null;
            v["soundNote"] = Value::Null;
        }
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `gate copy refresh` on a copy whose Studio couldn't start again (serve stopping for a
    /// handover, Studios that won't stay hidden, or Studio signed out): refused before anything is stopped or
    /// written, so the copy keeps its running Studio and its old file. Uses the fake Studio the
    /// examples build, on a private desktop; never Studio.
    #[cfg(windows)]
    #[test]
    fn a_refresh_that_couldnt_restart_the_studio_changes_nothing() {
        let fake = crate::stand_in::stand_in("gate-fake-studio");
        let home = std::env::temp_dir().join(format!("gate-refresh-cant-start-{}", std::process::id())).join(".gate");
        let copies = Copies::new(&home);
        let save = |name: &str| {
            use rbx_dom_weak::{InstanceBuilder, WeakDom};
            let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
            let root = dom.root_ref();
            let ws = dom.insert(root, InstanceBuilder::new("Workspace").with_name("Workspace"));
            dom.insert(ws, InstanceBuilder::new("Part").with_name(name));
            dom.insert(root, InstanceBuilder::new("ServerStorage").with_name("ServerStorage"));
            let mut out = vec![];
            rbx_binary::to_writer(&mut out, &dom, dom.root().children()).unwrap();
            out
        };
        let cache = |bytes: Vec<u8>, version: u64| {
            let write = move |_: Option<u64>, tmp: &Path| {
                std::fs::write(tmp, &bytes).unwrap();
                Ok(Some(version))
            };
            copies.ensure_base(1, None, &|| Some(version), &write).unwrap()
        };
        let older = cache(save("Save7"), 7);
        let req = crate::copies::NewCopy { id: Some("c".into()), default_id: "c".into(), place: 1, worktree: None, commit: None, project: None, made_by: None };
        let entry = copies.create(&req, &older).unwrap();
        let newer = cache(save("Save8"), 8);
        let before = std::fs::read(&entry.file).unwrap();
        let mut cfg = Config::new(Budget::default(), Arc::new(|| Ok(64 * 1024)));
        cfg.exe = Some(fake);
        cfg.desktop = "gate-studios-unit-test".into();
        cfg.log_dir = Some(home.join("logs"));
        cfg.sign_in_probe = Duration::ZERO; // due, but never on a Studio that works
        let st = Studios::new(Copies::new(&home), cfg);
        let (code, v) = st.up("c");
        assert_eq!(code, 200, "{v}");
        let pid = v["pid"].as_u64().unwrap() as u32;
        let alive = || st.inner().held.get("c").is_some_and(|h| h.job.pid() == pid && h.job.is_alive());
        let unchanged = |why: &str| {
            assert!(alive(), "{why}: the Studio was stopped");
            assert_eq!(std::fs::read(&entry.file).unwrap(), before, "{why}: the file was written");
            assert_eq!(copies.get("c").unwrap().unwrap().base, older.sha256, "{why}: the registry moved");
        };
        st.inner().show_kills = MAX_SHOW_KILLS;
        let (code, v) = st.refresh("c", &newer.sha256, Some(8));
        assert_eq!(code, 409, "{v}");
        assert!(v["error"].as_str().unwrap().contains("can't keep Studio hidden") && v["error"].as_str().unwrap().contains("Nothing was changed"), "{v}");
        unchanged("can't hide");
        st.inner().show_kills = 0;
        st.inner().stopping = true;
        let (code, v) = st.refresh("c", &newer.sha256, Some(8));
        assert_eq!((code, &v["retry"], &v["waitingFor"]), (409, &json!(true), &json!("serve")), "{v}");
        unchanged("stopping");
        st.inner().stopping = false;
        st.inner().signed_out = Some(SignedOut { since: SystemTime::now(), at: String::new(), copy: "x".into(), tried: Instant::now(), watch: Default::default() });
        let (code, v) = st.refresh("c", &newer.sha256, Some(8));
        assert_eq!((code, &v["signedOut"]), (409, &json!(true)), "{v}");
        assert!(v["error"].as_str().unwrap().starts_with(SIGNED_OUT) && v["error"].as_str().unwrap().contains("Nothing was changed"), "{v}");
        unchanged("signed out");
        st.inner().signed_out = None;
        // with all cleared the refresh goes through
        let (code, v) = st.refresh_saved("c", &newer.sha256, Some(8), Some("2026-12-01T00:00:00Z".into()));
        assert_eq!((code, v["restarted"].as_bool()), (200, Some(true)), "{v}");
        let saved = copies.get("c").unwrap().unwrap().base_saved.unwrap();
        assert_eq!((saved.base, saved.at.as_str()), (newer.sha256.clone(), "2026-12-01T00:00:00Z"), "the refresh records the base's save time");
        drop(st);
        let _ = std::fs::remove_dir_all(home.parent().unwrap());
    }

    /// The `reclaim*` keys of `~/.gate/budget.json`, in seconds, become the limits (ms) and
    /// show in the copy list's `budget`; a value that isn't a whole number is refused by name.
    #[test]
    fn reclaim_settings_load_from_budget_json_and_show_in_the_budget() {
        let home = std::env::temp_dir().join(format!("gate-reclaim-cfg-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let cfg = Config::new(Budget::default(), Arc::new(|| Ok(64 * 1024)));
        assert_eq!((cfg.reclaim.linger_ms, cfg.reclaim.play_idle_ms, cfg.reclaim.world_quiet_ms), (90_000, 900_000, 600_000), "the defaults");
        std::fs::write(home.join("budget.json"), r#"{"reclaimLingerSecs": 30, "reclaimPlayIdleSecs": 120, "reclaimWorldQuietSecs": 0, "maxStudios": 2}"#).unwrap();
        let cfg = Config::load(&home).unwrap();
        assert_eq!((cfg.reclaim.linger_ms, cfg.reclaim.play_idle_ms, cfg.reclaim.world_quiet_ms), (30_000, 120_000, 0));
        assert_eq!(cfg.budget.max_studios, 2, "the budget's own keys still load");
        let turns = StartTurns { limit: Duration::from_secs(30), settle: Duration::from_secs(5) };
        assert_eq!(cfg.start_turns, (cfg!(windows) && cfg.exe.is_none()).then_some(turns), "real Studios start one after another");
        let mut cfg = cfg;
        cfg.free_ram = Arc::new(|| Ok(64 * 1024));
        let st = Studios::new(Copies::new(&home), cfg);
        let (_, list) = st.list();
        let b = &list["budget"];
        assert_eq!((b["reclaimLingerSecs"].as_u64(), b["reclaimPlayIdleSecs"].as_u64(), b["reclaimWorldQuietSecs"].as_u64(), b["queued"].as_u64()), (Some(30), Some(120), Some(0), Some(0)), "{list}");
        assert_eq!(list["queue"], json!([]), "{list}");
        drop(st);
        std::fs::write(home.join("budget.json"), r#"{"reclaimLingerSecs": "soon"}"#).unwrap();
        let e = Config::load(&home).err().unwrap();
        assert!(e.contains("reclaimLingerSecs must be a whole number"), "{e}");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// `POST /gate/activity/touch` finds the copy by its id, then a learned Studio MCP id (one
    /// learned as not a copy's touches nothing), then a `gate-<id>.rbxl` name, then the
    /// worktree the call came from. Uses the fake Studio on a private desktop; never Studio.
    #[cfg(windows)]
    #[test]
    fn touch_resolves_a_copy_by_id_studio_id_name_then_cwd() {
        let fake = crate::stand_in::stand_in("gate-fake-studio");
        let root = std::env::temp_dir().join(format!("gate-touch-resolve-{}", std::process::id()));
        let home = root.join(".gate");
        let copies = Copies::new(&home);
        let (wa, wb) = (root.join("wt").join("a"), root.join("wt").join("ab"));
        for (id, wt) in [("a", &wa), ("b", &wb)] {
            let file = copies.file(id);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(&file, b"").unwrap();
            let e: CopyEntry = serde_json::from_value(json!({"id": id, "file": file, "sourcePlace": 1, "version": 7, "base": "00", "worktree": wt, "commit": null, "created": "2026-12-03T00:00:00Z"})).unwrap();
            copies.update(move |reg| {
                reg.copies.push(e);
                Ok(())
            })
            .unwrap();
        }
        let mut cfg = Config::new(Budget { min_free_after_launch_mb: 0, ..Budget::default() }, Arc::new(|| Ok(64 * 1024)));
        cfg.exe = Some(fake);
        cfg.desktop = "gate-studios-unit-test".into();
        cfg.log_dir = Some(home.join("logs"));
        let st = Studios::new(Copies::new(&home), cfg);
        for id in ["a", "b"] {
            let (code, v) = st.up(id);
            assert_eq!(code, 200, "{v}");
        }
        let worked = |id: &str| st.inner().held.get(id).map(|h| h.worked).unwrap();
        let touch = |v: Value| {
            let (code, r) = st.touch_request(&v);
            assert_eq!(code, 200, "{r}");
            (r["touched"].as_array().unwrap().iter().filter_map(Value::as_str).map(String::from).collect::<Vec<_>>(), r["via"].as_str().unwrap().to_string())
        };
        // the copy named
        let before = worked("b");
        assert_eq!(touch(json!({"copy": "b", "studioId": "S9", "cwd": wa})), (vec!["b".to_string()], "copy".to_string()));
        assert!(worked("b") > before, "a touch counts as work");
        assert_eq!(st.inner().held["b"].activity, Some("mcp"));
        // learned ids: a copy's, and one that isn't a copy's (no fallback to the names or cwd)
        let learn = json!([{"studioId": "S1", "name": "gate-a.rbxl"}, {"studioId": "S2", "name": "MyPlace"}]);
        assert_eq!(touch(json!({"learn": learn, "studioId": "S1", "cwd": wb})), (vec!["a".to_string()], "studioId".to_string()));
        assert_eq!(touch(json!({"studioId": "S2", "names": ["gate-b.rbxl"], "cwd": wb})), (vec![], "studioId".to_string()));
        // an unknown id: the names, and the id is learned when there is one name
        assert_eq!(touch(json!({"studioId": "S3", "names": ["open gate-b.rbxl now"]})), (vec!["b".to_string()], "name".to_string()));
        assert_eq!(st.inner().studio_ids.get("S3").map(String::as_str), Some("b"));
        // then the worktree, longest match (wt/ab is not under wt/a)
        assert_eq!(touch(json!({"cwd": wb.join("src")})), (vec!["b".to_string()], "cwd".to_string()));
        assert_eq!(touch(json!({"requester": {"cwd": wa.to_string_lossy()}})), (vec!["a".to_string()], "cwd".to_string()));
        assert_eq!(touch(json!({"cwd": root.join("elsewhere")})), (vec![], "none".to_string()));
        assert_eq!(touch(json!({})), (vec![], "none".to_string()));
        // a copy that isn't up is never touched
        assert_eq!(touch(json!({"copy": "nope"})), (vec![], "copy".to_string()));
        drop(st);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn studios_log_is_found_on_a_mac_and_the_players_is_not_taken_for_it() {
        let home = std::env::temp_dir().join(format!("gate-logs-{}", std::process::id()));
        let env = |k: &str| (k == "HOME").then(|| home.clone().into_os_string());
        let dir = default_logs(true, env).unwrap();
        assert_eq!(dir, home.join("Library").join("Logs").join("Roblox"));
        assert_eq!(default_logs(false, env), None);
        std::fs::create_dir_all(&dir).unwrap();
        let start = SystemTime::now();
        let studio = dir.join("0.749.0.7491426_20261208T205050Z_Studio_7dafe_last.log");
        std::fs::write(&studio, "one\n\nshow login dialog\n").unwrap();
        // The player, running all along, wrote later.
        let player = dir.join("0.749.0.7491426_20261207T162928Z_Player_2962f_last.log");
        std::fs::write(&player, "player\n").unwrap();
        std::fs::File::options().write(true).open(&player).unwrap().set_modified(start + Duration::from_secs(60)).unwrap();
        let got = studio_log::tail(&dir, Path::new("gate-a.rbxl"), start, 1);
        let _ = std::fs::remove_dir_all(&home);
        assert_eq!(got, Some((studio, vec!["show login dialog".to_string()])));
    }

    /// A handover file from a serve older than `--sound` reads as muted copies; one with
    /// `sound` keeps it.
    #[test]
    fn a_handover_carries_the_sound_choice_and_older_files_read_without_it() {
        let old: HandedOver = serde_json::from_value(json!({
            "id": "a", "pid": 1, "created": 2, "jobHandle": 3, "desktop": "gate-studio",
            "state": "up", "seq": 1, "bootMs": null, "firstPush": null, "upSecs": 5, "activity": null
        }))
        .unwrap();
        assert!(!old.sound);
        let mut v = serde_json::to_value(&old).unwrap();
        v["sound"] = json!(true);
        let new: HandedOver = serde_json::from_value(v).unwrap();
        assert!(new.sound);
    }

    #[test]
    fn budget_overrides() {
        let mut b = Budget::default();
        apply_budget(&mut b, &json!({"maxStudios": 1, "watchdogFloorMb": 10, "hardFloorMb": 5})).unwrap();
        assert_eq!((b.max_studios, b.watchdog_floor_mb, b.hard_floor_mb), (1, 10, 5));
        assert!(apply_budget(&mut b, &json!({"nope": 1})).unwrap_err().contains("unknown"));
        assert!(apply_budget(&mut b, &json!({"maxStudios": "x"})).unwrap_err().contains("whole number"));
        assert!(apply_budget(&mut b, &json!([1])).is_err());
    }

    #[test]
    fn budget_floors_keep_their_order() {
        let mut b = Budget::default();
        let before = b;
        // a headroom under the soft floor: every start would trip the watchdog
        let e = apply_budget(&mut b, &json!({"minFreeAfterLaunchMb": 4096})).unwrap_err();
        assert!(e.contains("minFreeAfterLaunchMb 4096 is below watchdogFloorMb") && e.contains("hardFloorMb <= watchdogFloorMb"), "{e}");
        let e = apply_budget(&mut b, &json!({"hardFloorMb": 7000})).unwrap_err();
        assert!(e.contains("hardFloorMb 7000 is above watchdogFloorMb"), "{e}");
        assert_eq!(b, before, "a refused object changes nothing");
        // equal floors, a whole new order, and the RAM check off (0/0) all go
        apply_budget(&mut b, &json!({"hardFloorMb": 6144})).unwrap();
        apply_budget(&mut b, &json!({"hardFloorMb": 1000, "watchdogFloorMb": 2000, "minFreeAfterLaunchMb": 3000})).unwrap();
        assert_eq!((b.hard_floor_mb, b.watchdog_floor_mb, b.min_free_after_launch_mb), (1000, 2000, 3000));
        apply_budget(&mut b, &json!({"minFreeAfterLaunchMb": 0, "launchEstimateMb": 0})).unwrap();
    }

    #[test]
    fn cpu_cap_budget_is_a_share_of_the_machine() {
        let mut b = Budget::default();
        assert_eq!(b.cpu_cap_percent, 0, "no hard cap unless asked for");
        assert_eq!(budget_json(&b, 0, 0, None)["cpuCapPercent"], Value::Null);
        apply_budget(&mut b, &json!({"cpuCapPercent": 25})).unwrap();
        assert_eq!(b.cpu_cap_percent, 25);
        assert_eq!(budget_json(&b, 0, 0, None)["cpuCapPercent"], 25);
        apply_budget(&mut b, &json!({"cpuCapPercent": 0})).unwrap();
        assert_eq!(runner::cpu_cap(b.cpu_cap_percent), None, "0 = no cap");
        let e = apply_budget(&mut b, &json!({"cpuCapPercent": 101})).unwrap_err();
        assert!(e.contains("1-100"), "{e}");
        assert_eq!(b.cpu_cap_percent, 0, "a refused value changes nothing");
    }

    #[test]
    fn cpu_weight_budget_is_a_share_while_busy() {
        let mut b = Budget::default();
        assert_eq!(b.cpu_weight, 1, "the lowest weight by default");
        let j = budget_json(&b, 0, 0, None);
        assert_eq!((&j["cpuWeight"], &j["cpuCapPercent"]), (&json!(1), &Value::Null), "{j}");
        apply_budget(&mut b, &json!({"cpuWeight": 9})).unwrap();
        assert_eq!(runner::cpu_limit(&b), Some(runner::CpuLimit::Weight(9)));
        let e = apply_budget(&mut b, &json!({"cpuWeight": 10})).unwrap_err();
        assert!(e.contains("1 (lowest) to 9") && e.contains("0 for none"), "{e}");
        assert_eq!(b.cpu_weight, 9, "a refused value changes nothing");
        let e = apply_budget(&mut b, &json!({"cpuWeight": 0, "cpuCapPercent": 101})).unwrap_err();
        assert!(e.contains("1-100"), "{e}");
        assert_eq!(b.cpu_weight, 9, "a refused object changes nothing");
        apply_budget(&mut b, &json!({"cpuCapPercent": 20})).unwrap();
        let j = budget_json(&b, 0, 0, None);
        assert_eq!((&j["cpuWeight"], &j["cpuCapPercent"]), (&Value::Null, &json!(20)), "a hard cap wins: {j}");
        apply_budget(&mut b, &json!({"cpuCapPercent": 0, "cpuWeight": 0})).unwrap();
        assert_eq!(runner::cpu_limit(&b), None, "both 0: no limit");
        assert!(budget_json(&b, 0, 0, None)["cpuWeight"].is_null());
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

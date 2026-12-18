//! The copy runner: starts hidden Roblox Studios for place copies and tests, and keeps them
//! inside a RAM budget (design `docs/design/place-copies.md`, section 3 and "Runner").
//!
//! - [`find_studio`]: the newest `RobloxStudioBeta.exe` under `%LOCALAPPDATA%\Roblox\Versions`.
//! - [`launch`]: one Studio on a hidden desktop (`WinSta0\gate-studio`), below-normal
//!   priority, in its own job object that kills every process in it when the [`StudioJob`] is
//!   dropped and caps each process's committed memory. Children Studio starts (the server and
//!   clients of a multiplayer test) inherit the job, the desktop and the priority.
//! - [`interactive_args`], [`edit_file_args`], [`run_script_args`]: Studio command lines.
//! - [`room`], [`admit`] and [`watchdog`]: pure budget logic (slots, measured Studio sizes, free
//!   RAM, headroom, soft and hard floors).
//! - [`sweep_orphans`]: Studios whose command line names a `gate-*.rbxl` this process doesn't
//!   hold a job for. Killing them is the caller's choice ([`kill_pid`]).
//! - [`StudioJob::hand_off`] and [`adopt`]: a serve stopping for an upgrade leaves each job's
//!   handle inside its own Studio, so the job (kill-on-close and all) outlives the serve; the
//!   next serve takes the handle back out ([`Handoff`], design "Serve without restarts").
//!
//! On macOS `runner/mac.rs` does the same with a holder process per Studio (design
//! `docs/design/mac-studios.md`; real Studios are still refused there). On any other system the
//! functions exist and return [`NEEDS_WINDOWS`]; the pure logic works everywhere.

use serde::{Deserialize, Serialize};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

/// Studio's executable name inside each `Versions\version-*` folder.
pub const STUDIO_EXE: &str = "RobloxStudioBeta.exe";

/// What a running Studio's process is called: `RobloxStudioBeta.exe`, `RobloxStudio` on a Mac.
pub const STUDIO_PROCESS: &str = if cfg!(windows) { STUDIO_EXE } else { "RobloxStudio" };

/// The hidden desktop every gate Studio runs on (`WinSta0\gate-studio`).
pub const DESKTOP_NAME: &str = "gate-studio";

/// What every runner call says on a system without hidden-desktop support.
pub const NEEDS_WINDOWS: &str = "hidden copies need Windows: gate starts hidden Roblox Studios \
only on a Windows PC with Studio installed. Run this on the Windows PC.";

/// `BELOW_NORMAL_PRIORITY_CLASS`, what [`priority_class`] reports for a gate Studio.
pub const BELOW_NORMAL_PRIORITY: u32 = 0x4000;

const MB: u64 = 1024 * 1024;

// ---------------------------------------------------------------------------------------------
// Finding Studio

/// `%LOCALAPPDATA%\Roblox\Versions`, where Studio's per-user install keeps one folder per
/// version (updates add a new folder and later remove the old one).
pub fn default_versions_root() -> Result<PathBuf, String> {
    if !cfg!(windows) {
        return Err(NEEDS_WINDOWS.into());
    }
    let base = std::env::var_os("LOCALAPPDATA")
        .ok_or("LOCALAPPDATA isn't set, so gate can't find Roblox Studio. Run gate from a normal Windows user session.")?;
    Ok(PathBuf::from(base).join("Roblox").join("Versions"))
}

/// The newest `<root>\*\RobloxStudioBeta.exe`, by the exe's modified time. Call it for every
/// launch: a Studio update swaps the folder.
pub fn find_studio(versions_root: &Path) -> Result<PathBuf, String> {
    let entries = std::fs::read_dir(versions_root).map_err(|e| {
        format!(
            "no Roblox Studio found: can't read {} ({e}). Install Studio on this PC and open it once.",
            versions_root.display()
        )
    })?;
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    for entry in entries.flatten() {
        let exe = entry.path().join(STUDIO_EXE);
        let Ok(meta) = std::fs::metadata(&exe) else { continue };
        if !meta.is_file() {
            continue;
        }
        let modified = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
        // Ties (same second) go to the later path so the answer doesn't depend on read_dir order.
        let newer = match &best {
            None => true,
            Some((t, p)) => modified > *t || (modified == *t && exe > *p),
        };
        if newer {
            best = Some((modified, exe));
        }
    }
    best.map(|(_, p)| p).ok_or_else(|| {
        format!(
            "no Roblox Studio found: no {}\\*\\{STUDIO_EXE}. Install Studio on this PC and open it once.",
            versions_root.display()
        )
    })
}

/// The Studio to start: the newest installed one. Call it for every launch (see [`find_studio`]).
pub fn studio_exe() -> Result<PathBuf, String> {
    if cfg!(target_os = "macos") {
        let mut folders = vec![PathBuf::from("/Applications")];
        folders.extend(std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Applications")));
        return find_mac_studio(&folders);
    }
    find_studio(&default_versions_root()?)
}

/// The newest `RobloxStudio.app` in `folders`, by its executable's modified time; the path is
/// the executable inside the bundle.
fn find_mac_studio(folders: &[PathBuf]) -> Result<PathBuf, String> {
    folders
        .iter()
        .map(|d| d.join("RobloxStudio.app").join("Contents").join("MacOS").join("RobloxStudio"))
        .filter_map(|exe| {
            let meta = std::fs::metadata(&exe).ok().filter(|m| m.is_file())?;
            Some((meta.modified().unwrap_or(std::time::UNIX_EPOCH), exe))
        })
        .max()
        .map(|(_, exe)| exe)
        .ok_or_else(|| {
            let looked: Vec<String> = folders.iter().map(|d| d.display().to_string()).collect();
            format!("no Roblox Studio found: no RobloxStudio.app in {}. Install Studio on this Mac and open it once.", looked.join(" or "))
        })
}

// ---------------------------------------------------------------------------------------------
// Studio command lines

/// An interactive copy: the file as the only argument, which is what Windows' own `.rbxl`
/// association runs (`RobloxStudioBeta.exe "%1"`).
pub fn interactive_args(file: &Path) -> Vec<OsString> {
    vec![file.as_os_str().to_owned()]
}

/// The alternative form for an interactive copy, if S3 finds the plain form shows a start
/// page or prompt: `--task EditFile --localPlaceFile <file>`.
pub fn edit_file_args(file: &Path) -> Vec<OsString> {
    vec!["--task".into(), "EditFile".into(), "--localPlaceFile".into(), file.as_os_str().to_owned()]
}

/// A one-shot test: run `boot` in the place, write Studio's output to `log`, then quit.
pub fn run_script_args(file: &Path, boot: &Path, log: &Path) -> Vec<OsString> {
    vec![
        "--task".into(),
        "RunScript".into(),
        "--localPlaceFile".into(),
        file.as_os_str().to_owned(),
        "--runScriptFile".into(),
        boot.as_os_str().to_owned(),
        "--outputFile".into(),
        log.as_os_str().to_owned(),
        "--quitAfterExecution".into(),
    ]
}

/// The command line `CreateProcessW` gets: the exe quoted, then each argument quoted by the
/// Microsoft C runtime's rules (what `CommandLineToArgvW` and Studio's own parser undo).
pub fn command_line(exe: &Path, args: &[OsString]) -> OsString {
    let mut line = OsString::new();
    // The program name is parsed differently (up to the next quote, no escapes); paths
    // can't hold quotes, so plain quotes are always right.
    line.push("\"");
    line.push(exe.as_os_str());
    line.push("\"");
    for arg in args {
        line.push(" ");
        line.push(quote_arg(arg));
    }
    line
}

/// One argument quoted so `CommandLineToArgvW` gives it back unchanged.
pub fn quote_arg(arg: &OsStr) -> OsString {
    let s = arg.to_string_lossy();
    if !s.is_empty() && !s.contains([' ', '\t', '\n', '\x0b', '"']) {
        return arg.to_owned();
    }
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for c in s.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                // Backslashes before a quote are doubled, and the quote escaped.
                out.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                out.push('"');
                backslashes = 0;
            }
            _ => {
                out.extend(std::iter::repeat_n('\\', backslashes));
                backslashes = 0;
                out.push(c);
            }
        }
    }
    // Trailing backslashes are doubled so the closing quote stays a quote.
    out.extend(std::iter::repeat_n('\\', backslashes * 2));
    out.push('"');
    out.into()
}

// ---------------------------------------------------------------------------------------------
// Launching

/// How to start one hidden Studio (or, in tests, a stand-in).
#[derive(Debug, Clone)]
pub struct LaunchOptions {
    pub exe: PathBuf,
    pub args: Vec<OsString>,
    /// Working directory; `None` keeps gate's.
    pub cwd: Option<PathBuf>,
    /// Desktop name inside `WinSta0`, created on first use and kept for the life of the
    /// process. Never `Default` (that's the person's screen).
    pub desktop: String,
    /// Per-process committed-memory cap in MB (`JOB_OBJECT_LIMIT_PROCESS_MEMORY`). Each
    /// process in the job gets the whole cap, so a 2-player test (3 Studios) fits.
    pub process_memory_cap_mb: Option<u64>,
    /// Hard CPU cap for the whole job, in percent of the whole machine (every logical
    /// processor together), 1-100 (`JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP`). `None` = no cap.
    /// Serve leaves it off at launch (boot runs unrestricted) and sets the budget's
    /// [`cpu_limit`] once the plugin begins.
    pub cpu_cap_percent: Option<u32>,
    /// macOS: the folder of the Studio's record ([`record_dir`]); a launch without one is to be
    /// refused there, so nothing falls back to the real `~/.gate`. Windows ignores it.
    pub record_dir: Option<PathBuf>,
    /// macOS: the copy id the record names. Windows ignores it.
    pub copy: Option<String>,
    /// macOS: the place file the record names. Windows ignores it.
    pub file: Option<PathBuf>,
}

impl LaunchOptions {
    /// `exe args` on the gate desktop with the default per-process cap.
    pub fn new(exe: impl Into<PathBuf>, args: Vec<OsString>) -> Self {
        LaunchOptions {
            exe: exe.into(),
            args,
            cwd: None,
            desktop: DESKTOP_NAME.into(),
            process_memory_cap_mb: Some(Budget::default().process_memory_cap_mb),
            cpu_cap_percent: cpu_cap(Budget::default().cpu_cap_percent),
            record_dir: None,
            copy: None,
            file: None,
        }
    }
}

/// One process's memory, from `GetProcessMemoryInfo`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProcessMemory {
    pub pid: u32,
    pub working_set_bytes: u64,
    /// Committed private bytes (`PrivateUsage`): what the job's per-process cap counts.
    pub private_bytes: u64,
}

#[cfg_attr(not(windows), allow(dead_code))]
fn check_desktop_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.contains('\\') || name.eq_ignore_ascii_case("Default") || name.eq_ignore_ascii_case("Winlogon") {
        return Err(format!(
            "desktop name {name:?} isn't a private desktop: give a plain name such as {DESKTOP_NAME:?}"
        ));
    }
    Ok(())
}

/// A running Studio a serve handed over to the next one: its job handle lives on inside the
/// Studio process itself (value `job_handle` there), so closing the old serve's handles doesn't
/// close the job. [`adopt`] takes it back out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Handoff {
    pub pid: u32,
    /// The process's creation time (100 ns ticks since 1601), so a reused pid is never adopted.
    pub created: u64,
    /// The job handle's value inside the Studio process.
    pub job_handle: u64,
    pub desktop: String,
}

/// Where a gate home (`~/.gate`) keeps the records of its Mac Studios.
pub fn record_dir(home: &Path) -> PathBuf {
    home.join("studios")
}

/// [`adopt`] for a Studio whose record (macOS) is in `record_dir`. Windows has no records: the
/// job handle in `h` is all it needs.
pub fn adopt_in(h: &Handoff, _record_dir: &Path) -> Result<StudioJob, String> {
    #[cfg(target_os = "macos")]
    return mac::adopt_from(h, _record_dir);
    #[cfg(not(target_os = "macos"))]
    adopt(h)
}

/// Why gate's own supervision ended a Studio that is now dead (macOS: its memory cap, a window
/// that wouldn't stay hidden), so it doesn't read as "exited by itself". Always `None` on
/// Windows, where the job does the supervising.
pub fn ended_why(_job: &StudioJob) -> Option<String> {
    #[cfg(target_os = "macos")]
    return _job.ended_why();
    #[cfg(not(target_os = "macos"))]
    None
}

/// What to add when a Studio exited by itself with `code` (as `StudioJob::exit_code` gives it): on
/// a Mac a crash makes macOS show its own "RobloxStudio quit unexpectedly" dialog, which gate can't
/// hide, so the warning says the dialog is this hidden Studio's (design section 21). A crash is a
/// fatal signal (128 + SIGILL, SIGTRAP, SIGABRT, SIGFPE, SIGBUS, SIGSEGV); an unknown code may be
/// one. None for a plain exit, and always off a Mac.
pub fn crash_note(code: Option<u32>, mac: bool) -> Option<&'static str> {
    const CRASH: [u32; 6] = [128 + 4, 128 + 5, 128 + 6, 128 + 8, 128 + 10, 128 + 11];
    if !mac {
        return None;
    }
    match code {
        Some(c) if CRASH.contains(&c) => Some(
            "it crashed, so macOS may show a \"RobloxStudio quit unexpectedly\" dialog for it: that dialog is this hidden Studio's, not yours (Ignore closes it)",
        ),
        Some(_) => None,
        None => Some(
            "it may have crashed (macOS didn't say how it ended): if a \"RobloxStudio quit unexpectedly\" dialog shows, it is this hidden Studio's, not yours (Ignore closes it)",
        ),
    }
}

/// How often a Studio's window showed on the person's screen: while it started, and after
/// (macOS; elsewhere it can't).
pub fn shown(_job: &StudioJob) -> (u32, u32) {
    #[cfg(target_os = "macos")]
    return _job.shown();
    #[cfg(not(target_os = "macos"))]
    (0, 0)
}

/// Another Studio running under this one, which may be the person's, so gate leaves it alone
/// (macOS; elsewhere the job holds them all).
pub fn another_studio(_job: &StudioJob) -> Option<u32> {
    #[cfg(target_os = "macos")]
    return _job.another();
    #[cfg(not(target_os = "macos"))]
    None
}

/// Whether gate ended a Studio because its window wouldn't stay hidden (macOS).
pub fn ended_for_showing(_job: &StudioJob) -> bool {
    #[cfg(target_os = "macos")]
    return _job.ended_why().is_some_and(|w| Some(w) == gate_mac::wire::Why::Shown.text());
    #[cfg(not(target_os = "macos"))]
    false
}

/// Whether the system itself says memory is short now, whatever [`free_ram_mb`] says. Only
/// macOS has such a signal; elsewhere never.
#[cfg(not(target_os = "macos"))]
pub fn memory_pressure() -> bool {
    false
}

/// Tells how busy the whole computer's CPU was since it was last asked, in percent. None at the
/// first call, and where gate can't read it (only Windows says).
pub fn cpu_meter() -> impl Fn() -> Option<f64> + Send + Sync {
    let last = std::sync::Mutex::new(None::<(u64, u64)>);
    move || {
        let now = cpu_times()?;
        let (idle, all) = last.lock().unwrap_or_else(|e| e.into_inner()).replace(now)?;
        let (idle, all) = (now.0.saturating_sub(idle), now.1.saturating_sub(all));
        (all > 0).then(|| 100.0 * (all.saturating_sub(idle)) as f64 / all as f64)
    }
}

/// The computer's CPU time so far: idle, and all of it.
#[cfg(not(windows))]
fn cpu_times() -> Option<(u64, u64)> {
    None
}

/// The budget before `~/.gate/budget.json`: [`Budget::default`], or on a Mac [`Budget::for_mac`]
/// of its RAM.
pub fn default_budget() -> Budget {
    total_ram_mb().map(Budget::for_mac).unwrap_or_default()
}

/// A Mac's RAM in MB, for [`default_budget`]. `None` elsewhere.
fn total_ram_mb() -> Option<u64> {
    #[cfg(target_os = "macos")]
    return mac::total_ram_mb();
    #[cfg(not(target_os = "macos"))]
    None
}

// ---------------------------------------------------------------------------------------------
// Budget and admission (pure)

/// The RAM and slot budget for hidden Studios (copies and tests; the shared Studio isn't
/// counted). Free memory decides how many Studios start ([`room`], [`admit`]); `max_studios` is
/// only a ceiling on copy Studios. Per-Studio sizes are measured from the Studios running now,
/// with `launch_estimate_mb` as the floor. Defaults from spike S3 (Studio 0.749, Test Gate copy:
/// about 3.8 GB private bytes in edit mode and 4.5 GB in Play; a 4 GB per-process cap crashed
/// Play) and the 12-05 incident (design `docs/design/place-copies.md`, "S3 result" and "Budget").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Budget {
    /// Ceiling on copy Studios at once (`gate test` Studios take none); memory decides how many
    /// of these really fit.
    pub max_studios: usize,
    /// Headroom: free RAM that must remain after a launch, once every held Studio has grown to
    /// the per-Studio size. 0 together with `launch_estimate_mb` 0 turns RAM admission off.
    pub min_free_after_launch_mb: u64,
    /// The smallest per-Studio size admission assumes: the size used is the larger of this and
    /// the biggest working set measured among running Studios. A copy in Play measured 4.5 GB.
    pub launch_estimate_mb: u64,
    /// Per-process committed-memory cap in each job. Well above a copy's 4.5 GB in Play: at
    /// 4 GB Play died with `OutOfMemoryGraphics`. It only stops a runaway Studio.
    pub process_memory_cap_mb: u64,
    /// Soft floor: below this much free RAM the watchdog stops idle copies, then the
    /// multiplayer-test children of the newest launches.
    pub watchdog_floor_mb: u64,
    /// Hard floor (at most `watchdog_floor_mb`): below it the watchdog also stops `gate test`
    /// Studios, newest first, and warns loudly when even that isn't enough.
    pub hard_floor_mb: u64,
    /// A copy with no push, test, play or edit for this long is "idle" to the watchdog.
    pub idle_after_secs: u64,
    /// Opt-in hard CPU cap per copy (its job: the Studio and any multiplayer-test children
    /// together), in percent of the whole machine. 0 (the default) = no cap. A hard cap stops
    /// the whole job each time its share for the interval is spent (measured: 0.3 s stalls
    /// every 0.6 s at 12%), so it is off unless asked for; when on, it wins over `cpu_weight`.
    /// See [`cpu_cap`].
    pub cpu_cap_percent: u64,
    /// CPU weight per copy's job, 1-9 (`JOB_OBJECT_CPU_RATE_CONTROL_WEIGHT_BASED`): its share
    /// only while the CPU is contended, no limit while it is free. 1 (the default) is the
    /// lowest share. 0 = none. See [`cpu_limit`].
    pub cpu_weight: u64,
}

/// What a copy's job is held to on the CPU (Windows job CPU rate control; the two can't be
/// combined on one job).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CpuLimit {
    /// Hard cap in percent of the whole machine, 1-100.
    Cap(u32),
    /// Weight-based share while the CPU is contended, 1-9.
    Weight(u32),
}

/// The CPU limit a budget puts on a copy's job: the hard cap when `cpuCapPercent` > 0, else
/// the weight when `cpuWeight` > 0, else `None` (no rate control at all).
pub fn cpu_limit(b: &Budget) -> Option<CpuLimit> {
    match (cpu_cap(b.cpu_cap_percent), b.cpu_weight) {
        (Some(pct), _) => Some(CpuLimit::Cap(pct)),
        (None, 0) => None,
        (None, w) => Some(CpuLimit::Weight(w.min(9) as u32)),
    }
}

/// The job's CPU cap for a budget's `cpuCapPercent`: `None` for 0 (no cap), else clamped to
/// 1-100. Windows takes the rate in 1/100 of a percent of the whole machine (`CpuRate`
/// 1-10000), so 12 becomes 1200.
pub fn cpu_cap(percent: u64) -> Option<u32> {
    if percent == 0 {
        None
    } else {
        Some(percent.min(100) as u32)
    }
}

impl Default for Budget {
    fn default() -> Self {
        Budget {
            max_studios: 3,
            min_free_after_launch_mb: 8 * 1024,
            launch_estimate_mb: 4608,
            process_memory_cap_mb: 12 * 1024,
            watchdog_floor_mb: 6 * 1024,
            hard_floor_mb: 4 * 1024,
            idle_after_secs: 120,
            cpu_cap_percent: 0,
            cpu_weight: 1,
        }
    }
}

impl Budget {
    /// The defaults on a Mac with `ram_mb` of RAM: the headroom is an eighth of it, between 2
    /// and 8 GB, the soft floor 3/4 and the hard floor half of that; the rest as elsewhere.
    pub fn for_mac(ram_mb: u64) -> Budget {
        let headroom = (ram_mb / 8).clamp(2 * 1024, 8 * 1024);
        Budget {
            min_free_after_launch_mb: headroom,
            watchdog_floor_mb: headroom * 3 / 4,
            hard_floor_mb: headroom / 2,
            ..Budget::default()
        }
    }
}

/// One held Studio's memory now, for admission ([`room`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Measured {
    /// Still booting: it hasn't grown yet, so it is no sample for the per-Studio size.
    pub booting: bool,
    /// Working set of the Studio gate launched, in MB.
    pub main_mb: u64,
    /// Working set of every process in its job (main plus multiplayer-test children), in MB.
    pub job_mb: u64,
}

impl Measured {
    /// From a job's process list ([`StudioJob::memory`]); `main_pid` is the Studio gate launched.
    pub fn of(main_pid: u32, processes: &[ProcessMemory], booting: bool) -> Measured {
        let mb = |bytes: u64| bytes.div_ceil(MB);
        Measured {
            booting,
            main_mb: processes.iter().filter(|p| p.pid == main_pid).map(|p| mb(p.working_set_bytes)).sum(),
            job_mb: processes.iter().map(|p| mb(p.working_set_bytes)).sum(),
        }
    }
}

/// How much room free RAM leaves for more hidden Studios now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Room {
    pub free_mb: u64,
    /// What one more Studio is expected to take: the larger of `launch_estimate_mb` and
    /// `measured_mb`.
    pub per_studio_mb: u64,
    /// The biggest working set among Studios that are up (not booting); None when none is.
    pub measured_mb: Option<u64>,
    /// RAM the held Studios will still grow into (each up to `per_studio_mb`).
    pub reserve_mb: u64,
    /// Held Studios still booting.
    pub booting: usize,
    /// The headroom kept free (`min_free_after_launch_mb`).
    pub keep_free_mb: u64,
    /// How many more Studios RAM has room for now, slots aside.
    pub fit_ram: usize,
}

/// The room free RAM leaves: `free_mb` now, less what each held Studio will still grow into,
/// less the headroom, in Studios of the measured size. Pure.
pub fn room(budget: &Budget, free_mb: u64, studios: &[Measured]) -> Room {
    let measured_mb = studios.iter().filter(|s| !s.booting).map(|s| s.main_mb).max();
    let per_studio_mb = budget.launch_estimate_mb.max(measured_mb.unwrap_or(0));
    let reserve_mb = studios.iter().map(|s| per_studio_mb.saturating_sub(s.job_mb)).sum::<u64>();
    let spare = free_mb.saturating_sub(reserve_mb).saturating_sub(budget.min_free_after_launch_mb);
    let fit_ram = (spare / per_studio_mb.max(1)).min(usize::MAX as u64) as usize;
    Room {
        free_mb,
        per_studio_mb,
        measured_mb,
        reserve_mb,
        booting: studios.iter().filter(|s| s.booting).count(),
        keep_free_mb: budget.min_free_after_launch_mb,
        fit_ram,
    }
}

impl Room {
    /// More copy Studios that may start now: the slots left under `maxStudios`, and RAM.
    pub fn fit_copies(&self, budget: &Budget, copy_studios: usize) -> usize {
        budget.max_studios.saturating_sub(copy_studios).min(self.fit_ram)
    }
}

/// `waitingFor` while another Studio signs in (macOS). It is short, so a start waits for it unasked.
pub const SIGN_IN: &str = "sign-in";
/// How long a start waits for that unasked.
pub const SIGN_IN_WAIT: std::time::Duration = std::time::Duration::from_secs(120);

/// Why a hidden Studio may not start now. Both are worth waiting for (`--wait`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    /// `slot` (every copy slot under `maxStudios` taken) or `memory`.
    pub waiting_for: &'static str,
    /// The numbers and what to do next.
    pub error: String,
}

/// May one more copy Studio start? `copy_studios` is how many copy Studios (not `gate test`
/// ones) are held now; `room` is RAM ([`room`]). The refusal has the numbers and what to do.
pub fn admit(budget: &Budget, copy_studios: usize, room: &Room) -> Result<(), Refusal> {
    if copy_studios >= budget.max_studios {
        return Err(Refusal {
            waiting_for: "slot",
            error: format!(
                "no slot for another copy Studio: {copy_studios} of {} in use (maxStudios is the ceiling; memory may allow fewer). \
                 Stop a copy you're done with (gate studio down <id>), or wait for a slot (--wait).",
                budget.max_studios
            ),
        });
    }
    admit_ram(room)
}

/// May one more hidden Studio start as far as RAM goes? A `gate test` Studio takes no copy slot
/// (`maxStudios`) but still needs this: free RAM, less what held Studios will still grow into,
/// must cover one more Studio of the measured size plus the headroom.
pub fn admit_ram(room: &Room) -> Result<(), Refusal> {
    let avail = room.free_mb.saturating_sub(room.reserve_mb);
    let need = room.per_studio_mb + room.keep_free_mb;
    if avail >= need {
        return Ok(());
    }
    let size = match room.measured_mb {
        Some(m) if m >= room.per_studio_mb => format!("about {} MB (the biggest running Studio measures that)", room.per_studio_mb),
        _ => format!("about {} MB", room.per_studio_mb),
    };
    let reserve = if room.reserve_mb == 0 {
        String::new()
    } else if room.booting > 0 {
        format!(", {} MB of it held for running Studios that will still grow ({} still booting)", room.reserve_mb, room.booting)
    } else {
        format!(", {} MB of it held for running Studios that will still grow", room.reserve_mb)
    };
    Err(Refusal {
        waiting_for: "memory",
        error: format!(
            "not enough free RAM for another hidden Studio: {} MB free{reserve}; a Studio takes {size} and gate keeps {} MB free, \
             so it needs {need} MB ({} MB short). Stop a copy you're done with (gate studio down <id>) or close something, \
             or wait for memory (--wait).",
            room.free_mb,
            room.keep_free_mb,
            need - avail
        ),
    })
}

/// The queue's judgement of one waiter ([`admit_queue`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueueVerdict {
    Admit,
    Wait { waiting_for: &'static str },
}

/// How many more Studios RAM has room for, as admission counts them: with the RAM check off
/// (a per-Studio size of 0: both `launchEstimateMb` and the measurement 0) there is no limit,
/// as [`admit_ram`] admits everything then.
fn ram_room(room: &Room) -> usize {
    if room.per_studio_mb > 0 {
        room.fit_ram
    } else if admit_ram(room).is_ok() {
        usize::MAX // a Studio priced at nothing: as many as there are, while `admit_ram` lets one in
    } else {
        0
    }
}

/// The queue's admission rule (design `shared-studios.md`, "Admission rule"), pure. `needs` in
/// arrival order; each is judged on the slots and RAM the ones before it left:
/// - RAM for none: it waits for `memory`, and so does everyone behind it (every Studio is priced
///   at the same `per_studio_mb`, so nothing later fits where it doesn't);
/// - a copy with no slot waits for a `slot` and takes no RAM (it couldn't use it), so a `gate
///   test` behind it may start on that RAM. That never starves the copy: a slot frees only when a
///   copy Studio ends, which gives its RAM back in the same moment, and the copy is judged first;
/// - otherwise it is admitted and takes one Studio of RAM (and a copy one slot).
///
/// Nothing else passes anyone. A request with no place in line is judged as if appended last.
/// With one need and an empty line the answer is [`admit`] / [`admit_ram`]'s.
pub fn admit_queue(budget: &Budget, copy_studios: usize, room: &Room, needs: &[crate::queue::Need]) -> Vec<QueueVerdict> {
    use crate::queue::Need;
    let mut slots = budget.max_studios.saturating_sub(copy_studios);
    let mut ram = ram_room(room);
    let mut blocked = false;
    needs
        .iter()
        .map(|need| {
            if *need == Need::Copy && slots == 0 && !blocked {
                return QueueVerdict::Wait { waiting_for: "slot" };
            }
            if blocked || ram == 0 {
                blocked = true;
                return QueueVerdict::Wait { waiting_for: "memory" };
            }
            if *need == Need::Copy {
                slots -= 1;
            }
            ram = ram.saturating_sub(1);
            QueueVerdict::Admit
        })
        .collect()
}

/// When an idle copy may be reclaimed for a waiter (`~/.gate/budget.json` `reclaim*`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReclaimLimits {
    /// Idle this long (ms) before a copy may be reclaimed; 0 turns reclaim off.
    pub linger_ms: u64,
    /// A play with no work for this long counts as idle.
    pub play_idle_ms: u64,
    /// No reclaim within this long of a world job or a plugin-reported edit.
    pub world_quiet_ms: u64,
}

impl Default for ReclaimLimits {
    fn default() -> Self {
        ReclaimLimits { linger_ms: 90_000, play_idle_ms: 900_000, world_quiet_ms: 600_000 }
    }
}

/// One held copy Studio as reclaim sees it (test places, booting and stopping ones are left out
/// by the caller).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Idle {
    pub id: String,
    /// Launch order: older first among equals.
    pub seq: u64,
    /// Milliseconds since the last sign of use (plays included).
    pub idle_ms: u64,
    /// Since the last sign of work (pushes, world jobs, edits, MCP touches; not play reports).
    pub worked_ms: u64,
    /// Its plugin reports a play now.
    pub playing: bool,
    /// Other Studio processes in its job: a multiplayer test.
    pub test_processes: usize,
    /// Since the last world job into it or edit its plugin reported (None: none).
    pub world_ms: Option<u64>,
    /// What its job holds (working set).
    pub job_mb: u64,
    /// What it would still grow into (part of `Room::reserve_mb`).
    pub reserve_mb: u64,
}

/// Whether `c` may be reclaimed at all under `cfg` (not which, nor how many).
pub fn reclaimable(cfg: &ReclaimLimits, c: &Idle) -> bool {
    if cfg.linger_ms == 0 || c.test_processes > 0 {
        return false;
    }
    let idle = if c.playing { c.worked_ms >= cfg.play_idle_ms } else { c.idle_ms >= cfg.linger_ms };
    idle && c.world_ms.is_none_or(|s| s >= cfg.world_quiet_ms)
}

/// Which idle copies to stop so that the first waiter the queue doesn't admit fits (`blocked`,
/// waiting for `waiting_for`), pure. Candidates ([`reclaimable`]) go longest idle first (worked
/// time for a stale play), then oldest launch; the waiter's own copy gets no exemption. The
/// answer is the shortest prefix that makes the waiter fit: a slot (for a copy) and RAM for one
/// Studio, each victim giving back what its job holds and what it would still grow into. When no
/// prefix makes it fit (other programs hold the RAM), nothing. Only `slot` and `memory` waits
/// are helped by a stop.
pub fn reclaim(cfg: &ReclaimLimits, budget: &Budget, copy_studios: usize, room: &Room, blocked: crate::queue::Need, waiting_for: &str, idle: &[Idle]) -> Vec<String> {
    use crate::queue::Need;
    if cfg.linger_ms == 0 || !matches!(waiting_for, "slot" | "memory") {
        return vec![];
    }
    let mut cands: Vec<&Idle> = idle.iter().filter(|c| reclaimable(cfg, c)).collect();
    cands.sort_by_key(|c| (std::cmp::Reverse(if c.playing { c.worked_ms } else { c.idle_ms }), c.seq));
    let need = room.per_studio_mb + room.keep_free_mb;
    let fits = |k: usize, freed: u64, reserve_back: u64| {
        let slot = blocked == Need::Test || budget.max_studios.saturating_sub(copy_studios.saturating_sub(k)) > 0;
        let avail = (room.free_mb + freed).saturating_sub(room.reserve_mb.saturating_sub(reserve_back));
        slot && (room.per_studio_mb == 0 || avail >= need)
    };
    let (mut freed, mut back) = (0, 0);
    for (k, c) in cands.iter().enumerate() {
        freed += c.job_mb;
        back += c.reserve_mb;
        if fits(k + 1, freed, back) {
            return cands[..=k].iter().map(|c| c.id.clone()).collect();
        }
    }
    vec![]
}

/// What the watchdog knows about one running launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Running {
    pub id: String,
    /// Launch order (bigger = started later); the watchdog picks the newest first.
    pub started_seq: u64,
    /// An interactive copy (`true`) can be stopped when idle; a one-shot `gate test` Studio
    /// only below the hard floor.
    pub interactive: bool,
    /// Seconds since the last push, test, play or plugin-reported edit.
    pub idle_secs: u64,
    /// The Studio gate launched; every other process in the job is a child (multiplayer
    /// test server and clients).
    pub main_pid: u32,
    /// Every process in the job, main included ([`StudioJob::memory`]).
    pub processes: Vec<ProcessMemory>,
}

/// One thing the watchdog wants stopped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "stop", rename_all = "camelCase")]
pub enum Stop {
    /// Stop the whole Studio (kill its job). The copy's file stays.
    Studio { id: String, reason: String },
    /// Kill these child processes of the launch (its multiplayer test); its Edit Studio lives.
    Children { id: String, pids: Vec<u32>, reason: String },
}

/// The watchdog's answer: stops in order, and how far short of the floor RAM still is after
/// them (by private bytes; non-zero means gate has nothing more it's allowed to stop).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchdogPlan {
    pub stops: Vec<Stop>,
    pub freed_mb: u64,
    pub still_short_mb: u64,
    /// Still below the hard floor after every stop: serve warns loudly.
    pub critical: bool,
}

/// Low-RAM watchdog, sampled every few seconds by serve. In this order:
/// 1. below `watchdog_floor_mb` free: idle interactive copies (longest idle first);
/// 2. then the multiplayer-test children of the newest launches (gate never admitted those);
/// 3. below `hard_floor_mb` (capped at the soft floor) and still short of it: `gate test`
///    Studios, newest first (a run fails with the reason; the agent runs it again later);
/// 4. anything still short is `still_short_mb` (and `critical` below the hard floor): serve
///    warns loudly. It never stops a copy in use (pushed, edited, played or tested within
///    `idle_after_secs`): an agent's work lives there.
///
/// Pure: the caller does the stopping.
pub fn watchdog(budget: &Budget, free_mb: u64, running: &[Running]) -> WatchdogPlan {
    let mut plan = WatchdogPlan { stops: vec![], freed_mb: 0, still_short_mb: 0, critical: false };
    if free_mb >= budget.watchdog_floor_mb {
        return plan;
    }
    let need = budget.watchdog_floor_mb - free_mb;
    let hard_floor = budget.hard_floor_mb.min(budget.watchdog_floor_mb);
    let hard_need = hard_floor.saturating_sub(free_mb);
    let reason = format!("low RAM: {free_mb} MB free, below the {} MB floor", budget.watchdog_floor_mb);
    let mb = |bytes: u64| bytes.div_ceil(MB);
    let mut freed = 0u64;
    let mut stopped: Vec<&str> = vec![];
    let mut killed: Vec<u32> = vec![];

    let mut idle: Vec<&Running> =
        running.iter().filter(|r| r.interactive && r.idle_secs >= budget.idle_after_secs).collect();
    idle.sort_by(|a, b| b.idle_secs.cmp(&a.idle_secs).then(a.started_seq.cmp(&b.started_seq)));
    for r in idle {
        if freed >= need {
            break;
        }
        freed += r.processes.iter().map(|p| mb(p.private_bytes)).sum::<u64>();
        stopped.push(&r.id);
        plan.stops.push(Stop::Studio { id: r.id.clone(), reason: reason.clone() });
    }

    let mut newest: Vec<&Running> = running.iter().filter(|r| !stopped.contains(&r.id.as_str())).collect();
    newest.sort_by_key(|r| std::cmp::Reverse(r.started_seq));
    for r in &newest {
        if freed >= need {
            break;
        }
        let children: Vec<&ProcessMemory> = r.processes.iter().filter(|p| p.pid != r.main_pid).collect();
        if children.is_empty() {
            continue;
        }
        freed += children.iter().map(|p| mb(p.private_bytes)).sum::<u64>();
        killed.extend(children.iter().map(|p| p.pid));
        plan.stops.push(Stop::Children {
            id: r.id.clone(),
            pids: children.iter().map(|p| p.pid).collect(),
            reason: reason.clone(),
        });
    }

    if freed < hard_need {
        let critical = format!(
            "RAM critically low: {free_mb} MB free, below the {hard_floor} MB hard floor, so gate stopped gate test Studios (newest first). \
             Run the tests again once memory is free (gate test --wait waits for it)"
        );
        for r in newest.iter().filter(|r| !r.interactive) {
            if freed >= hard_need {
                break;
            }
            freed += r.processes.iter().filter(|p| !killed.contains(&p.pid)).map(|p| mb(p.private_bytes)).sum::<u64>();
            plan.stops.push(Stop::Studio { id: r.id.clone(), reason: critical.clone() });
        }
    }

    plan.freed_mb = freed;
    plan.still_short_mb = need.saturating_sub(freed);
    plan.critical = freed < hard_need;
    plan
}

// ---------------------------------------------------------------------------------------------
// Orphans (pure part)

/// A Studio gate didn't start in this process (or lost track of) that runs a gate copy file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Orphan {
    pub pid: u32,
    /// The `gate-*.rbxl` file name its command line names.
    pub file: String,
    pub command_line: String,
}

/// The `gate-<id>.rbxl` file name a command line names, if any (case-insensitive, any
/// directory, quoted or not; `.rbxlx` and names without an id don't count).
pub fn gate_place_file(command_line: &str) -> Option<String> {
    let lower = command_line.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut from = 0;
    while let Some(at) = lower[from..].find(".rbxl") {
        let end = from + at + ".rbxl".len();
        from = end;
        if bytes.get(end).is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-') {
            continue;
        }
        let start = lower[..end]
            .rfind(['\\', '/', '"', '\'', ' ', '\t', '='])
            .map_or(0, |i| i + 1);
        let name = &lower[start..end];
        if name.starts_with("gate-") && name.len() > "gate-.rbxl".len() {
            return Some(command_line[start..end].to_string());
        }
    }
    None
}

/// Which of `processes` (pid, command line) run a gate copy file and aren't in `held_pids`
/// (every process of every job this serve holds: [`StudioJob::processes`]).
pub fn orphan_candidates(processes: &[(u32, String)], held_pids: &[u32]) -> Vec<Orphan> {
    processes
        .iter()
        .filter(|(pid, _)| !held_pids.contains(pid))
        .filter_map(|(pid, line)| {
            gate_place_file(line).map(|file| Orphan { pid: *pid, file, command_line: line.clone() })
        })
        .collect()
}

/// Running Studios ([`STUDIO_PROCESS`]) that name a `gate-*.rbxl` and aren't held.
pub fn sweep_orphans(held_pids: &[u32]) -> Result<Vec<Orphan>, String> {
    sweep_orphans_named(STUDIO_PROCESS, held_pids)
}

/// [`sweep_orphans`] for another executable name (tests use the fake Studio).
pub fn sweep_orphans_named(exe_name: &str, held_pids: &[u32]) -> Result<Vec<Orphan>, String> {
    Ok(orphan_candidates(&list_processes_named(exe_name)?, held_pids))
}

// ---------------------------------------------------------------------------------------------
// Windows

#[cfg(windows)]
pub use win::{
    adopt, computer_names, cpu_times, current_desktop_name, free_ram_mb, has_window_on_this_desktop, image_path, image_paths_named, kill_pid,
    launch, list_processes_named, pids_named, priority_class, probe_pid, process_created, process_memory, wait_exit, StudioJob,
};

/// The program path of every running process named `exe_name`: Windows only (gate's own Studio
/// folder, `studio_dir`, is too).
#[cfg(not(windows))]
pub fn image_paths_named(_exe_name: &str) -> Result<Vec<PathBuf>, String> {
    Err(NEEDS_WINDOWS.into())
}

/// What [`probe_pid`] found out about a process id, all through one handle (so a reused pid
/// can't answer half the questions).
#[cfg(windows)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PidProbe {
    /// No process has this id.
    Gone,
    /// The process has exited (something still holds a handle to it).
    Exited,
    /// Running: its executable and when it started.
    Alive { image: PathBuf, started: std::time::SystemTime },
    /// It couldn't be told (access denied, a read failed): why.
    Unknown(String),
}

#[cfg(windows)]
mod win {
    use super::{check_desktop_name, command_line, CpuLimit, Handoff, LaunchOptions, ProcessMemory, MB};
    use std::path::PathBuf;
    use std::os::windows::ffi::OsStrExt;
    use std::sync::Mutex;
    use std::time::Duration;
    use windows::core::{BOOL, PCWSTR, PWSTR};
    use windows::Wdk::System::Threading::{NtQueryInformationProcess, ProcessCommandLineInformation};
    use windows::Win32::Foundation::{
        CloseHandle, DuplicateHandle, DUPLICATE_CLOSE_SOURCE, DUPLICATE_SAME_ACCESS, ERROR_INVALID_PARAMETER, ERROR_MORE_DATA,
        FILETIME, GENERIC_ALL, HANDLE, STILL_ACTIVE, WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
    };
    use windows::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob, JobObjectBasicAccountingInformation,
        JobObjectBasicProcessIdList, JobObjectCpuRateControlInformation, JobObjectExtendedLimitInformation,
        QueryInformationJobObject, SetInformationJobObject, TerminateJobObject, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
        JOBOBJECT_BASIC_PROCESS_ID_LIST, JOBOBJECT_CPU_RATE_CONTROL_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_CPU_RATE_CONTROL, JOB_OBJECT_CPU_RATE_CONTROL_ENABLE, JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP,
        JOB_OBJECT_CPU_RATE_CONTROL_WEIGHT_BASED, JOB_OBJECT_LIMIT,
        JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_LIMIT_PRIORITY_CLASS,
        JOB_OBJECT_LIMIT_PROCESS_MEMORY,
    };
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
    use windows::Win32::System::StationsAndDesktops::{
        CreateDesktopW, GetThreadDesktop, GetUserObjectInformationW, DESKTOP_CONTROL_FLAGS, UOI_NAME,
    };
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, GetWindowThreadProcessId};
    use windows::Win32::Foundation::{HWND, LPARAM};
    use windows::Win32::System::Threading::{
        CreateProcessW, GetCurrentProcess, GetCurrentThreadId, GetExitCodeProcess, GetPriorityClass, GetProcessTimes, GetSystemTimes, OpenProcess, ResumeThread,
        TerminateProcess, WaitForSingleObject, BELOW_NORMAL_PRIORITY_CLASS, CREATE_NO_WINDOW, CREATE_SUSPENDED,
        PROCESS_ACCESS_RIGHTS, PROCESS_DUP_HANDLE, PROCESS_INFORMATION, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
        PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, PROCESS_VM_READ, STARTUPINFOW,
    };

    fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
        s.encode_wide().chain(std::iter::once(0)).collect()
    }

    /// A kernel handle closed on drop.
    struct Owned(HANDLE);
    impl Drop for Owned {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    fn open(pid: u32, access: PROCESS_ACCESS_RIGHTS) -> Result<Owned, String> {
        unsafe { OpenProcess(access, false, pid) }.map(Owned).map_err(|e| format!("open process {pid}: {e}"))
    }

    /// Desktops this process created, kept open for its whole life (a desktop goes away when
    /// its last handle closes; the processes on it hold handles of their own too).
    static DESKTOPS: Mutex<Vec<String>> = Mutex::new(Vec::new());

    fn ensure_desktop(name: &str) -> Result<(), String> {
        check_desktop_name(name)?;
        let mut made = DESKTOPS.lock().unwrap_or_else(|e| e.into_inner());
        if made.iter().any(|n| n == name) {
            return Ok(());
        }
        let wname = wide(std::ffi::OsStr::new(name));
        // Opens the desktop when it already exists (another serve, an earlier run).
        let desk = unsafe {
            CreateDesktopW(PCWSTR(wname.as_ptr()), PCWSTR::null(), None, DESKTOP_CONTROL_FLAGS(0), GENERIC_ALL.0, None)
        }
        .map_err(|e| format!("create the hidden desktop {name:?}: {e}. Too many desktops open? Restart gate serve."))?;
        // Deliberately never closed: see DESKTOPS.
        let _ = desk;
        made.push(name.to_string());
        Ok(())
    }

    /// A hidden Studio gate started, and the job that holds it and everything it starts.
    /// Dropping it closes the job, which kills every process in it (`KILL_ON_JOB_CLOSE`).
    pub struct StudioJob {
        pid: u32,
        process: HANDLE,
        job: HANDLE,
        desktop: String,
    }

    // Kernel handles may be used from any thread; StudioJob only reads through them,
    // except kill/drop, which the kernel serializes.
    unsafe impl Send for StudioJob {}
    unsafe impl Sync for StudioJob {}

    impl std::fmt::Debug for StudioJob {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("StudioJob").field("pid", &self.pid).field("desktop", &self.desktop).finish()
        }
    }

    /// Sets `job`'s CPU rate control, replacing whatever it held: a hard cap of `pct` percent
    /// of the whole machine (clamped to 1-100; Windows takes the rate in 1/100 of a percent,
    /// `CpuRate` 1-10000), a weight (clamped to 1-9), or none. Works on a job whose processes
    /// already run.
    fn set_job_cpu_limit(job: HANDLE, limit: Option<CpuLimit>) -> Result<(), String> {
        let mut rate = JOBOBJECT_CPU_RATE_CONTROL_INFORMATION::default();
        let what = match limit {
            Some(CpuLimit::Cap(pct)) => {
                rate.ControlFlags = JOB_OBJECT_CPU_RATE_CONTROL_ENABLE | JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP;
                rate.Anonymous.CpuRate = pct.clamp(1, 100) * 100;
                format!("CPU cap ({pct}%)")
            }
            Some(CpuLimit::Weight(w)) => {
                rate.ControlFlags = JOB_OBJECT_CPU_RATE_CONTROL_ENABLE | JOB_OBJECT_CPU_RATE_CONTROL_WEIGHT_BASED;
                rate.Anonymous.Weight = w.clamp(1, 9);
                format!("CPU weight ({w})")
            }
            None => {
                rate.ControlFlags = JOB_OBJECT_CPU_RATE_CONTROL(0);
                "CPU limit off".to_string()
            }
        };
        unsafe {
            SetInformationJobObject(
                job,
                JobObjectCpuRateControlInformation,
                &rate as *const _ as *const _,
                std::mem::size_of::<JOBOBJECT_CPU_RATE_CONTROL_INFORMATION>() as u32,
            )
        }
        .map_err(|e| format!("set the job's {what}: {e}"))
    }

    /// Start `opts.exe` hidden: on `WinSta0\<desktop>`, created suspended, below-normal
    /// priority, assigned to a fresh job (kill on close, per-process memory cap, priority
    /// class forced on every process in it, no crash dialogs, the hard CPU cap), then resumed. Nothing of it
    /// runs before it is in the job, so no child escapes.
    pub fn launch(opts: &LaunchOptions) -> Result<StudioJob, String> {
        ensure_desktop(&opts.desktop)?;
        if !opts.exe.is_file() {
            return Err(format!("{} doesn't exist. Reinstall Roblox Studio or check the path.", opts.exe.display()));
        }

        let job = unsafe { CreateJobObjectW(None, PCWSTR::null()) }.map_err(|e| format!("create a job object: {e}"))?;
        let job = Owned(job);
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        let mut flags: JOB_OBJECT_LIMIT = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
            | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION
            | JOB_OBJECT_LIMIT_PRIORITY_CLASS;
        limits.BasicLimitInformation.PriorityClass = BELOW_NORMAL_PRIORITY_CLASS.0;
        if let Some(cap) = opts.process_memory_cap_mb {
            flags |= JOB_OBJECT_LIMIT_PROCESS_MEMORY;
            limits.ProcessMemoryLimit = (cap * MB) as usize;
        }
        limits.BasicLimitInformation.LimitFlags = flags;
        unsafe {
            SetInformationJobObject(
                job.0,
                JobObjectExtendedLimitInformation,
                &limits as *const _ as *const _,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        }
        .map_err(|e| format!("set the job's limits: {e}"))?;
        // A hard CPU cap for everything in the job, set before the process exists (so before
        // it is resumed). Its own info class: JOB_OBJECT_LIMIT_CPU_RATE_CONTROL is not a
        // LimitFlags bit for this.
        if let Some(pct) = opts.cpu_cap_percent {
            set_job_cpu_limit(job.0, Some(CpuLimit::Cap(pct)))?;
        }

        let mut desktop = wide(std::ffi::OsStr::new(&format!("WinSta0\\{}", opts.desktop)));
        let si = STARTUPINFOW {
            cb: std::mem::size_of::<STARTUPINFOW>() as u32,
            lpDesktop: PWSTR(desktop.as_mut_ptr()),
            ..Default::default()
        };
        let exe = wide(opts.exe.as_os_str());
        let mut line = wide(&command_line(&opts.exe, &opts.args));
        let cwd = opts.cwd.as_ref().map(|c| wide(c.as_os_str()));
        let mut pi = PROCESS_INFORMATION::default();
        // CREATE_NO_WINDOW only means "no console window" and is ignored for GUI programs
        // such as Studio: the hidden desktop is what hides Studio's windows. It stays because
        // a console program launched here (a wrapper, a stand-in) would otherwise get a
        // console window, which Windows 11 may hand to Windows Terminal on the person's
        // desktop. No STARTF_USESHOWWINDOW/SW_HIDE: Studio would start with a hidden main
        // window, which can stop it rendering (and Studio MCP screenshots); nobody can see
        // the hidden desktop anyway. No handles are inherited.
        let flags = CREATE_SUSPENDED | CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS;
        unsafe {
            CreateProcessW(
                PCWSTR(exe.as_ptr()),
                Some(PWSTR(line.as_mut_ptr())),
                None,
                None,
                false,
                flags,
                None,
                cwd.as_ref().map_or(PCWSTR::null(), |c| PCWSTR(c.as_ptr())),
                &si,
                &mut pi,
            )
        }
        .map_err(|e| format!("start {}: {e}", opts.exe.display()))?;
        let thread = Owned(pi.hThread);
        let process = Owned(pi.hProcess);

        if let Err(e) = unsafe { AssignProcessToJobObject(job.0, process.0) } {
            unsafe {
                let _ = TerminateProcess(process.0, 1);
            }
            return Err(format!("put {} in its job object (not started): {e}", opts.exe.display()));
        }
        if unsafe { ResumeThread(thread.0) } == u32::MAX {
            let e = windows::core::Error::from_thread();
            // Closing the job (on return) kills the suspended process.
            return Err(format!("resume {}: {e}", opts.exe.display()));
        }
        drop(thread);
        let (process, job) = (std::mem::ManuallyDrop::new(process), std::mem::ManuallyDrop::new(job));
        Ok(StudioJob { pid: pi.dwProcessId, process: process.0, job: job.0, desktop: opts.desktop.clone() })
    }

    impl StudioJob {
        /// The Studio gate started (the Edit Studio of a copy).
        pub fn pid(&self) -> u32 {
            self.pid
        }

        /// The desktop name inside `WinSta0` it runs on.
        pub fn desktop(&self) -> &str {
            &self.desktop
        }

        /// Puts a hard CPU cap of `pct` percent of the whole machine on the running job,
        /// replacing any weight.
        pub fn set_cpu_cap(&self, pct: u32) -> Result<(), String> {
            set_job_cpu_limit(self.job, Some(CpuLimit::Cap(pct)))
        }

        /// Puts a CPU weight (1-9) on the running job, replacing any hard cap.
        pub fn set_cpu_weight(&self, weight: u32) -> Result<(), String> {
            set_job_cpu_limit(self.job, Some(CpuLimit::Weight(weight)))
        }

        /// Sets the running job's CPU limit, replacing what it held (`None` turns rate control
        /// off). Serve does it once the copy's plugin connected, so Studio boots unrestricted.
        pub fn set_cpu_limit(&self, limit: Option<CpuLimit>) -> Result<(), String> {
            set_job_cpu_limit(self.job, limit)
        }

        /// Every live process in the job: the Studio and everything it started (multiplayer
        /// test servers and clients, any helpers), however deep. A process that has just
        /// exited can stay listed for a moment after its exit is signalled.
        pub fn processes(&self) -> Result<Vec<u32>, String> {
            let mut cap = 64usize;
            loop {
                // usize-aligned buffer: two u32 counts, then `cap` ids.
                let words = 1 + cap + std::mem::size_of::<u64>() / std::mem::size_of::<usize>();
                let mut buf = vec![0usize; words];
                let bytes = (words * std::mem::size_of::<usize>()) as u32;
                let r = unsafe {
                    QueryInformationJobObject(
                        Some(self.job),
                        JobObjectBasicProcessIdList,
                        buf.as_mut_ptr() as *mut _,
                        bytes,
                        None,
                    )
                };
                match r {
                    Ok(()) => {
                        let list = buf.as_ptr() as *const JOBOBJECT_BASIC_PROCESS_ID_LIST;
                        unsafe {
                            let n = (*list).NumberOfProcessIdsInList as usize;
                            let ids = std::ptr::addr_of!((*list).ProcessIdList) as *const usize;
                            return Ok(std::slice::from_raw_parts(ids, n).iter().map(|&p| p as u32).collect());
                        }
                    }
                    Err(e) if e.code() == ERROR_MORE_DATA.to_hresult() && cap < 65536 => cap *= 4,
                    Err(e) => return Err(format!("list the job's processes: {e}")),
                }
            }
        }

        /// Working set and private bytes of every process in the job (processes that exit
        /// between the listing and the query are left out).
        pub fn memory(&self) -> Result<Vec<ProcessMemory>, String> {
            Ok(self.processes()?.into_iter().filter_map(|pid| process_memory(pid).ok()).collect())
        }

        fn cpu_rate(&self) -> Result<JOBOBJECT_CPU_RATE_CONTROL_INFORMATION, String> {
            let mut rate = JOBOBJECT_CPU_RATE_CONTROL_INFORMATION::default();
            unsafe {
                QueryInformationJobObject(
                    Some(self.job),
                    JobObjectCpuRateControlInformation,
                    &mut rate as *mut _ as *mut _,
                    std::mem::size_of::<JOBOBJECT_CPU_RATE_CONTROL_INFORMATION>() as u32,
                    None,
                )
            }
            .map_err(|e| format!("read the job's CPU limit: {e}"))?;
            Ok(rate)
        }

        /// The job's hard CPU cap in percent of the whole machine, as Windows holds it; `None`
        /// when it has none (also while it holds a weight instead).
        pub fn cpu_cap_percent(&self) -> Result<Option<u32>, String> {
            let rate = self.cpu_rate()?;
            let on = JOB_OBJECT_CPU_RATE_CONTROL_ENABLE | JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP;
            if rate.ControlFlags & on != on {
                return Ok(None);
            }
            Ok(Some(unsafe { rate.Anonymous.CpuRate } / 100))
        }

        /// The job's CPU weight (1-9), as Windows holds it; `None` when it has none (also
        /// while it holds a hard cap instead).
        pub fn cpu_weight(&self) -> Result<Option<u32>, String> {
            let rate = self.cpu_rate()?;
            let on = JOB_OBJECT_CPU_RATE_CONTROL_ENABLE | JOB_OBJECT_CPU_RATE_CONTROL_WEIGHT_BASED;
            if rate.ControlFlags & on != on {
                return Ok(None);
            }
            Ok(Some(unsafe { rate.Anonymous.Weight }))
        }

        /// CPU time every process of the job has used so far, exited ones included.
        pub fn cpu_time(&self) -> Result<Duration, String> {
            let mut acct = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
            unsafe {
                QueryInformationJobObject(
                    Some(self.job),
                    JobObjectBasicAccountingInformation,
                    &mut acct as *mut _ as *mut _,
                    std::mem::size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                    None,
                )
            }
            .map_err(|e| format!("read the job's CPU time: {e}"))?;
            let ticks = (acct.TotalUserTime.max(0) + acct.TotalKernelTime.max(0)) as u64;
            Ok(Duration::from_nanos(ticks.saturating_mul(100)))
        }

        /// Whether the Studio gate started is still running (its children don't count).
        pub fn is_alive(&self) -> bool {
            (unsafe { WaitForSingleObject(self.process, 0) }) == WAIT_TIMEOUT
        }

        /// The Studio's exit code once it has exited.
        pub fn exit_code(&self) -> Option<u32> {
            if self.is_alive() {
                return None;
            }
            let mut code = 0u32;
            unsafe { GetExitCodeProcess(self.process, &mut code) }.ok()?;
            Some(code)
        }

        /// When the Studio exited (`GetProcessTimes`), once it has.
        pub fn exit_time(&self) -> Option<std::time::SystemTime> {
            if self.is_alive() {
                return None;
            }
            let (mut created, mut exited, mut kernel, mut user) =
                (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
            unsafe { GetProcessTimes(self.process, &mut created, &mut exited, &mut kernel, &mut user) }.ok()?;
            // 100 ns ticks since 1601-01-01; the Unix epoch is 11644473600 s later.
            let ticks = ((exited.dwHighDateTime as u64) << 32) | exited.dwLowDateTime as u64;
            let unix_ticks = ticks.checked_sub(11_644_473_600 * 10_000_000)?;
            Some(std::time::UNIX_EPOCH + Duration::from_nanos(unix_ticks.saturating_mul(100)))
        }

        /// Wait up to `timeout` for the Studio to exit; its exit code, or `None` on timeout.
        pub fn wait(&self, timeout: Duration) -> Option<u32> {
            let ms = timeout.as_millis().min(u32::MAX as u128 - 1) as u32;
            if unsafe { WaitForSingleObject(self.process, ms) } != WAIT_OBJECT_0 {
                return None;
            }
            self.exit_code()
        }

        /// Kill every process in the job now (exit code 1). The job stays open, empty.
        pub fn kill(&self) -> Result<(), String> {
            unsafe { TerminateJobObject(self.job, 1) }.map_err(|e| format!("kill job of Studio {}: {e}", self.pid))
        }

        /// Kill one process of this job (a multiplayer-test child the watchdog picked).
        /// Refuses a process that isn't in the job, so a reused pid can't hit a stranger.
        pub fn kill_process(&self, pid: u32) -> Result<(), String> {
            let h = open(pid, PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION)?;
            let mut inside = BOOL(0);
            unsafe { IsProcessInJob(h.0, Some(self.job), &mut inside) }
                .map_err(|e| format!("check process {pid} is in the job: {e}"))?;
            if !inside.as_bool() {
                return Err(format!("process {pid} isn't one of Studio {}'s; not killed", self.pid));
            }
            unsafe { TerminateProcess(h.0, 1) }.map_err(|e| format!("kill process {pid}: {e}"))
        }
    }

    /// A process's creation time in 100 ns ticks since 1601.
    fn created_ticks(process: HANDLE) -> Result<u64, String> {
        let (mut created, mut exited, mut kernel, mut user) =
            (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
        unsafe { GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user) }
            .map_err(|e| format!("read the process's start time: {e}"))?;
        Ok(((created.dwHighDateTime as u64) << 32) | created.dwLowDateTime as u64)
    }

    impl StudioJob {
        /// Puts a handle to this job inside the Studio process itself, so the job (every limit,
        /// kill-on-close, the children) outlives this serve's handles: dropping the `StudioJob`
        /// afterwards no longer kills anything. The next serve [`adopt`]s it. Until then the
        /// Studio holds its own job open; if it exits, the job's last handle closes and
        /// kill-on-close takes its children.
        pub fn hand_off(&self) -> Result<Handoff, String> {
            let created = created_ticks(self.process)?;
            let mut remote = HANDLE::default();
            unsafe {
                DuplicateHandle(GetCurrentProcess(), self.job, self.process, &mut remote, 0, false, DUPLICATE_SAME_ACCESS)
            }
            .map_err(|e| format!("hand Studio {}'s job over: {e}", self.pid))?;
            Ok(Handoff { pid: self.pid, created, job_handle: remote.0 as usize as u64, desktop: self.desktop.clone() })
        }

        /// Undoes [`StudioJob::hand_off`]: closes the job handle inside the Studio, so this
        /// serve is again the only holder.
        pub fn take_back(&self, h: &Handoff) -> Result<(), String> {
            let remote = HANDLE(h.job_handle as usize as *mut _);
            unsafe { DuplicateHandle(self.process, remote, HANDLE::default(), std::ptr::null_mut(), 0, false, DUPLICATE_CLOSE_SOURCE) }
                .map_err(|e| format!("take Studio {}'s job back: {e}", self.pid))
        }
    }

    /// Takes over a Studio an earlier serve handed off ([`StudioJob::hand_off`]): the same job,
    /// with this process its only holder again (kill-on-close as before). Refuses a pid now
    /// used by another process (creation time differs) and a handle that isn't that Studio's job.
    pub fn adopt(h: &Handoff) -> Result<StudioJob, String> {
        let process = open(h.pid, PROCESS_DUP_HANDLE | PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE | PROCESS_TERMINATE)?;
        if created_ticks(process.0)? != h.created {
            return Err(format!("process {} isn't the Studio that was handed over (it exited and the pid was reused)", h.pid));
        }
        let remote = HANDLE(h.job_handle as usize as *mut _);
        let mut local = HANDLE::default();
        unsafe { DuplicateHandle(process.0, remote, GetCurrentProcess(), &mut local, 0, false, DUPLICATE_SAME_ACCESS) }
            .map_err(|e| format!("take over Studio {}'s job: {e}", h.pid))?;
        let job = Owned(local);
        // Is it a job at all, and that Studio's? (Any other handle kind fails the call.)
        let mut inside = BOOL(0);
        let is_its_job = unsafe { IsProcessInJob(process.0, Some(job.0), &mut inside) }.is_ok() && inside.as_bool();
        if !is_its_job {
            return Err(format!("handle {:#x} in process {} isn't its job; not adopted", h.job_handle, h.pid));
        }
        // Close the Studio's own copy: from now on only this serve holds the job.
        unsafe { DuplicateHandle(process.0, remote, HANDLE::default(), std::ptr::null_mut(), 0, false, DUPLICATE_CLOSE_SOURCE) }
            .map_err(|e| format!("close the job handle inside Studio {}: {e}", h.pid))?;
        let (process, job) = (std::mem::ManuallyDrop::new(process), std::mem::ManuallyDrop::new(job));
        Ok(StudioJob { pid: h.pid, process: process.0, job: job.0, desktop: h.desktop.clone() })
    }

    /// Waits up to `timeout` for process `pid` to exit. True once it has (or is gone already).
    pub fn wait_exit(pid: u32, timeout: Duration) -> bool {
        let Ok(h) = open(pid, PROCESS_SYNCHRONIZE) else { return true };
        let ms = timeout.as_millis().min(u32::MAX as u128 - 1) as u32;
        unsafe { WaitForSingleObject(h.0, ms) == WAIT_OBJECT_0 }
    }

    impl Drop for StudioJob {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.process);
                // KILL_ON_JOB_CLOSE: this kills the Studio and every child.
                let _ = CloseHandle(self.job);
            }
        }
    }

    /// Working set and committed private bytes of one process.
    pub fn process_memory(pid: u32) -> Result<ProcessMemory, String> {
        let h = open(pid, PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ)?;
        let mut c = PROCESS_MEMORY_COUNTERS_EX {
            cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
            ..Default::default()
        };
        unsafe { GetProcessMemoryInfo(h.0, &mut c as *mut _ as *mut PROCESS_MEMORY_COUNTERS, c.cb) }
            .map_err(|e| format!("memory of process {pid}: {e}"))?;
        Ok(ProcessMemory { pid, working_set_bytes: c.WorkingSetSize as u64, private_bytes: c.PrivateUsage as u64 })
    }

    /// A process's priority class (`0x4000` = below normal, see [`super::BELOW_NORMAL_PRIORITY`]).
    pub fn priority_class(pid: u32) -> Result<u32, String> {
        let h = open(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
        match unsafe { GetPriorityClass(h.0) } {
            0 => Err(format!("priority of process {pid}: {}", windows::core::Error::from_thread())),
            p => Ok(p),
        }
    }

    /// The computer's CPU time so far (`GetSystemTimes`): idle, and all of it (kernel time
    /// includes idle).
    pub fn cpu_times() -> Option<(u64, u64)> {
        let (mut idle, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
        unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)) }.ok()?;
        let n = |t: FILETIME| (t.dwHighDateTime as u64) << 32 | t.dwLowDateTime as u64;
        Some((n(idle), n(kernel) + n(user)))
    }

    /// Free physical RAM in MB (`GlobalMemoryStatusEx`'s `ullAvailPhys`).
    pub fn free_ram_mb() -> Result<u64, String> {
        let mut m = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
        unsafe { GlobalMemoryStatusEx(&mut m) }.map_err(|e| format!("read free RAM: {e}"))?;
        Ok(m.ullAvailPhys / MB)
    }

    /// The name of the desktop the calling thread is on (`Default` on the person's screen).
    /// The fake Studio in the tests reports it, proving where a launch landed.
    pub fn current_desktop_name() -> Result<String, String> {
        let desk = unsafe { GetThreadDesktop(GetCurrentThreadId()) }.map_err(|e| format!("this thread's desktop: {e}"))?;
        let mut buf = [0u16; 256];
        let mut needed = 0u32;
        unsafe {
            GetUserObjectInformationW(
                HANDLE(desk.0),
                UOI_NAME,
                Some(buf.as_mut_ptr() as *mut _),
                (buf.len() * 2) as u32,
                Some(&mut needed),
            )
        }
        .map_err(|e| format!("this desktop's name: {e}"))?;
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Ok(String::from_utf16_lossy(&buf[..len]))
    }

    /// Whether `pid` owns a top-level window on the calling thread's desktop. Run from the
    /// person's desktop (gate serve in a terminal), true means the process is on their screen:
    /// a Studio they opened themselves, never one gate started (those are on the hidden desktop,
    /// and a window can't change desktops).
    pub fn has_window_on_this_desktop(pid: u32) -> bool {
        struct Search {
            pid: u32,
            found: bool,
        }
        unsafe extern "system" fn each(hwnd: HWND, lp: LPARAM) -> BOOL {
            let s = unsafe { &mut *(lp.0 as *mut Search) };
            let mut owner = 0u32;
            unsafe { GetWindowThreadProcessId(hwnd, Some(&mut owner)) };
            if owner == s.pid {
                s.found = true;
                return BOOL(0);
            }
            BOOL(1)
        }
        let mut s = Search { pid, found: false };
        // EnumWindows "fails" when the callback stops it early; `found` is the answer.
        let _ = unsafe { EnumWindows(Some(each), LPARAM(&mut s as *mut Search as isize)) };
        s.found
    }

    /// Kill one process by pid (an orphan from [`super::sweep_orphans`]).
    pub fn kill_pid(pid: u32) -> Result<(), String> {
        let h = open(pid, PROCESS_TERMINATE)?;
        unsafe { TerminateProcess(h.0, 1) }.map_err(|e| format!("kill process {pid}: {e}"))
    }

    /// 100 ns ticks since 1601 as a time.
    fn ticks_time(ticks: u64) -> std::time::SystemTime {
        const UNIX_EPOCH_TICKS: u64 = 116_444_736_000_000_000;
        let since = Duration::from_nanos(ticks.saturating_sub(UNIX_EPOCH_TICKS).saturating_mul(100));
        std::time::UNIX_EPOCH + since
    }

    /// When process `pid` started.
    pub fn process_created(pid: u32) -> Result<std::time::SystemTime, String> {
        let h = open(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
        created_ticks(h.0).map(ticks_time)
    }

    /// Whether process `pid` runs, and if so its executable and start time, through one handle.
    pub fn probe_pid(pid: u32) -> super::PidProbe {
        use super::PidProbe;
        let h = match unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) } {
            Ok(h) => Owned(h),
            Err(e) if e.code() == ERROR_INVALID_PARAMETER.to_hresult() => return PidProbe::Gone,
            Err(e) => return PidProbe::Unknown(format!("couldn't open process {pid}: {e}")),
        };
        let mut code = 0u32;
        if let Err(e) = unsafe { GetExitCodeProcess(h.0, &mut code) } {
            return PidProbe::Unknown(format!("couldn't read process {pid}'s state: {e}"));
        }
        if code != STILL_ACTIVE.0 as u32 {
            return PidProbe::Exited;
        }
        let mut buf = vec![0u16; 32768];
        let mut len = buf.len() as u32;
        if let Err(e) = unsafe { QueryFullProcessImageNameW(h.0, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len) } {
            return PidProbe::Unknown(format!("couldn't read process {pid}'s program: {e}"));
        }
        let image = PathBuf::from(String::from_utf16_lossy(&buf[..len as usize]));
        match created_ticks(h.0) {
            Ok(t) => PidProbe::Alive { image, started: ticks_time(t) },
            Err(e) => PidProbe::Unknown(format!("process {pid}: {e}")),
        }
    }

    /// This computer's names as a Studio lock file may give them (NetBIOS, then DNS host name).
    pub fn computer_names() -> Vec<String> {
        use windows::Win32::System::SystemInformation::{
            ComputerNameDnsHostname, ComputerNameNetBIOS, GetComputerNameExW, COMPUTER_NAME_FORMAT,
        };
        let get = |kind: COMPUTER_NAME_FORMAT| -> Option<String> {
            let mut buf = vec![0u16; 256];
            let mut len = buf.len() as u32;
            unsafe { GetComputerNameExW(kind, Some(PWSTR(buf.as_mut_ptr())), &mut len) }.ok()?;
            Some(String::from_utf16_lossy(&buf[..len as usize])).filter(|n| !n.is_empty())
        };
        let mut names: Vec<String> = [get(ComputerNameNetBIOS), get(ComputerNameDnsHostname), std::env::var("COMPUTERNAME").ok()]
            .into_iter()
            .flatten()
            .collect();
        names.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
        names
    }

    #[repr(C)]
    struct UnicodeString {
        length: u16,
        maximum_length: u16,
        buffer: *const u16,
    }

    /// A process's command line (`NtQueryInformationProcess` class 60,
    /// `ProcessCommandLineInformation`, Windows 8.1+). Needs only
    /// `PROCESS_QUERY_LIMITED_INFORMATION`, and no reading of the other process's memory.
    fn command_line_of(pid: u32) -> Result<String, String> {
        let h = open(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
        let mut words = 512usize; // u64 words
        loop {
            let mut buf = vec![0u64; words];
            let mut ret = 0u32;
            let status = unsafe {
                NtQueryInformationProcess(
                    h.0,
                    ProcessCommandLineInformation,
                    buf.as_mut_ptr() as *mut _,
                    (words * 8) as u32,
                    &mut ret,
                )
            };
            if status.is_ok() {
                let us = buf.as_ptr() as *const UnicodeString;
                return unsafe {
                    let n = (*us).length as usize / 2;
                    if n == 0 || (*us).buffer.is_null() {
                        return Ok(String::new());
                    }
                    Ok(String::from_utf16_lossy(std::slice::from_raw_parts((*us).buffer, n)))
                };
            }
            // STATUS_INFO_LENGTH_MISMATCH / BUFFER_TOO_SMALL / BUFFER_OVERFLOW: grow once to `ret`.
            let want = (ret as usize).div_ceil(8);
            if want > words && want < 1 << 20 {
                words = want;
                continue;
            }
            return Err(format!("command line of process {pid}: NTSTATUS {:#x}", status.0));
        }
    }

    /// (pid, command line) of every process whose exe file name is `exe_name`
    /// (case-insensitive). Processes gate can't open (another user's, elevated) are skipped.
    pub fn list_processes_named(exe_name: &str) -> Result<Vec<(u32, String)>, String> {
        Ok(pids_named(exe_name)?.into_iter().filter_map(|pid| command_line_of(pid).ok().map(|l| (pid, l))).collect())
    }

    /// The program path of process `pid`: `native` gives the kernel's form
    /// (`\Device\HarddiskVolume3\...`, what audio session identifiers hold), else the drive form.
    pub fn image_path(pid: u32, native: bool) -> Result<String, String> {
        use windows::Win32::System::Threading::PROCESS_NAME_NATIVE;
        let h = open(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
        let mut buf = vec![0u16; 32768];
        let mut len = buf.len() as u32;
        let form = if native { PROCESS_NAME_NATIVE } else { PROCESS_NAME_WIN32 };
        unsafe { QueryFullProcessImageNameW(h.0, form, PWSTR(buf.as_mut_ptr()), &mut len) }.map_err(|e| format!("couldn't read process {pid}'s program: {e}"))?;
        Ok(String::from_utf16_lossy(&buf[..len as usize]))
    }

    /// The program path of every running process named `exe_name`. Err when one of them can't
    /// be read (it could be running from anywhere), unless it has ended meanwhile.
    pub fn image_paths_named(exe_name: &str) -> Result<Vec<PathBuf>, String> {
        let mut out = vec![];
        for pid in pids_named(exe_name)? {
            match image_path(pid, false) {
                Ok(p) => out.push(PathBuf::from(p)),
                Err(_) if matches!(probe_pid(pid), super::PidProbe::Gone | super::PidProbe::Exited) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(out)
    }

    /// Pids of every running process whose image is `exe_name` (case-insensitive). Opens no
    /// process: a Toolhelp snapshot only.
    pub fn pids_named(exe_name: &str) -> Result<Vec<u32>, String> {
        let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }
            .map(Owned)
            .map_err(|e| format!("list processes: {e}"))?;
        let mut entry = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut out = vec![];
        // There is always a first process: an error here isn't an empty list.
        unsafe { Process32FirstW(snap.0, &mut entry) }.map_err(|e| format!("list processes: {e}"))?;
        let mut more = true;
        while more {
            let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
            let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
            if name.eq_ignore_ascii_case(exe_name) {
                out.push(entry.th32ProcessID);
            }
            more = unsafe { Process32NextW(snap.0, &mut entry) }.is_ok();
        }
        Ok(out)
    }
}

// ---------------------------------------------------------------------------------------------
// macOS: `runner/mac.rs`.

#[cfg(target_os = "macos")]
mod mac;

#[cfg(target_os = "macos")]
pub use mac::{
    adopt, current_desktop_name, free_ram_mb, has_window_on_this_desktop, kill_pid, launch, list_processes_named,
    memory_pressure, pids_named, priority_class, process_memory, set_holder_exe, wait_exit, StudioJob,
};

// ---------------------------------------------------------------------------------------------
// Neither: same API, every call says so.

#[cfg(not(any(windows, target_os = "macos")))]
pub use stub::{
    adopt, current_desktop_name, free_ram_mb, has_window_on_this_desktop, kill_pid, launch, list_processes_named,
    pids_named, priority_class, process_memory, wait_exit, StudioJob,
};

#[cfg(not(any(windows, target_os = "macos")))]
mod stub {
    use super::{CpuLimit, Handoff, LaunchOptions, ProcessMemory, NEEDS_WINDOWS};
    use std::time::Duration;

    /// Never constructed off Windows.
    #[derive(Debug)]
    pub struct StudioJob {
        never: std::convert::Infallible,
    }

    pub fn launch(_opts: &LaunchOptions) -> Result<StudioJob, String> {
        Err(NEEDS_WINDOWS.into())
    }

    impl StudioJob {
        pub fn pid(&self) -> u32 {
            match self.never {}
        }
        pub fn desktop(&self) -> &str {
            match self.never {}
        }
        pub fn processes(&self) -> Result<Vec<u32>, String> {
            match self.never {}
        }
        pub fn memory(&self) -> Result<Vec<ProcessMemory>, String> {
            match self.never {}
        }
        pub fn is_alive(&self) -> bool {
            match self.never {}
        }
        pub fn cpu_cap_percent(&self) -> Result<Option<u32>, String> {
            match self.never {}
        }
        pub fn set_cpu_cap(&self, _pct: u32) -> Result<(), String> {
            match self.never {}
        }
        pub fn set_cpu_weight(&self, _weight: u32) -> Result<(), String> {
            match self.never {}
        }
        pub fn set_cpu_limit(&self, _limit: Option<CpuLimit>) -> Result<(), String> {
            match self.never {}
        }
        pub fn cpu_weight(&self) -> Result<Option<u32>, String> {
            match self.never {}
        }
        pub fn cpu_time(&self) -> Result<Duration, String> {
            match self.never {}
        }
        pub fn exit_code(&self) -> Option<u32> {
            match self.never {}
        }
        pub fn exit_time(&self) -> Option<std::time::SystemTime> {
            match self.never {}
        }
        pub fn wait(&self, _timeout: Duration) -> Option<u32> {
            match self.never {}
        }
        pub fn kill(&self) -> Result<(), String> {
            match self.never {}
        }
        pub fn kill_process(&self, _pid: u32) -> Result<(), String> {
            match self.never {}
        }
        pub fn hand_off(&self) -> Result<Handoff, String> {
            match self.never {}
        }
        pub fn take_back(&self, _h: &Handoff) -> Result<(), String> {
            match self.never {}
        }
    }

    pub fn adopt(_h: &Handoff) -> Result<StudioJob, String> {
        Err(NEEDS_WINDOWS.into())
    }
    pub fn wait_exit(_pid: u32, _timeout: Duration) -> bool {
        true
    }

    pub fn process_memory(_pid: u32) -> Result<ProcessMemory, String> {
        Err(NEEDS_WINDOWS.into())
    }
    pub fn priority_class(_pid: u32) -> Result<u32, String> {
        Err(NEEDS_WINDOWS.into())
    }
    pub fn free_ram_mb() -> Result<u64, String> {
        Err(NEEDS_WINDOWS.into())
    }
    pub fn current_desktop_name() -> Result<String, String> {
        Err(NEEDS_WINDOWS.into())
    }
    pub fn kill_pid(_pid: u32) -> Result<(), String> {
        Err(NEEDS_WINDOWS.into())
    }
    pub fn has_window_on_this_desktop(_pid: u32) -> bool {
        false
    }
    pub fn list_processes_named(_exe_name: &str) -> Result<Vec<(u32, String)>, String> {
        Err(NEEDS_WINDOWS.into())
    }
    pub fn pids_named(_exe_name: &str) -> Result<Vec<u32>, String> {
        Err(NEEDS_WINDOWS.into())
    }
}

// ---------------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_crash_on_a_mac_is_named_and_a_plain_exit_is_not() {
        for sig in [4u32, 5, 6, 8, 10, 11] {
            assert!(crash_note(Some(128 + sig), true).is_some_and(|n| n.contains("quit unexpectedly")), "{sig}");
        }
        assert!(crash_note(None, true).is_some_and(|n| n.starts_with("it may have crashed")), "an unknown exit may be a crash, never said to be one");
        for code in [0u32, 1, 128 + 9, 128 + 15] {
            assert_eq!(crash_note(Some(code), true), None, "{code}");
        }
        assert_eq!(crash_note(Some(128 + 11), false), None, "only a Mac shows the dialog");
    }

    fn pm(pid: u32, private_mb: u64) -> ProcessMemory {
        ProcessMemory { pid, working_set_bytes: private_mb * MB, private_bytes: private_mb * MB }
    }

    fn copy(id: &str, seq: u64, interactive: bool, idle: u64, procs: &[(u32, u64)]) -> Running {
        Running {
            id: id.into(),
            started_seq: seq,
            interactive,
            idle_secs: idle,
            main_pid: procs[0].0,
            processes: procs.iter().map(|&(p, m)| pm(p, m)).collect(),
        }
    }

    #[test]
    fn finds_the_newest_studio_and_skips_folders_without_one() {
        let dir = std::env::temp_dir().join(format!("gate-runner-find-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let t0 = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        for (name, age) in [("version-old", 0u64), ("version-new", 600), ("version-mid", 300)] {
            let d = dir.join(name);
            std::fs::create_dir_all(&d).unwrap();
            let f = std::fs::File::create(d.join(STUDIO_EXE)).unwrap();
            f.set_modified(t0 + std::time::Duration::from_secs(age)).unwrap();
        }
        // A newer folder that has no Studio in it (an update half-done) is skipped.
        std::fs::create_dir_all(dir.join("version-empty")).unwrap();
        assert_eq!(find_studio(&dir).unwrap(), dir.join("version-new").join(STUDIO_EXE));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn no_studio_says_what_to_do() {
        let dir = std::env::temp_dir().join(format!("gate-runner-none-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let e = find_studio(&dir).unwrap_err();
        assert!(e.contains("no Roblox Studio found") && e.contains("Install Studio"), "{e}");
        std::fs::remove_dir_all(&dir).unwrap();
        let e = find_studio(&dir.join("missing")).unwrap_err();
        assert!(e.contains("can't read"), "{e}");
    }

    #[test]
    fn studio_arguments() {
        let f = Path::new(r"C:\Users\a b\.gate\copies\x\gate-x.rbxl");
        assert_eq!(interactive_args(f), vec![OsString::from(f)]);
        assert_eq!(
            edit_file_args(f),
            ["--task", "EditFile", "--localPlaceFile", f.to_str().unwrap()].map(OsString::from).to_vec()
        );
        let a = run_script_args(f, Path::new("boot.luau"), Path::new("out.log"));
        assert_eq!(
            a,
            [
                "--task",
                "RunScript",
                "--localPlaceFile",
                f.to_str().unwrap(),
                "--runScriptFile",
                "boot.luau",
                "--outputFile",
                "out.log",
                "--quitAfterExecution"
            ]
            .map(OsString::from)
            .to_vec()
        );
        let line = command_line(Path::new(r"C:\R\RobloxStudioBeta.exe"), &a);
        assert_eq!(
            line.to_str().unwrap(),
            r#""C:\R\RobloxStudioBeta.exe" --task RunScript --localPlaceFile "C:\Users\a b\.gate\copies\x\gate-x.rbxl" --runScriptFile boot.luau --outputFile out.log --quitAfterExecution"#
        );
    }

    #[test]
    fn quoting_follows_the_c_runtime_rules() {
        let q = |s: &str| quote_arg(OsStr::new(s)).into_string().unwrap();
        assert_eq!(q("plain"), "plain");
        assert_eq!(q(r"C:\a\b"), r"C:\a\b");
        assert_eq!(q(""), r#""""#);
        assert_eq!(q("a b"), r#""a b""#);
        assert_eq!(q(r"C:\a b\"), r#""C:\a b\\""#);
        assert_eq!(q(r#"say "hi""#), r#""say \"hi\"""#);
        assert_eq!(q(r#"a\"b c"#), r#""a\\\"b c""#);
    }

    #[test]
    fn cpu_cap_turns_a_budget_into_the_jobs_percent() {
        assert_eq!(cpu_cap(0), None);
        assert_eq!(cpu_cap(1), Some(1));
        assert_eq!(cpu_cap(12), Some(12));
        assert_eq!(cpu_cap(100), Some(100));
        assert_eq!(cpu_cap(250), Some(100));
        assert_eq!(LaunchOptions::new("x", vec![]).cpu_cap_percent, None, "the default budget has no hard cap");
    }

    #[test]
    fn cpu_limit_is_a_weight_unless_a_hard_cap_is_asked_for() {
        assert_eq!(cpu_limit(&Budget::default()), Some(CpuLimit::Weight(1)), "the default: lowest weight, no cap");
        let b = |cap, weight| Budget { cpu_cap_percent: cap, cpu_weight: weight, ..Budget::default() };
        assert_eq!(cpu_limit(&b(0, 9)), Some(CpuLimit::Weight(9)));
        assert_eq!(cpu_limit(&b(12, 1)), Some(CpuLimit::Cap(12)), "a hard cap wins over the weight");
        assert_eq!(cpu_limit(&b(250, 0)), Some(CpuLimit::Cap(100)));
        assert_eq!(cpu_limit(&b(0, 0)), None, "both 0: no limit at all");
    }

    /// The old floors (soft 4 GB), so the plans below read in round numbers.
    fn floors_4g() -> Budget {
        Budget { watchdog_floor_mb: 4096, hard_floor_mb: 2048, ..Budget::default() }
    }

    fn up(main_mb: u64, job_mb: u64) -> Measured {
        Measured { booting: false, main_mb, job_mb }
    }

    #[test]
    fn room_measures_running_studios_and_reserves_their_growth() {
        let b = Budget::default();
        // nothing running: the estimate, no reserve; 32 GB free - 8 GB kept = 24 GB = 5 Studios
        let r = room(&b, 32 * 1024, &[]);
        assert_eq!((r.per_studio_mb, r.measured_mb, r.reserve_mb, r.fit_ram), (4608, None, 0, 5));
        assert_eq!(r.fit_copies(&b, 0), 3, "maxStudios is the ceiling");
        assert_eq!(r.fit_copies(&b, 2), 1);
        // a Studio measured at 5 GB (the 12-05 test Studio) raises the size for everyone; a
        // smaller one below the estimate reserves what it will still grow into, and so does one
        // still booting (its few MB aren't a sample)
        let s = [up(5120, 5300), up(3800, 3800), Measured { booting: true, main_mb: 300, job_mb: 300 }];
        let r = room(&b, 32 * 1024, &s);
        assert_eq!((r.per_studio_mb, r.measured_mb, r.booting), (5120, Some(5120), 1));
        assert_eq!(r.reserve_mb, (5120 - 3800) + (5120 - 300));
        // 32768 - 6140 reserve - 8192 kept = 18436 = 3 Studios of 5120
        assert_eq!(r.fit_ram, 3);
        // the measured size only raises the estimate, never lowers it
        let r = room(&b, 32 * 1024, &[up(1000, 1000)]);
        assert_eq!((r.per_studio_mb, r.measured_mb, r.reserve_mb), (4608, Some(1000), 3608));
        // a multiplayer test's children count in the job but not as a Studio's size
        let r = room(&b, 32 * 1024, &[up(4000, 12_000)]);
        assert_eq!((r.per_studio_mb, r.reserve_mb), (4608, 0));
        // estimate and headroom 0 (tests): RAM never refuses
        let off = Budget { launch_estimate_mb: 0, min_free_after_launch_mb: 0, ..b };
        assert_eq!(admit_ram(&room(&off, 0, &[])), Ok(()));
    }

    #[test]
    fn admission_counts_slots_then_measured_memory() {
        let b = Budget::default();
        assert_eq!(admit(&b, 0, &room(&b, 32 * 1024, &[])), Ok(()));
        let e = admit(&b, 3, &room(&b, 32 * 1024, &[])).unwrap_err();
        assert_eq!(e.waiting_for, "slot");
        assert!(e.error.contains("3 of 3") && e.error.contains("gate studio down") && e.error.contains("ceiling"), "{}", e.error);
        // 8 GB must remain after a 4.5 GB launch: 12.5 GB free is just enough.
        assert_eq!(admit(&b, 1, &room(&b, 8 * 1024 + 4608, &[])), Ok(()));
        let e = admit(&b, 1, &room(&b, 8 * 1024 + 4607, &[])).unwrap_err();
        assert_eq!(e.waiting_for, "memory");
        assert!(e.error.contains("not enough free RAM") && e.error.contains("12799 MB free") && e.error.contains("1 MB short"), "{}", e.error);
        assert!(e.error.contains("--wait"), "{}", e.error);
        // the same free RAM with a 5 GB Studio up (grown already) asks for 5 GB, not 4.5
        let e = admit(&b, 1, &room(&b, 8 * 1024 + 4608, &[up(5120, 5120)])).unwrap_err();
        assert!(e.error.contains("about 5120 MB") && e.error.contains("512 MB short"), "{}", e.error);
        // Studios that will still grow hold their growth; one still booting says so
        let s = [Measured { booting: true, main_mb: 108, job_mb: 108 }];
        let e = admit_ram(&room(&b, 8 * 1024 + 4608, &s)).unwrap_err();
        assert!(e.error.contains("4500 MB of it held") && e.error.contains("1 still booting"), "{}", e.error);
        assert_eq!(admit_ram(&room(&b, 8 * 1024 + 4608 + 4500, &s)), Ok(()));
        // a gate test Studio: RAM only, no slot
        assert_eq!(admit_ram(&room(&b, 32 * 1024, &[])), Ok(()));
        assert!(admit_ram(&room(&b, 1000, &[])).unwrap_err().error.contains("not enough free RAM"));
    }

    #[test]
    fn watchdog_does_nothing_above_the_floor() {
        let b = Budget::default();
        let r = [copy("a", 1, true, 9999, &[(10, 3000), (11, 2000)])];
        assert_eq!(watchdog(&b, 6144, &r), WatchdogPlan { stops: vec![], freed_mb: 0, still_short_mb: 0, critical: false });
    }

    #[test]
    fn watchdog_stops_idle_copies_first_longest_idle_first() {
        let b = floors_4g();
        let r = [
            copy("busy", 1, true, 5, &[(10, 3000), (11, 2000)]),
            copy("idle-short", 2, true, 200, &[(20, 1500)]),
            copy("idle-long", 3, true, 900, &[(30, 1500)]),
            copy("test", 4, false, 9999, &[(40, 2500)]),
        ];
        // 3000 MB free: 1096 short. The longest-idle copy covers it.
        let p = watchdog(&b, 3000, &r);
        assert_eq!(p.stops.len(), 1);
        assert!(matches!(&p.stops[0], Stop::Studio { id, reason } if id == "idle-long" && reason.contains("low RAM")));
        assert_eq!((p.freed_mb, p.still_short_mb, p.critical), (1500, 0, false));
        // 1000 MB free: 3096 short. Both idle copies (3000), then the newest launch with
        // children: "test" has none, "busy" gives its child 11. Its Edit Studio (10) lives, and
        // the test Studio too: the hard floor's 1048 MB were covered before.
        let p = watchdog(&b, 1000, &r);
        assert_eq!(ids(&p), ["studio:idle-long", "studio:idle-short", "children:busy:[11]"]);
        assert_eq!((p.freed_mb, p.still_short_mb), (5000, 0));
    }

    fn ids(p: &WatchdogPlan) -> Vec<String> {
        p.stops
            .iter()
            .map(|s| match s {
                Stop::Studio { id, .. } => format!("studio:{id}"),
                Stop::Children { id, pids, .. } => format!("children:{id}:{pids:?}"),
            })
            .collect()
    }

    #[test]
    fn watchdog_kills_children_of_the_newest_launch_first_and_never_an_active_edit_studio() {
        let b = floors_4g();
        let r = [
            copy("old", 1, true, 0, &[(10, 3000), (11, 2000), (12, 2000)]),
            copy("new", 2, true, 0, &[(20, 3000), (21, 1000), (22, 1000)]),
        ];
        let p = watchdog(&b, 3000, &r);
        assert_eq!(
            p.stops,
            vec![Stop::Children { id: "new".into(), pids: vec![21, 22], reason: p.stops[0].reason().into() }]
        );
        // Far short: every child goes, no Edit Studio does, and the shortfall is reported.
        let p = watchdog(&b, 0, &r);
        assert_eq!(p.stops.len(), 2);
        assert!(p.stops.iter().all(|s| matches!(s, Stop::Children { .. })));
        assert_eq!((p.freed_mb, p.still_short_mb), (6000, 0));
        let p = watchdog(&Budget { watchdog_floor_mb: 10_000, ..b }, 0, &r);
        assert_eq!((p.freed_mb, p.still_short_mb, p.critical), (6000, 4000, false));
    }

    /// The 12-05 incident: every copy in use and a gate test Studio up, free RAM falling. Below
    /// the soft floor nothing may go; below the hard floor the newest test Studio goes first;
    /// still short with only copies in use left: critical, and nothing more stopped.
    #[test]
    fn below_the_hard_floor_the_newest_test_studio_goes_and_copies_in_use_never_do() {
        let b = Budget::default(); // soft 6 GB, hard 4 GB
        let r = [
            copy("a", 1, true, 0, &[(10, 4000)]),
            copy("test-old", 2, false, 0, &[(20, 5000)]),
            copy("b", 3, true, 0, &[(30, 4000)]),
            copy("test-new", 4, false, 0, &[(40, 5000)]),
        ];
        // below the soft floor only: every copy is in use and tests aren't fair game yet
        let p = watchdog(&b, 5000, &r);
        assert!(p.stops.is_empty());
        assert_eq!((p.still_short_mb, p.critical), (1144, false));
        // below the hard floor: the newest test Studio, and that covers the hard floor
        let p = watchdog(&b, 3000, &r);
        assert_eq!(ids(&p), ["studio:test-new"]);
        assert!(p.stops[0].reason().contains("hard floor"), "{:?}", p.stops);
        assert_eq!((p.freed_mb, p.still_short_mb, p.critical), (5000, 0, false));
        // far below: both test Studios, newest first; copies in use stay; still critical
        let r2 = [
            copy("a", 1, true, 0, &[(10, 4000)]),
            copy("test-old", 2, false, 0, &[(20, 1000)]),
            copy("test-new", 4, false, 0, &[(40, 1000)]),
        ];
        let p = watchdog(&b, 500, &r2);
        assert_eq!(ids(&p), ["studio:test-new", "studio:test-old"]);
        assert_eq!((p.freed_mb, p.still_short_mb, p.critical), (2000, 3644, true));
        // a hard floor above the soft one is capped at it
        let p = watchdog(&Budget { hard_floor_mb: 50_000, ..b }, 6000, &r2);
        assert_eq!(ids(&p), ["studio:test-new"]);
        // a test Studio whose children were killed already counts only its own process
        let r3 = [copy("test-mp", 1, false, 0, &[(50, 1000), (51, 1000)])];
        let p = watchdog(&b, 1000, &r3);
        assert_eq!(ids(&p), ["children:test-mp:[51]", "studio:test-mp"]);
        assert_eq!(p.freed_mb, 2000);
    }

    impl Stop {
        fn reason(&self) -> &str {
            match self {
                Stop::Studio { reason, .. } | Stop::Children { reason, .. } => reason,
            }
        }
    }

    #[test]
    fn gate_place_files_in_command_lines() {
        let g = |s: &str| gate_place_file(s);
        assert_eq!(
            g(r#""C:\R\RobloxStudioBeta.exe" "C:\Users\me\.gate\copies\boxes-7\gate-boxes-7.rbxl""#).as_deref(),
            Some("gate-boxes-7.rbxl")
        );
        assert_eq!(
            g(r"RobloxStudioBeta.exe --task RunScript --localPlaceFile C:\t\GATE-test-12.RBXL --quitAfterExecution")
                .as_deref(),
            Some("GATE-test-12.RBXL")
        );
        assert_eq!(g("RobloxStudioBeta.exe --localPlaceFile=/tmp/gate-x.rbxl").as_deref(), Some("gate-x.rbxl"));
        assert_eq!(g(r#"RobloxStudioBeta.exe "C:\work\Boxes Inc.rbxl""#), None);
        assert_eq!(g(r"RobloxStudioBeta.exe C:\work\mygate-x.rbxl"), None);
        assert_eq!(g(r"RobloxStudioBeta.exe C:\work\gate-x.rbxlx"), None);
        assert_eq!(g(r"RobloxStudioBeta.exe C:\work\gate-.rbxl"), None);
        assert_eq!(g("RobloxStudioBeta.exe -protocolString roblox-studio:1+task:EditPlace"), None);
        // The first gate file wins when a non-gate one comes before it.
        assert_eq!(g(r"x C:\a\b.rbxl C:\a\gate-y.rbxl").as_deref(), Some("gate-y.rbxl"));
    }

    #[test]
    fn orphans_are_gate_files_not_held() {
        let procs = vec![
            (1, r#""RobloxStudioBeta.exe" "C:\x\gate-a.rbxl""#.to_string()),
            (2, r#""RobloxStudioBeta.exe" "C:\x\gate-b.rbxl""#.to_string()),
            (3, r#""RobloxStudioBeta.exe" "C:\work\Boxes.rbxl""#.to_string()),
            (4, r#""RobloxStudioBeta.exe""#.to_string()),
        ];
        let o = orphan_candidates(&procs, &[2]);
        assert_eq!(o.len(), 1);
        assert_eq!((o[0].pid, o[0].file.as_str()), (1, "gate-a.rbxl"));
    }

    #[test]
    fn private_desktops_only() {
        assert!(check_desktop_name("gate-studio").is_ok());
        for bad in ["", "Default", "default", "Winlogon", r"WinSta0\gate"] {
            assert!(check_desktop_name(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn mac_budget_follows_ram_and_keeps_the_floor_order() {
        let floors = |gb: u64| {
            let b = Budget::for_mac(gb * 1024);
            (b.min_free_after_launch_mb, b.watchdog_floor_mb, b.hard_floor_mb)
        };
        assert_eq!(floors(8), (2048, 1536, 1024), "never under 2 GB");
        assert_eq!(floors(16), (2048, 1536, 1024));
        assert_eq!(floors(32), (4096, 3072, 2048));
        assert_eq!(floors(64), (8192, 6144, 4096));
        assert_eq!(floors(128), floors(64), "never over 8 GB");
        assert_eq!(Budget::for_mac(64 * 1024), Budget::default(), "a big Mac gets the Windows defaults");
        for gb in [8, 16, 32, 64] {
            let b = Budget::for_mac(gb * 1024);
            // budget.json is checked against these floors: they must pass that check themselves
            crate::studios::apply_budget(&mut b.clone(), &serde_json::json!({})).unwrap();
        }
        // 16 GB: a first Studio starts with 6.5 GB free, not one MB less
        let b = Budget::for_mac(16 * 1024);
        assert!(admit_ram(&room(&b, 6656, &[])).is_ok());
        assert!(admit_ram(&room(&b, 6655, &[])).is_err());
    }

    #[cfg(not(any(windows, target_os = "macos")))]
    #[test]
    fn off_windows_every_call_says_windows() {
        let e = launch(&LaunchOptions::new("/bin/true", vec![])).unwrap_err();
        assert!(e.contains("need Windows"), "{e}");
        assert!(free_ram_mb().unwrap_err().contains("need Windows"));
        assert!(sweep_orphans(&[]).unwrap_err().contains("need Windows"));
        assert!(default_versions_root().unwrap_err().contains("need Windows"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_mac_launch_needs_a_record_folder() {
        let e = launch(&LaunchOptions::new("/usr/bin/true", vec![])).unwrap_err();
        assert!(e.contains("folder to record it in"), "{e}");
    }

    // ---- the queue and idle reclaim (design shared-studios.md, "Built: queue and idle reclaim")

    use crate::queue::Need;

    /// A room with `fit` Studios of 4000 MB free and nothing reserved.
    fn qroom(fit: usize) -> Room {
        Room { free_mb: fit as u64 * 4000, per_studio_mb: 4000, measured_mb: None, reserve_mb: 0, booting: 0, keep_free_mb: 0, fit_ram: fit }
    }

    fn qbudget() -> Budget {
        Budget { max_studios: 3, min_free_after_launch_mb: 0, launch_estimate_mb: 4000, ..Budget::default() }
    }

    fn admit_w(w: &'static str) -> QueueVerdict {
        QueueVerdict::Wait { waiting_for: w }
    }

    #[test]
    fn queue_admits_in_order_and_nothing_passes_a_memory_blocked_waiter() {
        let b = qbudget();
        // 2 held, RAM for 1: the first copy starts, everything behind waits for memory
        assert_eq!(admit_queue(&b, 2, &qroom(1), &[Need::Copy, Need::Test, Need::Copy]), vec![QueueVerdict::Admit, admit_w("memory"), admit_w("memory")]);
        // table row 3: 2 held, RAM for 1, Test B then Copy A: B starts, A waits for memory
        assert_eq!(admit_queue(&b, 2, &qroom(1), &[Need::Test, Need::Copy]), vec![QueueVerdict::Admit, admit_w("memory")]);
        // row 4: 2 held, no RAM: A waits for memory
        assert_eq!(admit_queue(&b, 2, &qroom(0), &[Need::Copy]), vec![admit_w("memory")]);
        // a memory-blocked test holds back a later test that would fit nowhere either
        assert_eq!(admit_queue(&b, 0, &qroom(0), &[Need::Test, Need::Test]), vec![admit_w("memory"), admit_w("memory")]);
        // row 5: 2 held, RAM for 2, A in line then a no-wait request C judged after it: both start
        assert_eq!(admit_queue(&b, 2, &qroom(2), &[Need::Copy, Need::Test]), vec![QueueVerdict::Admit, QueueVerdict::Admit]);
    }

    #[test]
    fn queue_lets_a_later_test_use_ram_a_slot_blocked_copy_cant() {
        let b = qbudget();
        // row 1: 3 held, RAM for 1, Copy A then Test B: A waits for a slot, B starts
        assert_eq!(admit_queue(&b, 3, &qroom(1), &[Need::Copy, Need::Test]), vec![admit_w("slot"), QueueVerdict::Admit]);
        // row 2: 3 held, no RAM: A waits for a slot, B for memory
        assert_eq!(admit_queue(&b, 3, &qroom(0), &[Need::Copy, Need::Test]), vec![admit_w("slot"), admit_w("memory")]);
        // row 6: a no-wait gate test behind a slot-blocked copy starts
        assert_eq!(admit_queue(&b, 3, &qroom(1), &[Need::Copy, Need::Test])[1], QueueVerdict::Admit);
        // but a later copy never passes the slot-blocked one
        assert_eq!(admit_queue(&b, 3, &qroom(5), &[Need::Copy, Need::Copy]), vec![admit_w("slot"), admit_w("slot")]);
    }

    #[test]
    fn a_slot_freed_by_a_stop_goes_to_the_copy_first_in_line() {
        let b = qbudget();
        // row 7: 2 held (a reclaim freed one), RAM for 1: A starts, C waits for a slot
        assert_eq!(admit_queue(&b, 2, &qroom(1), &[Need::Copy, Need::Copy]), vec![QueueVerdict::Admit, admit_w("slot")]);
        // a test behind both gets nothing: A took the RAM
        assert_eq!(admit_queue(&b, 2, &qroom(1), &[Need::Copy, Need::Copy, Need::Test]), vec![QueueVerdict::Admit, admit_w("slot"), admit_w("memory")]);
        // the freed RAM is less than one Studio: A is memory-blocked at the head, nothing passes
        assert_eq!(admit_queue(&b, 2, &qroom(0), &[Need::Copy, Need::Test]), vec![admit_w("memory"), admit_w("memory")]);
    }

    #[test]
    fn queue_of_one_admits_exactly_as_admit_does() {
        let mut b = qbudget();
        for held in 0..=4 {
            for fit in 0..=2 {
                let r = qroom(fit);
                let one = admit_queue(&b, held, &r, &[Need::Copy])[0];
                match admit(&b, held, &r) {
                    Ok(()) => assert_eq!(one, QueueVerdict::Admit, "{held} {fit}"),
                    Err(e) => assert_eq!(one, admit_w(e.waiting_for), "{held} {fit}"),
                }
                let t = admit_queue(&b, held, &r, &[Need::Test])[0];
                match admit_ram(&r) {
                    Ok(()) => assert_eq!(t, QueueVerdict::Admit),
                    Err(e) => assert_eq!(t, admit_w(e.waiting_for)),
                }
            }
        }
        // the RAM check off (both 0, nothing measured): admit admits, so does the queue, however full
        b.launch_estimate_mb = 0;
        let off = room(&b, 0, &[]);
        assert!(admit_ram(&off).is_ok());
        assert_eq!(admit_queue(&b, 0, &off, &[Need::Test, Need::Test, Need::Copy]), vec![QueueVerdict::Admit; 3]);
        // a Studio priced at nothing still needs the RAM gate keeps free, as in admit_ram
        let short = Room { keep_free_mb: 8192, ..room(&b, 0, &[]) };
        let short = Room { free_mb: 1024, ..short };
        assert!(admit_ram(&short).is_err());
        assert_eq!(admit_queue(&b, 0, &short, &[Need::Test])[0], admit_w("memory"));
    }

    #[test]
    fn a_request_without_a_place_in_line_is_judged_behind_everyone() {
        let b = qbudget();
        // 1 held, RAM for 1, A waits in line: a no-wait copy C is judged after A and is refused
        let v = admit_queue(&b, 1, &qroom(1), &[Need::Copy, Need::Copy]);
        assert_eq!(v, vec![QueueVerdict::Admit, admit_w("memory")]);
        // with nobody in line it would have started
        assert_eq!(admit_queue(&b, 1, &qroom(1), &[Need::Copy]), vec![QueueVerdict::Admit]);
    }

    /// Limits in the same units as the tests' numbers (the defaults are in ms).
    fn qcfg() -> ReclaimLimits {
        ReclaimLimits { linger_ms: 90, play_idle_ms: 900, world_quiet_ms: 600 }
    }

    fn idle(id: &str, seq: u64, idle_ms: u64) -> Idle {
        Idle { id: id.into(), seq, idle_ms, worked_ms: idle_ms, playing: false, test_processes: 0, world_ms: None, job_mb: 4000, reserve_mb: 0 }
    }

    #[test]
    fn reclaim_picks_the_longest_idle_copy_even_the_requesters_own() {
        let (b, cfg) = (qbudget(), qcfg());
        // 3 held, waiting for a slot; "mine" is the requester's own copy and the longest idle
        let held = [idle("a", 1, 100), idle("mine", 2, 400), idle("c", 3, 200)];
        assert_eq!(reclaim(&cfg, &b, 3, &qroom(0), Need::Copy, "slot", &held), ["mine"]);
        // equal idle: the older launch
        let held = [idle("new", 5, 300), idle("old", 1, 300)];
        assert_eq!(reclaim(&cfg, &b, 3, &qroom(0), Need::Copy, "slot", &held), ["old"]);
        // a gate test waiting for memory: two victims make room for one Studio
        let r = Room { free_mb: 2000, per_studio_mb: 4000, measured_mb: None, reserve_mb: 0, booting: 0, keep_free_mb: 3000, fit_ram: 0 };
        let held = [idle("a", 1, 100), idle("b", 2, 400), idle("c", 3, 200)];
        assert_eq!(reclaim(&cfg, &b, 3, &r, Need::Test, "memory", &held), ["b", "c"]);
        // a sign-in wait isn't helped by a stop; reclaim off is off
        assert!(reclaim(&cfg, &b, 3, &qroom(0), Need::Copy, "sign-in", &held).is_empty());
        let off = ReclaimLimits { linger_ms: 0, ..cfg };
        assert!(reclaim(&off, &b, 3, &qroom(0), Need::Copy, "slot", &held).is_empty());
    }

    #[test]
    fn reclaim_skips_plays_multiplayer_tests_world_work_and_fresh_activity() {
        let (b, cfg) = (qbudget(), qcfg());
        let fresh = idle("fresh", 1, 30);
        let playing = Idle { playing: true, idle_ms: 0, worked_ms: 500, ..idle("playing", 2, 500) };
        let multi = Idle { test_processes: 2, ..idle("multi", 3, 900) };
        let world = Idle { world_ms: Some(120), ..idle("world", 4, 900) };
        let ok = Idle { world_ms: Some(700), ..idle("ok", 5, 95) };
        let held = [fresh, playing, multi, world, ok];
        assert_eq!(reclaim(&cfg, &b, 3, &qroom(0), Need::Copy, "slot", &held), ["ok"]);
        assert!(reclaim(&cfg, &b, 3, &qroom(0), Need::Copy, "slot", &held[..4]).is_empty());
    }

    #[test]
    fn a_play_with_no_work_for_the_play_limit_counts_idle() {
        let cfg = qcfg();
        let mut p = Idle { playing: true, idle_ms: 0, worked_ms: 899, ..idle("p", 1, 0) };
        assert!(!reclaimable(&cfg, &p));
        p.worked_ms = 900;
        assert!(reclaimable(&cfg, &p));
        assert_eq!(reclaim(&cfg, &qbudget(), 3, &qroom(0), Need::Copy, "slot", &[p, idle("q", 2, 100)]), ["p"], "worked time ranks a stale play");
    }

    #[test]
    fn reclaim_stops_nothing_that_wouldnt_make_room() {
        let (b, cfg) = (qbudget(), qcfg());
        // other programs hold the RAM: even stopping every idle copy leaves too little
        let r = Room { free_mb: 500, per_studio_mb: 4000, measured_mb: None, reserve_mb: 0, booting: 0, keep_free_mb: 8000, fit_ram: 0 };
        let held = [idle("a", 1, 400), idle("b", 2, 300)];
        assert!(reclaim(&cfg, &b, 2, &r, Need::Copy, "memory", &held).is_empty());
        assert!(reclaim(&cfg, &b, 3, &r, Need::Copy, "slot", &held).is_empty(), "a slot alone isn't enough when RAM still won't fit");
        // what a stopped copy would still have grown into counts as freed too
        let r = Room { free_mb: 3000, per_studio_mb: 4000, measured_mb: None, reserve_mb: 3000, booting: 1, keep_free_mb: 0, fit_ram: 0 };
        let grown = [Idle { job_mb: 1000, reserve_mb: 3000, ..idle("a", 1, 400) }];
        assert_eq!(reclaim(&cfg, &b, 3, &r, Need::Copy, "slot", &grown), ["a"]);
    }
}

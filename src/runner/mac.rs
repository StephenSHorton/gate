//! The runner on macOS: `gate_mac` in gate's types (design `docs/design/mac-studios.md`). Each
//! Studio has a holder process (`gate __hold`) that does what a job object does on Windows.

use super::{Handoff, LaunchOptions, ProcessMemory, MB};
use gate_mac::app_copy::{self, Prepared};
use gate_mac::job::{self, Job, Launch};
use gate_mac::route;
use gate_mac::record::Id;
use gate_mac::sys;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime};

const NOT_ON_A_MAC: &str = "gate doesn't do that on a Mac";

static HOLDER: OnceLock<PathBuf> = OnceLock::new();

/// Tests that run the supervisor in their own process: the gate program that holds Studios.
#[doc(hidden)]
pub fn set_holder_exe(exe: impl Into<PathBuf>) {
    let _ = HOLDER.set(exe.into());
}

/// A hidden Studio. Dropping it ends the Studio, unless it was handed off.
#[derive(Debug)]
pub struct StudioJob {
    job: Job,
    desktop: String,
}

fn holder_exe() -> Result<PathBuf, String> {
    match HOLDER.get() {
        Some(p) => Ok(p.clone()),
        None => std::env::current_exe().map_err(|e| format!("gate can't find its own program: {e}")),
    }
}

/// How long a Studio from a refused copy may take to die.
const STOP_LIMIT: Duration = Duration::from_secs(10);

pub fn launch(opts: &LaunchOptions) -> Result<StudioJob, String> {
    let holder = holder_exe()?;
    let arg = |a: &std::ffi::OsString| a.clone().into_string().map_err(|a| format!("{a:?} isn't text Studio can be given"));
    let copy = app_copy_of(opts)?;
    let job = job::launch(&Launch {
        exe: copy.as_ref().map_or_else(|| opts.exe.clone(), |(p, _)| p.exe.clone()),
        args: opts.args.iter().map(arg).collect::<Result<_, _>>()?,
        cwd: opts.cwd.clone(),
        record_dir: opts.record_dir.clone(),
        copy: opts.copy.clone(),
        file: opts.file.clone(),
        memory_cap_mb: opts.process_memory_cap_mb,
        route: None,
        holder,
        version: env!("CARGO_PKG_VERSION").into(),
    })?;
    if let Some((p, real)) = &copy {
        let root = p.dir.parent().unwrap_or(&p.dir);
        let mut stop = || {
            job.kill()?;
            job.wait(STOP_LIMIT);
            if job.is_alive() { Err(format!("Studio {} didn't end", job.pid())) } else { Ok(()) }
        };
        match app_copy::confirm(real, p, root, app_copy::REGISTER_LIMIT, &mut stop) {
            Ok(None) => {}
            Ok(Some(line)) => eprintln!("{line}"),
            Err(e) => {
                let _ = stop();
                return Err(e);
            }
        }
    }
    Ok(StudioJob { job, desktop: opts.desktop.clone() })
}

/// A Studio inside an app is started from gate's own copy of that app (design sections 20, 21),
/// so the person's opens don't go to it. An app that isn't Studio is refused before anything is
/// copied; `job::launch` refuses any Studio that isn't in a copy (`route::check`).
fn app_copy_of(opts: &LaunchOptions) -> Result<Option<(Prepared, app_copy::Real)>, String> {
    let exe = opts.exe.canonicalize().unwrap_or_else(|_| opts.exe.clone());
    let Some(bundle) = route::app_of(&exe) else { return Ok(None) };
    if route::is_gate_copy(&bundle) {
        return Err(format!("{} is gate's own copy of Studio: point at the installed app, and gate starts its copy", bundle.display()));
    }
    app_copy::check_studio(&bundle)?;
    let records = opts.record_dir.clone().ok_or("gate starts no Studio without a folder to record it in")?;
    let home = records.parent().ok_or("the record folder has no parent")?;
    let real = app_copy::Real { records: records.clone(), asker: Some(holder_exe()?) };
    let p = app_copy::prepare(&real, &bundle, &exe, &app_copy::root(home))?;
    Ok(Some((p, real)))
}

/// A Mac Studio is found through its record folder: [`super::adopt_in`].
pub fn adopt(_h: &Handoff) -> Result<StudioJob, String> {
    Err("a Studio on a Mac can only be taken over through its record folder".into())
}

pub fn adopt_from(h: &Handoff, record_dir: &Path) -> Result<StudioJob, String> {
    let job = job::adopt(record_dir, Id { pid: h.pid, created: h.created })?;
    Ok(StudioJob { job, desktop: h.desktop.clone() })
}

fn memory_of(pid: u32, bytes: u64) -> ProcessMemory {
    ProcessMemory { pid, working_set_bytes: bytes, private_bytes: bytes }
}

impl StudioJob {
    pub fn pid(&self) -> u32 {
        self.job.pid()
    }
    pub fn desktop(&self) -> &str {
        &self.desktop
    }
    /// The key of its record.
    pub fn key(&self) -> &str {
        self.job.key()
    }
    /// How often its window showed: while it started, and after.
    pub fn shown(&self) -> (u32, u32) {
        self.job.shown()
    }
    /// Another Studio seen under it, which gate leaves alone.
    pub fn another(&self) -> Option<u32> {
        self.job.another()
    }
    /// Why its holder killed it, if it did on its own account.
    pub fn ended_why(&self) -> Option<String> {
        self.job.ended_why()
    }
    /// As of the holder's last look, up to half a second ago.
    pub fn processes(&self) -> Result<Vec<u32>, String> {
        Ok(self.job.processes())
    }
    pub fn memory(&self) -> Result<Vec<ProcessMemory>, String> {
        Ok(self.job.memory().into_iter().map(|(pid, bytes)| memory_of(pid, bytes)).collect())
    }
    pub fn is_alive(&self) -> bool {
        self.job.is_alive()
    }
    /// macOS has no CPU cap: Studio only runs at a lower priority.
    pub fn cpu_cap_percent(&self) -> Result<Option<u32>, String> {
        Ok(None)
    }
    /// Does nothing (see [`StudioJob::cpu_cap_percent`]).
    pub fn set_cpu_cap(&self, _pct: u32) -> Result<(), String> {
        Ok(())
    }
    /// macOS has no CPU weight either.
    pub fn cpu_weight(&self) -> Result<Option<u32>, String> {
        Ok(None)
    }
    /// Does nothing (see [`StudioJob::cpu_weight`]).
    pub fn set_cpu_weight(&self, _weight: u32) -> Result<(), String> {
        Ok(())
    }
    /// Does nothing (see [`StudioJob::cpu_cap_percent`]).
    pub fn set_cpu_limit(&self, _limit: Option<super::CpuLimit>) -> Result<(), String> {
        Ok(())
    }
    /// Of the processes that still run.
    pub fn cpu_time(&self) -> Result<Duration, String> {
        Ok(self.job.cpu_time())
    }
    pub fn exit_code(&self) -> Option<u32> {
        self.job.exit_code()
    }
    pub fn exit_time(&self) -> Option<SystemTime> {
        self.job.exit_time()
    }
    pub fn wait(&self, timeout: Duration) -> Option<u32> {
        self.job.wait(timeout)
    }
    pub fn kill(&self) -> Result<(), String> {
        self.job.kill()
    }
    pub fn kill_process(&self, pid: u32) -> Result<(), String> {
        self.job.kill_process(pid)
    }
    pub fn hand_off(&self) -> Result<Handoff, String> {
        self.job.hand_off()?;
        Ok(Handoff { pid: self.job.pid(), created: self.job.created(), job_handle: 0, desktop: self.desktop.clone() })
    }
    pub fn take_back(&self, _h: &Handoff) -> Result<(), String> {
        self.job.take_back()
    }
}

pub fn wait_exit(pid: u32, timeout: Duration) -> bool {
    sys::wait_exit(pid, timeout)
}

pub fn process_memory(pid: u32) -> Result<ProcessMemory, String> {
    sys::footprint(pid).map(|b| memory_of(pid, b)).ok_or_else(|| format!("gate can't read the memory of process {pid}"))
}

pub fn free_ram_mb() -> Result<u64, String> {
    Ok(sys::free_ram_bytes()? / MB)
}

pub fn total_ram_mb() -> Option<u64> {
    Some(sys::total_ram_bytes()? / MB)
}

pub fn memory_pressure() -> bool {
    !sys::pressure_normal()
}

pub fn priority_class(_pid: u32) -> Result<u32, String> {
    Err(NOT_ON_A_MAC.into())
}

pub fn current_desktop_name() -> Result<String, String> {
    Err(NOT_ON_A_MAC.into())
}

/// Always refused: on a Mac only a Studio that a record proves gate's is ended
/// (`gate_mac::sweep`).
pub fn kill_pid(_pid: u32) -> Result<(), String> {
    Err(NOT_ON_A_MAC.into())
}

/// Always true, so that nothing that asks before a kill ever kills.
pub fn has_window_on_this_desktop(_pid: u32) -> bool {
    true
}

/// The arguments are joined with spaces, unquoted: callers only search the text. Processes whose
/// arguments can't be read are left out.
pub fn list_processes_named(exe_name: &str) -> Result<Vec<(u32, String)>, String> {
    let all = sys::list_named(exe_name)?.into_iter();
    Ok(all.filter(|(_, args)| !args.is_empty()).map(|(pid, args)| (pid, args.join(" "))).collect())
}

pub fn pids_named(exe_name: &str) -> Result<Vec<u32>, String> {
    sys::pids_named(exe_name)
}

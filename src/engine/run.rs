//! Spawning r-engine: `--version` (cached), and one `run --batch -` per `gate test --tier
//! engine`, with the jobs on stdin, progress from stderr and the results line from stdout.
//! No console window and below-normal priority (both Windows only: elsewhere r-engine runs at
//! normal priority, with no CPU limit on the worker count), gate's own state folder, never `--service` (no
//! daemon, no listener, nothing left running); r-engine's parent watch ends it if gate dies, and
//! on Windows a job object (kill on close) ends it and every helper it started even with that
//! watch off. Workers come from machine-wide slots ([`take_slots`]), so several `gate test
//! --tier engine` runs at once share [`super::MACHINE_SLOTS`].

use serde_json::{json, Value};
use std::io::{BufRead, Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

fn command(exe: &Path) -> Command {
    let mut c = Command::new(exe);
    // an allow-list: no inherited R_ENGINE_* / R_INTERFACE_* setting changes how gate's jobs run
    // or end (R_ENGINE_PARENT_WATCH=0, R_ENGINE_ASSET_WORKER, clocks, profiles, caches); gate
    // sets the state folder itself
    for (k, _) in std::env::vars_os() {
        if super::scrubbed(&k.to_string_lossy()) {
            c.env_remove(k);
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS
        c.creation_flags(0x0800_0000 | 0x0000_4000);
    }
    c
}

/// `r-engine --version`'s output, cached in `<gate home>/engine/version.json` by path, size and
/// modified time (a process start is the expensive part on a busy PC).
pub fn version_text(exe: &Path, gate_home: &Path) -> Result<String, String> {
    let meta = std::fs::metadata(exe).map_err(|e| format!("{}: {e}", exe.display()))?;
    let mtime = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis() as u64).unwrap_or(0);
    let key = json!({"path": exe.to_string_lossy(), "size": meta.len(), "mtime": mtime});
    let cache = gate_home.join("engine").join("version.json");
    if let Some(v) = std::fs::read(&cache).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()) {
        if v["key"] == key {
            if let Some(t) = v["text"].as_str() {
                return Ok(t.to_string());
            }
        }
    }
    let mut limit = Duration::from_secs(VERSION_SECS);
    // tests shrink it (debug builds only)
    if cfg!(debug_assertions) {
        if let Some(s) = std::env::var("GATE_RENGINE_VERSION_SECS").ok().and_then(|s| s.parse().ok()) {
            limit = Duration::from_secs(s);
        }
    }
    let (status, out, err) = run_bounded(command(exe).arg("--version"), limit).map_err(|e| format!("run {} --version: {e}", exe.display()))?;
    let text = String::from_utf8_lossy(&out).trim().to_string();
    if !status.success() {
        return Err(format!("{} --version failed ({status}): {}", exe.display(), String::from_utf8_lossy(&err).trim()));
    }
    if super::parse_version(&text).is_some() {
        let _ = std::fs::create_dir_all(cache.parent().unwrap());
        let _ = std::fs::write(&cache, json!({"key": key, "text": text}).to_string());
    }
    Ok(text)
}

/// How long `r-engine --version` may take before gate stops it.
pub const VERSION_SECS: u64 = 15;

/// Runs `c` to the end with no stdin, at most `limit`; past it the process is killed and Err
/// says so. (status, stdout, stderr).
fn run_bounded(c: &mut Command, limit: Duration) -> Result<(std::process::ExitStatus, Vec<u8>, Vec<u8>), String> {
    let mut child = c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| e.to_string())?;
    let _job = kill_on_close(&child);
    let mut o = child.stdout.take().unwrap();
    let mut e = child.stderr.take().unwrap();
    let out = std::thread::spawn(move || {
        let mut b = vec![];
        let _ = o.read_to_end(&mut b);
        b
    });
    let err = std::thread::spawn(move || {
        let mut b = vec![];
        let _ = e.read_to_end(&mut b);
        b
    });
    let started = Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait().map_err(|e| e.to_string())? {
            break s;
        }
        if started.elapsed() > limit {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("it didn't answer within {} s and gate stopped it: is it r-engine? Check {} or reinstall with gate engine install", limit.as_secs(), super::ENV));
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    Ok((status, out.join().unwrap_or_default(), err.join().unwrap_or_default()))
}

/// Windows: a job object holding `child` (and so everything it starts later) that kills them
/// all when gate closes it: on drop, or when gate itself ends however it ends. None where there
/// is no such thing or it couldn't be made (r-engine's parent watch is then the only guard).
#[cfg(windows)]
fn kill_on_close(child: &std::process::Child) -> Option<win::Job> {
    win::Job::holding(child).ok()
}

#[cfg(not(windows))]
fn kill_on_close(_child: &std::process::Child) -> Option<()> {
    None
}

#[cfg(windows)]
mod win {
    use std::os::windows::io::AsRawHandle;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject, TerminateJobObject,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };

    /// A job (kill on close) with r-engine in it. The handle isn't inheritable, so only gate
    /// holds it.
    pub struct Job(HANDLE);

    impl Job {
        pub fn holding(child: &std::process::Child) -> Result<Job, String> {
            let job = Job(unsafe { CreateJobObjectW(None, PCWSTR::null()) }.map_err(|e| format!("create a job object: {e}"))?);
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            unsafe {
                SetInformationJobObject(job.0, JobObjectExtendedLimitInformation, &limits as *const _ as *const _, std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32)
            }
            .map_err(|e| format!("set the job's limits: {e}"))?;
            unsafe { AssignProcessToJobObject(job.0, HANDLE(child.as_raw_handle())) }.map_err(|e| format!("put r-engine in its job: {e}"))?;
            Ok(job)
        }

        /// Ends r-engine and every process it started.
        pub fn kill(&self) {
            unsafe {
                let _ = TerminateJobObject(self.0, 1);
            }
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

/// Machine-wide r-engine worker slots: lock files `<dir>/slot-<n>` (n < `total`), held until
/// dropped or gate ends (the OS lets go of a dead process's locks).
pub struct Slots {
    _held: Vec<std::fs::File>,
    pub total: u32,
}

impl Slots {
    pub fn taken(&self) -> u32 {
        self._held.len() as u32
    }
}

/// Takes up to `want` free slots of `total`, at least one: while every slot is held by other
/// runs it waits (`waiting()` once), at most `limit`, then Err.
pub fn take_slots(dir: &Path, total: u32, want: u32, limit: Duration, mut waiting: impl FnMut()) -> Result<Slots, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("make {}: {e}", dir.display()))?;
    let total = total.max(1);
    let started = Instant::now();
    let mut said = false;
    loop {
        let mut held = vec![];
        for n in 0..total {
            if held.len() as u32 >= want.max(1) {
                break;
            }
            let path = dir.join(format!("slot-{n}"));
            let f = std::fs::OpenOptions::new().create(true).truncate(false).read(true).write(true).open(&path).map_err(|e| format!("open {}: {e}", path.display()))?;
            match f.try_lock() {
                Ok(()) => held.push(f),
                Err(std::fs::TryLockError::WouldBlock) => {}
                Err(std::fs::TryLockError::Error(e)) => return Err(format!("lock {}: {e}", path.display())),
            }
        }
        if !held.is_empty() {
            return Ok(Slots { _held: held, total });
        }
        if !said {
            waiting();
            said = true;
        }
        if started.elapsed() > limit {
            return Err(format!(
                "all {total} r-engine worker slots on this PC stayed taken by other gate test --tier engine runs for {} s; run again when they finish (or set {} higher)",
                limit.as_secs(),
                super::SLOTS_ENV
            ));
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// What a batch gave back.
pub struct Batch {
    /// `{"results": [...]}`.
    pub results: Value,
}

/// Why a batch failed as a whole, with the last stderr lines.
pub struct Failed {
    pub error: String,
    pub stderr_tail: Vec<String>,
}

/// Runs `r-engine run --batch -` with `batch` on stdin. `progress(done)` is called as each job
/// ends (r-engine's `r-engine: run ...` stderr lines). Past `backstop` gate kills the process,
/// which loses every result.
pub fn batch(exe: &Path, batch: &Value, state_dir: &Path, backstop: Duration, mut progress: impl FnMut(usize)) -> Result<Batch, Failed> {
    let fail = |error: String, tail: &[String]| Failed { error, stderr_tail: tail.to_vec() };
    let _ = std::fs::create_dir_all(state_dir);
    let mut child = command(exe)
        .args(["run", "--batch", "-"])
        .env("R_INTERFACE_STATE_DIR", state_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| fail(format!("couldn't start {}: {e}", exe.display()), &[]))?;
    // before it has read its jobs, so it has started nothing yet
    let job = kill_on_close(&child);
    let input = batch.to_string();
    let mut stdin = child.stdin.take().unwrap();
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(input.as_bytes());
        // dropped: stdin closes
    });
    let mut stdout = child.stdout.take().unwrap();
    let reader = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = stdout.read_to_string(&mut s);
        s
    });
    let stderr = child.stderr.take().unwrap();
    let (tx, rx) = mpsc::channel::<String>();
    let err_reader = std::thread::spawn(move || {
        for line in std::io::BufReader::new(stderr).lines() {
            let Ok(line) = line else { break };
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    let started = Instant::now();
    let mut tail: Vec<String> = vec![];
    let mut done = 0usize;
    let status = loop {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(line) => {
                if line.starts_with("r-engine: run ") {
                    done += 1;
                    progress(done);
                }
                tail.push(line);
                if tail.len() > 20 {
                    tail.remove(0);
                }
                continue;
            }
            Err(mpsc::RecvTimeoutError::Timeout) | Err(mpsc::RecvTimeoutError::Disconnected) => {}
        }
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) => {}
            Err(e) => return Err(fail(format!("couldn't wait for r-engine: {e}"), &tail)),
        }
        if started.elapsed() > backstop {
            #[cfg(windows)]
            if let Some(j) = &job {
                j.kill();
            }
            let _ = child.kill();
            let _ = child.wait();
            return Err(fail(
                format!(
                    "r-engine ran past gate's backstop ({} s: every file's --file-timeout, a round of workers at a time, plus 120 s) and gate stopped it; its results are lost. r-engine itself may hang: run fewer files, or report it with the stderr tail",
                    backstop.as_secs()
                ),
                &tail,
            ));
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let _ = writer.join();
    let _ = err_reader.join();
    for line in rx.try_iter() {
        if line.starts_with("r-engine: run ") {
            done += 1;
            progress(done);
        }
        tail.push(line);
    }
    if tail.len() > 20 {
        tail.drain(..tail.len() - 20);
    }
    // its helpers too, if any outlived it
    #[cfg(windows)]
    drop(job);
    #[cfg(not(windows))]
    let _ = job;
    let out = reader.join().unwrap_or_default();
    let results = out.lines().rev().find_map(|l| serde_json::from_str::<Value>(l.trim()).ok().filter(|v| v["results"].is_array()));
    match results {
        Some(results) => Ok(Batch { results }),
        None => Err(fail(format!("r-engine ended ({status}) without its results line"), &tail)),
    }
}

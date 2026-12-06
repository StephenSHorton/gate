//! `gate view`: finds `gate-view` and runs it (design `docs/design/viewer.md` section 1).
//!
//! gate only routes: every argument goes to gate-view unchanged, which parses and checks them.
//! - **Window** (a file, and no flags but `--select`, `--assets`, `--adapter`): spawned detached
//!   with all three std handles null, so the viewer never writes into a pipe whose reader has
//!   exited; gate returns at once.
//! - **Everything else** (`--shot`, `--shots`, `--info`, `--register`, `--unregister`,
//!   `--status`, `--json`, `--wait`, help, any flag the window doesn't take, or no file at
//!   all, so gate-view's usage error comes back; no arguments at all is gate's own usage
//!   error, exit 2): stdout and stderr piped and relayed, gate-view's exit code passed through,
//!   under a timeout (`GATE_VIEW_TIMEOUT_SECS`, default 300; none for `--wait`).
//!
//! Which gate-view: `GATE_VIEW_EXE` when set (tests point it at a fake; it wins over the
//! copy next to gate so a test never opens the real window), else the one next to gate's own
//! exe (on Mac also inside `Gate Viewer.app` there or in `~/Applications`).

use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Default limit on a piped gate-view run (`GATE_VIEW_TIMEOUT_SECS`).
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(300);

/// gate-view's file name on this OS.
pub const VIEWER_EXE: &str = if cfg!(windows) { "gate-view.exe" } else { "gate-view" };

/// How to run gate-view for these arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Launch {
    /// The window: detached, null handles. Holds the file gate-view will open.
    Detached { file: PathBuf },
    /// Piped and relayed; `wait` = `--wait` (no timeout).
    Relay { wait: bool },
}

/// The flags a detached window run takes; any other flag means a piped run.
const WINDOW_FLAGS: [&str; 3] = ["--select", "--assets", "--adapter"];
/// Flags that take a value (so the value isn't taken for the file).
const VALUE_FLAGS: [&str; 10] = ["--select", "--shot", "--shots", "--views", "--size", "--camera", "--focus", "--hide", "--assets", "--adapter"];

fn flag_is(a: &OsStr, f: &str) -> bool {
    let a = a.to_string_lossy();
    a == f || a.strip_prefix(f).is_some_and(|r| r.starts_with('='))
}

/// Decides from the arguments alone (gate-view checks them properly).
pub fn classify(args: &[OsString]) -> Launch {
    let mut file = None;
    let mut wait = false;
    let mut relay = false;
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        let s = a.to_string_lossy();
        if s == "--" {
            if file.is_none() {
                file = args.get(i + 1).map(PathBuf::from);
            }
            break;
        }
        // Any flag the window doesn't take (a typo too) goes to a piped run, so gate-view's
        // usage error comes back instead of vanishing into a detached process.
        if s.starts_with('-') && !WINDOW_FLAGS.iter().any(|f| flag_is(a, f)) {
            relay = true;
        }
        if flag_is(a, "--wait") {
            wait = true;
        }
        if VALUE_FLAGS.iter().any(|f| s == *f) {
            i += 2;
            continue;
        }
        if !s.starts_with('-') && file.is_none() {
            file = Some(PathBuf::from(a));
        }
        i += 1;
    }
    match file {
        Some(f) if !relay && !wait => Launch::Detached { file: f },
        _ => Launch::Relay { wait },
    }
}

/// Where gate-view is: `env_exe` (`GATE_VIEW_EXE`) when set, else beside `gate_exe`.
pub fn find_viewer(env_exe: Option<&OsStr>, gate_exe: &Path, home: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(e) = env_exe.filter(|e| !e.is_empty()) {
        let p = PathBuf::from(e);
        return if p.is_file() { Ok(p) } else { Err(format!("GATE_VIEW_EXE names {}, which isn't a file; fix or unset it", p.display())) };
    }
    let dir = gate_exe.parent().unwrap_or(Path::new("."));
    let mut candidates = vec![dir.join(VIEWER_EXE)];
    if cfg!(target_os = "macos") {
        candidates.push(dir.join("Gate Viewer.app/Contents/MacOS/gate-view"));
        if let Some(h) = home {
            candidates.push(h.join("Applications/Gate Viewer.app/Contents/MacOS/gate-view"));
        }
    }
    candidates.into_iter().find(|c| c.is_file()).ok_or_else(|| {
        format!(
            "{VIEWER_EXE} isn't next to {} ({}); unzip the whole release zip into one folder",
            if cfg!(windows) { "gate.exe" } else { "gate" },
            dir.display()
        )
    })
}

fn timeout() -> Duration {
    std::env::var("GATE_VIEW_TIMEOUT_SECS").ok().and_then(|v| v.trim().parse::<f64>().ok()).filter(|v| v.is_finite() && *v > 0.0).map(Duration::from_secs_f64).unwrap_or(DEFAULT_TIMEOUT)
}

fn json_requested(args: &[OsString]) -> bool {
    args.iter().take_while(|a| *a != "--").any(|a| a == "--json")
}

fn error_out(json: bool, code: i32, msg: &str) -> i32 {
    if json {
        println!("{}", serde_json::json!({"error": msg, "exitCode": code}));
    } else {
        eprintln!("gate: {msg}");
    }
    code
}

/// `gate view <args>`: returns the exit code.
pub fn run(args: Vec<OsString>) -> i32 {
    let json = json_requested(&args);
    if args.is_empty() {
        // Never start gate-view without arguments: that is its "double-clicked exe" window.
        return error_out(false, 2, "gate view needs a file: gate view <file.rbxm|.rbxmx|.rbxl|.rbxlx> (gate view --help lists the flags)");
    }
    let gate_exe = std::env::current_exe().unwrap_or_default();
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from);
    let viewer = match find_viewer(std::env::var_os("GATE_VIEW_EXE").as_deref(), &gate_exe, home.as_deref()) {
        Ok(v) => v,
        Err(e) => return error_out(json, 1, &e),
    };
    match classify(&args) {
        Launch::Detached { file } => {
            if !file.is_file() {
                return error_out(false, 1, &format!("{} isn't a file; give a .rbxm, .rbxmx, .rbxl or .rbxlx", file.display()));
            }
            match spawn_detached(&viewer, &args) {
                Ok(pid) => {
                    println!("opened {} in gate-view (pid {pid})", file.display());
                    0
                }
                Err(e) => error_out(false, 1, &format!("couldn't start {}: {e}", viewer.display())),
            }
        }
        Launch::Relay { wait } => relay(&viewer, &args, if wait { None } else { Some(timeout()) }, json),
    }
}

fn spawn_detached(viewer: &Path, args: &[OsString]) -> std::io::Result<u32> {
    let mut c = Command::new(viewer);
    c.args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CreateProcess inherits every inheritable handle, and gate's own stdout/stderr may be
        // a caller's pipe: the viewer would hold it open and the caller would wait for the
        // window to close. gate exits right after this, so make its std handles private.
        no_inherit_std_handles();
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
        // Out of the terminal's job when allowed, so closing the terminal leaves the window.
        c.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB);
        if let Ok(child) = c.spawn() {
            return Ok(child.id());
        }
        c.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        c.process_group(0);
    }
    c.spawn().map(|child| child.id())
}

#[cfg(windows)]
fn no_inherit_std_handles() {
    type Handle = *mut std::ffi::c_void;
    #[link(name = "kernel32")]
    extern "system" {
        fn GetStdHandle(which: u32) -> Handle;
        fn SetHandleInformation(h: Handle, mask: u32, flags: u32) -> i32;
    }
    const HANDLE_FLAG_INHERIT: u32 = 1;
    // STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE
    for which in [-10i32 as u32, -11i32 as u32, -12i32 as u32] {
        unsafe {
            let h = GetStdHandle(which);
            if !h.is_null() && h as isize != -1 {
                SetHandleInformation(h, HANDLE_FLAG_INHERIT, 0);
            }
        }
    }
}

fn relay(viewer: &Path, args: &[OsString], limit: Option<Duration>, json: bool) -> i32 {
    let mut child = match Command::new(viewer).args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn() {
        Ok(c) => c,
        Err(e) => return error_out(json, 1, &format!("couldn't start {}: {e}", viewer.display())),
    };
    let mut out = child.stdout.take().expect("piped");
    let mut err = child.stderr.take().expect("piped");
    let wrote_out = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let w = wrote_out.clone();
    let t_out = std::thread::spawn(move || {
        let mut buf = [0u8; 8192];
        let stdout = std::io::stdout();
        loop {
            match std::io::Read::read(&mut out, &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    w.store(true, std::sync::atomic::Ordering::Relaxed);
                    let mut lock = stdout.lock();
                    let _ = lock.write_all(&buf[..n]);
                    let _ = lock.flush();
                }
            }
        }
    });
    let t_err = std::thread::spawn(move || {
        let _ = std::io::copy(&mut err, &mut std::io::stderr());
    });
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) => {}
            Err(_) => break None,
        }
        if limit.is_some_and(|l| start.elapsed() >= l) {
            let _ = child.kill();
            let _ = child.wait();
            let _ = t_out.join();
            let _ = t_err.join();
            let secs = limit.unwrap_or_default().as_secs_f64();
            let msg = format!("gate-view didn't finish in {secs:.0} s and was stopped; try a smaller --size, --adapter software, or set GATE_VIEW_TIMEOUT_SECS higher");
            // One JSON object on stdout: only when gate-view printed none.
            return error_out(json && !wrote_out.load(std::sync::atomic::Ordering::Relaxed), 1, &msg);
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let _ = t_out.join();
    let _ = t_err.join();
    match status.and_then(|s| s.code()) {
        Some(c) => c,
        None => error_out(json && !wrote_out.load(std::sync::atomic::Ordering::Relaxed), 1, "gate-view stopped without an exit code (crashed?); run the same command again, and report it if it repeats"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(args: &[&str]) -> Launch {
        classify(&args.iter().map(OsString::from).collect::<Vec<_>>())
    }

    #[test]
    fn view_classifies_window_vs_relay() {
        assert_eq!(c(&["m.rbxm"]), Launch::Detached { file: "m.rbxm".into() });
        assert_eq!(c(&["--select", "Workspace.A", "m.rbxl"]), Launch::Detached { file: "m.rbxl".into() });
        assert_eq!(c(&["m.rbxm", "--adapter", "software"]), Launch::Detached { file: "m.rbxm".into() });
        assert_eq!(c(&["m.rbxm", "--wait"]), Launch::Relay { wait: true });
        for a in [
            &["m.rbxm", "--shot", "o.png"][..],
            &["m.rbxm", "--shot=o.png"][..],
            &["m.rbxm", "--shots", "d"][..],
            &["m.rbxm", "--info"][..],
            &["m.rbxm", "--json"][..],
            &["--register", "--places"][..],
            &["--unregister"][..],
            &["--status", "--json"][..],
            &["--help"][..],
            &[][..],
            &["m.rbxm", "--frobnicate"][..],
            &["m.rbxm", "--camera", "top"][..],
            &["--select", "A"][..],
        ] {
            assert_eq!(c(a), Launch::Relay { wait: false }, "{a:?}");
        }
    }

    #[test]
    fn view_finds_gate_view_env_first_then_beside_gate() {
        let dir = std::env::temp_dir().join(format!("gate-view-find-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let gate = dir.join("gate.exe");
        let e = find_viewer(None, &gate, None).unwrap_err();
        assert!(e.contains("unzip the whole release zip into one folder"), "{e}");
        std::fs::write(dir.join(VIEWER_EXE), b"").unwrap();
        assert_eq!(find_viewer(None, &gate, None).unwrap(), dir.join(VIEWER_EXE));
        let fake = dir.join("fake.exe");
        std::fs::write(&fake, b"").unwrap();
        assert_eq!(find_viewer(Some(fake.as_os_str()), &gate, None).unwrap(), fake, "GATE_VIEW_EXE wins over the copy beside gate");
        assert!(find_viewer(Some(OsStr::new("nope.exe")), &gate, None).unwrap_err().contains("GATE_VIEW_EXE"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

//! `gate view`: finds `gate-view` and runs it (design `docs/design/viewer.md` section 1).
//!
//! gate only routes: every argument goes to gate-view unchanged, which parses and checks them.
//! - **Window** (a file or a world folder, and no flags but `--select`, `--assets`, `--adapter`): spawned detached
//!   with all three std handles null, so the viewer never writes into a pipe whose reader has
//!   exited; gate returns at once.
//! - **Everything else** (`--shot`, `--shots`, `--info`, `--register`, `--unregister`,
//!   `--status`, `--json`, `--wait`, help, any flag the window doesn't take, or no file at
//!   all, so gate-view's usage error comes back; no arguments at all is gate's own usage
//!   error, exit 2): stdout and stderr piped and relayed, gate-view's exit code passed through,
//!   under a timeout (`GATE_VIEW_TIMEOUT_SECS`, default 300; none for `--wait` and `--register`, which wait for a person).
//!
//! **`--copy <path>`** (plugin feature [`COPY_READ_FEATURE`], no protocol bump): gate first asks
//! the running gate serve (`--port`, default 34880) to read the subtree at the dotted instance
//! path of the worktree's copy (`--copy-id <id>` names another), `POST /gate/world/subtree`. The
//! copy's plugin serializes it and writes nothing to the copy. gate writes the bytes to
//! `<temp>/gate-view-copy/<copy>-<path>.rbxm` (kept: a window reads it after gate returns), says
//! so on stderr, and runs gate-view on that file with the other arguments, as above. Meshes and
//! images made in the copy and never uploaded serialize as None: a warning on stderr names the
//! parts the picture shows empty (the exit code stays gate-view's). Never the shared place: serve and the plugin each refuse anything but an agent's own copy.
//!
//! Which gate-view: `GATE_VIEW_EXE` when set (tests point it at a fake; it wins over the
//! copy next to gate so a test never opens the real window), else the one next to gate's own
//! exe, else (Mac) the one in an app `--register` installed in `~/Applications`. Never the one
//! in a `Gate Viewer.app` beside gate: running an app's binary registers that app with macOS,
//! which can make it open models; only `gate view --register` may do that.

use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Default limit on a piped gate-view run (`GATE_VIEW_TIMEOUT_SECS`).
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(300);

/// gate-view's file name on this OS.
pub const VIEWER_EXE: &str = if cfg!(windows) { "gate-view.exe" } else { "gate-view" };

/// What a plugin that reads a copy's subtree for `gate view --copy` says in `begin`'s `features`.
pub const COPY_READ_FEATURE: &str = "copyRead";

/// The unit id a copy read's upload goes under.
pub const COPY_READ_UNIT: &str = "view";

/// How long `gate view --copy` waits for a busy copy (`retry` answers).
const COPY_BUSY_WAIT: Duration = Duration::from_secs(120);

/// `gate view --copy <path> [--copy-id <id>] [--port <n>] <gate-view args>`, split.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyArgs {
    /// The dotted instance path in the copy.
    pub path: String,
    /// `--copy-id`; else the worktree's one copy.
    pub copy: Option<String>,
    pub port: u16,
    /// What goes to gate-view after the file.
    pub rest: Vec<OsString>,
}

/// Takes gate's own flags (`--copy`, `--copy-id`, `--port`) out of the arguments when `--copy`
/// is there (before any `--`). `Ok(None)`: no `--copy`, the arguments go to gate-view unchanged.
pub fn split_copy(args: &[OsString]) -> Result<Option<CopyArgs>, String> {
    let end = args.iter().position(|a| a == "--").unwrap_or(args.len());
    let mut path = None;
    let mut copy = None;
    let mut port = None;
    let mut rest = vec![];
    let mut i = 0;
    while i < end {
        let s = args[i].to_string_lossy().to_string();
        let mut own = None;
        for f in ["--copy", "--copy-id", "--port"] {
            if s == f {
                let Some(v) = args.get(i + 1).filter(|_| i + 1 < end) else {
                    // without --copy, every flag is gate-view's to judge
                    if !args[..end].iter().any(|a| flag_is(a, "--copy")) {
                        return Ok(None);
                    }
                    return Err(format!("{f} needs a value"));
                };
                own = Some((f, v.to_string_lossy().to_string()));
                i += 1;
            } else if let Some(v) = s.strip_prefix(f).and_then(|r| r.strip_prefix('=')) {
                own = Some((f, v.to_string()));
            }
            if own.is_some() {
                break;
            }
        }
        match own {
            Some(("--copy", v)) => path = Some(v),
            Some(("--copy-id", v)) => copy = Some(v),
            Some((_, v)) => port = Some(v),
            None => rest.push(args[i].clone()),
        }
        i += 1;
    }
    let Some(path) = path else {
        return if copy.is_some() { Err("--copy-id goes with --copy <path>: gate view --copy Workspace.Foo --copy-id <id>".into()) } else { Ok(None) };
    };
    if path.is_empty() || path.split('.').any(str::is_empty) {
        return Err(format!("--copy takes an instance path in your copy, dotted from the service (like Workspace.Foo.Bar), not {path:?}"));
    }
    if let Some(f) = rest.iter().map(|a| a.to_string_lossy()).find(|a| ["--register", "--unregister", "--status"].iter().any(|f| flag_is(OsStr::new(a.as_ref()), f))) {
        return Err(format!("{f} doesn't go with --copy: --copy reads a subtree of your copy to view it"));
    }
    if args.len() > end {
        return Err("--copy gives gate-view its file: give no file after --".into());
    }
    // a file of its own besides --copy's
    let mut j = 0;
    while j < rest.len() {
        let s = rest[j].to_string_lossy();
        if VALUE_FLAGS.iter().any(|f| s == *f) {
            j += 2;
            continue;
        }
        if !s.starts_with('-') {
            return Err(format!("--copy gives gate-view its file; drop {s} (or drop --copy)"));
        }
        j += 1;
    }
    let port = match port {
        Some(v) => v.parse::<u16>().map_err(|_| format!("--port takes a port number, not {v:?}"))?,
        None => crate::DEFAULT_PORT,
    };
    Ok(Some(CopyArgs { path, copy, port, rest }))
}

/// The temp file a copy read goes into: `<temp>/gate-view-copy/<copy>-<path>.rbxm`, the path's
/// characters a file name can't hold made `_`.
pub fn copy_file(temp: &Path, copy: &str, path: &str) -> PathBuf {
    let clean: String = format!("{copy}-{path}").chars().map(|c| if c.is_ascii_alphanumeric() || "-_.".contains(c) { c } else { '_' }).take(150).collect();
    temp.join("gate-view-copy").join(format!("{clean}.rbxm"))
}

/// Reads the subtree from the copy through serve and writes it to its temp file. Returns the
/// file and lines for stderr.
fn read_copy(c: &CopyArgs) -> Result<(PathBuf, Vec<String>), String> {
    use crate::world::cli;
    let cwd = std::env::current_dir().unwrap_or_default();
    let copy = match &c.copy {
        Some(id) => id.clone(),
        None => cli::copy_for(&cli::Ctx { port: c.port, project: cwd.clone(), copy: None, cwd }).map_err(|e| {
            if e.contains("several copies") {
                e
            } else if e.contains("this worktree has no copy") {
                "this worktree has no copy, and gate view --copy reads your copy: `gate copy new --id <card>` and `gate studio up <card>` first, or pass --copy-id <id>".to_string()
            } else {
                format!("can't tell which copy is this worktree's ({e}); pass --copy-id <id>")
            }
        })?,
    };
    let body = serde_json::json!({"copy": copy, "path": c.path, "gate": env!("CARGO_PKG_VERSION"), "requester": crate::requester::Requester::from_env(std::env::current_dir().ok().as_deref())});
    let mut busy = crate::BusyWait::new();
    let mut backoff = Duration::from_millis(250);
    let queued = loop {
        let (code, out) = cli::http(c.port, "POST", "/gate/world/subtree", body.to_string().as_bytes())?;
        let v: serde_json::Value = serde_json::from_slice(&out).unwrap_or_default();
        if code == 200 {
            break v;
        }
        let msg = v["error"].as_str().unwrap_or("the copy read was refused").to_string();
        if code == 404 && msg.contains("no route") {
            return Err(format!("the gate serve on 127.0.0.1:{} is older than this gate and can't read a copy's subtree: stop it and start gate serve again with this gate", c.port));
        }
        if code == 409 && v["retry"] == true && busy.again(&v, COPY_BUSY_WAIT) {
            if backoff == Duration::from_millis(250) {
                eprintln!("waiting: {msg}");
            }
            std::thread::sleep(backoff);
            backoff = (backoff * 2).min(Duration::from_secs(4));
            continue;
        }
        return Err(msg);
    };
    let report = cli::wait_job(c.port, &body, queued)?;
    let rs = cli::results(&report);
    let r = cli::result_for(&rs, COPY_READ_UNIT).cloned().unwrap_or_default();
    if let Some(e) = r["error"].as_str() {
        return Err(format!("copy {copy} couldn't read {}: {e}", c.path));
    }
    if r["found"] != true {
        return Err(format!("copy {copy} has nothing at {}: check the path (names are case-sensitive, dotted from the service, like Workspace.Foo.Bar)", c.path));
    }
    let job = report["job"].as_u64().unwrap_or(0);
    let bytes = cli::fetch_blob(c.port, job, COPY_READ_UNIT)?;
    let file = copy_file(&std::env::temp_dir(), &copy, &c.path);
    let dir = file.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir).map_err(|e| format!("can't make {}: {e}", dir.display()))?;
    let tmp = file.with_extension(format!("rbxm.{}", std::process::id()));
    std::fs::write(&tmp, &bytes).map_err(|e| format!("can't write {}: {e}", tmp.display()))?;
    if let Err(e) = std::fs::rename(&tmp, &file) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("can't write {} ({e}); is it open in a gate-view window? Close it and run again", file.display()));
    }
    let n = r["instances"].as_u64().map(|n| format!(", {n} instance(s)")).unwrap_or_default();
    let line = format!("read {} from copy {copy} into {} ({} bytes{n}); nothing in the copy changed", c.path, file.display(), bytes.len());
    let mut lines = vec![line];
    // Studio serializes these as None: a picture is still worth having, but not a silent gap
    let made = cli::unuploaded_of(&r);
    if !made.is_empty() {
        lines.push(format!("WARNING: {} holds meshes or images made in the copy that aren't uploaded, so the picture shows them empty: {}. In a unit, gate world assets <unit> uploads them", c.path, cli::unuploaded_list(&made)));
    }
    Ok((file, lines))
}

/// How to run gate-view for these arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Launch {
    /// The window: detached, null handles. Holds the file gate-view will open.
    Detached { file: PathBuf },
    /// Piped and relayed; `wait` = `--wait` (no timeout).
    Relay { wait: bool },
}

/// The flags a detached window run takes; any other flag means a piped run.
const WINDOW_FLAGS: [&str; 4] = ["--select", "--assets", "--adapter", "--run"];
/// Flags that take a value (so the value isn't taken for the file).
const VALUE_FLAGS: [&str; 11] = ["--select", "--shot", "--shots", "--views", "--size", "--camera", "--focus", "--hide", "--assets", "--adapter", "--run"];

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
    let args = match split_copy(&args) {
        Ok(None) => args,
        Ok(Some(c)) => match read_copy(&c) {
            Ok((file, lines)) => {
                for line in lines {
                    eprintln!("gate: {line}");
                }
                std::iter::once(file.into_os_string()).chain(c.rest).collect()
            }
            Err(e) => return error_out(json, 1, &e),
        },
        Err(e) => return error_out(json, 2, &e),
    };
    if args.is_empty() {
        // Never start gate-view without arguments: that is its "double-clicked exe" window.
        return error_out(false, 2, "gate view needs a file: gate view <file.rbxm|.rbxmx|.rbxl|.rbxlx, or a project's world folder> (gate view --help lists the flags)");
    }
    let gate_exe = std::env::current_exe().unwrap_or_default();
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from);
    let viewer = match find_viewer(std::env::var_os("GATE_VIEW_EXE").as_deref(), &gate_exe, home.as_deref()) {
        Ok(v) => v,
        Err(e) => return error_out(json, 1, &e),
    };
    match classify(&args) {
        Launch::Detached { file } => {
            if file.is_dir() && !may_hold_world(&file) {
                return error_out(false, 1, &format!("{} isn't a gate world folder (no units.json or terrain/terrain.json) or the folder of a project that has one", file.display()));
            }
            if !file.exists() {
                return error_out(false, 1, &format!("{} isn't a file or a folder; give a .rbxm, .rbxmx, .rbxl or .rbxlx, or a project's world folder", file.display()));
            }
            match spawn_detached(&viewer, &args) {
                Ok(pid) => {
                    println!("opened {} in gate-view (pid {pid})", file.display());
                    0
                }
                Err(e) => error_out(false, 1, &format!("couldn't start {}: {e}", viewer.display())),
            }
        }
        Launch::Relay { wait } => {
            // --register and --unregister may wait for a person (macOS can ask before each
            // extension's default changes); they have their own limits.
            let person = wait || waits_for_person(&args);
            relay(&viewer, &args, if person { None } else { Some(timeout()) }, json)
        }
    }
}

/// Whether gate-view may wait on the person (a macOS prompt per extension): no timeout then.
fn waits_for_person(args: &[OsString]) -> bool {
    args.iter().any(|a| flag_is(a, "--register") || flag_is(a, "--unregister"))
}

/// A world folder, or one with a project file that may name one: gate-view says the rest.
fn may_hold_world(dir: &Path) -> bool {
    let project = |e: std::io::Result<std::fs::DirEntry>| e.is_ok_and(|e| e.file_name().to_string_lossy().ends_with(".project.json"));
    dir.join("units.json").is_file() || dir.join("terrain/terrain.json").is_file() || std::fs::read_dir(dir).is_ok_and(|mut d| d.any(project))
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
        assert_eq!(c(&["--run", "Model.Stairs", "m.rbxm"]), Launch::Detached { file: "m.rbxm".into() });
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
            &["m.rbxm", "--info", "--run", "M.S"][..],
            &["--select", "A"][..],
        ] {
            assert_eq!(c(a), Launch::Relay { wait: false }, "{a:?}");
        }
    }

    #[test]
    fn register_and_unregister_wait_without_a_timeout() {
        let w = |a: &[&str]| waits_for_person(&a.iter().map(OsString::from).collect::<Vec<_>>());
        assert!(w(&["--register", "--places", "--take"]));
        assert!(w(&["--unregister"]));
        assert!(w(&["--unregister", "--json"]));
        assert!(!w(&["--status", "--json"]));
        assert!(!w(&["m.rbxm", "--info"]));
    }

    fn split(args: &[&str]) -> Result<Option<CopyArgs>, String> {
        split_copy(&args.iter().map(OsString::from).collect::<Vec<_>>())
    }

    #[test]
    fn view_copy_takes_out_gates_own_flags() {
        assert_eq!(split(&["m.rbxm", "--port", "9", "--info"]), Ok(None), "no --copy: everything goes to gate-view");
        assert_eq!(split(&["m.rbxm", "--port", "x"]), Ok(None), "no --copy: gate-view judges a bad --port");
        assert_eq!(split(&["m.rbxm", "--port"]), Ok(None), "no --copy: gate-view judges a bare --port");
        let c = split(&["--copy", "Workspace.Foo.Bar", "--shots", "out", "--port=9", "--copy-id", "a", "--json"]).unwrap().unwrap();
        assert_eq!((c.path.as_str(), c.copy.as_deref(), c.port), ("Workspace.Foo.Bar", Some("a"), 9));
        assert_eq!(c.rest, ["--shots", "out", "--json"].map(OsString::from).to_vec());
        let c = split(&["--copy=Workspace.X"]).unwrap().unwrap();
        assert_eq!((c.copy, c.port, c.rest.len()), (None, crate::DEFAULT_PORT, 0));
        for (bad, says) in [
            (&["--copy-id", "a", "m.rbxm"][..], "goes with --copy"),
            (&["--copy"][..], "needs a value"),
            (&["--copy", "Workspace..X"][..], "dotted from the service"),
            (&["--copy", "Workspace.X", "m.rbxm"][..], "drop m.rbxm"),
            (&["--copy", "Workspace.X", "--info", "m.rbxm"][..], "drop m.rbxm"),
            (&["--copy", "Workspace.X", "--status"][..], "doesn't go with --copy"),
            (&["--copy", "Workspace.X", "--port", "x"][..], "port number"),
            (&["--copy", "Workspace.X", "--", "m.rbxm"][..], "no file after --"),
        ] {
            let e = split(bad).unwrap_err();
            assert!(e.contains(says), "{bad:?}: {e}");
        }
        let f = copy_file(Path::new("T"), "a", "Workspace.Foo Bar/x");
        assert_eq!(f, Path::new("T").join("gate-view-copy").join("a-Workspace.Foo_Bar_x.rbxm"));
    }

    #[test]
    fn view_finds_gate_view_env_first_then_beside_gate() {
        let dir = std::env::temp_dir().join(format!("gate-view-find-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let gate = dir.join("gate.exe");
        let e = find_viewer(None, &gate, None).unwrap_err();
        assert!(e.contains("unzip the whole release zip into one folder"), "{e}");
        if cfg!(target_os = "macos") {
            let in_app = |d: &Path| {
                let macos = d.join("Gate Viewer.app/Contents/MacOS");
                std::fs::create_dir_all(&macos).unwrap();
                std::fs::write(macos.join("gate-view"), b"").unwrap();
                macos.join("gate-view")
            };
            in_app(&dir);
            assert!(find_viewer(None, &gate, None).is_err(), "running the app beside gate would register it with macOS");
            let installed = in_app(&dir.join("home/Applications"));
            assert_eq!(find_viewer(None, &gate, Some(&dir.join("home"))).unwrap(), installed);
        }
        std::fs::write(dir.join(VIEWER_EXE), b"").unwrap();
        assert_eq!(find_viewer(None, &gate, None).unwrap(), dir.join(VIEWER_EXE));
        let fake = dir.join("fake.exe");
        std::fs::write(&fake, b"").unwrap();
        assert_eq!(find_viewer(Some(fake.as_os_str()), &gate, None).unwrap(), fake, "GATE_VIEW_EXE wins over the copy beside gate");
        assert!(find_viewer(Some(OsStr::new("nope.exe")), &gate, None).unwrap_err().contains("GATE_VIEW_EXE"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

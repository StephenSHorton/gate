//! Starting a Studio: the one place that knows how the two routes work ([`Route`]).

use crate::record::Id;
use crate::route::{self, Route};
use crate::screen;
use crate::sys;
use crate::wire::{Start, KEY_ENV};
use block2::RcBlock;
use objc2_app_kit::{NSRunningApplication, NSWorkspace, NSWorkspaceOpenConfiguration};
use objc2_foundation::{NSArray, NSDictionary, NSError, NSString, NSURL};
use std::ffi::{CString, OsString};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// Below normal, like the Windows priority class. Children inherit it.
const NICE: i32 = 5;

/// How long macOS may take to open an app. Serve stops waiting long before; the holder doesn't,
/// so it can kill one that comes late.
pub const OPEN_LIMIT: Duration = Duration::from_secs(30);

pub struct Failed {
    pub why: String,
    /// A Studio may still appear, so the record stays for a sweep to find it by its key.
    pub maybe_later: bool,
}

impl From<String> for Failed {
    fn from(why: String) -> Failed {
        Failed { why, maybe_later: false }
    }
}

/// Starts the Studio. `at` is when the record was made. On route A it is stopped until
/// [`release`].
pub fn start(s: &Start, at: u64) -> Result<Id, Failed> {
    let args = route::args(s.route, &s.exe, &s.args);
    let pid = match (s.route, route::app_of(&s.exe)) {
        (Route::Exec, _) => exec(s, &args)?,
        (Route::Open, Some(app)) => open(s, &app, &args)?,
        (Route::Open, None) => detached(s, &args)?,
    };
    match sys::id_of(pid) {
        Some(id) if s.route.is_parent() || route::is_new(id.created, at) => Ok(id),
        Some(_) => Err("macOS gave gate a Studio that was already running; gate leaves it alone".to_string().into()),
        None => {
            if s.route.is_parent() {
                // Our own child, not reaped: nothing else can have the pid.
                unsafe {
                    libc::kill(pid as i32, libc::SIGKILL);
                    libc::waitpid(pid as i32, std::ptr::null_mut(), 0);
                }
            }
            Err("Studio ended as soon as it started".to_string().into())
        }
    }
}

/// Lets a started Studio run, at its lower priority. The record names it by now.
pub fn release(route: Route, id: Id) {
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, id.pid, NICE);
        if route.starts_suspended() {
            libc::kill(id.pid as i32, libc::SIGCONT);
        }
    }
}

fn c(s: &std::ffi::OsStr) -> Result<CString, String> {
    CString::new(s.as_bytes()).map_err(|_| format!("{s:?} has a zero in it"))
}

/// Route A: suspended, in a process group of its own, with `/dev/null` as its 0 to 2 and nothing
/// else of ours open.
fn exec(s: &Start, args: &[String]) -> Result<u32, String> {
    let exe = c(s.exe.as_os_str())?;
    let argv = std::iter::once(Ok(exe.clone())).chain(args.iter().map(|a| c(a.as_ref()))).collect::<Result<Vec<_>, _>>()?;
    let env = std::env::vars_os().filter(|(k, _)| k != KEY_ENV).map(|(mut k, v)| {
        k.push("=");
        k.push(v);
        k
    });
    let key: OsString = format!("{KEY_ENV}={}", s.key).into();
    let env = env.chain([key]).map(|e| c(&e)).collect::<Result<Vec<_>, _>>()?;
    let cwd = s.cwd.as_ref().map(|d| c(d.as_os_str())).transpose()?;
    let ptrs = |v: &[CString]| v.iter().map(|x| x.as_ptr().cast_mut()).chain([std::ptr::null_mut()]).collect::<Vec<_>>();
    let (argv_p, env_p) = (ptrs(&argv), ptrs(&env));

    // Safety: every pointer outlives the calls, and what is initialised is destroyed.
    unsafe {
        let mut acts: libc::posix_spawn_file_actions_t = std::ptr::null_mut();
        let mut attr: libc::posix_spawnattr_t = std::ptr::null_mut();
        let mut pid: libc::pid_t = 0;
        let mut r = libc::posix_spawn_file_actions_init(&mut acts);
        if r != 0 {
            return Err(failed(s, r));
        }
        r = libc::posix_spawnattr_init(&mut attr);
        if r == 0 {
            for fd in 0..3 {
                r |= libc::posix_spawn_file_actions_addopen(&mut acts, fd, c"/dev/null".as_ptr(), libc::O_RDWR, 0);
            }
            if let Some(d) = &cwd {
                r |= libc::posix_spawn_file_actions_addchdir_np(&mut acts, d.as_ptr());
            }
            // The holder ignores some signals, which a child would inherit.
            let mut all: libc::sigset_t = std::mem::zeroed();
            let mut none: libc::sigset_t = std::mem::zeroed();
            libc::sigfillset(&mut all);
            libc::sigemptyset(&mut none);
            r |= libc::posix_spawnattr_setsigdefault(&mut attr, &all);
            r |= libc::posix_spawnattr_setsigmask(&mut attr, &none);
            r |= libc::posix_spawnattr_setpgroup(&mut attr, 0);
            let flags = libc::POSIX_SPAWN_START_SUSPENDED
                | libc::POSIX_SPAWN_SETPGROUP
                | libc::POSIX_SPAWN_CLOEXEC_DEFAULT
                | libc::POSIX_SPAWN_SETSIGDEF
                | libc::POSIX_SPAWN_SETSIGMASK;
            r |= libc::posix_spawnattr_setflags(&mut attr, flags as libc::c_short);
            if r == 0 {
                r = libc::posix_spawn(&mut pid, exe.as_ptr(), &acts, &attr, argv_p.as_ptr(), env_p.as_ptr());
            }
            libc::posix_spawnattr_destroy(&mut attr);
        }
        libc::posix_spawn_file_actions_destroy(&mut acts);
        if r != 0 {
            return Err(failed(s, r));
        }
        Ok(pid as u32)
    }
}

fn failed(s: &Start, errno: i32) -> String {
    format!("can't start {}: {}", s.exe.display(), std::io::Error::from_raw_os_error(errno))
}

/// Route B: a new instance of the app, hidden and not in front.
fn open(s: &Start, app: &Path, args: &[String]) -> Result<u32, Failed> {
    let path = |p: &Path| NSString::from_str(&p.to_string_lossy());
    let conf = NSWorkspaceOpenConfiguration::configuration();
    conf.setActivates(false);
    conf.setHides(true);
    conf.setAddsToRecentItems(false);
    conf.setPromptsUserIfNeeded(false);
    conf.setCreatesNewApplicationInstance(true);
    conf.setAllowsRunningApplicationSubstitution(false);
    let args: Vec<_> = args.iter().map(|a| NSString::from_str(a)).collect();
    conf.setArguments(&NSArray::from_retained_slice(&args));
    let (k, v) = (NSString::from_str(KEY_ENV), NSString::from_str(&s.key));
    conf.setEnvironment(&NSDictionary::from_slices(&[&*k], &[&*v]));

    let (tx, rx) = mpsc::channel();
    let done = RcBlock::new(move |app: *mut NSRunningApplication, err: *mut NSError| {
        // Safety: each is null or a valid object for the length of the call.
        let (app, err) = unsafe { (app.as_ref(), err.as_ref()) };
        let _ = tx.send(match (app, err) {
            (Some(a), _) => Ok(a.processIdentifier()),
            (None, Some(e)) => Err(e.localizedDescription().to_string()),
            (None, None) => Err("macOS didn't say why".into()),
        });
    });
    let url = NSURL::fileURLWithPath_isDirectory(&path(app), true);
    NSWorkspace::sharedWorkspace().openApplicationAtURL_configuration_completionHandler(&url, &conf, Some(&done));
    let until = Instant::now() + OPEN_LIMIT;
    loop {
        match rx.try_recv() {
            Ok(Ok(pid)) if pid > 1 => return Ok(pid as u32),
            Ok(Ok(_)) => return Err(Failed { why: format!("{} ended as soon as it opened", app.display()), maybe_later: true }),
            Ok(Err(e)) => return Err(format!("macOS can't open {}: {e}", app.display()).into()),
            Err(_) if Instant::now() >= until => {
                return Err(Failed { why: format!("macOS didn't open {} in time", app.display()), maybe_later: true })
            }
            Err(_) => screen::turn(Duration::from_millis(5)),
        }
    }
}

/// Route B for a program that isn't an app (the tests' fake): a shell starts it and ends, so
/// launchd is the parent, as it would be.
fn detached(s: &Start, args: &[String]) -> Result<u32, String> {
    let mut sh = Command::new("/bin/sh");
    sh.arg("-c").arg(r#""$0" "$@" </dev/null >/dev/null 2>&1 & echo $!"#).arg(&s.exe).args(args);
    sh.env(KEY_ENV, &s.key).stdin(Stdio::null()).stderr(Stdio::null());
    if let Some(d) = &s.cwd {
        sh.current_dir(d);
    }
    let out = sh.output().map_err(|e| format!("can't start {}: {e}", s.exe.display()))?;
    let pid = String::from_utf8_lossy(&out.stdout).trim().parse().ok().filter(|p| *p > 1);
    pid.ok_or_else(|| format!("can't start {}", s.exe.display()))
}

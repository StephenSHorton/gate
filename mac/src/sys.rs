//! macOS system calls: processes, memory, kqueue, locks. No AppKit or CoreGraphics here, so the
//! holder's guard thread may call all of it.

use crate::mem::{self, Pages, ProcArgs};
use crate::record::{self, Id, Keyed, Look, Verdict};
use crate::tree::{self, Kind, Proc, Snapshot};
use crate::wire::KEY_ENV;
use std::ffi::{c_int, c_void};
use std::fs::File;
use std::io;
use std::mem::{size_of, zeroed, MaybeUninit};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

// ---------------------------------------------------------------------------------------------
// Small things

pub fn uid() -> u32 {
    unsafe { libc::geteuid() }
}

/// Milliseconds of awake time: the clock stops while the Mac sleeps.
pub fn awake_ms() -> u64 {
    let mut t: libc::timespec = unsafe { zeroed() };
    unsafe { libc::clock_gettime(libc::CLOCK_UPTIME_RAW, &mut t) };
    t.tv_sec as u64 * 1000 + t.tv_nsec as u64 / 1_000_000
}

/// Microseconds since 1970, the clock process start times are in.
pub fn now_us() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_micros() as u64
}

/// `n` random bytes as hex.
pub fn random_hex(n: usize) -> String {
    let mut b = vec![0u8; n];
    unsafe { libc::arc4random_buf(b.as_mut_ptr().cast(), n) };
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// The per-user temp folder, whatever `TMPDIR` says.
pub fn user_temp() -> PathBuf {
    let mut buf = vec![0u8; 1024];
    let n = unsafe { libc::confstr(libc::_CS_DARWIN_USER_TEMP_DIR, buf.as_mut_ptr().cast(), buf.len()) };
    if n == 0 || n > buf.len() {
        return std::env::temp_dir();
    }
    buf.truncate(n - 1); // the final zero
    PathBuf::from(String::from_utf8_lossy(&buf).into_owned())
}

// ---------------------------------------------------------------------------------------------
// Processes

fn bsd_info(pid: u32) -> io::Result<libc::proc_bsdinfo> {
    let mut info = MaybeUninit::<libc::proc_bsdinfo>::zeroed();
    let size = size_of::<libc::proc_bsdinfo>() as c_int;
    let n = unsafe { libc::proc_pidinfo(pid as c_int, libc::PROC_PIDTBSDINFO, 0, info.as_mut_ptr().cast(), size) };
    if n <= 0 {
        return Err(io::Error::last_os_error());
    }
    if n < size {
        return Err(io::Error::other("short process info"));
    }
    Ok(unsafe { info.assume_init() })
}

/// The user a process belongs to, if that isn't us. Unlike the rest, macOS tells this to anyone.
fn other_user(pid: u32) -> Option<u32> {
    let mut info = MaybeUninit::<libc::proc_bsdshortinfo>::zeroed();
    let size = size_of::<libc::proc_bsdshortinfo>() as c_int;
    let n = unsafe { libc::proc_pidinfo(pid as c_int, libc::PROC_PIDT_SHORTBSDINFO, 0, info.as_mut_ptr().cast(), size) };
    (n == size).then(|| unsafe { info.assume_init() }.pbsi_uid).filter(|u| *u != uid())
}

fn created(b: &libc::proc_bsdinfo) -> u64 {
    b.pbi_start_tvsec * 1_000_000 + b.pbi_start_tvusec
}

pub fn look(pid: u32) -> Look {
    match bsd_info(pid) {
        Ok(b) if b.pbi_status == libc::SZOMB => Look::Gone,
        Ok(b) => Look::Is { uid: b.pbi_uid, created: created(&b) },
        Err(e) if e.raw_os_error() == Some(libc::ESRCH) => Look::Gone,
        // Another user's: whatever we knew by this pid is gone, and no start time of ours is 0.
        Err(_) => other_user(pid).map_or(Look::Unreadable, |uid| Look::Is { uid, created: 0 }),
    }
}

/// A running process by its pid.
pub fn id_of(pid: u32) -> Option<Id> {
    match look(pid) {
        Look::Is { created, .. } => Some(Id { pid, created }),
        _ => None,
    }
}

pub fn me() -> Option<Id> {
    id_of(std::process::id())
}

pub fn prove(id: Id) -> Verdict {
    record::prove(id, look(id.pid), uid())
}

/// Kills a process that is proven ours right now; tells what it was.
pub fn kill_proven(id: Id) -> Verdict {
    let v = prove(id);
    if v == Verdict::Ours {
        unsafe { libc::kill(id.pid as i32, libc::SIGKILL) };
    }
    v
}

/// What a process runs, under a Studio whose program is called `studio`.
pub fn kind(id: Id, studio: &str) -> Kind {
    let path = program(id.pid);
    // Read after the path, so it is this process's.
    match path.filter(|_| id_of(id.pid) == Some(id)) {
        Some(p) => tree::kind_of(&p, studio),
        None => Kind::Unknown,
    }
}

/// Kills a process of a Studio's tree, unless it is, or may be, a Studio itself: that one may be
/// the person's. `Unknown` when it is left alone.
pub fn kill_child(id: Id, studio: &str) -> Verdict {
    match prove(id) {
        Verdict::Ours if kind(id, studio) == Kind::Other => kill_proven(id),
        Verdict::Ours => Verdict::Unknown,
        v => v,
    }
}

fn all_pids() -> Option<Vec<u32>> {
    // With no buffer it answers with a count; leave room for those started meanwhile.
    let n = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    if n <= 0 {
        return None;
    }
    let mut pids = vec![0 as libc::pid_t; n as usize * 2 + 64];
    let bytes = (pids.len() * size_of::<libc::pid_t>()) as c_int;
    let n = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes) };
    if n <= 0 {
        return None;
    }
    pids.truncate(n as usize);
    Some(pids.into_iter().filter(|p| *p > 1).map(|p| p as u32).collect())
}

/// This user's living processes; `None` if they can't be listed.
pub fn snapshot() -> Option<Snapshot> {
    let mut out = Snapshot::default();
    let me = uid();
    for pid in all_pids()? {
        match bsd_info(pid) {
            Ok(b) if b.pbi_status == libc::SZOMB || b.pbi_uid != me => {}
            Ok(b) => out.procs.push(Proc { id: Id { pid, created: created(&b) }, ppid: b.pbi_ppid }),
            Err(e) if e.raw_os_error() == Some(libc::ESRCH) => {}
            Err(_) if other_user(pid).is_some() => {}
            Err(_) => out.unreadable.push(pid),
        }
    }
    Some(out)
}

/// A process's arguments and environment; `None` if macOS won't say.
pub fn args_of(pid: u32) -> Option<ProcArgs> {
    let mut max: c_int = 0;
    let mut len = size_of::<c_int>();
    let mut mib = [libc::CTL_KERN, libc::KERN_ARGMAX];
    let r = unsafe { libc::sysctl(mib.as_mut_ptr(), 2, (&raw mut max).cast(), &mut len, std::ptr::null_mut(), 0) };
    if r != 0 || max <= 0 {
        return None;
    }
    let mut buf = vec![0u8; max as usize];
    let mut len = buf.len();
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid as c_int];
    let r = unsafe { libc::sysctl(mib.as_mut_ptr(), 3, buf.as_mut_ptr().cast(), &mut len, std::ptr::null_mut(), 0) };
    if r != 0 {
        return None;
    }
    mem::parse_args(&buf[..len.min(buf.len())])
}

/// This user's processes with the gate key in their environment, for a record without a pid.
pub fn keyed() -> Option<Vec<Keyed>> {
    let me = uid();
    let keyed = |p: Proc| {
        let a = args_of(p.id.pid)?;
        let key = Some(a.env_var(KEY_ENV)?.to_string());
        let program = exe_path(p.id.pid).unwrap_or(a.exe);
        // The start time is read again after the rest, so all of it is of the same process.
        let id = id_of(p.id.pid).filter(|i| *i == p.id)?;
        Some(Keyed { id, uid: me, key, ppid: p.ppid, program, args: a.args })
    };
    Some(snapshot()?.procs.into_iter().filter_map(keyed).collect())
}

fn exe_path(pid: u32) -> Option<String> {
    let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let n = unsafe { libc::proc_pidpath(pid as c_int, buf.as_mut_ptr().cast(), buf.len() as u32) };
    if n <= 0 {
        return None;
    }
    buf.truncate(n as usize);
    Some(String::from_utf8_lossy(&buf).into_owned())
}

/// The program a process runs. It comes from the arguments when the path can't be read.
pub fn program(pid: u32) -> Option<String> {
    exe_path(pid).or_else(|| args_of(pid).map(|a| a.exe))
}

/// This user's processes of that program name, whatever its case.
pub fn pids_named(name: &str) -> Result<Vec<u32>, String> {
    let snap = snapshot().ok_or("gate can't list this Mac's processes")?;
    let named = |pid: &u32| {
        program(*pid).is_some_and(|p| p.rsplit('/').next().unwrap_or("").eq_ignore_ascii_case(name))
    };
    Ok(snap.procs.iter().map(|p| p.id.pid).filter(named).collect())
}

/// The same with each one's arguments (`args[0]` is the program); none if they can't be read. For
/// a moment that is so of any that is starting or ending: it is asked again, and left out once it
/// has ended.
pub fn list_named(name: &str) -> Result<Vec<(u32, Vec<String>)>, String> {
    let with_args = |pid: u32| {
        let mut waits = [5, 10, 20, 40, 80].into_iter();
        loop {
            if let Some(a) = args_of(pid) {
                return Some((pid, a.args));
            }
            if look(pid) == Look::Gone {
                return None;
            }
            let Some(ms) = waits.next() else { return Some((pid, vec![])) };
            std::thread::sleep(Duration::from_millis(ms));
        }
    };
    Ok(pids_named(name)?.into_iter().filter_map(with_args).collect())
}

/// The paths of the files a process has open; those that can't be read are left out.
pub fn open_files(pid: u32) -> Vec<PathBuf> {
    // <sys/proc_info.h>: proc_fdinfo is {i32 fd, u32 type}; vnode_fdinfowithpath is proc_fileinfo
    // (24 bytes), vnode_info (152), then the path.
    const LIST_FDS: c_int = 1;
    const VNODE: u32 = 1;
    const VNODE_PATH: c_int = 2;
    const PATH_AT: usize = 24 + 152;
    const SIZE: usize = PATH_AT + 1024;
    let size_of_fd = size_of::<[u32; 2]>();
    let n = unsafe { libc::proc_pidinfo(pid as c_int, LIST_FDS, 0, std::ptr::null_mut(), 0) };
    if n <= 0 {
        return vec![];
    }
    let mut fds = vec![[0u32; 2]; n as usize / size_of_fd + 32];
    let n = unsafe { libc::proc_pidinfo(pid as c_int, LIST_FDS, 0, fds.as_mut_ptr().cast(), (fds.len() * size_of_fd) as c_int) };
    fds.truncate(n.max(0) as usize / size_of_fd);
    fds.iter()
        .filter(|f| f[1] == VNODE)
        .filter_map(|f| {
            let mut buf = [0u64; SIZE / 8];
            let n = unsafe { proc_pidfdinfo(pid as c_int, f[0] as c_int, VNODE_PATH, buf.as_mut_ptr().cast(), SIZE as c_int) };
            if n != SIZE as c_int {
                return None;
            }
            let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), SIZE) };
            let path = &bytes[PATH_AT..];
            let end = path.iter().position(|b| *b == 0)?;
            use std::os::unix::ffi::OsStrExt;
            (end > 0).then(|| PathBuf::from(std::ffi::OsStr::from_bytes(&path[..end])))
        })
        .collect()
}

unsafe extern "C" {
    // <libproc.h>
    fn proc_pidfdinfo(pid: c_int, fd: c_int, flavor: c_int, buf: *mut c_void, size: c_int) -> c_int;
    fn proc_listpidspath(kind: u32, info: u32, path: *const libc::c_char, flags: u32, buf: *mut libc::c_void, size: i32) -> i32;
}

/// Whether a process of this user has `path` open (or works in it). True when that can't be told.
pub fn open_somewhere(path: &Path) -> bool {
    const UID_ONLY: u32 = 4; // <sys/proc_info.h>
    const EXCLUDE_EVENT_ONLY: u32 = 2;
    use std::os::unix::ffi::OsStrExt;
    let Ok(c) = std::ffi::CString::new(path.as_os_str().as_bytes()) else { return true };
    let mut pids = [0i32; 64];
    let size = std::mem::size_of_val(&pids) as i32;
    unsafe { proc_listpidspath(UID_ONLY, uid(), c.as_ptr(), EXCLUDE_EVENT_ONLY, pids.as_mut_ptr().cast(), size) != 0 }
}

/// Waits until a process is gone, or the time is up (false).
pub fn wait_exit(pid: u32, timeout: Duration) -> bool {
    let until = Instant::now() + timeout;
    let kq = Kq::new().and_then(|kq| kq.watch_exit(pid).map(|()| kq));
    let kq = match kq {
        Ok(kq) => Some(kq),
        Err(e) if e.raw_os_error() == Some(libc::ESRCH) => return true,
        Err(_) => None,
    };
    loop {
        if look(pid) == Look::Gone {
            return true;
        }
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return false;
        }
        match &kq {
            Some(kq) => {
                if kq.wait(left).iter().any(|e| matches!(e, Event::Exit(_))) {
                    return true;
                }
            }
            None => std::thread::sleep(left.min(Duration::from_millis(20))),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Memory and CPU

fn rusage(pid: u32) -> Option<libc::rusage_info_v4> {
    let mut r = MaybeUninit::<libc::rusage_info_v4>::zeroed();
    let ok = unsafe { libc::proc_pid_rusage(pid as c_int, libc::RUSAGE_INFO_V4, r.as_mut_ptr().cast()) };
    (ok == 0).then(|| unsafe { r.assume_init() })
}

/// A process's physical footprint in bytes: what Activity Monitor calls its memory.
pub fn footprint(pid: u32) -> Option<u64> {
    rusage(pid).map(|r| r.ri_phys_footprint)
}

/// CPU time a process has used.
#[allow(deprecated)] // the mach2 crate isn't worth one call
pub fn cpu_time(pid: u32) -> Option<Duration> {
    let r = rusage(pid)?;
    let mut t: libc::mach_timebase_info = unsafe { zeroed() };
    if unsafe { libc::mach_timebase_info(&mut t) } != 0 || t.denom == 0 {
        return None;
    }
    let ticks = r.ri_user_time as u128 + r.ri_system_time as u128;
    Some(Duration::from_nanos((ticks * t.numer as u128 / t.denom as u128) as u64))
}

#[allow(deprecated)]
pub fn free_ram_bytes() -> Result<u64, String> {
    let mut vm = MaybeUninit::<libc::vm_statistics64>::zeroed();
    let mut count = libc::HOST_VM_INFO64_COUNT;
    let r = unsafe { libc::host_statistics64(libc::mach_host_self(), libc::HOST_VM_INFO64, vm.as_mut_ptr().cast(), &mut count) };
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    if r != 0 || page <= 0 {
        return Err(format!("gate can't read this Mac's free memory (host_statistics64: {r})"));
    }
    // Zeroed first: an older macOS fills in less of it.
    let vm = unsafe { vm.assume_init() };
    let pages = Pages {
        free: vm.free_count.into(),
        speculative: vm.speculative_count.into(),
        file_backed: vm.external_page_count.into(),
        purgeable: vm.purgeable_count.into(),
    };
    Ok(mem::free_ram(pages, page as u64))
}

fn sysctl_value<T: Copy + Default>(name: &std::ffi::CStr) -> Option<T> {
    let mut v = T::default();
    let mut len = size_of::<T>();
    let r = unsafe { libc::sysctlbyname(name.as_ptr(), (&raw mut v).cast::<c_void>(), &mut len, std::ptr::null_mut(), 0) };
    (r == 0 && len == size_of::<T>()).then_some(v)
}

/// All the RAM in this Mac.
pub fn total_ram_bytes() -> Option<u64> {
    sysctl_value::<u64>(c"hw.memsize")
}

/// Whether macOS says memory isn't short; one that won't say is taken to be fine.
pub fn pressure_normal() -> bool {
    sysctl_value::<c_int>(c"kern.memorystatus_vm_pressure_level").is_none_or(|level| level <= 1)
}

// ---------------------------------------------------------------------------------------------
// kqueue

/// The kernel's event queue. Any thread may [`Kq::wake`] it; one waits.
pub struct Kq(OwnedFd);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// Something to read (or end-of-file) on the file watched with this tag.
    Read(u64),
    Exit(u32),
    Signal(c_int),
    Wake,
}

impl Kq {
    pub fn new() -> io::Result<Kq> {
        let fd = unsafe { libc::kqueue() };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let kq = Kq(unsafe { OwnedFd::from_raw_fd(fd) });
        unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
        kq.change(0, libc::EVFILT_USER, libc::EV_ADD | libc::EV_CLEAR, 0, 0)?;
        Ok(kq)
    }

    fn change(&self, ident: usize, filter: i16, flags: u16, fflags: u32, tag: u64) -> io::Result<()> {
        let ev = libc::kevent { ident, filter, flags, fflags, data: 0, udata: tag as usize as *mut c_void };
        let r = unsafe { libc::kevent(self.0.as_raw_fd(), &ev, 1, std::ptr::null_mut(), 0, std::ptr::null()) };
        if r < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Fails with ESRCH if the process is gone already. Check its start time after this.
    pub fn watch_exit(&self, pid: u32) -> io::Result<()> {
        self.change(pid as usize, libc::EVFILT_PROC, libc::EV_ADD | libc::EV_ONESHOT, libc::NOTE_EXIT, 0)
    }

    /// Until the file is closed.
    pub fn watch_read(&self, fd: RawFd, tag: u64) -> io::Result<()> {
        self.change(fd as usize, libc::EVFILT_READ, libc::EV_ADD, 0, tag)
    }

    /// The signal must be ignored (`SIG_IGN`), or it still does what it does.
    pub fn watch_signal(&self, sig: c_int) -> io::Result<()> {
        self.change(sig as usize, libc::EVFILT_SIGNAL, libc::EV_ADD, 0, 0)
    }

    pub fn wake(&self) {
        let _ = self.change(0, libc::EVFILT_USER, 0, libc::NOTE_TRIGGER, 0);
    }

    /// What happened, or nothing by the time limit.
    pub fn wait(&self, timeout: Duration) -> Vec<Event> {
        let secs = timeout.as_secs().min(24 * 3600) as libc::time_t;
        let t = libc::timespec { tv_sec: secs, tv_nsec: timeout.subsec_nanos() as _ };
        let mut evs: [libc::kevent; 16] = unsafe { zeroed() };
        let n = unsafe { libc::kevent(self.0.as_raw_fd(), std::ptr::null(), 0, evs.as_mut_ptr(), 16, &t) };
        let event = |e: &libc::kevent| {
            let (ident, udata) = (e.ident, e.udata); // packed: copied out
            match e.filter {
                libc::EVFILT_READ => Some(Event::Read(udata as usize as u64)),
                libc::EVFILT_PROC => Some(Event::Exit(ident as u32)),
                libc::EVFILT_SIGNAL => Some(Event::Signal(ident as c_int)),
                libc::EVFILT_USER => Some(Event::Wake),
                _ => None,
            }
        };
        evs.iter().take(n.max(0) as usize).filter_map(event).collect()
    }
}

// ---------------------------------------------------------------------------------------------
// Locks

/// Takes an exclusive lock on a file, making it if needed: `Ok(None)` if someone has it. The lock
/// goes when the file is closed, also by dying. It is of the file that has that name now: one
/// removed and made again in between doesn't count.
pub fn try_lock(path: &Path) -> Result<Option<File>, String> {
    let err = |e: io::Error| format!("can't lock {}: {e}", path.display());
    for _ in 0..5 {
        let f = File::options().read(true).write(true).create(true).truncate(false).open(path).map_err(err)?;
        if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            let e = io::Error::last_os_error();
            return if e.raw_os_error() == Some(libc::EWOULDBLOCK) { Ok(None) } else { Err(err(e)) };
        }
        if same_file(&f, path) {
            return Ok(Some(f));
        }
    }
    Err(format!("can't lock {}: it keeps being replaced", path.display()))
}

/// Whether the open file is still the one with that name.
pub fn same_file(f: &File, path: &Path) -> bool {
    match (f.metadata(), std::fs::metadata(path)) {
        (Ok(a), Ok(b)) => (a.dev(), a.ino()) == (b.dev(), b.ino()),
        _ => false,
    }
}

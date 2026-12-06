//! What the tests that start the fake Studio (`examples/gate-fake-studio.rs`) share. Each test
//! file uses some of it.
#![allow(dead_code)]

use std::path::PathBuf;

/// The fake Studio's process name.
pub fn fake_name() -> String {
    format!("gate-fake-studio{}", std::env::consts::EXE_SUFFIX)
}

/// `cargo test` builds examples next to the test binaries: target/<profile>/examples.
pub fn fake_studio() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    let profile = exe.parent().unwrap().parent().unwrap();
    let fake = profile.join("examples").join(fake_name());
    assert!(
        fake.is_file(),
        "{} is missing: run plain `cargo test` (it builds examples), or `cargo build --example gate-fake-studio` first",
        fake.display()
    );
    fake
}

/// A fresh temporary folder `<name>-<pid>`. On a Mac its canonical path (the temp folder is
/// under `/var`, a link to `/private/var`), as command lines and git name it.
pub fn temp_folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    if cfg!(windows) {
        dir
    } else {
        dir.canonicalize().unwrap()
    }
}

/// Kills a process from outside gate, as a crash would end it.
pub fn kill(pid: u32) {
    #[cfg(windows)]
    gate::runner::kill_pid(pid).unwrap();
    #[cfg(not(windows))]
    assert!(std::process::Command::new("kill").args(["-9", &pid.to_string()]).status().unwrap().success(), "kill -9 {pid}");
}

/// Waits for a process to exit. Made while the process surely lives, so a reused pid can't fool
/// it, and an exited process still held open (or not reaped yet) elsewhere counts as exited.
#[cfg(windows)]
pub struct Watch(windows::Win32::Foundation::HANDLE);

#[cfg(windows)]
impl Watch {
    pub fn new(pid: u32) -> Watch {
        use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE};
        Watch(unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) }.expect("open process to watch"))
    }

    pub fn exited_within(&self, timeout: std::time::Duration) -> bool {
        use windows::Win32::Foundation::WAIT_OBJECT_0;
        use windows::Win32::System::Threading::WaitForSingleObject;
        unsafe { WaitForSingleObject(self.0, timeout.as_millis() as u32) == WAIT_OBJECT_0 }
    }
}

#[cfg(windows)]
impl Drop for Watch {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

#[cfg(target_os = "macos")]
#[allow(unused_imports)]
pub use mac::Watch;

/// [`Watch`] on kqueue. The calls are declared here: the tests have no `libc`.
#[cfg(target_os = "macos")]
mod mac {
    use std::cell::Cell;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::time::{Duration, Instant};

    /// `struct kevent` of `<sys/event.h>`.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Kevent {
        ident: usize,
        filter: i16,
        flags: u16,
        fflags: u32,
        data: isize,
        udata: usize,
    }

    #[repr(C)]
    struct Timespec {
        secs: i64,
        nanos: i64,
    }

    extern "C" {
        fn kqueue() -> i32;
        fn kevent(kq: i32, changes: *const Kevent, n_changes: i32, events: *mut Kevent, n_events: i32, timeout: *const Timespec) -> i32;
    }

    const EVFILT_PROC: i16 = -5;
    const EV_ADD: u16 = 0x1;
    const EV_ERROR: u16 = 0x4000;
    const NOTE_EXIT: u32 = 0x8000_0000;

    pub struct Watch {
        kq: OwnedFd,
        exited: Cell<bool>,
    }

    impl Watch {
        pub fn new(pid: u32) -> Watch {
            let fd = unsafe { kqueue() };
            assert!(fd >= 0, "kqueue: {}", std::io::Error::last_os_error());
            let kq = unsafe { OwnedFd::from_raw_fd(fd) };
            let add = Kevent { ident: pid as usize, filter: EVFILT_PROC, flags: EV_ADD, fflags: NOTE_EXIT, data: 0, udata: 0 };
            let n = unsafe { kevent(kq.as_raw_fd(), &add, 1, std::ptr::null_mut(), 0, std::ptr::null()) };
            assert!(n == 0, "watch process {pid}: {}", std::io::Error::last_os_error());
            Watch { kq, exited: Cell::new(false) }
        }

        /// The exit is told once, so it is remembered.
        pub fn exited_within(&self, timeout: Duration) -> bool {
            let until = Instant::now() + timeout;
            while !self.exited.get() {
                let left = until.saturating_duration_since(Instant::now());
                let wait = Timespec { secs: left.as_secs() as i64, nanos: left.subsec_nanos() as i64 };
                let mut ev = Kevent { ident: 0, filter: 0, flags: 0, fflags: 0, data: 0, udata: 0 };
                let n = unsafe { kevent(self.kq.as_raw_fd(), std::ptr::null(), 0, &mut ev, 1, &wait) };
                if n > 0 && ev.filter == EVFILT_PROC && ev.flags & EV_ERROR == 0 && ev.fflags & NOTE_EXIT != 0 {
                    self.exited.set(true);
                } else if left.is_zero() {
                    break;
                }
            }
            self.exited.get()
        }
    }
}

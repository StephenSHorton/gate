//! What the holder sees of a Studio's windows, and hiding them. Only the holder's main thread
//! calls this: AppKit's values refresh when its run loop turns ([`turn`]). No `NSApplication` is
//! ever made, so the holder has no Dock icon.

use crate::hide::Look;
use crate::record::{Id, Verdict};
use crate::route;
use crate::sys;
use crate::tree::Kind;
use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{NSObjectProtocol, ProtocolObject};
use objc2_app_kit::{NSRunningApplication, NSWorkspace, NSWorkspaceWillPowerOffNotification};
use objc2_core_foundation::{kCFRunLoopDefaultMode, CFDictionary, CFNumber, CFRetained, CFRunLoop, CFString, CFArray};
use objc2_core_graphics::{kCGNullWindowID, kCGWindowOwnerPID, CGSessionCopyCurrentDictionary, CGWindowListCopyWindowInfo, CGWindowListOption};
use objc2_foundation::NSNotification;
use std::path::{Path, PathBuf};
use std::ptr::NonNull;
use std::time::{Duration, Instant};

/// Whether this process runs in someone's logged-in desktop session (not bare SSH).
pub fn has_desktop() -> bool {
    CGSessionCopyCurrentDictionary().is_some()
}

/// Turns the run loop for this long.
pub fn turn(time: Duration) {
    let until = Instant::now() + time;
    let mode = unsafe { kCFRunLoopDefaultMode };
    CFRunLoop::run_in_mode(mode, time.as_secs_f64(), false);
    // With nothing to wait for it comes back at once.
    std::thread::sleep(until.saturating_duration_since(Instant::now()));
}

/// Calls back when the person logs out, restarts or shuts down. Lasts as long as what it returns.
pub fn on_power_off(f: impl Fn() + 'static) -> Retained<ProtocolObject<dyn NSObjectProtocol>> {
    let block = RcBlock::new(move |_: NonNull<NSNotification>| f());
    let center = NSWorkspace::sharedWorkspace().notificationCenter();
    // Safety: no object to filter by, and with no queue the block runs on the posting thread,
    // which is this one.
    unsafe { center.addObserverForName_object_queue_usingBlock(Some(NSWorkspaceWillPowerOffNotification), None, None, &block) }
}

/// Looks at and hides the windows of one Studio, or pretends to for a fake one.
pub struct Screen {
    fake: Option<PathBuf>,
    program: String,
}

impl Screen {
    /// `GATE_FAKE_SCREEN` (tests) counts only for a program that isn't an app.
    pub fn new(exe: &Path) -> Screen {
        let fake = std::env::var_os("GATE_FAKE_SCREEN").map(PathBuf::from);
        let program = exe.file_name().unwrap_or_default().to_string_lossy().into_owned();
        Screen { fake: fake.filter(|_| route::app_of(exe).is_none()), program }
    }

    pub fn look(&self, ids: &[Id]) -> Look {
        if let Some(f) = &self.fake {
            return Look::from_text(&std::fs::read_to_string(f).unwrap_or_default());
        }
        let ours = |pid: i32| ids.iter().any(|i| i.pid as i32 == pid);
        let front = NSWorkspace::sharedWorkspace().frontmostApplication();
        Look {
            on_screen: window_owners().into_iter().any(ours),
            frontmost: front.is_some_and(|a| ours(a.processIdentifier())),
            unhidden: ids.iter().filter_map(app).any(|a| !a.isHidden()),
        }
    }

    /// The first of `ids` is the Studio. Asks every one of them that isn't hidden to hide. The answer of `hide()` means nothing
    /// (spike M1): the next look tells.
    pub fn hide(&self, ids: &[Id]) {
        if self.fake.is_some() {
            return;
        }
        for id in ids {
            if let Some(a) = app(id).filter(|a| !a.isHidden()) {
                // Never the person's app that has its pid by now, nor another Studio.
                let ours = ids.first() == Some(id) || sys::kind(*id, &self.program) == Kind::Other;
                if ours && sys::prove(*id) == Verdict::Ours {
                    a.hide();
                }
            }
        }
    }
}

/// The app a process is, if it is one.
fn app(id: &Id) -> Option<Retained<NSRunningApplication>> {
    NSRunningApplication::runningApplicationWithProcessIdentifier(id.pid as i32)
}

/// The pids that own windows on the screen.
fn window_owners() -> Vec<i32> {
    let option = CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements;
    let Some(list) = CGWindowListCopyWindowInfo(option, kCGNullWindowID) else { return Vec::new() };
    // Safety: the list holds dictionaries with string keys, whose owner pids are numbers.
    let list: CFRetained<CFArray<CFDictionary<CFString, CFNumber>>> = unsafe { CFRetained::cast_unchecked(list) };
    let key = unsafe { kCGWindowOwnerPID };
    list.iter().filter_map(|w| w.get(key)?.as_i32()).collect()
}

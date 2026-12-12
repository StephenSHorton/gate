//! Mac only: how a double-clicked file reaches the window (design section 2 "How the file
//! reaches gate-view", spike S3). Finder never puts it in argv: AppKit calls
//! `application:openURLs:` on the app's delegate. winit 0.30 installs a delegate of its own
//! without that method (AppKit then says the file "could not be opened") and panics when the
//! delegate is replaced, so [`install`] adds the method to winit's class.
//!
//! **This leans on winit's internals**: the class name [`DELEGATE_CLASS`], and that the class
//! has no `application:openURLs:` of its own. `viewer/tests/mac_open.rs` fails when either
//! changes. With winit 0.31 (no delegate of its own) this becomes a plain
//! `NSApplicationDelegate` set after `EventLoop::new`.
//!
//! Files wait in a queue ([`take_opened`]): the ones the app was launched with arrive before the
//! loop's first callback, later ones between callbacks, each with a wake-up through the loop's
//! proxy.

use std::ffi::CStr;
use std::path::PathBuf;
use std::sync::Mutex;

use objc2::runtime::{AnyClass, AnyObject, Imp, Sel};
use objc2::{class, ffi, msg_send, sel, MainThreadMarker};
use objc2_app_kit::NSApplication;
use objc2_core_foundation::{kCFUserNotificationStopAlertLevel, CFString, CFUserNotification};
use objc2_foundation::{NSArray, NSString, NSURL};
use winit::event_loop::{EventLoop, EventLoopProxy};

/// The class winit 0.30 gives the app's delegate.
pub const DELEGATE_CLASS: &CStr = c"WinitApplicationDelegate";

static OPENED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
static WAKE: Mutex<Option<EventLoopProxy<()>>> = Mutex::new(None);

/// The files macOS asked this app to open since the last call.
pub fn take_opened() -> Vec<PathBuf> {
    std::mem::take(&mut *OPENED.lock().unwrap_or_else(|e| e.into_inner()))
}

/// `-[delegate application:openURLs:]`.
unsafe extern "C-unwind" fn open_urls(_this: *mut AnyObject, _cmd: Sel, _app: *mut AnyObject, urls: *mut NSArray<NSURL>) {
    // SAFETY: AppKit passes a valid array for the length of the call.
    let Some(urls) = (unsafe { urls.as_ref() }) else { return };
    let files = urls.iter().filter(|u| u.isFileURL()).filter_map(|u| u.path()).map(|p| PathBuf::from(p.to_string()));
    OPENED.lock().unwrap_or_else(|e| e.into_inner()).extend(files);
    if let Some(p) = &*WAKE.lock().unwrap_or_else(|e| e.into_inner()) {
        // Fails only when the loop is gone, and the app with it.
        let _ = p.send_event(());
    }
}

/// Makes macOS's "open this file" reach [`take_opened`], waking `event_loop` with a user event.
/// Call it between `EventLoop::new` and `run_app`.
pub fn install(event_loop: &EventLoop<()>) -> Result<(), String> {
    let mtm = MainThreadMarker::new().ok_or("not on the main thread")?;
    // AppKit can take a plain argument for a file to open; `gate-view <file>` would then get its
    // file twice, from argv and through openURLs. macOS 27 doesn't do it with or without this,
    // so this only guards older ones.
    // SAFETY: registerDefaults: takes a dictionary of property-list values.
    unsafe {
        let key = NSString::from_str("NSTreatUnknownArgumentsAsOpen");
        let no = NSString::from_str("NO");
        let dict: *mut AnyObject = msg_send![class!(NSDictionary), dictionaryWithObject: &*no, forKey: &*key];
        let defaults: *mut AnyObject = msg_send![class!(NSUserDefaults), standardUserDefaults];
        let _: () = msg_send![defaults, registerDefaults: dict];
    }
    let delegate = NSApplication::sharedApplication(mtm).delegate().ok_or("the app has no delegate")?;
    let object: &AnyObject = (*delegate).as_ref();
    let class = object.class();
    if class.name() != DELEGATE_CLASS {
        return Err(format!("the app's delegate is {}, not winit's {}", class.name().to_string_lossy(), DELEGATE_CLASS.to_string_lossy()));
    }
    let method = sel!(application:openURLs:);
    if class.instance_method(method).is_some() {
        return Err(format!("{} already has application:openURLs:", DELEGATE_CLASS.to_string_lossy()));
    }
    // SAFETY: the function has the method's signature (void, self, _cmd, NSApplication*,
    // NSArray*), which the type string says; the class is registered and lives forever.
    let added = unsafe {
        let imp = std::mem::transmute::<unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut NSArray<NSURL>), Imp>(open_urls);
        ffi::class_addMethod((class as *const AnyClass).cast_mut(), method, imp, c"v@:@@".as_ptr())
    };
    if !added.as_bool() {
        return Err(format!("couldn't add application:openURLs: to {}", DELEGATE_CLASS.to_string_lossy()));
    }
    *WAKE.lock().unwrap_or_else(|e| e.into_inner()) = Some(event_loop.create_proxy());
    Ok(())
}

/// A system alert with `msg`. It returns at once and stays up without this process, so it works
/// with no window, from inside a callback, and right before an exit.
pub fn error_box(msg: &str) {
    let (title, msg) = (CFString::from_str("Gate Viewer"), CFString::from_str(msg));
    CFUserNotification::display_notice(0.0, kCFUserNotificationStopAlertLevel, None, None, None, Some(&title), Some(&msg), None);
}

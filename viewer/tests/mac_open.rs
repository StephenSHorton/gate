//! Files double-clicked in Finder reach gate-view through a method added to winit's own app
//! delegate class (`mac_open.rs`). This runs the real winit loop and AppKit's own open-documents
//! event, and fails when a winit update renames that class, gives it the method itself, or stops
//! delivering. It never shows a window, a Dock icon or takes focus: the app's activation policy
//! is Prohibited, and the event is made in this process.
//!
//! No test harness (`harness = false`): macOS runs an event loop only on the main thread.

#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
fn main() {
    mac::main()
}

#[cfg(target_os = "macos")]
mod mac {
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    use gate_view::mac_open::{install, take_opened, DELEGATE_CLASS};
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2::{class, msg_send, Encoding, RefEncode};
    use objc2_foundation::{NSArray, NSString, NSURL};
    use winit::application::ApplicationHandler;
    use winit::event::{StartCause, WindowEvent};
    use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
    use winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};
    use winit::window::WindowId;

    /// The same process, started with a plain file argument: AppKit must not also "open" it.
    const CHILD: &str = "GATE_VIEW_TEST_ARGV";

    /// Carbon's `AEDesc`, only ever behind AppKit's own pointers.
    #[repr(C, packed(2))]
    struct AeDesc {
        kind: u32,
        data: *mut std::ffi::c_void,
    }
    unsafe impl RefEncode for AeDesc {
        const ENCODING_REF: Encoding = Encoding::Pointer(&Encoding::Struct("AEDesc", &[Encoding::UInt, Encoding::Pointer(&Encoding::Pointer(&Encoding::Struct("OpaqueAEDataStorageType", &[])))]));
    }

    fn url(p: &Path) -> objc2::rc::Retained<NSURL> {
        NSURL::fileURLWithPath(&NSString::from_str(p.to_str().unwrap()))
    }

    /// What AppKit does with a double-clicked file, from the delegate on.
    fn call_delegate(files: &[&Path]) {
        let urls = NSArray::from_retained_slice(&files.iter().map(|f| url(f)).collect::<Vec<_>>());
        unsafe {
            let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
            let delegate: *mut AnyObject = msg_send![app, delegate];
            let _: () = msg_send![delegate, application: app, openURLs: &*urls];
        }
    }

    /// Finder's own message (`aevt`/`odoc`), as AppKit gets it.
    fn send_open_event(file: &Path) {
        let code = |s: &[u8; 4]| u32::from_be_bytes(*s);
        unsafe {
            let me: *mut AnyObject = msg_send![class!(NSAppleEventDescriptor), currentProcessDescriptor];
            let list: *mut AnyObject = msg_send![class!(NSAppleEventDescriptor), listDescriptor];
            let item: *mut AnyObject = msg_send![class!(NSAppleEventDescriptor), descriptorWithFileURL: &*url(file)];
            let _: () = msg_send![list, insertDescriptor: item, atIndex: 0isize];
            let event: *mut AnyObject = msg_send![
                class!(NSAppleEventDescriptor),
                appleEventWithEventClass: code(b"aevt"),
                eventID: code(b"odoc"),
                targetDescriptor: me,
                returnID: -1i16,
                transactionID: 0i32
            ];
            let _: () = msg_send![event, setParamDescriptor: list, forKeyword: code(b"----")];
            // Straight to the handlers AppKit installed, where an event from Finder ends up too.
            let reply: *mut AnyObject = msg_send![class!(NSAppleEventDescriptor), nullDescriptor];
            let manager: *mut AnyObject = msg_send![class!(NSAppleEventManager), sharedAppleEventManager];
            let event: *const AeDesc = msg_send![event, aeDesc];
            let reply: *const AeDesc = msg_send![reply, aeDesc];
            let refused: i16 = msg_send![manager, dispatchRawAppleEvent: event, withRawReply: reply.cast_mut(), handlerRefCon: std::ptr::null_mut::<std::ffi::c_void>()];
            assert_eq!(refused, 0, "AppKit has no handler for the open-documents event");
        }
    }

    #[derive(Default)]
    struct Probe {
        at_launch: Vec<PathBuf>,
        later: Vec<PathBuf>,
        send: Option<PathBuf>,
    }

    impl ApplicationHandler for Probe {
        fn resumed(&mut self, el: &ActiveEventLoop) {
            self.at_launch = take_opened();
            match self.send.take() {
                Some(f) => send_open_event(&f),
                // The argv child: give AppKit a moment to open its argument too.
                None => el.set_control_flow(ControlFlow::WaitUntil(Instant::now() + Duration::from_millis(500))),
            }
        }
        fn new_events(&mut self, el: &ActiveEventLoop, cause: StartCause) {
            if matches!(cause, StartCause::ResumeTimeReached { .. }) {
                el.exit();
            }
        }
        fn user_event(&mut self, el: &ActiveEventLoop, _: ()) {
            self.later.extend(take_opened());
            // The launch files' own wake-up comes here too, with nothing left to take.
            if !self.later.is_empty() {
                el.exit();
            }
        }
        fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, _: WindowEvent) {}
    }

    fn event_loop() -> EventLoop<()> {
        EventLoop::builder().with_activation_policy(ActivationPolicy::Prohibited).with_activate_ignoring_other_apps(false).with_default_menu(false).build().unwrap()
    }

    pub fn main() {
        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_secs(30));
            eprintln!("mac_open: no open event arrived in 30 s. Did winit stop calling into its {DELEGATE_CLASS:?}, or AppKit stop calling application:openURLs:?");
            std::process::exit(1);
        });
        let el = event_loop();
        install(&el).unwrap_or_else(|e| panic!("double-clicked files can't reach gate-view: {e}. A winit update changed its app delegate; see viewer/src/mac_open.rs"));
        assert!(AnyClass::get(DELEGATE_CLASS).is_some());

        if std::env::var_os(CHILD).is_some() {
            let mut p = Probe::default();
            el.run_app(&mut p).unwrap();
            assert_eq!([p.at_launch, p.later].concat(), Vec::<PathBuf>::new(), "AppKit opened a file that argv names: it would get two windows");
            return;
        }

        assert!(install(&el).is_err(), "a second install says so");
        // (A file URL holds accents decomposed, as here; the file system takes either form.)
        // At launch AppKit calls the delegate before the loop's first callback.
        let (a, b) = (PathBuf::from("/tmp/gate view/a.rbxm"), PathBuf::from("/tmp/gate view/bu\u{308}.rbxmx"));
        call_delegate(&[&a, &b]);
        let later = std::env::current_exe().unwrap();
        let mut p = Probe { send: Some(later.clone()), ..Default::default() };
        el.run_app(&mut p).unwrap();
        assert_eq!(p.at_launch, [a, b]);
        assert_eq!(p.later.iter().map(|p| p.canonicalize().unwrap()).collect::<Vec<_>>(), [later.canonicalize().unwrap()]);

        let out = std::process::Command::new(&later).arg(&later).env(CHILD, "1").output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        println!("mac_open: files at launch, files later and a file in argv all arrive once");
    }
}

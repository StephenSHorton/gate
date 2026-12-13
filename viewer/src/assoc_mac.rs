//! File association on a Mac (design section 2 "Mac"): `--register [--places] [--take]`,
//! `--unregister`, `--status`.
//!
//! macOS sends documents only to app bundles, so `--register` puts a copy of the
//! `Gate Viewer.app` beside this gate-view into `~/Applications` and registers it with
//! Launch Services. `gate view` itself runs the bare gate-view next to the app: running an app's
//! own binary registers that app, and only `--register` may do that. The app's `Info.plist` (`viewer/macos/Info.plist`) says what it opens, and
//! that is enough: with nobody else claiming models, macOS makes it their default by itself.
//! The default is set by a call only when nobody holds it and macOS didn't pick the app, or
//! with `--take`.
//!
//! Everything goes through [`Mac`]. Tests use [`FakeMac`] (and the file half, [`install_app`] and
//! [`remove_app`], on folders of their own); no test calls [`run`] or [`Real`], which change the
//! person's apps and defaults.
//!
//! The report's keys and exit codes are the Windows ones ([`crate::assoc`]). What differs:
//! - Places are in "Open With" as soon as the app is registered (rank `Alternate` in its
//!   `Info.plist`); `--places` changes something only together with `--take`.
//! - The registered app is always another copy than the one beside gate, so it is stale when its
//!   *version* differs (`staleWhy: "otherVersion"`), not its path.
//! - Which app opens a type is read from Launch Services, never from Spotlight (`mdls` keeps
//!   showing a removed app's types, spike S7).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::assoc::{load_book, save_book, MODEL_EXTS, PLACE_EXTS};
use crate::cli::{Mode, EXIT_ERROR, EXIT_OK, EXIT_REFUSED};

pub const BUNDLE_ID: &str = "com.stephenshorton.gate.viewer";
pub const APP_NAME: &str = "Gate Viewer.app";

/// An app as Launch Services names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct App {
    pub path: String,
    pub id: Option<String>,
}

impl App {
    fn is_gate(&self) -> bool {
        self.id.as_deref().is_some_and(|i| i.eq_ignore_ascii_case(BUNDLE_ID))
    }
}

/// What `--register` touches on a Mac.
pub trait Mac {
    /// The bundle id and version of the app at `path`; `None` when nothing is there.
    fn bundle(&self, path: &Path) -> Result<Option<(String, String)>, String>;
    /// Copies the app at `from` over `to`, without the quarantine mark.
    fn install(&mut self, from: &Path, to: &Path) -> Result<(), String>;
    fn remove(&mut self, app: &Path) -> Result<(), String>;
    /// Tells Launch Services about the app at `path` (or that it's gone) and waits until it knows.
    fn ls_register(&mut self, app: &Path) -> Result<(), String>;
    fn ls_unregister(&mut self, app: &Path) -> Result<(), String>;
    /// Where Launch Services knows apps with gate's bundle id.
    fn registered(&self) -> Vec<String>;
    /// The app that opens files with `ext` (`.rbxm`).
    fn default_app(&self, ext: &str) -> Option<App>;
    /// Whether gate's app is offered for `ext` ("Open With").
    fn offered(&self, ext: &str) -> bool;
    /// Makes the app at `app` open every file with `ext`. macOS may ask the person.
    fn set_default(&mut self, app: &Path, ext: &str) -> Result<(), String>;
}

/// What gate did, so `--unregister` undoes exactly that (`~/.gate/view-assoc.json`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Book {
    /// The installed copy.
    pub app: String,
    pub version: String,
    pub places: bool,
    pub taken: Vec<Taken>,
}

/// An extension whose default `--take` changed, and the app that had it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Taken {
    pub ext: String,
    pub previous: Option<String>,
}

/// The `.app` folder `exe` runs from.
pub fn app_of(exe: &Path) -> Option<PathBuf> {
    let app = exe.parent()?.parent()?.parent()?;
    (exe.parent()?.ends_with("Contents/MacOS") && app.extension()? == "app").then(|| app.to_path_buf())
}

/// The app `--register` installs: the one `exe` runs from, else the one beside it, else the
/// installed copy at `dest` (to register again).
fn source_app(mac: &dyn Mac, exe: &Path, dest: &Path) -> Result<PathBuf, String> {
    let beside = exe.with_file_name(APP_NAME);
    for app in app_of(exe).into_iter().chain([beside.clone(), dest.to_path_buf()]) {
        if ours_at(mac, &app)? {
            return Ok(app);
        }
    }
    Err(format!("there is no {}, and macOS opens files only in apps; unzip the whole release zip into one folder and run gate view --register from there", beside.display()))
}

fn exe_in(app: &str) -> String {
    format!("{app}/Contents/MacOS/gate-view")
}

/// Takes every copy of Gate Viewer but `keep` out of Launch Services (the files stay). Returns
/// what went wrong. A copy comes back when it is run again.
fn forget_others(mac: &mut dyn Mac, keep: &Path) -> Vec<String> {
    let others: Vec<String> = mac.registered().into_iter().filter(|p| *p != text(keep)).collect();
    others.iter().filter_map(|p| mac.ls_unregister(Path::new(p)).err()).collect()
}

/// Refuses to touch an app at gate's path that isn't gate's. `Ok(false)`: nothing there.
fn ours_at(mac: &dyn Mac, app: &Path) -> Result<bool, String> {
    match mac.bundle(app)? {
        None => Ok(false),
        Some((id, _)) if id == BUNDLE_ID => Ok(true),
        Some((id, _)) => Err(format!("{} is another app ({id}), so gate left it alone; move it away and run the command again", app.display())),
    }
}

/// `--register`: `source` is the app to copy ([`source_app`]), `dest` the copy to install.
/// `save` keeps the book: once the app is in place and before each default is changed, so a run
/// stopped half way (a person not answering macOS) can still be undone. An `Err` before the first
/// `save` means nothing was changed; after it, what goes wrong is in the report (`error`).
pub fn register(mac: &mut dyn Mac, prior: Option<Book>, source: &Path, dest: &Path, places: bool, take: bool, save: &mut dyn FnMut(&Book) -> Result<(), String>) -> Result<Value, String> {
    let (_, version) = mac.bundle(source)?.ok_or_else(|| format!("{} is gone", source.display()))?;
    ours_at(mac, dest)?;
    if source != dest {
        mac.install(source, dest)?;
    }
    let mut book = prior.unwrap_or_default();
    let had = !book.app.is_empty();
    let take_places = places && take;
    book.places |= places;
    book.app = text(dest);
    book.version = version;
    save(&book)?;

    let mut errors: Vec<String> = vec![];
    let mut warnings: Vec<String> = vec![];
    if let Err(e) = mac.ls_register(dest) {
        errors.push(e);
    }
    // Running the unzipped app registers that copy too; the installed one should be the one used.
    errors.extend(forget_others(mac, dest));
    let mut defaults = serde_json::Map::new();
    let mut held_by = serde_json::Map::new();
    // All read before any is changed: .rbxl and .rbxlx are one type, so taking one takes both.
    let held: Vec<(&str, bool, Option<App>)> = MODEL_EXTS.iter().map(|e| (*e, true)).chain(PLACE_EXTS.iter().map(|e| (*e, false))).map(|(e, model)| (e, model, mac.default_app(e))).collect();
    let installed = |a: &Option<App>| a.as_ref().is_some_and(|a| a.path == text(dest));
    for (ext, model, held) in held {
        let wants = if model { take || held.is_none() } else { take_places };
        let state = match &held {
            Some(a) if a.is_gate() && (installed(&held) || !wants) => {
                if !installed(&held) {
                    warnings.push(format!("{ext} opens in another copy of Gate Viewer, {}; delete it, or run gate view --register --take", a.path));
                }
                if had {
                    "already"
                } else {
                    "set"
                }
            }
            _ if wants => {
                let previous = held.as_ref().filter(|a| !a.is_gate()).map(|a| a.path.clone());
                let new = previous.is_some() && !book.taken.iter().any(|t| t.ext == ext);
                if new {
                    book.taken.push(Taken { ext: ext.into(), previous });
                    save(&book)?;
                }
                let done = if installed(&mac.default_app(ext)) { Ok(()) } else { mac.set_default(dest, ext) };
                match done {
                    Ok(()) if held.is_some() => "taken",
                    Ok(()) => "set",
                    Err(e) => {
                        if new {
                            book.taken.pop();
                            save(&book)?;
                        }
                        errors.push(format!("{ext} doesn't open in Gate Viewer: {e}"));
                        "failed"
                    }
                }
            }
            Some(a) => {
                held_by.insert(ext.into(), json!(a.path));
                "heldBy"
            }
            None => "openWithOnly",
        };
        defaults.insert(ext.into(), json!(state));
    }
    let refused: Vec<String> = MODEL_EXTS.iter().filter_map(|e| Some(format!("{e} (held by {})", held_by.get(*e)?.as_str()?))).collect();
    if !refused.is_empty() {
        errors.push(format!(
            "{} already open with another app, so Gate Viewer isn't their default; it is in their \"Open With\". To make it the default anyway: gate view --register --take",
            refused.join(", ")
        ));
    }
    let code = match (errors.is_empty(), errors.len() == 1 && !refused.is_empty()) {
        (true, _) => EXIT_OK,
        (_, true) => EXIT_REFUSED,
        _ => EXIT_ERROR,
    };
    let mut report = json!({
        "registered": true,
        "app": book.app,
        "exe": exe_in(&book.app),
        "places": book.places,
        "defaults": defaults,
        "heldBy": held_by,
        "warnings": warnings,
        "exitCode": code,
    });
    if !errors.is_empty() {
        report["error"] = json!(errors.join("; "));
    }
    Ok(report)
}

/// `--unregister`: gives taken defaults back, then removes the installed copy. Returns the
/// report; the caller deletes the book.
pub fn unregister(mac: &mut dyn Mac, book: Option<&Book>) -> Result<Value, String> {
    let Some(book) = book else {
        return Ok(json!({"registered": false, "removed": 0, "restored": [], "leftAlone": [], "warnings": ["nothing to remove: gate view --register never ran for this user (no ~/.gate/view-assoc.json)"]}));
    };
    let app = Path::new(&book.app);
    let there = ours_at(mac, app)?;
    let (mut restored, mut left, mut warnings) = (vec![], vec![], vec![]);
    for t in &book.taken {
        match mac.default_app(&t.ext) {
            Some(a) if a.is_gate() => {
                // Without a previous app, the default goes with gate's app.
                let Some(p) = &t.previous else { continue };
                match mac.set_default(Path::new(p), &t.ext) {
                    Ok(()) => restored.push(json!({"ext": t.ext, "to": p})),
                    Err(e) => warnings.push(format!("{} couldn't go back to {p}: {e}", t.ext)),
                }
            }
            now => left.push(json!({"ext": t.ext, "now": now.map(|a| a.path)})),
        }
    }
    if let Err(e) = mac.ls_unregister(app) {
        warnings.push(e);
    }
    if there {
        mac.remove(app)?;
    }
    warnings.extend(forget_others(mac, app));
    Ok(json!({"registered": false, "app": book.app, "removed": u8::from(there), "restored": restored, "leftAlone": left, "warnings": warnings}))
}

/// Why the installed copy isn't this gate-view (`missing`, `otherVersion`), and what to say.
fn stale(book: &Book, installed: Option<&str>, version: &str) -> Option<(&'static str, String)> {
    match installed {
        None => Some(("missing", format!("associationStale: double-click opened {}, which is gone; run gate view --register again", book.app))),
        Some(v) if v != version => Some(("otherVersion", format!("associationStale: double-click opens Gate Viewer {v} ({}), and this gate-view is {version}; run gate view --register again", book.app))),
        Some(_) => None,
    }
}

/// `--status`: reads only. `exe` and `version` are the running gate-view's.
pub fn status(mac: &dyn Mac, book: Option<&Book>, dest: &Path, exe: &str, version: &str) -> Result<Value, String> {
    let installed = mac.bundle(dest)?.filter(|(id, _)| id == BUNDLE_ID).map(|(_, v)| v);
    let known = mac.registered();
    let app = dest.display().to_string();
    let registered = installed.is_some() && known.contains(&app);
    let stale = book.and_then(|b| stale(b, installed.as_deref(), version));
    let mut warnings: Vec<String> = stale.iter().map(|s| s.1.clone()).collect();
    let mut exts = serde_json::Map::new();
    for ext in MODEL_EXTS.into_iter().chain(PLACE_EXTS) {
        let now = mac.default_app(ext);
        let gate = now.as_ref().is_some_and(App::is_gate);
        let taken_back = !gate && book.is_some_and(|b| b.taken.iter().any(|t| t.ext == ext));
        if taken_back {
            let flags = if PLACE_EXTS.contains(&ext) { "--places --take" } else { "--take" };
            warnings.push(format!("{ext}: gate took its default with --take, and {} has it now; gate view --register {flags} to take it back", now.as_ref().map_or("nobody", |a| a.path.as_str())));
        }
        exts.insert(
            ext.into(),
            json!({
                "default": now.as_ref().map(|a| &a.path),
                "defaultIsGate": gate,
                "heldBy": now.as_ref().filter(|_| !gate).map(|a| &a.path),
                "openWith": mac.offered(ext),
                "takenBack": taken_back,
            }),
        );
    }
    Ok(json!({
        "registered": registered,
        "exe": exe,
        "registeredExe": installed.is_some().then(|| exe_in(&app)),
        "registeredVersion": installed,
        "associationStale": stale.is_some(),
        "staleWhy": stale.map(|s| s.0),
        "places": book.is_some_and(|b| b.places),
        "extensions": exts,
        "warnings": warnings,
    }))
}

/// One mode against any Mac, home folder and running exe. Never for the window or shots.
pub fn run_with(mode: &Mode, mac: &mut dyn Mac, home: &Path, exe: &Path, version: &str) -> Result<Value, String> {
    let book_file = home.join(".gate").join("view-assoc.json");
    let book: Option<Book> = load_book(&book_file)?;
    // Launch Services and the running exe give resolved paths; so does this, behind a symlink too.
    let resolve = |p: PathBuf| std::fs::canonicalize(&p).unwrap_or(p);
    let dest = resolve(resolve(home.to_path_buf()).join("Applications")).join(APP_NAME);
    match mode {
        Mode::Register { places, take } => {
            let source = source_app(mac, exe, &dest)?;
            register(mac, book, &source, &dest, *places, *take, &mut |b| save_book(&book_file, b))
        }
        Mode::Unregister => {
            let v = unregister(mac, book.as_ref())?;
            if book.is_some() {
                std::fs::remove_file(&book_file).map_err(|e| format!("couldn't remove {}: {e}", book_file.display()))?;
            }
            Ok(v)
        }
        Mode::Status => status(mac, book.as_ref(), &dest, &exe.display().to_string(), version),
        _ => unreachable!("assoc takes --register, --unregister or --status"),
    }
}

/// The text of `<key>name</key><string>...</string>` in an XML `Info.plist` like gate's own.
pub fn plist_string(xml: &str, name: &str) -> Option<String> {
    let rest = xml.split_once(&format!("<key>{name}</key>"))?.1.trim_start();
    Some(rest.strip_prefix("<string>")?.split_once("</string>")?.0.to_string())
}

/// An in-memory Mac for tests.
#[derive(Debug, Default, Clone)]
pub struct FakeMac {
    /// Path -> (bundle id, version).
    pub apps: std::collections::BTreeMap<String, (String, String)>,
    pub known: Vec<String>,
    /// Extension -> the app somebody set for it.
    pub defaults: std::collections::BTreeMap<String, String>,
    /// `set_default` fails with this (the person said no).
    pub refuse: Option<String>,
    /// macOS doesn't pick a lone claimant by itself.
    pub no_auto_default: bool,
    /// Every `set_default` call.
    pub asked: Vec<(String, String)>,
}

impl FakeMac {
    fn app(&self, path: &str) -> App {
        App { path: path.into(), id: self.apps.get(path).map(|a| a.0.clone()) }
    }
    fn gate(&self) -> Option<&String> {
        self.known.iter().find(|p| self.apps.get(*p).is_some_and(|a| a.0 == BUNDLE_ID))
    }
}

fn text(p: &Path) -> String {
    p.display().to_string()
}

impl Mac for FakeMac {
    fn bundle(&self, path: &Path) -> Result<Option<(String, String)>, String> {
        Ok(self.apps.get(&text(path)).cloned())
    }
    fn install(&mut self, from: &Path, to: &Path) -> Result<(), String> {
        let a = self.apps.get(&text(from)).cloned().ok_or("no such app")?;
        self.apps.insert(text(to), a);
        Ok(())
    }
    fn remove(&mut self, app: &Path) -> Result<(), String> {
        self.apps.remove(&text(app));
        self.defaults.retain(|_, a| *a != text(app));
        Ok(())
    }
    fn ls_register(&mut self, app: &Path) -> Result<(), String> {
        self.known.retain(|p| *p != text(app));
        self.known.push(text(app));
        Ok(())
    }
    fn ls_unregister(&mut self, app: &Path) -> Result<(), String> {
        self.known.retain(|p| *p != text(app));
        Ok(())
    }
    fn registered(&self) -> Vec<String> {
        self.known.iter().filter(|p| self.apps.get(*p).is_some_and(|a| a.0 == BUNDLE_ID)).cloned().collect()
    }
    fn default_app(&self, ext: &str) -> Option<App> {
        let auto = || self.gate().filter(|_| !self.no_auto_default && MODEL_EXTS.contains(&ext));
        self.defaults.get(ext).or_else(auto).map(|p| self.app(p))
    }
    fn offered(&self, _ext: &str) -> bool {
        self.gate().is_some()
    }
    fn set_default(&mut self, app: &Path, ext: &str) -> Result<(), String> {
        self.asked.push((ext.into(), text(app)));
        match &self.refuse {
            Some(e) => Err(e.clone()),
            None => {
                // .rbxl and .rbxlx are one type (Studio's), with one default.
                let same: &[&str] = if PLACE_EXTS.contains(&ext) { &PLACE_EXTS } else { &[ext] };
                for e in same {
                    self.defaults.insert(e.to_string(), text(app));
                }
                Ok(())
            }
        }
    }
}

#[cfg(target_os = "macos")]
pub use real::{install_app, remove_app, run, stale_warning, Real};

#[cfg(target_os = "macos")]
mod real {
    use super::*;
    use crate::cli::{Args, Failure};
    use objc2_app_kit::NSWorkspace;
    use objc2_foundation::{NSBundle, NSDate, NSError, NSRunLoop, NSString, NSURL};
    use objc2_uniform_type_identifiers::UTType;
    use std::process::Command;
    use std::time::{Duration, Instant};

    const LSREGISTER: &str = "/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister";

    fn tool(exe: &str, args: &[&std::ffi::OsStr]) -> Result<(), String> {
        let out = Command::new(exe).args(args).output().map_err(|e| format!("couldn't run {exe}: {e}"))?;
        if out.status.success() {
            return Ok(());
        }
        Err(format!("{exe} failed ({}): {}", out.status, String::from_utf8_lossy(&out.stderr).trim()))
    }

    fn bundle_at(path: &Path) -> Result<Option<(String, String)>, String> {
        if !path.exists() {
            return Ok(None);
        }
        // Another app's plist may be binary: still an app, just not gate's.
        let xml = std::fs::read(path.join("Contents/Info.plist")).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
        let get = |k| plist_string(&xml, k).unwrap_or_else(|| "unknown".into());
        Ok(Some((get("CFBundleIdentifier"), get("CFBundleShortVersionString"))))
    }

    /// Copies the app beside `to` first and swaps it in, so `to` is never half an app. The mark
    /// macOS puts on downloads comes off before the copy has an app's name: a marked app is run
    /// from, and registered at, a random path.
    pub fn install_app(from: &Path, to: &Path) -> Result<(), String> {
        let dir = to.parent().ok_or("no folder to install into")?;
        std::fs::create_dir_all(dir).map_err(|e| format!("couldn't create {}: {e}", dir.display()))?;
        let (new, old) = (dir.join(".gate-viewer.new"), dir.join(".gate-viewer.old"));
        let clean = |p: &Path| std::fs::remove_dir_all(p);
        // A run stopped between the two renames below left the app under its old name.
        if !to.exists() && old.exists() {
            std::fs::rename(&old, to).map_err(|e| format!("couldn't put {} back: {e}", to.display()))?;
        }
        let _ = (clean(&new), clean(&old));
        let copied = tool("/usr/bin/ditto", &[from.as_os_str(), new.as_os_str()]).and_then(|_| tool("/usr/bin/xattr", &["-dr".as_ref(), "com.apple.quarantine".as_ref(), new.as_os_str()]));
        if let Err(e) = copied {
            let _ = clean(&new);
            return Err(e);
        }
        let failed = |e: std::io::Error| format!("couldn't install {}: {e}", to.display());
        let replaced = to.exists();
        if replaced {
            std::fs::rename(to, &old).map_err(failed).inspect_err(|_| drop(clean(&new)))?;
        }
        if let Err(e) = std::fs::rename(&new, to) {
            if replaced {
                let _ = std::fs::rename(&old, to);
            }
            let _ = clean(&new);
            return Err(failed(e));
        }
        let _ = clean(&old);
        Ok(())
    }

    pub fn remove_app(app: &Path) -> Result<(), String> {
        std::fs::remove_dir_all(app).map_err(|e| format!("couldn't remove {}: {e}", app.display()))
    }

    /// This Mac. Its changing methods change the person's apps and defaults: never in a test.
    pub struct Real;

    fn ns(s: &str) -> objc2::rc::Retained<NSString> {
        NSString::from_str(s)
    }

    fn type_of(ext: &str) -> Option<objc2::rc::Retained<UTType>> {
        UTType::typeWithFilenameExtension(&ns(ext.trim_start_matches('.')))
    }

    fn path_of(url: &NSURL) -> String {
        url.path().map(|p| p.to_string().trim_end_matches('/').to_string()).unwrap_or_default()
    }

    fn wait(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
        let start = Instant::now();
        loop {
            if done() {
                return true;
            }
            if start.elapsed() > limit {
                return false;
            }
            // Keeps the main thread's run loop going, in case an answer comes through it.
            NSRunLoop::currentRunLoop().runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(0.05));
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    impl Mac for Real {
        fn bundle(&self, path: &Path) -> Result<Option<(String, String)>, String> {
            bundle_at(path)
        }
        fn install(&mut self, from: &Path, to: &Path) -> Result<(), String> {
            install_app(from, to)
        }
        fn remove(&mut self, app: &Path) -> Result<(), String> {
            remove_app(app)
        }
        fn ls_register(&mut self, app: &Path) -> Result<(), String> {
            tool(LSREGISTER, &["-f".as_ref(), app.as_os_str()])?;
            if wait(Duration::from_secs(10), || self.registered().contains(&text(app)) && self.offered(MODEL_EXTS[0])) {
                return Ok(());
            }
            Err(format!("macOS doesn't list {} yet; run gate view --status in a minute", app.display()))
        }
        fn ls_unregister(&mut self, app: &Path) -> Result<(), String> {
            tool(LSREGISTER, &["-u".as_ref(), app.as_os_str()])
        }
        fn registered(&self) -> Vec<String> {
            NSWorkspace::sharedWorkspace().URLsForApplicationsWithBundleIdentifier(&ns(BUNDLE_ID)).iter().map(|u| path_of(&u)).collect()
        }
        fn default_app(&self, ext: &str) -> Option<App> {
            let url = NSWorkspace::sharedWorkspace().URLForApplicationToOpenContentType(&*type_of(ext)?)?;
            let id = NSBundle::bundleWithURL(&url).and_then(|b| b.bundleIdentifier()).map(|s| s.to_string());
            Some(App { path: path_of(&url), id })
        }
        fn offered(&self, ext: &str) -> bool {
            let Some(t) = type_of(ext) else { return false };
            let mine = self.registered();
            NSWorkspace::sharedWorkspace().URLsForApplicationsToOpenContentType(&t).iter().any(|u| mine.contains(&path_of(&u)))
        }
        fn set_default(&mut self, app: &Path, ext: &str) -> Result<(), String> {
            let t = type_of(ext).ok_or_else(|| format!("macOS has no type for {ext}"))?;
            let (tx, rx) = std::sync::mpsc::channel();
            let done = block2::RcBlock::new(move |e: *mut NSError| {
                // SAFETY: null, or an error that is valid during the call.
                let _ = tx.send(unsafe { e.as_ref() }.map(|e| e.localizedDescription().to_string()));
            });
            let url = NSURL::fileURLWithPath(&ns(&text(app)));
            NSWorkspace::sharedWorkspace().setDefaultApplicationAtURL_toOpenContentType_completionHandler(&url, &t, Some(&done));
            let mut answer = None;
            wait(Duration::from_secs(120), || {
                answer = rx.try_recv().ok();
                answer.is_some()
            });
            match answer {
                Some(None) => Ok(()),
                Some(Some(e)) => Err(e),
                None => Err("macOS gave no answer in 2 minutes (is it asking you something?)".into()),
            }
        }
    }

    fn home() -> Option<PathBuf> {
        std::env::var_os("HOME").filter(|h| !h.is_empty()).map(PathBuf::from)
    }

    /// `--register`, `--unregister` or `--status` for real.
    pub fn run(args: &Args) -> Result<Value, Failure> {
        let home = home().ok_or_else(|| Failure::error("no home folder (HOME) to keep ~/.gate/view-assoc.json in"))?;
        let exe = crate::assoc::current_exe().map_err(Failure::error)?;
        let v = run_with(&args.mode, &mut Real, &home, Path::new(&exe), env!("CARGO_PKG_VERSION")).map_err(Failure::error)?;
        if !args.json {
            print_human(&args.mode, &v);
        }
        Ok(v)
    }

    /// The `associationStale` warning, from the book and the installed app's `Info.plist` alone
    /// (every shot asks).
    pub fn stale_warning() -> Option<String> {
        let book: Book = load_book(&home()?.join(".gate").join("view-assoc.json")).ok()??;
        let installed = bundle_at(Path::new(&book.app)).ok()?.filter(|(id, _)| id == BUNDLE_ID).map(|(_, v)| v);
        Some(stale(&book, installed.as_deref(), env!("CARGO_PKG_VERSION"))?.1)
    }

    fn print_human(mode: &Mode, v: &Value) {
        match mode {
            Mode::Register { .. } => {
                println!("Gate Viewer registered: {}", v["app"].as_str().unwrap_or(""));
                for (ext, state) in v["defaults"].as_object().into_iter().flatten() {
                    let s = match state.as_str().unwrap_or("") {
                        "set" | "already" | "taken" => "double-click opens Gate Viewer".to_string(),
                        "heldBy" => format!("double-click opens {}; Gate Viewer is in \"Open With\"", v["heldBy"][ext].as_str().unwrap_or("another app")),
                        "failed" => "not changed (see the error)".to_string(),
                        _ => "right-click > Open With > Gate Viewer".to_string(),
                    };
                    println!("  {ext}: {s}");
                }
            }
            Mode::Unregister => {
                if v["app"].is_string() {
                    println!("Gate Viewer unregistered and removed: {}", v["app"].as_str().unwrap_or(""));
                }
            }
            Mode::Status => {
                match v["registered"] == true {
                    true => println!("Gate Viewer is registered: {}", v["registeredExe"].as_str().unwrap_or("")),
                    false => println!("Gate Viewer is not registered; gate view --register makes double-click open .rbxm/.rbxmx in it"),
                }
                for (ext, s) in v["extensions"].as_object().into_iter().flatten() {
                    println!("  {ext}: default {}{}", s["default"].as_str().unwrap_or("(none)"), if s["openWith"] == true { ", Gate Viewer in Open With" } else { "" });
                }
            }
            _ => {}
        }
        for w in v["warnings"].as_array().into_iter().flatten() {
            eprintln!("gate-view: {}", w.as_str().unwrap_or(""));
        }
    }
}

// Mac paths: on Windows `/tools/...` joins and canonicalizes to something else.
#[cfg(all(test, unix))]
mod tests {
    use super::*;

    const SOURCE: &str = "/tools/gate/Gate Viewer.app";
    /// The bare program beside it, which `gate view` runs.
    const EXE: &str = "/tools/gate/gate-view";
    const HELD: &str = "/Applications/Other.app";
    const STUDIO: &str = "/Applications/RobloxStudio.app";

    struct T {
        mac: FakeMac,
        home: PathBuf,
    }

    impl T {
        /// Studio holds places; gate's app sits beside gate, unregistered.
        fn new(name: &str) -> T {
            let home = std::env::temp_dir().join(format!("gate-view-assoc-mac-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&home);
            std::fs::create_dir_all(&home).unwrap();
            let mut mac = FakeMac::default();
            mac.apps.insert(SOURCE.into(), (BUNDLE_ID.into(), "1.9.0".into()));
            mac.apps.insert(HELD.into(), ("other.app".into(), "1".into()));
            mac.apps.insert(STUDIO.into(), ("com.Roblox.RobloxStudio".into(), "1".into()));
            for ext in PLACE_EXTS {
                mac.defaults.insert(ext.into(), STUDIO.into());
            }
            T { mac, home }
        }
        fn dest(&self) -> String {
            let home = self.home.canonicalize().unwrap_or_else(|_| std::env::temp_dir().canonicalize().unwrap().join(self.home.file_name().unwrap()));
            text(&home.join("Applications").join(APP_NAME))
        }
        fn run(&mut self, mode: Mode) -> Value {
            run_with(&mode, &mut self.mac, &self.home, Path::new(EXE), "1.9.0").unwrap()
        }
        fn register(&mut self, places: bool, take: bool) -> Value {
            self.run(Mode::Register { places, take })
        }
        fn book(&self) -> Option<Book> {
            load_book(&self.home.join(".gate/view-assoc.json")).unwrap()
        }
    }

    impl Drop for T {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.home);
        }
    }

    #[test]
    fn assoc_mac_register_installs_and_asks_for_no_default_then_unregister_leaves_nothing() {
        let mut t = T::new("plain");
        let before = t.mac.clone();
        let v = t.register(false, false);
        assert_eq!(v["exitCode"], EXIT_OK, "{v}");
        assert_eq!(v["defaults"], json!({".rbxm": "set", ".rbxmx": "set", ".rbxl": "heldBy", ".rbxlx": "heldBy"}));
        assert_eq!(v["app"], t.dest());
        assert!(t.mac.asked.is_empty(), "macOS picks the only app for models; no call that may prompt: {:?}", t.mac.asked);
        assert_eq!(t.register(false, false)["defaults"][".rbxm"], "already");

        let s = t.run(Mode::Status);
        assert_eq!((&s["registered"], &s["associationStale"]), (&json!(true), &json!(false)), "{s}");
        assert_eq!(s["extensions"][".rbxm"]["defaultIsGate"], true);
        assert_eq!((&s["extensions"][".rbxl"]["heldBy"], &s["extensions"][".rbxl"]["openWith"]), (&json!(STUDIO), &json!(true)));

        let u = t.run(Mode::Unregister);
        assert_eq!((&u["removed"], &u["leftAlone"], &u["warnings"]), (&json!(1), &json!([]), &json!([])), "{u}");
        assert_eq!((&t.mac.apps, &t.mac.known, &t.mac.defaults), (&before.apps, &before.known, &before.defaults));
        assert_eq!(t.book(), None);
        assert_eq!(t.run(Mode::Status)["registered"], false);
        assert_eq!(t.run(Mode::Unregister)["removed"], 0, "nothing to undo without a book");
    }

    #[test]
    fn assoc_mac_sets_the_default_when_nobody_holds_it() {
        let mut t = T::new("nobody");
        t.mac.no_auto_default = true;
        let v = t.register(false, false);
        assert_eq!(v["defaults"][".rbxm"], "set");
        let dest = t.dest();
        assert_eq!(t.mac.asked, [(".rbxm".to_string(), dest.clone()), (".rbxmx".to_string(), dest)]);
        assert!(t.book().unwrap().taken.is_empty(), "nobody to give it back to");
        // The person says no: the app stays installed and the book says so.
        let mut t = T::new("no");
        t.mac.no_auto_default = true;
        t.mac.refuse = Some("declined".into());
        let v = t.register(false, false);
        assert_eq!((&v["exitCode"], &v["defaults"][".rbxm"]), (&json!(EXIT_ERROR), &json!("failed")));
        assert!(v["error"].as_str().unwrap().contains("declined"), "{v}");
        assert!(t.book().is_some());
    }

    #[test]
    fn assoc_mac_held_model_is_refused_then_taken_and_given_back() {
        let mut t = T::new("held");
        t.mac.defaults.insert(".rbxm".into(), HELD.into());
        let v = t.register(false, false);
        assert_eq!((&v["exitCode"], &v["heldBy"][".rbxm"]), (&json!(EXIT_REFUSED), &json!(HELD)), "{v}");
        assert!(v["error"].as_str().unwrap().contains("--take"));
        assert!(t.mac.asked.is_empty());

        // --take takes models only; places need --places in the same call.
        let v = t.register(false, true);
        assert_eq!((&v["exitCode"], &v["defaults"][".rbxm"], &v["defaults"][".rbxl"]), (&json!(EXIT_OK), &json!("taken"), &json!("heldBy")), "{v}");
        let v = t.register(true, true);
        assert_eq!((&v["defaults"][".rbxl"], &v["defaults"][".rbxlx"]), (&json!("taken"), &json!("taken")), "one type, both said");
        assert_eq!(t.mac.asked.len(), 2, "one call for .rbxm, one for places: {:?}", t.mac.asked);
        assert_eq!(t.book().unwrap().taken.len(), 3);

        // Studio takes places back: said, and left alone.
        t.mac.set_default(Path::new(STUDIO), ".rbxl").unwrap();
        let s = t.run(Mode::Status);
        assert_eq!((&s["extensions"][".rbxl"]["takenBack"], &s["extensions"][".rbxlx"]["takenBack"]), (&json!(true), &json!(true)));
        let u = t.run(Mode::Unregister);
        assert_eq!(u["leftAlone"], json!([{"ext": ".rbxl", "now": STUDIO}, {"ext": ".rbxlx", "now": STUDIO}]), "{u}");
        assert_eq!(t.mac.defaults.get(".rbxm").unwrap(), HELD);
        assert_eq!(t.mac.defaults.get(".rbxl").unwrap(), STUDIO);
    }

    #[test]
    fn assoc_mac_never_touches_another_app_and_needs_a_bundle() {
        let mut t = T::new("other");
        let dest = t.dest();
        t.mac.apps.insert(dest.clone(), ("someone.else".into(), "3".into()));
        let before = t.mac.clone();
        let r = run_with(&Mode::Register { places: false, take: true }, &mut t.mac, &t.home, Path::new(&exe_in(SOURCE)), "1.9.0");
        assert!(r.unwrap_err().contains("another app (someone.else)"));
        assert_eq!((&t.mac.apps, t.mac.known.len()), (&before.apps, 0));
        assert_eq!(t.book(), None);
        t.mac.apps.remove(&dest);
        let r = run_with(&Mode::Register { places: false, take: false }, &mut t.mac, &t.home, Path::new("/elsewhere/gate-view"), "1.9.0");
        assert!(r.unwrap_err().contains("there is no /elsewhere/Gate Viewer.app"));
        // The app's own binary works too.
        assert_eq!(source_app(&t.mac, Path::new(&exe_in(SOURCE)), Path::new(&dest)).unwrap(), Path::new(SOURCE));
        // Only the installed copy is left (the unzipped one is gone): no copy onto itself.
        t.mac.apps.insert(dest.clone(), (BUNDLE_ID.into(), "1.9.0".into()));
        t.mac.apps.remove(SOURCE);
        let v = run_with(&Mode::Register { places: false, take: false }, &mut t.mac, &t.home, Path::new(&exe_in(&dest)), "1.9.0").unwrap();
        assert_eq!(v["exitCode"], EXIT_OK);
    }

    /// Running the unzipped app registers it: the installed copy still becomes the one in use.
    #[test]
    fn assoc_mac_the_unzipped_copy_steps_back() {
        let mut t = T::new("copies");
        t.mac.known.push(SOURCE.into());
        assert_eq!(t.register(false, false)["warnings"], json!([]));
        let dest = t.dest();
        assert_eq!((&t.mac.known, t.mac.default_app(".rbxm").unwrap().path), (&vec![dest.clone()], dest));
        // It ran again since: --unregister leaves neither registered, and the unzipped files alone.
        t.mac.known.push(SOURCE.into());
        t.run(Mode::Unregister);
        assert!(t.mac.known.is_empty() && t.mac.apps.contains_key(SOURCE));
        // A default set on the other copy by hand: said, and --take moves it.
        t.mac.defaults.insert(".rbxm".into(), SOURCE.into());
        assert!(t.register(false, false)["warnings"][0].as_str().unwrap().contains(SOURCE));
        assert_eq!(t.register(false, true)["defaults"][".rbxm"], "taken");
        assert!(t.book().unwrap().taken.is_empty(), "never given back to a copy of gate's own");
    }

    /// Stopped while macOS asks about a default: the book already says what to undo.
    #[test]
    fn assoc_mac_book_is_saved_before_a_default_changes() {
        let mut t = T::new("stopped");
        t.mac.defaults.insert(".rbxm".into(), HELD.into());
        let dest = PathBuf::from(t.dest());
        let mut saved: Vec<Book> = vec![];
        register(&mut t.mac, None, Path::new(SOURCE), &dest, false, true, &mut |b| {
            saved.push(b.clone());
            Ok(())
        })
        .unwrap();
        assert_eq!(saved.iter().map(|b| (b.app.clone(), b.taken.len())).collect::<Vec<_>>(), [(text(&dest), 0), (text(&dest), 1)]);
        assert_eq!(saved[1].taken[0].previous.as_deref(), Some(HELD));
    }

    #[test]
    fn assoc_mac_status_names_a_gone_or_older_copy() {
        let mut t = T::new("stale");
        t.register(false, false);
        let exe = exe_in(SOURCE);
        let s = run_with(&Mode::Status, &mut t.mac, &t.home, Path::new(&exe), "2.0.0").unwrap();
        assert_eq!((&s["staleWhy"], &s["registeredVersion"]), (&json!("otherVersion"), &json!("1.9.0")));
        assert!(s["warnings"][0].as_str().unwrap().starts_with("associationStale"), "{s}");
        let dest = t.dest();
        t.mac.apps.remove(&dest);
        let s = t.run(Mode::Status);
        assert_eq!((&s["staleWhy"], &s["registered"]), (&json!("missing"), &json!(false)));
    }

    /// The `Info.plist` the release script ships names what the code looks for.
    #[test]
    fn assoc_mac_plist_declares_models_and_leaves_places_to_studio() {
        let xml = include_str!("../macos/Info.plist");
        assert_eq!(plist_string(xml, "CFBundleIdentifier").as_deref(), Some(BUNDLE_ID));
        assert_eq!(plist_string(xml, "CFBundleExecutable").as_deref(), Some("gate-view"));
        assert_eq!(plist_string(xml, "CFBundleShortVersionString").as_deref(), Some("@VERSION@"));
        let (docs, exported) = xml.split_once("<key>UTExportedTypeDeclarations</key>").unwrap();
        for ext in MODEL_EXTS {
            let ext = &ext[1..];
            assert!(exported.contains(&format!("<string>{ext}</string>")) && docs.contains(&format!("<string>com.stephenshorton.gate.{ext}</string>")), "{ext}");
        }
        let place = docs.split("<dict>").find(|d| d.contains("com.Roblox.RobloxStudio-document")).expect("places use Studio's own type");
        let (exported, imported) = exported.split_once("<key>UTImportedTypeDeclarations</key>").unwrap();
        assert!(place.contains("<string>Alternate</string>") && !exported.contains("<string>rbxl"), "places stay Studio's");
        assert!(PLACE_EXTS.iter().all(|e| imported.contains(&format!("<string>{}</string>", &e[1..]))), "known without Studio installed");
    }

    /// The file half on real folders: a copy without the quarantine mark, replaced whole.
    #[cfg(target_os = "macos")]
    #[test]
    fn assoc_mac_install_copies_unmarked_and_replaces_whole() {
        let dir = std::env::temp_dir().join(format!("gate-view-install-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        // Not named .app: nothing here for Launch Services to notice.
        let (from, to) = (dir.join("from"), dir.join("apps").join("to"));
        std::fs::create_dir_all(from.join("Contents/MacOS")).unwrap();
        let exe = from.join("Contents/MacOS/gate-view");
        std::fs::write(&exe, "one").unwrap();
        let mark = |p: &Path| std::process::Command::new("/usr/bin/xattr").args(["-p", "com.apple.quarantine"]).arg(p).output().unwrap().status.success();
        for p in [&from, &exe] {
            assert!(std::process::Command::new("/usr/bin/xattr").args(["-w", "com.apple.quarantine", "0081;0;test;"]).arg(p).status().unwrap().success());
        }
        install_app(&from, &to).unwrap();
        let copied = to.join("Contents/MacOS/gate-view");
        assert!(mark(&exe) && !mark(&copied) && !mark(&to), "the copy is unmarked, the original untouched");
        std::fs::write(to.join("Contents/old"), "").unwrap();
        std::fs::write(&exe, "two").unwrap();
        install_app(&from, &to).unwrap();
        assert_eq!(std::fs::read_to_string(&copied).unwrap(), "two");
        assert!(!to.join("Contents/old").exists(), "replaced, not merged");
        assert!(install_app(&dir.join("gone"), &to).is_err());
        assert_eq!(std::fs::read_to_string(&copied).unwrap(), "two", "a failed copy leaves the installed app");
        assert_eq!(std::fs::read_dir(dir.join("apps")).unwrap().count(), 1, "no temporary copies left");
        // An earlier run was stopped between the two renames: the old app isn't lost.
        std::fs::rename(&to, dir.join("apps/.gate-viewer.old")).unwrap();
        assert!(install_app(&dir.join("gone"), &to).is_err());
        assert_eq!(std::fs::read_to_string(&copied).unwrap(), "two");
        remove_app(&to).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

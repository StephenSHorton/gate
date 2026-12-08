//! gate's own copy of the Studio app (design section 20). A hidden Studio started from
//! `/Applications/RobloxStudio.app` is the app the person's opens go to: macOS hands it their
//! files, and it starts their Studio as its child (section 19). Started from an unmodified copy at
//! another path, it got nothing in the one test made (12-08): the person's opens stayed with
//! `/Applications`.
//!
//! - **One copy per Studio version,** under `<gate home>/studio-apps/<version>/`, made with `ditto`
//!   into a temporary folder, checked with `codesign -v` and its version read again, then renamed
//!   into place. Nothing inside it is ever changed. gate's notes (`copy.json`) sit beside it.
//! - **A copy whose version isn't the installed one** is removed (`lsregister -u`, then deleted)
//!   once no process runs from it and no record names it.
//! - **The guard:** before every launch, and after a new copy's first once macOS has registered
//!   it, gate reads who opens `.rbxl`, `.rbxlx` and `com.roblox.robloxstudio-document`. A copy that
//!   has become the **default** for one is refused for good: its Studio is ended first, then it is
//!   unregistered and its app deleted, and its notes keep why. Being merely listed among the apps
//!   for them is normal (macOS lists every app that declares a type once it has run, except in
//!   temporary folders), and the person's opens still go to the default (section 22). The copy and
//!   the original share a bundle id, so only the path tells them apart.
//!
//! The decisions here are plain code over the [`Mac`] seam, so they run with fakes on every OS;
//! the real calls are [`Real`], macOS only.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The folder in gate's home that holds the copies.
pub const DIR: &str = "studio-apps";
/// gate's notes on one copy, beside it.
pub const NOTES: &str = "copy.json";
/// Roblox Studio's bundle id: gate copies no other app.
pub const STUDIO_ID: &str = "com.Roblox.RobloxStudio";
/// The empty files the defaults are asked about (macOS only answers for a file that exists).
const PROBES: &str = "probe";
/// A copy being made; never used, removed by the next [`prepare`].
const NEW: &str = ".new-";
/// The document type Studio declares for places.
pub const PLACE_TYPE: &str = "com.roblox.robloxstudio-document";
/// The file types whose apps are watched.
pub const PLACE_EXTENSIONS: [&str; 2] = ["rbxl", "rbxlx"];
/// How long [`confirm`] waits for macOS to register a new copy.
pub const REGISTER_LIMIT: Duration = Duration::from_secs(30);
/// How long a refusal waits for the Studios of its copy to be gone.
const EXIT_LIMIT: Duration = Duration::from_secs(10);
/// How long [`prepare`] waits for another gate making a copy.
const LOCK_LIMIT: Duration = Duration::from_secs(300);

/// Who opens one kind of file: its default app and every app macOS offers for it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Handler {
    /// `.rbxl`, `.rbxlx` or the document type.
    pub what: String,
    pub default: Option<PathBuf>,
    #[serde(default)]
    pub all: Vec<PathBuf>,
}

/// Where a copy stands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Guard {
    /// Not yet seen registered: the defaults are checked around the next launch.
    Unchecked,
    /// Registered, and not the default for any watched kind.
    Clean,
    /// It became the default app for a watched kind: gate starts nothing from it.
    Refused { why: String },
}

/// gate's notes on one copy (`copy.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notes {
    pub version: String,
    /// The app it was copied from.
    pub source: PathBuf,
    /// The copy's bundle folder.
    pub app: PathBuf,
    pub guard: Guard,
    /// Who opened the watched kinds before the launch the guard is checked around.
    #[serde(default)]
    pub before: Vec<Handler>,
    /// Who opened them after it (or when the copy was refused).
    #[serde(default)]
    pub after: Vec<Handler>,
    /// When [`prepare`] last handed it out (Unix seconds): until its Studio's record is written,
    /// nothing else shows it is in use, so [`tidy`] leaves it alone for [`HANDED_GRACE`].
    #[serde(default)]
    pub handed: u64,
}

/// How long a copy just handed out counts as in use, record or not.
const HANDED_GRACE: u64 = 600;

fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// What [`prepare`] hands the launch: the program to start, and what [`confirm`] needs after.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prepared {
    /// The program inside the copy, at the same place as in the source.
    pub exe: PathBuf,
    /// The copy's bundle folder.
    pub app: PathBuf,
    /// The copy's folder (`studio-apps/<version>`).
    pub dir: PathBuf,
    /// Whether [`confirm`] must check the defaults after this launch.
    pub check: bool,
}

/// The macOS calls, faked in tests.
pub trait Mac {
    /// The bundle's version (`CFBundleShortVersionString`, else `CFBundleVersion`).
    fn version(&self, bundle: &Path) -> Result<String, String>;
    /// Copies a bundle exactly (`ditto`); `to` doesn't exist yet.
    fn copy(&self, from: &Path, to: &Path) -> Result<(), String>;
    /// Checks a bundle's signature (`codesign -v`).
    fn verify(&self, bundle: &Path) -> Result<(), String>;
    /// Whether an app running from this bundle has checked in with Launch Services, which
    /// registers the bundle. (Asking Launch Services by bundle id answers only the preferred copy,
    /// `/Applications`: seen 12-08.)
    fn registered(&self, bundle: &Path) -> bool;
    /// Takes the bundle out of Launch Services (`lsregister -u`). `Err` if macOS still has it; one
    /// it never had is fine.
    fn unregister(&self, bundle: &Path) -> Result<(), String>;
    /// Whether anything still uses this bundle: a living process runs a program inside it, or a
    /// record names one. True when that can't be told.
    fn in_use(&self, bundle: &Path) -> bool;
    /// Who opens each watched kind now, as a new process sees it: a process that has asked before
    /// can go on getting its old answer (seen 12-08). `probes` holds an empty file of each watched extension.
    fn handlers(&self, probes: &Path) -> Result<Vec<Handler>, String>;
    /// An exclusive lock on `path`, held until the value is dropped; `None` while another has it.
    fn try_lock(&self, path: &Path) -> Result<Option<Box<dyn std::any::Any>>, String>;
    /// Sleeps between looks.
    fn pause(&self, d: Duration) {
        std::thread::sleep(d)
    }
}

/// The watched kinds whose default app is `app`.
pub fn taken_by(app: &Path, handlers: &[Handler]) -> Vec<String> {
    handlers.iter().filter(|h| h.default.as_deref().is_some_and(|p| same_path(p, app))).map(|h| h.what.clone()).collect()
}

/// The watched kinds `app` is listed for without being their default.
pub fn listed_for(app: &Path, handlers: &[Handler]) -> Vec<String> {
    let taken = taken_by(app, handlers);
    handlers.iter().filter(|h| h.all.iter().any(|p| same_path(p, app)) && !taken.contains(&h.what)).map(|h| h.what.clone()).collect()
}

/// The watched kinds whose apps differ from `before`.
pub fn changed(before: &[Handler], now: &[Handler]) -> Vec<String> {
    let mut out: Vec<String> = now.iter().filter(|h| !before.iter().any(|b| b.what == h.what && same_handler(b, h))).map(|h| h.what.clone()).collect();
    out.extend(before.iter().filter(|b| !now.iter().any(|h| h.what == b.what)).map(|b| b.what.clone()));
    out
}

fn same_handler(a: &Handler, b: &Handler) -> bool {
    let opt = |x: &Option<PathBuf>, y: &Option<PathBuf>| match (x, y) {
        (Some(x), Some(y)) => same_path(x, y),
        (None, None) => true,
        _ => false,
    };
    let set = |x: &[PathBuf], y: &[PathBuf]| x.len() == y.len() && x.iter().all(|p| y.iter().any(|q| same_path(p, q)));
    opt(&a.default, &b.default) && set(&a.all, &b.all)
}

/// Paths are compared after resolving links (`/tmp` is `/private/tmp`), and without a trailing
/// slash, which Launch Services adds to folders.
fn same_path(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.components().collect());
    a == b || norm(a) == norm(b)
}

/// A version as a folder name: only letters, digits, `.`, `-` and `_`.
pub fn folder_of(version: &str) -> Result<String, String> {
    let ok = !version.is_empty()
        && !version.starts_with('.')
        && version.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
    if ok { Ok(version.to_string()) } else { Err(format!("Studio's version {version:?} can't name a folder")) }
}

/// The copies' folder in gate's home.
pub fn root(home: &Path) -> PathBuf {
    home.join(DIR)
}

pub fn read_notes(dir: &Path) -> Result<Option<Notes>, String> {
    let path = dir.join(NOTES);
    match std::fs::read(&path) {
        Ok(b) => serde_json::from_slice(&b).map(Some).map_err(|e| format!("{} is damaged ({e}): delete {} to have gate make the copy again", path.display(), dir.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("can't read {}: {e}", path.display())),
    }
}

fn write_notes(dir: &Path, notes: &Notes) -> Result<(), String> {
    let path = dir.join(NOTES);
    let tmp = dir.join(format!("{NOTES}.tmp"));
    let body = serde_json::to_vec_pretty(notes).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, body).and_then(|_| std::fs::rename(&tmp, &path)).map_err(|e| format!("can't write {}: {e}", path.display()))
}

fn lock(mac: &dyn Mac, root: &Path) -> Result<Box<dyn std::any::Any>, String> {
    let path = root.join("lock");
    let began = Instant::now();
    loop {
        if let Some(l) = mac.try_lock(&path)? {
            return Ok(l);
        }
        if began.elapsed() > LOCK_LIMIT {
            return Err(format!("another gate has held {} for over {} s: wait for it to finish making its copy of Studio, or end that gate", path.display(), LOCK_LIMIT.as_secs()));
        }
        mac.pause(Duration::from_millis(200));
    }
}

fn probes(root: &Path) -> Result<PathBuf, String> {
    let dir = root.join(PROBES);
    std::fs::create_dir_all(&dir).map_err(|e| format!("can't make {}: {e}", dir.display()))?;
    for ext in PLACE_EXTENSIONS {
        let f = dir.join(format!("probe.{ext}"));
        if !f.exists() {
            std::fs::write(&f, b"").map_err(|e| format!("can't make {}: {e}", f.display()))?;
        }
    }
    Ok(dir)
}

/// The copy of `bundle` (`exe` is the program inside it) to start Studio from: made if this
/// version has none, refused if the guard refused it. Old versions' copies nothing uses are
/// removed. Nothing is made for a bundle whose version can't be read.
pub fn prepare(mac: &dyn Mac, bundle: &Path, exe: &Path, root: &Path) -> Result<Prepared, String> {
    let inner = exe.strip_prefix(bundle).map_err(|_| format!("{} isn't inside {}", exe.display(), bundle.display()))?;
    let name = bundle.file_name().ok_or_else(|| format!("{} has no name", bundle.display()))?;
    mac.version(bundle)?;
    std::fs::create_dir_all(root).map_err(|e| format!("can't make {}: {e}", root.display()))?;
    let _lock = lock(mac, root)?;
    let version = mac.version(bundle)?;
    let dir = root.join(folder_of(&version)?);
    tidy(mac, root, &dir);
    let app = dir.join(name);
    let mut found = read_notes(&dir)?;
    if found.as_ref().is_some_and(refused_by_1_3_0) && !mac.in_use(&app) && mac.unregister(&app).is_ok() {
        std::fs::remove_dir_all(&dir).map_err(|e| format!("can't remove {}: {e}", dir.display()))?;
        found = None;
    }
    let notes = match found {
        Some(n) => n,
        None => make(mac, bundle, &version, &dir, name)?,
    };
    if let Guard::Refused { why } = &notes.guard {
        if app.exists() && !mac.in_use(&app) && mac.unregister(&app).is_ok() {
            let _ = std::fs::remove_dir_all(&app);
        }
        return Err(refused(why, &dir));
    }
    if !app.join(inner).is_file() {
        return Err(format!("gate's copy of Studio at {} has no {}: delete {} to have it made again", app.display(), inner.display(), dir.display()));
    }
    let check = notes.guard == Guard::Unchecked;
    let mut notes = Notes { handed: now_secs(), ..notes };
    // Asked before every launch: the copy may have become the default meanwhile. The first answer
    // stays the baseline.
    let probes = probes(root)?;
    let now = mac.handlers(&probes)?;
    let taken = taken_by(&app, &now);
    if !taken.is_empty() {
        notes.after = now;
        return Err(refuse(mac, &probes, &app, &dir, notes, &taken, &mut || Ok(())));
    }
    if notes.before.is_empty() {
        notes.before = now;
    }
    write_notes(&dir, &notes)?;
    Ok(Prepared { exe: app.join(inner), app, dir, check })
}

/// Whether a refusal is gate 1.3.0's, which refused a copy merely listed for places: its notes
/// have no `after`, which every refusal since has. It is no verdict: the copy is made again.
fn refused_by_1_3_0(n: &Notes) -> bool {
    matches!(n.guard, Guard::Refused { .. }) && n.after.is_empty()
}

/// Makes the copy of `bundle` in `dir`: copied into a temporary folder in the same root, checked,
/// its version read again (Studio may update meanwhile), then renamed into place.
fn make(mac: &dyn Mac, bundle: &Path, version: &str, dir: &Path, name: &std::ffi::OsStr) -> Result<Notes, String> {
    let root = dir.parent().ok_or("a copy's folder has no parent")?;
    let tmp = root.join(format!("{NEW}{}", dir.file_name().unwrap_or_default().to_string_lossy()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).map_err(|e| format!("can't make {}: {e}", tmp.display()))?;
    let made = (|| {
        let app = tmp.join(name);
        mac.copy(bundle, &app)?;
        mac.verify(&app).map_err(|e| format!("gate's copy of Studio fails its signature check: {e}"))?;
        let got = mac.version(&app)?;
        if got != version {
            return Err(format!("Studio changed from {version} to {got} while gate copied it: try again"));
        }
        let notes = Notes { version: version.into(), source: bundle.into(), app: dir.join(name), guard: Guard::Unchecked, before: vec![], after: vec![], handed: 0 };
        write_notes(&tmp, &notes)?;
        std::fs::rename(&tmp, dir).map_err(|e| format!("can't move {} to {}: {e}", tmp.display(), dir.display()))?;
        Ok(notes)
    })();
    if made.is_err() {
        let _ = std::fs::remove_dir_all(&tmp);
    }
    made
}

/// Removes, under the lock, half-made copies and old versions' copies nothing uses. `keep` is the
/// current version's folder. A copy whose app was already deleted (refused) is left: its notes say
/// why.
fn tidy(mac: &dyn Mac, root: &Path, keep: &Path) {
    let Ok(entries) = std::fs::read_dir(root) else { return };
    for e in entries.flatten() {
        let path = e.path();
        let name = e.file_name().to_string_lossy().into_owned();
        if path == keep || !e.file_type().is_ok_and(|t| t.is_dir()) || name == PROBES {
            continue;
        }
        if name.starts_with(NEW) {
            let _ = std::fs::remove_dir_all(&path);
            continue;
        }
        let Ok(Some(notes)) = read_notes(&path) else { continue };
        let app = path.join(notes.app.file_name().unwrap_or_default());
        if !app.exists() {
            if !matches!(notes.guard, Guard::Refused { .. }) {
                let _ = std::fs::remove_dir_all(&path);
            }
            continue;
        }
        if now_secs().saturating_sub(notes.handed) < HANDED_GRACE || mac.in_use(&app) {
            continue;
        }
        // A copy a Studio was started from may be registered; one never handed out isn't.
        if notes.handed > 0 && mac.unregister(&app).is_err() {
            continue;
        }
        let _ = std::fs::remove_dir_all(&path);
    }
}

/// After a launch from `p`: checks the defaults once macOS has registered the copy. `Err` when the
/// copy became the default for a watched kind: `stop`, which ends the Studio just started and waits
/// for it, is called before the copy is unregistered, and it is refused for good. A copy not
/// registered within `limit` stays unchecked, for the next launch. `Ok(Some)` is a line to log.
pub fn confirm(mac: &dyn Mac, p: &Prepared, root: &Path, limit: Duration, stop: &mut dyn FnMut() -> Result<(), String>) -> Result<Option<String>, String> {
    if !p.check {
        return Ok(None);
    }
    let began = Instant::now();
    let registered = loop {
        if mac.registered(&p.app) {
            // Launch Services may still be settling what the check-in changed.
            mac.pause(Duration::from_secs(1));
            break true;
        }
        if began.elapsed() >= limit {
            break false;
        }
        mac.pause(Duration::from_millis(250));
    };
    // Fails closed: when the check can't be made, or finds the copy taken but can't go on to refuse
    // it, the Studio is ended and the copy unregistered all the same.
    let mut close = |e: String| {
        let _ = stop();
        match mac.unregister(&p.app) {
            Ok(()) => e,
            Err(u) => format!("{e} (and gate couldn't unregister its copy of Studio at {}: {u})", p.app.display()),
        }
    };
    let (probes, after) = match probes(root).and_then(|d| mac.handlers(&d).map(|h| (d, h))) {
        Ok(x) => x,
        Err(e) => return Err(close(e)),
    };
    let taken = taken_by(&p.app, &after);
    let listed = listed_for(&p.app, &after);
    if !taken.is_empty() {
        // Before anything that can fail or wait. [`refuse`] does it again once the Studio is gone.
        let _ = mac.unregister(&p.app);
    }
    let locked = lock(mac, root).and_then(|l| {
        let notes = read_notes(&p.dir)?.ok_or_else(|| format!("gate's notes on {} are gone: delete that folder to have gate make the copy again", p.dir.display()))?;
        // Another gate's launch from the same copy may have refused it meanwhile: this Studio goes
        // too, and a refusal is never undone.
        match &notes.guard {
            Guard::Refused { why } => Err(refused(why, &p.dir)),
            _ => Ok((l, notes)),
        }
    });
    let (_lock, notes) = match locked {
        Ok(x) => x,
        Err(e) if taken.is_empty() => return Err(e),
        Err(e) => return Err(close(e)),
    };
    let notes = Notes { after, ..notes };
    if !taken.is_empty() {
        return Err(refuse(mac, &probes, &p.app, &p.dir, notes, &taken, stop));
    }
    let guard = if registered { Guard::Clean } else { Guard::Unchecked };
    write_notes(&p.dir, &Notes { guard, ..notes })?;
    Ok((!listed.is_empty()).then(|| format!("macOS lists gate's copy of Studio among the apps for {}, which is normal: it isn't the default, so the places you open still go to your own Studio", listed.join(", "))))
}

fn refused(why: &str, dir: &Path) -> String {
    format!("{why} gate starts no Studio from it. Delete {} to let gate try again.", dir.display())
}

/// Refuses a copy for good, under the lock: keeps why in its notes, ends the Studio just started
/// (`stop`), unregisters the copy, says whether the apps for the watched kinds are back to
/// `notes.before`, and deletes its app, unless a Studio still runs from it (deleting an app under
/// its Studio crashed it, 12-08): then the next [`prepare`] that finds it unused deletes it. The
/// error to return.
fn refuse(mac: &dyn Mac, probes: &Path, app: &Path, dir: &Path, notes: Notes, taken: &[String], stop: &mut dyn FnMut() -> Result<(), String>) -> String {
    let mut why = format!("gate's copy of Studio at {} became the default app for {}, so the person's places would open in it.", app.display(), taken.join(", "));
    // First of all, so that no other launch starts from it meanwhile.
    let note = |why: &str| write_notes(dir, &Notes { guard: Guard::Refused { why: why.into() }, ..notes.clone() });
    let _ = note(&why);
    let stopped = stop();
    let began = Instant::now();
    let mut used = mac.in_use(app);
    while used && stopped.is_ok() && began.elapsed() < EXIT_LIMIT {
        mac.pause(Duration::from_millis(100));
        used = mac.in_use(app);
    }
    // Taking it out of Launch Services does a running Studio no harm, and gives the person's files
    // back at once.
    match mac.unregister(app) {
        Err(e) => why.push_str(&format!(" gate couldn't unregister it ({e}): run `lsregister -u` on it by hand.")),
        Ok(()) => match mac.handlers(probes) {
            Ok(_) if notes.before.is_empty() => why.push_str(" gate unregistered it; check the apps for them in Finder (Get Info, Open with)."),
            Ok(now) if changed(&notes.before, &now).is_empty() => why.push_str(" gate unregistered it, and the apps for them are as before."),
            Ok(now) => why.push_str(&format!(" gate unregistered it, but the apps for {} still differ from before: check them in Finder (Get Info, Open with).", changed(&notes.before, &now).join(", "))),
            Err(e) => why.push_str(&format!(" gate unregistered it but can't read the apps again ({e}): check them in Finder (Get Info, Open with).")),
        },
    }
    if used {
        why.push_str(" A Studio may still be running from it, so gate left its app in place.");
    }
    let _ = note(&why);
    if !used {
        let _ = std::fs::remove_dir_all(app);
    }
    refused(&why, dir)
}

/// Tests: makes a copy look handed out long ago, so [`tidy`] judges it by use alone.
#[cfg(test)]
fn age(dir: &Path) {
    let n = read_notes(dir).unwrap().unwrap();
    write_notes(dir, &Notes { handed: 1, ..n }).unwrap();
}

/// Tests: makes a copy look never handed out, so no Studio can have registered it.
#[cfg(test)]
fn never_launched(dir: &Path) {
    let n = read_notes(dir).unwrap().unwrap();
    write_notes(dir, &Notes { handed: 0, ..n }).unwrap();
}

#[cfg(target_os = "macos")]
pub use real::{check_studio, handlers_here, Real};

#[cfg(target_os = "macos")]
mod real {
    use super::{Handler, Mac, PLACE_EXTENSIONS, PLACE_TYPE};
    use crate::record;
    use std::ffi::{c_void, CStr, CString};
    use std::path::{Path, PathBuf};
    use std::process::Command;

    const LSREGISTER: &str = "/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister";

    /// The real calls. `records`: the Studios' record folder, whose records count as using a copy.
    pub struct Real {
        pub records: PathBuf,
        /// The gate program, run as `<gate> __handlers <probes>` to ask Launch Services in a new
        /// process. `None` (tests) asks in this one.
        pub asker: Option<PathBuf>,
    }

    /// Who opens each watched kind, as this process sees it: [`Real::handlers`] without a new
    /// process, and what `gate __handlers` prints.
    pub fn handlers_here(probes: &Path) -> Result<Vec<Handler>, String> {
        let mut out = vec![];
        for ext in PLACE_EXTENSIONS {
            let (default, all) = ls::for_file(&probes.join(format!("probe.{ext}")))?;
            out.push(Handler { what: format!(".{ext}"), default, all });
        }
        out.push(Handler { what: PLACE_TYPE.into(), default: ls::default_for_type(PLACE_TYPE), all: vec![] });
        Ok(out)
    }

    /// What `lsregister -u` says of a bundle Launch Services doesn't have.
    const NOT_REGISTERED: &str = "-10814";

    /// Whether an `lsregister -dump` has an entry for this bundle.
    fn in_dump(dump: &str, bundle: &Path) -> bool {
        dump.lines().filter_map(|l| l.strip_prefix("path:")).any(|l| {
            let l = l.trim();
            let path = l.rfind(" (0x").map_or(l, |i| &l[..i]);
            Path::new(path) == bundle || super::same_path(Path::new(path), bundle)
        })
    }

    fn run(cmd: &mut Command) -> Result<String, String> {
        let what = format!("{cmd:?}");
        let out = cmd.output().map_err(|e| format!("can't run {what}: {e}"))?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            return Err(format!("{what} failed ({}): {}", out.status, err.trim()));
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    fn plist_key(bundle: &Path, key: &str) -> Result<String, String> {
        let plist = bundle.join("Contents").join("Info.plist");
        run(Command::new("/usr/bin/plutil").args(["-extract", key, "raw", "-o", "-"]).arg(&plist))
    }

    /// Refuses a bundle that isn't Roblox Studio, before anything is copied.
    pub fn check_studio(bundle: &Path) -> Result<(), String> {
        match plist_key(bundle, "CFBundleIdentifier") {
            Ok(id) if id == super::STUDIO_ID => Ok(()),
            Ok(id) => Err(format!("{} is {id}, not Roblox Studio: gate starts only Studio, from its own copy", bundle.display())),
            Err(e) => Err(format!("{} isn't Roblox Studio (no bundle id: {e}): leave the Studio to gate (unset GATE_STUDIO_EXE)", bundle.display())),
        }
    }

    impl Mac for Real {
        fn version(&self, bundle: &Path) -> Result<String, String> {
            plist_key(bundle, "CFBundleShortVersionString")
                .or_else(|_| plist_key(bundle, "CFBundleVersion"))
                .map_err(|e| format!("can't read the version of {}: {e}", bundle.display()))
        }
        fn copy(&self, from: &Path, to: &Path) -> Result<(), String> {
            run(Command::new("/usr/bin/ditto").arg(from).arg(to)).map(|_| ())
        }
        fn verify(&self, bundle: &Path) -> Result<(), String> {
            run(Command::new("/usr/bin/codesign").arg("-v").arg(bundle)).map(|_| ())
        }
        fn registered(&self, bundle: &Path) -> bool {
            let Ok(bundle) = bundle.canonicalize() else { return false };
            let Some(snap) = crate::sys::snapshot() else { return false };
            let inside = |exe: &str| Path::new(exe).canonicalize().is_ok_and(|e| e.starts_with(&bundle));
            snap.procs.iter().filter(|p| crate::sys::program(p.id.pid).is_some_and(|e| inside(&e))).any(|p| {
                let asn = run(Command::new("/usr/bin/lsappinfo").arg("find").arg(format!("pid={}", p.id.pid))).unwrap_or_default();
                let Some(asn) = asn.split_whitespace().next().filter(|a| a.starts_with("ASN:")) else { return false };
                let info = run(Command::new("/usr/bin/lsappinfo").args(["info", "-only", "bundlepath", asn])).unwrap_or_default();
                checked_in(&info).is_some_and(|p| super::same_path(&p, &bundle))
            })
        }
        fn unregister(&self, bundle: &Path) -> Result<(), String> {
            let out = Command::new(LSREGISTER).arg("-u").arg(bundle).output().map_err(|e| format!("can't run lsregister: {e}"))?;
            let said = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
            if !out.status.success() && !said.contains(NOT_REGISTERED) {
                return Err(format!("lsregister -u failed ({}): {}", out.status, said.trim()));
            }
            let dump = Command::new(LSREGISTER).arg("-dump").output().map_err(|e| format!("can't run lsregister: {e}"))?;
            if !dump.status.success() {
                return Err(format!("can't tell whether it worked: lsregister -dump failed ({})", dump.status));
            }
            if in_dump(&String::from_utf8_lossy(&dump.stdout), bundle) {
                return Err("macOS still lists it".into());
            }
            Ok(())
        }
        fn in_use(&self, bundle: &Path) -> bool {
            // A bundle already deleted can still be named by a record or a process.
            let whole = bundle.canonicalize().or_else(|_| Ok::<_, std::io::Error>(bundle.parent().unwrap_or(bundle).canonicalize()?.join(bundle.file_name().unwrap_or_default())));
            let Ok(bundle) = whole else { return true };
            let inside = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf()).starts_with(&bundle);
            match record::all(&self.records) {
                Ok(recs) if recs.iter().any(|r| r.exe.as_deref().is_some_and(inside)) => return true,
                Ok(_) => {}
                Err(_) => return true,
            }
            let Some(snap) = crate::sys::snapshot() else { return true };
            if !snap.unreadable.is_empty() {
                return true;
            }
            snap.procs.iter().any(|p| crate::sys::program(p.id.pid).is_some_and(|exe| inside(Path::new(&exe))))
        }
        fn handlers(&self, probes: &Path) -> Result<Vec<Handler>, String> {
            let Some(gate) = &self.asker else { return handlers_here(probes) };
            let said = run(Command::new(gate).arg("__handlers").arg(probes))?;
            serde_json::from_str(&said).map_err(|e| format!("can't read what {} __handlers said ({e})", gate.display()))
        }
        fn try_lock(&self, path: &Path) -> Result<Option<Box<dyn std::any::Any>>, String> {
            Ok(crate::sys::try_lock(path)?.map(|f| Box::new(f) as Box<dyn std::any::Any>))
        }
    }

    /// The bundle path in `lsappinfo info -only bundlepath` output.
    fn checked_in(info: &str) -> Option<PathBuf> {
        let rest = &info[info.find("bundle path=\"")? + "bundle path=\"".len()..];
        Some(PathBuf::from(&rest[..rest.find('"')?]))
    }

    /// Launch Services' C calls, read only.
    mod ls {
        use super::*;
        type Ref = *const c_void;
        const ROLES_ALL: u32 = 0xFFFF_FFFF;
        const UTF8: u32 = 0x0800_0100;

        #[link(name = "CoreFoundation", kind = "framework")]
        extern "C" {
            fn CFURLCreateFromFileSystemRepresentation(alloc: Ref, buf: *const u8, len: isize, is_dir: u8) -> Ref;
            fn CFURLGetFileSystemRepresentation(url: Ref, resolve: u8, buf: *mut u8, max: isize) -> u8;
            fn CFArrayGetCount(a: Ref) -> isize;
            fn CFArrayGetValueAtIndex(a: Ref, i: isize) -> Ref;
            fn CFStringCreateWithCString(alloc: Ref, s: *const std::ffi::c_char, enc: u32) -> Ref;
            fn CFRelease(r: Ref);
        }
        #[link(name = "CoreServices", kind = "framework")]
        extern "C" {
            fn LSCopyDefaultApplicationURLForURL(url: Ref, roles: u32, err: *mut Ref) -> Ref;
            fn LSCopyApplicationURLsForURL(url: Ref, roles: u32) -> Ref;
            fn LSCopyDefaultApplicationURLForContentType(t: Ref, roles: u32, err: *mut Ref) -> Ref;
        }

        /// Owns one CF reference.
        struct Owned(Ref);
        impl Drop for Owned {
            fn drop(&mut self) {
                if !self.0.is_null() {
                    unsafe { CFRelease(self.0) }
                }
            }
        }

        fn path_of(url: Ref) -> Option<PathBuf> {
            let mut buf = vec![0u8; 4096];
            if unsafe { CFURLGetFileSystemRepresentation(url, 1, buf.as_mut_ptr(), buf.len() as isize) } == 0 {
                return None;
            }
            let s = unsafe { CStr::from_ptr(buf.as_ptr().cast()) };
            Some(PathBuf::from(s.to_string_lossy().into_owned()))
        }

        fn paths_of(arr: &Owned) -> Vec<PathBuf> {
            if arr.0.is_null() {
                return vec![];
            }
            (0..unsafe { CFArrayGetCount(arr.0) }).filter_map(|i| path_of(unsafe { CFArrayGetValueAtIndex(arr.0, i) })).collect()
        }

        fn cf_string(s: &str) -> Owned {
            let c = CString::new(s).unwrap_or_default();
            Owned(unsafe { CFStringCreateWithCString(std::ptr::null(), c.as_ptr(), UTF8) })
        }

        /// The default app and all apps for a file, which must exist.
        pub fn for_file(f: &Path) -> Result<(Option<PathBuf>, Vec<PathBuf>), String> {
            let bytes = f.as_os_str().as_encoded_bytes();
            let url = Owned(unsafe { CFURLCreateFromFileSystemRepresentation(std::ptr::null(), bytes.as_ptr(), bytes.len() as isize, 0) });
            if url.0.is_null() {
                return Err(format!("can't ask macOS about {}", f.display()));
            }
            let d = Owned(unsafe { LSCopyDefaultApplicationURLForURL(url.0, ROLES_ALL, std::ptr::null_mut()) });
            let default = if d.0.is_null() { None } else { path_of(d.0) };
            let all = paths_of(&Owned(unsafe { LSCopyApplicationURLsForURL(url.0, ROLES_ALL) }));
            Ok((default, all))
        }

        pub fn default_for_type(t: &str) -> Option<PathBuf> {
            let s = cf_string(t);
            let d = Owned(unsafe { LSCopyDefaultApplicationURLForContentType(s.0, ROLES_ALL, std::ptr::null_mut()) });
            if d.0.is_null() { None } else { path_of(d.0) }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// Read only: asks who opens the watched kinds now. On a Mac with Studio installed its
        /// app is among them; without Studio there may be none. The answer must parse either way.
        #[test]
        fn handlers_are_read_without_changing_anything() {
            let dir = std::env::temp_dir().join(format!("gate-appcopy-ls-{}", crate::sys::random_hex(6)));
            let probes = super::super::probes(&dir).unwrap();
            let r = Real { records: dir.join("studios"), asker: None };
            let h = r.handlers(&probes).unwrap();
            assert_eq!(h.iter().map(|h| h.what.as_str()).collect::<Vec<_>>(), [".rbxl", ".rbxlx", PLACE_TYPE]);
            for x in &h {
                if let Some(d) = &x.default {
                    assert!(d.exists(), "{d:?}");
                }
            }
            assert!(!r.registered(&dir.join("Nothing.app")));
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn a_dump_entry_is_matched_by_its_whole_path() {
            let d = "bundle id: x\npath:                       /x/studio-apps/1.0/RobloxStudio.app (0x1c48)\nname: y\n";
            assert!(in_dump(d, Path::new("/x/studio-apps/1.0/RobloxStudio.app")));
            assert!(!in_dump(d, Path::new("/x/studio-apps/1.0")));
            assert!(!in_dump(d, Path::new("/x/studio-apps/2.0/RobloxStudio.app")));
        }

        /// A fake bundle (a folder not named `.app`, holding a
        /// copy of `sleep` signed ad hoc) under a bundle id nobody has, so it is never registered
        /// and `lsregister` never runs.
        fn fake_bundle(at: &Path, id: &str, version: &str) -> PathBuf {
            let exe = at.join("Contents").join("MacOS").join("fake");
            std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
            std::fs::copy("/bin/sleep", &exe).unwrap();
            set_version(at, id, version);
            exe
        }

        fn set_version(at: &Path, id: &str, version: &str) {
            let plist = format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict>\
                 <key>CFBundleIdentifier</key><string>{id}</string>\
                 <key>CFBundleExecutable</key><string>fake</string>\
                 <key>CFBundleShortVersionString</key><string>{version}</string></dict></plist>\n"
            );
            std::fs::write(at.join("Contents").join("Info.plist"), plist).unwrap();
            run(Command::new("/usr/bin/codesign").args(["-s", "-", "--force"]).arg(at)).unwrap();
        }

        /// The real calls end to end on a fake bundle: `ditto`, `codesign -v`, the version, reuse,
        /// a new version while a process runs from the old copy, and the old copy's removal once
        /// it ends. Launch Services is only read.
        #[test]
        fn a_fake_bundle_is_copied_checked_reused_and_replaced() {
            let dir = std::env::temp_dir().join(format!("gate-appcopy-real-{}", crate::sys::random_hex(6))).canonicalize_or_self();
            let id = format!("com.gate.test.fake-studio-{}", crate::sys::random_hex(6));
            let bundle = dir.join("src").join("FakeStudio");
            let exe = fake_bundle(&bundle, &id, "1.0");
            let root = dir.join("home").join(super::super::DIR);
            let r = Real { records: dir.join("home").join("studios"), asker: None };
            let p = super::super::prepare(&r, &bundle, &exe, &root).unwrap();
            assert_eq!(p.exe, root.join("1.0").join("FakeStudio").join("Contents").join("MacOS").join("fake"));
            assert!(p.check);
            run(Command::new("/usr/bin/codesign").arg("-v").arg(&p.app)).unwrap();
            assert!(!r.registered(&p.app));
            let mut runs = Command::new(&p.exe).arg("30").spawn().unwrap();
            assert!(!r.registered(&p.app), "a program that isn't an app never checks in");
            let _ = runs.kill();
            let _ = runs.wait();
            // Never registered within the limit: stays unchecked, nothing refused.
            super::super::confirm(&r, &p, &root, std::time::Duration::from_millis(300), &mut || Ok(())).unwrap();
            assert!(super::super::prepare(&r, &bundle, &exe, &root).unwrap().check);
            // A process runs from the copy; Studio updates.
            let mut child = Command::new(&p.exe).arg("30").spawn().unwrap();
            set_version(&bundle, &id, "2.0");
            // Its program ran, but no app checked in: never registered, so no lsregister runs.
            super::super::never_launched(&p.dir);
            let new = super::super::prepare(&r, &bundle, &exe, &root).unwrap();
            assert_eq!(new.dir, root.join("2.0"));
            assert!(p.exe.is_file(), "the copy a process runs from stays");
            let _ = child.kill();
            let _ = child.wait();
            super::super::prepare(&r, &bundle, &exe, &root).unwrap();
            assert!(!p.dir.exists(), "the unused old copy is removed");
            assert!(new.exe.is_file());
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn a_check_in_is_read_from_lsappinfo() {
            let out = "[ NULL ]  ASN:0x0-0x2c96c94: \n    bundleID=[ NULL ] \n    bundle path=\"/x/studio-apps/1.0/Roblox Studio.app\"\n    executable path=[ NULL ] \n";
            assert_eq!(checked_in(out), Some(PathBuf::from("/x/studio-apps/1.0/Roblox Studio.app")));
            assert_eq!(checked_in("    bundle path=[ NULL ] \n"), None);
            assert_eq!(checked_in(""), None);
        }

        trait OrSelf {
            fn canonicalize_or_self(self) -> PathBuf;
        }
        impl OrSelf for PathBuf {
            fn canonicalize_or_self(self) -> PathBuf {
                std::fs::create_dir_all(&self).unwrap();
                self.canonicalize().unwrap_or(self)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::BTreeSet;

    /// Bundles are folders with a `version` file and a program; "registered" and "in use" are
    /// sets; the handlers are what the test sets, plus the copy once `takes` is on and it is
    /// registered.
    #[derive(Default)]
    struct Fake {
        registered: RefCell<BTreeSet<PathBuf>>,
        used: RefCell<BTreeSet<PathBuf>>,
        unregistered: RefCell<Vec<PathBuf>>,
        copies: RefCell<u32>,
        /// Launching registers the copy, and it then takes `.rbxl`.
        takes: bool,
        /// Once registered, the copy is listed for `.rbxl` and `.rbxlx`, not their default.
        lists: bool,
        /// The copy is registered as soon as it is asked about.
        registers: bool,
        /// Studio is updated to this version while it is copied.
        update_to: Option<String>,
        bad_signature: bool,
        /// The lock, or asking who opens the watched kinds, fails.
        lock_fails: std::cell::Cell<bool>,
        ask_fails: std::cell::Cell<bool>,
        base: Vec<Handler>,
    }

    impl Mac for Fake {
        fn version(&self, b: &Path) -> Result<String, String> {
            std::fs::read_to_string(b.join("version")).map(|s| s.trim().into()).map_err(|e| e.to_string())
        }
        fn copy(&self, from: &Path, to: &Path) -> Result<(), String> {
            *self.copies.borrow_mut() += 1;
            copy_dir(from, to);
            if let Some(v) = &self.update_to {
                std::fs::write(to.join("version"), v).unwrap();
            }
            Ok(())
        }
        fn verify(&self, _b: &Path) -> Result<(), String> {
            if self.bad_signature { Err("invalid signature".into()) } else { Ok(()) }
        }
        fn registered(&self, b: &Path) -> bool {
            if self.registers && b.exists() {
                self.registered.borrow_mut().insert(b.into());
            }
            self.registered.borrow().contains(b)
        }
        fn unregister(&self, b: &Path) -> Result<(), String> {
            self.registered.borrow_mut().remove(b);
            self.unregistered.borrow_mut().push(b.into());
            Ok(())
        }
        fn in_use(&self, b: &Path) -> bool {
            self.used.borrow().contains(b)
        }
        fn handlers(&self, probes: &Path) -> Result<Vec<Handler>, String> {
            assert!(probes.join("probe.rbxl").is_file() && probes.join("probe.rbxlx").is_file());
            if self.ask_fails.get() {
                return Err("can't ask macOS".into());
            }
            let mut h = self.base.clone();
            if self.takes {
                for app in self.registered.borrow().iter() {
                    h[0].default = Some(app.clone());
                    h[0].all.push(app.clone());
                }
            }
            if self.lists {
                for app in self.registered.borrow().iter() {
                    h[0].all.push(app.clone());
                    h[1].all.push(app.clone());
                }
            }
            Ok(h)
        }
        fn try_lock(&self, _p: &Path) -> Result<Option<Box<dyn std::any::Any>>, String> {
            if self.lock_fails.get() { Err("can't lock".into()) } else { Ok(Some(Box::new(()))) }
        }
        fn pause(&self, _d: Duration) {}
    }

    fn copy_dir(from: &Path, to: &Path) {
        std::fs::create_dir_all(to).unwrap();
        for e in std::fs::read_dir(from).unwrap().flatten() {
            if e.file_type().unwrap().is_dir() {
                copy_dir(&e.path(), &to.join(e.file_name()));
            } else {
                std::fs::copy(e.path(), to.join(e.file_name())).unwrap();
            }
        }
    }

    fn base() -> Vec<Handler> {
        let studio = PathBuf::from("/Applications/RobloxStudio.app");
        let h = |w: &str| Handler { what: w.into(), default: Some(studio.clone()), all: vec![studio.clone()] };
        vec![h(".rbxl"), h(".rbxlx"), Handler { what: PLACE_TYPE.into(), default: Some(studio.clone()), all: vec![] }]
    }

    struct T {
        dir: PathBuf,
        bundle: PathBuf,
        exe: PathBuf,
        root: PathBuf,
    }

    fn setup(name: &str, version: &str) -> T {
        let dir = std::env::temp_dir().join(format!("gate-appcopy-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let bundle = dir.join("src").join("Studio.app");
        let exe = bundle.join("Contents").join("MacOS").join("Studio");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(&exe, b"program").unwrap();
        std::fs::write(bundle.join("version"), version).unwrap();
        T { root: dir.join("home").join(DIR), dir, bundle, exe }
    }

    impl Drop for T {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn fake() -> Fake {
        Fake { base: base(), registers: true, ..Fake::default() }
    }

    #[test]
    fn a_copy_is_made_once_and_reused() {
        let t = setup("once", "1.0");
        let mac = fake();
        let p = prepare(&mac, &t.bundle, &t.exe, &t.root).unwrap();
        assert_eq!(p.exe, t.root.join("1.0").join("Studio.app").join("Contents").join("MacOS").join("Studio"));
        assert!(p.exe.is_file() && p.check);
        let notes = read_notes(&p.dir).unwrap().unwrap();
        assert_eq!((notes.guard, notes.before, notes.source), (Guard::Unchecked, base(), t.bundle.clone()));
        confirm(&mac, &p, &t.root, Duration::ZERO, &mut || Ok(())).unwrap();
        assert_eq!(read_notes(&p.dir).unwrap().unwrap().guard, Guard::Clean);
        let again = prepare(&mac, &t.bundle, &t.exe, &t.root).unwrap();
        assert_eq!((again.exe, again.check), (p.exe.clone(), false));
        assert_eq!(*mac.copies.borrow(), 1);
        assert!(mac.unregistered.borrow().is_empty());
        // Nothing is ever written inside the copy or the source.
        assert!(!p.app.join(NOTES).exists() && !t.bundle.join(NOTES).exists());
    }

    #[test]
    fn a_new_version_gets_a_new_copy_and_the_old_goes_once_unused() {
        let t = setup("version", "1.0");
        let mac = fake();
        let old = prepare(&mac, &t.bundle, &t.exe, &t.root).unwrap();
        confirm(&mac, &old, &t.root, Duration::ZERO, &mut || Ok(())).unwrap();
        // Studio updates while a Studio still runs from the old copy.
        std::fs::write(t.bundle.join("version"), "2.0").unwrap();
        mac.used.borrow_mut().insert(old.app.clone());
        age(&old.dir);
        let new = prepare(&mac, &t.bundle, &t.exe, &t.root).unwrap();
        assert_eq!(new.dir, t.root.join("2.0"));
        assert!(new.check && new.exe.is_file());
        assert!(old.app.exists(), "a copy in use is kept");
        assert!(mac.unregistered.borrow().is_empty());
        // That Studio ends: the next prepare removes the old copy, unregistered first.
        mac.used.borrow_mut().clear();
        prepare(&mac, &t.bundle, &t.exe, &t.root).unwrap();
        assert!(!old.dir.exists());
        assert_eq!(*mac.unregistered.borrow(), vec![old.app.clone()]);
        assert_eq!(*mac.copies.borrow(), 2);
        assert!(new.app.exists());
    }

    #[test]
    fn an_old_copy_is_unregistered_only_if_a_studio_was_started_from_it() {
        let t = setup("unreg", "1.0");
        let mac = Fake { registers: false, ..fake() };
        let old = prepare(&mac, &t.bundle, &t.exe, &t.root).unwrap();
        std::fs::write(t.bundle.join("version"), "2.0").unwrap();
        // Just handed out, its Studio may not have a record yet: kept, though nothing uses it.
        prepare(&mac, &t.bundle, &t.exe, &t.root).unwrap();
        assert!(old.app.exists(), "a copy just handed out is kept");
        // Handed out long ago: a Studio may have registered it, so it is unregistered first.
        age(&old.dir);
        prepare(&mac, &t.bundle, &t.exe, &t.root).unwrap();
        assert!(!old.dir.exists());
        assert_eq!(*mac.unregistered.borrow(), vec![old.app.clone()]);
        // Never handed out (a 3.0 copy made, then 4.0 installed): deleted without lsregister.
        std::fs::write(t.bundle.join("version"), "3.0").unwrap();
        let three = prepare(&mac, &t.bundle, &t.exe, &t.root).unwrap();
        never_launched(&three.dir);
        std::fs::write(t.bundle.join("version"), "4.0").unwrap();
        prepare(&mac, &t.bundle, &t.exe, &t.root).unwrap();
        assert!(!three.dir.exists());
        assert_eq!(mac.unregistered.borrow().len(), 1);
    }

    #[test]
    fn a_copy_that_takes_the_places_is_refused_for_good() {
        let t = setup("refuse", "1.0");
        let mac = Fake { takes: true, ..fake() };
        let p = prepare(&mac, &t.bundle, &t.exe, &t.root).unwrap();
        let e = confirm(&mac, &p, &t.root, Duration::ZERO, &mut || Ok(())).unwrap_err();
        assert!(e.contains("became the default app for .rbxl") && e.contains("as before") && e.contains("Delete"), "{e}");
        // At once, and again once its Studio is gone.
        assert_eq!(*mac.unregistered.borrow(), vec![p.app.clone(), p.app.clone()]);
        assert!(!p.app.exists(), "the refused copy's app is deleted");
        assert!(matches!(read_notes(&p.dir).unwrap().unwrap().guard, Guard::Refused { .. }));
        // Every later launch is refused before anything starts, and nothing is copied again.
        let e2 = prepare(&mac, &t.bundle, &t.exe, &t.root).unwrap_err();
        assert!(e2.contains("became the default app for .rbxl"), "{e2}");
        assert_eq!(*mac.copies.borrow(), 1);
        // A new Studio version gets its own try; the refused folder stays, with its reason.
        std::fs::write(t.bundle.join("version"), "2.0").unwrap();
        let mac2 = fake();
        prepare(&mac2, &t.bundle, &t.exe, &t.root).unwrap();
        assert!(p.dir.join(NOTES).exists());
    }

    #[test]
    fn a_copy_only_listed_for_places_is_clean_and_logged_once() {
        let t = setup("listed", "1.0");
        let mac = Fake { lists: true, ..fake() };
        let p = prepare(&mac, &t.bundle, &t.exe, &t.root).unwrap();
        let line = confirm(&mac, &p, &t.root, Duration::ZERO, &mut || panic!("nothing to stop")).unwrap();
        assert!(line.unwrap().contains(".rbxl, .rbxlx"));
        let n = read_notes(&p.dir).unwrap().unwrap();
        assert_eq!((n.guard, n.before), (Guard::Clean, base()));
        assert!(n.after[0].all.contains(&p.app), "the notes keep the state after too");
        let again = prepare(&mac, &t.bundle, &t.exe, &t.root).unwrap();
        assert_eq!(confirm(&mac, &again, &t.root, Duration::ZERO, &mut || Ok(())).unwrap(), None);
        assert!(p.app.exists() && mac.unregistered.borrow().is_empty());
    }

    #[test]
    fn a_clean_copy_that_became_the_default_is_refused_before_the_next_launch() {
        let t = setup("clean-take", "1.0");
        let mut mac = fake();
        let p = prepare(&mac, &t.bundle, &t.exe, &t.root).unwrap();
        confirm(&mac, &p, &t.root, Duration::ZERO, &mut || Ok(())).unwrap();
        mac.takes = true;
        let e = prepare(&mac, &t.bundle, &t.exe, &t.root).unwrap_err();
        assert!(e.contains("became the default app for .rbxl"), "{e}");
    }

    #[test]
    fn a_refusal_ends_its_studio_before_it_deletes_the_copy() {
        let t = setup("stop-first", "1.0");
        let mac = Fake { takes: true, ..fake() };
        let p = prepare(&mac, &t.bundle, &t.exe, &t.root).unwrap();
        mac.used.borrow_mut().insert(p.app.clone());
        let mut stops = 0;
        confirm(&mac, &p, &t.root, Duration::ZERO, &mut || {
            stops += 1;
            assert!(p.exe.is_file(), "nothing is deleted under a running Studio");
            mac.used.borrow_mut().clear();
            Ok(())
        })
        .unwrap_err();
        assert_eq!(stops, 1);
        assert!(!p.app.exists());
    }

    #[test]
    fn a_refusal_never_deletes_an_app_while_a_studio_runs_from_it() {
        let t = setup("running", "1.0");
        let mac = Fake { takes: true, ..fake() };
        let p = prepare(&mac, &t.bundle, &t.exe, &t.root).unwrap();
        mac.used.borrow_mut().insert(p.app.clone());
        let e = confirm(&mac, &p, &t.root, Duration::ZERO, &mut || Err("it won't die".into())).unwrap_err();
        assert!(e.contains("left its app in place"), "{e}");
        assert!(p.exe.is_file());
        prepare(&mac, &t.bundle, &t.exe, &t.root).unwrap_err();
        assert!(p.exe.is_file(), "still running");
        // Once it is gone, the next launch deletes the app, and is refused all the same.
        mac.used.borrow_mut().clear();
        prepare(&mac, &t.bundle, &t.exe, &t.root).unwrap_err();
        assert!(!p.app.exists());
        assert!(matches!(read_notes(&p.dir).unwrap().unwrap().guard, Guard::Refused { .. }));
    }

    #[test]
    fn a_refusal_by_gate_1_3_0_is_made_again_once_nothing_runs_from_it() {
        let t = setup("stale", "1.0");
        let mac = Fake { lists: true, ..fake() };
        let p = prepare(&mac, &t.bundle, &t.exe, &t.root).unwrap();
        // As 1.3.0 left it: refused, no `after` in the notes, the app deleted.
        let why = "became an app for .rbxl, .rbxlx".to_string();
        let mut v = serde_json::to_value(Notes { guard: Guard::Refused { why }, ..read_notes(&p.dir).unwrap().unwrap() }).unwrap();
        v.as_object_mut().unwrap().remove("after");
        std::fs::write(p.dir.join(NOTES), v.to_string()).unwrap();
        std::fs::remove_dir_all(&p.app).unwrap();
        // Kept while a Studio still runs from it.
        mac.used.borrow_mut().insert(p.app.clone());
        let e = prepare(&mac, &t.bundle, &t.exe, &t.root).unwrap_err();
        assert!(e.contains("became an app") && *mac.copies.borrow() == 1 && mac.unregistered.borrow().is_empty(), "{e}");
        mac.used.borrow_mut().clear();
        let p = prepare(&mac, &t.bundle, &t.exe, &t.root).unwrap();
        assert!(p.check && p.exe.is_file() && *mac.copies.borrow() == 2);
        assert_eq!(*mac.unregistered.borrow(), vec![p.app.clone()]);
        confirm(&mac, &p, &t.root, Duration::ZERO, &mut || Ok(())).unwrap();
        assert_eq!(read_notes(&p.dir).unwrap().unwrap().guard, Guard::Clean);
    }

    #[test]
    fn a_taken_copy_is_unregistered_even_when_it_cannot_be_refused() {
        for broken in ["lock", "damaged notes", "no notes", "ask"] {
            let t = setup(&format!("closed-{}", broken.replace(' ', "-")), "1.0");
            let mac = Fake { takes: true, ..fake() };
            let p = prepare(&mac, &t.bundle, &t.exe, &t.root).unwrap();
            match broken {
                "lock" => mac.lock_fails.set(true),
                "damaged notes" => std::fs::write(p.dir.join(NOTES), "{").unwrap(),
                "no notes" => std::fs::remove_file(p.dir.join(NOTES)).unwrap(),
                _ => mac.ask_fails.set(true),
            }
            let mut stops = 0;
            confirm(&mac, &p, &t.root, Duration::ZERO, &mut || {
                stops += 1;
                // Unregistered before the step that failed, except when the asking itself did.
                assert_eq!(mac.unregistered.borrow().is_empty(), broken == "ask", "{broken}");
                Ok(())
            })
            .unwrap_err();
            assert_eq!(stops, 1, "{broken}");
            assert!(mac.registered.borrow().is_empty(), "{broken}: still registered");
        }
    }

    #[test]
    fn a_refusal_says_when_the_defaults_did_not_come_back() {
        let t = setup("stuck", "1.0");
        struct Stuck(Fake);
        impl Mac for Stuck {
            fn version(&self, b: &Path) -> Result<String, String> { self.0.version(b) }
            fn copy(&self, f: &Path, t: &Path) -> Result<(), String> { self.0.copy(f, t) }
            fn verify(&self, b: &Path) -> Result<(), String> { self.0.verify(b) }
            fn registered(&self, b: &Path) -> bool { self.0.registered(b) }
            fn unregister(&self, b: &Path) -> Result<(), String> { self.0.unregister(b) }
            fn in_use(&self, b: &Path) -> bool { self.0.in_use(b) }
            fn try_lock(&self, p: &Path) -> Result<Option<Box<dyn std::any::Any>>, String> { self.0.try_lock(p) }
            fn pause(&self, _d: Duration) {}
            // The copy stays the default for .rbxlx whatever happens.
            fn handlers(&self, p: &Path) -> Result<Vec<Handler>, String> {
                let mut h = self.0.handlers(p)?;
                if let Some(app) = self.0.unregistered.borrow().first().cloned().or_else(|| self.0.registered.borrow().first().cloned()) {
                    h[1].default = Some(app);
                }
                Ok(h)
            }
        }
        let mac = Stuck(fake());
        let p = prepare(&mac, &t.bundle, &t.exe, &t.root).unwrap();
        let e = confirm(&mac, &p, &t.root, Duration::ZERO, &mut || Ok(())).unwrap_err();
        assert!(e.contains("still differ from before") && e.contains(".rbxlx"), "{e}");
    }

    #[test]
    fn a_launch_whose_copy_another_launch_refused_fails_too() {
        let t = setup("other", "1.0");
        let mac = fake();
        let a = prepare(&mac, &t.bundle, &t.exe, &t.root).unwrap();
        let b = prepare(&mac, &t.bundle, &t.exe, &t.root).unwrap();
        assert!(a.check && b.check);
        // A's check refuses the copy; by B's check it is unregistered, so B sees nothing taken.
        let takes = Fake { takes: true, ..fake() };
        confirm(&takes, &a, &t.root, Duration::ZERO, &mut || Ok(())).unwrap_err();
        let e = confirm(&mac, &b, &t.root, Duration::ZERO, &mut || Ok(())).unwrap_err();
        assert!(e.contains("became the default app for .rbxl"), "{e}");
        assert!(matches!(read_notes(&b.dir).unwrap().unwrap().guard, Guard::Refused { .. }), "a refusal is never undone");
    }

    #[test]
    fn a_copy_that_took_the_places_since_its_last_launch_is_refused_before_the_next() {
        let t = setup("late-take", "1.0");
        let mac = Fake { registers: false, takes: true, ..fake() };
        let p = prepare(&mac, &t.bundle, &t.exe, &t.root).unwrap();
        // Not registered within the wait: unchecked. Then its Studio registers it late, and macOS
        // gives it .rbxl.
        confirm(&mac, &p, &t.root, Duration::ZERO, &mut || Ok(())).unwrap();
        mac.registered.borrow_mut().insert(p.app.clone());
        let e = prepare(&mac, &t.bundle, &t.exe, &t.root).unwrap_err();
        assert!(e.contains("became the default app for .rbxl") && e.contains("as before"), "the first baseline is kept: {e}");
        assert_eq!(*mac.unregistered.borrow(), vec![p.app.clone()]);
        assert!(!p.app.exists());
    }

    #[test]
    fn a_copy_not_yet_registered_is_checked_at_the_next_launch() {
        let t = setup("late", "1.0");
        let mac = Fake { registers: false, ..fake() };
        let p = prepare(&mac, &t.bundle, &t.exe, &t.root).unwrap();
        confirm(&mac, &p, &t.root, Duration::ZERO, &mut || Ok(())).unwrap();
        assert_eq!(read_notes(&p.dir).unwrap().unwrap().guard, Guard::Unchecked);
        assert!(prepare(&mac, &t.bundle, &t.exe, &t.root).unwrap().check);
    }

    #[test]
    fn a_bad_copy_or_an_update_midway_leaves_nothing() {
        let t = setup("bad", "1.0");
        let e = prepare(&Fake { bad_signature: true, ..fake() }, &t.bundle, &t.exe, &t.root).unwrap_err();
        assert!(e.contains("signature"), "{e}");
        let e = prepare(&Fake { update_to: Some("1.1".into()), ..fake() }, &t.bundle, &t.exe, &t.root).unwrap_err();
        assert!(e.contains("changed from 1.0 to 1.1"), "{e}");
        let left: Vec<_> = std::fs::read_dir(&t.root).unwrap().flatten().map(|e| e.file_name()).filter(|n| n != "probe" && n != "lock").collect();
        assert!(left.is_empty(), "{left:?}");
        // A half-made copy from a gate that died midway is removed by the next prepare.
        std::fs::create_dir_all(t.root.join(".new-0.9").join("x")).unwrap();
        prepare(&fake(), &t.bundle, &t.exe, &t.root).unwrap();
        assert!(!t.root.join(".new-0.9").exists());
    }

    #[test]
    fn the_verdicts_compare_paths_not_ids() {
        let copy = PathBuf::from("/Users/x/.gate/studio-apps/1.0/RobloxStudio.app");
        let mut h = base();
        assert!(taken_by(&copy, &h).is_empty() && listed_for(&copy, &h).is_empty());
        h[1].all.push(copy.join(""));
        h[2].default = Some(copy.clone());
        assert_eq!(taken_by(&copy, &h), [PLACE_TYPE], "listed only is not taken");
        assert_eq!(listed_for(&copy, &h), [".rbxlx"]);
        assert_eq!(changed(&base(), &h), [".rbxlx", PLACE_TYPE]);
        assert!(changed(&base(), &base()).is_empty());
        assert_eq!(changed(&base(), &base()[..2]), [PLACE_TYPE]);
    }

    #[test]
    fn versions_become_safe_folder_names() {
        assert_eq!(folder_of("0.749.0.7491426").unwrap(), "0.749.0.7491426");
        for bad in ["", "..", "../x", "a/b", ".hidden", "1 2"] {
            assert!(folder_of(bad).is_err(), "{bad}");
        }
    }
}

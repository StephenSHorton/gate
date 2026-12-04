//! Keeps hidden copy Studios from changing the person's Studio settings.
//!
//! Every Studio of a Windows account shares a few settings files in `%LOCALAPPDATA%\Roblox`
//! (`GlobalSettings_13.xml`, `GlobalBasicSettings_13_Studio.xml`, `frm.cfg`; see
//! [`is_guarded_name`]), and Studio rewrites them when it closes. A hidden copy closing would
//! then put its settings over the ones the person set in their own Studio (S3 saw
//! `CameraNavigationModel` change after copies ran).
//!
//! The guard: when serve launches a copy and holds no snapshot, it reads the bytes of every
//! guarded file ([`SettingsGuard::before_launch`]). When a copy's Studio exits, by any path,
//! [`SettingsGuard::copy_exited`] compares each file with the snapshot ([`decide`]):
//! - unchanged: nothing;
//! - changed, last written within [`WRITTEN_BEFORE_EXIT`] before to [`WRITTEN_AFTER_EXIT`]
//!   after the exit of a copy that closed by itself: that copy wrote it, so the snapshot bytes
//!   go back;
//! - changed at another time (the person's own Studio closed and saved): the new bytes become
//!   the snapshot.
//!
//! Only Studios that exited by themselves count: one gate killed (`down`, `copy rm`, the
//! watchdog, serve stopping) writes nothing (S3 checked), so a change near a kill is the
//! person's and is kept. Serve's watchdog also calls [`SettingsGuard::settle`] after reaping:
//! with every remaining copy alive, a change written more than [`WRITTEN_BEFORE_EXIT`] ago can't
//! fall in any later exit's window, so it is adopted at once rather than at the next exit.
//! A file the guard can't read (Studio holding it mid-write) is skipped for that pass, never
//! taken as missing.
//!
//! When the last copy is gone the snapshot is dropped, so the next launch reads fresh bytes.
//! Never on unless serve gives it a directory (`studios::Config::roblox_dir`); tests give a
//! temporary one.

use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// How long before a copy's exit a write still counts as the copy's (Studio writes its settings
/// while it shuts down).
pub const WRITTEN_BEFORE_EXIT: Duration = Duration::from_secs(10);
/// How long after the exit time a write still counts (file times and process times come from
/// different clocks' rounding).
pub const WRITTEN_AFTER_EXIT: Duration = Duration::from_secs(2);

/// Whether a file name in the Roblox folder is one of the per-user Studio settings files the
/// guard keeps: `GlobalSettings_*.xml` (Studio's settings: camera, editor, ...),
/// `GlobalBasicSettings_*_Studio.xml` (Studio's basic settings) and `frm.cfg` (frame-rate
/// manager). The player's `GlobalBasicSettings_*.xml` without `_Studio` isn't Studio's.
pub fn is_guarded_name(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    (n.starts_with("globalsettings_") && n.ends_with(".xml"))
        || (n.starts_with("globalbasicsettings_") && n.ends_with("_studio.xml"))
        || n == "frm.cfg"
}

/// The guarded files in `dir` now (top level only).
pub fn guarded_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else { return vec![] };
    let mut out: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter(|e| is_guarded_name(&e.file_name().to_string_lossy()))
        .map(|e| e.path())
        .collect();
    out.sort();
    out
}

/// What to do with one guarded file after a copy's Studio exited.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Same bytes as the snapshot.
    Same,
    /// The copy wrote it: put the snapshot back.
    Restore,
    /// Someone else changed it: the new bytes are the snapshot from now on.
    Adopt,
}

/// The decision for one file. `snapshot`/`current`: its bytes then and now (None = no file);
/// `modified`: its last write time now; `exits`: when copies that closed by themselves exited
/// (empty when gate killed the copy: a kill writes nothing, so nothing is put back).
pub fn decide(snapshot: Option<&[u8]>, current: Option<&[u8]>, modified: Option<SystemTime>, exits: &[SystemTime]) -> Verdict {
    if snapshot == current {
        return Verdict::Same;
    }
    // A file that went away wasn't written by a Studio closing; leave the person's choice.
    let (Some(_), Some(m)) = (current, modified) else { return Verdict::Adopt };
    let in_window = |exit: &SystemTime| {
        let from = exit.checked_sub(WRITTEN_BEFORE_EXIT).unwrap_or(std::time::UNIX_EPOCH);
        m >= from && m <= *exit + WRITTEN_AFTER_EXIT
    };
    if exits.iter().any(in_window) {
        Verdict::Restore
    } else {
        Verdict::Adopt
    }
}

/// One guarded file as read now.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Read {
    /// Not there.
    Absent,
    /// Its bytes and last write time.
    Bytes(Vec<u8>, Option<SystemTime>),
    /// Couldn't be read (another process holds it): neither restored nor adopted this pass.
    Unreadable,
}

/// [`decide`]'s verdict for a changed, readable file last written at `modified`.
fn decide_any(modified: Option<SystemTime>, exits: &[SystemTime]) -> Option<Verdict> {
    // Any two different byte strings: decide only looks at times once they differ.
    Some(decide(Some(b"a"), Some(b"b"), modified, exits))
}

/// The snapshot and what the guard last did.
#[derive(Debug, Default)]
pub struct SettingsGuard {
    dir: Option<PathBuf>,
    /// File -> bytes when the snapshot was taken (None: it didn't exist). A file unreadable
    /// then is left out and added the first time it can be read without a copy's exit near.
    snapshot: Option<BTreeMap<PathBuf, Option<Vec<u8>>>>,
    /// Files that couldn't be read when the snapshot was taken: never put back (no bytes),
    /// adopted once readable.
    unknown: Vec<PathBuf>,
    /// The last restores/adoptions, newest last (for `gate copy list`).
    log: Vec<Value>,
}

const LOG_KEEP: usize = 10;

fn read(path: &Path) -> Read {
    match std::fs::read(path) {
        Ok(b) => Read::Bytes(b, std::fs::metadata(path).and_then(|m| m.modified()).ok()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Read::Absent,
        Err(_) => Read::Unreadable,
    }
}

/// Writes `bytes` to `path` through a temporary file and a rename, so Studio never reads half
/// a file; None removes it.
fn put_back(path: &Path, bytes: Option<&[u8]>) -> Result<(), String> {
    match bytes {
        None => std::fs::remove_file(path).map_err(|e| format!("remove {}: {e}", path.display())),
        Some(b) => {
            let tmp = path.with_extension("gate-restore.tmp");
            std::fs::write(&tmp, b).map_err(|e| format!("write {}: {e}", tmp.display()))?;
            std::fs::rename(&tmp, path).map_err(|e| {
                let _ = std::fs::remove_file(&tmp);
                format!("replace {}: {e}", path.display())
            })
        }
    }
}

impl SettingsGuard {
    /// A guard over `dir` (`%LOCALAPPDATA%\Roblox`); None turns it off.
    pub fn new(dir: Option<PathBuf>) -> SettingsGuard {
        SettingsGuard { dir, snapshot: None, unknown: vec![], log: vec![] }
    }

    /// Serve is about to launch a copy and `held` copies run already. With none running (or no
    /// snapshot yet) it reads every guarded file afresh.
    pub fn before_launch(&mut self, held: usize) {
        let Some(dir) = &self.dir else { return };
        if held > 0 && self.snapshot.is_some() {
            return;
        }
        let mut snap = BTreeMap::new();
        self.unknown.clear();
        for f in guarded_files(dir) {
            match read(&f) {
                Read::Absent => {
                    snap.insert(f, None);
                }
                Read::Bytes(b, _) => {
                    snap.insert(f, Some(b));
                }
                Read::Unreadable => self.unknown.push(f),
            }
        }
        self.snapshot = Some(snap);
    }

    /// A copy's Studio is gone; `still_running` copies remain. `exits`: exit times of copies
    /// that closed by themselves (this one, if it did, and any other found dead with it), empty
    /// when gate killed it. Restores what such a copy wrote, adopts what someone else wrote,
    /// and drops the snapshot when no copy is left. Returns what it did (one entry per file).
    pub fn copy_exited(&mut self, id: &str, exits: &[SystemTime], still_running: usize) -> Vec<Value> {
        let done = self.compare(Some(id), true, |m| decide_any(m, exits));
        if still_running == 0 {
            self.snapshot = None;
            self.unknown.clear();
        }
        done
    }

    /// Every remaining copy is alive at `now` (serve reaped first): a change last written
    /// before `now - WRITTEN_BEFORE_EXIT` can't be any later exit's write, so it is the
    /// person's and becomes the snapshot now. A missing file is left for the next exit to
    /// judge: a pass can land between a save's delete and its rewrite, and adopting "absent"
    /// would let a later restore delete the file. Returns what it did.
    pub fn settle(&mut self, now: SystemTime) -> Vec<Value> {
        let Some(before) = now.checked_sub(WRITTEN_BEFORE_EXIT) else { return vec![] };
        self.compare(None, false, |m| match m {
            Some(m) if m < before => Some(Verdict::Adopt),
            _ => None, // recent: wait for the next exit or pass
        })
    }

    /// Compares every guarded file with the snapshot. `verdict(modified)` says what to do with
    /// a changed, readable file (None: leave it for now); `absent_too`: whether a file that is
    /// gone may be judged at all. Logs and returns what it did.
    fn compare(&mut self, id: Option<&str>, absent_too: bool, verdict: impl Fn(Option<SystemTime>) -> Option<Verdict>) -> Vec<Value> {
        let (Some(dir), Some(snap)) = (&self.dir, &mut self.snapshot) else { return vec![] };
        let mut files: Vec<PathBuf> = snap.keys().cloned().collect();
        for f in guarded_files(dir).into_iter().chain(self.unknown.iter().cloned()) {
            if !files.contains(&f) {
                files.push(f);
            }
        }
        let mut done = vec![];
        for f in files {
            let name = f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let (now, modified) = match read(&f) {
                Read::Unreadable => continue,
                Read::Absent if !absent_too => continue,
                Read::Absent => (None, None),
                Read::Bytes(b, m) => (Some(b), m),
            };
            let known = !self.unknown.contains(&f);
            let then = snap.get(&f).cloned().flatten();
            if known && then == now {
                continue;
            }
            // Unknown at snapshot time: there are no bytes to put back, so only ever adopt.
            let v = if known { verdict(modified) } else { Some(Verdict::Adopt) };
            let mut entry = json!({"file": name});
            if let Some(id) = id {
                entry["copy"] = json!(id);
            }
            match v {
                None | Some(Verdict::Same) => continue,
                Some(Verdict::Restore) => {
                    let r = put_back(&f, then.as_deref());
                    if let Err(e) = &r {
                        eprintln!("gate: a copy changed Studio's {name} and gate couldn't put it back: {e}");
                    }
                    entry["action"] = json!("restored");
                    entry["error"] = json!(r.err());
                }
                Some(Verdict::Adopt) => {
                    snap.insert(f.clone(), now);
                    self.unknown.retain(|u| u != &f);
                    entry["action"] = json!("adopted");
                }
            }
            done.push(entry);
        }
        let at = crate::auth::iso(crate::auth::now());
        for d in &done {
            let mut d = d.clone();
            d["at"] = json!(at);
            self.log.push(d);
        }
        let over = self.log.len().saturating_sub(LOG_KEEP);
        self.log.drain(..over);
        done
    }

    /// `{dir, holding, last}` for `gate copy list`; null when the guard is off.
    pub fn status(&self) -> Value {
        match &self.dir {
            None => Value::Null,
            Some(d) => json!({"dir": d, "holding": self.snapshot.is_some(), "last": self.log}),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(secs: u64) -> SystemTime {
        std::time::UNIX_EPOCH + Duration::from_secs(1_800_000_000 + secs)
    }

    #[test]
    fn guarded_names() {
        for n in ["GlobalSettings_13.xml", "globalsettings_14.XML", "GlobalBasicSettings_13_Studio.xml", "frm.cfg"] {
            assert!(is_guarded_name(n), "{n}");
        }
        for n in ["GlobalBasicSettings_13.xml", "AnalysticsSettings.xml", "rbx-storage.db", "GlobalSettings_13.xml.bak", "frm.cfg.tmp"] {
            assert!(!is_guarded_name(n), "{n}");
        }
    }

    #[test]
    fn decisions() {
        let exit = [t(100)];
        // unchanged, whenever written
        assert_eq!(decide(Some(b"a"), Some(b"a"), Some(t(100)), &exit), Verdict::Same);
        assert_eq!(decide(None, None, None, &exit), Verdict::Same);
        // changed around the copy's exit: the copy wrote it
        for m in [t(100), t(91), t(90), t(102)] {
            assert_eq!(decide(Some(b"a"), Some(b"b"), Some(m), &exit), Verdict::Restore, "{m:?}");
        }
        // created by the copy as it closed
        assert_eq!(decide(None, Some(b"b"), Some(t(99)), &exit), Verdict::Restore);
        // changed at another time: the person's own Studio
        for m in [t(89), t(103), t(0), t(5000)] {
            assert_eq!(decide(Some(b"a"), Some(b"b"), Some(m), &exit), Verdict::Adopt, "{m:?}");
        }
        // gone: never recreated
        assert_eq!(decide(Some(b"a"), None, None, &exit), Verdict::Adopt);
        // gate killed the copy (no self-exit): never put back, even a write a second before
        assert_eq!(decide(Some(b"a"), Some(b"b"), Some(t(99)), &[]), Verdict::Adopt);
        // two copies found dead in one pass: a write in either one's window is put back
        assert_eq!(decide(Some(b"a"), Some(b"b"), Some(t(199)), &[t(100), t(200)]), Verdict::Restore);
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("gate-guard-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn set_time(p: &Path, at: SystemTime) {
        std::fs::File::options().write(true).open(p).unwrap().set_modified(at).unwrap();
    }

    #[test]
    fn restores_the_copys_write_adopts_the_persons_and_lets_go_with_the_last_copy() {
        let dir = tmp("flow");
        let g = dir.join("GlobalSettings_13.xml");
        let b = dir.join("GlobalBasicSettings_13_Studio.xml");
        let other = dir.join("rbx-storage.db");
        std::fs::write(&g, "mine-1").unwrap();
        std::fs::write(&b, "basic-1").unwrap();
        std::fs::write(&other, "db-1").unwrap();
        let mut guard = SettingsGuard::new(Some(dir.clone()));
        guard.before_launch(0);
        guard.before_launch(1); // a second copy keeps the first snapshot

        // copy x exits after writing both settings files (and something unguarded)
        let exit = SystemTime::now();
        std::fs::write(&g, "copy").unwrap();
        std::fs::write(&b, "copy-basic").unwrap();
        std::fs::write(&other, "db-2").unwrap();
        for p in [&g, &b] {
            set_time(p, exit - Duration::from_secs(1));
        }
        let done = guard.copy_exited("x", &[exit], 1);
        assert_eq!(done.len(), 2, "{done:?}");
        assert!(done.iter().all(|d| d["action"] == "restored" && d["error"].is_null()), "{done:?}");
        assert_eq!(std::fs::read_to_string(&g).unwrap(), "mine-1");
        assert_eq!(std::fs::read_to_string(&b).unwrap(), "basic-1");
        assert_eq!(std::fs::read_to_string(&other).unwrap(), "db-2", "unguarded files are left alone");
        assert!(guard.status()["holding"] == true);

        // the person's Studio saved a minute before copy y exits: adopted, not undone
        std::fs::write(&g, "mine-2").unwrap();
        set_time(&g, exit - Duration::from_secs(60));
        let done = guard.copy_exited("y", &[exit], 0);
        assert_eq!(done.len(), 1, "{done:?}");
        assert_eq!((done[0]["file"].as_str(), done[0]["action"].as_str()), (Some("GlobalSettings_13.xml"), Some("adopted")));
        assert_eq!(std::fs::read_to_string(&g).unwrap(), "mine-2");
        // no copy left: the snapshot is gone, so an exit now changes nothing
        assert!(guard.status()["holding"] == false);
        std::fs::write(&g, "later").unwrap();
        assert!(guard.copy_exited("z", &[SystemTime::now()], 0).is_empty());
        assert_eq!(std::fs::read_to_string(&g).unwrap(), "later");
        assert_eq!(guard.status()["last"].as_array().unwrap().len(), 3);
        assert!(!dir.join("GlobalSettings_13.gate-restore.tmp").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn kills_and_settle_keep_the_persons_writes() {
        let dir = tmp("kill");
        let g = dir.join("GlobalSettings_13.xml");
        std::fs::write(&g, "mine-1").unwrap();
        let mut guard = SettingsGuard::new(Some(dir.clone()));
        guard.before_launch(0);
        // the person's Studio saves a second before gate kills copy x: kept
        let exit = SystemTime::now();
        std::fs::write(&g, "mine-2").unwrap();
        set_time(&g, exit - Duration::from_secs(1));
        guard.before_launch(1);
        let done = guard.copy_exited("x", &[], 1);
        assert_eq!(done[0]["action"], "adopted", "{done:?}");
        assert_eq!(std::fs::read_to_string(&g).unwrap(), "mine-2");
        // a save while copies run: settle adopts it once it is older than the window...
        std::fs::write(&g, "mine-3").unwrap();
        set_time(&g, exit - Duration::from_secs(5));
        assert!(guard.settle(exit).is_empty(), "too recent to tell");
        let done = guard.settle(exit + Duration::from_secs(6));
        assert_eq!(done[0]["action"], "adopted", "{done:?}");
        // ...so a later self-exit that wrote over it puts back the person's save, not mine-1
        let exit2 = exit + Duration::from_secs(60);
        std::fs::write(&g, "copy").unwrap();
        set_time(&g, exit2 - Duration::from_secs(1));
        let done = guard.copy_exited("y", &[exit2], 0);
        assert_eq!(done[0]["action"], "restored", "{done:?}");
        assert_eq!(std::fs::read_to_string(&g).unwrap(), "mine-3");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A file another process holds without sharing is skipped, never taken as missing (which
    /// could have deleted it on a restore), and a file unreadable at snapshot time is only ever
    /// adopted.
    #[cfg(windows)]
    #[test]
    fn unreadable_files_are_skipped_not_taken_as_missing() {
        use std::os::windows::fs::OpenOptionsExt;
        let hold = |p: &Path| std::fs::File::options().read(true).share_mode(0).open(p).unwrap();
        let dir = tmp("locked");
        let g = dir.join("GlobalSettings_13.xml");
        let f = dir.join("frm.cfg");
        std::fs::write(&g, "mine").unwrap();
        std::fs::write(&f, "frm-1").unwrap();
        let mut guard = SettingsGuard::new(Some(dir.clone()));
        let held = hold(&g);
        guard.before_launch(0); // g can't be read: unknown
        drop(held);
        // a copy exits by itself having written both
        let exit = SystemTime::now();
        std::fs::write(&g, "copy").unwrap();
        std::fs::write(&f, "frm-copy").unwrap();
        // frm.cfg is held while the guard looks: skipped this time, untouched
        let held = hold(&f);
        let done = guard.copy_exited("x", &[exit], 1);
        drop(held);
        assert_eq!(done.len(), 1, "{done:?}");
        assert_eq!((done[0]["file"].as_str(), done[0]["action"].as_str()), (Some("GlobalSettings_13.xml"), Some("adopted")));
        assert_eq!(std::fs::read_to_string(&g).unwrap(), "copy", "no bytes to put back, so kept");
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "frm-copy");
        // readable again at the next exit: put back as usual
        let done = guard.copy_exited("y", &[exit], 0);
        assert_eq!(done[0]["action"], "restored", "{done:?}");
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "frm-1");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn settle_never_adopts_a_missing_file() {
        let dir = tmp("gone");
        let g = dir.join("GlobalSettings_13.xml");
        std::fs::write(&g, "mine").unwrap();
        let mut guard = SettingsGuard::new(Some(dir.clone()));
        guard.before_launch(0);
        std::fs::remove_file(&g).unwrap();
        assert!(guard.settle(SystemTime::now() + Duration::from_secs(60)).is_empty());
        // rewritten by a copy closing: the snapshot still has the bytes to put back
        let exit = SystemTime::now();
        std::fs::write(&g, "copy").unwrap();
        let done = guard.copy_exited("x", &[exit], 0);
        assert_eq!(done[0]["action"], "restored", "{done:?}");
        assert_eq!(std::fs::read_to_string(&g).unwrap(), "mine");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_settings_file_the_copy_created_is_removed_and_off_means_off() {
        let dir = tmp("created");
        let mut guard = SettingsGuard::new(Some(dir.clone()));
        guard.before_launch(0);
        let exit = SystemTime::now();
        std::fs::write(dir.join("frm.cfg"), "x").unwrap();
        let done = guard.copy_exited("x", &[exit], 0);
        assert_eq!(done[0]["action"], "restored");
        assert!(!dir.join("frm.cfg").exists());

        let mut off = SettingsGuard::new(None);
        off.before_launch(0);
        assert!(off.copy_exited("x", &[exit], 0).is_empty());
        assert!(off.settle(exit).is_empty());
        assert!(off.status().is_null());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

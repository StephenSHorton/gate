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
//!   after the copy's exit: the copy wrote it, so the snapshot bytes go back;
//! - changed at another time (the person's own Studio closed and saved): the new bytes become
//!   the snapshot.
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
/// `modified`: its last write time now; `exit`: when the copy's Studio exited.
pub fn decide(snapshot: Option<&[u8]>, current: Option<&[u8]>, modified: Option<SystemTime>, exit: SystemTime) -> Verdict {
    if snapshot == current {
        return Verdict::Same;
    }
    // A file that went away wasn't written by a Studio closing; leave the person's choice.
    let (Some(_), Some(m)) = (current, modified) else { return Verdict::Adopt };
    let from = exit.checked_sub(WRITTEN_BEFORE_EXIT).unwrap_or(std::time::UNIX_EPOCH);
    let to = exit + WRITTEN_AFTER_EXIT;
    if m >= from && m <= to {
        Verdict::Restore
    } else {
        Verdict::Adopt
    }
}

/// The snapshot and what the guard last did.
#[derive(Debug, Default)]
pub struct SettingsGuard {
    dir: Option<PathBuf>,
    /// File -> bytes when the snapshot was taken (None: it didn't exist).
    snapshot: Option<BTreeMap<PathBuf, Option<Vec<u8>>>>,
    /// The last restores/adoptions, newest last (for `gate copy list`).
    log: Vec<Value>,
}

const LOG_KEEP: usize = 10;

fn read(path: &Path) -> (Option<Vec<u8>>, Option<SystemTime>) {
    match std::fs::read(path) {
        Ok(b) => (Some(b), std::fs::metadata(path).and_then(|m| m.modified()).ok()),
        Err(_) => (None, None),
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
        SettingsGuard { dir, snapshot: None, log: vec![] }
    }

    /// Serve is about to launch a copy and `held` copies run already. With none running (or no
    /// snapshot yet) it reads every guarded file afresh.
    pub fn before_launch(&mut self, held: usize) {
        let Some(dir) = &self.dir else { return };
        if held > 0 && self.snapshot.is_some() {
            return;
        }
        self.snapshot = Some(guarded_files(dir).into_iter().map(|f| {
            let bytes = read(&f).0;
            (f, bytes)
        }).collect());
    }

    /// A copy's Studio exited at `exit`; `still_running` copies remain. Restores what the copy
    /// wrote, adopts what someone else wrote, and drops the snapshot when no copy is left.
    /// Returns what it did (one entry per changed file).
    pub fn copy_exited(&mut self, id: &str, exit: SystemTime, still_running: usize) -> Vec<Value> {
        let (Some(dir), Some(snap)) = (&self.dir, &mut self.snapshot) else { return vec![] };
        let mut files: Vec<PathBuf> = snap.keys().cloned().collect();
        for f in guarded_files(dir) {
            if !files.contains(&f) {
                files.push(f);
            }
        }
        let mut done = vec![];
        for f in files {
            let then = snap.get(&f).cloned().flatten();
            let (now, modified) = read(&f);
            let name = f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            match decide(then.as_deref(), now.as_deref(), modified, exit) {
                Verdict::Same => {}
                Verdict::Restore => {
                    let r = put_back(&f, then.as_deref());
                    if let Err(e) = &r {
                        eprintln!("gate: copy {id} changed Studio's {name} and gate couldn't put it back: {e}");
                    }
                    done.push(json!({"copy": id, "file": name, "action": "restored", "error": r.err()}));
                }
                Verdict::Adopt => {
                    snap.insert(f.clone(), now);
                    done.push(json!({"copy": id, "file": name, "action": "adopted"}));
                }
            }
        }
        if still_running == 0 {
            self.snapshot = None;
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
        let exit = t(100);
        // unchanged, whenever written
        assert_eq!(decide(Some(b"a"), Some(b"a"), Some(t(100)), exit), Verdict::Same);
        assert_eq!(decide(None, None, None, exit), Verdict::Same);
        // changed around the copy's exit: the copy wrote it
        for m in [t(100), t(91), t(90), t(102)] {
            assert_eq!(decide(Some(b"a"), Some(b"b"), Some(m), exit), Verdict::Restore, "{m:?}");
        }
        // created by the copy as it closed
        assert_eq!(decide(None, Some(b"b"), Some(t(99)), exit), Verdict::Restore);
        // changed at another time: the person's own Studio
        for m in [t(89), t(103), t(0), t(5000)] {
            assert_eq!(decide(Some(b"a"), Some(b"b"), Some(m), exit), Verdict::Adopt, "{m:?}");
        }
        // gone: never recreated
        assert_eq!(decide(Some(b"a"), None, None, exit), Verdict::Adopt);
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
        let done = guard.copy_exited("x", exit, 1);
        assert_eq!(done.len(), 2, "{done:?}");
        assert!(done.iter().all(|d| d["action"] == "restored" && d["error"].is_null()), "{done:?}");
        assert_eq!(std::fs::read_to_string(&g).unwrap(), "mine-1");
        assert_eq!(std::fs::read_to_string(&b).unwrap(), "basic-1");
        assert_eq!(std::fs::read_to_string(&other).unwrap(), "db-2", "unguarded files are left alone");
        assert!(guard.status()["holding"] == true);

        // the person's Studio saved a minute before copy y exits: adopted, not undone
        std::fs::write(&g, "mine-2").unwrap();
        set_time(&g, exit - Duration::from_secs(60));
        let done = guard.copy_exited("y", exit, 0);
        assert_eq!(done.len(), 1, "{done:?}");
        assert_eq!((done[0]["file"].as_str(), done[0]["action"].as_str()), (Some("GlobalSettings_13.xml"), Some("adopted")));
        assert_eq!(std::fs::read_to_string(&g).unwrap(), "mine-2");
        // no copy left: the snapshot is gone, so an exit now changes nothing
        assert!(guard.status()["holding"] == false);
        std::fs::write(&g, "later").unwrap();
        assert!(guard.copy_exited("z", SystemTime::now(), 0).is_empty());
        assert_eq!(std::fs::read_to_string(&g).unwrap(), "later");
        assert_eq!(guard.status()["last"].as_array().unwrap().len(), 3);
        assert!(!dir.join("GlobalSettings_13.gate-restore.tmp").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_settings_file_the_copy_created_is_removed_and_off_means_off() {
        let dir = tmp("created");
        let mut guard = SettingsGuard::new(Some(dir.clone()));
        guard.before_launch(0);
        let exit = SystemTime::now();
        std::fs::write(dir.join("frm.cfg"), "x").unwrap();
        let done = guard.copy_exited("x", exit, 0);
        assert_eq!(done[0]["action"], "restored");
        assert!(!dir.join("frm.cfg").exists());

        let mut off = SettingsGuard::new(None);
        off.before_launch(0);
        assert!(off.copy_exited("x", exit, 0).is_empty());
        assert!(off.status().is_null());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

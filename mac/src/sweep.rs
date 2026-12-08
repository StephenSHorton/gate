//! Ending Studios whose holder died with its serve (design sections 3.4 and 7). It walks the
//! records, never command lines. A record is judged, changed or deleted only while its lock is
//! held, after reading it again.

use crate::file_lock;
use crate::record::{self, Action, Id, Record, Sweeper, Verdict};
use crate::sys;
use crate::tree::Tree;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Sweeps take turns on this file in the record folder.
const TURN: &str = "studios-sweep.lock";

/// Something a sweep did, or couldn't do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Swept {
    pub key: String,
    pub copy: Option<String>,
    pub file: Option<PathBuf>,
    pub pid: Option<u32>,
    pub killed: bool,
    /// What is wrong, when it wasn't killed.
    pub note: Option<String>,
}

/// Sweeps the record folder. `adopted`: the keys of the holders this serve took over (none for a
/// command). A command that finds another sweep at work leaves it to that one; a serve, whose only
/// sweep this is, goes on after 10 s: each record's own lock still guards it.
pub fn sweep(dir: &Path, who: Sweeper, adopted: &[String]) -> Result<Vec<Swept>, String> {
    let keys = record::keys(dir)?;
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    let wait = if who == Sweeper::Serve { Duration::from_secs(10) } else { Duration::ZERO };
    let turn = lock_within(&dir.join(TURN), wait)?;
    if turn.is_none() && who == Sweeper::Cli {
        return Ok(Vec::new());
    }
    let swept = keys.iter().filter_map(|k| one(dir, k, who, adopted.contains(k))).collect();
    drop(turn);
    Ok(swept)
}

/// Ends what one dead holder left; a live one's is left alone. For serve, when it sees one of its
/// holders die: on a thread of its own, since it waits for a Studio that may still appear.
pub fn after_holder(dir: &Path, key: &str) -> Option<Swept> {
    while let Ok(Some(rec)) = record::read(dir, key) {
        let swept = one(dir, key, Sweeper::Cli, false);
        if swept.is_some() || !record::may_appear(&rec, sys::now_us()) {
            return swept;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    None // it tidied up itself
}

fn lock_within(path: &Path, wait: Duration) -> Result<Option<File>, String> {
    let until = Instant::now() + wait;
    loop {
        match sys::try_lock(path)? {
            Some(f) => return Ok(Some(f)),
            None if Instant::now() >= until => return Ok(None),
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    }
}

fn report(key: &str, rec: Option<&Record>, pid: Option<u32>, note: String) -> Swept {
    let (copy, file) = rec.map(|r| (r.copy.clone(), r.file.clone())).unwrap_or_default();
    Swept { key: key.into(), copy, file, pid: pid.or(rec.and_then(|r| r.pid)), killed: false, note: Some(note) }
}

fn one(dir: &Path, key: &str, who: Sweeper, adopted: bool) -> Option<Swept> {
    let path = record::lock_path(dir, key);
    let lock = match sys::try_lock(&path) {
        Ok(l) => l,
        Err(e) => return Some(report(key, None, None, e)),
    };
    let lock = match record::sweep_action(who, lock.is_none(), adopted) {
        Action::Skip => return None,
        Action::Judge => lock?,
        Action::EndHolder => match end_holder(dir, key, &path) {
            Ok(l) => l,
            Err(s) => return Some(*s),
        },
    };
    let swept = judge(dir, key);
    drop(lock);
    swept
}

/// A holder no serve has: it gets 3 s to end by itself, or the time its Studio's sign-in may take
/// (it goes on hiding the window meanwhile).
fn end_holder(dir: &Path, key: &str, path: &Path) -> Result<File, Box<Swept>> {
    let fail = |rec: Option<&Record>, pid, e: String| Box::new(report(key, rec, pid, e));
    let waits = record::read(dir, key).ok().flatten().and_then(|r| r.exe).is_some_and(|e| crate::sign_in::matters(&e));
    let limit = if waits { Duration::from_micros(crate::sign_in::CAP_US + 2_000_000) } else { Duration::from_secs(3) };
    if let Some(l) = lock_within(path, limit).map_err(|e| fail(None, None, e))? {
        return Ok(l);
    }
    let rec = record::read(dir, key).map_err(|e| fail(None, None, e))?;
    let Some(rec) = rec else { return Err(fail(None, None, "a process holds its lock without a record".into())) };
    let stuck = || {
        let note = format!("gate can't end its holder process (gate __hold, pid {}): end it by hand", rec.holder.pid);
        fail(Some(&rec), Some(rec.holder.pid), note)
    };
    if sys::kill_proven(rec.holder) != Verdict::Ours {
        return Err(stuck());
    }
    lock_within(path, Duration::from_secs(2)).ok().flatten().ok_or_else(stuck)
}

/// Judges a record whose lock we hold.
fn judge(dir: &Path, key: &str) -> Option<Swept> {
    let mut rec = match record::read(dir, key) {
        Ok(Some(r)) => r,
        Ok(None) => {
            record::remove(dir, key); // a lock file on its own
            return None;
        }
        Err(e) => return Some(report(key, None, None, e)),
    };
    if rec.exe.is_none() {
        // An older gate also listed the person's: only what proves itself now counts.
        rec.children.clear();
        rec.exe = rec.main().and_then(studio_of);
    }
    let mut killed: Option<Id> = None;
    let mut until = Instant::now() + Duration::from_secs(5);
    let mut waited = false;
    loop {
        // What it started since the record was written is named in it before it is killed.
        let before = rec.children.clone();
        match rec.main() {
            Some(main) => {
                let program = rec.program();
                if let (Some(program), Some(snap)) = (program, sys::snapshot()) {
                    let mut tree = Tree { children: before.clone(), ..Tree::new(main) };
                    tree.look(&snap, |id| sys::kind(id, &program));
                    rec.children = tree.children;
                }
            }
            None => {
                let Some(procs) = sys::keyed() else {
                    return Some(report(key, Some(&rec), None, "gate can't list this Mac's processes".into()));
                };
                match record::by_key(&rec, sys::uid(), &procs)[..] {
                    [] => {}
                    [id] => {
                        // Named first; the next pass looks for what it started, then kills.
                        rec.set_main(Some(id));
                        if let Err(e) = record::write(dir, &rec) {
                            return Some(report(key, Some(&rec), None, e));
                        }
                        continue;
                    }
                    _ => return Some(report(key, Some(&rec), None, "gate can't tell which Studio it started: close it by hand".into())),
                }
            }
        }
        if rec.children != before {
            if let Err(e) = record::write(dir, &rec) {
                return Some(report(key, Some(&rec), None, e));
            }
        }
        let j = record::judge(&rec, sys::uid(), sys::look);
        if let Some(main) = rec.main().filter(|m| !waited && j.kill.contains(m)) {
            // Its sign-in first; it may have started more meanwhile.
            waited = true;
            let began = Instant::now();
            crate::sign_in::wait(main);
            until += began.elapsed();
            continue;
        }
        for id in &j.kill {
            let v = if rec.main() == Some(*id) { sys::kill_proven(*id) } else { kill_child(&rec, *id) };
            if v == Verdict::Ours {
                killed = killed.or(Some(*id));
            }
        }
        if j.kill.is_empty() && j.keep.is_empty() {
            if killed.is_none() && record::may_appear(&rec, sys::now_us()) {
                return None;
            }
            remove(dir, &rec);
            return killed.map(|id| Swept { killed: true, note: None, ..report(key, Some(&rec), Some(id.pid), String::new()) });
        }
        if j.kill.is_empty() || Instant::now() >= until {
            let left: Vec<Id> = j.kill.iter().chain(&j.keep).copied().collect();
            // The Studio's pid stays even if it is gone: a record without one means something else.
            rec.children.retain(|c| left.contains(c));
            let _ = record::write(dir, &rec);
            let note = "gate can't tell whether this process is still the Studio it started, or it won't die: end it by hand";
            return Some(report(key, Some(&rec), left.first().map(|i| i.pid), note.into()));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The program of a running Studio.
fn studio_of(main: Id) -> Option<PathBuf> {
    sys::program(main.pid).filter(|_| sys::id_of(main.pid) == Some(main)).map(PathBuf::from)
}

fn kill_child(rec: &Record, id: Id) -> Verdict {
    rec.program().map_or(Verdict::Unknown, |p| sys::kill_child(id, &p))
}

fn remove(dir: &Path, rec: &Record) {
    if let Some(f) = &rec.file {
        file_lock::clear(dir, Some(&rec.key), f);
    }
    if let Some(h) = &rec.handover {
        let _ = std::fs::remove_file(&h.socket);
    }
    record::remove(dir, &rec.key);
}

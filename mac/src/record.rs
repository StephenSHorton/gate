//! The record of one Studio (`<dir>/<key>.json`) and what it allows (design sections 4 and 7).
//!
//! The rule everything here serves: gate may signal a process only if a record names its pid,
//! and, read right before the signal, the process is this user's and started at exactly the
//! recorded time. The executable's path and the command line play no part.

use crate::route::{Route, OPEN_LIMIT};
use crate::tree::{kind_of, Kind};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};

pub const VERSION: u32 = 1;

/// A process: its pid and start time (microseconds since 1970), which together are never reused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Id {
    pub pid: u32,
    pub created: u64,
}

/// Where a handed-over holder waits for the next serve.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Handover {
    pub socket: PathBuf,
    pub token: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub v: u32,
    pub key: String,
    pub copy: Option<String>,
    pub file: Option<PathBuf>,
    /// When the record was made, before the Studio was started.
    pub at: u64,
    #[serde(default)]
    pub route: Route,
    /// The Studio's program. None: an older gate's record, whose children may be the person's.
    #[serde(default)]
    pub exe: Option<PathBuf>,
    /// The Studio; unset until it has started.
    pub pid: Option<u32>,
    pub created: Option<u64>,
    pub children: Vec<Id>,
    pub holder: Id,
    pub handover: Option<Handover>,
}

impl Record {
    pub fn main(&self) -> Option<Id> {
        Some(Id { pid: self.pid?, created: self.created? })
    }

    /// What its Studio's program is called.
    pub fn program(&self) -> Option<String> {
        Some(self.exe.as_ref()?.file_name()?.to_string_lossy().into_owned())
    }

    pub fn set_main(&mut self, id: Option<Id>) {
        self.pid = id.map(|i| i.pid);
        self.created = id.map(|i| i.created);
    }
}

/// What a pid shows now. A zombie is `Gone`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Look {
    Gone,
    Unreadable,
    Is { uid: u32, created: u64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Proven ours: it may be signalled.
    Ours,
    /// It ended; whatever has the pid now is something else.
    Gone,
    /// Can't tell: no signal, and the record stays.
    Unknown,
}

pub fn prove(id: Id, look: Look, our_uid: u32) -> Verdict {
    match look {
        // 0 and 1 mean "my group" and launchd to kill(2); no Studio has them.
        _ if id.pid <= 1 => Verdict::Unknown,
        Look::Gone => Verdict::Gone,
        Look::Unreadable => Verdict::Unknown,
        Look::Is { created, .. } if created != id.created => Verdict::Gone,
        Look::Is { uid, .. } if uid != our_uid => Verdict::Unknown,
        Look::Is { .. } => Verdict::Ours,
    }
}

/// What a sweep does with a record whose holder is dead. Processes in neither list are gone.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Judged {
    pub kill: Vec<Id>,
    /// Couldn't be judged: they stay in the record for the next sweep.
    pub keep: Vec<Id>,
}

/// Judges the Studio and each child by itself, the Studio dead or not.
pub fn judge(rec: &Record, our_uid: u32, look: impl Fn(u32) -> Look) -> Judged {
    let mut out = Judged::default();
    for id in rec.main().into_iter().chain(rec.children.iter().copied()) {
        match prove(id, look(id.pid), our_uid) {
            Verdict::Ours => out.kill.push(id),
            Verdict::Unknown => out.keep.push(id),
            Verdict::Gone => {}
        }
    }
    out
}

/// A running process and the gate key in its environment, if that could be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Keyed {
    pub id: Id,
    pub uid: u32,
    pub key: Option<String>,
    pub ppid: u32,
    pub program: String,
    pub args: Vec<String>,
}

/// A record without a pid: what may be its Studio. It carries the key, is ours, started after the
/// record was made and runs on its file. The person's Studio may have the key too: the hidden one
/// starts it (`tree`) and it inherits it. That one has a Studio for a parent, or says it had.
pub fn by_key(rec: &Record, our_uid: u32, procs: &[Keyed]) -> Vec<Id> {
    if rec.main().is_some() {
        return Vec::new();
    }
    let Some(file) = rec.file.as_ref().map(|f| f.to_string_lossy().into_owned()) else { return Vec::new() };
    let name = rec.program().unwrap_or_default();
    let studio = |p: &Keyed| kind_of(&p.program, &name) == Kind::Studio;
    let parented = |p: &Keyed| {
        p.args.iter().any(|a| a.trim_start_matches('-').eq_ignore_ascii_case("parentPid")) || procs.iter().any(|q| q.id.pid == p.ppid && studio(q))
    };
    let named = |p: &Keyed| p.args.iter().skip(1).any(|a| *a == file);
    let ours = |p: &&Keyed| studio(p) && named(p) && !parented(p) && p.key.as_deref() == Some(rec.key.as_str()) && p.uid == our_uid && p.id.created >= rec.at && p.id.pid > 1;
    procs.iter().filter(ours).map(|p| p.id).collect()
}

/// Whether the Studio of a record without a pid may yet appear: macOS may still be opening the
/// app (route B) when its holder is already gone. Until it can't, the record stays. `now` is in
/// microseconds since 1970.
pub fn may_appear(rec: &Record, now: u64) -> bool {
    let limit = 2 * OPEN_LIMIT.as_micros() as u64; // twice, to be safe
    rec.main().is_none() && !rec.route.is_parent() && now < rec.at.saturating_add(limit)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sweeper {
    /// A `gate` command, with or without a serve running.
    Cli,
    /// The serve that owns the copies, at its start, after adopting.
    Serve,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Judge,
    Skip,
    /// A leftover holder: wait for its lock, then end it if it can be proven.
    EndHolder,
}

/// What a sweep does with one record. `lock_taken`: a holder lives.
pub fn sweep_action(who: Sweeper, lock_taken: bool, adopted: bool) -> Action {
    match (lock_taken, who, adopted) {
        (false, ..) => Action::Judge,
        (true, Sweeper::Serve, false) => Action::EndHolder,
        (true, ..) => Action::Skip,
    }
}

// ---------------------------------------------------------------------------------------------
// Files

/// A key is 32 lower-case hex digits, so it is always a plain file name.
pub fn is_key(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub fn path(dir: &Path, key: &str) -> PathBuf {
    dir.join(format!("{key}.json"))
}

pub fn lock_path(dir: &Path, key: &str) -> PathBuf {
    dir.join(format!("{key}.lock"))
}

/// Writes the record in one step: a reader sees the old one or the new one.
pub fn write(dir: &Path, rec: &Record) -> Result<(), String> {
    let (to, tmp) = (path(dir, &rec.key), dir.join(format!("{}.tmp", rec.key)));
    let go = || -> std::io::Result<()> {
        let mut open = std::fs::File::options();
        open.write(true).create(true).truncate(true);
        #[cfg(unix)] // it may hold a handover's token
        std::os::unix::fs::OpenOptionsExt::mode(&mut open, 0o600);
        let mut f = open.open(&tmp)?;
        f.write_all(&serde_json::to_vec(rec)?)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, &to)
    };
    go().map_err(|e| format!("can't write {}: {e}", to.display()))
}

/// `Ok(None)`: there is none. An error: there is one gate can't read, which stays.
pub fn read(dir: &Path, key: &str) -> Result<Option<Record>, String> {
    let p = path(dir, key);
    let bytes = match std::fs::read(&p) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("can't read {}: {e}", p.display())),
    };
    let rec: Record = serde_json::from_slice(&bytes).map_err(|e| format!("{} isn't a record this gate knows: {e}", p.display()))?;
    if rec.v != VERSION || rec.key != key {
        return Err(format!("{} isn't a record this gate knows", p.display()));
    }
    Ok(Some(rec))
}

/// Every key with a record or a lock file. No folder yet means none.
pub fn keys(dir: &Path) -> Result<Vec<String>, String> {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("can't read {}: {e}", dir.display())),
    };
    let mut out: Vec<String> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let key = name.strip_suffix(".json").or_else(|| name.strip_suffix(".lock"))?;
            is_key(key).then(|| key.to_string())
        })
        .collect();
    out.sort();
    out.dedup();
    Ok(out)
}

/// Every readable record (for "is this file open in one of gate's Studios").
pub fn all(dir: &Path) -> Result<Vec<Record>, String> {
    Ok(keys(dir)?.iter().filter_map(|k| read(dir, k).ok().flatten()).collect())
}

/// Removes a record, then its lock file. Only while holding the lock.
pub fn remove(dir: &Path, key: &str) {
    let _ = std::fs::remove_file(path(dir, key));
    let _ = std::fs::remove_file(dir.join(format!("{key}.tmp")));
    let _ = std::fs::remove_file(lock_path(dir, key));
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "0123456789abcdef0123456789abcdef";
    const UID: u32 = 501;

    fn id(pid: u32, created: u64) -> Id {
        Id { pid, created }
    }

    fn rec() -> Record {
        Record {
            v: VERSION,
            key: KEY.into(),
            copy: Some("shelf".into()),
            file: Some("/x/gate-shelf.rbxl".into()),
            at: 1000,
            route: Route::Open,
            exe: Some("/x/Studio".into()),
            pid: Some(50),
            created: Some(2000),
            children: vec![id(60, 3000)],
            holder: id(49, 900),
            handover: None,
        }
    }

    fn is(uid: u32, created: u64) -> Look {
        Look::Is { uid, created }
    }

    #[test]
    fn a_kill_needs_pid_start_time_and_user() {
        let me = id(50, 2000);
        assert_eq!(prove(me, is(UID, 2000), UID), Verdict::Ours);
        for (look, want) in [
            (is(UID, 2001), Verdict::Gone),
            (is(UID, 1999), Verdict::Gone),
            (is(0, 2000), Verdict::Unknown),
            (Look::Gone, Verdict::Gone),
            (Look::Unreadable, Verdict::Unknown),
        ] {
            assert_eq!(prove(me, look, UID), want, "{look:?}");
        }
        // Never launchd, and never kill(0).
        for pid in [0, 1] {
            assert_eq!(prove(id(pid, 2000), is(UID, 2000), UID), Verdict::Unknown);
        }
        // Only pids the record names are asked about.
        let j = judge(&rec(), UID, |pid| if pid == 50 || pid == 60 { Look::Gone } else { panic!("asked about {pid}") });
        assert_eq!(j, Judged::default());
    }

    #[test]
    fn a_dead_main_with_a_living_child_still_kills_the_child() {
        for main in [Look::Gone, is(UID, 9999)] {
            let j = judge(&rec(), UID, |pid| if pid == 50 { main } else { is(UID, 3000) });
            assert_eq!(j, Judged { kill: vec![id(60, 3000)], keep: vec![] });
        }
    }

    #[test]
    fn an_unreadable_process_keeps_the_record() {
        let j = judge(&rec(), UID, |pid| if pid == 50 { is(UID, 2000) } else { Look::Unreadable });
        assert_eq!(j, Judged { kill: vec![id(50, 2000)], keep: vec![id(60, 3000)] });
    }

    #[test]
    fn a_record_without_a_pid_authorizes_only_its_key() {
        let p = |pid, created, uid, key: Option<&str>| Keyed {
            id: id(pid, created),
            uid,
            key: key.map(str::to_string),
            ppid: 49,
            program: "/y/Studio".into(),
            args: vec!["Studio".into(), "/x/gate-shelf.rbxl".into()],
        };
        let procs = [
            p(70, 1500, UID, Some(KEY)),
            p(71, 1000, UID, Some(KEY)),
            p(72, 999, UID, Some(KEY)), // older than the record
            p(73, 1500, 0, Some(KEY)),  // someone else's
            p(74, 1500, UID, Some("ffffffffffffffffffffffffffffffff")),
            p(75, 1500, UID, None), // can't be read, or has none: the person's Studio
        ];
        let no_pid = Record { pid: None, created: None, children: vec![], ..rec() };
        assert_eq!(by_key(&no_pid, UID, &procs), [id(70, 1500), id(71, 1000)]);
        // The person's, which the Studio started: by its parent, or by what it says of a dead one.
        let mine = p(70, 1500, UID, Some(KEY));
        let child = Keyed { ppid: 70, ..p(80, 1600, UID, Some(KEY)) };
        assert_eq!(by_key(&no_pid, UID, &[mine.clone(), child.clone()]), [id(70, 1500)]);
        let args = ["Studio", "-localPlaceFile", "/x/gate-shelf.rbxl", "-parentPid", "70"].map(String::from).to_vec();
        assert!(by_key(&no_pid, UID, &[Keyed { ppid: 1, args, ..child }]).is_empty());
        // On another file, or a helper that inherited the key.
        assert!(by_key(&no_pid, UID, &[Keyed { args: vec!["Studio".into(), "/x/b.rbxl".into()], ..mine.clone() }]).is_empty());
        assert!(by_key(&no_pid, UID, &[Keyed { program: "/bin/sh".into(), ..mine }]).is_empty());
        assert_eq!(judge(&no_pid, UID, |_| panic!("no pid to ask about")), Judged::default());
        // Once the pid is known the key authorizes nothing more.
        assert!(by_key(&rec(), UID, &procs).is_empty());
    }

    #[test]
    fn a_studio_macos_may_still_open_keeps_its_record() {
        let no_pid = Record { pid: None, created: None, children: vec![], ..rec() };
        let limit = 2 * OPEN_LIMIT.as_micros() as u64;
        assert!(may_appear(&no_pid, no_pid.at) && may_appear(&no_pid, no_pid.at + limit - 1));
        assert!(!may_appear(&no_pid, no_pid.at + limit));
        // One whose pid is known is there already, and so is one the holder spawned itself.
        assert!(!may_appear(&rec(), rec().at));
        assert!(!may_appear(&Record { route: Route::Exec, ..no_pid.clone() }, no_pid.at));
    }

    #[test]
    fn only_the_owning_serve_may_end_a_live_holder() {
        for who in [Sweeper::Cli, Sweeper::Serve] {
            assert_eq!(sweep_action(who, false, false), Action::Judge);
            assert_eq!(sweep_action(who, true, true), Action::Skip);
        }
        assert_eq!(sweep_action(Sweeper::Cli, true, false), Action::Skip);
        assert_eq!(sweep_action(Sweeper::Serve, true, false), Action::EndHolder);
    }

    #[test]
    fn a_record_reads_back_and_a_strange_one_stays() {
        let dir = std::env::temp_dir().join(format!("gate-mac-record-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(keys(&dir), Ok(vec![]));
        std::fs::create_dir_all(&dir).unwrap();
        write(&dir, &rec()).unwrap();
        write(&dir, &rec()).unwrap();
        assert_eq!(read(&dir, KEY), Ok(Some(rec())));
        assert_eq!(all(&dir), Ok(vec![rec()]));
        let other = "f".repeat(32);
        std::fs::write(path(&dir, &other), "{\"v\": 2}").unwrap();
        std::fs::write(dir.join("notes.json"), "").unwrap();
        assert!(read(&dir, &other).is_err());
        assert_eq!(keys(&dir), Ok(vec![KEY.to_string(), other]));
        remove(&dir, KEY);
        assert_eq!(read(&dir, KEY), Ok(None));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

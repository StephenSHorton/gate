//! Studio's auto-recovery files of gate's copies.
//!
//! After about 15 minutes Studio writes `<place file's stem>_AutoRecovery_<n>.rbxl` into one
//! folder per account (`%LOCALAPPDATA%\Roblox\RobloxStudio\AutoSaves`, on a Mac
//! `~/Library/Application Support/Roblox/RobloxStudio/AutoSaves`). gate ends Studios by killing
//! them, so a copy's stay there, and the person's own Studio may offer to recover them. They can
//! also be the only copy of world edits nobody pulled yet. So gate moves them ([`clear`]), when the
//! copy's Studio has ended (`Studios::stop`) and when the copy is removed (`Copies::remove`), to
//! where `gate doctor --fix` moves leftovers: `~/.gate/recovery-moved/<UTC time>/`. [`prune`]
//! deletes old ones there, the only place where gate ever deletes a recovery file.
//!
//! The folder also holds the person's own recovery files, and those of copies of other gate homes.
//! So a file is a copy's only when:
//! - its name is exactly a copy file's ([`copy_of`]);
//! - it isn't a readable place without that copy's mark ([`Mark::Other`]: a person's own place
//!   that happens to be called `gate-house.rbxl`);
//! - no running Studio, whoever started it, has the copy or the file itself open ([`held`]). A
//!   Studio gate can't read counts as one that has.
//!
//! The folder is always given: [`autosaves_dir`] is asked only by `Copies::open` and `gate doctor`.

use crate::copies::{check_id, lock_file, studio_name};
use crate::doctor::{move_out, MOVED_NOTE, RECOVERY_DIR};
use crate::runner;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Env var naming the folder of Studio's auto-recovery files (tests).
pub const AUTOSAVES_ENV: &str = "GATE_AUTOSAVES_DIR";

/// Studio's auto-recovery folder for the user whose gate home (`~/.gate`) is `home`:
/// [`AUTOSAVES_ENV`], else Studio's own. `%LOCALAPPDATA%` counts only inside that user's folder: a
/// gate run with another home (a test's) must never reach the real files.
pub fn autosaves_dir(mac: bool, home: &Path, env: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let set = |k: &str| env(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    if let Some(d) = set(AUTOSAVES_ENV) {
        return Some(d);
    }
    let user = home.parent()?;
    let support = if mac {
        user.join("Library").join("Application Support")
    } else {
        let low = |p: &Path| PathBuf::from(p.to_string_lossy().to_lowercase());
        set("LOCALAPPDATA").filter(|l| low(l).starts_with(low(user)))?
    };
    Some(support.join("Roblox").join("RobloxStudio").join("AutoSaves"))
}

/// [`autosaves_dir`] on this computer; none where Studio doesn't run.
pub fn autosaves_here(home: &Path) -> Option<PathBuf> {
    if !cfg!(any(windows, target_os = "macos")) {
        return None;
    }
    autosaves_dir(cfg!(target_os = "macos"), home, |k| std::env::var_os(k))
}

/// The copy (or `gate test` place) whose auto-recovery file is called `name`: exactly
/// `gate-<valid id>_AutoRecovery_<digits>.rbxl`. Ids have no `_` and no capitals, so the recovery
/// file of a recovery file, and any other name that only starts like one, is nobody's. Pure.
pub fn copy_of(name: &str) -> Option<&str> {
    let (id, n) = name.strip_prefix("gate-")?.strip_suffix(".rbxl")?.split_once("_AutoRecovery_")?;
    (!n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) && check_id(id).is_ok()).then_some(id)
}

/// One auto-recovery file with a copy's name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub id: String,
    pub name: String,
    pub file: PathBuf,
}

/// The files in `dir` named as a copy's ([`copy_of`]), sorted. None when there is no such folder.
pub fn list(dir: &Path) -> Result<Vec<Found>, String> {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(format!("can't list {} ({e})", dir.display())),
    };
    let mut out: Vec<Found> = entries
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let id = copy_of(&name)?.to_string();
            Some(Found { id, name, file: e.path() })
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// What a recovery file's own content says about whose it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    /// It carries the copy's mark (`ServerStorage.GateCopy`).
    Copy,
    /// A place gate can read that has no mark, or another copy's.
    Other,
    /// gate can't read it (cut off by the kill, say): only its name says whose it is.
    Unreadable,
}

/// The [`Mark`] of `f`.
pub fn mark(f: &Found) -> Mark {
    match std::fs::read(&f.file).map_err(|e| e.to_string()).and_then(|b| crate::rbxl::read_marker(&b)) {
        Ok(Some(m)) if m.id == f.id => Mark::Copy,
        Ok(_) => Mark::Other,
        Err(_) => Mark::Unreadable,
    }
}

/// The command lines of every Studio running now, lowercase, whoever started them: the installed
/// Studio's, and those of `exe` and `GATE_STUDIO_EXE` (stand-ins). Err when the processes can't be
/// listed or one of those Studios' command line can't be read: it may have any copy open.
pub fn studio_lines(exe: Option<&str>) -> Result<Vec<String>, String> {
    let env = std::env::var_os(crate::studios::STUDIO_EXE_ENV).and_then(|v| PathBuf::from(v).file_name().map(|n| n.to_string_lossy().into_owned()));
    let mut names = vec![runner::STUDIO_PROCESS.to_string()];
    names.extend(env);
    names.extend(exe.map(String::from));
    names.sort();
    names.dedup();
    let mut out = vec![];
    for n in &names {
        out.extend(read_all(&|| runner::list_processes_named(n), &|| runner::pids_named(n), &has_ended)?);
    }
    Ok(out)
}

/// Whether `pid`, still in the process list, has ended (something holds a handle to it).
fn has_ended(_pid: u32) -> bool {
    #[cfg(windows)]
    return matches!(runner::probe_pid(_pid), runner::PidProbe::Gone | runner::PidProbe::Exited);
    #[cfg(not(windows))]
    false
}

/// The command lines `list` gives, lowercase, once there is one for every pid of `pids` that
/// hasn't `ended`. Asked a few times: one may start or end in between.
fn read_all(
    list: &dyn Fn() -> Result<Vec<(u32, String)>, String>,
    pids: &dyn Fn() -> Result<Vec<u32>, String>,
    ended: &dyn Fn(u32) -> bool,
) -> Result<Vec<String>, String> {
    let mut unread = None;
    for n in 0..3 {
        if n > 0 {
            std::thread::sleep(Duration::from_millis(50));
        }
        let lines = list()?;
        let read = |pid: u32| lines.iter().any(|(p, line)| *p == pid && !line.trim().is_empty());
        unread = pids()?.into_iter().find(|p| !read(*p) && !ended(*p));
        if unread.is_none() {
            return Ok(lines.into_iter().map(|(_, line)| line.to_lowercase()).collect());
        }
    }
    Err(format!("the command line of the Studio with pid {} can't be read", unread.unwrap_or_default()))
}

/// Whether a Studio with one of these command lines ([`studio_lines`]) has the copy of `f` open
/// (by its file's name, in any folder: another gate home may have a copy of that id), or a
/// Studio has `f` itself open.
pub fn held(f: &Found, lines: &[String]) -> bool {
    let copy = studio_name(&f.id).to_lowercase();
    lines.iter().any(|l| l.contains(&copy)) || opened(f, lines)
}

/// Whether a Studio has `f` itself open: its name on a command line, or the lock beside it.
fn opened(f: &Found, lines: &[String]) -> bool {
    let own = f.name.to_lowercase();
    let lock = std::fs::symlink_metadata(lock_file(&f.file));
    lines.iter().any(|l| l.contains(&own)) || !lock.is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}

/// What [`clear`] did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Cleared {
    /// The names of the files moved.
    pub moved: Vec<String>,
    /// The folder they are in now.
    pub to: Option<PathBuf>,
    /// The files that stay in Studio's folder, and why.
    pub kept: Option<String>,
    /// How many old files [`prune`] deleted.
    pub pruned: usize,
}

impl Cleared {
    /// Where the copy's files are, for whoever has to find them; None when there were none.
    pub fn said(&self) -> Option<String> {
        let moved = self.to.as_ref().map(|to| format!("its auto-recovery files, which may have world edits nobody pulled, are in {}", to.display()));
        let kept = self.kept.as_ref().map(|k| format!("auto-recovery files stay in {k}"));
        (moved.is_some() || kept.is_some()).then(|| moved.into_iter().chain(kept).collect::<Vec<_>>().join("; "))
    }
}

/// Moves copy `id`'s auto-recovery files from `dir` into a new `home/recovery-moved/<UTC time of
/// now>/`, once its Studio has ended, then prunes prior moves. `doubt`: why a Studio may still
/// have the copy open (its lock, say); then they stay. Callers never fail for what stays.
pub fn clear(dir: &Path, home: &Path, id: &str, doubt: Option<String>, exe: Option<&str>, now: u64) -> Cleared {
    let mut out = match move_copys(dir, home, id, doubt, exe, now) {
        Ok(c) => c,
        Err(why) => Cleared { kept: Some(format!("{}: {why}", dir.display())), ..Cleared::default() },
    };
    out.pruned = prune_to(home, exe, now, KEEP_BYTES, out.to.as_deref());
    out
}

fn move_copys(dir: &Path, home: &Path, id: &str, doubt: Option<String>, exe: Option<&str>, now: u64) -> Result<Cleared, String> {
    let mine: Vec<Found> = list(dir)?.into_iter().filter(|f| f.id == id).collect();
    if mine.is_empty() {
        return Ok(Cleared::default());
    }
    if let Some(why) = doubt {
        return Err(format!("a Studio may have the copy open ({why})"));
    }
    let lines = studio_lines(exe).map_err(|e| format!("can't tell which copies a Studio has open ({e})"))?;
    let (mut names, mut kept) = (vec![], vec![]);
    for f in mine {
        if held(&f, &lines) {
            kept.push(format!("{} (a running Studio has it or a copy of that name open)", f.name));
        } else if mark(&f) == Mark::Other {
            kept.push(format!("{} (it doesn't carry this copy's mark)", f.name));
        } else {
            names.push(f.name);
        }
    }
    let (moved, to) = if names.is_empty() { (vec![], None) } else { move_out(dir, &names, &home.join(RECOVERY_DIR), now, true, &mut kept) };
    let kept = (!kept.is_empty()).then(|| format!("{}: {}", dir.display(), kept.join(", ")));
    Ok(Cleared { moved: moved.into_iter().map(|m| m.name).collect(), to, kept, pruned: 0 })
}

/// Age limit in days since the last modification.
pub const KEEP_DAYS: u64 = 14;
/// The most that files gate moved by itself take together: past it the oldest go first.
pub const KEEP_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// No file goes for [`KEEP_BYTES`] in its first day.
const FRESH_SECS: u64 = 24 * 3600;

/// When the folder `name` in `recovery-moved` was made: `20261212T101500Z`, or that with `-2`.
/// None for a name gate doesn't give.
fn moved_at(name: &str) -> Option<u64> {
    let (stamp, n) = name.split_once('-').map_or((name, None), |(s, n)| (s, Some(n)));
    if !stamp.is_ascii() || stamp.len() != 16 || n.is_some_and(|n| n.is_empty() || !n.bytes().all(|b| b.is_ascii_digit())) {
        return None;
    }
    let iso = format!("{}-{}-{}:{}:{}", &stamp[..4], &stamp[4..6], &stamp[6..11], &stamp[11..13], &stamp[13..]);
    crate::auth::parse_iso(&iso).filter(|t| crate::auth::iso(*t) == iso)
}

/// Deletes moved recovery files from `home/recovery-moved`: those last modified over [`KEEP_DAYS`] ago, and
/// the oldest past [`KEEP_BYTES`]. Files `gate doctor --fix` moved, because someone asked, go by
/// age only. Returns how many went.
pub fn prune(home: &Path, exe: Option<&str>, now: u64) -> usize {
    prune_to(home, exe, now, KEEP_BYTES, None)
}

fn prune_to(home: &Path, exe: Option<&str>, now: u64, keep_bytes: u64, just_moved: Option<&Path>) -> usize {
    let Ok(entries) = std::fs::read_dir(home.join(RECOVERY_DIR)) else { return 0 };
    let now = std::time::UNIX_EPOCH + Duration::from_secs(now);
    let mut total = 0u64;
    let mut files = Vec::new();
    for entry in entries.flatten() {
        // The folder stamp identifies gate's folders, but files in one move can have different ages.
        if !entry.file_type().is_ok_and(|t| t.is_dir()) || entry.file_name().to_str().and_then(moved_at).is_none() {
            continue;
        }
        let dir = entry.path();
        let note = std::fs::read(dir.join(MOVED_NOTE)).ok().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok());
        let auto = note.is_some_and(|n| n["auto"] == true);
        for f in list(&dir).unwrap_or_default() {
            let Ok(meta) = std::fs::symlink_metadata(&f.file) else { continue };
            let Ok(modified) = meta.modified() else { continue };
            let bytes = if auto { meta.len() } else { 0 };
            total += bytes;
            // A rename preserves even an expired mtime. Count the new bytes, but keep
            // the entire move available at the path clear returns until a later prune.
            if Some(dir.as_path()) != just_moved {
                files.push((modified, bytes, f));
            }
        }
    }
    files.sort_by_key(|(modified, _, _)| *modified);
    let mut lines = None;
    let mut touched = std::collections::BTreeSet::new();
    let mut gone = 0;
    for (modified, bytes, f) in files {
        let age = now.duration_since(modified).unwrap_or_default();
        let expired = age > Duration::from_secs(KEEP_DAYS * 24 * 3600);
        let over = bytes > 0 && total > keep_bytes && age > Duration::from_secs(FRESH_SECS);
        if !expired && !over {
            continue;
        }
        let Ok(running) = lines.get_or_insert_with(|| studio_lines(exe)) else { return 0 };
        // Only a successful deletion frees space. Never delete an open or unreadable copy.
        if !opened(&f, running) && mark(&f) == Mark::Copy && std::fs::remove_file(&f.file).is_ok() {
            gone += 1;
            total -= bytes;
            touched.insert(f.file.parent().unwrap().to_owned());
        }
    }
    for dir in touched {
        // the folder goes once nothing but gate's own note is left in it
        let only_note = std::fs::read_dir(&dir).is_ok_and(|mut d| d.all(|e| e.is_ok_and(|e| e.file_name() == MOVED_NOTE)));
        if only_note {
            let _ = std::fs::remove_file(dir.join(MOVED_NOTE));
            let _ = std::fs::remove_dir(&dir);
        }
    }
    gone
}

/// Every file in the folder named as a copy's, sorted by what `gate doctor` does with it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Leftovers {
    /// Left by a copy whose Studio has ended.
    pub left: Vec<Found>,
    /// A running Studio has the copy open: not left over yet.
    pub held: Vec<Found>,
    /// Readable, without the copy's mark: not gate's.
    pub other: Vec<Found>,
}

/// The copies of the gate home `home` that a Studio has, or may have, open going by their lock
/// ([`crate::copies::lock_state`]): one opened through File > Open is in no command line.
pub fn open_copies(home: &Path) -> Result<Vec<String>, String> {
    use crate::copies::{lock_state, Copies, LockState};
    let reg = Copies::new(home).load()?;
    let open = |c: &&crate::copies::CopyEntry| matches!(lock_state(home, &c.file), LockState::Held(_) | LockState::Unsure(_));
    Ok(reg.copies.iter().filter(open).map(|c| c.id.clone()).collect())
}

/// Sorts the files in `dir`; `lines`: [`studio_lines`], `open`: [`open_copies`].
pub fn leftovers(dir: &Path, lines: &[String], open: &[String]) -> Result<Leftovers, String> {
    let mut out = Leftovers::default();
    for f in list(dir)? {
        if open.contains(&f.id) || held(&f, lines) {
            out.held.push(f);
        } else if mark(&f) == Mark::Other {
            out.other.push(f);
        } else {
            out.left.push(f);
        }
    }
    Ok(out)
}

/// A place file with copy `id`'s mark, as Studio's auto-recovery of that copy has it.
#[cfg(test)]
pub(crate) fn marked(id: &str) -> Vec<u8> {
    crate::rbxl::set_marker(PLACE, &crate::rbxl::Marker { id: id.into(), source_place: 5 }).unwrap()
}

/// A place file without a mark.
#[cfg(test)]
pub(crate) const PLACE: &[u8] = include_bytes!("../assets/test-template.rbxl");

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("gate-recovery-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[cfg(any(windows, target_os = "macos"))]
    fn names(dir: &Path) -> Vec<String> {
        let mut n: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        n.sort();
        n
    }

    #[test]
    fn only_an_exact_copy_stem_is_a_copys_recovery_file() {
        for (name, id) in [
            ("gate-gym_AutoRecovery_0.rbxl", "gym"),
            ("gate-gym-2_AutoRecovery_0.rbxl", "gym-2"),
            ("gate-test-14_AutoRecovery_12.rbxl", "test-14"),
            ("gate-a_AutoRecovery_3.rbxl", "a"),
        ] {
            assert_eq!(copy_of(name), Some(id), "{name}");
        }
        for name in [
            // a person's places
            "96587548194166_AutoRecovery_0.rbxl",
            "Gate-gym_AutoRecovery_0.rbxl",
            "gate-My House_AutoRecovery_0.rbxl",
            "gate-My_AutoRecovery_0.rbxl",
            "gate-_AutoRecovery_0.rbxl",
            "gate--x_AutoRecovery_0.rbxl",
            "gate-x-_AutoRecovery_0.rbxl",
            "gate_AutoRecovery_0.rbxl",
            "mygate-gym_AutoRecovery_0.rbxl",
            "gate-con_AutoRecovery_0.rbxl",
            // the recovery file of a recovery file
            "gate-gym_AutoRecovery_0_AutoRecovery_0.rbxl",
            // not a recovery file at all
            "gate-gym.rbxl",
            "gate-gym_AutoRecovery_.rbxl",
            "gate-gym_AutoRecovery_x.rbxl",
            "gate-gym_AutoRecovery_-1.rbxl",
            "gate-gym_AutoRecovery_0.rbxlx",
            "gate-gym_AutoRecovery_0.rbxl.lock",
            "gate-gym_AutoRecovery_0 (1).rbxl",
            "gate-gym_autorecovery_0.rbxl",
            "",
        ] {
            assert_eq!(copy_of(name), None, "{name}");
        }
        assert_eq!(copy_of(&format!("gate-{}_AutoRecovery_0.rbxl", "a".repeat(41))), None);
    }

    /// The real folder is reached only from the gate home of the user it belongs to.
    #[test]
    fn the_real_folder_is_never_reached_from_another_home() {
        let env = |pairs: &'static [(&'static str, &'static str)]| move |k: &str| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| OsString::from(v));
        let real = env(&[("LOCALAPPDATA", "C:/Users/Me/AppData/Local")]);
        let saves = |root: &str| Some(Path::new(root).join("Roblox").join("RobloxStudio").join("AutoSaves"));
        assert_eq!(autosaves_dir(false, Path::new("c:/users/me/.gate"), real), saves("C:/Users/Me/AppData/Local"));
        // a test's home (the temp folder is inside the real LOCALAPPDATA), a neighbour's name
        assert_eq!(autosaves_dir(false, Path::new("C:/Users/Me/AppData/Local/Temp/t/.gate"), real), None);
        assert_eq!(autosaves_dir(false, Path::new("C:/Users/M/.gate"), real), None);
        assert_eq!(autosaves_dir(false, Path::new("C:/Users/Me/.gate"), env(&[])), None);
        // a Mac's follows the home itself
        assert_eq!(autosaves_dir(true, Path::new("/tmp/t/.gate"), real), saves("/tmp/t/Library/Application Support"));
        // the test seam wins; empty is unset
        assert_eq!(autosaves_dir(false, Path::new("C:/x/.gate"), env(&[(AUTOSAVES_ENV, "C:/y")])), Some("C:/y".into()));
        assert_eq!(autosaves_dir(false, Path::new("C:/x/.gate"), env(&[(AUTOSAVES_ENV, "")])), None);
    }

    #[test]
    fn a_running_studio_holds_its_copys_recovery_files_by_exact_name() {
        let dir = scratch("held");
        let f = |id: &str| {
            let name = format!("gate-{id}_AutoRecovery_0.rbxl");
            Found { id: id.into(), file: dir.join(&name), name }
        };
        // any folder: another gate home's copy of the same id
        let lines = vec![r#""c:\s\robloxstudiobeta.exe" "d:\other\.gate\copies\gym-2\gate-gym-2.rbxl""#.to_string()];
        assert!(held(&f("gym-2"), &lines));
        assert!(!held(&f("gym"), &lines) && !held(&f("2"), &lines));
        // the recovery file itself open: named, or through File > Open (its lock)
        assert!(held(&f("gym"), &[r"studio.exe c:\autosaves\gate-gym_autorecovery_0.rbxl".to_string()]));
        std::fs::write(lock_file(&f("gym").file), b"").unwrap();
        assert!(held(&f("gym"), &[]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn clear_preserves_old_autosaves_until_the_next_prune() {
        let root = scratch("clear-old");
        let (dir, home) = (root.join("AutoSaves"), root.join(".gate"));
        std::fs::create_dir_all(&dir).unwrap();
        let id = format!("old{}", std::process::id());
        let bytes = marked(&id);
        let name = |n| format!("gate-{id}_AutoRecovery_{n}.rbxl");
        for days in [15, 2] {
            let path = dir.join(name(days));
            std::fs::write(&path, &bytes).unwrap();
            let time = std::time::UNIX_EPOCH + Duration::from_secs(NOW - days * 86400);
            std::fs::File::options().write(true).open(path).unwrap().set_modified(time).unwrap();
        }
        let moved = clear(&dir, &home, &id, None, None, NOW);
        assert_eq!(moved.pruned, 0, "{moved:?}");
        let to = moved.to.unwrap();
        for days in [15, 2] {
            assert_eq!(std::fs::read(to.join(name(days))).unwrap(), bytes);
        }
        assert_eq!(prune_to(&home, None, NOW, 0, Some(&to)), 0, "even under size pressure");
        assert_eq!(prune(&home, None, NOW), 1);
        assert!(!to.join(name(15)).exists() && to.join(name(2)).exists());
        let _ = std::fs::remove_dir_all(root);
    }

    /// Off Windows and the Mac gate can't list Studios, so nothing moves there.
    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn clear_moves_exactly_the_copys_files() {
        let root = scratch("clear");
        let (dir, home) = (root.join("AutoSaves"), root.join(".gate"));
        std::fs::create_dir_all(&dir).unwrap();
        // ids of this run alone: the real process list is asked
        let id = format!("rec{}", std::process::id());
        let file = |id: &str, n: u32| format!("gate-{id}_AutoRecovery_{n}.rbxl");
        let put = |name: &str, bytes: &[u8]| std::fs::write(dir.join(name), bytes).unwrap();
        let clear = |doubt: Option<&str>| clear(&dir, &home, &id, doubt.map(String::from), None, NOW);
        let cut_off = b"<roblox!cut off by the kill";
        put(&file(&id, 0), &marked(&id));
        put(&file(&id, 1), cut_off);
        let others = [file(&format!("{id}-2"), 0), format!("gate-{id}_AutoRecovery_0_AutoRecovery_0.rbxl"), "96587548194166_AutoRecovery_0.rbxl".into(), file(&format!("{id}x"), 0)];
        for o in &others {
            put(o, &marked(&id));
        }
        std::fs::create_dir(dir.join(file(&id, 7))).unwrap();

        // any doubt about the copy's Studio: nothing moves, and it says why
        let c = clear(Some("its lock is odd"));
        assert!(c.moved.is_empty() && c.said().unwrap().contains("its lock is odd") && !home.exists(), "{c:?}");

        let c = clear(None);
        assert_eq!((c.moved.clone(), c.kept.clone()), (vec![file(&id, 0), file(&id, 1)], None));
        let to = c.to.clone().unwrap();
        assert_eq!(to.parent().unwrap(), home.join(RECOVERY_DIR));
        assert!(c.said().unwrap().contains(&to.display().to_string()));
        assert_eq!(std::fs::read(to.join(file(&id, 0))).unwrap(), marked(&id));
        assert_eq!(std::fs::read(to.join(file(&id, 1))).unwrap(), cut_off);
        let note: serde_json::Value = serde_json::from_slice(&std::fs::read(to.join(MOVED_NOTE)).unwrap()).unwrap();
        assert_eq!((note["auto"].as_bool(), note["moved"].as_array().unwrap().len()), (Some(true), 2), "{note}");
        let mut want = others.to_vec();
        want.push(file(&id, 7)); // a folder is never a recovery file
        want.sort();
        assert_eq!(names(&dir), want);
        assert_eq!(clear(None), Cleared::default());
        assert_eq!(clear(Some("its lock is odd")), Cleared::default(), "no files, nothing to say");

        // a place of that name without the copy's mark is a person's; another copy's isn't this one's
        put(&file(&id, 2), PLACE);
        put(&file(&id, 3), &marked("another"));
        put(&file(&id, 4), &marked(&id));
        let c = clear(None);
        assert_eq!(c.moved, [file(&id, 4)]);
        let kept = c.kept.unwrap();
        assert!(kept.contains(&file(&id, 2)) && kept.contains(&file(&id, 3)) && !kept.contains(&file(&id, 4)) && kept.contains("mark"), "{kept}");
        assert!(dir.join(file(&id, 2)).exists() && dir.join(file(&id, 3)).exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_studio_whose_command_line_cant_be_read_counts_as_doubt() {
        type Lines = Result<Vec<(u32, String)>, String>;
        let lines = |l: &'static [(u32, &'static str)]| move || -> Lines { Ok(l.iter().map(|(p, s)| (*p, s.to_string())).collect()) };
        let alive = |_: u32| false;
        assert_eq!(read_all(&lines(&[(1, "A.exe X.rbxl")]), &|| Ok(vec![1]), &alive).unwrap(), ["a.exe x.rbxl"]);
        assert_eq!(read_all(&lines(&[]), &|| Ok(vec![]), &alive).unwrap(), Vec::<String>::new());
        // left out of the list, or in it without a line
        assert!(read_all(&lines(&[(1, "a")]), &|| Ok(vec![1, 2]), &alive).unwrap_err().contains("pid 2"));
        assert!(read_all(&lines(&[(1, "a"), (2, " ")]), &|| Ok(vec![1, 2]), &alive).unwrap_err().contains("pid 2"));
        // one that has ended has nothing open
        assert_eq!(read_all(&lines(&[(1, "a")]), &|| Ok(vec![1, 2]), &|p| p == 2).unwrap(), ["a"]);
        // one that started after the first look is read at the next
        let looks = std::cell::Cell::new(0);
        let list = || -> Lines {
            looks.set(looks.get() + 1);
            Ok(if looks.get() > 1 { vec![(1, "a".to_string())] } else { vec![] })
        };
        assert_eq!(read_all(&list, &|| Ok(vec![1]), &alive).unwrap(), ["a"]);
        // no process list
        assert!(read_all(&|| Err("no list".into()), &|| Ok(vec![]), &alive).is_err());
        assert!(read_all(&lines(&[]), &|| Err("no list".into()), &alive).is_err());
    }

    #[test]
    fn only_a_time_gate_wrote_names_a_moved_folder() {
        assert_eq!(moved_at("20261212T101500Z"), Some(NOW));
        assert_eq!(moved_at("20261212T101500Z-2"), Some(NOW));
        for name in [
            "",
            "keep",
            "20261212",
            "20261212T101500",
            "20261312T101500Z",
            "20260230T101500Z",
            "20261212T101500Z-",
            "20261212T101500Z-x",
            "20261212T101500Z old",
            "2026121\u{e9}101500Z",
        ] {
            assert_eq!(moved_at(name), None, "{name}");
        }
    }

    /// Old files go from gate's own folders only, by name, mark and age; the size limit counts
    /// only those gate moved by itself, oldest first and never in their first day.
    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn prune_deletes_only_gates_old_moved_files() {
        const DAY: u64 = 24 * 3600;
        let home = scratch("prune");
        let root = home.join(RECOVERY_DIR);
        let id = format!("pr{}", std::process::id());
        let file = |n: u32| format!("gate-{id}_AutoRecovery_{n}.rbxl");
        let bytes = marked(&id);
        let set_age = |path: PathBuf, age: u64| {
            let time = std::time::UNIX_EPOCH + Duration::from_secs(NOW - age);
            std::fs::File::options().write(true).open(path).unwrap().set_modified(time).unwrap();
        };
        let folder = |age: u64, auto: Option<bool>| {
            let d = root.join(crate::auth::iso(NOW - age).replace(['-', ':'], ""));
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join(file(0)), &bytes).unwrap();
            set_age(d.join(file(0)), age);
            if let Some(a) = auto {
                std::fs::write(d.join(MOVED_NOTE), serde_json::json!({"auto": a}).to_string()).unwrap();
            }
            d
        };
        assert_eq!(prune_to(&home, None, NOW, u64::MAX, None), 0, "no folder yet");

        // by age, whoever moved them
        let (by_gate, by_doctor, no_note) = (folder(15 * DAY, Some(true)), folder(16 * DAY, Some(false)), folder(17 * DAY, None));
        let young = folder(13 * DAY, Some(true));
        // A recent folder can contain an expired file and an old folder a recent one.
        std::fs::write(young.join(file(1)), &bytes).unwrap();
        set_age(young.join(file(1)), 15 * DAY);
        std::fs::write(by_gate.join(file(1)), &bytes).unwrap();
        set_age(by_gate.join(file(1)), DAY);
        // what isn't gate's to delete stays, and so does its folder
        let mixed = folder(18 * DAY, Some(true));
        std::fs::write(mixed.join(file(1)), b"<roblox!cut off").unwrap();
        std::fs::write(mixed.join(file(2)), PLACE).unwrap();
        std::fs::write(mixed.join(file(3)), &bytes).unwrap();
        std::fs::write(lock_file(&mixed.join(file(3))), b"").unwrap(); // open in a Studio
        std::fs::write(mixed.join("mine.rbxl"), &bytes).unwrap();
        for n in 1..=3 {
            set_age(mixed.join(file(n)), 18 * DAY);
        }
        // a folder gate didn't name
        let persons = root.join("keep");
        std::fs::create_dir_all(&persons).unwrap();
        std::fs::write(persons.join(file(0)), &bytes).unwrap();
        assert_eq!(prune_to(&home, None, NOW, u64::MAX, None), 5);
        assert!(!by_gate.join(file(0)).exists() && !by_doctor.exists() && !no_note.exists());
        assert!(by_gate.join(file(1)).exists() && !young.join(file(1)).exists());
        std::fs::remove_dir_all(&by_gate).unwrap();
        assert!(young.join(file(0)).exists() && persons.join(file(0)).exists());
        let mut left = vec![file(1), file(2), file(3), format!("{}.lock", file(3)), "mine.rbxl".into(), MOVED_NOTE.to_string()];
        left.sort();
        assert_eq!(names(&mixed), left);
        assert_eq!(prune_to(&home, None, NOW, u64::MAX, None), 0);
        std::fs::remove_dir_all(&mixed).unwrap();

        // by size: room for two and a half
        let (fresh, newer, older) = (folder(DAY / 2, Some(true)), folder(2 * DAY, Some(true)), folder(3 * DAY, Some(true)));
        let (asked, unsaid) = (folder(4 * DAY, Some(false)), folder(5 * DAY, None));
        // Reverse folder order and put the oldest file beside the newest.
        set_age(older.join(file(0)), DAY + 1);
        std::fs::write(fresh.join(file(1)), &bytes).unwrap();
        set_age(fresh.join(file(1)), 14 * DAY);
        let size = bytes.len() as u64;
        assert_eq!(prune_to(&home, None, NOW, size * 4, None), 1);
        assert!(fresh.join(file(0)).exists() && !fresh.join(file(1)).exists());
        assert_eq!(prune_to(&home, None, NOW, size * 5 / 2, None), 2);
        assert!(fresh.exists() && !newer.exists() && older.exists() && !young.exists());
        assert_eq!(prune_to(&home, None, NOW, 0, None), 1);
        assert!(fresh.exists() && !older.exists() && asked.exists() && unsaid.exists());
        let _ = std::fs::remove_dir_all(&home);
    }

    /// 2026-12-12T10:15:00Z.
    const NOW: u64 = 1_797_070_500;
}

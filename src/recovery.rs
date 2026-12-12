//! Studio's auto-recovery files of gate's copies.
//!
//! After about 15 minutes Studio writes `<place file's stem>_AutoRecovery_<n>.rbxl` into one
//! folder per account (`%LOCALAPPDATA%\Roblox\RobloxStudio\AutoSaves`, on a Mac
//! `~/Library/Application Support/Roblox/RobloxStudio/AutoSaves`). gate ends Studios by killing
//! them, so a copy's stay there, and the person's own Studio may offer to recover them. A copy is
//! thrown away when its work is done, so gate deletes them: when the copy's Studio has ended
//! (`Studios::stop`) and when the copy is removed (`Copies::remove`). Files left from before, or
//! by a serve that died, are `gate doctor`'s (it moves them, so that can be undone).
//!
//! The folder also holds the person's own recovery files, and those of copies of other gate homes.
//! So a file is a copy's only when:
//! - its name is exactly a copy file's ([`copy_of`]);
//! - it isn't a readable place without that copy's mark ([`Mark::Other`]: a person's own place
//!   that happens to be called `gate-house.rbxl`);
//! - no running Studio, whoever started it, has the copy or the file itself open ([`held`]).
//!
//! The folder is always given: [`autosaves_dir`] is asked only by `Copies::open` and `gate doctor`.

use crate::copies::{check_id, lock_file, studio_name};
use crate::runner;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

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
/// Studio's, and those of `exe` and `GATE_STUDIO_EXE` (stand-ins).
pub fn studio_lines(exe: Option<&str>) -> Result<Vec<String>, String> {
    let env = std::env::var_os(crate::studios::STUDIO_EXE_ENV).and_then(|v| PathBuf::from(v).file_name().map(|n| n.to_string_lossy().into_owned()));
    let mut names = vec![runner::STUDIO_PROCESS.to_string()];
    names.extend(env);
    names.extend(exe.map(String::from));
    names.sort();
    names.dedup();
    let mut out = vec![];
    for n in &names {
        out.extend(runner::list_processes_named(n)?.into_iter().map(|(_, line)| line.to_lowercase()));
    }
    Ok(out)
}

/// Whether a Studio with one of these command lines ([`studio_lines`]) has the copy of `f` open
/// (by its file's name, in any folder: another gate home may have a copy of that id), or a
/// Studio has `f` itself open (its name, or the lock beside it).
pub fn held(f: &Found, lines: &[String]) -> bool {
    let (copy, own) = (studio_name(&f.id).to_lowercase(), f.name.to_lowercase());
    lines.iter().any(|l| l.contains(&copy) || l.contains(&own)) || lock_file(&f.file).exists()
}

/// Deletes the auto-recovery files of copy `id`, whose place file is (or was) `place`, from `dir`,
/// once its Studio has ended. Returns the names deleted. Err: something stays, and why; callers
/// never fail for it.
pub fn clear(dir: &Path, id: &str, place: &Path, exe: Option<&str>) -> Result<Vec<String>, String> {
    let mine: Vec<Found> = list(dir)?.into_iter().filter(|f| f.id == id).collect();
    if mine.is_empty() {
        return Ok(vec![]);
    }
    if lock_file(place).exists() {
        return Err(format!("{} is still there, so a Studio may have the copy open", lock_file(place).display()));
    }
    let lines = studio_lines(exe).map_err(|e| format!("can't tell which Studios run ({e})"))?;
    let (mut done, mut kept) = (vec![], vec![]);
    for f in mine {
        if held(&f, &lines) {
            kept.push(format!("{} (a running Studio has it or a copy of that name open)", f.name));
        } else if mark(&f) == Mark::Other {
            kept.push(format!("{} (it doesn't carry this copy's mark)", f.name));
        } else {
            match std::fs::remove_file(&f.file) {
                Ok(()) => done.push(f.name),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => kept.push(format!("{} ({e})", f.name)),
            }
        }
    }
    if kept.is_empty() { Ok(done) } else { Err(kept.join(", ")) }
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

    /// Off Windows and the Mac gate can't list Studios, so nothing is deleted there.
    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn clear_deletes_exactly_the_copys_files() {
        let dir = scratch("clear");
        // ids of this run alone: the real process list is asked
        let id = format!("rec{}", std::process::id());
        let file = |id: &str, n: u32| format!("gate-{id}_AutoRecovery_{n}.rbxl");
        let put = |name: &str, bytes: &[u8]| std::fs::write(dir.join(name), bytes).unwrap();
        put(&file(&id, 0), &marked(&id));
        put(&file(&id, 1), b"<roblox!cut off by the kill");
        let others = [file(&format!("{id}-2"), 0), format!("gate-{id}_AutoRecovery_0_AutoRecovery_0.rbxl"), "96587548194166_AutoRecovery_0.rbxl".into(), file(&format!("{id}x"), 0)];
        for o in &others {
            put(o, &marked(&id));
        }
        std::fs::create_dir(dir.join(file(&id, 7))).unwrap();
        let place = dir.join("copies").join(studio_name(&id));
        assert_eq!(clear(&dir, &id, &place, None).unwrap(), [file(&id, 0), file(&id, 1)]);
        let mut want = others.to_vec();
        want.push(file(&id, 7)); // a folder is never a recovery file
        want.sort();
        assert_eq!(names(&dir), want);
        assert_eq!(clear(&dir, &id, &place, None).unwrap(), Vec::<String>::new());
        assert_eq!(clear(&dir.join("none"), &id, &place, None).unwrap(), Vec::<String>::new());

        // a place of that name without the copy's mark is a person's; another copy's isn't this one's
        put(&file(&id, 2), PLACE);
        put(&file(&id, 3), &marked("another"));
        put(&file(&id, 4), &marked(&id));
        let e = clear(&dir, &id, &place, None).unwrap_err();
        assert!(e.contains(&file(&id, 2)) && e.contains(&file(&id, 3)) && !e.contains(&file(&id, 4)) && e.contains("mark"), "{e}");
        assert!(dir.join(file(&id, 2)).exists() && dir.join(file(&id, 3)).exists() && !dir.join(file(&id, 4)).exists());

        // while the copy's lock is there a Studio may have it open: nothing goes
        put(&file(&id, 5), &marked(&id));
        std::fs::create_dir_all(place.parent().unwrap()).unwrap();
        std::fs::write(lock_file(&place), b"").unwrap();
        assert!(clear(&dir, &id, &place, None).unwrap_err().contains(".lock"));
        assert!(dir.join(file(&id, 5)).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

//! gate's own Studio folder on Windows: `~/.gate/studio-win/<version>/`, the folder copy Studios
//! and `gate test` Studios start from (design `docs/design/place-copies.md`, "Sound").
//!
//! Why: Windows keeps a program's audio mute per exe path and gives it to the next Studio
//! started from that path (spike "Sound"). gate mutes its hidden Studios (`mute`), so they must
//! not run from Studio's normal path, or the person's own Studio would start muted too. A Studio
//! started through a hard link in another folder gets that folder's path (measured), so gate
//! builds a folder of its own per Studio version, a real tree with no reparse point in it:
//!
//! - a real directory for every subfolder of Studio's version folder, however deep;
//! - a hard link for every file (a copy only when the folder is on another drive, where hard
//!   links can't go), with the exe's name unchanged (`RobloxStudioBeta.exe`), so the orphan sweep
//!   and `copies::studio_has_file`, which go by that name, still find them.
//!
//! No junctions (2026-12-13): Studio started from a folder whose `content` was a junction logged
//! `Asset folder path C:/Users/.../.gate/studio-win/.../content doesn't exist` and never loaded
//! its plugin, though PowerShell followed the junction fine; Windows' redirection guard most
//! likely ignores junctions a non-admin user made. A reparse point inside Studio's own version
//! folder is never followed: the folder is refused, and no muted Studio starts.
//!
//! The folder is made under `.new-<version>-<pid>`, then renamed into place. Beside it gate
//! writes [`NOTES`] (source, counts) and [`MADE`] (every folder and file it made, one per line).
//! A start checks only the notes and a few paths ([`still_good`]), never the 20,000 files: among
//! them how many entries Studio's folder and each of its top-level folders hold, so a folder made
//! while Roblox was still extracting is made again. Nor is one made from a Studio folder changed in
//! the last minute ([`QUIET`]): a muted start is refused until then.
//! Clean-up ([`remove`]) walks gate's folder without following anything: a file or folder
//! [`MADE`] names is removed (a hard link's removal leaves Studio's file), a reparse point is
//! removed as the link itself (folders made by an older gate held junctions), and anything else
//! stays and stops the clean-up of the folders above it. Old version folders go ([`prune`]) only
//! when no Studio runs from them; a Studio whose program can't be read counts as running from
//! every folder. A `.new-` folder whose maker died half way (no notes yet) is gate's whole: it
//! goes the same walk, every file and folder in it removed, links as links ([`remove_leftover`]).
//!
//! A folder that is out of date or broken while a Studio still runs from it is left alone, and the
//! next one is made beside it (`<version>.2`, ...), so a new start never waits for the old Studio
//! and never goes to Studio's normal folder. [`check`] compares a folder with Studio's own, file by
//! file (after a boot that failed, never at a start), and [`renew`] puts a broken one out of use.
//!
//! Nothing here writes into Studio's own folder: hard links share the file's data, and gate only
//! makes and removes links.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

/// One make or prune at a time in this process: two starts at once must not build the same
/// `.new-` folder, nor a prune take one being built.
static BUSY: Mutex<()> = Mutex::new(());

/// The notes file in each of gate's Studio folders.
pub const NOTES: &str = "gate-studio.json";

/// The list of what gate made in a folder: `d <path>` per folder, `f <path>` per file, paths
/// relative to the folder with `\\` between parts.
pub const MADE: &str = "gate-studio-made.txt";

/// The layout [`Notes::layout`] names: a real tree of folders and hard links. Folders without it
/// (top-level links and junctions, before 2026-12-13) are out of date.
const LAYOUT: u32 = 2;

/// Where gate keeps its own Studio folders in a gate home.
pub fn root(home: &Path) -> PathBuf {
    home.join("studio-win")
}

/// What gate made in one version folder.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Notes {
    /// Studio's own version folder the links point at.
    pub source: PathBuf,
    /// The folder's name (`version-...`).
    pub version: String,
    /// The exe's file name.
    pub exe: String,
    /// 2: a real tree ([`MADE`] lists it). Missing (0) in folders an older gate made.
    #[serde(default)]
    pub layout: u32,
    /// How many files and folders gate made (what [`MADE`] lists).
    #[serde(default)]
    pub file_count: u64,
    #[serde(default)]
    pub dir_count: u64,
    /// Top-level subfolders (a start checks each is a real folder).
    #[serde(default)]
    pub top_dirs: Vec<String>,
    /// How many entries Studio's folder held when gate made this one: `""` the top level, each
    /// top-level subfolder by name its direct entries. A start counts them again (a few dozen
    /// `read_dir` calls); more there now means gate's folder was made while Roblox was still
    /// putting files in, so it is made again. Missing in folders made before 1.9.0's fix: no
    /// count is checked for those.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_counts: Option<BTreeMap<String, u64>>,
    /// Older layout only: top-level files gate linked.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    /// Older layout only: subfolders gate made junctions for.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub junctions: Vec<String>,
    /// The files are copies, not hard links (the folder is on another drive).
    #[serde(default)]
    pub copied: bool,
    pub made: String,
    pub gate: String,
    /// Why this folder is out of use ([`renew`]): no start takes it, and [`prune`] removes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub broken: Option<String>,
}

/// A Studio folder ready to start from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ready {
    /// The exe in gate's folder.
    pub exe: PathBuf,
    /// gate's folder for this version.
    pub dir: PathBuf,
    /// Made just now (not found ready).
    pub made: bool,
    /// The files are copies (another drive).
    pub copied: bool,
}

/// What [`prune`] did with one folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Pruned {
    pub dir: PathBuf,
    pub removed: bool,
    /// Why it stays (a Studio runs from it, something gate didn't make is in it, ...).
    pub kept: Option<String>,
}

fn notes_of(dir: &Path) -> Option<Notes> {
    serde_json::from_slice(&std::fs::read(dir.join(NOTES)).ok()?).ok()
}

/// Paths compared as Windows does: separators, case, the `\\?\` prefix.
fn norm(p: &Path) -> String {
    let s = p.to_string_lossy().replace('/', "\\").to_lowercase();
    let s = s.strip_prefix(r"\\?\").unwrap_or(&s).to_string();
    s.trim_end_matches('\\').to_string()
}

/// Whether `path` is `dir` or inside it (lexically, as [`norm`] compares).
pub fn inside(path: &Path, dir: &Path) -> bool {
    let (p, d) = (norm(path), norm(dir));
    p == d || p.starts_with(&format!("{d}\\"))
}

/// Whether `dir` (with notes) still stands for `source`, from the notes and a few paths only (a
/// start must not walk 20,000 files): the tree layout and the same source and exe; the exe a
/// plain file the size of Studio's; [`MADE`] there; every top-level entry free of reparse points
/// (an older folder's junctions), and every top-level folder the notes name a real folder
/// (`content` among them, what Studio looks for first); and Studio's folder holding no more
/// entries at the top and directly in each top-level folder than when gate made its own
/// ([`Notes::source_counts`]: a folder made while Roblox was still extracting is made again).
fn still_good(dir: &Path, n: &Notes, source: &Path, exe_name: &str) -> bool {
    let plain = |p: &Path, want: Kind| std::fs::symlink_metadata(p).is_ok_and(|m| kind(&m) == want);
    let same_size = |a: &Path, b: &Path| match (std::fs::metadata(a), std::fs::metadata(b)) {
        (Ok(a), Ok(b)) => a.len() == b.len(),
        _ => false,
    };
    n.broken.is_none()
        && n.layout == LAYOUT
        && norm(&n.source) == norm(source)
        && n.exe.eq_ignore_ascii_case(exe_name)
        && plain(&dir.join(&n.exe), Kind::File)
        && same_size(&dir.join(&n.exe), &source.join(exe_name))
        && dir.join(MADE).is_file()
        && n.top_dirs.iter().all(|d| plain(&dir.join(d), Kind::Dir))
        && std::fs::read_dir(dir).is_ok_and(|es| {
            es.flatten().all(|e| std::fs::symlink_metadata(e.path()).is_ok_and(|m| matches!(kind(&m), Kind::File | Kind::Dir)))
        })
        && n.source_counts.as_ref().is_none_or(|counts| counts.iter().all(|(sub, had)| entries_in(source, sub).is_some_and(|now| now <= *had)))
}

/// How many entries `source` (`sub` empty) or its top-level folder `sub` holds, as [`fill`]
/// counts them; None when it can't be read.
fn entries_in(source: &Path, sub: &str) -> Option<u64> {
    let dir = if sub.is_empty() { source.to_path_buf() } else { source.join(sub) };
    let es = std::fs::read_dir(dir).ok()?;
    Some(es.flatten().filter(|e| !(sub.is_empty() && skipped(&e.file_name().to_string_lossy()))).count() as u64)
}

/// gate's own files, never taken from Studio's folder's top level.
fn skipped(name: &str) -> bool {
    name.eq_ignore_ascii_case(NOTES) || name.eq_ignore_ascii_case(MADE)
}

/// How long Studio's folder must have been left alone before gate makes its own from it: a
/// newer change means Roblox may still be putting files in (an install or update), so a muted
/// start is refused until then and a later one makes gate's.
pub const QUIET: Duration = Duration::from_secs(60);

/// How many folders of one version may stand side by side: more means old Studios keep them all.
const BESIDE: u32 = 5;

/// What names gate's folders for one Studio: Studio's own version folder, its name and the exe's.
fn parts(exe: &Path) -> Result<(&Path, String, String), String> {
    let source = exe.parent().ok_or_else(|| format!("{} has no folder", exe.display()))?;
    let version = source.file_name().map(|n| n.to_string_lossy().into_owned()).ok_or_else(|| format!("{} has no folder name", source.display()))?;
    let exe_name = exe.file_name().map(|n| n.to_string_lossy().into_owned()).ok_or_else(|| format!("{} has no file name", exe.display()))?;
    Ok((source, version, exe_name))
}

/// Where gate's folders for `version` may stand: `<version>`, `<version>.2`, ...
fn places(root: &Path, version: &str) -> Vec<PathBuf> {
    (1..=BESIDE).map(|n| root.join(if n == 1 { version.to_string() } else { format!("{version}.{n}") })).collect()
}

/// The first of `dirs` a start may use now. Only reads ([`still_good`]).
fn ready_in(dirs: &[PathBuf], source: &Path, exe_name: &str) -> Option<Ready> {
    dirs.iter().find_map(|dir| {
        let n = notes_of(dir).filter(|n| still_good(dir, n, source, exe_name))?;
        Some(Ready { exe: dir.join(&n.exe), dir: dir.clone(), made: false, copied: n.copied })
    })
}

/// gate's folder for the Studio at `exe` (`...\<version>\RobloxStudioBeta.exe`): found ready, or
/// made now under `root` (beside one that is out of date but can't go yet). The exe keeps its name.
/// Err says what failed; whatever was half made is taken away again. `quiet` ([`QUIET`] in serve,
/// zero in tests): a folder or file in Studio's folder changed more recently than that refuses the
/// make (Roblox may still be extracting).
pub fn prepare(exe: &Path, root: &Path, quiet: Duration) -> Result<Ready, String> {
    let _busy = BUSY.lock().unwrap_or_else(|e| e.into_inner());
    if !cfg!(windows) {
        return Err("gate's own Studio folder is made only on Windows".into());
    }
    let (source, version, exe_name) = parts(exe)?;
    if inside(source, root) {
        return Err(format!("{} is already inside gate's own Studio folder {}", exe.display(), root.display()));
    }
    let dirs = places(root, &version);
    if let Some(r) = ready_in(&dirs, source, &exe_name) {
        return Ok(r);
    }
    // Changed lately: refused before anything is taken away or made (Studio's folder and its top
    // level), and again by `fill` at the first entry deeper down.
    let still = Quiet::new(quiet);
    still.check(source)?;
    for e in std::fs::read_dir(source).map_err(|e| format!("read {}: {e}", source.display()))?.flatten() {
        still.check(&e.path())?;
    }
    // What is there was made for another source, is half gone (Studio's folder was removed), has an
    // older layout (junctions), is out of use ([`renew`]), or isn't gate's: only what gate made is
    // taken away. Never while a Studio runs from it: Windows lets a running program's file be
    // deleted, so nothing else stops it. What has to stay stays, and the new folder goes beside it.
    let mut stays = vec![];
    let free = dirs.iter().find(|dir| {
        if !dir.exists() {
            return true;
        }
        let why = runs_from(dir, &crate::runner::image_paths_named(&exe_name)).or_else(|| remove(dir).err());
        stays.extend(why.iter().map(|w| format!("{} is out of date but stays: {w}", dir.display())));
        why.is_none()
    });
    let Some(dir) = free.cloned() else { return Err(stays.join("; ")) };
    std::fs::create_dir_all(root).map_err(|e| format!("create {}: {e}", root.display()))?;
    let tmp = root.join(format!(".new-{version}-{}", std::process::id()));
    if std::fs::symlink_metadata(&tmp).is_ok() {
        // this process's earlier try (no other build runs here: `BUSY`)
        remove_leftover(&tmp).map_err(|e| format!("{} is left from an earlier try and couldn't be cleared: {e}", tmp.display()))?;
    }
    std::fs::create_dir(&tmp).map_err(|e| format!("create {}: {e}", tmp.display()))?;
    let mut made = Made { quiet: still, ..Made::default() };
    let mut copied = false;
    let built = fill(&tmp, source, "", &mut made, &mut copied);
    let built = built.and_then(|()| {
        if made.files.contains(&exe_name.to_lowercase()) {
            Ok(())
        } else {
            Err(format!("{} has no {exe_name}", source.display()))
        }
    });
    let n = Notes {
        source: source.to_path_buf(),
        version: version.clone(),
        exe: exe_name.clone(),
        layout: LAYOUT,
        file_count: made.files.len() as u64,
        dir_count: made.dirs.len() as u64,
        top_dirs: made.top_dirs.clone(),
        source_counts: Some(made.counts.clone()),
        files: vec![],
        junctions: vec![],
        copied,
        made: crate::auth::iso(crate::auth::now()),
        gate: env!("CARGO_PKG_VERSION").into(),
        broken: None,
    };
    // The list first, then the notes: a folder with notes always has its list.
    let built = built.and_then(|()| std::fs::write(tmp.join(MADE), made.lines()).map_err(|e| format!("write {}: {e}", tmp.join(MADE).display())));
    let built = built.and_then(|()| {
        let bytes = serde_json::to_vec_pretty(&n).map_err(|e| e.to_string())?;
        std::fs::write(tmp.join(NOTES), bytes).map_err(|e| format!("write {}: {e}", tmp.join(NOTES).display()))
    });
    if let Err(e) = built {
        let left = remove_made(&tmp, &made).err().map(|l| format!(" (and {l})")).unwrap_or_default();
        return Err(format!("couldn't make gate's Studio folder from {}: {e}{left}", source.display()));
    }
    if let Err(e) = std::fs::rename(&tmp, &dir) {
        let _ = remove_made(&tmp, &made);
        // Another start made it meanwhile: use that one.
        if let Some(theirs) = ready_in(&dirs, source, &exe_name) {
            return Ok(theirs);
        }
        return Err(format!("couldn't move {} to {}: {e}", tmp.display(), dir.display()));
    }
    Ok(Ready { exe: dir.join(&exe_name), dir, made: true, copied })
}

/// gate's folder for the Studio at `exe` when it is ready now, else why not; never makes,
/// removes or waits (no `BUSY`: a make holds it for seconds), only reads the notes and
/// [`still_good`]'s few paths. For a start under serve's Studios lock: a make is
/// [`prepare`]'s, outside it.
pub fn ready(exe: &Path, root: &Path) -> Result<Ready, String> {
    let (source, version, exe_name) = parts(exe)?;
    let dirs = places(root, &version);
    ready_in(&dirs, source, &exe_name).ok_or_else(|| {
        if dirs.iter().any(|d| notes_of(d).is_some()) {
            format!("{} is out of date for {}", dirs[0].display(), source.display())
        } else {
            format!("{} isn't made yet", dirs[0].display())
        }
    })
}

/// Compares gate's folder `dir` with the Studio folder it was made from: every file there must be
/// here, the same size and age. Err names the first difference: a file that went missing, or
/// Studio's own folder changed since (an update still unpacking when gate linked it, a repair).
/// Walks the whole tree (20,000 files), so only after a boot that failed, and never under a lock.
pub fn check(dir: &Path) -> Result<(), String> {
    let n = notes_of(dir).ok_or_else(|| format!("{} has no readable {NOTES}", dir.display()))?;
    same_tree(&n.source, dir, true)
}

fn same_tree(source: &Path, dir: &Path, top: bool) -> Result<(), String> {
    let entries = std::fs::read_dir(source).map_err(|e| format!("Studio's own folder {} can't be read any more ({e})", source.display()))?;
    for e in entries {
        let e = e.map_err(|e| format!("read {}: {e}", source.display()))?;
        if top && [NOTES, MADE].iter().any(|n| e.file_name().eq_ignore_ascii_case(n)) {
            continue;
        }
        let (from, to) = (e.path(), dir.join(e.file_name()));
        let theirs = std::fs::symlink_metadata(&from).map_err(|e| format!("read {}: {e}", from.display()))?;
        let Ok(ours) = std::fs::symlink_metadata(&to) else { return Err(format!("{} is missing", to.display())) };
        if kind(&theirs) != kind(&ours) {
            return Err(format!("{} isn't what {} is", to.display(), from.display()));
        }
        if kind(&theirs) == Kind::Dir {
            same_tree(&from, &to, false)?;
        } else if theirs.len() != ours.len() || theirs.modified().ok() != ours.modified().ok() {
            return Err(format!("{} changed since gate linked it", from.display()));
        }
    }
    Ok(())
}

/// Puts gate's folder `dir` out of use, for `why`, and makes the one that replaces it
/// ([`prepare`]), beside it while a Studio runs from `dir`.
pub fn renew(exe: &Path, root: &Path, dir: &Path, why: &str, quiet: Duration) -> Result<Ready, String> {
    if let Some(mut n) = notes_of(dir).filter(|n| n.broken.is_none()) {
        n.broken = Some(why.to_string());
        let bytes = serde_json::to_vec_pretty(&n).map_err(|e| e.to_string())?;
        crate::copies::write_atomic(&dir.join(NOTES), &bytes).map_err(|e| format!("write {}: {e}", dir.join(NOTES).display()))?;
    }
    prepare(exe, root, quiet)
}

/// What gate made in one folder, by path relative to it (lower case, `\\` between parts).
#[derive(Debug, Default)]
struct Made {
    dirs: HashSet<String>,
    files: HashSet<String>,
    /// Top-level folders, as named.
    top_dirs: Vec<String>,
    /// Entries seen in Studio's folder: `""` the top level, each top-level folder by name.
    counts: BTreeMap<String, u64>,
    /// Refuses an entry changed lately.
    quiet: Quiet,
}

/// In the Err of a folder that isn't made only because Studio's own changed lately.
const SETTLING: &str = "Roblox may still be installing Studio";

/// Whether this Err of [`prepare`] goes away by itself within [`QUIET`].
pub fn settling(e: &str) -> bool {
    e.contains(SETTLING)
}

/// The quiet time ([`QUIET`]) a Studio folder must have had before gate makes its own.
#[derive(Debug, Default, Clone, Copy)]
struct Quiet(Duration);

impl Quiet {
    fn new(d: Duration) -> Quiet {
        Quiet(d)
    }

    /// Err when `path` (not followed) changed less than the quiet time ago.
    fn check(&self, path: &Path) -> Result<(), String> {
        if self.0.is_zero() {
            return Ok(());
        }
        let changed = std::fs::symlink_metadata(path).and_then(|m| m.modified()).map_err(|e| format!("read {}: {e}", path.display()))?;
        match SystemTime::now().duration_since(changed) {
            Ok(age) if age >= self.0 => Ok(()),
            // dated well after now (a clock that was wrong): no sign of an install
            Err(ahead) if ahead.duration() >= self.0 => Ok(()),
            age => Err(format!(
                "{} changed {} s ago ({SETTLING}); gate makes its own folder once Studio's has been left alone for {} s",
                path.display(),
                age.map(|a| a.as_secs()).unwrap_or(0),
                self.0.as_secs()
            )),
        }
    }
}

impl Made {
    fn lines(&self) -> String {
        let mut dirs: Vec<_> = self.dirs.iter().collect();
        let mut files: Vec<_> = self.files.iter().collect();
        dirs.sort();
        files.sort();
        dirs.iter().map(|d| format!("d {d}\n")).chain(files.iter().map(|f| format!("f {f}\n"))).collect()
    }

    /// What `dir`'s notes and list say gate made there; an older folder's notes name only
    /// top-level files (its junctions, like any reparse point, go as links).
    fn of(dir: &Path, n: &Notes) -> Result<Made, String> {
        let mut m = Made::default();
        m.files.extend(n.files.iter().map(|f| f.to_lowercase()));
        if n.layout >= LAYOUT {
            let list = std::fs::read_to_string(dir.join(MADE)).map_err(|e| format!("read {}: {e}", dir.join(MADE).display()))?;
            for l in list.lines() {
                match l.split_once(' ') {
                    Some(("d", p)) => drop(m.dirs.insert(p.to_lowercase())),
                    Some(("f", p)) => drop(m.files.insert(p.to_lowercase())),
                    _ => {}
                }
            }
        }
        Ok(m)
    }
}

fn join_rel(rel: &str, name: &str) -> String {
    if rel.is_empty() {
        name.to_string()
    } else {
        format!("{rel}\\{name}")
    }
}

/// Makes in `dir` a real folder for every folder of `source` and a hard link (or a copy, on
/// another drive) for every file, however deep, noting each in `made` as it goes (so a failure
/// half way can be taken back exactly). A reparse point anywhere in `source` refuses the whole
/// folder: gate never follows one, and its own folder must hold none.
fn fill(dir: &Path, source: &Path, rel: &str, made: &mut Made, copied: &mut bool) -> Result<(), String> {
    let entries = std::fs::read_dir(source).map_err(|e| format!("read {}: {e}", source.display()))?;
    let mut names: Vec<_> = entries.flatten().filter(|e| !(rel.is_empty() && skipped(&e.file_name().to_string_lossy()))).collect();
    names.sort_by_key(|e| e.file_name());
    // the top level and each top-level folder: what a start counts again (`still_good`)
    if !rel.contains('\\') {
        made.counts.insert(rel.to_string(), names.len() as u64);
    }
    for e in names {
        let name = e.file_name().to_string_lossy().into_owned();
        let from = e.path();
        let to = dir.join(&name);
        let r = join_rel(rel, &name);
        let meta = std::fs::symlink_metadata(&from).map_err(|e| format!("read {}: {e}", from.display()))?;
        made.quiet.check(&from)?;
        match kind(&meta) {
            Kind::Dir => {
                std::fs::create_dir(&to).map_err(|e| format!("create {}: {e}", to.display()))?;
                made.dirs.insert(r.to_lowercase());
                if rel.is_empty() {
                    made.top_dirs.push(name);
                }
                fill(&to, &from, &r, made, copied)?;
            }
            Kind::File => {
                match std::fs::hard_link(&from, &to) {
                    Ok(()) => {}
                    Err(e) if other_drive(&e) => {
                        std::fs::copy(&from, &to).map_err(|e| format!("copy {} to {}: {e}", from.display(), to.display()))?;
                        *copied = true;
                    }
                    Err(e) => return Err(format!("link {} to {}: {e}", to.display(), from.display())),
                }
                made.files.insert(r.to_lowercase());
            }
            Kind::Junction | Kind::Other => {
                return Err(format!(
                    "{} is a link (a reparse point); gate doesn't follow links in Studio's folder, and its own folder must hold none",
                    from.display()
                ))
            }
        }
    }
    Ok(())
}

/// `ERROR_NOT_SAME_DEVICE`: a hard link across drives.
fn other_drive(e: &std::io::Error) -> bool {
    e.raw_os_error() == Some(17)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    File,
    Dir,
    /// A directory junction (or another directory reparse point).
    Junction,
    /// A file symlink or anything else.
    Other,
}

fn kind(meta: &std::fs::Metadata) -> Kind {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const REPARSE: u32 = 0x400;
        const DIRECTORY: u32 = 0x10;
        let a = meta.file_attributes();
        match (a & REPARSE != 0, a & DIRECTORY != 0) {
            (true, true) => Kind::Junction,
            (true, false) => Kind::Other,
            (false, true) => Kind::Dir,
            (false, false) => Kind::File,
        }
    }
    #[cfg(not(windows))]
    {
        let t = meta.file_type();
        if t.is_symlink() {
            Kind::Other
        } else if t.is_dir() {
            Kind::Dir
        } else {
            Kind::File
        }
    }
}

/// Takes away gate's Studio folder `dir`: what its notes and [`MADE`] name, then the notes and
/// the folder. Never follows a reparse point (one found is removed as the link itself), never
/// changes a file's attributes (they belong to Studio's own file too). Err names what was left
/// and why.
pub fn remove(dir: &Path) -> Result<(), String> {
    match notes_of(dir) {
        Some(n) => remove_made(dir, &Made::of(dir, &n)?),
        None => {
            // A folder with no notes is gate's only when it is empty.
            std::fs::remove_dir(dir).map_err(|e| format!("{} has no {NOTES}, so gate leaves what is in it ({e})", dir.display()))
        }
    }
}

fn remove_made(dir: &Path, made: &Made) -> Result<(), String> {
    let mut left = vec![];
    clear(dir, "", made, &mut left);
    if !left.is_empty() {
        let more = if left.len() > 10 { format!(" and {} more", left.len() - 10) } else { String::new() };
        left.truncate(10);
        return Err(format!("{} keeps {}{more}", dir.display(), left.join("; ")));
    }
    let _ = std::fs::remove_file(dir.join(MADE));
    let _ = std::fs::remove_file(dir.join(NOTES));
    std::fs::remove_dir(dir).map_err(|e| format!("remove {}: {e}", dir.display()))
}

/// Removes what `made` names inside `path` (`rel` from gate's folder), deepest first, and notes
/// in `left` what stays. A folder gate didn't make is never entered.
fn clear(path: &Path, rel: &str, made: &Made, left: &mut Vec<String>) {
    let entries = match std::fs::read_dir(path) {
        Ok(e) => e,
        Err(e) => return left.push(format!("{} (unreadable: {e})", if rel.is_empty() { "." } else { rel })),
    };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let r = join_rel(rel, &name);
        let key = r.to_lowercase();
        let p = e.path();
        let Ok(meta) = std::fs::symlink_metadata(&p) else {
            left.push(format!("{r} (unreadable)"));
            continue;
        };
        let done = match kind(&meta) {
            // A reparse point is removed as the link itself, never followed: `remove_dir` on a
            // junction removes the junction, `remove_file` on a file link the link.
            Kind::Junction => std::fs::remove_dir(&p).map_err(|e| e.to_string()),
            Kind::Other => std::fs::remove_file(&p).map_err(|e| e.to_string()),
            Kind::File if rel.is_empty() && (name == NOTES || name == MADE) => Ok(()), // last of all
            Kind::File if made.files.contains(&key) => std::fs::remove_file(&p).map_err(|e| e.to_string()),
            Kind::File => Err("a file gate didn't make".into()),
            Kind::Dir if made.dirs.contains(&key) => {
                let before = left.len();
                clear(&p, &r, made, left);
                if left.len() == before {
                    std::fs::remove_dir(&p).map_err(|e| e.to_string())
                } else {
                    Ok(()) // what stays inside is already named
                }
            }
            Kind::Dir => Err("a folder gate didn't make".into()),
        };
        if let Err(why) = done {
            left.push(format!("{r}: {why}"));
        }
    }
}

/// Removes gate's Studio folders under `root` other than `keep` that no Studio runs from.
/// `running`: the program path of every Studio process running now; Err (one couldn't be read)
/// keeps every folder. Leftovers of a start that failed (`.new-*` of this process or a dead
/// one) go the same way.
pub fn prune(root: &Path, keep: &Path, running: impl FnOnce() -> Result<Vec<PathBuf>, String>) -> Vec<Pruned> {
    let _busy = BUSY.lock().unwrap_or_else(|e| e.into_inner());
    // Put out of use since the caller found it ([`renew`]): the one to keep is another now.
    if notes_of(keep).is_some_and(|n| n.broken.is_some()) {
        return vec![];
    }
    // Asked under `BUSY`: a Studio started from a folder made while this waited is seen.
    let running = &running();
    let Ok(entries) = std::fs::read_dir(root) else { return vec![] };
    let mut out = vec![];
    for e in entries.flatten() {
        let dir = e.path();
        if norm(&dir) == norm(keep) || !std::fs::symlink_metadata(&dir).is_ok_and(|m| kind(&m) == Kind::Dir) {
            continue;
        }
        let name = e.file_name().to_string_lossy().into_owned();
        let kept = match leftover_pid(&name) {
            // a `.new-` folder of a start that died half way (or this process's earlier try)
            Some(pid) => match leftover_maker_alive(&dir, pid) {
                Some(why) => Some(why),
                None => runs_from(&dir, running).or_else(|| remove_leftover(&dir).err()),
            },
            None => runs_from(&dir, running).or_else(|| remove(&dir).err()),
        };
        out.push(Pruned { removed: kept.is_none(), dir, kept });
    }
    out
}

/// The pid in a `.new-<version>-<pid>` folder's name (the version has `-` in it too).
fn leftover_pid(name: &str) -> Option<u32> {
    name.strip_prefix(".new-")?.rsplit_once('-')?.1.parse().ok()
}

/// Why the `.new-` folder `dir` of process `pid` may still be being filled, or None when its
/// maker is gone: this process (the caller holds `BUSY`, so no build of its own runs), a pid no
/// process has, one that exited, or one reused by a process that started after the folder was
/// made. Anything gate can't tell keeps the folder.
fn leftover_maker_alive(dir: &Path, pid: u32) -> Option<String> {
    if pid == std::process::id() {
        return None;
    }
    #[cfg(windows)]
    {
        use crate::runner::PidProbe;
        match crate::runner::probe_pid(pid) {
            PidProbe::Gone | PidProbe::Exited => None,
            PidProbe::Alive { started, .. } => {
                let made = std::fs::symlink_metadata(dir).and_then(|m| m.created()).ok();
                match made {
                    Some(made) if started > made => None, // the pid was reused
                    _ => Some(format!("process {pid}, which may still be making it, runs")),
                }
            }
            PidProbe::Unknown(why) => Some(format!("can't tell whether process {pid}, which made it, still runs ({why})")),
        }
    }
    #[cfg(not(windows))]
    {
        let _ = dir;
        Some(format!("can't tell whether process {pid}, which made it, still runs"))
    }
}

/// Takes away a `.new-` folder gate was filling: everything in it is gate's (folders it made,
/// hard links and copies of Studio's files), notes or not. Walks without following anything: a
/// reparse point is removed as the link itself, a file is unlinked (a hard link's removal leaves
/// Studio's file and its bytes), a folder emptied first. Attributes are never changed (a hard
/// link's are Studio's file's too), so a file that won't go stays and is named.
fn remove_leftover(dir: &Path) -> Result<(), String> {
    fn wipe(path: &Path, left: &mut Vec<String>) {
        let entries = match std::fs::read_dir(path) {
            Ok(e) => e,
            Err(e) => return left.push(format!("{} (unreadable: {e})", path.display())),
        };
        for e in entries.flatten() {
            let p = e.path();
            let done = match std::fs::symlink_metadata(&p) {
                Err(e) => Err(e.to_string()),
                Ok(m) => match kind(&m) {
                    Kind::Junction => std::fs::remove_dir(&p).map_err(|e| e.to_string()),
                    Kind::Other | Kind::File => std::fs::remove_file(&p).map_err(|e| e.to_string()),
                    Kind::Dir => {
                        let before = left.len();
                        wipe(&p, left);
                        if left.len() == before {
                            std::fs::remove_dir(&p).map_err(|e| e.to_string())
                        } else {
                            Ok(())
                        }
                    }
                },
            };
            if let Err(why) = done {
                left.push(format!("{}: {why}", p.display()));
            }
        }
    }
    match std::fs::symlink_metadata(dir) {
        Ok(m) if kind(&m) == Kind::Dir => {}
        Ok(m) if kind(&m) == Kind::Junction => return std::fs::remove_dir(dir).map_err(|e| format!("remove {}: {e}", dir.display())),
        Ok(_) => return std::fs::remove_file(dir).map_err(|e| format!("remove {}: {e}", dir.display())),
        Err(e) => return Err(format!("read {}: {e}", dir.display())),
    }
    let mut left = vec![];
    wipe(dir, &mut left);
    if !left.is_empty() {
        let more = if left.len() > 10 { format!(" and {} more", left.len() - 10) } else { String::new() };
        left.truncate(10);
        return Err(format!("{} keeps {}{more}", dir.display(), left.join("; ")));
    }
    std::fs::remove_dir(dir).map_err(|e| format!("remove {}: {e}", dir.display()))
}

/// Why `dir` must stay because a Studio may run from it, or None. `running`: the program paths
/// of the running Studios (Windows names them with every junction and short name resolved), so
/// `dir` is compared both as written and resolved, the same for each program. A folder that
/// can't be resolved, or a list that couldn't be read, keeps the folder.
fn runs_from(dir: &Path, running: &Result<Vec<PathBuf>, String>) -> Option<String> {
    let images = match running {
        Err(why) => return Some(format!("can't tell which Studios run from it ({why})")),
        Ok(i) => i,
    };
    let real = match std::fs::canonicalize(dir) {
        Ok(r) => r,
        Err(e) => return Some(format!("can't resolve where it is ({e}), so can't tell whether a Studio runs from it")),
    };
    images
        .iter()
        .find(|i| {
            let resolved = std::fs::canonicalize(i).ok();
            [Some(i.to_path_buf()), resolved].iter().flatten().any(|i| inside(i, dir) || inside(i, &real))
        })
        .map(|i| format!("a Studio runs from it ({})", i.display()))
}

/// Whether `root` holds any folder besides `keep` (something [`prune`] would look at).
pub fn others(root: &Path, keep: &Path) -> bool {
    std::fs::read_dir(root).is_ok_and(|d| d.flatten().any(|e| norm(&e.path()) != norm(keep) && e.path().is_dir()))
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicU32, Ordering};

    static N: AtomicU32 = AtomicU32::new(0);

    /// Tests make Studio's stand-in folder just before: no quiet time.
    fn prepare(exe: &Path, root: &Path) -> Result<Ready, String> {
        super::prepare(exe, root, Duration::ZERO)
    }

    /// Every reparse point under `dir`, not following any.
    fn reparse_points(dir: &Path) -> Vec<PathBuf> {
        let mut out = vec![];
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let m = std::fs::symlink_metadata(e.path()).unwrap();
            match kind(&m) {
                Kind::Dir => out.extend(reparse_points(&e.path())),
                Kind::File => {}
                _ => out.push(e.path()),
            }
        }
        out
    }

    /// A directory junction at `link` pointing at the folder `target` (`FSCTL_SET_REPARSE_POINT`
    /// with a mount-point buffer; no privilege needed, unlike a directory symlink).
    fn make_junction(link: &Path, target: &Path) -> Result<(), String> {
        use std::os::windows::ffi::OsStrExt;
        use windows::core::PCWSTR;
        use windows::Win32::Foundation::{CloseHandle, GENERIC_WRITE};
        use windows::Win32::Storage::FileSystem::{
            CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_NONE, OPEN_EXISTING,
        };
        use windows::Win32::System::Ioctl::FSCTL_SET_REPARSE_POINT;
        use windows::Win32::System::IO::DeviceIoControl;
        const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;

        let abs = std::path::absolute(target).map_err(|e| format!("{}: {e}", target.display()))?;
        let plain = abs.to_string_lossy().replace('/', "\\");
        let plain = plain.strip_prefix(r"\\?\").unwrap_or(&plain).to_string();
        if plain.starts_with(r"\\") {
            return Err(format!("{} is a network path: a junction can't point there", target.display()));
        }
        let sub: Vec<u16> = format!(r"\??\{plain}").encode_utf16().collect();
        let print: Vec<u16> = plain.encode_utf16().collect();
        // Mount point buffer: tag, data length, reserved, then four u16 offsets/lengths, then the
        // two names, each followed by a NUL.
        let path_bytes = (sub.len() + 1 + print.len() + 1) * 2;
        let data_len = 8 + path_bytes;
        if data_len > 16 * 1024 - 8 {
            return Err(format!("{} is too long for a junction", target.display()));
        }
        let mut buf: Vec<u8> = Vec::with_capacity(8 + data_len);
        buf.extend_from_slice(&IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes());
        buf.extend_from_slice(&(data_len as u16).to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes()); // substitute name offset
        buf.extend_from_slice(&((sub.len() * 2) as u16).to_le_bytes());
        buf.extend_from_slice(&(((sub.len() + 1) * 2) as u16).to_le_bytes()); // print name offset
        buf.extend_from_slice(&((print.len() * 2) as u16).to_le_bytes());
        for w in sub.iter().chain([0u16].iter()).chain(print.iter()).chain([0u16].iter()) {
            buf.extend_from_slice(&w.to_le_bytes());
        }

        std::fs::create_dir(link).map_err(|e| format!("create {}: {e}", link.display()))?;
        let wide: Vec<u16> = link.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        let set = unsafe {
            CreateFileW(
                PCWSTR(wide.as_ptr()),
                GENERIC_WRITE.0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                None,
            )
        }
        .map_err(|e| format!("open {}: {e}", link.display()))
        .and_then(|h| {
            let r = unsafe { DeviceIoControl(h, FSCTL_SET_REPARSE_POINT, Some(buf.as_ptr() as *const _), buf.len() as u32, None, 0, None, None) };
            unsafe {
                let _ = CloseHandle(h);
            }
            r.map_err(|e| format!("make {} a junction to {}: {e}", link.display(), target.display()))
        });
        if set.is_err() {
            let _ = std::fs::remove_dir(link); // still a plain empty folder
        }
        set
    }


    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("gate-studio-dir-{name}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// A stand-in Studio version folder: the exe, two files, a subfolder with a file.
    fn studio(root: &Path, version: &str) -> PathBuf {
        let v = root.join("Versions").join(version);
        std::fs::create_dir_all(v.join("content").join("sounds")).unwrap();
        std::fs::write(v.join("RobloxStudioBeta.exe"), b"exe").unwrap();
        std::fs::write(v.join("AppSettings.xml"), b"<Settings/>").unwrap();
        std::fs::write(v.join("content").join("sounds").join("a.ogg"), b"ogg").unwrap();
        v.join("RobloxStudioBeta.exe")
    }

    #[test]
    fn the_folder_is_a_real_tree_of_hard_links_and_is_found_ready_again() {
        let t = scratch("make");
        let exe = studio(&t, "version-abc");
        let root = t.join("studio-win");
        let r = prepare(&exe, &root).unwrap();
        assert!(r.made && !r.copied);
        assert_eq!(r.exe, root.join("version-abc").join("RobloxStudioBeta.exe"));
        assert_eq!(std::fs::read(&r.exe).unwrap(), b"exe");
        let content = std::fs::symlink_metadata(r.dir.join("content")).unwrap();
        assert_eq!(kind(&content), Kind::Dir, "content is a real folder");
        assert_eq!(std::fs::read(r.dir.join("content").join("sounds").join("a.ogg")).unwrap(), b"ogg");
        // hard links, top level and deep: the same file's data
        let src = exe.parent().unwrap();
        std::fs::write(src.join("AppSettings.xml"), b"<Changed/>").unwrap();
        assert_eq!(std::fs::read(r.dir.join("AppSettings.xml")).unwrap(), b"<Changed/>");
        std::fs::write(src.join("content").join("sounds").join("a.ogg"), b"ogg2").unwrap();
        assert_eq!(std::fs::read(r.dir.join("content").join("sounds").join("a.ogg")).unwrap(), b"ogg2");
        let n = notes_of(&r.dir).unwrap();
        assert_eq!((n.layout, n.file_count, n.dir_count), (LAYOUT, 3, 2));
        assert_eq!(n.top_dirs, ["content"]);
        assert!(n.files.is_empty() && n.junctions.is_empty());
        let list = std::fs::read_to_string(r.dir.join(MADE)).unwrap();
        assert_eq!(list, "d content\nd content\\sounds\nf appsettings.xml\nf content\\sounds\\a.ogg\nf robloxstudiobeta.exe\n");
        let again = prepare(&exe, &root).unwrap();
        assert!(!again.made);
        assert_eq!(again.exe, r.exe);
        let _ = std::fs::remove_dir_all(&t);
    }

    /// No reparse point anywhere in gate's folder (Studio won't follow a junction a non-admin
    /// user made), and removing it leaves every file of Studio's own folder as it was.
    #[test]
    fn no_reparse_point_is_made_and_removal_leaves_studios_files_untouched() {
        let t = scratch("remove");
        let exe = studio(&t, "version-abc");
        let src = exe.parent().unwrap().to_path_buf();
        std::fs::create_dir_all(src.join("content").join("fonts").join("deep")).unwrap();
        std::fs::write(src.join("content").join("fonts").join("deep").join("f.ttf"), b"ttf").unwrap();
        std::fs::create_dir_all(src.join("empty")).unwrap();
        let snapshot = |d: &Path| {
            fn walk(d: &Path, base: &Path, out: &mut Vec<(String, Vec<u8>)>) {
                for e in std::fs::read_dir(d).unwrap().flatten() {
                    let rel = e.path().strip_prefix(base).unwrap().to_string_lossy().into_owned();
                    if e.path().is_dir() {
                        out.push((rel + "\\", vec![]));
                        walk(&e.path(), base, out);
                    } else {
                        out.push((rel, std::fs::read(e.path()).unwrap()));
                    }
                }
            }
            let mut out = vec![];
            walk(d, d, &mut out);
            out.sort();
            out
        };
        let before = snapshot(&src);
        let root = t.join("studio-win");
        let r = prepare(&exe, &root).unwrap();
        assert_eq!(reparse_points(&r.dir), Vec::<PathBuf>::new());
        assert!(r.dir.join("empty").is_dir() && r.dir.join("content").join("fonts").join("deep").join("f.ttf").is_file());
        remove(&r.dir).unwrap();
        assert!(!r.dir.exists());
        assert_eq!(snapshot(&src), before, "Studio's own folder is as it was");
        let _ = std::fs::remove_dir_all(&t);
    }

    /// A folder an older gate made (top-level links, a junction for each subfolder) is out of
    /// date: it is cleared, the junction removed as a link only, and made again as a tree.
    #[test]
    fn an_old_folder_with_junctions_is_noticed_and_made_again() {
        let t = scratch("old-layout");
        let exe = studio(&t, "version-abc");
        let src = exe.parent().unwrap();
        let root = t.join("studio-win");
        let old = root.join("version-abc");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::hard_link(&exe, old.join("RobloxStudioBeta.exe")).unwrap();
        std::fs::hard_link(src.join("AppSettings.xml"), old.join("AppSettings.xml")).unwrap();
        make_junction(&old.join("content"), &src.join("content")).unwrap();
        let notes = json!({"source": src, "version": "version-abc", "exe": "RobloxStudioBeta.exe",
            "files": ["AppSettings.xml", "RobloxStudioBeta.exe"], "junctions": ["content"], "copied": false,
            "made": "2026-12-12T00:00:00Z", "gate": "1.8.0"});
        std::fs::write(old.join(NOTES), serde_json::to_vec(&notes).unwrap()).unwrap();
        let n = notes_of(&old).unwrap();
        assert!(!still_good(&old, &n, src, "RobloxStudioBeta.exe"), "the old layout is out of date");
        let r = prepare(&exe, &root).unwrap();
        assert!(r.made, "made again");
        assert_eq!(reparse_points(&r.dir), Vec::<PathBuf>::new());
        assert_eq!(std::fs::read(r.dir.join("content").join("sounds").join("a.ogg")).unwrap(), b"ogg");
        assert_eq!(std::fs::read(src.join("content").join("sounds").join("a.ogg")).unwrap(), b"ogg", "the junction's target stays");
        assert_eq!(std::fs::read(&exe).unwrap(), b"exe");
        assert!(!prepare(&exe, &root).unwrap().made);
        let _ = std::fs::remove_dir_all(&t);
    }

    /// A reparse point inside Studio's own folder is never followed: the folder is refused (so
    /// the Studio starts from the normal one) and nothing half made is left.
    #[test]
    fn a_reparse_point_in_studios_folder_refuses_the_folder() {
        let t = scratch("source-link");
        let exe = studio(&t, "version-abc");
        let elsewhere = t.join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::fs::write(elsewhere.join("x.txt"), b"x").unwrap();
        make_junction(&exe.parent().unwrap().join("content").join("linked"), &elsewhere).unwrap();
        let root = t.join("studio-win");
        let e = prepare(&exe, &root).unwrap_err();
        assert!(e.contains("reparse point") && e.contains("linked"), "{e}");
        assert!(!root.join("version-abc").exists());
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0, "nothing half made is left");
        assert!(elsewhere.join("x.txt").is_file());
        std::fs::remove_dir(exe.parent().unwrap().join("content").join("linked")).unwrap();
        let _ = std::fs::remove_dir_all(&t);
    }

    #[test]
    fn anything_gate_didnt_make_stops_the_clean_up_and_stays() {
        let t = scratch("foreign");
        let exe = studio(&t, "version-abc");
        let root = t.join("studio-win");
        let r = prepare(&exe, &root).unwrap();
        std::fs::write(r.dir.join("crash.dmp"), b"x").unwrap();
        std::fs::create_dir(r.dir.join("logs")).unwrap();
        std::fs::write(r.dir.join("logs").join("a.log"), b"x").unwrap();
        std::fs::write(r.dir.join("content").join("cache.bin"), b"x").unwrap();
        let e = remove(&r.dir).unwrap_err();
        assert!(e.contains("crash.dmp") && e.contains("logs") && e.contains("content\\cache.bin"), "{e}");
        assert!(r.dir.join("crash.dmp").is_file() && r.dir.join("logs").join("a.log").is_file());
        assert!(r.dir.join("content").join("cache.bin").is_file(), "a file gate didn't make deep inside stays");
        // what gate made went; the source is whole
        assert!(!r.dir.join("content").join("sounds").exists());
        assert!(!r.dir.join("RobloxStudioBeta.exe").exists());
        assert!(exe.parent().unwrap().join("content").join("sounds").join("a.ogg").is_file());
        // a folder with no notes and something in it is never gate's
        let stray = root.join("version-old");
        std::fs::create_dir_all(&stray).unwrap();
        std::fs::write(stray.join("x"), b"x").unwrap();
        assert!(remove(&stray).is_err());
        assert!(stray.join("x").is_file());
    }

    #[test]
    fn old_folders_go_only_when_no_studio_runs_from_them() {
        let t = scratch("prune");
        let root = t.join("studio-win");
        let a = prepare(&studio(&t, "version-a"), &root).unwrap();
        let b = prepare(&studio(&t, "version-b"), &root).unwrap();
        let c = prepare(&studio(&t, "version-c"), &root).unwrap();
        // can't read every Studio: nothing goes
        let none = prune(&root, &c.dir, || Err("access denied".into()));
        assert!(none.iter().all(|p| !p.removed), "{none:?}");
        assert!(a.dir.exists() && b.dir.exists());
        // a Studio runs from b: only a goes (never c, the one to keep)
        let running = Ok(vec![PathBuf::from(b.exe.to_string_lossy().to_uppercase())]);
        let out = prune(&root, &c.dir, || running.clone());
        assert!(!a.dir.exists());
        assert!(b.dir.exists() && c.dir.exists());
        assert_eq!(out.iter().filter(|p| p.removed).count(), 1, "{out:?}");
        assert!(t.join("Versions").join("version-a").join("content").join("sounds").join("a.ogg").is_file());
    }

    /// gate's home reached through a junction: Windows names a running program by the real
    /// path, so the folder it runs from must still be found and kept.
    #[test]
    fn a_folder_reached_through_a_junction_is_kept_while_a_studio_runs_from_it() {
        let t = scratch("via-junction");
        let real_home = t.join("real-home");
        std::fs::create_dir_all(&real_home).unwrap();
        let a = prepare(&studio(&t, "version-a"), &real_home.join("studio-win")).unwrap();
        let link = t.join("home-link");
        make_junction(&link, &real_home).unwrap();
        let root = link.join("studio-win");
        let b = prepare(&studio(&t, "version-b"), &root).unwrap();
        // the program path as Windows reports it: through the real folder
        let running = Ok(vec![a.exe.clone()]);
        let out = prune(&root, &b.dir, || running.clone());
        assert!(out.iter().all(|p| !p.removed), "{out:?}");
        assert!(a.exe.is_file() && a.dir.join("content").join("sounds").join("a.ogg").is_file());
        assert!(a.dir.join("content").is_dir(), "the folder under a running Studio stays");
        // and once nothing runs from it, it goes
        let out = prune(&root, &b.dir, || Ok(vec![]));
        assert_eq!(out.iter().filter(|p| p.removed).count(), 1, "{out:?}");
        assert!(!a.dir.exists());
        std::fs::remove_dir(&link).unwrap();
    }

    /// A folder out of date (its Studio folder moved) is never cleared while a program runs from
    /// it: Windows lets a running program's file be deleted, so only gate's check stops it. The
    /// stand-in program is Windows' own ping on 127.0.0.1 (no sound, no window, no network out).
    #[test]
    fn an_out_of_date_folder_a_program_runs_from_is_left_alone_and_the_next_goes_beside_it() {
        let t = scratch("busy");
        let v = t.join("Versions").join("version-busy");
        std::fs::create_dir_all(v.join("content")).unwrap();
        let name = format!("gate-test-ping-{}.exe", std::process::id());
        std::fs::copy(r"C:\Windows\System32\PING.EXE", v.join(&name)).unwrap();
        let root = t.join("studio-win");
        let r = prepare(&v.join(&name), &root).unwrap();
        let mut child = std::process::Command::new(&r.exe)
            .args(["-n", "30", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        // the same version folder name, now somewhere else: gate's folder is out of date
        let moved = t.join("Moved").join("version-busy");
        std::fs::create_dir_all(moved.join("content")).unwrap();
        std::fs::copy(r"C:\Windows\System32\PING.EXE", moved.join(&name)).unwrap();
        let beside = prepare(&moved.join(&name), &root);
        let running = crate::runner::image_paths_named(&name);
        let kept = beside.as_ref().map(|b| prune(&root, &b.dir, || running.clone()));
        let _ = child.kill();
        let _ = child.wait();
        let beside = beside.clone().unwrap();
        assert!(kept.unwrap()[0].kept.as_deref().unwrap().contains("a Studio runs from it"));
        assert!(r.exe.is_file() && r.dir.join("content").is_dir(), "nothing was taken away");
        assert!(beside.made && beside.dir == root.join("version-busy.2"), "{beside:?}");
        // with the program gone the old one goes, and the new one stays in use
        assert!(prune(&root, &beside.dir, || Ok(vec![]))[0].removed);
        let again = prepare(&moved.join(&name), &root).unwrap();
        assert!(!again.made && again.dir == beside.dir);
        let _ = std::fs::remove_dir_all(&t);
    }

    /// A folder made while Roblox was still putting files into Studio's folder is noticed by
    /// the counts alone (no walk): an entry more at the top, or directly in a top-level folder,
    /// makes it again; one deeper down isn't counted.
    #[test]
    fn a_folder_made_before_studios_folder_was_complete_is_made_again() {
        let t = scratch("incomplete");
        let exe = studio(&t, "version-abc");
        let src = exe.parent().unwrap();
        let root = t.join("studio-win");
        let r = prepare(&exe, &root).unwrap();
        let n = notes_of(&r.dir).unwrap();
        let counts = n.source_counts.clone().unwrap();
        assert_eq!(counts, BTreeMap::from([(String::new(), 3), ("content".to_string(), 1)]));
        assert!(still_good(&r.dir, &n, src, "RobloxStudioBeta.exe"));
        // an entry more inside a top-level folder
        std::fs::create_dir_all(src.join("content").join("fonts")).unwrap();
        std::fs::write(src.join("content").join("fonts").join("f.ttf"), b"ttf").unwrap();
        assert!(!still_good(&r.dir, &n, src, "RobloxStudioBeta.exe"));
        let again = prepare(&exe, &root).unwrap();
        assert!(again.made, "made again");
        assert_eq!(std::fs::read(again.dir.join("content").join("fonts").join("f.ttf")).unwrap(), b"ttf");
        // an entry more at the top
        std::fs::write(src.join("extra.dll"), b"dll").unwrap();
        let again = prepare(&exe, &root).unwrap();
        assert!(again.made, "made again");
        assert!(again.dir.join("extra.dll").is_file());
        assert!(!prepare(&exe, &root).unwrap().made, "then found ready");
        // notes from before the counts: no count is checked
        let mut old = notes_of(&again.dir).unwrap();
        old.source_counts = None;
        std::fs::write(src.join("later.dll"), b"dll").unwrap();
        assert!(still_good(&again.dir, &old, src, "RobloxStudioBeta.exe"));
        assert_eq!(std::fs::read(&exe).unwrap(), b"exe");
        let _ = std::fs::remove_dir_all(&t);
    }

    /// Studio's folder changed moments ago (an install may be running): nothing is made, nothing
    /// left behind, and the start goes the normal way.
    #[test]
    fn a_studio_folder_changed_just_now_isnt_made_into_gates() {
        let t = scratch("quiet");
        let exe = studio(&t, "version-abc");
        let root = t.join("studio-win");
        let e = super::prepare(&exe, &root, QUIET).unwrap_err();
        assert!(e.contains("changed") && e.contains("left alone"), "{e}");
        assert!(!root.exists(), "refused before anything is made");
        // left alone for an hour: made
        fn age(p: &Path) {
            use std::os::windows::fs::OpenOptionsExt;
            const FILE_WRITE_ATTRIBUTES: u32 = 0x100;
            const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
            let f = std::fs::OpenOptions::new().access_mode(FILE_WRITE_ATTRIBUTES).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(p).unwrap();
            f.set_modified(SystemTime::now() - Duration::from_secs(3600)).unwrap();
            if p.is_dir() {
                for e in std::fs::read_dir(p).unwrap().flatten() {
                    age(&e.path());
                }
            }
        }
        let src = exe.parent().unwrap();
        age(src);
        let r = super::prepare(&exe, &root, QUIET).unwrap();
        assert!(r.made);
        // then only something deep down changes: refused part way, nothing left
        std::fs::write(src.join("content").join("sounds").join("b.ogg"), b"b").unwrap();
        remove(&r.dir).unwrap();
        let e = super::prepare(&exe, &root, QUIET).unwrap_err();
        assert!(e.contains("sounds") && e.contains("left alone"), "{e}");
        assert!(!root.join("version-abc").exists());
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0, "nothing half made is left");
        assert_eq!(std::fs::read(&exe).unwrap(), b"exe");
        let _ = std::fs::remove_dir_all(&t);
    }

    #[test]
    fn ready_only_finds_a_folder_and_never_makes_one() {
        let t = scratch("ready");
        let exe = studio(&t, "version-abc");
        let root = t.join("studio-win");
        assert!(ready(&exe, &root).unwrap_err().contains("isn't made yet"));
        assert!(!root.exists(), "nothing made");
        let r = prepare(&exe, &root).unwrap();
        assert_eq!(ready(&exe, &root).unwrap(), Ready { made: false, ..r.clone() });
        std::fs::write(exe.parent().unwrap().join("extra.dll"), b"dll").unwrap();
        assert!(ready(&exe, &root).unwrap_err().contains("out of date"));
        assert!(r.exe.is_file(), "left as it was");
        let _ = std::fs::remove_dir_all(&t);
    }

    /// A `.new-` folder a start left when its process died half way (no notes yet) goes with the
    /// next prune: hard links, copies, folders, a junction as the link only; Studio's files and
    /// the junction's target keep their bytes. One whose maker still runs stays.
    #[test]
    fn a_half_made_folder_of_a_dead_start_is_cleared_and_studios_bytes_stay() {
        let t = scratch("leftover");
        let exe = studio(&t, "version-abc");
        let src = exe.parent().unwrap();
        let root = t.join("studio-win");
        let keep = prepare(&studio(&t, "version-new"), &root).unwrap();
        // a dead process's pid: a child that has exited (its handle closed by wait)
        let mut child = std::process::Command::new(r"C:\Windows\System32\PING.EXE")
            .args(["-n", "1", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let dead = child.id();
        child.wait().unwrap();
        let left = root.join(format!(".new-version-abc-{dead}"));
        std::fs::create_dir_all(left.join("content").join("sounds")).unwrap();
        std::fs::hard_link(&exe, left.join("RobloxStudioBeta.exe")).unwrap();
        std::fs::hard_link(src.join("content").join("sounds").join("a.ogg"), left.join("content").join("sounds").join("a.ogg")).unwrap();
        std::fs::copy(src.join("AppSettings.xml"), left.join("AppSettings.xml")).unwrap();
        let outside = t.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("x.txt"), b"x").unwrap();
        make_junction(&left.join("content").join("linked"), &outside).unwrap();
        // one whose maker still runs (a ping on 127.0.0.1, started before the folder)
        let mut live = std::process::Command::new(r"C:\Windows\System32\PING.EXE")
            .args(["-n", "30", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(50));
        let busy = root.join(format!(".new-version-xyz-{}", live.id()));
        std::fs::create_dir_all(&busy).unwrap();
        std::fs::write(busy.join("f"), b"f").unwrap();
        let out = prune(&root, &keep.dir, || Ok(vec![]));
        let _ = live.kill();
        let _ = live.wait();
        assert!(!left.exists(), "{out:?}");
        assert!(out.iter().any(|p| p.dir == left && p.removed), "{out:?}");
        assert!(busy.join("f").is_file(), "a folder another live process may be filling stays: {out:?}");
        assert!(keep.exe.is_file());
        assert_eq!(std::fs::read(&exe).unwrap(), b"exe");
        assert_eq!(std::fs::read(src.join("AppSettings.xml")).unwrap(), b"<Settings/>");
        assert_eq!(std::fs::read(src.join("content").join("sounds").join("a.ogg")).unwrap(), b"ogg");
        assert_eq!(std::fs::read(outside.join("x.txt")).unwrap(), b"x", "the junction's target stays");
        // and this process's own earlier try is cleared by the next prepare
        let mine = root.join(format!(".new-version-abc-{}", std::process::id()));
        std::fs::create_dir_all(mine.join("content")).unwrap();
        std::fs::hard_link(&exe, mine.join("RobloxStudioBeta.exe")).unwrap();
        assert!(prepare(&exe, &root).unwrap().made);
        assert!(!mine.exists());
        assert_eq!(std::fs::read(&exe).unwrap(), b"exe");
        let _ = std::fs::remove_dir_all(&t);
    }

    #[test]
    fn a_folder_made_for_a_studio_that_moved_on_is_made_again() {
        let t = scratch("stale");
        let exe = studio(&t, "version-abc");
        let root = t.join("studio-win");
        let r = prepare(&exe, &root).unwrap();
        // Studio's own folder went (an update) and came back elsewhere under the same name
        let other = t.join("Other").join("version-abc");
        std::fs::create_dir_all(other.join("content")).unwrap();
        std::fs::write(other.join("RobloxStudioBeta.exe"), b"exe2").unwrap();
        let r2 = prepare(&other.join("RobloxStudioBeta.exe"), &root).unwrap();
        assert!(r2.made);
        assert_eq!(r2.dir, r.dir);
        assert_eq!(std::fs::read(&r2.exe).unwrap(), b"exe2");
        assert_eq!(norm(&notes_of(&r2.dir).unwrap().source), norm(&other));
    }

    /// A folder that lost a file, or whose Studio changed since it was linked, is found by `check`
    /// and replaced by `renew`; a sound one passes.
    #[test]
    fn a_broken_or_stale_folder_is_found_and_made_again() {
        let t = scratch("broken");
        let exe = studio(&t, "version-abc");
        let root = t.join("studio-win");
        let r = prepare(&exe, &root).unwrap();
        assert_eq!(check(&r.dir), Ok(()));
        // deep, where a start doesn't look
        std::fs::remove_file(r.dir.join("content").join("sounds").join("a.ogg")).unwrap();
        assert!(!prepare(&exe, &root).unwrap().made, "a start doesn't walk the tree");
        let why = check(&r.dir).unwrap_err();
        assert!(why.contains("a.ogg is missing"), "{why}");
        let r = renew(&exe, &root, &r.dir, &why, Duration::ZERO).unwrap();
        assert!(r.made);
        assert_eq!(check(&r.dir), Ok(()));
        // a file Studio's installer wrote only after gate linked the folder
        std::fs::write(exe.parent().unwrap().join("content").join("late.txt"), b"late").unwrap();
        assert!(check(&r.dir).unwrap_err().contains("late.txt is missing"));
        // a file it replaced (a new file: gate's link still holds the old one)
        std::fs::write(r.dir.join("content").join("late.txt"), b"old one").unwrap();
        assert!(check(&r.dir).unwrap_err().contains("late.txt changed"));
        let _ = std::fs::remove_dir_all(&t);
    }

    #[test]
    fn a_studio_already_inside_gates_folder_is_refused() {
        let t = scratch("inside");
        let root = t.join("studio-win");
        let exe = studio(&root, "version-abc");
        assert!(prepare(&exe, &root).unwrap_err().contains("already inside"));
    }
}

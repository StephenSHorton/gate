//! Agent place copies: local `.rbxl` files made from the shared place's latest Team Create
//! save, each with a `ServerStorage.GateCopy` marker (see `rbxl`), registered in
//! `~/.gate/copies.json`. Design: docs/design/place-copies.md.
//!
//! Layout under `~/.gate`:
//! - `bases/<placeId>/<sha256>.rbxl`: downloaded place files, content-addressed, shared by
//!   every copy made from the same download; `bases/<placeId>/versions.json` maps a saved
//!   version number to its file so an unchanged place isn't downloaded again.
//! - `copies/<id>/gate-<id>.rbxl`: the copy (Studio MCP lists its Studio by this file name, `studioName`).
//! - `copies.json`: the registry; every change is a read-modify-write under `copies.lock` and
//!   lands by an atomic rename.
//!
//! Other code uses [`Copies`]: `Copies::open()?` (or `Copies::new(home)` in tests), then
//! `load()`, `get(id)`, `file(id)`, `set_state(id, state, pid)`, `update(|reg| ..)`.

use crate::place::DownloadError;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// What a copy's Studio is doing. Only serve's supervisor (`studios`) moves it off `Down`;
/// `Orphan` is computed for listing (the worktree is gone), never stored.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CopyState {
    #[default]
    Down,
    Booting,
    Up,
    Stuck,
    Orphan,
}

impl CopyState {
    pub fn as_str(self) -> &'static str {
        match self {
            CopyState::Down => "down",
            CopyState::Booting => "booting",
            CopyState::Up => "up",
            CopyState::Stuck => "stuck",
            CopyState::Orphan => "orphan",
        }
    }
}

/// One registered copy, as stored in `copies.json` (camelCase keys).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CopyEntry {
    pub id: String,
    /// `~/.gate/copies/<id>/gate-<id>.rbxl`.
    pub file: PathBuf,
    /// The shared place it was made from.
    pub source_place: u64,
    /// The saved version of the base, when Roblox listed versions for the credential.
    pub version: Option<u64>,
    /// sha256 of the base file in `bases/<placeId>/`.
    pub base: String,
    /// The git toplevel `gate copy new` ran in (null outside git).
    pub worktree: Option<PathBuf>,
    /// HEAD of that worktree when the copy was made.
    pub commit: Option<String>,
    /// The project `gate copy new` was given (or found): serve pushes it into the copy when the
    /// copy's Studio first connects. Absent for copies made before protocol 5.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<PathBuf>,
    /// ISO time it was made.
    pub created: String,
    /// ISO time `gate copy refresh` last rewrote it from a newer base (absent: never).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refreshed: Option<String>,
    #[serde(default)]
    pub state: CopyState,
    #[serde(default)]
    pub pid: Option<u32>,
    /// The last `gate test` that ran specs for this copy's worktree (absent from older gates,
    /// and kept by an older gate through `extra`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tested: Option<Tested>,
    /// When the copy's base version was saved, for `behindSecs` (absent: unknown).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_saved: Option<BaseSaved>,
    /// The Studio version the copy's Studio last reported (plugin feature `studioVersion`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub studio: Option<StudioSeen>,
    /// Who made the copy (`gate copy new`'s requester: session, agent, card; absent from older
    /// gates, and kept by an older gate through `extra`). `gate copy list` shows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub made_by: Option<crate::requester::Requester>,
    /// Fields a newer gate wrote, kept when this one rewrites the registry.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// What `gate test` records on the copies of the worktree it ran in ([`Copies::record_tested`]).
/// Every field defaults, so a newer gate's change to the shape never makes `copies.json`
/// unreadable here (the same for [`BaseSaved`] and [`StudioSeen`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Tested {
    /// HEAD of the worktree when the run started.
    pub commit: String,
    /// The worktree had changes git doesn't have yet (so `commit` alone isn't what ran).
    pub dirty: bool,
    /// Every spec passed.
    pub passed: bool,
    /// ISO time the run ended.
    pub at: String,
    /// `copy` (`gate test --copy`, in this copy) or `place` (a one-shot test place).
    #[serde(rename = "in")]
    pub ran_in: String,
    /// Only some specs ran (`gate test <path>` or `-t`): `passed` says nothing about the rest.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub partial: bool,
}

/// When the base a copy was made (or refreshed) from was saved. `base` is the sha256 it was
/// recorded for: an older gate's refresh changes `CopyEntry::base` but carries this field over
/// as it is, and a save time for another base is never used.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BaseSaved {
    pub base: String,
    /// ISO time Roblox says that version was saved (`createTime`).
    pub at: String,
}

/// A Studio version as the copy's plugin reported it in `begin` (`version()`), and when.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct StudioSeen {
    pub version: String,
    /// ISO time of that `begin`.
    pub at: String,
}

impl CopyEntry {
    /// How Studio MCP's `list_roblox_studios` shows the copy: its file name, `gate-<id>.rbxl`
    /// (the row's `file`, and its `name` once Studio has loaded the place; `name` can be null
    /// while it boots).
    pub fn studio_name(&self) -> String {
        studio_name(&self.id)
    }

    /// `<file>.lock`: Studio holds it while the file is open.
    pub fn lock_file(&self) -> PathBuf {
        lock_file(&self.file)
    }

    /// Seconds from when the copy's base version was saved to `now` (Unix seconds): None when
    /// the save time isn't known for the base the copy holds now.
    pub fn behind_secs(&self, now: u64) -> Option<u64> {
        let b = self.base_saved.as_ref().filter(|b| b.base == self.base)?;
        Some(now.saturating_sub(crate::auth::parse_iso(&b.at)?))
    }
}

/// The file name of copy `id`, `gate-<id>.rbxl`: what Studio MCP lists for its Studio.
pub fn studio_name(id: &str) -> String {
    format!("gate-{id}.rbxl")
}

/// A path as people read it (no `\\?\` prefix).
/// The copy id in a text holding a copy's file name `gate-<id>.rbxl` (Studio MCP lists a copy's
/// Studio by it), or None. The id is what `gate copy new` allows: letters, digits, `-` and `_`.
pub fn copy_of_name(text: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    let mut from = 0;
    while let Some(i) = lower[from..].find("gate-").map(|i| i + from) {
        let rest = &text[i + 5..];
        let id: String = rest.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').collect();
        if !id.is_empty() && rest[id.len()..].to_ascii_lowercase().starts_with(".rbxl") && (i == 0 || !text.as_bytes()[i - 1].is_ascii_alphanumeric()) {
            return Some(id);
        }
        from = i + 5;
    }
    None
}

pub fn display_path(p: &Path) -> String {
    p.to_string_lossy().trim_start_matches(r"\\?\").to_string()
}

/// A copy as `gate copy list --json` shows it: the registry fields plus `studioName`.
pub fn copy_json(c: &CopyEntry) -> Value {
    let mut v = serde_json::to_value(c).unwrap_or_default();
    v["file"] = Value::from(display_path(&c.file));
    v["worktree"] = c.worktree.as_deref().map(display_path).map(Value::from).unwrap_or(Value::Null);
    v["studioName"] = Value::from(c.studio_name());
    v["behindSecs"] = c.behind_secs(crate::auth::now()).map(Value::from).unwrap_or(Value::Null);
    v
}

/// What a plugin that reports Studio's `version()` in `begin` (`studioVersion`) says in
/// `features`. No protocol bump: an older plugin sends neither, and its copy's Studio version
/// stays unknown.
pub const STUDIO_VERSION_FEATURE: &str = "studioVersion";

/// The registry key of a copy made for `gate test --copy` (`gate copy new --tests`).
pub const TESTS: &str = "tests";

/// Whether a copy was made for `gate test --copy`: its file has loadstring on, which Jest needs.
pub fn for_tests(c: &CopyEntry) -> bool {
    c.extra.get(TESTS).and_then(Value::as_bool) == Some(true)
}

pub fn lock_file(file: &Path) -> PathBuf {
    let mut s = file.as_os_str().to_owned();
    s.push(".lock");
    PathBuf::from(s)
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Registry {
    #[serde(default)]
    pub copies: Vec<CopyEntry>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Registry {
    pub fn get(&self, id: &str) -> Option<&CopyEntry> {
        self.copies.iter().find(|c| c.id == id)
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut CopyEntry> {
        self.copies.iter_mut().find(|c| c.id == id)
    }

    pub fn remove(&mut self, id: &str) -> Option<CopyEntry> {
        let i = self.copies.iter().position(|c| c.id == id)?;
        Some(self.copies.remove(i))
    }
}

// ---------------------------------------------------------------------------------------------
// Ids

const MAX_ID: usize = 40;

/// A copy id is 1-40 of `a-z 0-9 -`, starting and ending with a letter or digit, and not a
/// name Windows reserves (it is a folder and a file name).
pub fn check_id(id: &str) -> Result<(), String> {
    let ok_chars = id.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-');
    let ends = |c: Option<u8>| c.is_some_and(|c| c.is_ascii_alphanumeric());
    if id.is_empty() || id.len() > MAX_ID || !ok_chars || !ends(id.bytes().next()) || !ends(id.bytes().last()) {
        return Err(format!(
            "copy id {id:?} isn't valid: use 1-{MAX_ID} lowercase letters, digits and '-', starting and ending with a letter or digit (e.g. boxes-7)"
        ));
    }
    let reserved = ["con", "prn", "aux", "nul"].contains(&id)
        || ((id.starts_with("com") || id.starts_with("lpt")) && id.len() == 4 && id.as_bytes()[3].is_ascii_digit());
    if reserved {
        return Err(format!("copy id {id:?} is a name Windows reserves; pick another"));
    }
    Ok(())
}

/// Ids of `gate test`'s one-shot test places start with this (`test-<n>`); the Gate plugin
/// treats such a copy as a test place, so `gate copy new` never makes one.
pub const TEST_ID_PREFIX: &str = "test-";

/// Whether `id` is reserved for a `gate test` place.
pub fn is_test_id(id: &str) -> bool {
    id.starts_with(TEST_ID_PREFIX)
}

/// [`check_id`] for an id a person or agent asks for: `test-*` is refused too.
pub fn check_user_id(id: &str) -> Result<(), String> {
    check_id(id)?;
    if is_test_id(id) {
        return Err(format!("copy ids starting with {TEST_ID_PREFIX:?} are gate test's one-shot test places; pick another --id"));
    }
    Ok(())
}

/// The base a default copy id is made unique from: `test` and `test-*` (a worktree named so)
/// become `copy-test...`, since `unique_id` would turn `test` into `test-2`.
pub fn user_copy_base(default_id: &str) -> String {
    if default_id == "test" || is_test_id(default_id) {
        let mut out: String = format!("copy-{default_id}").chars().take(MAX_ID - 4).collect();
        while out.ends_with('-') {
            out.pop();
        }
        out
    } else {
        default_id.to_string()
    }
}

/// `name` made into an id: lowercased, runs of anything else turned into one '-', trimmed,
/// cut to fit. Empty or reserved names become `copy`.
pub fn sanitize_id(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    let mut out: String = out.trim_end_matches('-').chars().take(MAX_ID - 4).collect();
    while out.ends_with('-') {
        out.pop();
    }
    if check_id(&out).is_err() {
        "copy".to_string()
    } else {
        out
    }
}

/// The first of `base`, `base-2`, `base-3`, ... that `taken` says is free.
pub fn unique_id(base: &str, taken: &dyn Fn(&str) -> bool) -> String {
    if !taken(base) {
        return base.to_string();
    }
    (2..).map(|n| format!("{base}-{n}")).find(|id| !taken(id)).unwrap()
}

// ---------------------------------------------------------------------------------------------
// The registry on disk

pub struct Copies {
    /// `~/.gate`.
    pub home: PathBuf,
    /// Studio's auto-recovery folder, from which an ended or removed copy's files are moved
    /// (`crate::recovery`). None: off (`Copies::new`, so tests never touch the real one);
    /// [`Copies::open`] sets it.
    pub autosaves: Option<PathBuf>,
}

/// Writes `data` to `path` through a temp file and a rename, so readers see old or new, never half.
pub fn write_atomic(path: &Path, data: &[u8]) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".tmp{}", std::process::id()));
    let tmp = PathBuf::from(tmp);
    std::fs::write(&tmp, data).and_then(|_| std::fs::rename(&tmp, path)).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("write {}: {e}", path.display())
    })
}

impl Copies {
    pub fn new(home: &Path) -> Copies {
        Copies { home: home.to_path_buf(), autosaves: None }
    }

    /// The registry under `~/.gate`, with Studio's auto-recovery folder.
    pub fn open() -> Result<Copies, String> {
        crate::auth::gate_dir().map(|h| Copies { autosaves: crate::recovery::autosaves_here(&h), ..Copies::new(&h) }).ok_or_else(|| "can't find your home folder (USERPROFILE/HOME isn't set)".to_string())
    }

    pub fn registry_file(&self) -> PathBuf {
        self.home.join("copies.json")
    }

    /// `~/.gate/copies/<id>`.
    pub fn dir(&self, id: &str) -> PathBuf {
        self.home.join("copies").join(id)
    }

    /// `~/.gate/copies/<id>/gate-<id>.rbxl`, whether or not it exists.
    pub fn file(&self, id: &str) -> PathBuf {
        self.dir(id).join(studio_name(id))
    }

    /// `~/.gate/bases/<placeId>`.
    pub fn bases(&self, place: u64) -> PathBuf {
        self.home.join("bases").join(place.to_string())
    }

    /// The registry as it is now (no lock: a snapshot for reading). Missing file = empty.
    pub fn load(&self) -> Result<Registry, String> {
        let f = self.registry_file();
        match std::fs::read(&f) {
            Ok(b) => serde_json::from_slice(&b).map_err(|e| {
                format!("{} isn't valid ({e}). Fix or delete it (copies in ~/.gate/copies stay, unregistered)", f.display())
            }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Registry::default()),
            Err(e) => Err(format!("read {}: {e}", f.display())),
        }
    }

    /// One copy by id.
    pub fn get(&self, id: &str) -> Result<Option<CopyEntry>, String> {
        Ok(self.load()?.get(id).cloned())
    }

    /// Runs `f` holding `~/.gate/copies.lock` (across processes).
    pub fn locked<T>(&self, f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
        std::fs::create_dir_all(&self.home).map_err(|e| format!("create {}: {e}", self.home.display()))?;
        let lf = self.home.join("copies.lock");
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lf)
            .map_err(|e| format!("open {}: {e}", lf.display()))?;
        lock.lock().map_err(|e| format!("lock {}: {e}", lf.display()))?;
        let r = f();
        let _ = lock.unlock();
        r
    }

    /// Read-modify-write of the registry under the lock; `f`'s changes are saved only when it
    /// returns Ok.
    pub fn update<T>(&self, f: impl FnOnce(&mut Registry) -> Result<T, String>) -> Result<T, String> {
        self.locked(|| {
            let mut reg = self.load()?;
            let out = f(&mut reg)?;
            let text = serde_json::to_vec_pretty(&reg).map_err(|e| e.to_string())?;
            write_atomic(&self.registry_file(), &text)?;
            Ok(out)
        })
    }

    /// Records what a copy's Studio is doing (for the runner). Errors if the copy isn't registered.
    pub fn set_state(&self, id: &str, state: CopyState, pid: Option<u32>) -> Result<(), String> {
        self.update(|reg| {
            let c = reg.get_mut(id).ok_or_else(|| format!("no copy {id} (gate copy list shows them)"))?;
            c.state = state;
            c.pid = pid;
            Ok(())
        })
    }

    /// Records `tested` on copies `ids` (the ones `gate test` ran for). Ids no longer
    /// registered are skipped, as is a partial pass over a whole run's record of the same commit
    /// (it says less). Returns the ids it recorded on.
    pub fn record_tested(&self, ids: &[String], tested: &Tested) -> Result<Vec<String>, String> {
        self.update(|reg| {
            let mut done = vec![];
            for c in reg.copies.iter_mut().filter(|c| ids.contains(&c.id)) {
                if tested.partial && tested.passed && c.tested.as_ref().is_some_and(|t| !t.partial && t.commit == tested.commit) {
                    continue;
                }
                c.tested = Some(tested.clone());
                done.push(c.id.clone());
            }
            Ok(done)
        })
    }

    /// Records the Studio version copy `id`'s plugin reported. Writes only when the version
    /// changed (each `begin` would otherwise rewrite the registry). Ok(false): unchanged or no
    /// such copy.
    pub fn set_studio_version(&self, id: &str, version: &str) -> Result<bool, String> {
        if self.get(id)?.is_none_or(|c| c.studio.as_ref().is_some_and(|s| s.version == version)) {
            return Ok(false);
        }
        self.update(|reg| {
            let Some(c) = reg.get_mut(id) else { return Ok(false) };
            c.studio = Some(StudioSeen { version: version.to_string(), at: crate::auth::iso(crate::auth::now()) });
            Ok(true)
        })
    }

    /// Records `at` as when copy `id`'s base was saved, if its base is still `sha256` and it
    /// has no save time for it yet (a `gate copy refresh` that found the copy already on the
    /// newest save). Ok(true) when it wrote.
    pub fn note_base_saved(&self, id: &str, sha256: &str, at: &str) -> Result<bool, String> {
        let wanted = |c: &CopyEntry| c.base == sha256 && c.base_saved.as_ref().is_none_or(|b| b.base != sha256);
        if !self.get(id)?.is_some_and(|c| wanted(&c)) {
            return Ok(false);
        }
        self.update(|reg| {
            let Some(c) = reg.get_mut(id).filter(|c| wanted(c)) else { return Ok(false) };
            c.base_saved = Some(BaseSaved { base: sha256.to_string(), at: at.to_string() });
            Ok(true)
        })
    }

    /// Ids in use: registered, or a folder left in `~/.gate/copies`.
    fn taken(&self, reg: &Registry, id: &str) -> bool {
        reg.get(id).is_some() || self.dir(id).exists()
    }

    /// Makes a copy of `base` (already downloaded and verified) with the marker, and registers
    /// it. `id`: the one asked for (refused if taken), else `default_id` made unique.
    pub fn create(&self, req: &NewCopy, base: &Base) -> Result<CopyEntry, String> {
        self.create_with(req, base, false)
    }

    /// [`Copies::create`]; `tests`: a copy for `gate test --copy` ([`TESTS`]), whose file has
    /// `ServerScriptService.LoadStringEnabled` on.
    pub fn create_with(&self, req: &NewCopy, base: &Base, tests: bool) -> Result<CopyEntry, String> {
        let mut bytes = std::fs::read(&base.file).map_err(|e| format!("read {}: {e}", base.file.display()))?;
        if tests {
            bytes = crate::rbxl::set_load_string(&bytes)?;
        }
        self.update(|reg| {
            let id = match &req.id {
                Some(id) => {
                    check_user_id(id)?;
                    if self.taken(reg, id) {
                        return Err(format!(
                            "a copy named {id} already exists. Use it, remove it first (gate copy rm {id}), or pick another --id"
                        ));
                    }
                    id.clone()
                }
                None => unique_id(&user_copy_base(&req.default_id), &|id| self.taken(reg, id)),
            };
            let marked = crate::rbxl::set_marker(&bytes, &crate::rbxl::Marker { id: id.clone(), source_place: req.place })
                .map_err(|e| format!("can't mark the base of place {}: {e}", req.place))?;
            let file = self.file(&id);
            if let Err(e) = write_atomic(&file, &marked) {
                let _ = std::fs::remove_dir_all(self.dir(&id));
                return Err(e);
            }
            let entry = CopyEntry {
                id: id.clone(),
                file,
                source_place: req.place,
                version: base.version,
                base: base.sha256.clone(),
                worktree: req.worktree.clone(),
                commit: req.commit.clone(),
                project: req.project.clone(),
                created: crate::auth::iso(crate::auth::now()),
                refreshed: None,
                state: CopyState::Down,
                pid: None,
                tested: None,
                base_saved: base.saved.clone().map(|at| BaseSaved { base: base.sha256.clone(), at }),
                studio: None,
                made_by: req.made_by.clone(),
                extra: if tests { Map::from_iter([(TESTS.to_string(), Value::Bool(true))]) } else { Map::new() },
            };
            reg.copies.push(entry.clone());
            Ok(entry)
        })
    }

    /// [`Copies::remove_saying`] without what became of the auto-recovery files.
    pub fn remove(&self, id: &str) -> Result<CopyEntry, RemoveError> {
        self.remove_saying(id).map(|(entry, _)| entry)
    }

    /// Deletes a copy's files and its registry entry, and moves the auto-recovery files its Studio
    /// left to `~/.gate/recovery-moved`. Refused while Studio holds the file (`<file>.lock` exists).
    pub fn remove_saying(&self, id: &str) -> Result<(CopyEntry, crate::recovery::Cleared), RemoveError> {
        let r = self.update(|reg| {
            let Some(entry) = reg.get(id).cloned() else {
                return Ok(Err(RemoveError::NotFound(format!("no copy {id}. gate copy list shows the copies there are"))));
            };
            // In use: a Studio names the file, or (Windows) the lock names a live Studio that
            // started before it was written (one opened through File > Open names no file). A
            // lock gate can't read is still deleted here, as before: only `up` refuses on those.
            let held = if cfg!(windows) {
                match lock_state(&self.home, &entry.file) {
                    LockState::Held(why) => Some(why),
                    _ => None,
                }
            } else {
                (entry.lock_file().exists() && studio_has_file(&self.home, &entry.file)).then(|| "a Studio names it".to_string())
            };
            if let Some(why) = held {
                return Ok(Err(RemoveError::InUse(format!(
                    "a Studio still has {} open ({} exists: {why}). Close that Studio (one gate didn't start; gate copy rm stops gate's own through serve), then run gate copy rm {id} again",
                    entry.file.display(),
                    entry.lock_file().display()
                ))));
            }
            // a lock no running Studio explains is left over from a Studio that was killed
            // (gate stops copies by killing them, and Studio only deletes its lock on a clean exit)
            let _ = std::fs::remove_file(entry.lock_file());
            // the id names a folder to delete: never one outside ~/.gate/copies
            if let Err(e) = check_id(id) {
                return Ok(Err(RemoveError::Failed(e)));
            }
            let dir = self.dir(id);
            match std::fs::remove_dir_all(&dir) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    return Ok(Err(RemoveError::Failed(format!(
                        "couldn't delete {}: {e}. Is a Studio or another program still using it? Close it and run gate copy rm {id} again",
                        dir.display()
                    ))))
                }
            }
            reg.remove(id);
            Ok(Ok(entry))
        });
        let entry = r.map_err(RemoveError::Failed)??;
        // The copy is gone either way: what stays is in `gate doctor`. A lock gate couldn't read
        // went with the copy, so it is no reason to leave them: they only move.
        let cleared = match &self.autosaves {
            Some(dir) => crate::recovery::clear(dir, &self.home, &entry.id, None, None, crate::auth::now()),
            None => Default::default(),
        };
        Ok((entry, cleared))
    }
}

impl Copies {
    /// The cached base `<sha256>.rbxl` of `place`, checked against its hash (what `gate copy
    /// refresh` hands serve: an id in the cache, never a path).
    pub fn base_by_sha(&self, place: u64, sha256: &str, version: Option<u64>) -> Result<Base, String> {
        if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
            return Err(format!("{sha256:?} isn't a base's sha256"));
        }
        let file = self.bases(place).join(format!("{sha256}.rbxl"));
        let bytes = std::fs::read(&file).map_err(|e| format!("read {}: {e}. Run gate copy refresh again (it downloads the base)", file.display()))?;
        if sha256_hex(&bytes) != sha256 {
            return Err(format!("{} doesn't hash to its name. Delete it and run gate copy refresh again", file.display()));
        }
        Ok(Base { file, sha256: sha256.to_string(), version, cached: true, saved: None })
    }

    /// `base` marked as copy `id` of `place`: the bytes [`Copies::refresh`] writes (made before
    /// any lock is taken; a place file can be tens of MB).
    /// `tests`: whether the copy was made for `gate test --copy` ([`for_tests`]).
    pub fn marked_base(id: &str, place: u64, base: &Base, tests: bool) -> Result<Vec<u8>, String> {
        let mut bytes = std::fs::read(&base.file).map_err(|e| format!("read {}: {e}", base.file.display()))?;
        if tests {
            bytes = crate::rbxl::set_load_string(&bytes)?;
        }
        crate::rbxl::set_marker(&bytes, &crate::rbxl::Marker { id: id.to_string(), source_place: place })
            .map_err(|e| format!("can't mark the base of place {place}: {e}"))
    }

    /// Rewrites copy `id`'s file with `marked` (from [`Copies::marked_base`] of `base`) and
    /// records `base` as its base. Refused, with nothing changed, while a Studio holds the file
    /// (serve stops its own first), for a `gate test` place, and for a copy of another place.
    /// Returns the entry before and after.
    pub fn refresh(&self, id: &str, base: &Base, place: u64, marked: &[u8]) -> Result<(CopyEntry, CopyEntry), RemoveError> {
        let r = self.update(|reg| {
            let Some(entry) = reg.get(id).cloned() else {
                return Ok(Err(RemoveError::NotFound(format!("no copy {id}. gate copy list shows the copies there are"))));
            };
            if crate::testrun::is_test(&entry) {
                return Ok(Err(RemoveError::Failed(format!("{id} is a gate test place, made and removed by its run: there is nothing to refresh"))));
            }
            if entry.source_place != place {
                return Ok(Err(RemoveError::Failed(format!("copy {id} is of place {}, not {place}", entry.source_place))));
            }
            let held = if cfg!(windows) {
                match lock_state(&self.home, &entry.file) {
                    LockState::Held(why) => Some(why),
                    _ => None,
                }
            } else {
                (entry.lock_file().exists() && studio_has_file(&self.home, &entry.file)).then(|| "a Studio names it".to_string())
            };
            if let Some(why) = held {
                return Ok(Err(RemoveError::InUse(format!(
                    "a Studio has {} open ({} exists: {why}), not one gate serve holds. Close that Studio (or run gate copy refresh with the --port of the gate serve that runs copies), then run gate copy refresh {id} again",
                    entry.file.display(),
                    entry.lock_file().display()
                ))));
            }
            // a lock no running Studio explains is left over from a killed Studio
            let _ = std::fs::remove_file(entry.lock_file());
            if let Err(e) = write_atomic(&entry.file, marked) {
                return Ok(Err(RemoveError::Failed(format!("{e}. The copy keeps its old file; run gate copy refresh {id} again"))));
            }
            let c = reg.get_mut(id).expect("checked above");
            c.base = base.sha256.clone();
            c.version = base.version;
            c.base_saved = base.saved.clone().map(|at| BaseSaved { base: base.sha256.clone(), at });
            c.refreshed = Some(crate::auth::iso(crate::auth::now()));
            Ok(Ok((entry, c.clone())))
        });
        match r {
            Ok(inner) => inner,
            Err(e) => Err(RemoveError::Failed(e)),
        }
    }
}

#[derive(Debug)]
pub enum RemoveError {
    NotFound(String),
    InUse(String),
    Failed(String),
}

impl std::fmt::Display for RemoveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RemoveError::NotFound(m) | RemoveError::InUse(m) | RemoveError::Failed(m) => f.write_str(m),
        }
    }
}

/// What `gate copy new` asks for.
pub struct NewCopy {
    pub id: Option<String>,
    /// Used (made unique) when `id` is None.
    pub default_id: String,
    pub place: u64,
    pub worktree: Option<PathBuf>,
    pub commit: Option<String>,
    /// The project file to push into the copy when its Studio first connects.
    pub project: Option<PathBuf>,
    /// Who asks (session, agent, card; written as the entry's `madeBy`).
    pub made_by: Option<crate::requester::Requester>,
}

// ---------------------------------------------------------------------------------------------
// Base files

/// Downloads a saved version (or the latest, for None) of a place to a path, and returns the
/// newest version Roblox listed afterwards.
pub type DownloadFn<'a> = dyn Fn(Option<u64>, &Path) -> Result<Option<u64>, DownloadError> + 'a;

/// A place file in the base cache.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Base {
    pub file: PathBuf,
    pub sha256: String,
    /// The saved version it is, when known.
    pub version: Option<u64>,
    /// True when no download was needed.
    pub cached: bool,
    /// ISO time Roblox says `version` was saved, when the caller knows it ([`Copies::create`]
    /// and [`Copies::refresh`] record it as the copy's `baseSaved`).
    pub saved: Option<String>,
}

fn sha256_hex(b: &[u8]) -> String {
    Sha256::digest(b).iter().map(|x| format!("{x:02x}")).collect()
}

impl Copies {
    fn version_index(&self, place: u64) -> BTreeMap<u64, String> {
        std::fs::read(self.bases(place).join("versions.json"))
            .ok()
            .and_then(|b| serde_json::from_slice::<BTreeMap<String, String>>(&b).ok())
            .map(|m| m.into_iter().filter_map(|(k, v)| Some((k.parse().ok()?, v))).collect())
            .unwrap_or_default()
    }

    /// The cached file for `version` of `place`, if it is there and still hashes right.
    fn cached(&self, place: u64, version: u64) -> Option<Base> {
        let sha = self.version_index(place).get(&version)?.clone();
        let file = self.bases(place).join(format!("{sha}.rbxl"));
        let bytes = std::fs::read(&file).ok()?;
        (sha256_hex(&bytes) == sha).then_some(Base { file, sha256: sha, version: Some(version), cached: true, saved: None })
    }

    /// The base for a copy of `place`: `want` (a saved version) or the latest save.
    ///
    /// `latest()` asks Roblox for the newest saved version (None when it doesn't list them);
    /// when that version is cached, nothing is downloaded. Else `download(want, tmp)` writes
    /// the file to `tmp` and returns the newest version Roblox listed after the download; the
    /// file is stored as `<sha256>.rbxl` and, when its version is certain (asked for, or the
    /// latest didn't move during the download), recorded in `versions.json`.
    pub fn ensure_base(
        &self,
        place: u64,
        want: Option<u64>,
        latest: &dyn Fn() -> Option<u64>,
        download: &DownloadFn<'_>,
    ) -> Result<Base, DownloadError> {
        let failed = DownloadError::Failed;
        let before = match want {
            Some(v) => Some(v),
            None => latest(),
        };
        if let Some(b) = before.and_then(|v| self.cached(place, v)) {
            return Ok(b);
        }
        let dir = self.bases(place);
        std::fs::create_dir_all(&dir).map_err(|e| failed(format!("create {}: {e}", dir.display())))?;
        let tmp = dir.join(format!("download.part{}", std::process::id()));
        let after = download(want, &tmp);
        let after = match after {
            Ok(a) => a,
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                return Err(e);
            }
        };
        let bytes = std::fs::read(&tmp).map_err(|e| failed(format!("read {}: {e}", tmp.display())))?;
        let sha = sha256_hex(&bytes);
        let file = dir.join(format!("{sha}.rbxl"));
        if file.exists() {
            let _ = std::fs::remove_file(&tmp);
        } else if let Err(e) = std::fs::rename(&tmp, &file) {
            let _ = std::fs::remove_file(&tmp);
            if !file.exists() {
                return Err(failed(format!("write {}: {e}", file.display())));
            }
        }
        let version = match want {
            Some(v) => Some(v),
            None if before.is_some() && before == after => before,
            None => None,
        };
        if let Some(v) = version {
            let r = self.locked(|| {
                let mut idx: BTreeMap<String, String> =
                    self.version_index(place).into_iter().map(|(k, v)| (k.to_string(), v)).collect();
                idx.insert(v.to_string(), sha.clone());
                write_atomic(&dir.join("versions.json"), &serde_json::to_vec_pretty(&idx).unwrap())
            });
            r.map_err(failed)?;
        }
        Ok(Base { file, sha256: sha, version, cached: false, saved: None })
    }
}

// ---------------------------------------------------------------------------------------------
// Where `gate copy new` runs

/// `git rev-parse --show-toplevel` and `HEAD` of `dir`, or None outside git (or before the
/// first commit, for HEAD).
pub fn worktree_of(dir: &Path) -> (Option<PathBuf>, Option<String>) {
    let git = |args: &[&str]| -> Option<String> {
        let out = std::process::Command::new("git").args(args).current_dir(dir).output().ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string()).filter(|s| !s.is_empty())
    };
    let top = git(&["rev-parse", "--show-toplevel"]).map(PathBuf::from);
    let head = top.as_ref().and_then(|_| git(&["rev-parse", "HEAD"]));
    (top, head)
}

/// Whether a running Studio has `file`, a copy of the gate home `_home`, open: it names `file` (its `gate-<id>.rbxl` name) on its command line. Studio
/// keeps `<file>.lock` while the file is open but leaves it behind when killed, so the lock alone
/// doesn't say the file is in use. The Studio executable is `GATE_STUDIO_EXE`'s file name when
/// set (tests), else `runner::STUDIO_PROCESS` (off Windows a Studio opened from Finder names no
/// file: any real Studio running counts there). When processes can't be listed,
/// the file counts as in use.
#[cfg(not(target_os = "macos"))]
pub fn studio_has_file(_home: &Path, file: &Path) -> bool {
    let fake = std::env::var_os(crate::studios::STUDIO_EXE_ENV)
        .filter(|v| !v.is_empty())
        .and_then(|v| PathBuf::from(v).file_name().map(|n| n.to_string_lossy().into_owned()));
    let Some(name) = file.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()) else { return true };
    #[cfg(windows)]
    {
        let exe = fake.unwrap_or_else(|| crate::runner::STUDIO_PROCESS.to_string());
        match crate::runner::list_processes_named(&exe) {
            Ok(procs) => procs.iter().any(|(_, line)| line.to_ascii_lowercase().contains(&name)),
            Err(_) => true,
        }
    }
    #[cfg(not(windows))]
    {
        let real = fake.is_none();
        let exe = fake.unwrap_or_else(|| crate::runner::STUDIO_PROCESS.to_string());
        match unix_processes() {
            Ok(procs) => procs
                .iter()
                .filter(|(path, _)| Path::new(path).file_name().is_some_and(|n| n.to_string_lossy() == exe))
                .any(|(_, line)| real || line.to_ascii_lowercase().contains(&name)),
            Err(_) => true,
        }
    }
}

/// Whether a running Studio has `file`, a copy of the gate home `home`, open (design
/// `docs/design/mac-studios.md`, section 8). gate's own Studios are known by their records; of
/// the others, one whose command line names the file has it, and so may one that names no place
/// (opened from Finder). What can't be read counts as in use.
#[cfg(target_os = "macos")]
pub fn studio_has_file(home: &Path, file: &Path) -> bool {
    use gate_mac::{record, sys};
    let fake = std::env::var_os(crate::studios::STUDIO_EXE_ENV)
        .filter(|v| !v.is_empty())
        .and_then(|v| PathBuf::from(v).file_name().map(|n| n.to_string_lossy().into_owned()));
    let real = fake.is_none();
    let exe = fake.unwrap_or_else(|| crate::runner::STUDIO_PROCESS.to_string());
    let Some(name) = file.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()) else { return true };
    let (Ok(records), Ok(studios)) = (record::all(&crate::runner::record_dir(home)), sys::list_named(&exe)) else { return true };
    let alive = |id: &record::Id| sys::prove(*id) != record::Verdict::Gone;
    let mut ours = vec![];
    for r in &records {
        // Without a pid yet, the holder that is starting it stands for it.
        let ids: Vec<record::Id> = r.main().or(Some(r.holder)).into_iter().chain(r.children.iter().copied()).filter(alive).collect();
        if !ids.is_empty() && r.file.as_deref().is_some_and(|f| same_path(f, file)) {
            return true;
        }
        ours.extend(ids.iter().map(|i| i.pid));
    }
    studios.iter().filter(|(pid, _)| !ours.contains(pid)).any(|(_, args)| {
        let line = args.join(" ").to_ascii_lowercase();
        line.is_empty() || line.contains(&name) || (real && !line.contains(".rbxl"))
    })
}

#[cfg(target_os = "macos")]
fn same_path(a: &Path, b: &Path) -> bool {
    a == b || matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

/// What a copy's `<file>.lock` says about who has the file. Studio writes the lock when it opens
/// the file and deletes it only on a clean exit, and gate stops Studios by killing them, so a lock
/// can outlive its Studio.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LockState {
    /// No lock file.
    Absent,
    /// A running Studio has the file: why gate thinks so.
    Held(String),
    /// Left by a Studio that is gone: safe to delete, as long as it still holds what was judged.
    Stale(Judged),
    /// gate can't tell: why. Counts as held where a second Studio would start on the file.
    Unsure(String),
}

/// What a [`LockState::Stale`] lock held when gate judged it: its bytes and when it was written.
/// [`clear_stale_lock`] deletes it only while it still holds these.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Judged {
    pub bytes: Vec<u8>,
    pub written: std::time::SystemTime,
}

/// The most a Studio lock file holds (a real one is under 100 bytes).
const MAX_LOCK_BYTES: u64 = 4096;

/// A Studio lock file's first three lines: `<pid>\n<program name>\n<computer name>\n`, then a
/// GUID (the same for every lock, so not used). Anything else is an error.
pub fn parse_lock(bytes: &[u8]) -> Result<(u32, String, String), String> {
    if bytes.len() as u64 > MAX_LOCK_BYTES {
        return Err(format!("it is {} bytes, more than a Studio lock holds", bytes.len()));
    }
    let text = std::str::from_utf8(bytes).map_err(|_| "it isn't text".to_string())?;
    let mut lines = text.lines().map(str::trim);
    let pid = lines.next().filter(|l| !l.is_empty()).ok_or("it is empty")?;
    let pid: u32 = pid.parse().map_err(|_| format!("its first line {pid:?} isn't a process id"))?;
    let name = lines.next().filter(|l| !l.is_empty()).ok_or("it names no program")?;
    let host = lines.next().filter(|l| !l.is_empty()).ok_or("it names no computer")?;
    Ok((pid, name.to_string(), host.to_string()))
}

/// What `file`'s lock says (see [`LockState`]). A Studio that names the file on its command line
/// holds it ([`studio_has_file`]). On Windows the lock's own pid is checked too: [`LockState::Stale`]
/// only when the lock is this computer's and its process is gone, has exited, is another program
/// (the pid was reused), or started after the lock was written. Anything gate can't read is
/// `Unsure`. Off Windows a lock no Studio names is `Unsure` (macOS has `gate_mac::file_lock`).
pub fn lock_state(home: &Path, file: &Path) -> LockState {
    let lock = lock_file(file);
    match std::fs::symlink_metadata(&lock) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return LockState::Absent,
        Err(e) => return LockState::Unsure(format!("couldn't read it: {e}")),
        Ok(_) => {}
    }
    if studio_has_file(home, file) {
        return LockState::Held("a running Studio names the file on its command line".into());
    }
    #[cfg(windows)]
    {
        let fake = std::env::var_os(crate::studios::STUDIO_EXE_ENV)
            .filter(|v| !v.is_empty())
            .and_then(|v| PathBuf::from(v).file_name().map(|n| n.to_string_lossy().into_owned()));
        let exe = fake.unwrap_or_else(|| crate::runner::STUDIO_PROCESS.to_string());
        pid_lock_state(&lock, &exe, &crate::runner::computer_names())
    }
    #[cfg(not(windows))]
    LockState::Unsure("no Studio names the file, and gate checks a lock's process only on Windows".into())
}

/// What the lock of `file` says about other Studios, once the copy's own Studio (a program named
/// `exe`) has ended: that one's lock is [`LockState::Stale`]. Command lines aren't asked.
#[cfg(not(target_os = "macos"))]
pub(crate) fn lock_after(file: &Path, _exe: &str) -> LockState {
    let lock = lock_file(file);
    match std::fs::symlink_metadata(&lock) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => LockState::Absent,
        #[cfg(windows)]
        Ok(_) => pid_lock_state(&lock, _exe, &crate::runner::computer_names()),
        _ => LockState::Unsure("gate couldn't read it".into()),
    }
}

/// The Windows half of [`lock_state`], after the command-line check: the lock's own pid, for a
/// Studio program named `exe` on a computer called one of `hosts`.
#[cfg(windows)]
fn pid_lock_state(lock: &Path, exe: &str, hosts: &[String]) -> LockState {
    use crate::runner::PidProbe;
    let meta = match std::fs::symlink_metadata(lock) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return LockState::Absent,
        Err(e) => return LockState::Unsure(format!("couldn't read it: {e}")),
    };
    if !meta.is_file() {
        return LockState::Unsure("it isn't a plain file".into());
    }
    if meta.len() > MAX_LOCK_BYTES {
        return LockState::Unsure(format!("it is {} bytes, more than a Studio lock holds", meta.len()));
    }
    let Ok(written) = meta.modified() else { return LockState::Unsure("couldn't read when it was written".into()) };
    let bytes = match std::fs::read(lock) {
        Ok(b) => b,
        Err(e) => return LockState::Unsure(format!("couldn't read it: {e}")),
    };
    let (pid, _, host) = match parse_lock(&bytes) {
        Ok(l) => l,
        Err(why) => return LockState::Unsure(format!("it isn't a Studio lock gate can read ({why})")),
    };
    if !hosts.iter().any(|h| h.eq_ignore_ascii_case(&host)) {
        return LockState::Unsure(format!("it was written on computer {host}, not this one"));
    }
    match crate::runner::probe_pid(pid) {
        // gone, or exited: the Studio that wrote it is dead
        PidProbe::Gone | PidProbe::Exited => {}
        PidProbe::Unknown(why) => return LockState::Unsure(why),
        PidProbe::Alive { image, started } => {
            let is_studio = image.file_name().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(exe));
            // Studio starts, then writes its lock: a Studio that started after the lock was
            // written got a reused pid (2 s for the clocks' rounding).
            if is_studio && started <= written + std::time::Duration::from_secs(2) {
                return LockState::Held(format!("Studio pid {pid} is running and wrote it"));
            }
        }
    }
    LockState::Stale(Judged { bytes, written })
}

/// Deletes `file`'s lock when it is [`LockState::Stale`]. Ok when there is no lock (any more);
/// else why it stays, naming the lock and what to do.
pub fn clear_stale_lock(home: &Path, file: &Path) -> Result<(), String> {
    let lock = lock_file(file);
    let why = match lock_state(home, file) {
        LockState::Absent => return Ok(()),
        LockState::Stale(judged) => match delete_if_unchanged(&lock, &judged) {
            Ok(()) => return Ok(()),
            Err(why) => why,
        },
        LockState::Held(why) | LockState::Unsure(why) => why,
    };
    Err(format!(
        "{} stays: {why}. Close that Studio, or delete the lock by hand if you are sure no Studio has the file",
        lock.display()
    ))
}

#[cfg(test)]
type AsideHook = Box<dyn FnOnce(&Path)>;

#[cfg(test)]
thread_local! {
    /// Runs once in [`delete_if_unchanged`] right after the lock is set aside (tests: a Studio
    /// writing meanwhile).
    static AFTER_ASIDE: std::cell::RefCell<Option<AsideHook>> = const { std::cell::RefCell::new(None) };
}

/// Deletes `lock` only if it still holds what was `judged`, as a compare-and-swap: the lock is
/// renamed aside first (one step, so a Studio that writes a new lock meanwhile writes a new
/// file), then the aside file is read. The same as judged: deleted. Otherwise it goes back,
/// only while the lock's path is still free (a Studio may have just opened the file). Ok when the
/// lock is gone already; else why it stays.
fn delete_if_unchanged(lock: &Path, judged: &Judged) -> Result<(), String> {
    let mut aside = lock.as_os_str().to_owned();
    aside.push(format!(".gate-stale-{}", std::process::id()));
    let aside = PathBuf::from(aside);
    match std::fs::rename(lock, &aside) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("it looks stale but couldn't be moved aside to delete it ({e}), so something still has it")),
    }
    #[cfg(test)]
    {
        if let Some(hook) = AFTER_ASIDE.with(|h| h.borrow_mut().take()) {
            hook(&aside);
        }
    }
    let now = std::fs::symlink_metadata(&aside).and_then(|m| Ok((std::fs::read(&aside)?, m.modified()?)));
    if let Ok((bytes, written)) = &now {
        if *bytes == judged.bytes && *written == judged.written {
            return match std::fs::remove_file(&aside) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(format!("it was stale, but {} couldn't be deleted ({e}); delete that file by hand", aside.display())),
            };
        }
    }
    // changed (or unreadable): put it back, never over a lock written meanwhile (a hard link
    // fails when the path is taken)
    let back = match std::fs::hard_link(&aside, lock) {
        Ok(()) => {
            let _ = std::fs::remove_file(&aside);
            String::new()
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => format!(" (a new lock is there now; the old one is kept as {})", aside.display()),
        Err(e) => format!(" (and it couldn't be put back ({e}): it is kept as {}; rename it back by hand)", aside.display()),
    };
    Err(format!("the lock changed while gate checked it, so a Studio may have just opened the file{back}"))
}

/// Every process as (executable path, command line), from `ps`.
#[cfg(not(any(windows, target_os = "macos")))]
fn unix_processes() -> Result<Vec<(String, String)>, String> {
    let ps = |field: &str| -> Result<BTreeMap<u32, String>, String> {
        let out = std::process::Command::new("ps")
            .args(["-axww", "-o", &format!("pid=,{field}=")])
            .output()
            .map_err(|e| format!("ps: {e}"))?;
        if !out.status.success() {
            return Err(format!("ps exited {}", out.status));
        }
        Ok(String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|l| {
                let l = l.trim_start();
                let (pid, rest) = l.split_once(' ')?;
                Some((pid.parse().ok()?, rest.trim().to_string()))
            })
            .collect())
    };
    let comm = ps("comm")?;
    let mut args = ps("args")?;
    Ok(comm.into_iter().map(|(pid, c)| (c, args.remove(&pid).unwrap_or_default())).collect())
}

#[cfg(test)]
fn tests_tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("gate-copies-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn tmp(name: &str) -> PathBuf {
        super::tests_tmp(name)
    }

    #[test]
    fn id_rules() {
        for ok in ["a", "boxes-7", "x1", "con1", "com", "a-b-c", &"a".repeat(40)] {
            assert!(check_id(ok).is_ok(), "{ok}");
        }
        for bad in ["", "-a", "a-", "Boxes", "a_b", "a b", "a.b", "con", "nul", "com1", "lpt9", &"a".repeat(41), "é"] {
            assert!(check_id(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn sanitize_and_unique() {
        assert_eq!(sanitize_id("MyGame-Boxes_7"), "mygame-boxes-7");
        assert_eq!(sanitize_id("  --weird!!name--  "), "weird-name");
        assert_eq!(sanitize_id("___"), "copy");
        assert_eq!(sanitize_id("CON"), "copy");
        assert_eq!(sanitize_id("日本"), "copy");
        assert!(sanitize_id(&"ab-".repeat(30)).len() <= MAX_ID - 4);
        assert!(check_id(&sanitize_id(&"ab-".repeat(30))).is_ok());
        let taken = |id: &str| ["x", "x-2"].contains(&id);
        assert_eq!(unique_id("x", &taken), "x-3");
        assert_eq!(unique_id("y", &taken), "y");
    }

    #[test]
    fn user_copies_never_get_a_test_place_id() {
        assert_eq!(user_copy_base("boxes-7"), "boxes-7");
        assert_eq!(user_copy_base("test"), "copy-test");
        assert_eq!(user_copy_base("test-ui"), "copy-test-ui");
        assert_eq!(user_copy_base("testing"), "testing");
        let long = user_copy_base(&format!("test-{}", "a".repeat(40)));
        assert!(check_id(&long).is_ok() && !is_test_id(&long), "{long}");
        // `test` taken: the next one is never `test-2`
        assert!(!is_test_id(&unique_id(&user_copy_base("test"), &|id| id == "copy-test")));
    }

    #[test]
    fn registry_round_trip_keeps_unknown_fields_and_states() {
        let home = tmp("reg");
        let c = Copies::new(&home);
        assert_eq!(c.load().unwrap(), Registry::default());
        std::fs::write(
            c.registry_file(),
            r#"{"future": 1, "copies": [{"id": "a", "file": "f", "sourcePlace": 5, "version": null, "base": "s",
                 "worktree": null, "commit": null, "created": "t", "laterField": [1]}]}"#,
        )
        .unwrap();
        let reg = c.load().unwrap();
        assert_eq!(reg.get("a").unwrap().state, CopyState::Down);
        c.set_state("a", CopyState::Up, Some(42)).unwrap();
        let again = c.get("a").unwrap().unwrap();
        assert_eq!((again.state, again.pid), (CopyState::Up, Some(42)));
        let raw: Value = serde_json::from_slice(&std::fs::read(c.registry_file()).unwrap()).unwrap();
        assert_eq!(raw["future"], 1);
        assert_eq!(raw["copies"][0]["laterField"][0], 1);
        assert_eq!(raw["copies"][0]["state"], "up");
        assert!(c.set_state("nope", CopyState::Up, None).is_err());
        std::fs::write(c.registry_file(), "{bad").unwrap();
        assert!(c.load().unwrap_err().contains("isn't valid"));
        let _ = std::fs::remove_dir_all(&home);
    }

    /// `CopyEntry` as gate 1.7 has it: no `tested`, `baseSaved` or `studio`.
    #[derive(Serialize, Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct OlderEntry {
        id: String,
        file: PathBuf,
        source_place: u64,
        version: Option<u64>,
        base: String,
        worktree: Option<PathBuf>,
        commit: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project: Option<PathBuf>,
        created: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        refreshed: Option<String>,
        #[serde(default)]
        state: CopyState,
        #[serde(default)]
        pid: Option<u32>,
        #[serde(flatten)]
        extra: Map<String, Value>,
    }

    #[derive(Serialize, Deserialize)]
    struct OlderRegistry {
        #[serde(default)]
        copies: Vec<OlderEntry>,
        #[serde(flatten)]
        extra: Map<String, Value>,
    }

    fn entry_with_new_fields(home: &Path) -> CopyEntry {
        serde_json::from_value(serde_json::json!({
            "id": "a", "file": home.join("gate-a.rbxl"), "sourcePlace": 5, "version": 18, "base": "s1",
            "worktree": null, "commit": "c0", "created": "2026-12-01T00:00:00Z",
            "tested": {"commit": "c1", "dirty": true, "passed": true, "at": "2026-12-02T00:00:00Z", "in": "copy"},
            "baseSaved": {"base": "s1", "at": "2026-12-01T00:00:00Z"},
            "studio": {"version": "0.700.0.123", "at": "2026-12-02T00:00:00Z"},
        }))
        .unwrap()
    }

    #[test]
    fn stale_copy_fields_survive_a_rewrite_by_an_older_gate() {
        let home = tmp("older-rewrite");
        let c = Copies::new(&home);
        let ours = entry_with_new_fields(&home);
        c.update(|reg| {
            reg.copies.push(ours.clone());
            Ok(())
        })
        .unwrap();
        // an older gate's read-modify-write (its set_state), through its own struct
        let mut older: OlderRegistry = serde_json::from_slice(&std::fs::read(c.registry_file()).unwrap()).unwrap();
        older.copies[0].state = CopyState::Up;
        older.copies[0].pid = Some(9);
        write_atomic(&c.registry_file(), &serde_json::to_vec_pretty(&older).unwrap()).unwrap();
        let back = c.get("a").unwrap().unwrap();
        assert_eq!((back.state, back.pid), (CopyState::Up, Some(9)));
        assert_eq!((&back.tested, &back.base_saved, &back.studio), (&ours.tested, &ours.base_saved, &ours.studio));
        assert!(back.extra.is_empty(), "the new fields are typed again, not left in extra: {:?}", back.extra);
        assert_eq!(back.behind_secs(crate::auth::parse_iso("2026-12-01T01:00:00Z").unwrap()), Some(3600));

        // an older gate's refresh moves the base and carries baseSaved over as it was: its save
        // time is then for another base, and behindSecs is unknown rather than wrong
        let mut older: OlderRegistry = serde_json::from_slice(&std::fs::read(c.registry_file()).unwrap()).unwrap();
        older.copies[0].base = "s2".into();
        older.copies[0].version = Some(19);
        write_atomic(&c.registry_file(), &serde_json::to_vec_pretty(&older).unwrap()).unwrap();
        let back = c.get("a").unwrap().unwrap();
        assert_eq!(back.base_saved, ours.base_saved);
        assert_eq!(back.behind_secs(crate::auth::now()), None);
        assert_eq!(copy_json(&back)["behindSecs"], Value::Null);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn an_entry_without_stale_copy_fields_writes_none_and_records_them() {
        let home = tmp("new-fields");
        let c = Copies::new(&home);
        std::fs::write(
            c.registry_file(),
            r#"{"copies": [{"id": "a", "file": "f", "sourcePlace": 5, "version": null, "base": "s",
                 "worktree": null, "commit": null, "created": "t"}]}"#,
        )
        .unwrap();
        c.set_state("a", CopyState::Up, None).unwrap();
        let raw: Value = serde_json::from_slice(&std::fs::read(c.registry_file()).unwrap()).unwrap();
        for k in ["tested", "baseSaved", "studio"] {
            assert!(raw["copies"][0].get(k).is_none(), "{k} written for an entry that has none");
        }
        let t = Tested { commit: "c1".into(), dirty: false, passed: false, at: "2026-12-02T00:00:00Z".into(), ran_in: "place".into(), partial: false };
        assert_eq!(c.record_tested(&["a".into(), "gone".into()], &t).unwrap(), vec!["a".to_string()]);
        assert_eq!(c.get("a").unwrap().unwrap().tested, Some(t.clone()));
        // a partial pass at the same commit says less than the whole run: kept as it is; at
        // another commit, or failed, it is the news
        let part = Tested { passed: true, partial: true, ..t.clone() };
        assert!(c.record_tested(&["a".into()], &part).unwrap().is_empty());
        assert_eq!(c.get("a").unwrap().unwrap().tested, Some(t.clone()));
        for news in [Tested { passed: false, ..part.clone() }, Tested { commit: "c2".into(), ..part }] {
            c.record_tested(&["a".into()], &t).unwrap();
            assert_eq!(c.record_tested(&["a".into()], &news).unwrap(), vec!["a".to_string()]);
            assert_eq!(c.get("a").unwrap().unwrap().tested, Some(news));
        }
        c.record_tested(&["a".into()], &t).unwrap();
        assert!(c.set_studio_version("a", "0.700.0.1").unwrap());
        assert!(!c.set_studio_version("a", "0.700.0.1").unwrap(), "the same version again writes nothing");
        assert!(c.set_studio_version("a", "0.701.0.2").unwrap());
        assert!(!c.set_studio_version("gone", "0.701.0.2").unwrap());
        assert_eq!(c.get("a").unwrap().unwrap().studio.unwrap().version, "0.701.0.2");
        let raw: Value = serde_json::from_slice(&std::fs::read(c.registry_file()).unwrap()).unwrap();
        assert_eq!(raw["copies"][0]["tested"]["in"], "place");
        assert_eq!(raw["copies"][0]["studio"]["version"], "0.701.0.2");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn create_and_refresh_record_the_bases_save_time() {
        let home = tmp("base-saved");
        let c = Copies::new(&home);
        let base = |name: &str, saved: Option<&str>| {
            let file = home.join(name);
            std::fs::write(&file, crate::testrun::TEMPLATE).unwrap();
            Base { file, sha256: name.repeat(64)[..64].to_string(), version: Some(3), cached: false, saved: saved.map(String::from) }
        };
        let old = base("a", Some("2026-12-01T00:00:00Z"));
        let req = NewCopy { id: Some("c".into()), default_id: "c".into(), place: 1, worktree: None, commit: None, project: None, made_by: None };
        let e = c.create(&req, &old).unwrap();
        assert_eq!(e.base_saved, Some(BaseSaved { base: old.sha256.clone(), at: "2026-12-01T00:00:00Z".into() }));
        assert_eq!(e.behind_secs(crate::auth::parse_iso("2026-12-01T00:10:00Z").unwrap()), Some(600));
        // a refresh to a base with no known save time drops the old one rather than keep it wrong
        let unknown = base("b", None);
        let marked = Copies::marked_base("c", 1, &unknown, false).unwrap();
        let (_, after) = c.refresh("c", &unknown, 1, &marked).unwrap();
        assert_eq!((&after.base_saved, after.behind_secs(crate::auth::now())), (&None, None));
        // a later refresh that finds the copy already on that save records its time once
        assert!(c.note_base_saved("c", &unknown.sha256, "2026-12-02T00:00:00Z").unwrap());
        assert!(!c.note_base_saved("c", &unknown.sha256, "2026-12-03T00:00:00Z").unwrap(), "already known");
        assert!(!c.note_base_saved("c", &old.sha256, "2026-12-03T00:00:00Z").unwrap(), "not the copy's base");
        assert_eq!(c.get("c").unwrap().unwrap().base_saved.unwrap().at, "2026-12-02T00:00:00Z");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn concurrent_updates_all_land() {
        let home = tmp("conc");
        let threads: Vec<_> = (0..8)
            .map(|n| {
                let home = home.clone();
                std::thread::spawn(move || {
                    let c = Copies::new(&home);
                    c.update(|reg| {
                        let mut e: CopyEntry = serde_json::from_value(serde_json::json!({"id": format!("c{n}"), "file": "f",
                            "sourcePlace": 1, "version": null, "base": "s", "worktree": null, "commit": null, "created": "t"}))
                        .unwrap();
                        e.pid = Some(n);
                        reg.copies.push(e);
                        Ok(())
                    })
                    .unwrap()
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        assert_eq!(Copies::new(&home).load().unwrap().copies.len(), 8);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn base_cache_skips_download_when_latest_is_cached() {
        let home = tmp("cache");
        let c = Copies::new(&home);
        let downloads = Cell::new(0);
        let latest = Cell::new(Some(7u64));
        let content = Cell::new(b"<roblox! v7".as_slice());
        let dl = |want: Option<u64>, tmp: &Path| -> Result<Option<u64>, DownloadError> {
            downloads.set(downloads.get() + 1);
            assert!(want.is_none() || want == Some(3));
            std::fs::write(tmp, content.get()).unwrap();
            Ok(latest.get())
        };
        let lt = || latest.get();
        let a = c.ensure_base(9, None, &lt, &dl).unwrap();
        assert_eq!((a.version, a.cached, downloads.get()), (Some(7), false, 1));
        assert_eq!(a.file, c.bases(9).join(format!("{}.rbxl", a.sha256)));
        let b = c.ensure_base(9, None, &lt, &dl).unwrap();
        assert_eq!((b.cached, downloads.get()), (true, 1));
        assert_eq!(b.file, a.file);
        // a new save downloads again
        latest.set(Some(8));
        content.set(b"<roblox! v8");
        let d = c.ensure_base(9, None, &lt, &dl).unwrap();
        assert_eq!((d.version, d.cached, downloads.get()), (Some(8), false, 2));
        assert_ne!(d.sha256, a.sha256);
        // a corrupted cache file is fetched again
        std::fs::write(&d.file, b"junk").unwrap();
        let e = c.ensure_base(9, None, &lt, &dl).unwrap();
        assert_eq!((e.cached, downloads.get()), (false, 3));
        // versions not listed: always downloads, version unknown, same content shares the file
        latest.set(None);
        let f = c.ensure_base(9, None, &lt, &dl).unwrap();
        assert_eq!((f.version, f.cached, downloads.get()), (None, false, 4));
        assert_eq!(f.file, e.file);
        // an asked-for version is recorded and reused
        content.set(b"<roblox! v3");
        let g = c.ensure_base(9, Some(3), &lt, &dl).unwrap();
        assert_eq!((g.version, g.cached), (Some(3), false));
        let h = c.ensure_base(9, Some(3), &lt, &dl).unwrap();
        assert_eq!((h.cached, downloads.get()), (true, 5));
        // a failed download leaves no temp file
        let bad = |_: Option<u64>, tmp: &Path| -> Result<Option<u64>, DownloadError> {
            std::fs::write(tmp, b"x").unwrap();
            Err(DownloadError::Denied { status: 403, message: "no".into() })
        };
        assert!(matches!(c.ensure_base(9, Some(99), &lt, &bad), Err(DownloadError::Denied { .. })));
        let leftovers = std::fs::read_dir(c.bases(9)).unwrap().filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().contains("part")).count();
        assert_eq!(leftovers, 0);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn latest_moving_during_download_records_no_version() {
        let home = tmp("moving");
        let c = Copies::new(&home);
        let dl = |_: Option<u64>, tmp: &Path| -> Result<Option<u64>, DownloadError> {
            std::fs::write(tmp, b"<roblox! x").unwrap();
            Ok(Some(6))
        };
        let b = c.ensure_base(1, None, &|| Some(5), &dl).unwrap();
        assert_eq!(b.version, None);
        assert!(c.version_index(1).is_empty());
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn lock_parse_reads_pid_name_and_host() {
        let real = b"74296\nRobloxStudioBeta\nDESKTOP-STEPHEN\nd7bf6215-0000-4000-8000-000000000000\n\n";
        assert_eq!(parse_lock(real).unwrap(), (74296, "RobloxStudioBeta".to_string(), "DESKTOP-STEPHEN".to_string()));
        assert_eq!(parse_lock(b"7\r\nRobloxStudioBeta\r\nPC\r\n").unwrap().0, 7, "CRLF lines read too");
        for bad in [&b""[..], b"\n\n", b"x\nRobloxStudioBeta\nPC\n", b"-1\nRobloxStudioBeta\nPC\n", b"5\n", b"5\nRobloxStudioBeta\n", b"\xff\xfe"] {
            assert!(parse_lock(bad).is_err(), "{bad:?}");
        }
        let mut big = b"5\nRobloxStudioBeta\nPC\n".to_vec();
        big.resize(MAX_LOCK_BYTES as usize + 1, b'x');
        assert!(parse_lock(&big).is_err());
        // the same through the file: Unsure, never Stale
        #[cfg(windows)]
        {
            let dir = tmp("lockparse");
            let lock = dir.join("gate-x.rbxl.lock");
            for bad in [&b""[..], b"x\nRobloxStudioBeta\nPC\n", &big[..]] {
                std::fs::write(&lock, bad).unwrap();
                assert!(matches!(pid_lock_state(&lock, "RobloxStudioBeta.exe", &crate::runner::computer_names()), LockState::Unsure(_)), "{:?}", &bad[..bad.len().min(20)]);
            }
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    // The Windows lock checks with real processes: `ping` to 127.0.0.1 stands in for a Studio (no
    // window, no sound, nothing outside this PC), its program name passed as the Studio's.

    #[cfg(windows)]
    const PING: &str = "PING.EXE";

    #[cfg(windows)]
    fn spawn(count: &str) -> std::process::Child {
        use std::os::windows::process::CommandExt;
        use std::process::{Command, Stdio};
        Command::new("ping")
            .args(["-n", count, "127.0.0.1"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
            .spawn()
            .unwrap()
    }

    #[cfg(windows)]
    fn host() -> String {
        crate::runner::computer_names().into_iter().next().expect("this computer's name")
    }

    #[cfg(windows)]
    fn write_lock(dir: &Path, pid: u32, host: &str) -> PathBuf {
        let lock = dir.join("gate-x.rbxl.lock");
        std::fs::write(&lock, format!("{pid}\nRobloxStudioBeta\n{host}\nd7bf6215-0000-4000-8000-000000000000\n\n")).unwrap();
        lock
    }

    #[cfg(windows)]
    fn state(lock: &Path) -> LockState {
        pid_lock_state(lock, PING, &crate::runner::computer_names())
    }

    #[cfg(windows)]
    #[test]
    fn a_lock_whose_pid_is_dead_is_cleared() {
        let dir = tmp("lockdead");
        let mut child = spawn("1");
        let pid = child.id();
        child.wait().unwrap();
        drop(child); // the last handle: the pid is free
        let lock = write_lock(&dir, pid, &host());
        assert!(matches!(state(&lock), LockState::Stale(_)));
        let file = dir.join("gate-x.rbxl");
        assert_eq!(clear_stale_lock(&dir, &file), Ok(()));
        assert!(!lock.exists());
        assert_eq!(lock_state(&dir, &file), LockState::Absent);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn a_lock_that_changes_while_judged_is_kept() {
        let dir = tmp("lockchanged");
        let mut child = spawn("1");
        let pid = child.id();
        child.wait().unwrap();
        drop(child);
        let lock = write_lock(&dir, pid, &host());
        let LockState::Stale(judged) = state(&lock) else { panic!("not stale") };
        // a Studio opens the file between the verdict and the delete: a new lock, its own pid
        let fresh = format!("{}\nRobloxStudioBeta\n{}\nd7bf6215-0000-4000-8000-000000000000\n\n", std::process::id(), host());
        std::fs::write(&lock, &fresh).unwrap();
        let err = delete_if_unchanged(&lock, &judged).unwrap_err();
        assert!(err.contains("changed while gate checked it"), "{err}");
        assert_eq!(std::fs::read_to_string(&lock).unwrap(), fresh, "the new lock is back in place");
        let left: Vec<_> = std::fs::read_dir(&dir).unwrap().filter_map(|e| e.ok()).map(|e| e.file_name()).collect();
        assert_eq!(left.len(), 1, "nothing set aside stays: {left:?}");
        // the same bytes written again (a new mtime): still not what was judged
        let f = std::fs::File::options().write(true).open(&lock).unwrap();
        f.set_modified(judged.written + std::time::Duration::from_secs(5)).unwrap();
        drop(f);
        let same_bytes = Judged { bytes: std::fs::read(&lock).unwrap(), written: judged.written };
        assert!(delete_if_unchanged(&lock, &same_bytes).is_err());
        assert!(lock.exists());
        // a Studio rewrites the lock while it is aside, and another writes a new one at its path:
        // the new one is never overwritten, the changed one is kept aside
        let LockState::Stale(judged) = ({
            write_lock(&dir, pid, &host());
            state(&lock)
        }) else {
            panic!("not stale")
        };
        let (l2, f2) = (lock.clone(), fresh.clone());
        AFTER_ASIDE.with(|h| {
            *h.borrow_mut() = Some(Box::new(move |aside: &Path| {
                std::fs::write(aside, "changed").unwrap();
                std::fs::write(&l2, &f2).unwrap();
            }))
        });
        let err = delete_if_unchanged(&lock, &judged).unwrap_err();
        assert!(err.contains("changed while gate checked it") && err.contains("a new lock is there now"), "{err}");
        assert_eq!(std::fs::read_to_string(&lock).unwrap(), fresh);
        let aside = PathBuf::from(format!("{}.gate-stale-{}", lock.display(), std::process::id()));
        assert_eq!(std::fs::read_to_string(&aside).unwrap(), "changed");
        std::fs::remove_file(&aside).unwrap();
        // the whole clear: a Studio writes the lock between gate's verdict and its delete
        write_lock(&dir, pid, &host());
        AFTER_ASIDE.with(|h| *h.borrow_mut() = Some(Box::new(|aside: &Path| std::fs::write(aside, "opened").unwrap())));
        let err = clear_stale_lock(&dir, &dir.join("gate-x.rbxl")).unwrap_err();
        assert!(err.contains("stays: the lock changed while gate checked it") && err.contains("by hand"), "{err}");
        assert_eq!(std::fs::read_to_string(&lock).unwrap(), "opened", "put back");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        // unchanged: deleted, nothing set aside left
        let LockState::Stale(judged) = ({
            write_lock(&dir, pid, &host());
            state(&lock)
        }) else {
            panic!("not stale")
        };
        assert_eq!(delete_if_unchanged(&lock, &judged), Ok(()));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn a_lock_whose_process_exited_but_is_still_open_counts_dead() {
        let dir = tmp("lockexited");
        let mut child = spawn("1");
        child.wait().unwrap();
        // `child` still holds its handle, so the process object (and pid) lives on, exited
        let lock = write_lock(&dir, child.id(), &host());
        assert!(matches!(state(&lock), LockState::Stale(_)));
        drop(child);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn a_lock_from_another_host_is_kept() {
        let dir = tmp("lockhost");
        let lock = write_lock(&dir, std::process::id(), "SOME-OTHER-PC-0");
        assert!(matches!(state(&lock), LockState::Unsure(why) if why.contains("SOME-OTHER-PC-0")));
        let file = dir.join("gate-x.rbxl");
        let err = clear_stale_lock(&dir, &file).unwrap_err();
        assert!(err.contains("SOME-OTHER-PC-0") && err.contains("by hand"), "{err}");
        assert!(lock.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn a_lock_whose_pid_is_another_exe_is_cleared() {
        let dir = tmp("lockother");
        // this test program is no Studio: the pid was reused
        let lock = write_lock(&dir, std::process::id(), &host());
        assert!(matches!(state(&lock), LockState::Stale(_)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn a_lock_whose_studio_started_after_it_is_cleared() {
        let dir = tmp("lockafter");
        let mut child = spawn("60");
        let lock = write_lock(&dir, child.id(), &host());
        let started = crate::runner::process_created(child.id()).unwrap();
        let f = std::fs::File::options().write(true).open(&lock).unwrap();
        f.set_modified(started - std::time::Duration::from_secs(60)).unwrap();
        drop(f);
        assert!(matches!(state(&lock), LockState::Stale(_)));
        let _ = child.kill();
        let _ = child.wait();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn a_lock_naming_a_live_studio_started_before_it_is_held() {
        let dir = tmp("lockheld");
        let mut child = spawn("60");
        let lock = write_lock(&dir, child.id(), &host());
        let s = state(&lock);
        assert!(matches!(&s, LockState::Held(why) if why.contains(&child.id().to_string())), "{s:?}");
        // the same pid read as another program's: stale
        assert!(matches!(pid_lock_state(&lock, "RobloxStudioBeta.exe", &crate::runner::computer_names()), LockState::Stale(_)));
        let _ = child.kill();
        let _ = child.wait();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

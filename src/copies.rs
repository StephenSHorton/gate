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
    #[serde(default)]
    pub state: CopyState,
    #[serde(default)]
    pub pid: Option<u32>,
    /// Fields a newer gate wrote, kept when this one rewrites the registry.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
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
}

/// The file name of copy `id`, `gate-<id>.rbxl`: what Studio MCP lists for its Studio.
pub fn studio_name(id: &str) -> String {
    format!("gate-{id}.rbxl")
}

/// A path as people read it (no `\\?\` prefix).
pub fn display_path(p: &Path) -> String {
    p.to_string_lossy().trim_start_matches(r"\\?\").to_string()
}

/// A copy as `gate copy list --json` shows it: the registry fields plus `studioName`.
pub fn copy_json(c: &CopyEntry) -> Value {
    let mut v = serde_json::to_value(c).unwrap_or_default();
    v["file"] = Value::from(display_path(&c.file));
    v["worktree"] = c.worktree.as_deref().map(display_path).map(Value::from).unwrap_or(Value::Null);
    v["studioName"] = Value::from(c.studio_name());
    v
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
        Copies { home: home.to_path_buf() }
    }

    /// The registry under `~/.gate`.
    pub fn open() -> Result<Copies, String> {
        crate::auth::gate_dir().map(|h| Copies::new(&h)).ok_or_else(|| "can't find your home folder (USERPROFILE/HOME isn't set)".to_string())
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

    /// Ids in use: registered, or a folder left in `~/.gate/copies`.
    fn taken(&self, reg: &Registry, id: &str) -> bool {
        reg.get(id).is_some() || self.dir(id).exists()
    }

    /// Makes a copy of `base` (already downloaded and verified) with the marker, and registers
    /// it. `id`: the one asked for (refused if taken), else `default_id` made unique.
    pub fn create(&self, req: &NewCopy, base: &Base) -> Result<CopyEntry, String> {
        let bytes = std::fs::read(&base.file).map_err(|e| format!("read {}: {e}", base.file.display()))?;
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
                state: CopyState::Down,
                pid: None,
                extra: Map::new(),
            };
            reg.copies.push(entry.clone());
            Ok(entry)
        })
    }

    /// Deletes a copy's files and its registry entry. Refused while Studio holds the file
    /// (`<file>.lock` exists).
    pub fn remove(&self, id: &str) -> Result<CopyEntry, RemoveError> {
        let r = self.update(|reg| {
            let Some(entry) = reg.get(id).cloned() else {
                return Ok(Err(RemoveError::NotFound(format!("no copy {id}. gate copy list shows the copies there are"))));
            };
            if entry.lock_file().exists() && studio_has_file(&self.home, &entry.file) {
                return Ok(Err(RemoveError::InUse(format!(
                    "a Studio still has {} open ({} exists). Close that Studio (one gate didn't start; gate copy rm stops gate's own through serve), then run gate copy rm {id} again",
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
        (sha256_hex(&bytes) == sha).then_some(Base { file, sha256: sha, version: Some(version), cached: true })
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
        Ok(Base { file, sha256: sha, version, cached: false })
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
mod tests {
    use super::*;
    use std::cell::Cell;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("gate-copies-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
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
}

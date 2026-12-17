//! File association (design section 2): `--register [--places] [--take]`, `--unregister`,
//! `--status` on Windows; a Mac has its own store and rules in [`crate::assoc_mac`].
//!
//! Everything goes through [`AssocStore`]: get/set/delete a value under a key relative to the
//! classes root (`HKCU\Software\Classes` for real), plus two read-only lookups (the
//! machine-wide default, `HKLM\Software\Classes\<ext>`, and Explorer's `UserChoice` /
//! `UserChoiceLatest` under `FileExts`). Tests use [`MemStore`], and the one real-registry
//! test a [`RegStore::scratch`] root under `HKCU\Software\GateViewTest\<random>` that it
//! deletes. No test ever touches `Software\Classes` or `FileExts` on this PC, and no test calls
//! [`run`] (it reads and writes the real registry and `~/.gate`).
//!
//! Decisions where the design left room:
//! - A model extension held by another app (`(Default)` in HKCU or HKLM names another ProgID)
//!   without `--take`: everything else is still written (the ProgID, "Open with", the
//!   right-click verb), the default is skipped and listed in `heldBy`, and the exit code is
//!   2 (refused), with the report as the JSON. `--take` then takes the default too.
//! - Places never get a default without `--places --take` in that same call (an earlier
//!   `--places` alone doesn't make a later `--take` take them); Studio holding them is not a
//!   refusal (that's the design: "Open with" is their route).
//! - The bookkeeping (`~/.gate/view-assoc.json`) lists every value gate wrote, every key
//!   it created, and the previous `(Default)` of every extension it took. A re-register keeps
//!   the first `previous`.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::cli::{Args, Failure, Mode, EXIT_OK, EXIT_REFUSED};

pub const MODEL_PROGID: &str = "Gate.Model";
pub const PLACE_PROGID: &str = "Gate.Place";
pub const MODEL_EXTS: [&str; 2] = [".rbxm", ".rbxmx"];
pub const PLACE_EXTS: [&str; 2] = [".rbxl", ".rbxlx"];
/// The `Applications\<exe>` key and the right-click verb's key name.
pub const EXE_NAME: &str = "gate-view.exe";
const VERB: &str = "gate-view";

/// A registry value as gate writes them: a string, or `REG_NONE` with empty data.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RegValue {
    Sz(String),
    None,
}

impl RegValue {
    fn sz(s: impl Into<String>) -> RegValue {
        RegValue::Sz(s.into())
    }
    fn as_str(&self) -> Option<&str> {
        match self {
            RegValue::Sz(s) => Some(s),
            RegValue::None => None,
        }
    }
}

/// Where the association lives. Keys are relative to the classes root, `\`-separated; a
/// value name `""` is the key's `(Default)`.
pub trait AssocStore {
    fn get(&self, key: &str, name: &str) -> Result<Option<RegValue>, String>;
    fn key_exists(&self, key: &str) -> Result<bool, String>;
    /// Sets a value, creating the key and its parents.
    fn set(&mut self, key: &str, name: &str, value: &RegValue) -> Result<(), String>;
    fn delete_value(&mut self, key: &str, name: &str) -> Result<(), String>;
    /// Deletes `key` when it holds no values and no subkeys; `Ok(true)` when it did.
    fn delete_key_if_empty(&mut self, key: &str) -> Result<bool, String>;
    /// `(Default)` of `<ext>` in the machine-wide classes (HKLM), read only.
    fn machine_default(&self, ext: &str) -> Result<Option<String>, String>;
    /// Explorer's per-user choices for `ext`, read only: `(which key, ProgId)`, which key
    /// being `UserChoice` or `UserChoiceLatest`.
    fn user_choices(&self, ext: &str) -> Result<Vec<(String, String)>, String>;
    /// Tells Explorer associations changed (`SHChangeNotify`); stores for tests do nothing.
    fn notify(&mut self) {}
}

fn norm(key: &str) -> String {
    key.trim_matches('\\').to_ascii_lowercase()
}

/// An in-memory registry for tests (keys and names compare case-insensitively, as Windows).
#[derive(Debug, Default, Clone)]
pub struct MemStore {
    keys: std::collections::BTreeMap<String, std::collections::BTreeMap<String, RegValue>>,
    pub machine: std::collections::BTreeMap<String, String>,
    pub choices: std::collections::BTreeMap<String, Vec<(String, String)>>,
    pub notified: u32,
}

impl MemStore {
    pub fn new() -> MemStore {
        MemStore::default()
    }
    /// Every key, for tests that check nothing was left behind.
    pub fn key_names(&self) -> Vec<String> {
        self.keys.keys().cloned().collect()
    }
}

impl AssocStore for MemStore {
    fn get(&self, key: &str, name: &str) -> Result<Option<RegValue>, String> {
        Ok(self.keys.get(&norm(key)).and_then(|v| v.get(&name.to_ascii_lowercase())).cloned())
    }
    fn key_exists(&self, key: &str) -> Result<bool, String> {
        Ok(self.keys.contains_key(&norm(key)))
    }
    fn set(&mut self, key: &str, name: &str, value: &RegValue) -> Result<(), String> {
        let k = norm(key);
        let parts: Vec<&str> = k.split('\\').collect();
        for i in 1..=parts.len() {
            self.keys.entry(parts[..i].join("\\")).or_default();
        }
        self.keys.get_mut(&k).expect("made").insert(name.to_ascii_lowercase(), value.clone());
        Ok(())
    }
    fn delete_value(&mut self, key: &str, name: &str) -> Result<(), String> {
        if let Some(v) = self.keys.get_mut(&norm(key)) {
            v.remove(&name.to_ascii_lowercase());
        }
        Ok(())
    }
    fn delete_key_if_empty(&mut self, key: &str) -> Result<bool, String> {
        let k = norm(key);
        let prefix = format!("{k}\\");
        let has_sub = self.keys.keys().any(|o| o.starts_with(&prefix));
        match self.keys.get(&k) {
            Some(v) if v.is_empty() && !has_sub => {
                self.keys.remove(&k);
                Ok(true)
            }
            _ => Ok(false),
        }
    }
    fn machine_default(&self, ext: &str) -> Result<Option<String>, String> {
        Ok(self.machine.get(&ext.to_ascii_lowercase()).cloned())
    }
    fn user_choices(&self, ext: &str) -> Result<Vec<(String, String)>, String> {
        Ok(self.choices.get(&ext.to_ascii_lowercase()).cloned().unwrap_or_default())
    }
    fn notify(&mut self) {
        self.notified += 1;
    }
}

/// What gate wrote, so `--unregister` removes exactly that (`~/.gate/view-assoc.json`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Book {
    pub exe: String,
    pub places: bool,
    pub values: Vec<BookValue>,
    /// Keys that didn't exist before gate wrote under them (deepest removed first).
    pub created_keys: Vec<String>,
    pub taken: Vec<Taken>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BookValue {
    pub key: String,
    pub name: String,
    pub value: RegValue,
}

/// An extension's `(Default)` that `--take` replaced, and what it was.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Taken {
    pub ext: String,
    pub progid: String,
    pub previous: Option<String>,
}

/// `"<exe>" "%1"`.
pub fn open_command(exe: &str) -> String {
    format!("\"{exe}\" \"%1\"")
}

/// The exe path a command or icon value names (the first quoted part).
pub fn exe_of_command(cmd: &str) -> Option<String> {
    let rest = cmd.trim().strip_prefix('"')?;
    Some(rest[..rest.find('"')?].to_string())
}

/// `\\?\C:\...` -> `C:\...` (canonicalize's form, which Explorer doesn't want).
pub fn plain_path(p: &Path) -> String {
    let s = p.display().to_string();
    s.strip_prefix(r"\\?\").map(str::to_string).unwrap_or(s)
}

fn progid_values(progid: &str, friendly: &str, exe: &str) -> Vec<BookValue> {
    let v = |key: String, name: &str, value: RegValue| BookValue { key, name: name.into(), value };
    vec![
        v(progid.into(), "", RegValue::sz(friendly)),
        v(progid.into(), "FriendlyTypeName", RegValue::sz(friendly)),
        v(format!("{progid}\\DefaultIcon"), "", RegValue::sz(format!("\"{exe}\",0"))),
        v(format!("{progid}\\shell\\open\\command"), "", RegValue::sz(open_command(exe))),
    ]
}

/// Every value `--register` writes, defaults aside (design section 2's table).
pub fn wanted_values(exe: &str, places: bool) -> Vec<BookValue> {
    let mut out = progid_values(MODEL_PROGID, "Roblox model (gate)", exe);
    if places {
        out.extend(progid_values(PLACE_PROGID, "Roblox place (gate)", exe));
    }
    let mut exts: Vec<(&str, &str)> = MODEL_EXTS.iter().map(|e| (*e, MODEL_PROGID)).collect();
    if places {
        exts.extend(PLACE_EXTS.iter().map(|e| (*e, PLACE_PROGID)));
    }
    for (ext, progid) in &exts {
        out.push(BookValue { key: format!("{ext}\\OpenWithProgids"), name: (*progid).into(), value: RegValue::None });
    }
    for (ext, _) in &exts {
        out.push(BookValue { key: format!("Applications\\{EXE_NAME}\\SupportedTypes"), name: (*ext).into(), value: RegValue::None });
    }
    for (ext, _) in &exts {
        let verb = format!("SystemFileAssociations\\{ext}\\shell\\{VERB}");
        out.push(BookValue { key: verb.clone(), name: String::new(), value: RegValue::sz("View in gate") });
        out.push(BookValue { key: format!("{verb}\\command"), name: String::new(), value: RegValue::sz(open_command(exe)) });
    }
    out
}

fn is_ours(progid: &str) -> bool {
    let p = progid.to_ascii_lowercase();
    p == MODEL_PROGID.to_ascii_lowercase() || p == PLACE_PROGID.to_ascii_lowercase() || p.ends_with(&EXE_NAME.to_ascii_lowercase())
}

/// Who holds an extension's default: the HKCU value, else the machine's.
fn holder(store: &dyn AssocStore, ext: &str) -> Result<Option<String>, String> {
    let user = store.get(ext, "")?.and_then(|v| v.as_str().map(str::to_string)).filter(|s| !s.is_empty());
    match user {
        Some(u) => Ok(Some(u)),
        None => Ok(store.machine_default(ext)?.filter(|s| !s.is_empty())),
    }
}

/// `UserChoice`/`UserChoiceLatest` entries naming another app.
fn overrides(store: &dyn AssocStore, ext: &str) -> Result<Vec<(String, String)>, String> {
    Ok(store.user_choices(ext)?.into_iter().filter(|(_, p)| !is_ours(p)).collect())
}

fn record_created(store: &dyn AssocStore, key: &str, created: &mut Vec<String>) -> Result<(), String> {
    let parts: Vec<&str> = key.split('\\').collect();
    for i in 1..=parts.len() {
        let k = parts[..i].join("\\");
        if !store.key_exists(&k)? && !created.iter().any(|c| c.eq_ignore_ascii_case(&k)) {
            created.push(k);
        }
    }
    Ok(())
}

/// The outcome of [`register`]: what to save and what to report.
#[derive(Debug, Clone, PartialEq)]
pub struct Registered {
    pub book: Book,
    pub report: Value,
    pub exit_code: i32,
}

/// `--register` against `store`. `prior` is the bookkeeping of an earlier register (kept and
/// extended). Writes the store; the caller saves `book`.
pub fn register(store: &mut dyn AssocStore, prior: Option<Book>, exe: &str, places: bool, take: bool) -> Result<Registered, String> {
    let mut book = prior.unwrap_or_default();
    // A place default is taken only when this call says `--places --take`; the stored
    // `places` (an earlier `--places`) keeps only the place ProgID and "Open with" current.
    let take_places = places && take;
    let places = places || book.places;
    book.places = places;
    book.exe = exe.to_string();
    let mut values = wanted_values(exe, places);

    let mut defaults = serde_json::Map::new();
    let mut held_by = serde_json::Map::new();
    let mut overridden = serde_json::Map::new();
    let mut takes: Vec<Taken> = vec![];
    let mut exts: Vec<(&str, &str, bool)> = MODEL_EXTS.iter().map(|e| (*e, MODEL_PROGID, true)).collect();
    if places {
        exts.extend(PLACE_EXTS.iter().map(|e| (*e, PLACE_PROGID, false)));
    }
    for (ext, progid, model) in &exts {
        let held = holder(store, ext)?;
        let state = match &held {
            Some(h) if h.eq_ignore_ascii_case(progid) => "already",
            None if *model => {
                values.push(BookValue { key: (*ext).into(), name: String::new(), value: RegValue::sz(*progid) });
                "set"
            }
            _ if take && (*model || take_places) => {
                // HKCU's own value is what comes back on --unregister; a machine-wide default
                // isn't touched (HKCU's value just goes in front of it).
                let previous = store.get(ext, "")?.and_then(|v| v.as_str().map(str::to_string)).filter(|s| !s.is_empty());
                takes.push(Taken { ext: (*ext).into(), progid: (*progid).into(), previous });
                "taken"
            }
            Some(h) => {
                held_by.insert((*ext).into(), json!(h));
                "heldBy"
            }
            // A place nobody holds: still never a default without --take.
            None => "openWithOnly",
        };
        defaults.insert((*ext).into(), json!(state));
        let o = overrides(store, ext)?;
        if !o.is_empty() {
            overridden.insert((*ext).into(), json!(o.iter().map(|(k, p)| json!({"key": k, "progId": p})).collect::<Vec<_>>()));
        }
    }

    for v in &values {
        record_created(store, &v.key, &mut book.created_keys)?;
        store.set(&v.key, &v.name, &v.value)?;
        book.values.retain(|b| !(b.key.eq_ignore_ascii_case(&v.key) && b.name.eq_ignore_ascii_case(&v.name)));
        book.values.push(v.clone());
    }
    for t in takes {
        store.set(&t.ext, "", &RegValue::sz(&t.progid))?;
        if !book.taken.iter().any(|b| b.ext.eq_ignore_ascii_case(&t.ext)) {
            book.taken.push(t);
        }
    }
    store.notify();

    let refused = held_by.keys().any(|e| MODEL_EXTS.contains(&e.as_str()));
    let exit_code = if refused { EXIT_REFUSED } else { EXIT_OK };
    let mut warnings: Vec<String> = vec![];
    if !overridden.is_empty() {
        warnings.push(format!(
            "{} open with another app you once picked with \"Always\" (Explorer's UserChoice); gate can't change that: right-click a file > Open with > Choose another app > gate-view, Always",
            overridden.keys().cloned().collect::<Vec<_>>().join(", ")
        ));
    }
    let mut report = json!({
        "registered": true,
        "exe": exe,
        "places": places,
        "defaults": defaults,
        "heldBy": held_by,
        "overriddenByUserChoice": !overridden.is_empty(),
        "userChoice": overridden,
        "wrote": book.values.len() + book.taken.len(),
        "warnings": warnings,
        "exitCode": exit_code,
    });
    if refused {
        let held: Vec<String> = held_by.iter().map(|(e, h)| format!("{e} (held by {})", h.as_str().unwrap_or("?"))).collect();
        report["error"] = json!(format!(
            "{} already open with another app, so gate-view isn't their default; \"Open with > gate-view\" and the right-click \"View in gate\" are registered. To make gate-view the default anyway: gate view --register --take",
            held.join(", ")
        ));
    }
    Ok(Registered { book, report, exit_code })
}

/// `--unregister`: removes what `book` lists, where it is still what gate wrote; puts taken
/// defaults back. Returns the report; the caller deletes the bookkeeping.
pub fn unregister(store: &mut dyn AssocStore, book: Option<&Book>) -> Result<Value, String> {
    let Some(book) = book else {
        return Ok(json!({"registered": false, "removed": 0, "leftAlone": [], "restored": [], "warnings": ["nothing to remove: gate view --register never ran for this user (no ~/.gate/view-assoc.json)"]}));
    };
    let mut removed = 0;
    let mut left = vec![];
    let mut restored = vec![];
    for t in &book.taken {
        match store.get(&t.ext, "")? {
            Some(RegValue::Sz(cur)) if cur.eq_ignore_ascii_case(&t.progid) => {
                match &t.previous {
                    Some(p) => store.set(&t.ext, "", &RegValue::sz(p))?,
                    None => store.delete_value(&t.ext, "")?,
                }
                restored.push(json!({"ext": t.ext, "to": t.previous}));
            }
            None => {}
            Some(other) => left.push(json!({"key": t.ext, "name": "", "now": other.as_str()})),
        }
    }
    for v in &book.values {
        // An extension's `(Default)` that `--take` took is the taken loop's alone: it was put
        // back (or reported) there, so a plain `set` record of the same value says nothing more.
        if v.name.is_empty() && book.taken.iter().any(|t| t.ext.eq_ignore_ascii_case(&v.key)) {
            continue;
        }
        match store.get(&v.key, &v.name)? {
            Some(cur) if cur == v.value => {
                store.delete_value(&v.key, &v.name)?;
                removed += 1;
            }
            None => {}
            Some(other) => left.push(json!({"key": v.key, "name": v.name, "now": other.as_str()})),
        }
    }
    let mut keys = book.created_keys.clone();
    keys.sort_by_key(|k| std::cmp::Reverse(k.matches('\\').count()));
    let mut keys_removed = 0;
    for k in &keys {
        if store.delete_key_if_empty(k)? {
            keys_removed += 1;
        }
    }
    store.notify();
    let warnings: Vec<String> = if left.is_empty() {
        vec![]
    } else {
        vec![format!("{} value(s) changed since gate wrote them were left alone (see leftAlone)", left.len())]
    };
    Ok(json!({"registered": false, "removed": removed, "keysRemoved": keys_removed, "restored": restored, "leftAlone": left, "warnings": warnings}))
}

/// `--status`: what is registered, where it points, whether it's stale or overridden.
/// `current_exe` is the running gate-view; `exists` says whether a path is a file (tests fake it).
pub fn status(store: &dyn AssocStore, book: Option<&Book>, current_exe: &str, exists: &dyn Fn(&str) -> bool) -> Result<Value, String> {
    let registered_cmd = store.get(&format!("{MODEL_PROGID}\\shell\\open\\command"), "")?;
    let registered_exe = registered_cmd.as_ref().and_then(|c| c.as_str()).and_then(exe_of_command);
    let registered = registered_exe.is_some();
    let mut exts = serde_json::Map::new();
    let mut overridden_any = false;
    let mut warnings: Vec<String> = vec![];
    for (ext, progid) in MODEL_EXTS.iter().map(|e| (*e, MODEL_PROGID)).chain(PLACE_EXTS.iter().map(|e| (*e, PLACE_PROGID))) {
        let user = store.get(ext, "")?.and_then(|v| v.as_str().map(str::to_string));
        let machine = store.machine_default(ext)?;
        let open_with = store.get(&format!("{ext}\\OpenWithProgids"), progid)?.is_some();
        let effective = user.clone().filter(|s| !s.is_empty()).or(machine.clone());
        let is_default = effective.as_deref().is_some_and(|e| e.eq_ignore_ascii_case(progid));
        let o = overrides(store, ext)?;
        let overridden = !o.is_empty() && (is_default || open_with);
        overridden_any |= overridden;
        let taken = book.and_then(|b| b.taken.iter().find(|t| t.ext.eq_ignore_ascii_case(ext)));
        let taken_back = taken.is_some() && !is_default;
        if taken_back {
            // models are taken with --take alone; places need --places too
            let flags = if PLACE_EXTS.contains(&ext) { "--places --take" } else { "--take" };
            warnings.push(format!("{ext}: gate took its default with --take, and {} has it again (a Studio update rewrites it); gate view --register {flags} to take it back", effective.as_deref().unwrap_or("nobody")));
        }
        exts.insert(
            ext.into(),
            json!({
                "default": effective,
                "defaultIsGate": is_default,
                "heldBy": effective.as_deref().filter(|e| !e.eq_ignore_ascii_case(progid)),
                "openWith": open_with,
                "overriddenByUserChoice": overridden,
                "userChoice": o.iter().map(|(k, p)| json!({"key": k, "progId": p})).collect::<Vec<_>>(),
                "takenBack": taken_back,
            }),
        );
    }
    let stale = match &registered_exe {
        None => None,
        Some(r) if !exists(r) => Some("missing"),
        Some(r) if !same_path(r, current_exe) => Some("otherCopy"),
        Some(_) => None,
    };
    if let (Some(why), Some(r)) = (stale, &registered_exe) {
        warnings.push(stale_message(why, r, current_exe));
    }
    if overridden_any {
        warnings.push("another app you picked with \"Always\" opens some of these (Explorer's UserChoice); gate can't change that: right-click a file > Open with > Choose another app > gate-view, Always".into());
    }
    Ok(json!({
        "registered": registered,
        "exe": current_exe,
        "registeredExe": registered_exe,
        "associationStale": stale.is_some(),
        "staleWhy": stale,
        "places": store.get(&format!("{PLACE_PROGID}\\shell\\open\\command"), "")?.is_some(),
        "extensions": exts,
        "overriddenByUserChoice": overridden_any,
        "warnings": warnings,
    }))
}

fn stale_message(why: &str, registered: &str, current: &str) -> String {
    match why {
        "missing" => format!("associationStale: double-click opens {registered}, which is gone; run gate view --register again"),
        _ => format!("associationStale: double-click opens {registered}, not this gate-view ({current}); run gate view --register from the copy you keep"),
    }
}

fn same_path(a: &str, b: &str) -> bool {
    let canon = |s: &str| std::fs::canonicalize(s).map(|p| plain_path(&p)).unwrap_or_else(|_| s.to_string());
    canon(a).eq_ignore_ascii_case(&canon(b))
}

// ---- the real thing: registry, bookkeeping file, the running exe ----

/// `~/.gate/view-assoc.json`.
pub fn book_path() -> Option<PathBuf> {
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"))?;
    Some(PathBuf::from(home).join(".gate").join("view-assoc.json"))
}

pub fn load_book<B: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<B>, String> {
    match std::fs::read(path) {
        Ok(b) => serde_json::from_slice(&b).map(Some).map_err(|e| format!("{} is unreadable ({e}); fix or delete it, then run the command again", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("couldn't read {}: {e}", path.display())),
    }
}

pub fn save_book<B: Serialize>(path: &Path, book: &B) -> Result<(), String> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(|e| format!("couldn't create {}: {e}", d.display()))?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(book).expect("plain data")).map_err(|e| format!("couldn't write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("couldn't write {}: {e}", path.display()))
}

/// The running gate-view's path, as the association should name it.
pub fn current_exe() -> Result<String, String> {
    let p = std::env::current_exe().map_err(|e| format!("couldn't find gate-view's own path: {e}"))?;
    Ok(plain_path(&std::fs::canonicalize(&p).unwrap_or(p)))
}

/// The `associationStale` warning for the running gate-view, if the association points
/// elsewhere (design section 2, "Moved or updated exe"). Reads only.
pub fn stale_warning() -> Option<String> {
    // Tests that run the binary set this so they never read the user's registry.
    if std::env::var_os("GATE_VIEW_NO_ASSOC_CHECK").is_some() {
        return None;
    }
    #[cfg(windows)]
    {
        let store = RegStore::user();
        let exe = current_exe().ok()?;
        let v = status(&store, None, &exe, &|p| Path::new(p).is_file()).ok()?;
        let why = v["staleWhy"].as_str()?;
        Some(stale_message(why, v["registeredExe"].as_str().unwrap_or("?"), &exe))
    }
    #[cfg(target_os = "macos")]
    {
        crate::assoc_mac::stale_warning()
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        None
    }
}

/// `--register`, `--unregister` or `--status` for real: the user's registry (or apps) and `~/.gate`.
pub fn run(args: &Args) -> Result<Value, Failure> {
    #[cfg(target_os = "macos")]
    {
        crate::assoc_mac::run(args)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = args;
        Err(Failure::error("gate registers file types on Windows and macOS only; gate view <file> works here"))
    }
    #[cfg(windows)]
    {
        let book_file = book_path().ok_or_else(|| Failure::error("no home folder (USERPROFILE) to keep ~/.gate/view-assoc.json in"))?;
        let exe = current_exe().map_err(Failure::error)?;
        let mut store = RegStore::user();
        let v = run_with(&args.mode, &mut store, &book_file, &exe).map_err(Failure::error)?;
        if !args.json {
            print_human(&args.mode, &v);
        }
        Ok(v)
    }
}

/// [`run`] against any store and bookkeeping path (the scratch-root test uses this).
pub fn run_with(mode: &Mode, store: &mut dyn AssocStore, book_file: &Path, exe: &str) -> Result<Value, String> {
    let book: Option<Book> = load_book(book_file)?;
    match mode {
        Mode::Register { places, take } => {
            let r = register(store, book, exe, *places, *take)?;
            save_book(book_file, &r.book)?;
            Ok(r.report)
        }
        Mode::Unregister => {
            let v = unregister(store, book.as_ref())?;
            if book.is_some() {
                std::fs::remove_file(book_file).map_err(|e| format!("couldn't remove {}: {e}", book_file.display()))?;
            }
            Ok(v)
        }
        Mode::Status => status(store, book.as_ref(), exe, &|p| Path::new(p).is_file()),
        _ => unreachable!("assoc takes --register, --unregister or --status"),
    }
}

#[cfg(windows)]
fn print_human(mode: &Mode, v: &Value) {
    match mode {
        Mode::Register { .. } => {
            let mut lines = vec![format!("gate-view registered: {}", v["exe"].as_str().unwrap_or(""))];
            if let Some(d) = v["defaults"].as_object() {
                for (ext, state) in d {
                    let s = match state.as_str().unwrap_or("") {
                        "set" | "already" | "taken" => "double-click opens gate-view".to_string(),
                        "heldBy" => format!("held by {}; \"Open with > gate-view\" works, --take makes it the default", v["heldBy"][ext].as_str().unwrap_or("another app")),
                        _ => "right-click > Open with > gate-view".to_string(),
                    };
                    lines.push(format!("  {ext}: {s}"));
                }
            }
            println!("{}", lines.join("\n"));
        }
        Mode::Unregister => println!(
            "gate-view unregistered: {} value(s) removed{}",
            v["removed"],
            if v["leftAlone"].as_array().is_some_and(|a| !a.is_empty()) { ", some changed since were left alone" } else { "" }
        ),
        Mode::Status => {
            if v["registered"] == true {
                println!("gate-view is registered: {}", v["registeredExe"].as_str().unwrap_or(""));
            } else {
                println!("gate-view is not registered; gate view --register makes double-click open .rbxm/.rbxmx in it");
            }
            if let Some(e) = v["extensions"].as_object() {
                for (ext, s) in e {
                    println!("  {ext}: default {}{}", s["default"].as_str().unwrap_or("(none)"), if s["openWith"] == true { ", in Open with" } else { "" });
                }
            }
        }
        _ => {}
    }
    for w in v["warnings"].as_array().into_iter().flatten() {
        eprintln!("gate-view: {}", w.as_str().unwrap_or(""));
    }
}

#[cfg(windows)]
pub use reg::RegStore;

#[cfg(windows)]
mod reg {
    use super::{AssocStore, RegValue};
    use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::*;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// The registry under fixed roots: classes (written), machine classes and `FileExts`
    /// (read). [`RegStore::user`] is the real thing; [`RegStore::scratch`] puts all three
    /// under `HKCU\Software\GateViewTest\<random>` for the one real-registry test.
    pub struct RegStore {
        classes: String,
        machine: (HKEY, String),
        file_exts: String,
        notify: bool,
        scratch: Option<String>,
    }

    struct Key(HKEY);
    impl Drop for Key {
        fn drop(&mut self) {
            unsafe { RegCloseKey(self.0) };
        }
    }

    fn open(root: HKEY, path: &str, access: REG_SAM_FLAGS) -> Result<Option<Key>, String> {
        let mut h: HKEY = std::ptr::null_mut();
        let r = unsafe { RegOpenKeyExW(root, wide(path).as_ptr(), 0, access, &mut h) };
        match r {
            ERROR_SUCCESS => Ok(Some(Key(h))),
            ERROR_FILE_NOT_FOUND => Ok(None),
            e => Err(format!("couldn't open registry key {path} (error {e})")),
        }
    }

    fn read_sz(root: HKEY, path: &str, name: &str) -> Result<Option<RegValue>, String> {
        let Some(k) = open(root, path, KEY_READ)? else { return Ok(None) };
        let wname = wide(name);
        let mut ty: REG_VALUE_TYPE = 0;
        let mut len: u32 = 0;
        let r = unsafe { RegQueryValueExW(k.0, wname.as_ptr(), std::ptr::null(), &mut ty, std::ptr::null_mut(), &mut len) };
        if r == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        if r != ERROR_SUCCESS {
            return Err(format!("couldn't read {path}\\{name} (error {r})"));
        }
        if ty != REG_SZ && ty != REG_EXPAND_SZ {
            return Ok(Some(RegValue::None));
        }
        let mut buf = vec![0u16; (len as usize).div_ceil(2) + 1];
        let mut len2 = (buf.len() * 2) as u32;
        let r = unsafe { RegQueryValueExW(k.0, wname.as_ptr(), std::ptr::null(), &mut ty, buf.as_mut_ptr() as *mut u8, &mut len2) };
        if r != ERROR_SUCCESS {
            return Err(format!("couldn't read {path}\\{name} (error {r})"));
        }
        let n = (len2 as usize / 2).min(buf.len());
        let s = String::from_utf16_lossy(&buf[..n]);
        Ok(Some(RegValue::Sz(s.trim_end_matches('\0').to_string())))
    }

    impl RegStore {
        pub fn user() -> RegStore {
            RegStore {
                classes: r"Software\Classes".into(),
                machine: (HKEY_LOCAL_MACHINE, r"Software\Classes".into()),
                file_exts: r"Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts".into(),
                notify: true,
                scratch: None,
            }
        }

        /// A fresh root `HKCU\Software\GateViewTest\<random>` with `Classes`,
        /// `MachineClasses` and `FileExts` under it; no `SHChangeNotify`. Delete it with
        /// [`RegStore::remove_scratch`].
        pub fn scratch() -> RegStore {
            let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
            let root = format!(r"Software\GateViewTest\{}-{:x}", std::process::id(), nanos);
            RegStore {
                classes: format!(r"{root}\Classes"),
                machine: (HKEY_CURRENT_USER, format!(r"{root}\MachineClasses")),
                file_exts: format!(r"{root}\FileExts"),
                notify: false,
                scratch: Some(root),
            }
        }

        /// Test set-up for a scratch store: a machine-wide default or a UserChoice.
        pub fn scratch_set(&mut self, which: &str, key: &str, name: &str, value: &str) -> Result<(), String> {
            assert!(self.scratch.is_some(), "scratch_set only on a scratch store");
            let base = match which {
                "machine" => self.machine.1.clone(),
                _ => self.file_exts.clone(),
            };
            set_value(&format!(r"{base}\{key}"), name, &RegValue::Sz(value.into()))
        }

        /// Deletes the scratch root and `Software\GateViewTest` if nothing else is under it.
        pub fn remove_scratch(&self) {
            let Some(root) = &self.scratch else { return };
            unsafe {
                RegDeleteTreeW(HKEY_CURRENT_USER, wide(root).as_ptr());
                RegDeleteKeyW(HKEY_CURRENT_USER, wide(root).as_ptr());
                // Fails (and stays) while another test's root is still under it.
                RegDeleteKeyW(HKEY_CURRENT_USER, wide(r"Software\GateViewTest").as_ptr());
            }
        }

        pub fn scratch_root(&self) -> Option<&str> {
            self.scratch.as_deref()
        }

        fn path(&self, key: &str) -> String {
            format!(r"{}\{}", self.classes, key.trim_matches('\\'))
        }
    }

    fn set_value(path: &str, name: &str, value: &RegValue) -> Result<(), String> {
        let mut h: HKEY = std::ptr::null_mut();
        let r = unsafe { RegCreateKeyExW(HKEY_CURRENT_USER, wide(path).as_ptr(), 0, std::ptr::null(), REG_OPTION_NON_VOLATILE, KEY_WRITE, std::ptr::null(), &mut h, std::ptr::null_mut()) };
        if r != ERROR_SUCCESS {
            return Err(format!("couldn't create registry key HKCU\\{path} (error {r})"));
        }
        let k = Key(h);
        let wname = wide(name);
        let r = match value {
            RegValue::Sz(s) => {
                let data = wide(s);
                unsafe { RegSetValueExW(k.0, wname.as_ptr(), 0, REG_SZ, data.as_ptr() as *const u8, (data.len() * 2) as u32) }
            }
            RegValue::None => unsafe { RegSetValueExW(k.0, wname.as_ptr(), 0, REG_NONE, std::ptr::null(), 0) },
        };
        if r != ERROR_SUCCESS {
            return Err(format!("couldn't write HKCU\\{path}\\{name} (error {r})"));
        }
        Ok(())
    }

    impl AssocStore for RegStore {
        fn get(&self, key: &str, name: &str) -> Result<Option<RegValue>, String> {
            read_sz(HKEY_CURRENT_USER, &self.path(key), name)
        }
        fn key_exists(&self, key: &str) -> Result<bool, String> {
            Ok(open(HKEY_CURRENT_USER, &self.path(key), KEY_READ)?.is_some())
        }
        fn set(&mut self, key: &str, name: &str, value: &RegValue) -> Result<(), String> {
            set_value(&self.path(key), name, value)
        }
        fn delete_value(&mut self, key: &str, name: &str) -> Result<(), String> {
            let Some(k) = open(HKEY_CURRENT_USER, &self.path(key), KEY_SET_VALUE)? else { return Ok(()) };
            let r = unsafe { RegDeleteValueW(k.0, wide(name).as_ptr()) };
            match r {
                ERROR_SUCCESS | ERROR_FILE_NOT_FOUND => Ok(()),
                e => Err(format!("couldn't delete {key}\\{name} (error {e})")),
            }
        }
        fn delete_key_if_empty(&mut self, key: &str) -> Result<bool, String> {
            let path = self.path(key);
            {
                let Some(k) = open(HKEY_CURRENT_USER, &path, KEY_READ)? else { return Ok(false) };
                let (mut subkeys, mut values) = (0u32, 0u32);
                let r = unsafe {
                    RegQueryInfoKeyW(
                        k.0,
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        std::ptr::null(),
                        &mut subkeys,
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        &mut values,
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                    )
                };
                if r != ERROR_SUCCESS {
                    return Err(format!("couldn't read registry key {key} (error {r})"));
                }
                if subkeys > 0 || values > 0 {
                    return Ok(false);
                }
            }
            let r = unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, wide(&path).as_ptr()) };
            match r {
                ERROR_SUCCESS => Ok(true),
                ERROR_FILE_NOT_FOUND => Ok(false),
                e => Err(format!("couldn't delete registry key {key} (error {e})")),
            }
        }
        fn machine_default(&self, ext: &str) -> Result<Option<String>, String> {
            Ok(read_sz(self.machine.0, &format!(r"{}\{ext}", self.machine.1), "")?.and_then(|v| v.as_str().map(str::to_string)))
        }
        fn user_choices(&self, ext: &str) -> Result<Vec<(String, String)>, String> {
            let mut out = vec![];
            let base = format!(r"{}\{ext}", self.file_exts);
            if let Some(RegValue::Sz(p)) = read_sz(HKEY_CURRENT_USER, &format!(r"{base}\UserChoice"), "ProgId")? {
                out.push(("UserChoice".to_string(), p));
            }
            // UserChoiceLatest keeps its ProgId as a value, or (some builds) in a ProgId subkey.
            let latest = match read_sz(HKEY_CURRENT_USER, &format!(r"{base}\UserChoiceLatest"), "ProgId")? {
                Some(RegValue::Sz(p)) => Some(p),
                _ => read_sz(HKEY_CURRENT_USER, &format!(r"{base}\UserChoiceLatest\ProgId"), "ProgId")?.and_then(|v| v.as_str().map(str::to_string)),
            };
            if let Some(p) = latest {
                out.push(("UserChoiceLatest".to_string(), p));
            }
            Ok(out.into_iter().filter(|(_, p)| !p.is_empty()).collect())
        }
        fn notify(&mut self) {
            if self.notify {
                use windows_sys::Win32::UI::Shell::{SHChangeNotify, SHCNE_ASSOCCHANGED, SHCNF_IDLIST};
                unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED as i32, SHCNF_IDLIST, std::ptr::null(), std::ptr::null()) };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXE: &str = r"C:\Tools\gate\gate-view.exe";

    fn values_of(store: &MemStore, key: &str, name: &str) -> Option<RegValue> {
        store.get(key, name).unwrap()
    }

    #[test]
    fn assoc_register_on_an_empty_system_then_unregister_leaves_nothing() {
        let mut s = MemStore::new();
        let r = register(&mut s, None, EXE, false, false).unwrap();
        assert_eq!(r.exit_code, EXIT_OK, "{}", r.report);
        assert_eq!(r.report["defaults"], json!({".rbxm": "set", ".rbxmx": "set"}));
        assert_eq!(values_of(&s, ".rbxm", ""), Some(RegValue::sz(MODEL_PROGID)));
        assert_eq!(values_of(&s, ".rbxmx\\OpenWithProgids", MODEL_PROGID), Some(RegValue::None));
        assert_eq!(values_of(&s, r"Gate.Model\shell\open\command", ""), Some(RegValue::sz(format!("\"{EXE}\" \"%1\""))));
        assert_eq!(values_of(&s, r"Gate.Model\DefaultIcon", ""), Some(RegValue::sz(format!("\"{EXE}\",0"))));
        assert_eq!(values_of(&s, "Gate.Model", "FriendlyTypeName"), Some(RegValue::sz("Roblox model (gate)")));
        assert_eq!(values_of(&s, r"SystemFileAssociations\.rbxm\shell\gate-view\command", ""), Some(RegValue::sz(open_command(EXE))));
        assert_eq!(values_of(&s, r"Applications\gate-view.exe\SupportedTypes", ".rbxmx"), Some(RegValue::None));
        // Places untouched without --places.
        assert!(!s.key_exists(".rbxl").unwrap() && !s.key_exists("Gate.Place").unwrap());
        assert_eq!(s.notified, 1);

        let st = status(&s, Some(&r.book), EXE, &|_| true).unwrap();
        assert_eq!((st["registered"].clone(), st["associationStale"].clone()), (json!(true), json!(false)));
        assert_eq!(st["extensions"][".rbxm"]["defaultIsGate"], true);
        assert_eq!(st["extensions"][".rbxl"]["openWith"], false);

        // Re-register is idempotent: same values, same book.
        let again = register(&mut s, Some(r.book.clone()), EXE, false, false).unwrap();
        assert_eq!(again.report["defaults"], json!({".rbxm": "already", ".rbxmx": "already"}));

        let u = unregister(&mut s, Some(&again.book)).unwrap();
        assert_eq!(u["leftAlone"], json!([]), "{u}");
        assert!(s.key_names().is_empty(), "left behind: {:?}", s.key_names());
        let st = status(&s, None, EXE, &|_| true).unwrap();
        assert_eq!(st["registered"], false);
    }

    #[test]
    fn assoc_register_places_leaves_studio_default_and_adds_open_with() {
        let mut s = MemStore::new();
        for ext in PLACE_EXTS {
            s.set(ext, "", &RegValue::sz("Roblox.Place")).unwrap();
            s.set(&format!("{ext}\\ShellNew"), "", &RegValue::sz("")).unwrap();
        }
        s.set(r"Roblox.Place\shell\Open\command", "", &RegValue::sz(r#""C:\Roblox\RobloxStudioBeta.exe" "%1""#)).unwrap();
        let before = s.clone();
        let r = register(&mut s, None, EXE, true, false).unwrap();
        assert_eq!(r.exit_code, EXIT_OK, "places held by Studio are not a refusal: {}", r.report);
        assert_eq!(r.report["defaults"][".rbxl"], "heldBy");
        assert_eq!(r.report["heldBy"][".rbxl"], "Roblox.Place");
        assert_eq!(values_of(&s, ".rbxl", ""), Some(RegValue::sz("Roblox.Place")));
        assert_eq!(values_of(&s, r".rbxl\OpenWithProgids", PLACE_PROGID), Some(RegValue::None));
        assert_eq!(values_of(&s, r"SystemFileAssociations\.rbxlx\shell\gate-view", ""), Some(RegValue::sz("View in gate")));
        assert_eq!(values_of(&s, r"Gate.Place\shell\open\command", ""), Some(RegValue::sz(open_command(EXE))));
        assert_eq!(values_of(&s, r"Roblox.Place\shell\Open\command", ""), before.get(r"Roblox.Place\shell\Open\command", "").unwrap());

        // Unregister: Studio's keys exactly as they were (ShellNew included).
        unregister(&mut s, Some(&r.book)).unwrap();
        assert_eq!(s.key_names(), before.key_names());
        for ext in PLACE_EXTS {
            assert_eq!(values_of(&s, ext, ""), Some(RegValue::sz("Roblox.Place")));
        }

        // --places --take takes them, unregister gives them back.
        let r = register(&mut s, None, EXE, true, true).unwrap();
        assert_eq!(r.report["defaults"][".rbxlx"], "taken");
        assert_eq!(values_of(&s, ".rbxlx", ""), Some(RegValue::sz(PLACE_PROGID)));
        // A Studio update takes one back: status says so.
        s.set(".rbxl", "", &RegValue::sz("Roblox.Place")).unwrap();
        let st = status(&s, Some(&r.book), EXE, &|_| true).unwrap();
        assert_eq!(st["extensions"][".rbxl"]["takenBack"], true, "{st}");
        assert_eq!(st["extensions"][".rbxlx"]["takenBack"], false);
        assert!(st["warnings"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().contains(".rbxl: ") && w.as_str().unwrap().ends_with("gate view --register --places --take to take it back")), "{st}");
        let u = unregister(&mut s, Some(&r.book)).unwrap();
        assert_eq!(u["leftAlone"].as_array().unwrap().len(), 1, "the .rbxl Studio took back is left alone: {u}");
        assert_eq!(values_of(&s, ".rbxlx", ""), Some(RegValue::sz("Roblox.Place")));
        assert_eq!(s.key_names(), before.key_names());
    }

    #[test]
    fn assoc_held_model_is_refused_then_taken_and_given_back() {
        let mut s = MemStore::new();
        s.set(".rbxm", "", &RegValue::sz("Other.Viewer")).unwrap();
        s.machine.insert(".rbxmx".into(), "Machine.Viewer".into());
        let r = register(&mut s, None, EXE, false, false).unwrap();
        assert_eq!(r.exit_code, EXIT_REFUSED);
        assert_eq!(r.report["heldBy"], json!({".rbxm": "Other.Viewer", ".rbxmx": "Machine.Viewer"}));
        assert!(r.report["error"].as_str().unwrap().contains("--take"), "{}", r.report);
        assert_eq!(values_of(&s, ".rbxm", ""), Some(RegValue::sz("Other.Viewer")));
        assert_eq!(values_of(&s, ".rbxmx", ""), None, "the machine default isn't shadowed without --take");
        assert_eq!(values_of(&s, r".rbxm\OpenWithProgids", MODEL_PROGID), Some(RegValue::None), "Open with still registered");

        let r = register(&mut s, Some(r.book), EXE, false, true).unwrap();
        assert_eq!(r.exit_code, EXIT_OK);
        assert_eq!(r.report["defaults"], json!({".rbxm": "taken", ".rbxmx": "taken"}));
        assert_eq!(values_of(&s, ".rbxm", ""), Some(RegValue::sz(MODEL_PROGID)));
        assert_eq!(values_of(&s, ".rbxmx", ""), Some(RegValue::sz(MODEL_PROGID)));
        assert_eq!(r.book.taken, vec![
            Taken { ext: ".rbxm".into(), progid: MODEL_PROGID.into(), previous: Some("Other.Viewer".into()) },
            Taken { ext: ".rbxmx".into(), progid: MODEL_PROGID.into(), previous: None },
        ]);
        // A second --take keeps the first previous.
        let r2 = register(&mut s, Some(r.book.clone()), EXE, false, true).unwrap();
        assert_eq!(r2.book.taken, r.book.taken);
        // Taken back: status says to take it with --take alone (--places is for places).
        s.set(".rbxm", "", &RegValue::sz("Other.Viewer")).unwrap();
        let st = status(&s, Some(&r2.book), EXE, &|_| true).unwrap();
        assert_eq!(st["extensions"][".rbxm"]["takenBack"], true, "{st}");
        let w: Vec<&str> = st["warnings"].as_array().unwrap().iter().filter_map(|w| w.as_str()).filter(|w| w.starts_with(".rbxm: ")).collect();
        assert_eq!(w.len(), 1, "{st}");
        assert!(w[0].ends_with("gate view --register --take to take it back") && !w[0].contains("--places"), "{st}");
        s.set(".rbxm", "", &RegValue::sz(MODEL_PROGID)).unwrap();

        unregister(&mut s, Some(&r2.book)).unwrap();
        assert_eq!(values_of(&s, ".rbxm", ""), Some(RegValue::sz("Other.Viewer")));
        assert_eq!(values_of(&s, ".rbxmx", ""), None);
        assert_eq!(s.key_names(), vec![".rbxm".to_string()]);
    }

    #[test]
    fn assoc_unregister_leaves_values_changed_since() {
        let mut s = MemStore::new();
        let r = register(&mut s, None, EXE, false, false).unwrap();
        s.set(".rbxm", "", &RegValue::sz("Someone.Else")).unwrap();
        s.set(r"Gate.Model\shell\open\command", "", &RegValue::sz(r#""D:\other\gate-view.exe" "%1""#)).unwrap();
        let u = unregister(&mut s, Some(&r.book)).unwrap();
        let left: Vec<&str> = u["leftAlone"].as_array().unwrap().iter().map(|l| l["key"].as_str().unwrap()).collect();
        assert_eq!(left, vec![r"Gate.Model\shell\open\command", ".rbxm"]);
        assert_eq!(values_of(&s, ".rbxm", ""), Some(RegValue::sz("Someone.Else")));
        assert!(values_of(&s, r"Gate.Model\shell\open\command", "").is_some());
        assert_eq!(values_of(&s, "Gate.Model", "FriendlyTypeName"), None, "unchanged values still go");
        assert!(!s.key_exists(r"SystemFileAssociations\.rbxm").unwrap());
        // Nothing to unregister without a book.
        assert_eq!(unregister(&mut s, None).unwrap()["registered"], false);
    }

    #[test]
    fn assoc_take_without_places_leaves_place_defaults() {
        let mut s = MemStore::new();
        for ext in PLACE_EXTS {
            s.set(ext, "", &RegValue::sz("Roblox.Place")).unwrap();
        }
        let r = register(&mut s, None, EXE, true, false).unwrap();
        assert!(r.book.places);
        // Another app takes .rbxm; the person re-registers with --take only (what the refusal says).
        s.set(".rbxm", "", &RegValue::sz("Other.App")).unwrap();
        let refused = register(&mut s, Some(r.book), EXE, false, false).unwrap();
        assert_eq!(refused.exit_code, EXIT_REFUSED);
        let r = register(&mut s, Some(refused.book), EXE, false, true).unwrap();
        assert_eq!(r.exit_code, EXIT_OK, "{}", r.report);
        assert_eq!(r.report["defaults"][".rbxm"], "taken");
        assert_eq!(r.report["defaults"][".rbxl"], "heldBy", "{}", r.report);
        assert_eq!(r.report["defaults"][".rbxlx"], "heldBy");
        for ext in PLACE_EXTS {
            assert_eq!(values_of(&s, ext, ""), Some(RegValue::sz("Roblox.Place")), "{ext}");
        }
        assert!(r.book.taken.iter().all(|t| MODEL_EXTS.contains(&t.ext.as_str())), "{:?}", r.book.taken);
        // Still registered for places (Open with kept current).
        assert_eq!(values_of(&s, r".rbxl\OpenWithProgids", PLACE_PROGID), Some(RegValue::None));
        // --places --take in one call still takes them.
        let r = register(&mut s, Some(r.book), EXE, true, true).unwrap();
        assert_eq!(r.report["defaults"][".rbxl"], "taken");
        assert_eq!(values_of(&s, ".rbxl", ""), Some(RegValue::sz(PLACE_PROGID)));
    }

    #[test]
    fn assoc_unregister_after_set_then_take_reports_nothing_left_alone() {
        let mut s = MemStore::new();
        let r = register(&mut s, None, EXE, false, false).unwrap();
        assert_eq!(r.report["defaults"][".rbxm"], "set");
        s.set(".rbxm", "", &RegValue::sz("Other.App")).unwrap();
        let r = register(&mut s, Some(r.book), EXE, false, true).unwrap();
        assert_eq!(r.report["defaults"][".rbxm"], "taken");
        let u = unregister(&mut s, Some(&r.book)).unwrap();
        assert_eq!(u["leftAlone"], json!([]), "{u}");
        assert_eq!(u["warnings"], json!([]));
        assert_eq!(values_of(&s, ".rbxm", ""), Some(RegValue::sz("Other.App")));
        assert_eq!(s.key_names(), vec![".rbxm".to_string()]);
    }

    #[test]
    fn assoc_status_reports_user_choice_and_stale_exe() {
        let mut s = MemStore::new();
        let r = register(&mut s, None, EXE, false, false).unwrap();
        s.choices.insert(".rbxm".into(), vec![("UserChoice".into(), "AppX123".into()), ("UserChoiceLatest".into(), "AppX123".into())]);
        s.choices.insert(".rbxmx".into(), vec![("UserChoiceLatest".into(), "Applications\\gate-view.exe".into())]);
        let st = status(&s, Some(&r.book), EXE, &|_| true).unwrap();
        assert_eq!(st["overriddenByUserChoice"], true);
        assert_eq!(st["extensions"][".rbxm"]["userChoice"], json!([{"key": "UserChoice", "progId": "AppX123"}, {"key": "UserChoiceLatest", "progId": "AppX123"}]));
        assert_eq!(st["extensions"][".rbxmx"]["overriddenByUserChoice"], false, "picking gate-view itself isn't an override");
        assert!(st["warnings"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().contains("Choose another app")));
        // A register reports it too.
        let r2 = register(&mut s, Some(r.book), EXE, false, false).unwrap();
        assert_eq!(r2.report["overriddenByUserChoice"], true);

        let st = status(&s, None, r"D:\new\gate-view.exe", &|_| true).unwrap();
        assert_eq!((st["associationStale"].clone(), st["staleWhy"].clone()), (json!(true), json!("otherCopy")));
        let st = status(&s, None, EXE, &|_| false).unwrap();
        assert_eq!(st["staleWhy"], "missing");
        assert!(st["warnings"][0].as_str().unwrap().starts_with("associationStale"), "{st}");
    }

    #[test]
    fn assoc_book_round_trips_and_command_parses() {
        let mut s = MemStore::new();
        let r = register(&mut s, None, EXE, true, true).unwrap();
        let dir = std::env::temp_dir().join(format!("gate-view-assoc-book-{}", std::process::id()));
        let file = dir.join("view-assoc.json");
        save_book(&file, &r.book).unwrap();
        assert_eq!(load_book(&file).unwrap(), Some(r.book));
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(load_book::<Book>(&file).unwrap(), None);
        assert_eq!(exe_of_command(&open_command(EXE)).as_deref(), Some(EXE));
        assert_eq!(exe_of_command("gate-view.exe %1"), None);
        assert_eq!(plain_path(Path::new(r"\\?\C:\a\b.exe")), r"C:\a\b.exe");
    }

    /// The one test on the real registry: a scratch root `HKCU\Software\GateViewTest\<random>`
    /// (never `Software\Classes`), deleted at the end; no `SHChangeNotify`.
    #[cfg(windows)]
    #[test]
    fn assoc_real_registry_scratch_root_round_trip() {
        struct Cleanup(RegStore);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                self.0.remove_scratch();
            }
        }
        let mut c = Cleanup(RegStore::scratch());
        let root = c.0.scratch_root().unwrap().to_string();
        assert!(root.starts_with(r"Software\GateViewTest\"), "{root}");
        c.0.scratch_set("machine", ".rbxmx", "", "Machine.Viewer").unwrap();
        c.0.scratch_set("fileExts", r".rbxm\UserChoiceLatest", "ProgId", "AppX123").unwrap();
        let dir = std::env::temp_dir().join(format!("gate-view-assoc-scratch-{}", std::process::id()));
        let book = dir.join("view-assoc.json");

        let v = run_with(&Mode::Register { places: true, take: false }, &mut c.0, &book, EXE).unwrap();
        assert_eq!(v["exitCode"], EXIT_REFUSED, "{v}");
        assert_eq!(v["heldBy"][".rbxmx"], "Machine.Viewer");
        assert_eq!(v["defaults"][".rbxm"], "set");
        assert_eq!(c.0.get(".rbxm", "").unwrap(), Some(RegValue::sz(MODEL_PROGID)));
        assert_eq!(c.0.get(r".rbxl\OpenWithProgids", PLACE_PROGID).unwrap(), Some(RegValue::None));
        assert_eq!(c.0.get(r"Gate.Model\shell\open\command", "").unwrap(), Some(RegValue::sz(open_command(EXE))));
        assert!(book.is_file());

        let st = run_with(&Mode::Status, &mut c.0, &book, EXE).unwrap();
        assert_eq!(st["registered"], true);
        assert_eq!(st["extensions"][".rbxm"]["userChoice"], json!([{"key": "UserChoiceLatest", "progId": "AppX123"}]));

        let u = run_with(&Mode::Unregister, &mut c.0, &book, EXE).unwrap();
        assert_eq!(u["leftAlone"], json!([]), "{u}");
        assert!(!book.exists());
        assert!(!c.0.key_exists("Gate.Model").unwrap() && !c.0.key_exists(".rbxm").unwrap() && !c.0.key_exists("SystemFileAssociations").unwrap());
        let _ = std::fs::remove_dir_all(&dir);
        drop(c);
        assert!(open_check(&root), "scratch root {root} still there");
    }

    #[cfg(windows)]
    fn open_check(root: &str) -> bool {
        // The scratch root is gone: opening it fails.
        let mut h: windows_sys::Win32::System::Registry::HKEY = std::ptr::null_mut();
        let w: Vec<u16> = root.encode_utf16().chain(std::iter::once(0)).collect();
        let r = unsafe { windows_sys::Win32::System::Registry::RegOpenKeyExW(windows_sys::Win32::System::Registry::HKEY_CURRENT_USER, w.as_ptr(), 0, windows_sys::Win32::System::Registry::KEY_READ, &mut h) };
        if r == 0 {
            unsafe { windows_sys::Win32::System::Registry::RegCloseKey(h) };
        }
        r != 0
    }
}

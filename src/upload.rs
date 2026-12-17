//! `gate upload`: asset files (images, models, audio, video) staged for Roblox Studio MCP's
//! `open_cloud_invoke`, and the ledger of what was uploaded.
//!
//! **Why gate stages instead of uploading.** Studio MCP uploads a file only from a folder the
//! person approved in Assistant Settings -> MCP Permissions, and agents kept asking for a new
//! folder per task. The person approves one folder once (`~/RobloxUploads`; it may need approving
//! per place), and `gate upload` copies every file into it, so no agent asks again. gate can't
//! upload by itself: its sign-in (`auth::SCOPES`) has no `asset:write`, `gate world assets`
//! uploads through the copy's plugin (only meshes and images made in Studio), and gate keeps no
//! API key of its own (adding one is ruled out). The upload belongs to the agent's MCP client, so
//! gate prints the exact `open_cloud_invoke` call and `gate upload record` writes the result.
//!
//! - **Staging:** each file is checked (a type `open_cloud_invoke` uploads, at most 20 MB), then
//!   copied to `<dir>/<sha256 first 12>-<name>` (content-addressed: the same bytes stage to the
//!   same name, and an existing staged file with the right hash is reused). `<dir>` is
//!   `--dir`, else `GATE_UPLOAD_DIR`, else `~/RobloxUploads`. Any refused file refuses the whole
//!   run before anything is copied.
//! - **The ledger:** `gate-uploads.json` beside the project file, committed with the project:
//!   sha256 -> asset id, type, name, date, uploader (and moderation when given). Roblox assets
//!   are permanent (the API can't delete one), so a file whose hash is recorded prints its asset
//!   id and stages nothing. No ledger yet reads as empty; `record` creates it. Entries are sorted
//!   by hash, one per line, so two branches' new entries usually land on different lines; two
//!   that add entries at the same spot (neighbours by hash), or that both create the file, give an
//!   ordinary git conflict, resolved by keeping both entries (in hash order).
//! - A file given that gate already staged (`<hash12>-<name>` with its own hash) is reused as it
//!   is, and recorded under `<name>`.

use crate::world::assets::Creator;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

/// The ledger's file name, beside the project file.
pub const LEDGER: &str = "gate-uploads.json";

/// The folder the person approved once in Studio's MCP Permissions.
pub const DEFAULT_DIR: &str = "RobloxUploads";

/// The env var that moves the staging folder.
pub const DIR_ENV: &str = "GATE_UPLOAD_DIR";

/// `open_cloud_invoke`'s per-file limit.
pub const MAX_BYTES: u64 = 20 * 1024 * 1024;

/// Every extension `open_cloud_invoke` uploads.
pub const EXTENSIONS: &[&str] = &["ase", "aseprite", "bmp", "fbx", "flac", "glb", "gltf", "jpeg", "jpg", "mov", "mp3", "mp4", "ogg", "png", "rbxm", "rbxmx", "tga", "wav"];

/// The Assets API types `--asset-type` takes.
pub const TYPES: &[&str] = &["Image", "Model", "Audio", "Video"];

/// The Assets API `assetType` for an extension (lowercase): `Ok(None)` for one that uploads but
/// whose type gate doesn't decide (Aseprite files: pass `--asset-type`), `Err` for one that
/// doesn't upload at all.
pub fn type_of_ext(ext: &str) -> Result<Option<&'static str>, String> {
    Ok(Some(match ext {
        "png" | "jpg" | "jpeg" | "bmp" | "tga" => "Image",
        "fbx" | "glb" | "gltf" | "rbxm" | "rbxmx" => "Model",
        "mp3" | "ogg" | "wav" | "flac" => "Audio",
        "mp4" | "mov" => "Video",
        "ase" | "aseprite" => return Ok(None),
        _ => return Err(format!("Roblox can't upload .{ext} files: open_cloud_invoke takes only {}", EXTENSIONS.join(", "))),
    }))
}

/// A file's lowercase extension ("" when it has none).
fn ext(file: &Path) -> String {
    file.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()
}

/// The asset type for `file`, from its extension and `--asset-type`. Refuses a type that
/// doesn't upload, an unknown `--asset-type`, one that contradicts the extension, and an Aseprite
/// file without one.
pub fn asset_type(file: &Path, given: Option<&str>) -> Result<String, String> {
    let e = ext(file);
    if e.is_empty() {
        return Err(format!("{} has no extension, so gate can't tell what it is: Roblox uploads only {}", file.display(), EXTENSIONS.join(", ")));
    }
    let from_ext = type_of_ext(&e).map_err(|w| format!("{}: {w}", file.display()))?;
    let given = match given {
        None => None,
        Some(g) => Some(TYPES.iter().find(|t| t.eq_ignore_ascii_case(g)).copied().ok_or_else(|| format!("--asset-type {g} isn't one of {}", TYPES.join(", ")))?),
    };
    match (from_ext, given) {
        (Some(t), None) => Ok(t.into()),
        (Some(t), Some(g)) if t == g => Ok(t.into()),
        (Some(t), Some(g)) => Err(format!("{} uploads as {t}, not {g}: drop --asset-type", file.display())),
        (None, Some(g)) => Ok(g.into()),
        (None, None) => Err(format!("{}: gate doesn't know what Roblox makes of .{e} files; pass --asset-type {} (Image for a sprite)", file.display(), TYPES.join("|"))),
    }
}

/// The sha256 of `file`'s bytes, as lowercase hex.
pub fn sha256_file(file: &Path) -> Result<String, String> {
    let mut f = std::fs::File::open(file).map_err(|e| format!("read {}: {e}", file.display()))?;
    let mut h = Sha256::new();
    std::io::copy(&mut f, &mut h).map_err(|e| format!("read {}: {e}", file.display()))?;
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// A file that passed the checks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Checked {
    pub file: PathBuf,
    /// The file's own name, as given; for a file gate already staged (`<hash12>-<name>`, the
    /// prefix its own hash's), the name after the prefix.
    pub name: String,
    pub sha256: String,
    pub bytes: u64,
    pub asset_type: String,
}

/// Why a file can't go: `Refused` (exit 2: the type or size) or `Error` (exit 1: it can't be read).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    Refused(String),
    Error(String),
}

impl Problem {
    pub fn words(&self) -> &str {
        match self {
            Problem::Refused(w) | Problem::Error(w) => w,
        }
    }
}

/// Checks `file` for upload: a file, a type Roblox uploads, at most [`MAX_BYTES`]; then hashes it.
pub fn check(file: &Path, given_type: Option<&str>) -> Result<Checked, Problem> {
    let meta = std::fs::metadata(file).map_err(|e| Problem::Error(format!("{}: {e}", file.display())))?;
    if !meta.is_file() {
        return Err(Problem::Error(format!("{} isn't a file", file.display())));
    }
    let asset_type = asset_type(file, given_type).map_err(Problem::Refused)?;
    if meta.len() == 0 {
        return Err(Problem::Refused(format!("{} is empty (0 bytes): Roblox has nothing to upload; write the file first", file.display())));
    }
    if meta.len() > MAX_BYTES {
        return Err(Problem::Refused(format!(
            "{} is {:.1} MB; open_cloud_invoke uploads at most 20 MB a file: make it smaller (fewer pixels, a lower bitrate, a simpler mesh)",
            file.display(),
            meta.len() as f64 / 1_048_576.0
        )));
    }
    let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let sha256 = sha256_file(file).map_err(Problem::Error)?;
    let name = unstaged_name(&name, &sha256).to_string();
    Ok(Checked { file: file.to_path_buf(), name, sha256, bytes: meta.len(), asset_type })
}

/// `name` without the `<hash12>-` a staged file carries, when those are its own hash's first 12
/// characters (a staged file given again stages as itself, not `<hash12>-<hash12>-<name>`).
pub fn unstaged_name<'a>(name: &'a str, sha256: &str) -> &'a str {
    let prefix = &sha256[..12.min(sha256.len())];
    match name.get(..prefix.len()).zip(name.get(prefix.len()..)) {
        Some((head, rest)) if head.eq_ignore_ascii_case(prefix) => rest.strip_prefix('-').filter(|r| !r.is_empty()).unwrap_or(name),
        _ => name,
    }
}

/// The staging folder: `flag`, else `env` (`GATE_UPLOAD_DIR`), else `<home>/RobloxUploads`. A
/// leading `~` (`~` or `~/...`) in the flag or env is the home folder: settings files and
/// `--dir=~/...` hand it over unexpanded, and a literal `~` folder would not be the approved one.
pub fn upload_dir(flag: Option<&Path>, env: Option<&str>, home: Option<&Path>) -> Result<PathBuf, String> {
    let no_home = || format!("can't find your home folder (HOME/USERPROFILE isn't set): pass --dir or set {DIR_ENV}");
    let tilde = |p: PathBuf| -> Result<PathBuf, String> {
        let Ok(rest) = p.strip_prefix("~") else { return Ok(p) };
        home.map(|h| if rest.as_os_str().is_empty() { h.to_path_buf() } else { h.join(rest) }).ok_or_else(no_home)
    };
    if let Some(f) = flag {
        return tilde(f.to_path_buf());
    }
    if let Some(e) = env.filter(|e| !e.trim().is_empty()) {
        return tilde(PathBuf::from(e));
    }
    home.map(|h| h.join(DEFAULT_DIR)).ok_or_else(no_home)
}

/// The staged file's name: `<first 12 of the hash>-<name>`, the name kept to letters, digits,
/// `.`, `-` and `_` (others become `_`).
pub fn staged_name(sha256: &str, name: &str) -> String {
    let clean: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' }).collect();
    format!("{}-{clean}", &sha256[..12.min(sha256.len())])
}

/// Copies `c` into `dir` (created if missing) under [`staged_name`]; a file already there with
/// the same hash is kept. Returns its path and whether it was already staged. The path is `dir`
/// joined as given (never canonicalized), so it matches the folder the person approved.
pub fn stage(c: &Checked, dir: &Path) -> Result<(PathBuf, bool), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    let to = dir.join(staged_name(&c.sha256, &c.name));
    if to.is_file() && sha256_file(&to).ok().as_deref() == Some(c.sha256.as_str()) {
        return Ok((to, true));
    }
    let tmp = dir.join(format!(".{}.gate-tmp-{}", staged_name(&c.sha256, &c.name), std::process::id()));
    std::fs::copy(&c.file, &tmp).map_err(|e| format!("copy {} to {}: {e}", c.file.display(), tmp.display()))?;
    if sha256_file(&tmp).ok().as_deref() != Some(c.sha256.as_str()) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("{} changed while gate copied it: run gate upload again", c.file.display()));
    }
    std::fs::rename(&tmp, &to).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("move the copy to {}: {e}", to.display())
    })?;
    Ok((to, false))
}

/// The Assets API display name: the file's stem, at most 50 characters (Roblox's limit).
pub fn display_name(name: &str) -> String {
    let stem = Path::new(name).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let stem = if stem.trim().is_empty() { "asset".to_string() } else { stem };
    stem.chars().take(50).collect()
}

/// The placeholder for an unknown creator in the printed call.
pub const CREATOR_PLACEHOLDER: &str = "<your Roblox userId>";

/// `creationContext.creator`: `{"groupId": "<id>"}` or `{"userId": "<id>"}` (strings, as the
/// Assets API takes them); no creator gives the placeholder.
pub fn creator_json(creator: Option<Creator>) -> Value {
    match creator {
        Some(Creator::Group(g)) => json!({"groupId": g.to_string()}),
        Some(Creator::User(u)) => json!({"userId": u.to_string()}),
        None => json!({"userId": CREATOR_PLACEHOLDER}),
    }
}

/// The `open_cloud_invoke` arguments that upload `c` from `staged` (everything but `studio_id`).
/// `body` is the JSON-encoded form fields, the Assets API's `request` field an object.
pub fn invoke(c: &Checked, staged: &Path, creator: Option<Creator>) -> Value {
    let request = json!({
        "assetType": c.asset_type,
        "displayName": display_name(&c.name),
        "description": format!("{} (sha256 {})", c.name, &c.sha256[..12.min(c.sha256.len())]),
        "creationContext": {"creator": creator_json(creator)},
    });
    json!({
        "method": "POST",
        "endpoint": "/assets/v1/assets",
        "body": json!({"request": request}).to_string(),
        "files": [{"name": "fileContent", "path": staged.display().to_string()}],
        "scopes": ["asset:read", "asset:write"],
    })
}

/// What to poll after the upload's call answers with an operation.
pub const POLL: &str = "GET /assets/v1/operations/{operationId} (open_cloud_invoke, scopes [\"asset:read\"]) until done is true; its response holds the asset id";

/// One upload in the ledger.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub sha256: String,
    pub asset_id: u64,
    pub asset_type: String,
    /// The file's name when it was uploaded.
    pub name: String,
    /// `YYYY-MM-DDTHH:MM:SSZ`.
    pub date: String,
    pub uploader: String,
    /// The moderation state the upload's operation reported, when given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moderation: Option<String>,
}

/// `gate-uploads.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ledger {
    #[serde(default)]
    pub uploads: Vec<Entry>,
}

/// What [`Ledger::put`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Put {
    Added,
    /// The same hash and asset id: the moderation state was updated if one was given.
    Same,
    /// The hash is recorded with another asset id (nothing changed).
    Clash(u64),
}

impl Ledger {
    /// The ledger beside `project_file`.
    pub fn path(project_file: &Path) -> PathBuf {
        project_file.parent().map(|p| p.join(LEDGER)).unwrap_or_else(|| PathBuf::from(LEDGER))
    }

    pub fn parse(text: &str, label: &str) -> Result<Ledger, String> {
        serde_json::from_str(text).map_err(|e| format!("{label} isn't an uploads ledger gate can read ({e}): fix it (git can show what it held)"))
    }

    /// The file at `path`; none yet is empty.
    pub fn load(path: &Path) -> Result<Ledger, String> {
        match std::fs::read_to_string(path) {
            Ok(t) => Ledger::parse(&t, &path.display().to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Ledger::default()),
            Err(e) => Err(format!("read {}: {e}", path.display())),
        }
    }

    /// Writes it sorted by hash, one entry per line.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        let mut list = self.uploads.clone();
        list.sort_by(|a, b| (&a.sha256, a.asset_id).cmp(&(&b.sha256, b.asset_id)));
        let lines: Vec<String> = list.iter().map(|e| format!("    {}", serde_json::to_string(e).unwrap())).collect();
        let text = if lines.is_empty() { "{\n  \"uploads\": []\n}\n".to_string() } else { format!("{{\n  \"uploads\": [\n{}\n  ]\n}}\n", lines.join(",\n")) };
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
        }
        // write a temp file beside it and rename it over, so a crash never leaves half a ledger
        let tmp = path.with_file_name(format!(".{LEDGER}.gate-tmp-{}", std::process::id()));
        std::fs::write(&tmp, text).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            format!("write {}: {e}", tmp.display())
        })?;
        std::fs::rename(&tmp, path).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            format!("write {}: {e}", path.display())
        })
    }

    pub fn find(&self, sha256: &str) -> Option<&Entry> {
        self.uploads.iter().find(|e| e.sha256 == sha256)
    }

    /// Records `e`, unless its hash already names another asset.
    pub fn put(&mut self, e: Entry) -> Put {
        match self.uploads.iter_mut().find(|x| x.sha256 == e.sha256) {
            Some(x) if x.asset_id != e.asset_id => Put::Clash(x.asset_id),
            Some(x) => {
                if e.moderation.is_some() {
                    x.moderation = e.moderation;
                }
                Put::Same
            }
            None => {
                self.uploads.push(e);
                Put::Added
            }
        }
    }
}

/// Who records an upload: `--by`, else `GATE_UPLOADER`, else git's `user.name` in `dir`, else
/// this machine's name.
pub fn uploader(by: Option<&str>, env: Option<&str>, dir: &Path) -> String {
    if let Some(b) = by.or(env).map(str::trim).filter(|b| !b.is_empty()) {
        return b.to_string();
    }
    std::process::Command::new("git")
        .args(["config", "user.name"])
        .current_dir(dir)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(crate::record::machine)
}

/// A path for a shell command line: quoted when it holds anything but plain characters.
pub fn shell_word(s: &str) -> String {
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "/._-~:@+=,".contains(c)) {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("gate-upload-unit-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn types_follow_the_extension() {
        for (f, t) in [("a.png", "Image"), ("a.JPG", "Image"), ("a.tga", "Image"), ("a.bmp", "Image"), ("a.glb", "Model"), ("a.gltf", "Model"), ("a.fbx", "Model"), ("a.rbxm", "Model"), ("a.rbxmx", "Model"), ("a.mp3", "Audio"), ("a.ogg", "Audio"), ("a.wav", "Audio"), ("a.flac", "Audio"), ("a.mp4", "Video"), ("a.mov", "Video")] {
            assert_eq!(asset_type(Path::new(f), None).unwrap(), t, "{f}");
        }
        for e in EXTENSIONS {
            assert!(type_of_ext(e).is_ok(), "{e}");
        }
        assert!(asset_type(Path::new("a.gif"), None).unwrap_err().contains("can't upload .gif"));
        assert!(asset_type(Path::new("a.obj"), None).is_err());
        assert!(asset_type(Path::new("noext"), None).unwrap_err().contains("no extension"));
        // Aseprite: only with --asset-type
        assert!(asset_type(Path::new("s.aseprite"), None).unwrap_err().contains("--asset-type"));
        assert_eq!(asset_type(Path::new("s.ase"), Some("image")).unwrap(), "Image");
        // a contradiction or an unknown type refuses
        assert!(asset_type(Path::new("a.png"), Some("Model")).unwrap_err().contains("drop --asset-type"));
        assert_eq!(asset_type(Path::new("a.png"), Some("Image")).unwrap(), "Image");
        assert!(asset_type(Path::new("s.ase"), Some("Mesh")).unwrap_err().contains("isn't one of"));
    }

    #[test]
    fn check_refuses_big_and_unknown_files_and_hashes_the_rest() {
        let d = temp("check");
        let png = d.join("hen.png");
        std::fs::write(&png, b"abc").unwrap();
        let c = check(&png, None).unwrap();
        assert_eq!(c.sha256, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!((c.bytes, c.asset_type.as_str(), c.name.as_str()), (3, "Image", "hen.png"));
        let gif = d.join("a.gif");
        std::fs::write(&gif, b"x").unwrap();
        assert!(matches!(check(&gif, None), Err(Problem::Refused(_))));
        let big = d.join("big.wav");
        let f = std::fs::File::create(&big).unwrap();
        f.set_len(MAX_BYTES + 1).unwrap();
        let p = check(&big, None).unwrap_err();
        assert!(matches!(p, Problem::Refused(_)) && p.words().contains("20 MB"), "{p:?}");
        let exact = d.join("ok.wav");
        std::fs::File::create(&exact).unwrap().set_len(MAX_BYTES).unwrap();
        assert!(check(&exact, None).is_ok());
        assert!(matches!(check(&d.join("gone.png"), None), Err(Problem::Error(_))));
        let empty = d.join("empty.png");
        std::fs::write(&empty, b"").unwrap();
        assert!(matches!(check(&empty, None), Err(Problem::Refused(w)) if w.contains("empty")));
        assert!(matches!(check(&d, None), Err(Problem::Error(_))));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_folder_is_the_flag_then_the_env_then_home() {
        let home = Path::new("/h");
        assert_eq!(upload_dir(None, None, Some(home)).unwrap(), Path::new("/h/RobloxUploads"));
        assert_eq!(upload_dir(None, Some("/e"), Some(home)).unwrap(), Path::new("/e"));
        assert_eq!(upload_dir(None, Some(" "), Some(home)).unwrap(), Path::new("/h/RobloxUploads"));
        assert_eq!(upload_dir(Some(Path::new("/f")), Some("/e"), Some(home)).unwrap(), Path::new("/f"));
        assert!(upload_dir(None, None, None).unwrap_err().contains(DIR_ENV));
        // a leading ~ is home, from the env or the flag; ~name and a ~ further in are left alone
        assert_eq!(upload_dir(None, Some("~/RobloxUploads"), Some(home)).unwrap(), Path::new("/h/RobloxUploads"));
        assert_eq!(upload_dir(Some(Path::new("~/up")), None, Some(home)).unwrap(), Path::new("/h/up"));
        assert_eq!(upload_dir(None, Some("~"), Some(home)).unwrap(), Path::new("/h"));
        assert_eq!(upload_dir(None, Some("~bob/x"), Some(home)).unwrap(), Path::new("~bob/x"));
        assert_eq!(upload_dir(None, Some("/a/~/b"), Some(home)).unwrap(), Path::new("/a/~/b"));
        assert!(upload_dir(None, Some("~/x"), None).unwrap_err().contains(DIR_ENV));
    }

    #[test]
    fn staging_is_content_addressed_and_reuses_a_good_copy() {
        let d = temp("stage");
        let src = d.join("My Hen (1).png");
        std::fs::write(&src, b"hen").unwrap();
        let c = check(&src, None).unwrap();
        let dir = d.join("up");
        let (to, already) = stage(&c, &dir).unwrap();
        assert!(!already);
        assert_eq!(to, dir.join(format!("{}-My_Hen__1_.png", &c.sha256[..12])));
        assert_eq!(std::fs::read(&to).unwrap(), b"hen");
        assert_eq!(stage(&c, &dir).unwrap(), (to.clone(), true));
        // a damaged staged file is replaced
        std::fs::write(&to, b"bad").unwrap();
        assert_eq!(stage(&c, &dir).unwrap(), (to.clone(), false));
        assert_eq!(std::fs::read(&to).unwrap(), b"hen");
        // no temp files left
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        // the staged file given again is itself: no `<hash12>-<hash12>-` copy, the name kept
        let again = check(&to, None).unwrap();
        assert_eq!(again.name, "My_Hen__1_.png");
        assert_eq!(stage(&again, &dir).unwrap(), (to.clone(), true));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn only_a_files_own_hash_prefix_comes_off() {
        let sha = "abcdef0123456789ffff";
        assert_eq!(unstaged_name("abcdef012345-hen.png", sha), "hen.png");
        assert_eq!(unstaged_name("ABCDEF012345-hen.png", sha), "hen.png");
        assert_eq!(unstaged_name("000000000000-hen.png", sha), "000000000000-hen.png");
        assert_eq!(unstaged_name("abcdef012345-", sha), "abcdef012345-");
        assert_eq!(unstaged_name("abcdef012345.png", sha), "abcdef012345.png");
        assert_eq!(unstaged_name("hen.png", sha), "hen.png");
        assert_eq!(unstaged_name("abé.png", sha), "abé.png");
    }

    #[test]
    fn the_call_is_open_cloud_invokes_assets_upload() {
        let c = Checked { file: "x/hen.glb".into(), name: "hen.glb".into(), sha256: "0123456789abcdef".into(), bytes: 1, asset_type: "Model".into() };
        let v = invoke(&c, Path::new("/u/RobloxUploads/0123456789ab-hen.glb"), Some(Creator::Group(42)));
        assert_eq!((v["method"].as_str(), v["endpoint"].as_str()), (Some("POST"), Some("/assets/v1/assets")));
        assert_eq!(v["files"], json!([{"name": "fileContent", "path": "/u/RobloxUploads/0123456789ab-hen.glb"}]));
        assert_eq!(v["scopes"], json!(["asset:read", "asset:write"]));
        let body: Value = serde_json::from_str(v["body"].as_str().unwrap()).unwrap();
        assert_eq!(body["request"]["assetType"], "Model");
        assert_eq!(body["request"]["displayName"], "hen");
        assert_eq!(body["request"]["creationContext"]["creator"], json!({"groupId": "42"}));
        let v = invoke(&c, Path::new("/s"), Some(Creator::User(7)));
        assert!(v["body"].as_str().unwrap().contains(r#""userId":"7""#));
        let v = invoke(&c, Path::new("/s"), None);
        assert!(v["body"].as_str().unwrap().contains(CREATOR_PLACEHOLDER));
        assert_eq!(display_name(&"a".repeat(80)).len(), 50);
        assert_eq!(display_name(".png"), ".png");
    }

    fn entry(sha: &str, id: u64) -> Entry {
        Entry { sha256: sha.into(), asset_id: id, asset_type: "Image".into(), name: "a.png".into(), date: "2026-12-13T00:00:00Z".into(), uploader: "t".into(), moderation: None }
    }

    #[test]
    fn the_ledger_starts_empty_refuses_a_second_id_and_saves_sorted() {
        let d = temp("ledger");
        let path = Ledger::path(&d.join("default.project.json"));
        assert_eq!(path, d.join(LEDGER));
        let mut l = Ledger::load(&path).unwrap();
        assert!(l.uploads.is_empty());
        assert_eq!(l.put(entry("bb", 2)), Put::Added);
        assert_eq!(l.put(entry("aa", 1)), Put::Added);
        assert_eq!(l.put(entry("bb", 3)), Put::Clash(2));
        let mut m = entry("bb", 2);
        m.moderation = Some("Approved".into());
        assert_eq!(l.put(m), Put::Same);
        assert_eq!(l.put(entry("bb", 2)), Put::Same);
        assert_eq!(l.find("bb").unwrap().moderation.as_deref(), Some("Approved"));
        l.save(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 6, "{text}");
        assert!(lines[2].contains("\"aa\"") && lines[3].contains("\"bb\""), "{text}");
        assert_eq!(Ledger::load(&path).unwrap().uploads.len(), 2);
        std::fs::write(&path, "nope").unwrap();
        assert!(Ledger::load(&path).unwrap_err().contains("isn't an uploads ledger"));
        Ledger::default().save(&path).unwrap();
        assert!(Ledger::load(&path).unwrap().uploads.is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn uploader_prefers_the_flag_then_the_env() {
        assert_eq!(uploader(Some("card-7"), Some("env"), Path::new(".")), "card-7");
        assert_eq!(uploader(None, Some("env"), Path::new(".")), "env");
        assert!(!uploader(Some(" "), None, &std::env::temp_dir()).is_empty());
    }

    #[test]
    fn shell_words_quote_only_when_needed() {
        assert_eq!(shell_word("/a/b.png"), "/a/b.png");
        assert_eq!(shell_word("/a/my hen.png"), "'/a/my hen.png'");
        assert_eq!(shell_word("it's.png"), "'it'\\''s.png'");
    }
}

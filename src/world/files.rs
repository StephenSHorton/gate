//! The `world/` folder in git (design 4.1).
//!
//! ```text
//! world/
//!   units.json            [{id, path, class, note?}]: the declared units
//!   units/<id>.rbxm       the unit as Studio serialized it (bytes kept exactly)
//! ```
//!
//! A project has a world when its project file says where: `"gate": {"world": "world"}` (a
//! folder relative to the project file). `.gitattributes` keeps unit bytes exact and diffs them
//! through `gate world textconv` (`-text diff=gate-world -merge`); the driver itself is git
//! config (`diff.gate-world.textconv`), set by `gate world add` and `pull`.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// One declared unit.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct UnitDecl {
    pub id: String,
    /// Where its root lives: `Workspace.Map.Harbor` (a service, then names).
    pub path: String,
    pub class: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// A project's world folder.
#[derive(Clone, Debug)]
pub struct World {
    pub project: PathBuf,
    /// The folder, absolute.
    pub dir: PathBuf,
}

pub const ATTR_DRIVER: &str = "gate-world";

/// 1-40 of `a-z 0-9 _ -`, starting with a letter or digit: it names a file and an attribute.
pub fn valid_unit_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 40 && id.as_bytes()[0].is_ascii_alphanumeric() && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// A unit id made from a path's last name: `Workspace.Map.Harbor` -> `harbor`.
pub fn id_from_path(path: &str) -> String {
    let last = path.rsplit('.').next().unwrap_or(path);
    let mut id: String = last.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' }).collect();
    id = id.trim_matches('-').to_string();
    while id.contains("--") {
        id = id.replace("--", "-");
    }
    id.truncate(40);
    if id.is_empty() {
        "unit".into()
    } else {
        id
    }
}

/// A unit path's names: a service first, then at least one name; no empty names.
pub fn split_path(path: &str) -> Result<Vec<String>, String> {
    let parts: Vec<String> = path.split('.').map(String::from).collect();
    if parts.len() < 2 || parts.iter().any(|p| p.is_empty()) {
        return Err(format!(
            "{path:?} isn't a unit path: give the service and the names down to the unit's root, dot-separated, e.g. Workspace.Map.Harbor (names containing dots can't be units yet)"
        ));
    }
    Ok(parts)
}

/// The declared unit at, inside or above `path`, other than `except`.
pub fn overlapping<'a>(units: &'a [UnitDecl], path: &str, except: Option<&str>) -> Option<&'a UnitDecl> {
    let under = |a: &str, b: &str| a == b || a.starts_with(&format!("{b}."));
    units.iter().filter(|u| Some(u.id.as_str()) != except).find(|u| under(path, &u.path) || under(&u.path, path))
}

impl World {
    /// The world of `project_file` (`gate.world`). The error says how to add one.
    pub fn find(project_file: &Path) -> Result<World, String> {
        let text = std::fs::read_to_string(project_file).map_err(|e| format!("project file {}: {e}. Run in the project folder or pass --project <file>", project_file.display()))?;
        let v: Value = serde_json::from_str(&text).map_err(|e| format!("{} isn't JSON: {e}", project_file.display()))?;
        let Some(rel) = v.pointer("/gate/world") else {
            return Err(format!(
                "{} has no world folder. Add \"gate\": {{\"world\": \"world\"}} to it (a folder next to the project file; units go in world/units.json and world/units/<id>.rbxm), commit that, and run the command again",
                project_file.display()
            ));
        };
        let rel = rel.as_str().filter(|s| !s.is_empty()).ok_or_else(|| format!("{}: gate.world must be a folder name (a string)", project_file.display()))?;
        let folder = project_file.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        let folder = std::path::absolute(folder).unwrap_or(folder.to_path_buf());
        Ok(World { project: project_file.to_path_buf(), dir: folder.join(rel) })
    }

    pub fn units_file(&self) -> PathBuf {
        self.dir.join("units.json")
    }

    pub fn unit_file(&self, id: &str) -> PathBuf {
        self.dir.join("units").join(format!("{id}.rbxm"))
    }

    /// `units.json`; none yet is an empty list. Ids and paths are checked here, not only by
    /// `gate world add`: a merged or hand-edited id names a file (`units/<id>.rbxm`).
    pub fn load_units(&self) -> Result<Vec<UnitDecl>, String> {
        let f = self.units_file();
        let units: Vec<UnitDecl> = match std::fs::read_to_string(&f) {
            Ok(t) => serde_json::from_str(&t).map_err(|e| format!("{} isn't a list of units ({e}); fix it by hand or take it from main", f.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
            Err(e) => return Err(format!("read {}: {e}", f.display())),
        };
        let mut seen = std::collections::HashSet::new();
        for u in &units {
            if !valid_unit_id(&u.id) {
                return Err(format!(
                    "{}: {:?} can't be a unit id (1-40 of a-z, 0-9, _ and -, starting with a letter or digit); fix it by hand or take it from main",
                    f.display(),
                    u.id
                ));
            }
            if !seen.insert(u.id.as_str()) {
                return Err(format!("{}: unit {} is declared twice; keep one", f.display(), u.id));
            }
            split_path(&u.path).map_err(|e| format!("{}: unit {}: {e}", f.display(), u.id))?;
        }
        Ok(units)
    }

    /// Writes `units.json`, sorted by id, one unit per line.
    pub fn save_units(&self, units: &[UnitDecl]) -> Result<(), String> {
        let mut list = units.to_vec();
        list.sort_by(|a, b| a.id.cmp(&b.id));
        let mut text = String::from("[\n");
        for (i, u) in list.iter().enumerate() {
            text.push_str("  ");
            text.push_str(&serde_json::to_string(u).unwrap());
            text.push_str(if i + 1 < list.len() { ",\n" } else { "\n" });
        }
        text.push_str("]\n");
        std::fs::create_dir_all(&self.dir).map_err(|e| format!("create {}: {e}", self.dir.display()))?;
        std::fs::write(self.units_file(), text).map_err(|e| format!("write {}: {e}", self.units_file().display()))
    }

    /// Writes a unit's bytes exactly as given.
    pub fn write_unit(&self, id: &str, bytes: &[u8]) -> Result<PathBuf, String> {
        let f = self.unit_file(id);
        std::fs::create_dir_all(f.parent().unwrap()).map_err(|e| format!("create {}: {e}", f.parent().unwrap().display()))?;
        std::fs::write(&f, bytes).map_err(|e| format!("write {}: {e}", f.display()))?;
        Ok(f)
    }

    /// Makes git keep unit bytes exact and diff them in words: the `.gitattributes` line at the
    /// repo's top and the textconv driver in its config. Returns what it changed.
    pub fn ensure_git(&self) -> Result<Vec<String>, String> {
        let mut done = vec![];
        let Some(top) = crate::copies::worktree_of(&self.dir.parent().map(Path::to_path_buf).unwrap_or(self.dir.clone())).0 else {
            return Ok(done);
        };
        let top = crate::server::canonical(&top).unwrap_or(top);
        let dir = crate::server::canonical(&self.dir).unwrap_or(self.dir.clone());
        let rel = dir.strip_prefix(&top).map(|r| r.to_string_lossy().replace('\\', "/")).unwrap_or_else(|_| "world".into());
        let line = format!("{}/**/*.rbxm -text diff={ATTR_DRIVER} -merge", if rel.is_empty() { "." } else { &rel });
        let ga = top.join(".gitattributes");
        let old = std::fs::read_to_string(&ga).unwrap_or_default();
        if !old.lines().any(|l| l.trim() == line) {
            let mut text = old.clone();
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(&line);
            text.push('\n');
            std::fs::write(&ga, text).map_err(|e| format!("write {}: {e}", ga.display()))?;
            done.push(format!("added `{line}` to {}", ga.display()));
        }
        let cmd = textconv_command();
        let key = format!("diff.{ATTR_DRIVER}.textconv");
        let cur = crate::land::git(&top, &["config", "--get", &key]).unwrap_or_default();
        if cur != cmd {
            crate::land::git(&top, &["config", &key, &cmd])?;
            done.push(format!("set git config {key} = {cmd}"));
        }
        Ok(done)
    }
}

/// The textconv command. The config is the repo's (every worktree shares it) and outlives the
/// gate that wrote it, and a textconv that fails makes `git diff`, `git log -p` and `git show`
/// die. So it is a shell function (git runs textconv through `sh`, Git for Windows too): this
/// gate's full path when PATH's `gate` is another one, then PATH's `gate`, and when neither can
/// (a deleted worktree build, a gate from before `world`) a line with the file's git hash.
pub fn textconv_command() -> String {
    let fallback = r#"echo "(unit file; gate world textconv unavailable) $(git hash-object "$1")""#;
    let tries = match textconv_exe() {
        Some(exe) => format!(r#""{exe}" world textconv "$1" 2>/dev/null || gate world textconv "$1" 2>/dev/null"#),
        None => r#"gate world textconv "$1" 2>/dev/null"#.to_string(),
    };
    format!("f() {{ {tries} || {fallback}; }}; f")
}

/// This gate's full path, when the `gate` on PATH isn't this gate.
fn textconv_exe() -> Option<String> {
    let me = std::env::current_exe().ok().and_then(|p| crate::server::canonical(&p).ok());
    let on_path = std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths).find_map(|d| {
            let f = d.join(if cfg!(windows) { "gate.exe" } else { "gate" });
            f.is_file().then(|| crate::server::canonical(&f).ok()).flatten()
        })
    });
    match (me, on_path) {
        (Some(a), Some(b)) if a == b => None,
        (Some(a), _) => Some(a.to_string_lossy().replace('\\', "/")),
        (None, _) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_paths_and_nesting() {
        assert!(valid_unit_id("harbor-2") && !valid_unit_id("Harbor") && !valid_unit_id("-x") && !valid_unit_id(""));
        assert_eq!(id_from_path("Workspace.Map.Harbor Crane"), "harbor-crane");
        assert!(split_path("Workspace").is_err() && split_path("Workspace..X").is_err());
        let units = vec![UnitDecl { id: "map".into(), path: "Workspace.Map".into(), class: "Folder".into(), note: None }];
        assert_eq!(overlapping(&units, "Workspace.Map.Harbor", None).map(|u| u.id.as_str()), Some("map"));
        assert_eq!(overlapping(&units, "Workspace", None).map(|u| u.id.as_str()), Some("map"));
        assert!(overlapping(&units, "Workspace.Mapper", None).is_none());
        assert!(overlapping(&units, "Workspace.Map", Some("map")).is_none());
    }
}

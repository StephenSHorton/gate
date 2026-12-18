//! The `world/` folder in git (design 4.1).
//!
//! ```text
//! world/
//!   units.json            [{id, path, class, owned?, note?}]: the declared units
//!   units/<id>.rbxm       the unit as Studio serialized it (bytes kept exactly)
//!   units/<id>.refs.json  [{instance, property, target}]: references from inside the unit to
//!                         instances outside it (they serialize as nil), recorded at pull
//!   units/<id>.joints.json  [{class, name, parent, part0, part1, c0, c1, enabled}]: Weld and
//!                         Motor6D joints to a part outside the unit, which serialization drops
//!                         whole (design 5.4); recorded at pull, made again after a land writes
//!   units/<id>.built.json  what a builder made the unit from (`world::built`: the inputs' blob
//!                         ids at pull), only for units the project declares a build for
//!   terrain/              terrain boxes (`world::terrain`: terrain.json, slots.json, <box>.rbxm,
//!                         <box>.vox)
//! ```
//!
//! `gate land` lands every declared unit into the shared place, merged per property with what
//! people changed there since the last land (W4, `world::merge`). An **owned** unit
//! (`"owned": true`) is one the code builds (W4a); people's edits inside it are merged the same
//! way, and reach git only when someone builds them into the unit in a copy.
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
    /// Code owns it: `gate land` lands it into the shared place (whole, compare-and-swap against
    /// what the last land left there).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub owned: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// A reference from inside a unit to an instance outside it (`ProceduralModel.Generator` -> a
/// ModuleScript in ReplicatedStorage, an `ObjectValue` -> a spawn). Serialization writes those
/// as nil, so the pull records them and every insert or replace (world push into a copy, land
/// into the shared place) points them again.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct OutRef {
    /// The instance holding the reference: its `GateId`, else `path:<path from the unit's root,
    /// the root's name first>`.
    pub instance: String,
    /// The reference property (`Generator`, `Value`, `Part1`, ...).
    pub property: String,
    /// What it points at: a dot path from the DataModel, service first
    /// (`ReplicatedStorage.Generators.Shelf`). Resolved by path, so a target in another unit
    /// works too.
    pub target: String,
}

/// A joint inside a unit whose other part is outside it (`Weld`, `Motor6D`, any
/// `JointInstance`): serialization drops the joint itself, not just the reference (design 5.4),
/// so the pull records it whole in `units/<id>.joints.json`, and a land or push that inserts its
/// parent makes it again. A joint a person deleted in place stays deleted: only a fresh parent
/// gets its joints back.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Joint {
    pub class: String,
    pub name: String,
    /// The `GateId` of the instance it sits under.
    pub parent: String,
    /// `gid:<GateId>` for a part inside the unit, else a dot path from the DataModel; "" for nil.
    pub part0: String,
    pub part1: String,
    /// Tagged `CF` values (`world::value`), as the plugin read them.
    pub c0: Value,
    pub c1: Value,
    #[serde(default = "yes")]
    pub enabled: bool,
}

fn yes() -> bool {
    true
}

/// Parses a `units/<id>.joints.json` text.
pub fn parse_joints(text: &str, label: &str) -> Result<Vec<Joint>, String> {
    serde_json::from_str(text).map_err(|e| format!("{label} isn't a list of joints ({e}); pull the unit again (gate world pull) or take the file from main"))
}

/// Parses a `units.json` text (`label` names it in errors), checking ids and paths: a merged or
/// hand-edited id names a file (`units/<id>.rbxm`).
pub fn parse_units(text: &str, label: &str) -> Result<Vec<UnitDecl>, String> {
    let units: Vec<UnitDecl> = serde_json::from_str(text).map_err(|e| format!("{label} isn't a list of units ({e}); fix it by hand or take it from main"))?;
    let mut seen = std::collections::HashSet::new();
    for u in &units {
        if !valid_unit_id(&u.id) {
            return Err(format!("{label}: {:?} can't be a unit id (1-40 of a-z, 0-9, _ and -, starting with a letter or digit); fix it by hand or take it from main", u.id));
        }
        if !seen.insert(u.id.as_str()) {
            return Err(format!("{label}: unit {} is declared twice; keep one", u.id));
        }
        split_path(&u.path).map_err(|e| format!("{label}: unit {}: {e}", u.id))?;
    }
    Ok(units)
}

/// Parses a `units/<id>.refs.json` text.
pub fn parse_refs(text: &str, label: &str) -> Result<Vec<OutRef>, String> {
    serde_json::from_str(text).map_err(|e| format!("{label} isn't a list of references ({e}); pull the unit again (gate world pull) or take the file from main"))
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

/// Whether a place has retired Coord for world edits (W10, decision D16): `"gate":
/// {"coordRetired": true}` in its project file, beside `"world"`. A git file, not a place
/// attribute (decision D3 dropped soft claims, so nothing needs a store in the place), and a key
/// older gates ignore. Absent or `false`: Coord claims still guard live world edits there. It
/// counts only with a world folder (`gate.world`): units are what replace Coord. Read by
/// `gate world coord` and `gate world status`; the skill tells agents to check it.
/// Ok((retired, warning)).
pub fn coord_retired(project_text: &str, label: &str) -> Result<(bool, Option<String>), String> {
    let v: Value = serde_json::from_str(project_text).map_err(|e| format!("{label} isn't JSON: {e}"))?;
    let flag = match v.pointer("/gate/coordRetired") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(other) => return Err(format!("{label}: gate.coordRetired must be true or false, not {other}")),
    };
    let has_world = v.pointer("/gate/world").and_then(Value::as_str).is_some_and(|s| !s.is_empty());
    if flag && !has_world {
        return Ok((false, Some(format!("{label} sets gate.coordRetired but has no world folder (gate.world), so Coord still guards live world edits here"))));
    }
    Ok((flag, None))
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
        match std::fs::read_to_string(&f) {
            Ok(t) => parse_units(&t, &f.display().to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(vec![]),
            Err(e) => Err(format!("read {}: {e}", f.display())),
        }
    }

    pub fn refs_file(&self, id: &str) -> PathBuf {
        self.dir.join("units").join(format!("{id}.refs.json"))
    }

    /// The unit's outside references (none when there is no sidecar).
    pub fn load_refs(&self, id: &str) -> Result<Vec<OutRef>, String> {
        let f = self.refs_file(id);
        match std::fs::read_to_string(&f) {
            Ok(t) => parse_refs(&t, &f.display().to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(vec![]),
            Err(e) => Err(format!("read {}: {e}", f.display())),
        }
    }

    /// Writes the sidecar sorted, one reference per line; with none, removes it.
    pub fn save_refs(&self, id: &str, refs: &[OutRef]) -> Result<(), String> {
        let f = self.refs_file(id);
        if refs.is_empty() {
            return match std::fs::remove_file(&f) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("remove {}: {e}", f.display())),
                _ => Ok(()),
            };
        }
        let mut list = refs.to_vec();
        list.sort();
        list.dedup();
        let lines: Vec<String> = list.iter().map(|r| format!("  {}", serde_json::to_string(r).unwrap())).collect();
        std::fs::create_dir_all(f.parent().unwrap()).map_err(|e| format!("create {}: {e}", f.parent().unwrap().display()))?;
        std::fs::write(&f, format!("[\n{}\n]\n", lines.join(",\n"))).map_err(|e| format!("write {}: {e}", f.display()))
    }

    /// The unit's build record (`world::built`).
    pub fn built_file(&self, id: &str) -> PathBuf {
        self.dir.join("units").join(format!("{id}.built.json"))
    }

    pub fn joints_file(&self, id: &str) -> PathBuf {
        self.dir.join("units").join(format!("{id}.joints.json"))
    }

    /// The unit's joints to outside it (none when there is no sidecar).
    pub fn load_joints(&self, id: &str) -> Result<Vec<Joint>, String> {
        let f = self.joints_file(id);
        match std::fs::read_to_string(&f) {
            Ok(t) => parse_joints(&t, &f.display().to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(vec![]),
            Err(e) => Err(format!("read {}: {e}", f.display())),
        }
    }

    /// Writes the joints sidecar, one joint per line; with none, removes it.
    pub fn save_joints(&self, id: &str, joints: &[Joint]) -> Result<(), String> {
        let f = self.joints_file(id);
        if joints.is_empty() {
            return match std::fs::remove_file(&f) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("remove {}: {e}", f.display())),
                _ => Ok(()),
            };
        }
        let lines: Vec<String> = joints.iter().map(|j| format!("  {}", serde_json::to_string(j).unwrap())).collect();
        std::fs::create_dir_all(f.parent().unwrap()).map_err(|e| format!("create {}: {e}", f.parent().unwrap().display()))?;
        std::fs::write(&f, format!("[\n{}\n]\n", lines.join(",\n"))).map_err(|e| format!("write {}: {e}", f.display()))
    }

    /// Writes `units.json`, sorted by id, one unit per line.
    pub fn save_units(&self, units: &[UnitDecl]) -> Result<(), String> {
        // the same units in another order (a person's, say): the file stays as it is
        if let Ok(now) = self.load_units() {
            let key = |l: &[UnitDecl]| {
                let mut v: Vec<String> = l.iter().map(|u| serde_json::to_string(u).unwrap()).collect();
                v.sort();
                v
            };
            if self.units_file().exists() && key(&now) == key(units) {
                return Ok(());
            }
        }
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
        let rel = if rel.is_empty() { "." } else { &rel };
        // units and terrain regions, and terrain voxels (design 6). terrain.json and slots.json
        // stay plain text, so git merges them by line: two branches that each add a range (or a
        // slot) at the same place conflict there, with markers a person or agent can resolve
        // build records (`world::built`, design D9): any change on both sides conflicts, never a
        // text merge that could call a stale unit fresh; they keep git's text diff
        let lines = [
            format!("{rel}/**/*.rbxm -text diff={ATTR_DRIVER} -merge"),
            format!("{rel}/terrain/*.vox -text diff={ATTR_DRIVER} -merge"),
            format!("{rel}/units/*.built.json -merge"),
        ];
        let ga = top.join(".gitattributes");
        for line in lines {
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
    fn coord_retired_reads_the_project_switch() {
        let p = |t: &str| coord_retired(t, "p.json");
        // absent, null or false: Coord still guards live world edits
        assert_eq!(p(r#"{"gate":{"world":"world"}}"#), Ok((false, None)));
        assert_eq!(p(r#"{"name":"x"}"#), Ok((false, None)));
        assert_eq!(p(r#"{"gate":{"world":"world","coordRetired":false}}"#), Ok((false, None)));
        assert_eq!(p(r#"{"gate":{"world":"world","coordRetired":null}}"#), Ok((false, None)));
        assert_eq!(p(r#"{"gate":{"world":"world","coordRetired":true}}"#), Ok((true, None)));
        // set without a world folder: not retired, and a warning says why
        let (r, w) = p(r#"{"gate":{"coordRetired":true}}"#).unwrap();
        assert!(!r && w.unwrap().contains("no world folder"));
        // anything but a bool is an error naming the key
        assert!(p(r#"{"gate":{"world":"world","coordRetired":"yes"}}"#).unwrap_err().contains("gate.coordRetired must be true or false"));
        assert!(p("not json").is_err());
    }

    #[test]
    fn ensure_git_marks_build_records_no_merge() {
        let d = std::env::temp_dir().join(format!("gate-files-ensure-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("place/world")).unwrap();
        crate::land::git(&d, &["init", "-q"]).unwrap();
        let w = World { project: d.join("place/default.project.json"), dir: d.join("place/world") };
        let done = w.ensure_git().unwrap();
        assert!(done.iter().any(|l| l.contains("place/world/units/*.built.json -merge")), "{done:?}");
        let ga = std::fs::read_to_string(d.join(".gitattributes")).unwrap();
        assert!(ga.lines().any(|l| l == "place/world/units/*.built.json -merge"), "{ga}");
        // git reads it: no merge driver for records, a text diff kept
        let attrs = crate::land::git(&d, &["check-attr", "merge", "diff", "--", "place/world/units/a.built.json"]).unwrap();
        assert!(attrs.contains("merge: unset") && attrs.contains("diff: unspecified"), "{attrs}");
        // a second run adds nothing
        assert!(w.ensure_git().unwrap().iter().all(|l| !l.contains(".gitattributes")));
        assert_eq!(w.built_file("a"), d.join("place/world/units/a.built.json"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn ids_paths_and_nesting() {
        assert!(valid_unit_id("harbor-2") && !valid_unit_id("Harbor") && !valid_unit_id("-x") && !valid_unit_id(""));
        assert_eq!(id_from_path("Workspace.Map.Harbor Crane"), "harbor-crane");
        assert!(split_path("Workspace").is_err() && split_path("Workspace..X").is_err());
        let units = vec![UnitDecl { id: "map".into(), path: "Workspace.Map".into(), class: "Folder".into(), owned: false, note: None }];
        assert_eq!(overlapping(&units, "Workspace.Map.Harbor", None).map(|u| u.id.as_str()), Some("map"));
        assert_eq!(overlapping(&units, "Workspace", None).map(|u| u.id.as_str()), Some("map"));
        assert!(overlapping(&units, "Workspace.Mapper", None).is_none());
        assert!(overlapping(&units, "Workspace.Map", Some("map")).is_none());
    }
}

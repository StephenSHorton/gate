//! Turns the scripts Studio sent into files.
//!
//! Naming follows Roblox Script Sync, so the mirror reads the same as a synced folder:
//! `Name.luau` ModuleScript, `Name.server.luau` Script (Server or Legacy), `Name.client.luau`
//! Script (Client), `Name.local.luau` LocalScript, and `Name/init.<kind>.luau` for a script
//! that has scripts below it.
//!
//! Instances are identified by the plugin's per-session ids, not by name, because a place can
//! hold many siblings with the same name (every `Part` with its own `Script`). Siblings whose
//! names collide on a case-insensitive file system get `~2`, `~3` in id order, which is the
//! order the plugin first met them (Studio's child order).

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;

pub type Id = u64;

/// One instance on the way from a service down to a script.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Link {
    pub id: Id,
    pub name: String,
    pub class: String,
}

/// A script as the plugin sends it. `chain[0]` is the service, the last link is the script.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct ScriptMsg {
    pub id: Id,
    pub chain: Vec<Link>,
    #[serde(default, rename = "runContext", skip_serializing_if = "Option::is_none")]
    pub run_context: Option<String>,
    /// The script's `GateHash` attribute: the hash of the project text gate last delivered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stamp: Option<String>,
    /// The script's `GateLand` attribute: `<repoId>:<sha>` of the land that last wrote it
    /// (world design section 8, Layer 3). Only `gate land` sets it; protocol 9.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub land: Option<String>,
    pub source: String,
    /// Its `GateProps` stamp and what of it Studio changed (protocol 8; `$properties`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub props: Option<PropsMsg>,
}

/// What the plugin reports about an instance carrying `GateProps` (design
/// `docs/design/models.md`): the raw stamp, the keys whose live value differs from the stamped
/// base, and the live text of keys stamped by hash (long strings), which serve compares itself.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct PropsMsg {
    pub stamp: String,
    #[serde(default)]
    pub edited: Vec<String>,
    #[serde(default)]
    pub texts: BTreeMap<String, String>,
    /// Live values of edited keys holding a string, number or bool (protocol 10 plugins), so a
    /// push sees when Studio already holds what the project wants.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub values: BTreeMap<String, serde_json::Value>,
}

impl ScriptMsg {
    /// Coord-style dotted path of raw names, e.g. `ServerScriptService.Warehouse.World`.
    pub fn dotted(&self) -> String {
        self.chain.iter().map(|l| l.name.as_str()).collect::<Vec<_>>().join(".")
    }
    pub fn class(&self) -> &str {
        self.chain.last().map(|l| l.class.as_str()).unwrap_or("")
    }
}

/// A container the plugin reports by itself (not only as a link on some script's chain): one
/// gate created or adopted (it carries the `GateFolder` attribute), or one a push's `dir` op
/// found already there. Folders produce no mirror files; they let a push see containers that
/// hold no scripts, and delete gate's own empty ones.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct FolderMsg {
    pub id: Id,
    /// From the service down to the folder itself.
    pub chain: Vec<Link>,
    /// Carries the `GateFolder` attribute: gate created (or adopted) it.
    #[serde(default)]
    pub gate: bool,
    /// Holds or carries something gate didn't write: attributes or tags of its own, or a child
    /// that is neither a script nor a gate folder. Gate never deletes such a folder.
    #[serde(default)]
    pub foreign: bool,
    /// Carries attributes or tags other than gate's own (`GateFolder`, `GateProps` and what that
    /// stamp lists). Such a folder is never
    /// swapped for a script (its children could move, its own attributes couldn't). Unknown
    /// counts as yes.
    #[serde(default = "yes")]
    pub extras: bool,
    /// Its `GateProps` stamp, when it carries one (protocol 8).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub props: Option<PropsMsg>,
    /// The raw `GateModel` attribute of a delivered model's root (protocol 11, design
    /// `docs/design/models.md` 4.3). Nothing inside a model is ever reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// A `LocalizationTable` carrying `GateTable` (protocol 11): the raw stamp and whether its
    /// entries differ from what the stamp says gate set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub table: Option<TableMsg>,
    /// A `LocalizationTable` with no `GateTable` that holds entries (or whose entries the plugin
    /// couldn't read): gate didn't set them (its `table` op failed or never ran), so a gate-made
    /// table like that is a person's now and is never deleted.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unstamped_entries: bool,
}

/// What the plugin reports about a table carrying `GateTable`.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct TableMsg {
    pub stamp: String,
    #[serde(default)]
    pub edited: bool,
}

fn yes() -> bool {
    true
}

/// A service carrying `GateProps` (plugin feature `serviceProps`, no protocol bump): the
/// project's `$properties`/`$attributes` on the service node, delivered by the per-key `props`
/// op. Sent in the scripts post's own `services` list (never in `folders`: a service is not a
/// folder, and older serves refuse one there). `props` None: the stamp went (removed).
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct ServiceMsg {
    pub name: String,
    #[serde(default)]
    pub class: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub props: Option<PropsMsg>,
}

impl FolderMsg {
    pub fn path(&self) -> Vec<String> {
        self.chain.iter().map(|l| l.name.clone()).collect()
    }
    pub fn class(&self) -> &str {
        self.chain.last().map(|l| l.class.as_str()).unwrap_or("")
    }
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct TreeEntry {
    pub file: String,
    pub path: String,
    pub class: String,
    #[serde(rename = "runContext", skip_serializing_if = "Option::is_none")]
    pub run_context: Option<String>,
}

#[derive(Debug, Default)]
pub struct Plan {
    /// Path relative to the mirror root (always `src/...`, `/` separators) to file contents.
    pub files: BTreeMap<String, String>,
    pub tree: Vec<TreeEntry>,
}

/// Every script of one place, keyed by plugin id, plus the folders the plugin reports.
#[derive(Clone, Debug, Default)]
pub struct Place {
    pub scripts: BTreeMap<Id, ScriptMsg>,
    pub folders: BTreeMap<Id, FolderMsg>,
    /// Services carrying `GateProps`, by name (plugin feature `serviceProps`).
    pub services: BTreeMap<String, ServiceMsg>,
}

const SCRIPT_CLASSES: [&str; 3] = ["Script", "LocalScript", "ModuleScript"];

impl Place {
    pub fn upsert(&mut self, s: ScriptMsg) -> Result<(), String> {
        let last = s.chain.last().ok_or_else(|| format!("script {} has an empty chain", s.id))?;
        if last.id != s.id {
            return Err(format!("script {}: last chain link is {}, not the script", s.id, last.id));
        }
        if !SCRIPT_CLASSES.contains(&last.class.as_str()) {
            return Err(format!("script {}: class {} is not a script", s.id, last.class));
        }
        self.scripts.insert(s.id, s);
        Ok(())
    }

    pub fn remove(&mut self, id: Id) -> Option<ScriptMsg> {
        self.scripts.remove(&id)
    }

    pub fn upsert_folder(&mut self, f: FolderMsg) -> Result<(), String> {
        let last = f.chain.last().ok_or_else(|| format!("folder {} has an empty chain", f.id))?;
        if last.id != f.id {
            return Err(format!("folder {}: last chain link is {}, not the folder", f.id, last.id));
        }
        if f.chain.len() < 2 {
            return Err(format!("folder {}: a service is not a folder", f.id));
        }
        if self.scripts.contains_key(&f.id) {
            return Err(format!("folder {}: already known as a script", f.id));
        }
        self.folders.insert(f.id, f);
        Ok(())
    }

    /// A service's report: its stamp, or (`props` None) that it carries none any more.
    pub fn upsert_service(&mut self, m: ServiceMsg) {
        if m.props.is_some() {
            self.services.insert(m.name.clone(), m);
        } else {
            self.services.remove(&m.name);
        }
    }

    /// Forgets a folder. Returns whether it was known.
    pub fn remove_folder(&mut self, id: Id) -> bool {
        self.folders.remove(&id).is_some()
    }

    pub fn plan(&self) -> Plan {
        // Latest name and class of every instance on some script's chain.
        let mut nodes: HashMap<Id, (&str, &str, Option<Id>)> = HashMap::new();
        for s in self.scripts.values() {
            let mut parent = None;
            for l in &s.chain {
                nodes.insert(l.id, (l.name.as_str(), l.class.as_str(), parent));
                parent = Some(l.id);
            }
        }
        let mut children: BTreeMap<Option<Id>, BTreeSet<Id>> = BTreeMap::new();
        for (&id, &(_, _, parent)) in &nodes {
            children.entry(parent).or_default().insert(id);
        }

        let mut plan = Plan::default();
        // (parent, its folder, the init file name a script parent already uses in that folder)
        let mut stack: Vec<(Option<Id>, String, Option<String>)> = vec![(None, "src".to_string(), None)];
        while let Some((parent, dir, init)) = stack.pop() {
            let Some(kids) = children.get(&parent) else { continue };
            // Names actually used in this folder, lowercased: NTFS and APFS ignore case.
            let mut taken: HashSet<String> = HashSet::new();
            if let Some(init) = init {
                taken.insert(init.to_lowercase());
            }
            for &id in kids {
                let (name, class, _) = nodes[&id];
                let has_kids = children.contains_key(&Some(id));
                let script = self.scripts.get(&id);
                let ext = script.map(|s| extension(class, s.run_context.as_deref())).unwrap_or("");
                // A leaf script uses "base+ext" in this folder; anything with children uses "base".
                let used = |b: &str| if has_kids || script.is_none() { b.to_string() } else { format!("{b}{ext}") };
                let escaped = escape(name);
                let mut base = escaped.clone();
                let mut n = 1;
                while taken.contains(&used(&base).to_lowercase()) {
                    n += 1;
                    base = format!("{escaped}~{n}");
                }
                taken.insert(used(&base).to_lowercase());
                if let Some(s) = script {
                    let file = if has_kids {
                        format!("{dir}/{base}/init{ext}")
                    } else {
                        format!("{dir}/{base}{ext}")
                    };
                    plan.tree.push(TreeEntry {
                        file: file.clone(),
                        path: s.dotted(),
                        class: class.to_string(),
                        run_context: s.run_context.clone(),
                    });
                    plan.files.insert(file, s.source.clone());
                }
                if has_kids {
                    let init = script.map(|_| format!("init{ext}"));
                    stack.push((Some(id), format!("{dir}/{base}"), init));
                }
            }
        }
        plan.tree.sort_by(|a, b| a.file.cmp(&b.file));
        plan
    }
}

pub fn extension(class: &str, run_context: Option<&str>) -> &'static str {
    match class {
        "LocalScript" => ".local.luau",
        "Script" if run_context == Some("Client") => ".client.luau",
        "Script" => ".server.luau",
        _ => ".luau",
    }
}

/// A file-system-safe name that round-trips: characters Windows refuses, `%` and `~` become
/// `%XX` (UTF-8 bytes), a trailing dot or space is escaped, reserved device names get their
/// first letter escaped, and the empty name is `%E`.
pub fn escape(name: &str) -> String {
    if name.is_empty() {
        return "%E".to_string();
    }
    let mut out = String::with_capacity(name.len());
    for c in name.chars() {
        if (c as u32) < 0x20 || c == '\u{7f}' || "<>:\"/\\|?*%~".contains(c) {
            let mut buf = [0u8; 4];
            for b in c.encode_utf8(&mut buf).bytes() {
                let _ = write!(out, "%{b:02X}");
            }
        } else {
            out.push(c);
        }
    }
    if out.ends_with('.') || out.ends_with(' ') {
        let last = out.pop().unwrap();
        let _ = write!(out, "%{:02X}", last as u32);
    }
    let stem = out.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit()
            && stem.as_bytes()[3] != b'0');
    if reserved {
        let first = out.remove(0);
        out = format!("%{:02X}{out}", first as u32);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(id: Id, name: &str, class: &str) -> Link {
        Link { id, name: name.into(), class: class.into() }
    }

    fn script(chain: Vec<Link>, rc: Option<&str>, src: &str) -> ScriptMsg {
        ScriptMsg { id: chain.last().unwrap().id, chain, run_context: rc.map(Into::into), stamp: None, land: None, source: src.into(), props: None }
    }

    #[test]
    fn escapes_unsafe_names() {
        assert_eq!(escape("World"), "World");
        assert_eq!(escape("a/b"), "a%2Fb");
        assert_eq!(escape("100%"), "100%25");
        assert_eq!(escape("x~2"), "x%7E2");
        assert_eq!(escape("end."), "end%2E");
        assert_eq!(escape("."), "%2E");
        assert_eq!(escape(""), "%E");
        assert_eq!(escape("con"), "%63on");
        assert_eq!(escape("COM1.luau"), "%43OM1.luau");
        assert_eq!(escape("COM0"), "COM0");
        assert_eq!(escape("Console"), "Console");
        assert_eq!(escape("tab\there"), "tab%09here");
    }

    #[test]
    fn script_sync_naming() {
        let mut p = Place::default();
        let sss = link(1, "ServerScriptService", "ServerScriptService");
        p.upsert(script(vec![sss.clone(), link(2, "Boot", "Script")], None, "boot")).unwrap();
        p.upsert(script(vec![sss.clone(), link(3, "Cl", "Script")], Some("Client"), "c")).unwrap();
        p.upsert(script(vec![sss.clone(), link(4, "Loc", "LocalScript")], None, "l")).unwrap();
        // a module with a module below it becomes a folder with init
        p.upsert(script(vec![sss.clone(), link(5, "World", "ModuleScript")], None, "w")).unwrap();
        p.upsert(script(vec![sss, link(5, "World", "ModuleScript"), link(6, "Util", "ModuleScript")], None, "u"))
            .unwrap();
        let plan = p.plan();
        let files: Vec<_> = plan.files.keys().cloned().collect();
        assert_eq!(
            files,
            vec![
                "src/ServerScriptService/Boot.server.luau",
                "src/ServerScriptService/Cl.client.luau",
                "src/ServerScriptService/Loc.local.luau",
                "src/ServerScriptService/World/Util.luau",
                "src/ServerScriptService/World/init.luau",
            ]
        );
        assert_eq!(plan.files["src/ServerScriptService/World/init.luau"], "w");
        assert_eq!(plan.tree.len(), 5);
        assert_eq!(plan.tree[3].path, "ServerScriptService.World.Util");
    }

    #[test]
    fn duplicate_siblings_get_suffixes_in_id_order() {
        let mut p = Place::default();
        let ws = link(1, "Workspace", "Workspace");
        // two Parts named "Part", each with a Script named "Script"
        p.upsert(script(vec![ws.clone(), link(10, "Part", "Part"), link(11, "Script", "Script")], None, "a")).unwrap();
        p.upsert(script(vec![ws.clone(), link(20, "Part", "Part"), link(21, "Script", "Script")], None, "b")).unwrap();
        // case-insensitive clash with a folder
        p.upsert(script(vec![ws, link(30, "part", "Folder"), link(31, "M", "ModuleScript")], None, "m")).unwrap();
        let plan = p.plan();
        assert_eq!(plan.files["src/Workspace/Part/Script.server.luau"], "a");
        assert_eq!(plan.files["src/Workspace/Part~2/Script.server.luau"], "b");
        assert_eq!(plan.files["src/Workspace/part~3/M.luau"], "m");
    }

    /// No planned file may equal another, or sit inside another file's path.
    fn assert_paths_distinct(plan: &Plan) {
        let lower: Vec<String> = plan.files.keys().map(|k| k.to_lowercase()).collect();
        for (i, a) in lower.iter().enumerate() {
            for (j, b) in lower.iter().enumerate() {
                assert!(i == j || a != b, "duplicate path {a}");
                assert!(!b.starts_with(&format!("{a}/")), "{a} is a file and a folder");
            }
        }
    }

    #[test]
    fn child_named_init_does_not_clash_with_parent_init() {
        let mut p = Place::default();
        let rs = link(1, "ReplicatedStorage", "ReplicatedStorage");
        let m = link(2, "Lib", "ModuleScript");
        p.upsert(script(vec![rs.clone(), m.clone()], None, "parent")).unwrap();
        p.upsert(script(vec![rs, m, link(3, "init", "ModuleScript")], None, "child")).unwrap();
        let plan = p.plan();
        assert_eq!(plan.files.len(), 2);
        assert_eq!(plan.files["src/ReplicatedStorage/Lib/init.luau"], "parent");
        assert_eq!(plan.files["src/ReplicatedStorage/Lib/init~2.luau"], "child");
        assert_paths_distinct(&plan);
    }

    #[test]
    fn file_and_folder_never_share_a_path() {
        let mut p = Place::default();
        let ws = link(1, "Workspace", "Workspace");
        // leaf ModuleScript "Foo" -> Foo.luau, and a Folder literally named "Foo.luau" holding a script
        p.upsert(script(vec![ws.clone(), link(2, "Foo", "ModuleScript")], None, "leaf")).unwrap();
        p.upsert(script(vec![ws.clone(), link(3, "Foo.luau", "Folder"), link(4, "X", "ModuleScript")], None, "x"))
            .unwrap();
        // two leaf scripts whose names differ only in case
        p.upsert(script(vec![ws.clone(), link(5, "Bar", "ModuleScript")], None, "a")).unwrap();
        p.upsert(script(vec![ws, link(6, "bar", "ModuleScript")], None, "b")).unwrap();
        let plan = p.plan();
        assert_eq!(plan.files.len(), 4);
        assert_eq!(plan.files["src/Workspace/Foo.luau"], "leaf");
        assert_eq!(plan.files["src/Workspace/Foo.luau~2/X.luau"], "x");
        assert_eq!(plan.files["src/Workspace/bar~2.luau"], "b");
        assert_paths_distinct(&plan);
    }

    #[test]
    fn rejects_bad_scripts() {
        let mut p = Place::default();
        assert!(p.upsert(ScriptMsg { id: 1, chain: vec![], run_context: None, stamp: None, land: None, source: String::new(), props: None }).is_err());
        assert!(p.upsert(script(vec![link(1, "W", "Workspace"), link(2, "P", "Part")], None, "")).is_err());
    }

    #[test]
    fn rename_of_ancestor_moves_files() {
        let mut p = Place::default();
        let rs = link(1, "ReplicatedStorage", "ReplicatedStorage");
        p.upsert(script(vec![rs.clone(), link(2, "Shared", "Folder"), link(3, "Config", "ModuleScript")], None, "c"))
            .unwrap();
        p.upsert(script(vec![rs, link(2, "Common", "Folder"), link(3, "Config", "ModuleScript")], None, "c")).unwrap();
        let plan = p.plan();
        assert_eq!(plan.files.keys().collect::<Vec<_>>(), vec!["src/ReplicatedStorage/Common/Config.luau"]);
    }
}

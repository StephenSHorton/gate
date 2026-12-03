//! Reads a Rojo-format project file and the files it points at, giving the instances the
//! project wants in Studio.
//!
//! Supported: `tree`, `$className`, `$path` (string or `{ "optional": ... }`), `globIgnorePaths`,
//! nested projects (a folder holding `default.project.json`, or a `$path` naming a
//! `*.project.json` file), folders, `init.*` scripts in Rojo's order, `.meta.json` `className`
//! for folders, and script files named the Rojo way (`.server.luau` Script, `.client.luau`
//! LocalScript, `.luau` ModuleScript, plus Script Sync's `.local.luau` LocalScript; `.lua` too).
//! Other files are skipped and counted. Models (`.rbxm`, `.model.json`) and `$properties` are not
//! delivered yet.

use globset::{Glob, GlobSet, GlobSetBuilder};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

/// One instance the project wants. `source` is set for scripts only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DInst {
    pub class: String,
    pub source: Option<String>,
    pub file: Option<PathBuf>,
}

/// Everything the project wants, keyed by instance path from the service down (the service
/// itself is never in `insts`: services already exist).
#[derive(Debug, Default)]
pub struct Desired {
    pub name: String,
    pub root: PathBuf,
    pub insts: BTreeMap<Vec<String>, DInst>,
    /// Instance paths of `$path` nodes. Gate only ever deletes inside these.
    pub mounts: Vec<Vec<String>>,
    /// Files skipped because gate doesn't deliver their kind yet.
    pub skipped: Vec<PathBuf>,
    /// Instance paths that two things in the project both want, with what they are
    /// (`"src/Foo.luau and src/Foo/"`). `insts` keeps the first; the rest is dropped.
    pub clashes: Vec<(Vec<String>, String)>,
}

const SCRIPT_SUFFIXES: [(&str, &str); 7] = [
    (".server.luau", "Script"),
    (".server.lua", "Script"),
    (".client.luau", "LocalScript"),
    (".client.lua", "LocalScript"),
    (".local.luau", "LocalScript"),
    (".luau", "ModuleScript"),
    (".lua", "ModuleScript"),
];

/// Which `init.*` file makes a folder a script, first found wins (Rojo's order, then Script
/// Sync's `.local.luau`). Every other `init.*` script beside it is ignored, as Rojo does.
const INIT_ORDER: [&str; 7] = [
    "init.luau",
    "init.lua",
    "init.server.luau",
    "init.server.lua",
    "init.client.luau",
    "init.client.lua",
    "init.local.luau",
];

const NESTED_PROJECT: &str = "default.project.json";

/// `"Foo.server.luau"` -> `("Foo", "Script")`.
pub fn classify(file_name: &str) -> Option<(String, &'static str)> {
    if file_name.ends_with(".meta.json") {
        return None;
    }
    for (suffix, class) in SCRIPT_SUFFIXES {
        if let Some(stem) = file_name.strip_suffix(suffix) {
            if !stem.is_empty() {
                return Some((stem.to_string(), class));
            }
        }
    }
    None
}

pub fn load(project_file: &Path) -> Result<Desired, String> {
    let v = read_project(project_file)?;
    let root = project_file.parent().map(Path::to_path_buf).unwrap_or_default();
    let root = if root.as_os_str().is_empty() { PathBuf::from(".") } else { root };
    let mut walker = Walker {
        ignores: vec![(root.clone(), ignore_globs(&v, project_file)?)],
        stack: Vec::new(),
        whats: BTreeMap::new(),
        d: Desired {
            name: v.get("name").and_then(Value::as_str).unwrap_or("project").to_string(),
            root: root.clone(),
            ..Default::default()
        },
    };
    let tree = v.get("tree").and_then(Value::as_object).ok_or("project file has no tree")?;
    for (name, node) in tree.iter().filter(|(k, _)| !k.starts_with('$')) {
        walker.node(vec![name.clone()], node, true, &root)?;
    }
    Ok(walker.d)
}

fn read_project(p: &Path) -> Result<Value, String> {
    serde_json::from_str(&read_file(p)?).map_err(|e| format!("{}: {e}", p.display()))
}

fn ignore_globs(v: &Value, project_file: &Path) -> Result<GlobSet, String> {
    let mut ignore = GlobSetBuilder::new();
    if let Some(list) = v.get("globIgnorePaths").and_then(Value::as_array) {
        for g in list.iter().filter_map(Value::as_str) {
            ignore.add(Glob::new(g).map_err(|e| format!("{} globIgnorePaths {g}: {e}", project_file.display()))?);
        }
    }
    ignore.build().map_err(|e| format!("{}: {e}", project_file.display()))
}

/// The instance name Rojo gives a folder holding a nested project: the project's `name`, else
/// the folder's own name.
fn nested_name(dir: &Path, project_file: &Path) -> Result<String, String> {
    let v = read_project(project_file)?;
    Ok(match v.get("name").and_then(Value::as_str) {
        Some(n) => n.to_string(),
        None => dir.file_name().unwrap_or_default().to_string_lossy().to_string(),
    })
}

struct Walker {
    /// Each project's `globIgnorePaths`, relative to that project's folder. Rojo applies the
    /// outer project's globs inside nested ones too.
    ignores: Vec<(PathBuf, GlobSet)>,
    /// Canonical folders (and project files) on the current recursion path, with the path
    /// they were reached by, to stop at a link that leads back up.
    stack: Vec<(PathBuf, PathBuf)>,
    /// What put each instance into `d.insts`, for clash messages.
    whats: BTreeMap<Vec<String>, String>,
    d: Desired,
}

impl Walker {
    fn ignored(&self, p: &Path) -> bool {
        self.ignores.iter().any(|(base, set)| {
            let rel = p.strip_prefix(base).unwrap_or(p).to_string_lossy().replace('\\', "/");
            set.is_match(rel.as_str())
        })
    }

    fn rel(&self, p: &Path) -> String {
        p.strip_prefix(&self.d.root).unwrap_or(p).to_string_lossy().replace('\\', "/")
    }

    /// Adds `inst` at `path`. When something there already clashes with it (either is a
    /// script), records the clash, keeps the first, and returns false.
    fn insert(&mut self, path: Vec<String>, inst: DInst, what: String) -> bool {
        if let Some(old) = self.d.insts.get(&path) {
            if old.source.is_some() || inst.source.is_some() {
                let first = self.whats.get(&path).cloned().unwrap_or_default();
                self.d.clashes.push((path, format!("{first} and {what}")));
                return false;
            }
        }
        self.whats.insert(path.clone(), what);
        self.d.insts.insert(path, inst);
        true
    }

    fn mount(&mut self, path: &[String]) {
        if !self.d.mounts.iter().any(|m| m == path) {
            self.d.mounts.push(path.to_vec());
        }
    }

    /// A project tree node at `path`; its `$path` is relative to `base`.
    fn node(&mut self, path: Vec<String>, node: &Value, service: bool, base: &Path) -> Result<(), String> {
        let class = node.get("$className").and_then(Value::as_str);
        let fs_path = match node.get("$path") {
            Some(Value::String(p)) => Some((p.clone(), false)),
            Some(Value::Object(o)) => o.get("optional").and_then(Value::as_str).map(|p| (p.to_string(), true)),
            _ => None,
        };
        if let Some((p, optional)) = fs_path {
            let full = base.join(&p);
            if full.exists() {
                self.mount(&path);
                if !self.fs(path.clone(), &full, class, service)? {
                    return Ok(());
                }
            } else if !optional {
                return Err(format!("{} points at {}, which doesn't exist", path.join("."), full.display()));
            }
        } else if !service {
            let inst = DInst { class: class.unwrap_or("Folder").into(), source: None, file: None };
            if !self.insert(path.clone(), inst, format!("project node {}", path.join("."))) {
                return Ok(());
            }
        }
        if let Some(obj) = node.as_object() {
            for (name, child) in obj.iter().filter(|(k, _)| !k.starts_with('$')) {
                let mut p = path.clone();
                p.push(name.clone());
                self.node(p, child, false, base)?;
            }
        }
        Ok(())
    }

    /// Enters `p` on the recursion path, or fails if it is already on it (a link loop).
    fn enter(&mut self, p: &Path) -> Result<(), String> {
        let canon = fs::canonicalize(p).map_err(|e| format!("{}: {e}", p.display()))?;
        if let Some((_, first)) = self.stack.iter().find(|(c, _)| *c == canon) {
            return Err(format!("{} links back to {}: a folder loop", p.display(), first.display()));
        }
        self.stack.push((canon, p.to_path_buf()));
        Ok(())
    }

    /// Maps file or folder `p` to `path`. Returns whether `path` is now this file's (false when
    /// it clashed with something already there, or `p` is ignored).
    fn fs(&mut self, path: Vec<String>, p: &Path, class: Option<&str>, service: bool) -> Result<bool, String> {
        if self.ignored(p) {
            return Ok(false);
        }
        let meta = fs::metadata(p).map_err(|e| format!("{}: {e}", p.display()))?;
        let name = p.file_name().unwrap_or_default().to_string_lossy().to_string();
        if meta.is_file() && !name.ends_with(".project.json") {
            let Some((_, script_class)) = classify(&name) else {
                return Err(format!("{} maps {}, which gate can't deliver yet", path.join("."), p.display()));
            };
            let source = read_source(p)?;
            let what = self.rel(p);
            return Ok(self.insert(path, DInst { class: script_class.into(), source: Some(source), file: Some(p.into()) }, what));
        }
        self.enter(p)?;
        let r = if meta.is_file() {
            self.nested(path, p, service)
        } else if p.join(NESTED_PROJECT).is_file() {
            self.nested(path, &p.join(NESTED_PROJECT), service)
        } else {
            self.dir(path, p, class, service)
        };
        self.stack.pop();
        r
    }

    /// A nested project file: its tree root becomes the instance at `path`, its `$path`s and
    /// `globIgnorePaths` relative to its own folder.
    fn nested(&mut self, path: Vec<String>, project_file: &Path, service: bool) -> Result<bool, String> {
        let v = read_project(project_file)?;
        let base = project_file.parent().map(Path::to_path_buf).unwrap_or_default();
        let tree = v.get("tree").ok_or_else(|| format!("{} has no tree", project_file.display()))?;
        self.ignores.push((base.clone(), ignore_globs(&v, project_file)?));
        let clashes = self.d.clashes.len();
        let r = self.node(path.clone(), tree, service, &base);
        self.ignores.pop();
        r?;
        Ok(!self.d.clashes[clashes..].iter().any(|(c, _)| *c == path))
    }

    fn dir(&mut self, path: Vec<String>, p: &Path, class: Option<&str>, service: bool) -> Result<bool, String> {
        let mut entries: Vec<_> = fs::read_dir(p)
            .map_err(|e| format!("{}: {e}", p.display()))?
            .filter_map(Result::ok)
            .map(|e| e.path())
            .collect();
        entries.sort();
        let file_name = |e: &Path| e.file_name().unwrap_or_default().to_string_lossy().to_string();
        let init = INIT_ORDER.iter().find_map(|want| {
            let e = entries.iter().find(|e| file_name(e) == *want && !self.ignored(e))?;
            Some((e.clone(), classify(want)?.1))
        });
        if !service {
            let inst = match &init {
                Some((file, c)) => DInst { class: (*c).into(), source: Some(read_source(file)?), file: Some(file.clone()) },
                None => {
                    let meta_class = read_meta_class(&p.join("init.meta.json"))?;
                    DInst { class: meta_class.or(class.map(String::from)).unwrap_or("Folder".into()), source: None, file: None }
                }
            };
            let what = format!("{}/", self.rel(p));
            if !self.insert(path.clone(), inst, what) {
                return Ok(false);
            }
        }
        for e in entries {
            if self.ignored(&e) {
                continue;
            }
            let name = file_name(&e);
            if name.ends_with(".meta.json") {
                continue;
            }
            let is_dir = fs::metadata(&e).map(|m| m.is_dir()).unwrap_or(false);
            if is_dir {
                let nested = e.join(NESTED_PROJECT);
                let child = if nested.is_file() { nested_name(&e, &nested)? } else { name };
                let mut cp = path.clone();
                cp.push(child);
                self.fs(cp, &e, None, false)?;
            } else if let Some((stem, c)) = classify(&name) {
                if stem == "init" {
                    continue;
                }
                let mut cp = path.clone();
                cp.push(stem);
                let source = read_source(&e)?;
                let what = self.rel(&e);
                self.insert(cp, DInst { class: c.into(), source: Some(source), file: Some(e.clone()) }, what);
            } else {
                self.d.skipped.push(e);
            }
        }
        Ok(true)
    }
}

fn read_file(p: &Path) -> Result<String, String> {
    fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.display()))
}

/// A script file's text as Studio will hold it: Studio's editor turns CRLF into LF, so gate
/// delivers LF, or every write of a CRLF file would read back different from what was sent.
fn read_source(p: &Path) -> Result<String, String> {
    Ok(read_file(p)?.replace("\r\n", "\n"))
}

fn read_meta_class(p: &Path) -> Result<Option<String>, String> {
    if !p.exists() {
        return Ok(None);
    }
    let v: Value = serde_json::from_str(&read_file(p)?).map_err(|e| format!("{}: {e}", p.display()))?;
    Ok(v.get("className").and_then(Value::as_str).map(String::from))
}

/// A Rojo-format sourcemap (for luau-lsp).
pub fn sourcemap(d: &Desired, services: &BTreeMap<String, String>) -> Value {
    use serde_json::json;
    fn rel(root: &Path, f: &Path) -> String {
        f.strip_prefix(root).unwrap_or(f).to_string_lossy().replace('\\', "/")
    }
    // children by parent path
    let mut kids: BTreeMap<Vec<String>, Vec<Vec<String>>> = BTreeMap::new();
    for p in d.insts.keys() {
        kids.entry(p[..p.len() - 1].to_vec()).or_default().push(p.clone());
    }
    fn build(
        d: &Desired,
        kids: &BTreeMap<Vec<String>, Vec<Vec<String>>>,
        path: &[String],
        class: &str,
        file: Option<&Path>,
    ) -> Value {
        let mut node = json!({"name": path.last().cloned().unwrap_or_default(), "className": class});
        if let Some(f) = file {
            node["filePaths"] = json!([rel(&d.root, f)]);
        }
        if let Some(list) = kids.get(path) {
            let children: Vec<Value> = list
                .iter()
                .map(|c| {
                    let i = &d.insts[c];
                    build(d, kids, c, &i.class, i.file.as_deref())
                })
                .collect();
            node["children"] = Value::Array(children);
        }
        node
    }
    let children: Vec<Value> = services
        .iter()
        .map(|(name, class)| build(d, &kids, std::slice::from_ref(name), class, None))
        .collect();
    json!({"name": d.name, "className": "DataModel", "children": children})
}

/// The project's `servePlaceIds` (Rojo's field): the places it may be delivered into.
pub fn serve_place_ids(project_file: &Path) -> Result<Vec<u64>, String> {
    let v: Value = serde_json::from_str(&read_file(project_file)?).map_err(|e| format!("{}: {e}", project_file.display()))?;
    Ok(v.get("servePlaceIds").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_u64).collect()).unwrap_or_default())
}

/// Service names and classes at the top of the project tree.
pub fn services(project_file: &Path) -> Result<BTreeMap<String, String>, String> {
    let v: Value = serde_json::from_str(&read_file(project_file)?).map_err(|e| e.to_string())?;
    let mut out = BTreeMap::new();
    if let Some(tree) = v.get("tree").and_then(Value::as_object) {
        for (k, n) in tree.iter().filter(|(k, _)| !k.starts_with('$')) {
            let c = n.get("$className").and_then(Value::as_str).unwrap_or(k);
            out.insert(k.clone(), c.to_string());
        }
    }
    Ok(out)
}


#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh folder per test; files are given as (relative path, text).
    fn fixture(tag: &str, files: &[(&str, &str)]) -> PathBuf {
        let d = std::env::temp_dir().join(format!("gate-project-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        for (rel, text) in files {
            let p = d.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, text).unwrap();
        }
        d
    }

    fn key(s: &str) -> Vec<String> {
        s.split('.').map(String::from).collect()
    }

    const TOP: &str = r#"{"name":"top","tree":{"$className":"DataModel",
        "ReplicatedStorage":{"$className":"ReplicatedStorage","Shared":{"$path":"src"}}}}"#;

    #[test]
    fn classifies_like_rojo() {
        assert_eq!(classify("Boot.server.luau"), Some(("Boot".into(), "Script")));
        assert_eq!(classify("Ui.client.lua"), Some(("Ui".into(), "LocalScript")));
        assert_eq!(classify("Old.local.luau"), Some(("Old".into(), "LocalScript")));
        assert_eq!(classify("init.luau"), Some(("init".into(), "ModuleScript")));
        assert_eq!(classify("index.d.ts"), None);
        assert_eq!(classify("x.meta.json"), None);
        assert_eq!(classify(".luau"), None);
    }

    #[test]
    fn init_follows_rojo_order_and_other_inits_are_not_children() {
        let d = fixture(
            "init",
            &[
                ("default.project.json", TOP),
                ("src/M/init.lua", "return 1"),
                ("src/M/init.luau", "return 2"),
                ("src/M/init.server.luau", "print(3)"),
                ("src/M/Kid.luau", "return 4"),
                ("src/N/init.client.luau", "print(5)"),
                ("src/N/init.server.lua", "print(6)"),
                ("src/L/init.local.luau", "print(7)"),
            ],
        );
        let p = load(&d.join("default.project.json")).unwrap();
        let m = &p.insts[&key("ReplicatedStorage.Shared.M")];
        assert_eq!((m.class.as_str(), m.source.as_deref()), ("ModuleScript", Some("return 2")));
        let n = &p.insts[&key("ReplicatedStorage.Shared.N")];
        assert_eq!((n.class.as_str(), n.source.as_deref()), ("Script", Some("print(6)")));
        assert_eq!(p.insts[&key("ReplicatedStorage.Shared.L")].class, "LocalScript");
        assert!(p.insts.contains_key(&key("ReplicatedStorage.Shared.M.Kid")));
        assert!(!p.insts.keys().any(|k| k.last().unwrap() == "init"), "{:?}", p.insts.keys());
        assert!(p.clashes.is_empty());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn nested_projects_follow_rojo() {
        let d = fixture(
            "nested",
            &[
                (
                    "default.project.json",
                    r#"{"name":"top","tree":{"$className":"DataModel","ReplicatedStorage":{"$className":"ReplicatedStorage",
                        "Direct":{"$path":"pkg"},"Lib":{"$path":"lib"},"File":{"$path":"other.project.json"}}}}"#,
                ),
                ("pkg/default.project.json", r#"{"name":"PkgName","globIgnorePaths":["src/skip*"],"tree":{"$path":"src"}}"#),
                ("pkg/src/init.luau", "return 1"),
                ("pkg/src/skipme.luau", "return 2"),
                ("pkg/src/keep.luau", "return 3"),
                ("lib/Named/default.project.json", r#"{"name":"Renamed","tree":{"$path":"src"}}"#),
                ("lib/Named/src/init.luau", "return 4"),
                ("lib/Nameless/default.project.json", r#"{"tree":{"$className":"Folder","code":{"$path":"code"}}}"#),
                ("lib/Nameless/code/X.luau", "return 5"),
                ("other.project.json", r#"{"name":"o","tree":{"$path":"lib/Nameless/code"}}"#),
            ],
        );
        let p = load(&d.join("default.project.json")).unwrap();
        let classes: Vec<(String, String)> = p.insts.iter().map(|(k, v)| (k.join("."), v.class.clone())).collect();
        let want: Vec<(String, String)> = [
            ("ReplicatedStorage.Direct", "ModuleScript"),
            ("ReplicatedStorage.Direct.keep", "ModuleScript"),
            ("ReplicatedStorage.File", "Folder"),
            ("ReplicatedStorage.File.X", "ModuleScript"),
            ("ReplicatedStorage.Lib", "Folder"),
            ("ReplicatedStorage.Lib.Nameless", "Folder"),
            ("ReplicatedStorage.Lib.Nameless.code", "Folder"),
            ("ReplicatedStorage.Lib.Nameless.code.X", "ModuleScript"),
            ("ReplicatedStorage.Lib.Renamed", "ModuleScript"),
        ]
        .iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect();
        assert_eq!(classes, want);
        for m in ["ReplicatedStorage.Direct", "ReplicatedStorage.Lib.Renamed", "ReplicatedStorage.Lib.Nameless.code"] {
            assert!(p.mounts.contains(&key(m)), "{m} not in {:?}", p.mounts);
        }
        assert_eq!(p.mounts.iter().filter(|m| **m == key("ReplicatedStorage.Direct")).count(), 1);
        assert!(p.skipped.is_empty(), "{:?}", p.skipped);

        let services = services(&d.join("default.project.json")).unwrap();
        let map = sourcemap(&p, &services);
        let rs = &map["children"][0];
        assert_eq!(rs["name"], "ReplicatedStorage");
        let direct = &rs["children"][0];
        assert_eq!((direct["name"].as_str(), direct["className"].as_str()), (Some("Direct"), Some("ModuleScript")));
        assert_eq!(direct["filePaths"][0], "pkg/src/init.luau");
        assert_eq!(direct["children"][0]["name"], "keep");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn script_beside_same_named_folder_is_a_clash_not_an_error() {
        let d = fixture(
            "clash",
            &[("default.project.json", TOP), ("src/Foo.luau", "return 1"), ("src/Foo/Inner.luau", "return 2"), ("src/Ok.luau", "return 3")],
        );
        let p = load(&d.join("default.project.json")).unwrap();
        assert_eq!(p.clashes, vec![(key("ReplicatedStorage.Shared.Foo"), "src/Foo/ and src/Foo.luau".to_string())]);
        assert_eq!(p.insts[&key("ReplicatedStorage.Shared.Foo")].class, "Folder");
        assert!(p.insts.contains_key(&key("ReplicatedStorage.Shared.Foo.Inner")));
        assert!(p.insts.contains_key(&key("ReplicatedStorage.Shared.Ok")));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn clash_keeps_the_first_and_drops_the_losers_children() {
        let d = fixture(
            "clash2",
            &[
                (
                    "default.project.json",
                    r#"{"name":"top","tree":{"ReplicatedStorage":{"Shared":{"$path":"src","Foo":{"$className":"Folder","Bar":{"$path":"bar.luau"}}}}}}"#,
                ),
                ("src/Foo.luau", "return 1"),
                ("bar.luau", "return 2"),
            ],
        );
        let p = load(&d.join("default.project.json")).unwrap();
        assert_eq!(
            p.clashes,
            vec![(key("ReplicatedStorage.Shared.Foo"), "src/Foo.luau and project node ReplicatedStorage.Shared.Foo".to_string())]
        );
        assert_eq!(p.insts[&key("ReplicatedStorage.Shared.Foo")].source.as_deref(), Some("return 1"));
        assert!(!p.insts.contains_key(&key("ReplicatedStorage.Shared.Foo.Bar")));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn real_errors_still_fail() {
        let d = fixture("errs", &[("default.project.json", r#"{"tree":{"ReplicatedStorage":{"X":{"$path":"missing"}}}}"#)]);
        assert!(load(&d.join("default.project.json")).unwrap_err().contains("doesn't exist"));
        fs::write(d.join("bad.project.json"), "{").unwrap();
        assert!(load(&d.join("bad.project.json")).is_err());
        let _ = fs::remove_dir_all(&d);
    }

    fn walker(root: &Path) -> Walker {
        Walker {
            ignores: vec![(root.to_path_buf(), GlobSet::empty())],
            stack: Vec::new(),
            whats: BTreeMap::new(),
            d: Desired { root: root.to_path_buf(), ..Default::default() },
        }
    }

    #[test]
    fn entering_a_folder_already_on_the_path_is_a_loop() {
        let d = fixture("stack", &[("a/b/x.luau", "return 1")]);
        let mut w = walker(&d);
        w.enter(&d.join("a")).unwrap();
        // Another spelling of the same folder is still the same folder.
        let again = d.join("a").join("b").join("..");
        let e = w.fs(vec!["S".into()], &again, None, false).unwrap_err();
        assert!(e.contains("a folder loop"), "{e}");
        // Leaving a folder takes it off the path: siblings may share a target.
        let mut w = walker(&d);
        assert!(w.fs(vec!["S".into()], &d.join("a"), None, false).unwrap());
        assert!(w.fs(vec!["T".into()], &d.join("a"), None, false).unwrap());
        assert!(w.stack.is_empty());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn nested_project_pointing_back_at_itself_is_a_loop() {
        let d = fixture(
            "selfloop",
            &[("default.project.json", TOP), ("src/Pkg/default.project.json", r#"{"tree":{"$path":"."}}"#)],
        );
        let e = load(&d.join("default.project.json")).unwrap_err();
        assert!(e.contains("a folder loop"), "{e}");
        let _ = fs::remove_dir_all(&d);
    }

    /// A folder link at `link` to `target`: a symlink if allowed, else (Windows) a junction.
    fn link_dir(target: &Path, link: &Path) -> bool {
        #[cfg(windows)]
        {
            if std::os::windows::fs::symlink_dir(target, link).is_ok() {
                return true;
            }
            std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(link)
                .arg(target)
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false)
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, link).is_ok()
        }
    }

    #[test]
    fn link_loop_is_an_error_not_a_stack_overflow() {
        let d = fixture("linkloop", &[("default.project.json", TOP), ("src/L/a.luau", "return 1")]);
        let link = d.join("src").join("L").join("loop");
        if !link_dir(&d.join("src"), &link) {
            eprintln!("can't make a folder link here; skipping");
            let _ = fs::remove_dir_all(&d);
            return;
        }
        let e = load(&d.join("default.project.json")).unwrap_err();
        assert!(e.contains("a folder loop"), "{e}");
        let _ = fs::remove_dir(&link);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn crlf_is_delivered_as_lf() {
        let d = fixture("crlf", &[]);
        let f = d.join("a.luau");
        fs::write(&f, [b'a', 13, 10, b'b', 13, 10]).unwrap();
        assert_eq!(read_source(&f).unwrap().as_bytes(), [b'a', 10, b'b', 10]);
        let _ = fs::remove_dir_all(&d);
    }
}

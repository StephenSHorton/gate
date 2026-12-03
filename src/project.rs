//! Reads a Rojo-format project file and the files it points at, giving the instances the
//! project wants in Studio.
//!
//! Supported: `tree`, `$className`, `$path` (string or `{ "optional": ... }`), `globIgnorePaths`,
//! nested project nodes under a `$path` node, folders, `init.*` scripts, `.meta.json` `className`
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
    let text = fs::read_to_string(project_file).map_err(|e| format!("read {}: {e}", project_file.display()))?;
    let v: Value = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", project_file.display()))?;
    let root = project_file.parent().map(Path::to_path_buf).unwrap_or_default();
    let root = if root.as_os_str().is_empty() { PathBuf::from(".") } else { root };
    let mut ignore = GlobSetBuilder::new();
    if let Some(list) = v.get("globIgnorePaths").and_then(Value::as_array) {
        for g in list.iter().filter_map(Value::as_str) {
            ignore.add(Glob::new(g).map_err(|e| format!("globIgnorePaths {g}: {e}"))?);
        }
    }
    let mut walker = Walker {
        root: root.clone(),
        ignore: ignore.build().map_err(|e| e.to_string())?,
        d: Desired {
            name: v.get("name").and_then(Value::as_str).unwrap_or("project").to_string(),
            root,
            ..Default::default()
        },
    };
    let tree = v.get("tree").and_then(Value::as_object).ok_or("project file has no tree")?;
    for (name, node) in tree.iter().filter(|(k, _)| !k.starts_with('$')) {
        walker.node(vec![name.clone()], node, true)?;
    }
    Ok(walker.d)
}

struct Walker {
    root: PathBuf,
    ignore: GlobSet,
    d: Desired,
}

impl Walker {
    fn ignored(&self, p: &Path) -> bool {
        let rel = p.strip_prefix(&self.root).unwrap_or(p).to_string_lossy().replace('\\', "/");
        self.ignore.is_match(rel.as_str())
    }

    fn insert(&mut self, path: Vec<String>, inst: DInst) -> Result<(), String> {
        if let Some(old) = self.d.insts.get(&path) {
            if old.source.is_some() || inst.source.is_some() {
                return Err(format!(
                    "two things want to be {}: {:?} and {:?}",
                    path.join("."),
                    old.file,
                    inst.file
                ));
            }
        }
        self.d.insts.insert(path, inst);
        Ok(())
    }

    fn node(&mut self, path: Vec<String>, node: &Value, service: bool) -> Result<(), String> {
        let class = node.get("$className").and_then(Value::as_str);
        let fs_path = match node.get("$path") {
            Some(Value::String(p)) => Some((p.clone(), false)),
            Some(Value::Object(o)) => o.get("optional").and_then(Value::as_str).map(|p| (p.to_string(), true)),
            _ => None,
        };
        if let Some((p, optional)) = fs_path {
            let full = self.root.join(&p);
            if full.exists() {
                self.d.mounts.push(path.clone());
                self.fs(path.clone(), &full, class, service)?;
            } else if !optional {
                return Err(format!("{} points at {}, which doesn't exist", path.join("."), full.display()));
            }
        } else if !service {
            self.insert(path.clone(), DInst { class: class.unwrap_or("Folder").into(), source: None, file: None })?;
        }
        if let Some(obj) = node.as_object() {
            for (name, child) in obj.iter().filter(|(k, _)| !k.starts_with('$')) {
                let mut p = path.clone();
                p.push(name.clone());
                self.node(p, child, false)?;
            }
        }
        Ok(())
    }

    fn fs(&mut self, path: Vec<String>, p: &Path, class: Option<&str>, service: bool) -> Result<(), String> {
        if self.ignored(p) {
            return Ok(());
        }
        let meta = fs::metadata(p).map_err(|e| format!("{}: {e}", p.display()))?;
        if meta.is_file() {
            let name = p.file_name().unwrap_or_default().to_string_lossy();
            let Some((_, script_class)) = classify(&name) else {
                return Err(format!("{} maps {}, which gate can't deliver yet", path.join("."), p.display()));
            };
            let source = read_source(p)?;
            return self.insert(path, DInst { class: script_class.into(), source: Some(source), file: Some(p.into()) });
        }
        let mut entries: Vec<_> = fs::read_dir(p)
            .map_err(|e| format!("{}: {e}", p.display()))?
            .filter_map(Result::ok)
            .map(|e| e.path())
            .collect();
        entries.sort();
        let init = entries.iter().find_map(|e| {
            let n = e.file_name()?.to_string_lossy().to_string();
            let (stem, c) = classify(&n)?;
            (stem == "init").then(|| (e.clone(), c))
        });
        if !service {
            let inst = match &init {
                Some((file, c)) => DInst { class: (*c).into(), source: Some(read_source(file)?), file: Some(file.clone()) },
                None => {
                    let meta_class = read_meta_class(&p.join("init.meta.json"))?;
                    DInst { class: meta_class.or(class.map(String::from)).unwrap_or("Folder".into()), source: None, file: None }
                }
            };
            self.insert(path.clone(), inst)?;
        }
        for e in entries {
            if self.ignored(&e) {
                continue;
            }
            let name = e.file_name().unwrap_or_default().to_string_lossy().to_string();
            if init.as_ref().is_some_and(|(f, _)| *f == e) || name.ends_with(".meta.json") {
                continue;
            }
            let is_dir = fs::metadata(&e).map(|m| m.is_dir()).unwrap_or(false);
            if is_dir {
                let mut cp = path.clone();
                cp.push(name);
                self.fs(cp, &e, None, false)?;
            } else if let Some((stem, c)) = classify(&name) {
                let mut cp = path.clone();
                cp.push(stem);
                let source = read_source(&e)?;
                self.insert(cp, DInst { class: c.into(), source: Some(source), file: Some(e.clone()) })?;
            } else {
                self.d.skipped.push(e);
            }
        }
        Ok(())
    }
}

fn read_file(p: &Path) -> Result<String, String> {
    fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.display()))
}

/// A script file's text as Studio will hold it: Studio's editor turns CRLF into LF, so gate
/// delivers LF, or every write of a CRLF file would read back different from what was sent.
fn read_source(p: &Path) -> Result<String, String> {
    Ok(read_file(p)?.replace("
", "
"))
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
        .map(|(name, class)| build(d, &kids, &[name.clone()], class, None))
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
}

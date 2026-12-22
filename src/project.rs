//! Reads a Rojo-format project file and the files it points at, giving the instances the
//! project wants in Studio.
//!
//! Supported: `tree`, `$className`, `$path` (string or `{ "optional": ... }`), `globIgnorePaths`,
//! nested projects (a folder holding `default.project.json`, or a `$path` naming a
//! `*.project.json` file), folders, `init.*` scripts in Rojo's order, `.meta.json` `className`
//! for folders, and script files named the Rojo way (`.server.luau` Script, `.client.luau`
//! LocalScript, `.luau` ModuleScript, plus Script Sync's `.local.luau` LocalScript; `.lua` too).
//! Since protocol 8 (design `docs/design/models.md`): `$properties` and `$attributes` on project
//! nodes below the services, `properties`/`attributes` in `init.meta.json` and `<name>.meta.json`,
//! `.txt` (StringValue), `.json` (a ModuleScript returning it) and `.model.json` (its instance
//! tree). Since protocol 11 (design section 4): `.rbxm`/`.rbxmx` (the file's one root, delivered
//! whole, `DInst.model`) and `.csv` (a `LocalizationTable`, `DInst.table`; `init.csv` makes its
//! folder one). Other files (`.toml`, ...) are skipped and listed in `skipped`. Since plugin
//! feature `serviceProps` (world design section 7, W6 path A): `$properties`/`$attributes` on a
//! service node go into `services` (owned service values, delivered by the same per-key `props`
//! op on the service itself).

use crate::props::{self, Props};
use globset::{Glob, GlobSet, GlobSetBuilder};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

/// One instance the project wants. `source` is set for scripts only; `props` holds the
/// properties, attributes (`@Name`) and tags (`Tags`) it delivers, as tagged JSON.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DInst {
    pub class: String,
    pub source: Option<String>,
    pub file: Option<PathBuf>,
    pub props: Props,
    /// The meta file that gave it properties or its class, for the sourcemap.
    pub meta: Option<PathBuf>,
    /// A model file (`.rbxm`/`.rbxmx`): its root is this instance, delivered whole.
    pub model: Option<ModelFile>,
    /// A `.csv`: this instance is a `LocalizationTable` holding its entries.
    pub table: Option<TableFile>,
}

/// A model file's bytes, read with `fs::read` and never converted (CRLF and all): what Studio
/// decodes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModelFile {
    /// Git blob id of `bytes`, an `.rbxmx`'s with CRLF read as LF (`file_blob`).
    pub blob: String,
    pub bytes: Vec<u8>,
    /// `.rbxmx` (XML) rather than binary `.rbxm`.
    pub xml: bool,
}

/// A `.csv`'s entries, as `SetEntries` takes them (`models::csv_entries`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TableFile {
    /// Git blob id of the csv's text with CRLF read as LF (what its entries are parsed from).
    pub blob: String,
    pub entries: Value,
}

/// Everything the project wants, keyed by instance path from the service down (the service
/// itself is never in `insts`: services already exist; values the project gives a service are in
/// `services`).
#[derive(Debug, Default)]
pub struct Desired {
    pub name: String,
    pub root: PathBuf,
    pub insts: BTreeMap<Vec<String>, DInst>,
    /// Instance paths of `$path` nodes. Gate only ever deletes inside these.
    pub mounts: Vec<Vec<String>>,
    /// Files skipped because gate doesn't deliver their kind yet.
    pub skipped: Vec<PathBuf>,
    /// Services the project gives `$properties`/`$attributes`, by name: `class` is the
    /// service's class, `props` what it owns there (nothing else of the `DInst` is used).
    pub services: BTreeMap<String, DInst>,
    /// Every service the project tree names, with values or not: a service gate stamped that
    /// is still named but gives no values any more has its stamp and gate's attributes taken
    /// off; one the project doesn't name at all is left alone (listed under `kept`).
    pub service_nodes: std::collections::BTreeSet<String>,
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

/// What a file in a `$path` folder makes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileKind {
    /// A script of that class.
    Script(&'static str),
    /// `.txt`: a StringValue holding the text.
    Txt,
    /// `.json`: a ModuleScript returning the JSON as a table.
    Json,
    /// `.model.json`: the instance tree in the file.
    Model,
    /// `.rbxm` (false) or `.rbxmx` (true): the file's one root, delivered whole.
    ModelFile(bool),
    /// `.csv`: a LocalizationTable holding its entries.
    Csv,
}

/// `"Foo.txt"` -> `("Foo", Txt)`; None for files gate doesn't deliver (and meta and project
/// files, which aren't instances).
pub fn file_kind(file_name: &str) -> Option<(String, FileKind)> {
    if file_name.ends_with(".meta.json") || file_name.ends_with(".project.json") {
        return None;
    }
    for (suffix, kind) in [
        (".model.json", FileKind::Model),
        (".json", FileKind::Json),
        (".txt", FileKind::Txt),
        (".rbxmx", FileKind::ModelFile(true)),
        (".rbxm", FileKind::ModelFile(false)),
        (".csv", FileKind::Csv),
    ] {
        if let Some(stem) = file_name.strip_suffix(suffix) {
            return (!stem.is_empty()).then(|| (stem.to_string(), kind));
        }
    }
    classify(file_name).map(|(stem, class)| (stem, FileKind::Script(class)))
}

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
    DeliveryPolicy::parse(&v)?;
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
    walker.nothing_inside_models()?;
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
    fn insert(&mut self, path: Vec<String>, mut inst: DInst, what: String) -> bool {
        if let Some(old) = self.d.insts.get(&path) {
            // a script, or two containers of different classes (`Foo.txt` beside `Foo/`)
            // a model or a csv clashes with anything else at its path, like a script
            let whole = |i: &DInst| i.source.is_some() || i.model.is_some() || i.table.is_some();
            if whole(old) || whole(&inst) || (old.class != inst.class && (!old.props.is_empty() || !inst.props.is_empty())) {
                let first = self.whats.get(&path).cloned().unwrap_or_default();
                self.d.clashes.push((path, format!("{first} and {what}")));
                return false;
            }
            // two containers at one path (a project node and a folder): the later's class, both's
            // properties, the later's winning
            for (k, v) in &old.props {
                inst.props.entry(k.clone()).or_insert_with(|| v.clone());
            }
            inst.meta = inst.meta.or(old.meta.clone());
        }
        self.whats.insert(path.clone(), what);
        self.d.insts.insert(path, inst);
        true
    }

    /// Adds `properties`/`attributes` (from a project node, a meta file or a model) to the
    /// instance at `path`, typed by its class. `what` names the source for errors.
    fn add_props(&mut self, path: &[String], properties: Option<&Value>, attributes: Option<&Value>, what: &str) -> Result<(), String> {
        if properties.is_none() && attributes.is_none() {
            return Ok(());
        }
        let Some(inst) = self.d.insts.get_mut(path) else { return Ok(()) };
        props::collect(&inst.class, properties, attributes, &mut inst.props).map_err(|e| format!("{what}: {e}"))
    }

    /// A meta file's `properties` and `attributes` for the instance at `path`.
    fn add_meta(&mut self, path: &[String], meta_file: &Path, meta: &Value) -> Result<(), String> {
        let what = self.rel(meta_file);
        self.add_props(path, meta.get("properties"), meta.get("attributes"), &what)?;
        if let Some(inst) = self.d.insts.get_mut(path) {
            inst.meta = Some(meta_file.to_path_buf());
        }
        Ok(())
    }

    /// File `p` (of kind `kind`) as the instance at `path`, with its meta file's properties.
    /// Returns whether `path` is now this file's.
    fn file(&mut self, path: Vec<String>, p: &Path, kind: FileKind) -> Result<bool, String> {
        let what = self.rel(p);
        let inst = match kind {
            FileKind::Model => return self.model(path, p),
            FileKind::ModelFile(xml) => {
                let bytes = fs::read(p).map_err(|e| format!("{}: {e}", p.display()))?;
                let name = path.last().cloned().unwrap_or_default();
                let class = crate::models::check_model(&what, &bytes, xml, &name)?;
                // init.meta.json beside init.rbxm is the folder's own (read in `dir`), not the model's
                let own = |m: &PathBuf| path.last().map(String::as_str) != Some("init") || m.file_name().is_none_or(|n| n != "init.meta.json");
                if let Some(m) = meta_candidates(p).into_iter().find(|m| own(m) && m.is_file() && !self.ignored(m)) {
                    return Err(format!(
                        "{}: a model file takes no meta file (gate delivers {what} whole); put its properties in the model in Studio and export it again",
                        self.rel(&m)
                    ));
                }
                let model = ModelFile { blob: file_blob(&bytes, xml), bytes, xml };
                DInst { class, file: Some(p.into()), model: Some(model), ..Default::default() }
            }
            FileKind::Csv => DInst { class: "LocalizationTable".into(), file: Some(p.into()), table: Some(read_table(p, &what)?), ..Default::default() },
            FileKind::Script(class) => DInst { class: class.into(), source: Some(read_source(p)?), file: Some(p.into()), ..Default::default() },
            FileKind::Json => {
                let v: Value = serde_json::from_str(&read_file(p)?).map_err(|e| format!("{what}: {e}"))?;
                DInst { class: "ModuleScript".into(), source: Some(props::json_module(&v)), file: Some(p.into()), ..Default::default() }
            }
            FileKind::Txt => {
                let mut i = DInst { class: "StringValue".into(), file: Some(p.into()), ..Default::default() };
                i.props.insert("Value".into(), serde_json::json!({"t": "str", "v": read_file(p)?}));
                i
            }
        };
        if !self.insert(path.clone(), inst, what) {
            return Ok(false);
        }
        if let Some((meta_file, meta)) = file_meta(p)? {
            self.add_meta(&path, &meta_file, &meta)?;
        }
        Ok(true)
    }

    /// A `.model.json` file: its root at `path`, named by the file, and its children below.
    fn model(&mut self, path: Vec<String>, p: &Path) -> Result<bool, String> {
        let what = self.rel(p);
        let v: Value = serde_json::from_str(&read_file(p)?).map_err(|e| format!("{what}: {e}"))?;
        self.model_node(path, &v, &what, Some(p))
    }

    fn model_node(&mut self, path: Vec<String>, v: &Value, what: &str, file: Option<&Path>) -> Result<bool, String> {
        let get = |a: &str, b: &str| v.get(a).or_else(|| v.get(b));
        let class = get("className", "ClassName")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("{what}: {} has no className", path.join(".")))?;
        let mut properties = get("properties", "Properties").cloned();
        let mut source = None;
        if ["Script", "LocalScript", "ModuleScript"].contains(&class) {
            let src = properties.as_mut().and_then(Value::as_object_mut).and_then(|o| o.remove("Source"));
            source = Some(match src {
                None => String::new(),
                Some(Value::String(s)) => s.replace("\r\n", "\n"),
                Some(other) => return Err(format!("{what}: {}.Source must be a string, got {other}", path.join("."))),
            });
        }
        let inst = DInst { class: class.into(), source, file: file.map(Path::to_path_buf), ..Default::default() };
        if !self.insert(path.clone(), inst, what.to_string()) {
            return Ok(false);
        }
        self.add_props(&path, properties.as_ref(), get("attributes", "Attributes"), what)?;
        let mut names = std::collections::BTreeSet::new();
        for child in get("children", "Children").and_then(Value::as_array).into_iter().flatten() {
            let name = match child.get("name").or_else(|| child.get("Name")).and_then(Value::as_str) {
                Some(n) => n,
                None => child.get("className").or_else(|| child.get("ClassName")).and_then(Value::as_str).unwrap_or(""),
            };
            if !names.insert(name.to_string()) {
                return Err(format!("{what}: two children named {name} under {}; gate tells instances apart by name", path.join(".")));
            }
            let mut cp = path.clone();
            cp.push(name.to_string());
            self.model_node(cp, child, what, None)?;
        }
        Ok(true)
    }

    fn mount(&mut self, path: &[String]) {
        if !self.d.mounts.iter().any(|m| m == path) {
            self.d.mounts.push(path.to_vec());
        }
    }

    /// A project tree node at `path`; its `$path` is relative to `base`.
    fn node(&mut self, path: Vec<String>, node: &Value, service: bool, base: &Path) -> Result<(), String> {
        let class = node.get("$className").and_then(Value::as_str);
        if service {
            self.d.service_nodes.insert(path[0].clone());
        }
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
            let inst = DInst { class: class.unwrap_or("Folder").into(), ..Default::default() };
            if !self.insert(path.clone(), inst, format!("project node {}", path.join("."))) {
                return Ok(());
            }
        }
        let (props, attrs) = (node.get("$properties"), node.get("$attributes"));
        if let Some(file) = self.model_file_at(&path) {
            if props.is_some() || attrs.is_some() {
                let what = if props.is_some() { "$properties" } else { "$attributes" };
                return Err(format!("project node {}: {file} is a model gate delivers whole; nothing can go inside it in the project (move {what} out)", path.join(".")));
            }
        }
        if service && (props.is_some() || attrs.is_some()) {
            // owned service values (world design section 7, W6 path A): only the keys named
            let name = path[0].clone();
            let entry = self.d.services.entry(name.clone()).or_insert_with(|| DInst { class: class.unwrap_or(&name).to_string(), ..Default::default() });
            let class = entry.class.clone();
            // a value no plugin may set is skipped with words, not an error: every roblox-ts
            // template's project sets HttpService.HttpEnabled, which Rojo leaves alone too
            let mut props = props.cloned();
            if let Some(o) = props.as_mut().and_then(Value::as_object_mut) {
                let gone: Vec<String> = o.keys().filter(|k| props::unsettable(&class, k)).cloned().collect();
                for k in gone {
                    o.remove(&k);
                    self.d.skipped.push(PathBuf::from(format!("{name} ($properties {k}: Studio lets no plugin set it; set it by hand in Studio)")));
                }
            }
            let entry = self.d.services.get_mut(&name).expect("just added");
            props::collect(&class, props.as_ref(), attrs, &mut entry.props).map_err(|e| format!("project node {name}: {e}"))?;
        } else {
            self.add_props(&path, props, attrs, &format!("project node {}", path.join(".")))?;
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
            let Some((_, kind)) = file_kind(&name) else {
                return Err(format!("{} maps {}, which gate can't deliver yet", path.join("."), p.display()));
            };
            if service && matches!(kind, FileKind::ModelFile(_) | FileKind::Csv) {
                return Err(service_refusal(&path, &self.rel(p)));
            }
            return self.file(path, p, kind);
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
        let init_csv = entries.iter().find(|e| file_name(e) == "init.csv" && !self.ignored(e)).cloned();
        if service {
            if let Some(csv) = &init_csv {
                return Err(service_refusal(&path, &self.rel(csv)));
            }
        }
        if !service {
            let meta_file = p.join("init.meta.json");
            let meta = if self.ignored(&meta_file) { None } else { read_meta(&meta_file)? };
            let meta_class = meta.as_ref().and_then(|m| m.get("className")).and_then(Value::as_str).map(String::from);
            let inst = match (&init, &init_csv) {
                (Some((file, c)), None) => DInst { class: (*c).into(), source: Some(read_source(file)?), file: Some(file.clone()), ..Default::default() },
                (None, None) => DInst { class: meta_class.or(class.map(String::from)).unwrap_or("Folder".into()), ..Default::default() },
                (_, Some(csv)) => {
                    // init.csv makes the folder a LocalizationTable, only where it would be a Folder
                    let other = match (&init, meta_class.as_deref().or(class)) {
                        (Some((file, _)), _) => Some(file_name(file)),
                        (None, Some(c)) if c != "Folder" => Some(format!("className {c}")),
                        _ => None,
                    };
                    let rel = self.rel(csv);
                    if let Some(other) = other {
                        return Err(format!(
                            "{rel}: init.csv can only be used if the instance produced by the containing directory would be a Folder (it has {other}); move the csv out or drop the other"
                        ));
                    }
                    DInst { class: "LocalizationTable".into(), file: Some(csv.clone()), table: Some(read_table(csv, &rel)?), ..Default::default() }
                }
            };
            let what = format!("{}/", self.rel(p));
            if !self.insert(path.clone(), inst, what) {
                return Ok(false);
            }
            if let Some(m) = &meta {
                self.add_meta(&path, &meta_file, m)?;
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
            } else if let Some((stem, kind)) = file_kind(&name) {
                // init scripts and init.csv are the folder's own; init.rbxm is a model named init
                if stem == "init" && matches!(kind, FileKind::Script(_) | FileKind::Csv) {
                    continue;
                }
                let mut cp = path.clone();
                cp.push(stem);
                self.file(cp, &e, kind)?;
            } else {
                self.d.skipped.push(e);
            }
        }
        Ok(true)
    }
}

impl Walker {
    /// The model file delivered at `path`, relative to the project folder, if `path` is a model.
    fn model_file_at(&self, path: &[String]) -> Option<String> {
        let i = self.d.insts.get(path)?;
        i.model.as_ref()?;
        Some(i.file.as_deref().map(|f| self.rel(f)).unwrap_or_default())
    }

    /// Nothing in the project goes inside a model file: it is delivered whole.
    fn nothing_inside_models(&self) -> Result<(), String> {
        for path in self.d.insts.keys() {
            for n in 1..path.len() {
                if let Some(file) = self.model_file_at(&path[..n]) {
                    let child = self.whats.get(path).cloned().unwrap_or_else(|| path.join("."));
                    return Err(format!(
                        "project node {}: {file} is a model gate delivers whole; nothing can go inside it in the project (move {child} out)",
                        path[..n].join(".")
                    ));
                }
            }
        }
        Ok(())
    }
}

/// A model or csv mapped straight onto a service.
fn service_refusal(path: &[String], file: &str) -> String {
    let service = path.first().cloned().unwrap_or_default();
    format!("{}: a model or .csv can't map onto the service {service}; map it to a child of the service ({file})", path.join("."))
}

/// A `.csv`'s entries and blob. `what` names it (relative to the project folder).
fn read_table(p: &Path, what: &str) -> Result<TableFile, String> {
    let bytes = fs::read(p).map_err(|e| format!("{}: {e}", p.display()))?;
    let text = String::from_utf8(bytes).map_err(|_| format!("{what} line 1: not UTF-8 text; fix the csv"))?;
    // CRLF read as LF (git's core.autocrlf checks a text file out either way, and the same
    // commit must stamp the same blob on every PC); the entries come from the same text
    let text = text.replace("\r\n", "\n");
    Ok(TableFile { blob: crate::deliver::hash(&text), entries: crate::models::csv_entries(what, &text)? })
}

/// A model file's blob: the git blob id of its bytes, with CRLF read as LF for an `.rbxmx`
/// (text: git's `core.autocrlf` checks it out either way, and the same commit must stamp the
/// same blob on every PC). A binary `.rbxm` is hashed as it is. The bytes delivered stay the
/// file's own either way.
fn file_blob(bytes: &[u8], xml: bool) -> String {
    if !xml {
        return crate::deliver::hash_bytes(bytes);
    }
    let mut lf = Vec::with_capacity(bytes.len());
    for (i, b) in bytes.iter().enumerate() {
        if *b != b'\r' || bytes.get(i + 1) != Some(&b'\n') {
            lf.push(*b);
        }
    }
    crate::deliver::hash_bytes(&lf)
}

/// The meta file names Rojo might read for file `p`: `Foo.meta.json`, then the full-stem form.
fn meta_candidates(p: &Path) -> Vec<PathBuf> {
    let name = p.file_name().unwrap_or_default().to_string_lossy().to_string();
    let Some((stem, _)) = file_kind(&name) else { return vec![] };
    let mut out = vec![p.with_file_name(format!("{stem}.meta.json"))];
    if let Some((before_ext, _)) = name.rsplit_once('.') {
        let full = p.with_file_name(format!("{before_ext}.meta.json"));
        if !out.contains(&full) {
            out.push(full);
        }
    }
    out
}

fn read_file(p: &Path) -> Result<String, String> {
    fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.display()))
}

/// A script file's text as Studio will hold it: Studio's editor turns CRLF into LF, so gate
/// delivers LF, or every write of a CRLF file would read back different from what was sent.
fn read_source(p: &Path) -> Result<String, String> {
    Ok(read_file(p)?.replace("\r\n", "\n"))
}

fn read_meta(p: &Path) -> Result<Option<Value>, String> {
    if !p.is_file() {
        return Ok(None);
    }
    let v: Value = serde_json::from_str(&read_file(p)?).map_err(|e| format!("{}: {e}", p.display()))?;
    if !v.is_object() {
        return Err(format!("{}: a meta file must hold a JSON object", p.display()));
    }
    Ok(Some(v))
}

/// The meta file of a file that makes an instance (not of a `.model.json`): `Foo.meta.json`
/// for `Foo.server.luau`, or else `Foo.server.meta.json` (unsure which Rojo 7 reads; gate
/// takes either, the first if both exist).
fn file_meta(p: &Path) -> Result<Option<(PathBuf, Value)>, String> {
    let name = p.file_name().unwrap_or_default().to_string_lossy().to_string();
    let Some((_, kind)) = file_kind(&name) else { return Ok(None) };
    if matches!(kind, FileKind::Model | FileKind::ModelFile(_)) {
        return Ok(None);
    }
    for m in meta_candidates(p) {
        if let Some(v) = read_meta(&m)? {
            return Ok(Some((m, v)));
        }
    }
    Ok(None)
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
        files: &[&Path],
    ) -> Value {
        let mut node = json!({"name": path.last().cloned().unwrap_or_default(), "className": class});
        if !files.is_empty() {
            node["filePaths"] = json!(files.iter().map(|f| rel(&d.root, f)).collect::<Vec<_>>());
        }
        if let Some(list) = kids.get(path) {
            let children: Vec<Value> = list
                .iter()
                .map(|c| {
                    let i = &d.insts[c];
                    let files: Vec<&Path> = i.file.iter().chain(i.meta.iter()).map(PathBuf::as_path).collect();
                    build(d, kids, c, &i.class, &files)
                })
                .collect();
            node["children"] = Value::Array(children);
        }
        node
    }
    let children: Vec<Value> = services
        .iter()
        .map(|(name, class)| build(d, &kids, std::slice::from_ref(name), class, &[]))
        .collect();
    json!({"name": d.name, "className": "DataModel", "children": children})
}

/// Explicit project choice. Missing means legacy behavior, never implied consent to land.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Workflow {
    Solo,
    Team,
}

/// Shared delivery constraints. These protect against mistakes, not hostile local clients.
#[derive(Debug, Default)]
pub struct DeliveryPolicy {
    pub workflow: Option<Workflow>,
    pub require_copy: bool,
    pub land_branch: Option<String>,
}

impl DeliveryPolicy {
    pub fn read(path: &Path) -> Result<Self, String> {
        Self::parse(&read_project(path)?).map_err(|e| format!("{}: {e}", path.display()))
    }

    pub fn parse(v: &Value) -> Result<Self, String> {
        let workflow = match v.pointer("/gate/workflow") {
            None => None,
            Some(value) => Some(match value.as_str() {
                Some("solo") => Workflow::Solo,
                Some("team") => Workflow::Team,
                _ => return Err("gate.workflow must be \"solo\" or \"team\"".into()),
            }),
        };
        let require_copy = match v.pointer("/gate/requireCopy") {
            None => workflow.is_some(),
            Some(value) => value.as_bool().ok_or("gate.requireCopy must be true or false")?,
        };
        let land_branch = match v.pointer("/gate/landBranch") {
            None => None,
            Some(value) => {
                let name = value.as_str().ok_or("gate.landBranch must be a branch name")?;
                if name.is_empty() || name.starts_with(['-', '/']) || name.ends_with('.')
                    || name.contains("..") || name.contains("@{") || name.starts_with("refs/")
                    || name.chars().any(|c| c.is_control() || " ~^:?*[\\".contains(c))
                    || name.split('/').any(|p| p.is_empty() || p.starts_with('.') || p.ends_with(".lock"))
                {
                    return Err("gate.landBranch must be a short branch name such as main or release/test".into());
                }
                Some(name.to_string())
            }
        };
        if workflow.is_some() && !require_copy {
            return Err("gate.workflow requires private copies. Remove gate.requireCopy or set it to true".into());
        }
        let land_branch = land_branch.or_else(|| workflow.map(|_| "main".into()));
        Ok(Self { workflow, require_copy, land_branch })
    }

    pub fn check_land(&self, branch: &str, integration_owner: bool) -> Result<(), String> {
        self.check_shared(Some(branch))?;
        if self.workflow == Some(Workflow::Team) && !integration_owner {
            return Err(format!("gate.workflow is team. Submit a pull request to {branch}. Only the designated integration owner should run gate land --integration-owner after review"));
        }
        Ok(())
    }

    pub fn check_shared(&self, land: Option<&str>) -> Result<(), String> {
        match (land, self.land_branch.as_deref()) {
            (None, _) if self.require_copy => Err("gate.requireCopy forbids direct pushes to the shared place. Use gate copy new and gate push --copy <id>, or gate land for shared delivery".into()),
            (Some(actual), Some(expected)) if actual != expected =>
                Err(format!("gate.landBranch requires {expected:?}; refusing to land {actual:?}")),
            _ => Ok(()),
        }
    }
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


/// Whether the project delivers properties, attributes, tags or data files (`.txt`, `.json`,
/// `.model.json`), which gates older than [`crate::PROPS_MIN_GATE`] don't know.
pub fn uses_props(d: &Desired) -> bool {
    d.insts.values().any(|i| {
        !i.props.is_empty()
            || i.file.as_ref().and_then(|f| f.file_name()).and_then(|n| n.to_str()).is_some_and(|n| {
                let n = n.to_ascii_lowercase();
                n.ends_with(".txt") || n.ends_with(".json")
            })
    })
}

/// A land's warning when the project uses properties or data files but the place lets in gates
/// that don't know them (`min`: the place's `GateMinGate`, or the one this land sets).
pub fn props_gate_warning(d: &Desired, min: Option<&str>) -> Option<String> {
    let need = crate::record::parse_version(crate::PROPS_MIN_GATE)?;
    if !uses_props(d) || min.and_then(crate::record::parse_version).is_some_and(|m| m >= need) {
        return None;
    }
    Some(format!(
        "the project delivers properties or data files (.txt, .json, .model.json), and a gate older than {v} pushing or landing here would delete what gate made for the data files and leave the properties alone. Once every PC that pushes or lands here runs {v} or newer, land once with --min-gate {v} (ask the person first)",
        v = crate::PROPS_MIN_GATE
    ))
}

/// Whether the project delivers model files or localization tables (`.rbxm`, `.rbxmx`, `.csv`),
/// which gates older than [`crate::MODELS_MIN_GATE`] skip.
pub fn uses_models(d: &Desired) -> bool {
    d.insts.values().any(|i| i.model.is_some() || i.table.is_some())
}

/// A land's warning when the project delivers model files or tables but the place lets in gates
/// that skip them (`min`: the place's `GateMinGate`, or the one this land sets).
pub fn models_gate_warning(d: &Desired, min: Option<&str>) -> Option<String> {
    let need = crate::record::parse_version(crate::MODELS_MIN_GATE)?;
    if !uses_models(d) || min.and_then(crate::record::parse_version).is_some_and(|m| m >= need) {
        return None;
    }
    Some(format!(
        "the project delivers model files and localization tables (.rbxm, .rbxmx, .csv), and a gate older than {v} landing here skips them but still records main as landed, so a later land of the same main says alreadyLanded without delivering them (gate land --again does). Once every PC that lands here runs {v} or newer, land once with --min-gate {v} (ask the person first)",
        v = crate::MODELS_MIN_GATE
    ))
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

    #[test]
    fn delivery_policy_is_opt_in_and_rejects_invalid_settings() {
        let legacy = DeliveryPolicy::parse(&serde_json::json!({"gate":{"land":{"build":"build"}}})).unwrap();
        assert!(legacy.check_shared(None).is_ok());
        assert!(legacy.check_shared(Some("other")).is_ok());
        for value in ["", " ", "-x", "main^", "refs/heads/main", "a..b", "bad.lock", "a/", "a//b"] {
            assert!(DeliveryPolicy::parse(&serde_json::json!({"gate":{"landBranch":value}})).is_err(), "{value}");
        }
        for gate in [serde_json::json!({"requireCopy":"false"}), serde_json::json!({"landBranch":false}), serde_json::json!({"requireCopy":null})] {
            assert!(DeliveryPolicy::parse(&serde_json::json!({"gate":gate})).is_err());
        }
    }

    fn key(s: &str) -> Vec<String> {
        s.split('.').map(String::from).collect()
    }

    const TOP: &str = r#"{"name":"top","tree":{"$className":"DataModel",
        "ReplicatedStorage":{"$className":"ReplicatedStorage","Shared":{"$path":"src"}}}}"#;

    #[test]
    fn a_land_warns_while_older_gates_can_undo_data_files() {
        let d = fixture("propsgate", &[("default.project.json", TOP), ("src/A.luau", "return 1")]);
        let p = load(&d.join("default.project.json")).unwrap();
        assert_eq!(props_gate_warning(&p, None), None);
        for (file, text) in [("src/Note.txt", "hi"), ("src/Data.json", "{}"), ("src/A.meta.json", r#"{"attributes":{"K":1}}"#)] {
            let d = fixture("propsgate2", &[("default.project.json", TOP), ("src/A.luau", "return 1"), (file, text)]);
            let p = load(&d.join("default.project.json")).unwrap();
            assert!(props_gate_warning(&p, None).unwrap().contains("--min-gate 0.6.0"), "{file}");
            assert!(props_gate_warning(&p, Some("0.5.0")).is_some(), "{file}");
            assert_eq!(props_gate_warning(&p, Some("0.6.0")), None, "{file}");
            assert_eq!(props_gate_warning(&p, Some("1.0.0")), None, "{file}");
        }
    }

    /// `gate.test` (gate test --tier engine) sits beside `gate.world` and `gate.builds`: the
    /// project still loads, and world and builds read as before.
    #[test]
    fn a_gate_test_key_leaves_world_and_builds_parsing_alone() {
        let text = r#"{"name": "p", "tree": {"$className": "DataModel", "ServerScriptService": {"$className": "ServerScriptService", "TS": {"$path": "out"}}},
            "gate": {"world": "world", "builds": {"a": {"builder": "x.luau"}}, "coordRetired": true,
                     "test": {"studioOnly": ["TS/a.spec"], "engine": {"workers": 2, "fileTimeoutSecs": 30}}}}"#;
        let d = fixture("gate-test-key", &[("default.project.json", text), ("out/a.spec.luau", "return nil")]);
        let file = d.join("default.project.json");
        let desired = load(&file).unwrap();
        assert!(desired.insts.contains_key(&vec!["ServerScriptService".to_string(), "TS".into(), "a.spec".into()]));
        let w = crate::world::files::World::find(&file).unwrap();
        assert!(w.dir.ends_with("world"));
        let v: serde_json::Value = serde_json::from_str(text).unwrap();
        let (builds, warnings) = crate::world::built::parse_builds(&v, "p").unwrap();
        assert_eq!((builds.len(), warnings.len()), (1, 0), "{warnings:?}");
        assert_eq!(crate::world::files::coord_retired(text, "p").unwrap(), (true, None));
        let cfg = crate::engine::test_config(&v, "p").unwrap();
        assert_eq!((cfg.studio_only.len(), cfg.workers, cfg.file_timeout_secs), (1, Some(2), Some(30)));
        let _ = fs::remove_dir_all(&d);
    }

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
    fn project_reads_service_properties() {
        let d = fixture(
            "services",
            &[
                (
                    "default.project.json",
                    r#"{"name":"top","tree":{"$className":"DataModel",
                        "Lighting":{"$className":"Lighting","$properties":{"ClockTime":14.5,"Ambient":[0.5,0.5,0.5],"GlobalShadows":false},
                            "$attributes":{"Mood":"dusk"}},
                        "Workspace":{"$className":"Workspace","$properties":{"Gravity":100}},
                        "ReplicatedStorage":{"$className":"ReplicatedStorage","Shared":{"$path":"src"}}}}"#,
                ),
                ("src/A.luau", "return 1"),
            ],
        );
        let p = load(&d.join("default.project.json")).unwrap();
        assert!(p.skipped.is_empty(), "{:?}", p.skipped);
        // services are never instances gate makes: only their owned values
        assert!(!p.insts.contains_key(&key("Lighting")));
        let l = &p.services["Lighting"];
        assert_eq!(l.class, "Lighting");
        let keys: Vec<&str> = l.props.keys().map(String::as_str).collect();
        assert_eq!(keys, vec!["@Mood", "Ambient", "ClockTime", "GlobalShadows"]);
        let num = crate::world::value::num;
        assert_eq!(l.props["ClockTime"], serde_json::json!({"t": "num", "v": num(14.5)}));
        assert_eq!(l.props["GlobalShadows"], serde_json::json!({"t": "bool", "v": false}));
        assert_eq!(l.props["@Mood"], serde_json::json!({"t": "str", "v": "dusk"}));
        assert_eq!(p.services["Workspace"].props["Gravity"], serde_json::json!({"t": "num", "v": num(100.0)}));
        assert_eq!(p.services.len(), 2);
        // every service the tree names, with values or not ($path ones too)
        assert_eq!(p.service_nodes.iter().map(String::as_str).collect::<Vec<_>>(), vec!["Lighting", "ReplicatedStorage", "Workspace"]);
        let _ = fs::remove_dir_all(&d);

        // a key no plugin can set is skipped with words and the rest goes on: the roblox-ts
        // template's service values, which every project made from it has
        let d = fixture(
            "services-template",
            &[(
                "default.project.json",
                r#"{"tree":{"$className":"DataModel",
                    "Workspace":{"$className":"Workspace","$properties":{"FilteringEnabled":true}},
                    "HttpService":{"$className":"HttpService","$properties":{"HttpEnabled":true}},
                    "SoundService":{"$className":"SoundService","$properties":{"RespectFilteringEnabled":true}},
                    "Lighting":{"$className":"Lighting","$properties":{"Technology":"Future","ClockTime":9}}}}"#,
            )],
        );
        let p = load(&d.join("default.project.json")).unwrap();
        let skipped: Vec<String> = p.skipped.iter().map(|f| f.to_string_lossy().to_string()).collect();
        assert!(skipped.iter().any(|s| s.starts_with("HttpService ($properties HttpEnabled: ")), "{skipped:?}");
        assert!(skipped.iter().any(|s| s.starts_with("Lighting ($properties Technology: ")), "{skipped:?}");
        assert_eq!(p.services["Lighting"].props.keys().map(String::as_str).collect::<Vec<_>>(), vec!["ClockTime"]);
        let _ = fs::remove_dir_all(&d);

        // a name the class doesn't have is a typo: the load fails, naming it
        let d = fixture(
            "services-bad",
            &[("default.project.json", r#"{"tree":{"$className":"DataModel","Lighting":{"$className":"Lighting","$properties":{"ClokTime":9}}}}"#)],
        );
        let e = load(&d.join("default.project.json")).unwrap_err();
        assert_eq!(e, "project node Lighting: Lighting has no property ClokTime");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn properties_meta_files_and_data_files_follow_rojo() {
        let d = fixture(
            "props",
            &[
                (
                    "default.project.json",
                    r#"{"name":"top","tree":{"$className":"DataModel",
                        "Lighting":{"$properties":{"ClockTime":12}},
                        "ReplicatedStorage":{"$className":"ReplicatedStorage",
                            "Remote":{"$className":"RemoteEvent","$attributes":{"Rate":2}},
                            "Shared":{"$path":"src","$properties":{"Tags":["shared"]}}}}}"#,
                ),
                ("src/init.meta.json", r#"{"className":"Configuration","attributes":{"On":true}}"#),
                ("src/Boot.server.luau", "print(1)"),
                ("src/Boot.meta.json", r#"{"properties":{"Disabled":true}}"#),
                ("src/Note.txt", "line1\r\nline2"),
                ("src/Data.json", r#"{"speed": 3}"#),
                ("src/Pkg/init.luau", "return 1"),
                ("src/Pkg/init.meta.json", r#"{"attributes":{"Kind":"pkg"}}"#),
                (
                    "src/Lamp.model.json",
                    r#"{"className":"Part","properties":{"Anchored":true,"Material":"Neon"},
                        "children":[{"name":"Glow","className":"PointLight","properties":{"Range":12}},
                                    {"className":"Script","properties":{"Source":"print('lamp')"}}]}"#,
                ),
                ("src/Map.csv", "Key,en\nhi,Hello"),
            ],
        );
        let p = load(&d.join("default.project.json")).unwrap();
        let get = |k: &str| &p.insts[&key(k)];
        let remote = get("ReplicatedStorage.Remote");
        assert_eq!(remote.class, "RemoteEvent");
        assert_eq!(remote.props["@Rate"]["t"], "num");
        let shared = get("ReplicatedStorage.Shared");
        assert_eq!(shared.class, "Configuration");
        assert_eq!(shared.props["@On"]["v"], true);
        assert_eq!(shared.props["Tags"]["v"], serde_json::json!(["shared"]));
        let boot = get("ReplicatedStorage.Shared.Boot");
        assert_eq!((boot.class.as_str(), &boot.props["Disabled"]["v"]), ("Script", &Value::Bool(true)));
        assert!(boot.meta.as_ref().unwrap().ends_with("Boot.meta.json"));
        let note = get("ReplicatedStorage.Shared.Note");
        assert_eq!((note.class.as_str(), note.source.as_deref()), ("StringValue", None));
        assert_eq!(note.props["Value"]["v"], "line1\r\nline2");
        let data = get("ReplicatedStorage.Shared.Data");
        assert_eq!((data.class.as_str(), data.source.as_deref()), ("ModuleScript", Some("return {\n\tspeed = 3,\n}\n")));
        assert_eq!(get("ReplicatedStorage.Shared.Pkg").props["@Kind"]["v"], "pkg");
        let lamp = get("ReplicatedStorage.Shared.Lamp");
        assert_eq!((lamp.class.as_str(), &lamp.props["Anchored"]["v"]), ("Part", &Value::Bool(true)));
        assert_eq!(get("ReplicatedStorage.Shared.Lamp.Glow").props["Range"]["t"], "num");
        let s = get("ReplicatedStorage.Shared.Lamp.Script");
        assert_eq!((s.class.as_str(), s.source.as_deref()), ("Script", Some("print('lamp')")));
        // the csv is a LocalizationTable now (protocol 11), the service's properties are owned
        // service values (W6): nothing is skipped
        assert!(p.skipped.is_empty(), "{:?}", p.skipped);
        assert_eq!(p.services["Lighting"].props["ClockTime"], serde_json::json!({"t": "num", "v": crate::world::value::num(12.0)}));
        let map = get("ReplicatedStorage.Shared.Map");
        assert_eq!(map.class, "LocalizationTable");
        assert_eq!(map.table.as_ref().unwrap().entries, serde_json::json!([{"Key": "hi", "Source": "", "Context": "", "Example": "", "Values": {"en": "Hello"}}]));

        let map = sourcemap(&p, &services(&d.join("default.project.json")).unwrap());
        let rs = map["children"].as_array().unwrap().iter().find(|c| c["name"] == "ReplicatedStorage").unwrap();
        let shared = rs["children"].as_array().unwrap().iter().find(|c| c["name"] == "Shared").unwrap();
        assert_eq!(shared["filePaths"], serde_json::json!(["src/init.meta.json"]));
        let boot = shared["children"].as_array().unwrap().iter().find(|c| c["name"] == "Boot").unwrap();
        assert_eq!(boot["filePaths"], serde_json::json!(["src/Boot.server.luau", "src/Boot.meta.json"]));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_data_file_beside_a_folder_of_its_name_is_a_clash() {
        let d = fixture("txtclash", &[("default.project.json", TOP), ("src/Foo.txt", "x"), ("src/Foo/A.luau", "return 1")]);
        let p = load(&d.join("default.project.json")).unwrap();
        assert_eq!(p.clashes, vec![(key("ReplicatedStorage.Shared.Foo"), "src/Foo/ and src/Foo.txt".to_string())]);
        assert_eq!(p.insts[&key("ReplicatedStorage.Shared.Foo")].class, "Folder");
        let _ = fs::remove_dir_all(&d);
    }


    #[test]
    fn bad_properties_name_the_file() {
        let d = fixture("badprops", &[("default.project.json", TOP), ("src/X.txt", "x"), ("src/X.meta.json", r#"{"properties":{"Nope":1}}"#)]);
        let e = load(&d.join("default.project.json")).unwrap_err();
        assert!(e.contains("src/X.meta.json") && e.contains("no property Nope"), "{e}");
        let d2 = fixture("dupmodel", &[("default.project.json", TOP), ("src/M.model.json", r#"{"className":"Model","children":[{"name":"A","className":"Part"},{"name":"A","className":"Part"}]}"#)]);
        let e = load(&d2.join("default.project.json")).unwrap_err();
        assert!(e.contains("two children named A"), "{e}");
        let _ = fs::remove_dir_all(&d);
        let _ = fs::remove_dir_all(&d2);
    }

    /// An rbxm holding one `class` root named `name`, with a script inside.
    fn rbxm(class: &str, name: &str) -> Vec<u8> {
        use rbx_dom_weak::{InstanceBuilder, WeakDom};
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let top = dom.root_ref();
        let m = dom.insert(top, InstanceBuilder::new(class).with_name(name));
        dom.insert(m, InstanceBuilder::new("Script").with_name("Spin").with_property("Source", "print(1)"));
        let mut out = vec![];
        rbx_binary::to_writer(&mut out, &dom, &[m]).unwrap();
        out
    }

    const SIGN_XML: &str = r#"<roblox version="4"><Item class="Part" referent="RBX1"><Properties><string name="Name">Sign</string></Properties></Item></roblox>"#;

    #[test]
    fn models_and_tables_load_like_rojo() {
        let d = fixture(
            "models",
            &[
                ("default.project.json", TOP),
                ("src/Sign.rbxmx", SIGN_XML),
                ("src/Loc.csv", "Key,Source,es\r\nhi,Hello,Hola\r\n"),
                ("src/Loc.meta.json", r#"{"properties":{"SourceLocaleId":"en-us"}}"#),
                ("src/Lang/init.csv", "Key,fr\nbye,Salut"),
                ("src/Lang/Extra.luau", "return 1"),
                // the folder's own meta file, beside init.rbxm: not the model's
                ("src/Pkg/init.meta.json", r#"{"className":"Configuration"}"#),
            ],
        );
        let shelf = rbxm("Model", "Whatever");
        fs::write(d.join("src/Shelf.rbxm"), &shelf).unwrap();
        fs::write(d.join("src/Pkg/init.rbxm"), rbxm("ModuleScript", "x")).unwrap();
        let p = load(&d.join("default.project.json")).unwrap();
        let get = |k: &str| p.insts.get(&key(k)).unwrap_or_else(|| panic!("no {k} in {:?}", p.insts.keys()));
        let s = get("ReplicatedStorage.Shared.Shelf");
        assert_eq!((s.class.as_str(), s.source.as_deref()), ("Model", None));
        let m = s.model.as_ref().unwrap();
        assert_eq!((m.blob.as_str(), m.xml, &m.bytes), (crate::deliver::hash_bytes(&shelf).as_str(), false, &shelf));
        let sign = get("ReplicatedStorage.Shared.Sign");
        assert_eq!((sign.class.as_str(), sign.model.as_ref().unwrap().xml), ("Part", true));
        assert_eq!(sign.model.as_ref().unwrap().blob, crate::deliver::hash(SIGN_XML));
        let loc = get("ReplicatedStorage.Shared.Loc");
        assert_eq!(loc.class, "LocalizationTable");
        assert_eq!(loc.table.as_ref().unwrap().entries, serde_json::json!([{"Key": "hi", "Source": "Hello", "Context": "", "Example": "", "Values": {"es": "Hola"}}]));
        // CRLF counts as LF: an autocrlf checkout stamps what an LF one does
        assert_eq!(loc.table.as_ref().unwrap().blob, crate::deliver::hash("Key,Source,es\nhi,Hello,Hola\n"));
        assert_eq!(loc.props["SourceLocaleId"]["v"], "en-us");
        assert!(loc.meta.as_ref().unwrap().ends_with("Loc.meta.json"));
        // init.rbxm is a model named init (Rojo has no init.rbxm)
        let init = get("ReplicatedStorage.Shared.Pkg.init");
        assert_eq!((init.class.as_str(), init.model.is_some()), ("ModuleScript", true));
        assert_eq!(get("ReplicatedStorage.Shared.Pkg").class, "Configuration");
        // init.csv makes its folder the table; its other children stay inside it
        let lang = get("ReplicatedStorage.Shared.Lang");
        assert_eq!(lang.class, "LocalizationTable");
        assert_eq!(lang.table.as_ref().unwrap().entries[0]["Key"], "bye");
        assert!(p.insts.contains_key(&key("ReplicatedStorage.Shared.Lang.Extra")));
        assert!(!p.insts.contains_key(&key("ReplicatedStorage.Shared.Lang.init")));
        assert!(p.skipped.is_empty(), "{:?}", p.skipped);
        assert!(p.clashes.is_empty(), "{:?}", p.clashes);
        assert!(uses_models(&p));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn model_and_csv_blobs_ignore_checkout_line_endings() {
        let xml_lf = "<roblox version=\"4\">\n<Item class=\"Part\" referent=\"RBX1\"><Properties><string name=\"Name\">Sign</string></Properties></Item>\n</roblox>\n";
        let xml_crlf = xml_lf.replace('\n', "\r\n");
        let load_one = |tag: &str, xml: &str, csv: &str| {
            let d = fixture(tag, &[("default.project.json", TOP), ("src/Sign.rbxmx", xml), ("src/Loc.csv", csv)]);
            let p = load(&d.join("default.project.json")).unwrap();
            let _ = fs::remove_dir_all(&d);
            let sign = p.insts[&key("ReplicatedStorage.Shared.Sign")].model.clone().unwrap();
            let loc = p.insts[&key("ReplicatedStorage.Shared.Loc")].table.clone().unwrap();
            (sign, loc)
        };
        let (s1, t1) = load_one("crlf1", xml_lf, "Key,en\nhi,\"two\nlines\"\n");
        let (s2, t2) = load_one("crlf2", &xml_crlf, "Key,en\r\nhi,\"two\r\nlines\"\r\n");
        assert_eq!(s1.blob, s2.blob);
        assert_eq!(s1.blob, crate::deliver::hash(xml_lf));
        // the bytes Studio decodes stay the file's own
        assert_eq!(s2.bytes, xml_crlf.as_bytes());
        assert_eq!((t1.blob, t1.entries), (t2.blob, t2.entries));
        // a binary .rbxm is hashed as it is, CR bytes and all
        let bin = b"<roblox!\x89\xff\r\n\x1a\n\0\0\r\n".to_vec();
        assert_eq!(file_blob(&bin, false), crate::deliver::hash_bytes(&bin));
    }

    #[test]
    fn nothing_goes_inside_a_model_in_the_project() {
        let shelf = rbxm("Model", "Shelf");
        let project = |tree: &str| format!(r#"{{"name":"top","tree":{{"$className":"DataModel","ReplicatedStorage":{{"$className":"ReplicatedStorage",{tree}}}}}}}"#);
        let case = |tag: &str, tree: &str, extra: &[(&str, &str)]| {
            let mut files = vec![("default.project.json".to_string(), project(tree))];
            files.extend(extra.iter().map(|(a, b)| (a.to_string(), b.to_string())));
            let refs: Vec<(&str, &str)> = files.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
            let d = fixture(tag, &refs);
            fs::create_dir_all(d.join("src")).unwrap();
            fs::write(d.join("src/Shelf.rbxm"), &shelf).unwrap();
            let e = load(&d.join("default.project.json")).unwrap_err();
            let _ = fs::remove_dir_all(&d);
            e
        };
        let e = case("inmodel1", r#""Shelf":{"$path":"src/Shelf.rbxm","Inner":{"$className":"Folder"}}"#, &[]);
        assert_eq!(e, "project node ReplicatedStorage.Shelf: src/Shelf.rbxm is a model gate delivers whole; nothing can go inside it in the project (move project node ReplicatedStorage.Shelf.Inner out)");
        let e = case("inmodel2", r#""Shelf":{"$path":"src/Shelf.rbxm","$properties":{"Name":"x"}}"#, &[]);
        assert_eq!(e, "project node ReplicatedStorage.Shelf: src/Shelf.rbxm is a model gate delivers whole; nothing can go inside it in the project (move $properties out)");
        let e = case("inmodel3", r#""Shared":{"$path":"src"}"#, &[("src/Shelf.meta.json", r#"{"properties":{}}"#)]);
        assert_eq!(e, "src/Shelf.meta.json: a model file takes no meta file (gate delivers src/Shelf.rbxm whole); put its properties in the model in Studio and export it again");
        let e = case("inmodel4", r#""Shelf":{"$path":"src/Shelf.rbxm","Code":{"$path":"src/code"}}"#, &[("src/code/A.luau", "return 1")]);
        assert!(e.starts_with("project node ReplicatedStorage.Shelf: src/Shelf.rbxm is a model gate delivers whole"), "{e}");
        // and never onto a service
        let d = fixture("onservice", &[("default.project.json", r#"{"tree":{"ReplicatedStorage":{"$path":"Loc.csv"}}}"#), ("Loc.csv", "Key,en\nhi,Hello")]);
        assert_eq!(load(&d.join("default.project.json")).unwrap_err(), "ReplicatedStorage: a model or .csv can't map onto the service ReplicatedStorage; map it to a child of the service (Loc.csv)");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn init_csv_needs_a_folder() {
        let d = fixture("initcsv1", &[("default.project.json", TOP), ("src/Lang/init.csv", "Key,en\nhi,Hello"), ("src/Lang/init.server.luau", "print(1)")]);
        assert_eq!(
            load(&d.join("default.project.json")).unwrap_err(),
            "src/Lang/init.csv: init.csv can only be used if the instance produced by the containing directory would be a Folder (it has init.server.luau); move the csv out or drop the other"
        );
        let _ = fs::remove_dir_all(&d);
        let d = fixture("initcsv2", &[("default.project.json", TOP), ("src/Lang/init.csv", "Key,en\nhi,Hello"), ("src/Lang/init.meta.json", r#"{"className":"Configuration"}"#)]);
        assert_eq!(
            load(&d.join("default.project.json")).unwrap_err(),
            "src/Lang/init.csv: init.csv can only be used if the instance produced by the containing directory would be a Folder (it has className Configuration); move the csv out or drop the other"
        );
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_model_or_csv_beside_its_namesake_is_a_clash() {
        let d = fixture("modelclash", &[("default.project.json", TOP), ("src/Foo/A.luau", "return 1"), ("src/Loc.csv", "Key,en\nhi,Hello"), ("src/Loc.luau", "return 2")]);
        fs::write(d.join("src/Foo.rbxm"), rbxm("Model", "Foo")).unwrap();
        let p = load(&d.join("default.project.json")).unwrap();
        assert_eq!(
            p.clashes,
            vec![
                (key("ReplicatedStorage.Shared.Foo"), "src/Foo/ and src/Foo.rbxm".to_string()),
                (key("ReplicatedStorage.Shared.Loc"), "src/Loc.csv and src/Loc.luau".to_string()),
            ]
        );
        assert_eq!(p.insts[&key("ReplicatedStorage.Shared.Foo")].class, "Folder");
        assert!(p.insts[&key("ReplicatedStorage.Shared.Loc")].table.is_some());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_land_warns_while_older_gates_skip_models() {
        let d = fixture("modelsgate", &[("default.project.json", TOP), ("src/A.luau", "return 1")]);
        let p = load(&d.join("default.project.json")).unwrap();
        assert_eq!(models_gate_warning(&p, None), None);
        let d2 = fixture("modelsgate2", &[("default.project.json", TOP), ("src/Loc.csv", "Key,en\nhi,Hello")]);
        let p = load(&d2.join("default.project.json")).unwrap();
        let w = models_gate_warning(&p, None).unwrap();
        assert!(w.contains("(.rbxm, .rbxmx, .csv)") && w.contains("--min-gate 1.1.0") && w.contains("gate land --again"), "{w}");
        assert!(models_gate_warning(&p, Some("1.0.0")).is_some());
        assert_eq!(models_gate_warning(&p, Some("1.1.0")), None);
        assert_eq!(models_gate_warning(&p, Some("2.0.0")), None);
        let _ = fs::remove_dir_all(&d);
        let _ = fs::remove_dir_all(&d2);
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

//! Code that isn't in the file: in a gate project a unit's file holds a `ProceduralModel` whose
//! `Generator` lies outside it, so the reference is nil there and `<unit>.refs.json` names the
//! target (`ReplicatedStorage.Shared.StairsGenerator`). The project file's tree says where that
//! is on disk: its built modules, and the model files beside them the code may clone.
//!
//! For a run, the project's tree is put into the run's dom (where the file has nothing of that
//! name: the file's own wins), the references are set, and all of it is taken out again after.
//! gate's rules for files, read again here (`src/project.rs`): folders, `init.*` scripts,
//! `.server.luau` Script, `.client.luau`/`.local.luau` LocalScript, `.luau`/`.lua`
//! ModuleScript, `.rbxm`/`.rbxmx` (the file's one root), `.txt` StringValue; `globIgnorePaths`.
//! Not read: `.json`, `.model.json`, `.csv`, `.meta.json` values, nested project files. Only
//! reads; every count is bounded.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use rbx_dom_weak::types::{Ref, Variant};
use rbx_dom_weak::{InstanceBuilder, WeakDom};
use serde::Deserialize;
use serde_json::Value;

use crate::world::{self, Project};

/// The most files read from a project, bytes read in all, one script's bytes, and how deep.
const FILES: usize = 20_000;
const BYTES: u64 = 256 << 20;
const SCRIPT: u64 = 16 << 20;
const DEEPEST: usize = 64;
/// The most a model file beside the code may unpack to.
const MODEL: usize = 64 << 20;
/// The most references read.
const REFS: usize = 100_000;
/// The most files and folders looked at, read or not: a `$path` can name a big folder. Small
/// in tests, so one can reach it.
pub(crate) const ENTRIES: usize = if cfg!(test) { 200 } else { 100_000 };

/// One line of a `refs.json`.
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct Link {
    pub instance: String,
    pub property: String,
    pub target: String,
}

/// Where code outside the file comes from.
#[derive(Debug, Clone, Default)]
pub struct Outside {
    pub project: Option<Project>,
    pub links: Vec<Link>,
    /// Why something couldn't be read (said with the run).
    pub notes: Vec<String>,
}

impl Outside {
    /// The project above `input` (a unit file, a place file or a world folder) and the
    /// references beside it.
    pub fn find(input: &Path) -> Outside {
        let mut out = Outside::default();
        if input.is_dir() {
            if let Ok((dir, project)) = world::find(input) {
                out.project = project;
                let units = dir.join("units");
                let mut files: Vec<PathBuf> = std::fs::read_dir(&units)
                    .into_iter()
                    .flatten()
                    .filter_map(|e| Some(e.ok()?.path()))
                    .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().ends_with(".refs.json")))
                    .take(world_units())
                    .collect();
                files.sort();
                for f in files {
                    out.read_links(&f);
                }
            }
            return out;
        }
        let dir = input.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        if let Some(stem) = input.file_stem() {
            out.read_links(&dir.join(format!("{}.refs.json", stem.to_string_lossy())));
        }
        let real = std::fs::canonicalize(dir).unwrap_or(dir.to_path_buf());
        out.project = real.ancestors().take(world::UP + 1).find_map(|d| world::projects(d).0.into_iter().next());
        out
    }

    fn read_links(&mut self, file: &Path) {
        match world::text(file) {
            Ok(Some(t)) => match serde_json::from_str::<Vec<Link>>(&t) {
                Ok(mut v) => {
                    v.truncate(REFS.saturating_sub(self.links.len()));
                    self.links.append(&mut v);
                }
                Err(e) => self.notes.push(format!("{} can't be read: {e}", file.display())),
            },
            Ok(None) => {}
            Err(e) => self.notes.push(e.0),
        }
    }

    /// Puts the project's tree into `dom` where the file has nothing of the same name, and sets
    /// the references. Returns what was put in (to take out after the run).
    pub fn mount(&self, dom: &mut WeakDom, notes: &mut Vec<String>) -> Vec<Ref> {
        let mut made = vec![];
        if let Some((file, v)) = &self.project {
            let base = file.parent().unwrap_or(Path::new(".")).to_path_buf();
            let mut m = Mount { dom, base: base.clone(), ignore: globs(v), files: 0, bytes: 0, seen: 0, made: &mut made, fresh: Default::default(), notes };
            if let Some(tree) = v.get("tree") {
                let root = m.dom.root_ref();
                m.merge(root, tree, &base, 0);
            }
        }
        self.link(dom, notes);
        notes.extend(self.notes.iter().cloned());
        made
    }

    /// Sets each reference whose instance (by `GateId`) is in `dom` and whose target is too.
    fn link(&self, dom: &mut WeakDom, notes: &mut Vec<String>) {
        if self.links.is_empty() {
            return;
        }
        let ids: HashMap<String, Ref> = dom
            .descendants()
            .filter_map(|i| {
                let id = match i.properties.get(&"Attributes".into()) {
                    Some(Variant::Attributes(a)) => match a.get("GateId") {
                        Some(Variant::String(s)) => s.clone(),
                        Some(Variant::BinaryString(b)) => String::from_utf8_lossy(b.as_ref()).into_owned(),
                        _ => return None,
                    },
                    _ => return None,
                };
                Some((id, i.referent()))
            })
            .collect();
        let mut missing = vec![];
        // Each target is looked for once: many references share one.
        let mut found: HashMap<&str, Option<Ref>> = HashMap::new();
        for l in &self.links {
            let Some(at) = ids.get(&l.instance) else { continue };
            let target = *found.entry(l.target.as_str()).or_insert_with(|| super::find_path(dom, &l.target).first().copied());
            match target {
                Some(t) => {
                    if let Some(i) = dom.get_by_ref_mut(*at) {
                        i.properties.insert(l.property.as_str().into(), Variant::Ref(t));
                    }
                }
                None => missing.push(l.target.clone()),
            }
        }
        missing.sort();
        missing.dedup();
        for m in missing.iter().take(10) {
            notes.push(format!("{m} isn't in the file or the project's built files (build the project, then run again)"));
        }
    }
}

fn world_units() -> usize {
    10_000
}

struct Mount<'a> {
    dom: &'a mut WeakDom,
    base: PathBuf,
    ignore: Vec<String>,
    files: usize,
    bytes: u64,
    /// Files and folders looked at.
    seen: usize,
    made: &'a mut Vec<Ref>,
    fresh: std::collections::HashSet<Ref>,
    notes: &'a mut Vec<String>,
}

fn globs(v: &Value) -> Vec<String> {
    // A pattern is matched by recursion: a long one is no real pattern, and is skipped.
    v.get("globIgnorePaths").and_then(Value::as_array).map(|a| a.iter().filter_map(|g| g.as_str().filter(|g| g.len() <= 1024).map(str::to_string)).take(1000).collect()).unwrap_or_default()
}

/// As gate's globset reads `globIgnorePaths`: `*` and `**` match anything, '/' too, `**/` also
/// nothing, `?` one character.
pub fn glob(pat: &[u8], s: &[u8]) -> bool {
    fn go(p: &[u8], s: &[u8], steps: &mut usize) -> bool {
        *steps += 1;
        if *steps > 100_000 {
            return false;
        }
        match p {
            [] => s.is_empty(),
            [b'*', b'*', b'/', rest @ ..] => go(rest, s, steps) || (0..s.len()).any(|k| s[k] == b'/' && go(rest, &s[k + 1..], steps)),
            [b'*', b'*', rest @ ..] => (0..=s.len()).any(|k| go(rest, &s[k..], steps)),
            [b'*', rest @ ..] => (0..=s.len()).any(|k| go(rest, &s[k..], steps)),
            [b'?', rest @ ..] => !s.is_empty() && go(rest, &s[1..], steps),
            [c, rest @ ..] => s.first() == Some(c) && go(rest, &s[1..], steps),
        }
    }
    go(pat, s, &mut 0)
}

/// Only paths relative to the project: never one that names a place of its own.
fn relative(p: &str) -> bool {
    // A drive (`C:`) is not relative on any system.
    let drive = p.split('/').next().is_some_and(|f| f.ends_with(':'));
    !p.is_empty() && !drive && Path::new(p).components().all(|c| matches!(c, Component::Normal(_) | Component::CurDir | Component::ParentDir))
}

const SCRIPTS: [(&str, &str); 7] = [
    (".server.luau", "Script"),
    (".server.lua", "Script"),
    (".client.luau", "LocalScript"),
    (".client.lua", "LocalScript"),
    (".local.luau", "LocalScript"),
    (".luau", "ModuleScript"),
    (".lua", "ModuleScript"),
];
const INIT: [(&str, &str); 7] = [
    ("init.luau", "ModuleScript"),
    ("init.lua", "ModuleScript"),
    ("init.server.luau", "Script"),
    ("init.server.lua", "Script"),
    ("init.client.luau", "LocalScript"),
    ("init.client.lua", "LocalScript"),
    ("init.local.luau", "LocalScript"),
];

impl Mount<'_> {
    fn ignored(&self, p: &Path) -> bool {
        if self.ignore.is_empty() {
            return false;
        }
        let rel = pathdiff(p, &self.base);
        self.ignore.iter().any(|g| glob(g.as_bytes(), rel.as_bytes()))
    }

    /// One more file or folder looked at; false past [`ENTRIES`].
    fn look(&mut self) -> bool {
        self.seen += 1;
        if self.seen == ENTRIES + 1 {
            self.notes.push(format!("the project names more than {ENTRIES} files and folders: the rest weren't read"));
        }
        self.seen <= ENTRIES
    }

    fn room(&mut self, len: u64) -> bool {
        self.files += 1;
        self.bytes += len;
        if self.files > FILES || self.bytes > BYTES {
            if self.files == FILES + 1 || self.bytes.saturating_sub(len) <= BYTES {
                self.notes.push(format!("the project has more than {FILES} files or {} MB to read: the rest wasn't", BYTES >> 20));
            }
            return false;
        }
        true
    }

    fn read(&mut self, p: &Path, most: u64) -> Option<Vec<u8>> {
        let len = std::fs::metadata(p).ok()?.len();
        if len > most || !self.room(len) {
            return None;
        }
        let mut b = vec![];
        world::open(p).ok()?.take(most).read_to_end(&mut b).ok()?;
        Some(b)
    }

    /// The project node `node` at `at` (which exists): its children by name.
    fn merge(&mut self, at: Ref, node: &Value, base: &Path, depth: usize) {
        let Some(obj) = node.as_object() else { return };
        if depth > DEEPEST {
            return;
        }
        for (name, child) in obj.iter().filter(|(k, _)| !k.starts_with('$')) {
            let have = self.dom.get_by_ref(at).and_then(|i| i.children().iter().copied().find(|c| self.dom.get_by_ref(*c).is_some_and(|c| c.name == *name)));
            match have {
                // The file's own: only what the project puts under it, by name.
                Some(c) => {
                    if child.get("$path").is_none() {
                        self.merge(c, child, base, depth + 1);
                    }
                }
                None => {
                    if let Some(r) = self.node(at, name, child, base, depth + 1) {
                        // Only the tops: what is under them goes with them.
                        if !self.fresh.contains(&at) {
                            self.made.push(r);
                        }
                    }
                }
            }
        }
    }

    /// A node the file doesn't have, made under `at`.
    fn node(&mut self, at: Ref, name: &str, node: &Value, base: &Path, depth: usize) -> Option<Ref> {
        if depth > DEEPEST {
            return None;
        }
        let class = node.get("$className").and_then(Value::as_str);
        let made = match node.get("$path").and_then(Value::as_str) {
            Some(p) if relative(p) => self.fs(at, &base.join(p), name, class, depth),
            Some(p) => {
                self.notes.push(format!("the project's $path {p:?} isn't relative to it: not read"));
                None
            }
            None => {
                let db = rbx_reflection_database::get().ok();
                let own = db.and_then(|d| d.classes.get(name)).is_some_and(|c| c.tags.contains(&rbx_reflection::ClassTag::Service));
                let class = class.unwrap_or(if depth == 1 && own { name } else { "Folder" });
                db.and_then(|d| d.classes.get(class))?;
                Some(self.dom.insert(at, InstanceBuilder::new(class).with_name(name)))
            }
        }?;
        self.fresh.insert(made);
        self.merge(made, node, base, depth);
        Some(made)
    }

    /// A file or folder on disk, as an instance named `name` under `at`.
    fn fs(&mut self, at: Ref, p: &Path, name: &str, class: Option<&str>, depth: usize) -> Option<Ref> {
        if depth > DEEPEST || !self.look() || self.ignored(p) {
            return None;
        }
        let meta = std::fs::metadata(p).ok()?;
        if meta.is_dir() {
            let mut entries: Vec<PathBuf> = std::fs::read_dir(p).ok()?.filter_map(|e| Some(e.ok()?.path())).take(FILES).collect();
            entries.sort();
            let file_name = |e: &Path| e.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let init = INIT.iter().find_map(|(f, c)| entries.iter().find(|e| file_name(e) == *f && !self.ignored(e)).map(|e| (e.clone(), *c)));
            let me = match &init {
                Some((f, c)) => {
                    let src = self.read(f, SCRIPT)?;
                    self.dom.insert(at, InstanceBuilder::new(*c).with_name(name).with_property("Source", String::from_utf8_lossy(&src).into_owned()))
                }
                None => self.dom.insert(at, InstanceBuilder::new(class.filter(|c| rbx_reflection_database::get().ok().is_some_and(|d| d.classes.contains_key(c))).unwrap_or("Folder")).with_name(name)),
            };
            for e in entries {
                if self.seen > ENTRIES {
                    break;
                }
                let n = file_name(&e);
                if n.starts_with("init.") || n.ends_with(".meta.json") || n.ends_with(".project.json") {
                    continue;
                }
                if e.is_dir() {
                    self.fs(me, &e, &n, None, depth + 1);
                } else {
                    self.file(me, &e, &n);
                }
            }
            return Some(me);
        }
        let n = p.file_name()?.to_string_lossy().into_owned();
        let r = self.file(at, p, &n)?;
        if let Some(i) = self.dom.get_by_ref_mut(r) {
            i.name = name.to_string();
        }
        Some(r)
    }

    fn file(&mut self, at: Ref, p: &Path, n: &str) -> Option<Ref> {
        if !self.look() || self.ignored(p) {
            return None;
        }
        if let Some((suffix, class)) = SCRIPTS.iter().find(|(s, _)| n.ends_with(s)) {
            let src = self.read(p, SCRIPT)?;
            let name = &n[..n.len() - suffix.len()];
            return Some(self.dom.insert(at, InstanceBuilder::new(*class).with_name(name).with_property("Source", String::from_utf8_lossy(&src).into_owned())));
        }
        if let Some(name) = n.strip_suffix(".txt") {
            let t = self.read(p, SCRIPT)?;
            return Some(self.dom.insert(at, InstanceBuilder::new("StringValue").with_name(name).with_property("Value", String::from_utf8_lossy(&t).into_owned())));
        }
        let name = n.strip_suffix(".rbxmx").or_else(|| n.strip_suffix(".rbxm"))?;
        let b = self.read(p, MODEL as u64)?;
        let loaded = match crate::load::load_bytes_within(&b, MODEL) {
            Ok(l) => l,
            Err(e) => {
                self.notes.push(format!("{} beside the code can't be read: {e}", p.display()));
                return None;
            }
        };
        let roots = loaded.dom.root().children().to_vec();
        let [one] = roots[..] else {
            self.notes.push(format!("{} holds {} instances at the top, not one: not used", p.display(), roots.len()));
            return None;
        };
        let r = loaded.dom.clone_into_external(one, self.dom);
        self.dom.transfer_within(r, at);
        if let Some(i) = self.dom.get_by_ref_mut(r) {
            i.name = name.to_string();
        }
        Some(r)
    }
}

/// `p` relative to `base` with '/' between names ('..' where it goes above).
fn pathdiff(p: &Path, base: &Path) -> String {
    let (pc, bc): (Vec<_>, Vec<_>) = (p.components().collect(), base.components().collect());
    let same = pc.iter().zip(&bc).take_while(|(a, b)| a == b).count();
    let mut out: Vec<String> = bc[same..].iter().map(|_| "..".to_string()).collect();
    out.extend(pc[same..].iter().map(|c| c.as_os_str().to_string_lossy().into_owned()));
    out.join("/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_project_globs_match_as_gate_reads_them() {
        let g = |p: &str, s: &str| glob(p.as_bytes(), s.as_bytes());
        assert!(g("out/**/*.spec.luau", "out/gym/src/shared/gym/box.spec.luau"));
        assert!(!g("out/**/*.spec.luau", "out/gym/box.luau"));
        assert!(g("**/package.json", "package.json"));
        assert!(g("**/package.json", "../../node_modules/@rbxts/x/package.json"));
        assert!(g("**/node_modules/@rbxts/jest/**", "../../node_modules/@rbxts/jest/src/a.lua"));
        assert!(g("*.luau", "a/b.luau"), "globset's * crosses /");
        assert!(g("a?c", "abc") && !g("a?c", "ac"));
        // A pattern made to take long gives up rather than hang.
        let long = "*a".repeat(30);
        let _ = g(&long, &"a".repeat(60));
    }

    #[test]
    fn run_project_paths_never_name_a_place_of_their_own() {
        assert!(relative("out/gym") && relative("../../node_modules/@rbxts"));
        assert!(!relative("/etc") && !relative("C:/Windows") && !relative("C:") && !relative(""));
    }
}

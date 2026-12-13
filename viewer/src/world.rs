//! A gate project's world folder as one file would be: its units where `units.json` puts them,
//! its terrain boxes as one `Terrain`, and the service values the project file owns, in one
//! tree. And a terrain box opened by itself. gate's own rules, read again here as the viewer
//! doesn't depend on gate (`src/world/files.rs`, `src/world/terrain.rs`, `src/project.rs`;
//! design `docs/design/world.md` sections 4.1, 6 and 7). Nothing is ever written.
//!
//! What no file holds but the tree needs (the services, and a folder for each other name on
//! the way to a unit) is made up with the class the project file gives it, else its usual one.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use rbx_dom_weak::types::{Attributes, BrickColor, Color3, Color3uint8, Enum, Ref, SharedString, UDim, UDim2, Variant, Vector2, Vector3};
use rbx_dom_weak::{ustr, InstanceBuilder, WeakDom};
use rbx_reflection::{ClassTag, DataType, PropertyKind};
use serde::Deserialize;
use serde_json::Value;

use crate::load::{load_counted, paths_fit, Format, Kind, LoadError, Loaded, PATHS, UNPACKED};
use crate::scene::SLOTS_BESIDE;
use crate::terrain::{self, box_id, Chunk, Grid, Slot, VOX_LEN};

/// The longest `units.json`, `terrain.json`, `slots.json` or project file read.
const TEXT: u64 = 16 << 20;
/// The most units, and the most names on the way to one: far past any project's.
const MOST_UNITS: usize = 10_000;
const DEEPEST: usize = 64;
/// The most terrain boxes a world declares (`MAX_BOXES` in gate).
const MOST_BOXES: usize = 1024;
/// How many folders up from a world folder its project file is looked for.
pub(crate) const UP: usize = 5;
/// How many warnings of one sort are listed.
const LISTED: usize = 20;

#[derive(Deserialize)]
struct Unit {
    id: String,
    path: String,
}

fn fail<T>(msg: String) -> Result<T, LoadError> {
    Err(LoadError(msg))
}

/// Opens a file, and nothing else by its name: opening a pipe would wait for ever.
pub(crate) fn open(path: &Path) -> std::io::Result<std::fs::File> {
    match std::fs::metadata(path)?.is_file() {
        true => std::fs::File::open(path),
        false => Err(std::io::Error::other("it isn't a file")),
    }
}

fn bytes(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut b = vec![];
    open(path)?.read_to_end(&mut b)?;
    Ok(b)
}

/// A small text file; None when there is none.
pub(crate) fn text(path: &Path) -> Result<Option<String>, LoadError> {
    let no = |e: std::io::Error| LoadError(format!("can't read {}: {e}", path.display()));
    let f = match open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(no(e)),
    };
    let mut s = String::new();
    f.take(TEXT + 1).read_to_string(&mut s).map_err(no)?;
    if s.len() as u64 > TEXT {
        return fail(format!("{} is too big to be what its name says", path.display()));
    }
    Ok(Some(s))
}

/// A project file: where it is, and what it holds.
pub(crate) type Project = (PathBuf, Value);

/// The project files of a folder that can be read, `default.project.json` first, and one that
/// can't.
pub(crate) fn projects(dir: &Path) -> (Vec<Project>, Option<PathBuf>) {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|e| Some(e.ok()?.path()))
        .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().ends_with(".project.json")))
        .take(100)
        .collect();
    files.sort_by_key(|f| (f.file_name().is_none_or(|n| n != "default.project.json"), f.clone()));
    let (mut read, mut broken) = (vec![], None);
    for f in files {
        match text(&f).ok().flatten().and_then(|t| serde_json::from_str(&t).ok()) {
            Some(v) => read.push((f, v)),
            None => broken = broken.or(Some(f)),
        }
    }
    (read, broken)
}

/// The world folder a project names, beside its file.
fn world_of((file, v): &Project) -> Option<PathBuf> {
    let rel = Path::new(v.pointer("/gate/world")?.as_str().filter(|s| !s.is_empty())?);
    // Never a place of its own: a project from anywhere could name another computer.
    let beside = rel.components().all(|c| matches!(c, Component::Normal(_) | Component::CurDir | Component::ParentDir));
    beside.then(|| file.parent().unwrap_or(Path::new(".")).join(rel))
}

/// Whether a folder holds a world.
fn is_world(dir: &Path) -> bool {
    dir.join("units.json").is_file() || dir.join("terrain/terrain.json").is_file()
}

/// The world folder `dir` is or has, and its project when one is found.
pub(crate) fn find(dir: &Path) -> Result<(PathBuf, Option<Project>), LoadError> {
    if is_world(dir) {
        let real = |p: &Path| std::fs::canonicalize(p).ok();
        let this = real(dir);
        let above = this.iter().flat_map(|t| t.ancestors().skip(1).take(UP)).flat_map(|d| projects(d).0);
        let project = { above }.find(|p| world_of(p).is_some_and(|w| real(&w) == this));
        return Ok((dir.to_path_buf(), project));
    }
    let (all, broken) = projects(dir);
    let Some((world, project)) = all.iter().find_map(|p| Some((world_of(p)?, p))) else {
        if let Some(f) = broken {
            return fail(format!("{} can't be read as a project file, so its world folder isn't known: fix it, or give the world folder itself", f.display()));
        }
        let why = if all.is_empty() { "no units.json, no terrain/terrain.json and no project file in it" } else { "its project file names no world folder (gate.world)" };
        return fail(format!("{} isn't a gate world folder: {why}. Give a project's world folder, the folder of a project that has one, or a .rbxm, .rbxmx, .rbxl or .rbxlx file", dir.display()));
    };
    if !is_world(&world) {
        return fail(format!("{} names the world folder {}, which holds no units and no terrain yet (gate world add)", project.0.display(), world.display()));
    }
    Ok((world, Some(project.clone())))
}

/// What to call a folder: with the one it is in, as most are just "world".
pub fn title(dir: &Path) -> String {
    let full = std::fs::canonicalize(dir).unwrap_or(dir.to_path_buf());
    let mut names: Vec<String> = full.components().rev().filter_map(|c| if let Component::Normal(n) = c { Some(n.to_string_lossy().into_owned()) } else { None }).take(2).collect();
    names.reverse();
    names.join("/")
}

/// Warnings of one sort: the first few, and how many more.
fn listed(mut lines: Vec<String>, into: &mut Vec<String>) {
    let more = lines.len().saturating_sub(LISTED);
    lines.truncate(LISTED);
    into.append(&mut lines);
    if more > 0 {
        into.push(format!("and {more} more like it"));
    }
}

/// Reads a world folder, or the one of a project folder.
pub fn load(dir: &Path) -> Result<Loaded, LoadError> {
    let (dir, project) = find(dir)?;
    let mut tree = Tree { dom: WeakDom::new(InstanceBuilder::new("DataModel")), project: project.as_ref().and_then(|p| p.1.get("tree")), made: HashMap::new() };
    let mut warnings = vec![];
    let workspace = tree.at(&["Workspace"]);
    if let Some((grid, slots)) = boxes(&dir.join("terrain"), &mut warnings)? {
        let t = tree.at(&["Workspace", "Terrain"]);
        let t = tree.dom.get_by_ref_mut(t).expect("just made");
        t.properties.insert(ustr("SmoothGrid"), Variant::BinaryString(terrain::encode(&grid).into()));
        if let Some(slots) = slots {
            t.properties.insert(ustr("Materials"), Variant::SharedString(SharedString::new(terrain::write_slots(&slots))));
        }
    }
    units(&dir, &mut tree, &mut warnings)?;
    if let Some((file, v)) = &project {
        services(v, &file.file_name().unwrap_or_default().to_string_lossy(), &mut tree, &mut warnings);
    }
    debug_assert_eq!(tree.dom.root().children().first(), Some(&workspace));
    if !paths_fit(&tree.dom, PATHS) {
        return fail(format!("{}: its instances are nested too deep, or their names are too long", dir.display()));
    }
    Ok(Loaded { dom: tree.dom, format: Format::Binary, kind: Kind::World, warnings })
}

struct Tree<'a> {
    dom: WeakDom,
    /// The project's `tree`.
    project: Option<&'a Value>,
    /// What [`Tree::at`] made, by what it is in and its name.
    made: HashMap<(Ref, String), Ref>,
}

impl Tree<'_> {
    /// The service or folder at these names, made the first time. What a unit's file holds isn't
    /// looked through: no other unit is in one.
    fn at(&mut self, names: &[&str]) -> Ref {
        let db = rbx_reflection_database::get().ok();
        let (mut at, mut node) = (self.dom.root_ref(), self.project);
        for (depth, name) in names.iter().enumerate() {
            node = node.and_then(|n| n.get(name));
            let key = (at, name.to_string());
            at = match self.made.get(&key) {
                Some(c) => *c,
                None => {
                    // A service, or what Roblox itself makes there (Terrain), has its class's name.
                    let own = |c: &str| db.and_then(|d| d.classes.get(c)).is_some_and(|c| depth == 0 || c.tags.contains(&ClassTag::Service) || c.tags.contains(&ClassTag::NotCreatable));
                    let given = node.and_then(|n| n.get("$className")).and_then(Value::as_str);
                    let class = given.unwrap_or(if own(name) { name } else { "Folder" });
                    let new = self.dom.insert(at, InstanceBuilder::new(class).with_name(*name));
                    self.made.insert(key, new);
                    new
                }
            };
        }
        at
    }
}

/// 1-40 of `a-z 0-9 _ -`, a letter or digit first (gate's `valid_unit_id`): it names a file.
pub(crate) fn unit_id(id: &str) -> bool {
    (1..=40).contains(&id.len()) && id.as_bytes()[0].is_ascii_alphanumeric() && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// Puts every declared unit in the tree. What is wrong with one is a warning; the rest shows.
fn units(dir: &Path, tree: &mut Tree, warnings: &mut Vec<String>) -> Result<(), LoadError> {
    let file = dir.join("units.json");
    let Some(t) = text(&file)? else { return Ok(()) };
    let bad = |e: String| LoadError(format!("{}: {e}", file.display()));
    let mut units: Vec<Unit> = serde_json::from_str(&t).map_err(|e| bad(format!("it isn't a list of units ({e})")))?;
    if units.len() > MOST_UNITS {
        return Err(bad(format!("it declares {} units, more than gate draws", units.len())));
    }
    // gate declares no unit inside another; by hand it can be, and then the outer one counts.
    units.sort_by_key(|u| u.path.split('.').count());
    let mut shown: Vec<&Unit> = vec![];
    let (mut left, mut seen, mut wrong) = (UNPACKED, HashSet::new(), vec![]);
    for u in &units {
        let names: Vec<&str> = u.path.split('.').collect();
        if !unit_id(&u.id) || !seen.insert(&u.id) {
            return Err(bad(format!("{:?} can't be a unit's id, or is there twice", u.id)));
        }
        if !(2..=DEEPEST).contains(&names.len()) || names.iter().any(|n| n.is_empty()) {
            return Err(bad(format!("unit {}: {:?} isn't a path from a service to the unit (Workspace.Map.Harbor)", u.id, u.path)));
        }
        if let Some(outer) = shown.iter().find(|o| u.path.strip_prefix(o.path.as_str()).is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))) {
            wrong.push(format!("unit {} ({}) isn't shown by itself: it is in unit {}", u.id, u.path, outer.id));
            continue;
        }
        shown.push(u);
        let file = dir.join("units").join(format!("{}.rbxm", u.id));
        let bytes = match bytes(&file) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                wrong.push(format!("unit {} ({}) isn't shown: it has no file yet (gate world pull {})", u.id, u.path, u.id));
                continue;
            }
            Err(e) => {
                wrong.push(format!("unit {} ({}) isn't shown: can't read {}: {e}", u.id, u.path, file.display()));
                continue;
            }
        };
        match load_counted(&bytes, left) {
            Ok((mut l, unpacked)) => {
                left = left.saturating_sub(unpacked);
                wrong.extend(l.warnings.iter().map(|w| format!("unit {}: {w}", u.id)));
                let [root] = l.dom.root().children()[..] else {
                    wrong.push(format!("unit {} ({}) isn't shown: a unit's file holds one instance at the top, and this one {}", u.id, u.path, l.dom.root().children().len()));
                    continue;
                };
                let name = l.dom.get_by_ref(root).map_or("", |r| r.name.as_str());
                if names.last() != Some(&name) {
                    let name: String = name.chars().take(100).collect();
                    wrong.push(format!("unit {} ({}) shows as {name:?}, its name in its file", u.id, u.path));
                }
                let parent = tree.at(&names[..names.len() - 1]);
                l.dom.transfer(root, &mut tree.dom, parent);
            }
            Err(e) => wrong.push(format!("unit {} ({}) isn't shown: {}", u.id, u.path, e.0)),
        }
    }
    listed(wrong, warnings);
    Ok(())
}

/// A world's terrain, and its material slots when it has them.
type Ground = (Grid, Option<Vec<Slot>>);

/// The declared boxes of a world's `terrain` folder in one grid, so they join up, and its
/// slots; None when it declares none.
fn boxes(dir: &Path, warnings: &mut Vec<String>) -> Result<Option<Ground>, LoadError> {
    #[derive(Deserialize)]
    struct File {
        #[serde(default)]
        ranges: Vec<String>,
    }
    let file = dir.join("terrain.json");
    let Some(t) = text(&file)? else { return Ok(None) };
    let bad = |e: String| LoadError(format!("{}: {e}", file.display()));
    let f: File = serde_json::from_str(&t).map_err(|e| bad(format!("it isn't a terrain declaration ({e})")))?;
    let mut ids = BTreeSet::new();
    for r in &f.ranges {
        let (a, b) = r.split_once("..").unwrap_or((r, r));
        let (Some(a), Some(b)) = (box_id(a), box_id(b)) else { return Err(bad(format!("{r:?} isn't a range of boxes (0_0_0..1_0_1)"))) };
        let ends: [(i32, i32); 3] = std::array::from_fn(|k| (a[k].min(b[k]), a[k].max(b[k])));
        if ids.len() + ends.iter().map(|(a, b)| (b - a + 1) as usize).product::<usize>() > MOST_BOXES {
            return Err(bad(format!("it declares more than {MOST_BOXES} boxes")));
        }
        let [x, y, z] = ends;
        ids.extend((x.0..=x.1).flat_map(|x| (y.0..=y.1).flat_map(move |y| (z.0..=z.1).map(move |z| [x, y, z]))));
    }
    if ids.is_empty() {
        return Ok(None);
    }
    let (mut grid, mut wrong) = (Grid::default(), vec![]);
    for id in ids {
        let name = id.map(|v| v.to_string()).join("_");
        match read_box(dir, &name, id) {
            Ok(Some(c)) if !c.is_air() => drop(grid.chunks.insert(id, c)),
            Ok(Some(_)) => {}
            Ok(None) => wrong.push(format!("terrain box {name} isn't shown: it has no file yet (gate world pull terrain:{name})")),
            Err(e) => wrong.push(format!("terrain box {name} isn't shown: {e}")),
        }
    }
    listed(wrong, warnings);
    Ok(Some((grid, slots(dir, warnings))))
}

/// A box's voxels: from its `.vox`, what gate itself compares, else from its region.
fn read_box(dir: &Path, name: &str, id: [i32; 3]) -> Result<Option<Chunk>, String> {
    let file = dir.join(format!("{name}.vox"));
    match std::fs::metadata(&file) {
        Ok(m) if m.len() != VOX_LEN as u64 => return Err(format!("{name}.vox is {} bytes, not {VOX_LEN}", m.len())),
        Ok(_) => return terrain::read_vox(&bytes(&file).map_err(|e| e.to_string())?).map(Some),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.to_string()),
    }
    let bytes = match bytes(&dir.join(format!("{name}.rbxm"))) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.to_string()),
    };
    let (l, _) = load_counted(&bytes, UNPACKED).map_err(|e| e.0)?;
    let region = l.dom.root().children().first().and_then(|r| l.dom.get_by_ref(*r)).and_then(|r| r.properties.get(&ustr("SmoothGrid")));
    let Some(Variant::BinaryString(blob)) = region else { return Err(format!("{name}.rbxm holds no terrain")) };
    let empty = Chunk { slot: terrain::Plane::Same(0), solid: terrain::Plane::Same(0), liquid: terrain::Plane::Same(0) };
    Ok(Some(terrain::decode(blob.as_ref())?.chunks.remove(&id).unwrap_or(empty)))
}

/// The material slots of a `terrain` folder.
fn slots(dir: &Path, warnings: &mut Vec<String>) -> Option<Vec<Slot>> {
    let read = text(&dir.join("slots.json")).map_err(|e| e.0).and_then(|t| t.map(|t| terrain::read_slots_json(&t)).transpose());
    read.unwrap_or_else(|e| {
        warnings.push(format!("slots.json can't be read ({e}), so terrain has its usual colours"));
        None
    })
}

/// A `TerrainRegion` of the world folder it is in gets the colours beside it: it holds none.
pub(crate) fn colors_beside(file: &Path, loaded: &mut Loaded) {
    let roots = loaded.dom.root().children().to_vec();
    let regions: Vec<Ref> = roots.into_iter().filter(|r| loaded.dom.get_by_ref(*r).is_some_and(|i| i.class == "TerrainRegion")).collect();
    if regions.is_empty() {
        return;
    }
    let Some(slots) = slots(file.parent().unwrap_or(Path::new(".")), &mut loaded.warnings) else { return };
    for r in regions {
        if let Some(i) = loaded.dom.get_by_ref_mut(r) {
            i.properties.insert(ustr(SLOTS_BESIDE), Variant::BinaryString(terrain::write_slots(&slots).into()));
        }
    }
}

pub(crate) fn not_a_box(len: u64) -> String {
    format!("not a terrain box of a gate world: those are {VOX_LEN} bytes (this is {len}) and named by their place, like 0_0_-1.vox")
}

/// Opens one `.vox`, as the region of the same voxels. It has no header: its length and its
/// name, which is the only place that says where it is, are what there is to know it by.
pub(crate) fn load_vox(file: &Path, bytes: &[u8]) -> Result<Loaded, LoadError> {
    let name = file.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let Some(id) = box_id(&name).filter(|_| bytes.len() == VOX_LEN) else {
        return fail(not_a_box(bytes.len() as u64));
    };
    let chunk = terrain::read_vox(bytes).map_err(LoadError)?;
    let blob = terrain::encode(&Grid { chunks: [(id, chunk)].into() });
    let region = InstanceBuilder::new("TerrainRegion").with_name(name).with_property("SmoothGrid", Variant::BinaryString(blob.into()));
    let dom = WeakDom::new(InstanceBuilder::new("DataModel").with_child(region));
    let mut l = Loaded { dom, format: Format::Binary, kind: Kind::Model, warnings: vec![] };
    colors_beside(file, &mut l);
    Ok(l)
}

/// Sets what the project's service nodes own (`$properties`, `$attributes`).
fn services(project: &Value, file: &str, tree: &mut Tree, warnings: &mut Vec<String>) {
    let mut wrong = vec![];
    for (name, node) in project.get("tree").and_then(Value::as_object).into_iter().flatten().filter(|(n, _)| !n.starts_with('$')) {
        let own = |key: &str| node.get(key).and_then(Value::as_object).filter(|o| !o.is_empty());
        let (props, attrs) = (own("$properties"), own("$attributes"));
        if props.is_none() && attrs.is_none() {
            continue;
        }
        let at = tree.at(&[name]);
        let inst = tree.dom.get_by_ref_mut(at).expect("just made");
        for (key, v) in props.into_iter().flatten() {
            match property(inst.class.as_str(), key, v) {
                Ok((key, v)) => drop(inst.properties.insert(ustr(key), v)),
                Err(e) => wrong.push(format!("{name}.{key} in {file} isn't shown: {e}")),
            }
        }
        let mut all = Attributes::new();
        for (key, v) in attrs.into_iter().flatten() {
            let (ty, v) = explicit(v).unwrap_or_else(|| (if v.is_boolean() { "Bool" } else if v.is_string() { "String" } else { "Float64" }, v));
            match value(ty, v) {
                Ok(v) => drop(all.insert(key.clone(), v)),
                Err(e) => wrong.push(format!("{name}'s attribute {key} in {file} isn't shown: {e}")),
            }
        }
        if attrs.is_some() {
            inst.properties.insert(ustr("Attributes"), Variant::Attributes(all));
        }
    }
    listed(wrong, warnings);
}

/// `{"Vector3": [1, 2, 3]}`: a value that names its type.
fn explicit(v: &Value) -> Option<(&str, &Value)> {
    let (k, v) = v.as_object().filter(|o| o.len() == 1)?.iter().next()?;
    k.starts_with(|c: char| c.is_ascii_uppercase()).then_some((k, v))
}

/// A property of a class as the project writes it: its real name, and its value.
fn property(class: &str, name: &str, v: &Value) -> Result<(&'static str, Variant), String> {
    let db = rbx_reflection_database::get().map_err(|e| e.to_string())?;
    let find = |name: &str| db.classes.get(class).and_then(|c| db.superclasses_iter(c).find_map(|c| c.properties.get(name)));
    let mut p = find(name).ok_or_else(|| format!("{class} has no such property"))?;
    if let PropertyKind::Alias { alias_for } = &p.kind {
        p = find(alias_for).unwrap_or(p);
    }
    let v = match (&p.data_type, explicit(v)) {
        (DataType::Enum(e), x) => {
            let items = &db.enums.get(*e).ok_or("its enum is unknown")?.items;
            let v = x.map_or(v, |x| x.1);
            let named = v.as_str().map(|s| s.rsplit('.').next().unwrap_or(s)).and_then(|s| items.get(s).copied());
            let n = named.or(v.as_u64().and_then(|n| u32::try_from(n).ok())).ok_or_else(|| format!("{v} isn't an item of {e}"))?;
            Variant::Enum(Enum::from_u32(n))
        }
        (_, Some((ty, v))) => value(ty, v)?,
        (DataType::Value(ty), None) => value(&format!("{ty:?}"), v)?,
        _ => return Err("its type is unknown".into()),
    };
    Ok((p.name, v))
}

fn value(ty: &str, v: &Value) -> Result<Variant, String> {
    let wrong = || format!("{v} isn't a {ty}");
    let number = || v.as_f64().ok_or_else(wrong);
    fn list<const K: usize>(v: &Value) -> Option<[f32; K]> {
        let v: Vec<f32> = v.as_array()?.iter().map(|x| x.as_f64().map(|x| x as f32)).collect::<Option<_>>()?;
        v.try_into().ok()
    }
    Ok(match ty {
        "Bool" => Variant::Bool(v.as_bool().ok_or_else(wrong)?),
        "String" => Variant::String(v.as_str().ok_or_else(wrong)?.into()),
        "Int32" => Variant::Int32(v.as_i64().and_then(|n| i32::try_from(n).ok()).ok_or_else(wrong)?),
        "Int64" => Variant::Int64(v.as_i64().ok_or_else(wrong)?),
        "Float32" => Variant::Float32(number()? as f32),
        "Float64" => Variant::Float64(number()?),
        "Vector2" => list(v).map(|[x, y]| Variant::Vector2(Vector2::new(x, y))).ok_or_else(wrong)?,
        "Vector3" => list(v).map(|[x, y, z]| Variant::Vector3(Vector3::new(x, y, z))).ok_or_else(wrong)?,
        "Color3" => list(v).map(|[r, g, b]| Variant::Color3(Color3::new(r, g, b))).ok_or_else(wrong)?,
        "Color3uint8" => list(v).map(|c: [f32; 3]| c.map(|c| c as u8)).map(|[r, g, b]| Variant::Color3uint8(Color3uint8::new(r, g, b))).ok_or_else(wrong)?,
        "BrickColor" => Variant::BrickColor(v.as_u64().and_then(|n| BrickColor::from_number(u16::try_from(n).ok()?)).ok_or_else(wrong)?),
        "UDim" => list(v).map(|[s, o]| Variant::UDim(UDim::new(s, o as i32))).ok_or_else(wrong)?,
        "UDim2" => {
            let a = v.as_array().filter(|a| a.len() == 2).and_then(|a| Some((list(&a[0])?, list(&a[1])?)));
            let ([xs, xo], [ys, yo]) = a.ok_or_else(wrong)?;
            Variant::UDim2(UDim2::new(UDim::new(xs, xo as i32), UDim::new(ys, yo as i32)))
        }
        _ => return Err(format!("the viewer doesn't read a {ty} from a project file")),
    })
}

//! A world folder and a terrain box as the viewer's input: one made here as gate lays it out
//! (`docs/design/world.md`), with Studio's own captures of terrain (spike W8, test-gate).

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};

use gate_view::load::{load_path, Kind};
use gate_view::mesh::Shape;
use gate_view::scene::{scene_of, Scene, SceneOptions};
use gate_view::{cli, shots};
use rbx_dom_weak::types::{CFrame, Matrix3, Variant, Vector3};
use rbx_dom_weak::{ustr, InstanceBuilder, WeakDom};
use serde_json::{json, Value};

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        let d = std::env::temp_dir().join(format!("gate-view-world-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        Dir(d)
    }

    fn put(&self, name: &str, bytes: impl AsRef<[u8]>) {
        let f = self.0.join(name);
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(f, bytes).unwrap();
    }

    fn json(&self, name: &str, v: Value) {
        self.put(name, v.to_string());
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/terrain").join(name)).unwrap()
}

fn vox(name: &str) -> Vec<u8> {
    let mut v = vec![];
    flate2::read::GzDecoder::new(&fixture(name)[..]).read_to_end(&mut v).unwrap();
    v
}

fn part(name: &str, x: f32) -> InstanceBuilder {
    InstanceBuilder::new("Part")
        .with_name(name)
        .with_property("Size", Vector3::new(4.0, 4.0, 4.0))
        .with_property("CFrame", CFrame::new(Vector3::new(x, 300.0, 1300.0), Matrix3::identity()))
}

fn unit(root: InstanceBuilder) -> Vec<u8> {
    let dom = WeakDom::new(InstanceBuilder::new("DataModel").with_child(root));
    let mut out = vec![];
    rbx_binary::to_writer(&mut out, &dom, dom.root().children()).unwrap();
    out
}

const SLOTS: &str = r#"{"slots":[{"slot":2,"material":"Grass","variant":"","color":[1,0,0]},{"slot":14,"material":"Ground","variant":"","color":[0,0,1]}]}"#;

/// A project whose world has three units, one declared inside another, one not pulled yet, two boxes
/// and values of two services.
fn world(name: &str) -> Dir {
    let d = Dir::new(name);
    d.json(
        "default.project.json",
        json!({
            "name": "t", "gate": {"world": "world"},
            "tree": {
                "$className": "DataModel",
                "Workspace": {"$properties": {"Gravity": 50, "Wobble": 3}, "Map": {"$className": "Model"}},
                "Lighting": {"$properties": {"ClockTime": 18.5, "Ambient": {"Color3": [1, 0, 0]}, "Technology": "Future"}, "$attributes": {"Mood": "dusk"}},
                "ReplicatedStorage": {"Code": {"$path": "src"}}
            }
        }),
    );
    d.json(
        "world/units.json",
        json!([
            {"id": "quay", "path": "Workspace.Map.Harbor.Quay", "class": "Part"},
            {"id": "crane", "path": "Workspace.Map.Dock.Crane", "class": "Part"},
            {"id": "harbor", "path": "Workspace.Map.Harbor", "class": "Model", "owned": "git", "note": "main quay"},
            {"id": "lamp", "path": "ReplicatedStorage.Kit.Lamp", "class": "Part"},
            {"id": "later", "path": "Workspace.Map.Later", "class": "Model"}
        ]),
    );
    d.put("world/units/harbor.rbxm", unit(InstanceBuilder::new("Model").with_name("Harbor").with_child(part("Quay", 2300.0))));
    d.put("world/units/crane.rbxm", unit(part("Crane", 2310.0)));
    d.put("world/units/lamp.rbxm", unit(part("Lamp", 0.0)));
    d.json("world/terrain/terrain.json", json!({"ranges": ["17_2_10..18_2_10", "12_2_10"], "note": "the hill"}));
    d.put("world/terrain/slots.json", SLOTS);
    // One box as gate compares it, one as a region only, and 17_2_10 not pulled yet.
    d.put("world/terrain/18_2_10.vox", vox("18_2_10.vox.gz"));
    d.put("world/terrain/12_2_10.rbxm", fixture("12_2_10.rbxm"));
    d
}

/// Every file under a folder: its bytes and when it was written.
fn all(dir: &Path) -> BTreeMap<PathBuf, (Vec<u8>, std::time::SystemTime)> {
    let mut out = BTreeMap::new();
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(d) = dirs.pop() {
        for e in std::fs::read_dir(d).unwrap().map(|e| e.unwrap().path()) {
            if e.is_dir() {
                dirs.push(e);
            } else {
                let at = std::fs::metadata(&e).unwrap().modified().unwrap();
                out.insert(e.clone(), (std::fs::read(&e).unwrap(), at));
            }
        }
    }
    out
}

fn run(args: &[&str]) -> Value {
    shots::run(&cli::parse([&["gate-view"], args].concat(), None).unwrap()).unwrap_or_else(|e| panic!("{}", e.message))
}

fn triangles(s: &Scene, of: Shape) -> usize {
    s.draws.iter().filter(|d| d.shape == of).map(|d| d.mesh.indices.len() / 3).sum()
}

#[test]
fn world_folder_is_one_tree_with_units_terrain_and_service_values() {
    let d = world("tree");
    let before = all(&d.0);
    let l = load_path(&d.0.join("world")).unwrap();
    assert_eq!(l.kind, Kind::World);
    let at = |path: &str| {
        path.split('.').try_fold(l.dom.root(), |at, name| at.children().iter().filter_map(|c| l.dom.get_by_ref(*c)).find(|c| c.name == name)).unwrap_or_else(|| panic!("{path}"))
    };
    let class = |path: &str| at(path).class.to_string();
    assert_eq!(["Workspace", "Workspace.Map", "Workspace.Map.Harbor", "Workspace.Map.Dock.Crane", "Workspace.Terrain", "ReplicatedStorage.Kit", "ReplicatedStorage.Kit.Lamp"].map(class), ["Workspace", "Model", "Model", "Part", "Terrain", "Folder", "Part"]);
    assert_eq!(at("Workspace.Map.Harbor").children().len(), 1);
    let value = |path: &str, name: &str| at(path).properties.get(&ustr(name)).cloned();
    assert_eq!(value("Workspace", "Gravity"), Some(Variant::Float32(50.0)));
    assert_eq!(value("Lighting", "ClockTime"), Some(Variant::Float32(18.5)));
    assert!(matches!(value("Lighting", "Ambient"), Some(Variant::Color3(c)) if (c.r, c.g) == (1.0, 0.0)));
    assert!(matches!(value("Lighting", "Technology"), Some(Variant::Enum(_))));
    assert!(matches!(value("Lighting", "Attributes"), Some(Variant::Attributes(a)) if a.get("Mood") == Some(&Variant::String("dusk".into()))));
    let warned = |what: &str| assert_eq!(l.warnings.iter().filter(|w| w.contains(what)).count(), 1, "{what}: {:?}", l.warnings);
    warned("unit later (Workspace.Map.Later) isn't shown: it has no file yet");
    warned("terrain box 17_2_10 isn't shown: it has no file yet");
    warned("Workspace.Wobble in default.project.json isn't shown: Workspace has no such property");
    warned("unit quay (Workspace.Map.Harbor.Quay) isn't shown by itself: it is in unit harbor");
    assert_eq!(l.warnings.len(), 4, "{:?}", l.warnings);

    let s = scene_of(&l, &SceneOptions::default());
    assert_eq!((s.counts.parts, s.counts.drawn, s.counts.approximated), (2, 2, 1));
    let hill = scene_of(&load_path(&d.0.join("world/terrain/18_2_10.vox")).unwrap(), &SceneOptions::default());
    assert!(triangles(&hill, Shape::Terrain) > 5000);
    let ground = scene_of(&load_path(&d.0.join("world/terrain/12_2_10.rbxm")).unwrap(), &SceneOptions::default());
    assert_eq!(triangles(&s, Shape::Terrain), triangles(&hill, Shape::Terrain) + triangles(&ground, Shape::Terrain));
    // Grass and Ground as slots.json has them, in the two files too; a vertex's alpha is the
    // material's pattern.
    let [grass, earth] = ["Grass", "Ground"].map(|m| gate_view::materials::named(m).unwrap());
    for (s, color) in [(&s, [255, 0, 0, grass]), (&s, [0, 0, 255, earth]), (&hill, [255, 0, 0, grass]), (&ground, [0, 0, 255, earth])] {
        assert!(s.draws.iter().filter(|d| d.shape == Shape::Terrain).flat_map(|d| &d.mesh.vertices).any(|v| v.color == color), "{color:?}");
    }
    // Lit by the project's Lighting values.
    let lit = serde_json::to_value(s.report("world")).unwrap()["lighting"].clone();
    assert_eq!((lit["from"].as_str(), lit["clockTime"].as_f64()), (Some("place"), Some(18.5)));
    assert!(!s.notes.iter().any(|n| n.contains("Baseplate")), "{:?}", s.notes);

    // The project's folder is the same.
    let p = load_path(&d.0).unwrap();
    assert_eq!((p.kind, p.warnings), (Kind::World, l.warnings));
    let v = run(&[d.0.to_str().unwrap(), "--info", "--json", "--focus", "Workspace.Map.Dock.Crane"]);
    assert_eq!((v["kind"].as_str(), v["focus"]["bounds"]["min"][0].as_f64()), (Some("world"), Some(2308.0)));
    assert_eq!(all(&d.0), before, "nothing in the folder changed");
}

#[test]
fn world_folder_errors_name_what_is_wrong() {
    let d = world("errors");
    let err = |p: &str| load_path(&d.0.join(p)).err().unwrap_or_else(|| panic!("{p} opened")).0;
    d.put("empty/readme.txt", "");
    assert!(err("empty").contains("isn't a gate world folder"), "{}", err("empty"));
    d.json("plain/default.project.json", json!({"name": "p", "tree": {}}));
    assert!(err("plain").contains("names no world folder"), "{}", err("plain"));
    d.json("early/default.project.json", json!({"name": "p", "gate": {"world": "world"}, "tree": {}}));
    assert!(err("early").contains("holds no units and no terrain yet"), "{}", err("early"));
    // A project never sends the viewer to another computer or a place of its own.
    for away in ["//server/share/world", "C:/world", "/world"] {
        if cfg!(not(windows)) && away.starts_with('C') {
            continue; // an ordinary name there
        }
        d.json("away/default.project.json", json!({"name": "p", "gate": {"world": away}, "tree": {}}));
        assert!(err("away").contains("names no world folder"), "{away}: {}", err("away"));
    }
    let units = |v: Value| d.json("world/units.json", v);
    for (v, says) in [
        (json!({"units": []}), "isn't a list of units"),
        (json!([{"id": "../../secret", "path": "Workspace.A"}]), "can't be a unit's id"),
        (json!([{"id": "a", "path": "Workspace.A"}, {"id": "a", "path": "Workspace.B"}]), "is there twice"),
        (json!([{"id": "a", "path": "Workspace"}]), "isn't a path"),
        (json!([{"id": "a", "path": "Workspace..A"}]), "isn't a path"),
    ] {
        units(v);
        assert!(err("world").contains(says), "{}", err("world"));
    }
    units(json!([]));
    for (r, says) in [("0_0", "isn't a range"), ("0_0_0..1023_1023_1023", "more than 1024 boxes"), ("-1023_0_0..1023_0_0", "more than 1024 boxes")] {
        d.json("world/terrain/terrain.json", json!({"ranges": [r]}));
        assert!(err("world").contains(says), "{}", err("world"));
    }

    d.put("torn/default.project.json", "{");
    assert!(err("torn").contains("can't be read as a project file"), "{}", err("torn"));

    // One broken file never takes the rest with it.
    units(json!([{"id": "harbor", "path": "Workspace.Map.Harbor"}, {"id": "lamp", "path": "Workspace.Lamp"}]));
    d.json("world/terrain/terrain.json", json!({"ranges": ["18_2_10", "12_2_10"]}));
    d.put("world/units/harbor.rbxm", "not a model");
    d.put("world/terrain/18_2_10.vox", [0; 100]);
    d.put("world/terrain/slots.json", "{");
    let l = load_path(&d.0.join("world")).unwrap();
    for says in ["unit harbor (Workspace.Map.Harbor) isn't shown", "18_2_10.vox is 100 bytes", "slots.json can't be read"] {
        assert!(l.warnings.iter().any(|w| w.contains(says)), "{says}: {:?}", l.warnings);
    }
    assert_eq!(scene_of(&l, &SceneOptions::default()).counts.drawn, 1);
}

#[test]
fn world_units_are_one_instance_each_under_folders_of_their_own() {
    let d = Dir::new("units");
    d.json(
        "units.json",
        json!([
            {"id": "two", "path": "Workspace.Two"},
            {"id": "named", "path": "Workspace.Named"},
            {"id": "lamp", "path": "Workspace.Dock.Lamp"},
            {"id": "pipe", "path": "Workspace.Pipe"}
        ]),
    );
    let dom = WeakDom::new(InstanceBuilder::new("DataModel").with_children([part("Two", 0.0), part("Two", 9.0)]));
    let mut two = vec![];
    rbx_binary::to_writer(&mut two, &dom, dom.root().children()).unwrap();
    d.put("units/two.rbxm", two);
    // Its root has another unit's folder's name.
    d.put("units/named.rbxm", unit(part("Dock", 0.0)));
    d.put("units/lamp.rbxm", unit(part("Lamp", 0.0)));
    // A folder where a file should be.
    d.put("units/pipe.rbxm/x", "");
    let l = load_path(&d.0).unwrap();
    for says in ["unit two (Workspace.Two) isn't shown: a unit's file holds one instance at the top, and this one 2", "unit named (Workspace.Named) shows as \"Dock\"", "unit pipe (Workspace.Pipe) isn't shown: can't read"] {
        assert!(l.warnings.iter().any(|w| w.contains(says)), "{says}: {:?}", l.warnings);
    }
    let workspace = l.dom.get_by_ref(l.dom.root().children()[0]).unwrap();
    let tops: Vec<_> = workspace.children().iter().map(|c| l.dom.get_by_ref(*c).unwrap()).map(|i| (i.name.as_str(), i.class.as_str(), i.children().len())).collect();
    assert_eq!(tops, [("Dock", "Part", 0), ("Dock", "Folder", 1)]);
}

#[test]
fn world_vox_opens_by_its_length_and_name() {
    let d = Dir::new("vox");
    let hill = vox("18_2_10.vox.gz");
    d.put("18_2_10.vox", &hill);
    let v = run(&[d.0.join("18_2_10.vox").to_str().unwrap(), "--info", "--json"]);
    assert_eq!((v["kind"].as_str(), v["approximatedTotals"].clone()), (Some("model"), json!({"terrainApprox": 1})));
    assert!(v["bounds"]["min"][0].as_f64().unwrap() >= 18.0 * 128.0 - 2.0, "where its name says: {}", v["bounds"]);
    // Other programs' .vox, a cut one, and one whose name says no place.
    d.put("castle.vox", b"VOX \x96\0\0\0MAIN");
    d.put("1_2_3.vox", &hill[1..]);
    d.put("hill.vox", &hill);
    for f in ["castle.vox", "1_2_3.vox", "hill.vox"] {
        let e = load_path(&d.0.join(f)).err().unwrap().0;
        assert!(e.contains("not a terrain box of a gate world") && e.contains("294912 bytes"), "{e}");
    }
}

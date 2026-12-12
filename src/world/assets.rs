//! `world/assets.json`: meshes and images a copy made (an `EditableMesh`, an `EditableImage`)
//! that `gate world assets` uploaded as Roblox assets (design `docs/design/world.md` section 10,
//! roadmap W9-assets, route A from spike W-S11).
//!
//! - **Route A:** the copy's plugin uploads with `AssetService:CreateAssetAsync` (W-S11: in a
//!   hidden copy, no prompt, about 1.5 s per mesh, user or group creator) and swaps the content to
//!   the new asset id. No Open Cloud upload and no `asset:write` scope.
//! - **The creator** is the experience's owner, so every collaborator's Studio may load the asset:
//!   `CreatorType = Group` on a group-owned experience. A copy can't tell the owner (its
//!   `game.CreatorId` reads 0, `PlaceId` 0: W-S11), so gate passes it: `--group`/`--user`, else
//!   the project file's `gate.assetCreator` (`{"group": <id>}` or `{"user": <id>}`), else the
//!   place's owner from Open Cloud's asset read (`GET /assets/v1/assets/{placeId}`, scope
//!   `asset:read`, which the sign-in already has; `src/place.rs`), else a refusal saying how to
//!   set it.
//! - **The file** records each upload: unit, the instance's `GateId` and path, the property, the
//!   asset id, the creator and a hash of the source (the plugin's FNV-1a fingerprint of the mesh's
//!   vertices and faces or the image's pixels: Luau has no sha256 in Studio). `gate land` treats
//!   these ids as known (no "new asset id" warning).

use super::tree::Tree;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

/// Who uploads own: a group (a group-owned experience) or a user.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Creator {
    Group(u64),
    User(u64),
}

impl Creator {
    /// From `{"group": id}` or `{"user": id}`.
    pub fn from_json(v: &Value) -> Option<Creator> {
        match (v.get("group").and_then(Value::as_u64), v.get("user").and_then(Value::as_u64)) {
            (Some(g), None) if g != 0 => Some(Creator::Group(g)),
            (None, Some(u)) if u != 0 => Some(Creator::User(u)),
            _ => None,
        }
    }

    pub fn json(&self) -> Value {
        serde_json::to_value(self).unwrap()
    }

    /// What the plugin is sent: `{type: "Group" | "User", id}` (`Enum.AssetCreatorType`).
    pub fn spec(&self) -> Value {
        match self {
            Creator::Group(g) => serde_json::json!({"type": "Group", "id": g}),
            Creator::User(u) => serde_json::json!({"type": "User", "id": u}),
        }
    }

    pub fn words(&self) -> String {
        match self {
            Creator::Group(g) => format!("group {g}"),
            Creator::User(u) => format!("user {u}"),
        }
    }
}

/// One upload.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub unit: String,
    /// The instance's `GateId` (None while it has none: before its first pull).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gid: Option<String>,
    /// Its path in the unit (root's name first) when uploaded; the second and later of same-named
    /// siblings read `Rock[2]`, `Rock[3]` ([`paths`]).
    pub path: String,
    /// `MeshContent`, `TextureContent`, ...
    pub property: String,
    /// `Mesh` or `Image`.
    #[serde(rename = "type")]
    pub kind: String,
    pub asset_id: u64,
    pub creator: Creator,
    /// The plugin's fingerprint of the source (FNV-1a and length; see the module doc).
    pub source: String,
    /// Uploaded, but the swap failed: the next `gate world assets` swaps this id in again when
    /// the source matches, instead of uploading twice. Cleared once it swaps.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unswapped: bool,
}

/// `world/assets.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetsFile {
    #[serde(default)]
    pub assets: Vec<Entry>,
}

impl AssetsFile {
    pub fn parse(text: &str, label: &str) -> Result<AssetsFile, String> {
        serde_json::from_str(text).map_err(|e| format!("{label} isn't an assets file gate can read ({e}): fix or remove it"))
    }

    pub fn path(world_dir: &Path) -> PathBuf {
        world_dir.join("assets.json")
    }

    /// The world folder's file; none yet is empty.
    pub fn load(world_dir: &Path) -> Result<AssetsFile, String> {
        let f = AssetsFile::path(world_dir);
        match std::fs::read_to_string(&f) {
            Ok(t) => AssetsFile::parse(&t, &f.display().to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(AssetsFile::default()),
            Err(e) => Err(format!("read {}: {e}", f.display())),
        }
    }

    /// Writes it sorted (unit, path, property), one entry per line.
    pub fn save(&self, world_dir: &Path) -> Result<(), String> {
        let f = AssetsFile::path(world_dir);
        let mut list = self.assets.clone();
        list.sort_by(|a, b| (&a.unit, &a.path, &a.property).cmp(&(&b.unit, &b.path, &b.property)));
        let lines: Vec<String> = list.iter().map(|e| format!("    {}", serde_json::to_string(e).unwrap())).collect();
        let text = if lines.is_empty() { "{\n  \"assets\": []\n}\n".to_string() } else { format!("{{\n  \"assets\": [\n{}\n  ]\n}}\n", lines.join(",\n")) };
        std::fs::create_dir_all(world_dir).map_err(|e| format!("create {}: {e}", world_dir.display()))?;
        std::fs::write(&f, text).map_err(|e| format!("write {}: {e}", f.display()))
    }

    /// Adds `e`, replacing an entry for the same instance and property: the same `GateId`, or the
    /// same path when the entry there has none yet (one with a `GateId` is another instance that
    /// has since left the path, or a sibling).
    pub fn put(&mut self, e: Entry) {
        self.assets.retain(|x| {
            let same_inst = match (&x.gid, &e.gid) {
                (Some(a), Some(b)) => a == b,
                (None, _) => x.path == e.path,
                (Some(_), None) => false,
            };
            !(x.unit == e.unit && x.property == e.property && same_inst)
        });
        self.assets.push(e);
    }

    /// Gives `unit`'s entries without a `GateId` the one their instance got in the pull after the
    /// upload (`tree`: the unit's file), dropping an older entry for the same instance.
    pub fn fill_gids(&mut self, unit: &str, tree: &Tree) {
        let by_path: BTreeMap<String, &str> = paths(tree).into_iter().enumerate().filter_map(|(i, p)| Some((p?, tree.nodes[i].gid.as_deref()?))).collect();
        let (mut bare, kept): (Vec<Entry>, Vec<Entry>) = std::mem::take(&mut self.assets).into_iter().partition(|e| e.unit == unit && e.gid.is_none());
        self.assets = kept;
        for e in bare.iter_mut() {
            e.gid = by_path.get(&e.path).map(|g| g.to_string());
        }
        // (the ones that stay without an id first: `put` never takes a path from them after)
        bare.sort_by_key(|e| e.gid.is_some());
        for e in bare {
            self.put(e);
        }
    }

    pub fn ids(&self) -> BTreeSet<u64> {
        self.assets.iter().map(|e| e.asset_id).collect()
    }
}

/// Each node's path as the plugin's `Assets.find` words it, so one path names one instance: the
/// second and later of same-named siblings get their number (`Rock`, `Rock[2]`). None inside a
/// derived subtree, which nothing uploads.
pub fn paths(tree: &Tree) -> Vec<Option<String>> {
    let mut seen: HashMap<(usize, &str), usize> = HashMap::new();
    let mut out: Vec<Option<String>> = vec![];
    // (nodes are parent first)
    for n in &tree.nodes {
        let path = match n.parent {
            _ if n.derived => None,
            None => Some(n.name.clone()),
            Some(p) => {
                let k = seen.entry((p, n.name.as_str())).or_default();
                *k += 1;
                out[p].as_ref().map(|above| if *k == 1 { format!("{above}.{}", n.name) } else { format!("{above}.{}[{k}]", n.name) })
            }
        };
        out.push(path);
    }
    out
}

/// The content properties `gate world assets` uploads, per class (the plugin's `Assets.PROPS`).
const UPLOADS: &[(&str, &[&str])] = &[
    ("MeshPart", &["MeshContent", "TextureContent"]),
    ("SpecialMesh", &["MeshContent", "TextureContent"]),
    ("Decal", &["ColorMapContent", "NormalMapContent", "MetalnessMapContent", "RoughnessMapContent", "EmissiveMaskContent"]),
    ("Texture", &["ColorMapContent", "NormalMapContent", "MetalnessMapContent", "RoughnessMapContent", "EmissiveMaskContent"]),
    ("SurfaceAppearance", &["ColorMapContent", "NormalMapContent", "MetalnessMapContent", "RoughnessMapContent", "EmissiveMaskContent"]),
    ("ParticleEmitter", &["TextureContent"]),
    ("Beam", &["TextureContent"]),
    ("Trail", &["TextureContent"]),
    ("ImageLabel", &["ImageContent"]),
    ("ImageButton", &["ImageContent", "HoverImageContent", "PressedImageContent"]),
];

/// Whether `gate world assets` can upload what `class.prop` holds; else only a hand-set asset id
/// helps.
pub fn uploads(class: &str, prop: &str) -> bool {
    UPLOADS.iter().any(|(c, props)| *c == class && props.contains(&prop))
}

/// What `gate world assets` uploads a content property as (the plugin's `Assets.PROPS`).
pub fn upload_type(prop: &str) -> &'static str {
    if prop == "MeshContent" {
        "Mesh"
    } else {
        "Image"
    }
}

/// The creator a project file names (`gate.assetCreator`). `Err` when it is there but not one of
/// the two shapes.
pub fn project_creator(project_file: &Path) -> Result<Option<Creator>, String> {
    let text = std::fs::read_to_string(project_file).map_err(|e| format!("project file {}: {e}", project_file.display()))?;
    let v: Value = serde_json::from_str(&text).map_err(|e| format!("{} isn't JSON: {e}", project_file.display()))?;
    match v.pointer("/gate/assetCreator") {
        None | Some(Value::Null) => Ok(None),
        Some(c) => Creator::from_json(c).map(Some).ok_or_else(|| format!("{}: gate.assetCreator must be {{\"group\": <groupId>}} or {{\"user\": <userId>}}", project_file.display())),
    }
}

/// The refusal when gate can't tell who should own the uploads.
pub fn no_creator_words(looked_up: Option<&str>) -> String {
    let why = looked_up.map(|w| format!(" (looking up the place's owner failed: {w})")).unwrap_or_default();
    format!(
        "gate doesn't know who owns the experience, so it can't upload as its owner{why}. Add \"assetCreator\": {{\"group\": <groupId>}} under \"gate\" in the project file (a group-owned experience: the number in the group's URL; uploads then belong to the group, so every member's Studio can load them), or {{\"user\": <userId>}} for one owned by you, and commit it; or pass --group <id> / --user <id> for this run"
    )
}

/// Words for a failed upload: what the plugin said, plus what to do. A group creator that
/// fails for permission is the uploader's group role (design world.md 10).
pub fn upload_failure_words(said: &str, creator: Creator) -> String {
    let l = said.to_ascii_lowercase();
    let permission = ["permission", "forbidden", "not authorized", "unauthorized", "403", "not allowed", "insufficient"].iter().any(|w| l.contains(w));
    match creator {
        Creator::Group(g) if permission => format!(
            "the upload as group {g} was refused ({said}): your Roblox account's role in the group must be allowed to create group items (on the group's Roles page, the permission to create and edit community creations/assets). Ask the group's owner for it, then run gate world assets again"
        ),
        Creator::User(u) if permission => format!(
            "the upload as user {u} was refused ({said}): Studio must be signed in as that user to upload as them. On a group-owned experience use the group (gate.assetCreator {{\"group\": <id>}})"
        ),
        _ if l.contains("moderat") => format!("Roblox refused the upload ({said}): it failed moderation. Change the mesh or image and run gate world assets again"),
        _ if l.contains("timed out") || l.contains("timeout") => format!("the upload didn't finish in time ({said}); run gate world assets again (finished uploads are kept)"),
        _ => format!("the upload failed ({said}); run gate world assets again (finished uploads are kept)"),
    }
}

/// The owner in an Open Cloud asset read (`GET /assets/v1/assets/{id}`):
/// `creationContext.creator.{groupId | userId}` (strings or numbers).
pub fn creator_of_asset(v: &Value) -> Option<Creator> {
    let c = v.pointer("/creationContext/creator")?;
    let num = |k: &str| c.get(k).and_then(|x| x.as_u64().or_else(|| x.as_str().and_then(|s| s.parse().ok())));
    match (num("groupId"), num("userId")) {
        (Some(g), _) if g != 0 => Some(Creator::Group(g)),
        (_, Some(u)) if u != 0 => Some(Creator::User(u)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn creators_read_both_shapes_and_nothing_else() {
        assert_eq!(Creator::from_json(&json!({"group": 7})), Some(Creator::Group(7)));
        assert_eq!(Creator::from_json(&json!({"user": 9})), Some(Creator::User(9)));
        assert_eq!(Creator::from_json(&json!({"group": 7, "user": 9})), None);
        assert_eq!(Creator::from_json(&json!({"group": 0})), None);
        assert_eq!(Creator::Group(7).json(), json!({"group": 7}));
        assert_eq!(Creator::User(9).spec(), json!({"type": "User", "id": 9}));
        assert_eq!(creator_of_asset(&json!({"creationContext": {"creator": {"groupId": "55"}}})), Some(Creator::Group(55)));
        assert_eq!(creator_of_asset(&json!({"creationContext": {"creator": {"userId": 3}}})), Some(Creator::User(3)));
        assert_eq!(creator_of_asset(&json!({})), None);
    }

    #[test]
    fn assets_file_round_trips_sorted_and_put_replaces_the_same_instance() {
        let e = |unit: &str, gid: Option<&str>, path: &str, id: u64| Entry { unit: unit.into(), gid: gid.map(String::from), path: path.into(), property: "MeshContent".into(), kind: "Mesh".into(), asset_id: id, creator: Creator::Group(1), source: "00-1".into(), unswapped: false };
        let mut f = AssetsFile::default();
        f.put(e("hut", None, "Hut.Roof", 1));
        f.put(e("hut", Some("g1"), "Hut.Roof", 2));
        assert_eq!(f.assets.len(), 1, "the same path replaces");
        f.put(e("hut", Some("g1"), "Hut.Renamed", 3));
        assert_eq!(f.assets.len(), 1, "the same GateId replaces");
        f.put(e("barn", None, "Barn.Roof", 4));
        assert_eq!(f.ids(), [3, 4].into_iter().collect());
        let dir = std::env::temp_dir().join(format!("gate-assets-{}", std::process::id()));
        f.save(&dir).unwrap();
        let back = AssetsFile::load(&dir).unwrap();
        assert_eq!(back.assets[0].unit, "barn");
        assert_eq!(back.ids(), f.ids());
        let text = std::fs::read_to_string(AssetsFile::path(&dir)).unwrap();
        assert!(text.contains("\"assetId\":3") && text.contains("\"creator\":{\"group\":1}"), "{text}");
        let _ = std::fs::remove_dir_all(&dir);
        assert!(AssetsFile::parse("[1]", "x").unwrap_err().contains("isn't an assets file"));
    }

    #[test]
    fn same_named_siblings_keep_an_entry_each() {
        use rbx_dom_weak::types::{Attributes, Variant};
        use rbx_dom_weak::{InstanceBuilder, WeakDom};
        let id = |g: &str| Variant::Attributes(Attributes::new().with("GateId", Variant::String(g.into())));
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = dom.insert(dom.root_ref(), InstanceBuilder::new("Model").with_name("Hut").with_property("Attributes", id("h")));
        for g in ["r1", "r2", "r3"] {
            dom.insert(root, InstanceBuilder::new("Part").with_name("Rock").with_property("Attributes", id(g)));
        }
        let mut b = vec![];
        rbx_binary::to_writer(&mut b, &dom, &[root]).unwrap();
        let t = Tree::read(&b).unwrap();
        let words: Vec<String> = paths(&t).into_iter().flatten().collect();
        assert_eq!(words, ["Hut", "Hut.Rock", "Hut.Rock[2]", "Hut.Rock[3]"]);
        let e = |gid: Option<&str>, path: &str, id: u64| Entry { unit: "hut".into(), gid: gid.map(String::from), path: path.into(), property: "MeshContent".into(), kind: "Mesh".into(), asset_id: id, creator: Creator::Group(1), source: "s".into(), unswapped: false };
        let mut f = AssetsFile::default();
        // an older upload of r2, and a sibling with an id where a new one without is uploaded
        f.put(e(Some("r2"), "Hut.Rock", 1));
        for (path, n) in [("Hut.Rock", 2), ("Hut.Rock[2]", 3), ("Hut.Rock[3]", 4)] {
            f.put(e(None, path, n));
        }
        assert_eq!(f.assets.len(), 4, "{:?}", f.assets);
        f.fill_gids("hut", &t);
        let mut got: Vec<(Option<&str>, u64)> = f.assets.iter().map(|e| (e.gid.as_deref(), e.asset_id)).collect();
        got.sort();
        assert_eq!(got, [(Some("r1"), 2), (Some("r2"), 3), (Some("r3"), 4)]);
    }

    /// A land's refusal names `gate world assets` only for what the plugin uploads, and every
    /// name is a Content property of its class.
    #[test]
    fn uploads_are_the_plugins_props_and_real_names() {
        let plugin = include_str!("../../plugin/Gate.server.luau").replace("\r\n", "\n");
        let table = plugin.split_once("\nAssets.PROPS = {\n").unwrap().1.split_once("\n}\n").unwrap().0;
        let db = crate::world::tree::db();
        for (class, props) in UPLOADS {
            let theirs: Vec<&str> = if *class == "Texture" {
                assert!(plugin.contains("Assets.PROPS.Texture = Assets.PROPS.Decal"));
                UPLOADS.iter().find(|(c, _)| *c == "Decal").unwrap().1.to_vec()
            } else {
                let from = table.split_once(&format!("\t{class} = {{")).unwrap_or_else(|| panic!("the plugin has no {class}")).1;
                // up to the next class (a line with one tab and a letter)
                let end = from.match_indices("\n\t").find(|(i, _)| from[i + 2..].starts_with(char::is_alphabetic)).map_or(from.len(), |(i, _)| i);
                from[..end].split('"').filter(|w| w.ends_with("Content")).collect()
            };
            assert_eq!(&theirs, props, "{class}");
            for p in theirs.iter().filter(|_| *class != "Texture") {
                assert!(table.contains(&format!("{{ \"{p}\", \"{}\" }}", upload_type(p))), "{class}.{p}");
                assert!(!table.contains(&format!("{{ \"{p}\", \"{}\" }}", if upload_type(p) == "Mesh" { "Image" } else { "Mesh" })), "{class}.{p}");
            }
            for p in *props {
                let mut at = db.classes.get(class);
                let found = loop {
                    let c = at.unwrap_or_else(|| panic!("{class} has no {p}"));
                    if let Some(d) = c.properties.get(*p) {
                        break d;
                    }
                    at = c.superclass.as_ref().and_then(|s| db.classes.get(s));
                };
                assert!(matches!(found.data_type, rbx_reflection::DataType::Value(rbx_dom_weak::types::VariantType::Content)), "{class}.{p}");
            }
        }
        assert_eq!(table.matches(" = {").count() + 1, UPLOADS.len(), "the plugin uploads a class UPLOADS lacks");
    }

    #[test]
    fn upload_failures_say_what_to_do() {
        let g = upload_failure_words("CreateAssetAsync: User is not authorized to create assets for this group", Creator::Group(5));
        assert!(g.contains("role in the group") && g.contains("group 5"), "{g}");
        let u = upload_failure_words("Forbidden", Creator::User(8));
        assert!(u.contains("signed in as that user"), "{u}");
        assert!(upload_failure_words("timed out after 30 s", Creator::Group(5)).contains("didn't finish in time"));
        assert!(no_creator_words(None).contains("\"assetCreator\""));
    }
}

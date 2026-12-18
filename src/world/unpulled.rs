//! Reclaim's world check (design shared-studios.md, "After review"): before serve stops an idle
//! copy for someone waiting, it asks the copy's plugin to read the worktree's declared units and
//! terrain (copy `read` jobs: they write, mark and stamp nothing) and keeps the copy running when
//! any of them holds edits that aren't on disk yet.
//!
//! The plugin (feature [`CHECK_FEATURE`]) takes a **baseline** at its Studio launch's first
//! `begin` (never at a later one) and before it takes any job: each declared unit's fingerprint and its
//! outside references and joints, each declared box's `.vox` fingerprint, and the slot table
//! ([`Plan::base_spec`], sent with `begin`'s answer). That is what the copy's file holds, which
//! `gate studio up` opens again, so what still reads as its baseline loses nothing when stopped.
//!
//! A unit is **fine** when any of these holds for its bytes, and for its outside references and
//! joints (which serialize as nil, so the bytes can't show them):
//! - the copy has no such unit (nothing there to lose);
//! - it reads as its baseline;
//! - its fingerprint is the copy's stamp (`GateWorld.Stamps`), which a plugin with
//!   [`STAMP_AFTER_FEATURE`] sets only once the CLI has written the files (a pull) or from the
//!   file itself (a push); a stamp it set when a CLI without `stampAfter` pulled (at read time,
//!   before any file was written) comes back with `stampTrusted: false` and doesn't count;
//! - it reads as the worktree's file (`gate world status`'s `clean`, a reorder of children
//!   included); for references and joints, the copy holds none the sidecar files lack.
//!
//! The first read is cheap: one unsettled serialization per unit, nothing uploaded
//! ([`Plan::check_spec`]). Only a unit whose bytes match none of those is read again settled and
//! uploaded ([`Plan::settled_spec`]), to be compared with the file by content. Anything else is
//! **unpulled** (`gate world status` says `editedInCopy`, `differs` or `notPulled`). Terrain boxes
//! the same way by their `.vox` fingerprint (file, baseline, stamp); a material slot is unpulled
//! when it agrees with none of `slots.json`, the baseline and the stamp. Service values aren't
//! world state a pull takes: the project file holds them and every push delivers them.
//!
//! What the check can't see: edits outside declared units and boxes, units and boxes declared
//! after the copy's Studio started that differ from the file without an edit (no baseline), and a
//! reference cleared or a joint removed in the copy (only ones it adds or re-points count).
//! `reclaimWorldQuietSecs` still guards the first by time.

use super::files::{Joint, OutRef, UnitDecl, World};
use super::terrain::{fp, slot_agrees, slot_in, slots_of, BoxId, Files, Slot, BOXES_PER_JOB};
use super::tree::Tree;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;

/// The result id terrain jobs give the slot table.
const SLOTS: &str = super::terrain_cli::SLOTS;

/// The plugin takes a baseline at its first `begin` and answers check reads (`check: true`).
pub const CHECK_FEATURE: &str = "worldCheck";
/// The plugin stamps a pulled unit only once the CLI says the files are written (`stampAfter`).
pub const STAMP_AFTER_FEATURE: &str = "stampAfter";

/// What a copy's worktree declares: the units and boxes to read.
pub struct Plan {
    pub world: World,
    pub units: Vec<UnitDecl>,
    pub boxes: Vec<BoxId>,
    files: Files,
}

/// The plan for `project_file`'s world. `Ok(None)`: the project has no world folder
/// (`gate.world`), so there is nothing to check. Err: the project or its world doesn't read.
pub fn plan(project_file: &Path) -> Result<Option<Plan>, String> {
    if !has_world(project_file)? {
        return Ok(None);
    }
    let world = World::find(project_file)?;
    let units = world.load_units()?;
    let files = Files::of(&world.dir);
    let boxes = files.load_decl()?.boxes();
    Ok(Some(Plan { world, units, boxes, files }))
}

/// Whether `project_file` has a world folder (`gate.world`).
pub fn has_world(project_file: &Path) -> Result<bool, String> {
    let text = std::fs::read_to_string(project_file).map_err(|e| format!("project file {}: {e}", project_file.display()))?;
    let v: Value = serde_json::from_str(&text).map_err(|e| format!("{} isn't JSON: {e}", project_file.display()))?;
    Ok(v.pointer("/gate/world").is_some_and(|w| !w.is_null()))
}

/// How a unit's cheap check read came out.
#[derive(Debug, PartialEq, Eq)]
enum Look {
    Fine,
    Unpulled,
    /// The bytes match nothing cheap: read again settled and compare with the file.
    Settle,
}

impl Plan {
    pub fn is_empty(&self) -> bool {
        self.units.is_empty() && self.boxes.is_empty()
    }

    /// What the plugin takes its baseline of (`worldBase` in `begin`'s answer): the units, and the
    /// boxes and slot table.
    pub fn base_spec(&self) -> Value {
        let units: Vec<Value> = self.units.iter().map(|u| json!({"id": u.id, "path": u.path})).collect();
        let boxes: Vec<Value> = self.boxes.iter().map(|b| b.spec()).collect();
        json!({"units": units, "terrain": {"boxes": boxes}})
    }

    /// The units' cheap check read (`spec` of a copy world job), or None with no units.
    pub fn check_spec(&self) -> Option<Value> {
        let units: Vec<Value> = self.units.iter().map(|u| json!({"id": u.id, "path": u.path})).collect();
        (!units.is_empty()).then(|| json!({"kind": "read", "check": true, "units": units}))
    }

    /// The settled read (serialized until it holds still, uploaded) of units `ids`, an unmarked
    /// root at the path included.
    pub fn settled_spec(&self, ids: &[String]) -> Value {
        let units: Vec<Value> = self.units.iter().filter(|u| ids.contains(&u.id)).map(|u| json!({"id": u.id, "path": u.path, "byPath": true})).collect();
        json!({"kind": "read", "units": units})
    }

    /// The terrain read jobs, [`BOXES_PER_JOB`] boxes each (the first reads the slots too); no box
    /// is uploaded (`have: true`): its fingerprint is all the check needs.
    pub fn terrain_specs(&self) -> Vec<Value> {
        self.boxes
            .chunks(BOXES_PER_JOB)
            .enumerate()
            .map(|(k, chunk)| {
                let boxes: Vec<Value> = chunk
                    .iter()
                    .map(|b| {
                        let mut s = b.spec();
                        s["have"] = json!(true);
                        s
                    })
                    .collect();
                json!({"kind": "read", "units": [], "terrain": {"boxes": boxes, "slots": k == 0}})
            })
            .collect()
    }

    /// The check read's `results`: the units it finds unpulled, and the ones to read again
    /// settled. `trust_stamp`: the plugin stamps pulls only after the files are written. Err: a
    /// unit the plugin couldn't read (the check can't tell).
    pub fn units_checked(&self, results: &[Value], trust_stamp: bool) -> Result<(Vec<String>, Vec<String>), String> {
        let (mut unpulled, mut settle) = (vec![], vec![]);
        for u in &self.units {
            let r = super::cli::result_for(results, &u.id).ok_or_else(|| format!("the plugin didn't report unit {}", u.id))?;
            let file = match std::fs::read(self.world.unit_file(&u.id)) {
                Ok(b) => Some(fp(&b)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => return Err(format!("read {}: {e}", self.world.unit_file(&u.id).display())),
            };
            let sides = (self.world.load_refs(&u.id)?, self.world.load_joints(&u.id)?);
            match unit_look(r, file.as_deref(), (&sides.0, &sides.1), trust_stamp).map_err(|e| format!("unit {}: {e}", u.id))? {
                Look::Fine => {}
                Look::Unpulled => unpulled.push(u.id.clone()),
                Look::Settle => settle.push(u.id.clone()),
            }
        }
        Ok((unpulled, settle))
    }

    /// The settled read of units `ids` (`results`, uploaded `blobs` by unit id): the ones whose
    /// content isn't the worktree's file.
    pub fn units_settled(&self, ids: &[String], results: &[Value], blobs: &BTreeMap<String, Vec<u8>>) -> Result<Vec<String>, String> {
        let mut out = vec![];
        for id in ids {
            let r = super::cli::result_for(results, id).ok_or_else(|| format!("the plugin didn't report unit {id}"))?;
            if let Some(e) = r["error"].as_str() {
                return Err(format!("unit {id}: {e}"));
            }
            if r["found"] != true {
                // gone since the first read: nothing to lose; something there it won't take may hold edits
                if r["why"].as_str().is_some_and(|w| !w.is_empty()) {
                    out.push(id.clone());
                }
                continue;
            }
            let bytes = blobs.get(id).ok_or_else(|| format!("the plugin uploaded no bytes for unit {id}"))?;
            let live = Tree::read(bytes).map_err(|e| format!("the copy's serialization of {id} didn't read: {e}"))?;
            let file = match std::fs::read(self.world.unit_file(id)) {
                Ok(b) => Some(Tree::read(&b).map_err(|e| format!("{}: {e}", self.world.unit_file(id).display()))?),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => return Err(format!("read {}: {e}", self.world.unit_file(id).display())),
            };
            if unit_unpulled(file.as_ref(), &live) {
                out.push(id.clone());
            }
        }
        Ok(out)
    }

    /// The boxes (`terrain:<box>`) and slots (`terrain:slots`) the terrain reads' `results`
    /// (every chunk's, together) find unpulled. Err: the check can't tell.
    pub fn terrain_unpulled(&self, results: &[Value], trust_stamp: bool) -> Result<Vec<String>, String> {
        if self.boxes.is_empty() {
            return Ok(vec![]);
        }
        let mut out = vec![];
        for b in &self.boxes {
            let r = super::cli::result_for(results, &b.name()).ok_or_else(|| format!("the plugin didn't report terrain box {}", b.name()))?;
            if let Some(e) = r["error"].as_str() {
                return Err(format!("terrain box {}: {e}", b.name()));
            }
            let live = r["fp"].as_str().ok_or_else(|| format!("the plugin gave terrain box {} no fingerprint", b.name()))?;
            let file = self.files.read_vox(*b)?.map(|v| fp(&v));
            if file.as_deref() == Some(live) || r["base"].as_str() == Some(live) || (trust_stamp && r["stamp"].as_str() == Some(live)) {
                continue;
            }
            out.push(format!("terrain:{}", b.name()));
        }
        let r = super::cli::result_for(results, SLOTS).ok_or("the plugin didn't report the material slots")?;
        if let Some(e) = r["error"].as_str() {
            return Err(format!("material slots: {e}"));
        }
        let live = slots_of(&r["slots"]).map_err(|e| format!("the copy's material slots: {e}"))?;
        let stamp = r["stamp"].as_str().filter(|_| trust_stamp).and_then(|t| serde_json::from_str::<Value>(t).ok()).and_then(|v| slots_of(&v).ok());
        let base = r.get("base").filter(|b| b.is_array()).and_then(|b| slots_of(b).ok());
        if slots_unpulled(self.files.load_slots()?.as_deref(), &live, stamp.as_deref(), base.as_deref()) {
            out.push("terrain:slots".into());
        }
        Ok(out)
    }
}

/// One unit's cheap check read `r` against the file's fingerprint (`file`, None: no file) and its
/// sidecars (`sides`).
fn unit_look(r: &Value, file: Option<&str>, sides: (&[OutRef], &[Joint]), trust_stamp: bool) -> Result<Look, String> {
    if let Some(e) = r["error"].as_str() {
        return Err(e.to_string());
    }
    if r["found"] != true {
        // nothing at its path: nothing to lose. Something there the plugin won't take as the unit
        // (marked twice, another unit's mark) may hold edits
        return Ok(if r["why"].as_str().is_some_and(|w| !w.is_empty()) { Look::Unpulled } else { Look::Fine });
    }
    let live = r["fp"].as_str().ok_or("the plugin gave it no fingerprint")?;
    let base = r["base"].as_str();
    // references and joints to outside the unit: its baseline's, or none the sidecars lack
    let side_base = base.is_some() && r["side"].as_str().is_some() && r["side"] == r["baseSide"];
    if !side_base {
        let refs: Vec<OutRef> = serde_json::from_value(r.get("refs").cloned().unwrap_or(json!([]))).map_err(|e| format!("its references didn't read ({e})"))?;
        let joints: Vec<Joint> = serde_json::from_value(r.get("joints").cloned().unwrap_or(json!([]))).map_err(|e| format!("its joints didn't read ({e})"))?;
        if sides_added(sides, (&refs, &joints)) {
            return Ok(Look::Unpulled);
        }
    }
    // `stampTrusted: false`: the plugin stamped it when an older CLI's pull read it, before any
    // file was written (and maybe none was)
    let stamp = r["stamp"].as_str().filter(|_| trust_stamp && r["unmarked"] != true && r["stampTrusted"] != false);
    if base == Some(live) || stamp == Some(live) || file == Some(live) {
        return Ok(Look::Fine);
    }
    Ok(Look::Settle)
}

/// Whether the copy holds a reference or joint to outside the unit that the sidecar files don't:
/// one they lack, or one pointing elsewhere. One the copy cleared isn't counted (a recorded
/// reference whose target the copy lacks reads the same way).
pub fn sides_added(file: (&[OutRef], &[Joint]), live: (&[OutRef], &[Joint])) -> bool {
    live.0.iter().any(|r| !file.0.iter().any(|f| f.instance == r.instance && f.property == r.property && f.target == r.target)) || live.1.iter().any(|j| !file.1.contains(j))
}

/// Whether the copy's `live` unit holds what the worktree's `file` doesn't (by content, a reorder
/// of children aside).
pub fn unit_unpulled(file: Option<&Tree>, live: &Tree) -> bool {
    let Some(f) = file else { return true };
    !(f.hash == live.hash || f.same_content(live) || super::cli::order_only(f, live).is_some())
}

/// Whether a material slot in the copy (`live`) agrees with none of the file, the copy's stamp
/// and its baseline. A slot only the copy has counts: a pull would write it into `slots.json`.
pub fn slots_unpulled(file: Option<&[Slot]>, live: &[Slot], stamp: Option<&[Slot]>, base: Option<&[Slot]>) -> bool {
    let file = file.unwrap_or_default();
    let agrees = |list: Option<&[Slot]>, n: u8, l: Option<&Slot>| list.is_some_and(|s| slot_agrees(slot_in(s, n), l));
    (2..=63u8).any(|n| {
        let l = slot_in(live, n);
        !slot_agrees(slot_in(file, n), l) && !agrees(stamp, n, l) && !agrees(base, n, l)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> Tree {
        Tree::read(&std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/world").join(name)).unwrap()).unwrap()
    }

    /// A unit is unpulled only when its content isn't the file's.
    #[test]
    fn a_unit_is_unpulled_only_when_the_file_lacks_its_content() {
        let (base, edited) = (fixture("s2_base.rbxm"), fixture("s2_oursA.rbxm"));
        assert!(!unit_unpulled(Some(&base), &base), "the file's");
        assert!(unit_unpulled(Some(&base), &edited), "edited in the copy");
        assert!(unit_unpulled(None, &edited), "never pulled");
    }

    fn weld(part1: &str) -> Joint {
        serde_json::from_value(json!({"class": "Weld", "name": "W", "parent": "g1", "part0": "gid:g1", "part1": part1, "c0": null, "c1": null})).unwrap()
    }

    /// The cheap read: the baseline, a trusted stamp or the file's fingerprint is fine; a
    /// reference or joint the sidecars lack is unpulled whatever the bytes; anything else is read
    /// again settled. A stamp counts only from a plugin that stamps after the write, and never
    /// for an unmarked root.
    #[test]
    fn the_check_read_trusts_baseline_stamp_or_file_and_sees_outside_references() {
        let r = |extra: Value| {
            let mut v = json!({"unit": "u", "found": true, "fp": "live", "side": "s1", "refs": [], "joints": []});
            for (k, x) in extra.as_object().unwrap() {
                v[k] = x.clone();
            }
            v
        };
        let none: (&[OutRef], &[Joint]) = (&[], &[]);
        assert_eq!(unit_look(&r(json!({"base": "live", "baseSide": "s1"})), Some("f"), none, true), Ok(Look::Fine), "its baseline");
        assert_eq!(unit_look(&r(json!({"stamp": "live"})), Some("f"), none, true), Ok(Look::Fine), "stamped after the write");
        assert_eq!(unit_look(&r(json!({"stamp": "live"})), Some("f"), none, false), Ok(Look::Settle), "a stamp set before the write proves nothing");
        assert_eq!(unit_look(&r(json!({"stamp": "live", "stampTrusted": false})), Some("f"), none, true), Ok(Look::Settle), "stamped when an older CLI's pull read it: no proof the files were written");
        assert_eq!(unit_look(&r(json!({"stamp": "live", "unmarked": true})), Some("f"), none, true), Ok(Look::Settle), "an unmarked root's stamp isn't its");
        assert_eq!(unit_look(&r(json!({})), Some("live"), none, true), Ok(Look::Fine), "the file's bytes");
        assert_eq!(unit_look(&r(json!({"base": "old", "baseSide": "s1"})), Some("f"), none, true), Ok(Look::Settle), "edited since the baseline");
        // an outside weld added in the copy: the bytes can't show it
        let added = r(json!({"base": "live", "baseSide": "s0", "joints": [weld("Workspace.Floor")]}));
        assert_eq!(unit_look(&added, Some("f"), none, true), Ok(Look::Unpulled), "a joint the sidecar lacks");
        let file_joints = [weld("Workspace.Floor")];
        assert_eq!(unit_look(&added, Some("f"), (&[], &file_joints), true), Ok(Look::Fine), "pulled with it");
        let repointed = r(json!({"base": "live", "baseSide": "s0", "refs": [{"instance": "g1", "property": "Value", "target": "Workspace.B"}]}));
        let file_refs = [OutRef { instance: "g1".into(), property: "Value".into(), target: "Workspace.A".into() }];
        assert_eq!(unit_look(&repointed, Some("f"), (&file_refs, &[]), true), Ok(Look::Unpulled), "a reference pointed elsewhere");
        assert_eq!(unit_look(&r(json!({"base": "live", "baseSide": "s0"})), Some("f"), (&file_refs, &file_joints), true), Ok(Look::Fine), "one cleared in the copy isn't counted");
        assert_eq!(unit_look(&json!({"unit": "u", "found": false}), None, none, true), Ok(Look::Fine), "nothing there");
        assert_eq!(unit_look(&json!({"unit": "u", "found": false, "why": "marked twice"}), None, none, true), Ok(Look::Unpulled), "two roots");
        assert!(unit_look(&json!({"unit": "u", "error": "boom"}), None, none, true).is_err());
    }

    /// A box is fine when it reads as its file, its baseline or a trusted stamp; the slot table
    /// when each slot agrees with the file, the baseline or a trusted stamp.
    #[test]
    fn terrain_is_fine_by_file_baseline_or_trusted_stamp() {
        let dir = std::env::temp_dir().join(format!("gate-unpulled-terrain-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let world = World { project: dir.join("default.project.json"), dir: dir.join("world") };
        let files = Files::of(&world.dir);
        std::fs::create_dir_all(&files.dir).unwrap();
        let b = BoxId { x: 0, y: 0, z: 0 };
        std::fs::write(files.vox_file(b), b"file-vox").unwrap();
        std::fs::write(files.slots_file(), serde_json::to_string(&json!([{"slot": 2, "material": "Grass", "variant": "", "color": [0.5, 0.5, 0.5]}])).unwrap()).unwrap();
        let plan = Plan { world, units: vec![], boxes: vec![b], files };
        let file_fp = fp(b"file-vox");
        let grass = json!([{"slot": 2, "material": "Grass", "variant": "", "color": [0.5, 0.5, 0.5]}]);
        let rock = json!([{"slot": 2, "material": "Rock", "variant": "", "color": [0.5, 0.5, 0.5]}]);
        let read = |live: &str, base: Option<&str>, stamp: Option<&str>, slots: &Value, slots_base: Option<&Value>| {
            vec![json!({"unit": "0_0_0", "fp": live, "base": base, "stamp": stamp}), json!({"unit": SLOTS, "slots": slots, "base": slots_base, "stamp": stamp.map(|_| slots.to_string())})]
        };
        let none: Vec<String> = vec![];
        assert_eq!(plan.terrain_unpulled(&read(&file_fp, None, None, &grass, None), false).unwrap(), none, "the files'");
        assert_eq!(plan.terrain_unpulled(&read("live", Some("live"), None, &rock, Some(&rock)), false).unwrap(), none, "as the copy opened");
        assert_eq!(plan.terrain_unpulled(&read("live", Some("old"), Some("live"), &rock, None), true).unwrap(), none, "stamped after the write");
        assert_eq!(plan.terrain_unpulled(&read("live", Some("old"), Some("live"), &rock, None), false).unwrap(), ["terrain:0_0_0", "terrain:slots"], "a stamp set before the write proves nothing");
        assert_eq!(plan.terrain_unpulled(&read("live", None, None, &rock, Some(&grass)), true).unwrap(), ["terrain:0_0_0", "terrain:slots"], "edited since it opened");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn slot(n: u8, m: &str) -> Slot {
        Slot { slot: n, material: m.into(), variant: String::new(), color: [0.5, 0.5, 0.5] }
    }

    /// A slot that agrees with the file, the copy's stamp or its baseline isn't unpulled; one only
    /// the copy has, set since the baseline, is.
    #[test]
    fn slots_are_unpulled_only_when_file_stamp_and_baseline_all_differ() {
        let file = vec![slot(2, "Grass")];
        assert!(!slots_unpulled(Some(&file), &[slot(2, "Grass")], None, None), "agrees with the file");
        assert!(slots_unpulled(Some(&file), &[slot(2, "Rock")], Some(&[slot(2, "Grass")]), None), "edited since the pull");
        assert!(!slots_unpulled(Some(&file), &[slot(2, "Rock")], Some(&[slot(2, "Rock")]), None), "the file moved on, the copy didn't");
        assert!(!slots_unpulled(Some(&file), &[slot(2, "Rock")], None, Some(&[slot(2, "Rock")])), "as the copy opened");
        assert!(slots_unpulled(Some(&file), &[slot(2, "Grass"), slot(3, "Sand")], None, Some(&[slot(2, "Grass")])), "a slot set in the copy since it opened");
        assert!(!slots_unpulled(Some(&file), &[slot(2, "Grass"), slot(3, "Sand")], None, Some(&[slot(2, "Grass"), slot(3, "Sand")])), "the copy's own since it opened");
        assert!(slots_unpulled(None, &[slot(2, "Rock")], None, None), "no file and nothing else says the copy holds it");
    }
}

//! Reclaim's world check (design shared-studios.md, "After review"): before serve stops an idle
//! copy for someone waiting, it asks the copy's plugin to read the worktree's declared units and
//! terrain (plain copy `read` jobs: they write nothing, mark nothing, stamp nothing) and keeps
//! the copy running when any of them holds edits that aren't on disk yet.
//!
//! A unit is **fine** (stopping the copy loses nothing of it) when any of these holds:
//! - the copy has no such unit (nothing there to lose);
//! - its live fingerprint is the copy's stamp (`GateWorld.Stamps`): the copy holds what gate last
//!   pulled from it or pushed into it, so it is in the worktree's history;
//! - it reads as the worktree's file (`gate world status`'s `clean`, a reorder of children included);
//! - it reads as what a land stamped in the copy's own landed record (`GateLanded_<repoId>`, as
//!   the world mirror tells a land's write, [`super::mirror::landed_as`]): a copy nobody edited
//!   since it was made from the shared place.
//!
//! Anything else is **unpulled** (`gate world status` says `editedInCopy`, `differs` or
//! `notPulled`). Terrain boxes the same way by their `.vox` fingerprint (file, copy stamp, a land's
//! `BoxStamp.live`); the material slots are unpulled when a slot differs from both the file and
//! the copy's stamp, unless neither the file nor the stamp ever had it (the copy's own, which a
//! push leaves alone). Service values aren't world state a pull takes: the project file holds them
//! and every push delivers them, so there is nothing of them to check.
//!
//! What the check can't see: edits outside declared units and boxes. `reclaimWorldQuietSecs`
//! still guards those (and places without a world folder) by time.

use super::files::{UnitDecl, World};
use super::terrain::{fp, slot_agrees, slot_in, slots_of, BoxId, Files, Slot, BOXES_PER_JOB};
use super::tree::Tree;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;

/// The result id terrain jobs give the slot table.
const SLOTS: &str = super::terrain_cli::SLOTS;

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
    let text = std::fs::read_to_string(project_file).map_err(|e| format!("project file {}: {e}", project_file.display()))?;
    let v: Value = serde_json::from_str(&text).map_err(|e| format!("{} isn't JSON: {e}", project_file.display()))?;
    if v.pointer("/gate/world").is_none_or(Value::is_null) {
        return Ok(None);
    }
    let world = World::find(project_file)?;
    let units = world.load_units()?;
    let files = Files::of(&world.dir);
    let boxes = files.load_decl()?.boxes();
    Ok(Some(Plan { world, units, boxes, files }))
}

impl Plan {
    pub fn is_empty(&self) -> bool {
        self.units.is_empty() && self.boxes.is_empty()
    }

    /// The units' read job (`spec` of a copy world job), or None with no units.
    pub fn units_spec(&self) -> Option<Value> {
        let units: Vec<Value> = self.units.iter().map(|u| json!({"id": u.id, "path": u.path})).collect();
        (!units.is_empty()).then(|| json!({"kind": "read", "units": units}))
    }

    /// The terrain read jobs, [`BOXES_PER_JOB`] boxes each (the first reads the slots too);
    /// each box says the file's fingerprint (`have`), so only a box that differs is uploaded.
    pub fn terrain_specs(&self) -> Result<Vec<Value>, String> {
        let mut out = vec![];
        for (k, chunk) in self.boxes.chunks(BOXES_PER_JOB).enumerate() {
            let mut boxes = vec![];
            for b in chunk {
                let mut s = b.spec();
                if let Some(v) = self.files.read_vox(*b)? {
                    s["have"] = json!(fp(&v));
                }
                boxes.push(s);
            }
            out.push(json!({"kind": "read", "units": [], "terrain": {"boxes": boxes, "slots": k == 0}}));
        }
        Ok(out)
    }

    /// The units the read (`results`, uploaded `blobs` by unit id) finds unpulled. `attrs`: the
    /// copy's record attributes as its plugin reported them with the answer. Err: a unit the
    /// plugin couldn't read (the check can't tell).
    pub fn units_unpulled(&self, results: &[Value], blobs: &BTreeMap<String, Vec<u8>>, attrs: &BTreeMap<String, String>) -> Result<Vec<String>, String> {
        let (landed, _) = super::mirror::units_of(attrs);
        let mut out = vec![];
        for u in &self.units {
            let r = super::cli::result_for(results, &u.id).ok_or_else(|| format!("the plugin didn't report unit {}", u.id))?;
            if let Some(e) = r["error"].as_str() {
                return Err(format!("unit {}: {e}", u.id));
            }
            if r["found"] != true {
                // nothing at its path: nothing to lose. Something there the plugin wouldn't take
                // as the unit (unmarked, or marked twice: a root rebuilt by hand) may hold edits
                if r["why"].as_str().is_some_and(|w| !w.is_empty()) {
                    out.push(u.id.clone());
                }
                continue;
            }
            let (live_fp, stamp) = (r["fp"].as_str(), r["stamp"].as_str());
            if live_fp.is_some() && live_fp == stamp {
                continue;
            }
            let bytes = blobs.get(&u.id).ok_or_else(|| format!("the plugin uploaded no bytes for unit {}", u.id))?;
            let live = Tree::read(bytes).map_err(|e| format!("the copy's serialization of {} didn't read: {e}", u.id))?;
            let file = match std::fs::read(self.world.unit_file(&u.id)) {
                Ok(b) => Some(Tree::read(&b).map_err(|e| format!("{}: {e}", self.world.unit_file(&u.id).display()))?),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => return Err(format!("read {}: {e}", self.world.unit_file(&u.id).display())),
            };
            if !unit_unpulled(file.as_ref(), &live, landed.iter().find(|l| l.id == u.id)) {
                continue;
            }
            out.push(u.id.clone());
        }
        Ok(out)
    }

    /// The boxes (`terrain:<box>`) and slots (`terrain:slots`) the terrain reads' `results`
    /// (every chunk's, together) find unpulled. Err: the check can't tell.
    pub fn terrain_unpulled(&self, results: &[Value], attrs: &BTreeMap<String, String>) -> Result<Vec<String>, String> {
        if self.boxes.is_empty() {
            return Ok(vec![]);
        }
        let landed: Vec<super::terrain_land::Stamps> = attrs
            .iter()
            .filter(|(k, _)| k.starts_with(crate::record::LANDED_PREFIX))
            .filter_map(|(_, t)| serde_json::from_str::<Value>(t).ok())
            .map(|v| super::terrain_land::stamps_of(Some(&v)))
            .collect();
        let mut out = vec![];
        for b in &self.boxes {
            let r = super::cli::result_for(results, &b.name()).ok_or_else(|| format!("the plugin didn't report terrain box {}", b.name()))?;
            if let Some(e) = r["error"].as_str() {
                return Err(format!("terrain box {}: {e}", b.name()));
            }
            let live = r["fp"].as_str().ok_or_else(|| format!("the plugin gave terrain box {} no fingerprint", b.name()))?;
            let file = self.files.read_vox(*b)?.map(|v| fp(&v));
            let by_land = landed.iter().any(|s| s.boxes.get(b).is_some_and(|s| s.as_ref().is_ok_and(|s| s.live == live)));
            if file.as_deref() == Some(live) || r["stamp"].as_str() == Some(live) || by_land {
                continue;
            }
            out.push(format!("terrain:{}", b.name()));
        }
        let r = super::cli::result_for(results, SLOTS).ok_or("the plugin didn't report the material slots")?;
        if let Some(e) = r["error"].as_str() {
            return Err(format!("material slots: {e}"));
        }
        let live = slots_of(&r["slots"]).map_err(|e| format!("the copy's material slots: {e}"))?;
        let stamp = r["stamp"].as_str().and_then(|t| serde_json::from_str::<Value>(t).ok()).and_then(|v| slots_of(&v).ok());
        if slots_unpulled(self.files.load_slots()?.as_deref(), &live, stamp.as_deref()) {
            out.push("terrain:slots".into());
        }
        Ok(out)
    }
}

/// Whether the copy's `live` unit holds what neither the worktree's `file`, nor a land the copy's
/// record stamps (`landed`), has (the copy's own stamp was looked at first).
pub fn unit_unpulled(file: Option<&Tree>, live: &Tree, landed: Option<&super::mirror::MirrorUnit>) -> bool {
    if let Some(f) = file {
        if f.hash == live.hash || f.same_content(live) || super::cli::order_only(f, live).is_some() {
            return false;
        }
    }
    !landed.is_some_and(|u| !super::mirror::landed_as(u, live).is_empty())
}

/// Whether a material slot in the copy (`live`) differs from both the file and the copy's stamp,
/// and isn't the copy's own (in neither).
pub fn slots_unpulled(file: Option<&[Slot]>, live: &[Slot], stamp: Option<&[Slot]>) -> bool {
    let file = file.unwrap_or_default();
    (2..=63u8).any(|n| {
        let (f, l, s) = (slot_in(file, n), slot_in(live, n), stamp.and_then(|s| slot_in(s, n)));
        !slot_agrees(f, l) && !(stamp.is_some() && slot_agrees(s, l)) && !(f.is_none() && s.is_none())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> Tree {
        Tree::read(&std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/world").join(name)).unwrap()).unwrap()
    }

    /// A unit is unpulled when the copy holds neither the file nor what a land stamped; the same
    /// bytes as the file, or a land's write nobody touched since, are not.
    #[test]
    fn a_unit_is_unpulled_only_when_neither_the_file_nor_a_land_has_it() {
        let (base, edited) = (fixture("s2_base.rbxm"), fixture("s2_oursA.rbxm"));
        assert!(!unit_unpulled(Some(&base), &base, None), "the file's");
        assert!(unit_unpulled(Some(&base), &edited, None), "edited in the copy");
        assert!(unit_unpulled(None, &edited, None), "never pulled");
        let stamp = |fp: String| super::super::mirror::LandStamp { repo: "r".into(), fp, settled: None, live: vec![], sha: "s".into() };
        let landed = super::super::mirror::MirrorUnit { id: "u".into(), path: "Workspace.U".into(), stamps: vec![stamp(edited.fingerprint())] };
        assert!(!unit_unpulled(Some(&base), &edited, Some(&landed)), "what a land wrote, untouched since");
        let other = super::super::mirror::MirrorUnit { stamps: vec![stamp(base.fingerprint())], ..landed };
        assert!(unit_unpulled(None, &edited, Some(&other)), "a land wrote something else");
    }

    fn slot(n: u8, m: &str) -> Slot {
        Slot { slot: n, material: m.into(), variant: String::new(), color: [0.5, 0.5, 0.5] }
    }

    /// A slot edited in the copy since the last pull is unpulled; one that only the file changed
    /// (the copy holds its stamp), the copy's own, or one that agrees with the file isn't.
    #[test]
    fn slots_are_unpulled_only_when_the_copy_holds_what_neither_file_nor_stamp_has() {
        let file = vec![slot(2, "Grass")];
        assert!(!slots_unpulled(Some(&file), &[slot(2, "Grass")], None), "agrees with the file");
        assert!(slots_unpulled(Some(&file), &[slot(2, "Rock")], Some(&[slot(2, "Grass")])), "edited since the pull");
        assert!(!slots_unpulled(Some(&file), &[slot(2, "Rock")], Some(&[slot(2, "Rock")])), "the file moved on, the copy didn't");
        assert!(!slots_unpulled(Some(&file), &[slot(2, "Grass"), slot(3, "Sand")], None), "the copy's own slot");
        assert!(slots_unpulled(Some(&file), &[slot(2, "Rock")], None), "differs, and nothing says the copy holds a pull");
        assert!(!slots_unpulled(None, &[slot(2, "Rock")], None), "no file: every slot is the copy's own");
    }
}

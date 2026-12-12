//! `gate world adopt terrain:<range> --shared` (design `world.md` section 6, W7-adopt): terrain
//! the shared place already holds goes into git as its boxes' base. Under the land lease the
//! live boxes are captured (both files, a job per [`BOXES_PER_JOB`]) and written into the
//! worktree ([`capture`]); the caller commits them and stamps them in the landed record
//! ([`stamps`]), so the next `gate land` starts from what is there. Nothing is written into the
//! place but that record. A box a land stamped can be adopted again once someone painted it live:
//! that is how live paint gets into git.

use super::cli::{fetch_blob, result_for};
use super::files::World;
use super::terrain::{box_changes, fp, merge_slots, slot_agrees, slot_changes, slot_in, slot_words, slots_of, slots_text, write_if_changed, BoxId, Files, Range, Slot, Vox, BOXES_PER_JOB, PREFIX};
use super::terrain_cli::SLOTS;
use super::terrain_land::{blobs, job, slots_base, tip_at, BoxStamp, Changes, SlotsStamp, Stamps};
use crate::land::{git, Repo};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

/// Where an adopt runs.
pub struct Ctx<'a> {
    pub port: u16,
    pub place: u64,
    pub repo: &'a Repo,
    pub world: &'a World,
    /// The commit the worktree is on.
    pub head: &'a str,
    /// The land lease held, `{name, landId}`.
    pub lease: Value,
    /// Keeps the lease ours; called before every job.
    pub renew: &'a dyn Fn() -> Result<(), String>,
}

/// What an adopt captured and wrote into the worktree.
pub struct Captured {
    /// `{boxes: [{id, state, ...}], slots}`.
    pub v: Value,
    /// Boxes to stamp, with the fingerprint of what the place holds. Empty: nothing to adopt,
    /// and nothing was written.
    pub boxes: BTreeMap<BoxId, String>,
    /// Slots whose value in `slots.json` hasn't landed yet, with the base they keep. None: the
    /// table's stamp stays as it is.
    slots: Option<BTreeMap<u8, Option<Slot>>>,
    pub warnings: Vec<String>,
}

/// `(exit code, why)`
type Fail = (i32, String);

fn io(e: String) -> Fail {
    (1, e)
}

/// The boxes `sel` names (None: every declared one), and the range to declare first when none of
/// them is declared yet.
fn select(files: &Files, sel: Option<Range>) -> Result<(Vec<BoxId>, Option<Range>), Fail> {
    let declared = files.load_decl().map_err(io)?.boxes();
    let Some(r) = sel else {
        if declared.is_empty() {
            return Err((1, format!("no terrain is declared here ({}): name the boxes, gate world adopt terrain:<range> --shared", files.decl_file().display())));
        }
        return Ok((declared, None));
    };
    let boxes = r.boxes();
    let known = boxes.iter().filter(|b| declared.contains(b)).count();
    if known == 0 {
        return Ok((boxes, Some(r)));
    }
    if known == boxes.len() {
        return Ok((boxes, None));
    }
    Err((2, format!("terrain:{} holds both declared and undeclared boxes: adopt the declared ones and the new ones as two ranges (the declared ranges are in {})", r.text(), files.decl_file().display())))
}

/// Captures the boxes of `sel` from the shared place and writes them, the slots they use and the
/// declaration into the worktree, whose world folder must be clean (the adopt commit holds it).
pub fn capture(c: &Ctx, sel: Option<Range>, landed: &Stamps) -> Result<Captured, Fail> {
    let dirty = git(&c.world.dir, &["status", "--porcelain", "--", "."]).map_err(io)?;
    if !dirty.trim().is_empty() {
        return Err((1, format!("{} has uncommitted changes, and the adopt commit would take them along: commit them first, then adopt\n{}", c.world.dir.display(), dirty.trim_end())));
    }
    let files = Files::of(&c.world.dir);
    let (boxes, declare) = select(&files, sel)?;
    let mut decl = files.load_decl().map_err(io)?;
    if let Some(r) = declare {
        decl.add(r).map_err(|e| (2, e))?;
    }
    let contains = |sha: &str| c.repo.has_commit(sha) && c.repo.descends(sha, c.head).unwrap_or(false);
    let behind = |what: &str, sha: &str| (2, format!("{what} last landed or adopted from {}, which this branch doesn't contain: merge main (or that commit) into it, then adopt", short(sha)));
    for b in &boxes {
        if let Some(Ok(s)) = landed.boxes.get(b) {
            if !contains(&s.sha) {
                return Err(behind(&format!("terrain box {} was", b.name()), &s.sha));
            }
        }
    }

    // what each box holds: those a land left there untouched need no adopting
    let air = fp(&Vox::air().encode());
    if let Some(e) = &landed.unreadable {
        return Err((2, format!("{e}, so nothing was adopted")));
    }
    // a merged land (W8) stamps main's file with live paint kept beside it: such a box holds
    // what the land left there and still something git doesn't have, so it is adopted
    let stamped: Vec<&str> = boxes.iter().filter_map(|b| landed.boxes.get(b)?.as_ref().ok()).map(|s| s.vox.as_str()).collect();
    let git_fp: BTreeMap<String, String> = blobs(c.repo, &stamped).map_err(|e| (1, e))?.into_iter().map(|(k, v)| (k, fp(&v))).collect();
    let in_git = |s: &BoxStamp| git_fp.get(&s.vox) == Some(&s.live);
    let mut report: BTreeMap<BoxId, Value> = BTreeMap::new();
    let mut take = vec![];
    for chunk in boxes.chunks(BOXES_PER_JOB) {
        (c.renew)().map_err(io)?;
        let specs: Vec<Value> = chunk
            .iter()
            .map(|b| {
                let mut s = b.spec();
                s["have"] = json!(true); // the fingerprint alone: nothing is uploaded
                s
            })
            .collect();
        let (_, rs) = job(c.port, c.place, "read", json!({"boxes": specs}), Value::Null, chunk, false).map_err(|e| (1, e.parts().0))?;
        for b in chunk {
            let r = result_for(&rs, &b.name()).cloned().unwrap_or(Value::Null);
            if let Some(e) = r["error"].as_str() {
                return Err((1, format!("reading terrain box {} in the shared place: {e}", b.name())));
            }
            let live = r["fp"].as_str().unwrap_or("");
            let file = files.read_vox(*b).map_err(io)?;
            if matches!(landed.boxes.get(b), Some(Ok(s)) if s.live == live && in_git(s)) {
                report.insert(*b, json!({"id": b.name(), "state": "unchanged", "error": "the place holds what the last land or adopt left there: nothing to adopt"}));
            } else if live == air && file.is_some() && !landed.boxes.contains_key(b) {
                report.insert(*b, json!({"id": b.name(), "state": "empty", "error": "the place holds no terrain there, and this branch has a file for it: gate land puts it there"}));
            } else {
                take.push(*b);
            }
        }
    }
    if take.is_empty() {
        return Ok(Captured { v: json!({"boxes": report.into_values().collect::<Vec<_>>(), "slots": {}}), boxes: BTreeMap::new(), slots: None, warnings: vec![] });
    }

    // the capture: both files of every box, and the slot table with the last of them
    struct Got {
        vox: Vec<u8>,
        rbxm: Vec<u8>,
        uses: Vec<u8>,
        cells: Vox,
    }
    let mut got: BTreeMap<BoxId, Got> = BTreeMap::new();
    let mut live_slots: Vec<Slot> = vec![];
    for chunk in take.chunks(BOXES_PER_JOB) {
        (c.renew)().map_err(io)?;
        let terrain = json!({"boxes": chunk.iter().map(BoxId::spec).collect::<Vec<_>>(), "slots": true, "lease": c.lease});
        let (id, rs) = job(c.port, c.place, "adopt", terrain, Value::Null, chunk, true).map_err(|e| (1, e.parts().0))?;
        let r = result_for(&rs, SLOTS).cloned().unwrap_or(Value::Null);
        if let Some(e) = r["error"].as_str() {
            return Err((1, format!("reading the shared place's material slots: {e}")));
        }
        live_slots = slots_of(&r["slots"]).map_err(|e| (1, format!("the shared place's material slots: {e}")))?;
        for b in chunk {
            let name = b.name();
            let r = result_for(&rs, &name).cloned().unwrap_or(Value::Null);
            if let Some(e) = r["error"].as_str() {
                return Err((1, format!("capturing terrain box {name} in the shared place: {e}")));
            }
            let vox = fetch_blob(c.port, id, &format!("{name}.vox")).map_err(io)?;
            let rbxm = fetch_blob(c.port, id, &format!("{name}.rbxm")).map_err(io)?;
            let cells = Vox::decode(&vox).map_err(|e| (1, format!("what the shared place sent for terrain box {name}: {e}")))?;
            got.insert(*b, Got { uses: cells.slots_used(), vox, rbxm, cells });
        }
    }

    // the slots these boxes use come along, as the place has them
    let mut warnings = vec![];
    let file_slots = files.load_slots().map_err(io)?.unwrap_or_default();
    let (base, sha) = match slots_base(c.repo, landed) {
        Ok(Some((b, sha))) => (Some(b), Some(sha)),
        Ok(None) => (None, None),
        Err(e) => return Err((2, format!("{e}. Settle that with a land first, then adopt"))),
    };
    if let Some(sha) = sha.as_ref().filter(|s| !contains(s)) {
        return Err(behind("the material slots were", sha));
    }
    let uses: BTreeSet<u8> = got.values().flat_map(|g| g.uses.iter().copied()).collect();
    let merged = merge_slots(&file_slots, base.as_deref(), &live_slots);
    let others: Vec<BoxId> = decl.boxes().into_iter().filter(|b| !got.contains_key(b)).collect();
    let used_elsewhere = files.slots_used(&others);
    let mut table = file_slots.clone();
    let mut clashes = vec![];
    for n in &uses {
        let (f, l) = (slot_in(&file_slots, *n), slot_in(&live_slots, *n));
        if slot_agrees(f, l) {
            continue;
        }
        let Some(live) = l else {
            warnings.push(format!("terrain: the adopted boxes use material slot {n}, which is empty in the shared place: gate land refuses boxes that use a slot slots.json doesn't define. Set the slot (in a copy, then gate world pull terrain), or repaint those voxels"));
            continue;
        };
        let ahead = base.is_some() && merged.kept.contains(n); // main changed it, the place not yet
        let unsure = base.is_none() || merged.conflicts.contains(n);
        if ahead {
            warnings.push(format!("terrain: material slot {n} is {} in slots.json and not landed yet (the place has {}): the adopted boxes take slots.json's look at the next land", slot_words(f), live.words()));
            continue;
        }
        if let (true, Some(_), Some(b)) = (unsure, f, used_elsewhere.get(n)) {
            clashes.push(format!("slot {n} is {} in slots.json (box {} uses it) and {} in the shared place", slot_words(f), b.name(), live.words()));
            continue;
        }
        table.retain(|s| s.slot != *n);
        table.push(live.clone());
    }
    if !clashes.is_empty() {
        return Err((2, format!(
            "not adopted, nothing written: the boxes use material slots that mean something else in git: {}. Ask who changed them; make slots.json and the place agree (gate land --replace terrain:slots puts main's table there, with the person's yes), then adopt",
            clashes.join("; ")
        )));
    }
    table.sort_by_key(|s| s.slot);

    // the files
    for (b, g) in &got {
        let was = files.read_vox(*b).map_err(io)?;
        let stamped = landed.boxes.get(b).and_then(|s| s.as_ref().ok());
        let old = was.as_deref().and_then(|v| Vox::decode(v).ok());
        if let (Some(s), Some(w)) = (stamped, &was) {
            if git_fp.get(&s.vox).map_or(fp(w) != s.live, |g| fp(w) != *g) {
                warnings.push(format!("terrain box {}: this branch changed it after it last landed, and the adopt put the place's box over that change (it is in git: redo it on top, in a copy)", b.name()));
            }
        } else if was.as_deref().is_some_and(|w| w != g.vox) {
            warnings.push(format!("terrain box {}: the place's box replaced this branch's, which never landed (it is in git: redo it on top, in a copy)", b.name()));
        }
        let s = g.cells.stats();
        report.insert(*b, json!({"id": b.name(), "state": "adopted", "solid": s.solid, "water": s.water, "changes": box_changes(*b, old.as_ref(), &g.cells, &table)}));
    }
    let write = || -> Result<Vec<String>, String> {
        for (b, g) in &got {
            write_if_changed(&files.vox_file(*b), &g.vox)?;
            write_if_changed(&files.rbxm_file(*b), &g.rbxm)?;
        }
        write_if_changed(&files.slots_file(), slots_text(&table).as_bytes())?;
        files.save_decl(&decl)?;
        c.world.ensure_git()
    };
    warnings.extend(write().map_err(|e| (1, format!("{e}. The adopt stopped while it wrote into {PREFIX}/: take those files back with git (git checkout, git clean on {}), then adopt again", c.world.dir.display())))?.into_iter().map(|w| format!("git: {w}")));

    // what slots.json holds that the place doesn't, a land still has to bring: those keep their
    // base. (Never landed: a slot the place fills otherwise counts as the place's, as in a land.)
    let changed = slot_changes(&file_slots, &table);
    let slots = (base.is_none() || !changed.is_empty()).then(|| {
        (2..=63u8)
            .filter_map(|n| {
                let (t, l) = (slot_in(&table, n), slot_in(&live_slots, n));
                let was = match &base {
                    Some(b) => slot_in(b, n),
                    None if l.is_some() => t,
                    None => None,
                };
                (!slot_agrees(t, l) && !slot_agrees(t, was)).then(|| (n, was.cloned()))
            })
            .collect()
    });
    let v = json!({
        "boxes": report.into_values().collect::<Vec<_>>(),
        "slots": {"state": if changed.is_empty() { "unchanged" } else { "adopted" }, "changes": changed},
    });
    let boxes = got.iter().map(|(b, g)| (*b, fp(&g.vox))).collect();
    Ok(Captured { v, boxes, slots, warnings })
}

/// The stamps of what `capture` wrote, once it is committed as `sha`: the blobs are read back
/// from the commit, so the base a stamp names is in git at its sha.
pub fn stamps(c: &Ctx, got: &Captured, sha: &str, project_rel: &str) -> Result<Changes, String> {
    let tip = tip_at(c.repo, sha, project_rel)?.ok_or_else(|| format!("commit {} declares no terrain", short(sha)))?;
    let mut out = Changes::default();
    let all: Vec<(&BoxId, &String)> = got.boxes.iter().collect();
    for chunk in all.chunks(BOXES_PER_JOB) {
        let mut at = vec![];
        for (b, live) in chunk {
            let (Some(vox), Some(rbxm)) = (tip.vox(**b), tip.rbxm(**b)) else {
                return Err(format!("commit {} doesn't hold both files of terrain box {} (is the folder ignored by git?)", short(sha), b.name()));
            };
            at.push((**b, BoxStamp { vox: vox.clone(), rbxm: rbxm.clone(), sha: sha.to_string(), live: (*live).clone() }));
        }
        let held = blobs(c.repo, &at.iter().map(|(_, s)| s.vox.as_str()).collect::<Vec<_>>())?;
        for (b, s) in at {
            if held.get(&s.vox).map(|v| fp(v)).as_deref() != Some(&s.live) {
                return Err(format!("commit {} holds another {}.vox than the one captured (changed by git or by something else meanwhile)", short(sha), b.name()));
            }
            out.boxes.insert(b, Some(s));
            out.box_tries.insert(b, None); // whatever a land left unsettled there is in git now
        }
    }
    if let (Some(held), Some(blob)) = (&got.slots, tip.slots_blob()) {
        out.slots = Some(SlotsStamp { blob: blob.clone(), sha: sha.to_string(), held: held.clone() });
    }
    Ok(out)
}

fn short(s: &str) -> &str {
    s.get(..7).unwrap_or(s)
}

//! The terrain half of `gate world` (design `world.md` section 6, W7 in copies; `world::terrain`
//! for the files). Terrain jobs are world jobs with `units: []` and a `terrain` object, which
//! serve hands only to a copy's plugin with the feature `terrain` (no protocol bump):
//!
//! - `pull`: per box `CopyRegion` serialized (`<box>.rbxm`) and the packed channels
//!   (`<box>.vox`), both uploaded; with `slots: true` the slot table too (result unit `~slots`).
//!   It stamps nothing: once the files are written, an `apply` with `stamp: [{id, corner, fp}]`
//!   and `slotsStamp` sets the copy's stamps (`terrain:<box>` = the `.vox`'s fingerprint,
//!   `terrain:slots` = the table as JSON) where the copy still holds them.
//! - `read`: per box the fingerprint and stamp; the `.vox` is uploaded only when the fingerprint
//!   isn't `have` (the file's).
//! - `apply`: slot ops (`{slot, set, expect}`, each a compare-and-swap against what the read saw;
//!   `set` null resets the slot), which the CLI sends as a job of their own before any box; then
//!   per box: the region from `<box>.rbxm`, a check that the box still has `expectFp`,
//!   `PasteRegion(region, corner, true)`, the read-back uploaded as `<box>.vox` and stamped. A
//!   box that uses a slot that failed is never sent (nor written, should one be in the same job).
//!
//! Nothing here writes into the shared place: terrain lands are a later step (R4).

use super::cli::{copy_for, fetch_blob, result_for, results, run_job, Ctx, Out};
use super::files::World;
use super::terrain::{box_changes, fp, slot_changes, slot_in, slots_of, slots_text, write_if_changed, BoxId, Files, Range, Slot, Vox, BOXES_PER_JOB};
use serde_json::{json, Value};
use std::collections::BTreeMap;

/// The plugin's result id for the slot table.
const SLOTS: &str = "~slots";

fn old_serve(port: u16) -> String {
    format!("the gate serve on 127.0.0.1:{port} is older than this gate and dropped the terrain request: stop it and start gate serve again with this gate (then gate plugin install, and restart the copy's Studio)")
}

/// Runs one terrain job; checks that every box (and the slots, when asked) came back.
fn job(port: u16, body: &Value, boxes: &[BoxId], slots: bool) -> Result<(u64, Vec<Value>), String> {
    let report = run_job(port, body)?;
    let rs = results(&report);
    let missing = boxes.iter().any(|b| result_for(&rs, &b.name()).is_none()) || (slots && result_for(&rs, SLOTS).is_none());
    if missing {
        if rs.is_empty() {
            return Err(old_serve(port));
        }
        return Err("the copy's plugin didn't report every terrain box: run gate plugin install, restart the copy's Studio (gate studio down/up) and run the command again".into());
    }
    Ok((report["job"].as_u64().unwrap_or(0), rs))
}

fn specs(boxes: &[BoxId], extra: impl Fn(BoxId) -> Value) -> Vec<Value> {
    boxes
        .iter()
        .map(|b| {
            let mut s = b.spec();
            if let Value::Object(m) = extra(*b) {
                for (k, v) in m {
                    s[k] = v;
                }
            }
            s
        })
        .collect()
}

/// Exit code of a terrain report (`{boxes, slots}`), as `cli::exit_of` for units.
pub fn exit_of(t: &Value) -> i32 {
    let states: Vec<&str> = t["boxes"].as_array().into_iter().flatten().chain(std::iter::once(&t["slots"])).filter_map(|b| b["state"].as_str()).collect();
    if states.contains(&"failed") {
        1
    } else if states.iter().any(|s| matches!(*s, "missing" | "refused" | "drift" | "notApplied")) {
        2
    } else {
        0
    }
}

/// A terrain report in words.
pub fn text(t: &Value) -> String {
    let mut out = String::new();
    for b in t["boxes"].as_array().into_iter().flatten() {
        out.push_str(&format!("terrain {}: {}", b["id"].as_str().unwrap_or("?"), b["state"].as_str().unwrap_or("?")));
        if let (Some(s), Some(w)) = (b["solid"].as_u64(), b["water"].as_u64()) {
            out.push_str(&format!(" ({s} solid, {w} water voxels)"));
        }
        out.push('\n');
        if let Some(e) = b["error"].as_str() {
            out.push_str(&format!("  {e}\n"));
        }
        for c in b["changes"].as_array().into_iter().flatten().take(20) {
            out.push_str(&format!("  {}\n", c.as_str().unwrap_or("")));
        }
    }
    let s = &t["slots"];
    if let Some(state) = s["state"].as_str() {
        out.push_str(&format!("terrain slots: {state}\n"));
        if let Some(e) = s["error"].as_str() {
            out.push_str(&format!("  {e}\n"));
        }
        for c in s["changes"].as_array().into_iter().flatten().chain(s["plan"].as_array().into_iter().flatten()) {
            out.push_str(&format!("  {}\n", c.as_str().unwrap_or("")));
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------
// pull

/// Pulls `boxes` (and the slot table) from `copy` into `files`. Writes only boxes whose `.vox`
/// changed (and a region `.rbxm` that is missing), and nothing at all when any box failed.
/// Returns `{boxes, slots}` and warnings.
pub fn pull(port: u16, copy: &str, files: &Files, boxes: &[BoxId]) -> Result<(Value, Vec<String>), String> {
    struct Got {
        b: BoxId,
        vox: Vec<u8>,
        rbxm: Vec<u8>,
    }
    let mut got: Vec<Got> = vec![];
    let mut out: Vec<Value> = vec![];
    let mut live_slots: Option<Vec<Slot>> = None;
    let chunks: Vec<&[BoxId]> = if boxes.is_empty() { vec![&[]] } else { boxes.chunks(BOXES_PER_JOB).collect() };
    for (k, chunk) in chunks.into_iter().enumerate() {
        let first = k == 0;
        let body = json!({"copy": copy, "kind": "pull", "units": [], "terrain": {"boxes": specs(chunk, |_| json!({})), "slots": first}});
        let (job_id, rs) = job(port, &body, chunk, first)?;
        for b in chunk {
            let id = b.name();
            let r = result_for(&rs, &id).cloned().unwrap_or(Value::Null);
            if let Some(e) = r["error"].as_str() {
                out.push(json!({"id": id, "state": "failed", "error": e}));
                continue;
            }
            let read = fetch_blob(port, job_id, &format!("{id}.vox")).and_then(|v| Vox::decode(&v).map(|_| v)).and_then(|v| {
                let rbxm = fetch_blob(port, job_id, &format!("{id}.rbxm"))?;
                if !rbxm.starts_with(b"<roblox") {
                    return Err(format!("the copy's region for box {id} isn't an rbxm; pull again"));
                }
                Ok((v, rbxm))
            });
            match read {
                Ok((vox, rbxm)) => got.push(Got { b: *b, vox, rbxm }),
                Err(e) => out.push(json!({"id": id, "state": "failed", "error": format!("box {id} from copy {copy}: {e}")})),
            }
        }
        if first {
            let r = result_for(&rs, super::terrain_cli::SLOTS).cloned().unwrap_or(Value::Null);
            match r["error"].as_str() {
                Some(e) => return Err(format!("reading copy {copy}'s material slots: {e}")),
                None => live_slots = Some(slots_of(&r["slots"]).map_err(|e| format!("the copy's material slots: {e}; run gate plugin install"))?),
            }
        }
    }
    let file_slots = files.load_slots()?;
    let live_slots = live_slots.unwrap_or_default();
    let mut writes: Vec<(std::path::PathBuf, Vec<u8>)> = vec![];
    for g in &got {
        let old = files.read_vox(g.b)?;
        let changed = old.as_deref() != Some(&g.vox[..]);
        let new = Vox::decode(&g.vox)?;
        let old_v = old.as_deref().and_then(|o| Vox::decode(o).ok());
        if changed {
            writes.push((files.vox_file(g.b), g.vox.clone()));
            writes.push((files.rbxm_file(g.b), g.rbxm.clone()));
        } else if files.read_rbxm(g.b)?.is_none() {
            writes.push((files.rbxm_file(g.b), g.rbxm.clone()));
        }
        let s = new.stats();
        out.push(json!({
            "id": g.b.name(), "state": if changed { "pulled" } else { "unchanged" }, "fp": fp(&g.vox), "solid": s.solid, "water": s.water,
            "changes": box_changes(g.b, old_v.as_ref(), &new, &live_slots),
        }));
    }
    let slot_words = match &file_slots {
        Some(f) => slot_changes(f, &live_slots),
        None => vec![format!("new: {} slot(s)", live_slots.len())],
    };
    let slots_changed = file_slots.is_none() || !slot_words.is_empty();
    let mut slots = json!({"state": if slots_changed { "pulled" } else { "unchanged" }, "count": live_slots.len(), "changes": slot_words});
    if out.iter().any(|b| b["state"] == "failed") {
        for b in out.iter_mut().filter(|b| b["state"] != "failed") {
            b["state"] = json!("notWritten");
            b["error"] = json!("read fine, but another box failed, so the pull wrote nothing; fix that and pull again");
        }
        slots["state"] = json!("notWritten");
        return Ok((json!({"boxes": out, "slots": slots}), vec![]));
    }
    for (f, b) in writes {
        write_if_changed(&f, &b)?;
    }
    if slots_changed {
        write_if_changed(&files.slots_file(), slots_text(&live_slots).as_bytes())?;
    }
    // the files are written: only now does the copy's stamp move, and only where the copy still
    // holds what was pulled (a pull that failed leaves every stamp, so a push still refuses)
    let mut warnings = vec![];
    let entries: Vec<Value> = got.iter().map(|g| json!({"id": g.b.name(), "corner": g.b.corner(), "fp": fp(&g.vox)})).collect();
    let chunks: Vec<&[Value]> = if entries.is_empty() { vec![&[]] } else { entries.chunks(BOXES_PER_JOB).collect() };
    for (k, chunk) in chunks.into_iter().enumerate() {
        let mut t = json!({"boxes": [], "stamp": chunk});
        if k == 0 {
            t["slotsStamp"] = json!(live_slots);
        }
        let rs = match run_job(port, &json!({"copy": copy, "kind": "apply", "units": [], "terrain": t})) {
            Ok(report) => results(&report),
            Err(e) => {
                warnings.push(format!("terrain was pulled, but marking it in copy {copy} failed ({}): the next status may say editedInCopy; pull terrain again", String::from(e)));
                break;
            }
        };
        let not: Vec<String> = chunk.iter().filter_map(|c| c["id"].as_str()).filter(|id| result_for(&rs, id).is_none_or(|r| r["stamped"] != true)).map(String::from).collect();
        if !not.is_empty() {
            warnings.push(format!("terrain box(es) {} changed in copy {copy} during the pull (or couldn't be marked): pull terrain again", not.join(", ")));
        }
        if k == 0 && result_for(&rs, SLOTS).is_none_or(|r| r["stamped"] != true) {
            warnings.push(format!("the material slots changed in copy {copy} during the pull (or couldn't be marked): pull terrain again"));
        }
    }
    Ok((json!({"boxes": out, "slots": slots}), warnings))
}

// ---------------------------------------------------------------------------------------------
// reading the copy

struct LiveBox {
    fp: String,
    stamp: Option<String>,
    /// Uploaded only when `fp` isn't the file's.
    vox: Option<Vec<u8>>,
}

struct LiveSlots {
    slots: Vec<Slot>,
    /// The table as the last pull or push left it in the copy.
    stamp: Option<Vec<Slot>>,
}

fn read(port: u16, copy: &str, files: &Files, boxes: &[BoxId]) -> Result<(BTreeMap<BoxId, LiveBox>, LiveSlots), String> {
    let mut lives = BTreeMap::new();
    let mut slots = None;
    let chunks: Vec<&[BoxId]> = if boxes.is_empty() { vec![&[]] } else { boxes.chunks(BOXES_PER_JOB).collect() };
    for (k, chunk) in chunks.into_iter().enumerate() {
        let first = k == 0;
        let mut have = BTreeMap::new();
        for b in chunk {
            if let Some(v) = files.read_vox(*b)? {
                have.insert(*b, fp(&v));
            }
        }
        let body = json!({"copy": copy, "kind": "read", "units": [], "terrain": {"boxes": specs(chunk, |b| json!({"have": have.get(&b)})), "slots": first}});
        let (job_id, rs) = job(port, &body, chunk, first)?;
        for b in chunk {
            let r = result_for(&rs, &b.name()).cloned().unwrap_or(Value::Null);
            if let Some(e) = r["error"].as_str() {
                return Err(format!("reading terrain box {} in copy {copy}: {e}", b.name()));
            }
            let live_fp = r["fp"].as_str().unwrap_or("").to_string();
            let vox = if r["blob"] == true {
                let v = fetch_blob(port, job_id, &format!("{}.vox", b.name()))?;
                Vox::decode(&v).map_err(|e| format!("the copy's box {}: {e}", b.name()))?;
                Some(v)
            } else {
                None
            };
            lives.insert(*b, LiveBox { fp: live_fp, stamp: r["stamp"].as_str().map(String::from), vox });
        }
        if first {
            let r = result_for(&rs, SLOTS).cloned().unwrap_or(Value::Null);
            if let Some(e) = r["error"].as_str() {
                return Err(format!("reading copy {copy}'s material slots: {e}"));
            }
            let stamp = r["stamp"].as_str().and_then(|t| serde_json::from_str::<Value>(t).ok()).and_then(|v| slots_of(&v).ok());
            slots = Some(LiveSlots { slots: slots_of(&r["slots"]).map_err(|e| format!("the copy's material slots: {e}"))?, stamp });
        }
    }
    Ok((lives, slots.unwrap_or(LiveSlots { slots: vec![], stamp: None })))
}

/// Slot `n` was changed in the copy since the last pull or push (its stamp says otherwise).
fn slot_edited(l: &LiveSlots, n: u8) -> bool {
    match &l.stamp {
        None => false,
        Some(st) => match (slot_in(st, n), slot_in(&l.slots, n)) {
            (Some(a), Some(b)) => !a.same(b),
            (None, None) => false,
            _ => true,
        },
    }
}

fn same_slot(a: Option<&Slot>, b: Option<&Slot>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a.same(b),
        (None, None) => true,
        _ => false,
    }
}

fn slot_value(s: Option<&Slot>) -> Value {
    s.map(|s| json!({"material": s.material, "variant": s.variant, "color": s.color})).unwrap_or(Value::Null)
}

// ---------------------------------------------------------------------------------------------
// status

/// Per box: `clean` (the copy holds the file), `ahead` (the file changed, the copy didn't since
/// the last pull or push), `editedInCopy`, `differs` (no stamp to tell), `notPulled` (no file).
pub fn status(port: u16, copy: Option<&str>, files: &Files, boxes: &[BoxId]) -> Result<Value, String> {
    let file_slots = files.load_slots()?;
    let live = match copy {
        Some(c) => Some(read(port, c, files, boxes)?),
        None => None,
    };
    let names = file_slots.clone().unwrap_or_default();
    let mut out = vec![];
    for b in boxes {
        let file = files.read_vox(*b)?;
        let mut v = json!({"id": b.name()});
        if let Some(f) = &file {
            let s = Vox::decode(f)?.stats();
            v["file"] = json!({"fp": fp(f), "solid": s.solid, "water": s.water});
        }
        let state = match (&file, live.as_ref().and_then(|(l, _)| l.get(b))) {
            (_, None) => "noCopy",
            (None, Some(_)) => "notPulled",
            (Some(f), Some(l)) => {
                v["copy"] = json!({"fp": l.fp});
                if fp(f) == l.fp {
                    "clean"
                } else {
                    if let Some(lv) = &l.vox {
                        v["changes"] = json!(box_changes(*b, Vox::decode(f).ok().as_ref(), &Vox::decode(lv)?, &names));
                    }
                    match &l.stamp {
                        Some(s) if *s == l.fp => "ahead",
                        Some(_) => "editedInCopy",
                        None => "differs",
                    }
                }
            }
        };
        v["state"] = json!(state);
        out.push(v);
    }
    let slots = match (&file_slots, live.as_ref().map(|(_, s)| s)) {
        (_, None) => json!({"state": "noCopy"}),
        (None, Some(_)) => json!({"state": "notPulled"}),
        (Some(f), Some(l)) => {
            let changes = slot_changes(f, &l.slots);
            let edited = (2..=63u8).any(|n| slot_edited(l, n));
            let state = if changes.is_empty() {
                "clean"
            } else if l.stamp.is_none() {
                "differs"
            } else if edited {
                "editedInCopy"
            } else {
                "ahead"
            };
            json!({"state": state, "changes": changes})
        }
    };
    Ok(json!({"boxes": out, "slots": slots}))
}

/// What a terrain status means, in words.
pub fn status_words(s: &str) -> &'static str {
    match s {
        "clean" => "clean: the copy holds the file's voxels",
        "ahead" => "the file changed (merge, checkout) and the copy didn't: gate world push",
        "editedInCopy" => "edited in the copy since the last pull or push: gate world pull",
        "differs" => "the copy and the file differ: pull what you built, or push the file",
        "notPulled" => "no file yet: gate world pull",
        _ => "no copy (gate copy new)",
    }
}

pub fn status_text(t: &Value) -> String {
    let mut out = String::new();
    for b in t["boxes"].as_array().into_iter().flatten() {
        out.push_str(&format!("terrain {}: {}\n", b["id"].as_str().unwrap_or("?"), status_words(b["state"].as_str().unwrap_or(""))));
        for c in b["changes"].as_array().into_iter().flatten().take(20) {
            out.push_str(&format!("  {}\n", c.as_str().unwrap_or("")));
        }
    }
    if let Some(s) = t["slots"]["state"].as_str() {
        out.push_str(&format!("terrain slots: {}\n", status_words(s)));
        for c in t["slots"]["changes"].as_array().into_iter().flatten() {
            out.push_str(&format!("  {}\n", c.as_str().unwrap_or("")));
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------
// push

/// One box a push pastes: what the read saw (`expect_fp`), the slots its `.vox` uses, its files.
struct BoxWork {
    b: BoxId,
    expect_fp: String,
    uses: Vec<u8>,
    rbxm: Vec<u8>,
    vox: Vec<u8>,
}

/// Makes `copy`'s boxes and slot table match the files: slots first (each a compare-and-swap),
/// then each box pasted from its region and read back. A box or slot edited in the copy since
/// the last pull or push is refused unless `force`; so is a box that uses a slot refused so.
pub fn push(port: u16, copy: &str, files: &Files, boxes: &[BoxId], dry_run: bool, force: bool) -> Result<(Value, Vec<String>), String> {
    let mut warnings = vec![];
    let ours_slots = files.load_slots()?;
    let (lives, live_slots) = read(port, copy, files, boxes)?;
    // slots
    let mut slot_ops: Vec<Value> = vec![];
    let mut slot_plan: Vec<String> = vec![];
    let mut refused_slots: Vec<u8> = vec![];
    match &ours_slots {
        None => warnings.push("world/terrain/slots.json is missing, so the copy's material slots aren't checked: gate world pull terrain first".into()),
        Some(ours) => {
            for n in 2..=63u8 {
                let (o, l) = (slot_in(ours, n), slot_in(&live_slots.slots, n));
                if same_slot(o, l) {
                    continue;
                }
                let words = slot_changes(&l.cloned().into_iter().collect::<Vec<_>>(), &o.cloned().into_iter().collect::<Vec<_>>());
                let words = words.first().cloned().unwrap_or_else(|| format!("slot {n}"));
                if slot_edited(&live_slots, n) && !force {
                    refused_slots.push(n);
                    slot_plan.push(format!("refused {words}: the copy changed slot {n} since the last pull or push"));
                    continue;
                }
                slot_plan.push(format!("set {words}"));
                slot_ops.push(json!({"slot": n, "set": slot_value(o), "expect": slot_value(l)}));
            }
        }
    }
    let mut slots = json!({
        "state": if !refused_slots.is_empty() { "refused" } else if slot_ops.is_empty() { "unchanged" } else { "planned" },
        "plan": slot_plan,
    });
    if !refused_slots.is_empty() {
        slots["error"] = json!(format!(
            "the copy changed slot(s) {} since the last pull or push; pushing would undo that. Pull them first (gate world pull terrain), or --force",
            refused_slots.iter().map(u8::to_string).collect::<Vec<_>>().join(", ")
        ));
    }
    let names = ours_slots.clone().unwrap_or_default();
    // boxes
    let mut out: Vec<Value> = vec![];
    let mut work: Vec<BoxWork> = vec![];
    for b in boxes {
        let id = b.name();
        let (Some(vox), Some(rbxm)) = (files.read_vox(*b)?, files.read_rbxm(*b)?) else {
            out.push(json!({"id": id, "state": "missing", "error": format!("box {id} has no .vox and .rbxm in {}: gate world pull terrain:{id} first", files.dir.display())}));
            continue;
        };
        let ours = Vox::decode(&vox).map_err(|e| format!("{}: {e}", files.vox_file(*b).display()))?;
        let l = &lives[b];
        if l.fp == fp(&vox) {
            out.push(json!({"id": id, "state": "unchanged"}));
            continue;
        }
        let live_v = l.vox.as_deref().map(Vox::decode).transpose()?;
        let changes = live_v.as_ref().map(|lv| box_changes(*b, Some(lv), &ours, &names)).unwrap_or_default();
        if l.stamp.as_ref().is_some_and(|s| *s != l.fp) && !force {
            let edits = live_v.as_ref().map(|lv| box_changes(*b, Some(&ours), lv, &names)).unwrap_or_default();
            out.push(json!({"id": id, "state": "refused", "changes": edits, "error": format!(
                "box {id} was edited in copy {copy} since its last pull or push; pushing would replace those edits. Pull them first (gate world pull terrain:{id}), or --force")}));
            continue;
        }
        let uses = ours.slots_used();
        if let Some(n) = uses.iter().find(|n| refused_slots.contains(n)) {
            out.push(json!({"id": id, "state": "refused", "error": format!("box {id} uses slot {n}, which the copy changed since the last pull or push: pull terrain first, or --force")}));
            continue;
        }
        out.push(json!({"id": id, "state": "planned", "changes": changes}));
        work.push(BoxWork { b: *b, expect_fp: l.fp.clone(), uses, rbxm, vox });
    }
    if dry_run || (work.is_empty() && slot_ops.is_empty()) {
        return Ok((json!({"boxes": out, "slots": slots}), warnings));
    }
    // slots first, in their own job, before any box is pasted: a paste writes slot indices
    // whatever the slot holds
    let mut failed_slots: BTreeMap<u8, String> = BTreeMap::new();
    if !slot_ops.is_empty() {
        let body = json!({"copy": copy, "kind": "apply", "units": [], "terrain": {"boxes": [], "slots": slot_ops, "stampSlots": refused_slots.is_empty()}});
        let (_, rs) = job(port, &body, &[], true).map_err(|e| format!("setting the copy's material slots: {e} (no box was written)"))?;
        let r = result_for(&rs, SLOTS).cloned().unwrap_or(Value::Null);
        let results = r["results"].as_array().cloned().unwrap_or_default();
        for (k, op) in slot_ops.iter().enumerate() {
            let x = results.get(k).cloned().unwrap_or(Value::Null);
            if x["ok"] != true {
                let why = r["error"].as_str().or(x["reason"].as_str()).unwrap_or("not set").to_string();
                failed_slots.insert(op["slot"].as_u64().unwrap_or(0) as u8, why);
            }
        }
        if !failed_slots.is_empty() {
            slots["state"] = json!("notApplied");
            slots["error"] = json!(format!("not set: {}", failed_slots.iter().map(|(n, w)| format!("slot {n}: {w}")).collect::<Vec<_>>().join("; ")));
        } else if slots["state"] == "planned" {
            slots["state"] = json!("pushed");
        }
    }
    let mut paste: Vec<BoxWork> = vec![];
    for w in work {
        match w.uses.iter().find_map(|n| failed_slots.get(n).map(|why| (n, why))) {
            Some((n, why)) => {
                let u = out.iter_mut().find(|u| u["id"] == w.b.name().as_str()).unwrap();
                u["state"] = json!("notApplied");
                u["error"] = json!(format!("not written: the box uses slot {n}, which wasn't set ({why})"));
            }
            None => paste.push(w),
        }
    }
    use base64::Engine;
    for group in paste.chunks(BOXES_PER_JOB) {
        let ids: Vec<BoxId> = group.iter().map(|w| w.b).collect();
        let mut blobs = serde_json::Map::new();
        for w in group {
            blobs.insert(format!("{}.rbxm", w.b.name()), json!(base64::engine::general_purpose::STANDARD.encode(&w.rbxm)));
        }
        let spec: Vec<Value> = group
            .iter()
            .map(|w| {
                let mut s = w.b.spec();
                s["expectFp"] = json!(w.expect_fp);
                s["uses"] = json!(w.uses);
                s
            })
            .collect();
        let body = json!({"copy": copy, "kind": "apply", "units": [], "terrain": {"boxes": spec}, "blobs": blobs});
        let (job_id, rs) = match job(port, &body, &ids, false) {
            Ok(x) => x,
            Err(e) => {
                // this group's boxes only: the groups before stay reported
                for b in &ids {
                    let u = out.iter_mut().find(|u| u["id"] == b.name().as_str()).unwrap();
                    u["state"] = json!("failed");
                    u["error"] = json!(format!("whether box {} was written is unknown: {e}. Run gate world status terrain, then push again", b.name()));
                }
                continue;
            }
        };
        for BoxWork { b, vox, .. } in group {
            let id = b.name();
            let r = result_for(&rs, &id).cloned().unwrap_or(Value::Null);
            let u = out.iter_mut().find(|u| u["id"] == id.as_str()).unwrap();
            if let Some(e) = r["error"].as_str() {
                u["state"] = json!(if r["written"] == true { "failed" } else { "notApplied" });
                u["error"] = json!(e);
                continue;
            }
            let after = match fetch_blob(port, job_id, &format!("{id}.vox")) {
                Ok(a) => a,
                Err(e) => {
                    u["state"] = json!("failed");
                    u["error"] = json!(format!("box {id} was written, but its read-back didn't arrive ({e})"));
                    continue;
                }
            };
            let exact = after == *vox;
            u["exact"] = json!(exact);
            u["state"] = json!(if exact { "pushed" } else { "drift" });
            if !exact {
                if let (Ok(a), Ok(o)) = (Vox::decode(&after), Vox::decode(vox)) {
                    u["changes"] = json!(box_changes(*b, Some(&o), &a, &names));
                }
                u["error"] = json!("after the paste the copy's voxels differ from the .vox (shown under changes): the .rbxm and .vox disagree, or the copy changed meanwhile; pull the box, or take both files from one commit");
            }
        }
    }
    Ok((json!({"boxes": out, "slots": slots}), warnings))
}

// ---------------------------------------------------------------------------------------------
// add

/// `gate world add terrain:<range>`: declares the range (refused when it overlaps another) and,
/// when the worktree has a copy, pulls its boxes.
pub fn add(ctx: &Ctx, world: &World, range: &str) -> Out {
    let run = || -> Result<Out, String> {
        let r = Range::parse(range)?;
        let files = Files::of(&world.dir);
        let mut decl = files.load_decl()?;
        let new = match decl.add(r) {
            Ok(n) => n,
            Err(e) => return Ok(Out::err(2, e)),
        };
        let mut warnings = vec![];
        let mut t = json!({"range": r.text(), "boxes": [], "declared": new});
        match copy_for(ctx) {
            Ok(copy) => {
                let (got, w) = pull(ctx.port, &copy, &files, &r.boxes())?;
                warnings.extend(w);
                let code = exit_of(&got);
                if code != 0 {
                    let text = text(&got);
                    return Ok(Out { code, v: json!({"copy": copy, "terrain": got, "warnings": warnings, "exitCode": code}), text });
                }
                t["boxes"] = got["boxes"].clone();
                t["slots"] = got["slots"].clone();
                t["copy"] = json!(copy);
            }
            Err(e) => warnings.push(format!("declared only: {e}")),
        }
        files.save_decl(&decl)?;
        warnings.extend(world.ensure_git()?.into_iter().map(|w| format!("git: {w}")));
        let mut words = format!("declared terrain:{} ({} box(es) of 128 studs){}\n", r.text(), r.count(), if new { "" } else { ", already declared" });
        words.push_str(&text(&t));
        for w in &warnings {
            words.push_str(&format!("WARNING: {w}\n"));
        }
        let copy = t["copy"].clone();
        Ok(Out { code: 0, v: json!({"terrain": t, "copy": copy, "warnings": warnings, "exitCode": 0}), text: words })
    };
    run().unwrap_or_else(|e| Out::err(1, e))
}

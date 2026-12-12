//! Terrain boxes in `gate land` (design `world.md` section 6, W7-land and W8; `world::terrain` for
//! the files, `world::terrain_merge` for the voxel three-way).
//!
//! - **Pending:** a declared box whose `.vox` blob at main's tip isn't the one its stamp names,
//!   decided from git and the record alone ([`pending`]).
//! - **Plan** ([`plan`]), with the units and before the code push: every pending box is read in
//!   the shared place (the `.vox` uploaded only when its fingerprint is none of ours, base's or
//!   air's) and decided. Live holds ours: stamped, nothing written. Live holds the base (the
//!   `.vox` the last land delivered, from git): pasted. No stamp and live is air: pasted. Live
//!   changed since a stamped land: merged per voxel ([`merge_box`], W8; a plugin without
//!   [`MERGE_FEATURE`] refuses it whole instead): main's changes live didn't touch are written as
//!   runs, live's paint main didn't touch is kept, voxels both changed differently refuse the box
//!   with their count and bounds (`--take-ours terrain:<box>` writes main's there). No stamp and
//!   live isn't air refuses (adopt it). A refusal refuses the whole land, code included, unless
//!   `--partial`. `--replace terrain:<range>` pastes over what is there.
//! - **Material slots** ([`SlotPlan`]) are the whole place's, so `slots.json` lands per slot,
//!   three ways (base: the `slots.json` the last land delivered): what only main changed is set,
//!   before any box (one that takes another material or variant after them, like a reset);
//!   what only the place changed stays (a slot repurposed there, another
//!   material or variant, refuses the boxes that use it: their voxels would take its look; a
//!   colour alone doesn't); both, to different values, is a clash. A slot only the place has is
//!   never touched, and one main dropped is emptied last, once every box landed.
//! - **Write** ([`write`]), after code and units, under the land's lease: one job per
//!   [`BOXES_PER_JOB`] boxes; the plugin checks lease, slots and voxels, pastes (or writes a
//!   merge's runs, put back from a `CopyRegion` when a write throws or the read-back isn't the
//!   merge) and reads back in one step per box, waits the settle once and reads every box again
//!   (`contended` when it isn't what was written any more). A merge's stamp is main's `.vox` with
//!   the read-back as `live`, so the next land leaves the kept paint alone.
//! - **Stamps** live in the landed record, `world.terrain.boxes.<x_y_z>` = [`BoxStamp`] and
//!   `world.terrain.slots` = [`SlotsStamp`], patched in place ([`put`]): whatever else
//!   `world.terrain` holds passes through.
//! - **Unsettled:** before the first write the land marks in the record what it is about to write
//!   (`world.terrain.unsettled`, [`Plan::ahead`]) and takes a mark off once that landed. A box or
//!   slot still marked waits for the next land whatever its stamp says, and voxels that are the
//!   marked ones are gate's own write, not a person's.
//! - **An older plugin or serve** refuses only the terrain ([`Plan::unavailable`]): code and
//!   units land, the land exits 2.

use super::cli::{fetch_blob, result_for, results, run_job};
use super::land::{world_dir_at, LandUnit};
use super::terrain::{box_changes, fp, material_name, parse_slots, selector, slot_agrees, slot_in, slot_words, BoxId, Decl, Slot, Vox, BOXES_PER_JOB, PREFIX};
use super::terrain_cli::SLOTS;
use super::terrain_merge as merge;
use crate::land::{git, Repo};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// One box's stamp in the landed record (`world.terrain.boxes.<x_y_z>`).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct BoxStamp {
    /// The git blob of the `.vox` that landed, at `sha`: the next land's base.
    pub vox: String,
    /// The git blob of the `.rbxm` that was pasted.
    pub rbxm: String,
    /// The commit it landed from (both files are there).
    pub sha: String,
    /// The fingerprint ([`fp`]) of the box as the shared Studio read it back.
    pub live: String,
}

/// The slot table's stamp in the landed record (`world.terrain.slots`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SlotsStamp {
    /// The git blob of the `slots.json` that landed, at `sha`: the base of every slot but `held`.
    pub blob: String,
    pub sha: String,
    /// Slots that land didn't settle (refused, or not written): their base is still this value
    /// (null: empty), not the blob's.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub held: BTreeMap<u8, Option<Slot>>,
}

/// A box a land set out to paste and hasn't settled (`world.terrain.unsettled.boxes.<x_y_z>`): the
/// place holds what it held before, these files' voxels, or someone's paint since.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct BoxTry {
    pub vox: String,
    pub rbxm: String,
    pub sha: String,
}

/// A slot a land set out to write and hasn't settled (`world.terrain.unsettled.slots.<n>`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SlotTry {
    /// What it was to hold (null: empty).
    pub value: Option<Slot>,
    pub sha: String,
}

/// The record's terrain stamps. A box whose stamp doesn't read is `Err` (why), never taken for
/// one no land touched.
#[derive(Clone, Debug, Default)]
pub struct Stamps {
    pub boxes: BTreeMap<BoxId, Result<BoxStamp, String>>,
    pub slots: Option<Result<SlotsStamp, String>>,
    /// What an earlier land didn't settle. None: a mark that doesn't read (it still waits).
    pub box_tries: BTreeMap<BoxId, Option<BoxTry>>,
    pub slot_tries: BTreeMap<u8, Option<SlotTry>>,
    /// `world.terrain` or its `boxes` isn't an object: no box's stamp can be told.
    pub unreadable: Option<String>,
}

impl Stamps {
    fn get(&self, b: BoxId) -> Option<Result<&BoxStamp, String>> {
        if let Some(e) = &self.unreadable {
            return Some(Err(e.clone()));
        }
        self.boxes.get(&b).map(|r| r.as_ref().map_err(Clone::clone))
    }

    fn tried(&self, b: BoxId) -> Option<&BoxTry> {
        self.box_tries.get(&b)?.as_ref()
    }

    /// The `.vox` blobs the record names for a box: its stamp's and its mark's.
    fn voxes(&self, b: BoxId) -> impl Iterator<Item = &String> {
        self.boxes.get(&b).and_then(|s| s.as_ref().ok()).map(|s| &s.vox).into_iter().chain(self.tried(b).map(|t| &t.vox))
    }
}

/// The terrain stamps in a landed record.
pub fn stamps_of(record: Option<&Value>) -> Stamps {
    let mut out = Stamps::default();
    let Some(t) = record.and_then(|r| r.pointer("/world/terrain")).filter(|t| !t.is_null()) else { return out };
    let map = |v: &Value| v.is_null() || v.is_object();
    let tries = &t["unsettled"];
    if !t.is_object() || ![&t["boxes"], tries, &tries["boxes"], &tries["slots"]].into_iter().all(map) {
        let why = "the landed record's world.terrain isn't one this gate can read".to_string();
        out.slots = Some(Err(why.clone()));
        out.unreadable = Some(why);
        return out;
    }
    if !t["slots"].is_null() {
        out.slots = Some(serde_json::from_value(t["slots"].clone()).map_err(|e| format!("the slot table's stamp in the landed record doesn't read ({e})")));
    }
    for (k, v) in t["boxes"].as_object().into_iter().flatten() {
        if let Ok(b) = BoxId::parse(k) {
            let s = serde_json::from_value::<BoxStamp>(v.clone()).map_err(|e| format!("its stamp in the landed record doesn't read ({e})"));
            out.boxes.insert(b, s);
        }
    }
    for (k, v) in tries["boxes"].as_object().into_iter().flatten() {
        if let Ok(b) = BoxId::parse(k) {
            out.box_tries.insert(b, serde_json::from_value(v.clone()).ok());
        }
    }
    for (k, v) in tries["slots"].as_object().into_iter().flatten() {
        if let Ok(n) = k.parse::<u8>() {
            out.slot_tries.insert(n, serde_json::from_value(v.clone()).ok());
        }
    }
    out
}

/// What a land (or an adopt) changes in the record's `world.terrain`.
#[derive(Clone, Debug, Default)]
pub struct Changes {
    /// Boxes to stamp, or to forget (None).
    pub boxes: BTreeMap<BoxId, Option<BoxStamp>>,
    /// The slot table's new stamp.
    pub slots: Option<SlotsStamp>,
    /// Marks to put on, or to take off (None).
    pub box_tries: BTreeMap<BoxId, Option<BoxTry>>,
    pub slot_tries: BTreeMap<u8, Option<SlotTry>>,
}

impl Changes {
    pub fn is_empty(&self) -> bool {
        self.boxes.is_empty() && self.slots.is_none() && self.box_tries.is_empty() && self.slot_tries.is_empty()
    }

    /// `later`'s over these.
    pub fn extend(&mut self, later: Changes) {
        self.boxes.extend(later.boxes);
        self.slots = later.slots.or(self.slots.take());
        self.box_tries.extend(later.box_tries);
        self.slot_tries.extend(later.slot_tries);
    }
}

/// Patches `world.terrain` of a record: only what `c` names moves, the rest stays as read.
pub fn put(rec: &mut Value, c: &Changes) {
    if c.is_empty() {
        return;
    }
    fn object(v: &mut Value) -> &mut Value {
        if !v.is_object() {
            *v = json!({});
        }
        v
    }
    let world = object(&mut object(rec)["world"]);
    let terrain = object(&mut world["terrain"]);
    if let Some(s) = &c.slots {
        terrain["slots"] = json!(s);
    }
    fn patch<'a, T: Serialize + 'a>(at: &mut Value, all: impl Iterator<Item = (String, &'a Option<T>)>) {
        let at = object(at);
        for (k, v) in all {
            match v {
                Some(v) => at[k] = json!(v),
                None => {
                    at.as_object_mut().unwrap().remove(&k);
                }
            }
        }
    }
    patch(&mut terrain["boxes"], c.boxes.iter().map(|(b, s)| (b.name(), s)));
    let tries = object(&mut terrain["unsettled"]);
    patch(&mut tries["boxes"], c.box_tries.iter().map(|(b, t)| (b.name(), t)));
    patch(&mut tries["slots"], c.slot_tries.iter().map(|(n, t)| (n.to_string(), t)));
    // nothing left: no empty objects in the record
    const UNSETTLED: &str = "/world/terrain/unsettled";
    for (parent, key) in [(UNSETTLED, "boxes"), (UNSETTLED, "slots"), ("/world/terrain", "unsettled"), ("/world/terrain", "boxes"), ("/world", "terrain"), ("", "world")] {
        if let Some(o) = rec.pointer_mut(parent).and_then(Value::as_object_mut) {
            if o.get(key).and_then(Value::as_object).is_some_and(|v| v.is_empty()) {
                o.remove(key);
            }
        }
    }
}

/// A land's warning when terrain lands or is recorded where a gate from before
/// `land::TERRAIN_GATE` may still land (it would drop the stamps). `lands`: this land is about
/// to stamp terrain, whatever the record holds now.
pub fn gate_warning(place: u64, record: Option<&Value>, lands: bool, min: Option<&str>) -> Option<String> {
    let holds = record.and_then(|r| r.pointer("/world/terrain")).is_some_and(|t| !t.is_null());
    if holds || !lands {
        return super::land::terrain_gate_warning(place, record, min);
    }
    super::land::terrain_gate_warning(place, Some(&json!({"world": {"terrain": {}}})), min)
}

/// The terrain main declares at its tip, read from git.
#[derive(Clone, Debug)]
pub struct Tip {
    /// `world/terrain`, relative to the repo's top.
    pub dir: String,
    pub sha: String,
    /// Every declared box, sorted.
    pub boxes: Vec<BoxId>,
    /// File name in `dir` -> git blob.
    files: HashMap<String, String>,
    /// `slots.json`; None when main has none.
    pub slots: Option<Vec<Slot>>,
}

impl Tip {
    pub fn vox(&self, b: BoxId) -> Option<&String> {
        self.files.get(&format!("{}.vox", b.name()))
    }

    pub fn rbxm(&self, b: BoxId) -> Option<&String> {
        self.files.get(&format!("{}.rbxm", b.name()))
    }

    pub(super) fn slots_blob(&self) -> Option<&String> {
        self.files.get("slots.json")
    }
}

/// Main's terrain at `tip`; None when the project has no world folder or it declares no terrain.
pub fn tip_at(repo: &Repo, tip: &str, project_rel: &str) -> Result<Option<Tip>, String> {
    let Some(world) = world_dir_at(repo, tip, project_rel) else { return Ok(None) };
    let dir = if world.is_empty() { PREFIX.to_string() } else { format!("{world}/{PREFIX}") };
    // one git run lists every file's blob; it fails when the folder isn't there
    let Ok(list) = git(&repo.here, &["ls-tree", "-z", "--full-tree", &format!("{tip}:{dir}")]) else { return Ok(None) };
    let files: HashMap<String, String> = list
        .split('\0')
        .filter_map(|l| {
            let (meta, name) = l.split_once('\t')?;
            let mut m = meta.split(' ').skip(1);
            (m.next() == Some("blob")).then_some(())?;
            Some((name.to_string(), m.next()?.to_string()))
        })
        .collect();
    if !files.contains_key("terrain.json") {
        return Ok(None);
    }
    let show = |name: &str| git(&repo.here, &["show", &format!("{tip}:{dir}/{name}")]);
    let at = short(tip);
    let decl = Decl::parse(&show("terrain.json")?, &format!("{dir}/terrain.json in {at}"))?;
    let slots = match files.contains_key("slots.json") {
        true => Some(parse_slots(&show("slots.json")?).map_err(|e| format!("{dir}/slots.json in {at}: {e}"))?),
        false => None,
    };
    Ok(Some(Tip { dir, sha: tip.to_string(), boxes: decl.boxes(), files, slots }))
}

/// `--replace`, split: the units part as `world::land` takes it and the terrain boxes named.
#[derive(Clone, Debug, Default)]
pub struct Replace {
    /// None: no units; Some(empty): every unit (`--replace` alone never means terrain).
    pub units: Option<Vec<String>>,
    pub boxes: Vec<BoxId>,
    /// Main's slot table over the place's.
    pub slots: bool,
    /// `--take-ours terrain:<range>`: in these boxes main's voxels go over live's where both
    /// changed the same voxel (live's other paint is kept).
    pub take: Vec<BoxId>,
}

/// Splits `--replace`. `terrain` is every declared box and the slots (unless a unit is called
/// that), `terrain:<range>` those boxes, `terrain:slots` the slots; a box main doesn't declare
/// is an error.
pub fn split_replace(given: Option<&[String]>, units: &[LandUnit], tip: Option<&Tip>) -> Result<Replace, String> {
    let Some(given) = given else { return Ok(Replace::default()) };
    let mut out = Replace::default();
    let mut ids = vec![];
    for g in given {
        let unit = units.iter().any(|u| u.decl.id == *g);
        let slots = g == "terrain:slots";
        let sel = if unit || slots { None } else { selector(g) };
        if sel.is_none() && !slots {
            ids.push(g.clone());
            continue;
        }
        let declared = tip.map(|t| t.boxes.as_slice()).unwrap_or_default();
        let wanted = match sel.transpose().map_err(|e| format!("--replace {g}: {e}"))?.flatten() {
            None if slots => vec![],
            None => declared.to_vec(),
            Some(r) => r.boxes(),
        };
        out.slots |= slots || g == PREFIX;
        if declared.is_empty() {
            return Err(format!("--replace {g}: main declares no terrain (world/terrain/terrain.json), or --code-only leaves it alone"));
        }
        if let Some(b) = wanted.iter().find(|b| !declared.contains(b)) {
            return Err(format!("--replace {g}: main doesn't declare terrain box {} (world/terrain/terrain.json)", b.name()));
        }
        out.boxes.extend(wanted);
    }
    // only terrain named: no unit, rather than every one
    out.units = if ids.is_empty() && !given.is_empty() { None } else { Some(ids) };
    Ok(out)
}

/// Splits `--take-ours`: `terrain:<range>` entries (boxes main declares) out of the units' ones,
/// which are returned as they are. `terrain:<box>/...` and an undeclared box are errors.
pub fn split_take(given: &[String], units: &[LandUnit], tip: Option<&Tip>) -> Result<(Vec<String>, Vec<BoxId>), String> {
    let (mut rest, mut boxes) = (vec![], vec![]);
    for g in given {
        let unit = units.iter().any(|u| g.split_once('/').is_some_and(|(id, _)| id == u.decl.id));
        let Some(sel) = selector(g).filter(|_| !unit) else {
            rest.push(g.clone());
            continue;
        };
        let r = sel.map_err(|e| {
            format!("--take-ours {g}: {e}. For terrain give terrain:<box> (main's voxels over live's where both changed the same voxel, with the person's yes), or --replace terrain:<box> to land main's whole box")
        })?;
        let declared = tip.map(|t| t.boxes.as_slice()).unwrap_or_default();
        if declared.is_empty() {
            return Err(format!("--take-ours {g}: main declares no terrain (world/terrain/terrain.json), or --code-only leaves it alone"));
        }
        let wanted = r.map_or_else(|| declared.to_vec(), |r| r.boxes());
        if let Some(b) = wanted.iter().find(|b| !declared.contains(b)) {
            return Err(format!("--take-ours {g}: main doesn't declare terrain box {} (world/terrain/terrain.json)", b.name()));
        }
        boxes.extend(wanted);
    }
    Ok((rest, boxes))
}

/// The terrain this land has work for.
#[derive(Clone, Debug, Default)]
pub struct Pending {
    pub boxes: Vec<BoxId>,
    pub slots: bool,
}

impl Pending {
    pub fn is_empty(&self) -> bool {
        self.boxes.is_empty() && !self.slots
    }
}

/// Declared boxes never landed, with another `.vox` in main since, whose stamp doesn't read, or
/// marked unsettled, or named by `--replace`; and the slot table likewise (or with slots an
/// earlier land didn't settle). No Studio asked.
pub fn pending(tip: Option<&Tip>, stamps: &Stamps, replace: &Replace) -> Pending {
    let Some(tip) = tip else { return Pending::default() };
    let landed = |b: &BoxId| !stamps.box_tries.contains_key(b) && matches!(stamps.get(*b), Some(Ok(s)) if tip.vox(*b) == Some(&s.vox));
    let slots = tip.slots_blob().is_some_and(|blob| replace.slots || !stamps.slot_tries.is_empty() || !matches!(&stamps.slots, Some(Ok(s)) if s.blob == *blob && s.held.is_empty()));
    Pending { boxes: tip.boxes.iter().copied().filter(|b| replace.boxes.contains(b) || !landed(b)).collect(), slots: slots && !tip.boxes.is_empty() }
}

/// Stamps of boxes main doesn't declare any more: forgotten, like a unit's (the voxels stay in
/// the place). One stamped from a commit main doesn't contain (an adopt on a branch not merged
/// yet) is kept.
pub fn forgotten(repo: &Repo, main: &str, tip: Option<&Tip>, stamps: &Stamps) -> Changes {
    let mut c = Changes::default();
    let undeclared = |b: &BoxId| !tip.is_some_and(|t| t.boxes.contains(b));
    for (b, s) in &stamps.boxes {
        if let (true, Ok(s)) = (undeclared(b), s) {
            if contains(repo, main, &s.sha) {
                c.boxes.insert(*b, None);
            }
        }
    }
    for (b, t) in &stamps.box_tries {
        if undeclared(b) && t.as_ref().is_some_and(|t| contains(repo, main, &t.sha)) {
            c.box_tries.insert(*b, None);
        }
    }
    c
}

/// Whether `sha` is in `main`'s history, as far as this clone knows.
fn contains(repo: &Repo, main: &str, sha: &str) -> bool {
    repo.has_commit(sha) && repo.descends(sha, main).unwrap_or(false)
}

/// Where a land's terrain part runs.
pub struct Ctx<'a> {
    pub port: u16,
    pub place: u64,
    pub repo: &'a Repo,
    pub tip: &'a Tip,
    /// The commit the record says landed last.
    pub landed: Option<&'a str>,
    pub replace: &'a Replace,
    /// Seconds the plugin waits after a job's pastes before it reads them again.
    pub settle: f64,
    /// The land lease this land holds, `{name, landId}` (null in a dry run, which only reads).
    pub lease: Value,
    /// Keeps the lease ours; called before every job but the first.
    pub renew: &'a dyn Fn() -> Result<(), String>,
}

/// The blobs `ids` from git, in one run (those the clone lacks are missing from the answer).
pub(super) fn blobs(repo: &Repo, ids: &[&str]) -> Result<HashMap<String, Vec<u8>>, String> {
    let mut out = HashMap::new();
    let ids: Vec<&str> = ids.iter().copied().filter(|i| crate::land::is_sha(i)).collect();
    if ids.is_empty() {
        return Ok(out);
    }
    let ask: String = ids.iter().map(|i| format!("{i}\n")).collect();
    let raw = crate::deliver::git(&repo.here, &["cat-file", "--batch"], Some(ask.as_bytes()))?;
    let short_answer = || "git cat-file --batch stopped early".to_string();
    let mut at = 0;
    for id in &ids {
        let end = raw.get(at..).and_then(|r| r.iter().position(|b| *b == b'\n')).map(|n| at + n).ok_or_else(short_answer)?;
        let head = String::from_utf8_lossy(&raw[at..end]).to_string();
        at = end + 1;
        if head.ends_with(" missing") {
            continue;
        }
        let len: usize = head.rsplit(' ').next().and_then(|n| n.parse().ok()).ok_or_else(|| format!("git cat-file --batch answered {head:?}"))?;
        let body = raw.get(at..at + len).ok_or_else(short_answer)?;
        if head.split(' ').nth(1) == Some("blob") {
            out.insert(id.to_string(), body.to_vec());
        }
        at += len + 1;
    }
    Ok(out)
}

/// A terrain job that gave no answer.
#[derive(Debug)]
pub(super) enum JobFail {
    /// The plugin or serve there can't land terrain (nothing ran).
    Unavailable(String),
    /// `(why, it may have run)`
    Failed(String, bool),
}

impl JobFail {
    pub(super) fn parts(self) -> (String, bool) {
        match self {
            JobFail::Unavailable(e) => (e, false),
            JobFail::Failed(e, ran) => (e, ran),
        }
    }
}

/// Runs a shared terrain job and checks that every box in `boxes` (and the slot table, if
/// `slots`) came back. The job's id and its results.
pub(super) fn job(port: u16, place: u64, kind: &str, terrain: Value, blobs: Value, boxes: &[BoxId], slots: bool) -> Result<(u64, Vec<Value>), JobFail> {
    let mut body = json!({"place": place, "shared": true, "gate": env!("CARGO_PKG_VERSION"), "kind": kind, "units": [], "terrain": terrain});
    if blobs.is_object() {
        body["blobs"] = blobs;
    }
    let report = run_job(port, &body).map_err(|e| {
        if !e.may_have_run && e.error.contains(super::NO_TERRAIN_LAND) {
            JobFail::Unavailable(e.error)
        } else {
            JobFail::Failed(e.error, e.may_have_run)
        }
    })?;
    let rs = results(&report);
    if boxes.iter().any(|b| result_for(&rs, &b.name()).is_none()) || (slots && result_for(&rs, SLOTS).is_none()) {
        return Err(if rs.is_empty() {
            // a serve from before terrain drops the request's `terrain`: the job did nothing
            JobFail::Unavailable(old_serve(port))
        } else {
            JobFail::Failed("the plugin didn't report every terrain box: run gate plugin install on that PC, restart its Studio and land again".into(), true)
        });
    }
    Ok((report["job"].as_u64().unwrap_or(0), rs))
}

/// The words for a gate serve from before terrain lands.
pub(super) fn old_serve(port: u16) -> String {
    format!(
        "the gate serve on 127.0.0.1:{port} is older than this gate and {}: stop it and start gate serve again with this gate (then gate plugin install, and restart Studio)",
        super::NO_TERRAIN_LAND
    )
}

/// What one pending box becomes.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Decision {
    /// Main's region goes over a box that has this fingerprint.
    Paste { expect_fp: String },
    /// Main's voxels that live didn't change go into a box that has `expect_fp` (W8): `runs` is
    /// the write set ([`merge::runs`]), `merged` the box it must read back as (gzipped `.vox`,
    /// for the words when it doesn't), with fingerprint `merged_fp`.
    Merge { expect_fp: String, merged_fp: String, runs: Vec<u8>, merged: Vec<u8> },
    /// Live already holds what this land would leave there (main's voxels, or a merge with
    /// nothing to write): stamped with `live`, nothing written.
    Stamp { live: String },
    Refuse,
}

impl Decision {
    /// Whether the box is written.
    fn writes(&self) -> bool {
        matches!(self, Decision::Paste { .. } | Decision::Merge { .. })
    }
}

/// What a shared read's `~slots` answer lists in `features` when the plugin writes merged voxels
/// (W8; also in `begin`'s features). Without it a box live changed refuses whole, as before.
pub const MERGE_FEATURE: &str = "terrainMerge";

fn gz(b: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let _ = e.write_all(b);
    e.finish().unwrap_or_default()
}

fn gunzip(b: &[u8]) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut out = vec![];
    flate2::read::GzDecoder::new(b).read_to_end(&mut out).ok().map(|_| out)
}

struct Item {
    b: BoxId,
    /// Main's `.vox` and `.rbxm` blobs (empty when main lacks one).
    vox: String,
    rbxm: String,
    /// Main's `.vox`'s fingerprint.
    fp: String,
    /// The slots (2-63) main's `.vox` uses.
    uses: Vec<u8>,
    /// The slots the voxels in the shared place use.
    live_uses: Vec<u8>,
    /// A merge: the slots of the live paint it keeps (voxels live changed and main didn't).
    kept_uses: Vec<u8>,
    /// The place holds what an unsettled land pasted: that becomes the box's base.
    from: Option<BoxStamp>,
    d: Decision,
    v: Value,
}

/// One slot written: what main says and what the place held when it was read (None: empty).
#[derive(Clone)]
struct SlotOp {
    slot: u8,
    set: Option<Slot>,
    expect: Option<Slot>,
}

impl SlotOp {
    /// Whether voxels painted with the slot take another look (a colour alone is not one).
    fn repurposes(&self) -> bool {
        matches!((&self.set, &self.expect), (Some(a), Some(b)) if (&a.material, &a.variant) != (&b.material, &b.variant))
    }

    fn words(&self) -> String {
        format!("slot {}: {} -> {}", self.slot, slot_words(self.expect.as_ref()), slot_words(self.set.as_ref()))
    }
}

/// What the land does to the place's slot table, slot by slot.
#[derive(Default)]
struct SlotPlan {
    /// Set (`set`; before any box, or after them all when it takes another material or variant),
    /// and emptied after them all.
    sets: Vec<SlotOp>,
    resets: Vec<SlotOp>,
    /// Slots main and the place changed differently (or that can't be told): why.
    refused: BTreeMap<u8, String>,
    /// Slots the place repurposed (another material or variant than main's), main unchanged.
    repurposed: BTreeMap<u8, String>,
    /// Live changes left alone, in words.
    kept: Vec<String>,
    /// Why no slot can be decided (the stamp's commit isn't main's, ...).
    blocked: Option<String>,
    /// `blocked` only because a commit main lacks stamped the table (an adopt not merged yet), and
    /// main's own table hasn't changed since the last landed commit: the slots are left alone, and only the
    /// boxes that need one refuse.
    waits: bool,
    /// Slots an earlier land left marked.
    marked: Vec<u8>,
    /// Slots that hold what such a land set (None: it emptied them): that is their base.
    moved: BTreeMap<u8, Option<Slot>>,
    warnings: Vec<String>,
    base: Vec<Slot>,
    /// What the place holds.
    live: Vec<Slot>,
    /// The stamp moves when this lands.
    pending: bool,
}

impl SlotPlan {
    fn refuses(&self) -> bool {
        self.pending && ((self.blocked.is_some() && !self.waits) || !self.refused.is_empty())
    }

    fn ops(&self) -> impl Iterator<Item = &SlotOp> {
        self.sets.iter().chain(&self.resets)
    }

    fn json(&self) -> Value {
        let ops: Vec<String> = self.ops().map(SlotOp::words).collect();
        let waits = self.waits && self.pending;
        let mut v = json!({"state": if self.refuses() { "refused" } else if waits { "waits" } else if ops.is_empty() { "unchanged" } else { "planned" }, "plan": ops, "kept": self.kept});
        if self.refuses() {
            v["refused"] = json!(self.refused.keys().collect::<Vec<_>>());
            v["error"] = json!(self.blocked.clone().unwrap_or_else(|| self.refused.values().cloned().collect::<Vec<_>>().join("; ")));
        } else if waits {
            v["error"] = json!(self.blocked);
        }
        v
    }

    /// Why a box that uses slot `n` can't be pasted: a paste writes the index whatever the slot
    /// holds, so after the sets it must look as it does in main (its colour may be the place's).
    fn refuses_box(&self, c: &Ctx, id: &str, n: u8) -> Option<String> {
        let ours = c.tip.slots.as_deref().and_then(|s| slot_in(s, n));
        let Some(o) = ours else {
            return Some(format!("terrain box {id} uses material slot {n}, which main's {}/slots.json doesn't define: take slots.json from the commit that has slot {n}, or set the slot in a copy and gate world pull terrain; commit, and land again", c.tip.dir));
        };
        if let Some(why) = self.refused.get(&n) {
            return Some(format!("terrain box {id} uses material slot {n}: {why}"));
        }
        let l = slot_in(&self.live, n);
        if let (Some(why), false) = (&self.blocked, slot_agrees(ours, l)) {
            return Some(format!("terrain box {id} uses material slot {n}, which isn't main's in the shared place: {why}"));
        }
        self.repurposed.get(&n).map(|_| {
            format!(
                "terrain box {id} uses material slot {n}, which was repurposed in the shared place: {} in main's slots.json, {} there, so the box's voxels would take that look. Ask who changed it. If theirs is right, set the slot in a copy, gate world pull terrain, and paint the box with another slot; if main's is right, with their yes: gate land --replace terrain:slots",
                o.words(),
                slot_words(l)
            )
        })
    }
}

/// Decides every slot main's table or the last landed one has (`live`: the place's table).
fn plan_slots(c: &Ctx, pending: bool, stamps: &Stamps, live: Vec<Slot>, fetched: &mut bool) -> Result<SlotPlan, String> {
    let mut p = SlotPlan { live, pending, marked: stamps.slot_tries.keys().copied().collect(), ..SlotPlan::default() };
    let Some(ours) = &c.tip.slots else { return Ok(p) };
    let forced = c.replace.slots;
    let hint = "gate land --replace terrain:slots puts main's table there (with the person's yes)";
    let mut stamped = false;
    match &stamps.slots {
        None => {}
        Some(Err(e)) if !forced => p.blocked = Some(format!("{e}, so gate can't tell which slots the place changed. {hint}")),
        Some(Err(_)) => {}
        // asked before the base is read: a commit this clone can't get is one to merge, not a
        // lost base
        Some(Ok(s)) => match (provenance(c.repo, &c.tip.sha, &s.sha, fetched), forced) {
            (Err(e), false) => {
                p.waits = !slots_moved(c);
                p.blocked = Some(format!("the material slots were {e}"));
                if p.waits && pending {
                    // an earlier --code-only or --partial land may have left some of main's out
                    let out: Vec<String> = ours
                        .iter()
                        .filter(|o| !slot_agrees(Some(o), slot_in(&p.live, o.slot)))
                        .map(|o| format!("slot {} ({} there, {} in main)", o.slot, slot_words(slot_in(&p.live, o.slot)), o.words()))
                        .collect();
                    let out = if out.is_empty() { String::new() } else { format!(". Not main's in the place until then: {}", out.join(", ")) };
                    p.warnings.push(format!("the material slots were left as they are: they were {e}{out}"));
                }
            }
            // --replace puts main's table there, but that commit's own slots aren't main's to empty
            (Err(_), true) => {}
            (Ok(()), _) => match base_of(c.repo, s, fetched)? {
                Some(b) => {
                    p.base = b;
                    stamped = true;
                }
                None if forced => {}
                None => p.blocked = Some(format!("{}. Fetch that commit, or {hint}", lost_base(s))),
            },
        },
    }
    if p.blocked.is_some() {
        return Ok(p);
    }
    for n in 2..=63u8 {
        let (b, o, l) = (slot_in(&p.base, n).cloned(), slot_in(ours, n).cloned(), slot_in(&p.live, n).cloned());
        let (mut b, o, l) = (b.as_ref(), o.as_ref(), l.as_ref());
        // a land that didn't finish set out to write it: what it wrote is gate's, not a person's
        let tried = stamps.slot_tries.get(&n);
        let wrote = tried.and_then(Option::as_ref).filter(|t| slot_agrees(t.value.as_ref(), l) && !slot_agrees(b, l));
        if slot_agrees(o, l) || (o.is_none() && b.is_none() && wrote.is_none()) {
            continue; // main's already, or the place's own
        }
        if let Some(t) = wrote {
            if let (false, Err(e)) = (forced, provenance(c.repo, &c.tip.sha, &t.sha, fetched)) {
                p.refused.insert(n, format!("slot {n} was {e}"));
                continue;
            }
            p.moved.insert(n, l.cloned());
            b = l;
        }
        let op = || SlotOp { slot: n, set: o.cloned(), expect: l.cloned() };
        // never landed: an empty slot takes main's, anything else there counts as the place's
        let held = stamped || l.is_none() || wrote.is_some();
        if forced || (held && slot_agrees(b, l)) {
            if o.is_some() { &mut p.sets } else { &mut p.resets }.push(op());
        } else if let (Some(t), Some(_)) = (tried, o) {
            let what = t.as_ref().map_or(String::new(), |t| format!(" (to {}, from {})", slot_words(t.value.as_ref()), short(&t.sha)));
            p.refused.insert(n, format!(
                "slot {n}: a land set out to set it{what} and didn't finish cleanly, and the shared place holds {} now, main {}. Ask who changed it. If theirs is right, set the slot so in a copy, gate world pull terrain, commit and land again; if main's is right, with their yes: gate land --replace terrain:slots",
                slot_words(l), slot_words(o)
            ));
        } else if !stamped || slot_agrees(b, o) || o.is_none() {
            p.kept.push(format!("slot {n}: the place's {} stays (main's: {})", slot_words(l), slot_words(o)));
            let look = |s: &Slot| (s.material.clone(), s.variant.clone());
            if o.is_some() && l.map(look) != o.map(look) {
                p.repurposed.insert(n, String::new());
            }
        } else {
            p.refused.insert(n, format!(
                "slot {n} was changed both in main ({} -> {}) and in the shared place (now {}) since it last landed. Ask who changed it; if main's is right, with their yes: gate land --replace terrain:slots",
                slot_words(b), slot_words(o), slot_words(l)
            ));
        }
    }
    for (n, v) in &p.moved {
        p.base.retain(|s| s.slot != *n);
        p.base.extend(v.clone());
    }
    if !p.pending {
        // the table didn't change in main: nothing of it is written
        p.sets.clear();
        p.resets.clear();
    }
    if !p.resets.is_empty() {
        let used = slots_used(c)?;
        let (keep, go): (Vec<SlotOp>, Vec<SlotOp>) = std::mem::take(&mut p.resets).into_iter().partition(|r| used.contains_key(&r.slot));
        p.resets = go;
        for r in keep {
            p.refused.insert(r.slot, format!("main's slots.json no longer defines slot {}, but terrain box {} still uses it: put the slot back, or repaint the box in a copy", r.slot, used[&r.slot].name()));
        }
    }
    Ok(p)
}

/// Whether main's `slots.json` changed since the commit the record says landed last (true when
/// that can't be told).
fn slots_moved(c: &Ctx) -> bool {
    let then = c.landed.and_then(|sha| git(&c.repo.here, &["rev-parse", &format!("{sha}:{}/slots.json", c.tip.dir)]).ok());
    then.as_deref().map(str::trim) != c.tip.slots_blob().map(String::as_str)
}

/// Of `boxes`, those whose voxels in the shared place are painted with one of `slots` where the
/// box's file in main isn't, by slot (one box each): what changing the slot would do to paint
/// main doesn't know.
fn painted(c: &Ctx, stamps: &Stamps, boxes: &[BoxId], slots: &BTreeSet<u8>) -> Result<BTreeMap<u8, BoxId>, String> {
    let mut out = BTreeMap::new();
    for chunk in boxes.chunks(BOXES_PER_JOB) {
        (c.renew)()?;
        // a box main no longer declares has no file in main, whatever git still holds
        let mine = |b: BoxId| c.tip.vox(b).filter(|_| declared(c, b));
        let names = |b: BoxId| mine(b).into_iter().chain(stamps.voxes(b));
        let held = blobs(c.repo, &chunk.iter().flat_map(|b| names(*b)).map(String::as_str).collect::<Vec<_>>())?;
        let known = |b: BoxId| names(b).filter_map(|s| held.get(s)).map(|v| (fp(v), v)).collect::<Vec<_>>();
        let known: BTreeMap<BoxId, Vec<(String, &Vec<u8>)>> = chunk.iter().map(|b| (*b, known(*b))).collect();
        let specs: Vec<Value> = chunk
            .iter()
            .map(|b| {
                let mut s = b.spec();
                s["have"] = json!(known[b].iter().map(|(f, _)| f).collect::<Vec<_>>());
                s
            })
            .collect();
        let (id, rs) = job(c.port, c.place, "read", json!({"boxes": specs}), Value::Null, chunk, false).map_err(|e| e.parts().0)?;
        for b in chunk {
            let name = b.name();
            let r = result_for(&rs, &name).cloned().unwrap_or(Value::Null);
            if let Some(e) = r["error"].as_str() {
                return Err(format!("reading terrain box {name} in the shared place: {e}"));
            }
            let live = match known[b].iter().find(|(f, _)| r["fp"] == **f) {
                Some((_, v)) => Vox::decode(v)?,
                None => Vox::decode(&fetch_blob(c.port, id, &format!("{name}.vox"))?)?,
            };
            let ours = mine(*b).and_then(|s| held.get(s)).and_then(|v| Vox::decode(v).ok()).unwrap_or_else(Vox::air);
            for (l, o) in live.material.iter().zip(&ours.material) {
                if l != o && slots.contains(l) {
                    out.entry(*l).or_insert(*b);
                }
            }
        }
    }
    Ok(out)
}

/// Every box whose live voxels a slot change must look at: main's, and every box the record
/// stamps or marks. That is also one main stopped declaring (its stamp goes with this land, but
/// its voxels stay and use the slots) and one stamped or marked from a commit main doesn't
/// contain (an adopt not merged yet). Terrain outside these isn't looked at.
fn owned(c: &Ctx, stamps: &Stamps) -> Vec<BoxId> {
    let mut all: BTreeSet<BoxId> = c.tip.boxes.iter().copied().collect();
    all.extend(stamps.boxes.keys().chain(stamps.box_tries.keys()).copied());
    all.into_iter().collect()
}

/// Whether main declares box `b`.
fn declared(c: &Ctx, b: BoxId) -> bool {
    c.tip.boxes.contains(&b)
}

/// Keeps the stamps and marks of the boxes main no longer declares, over what
/// [`forgotten`] drops: while main's slot table hasn't settled, the land that empties or
/// repurposes a slot later must still read them.
fn keep_undeclared(c: &Ctx, stamps: &Stamps, out: &mut Changes) {
    for (b, s) in &stamps.boxes {
        if let (false, Ok(s)) = (declared(c, *b), s) {
            out.boxes.entry(*b).or_insert_with(|| Some(s.clone()));
        }
    }
    for (b, t) in &stamps.box_tries {
        if let (false, Some(t)) = (declared(c, *b), t) {
            out.box_tries.entry(*b).or_insert_with(|| Some(t.clone()));
        }
    }
}

/// The slot table a stamp says the place was left with; None when git lacks it.
fn base_of(repo: &Repo, s: &SlotsStamp, fetched: &mut bool) -> Result<Option<Vec<Slot>>, String> {
    let text = read_blob(repo, &s.blob, fetched)?.map(|b| String::from_utf8_lossy(&b).to_string());
    let Some(Ok(b)) = text.map(|t| parse_slots(&t)) else { return Ok(None) };
    let mut base: Vec<Slot> = b.into_iter().filter(|x| !s.held.contains_key(&x.slot)).collect();
    base.extend(s.held.iter().filter_map(|(n, v)| v.clone().map(|v| Slot { slot: *n, ..v })));
    Ok(Some(base))
}

fn lost_base(s: &SlotsStamp) -> String {
    format!("the slots.json last landed from {} (blob {}) isn't in this clone or doesn't read, so gate can't tell which slots the place changed", short(&s.sha), short(&s.blob))
}

/// The landed slot table and the commit it came from, for an adopt; None when none landed.
pub(super) fn slots_base(repo: &Repo, stamps: &Stamps) -> Result<Option<(Vec<Slot>, String)>, String> {
    match &stamps.slots {
        None => Ok(None),
        Some(Err(e)) => Err(e.clone()),
        Some(Ok(s)) => base_of(repo, s, &mut false)?.map(|b| Some((b, s.sha.clone()))).ok_or_else(|| lost_base(s)),
    }
}

/// The slots main's declared boxes use, each with a box that does.
fn slots_used(c: &Ctx) -> Result<BTreeMap<u8, BoxId>, String> {
    let mut used = BTreeMap::new();
    for chunk in c.tip.boxes.chunks(BOXES_PER_JOB) {
        let at: Vec<(BoxId, &String)> = chunk.iter().filter_map(|b| Some((*b, c.tip.vox(*b)?))).collect();
        let held = blobs(c.repo, &at.iter().map(|(_, s)| s.as_str()).collect::<Vec<_>>())?;
        for (b, s) in at {
            if let Some(Ok(v)) = held.get(s).map(|v| Vox::decode(v)) {
                v.slots_used().into_iter().for_each(|n| {
                    used.entry(n).or_insert(b);
                });
            }
        }
    }
    Ok(used)
}

/// One blob from git, after one fetch of the remotes if the clone lacks it.
fn read_blob(repo: &Repo, sha: &str, fetched: &mut bool) -> Result<Option<Vec<u8>>, String> {
    let mut got = blobs(repo, &[sha])?.remove(sha);
    if got.is_none() && !*fetched {
        *fetched = true;
        let _ = crate::land::fetch_remotes(&repo.here);
        got = blobs(repo, &[sha])?.remove(sha);
    }
    Ok(got)
}

/// The plan of a land's terrain: every pending box read and decided, nothing written.
pub struct Plan {
    items: Vec<Item>,
    slots: SlotPlan,
    /// The plugin or serve in the shared place can't land terrain: every box is refused with
    /// this, and it alone refuses nothing else of the land.
    pub unavailable: Option<String>,
}

impl Plan {
    /// What the record must say before this plan's first write, so a write nobody can report on
    /// (a lost job, a lost lease, a killed land) isn't forgotten: every box and slot about to be
    /// written marked unsettled, and what an earlier land wrote there taken as its base.
    pub fn ahead(&self, c: &Ctx, stamps: &Stamps) -> Changes {
        let mut out = Changes::default();
        if self.unavailable.is_some() {
            return out;
        }
        for i in self.items.iter().filter(|i| i.d.writes()) {
            out.box_tries.insert(i.b, Some(box_try(c, i)));
            if let Some(s) = &i.from {
                out.boxes.insert(i.b, Some(s.clone()));
            }
        }
        for o in self.slots.ops() {
            out.slot_tries.insert(o.slot, Some(slot_try(c, o)));
        }
        let moved: Vec<u8> = self.slots.ops().map(|o| o.slot).filter(|n| self.slots.moved.contains_key(n)).collect();
        if let (false, Some(Ok(s))) = (moved.is_empty(), &stamps.slots) {
            let mut s = s.clone();
            s.held.extend(moved.into_iter().map(|n| (n, self.slots.moved[&n].clone())));
            out.slots = Some(s);
        }
        out
    }

    pub fn warnings(&self) -> &[String] {
        &self.slots.warnings
    }

    /// Boxes that refuse the whole land (unless `--partial`).
    pub fn refused(&self) -> usize {
        if self.unavailable.is_some() {
            return 0;
        }
        self.items.iter().filter(|i| i.d == Decision::Refuse).count()
    }

    /// Whether the slot table refuses the whole land (unless `--partial`).
    pub fn slots_refused(&self) -> bool {
        self.unavailable.is_none() && self.slots.refuses()
    }

    /// `{boxes: [{id, state, ...}], slots}` as planned (`planned`, `alreadyThere`, `refused`).
    pub fn json(&self) -> Value {
        let slots = match &self.unavailable {
            Some(why) => json!({"state": "refused", "error": why}),
            None => self.slots.json(),
        };
        json!({"boxes": self.items.iter().map(|i| i.v.clone()).collect::<Vec<_>>(), "slots": slots})
    }
}

fn short(s: &str) -> &str {
    s.get(..7).unwrap_or(s)
}

fn is_air(v: &Vox) -> bool {
    (0..super::terrain::VOXELS).all(|i| !v.is_solid(i) && !v.is_water(i))
}

/// Puts how `now` differs from `from` into a box's report (`changedVoxels`, `bounds`,
/// `changes`) and returns it in words.
fn put_diff(v: &mut Value, b: BoxId, from: &Vox, now: &Vox, slots: &[Slot]) -> String {
    let d = from.diff(now);
    let (lo, hi) = d.studs(b).unwrap_or_default();
    v["changedVoxels"] = json!(d.changed);
    v["bounds"] = json!({"min": lo, "max": hi});
    v["changes"] = json!(box_changes(b, Some(from), now, slots));
    format!("{} voxel(s), in studs ({}, {}, {}) to ({}, {}, {})", d.changed, lo[0], lo[1], lo[2], hi[0], hi[1], hi[2])
}

/// Whether the stamp's commit is in main's history (fetching the remotes once); else why not.
fn provenance(repo: &Repo, main: &str, sha: &str, fetched: &mut bool) -> Result<(), String> {
    let mut has = repo.has_commit(sha);
    if !has && !*fetched {
        *fetched = true;
        let _ = crate::land::fetch_remotes(&repo.here);
        has = repo.has_commit(sha);
    }
    if has && repo.descends(sha, main).unwrap_or(false) {
        return Ok(());
    }
    Err(format!(
        "last landed or adopted from {}, which {} (main {}): landing main's now would undo what that commit put there. Merge that commit into main (fetch it from the PC that made it if this clone lacks it), then land again",
        short(sha),
        if has { "main doesn't contain" } else { "this clone doesn't have, even after fetching the remotes" },
        short(main)
    ))
}

/// Reads the pending boxes in the shared place and decides each. Writes nothing. `Err` ends the
/// land (no serve, a read that never finished).
pub fn plan(c: &Ctx, pending: &Pending, stamps: &Stamps) -> Result<Plan, String> {
    let mut plan = Plan { items: vec![], slots: SlotPlan::default(), unavailable: None };
    let mut merge_ok = false;
    let mut fetched = false;
    let air = fp(&Vox::air().encode());
    let mut chunks: Vec<&[BoxId]> = pending.boxes.chunks(BOXES_PER_JOB).collect();
    if chunks.is_empty() {
        chunks.push(&[]); // only the slots
    }
    for (k, chunk) in chunks.into_iter().enumerate() {
        let first = k == 0;
        if !first {
            (c.renew)()?;
        }
        // main's and the bases' voxels, one git run per chunk
        let ours = chunk.iter().filter_map(|b| c.tip.vox(*b).cloned());
        let bases = chunk.iter().flat_map(|b| stamps.voxes(*b).cloned());
        let ids: Vec<String> = ours.chain(bases).collect();
        let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
        let mut held = blobs(c.repo, &refs)?;
        if ids.iter().any(|i| !held.contains_key(i)) && !fetched {
            fetched = true;
            let _ = crate::land::fetch_remotes(&c.repo.here);
            held = blobs(c.repo, &refs)?;
        }
        let specs: Vec<Value> = chunk
            .iter()
            .map(|b| {
                let mut have = vec![air.clone()];
                have.extend(c.tip.vox(*b).and_then(|s| held.get(s)).map(|v| fp(v)));
                have.extend(stamps.voxes(*b).filter_map(|s| held.get(s)).map(|v| fp(v)));
                let mut s = b.spec();
                s["have"] = json!(have);
                s
            })
            .collect();
        let mut terrain = json!({"boxes": specs});
        if first {
            terrain["slots"] = json!(true);
        }
        let (job_id, rs) = match job(c.port, c.place, "read", terrain, Value::Null, chunk, first) {
            Ok(x) => x,
            Err(JobFail::Unavailable(why)) => {
                let why = format!("{why}. Only the terrain is refused: code and units land without it");
                let refused = |b: &BoxId| Item { b: *b, vox: String::new(), rbxm: String::new(), fp: String::new(), uses: vec![], live_uses: vec![], kept_uses: vec![], from: None, d: Decision::Refuse, v: json!({"id": b.name(), "state": "refused", "error": why}) };
                plan.items = pending.boxes.iter().map(refused).collect();
                plan.unavailable = Some(why);
                return Ok(plan);
            }
            Err(JobFail::Failed(e, _)) => return Err(e),
        };
        if first {
            let r = result_for(&rs, SLOTS).cloned().unwrap_or(Value::Null);
            if let Some(e) = r["error"].as_str() {
                return Err(format!("reading the shared place's material slots: {e}"));
            }
            let live = super::terrain::slots_of(&r["slots"]).map_err(|e| format!("the shared place's material slots: {e}; run gate plugin install there"))?;
            plan.slots = plan_slots(c, pending.slots, stamps, live, &mut fetched)?;
            merge_ok = r["features"].as_array().is_some_and(|f| f.iter().any(|x| x == MERGE_FEATURE));
        }
        for b in chunk {
            let id = b.name();
            let r = result_for(&rs, &id).cloned().unwrap_or(Value::Null);
            if let Some(e) = r["error"].as_str() {
                return Err(format!("reading terrain box {id} in the shared place: {e}"));
            }
            let up = if r["blob"] == true { Some(fetch_blob(c.port, job_id, &format!("{id}.vox"))?) } else { None };
            let live_fp = r["fp"].as_str().unwrap_or("");
            let item = decide(c, *b, (live_fp, up.as_deref()), stamps, &held, (&plan.slots, merge_ok), &mut fetched).map_err(|e| format!("terrain box {id}: {e}"))?;
            plan.items.push(item);
        }
    }
    keep_paint(c, stamps, &mut plan)?;
    Ok(plan)
}

/// Takes out of the plan the slot changes that would change or lose paint this land doesn't own.
/// Emptying a slot, or giving it another material or variant, reaches every voxel that uses it:
/// also those of a refused box, and those someone painted live in a box that isn't landing. With
/// `--replace terrain:slots` another look goes in anyway, with a warning; a slot is never emptied
/// under paint.
fn keep_paint(c: &Ctx, stamps: &Stamps, plan: &mut Plan) -> Result<(), String> {
    let Plan { items, slots: p, .. } = plan;
    let forced = c.replace.slots;
    let reach: BTreeSet<u8> = p.resets.iter().chain(p.sets.iter().filter(|o| o.repurposes())).map(|o| o.slot).collect();
    if reach.is_empty() {
        return Ok(());
    }
    let hold = |p: &mut SlotPlan, n: u8, b: BoxId| {
        let what = p.ops().find(|o| o.slot == n).map(SlotOp::words).unwrap_or_default();
        let id = b.name();
        p.sets.retain(|o| o.slot != n);
        p.resets.retain(|o| o.slot != n);
        p.refused.insert(n, if declared(c, b) {
            format!("main changes material {what}, but terrain box {id} in the shared place holds voxels painted with that slot that this land leaves there, and they would change with it. Ask who painted them. If theirs is right, with their yes: gate world adopt terrain:{id} --shared takes the box into git, and main's change takes another slot. If main's is right: with their yes, gate land --replace terrain:{id}")
        } else {
            format!("main changes material {what}, but terrain box {id}, which main no longer declares (its voxels stay in the shared place), holds voxels painted with that slot, and they would change with it. Ask who painted them. If theirs is right, with their yes: gate world adopt terrain:{id} --shared takes the box into git again, and main's change takes another slot. If main's is right: declare the box again in main with the voxels it should hold, or with their yes repaint that paint live in the shared Studio, then land again")
        });
    };
    let over = |p: &mut SlotPlan, n: u8, b: BoxId| {
        let w = format!("--replace terrain:slots gives material slot {n} main's look; voxels painted with it in terrain box {}, which this land leaves as they are, change with it", b.name());
        if !p.warnings.contains(&w) {
            p.warnings.push(w);
        }
    };
    let others: Vec<BoxId> = owned(c, stamps).into_iter().filter(|b| !items.iter().any(|i| i.b == *b)).collect();
    for (n, b) in painted(c, stamps, &others, &reach)? {
        if forced && p.sets.iter().any(|o| o.slot == n) {
            over(p, n, b);
        } else {
            hold(p, n, b);
        }
    }
    // a refused box keeps its voxels, so the slots they use keep their look; a box that needed
    // the change refuses in turn. (Emptying waits until every box landed anyway.)
    loop {
        // a merge keeps live paint too: the slots it uses keep their look
        let refused = |n: u8| items.iter().find(|i| (i.d == Decision::Refuse && i.live_uses.contains(&n)) || (matches!(i.d, Decision::Merge { .. } | Decision::Stamp { .. }) && i.kept_uses.contains(&n))).map(|i| i.b);
        let hit: Vec<(u8, BoxId)> = p.sets.iter().filter(|o| o.repurposes()).filter_map(|o| Some((o.slot, refused(o.slot)?))).collect();
        for (n, b) in hit {
            if forced {
                over(p, n, b);
            } else {
                hold(p, n, b);
            }
        }
        let mut more = false;
        for i in items.iter_mut().filter(|i| i.d.writes()) {
            if let Some(why) = i.uses.iter().find_map(|n| p.refuses_box(c, &i.b.name(), *n)) {
                fail(&mut i.v, "refused", why);
                i.d = Decision::Refuse;
                more = true;
            }
        }
        if !more {
            return Ok(());
        }
    }
}

/// Decides one box from main's files, its stamp and what the shared place holds (`live`: its
/// fingerprint, and the `.vox` when it is none gate has). `held`: blobs read from git. `seen`:
/// the slot plan, and whether the plugin there merges voxels ([`MERGE_FEATURE`]).
fn decide(c: &Ctx, b: BoxId, live: (&str, Option<&[u8]>), stamps: &Stamps, held: &HashMap<String, Vec<u8>>, seen: (&SlotPlan, bool), fetched: &mut bool) -> Result<Item, String> {
    let (live_fp, up) = live;
    let (slots, merge_ok) = seen;
    let id = b.name();
    let stamp = stamps.get(b);
    let tried = stamps.tried(b);
    let forced = c.replace.boxes.contains(&b);
    let mut it = Item { b, vox: String::new(), rbxm: String::new(), fp: String::new(), uses: vec![], live_uses: vec![], kept_uses: vec![], from: None, d: Decision::Refuse, v: json!({"id": id}) };
    let refuse = |mut it: Item, why: String| {
        it.v["state"] = json!("refused");
        it.v["error"] = json!(why);
        Ok(it)
    };
    let ours_bytes = c.tip.vox(b).and_then(|s| held.get(s));
    let base_bytes = stamp.as_ref().and_then(|s| s.as_ref().ok()).and_then(|s| held.get(&s.vox));
    let tried_bytes = tried.and_then(|t| held.get(&t.vox));
    let is_live = |v: &Option<&Vec<u8>>| v.is_some_and(|v| fp(v) == live_fp);
    let live = match (up, [ours_bytes, base_bytes, tried_bytes].iter().find(|v| is_live(v)).copied().flatten()) {
        (Some(v), _) => Vox::decode(v).map_err(|e| format!("what the shared place sent: {e}"))?,
        // no upload: it is one gate has, or air (the read was told so)
        (None, Some(v)) => Vox::decode(v)?,
        (None, None) => Vox::air(),
    };
    it.live_uses = live.slots_used();
    let (Some(vox), Some(rbxm)) = (c.tip.vox(b), c.tip.rbxm(b)) else {
        return refuse(it, format!("main declares terrain box {id} but doesn't have both {id}.vox and {id}.rbxm in {}: pull it in a copy (gate world pull terrain:{id}), commit, fast-forward main and land again", c.tip.dir));
    };
    (it.vox, it.rbxm) = (vox.clone(), rbxm.clone());
    it.v["vox"] = json!(vox);
    let ours_bytes = ours_bytes.ok_or_else(|| format!("git lacks main's {id}.vox ({})", short(vox)))?;
    let ours = match Vox::decode(ours_bytes) {
        Ok(v) => v,
        Err(e) => return refuse(it, format!("main's {id}.vox: {e}")),
    };
    it.fp = fp(ours_bytes);
    it.uses = ours.slots_used();
    if live_fp == it.fp {
        it.d = Decision::Stamp { live: it.fp.clone() };
        it.v["state"] = json!("alreadyThere");
        return Ok(it);
    }
    let names = c.tip.slots.clone().unwrap_or_default();
    let landed = is_live(&base_bytes);
    // what an earlier land pasted and didn't settle is gate's own write: that is the base now
    let wrote = tried.filter(|_| !landed && is_live(&tried_bytes));
    if let Some(t) = wrote {
        if let (false, Err(e)) = (forced, provenance(c.repo, &c.tip.sha, &t.sha, fetched)) {
            return refuse(it, format!("terrain box {id} was {e}"));
        }
        it.from = Some(BoxStamp { vox: t.vox.clone(), rbxm: t.rbxm.clone(), sha: t.sha.clone(), live: live_fp.to_string() });
    }
    // paint on top of an unsettled paste is told from that paste, when that is the nearer one
    let near = |base: Vox| match tried_bytes.and_then(|v| Vox::decode(v).ok()) {
        Some(t) if t.diff(&live).changed < base.diff(&live).changed => t,
        _ => base,
    };
    let unsettled = tried.map_or(String::new(), |t| format!("; a land from {} didn't finish there cleanly", short(&t.sha)));
    match (&stamp, forced) {
        (_, true) => {}
        (Some(Err(e)), _) => {
            return refuse(it, format!("terrain box {id}: {e}, so gate can't tell what the last land put there. With the person's yes to one of them: gate world adopt terrain:{id} --shared takes the place's box into git, or gate land --replace terrain:{id} lands main's over it"));
        }
        (Some(Ok(s)), _) => {
            if let Err(e) = provenance(c.repo, &c.tip.sha, &s.sha, fetched) {
                return refuse(it, format!("terrain box {id} was {e}"));
            }
            if !landed && wrote.is_none() {
                let Some(bytes) = base_bytes else {
                    return refuse(it, format!(
                        "the .vox terrain box {id} last landed from {} (blob {}) isn't in this clone, even after fetching the remotes, so gate can't tell whether someone painted there since. Fetch the commit that landed it, then land again",
                        short(&s.sha), short(&s.vox)
                    ));
                };
                let base = Vox::decode(bytes).map_err(|e| format!("the .vox it last landed (blob {}): {e}", short(&s.vox)))?;
                let words = put_diff(&mut it.v, b, &near(base.clone()), &live, &names);
                if !merge_ok {
                    return refuse(it, format!(
                        "terrain box {id} was changed in the shared place since it last landed (from {}{unsettled}): {words}. The Gate plugin in the shared Studio is older than this gate and can't merge voxels (keep that paint and write main's changes beside it): run gate plugin install on that PC, restart its Studio and land again. Or ask who painted it. If theirs is right, with their yes: gate world adopt terrain:{id} --shared takes the place's box into git, then redo main's change on top of it in a copy and land. If main's is right: with their yes, gate land --replace terrain:{id}",
                        short(&s.sha)
                    ));
                }
                // voxels an earlier land set out to write and live holds are gate's own, when that
                // land's commit is main's (as for a box live holds whole as the mark)
                let base = match (tried, tried_bytes.and_then(|v| Vox::decode(v).ok())) {
                    (Some(t), Some(v)) => {
                        if let Err(e) = provenance(c.repo, &c.tip.sha, &t.sha, fetched) {
                            return refuse(it, format!("terrain box {id} was {e}"));
                        }
                        merge::with_marked(&base, &v, &live)
                    }
                    _ => base,
                };
                return merge_box(c, it, (&base, &ours, &live), live_fp, slots, &names, &format!("from {}{unsettled}", short(&s.sha)));
            }
        }
        (None, _) if wrote.is_some() => {}
        (None, _) if tried.is_some() && !is_air(&live) => {
            let words = put_diff(&mut it.v, b, &near(Vox::air()), &live, &names);
            return refuse(it, format!(
                "terrain box {id} was changed in the shared place since its first land began{unsettled}: {words}. Ask who painted it. If theirs is right, with their yes: gate world adopt terrain:{id} --shared takes the place's box into git. If main's is right: with their yes, gate land --replace terrain:{id}"
            ));
        }
        // no land of this repo put anything here
        (None, _) if !is_air(&live) => {
            let words = put_diff(&mut it.v, b, &Vox::air(), &live, &names);
            return refuse(it, format!(
                "terrain box {id} already holds terrain in the shared place that no land of this repo put there (no stamp in the place's landed record), and it isn't main's: {words}. With the person's yes to one of them: gate world adopt terrain:{id} --shared takes it into git as the box's base, or gate land --replace terrain:{id} puts main's over it"
            ));
        }
        (None, _) => {}
    }
    if let Some(why) = it.uses.iter().find_map(|n| slots.refuses_box(c, &id, *n)) {
        return refuse(it, why);
    }
    it.v["state"] = json!("planned");
    it.v["action"] = json!("paste");
    it.v["changes"] = json!(box_changes(b, Some(&live), &ours, &names));
    if forced && !landed && wrote.is_none() && !is_air(&live) {
        it.v["overEdits"] = json!(true);
    }
    it.d = Decision::Paste { expect_fp: live_fp.to_string() };
    Ok(it)
}

/// A box live changed since it last landed, merged per voxel (W8, [`merge::three_way`]): main's
/// changes live didn't touch are written, live's paint main didn't touch is kept. Voxels both
/// changed differently refuse the box (the whole land, unless `--partial`) with their count and
/// bounds, unless `--take-ours terrain:<box>` puts main's there. `from`: since when, in words.
#[allow(clippy::too_many_arguments)]
fn merge_box(c: &Ctx, mut it: Item, (base, ours, live): (&Vox, &Vox, &Vox), live_fp: &str, slots: &SlotPlan, names: &[Slot], from: &str) -> Result<Item, String> {
    let id = it.b.name();
    let m = merge::three_way(base, ours, live);
    let take = c.replace.take.contains(&it.b);
    it.v["kept"] = json!(m.kept.len());
    let mut write = m.write.clone();
    if let Some(bx) = merge::bounds(&m.conflicts) {
        let (lo, hi) = merge::studs(it.b, bx);
        let used: BTreeSet<u8> = merge::slots_in(ours, &m.conflicts).into_iter().chain(merge::slots_in(live, &m.conflicts)).collect();
        let used: Vec<String> = used.iter().map(|n| material_name(names, *n)).collect();
        let n = m.conflicts.len();
        it.v["conflicts"] = json!({
            "count": n,
            "voxels": {"min": bx.0, "max": bx.1},
            "bounds": {"min": lo, "max": hi},
            "slots": used,
            "oursEmptyLiveRepainted": m.ours_empty_repainted,
        });
        if !take {
            let repainted = match m.ours_empty_repainted {
                0 => String::new(),
                k => format!("; {k} of them are empty in main where the place only repainted them (paint over main's cut)"),
            };
            let painted = if used.is_empty() { String::new() } else { format!(", painted with {}", used.join(", ")) };
            it.v["toWrite"] = json!(m.write.len());
            it.v["state"] = json!("refused");
            it.v["error"] = json!(format!(
                "terrain box {id}: {n} voxel(s) were changed both in main and in the shared place since it last landed ({from}), in studs ({}, {}, {}) to ({}, {}, {}) (voxels ({}, {}, {}) to ({}, {}, {}) of the box){painted}{repainted}. The other {} voxel(s) live changed and the {} main changed would merge. Ask who painted it. If theirs is right, with their yes: gate world adopt terrain:{id} --shared takes the place's box into git, then redo main's change on top of it in a copy and land. If main's is right in those voxels, with their yes: gate land --take-ours terrain:{id} (main's voxels there, the place's other paint kept), or gate land --replace terrain:{id} (main's whole box)",
                lo[0], lo[1], lo[2], hi[0], hi[1], hi[2], bx.0[0], bx.0[1], bx.0[2], bx.1[0], bx.1[1], bx.1[2], m.kept.len(), m.write.len()
            ));
            return Ok(it);
        }
        it.v["tookOurs"] = json!(n);
        it.v["overEdits"] = json!(true);
        write.extend(&m.conflicts);
        write.sort_unstable();
    }
    it.uses = merge::slots_in(ours, &write).into_iter().collect();
    // only kept paint main's file doesn't have holds a slot's look: a kept voxel live changed
    // only in occupancy (a sculpt) is main's slot too, so main's slot change is meant for it, as
    // `painted` counts boxes outside the plan
    let unknown: Vec<usize> = m.kept.iter().copied().filter(|&i| live.material[i] != ours.material[i]).collect();
    it.kept_uses = merge::slots_in(live, &unknown).into_iter().collect();
    it.v["toWrite"] = json!(write.len());
    if let Some(why) = it.uses.iter().find_map(|n| slots.refuses_box(c, &id, *n)) {
        it.v["state"] = json!("refused");
        it.v["error"] = json!(why);
        return Ok(it);
    }
    let exp = merge::expected(live, ours, &write);
    it.v["state"] = json!("planned");
    it.v["action"] = json!("merge");
    it.v["changes"] = json!(box_changes(it.b, Some(live), &exp, names));
    it.d = if write.is_empty() {
        Decision::Stamp { live: live_fp.to_string() }
    } else {
        let bytes = exp.encode();
        Decision::Merge { expect_fp: live_fp.to_string(), merged_fp: fp(&bytes), runs: merge::runs(ours, &write), merged: gz(&bytes) }
    };
    Ok(it)
}

/// What the terrain part did.
pub struct Outcome {
    /// `{boxes: [...], slots}`.
    pub v: Value,
    pub changes: Changes,
    pub warnings: Vec<String>,
    /// 0, or 2 when a box was refused or not cleanly written, 1 with `error`.
    pub code: i32,
    pub error: Option<String>,
}

/// Whether a box's state in a land's report means it didn't land cleanly.
pub fn unclean(state: Option<&str>) -> bool {
    matches!(state, Some("refused" | "notApplied" | "unstamped" | "contended" | "unknown"))
}

/// A merge's planned count (`toWrite`) becomes `written` once the shared place was written.
/// Boxes refused, planned, not applied or of unknown fate keep `toWrite`.
fn wrote(v: &mut Value) {
    if let Some(n) = v.as_object_mut().unwrap().remove("toWrite") {
        v["written"] = n;
    }
}

/// A planned box that wasn't written, or may not have been.
fn fail(v: &mut Value, state: &str, why: String) {
    v["state"] = json!(state);
    v["error"] = json!(why);
    v.as_object_mut().unwrap().remove("action");
}

/// Writes what `plan` decided; refused boxes are left alone (the caller gets here with none, or
/// with `--partial`). `blocked`: why nothing may be written (an earlier part of the land failed).
pub fn write(c: &Ctx, plan: Plan, stamps: &Stamps, blocked: Option<String>) -> Outcome {
    let mut out = Outcome { v: Value::Null, changes: Changes::default(), warnings: vec![], code: 0, error: None };
    let Plan { mut items, slots, unavailable } = plan;
    if unavailable.is_some() {
        out.v = json!({"boxes": items.iter().map(|i| i.v.clone()).collect::<Vec<_>>(), "slots": {"state": "refused", "error": unavailable}});
        out.code = 2;
        // no slot was looked at: boxes main stopped declaring are read by the next land
        keep_undeclared(c, stamps, &mut out.changes);
        return out;
    }
    let mut sv = slots.json();
    for i in items.iter_mut() {
        if let Decision::Stamp { live } = &i.d {
            out.changes.boxes.insert(i.b, Some(stamp(c, i, live)));
            if i.v["state"] == "planned" {
                // a merge with nothing to write: live is the merge already
                i.v["state"] = json!("landed");
                i.v["merged"] = json!(true);
                i.v.as_object_mut().unwrap().remove("action");
                wrote(&mut i.v);
            }
        }
    }
    // slots whose op didn't take, with why: their stamp stays, and so do the boxes that use them
    let mut failed: BTreeMap<u8, String> = BTreeMap::new();
    let mut did = vec![];
    match blocked {
        Some(why) => {
            failed.extend(slots.ops().map(|o| (o.slot, why.clone())));
            items.iter_mut().filter(|i| i.d.writes()).for_each(|i| fail(&mut i.v, "notApplied", why.clone()));
        }
        None => {
            // slots first, in their own job: a voxel can't be written with an empty slot's index.
            // A slot that takes another material or variant waits until after the boxes, like a
            // reset: live voxels of a box that then doesn't land would take its look
            let (late, early): (Vec<SlotOp>, Vec<SlotOp>) = slots.sets.iter().cloned().partition(SlotOp::repurposes);
            write_slots(c, &early, &mut failed, &mut did, &mut sv, &mut out);
            let mut table: BTreeMap<u8, Slot> = slots.live.iter().map(|s| (s.slot, s.clone())).collect();
            table.extend(early.iter().filter(|o| !failed.contains_key(&o.slot)).filter_map(|o| Some((o.slot, o.set.clone()?))));
            for i in items.iter_mut().filter(|i| i.d.writes()) {
                if let Some((n, why)) = i.uses.iter().find_map(|n| failed.get_key_value(n)) {
                    fail(&mut i.v, "notApplied", format!("the box uses material slot {n}, which wasn't set ({why}). Nothing of this box was written; land again"));
                    i.d = Decision::Refuse;
                }
            }
            paste_all(c, &mut items, &table.into_values().collect::<Vec<_>>(), &mut out);
            write_looks(c, stamps, &items, (late, &slots.warnings), &mut failed, &mut did, &mut sv, &mut out);
            // a slot main dropped goes last: until every box landed, live voxels may still use it.
            // Every box is read again right before, for paint since the plan
            let clean = out.error.is_none() && !items.iter().any(|i| unclean(i.v["state"].as_str()));
            if clean && !slots.resets.is_empty() {
                let mut go = slots.resets.clone();
                match painted(c, stamps, &owned(c, stamps), &go.iter().map(|o| o.slot).collect()) {
                    Ok(at) => {
                        go.retain(|o| !at.contains_key(&o.slot));
                        failed.extend(at.iter().map(|(n, b)| (*n, format!("not emptied: someone painted with it in terrain box {} while the land ran. Ask who, then land again", b.name()))));
                    }
                    Err(e) => failed.extend(go.drain(..).map(|o| (o.slot, format!("not emptied, whether a box still uses it couldn't be read: {e}. Land again")))),
                }
                write_slots(c, &go, &mut failed, &mut did, &mut sv, &mut out);
                for o in go.iter().filter(|o| !failed.contains_key(&o.slot)) {
                    out.warnings.push(format!("terrain: material slot {} ({}) was emptied in the shared place because main's slots.json dropped it; no declared box in the place (nor one main stopped declaring) used it just before, but gate doesn't look at terrain outside them", o.slot, slot_words(o.expect.as_ref())));
                }
            } else if !clean {
                failed.extend(slots.resets.iter().map(|o| (o.slot, "not emptied: it waits until every box landed".to_string())));
            }
        }
    }
    sv.as_object_mut().unwrap().remove("plan");
    sv["changes"] = json!(did);
    if !failed.is_empty() && sv["state"] == "planned" {
        sv["state"] = json!("notApplied");
    } else if !failed.is_empty() && sv["state"] == "refused" {
        // the refusal's words stay first
        sv["error"] = json!(format!("{}; not written: slot(s) {}", sv["error"].as_str().unwrap_or(""), failed.keys().map(u8::to_string).collect::<Vec<_>>().join(", ")));
    } else if sv["state"] == "planned" {
        sv["state"] = json!("landed");
    }
    if !failed.is_empty() && sv["error"].is_null() {
        sv["error"] = json!(failed.iter().map(|(n, why)| format!("slot {n}: {why}")).collect::<Vec<_>>().join("; "));
    }
    if let (true, None, Some(blob)) = (slots.pending, &slots.blocked, c.tip.slots_blob()) {
        // what didn't settle keeps its base
        let ours = c.tip.slots.as_deref().unwrap_or_default();
        let held = failed.keys().chain(slots.refused.keys()).filter(|n| !slot_agrees(slot_in(&slots.base, **n), slot_in(ours, **n)));
        let held = held.map(|n| (*n, slot_in(&slots.base, *n).cloned())).collect();
        out.changes.slots = Some(SlotsStamp { blob: blob.clone(), sha: c.tip.sha.clone(), held });
        // marks: off what settled, on what didn't; a refused slot keeps the one it has
        for n in slots.marked.iter().filter(|n| !slots.refused.contains_key(n)) {
            out.changes.slot_tries.insert(*n, None);
        }
        for o in slots.ops() {
            out.changes.slot_tries.insert(o.slot, failed.contains_key(&o.slot).then(|| slot_try(c, o)));
        }
    }
    // main's slot table didn't settle (a slot held back, refused or not written, or no slot
    // could be decided): boxes main stopped declaring keep their stamps, so the land that
    // empties or repurposes such a slot later still reads them first
    if slots.pending && (slots.blocked.is_some() || !slots.refused.is_empty() || !failed.is_empty()) {
        keep_undeclared(c, stamps, &mut out.changes);
    }
    for i in &items {
        match i.v["state"].as_str() {
            Some("landed" | "alreadyThere") => drop(out.changes.box_tries.insert(i.b, None)),
            Some("refused") => {} // nothing of it was tried: an earlier land's mark stays
            _ => drop(out.changes.box_tries.insert(i.b, Some(box_try(c, i)))),
        }
    }
    out.v = json!({"boxes": items.iter().map(|i| i.v.clone()).collect::<Vec<_>>(), "slots": sv});
    if out.error.is_some() {
        out.code = 1;
    } else if items.iter().any(|i| unclean(i.v["state"].as_str())) || unclean(out.v["slots"]["state"].as_str()) {
        out.code = 2;
    }
    out
}

/// Sets, after the boxes, the slots that take another material or variant (`go`). Without
/// `--replace terrain:slots` one waits while voxels painted with it that this land didn't replace
/// are in a box gate keeps: in a box that was to land and didn't, or painted while the land ran
/// (every box that doesn't hold main's now is read again right before). With it the look goes in
/// anyway, with a warning naming such a box.
#[allow(clippy::too_many_arguments)]
fn write_looks(c: &Ctx, stamps: &Stamps, items: &[Item], (go, told): (Vec<SlotOp>, &[String]), failed: &mut BTreeMap<u8, String>, did: &mut Vec<String>, sv: &mut Value, out: &mut Outcome) {
    if go.is_empty() {
        return;
    }
    if let Some(e) = &out.error {
        failed.extend(go.iter().map(|o| (o.slot, format!("not set: an earlier terrain job failed ({e}); land again"))));
        return;
    }
    let all = go.clone();
    let forced = c.replace.slots;
    // a merged box keeps live paint main doesn't know: read again like one that didn't land
    let settled = |b: &BoxId| items.iter().any(|i| i.b == *b && matches!(i.v["state"].as_str(), Some("landed" | "alreadyThere")) && i.kept_uses.is_empty());
    let read: Vec<BoxId> = owned(c, stamps).into_iter().filter(|b| !settled(b)).collect();
    let at = match painted(c, stamps, &read, &go.iter().map(|o| o.slot).collect()) {
        Ok(at) => at,
        Err(e) if forced => {
            out.warnings.push(format!("terrain: --replace terrain:slots gives slot(s) {} main's look; whether voxels this land didn't replace use them couldn't be read ({e}): look at the terrain in Studio", go.iter().map(|o| o.slot.to_string()).collect::<Vec<_>>().join(", ")));
            BTreeMap::new()
        }
        Err(e) => {
            failed.extend(go.iter().map(|o| (o.slot, format!("not set: whether voxels this land didn't replace still use it couldn't be read ({e}). Land again"))));
            return;
        }
    };
    let mut go = go;
    if !forced {
        go.retain(|o| !at.contains_key(&o.slot));
        failed.extend(at.iter().map(|(n, b)| {
            (*n, format!("not set: terrain box {} holds voxels painted with it that this land didn't replace (the box didn't land, or someone painted there while the land ran), and they would take the new look. Ask who painted them and settle the box (see its error), then land again", b.name()))
        }));
    }
    write_slots(c, &go, failed, did, sv, out);
    // a box that landed with main's voxels in such a slot shows the slot's old look until it is set
    for o in all.iter().filter(|o| failed.contains_key(&o.slot)) {
        for i in items.iter().filter(|i| i.v["state"] == "landed" && i.uses.contains(&o.slot)) {
            out.warnings.push(format!(
                "terrain: box {} landed, but material {} wasn't set (see the slots' error), so its voxels painted with that slot show {} until it is: settle that, then land again",
                i.b.name(), o.words(), slot_words(o.expect.as_ref())
            ));
        }
    }
    for o in go.iter().filter(|o| !failed.contains_key(&o.slot) && !at.contains_key(&o.slot)) {
        out.warnings.push(format!(
            "terrain: material {} was set in the shared place, so every voxel painted with that slot takes the new look; no declared box (nor one main stopped declaring) held other paint with it just before, but gate doesn't look at terrain outside them",
            o.words()
        ));
    }
    for o in go.iter().filter(|o| forced && !failed.contains_key(&o.slot)) {
        if let Some(b) = at.get(&o.slot).filter(|b| !told.iter().any(|w| w.contains(&format!("slot {} main's look; voxels painted with it in terrain box {},", o.slot, b.name())))) {
            out.warnings.push(format!("terrain: --replace terrain:slots gave material {}; voxels painted with it in terrain box {}, which this land didn't replace, changed look with it", o.words(), b.name()));
        }
    }
}

/// Runs slot ops as one job; those that didn't take go into `failed`, the others into `did`.
fn write_slots(c: &Ctx, ops: &[SlotOp], failed: &mut BTreeMap<u8, String>, did: &mut Vec<String>, sv: &mut Value, out: &mut Outcome) {
    if ops.is_empty() {
        return;
    }
    let value = |s: &Option<Slot>| s.as_ref().map(|s| json!({"material": s.material, "variant": s.variant, "color": s.color}));
    let list: Vec<Value> = ops.iter().map(|o| json!({"slot": o.slot, "set": value(&o.set), "expect": value(&o.expect)})).collect();
    let terrain = json!({"boxes": [], "slots": list, "settle": c.settle, "lease": c.lease});
    let r = (c.renew)().map_err(|e| (e, false)).and_then(|()| job(c.port, c.place, "apply", terrain, Value::Null, &[], true).map_err(JobFail::parts));
    let r = match r {
        Ok((_, rs)) => result_for(&rs, SLOTS).cloned().unwrap_or(Value::Null),
        Err((e, ran)) => {
            let why = if ran { format!("{e}. Whether the shared Studio set it is unknown; land again (a slot that holds main's is left as it is)") } else { e.clone() };
            failed.extend(ops.iter().map(|o| (o.slot, why.clone())));
            if ran {
                sv["state"] = json!("unknown");
            }
            out.error = Some(e);
            return;
        }
    };
    let now = super::terrain::slots_of(&r["slots"]).unwrap_or_default();
    for (k, o) in ops.iter().enumerate() {
        let a = &r["results"][k];
        if a["ok"] != true {
            let why = a["reason"].as_str().or(r["error"].as_str()).unwrap_or("the plugin didn't answer for it");
            failed.insert(o.slot, why.to_string());
        } else if !slot_agrees(slot_in(&now, o.slot), o.set.as_ref()) {
            sv["state"] = json!("contended");
            failed.insert(o.slot, format!("it was set, then changed in the shared place before gate read it back (now {}): ask who changed it", slot_words(slot_in(&now, o.slot))));
        } else {
            did.push(o.words());
        }
    }
}

fn stamp(c: &Ctx, i: &Item, live: &str) -> BoxStamp {
    BoxStamp { vox: i.vox.clone(), rbxm: i.rbxm.clone(), sha: c.tip.sha.clone(), live: live.to_string() }
}

fn box_try(c: &Ctx, i: &Item) -> BoxTry {
    BoxTry { vox: i.vox.clone(), rbxm: i.rbxm.clone(), sha: c.tip.sha.clone() }
}

fn slot_try(c: &Ctx, o: &SlotOp) -> SlotTry {
    SlotTry { value: o.set.clone(), sha: c.tip.sha.clone() }
}

/// Writes every box the plan wants written (pasted, or merged: [`Decision::Merge`]), a job per
/// [`BOXES_PER_JOB`].
fn paste_all(c: &Ctx, items: &mut [Item], slots: &[Slot], out: &mut Outcome) {
    use base64::Engine;
    let names = c.tip.slots.clone().unwrap_or_default();
    let at: Vec<usize> = items.iter().enumerate().filter(|(_, i)| i.d.writes()).map(|(k, _)| k).collect();
    for group in at.chunks(BOXES_PER_JOB) {
        let ready = match &out.error {
            Some(e) => Err(format!("not tried, an earlier terrain job failed: {e}")),
            None => (c.renew)(),
        };
        let pasted: Vec<&str> = group.iter().filter(|k| matches!(items[**k].d, Decision::Paste { .. })).map(|k| items[*k].rbxm.as_str()).collect();
        let files = match ready.and_then(|()| blobs(c.repo, &pasted)) {
            Ok(f) => f,
            Err(e) => {
                for k in group {
                    fail(&mut items[*k].v, "notApplied", format!("{e}. Nothing of this box was written; land again"));
                }
                out.error.get_or_insert(e);
                continue;
            }
        };
        let mut specs = vec![];
        let mut carried = serde_json::Map::new();
        let mut sent = vec![];
        for k in group {
            let i = &mut items[*k];
            let mut s = i.b.spec();
            match &i.d {
                Decision::Paste { expect_fp } => {
                    let Some(bytes) = files.get(&i.rbxm) else {
                        fail(&mut i.v, "notApplied", format!("git lacks main's {}.rbxm ({}); nothing of the box was written: fetch it and land again", i.b.name(), short(&i.rbxm)));
                        continue;
                    };
                    s["expectFp"] = json!(expect_fp);
                    carried.insert(format!("{}.rbxm", i.b.name()), json!(base64::engine::general_purpose::STANDARD.encode(bytes)));
                }
                Decision::Merge { expect_fp, merged_fp, runs, .. } => {
                    // the plugin writes these voxels and nothing else (W8): `<box>.runs`
                    s["expectFp"] = json!(expect_fp);
                    s["mergedFp"] = json!(merged_fp);
                    s["merge"] = json!(true);
                    carried.insert(format!("{}.runs", i.b.name()), json!(base64::engine::general_purpose::STANDARD.encode(runs)));
                }
                _ => continue,
            }
            s["oursFp"] = json!(i.fp);
            s["uses"] = json!(i.uses);
            specs.push(s);
            sent.push(*k);
        }
        if sent.is_empty() {
            continue;
        }
        let ids: Vec<BoxId> = sent.iter().map(|k| items[*k].b).collect();
        let terrain = json!({"boxes": specs, "expectSlots": slots, "settle": c.settle, "lease": c.lease});
        let (job_id, rs) = match job(c.port, c.place, "apply", terrain, Value::Object(carried), &ids, false) {
            Ok(x) => x,
            Err(e) => {
                let (e, ran) = e.parts();
                for k in &sent {
                    if ran {
                        fail(&mut items[*k].v, "unknown", format!("{e}. Whether the shared Studio wrote this box is unknown: look at it in Studio, then land again (a box that holds main's voxels is just stamped)"));
                    } else {
                        fail(&mut items[*k].v, "notApplied", format!("{e}. Nothing of this box was written; land again"));
                    }
                }
                out.error = Some(e);
                continue;
            }
        };
        for k in &sent {
            let i = &mut items[*k];
            let id = i.b.name();
            let r = result_for(&rs, &id).cloned().unwrap_or(Value::Null);
            if let Some(e) = r["error"].as_str() {
                if r["written"] == true {
                    wrote(&mut i.v);
                    fail(&mut i.v, "unstamped", format!("{e}. The box was written but isn't stamped (its old stamp stays); land again: if it holds main's voxels it is just stamped"));
                } else {
                    fail(&mut i.v, "notApplied", e.to_string());
                }
                continue;
            }
            let after = r["fp"].as_str().unwrap_or("");
            let merged = match &i.d {
                Decision::Merge { merged_fp, merged, .. } => Some((merged_fp.as_str(), merged)),
                _ => None,
            };
            if after == merged.map_or(i.fp.as_str(), |m| m.0) {
                i.v["state"] = json!("landed");
                if merged.is_some() {
                    i.v["merged"] = json!(true);
                }
                i.v.as_object_mut().unwrap().remove("action");
                wrote(&mut i.v);
                // the stamp's `.vox` is main's (the next land's base), its `live` the read-back:
                // live paint the merge kept stays live paint main didn't change
                let s = stamp(c, i, after);
                out.changes.boxes.insert(i.b, Some(s));
                continue;
            }
            // the plugin read the box back as written right after the write: this came later
            let now = fetch_blob(c.port, job_id, &format!("{id}.vox")).ok().and_then(|v| Vox::decode(&v).ok());
            let was = match merged {
                Some((_, gzipped)) => gunzip(gzipped).and_then(|v| Vox::decode(&v).ok()),
                None => blobs(c.repo, &[i.vox.as_str()]).ok().and_then(|m| Vox::decode(m.get(&i.vox)?).ok()),
            };
            let words = match (was, now) {
                (Some(o), Some(n)) => put_diff(&mut i.v, i.b, &o, &n, &names),
                _ => "what changed didn't arrive".into(),
            };
            let did = if merged.is_some() { "merged" } else { "pasted" };
            wrote(&mut i.v);
            fail(&mut i.v, "contended", format!(
                "terrain box {id} was {did}, then changed in the shared place before gate read it back ({words}): someone painted it while the land ran. It isn't stamped, so the next land merges it again (or refuses voxels both changed, with their bounds). Ask who painted it, then with their yes: gate world adopt terrain:{id} --shared keeps what is there, gate land --replace terrain:{id} puts main's back"
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    /// A serve that gives its one request the answer `(code, body)`.
    fn serve_once(code: u16, body: Value) -> u16 {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let (mut got, mut buf) = (Vec::new(), [0u8; 4096]);
            loop {
                let n = s.read(&mut buf).unwrap_or(0);
                got.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&got).to_lowercase();
                let whole = text.split_once("\r\n\r\n").is_some_and(|(h, b)| {
                    let len = h.lines().find_map(|l| l.strip_prefix("content-length:")).and_then(|l| l.trim().parse().ok()).unwrap_or(0);
                    b.len() >= len
                });
                if n == 0 || whole {
                    break;
                }
            }
            let body = body.to_string();
            let _ = write!(s, "HTTP/1.1 {code} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        });
        port
    }

    #[test]
    fn older_serves_make_terrain_unavailable() {
        // 1.5.0 refuses the request in these words; a serve from before terrain drops the
        // request's `terrain` and runs a job without units, which reports nothing
        let v150 = json!({"error": "terrain jobs run only in copies: terrain boxes reach the shared place through a later gate's land; until then terrain there is edited live under Coord claims"});
        for (code, answer) in [(400, v150), (200, json!({"job": 7, "state": "done", "results": []}))] {
            let port = serve_once(code, answer);
            let b = crate::world::terrain::Range::parse("0_0_0").unwrap().boxes();
            match job(port, 1, "read", json!({"boxes": []}), Value::Null, &b, true) {
                Err(JobFail::Unavailable(e)) => {
                    assert!(e.contains("older than this gate") && e.contains(super::super::NO_TERRAIN_LAND) && e.contains("start gate serve again"), "{e}")
                }
                Err(JobFail::Failed(e, ran)) => panic!("{code}: failed ({ran}): {e}"),
                Ok(_) => panic!("{code}: ran"),
            }
        }
    }
}

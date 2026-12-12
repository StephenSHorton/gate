//! Terrain boxes in `gate land` (design `world.md` section 6, W7-land; `world::terrain` for the
//! files). A box lands whole: there is no voxel merge yet (W8).
//!
//! - **Pending:** a declared box whose `.vox` blob at main's tip isn't the one its stamp names,
//!   decided from git and the record alone ([`pending`]).
//! - **Plan** ([`plan`]), with the units and before the code push: every pending box is read in
//!   the shared place (the `.vox` uploaded only when its fingerprint is none of ours, base's or
//!   air's) and decided. Live holds ours: stamped, nothing written. Live holds the base (the
//!   `.vox` the last land delivered, from git): pasted. No stamp and live is air: pasted. Anything
//!   else refuses with the voxel count and bounds, and a refusal refuses the whole land, code
//!   included, unless `--partial`. `--replace terrain:<range>` pastes over what is there.
//! - **Write** ([`write`]), after code and units, under the land's lease: one job per
//!   [`BOXES_PER_JOB`] boxes; the plugin checks lease, slots and voxels, pastes and reads back
//!   in one step per box, waits the settle once and reads every box again (`contended` when
//!   it isn't ours any more).
//! - **Stamps** live in the landed record, `world.terrain.boxes.<x_y_z>` = [`BoxStamp`], patched
//!   in place ([`put`]): whatever else `world.terrain` holds passes through.
//! - **An older plugin or serve** refuses only the terrain ([`Plan::unavailable`]): code and
//!   units land, the land exits 2.

use super::cli::{fetch_blob, result_for, results, run_job};
use super::land::{world_dir_at, LandUnit};
use super::terrain::{box_changes, fp, parse_slots, selector, slot_agrees, slot_in, slot_words, BoxId, Decl, Slot, Vox, BOXES_PER_JOB, PREFIX};
use super::terrain_cli::SLOTS;
use crate::land::{git, Repo};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};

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

/// The record's terrain stamps. A box whose stamp doesn't read is `Err` (why), never taken for
/// one no land touched.
#[derive(Clone, Debug, Default)]
pub struct Stamps {
    pub boxes: BTreeMap<BoxId, Result<BoxStamp, String>>,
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
}

/// The terrain stamps in a landed record.
pub fn stamps_of(record: Option<&Value>) -> Stamps {
    let mut out = Stamps::default();
    let Some(t) = record.and_then(|r| r.pointer("/world/terrain")).filter(|t| !t.is_null()) else { return out };
    if !t.is_object() || !(t["boxes"].is_null() || t["boxes"].is_object()) {
        out.unreadable = Some("the landed record's world.terrain isn't one this gate can read".into());
        return out;
    }
    for (k, v) in t["boxes"].as_object().into_iter().flatten() {
        if let Ok(b) = BoxId::parse(k) {
            let s = serde_json::from_value::<BoxStamp>(v.clone()).map_err(|e| format!("its stamp in the landed record doesn't read ({e})"));
            out.boxes.insert(b, s);
        }
    }
    out
}

/// What a land (or an adopt) changes in the record's `world.terrain`.
#[derive(Clone, Debug, Default)]
pub struct Changes {
    /// Boxes to stamp, or to forget (None).
    pub boxes: BTreeMap<BoxId, Option<BoxStamp>>,
}

/// Patches `world.terrain` of a record: only what `c` names moves, the rest stays as read.
pub fn put(rec: &mut Value, c: &Changes) {
    if c.boxes.is_empty() {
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
    let boxes = object(&mut terrain["boxes"]);
    for (b, s) in &c.boxes {
        match s {
            Some(s) => boxes[b.name()] = json!(s),
            None => {
                boxes.as_object_mut().unwrap().remove(&b.name());
            }
        }
    }
    // nothing left: no empty objects in the record
    for (parent, key) in [("/world/terrain", "boxes"), ("/world", "terrain"), ("", "world")] {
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
}

/// Splits `--replace`. `terrain` is every declared box (unless a unit is called that),
/// `terrain:<range>` those; a box main doesn't declare is an error.
pub fn split_replace(given: Option<&[String]>, units: &[LandUnit], tip: Option<&Tip>) -> Result<Replace, String> {
    let Some(given) = given else { return Ok(Replace::default()) };
    let mut out = Replace::default();
    let mut ids = vec![];
    for g in given {
        let sel = if units.iter().any(|u| u.decl.id == *g) { None } else { selector(g) };
        let Some(sel) = sel else {
            ids.push(g.clone());
            continue;
        };
        let declared = tip.map(|t| t.boxes.as_slice()).unwrap_or_default();
        let wanted = match sel.map_err(|e| format!("--replace {g}: {e}"))? {
            None => declared.to_vec(),
            Some(r) => r.boxes(),
        };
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

/// The terrain this land has work for.
#[derive(Clone, Debug, Default)]
pub struct Pending {
    pub boxes: Vec<BoxId>,
}

impl Pending {
    pub fn is_empty(&self) -> bool {
        self.boxes.is_empty()
    }
}

/// Declared boxes never landed, with another `.vox` in main since, whose stamp doesn't read, or
/// named by `--replace`. No Studio asked.
pub fn pending(tip: Option<&Tip>, stamps: &Stamps, replace: &Replace) -> Pending {
    let Some(tip) = tip else { return Pending::default() };
    let landed = |b: &BoxId| matches!(stamps.get(*b), Some(Ok(s)) if tip.vox(*b) == Some(&s.vox));
    Pending { boxes: tip.boxes.iter().copied().filter(|b| replace.boxes.contains(b) || !landed(b)).collect() }
}

/// Stamps of boxes main doesn't declare any more: forgotten, like a unit's (the voxels stay in
/// the place). One stamped from a commit main doesn't contain (an adopt on a branch not merged
/// yet) is kept.
pub fn forgotten(repo: &Repo, main: &str, tip: Option<&Tip>, stamps: &Stamps) -> Changes {
    let mut c = Changes::default();
    for (b, s) in &stamps.boxes {
        let declared = tip.is_some_and(|t| t.boxes.contains(b));
        if let (false, Ok(s)) = (declared, s) {
            if repo.has_commit(&s.sha) && repo.descends(&s.sha, main).unwrap_or(false) {
                c.boxes.insert(*b, None);
            }
        }
    }
    c
}

/// Where a land's terrain part runs.
pub struct Ctx<'a> {
    pub port: u16,
    pub place: u64,
    pub repo: &'a Repo,
    pub tip: &'a Tip,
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
    /// Live already holds main's voxels: stamped, nothing written.
    Stamp,
    Refuse,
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
    d: Decision,
    v: Value,
}

/// The plan of a land's terrain: every pending box read and decided, nothing written.
pub struct Plan {
    items: Vec<Item>,
    /// The slot table the boxes are pasted under (what the place holds), for the plugin's check.
    live_slots: Vec<Slot>,
    /// The plugin or serve in the shared place can't land terrain: every box is refused with
    /// this, and it alone refuses nothing else of the land.
    pub unavailable: Option<String>,
}

impl Plan {
    /// Boxes that refuse the whole land (unless `--partial`).
    pub fn refused(&self) -> usize {
        if self.unavailable.is_some() {
            return 0;
        }
        self.items.iter().filter(|i| i.d == Decision::Refuse).count()
    }

    /// `{boxes: [{id, state, ...}]}` as planned (`planned`, `alreadyThere`, `refused`).
    pub fn json(&self) -> Value {
        json!({"boxes": self.items.iter().map(|i| i.v.clone()).collect::<Vec<_>>()})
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
    let mut plan = Plan { items: vec![], live_slots: vec![], unavailable: None };
    let mut fetched = false;
    let air = fp(&Vox::air().encode());
    for (k, chunk) in pending.boxes.chunks(BOXES_PER_JOB).enumerate() {
        let first = k == 0;
        if !first {
            (c.renew)()?;
        }
        // main's and the bases' voxels, one git run per chunk
        let ours = chunk.iter().filter_map(|b| c.tip.vox(*b).cloned());
        let bases = chunk.iter().filter_map(|b| stamps.get(*b)?.ok().map(|s| s.vox.clone()));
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
                have.extend(stamps.get(*b).and_then(Result::ok).and_then(|s| held.get(&s.vox)).map(|v| fp(v)));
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
                let refused = |b: &BoxId| Item { b: *b, vox: String::new(), rbxm: String::new(), fp: String::new(), uses: vec![], d: Decision::Refuse, v: json!({"id": b.name(), "state": "refused", "error": why}) };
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
            plan.live_slots = super::terrain::slots_of(&r["slots"]).map_err(|e| format!("the shared place's material slots: {e}; run gate plugin install there"))?;
        }
        for b in chunk {
            let id = b.name();
            let r = result_for(&rs, &id).cloned().unwrap_or(Value::Null);
            if let Some(e) = r["error"].as_str() {
                return Err(format!("reading terrain box {id} in the shared place: {e}"));
            }
            let up = if r["blob"] == true { Some(fetch_blob(c.port, job_id, &format!("{id}.vox"))?) } else { None };
            let live_fp = r["fp"].as_str().unwrap_or("");
            let item = decide(c, *b, (live_fp, up.as_deref()), stamps, &held, &plan.live_slots, &mut fetched).map_err(|e| format!("terrain box {id}: {e}"))?;
            plan.items.push(item);
        }
    }
    Ok(plan)
}

/// Decides one box from main's files, its stamp and what the shared place holds (`live`: its
/// fingerprint, and the `.vox` when it is none gate has). `held`: blobs read from git.
fn decide(c: &Ctx, b: BoxId, live: (&str, Option<&[u8]>), stamps: &Stamps, held: &HashMap<String, Vec<u8>>, live_slots: &[Slot], fetched: &mut bool) -> Result<Item, String> {
    let (live_fp, up) = live;
    let id = b.name();
    let stamp = stamps.get(b);
    let forced = c.replace.boxes.contains(&b);
    let mut it = Item { b, vox: String::new(), rbxm: String::new(), fp: String::new(), uses: vec![], d: Decision::Refuse, v: json!({"id": id}) };
    let refuse = |mut it: Item, why: String| {
        it.v["state"] = json!("refused");
        it.v["error"] = json!(why);
        Ok(it)
    };
    let (Some(vox), Some(rbxm)) = (c.tip.vox(b), c.tip.rbxm(b)) else {
        return refuse(it, format!("main declares terrain box {id} but doesn't have both {id}.vox and {id}.rbxm in {}: pull it in a copy (gate world pull terrain:{id}), commit, fast-forward main and land again", c.tip.dir));
    };
    (it.vox, it.rbxm) = (vox.clone(), rbxm.clone());
    it.v["vox"] = json!(vox);
    let ours_bytes = held.get(vox).ok_or_else(|| format!("git lacks main's {id}.vox ({})", short(vox)))?;
    let ours = match Vox::decode(ours_bytes) {
        Ok(v) => v,
        Err(e) => return refuse(it, format!("main's {id}.vox: {e}")),
    };
    it.fp = fp(ours_bytes);
    it.uses = ours.slots_used();
    if live_fp == it.fp {
        it.d = Decision::Stamp;
        it.v["state"] = json!("alreadyThere");
        return Ok(it);
    }
    let names = c.tip.slots.clone().unwrap_or_default();
    let base_bytes = stamp.as_ref().and_then(|s| s.as_ref().ok()).and_then(|s| held.get(&s.vox));
    // no upload: it is the base or air (the read was told gate has those)
    let live = match (up, base_bytes) {
        (Some(v), _) => Vox::decode(v).map_err(|e| format!("what the shared place sent: {e}"))?,
        (None, Some(v)) if fp(v) == live_fp => Vox::decode(v)?,
        _ => Vox::air(),
    };
    match (&stamp, forced) {
        (_, true) => {}
        (Some(Err(e)), _) => {
            return refuse(it, format!("terrain box {id}: {e}, so gate can't tell what the last land put there. gate land --replace terrain:{id} lands main's over it (with the person's yes)"));
        }
        (Some(Ok(s)), _) => {
            if let Err(e) = provenance(c.repo, &c.tip.sha, &s.sha, fetched) {
                return refuse(it, format!("terrain box {id} was {e}"));
            }
            let Some(bytes) = base_bytes else {
                return refuse(it, format!(
                    "the .vox terrain box {id} last landed from {} (blob {}) isn't in this clone, even after fetching the remotes, so gate can't tell whether someone painted there since. Fetch the commit that landed it, then land again",
                    short(&s.sha), short(&s.vox)
                ));
            };
            if fp(bytes) != live_fp {
                let base = Vox::decode(bytes).map_err(|e| format!("the .vox it last landed (blob {}): {e}", short(&s.vox)))?;
                let words = put_diff(&mut it.v, b, &base, &live, &names);
                return refuse(it, format!(
                    "terrain box {id} was changed in the shared place since it last landed (from {}): {words}. gate doesn't merge voxels, so ask who painted it. If main's is right: with their yes, gate land --replace terrain:{id}",
                    short(&s.sha)
                ));
            }
        }
        // no land of this repo put anything here
        (None, _) if !is_air(&live) => {
            let words = put_diff(&mut it.v, b, &Vox::air(), &live, &names);
            return refuse(it, format!(
                "terrain box {id} already holds terrain in the shared place that no land of this repo put there (no stamp in the place's landed record), and it isn't main's: {words}. gate land --replace terrain:{id} puts main's over it (with the person's yes)"
            ));
        }
        (None, _) => {}
    }
    if let Some(why) = it.uses.iter().find_map(|n| slot_refusal(c, &id, *n, live_slots)) {
        return refuse(it, why);
    }
    it.v["state"] = json!("planned");
    it.v["action"] = json!("paste");
    it.v["changes"] = json!(box_changes(b, Some(&live), &ours, &names));
    let landed = base_bytes.is_some_and(|v| fp(v) == live_fp);
    if forced && !landed && !is_air(&live) {
        it.v["overEdits"] = json!(true);
    }
    it.d = Decision::Paste { expect_fp: live_fp.to_string() };
    Ok(it)
}

/// Why a box can't be pasted because of material slot `n`, which it uses: a paste writes the
/// index whatever the slot holds, so the place's slot must be main's.
fn slot_refusal(c: &Ctx, id: &str, n: u8, live: &[Slot]) -> Option<String> {
    let ours = c.tip.slots.as_deref().and_then(|s| slot_in(s, n));
    if ours.is_none() {
        return Some(format!("terrain box {id} uses material slot {n}, which main's {}/slots.json doesn't define: take slots.json from the commit that has slot {n}, or set the slot in a copy and gate world pull terrain; commit, and land again", c.tip.dir));
    }
    let l = slot_in(live, n);
    (!slot_agrees(ours, l)).then(|| {
        format!(
            "terrain box {id} uses material slot {n}, which is {} in main's slots.json and {} in the shared place: its voxels would take the place's. Make the two agree (with the person's yes), then land again",
            slot_words(ours),
            slot_words(l)
        )
    })
}

/// What the terrain part did.
pub struct Outcome {
    /// `{boxes: [...]}`.
    pub v: Value,
    pub changes: Changes,
    /// 0, or 2 when a box was refused or not cleanly written, 1 with `error`.
    pub code: i32,
    pub error: Option<String>,
}

/// Whether a box's state in a land's report means it didn't land cleanly.
pub fn unclean(state: Option<&str>) -> bool {
    matches!(state, Some("refused" | "notApplied" | "unstamped" | "contended" | "unknown"))
}

/// A planned box that wasn't written, or may not have been.
fn fail(v: &mut Value, state: &str, why: String) {
    v["state"] = json!(state);
    v["error"] = json!(why);
    v.as_object_mut().unwrap().remove("action");
}

/// Writes what `plan` decided; refused boxes are left alone (the caller gets here with none, or
/// with `--partial`). `blocked`: why nothing may be written (an earlier part of the land failed).
pub fn write(c: &Ctx, plan: Plan, blocked: Option<String>) -> Outcome {
    let mut out = Outcome { v: Value::Null, changes: Changes::default(), code: 0, error: None };
    let Plan { mut items, live_slots, .. } = plan;
    for i in items.iter().filter(|i| i.d == Decision::Stamp) {
        out.changes.boxes.insert(i.b, Some(stamp(c, i, &i.fp)));
    }
    match blocked {
        Some(why) => items.iter_mut().filter(|i| matches!(i.d, Decision::Paste { .. })).for_each(|i| fail(&mut i.v, "notApplied", why.clone())),
        None => paste_all(c, &mut items, &live_slots, &mut out),
    }
    out.v = json!({"boxes": items.iter().map(|i| i.v.clone()).collect::<Vec<_>>()});
    if out.error.is_some() {
        out.code = 1;
    } else if items.iter().any(|i| unclean(i.v["state"].as_str())) {
        out.code = 2;
    }
    out
}

fn stamp(c: &Ctx, i: &Item, live: &str) -> BoxStamp {
    BoxStamp { vox: i.vox.clone(), rbxm: i.rbxm.clone(), sha: c.tip.sha.clone(), live: live.to_string() }
}

/// Pastes every box the plan wants pasted, a job per [`BOXES_PER_JOB`].
fn paste_all(c: &Ctx, items: &mut [Item], slots: &[Slot], out: &mut Outcome) {
    use base64::Engine;
    let names = c.tip.slots.clone().unwrap_or_default();
    let at: Vec<usize> = items.iter().enumerate().filter(|(_, i)| matches!(i.d, Decision::Paste { .. })).map(|(k, _)| k).collect();
    for group in at.chunks(BOXES_PER_JOB) {
        let ready = match &out.error {
            Some(e) => Err(format!("not tried, an earlier terrain job failed: {e}")),
            None => (c.renew)(),
        };
        let files = match ready.and_then(|()| blobs(c.repo, &group.iter().map(|k| items[*k].rbxm.as_str()).collect::<Vec<_>>())) {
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
            let Decision::Paste { expect_fp } = &i.d else { continue };
            let Some(bytes) = files.get(&i.rbxm) else {
                fail(&mut i.v, "notApplied", format!("git lacks main's {}.rbxm ({}); nothing of the box was written: fetch it and land again", i.b.name(), short(&i.rbxm)));
                continue;
            };
            let mut s = i.b.spec();
            s["expectFp"] = json!(expect_fp);
            s["oursFp"] = json!(i.fp);
            s["uses"] = json!(i.uses);
            specs.push(s);
            carried.insert(format!("{}.rbxm", i.b.name()), json!(base64::engine::general_purpose::STANDARD.encode(bytes)));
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
                    fail(&mut i.v, "unstamped", format!("{e}. The box was written but isn't stamped (its old stamp stays); land again: if it holds main's voxels it is just stamped"));
                } else {
                    fail(&mut i.v, "notApplied", e.to_string());
                }
                continue;
            }
            let after = r["fp"].as_str().unwrap_or("");
            if after == i.fp {
                i.v["state"] = json!("landed");
                i.v.as_object_mut().unwrap().remove("action");
                let s = stamp(c, i, after);
                out.changes.boxes.insert(i.b, Some(s));
                continue;
            }
            // the plugin read main's voxels back right after the paste: this came later
            let now = fetch_blob(c.port, job_id, &format!("{id}.vox")).ok().and_then(|v| Vox::decode(&v).ok());
            let ours = blobs(c.repo, &[i.vox.as_str()]).ok().and_then(|m| Vox::decode(m.get(&i.vox)?).ok());
            let words = match (ours, now) {
                (Some(o), Some(n)) => put_diff(&mut i.v, i.b, &o, &n, &names),
                _ => "what changed didn't arrive".into(),
            };
            fail(&mut i.v, "contended", format!(
                "terrain box {id} was pasted, then changed in the shared place before gate read it back ({words}): someone painted it while the land ran. It isn't stamped, so the next land refuses it with its voxels and bounds. Ask who painted it; gate land --replace terrain:{id} puts main's back (with their yes)"
            ));
        }
    }
}

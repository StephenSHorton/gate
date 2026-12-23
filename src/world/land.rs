//! `gate land`'s world part (design `docs/design/world.md` W4; W4a was its first slice, owned
//! units landed whole).
//!
//! Every unit declared in main's `world/units.json` lands when its file in `main` changed since
//! the last land (or it never landed), under the land's lease and record:
//!
//! - **Plan, then write** (Stephen's 12-04 decision). Every unit is read from the shared place
//!   and planned before anything is written, code included: [`plan_world`] runs before the code
//!   push, and any planned refusal refuses the whole land unless `--partial` (then the rest
//!   lands). [`write_world`] writes after the code push.
//! - **Per-property three-way** ([`super::merge`]): base is the file the last land delivered
//!   (its git blob is in the stamp), ours is main's file, live is what the shared place holds.
//!   What ours changed is written as compare-and-swap ops; a person's edit to another property is
//!   kept; the same property changed both ways refuses with three values. Instances keep their
//!   identity (inbound references, joints, selection). `--take-ours <unit>/<gid>.<prop>` settles
//!   one clash ours' way (the person's yes).
//! - **Whole-unit writes stay** where there is nothing to merge with: a unit that never landed
//!   and whose path is empty is inserted from main's exact bytes; `--replace [units]` puts main's
//!   file over the live unit whole (over a person's edits: their yes).
//! - **The stamp** (`record.world.units.<id>` = `{path, blob, fp, sha, refs}`) stays in the
//!   landed record, written under the lease in the land's one record compare-and-swap: `blob` is
//!   the merge base of the next land, `fp` the fingerprint of the unit right after this land
//!   (kept live edits included), `refs` the references out of it the place held. A unit not
//!   fully written (an op that failed, a value someone else's write replaced during the settle
//!   wait: `contended`) keeps its old stamp, so the next land merges again from the same base and
//!   refuses what really clashes.
//! - **Before writing**, the plugin checks the unit still serializes as the plan read it (no
//!   yield between that check and the ops); a unit changed meanwhile is read and planned once
//!   more, then written or refused.
//! - **References out of a unit** (`units/<id>.refs.json`) merge three ways too (base: the
//!   sidecar at the stamp's commit); instances a land inserts get theirs and their **joints across the unit's
//!   edge** (`units/<id>.joints.json`) back. References from elsewhere in the place into an
//!   instance a land deletes refuse it; into one it replaces, the plugin points them at the new
//!   instance. One that needs what another unit brings, when that one didn't go in, or only after
//!   it, is noted in the stamp ([`Left`]): the unit is `unfinished`, and the next land makes it.
//! - **A moved `ProceduralModel`** lands as a `pivot` op, only with a plugin that says it knows it
//!   (`features` in its read answer, [`PIVOT_FEATURE`]).
//! - **Child order:** a land puts main's child order back with `order` ops (`merge::plan_order`;
//!   a person's live reorder stays), only with a plugin that says it knows them
//!   ([`ORDER_FEATURE`]). An older one gets none: a unit with nothing else to write is refused
//!   (its stamp stays, so a later land puts the order back), else the land warns that the order
//!   under those parents wasn't applied, and a replaced or inserted instance stays last.
//! - **Scripts open in an editor:** the plugin writes nothing of a unit while a write would close
//!   someone's editor (a script main changed, one in what main deleted, any in a unit replaced
//!   whole), since half a unit in would read as a person's edits at the next land. Nor of a unit
//!   with a reference or joint to what such a unit brings. A plugin that doesn't look
//!   ([`OPEN_FEATURE`]) gets no merge that could close one: the unit is refused.
//! - **A `Generator` this land re-points:** an attribute removal on that model waits until the
//!   references are pointed ([`hold_removals`]; the old generator would put it back), and its
//!   result reaches the stamp, which `~written` was taken before.
//! - **Derived subtrees** (`GeneratedFolder` under `ProceduralModel`) never count.

use super::accessory::{attached, same_but_attached};
use super::cli::{apply_job, fetch_blob, freeze_words, op_words, result_for, results, run_job, Applied, JobError, Work, SCRIPT_CLASSES, WARN_BYTES, WARN_INSTANCES};
use super::diff::{change_keys, changes};
use super::files::{parse_joints, parse_refs, parse_units, Joint, OutRef, UnitDecl};
use super::merge::{merge_made, read_back, Conflict, Merge};
use super::tree::Tree;
use crate::land::{git, git_bytes, Repo};
use rbx_dom_weak::types::Variant;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashSet};

/// One unit's stamp in the landed record (`world.units.<id>`).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Stamp {
    /// Where it was landed (`Workspace.Map.Harbor`). A stamp for another path doesn't count.
    pub path: String,
    /// The git blob of `units/<id>.rbxm` that landed: the next land's merge base.
    pub blob: String,
    /// The unit's fingerprint as the shared Studio serialized it right after the land.
    pub fp: String,
    /// The commit it landed from.
    pub sha: String,
    /// The references out of the unit the place held right after the land (sorted; they
    /// serialize as nil). The reference merge's base when the clone lacks `sha`. None in a stamp
    /// from before they were kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refs: Option<Vec<OutRef>>,
    /// What of main's file for the unit the land couldn't put in. A gate from before this field
    /// writes the stamp back without it: then those stay as the place has them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left: Option<Left>,
    /// The unit's [`Tree::content_fp`] once Studio had settled what the land wrote (`fp` is from
    /// before that wait): what the world mirror reads later when nobody touched it. None when
    /// someone changed it meanwhile, and for a unit an older gate landed. In the record this and
    /// `live` sit beside the stamps ([`MirrorStamp`]).
    #[serde(skip)]
    pub settled: Option<String>,
    /// The live edits of people the unit held right after the land that main's file doesn't have
    /// (the ones a merge kept), as [`change_keys`]; `["*"]` when there are more than
    /// [`LIVE_KEYS`]. The world mirror reports the ones its branch didn't have yet as a person's.
    #[serde(skip)]
    pub live: Vec<String>,
}

/// The references and joints out of a unit a land had to leave as they were, because what they need
/// comes with a unit that didn't go in, or only after it. In the stamp, since the merge base must
/// say what the place holds: by main's sidecar alone an empty reference reads as one a person
/// cleared, and stays empty for good.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Left {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refs: Vec<LeftRef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub joints: Vec<LeftJoint>,
}

/// `instance` and `property` as an [`OutRef`]'s; `target`: what the place holds there (None: empty).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct LeftRef {
    pub instance: String,
    pub property: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
}

/// What the plugin tells a [`Joint`] by when it makes the missing ones.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct LeftJoint {
    pub parent: String,
    pub class: String,
    pub name: String,
}

impl Left {
    /// `refs`, a sidecar's, as the land that left these had to leave the place.
    fn held(left: Option<&Left>, mut refs: Vec<OutRef>) -> Vec<OutRef> {
        for l in left.map_or(&[][..], |l| &l.refs) {
            refs.retain(|r| !(r.instance == l.instance && r.property == l.property));
            if let Some(target) = &l.target {
                refs.push(OutRef { instance: l.instance.clone(), property: l.property.clone(), target: target.clone() });
            }
        }
        refs
    }

    fn joint(left: Option<&Left>, j: &Joint) -> bool {
        left.is_some_and(|l| l.joints.iter().any(|x| x.parent == j.parent && x.class == j.class && x.name == j.name))
    }

    /// `self`'s, over `was`'s where both have one.
    fn over(self, was: Option<Left>) -> Left {
        let mut all = was.unwrap_or_default();
        all.refs.retain(|r| !self.refs.iter().any(|x| x.instance == r.instance && x.property == r.property));
        all.refs.extend(self.refs);
        all.joints.retain(|j| !self.joints.contains(j));
        all.joints.extend(self.joints);
        all
    }
}

/// What the world mirror knows a stamped unit by (`world.mirror.<id>`): [`Stamp::settled`] and
/// [`Stamp::live`]. Beside `world.units`, not in it: a gate from before them (1.7.0) writes every
/// unit's stamp back without the fields it doesn't know, whatever it landed, and keeps the rest of
/// `world`.
#[derive(Serialize, Deserialize)]
struct MirrorStamp {
    /// The start of the `fp` of the stamp it belongs to: one an older gate wrote since has another.
    fp: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    settled: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    live: Vec<String>,
}

impl MirrorStamp {
    fn fp_of(fp: &str) -> String {
        fp.chars().take(16).collect()
    }

    /// `s`'s, when there is anything to keep.
    fn of(s: &Stamp) -> Option<MirrorStamp> {
        (s.settled.is_some() || !s.live.is_empty()).then(|| MirrorStamp { fp: MirrorStamp::fp_of(&s.fp), settled: s.settled.clone(), live: s.live.clone() })
    }
}

/// How many kept live edits a stamp names (the record is one attribute).
const LIVE_KEYS: usize = 40;

/// [`Stamp::live`]: the edits `by` people made since the last land (keys) that `landed` still
/// holds and main's file `ours` doesn't.
fn live_in(by: &BTreeSet<String>, ours: &Tree, landed: &Tree) -> Vec<String> {
    if by.is_empty() {
        return vec![];
    }
    let keys: Vec<String> = change_keys(ours, landed).intersection(by).cloned().collect();
    if keys.len() > LIVE_KEYS {
        return vec!["*".into()];
    }
    keys
}

/// What a plugin that takes `pivot` ops (a moved `ProceduralModel`, with what it generated) says
/// in `features` of a shared read's answer. It travels there rather than in `begin`'s features, so
/// a gate serve from before it needs no restart.
pub const PIVOT_FEATURE: &str = "pivot";

/// What a plugin that takes `order` ops (main's child order put back) says in `features` of a
/// shared read's answer, like [`PIVOT_FEATURE`]. An older plugin would fail the op, and with it
/// every land of the unit: it gets no `order` ops.
pub const ORDER_FEATURE: &str = "order";

/// What a plugin that writes nothing of a unit while that would close someone's script editor says
/// in `features` of a shared read's answer, like [`PIVOT_FEATURE`]. An older plugin doesn't look:
/// it gets no op that could ([`closes_editors`]).
pub const OPEN_FEATURE: &str = "openScripts";

pub type Stamps = BTreeMap<String, Stamp>;

/// The stamps in a landed record's text (`world.units`, with their [`MirrorStamp`]s); none when
/// absent or unreadable.
pub fn stamps_of(record: Option<&str>) -> Stamps {
    let Some(v) = record.and_then(|t| serde_json::from_str::<Value>(t).ok()) else { return Stamps::new() };
    let mut stamps: Stamps = v.pointer("/world/units").and_then(|u| Stamps::deserialize(u).ok()).unwrap_or_default();
    for (id, s) in stamps.iter_mut() {
        let m = v["world"]["mirror"].get(id).and_then(|m| MirrorStamp::deserialize(m).ok());
        if let Some(m) = m.filter(|m| m.fp == MirrorStamp::fp_of(&s.fp)) {
            (s.settled, s.live) = (m.settled, m.live);
        }
    }
    stamps
}

/// A declared unit as `main` has it.
#[derive(Clone, Debug)]
pub struct LandUnit {
    pub decl: UnitDecl,
    /// `units/<id>.rbxm`, relative to the repo's top.
    pub file: String,
    /// `units/<id>.refs.json`, relative to the repo's top (read at other commits too).
    pub refs_file: String,
    /// `units/<id>.joints.json`, relative to the repo's top (read at other commits too).
    pub joints_file: String,
    /// Its git blob at the tip; None when the tip has no such file.
    pub blob: Option<String>,
    pub refs: Vec<OutRef>,
    pub joints: Vec<Joint>,
}

/// `a/b` + `../c` -> `a/c` (git paths, `/`-separated).
fn join_rel(base: &str, rel: &str) -> String {
    let rel = rel.replace('\\', "/");
    let mut parts: Vec<&str> = base.split('/').filter(|p| !p.is_empty() && *p != ".").collect();
    for p in rel.split('/') {
        match p {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            p => parts.push(p),
        }
    }
    parts.join("/")
}

/// The world folder the project file `project_rel` names at `tip` (`gate.world`), relative to
/// the repo's top; None without one.
pub(super) fn world_dir_at(repo: &Repo, tip: &str, project_rel: &str) -> Option<String> {
    let text = git(&repo.here, &["show", &format!("{tip}:{project_rel}")]).ok()?;
    let v = serde_json::from_str::<Value>(&text).ok()?;
    let world = v.pointer("/gate/world").and_then(Value::as_str).filter(|s| !s.is_empty())?;
    let folder = project_rel.rsplit_once('/').map(|(a, _)| a).unwrap_or("");
    Some(join_rel(folder, world))
}

/// The declared units at `tip`, read from git (the project file `project_rel`, its `gate.world`
/// folder, `units.json`, the unit files and their sidecars). None declared: empty.
pub fn units_at(repo: &Repo, tip: &str, project_rel: &str) -> Result<Vec<LandUnit>, String> {
    let show = |path: &str| git(&repo.here, &["show", &format!("{tip}:{path}")]).ok();
    let Some(dir) = world_dir_at(repo, tip, project_rel) else { return Ok(vec![]) };
    let units_path = join_rel(&dir, "units.json");
    let Some(units) = show(&units_path) else { return Ok(vec![]) };
    let label = format!("{units_path} in {}", &tip[..tip.len().min(7)]);
    let mut out = vec![];
    for decl in parse_units(&units, &label)? {
        let file = join_rel(&dir, &format!("units/{}.rbxm", decl.id));
        let blob = git(&repo.here, &["rev-parse", "--verify", "--quiet", &format!("{tip}:{file}")]).ok().filter(|b| !b.is_empty());
        let refs_file = join_rel(&dir, &format!("units/{}.refs.json", decl.id));
        let refs = match show(&refs_file) {
            Some(t) => parse_refs(&t, &refs_file)?,
            None => vec![],
        };
        let joints_path = join_rel(&dir, &format!("units/{}.joints.json", decl.id));
        let joints = match show(&joints_path) {
            Some(t) => parse_joints(&t, &joints_path)?,
            None => vec![],
        };
        out.push(LandUnit { decl, file, refs_file, joints_file: joints_path, blob, refs, joints });
    }
    Ok(out)
}

/// Whether `--replace` names `id` (no names: every unit).
fn forced(replace: Option<&[String]>, id: &str) -> bool {
    replace.is_some_and(|r| r.is_empty() || r.iter().any(|x| x == id))
}

/// `--replace` names that aren't declared units at the tip, as an error that says what to do.
pub fn check_replace(units: &[LandUnit], replace: Option<&[String]>) -> Result<(), String> {
    let bad: Vec<&String> = replace.unwrap_or_default().iter().filter(|r| !units.iter().any(|o| &o.decl.id == *r)).collect();
    if bad.is_empty() {
        return Ok(());
    }
    let names: Vec<&str> = units.iter().map(|o| o.decl.id.as_str()).collect();
    Err(format!(
        "--replace {}: not a unit in main's world/units.json (units: {}). Name unit ids, or --replace alone for all of them",
        bad.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(","),
        if names.is_empty() { "none".to_string() } else { names.join(", ") }
    ))
}

/// `--take-ours` entries: `<unit>/<gid>.<prop>` (`.@<attr>` for an attribute, `.Tags`, `.Name`,
/// `.Parent`, or a reference out of the unit by its property) or `<unit>/<gid>` for every clash
/// of that instance. Returns `(unit, gid, key)` with key `*` for the whole instance.
pub fn parse_take(list: &[String], units: &[LandUnit]) -> Result<Vec<(String, String, String)>, String> {
    let mut out = vec![];
    for t in list {
        if t.starts_with("terrain:") && !units.iter().any(|u| t.split_once('/').is_some_and(|(id, _)| id == u.decl.id)) {
            return Err(format!("--take-ours {t:?}: for terrain give terrain:<box> (main's voxels where both sides changed the same voxel, with the person's yes), or --replace terrain:<box> to land main's whole box"));
        }
        let bad = || format!("--take-ours {t:?}: give <unit>/<GateId>.<property> (or <unit>/<GateId> for every clash of that instance), as the refusal names them");
        let (unit, rest) = t.split_once('/').ok_or_else(bad)?;
        if !units.iter().any(|u| u.decl.id == unit) {
            return Err(format!("--take-ours {t:?}: {unit} isn't a unit in main's world/units.json"));
        }
        let (g, key) = match rest.split_once('.') {
            Some((g, k)) if !k.is_empty() => (g, k),
            Some(_) => return Err(bad()),
            None => (rest, "*"),
        };
        if g.is_empty() {
            return Err(bad());
        }
        out.push((unit.to_string(), g.to_string(), key.to_string()));
    }
    Ok(out)
}

/// A unit's references sidecar at `sha` (empty when it has none there).
fn refs_at(repo: &Repo, sha: &str, file: &str) -> Vec<OutRef> {
    git(&repo.here, &["show", &format!("{sha}:{file}")]).ok().and_then(|t| parse_refs(&t, file).ok()).unwrap_or_default()
}

/// The file unit `id` landed from, at its stamp's commit: this project's, else (the project file
/// moved since, or another project of this repo landed it) the only one. And its references
/// sidecar, when one stands beside it.
fn landed_file(repo: &Repo, project_rel: &str, id: &str, stamp: &Stamp) -> Option<(String, Option<String>)> {
    if !crate::land::is_sha(&stamp.sha) {
        return None;
    }
    let list = git(&repo.here, &["ls-tree", "-r", "-z", "--full-tree", &stamp.sha]).ok()?;
    let files: Vec<(&str, &str)> = list.split('\0').filter_map(|l| l.split_once('\t')).filter_map(|(entry, path)| Some((path, entry.rsplit(' ').next()?))).collect();
    let name = format!("units/{id}.rbxm");
    let landed: Vec<&str> = files.iter().filter(|(p, blob)| *blob == stamp.blob && (*p == name || p.ends_with(&format!("/{name}")))).map(|(p, _)| *p).collect();
    let own = world_dir_at(repo, &stamp.sha, project_rel).map(|dir| join_rel(&dir, &name));
    let file = landed.iter().find(|p| Some(**p) == own.as_deref()).or(landed.first().filter(|_| landed.len() == 1))?;
    let refs = format!("{}refs.json", file.strip_suffix("rbxm")?);
    Some((file.to_string(), files.iter().any(|(p, _)| *p == refs).then_some(refs)))
}

/// The references out of unit `id` as Git has them at the commit it landed from, but for those the
/// land had to leave ([`Left`]), sorted (no sidecar beside its file: none). None when this clone
/// can't say. The stamp's own list won't do: it is what the place held after the land, with a
/// reference a person had pointed elsewhere.
pub(super) fn landed_refs(repo: &Repo, project_rel: &str, id: &str, stamp: &Stamp) -> Option<Vec<OutRef>> {
    let Some(refs) = landed_file(repo, project_rel, id, stamp)?.1 else { return Some(vec![]) };
    let text = git(&repo.here, &["show", &format!("{}:{refs}", stamp.sha)]).ok()?;
    parse_refs(&text, &refs).ok().map(|list| sorted(Left::held(stamp.left.as_ref(), list)))
}

/// The `units.json` of another project of this repo that has unit `id` at `tip`, when that
/// project's file is the one that landed: main never dropped the unit, this project just isn't its.
pub fn declared_elsewhere(repo: &Repo, tip: &str, project_rel: &str, id: &str, stamp: &Stamp) -> Option<String> {
    let (file, _) = landed_file(repo, project_rel, id, stamp)?;
    let list = format!("{}units.json", file.strip_suffix(&format!("units/{id}.rbxm"))?);
    if world_dir_at(repo, tip, project_rel).is_some_and(|dir| join_rel(&dir, "units.json") == list) {
        return None;
    }
    let text = git(&repo.here, &["show", &format!("{tip}:{list}")]).ok()?;
    // (only its ids: whatever else is wrong with that list, it still has the unit)
    serde_json::from_str::<Vec<Value>>(&text).ok()?.iter().any(|u| u["id"] == id).then_some(list)
}

/// A unit's joints sidecar at `sha` (empty when it has none there).
fn joints_at(repo: &Repo, sha: &str, file: &str) -> Vec<Joint> {
    git(&repo.here, &["show", &format!("{sha}:{file}")]).ok().and_then(|t| parse_joints(&t, file).ok()).unwrap_or_default()
}

/// The units this land has work for: never landed, a new file, path, references or joints
/// sidecar since the last land, something that land had to leave ([`Left`]), or named by
/// `--replace`.
pub fn pending<'a>(units: &'a [LandUnit], stamps: &Stamps, replace: Option<&[String]>, repo: Option<&Repo>) -> Vec<&'a LandUnit> {
    units
        .iter()
        .filter(|o| forced(replace, &o.decl.id) || stamps.get(&o.decl.id).is_none_or(|s| s.left.is_some() || moved_since(o, s, repo)))
        .collect()
}

/// Whether main has another file, path, references or joints for unit `o` than the ones stamp `s`
/// is for (the sidecars compared at the stamp's commit, when `repo` has it).
fn moved_since(o: &LandUnit, s: &Stamp, repo: Option<&Repo>) -> bool {
    s.path != o.decl.path
        || o.blob.as_deref() != Some(s.blob.as_str())
        || repo.filter(|r| r.has_commit(&s.sha)).is_some_and(|r| {
            sorted(refs_at(r, &s.sha, &o.refs_file)) != sorted(o.refs.clone()) || joints_at(r, &s.sha, &o.joints_file) != o.joints
        })
}

/// Where a land's world part runs.
pub struct LandCtx<'a> {
    pub port: u16,
    pub place: u64,
    pub repo: &'a Repo,
    pub tip: &'a str,
    /// The commit whose code the place holds (the last land's).
    pub landed: Option<&'a str>,
    pub dry_run: bool,
    pub replace: Option<&'a [String]>,
    /// `--take-ours`, parsed (`parse_take`).
    pub take: &'a [(String, String, String)],
    /// Seconds the plugin waits after writing before it reads the land back (Layer 2's settle).
    pub settle: f64,
    /// `gate land --force`: units holding content that isn't uploaded (Object/Opaque) land
    /// anyway, with a warning (the person's yes), instead of being refused.
    pub force: bool,
}

/// What the world part did: one JSON object per unit, the stamps to record (all of them, the
/// untouched ones carried over), warnings, and the exit code it asks for (0, or 2 when a unit
/// was refused or not applied, 1 with `error`).
pub struct Outcome {
    /// A world job that gave no report (the units say which: `unknown` or `notApplied`).
    pub error: Option<String>,
    pub units: Vec<Value>,
    pub stamps: Stamps,
    pub warnings: Vec<String>,
    pub code: i32,
}

fn short(s: &str) -> &str {
    &s[..s.len().min(7)]
}

pub(super) fn texts(list: &[Value]) -> Vec<String> {
    list.iter().filter_map(|c| c["text"].as_str().map(String::from)).collect()
}

/// A live unit as a read job found it.
struct Live {
    r: Value,
    bytes: Option<Vec<u8>>,
    refs: Option<Vec<OutRef>>,
    /// References from outside the unit into instances the plan takes away (asked for).
    inbound: Vec<Value>,
}

/// What one pending unit becomes.
enum Decision {
    Insert,
    Replace { expect_fp: String, over_edits: bool },
    /// Live already holds what main wants: stamp it, write nothing.
    /// `settled` and `live`: as the stamp's ([`Stamp`]).
    AlreadyThere { fp: String, refs: Option<Vec<OutRef>>, kept: Vec<String>, settled: String, live: Vec<String> },
    /// A person deleted the unit, and only what the last land had to leave in it made it wait:
    /// nothing to finish.
    Deleted,
    Merge(Box<Merged>),
    Refuse { error: String, changes: Vec<String>, conflicts: Vec<Conflict> },
}

struct Merged {
    m: Merge,
    /// The plugin's fingerprint of the serialization the plan read.
    expect_fp: String,
    /// References out of the unit to point or clear ([`merge_refs`]).
    refs: Vec<Value>,
    /// Joints to make again (their parent is inserted, or the last land had to leave them).
    joints: Vec<Joint>,
    /// What of `refs` and `joints` the last land had to leave, in words.
    finishes: Vec<String>,
    /// What people changed live since the last land ([`change_keys`]).
    live: BTreeSet<String>,
    /// What the land says about this unit, written or not (a dry run too).
    warnings: Vec<String>,
}

/// What changed in the outside references, `was` -> `now`, in words (empty: none). `name` words
/// the instance that holds one ([`OutRef::instance`]).
pub(super) fn ref_changes(was: &[OutRef], now: &[OutRef], name: impl Fn(&str) -> String) -> Vec<String> {
    let key = |r: &OutRef| (r.instance.clone(), r.property.clone());
    let mut keys: Vec<(String, String)> = was.iter().chain(now).map(key).collect();
    keys.sort();
    keys.dedup();
    let target = |list: &[OutRef], k: &(String, String)| list.iter().find(|r| key(r) == *k).map(|r| r.target.clone()).unwrap_or_else(|| "(empty)".into());
    keys.iter()
        .filter_map(|k| {
            let (a, b) = (target(was, k), target(now, k));
            (a != b).then(|| format!("reference {}.{}: {a} -> {b}", name(&k.0), k.1))
        })
        .collect()
}

/// The first gate whose lands merge world units (W4). An older one (W4a, 0.5.0) lands a unit
/// whole when its fingerprint equals the stamp's, which after a merge includes the live edits
/// the merge kept, and drops other units' stamps and the joints sidecar.
pub const MERGE_GATE: &str = "0.6.0";

/// A land's warning when world units land into a place whose `GateMinGate` still lets a gate
/// from before [`MERGE_GATE`] land there (None when it doesn't, or the place has none: the
/// land warns about that already).
pub fn min_gate_warning(place: u64, min: Option<&str>) -> Option<String> {
    let floor = crate::record::parse_version(MERGE_GATE)?;
    let m = min?;
    let below = crate::record::parse_version(m).is_some_and(|v| v < floor);
    below.then(|| {
        format!(
            "place {place}'s GateMinGate is {m}, so a gate older than {MERGE_GATE} can still land world units there: it lands a unit whole over the live edits a merge kept, and drops the other units' stamps. Once every PC that lands into it runs gate {MERGE_GATE} or later, land once with --min-gate {MERGE_GATE}"
        )
    })
}

/// The first gate that keeps a landed record's fields it doesn't know (`world.terrain` from the
/// terrain lands, W7b, and anything else a newer gate adds): an older one rebuilds the record
/// from scratch on every land and drops them, so a place holding terrain stamps wants
/// `GateMinGate` at least this.
pub const TERRAIN_GATE: &str = "1.4.0";

/// A land's warning when the place's record holds terrain stamps (`world.terrain`) and its
/// `GateMinGate` (`min`: the place's, or `--min-gate`'s) still lets a gate from before
/// [`TERRAIN_GATE`] land there, which would drop them. None when it doesn't, the record has no
/// terrain, or the place has no `GateMinGate` (the land warns about that already).
pub fn terrain_gate_warning(place: u64, record: Option<&Value>, min: Option<&str>) -> Option<String> {
    let has_terrain = record.and_then(|r| r.pointer("/world/terrain")).is_some_and(|t| !t.is_null());
    if !has_terrain {
        return None;
    }
    let floor = crate::record::parse_version(TERRAIN_GATE)?;
    let m = min?;
    let below = crate::record::parse_version(m).is_some_and(|v| v < floor);
    below.then(|| {
        format!(
            "place {place}'s landed record holds terrain stamps (world.terrain) and its GateMinGate is {m}, so a gate older than {TERRAIN_GATE} can still land there: it rewrites the record without them, and the next terrain land finds every box unstamped. Once every PC that lands into it runs gate {TERRAIN_GATE} or later, land once with --min-gate {TERRAIN_GATE}"
        )
    })
}

/// The plan's warning for a merge that keeps live edits (`kept`) main's file never had: the
/// place ends up holding a combination nobody ran in a copy (design 9, "Untested merge"). Said
/// by the plan, so a dry run shows it before anything is written.
pub(crate) fn untested_merge_warning(id: &str, kept: &[String]) -> Option<String> {
    (!kept.is_empty()).then(|| {
        format!(
            "{id}: lands merged with {} live edit(s) your copy didn't have (under kept): a combination nobody tested in a copy. Once it lands, re-test it in a fresh copy (or land as is)",
            kept.len()
        )
    })
}

/// The top-level keys of a landed record a land writes. [`next_record`] sets those it is given
/// and removes the rest of these; every other key, and every key of `world` but `units` and
/// `mirror`, is
/// carried over from the record as read (a newer gate's, kept for it).
pub const LAND_OWNS: &[&str] = &["sha", "prev", "branch", "by", "gate", "landId", "project", "roots", "rootMounts"];

/// The record a land writes: the record as read (`read`; none or not an object: empty), with
/// the keys of [`LAND_OWNS`] set from `owned` (or removed when `owned` lacks them),
/// `world.units` and `world.mirror` set to `stamps` (removed when empty, and `world` with it when nothing else is
/// left in it), and `at` left for the plugin to stamp. Unknown keys pass through untouched.
pub fn next_record(read: Option<&Value>, owned: &Value, stamps: &Stamps) -> Value {
    let mut rec = read.filter(|v| v.is_object()).cloned().unwrap_or_else(|| json!({}));
    let o = rec.as_object_mut().expect("an object");
    o.remove("at");
    for k in LAND_OWNS {
        match owned.get(*k) {
            Some(v) => o.insert((*k).to_string(), v.clone()),
            None => o.remove(*k),
        };
    }
    if stamps.is_empty() {
        if let Some(w) = o.get_mut("world").and_then(Value::as_object_mut) {
            w.remove("units");
            w.remove("mirror");
            if w.is_empty() {
                o.remove("world");
            }
        }
    } else {
        put_in_world(&mut rec, "units", |u| *u = json!(stamps));
        let mirror: BTreeMap<&String, MirrorStamp> = stamps.iter().filter_map(|(id, s)| Some((id, MirrorStamp::of(s)?))).collect();
        if mirror.is_empty() {
            rec["world"].as_object_mut().expect("an object").remove("mirror");
        } else {
            put_in_world(&mut rec, "mirror", |m| *m = json!(mirror));
        }
    }
    rec
}

/// Sets `world.units.<id>` (and `world.mirror.<id>`) in a record (`adopt --shared`), making `world` and `units` when they
/// are missing and keeping everything else.
pub fn put_stamp(rec: &mut Value, id: &str, stamp: &Stamp) {
    put_in_world(rec, "units", |u| u[id] = json!(stamp));
    if let Some(m) = MirrorStamp::of(stamp) {
        put_in_world(rec, "mirror", |v| v[id] = json!(m));
    }
}

fn put_in_world(rec: &mut Value, key: &str, f: impl FnOnce(&mut Value)) {
    if !rec["world"].is_object() {
        rec["world"] = json!({});
    }
    if !rec["world"][key].is_object() {
        rec["world"][key] = json!({});
    }
    f(&mut rec["world"][key]);
}

/// The land's warning for a merge the write re-read and decided again (someone changed the unit
/// between the plan's read and the write) whose live edits (`kept`) differ from what the plan
/// warned about (`planned`): the plan's untested-merge words don't name what landed.
pub(crate) fn retried_merge_warning(id: &str, planned: &[String], kept: &[String]) -> Option<String> {
    (!kept.is_empty() && kept != planned).then(|| {
        format!(
            "{id}: landed merged with {} live edit(s) your copy didn't have (under kept; the plan said {}, someone edited it while the land ran): a combination nobody tested in a copy. Re-test it in a fresh copy",
            kept.len(),
            planned.len()
        )
    })
}

/// The plan's warning for a unit big enough that serializing it (the land's read, its write and
/// read-back) freezes the shared Studio (the pull's thresholds, design 3.2).
pub(crate) fn size_warning(id: &str, instances: usize, bytes: usize) -> Option<String> {
    (instances > WARN_INSTANCES || bytes > WARN_BYTES).then(|| {
        let freeze = freeze_words(instances).replace("a Studio", "the shared Studio");
        format!("{id}: unit is {instances} instances, {bytes} bytes: {freeze} while the land reads and writes it; split it into smaller units (in a copy) before landing it again")
    })
}

/// The plan's warning for `PackageLink`s in main's file of a unit: whether a package survives
/// a land's serialize and write is unproven (world.md spike W-S7).
pub(crate) fn package_link_warning(id: &str, tree: &Tree) -> Option<String> {
    let at: Vec<String> = tree.nodes.iter().enumerate().filter(|(_, n)| n.class == "PackageLink").map(|(i, n)| n.parent.map_or_else(|| tree.path(i), |p| tree.path(p))).collect();
    if at.is_empty() {
        return None;
    }
    let mut list = at.iter().take(10).cloned().collect::<Vec<_>>().join(", ");
    if at.len() > 10 {
        list.push_str(&format!(" and {} more", at.len() - 10));
    }
    Some(format!(
        "{id}: holds a package (PackageLink under {list}): the package may not survive a land (unproven, world.md spike W-S7). After the land, check in the shared Studio that it is still a package; if not, keep packages out of units"
    ))
}

/// The land's check for content that isn't an uploaded asset (design world.md 9 and 10): a unit
/// holding Object or Opaque `Content` (an `EditableMesh`, an `EditableImage`, a
/// `CreateDataModelContentAsync` handle) would land empty in every other Studio. Refused
/// (`Err`, the words) unless `force`, which lands it with a warning (`Ok(Some)`).
pub fn local_content_check(id: &str, tree: &Tree, force: bool) -> Result<Option<String>, String> {
    if tree.local_content.is_empty() {
        return Ok(None);
    }
    let what = super::tree::local_words(&tree.local_content);
    if force {
        return Ok(Some(format!(
            "{id}: --force lands content that isn't uploaded ({what}): no other Studio can load it, so the shared place shows those meshes or images empty until someone uploads them (gate world assets in a copy, pull, commit, land)"
        )));
    }
    // what `gate world assets` can't upload needs an asset id set by hand
    let hand: Vec<_> = tree.local_content.iter().filter(|c| !super::assets::uploads(&c.class, &c.prop)).cloned().collect();
    let mut how = vec![];
    if hand.len() < tree.local_content.len() {
        how.push(format!("Upload it first: gate world assets {id} in a copy (it uploads, swaps in the asset ids and pulls)"));
    }
    if !hand.is_empty() {
        how.push(format!("gate world assets doesn't upload {}: upload that yourself, set the property to its asset id in a copy and gate world pull {id}", super::tree::local_words(&hand)));
    }
    Err(format!(
        "unit {id} holds content that isn't uploaded ({what}): no other Studio can load it, so it would land empty. {}. Then commit, fast-forward main and land again; --force lands it as it is (the person's yes)",
        how.join(". ")
    ))
}

fn local_json(tree: &Tree) -> Vec<Value> {
    tree.local_content.iter().map(|c| json!({"path": c.path, "class": c.class, "property": c.prop, "kind": super::rbxm::content_kind_name(c.kind)})).collect()
}

/// `world/assets.json`'s asset ids at `tip` (the world folder is the unit file's grandparent);
/// none when it has none or it doesn't read.
fn assets_at(repo: &Repo, tip: &str, unit_file: &str) -> BTreeSet<u64> {
    let Some(path) = assets_path(unit_file) else { return BTreeSet::new() };
    git(&repo.here, &["show", &format!("{tip}:{path}")]).ok().and_then(|t| super::assets::AssetsFile::parse(&t, &path).ok()).map(|f| f.ids()).unwrap_or_default()
}

/// `assets.json`'s repo path beside the `units/` folder of `unit_file` (`world/units/hut.rbxm`;
/// `units/hut.rbxm` when the world folder is the repo root).
fn assets_path(unit_file: &str) -> Option<String> {
    match unit_file.rsplit_once("/units/") {
        Some((dir, _)) => Some(format!("{dir}/assets.json")),
        None => unit_file.starts_with("units/").then(|| "assets.json".to_string()),
    }
}

/// The warning for asset ids in `mine` that none of `known` holds.
pub(crate) fn new_asset_warning(id: &str, mine: &BTreeSet<u64>, known: &[&BTreeSet<u64>]) -> Option<String> {
    let new: Vec<String> = mine.iter().filter(|a| !known.iter().any(|k| k.contains(a))).map(u64::to_string).collect();
    if new.is_empty() {
        return None;
    }
    let mut list = new.iter().take(10).cloned().collect::<Vec<_>>().join(", ");
    if new.len() > 10 {
        list.push_str(&format!(" and {} more", new.len() - 10));
    }
    Some(format!(
        "{id}: new asset ids: {list} (in neither the shared place's unit, the last land's file nor world/assets.json). gate can't check who may load them: make sure the experience's owner can (its own or a group upload, or a public Creator Store asset), or the shared place shows them empty"
    ))
}

/// A reference clash: `(instance, property, base, ours, live)` (None: empty).
type RefClash = (String, String, Option<String>, Option<String>, Option<String>);

/// The three-way merge of a unit's references out of it (`instance`, `property` -> target path;
/// base: the sidecar the last land delivered, ours: main's, live: what the shared place holds).
/// Returns what the plugin points (`{instance, property, target}`; no `target` clears it) and
/// the clashes.
///
/// - An instance this land **inserts** gets ours' references (it comes with none).
/// - One it **replaces** comes with none either, so every reference it should hold is pointed
///   again: live's when ours left it as base had it (a person's edit, kept), ours' when live did,
///   else a clash (`--take-ours` takes ours').
/// - Any other: only what ours changed is written, as a compare-and-swap: `check` with `expect`
///   (live's target the plan read; none: it must be empty), so a person re-pointing it while the
///   land runs is never overwritten (the plugin reports it, `refsContended`). A reference main
///   removed is cleared the same way.
pub(crate) fn merge_refs(base: &[OutRef], ours: &[OutRef], live: &[OutRef], inserted: &HashSet<String>, replaced: &HashSet<String>, take: &dyn Fn(&str, &str) -> bool) -> (Vec<Value>, Vec<RefClash>) {
    let target = |list: &[OutRef], inst: &str, prop: &str| list.iter().find(|r| r.instance == inst && r.property == prop).map(|r| r.target.clone());
    let mut keys: BTreeSet<(String, String)> = BTreeSet::new();
    for r in base.iter().chain(ours).chain(live) {
        keys.insert((r.instance.clone(), r.property.clone()));
    }
    let mut point = vec![];
    let mut clashes = vec![];
    let to = |inst: &str, prop: &str, t: &Option<String>| {
        let mut v = json!({"instance": inst, "property": prop});
        if let Some(t) = t {
            v["target"] = json!(t);
        }
        v
    };
    for (inst, prop) in &keys {
        let (b, our, l) = (target(base, inst, prop), target(ours, inst, prop), target(live, inst, prop));
        let taken = take(inst, prop) || take(inst, "*");
        if inserted.contains(inst) {
            if our.is_some() {
                point.push(to(inst, prop, &our));
            }
            continue;
        }
        if replaced.contains(inst) {
            let keep = if our == l || l == b || taken {
                our.clone()
            } else if our == b {
                l.clone()
            } else {
                clashes.push((inst.clone(), prop.clone(), b, our, l));
                continue;
            };
            if keep.is_some() {
                point.push(to(inst, prop, &keep));
            }
            continue;
        }
        if our == l || our == b {
            continue;
        }
        if l != b && !taken {
            clashes.push((inst.clone(), prop.clone(), b, our, l));
            continue;
        }
        let mut v = to(inst, prop, &our);
        v["check"] = json!(true);
        if let Some(l) = &l {
            v["expect"] = json!(l);
        }
        point.push(v);
    }
    (point, clashes)
}

fn land_refs(m: &Merge, [base, ours, live]: [&[OutRef]; 3], inserted: &HashSet<String>, replaced: &HashSet<String>, take: &dyn Fn(&str, &str) -> bool) -> (Vec<Value>, Vec<RefClash>) {
    // The plugin deletes before pointing refs. Still detect a live re-point as a conflict,
    // but never send a clear for a holder the same plan destroys.
    let (mut point, clashes) = merge_refs(base, ours, live, inserted, replaced, take);
    point.retain(|r| r.get("target").is_some() || !r["instance"].as_str().is_some_and(|g| m.deleted.contains(g)));
    (point, clashes)
}

fn sorted(mut v: Vec<OutRef>) -> Vec<OutRef> {
    v.sort();
    v.dedup();
    v
}

/// Reads `list` (units, and for each the `GateId`s to scan inbound references to) in the shared
/// place: one read job.
fn read_units(c: &LandCtx, list: &[(&LandUnit, Vec<String>)]) -> Result<BTreeMap<String, Live>, String> {
    let mut out = BTreeMap::new();
    if list.is_empty() {
        return Ok(out);
    }
    let mut body = json!({"place": c.place, "shared": true, "gate": env!("CARGO_PKG_VERSION"), "kind": "read"});
    body["units"] = json!(list.iter().map(|(o, inb)| json!({"id": o.decl.id, "path": o.decl.path, "inbound": inb})).collect::<Vec<_>>());
    let report = run_job(c.port, &body)?;
    let job = report["job"].as_u64().unwrap_or(0);
    let rs = results(&report);
    for (o, _) in list {
        let r = result_for(&rs, &o.decl.id).cloned().unwrap_or(json!({"error": "the plugin didn't report this unit"}));
        if let Some(e) = r["error"].as_str() {
            return Err(format!("reading unit {} in the shared place: {e}", o.decl.id));
        }
        let bytes = if r["found"] == true { Some(fetch_blob(c.port, job, &o.decl.id)?) } else { None };
        let refs: Option<Vec<OutRef>> = r.get("refs").filter(|v| v.is_array()).and_then(|v| serde_json::from_value(v.clone()).ok()).map(sorted);
        let inbound = r["inbound"].as_array().cloned().unwrap_or_default();
        out.insert(o.decl.id.clone(), Live { r, bytes, refs, inbound });
    }
    Ok(out)
}

/// The file `blob` from git, fetching the remotes once when the clone lacks it.
fn blob_bytes(repo: &Repo, blob: &str, fetched: &mut bool) -> Option<Vec<u8>> {
    if let Ok(b) = git_bytes(&repo.here, &["cat-file", "blob", blob]) {
        return Some(b);
    }
    if !*fetched {
        *fetched = true;
        let _ = crate::land::fetch_remotes(&repo.here);
        return git_bytes(&repo.here, &["cat-file", "blob", blob]).ok();
    }
    None
}

/// The one file of the module `target`'s name in the repo at `sha`, with its text (the place's path
/// names the built file, not its source).
fn module_source(repo: &Repo, sha: &str, target: &str) -> Option<(String, String)> {
    let module = target.rsplit('.').next().unwrap_or(target);
    let all = git(&repo.here, &["ls-tree", "-r", "-z", "--name-only", "--full-tree", sha]).ok()?;
    let mut files = all.split('\0').filter(|f| {
        let name = f.rsplit('/').next().unwrap_or(f);
        name.strip_prefix(module).is_some_and(|ext| matches!(ext, ".ts" | ".tsx" | ".lua" | ".luau"))
    });
    let file = files.next().filter(|_| files.next().is_none())?.to_string();
    let text = git(&repo.here, &["show", &format!("{sha}:{file}")]).ok()?;
    Some((file, text))
}

/// Whether a `ProceduralModel`'s generator made `attr` come (`now`: its value in the place) or go,
/// by its source at the unit's last land (`was`) and at the last land of code (`landed`): gone when
/// only the older source says the name, new when only the newer one does, with that value. Unsure
/// is no: then it counts as a person's edit, as any other change.
fn generator_did(sources: [&Option<(String, String)>; 2], attr: &str, now: Option<&Variant>) -> bool {
    let [Some((f0, old)), Some((f1, new))] = sources else { return false };
    if f0 != f1 {
        return false;
    }
    let lua = f0.ends_with(".lua") || f0.ends_with(".luau");
    match now {
        None => says(old, attr, lua).next().is_some() && says(new, attr, lua).next().is_none(),
        Some(v) => says(old, attr, lua).next().is_none() && gives(new, attr, v, lua),
    }
}

/// [`generator_did`] for the module `target`: its source at the unit's last land (`was`) against
/// the one at any of `code`, the commits whose code the place may hold.
pub(super) fn generator_made(repo: &Repo, was: &str, code: &[&str], target: &str, attr: &str, now: Option<&Variant>) -> bool {
    let old = module_source(repo, was, target);
    code.iter().any(|sha| generator_did([&old, &module_source(repo, sha, target)], attr, now))
}

/// What follows each mention of the name `word` in `source` (Luau when `lua`, else TypeScript),
/// outside comments (`// - Width: how wide` is no value). Mentions in strings still count.
fn says<'a>(source: &'a str, word: &'a str, lua: bool) -> impl Iterator<Item = &'a str> {
    let part = |c: char| c.is_alphanumeric() || c == '_';
    let comments = comments(source, lua);
    source.match_indices(word).filter_map(move |(i, _)| {
        let rest = &source[i + word.len()..];
        (!source[..i].ends_with(part) && !rest.starts_with(part) && !comments.iter().any(|c| c.contains(&i))).then_some(rest)
    })
}

/// The byte ranges of `source`'s comments, in one scan that steps over strings: Luau `--` to the
/// line's end and `--[[ ]]` (any `=` level), TypeScript `//` and `/* */`. Where it loses track of
/// a string it stops, so later comments count as code: that only makes gate unsure, never sure.
fn comments(source: &str, lua: bool) -> Vec<std::ops::Range<usize>> {
    let b = source.as_bytes();
    let line_end = |from: usize| b[from..].iter().position(|&c| c == b'\n').map_or(b.len(), |n| from + n);
    let mut out = vec![];
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            q @ (b'"' | b'\'' | b'`') => {
                // a string the scan can't follow to its end on its line (a template's `${}`, a
                // line continuation, Luau's `\z`, no close at all): stop here, so every later
                // comment counts as code, which only leaves gate unsure
                i += 1;
                loop {
                    let Some(&c) = b.get(i) else { return out };
                    let next = b.get(i + 1).copied();
                    if c == q {
                        i += 1;
                        break;
                    }
                    if (c == b'\n' && q != b'`') || (q == b'`' && c == b'$' && next == Some(b'{')) {
                        return out;
                    }
                    if c == b'\\' {
                        if matches!(next, None | Some(b'\r' | b'\n')) || (lua && next == Some(b'z')) {
                            return out;
                        }
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
            }
            b'-' if lua && b.get(i + 1) == Some(&b'-') => {
                let start = i;
                i = long_bracket(b, i + 2).unwrap_or_else(|| line_end(i));
                out.push(start..i);
            }
            b'[' if lua => i = long_bracket(b, i).unwrap_or(i + 1),
            b'/' if !lua && b.get(i + 1) == Some(&b'/') => {
                let start = i;
                i = line_end(i);
                out.push(start..i);
            }
            b'/' if !lua && b.get(i + 1) == Some(&b'*') => {
                let start = i;
                i = source[i + 2..].find("*/").map_or(b.len(), |n| i + 2 + n + 2);
                out.push(start..i);
            }
            _ => i += 1,
        }
    }
    out
}

/// Where a Luau long bracket opening at `at` (`[[`, `[==[`) ends, past its close (the source's
/// end if it never closes); None when `at` opens none.
fn long_bracket(b: &[u8], at: usize) -> Option<usize> {
    if b.get(at) != Some(&b'[') {
        return None;
    }
    let level = b[at + 1..].iter().take_while(|&&c| c == b'=').count();
    if b.get(at + 1 + level) != Some(&b'[') {
        return None;
    }
    let close = format!("]{}]", "=".repeat(level));
    let from = at + 2 + level;
    Some(std::str::from_utf8(&b[from..]).ok().and_then(|s| s.find(&close)).map_or(b.len(), |n| from + n + close.len()))
}

/// Whether `source` gives the name the value `v` (`Width: 2.6,`, `Kind = "Wood"`) and never another
/// one: a second value (a preset, a limit) may be what a person set it to.
fn gives(source: &str, word: &str, v: &Variant, lua: bool) -> bool {
    let mut given = says(source, word, lua).filter_map(|rest| {
        let rest = rest.trim_start();
        // `==`/`===` compares, it gives nothing
        rest.strip_prefix(':').or_else(|| rest.strip_prefix('=').filter(|r| !r.starts_with('=')))
    });
    given.next().is_some_and(|rest| is_literal(rest, v)) && given.all(|rest| is_literal(rest, v))
}

/// Whether `rest` starts with the value `v`. Only numbers, booleans and plain strings can be told.
fn is_literal(rest: &str, v: &Variant) -> bool {
    let lit = rest.split([',', ';', '\n', '\r', '}']).next().unwrap_or("").trim();
    match v {
        Variant::Bool(b) => lit == b.to_string(),
        Variant::Float64(n) => lit.parse() == Ok(*n),
        Variant::Float32(n) => lit.parse() == Ok(*n),
        Variant::Int32(n) => lit.parse() == Ok(*n),
        Variant::Int64(n) => lit.parse() == Ok(*n),
        Variant::BinaryString(b) => std::str::from_utf8(b.as_ref()).is_ok_and(|s| is_literal_text(lit, s)),
        Variant::String(s) => is_literal_text(lit, s),
        _ => false,
    }
}

fn is_literal_text(lit: &str, s: &str) -> bool {
    ['"', '`'].iter().any(|q| lit == format!("{q}{s}{q}")) || lit == format!("'{s}'")
}

/// Decides one unit from main's file and what the shared place holds.
fn decide(c: &LandCtx, o: &LandUnit, ours: &Tree, live: &Live, stamp: Option<&Stamp>, fetched: &mut bool) -> Result<Decision, String> {
    let id = &o.decl.id;
    let force = forced(c.replace, id);
    let refuse = |error: String| Decision::Refuse { error, changes: vec![], conflicts: vec![] };
    let Some(b) = &live.bytes else {
        return Ok(match live.r["why"].as_str() {
            Some(why) => refuse(format!("{why}. Something gate doesn't manage is at {} in the shared place: ask the person to move or rename it, or `gate world adopt {id} --shared` to make it this unit", o.decl.path)),
            None if !force && stamp.is_some_and(|s| s.left.is_some() && !moved_since(o, s, Some(c.repo))) => Decision::Deleted,
            None if stamp.is_some() && !force => refuse(format!(
                "{id} was deleted in the shared place since it landed (from {}); gate never brings it back by itself. If it belongs there, `gate land --replace {id}` (with the person's yes); if not, remove it from world/units.json in main",
                short(&stamp.unwrap().sha)
            )),
            None => Decision::Insert,
        });
    };
    let lt = Tree::read(b).map_err(|e| format!("the shared place's serialization of {id} didn't read: {e}"))?;
    let live_fp = lt.fingerprint();
    let live_path = live.r["path"].as_str().unwrap_or(&o.decl.path);
    let expect_fp = live.r["fp"].as_str().unwrap_or("").to_string();
    if live_path != o.decl.path {
        // a write puts ours where the live unit is: never stamp a path it isn't at
        return Ok(refuse(format!(
            "{id} is at {live_path} in the shared place, but main declares it at {}; gate land doesn't move units yet (even with --replace). Put the declared path back in world/units.json, or (with the person's yes) move it to {} in the shared Studio and land again",
            o.decl.path, o.decl.path
        )));
    }
    let refs_moved = match (stamp.and_then(|s| s.refs.as_deref()), &live.refs) {
        (Some(was), Some(now)) => ref_changes(was, now, str::to_string),
        _ => vec![],
    };
    if force {
        let over_edits = stamp.is_none_or(|s| s.fp != live_fp) || !refs_moved.is_empty();
        let refs_same = live.refs.as_ref().is_some_and(|l| sorted(l.clone()) == sorted(o.refs.clone()));
        // A new file on main may deliberately move a part by less than the settle tolerance.
        // For the same file, Studio's attach can itself change the stamped fingerprint.
        let matches = if stamp.is_some_and(|s| o.blob.as_deref() == Some(s.blob.as_str())) {
            same_but_attached(ours, &lt)
        } else {
            !over_edits && lt.same_content(ours)
        };
        let left_joints = stamp.and_then(|s| s.left.as_ref()).is_some_and(|l| !l.joints.is_empty());
        if matches && refs_moved.is_empty() && refs_same && !left_joints {
            return Ok(Decision::AlreadyThere { fp: live_fp, refs: live.refs.clone(), kept: vec![], settled: lt.content_fp(), live: vec![] });
        }
        return Ok(Decision::Replace { expect_fp, over_edits });
    }
    let Some(stamp) = stamp else {
        // live against main's file: allow the same settling and attachment as land read-back
        if same_but_attached(ours, &lt) {
            return Ok(Decision::AlreadyThere { fp: live_fp, refs: live.refs.clone(), kept: vec![], settled: lt.content_fp(), live: vec![] });
        }
        let list = texts(&changes(&ours.pruned(), &lt.pruned()));
        return Ok(Decision::Refuse {
            error: format!(
                "{id} is already in the shared place at {live_path}, but no land of this repo put it there (no stamp in the place's landed record), and it differs from main's file ({} change(s) under changes). `gate world adopt {id} --shared` makes what is there the unit's base, or `gate land --replace {id}` replaces it with main's file (with the person's yes)",
                list.len()
            ),
            changes: list,
            conflicts: vec![],
        });
    };
    // the stamp must come from main's history: a stamp from a commit main doesn't contain (an
    // adopt committed on a branch not merged yet, say) would merge main's older file over it
    let mut has = c.repo.has_commit(&stamp.sha);
    if !has && !*fetched {
        *fetched = true;
        let _ = crate::land::fetch_remotes(&c.repo.here);
        has = c.repo.has_commit(&stamp.sha);
    }
    if !has || !c.repo.descends(&stamp.sha, c.tip).unwrap_or(false) {
        return Ok(refuse(format!(
            "{id} was last landed or adopted from {}, which {} (main {}): merging main's file now would undo what that commit put there. Merge that commit into main (fetch it from the PC that made it if this clone lacks it), then land again",
            short(&stamp.sha),
            if has { "main doesn't contain" } else { "this clone doesn't have, even after fetching the remotes" },
            short(c.tip)
        )));
    }
    // the merge base: the file the last land delivered
    let Some(base_bytes) = blob_bytes(c.repo, &stamp.blob, fetched) else {
        return Ok(refuse(format!(
            "the file {id} last landed from {} (blob {}) isn't in this clone, even after fetching the remotes, so there is nothing to merge against. Fetch the commit that landed it (push it to the shared remote from the PC that landed it), then land again",
            short(&stamp.sha),
            short(&stamp.blob)
        )));
    };
    let bt = Tree::read(&base_bytes).map_err(|e| format!("the file {id} last landed (blob {}) didn't read: {e}", short(&stamp.blob)))?;
    let take = |g: &str, k: &str| c.take.iter().any(|(u, tg, tk)| u == id && tg == g && (tk == k || tk == "*"));
    // (base: the sidecar the last land delivered, at the stamp's commit, but for what it had to leave)
    let left = stamp.left.as_ref();
    let base_refs: Vec<OutRef> = Left::held(left, refs_at(c.repo, &stamp.sha, &o.refs_file));
    let live_refs = live.refs.clone().unwrap_or_default();
    // (per generator: its source at the unit's last land and at the last land of code)
    let sources = std::cell::RefCell::new(BTreeMap::new());
    let made = |g: &str, attr: &str, now: Option<&Variant>| {
        let generator = |refs: &[OutRef]| refs.iter().find(|r| r.instance == g && r.property == "Generator").map(|r| r.target.clone());
        let (Some(landed), Some(target)) = (c.landed, generator(&live_refs)) else { return false };
        generator(&base_refs).as_ref() == Some(&target) && {
            let mut known = sources.borrow_mut();
            let [was, is] = known.entry(target).or_insert_with_key(|t| [stamp.sha.as_str(), landed].map(|sha| module_source(c.repo, sha, t)));
            generator_did([was, is], attr, now)
        }
    };
    // (an attribute the unit's own generator gave it is nobody's edit)
    let by_people: BTreeSet<String> = {
        let ids = lt.by_gid();
        let generated = |k: &str| k.split_once(".@").is_some_and(|(g, a)| made(g, a, ids.get(g).and_then(|&i| lt.nodes[i].attrs.get(a))));
        change_keys(&bt, &lt).into_iter().filter(|k| !generated(k)).collect()
    };
    let mut m = merge_made(&bt.pruned(), &ours.pruned(), &lt.pruned(), &take, &made);
    // references out of the unit, three ways
    // instances this land makes fresh: inserted ones (their references and joints come from
    // main) and replaced ones (their references merge three ways and are all pointed again)
    let mut inserted: HashSet<String> = HashSet::new();
    let mut replaced: HashSet<String> = HashSet::new();
    let ob = ours.pruned();
    let obg = ob.by_gid();
    for op in &m.ops {
        if op["op"] == "insert" {
            if let Some(&i) = op["gid"].as_str().and_then(|g| obg.get(g)) {
                let mut stack = vec![i];
                while let Some(x) = stack.pop() {
                    if let Some(g) = &ob.nodes[x].gid {
                        inserted.insert(g.clone());
                    }
                    stack.extend(ob.nodes[x].children.iter().copied());
                }
            }
        } else if op["op"] == "replace" {
            replaced.insert(op["gid"].as_str().unwrap_or("").to_string());
        }
    }
    let (point, clashes) = land_refs(&m, [&base_refs, &o.refs, &live_refs], &inserted, &replaced, &take);
    for (inst, prop, b, our, l) in clashes {
        let w = |x: &Option<String>| x.clone().unwrap_or_else(|| "(empty)".into());
        let path = obg.get(inst.as_str()).map(|i| ob.path(*i)).unwrap_or_else(|| inst.clone());
        m.conflicts.push(Conflict {
            gid: inst.clone(),
            path: path.clone(),
            prop: Some(prop.clone()),
            base: w(&b),
            ours: w(&our),
            live: w(&l),
            text: format!("{path} ({inst}) {prop}: base {} / main {} / live {} (a reference out of the unit)", w(&b), w(&our), w(&l)),
            needs_replace: false,
        });
    }
    // references from elsewhere into instances this land deletes
    let deleted: HashSet<&str> = m.ops.iter().filter(|o| o["op"] == "delete").filter_map(|o| o["gid"].as_str()).collect();
    let mut blocked = vec![];
    for x in &live.inbound {
        let t = x["target"].as_str().unwrap_or("");
        if deleted.contains(t) && !take(t, "*") {
            blocked.push((t.to_string(), x.clone()));
        }
    }
    for (t, x) in blocked {
        let path = x["targetPath"].as_str().unwrap_or(&t).to_string();
        let holder = format!("{}.{}", x["holder"].as_str().unwrap_or("?"), x["property"].as_str().unwrap_or("?"));
        m.ops.retain(|o| !(o["op"] == "delete" && o["gid"] == t.as_str()));
        m.conflicts.push(Conflict {
            gid: t.clone(),
            path: path.clone(),
            prop: None,
            base: "(as the last land left it)".into(),
            ours: "deleted".into(),
            live: format!("{holder} points at it"),
            text: format!("{path} ({t}): deleted in main, but {holder} (outside the unit) points at it; deleting it would break that reference. Clear or re-point it in Studio (with its owner's yes) and land again, or keep the instance"),
            needs_replace: false,
        });
    }
    if !m.conflicts.is_empty() {
        let n = m.conflicts.len();
        let list: Vec<String> = m.conflicts.iter().map(|c| c.text.clone()).collect();
        let conflicts = std::mem::take(&mut m.conflicts);
        let stuck: Vec<&str> = conflicts.iter().filter(|c| c.needs_replace).map(|c| c.text.as_str()).collect();
        let replace = if stuck.is_empty() {
            String::new()
        } else {
            let lost = match m.kept.as_slice() {
                [] => "an edit made in it live meanwhile is lost".to_string(),
                kept => format!("its live edits would be lost, among them: {}", kept.join("; ")),
            };
            format!("{}. --take-ours can't settle that: only `gate land --replace {id}` (main's file over the whole unit, with the person's yes; {lost}) lands it", stuck.join("; "))
        };
        if stuck.len() == n {
            return Ok(Decision::Refuse {
                error: format!("{id} ({}) has a change a land can't write in place: {replace}. Or undo that change in main", o.decl.path),
                changes: list,
                conflicts,
            });
        }
        let replace = if replace.is_empty() { replace } else { format!(". Besides, {replace}") };
        return Ok(Decision::Refuse {
            error: format!(
                "{id} ({}) clashes with the shared place in {n} place(s) (under conflicts, each with base, main and live): main changed what someone changed live since the last land (from {}). If live's value is right: on a branch from the landed commit {} (`git switch -c <card> {}`), `gate world pull {id} --from shared` takes live into the file; commit, merge it into main (`gate world merge {id}` on a git conflict) and land again. If main's is right: with the person's yes, `gate land --take-ours {id}/<GateId>.<property>`{replace}",
                o.decl.path,
                short(&stamp.sha),
                short(&stamp.sha),
                short(&stamp.sha)
            ),
            changes: list,
            conflicts,
        });
    }
    let knows = |feature: &str| live.r["features"].as_array().is_some_and(|f| f.iter().any(|x| x == feature));
    // a moved ProceduralModel: what it generated has to move along, which an older plugin can't
    // (a plain set there would leave it behind, so nothing of the unit is sent)
    let pivots: Vec<&str> = m.ops.iter().filter(|o| o["op"] == "pivot").filter_map(|o| o["path"].as_str()).collect();
    if !pivots.is_empty() && !knows(PIVOT_FEATURE) {
        return Ok(refuse(format!(
            "main moved {} (a ProceduralModel) in {id}, and the Gate plugin running in the shared Studio is too old to move what it generated along with it, so nothing of the unit was written. Run `gate plugin install` on that PC and restart its Studio, then land again (`gate land --code-only` lands just the code meanwhile)",
            pivots.join(", ")
        )));
    }
    // joints: all of a fresh instance's, and the ones main added since the last land (made only
    // where the parent lacks one of that name and class; a changed or removed one isn't touched)
    let base_joints = joints_at(c.repo, &stamp.sha, &o.joints_file);
    // (and the joints of a replace an earlier land wrote but may not have finished: restore
    // only makes missing ones)
    let fresh = |g: &str| inserted.contains(g) || replaced.contains(g) || m.already_replaced.iter().any(|x| x == g);
    let joints: Vec<Joint> = o.joints.iter().filter(|j| fresh(&j.parent) || !base_joints.contains(j) || Left::joint(left, j)).cloned().collect();
    let finishes: Vec<String> = {
        let at = |g: &str| obg.get(g).map_or_else(|| g.to_string(), |&i| ob.path(i));
        let refs = left.into_iter().flat_map(|l| &l.refs).filter_map(|l| {
            let r = point.iter().find(|r| r["instance"] == l.instance.as_str() && r["property"] == l.property.as_str())?;
            Some(format!("point {}.{} at {}", at(&l.instance), l.property, r["target"].as_str()?))
        });
        let ties = joints.iter().filter(|j| Left::joint(left, j)).filter_map(|j| {
            let part = [&j.part0, &j.part1].into_iter().find(|p| !p.is_empty() && !p.starts_with("gid:"))?;
            Some(format!("join {}.{} to {part}", at(&j.parent), j.name))
        });
        refs.chain(ties).collect()
    };
    // child order: an older plugin can't apply `order` ops. With nothing else to write, stamping
    // main's file would lose main's order for good, so the unit is refused; with other ops, the
    // land says what it leaves out
    let mut warnings = vec![];
    if !knows(ORDER_FEATURE) {
        let parents: Vec<String> = m.ops.iter().filter(|o| o["op"] == "order").map(|o| o["path"].as_str().unwrap_or("?").to_string()).collect();
        m.ops.retain(|o| o["op"] != "order");
        if !parents.is_empty() {
            if m.ops.is_empty() && point.is_empty() && joints.is_empty() {
                return Ok(refuse(format!(
                    "main changed the child order in {id} (under {}), and the Gate plugin in the shared Studio is too old to apply it, so nothing of the unit was written. Run `gate plugin install` on that PC, restart its Studio, and land again (`gate land --code-only` lands just the code meanwhile)",
                    parents.join(", ")
                )));
            }
            warnings.push(format!(
                "{id}: main's child order under {} wasn't applied: the Gate plugin in the shared Studio is too old. Run `gate plugin install` on that PC and restart its Studio; the stamp takes main's file, so put that order right in Studio or land again with --replace {id}",
                parents.join(", ")
            ));
        }
    }
    let closes = if knows(OPEN_FEATURE) { vec![] } else { closes_editors(&m.ops, &lt) };
    if !closes.is_empty() {
        return Ok(refuse(format!(
            "main changed, deleted or reordered {} (a script, or what holds one) in {id}, and the Gate plugin running in the shared Studio is too old to see whether someone has that script open in an editor. It would close the editor, and what was typed there could be lost, so nothing of the unit was written. Run `gate plugin install` on that PC and restart its Studio, then land again (`gate land --code-only` lands just the code meanwhile)",
            closes.join(", ")
        )));
    }
    if m.ops.is_empty() && point.is_empty() && joints.is_empty() {
        return Ok(Decision::AlreadyThere { fp: live_fp, refs: live.refs.clone(), kept: std::mem::take(&mut m.kept), settled: lt.content_fp(), live: live_in(&by_people, ours, &lt) });
    }
    hold_removals(&mut m.ops, &point, &live_refs);
    Ok(Decision::Merge(Box::new(Merged { m, expect_fp, refs: point, joints, finishes, live: by_people, warnings })))
}

/// The paths of the `ops` that would close a script's editor in Studio, done by a plugin that
/// doesn't look: a replace of a script, a delete of what is or holds one in `live` (but for those a
/// move takes out first), and an `order` over one (that plugin takes what it moves out of the place
/// for a step).
fn closes_editors<'a>(ops: &'a [Value], live: &Tree) -> Vec<&'a str> {
    let ids = live.by_gid();
    let at = |gid: &Value| gid.as_str().and_then(|g| ids.get(g).copied());
    let moved: HashSet<usize> = ops.iter().filter(|o| o["op"] == "move").filter_map(|o| at(&o["gid"])).collect();
    let script = |class: &str| SCRIPT_CLASSES.contains(&class);
    let left = |i: usize| live.nodes[i].children.iter().copied().filter(|c| !moved.contains(c));
    let closes = |op: &&Value| {
        let mut stack: Vec<usize> = match (op["op"].as_str(), at(&op["gid"])) {
            (Some("replace"), Some(top)) => return script(&live.nodes[top].class),
            // (added by hand: only the `pair` before gives it main's id, and main's class is its own)
            (Some("replace"), None) => return op["class"].as_str().is_some_and(script),
            (Some("delete"), Some(top)) => vec![top],
            (Some("order"), Some(top)) => left(top).chain(op["children"].as_array().into_iter().flatten().filter_map(at)).collect(),
            _ => return false,
        };
        while let Some(i) = stack.pop() {
            if script(&live.nodes[i].class) {
                return true;
            }
            stack.extend(left(i));
        }
        false
    };
    ops.iter().filter(closes).filter_map(|o| o["path"].as_str()).collect()
}

/// Marks `afterRefs` on each attribute removal whose model's `Generator` this land points at
/// another module than live's. Studio gives a model the attributes its generator declares, and
/// puts back one removed while that generator is still in charge; a switch doesn't take it
/// away again. So the plugin runs these after the references, through the same
/// compare-and-swap, and waits the settle again before the read-back. An older plugin ignores
/// the flag: the unit then ends `contended`, as before.
pub(crate) fn hold_removals(ops: &mut [Value], point: &[Value], live: &[OutRef]) {
    for op in ops.iter_mut() {
        if op["op"] != "attr" || !op["value"].is_null() {
            continue;
        }
        let Some(g) = op["gid"].as_str() else { continue };
        let now = live.iter().find(|r| r.instance == g && r.property == "Generator").map(|r| r.target.as_str());
        let moved = point.iter().any(|p| p["instance"] == g && p["property"] == "Generator" && p["target"].as_str().is_some_and(|t| Some(t) != now));
        if moved {
            op["afterRefs"] = json!(true);
        }
    }
}

/// The plan of a land's world part: every pending unit read and decided, nothing written.
pub struct Plan {
    units: BTreeMap<String, Value>,
    decided: BTreeMap<String, Decision>,
    ours: BTreeMap<String, (Vec<u8>, Tree)>,
    live_found: BTreeMap<String, bool>,
    order: Vec<String>,
    fetched: bool,
    /// What the land says before writing (a dry run too), unit by unit in `order`: an untested
    /// merge, a unit big enough to freeze the shared Studio, a package in a unit.
    pub warnings: Vec<String>,
}

impl Plan {
    /// Units the plan refuses.
    pub fn refused(&self) -> usize {
        self.units.values().filter(|u| u["state"] == "refused").count() + self.decided.values().filter(|d| matches!(d, Decision::Refuse { .. })).count()
    }

    /// The units as JSON, as planned (`state` `planned`, `alreadyThere` or `refused`).
    pub fn units_json(&self) -> Vec<Value> {
        self.order.iter().map(|id| self.unit_json(id)).collect()
    }

    fn unit_json(&self, id: &str) -> Value {
        let mut v = self.units[id].clone();
        match self.decided.get(id) {
            Some(Decision::Refuse { error, changes, conflicts }) => {
                v["state"] = json!("refused");
                v["error"] = json!(error);
                v["changes"] = json!(changes);
                if !conflicts.is_empty() {
                    v["conflicts"] = json!(conflicts);
                }
            }
            Some(Decision::AlreadyThere { fp, kept, .. }) => {
                v["state"] = json!("alreadyThere");
                v["fp"] = json!(fp);
                if !kept.is_empty() {
                    v["kept"] = json!(kept);
                }
            }
            Some(Decision::Deleted) => v["state"] = json!("deleted"),
            Some(Decision::Insert) => {
                v["state"] = json!("planned");
                v["action"] = json!("insert");
            }
            Some(Decision::Replace { over_edits, .. }) => {
                v["state"] = json!("planned");
                v["action"] = json!("replace");
                if *over_edits {
                    v["overEdits"] = json!(true);
                }
            }
            Some(Decision::Merge(mg)) => {
                v["state"] = json!("planned");
                v["action"] = json!("merge");
                v["ops"] = json!(mg.m.ops.iter().map(op_words).collect::<Vec<_>>());
                if !mg.finishes.is_empty() {
                    v["finishes"] = json!(mg.finishes);
                }
                if !mg.m.kept.is_empty() {
                    v["kept"] = json!(mg.m.kept);
                }
                if !mg.warnings.is_empty() {
                    v["warnings"] = json!(mg.warnings);
                }
            }
            None => {}
        }
        v
    }
}

/// Reads and plans the `pending` units (see the module doc). Writes nothing. Errors (no serve, a
/// read that never finished) end the land with exit 1.
pub fn plan_world(c: &LandCtx, pending: &[&LandUnit], stamps: &Stamps) -> Result<Plan, String> {
    let mut plan = Plan { units: BTreeMap::new(), decided: BTreeMap::new(), ours: BTreeMap::new(), live_found: BTreeMap::new(), order: vec![], fetched: false, warnings: vec![] };
    for o in pending {
        let id = &o.decl.id;
        plan.order.push(id.clone());
        let mut v = json!({"id": id, "path": o.decl.path, "owned": o.decl.owned, "blob": o.blob, "refs": o.refs});
        match &o.blob {
            None => {
                v["state"] = json!("refused");
                v["error"] = json!(format!("main has no file for unit {id} ({}): pull it in a copy (gate world pull {id}), commit, fast-forward main and land again", o.file));
            }
            Some(blob) => {
                let bytes = git_bytes(&c.repo.here, &["cat-file", "blob", blob])?;
                match Tree::read(&bytes) {
                    Ok(t) => match local_content_check(id, &t, c.force) {
                        Err(why) => {
                            v["state"] = json!("refused");
                            v["error"] = json!(why);
                            v["localContent"] = json!(local_json(&t));
                        }
                        Ok(warning) => {
                            plan.warnings.extend(warning);
                            plan.ours.insert(id.clone(), (bytes, t));
                        }
                    },
                    Err(e) => {
                        v["state"] = json!("refused");
                        v["error"] = json!(format!("main's {} isn't a unit gate can read ({e}); pull it again in a copy and commit it", o.file));
                    }
                }
            }
        }
        plan.units.insert(id.clone(), v);
    }
    let readable: Vec<&&LandUnit> = pending.iter().filter(|o| plan.ours.contains_key(&o.decl.id)).collect();
    let first = read_units(c, &readable.iter().map(|o| (**o, vec![])).collect::<Vec<_>>())?;
    let mut again: Vec<(&LandUnit, Vec<String>)> = vec![];
    // asset ids the shared place's unit holds now (new asset ids are checked against them)
    let mut live_ids: BTreeMap<String, BTreeSet<u64>> = BTreeMap::new();
    for o in &readable {
        let id = &o.decl.id;
        let live = &first[id];
        live_ids.insert(id.clone(), live.bytes.as_deref().and_then(|b| Tree::read(b).ok()).map(|t| t.asset_ids()).unwrap_or_default());
        plan.live_found.insert(id.clone(), live.r["found"] == true);
        let d = decide(c, o, &plan.ours[id].1, live, stamps.get(id).filter(|s| s.path == o.decl.path), &mut plan.fetched)?;
        // instances it takes away: read once more, with the place scanned for references into them
        if let Decision::Merge(mg) = &d {
            if !mg.m.removes.is_empty() {
                again.push((**o, mg.m.removes.clone()));
            }
        }
        plan.decided.insert(id.clone(), d);
    }
    if !again.is_empty() {
        let second = read_units(c, &again)?;
        for (o, _) in &again {
            let id = &o.decl.id;
            let d = decide(c, o, &plan.ours[id].1, &second[id], stamps.get(id).filter(|s| s.path == o.decl.path), &mut plan.fetched)?;
            plan.decided.insert(id.clone(), d);
        }
    }
    // asset ids main's units name that neither the shared place's unit, nor the file the last
    // land delivered, nor world/assets.json know (design world.md 9; per unit: gate reads no
    // whole base place here)
    let known = pending.first().map(|o| assets_at(c.repo, c.tip, &o.file)).unwrap_or_default();
    for id in plan.order.clone() {
        let Some((_, tree)) = plan.ours.get(&id) else { continue };
        let mine = tree.asset_ids();
        if mine.is_empty() {
            continue;
        }
        let base = stamps.get(&id).and_then(|s| blob_bytes(c.repo, &s.blob, &mut plan.fetched)).and_then(|b| Tree::read(&b).ok()).map(|t| t.asset_ids()).unwrap_or_default();
        let empty = BTreeSet::new();
        let live = live_ids.get(&id).unwrap_or(&empty);
        plan.warnings.extend(new_asset_warning(&id, &mine, &[live, &base, &known]));
    }
    for id in &plan.order {
        let Some((bytes, tree)) = plan.ours.get(id) else { continue };
        plan.warnings.extend(size_warning(id, tree.nodes.len(), bytes.len()));
        plan.warnings.extend(package_link_warning(id, tree));
        if let Some(Decision::Merge(mg)) = plan.decided.get(id) {
            plan.warnings.extend(untested_merge_warning(id, &mg.m.kept));
        }
    }
    Ok(plan)
}

/// One unit's work for the apply job.
fn work_for(o: &LandUnit, d: &Decision, ours: &[u8], settle: f64) -> Option<Work> {
    match d {
        Decision::Insert => Some(Work { spec: json!({"id": o.decl.id, "path": o.decl.path, "insertUnit": true, "ops": [], "refs": o.refs, "joints": o.joints}), blob: true, ours: ours.to_vec() }),
        Decision::Replace { expect_fp, .. } => Some(Work {
            spec: json!({"id": o.decl.id, "path": o.decl.path, "whole": true, "expectFp": expect_fp, "ops": [], "refs": o.refs, "joints": o.joints}),
            blob: true,
            ours: ours.to_vec(),
        }),
        Decision::Merge(mg) => {
            let mut spec = json!({"id": o.decl.id, "path": o.decl.path, "expectFp": mg.expect_fp, "ops": mg.m.ops, "refs": mg.refs, "joints": mg.joints, "settle": settle});
            // an older plugin (another Studio took the place since the read) refuses a unit that is
            // neither `merge` nor whole before it writes: it would do every op but the pivots
            let kind = if mg.m.ops.iter().any(|o| o["op"] == "pivot") { "pivotMerge" } else { "merge" };
            spec[kind] = json!(true);
            Some(Work { spec, blob: mg.m.needs_blob(), ours: if mg.m.needs_blob() { ours.to_vec() } else { vec![] } })
        }
        _ => None,
    }
}

/// Whether an apply error says the unit changed between gate's read and its write.
fn changed_since_read(a: &Applied) -> bool {
    !a.written && a.error.as_deref().is_some_and(|e| e.contains("since gate read it"))
}

/// Writes what `plan` decided (units it refuses are left alone: the caller only gets here with
/// none, or with `--partial`). `units` are every declared unit in main (for references into a
/// replaced one), `stamps` what the record holds now. An apply job that never reported leaves its
/// units `unknown` (their old stamps stay) and sets `error`: the land exits 1.
pub fn write_world(c: &LandCtx, mut plan: Plan, units: &[LandUnit], stamps: &Stamps) -> Outcome {
    let mut out = Outcome { error: None, units: vec![], stamps: stamps.clone(), warnings: vec![], code: 0 };
    if plan.order.is_empty() {
        return out;
    }
    // units whose job gave no report: (state, why)
    let mut lost: BTreeMap<String, (&str, String)> = BTreeMap::new();
    let no_report = |e: JobError| {
        if e.may_have_run {
            ("unknown", format!("{}. Whether the shared Studio wrote this is unknown: it may have written all, some or none of it, and may still. Look at it in Studio, then land again: that reads it again and merges from the last stamp", e.error))
        } else {
            ("notApplied", format!("{}. Nothing of it was written; land again", e.error))
        }
    };
    let target = json!({"place": c.place, "shared": true, "gate": env!("CARGO_PKG_VERSION")});
    let unit = |id: &str| units.iter().find(|u| u.decl.id == id).unwrap();
    let mut work: Vec<Work> = vec![];
    for id in &plan.order {
        if let Some(d) = plan.decided.get(id) {
            if let Some(w) = work_for(unit(id), d, plan.ours.get(id).map(|x| x.0.as_slice()).unwrap_or_default(), c.settle) {
                work.push(w);
            }
        }
    }
    // Units this land doesn't write whose references point into one it replaces whole: a replace
    // destroys the instances they point at, so those references are pointed again too (the
    // plugin only touches the ones left pointing at a destroyed instance).
    let written: Vec<&str> = plan
        .order
        .iter()
        .filter(|id| matches!(plan.decided.get(*id), Some(Decision::Insert | Decision::Replace { .. })))
        .map(|id| unit(id).decl.path.as_str())
        .collect();
    let into = |t: &str| written.iter().any(|p| t == *p || t.strip_prefix(*p).is_some_and(|rest| rest.starts_with('.')));
    for o in units {
        let writes = work.iter().any(|w| w.spec["id"] == o.decl.id.as_str());
        let gone = plan.live_found.get(&o.decl.id).is_some_and(|f| !f);
        let landed = stamps.get(&o.decl.id).is_some_and(|s| s.path == o.decl.path);
        let refs: Vec<&OutRef> = o.refs.iter().filter(|r| into(&r.target)).collect();
        if !writes && !gone && landed && !refs.is_empty() {
            work.push(Work { spec: json!({"id": o.decl.id, "path": o.decl.path, "refsOnly": true, "ops": [], "refs": refs}), blob: false, ours: vec![] });
        }
    }
    // write (one apply job: one ChangeHistory recording in the shared Studio)
    let mut applied = if !work.iter().any(|w| w.spec["refsOnly"] != true) {
        BTreeMap::new()
    } else {
        apply_job(c.port, &target, "apply", &work).unwrap_or_else(|e| {
            out.error = Some(e.error.clone());
            let why = no_report(e);
            lost.extend(work.iter().filter(|w| w.spec["refsOnly"] != true).map(|w| (w.spec["id"].as_str().unwrap_or("").to_string(), why.clone())));
            BTreeMap::new()
        })
    };
    // a unit someone changed between the plan's read and the write: read and plan it once more
    // retried merges whose kept live edits changed from the plan's: warned about once they land
    let mut rewarn: BTreeMap<String, String> = BTreeMap::new();
    let retry: Vec<String> = plan.order.iter().filter(|id| matches!(plan.decided.get(*id), Some(Decision::Merge(_))) && applied.get(*id).is_some_and(changed_since_read)).cloned().collect();
    if !retry.is_empty() {
        let list: Vec<(&LandUnit, Vec<String>)> = retry
            .iter()
            .map(|id| {
                let removes = match plan.decided.get(id) {
                    Some(Decision::Merge(mg)) => mg.m.removes.clone(),
                    _ => vec![],
                };
                (unit(id), removes)
            })
            .collect();
        // (read and decided for all of them before any is written)
        // (the code is in the place by now, main's own: what its generators did is judged by main's
        // source, so a generator this land changed doesn't clash with itself)
        let after = LandCtx { landed: Some(c.tip), ..*c };
        let planned = read_units(c, &list).and_then(|lives| {
            let mut l = vec![];
            for id in &retry {
                l.push(decide(&after, unit(id), &plan.ours[id].1, &lives[id], stamps.get(id).filter(|s| s.path == unit(id).decl.path), &mut plan.fetched)?);
            }
            Ok(l)
        });
        match planned {
            Ok(l) => {
                let mut again = vec![];
                for (id, d) in retry.iter().zip(l) {
                    if let (Some(Decision::Merge(was)), Decision::Merge(mg)) = (plan.decided.get(id), &d) {
                        if let Some(w) = retried_merge_warning(id, &was.m.kept, &mg.m.kept) {
                            rewarn.insert(id.clone(), w);
                        }
                    }
                    again.extend(work_for(unit(id), &d, &plan.ours[id].0, c.settle));
                    plan.decided.insert(id.clone(), d);
                    applied.remove(id);
                }
                if !again.is_empty() {
                    match apply_job(c.port, &target, "apply", &again) {
                        Ok(second) => applied.extend(second),
                        Err(e) => {
                            out.error = Some(e.error.clone());
                            let why = no_report(e);
                            lost.extend(again.iter().map(|w| (w.spec["id"].as_str().unwrap_or("").to_string(), why.clone())));
                        }
                    }
                }
            }
            // the first job left them alone (they had changed), so nothing of them was written
            Err(error) => {
                out.error = Some(error.clone());
                let why = no_report(JobError { error, may_have_run: false });
                lost.extend(retry.iter().map(|id| (id.clone(), why.clone())));
            }
        }
    }
    for w in work.iter().filter(|w| w.spec["refsOnly"] == true) {
        let id = w.spec["id"].as_str().unwrap_or("");
        if let Some(a) = applied.get(id) {
            for x in &a.ref_warnings {
                out.warnings.push(format!("{id}: {x}"));
            }
            if let Some(e) = &a.error {
                out.warnings.push(format!("{id}: its references into replaced units weren't pointed again ({e}); land again with --replace {id} if they stay empty"));
            }
        }
    }
    let order = std::mem::take(&mut plan.order);
    // units of this land that didn't go in, or only with the second job: what they bring wasn't there
    // when the references of the others were pointed
    let absent = |id: &String| match plan.decided.get(id) {
        None | Some(Decision::Refuse { .. }) => true,
        _ if retry.contains(id) => true,
        Some(Decision::AlreadyThere { .. } | Decision::Deleted) => false,
        Some(_) => applied.get(id).is_none_or(|a| a.error.is_some() || !a.failed.is_empty()),
    };
    let absent: Vec<&UnitDecl> = order.iter().filter(|id| absent(id)).map(|id| &unit(id).decl).collect();
    let from = |path: &str| absent.iter().find(|u| path.strip_prefix(u.path.as_str()).is_some_and(|rest| rest.is_empty() || rest.starts_with('.')));
    // what of unit `o` needs such a thing and didn't get it, for the stamp and in words
    let missed = |o: &LandUnit, d: &Decision, a: &Applied, ours: &Tree| -> (Left, Vec<String>) {
        let (mut left, mut words) = (Left::default(), vec![]);
        let (refs, joints): (Vec<OutRef>, &[Joint]) = match d {
            Decision::Merge(mg) => (mg.refs.iter().filter_map(|r| serde_json::from_value(r.clone()).ok()).collect(), &mg.joints),
            _ => (o.refs.clone(), &o.joints),
        };
        let Some(now) = &a.refs else { return (left, words) };
        let ids = ours.by_gid();
        let at = |gid: &str| ids.get(gid).map_or_else(|| gid.to_string(), |&i| ours.path(i));
        for r in &refs {
            let holds = now.iter().find(|n| n.instance == r.instance && n.property == r.property).map(|n| n.target.clone());
            // (nothing to finish where a person has their own, or took the holder away)
            let theirs = a.ref_contended.iter().any(|x| x["instance"] == r.instance.as_str() && x["property"] == r.property.as_str())
                || a.ref_warnings.iter().any(|w| w.starts_with(&format!("{} of {}: ", r.property, r.instance)));
            if holds.as_ref() == Some(&r.target) || theirs {
                continue;
            }
            if let Some(u) = from(&r.target) {
                words.push(format!("{}.{} couldn't be pointed at {} (unit {} wasn't in yet)", at(&r.instance), r.property, r.target, u.id));
                left.refs.push(LeftRef { instance: r.instance.clone(), property: r.property.clone(), target: holds });
            }
        }
        for j in joints {
            // (that a joint wasn't made the plugin only says in words)
            let unmade = [&j.part0, &j.part1].iter().any(|p| a.ref_warnings.iter().any(|w| w.contains(&format!(".{}: {p} isn't in the place, so the joint wasn't made", j.name))));
            if let Some((p, u)) = [&j.part0, &j.part1].iter().filter(|_| unmade).find_map(|p| Some((p, from(p)?))) {
                words.push(format!("{}.{} couldn't be joined to {p} (unit {} wasn't in yet)", at(&j.parent), j.name, u.id));
                left.joints.push(LeftJoint { parent: j.parent.clone(), class: j.class.clone(), name: j.name.clone() });
            }
        }
        (left, words)
    };
    for id in &order {
        let mut v = plan.unit_json(id);
        let Some(d) = plan.decided.get(id) else {
            out.units.push(v);
            continue;
        };
        let o = unit(id);
        let blob = o.blob.clone().unwrap_or_default();
        let stamp = |fp: String, refs: Option<Vec<OutRef>>, left: Left, settled: Option<String>, live: Vec<String>| Stamp {
            path: o.decl.path.clone(),
            blob: blob.clone(),
            fp,
            sha: c.tip.to_string(),
            refs: refs.map(sorted),
            left: (left != Left::default()).then_some(left),
            settled,
            live,
        };
        let unstamped = |v: &mut Value, why: String| {
            // (without its flag, a land finds nothing to do for a unit only `--replace` named)
            let again = if forced(c.replace, id) {
                format!("Land again with --replace {id}")
            } else {
                "Land again: it merges from the old stamp, so what this land wrote reads as already there".into()
            };
            v["state"] = json!("unstamped");
            v["error"] = json!(format!("gate wrote {id} into the shared place, but {why}, so it isn't stamped (its old stamp stays). {again}"));
        };
        if let Decision::Merge(mg) = d {
            out.warnings.extend(mg.warnings.iter().cloned());
        }
        match d {
            Decision::Refuse { .. } => {}
            Decision::AlreadyThere { fp, refs, settled, live, .. } => {
                if !c.dry_run {
                    out.stamps.insert(id.clone(), stamp(fp.clone(), refs.clone(), Left::default(), Some(settled.clone()), live.clone()));
                }
            }
            Decision::Deleted => {
                if let Some(s) = out.stamps.get_mut(id).filter(|_| !c.dry_run) {
                    s.left = None;
                }
            }
            _ if c.dry_run => {}
            Decision::Insert | Decision::Replace { .. } | Decision::Merge(_) => {
                let action = match d {
                    Decision::Insert => "inserted",
                    Decision::Replace { .. } => "replaced",
                    _ => "merged",
                };
                v.as_object_mut().unwrap().remove("action");
                if let Some((state, why)) = lost.get(id) {
                    v["state"] = json!(state);
                    v["error"] = json!(why);
                    out.units.push(v);
                    continue;
                }
                let Some(a) = applied.get(id) else {
                    v["state"] = json!("notApplied");
                    v["error"] = json!("the plugin didn't report this unit; land again");
                    out.units.push(v);
                    continue;
                };
                for w in a.ref_warnings.iter().chain(&a.skipped) {
                    out.warnings.push(format!("{id}: {w}"));
                }
                let (_, ot) = &plan.ours[id];
                let (left, words) = missed(o, d, a, ot);
                if !words.is_empty() {
                    v["left"] = json!(words);
                    v.as_object_mut().unwrap().remove("finishes");
                    // (for a unit that keeps its old stamp; a new one replaces it below)
                    if let Some(s) = out.stamps.get_mut(id).filter(|s| s.path == o.decl.path) {
                        s.left = Some(left.clone().over(s.left.take()));
                    }
                }
                if let Some(e) = &a.error {
                    if a.written {
                        unstamped(&mut v, format!("then failed ({e})"));
                    } else {
                        // (without its flag, a land finds nothing to do for a unit only `--replace` named)
                        let again = if matches!(d, Decision::Replace { .. }) { format!("land again with --replace {id}") } else { "land again".into() };
                        v["state"] = json!("notApplied");
                        v["error"] = json!(format!("{e} (nothing of {id} was written; {again})"));
                    }
                    out.units.push(v);
                    continue;
                }
                if !a.failed.is_empty() {
                    v["state"] = json!("notApplied");
                    v["applied"] = json!(a.applied);
                    v["failed"] = json!(a.failed);
                    v["error"] = json!(format!(
                        "{} of {id}'s ops weren't applied (under failed; the rest were), so its old stamp stays: land again, it merges what is still missing",
                        a.failed.len()
                    ));
                    out.units.push(v);
                    continue;
                }
                // the stamp: what gate wrote, serialized before anything could change it
                if a.now.is_none() {
                    out.warnings.push(format!("{id}: the plugin didn't upload what it wrote before reading it back, so the stamp is the settled serialization"));
                }
                let Some(now_bytes) = a.now.as_deref().or(a.after.as_deref()) else {
                    unstamped(&mut v, "the plugin didn't upload what it wrote".to_string());
                    out.units.push(v);
                    continue;
                };
                let mut nt = match Tree::read(now_bytes) {
                    Ok(t) => t,
                    Err(e) => {
                        unstamped(&mut v, format!("its serialization didn't read ({e})"));
                        out.units.push(v);
                        continue;
                    }
                };
                // removals the plugin ran after the references (`afterRefs`) came after `now`
                // was taken: the stamp holds them gone, nothing else
                if a.now.is_some() {
                    let at: Vec<(usize, &str)> = {
                        let ids = nt.by_gid();
                        a.late.iter().filter_map(|(g, name)| ids.get(g.as_str()).map(|&i| (i, name.as_str()))).collect()
                    };
                    for (i, name) in at {
                        nt.nodes[i].attrs.remove(name);
                    }
                }
                let fp = nt.fingerprint();
                v["state"] = json!(action);
                v["fp"] = json!(fp);
                if let Some(first) = words.first() {
                    let more = if words.len() > 1 { format!(", and {} more (under left)", words.len() - 1) } else { String::new() };
                    v["state"] = json!("unfinished");
                    v["landed"] = json!(action);
                    v["error"] = json!(format!("{id} was {action}, but {first}{more}. Its stamp says so: land again once that unit is in, and the land finishes it"));
                }
                // read back after the settle wait: the same unit, so what it holds from now on
                // (Studio attaching an accessory by itself included)
                let settled = a.after.as_deref().and_then(|b| Tree::read(b).ok()).filter(|at| same_but_attached(&nt, at)).map(|at| at.content_fp());
                if let Decision::Merge(mg) = d {
                    v["applied"] = json!(a.applied);
                    out.warnings.extend(rewarn.remove(id));
                    // read back after the settle wait: a value gate wrote that reads otherwise
                    // lost to someone else's write
                    // (lost, but to Studio attaching an accessory, is no one's write)
                    let mut lost = match a.after.as_deref().map(Tree::read) {
                        Some(Ok(at)) => {
                            let studio = attached(&nt, &at);
                            read_back(&ot.pruned(), &at.pruned(), &mg.m.written).into_iter().filter(|(g, k, ..)| !studio.forgives(g, k)).collect()
                        }
                        _ => vec![],
                    };
                    // references a person re-pointed between the plan's read and the write (the
                    // plugin left them as they were)
                    let s = |x: &Value, k: &str| x[k].as_str().unwrap_or("(empty)").to_string();
                    lost.extend(a.ref_contended.iter().map(|x| (s(x, "instance"), s(x, "property"), s(x, "path"), s(x, "ours"), s(x, "now"))));
                    if !lost.is_empty() {
                        v["state"] = json!("contended");
                        v["contended"] = json!(lost.iter().map(|(g, k, p, o, n)| json!({"gid": g, "prop": k, "path": p, "ours": o, "now": n})).collect::<Vec<_>>());
                        v["error"] = json!(format!(
                            "{id}: {} value(s) gate wrote or was about to write read otherwise (under contended): someone else's write (or Studio itself) changed the same property while the land ran (a reference re-pointed meanwhile is left as the person set it). Its old stamp stays, so the next land shows the clash with three values; ask who edited it",
                            lost.len()
                        ));
                        out.units.push(v);
                        continue;
                    }
                    out.stamps.insert(id.clone(), stamp(fp, a.refs.clone(), left, settled, live_in(&mg.live, ot, &nt)));
                    out.units.push(v);
                    continue;
                }
                if !nt.same_content(ot) {
                    let drift = texts(&changes(&ot.pruned(), &nt.pruned()));
                    out.warnings.push(format!("{id}: landed, but the shared Studio serializes it differently from main's file ({} change(s) under drift); the stamp records what it holds now", drift.len()));
                    v["drift"] = json!(drift);
                }
                // settled differently outside derived subtrees: someone edited it meanwhile (an
                // assembly CFrame Studio settled a hair away, as a restored joint does, is no edit,
                // nor is Studio attaching an accessory to the model's Humanoid)
                if let Some(Ok(at)) = a.after.as_deref().filter(|_| a.now.is_some()).map(Tree::read) {
                    if !same_but_attached(&nt, &at) {
                        let mut during = texts(&changes(&nt.pruned(), &at.pruned()));
                        if during.is_empty() {
                            during.push("a property gate can't decode changed (compared by its bytes)".into());
                        }
                        v["state"] = json!("changedDuringLand");
                        v["landed"] = json!(action);
                        v["error"] = json!(format!(
                            "{id} was {action}, then changed in the shared place while gate read it back ({} change(s) under changes): a person's edit. It stays there and the next land merges it",
                            during.len()
                        ));
                        v["changes"] = json!(during);
                    }
                }
                out.stamps.insert(id.clone(), stamp(fp, a.refs.clone(), left, settled, vec![]));
            }
        }
        out.units.push(v);
    }
    if out.units.iter().any(|u| matches!(u["state"].as_str(), Some("refused" | "notApplied" | "unstamped" | "unfinished" | "changedDuringLand" | "contended"))) {
        out.code = 2;
    }
    if out.error.is_some() {
        out.code = 1;
    }
    out
}

/// The world part of a land in words (text mode).
pub fn text(units: &[Value]) -> String {
    let mut t = String::new();
    for u in units {
        let id = u["id"].as_str().unwrap_or("?");
        let state = u["state"].as_str().unwrap_or("?");
        let words = match (state, u["action"].as_str()) {
            ("planned", Some(a)) => format!("would {a}"),
            ("unknown", _) => "unknown whether it was written".to_string(),
            ("alreadyThere", _) => "already holds main's changes (stamped)".to_string(),
            ("deleted", _) => "was deleted in the shared place, so nothing in it is left to finish".to_string(),
            (s, _) => s.to_string(),
        };
        let over = if u["overEdits"] == true { " (over Studio edits, --replace)" } else { "" };
        t.push_str(&format!("  unit {id} ({}): {words}{over}\n", u["path"].as_str().unwrap_or("?")));
        if let Some(e) = u["error"].as_str() {
            t.push_str(&format!("    {e}\n"));
        }
        for c in u["conflicts"].as_array().into_iter().flatten().take(20) {
            let what = if c["needsReplace"] == true { "can't land in place" } else { "clash" };
            t.push_str(&format!("    {what}: {}\n", c["text"].as_str().unwrap_or("")));
        }
        if u["conflicts"].is_null() {
            for c in u["changes"].as_array().into_iter().flatten().take(20) {
                t.push_str(&format!("    {}\n", c.as_str().unwrap_or("")));
            }
        }
        for c in u["ops"].as_array().into_iter().flatten().take(20) {
            t.push_str(&format!("    {}\n", c.as_str().unwrap_or("")));
        }
        for what in ["finishes", "left", "kept"] {
            for c in u[what].as_array().into_iter().flatten().take(20) {
                t.push_str(&format!("    {what}: {}\n", c.as_str().unwrap_or("")));
            }
        }
        for c in u["contended"].as_array().into_iter().flatten() {
            t.push_str(&format!("    contended: {}.{}: wrote {}, reads {}\n", c["path"].as_str().unwrap_or("?"), c["prop"].as_str().unwrap_or("?"), c["ours"].as_str().unwrap_or("?"), c["now"].as_str().unwrap_or("?")));
        }
    }
    t
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A dropped unit's references are read beside the file that landed, whichever project's it was.
    #[test]
    fn landed_refs_are_the_sidecar_beside_the_file_that_landed() {
        let d = std::env::temp_dir().join(format!("gate-landed-refs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let put = |path: &str, text: &str| {
            let file = d.join(path);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, text).unwrap();
        };
        for place in ["a", "b"] {
            put(&format!("{place}/default.project.json"), r#"{"name":"t","gate":{"world":"world"},"tree":{}}"#);
            // the same bytes in both places, references only in a
            put(&format!("{place}/world/units/shelf.rbxm"), "shelf");
        }
        put("a/world/units/rack.rbxm", "rack");
        for unit in ["shelf", "rack"] {
            put(&format!("a/world/units/{unit}.refs.json"), &format!(r#"[{{"instance":"{unit}","property":"Generator","target":"RS.B"}},{{"instance":"{unit}","property":"Generator","target":"RS.A"}}]"#));
        }
        put("a/world/units.json", r#"[{"id":"shelf","path":"Workspace.X"},{"id":"rack","path":"Workspace.X"}]"#);
        git(&d, &["init", "-q", "-b", "main"]).unwrap();
        let commit = || {
            git(&d, &["add", "-A"]).unwrap();
            git(&d, &["-c", "user.name=t", "-c", "user.email=t@localhost", "commit", "-q", "-m", "units"]).unwrap();
            git(&d, &["rev-parse", "HEAD"]).unwrap()
        };
        let sha = commit();
        let blob = |path: &str| git(&d, &["rev-parse", &format!("HEAD:{path}")]).unwrap();
        let (shelf, rack) = (blob("a/world/units/shelf.rbxm"), blob("a/world/units/rack.rbxm"));
        let repo = Repo { here: d.clone(), common: d.join(".git"), main_worktree: d.clone() };
        let stamp = |blob: &str, sha: &str| Stamp { path: "Workspace.X".into(), blob: blob.into(), fp: "f".into(), sha: sha.into(), refs: None, left: None, settled: None, live: vec![] };
        let targets = |project: &str, id: &str, blob: &str, sha: &str| {
            landed_refs(&repo, project, id, &stamp(blob, sha)).map(|l| l.into_iter().map(|r| r.target).collect::<Vec<_>>())
        };
        let both = Some(vec!["RS.A".to_string(), "RS.B".to_string()]);
        assert_eq!(targets("a/default.project.json", "shelf", &shelf, &sha), both);
        assert_eq!(targets("b/default.project.json", "shelf", &shelf, &sha), Some(vec![]));
        // the project file has another name since: found while only one file can be it
        assert_eq!(targets("a/place.project.json", "rack", &rack, &sha), both);
        assert_eq!(targets("a/place.project.json", "shelf", &shelf, &sha), None);
        // another version of the file, or a commit this clone lacks
        assert_eq!(targets("a/default.project.json", "shelf", &rack, &sha), None);
        assert_eq!(targets("a/default.project.json", "shelf", &shelf, &"0".repeat(40)), None);
        // to b, a's rack looks dropped, but a still has it; the shelf that landed is b's own
        let elsewhere = |tip: &str, project: &str, id: &str, blob: &str| declared_elsewhere(&repo, tip, project, id, &stamp(blob, &sha));
        assert_eq!(elsewhere(&sha, "b/default.project.json", "rack", &rack).as_deref(), Some("a/world/units.json"));
        assert_eq!(elsewhere(&sha, "b/default.project.json", "shelf", &shelf), None);
        assert_eq!(elsewhere(&sha, "a/default.project.json", "rack", &rack), None);
        // until a drops it too
        put("a/world/units.json", "[]");
        assert_eq!(elsewhere(&commit(), "b/default.project.json", "rack", &rack), None);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A script main only moves keeps its editor, and so does one in a model main replaces. A plugin
    /// that doesn't look takes what it reorders out of the place for a step, which closes them.
    #[test]
    fn only_a_script_that_goes_closes_its_editor() {
        use rbx_dom_weak::{types::Attributes, InstanceBuilder, WeakDom};
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let mut top = dom.root_ref();
        // Model > Folder > Script
        for (class, id) in [("Model", "house"), ("Folder", "door"), ("Script", "opener")] {
            top = dom.insert(top, InstanceBuilder::new(class).with_name(id).with_property("Attributes", Attributes::new().with("GateId", id)));
        }
        let mut bytes = vec![];
        rbx_binary::to_writer(&mut bytes, &dom, dom.root().children()).unwrap();
        let live = Tree::read(&bytes).unwrap();
        for (ops, want) in [
            (vec![("replace", "opener")], vec!["opener"]),
            (vec![("replace", "door"), ("set", "opener")], vec![]),
            (vec![("insert", "new"), ("delete", "door")], vec!["door"]),
            (vec![("delete", "opener"), ("replace", "house")], vec!["opener"]),
            (vec![("move", "opener"), ("delete", "door")], vec![]),
            (vec![("move", "door"), ("delete", "house")], vec![]),
        ] {
            let list: Vec<Value> = ops.iter().map(|(op, g)| json!({"op": op, "gid": g, "path": g})).collect();
            assert_eq!(closes_editors(&list, &live), want, "{ops:?}");
        }
        let order = |g: &str, children: &[&str]| json!({"op": "order", "gid": g, "path": g, "children": children});
        let opener_out = json!({"op": "move", "gid": "opener", "parent": "house"});
        // added by hand (`pair` gives it its id): only its class says what it is
        let hand = |class: &str| json!({"op": "replace", "gid": "new", "class": class, "path": "new"});
        for (list, want) in [
            (vec![order("house", &["door"])], vec!["house"]),
            (vec![order("opener", &[])], vec![]),
            (vec![opener_out.clone(), order("door", &[])], vec![]),
            (vec![opener_out, order("house", &["opener", "door"])], vec!["house"]),
            (vec![hand("Script")], vec!["new"]),
            (vec![hand("Part")], vec![]),
        ] {
            assert_eq!(closes_editors(&list, &live), want, "{list:?}");
        }
    }

    #[test]
    fn only_removals_on_a_re_pointed_generator_wait_for_the_refs() {
        let r = |inst: &str, target: &str| OutRef { instance: inst.into(), property: "Generator".into(), target: target.into() };
        let live = vec![r("wall", "RS.Old"), r("post", "RS.Same")];
        let point = vec![
            json!({"instance": "wall", "property": "Generator", "target": "RS.New", "check": true, "expect": "RS.Old"}),
            json!({"instance": "post", "property": "Generator", "target": "RS.Same", "check": true, "expect": "RS.Same"}),
            json!({"instance": "gone", "property": "Generator", "check": true, "expect": "RS.Old"}),
        ];
        let attr = |g: &str, value: Value| json!({"op": "attr", "gid": g, "name": "Wear", "value": value, "expect": {"t": "num", "v": 0.25}});
        let mut ops = vec![
            attr("wall", Value::Null),
            attr("wall", json!({"t": "num", "v": 0.5})),
            attr("post", Value::Null),
            attr("gone", Value::Null),
            attr("other", Value::Null),
            json!({"op": "set", "gid": "wall", "prop": "Name", "value": {"t": "str", "v": "W"}, "expect": {"t": "str", "v": "Wall"}}),
        ];
        hold_removals(&mut ops, &point, &live);
        let held: Vec<bool> = ops.iter().map(|o| o["afterRefs"] == true).collect();
        // only the removal on the model whose Generator moves to another module; not a set, not
        // a model whose Generator stays, is cleared, or isn't pointed at all
        assert_eq!(held, vec![true, false, false, false, false, false], "{ops:?}");
    }

    #[test]
    fn a_generators_source_says_an_attributes_first_value() {
        let is = |src: &str, word: &str, v: Variant| gives(src, word, &v, false);
        let lua = |src: &str, word: &str, v: Variant| gives(src, word, &v, true);
        let src = "// Panels: PanelWidth wide\nconst Attributes = {\n\tPanelWidth: 2.6,\n\tOpen: false,\n\tKind: \"Wood\",\n\tTint: Color3.fromRGB(1, 2, 3),\n};";
        assert!(is(src, "PanelWidth", Variant::Float64(2.6)) && is(src, "Open", Variant::Bool(false)) && is(src, "Kind", Variant::String("Wood".into())));
        assert!(lua("local A = { PanelWidth = 2.6 }", "PanelWidth", Variant::Float64(2.6)));
        assert!(!is(src, "PanelWidth", Variant::Float64(3.0)) && !is(src, "Width", Variant::Float64(2.6)) && !is(src, "Panel", Variant::Float64(2.6)));
        assert!(!lua("A = { W = 2 } MAX = { W = 4 }", "W", Variant::Float64(4.0)));
        assert!(!is("if (PanelWidth == 2) {}", "PanelWidth", Variant::Float64(2.0)));
        // comments are no values: line comments and blocks, TypeScript and Luau
        let racks = "// - Thickness: how many times its usual thickness each piece is (default 1)\nconst Attributes = {\n\tThickness: 1, // Thickness: 3 is too much\n};";
        assert!(is(racks, "Thickness", Variant::Float64(1.0)));
        assert!(is("/* Thickness: 2\n Thickness: 3 */ A = { Thickness: 1 }", "Thickness", Variant::Float64(1.0)));
        assert!(lua("-- Thickness: thick\nlocal A = { Thickness = 1 }", "Thickness", Variant::Float64(1.0)));
        assert!(lua("--[[ Thickness = 2 ]] local A = { Thickness = 1 }", "Thickness", Variant::Float64(1.0)));
        assert!(lua("--[==[ Thickness = 2\n]] Thickness = 3 ]==] local A = { Thickness = 1 }", "Thickness", Variant::Float64(1.0)));
        assert!(says("// Thickness: gone now\nconst A = {};", "Thickness", false).next().is_none());
        // ... but what only looks like one isn't: a later value still counts
        assert!(!lua("-- under Workspace/*\nlocal P = { Thickness = 3 }\nlocal A = { Thickness = 1 }", "Thickness", Variant::Float64(1.0)));
        assert!(!is("// src/**/*.ts\nconst P = { Thickness: 3 };\nconst A = { Thickness: 1 };", "Thickness", Variant::Float64(1.0)));
        assert!(!lua("local p = \"a/*\"\nlocal P = { Thickness = 3 }\nlocal A = { Thickness = 1 }", "Thickness", Variant::Float64(1.0)));
        assert!(!lua("---[[\nlocal P = { Thickness = 3 }\n--]]\nlocal A = { Thickness = 1 }", "Thickness", Variant::Float64(1.0)));
        assert!(!is("const A = { Icon: \"rbxassetid://1\", Thickness: 3 }; const B = { Thickness: 1 };", "Thickness", Variant::Float64(1.0)));
        assert!(!is("for (let i = 9; i > 0; i--) { x = { Thickness: 3 } } const A = { Thickness: 1 };", "Thickness", Variant::Float64(1.0)));
        assert!(!lua("local s = [[ -- ]] local P = { Thickness = 3 }\nlocal A = { Thickness = 1 }", "Thickness", Variant::Float64(1.0)));
        // a compare is no value: `attrs.Faces === 4` leaves `Faces: 2` the only one
        assert!(is("const A = {
	Faces: 2,
};
const all = attrs.Faces === 4;", "Faces", Variant::Float64(2.0)));
        assert!(lua("local A = { Faces = 2 }
if attrs.Faces == 4 then end", "Faces", Variant::Float64(2.0)));
        // a string it can't follow stops the scan: later comments count as code
        assert!(!is("const A = { Image: `${hd ? `rbxassetid://${HD}` : \"\"}`, Thickness: 3 };\nconst B = { Thickness: 1 };", "Thickness", Variant::Float64(1.0)));
        assert!(!lua("local d = \"rack \\z\n    shelves\" local SEP, A = \"--\", { Thickness = 3 }\nlocal B = { Thickness = 1 }", "Thickness", Variant::Float64(1.0)));
        assert!(!is("const d = \"a\\\r\nb\"; const S = \"//\", A = { Thickness: 3 };\nconst B = { Thickness: 1 };", "Thickness", Variant::Float64(1.0)));
        assert!(!is("const d = \"never closed\nconst S = \"//\", A = { Thickness: 3 };\nconst B = { Thickness: 1 };", "Thickness", Variant::Float64(1.0)));
        // one that closes doesn't
        assert!(is("const d = \"a//b\";\n// Thickness: 3\nconst B = { Thickness: 1 };", "Thickness", Variant::Float64(1.0)));
    }


    fn r(inst: &str, prop: &str, target: &str) -> OutRef {
        OutRef { instance: inst.into(), property: prop.into(), target: target.into() }
    }

    #[test]
    fn a_place_older_gates_can_land_in_is_warned_about() {
        assert!(min_gate_warning(1, Some("0.5.0")).unwrap().contains("--min-gate 0.6.0"));
        assert!(min_gate_warning(1, Some("0.4.0")).is_some());
        assert_eq!(min_gate_warning(1, Some("0.6.0")), None);
        assert_eq!(min_gate_warning(1, Some("0.10.0")), None);
        assert_eq!(min_gate_warning(1, None), None);
        // this gate is at least the floor, or --min-gate could never set it
        assert!(crate::record::min_gate_refusal(Some(MERGE_GATE), env!("CARGO_PKG_VERSION")).is_none());
    }

    fn newer_gates_record() -> Value {
        json!({
            "sha": "old", "prev": "older", "branch": "main", "by": {"machine": "PC-A", "userId": 7}, "at": 5.0,
            "gate": "1.4.0", "landId": "L1", "project": "default.project.json",
            "roots": ["ReplicatedStorage.TS"], "rootMounts": ["ReplicatedStorage.TS"],
            "world": {
                "units": {"shelf": {"path": "Workspace.Shelf", "blob": "b", "fp": "f", "sha": "old"}},
                "terrain": {"boxes": {"spawn": {"blob": "t", "fp": "tf"}}},
            },
            "future": {"anything": [1, 2]},
        })
    }

    fn owned(prev: Value) -> Value {
        json!({"sha": "new", "prev": prev, "branch": "main", "by": {"machine": "PC-B"}, "gate": "1.3.7", "landId": "L2", "project": "default.project.json"})
    }

    #[test]
    fn a_code_only_land_keeps_the_record_fields_it_does_not_know() {
        let read = newer_gates_record();
        // --code-only keeps every stamp (new_stamps = the record's)
        let stamps = stamps_of(Some(&read.to_string()));
        let mut o = owned(json!("old"));
        o["roots"] = json!(["ReplicatedStorage.TS"]);
        let rec = next_record(Some(&read), &o, &stamps);
        assert_eq!(rec["future"], read["future"], "a top-level key a newer gate wrote passes through");
        assert_eq!(rec["world"]["terrain"], read["world"]["terrain"], "world.terrain passes through");
        assert_eq!(rec["world"]["units"]["shelf"]["blob"], "b");
        assert_eq!((rec["sha"].as_str(), rec["prev"].as_str(), rec["gate"].as_str(), rec["landId"].as_str()), (Some("new"), Some("old"), Some("1.3.7"), Some("L2")));
        assert_eq!(rec["by"], json!({"machine": "PC-B"}), "by is the land's, whole: the last lander's userId doesn't linger");
        assert!(rec.get("at").is_none(), "the plugin stamps at");
        assert!(rec.get("rootMounts").is_none(), "an owned key the land has none of is removed, not carried");
        assert_eq!(rec["roots"], json!(["ReplicatedStorage.TS"]));
    }

    #[test]
    fn a_units_only_land_keeps_the_record_fields_it_does_not_know() {
        let read = newer_gates_record();
        let mut stamps = stamps_of(Some(&read.to_string()));
        stamps.insert("crate".into(), Stamp { path: "Workspace.Crate".into(), blob: "c".into(), fp: "cf".into(), sha: "new".into(), refs: None, left: None, settled: None, live: vec![] });
        // owned units only: the code didn't move, so the record's prev and roots stay
        let mut o = owned(read["prev"].clone());
        o["roots"] = read["roots"].clone();
        o["rootMounts"] = read["rootMounts"].clone();
        let rec = next_record(Some(&read), &o, &stamps);
        assert_eq!(rec["future"], read["future"]);
        assert_eq!(rec["world"]["terrain"], read["world"]["terrain"]);
        assert_eq!(rec["world"]["units"]["crate"]["blob"], "c");
        assert_eq!(rec["world"]["units"]["shelf"]["blob"], "b");
        assert_eq!(rec["prev"], "older");
        assert_eq!(rec["rootMounts"], read["rootMounts"]);

        // main no longer declares any unit: units go, terrain stays (and world with it)
        let rec = next_record(Some(&read), &owned(json!("old")), &Stamps::new());
        assert!(rec["world"].get("units").is_none(), "{rec}");
        assert_eq!(rec["world"]["terrain"], read["world"]["terrain"]);
        assert!(rec.get("roots").is_none() && rec.get("rootMounts").is_none());
        // nothing else in world: world goes too, as before
        let mut plain = read.clone();
        plain["world"].as_object_mut().unwrap().remove("terrain");
        let rec = next_record(Some(&plain), &owned(json!("old")), &Stamps::new());
        assert!(rec.get("world").is_none(), "{rec}");
        assert_eq!(rec["future"], read["future"]);
        // a first land: nothing read
        let rec = next_record(None, &owned(Value::Null), &Stamps::new());
        assert_eq!(rec, owned(Value::Null));
    }

    /// A land from a gate that doesn't know `settled` and `live` (1.7.0) writes every unit's stamp
    /// back without them: they come back for the units it left as they were.
    #[test]
    fn an_older_gates_land_keeps_what_the_mirror_knows_a_unit_by() {
        let st = |fp: &str, live: &[&str]| Stamp { path: "Workspace.X".into(), blob: "b".into(), fp: fp.into(), sha: "s".into(), refs: Some(vec![]), left: None, settled: Some(format!("{fp} settled")), live: live.iter().map(|l| l.to_string()).collect() };
        let stamps: Stamps = [("harbor".to_string(), st("f1", &["h.Color"])), ("shelf".to_string(), st("f2", &[]))].into();
        let rec = next_record(None, &owned(Value::Null), &stamps);
        assert_eq!(stamps_of(Some(&rec.to_string())), stamps);
        // as 1.7.0 writes it: `units` from its own struct, everything else as read; the shelf landed
        let mut old = rec.clone();
        for (id, fp) in [("harbor", "f1"), ("shelf", "f3")] {
            old["world"]["units"][id] = json!({"path": "Workspace.X", "blob": "b", "fp": fp, "sha": "s", "refs": []});
        }
        let got = stamps_of(Some(&old.to_string()));
        assert_eq!(got["harbor"], stamps["harbor"]);
        assert_eq!((&got["shelf"].settled, got["shelf"].live.len(), got["shelf"].fp.as_str()), (&None, 0, "f3"), "what an earlier land left counts for another write");
        // an adopt adds its own beside the others'
        let mut rec = old.clone();
        put_stamp(&mut rec, "crate", &st("f4", &[]));
        let got = stamps_of(Some(&rec.to_string()));
        assert_eq!((&got["crate"], &got["harbor"]), (&st("f4", &[]), &stamps["harbor"]));
        // no units any more: nothing of it stays
        assert!(next_record(Some(&rec), &owned(Value::Null), &Stamps::new()).get("world").is_none());
    }

    /// What a land couldn't put in goes through the record, and makes its unit wait.
    #[test]
    fn what_a_land_left_is_kept_in_the_stamp_and_makes_the_unit_wait() {
        let left_ref = |inst: &str, prop: &str, target: Option<&str>| LeftRef { instance: inst.into(), property: prop.into(), target: target.map(String::from) };
        let weld = |name: &str| LeftJoint { parent: "p".into(), class: "Weld".into(), name: name.into() };
        let left = Left { refs: vec![left_ref("a", "Value", Some("W.Old")), left_ref("b", "Adornee", None)], joints: vec![weld("W1")] };
        // the sidecar as the place has it: an old target, none, and one that did go in
        let sidecar = vec![r("a", "Value", "W.New"), r("b", "Adornee", "W.New"), r("b", "Value", "W.New")];
        assert_eq!(sorted(Left::held(Some(&left), sidecar.clone())), vec![r("a", "Value", "W.Old"), r("b", "Value", "W.New")]);
        assert_eq!(Left::held(None, sidecar.clone()), sidecar);
        // a later land that wrote, but kept this stamp: its own over these
        let later = Left { refs: vec![left_ref("a", "Value", Some("W.Mid"))], joints: vec![weld("W1"), weld("W2")] };
        assert_eq!(later.over(Some(left.clone())), Left { refs: vec![left_ref("b", "Adornee", None), left_ref("a", "Value", Some("W.Mid"))], joints: vec![weld("W1"), weld("W2")] });

        let decl = |id: &str| UnitDecl { id: id.into(), path: format!("Workspace.{id}"), class: "Model".into(), owned: true, note: None };
        let units = ["board", "shelf"].map(|id| LandUnit { decl: decl(id), file: String::new(), refs_file: String::new(), joints_file: String::new(), blob: Some("b".into()), refs: vec![], joints: vec![] });
        let stamp = |id: &str, left: Option<Left>| (id.to_string(), Stamp { path: format!("Workspace.{id}"), blob: "b".into(), fp: "f".into(), sha: "s".into(), refs: Some(vec![]), left, settled: None, live: vec![] });
        let stamps: Stamps = [stamp("board", Some(left)), stamp("shelf", None)].into();
        let rec = next_record(None, &owned(Value::Null), &stamps);
        assert_eq!(rec["world"]["units"]["board"]["left"]["refs"][1], json!({"instance": "b", "property": "Adornee"}));
        assert_eq!(rec["world"]["units"]["shelf"].get("left"), None);
        let read = stamps_of(Some(&rec.to_string()));
        assert_eq!(read, stamps);
        assert_eq!(pending(&units, &read, None, None).iter().map(|o| o.decl.id.as_str()).collect::<Vec<_>>(), ["board"]);
    }

    #[test]
    fn adopt_stamps_one_unit_and_keeps_the_rest_of_the_record() {
        let read = newer_gates_record();
        let mut rec = read.clone();
        let crate_ = Stamp { path: "Workspace.Crate".into(), blob: "c".into(), fp: "f".into(), sha: "a".into(), refs: None, left: None, settled: None, live: vec![] };
        put_stamp(&mut rec, "crate", &crate_);
        assert_eq!(rec["world"]["units"]["crate"]["blob"], "c");
        assert_eq!(rec["world"]["units"]["shelf"], read["world"]["units"]["shelf"]);
        assert_eq!(rec["world"]["terrain"], read["world"]["terrain"]);
        assert_eq!(rec["future"], read["future"]);
        let mut bare = json!({"sha": "a"});
        put_stamp(&mut bare, "crate", &crate_);
        assert_eq!(bare, json!({"sha": "a", "world": {"units": {"crate": crate_}}}));
    }

    #[test]
    fn a_place_with_terrain_older_gates_can_land_in_is_warned_about() {
        let read = newer_gates_record();
        assert!(terrain_gate_warning(1, Some(&read), Some("1.3.7")).unwrap().contains("--min-gate 1.4.0"));
        assert!(terrain_gate_warning(1, Some(&read), Some("0.6.0")).is_some());
        assert_eq!(terrain_gate_warning(1, Some(&read), Some("1.4.0")), None);
        assert_eq!(terrain_gate_warning(1, Some(&read), Some("1.10.0")), None);
        assert_eq!(terrain_gate_warning(1, Some(&read), None), None, "no GateMinGate: the land warns about that already");
        let mut plain = read.clone();
        plain["world"].as_object_mut().unwrap().remove("terrain");
        assert_eq!(terrain_gate_warning(1, Some(&plain), Some("1.3.7")), None, "no terrain, nothing to lose");
        assert_eq!(terrain_gate_warning(1, None, Some("1.3.7")), None);
        assert!(crate::record::parse_version(TERRAIN_GATE) > crate::record::parse_version(MERGE_GATE));
        // the release that ships this (the first after 1.3.7) is at least the floor, or the
        // warning's --min-gate could never be set; drop the 1.3.7 clause once it has shipped
        let mine = env!("CARGO_PKG_VERSION");
        assert!(
            crate::record::parse_version(mine) <= crate::record::parse_version("1.3.7")
                || crate::record::min_gate_refusal(Some(TERRAIN_GATE), mine).is_none(),
            "gate {mine} is below TERRAIN_GATE {TERRAIN_GATE}: bump to {TERRAIN_GATE} or later"
        );
    }

    #[test]
    fn plan_warnings_name_untested_merges_big_units_and_packages() {
        // untested merge: only when the merge keeps live edits, with how many
        assert_eq!(untested_merge_warning("shelf", &[]), None);
        // a merge the write decided again: only when what it kept differs from the plan's
        let a: Vec<String> = vec!["a".into()];
        let ab: Vec<String> = vec!["a".into(), "b".into()];
        assert_eq!(retried_merge_warning("shelf", &a, &a), None);
        assert_eq!(retried_merge_warning("shelf", &a, &[]), None);
        let w = retried_merge_warning("shelf", &[], &a).unwrap();
        assert!(w.starts_with("shelf: landed merged with 1 live edit(s)") && w.contains("the plan said 0") && w.contains("Re-test"), "{w}");
        assert!(retried_merge_warning("shelf", &a, &ab).unwrap().contains("2 live edit(s)"));
        let w = untested_merge_warning("shelf", &["a".into(), "b".into()]).unwrap();
        assert!(w.starts_with("shelf: ") && w.contains("2 live edit(s) your copy didn't have") && w.contains("re-test"), "{w}");
        // size: the pull's thresholds, either one
        assert_eq!(size_warning("u", WARN_INSTANCES, WARN_BYTES), None);
        assert!(size_warning("u", WARN_INSTANCES + 1, 10).unwrap().contains(&format!("{} instances", WARN_INSTANCES + 1)));
        assert!(size_warning("u", 10, WARN_BYTES + 1).unwrap().contains("split it"));
        // W-S6: 10,000 instances warn; above 15,000 the words say a write passes 100 ms
        assert_eq!((WARN_INSTANCES, WARN_BYTES), (10_000, 4 * 1024 * 1024));
        assert!(size_warning("u", WARN_INSTANCES + 1, 10).unwrap().contains("serializing it freezes the shared Studio"));
        assert!(size_warning("u", super::super::live::STRONG_WARN_INSTANCES + 1, 10).unwrap().contains("each write of it freezes the shared Studio for over 100 ms"));
        // packages: each PackageLink named by the instance it sits under
        use rbx_dom_weak::{InstanceBuilder, WeakDom};
        let tree = |with: bool| {
            let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
            let m = dom.insert(dom.root_ref(), InstanceBuilder::new("Model").with_name("Harbor"));
            let crate_ = dom.insert(m, InstanceBuilder::new("Model").with_name("Crate"));
            if with {
                dom.insert(crate_, InstanceBuilder::new("PackageLink").with_name("PackageLink"));
            }
            let mut out = vec![];
            rbx_binary::to_writer(&mut out, &dom, &[m]).unwrap();
            Tree::read(&out).unwrap()
        };
        assert_eq!(package_link_warning("harbor", &tree(false)), None);
        let w = package_link_warning("harbor", &tree(true)).unwrap();
        assert!(w.contains("PackageLink under Harbor.Crate") && w.contains("may not survive a land") && w.contains("W-S7"), "{w}");
    }

    #[test]
    fn generator_clears_only_for_surviving_models() {
        use crate::world::GATE_ID;
        use rbx_dom_weak::{types::Attributes, InstanceBuilder, WeakDom};

        let unit = |before: bool| {
            let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
            let node = |class: &str, id: &str| InstanceBuilder::new(class).with_name(id).with_property("Attributes", Attributes::new().with(GATE_ID, id));
            let root = dom.insert(dom.root_ref(), node("Model", "root"));
            if before {
                dom.insert(root, node("ProceduralModel", "removed"));
                let folder = dom.insert(root, node("Folder", "folder"));
                dom.insert(folder, node("ProceduralModel", "nested"));
            }
            dom.insert(root, node("ProceduralModel", "kept"));
            let mut bytes = vec![];
            rbx_binary::to_writer(&mut bytes, &dom, &[root]).unwrap();
            Tree::read(&bytes).unwrap().pruned()
        };
        let base = unit(true);
        let take = |_: &str, _: &str| false;
        let m = crate::world::merge::merge(&base, &unit(false), &base, &take);
        assert!(m.conflicts.is_empty(), "{m:?}");
        assert_eq!(m.ops.iter().filter(|o| o["op"] == "delete").count(), 2);
        let refs = ["removed", "nested", "kept"].map(|id| r(id, "Generator", "ReplicatedStorage.Wall"));
        let empty = HashSet::new();
        let (point, clashes) = land_refs(&m, [&refs, &[], &refs], &empty, &empty, &take);
        assert!(clashes.is_empty());
        assert_eq!(point, vec![json!({"instance": "kept", "property": "Generator", "check": true, "expect": "ReplicatedStorage.Wall"})]);
        let mut live = refs.clone();
        live[0].target = "ReplicatedStorage.Other".into();
        let (_, clashes) = land_refs(&m, [&refs, &[], &live], &empty, &empty, &take);
        assert_eq!(clashes.len(), 1);
        assert_eq!(clashes[0].0, "removed");
    }

    #[test]
    fn references_merge_three_ways_as_compare_and_swaps() {
        let none = |_: &str, _: &str| false;
        let empty = HashSet::new();
        let base = [r("w", "Part1", "A")];
        // main re-pointed, live as base: pointed, expecting live's target
        let (p, c) = merge_refs(&base, &[r("w", "Part1", "B")], &base, &empty, &empty, &none);
        assert!(c.is_empty());
        assert_eq!(p, vec![json!({"instance": "w", "property": "Part1", "target": "B", "check": true, "expect": "A"})]);
        // main cleared it: cleared, the same way
        let (p, c) = merge_refs(&base, &[], &base, &empty, &empty, &none);
        assert!(c.is_empty());
        assert_eq!(p, vec![json!({"instance": "w", "property": "Part1", "check": true, "expect": "A"})]);
        // a person re-pointed it, main didn't: kept, nothing written
        let (p, c) = merge_refs(&base, &base, &[r("w", "Part1", "C")], &empty, &empty, &none);
        assert!(p.is_empty() && c.is_empty());
        // both, differently: a clash; --take-ours expects live's
        let (p, c) = merge_refs(&base, &[r("w", "Part1", "B")], &[r("w", "Part1", "C")], &empty, &empty, &none);
        assert!(p.is_empty());
        assert_eq!(c, vec![("w".into(), "Part1".into(), Some("A".into()), Some("B".into()), Some("C".into()))]);
        let (p, _) = merge_refs(&base, &[r("w", "Part1", "B")], &[r("w", "Part1", "C")], &empty, &empty, &|g, k| g == "w" && k == "Part1");
        assert_eq!(p[0]["expect"], "C");
        // a replaced instance comes with none: a person's re-point is pointed again, a clash
        // refuses (it was main's, silently, before)
        let replaced: HashSet<String> = ["w".to_string()].into();
        let (p, c) = merge_refs(&base, &base, &[r("w", "Part1", "C")], &empty, &replaced, &none);
        assert!(c.is_empty());
        assert_eq!(p, vec![json!({"instance": "w", "property": "Part1", "target": "C"})]);
        let (p, c) = merge_refs(&base, &[r("w", "Part1", "B")], &[r("w", "Part1", "C")], &empty, &replaced, &none);
        assert!(p.is_empty() && c.len() == 1, "{p:?} {c:?}");
        let (p, c) = merge_refs(&base, &[r("w", "Part1", "B")], &base, &empty, &replaced, &none);
        assert!(c.is_empty());
        assert_eq!(p[0]["target"], "B");
        // an inserted instance gets main's
        let inserted: HashSet<String> = ["w".to_string()].into();
        let (p, c) = merge_refs(&[], &[r("w", "Part1", "B")], &[], &inserted, &empty, &none);
        assert!(c.is_empty());
        assert_eq!(p, vec![json!({"instance": "w", "property": "Part1", "target": "B"})]);
    }

    #[test]
    fn paths_join_stamps_read_and_take_parses() {
        assert_eq!(join_rel("", "world"), "world");
        assert_eq!(join_rel("game", "./world"), "game/world");
        assert_eq!(join_rel("game/x", "../world/units.json"), "game/world/units.json");
        let rec = r#"{"sha":"a","world":{"units":{"shelf":{"path":"Workspace.Shelf","blob":"b","fp":"f","sha":"a"}}}}"#;
        let s = stamps_of(Some(rec));
        assert_eq!(s["shelf"].path, "Workspace.Shelf");
        assert!(stamps_of(Some("{}")).is_empty() && stamps_of(None).is_empty());
        let decl = |id: &str| UnitDecl { id: id.into(), path: format!("Workspace.{id}"), class: "Model".into(), owned: true, note: None };
        let lu = |id: &str, blob: &str| LandUnit { decl: decl(id), file: format!("world/units/{id}.rbxm"), refs_file: String::new(), joints_file: String::new(), blob: Some(blob.into()), refs: vec![], joints: vec![] };
        let units = vec![lu("a", "b1"), lu("b", "b2")];
        let mut stamps = Stamps::new();
        stamps.insert("a".into(), Stamp { path: "Workspace.a".into(), blob: "b1".into(), fp: "f".into(), sha: "s".into(), refs: None, left: None, settled: None, live: vec![] });
        let ids = |v: Vec<&LandUnit>| v.iter().map(|o| o.decl.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(pending(&units, &stamps, None, None)), vec!["b"]);
        assert_eq!(ids(pending(&units, &stamps, Some(&[]), None)), vec!["a", "b"]);
        assert_eq!(ids(pending(&units, &stamps, Some(&["a".to_string()]), None)), vec!["a", "b"]);
        stamps.get_mut("a").unwrap().path = "Workspace.Moved".into();
        assert_eq!(ids(pending(&units, &stamps, None, None)), vec!["a", "b"]);
        assert!(check_replace(&units, Some(&["c".to_string()])).unwrap_err().contains("units: a, b"));
        assert!(check_replace(&units, Some(&[])).is_ok());
        let t = parse_take(&["a/x1.Color".into(), "b/y2".into(), "a/x1.@label".into()], &units).unwrap();
        assert_eq!(t[0], ("a".into(), "x1".into(), "Color".into()));
        assert_eq!(t[1], ("b".into(), "y2".into(), "*".into()));
        assert_eq!(t[2].2, "@label");
        assert!(parse_take(&["zz/x.Color".into()], &units).is_err());
        assert!(parse_take(&["a".into()], &units).is_err());
    }

    /// The land's assets check over a Tree holding Opaque MeshContent: refused, and with
    /// `--force` a warning instead (design world.md 9, 10).
    #[test]
    fn opaque_mesh_content_refuses_the_unit_and_force_lands_it_with_a_warning() {
        let opaque = Tree::read(&crate::world::tree::tests::mesh_unit_with(3)).unwrap();
        let why = local_content_check("hut", &opaque, false).unwrap_err();
        assert!(why.contains("unit hut holds content that isn't uploaded (Opaque MeshContent at Hut.Roof)") && why.contains("gate world assets hut") && why.contains("--force"), "{why}");
        assert!(!why.contains("doesn't upload"), "{why}");
        // what gate world assets has no upload for: set by hand, the command isn't offered
        let mut sky = opaque.clone();
        (sky.local_content[0].class, sky.local_content[0].prop) = ("Sky".into(), "SkyboxUpContent".into());
        let by_hand = local_content_check("hut", &sky, false).unwrap_err();
        assert!(by_hand.contains("gate world assets doesn't upload Opaque SkyboxUpContent") && !by_hand.contains("gate world assets hut in a copy"), "{by_hand}");
        let w = local_content_check("hut", &opaque, true).unwrap().expect("a warning");
        assert!(w.starts_with("hut: --force lands content that isn't uploaded"), "{w}");
        let object = Tree::read(&crate::world::tree::tests::mesh_unit_with(2)).unwrap();
        assert!(local_content_check("hut", &object, false).unwrap_err().contains("Object MeshContent at Hut.Roof"));
        let plain = Tree::read(&crate::world::tree::tests::mesh_unit()).unwrap();
        assert_eq!(local_content_check("hut", &plain, false), Ok(None));
        // new asset ids: those no known set holds
        let mine = plain.asset_ids();
        assert!(new_asset_warning("hut", &mine, &[&BTreeSet::new()]).unwrap().contains("hut: new asset ids: 4242"));
        assert_eq!(new_asset_warning("hut", &mine, &[&BTreeSet::new(), &[4242].into_iter().collect()]), None);
        // with --force the Roof's local content doesn't hide the Door's new asset id
        assert!(new_asset_warning("hut", &opaque.asset_ids(), &[&BTreeSet::new()]).unwrap().contains("hut: new asset ids: 4242"));
    }

    /// assets.json sits beside `units/`, also when the world folder is the repo root.
    #[test]
    fn assets_json_path_beside_the_units_folder() {
        assert_eq!(assets_path("world/units/hut.rbxm").as_deref(), Some("world/assets.json"));
        assert_eq!(assets_path("game/world/units/hut.rbxm").as_deref(), Some("game/world/assets.json"));
        assert_eq!(assets_path("units/hut.rbxm").as_deref(), Some("assets.json"));
        assert_eq!(assets_path("hut.rbxm"), None);
    }
}

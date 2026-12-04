//! `gate land`'s world part (design `docs/design/world.md` W4, first slice W4a: owned units).
//!
//! A unit declared `"owned": true` in `world/units.json` belongs to the code: agents build it in
//! their copies, and people don't hand-edit inside it in the shared place. `gate land` lands
//! every owned unit whose file in `main` changed since the last land (or that has never landed),
//! after the code push and under the same lease and record:
//!
//! - **Whole-unit, Studio's bytes.** The plugin deserializes `main`'s file exactly as git holds
//!   it (never an rbxm written from Rust) and puts it at the unit's path, replacing the live one.
//! - **Compare-and-swap against the last land.** The place's landed record (`GateLanded_<repoId>`,
//!   `world.units`) stamps each unit with `{path, blob, fp, sha}`: where it went, the git blob
//!   that landed, the [`fingerprint`](super::tree::Tree::fingerprint) of the unit as the shared
//!   Studio serialized it right after, and the commit. A land reads the live unit and replaces it
//!   only when its fingerprint still equals the stamp (nobody changed it since), or inserts it
//!   when it has no stamp and nothing occupies its path. A person's edit refuses that unit, with
//!   what differs; `--replace` lands it anyway (the person's yes).
//! - **Derived subtrees** (`GeneratedFolder` under `ProceduralModel`) are outside the
//!   fingerprint, so Studio regenerating them is never a person's edit.
//! - **The stamp is what gate wrote.** The plugin serializes each unit right after writing it,
//!   before anything yields; the stamp records that. If the settled serialization differs
//!   outside derived subtrees, someone edited it during the land: `changedDuringLand`, exit 2,
//!   and the next land that changes the unit refuses it with the edit as the diff.
//! - **Per unit, code first.** Code lands first (as before); a refused unit doesn't stop the
//!   others or the code: the record moves to `main` with the stamps of what landed, the refused
//!   units keep their old stamps, and the land exits 2 listing them. The next land retries just
//!   those (code already landed: nothing is built or pushed).
//! - **References out of the unit** (`units/<id>.refs.json`) are pointed again after every unit
//!   of the land is written (so references between units resolve), by target path; a missing
//!   target is a warning. Units this land doesn't write whose references point into a replaced
//!   one get those (and only those left pointing at the destroyed instance) pointed again. The
//!   stamp keeps the references the place holds after the land, and a person re-pointing one
//!   counts as an edit.
//! - **Nothing after the write fails the land.** A unit written but not read back is
//!   `unstamped` (its old stamp stays; exit 2), never "nothing was written".
//!
//! Stamps live in the record, not on the unit's root: a `ProceduralModel` may regenerate when its
//! root changes, and the record is already read in the land's first step and written under the
//! lease, as one compare-and-swap.

use super::cli::{apply_job, fetch_blob, result_for, results, run_job, Work};
use super::diff::changes;
use super::files::{parse_refs, parse_units, OutRef, UnitDecl};
use super::tree::Tree;
use crate::land::{git, git_bytes, Repo};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;

/// One unit's stamp in the landed record (`world.units.<id>`).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Stamp {
    /// Where it was landed (`Workspace.Map.Harbor`). A stamp for another path doesn't count.
    pub path: String,
    /// The git blob of `units/<id>.rbxm` that landed.
    pub blob: String,
    /// The unit's fingerprint as the shared Studio serialized it right after the land.
    pub fp: String,
    /// The commit it landed from.
    pub sha: String,
    /// The references out of the unit the place held right after the land (sorted). They
    /// serialize as nil, so the fingerprint can't see a person re-point one: the next land
    /// compares these. None in a stamp from before they were kept (not compared).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refs: Option<Vec<OutRef>>,
}

pub type Stamps = BTreeMap<String, Stamp>;

/// The stamps in a landed record's text (`world.units`); none when absent or unreadable.
pub fn stamps_of(record: Option<&str>) -> Stamps {
    record
        .and_then(|t| serde_json::from_str::<Value>(t).ok())
        .and_then(|v| v.pointer("/world/units").cloned())
        .and_then(|u| serde_json::from_value(u).ok())
        .unwrap_or_default()
}

/// An owned unit as `main` has it.
#[derive(Clone, Debug)]
pub struct Owned {
    pub decl: UnitDecl,
    /// `units/<id>.rbxm`, relative to the repo's top.
    pub file: String,
    /// Its git blob at the tip; None when the tip has no such file.
    pub blob: Option<String>,
    pub refs: Vec<OutRef>,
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

/// The owned units at `tip`, read from git (the project file `project_rel`, its `gate.world`
/// folder, `units.json`, the unit files and their refs sidecars). None declared: empty.
pub fn owned_at(repo: &Repo, tip: &str, project_rel: &str) -> Result<Vec<Owned>, String> {
    let show = |path: &str| git(&repo.here, &["show", &format!("{tip}:{path}")]).ok();
    let Some(text) = show(project_rel) else { return Ok(vec![]) };
    let Ok(v) = serde_json::from_str::<Value>(&text) else { return Ok(vec![]) };
    let Some(world) = v.pointer("/gate/world").and_then(Value::as_str).filter(|s| !s.is_empty()) else { return Ok(vec![]) };
    let folder = project_rel.rsplit_once('/').map(|(a, _)| a).unwrap_or("");
    let dir = join_rel(folder, world);
    let units_path = join_rel(&dir, "units.json");
    let Some(units) = show(&units_path) else { return Ok(vec![]) };
    let label = format!("{units_path} in {}", &tip[..tip.len().min(7)]);
    let mut out = vec![];
    for decl in parse_units(&units, &label)?.into_iter().filter(|u| u.owned) {
        let file = join_rel(&dir, &format!("units/{}.rbxm", decl.id));
        let blob = git(&repo.here, &["rev-parse", "--verify", "--quiet", &format!("{tip}:{file}")]).ok().filter(|b| !b.is_empty());
        let refs_path = join_rel(&dir, &format!("units/{}.refs.json", decl.id));
        let refs = match show(&refs_path) {
            Some(t) => parse_refs(&t, &refs_path)?,
            None => vec![],
        };
        out.push(Owned { decl, file, blob, refs });
    }
    Ok(out)
}

/// Whether `--replace` names `id` (no names: every owned unit).
fn forced(replace: Option<&[String]>, id: &str) -> bool {
    replace.is_some_and(|r| r.is_empty() || r.iter().any(|x| x == id))
}

/// `--replace` names that aren't owned units at the tip, as an error that says what to do.
pub fn check_replace(owned: &[Owned], replace: Option<&[String]>) -> Result<(), String> {
    let bad: Vec<&String> = replace.unwrap_or_default().iter().filter(|r| !owned.iter().any(|o| &o.decl.id == *r)).collect();
    if bad.is_empty() {
        return Ok(());
    }
    let names: Vec<&str> = owned.iter().map(|o| o.decl.id.as_str()).collect();
    Err(format!(
        "--replace {}: not an owned unit in main's world/units.json (owned: {}). Name owned unit ids, or --replace alone for all of them",
        bad.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(","),
        if names.is_empty() { "none".to_string() } else { names.join(", ") }
    ))
}

/// The owned units this land has work for: never landed, a new file or path since the last
/// land, or named by `--replace`.
pub fn pending<'a>(owned: &'a [Owned], stamps: &Stamps, replace: Option<&[String]>) -> Vec<&'a Owned> {
    owned
        .iter()
        .filter(|o| {
            let landed = stamps.get(&o.decl.id).is_some_and(|s| s.path == o.decl.path && o.blob.as_deref() == Some(s.blob.as_str()));
            forced(replace, &o.decl.id) || !landed
        })
        .collect()
}

/// Where a land's world part runs.
pub struct LandCtx<'a> {
    pub port: u16,
    pub place: u64,
    pub repo: &'a Repo,
    pub tip: &'a str,
    pub dry_run: bool,
    pub replace: Option<&'a [String]>,
}

/// What the world part did: one JSON object per unit, the stamps to record (all of them, the
/// untouched ones carried over), warnings, and the exit code it asks for (0, or 2 when a unit
/// was refused or not applied).
pub struct Outcome {
    pub units: Vec<Value>,
    pub stamps: Stamps,
    pub warnings: Vec<String>,
    pub code: i32,
}

fn short(s: &str) -> &str {
    &s[..s.len().min(7)]
}

fn texts(list: &[Value]) -> Vec<String> {
    list.iter().filter_map(|c| c["text"].as_str().map(String::from)).collect()
}

/// A live unit as the read job found it: the plugin's result, its serialization (when found)
/// and the references out of it (sorted).
type Live = (Value, Option<Vec<u8>>, Option<Vec<OutRef>>);

/// What one pending unit becomes.
enum Decision {
    Insert,
    Replace { expect_fp: String, over_edits: bool },
    /// Live already holds `main`'s file (fingerprint): stamp it, write nothing.
    AlreadyThere { fp: String, refs: Option<Vec<OutRef>> },
    Refuse { error: String, changes: Vec<String> },
}

/// What changed in the outside references, `was` -> `now`, in words (empty: none).
fn ref_changes(was: &[OutRef], now: &[OutRef]) -> Vec<String> {
    let key = |r: &OutRef| (r.instance.clone(), r.property.clone());
    let mut keys: Vec<(String, String)> = was.iter().chain(now).map(key).collect();
    keys.sort();
    keys.dedup();
    let target = |list: &[OutRef], k: &(String, String)| list.iter().find(|r| key(r) == *k).map(|r| r.target.clone()).unwrap_or_else(|| "(empty)".into());
    keys.iter()
        .filter_map(|k| {
            let (a, b) = (target(was, k), target(now, k));
            (a != b).then(|| format!("reference {}.{}: {a} -> {b}", k.0, k.1))
        })
        .collect()
}

fn sorted(mut v: Vec<OutRef>) -> Vec<OutRef> {
    v.sort();
    v.dedup();
    v
}

/// Lands the `pending` owned units (of `owned`, every owned unit in main) into the shared place
/// (see the module doc). `stamps` is what the record holds now. Errors before anything is
/// written (no serve, a read that never finished) end the land with exit 1, and so does an apply
/// job that never reported (whether it wrote is unknown then).
pub fn land_world(c: &LandCtx, owned: &[Owned], pending: &[&Owned], stamps: &Stamps) -> Result<Outcome, String> {
    let mut out = Outcome { units: vec![], stamps: stamps.clone(), warnings: vec![], code: 0 };
    if pending.is_empty() {
        return Ok(out);
    }
    let target = json!({"place": c.place, "shared": true, "gate": env!("CARGO_PKG_VERSION")});
    // main's files, exactly as git holds them
    let mut ours: BTreeMap<String, (Vec<u8>, Tree)> = BTreeMap::new();
    let mut units: BTreeMap<String, Value> = BTreeMap::new();
    for o in pending {
        let id = &o.decl.id;
        let mut v = json!({"id": id, "path": o.decl.path, "blob": o.blob, "refs": o.refs});
        match &o.blob {
            None => {
                v["state"] = json!("refused");
                v["error"] = json!(format!("main has no file for owned unit {id} ({}): pull it in a copy (gate world pull {id}), commit, fast-forward main and land again", o.file));
            }
            Some(blob) => {
                let bytes = git_bytes(&c.repo.here, &["cat-file", "blob", blob])?;
                match Tree::read(&bytes) {
                    Ok(t) => {
                        ours.insert(id.clone(), (bytes, t));
                    }
                    Err(e) => {
                        v["state"] = json!("refused");
                        v["error"] = json!(format!("main's {} isn't a unit gate can read ({e}); pull it again in a copy and commit it", o.file));
                    }
                }
            }
        }
        units.insert(id.clone(), v);
    }
    // read the live units (the plugin serializes each, settled, and uploads it)
    let readable: Vec<&&Owned> = pending.iter().filter(|o| ours.contains_key(&o.decl.id)).collect();
    let mut live: BTreeMap<String, Live> = BTreeMap::new();
    if !readable.is_empty() {
        let mut body = target.clone();
        body["kind"] = json!("read");
        body["units"] = json!(readable.iter().map(|o| json!({"id": o.decl.id, "path": o.decl.path})).collect::<Vec<_>>());
        let report = run_job(c.port, &body)?;
        let job = report["job"].as_u64().unwrap_or(0);
        let rs = results(&report);
        for o in &readable {
            let r = result_for(&rs, &o.decl.id).cloned().unwrap_or(json!({"error": "the plugin didn't report this unit"}));
            if let Some(e) = r["error"].as_str() {
                return Err(format!("reading unit {} in the shared place: {e}", o.decl.id));
            }
            let bytes = if r["found"] == true { Some(fetch_blob(c.port, job, &o.decl.id)?) } else { None };
            let refs: Option<Vec<OutRef>> = r.get("refs").filter(|v| v.is_array()).and_then(|v| serde_json::from_value(v.clone()).ok()).map(sorted);
            live.insert(o.decl.id.clone(), (r, bytes, refs));
        }
    }
    // decide
    let mut work: Vec<Work> = vec![];
    let mut decided: BTreeMap<String, Decision> = BTreeMap::new();
    for o in &readable {
        let id = &o.decl.id;
        let (ours_bytes, ours_tree) = &ours[id];
        let (r, bytes, live_refs) = &live[id];
        let stamp = stamps.get(id).filter(|s| s.path == o.decl.path);
        let force = forced(c.replace, id);
        let d = match bytes {
            None => match r["why"].as_str() {
                Some(why) => Decision::Refuse {
                    error: format!("{why}. Something gate doesn't manage is at {} in the shared place: ask the person to move or rename it, or declare unit {id} at another path", o.decl.path),
                    changes: vec![],
                },
                None if stamp.is_some() && !force => Decision::Refuse {
                    error: format!(
                        "{id} was deleted in the shared place since it landed (from {}); gate never brings it back by itself. If it belongs there, `gate land --replace {id}` (with the person's yes); if not, remove it from world/units.json in main",
                        short(&stamp.unwrap().sha)
                    ),
                    changes: vec![],
                },
                None => Decision::Insert,
            },
            Some(b) => {
                let lt = Tree::read(b).map_err(|e| format!("the shared place's serialization of {id} didn't read: {e}"))?;
                let live_fp = lt.fingerprint();
                // a person re-pointing a reference out of the unit: only the stamp can tell
                let refs_moved = match (stamp.and_then(|s| s.refs.as_deref()), live_refs) {
                    (Some(was), Some(now)) => ref_changes(was, now),
                    _ => vec![],
                };
                let live_path = r["path"].as_str().unwrap_or(&o.decl.path);
                let expect_fp = r["fp"].as_str().unwrap_or("").to_string();
                if live_path != o.decl.path {
                    // a replace puts ours where the live unit is: never stamp a path it isn't at
                    Decision::Refuse {
                        error: format!(
                            "{id} is at {live_path} in the shared place, but main declares it at {}; gate land doesn't move units yet (even with --replace). Put the declared path back in world/units.json, or (with the person's yes) move it to {} in the shared Studio and land again",
                            o.decl.path, o.decl.path
                        ),
                        changes: vec![],
                    }
                } else if live_fp == ours_tree.fingerprint() && !force && refs_moved.is_empty() {
                    Decision::AlreadyThere { fp: live_fp, refs: live_refs.clone() }
                } else if stamp.is_some_and(|s| s.fp == live_fp) && refs_moved.is_empty() {
                    Decision::Replace { expect_fp, over_edits: false }
                } else if force {
                    Decision::Replace { expect_fp, over_edits: true }
                } else {
                    // what a person changed: against the file that last landed, when git has it
                    let base = stamp.and_then(|s| git_bytes(&c.repo.here, &["cat-file", "blob", &s.blob]).ok()).and_then(|b| Tree::read(&b).ok());
                    let (against, what) = match &base {
                        Some(bt) => (bt, "what the last land left there"),
                        None => (ours_tree, "main's file (the last land's file isn't in this clone: git fetch)"),
                    };
                    let mut list = texts(&changes(&against.pruned(), &lt.pruned()));
                    list.extend(refs_moved);
                    let error = match stamp {
                        Some(s) => format!(
                            "{id} ({}) was changed in the shared place since it landed from {} ({} change(s) against {what}, under changes); landing main's file would throw those edits away. Owned units aren't edited by hand there: ask who changed it, build the change into the unit in a copy (gate world pull, commit) and land again, or `gate land --replace {id}` with the person's yes",
                            o.decl.path,
                            short(&s.sha),
                            list.len()
                        ),
                        None => format!(
                            "{id} is already in the shared place at {live_path}, but no land of this repo put it there, and it differs from {what} ({} change(s) under changes). `gate land --replace {id}` replaces it with main's file (with the person's yes), or build those changes into the unit in a copy first",
                            list.len()
                        ),
                    };
                    Decision::Refuse { error, changes: list }
                }
            }
        };
        match &d {
            Decision::Insert => work.push(Work {
                spec: json!({"id": id, "path": o.decl.path, "insertUnit": true, "ops": [], "refs": o.refs}),
                blob: true,
                ours: ours_bytes.clone(),
            }),
            Decision::Replace { expect_fp, .. } => work.push(Work {
                spec: json!({"id": id, "path": o.decl.path, "whole": true, "expectFp": expect_fp, "ops": [], "refs": o.refs}),
                blob: true,
                ours: ours_bytes.clone(),
            }),
            _ => {}
        }
        decided.insert(id.clone(), d);
    }
    // Units this land doesn't write whose references point into one it does: a replace destroys
    // the instances they point at, so those references are pointed again too (the plugin only
    // touches the ones left pointing at a destroyed instance).
    let written: Vec<&str> = pending
        .iter()
        .filter(|o| matches!(decided.get(&o.decl.id), Some(Decision::Insert | Decision::Replace { .. })))
        .map(|o| o.decl.path.as_str())
        .collect();
    let into = |t: &str| written.iter().any(|p| t == *p || t.strip_prefix(*p).is_some_and(|rest| rest.starts_with('.')));
    for o in owned {
        let writes = work.iter().any(|w| w.spec["id"] == o.decl.id.as_str());
        let gone = live.get(&o.decl.id).is_some_and(|(r, _, _)| r["found"] != true);
        let landed = stamps.get(&o.decl.id).is_some_and(|s| s.path == o.decl.path);
        let refs: Vec<&OutRef> = o.refs.iter().filter(|r| into(&r.target)).collect();
        if !writes && !gone && landed && !refs.is_empty() {
            work.push(Work { spec: json!({"id": o.decl.id, "path": o.decl.path, "refsOnly": true, "ops": [], "refs": refs}), blob: false, ours: vec![] });
        }
    }
    // write (one apply job: one ChangeHistory recording in the shared Studio)
    let applied = if c.dry_run || !work.iter().any(|w| w.blob) {
        BTreeMap::new()
    } else {
        apply_job(c.port, &target, "apply", &work).map_err(|e| {
            format!("{e}. Whether the shared Studio wrote the owned units is unknown (it may still): the next land reads them, stamps the ones that hold main's file and lists the rest")
        })?
    };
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
    for (id, d) in decided {
        let v = units.get_mut(&id).unwrap();
        let o = pending.iter().find(|o| o.decl.id == id).unwrap();
        let blob = o.blob.clone().unwrap_or_default();
        let stamp = |fp: String, refs: Option<Vec<OutRef>>| Stamp { path: o.decl.path.clone(), blob: blob.clone(), fp, sha: c.tip.to_string(), refs: refs.map(sorted) };
        let unstamped = |v: &mut Value, why: String| {
            v["state"] = json!("unstamped");
            v["error"] = json!(format!(
                "gate wrote {id} into the shared place, but {why}, so it isn't stamped (its old stamp stays). Land again: if it holds main's file it is stamped then; if that land refuses it, the changes listed may be the shared Studio's own serialization: check them in Studio, then `gate land --replace {id}`"
            ));
        };
        match d {
            Decision::Refuse { error, changes } => {
                v["state"] = json!("refused");
                v["error"] = json!(error);
                v["changes"] = json!(changes);
            }
            Decision::AlreadyThere { fp, refs } => {
                v["state"] = json!("alreadyThere");
                v["fp"] = json!(fp);
                if !c.dry_run {
                    out.stamps.insert(id.clone(), stamp(fp, refs));
                }
            }
            Decision::Insert | Decision::Replace { .. } if c.dry_run => {
                v["state"] = json!("planned");
                v["action"] = json!(if matches!(d, Decision::Insert) { "insert" } else { "replace" });
                if let Decision::Replace { over_edits: true, .. } = d {
                    v["overEdits"] = json!(true);
                }
            }
            Decision::Insert | Decision::Replace { .. } => {
                let action = if matches!(d, Decision::Insert) { "inserted" } else { "replaced" };
                if let Decision::Replace { over_edits: true, .. } = d {
                    v["overEdits"] = json!(true);
                }
                let Some(a) = applied.get(&id) else {
                    v["state"] = json!("notApplied");
                    v["error"] = json!("the plugin didn't report this unit; land again");
                    continue;
                };
                for w in &a.ref_warnings {
                    out.warnings.push(format!("{id}: {w}"));
                }
                if let Some(e) = &a.error {
                    if a.written {
                        unstamped(v, format!("then failed ({e})"));
                    } else {
                        v["state"] = json!("notApplied");
                        v["error"] = json!(format!("{e} (nothing of {id} was written; land again)"));
                    }
                    continue;
                }
                // the stamp: what gate wrote, serialized before anything could change it
                if a.now.is_none() {
                    out.warnings.push(format!(
                        "{id}: the plugin didn't upload what it wrote before reading it back, so the stamp is the settled serialization (an edit made during the land would count as gate's)"
                    ));
                }
                let Some(now_bytes) = a.now.as_deref().or(a.after.as_deref()) else {
                    unstamped(v, "the plugin didn't upload what it wrote".to_string());
                    continue;
                };
                let nt = match Tree::read(now_bytes) {
                    Ok(t) => t,
                    Err(e) => {
                        unstamped(v, format!("its serialization didn't read ({e})"));
                        continue;
                    }
                };
                let fp = nt.fingerprint();
                v["state"] = json!(action);
                v["fp"] = json!(fp);
                let (_, ot) = &ours[&id];
                if fp != ot.fingerprint() {
                    let drift = texts(&changes(&ot.pruned(), &nt.pruned()));
                    out.warnings.push(format!("{id}: landed, but the shared Studio serializes it differently from main's file ({} change(s) under drift); the stamp records what it holds now", drift.len()));
                    v["drift"] = json!(drift);
                }
                // settled differently outside derived subtrees: someone edited it meanwhile
                if let Some(Ok(at)) = a.after.as_deref().filter(|_| a.now.is_some()).map(Tree::read) {
                    if at.fingerprint() != fp {
                        let mut during = texts(&changes(&nt.pruned(), &at.pruned()));
                        if during.is_empty() {
                            during.push("a property gate can't decode changed (compared by its bytes)".into());
                        }
                        v["state"] = json!("changedDuringLand");
                        v["landed"] = json!(action);
                        v["error"] = json!(format!(
                            "{id} was {action}, then changed in the shared place while gate read it back ({} change(s) under changes): a person's edit. The stamp records what gate wrote, so the next land that changes {id} refuses it and shows that edit; ask who changed it, and build the change into the unit if it should stay",
                            during.len()
                        ));
                        v["changes"] = json!(during);
                    }
                }
                out.stamps.insert(id.clone(), stamp(fp, a.refs.clone()));
            }
        }
    }
    out.units = pending.iter().map(|o| units[&o.decl.id].clone()).collect();
    if out.units.iter().any(|u| matches!(u["state"].as_str(), Some("refused" | "notApplied" | "unstamped" | "changedDuringLand"))) {
        out.code = 2;
    }
    Ok(out)
}

/// The world part of a land in words (text mode).
pub fn text(units: &[Value]) -> String {
    let mut t = String::new();
    for u in units {
        let id = u["id"].as_str().unwrap_or("?");
        let state = u["state"].as_str().unwrap_or("?");
        let words = match (state, u["action"].as_str()) {
            ("planned", Some(a)) => format!("would {a}"),
            ("alreadyThere", _) => "already holds main's file (stamped)".to_string(),
            (s, _) => s.to_string(),
        };
        let over = if u["overEdits"] == true { " (over Studio edits, --replace)" } else { "" };
        t.push_str(&format!("  unit {id} ({}): {words}{over}\n", u["path"].as_str().unwrap_or("?")));
        if let Some(e) = u["error"].as_str() {
            t.push_str(&format!("    {e}\n"));
        }
        for c in u["changes"].as_array().into_iter().flatten().take(20) {
            t.push_str(&format!("    {}\n", c.as_str().unwrap_or("")));
        }
    }
    t
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_join_and_stamps_read() {
        assert_eq!(join_rel("", "world"), "world");
        assert_eq!(join_rel("game", "./world"), "game/world");
        assert_eq!(join_rel("game/x", "../world/units.json"), "game/world/units.json");
        let rec = r#"{"sha":"a","world":{"units":{"shelf":{"path":"Workspace.Shelf","blob":"b","fp":"f","sha":"a"}}}}"#;
        let s = stamps_of(Some(rec));
        assert_eq!(s["shelf"].path, "Workspace.Shelf");
        assert!(stamps_of(Some("{}")).is_empty() && stamps_of(None).is_empty());
        let decl = |id: &str| UnitDecl { id: id.into(), path: format!("Workspace.{id}"), class: "Model".into(), owned: true, note: None };
        let owned = vec![
            Owned { decl: decl("a"), file: "world/units/a.rbxm".into(), blob: Some("b1".into()), refs: vec![] },
            Owned { decl: decl("b"), file: "world/units/b.rbxm".into(), blob: Some("b2".into()), refs: vec![] },
        ];
        let mut stamps = Stamps::new();
        stamps.insert("a".into(), Stamp { path: "Workspace.a".into(), blob: "b1".into(), fp: "f".into(), sha: "s".into(), refs: None });
        let ids = |v: Vec<&Owned>| v.iter().map(|o| o.decl.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(pending(&owned, &stamps, None)), vec!["b"]);
        assert_eq!(ids(pending(&owned, &stamps, Some(&[]))), vec!["a", "b"]);
        assert_eq!(ids(pending(&owned, &stamps, Some(&["a".to_string()]))), vec!["a", "b"]);
        stamps.get_mut("a").unwrap().path = "Workspace.Moved".into();
        assert_eq!(ids(pending(&owned, &stamps, None)), vec!["a", "b"]);
        assert!(check_replace(&owned, Some(&["c".to_string()])).unwrap_err().contains("owned: a, b"));
        assert!(check_replace(&owned, Some(&[])).is_ok());
    }
}

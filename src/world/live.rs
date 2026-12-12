//! Live reads of world units in the **real** shared place (not a copy): the settled bytes the
//! shared Studio's plugin serializes, and the sidecars (`refs`, `joints`) a pull would write.
//!
//! This is the read the shared-place features build on (roadmap R6):
//!
//! - `gate world pull <unit> --from shared` (`super::cli::pull_shared`) reads through a `pull`
//!   job, which also gives hand-added instances ids under the land lease; its per-unit answer
//!   has the same shape as this read's.
//! - The world mirror (W9) and `gate copy refresh --paths` call [`read_shared`]: it only reads.
//!   No lease, no ids, no marks, no ChangeHistory recording, nothing written to the place.
//!
//! **The job:** `POST /gate/world {place, shared: true, kind: "read", gate, live: {budget},
//! units: [{id, path, byPath?}]}`. Serve queues it in the place's push slot only when the
//! connected plugin says [`LIVE_READ_FEATURE`] in `begin`'s features (else 409, with what to
//! do); `gate land`'s own shared reads carry no `live` and still run on older plugins
//! (`worldLand`). The plugin finds each unit by its `GateUnit` mark (or, with `byPath`, the
//! instance at `path`, marked or not), counts what would serialize first and skips a unit over
//! the budget's instance count without serializing it (the freeze is the cost, W-S6), then
//! serializes it settled, in place and parented (serialize until two passes agree), and answers
//! `{unit, found, fp, path, refs, joints, blob}`; `{unit, found: false, why}` when it isn't
//! there; `{unit, found: true, overBudget: {instances | bytes, limit}}` when it is too big.
//! `unuploaded` lists meshes and images made in that Studio and never uploaded: Studio
//! serializes them as None, so the bytes lack them ([`LiveFound::unuploaded`]; copy refresh
//! refuses such a unit, the mirror holds it).
//!
//! **The budget** is [`BUDGET`], one constant for every serialization gate asks of a person's
//! Studio unprompted (the mirror). A command a person or agent runs on purpose (land, adopt,
//! pull) only warns above it (`super::land::size_warning`). The numbers are W-S6's (design 13):
//! the instance count drives the freeze, about 3.5 ms per 1,000 instances to serialize and twice
//! that to deserialize, so 10,000 keeps each step under about 100 ms; bytes are cheap to
//! serialize (about 3 ms per MB) and the byte limit is for the upload and git.

use super::cli::{fetch_blob, result_for, results, run_job};
use super::files::{Joint, OutRef};
use super::tree::Tree;
use serde_json::{json, Value};

/// What a plugin that answers [`read_shared`]'s job says in `begin`'s features: shared reads
/// with `joints`, the budget check and `byPath`.
pub const LIVE_READ_FEATURE: &str = "liveRead";

/// What a plugin that takes `gate world pull --from shared` (a `pull` job in the real place,
/// under the land lease) says in `begin`'s features.
pub const PULL_SHARED_FEATURE: &str = "pullShared";

/// What a plugin that takes part in the world mirror (W9) says in `begin`'s features: it tracks
/// which landed units changed (only when serve hands it the mirror's units, the switch being
/// on), reports them in its `scripts` posts (`worldDirty`), and refuses a mirror read (`live:
/// {mirror: true}`) while a land lease is held. See `super::mirror`.
pub const MIRROR_FEATURE: &str = "worldMirror";

/// How big a unit may be before serializing it would freeze a person's Studio noticeably.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Budget {
    /// Instances that serialize (archivable, derived subtrees included: they serialize too, and
    /// `Tree::nodes` counts them), counted before serializing.
    pub instances: usize,
    /// Bytes of the serialization (known only after it).
    pub bytes: usize,
}

/// The freeze budget (design 3.2 and 5.4b; set by W-S6 on the biggest place gate serves, 10,422
/// instances in its whole map: a serialize of 10,000 instances took about 35 ms, a deserialize
/// about 65 ms).
pub const BUDGET: Budget = Budget { instances: 10_000, bytes: 4 * 1024 * 1024 };

/// Above this many instances one whole-unit write freezes a Studio for more than 100 ms (W-S6:
/// the deserialize alone passes 100 ms at about 15,000 instances, a serialize at about 25,000).
/// Commands only warn, in stronger words, above it.
pub const STRONG_WARN_INSTANCES: usize = 15_000;

impl Budget {
    /// The job's `live.budget`.
    pub fn json(&self) -> Value {
        json!({"instances": self.instances, "bytes": self.bytes})
    }
}

/// One unit (or subtree) to read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveSpec {
    /// The unit id (for a subtree that isn't a unit: any name, unique in the read).
    pub id: String,
    /// Where it is: `Workspace.Map.Harbor`.
    pub path: String,
    /// Read the instance at `path` whether or not it is marked `GateUnit` (for subtrees that
    /// aren't units, `copy refresh --paths`). Without it the unit is found by its mark, else at
    /// `path` only when that instance is marked as this unit.
    pub by_path: bool,
}

impl LiveSpec {
    pub fn unit(id: &str, path: &str) -> LiveSpec {
        LiveSpec { id: id.into(), path: path.into(), by_path: false }
    }
}

/// What the shared place holds for one unit.
#[derive(Clone, Debug)]
pub enum LiveUnit {
    /// Serialized, settled.
    Found(Box<LiveFound>),
    /// Not in the place (`why` says what is there instead, when the plugin knows).
    Missing { id: String, why: Option<String> },
    /// Over the budget: not serialized (`instances`) or not uploaded (`bytes`).
    OverBudget { id: String, what: String, count: u64, limit: u64 },
    /// The plugin couldn't read it.
    Failed { id: String, error: String },
}

/// A unit as the shared place holds it now.
#[derive(Clone, Debug)]
pub struct LiveFound {
    pub id: String,
    /// Studio's bytes, verbatim: what `units/<id>.rbxm` would hold.
    pub bytes: Vec<u8>,
    pub tree: Tree,
    /// The plugin's fingerprint of `bytes` (FNV, as stamps use).
    pub fp: String,
    /// Where it is now (a renamed or moved root has moved its path).
    pub path: String,
    /// References out of the unit (`units/<id>.refs.json`), sorted.
    pub refs: Vec<OutRef>,
    /// Joints to parts outside the unit (`units/<id>.joints.json`): serialization drops them.
    pub joints: Vec<Joint>,
    /// Content made in that Studio and never uploaded (`[{path, gid?, class, property, kind}]`): it is
    /// empty in `bytes`, so nobody may take them for what the place holds without a word.
    pub unuploaded: Vec<Value>,
    /// The plugin's answer as it came (for fields a caller wants that this type doesn't name).
    pub raw: Value,
}

impl LiveUnit {
    pub fn id(&self) -> &str {
        match self {
            LiveUnit::Found(f) => &f.id,
            LiveUnit::Missing { id, .. } | LiveUnit::OverBudget { id, .. } | LiveUnit::Failed { id, .. } => id,
        }
    }
}

/// The job body [`read_shared`] sends (one job for every unit).
pub fn read_body(place: u64, units: &[LiveSpec], budget: Option<Budget>) -> Value {
    let spec: Vec<Value> = units
        .iter()
        .map(|u| {
            let mut s = json!({"id": u.id, "path": u.path});
            if u.by_path {
                s["byPath"] = json!(true);
            }
            s
        })
        .collect();
    let mut live = json!({});
    if let Some(b) = budget {
        live["budget"] = b.json();
    }
    json!({"place": place, "shared": true, "kind": "read", "gate": env!("CARGO_PKG_VERSION"), "live": live, "units": spec})
}

/// Reads `units` in the shared place `place` through gate serve on `port`: one read job, the
/// plugin's settled serialization and sidecars per unit. Writes nothing anywhere (no lease
/// needed; a land holding one doesn't stop it, it waits for the place's push slot like any
/// job). `budget`: units above it come back [`LiveUnit::OverBudget`] without being serialized
/// (pass `Some(BUDGET)` for anything gate does unasked).
///
/// Errors (the whole read): serve unreachable, no Studio connected, a plugin without
/// [`LIVE_READ_FEATURE`] (serve's 409 says to update it), the job timing out.
pub fn read_shared(port: u16, place: u64, units: &[LiveSpec], budget: Option<Budget>) -> Result<Vec<LiveUnit>, String> {
    if units.is_empty() {
        return Ok(vec![]);
    }
    let report = run_job(port, &read_body(place, units, budget))?;
    let job = report["job"].as_u64().unwrap_or(0);
    let rs = results(&report);
    Ok(units.iter().map(|u| decode(port, job, result_for(&rs, &u.id), &u.id)).collect())
}

/// One unit's answer from a shared read job (`job` on serve `port`), its blob fetched.
pub fn decode(port: u16, job: u64, r: Option<&Value>, id: &str) -> LiveUnit {
    decode_with(r, id, || fetch_blob(port, job, id))
}

/// One unit's answer, its blob from `blob` (asked only when the answer says it was uploaded):
/// [`decode`] fetches it from serve; serve's own mirror takes it from the job it holds.
pub fn decode_with(r: Option<&Value>, id: &str, blob: impl FnOnce() -> Result<Vec<u8>, String>) -> LiveUnit {
    let Some(r) = r else {
        return LiveUnit::Failed { id: id.into(), error: "the plugin didn't report this unit".into() };
    };
    let failed = |e: String| LiveUnit::Failed { id: id.into(), error: e };
    if let Some(e) = r["error"].as_str() {
        return failed(e.into());
    }
    if r["found"] != true {
        return LiveUnit::Missing { id: id.into(), why: r["why"].as_str().map(String::from) };
    }
    if let Some(o) = r["overBudget"].as_object() {
        let (what, count) = o.iter().find(|(k, _)| *k != "limit").map(|(k, v)| (k.clone(), v.as_u64().unwrap_or(0))).unwrap_or(("instances".into(), 0));
        return LiveUnit::OverBudget { id: id.into(), what, count, limit: o.get("limit").and_then(Value::as_u64).unwrap_or(0) };
    }
    let bytes = match blob() {
        Ok(b) => b,
        Err(e) => return failed(e),
    };
    let tree = match Tree::read(&bytes) {
        Ok(t) => t,
        Err(e) => return failed(format!("the shared place's serialization of {id} didn't read: {e}")),
    };
    // a plugin without the sidecars is an older one: never guess them from the worktree
    let mut refs: Vec<OutRef> = match r.get("refs").map(|v| serde_json::from_value(v.clone())) {
        Some(Ok(l)) => l,
        Some(Err(e)) => return failed(format!("the plugin's references for {id} didn't read ({e}); run gate plugin install")),
        None => return failed(format!("the plugin sent no references for {id}: it is older than this gate; run gate plugin install on that PC and restart its Studio")),
    };
    refs.sort();
    refs.dedup();
    let joints: Vec<Joint> = match r.get("joints").map(|v| serde_json::from_value(v.clone())) {
        Some(Ok(l)) => l,
        Some(Err(e)) => return failed(format!("the plugin's joints for {id} didn't read ({e}); run gate plugin install")),
        None => return failed(format!("the plugin sent no joints for {id}: it is older than this gate; run gate plugin install on that PC and restart its Studio")),
    };
    LiveUnit::Found(Box::new(LiveFound {
        id: id.into(),
        fp: r["fp"].as_str().unwrap_or_default().into(),
        path: r["path"].as_str().unwrap_or_default().into(),
        bytes,
        tree,
        refs,
        joints,
        unuploaded: super::cli::unuploaded_of(r),
        raw: r.clone(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_body_names_the_budget_and_by_path_only_when_asked() {
        let units = [LiveSpec::unit("shelf", "Workspace.Shelf"), LiveSpec { id: "dock".into(), path: "Workspace.Dock".into(), by_path: true }];
        let b = read_body(7, &units, Some(BUDGET));
        assert_eq!((b["place"].as_u64(), b["shared"].as_bool(), b["kind"].as_str()), (Some(7), Some(true), Some("read")));
        assert_eq!(b["live"]["budget"], json!({"instances": 10_000, "bytes": 4 * 1024 * 1024}));
        assert!(b["units"][0].get("byPath").is_none());
        assert_eq!(b["units"][1]["byPath"], true);
        // no budget: still a live read (the feature check keys on `live`), with no limit
        assert_eq!(read_body(7, &units, None)["live"], json!({}));
    }

    #[test]
    fn decode_says_missing_over_budget_and_failed_without_fetching() {
        let m = decode(1, 0, Some(&json!({"unit": "u", "found": false, "why": "nothing at Workspace.U"})), "u");
        assert!(matches!(&m, LiveUnit::Missing { why: Some(w), .. } if w.contains("nothing")), "{m:?}");
        let o = decode(1, 0, Some(&json!({"unit": "u", "found": true, "overBudget": {"instances": 9000, "limit": 5000}})), "u");
        assert!(matches!(&o, LiveUnit::OverBudget { what, count: 9000, limit: 5000, .. } if what == "instances"), "{o:?}");
        let f = decode(1, 0, Some(&json!({"unit": "u", "error": "boom"})), "u");
        assert!(matches!(&f, LiveUnit::Failed { error, .. } if error == "boom"), "{f:?}");
        assert!(matches!(decode(1, 0, None, "u"), LiveUnit::Failed { .. }));
        assert_eq!(o.id(), "u");
    }
}

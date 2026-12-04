//! `gate serve`: the localhost endpoint the Studio plugins talk to.
//!
//! One serve handles several places at once (a lobby and a game place, say). Each served
//! project is bound to the places in its `servePlaceIds`; every Studio's plugin gets its own
//! session, keyed by its place id. A second Studio for a place that already has a live session
//! is refused.
//!
//! Protocol (mirror part):
//! - `GET  /gate/hello`   -> `{gate, protocol, places}`
//! - `POST /gate/begin`   `{protocol, placeId, placeName, userId, client}` -> `{ok, session}`;
//!   starts a fresh copy of that place. 409 if the place isn't one this gate serves, or another
//!   Studio (a different `client`) holds a live session for the same place.
//! - `POST /gate/scripts` `{session, scripts:[ScriptMsg], removed:[id], claims?, initialDone}`.
//!   During the first upload nothing is committed; the chunk with `initialDone` commits the
//!   whole snapshot. After that, changes are committed once Studio has been quiet for `quiet`,
//!   or at the latest `max_wait` after the first one. 409 `unknown session` tells the plugin to
//!   begin again (gate restarted, or the plugin was replaced).
//! - `GET  /gate/status`  -> every place: its session, mirror commits and last push.
//!
//! The mirror is one repo with a branch `studio/<placeId>` per place. Commits for different
//! places share its working tree, so they run one at a time (under the serve's lock), each
//! switching to its place's branch first.
//!
//! Protocol 2 adds delivery (`gate push`):
//! - `POST /gate/push` `{project, adopt, force, dryRun?, place?}` -> `{job, state, placeId,
//!   project, ops, refused, unchanged, merged, ...}`: plans a push of the caller's project file
//!   (`project`, an absolute path, required) against the mirror's view of a place (see
//!   `deliver`). The file must be a served project or one in the same git repo as one (any
//!   worktree of it), and its `servePlaceIds` must list a connected place (a serve's `--place`
//!   pins count only for that served project file). When several connected places qualify, the
//!   one bound to the same served project file wins; otherwise the caller must name `place`.
//!   `dryRun: true` returns the plan (`plan: [{op, path}]`) without queueing anything. 400 for a
//!   missing, unreadable or foreign project; 409 when no Studio is connected, no connected place
//!   is listed, the place is ambiguous, or another push to that place is in flight or landed
//!   while this one was planned (`retry: true` on those: push again shortly). Planning runs
//!   without the serve's lock held, so a slow git never stalls the plugins.
//! - `GET  /gate/push?id=N` -> the job's state and per-op results. The last 32 finished jobs stay
//!   readable after later pushes.
//! - `GET  /gate/outbox?session=S` (plugin, polled) -> `{job, ops}` once per queued job for S's place.
//! - `POST /gate/applied` `{session, job, results:[{ok, reason?}]}` (plugin) -> closes the job.
//!   A job that gate gave up on (no report within 120 s, or Studio reconnected) still takes its
//!   results from the session it was sent to; its report then says `late: true`.
//!
//! Protocol 3 adds folders:
//! - `POST /gate/scripts` also takes `folders: [FolderMsg]` (`{id, chain, gate, foreign}`): every
//!   container carrying the `GateFolder` attribute, and every one a `dir` op found, whether or not
//!   it holds scripts. Their ids share `removed` with scripts. Folders produce no mirror files and
//!   never make the mirror dirty.
//! - Ops: `dir` creates its container with `GateFolder` set, or, finding one there, adopts it
//!   (sets `GateFolder`) when it carries no attributes or tags and holds only stamped scripts and
//!   plain Folders; either way it answers `existed: true` when it was there. `rmdir {path}` deletes
//!   a Folder carrying `GateFolder` only if it is empty and carries no other attribute or tag.
//!
//! Protocol 4 adds swaps (an index file appeared or went, or a script changed class):
//! - `FolderMsg` gains `extras`: the folder carries attributes (besides `GateFolder`) or tags of
//!   its own. Missing counts as true.
//! - Op `swap {path, from, class, source?, stamp?, expect?}`: replaces the instance at `path` (of
//!   class `from`) with a new `class` one and moves every child of the old one into it, then
//!   destroys the old one. From a Folder: only one carrying `GateFolder` and no other attribute
//!   or tag; the new script gets `source` and `stamp`. From a script: only if its Source equals
//!   `expect`, it isn't open in an editor and it carries no attribute or tag but `GateHash`; the
//!   new instance is a Folder marked `GateFolder`, or a script with `source` and `stamp`.
//!   Children keep their ids; their chains change, so the plugin re-sends them.
//!
//! Copies (CLI only, no protocol change; see `studios`): `POST /gate/studio/up {id}`,
//! `POST /gate/studio/down {id}`, `GET /gate/copies`. They run outside the Gate lock. Serve holds
//! every copy Studio's job, runs the watchdog every 5 s, and stops them all when it stops.

use crate::deliver::{self, Objects, Op, PushOpts, Refusal};
use crate::layout::{FolderMsg, Id, Place, ScriptMsg};
use crate::mirror::Mirror;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// A Coord claim, as stored in `ServerStorage.AgentTools.Claims`.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Claim {
    pub card: String,
    pub agent: String,
    pub paths: Vec<String>,
}

/// Claims come from StringValues other agents write, so one malformed entry is dropped
/// rather than failing the whole request.
fn parse_claims(raw: Vec<Value>) -> Vec<Claim> {
    raw.into_iter()
        .filter_map(|v| {
            let card = v.get("card")?.as_str()?.to_string();
            let agent = v.get("agent").and_then(Value::as_str).unwrap_or("").to_string();
            let paths = v
                .get("paths")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(|p| p.as_str().map(String::from)).collect())
                .unwrap_or_default();
            Some(Claim { card, agent, paths })
        })
        .collect()
}

/// What happened to one script since the last commit.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Pending {
    Added(String),
    /// Current path, and the path at the last commit if it has moved since.
    Modified(String, Option<String>),
    Removed(String),
}

impl Pending {
    fn line(&self) -> String {
        match self {
            Pending::Added(p) => format!("A {p}"),
            Pending::Modified(p, Some(old)) if old != p => format!("R {old} -> {p}"),
            Pending::Modified(p, _) => format!("M {p}"),
            Pending::Removed(p) => format!("D {p}"),
        }
    }
}

pub struct Session {
    pub id: String,
    pub client: String,
    pub place_id: u64,
    pub place_name: String,
    pub user_id: Option<u64>,
    pub place: Place,
    pub initial_done: bool,
    snapshot_pending: bool,
    pub dirty: bool,
    pub last_change: Instant,
    first_dirty: Option<Instant>,
    pending: BTreeMap<Id, Pending>,
    /// `Claimed-By:` trailers, fixed when each change arrived.
    credits: BTreeSet<String>,
    pub claims: Vec<Claim>,
    pub last_seen: Instant,
}

impl Session {
    fn mark_dirty(&mut self) {
        self.dirty = true;
        self.last_change = Instant::now();
        self.first_dirty.get_or_insert_with(Instant::now);
    }

    fn credit(&mut self, path: &str) {
        for c in &self.claims {
            for cp in &c.paths {
                if covers(cp, path) {
                    self.credits.insert(format!("Claimed-By: {} {} ({cp})", c.card, c.agent));
                }
            }
        }
    }

    fn clear_pending(&mut self) {
        self.dirty = false;
        self.first_dirty = None;
        self.pending.clear();
        self.credits.clear();
    }

    fn live(&self) -> bool {
        self.last_seen.elapsed() < LIVE
    }
}

/// A project this serve delivers, and the places it is bound to (its `servePlaceIds`, plus
/// `--place` when it is the serve's only project).
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Served {
    pub project: PathBuf,
    pub places: Vec<u64>,
}

/// Mirror bookkeeping for one place; outlives its sessions.
#[derive(Default)]
struct PlaceStats {
    commits: u64,
    last_commit: Option<String>,
    last_error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum JobState {
    Queued,
    Sent,
    Done,
    Failed,
}

pub struct Job {
    pub id: u64,
    pub place_id: u64,
    pub ops: Vec<Op>,
    pub refused: Vec<Refusal>,
    pub unchanged: usize,
    pub merged: Vec<String>,
    pub state: JobState,
    pub sent_at: Option<Instant>,
    /// The plugin session the ops went to; its report is accepted even after gate gave up.
    pub sent_session: Option<String>,
    pub results: Vec<Value>,
    pub error: Option<String>,
    /// The project file this job delivers.
    pub project: PathBuf,
    /// Failed only because Studio was slow or reconnected: a late report may still close it.
    late_ok: bool,
    /// Studio's report came after gate had marked the job failed.
    pub late: bool,
}

fn op_path(op: &Op) -> String {
    op.path().join(".")
}

/// What an op will do, in words an agent can match on: dir, create, update, delete, rmdir or swap.
fn op_kind(op: &Op) -> &'static str {
    match op {
        Op::Dir { .. } => "dir",
        Op::Put { expect: None, .. } => "create",
        Op::Put { .. } => "update",
        Op::Del { .. } => "delete",
        Op::Rmdir { .. } => "rmdir",
        Op::Swap { .. } => "swap",
    }
}

impl Job {
    fn report(&self) -> Value {
        let mut failed = vec![];
        let mut applied = 0;
        let mut existed = 0;
        for (i, r) in self.results.iter().enumerate() {
            if r.get("existed").and_then(Value::as_bool) == Some(true) {
                existed += 1;
            } else if r.get("ok").and_then(Value::as_bool) == Some(true) {
                applied += 1;
            } else {
                let path = self.ops.get(i).map(op_path).unwrap_or_else(|| format!("op {i}"));
                failed.push(json!({"path": path, "reason": r.get("reason").cloned().unwrap_or(Value::Null)}));
            }
        }
        json!({
            "dryRun": false, "job": self.id, "state": self.state, "placeId": self.place_id,
            "ops": self.ops.len(), "applied": applied,
            "failed": failed, "refused": self.refused, "unchanged": self.unchanged + existed,
            "merged": self.merged, "error": self.error, "project": self.project, "late": self.late,
        })
    }

    fn give_up(&mut self, why: &str) {
        self.state = JobState::Failed;
        self.error = Some(why.into());
        self.late_ok = self.sent_session.is_some();
    }
}

/// Seconds a sent job may wait for the plugin's report before it's called failed.
const JOB_TIMEOUT: Duration = Duration::from_secs(120);

/// Finished jobs kept for `GET /gate/push?id=`.
const HISTORY: usize = 32;

/// What to tell someone whose push found no Studio.
pub const NO_STUDIO: &str = "no Studio is connected to this gate serve. Open the place in Studio; the Gate plugin connects by itself (run `gate plugin install` and restart Studio if it isn't installed, and check the Gate button on the Plugins tab is on)";

/// `fs::canonicalize` without Windows' `\\?\` prefix, which git and people don't read.
pub fn canonical(p: &Path) -> std::io::Result<PathBuf> {
    let c = std::fs::canonicalize(p)?;
    let s = c.to_string_lossy();
    match s.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC\\") => Ok(PathBuf::from(rest)),
        _ => Ok(c),
    }
}

/// The git dir shared by every worktree of the repo holding `file`, or None outside git.
/// Local git only: never touches the network.
fn common_dir(file: &Path) -> Option<PathBuf> {
    let folder = file.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(folder)
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let dir = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
    canonical(&dir).ok()
}

/// The push request body: `{project, adopt, force, dryRun?, place?}`.
struct PushRequest {
    project: PathBuf,
    opts: PushOpts,
    dry_run: bool,
    place: Option<u64>,
}

/// What routing a push needs from the Gate, taken under the lock.
struct PushView {
    served: Vec<Served>,
    /// Places with a live, fully uploaded session.
    connected: Vec<u64>,
}

/// Where a push goes.
struct Target {
    place: u64,
    project: PathBuf,
}

/// What planning needs from the Gate, taken under the lock so planning can run without it.
struct PushSnapshot {
    share: bool,
    session: String,
    place_id: u64,
    place: Place,
    /// Pushes installed for this place so far; a change means the plan is stale.
    landed: u64,
}

fn refuse(code: u16, msg: impl Into<String>) -> (u16, Value) {
    (code, json!({"error": msg.into()}))
}

fn retry(msg: impl Into<String>) -> (u16, Value) {
    (409, json!({"error": msg.into(), "retry": true}))
}

fn push_request(body: &[u8]) -> Result<PushRequest, (u16, Value)> {
    let v: Value = serde_json::from_slice(body).map_err(|e| refuse(400, format!("bad push: {e}")))?;
    let project = v
        .get("project")
        .and_then(Value::as_str)
        .filter(|p| !p.is_empty())
        .ok_or_else(|| refuse(400, "the push names no project file (update the gate CLI; it sends --project)"))?;
    let opts = PushOpts {
        adopt: v.get("adopt").and_then(Value::as_bool).unwrap_or(false),
        force: v.get("force").and_then(Value::as_bool).unwrap_or(false),
    };
    Ok(PushRequest {
        project: PathBuf::from(project),
        opts,
        dry_run: v.get("dryRun").and_then(Value::as_bool).unwrap_or(false),
        place: v.get("place").and_then(Value::as_u64),
    })
}

/// Picks the place a project goes to. Runs git, so never call it with the Gate lock held.
fn route(view: &PushView, requested: &Path, place: Option<u64>) -> Result<Target, (u16, Value)> {
    if view.served.is_empty() {
        return Err(refuse(
            409,
            "this gate serve has no project, so it only mirrors. Restart it with --project <file> (one per place's project)",
        ));
    }
    let project = canonical(requested)
        .map_err(|e| refuse(400, format!("project file {}: {e}. Pass --project <file> with the project to push", requested.display())))?;
    let mut same: Option<&Served> = None;
    let mut eligible = false;
    let mut mine: Option<Option<PathBuf>> = None;
    for s in &view.served {
        let Ok(sc) = canonical(&s.project) else { continue };
        if sc == project {
            same = Some(s);
            eligible = true;
            continue;
        }
        if eligible {
            continue;
        }
        if let Some(repo) = common_dir(&sc) {
            if mine.get_or_insert_with(|| common_dir(&project)).as_ref() == Some(&repo) {
                eligible = true;
            }
        }
    }
    if !eligible {
        let list: Vec<String> = view.served.iter().map(|s| s.project.display().to_string()).collect();
        return Err(refuse(
            400,
            format!(
                "{} isn't a project this serve delivers: push one of its projects ({}) or a project in the same git repo as one (another worktree). To deliver this one, restart gate serve with --project {}",
                project.display(),
                list.join(", "),
                project.display()
            ),
        ));
    }
    let ids = crate::project::serve_place_ids(&project).map_err(|e| refuse(400, e))?;
    let allowed = |p: &u64| ids.contains(p) || same.is_some_and(|s| s.places.contains(p));
    let candidates: Vec<u64> = view.connected.iter().copied().filter(allowed).collect();
    if let Some(p) = place {
        if candidates.contains(&p) {
            return Ok(Target { place: p, project });
        }
        if !view.connected.contains(&p) {
            return Err(refuse(
                409,
                format!(
                    "place {p} has no Studio connected (connected: {:?}). Open it in Studio; the Gate plugin connects by itself",
                    view.connected
                ),
            ));
        }
        return Err(refuse(
            409,
            format!("{} doesn't list place {p} in servePlaceIds (it lists {ids:?}); add it so a push can't land in the wrong place", project.display()),
        ));
    }
    match candidates.len() {
        0 if view.connected.is_empty() => Err(refuse(409, NO_STUDIO)),
        0 => Err(refuse(
            409,
            format!(
                "{} doesn't list a connected place in servePlaceIds (it lists {ids:?}; connected: {:?}). Open its place in Studio, or add the place to servePlaceIds so a push can't land in the wrong place",
                project.display(),
                view.connected
            ),
        )),
        1 => Ok(Target { place: candidates[0], project }),
        _ => {
            let bound: Vec<u64> = candidates.iter().copied().filter(|p| same.is_some_and(|s| s.places.contains(p))).collect();
            if bound.len() == 1 {
                return Ok(Target { place: bound[0], project });
            }
            Err(refuse(
                409,
                format!("{} can go to several connected places {candidates:?}; pass --place <id> to pick one", project.display()),
            ))
        }
    }
}

/// Loads the project and plans the push. Runs git (possibly a network fetch for a missing
/// base), so never call it with the Gate lock held.
fn plan_push(snap: &PushSnapshot, target: &Target, opts: PushOpts, dry_run: bool) -> Result<deliver::PlanOut, (u16, Value)> {
    let desired = crate::project::load(&target.project).map_err(|e| refuse(400, e))?;
    let objects = Objects::for_project(&target.project, snap.share);
    let plan = deliver::plan(&desired, &snap.place, &objects, opts);
    if !dry_run {
        if let Err(e) = objects.keep(&plan.keep) {
            eprintln!("gate: couldn't keep merge bases in git: {e}");
        }
    }
    Ok(plan)
}

/// The answer to a `dryRun` push: the job report's shape, plus `plan`, with nothing queued.
fn dry_report(target: &Target, plan: &deliver::PlanOut) -> Value {
    let ops: Vec<Value> = plan
        .ops
        .iter()
        .map(|o| match o {
            Op::Swap { from, class, .. } => json!({"op": "swap", "path": op_path(o), "from": from, "to": class}),
            _ => json!({"op": op_kind(o), "path": op_path(o)}),
        })
        .collect();
    json!({
        "dryRun": true, "job": null, "state": "planned", "placeId": target.place,
        "ops": plan.ops.len(), "plan": ops, "applied": 0, "failed": [], "refused": plan.refused,
        "unchanged": plan.unchanged, "merged": plan.merged, "error": null, "project": target.project, "late": false,
    })
}

/// `POST /gate/push` for a shared Gate: route and plan without the lock, then install the job
/// only if nothing changed meanwhile.
pub fn push(gate: &Mutex<Gate>, body: &[u8]) -> (u16, Value) {
    let req = match push_request(body) {
        Ok(r) => r,
        Err(e) => return e,
    };
    let view = gate.lock().unwrap().push_view();
    let target = match route(&view, &req.project, req.place) {
        Ok(t) => t,
        Err(e) => return e,
    };
    let snap = match gate.lock().unwrap().push_snapshot(target.place, req.dry_run) {
        Ok(s) => s,
        Err(e) => return e,
    };
    match plan_push(&snap, &target, req.opts, req.dry_run) {
        Ok(plan) if req.dry_run => (200, dry_report(&target, &plan)),
        Ok(plan) => gate.lock().unwrap().install(&snap, target, plan),
        Err(e) => e,
    }
}

/// A query value, percent-decoded (Roblox's UrlEncode escapes even `-`).
pub fn query(url: &str, key: &str) -> Option<String> {
    let raw = url.split_once('?')?.1.split('&').find_map(|kv| kv.strip_prefix(key)?.strip_prefix('='))?;
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                match u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("zz"), 16) {
                    Ok(b) => {
                        out.push(b);
                        i += 3;
                        continue;
                    }
                    Err(_) => out.push(b'%'),
                }
            }
            b'+' => out.push(b' '),
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8(out).ok()
}

pub struct Gate {
    pub mirror: Option<Mirror>,
    /// The projects this serve delivers, each bound to its places.
    pub projects: Vec<Served>,
    /// Push `refs/gate/bases` to origin after each push (`--share-bases`).
    pub share_bases: bool,
    /// The push in flight (queued or sent) per place.
    jobs: BTreeMap<u64, Job>,
    /// Finished jobs by id, the last `HISTORY` of them.
    history: BTreeMap<u64, Job>,
    next_job: u64,
    /// Pushes installed per place.
    landed: BTreeMap<u64, u64>,
    /// Places this gate serves. Empty means any (mirror-only serves without --place).
    pub places: Vec<u64>,
    pub quiet: Duration,
    pub max_wait: Duration,
    pub push: bool,
    /// Mirror branches committed since the last `git push`.
    push_owed: BTreeSet<String>,
    /// One session per place.
    pub sessions: BTreeMap<u64, Session>,
    stats: BTreeMap<u64, PlaceStats>,
    /// The most recent mirror error of any place (cleared by the next good commit).
    pub last_error: Option<String>,
    pub commits: u64,
    sessions_started: u64,
    /// The copy supervisor (hidden Studios), when this serve runs copies.
    pub studios: Option<Arc<crate::studios::Studios>>,
    /// Why this serve runs no copies (another serve does); copy routes answer 409 with it.
    pub copies_elsewhere: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Begin {
    protocol: u64,
    place_id: u64,
    #[serde(default)]
    place_name: String,
    #[serde(default)]
    user_id: Option<u64>,
    #[serde(default)]
    client: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Scripts {
    session: String,
    #[serde(default)]
    scripts: Vec<ScriptMsg>,
    #[serde(default)]
    removed: Vec<Id>,
    #[serde(default)]
    folders: Vec<FolderMsg>,
    #[serde(default)]
    claims: Option<Vec<Value>>,
    #[serde(default)]
    initial_done: bool,
}

/// How long a session counts as live after its last request (the plugin sends at least every 10 s).
const LIVE: Duration = Duration::from_secs(30);

/// "A.B" covers "A.B" and "A.B.C" (segment-wise, as Coord does).
pub fn covers(claim: &str, path: &str) -> bool {
    claim == path || (path.len() > claim.len() && path.starts_with(claim) && path.as_bytes()[claim.len()] == b'.')
}

impl Gate {
    /// `projects` are the served projects with their places; `extra_places` adds places a
    /// project-less (mirror-only) serve accepts. No places at all means any place.
    pub fn new(mirror: Option<Mirror>, projects: Vec<Served>, extra_places: Vec<u64>, quiet: Duration, push: bool) -> Self {
        let mut places: Vec<u64> = projects.iter().flat_map(|p| p.places.iter().copied()).chain(extra_places).collect();
        places.sort_unstable();
        places.dedup();
        Self {
            mirror,
            projects,
            share_bases: false,
            jobs: BTreeMap::new(),
            history: BTreeMap::new(),
            next_job: 0,
            landed: BTreeMap::new(),
            places,
            quiet,
            max_wait: (quiet * 4).max(Duration::from_secs(1)),
            push,
            push_owed: BTreeSet::new(),
            sessions: BTreeMap::new(),
            stats: BTreeMap::new(),
            last_error: None,
            commits: 0,
            sessions_started: 0,
            studios: None,
            copies_elsewhere: None,
        }
    }

    /// Handles one request. Returns the HTTP status and a JSON body.
    pub fn handle(&mut self, method: &str, url: &str, body: &[u8]) -> (u16, Value) {
        let path = url.split('?').next().unwrap_or(url);
        match (method, path) {
            ("GET", "/gate/hello") => (
                200,
                json!({"gate": env!("CARGO_PKG_VERSION"), "protocol": crate::PROTOCOL, "places": self.places}),
            ),
            ("GET", "/gate/status") => (200, self.status()),
            ("POST", "/gate/begin") => match serde_json::from_slice::<Begin>(body) {
                Ok(b) => self.begin(b),
                Err(e) => (400, json!({"error": format!("bad begin: {e}")})),
            },
            ("POST", "/gate/scripts") => match serde_json::from_slice::<Scripts>(body) {
                Ok(s) => self.scripts(s),
                Err(e) => (400, json!({"error": format!("bad scripts: {e}")})),
            },
            // `serve` routes this to `push`, which plans without the lock; this inline path is
            // for callers that own the Gate outright.
            ("POST", "/gate/push") => {
                let req = match push_request(body) {
                    Ok(r) => r,
                    Err(e) => return e,
                };
                let target = match route(&self.push_view(), &req.project, req.place) {
                    Ok(t) => t,
                    Err(e) => return e,
                };
                let snap = match self.push_snapshot(target.place, req.dry_run) {
                    Ok(s) => s,
                    Err(e) => return e,
                };
                match plan_push(&snap, &target, req.opts, req.dry_run) {
                    Ok(plan) if req.dry_run => (200, dry_report(&target, &plan)),
                    Ok(plan) => self.install(&snap, target, plan),
                    Err(e) => e,
                }
            }
            ("GET", "/gate/push") => match query(url, "id").and_then(|i| i.parse::<u64>().ok()).and_then(|id| self.find_job(id)) {
                Some(j) => (200, j.report()),
                None => (404, json!({"error": "no such push"})),
            },
            ("GET", "/gate/outbox") => self.outbox(&query(url, "session").unwrap_or_default()),
            ("POST", "/gate/applied") => match serde_json::from_slice::<Value>(body) {
                Ok(v) => self.applied(v),
                Err(e) => (400, json!({"error": format!("bad applied: {e}")})),
            },
            _ => (404, json!({"error": format!("no route {method} {path}")})),
        }
    }

    fn place_of_session(&self, id: &str) -> Option<u64> {
        self.sessions.values().find(|s| s.id == id).map(|s| s.place_id)
    }

    fn begin(&mut self, b: Begin) -> (u16, Value) {
        if b.protocol != crate::PROTOCOL {
            let todo = if b.protocol < crate::PROTOCOL {
                "run `gate plugin install` and restart Studio"
            } else {
                "this gate serve is older than the plugin: stop it and start `gate serve` again with the gate that installed the plugin"
            };
            return (
                400,
                json!({"error": format!("plugin speaks protocol {}, gate speaks {}; {todo}", b.protocol, crate::PROTOCOL)}),
            );
        }
        if b.place_id == 0 {
            return (409, json!({"error": "this place isn't published (PlaceId 0); gate serves published places only"}));
        }
        if !self.places.is_empty() && !self.places.contains(&b.place_id) {
            return (
                409,
                json!({"error": format!("this gate serves places {:?}, not {}; add {} to a project's servePlaceIds and restart gate serve", self.places, b.place_id, b.place_id)}),
            );
        }
        if let Some(s) = self.sessions.get(&b.place_id) {
            if s.live() && s.client != b.client {
                return (
                    409,
                    json!({"error": format!("another Studio is connected to {} through this gate right now; one Studio per place", label(s))}),
                );
            }
        }
        // Don't drop what the old session had waiting.
        if self.sessions.get(&b.place_id).is_some_and(|s| s.initial_done && s.dirty) {
            let msg = change_message(&self.sessions[&b.place_id]);
            self.commit_now(b.place_id, msg);
        }
        if let Some(m) = &self.mirror {
            // Commits switch branches themselves; switching now shows the place's branch early.
            // A failure here (uncommitted mirror files) is retried by the first commit.
            if let Err(e) = m.ensure_branch(&format!("studio/{}", b.place_id)) {
                self.stats.entry(b.place_id).or_default().last_error = Some(e.clone());
                self.last_error = Some(e);
            }
        }
        // A job sent to the old session may never be reported: close it (a late report from
        // that session is still taken, see `applied`).
        if let Some(mut j) = self.jobs.remove(&b.place_id) {
            j.give_up("Studio reconnected before the push was applied; push again");
            self.archive(j);
        }
        self.sessions_started += 1;
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let id = format!("{:x}-{}", nanos, self.sessions_started);
        self.sessions.insert(
            b.place_id,
            Session {
                id: id.clone(),
                client: b.client,
                place_id: b.place_id,
                place_name: b.place_name,
                user_id: b.user_id,
                place: Place::default(),
                initial_done: false,
                snapshot_pending: false,
                dirty: false,
                last_change: Instant::now(),
                first_dirty: None,
                pending: BTreeMap::new(),
                credits: BTreeSet::new(),
                claims: vec![],
                last_seen: Instant::now(),
            },
        );
        (200, json!({"ok": true, "session": id}))
    }

    fn scripts(&mut self, m: Scripts) -> (u16, Value) {
        let Some(place_id) = self.place_of_session(&m.session) else {
            return (409, json!({"error": "unknown session"}));
        };
        let s = self.sessions.get_mut(&place_id).unwrap();
        s.last_seen = Instant::now();
        // Claims first, so credit goes to whoever held the path when this change arrived.
        if let Some(c) = m.claims {
            s.claims = parse_claims(c);
        }
        let mut errors = vec![];
        let mut touched = false;
        for id in m.removed {
            let Some(old) = s.place.remove(id) else {
                // a folder: nothing in the mirror changes
                s.place.remove_folder(id);
                continue;
            };
            touched = true;
            if s.initial_done {
                let path = old.dotted();
                s.credit(&path);
                match s.pending.remove(&id) {
                    Some(Pending::Added(_)) => {} // added and removed since the last commit: nothing to say
                    Some(Pending::Modified(_, Some(was))) => {
                        s.pending.insert(id, Pending::Removed(was));
                    }
                    _ => {
                        s.pending.insert(id, Pending::Removed(path));
                    }
                }
            }
        }
        for script in m.scripts {
            let id = script.id;
            let path = script.dotted();
            let before = s.place.scripts.get(&id).map(|o| (o == &script, o.dotted()));
            if matches!(before, Some((true, _))) {
                continue;
            }
            if let Err(e) = s.place.upsert(script) {
                errors.push(e);
                continue;
            }
            touched = true;
            if !s.initial_done {
                continue;
            }
            s.credit(&path);
            let old_path = before.map(|(_, p)| p);
            if let Some(op) = &old_path {
                if op != &path {
                    s.credit(op);
                }
            }
            let next = match (s.pending.remove(&id), old_path) {
                (Some(Pending::Added(_)), _) => Pending::Added(path),
                (Some(Pending::Modified(_, was)), _) => Pending::Modified(path, was),
                (Some(Pending::Removed(was)), _) => Pending::Modified(path.clone(), Some(was)),
                (None, None) => Pending::Added(path),
                (None, Some(op)) => {
                    let moved = if op != path { Some(op) } else { None };
                    Pending::Modified(path, moved)
                }
            };
            s.pending.insert(id, next);
        }
        for f in m.folders {
            if let Err(e) = s.place.upsert_folder(f) {
                errors.push(e);
            }
        }
        let count = s.place.scripts.len();
        if m.initial_done && !s.initial_done {
            s.initial_done = true;
            s.snapshot_pending = true;
            let msg = snapshot_message(s);
            self.commit_now(place_id, msg);
        } else if touched && s.initial_done {
            s.mark_dirty();
        }
        let st = self.stats.get(&place_id);
        (
            200,
            json!({"ok": errors.is_empty(), "scripts": count, "errors": errors,
                   "lastCommit": st.and_then(|s| s.last_commit.clone()), "lastError": st.and_then(|s| s.last_error.clone())}),
        )
    }

    /// Commits pending snapshots or changes when it's time, and fails pushes Studio dropped.
    pub fn tick(&mut self) {
        let mut expired = vec![];
        for (place, j) in &self.jobs {
            let gone = !self.sessions.get(place).is_some_and(Session::live);
            let why = match j.state {
                JobState::Sent if j.sent_at.is_some_and(|t| t.elapsed() > JOB_TIMEOUT) => {
                    Some("Studio didn't report back on the push. Check `gate status` (is the place still connected?), then push again")
                }
                // Never sent, so nothing landed: safe to call off.
                JobState::Queued if gone => Some("Studio went away before it took the push; reopen the place in Studio and push again"),
                _ => None,
            };
            if let Some(why) = why {
                expired.push((*place, why));
            }
        }
        for (place, why) in expired {
            let mut j = self.jobs.remove(&place).unwrap();
            j.give_up(why);
            self.archive(j);
        }
        let due: Vec<(u64, String)> = self
            .sessions
            .values()
            .filter(|s| s.initial_done && s.dirty)
            .filter(|s| s.last_change.elapsed() >= self.quiet || s.first_dirty.is_some_and(|t| t.elapsed() >= self.max_wait))
            .map(|s| (s.place_id, if s.snapshot_pending { snapshot_message(s) } else { change_message(s) }))
            .collect();
        for (place, msg) in due {
            self.commit_now(place, msg);
        }
    }

    /// Writes one place to the mirror on its own branch and commits it. Runs under the
    /// serve's lock, so places take turns with the shared working tree.
    fn commit_now(&mut self, place_id: u64, message: String) {
        let Some(s) = self.sessions.get_mut(&place_id) else { return };
        let Some(mirror) = &self.mirror else {
            s.snapshot_pending = false;
            s.clear_pending();
            return;
        };
        let plan = s.place.plan();
        let place_json = serde_json::to_string_pretty(&json!({
            "placeId": s.place_id,
            "placeName": s.place_name,
            "scripts": plan.files.len(),
        }))
        .unwrap()
            + "\n";
        let branch = format!("studio/{place_id}");
        let result = mirror
            .ensure_branch(&branch)
            .and_then(|_| mirror.write_plan(&plan, &place_json))
            .and_then(|_| mirror.commit(&message));
        let st = self.stats.entry(place_id).or_default();
        match result {
            Ok(done) => {
                if let Some(sha) = done {
                    self.commits += 1;
                    st.commits += 1;
                    st.last_commit = Some(sha);
                    if self.push {
                        self.push_owed.insert(branch);
                    }
                }
                st.last_error = None;
                self.last_error = None;
                s.snapshot_pending = false;
                s.clear_pending();
            }
            Err(e) => {
                // Stay dirty: tick retries after the next quiet spell.
                s.mark_dirty();
                s.first_dirty = Some(Instant::now());
                st.last_error = Some(e.clone());
                self.last_error = Some(e);
            }
        }
    }

    fn archive(&mut self, job: Job) {
        self.history.insert(job.id, job);
        while self.history.len() > HISTORY {
            self.history.pop_first();
        }
    }

    fn find_job(&self, id: u64) -> Option<&Job> {
        self.jobs.values().find(|j| j.id == id).or_else(|| self.history.get(&id))
    }

    /// A place's in-flight job, else its last finished one.
    fn latest_job(&self, place: u64) -> Option<&Job> {
        self.jobs.get(&place).or_else(|| self.history.values().rev().find(|j| j.place_id == place))
    }

    fn push_view(&self) -> PushView {
        PushView {
            served: self.projects.clone(),
            connected: self.sessions.values().filter(|s| s.initial_done && s.live()).map(|s| s.place_id).collect(),
        }
    }

    fn push_snapshot(&self, place: u64, dry_run: bool) -> Result<PushSnapshot, (u16, Value)> {
        if !dry_run {
            if let Some(j) = self.jobs.get(&place) {
                return Err(retry(format!("push {} to place {place} is still being applied", j.id)));
            }
        }
        let Some(s) = self.sessions.get(&place).filter(|s| s.initial_done && s.live()) else {
            return Err(retry(format!("Studio for place {place} disconnected while gate looked; push again")));
        };
        Ok(PushSnapshot {
            share: self.share_bases,
            session: s.id.clone(),
            place_id: place,
            place: s.place.clone(),
            landed: self.landed.get(&place).copied().unwrap_or(0),
        })
    }

    /// Installs a plan made from `snap`, unless Studio reconnected or another push to the same
    /// place was installed while it was being made.
    fn install(&mut self, snap: &PushSnapshot, target: Target, plan: deliver::PlanOut) -> (u16, Value) {
        let place = snap.place_id;
        if !self.sessions.get(&place).is_some_and(|s| s.id == snap.session) {
            return retry("Studio reconnected while gate planned the push; push again");
        }
        if let Some(j) = self.jobs.get(&place) {
            return retry(format!("push {} to place {place} is still being applied", j.id));
        }
        if self.landed.get(&place).copied().unwrap_or(0) != snap.landed {
            return retry("another push to this place landed while this one was planned; push again");
        }
        *self.landed.entry(place).or_default() += 1;
        self.next_job += 1;
        let state = if plan.ops.is_empty() { JobState::Done } else { JobState::Queued };
        let job = Job {
            id: self.next_job,
            place_id: place,
            ops: plan.ops,
            refused: plan.refused,
            unchanged: plan.unchanged,
            merged: plan.merged,
            state,
            sent_at: None,
            sent_session: None,
            results: vec![],
            error: None,
            project: target.project,
            late_ok: false,
            late: false,
        };
        let report = job.report();
        if job.state == JobState::Done {
            self.archive(job);
        } else {
            self.jobs.insert(place, job);
        }
        (200, report)
    }

    fn outbox(&mut self, session: &str) -> (u16, Value) {
        let Some(place) = self.place_of_session(session) else {
            return (409, json!({"error": "unknown session"}));
        };
        self.sessions.get_mut(&place).unwrap().last_seen = Instant::now();
        match self.jobs.get_mut(&place).filter(|j| j.state == JobState::Queued) {
            Some(j) => {
                j.state = JobState::Sent;
                j.sent_at = Some(Instant::now());
                j.sent_session = Some(session.to_string());
                (200, json!({"job": j.id, "ops": j.ops}))
            }
            None => (200, json!({"job": null})),
        }
    }

    fn applied(&mut self, v: Value) -> (u16, Value) {
        let session = v.get("session").and_then(Value::as_str).unwrap_or("");
        let current = self.place_of_session(session);
        let id = v.get("job").and_then(Value::as_u64);
        let from_ok = |j: &Job| current == Some(j.place_id) || j.sent_session.as_deref() == Some(session);
        let results = v.get("results").and_then(Value::as_array).cloned().unwrap_or_default();
        let live = self.jobs.iter().find(|(_, j)| Some(j.id) == id && j.state == JobState::Sent && from_ok(j)).map(|(p, _)| *p);
        if let Some(place) = live {
            let mut j = self.jobs.remove(&place).unwrap();
            j.results = results;
            j.state = JobState::Done;
            self.archive(j);
            return (200, json!({"ok": true}));
        }
        // Gate gave up on it (timeout or reconnect), but the ops did land: take the real results.
        if let Some(j) = id.and_then(|id| self.history.get_mut(&id)).filter(|j| j.late_ok && from_ok(j)) {
            j.results = results;
            j.state = JobState::Done;
            j.late = true;
            j.late_ok = false;
            j.error = None;
            return (200, json!({"ok": true, "late": true}));
        }
        if current.is_none() {
            return (409, json!({"error": "unknown session"}));
        }
        (404, json!({"error": "no such push in flight"}))
    }

    /// The served project a place is bound to.
    fn project_of(&self, place: u64) -> Option<&PathBuf> {
        self.projects.iter().find(|p| p.places.contains(&place)).map(|p| &p.project)
    }

    pub fn status(&self) -> Value {
        let mut ids: BTreeSet<u64> = self.sessions.keys().copied().collect();
        ids.extend(self.projects.iter().flat_map(|p| p.places.iter().copied()));
        let places: Vec<Value> = ids
            .into_iter()
            .map(|id| {
                let st = self.stats.get(&id);
                let mut v = json!({
                    "placeId": id,
                    "project": self.project_of(id),
                    "connected": false,
                    "commits": st.map(|s| s.commits).unwrap_or(0),
                    "lastCommit": st.and_then(|s| s.last_commit.clone()),
                    "lastError": st.and_then(|s| s.last_error.clone()),
                    "push": self.latest_job(id).map(Job::report),
                });
                if let Some(s) = self.sessions.get(&id) {
                    let extra = json!({
                        "connected": s.live(),
                        "secondsSinceSeen": s.last_seen.elapsed().as_secs(),
                        "placeName": s.place_name,
                        "userId": s.user_id,
                        "scripts": s.place.scripts.len(),
                        "folders": s.place.folders.len(),
                        "initialDone": s.initial_done,
                        "pending": s.pending.len(),
                        "claims": s.claims.len(),
                    });
                    for (k, x) in extra.as_object().unwrap() {
                        v[k] = x.clone();
                    }
                }
                v
            })
            .collect();
        let mut v = json!({
            "gate": env!("CARGO_PKG_VERSION"),
            "protocol": crate::PROTOCOL,
            "connected": self.sessions.values().any(Session::live),
            "projects": self.projects,
            "mirror": self.mirror.as_ref().map(|m| m.dir.clone()),
            "commits": self.commits,
            "lastError": self.last_error,
            "places": places,
        });
        if let Some(st) = &self.studios {
            let (_, list) = st.list();
            v["copies"] = list.get("copies").cloned().unwrap_or(json!([]));
            v["budget"] = list.get("budget").cloned().unwrap_or(Value::Null);
        }
        v
    }
}

fn label(s: &Session) -> String {
    if s.place_name.is_empty() { format!("place {}", s.place_id) } else { format!("{} ({})", s.place_name, s.place_id) }
}

fn snapshot_message(s: &Session) -> String {
    format!("Snapshot of {} from Studio: {} scripts\n\nGate-Place: {}\n", label(s), s.place.scripts.len(), s.place_id)
}

fn change_message(s: &Session) -> String {
    let n = s.pending.len();
    let mut msg = format!("Studio: {n} script{} changed in {}\n\n", if n == 1 { "" } else { "s" }, label(s));
    let mut lines: Vec<String> = s.pending.values().map(Pending::line).collect();
    lines.sort_by(|a, b| a[2..].cmp(&b[2..]));
    for l in lines.iter().take(40) {
        msg.push_str(l);
        msg.push('\n');
    }
    if lines.len() > 40 {
        msg.push_str(&format!("...and {} more\n", lines.len() - 40));
    }
    msg.push('\n');
    for t in &s.credits {
        msg.push_str(t);
        msg.push('\n');
    }
    msg.push_str(&format!("Gate-Place: {}\n", s.place_id));
    msg
}

/// `git push` of one branch with no prompts and a time limit, run without holding the Gate lock.
fn git_push(dir: &PathBuf, branch: &str) -> Result<(), String> {
    let mut child = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["push", "-q", "-u", "origin", branch])
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "never")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not run git push: {e}"))?;
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            if status.success() {
                return Ok(());
            }
            let mut err = String::new();
            if let Some(mut e) = child.stderr.take() {
                let _ = e.read_to_string(&mut err);
            }
            return Err(format!("git push {branch}: {}", err.trim()));
        }
        if started.elapsed() > Duration::from_secs(120) {
            let _ = child.kill();
            return Err("git push took over 120 s and was stopped".into());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

const MAX_BODY: usize = 64 * 1024 * 1024;

/// Serves requests until `stop` is set. Binds nothing itself: pass a server on 127.0.0.1.
pub fn serve(server: tiny_http::Server, gate: Arc<Mutex<Gate>>, stop: Arc<AtomicBool>) {
    let (studios, copies_elsewhere) = {
        let g = gate.lock().unwrap();
        (g.studios.clone(), g.copies_elsewhere.clone())
    };
    // The copy watchdog: its own thread, so a slow process query never stalls the plugins.
    let watchdog = studios.clone().map(|st| {
        let stop = stop.clone();
        std::thread::spawn(move || {
            let mut last = Instant::now();
            while !stop.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(250));
                if last.elapsed() >= crate::studios::WATCHDOG_EVERY {
                    last = Instant::now();
                    st.tick();
                }
            }
        })
    });
    let ticker = {
        let gate = gate.clone();
        let stop = stop.clone();
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(250));
                let owed = {
                    let mut g = gate.lock().unwrap();
                    g.tick();
                    let branches = std::mem::take(&mut g.push_owed);
                    g.mirror.as_ref().map(|m| (m.dir.clone(), branches))
                };
                if let Some((dir, branches)) = owed {
                    for branch in branches {
                        let result = git_push(&dir, &branch);
                        if let Err(e) = result {
                            gate.lock().unwrap().last_error = Some(e);
                        }
                    }
                }
            }
        })
    };
    while !stop.load(Ordering::Relaxed) {
        let Ok(Some(mut req)) = server.recv_timeout(Duration::from_millis(250)) else { continue };
        let mut body = Vec::new();
        let read = req.as_reader().take(MAX_BODY as u64 + 1).read_to_end(&mut body);
        let (status, value) = if read.is_err() {
            (400, json!({"error": "could not read body"}))
        } else if body.len() > MAX_BODY {
            (413, json!({"error": "body too large"}))
        } else {
            let method = req.method().as_str().to_string();
            let url = req.url().to_string();
            let path = url.split('?').next().unwrap_or(&url);
            if method == "POST" && path == "/gate/push" {
                // Plans without the lock: git can be slow, and the plugins must keep talking.
                push(&gate, &body)
            } else if let Some(r) = studios.as_ref().and_then(|st| st.handle(&method, path, &body)) {
                // Copy Studios start and stop outside the Gate lock.
                r
            } else if let (Some(why), true) = (&copies_elsewhere, crate::studios::is_route(&method, path)) {
                (409, serde_json::json!({"error": why}))
            } else {
                gate.lock().unwrap().handle(&method, &url, &body)
            }
        };
        let header = tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..]).unwrap();
        let resp = tiny_http::Response::from_string(value.to_string()).with_status_code(status).with_header(header);
        let _ = req.respond(resp);
    }
    let _ = ticker.join();
    if let Some(w) = watchdog {
        let _ = w.join();
    }
    // Copies die with serve.
    if let Some(st) = &studios {
        st.stop_all();
    }
}

#[cfg(test)]
mod query_tests {
    use super::query;
    #[test]
    fn decodes_roblox_url_encoding() {
        assert_eq!(query("/gate/outbox?session=19a%2D3", "session").as_deref(), Some("19a-3"));
        assert_eq!(query("/gate/push?id=4&x=1", "id").as_deref(), Some("4"));
        assert_eq!(query("/gate/outbox?session=bad%2", "session").as_deref(), Some("bad%2"));
        assert_eq!(query("/gate/outbox", "session"), None);
    }
}

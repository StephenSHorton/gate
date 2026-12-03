//! `gate serve`: the localhost endpoint the Studio plugin talks to.
//!
//! Protocol (mirror part):
//! - `GET  /gate/hello`   -> `{gate, protocol, expectPlace}`
//! - `POST /gate/begin`   `{protocol, placeId, placeName, userId, client}` -> `{ok, session}`;
//!   starts a fresh copy of the place. 409 if the place isn't the one this gate mirrors, another
//!   Studio (a different `client`) is mirroring through this gate right now, or the mirror can't
//!   switch to its branch.
//! - `POST /gate/scripts` `{session, scripts:[ScriptMsg], removed:[id], claims?, initialDone}`.
//!   During the first upload nothing is committed; the chunk with `initialDone` commits the
//!   whole snapshot. After that, changes are committed once Studio has been quiet for `quiet`,
//!   or at the latest `max_wait` after the first one. 409 `unknown session` tells the plugin to
//!   begin again (gate restarted, or the plugin was replaced).
//! - `GET  /gate/status`  -> what the mirror holds and its last commit.
//!
//! Protocol 2 adds delivery (`gate push`):
//! - `POST /gate/push` `{project, adopt, force}` -> `{job, state, project, ops, refused,
//!   unchanged, merged, ...}`: plans a push of the caller's project file (`project`, an absolute
//!   path, required) against the mirror's view of Studio (see `deliver`). The file must be the
//!   serve's own project or one in the same git repo (any worktree of it), and its
//!   `servePlaceIds` must list the connected place (the serve's `--place` pins count only for
//!   the serve's own project file). 400 for a missing, unreadable or foreign project; 409 when no
//!   Studio is connected, the place isn't listed, or another push is in flight or landed while
//!   this one was planned (`retry: true` on those: push again shortly). Planning runs without
//!   the serve's lock held, so a slow git never stalls the plugin.
//! - `GET  /gate/push?id=N` -> the job's state and per-op results. The last 32 finished jobs stay
//!   readable after later pushes.
//! - `GET  /gate/outbox?session=S` (plugin, polled) -> `{job, ops}` once per queued job.
//! - `POST /gate/applied` `{session, job, results:[{ok, reason?}]}` (plugin) -> closes the job.
//!   A job that gate gave up on (no report within 120 s, or Studio reconnected) still takes its
//!   results from the session it was sent to; its report then says `late: true`.

use crate::deliver::{self, Objects, Op, PushOpts, Refusal};
use crate::layout::{Id, Place, ScriptMsg};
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
                let path = match self.ops.get(i) {
                    Some(Op::Dir { path, .. } | Op::Put { path, .. } | Op::Del { path, .. }) => path.join("."),
                    None => format!("op {i}"),
                };
                failed.push(json!({"path": path, "reason": r.get("reason").cloned().unwrap_or(Value::Null)}));
            }
        }
        json!({
            "job": self.id, "state": self.state, "ops": self.ops.len(), "applied": applied,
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

/// What `push` needs from the Gate, taken under the lock so planning can run without it.
struct PushSnapshot {
    serve_project: PathBuf,
    places: Vec<u64>,
    share: bool,
    session: String,
    place_id: u64,
    place: Place,
    next_job: u64,
}

/// A plan made outside the lock, waiting to be installed as a job.
struct Planned {
    project: PathBuf,
    plan: deliver::PlanOut,
}

fn refuse(code: u16, msg: impl Into<String>) -> (u16, Value) {
    (code, json!({"error": msg.into()}))
}

fn retry(msg: impl Into<String>) -> (u16, Value) {
    (409, json!({"error": msg.into(), "retry": true}))
}

/// The push request body: `{project, adopt, force}`.
fn push_request(body: &[u8]) -> Result<(PathBuf, PushOpts), (u16, Value)> {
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
    Ok((PathBuf::from(project), opts))
}

/// Checks the caller's project against the serve's, loads it and plans the push. Runs git
/// (possibly a network fetch for a missing base), so never call it with the Gate lock held.
fn plan_push(snap: &PushSnapshot, requested: &Path, opts: PushOpts) -> Result<Planned, (u16, Value)> {
    let project = canonical(requested).map_err(|e| refuse(400, format!("project file {}: {e}", requested.display())))?;
    let serve = canonical(&snap.serve_project)
        .map_err(|e| refuse(409, format!("this serve's project {} is gone: {e}", snap.serve_project.display())))?;
    let same_file = project == serve;
    if !same_file {
        match common_dir(&serve) {
            None => {
                return Err(refuse(
                    400,
                    format!(
                        "this serve's project ({}) isn't in a git repo, so it delivers only that file, not {}",
                        serve.display(),
                        project.display()
                    ),
                ))
            }
            Some(repo) => {
                if common_dir(&project).as_ref() != Some(&repo) {
                    return Err(refuse(
                        400,
                        format!(
                            "{} isn't in the same git repo as this serve's project ({}); run a gate serve for it",
                            project.display(),
                            serve.display()
                        ),
                    ));
                }
            }
        }
    }
    let desired = crate::project::load(&project).map_err(|e| refuse(400, e))?;
    let ids = crate::project::serve_place_ids(&project).map_err(|e| refuse(400, e))?;
    if !snap.places.is_empty() && !snap.places.contains(&snap.place_id) {
        return Err(refuse(409, format!("this gate serves place {:?}, not {}", snap.places, snap.place_id)));
    }
    if !ids.contains(&snap.place_id) && !(same_file && snap.places.contains(&snap.place_id)) {
        return Err(refuse(
            409,
            format!(
                "{} doesn't list the connected place {} in servePlaceIds (it lists {ids:?}); add it so a push can't land in the wrong place",
                project.display(),
                snap.place_id
            ),
        ));
    }
    let objects = Objects::for_project(&project, snap.share);
    let plan = deliver::plan(&desired, &snap.place, &objects, opts);
    if let Err(e) = objects.keep(&plan.keep) {
        eprintln!("gate: couldn't keep merge bases in git: {e}");
    }
    Ok(Planned { project, plan })
}

/// `POST /gate/push` for a shared Gate: snapshot under the lock, plan without it, then install
/// the job only if nothing changed meanwhile.
pub fn push(gate: &Mutex<Gate>, body: &[u8]) -> (u16, Value) {
    let (requested, opts) = match push_request(body) {
        Ok(r) => r,
        Err(e) => return e,
    };
    let snap = match gate.lock().unwrap().push_snapshot() {
        Ok(s) => s,
        Err(e) => return e,
    };
    match plan_push(&snap, &requested, opts) {
        Ok(planned) => gate.lock().unwrap().install(&snap, planned),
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
    pub project: Option<PathBuf>,
    /// Push `refs/gate/bases` to origin after each push (`--share-bases`).
    pub share_bases: bool,
    /// The push in flight (queued or sent), if any.
    pub job: Option<Job>,
    /// Finished jobs by id, the last `HISTORY` of them.
    history: BTreeMap<u64, Job>,
    next_job: u64,
    /// Places this gate serves. Empty means any (mirror-only serves).
    pub places: Vec<u64>,
    pub quiet: Duration,
    pub max_wait: Duration,
    pub push: bool,
    push_owed: bool,
    pub session: Option<Session>,
    pub last_commit: Option<String>,
    pub last_error: Option<String>,
    pub commits: u64,
    sessions_started: u64,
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
    pub fn new(mirror: Option<Mirror>, project: Option<PathBuf>, places: Vec<u64>, quiet: Duration, push: bool) -> Self {
        Self {
            mirror,
            project,
            share_bases: false,
            job: None,
            history: BTreeMap::new(),
            next_job: 0,
            places,
            quiet,
            max_wait: (quiet * 4).max(Duration::from_secs(1)),
            push,
            push_owed: false,
            session: None,
            last_commit: None,
            last_error: None,
            commits: 0,
            sessions_started: 0,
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
                let (requested, opts) = match push_request(body) {
                    Ok(r) => r,
                    Err(e) => return e,
                };
                let snap = match self.push_snapshot() {
                    Ok(s) => s,
                    Err(e) => return e,
                };
                match plan_push(&snap, &requested, opts) {
                    Ok(planned) => self.install(&snap, planned),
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

    fn begin(&mut self, b: Begin) -> (u16, Value) {
        if b.protocol != crate::PROTOCOL {
            return (400, json!({"error": format!("plugin speaks protocol {}, gate speaks {}", b.protocol, crate::PROTOCOL)}));
        }
        if b.place_id == 0 {
            return (409, json!({"error": "this place isn't published (PlaceId 0); gate mirrors published places only"}));
        }
        if !self.places.is_empty() && !self.places.contains(&b.place_id) {
            return (409, json!({"error": format!("this gate serves place {:?}, not {}", self.places, b.place_id)}));
        }
        if let Some(s) = &self.session {
            if s.last_seen.elapsed() < LIVE && s.client != b.client {
                return (
                    409,
                    json!({"error": format!("another Studio is mirroring {} through this gate right now", label(s))}),
                );
            }
        }
        // Don't drop what the old session had waiting.
        if self.session.as_ref().is_some_and(|s| s.initial_done && s.dirty) {
            let msg = change_message(self.session.as_ref().unwrap());
            self.commit_now(msg);
        }
        if let Some(m) = &self.mirror {
            if let Err(e) = m.ensure_branch(&format!("studio/{}", b.place_id)) {
                self.last_error = Some(e.clone());
                return (409, json!({"error": e}));
            }
        }
        // A job sent to the old session may never be reported: close it (a late report from
        // that session is still taken, see `applied`).
        if let Some(mut j) = self.job.take() {
            j.give_up("Studio reconnected before the push was applied; push again");
            self.archive(j);
        }
        self.sessions_started += 1;
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let id = format!("{:x}-{}", nanos, self.sessions_started);
        self.session = Some(Session {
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
        });
        (200, json!({"ok": true, "session": id}))
    }

    fn scripts(&mut self, m: Scripts) -> (u16, Value) {
        let Some(s) = self.session.as_mut().filter(|s| s.id == m.session) else {
            return (409, json!({"error": "unknown session"}));
        };
        s.last_seen = Instant::now();
        // Claims first, so credit goes to whoever held the path when this change arrived.
        if let Some(c) = m.claims {
            s.claims = parse_claims(c);
        }
        let mut errors = vec![];
        let mut touched = false;
        for id in m.removed {
            let Some(old) = s.place.remove(id) else { continue };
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
        let count = s.place.scripts.len();
        if m.initial_done && !s.initial_done {
            s.initial_done = true;
            s.snapshot_pending = true;
            self.commit_now(snapshot_message(self.session.as_ref().unwrap()));
        } else if touched && s.initial_done {
            s.mark_dirty();
        }
        (
            200,
            json!({"ok": errors.is_empty(), "scripts": count, "errors": errors,
                   "lastCommit": self.last_commit, "lastError": self.last_error}),
        )
    }

    /// Commits a pending snapshot or pending changes when it's time.
    pub fn tick(&mut self) {
        let gone = !self.session.as_ref().is_some_and(|s| s.last_seen.elapsed() < LIVE);
        let why = match &self.job {
            Some(j) if j.state == JobState::Sent && j.sent_at.is_some_and(|t| t.elapsed() > JOB_TIMEOUT) => {
                Some("Studio didn't report back on the push; push again")
            }
            // Never sent, so nothing landed: safe to call off.
            Some(j) if j.state == JobState::Queued && gone => Some("Studio went away before it took the push; push again"),
            _ => None,
        };
        if let Some(why) = why {
            let mut j = self.job.take().unwrap();
            j.give_up(why);
            self.archive(j);
        }
        let Some(s) = self.session.as_ref() else { return };
        if !s.initial_done || !s.dirty {
            return;
        }
        let quiet = s.last_change.elapsed() >= self.quiet;
        let overdue = s.first_dirty.is_some_and(|t| t.elapsed() >= self.max_wait);
        if !(quiet || overdue) {
            return;
        }
        let msg = if s.snapshot_pending { snapshot_message(s) } else { change_message(s) };
        self.commit_now(msg);
    }

    fn commit_now(&mut self, message: String) {
        let Some(s) = self.session.as_mut() else { return };
        let plan = s.place.plan();
        let place_json = serde_json::to_string_pretty(&json!({
            "placeId": s.place_id,
            "placeName": s.place_name,
            "scripts": plan.files.len(),
        }))
        .unwrap()
            + "\n";
        let Some(mirror) = &self.mirror else {
            s.snapshot_pending = false;
            s.clear_pending();
            return;
        };
        let result = mirror.write_plan(&plan, &place_json).and_then(|_| mirror.commit(&message));
        match result {
            Ok(done) => {
                if let Some(sha) = done {
                    self.commits += 1;
                    self.last_commit = Some(sha);
                    if self.push {
                        self.push_owed = true;
                    }
                }
                self.last_error = None;
                s.snapshot_pending = false;
                s.clear_pending();
            }
            Err(e) => {
                // Stay dirty: tick retries after the next quiet spell.
                s.mark_dirty();
                s.first_dirty = Some(Instant::now());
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
        self.job.as_ref().filter(|j| j.id == id).or_else(|| self.history.get(&id))
    }

    /// The in-flight job, else the last finished one.
    fn latest_job(&self) -> Option<&Job> {
        self.job.as_ref().or_else(|| self.history.values().next_back())
    }

    fn push_snapshot(&self) -> Result<PushSnapshot, (u16, Value)> {
        let Some(serve_project) = &self.project else {
            return Err(refuse(409, "this gate serve has no project (run it with --project)"));
        };
        if let Some(j) = &self.job {
            return Err(retry(format!("push {} is still being applied", j.id)));
        }
        let Some(s) = self.session.as_ref().filter(|s| s.initial_done && s.last_seen.elapsed() < LIVE) else {
            return Err(refuse(409, "no Studio is connected (turn on Gate in the place)"));
        };
        Ok(PushSnapshot {
            serve_project: serve_project.clone(),
            places: self.places.clone(),
            share: self.share_bases,
            session: s.id.clone(),
            place_id: s.place_id,
            place: s.place.clone(),
            next_job: self.next_job,
        })
    }

    /// Installs a plan made from `snap`, unless Studio reconnected or another push was
    /// installed while it was being made.
    fn install(&mut self, snap: &PushSnapshot, planned: Planned) -> (u16, Value) {
        if !self.session.as_ref().is_some_and(|s| s.id == snap.session) {
            return retry("Studio reconnected while gate planned the push; push again");
        }
        if let Some(j) = &self.job {
            return retry(format!("push {} is still being applied", j.id));
        }
        if self.next_job != snap.next_job {
            return retry("another push landed while this one was planned; push again");
        }
        self.next_job += 1;
        let plan = planned.plan;
        let state = if plan.ops.is_empty() { JobState::Done } else { JobState::Queued };
        let job = Job {
            id: self.next_job,
            ops: plan.ops,
            refused: plan.refused,
            unchanged: plan.unchanged,
            merged: plan.merged,
            state,
            sent_at: None,
            sent_session: None,
            results: vec![],
            error: None,
            project: planned.project,
            late_ok: false,
            late: false,
        };
        let report = job.report();
        if job.state == JobState::Done {
            self.archive(job);
        } else {
            self.job = Some(job);
        }
        (200, report)
    }

    fn outbox(&mut self, session: &str) -> (u16, Value) {
        let Some(s) = self.session.as_mut().filter(|s| s.id == session) else {
            return (409, json!({"error": "unknown session"}));
        };
        s.last_seen = Instant::now();
        match self.job.as_mut().filter(|j| j.state == JobState::Queued) {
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
        let current = self.session.as_ref().is_some_and(|s| s.id == session);
        let id = v.get("job").and_then(Value::as_u64);
        let from_ok = |j: &Job| current || j.sent_session.as_deref() == Some(session);
        let results = v.get("results").and_then(Value::as_array).cloned().unwrap_or_default();
        if self.job.as_ref().is_some_and(|j| Some(j.id) == id && j.state == JobState::Sent && from_ok(j)) {
            let mut j = self.job.take().unwrap();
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
        if !current {
            return (409, json!({"error": "unknown session"}));
        }
        (404, json!({"error": "no such push in flight"}))
    }

    pub fn status(&self) -> Value {
        match &self.session {
            None => json!({"connected": false, "lastCommit": self.last_commit, "lastError": self.last_error, "mirror": self.mirror.as_ref().map(|m| m.dir.clone()), "project": self.project, "push": self.latest_job().map(Job::report)}),
            Some(s) => json!({
                "connected": s.last_seen.elapsed() < LIVE,
                "secondsSinceSeen": s.last_seen.elapsed().as_secs(),
                "placeId": s.place_id,
                "placeName": s.place_name,
                "userId": s.user_id,
                "scripts": s.place.scripts.len(),
                "initialDone": s.initial_done,
                "pending": s.pending.len(),
                "claims": s.claims.len(),
                "commits": self.commits,
                "lastCommit": self.last_commit,
                "lastError": self.last_error,
                "mirror": self.mirror.as_ref().map(|m| m.dir.clone()),
                "project": self.project,
                "push": self.latest_job().map(Job::report),
            }),
        }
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

/// `git push` with no prompts and a time limit, run without holding the Gate lock.
fn git_push(dir: &PathBuf) -> Result<(), String> {
    let mut child = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["push", "-q", "-u", "origin", "HEAD"])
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
            return Err(format!("git push: {}", err.trim()));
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
    let ticker = {
        let gate = gate.clone();
        let stop = stop.clone();
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(250));
                let owed = {
                    let mut g = gate.lock().unwrap();
                    g.tick();
                    if g.push_owed {
                        g.push_owed = false;
                        g.mirror.as_ref().map(|m| m.dir.clone())
                    } else {
                        None
                    }
                };
                if let Some(dir) = owed {
                    let result = git_push(&dir);
                    let mut g = gate.lock().unwrap();
                    if let Err(e) = result {
                        g.last_error = Some(e);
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
            if method == "POST" && url.split('?').next() == Some("/gate/push") {
                // Plans without the lock: git can be slow, and the plugin must keep talking.
                push(&gate, &body)
            } else {
                gate.lock().unwrap().handle(&method, &url, &body)
            }
        };
        let header = tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..]).unwrap();
        let resp = tiny_http::Response::from_string(value.to_string()).with_status_code(status).with_header(header);
        let _ = req.respond(resp);
    }
    let _ = ticker.join();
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

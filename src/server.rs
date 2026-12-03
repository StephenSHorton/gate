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
//! - `POST /gate/push` `{adopt, force}` -> `{job, ops, refused, unchanged, merged}`: plans a push
//!   from the project files against the mirror's view of Studio (see `deliver`).
//! - `GET  /gate/push?id=N` -> the job's state and per-op results.
//! - `GET  /gate/outbox?session=S` (plugin, polled) -> `{job, ops}` once per queued job.
//! - `POST /gate/applied` `{session, job, results:[{ok, reason?}]}` (plugin) -> closes the job.

use crate::deliver::{self, Objects, Op, PushOpts, Refusal};
use crate::layout::{Id, Place, ScriptMsg};
use crate::mirror::Mirror;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::PathBuf;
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
    pub results: Vec<Value>,
    pub error: Option<String>,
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
            "merged": self.merged, "error": self.error,
        })
    }
}

/// Seconds a sent job may wait for the plugin's report before it's called failed.
const JOB_TIMEOUT: Duration = Duration::from_secs(120);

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
    pub objects: Option<Objects>,
    pub job: Option<Job>,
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
        let objects = project.as_ref().map(|p| Objects::for_project(p, false));
        Self {
            mirror,
            project,
            objects,
            job: None,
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
            ("POST", "/gate/push") => {
                let v: Value = serde_json::from_slice(body).unwrap_or(json!({}));
                let opts = PushOpts {
                    adopt: v.get("adopt").and_then(Value::as_bool).unwrap_or(false),
                    force: v.get("force").and_then(Value::as_bool).unwrap_or(false),
                };
                self.push(opts)
            }
            ("GET", "/gate/push") => match (&self.job, query(url, "id").and_then(|i| i.parse::<u64>().ok())) {
                (Some(j), Some(id)) if j.id == id => (200, j.report()),
                _ => (404, json!({"error": "no such push"})),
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
        // A job sent to the old session will never be reported: close it.
        if let Some(j) = self.job.as_mut().filter(|j| matches!(j.state, JobState::Queued | JobState::Sent)) {
            j.state = JobState::Failed;
            j.error = Some("Studio reconnected before the push was applied; push again".into());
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
        if let Some(j) = self.job.as_mut() {
            if j.state == JobState::Sent && j.sent_at.is_some_and(|t| t.elapsed() > JOB_TIMEOUT) {
                j.state = JobState::Failed;
                j.error = Some("Studio didn't report back on the push; push again".into());
            }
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

    fn push(&mut self, opts: PushOpts) -> (u16, Value) {
        let (Some(project), Some(objects)) = (&self.project, &self.objects) else {
            return (409, json!({"error": "this gate serve has no project (run it with --project)"}));
        };
        if let Some(j) = &self.job {
            if matches!(j.state, JobState::Queued | JobState::Sent) {
                return (409, json!({"error": format!("push {} is still being applied", j.id)}));
            }
        }
        let Some(s) = self.session.as_ref().filter(|s| s.initial_done && s.last_seen.elapsed() < LIVE) else {
            return (409, json!({"error": "no Studio is connected (turn on Gate in the place)"}));
        };
        let desired = match crate::project::load(project) {
            Ok(d) => d,
            Err(e) => return (400, json!({"error": e})),
        };
        let plan = deliver::plan(&desired, &s.place, objects, opts);
        if let Err(e) = objects.keep(&plan.keep) {
            eprintln!("gate: couldn't keep merge bases in git: {e}");
        }
        self.next_job += 1;
        let state = if plan.ops.is_empty() { JobState::Done } else { JobState::Queued };
        let job = Job {
            id: self.next_job,
            ops: plan.ops,
            refused: plan.refused,
            unchanged: plan.unchanged,
            merged: plan.merged,
            state,
            sent_at: None,
            results: vec![],
            error: None,
        };
        let report = job.report();
        self.job = Some(job);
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
                (200, json!({"job": j.id, "ops": j.ops}))
            }
            None => (200, json!({"job": null})),
        }
    }

    fn applied(&mut self, v: Value) -> (u16, Value) {
        let session = v.get("session").and_then(Value::as_str).unwrap_or("");
        if !self.session.as_ref().is_some_and(|s| s.id == session) {
            return (409, json!({"error": "unknown session"}));
        }
        let id = v.get("job").and_then(Value::as_u64);
        let Some(j) = self.job.as_mut().filter(|j| Some(j.id) == id && j.state == JobState::Sent) else {
            return (404, json!({"error": "no such push in flight"}));
        };
        j.results = v.get("results").and_then(Value::as_array).cloned().unwrap_or_default();
        j.state = JobState::Done;
        (200, json!({"ok": true}))
    }

    pub fn status(&self) -> Value {
        match &self.session {
            None => json!({"connected": false, "lastCommit": self.last_commit, "lastError": self.last_error, "mirror": self.mirror.as_ref().map(|m| m.dir.clone()), "project": self.project}),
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
                "push": self.job.as_ref().map(Job::report),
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
fn push(dir: &PathBuf) -> Result<(), String> {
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
                    let result = push(&dir);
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
            gate.lock().unwrap().handle(&method, &url, &body)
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

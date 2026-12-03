//! `gate serve`: the localhost endpoint the Studio plugin talks to.
//!
//! Protocol 1 (read-only mirror):
//! - `GET  /gate/hello`   -> `{gate, protocol, expectPlace}`
//! - `POST /gate/begin`   `{protocol, placeId, placeName, userId}` -> `{ok, session}`; starts a
//!   fresh copy of the place. 409 if the place isn't the one this gate mirrors, or the mirror
//!   can't switch to its branch.
//! - `POST /gate/scripts` `{session, scripts:[ScriptMsg], removed:[id], claims?, initialDone}`.
//!   During the first upload nothing is committed; the chunk with `initialDone` commits the
//!   whole snapshot. After that, changes are committed once Studio has been quiet for a while.
//!   409 `unknown session` tells the plugin to begin again (gate restarted).
//! - `GET  /gate/status`  -> what the mirror holds and its last commit.

use crate::layout::{Id, Place, ScriptMsg};
use crate::mirror::Mirror;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// A Coord claim, as stored in `ServerStorage.AgentTools.Claims`.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Claim {
    pub card: String,
    pub agent: String,
    #[serde(default)]
    pub paths: Vec<String>,
}

pub struct Session {
    pub id: String,
    pub place_id: u64,
    pub place_name: String,
    pub user_id: Option<u64>,
    pub place: Place,
    pub initial_done: bool,
    pub dirty: bool,
    pub last_change: Instant,
    pub changed: BTreeSet<String>,
    pub removed: BTreeSet<String>,
    pub claims: Vec<Claim>,
    pub last_seen: Instant,
}

pub struct Gate {
    pub mirror: Mirror,
    pub expect_place: Option<u64>,
    pub quiet: Duration,
    pub push: bool,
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
    claims: Option<Vec<Claim>>,
    #[serde(default)]
    initial_done: bool,
}

/// "A.B" covers "A.B" and "A.B.C" (segment-wise, as Coord does).
pub fn covers(claim: &str, path: &str) -> bool {
    claim == path || (path.len() > claim.len() && path.starts_with(claim) && path.as_bytes()[claim.len()] == b'.')
}

impl Gate {
    pub fn new(mirror: Mirror, expect_place: Option<u64>, quiet: Duration, push: bool) -> Self {
        Self {
            mirror,
            expect_place,
            quiet,
            push,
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
                json!({"gate": env!("CARGO_PKG_VERSION"), "protocol": crate::PROTOCOL, "expectPlace": self.expect_place}),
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
        if let Some(want) = self.expect_place {
            if want != b.place_id {
                return (409, json!({"error": format!("this gate mirrors place {want}, not {}", b.place_id)}));
            }
        }
        if let Err(e) = self.mirror.ensure_branch(&format!("studio/{}", b.place_id)) {
            self.last_error = Some(e.clone());
            return (409, json!({"error": e}));
        }
        self.sessions_started += 1;
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let id = format!("{:x}-{}", nanos, self.sessions_started);
        self.session = Some(Session {
            id: id.clone(),
            place_id: b.place_id,
            place_name: b.place_name,
            user_id: b.user_id,
            place: Place::default(),
            initial_done: false,
            dirty: false,
            last_change: Instant::now(),
            changed: BTreeSet::new(),
            removed: BTreeSet::new(),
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
        let mut errors = vec![];
        let mut touched = false;
        for id in m.removed {
            if let Some(old) = s.place.remove(id) {
                touched = true;
                if s.initial_done {
                    let p = old.dotted();
                    s.changed.remove(&p);
                    s.removed.insert(p);
                }
            }
        }
        for script in m.scripts {
            let p = script.dotted();
            let same = s.place.scripts.get(&script.id) == Some(&script);
            match s.place.upsert(script) {
                Ok(()) if !same => {
                    touched = true;
                    if s.initial_done {
                        s.removed.remove(&p);
                        s.changed.insert(p);
                    }
                }
                Ok(()) => {}
                Err(e) => errors.push(e),
            }
        }
        if let Some(c) = m.claims {
            s.claims = c;
        }
        let count = s.place.scripts.len();
        if m.initial_done && !s.initial_done {
            s.initial_done = true;
            let msg = format!("Snapshot of {} from Studio: {} scripts\n\nGate-Place: {}\n", label(s), count, s.place_id);
            self.commit_now(msg);
        } else if touched && s.initial_done {
            s.dirty = true;
            s.last_change = Instant::now();
        }
        (200, json!({"ok": errors.is_empty(), "scripts": count, "errors": errors, "lastCommit": self.last_commit}))
    }

    /// Commits pending changes once Studio has been quiet for `quiet`.
    pub fn tick(&mut self) {
        let Some(s) = self.session.as_ref() else { return };
        if !(s.initial_done && s.dirty && s.last_change.elapsed() >= self.quiet) {
            return;
        }
        let msg = change_message(s);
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
        let result = self.mirror.write_plan(&plan, &place_json).and_then(|_| self.mirror.commit(&message));
        match result {
            Ok(Some(sha)) => {
                self.commits += 1;
                self.last_commit = Some(sha);
                self.last_error = None;
                s.dirty = false;
                s.changed.clear();
                s.removed.clear();
                if self.push {
                    if let Err(e) = self.mirror.git(&["push", "-q", "-u", "origin", "HEAD"]) {
                        self.last_error = Some(e);
                    }
                }
            }
            Ok(None) => {
                s.dirty = false;
                s.changed.clear();
                s.removed.clear();
            }
            Err(e) => {
                // Keep it dirty; the next quiet spell retries.
                s.last_change = Instant::now();
                self.last_error = Some(e);
            }
        }
    }

    pub fn status(&self) -> Value {
        match &self.session {
            None => json!({"connected": false, "lastCommit": self.last_commit, "lastError": self.last_error, "mirror": self.mirror.dir}),
            Some(s) => json!({
                "connected": s.last_seen.elapsed() < Duration::from_secs(30),
                "secondsSinceSeen": s.last_seen.elapsed().as_secs(),
                "placeId": s.place_id,
                "placeName": s.place_name,
                "userId": s.user_id,
                "scripts": s.place.scripts.len(),
                "initialDone": s.initial_done,
                "pending": s.changed.len() + s.removed.len(),
                "claims": s.claims.len(),
                "commits": self.commits,
                "lastCommit": self.last_commit,
                "lastError": self.last_error,
                "mirror": self.mirror.dir,
            }),
        }
    }
}

fn label(s: &Session) -> String {
    if s.place_name.is_empty() { format!("place {}", s.place_id) } else { format!("{} ({})", s.place_name, s.place_id) }
}

fn change_message(s: &Session) -> String {
    let n = s.changed.len() + s.removed.len();
    let mut msg = format!("Studio: {n} script{} changed in {}\n\n", if n == 1 { "" } else { "s" }, label(s));
    let lines: Vec<String> = s
        .changed
        .iter()
        .map(|p| format!("M {p}"))
        .chain(s.removed.iter().map(|p| format!("D {p}")))
        .collect();
    for l in lines.iter().take(40) {
        msg.push_str(l);
        msg.push('\n');
    }
    if lines.len() > 40 {
        msg.push_str(&format!("...and {} more\n", lines.len() - 40));
    }
    msg.push('\n');
    let mut trailers = BTreeSet::new();
    for p in s.changed.iter().chain(s.removed.iter()) {
        for c in &s.claims {
            for cp in &c.paths {
                if covers(cp, p) {
                    trailers.insert(format!("Claimed-By: {} {} ({cp})", c.card, c.agent));
                }
            }
        }
    }
    for t in trailers {
        msg.push_str(&t);
        msg.push('\n');
    }
    msg.push_str(&format!("Gate-Place: {}\n", s.place_id));
    msg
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
                gate.lock().unwrap().tick();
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

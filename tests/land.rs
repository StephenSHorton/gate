//! `gate land` end to end: real git repos in temp folders, an in-process `gate serve` on
//! 127.0.0.1 (never another address: no firewall prompt), the `gate` binary, and a thread that
//! plays the Studio plugin. No Studio is ever started.

use gate::land::Repo;
use gate::mirror::Mirror;
use gate::server::{serve, Gate, Served};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

static N: AtomicU32 = AtomicU32::new(0);

fn temp_dir() -> PathBuf {
    let d = std::env::temp_dir().join(format!("gate-land-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
    let _ = std::fs::remove_dir_all(&d);
    d
}

/// path -> (source, stamp, GateLand)
type Place = BTreeMap<String, (String, Option<String>, Option<String>)>;

/// A container gate made, as the fake plugin keeps it: class, `GateMade`, `GateLand`.
#[derive(Clone, Debug)]
struct Folder {
    class: String,
    made: bool,
    land: Option<String>,
}

/// One shared place as Team Create shows it to every PC: its scripts (and which carry
/// `GateMade`), the containers `dir` made, its `ServerStorage` attributes, a server clock the
/// test moves, and a version that changes with any of them. `features` is what its plugins say
/// in `begin`; `keep_drops` makes them keep every `dropGroup` (as if a person added something).
#[derive(Default)]
struct World {
    place: Mutex<Place>,
    made: Mutex<BTreeSet<String>>,
    folders: Mutex<BTreeMap<String, Folder>>,
    attrs: Mutex<BTreeMap<String, String>>,
    clock: Mutex<f64>,
    version: AtomicU32,
    features: Mutex<Vec<String>>,
    keep_drops: AtomicBool,
    /// Every push op the plugins got.
    ops: Mutex<Vec<Value>>,
}

impl World {
    fn new() -> Arc<World> {
        let w = World::default();
        *w.clock.lock().unwrap() = 1_764_806_400.0;
        *w.features.lock().unwrap() = vec!["madeMark".into()];
        Arc::new(w)
    }
    fn now(&self) -> f64 {
        *self.clock.lock().unwrap()
    }
    fn advance(&self, secs: f64) {
        *self.clock.lock().unwrap() += secs;
    }
    fn attr(&self, name: &str) -> Option<String> {
        self.attrs.lock().unwrap().get(name).cloned()
    }
    fn set_attr(&self, name: &str, value: Option<&str>) {
        match value {
            Some(v) => self.attrs.lock().unwrap().insert(name.into(), v.into()),
            None => self.attrs.lock().unwrap().remove(name),
        };
        self.version.fetch_add(1, Ordering::SeqCst);
    }
}

/// A serve with one project, a connected fake Studio for place 3 that applies every job. Two
/// rigs on one `World` are two PCs in one Team Create session.
struct Rig {
    port: String,
    stop: Arc<AtomicBool>,
    handles: Vec<std::thread::JoinHandle<()>>,
    world: Arc<World>,
    jobs: Arc<AtomicU32>,
    mirror_dir: PathBuf,
    repo: PathBuf,
    machine: String,
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        for h in self.handles.drain(..) {
            let _ = h.join();
        }
        let _ = std::fs::remove_dir_all(&self.mirror_dir);
        let _ = std::fs::remove_dir_all(&self.repo);
    }
}

/// One pooled agent: a fresh connection per request runs Windows out of ports (10048) with
/// several fake plugins polling at once.
static AGENT: std::sync::LazyLock<ureq::Agent> = std::sync::LazyLock::new(ureq::Agent::new);

fn post(base: &str, path: &str, body: Value) -> (u16, Value) {
    match AGENT.post(&format!("{base}{path}")).send_json(body) {
        Ok(resp) => (resp.status(), resp.into_json().unwrap()),
        Err(ureq::Error::Status(code, resp)) => (code, resp.into_json().unwrap()),
        Err(e) => panic!("{e}"),
    }
}

fn get(base: &str, path: &str) -> Value {
    AGENT.get(&format!("{base}{path}")).call().unwrap().into_json().unwrap()
}

/// Scripts and folders as the plugin reports them; ids stay fixed per path (folders' under
/// `f:`). Also the ids of the ones gone.
fn report_of(world: &World, ids: &mut BTreeMap<String, u64>, next: &mut u64) -> (Value, Value, Vec<u64>) {
    let place = world.place.lock().unwrap();
    let made = world.made.lock().unwrap();
    let folders = world.folders.lock().unwrap();
    let gone: Vec<String> = ids
        .keys()
        .filter(|p| match p.strip_prefix("f:") {
            Some(f) => !folders.contains_key(f),
            None => !place.contains_key(*p),
        })
        .cloned()
        .collect();
    let removed = gone.iter().filter_map(|p| ids.remove(p)).collect();
    let (scripts, _) = scripts_list(&place, &made, ids, next);
    let list: Vec<Value> = folders
        .iter()
        .map(|(path, f)| {
            let id = *ids.entry(format!("f:{path}")).or_insert_with(|| {
                *next += 1;
                5000 + *next
            });
            let parts: Vec<&str> = path.split('.').collect();
            let chain: Vec<Value> = parts
                .iter()
                .enumerate()
                .map(|(i, n)| {
                    let last = i + 1 == parts.len();
                    json!({"id": if last { id } else { 10 + i as u64 }, "name": n, "class": if last { f.class.as_str() } else if i == 0 { n } else { "Folder" }})
                })
                .collect();
            json!({"id": id, "chain": chain, "gate": true, "foreign": false, "extras": false, "made": f.made, "land": f.land})
        })
        .collect();
    (scripts, Value::Array(list), removed)
}

/// Scripts as the plugin reports them; ids stay fixed per path. Also the ids of scripts gone.
fn scripts_list(place: &Place, made: &BTreeSet<String>, ids: &mut BTreeMap<String, u64>, next: &mut u64) -> (Value, Vec<u64>) {
    let gone: Vec<String> = ids.keys().filter(|p| !p.starts_with("f:") && !place.contains_key(*p)).cloned().collect();
    let removed = gone.iter().filter_map(|p| ids.remove(p)).collect();
    let list: Vec<Value> = place
        .iter()
        .map(|(path, (src, stamp, land))| {
            let id = *ids.entry(path.clone()).or_insert_with(|| {
                *next += 1;
                *next
            });
            let parts: Vec<&str> = path.split('.').collect();
            let chain: Vec<Value> = parts
                .iter()
                .enumerate()
                .map(|(i, n)| {
                    let last = i + 1 == parts.len();
                    json!({"id": if last { id } else { 10 + i as u64 }, "name": n, "class": if last { "ModuleScript" } else { "Folder" }})
                })
                .collect();
            json!({"id": id, "chain": chain, "source": src, "stamp": stamp, "land": land, "made": made.contains(path)})
        })
        .collect();
    (Value::Array(list), removed)
}

fn is_record_attr(name: &str) -> bool {
    gate::record::is_record_attr(name)
}

/// Lease holder at `now`, as the plugin's `leaseHolder` reads it (unreadable or expired: free).
fn lease_holder(text: Option<&String>, now: f64) -> Option<String> {
    let l: Value = serde_json::from_str(text?).ok()?;
    let until = l["until"].as_f64()?;
    (until > now).then(|| l["landId"].as_str().unwrap_or("").to_string())
}

/// The plugin's `applyRecordOp`, line for line.
fn record_op(attrs: &mut BTreeMap<String, String>, op: &Value, now: f64) -> (bool, Value) {
    let name = op["name"].as_str().unwrap_or("");
    let lease_ok = |n: &str| is_record_attr(n) && n.starts_with("GateLandLease_");
    match op["op"].as_str().unwrap() {
        "landRead" => {
            let mut values = serde_json::Map::new();
            for n in op["names"].as_array().unwrap().iter().filter_map(Value::as_str) {
                if let Some(v) = attrs.get(n).filter(|_| is_record_attr(n)) {
                    values.insert(n.into(), json!(v));
                }
            }
            let landed: Vec<&String> = attrs.keys().filter(|n| n.starts_with("GateLanded_")).collect();
            (true, json!({"values": values, "landed": landed}))
        }
        "landLease" => {
            if !lease_ok(name) {
                return (false, json!({"reason": "not a lease attribute"}));
            }
            let cur = attrs.get(name).cloned();
            if let Some(h) = lease_holder(cur.as_ref(), now) {
                if h != op["landId"].as_str().unwrap() {
                    return (false, json!({"reason": "held", "value": cur}));
                }
            }
            let text = json!({"holder": op["holder"], "landId": op["landId"], "until": now + op["ttl"].as_f64().unwrap()}).to_string();
            attrs.insert(name.into(), text.clone());
            (true, json!({"value": text}))
        }
        "landRelease" => {
            if !lease_ok(name) {
                return (false, json!({"reason": "not a lease attribute"}));
            }
            let Some(cur) = attrs.get(name).cloned() else { return (true, json!({})) };
            let l: Value = serde_json::from_str(&cur).unwrap_or(Value::Null);
            if l["landId"] == op["landId"] {
                attrs.remove(name);
                (true, json!({}))
            } else {
                (false, json!({"reason": "not ours", "value": cur}))
            }
        }
        "landRecord" => {
            let lease_name = op["lease"].as_str().unwrap_or("");
            if !(is_record_attr(name) && is_record_attr(lease_name)) || !op["value"].is_object() {
                return (false, json!({"reason": "bad landRecord"}));
            }
            let lease = attrs.get(lease_name).cloned();
            let l: Value = lease.as_deref().and_then(|t| serde_json::from_str(t).ok()).unwrap_or(Value::Null);
            if l["landId"] != op["landId"] {
                return (false, json!({"reason": "lease lost", "value": lease}));
            }
            let cur = attrs.get(name).cloned();
            if cur.as_deref() != op["expect"].as_str() {
                return (false, json!({"reason": "record changed", "value": cur}));
            }
            let mut rec = op["value"].clone();
            rec["at"] = json!(now);
            let text = rec.to_string();
            attrs.insert(name.into(), text.clone());
            (true, json!({"value": text}))
        }
        "landMinGate" => {
            let cur = attrs.get("GateMinGate").cloned();
            if cur.as_deref() != op["expect"].as_str() {
                return (false, json!({"reason": "min gate changed", "value": cur}));
            }
            attrs.insert("GateMinGate".into(), op["value"].as_str().unwrap().into());
            (true, json!({"value": op["value"]}))
        }
        other => (false, json!({"reason": format!("unknown record op {other}")})),
    }
}

/// The plugin's `applyRecord`: every op in one step, stopping at the first that fails.
fn record_job(world: &World, ops: &[Value]) -> Vec<Value> {
    let now = world.now();
    let mut attrs = world.attrs.lock().unwrap();
    let mut failed = false;
    let mut out = vec![];
    for op in ops {
        if failed {
            out.push(json!({"ok": false, "reason": "skipped", "now": now}));
            continue;
        }
        let (ok, mut answer) = record_op(&mut attrs, op, now);
        answer["ok"] = json!(ok);
        answer["now"] = json!(now);
        out.push(answer);
        failed = !ok;
    }
    drop(attrs);
    world.version.fetch_add(1, Ordering::SeqCst);
    out
}

fn attrs_json(world: &World) -> Value {
    json!(world.attrs.lock().unwrap().clone())
}

/// Plays the plugin: applies queued jobs like the Luau plugin does (expect checks and record
/// jobs included), reports the scripts and record attributes whenever the shared place changed
/// (Team Create bringing another PC's land), then the results.
fn plugin(base: String, session: String, world: Arc<World>, jobs: Arc<AtomicU32>, stop: Arc<AtomicBool>) {
    let mut ids = BTreeMap::new();
    let mut next = 100;
    let mut seen = world.version.load(Ordering::SeqCst);
    let sync = |ids: &mut BTreeMap<String, u64>, next: &mut u64| {
        let (scripts, folders, removed) = report_of(&world, ids, next);
        let (code, v) = post(&base, "/gate/scripts", json!({"session": session, "scripts": scripts, "folders": folders, "removed": removed, "gateAttrs": attrs_json(&world)}));
        assert_eq!(code, 200, "{v}");
    };
    while !stop.load(Ordering::SeqCst) {
        let out = get(&base, &format!("/gate/outbox?session={session}"));
        let Some(job) = out["job"].as_u64() else {
            let v = world.version.load(Ordering::SeqCst);
            if v != seen {
                seen = v;
                sync(&mut ids, &mut next);
            }
            std::thread::sleep(Duration::from_millis(30));
            continue;
        };
        if out["record"] == true {
            let results = record_job(&world, out["ops"].as_array().unwrap());
            let (code, v) = post(&base, "/gate/applied", json!({"session": session, "job": job, "results": results, "gateAttrs": attrs_json(&world)}));
            assert_eq!(code, 200, "{v}");
            continue;
        }
        let mut results = vec![];
        {
            let mut place = world.place.lock().unwrap();
            let mut made = world.made.lock().unwrap();
            let mut folders = world.folders.lock().unwrap();
            world.ops.lock().unwrap().extend(out["ops"].as_array().unwrap().iter().cloned());
            for op in out["ops"].as_array().unwrap() {
                let path = op["path"].as_array().unwrap().iter().map(|p| p.as_str().unwrap()).collect::<Vec<_>>().join(".");
                let res = match op["op"].as_str().unwrap() {
                    // containers below a service: made as the op says (a service is always there)
                    "dir" if path.contains('.') && !folders.contains_key(&path) => {
                        let f = Folder { class: op["class"].as_str().unwrap().into(), made: op["made"] == true, land: op["land"].as_str().map(String::from) };
                        folders.insert(path, f);
                        json!({"ok": true})
                    }
                    "dir" => json!({"ok": true, "existed": true}),
                    "rmdir" => {
                        folders.remove(&path);
                        json!({"ok": true})
                    }
                    // the plugin's dropGroup, as far as this place can tell: every member there
                    // and gate-made, then all of it goes
                    "dropGroup" if world.keep_drops.load(Ordering::SeqCst) => {
                        json!({"ok": false, "kept": true, "reason": format!("{path}.Pad is in it and gate didn't plan it (added since gate looked?); nothing in {path} was deleted")})
                    }
                    "dropGroup" => {
                        let members: Vec<String> = op["members"].as_array().unwrap().iter().map(|m| m["path"].as_array().unwrap().iter().map(|p| p.as_str().unwrap()).collect::<Vec<_>>().join(".")).collect();
                        let ok = members.iter().all(|m| made.contains(m) || folders.get(m).is_some_and(|f| f.made));
                        if ok {
                            let under = |p: &str| p == path || p.starts_with(&format!("{path}."));
                            place.retain(|p, _| !under(p));
                            made.retain(|p| !under(p));
                            folders.retain(|p, _| !under(p));
                            json!({"ok": true})
                        } else {
                            json!({"ok": false, "kept": true, "reason": "isn't something gate made"})
                        }
                    }
                    "put" => {
                        let cur = place.get(&path).map(|(src, _, _)| src.clone());
                        // GateLand: set by a land's op, else what the script already carried
                        let land = op["land"].as_str().map(String::from).or_else(|| place.get(&path).and_then(|(_, _, l)| l.clone()));
                        if cur != op["expect"].as_str().map(String::from) {
                            json!({"ok": false, "reason": "changed in Studio since gate looked"})
                        } else {
                            if op["made"] == true {
                                made.insert(path.clone());
                            }
                            place.insert(path, (op["source"].as_str().unwrap().into(), op["stamp"].as_str().map(String::from), land));
                            json!({"ok": true})
                        }
                    }
                    "del" => {
                        place.remove(&path);
                        made.remove(&path);
                        json!({"ok": true})
                    }
                    other => panic!("{other}"),
                };
                results.push(res);
            }
        }
        world.version.fetch_add(1, Ordering::SeqCst);
        seen = world.version.load(Ordering::SeqCst);
        sync(&mut ids, &mut next);
        let (code, v) = post(&base, "/gate/applied", json!({"session": session, "job": job, "results": results}));
        assert_eq!(code, 200, "{v}");
        jobs.fetch_add(1, Ordering::SeqCst);
    }
}

fn g(dir: &Path, args: &[&str]) -> String {
    Mirror::new(dir).git(args).unwrap().trim().to_string()
}

/// A repo on branch main with a Luau project for place 3 (`ReplicatedStorage.TS` <- `out`).
fn project_repo(extra: Value) -> PathBuf {
    let repo = temp_dir();
    std::fs::create_dir_all(repo.join("out")).unwrap();
    let mut project = json!({"name": "t", "servePlaceIds": [3],
        "tree": {"$className": "DataModel", "ReplicatedStorage": {"$className": "ReplicatedStorage", "TS": {"$path": "out"}}}});
    if let Some(o) = extra.as_object() {
        for (k, v) in o {
            project[k] = v.clone();
        }
    }
    std::fs::write(repo.join("default.project.json"), project.to_string()).unwrap();
    std::fs::write(repo.join("out/A.luau"), "return 'a'\n").unwrap();
    g(&repo, &["init", "-q", "-b", "main"]);
    g(&repo, &["config", "user.name", "test"]);
    g(&repo, &["config", "user.email", "test@localhost"]);
    g(&repo, &["config", "core.autocrlf", "false"]);
    g(&repo, &["add", "-A"]);
    g(&repo, &["commit", "-q", "-m", "project"]);
    repo
}

fn commit(repo: &Path, file: &str, text: &str) -> String {
    let p = repo.join(file);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(&p, text).unwrap();
    g(repo, &["add", "-A"]);
    g(repo, &["commit", "-q", "-m", file]);
    g(repo, &["rev-parse", "HEAD"])
}

fn rig(repo: PathBuf) -> Rig {
    rig_on(repo, World::new(), "PC-A", 7)
}

/// A PC: its own serve, mirror and clone, its Studio (Roblox user `user`) in the shared `world`.
fn rig_on(repo: PathBuf, world: Arc<World>, machine: &str, user: u64) -> Rig {
    let mirror_dir = temp_dir();
    let mirror = Mirror::new(&mirror_dir);
    mirror.ensure_repo().unwrap();
    mirror.git(&["config", "user.name", "test"]).unwrap();
    mirror.git(&["config", "user.email", "test@localhost"]).unwrap();
    let pf = gate::server::canonical(&repo.join("default.project.json")).unwrap();
    let served = vec![Served { project: pf, places: vec![3] }];
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let addr = server.server_addr().to_ip().unwrap();
    let base = format!("http://{addr}");
    let gate = Arc::new(Mutex::new(Gate::new(Some(mirror), served, vec![], Duration::from_millis(100), false)));
    let stop = Arc::new(AtomicBool::new(false));
    let s2 = stop.clone();
    let mut handles = vec![std::thread::spawn(move || serve(server, gate, s2))];
    let (code, v) = post(
        &base,
        "/gate/begin",
        json!({"protocol": gate::PROTOCOL, "placeId": 3, "placeName": "Shared", "userId": user, "client": format!("studio-{machine}"), "gateAttrs": attrs_json(&world), "features": world.features.lock().unwrap().clone()}),
    );
    assert_eq!(code, 200, "{v}");
    let session = v["session"].as_str().unwrap().to_string();
    let mut ids = BTreeMap::new();
    let (scripts, folders, _) = report_of(&world, &mut ids, &mut 100);
    post(&base, "/gate/scripts", json!({"session": session, "scripts": scripts, "folders": folders, "initialDone": true}));
    let jobs = Arc::new(AtomicU32::new(0));
    {
        let (b, s, w, j, st) = (base.clone(), session, world.clone(), jobs.clone(), stop.clone());
        // a fresh plugin re-reports everything on its first change; force one now
        w.version.fetch_add(1, Ordering::SeqCst);
        handles.push(std::thread::spawn(move || plugin(b, s, w, j, st)));
    }
    Rig { port: addr.port().to_string(), stop, handles, world, jobs, mirror_dir, repo, machine: machine.into() }
}

fn gate_cmd_on(r: &Rig, dir: &Path, args: &[&str]) -> std::process::Command {
    let mut c = gate_cmd(dir, args);
    c.env("GATE_MACHINE", &r.machine);
    c
}

fn gate_cmd(dir: &Path, args: &[&str]) -> std::process::Command {
    // An empty home of its own: never the real ~/.gate (copies.json decides push targets).
    let home = std::env::temp_dir().join(format!("gate-land-home-{}", std::process::id()));
    std::fs::create_dir_all(&home).unwrap();
    let mut c = std::process::Command::new(env!("CARGO_BIN_EXE_gate"));
    c.current_dir(dir).args(args).env("USERPROFILE", &home).env("HOME", &home).env_remove("ROBLOX_API_KEY");
    // the fake plugins share one attribute store: no replication delay to settle
    c.env("GATE_LAND_SETTLE_MS", "0").env("GATE_MACHINE", "PC-A");
    c
}

/// Runs `gate <args> --json --port <rig>` in the repo: (exit code, the JSON object, stderr).
fn gate_json(r: &Rig, dir: &Path, args: &[&str]) -> (i32, Value, String) {
    let mut a: Vec<&str> = args.to_vec();
    a.extend(["--json", "--port", &r.port]);
    let out = gate_cmd_on(r, dir, &a).output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let v: Value = serde_json::from_str(stdout.trim()).unwrap_or_else(|e| panic!("stdout isn't one JSON object ({e}): {stdout}"));
    (out.status.code().unwrap_or(-1), v, String::from_utf8_lossy(&out.stderr).into())
}

fn landed(repo: &Path) -> Option<String> {
    Repo::find(repo).unwrap().landed(3).unwrap()
}

fn src(r: &Rig, path: &str) -> Option<String> {
    r.world.place.lock().unwrap().get(path).map(|(s, _, _)| s.clone())
}

#[test]
fn first_land_needs_init_then_lands_and_records_main() {
    let repo = project_repo(json!({}));
    let r = rig(repo.clone());
    let main = g(&repo, &["rev-parse", "main"]);

    let (code, v, _) = gate_json(&r, &repo, &["land"]);
    assert_eq!(code, 2, "{v}");
    assert!(v["error"].as_str().unwrap().contains("gate land --init"), "{v}");
    assert_eq!(v["ancestry"], "refused");
    assert_eq!(v["state"], "refused", "every land JSON has a state: {v}");
    assert_eq!(landed(&repo), None);
    assert_eq!(r.jobs.load(Ordering::SeqCst), 0, "a refused land pushes nothing");
    // an error before anything ran (finish_err) says `failed`
    let (code, v, _) = gate_json(&r, &repo, &["land", "--min-gate", "soon"]);
    assert_eq!((code, v["state"].as_str()), (1, Some("failed")), "{v}");

    let (code, v, _) = gate_json(&r, &repo, &["land", "--init"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["landed"], main.as_str());
    assert_eq!(v["previous"], Value::Null);
    assert_eq!(v["ancestry"], "init");
    assert_eq!(v["state"], "done");
    assert_eq!(v["placeId"], 3);
    assert_eq!(v["build"], Value::Null);
    assert_eq!(landed(&repo).as_deref(), Some(main.as_str()));
    assert_eq!(src(&r, "ReplicatedStorage.TS.A").as_deref(), Some("return 'a'\n"));
    // the build worktree is out of the way: the main worktree stays clean
    assert!(repo.join(".gate/land/default.project.json").exists());
    assert_eq!(g(&repo, &["status", "--porcelain"]), "");

    // --init again is refused: the place is landed
    let (code, v, _) = gate_json(&r, &repo, &["land", "--init"]);
    assert_eq!(code, 2, "{v}");
    assert!(v["error"].as_str().unwrap().contains("without --init"), "{v}");
}

#[test]
fn fast_forward_lands_then_moved_main_is_refused_unless_forced() {
    let repo = project_repo(json!({}));
    let r = rig(repo.clone());
    let first = g(&repo, &["rev-parse", "main"]);
    assert_eq!(gate_json(&r, &repo, &["land", "--init"]).0, 0);

    // main moves on: a fast-forward lands and moves the ref
    let second = commit(&repo, "out/B.luau", "return 'b'\n");
    let (code, v, _) = gate_json(&r, &repo, &["land"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["previous"], first.as_str());
    assert_eq!(v["landed"], second.as_str());
    assert_eq!(v["ancestry"], "fastForward");
    assert_eq!(src(&r, "ReplicatedStorage.TS.B").as_deref(), Some("return 'b'\n"));

    // main is rewound to a sibling that lacks B (another agent's land): refused
    g(&repo, &["checkout", "-q", "-b", "side", &first]);
    let sibling = commit(&repo, "out/C.luau", "return 'c'\n");
    g(&repo, &["checkout", "-q", "main"]);
    g(&repo, &["reset", "-q", "--hard", &sibling]);
    let jobs = r.jobs.load(Ordering::SeqCst);
    let (code, v, _) = gate_json(&r, &repo, &["land"]);
    assert_eq!(code, 2, "{v}");
    let e = v["error"].as_str().unwrap();
    assert!(e.contains("main moved since the last land") && e.contains("Merge main into your branch"), "{e}");
    assert_eq!(landed(&repo).as_deref(), Some(second.as_str()));
    assert_eq!(r.jobs.load(Ordering::SeqCst), jobs, "nothing pushed");
    assert!(src(&r, "ReplicatedStorage.TS.C").is_none());

    // text mode says the same on stderr, exit 2
    let out = gate_cmd(&repo, &["land", "--port", &r.port]).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("main moved since the last land"));

    // --force lands anyway, loudly, and B (which main lacks) goes
    let (code, v, err) = gate_json(&r, &repo, &["land", "--force"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["ancestry"], "forced");
    assert!(!err.contains("WARNING"), "with --json warnings are only in the JSON: {err}");
    assert!(v["warnings"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().contains("reverted")), "{v}");
    assert_eq!(landed(&repo).as_deref(), Some(sibling.as_str()));
    assert!(src(&r, "ReplicatedStorage.TS.B").is_none(), "the forced land reverted B");
    assert_eq!(src(&r, "ReplicatedStorage.TS.C").as_deref(), Some("return 'c'\n"));
}

/// A land of the main the place's record already names pushes nothing and exits 0 (state
/// `alreadyLanded`), unless `--again`.
#[test]
fn an_unchanged_main_is_already_landed() {
    let repo = project_repo(json!({}));
    let r = rig(repo.clone());
    let main = g(&repo, &["rev-parse", "main"]);
    assert_eq!(gate_json(&r, &repo, &["land", "--init"]).0, 0);
    let id = repo_id(&repo);
    let jobs = r.jobs.load(Ordering::SeqCst);
    let (code, v, err) = gate_json(&r, &repo, &["land"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!((v["state"].as_str(), v["landed"].as_str(), v["previous"].as_str()), (Some("alreadyLanded"), Some(main.as_str()), Some(main.as_str())), "{v}");
    assert_eq!((v["previousFrom"].as_str(), v["record"]["sha"].as_str()), (Some("place"), Some(main.as_str())), "{v}");
    assert!(v["build"].is_null() && v["job"].is_null(), "nothing built or pushed: {v}");
    assert_eq!(r.jobs.load(Ordering::SeqCst), jobs, "nothing pushed");
    assert_eq!(r.world.attr(&gate::record::lease_attr(&id)), None, "the lease is given back");
    // the GateMinGate warning is in the JSON, never also on stderr
    assert!(v["warnings"][0].as_str().unwrap().contains("GateMinGate"), "{v}");
    assert!(!err.contains("WARNING"), "{err}");
    // text mode says so, and prints the warning on stderr
    let out = gate_cmd(&repo, &["land", "--port", &r.port]).output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out.stdout).contains("Already landed"), "{}", String::from_utf8_lossy(&out.stdout));
    assert_eq!(String::from_utf8_lossy(&out.stderr).matches("gate: WARNING:").count(), 1);
    // --again lands it anyway
    let (code, v, _) = gate_json(&r, &repo, &["land", "--again"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["state"], "done");
    assert_eq!(v["landed"], main.as_str());
    assert_eq!(v["record"]["project"], "default.project.json", "the record names the project it built: {v}");

    // the local ref is only a cache: a clone whose ref lags (another clone landed) catches up
    g(&repo, &["update-ref", "-d", &gate::land::landed_ref(3)]);
    let (code, v, _) = gate_json(&r, &repo, &["land"]);
    assert_eq!((code, v["state"].as_str()), (0, Some("alreadyLanded")), "{v}");
    assert_eq!(landed(&repo).as_deref(), Some(main.as_str()), "alreadyLanded updates the local cache");

    // a record that doesn't name this project (an older gate's, or another project file of the
    // repo landing into the same place) is never already landed
    let name = gate::record::landed_attr(&id);
    let mut rec: Value = serde_json::from_str(&r.world.attr(&name).unwrap()).unwrap();
    rec.as_object_mut().unwrap().remove("project");
    r.world.set_attr(&name, Some(&rec.to_string()));
    let (code, v, _) = gate_json(&r, &repo, &["land"]);
    assert_eq!((code, v["state"].as_str()), (0, Some("done")), "{v}");
    assert_eq!(v["record"]["project"], "default.project.json", "{v}");
    let (code, v, _) = gate_json(&r, &repo, &["land"]);
    assert_eq!((code, v["state"].as_str()), (0, Some("alreadyLanded")), "{v}");
}

#[test]
fn dry_run_plans_and_leaves_the_ref() {
    let repo = project_repo(json!({}));
    let r = rig(repo.clone());
    let first = g(&repo, &["rev-parse", "main"]);
    // dry run of a first land: shows the plan, records nothing
    let (code, v, _) = gate_json(&r, &repo, &["land", "--init", "--dry-run"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["dryRun"], true);
    assert_eq!(v["state"], "planned");
    assert_eq!(v["landed"], Value::Null);
    assert!(v["plan"].as_array().unwrap().iter().any(|o| o["op"] == "create" && o["path"] == "ReplicatedStorage.TS.A"), "{v}");
    assert_eq!(landed(&repo), None);

    assert_eq!(gate_json(&r, &repo, &["land", "--init"]).0, 0);
    let jobs = r.jobs.load(Ordering::SeqCst);
    commit(&repo, "out/B.luau", "return 'b'\n");
    // leftovers of an earlier build in .gate/land are cleaned, never pushed
    std::fs::write(repo.join(".gate/land/out/Stale.luau"), "return 'stale'\n").unwrap();
    let (code, v, _) = gate_json(&r, &repo, &["land", "--dry-run"]);
    assert_eq!(code, 0, "{v}");
    let plan = v["plan"].as_array().unwrap();
    assert!(plan.iter().any(|o| o["op"] == "create" && o["path"] == "ReplicatedStorage.TS.B"), "{v}");
    assert!(plan.iter().all(|o| o["path"] != "ReplicatedStorage.TS.Stale"), "{v}");
    assert_eq!(v["landed"], Value::Null);
    assert_eq!(v["previous"], first.as_str());
    assert_eq!(landed(&repo).as_deref(), Some(first.as_str()));
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(r.jobs.load(Ordering::SeqCst), jobs, "a dry run queues nothing");
    assert!(src(&r, "ReplicatedStorage.TS.B").is_none());
}

#[test]
fn lands_wait_for_each_other() {
    let repo = project_repo(json!({}));
    let r = rig(repo.clone());
    assert_eq!(gate_json(&r, &repo, &["land", "--init"]).0, 0);
    let second = commit(&repo, "out/B.luau", "return 'b'\n");

    // another land holds the lock: this one waits, moves nothing, then goes
    let held = Repo::find(&repo).unwrap().lock(Duration::from_secs(5), &|| {}).unwrap();
    let child = gate_cmd(&repo, &["land", "--json", "--port", &r.port])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(1500));
    assert_ne!(landed(&repo).as_deref(), Some(second.as_str()), "landed while another land held the lock");
    assert!(src(&r, "ReplicatedStorage.TS.B").is_none());
    drop(held);
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stdout));
    assert!(String::from_utf8_lossy(&out.stderr).contains("waiting: another gate land"));
    assert_eq!(landed(&repo).as_deref(), Some(second.as_str()));

    // two lands at once, each with a slow build: the builds never overlap
    let log = temp_dir();
    std::fs::create_dir_all(&log).unwrap();
    let log = log.join("builds.log");
    let ls = log.to_string_lossy().to_string();
    let build = if cfg!(windows) {
        format!("echo start>>\"{ls}\" & ping -n 2 127.0.0.1 >nul & echo end>>\"{ls}\"")
    } else {
        format!("echo start >> '{ls}'; sleep 1; echo end >> '{ls}'")
    };
    let spawn = || {
        gate_cmd(&repo, &["land", "--json", "--again", "--build", &build, "--port", &r.port])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap()
    };
    let (a, b) = (spawn(), spawn());
    for c in [a, b] {
        let out = c.wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(0), "{} {}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    }
    let lines: Vec<String> = std::fs::read_to_string(&log).unwrap().lines().map(|l| l.trim().to_string()).collect();
    assert_eq!(lines, ["start", "end", "start", "end"]);
    let _ = std::fs::remove_dir_all(log.parent().unwrap());
}

#[test]
fn direct_push_into_a_landed_place_warns_but_goes_in() {
    let repo = project_repo(json!({}));
    let r = rig(repo.clone());
    // before any land: no warning
    let (code, v, _) = gate_json(&r, &repo, &["push", "--dry-run"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["warnings"], json!([]));

    assert_eq!(gate_json(&r, &repo, &["land", "--init"]).0, 0);
    std::fs::write(repo.join("out/Hot.luau"), "return 'hotfix'\n").unwrap();
    let (code, v, _) = gate_json(&r, &repo, &["push"]);
    assert_eq!(code, 0, "{v}");
    let w = v["warnings"][0].as_str().unwrap();
    assert!(w.contains("landed from main through gate land") && w.contains("overwritten by the next land"), "{w}");
    assert_eq!(src(&r, "ReplicatedStorage.TS.Hot").as_deref(), Some("return 'hotfix'\n"), "a warning, not a refusal");

    std::fs::write(repo.join("out/Hot.luau"), "return 'hotfix 2'\n").unwrap();
    let out = gate_cmd(&repo, &["push", "--port", &r.port]).output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out.stderr).contains("WARNING: this place is landed from main"));

    // and the next land overwrites what main lacks, as the warning says
    std::fs::remove_file(repo.join("out/Hot.luau")).unwrap();
    commit(&repo, "out/B.luau", "return 'b'\n");
    assert_eq!(gate_json(&r, &repo, &["land"]).0, 0);
    assert!(src(&r, "ReplicatedStorage.TS.Hot").is_none());
}

#[test]
fn land_runs_the_build_and_a_failed_build_moves_nothing() {
    // the project file names its build; the build writes the script from src/
    let build = if cfg!(windows) { "copy /Y src\\Gen.luau out\\Gen.luau >nul" } else { "cp src/Gen.luau out/Gen.luau" };
    let repo = project_repo(json!({"gate": {"land": {"build": build}}}));
    std::fs::write(repo.join(".gitignore"), "out/Gen.luau\n").unwrap();
    commit(&repo, "src/Gen.luau", "return 'generated'\n");
    let r = rig(repo.clone());
    let (code, v, _) = gate_json(&r, &repo, &["land", "--init"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["build"], build);
    assert_eq!(v["buildFrom"], "project");
    assert_eq!(src(&r, "ReplicatedStorage.TS.Gen").as_deref(), Some("return 'generated'\n"));
    let landed_once = landed(&repo);

    commit(&repo, "out/B.luau", "return 'b'\n");
    let fail = "exit 3";
    let (code, v, _) = gate_json(&r, &repo, &["land", "--build", fail]);
    assert_eq!(code, 1, "{v}");
    assert!(v["error"].as_str().unwrap().contains("failed"), "{v}");
    assert_eq!(landed(&repo), landed_once);
    assert!(src(&r, "ReplicatedStorage.TS.B").is_none());
}

// ---------------------------------------------------------------------------------------------
// The shared landed record (world.md W1): two PCs, one place.

/// A second clone of `repo`'s history, as another PC has it.
fn clone_of(repo: &Path) -> PathBuf {
    let other = temp_dir();
    g(repo, &["clone", "-q", &repo.to_string_lossy(), &other.to_string_lossy()]);
    g(&other, &["config", "user.name", "test-b"]);
    g(&other, &["config", "user.email", "b@localhost"]);
    g(&other, &["config", "core.autocrlf", "false"]);
    other
}

fn repo_id(repo: &Path) -> String {
    let r = Repo::find(repo).unwrap();
    let tip = r.tip("main").unwrap();
    gate::record::repo_id(&r, &tip, Path::new("default.project.json")).unwrap().0
}

fn record_of(world: &World, id: &str) -> Option<gate::record::Record> {
    gate::record::parse_record(world.attr(&gate::record::landed_attr(id)).as_deref()).unwrap()
}

/// Waits until `r`'s serve has heard the place's `name` attribute be `value`.
fn wait_attr(r: &Rig, name: &str, value: Option<&str>) {
    let base = format!("http://127.0.0.1:{}", r.port);
    for _ in 0..200 {
        let s = get(&base, "/gate/status");
        if s["places"][0]["gateAttrs"][name].as_str() == value {
            return;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    panic!("serve never saw {name} = {value:?}");
}

#[test]
fn two_pcs_land_in_turn_through_the_place_record_and_a_stale_land_is_refused() {
    let world = World::new();
    let repo_a = project_repo(json!({}));
    let repo_b = clone_of(&repo_a);
    let id = repo_id(&repo_a);
    assert_eq!(repo_id(&repo_b), id, "every clone of one history names the same record");
    let a = rig_on(repo_a.clone(), world.clone(), "PC-A", 7);
    let b = rig_on(repo_b.clone(), world.clone(), "PC-B", 8);

    // PC A lands first (--init: the place has no record yet)
    let first = g(&repo_a, &["rev-parse", "main"]);
    let (code, v, _) = gate_json(&a, &repo_a, &["land", "--init"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["repoId"], id.as_str());
    assert_eq!(v["repoIdFrom"], "root");
    let rec = record_of(&world, &id).expect("the land is recorded in the place");
    assert_eq!(rec.sha, first);
    assert_eq!(rec.by.machine, "PC-A");
    assert_eq!(rec.by.user_id, Some(7));
    assert_eq!(rec.at, world.now(), "server time, from the plugin");
    assert_eq!(v["record"]["sha"], first.as_str());
    assert_eq!(world.attr(&gate::record::lease_attr(&id)), None, "the lease is given back");

    // PC B has no local ref, but the place's record is there: no --init, a fast-forward on it
    g(&repo_b, &["pull", "-q", "--ff-only", "origin", "main"]);
    let b_tip = commit(&repo_b, "out/B.luau", "return 'b'\n");
    assert_eq!(landed(&repo_b), None);
    let (code, v, _) = gate_json(&b, &repo_b, &["land"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["previous"], first.as_str());
    assert_eq!(v["previousFrom"], "place");
    assert_eq!(v["ancestry"], "fastForward");
    assert_eq!(src(&b, "ReplicatedStorage.TS.B").as_deref(), Some("return 'b'\n"));
    let rec = record_of(&world, &id).unwrap();
    assert_eq!((rec.sha.as_str(), rec.prev.as_deref(), rec.by.machine.as_str(), rec.by.user_id), (b_tip.as_str(), Some(first.as_str()), "PC-B", Some(8)));
    assert_eq!(landed(&repo_b).as_deref(), Some(b_tip.as_str()), "the local ref caches the record");

    // a direct push from PC A warns from the place's record (A's own ref is out of date)
    let (code, v, _) = gate_json(&a, &repo_a, &["push", "--dry-run"]);
    assert_eq!(code, 0, "{v}");
    let w = v["warnings"][0].as_str().unwrap();
    assert!(w.contains(&b_tip[..7]) && w.contains("Roblox user 8 on PC-B"), "{w}");

    // PC A never fetched B's land: its land would revert B. Refused, nothing pushed
    commit(&repo_a, "out/C.luau", "return 'c'\n");
    let jobs = a.jobs.load(Ordering::SeqCst);
    let (code, v, _) = gate_json(&a, &repo_a, &["land"]);
    assert_eq!(code, 2, "{v}");
    let e = v["error"].as_str().unwrap();
    assert!(e.contains("doesn't have that commit") && e.contains("git fetch") && e.contains("PC-B"), "{e}");
    assert_eq!(a.jobs.load(Ordering::SeqCst), jobs, "nothing pushed");
    assert_eq!(record_of(&world, &id).unwrap().sha, b_tip);
    assert_eq!(src(&a, "ReplicatedStorage.TS.B").as_deref(), Some("return 'b'\n"));
    assert_eq!(world.attr(&gate::record::lease_attr(&id)), None, "a refused land gives the lease back");

    // fetched but not merged: still refused (main lacks it)
    g(&repo_a, &["fetch", "-q", &repo_b.to_string_lossy(), "main:refs/remotes/b/main"]);
    let (code, v, _) = gate_json(&a, &repo_a, &["land"]);
    assert_eq!(code, 2, "{v}");
    assert!(v["error"].as_str().unwrap().contains("main moved since the last land"), "{v}");

    // merged: lands, keeping B's script
    g(&repo_a, &["merge", "-q", "--no-edit", "b/main"]);
    let merged = g(&repo_a, &["rev-parse", "main"]);
    let (code, v, _) = gate_json(&a, &repo_a, &["land"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["previous"], b_tip.as_str());
    assert_eq!(record_of(&world, &id).unwrap().sha, merged);
    assert_eq!(src(&a, "ReplicatedStorage.TS.B").as_deref(), Some("return 'b'\n"));
    assert_eq!(src(&a, "ReplicatedStorage.TS.C").as_deref(), Some("return 'c'\n"));
    assert_eq!(landed(&repo_a).as_deref(), Some(merged.as_str()));
    drop(b);
}

/// One PC, one serve delivering clone A's project: a second clone of the same repo lands into
/// its place from B's own files; an unrelated repo and another project file in B are refused;
/// and A and B landing at once take turns on the place's lease (their local locks differ).
#[test]
fn a_second_clone_lands_into_a_place_served_from_the_first() {
    let repo_a = project_repo(json!({}));
    let repo_b = clone_of(&repo_a);
    let id = repo_id(&repo_a);
    let r = rig(repo_a.clone());
    let (code, v, _) = gate_json(&r, &repo_a, &["land", "--init"]);
    assert_eq!(code, 0, "{v}");

    // B moves main (A's files don't have it) and lands through the serve of A's project
    let b_tip = commit(&repo_b, "out/A.luau", "return 'from b'
");
    let (code, v, err) = gate_json(&r, &repo_b, &["land"]);
    assert_eq!(code, 0, "{v} {err}");
    let b_dir = gate::server::canonical(&repo_b).unwrap();
    assert!(Path::new(v["project"].as_str().unwrap()).starts_with(&b_dir), "{v}");
    assert_eq!(src(&r, "ReplicatedStorage.TS.A").as_deref(), Some("return 'from b'
"), "B's files, not A's");
    assert_eq!(std::fs::read_to_string(repo_a.join("out/A.luau")).unwrap(), "return 'a'
");
    assert_eq!(record_of(&r.world, &id).unwrap().sha, b_tip);

    // an unrelated repo with the same project file and place: refused with the usual words
    let other = project_repo(json!({"name": "other"}));
    assert_ne!(repo_id(&other), id);
    let (code, v, _) = gate_json(&r, &other, &["push"]);
    assert_ne!(code, 0, "{v}");
    let e = v["error"].as_str().unwrap_or_default();
    assert!(e.contains("isn't a project this serve delivers") && e.contains("same git repo"), "{v}");
    // another project file in B that serve doesn't deliver: refused too
    std::fs::create_dir_all(repo_b.join("sub/out")).unwrap();
    std::fs::copy(repo_b.join("default.project.json"), repo_b.join("sub/default.project.json")).unwrap();
    std::fs::write(repo_b.join("sub/out/A.luau"), "return 'sub'
").unwrap();
    let (code, v, _) = gate_json(&r, &repo_b, &["push", "--project", "sub/default.project.json"]);
    assert_ne!(code, 0, "{v}");
    assert!(v["error"].as_str().unwrap_or_default().contains("isn't a project this serve delivers"), "{v}");
    std::fs::remove_dir_all(repo_b.join("sub")).unwrap();
    assert_eq!(src(&r, "ReplicatedStorage.TS.A").as_deref(), Some("return 'from b'
"), "nothing refused went in");

    // A and B land at once, each with a slow build: one waits on the lease, builds never overlap
    g(&repo_a, &["pull", "-q", "--ff-only", &repo_b.to_string_lossy(), "main"]);
    let log = temp_dir();
    std::fs::create_dir_all(&log).unwrap();
    let log = log.join("builds.log");
    let ls = log.to_string_lossy().to_string();
    let build = if cfg!(windows) {
        format!("echo start>>\"{ls}\" & ping -n 2 127.0.0.1 >nul & echo end>>\"{ls}\"")
    } else {
        format!("echo start >> '{ls}'; sleep 1; echo end >> '{ls}'")
    };
    let spawn = |dir: &Path| {
        gate_cmd(dir, &["land", "--json", "--again", "--build", &build, "--port", &r.port])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap()
    };
    let (a, b) = (spawn(&repo_a), spawn(&repo_b));
    let mut errs = String::new();
    for c in [a, b] {
        let out = c.wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(0), "{} {}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        errs += &String::from_utf8_lossy(&out.stderr);
    }
    let lines: Vec<String> = std::fs::read_to_string(&log).unwrap().lines().map(|l| l.trim().to_string()).collect();
    assert_eq!(lines, ["start", "end", "start", "end"]);
    assert!(errs.contains("holds the lease"), "{errs}");
    assert_eq!(record_of(&r.world, &id).unwrap().sha, b_tip);
    assert_eq!(r.world.attr(&gate::record::lease_attr(&id)), None, "the lease is given back");
    let _ = std::fs::remove_dir_all(log.parent().unwrap());
    let _ = std::fs::remove_dir_all(&other);
    let _ = std::fs::remove_dir_all(&repo_b);
}

#[test]
fn a_held_lease_waits_until_it_expires() {
    let repo = project_repo(json!({}));
    let r = rig(repo.clone());
    assert_eq!(gate_json(&r, &repo, &["land", "--init"]).0, 0);
    let id = repo_id(&repo);
    let lease = gate::record::lease_attr(&id);
    let tip = commit(&repo, "out/B.luau", "return 'b'\n");

    // another PC's land holds the lease (until server time + 60 s)
    let theirs = json!({"holder": "PC-Z", "landId": "z", "until": r.world.now() + 60.0}).to_string();
    r.world.set_attr(&lease, Some(&theirs));
    let jobs = r.jobs.load(Ordering::SeqCst);
    let (code, v, err) = gate_json(&r, &repo, &["land", "--wait", "1"]);
    assert_eq!(code, 2, "{v}");
    assert!(v["error"].as_str().unwrap().contains("holds the lease") && v["error"].as_str().unwrap().contains("PC-Z"), "{v}");
    assert!(err.contains("waiting: another land into place 3 holds the lease: PC-Z"), "{err}");
    assert_eq!(r.jobs.load(Ordering::SeqCst), jobs, "nothing pushed");
    assert_eq!(r.world.attr(&lease).as_deref(), Some(theirs.as_str()), "their lease is left alone");

    // the land waits; once server time passes the lease's end, it takes it and lands
    let child = gate_cmd_on(&r, &repo, &["land", "--json", "--port", &r.port])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(1500));
    assert!(src(&r, "ReplicatedStorage.TS.B").is_none(), "landed under someone else's lease");
    r.world.advance(61.0);
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stdout));
    assert_eq!(record_of(&r.world, &id).unwrap().sha, tip);
    assert_eq!(r.world.attr(&lease), None);
}

#[test]
fn a_lease_taken_during_the_settle_wait_aborts_the_land() {
    let repo = project_repo(json!({}));
    let r = rig(repo.clone());
    assert_eq!(gate_json(&r, &repo, &["land", "--init"]).0, 0);
    let id = repo_id(&repo);
    let lease = gate::record::lease_attr(&id);
    commit(&repo, "out/B.luau", "return 'b'\n");
    // another PC's lease arrives over ours a moment late (Team Create replication)
    let w = r.world.clone();
    let l2 = lease.clone();
    let racer = std::thread::spawn(move || {
        for _ in 0..12000 {
            if w.attr(&l2).is_some() {
                let theirs = json!({"holder": "PC-B", "landId": "b", "until": w.now() + 60.0}).to_string();
                w.set_attr(&l2, Some(&theirs));
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    });
    let jobs = r.jobs.load(Ordering::SeqCst);
    let out = gate_cmd_on(&r, &repo, &["land", "--json", "--port", &r.port]).env("GATE_LAND_SETTLE_MS", "1000").output().unwrap();
    racer.join().unwrap();
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(out.status.code(), Some(2), "{v}");
    assert!(v["error"].as_str().unwrap().contains("took the lease at the same moment"), "{v}");
    assert_eq!(r.jobs.load(Ordering::SeqCst), jobs, "nothing pushed");
    assert!(r.world.attr(&lease).unwrap().contains("PC-B"), "their lease stays");
}

#[test]
fn gate_min_gate_refuses_older_gates() {
    let repo = project_repo(json!({}));
    let r = rig(repo.clone());
    assert_eq!(gate_json(&r, &repo, &["land", "--init"]).0, 0);
    let id = repo_id(&repo);
    commit(&repo, "out/B.luau", "return 'b'\n");

    r.world.set_attr("GateMinGate", Some("99.0.0"));
    wait_attr(&r, "GateMinGate", Some("99.0.0"));
    let jobs = r.jobs.load(Ordering::SeqCst);
    let (code, v, _) = gate_json(&r, &repo, &["land"]);
    assert_eq!(code, 1, "{v}");
    assert!(v["error"].as_str().unwrap().contains("update gate"), "{v}");
    // a direct push too (the serve checks it)
    let (code, v, _) = gate_json(&r, &repo, &["push"]);
    assert_eq!(code, 1, "{v}");
    assert!(v["error"].as_str().unwrap().contains("needs gate 99.0.0") && v["error"].as_str().unwrap().contains("update gate"), "{v}");
    assert_eq!(r.jobs.load(Ordering::SeqCst), jobs, "nothing pushed");
    assert_eq!(r.world.attr(&gate::record::lease_attr(&id)), None, "the refused land gave the lease back");

    // a CLI that sends no version (older than GateMinGate) is refused by the serve
    let base = format!("http://127.0.0.1:{}", r.port);
    let pf = gate::server::canonical(&repo.join("default.project.json")).unwrap();
    let (code, v) = post(&base, "/gate/push", json!({"project": pf.to_string_lossy(), "dryRun": true}));
    assert_eq!(code, 409, "{v}");
    assert!(v["error"].as_str().unwrap().contains("update gate"), "{v}");
    // and so is a record write from it (reads stay open)
    let lease = gate::record::lease_attr(&id);
    let take = json!({"op": "landLease", "name": lease, "holder": "old", "landId": "o", "ttl": 60});
    let (code, v) = post(&base, "/gate/record", json!({"place": 3, "ops": [take]}));
    assert_eq!(code, 409, "{v}");
    let (code, v) = post(&base, "/gate/record", json!({"place": 3, "ops": [{"op": "landRead", "names": ["GateMinGate"]}]}));
    assert_eq!(code, 200, "{v}");
    std::thread::sleep(Duration::from_millis(300));

    // an unreadable GateMinGate refuses too
    r.world.set_attr("GateMinGate", Some("soon"));
    wait_attr(&r, "GateMinGate", Some("soon"));
    let (code, v, _) = gate_json(&r, &repo, &["push", "--dry-run"]);
    assert_eq!(code, 1, "{v}");
    assert!(v["error"].as_str().unwrap().contains("not a version"), "{v}");

    // without one, a land warns; --min-gate sets it, and never above this gate
    r.world.set_attr("GateMinGate", None);
    wait_attr(&r, "GateMinGate", None);
    let (code, v, _) = gate_json(&r, &repo, &["land", "--min-gate", "99.0.0"]);
    assert_eq!(code, 1, "{v}");
    assert!(v["error"].as_str().unwrap().contains("lock this gate out"), "{v}");
    let (code, v, _) = gate_json(&r, &repo, &["land", "--dry-run"]);
    assert_eq!(code, 0, "{v}");
    assert!(v["warnings"][0].as_str().unwrap().contains("has no ServerStorage.GateMinGate"), "{v}");
    let mine = env!("CARGO_PKG_VERSION");
    let (code, v, _) = gate_json(&r, &repo, &["land", "--min-gate", mine]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["minGate"], mine);
    assert_eq!(r.world.attr("GateMinGate").as_deref(), Some(mine));
    assert_eq!(src(&r, "ReplicatedStorage.TS.B").as_deref(), Some("return 'b'\n"));
    // and with it set, pushes go in without the warning
    let (code, v, _) = gate_json(&r, &repo, &["land", "--dry-run"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["warnings"], json!([]));
}

#[test]
fn land_without_a_connected_studio_fails_fast() {
    let repo = project_repo(json!({}));
    let mirror_dir = temp_dir();
    let mirror = Mirror::new(&mirror_dir);
    mirror.ensure_repo().unwrap();
    let pf = gate::server::canonical(&repo.join("default.project.json")).unwrap();
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let port = server.server_addr().to_ip().unwrap().port().to_string();
    let gate = Arc::new(Mutex::new(Gate::new(Some(mirror), vec![Served { project: pf, places: vec![3] }], vec![], Duration::from_millis(100), false)));
    let stop = Arc::new(AtomicBool::new(false));
    let s2 = stop.clone();
    let h = std::thread::spawn(move || serve(server, gate, s2));
    let started = std::time::Instant::now();
    let out = gate_cmd(&repo, &["land", "--init", "--json", "--port", &port]).output().unwrap();
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(out.status.code(), Some(1), "{v}");
    assert!(v["error"].as_str().unwrap().contains("isn't connected") && v["error"].as_str().unwrap().contains("Open the place in Studio"), "{v}");
    assert!(started.elapsed() < Duration::from_secs(30), "{:?}", started.elapsed());
    stop.store(true, Ordering::SeqCst);
    h.join().unwrap();
    let _ = std::fs::remove_dir_all(&mirror_dir);
    let _ = std::fs::remove_dir_all(&repo);
}

#[test]
fn land_json_keeps_the_builds_output_off_stdout() {
    // A build that talks on stdout and stderr, as bun and rbxtsc do: with --json, stdout is only
    // the JSON object and the build's output is on stderr.
    let build = if cfg!(windows) { "echo BUILD-SAYS-HI& echo BUILD-ERR 1>&2& cmd /C echo NESTED-SAYS-HI" } else { "echo BUILD-SAYS-HI; echo BUILD-ERR 1>&2; sh -c 'echo NESTED-SAYS-HI'" };
    let repo = project_repo(json!({"gate": {"land": {"build": build}}}));
    let r = rig(repo.clone());
    let (code, v, err) = gate_json(&r, &repo, &["land", "--init"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["build"], build);
    for mark in ["BUILD-SAYS-HI", "BUILD-ERR", "NESTED-SAYS-HI"] {
        assert!(err.contains(mark), "{mark} should be on stderr: {err}");
    }
    // a failed build: the same
    let (code, v, err) = gate_json(&r, &repo, &["land", "--again", "--build", if cfg!(windows) { "echo FAIL-SAYS-HI& exit 3" } else { "echo FAIL-SAYS-HI; exit 3" }]);
    assert_eq!(code, 1, "{v}");
    assert!(err.contains("FAIL-SAYS-HI"), "{err}");
}

#[test]
fn land_json_keeps_a_bun_builds_output_off_stdout() {
    // The trial's path: package.json's build script run by bun (install first). Skipped where
    // bun isn't installed.
    let has_bun = std::process::Command::new(if cfg!(windows) { "cmd" } else { "sh" })
        .args(if cfg!(windows) { ["/C", "bun --version"] } else { ["-c", "bun --version"] })
        .output()
        .is_ok_and(|o| o.status.success());
    if !has_bun {
        eprintln!("bun isn't installed: skipped");
        return;
    }
    let repo = project_repo(json!({}));
    std::fs::write(repo.join("package.json"), r#"{"name":"t","private":true,"scripts":{"build":"echo BUN-SAYS-HI && node -e \"console.log('NODE-SAYS-HI'); console.error('NODE-ERR')\""}}"#).unwrap();
    std::fs::write(repo.join("bun.lock"), "{\n  \"lockfileVersion\": 1,\n  \"workspaces\": {\n    \"\": {\n      \"name\": \"t\",\n    },\n  },\n  \"packages\": {},\n}\n").unwrap();
    g(&repo, &["add", "-A"]);
    g(&repo, &["commit", "-q", "-m", "bun build"]);
    let r = rig(repo.clone());
    let (code, v, err) = gate_json(&r, &repo, &["land", "--init"]);
    assert_eq!(code, 0, "{v} {err}");
    assert_eq!(v["buildFrom"], "package.json");
    for mark in ["BUN-SAYS-HI", "NODE-SAYS-HI", "NODE-ERR"] {
        assert!(err.contains(mark), "{mark} should be on stderr: {err}");
    }
}

/// The `GateLand` stamp on the script at `path` (Layer 3).
fn land_of(r: &Rig, path: &str) -> Option<String> {
    r.world.place.lock().unwrap().get(path).and_then(|(_, _, l)| l.clone())
}

/// Puts a script into the shared place as another land would have written it: text, `GateHash`
/// and `GateLand`, then lets every serve hear it.
fn landed_script(world: &World, path: &str, text: &str, land: &str) {
    world.place.lock().unwrap().insert(path.into(), (text.into(), Some(gate::deliver::hash(text)), Some(land.into())));
    world.version.fetch_add(1, Ordering::SeqCst);
}

/// Waits until a dry-run push from `r`'s repo plans an op on `path`: its serve has heard the
/// script (Team Create brought it).
fn wait_planned(r: &Rig, path: &str) {
    let base = format!("http://127.0.0.1:{}", r.port);
    let pf = gate::server::canonical(&r.repo.join("default.project.json")).unwrap();
    for _ in 0..200 {
        let (_, v) = post(&base, "/gate/push", json!({"project": pf.to_string_lossy(), "dryRun": true, "place": 3}));
        if v["plan"].as_array().into_iter().flatten().any(|o| o["path"].as_str() == Some(path)) {
            return;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    panic!("the serve never planned an op on {path}");
}

#[test]
fn a_same_repo_descendant_lands_over_earlier_lands_and_stamps_what_it_writes() {
    let world = World::new();
    let repo_a = project_repo(json!({}));
    let id = repo_id(&repo_a);
    let a = rig_on(repo_a.clone(), world.clone(), "PC-A", 7);
    let first = g(&repo_a, &["rev-parse", "main"]);
    let (code, v, _) = gate_json(&a, &repo_a, &["land", "--init"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(land_of(&a, "ReplicatedStorage.TS.A"), Some(format!("{id}:{first}")), "a land stamps what it writes");

    // PC B, a clone, builds on that land and changes A: its land replaces A and restamps it
    let repo_b = clone_of(&repo_a);
    let b = rig_on(repo_b.clone(), world.clone(), "PC-B", 8);
    let b_tip = commit(&repo_b, "out/A.luau", "return 'a from b'\n");
    let (code, v, _) = gate_json(&b, &repo_b, &["land"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(src(&b, "ReplicatedStorage.TS.A").as_deref(), Some("return 'a from b'\n"));
    assert_eq!(land_of(&b, "ReplicatedStorage.TS.A"), Some(format!("{id}:{b_tip}")));

    // a plain push never stamps (and leaves the land's stamp as it was)
    commit(&repo_b, "out/A.luau", "return 'pushed'\n");
    let (code, v, _) = gate_json(&b, &repo_b, &["push"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(src(&b, "ReplicatedStorage.TS.A").as_deref(), Some("return 'pushed'\n"));
    assert_eq!(land_of(&b, "ReplicatedStorage.TS.A"), Some(format!("{id}:{b_tip}")));
    drop(a);
}

#[test]
fn a_land_that_lost_the_lease_race_refuses_per_script_and_writes_nothing() {
    let world = World::new();
    let repo_a = project_repo(json!({}));
    let id = repo_id(&repo_a);
    let a = rig_on(repo_a.clone(), world.clone(), "PC-A", 7);
    let first = g(&repo_a, &["rev-parse", "main"]);
    assert_eq!(gate_json(&a, &repo_a, &["land", "--init"]).0, 0);
    // PC B clones what was landed
    let repo_b = clone_of(&repo_a);
    let b = rig_on(repo_b.clone(), world.clone(), "PC-B", 8);

    // PC A's land of a1 (on branch race in its repo) pushed its scripts, but its record write
    // lost the race: the place holds a1's scripts stamped a1, the record still names `first`
    g(&repo_a, &["checkout", "-q", "-b", "race"]);
    commit(&repo_a, "out/A.luau", "return 'a1'\n");
    let a1 = commit(&repo_a, "out/X.luau", "return 'x'\n");
    g(&repo_a, &["checkout", "-q", "main"]);
    let stamp = format!("{id}:{a1}");
    landed_script(&world, "ReplicatedStorage.TS.A", "return 'a1'\n", &stamp);
    landed_script(&world, "ReplicatedStorage.TS.X", "return 'x'\n", &stamp);
    wait_planned(&b, "ReplicatedStorage.TS.X");
    assert_eq!(record_of(&world, &id).unwrap().sha, first);

    // PC B lands its own change on `first`: the guard passes (the record names `first`), but
    // A and X are a1's, which B's main lacks. B's clone hadn't a1: the land fetches it from
    // origin before deciding, so the words say "doesn't contain", not "doesn't have"
    commit(&repo_b, "out/A.luau", "return 'b'\n");
    commit(&repo_b, "out/B.luau", "return 'b'\n");
    let jobs = b.jobs.load(Ordering::SeqCst);
    let (code, v, _) = gate_json(&b, &repo_b, &["land"]);
    assert_eq!(code, 2, "{v}");
    assert_eq!(v["ancestry"], "fastForward");
    assert_eq!(v["wholeRefused"], true, "{v}");
    let e = v["error"].as_str().unwrap();
    assert!(e.contains("nothing written") && e.contains("--partial"), "{e}");
    let refused: Vec<&str> = v["refused"].as_array().unwrap().iter().map(|r| r["path"].as_str().unwrap()).collect();
    assert_eq!(refused, ["ReplicatedStorage.TS.A", "ReplicatedStorage.TS.X"], "{v}");
    let why = v["refused"][0]["reason"].as_str().unwrap();
    assert!(why.contains(&a1[..7]) && why.contains("doesn't contain") && why.contains("revert"), "{why}");
    assert!(v["refused"][1]["reason"].as_str().unwrap().starts_with("removed from the project, but was landed"), "{v}");
    assert_eq!(b.jobs.load(Ordering::SeqCst), jobs, "nothing queued");
    assert_eq!(src(&b, "ReplicatedStorage.TS.A").as_deref(), Some("return 'a1'\n"), "a1 not reverted");
    assert_eq!(src(&b, "ReplicatedStorage.TS.X").as_deref(), Some("return 'x'\n"), "a1 not deleted");
    assert!(src(&b, "ReplicatedStorage.TS.B").is_none(), "nothing of B's written");
    assert_eq!(record_of(&world, &id).unwrap().sha, first, "the record didn't move");
    assert_eq!(world.attr(&gate::record::lease_attr(&id)), None, "the lease is given back");

    // a dry run predicts it; text mode names each script and why on the terminal
    let (code, v, _) = gate_json(&b, &repo_b, &["land", "--dry-run"]);
    assert_eq!((code, &v["wholeRefused"]), (2, &json!(true)), "{v}");
    assert!(v["error"].as_str().unwrap().contains("dry run: a land would refuse whole"), "{v}");
    let out = gate_cmd_on(&b, &repo_b, &["land", "--port", &b.port]).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(text.contains("ReplicatedStorage.TS.A") && text.contains("doesn't contain") && text.contains("nothing written"), "{text}");
    assert!(src(&b, "ReplicatedStorage.TS.B").is_none());

    // --partial lands the rest; a1's scripts stay, and the record still doesn't move
    let (code, v, _) = gate_json(&b, &repo_b, &["land", "--partial"]);
    assert_eq!(code, 2, "{v}");
    assert_eq!(src(&b, "ReplicatedStorage.TS.B").as_deref(), Some("return 'b'\n"));
    assert_eq!(src(&b, "ReplicatedStorage.TS.A").as_deref(), Some("return 'a1'\n"));
    assert_eq!(record_of(&world, &id).unwrap().sha, first);

    // merging a1 into B's main makes it B's history: the land goes in
    g(&repo_b, &["fetch", "-q", "origin", "race:refs/remotes/origin/race"]);
    let merge = std::process::Command::new("git").current_dir(&repo_b).args(["merge", "-q", "--no-edit", "origin/race"]).output().unwrap();
    if !merge.status.success() {
        std::fs::write(repo_b.join("out/A.luau"), "return 'a1 and b'\n").unwrap();
        g(&repo_b, &["add", "-A"]);
        g(&repo_b, &["commit", "-q", "--no-edit"]);
    }
    let (code, v, _) = gate_json(&b, &repo_b, &["land"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(src(&b, "ReplicatedStorage.TS.A").as_deref(), Some("return 'a1 and b'\n"));
    assert_eq!(src(&b, "ReplicatedStorage.TS.X").as_deref(), Some("return 'x'\n"));
    drop(a);
}

#[test]
fn a_land_from_an_unrelated_repo_refuses_with_words() {
    let world = World::new();
    let repo_x = project_repo(json!({}));
    let repo_y = project_repo(json!({"name": "unrelated"}));
    let (x_id, y_id) = (repo_id(&repo_x), repo_id(&repo_y));
    assert_ne!(x_id, y_id, "unrelated histories name different records");
    let x = rig_on(repo_x.clone(), world.clone(), "PC-X", 7);
    assert_eq!(gate_json(&x, &repo_x, &["land", "--init"]).0, 0);
    let x_sha = g(&repo_x, &["rev-parse", "main"]);
    assert_eq!(land_of(&x, "ReplicatedStorage.TS.A"), Some(format!("{x_id}:{x_sha}")));

    // repo Y maps the same script and lands into the same place: without Layer 3 its --init
    // land would overwrite X's landed A (stamped and untouched in Studio)
    let y = rig_on(repo_y.clone(), world.clone(), "PC-Y", 8);
    commit(&repo_y, "out/A.luau", "return 'y'\n");
    // refused by name before anything is pushed (the place is landed from X, not Y), --init too
    for args in [&["land"][..], &["land", "--init"]] {
        let (code, v, _) = gate_json(&y, &repo_y, args);
        assert_eq!(code, 2, "{v}");
        let why = v["error"].as_str().unwrap();
        assert!(why.contains("landed from another repo") && why.contains(&x_id) && why.contains(&y_id) && !why.contains("--init"), "{why}");
        assert!(v["job"].is_null() && v["applied"].is_null(), "nothing pushed: {v}");
    }
    assert_eq!(src(&x, "ReplicatedStorage.TS.A").as_deref(), Some("return 'a'\n"), "X's land stays");
    assert_eq!(land_of(&x, "ReplicatedStorage.TS.A"), Some(format!("{x_id}:{x_sha}")));
    assert!(record_of(&world, &y_id).is_none(), "Y recorded nothing");
}

#[test]
fn a_landed_commit_the_clone_lacks_is_fetched_before_the_guard_decides() {
    let world = World::new();
    let repo_a = project_repo(json!({}));
    let a = rig_on(repo_a.clone(), world.clone(), "PC-A", 7);
    assert_eq!(gate_json(&a, &repo_a, &["land", "--init"]).0, 0);
    // PC C clones A now; PC B lands a commit later, which reaches A's repo (C's origin) only
    let repo_c = clone_of(&repo_a);
    let repo_b = clone_of(&repo_a);
    let b = rig_on(repo_b.clone(), world.clone(), "PC-B", 8);
    let b_tip = commit(&repo_b, "out/B.luau", "return 'b'\n");
    assert_eq!(gate_json(&b, &repo_b, &["land"]).0, 0);
    g(&repo_a, &["fetch", "-q", &repo_b.to_string_lossy(), "main:refs/heads/b-main"]);
    let c = rig_on(repo_c.clone(), world.clone(), "PC-C", 9);
    commit(&repo_c, "out/C.luau", "return 'c'\n");
    let (code, v, _) = gate_json(&c, &repo_c, &["land"]);
    assert_eq!(code, 2, "{v}");
    assert_eq!(v["fetched"], true, "{v}");
    let e = v["error"].as_str().unwrap();
    assert!(e.contains("main moved since the last land") && e.contains(&b_tip[..7]), "found by the fetch, then refused as not contained: {e}");
    assert!(g(&repo_c, &["branch", "-r"]).contains("origin/b-main"), "the fetch filled remote-tracking refs only");
    assert_eq!(src(&c, "ReplicatedStorage.TS.B").as_deref(), Some("return 'b'\n"));
    drop((a, b));
}

/// A repo whose project also delivers the folder `ReplicatedStorage.Old` outside any `$path`.
fn repo_with_old() -> PathBuf {
    project_repo(json!({"tree": {"$className": "DataModel", "ReplicatedStorage": {"$className": "ReplicatedStorage",
        "TS": {"$path": "out"}, "Old": {"$className": "Folder"}}}}))
}

/// Drops `Old` from the project file and commits it.
fn drop_old(repo: &Path) {
    let p = json!({"name": "t", "servePlaceIds": [3],
        "tree": {"$className": "DataModel", "ReplicatedStorage": {"$className": "ReplicatedStorage", "TS": {"$path": "out"}}}});
    commit(repo, "default.project.json", &p.to_string());
}

fn dropped_ops(r: &Rig) -> usize {
    r.world.ops.lock().unwrap().iter().filter(|o| o["op"] == "dropGroup").count()
}

fn kept_paths(v: &Value) -> Vec<String> {
    v["kept"].as_array().into_iter().flatten().filter_map(|k| k["path"].as_str().map(String::from)).collect()
}

#[test]
fn land_drops_a_dropped_root_gate_made_outside_a_path() {
    let repo = repo_with_old();
    let world = World::new();
    world.set_attr("GateMinGate", Some(gate::MADE_MIN_GATE));
    let r = rig_on(repo.clone(), world, "PC-A", 7);
    let (code, v, _) = gate_json(&r, &repo, &["land", "--init"]);
    assert_eq!(code, 0, "{v}");
    let old = r.world.folders.lock().unwrap().get("ReplicatedStorage.Old").cloned().expect("Old made");
    assert!(old.made, "{old:?}");
    assert!(old.land.as_deref().is_some_and(|l| l.starts_with(&repo_id(&repo))), "{old:?}");
    assert!(r.world.made.lock().unwrap().contains("ReplicatedStorage.TS.A"), "scripts carry GateMade");

    drop_old(&repo);
    let (code, v, _) = gate_json(&r, &repo, &["land"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(dropped_ops(&r), 1, "{v}");
    assert!(!r.world.folders.lock().unwrap().contains_key("ReplicatedStorage.Old"), "{v}");
    assert!(kept_paths(&v).is_empty() && v["failed"] == json!([]), "{v}");
    assert_eq!(v["pendingRoots"], json!([["ReplicatedStorage", "Old"]]), "{v}");
    assert!(!v["warnings"].to_string().contains("GateMade"), "{v}");
    assert_eq!(src(&r, "ReplicatedStorage.TS.A").as_deref(), Some("return 'a'\n"));

    // the next land finds nothing left there
    commit(&repo, "out/B.luau", "return 'b'\n");
    let (code, v, _) = gate_json(&r, &repo, &["land"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["pendingRoots"], json!([]), "{v}");
    assert_eq!(dropped_ops(&r), 1);

    // and GateMinGate never goes back below the mark
    let (code, v, _) = gate_json(&r, &repo, &["land", "--min-gate", "0.6.0"]);
    assert_eq!(code, 1, "{v}");
    assert!(v["error"].as_str().unwrap().contains("would let gates older than"), "{v}");
    assert_eq!(r.world.attr("GateMinGate").as_deref(), Some(gate::MADE_MIN_GATE));
}

/// Design R3: zones in a record another project file wrote are never carried into this
/// project's record, so its next land can't take that project's live tree for its own.
#[test]
fn another_projects_zones_are_never_carried_into_the_record() {
    let repo = repo_with_old();
    let world = World::new();
    world.set_attr("GateMinGate", Some(gate::MADE_MIN_GATE));
    let r = rig_on(repo.clone(), world, "PC-A", 7);
    assert_eq!(gate_json(&r, &repo, &["land", "--init"]).0, 0);
    assert!(r.world.folders.lock().unwrap().get("ReplicatedStorage.Old").is_some_and(|f| f.made));

    // the place's record now names another project file of the repo (its `Old` is live)
    let name = gate::record::landed_attr(&repo_id(&repo));
    let mut rec: Value = serde_json::from_str(&r.world.attr(&name).unwrap()).unwrap();
    rec["project"] = json!("other.project.json");
    r.world.set_attr(&name, Some(&rec.to_string()));

    // this project doesn't have Old: reported, never dropped, and not written into the record
    drop_old(&repo);
    let (code, v, _) = gate_json(&r, &repo, &["land"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(dropped_ops(&r), 0, "{v}");
    assert_eq!(kept_paths(&v), vec!["ReplicatedStorage.Old".to_string()], "{v}");
    assert_eq!(v["record"]["project"], "default.project.json", "{v}");
    assert_eq!(v["record"]["roots"], json!([["ReplicatedStorage", "TS"]]), "{v}");
    assert!(v["record"]["rootMounts"].as_array().is_some_and(|m| !m.contains(&json!(["ReplicatedStorage", "Old"]))), "{v}");

    // the next land of this project (record names it now) still leaves Old alone
    commit(&repo, "out/B.luau", "return 'b'
");
    let (code, v, _) = gate_json(&r, &repo, &["land"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(dropped_ops(&r), 0, "{v}");
    assert!(r.world.folders.lock().unwrap().contains_key("ReplicatedStorage.Old"), "{v}");
}

#[test]
fn below_made_min_gate_nothing_is_marked_and_dropped_roots_stay_kept() {
    let repo = repo_with_old();
    let world = World::new();
    world.set_attr("GateMinGate", Some("0.6.0"));
    let r = rig_on(repo.clone(), world, "PC-A", 7);
    assert_eq!(gate_json(&r, &repo, &["land", "--init"]).0, 0);
    let old = r.world.folders.lock().unwrap().get("ReplicatedStorage.Old").cloned().expect("Old made");
    assert!(!old.made && old.land.is_none(), "{old:?}");
    assert!(r.world.made.lock().unwrap().is_empty(), "no GateMade below the floor");

    drop_old(&repo);
    let (code, v, _) = gate_json(&r, &repo, &["land"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(dropped_ops(&r), 0, "{v}");
    assert_eq!(kept_paths(&v), vec!["ReplicatedStorage.Old".to_string()], "{v}");
    assert!(r.world.folders.lock().unwrap().contains_key("ReplicatedStorage.Old"));
    assert_eq!(v["pendingRoots"], json!([["ReplicatedStorage", "Old"]]), "{v}");
    assert!(v["warnings"].to_string().contains("marks what it creates (GateMade)"), "{v}");
}

#[test]
fn a_group_the_plugin_keeps_is_kept_not_failed() {
    let repo = repo_with_old();
    let world = World::new();
    world.set_attr("GateMinGate", Some(gate::MADE_MIN_GATE));
    let r = rig_on(repo.clone(), world, "PC-A", 7);
    assert_eq!(gate_json(&r, &repo, &["land", "--init"]).0, 0);

    r.world.keep_drops.store(true, Ordering::SeqCst);
    drop_old(&repo);
    let (code, v, _) = gate_json(&r, &repo, &["land"]);
    assert_eq!(code, 0, "a kept group fails nothing: {v}");
    assert_eq!(dropped_ops(&r), 1, "{v}");
    assert_eq!(v["failed"], json!([]), "{v}");
    let kept = v["kept"].as_array().unwrap();
    assert_eq!(kept.len(), 1, "{v}");
    assert!(kept[0]["reason"].as_str().unwrap().contains("nothing in ReplicatedStorage.Old was deleted"), "{v}");
    assert!(r.world.folders.lock().unwrap().contains_key("ReplicatedStorage.Old"));
    // still a root, so a later land tries again
    assert_eq!(v["pendingRoots"], json!([["ReplicatedStorage", "Old"]]), "{v}");
}

#[test]
fn a_plugin_without_made_mark_gets_no_drop_and_is_refused_at_made_min_gate() {
    let repo = repo_with_old();
    let world = World::new();
    world.set_attr("GateMinGate", Some("0.6.0"));
    world.features.lock().unwrap().clear();
    let r = rig_on(repo.clone(), world, "PC-A", 7);
    assert_eq!(gate_json(&r, &repo, &["land", "--init"]).0, 0);
    assert!(r.world.ops.lock().unwrap().iter().all(|o| o.get("made").is_none()), "nothing marked");

    r.world.set_attr("GateMinGate", Some(gate::MADE_MIN_GATE));
    wait_attr(&r, "GateMinGate", Some(gate::MADE_MIN_GATE));
    let jobs = r.jobs.load(Ordering::SeqCst);
    drop_old(&repo);
    let (code, v, _) = gate_json(&r, &repo, &["land"]);
    assert_eq!(code, 1, "{v}");
    assert!(v["error"].as_str().unwrap().contains("gate plugin install"), "{v}");
    assert_eq!(r.jobs.load(Ordering::SeqCst), jobs, "nothing pushed");
    assert_eq!(r.world.attr(&gate::record::lease_attr(&repo_id(&repo))), None, "the refused land gave the lease back");
    assert_eq!(dropped_ops(&r), 0);
    assert!(r.world.folders.lock().unwrap().contains_key("ReplicatedStorage.Old"));
}

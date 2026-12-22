//! `gate land` end to end: real git repos in temp folders, an in-process `gate serve` on
//! 127.0.0.1 (never another address: no firewall prompt), the `gate` binary, and a thread that
//! plays the Studio plugin. No Studio is ever started.

use gate::land::Repo;
use gate::mirror::Mirror;
use gate::server::{serve, Gate, Served};
use serde_json::{json, Value};
use std::collections::BTreeMap;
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

/// How much longer than on a quiet PC this test file may wait (`GATE_TIME_SCALE`, default 10
/// here): upper bounds only, so a busy PC makes the tests slower, never failing. Every gate CLI
/// run and the in-process serves get it too (`gate::time_scale`).
fn scale() -> f64 {
    std::env::var("GATE_TIME_SCALE").ok().and_then(|v| v.parse::<f64>().ok()).filter(|v| v.is_finite()).unwrap_or(10.0).clamp(1.0, 1000.0)
}

fn patience(d: Duration) -> Duration {
    d.mul_f64(scale())
}

/// Starts `cmd` with its stderr read on a thread; the returned text grows as the child writes.
fn spawn_watched(mut cmd: std::process::Command) -> (std::process::Child, Arc<Mutex<String>>, std::thread::JoinHandle<()>) {
    use std::io::Read;
    let mut child = cmd.stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().unwrap();
    let err = Arc::new(Mutex::new(String::new()));
    let mut pipe = child.stderr.take().unwrap();
    let e2 = err.clone();
    let reader = std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        while let Ok(n) = pipe.read(&mut buf) {
            if n == 0 {
                break;
            }
            e2.lock().unwrap().push_str(&String::from_utf8_lossy(&buf[..n]));
        }
    });
    (child, err, reader)
}

/// Waits until `text` holds `what` (a child got that far), at most `patience(60 s)`.
fn wait_text(text: &Mutex<String>, what: &str) {
    let t = std::time::Instant::now();
    while !text.lock().unwrap().contains(what) {
        assert!(t.elapsed() < patience(Duration::from_secs(60)), "never saw {what:?} in {:?}", text.lock().unwrap());
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// path -> (source, stamp, GateLand)
type Place = BTreeMap<String, (String, Option<String>, Option<String>)>;

/// A `ProceduralModel` in the shared place: the module its `Generator` points at (a script
/// path), how many copies of its generated parts its `GeneratedFolder`s hold (2: two Team
/// Create Studios both regenerated it), and whether re-pointing its `Generator` fails to fix it.
#[derive(Clone, Default)]
struct Model {
    generator: Option<String>,
    copies: u32,
    stubborn: bool,
}

/// One shared place as Team Create shows it to every PC: its scripts, its `ServerStorage`
/// attributes, a server clock the test moves, and a version that changes with any of them.
/// Also its ProceduralModels (by full name) and how many regen jobs a plugin ran.
#[derive(Default)]
struct World {
    place: Mutex<Place>,
    attrs: Mutex<BTreeMap<String, String>>,
    clock: Mutex<f64>,
    version: AtomicU32,
    models: Mutex<BTreeMap<String, Model>>,
    regens: AtomicU32,
    /// Services by name: their `GateProps` stamp and live values (tagged JSON; a missing key
    /// stands for the place template's value). Only a plugin with `serviceProps` reports them.
    services: Mutex<BTreeMap<String, Service>>,
}

/// A service's `GateProps` stamp and its live values.
type Service = (Option<String>, BTreeMap<String, Value>);

impl World {
    fn new() -> Arc<World> {
        let w = World::default();
        *w.clock.lock().unwrap() = 1_764_806_400.0;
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

/// Scripts as the plugin reports them; ids stay fixed per path. Also the ids of scripts gone.
fn scripts_of(place: &Place, ids: &mut BTreeMap<String, u64>, next: &mut u64) -> (Value, Vec<u64>) {
    let gone: Vec<String> = ids.keys().filter(|p| !place.contains_key(*p)).cloned().collect();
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
            json!({"id": id, "chain": chain, "source": src, "stamp": stamp, "land": land})
        })
        .collect();
    (Value::Array(list), removed)
}

/// The `services` list of a scripts post: every service carrying a stamp, with the keys whose
/// live value isn't the stamped one.
fn services_of(world: &World) -> Value {
    let services = world.services.lock().unwrap();
    let list: Vec<Value> = services
        .iter()
        // (Workspace.Terrain is kept here too, but it isn't a service)
        .filter(|(name, _)| !name.contains('.'))
        .filter_map(|(name, (stamp, live))| {
            let raw = stamp.as_ref()?;
            let base: BTreeMap<String, Value> = serde_json::from_str(raw).unwrap();
            let edited: Vec<&String> = base.iter().filter(|(k, v)| live.get(*k) != Some(*v)).map(|(k, _)| k).collect();
            Some(json!({"name": name, "class": name, "props": {"stamp": raw, "edited": edited}}))
        })
        .collect();
    Value::Array(list)
}

/// The instances right under a service kept in `world.services` (`Workspace.Terrain`,
/// `Lighting.Atmosphere`) as the plugin's sweep reports them once they carry a stamp: a folder
/// (their service is a scan root) with no `GateFolder` mark, its props `{stamp, edited}` like a
/// service's. Named after their class, as Studio names them. Ids from 9000 up, clear of scripts'.
fn child_folders(world: &World) -> Value {
    let services = world.services.lock().unwrap();
    let list: Vec<Value> = services
        .iter()
        .enumerate()
        .filter_map(|(i, (name, (stamp, live)))| {
            let (svc, child) = name.split_once('.')?;
            let raw = stamp.as_ref()?;
            let base: BTreeMap<String, Value> = serde_json::from_str(raw).unwrap();
            let edited: Vec<&String> = base.iter().filter(|(k, v)| live.get(*k) != Some(*v)).map(|(k, _)| k).collect();
            let (sid, id) = (9000 + 2 * i as u64, 9001 + 2 * i as u64);
            let chain = json!([{"id": sid, "name": svc, "class": svc}, {"id": id, "name": child, "class": child}]);
            Some(json!({"id": id, "chain": chain, "gate": false, "props": {"stamp": raw, "edited": edited}}))
        })
        .collect();
    Value::Array(list)
}

/// A props op on a service, as the plugin runs it: every expect checked, then every key written
/// and the stamp set.
fn service_props(world: &World, name: &str, op: &Value) -> Value {
    let mut services = world.services.lock().unwrap();
    let (stamp, live) = services.entry(name.to_string()).or_default();
    // `new` keys Studio holds another value of are all named, as the plugin does
    let mut already = vec![];
    for s in op["set"].as_array().unwrap() {
        let (key, value, expect) = (s["key"].as_str().unwrap(), &s["value"], &s["expect"]);
        let cur = live.get(key);
        let ok = match expect["t"].as_str() {
            Some("any") => true,
            Some("new") => {
                if !(cur.is_none() || cur == Some(value) || op["adopt"] == true) {
                    already.push(key.to_string());
                }
                true
            }
            _ => cur == Some(expect),
        };
        if !ok {
            return json!({"ok": false, "reason": format!("{key} changed in Studio since gate looked")});
        }
    }
    match already.len() {
        0 => {}
        1 => return json!({"ok": false, "reason": format!("{} is already set in Studio and gate didn't set it (gate push --adopt sets it)", already[0])}),
        _ => return json!({"ok": false, "reason": format!("{} are already set in Studio and gate didn't set them (gate push --adopt sets them)", already.join(", "))}),
    }
    for s in op["set"].as_array().unwrap() {
        live.insert(s["key"].as_str().unwrap().to_string(), s["value"].clone());
    }
    for u in op["unset"].as_array().unwrap() {
        live.remove(u["key"].as_str().unwrap());
    }
    *stamp = Some(op["stamp"].as_str().unwrap().to_string()).filter(|s| s != "{}");
    json!({"ok": true})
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
            if !(is_record_attr(name) && is_record_attr(lease_name) && op["value"].is_object()) {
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

/// The plugin's `Regen.run`: every doubled model with a `Generator` is re-pointed, which
/// regenerates it once (unless `stubborn`); one without is left (`skipped`).
fn regen_job(world: &World) -> Value {
    let mut models = world.models.lock().unwrap();
    let (mut doubled, mut repaired, mut still, mut skipped) = (0, vec![], vec![], vec![]);
    for (path, m) in models.iter_mut().filter(|(_, m)| m.copies > 1) {
        doubled += 1;
        if m.generator.is_none() {
            skipped.push(format!("{path} (no Generator)"));
        } else if m.stubborn {
            still.push(path.clone());
        } else {
            m.copies = 1;
            repaired.push(path.clone());
        }
    }
    world.regens.fetch_add(1, Ordering::SeqCst);
    json!({"doubled": doubled, "repaired": repaired, "stillDoubled": still, "skipped": skipped, "empty": []})
}

/// Plays the plugin: applies queued jobs like the Luau plugin does (expect checks and record
/// jobs included), reports the scripts and record attributes whenever the shared place changed
/// (Team Create bringing another PC's land), then the results.
fn plugin(base: String, session: String, world: Arc<World>, jobs: Arc<AtomicU32>, stop: Arc<AtomicBool>) {
    let mut ids = BTreeMap::new();
    let mut next = 100;
    let mut seen = world.version.load(Ordering::SeqCst);
    let sync = |ids: &mut BTreeMap<String, u64>, next: &mut u64| {
        let (scripts, removed) = scripts_of(&world.place.lock().unwrap(), ids, next);
        let (code, v) = post(&base, "/gate/scripts", json!({"session": session, "scripts": scripts, "removed": removed, "gateAttrs": attrs_json(&world), "services": services_of(&world), "folders": child_folders(&world)}));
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
        if out["regen"].is_object() {
            let results = vec![regen_job(&world)];
            let (code, v) = post(&base, "/gate/applied", json!({"session": session, "job": job, "results": results, "gateAttrs": attrs_json(&world)}));
            assert_eq!(code, 200, "{v}");
            continue;
        }
        if out["record"] == true {
            let results = record_job(&world, out["ops"].as_array().unwrap());
            let (code, v) = post(&base, "/gate/applied", json!({"session": session, "job": job, "results": results, "gateAttrs": attrs_json(&world)}));
            assert_eq!(code, 200, "{v}");
            continue;
        }
        let mut results = vec![];
        {
            let mut place = world.place.lock().unwrap();
            for op in out["ops"].as_array().unwrap() {
                let path = op["path"].as_array().unwrap().iter().map(|p| p.as_str().unwrap()).collect::<Vec<_>>().join(".");
                let res = match op["op"].as_str().unwrap() {
                    // like the plugin: a dir that is already there (a template's Lighting.Sky,
                    // kept in `services`) says so
                    "dir" if world.services.lock().unwrap().contains_key(&path) => json!({"ok": true, "existed": true}),
                    "dir" | "rmdir" => json!({"ok": true}),
                    "put" => {
                        let cur = place.get(&path).map(|(src, _, _)| src.clone());
                        // GateLand: set by a land's op, else what the script already carried
                        let land = op["land"].as_str().map(String::from).or_else(|| place.get(&path).and_then(|(_, _, l)| l.clone()));
                        if cur != op["expect"].as_str().map(String::from) {
                            json!({"ok": false, "reason": "changed in Studio since gate looked"})
                        } else {
                            // Team Create: two Studios regenerate what this module generates
                            for m in world.models.lock().unwrap().values_mut().filter(|m| m.generator.as_deref() == Some(path.as_str())) {
                                m.copies = 2;
                            }
                            place.insert(path, (op["source"].as_str().unwrap().into(), op["stamp"].as_str().map(String::from), land));
                            json!({"ok": true})
                        }
                    }
                    "del" => {
                        place.remove(&path);
                        json!({"ok": true})
                    }
                    "props" if !path.contains('.') || world.services.lock().unwrap().contains_key(&path) => service_props(&world, &path, op),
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
    // config written, not set through three more git runs (each can cost 0.5 s on a busy PC)
    set_test_config(&repo, "false");
    g(&repo, &["add", "-A"]);
    g(&repo, &["commit", "-q", "-m", "project"]);
    repo
}

/// Appends the test identity and `core.autocrlf` to a fresh repo's `.git/config`.
fn set_test_config(repo: &Path, autocrlf: &str) {
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new().append(true).open(repo.join(".git/config")).unwrap();
    write!(f, "[user]\n\tname = test\n\temail = test@localhost\n[core]\n\tautocrlf = {autocrlf}\n").unwrap();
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
    rig_with(repo, world, machine, user, &["regen"])
}

/// `rig_on` with the plugin's `features` (an older plugin lacks `regen`).
fn rig_with(repo: PathBuf, world: Arc<World>, machine: &str, user: u64, features: &[&str]) -> Rig {
    rig_full(repo, world, machine, user, features, false, vec![3])
}

/// A rig whose serve also mirrors the place (`--mirror`): its commits run under the Gate lock
/// while lands wait. Most tests leave it off; each mirror commit is several git runs.
fn rig_mirrored(repo: PathBuf) -> Rig {
    rig_full(repo, World::new(), "PC-A", 7, &["regen"], true, vec![3])
}

fn rig_full(repo: PathBuf, world: Arc<World>, machine: &str, user: u64, features: &[&str], mirrored: bool, places: Vec<u64>) -> Rig {
    gate::set_time_scale(scale());
    let mirror_dir = temp_dir();
    let mirror = mirrored.then(|| {
        let mirror = Mirror::new(&mirror_dir);
        mirror.ensure_repo().unwrap();
        set_test_config(&mirror_dir, "false");
        mirror
    });
    let pf = gate::server::canonical(&repo.join("default.project.json")).unwrap();
    let served = vec![Served { project: pf, places }];
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let addr = server.server_addr().to_ip().unwrap();
    let gate = Arc::new(Mutex::new(Gate::new(mirror, served, vec![], Duration::from_millis(100), false)));
    let stop = Arc::new(AtomicBool::new(false));
    let s2 = stop.clone();
    let handles = vec![std::thread::spawn(move || serve(server, gate, s2))];
    let jobs = Arc::new(AtomicU32::new(0));
    let mut rig = Rig { port: addr.port().to_string(), stop, handles, world: world.clone(), jobs, mirror_dir, repo, machine: machine.into() };
    connect_place(&mut rig, 3, world, machine, user, features);
    rig
}

fn connect_place(rig: &mut Rig, place: u64, world: Arc<World>, machine: &str, user: u64, features: &[&str]) {
    let base = format!("http://127.0.0.1:{}", rig.port);
    let (code, v) = post(
        &base,
        "/gate/begin",
        json!({"protocol": gate::PROTOCOL, "placeId": place, "placeName": "Shared", "userId": user, "client": format!("studio-{machine}"), "gateAttrs": attrs_json(&world), "features": features}),
    );
    assert_eq!(code, 200, "{v}");
    let session = v["session"].as_str().unwrap().to_string();
    let mut ids = BTreeMap::new();
    let (scripts, _) = scripts_of(&world.place.lock().unwrap(), &mut ids, &mut 100);
    post(&base, "/gate/scripts", json!({"session": session, "scripts": scripts, "initialDone": true}));
    {
        let (b, s, w, j, st) = (base.clone(), session, world.clone(), rig.jobs.clone(), rig.stop.clone());
        // a fresh plugin re-reports everything on its first change; force one now
        w.version.fetch_add(1, Ordering::SeqCst);
        rig.handles.push(std::thread::spawn(move || plugin(b, s, w, j, st)));
    }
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
    c.env("GATE_LAND_SETTLE_MS", "0").env("GATE_LAND_REGEN_WAIT_MS", "0").env("GATE_MACHINE", "PC-A");
    c.env("GATE_TIME_SCALE", scale().to_string());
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
fn delivery_policy_selects_the_branch_and_rejects_shared_pushes() {
    let repo = project_repo(json!({"gate":{"requireCopy":true,"landBranch":"team/review"}}));
    g(&repo, &["branch", "team/review"]);
    let r = rig(repo.clone());
    for args in [&["push"][..], &["push","--place","3","--force"], &["push","--shared","--adopt"], &["push","--dry-run"]] {
        let (code, v, _) = gate_json(&r, &repo, args);
        assert_eq!(code, 2, "{v}");
        assert!(v["error"].as_str().unwrap().contains("gate.requireCopy"), "{v}");
    }
    let (code, v, _) = gate_json(&r, &repo, &["land","--branch","main","--force","--init"]);
    assert_eq!(code, 2, "{v}");
    assert_eq!(v["state"], "refused");
    assert!(v["error"].as_str().unwrap().contains("gate.landBranch"), "{v}");
    assert_eq!(r.jobs.load(Ordering::SeqCst), 0);
    let (code, v, _) = gate_json(&r, &repo, &["land","--init"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["branch"], "team/review");
    assert_eq!(v["landed"], g(&repo, &["rev-parse", "team/review"]));
    // A working-tree edit cannot lift the restriction in the selected commit.
    std::fs::write(repo.join("default.project.json"), r#"{"servePlaceIds":[3],"tree":{}}"#).unwrap();
    let (code, v, _) = gate_json(&r, &repo, &["land","--branch","main","--place","3","--again"]);
    assert_eq!(code, 2, "{v}");
    assert!(v["error"].as_str().unwrap().contains("gate.landBranch"), "{v}");
}

#[test]
fn first_land_needs_init_then_lands_and_records_main() {
    let repo = project_repo(json!({}));
    let r = rig_mirrored(repo.clone());
    let main = g(&repo, &["rev-parse", "main"]);

    let (code, v, _) = gate_json(&r, &repo, &["land"]);
    assert_eq!(code, 2, "{v}");
    assert!(v["error"].as_str().unwrap().contains("gate land --init"), "{v}");
    assert_eq!(v["ancestry"], "refused");
    assert_eq!(v["state"], "refused", "every land JSON has a state: {v}");
    assert_eq!(landed(&repo), None);
    assert!(!repo.join(".gate/land-3").exists());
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
    assert!(repo.join(".gate/land-3/default.project.json").exists());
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
    // leftovers of an earlier build in .gate/land-3 are cleaned, never pushed
    std::fs::write(repo.join(".gate/land-3/out/Stale.luau"), "return 'stale'\n").unwrap();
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
fn lands_into_different_places_build_concurrently() {
    // Run this test binary as each build so the rendezvous works on Windows and Unix.
    if let Ok(id) = std::env::var("GATE_TEST_BUILD_PLACE") {
        let other = if id == "3" { "4" } else { "3" };
        std::fs::write("out/Only.luau", format!("return {id}\n")).unwrap();
        std::fs::write(format!("../ready-{id}"), "").unwrap();
        let start = std::time::Instant::now();
        while !Path::new(&format!("../ready-{other}")).exists() {
            assert!(start.elapsed() < Duration::from_secs(30), "builds never overlapped");
            std::thread::sleep(Duration::from_millis(20));
        }
        return;
    }

    let repo = project_repo(json!({"servePlaceIds": [3, 4]}));
    let mut r = rig_full(repo.clone(), World::new(), "PC-A", 7, &["regen"], false, vec![3, 4]);
    let four = World::new();
    connect_place(&mut r, 4, four.clone(), "PC-B", 8, &["regen"]);
    let build = format!(r#""{}" --exact lands_into_different_places_build_concurrently"#, std::env::current_exe().unwrap().display());
    let spawn = |id: &str| {
        gate_cmd(&repo, &["land", "--init", "--place", id, "--json", "--build", &build, "--port", &r.port])
            .env("GATE_TEST_BUILD_PLACE", id)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn().unwrap()
    };
    for (child, id, world) in [(spawn("3"), 3, &r.world), (spawn("4"), 4, &four)] {
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "{} {}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        let expected = format!("return {id}\n");
        assert_eq!(std::fs::read_to_string(repo.join(format!(".gate/land-{id}/out/Only.luau"))).unwrap(), expected);
        assert_eq!(world.place.lock().unwrap()["ReplicatedStorage.TS.Only"].0, expected);
    }
}

#[test]
fn legacy_land_moves_once_and_keeps_dependencies() {
    let repo = project_repo(json!({}));
    let r = rig(repo.clone());
    let old = repo.join(".gate/land");
    g(&repo, &["worktree", "add", "--detach", ".gate/land", "main"]);
    std::fs::create_dir_all(old.join("node_modules")).unwrap();
    std::fs::write(old.join("node_modules/cached"), "kept").unwrap();
    std::fs::write(old.join("out/Stale.luau"), "return 0").unwrap();
    let (code, v, _) = gate_json(&r, &repo, &["land", "--init"]);
    assert_eq!(code, 0, "{v}");
    assert!(!old.exists());
    assert!(repo.join(".gate/land-3/node_modules/cached").exists());
    assert!(!repo.join(".gate/land-3/out/Stale.luau").exists());
}

#[test]
fn queued_explicit_place_rechecks_delivery_policy() {
    let repo = project_repo(json!({}));
    let r = rig(repo.clone());
    let held = Repo::find(&repo).unwrap().place_lock(3, Duration::from_secs(5), &|| {}).unwrap();
    let (child, err, reader) = spawn_watched(gate_cmd(&repo, &["land", "--init", "--place", "3", "--json", "--port", &r.port]));
    wait_text(&err, "waiting: another gate land");

    // The branch now requires owner confirmation, even with the place supplied explicitly.
    let mut project: Value = serde_json::from_slice(&std::fs::read(repo.join("default.project.json")).unwrap()).unwrap();
    project["gate"] = json!({"workflow": "team"});
    commit(&repo, "default.project.json", &project.to_string());
    drop(held);
    let out = child.wait_with_output().unwrap();
    reader.join().unwrap();
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(out.status.code(), Some(2), "{v}");
    assert!(v["error"].as_str().unwrap().contains("--integration-owner"), "{v}");
    assert_eq!(r.jobs.load(Ordering::SeqCst), 0);
    assert!(!repo.join(".gate/land-3").exists());
}

#[test]
fn lands_wait_for_each_other() {
    let repo = project_repo(json!({}));
    let r = rig_mirrored(repo.clone());
    assert_eq!(gate_json(&r, &repo, &["land", "--init"]).0, 0);
    let second = commit(&repo, "out/B.luau", "return 'b'\n");

    // another land holds the lock: this one waits, moves nothing, then goes
    let held = Repo::find(&repo).unwrap().place_lock(3, Duration::from_secs(5), &|| {}).unwrap();
    // it is waiting (it said so), not merely slow to start
    let (child, err, reader) = spawn_watched(gate_cmd(&repo, &["land", "--json", "--port", &r.port]));
    wait_text(&err, "waiting: another gate land");
    assert_ne!(landed(&repo).as_deref(), Some(second.as_str()), "landed while another land held the lock");
    assert!(src(&r, "ReplicatedStorage.TS.B").is_none());
    drop(held);
    let out = child.wait_with_output().unwrap();
    reader.join().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stdout));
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

/// `--wait` governs the repo's land lock too (it once waited a fixed 900 s whatever --wait said):
/// past it the land gives up, exit 2, and changes nothing.
#[test]
fn a_land_waiting_on_the_repo_lock_gives_up_at_its_wait() {
    let repo = project_repo(json!({}));
    let r = rig(repo.clone());
    assert_eq!(gate_json(&r, &repo, &["land", "--init"]).0, 0);
    let before = landed(&repo);
    commit(&repo, "out/B.luau", "return 'b'\n");
    let lease = gate::record::lease_attr(&repo_id(&repo));
    let jobs = r.jobs.load(Ordering::SeqCst);

    let held = Repo::find(&repo).unwrap().lock(Duration::from_secs(5), &|| {}).unwrap();
    let t = std::time::Instant::now();
    let (code, v, err) = gate_json(&r, &repo, &["land", "--wait", "1"]);
    // the old fixed wait was 900 s (times the test scale): this one ends after its 1 s
    assert!(t.elapsed() < patience(Duration::from_secs(60)), "waited {:?}", t.elapsed());
    assert_eq!(code, 2, "{v}");
    let e = v["error"].as_str().unwrap();
    assert!(e.contains("waiting 1 s for another gate land in this repo") && e.contains("nothing was changed"), "{v}");
    assert!(err.contains("waiting: another gate land in this repo is running (up to 1 s"), "{err}");
    assert_eq!(r.jobs.load(Ordering::SeqCst), jobs, "nothing queued");
    assert_eq!(landed(&repo), before, "the landed ref didn't move");
    assert_eq!(r.world.attr(&lease), None, "no lease taken");
    assert!(src(&r, "ReplicatedStorage.TS.B").is_none());
    drop(held);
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
    let t = std::time::Instant::now();
    while t.elapsed() < patience(Duration::from_secs(5)) {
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
    // B's origin is A's own repo, and B never pushes its commit there: B's land shares nothing
    // (`notOnRemote`), so A stays a clone that never got B's land
    let b_tip = commit(&repo_b, "out/B.luau", "return 'b'\n");
    assert_eq!(landed(&repo_b), None);
    let (code, v, _) = gate_json(&b, &repo_b, &["land"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["refPush"]["state"], "notOnRemote", "{v}");
    assert!(!remote_has(&repo_a, &b_tip), "B's commit never reached A");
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

/// A newer gate wrote fields this one doesn't know (`world.terrain`, a top-level key): a
/// code-only land from another PC starts from the record as read and keeps them, and warns
/// while the place's `GateMinGate` lets a gate that would drop them land.
#[test]
fn a_code_only_land_from_another_pc_keeps_the_records_terrain_stamps() {
    let world = World::new();
    let repo_a = project_repo(json!({}));
    let repo_b = clone_of(&repo_a);
    let id = repo_id(&repo_a);
    let a = rig_on(repo_a.clone(), world.clone(), "PC-A", 7);
    let b = rig_on(repo_b.clone(), world.clone(), "PC-B", 8);
    assert_eq!(gate_json(&a, &repo_a, &["land", "--init"]).0, 0);

    // a newer gate on PC A left terrain stamps and a key of its own in the record
    let name = gate::record::landed_attr(&id);
    let mut rec: Value = serde_json::from_str(&world.attr(&name).unwrap()).unwrap();
    let terrain = json!({"boxes": {"spawn": {"region": [0, 0, 0, 64, 32, 64], "blob": "t1", "fp": "f1"}}});
    rec["world"] = json!({"terrain": terrain});
    rec["future"] = json!({"kept": true});
    world.set_attr(&name, Some(&rec.to_string()));
    world.set_attr("GateMinGate", Some("1.3.0"));
    wait_attr(&b, "GateMinGate", Some("1.3.0"));

    g(&repo_b, &["pull", "-q", "--ff-only", "origin", "main"]);
    let b_tip = commit(&repo_b, "out/B.luau", "return 'b'\n");
    let (code, v, _) = gate_json(&b, &repo_b, &["land", "--code-only"]);
    assert_eq!(code, 0, "{v}");
    assert!(warned(&v, "world.terrain") && warned(&v, "--min-gate 1.4.0"), "{v}");
    let after: Value = serde_json::from_str(&world.attr(&name).unwrap()).unwrap();
    assert_eq!(after["world"]["terrain"], terrain, "{after}");
    assert_eq!(after["future"], json!({"kept": true}), "{after}");
    assert!(after["world"].get("units").is_none(), "{after}");
    assert_eq!((after["sha"].as_str(), after["by"]["machine"].as_str(), after["by"]["userId"].as_u64()), (Some(b_tip.as_str()), Some("PC-B"), Some(8)), "{after}");
    assert_eq!(src(&b, "ReplicatedStorage.TS.B").as_deref(), Some("return 'b'\n"));
    drop(a);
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
    let (child, err, reader) = spawn_watched(gate_cmd_on(&r, &repo, &["land", "--json", "--port", &r.port]));
    wait_text(&err, "waiting: another land into place 3 holds the lease: PC-Z");
    assert!(src(&r, "ReplicatedStorage.TS.B").is_none(), "landed under someone else's lease");
    r.world.advance(61.0);
    let out = child.wait_with_output().unwrap();
    reader.join().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stdout));
    assert_eq!(record_of(&r.world, &id).unwrap().sha, tip);
    assert_eq!(r.world.attr(&lease), None);
}

/// A settle wait that must outlast a racing thread's reaction: `ms`, up to 3x on a slow PC.
fn settle_ms(ms: u64) -> String {
    ((ms as f64) * scale().min(3.0)).round().to_string()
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
        let t = std::time::Instant::now();
        while t.elapsed() < patience(Duration::from_secs(60)) {
            if w.attr(&l2).is_some() {
                let theirs = json!({"holder": "PC-B", "landId": "b", "until": w.now() + 60.0}).to_string();
                w.set_attr(&l2, Some(&theirs));
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    });
    let jobs = r.jobs.load(Ordering::SeqCst);
    let out = gate_cmd_on(&r, &repo, &["land", "--json", "--port", &r.port]).env("GATE_LAND_SETTLE_MS", settle_ms(1000)).output().unwrap();
    racer.join().unwrap();
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(out.status.code(), Some(2), "{v}");
    assert!(v["error"].as_str().unwrap().contains("took the lease at the same moment"), "{v}");
    assert_eq!(r.jobs.load(Ordering::SeqCst), jobs, "nothing pushed");
    assert!(r.world.attr(&lease).unwrap().contains("PC-B"), "their lease stays");
}

/// What the bare repo `remote` holds at `refs/gate/landed/3`, if anything.
fn remote_ref(remote: &Path) -> Option<String> {
    let out = std::process::Command::new("git").arg("-C").arg(remote).args(["rev-parse", "--verify", "--quiet", "refs/gate/landed/3"]).output().unwrap();
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string()).filter(|s| !s.is_empty())
}

/// Whether the bare repo `remote` has object `sha`.
fn remote_has(remote: &Path, sha: &str) -> bool {
    std::process::Command::new("git").arg("-C").arg(remote).args(["cat-file", "-e", &format!("{sha}^{{commit}}")]).stderr(std::process::Stdio::null()).status().unwrap().success()
}

/// Whether any warning names the remote `origin`.
fn warns_of_origin(v: &Value) -> bool {
    v["warnings"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().contains("origin"))
}

#[test]
fn the_landed_ref_is_pushed_to_the_remote_over_older_lands_and_never_over_a_later_one() {
    let repo = project_repo(json!({}));
    let base = g(&repo, &["rev-parse", "main"]);
    let first = commit(&repo, "out/B.luau", "return 'b'\n");
    // the shared remote: a bare repo by local path, no network
    let remote = temp_dir();
    g(&repo, &["init", "-q", "--bare", &remote.to_string_lossy()]);
    g(&repo, &["remote", "add", "origin", &remote.to_string_lossy()]);
    g(&repo, &["push", "-q", "origin", "main"]);
    let r = rig(repo.clone());

    // no ref on the remote yet: the lease is "must not exist", and the push makes it
    let (code, v, _) = gate_json(&r, &repo, &["land", "--init"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["refPush"], json!({"remote": "origin", "before": null, "state": "pushed"}), "{v}");
    assert_eq!(remote_ref(&remote).as_deref(), Some(first.as_str()));

    // the remote's ref went back to an older land (a stale push): the record supersedes it
    g(&remote, &["update-ref", "refs/gate/landed/3", &base]);
    let second = commit(&repo, "out/C.luau", "return 'c'\n");
    g(&repo, &["push", "-q", "origin", "main"]);
    let (code, v, _) = gate_json(&r, &repo, &["land"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["refPush"], json!({"remote": "origin", "before": base, "state": "pushed"}), "{v}");
    assert_eq!(remote_ref(&remote).as_deref(), Some(second.as_str()));

    // the remote's ref holds a commit the record doesn't supersede (another line, pushed by
    // someone else): left as it is, with a note, and the land still goes in
    g(&repo, &["checkout", "-q", "-b", "side", &first]);
    let other = commit(&repo, "out/E.luau", "return 'e'\n");
    g(&repo, &["push", "-q", "origin", "side"]);
    g(&repo, &["checkout", "-q", "main"]);
    g(&remote, &["update-ref", "refs/gate/landed/3", &other]);
    let third = commit(&repo, "out/D.luau", "return 'd'\n");
    g(&repo, &["push", "-q", "origin", "main"]);
    let (code, v, _) = gate_json(&r, &repo, &["land"]);
    assert_eq!(code, 0, "the land itself went in: {v}");
    assert_eq!(v["refPush"]["before"], other.as_str(), "{v}");
    assert_eq!(v["refPush"]["state"], "leftAsIs", "{v}");
    assert!(v["refPush"]["note"].as_str().unwrap().contains("isn't behind"), "{v}");
    assert!(!warns_of_origin(&v), "a note, not a warning: {v}");
    assert_eq!(remote_ref(&remote).as_deref(), Some(other.as_str()), "the later update stays, not overwritten");
    assert_eq!(landed(&repo).as_deref(), Some(third.as_str()), "the local cache still moves");
    assert_eq!(record_of(&r.world, &repo_id(&repo)).unwrap().sha, third, "the place's record names the land");
    let _ = std::fs::remove_dir_all(&remote);
}

/// The push of the landed ref is leased: against a value the remote no longer holds (or "must
/// not exist" when it does), it is refused and the remote's ref stays.
#[test]
fn the_landed_ref_push_is_refused_against_a_stale_lease() {
    let repo = project_repo(json!({}));
    let base = g(&repo, &["rev-parse", "main"]);
    let tip = commit(&repo, "out/B.luau", "return 'b'\n");
    let remote = temp_dir();
    g(&repo, &["init", "-q", "--bare", &remote.to_string_lossy()]);
    g(&repo, &["remote", "add", "origin", &remote.to_string_lossy()]);
    g(&repo, &["push", "-q", "origin", "main"]);
    g(&remote, &["update-ref", "refs/gate/landed/3", &base]);
    let stale = gate::land::push_landed(&repo, "origin", 3, &tip, Some(&tip));
    assert!(matches!(stale, gate::land::RefPush::Refused(_)), "{stale:?}");
    let absent = gate::land::push_landed(&repo, "origin", 3, &tip, None);
    assert!(matches!(absent, gate::land::RefPush::Refused(_)), "{absent:?}");
    assert_eq!(remote_ref(&remote).as_deref(), Some(base.as_str()), "the remote's ref stays");
    assert_eq!(gate::land::push_landed(&repo, "origin", 3, &tip, Some(&base)), gate::land::RefPush::Pushed);
    assert_eq!(remote_ref(&remote).as_deref(), Some(tip.as_str()));
    let _ = std::fs::remove_dir_all(&remote);
}

/// A landed commit nobody pushed stays off the remote: no landed ref there, and not one of its
/// objects, though the land itself goes in. No network call either (the check is local).
#[test]
fn no_push_when_commit_not_on_remote() {
    let repo = project_repo(json!({}));
    let remote = temp_dir();
    g(&repo, &["init", "-q", "--bare", &remote.to_string_lossy()]);
    g(&repo, &["remote", "add", "origin", &remote.to_string_lossy()]);
    g(&repo, &["push", "-q", "origin", "main"]);
    let local_only = commit(&repo, "out/B.luau", "return 'b'\n");
    let r = rig(repo.clone());

    let (code, v, err) = gate_json(&r, &repo, &["land", "--init"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["refPush"]["state"], "notOnRemote", "{v}");
    assert_eq!(v["refPush"]["before"], Value::Null, "nothing read from the remote: {v}");
    assert!(v["refPush"]["note"].as_str().unwrap().contains("isn't on origin yet"), "{v}");
    assert!(!warns_of_origin(&v), "{v}");
    assert!(!err.contains("WARNING"), "{err}");
    assert_eq!(remote_ref(&remote), None, "no landed ref on the remote");
    assert!(!remote_has(&remote, &local_only), "the unpushed commit never reached the remote");
    assert_eq!(record_of(&r.world, &repo_id(&repo)).unwrap().sha, local_only, "the land went in");

    // text mode: one note line on stderr
    let next = commit(&repo, "out/C.luau", "return 'c'\n");
    let out = gate_cmd(&repo, &["land", "--port", &r.port]).output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{err}");
    assert_eq!(err.matches("gate: note:").count(), 1, "{err}");
    assert!(!remote_has(&remote, &next) && remote_ref(&remote).is_none(), "still nothing on the remote");
    let _ = std::fs::remove_dir_all(&remote);
}

/// A land that skipped the ref (its commit wasn't pushed) shares it on the next land, even an
/// already-landed one, once the branch is pushed. Once the remote is known to be in step, an
/// already-landed land, like a refused one, makes no network call: a dead remote goes unnoticed.
#[test]
fn retry_on_next_land() {
    let repo = project_repo(json!({}));
    let remote = temp_dir();
    let rs = remote.to_string_lossy().to_string();
    g(&repo, &["init", "-q", "--bare", &rs]);
    g(&repo, &["remote", "add", "origin", &rs]);
    g(&repo, &["push", "-q", "origin", "main"]);
    let tip = commit(&repo, "out/B.luau", "return 'b'\n");
    let r = rig(repo.clone());
    let (code, v, _) = gate_json(&r, &repo, &["land", "--init"]);
    assert_eq!((code, v["refPush"]["state"].as_str()), (0, Some("notOnRemote")), "{v}");
    assert_eq!(remote_ref(&remote), None);

    // the person pushes main: the next land (already landed, nothing to build) shares the ref
    g(&repo, &["push", "-q", "origin", "main"]);
    let jobs = r.jobs.load(Ordering::SeqCst);
    let (code, v, _) = gate_json(&r, &repo, &["land"]);
    assert_eq!((code, v["state"].as_str()), (0, Some("alreadyLanded")), "{v}");
    assert_eq!(v["refPush"], json!({"remote": "origin", "before": null, "state": "pushed"}), "{v}");
    assert_eq!(remote_ref(&remote).as_deref(), Some(tip.as_str()));
    assert_eq!(r.jobs.load(Ordering::SeqCst), jobs, "nothing pushed into the place");

    // in step now: with the remote gone, an already-landed land doesn't notice (no network)
    let gone = remote.join("gone");
    g(&repo, &["remote", "set-url", "origin", &gone.to_string_lossy()]);
    let (code, v, _) = gate_json(&r, &repo, &["land"]);
    assert_eq!((code, v["state"].as_str()), (0, Some("alreadyLanded")), "{v}");
    assert_eq!(v["refPush"], json!({"remote": "origin", "before": null, "state": "inStep"}), "{v}");
    assert!(!warns_of_origin(&v), "{v}");

    // nor does a refused land (main moved off the landed line)
    g(&repo, &["reset", "-q", "--hard", "main~1"]);
    commit(&repo, "out/C.luau", "return 'c'\n");
    let (code, v, _) = gate_json(&r, &repo, &["land"]);
    assert_eq!(code, 2, "{v}");
    assert_eq!(v["refPush"], Value::Null, "{v}");
    assert!(!warns_of_origin(&v), "{v}");
    let _ = std::fs::remove_dir_all(&remote);
}

/// A remote-tracking ref can be stale: the branch it names was force-pushed away upstream and
/// the remote dropped the commit. The land reads that branch in the same `ls-remote` as the
/// landed ref, sees it no longer holds the commit, and shares nothing: no ref, no object.
#[test]
fn no_push_when_the_tracking_ref_is_stale() {
    let repo = project_repo(json!({}));
    let remote = temp_dir();
    let rs = remote.to_string_lossy().to_string();
    g(&repo, &["init", "-q", "--bare", &rs]);
    g(&repo, &["remote", "add", "origin", &rs]);
    let base = g(&repo, &["rev-parse", "main"]);
    let tip = commit(&repo, "out/B.luau", "return 'b'\n");
    g(&repo, &["push", "-q", "origin", "main"]);
    // upstream: main forced back to base and the commit gc'd; this clone hasn't fetched
    g(&remote, &["update-ref", "refs/heads/main", &base]);
    g(&remote, &["reflog", "expire", "--expire=now", "--all"]);
    g(&remote, &["prune", "--expire=now"]);
    assert!(!remote_has(&remote, &tip), "the remote dropped the commit");
    assert_eq!(g(&repo, &["rev-parse", "origin/main"]), tip, "the tracking ref still says it's there");
    let r = rig(repo.clone());

    let (code, v, _) = gate_json(&r, &repo, &["land", "--init"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["refPush"]["state"], "notOnRemote", "{v}");
    assert!(v["refPush"]["note"].as_str().unwrap().contains("moved since this clone last fetched"), "{v}");
    assert!(!warns_of_origin(&v), "{v}");
    assert_eq!(remote_ref(&remote), None, "no landed ref on the remote");
    assert!(!remote_has(&remote, &tip), "the commit never went back up");
    assert_eq!(record_of(&r.world, &repo_id(&repo)).unwrap().sha, tip, "the land went in");

    // upstream rewrites main to a commit this clone lacks (a rebase): the land fetches that
    // branch, finds it doesn't hold the commit, and still shares nothing
    let tree = g(&remote, &["rev-parse", &format!("{base}^{{tree}}")]);
    let rebased = g(&remote, &["commit-tree", &tree, "-p", &base, "-m", "rebased"]);
    g(&remote, &["update-ref", "refs/heads/main", &rebased]);
    assert!(!g(&repo, &["for-each-ref", "--format=%(objectname)"]).contains(&rebased));
    let (code, v, _) = gate_json(&r, &repo, &["land"]);
    assert_eq!((code, v["state"].as_str()), (0, Some("alreadyLanded")), "{v}");
    assert_eq!(v["refPush"]["state"], "notOnRemote", "{v}");
    assert!(v["refPush"]["note"].as_str().unwrap().contains("moved since this clone last fetched"), "{v}");
    assert_eq!(remote_ref(&remote), None, "no landed ref on the remote");
    assert!(!remote_has(&remote, &tip), "the commit never went back up");
    let _ = std::fs::remove_dir_all(&remote);
}

/// The ref is shared last, after `--min-gate` is set; a dead remote is one warning and changes
/// neither the exit code nor what the land set.
#[test]
fn a_dead_remote_warns_after_the_land_sets_min_gate() {
    let repo = project_repo(json!({}));
    let remote = temp_dir();
    let rs = remote.to_string_lossy().to_string();
    g(&repo, &["init", "-q", "--bare", &rs]);
    g(&repo, &["remote", "add", "origin", &rs]);
    commit(&repo, "out/B.luau", "return 'b'\n");
    g(&repo, &["push", "-q", "origin", "main"]);
    g(&repo, &["remote", "set-url", "origin", &remote.join("gone").to_string_lossy()]);
    let r = rig(repo.clone());
    let mine = env!("CARGO_PKG_VERSION");
    let (code, v, _) = gate_json(&r, &repo, &["land", "--init", "--min-gate", mine]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["minGate"], mine, "{v}");
    assert_eq!(r.world.attr("GateMinGate").as_deref(), Some(mine));
    assert_eq!(v["refPush"]["state"], "failed", "{v}");
    assert!(warns_of_origin(&v), "{v}");
    let _ = std::fs::remove_dir_all(&remote);
}

/// A `--force` land whose commit wasn't pushed leaves the remote's ref at the commit it
/// replaced (no ancestor of the record). Once the branch is pushed, the next (already-landed)
/// land counts the record's `prev` as replaced and catches the ref up; after that it's in step.
#[test]
fn retry_on_next_land_after_a_force_land() {
    let repo = project_repo(json!({}));
    let remote = temp_dir();
    let rs = remote.to_string_lossy().to_string();
    g(&repo, &["init", "-q", "--bare", &rs]);
    g(&repo, &["remote", "add", "origin", &rs]);
    let base = g(&repo, &["rev-parse", "main"]);
    let first = commit(&repo, "out/B.luau", "return 'b'\n");
    g(&repo, &["push", "-q", "origin", "main"]);
    let r = rig(repo.clone());
    let (code, v, _) = gate_json(&r, &repo, &["land", "--init"]);
    assert_eq!((code, v["refPush"]["state"].as_str()), (0, Some("pushed")), "{v}");
    assert_eq!(remote_ref(&remote).as_deref(), Some(first.as_str()));

    // main rewound to a sibling of the landed commit, not pushed: --force lands it, ref skipped
    g(&repo, &["reset", "-q", "--hard", &base]);
    let sibling = commit(&repo, "out/C.luau", "return 'c'\n");
    let (code, v, _) = gate_json(&r, &repo, &["land", "--force"]);
    assert_eq!((code, v["ancestry"].as_str(), v["refPush"]["state"].as_str()), (0, Some("forced"), Some("notOnRemote")), "{v}");
    assert_eq!(remote_ref(&remote).as_deref(), Some(first.as_str()), "the remote's ref still holds the replaced commit");
    assert_eq!(record_of(&r.world, &repo_id(&repo)).unwrap().prev.as_deref(), Some(first.as_str()));

    // the sibling is pushed: the next land is already landed and moves the ref over `prev`
    g(&repo, &["push", "-q", "origin", "main:sibling"]);
    let jobs = r.jobs.load(Ordering::SeqCst);
    let (code, v, _) = gate_json(&r, &repo, &["land"]);
    assert_eq!((code, v["state"].as_str()), (0, Some("alreadyLanded")), "{v}");
    assert_eq!(v["refPush"], json!({"remote": "origin", "before": first, "state": "pushed"}), "{v}");
    assert_eq!(remote_ref(&remote).as_deref(), Some(sibling.as_str()));
    assert_eq!(r.jobs.load(Ordering::SeqCst), jobs, "nothing pushed into the place");

    // in step now: the next one stays off the network
    let (code, v, _) = gate_json(&r, &repo, &["land"]);
    assert_eq!((code, v["refPush"]["state"].as_str()), (0, Some("inStep")), "{v}");
    assert_eq!(v["refPush"]["before"], Value::Null, "{v}");
    let _ = std::fs::remove_dir_all(&remote);
}

/// Two PCs, two clones of one bare remote (by local path, no network), one place. Each land
/// pushes the remote's landed ref without touching the other clone's cache; a land that waited on
/// the place's lease while the other PC landed and pushed reads the remote after it records and
/// pushes on top.
#[test]
fn two_pcs_share_the_remote_landed_ref_and_a_land_that_waited_pushes_on_top() {
    let world = World::new();
    let repo_a = project_repo(json!({}));
    let remote = temp_dir();
    let rs = remote.to_string_lossy().to_string();
    g(&repo_a, &["init", "-q", "--bare", "--initial-branch=main", &rs]);
    g(&repo_a, &["remote", "add", "origin", &rs]);
    g(&repo_a, &["push", "-q", "origin", "main"]);
    let repo_b = clone_of(&remote);
    let id = repo_id(&repo_a);
    let a = rig_on(repo_a.clone(), world.clone(), "PC-A", 7);
    let b = rig_on(repo_b.clone(), world.clone(), "PC-B", 8);

    // A lands first: the remote has no ref yet
    let first = g(&repo_a, &["rev-parse", "main"]);
    let (code, v, _) = gate_json(&a, &repo_a, &["land", "--init"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["refPush"], json!({"remote": "origin", "before": null, "state": "pushed"}), "{v}");
    assert_eq!(remote_ref(&remote).as_deref(), Some(first.as_str()));

    // B lands on top through the place's record and moves the shared ref; A's cache stays
    let y = commit(&repo_b, "out/B.luau", "return 'b'\n");
    g(&repo_b, &["push", "-q", "origin", "main"]);
    let (code, v, _) = gate_json(&b, &repo_b, &["land"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["refPush"], json!({"remote": "origin", "before": first, "state": "pushed"}), "{v}");
    assert_eq!(remote_ref(&remote).as_deref(), Some(y.as_str()));
    assert_eq!(landed(&repo_a).as_deref(), Some(first.as_str()), "B's push left A's cache alone");

    // B lands again (a slow build holds the place's lease); A, on top of B's commit, waits. B
    // records, gives the lease back, then pushes its ref over y; A lands and pushes over y2
    let y2 = commit(&repo_b, "out/C.luau", "return 'c'\n");
    g(&repo_b, &["push", "-q", "origin", "main"]);
    g(&repo_a, &["pull", "-q", "--ff-only", "origin", "main"]);
    let z = commit(&repo_a, "out/D.luau", "return 'd'\n");
    g(&repo_a, &["push", "-q", "origin", "main"]);
    let build = if cfg!(windows) { "ping -n 6 127.0.0.1 >nul" } else { "sleep 5" };
    let b_land = gate_cmd_on(&b, &repo_b, &["land", "--json", "--build", build, "--port", &b.port])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let lease = gate::record::lease_attr(&id);
    let t = std::time::Instant::now();
    while !world.attr(&lease).is_some_and(|l| l.contains("PC-B")) {
        assert!(t.elapsed() < patience(Duration::from_secs(60)), "B never took the lease");
        std::thread::sleep(Duration::from_millis(5));
    }
    // A's settle wait gives B's ref push (after B's lease release) time to finish first
    let mut a_cmd = gate_cmd_on(&a, &repo_a, &["land", "--json", "--port", &a.port]);
    a_cmd.env("GATE_LAND_SETTLE_MS", settle_ms(1000));
    let (a_land, err, reader) = spawn_watched(a_cmd);
    wait_text(&err, "holds the lease: PC-B");
    let bo = b_land.wait_with_output().unwrap();
    let vb: Value = serde_json::from_slice(&bo.stdout).unwrap();
    assert_eq!(bo.status.code(), Some(0), "{vb}");
    assert_eq!(vb["refPush"], json!({"remote": "origin", "before": y, "state": "pushed"}), "{vb}");
    let ao = a_land.wait_with_output().unwrap();
    reader.join().unwrap();
    let va: Value = serde_json::from_slice(&ao.stdout).unwrap();
    assert_eq!(ao.status.code(), Some(0), "{va}");
    assert_eq!(va["previous"], y2.as_str(), "{va}");
    assert_eq!(va["refPush"]["state"], "pushed", "{va}");
    // B's push normally ends before A reads; if not, A read y (an ancestor) and pushed over it
    assert!(va["refPush"]["before"] == y2.as_str() || va["refPush"]["before"] == y.as_str(), "{va}");
    assert!(va["warnings"].as_array().unwrap().iter().all(|w| !w.as_str().unwrap().contains("remote origin")), "{va}");
    assert_eq!(remote_ref(&remote).as_deref(), Some(z.as_str()), "the remote's ref follows the place's record");
    assert_eq!(record_of(&world, &id).unwrap().sha, z);
    drop((a, b));
    let _ = std::fs::remove_dir_all(&remote);
    let _ = std::fs::remove_dir_all(&repo_b);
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
    // well under the busy wait it would take if it retried (both scale alike)
    assert!(started.elapsed() < patience(Duration::from_secs(30)), "{:?}", started.elapsed());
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
    let t = std::time::Instant::now();
    while t.elapsed() < patience(Duration::from_secs(5)) {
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

fn model(world: &World, path: &str, generator: Option<&str>, copies: u32, stubborn: bool) {
    world.models.lock().unwrap().insert(path.into(), Model { generator: generator.map(String::from), copies, stubborn });
}

fn copies(world: &World, path: &str) -> u32 {
    world.models.lock().unwrap()[path].copies
}

fn warned(v: &Value, what: &str) -> bool {
    v["warnings"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().contains(what))
}

/// Team Create: a land changes a Generator's module, two Studios both regenerate, every part is
/// there twice. The land re-points each doubled model's Generator and reports what it repaired.
#[test]
fn a_land_that_changes_a_generator_repairs_the_doubled_procedural_models() {
    let repo = project_repo(json!({}));
    let r = rig(repo.clone());
    model(&r.world, "Workspace.Boxes.Box1", Some("ReplicatedStorage.TS.Gen"), 1, false);
    model(&r.world, "Workspace.Boxes.Box2", Some("ReplicatedStorage.TS.Gen"), 1, true);
    model(&r.world, "Workspace.Rack", Some("ReplicatedStorage.TS.Other"), 1, false);

    // the first land writes A only: nothing doubled, a regen that finds nothing, no warning
    let (code, v, _) = gate_json(&r, &repo, &["land", "--init"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["regenerated"], json!({"doubled": 0, "repaired": [], "stillDoubled": [], "skipped": [], "empty": []}), "{v}");
    assert!(!warned(&v, "ProceduralModel"), "{v}");
    assert_eq!(r.world.regens.load(Ordering::SeqCst), 1);

    // the next changes Gen: Box1 and Box2 double; one with no Generator was doubled already
    model(&r.world, "Workspace.Loose", None, 2, false);
    commit(&repo, "out/Gen.luau", "return 'gen'\n");
    let (code, v, err) = gate_json(&r, &repo, &["land"]);
    assert_eq!(code, 0, "a still-doubled model never fails the land: {v}");
    assert_eq!(v["state"], "done", "{v}");
    assert_eq!(
        v["regenerated"],
        json!({"doubled": 3, "repaired": ["Workspace.Boxes.Box1"], "stillDoubled": ["Workspace.Boxes.Box2"], "skipped": ["Workspace.Loose (no Generator)"], "empty": []}),
        "{v}"
    );
    assert!(warned(&v, "still hold every generated part twice") && warned(&v, "Workspace.Boxes.Box2"), "{v}");
    assert!(warned(&v, "didn't re-point") && warned(&v, "Workspace.Loose"), "{v}");
    assert!(!err.contains("WARNING"), "with --json warnings are only in the JSON: {err}");
    assert_eq!((copies(&r.world, "Workspace.Boxes.Box1"), copies(&r.world, "Workspace.Boxes.Box2"), copies(&r.world, "Workspace.Rack")), (1, 2, 1));
    assert_eq!(landed(&repo), Some(g(&repo, &["rev-parse", "main"])), "the land went in and recorded");
}

/// A plugin from before regen: the land goes in and says how to get the repair.
#[test]
fn a_plugin_without_regen_gets_a_warning_and_the_land_still_lands() {
    let repo = project_repo(json!({}));
    let r = rig_with(repo.clone(), World::new(), "PC-A", 7, &[]);
    model(&r.world, "Workspace.Box", Some("ReplicatedStorage.TS.A"), 1, false);
    let (code, v, _) = gate_json(&r, &repo, &["land", "--init"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["state"], "done", "{v}");
    assert_eq!(v["regenerated"], Value::Null, "{v}");
    assert!(warned(&v, "doubled ProceduralModels") && warned(&v, "gate plugin install") && warned(&v, "restart"), "{v}");
    assert_eq!(r.world.regens.load(Ordering::SeqCst), 0);
    assert_eq!(copies(&r.world, "Workspace.Box"), 2, "nothing repaired it");
    assert_eq!(landed(&repo), Some(g(&repo, &["rev-parse", "main"])));
}

/// A dry run and a land that writes nothing (already landed) look for nothing.
#[test]
fn a_dry_run_or_a_land_that_writes_nothing_repairs_nothing() {
    let repo = project_repo(json!({}));
    let r = rig(repo.clone());
    model(&r.world, "Workspace.Box", Some("ReplicatedStorage.TS.Gen"), 2, false);
    let (code, v, _) = gate_json(&r, &repo, &["land", "--init", "--dry-run"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["regenerated"], Value::Null, "{v}");
    assert_eq!((r.world.regens.load(Ordering::SeqCst), copies(&r.world, "Workspace.Box")), (0, 2));

    // the real land wrote A: the doubled box is repaired though A isn't its Generator
    let (code, v, _) = gate_json(&r, &repo, &["land", "--init"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["regenerated"]["repaired"], json!(["Workspace.Box"]), "{v}");
    assert_eq!((r.world.regens.load(Ordering::SeqCst), copies(&r.world, "Workspace.Box")), (1, 1));

    // main unchanged: already landed, nothing written, so no regen
    model(&r.world, "Workspace.Box", Some("ReplicatedStorage.TS.Gen"), 2, false);
    let (code, v, _) = gate_json(&r, &repo, &["land"]);
    assert_eq!((code, v["state"].as_str()), (0, Some("alreadyLanded")), "{v}");
    assert_eq!(v["regenerated"], Value::Null, "{v}");
    assert_eq!((r.world.regens.load(Ordering::SeqCst), copies(&r.world, "Workspace.Box")), (1, 2));
}

/// The project tree of `project_repo` plus `$properties` on Lighting.
fn lighting_tree(props: Value) -> Value {
    json!({"tree": {"$className": "DataModel",
        "Lighting": {"$className": "Lighting", "$properties": props},
        "ReplicatedStorage": {"$className": "ReplicatedStorage", "TS": {"$path": "out"}}}})
}

fn lighting(r: &Rig, key: &str) -> Option<Value> {
    r.world.services.lock().unwrap().get("Lighting").and_then(|(_, live)| live.get(key).cloned())
}

fn tagged(key: &str, v: Value) -> Value {
    gate::props::property("Lighting", key, &v).unwrap().1
}

#[test]
fn services_clocktime_lands() {
    let repo = project_repo(lighting_tree(json!({"ClockTime": 12})));
    let world = World::new();
    // the shared place's Lighting as its template left it
    world.services.lock().unwrap().insert("Lighting".into(), (None, [("ClockTime".to_string(), tagged("ClockTime", json!(14.5))), ("Brightness".to_string(), tagged("Brightness", json!(3)))].into()));
    let r = rig_with(repo.clone(), world, "PC-A", 7, &["regen", "serviceProps"]);

    // gate never set ClockTime here: the land leaves it alone, names it and the flag, and the
    // code lands
    let (code, v, _) = gate_json(&r, &repo, &["land", "--init"]);
    assert_eq!((code, v["state"].as_str()), (0, Some("done")), "{v}");
    let said = v["skipped"][0].as_str().unwrap_or_default();
    assert!(said.starts_with("Lighting ($properties ClockTime: ") && said.contains("gate land --again --take-values"), "{v}");
    assert_eq!(lighting(&r, "ClockTime"), Some(tagged("ClockTime", json!(14.5))), "the place's value stays");
    assert_eq!(src(&r, "ReplicatedStorage.TS.A").as_deref(), Some("return 'a'\n"), "the code landed");

    // with the person's yes it takes ClockTime over and leaves Brightness, which the project doesn't name
    let (code, v, _) = gate_json(&r, &repo, &["land", "--again", "--take-service-values"]);
    assert_eq!((code, v["state"].as_str()), (0, Some("done")), "{v}");
    assert_eq!(lighting(&r, "ClockTime"), Some(tagged("ClockTime", json!(12))));
    assert_eq!(lighting(&r, "Brightness"), Some(tagged("Brightness", json!(3))));
    assert!(r.world.services.lock().unwrap()["Lighting"].0.as_deref().is_some_and(|s| s.contains("ClockTime")), "Lighting carries GateProps");

    // a person tunes ClockTime live; main changes it too: the land refuses whole, nothing written
    r.world.services.lock().unwrap().get_mut("Lighting").unwrap().1.insert("ClockTime".into(), tagged("ClockTime", json!(9)));
    r.world.version.fetch_add(1, Ordering::SeqCst);
    let mut project: Value = serde_json::from_str(&std::fs::read_to_string(repo.join("default.project.json")).unwrap()).unwrap();
    project["tree"]["Lighting"]["$properties"]["ClockTime"] = json!(18);
    commit(&repo, "default.project.json", &project.to_string());
    commit(&repo, "out/A.luau", "return 'a2'\n");
    let (code, v, _) = gate_json(&r, &repo, &["land"]);
    assert_eq!((code, v["state"].as_str()), (2, Some("refused")), "{v}");
    let refused = v["refused"].as_array().unwrap();
    assert!(refused.iter().any(|x| x["path"] == "Lighting" && x["reason"].as_str().unwrap().contains("ClockTime edited in Studio and changed in the project")), "{v}");
    assert_eq!(lighting(&r, "ClockTime"), Some(tagged("ClockTime", json!(9))), "the person's value stays");
    assert_eq!(src(&r, "ReplicatedStorage.TS.A").as_deref(), Some("return 'a'\n"), "refused whole: the code waits too");
}

/// Workspace.Terrain's `$properties` (the water) land like a service's: a key gate never set is
/// the place's until `--take-values`, never a failed op.
#[test]
fn terrain_water_lands_like_service_values() {
    let tree = json!({"tree": {"$className": "DataModel",
        "Workspace": {"$className": "Workspace", "Terrain": {"$className": "Terrain", "$properties": {"WaterColor": [0.047, 0.329, 0.361], "WaterWaveSize": 0.15}}},
        "ReplicatedStorage": {"$className": "ReplicatedStorage", "TS": {"$path": "out"}}}});
    let repo = project_repo(tree);
    let water = |k: &str, v: Value| gate::props::property("Terrain", k, &v).unwrap().1;
    let world = World::new();
    // the shared place's water as set in Studio's 0-255 colour fields (WaterColor n/255)
    world.services.lock().unwrap().insert(
        "Workspace.Terrain".into(),
        (None, [("WaterColor".to_string(), water("WaterColor", json!([12.0 / 255.0, 84.0 / 255.0, 92.0 / 255.0]))), ("WaterWaveSize".to_string(), water("WaterWaveSize", json!(0.3)))].into()),
    );
    let r = rig_with(repo.clone(), world, "PC-A", 7, &["regen", "serviceProps"]);
    let live = |k: &str| r.world.services.lock().unwrap()["Workspace.Terrain"].1.get(k).cloned();

    let (code, v, _) = gate_json(&r, &repo, &["land", "--init"]);
    assert_eq!((code, v["state"].as_str()), (0, Some("done")), "{v}");
    let skipped: Vec<&str> = v["skipped"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    assert!(skipped.iter().any(|x| x.starts_with("Workspace.Terrain ($properties WaterColor, WaterWaveSize: gate never set them here") && x.contains("gate land --again --take-values")), "{v}");
    assert_eq!(live("WaterWaveSize"), Some(water("WaterWaveSize", json!(0.3))), "the place's value stays");
    assert_eq!(src(&r, "ReplicatedStorage.TS.A").as_deref(), Some("return 'a'\n"), "the code landed");

    let (code, v, _) = gate_json(&r, &repo, &["land", "--again", "--take-values"]);
    assert_eq!((code, v["state"].as_str()), (0, Some("done")), "{v}");
    assert!(v["skipped"].as_array().unwrap().iter().all(|x| !x.as_str().unwrap().starts_with("Workspace.Terrain")), "{v}");
    assert_eq!(live("WaterWaveSize"), Some(water("WaterWaveSize", json!(0.15))));
    assert_eq!(live("WaterColor"), Some(water("WaterColor", json!([0.047, 0.329, 0.361]))));

    // the sweep reports the stamped Terrain, so a plain land has a base per key: nothing held back
    let (code, v, _) = gate_json(&r, &repo, &["land", "--again"]);
    assert_eq!((code, v["state"].as_str()), (0, Some("done")), "{v}");
    assert!(v["skipped"].as_array().is_none_or(|s| s.iter().all(|x| !x.as_str().unwrap().starts_with("Workspace.Terrain"))), "{v}");
    assert_eq!(live("WaterWaveSize"), Some(water("WaterWaveSize", json!(0.15))));

    // from then on a person's edit is checked per key like any delivered value: tuned live while
    // main changes it too, the land refuses and the person's value stays
    r.world.services.lock().unwrap().get_mut("Workspace.Terrain").unwrap().1.insert("WaterWaveSize".into(), water("WaterWaveSize", json!(0.5)));
    r.world.version.fetch_add(1, Ordering::SeqCst);
    let mut project: Value = serde_json::from_str(&std::fs::read_to_string(repo.join("default.project.json")).unwrap()).unwrap();
    project["tree"]["Workspace"]["Terrain"]["$properties"]["WaterWaveSize"] = json!(0.2);
    commit(&repo, "default.project.json", &project.to_string());
    let (code, v, _) = gate_json(&r, &repo, &["land"]);
    assert_eq!((code, v["state"].as_str()), (2, Some("refused")), "{v}");
    let refused = v["refused"].as_array().unwrap();
    assert!(refused.iter().any(|x| x["path"] == "Workspace.Terrain" && x["reason"].as_str().unwrap().contains("WaterWaveSize edited in Studio and changed in the project")), "{v}");
    assert_eq!(live("WaterWaveSize"), Some(water("WaterWaveSize", json!(0.5))), "the person's edit stays");
}

/// Lighting children every new place has from its template (Atmosphere, Sky), holding stock
/// values: a `$properties` key gate never set fails the land while Studio holds another value,
/// every such key named with the flag; the dry run with `--take-values` lists what it would take;
/// the land with it takes them over and stamps them, and later lands go per key.
#[test]
fn template_lighting_children_take_values_lands() {
    let tree = json!({"tree": {"$className": "DataModel",
        "Lighting": {"$className": "Lighting",
            "Atmosphere": {"$className": "Atmosphere", "$properties": {"Density": 0.3, "Haze": 1}},
            "Sky": {"$className": "Sky", "$properties": {"SunAngularSize": 11}}},
        "ReplicatedStorage": {"$className": "ReplicatedStorage", "TS": {"$path": "out"}}}});
    let repo = project_repo(tree);
    let typed = |class: &str, k: &str, v: Value| gate::props::property(class, k, &v).unwrap().1;
    let world = World::new();
    // the new place's template values: neither the class defaults nor the project's
    world.services.lock().unwrap().insert("Lighting.Atmosphere".into(), (None, [("Density".to_string(), typed("Atmosphere", "Density", json!(0.395))), ("Haze".to_string(), typed("Atmosphere", "Haze", json!(0)))].into()));
    world.services.lock().unwrap().insert("Lighting.Sky".into(), (None, [("SunAngularSize".to_string(), typed("Sky", "SunAngularSize", json!(21)))].into()));
    let r = rig_with(repo.clone(), world, "PC-A", 7, &["regen", "serviceProps"]);
    let live = |name: &str, k: &str| r.world.services.lock().unwrap().get(name).and_then(|(_, l)| l.get(k).cloned());

    // without the flag: not applied, every key named, with how a land takes them; those values
    // stay (the code went: ops apply one by one) and the land isn't recorded
    let (code, v, _) = gate_json(&r, &repo, &["land", "--init"]);
    assert_eq!(code, 2, "{v}");
    let failed = v["failed"].as_array().unwrap();
    let why = |path: &str| failed.iter().find(|x| x["path"] == path).and_then(|x| x["reason"].as_str()).unwrap_or_default().to_string();
    assert!(why("Lighting.Atmosphere").starts_with("Density, Haze are already set in Studio and gate didn't set them") && why("Lighting.Atmosphere").contains("with --take-values added to the same gate land command"), "{v}");
    assert!(why("Lighting.Sky").starts_with("SunAngularSize is already set in Studio") && why("Lighting.Sky").contains("with --take-values added to the same gate land command"), "{v}");
    assert_eq!(live("Lighting.Atmosphere", "Density"), Some(typed("Atmosphere", "Density", json!(0.395))));
    assert_eq!(src(&r, "ReplicatedStorage.TS.A").as_deref(), Some("return 'a'\n"), "the code's op applied");

    // the dry run with the flag lists what it would take over
    let (code, v, _) = gate_json(&r, &repo, &["land", "--init", "--dry-run", "--take-values"]);
    assert_eq!(code, 0, "{v}");
    let taken: Vec<&str> = v["taken"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    assert!(taken.iter().any(|t| t.starts_with("Lighting.Atmosphere ($properties Density, Haze: gate never set them here")), "{v}");
    assert!(taken.iter().any(|t| t.starts_with("Lighting.Sky ($properties SunAngularSize: ")), "{v}");
    assert_eq!(live("Lighting.Sky", "SunAngularSize"), Some(typed("Sky", "SunAngularSize", json!(21))), "a dry run writes nothing");

    // with the person's yes: taken over and stamped
    let (code, v, _) = gate_json(&r, &repo, &["land", "--init", "--take-values"]);
    assert_eq!((code, v["state"].as_str()), (0, Some("done")), "{v}");
    let taken: Vec<&str> = v["taken"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    assert!(taken.iter().any(|t| t.starts_with("Lighting.Atmosphere ($properties Density, Haze: ")) && taken.iter().any(|t| t.starts_with("Lighting.Sky ($properties SunAngularSize: ")), "{v}");
    assert_eq!(live("Lighting.Atmosphere", "Density"), Some(typed("Atmosphere", "Density", json!(0.3))));
    assert_eq!(live("Lighting.Atmosphere", "Haze"), Some(typed("Atmosphere", "Haze", json!(1))));
    assert_eq!(live("Lighting.Sky", "SunAngularSize"), Some(typed("Sky", "SunAngularSize", json!(11))));
    assert!(r.world.services.lock().unwrap()["Lighting.Sky"].0.as_deref().is_some_and(|s| s.contains("SunAngularSize")), "Sky carries GateProps");

    // from then on per key, flag or not: a person tunes Density live while main changes it
    // too, so the land refuses whole and the person's value stays
    r.world.services.lock().unwrap().get_mut("Lighting.Atmosphere").unwrap().1.insert("Density".into(), typed("Atmosphere", "Density", json!(0.5)));
    r.world.version.fetch_add(1, Ordering::SeqCst);
    let mut project: Value = serde_json::from_str(&std::fs::read_to_string(repo.join("default.project.json")).unwrap()).unwrap();
    project["tree"]["Lighting"]["Atmosphere"]["$properties"]["Density"] = json!(0.2);
    commit(&repo, "default.project.json", &project.to_string());
    let (code, v, _) = gate_json(&r, &repo, &["land", "--take-values"]);
    assert_eq!((code, v["state"].as_str()), (2, Some("refused")), "{v}");
    assert!(v["refused"].as_array().unwrap().iter().any(|x| x["path"] == "Lighting.Atmosphere" && x["reason"].as_str().unwrap().contains("Density edited in Studio and changed in the project")), "{v}");
    assert_eq!(v["taken"], json!([]), "refused whole: nothing taken over");
    assert_eq!(live("Lighting.Atmosphere", "Density"), Some(typed("Atmosphere", "Density", json!(0.5))), "the person's edit stays");
}

/// `--take-values` through a serve from before it took template instances' values (its hello
/// has no `features`): refused before the land asks anything else, so nothing is written.
#[test]
fn take_values_refuses_an_older_serve_before_writing() {
    let repo = project_repo(lighting_tree(json!({"ClockTime": 12})));
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let port = server.server_addr().to_ip().unwrap().port().to_string();
    let others = Arc::new(AtomicU32::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let handle = {
        let (others, stop) = (others.clone(), stop.clone());
        std::thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                let Ok(Some(req)) = server.recv_timeout(Duration::from_millis(50)) else { continue };
                let body = if req.url().starts_with("/gate/hello") {
                    json!({"gate": "1.9.0", "protocol": gate::PROTOCOL, "places": [3]})
                } else {
                    others.fetch_add(1, Ordering::SeqCst);
                    json!({"error": "the test serve answers only hello"})
                };
                let _ = req.respond(tiny_http::Response::from_string(body.to_string()));
            }
        })
    };
    let out = gate_cmd(&repo, &["land", "--init", "--take-values", "--json", "--port", &port]).output().unwrap();
    stop.store(true, Ordering::SeqCst);
    handle.join().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(1), "{stdout}");
    assert!(stdout.contains("older than gate land --take-values") && stdout.contains("Restart it once with this gate"), "{stdout}");
    assert_eq!(others.load(Ordering::SeqCst), 0, "only hello was asked: {stdout}");
}

#[test]
fn services_land_through_an_older_plugin_names_again() {
    let repo = project_repo(lighting_tree(json!({"ClockTime": 12})));
    let world = World::new();
    world.services.lock().unwrap().insert("Lighting".into(), (None, [("ClockTime".to_string(), tagged("ClockTime", json!(14.5)))].into()));
    // the shared place's Studio runs a Gate plugin from before serviceProps
    let old = rig_with(repo.clone(), world.clone(), "PC-A", 7, &["regen"]);
    let (code, v, _) = gate_json(&old, &repo, &["land", "--init", "--take-service-values"]);
    assert_eq!((code, v["state"].as_str()), (0, Some("done")), "{v}");
    let skipped = v["skipped"].as_array().unwrap();
    assert!(skipped.iter().any(|x| x.as_str().unwrap().starts_with("Lighting ($properties: the Gate plugin in this Studio is older than this gate; run gate plugin install") && x.as_str().unwrap().contains("gate land --again")), "{v}");
    assert_eq!(lighting(&old, "ClockTime"), Some(tagged("ClockTime", json!(14.5))), "nothing on the service");
    assert_eq!(src(&old, "ReplicatedStorage.TS.A").as_deref(), Some("return 'a'\n"), "the code landed");

    // the plugin updated (a serve whose Studio has serviceProps): a plain land of the same main
    // pushes nothing, which is why the words say --again; --again delivers ClockTime
    let new = rig_with(repo.clone(), world.clone(), "PC-A", 7, &["regen", "serviceProps"]);
    let (code, v, _) = gate_json(&new, &repo, &["land"]);
    assert_eq!((code, v["state"].as_str()), (0, Some("alreadyLanded")), "{v}");
    let (code, v, _) = gate_json(&new, &repo, &["land", "--again", "--take-service-values"]);
    assert_eq!((code, v["state"].as_str()), (0, Some("done")), "{v}");
    assert_eq!(lighting(&new, "ClockTime"), Some(tagged("ClockTime", json!(12))));
}

// ---------------------------------------------------------------------------------------------
// built units (design docs/design/built-units.md, B1): the land checks main's tree

/// A repo whose place declares unit `people`, built by tools/People.luau from out/A.luau, with
/// a record whose blob for out/A.luau is old (stale), committed on main.
fn stale_built_repo() -> PathBuf {
    built_repo(false)
}

/// The record for `people` with out/A.luau's blob `a` and tools/People.luau's `p`.
fn people_record(a: &str, p: &str) -> String {
    format!(r#"{{"version": 1, "steps": [{{"builder": "tools/People.luau"}}], "inputs": {{"out/A.luau": "{a}", "tools/People.luau": "{p}"}}, "commit": null, "dirty": false}}"#)
}

/// [`stale_built_repo`], or with a fresh record when `fresh`.
fn built_repo(fresh: bool) -> PathBuf {
    let repo = project_repo(json!({"gate": {"world": "world", "builds": {"people": {"builder": "tools/People.luau", "inputs": ["out/A.luau"]}}}}));
    let w = |rel: &str, text: &str| {
        let f = repo.join(rel);
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(f, text).unwrap();
    };
    w("tools/People.luau", "return function() end\n");
    w("world/units.json", r#"[{"id":"people","path":"Workspace.People","class":"Model"}]"#);
    g(&repo, &["add", "-A"]);
    g(&repo, &["commit", "-q", "-m", "builds"]);
    let blobs = g(&repo, &["rev-parse", "HEAD:tools/People.luau", "HEAD:out/A.luau"]);
    let (blob, a) = blobs.split_once('\n').unwrap();
    let a = if fresh { a.trim().to_string() } else { "0".repeat(40) };
    commit(&repo, "world/units/people.built.json", &people_record(&a, blob.trim()));
    repo
}

#[test]
fn land_refuses_a_stale_built_unit_and_writes_nothing() {
    let repo = stale_built_repo();
    let r = rig(repo.clone());
    let (code, v, _) = gate_json(&r, &repo, &["land", "--init"]);
    assert_eq!((code, v["state"].as_str()), (2, Some("refused")), "{v}");
    let e = v["error"].as_str().unwrap();
    assert!(e.contains("nothing written (code included)") && e.contains("(people)") && e.contains("--allow-stale <unit>"), "{e}");
    let u = &v["built"]["stale"][0];
    assert_eq!((u["id"].as_str(), u["state"].as_str(), u["changed"][0]["path"].as_str()), (Some("people"), Some("stale"), Some("out/A.luau")), "{v}");
    assert!(u["fix"].as_str().unwrap().starts_with("rebuild people in your copy"), "{v}");
    assert_eq!(landed(&repo), None);
    assert_eq!(r.jobs.load(Ordering::SeqCst), 0, "nothing pushed");
    assert!(src(&r, "ReplicatedStorage.TS.A").is_none());
    assert_eq!(r.world.attr(&gate::record::lease_attr(&repo_id(&repo))), None, "the lease is given back");
    // text mode lists the unit and its fix on stderr
    let out = gate_cmd(&repo, &["land", "--init", "--port", &r.port]).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("people (default.project.json): stale") && err.contains("fix: rebuild people"), "{err}");
}

/// A record gate world stamp wrote, fresh against main: the built check passes it and lists
/// it under built.stamped (this fixture has no unit file, so the world stage would refuse the
/// unit itself: --code-only keeps the land to the built check and the code; the same record
/// not stamped and stale refuses even a dry run, `land_dry_run_says_it_would_refuse_a_stale_unit`).
#[test]
fn land_passes_a_stamped_fresh_unit_and_lists_it() {
    let repo = built_repo(true);
    let rec = std::fs::read_to_string(repo.join("world/units/people.built.json")).unwrap();
    commit(&repo, "world/units/people.built.json", &rec.replace("\"dirty\": false}", "\"dirty\": false, \"stamped\": true}"));
    let main = g(&repo, &["rev-parse", "main"]);
    let r = rig(repo.clone());
    let (code, v, _) = gate_json(&r, &repo, &["land", "--init", "--code-only"]);
    assert_eq!((code, v["state"].as_str()), (0, Some("done")), "{v}");
    assert_eq!(landed(&repo).as_deref(), Some(main.as_str()));
    assert_eq!((v["built"]["stale"].clone(), v["built"]["stamped"].clone()), (json!([]), json!(["people"])), "{v}");
    assert!(!v["warnings"].to_string().contains("stale or never built"), "fresh: no --code-only warning {v}");
    assert!(v["warnings"].to_string().contains("1 built unit(s) of this place stand on a record gate world stamp wrote, not on a build (people)"), "{v}");
    // an input changed since the stamp: the warning says stale, never "count as fresh"
    commit(&repo, "out/A.luau", "return 'changed since the stamp'\n");
    let (code, v, _) = gate_json(&r, &repo, &["land", "--code-only", "--again"]);
    assert_eq!((code, v["built"]["stamped"].clone(), v["built"]["stale"][0]["id"].as_str()), (0, json!(["people"]), Some("people")), "{v}");
    let w = v["warnings"].to_string();
    assert!(w.contains("have a record gate world stamp wrote and are no longer fresh against it (people stale)") && !w.contains("count as fresh"), "{v}");
}

#[test]
fn land_dry_run_says_it_would_refuse_a_stale_unit() {
    let repo = stale_built_repo();
    let r = rig(repo.clone());
    let (code, v, _) = gate_json(&r, &repo, &["land", "--init", "--dry-run"]);
    assert_eq!(code, 2, "{v}");
    assert!(v["error"].as_str().unwrap().starts_with("dry run: a land would refuse: 1 built unit(s) (people)"), "{v}");
    assert_eq!((v["dryRun"].as_bool(), v["built"]["stale"][0]["id"].as_str()), (Some(true), Some("people")), "{v}");
    assert_eq!(landed(&repo), None);
}

#[test]
fn land_code_only_warns_of_stale_units_without_refusing() {
    let repo = stale_built_repo();
    let r = rig(repo.clone());
    let main = g(&repo, &["rev-parse", "main"]);
    let (code, v, _) = gate_json(&r, &repo, &["land", "--init", "--code-only"]);
    assert_eq!((code, v["state"].as_str()), (0, Some("done")), "{v}");
    assert_eq!(landed(&repo).as_deref(), Some(main.as_str()));
    assert!(v["warnings"].to_string().contains("--code-only: built unit(s) people are stale or never built"), "{v}");
    assert_eq!(v["built"]["stale"][0]["id"], "people", "{v}");
}

#[test]
fn land_warns_of_stale_units_in_other_places() {
    // this place declares no builds; another place of the repo has a stale one
    let repo = project_repo(json!({}));
    let w = |rel: &str, text: &str| {
        let f = repo.join(rel);
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(f, text).unwrap();
    };
    w("places/other/default.project.json", r#"{"name":"other","tree":{"$className":"DataModel"},"gate":{"world":"world","builds":{"hall":{"builder":"tools/Hall.luau"}}}}"#);
    w("places/other/world/units.json", r#"[{"id":"hall","path":"Workspace.Hall","class":"Model"}]"#);
    w("tools/Hall.luau", "return function() end\n");
    g(&repo, &["add", "-A"]);
    g(&repo, &["commit", "-q", "-m", "other place"]);
    let main = g(&repo, &["rev-parse", "main"]);
    let r = rig(repo.clone());
    let (code, v, _) = gate_json(&r, &repo, &["land", "--init"]);
    assert_eq!((code, v["state"].as_str()), (0, Some("done")), "{v}");
    assert_eq!(landed(&repo).as_deref(), Some(main.as_str()));
    assert_eq!(v["built"]["stale"], json!([]), "{v}");
    let other = &v["built"]["otherPlaces"][0];
    assert_eq!((other["project"].as_str(), other["units"][0]["id"].as_str(), other["units"][0]["state"].as_str()), (Some("places/other/default.project.json"), Some("hall"), Some("neverBuilt")), "{v}");
    assert!(other["units"][0]["fix"].as_str().unwrap().ends_with("gate world pull hall --project places/other/default.project.json"), "{v}");
    assert!(v["warnings"].to_string().contains("places/other/default.project.json has 1 built unit(s) stale or never built"), "{v}");
}

/// The land reads main's record, not the worktree's: a fixed record not yet committed doesn't
/// let a stale unit land.
#[test]
fn land_reads_mains_record_not_an_uncommitted_fix_in_the_worktree() {
    let repo = stale_built_repo();
    let blobs = g(&repo, &["rev-parse", "HEAD:tools/People.luau", "HEAD:out/A.luau"]);
    let (p, a) = blobs.split_once('\n').unwrap();
    std::fs::write(repo.join("world/units/people.built.json"), people_record(a.trim(), p.trim())).unwrap();
    let r = rig(repo.clone());
    let (code, v, _) = gate_json(&r, &repo, &["land", "--init"]);
    assert_eq!((code, v["state"].as_str(), v["built"]["stale"][0]["id"].as_str()), (2, Some("refused"), Some("people")), "{v}");
    assert_eq!(landed(&repo), None);
}

/// A build declaration of this place that can't be checked: exit 1 with built.error, before a
/// wrong --allow-stale name, said as a dry run in one; --code-only only warns and lands (D14).
#[test]
fn land_of_a_place_whose_builds_cant_be_checked() {
    let repo = project_repo(json!({"gate": {"world": "world", "builds": {"people": {"builder": "tools/Gone.luau"}}}}));
    commit(&repo, "world/units.json", r#"[{"id":"people","path":"Workspace.People","class":"Model"}]"#);
    let main = g(&repo, &["rev-parse", "main"]);
    let r = rig(repo.clone());
    let (code, v, _) = gate_json(&r, &repo, &["land", "--init", "--dry-run", "--allow-stale", "nobody"]);
    assert_eq!(code, 1, "{v}");
    let e = v["error"].as_str().unwrap();
    assert!(e.starts_with("dry run: the built units of default.project.json") && e.contains("tools/Gone.luau") && !e.contains("--allow-stale nobody"), "{e}");
    assert!(v["warnings"].is_array(), "{v}");
    let (code, v, _) = gate_json(&r, &repo, &["land", "--init"]);
    assert_eq!(code, 1, "{v}");
    assert!(v["built"]["error"].as_str().unwrap().contains("builder tools/Gone.luau isn't a file here"), "{v}");
    assert_eq!(landed(&repo), None);
    let (code, v, _) = gate_json(&r, &repo, &["land", "--init", "--code-only"]);
    assert_eq!((code, v["state"].as_str()), (0, Some("done")), "{v}");
    assert_eq!(landed(&repo).as_deref(), Some(main.as_str()));
    assert!(v["warnings"].to_string().contains("--code-only: the built units of default.project.json"), "{v}");
}

/// Another place whose builds can't be checked only warns, and is listed under otherPlaces with
/// its error.
#[test]
fn land_warns_of_another_place_whose_builds_cant_be_checked() {
    let repo = project_repo(json!({}));
    let w = |rel: &str, text: &str| {
        let f = repo.join(rel);
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(f, text).unwrap();
    };
    w("places/other/default.project.json", r#"{"name":"other","tree":{"$className":"DataModel"},"gate":{"world":"world","builds":{"hall":{"builder":"tools/Hall.luau","sets":["nope"]}}}}"#);
    w("places/other/world/units.json", r#"[{"id":"hall","path":"Workspace.Hall","class":"Model"}]"#);
    w("tools/Hall.luau", "return function() end\n");
    g(&repo, &["add", "-A"]);
    g(&repo, &["commit", "-q", "-m", "other place"]);
    let r = rig(repo.clone());
    let (code, v, _) = gate_json(&r, &repo, &["land", "--init"]);
    assert_eq!((code, v["state"].as_str()), (0, Some("done")), "{v}");
    let other = &v["built"]["otherPlaces"][0];
    assert_eq!((other["project"].as_str(), other["units"].clone()), (Some("places/other/default.project.json"), json!([])), "{v}");
    assert!(other["error"].as_str().unwrap().contains("\"nope\""), "{v}");
    assert!(v["warnings"].to_string().contains("its built units can't be checked"), "{v}");
}

/// --partial and --force are about other refusals: a stale unit still refuses the land.
#[test]
fn land_partial_and_force_dont_override_a_stale_unit() {
    let repo = stale_built_repo();
    let r = rig(repo.clone());
    for flag in ["--partial", "--force"] {
        let (code, v, _) = gate_json(&r, &repo, &["land", "--init", flag]);
        assert_eq!((code, v["state"].as_str(), v["built"]["stale"][0]["id"].as_str()), (2, Some("refused"), Some("people")), "{flag}: {v}");
    }
    assert_eq!(landed(&repo), None);
}

#[test]
fn workflow_offline_reports_choice_and_rejects_invalid_settings() {
    for (config, mode, can_land) in [
        (json!({}), "unset", Value::Null),
        (json!({"workflow":"solo"}), "solo", json!(true)),
        (json!({"workflow":"team","landBranch":"dev"}), "team", json!(false)),
    ] {
        let repo = project_repo(json!({"gate": config}));
        let out = gate_cmd(&repo, &["workflow","--json"]).output().unwrap();
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert!(out.status.success(), "{v}");
        assert_eq!(v["workflow"], mode);
        assert_eq!(v["agentCanLand"], can_land);
        assert_eq!(v["currentBranch"], "main");
        assert_eq!(v["landBranch"], if mode == "team" { "dev" } else { "main" });
        assert_eq!(v["requireCopy"], mode != "unset");
        assert_eq!(v["registeredCopies"], json!([]));
    }
    for config in [json!({"workflow":"teams"}), json!({"workflow":"team","requireCopy":false})] {
        let repo = project_repo(json!({"gate":config}));
        assert!(!gate_cmd(&repo, &["workflow","--json"]).output().unwrap().status.success());
    }
}

#[test]
fn workflow_team_requires_owner_and_pinned_branch_while_solo_can_land() {
    for mode in ["team","solo"] {
        let repo = project_repo(json!({"gate":{"workflow":mode}}));
        let r = rig(repo.clone());
        assert_eq!(gate_json(&r, &repo, &["push","--shared","--force"]).0, 2);
        let mut args = vec!["land","--init"];
        if mode == "team" {
            let (code,v,_) = gate_json(&r, &repo, &["land","--force","--init"]);
            assert_eq!(code, 2, "{v}");
            assert!(v["error"].as_str().unwrap().contains("--integration-owner"));
            assert_eq!(gate_json(&r, &repo, &["land","--branch","other","--integration-owner"]).0, 2);
            args.push("--integration-owner");
        }
        assert_eq!(r.jobs.load(Ordering::SeqCst), 0);
        let (code,v,_) = gate_json(&r, &repo, &args);
        assert_eq!(code, 0, "{v}");
    }
}

//! Protocol 5 end to end: a real `serve` on 127.0.0.1:0 with the copy supervisor, fake plugin
//! clients over HTTP, and `examples/gate-fake-studio.rs` standing in for Studio (never real
//! Studio, never a window: the fake is windowless and starts on a private desktop). Uses a
//! temporary home, never ~/.gate.
//! Tests that start a hidden Studio run only on Windows (gate starts them only there); the
//! rest run everywhere, so their Windows-only helpers go unused elsewhere.
#![cfg_attr(not(windows), allow(dead_code, unused_imports))]

use gate::copies::{CopyEntry, Copies};
use gate::mirror::Mirror;
use gate::runner::Budget;
use gate::server::{serve, Gate, Served};
use gate::studios::{Config, Studios};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const TEST_DESKTOP: &str = "gate-p5-test";
static N: AtomicU32 = AtomicU32::new(0);

fn fake_studio() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    let fake = exe.parent().unwrap().parent().unwrap().join("examples").join(format!("gate-fake-studio{}", std::env::consts::EXE_SUFFIX));
    assert!(fake.is_file(), "{} is missing: run plain `cargo test` (it builds examples)", fake.display());
    fake
}

fn temp_home(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("gate-p5-{name}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    // canonical, as git and gate report paths
    gate::server::canonical(&d).unwrap()
}

/// A worktree (git repo) with a project for place 1 holding one script.
fn worktree(home: &Path) -> (PathBuf, PathBuf) {
    let wt = home.join("wt");
    std::fs::create_dir_all(wt.join("out")).unwrap();
    let git = |args: &[&str]| {
        let ok = std::process::Command::new("git").args(args).current_dir(&wt).output().unwrap().status.success();
        assert!(ok, "git {args:?}");
    };
    git(&["init", "-q"]);
    git(&["config", "user.name", "test"]);
    git(&["config", "user.email", "test@localhost"]);
    let project = wt.join("default.project.json");
    std::fs::write(
        &project,
        r#"{"name":"t","servePlaceIds":[1],"tree":{"$className":"DataModel","ReplicatedStorage":{"$className":"ReplicatedStorage","TS":{"$path":"out"}}}}"#,
    )
    .unwrap();
    std::fs::write(wt.join("out/A.luau"), "return 'a'\n").unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "init"]);
    let (top, _) = gate::copies::worktree_of(&wt);
    (top.unwrap(), project)
}

/// Registers copy `id` of place 1, with an (empty) file the fake never reads.
fn register(c: &Copies, id: &str, worktree: Option<&Path>, project: Option<&Path>) -> CopyEntry {
    let file = c.file(id);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, b"").unwrap();
    let e: CopyEntry = serde_json::from_value(json!({
        "id": id, "file": file, "sourcePlace": 1, "version": 7, "base": "00", "worktree": worktree,
        "commit": null, "created": "2026-12-03T00:00:00Z", "project": project,
    }))
    .unwrap();
    let e2 = e.clone();
    c.update(move |reg| {
        reg.copies.push(e2);
        Ok(())
    })
    .unwrap();
    e
}

struct Running {
    base: String,
    port: u16,
    home: PathBuf,
    mirror: PathBuf,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        let _ = std::fs::remove_dir_all(&self.home);
    }
}

/// Serve with the copy supervisor (`with_copies`) and short timings, a mirror, and `project`
/// served for place 1.
fn start(home: &Path, project: Option<&Path>, with_copies: bool, tweak: impl FnOnce(&mut Config)) -> Running {
    gate::set_time_scale(scale());
    let mirror_dir = home.join("mirror");
    let mirror = Mirror::new(&mirror_dir);
    mirror.ensure_repo().unwrap();
    mirror.git(&["config", "user.name", "test"]).unwrap();
    mirror.git(&["config", "user.email", "test@localhost"]).unwrap();
    let served = project.map(|p| vec![Served { project: p.to_path_buf(), places: vec![1] }]).unwrap_or_default();
    let mut g = Gate::new(Some(mirror), served, vec![1], Duration::from_millis(100), false);
    if with_copies {
        let budget = Budget { min_free_after_launch_mb: 0, launch_estimate_mb: 0, ..Budget::default() };
        let mut cfg = Config::new(budget, Arc::new(|| Ok(64 * 1024)));
        #[cfg(target_os = "macos")]
        gate::runner::set_holder_exe(env!("CARGO_BIN_EXE_gate"));
        cfg.exe = Some(fake_studio());
        cfg.desktop = TEST_DESKTOP.into();
        cfg.watchdog_every = Duration::from_millis(100);
        cfg.log_dir = Some(home.join("logs"));
        tweak(&mut cfg);
        g.studios = Some(Arc::new(Studios::new(Copies::new(&home.join(".gate")), cfg)));
    }
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let addr = server.server_addr().to_ip().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let s2 = stop.clone();
    let gate = Arc::new(Mutex::new(g));
    let handle = std::thread::spawn(move || serve(server, gate, s2));
    Running { base: format!("http://{addr}"), port: addr.port(), home: home.to_path_buf(), mirror: mirror_dir, stop, handle: Some(handle) }
}

fn post(base: &str, path: &str, body: Value) -> (u16, Value) {
    match ureq::post(&format!("{base}{path}")).timeout(Duration::from_secs(60)).send_json(body) {
        Ok(resp) => (resp.status(), resp.into_json().unwrap()),
        Err(ureq::Error::Status(code, resp)) => (code, resp.into_json().unwrap()),
        Err(e) => panic!("{e}"),
    }
}

fn get(base: &str, path: &str) -> Value {
    match ureq::get(&format!("{base}{path}")).call() {
        Ok(resp) => resp.into_json().unwrap(),
        Err(ureq::Error::Status(_, resp)) => resp.into_json().unwrap(),
        Err(e) => panic!("{e}"),
    }
}

fn begin(r: &Running, place: u64, copy: Option<Value>, client: &str) -> (u16, Value) {
    let mut b = json!({"protocol": gate::PROTOCOL, "placeId": place, "placeName": "P", "client": client});
    if let Some(c) = copy {
        b["copy"] = c;
    }
    post(&r.base, "/gate/begin", b)
}

/// Begins and finishes the first upload (no scripts); returns the session.
fn connect(r: &Running, place: u64, copy: Option<Value>, client: &str) -> String {
    let (code, v) = begin(r, place, copy, client);
    assert_eq!(code, 200, "{v}");
    let s = v["session"].as_str().unwrap().to_string();
    let (code, v) = post(&r.base, "/gate/scripts", json!({"session": s, "scripts": [], "initialDone": true}));
    assert_eq!(code, 200, "{v}");
    s
}

fn copy_of<'a>(list: &'a Value, id: &str) -> &'a Value {
    list["copies"].as_array().unwrap().iter().find(|c| c["id"] == id).unwrap_or_else(|| panic!("no {id} in {list}"))
}

/// How much longer than on a quiet PC this test file may wait (`GATE_TIME_SCALE`, default 10
/// here): upper bounds only, so a busy PC makes the tests slower, never failing.
fn scale() -> f64 {
    std::env::var("GATE_TIME_SCALE").ok().and_then(|v| v.parse::<f64>().ok()).filter(|v| v.is_finite()).unwrap_or(10.0).clamp(1.0, 1000.0)
}

fn wait_until(what: &str, timeout: Duration, mut f: impl FnMut() -> bool) {
    let timeout = timeout.mul_f64(scale());
    let t = Instant::now();
    while !f() {
        assert!(t.elapsed() < timeout, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// A fake Gate plugin: polls the outbox (the heartbeat) and applies every op as ok. It counts
/// any outbox answer that isn't a job or nothing (`others`): serve sends no `quit` any more.
struct Plugin {
    stop: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    jobs: Arc<AtomicUsize>,
    others: Arc<AtomicUsize>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Plugin {
    fn run(base: &str, session: &str) -> Plugin {
        let (stop, paused) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
        let (jobs, others) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let (base, session) = (base.to_string(), session.to_string());
        let (st, pa, jo, ot) = (stop.clone(), paused.clone(), jobs.clone(), others.clone());
        let handle = std::thread::spawn(move || {
            let mut attrs: std::collections::BTreeMap<String, String> = Default::default();
            while !st.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(50));
                if pa.load(Ordering::SeqCst) {
                    continue;
                }
                let out = get(&base, &format!("/gate/outbox?session={session}"));
                if out.get("op").is_some() {
                    ot.fetch_add(1, Ordering::SeqCst);
                    continue;
                }
                let Some(job) = out["job"].as_u64() else { continue };
                if out["record"] == true {
                    // the landed record (protocol 6), kept just well enough for one land at a time
                    let results: Vec<Value> = out["ops"].as_array().unwrap().iter().map(|op| record_op(&mut attrs, op)).collect();
                    post(&base, "/gate/applied", json!({"session": session, "job": job, "results": results}));
                    continue;
                }
                let results: Vec<Value> = out["ops"].as_array().unwrap().iter().map(|_| json!({"ok": true})).collect();
                post(&base, "/gate/applied", json!({"session": session, "job": job, "results": results}));
                jo.fetch_add(1, Ordering::SeqCst);
            }
        });
        Plugin { stop, paused, jobs, others, handle: Some(handle) }
    }
}

/// One record op against `attrs`, without leases from anyone else (tests/land.rs has the full fake).
fn record_op(attrs: &mut std::collections::BTreeMap<String, String>, op: &Value) -> Value {
    let name = op["name"].as_str().unwrap_or("").to_string();
    match op["op"].as_str().unwrap_or("") {
        "landRead" => {
            let values: serde_json::Map<String, Value> =
                op["names"].as_array().unwrap().iter().filter_map(|n| n.as_str()).filter_map(|n| attrs.get(n).map(|v| (n.to_string(), json!(v)))).collect();
            json!({"ok": true, "values": values})
        }
        "landLease" => {
            let text = json!({"holder": op["holder"], "landId": op["landId"], "until": 1e12}).to_string();
            attrs.insert(name, text.clone());
            json!({"ok": true, "value": text})
        }
        "landRelease" => {
            attrs.remove(&name);
            json!({"ok": true})
        }
        "landRecord" => {
            let text = op["value"].to_string();
            attrs.insert(name, text.clone());
            json!({"ok": true, "value": text})
        }
        _ => json!({"ok": false, "reason": "unknown"}),
    }
}

impl Drop for Plugin {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn branches(mirror: &Path) -> String {
    Mirror::new(mirror).git(&["branch", "--list"]).unwrap_or_default()
}

#[test]
fn copy_begin_is_checked_and_never_reaches_the_mirror() {
    let home = temp_home("begin");
    let c = Copies::new(&home.join(".gate"));
    register(&c, "a", None, None);
    let r = start(&home, None, true, |_| {});

    // PlaceId 0 without a marker: an unpublished place
    let (code, v) = begin(&r, 0, None, "x");
    assert_eq!(code, 409, "{v}");
    assert!(v["error"].as_str().unwrap().contains("isn't published"), "{v}");
    // a real place carrying the marker: a copy pretending to be the place, or published over it
    let (code, v) = begin(&r, 1, Some(json!({"id": "a", "sourcePlace": 1})), "x");
    assert_eq!(code, 409, "{v}");
    let e = v["error"].as_str().unwrap();
    assert!(e.contains("GateCopy") && e.contains("remove") && e.contains("Never publish"), "{v}");
    // a marker gate didn't make
    let (code, v) = begin(&r, 0, Some(json!({"id": "ghost", "sourcePlace": 1})), "x");
    assert_eq!(code, 409, "{v}");
    assert!(v["error"].as_str().unwrap().contains("didn't make"), "{v}");
    // the marker names another source place than the registry
    let (code, v) = begin(&r, 0, Some(json!({"id": "a", "sourcePlace": 2})), "x");
    assert_eq!(code, 409, "{v}");
    assert!(v["error"].as_str().unwrap().contains("of place 1"), "{v}");

    // a good copy begin; serve holds no Studio for it (opened by hand), so held is false
    let (code, v) = begin(&r, 0, Some(json!({"id": "a", "sourcePlace": 1})), "x");
    assert_eq!((code, v["target"].as_str(), v["held"].as_bool()), (200, Some("copy:a"), Some(false)), "{v}");
    // a second Studio as the same copy is refused while the first is live; the same plugin may begin again
    let (code, v) = begin(&r, 0, Some(json!({"id": "a", "sourcePlace": 1})), "y");
    assert_eq!(code, 409, "{v}");
    assert!(v["error"].as_str().unwrap().contains("one Studio per copy"), "{v}");
    let s = connect(&r, 0, Some(json!({"id": "a", "sourcePlace": 1})), "x");

    // the copy uploads scripts and edits them: nothing is committed to the mirror
    let script = |src: &str| {
        json!({"id": 5, "chain": [{"id": 1, "name": "ReplicatedStorage", "class": "ReplicatedStorage"},
                                  {"id": 5, "name": "M", "class": "ModuleScript"}], "source": src})
    };
    post(&r.base, "/gate/scripts", json!({"session": s, "scripts": [script("return 1\n")]}));
    post(&r.base, "/gate/scripts", json!({"session": s, "scripts": [script("return 2\n")]}));
    std::thread::sleep(Duration::from_millis(600)); // well past quiet (100 ms) and max wait
    let st = get(&r.base, "/gate/status");
    assert_eq!(st["commits"], 0, "{st}");
    assert!(!branches(&r.mirror).contains("studio/"), "{}", branches(&r.mirror));
    let a = copy_of(&st, "a");
    assert_eq!((a["session"]["connected"].as_bool(), a["session"]["scripts"].as_u64()), (Some(true), Some(1)), "{st}");
    assert!(st["places"].as_array().unwrap().iter().all(|p| p["placeId"] != 0), "a copy isn't a place: {st}");

    // a serve without the copy supervisor refuses copies
    let home2 = temp_home("nocopies");
    let r2 = start(&home2, None, false, |_| {});
    let (code, v) = begin(&r2, 0, Some(json!({"id": "a", "sourcePlace": 1})), "x");
    assert_eq!(code, 409, "{v}");
    assert!(v["error"].as_str().unwrap().contains("runs no copies"), "{v}");
}

/// Runs the gate CLI in `cwd` against serve `r`, with `r`'s temp home.
fn cli(r: &Running, cwd: &Path, args: &[&str]) -> (i32, Value, String) {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_gate"))
        .args(args)
        .args(["--json", "--port", &r.port.to_string()])
        .current_dir(cwd)
        .env("USERPROFILE", &r.home)
        .env("HOME", &r.home)
        .env_remove("ROBLOX_API_KEY")
        .env("GATE_LAND_SETTLE_MS", "0")
        .env("GATE_LAND_REGEN_WAIT_MS", "0")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    // clap usage errors (exit 2) print no JSON
    let v: Value = if text.trim().is_empty() { Value::Null } else { serde_json::from_str(text.trim()).unwrap_or_else(|_| panic!("not one JSON object: {text:?}")) };
    (out.status.code().unwrap(), v, String::from_utf8_lossy(&out.stderr).to_string())
}

#[test]
fn pushes_go_to_the_worktrees_copy_and_shared_only_when_asked() {
    let home = temp_home("route");
    let (wt, project) = worktree(&home);
    let c = Copies::new(&home.join(".gate"));
    register(&c, "a", Some(&wt), None);
    let r = start(&home, Some(&project), true, |_| {});
    let pf = project.to_string_lossy().to_string();

    let shared = Plugin::run(&r.base, &connect(&r, 1, None, "shared"));
    // pushing into a copy with no Studio says how to start one
    let (code, v) = post(&r.base, "/gate/push", json!({"project": pf, "copy": "a"}));
    assert_eq!(code, 409, "{v}");
    assert!(v["error"].as_str().unwrap().contains("gate studio up a"), "{v}");
    let copy = Plugin::run(&r.base, &connect(&r, 0, Some(json!({"id": "a", "sourcePlace": 1})), "copy"));

    // over HTTP: copy names the target
    let (code, v) = post(&r.base, "/gate/push", json!({"project": pf, "copy": "a"}));
    assert_eq!(code, 200, "{v}");
    assert_eq!((v["target"].as_str(), v["copy"].as_str(), &v["placeId"]), (Some("copy:a"), Some("a"), &Value::Null), "{v}");
    wait_until("the copy took the push", Duration::from_secs(10), || copy.jobs.load(Ordering::SeqCst) == 1);
    assert_eq!(shared.jobs.load(Ordering::SeqCst), 0, "a copy push reached the shared place");

    // the CLI from the worktree goes into its copy by default (subfolders too)
    let (code, v, _) = cli(&r, &wt.join("out"), &["push", "--project", &pf]);
    assert_eq!(code, 0, "{v}");
    assert_eq!((v["target"].as_str(), &v["warnings"]), (Some("copy:a"), &json!([])), "a copy push never warns: {v}");
    assert_eq!((copy.jobs.load(Ordering::SeqCst), shared.jobs.load(Ordering::SeqCst)), (2, 0));
    let (code, v, _) = cli(&r, &wt, &["push", "--dry-run"]);
    assert_eq!((code, v["target"].as_str(), v["dryRun"].as_bool()), (0, Some("copy:a"), Some(true)), "{v}");

    // --shared goes into the real place, with the land warning
    let (code, v, _) = cli(&r, &wt, &["push", "--shared"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!((v["target"].as_str(), v["placeId"].as_u64()), (Some("place:1"), Some(1)), "{v}");
    assert!(v["warnings"][0].as_str().unwrap().contains("copy a"), "{v}");
    assert_eq!((copy.jobs.load(Ordering::SeqCst), shared.jobs.load(Ordering::SeqCst)), (2, 1));
    // --place implies the shared place
    let (code, v, _) = cli(&r, &wt, &["push", "--place", "1", "--dry-run"]);
    assert_eq!((code, v["target"].as_str()), (0, Some("place:1")), "{v}");

    // outside the worktree: the shared place, no warning
    let (code, v, _) = cli(&r, &home, &["push", "--project", &pf, "--dry-run"]);
    assert_eq!((code, v["target"].as_str(), &v["warnings"]), (0, Some("place:1"), &json!([])), "{v}");
    // --copy names one explicitly; an unknown one is exit 1
    let (code, v, _) = cli(&r, &home, &["push", "--project", &pf, "--copy", "a", "--dry-run"]);
    assert_eq!((code, v["target"].as_str()), (0, Some("copy:a")), "{v}");
    let (code, v, _) = cli(&r, &wt, &["push", "--copy", "nope"]);
    assert_eq!(code, 1, "{v}");
    assert!(v["error"].as_str().unwrap().contains("gate studio up nope"), "{v}");
    let (code, v, _) = cli(&r, &wt, &["push", "--copy", "a", "--shared"]);
    assert_eq!(code, 2, "clap refuses the pair: {v}");

    // a project for another place can't go into the copy
    let other = wt.join("other.project.json");
    std::fs::write(&other, r#"{"name":"o","servePlaceIds":[2],"tree":{"$className":"DataModel"}}"#).unwrap();
    let (code, v) = post(&r.base, "/gate/push", json!({"project": other.to_string_lossy(), "copy": "a"}));
    assert_eq!(code, 400, "{v}");
    assert!(v["error"].as_str().unwrap().contains("copy of place 1"), "{v}");

    // status shows each target's last push
    let st = get(&r.base, "/gate/status");
    assert_eq!(copy_of(&st, "a")["push"]["target"], "copy:a", "{st}");
    assert_eq!(st["places"][0]["push"]["target"], "place:1", "{st}");
    drop((copy, shared));
}

#[test]
fn workflow_filters_registrations_and_serve_rejects_an_unacknowledged_land() {
    let home = temp_home("workflow");
    let (wt, project) = worktree(&home);
    let other = wt.join("other.project.json");
    std::fs::copy(&project, &other).unwrap();
    let mut v: Value = serde_json::from_slice(&std::fs::read(&project).unwrap()).unwrap();
    v["gate"] = json!({"workflow":"team"});
    std::fs::write(&project, v.to_string()).unwrap();
    let copies = Copies::new(&home.join(".gate"));
    register(&copies, "mine", Some(&wt), Some(&project));
    register(&copies, "other", Some(&wt), Some(&other));
    register(&copies, "elsewhere", Some(&home), Some(&project));
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_gate")).current_dir(&wt)
        .env("USERPROFILE", &home).env("HOME", &home).args(["workflow","--json"]).output().unwrap();
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["registeredCopies"], json!([{"id":"mine","sourcePlace":1}]), "{report}");
    let r = start(&home, Some(&project), true, |_| {});
    let shared = Plugin::run(&r.base, &connect(&r, 1, None, "shared"));
    let (code, v) = post(&r.base, "/gate/push", json!({"project":other, "place":1,
        "land":{"repoId":"test","sha":"a".repeat(40),"branch":"main"}}));
    assert_eq!(code, 409, "{v}");
    assert!(v["error"].as_str().unwrap().contains("integration-owner"), "{v}");
    assert_eq!(shared.jobs.load(Ordering::SeqCst), 0);
}

#[test]
fn copy_policy_checks_the_served_project_even_when_another_project_omits_it() {
    let home = temp_home("copy-policy");
    let (wt, project) = worktree(&home);
    let other = wt.join("other.project.json");
    std::fs::copy(&project, &other).unwrap();
    let mut v: Value = serde_json::from_slice(&std::fs::read(&project).unwrap()).unwrap();
    v["gate"] = json!({"requireCopy": true, "landBranch": "review"});
    std::fs::write(&project, v.to_string()).unwrap();
    register(&Copies::new(&home.join(".gate")), "safe", Some(&wt), None);
    let r = start(&home, Some(&project), true, |_| {});
    let shared = Plugin::run(&r.base, &connect(&r, 1, None, "shared"));
    let copy = Plugin::run(&r.base, &connect(&r, 0, Some(json!({"id":"safe","sourcePlace":1})), "copy"));
    let (code, v, _) = cli(&r, &wt, &["push"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["target"], "copy:safe");
    let (code, v) = post(&r.base, "/gate/push", json!({"project":other,"place":1,"force":true}));
    assert_eq!(code, 409, "{v}");
    assert!(v["error"].as_str().unwrap().contains("gate.requireCopy"), "{v}");
    assert_eq!(shared.jobs.load(Ordering::SeqCst), 0);
    drop((copy, shared));
}

#[test]
fn copy_pushes_take_service_keys_over_and_the_shared_place_keeps_its_own() {
    let home = temp_home("svc");
    let (wt, project) = worktree(&home);
    std::fs::write(
        &project,
        r#"{"name":"t","servePlaceIds":[1],"tree":{"$className":"DataModel","Lighting":{"$className":"Lighting","$properties":{"ClockTime":12}},"ReplicatedStorage":{"$className":"ReplicatedStorage","TS":{"$path":"out"}}}}"#,
    )
    .unwrap();
    let c = Copies::new(&home.join(".gate"));
    register(&c, "a", Some(&wt), None);
    let r = start(&home, Some(&project), true, |_| {});
    let pf = project.to_string_lossy().to_string();
    let features = json!(["serviceProps"]);
    let session = |copy: Option<Value>, client: &str| {
        let mut b = json!({"protocol": gate::PROTOCOL, "placeId": if copy.is_some() { 0 } else { 1 }, "placeName": "P", "client": client, "features": features});
        if let Some(c) = copy {
            b["copy"] = c;
        }
        let (code, v) = post(&r.base, "/gate/begin", b);
        assert_eq!(code, 200, "{v}");
        let s = v["session"].as_str().unwrap().to_string();
        post(&r.base, "/gate/scripts", json!({"session": s, "scripts": [], "initialDone": true}));
        s
    };
    let _shared = session(None, "shared");
    let _copy = session(Some(json!({"id": "a", "sourcePlace": 1})), "copy");
    let props = |v: &Value| v["plan"].as_array().unwrap().iter().any(|o| o["op"] == "props" && o["path"] == "Lighting");

    // the agent's own copy: gate takes ClockTime over, whatever the copy held
    let (code, v) = post(&r.base, "/gate/push", json!({"project": pf, "copy": "a", "dryRun": true}));
    assert_eq!((code, &v["refused"]), (200, &json!([])), "{v}");
    assert!(props(&v), "{v}");
    // the shared place: left alone, naming the key, until --adopt
    let (code, v) = post(&r.base, "/gate/push", json!({"project": pf, "dryRun": true}));
    assert_eq!(code, 200, "{v}");
    assert!(!props(&v) && v["refused"] == json!([]) && v["skipped"][0].as_str().unwrap().starts_with("Lighting ($properties ClockTime: "), "{v}");
    let (code, v) = post(&r.base, "/gate/push", json!({"project": pf, "dryRun": true, "adopt": true}));
    assert_eq!((code, &v["refused"]), (200, &json!([])), "{v}");
    assert!(props(&v), "{v}");
}

#[test]
#[cfg(any(windows, target_os = "macos"))] // starts hidden Studios
fn copy_studios_boot_get_their_project_go_stuck_and_stop_at_once() {
    let home = temp_home("life");
    let (wt, project) = worktree(&home);
    let c = Copies::new(&home.join(".gate"));
    register(&c, "boot", None, None);
    register(&c, "live", Some(&wt), Some(&project));
    register(&c, "quiet", None, None);
    std::fs::create_dir_all(home.join("logs")).unwrap();
    let r = start(&home, Some(&project), true, |cfg| {
        cfg.boot_timeout = Duration::from_secs(3);
        cfg.stuck_after = Duration::from_secs(1);
    });
    let list = || get(&r.base, "/gate/copies");
    let up = |id: &str| {
        let (code, v) = post(&r.base, "/gate/studio/up", json!({"id": id}));
        assert_eq!(code, 200, "{v}");
        v
    };
    let down = |id: &str| {
        let mut v = post(&r.base, "/gate/studio/down", json!({"id": id})).1;
        assert_eq!(v.as_object_mut().unwrap().remove("recoveryMoved"), Some(Value::Null), "the fake leaves no auto-recovery files");
        v
    };
    let marker = |id: &str| Some(json!({"id": id, "sourcePlace": 1}));

    // boot timeout: the plugin never begins, so the job is killed and the log's tail reported
    let v = up("boot");
    assert_eq!(v["state"], "booting");
    let boot_pid = v["pid"].as_u64().unwrap() as u32;
    let fake_runs = |pid: u32| gate::runner::list_processes_named(&format!("gate-fake-studio{}", std::env::consts::EXE_SUFFIX)).unwrap().iter().any(|(p, _)| *p == pid);
    assert!(fake_runs(boot_pid), "the check below sees a running fake");
    let lines: String = (0..20).map(|i| format!("log line {i}\n")).collect();
    std::fs::write(home.join("logs").join("studio_x_last.log"), lines).unwrap();
    // an older plugin in it begins and is refused: nobody sees that in a hidden Studio, so the
    // boot timeout says it
    let (code, v) = post(&r.base, "/gate/begin", json!({"protocol": 5, "placeId": 0, "client": "boot", "copy": marker("boot")}));
    assert_eq!(code, 400, "{v}");

    // a copy that boots: push waits (retry) while booting, then begin flips it to up
    let v = up("live");
    assert_eq!(v["project"].as_str().map(PathBuf::from), Some(project.clone()), "{v}");
    let pf = project.to_string_lossy().to_string();
    let (code, v) = post(&r.base, "/gate/push", json!({"project": pf, "copy": "live"}));
    assert_eq!((code, v["retry"].as_bool()), (409, Some(true)), "{v}");
    // how long the client asks again: two starts at the hard limit, and then some
    assert!(v["waitSecs"].as_u64() >= Some(2 * 180), "{v}");
    let (code, v) = begin(&r, 0, marker("live"), "live");
    assert_eq!((code, v["held"].as_bool()), (200, Some(true)), "{v}");
    let s = v["session"].as_str().unwrap().to_string();
    let l = list();
    assert_eq!(copy_of(&l, "live")["state"], "up", "{l}");
    assert!(copy_of(&l, "live")["bootMs"].is_u64(), "{l}");
    // first upload done: serve pushes the copy's project into it by itself
    let plugin = Plugin::run(&r.base, &s);
    post(&r.base, "/gate/scripts", json!({"session": s, "scripts": [], "initialDone": true}));
    wait_until("the first push", Duration::from_secs(15), || plugin.jobs.load(Ordering::SeqCst) == 1);
    wait_until("firstPush recorded", Duration::from_secs(5), || copy_of(&list(), "live")["firstPush"]["state"] == "pushed");
    let st = get(&r.base, "/gate/status");
    assert_eq!(copy_of(&st, "live")["push"]["target"], "copy:live", "{st}");
    assert!(copy_of(&st, "live")["push"]["ops"].as_u64().unwrap() >= 1, "{st}");

    wait_until("the boot timeout", Duration::from_secs(10), || copy_of(&list(), "boot")["state"] == "down");
    let l = list();
    let k = copy_of(&l, "boot")["lastKill"].as_str().unwrap().to_string();
    assert!(k.contains("boot timeout") && k.contains("log line 19") && k.contains("log line 5") && !k.contains("log line 4
"), "{k}");
    assert!(k.contains("refused") && k.contains("protocol 5") && k.contains("gate plugin install"), "{k}");
    assert!(!fake_runs(boot_pid));
    // the live copy kept its heartbeat, so it isn't stuck
    assert_eq!(copy_of(&l, "live")["state"], "up", "{l}");

    // stuck: the plugin goes quiet while Studio lives; heard again, it's up
    up("quiet");
    let q = Plugin::run(&r.base, &connect(&r, 0, marker("quiet"), "quiet"));
    q.paused.store(true, Ordering::SeqCst);
    wait_until("stuck", Duration::from_secs(5), || copy_of(&list(), "quiet")["state"] == "stuck");
    assert!(copy_of(&list(), "quiet")["note"].as_str().unwrap().contains("stuck"));
    q.paused.store(false, Ordering::SeqCst);
    wait_until("up again", Duration::from_secs(5), || copy_of(&list(), "quiet")["state"] == "up");

    // down with the plugin connected: killed at once (a plugin can't close Studio), and the
    // lock file the killed Studio leaves is cleaned up
    let lock = gate::copies::lock_file(&c.file("live"));
    std::fs::write(&lock, b"").unwrap();
    let t = Instant::now();
    let v = down("live");
    assert_eq!(v, json!({"id": "live", "stopped": true}));
    // "at once": well under the 15 s a Studio gets to close by itself, however busy the PC
    assert!(t.elapsed() < Duration::from_secs(3).mul_f64(scale().min(4.0)), "{:?}", t.elapsed());
    assert!(!lock.exists());
    assert_eq!(copy_of(&list(), "live")["state"], "down");
    assert_eq!(plugin.others.load(Ordering::SeqCst), 0, "no quit op");
    drop(plugin);
    // its session ended with it: a Studio started next for that copy begins at once, not
    // refused as "another Studio is connected" until the old session goes quiet (Gym, 12-04)
    up("live");
    let (code, v) = begin(&r, 0, marker("live"), "live-again");
    assert_eq!(code, 200, "{v}");
    assert_eq!(down("live"), json!({"id": "live", "stopped": true}));

    // down with a paused plugin and with none: the same
    q.paused.store(true, Ordering::SeqCst);
    assert_eq!(down("quiet"), json!({"id": "quiet", "stopped": true}));
    assert_eq!(q.others.load(Ordering::SeqCst), 0);
    drop(q);
    up("quiet");
    assert_eq!(down("quiet"), json!({"id": "quiet", "stopped": true}));
    assert_eq!(down("quiet"), json!({"id": "quiet", "stopped": false}));

    // the event log (protocol 7): the Gate's and the copy supervisor's events in one sequence
    let ev = get(&r.base, "/gate/events?since=0");
    let texts: Vec<(String, String)> = ev["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| (e["level"].as_str().unwrap().to_string(), e["text"].as_str().unwrap().to_string()))
        .collect();
    let has = |level: &str, part: &str| texts.iter().any(|(l, t)| l == level && t.contains(part));
    for (level, part) in [
        ("info", "copy boot: Studio starting"),
        ("warn", "refused copy boot: plugin speaks protocol 5"),
        ("warn", "copy boot: Studio stopped: boot timeout"),
        ("info", "copy live connected"),
        ("info", "to copy:live from wt/default.project.json"),
        ("info", "applied in copy:live"),
        ("warn", "copy quiet: stuck"),
        ("info", "copy live: Studio stopped"),
    ] {
        assert!(has(level, part), "no {level} event with {part:?} in {texts:#?}");
    }
    // the boot timeout's log tail stays out of the one-line event
    assert!(!texts.iter().any(|(_, t)| t.contains("log line")), "{texts:#?}");
    let seqs: Vec<u64> = ev["events"].as_array().unwrap().iter().map(|e| e["seq"].as_u64().unwrap()).collect();
    assert!(seqs.windows(2).all(|w| w[1] == w[0] + 1) && seqs[0] == 1, "{seqs:?}");
    let next = ev["next"].as_u64().unwrap();
    assert_eq!(next, seqs.last().unwrap() + 1);
    assert_eq!(get(&r.base, &format!("/gate/events?since={next}"))["events"], json!([]));
    let tail = get(&r.base, &format!("/gate/events?since={}", next - 2));
    assert_eq!(tail["events"].as_array().unwrap().len(), 2, "{tail}");
}

/// Activity over the wire: a copy's plugin reports play and edits in its `scripts` posts, the
/// plugin in Play's server DataModel posts `/gate/activity`; each resets the copy's idle time,
/// so under low RAM the watchdog stops only the copy that reported nothing.
#[test]
#[cfg(any(windows, target_os = "macos"))] // starts hidden Studios
fn reported_play_and_edits_keep_copies_from_idling() {
    let home = temp_home("activity");
    let c = Copies::new(&home.join(".gate"));
    for id in ["p", "e", "s", "q"] {
        register(&c, id, None, None);
    }
    let free = Arc::new(std::sync::atomic::AtomicU64::new(64 * 1024));
    let f2 = free.clone();
    let r = start(&home, None, true, move |cfg| {
        cfg.budget.max_studios = 4;
        cfg.budget.idle_after_secs = 2;
        cfg.free_ram = Arc::new(move || Ok(f2.load(Ordering::Relaxed)));
    });
    let list = || get(&r.base, "/gate/copies");
    let mut sessions = std::collections::HashMap::new();
    for id in ["p", "e", "s", "q"] {
        let (code, v) = post(&r.base, "/gate/studio/up", json!({"id": id}));
        assert_eq!(code, 200, "{v}");
        sessions.insert(id, connect(&r, 0, Some(json!({"id": id, "sourcePlace": 1})), id));
    }
    let scripts = |id: &str, activity: Value| {
        let (code, v) = post(&r.base, "/gate/scripts", json!({"session": sessions[id], "scripts": [], "activity": activity}));
        assert_eq!(code, 200, "{v}");
    };
    // a place session's `activity` is ignored
    let place = connect(&r, 1, None, "place");
    let (code, v) = post(&r.base, "/gate/scripts", json!({"session": place, "scripts": [], "activity": {"playing": true, "edits": 9}}));
    assert_eq!(code, 200, "{v}");

    std::thread::sleep(Duration::from_millis(2300)); // every copy is idle now
    scripts("p", json!({"playing": true, "edits": 0}));
    scripts("e", json!({"edits": 3}));
    let (code, v) = post(&r.base, "/gate/activity", json!({"id": "s"}));
    assert_eq!((code, &v), (200, &json!({"id": "s", "held": true})));
    let (code, v) = post(&r.base, "/gate/activity", json!({"id": "nope"}));
    assert_eq!((code, &v), (200, &json!({"id": "nope", "held": false})));
    let l = list();
    let seen = |id: &str| {
        let c = copy_of(&l, id);
        (c["playing"].as_bool().unwrap(), c["lastActivity"].as_str().map(String::from), c["idleSecs"].as_u64().unwrap())
    };
    assert_eq!(seen("p"), (true, Some("play (edit plugin)".into()), 0), "{l}");
    assert_eq!(seen("e"), (false, Some("edit".into()), 0), "{l}");
    assert_eq!(seen("s"), (true, Some("play (test server)".into()), 0), "{l}");
    let (playing, last, idle) = seen("q");
    assert!(!playing && last.is_none() && idle >= 2, "{l}");

    // low RAM: only the copy that reported nothing goes
    free.store(1024, Ordering::Relaxed);
    wait_until("the idle copy stopped", Duration::from_secs(5), || copy_of(&list(), "q")["state"] == "down");
    free.store(64 * 1024, Ordering::Relaxed);
    let l = list();
    for id in ["p", "e", "s"] {
        assert_eq!(copy_of(&l, id)["state"], "up", "{id}: {l}");
    }
    assert!(copy_of(&l, "q")["lastKill"].as_str().unwrap().contains("low RAM"), "{l}");

    // the edit DataModel saying play ended clears `playing` at once
    scripts("p", json!({"playing": false, "edits": 0}));
    assert_eq!(copy_of(&list(), "p")["playing"], false);
}

/// `gate land` and copies together: a land from a worktree that has a copy still goes into
/// the real place; a push into the copy never warns, a push into the landed real place does.
#[test]
fn land_from_a_copy_worktree_targets_the_real_place_and_only_place_pushes_warn() {
    let home = temp_home("land");
    let (main_wt, project) = worktree(&home);
    let git = |dir: &Path, args: &[&str]| {
        let out = std::process::Command::new("git").args(args).current_dir(dir).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    };
    git(&main_wt, &["branch", "-M", "main"]);
    let feat = home.join("feat");
    git(&main_wt, &["worktree", "add", "-q", "-b", "feat", &feat.to_string_lossy()]);
    let (feat, _) = gate::copies::worktree_of(&feat);
    let feat = feat.unwrap();
    let c = Copies::new(&home.join(".gate"));
    register(&c, "a", Some(&feat), None);
    let r = start(&home, Some(&project), true, |_| {});
    let shared = Plugin::run(&r.base, &connect(&r, 1, None, "shared"));
    let copy = Plugin::run(&r.base, &connect(&r, 0, Some(json!({"id": "a", "sourcePlace": 1})), "copy"));
    let jobs = || (copy.jobs.load(Ordering::SeqCst), shared.jobs.load(Ordering::SeqCst));

    // a plain push from the copy's worktree goes into the copy, without a warning
    let (code, v, _) = cli(&r, &feat, &["push"]);
    assert_eq!((code, v["target"].as_str(), &v["warnings"]), (0, Some("copy:a"), &json!([])), "{v}");
    assert_eq!(jobs(), (1, 0));

    // the first land, from that same worktree: the real place, never the copy
    let (code, v, _) = cli(&r, &feat, &["land", "--init"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!((v["target"].as_str(), v["placeId"].as_u64(), v["ancestry"].as_str()), (Some("place:1"), Some(1), Some("init")), "{v}");
    assert_eq!(v["copy"], Value::Null, "{v}");
    assert_eq!(jobs(), (1, 1), "the land reached the copy");

    // a copy push still never warns, though the place it copies is now landed
    let (code, v, _) = cli(&r, &feat, &["push"]);
    assert_eq!((code, v["target"].as_str(), &v["warnings"]), (0, Some("copy:a"), &json!([])), "{v}");
    assert_eq!(jobs(), (2, 1));

    // --shared from the copy's worktree: both warnings, and the push still goes in
    let (code, v, _) = cli(&r, &feat, &["push", "--shared"]);
    assert_eq!((code, v["target"].as_str()), (0, Some("place:1")), "{v}");
    let w: Vec<&str> = v["warnings"].as_array().unwrap().iter().map(|w| w.as_str().unwrap()).collect();
    assert_eq!(w.len(), 2, "{v}");
    assert!(w[0].contains(gate::land::DIRECT_PUSH_WARNING) && w[1].contains("copy a"), "{v}");
    assert_eq!(jobs(), (2, 2));

    // from the main worktree (no copy): the landed-place warning alone
    let (code, v, _) = cli(&r, &main_wt, &["push"]);
    assert_eq!((code, v["target"].as_str()), (0, Some("place:1")), "{v}");
    assert_eq!(v["warnings"].as_array().unwrap().len(), 1, "{v}");
    assert_eq!(jobs(), (2, 3));

    // the same in text mode: warnings go to stderr for place pushes only
    let text = |args: &[&str]| {
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_gate"))
            .args(args)
            .args(["--port", &r.port.to_string()])
            .current_dir(&feat)
            .env("USERPROFILE", &r.home)
            .env("HOME", &r.home)
            .output()
            .unwrap();
        (out.status.code().unwrap(), String::from_utf8_lossy(&out.stdout).to_string(), String::from_utf8_lossy(&out.stderr).to_string())
    };
    let (code, out, err) = text(&["push", "--dry-run"]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(out.contains("copy a") && !err.contains("WARNING"), "{out}{err}");
    let (code, out, err) = text(&["push", "--shared", "--dry-run"]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(out.contains("place 1") && err.matches("gate: WARNING:").count() == 2, "{out}{err}");

    // the next land from the copy's worktree (main unchanged, so --again): the real place
    // again, fast-forward
    let (code, v, _) = cli(&r, &feat, &["land", "--again"]);
    assert_eq!((code, v["target"].as_str(), v["ancestry"].as_str()), (0, Some("place:1"), Some("fastForward")), "{v}");
    assert_eq!(jobs(), (2, 4));
    // and the copy never took a mirror commit
    assert!(!branches(&r.mirror).contains("copy"), "{}", branches(&r.mirror));
}

/// A protocol 4 serve ignores `copy` and would deliver into the shared place: the CLI asks the
/// serve's protocol first and pushes nothing into an old one.
#[test]
fn a_copy_push_never_reaches_a_serve_older_than_protocol_5() {
    let home = temp_home("oldserve");
    let (wt, _project) = worktree(&home);
    register(&Copies::new(&home.join(".gate")), "a", Some(&wt), None);
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let port = server.server_addr().to_ip().unwrap().port();
    let pushes = Arc::new(AtomicUsize::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let handle = {
        let (pushes, stop) = (pushes.clone(), stop.clone());
        std::thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                let Ok(Some(req)) = server.recv_timeout(Duration::from_millis(50)) else { continue };
                let body = if req.url().starts_with("/gate/hello") {
                    json!({"gate": "0.3.0", "protocol": 4, "places": [1]})
                } else {
                    pushes.fetch_add(1, Ordering::SeqCst);
                    json!({"job": 1, "state": "done", "placeId": 1, "applied": 1, "refused": [], "failed": []})
                };
                let _ = req.respond(tiny_http::Response::from_string(body.to_string()));
            }
        })
    };
    for args in [&["push"][..], &["push", "--copy", "a"][..], &["push", "--copy", "a", "--dry-run"][..]] {
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_gate"))
            .args(args)
            .args(["--json", "--port", &port.to_string()])
            .current_dir(&wt)
            .env("USERPROFILE", &home)
            .env("HOME", &home)
            .env_remove("ROBLOX_API_KEY")
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        assert_eq!(out.status.code(), Some(1), "{args:?}: {text}");
        let v: Value = serde_json::from_str(text.trim()).unwrap();
        assert!(v["error"].as_str().unwrap().contains("too old to push into copy a"), "{v}");
    }
    assert_eq!(pushes.load(Ordering::SeqCst), 0, "nothing reached the old serve's push route");
    stop.store(true, Ordering::SeqCst);
    handle.join().unwrap();
    let _ = std::fs::remove_dir_all(&home);
}

/// W5-stale-copy: copy plugins with feature `studioVersion` get their Studio version recorded
/// in the registry, an older plugin's copy stays unknown with words, and `gate world status
/// --shared` shows per copy the commit gate test last tested, how far it is behind main and the
/// landed commit, and the Studio version against the shared Studio's.
#[test]
fn world_status_shared_shows_tested_commit_lag_and_studio_versions_per_copy() {
    let home = temp_home("stale");
    let (wt, project) = worktree(&home);
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git").args(args).current_dir(&wt).output().unwrap();
        assert!(out.status.success(), "git {args:?}");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    git(&["branch", "-M", "main"]);
    let first = git(&["rev-parse", "HEAD"]);
    git(&["update-ref", "refs/gate/landed/1", &first]);
    std::fs::write(wt.join("out/B.luau"), "return 'b'\n").unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "two"]);
    let second = git(&["rev-parse", "HEAD"]);
    let c = Copies::new(&home.join(".gate"));
    register(&c, "a", Some(&wt), Some(&project));
    register(&c, "b", Some(&wt), Some(&project));
    let tested = gate::copies::Tested { commit: first.clone(), dirty: false, passed: true, at: "2026-12-12T00:00:00Z".into(), ran_in: "copy".into(), partial: false };
    c.record_tested(&["a".into()], &tested).unwrap();
    let r = start(&home, Some(&project), true, |_| {});

    // the shared Studio and copy a report their versions; copy b's plugin is older (no feature,
    // so a stray studioVersion is ignored)
    let with = |place: u64, copy: Option<Value>, client: &str, features: Value, version: &str| {
        let mut b = json!({"protocol": gate::PROTOCOL, "placeId": place, "placeName": "P", "client": client, "features": features, "studioVersion": version});
        if let Some(c) = copy {
            b["copy"] = c;
        }
        let (code, v) = post(&r.base, "/gate/begin", b);
        assert_eq!(code, 200, "{v}");
    };
    with(1, None, "shared", json!(["studioVersion"]), "0.701.0.1");
    with(0, Some(json!({"id": "a", "sourcePlace": 1})), "ca", json!(["test", "studioVersion"]), "0.700.0.9");
    with(0, Some(json!({"id": "b", "sourcePlace": 1})), "cb", json!(["test"]), "0.701.0.1");
    wait_until("copy a's Studio version in the registry", Duration::from_secs(5), || c.get("a").unwrap().unwrap().studio.is_some());
    let st = get(&r.base, "/gate/status");
    let place = st["places"].as_array().unwrap().iter().find(|p| p["placeId"] == 1).unwrap();
    assert_eq!(place["studioVersion"], "0.701.0.1", "{st}");
    assert_eq!(copy_of(&st, "a")["session"]["studioVersion"], "0.700.0.9", "{st}");
    assert!(copy_of(&st, "b")["session"]["studioVersion"].is_null(), "{st}");

    let (code, v, err) = cli(&r, &wt, &["world", "status", "--shared"]);
    assert_eq!(code, 0, "{v}{err}");
    assert_eq!((v["place"].as_u64(), v["main"].as_str(), v["landed"].as_str()), (Some(1), Some(second.as_str()), Some(first.as_str())), "{v}");
    assert_eq!(v["sharedStudio"]["version"], "0.701.0.1", "{v}");
    let a = copy_of(&v, "a");
    assert_eq!(a["tested"]["commit"], first.as_str(), "{a}");
    assert_eq!((&a["main"], &a["landed"]), (&json!({"behind": 1, "ahead": 0}), &json!({"behind": 0, "ahead": 0})), "{a}");
    assert_eq!((a["studioVersion"].as_str(), a["studioDiffers"].as_bool()), (Some("0.700.0.9"), Some(true)), "{a}");
    assert!(a["notes"].to_string().contains("merge path"), "{a}");
    let b = copy_of(&v, "b");
    assert!(b["tested"].is_null() && b["main"].is_null() && b["studioVersion"].is_null() && b["studioDiffers"].is_null(), "{b}");
    let notes = b["notes"].to_string();
    assert!(notes.contains("never tested") && notes.contains("gate plugin install"), "{notes}");

    // unit ids don't go with --shared
    let (code, v, _) = cli(&r, &wt, &["world", "status", "--shared", "Harbor"]);
    assert_eq!(code, 1, "{v}");
    assert!(v["error"].as_str().unwrap().contains("takes no unit ids"), "{v}");
}

// ---------------------------------------------------------------------------------------------
// The play guard, reclaim and requester identity with a Gate (design shared-studios.md, "Built:
// queue and idle reclaim")

/// Starts copy `id`'s Studio through serve and connects a fake plugin session for it with
/// `features`; returns the session.
fn held_session(r: &Running, id: &str, features: &[&str]) -> String {
    held_begin(r, id, features).0
}

/// [`held_session`], with `begin`'s answer.
fn held_begin(r: &Running, id: &str, features: &[&str]) -> (String, Value) {
    let (code, v) = post(&r.base, "/gate/studio/up", json!({"id": id}));
    assert_eq!(code, 200, "{v}");
    let b = json!({"protocol": gate::PROTOCOL, "placeId": 0, "placeName": "P", "client": id, "copy": {"id": id, "sourcePlace": 1}, "features": features});
    let (code, v) = post(&r.base, "/gate/begin", b);
    assert_eq!((code, v["held"].as_bool()), (200, Some(true)), "{v}");
    let s = v["session"].as_str().unwrap().to_string();
    let (code, answer) = post(&r.base, "/gate/scripts", json!({"session": s, "scripts": [], "initialDone": true}));
    assert_eq!(code, 200, "{answer}");
    (s, v)
}

fn play(r: &Running, session: &str, playing: bool) {
    let (code, v) = post(&r.base, "/gate/scripts", json!({"session": session, "scripts": [], "activity": {"playing": playing, "edits": 0}}));
    assert_eq!(code, 200, "{v}");
}

/// `gate <args>` from `cwd` with `env`, against `r`.
fn cli_env(r: &Running, cwd: &Path, args: &[&str], env: &[(&str, &str)]) -> (i32, Value, String) {
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_gate"));
    cmd.args(args).args(["--json", "--port", &r.port.to_string()]).current_dir(cwd).env("USERPROFILE", &r.home).env("HOME", &r.home).env_remove("ROBLOX_API_KEY");
    for k in ["GATE_AGENT", "GATE_CARD", "GATE_SESSION", "CLAUDE_CODE_SESSION_ID"] {
        cmd.env_remove(k);
    }
    for (k, v) in env {
        cmd.env(k, v);
    }
    let out = cmd.output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    let v: Value = if text.trim().is_empty() { Value::Null } else { serde_json::from_str(text.trim()).unwrap_or_else(|_| panic!("not one JSON object: {text:?}")) };
    (out.status.code().unwrap(), v, String::from_utf8_lossy(&out.stderr).to_string())
}

fn events(r: &Running) -> Vec<String> {
    get(&r.base, "/gate/events?since=0")["events"].as_array().unwrap().iter().map(|e| e["text"].as_str().unwrap_or("").to_string()).collect()
}

#[test]
#[cfg(any(windows, target_os = "macos"))] // starts hidden Studios
fn pushes_and_world_jobs_into_a_playing_copy_are_refused() {
    let home = temp_home("playguard");
    let (wt, project) = worktree(&home);
    let c = Copies::new(&home.join(".gate"));
    register(&c, "a", Some(&wt), None);
    let r = start(&home, Some(&project), true, |_| {});
    let pf = project.to_string_lossy().to_string();
    let s = held_session(&r, "a", &["world"]);
    let plugin = Plugin::run(&r.base, &s);
    // the first push on connect (the worktree's branch) goes in first
    wait_until("the first push", Duration::from_secs(10), || plugin.jobs.load(Ordering::SeqCst) == 1);
    play(&r, &s, true);
    // Play keeps reporting while it runs (the plugin at least every 10 s; here faster): a report
    // more than 3 s old makes the refusal a `retry`, which a slow CLI start must not run into
    let beat = Arc::new(AtomicBool::new(true));
    let heartbeat = {
        let (base, s, beat) = (r.base.clone(), s.clone(), beat.clone());
        std::thread::spawn(move || {
            while beat.load(Ordering::SeqCst) {
                let _ = post(&base, "/gate/scripts", json!({"session": s, "scripts": [], "activity": {"playing": true, "edits": 0}}));
                std::thread::sleep(Duration::from_millis(500));
            }
        })
    };
    let (code, v) = post(&r.base, "/gate/push", json!({"project": pf, "copy": "a"}));
    assert_eq!((code, &v["playing"], &v["retry"]), (409, &json!(true), &Value::Null), "{v}");
    assert!(v["error"].as_str().unwrap().starts_with("copy a is playing (") && v["error"].as_str().unwrap().contains("start_stop_play"), "{v}");
    let (code, v, _) = cli(&r, &wt, &["push"]);
    assert_eq!(code, 2, "refused, nothing applied: {v}");
    assert!(v["error"].as_str().unwrap().contains("is playing"), "{v}");
    let (code, v, _) = cli(&r, &wt, &["push", "--dry-run"]);
    assert_eq!((code, v["dryRun"].as_bool()), (0, Some(true)), "a dry run still plans: {v}");
    let (code, v) = post(&r.base, "/gate/world", json!({"copy": "a", "kind": "read", "units": []}));
    assert_eq!((code, &v["playing"]), (409, &json!(true)), "{v}");
    let (code, v) = post(&r.base, "/gate/world/subtree", json!({"copy": "a", "path": "Workspace"}));
    assert_eq!(code, 409, "{v}");
    assert_eq!(plugin.jobs.load(Ordering::SeqCst), 1, "nothing more was sent");
    beat.store(false, Ordering::SeqCst);
    heartbeat.join().unwrap();
    // the play ends: the push goes in
    play(&r, &s, false);
    let (code, v) = post(&r.base, "/gate/push", json!({"project": pf, "copy": "a"}));
    assert_eq!(code, 200, "{v}");
    wait_until("the copy took the push", Duration::from_secs(10), || plugin.jobs.load(Ordering::SeqCst) == 2);
}

#[test]
#[cfg(any(windows, target_os = "macos"))] // starts hidden Studios
fn a_job_queued_before_play_started_is_never_sent() {
    let home = temp_home("playqueued");
    let (_wt, project) = worktree(&home);
    let c = Copies::new(&home.join(".gate"));
    register(&c, "a", None, None);
    let r = start(&home, Some(&project), true, |_| {});
    let s = held_session(&r, "a", &[]);
    let plugin = Plugin::run(&r.base, &s);
    plugin.paused.store(true, Ordering::SeqCst);
    std::thread::sleep(Duration::from_millis(100));
    let (code, v) = post(&r.base, "/gate/push", json!({"project": project.to_string_lossy(), "copy": "a", "requester": {"agent": "agent-a"}}));
    assert_eq!((code, v["state"].as_str()), (200, Some("queued")), "{v}");
    let id = v["job"].as_u64().unwrap();
    play(&r, &s, true);
    plugin.paused.store(false, Ordering::SeqCst);
    wait_until("the job was given up", Duration::from_secs(10), || get(&r.base, &format!("/gate/push?id={id}"))["state"] == "failed");
    let rep = get(&r.base, &format!("/gate/push?id={id}"));
    assert!(rep["error"].as_str().unwrap().contains("started playing") && rep["error"].as_str().unwrap().contains("nothing was applied"), "{rep}");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(plugin.jobs.load(Ordering::SeqCst), 0, "never sent");
    assert!(events(&r).iter().any(|t| t.starts_with(&format!("refused push {id} into copy a for agent-a"))), "{:?}", events(&r));
}

#[test]
#[cfg(any(windows, target_os = "macos"))] // starts hidden Studios
fn reclaim_never_takes_a_copy_with_a_job_in_flight_a_world_hold_or_a_copy_test() {
    let home = temp_home("reclaimgate");
    let (_wt, project) = worktree(&home);
    let c = Copies::new(&home.join(".gate"));
    register(&c, "a", None, None);
    register(&c, "b", None, None);
    register(&c, "w", None, None);
    let r = start(&home, Some(&project), true, |cfg| {
        cfg.budget.max_studios = 2;
        cfg.reclaim = gate::runner::ReclaimLimits { linger_ms: 200, play_idle_ms: 60_000, world_quiet_ms: 0 };
        cfg.queue_keep = Duration::from_secs(600);
    });
    // a: a push queued, its plugin not taking it
    let sa = held_session(&r, "a", &[]);
    let pa = Plugin::run(&r.base, &sa);
    pa.paused.store(true, Ordering::SeqCst);
    let (code, v) = post(&r.base, "/gate/push", json!({"project": project.to_string_lossy(), "copy": "a"}));
    assert_eq!(code, 200, "{v}");
    // b: a gate world command's job done, its hold kept until the command releases it
    let sb = held_session(&r, "b", &["world"]);
    let (code, v) = post(&r.base, "/gate/world", json!({"copy": "b", "kind": "read", "units": [], "hold": "cmd-1"}));
    assert_eq!(code, 200, "{v}");
    let job = v["job"].as_u64().unwrap();
    let out = get(&r.base, &format!("/gate/outbox?session={sb}"));
    assert_eq!(out["job"].as_u64(), Some(job), "{out}");
    post(&r.base, "/gate/applied", json!({"session": sb, "job": job, "results": []}));
    wait_until("b's job is done", Duration::from_secs(10), || get(&r.base, &format!("/gate/push?id={job}"))["state"] == "done");
    // w waits for a slot; serve's watchdog runs reclaim rounds
    let base = r.base.clone();
    let waiter = std::thread::spawn(move || loop {
        let (code, v) = post(&base, "/gate/studio/up", json!({"id": "w", "wait": true, "requester": {"agent": "agent-w"}}));
        if code == 409 && v["queue"].is_object() {
            continue;
        }
        return (code, v);
    });
    wait_until("w is in line", Duration::from_secs(10), || get(&r.base, "/gate/copies")["queue"].as_array().is_some_and(|q| q.len() == 1));
    std::thread::sleep(Duration::from_millis(1500));
    let l = get(&r.base, "/gate/copies");
    assert_eq!((copy_of(&l, "a")["state"].as_str(), copy_of(&l, "b")["state"].as_str()), (Some("up"), Some("up")), "{l}");
    assert!(events(&r).iter().any(|t| t.starts_with("reclaim wouldn't make room for agent-w")), "{:?}", events(&r));
    // the push goes in: a is free of gate work and is reclaimed; b keeps its hold
    pa.paused.store(false, Ordering::SeqCst);
    let (code, v) = waiter.join().unwrap();
    assert_eq!(code, 200, "{v}");
    let l = get(&r.base, "/gate/copies");
    assert_eq!((copy_of(&l, "a")["state"].as_str(), copy_of(&l, "b")["state"].as_str()), (Some("down"), Some("up")), "{l}");
    assert!(copy_of(&l, "a")["lastKill"].as_str().unwrap().starts_with("reclaimed for agent-w"), "{l}");
    let st = get(&r.base, "/gate/status");
    assert!(copy_of(&st, "a")["session"].is_null(), "the reclaimed copy's session ended: {st}");
    drop(pa);
}

#[test]
#[cfg(any(windows, target_os = "macos"))] // starts hidden Studios
fn a_push_into_a_reclaimed_copy_says_how_to_bring_it_back() {
    let home = temp_home("reclaimpush");
    let (wt, project) = worktree(&home);
    let c = Copies::new(&home.join(".gate"));
    register(&c, "a", Some(&wt), None);
    register(&c, "w", None, None);
    let r = start(&home, Some(&project), true, |cfg| {
        cfg.budget.max_studios = 1;
        cfg.reclaim = gate::runner::ReclaimLimits { linger_ms: 200, play_idle_ms: 60_000, world_quiet_ms: 60_000 };
    });
    let sa = held_session(&r, "a", &[]);
    let pa = Plugin::run(&r.base, &sa);
    wait_until("the first push", Duration::from_secs(10), || pa.jobs.load(Ordering::SeqCst) == 1);
    let (code, v) = loop {
        let (code, v) = post(&r.base, "/gate/studio/up", json!({"id": "w", "wait": true, "requester": {"card": "horton#7"}}));
        if !(code == 409 && v["queue"].is_object()) {
            break (code, v);
        }
    };
    assert_eq!(code, 200, "{v}");
    drop(pa);
    let (code, v, err) = cli(&r, &wt, &["push"]);
    assert_eq!(code, 1, "{v} {err}");
    let e = v["error"].as_str().unwrap();
    assert!(e.starts_with("copy a has no Studio connected: it was reclaimed for card horton#7") && e.contains("gate studio up a --wait"), "{e}");
}

#[test]
#[cfg(any(windows, target_os = "macos"))] // starts hidden Studios
fn requester_identity_reaches_job_reports_and_events() {
    let home = temp_home("requester");
    let (wt, project) = worktree(&home);
    let c = Copies::new(&home.join(".gate"));
    register(&c, "a", Some(&wt), None);
    let r = start(&home, Some(&project), true, |_| {});
    let s = held_session(&r, "a", &[]);
    let plugin = Plugin::run(&r.base, &s);
    let (code, v, _) = cli_env(&r, &wt, &["push"], &[("GATE_AGENT", "Copy Lead"), ("GATE_CARD", "horton#9")]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["by"], "Copy Lead", "{v}");
    let (code, v, _) = cli_env(&r, &wt, &["push"], &[("GATE_CARD", "horton#9")]);
    assert_eq!((code, v["by"].as_str()), (0, Some("card horton#9")), "{v}");
    let (code, v, _) = cli_env(&r, &wt, &["push"], &[("CLAUDE_CODE_SESSION_ID", "0123456789abcdef")]);
    assert_eq!((code, v["by"].as_str()), (0, Some("session 01234567")), "{v}");
    let (code, v, _) = cli_env(&r, &wt, &["push"], &[]);
    assert_eq!((code, v["by"].as_str()), (0, Some("wt")), "the worktree's name: {v}");
    // an older CLI sends none
    let (code, v) = post(&r.base, "/gate/push", json!({"project": project.to_string_lossy(), "copy": "a"}));
    assert_eq!((code, &v["by"]), (200, &Value::Null), "{v}");
    let ev = events(&r);
    assert!(ev.iter().any(|t| t.contains("to copy:a for Copy Lead from")), "{ev:?}");
    let st = get(&r.base, "/gate/status");
    assert_eq!(copy_of(&st, "a")["push"]["by"], Value::Null, "the latest push is the older CLI's: {st}");
    let (code, v) = post(&r.base, "/gate/studio/down", json!({"id": "a", "requester": {"agent": "Copy Lead"}}));
    assert_eq!(code, 200, "{v}");
    drop(plugin);
}

#[test]
#[cfg(any(windows, target_os = "macos"))] // starts hidden Studios
fn gate_touch_hook_input_touches_the_worktrees_copy() {
    use std::io::Write;
    let home = temp_home("touch");
    let (wt, _project) = worktree(&home);
    let c = Copies::new(&home.join(".gate"));
    register(&c, "a", Some(&wt), None);
    register(&c, "b", None, None);
    let r = start(&home, None, true, |_| {});
    for id in ["a", "b"] {
        let (code, v) = post(&r.base, "/gate/studio/up", json!({"id": id}));
        assert_eq!(code, 200, "{v}");
    }
    let touch = |input: Value| {
        let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_gate"))
            .args(["touch", "--hook", "--port", &r.port.to_string()])
            .current_dir(&home)
            .env("USERPROFILE", &r.home)
            .env("HOME", &r.home)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(input.to_string().as_bytes()).unwrap();
        let out = child.wait_with_output().unwrap();
        assert_eq!((out.status.code(), out.stdout.len(), out.stderr.len()), (Some(0), 0, 0), "prints nothing, exits 0");
    };
    let last = |id: &str| copy_of(&get(&r.base, "/gate/copies"), id)["lastActivity"].as_str().map(String::from);
    assert_eq!(last("a"), None);
    // PreToolUse from a session in the worktree: its copy
    touch(json!({"session_id": "s-1", "cwd": wt.join("out"), "hook_event_name": "PreToolUse", "tool_name": "mcp__Roblox_Studio__execute_luau", "tool_input": {"code": "print(1)"}}));
    assert_eq!(last("a").as_deref(), Some("mcp"));
    assert_eq!(last("b"), None);
    // PostToolUse of list_roblox_studios teaches serve the ids; then an id finds b from anywhere
    let listed = json!({"studios": [{"id": "S-B", "name": "gate-b.rbxl"}, {"id": "S-X", "name": "MyPlace"}]}).to_string();
    touch(json!({"hook_event_name": "PostToolUse", "tool_name": "mcp__Roblox_Studio__list_roblox_studios", "tool_input": {}, "tool_response": [{"type": "text", "text": listed}], "cwd": home}));
    touch(json!({"hook_event_name": "PreToolUse", "tool_name": "mcp__Roblox_Studio__screen_capture", "tool_input": {"studio_id": "S-B"}, "cwd": home}));
    assert_eq!(last("b").as_deref(), Some("mcp"));
    // input it can't read: still nothing printed and exit 0
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_gate"))
        .args(["touch", "--hook", "--port", &r.port.to_string()])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"not json").unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!((out.status.code(), out.stdout.len()), (Some(0), 0));
}

// Reclaim's world check (design shared-studios.md, "After review"): a copy whose world units
// hold edits not pulled to disk, or whose plugin can't say, is never reclaimed.

/// A worktree like [`worktree`] whose project has a world folder with unit `ruins` (file: the
/// W0 fixture `s2_base.rbxm`).
fn world_worktree(home: &Path) -> (PathBuf, PathBuf) {
    let (wt, project) = worktree(home);
    std::fs::write(
        &project,
        r#"{"name":"t","servePlaceIds":[1],"gate":{"world":"world"},"tree":{"$className":"DataModel","ReplicatedStorage":{"$className":"ReplicatedStorage","TS":{"$path":"out"}}}}"#,
    )
    .unwrap();
    std::fs::create_dir_all(wt.join("world/units")).unwrap();
    std::fs::write(wt.join("world/units.json"), r#"[{"id":"ruins","path":"Workspace.Ruins","class":"Model"}]"#).unwrap();
    std::fs::write(wt.join("world/units/ruins.rbxm"), world_fixture("s2_base.rbxm")).unwrap();
    (wt, project)
}

fn world_fixture(name: &str) -> Vec<u8> {
    std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/world").join(name)).unwrap()
}

/// What a fake copy plugin's unit holds: its settled bytes, and what its check read says
/// (fingerprint, stamp, baseline; an empty fingerprint: two roots the plugin won't take).
#[derive(Clone)]
struct Live {
    bytes: Vec<u8>,
    fp: String,
    stamp: String,
    base: String,
}

fn live(bytes: Vec<u8>, fp: &str, stamp: &str, base: &str) -> Live {
    Live { bytes, fp: fp.into(), stamp: stamp.into(), base: base.into() }
}

/// A fake copy plugin as the real one answers (feature worldCheck): a check read gives each
/// unit's fingerprint, stamp and baseline and uploads nothing; a settled read uploads the bytes;
/// no answer carries record attributes (a copy has none). Every other job is ok. Counts check
/// reads and settled reads.
struct WorldPlugin {
    stop: Arc<AtomicBool>,
    live: Arc<Mutex<Live>>,
    checks: Arc<AtomicUsize>,
    settled: Arc<AtomicUsize>,
    /// How long it takes to answer a check read (ms).
    delay_ms: Arc<std::sync::atomic::AtomicU64>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl WorldPlugin {
    fn run(base: &str, session: &str, live: Live) -> WorldPlugin {
        let stop = Arc::new(AtomicBool::new(false));
        let live = Arc::new(Mutex::new(live));
        let (checks, settled) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let delay_ms = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let (base, session, st, lv, ck, sd, dl) = (base.to_string(), session.to_string(), stop.clone(), live.clone(), checks.clone(), settled.clone(), delay_ms.clone());
        let handle = std::thread::spawn(move || {
            while !st.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(50));
                let out = get(&base, &format!("/gate/outbox?session={session}"));
                let Some(job) = out["job"].as_u64() else { continue };
                let w = &out["world"];
                let units = w["units"].as_array().cloned().unwrap_or_default();
                let check = w["check"] == true;
                if check {
                    std::thread::sleep(Duration::from_millis(dl.load(Ordering::SeqCst)));
                }
                let results: Vec<Value> = if w["kind"] == "read" && !units.is_empty() {
                    let l = lv.lock().unwrap().clone();
                    units
                        .iter()
                        .map(|u| {
                            let unit = u["id"].as_str().unwrap();
                            if l.fp.is_empty() {
                                return json!({"unit": unit, "found": false, "why": format!("several instances are marked as unit {unit}")});
                            }
                            if check {
                                let base = (!l.base.is_empty()).then(|| l.base.clone());
                                return json!({"unit": unit, "found": true, "fp": l.fp, "stamp": l.stamp, "base": base, "side": "s", "baseSide": base.as_ref().map(|_| "s"), "refs": [], "joints": [], "path": u["path"]});
                            }
                            let url = format!("{base}/gate/world/blob?session={session}&job={job}&unit={unit}&part=0&parts=1");
                            ureq::post(&url).send_bytes(&l.bytes).unwrap();
                            json!({"unit": unit, "found": true, "blob": true, "fp": l.fp, "stamp": l.stamp, "path": u["path"]})
                        })
                        .collect()
                } else {
                    out["ops"].as_array().into_iter().flatten().map(|_| json!({"ok": true})).collect()
                };
                if w["kind"] == "read" {
                    (if check { &ck } else { &sd }).fetch_add(1, Ordering::SeqCst);
                }
                post(&base, "/gate/applied", json!({"session": session, "job": job, "results": results}));
            }
        });
        WorldPlugin { stop, live, checks, settled, delay_ms, handle: Some(handle) }
    }
}

impl Drop for WorldPlugin {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// `w` waits for a slot until serve admits it (its CLI asking again after each 409 in line).
fn wait_for_slot(r: &Running, id: &str) -> std::thread::JoinHandle<(u16, Value)> {
    let (base, id) = (r.base.clone(), id.to_string());
    std::thread::spawn(move || loop {
        let (code, v) = post(&base, "/gate/studio/up", json!({"id": id, "wait": true, "requester": {"agent": "agent-w"}}));
        if code == 409 && v["queue"].is_object() {
            continue;
        }
        return (code, v);
    })
}

/// A copy whose unit holds edits nobody pulled is kept (reclaimSkipped `unpulled world: ruins`);
/// a world job that writes into it (a pull) makes reclaim look again, and once the copy holds what
/// the file holds it is reclaimed. Nothing the check does counts as use of the copy.
#[test]
#[cfg(any(windows, target_os = "macos"))] // starts hidden Studios
fn reclaim_keeps_a_copy_with_unpulled_world_edits_until_they_are_pulled() {
    let home = temp_home("reclaimworld");
    let (wt, _project) = world_worktree(&home);
    let c = Copies::new(&home.join(".gate"));
    register(&c, "a", Some(&wt), None);
    register(&c, "w", None, None);
    let r = start(&home, None, true, |cfg| {
        cfg.budget.max_studios = 1;
        cfg.reclaim = gate::runner::ReclaimLimits { linger_ms: 200, play_idle_ms: 60_000, world_quiet_ms: 0 };
        cfg.queue_keep = Duration::from_secs(600);
    });
    let sa = held_session(&r, "a", &["world", "worldCheck", "stampAfter"]);
    let pa = WorldPlugin::run(&r.base, &sa, live(world_fixture("s2_oursA.rbxm"), "fp-edited", "fp-pulled", "fp-opened"));
    let waiter = wait_for_slot(&r, "w");
    wait_until("the unpulled unit keeps copy a", Duration::from_secs(20), || events(&r).iter().any(|t| t.contains("left copy a running: unpulled world: ruins")));
    let l = get(&r.base, "/gate/copies");
    assert_eq!(copy_of(&l, "a")["state"].as_str(), Some("up"), "{l}");
    assert!(pa.settled.load(Ordering::SeqCst) >= 1, "bytes that match nothing cheap are read settled");
    // the root rebuilt by hand (marked twice): still kept, after a world job made reclaim look again
    let reads = pa.checks.load(Ordering::SeqCst);
    *pa.live.lock().unwrap() = live(vec![], "", "", "");
    let (code, v) = post(&r.base, "/gate/world", json!({"copy": "a", "kind": "apply", "units": []}));
    assert_eq!(code, 200, "{v}");
    wait_until("another check", Duration::from_secs(20), || pa.checks.load(Ordering::SeqCst) > reads);
    std::thread::sleep(Duration::from_millis(500));
    let l = get(&r.base, "/gate/copies");
    assert_eq!(copy_of(&l, "a")["state"].as_str(), Some("up"), "{l}");
    // a pull: the copy's edits are on disk now, and the copy holds what the file holds
    *pa.live.lock().unwrap() = live(world_fixture("s2_base.rbxm"), "fp-now", "fp-pulled", "fp-opened");
    let (code, v) = post(&r.base, "/gate/world", json!({"copy": "a", "kind": "pull", "units": []}));
    assert_eq!(code, 200, "{v}");
    let (code, v) = waiter.join().unwrap();
    assert_eq!(code, 200, "{v}");
    let l = get(&r.base, "/gate/copies");
    assert_eq!(copy_of(&l, "a")["state"].as_str(), Some("down"), "{l}");
    assert!(copy_of(&l, "a")["lastKill"].as_str().unwrap().starts_with("reclaimed for agent-w"), "{l}");
    assert!(pa.checks.load(Ordering::SeqCst) >= 2, "checked before the skip and again after the pull");
    drop(pa);
}

/// A copy whose plugin can't run world jobs, and one whose plugin doesn't answer the read in
/// time, are kept (`world unknown`); a copy of a project without a world folder is reclaimed as
/// before.
#[test]
#[cfg(any(windows, target_os = "macos"))] // starts hidden Studios
fn reclaim_keeps_copies_that_cant_say_and_takes_one_without_a_world() {
    let home = temp_home("reclaimworldunknown");
    let (wt, _project) = world_worktree(&home);
    let (plain, _) = {
        let other = home.join("other");
        std::fs::create_dir_all(&other).unwrap();
        worktree(&other)
    };
    let c = Copies::new(&home.join(".gate"));
    register(&c, "old", Some(&wt), None);
    register(&c, "mute", Some(&wt), None);
    register(&c, "plain", Some(&plain), None);
    register(&c, "w", None, None);
    let r = start(&home, None, true, |cfg| {
        cfg.budget.max_studios = 3;
        cfg.reclaim = gate::runner::ReclaimLimits { linger_ms: 200, play_idle_ms: 60_000, world_quiet_ms: 0 };
        cfg.queue_keep = Duration::from_secs(600);
        cfg.reclaim_check_wait = Duration::from_millis(500);
    });
    // idle longest first: old (no world feature), then mute (never answers), then plain
    let so = held_session(&r, "old", &[]);
    let po = Plugin::run(&r.base, &so);
    let sm = held_session(&r, "mute", &["world", "worldCheck"]);
    let pm = Plugin::run(&r.base, &sm);
    let sp = held_session(&r, "plain", &[]);
    let pp = Plugin::run(&r.base, &sp);
    wait_until("the first pushes", Duration::from_secs(10), || [&po, &pm, &pp].iter().all(|p| p.jobs.load(Ordering::SeqCst) >= 1));
    pm.paused.store(true, Ordering::SeqCst);
    // the idle order the test wants, whatever order the first pushes landed in
    for id in ["old", "mute", "plain"] {
        let (code, v) = post(&r.base, "/gate/activity/touch", json!({"copy": id}));
        assert_eq!((code, v["touched"][0].as_str()), (200, Some(id)), "{v}");
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_millis(300));
    let waiter = wait_for_slot(&r, "w");
    let (code, v) = waiter.join().unwrap();
    assert_eq!(code, 200, "{v}");
    let l = get(&r.base, "/gate/copies");
    let states: Vec<Option<&str>> = ["old", "mute", "plain"].iter().map(|id| copy_of(&l, id)["state"].as_str()).collect();
    assert_eq!(states, [Some("up"), Some("up"), Some("down")], "{l}");
    let ev = events(&r);
    assert!(ev.iter().any(|t| t.contains("left copy old running: world unknown: its Gate plugin is older")), "{ev:?}");
    assert!(ev.iter().any(|t| t.contains("left copy mute running: world unknown: its plugin didn't answer")), "{ev:?}");
    drop((po, pm, pp));
}

/// A worktree whose world project isn't at its top: `places/p/default.project.json` serves place
/// 1 with world folder `places/p/world` (unit `ruins`, file `s2_base.rbxm`); the top's
/// `default.project.json` has no world, as in a repo with several places.
fn nested_world_worktree(home: &Path) -> PathBuf {
    let (wt, _) = worktree(home);
    let p = wt.join("places/p");
    std::fs::create_dir_all(p.join("world/units")).unwrap();
    std::fs::write(
        p.join("default.project.json"),
        r#"{"name":"p","servePlaceIds":[1],"gate":{"world":"world"},"tree":{"$className":"DataModel"}}"#,
    )
    .unwrap();
    std::fs::write(p.join("world/units.json"), r#"[{"id":"ruins","path":"Workspace.Ruins","class":"Model"}]"#).unwrap();
    std::fs::write(p.join("world/units/ruins.rbxm"), world_fixture("s2_base.rbxm")).unwrap();
    wt
}

/// The plugin's baseline and stamps decide without a settled read: a copy whose unit still reads
/// as when its Studio opened is reclaimed, and so is one holding what a pull stamped after writing
/// the files (feature stampAfter); a stamp from a plugin that stamps before the write proves
/// nothing, so that copy's edited unit is kept. `begin` hands the plugin what to take its
/// baseline of, the world project found under the worktree when the copy recorded none.
#[test]
#[cfg(any(windows, target_os = "macos"))] // starts hidden Studios
fn reclaim_trusts_the_baseline_and_a_stamp_set_after_the_write() {
    let home = temp_home("reclaimbase");
    let (wt, _project) = world_worktree(&home);
    let nested = {
        let other = home.join("nested");
        std::fs::create_dir_all(&other).unwrap();
        nested_world_worktree(&other)
    };
    let c = Copies::new(&home.join(".gate"));
    register(&c, "untrusted", Some(&wt), None);
    register(&c, "opened", Some(&wt), None);
    register(&c, "stamped", Some(&nested), None);
    for w in ["w1", "w2"] {
        register(&c, w, None, None);
    }
    let r = start(&home, None, true, |cfg| {
        cfg.budget.max_studios = 3;
        cfg.reclaim = gate::runner::ReclaimLimits { linger_ms: 200, play_idle_ms: 60_000, world_quiet_ms: 0 };
        cfg.queue_keep = Duration::from_secs(600);
    });
    let edited = world_fixture("s2_oursA.rbxm");
    let su = held_session(&r, "untrusted", &["world", "worldCheck"]);
    let pu = WorldPlugin::run(&r.base, &su, live(edited.clone(), "fp-1", "fp-1", "fp-0"));
    let so = held_session(&r, "opened", &["world", "worldCheck", "stampAfter"]);
    let po = WorldPlugin::run(&r.base, &so, live(edited.clone(), "fp-2", "", "fp-2"));
    let (ss, begun) = held_begin(&r, "stamped", &["world", "worldCheck", "stampAfter"]);
    assert_eq!(begun["worldBase"]["units"], json!([{"id": "ruins", "path": "Workspace.Ruins"}]), "{begun}");
    assert_eq!(begun["worldBase"]["terrain"]["boxes"], json!([]), "{begun}");
    let ps = WorldPlugin::run(&r.base, &ss, live(edited, "fp-3", "fp-3", "fp-0"));
    wait_until("the first pushes", Duration::from_secs(10), || {
        let ev = events(&r);
        ["untrusted", "opened", "stamped"].iter().all(|id| ev.iter().any(|t| t.contains(&format!("applied in copy:{id}"))))
    });
    // idle longest first: untrusted, opened, stamped
    for id in ["untrusted", "opened", "stamped"] {
        let (code, v) = post(&r.base, "/gate/activity/touch", json!({"copy": id}));
        assert_eq!((code, v["touched"][0].as_str()), (200, Some(id)), "{v}");
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_millis(300));
    let (code, v) = wait_for_slot(&r, "w1").join().unwrap();
    assert_eq!(code, 200, "{v}");
    let l = get(&r.base, "/gate/copies");
    let states: Vec<Option<&str>> = ["untrusted", "opened", "stamped"].iter().map(|id| copy_of(&l, id)["state"].as_str()).collect();
    assert_eq!(states, [Some("up"), Some("down"), Some("up")], "{l}");
    assert!(events(&r).iter().any(|t| t.contains("left copy untrusted running: unpulled world: ruins")), "{:?}", events(&r));
    assert!(pu.settled.load(Ordering::SeqCst) >= 1, "an untrusted stamp sends the unit to a settled read");
    assert_eq!(po.settled.load(Ordering::SeqCst), 0, "the baseline needs no settled read");
    let (code, v) = wait_for_slot(&r, "w2").join().unwrap();
    assert_eq!(code, 200, "{v}");
    let l = get(&r.base, "/gate/copies");
    assert_eq!(copy_of(&l, "stamped")["state"].as_str(), Some("down"), "{l}");
    assert_eq!(copy_of(&l, "untrusted")["state"].as_str(), Some("up"), "{l}");
    assert!(ps.checks.load(Ordering::SeqCst) >= 1 && ps.settled.load(Ordering::SeqCst) == 0, "a stamp set after the write needs no settled read");
    drop((pu, po, ps));
}

/// A request into a copy while a reclaim round checks its world counts as use: told to try again,
/// and though the check then finds the copy clean, the round's mark finds it in use and leaves it
/// up.
#[test]
#[cfg(any(windows, target_os = "macos"))] // starts hidden Studios
fn a_push_during_reclaims_world_check_keeps_the_copy_up() {
    let home = temp_home("reclaimchecktouch");
    let (wt, _project) = world_worktree(&home);
    let c = Copies::new(&home.join(".gate"));
    register(&c, "a", Some(&wt), None);
    register(&c, "w", None, None);
    let r = start(&home, None, true, |cfg| {
        cfg.budget.max_studios = 1;
        cfg.reclaim = gate::runner::ReclaimLimits { linger_ms: 2_000, play_idle_ms: 60_000, world_quiet_ms: 0 };
        cfg.queue_keep = Duration::from_secs(600);
    });
    let sa = held_session(&r, "a", &["world", "worldCheck", "stampAfter"]);
    // clean (it reads as its baseline), but slow to say so
    let pa = WorldPlugin::run(&r.base, &sa, live(world_fixture("s2_oursA.rbxm"), "fp-1", "", "fp-1"));
    pa.delay_ms.store(1_500, Ordering::SeqCst);
    wait_until("the first push", Duration::from_secs(10), || events(&r).iter().any(|t| t.contains("applied in copy:a")));
    std::thread::sleep(Duration::from_millis(2_300));
    let waiter = wait_for_slot(&r, "w");
    // (bad base ids: refused before any job is queued, so nothing but the round fills the slot)
    wait_until("the round's check", Duration::from_secs(20), || {
        let (code, v) = post(&r.base, "/gate/world", json!({"copy": "a", "kind": "read", "units": [], "bases": {"ruins": "bad"}}));
        assert!(code == 400 || code == 409, "{v}");
        code == 409 && v["error"].as_str().is_some_and(|e| e.contains("being checked by a reclaim"))
    });
    wait_until("the mark refuses", Duration::from_secs(20), || events(&r).iter().any(|t| t.contains("stopped nothing: copy a is in use again")));
    let l = get(&r.base, "/gate/copies");
    assert_eq!(copy_of(&l, "a")["state"].as_str(), Some("up"), "{l}");
    assert_eq!(copy_of(&l, "a")["lastActivity"].as_str(), Some("request during a reclaim"), "{l}");
    assert!(pa.checks.load(Ordering::SeqCst) >= 1);
    drop(waiter);
    drop(pa);
}

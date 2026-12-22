//! `gate test` end to end: the gate CLI against a real `serve` on 127.0.0.1:0 with the copy
//! supervisor, `examples/gate-fake-studio.rs` standing in for Studio (windowless, on a private
//! desktop) and a thread playing the test place's Gate plugin: it begins as the test copy,
//! applies the push, and answers the `test` op with a result the way the run-mode plugin does.
//! Never real Studio; a temporary home, never ~/.gate.
//! Tests that start a hidden Studio run only on Windows and on a Mac (gate starts them only
//! there); the rest run everywhere, so their helpers go unused elsewhere.
#![cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code, unused_imports))]

use gate::copies::Copies;
use gate::runner::Budget;
use gate::server::{serve, Gate};
use gate::studios::{Config, Studios};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const TEST_DESKTOP: &str = "gate-testrun-test";
static N: AtomicU32 = AtomicU32::new(0);
const RUNTIME: &str = "local TS = {}\nfunction TS.import(module)\n\t\tif _G[module] then\n\t\t\terror('multiple TS runtimes')\n\t\tend\nend\nreturn TS\n";

/// How much longer than on a quiet PC this test file may wait (`GATE_TIME_SCALE`, default 10
/// here): upper bounds only, so a busy PC makes the tests slower, never failing.
fn scale() -> f64 {
    std::env::var("GATE_TIME_SCALE").ok().and_then(|v| v.parse::<f64>().ok()).filter(|v| v.is_finite()).unwrap_or(10.0).clamp(1.0, 1000.0)
}

fn fake_studio() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    let fake = exe.parent().unwrap().parent().unwrap().join("examples").join(format!("gate-fake-studio{}", std::env::consts::EXE_SUFFIX));
    assert!(fake.is_file(), "{} is missing: run plain `cargo test` (it builds examples)", fake.display());
    fake
}

fn temp_home(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("gate-testrun-{name}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    gate::server::canonical(&d).unwrap()
}

/// A roblox-ts-shaped test project: specs in out/, RuntimeLib in include/, Jest in node_modules.
fn project(home: &Path, runtime: &str) -> PathBuf {
    let p = home.join("proj");
    let w = |rel: &str, text: &str| {
        let f = p.join(rel);
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(f, text).unwrap();
    };
    w(
        "test.project.json",
        r#"{"name":"t","globIgnorePaths":["**/package.json"],"tree":{"$className":"DataModel",
            "ServerScriptService":{"$className":"ServerScriptService","TS":{"$path":"out/server"}},
            "ReplicatedStorage":{"$className":"ReplicatedStorage","TS":{"$path":"out/shared"},
              "rbxts_include":{"$path":"include","node_modules":{"$className":"Folder","@rbxts":{"$path":"node_modules/@rbxts"}}}}}}"#,
    );
    w("out/shared/ecs/spin.spec.luau", "return nil\n");
    w("out/shared/ecs/spin.luau", "return {}\n");
    w("out/server/data.spec.luau", "return nil\n");
    w("include/RuntimeLib.lua", runtime);
    w("node_modules/@rbxts/jest/src/init.lua", "return {}\n");
    w("node_modules/@rbxts/jest/package.json", "{}");
    p
}

struct Running {
    port: u16,
    base: String,
    home: PathBuf,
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

/// Serve with the copy supervisor (fake Studio, short timings), no mirror and no project: gate
/// test needs neither.
fn start(home: &Path, tweak: impl FnOnce(&mut Config)) -> Running {
    gate::set_time_scale(scale());
    let mut g = Gate::new(None, vec![], vec![], Duration::from_millis(100), false);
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
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let addr = server.server_addr().to_ip().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let s2 = stop.clone();
    let gate = Arc::new(Mutex::new(g));
    let handle = std::thread::spawn(move || serve(server, gate, s2));
    Running { port: addr.port(), base: format!("http://{addr}"), home: home.to_path_buf(), stop, handle: Some(handle) }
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

/// How the fake plugin answers the `test` op.
#[derive(Clone)]
enum Answer {
    Result(Value),
    /// Never answers (a hung run).
    Silent,
    /// What a test place's edit side posts when run mode never started.
    NotStarted,
    /// Run mode says it began, then the edit side posts a failed ExecuteRunModeAsync, which it
    /// marks notStarted.
    BeganThenFailed,
}

/// What the fake plugin saw.
#[derive(Default)]
struct Seen {
    copy: Option<String>,
    marker: Option<gate::rbxl::Marker>,
    ops: Vec<Value>,
    test_op: Option<Value>,
    /// [`fakes_for`] the test place while its Studio surely ran, so a later 0 means it is gone.
    fakes: usize,
}

/// The test place's Gate plugin: waits for a booting test copy, reads the marker from its file,
/// begins as it (with `features`), uploads, applies pushes and answers the `test` op.
fn plugin(r: &Running, features: Value, answer: Answer) -> (Arc<Mutex<Seen>>, Arc<AtomicBool>, std::thread::JoinHandle<()>) {
    let seen = Arc::new(Mutex::new(Seen::default()));
    let stop = Arc::new(AtomicBool::new(false));
    let (base, home, s, st) = (r.base.clone(), r.home.clone(), seen.clone(), stop.clone());
    let h = std::thread::spawn(move || {
        let copy = loop {
            if st.load(Ordering::SeqCst) {
                return;
            }
            let list = get(&base, "/gate/copies");
            if let Some(c) = list["copies"].as_array().unwrap().iter().find(|c| c["kind"] == "test" && c["state"] == "booting") {
                break c.clone();
            }
            std::thread::sleep(Duration::from_millis(30));
        };
        let file = PathBuf::from(copy["file"].as_str().unwrap());
        let marker = gate::rbxl::read_marker(&std::fs::read(&file).unwrap()).unwrap().unwrap();
        let id = marker.id.clone();
        {
            let mut g = s.lock().unwrap();
            g.copy = Some(id.clone());
            g.marker = Some(marker);
            g.fakes = fakes_for(&home, &id);
        }
        let (code, v) = post(
            &base,
            "/gate/begin",
            json!({"protocol": gate::PROTOCOL, "placeId": 0, "placeName": format!("gate-{id}"), "client": "fake", "copy": {"id": id, "sourcePlace": 0}, "features": features}),
        );
        assert_eq!(code, 200, "{v}");
        let session = v["session"].as_str().unwrap().to_string();
        post(&base, "/gate/scripts", json!({"session": session, "scripts": [], "initialDone": true}));
        while !st.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(30));
            let out = get(&base, &format!("/gate/outbox?session={session}"));
            if let Some(op) = out.get("test").filter(|t| t.is_object()) {
                s.lock().unwrap().test_op = Some(op.clone());
                match &answer {
                    Answer::Result(res) => {
                        let (code, v) = post(&base, "/gate/test/result", json!({"id": op["id"], "nonce": op["nonce"], "result": res, "via": "run"}));
                        assert_eq!(code, 200, "{v}");
                        // the edit-mode side's copy of the same result is taken as a duplicate
                        let (_, v) = post(&base, "/gate/test/result", json!({"id": op["id"], "nonce": op["nonce"], "result": res, "via": "edit"}));
                        assert!(v["duplicate"] == true || v["error"].is_string(), "{v}");
                    }
                    Answer::NotStarted => {
                        let res = json!({"error": "the test run never started: run mode had no test args after 120 s", "notStarted": true});
                        let (code, v) = post(&base, "/gate/test/result", json!({"id": op["id"], "nonce": op["nonce"], "result": res, "via": "edit"}));
                        assert_eq!(code, 200, "{v}");
                    }
                    Answer::BeganThenFailed => {
                        let (code, v) = post(&base, "/gate/test/started", json!({"id": op["id"], "nonce": op["nonce"]}));
                        assert_eq!(code, 200, "{v}");
                        let res = json!({"error": "ExecuteRunModeAsync failed: Studio closed run mode", "notStarted": true});
                        let (code, v) = post(&base, "/gate/test/result", json!({"id": op["id"], "nonce": op["nonce"], "result": res, "via": "edit"}));
                        assert_eq!(code, 200, "{v}");
                    }
                    Answer::Silent => {}
                }
                continue;
            }
            let Some(job) = out["job"].as_u64() else { continue };
            let ops = out["ops"].as_array().unwrap().clone();
            let results: Vec<Value> = ops.iter().map(|_| json!({"ok": true})).collect();
            s.lock().unwrap().ops.extend(ops);
            post(&base, "/gate/applied", json!({"session": session, "job": job, "results": results}));
        }
    });
    (seen, stop, h)
}

/// Runs `gate test --json` in `cwd` against serve `port`.
fn cli(port: u16, cwd: &Path, home: &Path, args: &[&str]) -> (i32, Value) {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_gate"))
        .env("GATE_TIME_SCALE", scale().to_string())
        .arg("test")
        .args(args)
        .args(["--json", "--port", &port.to_string()])
        .current_dir(cwd)
        .env("USERPROFILE", home)
        .env("HOME", home)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    let v: Value = serde_json::from_str(text.trim()).unwrap_or_else(|_| panic!("not one JSON object: {text:?} {}", String::from_utf8_lossy(&out.stderr)));
    (out.status.code().unwrap(), v)
}

/// Fake Studios still open on test place `id` of this test's serve: their command line names
/// the copy's file under this test's home, so fakes other tests and other test binaries run at
/// the same time (scripts/test-all.sh) never count.
fn fakes_for(home: &Path, id: &str) -> usize {
    // the same separators and case on both sides, or nothing ever matches
    let norm = |s: &str| s.to_ascii_lowercase().replace('\\', "/");
    let file = norm(&Copies::new(&home.join(".gate")).file(id).to_string_lossy());
    let procs = gate::runner::list_processes_named(&format!("gate-fake-studio{}", std::env::consts::EXE_SUFFIX)).unwrap();
    procs.iter().filter(|(_, line)| norm(line).contains(&file)).count()
}

/// After a run: no test copy registered, no copy folder, the fake Studio gone (killed).
fn assert_cleaned(r: &Running, id: &str) {
    let list = get(&r.base, "/gate/copies");
    assert!(list["copies"].as_array().unwrap().iter().all(|c| c["id"] != id), "{list}");
    assert!(!Copies::new(&r.home.join(".gate")).dir(id).exists());
    let st = get(&r.base, "/gate/status");
    assert!(!st.to_string().contains(&format!("copy:{id}")), "the session is forgotten: {st}");
}

fn passing() -> Value {
    json!({
        "numPassed": 2, "numFailed": 0, "numPending": 0, "numTodo": 0, "numTotal": 2, "numSuites": 2, "numFailedSuites": 0,
        "tests": [
            {"file": "TS/ecs/spin.spec", "name": "spin turns", "status": "passed", "failureMessages": [], "durationMs": 1},
            {"file": "TS/data.spec", "name": "data loads", "status": "passed", "failureMessages": [], "durationMs": 2},
        ],
        "suites": [{"file": "TS/ecs/spin.spec"}, {"file": "TS/data.spec"}],
    })
}

#[test]
#[cfg(any(windows, target_os = "macos"))] // starts hidden Studios
fn a_passing_run_builds_the_test_place_and_cleans_up() {
    let home = temp_home("pass");
    let proj = project(&home, RUNTIME);
    let r = start(&home, |_| {});
    let (seen, stop, h) = plugin(&r, json!(["test"]), Answer::Result(passing()));
    let (code, v) = cli(r.port, &proj, &home, &["src/shared/ecs/spin.spec.ts", "-t", "spin"]);
    stop.store(true, Ordering::SeqCst);
    h.join().unwrap();
    assert_eq!(code, 0, "{v}");
    assert_eq!((v["exitCode"].as_i64(), v["numPassed"].as_u64(), v["numFailed"].as_u64(), v["numTotal"].as_u64()), (Some(0), Some(2), Some(0), Some(2)), "{v}");
    assert_eq!(v["tests"].as_array().unwrap().len(), 2);
    assert_eq!(v["tests"][0]["failureMessages"], json!([]));
    assert!(v["error"].is_null() && v["bootMs"].is_u64() && v["pushMs"].is_u64() && v["runMs"].is_u64(), "{v}");
    let id = v["id"].as_str().unwrap().to_string();
    assert_eq!((id.as_str(), v["studioName"].as_str()), ("test-1", Some("gate-test-1.rbxl")));

    let seen = seen.lock().unwrap();
    assert_eq!(seen.fakes, 1, "the check for a running fake Studio sees one");
    // the file carries the copy marker of a place made of no place
    assert_eq!(seen.marker, Some(gate::rbxl::Marker { id: "test-1".into(), source_place: 0 }));
    // the push: the project, the patched RuntimeLib, a jest.config per root
    let put = |path: &str| {
        seen.ops.iter().find(|o| o["path"].as_array().map(|p| p.iter().map(|s| s.as_str().unwrap()).collect::<Vec<_>>().join(".")) == Some(path.into())).unwrap_or_else(|| panic!("no op for {path}: {:?}", seen.ops))
    };
    let rt = put("ReplicatedStorage.rbxts_include.RuntimeLib")["source"].as_str().unwrap().to_string();
    assert!(rt.contains("if false then -- roblox-ts#3011") && !rt.contains("if _G[module] then"), "{rt}");
    assert!(put("ReplicatedStorage.TS.jest.config")["source"].as_str().unwrap().contains("testMatch"));
    assert!(put("ServerScriptService.TS.jest.config")["source"].as_str().unwrap().contains("testMatch"));
    put("ReplicatedStorage.TS.ecs.spin.spec");
    // the project's own files are untouched, and no merge bases were kept
    assert_eq!(std::fs::read_to_string(proj.join("include/RuntimeLib.lua")).unwrap(), RUNTIME);
    assert!(!proj.join(".gate").exists(), "merge bases kept for a test place");
    // the op: the roots the path names, Jest, the path pattern, -t
    let op = seen.test_op.clone().unwrap();
    assert_eq!(op["roots"], json!(["ReplicatedStorage/TS"]), "{op}");
    assert_eq!(op["jestPath"], "ReplicatedStorage/rbxts_include/node_modules/@rbxts/jest/src");
    assert_eq!(op["testPathPattern"], json!([r"(^|/)TS/ecs/spin\.spec$"]));
    assert_eq!(op["testNamePattern"], "spin");
    assert_eq!(op["timeoutSecs"], 300);
    drop(seen);
    assert_cleaned(&r, &id);
    wait_until_fakes_gone(&r, &id);

    // the next run gets a new id (the first one's stays readable), over every root
    let (seen, stop, h) = plugin(&r, json!(["test"]), Answer::Result(passing()));
    let (code, v) = cli(r.port, &proj, &home, &[]);
    stop.store(true, Ordering::SeqCst);
    h.join().unwrap();
    assert_eq!((code, v["id"].as_str()), (0, Some("test-2")), "{v}");
    assert_eq!(get(&r.base, "/gate/test?id=test-1")["numPassed"], 2, "the first run is still readable");
    let op = seen.lock().unwrap().test_op.clone().unwrap();
    assert_eq!(op["roots"], json!(["ReplicatedStorage/TS", "ServerScriptService/TS"]));
    assert_eq!(op["testPathPattern"], json!([]));
    assert!(op["testNamePattern"].is_null());
}

/// `gate test --tier engine --then-studio`: the fake r-engine routes the server spec (blocked),
/// and one test place runs exactly that file; its results come back as `tier: "studio"` and the
/// run records as partial.
#[test]
#[cfg(any(windows, target_os = "macos"))] // starts hidden Studios
fn then_studio_runs_routed_files_in_one_test_place_and_merges_results() {
    let home = temp_home("thenstudio");
    let proj = project(&home, RUNTIME);
    // every root is trusted, so only the blocked file is routed
    let git = |args: &[&str]| assert!(std::process::Command::new("git").args(args).current_dir(&proj).output().unwrap().status.success(), "git {args:?}");
    git(&["init", "-q"]);
    git(&["config", "user.name", "test"]);
    git(&["config", "user.email", "test@localhost"]);
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "one"]);
    let fake_engine = fake_studio().parent().unwrap().join(format!("gate-fake-rengine{}", std::env::consts::EXE_SUFFIX));
    assert!(fake_engine.is_file(), "cargo build --example gate-fake-rengine");
    let plan = home.join("plan.json");
    std::fs::write(&plan, json!({"TS/data.spec": {"kind": "blocked"}}).to_string()).unwrap();
    let r = start(&home, |_| {});
    let studio_result = json!({
        "numPassed": 1, "numFailed": 0, "numPending": 0, "numTodo": 0, "numTotal": 1, "numSuites": 1, "numFailedSuites": 0,
        "tests": [{"file": "TS/data.spec", "name": "data unions", "status": "passed", "failureMessages": [], "durationMs": 4}],
        "suites": [{"file": "TS/data.spec"}],
    });
    let (seen, stop, h) = plugin(&r, json!(["test"]), Answer::Result(studio_result));
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_gate"))
        .env("GATE_TIME_SCALE", scale().to_string())
        .args(["test", "--tier", "engine", "--then-studio", "--json", "--port", &r.port.to_string()])
        .current_dir(&proj)
        .env("USERPROFILE", &home)
        .env("HOME", &home)
        .env("GATE_RENGINE", &fake_engine)
        .env("GATE_FAKE_RENGINE_PLAN", &plan)
        .output()
        .unwrap();
    stop.store(true, Ordering::SeqCst);
    h.join().unwrap();
    let v: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|_| panic!("{} {}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)));
    assert_eq!(out.status.code(), Some(0), "{v}");
    // the Studio run got exactly the routed file
    let op = seen.lock().unwrap().test_op.clone().unwrap();
    assert_eq!(op["roots"], json!(["ServerScriptService/TS"]), "{op}");
    assert_eq!(op["testPathPattern"], json!([r"(^|/)TS/data\.spec$"]));
    // merged: the engine's own file and the Studio one, each with its tier
    let tiers: Vec<(&str, &str)> = v["tests"].as_array().unwrap().iter().map(|t| (t["file"].as_str().unwrap(), t["tier"].as_str().unwrap())).collect();
    assert_eq!(tiers, vec![("TS/ecs/spin.spec", "engine"), ("TS/data.spec", "studio")], "{v}");
    let data = v["files"].as_array().unwrap().iter().find(|f| f["file"] == "TS/data.spec").unwrap();
    assert_eq!((data["tier"].as_str(), data["studio"].as_str()), (Some("studio"), Some("passed")), "{v}");
    assert_eq!((v["complete"].as_bool(), v["numTotal"].as_u64()), (Some(true), Some(2)));
    assert_eq!(v["studio"]["id"], "test-1");
    // recorded, as a partial run
    assert_eq!(v["tested"]["partial"], true, "{v}");
    assert_cleaned(&r, "test-1");
    wait_until_fakes_gone(&r, "test-1");
}

#[test]
#[cfg(any(windows, target_os = "macos"))] // starts hidden Studios
fn then_studio_runs_roots_sharing_a_jest_path_apart_and_records_one_tested() {
    let home = temp_home("thenstudio2");
    let proj = project(&home, RUNTIME);
    // the server root gets its own ecs/spin.spec: Jest path TS/ecs/spin.spec in both TS roots
    std::fs::create_dir_all(proj.join("out/server/ecs")).unwrap();
    std::fs::write(proj.join("out/server/ecs/spin.spec.luau"), "return nil\n").unwrap();
    let git = |args: &[&str]| assert!(std::process::Command::new("git").args(args).current_dir(&proj).output().unwrap().status.success(), "git {args:?}");
    git(&["init", "-q"]);
    git(&["config", "user.name", "test"]);
    git(&["config", "user.email", "test@localhost"]);
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "one"]);
    let fake_engine = fake_studio().parent().unwrap().join(format!("gate-fake-rengine{}", std::env::consts::EXE_SUFFIX));
    assert!(fake_engine.is_file(), "cargo build --example gate-fake-rengine");
    let plan = home.join("plan.json");
    // the fake answers by Jest path: both roots' TS/ecs/spin.spec come back blocked
    std::fs::write(&plan, json!({"TS/ecs/spin.spec": {"kind": "blocked"}}).to_string()).unwrap();
    let r = start(&home, |_| {});
    let result = |status: &str| json!({
        "numPassed": u64::from(status == "passed"), "numFailed": u64::from(status == "failed"), "numPending": 0, "numTodo": 0, "numTotal": 1, "numSuites": 1, "numFailedSuites": u64::from(status == "failed"),
        "tests": [{"file": "TS/ecs/spin.spec", "name": "spins", "status": status, "failureMessages": if status == "failed" { vec!["Expected: 1"] } else { vec![] }, "durationMs": 4}],
        "suites": [{"file": "TS/ecs/spin.spec"}],
    });
    // ReplicatedStorage/TS sorts first: its run passes, the server root's fails
    let (seen_a, stop_a, ha) = plugin(&r, json!(["test"]), Answer::Result(result("passed")));
    let mut cli = std::process::Command::new(env!("CARGO_BIN_EXE_gate"))
        .env("GATE_TIME_SCALE", scale().to_string())
        .args(["test", "--tier", "engine", "--then-studio", "--json", "--port", &r.port.to_string()])
        .current_dir(&proj)
        .env("USERPROFILE", &home)
        .env("HOME", &home)
        .env("GATE_RENGINE", &fake_engine)
        .env("GATE_FAKE_RENGINE_PLAN", &plan)
        .env("GATE_ENGINE_FREE_RAM_MB", "64000")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // the second run's test place boots only after the first is answered
    let t = Instant::now();
    while seen_a.lock().unwrap().test_op.is_none() {
        assert!(t.elapsed() < Duration::from_secs(60).mul_f64(scale()), "the first Studio run never started");
        std::thread::sleep(Duration::from_millis(30));
    }
    let (seen_b, stop_b, hb) = plugin(&r, json!(["test"]), Answer::Result(result("failed")));
    let mut stdout = String::new();
    std::io::Read::read_to_string(cli.stdout.as_mut().unwrap(), &mut stdout).unwrap();
    let mut stderr = String::new();
    std::io::Read::read_to_string(cli.stderr.as_mut().unwrap(), &mut stderr).unwrap();
    let code = cli.wait().unwrap().code();
    stop_a.store(true, Ordering::SeqCst);
    stop_b.store(true, Ordering::SeqCst);
    ha.join().unwrap();
    hb.join().unwrap();
    let v: Value = serde_json::from_str(stdout.trim()).unwrap_or_else(|_| panic!("{stdout} {stderr}"));
    assert_eq!(code, Some(2), "{v} {stderr}");
    let op_a = seen_a.lock().unwrap().test_op.clone().unwrap();
    let op_b = seen_b.lock().unwrap().test_op.clone().unwrap();
    assert_eq!((op_a["roots"].clone(), op_b["roots"].clone()), (json!(["ReplicatedStorage/TS"]), json!(["ServerScriptService/TS"])), "{op_a} {op_b}");
    assert_eq!(op_a["testPathPattern"], json!([r"(^|/)TS/ecs/spin\.spec$"]));
    // each file takes its own root's result
    let f = |inst: &str| v["files"].as_array().unwrap().iter().find(|f| f["instance"] == inst).unwrap().clone();
    assert_eq!(f("ReplicatedStorage/TS/ecs/spin.spec")["studio"], "passed", "{v}");
    assert_eq!(f("ServerScriptService/TS/ecs/spin.spec")["studio"], "failed", "{v}");
    assert_eq!(f("ServerScriptService/TS/data.spec")["tier"], "engine", "{v}");
    assert_eq!((v["numTotal"].as_u64(), v["numFailed"].as_u64(), v["complete"].as_bool()), (Some(3), Some(1), Some(true)), "{v}");
    assert_eq!(v["studio"]["runs"].as_array().unwrap().len(), 2, "{v}");
    // recorded once, from both runs together (engine::combined)
    assert_eq!((v["tested"]["partial"].as_bool(), v["tested"]["copies"].is_array()), (Some(true), true), "{v}");
}

/// A test Studio that doesn't start the run ends it at once, exit 1 and `notStarted`, never at
/// --timeout: run mode that says it never started (through the edit side), and a plugin that
/// says it reports its start (`testStart`) but never does, past serve's start limit. Under
/// `--tier auto` such a Studio run leaves the routed files not run: the engine results stand.
#[test]
#[cfg(any(windows, target_os = "macos"))] // starts hidden Studios
fn a_test_studio_that_never_starts_the_run_ends_it_at_once() {
    let home = temp_home("notstarted");
    let proj = project(&home, RUNTIME);
    let r = start(&home, |c| c.test_start = Duration::from_secs(1));
    let long = Duration::from_secs(60).mul_f64(scale());

    // run mode gave up and the edit side said so
    let (_, stop, h) = plugin(&r, json!(["test", "testStart"]), Answer::NotStarted);
    let t = Instant::now();
    let (code, v) = cli(r.port, &proj, &home, &["--timeout", "3000"]);
    stop.store(true, Ordering::SeqCst);
    h.join().unwrap();
    assert_eq!(code, 1, "{v}");
    let e = v["error"].as_str().unwrap();
    assert!(e.contains("the test Studio didn't start the run") && e.contains("no test args"), "{e}");
    assert_eq!((v["notStarted"].as_bool(), v["numFailed"].as_u64().unwrap_or(0)), (Some(true), 0), "{v}");
    assert!(t.elapsed() < long, "{:?}", t.elapsed());
    assert_cleaned(&r, v["id"].as_str().unwrap());
    wait_until_fakes_gone(&r, v["id"].as_str().unwrap());

    // the plugin took the op and run mode never said it began: serve's start limit ends it
    let (seen, stop, h) = plugin(&r, json!(["test", "testStart"]), Answer::Silent);
    let t = Instant::now();
    let (code, v) = cli(r.port, &proj, &home, &["--timeout", "3000"]);
    stop.store(true, Ordering::SeqCst);
    h.join().unwrap();
    assert!(seen.lock().unwrap().test_op.is_some(), "the plugin took the op");
    assert_eq!((code, v["notStarted"].as_bool()), (1, Some(true)), "{v}");
    assert!(v["error"].as_str().unwrap().contains("run mode didn't begin in"), "{v}");
    assert!(t.elapsed() < long, "{:?}", t.elapsed());
    assert_cleaned(&r, v["id"].as_str().unwrap());
    wait_until_fakes_gone(&r, v["id"].as_str().unwrap());

    // run mode said it began: a later failure is Jest's, even one the edit side marks notStarted
    let (_, stop, h) = plugin(&r, json!(["test", "testStart"]), Answer::BeganThenFailed);
    let (code, v) = cli(r.port, &proj, &home, &["--timeout", "3000"]);
    stop.store(true, Ordering::SeqCst);
    h.join().unwrap();
    assert_eq!(code, 1, "{v}");
    assert_ne!(v["notStarted"].as_bool(), Some(true), "{v}");
    assert!(v["error"].as_str().unwrap().contains("couldn't run Jest: ExecuteRunModeAsync failed"), "{v}");
    assert_cleaned(&r, v["id"].as_str().unwrap());
    wait_until_fakes_gone(&r, v["id"].as_str().unwrap());

    // run mode's own error result arrives before its started post (they run side by side): run
    // mode had its args, so it began, and the error is Jest's
    let (_, stop, h) = plugin(&r, json!(["test", "testStart"]), Answer::Result(json!({"error": "Jest blew up"})));
    let (code, v) = cli(r.port, &proj, &home, &["--timeout", "3000"]);
    stop.store(true, Ordering::SeqCst);
    h.join().unwrap();
    assert_eq!(code, 1, "{v}");
    assert_ne!(v["notStarted"].as_bool(), Some(true), "{v}");
    assert!(v["error"].as_str().unwrap().contains("couldn't run Jest: Jest blew up"), "{v}");
    assert_cleaned(&r, v["id"].as_str().unwrap());
    wait_until_fakes_gone(&r, v["id"].as_str().unwrap());

    // --tier auto: the routed file isn't run, not failed; the engine's results stand (exit 0)
    let git = |args: &[&str]| assert!(std::process::Command::new("git").args(args).current_dir(&proj).output().unwrap().status.success(), "git {args:?}");
    git(&["init", "-q"]);
    git(&["config", "user.name", "test"]);
    git(&["config", "user.email", "test@localhost"]);
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "one"]);
    let fake_engine = fake_studio().parent().unwrap().join(format!("gate-fake-rengine{}", std::env::consts::EXE_SUFFIX));
    assert!(fake_engine.is_file(), "cargo build --example gate-fake-rengine");
    let plan = home.join("plan.json");
    std::fs::write(&plan, json!({"TS/data.spec": {"kind": "blocked"}}).to_string()).unwrap();
    let (_, stop, h) = plugin(&r, json!(["test", "testStart"]), Answer::NotStarted);
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_gate"))
        .env("GATE_TIME_SCALE", scale().to_string())
        .args(["test", "--tier", "auto", "--json", "--port", &r.port.to_string()])
        .current_dir(&proj)
        .env("USERPROFILE", &home)
        .env("HOME", &home)
        .env("GATE_RENGINE", &fake_engine)
        .env("GATE_FAKE_RENGINE_PLAN", &plan)
        .output()
        .unwrap();
    stop.store(true, Ordering::SeqCst);
    h.join().unwrap();
    let v: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|_| panic!("{} {}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)));
    assert_eq!(out.status.code(), Some(0), "{v}");
    let data = v["files"].as_array().unwrap().iter().find(|f| f["file"] == "TS/data.spec").unwrap();
    assert_eq!((data["tier"].as_str(), data["studio"].as_str()), (Some("none"), Some("notRun")), "{v}");
    assert_eq!((v["studio"]["ran"].as_bool(), v["numFailed"].as_u64(), v["complete"].as_bool()), (Some(false), Some(0), Some(false)), "{v}");
    assert!(v["studio"]["reason"].as_str().unwrap().contains("didn't start the run"), "{v}");
}

/// While the CPU is busy serve waits on a start, but only up to three times its limit.
#[test]
#[cfg(any(windows, target_os = "macos"))] // starts hidden Studios
fn a_busy_cpu_stretches_the_start_limit_only_so_far() {
    let home = temp_home("startbusy");
    let proj = project(&home, RUNTIME);
    let r = start(&home, |c| {
        c.test_start = Duration::from_secs(1);
        c.cpu_load = Arc::new(|| Some(100.0));
    });
    let limit = gate::patience(Duration::from_secs(1));
    let (_, stop, h) = plugin(&r, json!(["test", "testStart"]), Answer::Silent);
    let t = Instant::now();
    let (code, v) = cli(r.port, &proj, &home, &["--timeout", "3000"]);
    stop.store(true, Ordering::SeqCst);
    h.join().unwrap();
    assert_eq!((code, v["notStarted"].as_bool()), (1, Some(true)), "{v}");
    assert!(v["error"].as_str().unwrap().contains("run mode didn't begin in"), "{v}");
    assert!(t.elapsed() > limit * 3 && t.elapsed() < Duration::from_secs(60).mul_f64(scale()), "{:?}", t.elapsed());
    assert_cleaned(&r, v["id"].as_str().unwrap());
    wait_until_fakes_gone(&r, v["id"].as_str().unwrap());
}

fn wait_until_fakes_gone(r: &Running, id: &str) {
    let t = Instant::now();
    while fakes_for(&r.home, id) > 0 {
        assert!(t.elapsed() < Duration::from_secs(10).mul_f64(scale()), "the fake Studio is still running");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
#[cfg(any(windows, target_os = "macos"))] // starts hidden Studios
fn failures_exit_2_and_errors_exit_1() {
    let home = temp_home("fail");
    let proj = project(&home, RUNTIME);
    let r = start(&home, |_| {});

    // a failing test and a spec file that failed to load: exit 2, with the failures listed
    let failing = json!({
        "numPassed": 1, "numFailed": 1, "numPending": 0, "numTodo": 0, "numTotal": 2, "numSuites": 3, "numFailedSuites": 2,
        "tests": [
            {"file": "TS/ecs/spin.spec", "name": "spin turns", "status": "passed", "failureMessages": []},
            {"file": "TS/ecs/spin.spec", "name": "spin stops", "status": "failed", "failureMessages": ["\u{1b}[31mExpected: 1\u{1b}[39m"]},
        ],
        "suites": [{"file": "TS/ecs/spin.spec"}, {"file": "TS/data.spec", "error": "Requested module experienced an error while loading"}],
    });
    let (_, stop, h) = plugin(&r, json!(["test"]), Answer::Result(failing));
    let (code, v) = cli(r.port, &proj, &home, &[]);
    stop.store(true, Ordering::SeqCst);
    h.join().unwrap();
    assert_eq!((code, v["exitCode"].as_i64()), (2, Some(2)), "{v}");
    assert_eq!(v["failures"], json!([{"file": "TS/ecs/spin.spec", "test": "spin stops", "message": "Expected: 1"}]));
    assert_eq!(v["suiteErrors"][0]["file"], "TS/data.spec");
    assert_cleaned(&r, v["id"].as_str().unwrap());

    // Jest itself couldn't run in the place: exit 1 with its error
    let (_, stop, h) = plugin(&r, json!(["test"]), Answer::Result(json!({"error": "loadstring is off"})));
    let (code, v) = cli(r.port, &proj, &home, &[]);
    stop.store(true, Ordering::SeqCst);
    h.join().unwrap();
    assert_eq!(code, 1, "{v}");
    assert!(v["error"].as_str().unwrap().contains("loadstring is off"), "{v}");

    // no test ran: exit 1
    let none = json!({"numPassed": 0, "numFailed": 0, "numTotal": 0, "numSuites": 0, "numFailedSuites": 0, "tests": [], "suites": []});
    let (_, stop, h) = plugin(&r, json!(["test"]), Answer::Result(none));
    let (code, v) = cli(r.port, &proj, &home, &["-t", "nothing matches this"]);
    stop.store(true, Ordering::SeqCst);
    h.join().unwrap();
    assert_eq!((code, v["numTotal"].as_u64()), (1, Some(0)), "{v}");

    // the run hangs: --timeout stops the Studio, exit 1
    let (_, stop, h) = plugin(&r, json!(["test"]), Answer::Silent);
    let t = Instant::now();
    let (code, v) = cli(r.port, &proj, &home, &["--timeout", "1"]);
    stop.store(true, Ordering::SeqCst);
    h.join().unwrap();
    assert_eq!(code, 1, "{v}");
    assert!(v["error"].as_str().unwrap().contains("didn't finish within 1 s"), "{v}");
    assert!(t.elapsed() < Duration::from_secs(20).mul_f64(scale()));
    assert_cleaned(&r, v["id"].as_str().unwrap());
    wait_until_fakes_gone(&r, v["id"].as_str().unwrap());

    // a plugin older than gate test (no "test" feature): exit 1, saying how to update it
    let (_, stop, h) = plugin(&r, json!([]), Answer::Silent);
    let (code, v) = cli(r.port, &proj, &home, &[]);
    stop.store(true, Ordering::SeqCst);
    h.join().unwrap();
    assert_eq!(code, 1, "{v}");
    assert!(v["error"].as_str().unwrap().contains("gate plugin install"), "{v}");
    assert_cleaned(&r, v["id"].as_str().unwrap());
}

#[test]
#[cfg(any(windows, target_os = "macos"))] // starts hidden Studios
fn boot_timeout_and_full_budget_exit_1() {
    let home = temp_home("boot");
    let proj = project(&home, RUNTIME);
    std::fs::create_dir_all(home.join("logs")).unwrap();
    let r = start(&home, |c| c.boot_timeout = Duration::from_secs(2));
    // no plugin ever begins: the watchdog kills the Studio and the log tail comes back
    let logs = home.join("logs");
    let writer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(500));
        std::fs::write(logs.join("studio_test.log"), "starting\nsign-in dialog is up\n").unwrap();
    });
    let (code, v) = cli(r.port, &proj, &home, &["--sound"]);
    writer.join().unwrap();
    assert_eq!(code, 1, "{v}");
    let e = v["error"].as_str().unwrap();
    // `--sound` was asked for, and is said loudly
    assert!(v["warnings"][0].as_str().unwrap().contains("starts with sound, as asked"), "{v}");
    // serve retried the boot once (the run survived the kill and relaunch) before giving up
    assert!(e.contains("boot timeout") && e.contains("twice") && e.contains("sign-in dialog is up"), "{e}");
    // its Studio started: not a refusal
    assert!(v["refused"].is_null(), "{v}");
    assert_cleaned(&r, v["id"].as_str().unwrap());
    drop(r);

    // not enough RAM: exit 1 with the budget's numbers, and nothing left registered (and no
    // stale entry: the run removed its place)
    let home = temp_home("budget");
    let proj = project(&home, RUNTIME);
    let r = start(&home, |c| {
        c.budget.min_free_after_launch_mb = 8192;
        c.free_ram = Arc::new(|| Ok(1024));
    });
    let (code, v) = cli(r.port, &proj, &home, &[]);
    assert_eq!(code, 1, "{v}");
    assert!(v["error"].as_str().unwrap().contains("not enough free RAM"), "{v}");
    // marked as never started, for --tier auto's follow-up
    assert_eq!(v["refused"], true, "{v}");
    assert_cleaned(&r, v["id"].as_str().unwrap());
}

/// A test Studio at the sign-in page ends the run with that reason, not at its boot timeouts; the
/// next run fails at once, and `--force` starts one all the same.
#[test]
#[cfg(windows)] // starts hidden Studios
fn a_signed_out_test_studio_ends_the_run_and_the_next_fails_at_once() {
    let home = temp_home("signedout");
    let proj = project(&home, RUNTIME);
    let logs = home.join("logs");
    std::fs::create_dir_all(&logs).unwrap();
    let r = start(&home, |_| ());
    // plays Studio: for each test place that boots, a log with its command line and the sign-in
    // page (a made-up line)
    let (base, dot, stop) = (r.base.clone(), home.join(".gate"), Arc::new(AtomicBool::new(false)));
    let s2 = stop.clone();
    let writer = std::thread::spawn(move || {
        let mut seen: Vec<String> = vec![];
        while !s2.load(Ordering::SeqCst) {
            let list = get(&base, "/gate/copies");
            for id in list["copies"].as_array().unwrap().iter().filter(|c| c["state"] == "booting").filter_map(|c| c["id"].as_str()) {
                if !seen.iter().any(|s| s == id) {
                    let file = Copies::new(&dot).file(id);
                    let log = format!("Command line:\nX.exe {}\n\n[FLog::QuickSignInUtil] Starting awaitQuickSignIn: code=MADEUP\n", file.display());
                    std::fs::write(logs.join(format!("1_Studio_{id}_last.log")), log).unwrap();
                    seen.push(id.to_string());
                }
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        seen.len()
    });
    let words = "Studio is signed out: sign in to Roblox Studio on this PC";
    for (args, started) in [(&[][..], "the test Studio stopped: "), (&[], ""), (&["--force"], "the test Studio stopped: ")] {
        let (code, v) = cli(r.port, &proj, &home, args);
        assert_eq!(code, 1, "{v}");
        let e = v["error"].as_str().unwrap();
        assert!(e.starts_with(&format!("{started}{words}")) && !e.contains("MADEUP"), "{args:?}: {e}");
        assert_cleaned(&r, v["id"].as_str().unwrap());
    }
    stop.store(true, Ordering::SeqCst);
    assert_eq!(writer.join().unwrap(), 2, "the refused run started a Studio, or one was retried");
}

/// Below the hard floor the watchdog stops a `gate test` Studio mid-run (12-05: the PC ran out
/// with test Studios nobody could stop): the run ends at once, exit 1, with the reason and what
/// to do, not at its --timeout.
#[test]
#[cfg(any(windows, target_os = "macos"))] // starts hidden Studios
fn a_test_studio_stopped_below_the_hard_floor_fails_the_run_with_the_reason() {
    let home = temp_home("hardfloor");
    let proj = project(&home, RUNTIME);
    let free = Arc::new(std::sync::atomic::AtomicU64::new(64 * 1024));
    let f2 = free.clone();
    let r = start(&home, move |c| c.free_ram = Arc::new(move || Ok(f2.load(Ordering::Relaxed))));
    let (seen, stop, h) = plugin(&r, json!(["test"]), Answer::Silent);
    let (port, p2, h2) = (r.port, proj.clone(), home.clone());
    let t = Instant::now();
    let run = std::thread::spawn(move || cli(port, &p2, &h2, &["--timeout", "600"]));
    while seen.lock().unwrap().test_op.is_none() {
        assert!(t.elapsed() < Duration::from_secs(60).mul_f64(scale()), "the run never started");
        std::thread::sleep(Duration::from_millis(30));
    }
    free.store(1024, Ordering::Relaxed);
    let (code, v) = run.join().unwrap();
    stop.store(true, Ordering::SeqCst);
    h.join().unwrap();
    assert_eq!(code, 1, "{v}");
    let e = v["error"].as_str().unwrap();
    assert!(e.contains("hard floor") && e.contains("gate test --wait"), "{e}");
    assert!(t.elapsed() < Duration::from_secs(300), "ended by its --timeout, not the watchdog");
    assert_cleaned(&r, v["id"].as_str().unwrap());
}

/// `gate test --wait` with RAM short: the run is `waiting`, with what for (memory, the
/// numbers), and goes on once memory frees; the finished run carries no `waiting`.
#[test]
#[cfg(any(windows, target_os = "macos"))] // starts hidden Studios
fn a_run_with_wait_waits_for_memory_and_says_so() {
    let home = temp_home("waitmem");
    let proj = project(&home, RUNTIME);
    let free = Arc::new(std::sync::atomic::AtomicU64::new(1024));
    let f2 = free.clone();
    let r = start(&home, move |c| {
        c.budget.min_free_after_launch_mb = 8192;
        c.free_ram = Arc::new(move || Ok(f2.load(Ordering::Relaxed)));
    });
    let (_seen, stop, h) = plugin(&r, json!(["test"]), Answer::Result(passing()));
    let (port, p2, h2) = (r.port, proj.clone(), home.clone());
    let run = std::thread::spawn(move || cli(port, &p2, &h2, &["--wait"]));
    // the run's place shows in the copies; its run says what it waits for
    let t = Instant::now();
    let waiting = loop {
        assert!(t.elapsed() < Duration::from_secs(60).mul_f64(scale()), "the run never said it waits");
        let list = get(&r.base, "/gate/copies");
        if let Some(id) = list["copies"].as_array().unwrap().iter().find(|c| c["kind"] == "test").and_then(|c| c["id"].as_str()) {
            let v = get(&r.base, &format!("/gate/test?id={id}"));
            if v["state"] == "waiting" {
                break v;
            }
        }
        std::thread::sleep(Duration::from_millis(30));
    };
    let w = waiting["waiting"].as_str().unwrap_or_default();
    assert!(w.starts_with("waiting for memory: not enough free RAM") && w.contains("1024 MB free"), "{waiting}");
    free.store(64 * 1024, Ordering::Relaxed);
    let (code, v) = run.join().unwrap();
    stop.store(true, Ordering::SeqCst);
    h.join().unwrap();
    assert_eq!(code, 0, "{v}");
    assert!(v["waiting"].is_null(), "{v}");
    assert_cleaned(&r, v["id"].as_str().unwrap());
}

/// `gate test --wait` with RAM short takes a place in serve's queue (kind `test`, with who asked),
/// shows its place in the run, and when its CLI stops polling the run leaves the queue and ends
/// with nothing run; its test place is removed.
#[test]
#[cfg(any(windows, target_os = "macos"))] // starts hidden Studios
fn a_gate_test_waiting_for_memory_queues_and_ends_when_its_cli_stops_polling() {
    let home = temp_home("waitgone");
    let proj = project(&home, RUNTIME);
    let r = start(&home, |c| {
        c.budget.min_free_after_launch_mb = 8192;
        c.free_ram = Arc::new(|| Ok(1024));
        c.queue_keep = Duration::from_millis(500);
    });
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_gate"))
        .env("GATE_TIME_SCALE", scale().to_string())
        .env("GATE_AGENT", "tester-7")
        .args(["test", "--wait", "--json", "--port", &r.port.to_string()])
        .current_dir(&proj)
        .env("USERPROFILE", &home)
        .env("HOME", &home)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let t = Instant::now();
    let (id, _first) = loop {
        let list = get(&r.base, "/gate/copies");
        assert!(t.elapsed() < Duration::from_secs(60).mul_f64(scale()), "the run never queued");
        let q = list["queue"].as_array().cloned().unwrap_or_default();
        if let Some(e) = q.first() {
            assert_eq!((e["kind"].as_str(), e["waitingFor"].as_str(), e["requester"]["label"].as_str()), (Some("test"), Some("memory"), Some("tester-7")), "{list}");
            let id = e["id"].as_str().unwrap().to_string();
            break (id.clone(), get(&r.base, &format!("/gate/test?id={id}")));
        }
        std::thread::sleep(Duration::from_millis(30));
    };
    let t = Instant::now();
    let run = loop {
        let v = get(&r.base, &format!("/gate/test?id={id}"));
        if v["queue"]["position"].as_u64() == Some(1) {
            break v;
        }
        assert!(t.elapsed() < Duration::from_secs(30).mul_f64(scale()), "the run never showed its place: {v}");
        std::thread::sleep(Duration::from_millis(30));
    };
    assert_eq!(run["state"], "waiting", "{run}");
    // the CLI goes away: nobody polls the run any more
    let _ = child.kill();
    let _ = child.wait();
    std::thread::sleep(Duration::from_millis(500) + Duration::from_secs(3));
    let list = get(&r.base, "/gate/copies");
    assert!(list["queue"].as_array().unwrap().is_empty(), "{list}");
    let v = get(&r.base, &format!("/gate/test?id={id}"));
    assert_eq!(v["state"], "done", "{v}");
    assert!(v["error"].as_str().unwrap_or("").contains("stopped asking"), "{v}");
    assert_eq!(v["refused"], true, "{v}");
    let t = Instant::now();
    while Copies::new(&r.home.join(".gate")).dir(&id).exists() && t.elapsed() < Duration::from_secs(30).mul_f64(scale()) {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_cleaned(&r, &id);
}

/// Test Studios take no copy slot: with every slot taken (here maxStudios 0) a run still goes,
/// and the budget counts it apart from copies while it runs.
#[test]
#[cfg(any(windows, target_os = "macos"))] // starts hidden Studios
fn test_studios_take_no_copy_slot() {
    let home = temp_home("noslot");
    let proj = project(&home, RUNTIME);
    let r = start(&home, |c| c.budget.max_studios = 0);
    let (_seen, stop, h) = plugin(&r, json!(["test"]), Answer::Result(passing()));
    let base = r.base.clone();
    let watcher = std::thread::spawn(move || {
        // the budget while the test Studio runs: no copy Studio, one test Studio
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(30).mul_f64(scale()) {
            let list = get(&base, "/gate/copies");
            let b = list["budget"].clone();
            if b["testStudios"] == 1 {
                // a live run's place is never stale (gate copy prune leaves it alone)
                assert!(list["copies"].as_array().unwrap().iter().all(|c| c["stale"] == false), "{list}");
                return Some(b);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        None
    });
    let (code, v) = cli(r.port, &proj, &home, &[]);
    stop.store(true, Ordering::SeqCst);
    h.join().unwrap();
    assert_eq!(code, 0, "{v}");
    let b = watcher.join().unwrap().expect("the budget never showed the test Studio");
    assert_eq!((b["studios"].as_u64(), b["testStudios"].as_u64(), b["maxStudios"].as_u64()), (Some(0), Some(1), Some(0)), "{b}");
    assert_cleaned(&r, v["id"].as_str().unwrap());
}

#[test]
fn bad_projects_and_no_serve_fail_before_any_studio() {
    let home = temp_home("bad");
    // a dead port: nothing listens there
    let dead = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    // RuntimeLib changed upstream: refused before serve is even asked
    let proj = project(&home, "return {}\n-- if _G[module] ~= nil then\n");
    let (code, v) = cli(dead, &proj, &home, &[]);
    assert_eq!(code, 1, "{v}");
    assert!(v["error"].as_str().unwrap().contains("RuntimeLib changed"), "{v}");
    // a good project but no serve
    std::fs::write(proj.join("include/RuntimeLib.lua"), RUNTIME).unwrap();
    let (code, v) = cli(dead, &proj, &home, &[]);
    assert_eq!(code, 1, "{v}");
    assert!(v["error"].as_str().unwrap().contains("needs a running gate serve"), "{v}");
    // no specs
    std::fs::remove_file(proj.join("out/shared/ecs/spin.spec.luau")).unwrap();
    std::fs::remove_file(proj.join("out/server/data.spec.luau")).unwrap();
    let (code, v) = cli(dead, &proj, &home, &[]);
    assert_eq!(code, 1, "{v}");
    assert!(v["error"].as_str().unwrap().contains("no spec modules"), "{v}");
    let _ = std::fs::remove_dir_all(&home);
}

/// A test copy never takes a worktree's `gate push`, and a serve restart removes test places a
/// dead serve left.
#[test]
fn test_places_stay_out_of_push_routing_and_are_swept() {
    let home = temp_home("route");
    let copies = Copies::new(&home.join(".gate"));
    let e = gate::testrun::create_copy(&copies, &home.join("p.json"), 0).unwrap();
    assert!(gate::testrun::is_test(&e) && e.worktree.is_none() && e.source_place == 0);
    let again = copies.get(&e.id).unwrap().unwrap();
    assert!(gate::testrun::is_test(&again), "the kind survives the registry: {again:?}");
    assert_eq!(gate::testrun::create_copy(&copies, &home.join("p.json"), 0).unwrap().id, "test-2");
    assert_eq!(gate::testrun::create_copy(&copies, &home.join("p.json"), 7).unwrap().id, "test-7");
    // a Studio killed with its serve leaves the lock file: the sweep removes it anyway
    std::fs::write(e.lock_file(), b"").unwrap();
    let swept = gate::testrun::remove_stale(&copies);
    assert_eq!(swept, vec!["test-1".to_string(), "test-2".to_string(), "test-7".to_string()]);
    assert!(copies.load().unwrap().copies.is_empty() && !copies.dir("test-1").exists());
    let _ = std::fs::remove_dir_all(&home);
}

// ---------------------------------------------------------------------------------------------
// gate test --copy

/// A copy `a` of place 1 for [`project`] (now a git worktree with a default project), its
/// Studio (the fake) up through serve, and a thread playing its Gate plugin.
struct CopyRig {
    r: Running,
    proj: PathBuf,
    file: PathBuf,
    before: Vec<u8>,
    pid: u64,
    /// Outbox answers that weren't empty: jobs (writes to the edit DataModel) and test ops.
    jobs: Arc<Mutex<Vec<Value>>>,
    tests: Arc<Mutex<Vec<Value>>>,
    /// What run mode fetched for the last run.
    files: Arc<Mutex<Value>>,
    answer: Arc<Mutex<Answer>>,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Drop for CopyRig {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn copy_rig(name: &str, features: Value) -> CopyRig {
    let home = temp_home(name);
    let proj = project(&home, RUNTIME);
    std::fs::write(
        proj.join("default.project.json"),
        r#"{"name":"g","servePlaceIds":[1],"globIgnorePaths":["**/*.spec.luau"],"tree":{"$className":"DataModel","ReplicatedStorage":{"$className":"ReplicatedStorage","TS":{"$path":"out/shared"}}}}"#,
    )
    .unwrap();
    assert!(std::process::Command::new("git").args(["init", "-q"]).current_dir(&proj).output().unwrap().status.success());
    let (top, _) = gate::copies::worktree_of(&proj);
    let copies = Copies::new(&home.join(".gate"));
    let file = copies.file("a");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let before = gate::rbxl::set_marker(gate::testrun::TEMPLATE, &gate::rbxl::Marker { id: "a".into(), source_place: 1 }).unwrap();
    std::fs::write(&file, &before).unwrap();
    let entry: gate::copies::CopyEntry = serde_json::from_value(json!({
        "id": "a", "file": file, "sourcePlace": 1, "version": 7, "base": "00", "worktree": top, "commit": null,
        "created": "2026-12-11T00:00:00Z", "project": proj.join("default.project.json"), "tests": true,
    }))
    .unwrap();
    copies
        .update(|reg| {
            reg.copies.push(entry);
            Ok(())
        })
        .unwrap();
    let r = start(&home, |_| {});
    let (code, v) = post(&r.base, "/gate/studio/up", json!({"id": "a"}));
    assert_eq!(code, 200, "{v}");
    let pid = v["pid"].as_u64().unwrap();
    let (code, v) = post(
        &r.base,
        "/gate/begin",
        json!({"protocol": gate::PROTOCOL, "placeId": 0, "placeName": "gate-a", "client": "fake", "copy": {"id": "a", "sourcePlace": 1}, "features": features}),
    );
    assert_eq!(code, 200, "{v}");
    let session = v["session"].as_str().unwrap().to_string();
    post(&r.base, "/gate/scripts", json!({"session": session, "scripts": [], "initialDone": true}));
    let (jobs, tests, files) = (Arc::new(Mutex::new(vec![])), Arc::new(Mutex::new(vec![])), Arc::new(Mutex::new(Value::Null)));
    let (answer, stop) = (Arc::new(Mutex::new(Answer::Result(passing()))), Arc::new(AtomicBool::new(false)));
    let (base, j, t, f, a, s) = (r.base.clone(), jobs.clone(), tests.clone(), files.clone(), answer.clone(), stop.clone());
    let handle = std::thread::spawn(move || {
        while !s.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(30));
            let out = get(&base, &format!("/gate/outbox?session={session}"));
            if let Some(op) = out.get("test").filter(|t| t.is_object()) {
                t.lock().unwrap().push(op.clone());
                let (id, nonce) = (op["id"].as_str().unwrap(), op["nonce"].as_str().unwrap());
                // the run-mode side: only its own nonce gets the files
                assert!(get(&base, &format!("/gate/test/files?id={id}&nonce=other"))["error"].is_string());
                *f.lock().unwrap() = get(&base, &format!("/gate/test/files?id={id}&nonce={nonce}"));
                // run mode's plugin reports play, as in any playtest in a copy
                post(&base, "/gate/activity", json!({"id": "a"}));
                let answer = a.lock().unwrap().clone();
                let res = match answer {
                    Answer::Silent => continue,
                    Answer::Result(res) => {
                        post(&base, "/gate/test/result", json!({"id": id, "nonce": nonce, "result": res, "via": "run"}));
                        res
                    }
                    Answer::BeganThenFailed | Answer::NotStarted => {
                        if matches!(answer, Answer::BeganThenFailed) {
                            let (code, v) = post(&base, "/gate/test/started", json!({"id": id, "nonce": nonce}));
                            assert_eq!(code, 200, "{v}");
                        }
                        json!({"error": "ExecuteRunModeAsync failed", "notStarted": true})
                    }
                };
                post(&base, "/gate/test/result", json!({"id": id, "nonce": nonce, "result": res, "via": "edit"}));
            } else if let Some(job) = out["job"].as_u64() {
                j.lock().unwrap().push(out.clone());
                // a world job (no ops) reports no units
                let results: Vec<Value> = out["ops"].as_array().map(|o| o.iter().map(|_| json!({"ok": true})).collect()).unwrap_or_default();
                post(&base, "/gate/applied", json!({"session": session, "job": job, "results": results}));
            }
        }
    });
    let rig = CopyRig { r, proj, file, before, pid, jobs, tests, files, answer, stop, handle: Some(handle) };
    // the first push on connect goes in as for every copy
    let t = Instant::now();
    while rig.row()["firstPush"]["state"] != "pushed" || rig.jobs.lock().unwrap().is_empty() {
        assert!(t.elapsed() < Duration::from_secs(30).mul_f64(scale()), "no first push: {}", rig.row());
        std::thread::sleep(Duration::from_millis(30));
    }
    rig.jobs.lock().unwrap().clear();
    rig
}

impl CopyRig {
    fn row(&self) -> Value {
        get(&self.r.base, "/gate/copies")["copies"].as_array().unwrap().iter().find(|c| c["id"] == "a").cloned().unwrap()
    }

    fn test(&self, args: &[&str]) -> (i32, Value) {
        cli(self.r.port, &self.proj, &self.r.home, args)
    }

    /// The copy is as it was before the runs: same Studio, up, its session live, no job went
    /// into its edit DataModel, its file byte for byte the same, and no second Studio.
    fn untouched(&self) {
        let row = self.row();
        assert_eq!((row["state"].as_str(), row["pid"].as_u64(), row["lastKill"].is_null()), (Some("up"), Some(self.pid), true), "{row}");
        assert!(self.jobs.lock().unwrap().is_empty(), "a job went into the copy: {:?}", self.jobs.lock().unwrap());
        assert_eq!(std::fs::read(&self.file).unwrap(), self.before, "the copy's file changed");
        assert_eq!(fakes_for(&self.r.home, "a"), 1, "the copy's one Studio");
        let list = get(&self.r.base, "/gate/copies");
        assert_eq!(list["copies"].as_array().unwrap().len(), 1, "no test place: {list}");
        assert_eq!(std::fs::read_to_string(self.proj.join("include/RuntimeLib.lua")).unwrap(), RUNTIME);
    }
}

#[test]
#[cfg(any(windows, target_os = "macos"))] // starts hidden Studios
fn copy_tests_run_in_the_agents_copy_and_leave_it_as_it_was() {
    let rig = copy_rig("copy", json!(["test", "copyTest"]));
    // a first (empty) commit, so the run has a HEAD to record; the project's files stay untracked
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git").args(args).current_dir(&rig.proj).output().unwrap();
        assert!(out.status.success(), "git {args:?}");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    git(&["-c", "user.name=t", "-c", "user.email=t@localhost", "commit", "-q", "--allow-empty", "-m", "init"]);
    let head = git(&["rev-parse", "HEAD"]);

    // passing: exit 0, the output of plain gate test
    let (code, v) = rig.test(&["src/shared/ecs/spin.spec.ts", "-t", "spin", "--copy", "a"]);
    assert_eq!(code, 0, "{v}");
    // W5-stale-copy: the tested commit is recorded on the copy (dirty: the files are untracked)
    assert_eq!(v["tested"], json!({"commit": head, "dirty": true, "partial": true, "copies": ["a"]}), "{v}");
    let t = Copies::new(&rig.r.home.join(".gate")).get("a").unwrap().unwrap().tested.unwrap();
    assert_eq!((t.commit.as_str(), t.passed, t.partial, t.dirty, t.ran_in.as_str()), (head.as_str(), true, true, true, "copy"));
    assert_eq!((v["numPassed"].as_u64(), v["numFailed"].as_u64(), v["numTotal"].as_u64(), v["exitCode"].as_i64()), (Some(2), Some(0), Some(2), Some(0)), "{v}");
    assert_eq!((v["id"].as_str(), v["copy"].as_str(), v["studioName"].as_str(), v["target"].as_str()), (Some("run-1"), Some("a"), Some("gate-a.rbxl"), Some("copy:a")));
    assert!(v["bootMs"].is_null() && v["pushMs"].is_null() && v["runMs"].is_u64() && v["error"].is_null(), "{v}");
    assert_eq!(v["warnings"], json!([]));
    let op = rig.tests.lock().unwrap()[0].clone();
    assert_eq!(
        (&op["copy"], &op["roots"], &op["testPathPattern"], &op["testNamePattern"]),
        (&json!("a"), &json!(["ReplicatedStorage/TS"]), &json!([r"(^|/)TS/ecs/spin\.spec$"]), &json!("spin"))
    );
    // run mode alone gets the specs, Jest, the stubs and the patched RuntimeLib
    let files = rig.files.lock().unwrap().clone();
    let source = |path: &str| {
        let f = files["files"].as_array().unwrap().iter().find(|f| f["path"].as_array().unwrap().iter().map(|s| s.as_str().unwrap()).collect::<Vec<_>>().join("/") == path);
        f.unwrap_or_else(|| panic!("no {path}"))["source"].as_str().unwrap().to_string()
    };
    assert!(source("ReplicatedStorage/rbxts_include/RuntimeLib").contains("if false then -- roblox-ts#3011"));
    assert!(source("ReplicatedStorage/TS/jest.config").contains("testMatch"));
    source("ReplicatedStorage/TS/ecs/spin.spec");
    source("ServerScriptService/TS/data.spec");
    source("ReplicatedStorage/rbxts_include/node_modules/@rbxts/jest/src");
    // and what the plugin needs to take out modules the build no longer has
    assert!(files["mounts"].as_array().unwrap().contains(&json!(["ReplicatedStorage", "TS"])), "{}", files["mounts"]);
    assert_eq!(files["also"], json!([]));
    rig.untouched();
    // the files are gone with the run
    let (id, nonce) = (op["id"].as_str().unwrap(), op["nonce"].as_str().unwrap());
    assert!(get(&rig.r.base, &format!("/gate/test/files?id={id}&nonce={nonce}"))["error"].as_str().unwrap().contains("is over"));

    // the text output, and what the copy's world lacks from the test project on stderr
    std::fs::write(rig.proj.join("out/shared/extra.server.luau"), "print('only the test project maps this')").unwrap();
    let mut t: Value = serde_json::from_str(&std::fs::read_to_string(rig.proj.join("test.project.json")).unwrap()).unwrap();
    t["tree"]["ServerScriptService"]["Extra"] = json!({"$path": "out/shared/extra.server.luau"});
    std::fs::write(rig.proj.join("test.project.json"), t.to_string()).unwrap();
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_gate"))
        .env("GATE_TIME_SCALE", scale().to_string())
        .args(["test", "--port", &rig.r.port.to_string(), "--copy"])
        .current_dir(&rig.proj)
        .env("USERPROFILE", &rig.r.home)
        .env("HOME", &rig.r.home)
        .output()
        .unwrap();
    let (text, err) = (String::from_utf8_lossy(&out.stdout).to_string(), String::from_utf8_lossy(&out.stderr).to_string());
    assert_eq!(out.status.code(), Some(0), "{text}{err}");
    assert!(text.contains("Tests: 0 failed, 2 passed") && text.contains("Studio boot -, push -, run "), "{text}");
    assert!(err.contains("testing in your copy gate-a.rbxl") && err.contains("WARNING: ") && err.contains("Extra") && !text.contains("WARNING"), "{err}");

    // failing: exit 2, without naming the copy (this worktree has one)
    let failing = json!({
        "numPassed": 1, "numFailed": 1, "numTotal": 2, "numSuites": 1, "numFailedSuites": 1,
        "tests": [{"file": "TS/ecs/spin.spec", "name": "spin stops", "status": "failed", "failureMessages": ["Expected: 1"]}], "suites": [],
    });
    *rig.answer.lock().unwrap() = Answer::Result(failing);
    let (code, v) = rig.test(&["--copy"]);
    assert_eq!((code, v["id"].as_str()), (2, Some("run-3")), "{v}");
    assert_eq!(v["failures"], json!([{"file": "TS/ecs/spin.spec", "test": "spin stops", "message": "Expected: 1"}]));

    // Jest couldn't run, or run mode ended itself at --timeout: exit 1
    *rig.answer.lock().unwrap() = Answer::Result(json!({"error": "loadstring is off in this copy"}));
    let (code, v) = rig.test(&["--copy"]);
    assert_eq!(code, 1, "{v}");
    assert!(v["error"].as_str().unwrap().contains("copy a couldn't run Jest: loadstring is off"), "{v}");
    *rig.answer.lock().unwrap() = Answer::Result(json!({"error": "late", "timedOut": true}));
    let (code, v) = rig.test(&["--copy", "--timeout", "7"]);
    assert_eq!(code, 1, "{v}");
    assert!(v["error"].as_str().unwrap().contains("didn't finish within 7 s") && v["error"].as_str().unwrap().contains("still up"), "{v}");
    rig.untouched();
}

#[test]
#[cfg(any(windows, target_os = "macos"))]
fn a_copy_run_that_began_is_never_reported_not_started() {
    let rig = copy_rig("copy-began", json!(["test", "copyTest"]));
    for (answer, never_started, message) in [
        (Answer::NotStarted, true, "didn't start the run"),
        (Answer::BeganThenFailed, false, "couldn't run Jest: ExecuteRunModeAsync failed"),
        (Answer::Result(json!({"error": "load failed"})), false, "couldn't run Jest: load failed"),
    ] {
        *rig.answer.lock().unwrap() = answer;
        let (code, v) = rig.test(&["--copy"]);
        assert_eq!(code, 1, "{v}");
        assert_eq!(v["notStarted"] == true, never_started, "{v}");
        assert!(v["error"].as_str().unwrap().contains(message), "{v}");
    }
    rig.untouched();
}

/// While a run goes: a second one and a refresh refuse, a push waits and goes in after it. A
/// run nobody ever answers ends with exit 1 and leaves the copy up and free.
#[test]
#[cfg(any(windows, target_os = "macos"))] // starts hidden Studios
fn copy_tests_take_turns_and_a_hung_run_never_stops_the_copy() {
    let rig = copy_rig("copybusy", json!(["test", "copyTest"]));
    *rig.answer.lock().unwrap() = Answer::Silent;
    std::thread::scope(|s| {
        let hung = s.spawn(|| rig.test(&["--copy", "--timeout", "1"]));
        let t = Instant::now();
        while rig.tests.lock().unwrap().is_empty() {
            assert!(t.elapsed() < Duration::from_secs(30).mul_f64(scale()), "the run never started");
            std::thread::sleep(Duration::from_millis(30));
        }
        let body = json!({"copy": "a", "project": rig.proj.join("test.project.json"), "roots": ["ReplicatedStorage/TS"], "jestPath": "x"});
        let (code, v) = post(&rig.r.base, "/gate/test/copy", body);
        assert_eq!(code, 409, "{v}");
        assert!(v["retry"].is_null() && v["error"].as_str().unwrap().contains("already running gate test --copy (run-1)"), "{v}");
        let (code, v) = post(&rig.r.base, "/gate/copy/refresh", json!({"id": "a", "sha256": "0".repeat(64)}));
        assert_eq!((code, &v["inUse"]), (409, &json!(true)), "{v}");
        let push = json!({"copy": "a", "project": rig.proj.join("default.project.json")});
        let (code, v) = post(&rig.r.base, "/gate/push", push.clone());
        assert_eq!((code, &v["retry"]), (409, &json!(true)), "{v}");
        let (code, v) = post(&rig.r.base, "/gate/world", json!({"copy": "a", "kind": "read", "units": []}));
        assert_eq!(code, 409, "{v}");
        let row = rig.row();
        // in use, whichever of the run and run mode's own play report came last
        assert!(["gate test", "play (test server)"].contains(&row["lastActivity"].as_str().unwrap()) && row["idleSecs"].as_u64() < Some(5), "{row}");

        let (code, v) = hung.join().unwrap();
        assert_eq!(code, 1, "{v}");
        let e = v["error"].as_str().unwrap();
        assert!(e.contains("didn't finish within 1 s") && e.contains("left the copy running"), "{e}");
        rig.untouched();
        // run mode never said it ended: the copy counts as playing until its last report is old,
        // and the play guard refuses pushes meanwhile (exit 2, nothing applied)
        if rig.row()["playing"] == true {
            let (code, v) = post(&rig.r.base, "/gate/push", push.clone());
            assert_eq!((code, &v["playing"]), (409, &json!(true)), "{v}");
        }
        *rig.answer.lock().unwrap() = Answer::Result(passing());
        let t = Instant::now();
        while rig.row()["playing"] == true {
            assert!(t.elapsed() < Duration::from_secs(60).mul_f64(scale()), "still playing: {}", rig.row());
            std::thread::sleep(Duration::from_millis(200));
        }
        // free again: the push goes in, and so does the next run
        let (code, v) = post(&rig.r.base, "/gate/push", push);
        assert_eq!(code, 200, "{v}");
        let (code, v) = rig.test(&["--copy"]);
        assert_eq!(code, 0, "{v}");
    });
}

/// Between two jobs of one gate world command (its jobs carry `hold`) a run waits instead of
/// taking the copy, and starts once the command releases it.
#[test]
#[cfg(any(windows, target_os = "macos"))] // starts hidden Studios
fn copy_tests_wait_between_the_jobs_of_a_world_command() {
    let rig = copy_rig("copyworld", json!(["test", "copyTest", "world", "terrain"]));
    let job = json!({"copy": "a", "kind": "apply", "units": [], "terrain": {"boxes": []}, "hold": "cmd-1"});
    // the copy's boot push may still be applying under load: retry as clients do on `retry`
    let t = Instant::now();
    let (code, v) = loop {
        let (code, v) = post(&rig.r.base, "/gate/world", job.clone());
        if !(code == 409 && v["retry"] == true) || t.elapsed() > Duration::from_secs(30).mul_f64(scale()) {
            break (code, v);
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    assert_eq!(code, 200, "{v}");
    let id = v["job"].as_u64().unwrap();
    let t = Instant::now();
    while get(&rig.r.base, &format!("/gate/push?id={id}"))["state"] != "done" {
        assert!(t.elapsed() < Duration::from_secs(30).mul_f64(scale()), "the world job never finished");
        std::thread::sleep(Duration::from_millis(30));
    }
    let body = json!({"copy": "a", "project": rig.proj.join("test.project.json"), "roots": ["ReplicatedStorage/TS"], "jestPath": "x"});
    let (code, v) = post(&rig.r.base, "/gate/test/copy", body);
    assert_eq!((code, &v["retry"]), (409, &json!(true)), "{v}");
    assert!(v["error"].as_str().unwrap().contains("in the middle of a gate world command"), "{v}");
    assert!(rig.tests.lock().unwrap().is_empty(), "the run reached the plugin");
    let (code, v) = post(&rig.r.base, "/gate/world/release", json!({"copy": "a", "hold": "cmd-1"}));
    assert_eq!((code, &v["released"]), (200, &json!(true)), "{v}");
    rig.jobs.lock().unwrap().clear();
    let (code, v) = rig.test(&["--copy"]);
    assert_eq!(code, 0, "{v}");
}

#[test]
#[cfg(any(windows, target_os = "macos"))] // starts hidden Studios
fn copy_tests_refuse_a_copy_that_isnt_up_free_and_ours() {
    let rig = copy_rig("copyno", json!(["test"]));
    let refused = |args: &[&str], cwd: &Path, want: &str| {
        let (code, v) = cli(rig.r.port, cwd, &rig.r.home, args);
        assert_eq!(code, 1, "{v}");
        assert!(v["error"].as_str().unwrap().contains(want), "{want}: {v}");
        assert!(rig.tests.lock().unwrap().is_empty(), "a refused run reached the plugin");
    };
    // a plugin from before --copy: refused at once, saying how to update it
    refused(&["--copy"], &rig.proj, "gate plugin install");
    // an id that isn't a copy (a path given after --copy)
    refused(&["--copy", "spin"], &rig.proj, "Spec paths go before --copy");
    // another project of the same worktree
    let other = rig.proj.join("other");
    for d in ["out", "include", "node_modules"] {
        let to = other.join(d);
        std::fs::create_dir_all(&to).unwrap();
        copy_dir(&rig.proj.join(d), &to);
    }
    std::fs::copy(rig.proj.join("test.project.json"), other.join("test.project.json")).unwrap();
    refused(&["--copy", "a"], &other, "another project");
    refused(&["--copy"], &other, "no copy made from a project in");
    // another worktree
    assert!(std::process::Command::new("git").args(["init", "-q"]).current_dir(&other).output().unwrap().status.success());
    refused(&["--copy", "a"], &other, "belongs to the worktree");
    rig.untouched();
    // down
    assert_eq!(post(&rig.r.base, "/gate/studio/down", json!({"id": "a"})).0, 200);
    refused(&["--copy"], &rig.proj, "is down: start it with gate studio up a");
}

#[cfg(any(windows, target_os = "macos"))]
fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap().flatten() {
        if e.path().is_dir() {
            copy_dir(&e.path(), &to.join(e.file_name()));
        } else {
            std::fs::copy(e.path(), to.join(e.file_name())).unwrap();
        }
    }
}

/// A copy someone plays in is refused, and free again once its plugin says play ended.
#[test]
#[cfg(any(windows, target_os = "macos"))] // starts hidden Studios
fn copy_tests_refuse_a_playing_copy() {
    let rig = copy_rig("copyplay", json!(["test", "copyTest"]));
    assert_eq!(post(&rig.r.base, "/gate/activity", json!({"id": "a"})).0, 200);
    let (code, v) = rig.test(&["--copy"]);
    assert_eq!(code, 1, "{v}");
    assert!(v["error"].as_str().unwrap().contains("stop that play"), "{v}");
    rig.untouched();
}

/// A serve from before `--copy` doesn't know the route: the run must not become a one-shot one.
#[test]
fn an_older_serve_refuses_copy_tests_instead_of_starting_a_test_place() {
    let home = temp_home("copyold");
    let proj = project(&home, RUNTIME);
    let server = Arc::new(tiny_http::Server::http("127.0.0.1:0").unwrap());
    let port = server.server_addr().to_ip().unwrap().port();
    let asked = Arc::new(Mutex::new(vec![]));
    let (s2, a2) = (server.clone(), asked.clone());
    let h = std::thread::spawn(move || {
        while let Ok(req) = s2.recv() {
            let what = format!("{} {}", req.method(), req.url());
            let _ = req.respond(tiny_http::Response::from_string(json!({"error": format!("no route {what}")}).to_string()).with_status_code(404));
            a2.lock().unwrap().push(what);
        }
    });
    let (code, v) = cli(port, &proj, &home, &["--copy", "a"]);
    server.unblock();
    h.join().unwrap();
    assert_eq!(code, 1, "{v}");
    assert!(v["error"].as_str().unwrap().contains("older than gate test --copy"), "{v}");
    assert_eq!(*asked.lock().unwrap(), vec!["POST /gate/test/copy".to_string()]);
    let _ = std::fs::remove_dir_all(&home);
}

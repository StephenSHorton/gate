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
                if let Answer::Result(res) = &answer {
                    let (code, v) = post(&base, "/gate/test/result", json!({"id": op["id"], "nonce": op["nonce"], "result": res, "via": "run"}));
                    assert_eq!(code, 200, "{v}");
                    // the edit-mode side's copy of the same result is taken as a duplicate
                    let (_, v) = post(&base, "/gate/test/result", json!({"id": op["id"], "nonce": op["nonce"], "result": res, "via": "edit"}));
                    assert!(v["duplicate"] == true || v["error"].is_string(), "{v}");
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
    let (code, v) = cli(r.port, &proj, &home, &[]);
    writer.join().unwrap();
    assert_eq!(code, 1, "{v}");
    let e = v["error"].as_str().unwrap();
    // serve retried the boot once (the run survived the kill and relaunch) before giving up
    assert!(e.contains("boot timeout") && e.contains("twice") && e.contains("sign-in dialog is up"), "{e}");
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
    assert_cleaned(&r, v["id"].as_str().unwrap());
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

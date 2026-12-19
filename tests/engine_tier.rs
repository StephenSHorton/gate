//! `gate test --tier engine` end to end: the gate CLI against `examples/gate-fake-rengine.rs`
//! (via `GATE_RENGINE`), except `real_rengine_runs_real_jest_specs_and_gate_parses_them`, which
//! runs an installed real r-engine on `tests/fixtures/jest-engine` and skips without one. A
//! temporary home, never ~/.gate; a dead `--port` (nothing here starts a serve); 127.0.0.1 only.

use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

static N: AtomicU32 = AtomicU32::new(0);
const RUNTIME: &str = "local TS = {}\nfunction TS.import(module)\n\t\tif _G[module] then\n\t\t\terror('multiple TS runtimes')\n\t\tend\nend\nreturn TS\n";

fn fake() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    let fake = exe.parent().unwrap().parent().unwrap().join("examples").join(format!("gate-fake-rengine{}", std::env::consts::EXE_SUFFIX));
    assert!(fake.is_file(), "{} is missing: cargo build --example gate-fake-rengine (plain `cargo test` builds it)", fake.display());
    fake
}

fn temp_home(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("gate-engine-{name}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    gate::server::canonical(&d).unwrap()
}

/// A port nothing listens on.
fn dead_port() -> u16 {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    l.local_addr().unwrap().port()
}

/// A roblox-ts-shaped test project with server specs `specs` (name -> compiled source) and the
/// project file's `gate` key.
fn project(home: &Path, specs: &[(&str, &str)], gate_key: Value) -> PathBuf {
    let p = home.join("proj");
    let w = |rel: &str, text: &str| {
        let f = p.join(rel);
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(f, text).unwrap();
    };
    let mut proj = json!({"name": "t", "globIgnorePaths": ["**/package.json"], "tree": {"$className": "DataModel",
        "ServerScriptService": {"$className": "ServerScriptService", "TS": {"$path": "out/server"}},
        "ReplicatedStorage": {"$className": "ReplicatedStorage", "common": {"$path": "out/shared"},
          "rbxts_include": {"$path": "include", "node_modules": {"$className": "Folder", "@rbxts": {"$path": "node_modules/@rbxts"}}}}}});
    if !gate_key.is_null() {
        proj["gate"] = gate_key;
    }
    w("test.project.json", &proj.to_string());
    for (name, src) in specs {
        w(&format!("out/{name}.spec.luau"), src);
    }
    w("out/shared/util.luau", "return {}\n");
    w("out/server/util.luau", "return {}\n");
    w("include/RuntimeLib.lua", RUNTIME);
    w("node_modules/@rbxts/jest/src/init.lua", "return {}\n");
    w("node_modules/@rbxts/jest/package.json", "{}");
    p
}

struct Run {
    code: i32,
    v: Value,
    stderr: String,
    /// The batch the fake got (None: r-engine never ran a batch).
    batch: Option<Value>,
    /// The most jobs the fake ran at once.
    most: Option<usize>,
}

/// Runs `gate test --tier engine --json <args>` in `cwd` with the fake and `plan`.
fn cli(home: &Path, cwd: &Path, plan: Value, args: &[&str], env: &[(&str, &str)]) -> Run {
    let log = home.join(format!("batch-{}.json", N.fetch_add(1, Ordering::SeqCst)));
    let plan_file = home.join("plan.json");
    std::fs::write(&plan_file, plan.to_string()).unwrap();
    let mut c = std::process::Command::new(env!("CARGO_BIN_EXE_gate"));
    c.arg("test").args(args).current_dir(cwd).env("USERPROFILE", home).env("HOME", home).env("GATE_RENGINE", fake()).env("GATE_FAKE_RENGINE_LOG", &log).env("GATE_FAKE_RENGINE_PLAN", &plan_file).env_remove("GATE_ENGINE_WORKERS").env_remove("GATE_ENGINE_SLOTS");
    // this PC's free RAM must not decide the worker counts tests check
    c.env("GATE_ENGINE_FREE_RAM_MB", "64000");
    if !args.contains(&"--port") {
        c.args(["--port", &dead_port().to_string()]);
    }
    for (k, v) in env {
        c.env(k, v);
    }
    let out = c.output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let v: Value = if args.contains(&"--json") {
        serde_json::from_str(text.trim()).unwrap_or_else(|_| panic!("not one JSON object: {text:?} {stderr}"))
    } else {
        json!({"text": text})
    };
    let batch = std::fs::read(&log).ok().map(|b| serde_json::from_slice(&b).unwrap());
    let most = std::fs::read_to_string(format!("{}.max", log.display())).ok().map(|s| s.trim().parse().unwrap());
    Run { code: out.status.code().unwrap_or(-1), v, stderr, batch, most }
}

fn json_engine<'a>(args: &'a [&'a str]) -> Vec<&'a str> {
    let mut a = vec!["--tier", "engine", "--json"];
    a.extend_from_slice(args);
    a
}

fn file<'a>(v: &'a Value, name: &str) -> &'a Value {
    v["files"].as_array().unwrap().iter().find(|f| f["file"] == name).unwrap_or_else(|| panic!("no file {name}: {v}"))
}

fn reasons(f: &Value) -> Vec<String> {
    gate::engine::reasons_of(f)
}

const SPEC: &str = "-- Compiled with roblox-ts v3.0.0\nreturn nil\n";

#[test]
fn engine_tier_passes_with_no_serve_and_never_calls_the_port() {
    let home = temp_home("noserve");
    let proj = project(&home, &[("server/a", SPEC), ("server/b", SPEC)], Value::Null);
    // a listener on the port records any connection: there must be none
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port().to_string();
    l.set_nonblocking(true).unwrap();
    let hit = Arc::new(AtomicBool::new(false));
    let stop = Arc::new(AtomicBool::new(false));
    let (h2, s2) = (hit.clone(), stop.clone());
    let watcher = std::thread::spawn(move || {
        while !s2.load(Ordering::SeqCst) {
            if l.accept().is_ok() {
                h2.store(true, Ordering::SeqCst);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    });
    let r = cli(&home, &proj, json!({}), &json_engine(&["--port", &port]), &[]);
    stop.store(true, Ordering::SeqCst);
    watcher.join().unwrap();
    assert_eq!(r.code, 0, "{} {}", r.v, r.stderr);
    assert!(!hit.load(Ordering::SeqCst), "the engine tier called serve's port");
    assert_eq!((r.v["numPassed"].as_u64(), r.v["numTotal"].as_u64(), r.v["complete"].as_bool()), (Some(2), Some(2), Some(true)), "{}", r.v);
    assert_eq!(r.v["studio"], Value::Null);
    // text mode says which tier and the inner-loop rule last
    let r = cli(&home, &proj, json!({}), &["--tier", "engine"], &[]);
    let text = r.v["text"].as_str().unwrap();
    assert_eq!(r.code, 0, "{text} {}", r.stderr);
    assert!(text.contains("[engine] PASS  TS/a.spec  it works") && text.trim_end().ends_with(gate::engine::INNER_LOOP_LINE), "{text}");
    assert!(r.stderr.contains("gate: engine 2/2 files"), "{}", r.stderr);
}

#[test]
fn engine_failures_exit_2_with_tier_on_each_test() {
    let home = temp_home("fail");
    let proj = project(&home, &[("server/a", SPEC), ("server/b", SPEC)], Value::Null);
    let r = cli(&home, &proj, json!({"TS/b.spec": {"kind": "fail"}}), &json_engine(&[]), &[]);
    // an r-engine failure is never final: routed, and with no Studio verdict it still counts,
    // marked unconfirmed, so the inner loop is never told all green
    assert_eq!((r.code, r.v["exitCode"].as_i64()), (2, Some(2)), "{}", r.v);
    assert_eq!((r.v["numFailed"].as_u64(), r.v["numPassed"].as_u64()), (Some(1), Some(2)));
    assert!(r.v["tests"].as_array().unwrap().iter().all(|t| t["tier"] == "engine"), "{}", r.v);
    assert_eq!(r.v["failures"][0], json!({"file": "TS/b.spec", "test": "it fails", "message": "Expected: 1\nReceived: 2", "tier": "engine", "unconfirmed": true}));
    let b = file(&r.v, "TS/b.spec");
    // the file row keeps tier "none" (no trusted verdict); its tests carry "engine"
    assert_eq!((b["tier"].as_str(), b["unconfirmed"].as_bool(), b["studio"].as_str()), (Some("none"), Some(true), Some("notRun")), "{}", r.v);
    assert_eq!(reasons(b), vec!["engineFail"]);
    assert_eq!((r.v["unconfirmed"].clone(), r.v["numUnconfirmedFailed"].as_u64(), r.v["complete"].as_bool()), (json!(["TS/b.spec"]), Some(1), Some(false)));
    assert!(file(&r.v, "TS/a.spec")["unconfirmed"].is_null());
    // the text says so and how to confirm
    let r = cli(&home, &proj, json!({"TS/b.spec": {"kind": "fail"}}), &["--tier", "engine"], &[]);
    let text = r.v["text"].as_str().unwrap();
    assert_eq!(r.code, 2, "{text}");
    assert!(text.contains("[engine, unconfirmed] FAIL  TS/b.spec  it fails") && text.contains("UNCONFIRMED: 1 failures in 1 files") && text.contains("--then-studio"), "{text}");
    // one spec file that fails to load in r-engine: exit 2 with the message, not "no test ran"
    let r = cli(&home, &proj, json!({"TS/b.spec": {"kind": "loadError"}}), &json_engine(&["TS/b"]), &[]);
    assert_eq!((r.code, r.v["error"].is_null()), (2, true), "{}", r.v);
    assert_eq!((r.v["suiteErrors"][0]["unconfirmed"].as_bool(), r.v["unconfirmed"].clone()), (Some(true), json!(["TS/b.spec"])), "{}", r.v);
}

#[test]
fn blocked_and_unemulated_files_are_routed_not_counted() {
    let home = temp_home("blocked");
    let proj = project(&home, &[("server/a", SPEC), ("server/u", SPEC), ("server/h", SPEC), ("server/t", SPEC), ("server/n", SPEC), ("server/s", SPEC)], Value::Null);
    let plan = json!({
        "TS/u.spec": {"kind": "blocked"}, "TS/h.spec": {"kind": "hiddenUnemulated"}, "TS/t.spec": {"kind": "code", "code": 124},
        "TS/n.spec": {"kind": "noResult"}, "TS/s.spec": {"kind": "suites2"},
    });
    let r = cli(&home, &proj, plan.clone(), &json_engine(&[]), &[]);
    // the wall-cap kill (t) and the hang past virtual time (n) aren't passes: unconfirmed, exit 2
    assert_eq!(r.code, 2, "{}", r.v);
    assert_eq!((r.v["numTotal"].as_u64(), r.v["complete"].as_bool(), r.v["numFailedSuites"].as_u64()), (Some(1), Some(false), Some(2)), "{}", r.v);
    assert_eq!((r.v["unconfirmed"].clone(), r.v["numUnconfirmedFailed"].as_u64()), (json!(["TS/n.spec", "TS/t.spec"]), Some(2)), "{}", r.v);
    assert_eq!(reasons(file(&r.v, "TS/u.spec")), vec!["blocked", "unemulated"]);
    assert_eq!(reasons(file(&r.v, "TS/h.spec")), vec!["unemulated"]);
    assert_eq!(reasons(file(&r.v, "TS/t.spec")), vec!["engineError"]);
    assert_eq!(file(&r.v, "TS/t.spec")["engine"]["code"], 124);
    assert_eq!(reasons(file(&r.v, "TS/n.spec")), vec!["noResult"]);
    assert_eq!(reasons(file(&r.v, "TS/s.spec")), vec!["suiteMismatch"]);
    let u = file(&r.v, "TS/u.spec");
    assert_eq!((u["tier"].as_str(), u["studio"].as_str()), (Some("none"), Some("notRun")));
    assert_eq!(u["engine"]["unemulated"][0]["member"], "BasePart.UnionAsync");
    assert!(u["routed"]["detail"].as_str().unwrap().contains("BasePart.UnionAsync is not emulated"));
    assert_eq!(r.v["routed"].as_array().unwrap().len(), 5);
    // the routed files that only aren't trusted (blocked, unemulated, two suites) stay exit 0
    let plan: Value = plan.as_object().unwrap().iter().filter(|(k, _)| !["TS/t.spec", "TS/n.spec"].contains(&k.as_str())).map(|(k, v)| (k.clone(), v.clone())).collect::<serde_json::Map<_, _>>().into();
    let r = cli(&home, &proj, plan, &json_engine(&[]), &[]);
    assert_eq!((r.code, r.v["unconfirmed"].clone(), r.v["complete"].as_bool()), (0, json!([]), Some(false)), "{}", r.v);
}

#[test]
fn studio_only_and_tagged_files_never_reach_r_engine() {
    let home = temp_home("studioonly");
    let tagged = "-- Compiled with roblox-ts v3.0.0\n-- gate-test: studio-only (needs real humanoid physics)\nreturn nil\n";
    let proj = project(&home, &[("server/a", SPEC), ("server/move/climb", SPEC), ("server/t", tagged), ("shared/c", SPEC)], json!({"world": "world", "test": {"studioOnly": ["TS/move/**", "ReplicatedStorage/**", "TS/gone/**"]}}));
    let r = cli(&home, &proj, json!({}), &json_engine(&[]), &[]);
    assert_eq!(r.code, 0, "{}", r.v);
    let jobs = r.batch.unwrap()["jobs"].as_array().unwrap().clone();
    let patterns: Vec<String> = jobs.iter().map(|j| {
        let a = j["args"].as_array().unwrap();
        let ctx: Value = serde_json::from_str(a[a.iter().position(|x| x == "--context").unwrap() + 1].as_str().unwrap()).unwrap();
        ctx["Pattern"].as_str().unwrap().to_string()
    }).collect();
    assert_eq!(patterns, vec![r"(^|/)TS/a\.spec$"], "only the trusted file reaches r-engine");
    let climb = file(&r.v, "TS/move/climb.spec");
    assert_eq!((reasons(climb), climb["routed"]["detail"].as_str(), climb["engine"].is_null()), (vec!["studioOnly".to_string()], Some("TS/move/**"), true));
    let t = file(&r.v, "TS/t.spec");
    assert_eq!((reasons(t), t["routed"]["detail"].as_str()), (vec!["tagged".to_string()], Some("needs real humanoid physics")));
    // an instance path glob (ReplicatedStorage/common holds Jest path common/c.spec)
    assert_eq!(reasons(file(&r.v, "common/c.spec")), vec!["studioOnly"]);
    // a glob that matches nothing warns
    let w = r.v["warnings"].as_array().unwrap();
    assert!(w.iter().any(|w| w.as_str().unwrap().contains("studioOnlyUnmatched") && w.as_str().unwrap().contains("TS/gone/**")), "{}", r.v);
    // a bad glob is exit 1
    let bad = project(&temp_home("badglob"), &[("server/a", SPEC)], json!({"test": {"studioOnly": ["TS/[a"]}}));
    let r = cli(&home, &bad, json!({}), &json_engine(&[]), &[]);
    assert_eq!(r.code, 1, "{}", r.v);
    assert!(r.v["error"].as_str().unwrap().contains("TS/[a"), "{}", r.v);
}

#[test]
fn missing_r_engine_exits_1_with_install_steps() {
    let home = temp_home("missing");
    let proj = project(&home, &[("server/a", SPEC)], Value::Null);
    let empty = home.join("empty-path");
    std::fs::create_dir_all(&empty).unwrap();
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_gate"))
        .args(["test", "--tier", "engine", "--json", "--port", &dead_port().to_string()])
        .current_dir(&proj)
        .env("USERPROFILE", &home)
        .env("HOME", &home)
        .env_remove("GATE_RENGINE")
        .env("PATH", &empty)
        .output()
        .unwrap();
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!((out.status.code(), v["exitCode"].as_i64()), (Some(1), Some(1)), "{v}");
    let e = v["error"].as_str().unwrap();
    assert!(e.contains("r-engine isn't installed") && e.contains("gate engine install") && e.contains("GPL") && e.contains("v0.32.0"), "{e}");
    // GATE_RENGINE naming no file says so
    let r = cli(&home, &proj, json!({}), &json_engine(&[]), &[("GATE_RENGINE", home.join("nope.exe").to_str().unwrap())]);
    assert_eq!(r.code, 1);
    assert!(r.v["error"].as_str().unwrap().contains("GATE_RENGINE"), "{}", r.v);
    // gate engine status says the same, exit 1
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_gate")).args(["engine", "status", "--json"]).env("USERPROFILE", &home).env("HOME", &home).env_remove("GATE_RENGINE").env("PATH", &empty).output().unwrap();
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!((out.status.code(), v["ok"].as_bool()), (Some(1), Some(false)), "{v}");
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_gate")).args(["engine", "status", "--json"]).env("USERPROFILE", &home).env("HOME", &home).env("GATE_RENGINE", fake()).output().unwrap();
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!((out.status.code(), v["version"].as_str(), v["source"].as_str()), (Some(0), Some("0.32.0"), Some("env")), "{v}");
}

#[test]
fn old_r_engine_is_refused_and_a_newer_one_warns() {
    let home = temp_home("version");
    let proj = project(&home, &[("server/a", SPEC)], Value::Null);
    let r = cli(&home, &proj, json!({}), &json_engine(&[]), &[("GATE_FAKE_RENGINE_VERSION", "0.31.0")]);
    assert_eq!(r.code, 1, "{}", r.v);
    assert!(r.v["error"].as_str().unwrap().contains("older than 0.32.0"), "{}", r.v);
    assert!(r.batch.is_none(), "an old r-engine ran a batch");
    // the version is cached by path, size and time: a new home asks again
    let home = temp_home("version2");
    let proj = project(&home, &[("server/a", SPEC)], Value::Null);
    let r = cli(&home, &proj, json!({}), &json_engine(&[]), &[("GATE_FAKE_RENGINE_VERSION", "0.33.0")]);
    assert_eq!(r.code, 0, "{}", r.v);
    assert!(r.v["warnings"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().contains("isn't the pinned 0.32.0")), "{}", r.v);
    assert_eq!(r.v["engine"]["version"], "0.33.0");
    assert!(home.join(".gate/engine/version.json").is_file());
}

#[test]
fn each_file_is_one_job_and_workers_reach_the_batch() {
    let home = temp_home("workers");
    let names: Vec<String> = (0..6).map(|i| format!("server/f{i}")).collect();
    let specs: Vec<(&str, &str)> = names.iter().map(|n| (n.as_str(), SPEC)).collect();
    let proj = project(&home, &specs, json!({"test": {"engine": {"workers": 2, "fileTimeoutSecs": 45}}}));
    let r = cli(&home, &proj, json!({}), &json_engine(&["--workers", "3"]), &[("GATE_FAKE_RENGINE_SLEEP_MS", "300")]);
    assert_eq!(r.code, 0, "{}", r.v);
    let b = r.batch.unwrap();
    assert_eq!(b["workers"], 3, "the flag beats the project");
    let jobs = b["jobs"].as_array().unwrap();
    assert_eq!(jobs.len(), 6);
    let args: Vec<&str> = jobs[0]["args"].as_array().unwrap().iter().map(|a| a.as_str().unwrap()).collect();
    assert_eq!(args[args.iter().position(|a| *a == "--max-wall-seconds").unwrap() + 1], "45");
    assert!(args.contains(&"--load-string") && !args.contains(&"--service"));
    assert_eq!(jobs[0]["harness"], gate::engine::RUNNER);
    assert!(r.most.unwrap() >= 2 && r.most.unwrap() <= 3, "ran {:?} at once", r.most);
    assert_eq!((r.v["engine"]["workers"].as_u64(), r.v["engine"]["workersWhy"].as_str(), r.v["engine"]["fileTimeoutSecs"].as_u64()), (Some(3), Some("requested"), Some(45)));
    // the project's count, then; and one worker when asked
    let r = cli(&home, &proj, json!({}), &json_engine(&[]), &[]);
    assert_eq!(r.batch.unwrap()["workers"], 2);
    let r = cli(&home, &proj, json!({}), &json_engine(&["--workers", "1", "TS/f1"]), &[("GATE_FAKE_RENGINE_SLEEP_MS", "50")]);
    assert_eq!((r.most, r.batch.unwrap()["jobs"].as_array().unwrap().len()), (Some(1), 1));
}

#[test]
fn engine_json_keeps_the_gate_test_shape_plus_tier_files_and_engine() {
    let home = temp_home("shape");
    let proj = project(&home, &[("server/a", SPEC), ("server/u", SPEC)], Value::Null);
    let r = cli(&home, &proj, json!({"TS/u.spec": {"kind": "blocked"}}), &json_engine(&["-t", "works"]), &[]);
    assert_eq!(r.code, 0, "{}", r.v);
    for k in ["numPassed", "numFailed", "numSkipped", "numTotal", "numSuites", "numFailedSuites", "tests", "failures", "suiteErrors", "error", "exitCode", "ms", "tested", "warnings"] {
        assert!(r.v.get(k).is_some(), "no {k}: {}", r.v);
    }
    assert_eq!(r.v["tier"], "engine");
    assert_eq!(r.v["tests"][0], json!({"file": "TS/a.spec", "name": "it works", "status": "passed", "failureMessages": [], "durationMs": 3, "tier": "engine"}));
    let a = file(&r.v, "TS/a.spec");
    assert_eq!((a["instance"].as_str(), a["source"].as_str(), a["tier"].as_str()), (Some("ServerScriptService/TS/a.spec"), Some("out/server/a.spec.luau"), Some("engine")));
    assert!(a["routed"].is_null());
    assert_eq!((a["engine"]["code"].as_i64(), a["engine"]["status"].as_str(), a["engine"]["passed"].as_u64()), (Some(0), Some("ok"), Some(1)));
    let e = &r.v["engine"];
    assert_eq!((e["version"].as_str(), e["pinned"].as_str(), e["source"].as_str(), e["files"].as_u64(), e["ran"].as_u64()), (Some("0.32.0"), Some("0.32.0"), Some("env"), Some(2), Some(2)));
    assert!(e["path"].as_str().unwrap().contains("gate-fake-rengine"));
    assert_eq!((r.v["tested"].clone(), r.v["testedNote"].as_str()), (Value::Null, Some(gate::engine::TESTED_NOTE)));
    // -t reaches every job
    let jobs = r.batch.unwrap()["jobs"].as_array().unwrap().clone();
    assert!(jobs.iter().all(|j| j["args"].as_array().unwrap().iter().any(|a| a.as_str().unwrap().contains("\"NamePattern\":\"works\""))));
}

#[test]
fn every_file_routed_exits_1_and_says_then_studio() {
    let home = temp_home("allrouted");
    let proj = project(&home, &[("server/u", SPEC)], Value::Null);
    let r = cli(&home, &proj, json!({"TS/u.spec": {"kind": "blocked"}}), &json_engine(&[]), &[]);
    assert_eq!(r.code, 1, "{}", r.v);
    let e = r.v["error"].as_str().unwrap();
    assert!(e.contains("no test was counted") && e.contains("TS/u.spec (blocked, unemulated)") && e.contains("--then-studio"), "{e}");
    // and the files were all studioOnly: r-engine never runs
    let proj = project(&temp_home("allrouted2"), &[("server/u", SPEC)], json!({"test": {"studioOnly": ["TS/**"]}}));
    let r = cli(&home, &proj, json!({}), &json_engine(&[]), &[]);
    assert_eq!(r.code, 1, "{}", r.v);
    assert!(r.batch.is_none());
}

#[test]
fn auto_with_serve_down_reports_routed_files_not_run() {
    let home = temp_home("auto");
    let proj = project(&home, &[("server/a", SPEC), ("server/u", SPEC)], Value::Null);
    let r = cli(&home, &proj, json!({"TS/u.spec": {"kind": "blocked"}}), &["--tier", "auto", "--json"], &[]);
    assert_eq!(r.code, 0, "{}", r.v);
    assert_eq!(r.v["tier"], "auto");
    assert_eq!(r.v["studio"]["ran"], false);
    assert!(r.v["studio"]["reason"].as_str().unwrap().contains("serve not running"));
    assert_eq!((file(&r.v, "TS/u.spec")["studio"].as_str(), r.v["complete"].as_bool()), (Some("notRun"), Some(false)));
    // the flag combinations that make no sense are refused before anything runs
    for (args, says) in [
        (vec!["--tier", "auto", "--then-studio", "--json"], "already runs"),
        (vec!["--then-studio", "--json"], "--tier engine"),
        (vec!["--workers", "2", "--json"], "--tier engine"),
        (vec!["--tier", "engine", "--copy", "--json"], "--then-studio"),
    ] {
        let r = cli(&home, &proj, json!({}), &args, &[]);
        assert_eq!(r.code, 1, "{args:?} {}", r.v);
        assert!(r.v["error"].as_str().unwrap().contains(says), "{args:?} {}", r.v);
        assert!(r.batch.is_none());
    }
}

#[test]
fn then_studio_with_serve_down_exits_1_and_keeps_engine_results() {
    let home = temp_home("thenstudio");
    let proj = project(&home, &[("server/a", SPEC), ("server/u", SPEC)], Value::Null);
    let r = cli(&home, &proj, json!({"TS/u.spec": {"kind": "blocked"}}), &json_engine(&["--then-studio"]), &[]);
    assert_eq!(r.code, 1, "{}", r.v);
    let e = r.v["error"].as_str().unwrap();
    assert!(e.contains("Studio run of the routed files failed") && e.contains("needs a running gate serve"), "{e}");
    assert_eq!(r.v["numPassed"], 1, "the engine results are kept: {}", r.v);
    assert!(r.v["studio"]["error"].is_string());
}

#[test]
fn engine_runs_never_record_tested() {
    let home = temp_home("tested");
    let proj = project(&home, &[("server/a", SPEC)], Value::Null);
    let git = |args: &[&str]| assert!(std::process::Command::new("git").args(args).current_dir(&proj).output().unwrap().status.success(), "git {args:?}");
    git(&["init", "-q"]);
    git(&["config", "user.name", "test"]);
    git(&["config", "user.email", "test@localhost"]);
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "one"]);
    let copies = gate::copies::Copies::new(&home.join(".gate"));
    let project_file = gate::server::canonical(&proj.join("test.project.json")).unwrap();
    let top = gate::copies::worktree_of(&proj).0.unwrap();
    let entry: gate::copies::CopyEntry = serde_json::from_value(json!({"id": "mine", "file": home.join("gate-mine.rbxl"), "sourcePlace": 1, "version": null, "base": "00",
        "worktree": top, "commit": null, "created": "2026-12-18T00:00:00Z", "project": project_file})).unwrap();
    copies.update(|reg| {
        reg.copies.push(entry);
        Ok(())
    })
    .unwrap();
    let r = cli(&home, &proj, json!({}), &json_engine(&[]), &[]);
    assert_eq!(r.code, 0, "{}", r.v);
    assert!(r.v["tested"].is_null());
    assert!(copies.get("mine").unwrap().unwrap().tested.is_none(), "an engine run recorded tested");
}

#[test]
fn a_hung_r_engine_is_killed_at_the_backstop() {
    let home = temp_home("hang");
    let proj = project(&home, &[("server/a", SPEC)], Value::Null);
    let t = Instant::now();
    let r = cli(&home, &proj, json!({"TS/a.spec": {"kind": "hang"}}), &json_engine(&[]), &[("GATE_ENGINE_BACKSTOP_SECS", "2")]);
    assert_eq!(r.code, 1, "{}", r.v);
    assert!(r.v["error"].as_str().unwrap().contains("backstop"), "{}", r.v);
    assert_eq!(r.v["tier"], "engine");
    // under auto the failed process says auto
    let a = cli(&home, &proj, json!({"TS/a.spec": {"kind": "hang"}}), &["--tier", "auto", "--json"], &[("GATE_ENGINE_BACKSTOP_SECS", "2")]);
    assert_eq!((a.code, a.v["tier"].as_str()), (1, Some("auto")), "{}", a.v);
    assert!(r.v["engine"]["stderrTail"].is_array(), "{}", r.v);
    assert!(t.elapsed() < Duration::from_secs(60), "took {:?}", t.elapsed());
    // the fake is gone: nothing left running under this home's log
    let log = r.batch.map(|_| ()).is_some();
    assert!(log, "the fake got the batch");
}

/// A 127.0.0.1 server holding one file for `gate engine install`.
fn serve_file(name: &'static str, bytes: Vec<u8>) -> (String, std::thread::JoinHandle<()>) {
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr().to_ip().unwrap());
    let h = std::thread::spawn(move || {
        for _ in 0..2 {
            let Ok(Some(req)) = server.recv_timeout(Duration::from_secs(60)) else { return };
            let ok = req.url().ends_with(name);
            let _ = req.respond(if ok { tiny_http::Response::from_data(bytes.clone()).with_status_code(200) } else { tiny_http::Response::from_data(vec![]).with_status_code(404) });
        }
    });
    (base, h)
}

#[test]
fn engine_install_from_a_local_server_checks_the_sha() {
    let Some((_, file, _)) = gate::engine::pin_for(std::env::consts::OS, std::env::consts::ARCH) else { return };
    // a zip whose "r-engine" is the fake (so the version check runs), with a licence beside it
    let fake_bytes = std::fs::read(fake()).unwrap();
    let exe = gate::engine::exe_name();
    let zip = zip_of(&[(exe.as_str(), &fake_bytes), ("LICENSE", b"GPL text")]);
    let sha = gate::engine::sha256_hex(&zip);
    let (base, h) = serve_file(file, zip);
    let home = temp_home("install");
    let run = |pin: &str| {
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_gate"))
            .args(["engine", "install", "--json"])
            .env("USERPROFILE", &home)
            .env("HOME", &home)
            .env("GATE_RENGINE_URL", &base)
            .env("GATE_RENGINE_TEST_PIN", pin)
            .output()
            .unwrap();
        (out.status.code(), serde_json::from_slice::<Value>(&out.stdout).unwrap())
    };
    // a wrong pin: refused, nothing installed
    let (code, v) = run(&"0".repeat(64));
    assert_eq!(code, Some(1), "{v}");
    assert!(v["error"].as_str().unwrap().contains("SHA-256"), "{v}");
    let dir = gate::engine::install_dir(&home.join(".gate"));
    assert!(!dir.exists());
    // the right one
    let (code, v) = run(&sha);
    h.join().unwrap();
    assert_eq!(code, Some(0), "{v}");
    assert_eq!((v["version"].as_str(), v["sha256"].as_str()), (Some("0.32.0"), Some(sha.as_str())));
    assert!(v["licence"].as_str().unwrap().contains("GPL"));
    assert_eq!(std::fs::read(dir.join("LICENSE")).unwrap(), b"GPL text");
    // again: already there, nothing downloaded (the server has stopped)
    let (code, v) = run(&sha);
    assert_eq!((code, v["state"].as_str()), (Some(0), Some("alreadyInstalled")), "{v}");
    // the lookup now finds it there
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_gate")).args(["engine", "status", "--json"]).env("USERPROFILE", &home).env("HOME", &home).env_remove("GATE_RENGINE").output().unwrap();
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!((out.status.code(), v["source"].as_str()), (Some(0), Some("install")), "{v}");
}

/// A flat zip, stored (no compression).
fn zip_of(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = vec![];
    let mut central = vec![];
    for (name, body) in files {
        let mut c = flate2::Crc::new();
        c.update(body);
        let offset = out.len() as u32;
        let head = |sig: u32, central: bool| {
            let mut h = vec![];
            h.extend(sig.to_le_bytes());
            if central {
                h.extend(20u16.to_le_bytes());
            }
            h.extend(20u16.to_le_bytes());
            h.extend(0u16.to_le_bytes());
            h.extend(0u16.to_le_bytes());
            h.extend(0u32.to_le_bytes());
            h.extend(c.sum().to_le_bytes());
            h.extend((body.len() as u32).to_le_bytes());
            h.extend((body.len() as u32).to_le_bytes());
            h.extend((name.len() as u16).to_le_bytes());
            h.extend(0u16.to_le_bytes());
            if central {
                h.extend([0u8; 10]);
                h.extend(offset.to_le_bytes());
            }
            h.extend(name.as_bytes());
            h
        };
        out.extend(head(0x0403_4b50, false));
        out.extend_from_slice(body);
        central.extend(head(0x0201_4b50, true));
    }
    let at = out.len() as u32;
    let n = files.len() as u16;
    out.extend(&central);
    out.extend(0x0605_4b50u32.to_le_bytes());
    out.extend([0u8; 4]);
    out.extend(n.to_le_bytes());
    out.extend(n.to_le_bytes());
    out.extend((central.len() as u32).to_le_bytes());
    out.extend(at.to_le_bytes());
    out.extend(0u16.to_le_bytes());
    out
}

/// A stand-in serve on 127.0.0.1: `answer(method, url)` gives each reply. Stops when the flag is set.
fn mini_serve(answer: impl Fn(&str, &str) -> (u16, Value) + Send + 'static) -> (u16, Arc<AtomicBool>, std::thread::JoinHandle<Vec<String>>) {
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let port = server.server_addr().to_ip().unwrap().port();
    let stop = Arc::new(AtomicBool::new(false));
    let s2 = stop.clone();
    let h = std::thread::spawn(move || {
        let mut seen = vec![];
        while !s2.load(Ordering::SeqCst) {
            let Ok(Some(req)) = server.recv_timeout(Duration::from_millis(100)) else { continue };
            let (code, body) = answer(req.method().as_str(), req.url());
            seen.push(format!("{} {}", req.method(), req.url()));
            let _ = req.respond(tiny_http::Response::from_string(body.to_string()).with_status_code(code));
        }
        seen
    });
    (port, stop, h)
}

#[test]
fn every_root_reaches_r_engine_and_an_old_trust_roots_only_warns() {
    let home = temp_home("roots");
    let proj = project(&home, &[("server/a", SPEC), ("shared/c", SPEC), ("server/e", SPEC)], Value::Null);
    // e registers no test in r-engine
    let plan = json!({"TS/e.spec": {"tests": []}});
    let r = cli(&home, &proj, plan.clone(), &json_engine(&[]), &[]);
    assert_eq!((r.code, r.v["complete"].as_bool(), r.v["numTotal"].as_u64()), (0, Some(false), Some(2)), "{}", r.v);
    let c = file(&r.v, "common/c.spec");
    assert_eq!((c["tier"].as_str(), c["routed"].is_null()), (Some("engine"), true), "{}", r.v);
    assert_eq!(reasons(file(&r.v, "TS/e.spec")), vec!["noTests"]);
    assert_eq!(r.batch.unwrap()["jobs"].as_array().unwrap().len(), 3, "every root reaches r-engine");
    // --strict: routed files not run are exit 1
    let r = cli(&home, &proj, plan.clone(), &json_engine(&["--strict"]), &[]);
    assert_eq!(r.code, 1, "{}", r.v);
    assert!(r.v["error"].as_str().unwrap().contains("--strict: 1 routed"), "{}", r.v);
    // -t: no test in a file is expected, not routed
    let r = cli(&home, &proj, plan, &json_engine(&["-t", "works"]), &[]);
    assert!(file(&r.v, "TS/e.spec")["routed"].is_null(), "{}", r.v);
    // an older config that trusted roots one by one still runs, with a warning, malformed too
    for roots in [json!(["ReplicatedStorage/*"]), json!("ReplicatedStorage/*")] {
        let proj = project(&temp_home("trusted"), &[("server/a", SPEC), ("shared/c", SPEC)], json!({"test": {"engine": {"trustRoots": roots}}}));
        let r = cli(&home, &proj, json!({}), &json_engine(&["--strict"]), &[]);
        assert_eq!((r.code, r.v["complete"].as_bool()), (0, Some(true)), "{}", r.v);
        assert!(r.v["warnings"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().starts_with("trustRootsIgnored:")), "{}", r.v);
    }
}

#[test]
fn a_file_past_the_frames_threshold_is_routed_even_when_it_passed() {
    let home = temp_home("frames");
    let proj = project(&home, &[("server/a", SPEC), ("server/b", SPEC), ("shared/c", SPEC)], Value::Null);
    let plan = json!({"TS/a.spec": {"frames": 61}, "TS/b.spec": {"frames": 60}, "common/c.spec": {"frames": 400}});
    let r = cli(&home, &proj, plan.clone(), &json_engine(&[]), &[]);
    assert_eq!((r.code, r.v["complete"].as_bool(), r.v["numTotal"].as_u64()), (0, Some(false), Some(1)), "{}", r.v);
    let a = file(&r.v, "TS/a.spec");
    assert_eq!((reasons(a), a["engine"]["frames"].as_u64(), a["tier"].as_str()), (vec!["virtualTime".to_string()], Some(61), Some("none")), "{}", r.v);
    assert_eq!(file(&r.v, "TS/b.spec")["tier"], "engine");
    assert_eq!(reasons(file(&r.v, "common/c.spec")), vec!["virtualTime"]);
    // the project moves the threshold, or turns it off
    let proj = project(&temp_home("frames2"), &[("server/a", SPEC), ("server/b", SPEC), ("shared/c", SPEC)], json!({"test": {"engine": {"maxFrames": 100}}}));
    let r = cli(&home, &proj, plan.clone(), &json_engine(&[]), &[]);
    assert_eq!((file(&r.v, "TS/a.spec")["tier"].as_str(), reasons(file(&r.v, "common/c.spec"))), (Some("engine"), vec!["virtualTime".to_string()]), "{}", r.v);
    let proj = project(&temp_home("frames3"), &[("server/a", SPEC), ("server/b", SPEC), ("shared/c", SPEC)], json!({"test": {"engine": {"maxFrames": false}}}));
    let r = cli(&home, &proj, plan, &json_engine(&["--strict"]), &[]);
    assert_eq!((r.code, r.v["complete"].as_bool(), r.v["numTotal"].as_u64()), (0, Some(true), Some(3)), "{}", r.v);
    // a float count is read; no count routes the file, with one warning
    let proj = project(&temp_home("frames5"), &[("server/a", SPEC), ("server/b", SPEC), ("server/c", SPEC)], Value::Null);
    let r = cli(&home, &proj, json!({"TS/a.spec": {"frames": 61.0}, "TS/b.spec": {"frames": "missing"}}), &json_engine(&[]), &[]);
    assert_eq!((r.code, r.v["numTotal"].as_u64()), (0, Some(1)), "{}", r.v);
    assert_eq!((reasons(file(&r.v, "TS/a.spec")), file(&r.v, "TS/a.spec")["engine"]["frames"].as_u64()), (vec!["virtualTime".to_string()], Some(61)), "{}", r.v);
    assert_eq!(reasons(file(&r.v, "TS/b.spec")), vec!["virtualTime"]);
    assert!(file(&r.v, "TS/b.spec")["routed"]["detail"].as_str().unwrap().contains("no frames"), "{}", r.v);
    let w: Vec<&str> = r.v["warnings"].as_array().unwrap().iter().filter_map(Value::as_str).filter(|w| w.starts_with("framesMissing:")).collect();
    assert!(w.len() == 1 && w[0].contains("for 1 spec files"), "{}", r.v);
    // a bad value is exit 1
    let proj = project(&temp_home("frames4"), &[("server/a", SPEC)], json!({"test": {"engine": {"maxFrames": 0}}}));
    let r = cli(&home, &proj, json!({}), &json_engine(&[]), &[]);
    assert_eq!(r.code, 1, "{}", r.v);
    assert!(r.v["error"].as_str().unwrap().contains("maxFrames"), "{}", r.v);
}

/// A stand-in serve for Studio follow-ups: each `POST /gate/test` gets the next id
/// (`test-1`, ...) and its body is kept; `GET /gate/test?id=test-N` answers `runs[N-1]` as a done
/// run. Stops when the flag is set; gives back the bodies.
fn studio_serve(runs: Vec<Value>) -> (u16, Arc<AtomicBool>, std::thread::JoinHandle<Vec<Value>>) {
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let port = server.server_addr().to_ip().unwrap().port();
    let stop = Arc::new(AtomicBool::new(false));
    let s2 = stop.clone();
    let h = std::thread::spawn(move || {
        let mut bodies: Vec<Value> = vec![];
        while !s2.load(Ordering::SeqCst) {
            let Ok(Some(mut req)) = server.recv_timeout(Duration::from_millis(100)) else { continue };
            let mut text = String::new();
            let _ = std::io::Read::read_to_string(req.as_reader(), &mut text);
            let url = req.url().to_string();
            let (code, body) = match (req.method().as_str(), url.as_str()) {
                ("GET", "/gate/status") => (200, json!({})),
                ("POST", "/gate/test") => {
                    bodies.push(serde_json::from_str(&text).unwrap_or(Value::Null));
                    (200, json!({"id": format!("test-{}", bodies.len()), "studioName": format!("gate-test-{}.rbxl", bodies.len())}))
                }
                ("GET", u) if u.starts_with("/gate/test?id=test-") => {
                    let n: usize = u["/gate/test?id=test-".len()..].parse().unwrap();
                    match runs.get(n - 1) {
                        Some(r) => {
                            let mut v = r.clone();
                            v["state"] = json!("done");
                            v["id"] = json!(format!("test-{n}"));
                            (200, v)
                        }
                        None => (404, json!({"error": "no such run"})),
                    }
                }
                _ => (404, json!({"error": "no"})),
            };
            let _ = req.respond(tiny_http::Response::from_string(body.to_string()).with_status_code(code));
        }
        bodies
    });
    (port, stop, h)
}

/// A Studio run's value: `tests` as (file, name, status), plus `suiteErrors` as (file, message).
fn studio_value(tests: &[(&str, &str, &str)], suite_errors: &[(&str, &str)]) -> Value {
    let by = |s: &str| tests.iter().filter(|t| t.2 == s).count();
    let failed_files: std::collections::BTreeSet<&str> = tests.iter().filter(|t| t.2 == "failed").map(|t| t.0).chain(suite_errors.iter().map(|e| e.0)).collect();
    let files: std::collections::BTreeSet<&str> = tests.iter().map(|t| t.0).chain(suite_errors.iter().map(|e| e.0)).collect();
    json!({
        "numPassed": by("passed"), "numFailed": by("failed"), "numSkipped": 0, "numTotal": tests.len(), "numSuites": files.len(), "numFailedSuites": failed_files.len(),
        "tests": tests.iter().map(|(f, n, s)| json!({"file": f, "name": n, "status": s, "failureMessages": if *s == "failed" { vec!["Expected: 1"] } else { vec![] }})).collect::<Vec<_>>(),
        "failures": tests.iter().filter(|t| t.2 == "failed").map(|(f, n, _)| json!({"file": f, "test": n, "message": "Expected: 1"})).collect::<Vec<_>>(),
        "suiteErrors": suite_errors.iter().map(|(f, m)| json!({"file": f, "message": m})).collect::<Vec<_>>(),
        "error": null,
    })
}

#[test]
fn an_engine_fail_goes_to_studio_and_studios_verdict_decides() {
    let home = temp_home("confirm");
    let proj = project(&home, &[("server/a", SPEC), ("shared/b", SPEC)], Value::Null);
    let plan = json!({"common/b.spec": {"kind": "fail"}});
    for (status, code) in [("passed", 0), ("failed", 2)] {
        let (port, stop, h) = studio_serve(vec![studio_value(&[("common/b.spec", "it fails", status), ("common/b.spec", "it passes", "passed")], &[])]);
        let r = cli(&home, &proj, plan.clone(), &json_engine(&["--then-studio", "--port", &port.to_string()]), &[]);
        stop.store(true, Ordering::SeqCst);
        let bodies = h.join().unwrap();
        assert_eq!(r.code, code, "{status}: {} {}", r.v, r.stderr);
        // only the file r-engine failed went to Studio
        assert_eq!((bodies.len(), bodies[0]["roots"].clone(), bodies[0]["testPathPattern"].clone()), (1, json!(["ReplicatedStorage/common"]), json!([r"(^|/)common/b\.spec$"])), "{bodies:?}");
        let b = file(&r.v, "common/b.spec");
        assert_eq!((b["tier"].as_str(), b["studio"].as_str(), b["unconfirmed"].is_null()), (Some("studio"), Some(status), true), "{}", r.v);
        assert_eq!((r.v["unconfirmed"].clone(), r.v["complete"].as_bool(), r.v["numTotal"].as_u64()), (json!([]), Some(true), Some(3)), "{}", r.v);
        assert!(r.v["tests"].as_array().unwrap().iter().filter(|t| t["file"] == "common/b.spec").all(|t| t["tier"] == "studio"), "{}", r.v);
    }
}

#[test]
fn a_blink_load_error_in_studio_runs_that_file_again_alone() {
    let home = temp_home("blink");
    let proj = project(&home, &[("server/a", SPEC), ("server/b", SPEC), ("server/c", SPEC)], Value::Null);
    // r-engine fails b and c, so both go to Studio in one run
    let plan = json!({"TS/b.spec": {"kind": "fail"}, "TS/c.spec": {"kind": "fail"}});
    let clash = "ReplicatedStorage.rbxts_include.node_modules.@rbxts-js.JestRuntime:1184: ServerScriptService.TS.net:9: [Blink]: An instance of blink is already running with the remote scope \"BASE\"";
    let group = studio_value(&[("TS/c.spec", "it fails", "passed")], &[("TS/b.spec", clash)]);
    let alone = studio_value(&[("TS/b.spec", "it fails", "passed"), ("TS/b.spec", "it passes", "passed")], &[]);
    let (port, stop, h) = studio_serve(vec![group, alone]);
    let r = cli(&home, &proj, plan, &json_engine(&["--then-studio", "--port", &port.to_string()]), &[]);
    stop.store(true, Ordering::SeqCst);
    let bodies = h.join().unwrap();
    assert_eq!(r.code, 0, "{} {}", r.v, r.stderr);
    assert_eq!(bodies.len(), 2, "{bodies:?}");
    assert_eq!(bodies[0]["testPathPattern"], json!([r"(^|/)TS/b\.spec$", r"(^|/)TS/c\.spec$"]));
    // the second run is b alone
    assert_eq!((bodies[1]["roots"].clone(), bodies[1]["testPathPattern"].clone()), (json!(["ServerScriptService/TS"]), json!([r"(^|/)TS/b\.spec$"])), "{bodies:?}");
    assert_eq!(file(&r.v, "TS/b.spec")["studio"], "passed", "{}", r.v);
    assert_eq!(file(&r.v, "TS/c.spec")["studio"], "passed");
    assert_eq!((r.v["numTotal"].as_u64(), r.v["numFailedSuites"].as_u64(), r.v["suiteErrors"].as_array().unwrap().len()), (Some(4), Some(0), 0), "{}", r.v);
    assert_eq!(r.v["studio"]["rerunAlone"], json!([{"file": "TS/b.spec", "id": "test-2"}]), "{}", r.v);
    // an ordinary load error is Studio's verdict: no second run
    let group = studio_value(&[("TS/c.spec", "it fails", "passed")], &[("TS/b.spec", "attempt to index nil with 'x'")]);
    let (port, stop, h) = studio_serve(vec![group]);
    let r = cli(&home, &proj, json!({"TS/b.spec": {"kind": "fail"}, "TS/c.spec": {"kind": "fail"}}), &json_engine(&["--then-studio", "--port", &port.to_string()]), &[]);
    stop.store(true, Ordering::SeqCst);
    assert_eq!(h.join().unwrap().len(), 1);
    assert_eq!((r.code, file(&r.v, "TS/b.spec")["studio"].as_str()), (2, Some("failed")), "{}", r.v);
}

#[test]
fn a_failed_solo_rerun_loses_only_that_files_verdict() {
    let home = temp_home("solo");
    let proj = project(&home, &[("server/a", SPEC), ("server/b", SPEC), ("server/c", SPEC)], Value::Null);
    let clash = "ServerScriptService.TS.net:9: [Blink]: An instance of blink is already running with the remote scope \"BASE\"";
    // b fails in r-engine, c too; Studio fails c for real and b clashes; b's solo run is lost
    // (the stand-in serve has no second run)
    let plan = json!({"TS/b.spec": {"kind": "fail"}, "TS/c.spec": {"kind": "fail"}});
    let (port, stop, h) = studio_serve(vec![studio_value(&[("TS/c.spec", "it fails", "failed")], &[("TS/b.spec", clash)])]);
    let r = cli(&home, &proj, plan, &json_engine(&["--then-studio", "--port", &port.to_string()]), &[]);
    stop.store(true, Ordering::SeqCst);
    assert_eq!(h.join().unwrap().len(), 2);
    // c's Studio failure stands; b is not run by Studio, so its r-engine failure counts unconfirmed
    assert_eq!((r.code, r.v["error"].is_null()), (2, true), "{} {}", r.v, r.stderr);
    assert_eq!((file(&r.v, "TS/c.spec")["studio"].as_str(), file(&r.v, "TS/b.spec")["studio"].as_str()), (Some("failed"), Some("notRun")), "{}", r.v);
    assert_eq!(r.v["unconfirmed"], json!(["TS/b.spec"]), "{}", r.v);
    assert!(r.v["studio"]["rerunAlone"][0]["error"].is_string(), "{}", r.v);
    // b routed only for virtual time (it passed in r-engine): nothing else fails, so the lost
    // solo run is the run's error, never a green exit
    let plan = json!({"TS/b.spec": {"frames": 400}, "TS/c.spec": {"kind": "fail"}});
    let (port, stop, h) = studio_serve(vec![studio_value(&[("TS/c.spec", "it fails", "passed")], &[("TS/b.spec", clash)])]);
    let r = cli(&home, &proj, plan, &json_engine(&["--then-studio", "--port", &port.to_string()]), &[]);
    stop.store(true, Ordering::SeqCst);
    let _ = h.join();
    assert_eq!(r.code, 1, "{}", r.v);
    assert!(r.v["error"].as_str().unwrap().contains("TS/b.spec alone failed"), "{}", r.v);
    assert_eq!(file(&r.v, "TS/c.spec")["studio"], "passed", "{}", r.v);
}

#[test]
fn the_rerun_alone_cap_counts_across_studio_groups() {
    let home = temp_home("cap");
    // six names under both TS roots: the shared Jest paths split the follow-up into two groups
    let names: Vec<String> = (0..6).map(|k| format!("x{k}")).collect();
    let mut specs: Vec<(String, &str)> = vec![];
    for n in &names {
        specs.push((format!("server/{n}"), SPEC));
        specs.push((format!("shared/{n}"), SPEC));
    }
    let specs_ref: Vec<(&str, &str)> = specs.iter().map(|(n, s)| (n.as_str(), *s)).collect();
    let proj = project(&home, &specs_ref, Value::Null);
    let pf = proj.join("test.project.json");
    let mut pj: Value = serde_json::from_slice(&std::fs::read(&pf).unwrap()).unwrap();
    pj["tree"]["ReplicatedStorage"]["TS"] = json!({"$path": "out/shared"});
    pj["tree"]["ReplicatedStorage"].as_object_mut().unwrap().remove("common");
    std::fs::write(&pf, pj.to_string()).unwrap();
    let plan: Value = names.iter().map(|n| (format!("TS/{n}.spec"), json!({"kind": "fail"}))).collect::<serde_json::Map<_, _>>().into();
    let clash = "[Blink]: An instance of blink is already running with the remote scope \"BASE\"";
    let errs: Vec<(String, &str)> = names.iter().map(|n| (format!("TS/{n}.spec"), clash)).collect();
    let errs_ref: Vec<(&str, &str)> = errs.iter().map(|(f, m)| (f.as_str(), *m)).collect();
    let group = studio_value(&[], &errs_ref);
    let alone = |n: &str| studio_value(&[(&format!("TS/{n}.spec"), "it fails", "passed")], &[]);
    // group 1, its six alone, group 2, its first four alone (the cap is 10 for the follow-up)
    let mut runs = vec![group.clone()];
    runs.extend(names.iter().map(|n| alone(n)));
    runs.push(group);
    runs.extend(names[..4].iter().map(|n| alone(n)));
    let (port, stop, h) = studio_serve(runs);
    let r = cli(&home, &proj, plan, &json_engine(&["--then-studio", "--port", &port.to_string()]), &[]);
    stop.store(true, Ordering::SeqCst);
    let bodies = h.join().unwrap();
    assert_eq!(bodies.len(), 12, "{bodies:?} {}", r.v);
    let capped: Vec<&str> = r.v["warnings"].as_array().unwrap().iter().filter_map(Value::as_str).filter(|w| w.starts_with("sharedDataModel:")).collect();
    assert_eq!(capped.len(), 2, "{}", r.v);
    assert!(capped[0].contains("TS/x4.spec") && capped[0].contains("10 at most"), "{capped:?}");
    // the two left as Studio reported them: load errors, so the run fails
    assert_eq!(r.code, 2, "{}", r.v);
}

#[test]
fn r_engine_gets_no_r_settings_and_dies_with_a_killed_gate() {
    let home = temp_home("killed");
    let proj = project(&home, &[("server/a", SPEC)], Value::Null);
    let plan = home.join("plan.json");
    std::fs::write(&plan, json!({"TS/a.spec": {"kind": "hang"}}).to_string()).unwrap();
    let seen = home.join("seen.json");
    let mut gate = std::process::Command::new(env!("CARGO_BIN_EXE_gate"))
        .args(["test", "--tier", "engine", "--json", "--port", &dead_port().to_string()])
        .current_dir(&proj)
        .env("USERPROFILE", &home)
        .env("HOME", &home)
        .env("GATE_RENGINE", fake())
        .env("GATE_FAKE_RENGINE_PLAN", &plan)
        .env("GATE_FAKE_RENGINE_SEEN", &seen)
        .env("GATE_ENGINE_FREE_RAM_MB", "64000")
        // settings that would keep r-engine alive or change its runs
        .env("R_ENGINE_PARENT_WATCH", "0")
        .env("R_INTERFACE_CACHE_DIR", home.join("cache"))
        .env("r_engine_frozen_clock", "1")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let t = Instant::now();
    let v: Value = loop {
        if let Some(v) = std::fs::read(&seen).ok().and_then(|b| serde_json::from_slice(&b).ok()) {
            break v;
        }
        assert!(t.elapsed() < Duration::from_secs(60), "the fake never started");
        assert!(gate.try_wait().unwrap().is_none(), "gate ended before r-engine started");
        std::thread::sleep(Duration::from_millis(50));
    };
    let env = v["env"].as_object().unwrap();
    assert_eq!(env.keys().map(|k| k.to_ascii_uppercase()).collect::<Vec<_>>(), vec!["R_INTERFACE_STATE_DIR"], "{v}");
    // gate dies mid-batch however it dies: its r-engine goes with it (Windows: the job object)
    gate.kill().unwrap();
    gate.wait().unwrap();
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
        use windows::Win32::System::Threading::{OpenProcess, TerminateProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE};
        let pid = v["pid"].as_u64().unwrap() as u32;
        // gone already (OpenProcess fails) or ends within the wait
        if let Ok(h) = unsafe { OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_TERMINATE, false, pid) } {
            let w = unsafe { WaitForSingleObject(h, 20_000) };
            unsafe {
                // never leave the stand-in behind when this fails (it holds the test's pipes)
                if w != WAIT_OBJECT_0 {
                    let _ = TerminateProcess(h, 1);
                }
                let _ = CloseHandle(h);
            }
            assert_eq!(w, WAIT_OBJECT_0, "r-engine (pid {pid}) outlived the killed gate");
        }
    }
    // elsewhere only r-engine's own parent watch ends it, which the stand-in hasn't: end it here
    #[cfg(not(windows))]
    {
        let _ = std::process::Command::new("kill").args(["-9", &v["pid"].to_string()]).status();
    }
}

#[test]
fn an_r_engine_whose_version_never_answers_is_stopped() {
    let home = temp_home("versionhang");
    let proj = project(&home, &[("server/a", SPEC)], Value::Null);
    let t = Instant::now();
    let r = cli(&home, &proj, json!({}), &json_engine(&[]), &[("GATE_FAKE_RENGINE_VERSION_HANG", "1"), ("GATE_RENGINE_VERSION_SECS", "1")]);
    assert_eq!(r.code, 1, "{}", r.v);
    assert!(r.v["error"].as_str().unwrap().contains("didn't answer within 1 s"), "{}", r.v);
    assert!(t.elapsed() < Duration::from_secs(30), "took {:?}", t.elapsed());
}

#[test]
fn auto_takes_a_refused_studio_start_like_serve_down() {
    let home = temp_home("autorefused");
    let proj = project(&home, &[("server/a", SPEC), ("server/u", SPEC)], Value::Null);
    // as the real serve: the POST is taken (200 with an id), and the refusal comes back as the
    // run's error, the run marked refused
    let (port, stop, h) = mini_serve(|method, url| match (method, url) {
        ("GET", "/gate/status") => (200, json!({})),
        ("POST", "/gate/test") => (200, json!({"id": "test-1", "studioName": "gate-test-1.rbxl", "state": "starting"})),
        ("GET", u) if u.starts_with("/gate/test?id=test-1") => (200, json!({"id": "test-1", "state": "done", "refused": true, "error": "not enough free RAM for a test Studio", "bootMs": null})),
        _ => (404, json!({"error": "no"})),
    });
    let r = cli(&home, &proj, json!({"TS/u.spec": {"kind": "blocked"}}), &["--tier", "auto", "--json", "--port", &port.to_string()], &[]);
    // --then-studio: the same refusal is an error
    let t = cli(&home, &proj, json!({"TS/u.spec": {"kind": "blocked"}}), &json_engine(&["--then-studio", "--port", &port.to_string()]), &[]);
    stop.store(true, Ordering::SeqCst);
    let seen = h.join().unwrap();
    assert!(seen.iter().any(|s| s == "POST /gate/test"), "{seen:?}");
    assert_eq!(r.code, 0, "{}", r.v);
    assert!(r.v["error"].is_null(), "{}", r.v);
    assert_eq!(r.v["studio"]["ran"], false, "{}", r.v);
    assert!(r.v["studio"]["reason"].as_str().unwrap().contains("not enough free RAM"), "{}", r.v);
    assert_eq!((file(&r.v, "TS/u.spec")["studio"].as_str(), r.v["numPassed"].as_u64()), (Some("notRun"), Some(1)));
    assert_eq!(t.code, 1, "{}", t.v);
    assert!(t.v["error"].as_str().unwrap().contains("not enough free RAM"), "{}", t.v);
}

#[test]
fn auto_without_r_engine_runs_plain_gate_test_in_studio() {
    let home = temp_home("autonoengine");
    let proj = project(&home, &[("server/a", SPEC)], Value::Null);
    let (port, stop, h) = mini_serve(|method, url| match (method, url) {
        ("POST", "/gate/test") => (200, json!({"id": "test-1", "studioName": "gate-test-1.rbxl"})),
        ("GET", u) if u.starts_with("/gate/test?id=test-1") => (200, json!({"state": "done", "numPassed": 1, "numFailed": 0, "numSkipped": 0, "numTotal": 1, "numSuites": 1, "numFailedSuites": 0,
            "tests": [{"file": "TS/a.spec", "name": "it works", "status": "passed", "failureMessages": []}], "failures": [], "suiteErrors": [], "error": null})),
        _ => (404, json!({"error": "no"})),
    });
    let r = cli(&home, &proj, json!({}), &["--tier", "auto", "--json", "--port", &port.to_string()], &[("GATE_RENGINE", home.join("nope.exe").to_str().unwrap())]);
    stop.store(true, Ordering::SeqCst);
    h.join().unwrap();
    assert_eq!(r.code, 0, "{} {}", r.v, r.stderr);
    assert_eq!((r.v["tier"].as_str(), r.v["numPassed"].as_u64()), (Some("studio"), Some(1)), "{}", r.v);
    assert!(r.v["warnings"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().starts_with("noEngine:")), "{}", r.v);
    assert!(r.batch.is_none());
}

#[test]
fn workers_come_from_machine_wide_slots() {
    let home = temp_home("slots");
    let names: Vec<String> = (0..4).map(|i| format!("server/f{i}")).collect();
    let specs: Vec<(&str, &str)> = names.iter().map(|n| (n.as_str(), SPEC)).collect();
    let proj = project(&home, &specs, Value::Null);
    let dir = home.join(".gate").join("engine").join("slots");
    std::fs::create_dir_all(&dir).unwrap();
    // another run holds slot 0 of 2: this one gets the other
    let held = std::fs::OpenOptions::new().create(true).truncate(false).read(true).write(true).open(dir.join("slot-0")).unwrap();
    held.lock().unwrap();
    let r = cli(&home, &proj, json!({}), &json_engine(&["--workers", "3"]), &[("GATE_ENGINE_SLOTS", "2")]);
    assert_eq!(r.code, 0, "{}", r.v);
    assert_eq!((r.v["engine"]["workers"].as_u64(), r.v["engine"]["workersWhy"].as_str()), (Some(1), Some("slots")), "{}", r.v);
    assert_eq!(r.batch.unwrap()["workers"], 1);
    // every slot taken: it waits, then gives up
    let r = cli(&home, &proj, json!({}), &json_engine(&[]), &[("GATE_ENGINE_SLOTS", "1"), ("GATE_ENGINE_SLOT_WAIT_SECS", "1")]);
    assert_eq!(r.code, 1, "{}", r.v);
    assert!(r.v["error"].as_str().unwrap().contains("slots"), "{}", r.v);
    assert!(r.batch.is_none());
    drop(held);
    // free again
    let r = cli(&home, &proj, json!({}), &json_engine(&[]), &[("GATE_ENGINE_SLOTS", "1")]);
    assert_eq!((r.code, r.v["engine"]["workers"].as_u64()), (0, Some(1)), "{}", r.v);
}

/// Copies `from` into `to`, files and folders.
fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        if e.file_type().unwrap().is_dir() {
            copy_tree(&e.path(), &to.join(e.file_name()));
        } else {
            std::fs::copy(e.path(), to.join(e.file_name())).unwrap();
        }
    }
}

/// The one test that runs the real r-engine, the one `gate engine install` put in this user's
/// own ~/.gate (read only), or `GATE_RENGINE`; never one on PATH. Its fixture
/// (`tests/fixtures/jest-engine`) carries the real Jest runtime, so this proves real Jest output
/// parses; every other test here uses the fake. Skipped, saying so, where r-engine isn't installed.
#[test]
fn real_rengine_runs_real_jest_specs_and_gate_parses_them() {
    let real_home = gate::auth::gate_dir().unwrap_or_default();
    let exe = match gate::engine::find(std::env::var_os("GATE_RENGINE"), &real_home, None) {
        Ok((exe, _)) => exe,
        Err(e) => {
            // straight to stderr: libtest captures eprintln! of a passing test
            use std::io::Write;
            let _ = writeln!(std::io::stderr(), "SKIPPED real_rengine_runs_real_jest_specs_and_gate_parses_them: no real r-engine here (gate engine install, or set GATE_RENGINE): {e}");
            return;
        }
    };
    let home = temp_home("real");
    // a copy: gate runs it from a scratch folder outside this repo
    let proj = home.join("proj");
    copy_tree(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures").join("jest-engine"), &proj);
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_gate"))
        .args(["test", "--tier", "engine", "--json", "--port", &dead_port().to_string()])
        .current_dir(&proj)
        .env("USERPROFILE", &home)
        .env("HOME", &home)
        .env("GATE_RENGINE", &exe)
        .env_remove("GATE_ENGINE_WORKERS")
        .env_remove("GATE_ENGINE_SLOTS")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let v: Value = serde_json::from_str(text.trim()).unwrap_or_else(|_| panic!("not one JSON object: {text:?} {stderr}"));
    // the failing test makes it exit 2: an r-engine failure is never final
    assert_eq!((out.status.code(), v["error"].clone()), (Some(2), Value::Null), "{v} {stderr}");
    assert_eq!((v["engine"]["source"].as_str(), v["engine"]["ran"].as_u64()), (Some("env"), Some(2)), "{v}");
    assert_eq!((v["numTotal"].as_u64(), v["numPassed"].as_u64(), v["numFailed"].as_u64()), (Some(4), Some(3), Some(1)), "{v}");
    assert_eq!((v["suiteErrors"].clone(), v["tested"].clone()), (json!([]), Value::Null), "{v}");
    let sum = file(&v, "TS/sum.spec");
    assert_eq!((sum["tier"].as_str(), sum["routed"].clone(), sum["engine"]["passed"].as_u64()), (Some("engine"), Value::Null, Some(2)), "{v}");
    let wrong = file(&v, "TS/wrong.spec");
    assert_eq!((reasons(wrong), wrong["unconfirmed"].as_bool()), (vec!["engineFail".to_string()], Some(true)), "{v}");
    // Jest's own names and message, as real Jest writes them
    let names: Vec<&str> = v["tests"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    for want in ["sum adds two numbers", "sum matches a table", "wrong still passes", "wrong fails on purpose"] {
        assert!(names.contains(&want), "{want} in {names:?}");
    }
    let f = &v["failures"][0];
    let msg = f["message"].as_str().unwrap();
    assert_eq!((f["file"].as_str(), f["test"].as_str()), (Some("TS/wrong.spec"), Some("wrong fails on purpose")), "{v}");
    assert!(msg.contains("Expected: 5") && msg.contains("Received: 4") && !msg.contains('\u{1b}'), "{msg:?}");
    let _ = std::fs::remove_dir_all(&home);
}

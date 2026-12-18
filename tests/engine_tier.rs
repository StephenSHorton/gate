//! `gate test --tier engine` end to end: the gate CLI against `examples/gate-fake-rengine.rs`
//! (via `GATE_RENGINE`), never the real r-engine. A temporary home, never ~/.gate; a dead
//! `--port` (nothing here starts a serve); 127.0.0.1 only.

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
    c.arg("test").args(args).current_dir(cwd).env("USERPROFILE", home).env("HOME", home).env("GATE_RENGINE", fake()).env("GATE_FAKE_RENGINE_LOG", &log).env("GATE_FAKE_RENGINE_PLAN", &plan_file).env_remove("GATE_ENGINE_WORKERS");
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
    assert_eq!((r.code, r.v["exitCode"].as_i64()), (2, Some(2)), "{}", r.v);
    assert_eq!((r.v["numFailed"].as_u64(), r.v["numPassed"].as_u64()), (Some(1), Some(2)));
    assert!(r.v["tests"].as_array().unwrap().iter().all(|t| t["tier"] == "engine"), "{}", r.v);
    assert_eq!(r.v["failures"][0], json!({"file": "TS/b.spec", "test": "it fails", "message": "Expected: 1\nReceived: 2", "tier": "engine"}));
    assert_eq!(file(&r.v, "TS/b.spec")["tier"], "engine");
}

#[test]
fn blocked_and_unemulated_files_are_routed_not_counted() {
    let home = temp_home("blocked");
    let proj = project(&home, &[("server/a", SPEC), ("server/u", SPEC), ("server/h", SPEC), ("server/t", SPEC), ("server/n", SPEC), ("server/s", SPEC)], Value::Null);
    let plan = json!({
        "TS/u.spec": {"kind": "blocked"}, "TS/h.spec": {"kind": "hiddenUnemulated"}, "TS/t.spec": {"kind": "code", "code": 124},
        "TS/n.spec": {"kind": "noResult"}, "TS/s.spec": {"kind": "suites2"},
    });
    let r = cli(&home, &proj, plan, &json_engine(&[]), &[]);
    assert_eq!(r.code, 0, "{}", r.v);
    assert_eq!((r.v["numTotal"].as_u64(), r.v["complete"].as_bool()), (Some(1), Some(false)), "{}", r.v);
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

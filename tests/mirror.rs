//! End to end over real HTTP on 127.0.0.1 (never another address: no firewall prompt),
//! with a real git repository in a temp folder.

use gate::mirror::Mirror;
use gate::server::{serve, Gate, Served};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

static N: AtomicU32 = AtomicU32::new(0);

fn temp_dir() -> PathBuf {
    let d = std::env::temp_dir().join(format!("gate-test-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
    let _ = std::fs::remove_dir_all(&d);
    d
}

struct Running {
    base: String,
    stop: Arc<AtomicBool>,
    dir: PathBuf,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn start(expect: Option<u64>, quiet_ms: u64) -> Running {
    start_with(expect, quiet_ms, None)
}

fn start_with(expect: Option<u64>, quiet_ms: u64, project: Option<PathBuf>) -> Running {
    let served = project
        .map(|p| {
            let places = gate::project::serve_place_ids(&p).unwrap();
            vec![Served { project: p, places }]
        })
        .unwrap_or_default();
    start_served(expect, quiet_ms, served)
}

fn start_served(expect: Option<u64>, quiet_ms: u64, served: Vec<Served>) -> Running {
    gate::set_time_scale(scale());
    gate::server::set_session_live(Duration::from_secs(600));
    let dir = temp_dir();
    let mirror = Mirror::new(&dir);
    mirror.ensure_repo().unwrap();
    mirror.git(&["config", "user.name", "test"]).unwrap();
    mirror.git(&["config", "user.email", "test@localhost"]).unwrap();
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr().to_ip().unwrap());
    let gate = Arc::new(Mutex::new(Gate::new(Some(mirror), served, expect.into_iter().collect(), Duration::from_millis(quiet_ms), false)));
    let stop = Arc::new(AtomicBool::new(false));
    let s2 = stop.clone();
    let handle = std::thread::spawn(move || serve(server, gate, s2));
    Running { base, stop, dir, handle: Some(handle) }
}

fn post(r: &Running, path: &str, body: Value) -> (u16, Value) {
    match ureq::post(&format!("{}{path}", r.base)).send_json(body) {
        Ok(resp) => (resp.status(), resp.into_json().unwrap()),
        Err(ureq::Error::Status(code, resp)) => (code, resp.into_json().unwrap()),
        Err(e) => panic!("{e}"),
    }
}

fn get(r: &Running, path: &str) -> Value {
    ureq::get(&format!("{}{path}", r.base)).call().unwrap().into_json().unwrap()
}

fn git(r: &Running, args: &[&str]) -> String {
    Mirror::new(&r.dir).git(args).unwrap()
}

fn module(id: u64, folder: u64, name: &str, src: &str) -> Value {
    json!({"id": id, "chain": [
        {"id": 1, "name": "ReplicatedStorage", "class": "ReplicatedStorage"},
        {"id": folder, "name": "Shared", "class": "Folder"},
        {"id": id, "name": name, "class": "ModuleScript"}], "source": src})
}

fn begin(r: &Running, place: u64) -> String {
    let (code, v) = post(r, "/gate/begin", json!({"protocol": gate::PROTOCOL, "placeId": place, "placeName": "Test Place", "userId": 7, "client": "studio-a"}));
    assert_eq!(code, 200, "{v}");
    v["session"].as_str().unwrap().to_string()
}

/// How much longer than on a quiet PC this test file may wait (`GATE_TIME_SCALE`, default 10
/// here): upper bounds only, so a busy PC makes the tests slower, never failing.
fn scale() -> f64 {
    std::env::var("GATE_TIME_SCALE").ok().and_then(|v| v.parse::<f64>().ok()).filter(|v| v.is_finite()).unwrap_or(10.0).clamp(1.0, 1000.0)
}

fn wait_for(mut f: impl FnMut() -> bool) {
    let t = std::time::Instant::now();
    while t.elapsed() < Duration::from_secs(4).mul_f64(scale()) {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("timed out");
}

#[test]
fn snapshot_then_quiet_commits() {
    let r = start(None, 200);
    assert_eq!(get(&r, "/gate/hello")["protocol"], gate::PROTOCOL);
    let s = begin(&r, 42);

    // first upload in two chunks: nothing is committed until initialDone
    let (c, _) = post(&r, "/gate/scripts", json!({"session": s, "scripts": [module(10, 2, "Config", "return {}\r\n")]}));
    assert_eq!(c, 200);
    assert!(Mirror::new(&r.dir).git(&["rev-parse", "HEAD"]).is_err(), "committed before initialDone");
    let (c, v) = post(&r, "/gate/scripts", json!({"session": s, "scripts": [module(11, 2, "Style", "return 1")], "initialDone": true}));
    assert_eq!(c, 200, "{v}");
    assert_eq!(git(&r, &["symbolic-ref", "--short", "HEAD"]), "studio/42");
    assert_eq!(git(&r, &["rev-list", "--count", "HEAD"]), "1");
    // bytes kept exactly, CRLF included
    let cfg = std::fs::read(r.dir.join("src/ReplicatedStorage/Shared/Config.luau")).unwrap();
    assert_eq!(cfg, b"return {}\r\n");
    assert!(git(&r, &["log", "-1", "--format=%s"]).starts_with("Snapshot of Test Place (42) from Studio: 2 scripts"));

    // an edit under a Coord claim, then a removal; one commit after the quiet spell
    let claims = json!([{"card": "boxes#7", "agent": "forklift-agent", "paths": ["ReplicatedStorage.Shared.Config"]}]);
    post(&r, "/gate/scripts", json!({"session": s, "scripts": [module(10, 2, "Config", "return {speed = 2}\n")], "claims": claims}));
    post(&r, "/gate/scripts", json!({"session": s, "removed": [11]}));
    wait_for(|| git(&r, &["rev-list", "--count", "HEAD"]) == "2");
    let msg = git(&r, &["log", "-1", "--format=%B"]);
    assert!(msg.starts_with("Studio: 2 scripts changed in Test Place (42)"), "{msg}");
    assert!(msg.contains("M ReplicatedStorage.Shared.Config"), "{msg}");
    assert!(msg.contains("D ReplicatedStorage.Shared.Style"), "{msg}");
    assert!(msg.contains("Claimed-By: boxes#7 forklift-agent (ReplicatedStorage.Shared.Config)"), "{msg}");
    assert!(!r.dir.join("src/ReplicatedStorage/Shared/Style.luau").exists());

    // resending identical text changes nothing
    post(&r, "/gate/scripts", json!({"session": s, "scripts": [module(10, 2, "Config", "return {speed = 2}\n")]}));
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(git(&r, &["rev-list", "--count", "HEAD"]), "2");

    let st = get(&r, "/gate/status");
    assert_eq!(st["places"][0]["scripts"], 1);
    assert_eq!(st["places"][0]["commits"], 2);
    assert_eq!(st["commits"], 2);
}

#[test]
fn delivered_models_make_no_mirror_files() {
    let r = start(None, 100);
    let s = begin(&r, 6);
    let (c, v) = post(&r, "/gate/scripts", json!({"session": s, "scripts": [module(10, 2, "Config", "return 1")], "initialDone": true}));
    assert_eq!(c, 200, "{v}");
    assert_eq!(git(&r, &["rev-list", "--count", "HEAD"]), "1");
    // a delivered ModuleScript package root (a model, never a script) and a table gate stamped
    let link = |id: u64, name: &str, class: &str| json!({"id": id, "name": name, "class": class});
    let pkg = json!({"id": 20, "chain": [link(1, "ReplicatedStorage", "ReplicatedStorage"), link(2, "Shared", "Folder"), link(20, "Pkg", "ModuleScript")],
        "gate": false, "foreign": false, "extras": false, "model": "{\"blob\":\"1111111111111111111111111111111111111111\",\"fp\":\"ab\"}"});
    let loc = json!({"id": 21, "chain": [link(1, "ReplicatedStorage", "ReplicatedStorage"), link(2, "Shared", "Folder"), link(21, "Loc", "LocalizationTable")],
        "gate": true, "foreign": false, "extras": false, "table": {"stamp": "{\"blob\":\"1111111111111111111111111111111111111111\",\"fp\":\"cd\"}", "edited": true}});
    let (c, v) = post(&r, "/gate/scripts", json!({"session": s, "folders": [pkg, loc]}));
    assert_eq!(c, 200, "{v}");
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["errors"], json!([]), "{v}");
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(git(&r, &["rev-list", "--count", "HEAD"]), "1", "a model or table made a commit");
    assert!(!r.dir.join("src/ReplicatedStorage/Shared/Pkg.luau").exists());
    assert!(!r.dir.join("src/ReplicatedStorage/Shared/Pkg").exists());
    assert!(!r.dir.join("src/ReplicatedStorage/Shared/Loc").exists());
    assert_eq!(get(&r, "/gate/status")["places"][0]["scripts"], 1);
    // gone again: removed like any folder, still no commit
    let (c, _) = post(&r, "/gate/scripts", json!({"session": s, "removed": [20, 21]}));
    assert_eq!(c, 200);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(git(&r, &["rev-list", "--count", "HEAD"]), "1");
}

#[test]
fn rename_folder_moves_files_in_one_commit() {
    let r = start(None, 100);
    let s = begin(&r, 5);
    post(&r, "/gate/scripts", json!({"session": s, "scripts": [module(10, 2, "A", "a"), module(11, 2, "B", "b")], "initialDone": true}));
    let renamed = |id: u64, name: &str, src: &str| {
        json!({"id": id, "chain": [
            {"id": 1, "name": "ReplicatedStorage", "class": "ReplicatedStorage"},
            {"id": 2, "name": "Common", "class": "Folder"},
            {"id": id, "name": name, "class": "ModuleScript"}], "source": src})
    };
    post(&r, "/gate/scripts", json!({"session": s, "scripts": [renamed(10, "A", "a"), renamed(11, "B", "b")]}));
    wait_for(|| git(&r, &["rev-list", "--count", "HEAD"]) == "2");
    assert!(r.dir.join("src/ReplicatedStorage/Common/A.luau").exists());
    assert!(!r.dir.join("src/ReplicatedStorage/Shared").exists());
    let tree: Value = serde_json::from_slice(&std::fs::read(r.dir.join("gate-tree.json")).unwrap()).unwrap();
    assert_eq!(tree[0]["path"], "ReplicatedStorage.Common.A");
}

#[test]
fn refuses_wrong_place_and_stale_session() {
    let r = start(Some(100), 100);
    let (code, v) = post(&r, "/gate/begin", json!({"protocol": gate::PROTOCOL, "placeId": 200}));
    assert_eq!(code, 409);
    assert!(v["error"].as_str().unwrap().contains("serves places [100]"));
    let (code, _) = post(&r, "/gate/begin", json!({"protocol": gate::PROTOCOL, "placeId": 0}));
    assert_eq!(code, 409);
    let (code, _) = post(&r, "/gate/begin", json!({"protocol": 99, "placeId": 100}));
    assert_eq!(code, 400);
    let old = begin(&r, 100);
    let _new = begin(&r, 100);
    let (code, v) = post(&r, "/gate/scripts", json!({"session": old, "scripts": []}));
    assert_eq!(code, 409);
    assert_eq!(v["error"], "unknown session");
}

#[test]
fn leaves_files_it_does_not_own() {
    let r = start(None, 100);
    std::fs::write(r.dir.join("README.md"), "notes").unwrap();
    let s = begin(&r, 9);
    post(&r, "/gate/scripts", json!({"session": s, "scripts": [module(10, 2, "A", "a")], "initialDone": true}));
    assert_eq!(std::fs::read_to_string(r.dir.join("README.md")).unwrap(), "notes");
    let files = git(&r, &["ls-files"]);
    assert!(!files.contains("README.md"), "{files}");
}

#[test]
fn malformed_claims_are_dropped_not_fatal() {
    let r = start(None, 100);
    let s = begin(&r, 3);
    let claims = json!([{"card": "x#1", "agent": "a", "paths": "Workspace.Foo"}, {"agent": "no card"}, 7,
                        {"card": "ok#2", "agent": "b", "paths": ["ReplicatedStorage.Shared.A", 5]}]);
    let (code, v) = post(&r, "/gate/scripts", json!({"session": s, "scripts": [module(10, 2, "A", "a")], "claims": claims, "initialDone": true}));
    assert_eq!(code, 200, "{v}");
    post(&r, "/gate/scripts", json!({"session": s, "scripts": [module(10, 2, "A", "a2")], "claims": claims}));
    wait_for(|| git(&r, &["rev-list", "--count", "HEAD"]) == "2");
    let msg = git(&r, &["log", "-1", "--format=%B"]);
    assert!(msg.contains("Claimed-By: ok#2 b (ReplicatedStorage.Shared.A)"), "{msg}");
    assert!(!msg.contains("x#1"), "{msg}");
}

#[test]
fn credit_is_fixed_when_the_change_arrives() {
    let r = start(None, 300);
    let s = begin(&r, 3);
    post(&r, "/gate/scripts", json!({"session": s, "scripts": [module(10, 2, "A", "a")], "initialDone": true}));
    // edit arrives with no claims; a claim shows up only in a later heartbeat
    post(&r, "/gate/scripts", json!({"session": s, "scripts": [module(10, 2, "A", "a2")], "claims": []}));
    let late = json!([{"card": "late#9", "agent": "z", "paths": ["ReplicatedStorage"]}]);
    post(&r, "/gate/scripts", json!({"session": s, "claims": late}));
    wait_for(|| git(&r, &["rev-list", "--count", "HEAD"]) == "2");
    let msg = git(&r, &["log", "-1", "--format=%B"]);
    assert!(!msg.contains("late#9"), "{msg}");
}

#[test]
fn renames_adds_and_net_nothing() {
    let r = start(None, 200);
    let s = begin(&r, 3);
    post(&r, "/gate/scripts", json!({"session": s, "scripts": [module(10, 2, "A", "a")], "initialDone": true}));
    // rename A -> B, add C, add then remove D
    post(&r, "/gate/scripts", json!({"session": s, "scripts": [module(10, 2, "B", "a"), module(11, 2, "C", "c"), module(12, 2, "D", "d")]}));
    post(&r, "/gate/scripts", json!({"session": s, "removed": [12]}));
    wait_for(|| git(&r, &["rev-list", "--count", "HEAD"]) == "2");
    let msg = git(&r, &["log", "-1", "--format=%B"]);
    assert!(msg.starts_with("Studio: 2 scripts changed"), "{msg}");
    assert!(msg.contains("R ReplicatedStorage.Shared.A -> ReplicatedStorage.Shared.B"), "{msg}");
    assert!(msg.contains("A ReplicatedStorage.Shared.C"), "{msg}");
    assert!(!msg.contains(".D"), "{msg}");
}

#[test]
fn second_studio_cannot_take_over_a_live_session() {
    let r = start(None, 100);
    let s = begin(&r, 3);
    post(&r, "/gate/scripts", json!({"session": s, "scripts": [], "initialDone": true}));
    // another place is its own session
    let (code, v) = post(&r, "/gate/begin", json!({"protocol": gate::PROTOCOL, "placeId": 4, "client": "studio-b"}));
    assert_eq!(code, 200, "{v}");
    // a second Studio for the same place is not
    let (code, v) = post(&r, "/gate/begin", json!({"protocol": gate::PROTOCOL, "placeId": 3, "client": "studio-c"}));
    assert_eq!(code, 409, "{v}");
    assert!(v["error"].as_str().unwrap().contains("one Studio per place"), "{v}");
    // the same Studio starting over is fine
    begin(&r, 3);
}

#[test]
fn existing_repo_without_attributes_switches_branch() {
    let r = start(None, 100);
    std::fs::write(r.dir.join("notes.txt"), "x").unwrap();
    git(&r, &["add", "notes.txt"]);
    git(&r, &["commit", "-q", "-m", "first"]);
    let s = begin(&r, 8);
    assert_eq!(git(&r, &["symbolic-ref", "--short", "HEAD"]), "studio/8");
    post(&r, "/gate/scripts", json!({"session": s, "scripts": [module(10, 2, "A", "a

")], "initialDone": true}));
    assert!(git(&r, &["show", "HEAD:.gitattributes"]).contains("* -text"));
    assert_eq!(std::fs::read(r.dir.join("src/ReplicatedStorage/Shared/A.luau")).unwrap(), b"a

");
}

#[test]
fn refuses_to_commit_foreign_staged_files() {
    let r = start(None, 100);
    let s = begin(&r, 8);
    std::fs::write(r.dir.join("mine.txt"), "x").unwrap();
    git(&r, &["add", "mine.txt"]);
    post(&r, "/gate/scripts", json!({"session": s, "scripts": [module(10, 2, "A", "a")], "initialDone": true}));
    let st = get(&r, "/gate/status");
    assert!(st["lastError"].as_str().unwrap_or("").contains("mine.txt"), "{st}");
    // unstage it: the snapshot is retried and lands without it
    git(&r, &["reset", "-q", "--", "mine.txt"]);
    wait_for(|| Mirror::new(&r.dir).git(&["rev-parse", "HEAD"]).is_ok());
    assert!(!git(&r, &["ls-files"]).contains("mine.txt"));
    assert!(git(&r, &["log", "-1", "--format=%s"]).starts_with("Snapshot of"));
}

#[test]
fn case_only_rename_reaches_git() {
    let r = start(None, 100);
    let s = begin(&r, 8);
    post(&r, "/gate/scripts", json!({"session": s, "scripts": [module(10, 2, "Foo", "f")], "initialDone": true}));
    post(&r, "/gate/scripts", json!({"session": s, "scripts": [module(10, 2, "foo", "f")]}));
    wait_for(|| git(&r, &["rev-list", "--count", "HEAD"]) == "2");
    let files = git(&r, &["ls-files", "src"]);
    assert_eq!(files, "src/ReplicatedStorage/Shared/foo.luau");
}

fn get_url(r: &Running, path: &str) -> Value {
    get(r, path)
}

/// Plays the Studio plugin: applies a job's ops to an in-memory "place" the same way the
/// Luau plugin does (expect checks included) and reports back.
fn apply(r: &Running, s: &str, place: &mut std::collections::BTreeMap<String, (String, Option<String>)>) -> usize {
    let out = get_url(r, &format!("/gate/outbox?session={s}"));
    let Some(job) = out["job"].as_u64() else { return 0 };
    let mut results = vec![];
    for op in out["ops"].as_array().unwrap() {
        let path = op["path"].as_array().unwrap().iter().map(|p| p.as_str().unwrap()).collect::<Vec<_>>().join(".");
        let res = match op["op"].as_str().unwrap() {
            "dir" => json!({"ok": true}),
            "put" => {
                let cur = place.get(&path).map(|(src, _)| src.clone());
                let expect = op["expect"].as_str().map(String::from);
                if cur != expect {
                    json!({"ok": false, "reason": "changed in Studio since gate looked"})
                } else {
                    place.insert(path, (op["source"].as_str().unwrap().into(), op["stamp"].as_str().map(String::from)));
                    json!({"ok": true})
                }
            }
            "del" => {
                place.remove(&path);
                json!({"ok": true})
            }
            "rmdir" => json!({"ok": true}),
            other => panic!("{other}"),
        };
        results.push(res);
    }
    let n = results.len();
    let (code, v) = post(r, "/gate/applied", json!({"session": s, "job": job, "results": results}));
    assert_eq!(code, 200, "{v}");
    n
}

fn scripts_of(place: &std::collections::BTreeMap<String, (String, Option<String>)>) -> Value {
    let mut ids = 100u64;
    let list: Vec<Value> = place
        .iter()
        .map(|(path, (src, stamp))| {
            let parts: Vec<&str> = path.split('.').collect();
            let chain: Vec<Value> = parts
                .iter()
                .enumerate()
                .map(|(i, n)| {
                    let last = i + 1 == parts.len();
                    json!({"id": if last { ids += 1; ids } else { 10 + i as u64 }, "name": n, "class": if last { "ModuleScript" } else { "Folder" }})
                })
                .collect();
            json!({"id": chain.last().unwrap()["id"], "chain": chain, "source": src, "stamp": stamp})
        })
        .collect();
    Value::Array(list)
}

#[test]
fn push_delivers_merges_and_refuses() {
    let proj = temp_dir();
    std::fs::create_dir_all(proj.join("out/lib")).unwrap();
    std::fs::write(proj.join("default.project.json"), r#"{"name":"t","globIgnorePaths":["**/package.json"],
        "servePlaceIds":[3],
        "tree":{"$className":"DataModel","ReplicatedStorage":{"$className":"ReplicatedStorage","TS":{"$path":"out"}}}}"#).unwrap();
    std::fs::write(proj.join("out/init.luau"), "return 'root'\n").unwrap();
    std::fs::write(proj.join("out/lib/A.luau"), "local a = 1\nlocal b = 2\nlocal c = 3\nreturn a\n").unwrap();
    std::fs::write(proj.join("out/lib/package.json"), "{}").unwrap();
    std::fs::write(proj.join("out/lib/types.d.ts"), "").unwrap();
    let r = start_with(None, 100, Some(proj.join("default.project.json")));
    let pf = proj.join("default.project.json").to_string_lossy().to_string();
    // a push must name its project
    assert_eq!(post(&r, "/gate/push", json!({})).0, 400);
    let s = begin(&r, 3);
    let mut place = std::collections::BTreeMap::new();
    post(&r, "/gate/scripts", json!({"session": s, "scripts": [], "initialDone": true}));

    // first push creates everything
    let (code, v) = post(&r, "/gate/push", json!({"project": pf}));
    assert_eq!(code, 200, "{v}");
    let id = v["job"].as_u64().unwrap();
    // a second push while one is in flight is refused
    assert_eq!(post(&r, "/gate/push", json!({"project": pf})).0, 409);
    assert_eq!(apply(&r, &s, &mut place), 3); // dir lib, put TS (init), put A
    let rep = get_url(&r, &format!("/gate/push?id={id}"));
    assert_eq!(rep["state"], "done");
    assert_eq!(rep["applied"], 3);
    assert_eq!(place["ReplicatedStorage.TS"].0, "return 'root'\n");

    // Studio edits line 1, the project edits line 3; Studio reports via the mirror
    place.get_mut("ReplicatedStorage.TS.lib.A").unwrap().0 = "local a = 10\nlocal b = 2\nlocal c = 3\nreturn a\n".into();
    std::fs::write(proj.join("out/lib/A.luau"), "local a = 1\nlocal b = 2\nlocal c = 30\nreturn a\n").unwrap();
    std::fs::write(proj.join("out/lib/B.luau"), "return 'b'\n").unwrap();
    post(&r, "/gate/scripts", json!({"session": s, "scripts": scripts_of(&place)}));
    let (_, v) = post(&r, "/gate/push", json!({"project": pf}));
    assert_eq!(v["merged"][0], "ReplicatedStorage.TS.lib.A", "{v}");
    apply(&r, &s, &mut place);
    assert_eq!(place["ReplicatedStorage.TS.lib.A"].0, "local a = 10\nlocal b = 2\nlocal c = 30\nreturn a\n");
    assert_eq!(place["ReplicatedStorage.TS.lib.B"].0, "return 'b'\n");

    // Studio and the project change the same line: refused, Studio keeps its text
    place.get_mut("ReplicatedStorage.TS.lib.A").unwrap().0 = "local a = 11\nlocal b = 2\nlocal c = 30\nreturn a\n".into();
    std::fs::write(proj.join("out/lib/A.luau"), "local a = 99\nlocal b = 2\nlocal c = 30\nreturn a\n").unwrap();
    post(&r, "/gate/scripts", json!({"session": s, "scripts": scripts_of(&place)}));
    let (_, v) = post(&r, "/gate/push", json!({"project": pf}));
    assert_eq!(v["refused"][0]["path"], "ReplicatedStorage.TS.lib.A", "{v}");
    assert_eq!(
        v["refused"][0]["conflicts"],
        json!([{"line": 1, "base": "local a = 1\n", "studio": "local a = 11\n", "git": "local a = 99\n"}]),
        "{v}"
    );
    // only the dir op for lib goes out: this simulated Studio never reports folders
    assert_eq!(v["ops"], 1, "{v}");
    apply(&r, &s, &mut place);
    assert_eq!(place["ReplicatedStorage.TS.lib.A"].0, "local a = 11\nlocal b = 2\nlocal c = 30\nreturn a\n");

    // an edit landing after the plan is caught by expect at apply time
    std::fs::write(proj.join("out/lib/B.luau"), "return 'b2'\n").unwrap();
    let (_, v) = post(&r, "/gate/push", json!({"project": pf}));
    let id = v["job"].as_u64().unwrap();
    place.get_mut("ReplicatedStorage.TS.lib.B").unwrap().0 = "return 'typed just now'\n".into();
    apply(&r, &s, &mut place);
    let rep = get_url(&r, &format!("/gate/push?id={id}"));
    assert_eq!(rep["failed"][0]["path"], "ReplicatedStorage.TS.lib.B", "{rep}");
    assert_eq!(place["ReplicatedStorage.TS.lib.B"].0, "return 'typed just now'\n");

    // deleting a file deletes its clean script
    std::fs::remove_file(proj.join("out/lib/B.luau")).unwrap();
    place.get_mut("ReplicatedStorage.TS.lib.B").unwrap().0 = "return 'b'\n".into(); // back to what gate wrote
    post(&r, "/gate/scripts", json!({"session": s, "scripts": scripts_of(&place)}));
    let (_, v) = post(&r, "/gate/push", json!({"project": pf}));
    assert!(v["refused"].as_array().unwrap().iter().all(|x| x["path"] != "ReplicatedStorage.TS.lib.B"), "{v}");
    apply(&r, &s, &mut place);
    assert!(!place.contains_key("ReplicatedStorage.TS.lib.B"));
    let _ = std::fs::remove_dir_all(&proj);
}

/// A git repo holding a project for place 3 (`ReplicatedStorage.TS` <- `out`), committed so
/// `git worktree add` works. Returns the repo folder.
fn project_repo() -> PathBuf {
    let repo = temp_dir();
    write_project(&repo, &[3], &[("A.luau", "return 'main'\n")]);
    let g = Mirror::new(&repo);
    g.git(&["init", "-q"]).unwrap();
    g.git(&["config", "user.name", "test"]).unwrap();
    g.git(&["config", "user.email", "test@localhost"]).unwrap();
    g.git(&["add", "-A"]).unwrap();
    g.git(&["commit", "-q", "-m", "project"]).unwrap();
    repo
}

fn write_project(dir: &std::path::Path, places: &[u64], files: &[(&str, &str)]) -> String {
    std::fs::create_dir_all(dir.join("out")).unwrap();
    let pf = dir.join("default.project.json");
    let json = json!({"name": "t", "servePlaceIds": places,
        "tree": {"$className": "DataModel", "ReplicatedStorage": {"$className": "ReplicatedStorage", "TS": {"$path": "out"}}}});
    std::fs::write(&pf, json.to_string()).unwrap();
    for (name, text) in files {
        std::fs::write(dir.join("out").join(name), text).unwrap();
    }
    pf.to_string_lossy().to_string()
}

fn connected(r: &Running) -> String {
    let s = begin(r, 3);
    post(r, "/gate/scripts", json!({"session": s, "scripts": [], "initialDone": true}));
    s
}

#[test]
fn push_from_another_worktree_delivers_its_project() {
    let repo = project_repo();
    let wt = temp_dir();
    Mirror::new(&repo).git(&["worktree", "add", "-q", &wt.to_string_lossy()]).unwrap();
    let wt_pf = write_project(&wt, &[3], &[("A.luau", "return 'worktree'\n"), ("B.luau", "return 'b'\n")]);
    let r = start_with(None, 100, Some(repo.join("default.project.json")));
    let s = connected(&r);
    let (code, v) = post(&r, "/gate/push", json!({"project": wt_pf}));
    assert_eq!(code, 200, "{v}");
    let want = gate::server::canonical(std::path::Path::new(&wt_pf)).unwrap();
    assert_eq!(v["project"].as_str().unwrap(), want.to_string_lossy(), "{v}");
    let mut place = std::collections::BTreeMap::new();
    apply(&r, &s, &mut place);
    assert_eq!(place["ReplicatedStorage.TS.A"].0, "return 'worktree'\n");
    assert_eq!(place["ReplicatedStorage.TS.B"].0, "return 'b'\n");
    let _ = std::fs::remove_dir_all(&wt);
    let _ = std::fs::remove_dir_all(&repo);
}

#[test]
fn push_of_a_foreign_project_is_refused() {
    let repo = project_repo();
    let other = temp_dir();
    let other_pf = write_project(&other, &[3], &[("A.luau", "return 'other'\n")]);
    let r = start_with(None, 100, Some(repo.join("default.project.json")));
    connected(&r);
    // a project outside the serve's repo
    let (code, v) = post(&r, "/gate/push", json!({"project": other_pf}));
    assert_eq!(code, 400, "{v}");
    assert!(v["error"].as_str().unwrap().contains("same git repo"), "{v}");
    // a file that isn't there
    let (code, v) = post(&r, "/gate/push", json!({"project": other.join("nope.json").to_string_lossy()}));
    assert_eq!(code, 400, "{v}");
    // a project in the repo that doesn't list the connected place
    let sub_pf = write_project(&repo.join("sub"), &[99], &[("A.luau", "x")]);
    let (code, v) = post(&r, "/gate/push", json!({"project": sub_pf}));
    assert_eq!(code, 409, "{v}");
    assert!(v["error"].as_str().unwrap().contains("servePlaceIds"), "{v}");
    assert!(get(&r, "/gate/status")["places"][0]["push"].is_null(), "nothing was queued");
    let _ = std::fs::remove_dir_all(&other);
    let _ = std::fs::remove_dir_all(&repo);
}

/// A project whose repo git can't read is refused with git's own words, not as a project the
/// serve doesn't deliver: the person learns what to fix. Nothing is queued.
#[test]
fn push_from_unreadable_repo_says_git_failed() {
    let repo = project_repo();
    let broken = temp_dir();
    let broken_pf = write_project(&broken, &[3], &[("A.luau", "return 'broken'
")]);
    let g = Mirror::new(&broken);
    g.git(&["init", "-q"]).unwrap();
    // a repo format this git doesn't know: every git command in it fails
    g.git(&["config", "core.repositoryformatversion", "99"]).unwrap();
    let r = start_with(None, 100, Some(repo.join("default.project.json")));
    connected(&r);
    let (code, v) = post(&r, "/gate/push", json!({"project": broken_pf}));
    assert_eq!(code, 400, "{v}");
    let e = v["error"].as_str().unwrap();
    assert!(e.starts_with("git couldn't read ") && e.contains("99"), "{v}");
    assert!(!e.contains("isn't a project this serve delivers"), "{v}");
    assert_eq!(e.matches("git couldn't read").count(), 1, "one folder, said once: {v}");
    assert!(get(&r, "/gate/status")["places"][0]["push"].is_null(), "nothing was queued");
    let _ = std::fs::remove_dir_all(&broken);
    let _ = std::fs::remove_dir_all(&repo);
}

/// The same project file in another clone of the served repo goes only to the served project's
/// places, even when the clone's own servePlaceIds list another connected place.
#[test]
fn push_from_another_clone_goes_only_to_the_served_places() {
    let repo = project_repo();
    write_project(&repo, &[3, 4], &[]);
    let g = Mirror::new(&repo);
    g.git(&["commit", "-q", "-am", "places 3 and 4"]).unwrap();
    let clone = temp_dir();
    g.git(&["clone", "-q", &repo.to_string_lossy(), &clone.to_string_lossy()]).unwrap();
    let clone_pf = clone.join("default.project.json").to_string_lossy().to_string();
    let pf = repo.join("default.project.json");
    // serve binds the project to place 3 only; place 4 connects as an extra place
    let r = start_served(Some(4), 100, vec![Served { project: gate::server::canonical(&pf).unwrap(), places: vec![3] }]);
    let s = begin(&r, 4);
    post(&r, "/gate/scripts", json!({"session": s, "scripts": [], "initialDone": true}));
    let (code, v) = post(&r, "/gate/push", json!({"project": clone_pf, "dryRun": true}));
    assert_eq!(code, 409, "{v}");
    let e = v["error"].as_str().unwrap();
    assert!(e.contains("another clone") && e.contains("[3]"), "{v}");
    // the served file itself still goes by its own servePlaceIds
    let (code, v) = post(&r, "/gate/push", json!({"project": pf.to_string_lossy(), "dryRun": true}));
    assert_eq!(code, 200, "{v}");
    assert_eq!(v["placeId"], 4, "{v}");
    let _ = std::fs::remove_dir_all(&clone);
    let _ = std::fs::remove_dir_all(&repo);
}

/// A clone's own servePlaceIds narrow where it goes: a clone whose file no longer lists the
/// served place is refused there, as any project that doesn't list a place is.
#[test]
fn push_from_a_clone_that_does_not_list_the_served_place_is_refused() {
    let repo = project_repo();
    let clone = temp_dir();
    Mirror::new(&repo).git(&["clone", "-q", &repo.to_string_lossy(), &clone.to_string_lossy()]).unwrap();
    let clone_pf = write_project(&clone, &[99], &[]);
    let r = start_with(None, 100, Some(repo.join("default.project.json")));
    connected(&r);
    for body in [json!({"project": clone_pf, "dryRun": true}), json!({"project": clone_pf, "dryRun": true, "place": 3})] {
        let (code, v) = post(&r, "/gate/push", body);
        assert_eq!(code, 409, "{v}");
        let e = v["error"].as_str().unwrap();
        assert!(e.contains("servePlaceIds") && e.contains("[99]"), "{v}");
    }
    // listing it again lets it in
    write_project(&clone, &[3], &[]);
    let (code, v) = post(&r, "/gate/push", json!({"project": clone_pf, "dryRun": true}));
    assert_eq!(code, 200, "{v}");
    assert_eq!(v["placeId"], 3, "{v}");
    let _ = std::fs::remove_dir_all(&clone);
    let _ = std::fs::remove_dir_all(&repo);
}

/// The same root commit alone doesn't make a clone: two games started from one template share
/// it. A clone shares a remote with the served repo, or one names the other as a remote.
#[test]
fn push_from_a_repo_sharing_only_the_root_commit_is_refused() {
    let repo = project_repo();
    let game = temp_dir();
    Mirror::new(&repo).git(&["clone", "-q", &repo.to_string_lossy(), &game.to_string_lossy()]).unwrap();
    let gg = Mirror::new(&game);
    let game_pf = game.join("default.project.json").to_string_lossy().to_string();
    let r = start_with(None, 100, Some(repo.join("default.project.json")));
    connected(&r);
    let foreign = |what: &str| {
        let (code, v) = post(&r, "/gate/push", json!({"project": game_pf, "dryRun": true}));
        assert_eq!(code, 400, "{what}: {v}");
        assert!(v["error"].as_str().unwrap().contains("isn't a project this serve delivers"), "{what}: {v}");
    };
    // the remote re-pointed at another game's repo
    gg.git(&["remote", "set-url", "origin", "https://github.com/someone/other-game.git"]).unwrap();
    foreign("re-pointed remote");
    // no remote at all
    gg.git(&["remote", "remove", "origin"]).unwrap();
    foreign("no remote");
    // both clones of one hosted repo, named in different URL forms: the same repo
    Mirror::new(&repo).git(&["remote", "add", "origin", "git@github.com:Someone/Game.git"]).unwrap();
    gg.git(&["remote", "add", "origin", "https://github.com/someone/game/"]).unwrap();
    let (code, v) = post(&r, "/gate/push", json!({"project": game_pf, "dryRun": true}));
    assert_eq!(code, 200, "{v}");
    assert_eq!(v["placeId"], 3, "{v}");
    assert!(get(&r, "/gate/status")["places"][0]["push"].is_null(), "nothing was queued");
    let _ = std::fs::remove_dir_all(&game);
    let _ = std::fs::remove_dir_all(&repo);
}

/// A gate.repoId declared in a project file doesn't make another repo a clone by itself.
#[test]
fn push_from_a_repo_declaring_the_same_repo_id_is_refused() {
    let make = |text: &str| {
        let dir = temp_dir();
        write_project(&dir, &[3], &[("A.luau", text)]);
        let pf = dir.join("default.project.json");
        let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&pf).unwrap()).unwrap();
        v["gate"] = json!({"repoId": "shared_game"});
        std::fs::write(&pf, v.to_string()).unwrap();
        let g = Mirror::new(&dir);
        g.git(&["init", "-q"]).unwrap();
        g.git(&["config", "user.name", "test"]).unwrap();
        g.git(&["config", "user.email", "test@localhost"]).unwrap();
        g.git(&["add", "-A"]).unwrap();
        g.git(&["commit", "-q", "-m", text]).unwrap();
        dir
    };
    let (repo, other) = (make("return 'served'\n"), make("return 'other'\n"));
    let r = start_with(None, 100, Some(repo.join("default.project.json")));
    connected(&r);
    let (code, v) = post(&r, "/gate/push", json!({"project": other.join("default.project.json").to_string_lossy(), "dryRun": true}));
    assert_eq!(code, 400, "{v}");
    assert!(v["error"].as_str().unwrap().contains("isn't a project this serve delivers"), "{v}");
    let _ = std::fs::remove_dir_all(&other);
    let _ = std::fs::remove_dir_all(&repo);
}

#[test]
fn finished_job_still_readable_after_another_push() {
    let repo = project_repo();
    let pf = repo.join("default.project.json").to_string_lossy().to_string();
    let r = start_with(None, 100, Some(repo.join("default.project.json")));
    let s = connected(&r);
    let mut place = std::collections::BTreeMap::new();
    let (_, v) = post(&r, "/gate/push", json!({"project": pf}));
    let first = v["job"].as_u64().unwrap();
    apply(&r, &s, &mut place);
    post(&r, "/gate/scripts", json!({"session": s, "scripts": scripts_of(&place)}));
    write_project(&repo, &[3], &[("B.luau", "return 'b'\n")]);
    let (code, v) = post(&r, "/gate/push", json!({"project": pf}));
    assert_eq!(code, 200, "{v}");
    let second = v["job"].as_u64().unwrap();
    assert_ne!(first, second);
    apply(&r, &s, &mut place);
    let rep = get(&r, &format!("/gate/push?id={first}"));
    assert_eq!(rep["state"], "done", "{rep}");
    assert_eq!(rep["applied"], 2, "{rep}"); // dir TS, put A
    assert_eq!(get(&r, &format!("/gate/push?id={second}"))["state"], "done");
    let _ = std::fs::remove_dir_all(&repo);
}

#[test]
fn late_applied_is_accepted() {
    let repo = project_repo();
    let pf = repo.join("default.project.json").to_string_lossy().to_string();
    let r = start_with(None, 100, Some(repo.join("default.project.json")));
    let s = connected(&r);
    let (_, v) = post(&r, "/gate/push", json!({"project": pf}));
    let id = v["job"].as_u64().unwrap();
    let out = get(&r, &format!("/gate/outbox?session={s}"));
    assert_eq!(out["job"].as_u64(), Some(id));
    // Studio reconnects while the old session is still applying: gate gives up on the job
    let s2 = begin(&r, 3);
    let rep = get(&r, &format!("/gate/push?id={id}"));
    assert_eq!(rep["state"], "failed", "{rep}");
    let texts = |r: &Running| -> Vec<String> {
        get(r, "/gate/events?since=0")["events"].as_array().unwrap().iter().map(|e| format!("{} {}", e["level"].as_str().unwrap(), e["text"].as_str().unwrap())).collect()
    };
    let t = texts(&r);
    assert!(t.iter().any(|t| t == &format!("warn push {id} to place:3 failed: Studio reconnected before the push was applied; push again")), "{t:#?}");
    let results: Vec<Value> = out["ops"].as_array().unwrap().iter().map(|_| json!({"ok": true})).collect();
    // a session the job never went to can't close it
    let (code, _) = post(&r, "/gate/applied", json!({"session": "someone-else", "job": id, "results": results}));
    assert_eq!(code, 409);
    // the old session's report still lands, and the job is done with its real results
    let (code, v) = post(&r, "/gate/applied", json!({"session": s, "job": id, "results": results}));
    assert_eq!(code, 200, "{v}");
    let rep = get(&r, &format!("/gate/push?id={id}"));
    assert_eq!(rep["state"], "done", "{rep}");
    assert_eq!(rep["late"], true, "{rep}");
    assert_eq!(rep["applied"], results.len(), "{rep}");
    assert!(rep["error"].is_null(), "{rep}");
    let t = texts(&r);
    assert!(t.iter().any(|t| t.starts_with("info push") && t.ends_with("(late)")), "{t:#?}");
    // a second report for the same job is not taken
    let (code, _) = post(&r, "/gate/applied", json!({"session": s2, "job": id, "results": results}));
    assert_eq!(code, 404);
    let _ = std::fs::remove_dir_all(&repo);
}

/// A git repo with a lobby project (place 1, `lobby/`) and a game project (place 2, `game/`),
/// plus `both.project.json` listing both places. Returns (repo, lobby, game, both).
fn two_place_repo() -> (PathBuf, String, String, String) {
    let repo = temp_dir();
    let mk = |name: &str, places: &[u64], dir: &str, file: &str, text: &str| -> String {
        std::fs::create_dir_all(repo.join(dir)).unwrap();
        std::fs::write(repo.join(dir).join(file), text).unwrap();
        let pf = repo.join(format!("{name}.project.json"));
        let json = json!({"name": name, "servePlaceIds": places,
            "tree": {"$className": "DataModel", "ReplicatedStorage": {"$className": "ReplicatedStorage", "TS": {"$path": dir}}}});
        std::fs::write(&pf, json.to_string()).unwrap();
        pf.to_string_lossy().to_string()
    };
    let lobby = mk("lobby", &[1], "lobby", "Lobby.luau", "return 'lobby'\n");
    let game = mk("game", &[2], "game", "Game.luau", "return 'game'\n");
    let both = mk("both", &[1, 2], "game", "Game.luau", "return 'game'\n");
    let g = Mirror::new(&repo);
    g.git(&["init", "-q"]).unwrap();
    g.git(&["config", "user.name", "test"]).unwrap();
    g.git(&["config", "user.email", "test@localhost"]).unwrap();
    g.git(&["add", "-A"]).unwrap();
    g.git(&["commit", "-q", "-m", "projects"]).unwrap();
    (repo, lobby, game, both)
}

fn served(pf: &str) -> Served {
    let p = PathBuf::from(pf);
    let places = gate::project::serve_place_ids(&p).unwrap();
    Served { project: p, places }
}

fn begin_as(r: &Running, place: u64, client: &str) -> String {
    let (code, v) = post(r, "/gate/begin", json!({"protocol": gate::PROTOCOL, "placeId": place, "placeName": format!("P{place}"), "client": client}));
    assert_eq!(code, 200, "{v}");
    let s = v["session"].as_str().unwrap().to_string();
    let (code, v) = post(r, "/gate/scripts", json!({"session": s, "scripts": [module(10 + place, 2, &format!("M{place}"), "return 0")], "initialDone": true}));
    assert_eq!(code, 200, "{v}");
    s
}

#[test]
fn multi_place_serve_routes_pushes_and_mirrors_per_place() {
    let (repo, lobby, game, both) = two_place_repo();
    let r = start_served(None, 100, vec![served(&lobby), served(&game)]);
    assert_eq!(get(&r, "/gate/hello")["places"], json!([1, 2]));
    // nothing connected yet
    let (code, v) = post(&r, "/gate/push", json!({"project": game}));
    assert_eq!(code, 409, "{v}");
    assert!(v["error"].as_str().unwrap().contains("Open the place in Studio"), "{v}");

    let s1 = begin_as(&r, 1, "studio-lobby");
    let s2 = begin_as(&r, 2, "studio-game");
    // a second Studio for the lobby is refused while the first is live; a third place isn't served.
    // The lobby's plugin speaks first, as it would every few seconds: under a loaded test run
    // the two begins above can take longer than a session stays live without a request.
    post(&r, "/gate/scripts", json!({"session": s1, "scripts": []}));
    let (code, v) = post(&r, "/gate/begin", json!({"protocol": gate::PROTOCOL, "placeId": 1, "client": "studio-other"}));
    assert_eq!(code, 409, "{v}");
    let (code, _) = post(&r, "/gate/begin", json!({"protocol": gate::PROTOCOL, "placeId": 3, "client": "studio-other"}));
    assert_eq!(code, 409);

    // each place's snapshot is on its own branch of the one mirror
    let place_json = |b: &str| -> Value { serde_json::from_str(&git(&r, &["show", &format!("{b}:gate-place.json")])).unwrap() };
    assert_eq!(place_json("studio/1")["placeId"], 1);
    assert_eq!(place_json("studio/2")["placeId"], 2);
    let files1 = git(&r, &["ls-tree", "-r", "--name-only", "studio/1"]);
    assert!(files1.contains("M1.luau") && !files1.contains("M2.luau"), "{files1}");
    let files2 = git(&r, &["ls-tree", "-r", "--name-only", "studio/2"]);
    assert!(files2.contains("M2.luau") && !files2.contains("M1.luau"), "{files2}");
    // and its own history: place 2's branch doesn't grow out of place 1's
    assert_eq!(git(&r, &["rev-list", "--count", "studio/2"]), "1");
    // a later edit in place 1 lands on studio/1 even though studio/2 was committed last
    post(&r, "/gate/scripts", json!({"session": s1, "scripts": [module(11, 2, "M1", "return 1")]}));
    wait_for(|| git(&r, &["rev-list", "--count", "studio/1"]) == "2");
    assert_eq!(git(&r, &["rev-list", "--count", "studio/2"]), "1");
    assert!(git(&r, &["show", "studio/1:src/ReplicatedStorage/Shared/M1.luau"]).contains("return 1"));

    // pushes go to the place their project is bound to, and both can be in flight at once
    let (code, v) = post(&r, "/gate/push", json!({"project": game}));
    assert_eq!(code, 200, "{v}");
    assert_eq!(v["placeId"], 2, "{v}");
    let (code, v) = post(&r, "/gate/push", json!({"project": lobby}));
    assert_eq!(code, 200, "{v}");
    assert_eq!(v["placeId"], 1, "{v}");
    let mut lobby_place = std::collections::BTreeMap::new();
    let mut game_place = std::collections::BTreeMap::new();
    apply(&r, &s2, &mut game_place);
    apply(&r, &s1, &mut lobby_place);
    assert_eq!(game_place["ReplicatedStorage.TS.Game"].0, "return 'game'\n");
    assert_eq!(lobby_place["ReplicatedStorage.TS.Lobby"].0, "return 'lobby'\n");
    assert!(!game_place.contains_key("ReplicatedStorage.TS.Lobby"));

    // a project listing both connected places is ambiguous unless --place picks one
    let (code, v) = post(&r, "/gate/push", json!({"project": both, "dryRun": true}));
    assert_eq!(code, 409, "{v}");
    assert!(v["error"].as_str().unwrap().contains("--place"), "{v}");
    let (code, v) = post(&r, "/gate/push", json!({"project": both, "dryRun": true, "place": 2}));
    assert_eq!(code, 200, "{v}");
    assert_eq!(v["placeId"], 2);

    let st = get(&r, "/gate/status");
    let places = st["places"].as_array().unwrap();
    assert_eq!(places.len(), 2, "{st}");
    assert_eq!(places[0]["placeName"], "P1");
    assert!(places[0]["project"].as_str().unwrap().ends_with("lobby.project.json"), "{st}");
    assert_eq!(places[1]["push"]["state"], "done", "{st}");
    let _ = std::fs::remove_dir_all(&repo);
}

#[test]
fn dry_run_plans_without_queueing() {
    let repo = project_repo();
    let pf = repo.join("default.project.json").to_string_lossy().to_string();
    let r = start_with(None, 100, Some(repo.join("default.project.json")));
    let s = connected(&r);
    let (code, v) = post(&r, "/gate/push", json!({"project": pf, "dryRun": true}));
    assert_eq!(code, 200, "{v}");
    assert_eq!(v["dryRun"], true);
    assert_eq!(v["state"], "planned");
    assert!(v["job"].is_null(), "{v}");
    assert_eq!(v["plan"], json!([{"op": "dir", "path": "ReplicatedStorage.TS"}, {"op": "create", "path": "ReplicatedStorage.TS.A"}]), "{v}");
    assert!(get(&r, &format!("/gate/outbox?session={s}"))["job"].is_null(), "a dry run queued a job");
    assert!(get(&r, "/gate/status")["places"][0]["push"].is_null());
    // and a real push afterwards still goes through
    let (code, _) = post(&r, "/gate/push", json!({"project": pf}));
    assert_eq!(code, 200);
    let _ = std::fs::remove_dir_all(&repo);
}

fn port_of(r: &Running) -> String {
    r.base.rsplit(':').next().unwrap().to_string()
}

fn gate_cli(args: &[&str]) -> (i32, String, String) {
    // An empty home of its own: never the real ~/.gate (copies.json decides push targets).
    let home = std::env::temp_dir().join(format!("gate-mirror-home-{}", std::process::id()));
    std::fs::create_dir_all(&home).unwrap();
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_gate"))
        .args(args)
        .env("USERPROFILE", &home)
        .env("HOME", &home)
        .env("GATE_TIME_SCALE", scale().to_string())
        .env_remove("ROBLOX_API_KEY")
        .output()
        .unwrap();
    (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).into(), String::from_utf8_lossy(&out.stderr).into())
}

#[test]
fn cli_json_is_one_object_with_documented_shape() {
    let repo = project_repo();
    let pf = repo.join("default.project.json").to_string_lossy().to_string();
    let r = start_with(None, 100, Some(repo.join("default.project.json")));
    let port = port_of(&r);
    connected(&r);

    let (code, out, _) = gate_cli(&["push", "--project", &pf, "--dry-run", "--json", "--port", &port]);
    assert_eq!(code, 0, "{out}");
    let v: Value = serde_json::from_str(out.trim()).expect("stdout is one JSON object");
    for k in ["dryRun", "job", "state", "placeId", "project", "ops", "plan", "applied", "unchanged", "merged", "refused", "failed", "error", "late", "exitCode"] {
        assert!(v.get(k).is_some(), "missing {k}: {v}");
    }
    assert_eq!(v["placeId"], 3);
    assert_eq!(v["exitCode"], 0);
    assert_eq!(v["plan"][1]["op"], "create");

    let (code, out, _) = gate_cli(&["status", "--json", "--port", &port]);
    assert_eq!(code, 0);
    let v: Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(v["places"][0]["placeId"], 3, "{v}");
    assert_eq!(v["places"][0]["connected"], true, "{v}");
    let (code, out, _) = gate_cli(&["status", "--port", &port]);
    assert_eq!(code, 0);
    assert!(out.contains("place 3 Test Place: connected"), "{out}");

    // a refusal the server answers is exit 1 with the error as JSON
    let (code, out, _) = gate_cli(&["push", "--project", &pf, "--json", "--place", "99", "--port", &port]);
    assert_eq!(code, 1, "{out}");
    let v: Value = serde_json::from_str(out.trim()).unwrap();
    assert!(v["error"].as_str().unwrap().contains("place 99"), "{v}");
    assert_eq!(v["exitCode"], 1);

    // no serve at all
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port().to_string();
    let (code, out, _) = gate_cli(&["status", "--json", "--port", &free]);
    assert_eq!(code, 1);
    let v: Value = serde_json::from_str(out.trim()).unwrap();
    assert!(v["error"].as_str().unwrap().contains("gate serve --project"), "{v}");
    let (code, out, err) = gate_cli(&["push", "--project", &pf, "--port", &free]);
    assert_eq!(code, 1);
    assert!(out.is_empty(), "{out}");
    assert!(err.contains("no gate serve"), "{err}");
    let _ = std::fs::remove_dir_all(&repo);
}

#[test]
fn cli_push_reports_refusals_with_exit_2() {
    let repo = project_repo();
    let pf = repo.join("default.project.json").to_string_lossy().to_string();
    let r = start_with(None, 100, Some(repo.join("default.project.json")));
    let port = port_of(&r);
    let s = connected(&r);
    // Studio already has a script gate didn't write where the project wants one: refused
    let mut place = std::collections::BTreeMap::new();
    place.insert("ReplicatedStorage.TS.A".to_string(), ("return 'hand made'\n".to_string(), None));
    post(&r, "/gate/scripts", json!({"session": s, "scripts": scripts_of(&place)}));
    let (code, out, _) = gate_cli(&["push", "--project", &pf, "--dry-run", "--json", "--port", &port]);
    let v: Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(code, 2, "{v}");
    assert_eq!(v["exitCode"], 2);
    assert_eq!(v["refused"][0]["path"], "ReplicatedStorage.TS.A", "{v}");
    let (code, out, _) = gate_cli(&["push", "--project", &pf, "--dry-run", "--port", &port]);
    assert_eq!(code, 2);
    assert!(out.contains("refused ReplicatedStorage.TS.A"), "{out}");
    let _ = std::fs::remove_dir_all(&repo);
}

#[test]
fn cli_push_shows_each_clash_with_base_studio_and_git() {
    let repo = project_repo();
    let base = "local a = 1\nlocal b = 2\nlocal c = 3\nreturn a\n";
    let pf = write_project(&repo, &[3], &[("A.luau", base)]);
    let r = start_with(None, 100, Some(repo.join("default.project.json")));
    let port = port_of(&r);
    let s = connected(&r);
    // a plan keeps the base gate would write, to merge with later
    let (code, _, _) = gate_cli(&["push", "--project", &pf, "--dry-run", "--json", "--port", &port]);
    assert_eq!(code, 0);
    // Studio edits line 1 of what gate wrote
    let mut place = std::collections::BTreeMap::new();
    let studio = "local a = 11\nlocal b = 2\nlocal c = 3\nreturn a\n";
    place.insert("ReplicatedStorage.TS.A".to_string(), (studio.to_string(), Some(gate::deliver::hash(base))));
    post(&r, "/gate/scripts", json!({"session": s, "scripts": scripts_of(&place)}));

    // the project edits another line: merged, and no conflicts anywhere
    write_project(&repo, &[3], &[("A.luau", "local a = 1\nlocal b = 2\nlocal c = 30\nreturn a\n")]);
    let (code, out, _) = gate_cli(&["push", "--project", &pf, "--dry-run", "--json", "--port", &port]);
    let v: Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["merged"][0], "ReplicatedStorage.TS.A", "{v}");
    assert!(!out.contains("conflicts"), "{out}");
    let (_, out, _) = gate_cli(&["push", "--project", &pf, "--dry-run", "--port", &port]);
    assert!(out.contains("merged ReplicatedStorage.TS.A") && !out.contains("clash"), "{out}");

    // the project adds a line above and edits Studio's line too: refused, with all three texts
    write_project(&repo, &[3], &[("A.luau", "-- top\nlocal a = 99\nlocal b = 2\nlocal c = 3\nreturn a\n")]);
    let (code, out, _) = gate_cli(&["push", "--project", &pf, "--dry-run", "--json", "--port", &port]);
    let v: Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(code, 2, "{v}");
    let x = &v["refused"][0];
    assert_eq!(x["path"], "ReplicatedStorage.TS.A", "{v}");
    assert!(x["reason"].as_str().unwrap().contains("1 conflicting change"), "{v}");
    assert_eq!(
        x["conflicts"],
        json!([{"line": 1, "base": "local a = 1\n", "studio": "local a = 11\n", "git": "-- top\nlocal a = 99\n"}]),
        "{v}"
    );
    assert!(x.get("moreConflicts").is_none(), "{v}");
    let (code, out, _) = gate_cli(&["push", "--project", &pf, "--dry-run", "--port", &port]);
    assert_eq!(code, 2);
    for want in [
        "refused ReplicatedStorage.TS.A: edited in Studio and in the project: 1 conflicting change",
        "clash at Studio line 1:",
        "base   | local a = 1\n",
        "studio | local a = 11\n",
        "git    | -- top\n",
        "       | local a = 99\n",
    ] {
        assert!(out.contains(want), "{want:?} in {out}");
    }
    let _ = std::fs::remove_dir_all(&repo);
}

#[test]
fn plugin_install_writes_the_embedded_plugin() {
    let root = temp_dir();
    let dir = root.join("Plugins");
    let d = dir.to_string_lossy().to_string();
    // gate_cli's home is per process: a failed earlier run of this test may have left backups
    let backups = std::env::temp_dir().join(format!("gate-mirror-home-{}", std::process::id())).join(".gate").join(gate::PLUGIN_BACKUP_DIR);
    let _ = std::fs::remove_dir_all(&backups);
    let (code, out, err) = gate_cli(&["plugin", "install", "--path", &d]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("installed the Gate plugin") && out.contains("next start"), "{out}");
    assert_eq!(std::fs::read_to_string(dir.join("Gate.lua")).unwrap(), gate::PLUGIN_SOURCE);
    let (_, out, _) = gate_cli(&["plugin", "install", "--path", &d]);
    assert!(out.contains("already"), "{out}");
    std::fs::write(dir.join("Gate.lua"), "old").unwrap();
    let (_, out, _) = gate_cli(&["plugin", "install", "--path", &d]);
    assert!(out.contains("updated"), "{out}");
    // the replaced plugin is kept in gate_cli's own home, never the real ~/.gate, with the way back
    let kept: Vec<_> = std::fs::read_dir(&backups).unwrap().map(|e| e.unwrap().path()).collect();
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert_eq!(std::fs::read_to_string(&kept[0]).unwrap(), "old");
    assert!(out.contains(&format!("kept the old plugin at {}", kept[0].display())) && out.contains(&gate::plugin_restore_command(&kept[0], &dir.join("Gate.lua"))), "{out}");
    let _ = std::fs::remove_dir_all(&backups);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn plugin_install_goes_to_gate_plugins_dir_when_set() {
    let root = temp_dir();
    let (seam, local) = (root.join("seam").join("Plugins"), root.join("localappdata"));
    std::fs::create_dir_all(&local).unwrap();
    let home = root.join("home");
    std::fs::create_dir_all(&home).unwrap();
    // no --path: GATE_PLUGINS_DIR decides; LOCALAPPDATA and HOME are scratch too, in case it didn't
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_gate"))
        .args(["plugin", "install"])
        .env("GATE_PLUGINS_DIR", &seam)
        .env("LOCALAPPDATA", &local)
        .env("USERPROFILE", &home)
        .env("HOME", &home)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(std::fs::read_to_string(seam.join("Gate.lua")).unwrap(), gate::PLUGIN_SOURCE);
    assert_eq!(std::fs::read_dir(&local).unwrap().count(), 0, "nothing under LOCALAPPDATA");
    let _ = std::fs::remove_dir_all(&root);
}

/// Plays the plugin with folders: a place of scripts and gate-marked folders by dotted path,
/// with stable ids, reported the way the plugin reports them.
#[derive(Default)]
struct FolderPlace {
    ids: std::collections::BTreeMap<String, u64>,
    last_id: u64,
    scripts: std::collections::BTreeMap<String, (String, Option<String>)>,
    /// Script classes other than ModuleScript.
    classes: std::collections::BTreeMap<String, String>,
    folders: std::collections::BTreeSet<String>,
    removed: Vec<u64>,
}

impl FolderPlace {
    fn id(&mut self, path: &str) -> u64 {
        if let Some(id) = self.ids.get(path) {
            return *id;
        }
        self.last_id = self.last_id.max(99) + 1;
        self.ids.insert(path.to_string(), self.last_id);
        self.last_id
    }

    fn class(&self, path: &str) -> String {
        match self.scripts.contains_key(path) {
            true => self.classes.get(path).cloned().unwrap_or_else(|| "ModuleScript".into()),
            false => "Folder".into(),
        }
    }

    fn chain(&mut self, path: &str) -> Vec<Value> {
        let parts: Vec<&str> = path.split('.').collect();
        (0..parts.len())
            .map(|i| {
                let p = parts[..=i].join(".");
                let class = if i == 0 { parts[0].to_string() } else { self.class(&p) };
                json!({"id": self.id(&p), "name": parts[i], "class": class})
            })
            .collect()
    }

    /// Replaces the instance at `path` like the plugin's swap: a new id for the path, the old
    /// one removed, children kept (their ids are by path, their chains now go through the new id).
    fn swap(&mut self, path: String, op: &Value) {
        let (from, to) = (op["from"].as_str().unwrap(), op["class"].as_str().unwrap());
        assert_eq!(self.class(&path), from, "swap {path}: Studio has a {}", self.class(&path));
        if from == "Folder" {
            assert!(self.folders.remove(&path), "swap {path}: not a gate folder");
        } else {
            let (src, _) = self.scripts.remove(&path).unwrap();
            assert_eq!(op["expect"].as_str(), Some(src.as_str()), "swap {path}: expect");
            self.classes.remove(&path);
        }
        let old = self.ids.remove(&path).unwrap();
        self.removed.push(old);
        if to == "Folder" {
            self.folders.insert(path.clone());
        } else {
            self.scripts.insert(path.clone(), (op["source"].as_str().unwrap().into(), op["stamp"].as_str().map(String::from)));
            if to != "ModuleScript" {
                self.classes.insert(path.clone(), to.into());
            }
        }
        self.id(&path);
    }

    /// Applies the queued job like the plugin, then reports the place and the results.
    fn apply(&mut self, r: &Running, s: &str) -> usize {
        let out = get(r, &format!("/gate/outbox?session={s}"));
        let Some(job) = out["job"].as_u64() else { return 0 };
        let mut results = vec![];
        for op in out["ops"].as_array().unwrap() {
            let path = op["path"].as_array().unwrap().iter().map(|p| p.as_str().unwrap()).collect::<Vec<_>>().join(".");
            let res = match op["op"].as_str().unwrap() {
                "dir" => {
                    let existed = !self.folders.insert(path);
                    json!({"ok": true, "existed": existed})
                }
                "put" => {
                    let class = op["class"].as_str().unwrap();
                    if class != "ModuleScript" {
                        self.classes.insert(path.clone(), class.into());
                    }
                    self.scripts.insert(path, (op["source"].as_str().unwrap().into(), op["stamp"].as_str().map(String::from)));
                    json!({"ok": true})
                }
                "swap" => {
                    self.swap(path, op);
                    json!({"ok": true})
                }
                "del" => {
                    self.scripts.remove(&path);
                    let id = self.id(&path);
                    self.removed.push(id);
                    json!({"ok": true})
                }
                "rmdir" => {
                    let prefix = format!("{path}.");
                    assert!(!self.scripts.keys().chain(self.folders.iter()).any(|k| k.starts_with(&prefix)), "rmdir {path} isn't empty");
                    self.folders.remove(&path);
                    let id = self.id(&path);
                    self.removed.push(id);
                    json!({"ok": true})
                }
                other => panic!("{other}"),
            };
            results.push(res);
        }
        // the plugin mirrors the result before it reports the job
        self.report(r, s);
        let n = results.len();
        let (code, v) = post(r, "/gate/applied", json!({"session": s, "job": job, "results": results}));
        assert_eq!(code, 200, "{v}");
        n
    }

    /// Pushes `pf` and applies the job.
    fn apply_push(&mut self, r: &Running, s: &str, pf: &str) -> usize {
        let (code, v) = post(r, "/gate/push", json!({"project": pf}));
        assert_eq!(code, 200, "{v}");
        self.apply(r, s)
    }

    fn report(&mut self, r: &Running, s: &str) {
        let scripts: Vec<(String, (String, Option<String>))> = self.scripts.clone().into_iter().collect();
        let scripts: Vec<Value> = scripts
            .into_iter()
            .map(|(p, (src, stamp))| json!({"id": self.id(&p), "chain": self.chain(&p), "source": src, "stamp": stamp}))
            .collect();
        let folders: Vec<String> = self.folders.iter().cloned().collect();
        let folders: Vec<Value> = folders
            .into_iter()
            .map(|p| json!({"id": self.id(&p), "chain": self.chain(&p), "gate": true, "foreign": false, "extras": false}))
            .collect();
        let removed = std::mem::take(&mut self.removed);
        let (code, v) = post(r, "/gate/scripts", json!({"session": s, "scripts": scripts, "folders": folders, "removed": removed}));
        assert_eq!(code, 200, "{v}");
        assert_eq!(v["ok"], true, "{v}");
    }
}

/// Plays the plugin's side of properties (protocol 8) on top of `FolderPlace`: per path, the
/// `GateProps` stamp and the live values (tagged JSON; a missing key is the class default).
#[derive(Default)]
struct PropPlace {
    place: FolderPlace,
    /// Container classes other than Folder.
    classes: std::collections::BTreeMap<String, String>,
    stamps: std::collections::BTreeMap<String, String>,
    live: std::collections::BTreeMap<String, std::collections::BTreeMap<String, Value>>,
    /// Services whose stamp went since the last report (reported once with no props).
    unstamped_services: Vec<String>,
}

impl PropPlace {
    fn edited(&self, path: &str) -> Vec<String> {
        let stamp: std::collections::BTreeMap<String, Value> = serde_json::from_str(&self.stamps[path]).unwrap();
        let live = self.live.get(path).cloned().unwrap_or_default();
        stamp.iter().filter(|(k, v)| live.get(*k) != Some(*v)).map(|(k, _)| k.clone()).collect()
    }

    fn props_msg(&self, path: &str) -> Value {
        match self.stamps.get(path) {
            Some(raw) => json!({"stamp": raw, "edited": self.edited(path)}),
            None => Value::Null,
        }
    }

    /// The props op as the plugin runs it: every expect checked, then every key written.
    fn props(&mut self, path: &str, op: &Value) -> Value {
        let live = self.live.entry(path.to_string()).or_default();
        for s in op["set"].as_array().unwrap() {
            let (key, value, expect) = (s["key"].as_str().unwrap(), &s["value"], &s["expect"]);
            let cur = live.get(key);
            let ok = match expect["t"].as_str() {
                Some("any") => true,
                Some("new") => cur.is_none() || cur == Some(value) || op["adopt"] == true,
                _ => cur == Some(expect),
            };
            if !ok {
                return json!({"ok": false, "reason": format!("{key} changed in Studio since gate looked")});
            }
        }
        for s in op["set"].as_array().unwrap() {
            live.insert(s["key"].as_str().unwrap().to_string(), s["value"].clone());
        }
        for u in op["unset"].as_array().unwrap() {
            live.remove(u["key"].as_str().unwrap());
        }
        // as the plugin: an empty stamp takes GateProps off
        match op["stamp"].as_str().unwrap() {
            "{}" => {
                if !path.contains('.') {
                    self.unstamped_services.push(path.to_string());
                }
                self.stamps.remove(path)
            }
            st => self.stamps.insert(path.to_string(), st.to_string()),
        };
        json!({"ok": true})
    }

    fn apply(&mut self, r: &Running, s: &str) -> usize {
        let out = get(r, &format!("/gate/outbox?session={s}"));
        let Some(job) = out["job"].as_u64() else { return 0 };
        let mut results = vec![];
        for op in out["ops"].as_array().unwrap() {
            let path = op["path"].as_array().unwrap().iter().map(|p| p.as_str().unwrap()).collect::<Vec<_>>().join(".");
            let res = match op["op"].as_str().unwrap() {
                "dir" => {
                    let existed = !self.place.folders.insert(path.clone());
                    if op["class"] != "Folder" {
                        self.classes.insert(path, op["class"].as_str().unwrap().into());
                    }
                    json!({"ok": true, "existed": existed})
                }
                "put" => {
                    let class = op["class"].as_str().unwrap();
                    if class != "ModuleScript" {
                        self.place.classes.insert(path.clone(), class.into());
                    }
                    self.place.scripts.insert(path, (op["source"].as_str().unwrap().into(), op["stamp"].as_str().map(String::from)));
                    json!({"ok": true})
                }
                "props" => self.props(&path, op),
                "rmdir" => {
                    assert_eq!(op["class"].as_str(), Some(self.classes.get(&path).map(String::as_str).unwrap_or("Folder")));
                    assert!(self.stamps.get(&path).is_none_or(|_| self.edited(&path).is_empty()), "rmdir of an edited {path}");
                    self.place.folders.remove(&path);
                    self.classes.remove(&path);
                    self.stamps.remove(&path);
                    self.live.remove(&path);
                    let id = self.place.id(&path);
                    self.place.removed.push(id);
                    json!({"ok": true})
                }
                other => panic!("{other}"),
            };
            results.push(res);
        }
        self.report(r, s);
        let n = results.len();
        let (code, v) = post(r, "/gate/applied", json!({"session": s, "job": job, "results": results}));
        assert_eq!(code, 200, "{v}");
        n
    }

    fn report(&mut self, r: &Running, s: &str) {
        let msgs: std::collections::BTreeMap<String, Value> = self.stamps.keys().map(|k| (k.clone(), self.props_msg(k))).collect();
        let p = &mut self.place;
        let scripts: Vec<(String, (String, Option<String>))> = p.scripts.clone().into_iter().collect();
        let mut out_scripts = vec![];
        for (path, (src, stamp)) in scripts {
            let mut m = json!({"id": p.id(&path), "chain": p.chain(&path), "source": src, "stamp": stamp});
            if let Some(pm) = msgs.get(&path) {
                m["props"] = pm.clone();
            }
            out_scripts.push(m);
        }
        let folders: Vec<String> = p.folders.iter().cloned().collect();
        let mut out_folders = vec![];
        for path in folders {
            let mut chain = p.chain(&path);
            if let Some(c) = self.classes.get(&path) {
                chain.last_mut().unwrap()["class"] = json!(c);
            }
            let mut m = json!({"id": p.id(&path), "chain": chain, "gate": true, "foreign": false, "extras": false});
            if let Some(pm) = msgs.get(&path) {
                m["props"] = pm.clone();
            }
            out_folders.push(m);
        }
        // a service (a one-name path) goes in `services`, never in folders
        let mut services: Vec<Value> = msgs.iter().filter(|(k, _)| !k.contains('.')).map(|(k, m)| json!({"name": k, "class": k, "props": m})).collect();
        services.extend(std::mem::take(&mut self.unstamped_services).into_iter().map(|k| json!({"name": k, "class": k})));
        let removed = std::mem::take(&mut p.removed);
        let (code, v) = post(r, "/gate/scripts", json!({"session": s, "scripts": out_scripts, "folders": out_folders, "removed": removed, "services": services}));
        assert_eq!(code, 200, "{v}");
    }
}

#[test]
fn properties_meta_and_data_files_deliver_and_keep_studio_edits() {
    let repo = temp_dir();
    let pf = write_project(
        &repo,
        &[3],
        &[
            ("Note.txt", "hello"),
            ("Boot.server.luau", "print(1)\n"),
            ("Boot.meta.json", r#"{"properties":{"Disabled":true}}"#),
            ("Data.json", r#"{"speed": 3}"#),
            ("Lamp.model.json", r#"{"className":"Part","properties":{"Anchored":true},"attributes":{"Lit":true}}"#),
            ("Old.toml", "not delivered"),
        ],
    );
    let r = start_with(None, 100, Some(repo.join("default.project.json")));
    let s = connected(&r);
    let mut place = PropPlace::default();
    let plan = dry_plan(&r, &pf);
    let kinds: Vec<String> = plan.as_array().unwrap().iter().map(|o| format!("{} {}", o["op"].as_str().unwrap(), o["path"].as_str().unwrap())).collect();
    assert_eq!(
        kinds,
        vec![
            "dir ReplicatedStorage.TS",
            "create ReplicatedStorage.TS.Boot",
            "create ReplicatedStorage.TS.Data",
            "dir ReplicatedStorage.TS.Lamp",
            "dir ReplicatedStorage.TS.Note",
            "props ReplicatedStorage.TS.Boot",
            "props ReplicatedStorage.TS.Lamp",
            "props ReplicatedStorage.TS.Note",
        ]
    );
    let lamp = plan.as_array().unwrap().iter().find(|o| o["path"] == "ReplicatedStorage.TS.Lamp" && o["op"] == "props").unwrap();
    assert_eq!(lamp["keys"], json!(["@Lit", "Anchored"]));
    let (code, v) = post(&r, "/gate/push", json!({"project": pf}));
    assert_eq!(code, 200, "{v}");
    assert_eq!(v["skipped"], json!(["out/Old.toml"]), "{v}");
    assert_eq!(place.apply(&r, &s), 8);
    assert_eq!(place.live["ReplicatedStorage.TS.Note"]["Value"], json!({"t": "str", "v": "hello"}));
    assert_eq!(place.place.classes["ReplicatedStorage.TS.Boot"], "Script");
    assert!(place.place.scripts["ReplicatedStorage.TS.Data"].0.contains("speed = 3"));
    // everything stamped: nothing to do
    assert_eq!(dry_plan(&r, &pf), json!([]));

    // a person edits the note in Studio: the project didn't change, so their value stays
    place.live.get_mut("ReplicatedStorage.TS.Note").unwrap().insert("Value".into(), json!({"t": "str", "v": "theirs"}));
    place.report(&r, &s);
    wait_for(|| dry_plan(&r, &pf) == json!([]));
    // the project changes it too: refused before anything is written, the rest still delivers
    std::fs::write(repo.join("out/Note.txt"), "ours").unwrap();
    std::fs::write(repo.join("out/Lamp.model.json"), r#"{"className":"Part","properties":{"Anchored":false},"attributes":{"Lit":true}}"#).unwrap();
    let (_, v) = post(&r, "/gate/push", json!({"project": pf}));
    assert_eq!(v["refused"][0]["path"], "ReplicatedStorage.TS.Note", "{v}");
    assert!(v["refused"][0]["reason"].as_str().unwrap().contains("Value edited in Studio and changed in the project"), "{v}");
    assert_eq!(place.apply(&r, &s), 1);
    assert_eq!(place.live["ReplicatedStorage.TS.Lamp"]["Anchored"], json!({"t": "bool", "v": false}));
    assert_eq!(place.live["ReplicatedStorage.TS.Note"]["Value"]["v"], "theirs");
    // --force takes the project's
    let (_, v) = post(&r, "/gate/push", json!({"project": pf, "force": true}));
    assert_eq!(v["refused"], json!([]), "{v}");
    assert_eq!(place.apply(&r, &s), 1);
    assert_eq!(place.live["ReplicatedStorage.TS.Note"]["Value"]["v"], "ours");
    assert_eq!(dry_plan(&r, &pf), json!([]));

    // the note leaves the project: gate made the StringValue and nobody edited it, so it goes
    std::fs::remove_file(repo.join("out/Note.txt")).unwrap();
    assert_eq!(dry_plan(&r, &pf), json!([{"op": "rmdir", "path": "ReplicatedStorage.TS.Note"}]));
    // but not once a person edited it
    place.live.get_mut("ReplicatedStorage.TS.Note").unwrap().insert("Value".into(), json!({"t": "str", "v": "mine"}));
    place.report(&r, &s);
    wait_for(|| dry_plan(&r, &pf) == json!([]));
    let (_, v) = post(&r, "/gate/push", json!({"project": pf, "dryRun": true}));
    assert!(v["kept"][0]["reason"].as_str().unwrap().contains("Value edited in Studio; left in place"), "{v}");
    assert_eq!(v["refused"], json!([]), "a removal left in place is kept, not refused: {v}");
    let _ = std::fs::remove_dir_all(&repo);
}


fn dry_plan(r: &Running, pf: &str) -> Value {
    let (code, v) = post(r, "/gate/push", json!({"project": pf, "dryRun": true}));
    assert_eq!(code, 200, "{v}");
    v["plan"].clone()
}

#[test]
fn folders_without_scripts_stay_quiet_and_removed_packages_take_their_folders() {
    let repo = temp_dir();
    std::fs::create_dir_all(repo.join("out/pkg/src")).unwrap();
    std::fs::create_dir_all(repo.join("out/types/generated")).unwrap();
    let pf = write_project(&repo, &[3], &[("pkg/src/A.luau", "return 'a'\n")]);
    let r = start_with(None, 100, Some(repo.join("default.project.json")));
    let s = connected(&r);
    let mut place = FolderPlace::default();
    let (code, v) = post(&r, "/gate/push", json!({"project": pf}));
    assert_eq!(code, 200, "{v}");
    assert_eq!(v["ops"], 6, "{v}"); // dir TS, pkg, types, pkg.src, types.generated; create A
    assert_eq!(place.apply(&r, &s), 6);
    let committed = || {
        wait_for(|| get(&r, "/gate/status")["places"][0]["pending"] == 0);
        get(&r, "/gate/status")["places"][0]["commits"].as_u64().unwrap()
    };
    let commits = committed();

    // Studio reported every folder, scripts or not: nothing left to do
    assert_eq!(dry_plan(&r, &pf), json!([]));
    let st = get(&r, "/gate/status");
    assert_eq!(st["places"][0]["folders"], 5, "{st}");

    // the package goes from the project: its script, then its folders, deepest first
    std::fs::remove_dir_all(repo.join("out/pkg")).unwrap();
    let want = json!([
        {"op": "delete", "path": "ReplicatedStorage.TS.pkg.src.A"},
        {"op": "rmdir", "path": "ReplicatedStorage.TS.pkg.src"},
        {"op": "rmdir", "path": "ReplicatedStorage.TS.pkg"},
    ]);
    assert_eq!(dry_plan(&r, &pf), want);
    let (_, v) = post(&r, "/gate/push", json!({"project": pf}));
    let id = v["job"].as_u64().unwrap();
    assert_eq!(place.apply(&r, &s), 3);
    let rep = get(&r, &format!("/gate/push?id={id}"));
    assert_eq!(rep["applied"], 3, "{rep}");
    assert_eq!(dry_plan(&r, &pf), json!([]));
    assert_eq!(get(&r, "/gate/status")["places"][0]["folders"], 3);

    // folder-only changes never make a mirror commit; the script's removal does
    let after = committed();
    assert_eq!(after, commits + 1);
    assert!(!r.dir.join("src/ReplicatedStorage/TS/pkg").exists());
    let folder_id = place.id("ReplicatedStorage.TS.types.generated");
    place.removed.push(folder_id);
    place.folders.remove("ReplicatedStorage.TS.types.generated");
    place.report(&r, &s);
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(committed(), after);
    assert_eq!(get(&r, "/gate/status")["places"][0]["folders"], 2);
    // and a folder Studio lost is planned again
    assert_eq!(dry_plan(&r, &pf), json!([{"op": "dir", "path": "ReplicatedStorage.TS.types.generated"}]));
    let _ = std::fs::remove_dir_all(&repo);
}

#[test]
fn index_files_swap_folders_and_scripts_and_children_move_with_them() {
    let repo = temp_dir();
    std::fs::create_dir_all(repo.join("out/lib")).unwrap();
    let pf = write_project(&repo, &[3], &[("lib/A.luau", "return 'a'\n"), ("B.server.luau", "print('b')\n")]);
    let r = start_with(None, 100, Some(repo.join("default.project.json")));
    let s = connected(&r);
    let mut place = FolderPlace::default();
    let (code, v) = post(&r, "/gate/push", json!({"project": pf}));
    assert_eq!(code, 200, "{v}");
    assert_eq!(place.apply(&r, &s), 4); // dir TS, dir lib, create A, create B
    assert_eq!(dry_plan(&r, &pf), json!([]));
    let a_id = place.id("ReplicatedStorage.TS.lib.A");
    let mirrored = |file: &str| {
        let f = r.dir.join(file);
        wait_for(|| f.exists());
    };

    // lib/init.luau appears: the gate folder lib becomes a ModuleScript, A moves into it
    std::fs::write(repo.join("out/lib/init.luau"), "return 'lib'\n").unwrap();
    // index.ts at the mount root too: TS itself becomes a ModuleScript
    std::fs::write(repo.join("out/init.luau"), "return 'ts'\n").unwrap();
    let want = json!([
        {"op": "swap", "path": "ReplicatedStorage.TS", "from": "Folder", "to": "ModuleScript"},
        {"op": "swap", "path": "ReplicatedStorage.TS.lib", "from": "Folder", "to": "ModuleScript"},
    ]);
    assert_eq!(dry_plan(&r, &pf), want);
    // the CLI's text names the swap
    let (code, out, err) = gate_cli(&["push", "--project", &pf, "--dry-run", "--port", &port_of(&r)]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(out.contains("swap Folder -> ModuleScript ReplicatedStorage.TS.lib"), "{out}");
    let (_, v) = post(&r, "/gate/push", json!({"project": pf}));
    let job = v["job"].as_u64().unwrap();
    assert_eq!(place.apply(&r, &s), 2);
    let rep = get(&r, &format!("/gate/push?id={job}"));
    assert_eq!(rep["applied"], 2, "{rep}");
    assert_eq!(place.id("ReplicatedStorage.TS.lib.A"), a_id, "A kept its identity");
    // a push right after plans nothing, and the mirror shows the new shape
    assert_eq!(dry_plan(&r, &pf), json!([]));
    mirrored("src/ReplicatedStorage/TS/lib/init.luau");
    mirrored("src/ReplicatedStorage/TS/init.luau");
    assert!(r.dir.join("src/ReplicatedStorage/TS/lib/A.luau").exists());
    let st = get(&r, "/gate/status");
    assert_eq!(st["places"][0]["folders"], 0, "{st}");
    assert_eq!(st["places"][0]["scripts"], 4, "{st}");

    // the index file goes again: back to a gate folder, A still inside
    std::fs::remove_file(repo.join("out/lib/init.luau")).unwrap();
    assert_eq!(dry_plan(&r, &pf), json!([{"op": "swap", "path": "ReplicatedStorage.TS.lib", "from": "ModuleScript", "to": "Folder"}]));
    assert_eq!(place.apply_push(&r, &s, &pf), 1);
    assert_eq!(place.id("ReplicatedStorage.TS.lib.A"), a_id);
    assert_eq!(dry_plan(&r, &pf), json!([]));
    assert_eq!(get(&r, "/gate/status")["places"][0]["folders"], 1);
    // the mirror drops lib's init file, and A stays where it was
    let lib_init = r.dir.join("src/ReplicatedStorage/TS/lib/init.luau");
    wait_for(|| !lib_init.exists());
    assert!(r.dir.join("src/ReplicatedStorage/TS/lib/A.luau").exists());

    // B.server.luau renamed to B.client.luau: Script -> LocalScript in place
    std::fs::rename(repo.join("out/B.server.luau"), repo.join("out/B.client.luau")).unwrap();
    assert_eq!(dry_plan(&r, &pf), json!([{"op": "swap", "path": "ReplicatedStorage.TS.B", "from": "Script", "to": "LocalScript"}]));
    assert_eq!(place.apply_push(&r, &s, &pf), 1);
    assert_eq!(dry_plan(&r, &pf), json!([]));
    mirrored("src/ReplicatedStorage/TS/B.local.luau");
    let b_server = r.dir.join("src/ReplicatedStorage/TS/B.server.luau");
    wait_for(|| !b_server.exists());

    // edited in Studio, then the class changes: refused (exit 2), Studio keeps its text
    place.scripts.get_mut("ReplicatedStorage.TS.B").unwrap().0 = "print('edited')\n".into();
    place.report(&r, &s);
    std::fs::rename(repo.join("out/B.client.luau"), repo.join("out/B.luau")).unwrap();
    let (code, v) = post(&r, "/gate/push", json!({"project": pf, "dryRun": true}));
    assert_eq!(code, 200, "{v}");
    assert_eq!(v["plan"], json!([]));
    assert!(v["refused"][0]["reason"].as_str().unwrap().contains("edited in Studio"), "{v}");
    let _ = std::fs::remove_dir_all(&repo);
}

#[test]
fn old_plugin_protocol_is_refused_with_what_to_do() {
    let r = start(None, 100);
    let (code, v) = post(&r, "/gate/begin", json!({"protocol": 2, "placeId": 5}));
    assert_eq!(code, 400);
    assert!(v["error"].as_str().unwrap().contains("gate plugin install"), "{v}");
    // a plugin newer than the serve: the serve is what needs restarting
    let (code, v) = post(&r, "/gate/begin", json!({"protocol": 99, "placeId": 5}));
    assert_eq!(code, 400);
    assert!(v["error"].as_str().unwrap().contains("start `gate serve` again"), "{v}");
}

/// Protocol 7's event log on a serve without copies: sessions, refusals (once, not per retry)
/// and mirror commits, with `since` paging.
#[test]
fn events_log_sessions_refusals_and_commits() {
    let r = start(Some(100), 50);
    let empty = get(&r, "/gate/events");
    assert_eq!((&empty["events"], &empty["next"]), (&json!([]), &json!(1)));
    let serve_id = empty["serve"].as_u64().expect("serve id");
    for _ in 0..3 {
        let (code, _) = post(&r, "/gate/begin", json!({"protocol": gate::PROTOCOL, "placeId": 200, "placeName": "Other"}));
        assert_eq!(code, 409);
    }
    let s = begin(&r, 100);
    let (c, v) = post(&r, "/gate/scripts", json!({"session": s, "scripts": [module(10, 2, "Config", "return 1")], "initialDone": true}));
    assert_eq!(c, 200, "{v}");
    let ev = get(&r, "/gate/events?since=0");
    let texts: Vec<String> = ev["events"].as_array().unwrap().iter().map(|e| format!("{} {}", e["level"].as_str().unwrap(), e["text"].as_str().unwrap())).collect();
    assert_eq!(texts.iter().filter(|t| t.starts_with("warn refused Other (200): this gate serves places [100]")).count(), 1, "{texts:#?}");
    assert!(texts.iter().any(|t| t == "info Test Place (100) connected (user 7)"), "{texts:#?}");
    assert!(texts.iter().any(|t| t.starts_with("info mirror ") && t.contains("Snapshot of Test Place (100)")), "{texts:#?}");
    assert!(ev["events"][0]["at"].as_f64().unwrap() > 1.7e9);
    let next = ev["next"].as_u64().unwrap();
    assert_eq!(next as usize, texts.len() + 1);
    assert_eq!(get(&r, &format!("/gate/events?since={next}"))["events"], json!([]));
    // a since from an earlier serve (beyond next) starts over
    assert_eq!(get(&r, "/gate/events?since=99999")["events"].as_array().unwrap().len(), texts.len());
    // the serve id stays for this serve; another serve has its own, so a panel holding an
    // earlier serve's `since` knows to start over
    assert_eq!(get(&r, "/gate/events?since=3")["serve"].as_u64(), Some(serve_id));
    std::thread::sleep(Duration::from_millis(5));
    let other = start(Some(100), 50);
    let other_id = get(&other, "/gate/events")["serve"].as_u64().expect("serve id");
    assert_ne!(other_id, serve_id);
}

/// A project for place 3 whose Lighting node owns `props`, beside `ReplicatedStorage.TS` <- `out`.
fn lighting_project(dir: &std::path::Path, props: Value) -> String {
    std::fs::create_dir_all(dir.join("out")).unwrap();
    std::fs::write(dir.join("out/A.luau"), "return 'a'\n").unwrap();
    let pf = dir.join("default.project.json");
    let json = json!({"name": "t", "servePlaceIds": [3], "tree": {"$className": "DataModel",
        "Lighting": {"$className": "Lighting", "$properties": props},
        "ReplicatedStorage": {"$className": "ReplicatedStorage", "TS": {"$path": "out"}}}});
    std::fs::write(&pf, json.to_string()).unwrap();
    pf.to_string_lossy().to_string()
}

/// `connected`, with the plugin's `features`.
fn connected_with(r: &Running, features: &[&str]) -> String {
    let (code, v) = post(r, "/gate/begin", json!({"protocol": gate::PROTOCOL, "placeId": 3, "placeName": "Test Place", "userId": 7, "client": "studio-a", "features": features}));
    assert_eq!(code, 200, "{v}");
    let s = v["session"].as_str().unwrap().to_string();
    post(r, "/gate/scripts", json!({"session": s, "scripts": [], "initialDone": true}));
    s
}

/// Lighting's tagged value for `key = v`, as the project types it.
fn lit(key: &str, v: Value) -> Value {
    gate::props::property("Lighting", key, &v).unwrap().1
}

/// A place whose Lighting holds the template's ClockTime 14.5 and Brightness 3.
fn template_lighting() -> PropPlace {
    let mut place = PropPlace::default();
    place.live.insert("Lighting".into(), [("ClockTime".to_string(), lit("ClockTime", json!(14.5))), ("Brightness".to_string(), lit("Brightness", json!(3)))].into());
    place
}

#[test]
fn services_live_brightness_untouched() {
    let repo = temp_dir();
    let pf = lighting_project(&repo, json!({"ClockTime": 12}));
    let r = start_with(None, 100, Some(repo.join("default.project.json")));
    let s = connected_with(&r, &["serviceProps"]);
    let mut place = template_lighting();
    let plan = dry_plan(&r, &pf);
    assert!(plan.as_array().unwrap().iter().all(|o| o["op"] != "props"), "{plan}");
    // a real place: gate never set ClockTime there, so it's left alone, naming it; the code goes
    let (code, v) = post(&r, "/gate/push", json!({"project": pf}));
    assert_eq!(code, 200, "{v}");
    assert_eq!(v["refused"], json!([]), "{v}");
    let said = v["skipped"][0].as_str().unwrap_or_default();
    assert!(said.starts_with("Lighting ($properties ClockTime: ") && said.contains("gate push --adopt"), "{v}");
    assert_eq!(place.apply(&r, &s), 2); // dir TS, create A
    assert_eq!(place.live["Lighting"]["ClockTime"], lit("ClockTime", json!(14.5)));
    // --adopt (the person's yes) takes it over
    let (code, v) = post(&r, "/gate/push", json!({"project": pf, "adopt": true}));
    assert_eq!((code, &v["refused"]), (200, &json!([])), "{v}");
    assert_eq!(place.apply(&r, &s), 1); // props Lighting
    assert_eq!(place.live["Lighting"]["ClockTime"], lit("ClockTime", json!(12)));
    assert_eq!(place.live["Lighting"]["Brightness"], lit("Brightness", json!(3)), "a key the project doesn't name is untouched");
    assert!(place.stamps["Lighting"].contains("ClockTime") && !place.stamps["Lighting"].contains("Brightness"));
    // stamped: nothing to do; a person's Brightness change is none of gate's business
    wait_for(|| dry_plan(&r, &pf) == json!([]));
    place.live.get_mut("Lighting").unwrap().insert("Brightness".into(), lit("Brightness", json!(1)));
    place.report(&r, &s);
    assert_eq!(dry_plan(&r, &pf), json!([]));
    let st = get(&r, "/gate/status");
    assert_eq!(st["places"][0]["folders"], 1, "Lighting isn't a folder (only TS is): {st}");
    // the project drops Lighting's values but still names it: gate takes its stamp off (the
    // property keeps its value), then has nothing more to do there
    let mut json: Value = serde_json::from_str(&std::fs::read_to_string(&pf).unwrap()).unwrap();
    json["tree"]["Lighting"] = json!({"$className": "Lighting"});
    std::fs::write(&pf, json.to_string()).unwrap();
    let plan = dry_plan(&r, &pf);
    assert_eq!(plan.as_array().unwrap().iter().filter(|o| o["op"] == "props" && o["path"] == "Lighting").count(), 1, "{plan}");
    post(&r, "/gate/push", json!({"project": pf}));
    assert_eq!(place.apply(&r, &s), 1);
    assert!(!place.stamps.contains_key("Lighting"));
    assert_eq!(place.live["Lighting"]["ClockTime"], lit("ClockTime", json!(12)));
    place.report(&r, &s);
    wait_for(|| dry_plan(&r, &pf) == json!([]));
    let _ = std::fs::remove_dir_all(&repo);
}

#[test]
fn services_live_clocktime_change_refuses() {
    let repo = temp_dir();
    let pf = lighting_project(&repo, json!({"ClockTime": 12}));
    let r = start_with(None, 100, Some(repo.join("default.project.json")));
    let s = connected_with(&r, &["serviceProps"]);
    let mut place = template_lighting();
    post(&r, "/gate/push", json!({"project": pf, "adopt": true}));
    assert_eq!(place.apply(&r, &s), 3);
    wait_for(|| dry_plan(&r, &pf) == json!([]));

    // a person tunes ClockTime in Studio; the project didn't change it: their value stays
    place.live.get_mut("Lighting").unwrap().insert("ClockTime".into(), lit("ClockTime", json!(9)));
    place.report(&r, &s);
    wait_for(|| dry_plan(&r, &pf) == json!([]));
    // the project changes it too: Lighting refused, nothing written; the code still goes
    lighting_project(&repo, json!({"ClockTime": 18}));
    std::fs::write(repo.join("out/A.luau"), "return 'a2'\n").unwrap();
    let (_, v) = post(&r, "/gate/push", json!({"project": pf}));
    assert_eq!(v["refused"][0]["path"], "Lighting", "{v}");
    assert!(v["refused"][0]["reason"].as_str().unwrap().contains("ClockTime edited in Studio and changed in the project (gate push --force sets the project's)"), "{v}");
    assert_eq!(place.apply(&r, &s), 1);
    assert_eq!(place.live["Lighting"]["ClockTime"], lit("ClockTime", json!(9)));
    assert_eq!(place.place.scripts["ReplicatedStorage.TS.A"].0, "return 'a2'\n");
    // --force sets the project's
    let (_, v) = post(&r, "/gate/push", json!({"project": pf, "force": true}));
    assert_eq!(v["refused"], json!([]), "{v}");
    assert_eq!(place.apply(&r, &s), 1);
    assert_eq!(place.live["Lighting"]["ClockTime"], lit("ClockTime", json!(18)));
    wait_for(|| dry_plan(&r, &pf) == json!([]));
    let _ = std::fs::remove_dir_all(&repo);
}

#[test]
fn services_wait_for_a_plugin_with_service_props() {
    let repo = temp_dir();
    let pf = lighting_project(&repo, json!({"ClockTime": 12}));
    let r = start_with(None, 100, Some(repo.join("default.project.json")));
    // an older plugin: no `serviceProps` in begin
    let s = connected_with(&r, &["test", "world", "worldLand", "regen"]);
    let mut place = template_lighting();
    let (code, v) = post(&r, "/gate/push", json!({"project": pf}));
    assert_eq!(code, 200, "{v}");
    let skipped = v["skipped"].as_array().unwrap();
    assert_eq!(skipped.len(), 1, "{v}");
    assert!(skipped[0].as_str().unwrap().starts_with("Lighting ($properties: the Gate plugin in this Studio is older than this gate; run gate plugin install"), "{v}");
    assert_eq!(v["refused"], json!([]), "{v}");
    assert_eq!(place.apply(&r, &s), 2, "the code goes, Lighting isn't touched"); // dir TS, create A
    assert_eq!(place.live["Lighting"]["ClockTime"], lit("ClockTime", json!(14.5)));
    let _ = std::fs::remove_dir_all(&repo);
}

// ---------------------------------------------------------------------------------------------
// the world mirror (W9, src/world/mirror.rs): landed units' live edits on studio/<placeId>

/// A unit as Studio would serialize it: a Model `Shelf` holding one Part named `part`.
fn unit_bytes(name: &str, part: &str) -> Vec<u8> {
    use rbx_dom_weak::{InstanceBuilder, WeakDom};
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let root = dom.insert(dom.root_ref(), InstanceBuilder::new("Model").with_name(name));
    dom.insert(root, InstanceBuilder::new("Part").with_name(part));
    let mut out = vec![];
    rbx_binary::to_writer(&mut out, &dom, &[root]).unwrap();
    out
}

/// What a land's stamp holds for `bytes` (`Tree::fingerprint`).
fn stamp_fp(bytes: &[u8]) -> String {
    gate::world::tree::Tree::read(bytes).unwrap().fingerprint()
}

/// A `GateLanded_<repo>` record's text stamping `units` as `(id, path, fp)`.
fn landed_record(sha: &str, units: &[(&str, &str, &str)]) -> String {
    let mut u = serde_json::Map::new();
    for (id, path, fp) in units {
        u.insert(id.to_string(), json!({"path": path, "blob": "0000000000000000000000000000000000000000", "fp": fp, "sha": sha}));
    }
    json!({"sha": sha, "world": {"units": u}}).to_string()
}

/// A project bound to `place`, with the world mirror switched on or not.
fn world_project(place: u64, on: bool) -> (PathBuf, Served) {
    let dir = temp_dir();
    let pf = PathBuf::from(write_project(&dir, &[place], &[("A.luau", "return 1\n")]));
    let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&pf).unwrap()).unwrap();
    if on {
        v["gate"] = json!({"world": "world", "worldMirror": true});
    }
    std::fs::write(&pf, v.to_string()).unwrap();
    (dir, Served { project: pf, places: vec![place] })
}

const MIRROR_FEATURES: &[&str] = &["world", "worldLand", "liveRead", "pullShared", "worldMirror"];

/// Begins place `place` with `features` and the record attributes `attrs`, finishes the first
/// upload; returns the session and that post's answer.
fn begin_world(r: &Running, place: u64, features: &[&str], attrs: &Value) -> (String, Value) {
    let (code, v) = post(r, "/gate/begin", json!({"protocol": gate::PROTOCOL, "placeId": place, "placeName": "Shared", "userId": 7, "client": "studio-a", "features": features, "gateAttrs": attrs}));
    assert_eq!(code, 200, "{v}");
    let s = v["session"].as_str().unwrap().to_string();
    let (code, v) = post(r, "/gate/scripts", json!({"session": s, "scripts": [module(10, 2, "Config", "return 1")], "initialDone": true, "gateAttrs": attrs}));
    assert_eq!(code, 200, "{v}");
    (s, v)
}

/// The fake plugin's next job (waits for one).
fn next_job(r: &Running, s: &str) -> Value {
    let mut out = Value::Null;
    wait_for(|| {
        out = get(r, &format!("/gate/outbox?session={s}"));
        out["job"].is_u64()
    });
    out
}

/// As the shared plugin answers a mirror read: each unit's bytes uploaded (two parts) and
/// `{unit, found, fp, path, refs, joints, blob}`; units not in `answers` aren't there.
fn answer_read(r: &Running, s: &str, out: &Value, answers: &[(&str, &[u8], &str)]) {
    answer_read_with(r, s, out, answers, &Value::Null);
}

/// [`answer_read`] with more fields per unit (`extra`: `{<unit>: {...}}`).
fn answer_read_with(r: &Running, s: &str, out: &Value, answers: &[(&str, &[u8], &str)], extra: &Value) {
    let job = out["job"].as_u64().unwrap();
    let w = &out["world"];
    assert_eq!((w["kind"].as_str(), w["shared"].as_bool(), w["live"]["mirror"].as_bool()), (Some("read"), Some(true), Some(true)), "{out}");
    assert_eq!(w["live"]["budget"]["instances"], gate::world::live::BUDGET.instances, "a mirror read always carries the freeze budget: {out}");
    let mut results = vec![];
    for u in w["units"].as_array().unwrap() {
        let id = u["id"].as_str().unwrap();
        match answers.iter().find(|(a, _, _)| *a == id) {
            Some((_, bytes, fp)) => {
                let mid = bytes.len() / 2;
                for (k, part) in [&bytes[..mid], &bytes[mid..]].iter().enumerate() {
                    let url = format!("{}/gate/world/blob?session={s}&job={job}&unit={id}&part={k}&parts=2", r.base);
                    ureq::post(&url).send_bytes(part).unwrap();
                }
                results.push(json!({"unit": id, "found": true, "blob": true, "fp": fp, "path": u["path"], "refs": [], "joints": []}));
                if let Some(x) = extra[id].as_object() {
                    results.last_mut().unwrap().as_object_mut().unwrap().extend(x.clone());
                }
            }
            None => results.push(json!({"unit": id, "found": false, "why": "nothing there"})),
        }
    }
    let (code, v) = post(r, "/gate/applied", json!({"session": s, "job": job, "results": results}));
    assert_eq!(code, 200, "{v}");
}

/// The bytes of `path` at `rev` in the mirror, exactly (no trimming, no decoding).
fn blob_at(r: &Running, rev: &str, path: &str) -> Vec<u8> {
    let out = std::process::Command::new("git").arg("-C").arg(&r.dir).args(["cat-file", "blob", &format!("{rev}:{path}")]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    out.stdout
}

fn count(r: &Running) -> String {
    git(r, &["rev-list", "--count", "studio/9"])
}

#[test]
fn world_mirror_commits_a_dirty_units_exact_bytes_and_tags_a_lands_own() {
    let (dir, served) = world_project(9, true);
    let r = start_served(None, 100, vec![served]);
    let landed = unit_bytes("Shelf", "Sign");
    let attrs = json!({"GateLanded_repoa": landed_record("sha1", &[("shelf", "Workspace.Shelf", &stamp_fp(&landed))])});
    let (s, answer) = begin_world(&r, 9, MIRROR_FEATURES, &attrs);
    assert_eq!(answer["worldMirror"]["units"], json!([{"id": "shelf", "path": "Workspace.Shelf"}]), "the plugin is told what to watch: {answer}");
    assert_eq!(count(&r), "1");
    // the branch has no file for the landed unit yet: read once after a quiet spell; its bytes
    // are what the land stamped, so the commit is the land's, not a person's
    let out = next_job(&r, &s);
    assert_eq!(out["world"]["units"], json!([{"id": "shelf", "path": "Workspace.Shelf"}]), "{out}");
    answer_read(&r, &s, &out, &[("shelf", &landed, "fpland")]);
    wait_for(|| count(&r) == "2");
    assert_eq!(blob_at(&r, "studio/9", "world/units/shelf.rbxm"), landed, "not Studio's bytes");
    let msg = git(&r, &["log", "-1", "--format=%B", "studio/9"]);
    assert!(msg.contains("as gate land wrote them") && msg.contains("Gate-Land: repoa sha1") && !msg.contains("Gate-Live-Changed"), "{msg}");
    // a person edits it: the plugin reports it dirty, serve reads it after the quiet time
    let (c, _) = post(&r, "/gate/scripts", json!({"session": s, "worldDirty": ["shelf"], "gateAttrs": attrs}));
    assert_eq!(c, 200);
    let edited = unit_bytes("Shelf", "Lamp");
    let out = next_job(&r, &s);
    answer_read(&r, &s, &out, &[("shelf", &edited, "fpperson")]);
    wait_for(|| count(&r) == "3");
    assert_eq!(blob_at(&r, "studio/9", "world/units/shelf.rbxm"), edited);
    let msg = git(&r, &["log", "-1", "--format=%B", "studio/9"]);
    assert!(msg.starts_with("World: 1 unit changed live in Shared (9)") && msg.contains("M world/units/shelf.rbxm") && msg.contains("Gate-Live-Changed: shelf"), "{msg}");
    let ev = get(&r, "/gate/events?since=0").to_string();
    assert!(ev.contains("live-changed Shared (9): shelf"), "{ev}");
    // git reads the unit in words (the textconv driver and the attributes line are set)
    assert!(std::fs::read_to_string(r.dir.join(".gitattributes")).unwrap().contains("world/**/*.rbxm -text diff=gate-world -merge"));
    let st = get(&r, "/gate/status");
    let unit = &st["places"][0]["worldMirror"]["units"]["shelf"];
    assert_eq!((unit["state"].as_str(), unit["commits"].as_u64(), unit["fp"].as_str()), (Some("mirrored"), Some(2), Some(stamp_fp(&edited).as_str())), "{st}");
    // a land lease held: no read at all, however long the unit has been quiet
    let lease = json!({"GateLanded_repoa": attrs["GateLanded_repoa"], "GateLandLease_repoa": json!({"holder": "PC-B", "landId": "l1", "until": 9.0e9}).to_string()});
    post(&r, "/gate/scripts", json!({"session": s, "worldDirty": ["shelf"], "gateAttrs": lease}));
    std::thread::sleep(Duration::from_millis(1200));
    assert_eq!(get(&r, &format!("/gate/outbox?session={s}"))["job"], Value::Null, "a mirror read was queued under a land lease");
    // the lease given back: the read comes; a scripts commit after it leaves world/ as it is
    post(&r, "/gate/scripts", json!({"session": s, "gateAttrs": attrs}));
    let out = next_job(&r, &s);
    answer_read(&r, &s, &out, &[("shelf", &edited, "fpperson")]);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(count(&r), "3", "the same bytes again made a commit");
    post(&r, "/gate/scripts", json!({"session": s, "scripts": [module(10, 2, "Config", "return 2")], "gateAttrs": attrs}));
    wait_for(|| count(&r) == "4");
    assert_eq!(blob_at(&r, "studio/9", "world/units/shelf.rbxm"), edited, "a scripts commit lost the world file");
    let _ = std::fs::remove_dir_all(dir);
}

/// A unit holding content made in the shared Studio and never uploaded reads as if that were
/// empty: the mirror holds it (the branch keeps its file), says so once, and reads it again when
/// the unit changes.
#[test]
fn world_mirror_holds_a_unit_whose_content_isnt_uploaded() {
    let (dir, served) = world_project(9, true);
    let r = start_served(None, 100, vec![served]);
    let landed = unit_bytes("Shelf", "Sign");
    let attrs = json!({"GateLanded_repoa": landed_record("sha1", &[("shelf", "Workspace.Shelf", &stamp_fp(&landed)), ("dock", "Workspace.Dock", "old")])});
    let (s, _) = begin_world(&r, 9, MIRROR_FEATURES, &attrs);
    let out = next_job(&r, &s);
    answer_read(&r, &s, &out, &[("shelf", &landed, "f"), ("dock", &landed, "f")]);
    wait_for(|| count(&r) == "3");
    // a person builds a mesh in the shelf, and changes the dock: only the dock is committed
    post(&r, "/gate/scripts", json!({"session": s, "worldDirty": ["dock", "shelf"], "gateAttrs": attrs}));
    let (made, dock) = (unit_bytes("Shelf", "Bowl"), unit_bytes("Dock", "Crane"));
    let out = next_job(&r, &s);
    let list = json!([{"path": "Shelf.Bowl", "class": "MeshPart", "property": "MeshContent", "kind": "Object"}]);
    answer_read_with(&r, &s, &out, &[("shelf", &made, "f"), ("dock", &dock, "f")], &json!({"shelf": {"unuploaded": list}}));
    wait_for(|| count(&r) == "4");
    assert_eq!(blob_at(&r, "studio/9", "world/units/dock.rbxm"), dock);
    assert_eq!(blob_at(&r, "studio/9", "world/units/shelf.rbxm"), landed, "a unit with lost content was committed");
    let st = get(&r, "/gate/status");
    let unit = &st["places"][0]["worldMirror"]["units"]["shelf"];
    assert!(unit["state"] == "held" && unit["why"].as_str().unwrap().contains("Object MeshContent at Shelf.Bowl"), "{st}");
    assert!(get(&r, "/gate/events?since=0").to_string().contains("world mirror: unit shelf holds meshes or images"), "not in the event log");
    // uploaded and swapped in (a change): read again and committed
    post(&r, "/gate/scripts", json!({"session": s, "worldDirty": ["shelf"], "gateAttrs": attrs}));
    let out = next_job(&r, &s);
    answer_read(&r, &s, &out, &[("shelf", &made, "f")]);
    wait_for(|| count(&r) == "5");
    assert_eq!(blob_at(&r, "studio/9", "world/units/shelf.rbxm"), made);
    let _ = std::fs::remove_dir_all(dir);
}

/// The unit changed while the read that ends in a hold ran (the plugin posts that before its
/// answer): it is read again without another change, whatever the hold was for.
#[test]
fn world_mirror_reads_again_a_unit_that_changed_during_a_read_that_held_it() {
    let (dir, served) = world_project(9, true);
    let r = start_served(None, 100, vec![served]);
    let landed = unit_bytes("Shelf", "Sign");
    let attrs = json!({"GateLanded_repoa": landed_record("sha1", &[("shelf", "Workspace.Shelf", &stamp_fp(&landed))])});
    let (s, _) = begin_world(&r, 9, MIRROR_FEATURES, &attrs);
    let dirty = || post(&r, "/gate/scripts", json!({"session": s, "worldDirty": ["shelf"], "gateAttrs": attrs}));
    let made = unit_bytes("Shelf", "Bowl");
    let list = json!([{"path": "Shelf.Bowl", "class": "MeshPart", "property": "MeshContent", "kind": "Object"}]);
    // the plugin lists the mesh; the person's upload swaps the asset id in before the job ends
    let out = next_job(&r, &s);
    dirty();
    answer_read_with(&r, &s, &out, &[("shelf", &made, "f")], &json!({"shelf": {"unuploaded": list}}));
    assert_eq!(count(&r), "1", "a unit with lost content was committed");
    // gone while the read ran, then back (an undo)
    let out = next_job(&r, &s);
    dirty();
    answer_read(&r, &s, &out, &[]);
    // it failed to read, and changed meanwhile
    let out = next_job(&r, &s);
    dirty();
    answer_read_with(&r, &s, &out, &[("shelf", &made, "f")], &json!({"shelf": {"error": "busy"}}));
    let out = next_job(&r, &s);
    answer_read(&r, &s, &out, &[("shelf", &made, "f")]);
    wait_for(|| count(&r) == "2");
    assert_eq!(blob_at(&r, "studio/9", "world/units/shelf.rbxm"), made);
    let _ = std::fs::remove_dir_all(dir);
}

/// A commit's `Gate-Land` trailers are the lands of the units in it, not of every unit read.
#[test]
fn world_mirror_names_only_the_lands_of_units_it_commits() {
    let (dir, served) = world_project(9, true);
    let r = start_served(None, 100, vec![served]);
    let (shelf, dock, dock2) = (unit_bytes("Shelf", "Sign"), unit_bytes("Dock", "Bollard"), unit_bytes("Dock", "Crane"));
    let record = |sha: &str, dock: &[u8]| {
        json!({
            "GateLanded_repoa": landed_record("a1", &[("shelf", "Workspace.Shelf", &stamp_fp(&shelf))]),
            "GateLanded_repob": landed_record(sha, &[("dock", "Workspace.Dock", &stamp_fp(dock))]),
        })
    };
    let (s, _) = begin_world(&r, 9, MIRROR_FEATURES, &record("b1", &dock));
    let out = next_job(&r, &s);
    answer_read(&r, &s, &out, &[("shelf", &shelf, "f"), ("dock", &dock, "f")]);
    wait_for(|| count(&r) == "2");
    let msg = git(&r, &["log", "-1", "--format=%B", "studio/9"]);
    assert!(msg.contains("Gate-Land: repoa a1") && msg.contains("Gate-Land: repob b1"), "{msg}");
    // the dock lands again; one read brings both
    post(&r, "/gate/scripts", json!({"session": s, "worldDirty": ["dock", "shelf"], "gateAttrs": record("b2", &dock2)}));
    let out = next_job(&r, &s);
    assert_eq!(out["world"]["units"].as_array().unwrap().len(), 2, "{out}");
    answer_read(&r, &s, &out, &[("shelf", &shelf, "f"), ("dock", &dock2, "f")]);
    wait_for(|| count(&r) == "3");
    let msg = git(&r, &["log", "-1", "--format=%B", "studio/9"]);
    assert!(msg.contains("World: 1 unit as gate land wrote them") && msg.contains("Gate-Land: repob b2") && !msg.contains("repoa"), "{msg}");
    let _ = std::fs::remove_dir_all(dir);
}

/// Every unit is read once per session, at most `MIRROR_BATCH` per job, whatever the plugin
/// reported: an edit made while nobody watched is found when the place connects again.
#[test]
fn world_mirror_reads_every_unit_once_per_session_in_batches() {
    let (dir, served) = world_project(9, true);
    let r = start_served(None, 100, vec![served]);
    let n = gate::server::MIRROR_BATCH * 2 + 1;
    let ids: Vec<String> = (0..n).map(|i| format!("u{i:02}")).collect();
    let bytes = unit_bytes("Unit", "Sign");
    let fp = stamp_fp(&bytes);
    let paths: Vec<String> = ids.iter().map(|i| format!("Workspace.{i}")).collect();
    let units: Vec<(&str, &str, &str)> = ids.iter().zip(&paths).map(|(i, p)| (i.as_str(), p.as_str(), fp.as_str())).collect();
    let attrs = json!({"GateLanded_repoa": landed_record("sha1", &units)});
    let edited = unit_bytes("Unit", "Lamp");
    let read_all = |s: &str, changed: &str| {
        let mut seen = vec![];
        while seen.len() < n {
            let out = next_job(&r, s);
            let got: Vec<String> = out["world"]["units"].as_array().unwrap().iter().map(|u| u["id"].as_str().unwrap().to_string()).collect();
            assert!(got.len() <= gate::server::MIRROR_BATCH, "{} units in one read", got.len());
            let answers: Vec<(&str, &[u8], &str)> = got.iter().map(|i| (i.as_str(), if i == changed { &edited[..] } else { &bytes[..] }, "f")).collect();
            answer_read(&r, s, &out, &answers);
            seen.extend(got);
        }
        seen.sort();
        assert_eq!(seen, ids, "each unit once");
    };
    let (s, _) = begin_world(&r, 9, MIRROR_FEATURES, &attrs);
    read_all(&s, "");
    wait_for(|| git(&r, &["ls-tree", "--name-only", "studio/9", "world/units/"]).lines().count() == n);
    let before = count(&r);
    std::thread::sleep(Duration::from_millis(800));
    assert_eq!(get(&r, &format!("/gate/outbox?session={s}"))["job"], Value::Null, "read again without a change");
    // the place connects again: one unit was edited meanwhile and nobody reported it
    let (s, _) = begin_world(&r, 9, MIRROR_FEATURES, &attrs);
    read_all(&s, "u03");
    wait_for(|| count(&r) != before);
    assert_eq!(blob_at(&r, "studio/9", "world/units/u03.rbxm"), edited);
    let msg = git(&r, &["log", "-1", "--format=%B", "studio/9"]);
    assert!(msg.contains("Gate-Live-Changed: u03\n"), "{msg}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn world_mirror_two_repos_in_one_place_both_mirror() {
    let (dir, served) = world_project(9, true);
    let r = start_served(None, 100, vec![served]);
    let (shelf, dock, crane) = (unit_bytes("Shelf", "Sign"), unit_bytes("Dock", "Bollard"), unit_bytes("Crane", "Hook"));
    // the crane's land was an older gate's: its stamp doesn't say what the unit settled to
    let mut b: Value = serde_json::from_str(&landed_record("b1", &[("dock", "Workspace.Harbor.Dock", "an older land's fingerprint"), ("crane", "Workspace.Crane", "another")])).unwrap();
    b["world"]["mirror"] = json!({"dock": {"fp": "an older land's ", "settled": "what it settled to"}});
    let attrs = json!({
        "GateLanded_repoa": landed_record("a1", &[("shelf", "Workspace.Shelf", &stamp_fp(&shelf))]),
        "GateLanded_repob": b.to_string(),
    });
    let (s, answer) = begin_world(&r, 9, MIRROR_FEATURES, &attrs);
    assert_eq!(answer["worldMirror"]["units"].as_array().unwrap().len(), 3, "{answer}");
    let out = next_job(&r, &s);
    assert_eq!(out["world"]["units"].as_array().unwrap().len(), 3, "one read for both repos' units: {out}");
    // a person changed the dock since its land; the shelf is as landed
    answer_read(&r, &s, &out, &[("shelf", &shelf, "fa"), ("dock", &dock, "fperson"), ("crane", &crane, "fcrane")]);
    wait_for(|| count(&r) == "3");
    assert_eq!(blob_at(&r, "studio/9", "world/units/shelf.rbxm"), shelf);
    assert_eq!(blob_at(&r, "studio/9", "world/units/dock.rbxm"), dock);
    let log = git(&r, &["log", "-2", "--format=%B%x00", "studio/9"]);
    // the crane's first read may be only Studio's own order: nobody is named for it
    assert!(log.contains("1 unit changed live, 1 as first read") && log.contains("Gate-Live-Changed: dock\n"), "{log}");
    assert!(log.contains("Gate-Land: repoa a1") && !log.contains("Gate-Land: repob"), "{log}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn world_mirror_off_or_an_older_plugin_serializes_nothing() {
    let attrs = json!({"GateLanded_repoa": landed_record("sha1", &[("shelf", "Workspace.Shelf", "f")])});
    // off (the project doesn't switch it on): the plugin is handed nothing to watch, a dirty
    // report is dropped, and no read is ever queued; an older plugin there gets no warning
    let (dir, served) = world_project(9, false);
    let r = start_served(None, 100, vec![served]);
    begin_world(&r, 9, &["world", "worldLand"], &attrs);
    assert!(!get(&r, "/gate/events?since=0").to_string().contains("gate plugin install"), "a world mirror warning with the mirror off");
    let (s, answer) = begin_world(&r, 9, MIRROR_FEATURES, &attrs);
    assert!(answer.get("worldMirror").is_none(), "{answer}");
    let (_, answer) = post(&r, "/gate/scripts", json!({"session": s, "worldDirty": ["shelf"], "gateAttrs": attrs}));
    assert!(answer.get("worldMirror").is_none(), "{answer}");
    std::thread::sleep(Duration::from_millis(1200));
    assert_eq!(get(&r, &format!("/gate/outbox?session={s}"))["job"], Value::Null, "a read was queued with the mirror off");
    assert!(git(&r, &["ls-tree", "-r", "--name-only", "studio/9"]).lines().all(|f| !f.starts_with("world/")));
    assert!(get(&r, "/gate/status")["places"][0].get("worldMirror").is_none());
    drop(r);
    let _ = std::fs::remove_dir_all(dir);
    // on, but the plugin is older (no worldMirror feature): nothing handed, nothing queued, and
    // status and the event log say what to do
    let (dir, served) = world_project(9, true);
    let r = start_served(None, 100, vec![served]);
    let (s, answer) = begin_world(&r, 9, &["world", "worldLand", "liveRead"], &attrs);
    assert!(answer.get("worldMirror").is_none(), "{answer}");
    post(&r, "/gate/scripts", json!({"session": s, "worldDirty": ["shelf"], "gateAttrs": attrs}));
    std::thread::sleep(Duration::from_millis(1200));
    assert_eq!(get(&r, &format!("/gate/outbox?session={s}"))["job"], Value::Null, "a read was queued in an older plugin");
    let st = get(&r, "/gate/status");
    let notes = st["places"][0]["worldMirror"]["notes"].to_string();
    assert!(notes.contains("older than this gate") && notes.contains("worldMirror") && notes.contains("gate plugin install"), "{st}");
    assert!(get(&r, "/gate/events?since=0").to_string().contains("gate plugin install"));
    let _ = std::fs::remove_dir_all(dir);
}

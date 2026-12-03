//! End to end over real HTTP on 127.0.0.1 (never another address: no firewall prompt),
//! with a real git repository in a temp folder.

use gate::mirror::Mirror;
use gate::server::{serve, Gate};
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
    let dir = temp_dir();
    let mirror = Mirror::new(&dir);
    mirror.ensure_repo().unwrap();
    mirror.git(&["config", "user.name", "test"]).unwrap();
    mirror.git(&["config", "user.email", "test@localhost"]).unwrap();
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr().to_ip().unwrap());
    let gate = Arc::new(Mutex::new(Gate::new(Some(mirror), project, expect.into_iter().collect(), Duration::from_millis(quiet_ms), false)));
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
    let (code, v) = post(r, "/gate/begin", json!({"protocol": 2, "placeId": place, "placeName": "Test Place", "userId": 7, "client": "studio-a"}));
    assert_eq!(code, 200, "{v}");
    v["session"].as_str().unwrap().to_string()
}

fn wait_for(mut f: impl FnMut() -> bool) {
    for _ in 0..80 {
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
    assert_eq!(get(&r, "/gate/hello")["protocol"], 2);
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
    assert_eq!(st["scripts"], 1);
    assert_eq!(st["commits"], 2);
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
    let (code, v) = post(&r, "/gate/begin", json!({"protocol": 2, "placeId": 200}));
    assert_eq!(code, 409);
    assert!(v["error"].as_str().unwrap().contains("serves place [100]"));
    let (code, _) = post(&r, "/gate/begin", json!({"protocol": 2, "placeId": 0}));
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
    let (code, v) = post(&r, "/gate/begin", json!({"protocol": 2, "placeId": 4, "client": "studio-b"}));
    assert_eq!(code, 409, "{v}");
    let (code, v) = post(&r, "/gate/begin", json!({"protocol": 2, "placeId": 3, "client": "studio-b"}));
    assert_eq!(code, 409, "{v}");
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
        "tree":{"$className":"DataModel","ReplicatedStorage":{"$className":"ReplicatedStorage","TS":{"$path":"out"}}}}"#).unwrap();
    std::fs::write(proj.join("out/init.luau"), "return 'root'\n").unwrap();
    std::fs::write(proj.join("out/lib/A.luau"), "local a = 1\nlocal b = 2\nlocal c = 3\nreturn a\n").unwrap();
    std::fs::write(proj.join("out/lib/package.json"), "{}").unwrap();
    std::fs::write(proj.join("out/lib/types.d.ts"), "").unwrap();
    let r = start_with(None, 100, Some(proj.join("default.project.json")));
    let s = begin(&r, 3);
    let mut place = std::collections::BTreeMap::new();
    post(&r, "/gate/scripts", json!({"session": s, "scripts": [], "initialDone": true}));

    // first push creates everything
    let (code, v) = post(&r, "/gate/push", json!({}));
    assert_eq!(code, 200, "{v}");
    let id = v["job"].as_u64().unwrap();
    // a second push while one is in flight is refused
    assert_eq!(post(&r, "/gate/push", json!({})).0, 409);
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
    let (_, v) = post(&r, "/gate/push", json!({}));
    assert_eq!(v["merged"][0], "ReplicatedStorage.TS.lib.A", "{v}");
    apply(&r, &s, &mut place);
    assert_eq!(place["ReplicatedStorage.TS.lib.A"].0, "local a = 10\nlocal b = 2\nlocal c = 30\nreturn a\n");
    assert_eq!(place["ReplicatedStorage.TS.lib.B"].0, "return 'b'\n");

    // Studio and the project change the same line: refused, Studio keeps its text
    place.get_mut("ReplicatedStorage.TS.lib.A").unwrap().0 = "local a = 11\nlocal b = 2\nlocal c = 30\nreturn a\n".into();
    std::fs::write(proj.join("out/lib/A.luau"), "local a = 99\nlocal b = 2\nlocal c = 30\nreturn a\n").unwrap();
    post(&r, "/gate/scripts", json!({"session": s, "scripts": scripts_of(&place)}));
    let (_, v) = post(&r, "/gate/push", json!({}));
    assert_eq!(v["refused"][0]["path"], "ReplicatedStorage.TS.lib.A", "{v}");
    assert_eq!(v["state"], "done");
    assert_eq!(place["ReplicatedStorage.TS.lib.A"].0, "local a = 11\nlocal b = 2\nlocal c = 30\nreturn a\n");

    // an edit landing after the plan is caught by expect at apply time
    std::fs::write(proj.join("out/lib/B.luau"), "return 'b2'\n").unwrap();
    let (_, v) = post(&r, "/gate/push", json!({}));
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
    let (_, v) = post(&r, "/gate/push", json!({}));
    assert!(v["refused"].as_array().unwrap().iter().all(|x| x["path"] != "ReplicatedStorage.TS.lib.B"), "{v}");
    apply(&r, &s, &mut place);
    assert!(!place.contains_key("ReplicatedStorage.TS.lib.B"));
    let _ = std::fs::remove_dir_all(&proj);
}

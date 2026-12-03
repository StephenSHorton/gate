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
    let dir = temp_dir();
    let mirror = Mirror::new(&dir);
    mirror.ensure_repo().unwrap();
    mirror.git(&["config", "user.name", "test"]).unwrap();
    mirror.git(&["config", "user.email", "test@localhost"]).unwrap();
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr().to_ip().unwrap());
    let gate = Arc::new(Mutex::new(Gate::new(mirror, expect, Duration::from_millis(quiet_ms), false)));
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
    let (code, v) = post(r, "/gate/begin", json!({"protocol": 1, "placeId": place, "placeName": "Test Place", "userId": 7}));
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
    assert_eq!(get(&r, "/gate/hello")["protocol"], 1);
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
    let (code, v) = post(&r, "/gate/begin", json!({"protocol": 1, "placeId": 200}));
    assert_eq!(code, 409);
    assert!(v["error"].as_str().unwrap().contains("mirrors place 100"));
    let (code, _) = post(&r, "/gate/begin", json!({"protocol": 1, "placeId": 0}));
    assert_eq!(code, 409);
    let (code, _) = post(&r, "/gate/begin", json!({"protocol": 2, "placeId": 100}));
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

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

/// path -> (source, stamp)
type Place = BTreeMap<String, (String, Option<String>)>;

/// A serve with one project, a connected fake Studio for place 3 that applies every job.
struct Rig {
    port: String,
    stop: Arc<AtomicBool>,
    handles: Vec<std::thread::JoinHandle<()>>,
    place: Arc<Mutex<Place>>,
    jobs: Arc<AtomicU32>,
    mirror_dir: PathBuf,
    repo: PathBuf,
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

fn post(base: &str, path: &str, body: Value) -> (u16, Value) {
    match ureq::post(&format!("{base}{path}")).send_json(body) {
        Ok(resp) => (resp.status(), resp.into_json().unwrap()),
        Err(ureq::Error::Status(code, resp)) => (code, resp.into_json().unwrap()),
        Err(e) => panic!("{e}"),
    }
}

fn get(base: &str, path: &str) -> Value {
    ureq::get(&format!("{base}{path}")).call().unwrap().into_json().unwrap()
}

/// Scripts as the plugin reports them; ids stay fixed per path.
fn scripts_of(place: &Place, ids: &mut BTreeMap<String, u64>) -> Value {
    let mut next = 100 + ids.len() as u64;
    let list: Vec<Value> = place
        .iter()
        .map(|(path, (src, stamp))| {
            let id = *ids.entry(path.clone()).or_insert_with(|| {
                next += 1;
                next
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
            json!({"id": id, "chain": chain, "source": src, "stamp": stamp})
        })
        .collect();
    Value::Array(list)
}

/// Plays the plugin: applies queued jobs like the Luau plugin does (expect checks included),
/// reports the scripts, then the results.
fn plugin(base: String, session: String, place: Arc<Mutex<Place>>, jobs: Arc<AtomicU32>, stop: Arc<AtomicBool>) {
    let mut ids = BTreeMap::new();
    while !stop.load(Ordering::SeqCst) {
        let out = get(&base, &format!("/gate/outbox?session={session}"));
        let Some(job) = out["job"].as_u64() else {
            std::thread::sleep(Duration::from_millis(30));
            continue;
        };
        let mut results = vec![];
        let mut removed = vec![];
        {
            let mut place = place.lock().unwrap();
            for op in out["ops"].as_array().unwrap() {
                let path = op["path"].as_array().unwrap().iter().map(|p| p.as_str().unwrap()).collect::<Vec<_>>().join(".");
                let res = match op["op"].as_str().unwrap() {
                    "dir" | "rmdir" => json!({"ok": true}),
                    "put" => {
                        let cur = place.get(&path).map(|(src, _)| src.clone());
                        if cur != op["expect"].as_str().map(String::from) {
                            json!({"ok": false, "reason": "changed in Studio since gate looked"})
                        } else {
                            place.insert(path, (op["source"].as_str().unwrap().into(), op["stamp"].as_str().map(String::from)));
                            json!({"ok": true})
                        }
                    }
                    "del" => {
                        place.remove(&path);
                        if let Some(id) = ids.remove(&path) {
                            removed.push(id);
                        }
                        json!({"ok": true})
                    }
                    other => panic!("{other}"),
                };
                results.push(res);
            }
            let scripts = scripts_of(&place, &mut ids);
            let (code, v) = post(&base, "/gate/scripts", json!({"session": session, "scripts": scripts, "removed": removed}));
            assert_eq!(code, 200, "{v}");
        }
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
    let (code, v) = post(&base, "/gate/begin", json!({"protocol": gate::PROTOCOL, "placeId": 3, "placeName": "Shared", "userId": 7, "client": "studio-a"}));
    assert_eq!(code, 200, "{v}");
    let session = v["session"].as_str().unwrap().to_string();
    post(&base, "/gate/scripts", json!({"session": session, "scripts": [], "initialDone": true}));
    let place = Arc::new(Mutex::new(Place::new()));
    let jobs = Arc::new(AtomicU32::new(0));
    {
        let (b, s, p, j, st) = (base.clone(), session, place.clone(), jobs.clone(), stop.clone());
        handles.push(std::thread::spawn(move || plugin(b, s, p, j, st)));
    }
    Rig { port: addr.port().to_string(), stop, handles, place, jobs, mirror_dir, repo }
}

fn gate_cmd(dir: &Path, args: &[&str]) -> std::process::Command {
    // An empty home of its own: never the real ~/.gate (copies.json decides push targets).
    let home = std::env::temp_dir().join(format!("gate-land-home-{}", std::process::id()));
    std::fs::create_dir_all(&home).unwrap();
    let mut c = std::process::Command::new(env!("CARGO_BIN_EXE_gate"));
    c.current_dir(dir).args(args).env("USERPROFILE", &home).env("HOME", &home).env_remove("ROBLOX_API_KEY");
    c
}

/// Runs `gate <args> --json --port <rig>` in the repo: (exit code, the JSON object, stderr).
fn gate_json(r: &Rig, dir: &Path, args: &[&str]) -> (i32, Value, String) {
    let mut a: Vec<&str> = args.to_vec();
    a.extend(["--json", "--port", &r.port]);
    let out = gate_cmd(dir, &a).output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let v: Value = serde_json::from_str(stdout.trim()).unwrap_or_else(|e| panic!("stdout isn't one JSON object ({e}): {stdout}"));
    (out.status.code().unwrap_or(-1), v, String::from_utf8_lossy(&out.stderr).into())
}

fn landed(repo: &Path) -> Option<String> {
    Repo::find(repo).unwrap().landed(3).unwrap()
}

fn src(r: &Rig, path: &str) -> Option<String> {
    r.place.lock().unwrap().get(path).map(|(s, _)| s.clone())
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
    assert_eq!(landed(&repo), None);
    assert_eq!(r.jobs.load(Ordering::SeqCst), 0, "a refused land pushes nothing");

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
    assert!(err.contains("WARNING: --force"), "{err}");
    assert!(v["warnings"][0].as_str().unwrap().contains("reverted"), "{v}");
    assert_eq!(landed(&repo).as_deref(), Some(sibling.as_str()));
    assert!(src(&r, "ReplicatedStorage.TS.B").is_none(), "the forced land reverted B");
    assert_eq!(src(&r, "ReplicatedStorage.TS.C").as_deref(), Some("return 'c'\n"));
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
        gate_cmd(&repo, &["land", "--json", "--build", &build, "--port", &r.port])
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

//! `--json` keeps its promise (exactly one JSON object on stdout) on the paths that used to print
//! nothing or a near-empty object, and commands that default to `default.project.json` find the
//! project a worktree's copy was made with. A real `serve` on 127.0.0.1:0, fake servers on
//! 127.0.0.1, temporary homes; never ~/.gate, never Studio.

use gate::copies::{CopyEntry, Copies};
use gate::runner::Budget;
use gate::server::{serve, Gate, Served};
use gate::studios::{Config, Studios};
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

static N: AtomicU32 = AtomicU32::new(0);

fn temp_home(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("gate-clijson-{name}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    gate::server::canonical(&d).unwrap()
}

fn git(dir: &Path, args: &[&str]) {
    let out = std::process::Command::new("git").args(args).current_dir(dir).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

/// A worktree whose project file is `game/default.project.json` (nothing at the top).
fn worktree(home: &Path) -> (PathBuf, PathBuf) {
    let wt = home.join("wt");
    std::fs::create_dir_all(wt.join("game/out")).unwrap();
    git(&wt, &["init", "-q"]);
    git(&wt, &["config", "user.name", "test"]);
    git(&wt, &["config", "user.email", "test@localhost"]);
    let project = wt.join("game/default.project.json");
    std::fs::write(
        &project,
        r#"{"name":"t","servePlaceIds":[1],"tree":{"$className":"DataModel","ReplicatedStorage":{"$className":"ReplicatedStorage","TS":{"$path":"out"}}}}"#,
    )
    .unwrap();
    std::fs::write(wt.join("game/out/A.luau"), "return 'a'\n").unwrap();
    git(&wt, &["add", "-A"]);
    git(&wt, &["commit", "-q", "-m", "init"]);
    (gate::server::canonical(&wt).unwrap(), gate::server::canonical(&project).unwrap())
}

fn register(home: &Path, id: &str, worktree: &Path, project: Option<&Path>) {
    let c = Copies::new(&home.join(".gate"));
    let file = c.file(id);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, b"").unwrap();
    let e: CopyEntry = serde_json::from_value(json!({
        "id": id, "file": file, "sourcePlace": 1, "version": 7, "base": "00", "worktree": worktree,
        "commit": null, "created": "2026-12-04T00:00:00Z", "project": project,
    }))
    .unwrap();
    c.update(move |reg| {
        reg.copies.push(e);
        Ok(())
    })
    .unwrap();
}

/// A port nothing listens on.
fn dead_port() -> u16 {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    l.local_addr().unwrap().port()
}

/// Runs gate in `cwd` with `home`; (exit code, stdout parsed as one JSON object, stderr).
fn run(home: &Path, cwd: &Path, args: &[&str], env: &[(&str, &str)]) -> (i32, Value, String) {
    let mut c = std::process::Command::new(env!("CARGO_BIN_EXE_gate"));
    c.args(args).current_dir(cwd).env("USERPROFILE", home).env("HOME", home);
    for (k, v) in env {
        c.env(k, v);
    }
    let out = c.output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    let v: Value = serde_json::from_str(text.trim()).unwrap_or_else(|_| panic!("stdout isn't one JSON object: {text:?} (stderr {})", String::from_utf8_lossy(&out.stderr)));
    assert_eq!(text.trim().lines().count(), 1, "one line of JSON: {text:?}");
    (out.status.code().unwrap(), v, String::from_utf8_lossy(&out.stderr).to_string())
}

#[test]
fn commands_find_the_project_their_worktrees_copy_was_made_with() {
    let home = temp_home("project");
    let (wt, project) = worktree(&home);
    let port = dead_port().to_string();
    // no default.project.json and no copy: the error says to pass --project
    for args in [vec!["push", "--json"], vec!["land", "--json"], vec!["world", "status", "--json"]] {
        let mut a = args.clone();
        a.extend(["--port", &port]);
        let (code, v, _) = run(&home, &wt, &a, &[]);
        assert_eq!(code, 1, "{args:?}: {v}");
        let e = v["error"].as_str().unwrap();
        assert!(e.contains("no default.project.json") && e.contains("--project"), "{args:?}: {e}");
    }
    // a copy registered for the worktree without a project: still says --project, naming it
    register(&home, "nop", &wt, None);
    let (code, v, _) = run(&home, &wt, &["push", "--json", "--port", &port], &[]);
    assert_eq!(code, 1, "{v}");
    assert!(v["error"].as_str().unwrap().contains("copy nop") && v["error"].as_str().unwrap().contains("--project"), "{v}");
    // a copy made with game/default.project.json: push uses it and goes on to the serve
    Copies::new(&home.join(".gate"))
        .update(|reg| {
            reg.copies.retain(|c| c.id != "nop");
            Ok(())
        })
        .unwrap();
    register(&home, "a", &wt, Some(&project));
    let (code, v, _) = run(&home, &wt, &["push", "--json", "--port", &port], &[]);
    assert_eq!(code, 1, "{v}");
    let e = v["error"].as_str().unwrap();
    assert!(!e.contains("no default.project.json") && e.contains("gate serve"), "the project was found, the serve wasn't: {e}");
    // land and gate world find it the same way
    for args in [vec!["land", "--json"], vec!["world", "status", "--json"]] {
        let mut a = args.clone();
        a.extend(["--port", &port]);
        let (code, v, _) = run(&home, &wt, &a, &[]);
        assert_ne!(code, 0, "{args:?}: {v}");
        assert!(!v["error"].as_str().unwrap().contains("no default.project.json"), "{args:?} didn't use the copy's project: {v}");
    }
    // from a subfolder of the worktree too
    let (code, v, _) = run(&home, &wt.join("game/out"), &["push", "--json", "--port", &port], &[]);
    assert_eq!(code, 1, "{v}");
    assert!(v["error"].as_str().unwrap().contains("gate serve"), "{v}");
    // sourcemap writes it from that project
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_gate")).args(["sourcemap", "-o", "sm.json"]).current_dir(&wt).env("USERPROFILE", &home).env("HOME", &home).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(wt.join("sm.json").exists());
    let _ = std::fs::remove_dir_all(&home);
}

/// A server on 127.0.0.1 that answers every request 200 with an empty body (a serve that died
/// mid-reply).
fn empty_server() -> (u16, Arc<AtomicBool>) {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    l.set_nonblocking(true).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let st = stop.clone();
    std::thread::spawn(move || {
        while !st.load(Ordering::SeqCst) {
            match l.accept() {
                Ok((mut s, _)) => {
                    s.set_nonblocking(false).unwrap();
                    s.set_read_timeout(Some(Duration::from_millis(300))).unwrap();
                    let mut buf = [0u8; 65536];
                    let _ = s.read(&mut buf);
                    let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                }
                Err(_) => std::thread::sleep(Duration::from_millis(10)),
            }
        }
    });
    (port, stop)
}

#[test]
fn push_json_prints_one_object_on_every_path() {
    let home = temp_home("push");
    let (wt, project) = worktree(&home);
    let p = project.to_string_lossy().to_string();
    // a serve whose reply can't be read: an error, not an empty success
    let (port, stop) = empty_server();
    let (code, v, _) = run(&home, &wt, &["push", "--json", "--project", &p, "--port", &port.to_string()], &[]);
    assert_eq!(code, 1, "{v}");
    assert!(v["error"].as_str().unwrap().contains("can't read"), "{v}");
    stop.store(true, Ordering::SeqCst);
    // a usage error (clap) with --json
    let (code, v, _) = run(&home, &wt, &["push", "--json", "--shared", "--copy", "x"], &[]);
    assert_eq!(code, 2, "{v}");
    assert!(v["error"].as_str().unwrap().contains("-h lists"), "{v}");
    let (code, v, _) = run(&home, &wt, &["land", "--json", "--no-such-flag"], &[]);
    assert_eq!(code, 2, "{v}");
    // a crash (the panic hook)
    let (code, v, _) = run(&home, &wt, &["push", "--json", "--project", &p, "--port", "1"], &[("GATE_TEST_PANIC", "1")]);
    assert_eq!((code, v["exitCode"].as_i64()), (101, Some(101)), "{v}");
    assert!(v["error"].as_str().unwrap().starts_with("gate crashed"), "{v}");

    // a copy whose Studio is still starting: the push waits, then gives up with one object
    register(&home, "a", &wt, Some(&project));
    let served = vec![Served { project: project.clone(), places: vec![1] }];
    let mut g = Gate::new(None, served, vec![1], Duration::from_millis(100), false);
    let budget = Budget { min_free_after_launch_mb: 0, launch_estimate_mb: 0, ..Budget::default() };
    let mut cfg = Config::new(budget, Arc::new(|| Ok(64 * 1024)));
    cfg.exe = Some(home.join("no-studio.exe"));
    cfg.desktop = "gate-clijson-test".into();
    cfg.log_dir = Some(home.join("logs"));
    g.studios = Some(Arc::new(Studios::new(Copies::new(&home.join(".gate")), cfg)));
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let addr = server.server_addr().to_ip().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let s2 = stop.clone();
    let handle = std::thread::spawn(move || serve(server, Arc::new(Mutex::new(g)), s2));
    // the copy's plugin has begun but not finished its first upload
    let b = json!({"protocol": gate::PROTOCOL, "placeId": 0, "placeName": "P", "client": "a", "copy": {"id": "a", "sourcePlace": 1}, "features": ["world"]});
    let resp: Value = ureq::post(&format!("http://{addr}/gate/begin")).send_json(b).unwrap().into_json().unwrap();
    assert!(resp["session"].is_string(), "{resp}");
    let started = std::time::Instant::now();
    let (code, v, err) = run(&home, &wt, &["push", "--json", "--port", &addr.port().to_string()], &[("GATE_BUSY_WAIT_SECS", "1")]);
    assert_eq!(code, 1, "{v}");
    let e = v["error"].as_str().unwrap();
    assert!(e.contains("still starting") && e.contains("gave up") && e.contains("Push again"), "{e}");
    assert!(err.contains("waiting:"), "progress goes to stderr: {err}");
    // gave up after its 1 s busy wait, not the default 120 s, however busy the PC
    assert!(started.elapsed() < Duration::from_secs(90), "{:?}", started.elapsed());
    stop.store(true, Ordering::SeqCst);
    let _ = handle.join();
    let _ = std::fs::remove_dir_all(&home);
}

/// Exit 2's terrain reasons are in `gate land --help`, `gate world adopt --help` and the
/// exit codes in docs/agents.md alike.
#[test]
fn exit_two_names_the_terrain_reasons_in_help_and_docs() {
    let help = |args: &[&str]| {
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_gate")).args(args).output().unwrap();
        String::from_utf8_lossy(&out.stdout).replace('\n', " ").split_whitespace().collect::<Vec<_>>().join(" ")
    };
    let land = help(&["land", "--help"]);
    for words in ["terrain box or slot refused (nothing written unless --partial)", "refused, not applied or contended", "can't land terrain"] {
        assert!(land.contains(words), "gate land --help lacks {words:?}: {land}");
    }
    let adopt = help(&["world", "adopt", "--help"]);
    assert!(adopt.contains("gate world adopt <unit>|terrain:<range> --shared with nothing to adopt"), "{adopt}");
    let docs = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/docs/agents.md")).unwrap();
    let row = docs.lines().find(|l| l.starts_with("| 2 |")).expect("the exit 2 row");
    for words in ["a terrain box or the material slot table is refused", "`notApplied`, `contended` or `unstamped`", "`can't land terrain boxes`", "`gate world adopt terrain:<range> --shared`): nothing to adopt"] {
        assert!(row.contains(words), "the exit 2 row lacks {words:?}");
    }
    let world = docs.lines().find(|l| l.starts_with("`gate world`: **0**")).expect("the gate world paragraph");
    assert!(world.contains("`gate world adopt terrain:<range> --shared`: nothing to adopt"), "{world}");
}


/// W10-coord-retire: `"gate": {"coordRetired": true}` in the project file is the per-place switch;
/// `gate world coord` and `gate world status` both say it, from the project file alone (no copy,
/// no serve).
#[test]
fn world_coord_reports_the_places_coord_switch() {
    let home = temp_home("coord");
    let dir = home.join("place");
    std::fs::create_dir_all(dir.join("world")).unwrap();
    std::fs::write(dir.join("world/units.json"), r#"[{"id":"x","path":"Workspace.X","class":"Model"}]"#).unwrap();
    let port = dead_port().to_string();
    let write = |gate: &str| std::fs::write(dir.join("default.project.json"), format!(r#"{{"name":"p","tree":{{"$className":"DataModel"}},"gate":{gate}}}"#)).unwrap();

    // not set: Coord still guards live world edits
    write(r#"{"world":"world"}"#);
    let (code, v, _) = run(&home, &dir, &["world", "coord", "--json", "--port", &port], &[]);
    assert_eq!((code, &v["coordRetired"]), (0, &json!(false)), "{v}");
    let (code, v, _) = run(&home, &dir, &["world", "status", "--json", "--port", &port], &[]);
    assert_eq!((code, &v["coordRetired"]), (0, &json!(false)), "{v}");

    // set: retired, in both
    write(r#"{"world":"world","coordRetired":true}"#);
    let (code, v, _) = run(&home, &dir, &["world", "coord", "--json", "--port", &port], &[]);
    assert_eq!((code, &v["coordRetired"]), (0, &json!(true)), "{v}");
    let (code, v, _) = run(&home, &dir, &["world", "status", "--json", "--port", &port], &[]);
    assert_eq!((code, &v["coordRetired"]), (0, &json!(true)), "{v}");
    assert_eq!(v["units"][0]["state"], "noCopy", "{v}");
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_gate")).args(["world", "coord", "--port", &port]).current_dir(&dir).env("USERPROFILE", &home).env("HOME", &home).output().unwrap();
    assert!(String::from_utf8_lossy(&out.stdout).contains("Coord is retired for world edits in this place"), "{out:?}");

    // set without a world folder: not retired, with a warning
    write(r#"{"coordRetired":true}"#);
    let (code, v, _) = run(&home, &dir, &["world", "coord", "--json", "--port", &port], &[]);
    assert_eq!((code, &v["coordRetired"]), (0, &json!(false)), "{v}");
    assert!(v["warnings"][0].as_str().unwrap().contains("no world folder"), "{v}");

    // not a bool: exit 1 naming the key
    write(r#"{"world":"world","coordRetired":"yes"}"#);
    let (code, v, _) = run(&home, &dir, &["world", "coord", "--json", "--port", &port], &[]);
    assert_eq!(code, 1, "{v}");
    assert!(v["error"].as_str().unwrap().contains("gate.coordRetired must be true or false"), "{v}");
    let _ = std::fs::remove_dir_all(&home);
}

/// `gate touch` with no serve on its port, by hand and as a hook (with input it can read and
/// input it can't, and a flag it doesn't know): prints nothing and exits 0 every time.
#[test]
fn gate_touch_with_no_serve_prints_nothing_and_exits_0() {
    use std::io::Write;
    let port = dead_port();
    let run = |args: &[&str], input: Option<&[u8]>| {
        let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_gate"))
            .arg("touch")
            .args(args)
            .args(["--port", &port.to_string()])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        if let Some(i) = input {
            stdin.write_all(i).unwrap();
        }
        drop(stdin);
        let t = std::time::Instant::now();
        let out = child.wait_with_output().unwrap();
        assert_eq!((out.status.code(), String::from_utf8_lossy(&out.stdout).to_string(), String::from_utf8_lossy(&out.stderr).to_string()), (Some(0), String::new(), String::new()), "{args:?}");
        assert!(t.elapsed() < std::time::Duration::from_secs(30), "{args:?} took {:?}", t.elapsed());
    };
    run(&[], None);
    run(&["gym", "--studio-id", "S1"], None);
    run(&["--hook"], Some(br#"{"session_id": "s", "cwd": "C:/nowhere", "hook_event_name": "PreToolUse", "tool_name": "mcp__Roblox_Studio__execute_luau", "tool_input": {"code": "gate-gym.rbxl"}}"#));
    run(&["--hook"], Some(b"not json at all"));
    run(&["--hook"], Some(b""));
    run(&["--no-such-flag"], None);
}

/// One answer on `l`: reads the request, writes `code` with `body`, closes.
fn answer_once(l: &std::net::TcpListener, code: u16, body: &Value) {
    let (mut s, _) = l.accept().unwrap();
    s.set_read_timeout(Some(Duration::from_millis(2000))).unwrap();
    // the whole request first: closing with bytes unread resets the connection on Windows
    let mut got: Vec<u8> = vec![];
    let mut buf = [0u8; 65536];
    loop {
        if let Some(end) = got.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&got[..end]).to_ascii_lowercase();
            let len: usize = head.lines().find_map(|l| l.strip_prefix("content-length:")).and_then(|v| v.trim().parse().ok()).unwrap_or(0);
            if got.len() >= end + 4 + len {
                break;
            }
        }
        match s.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => got.extend_from_slice(&buf[..n]),
        }
    }
    let b = body.to_string();
    let _ = s.write_all(format!("HTTP/1.1 {code} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b}", b.len()).as_bytes());
}

/// `gate studio up --wait` across a handover: serve answers `waitingFor: serve` and goes away;
/// the CLI keeps asking until the next serve on that port listens, then starts the copy there.
#[test]
fn studio_up_wait_asks_the_next_serve_after_a_handover() {
    let home = temp_home("handover-wait");
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let server = std::thread::spawn(move || {
        answer_once(&l, 409, &json!({"error": "gate serve is stopping, so it starts no Studio for gym. Run this again once the next gate serve is up", "retry": true, "waitingFor": "serve"}));
        drop(l);
        // the next serve comes up a while later (the CLI's asks meanwhile find nothing)
        std::thread::sleep(Duration::from_millis(3500));
        let l = std::net::TcpListener::bind(("127.0.0.1", port)).unwrap();
        answer_once(&l, 200, &json!({"id": "gym", "pid": 1, "studioName": "gate-gym.rbxl", "state": "up", "alreadyUp": false, "signIn": null}));
    });
    let (code, v, err) = run(&home, &home, &["studio", "up", "gym", "--wait", "--wait-secs", "60", "--json", "--port", &port.to_string()], &[]);
    assert_eq!((code, v["pid"].as_u64()), (0, Some(1)), "{v} {err}");
    server.join().unwrap();
    // without --wait a serve that isn't there is an error at once, as before
    let (code, v, _) = run(&home, &home, &["studio", "up", "gym", "--json", "--port", &dead_port().to_string()], &[]);
    assert_eq!(code, 1, "{v}");
    let _ = std::fs::remove_dir_all(&home);
}

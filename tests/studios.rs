//! Copy Studios through `gate serve`, end to end, with `examples/gate-fake-studio.rs` standing
//! in for Studio (`GATE_STUDIO_EXE`). Never starts Studio, never shows a window (the fake is a
//! windowless GUI-subsystem program, started on a private desktop), listens on 127.0.0.1 only,
//! and uses a temporary home, never ~/.gate.
//!
//! Runs on Windows and on a Mac; what only a Mac has is in `tests/mac_studios.rs`.
#![cfg(any(windows, target_os = "macos"))]
#![cfg_attr(not(windows), allow(dead_code, unused_imports))]

mod common;

use common::{fake_name, fake_studio, temp_folder, Watch};
use gate::copies::{CopyEntry, CopyState, Copies};
use gate::runner::Budget;
use gate::studios::{Config, Studios};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Not `gate-studio`, so a gate serve running on this PC and the tests don't share a desktop.
const TEST_DESKTOP: &str = "gate-studios-test";

/// How much longer than on a quiet PC this test file may wait (`GATE_TIME_SCALE`, default 10
/// here): upper bounds only, so a busy PC makes the tests slower, never failing.
fn scale() -> f64 {
    std::env::var("GATE_TIME_SCALE").ok().and_then(|v| v.parse::<f64>().ok()).filter(|v| v.is_finite()).unwrap_or(10.0).clamp(1.0, 1000.0)
}

fn tmp(name: &str) -> PathBuf {
    temp_folder(&format!("gate-it-studios-{name}"))
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

/// Registers copy `id` with an (empty) file; the fake never reads it.
fn register(c: &Copies, id: &str, worktree: Option<&Path>) -> CopyEntry {
    let file = c.file(id);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, b"").unwrap();
    let e: CopyEntry = serde_json::from_value(json!({
        "id": id, "file": file, "sourcePlace": 1, "version": 7, "base": "00", "worktree": worktree,
        "commit": null, "created": "2026-12-03T00:00:00Z"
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

/// The fake started outside gate (as an earlier serve's leftover would be), naming `file`.
fn stray(file: &Path) -> Child {
    let mut cmd = Command::new(fake_studio());
    cmd.arg(file).args(["--sleep-ms", "60000"]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let child = cmd.spawn().unwrap();
    // The orphan sweep and recovery guard both look for the file in the process list.
    let name = file.file_name().unwrap().to_str().unwrap();
    until("the stray Studio names its file", || {
        gate::runner::list_processes_named(&fake_name()).unwrap().iter().any(|(pid, line)| *pid == child.id() && line.contains(name))
    });
    child
}

struct Serve {
    child: Child,
    port: u16,
    home: PathBuf,
}

impl Drop for Serve {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Serve {
    fn gate(&self, args: &[&str]) -> (i32, Value) {
        let out = Command::new(env!("CARGO_BIN_EXE_gate"))
            .args(args)
            .args(["--port", &self.port.to_string(), "--json"])
            .current_dir(&self.home)
            .env("USERPROFILE", &self.home)
            .env("HOME", &self.home)
            .env("GATE_TIME_SCALE", scale().to_string())
            .env_remove("ROBLOX_API_KEY")
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        let v: Value = serde_json::from_str(text.trim()).unwrap_or_else(|_| panic!("not one JSON object: {text:?}"));
        (out.status.code().unwrap(), v)
    }
}

fn start_serve(home: &Path) -> Serve {
    let project = home.join("default.project.json");
    std::fs::write(&project, r#"{"name": "g", "servePlaceIds": [1], "tree": {"$className": "DataModel"}}"#).unwrap();
    // Tests run at once and `free_port` can hand two of them the same port: the one whose serve
    // can't listen tries another.
    let mut last = String::new();
    for _ in 0..5 {
        match try_start_serve(home, free_port(), &["--project", project.to_str().unwrap()]) {
            Ok(s) => return s,
            Err(e) => last = e,
        }
    }
    panic!("gate serve didn't start: {last}")
}

/// `gate serve <args>` on `port` with the test's home, fake Studio and desktop.
fn start_serve_with(home: &Path, port: u16, args: &[&str]) -> Serve {
    try_start_serve(home, port, args).unwrap_or_else(|e| panic!("gate serve didn't start: {e}"))
}

/// Starts serve and waits for its own "listening" line, not just any answer on the port: another
/// test's serve on the same port would answer for a home without this test's copies.
fn try_start_serve(home: &Path, port: u16, args: &[&str]) -> Result<Serve, String> {
    use std::io::BufRead;
    let mut child = Command::new(env!("CARGO_BIN_EXE_gate"))
        .arg("serve")
        .args(args)
        .args(["--port", &port.to_string()])
        .current_dir(home)
        .env("USERPROFILE", home)
        .env("HOME", home)
        .env("GATE_STUDIO_EXE", fake_studio())
        .env("GATE_STUDIO_DESKTOP", TEST_DESKTOP)
        .env("GATE_TIME_SCALE", scale().to_string())
        // never the person's real Studio settings
        .env("GATE_ROBLOX_DIR", home.join("roblox"))
        .env_remove("ROBLOX_API_KEY")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    // serve prints "gate <version> on 127.0.0.1:<port>" once it listens; the rest is drained
    let (tx, rx) = std::sync::mpsc::channel();
    let out = child.stdout.take().unwrap();
    let want = format!(" on 127.0.0.1:{port}");
    std::thread::spawn(move || {
        for line in std::io::BufReader::new(out).lines().map_while(Result::ok) {
            if line.starts_with("gate ") && line.ends_with(&want) {
                let _ = tx.send(());
            }
        }
    });
    let start = Instant::now();
    loop {
        if rx.try_recv().is_ok() {
            break;
        }
        if let Ok(Some(status)) = child.try_wait() {
            return Err(format!("serve on port {port} exited ({status}) before it listened"));
        }
        if start.elapsed() > Duration::from_secs(20).mul_f64(scale()) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("serve on port {port} never said it listens"));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let s = Serve { child, port, home: home.to_path_buf() };
    while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
        assert!(start.elapsed() < Duration::from_secs(20).mul_f64(scale()), "gate serve didn't start");
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(s)
}


fn copy<'a>(list: &'a Value, id: &str) -> &'a Value {
    list["copies"].as_array().unwrap().iter().find(|c| c["id"] == id).unwrap_or_else(|| panic!("no {id} in {list}"))
}

#[test]
fn serve_starts_lists_stops_and_takes_copy_studios_down_with_it() {
    let home = tmp("serve");
    let dot = home.join(".gate");
    let c = Copies::new(&dot);
    // no RAM rule, so the test doesn't depend on this PC's free memory; two slots
    std::fs::create_dir_all(&dot).unwrap();
    std::fs::write(dot.join("budget.json"), r#"{"maxStudios": 2, "minFreeAfterLaunchMb": 0, "launchEstimateMb": 0}"#).unwrap();
    register(&c, "a", Some(&home));
    // a name of its own: on a Mac, which Studio has a file goes by the file's name
    register(&c, "serve-b", Some(&home.join("gone-worktree")));
    let ce = register(&c, "c", None);
    // a dead serve's state is reset at start
    c.set_state("c", CopyState::Up, Some(4)).unwrap();

    // leftovers: one of an earlier serve's copies (killed; on a Mac only reported, since no record
    // says gate started it), one gate-*.rbxl elsewhere (left alone)
    let mut old = stray(&dot.join("copies").join("old").join("gate-old.rbxl"));
    let mut elsewhere = stray(&home.join("elsewhere").join("gate-stray.rbxl"));
    let old_w = Watch::new(old.id());
    let elsewhere_w = Watch::new(elsewhere.id());

    let mut serve = start_serve(&home);
    if cfg!(windows) {
        assert!(old_w.exited_within(Duration::from_secs(10).mul_f64(scale())), "the orphan copy Studio was swept");
    }
    assert!(!elsewhere_w.exited_within(Duration::from_millis(300)), "a gate-*.rbxl outside ~/.gate/copies is left alone");
    if cfg!(target_os = "macos") {
        assert!(!old_w.exited_within(Duration::from_millis(300)), "a Studio gate has no record of was killed");
        let _ = old.kill();
    }
    let _ = elsewhere.kill();
    let _ = elsewhere.wait();
    let _ = old.wait();

    let (code, v) = serve.gate(&["copy", "list"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["serve"], true);
    assert_eq!(copy(&v, "c")["state"], "down", "reset at serve start: {v}");
    assert_eq!(copy(&v, "serve-b")["state"], "orphan", "its worktree is gone: {v}");
    // Concurrent test binaries can have strays with the same file names.
    let orphan = |file: &str, pid: u32| {
        v["orphans"].as_array().unwrap().iter().find(|o| o["file"] == file && o["pid"] == pid).unwrap_or_else(|| panic!("no {file} for pid {pid} in {v}"))
    };
    let swept = orphan("gate-old.rbxl", old.id());
    let outside = orphan("gate-stray.rbxl", elsewhere.id());
    assert_eq!((swept["gateCopy"].as_bool(), swept["killed"].as_bool()), (Some(true), Some(cfg!(windows))), "{v}");
    assert_eq!((outside["gateCopy"].as_bool(), outside["killed"].as_bool()), (Some(false), Some(false)), "{v}");

    // up: booting (ready needs the plugin), the fake runs hidden, again is a no-op
    let (code, v) = serve.gate(&["studio", "up", "a"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!((v["state"].as_str(), v["studioName"].as_str(), v["alreadyUp"].as_bool()), (Some("booting"), Some("gate-a.rbxl"), Some(false)), "{v}");
    assert!(v["note"].as_str().unwrap().contains("waiting for the Gate plugin"), "{v}");
    assert_eq!(v["desktop"], TEST_DESKTOP);
    let pid_a = v["pid"].as_u64().unwrap() as u32;
    let a_w = Watch::new(pid_a);
    let (code, again) = serve.gate(&["studio", "up", "a"]);
    assert_eq!((code, again["alreadyUp"].as_bool(), again["pid"].as_u64()), (0, Some(true), Some(pid_a as u64)), "{again}");
    // the hidden Studio's command line names its copy file
    let procs = gate::runner::list_processes_named(&fake_name()).unwrap();
    let line = &procs.iter().find(|(p, _)| *p == pid_a).unwrap().1;
    assert!(line.contains("gate-a.rbxl"), "{line}");

    let (code, v) = serve.gate(&["copy", "list"]);
    assert_eq!(code, 0);
    let a = copy(&v, "a");
    assert_eq!((a["state"].as_str(), a["pid"].as_u64()), (Some("booting"), Some(pid_a as u64)), "{v}");
    assert!(a["ramMb"].as_u64().unwrap() >= 1 && a["idleSecs"].is_u64() && a["processes"].as_u64() == Some(1), "{a}");
    assert_eq!((v["budget"]["studios"].as_u64(), v["budget"]["maxStudios"].as_u64()), (Some(1), Some(2)), "{v}");
    assert!(v["budget"]["freeRamMb"].as_u64().unwrap() > 0);
    assert_eq!(c.get("a").unwrap().unwrap().state, CopyState::Booting, "the registry follows");

    let (code, st) = serve.gate(&["status"]);
    assert_eq!(code, 0);
    assert_eq!(st["copies"].as_array().unwrap().len(), 3, "{st}");
    assert_eq!(st["budget"]["studios"], 1);

    // a second slot, then the budget says no (and --wait gives up after its time)
    let (code, v) = serve.gate(&["studio", "up", "serve-b"]);
    assert_eq!(code, 0, "{v}");
    let b_w = Watch::new(v["pid"].as_u64().unwrap() as u32);
    let (code, v) = serve.gate(&["studio", "up", "c"]);
    assert_eq!(code, 1);
    assert!(v["error"].as_str().unwrap().contains("no slot"), "{v}");
    let t = Instant::now();
    let (code, v) = serve.gate(&["studio", "up", "c", "--wait", "--wait-secs", "2"]);
    assert_eq!(code, 1, "{v}");
    assert!(t.elapsed() >= Duration::from_secs(2));
    // its place in line lapses a moment after the CLI gave up; until then a start without --wait is refused
    let lapsed = Instant::now() + Duration::from_secs(15).mul_f64(scale());
    loop {
        // Poll serve directly instead of spawning a CLI for every queue sample.
        let (code, v) = call(serve.port, "GET", "/gate/copies", Value::Null);
        assert_eq!(code, 200, "{v}");
        if v["queue"].as_array().unwrap_or_else(|| panic!("no queue in {v}")).is_empty() {
            break;
        }
        assert!(Instant::now() < lapsed, "a place nobody waits on stayed in line: {v}");
        std::thread::sleep(Duration::from_millis(100));
    }
    let (code, v) = serve.gate(&["studio", "up", "nope"]);
    assert_eq!(code, 1);
    assert!(v["error"].as_str().unwrap().contains("no copy nope"), "{v}");

    // down stops it and frees the slot; again is a no-op
    let (code, v) = serve.gate(&["studio", "down", "serve-b"]);
    assert_eq!((code, &v["stopped"]), (0, &Value::Bool(true)), "{v}");
    assert!(b_w.exited_within(Duration::from_secs(10).mul_f64(scale())));
    let (code, v) = serve.gate(&["studio", "down", "serve-b"]);
    assert_eq!((code, &v["stopped"]), (0, &Value::Bool(false)), "{v}");
    assert_eq!(c.get("serve-b").unwrap().unwrap().state, CopyState::Down);
    // a Studio gate didn't start holding the file (its lock file) is refused
    let lock = gate::copies::lock_file(&c.file("serve-b"));
    std::fs::write(&lock, b"").unwrap();
    // on a Mac the lock alone isn't enough: a Studio must really have the file
    let mut person = cfg!(target_os = "macos").then(|| stray(&c.file("serve-b")));
    let (code, v) = serve.gate(&["studio", "up", "serve-b"]);
    assert_eq!(code, 1);
    assert!(v["error"].as_str().unwrap().contains("another Studio"), "{v}");
    if let Some(p) = &mut person {
        let _ = p.kill();
        let _ = p.wait();
        let (code, v) = serve.gate(&["studio", "up", "serve-b"]);
        assert_eq!(code, 0, "a lock nobody holds blocked the copy: {v}");
        assert_eq!(serve.gate(&["studio", "down", "serve-b"]).0, 0);
    }
    let _ = std::fs::remove_file(&lock);

    // copy rm stops the Studio through serve, then deletes
    let (code, v) = serve.gate(&["copy", "rm", "a"]);
    assert_eq!((code, &v["removed"], &v["stoppedStudio"]), (0, &Value::Bool(true), &Value::Bool(true)), "{v}");
    assert!(a_w.exited_within(Duration::from_secs(10).mul_f64(scale())));
    assert!(!c.dir("a").exists());

    // copies die with serve
    let (code, v) = serve.gate(&["studio", "up", "c"]);
    assert_eq!(code, 0, "{v}");
    let c_w = Watch::new(v["pid"].as_u64().unwrap() as u32);
    // a second serve on another port (same home) runs no copies: it neither resets the
    // registry nor sweeps the first one's Studio, and its copy routes say where copies run
    let second = start_serve(&home);
    assert!(!c_w.exited_within(Duration::from_millis(500)), "a second serve swept the first one's copy Studio");
    assert_eq!(c.get("c").unwrap().unwrap().state, CopyState::Booting, "a second serve reset the registry");
    let (code, v) = second.gate(&["studio", "up", "c"]);
    assert_eq!(code, 1, "{v}");
    assert!(v["error"].as_str().unwrap().contains(&format!("another gate serve (127.0.0.1:{})", serve.port)), "{v}");
    drop(second);
    assert!(!c_w.exited_within(Duration::from_millis(300)), "stopping the second serve stopped the first one's copy");
    serve.child.kill().unwrap();
    let _ = serve.child.wait();
    assert!(c_w.exited_within(Duration::from_secs(10).mul_f64(scale())), "a copy Studio outlived serve");
    // without a serve every copy reads down, and studio up says to start one
    let (code, v) = serve.gate(&["copy", "list"]);
    assert_eq!((code, &v["serve"]), (0, &Value::Bool(false)), "{v}");
    assert_eq!(copy(&v, "c")["state"], "down");
    let (code, v) = serve.gate(&["studio", "up", "c"]);
    assert_eq!(code, 1);
    assert!(v["error"].as_str().unwrap().contains("no gate serve"), "{v}");
    assert!(ce.file.exists(), "the copy file stays");
    drop(serve);
    let _ = std::fs::remove_dir_all(&home);
}

/// The fake, for a supervisor in this test's own process: on a Mac the holder is the gate program.
fn supervised_fake() -> PathBuf {
    #[cfg(target_os = "macos")]
    gate::runner::set_holder_exe(env!("CARGO_BIN_EXE_gate"));
    fake_studio()
}

fn in_process(home: &Path, budget: Budget, free: Arc<AtomicU64>) -> Studios {
    let free_ram: gate::studios::FreeRam = Arc::new(move || Ok(free.load(Ordering::Relaxed)));
    let mut cfg = Config::new(budget, free_ram);
    cfg.exe = Some(supervised_fake());
    cfg.desktop = TEST_DESKTOP.into();
    Studios::new(Copies::new(home), cfg)
}

#[test]
fn watchdog_stops_idle_copies_when_ram_runs_low_and_admission_counts_ram() {
    let home = tmp("watchdog").join(".gate");
    let c = Copies::new(&home);
    register(&c, "w", None);
    let free = Arc::new(AtomicU64::new(64 * 1024));
    let budget = Budget { idle_after_secs: 0, ..Budget::default() };
    let st = in_process(&home, budget, free.clone());

    let (code, v) = st.up("w");
    assert_eq!(code, 200, "{v}");
    let w = Watch::new(v["pid"].as_u64().unwrap() as u32);
    // plenty of RAM: nothing happens
    st.tick();
    assert!(!w.exited_within(Duration::from_millis(200)));
    // the plugin hook flips it to up
    assert!(st.copy_began("w"));
    assert!(!st.copy_began("unknown"));
    assert_eq!(st.list().1["copies"][0]["state"], "up");
    assert_eq!(c.get("w").unwrap().unwrap().state, CopyState::Up);

    // below the floor: the idle copy is stopped, with the reason kept
    free.store(1024, Ordering::Relaxed);
    st.tick();
    assert!(w.exited_within(Duration::from_secs(10).mul_f64(scale())), "the watchdog stopped it");
    let (_, list) = st.list();
    assert_eq!(list["copies"][0]["state"], "down");
    assert!(list["copies"][0]["lastKill"].as_str().unwrap().contains("low RAM"), "{list}");
    assert!(list["lastWatchdog"]["plan"]["stops"].as_array().unwrap().len() == 1, "{list}");

    // admission: not enough RAM after a launch is a retryable refusal
    let (code, v) = st.up("w");
    assert_eq!(code, 409, "{v}");
    assert_eq!(v["retry"], true);
    assert!(v["error"].as_str().unwrap().contains("not enough free RAM"), "{v}");
    free.store(64 * 1024, Ordering::Relaxed);
    let (code, v) = st.up("w");
    assert_eq!(code, 200, "{v}");
    let w2 = Watch::new(v["pid"].as_u64().unwrap() as u32);
    // a Studio that exits by itself (here: killed from outside) is noticed
    common::kill(v["pid"].as_u64().unwrap() as u32);
    assert!(w2.exited_within(Duration::from_secs(10).mul_f64(scale())));
    let (_, list) = st.list();
    assert_eq!(list["copies"][0]["state"], "down", "{list}");
    assert!(list["copies"][0]["lastKill"].as_str().unwrap().contains("exited by itself"), "{list}");
    assert_eq!(list["budget"]["studios"], 0);
    drop(st);
    let _ = std::fs::remove_dir_all(home.parent().unwrap());
}

/// A copy adopted from a handover is the watchdog's like any other: under low RAM the new
/// supervisor stops it (its job came back with kill-on-close).
#[test]
fn the_watchdog_stops_an_adopted_copy_when_ram_runs_low() {
    let home = tmp("adopt-watchdog").join(".gate");
    let c = Copies::new(&home);
    let e = register(&c, "aw", None);
    std::fs::write(format!("{}.fake-args", e.file.display()), "--sleep-ms\n600000\n").unwrap();
    let free = Arc::new(AtomicU64::new(64 * 1024));
    let budget = Budget { idle_after_secs: 0, ..Budget::default() };
    let first = in_process(&home, budget, free.clone());
    let (code, v) = first.up("aw");
    assert_eq!(code, 200, "{v}");
    let w = Watch::new(v["pid"].as_u64().unwrap() as u32);
    assert!(first.copy_began("aw"));
    let v = first.hand_over().unwrap();
    assert_eq!(v["handedOver"], json!(["aw"]), "{v}");
    // a start after the handover is refused (serve exits next), retryable
    let (code, v) = first.up("aw");
    assert_eq!((code, &v["retry"]), (409, &json!(true)), "{v}");
    drop(first);
    assert!(!w.exited_within(Duration::from_millis(500)), "the copy died with the old supervisor");

    let second = in_process(&home, budget, free.clone());
    let adopted = second.adopt_handover();
    assert_eq!(adopted.first().map(|a| &a["adopted"]), Some(&json!(true)), "{adopted:?}");
    // this serve has no own Studio folder (a stand-in Studio): it mutes nothing and says so
    let aw = second.list().1["copies"].as_array().unwrap().iter().find(|c| c["id"] == "aw").unwrap().clone();
    assert_eq!(aw["sound"], "notMuted", "{aw}");
    second.tick();
    assert!(!w.exited_within(Duration::from_millis(200)), "plenty of RAM: nothing happens");
    free.store(1024, Ordering::Relaxed);
    second.tick();
    assert!(w.exited_within(Duration::from_secs(10).mul_f64(scale())), "the watchdog didn't stop the adopted copy");
    assert!(second.list().1["copies"][0]["lastKill"].as_str().unwrap().contains("low RAM"));
    drop(second);
    let _ = std::fs::remove_dir_all(home.parent().unwrap());
}

/// Activity keeps a copy from idling: under low RAM the watchdog stops the copy nobody uses and
/// keeps one that is playing, one that was just edited, and one running a multiplayer test (a
/// second Studio process in its job), whose test processes go instead.
#[test]
fn watchdog_never_counts_a_playing_edited_or_testing_copy_as_idle() {
    // on a Mac gate doesn't track a multiplayer test's Studios: its copy just counts as idle
    let mac = cfg!(target_os = "macos");
    let home = tmp("activity").join(".gate");
    let c = Copies::new(&home);
    register(&c, "play", None);
    register(&c, "idle", None);
    let test = register(&c, "test", None);
    let gc_report = home.join("gc.txt");
    std::fs::write(PathBuf::from(format!("{}.fake-args", test.file.display())), format!("--grandchild\n{}\n", gc_report.display())).unwrap();
    let free = Arc::new(AtomicU64::new(64 * 1024));
    let budget = Budget { idle_after_secs: 1, ..Budget::default() };
    let st = in_process(&home, budget, free.clone());
    let mut watch = std::collections::HashMap::new();
    let ids: &[&str] = if mac { &["play", "idle"] } else { &["play", "idle", "test"] };
    for id in ids.iter().copied() {
        let (code, v) = st.up(id);
        assert_eq!(code, 200, "{v}");
        let booting = st.list().1["copies"].as_array().unwrap().iter().find(|c| c["id"] == id).unwrap().clone();
        assert!(booting["cpuCapPercent"].is_null() && booting["cpuWeight"].is_null(), "Studio boots unrestricted: {booting}");
        assert!(st.copy_began(id));
        watch.insert(id, Watch::new(v["pid"].as_u64().unwrap() as u32));
    }
    let gc = (!mac).then(|| {
        let mut pid = None;
        until("the test copy's child reported its pid", || {
            pid = std::fs::read_to_string(&gc_report).ok().and_then(|r| r.lines().find_map(|l| l.strip_prefix("pid=")?.trim().parse().ok()));
            pid.is_some()
        });
        Watch::new(pid.unwrap())
    });

    let idle = |id: &str| copy_row(&st, id)["idleSecs"].as_u64().is_some_and(|secs| secs >= 1);
    until("all copies reached the idle threshold", || ids.iter().all(|id| idle(id)));
    let play_started = Instant::now();
    assert!(st.playing("play", gate::studios::PLAY_FROM_TEST_SERVER));
    assert!(!st.playing("unknown", gate::studios::PLAY_FROM_TEST_SERVER));
    free.store(1024, Ordering::Relaxed);
    st.tick();
    assert!(watch["idle"].exited_within(Duration::from_secs(10).mul_f64(scale())), "the idle copy is stopped");
    assert!(gc.is_none_or(|g| g.exited_within(Duration::from_secs(10).mul_f64(scale()))), "the test's extra process is killed instead of its Studio");
    assert!(!watch["play"].exited_within(Duration::from_millis(200)), "the playing copy lives");
    assert!(mac || !watch["test"].exited_within(Duration::from_millis(1)), "the testing copy's Studio lives");
    let (_, list) = st.list();
    let copy = |id: &str| list["copies"].as_array().unwrap().iter().find(|c| c["id"] == id).unwrap().clone();
    assert_eq!(copy("idle")["state"], "down", "{list}");
    let p = copy("play");
    assert_eq!((p["playing"].as_bool(), p["lastActivity"].as_str()), (Some(true), Some("play (test server)")), "{p}");
    assert!(p["idleSecs"].as_u64().unwrap() <= play_started.elapsed().as_secs(), "play reset the idle clock: {p}");
    let t = copy(if mac { "play" } else { "test" });
    assert!(mac || (t["testProcesses"].as_u64(), t["lastActivity"].as_str()) == (Some(1), Some("multiplayer test")), "{t}");
    assert_eq!(
        (&t["cpuWeight"], &t["cpuCapPercent"]),
        (&if cfg!(windows) { json!(1) } else { Value::Null }, &Value::Null),
        "the default weight, and no hard cap, is on the job: {t}"
    );
    assert!(t["cpuSecs"].is_number(), "{t}");
    st.play_ended("play");
    assert_eq!(st.list().1["copies"].as_array().unwrap().iter().find(|c| c["id"] == "play").unwrap()["playing"], false);

    // An edit counts the same: now the edited copy stays and the formerly playing one goes.
    free.store(64 * 1024, Ordering::Relaxed);
    st.down("test");
    until("the former play is idle", || idle("play"));
    st.touch("idle", "edit"); // down: nothing to touch, no panic
    let (code, v) = st.up("idle");
    assert_eq!(code, 200, "{v}");
    let edited = Watch::new(v["pid"].as_u64().unwrap() as u32);
    assert!(st.copy_began("idle"));
    until("the restarted copy is idle before editing", || idle("idle"));
    st.touch("idle", "edit");
    free.store(1024, Ordering::Relaxed);
    st.tick();
    assert!(watch["play"].exited_within(Duration::from_secs(10).mul_f64(scale())), "the copy that stopped playing is idle now");
    assert!(!edited.exited_within(Duration::from_millis(200)), "the edited copy lives");
    let (_, list) = st.list();
    let e = list["copies"].as_array().unwrap().iter().find(|c| c["id"] == "idle").unwrap().clone();
    assert_eq!((e["state"].as_str(), e["lastActivity"].as_str()), (Some("up"), Some("edit")), "{e}");
    drop(st);
    let _ = std::fs::remove_dir_all(home.parent().unwrap());
}

/// The settings guard end to end: a copy's Studio that rewrites a settings file as it closes
/// gets it put back; a change the person's own Studio made while the copy ran is kept. Uses a
/// temporary folder for `%LOCALAPPDATA%\Roblox`, never the real one.
#[test]
fn copies_closing_never_change_the_persons_studio_settings() {
    let home = tmp("settings").join(".gate");
    let roblox = home.parent().unwrap().join("roblox");
    std::fs::create_dir_all(&roblox).unwrap();
    let settings = roblox.join("GlobalSettings_13.xml");
    let basic = roblox.join("GlobalBasicSettings_13_Studio.xml");
    std::fs::write(&settings, "<CameraNavigationModel>1</CameraNavigationModel>").unwrap();
    std::fs::write(&basic, "basic-mine").unwrap();
    let c = Copies::new(&home);
    let e = register(&c, "s", None);
    let fake_args = PathBuf::from(format!("{}.fake-args", e.file.display()));
    let free = Arc::new(AtomicU64::new(64 * 1024));
    let free_ram: gate::studios::FreeRam = Arc::new(move || Ok(free.load(Ordering::Relaxed)));
    let mut cfg = Config::new(Budget::default(), free_ram);
    cfg.exe = Some(supervised_fake());
    cfg.desktop = TEST_DESKTOP.into();
    cfg.roblox_dir = Some(roblox.clone());
    let st = Studios::new(Copies::new(&home), cfg);

    // 1. the copy closes by itself and writes its settings over the person's: put back
    std::fs::write(
        &fake_args,
        format!("--sleep-ms
800
--write-on-exit
{}
<CameraNavigationModel>0</CameraNavigationModel>
", settings.display()),
    )
    .unwrap();
    let (code, v) = st.up("s");
    assert_eq!(code, 200, "{v}");
    let w = Watch::new(v["pid"].as_u64().unwrap() as u32);
    assert!(w.exited_within(Duration::from_secs(10).mul_f64(scale())));
    assert_eq!(std::fs::read_to_string(&settings).unwrap(), "<CameraNavigationModel>0</CameraNavigationModel>", "the fake wrote");
    st.tick(); // notices the exit
    assert_eq!(std::fs::read_to_string(&settings).unwrap(), "<CameraNavigationModel>1</CameraNavigationModel>");
    assert_eq!(std::fs::read_to_string(&basic).unwrap(), "basic-mine");
    let (_, list) = st.list();
    let last = &list["settingsGuard"]["last"];
    assert_eq!((last[0]["file"].as_str(), last[0]["action"].as_str()), (Some("GlobalSettings_13.xml"), Some("restored")), "{list}");
    assert_eq!(list["settingsGuard"]["holding"], false, "{list}");
    assert!(list["copies"][0]["lastKill"].as_str().unwrap().contains("exited by itself"), "{list}");

    // 2. the person's own Studio saves a second before gate stops the copy: kept (a kill
    // writes nothing, so nothing near it is put back)
    std::fs::write(&fake_args, "").unwrap();
    let (code, v) = st.up("s");
    assert_eq!(code, 200, "{v}");
    std::fs::write(&basic, "basic-changed-by-the-person").unwrap();
    std::fs::File::options()
        .write(true)
        .open(&basic)
        .unwrap()
        .set_modified(std::time::SystemTime::now() - Duration::from_secs(1))
        .unwrap();
    let (_, v) = st.down("s");
    assert_eq!(v["stopped"], true, "{v}");
    assert_eq!(std::fs::read_to_string(&basic).unwrap(), "basic-changed-by-the-person");
    assert_eq!(std::fs::read_to_string(&settings).unwrap(), "<CameraNavigationModel>1</CameraNavigationModel>");
    let (_, list) = st.list();
    assert_eq!(list["settingsGuard"]["last"][1]["action"], "adopted", "{list}");

    drop(st);
    let _ = std::fs::remove_dir_all(home.parent().unwrap());
}

/// Studios still booting count as the RAM they will take: with free RAM for exactly one launch,
/// a second start waits (retry) while the first boots, and also once it is up but hasn't grown
/// to a Studio's size yet (12-05: admission only at start let Studios grow past the budget);
/// it goes once free RAM covers that growth too.
#[test]
fn a_booting_studio_holds_its_ram_for_admission() {
    let home = tmp("reserve").join(".gate");
    let c = Copies::new(&home);
    register(&c, "a", None);
    register(&c, "b", None);
    let budget = Budget::default();
    let free = Arc::new(AtomicU64::new(budget.min_free_after_launch_mb + budget.launch_estimate_mb));
    let mut st = in_process(&home, budget, free.clone());
    // the system saying memory is short refuses a start too (macOS), whatever is free
    st.cfg.pressure = Arc::new(|| true);
    let (code, v) = st.up("a");
    assert_eq!((code, v["retry"].as_bool(), v["waitingFor"].as_str()), (409, Some(true), Some("memory")), "{v}");
    assert!(v["error"].as_str().unwrap().contains("memory pressure"), "{v}");
    st.cfg.pressure = Arc::new(|| false);
    let (code, v) = st.up("a");
    assert_eq!(code, 200, "{v}");
    let (code, v) = st.up("b");
    assert_eq!((code, v["retry"].as_bool(), v["waitingFor"].as_str()), (409, Some(true), Some("memory")), "{v}");
    assert!(v["error"].as_str().unwrap().contains("still booting"), "{v}");
    assert!(st.copy_began("a"));
    let (code, v) = st.up("b");
    assert_eq!((code, v["waitingFor"].as_str()), (409, Some("memory")), "up but not grown yet: {v}");
    assert!(v["error"].as_str().unwrap().contains("will still grow"), "{v}");
    // and never when the RAM check is off (both 0)
    st.cfg.pressure = Arc::new(|| true);
    st.cfg.budget = Budget { min_free_after_launch_mb: 0, launch_estimate_mb: 0, ..budget };
    let (code, v) = st.up("b");
    assert_eq!(code, 200, "{v}");
    st.down("b");
    st.cfg.pressure = Arc::new(|| false);
    st.cfg.budget = budget;
    free.fetch_add(budget.launch_estimate_mb, Ordering::Relaxed);
    let (code, v) = st.up("b");
    assert_eq!(code, 200, "{v}");
    drop(st);
    let _ = std::fs::remove_dir_all(home.parent().unwrap());
}

/// Admission sizes a Studio from the ones running (their working sets), not a fixed estimate:
/// a copy whose Studio holds 200 MB makes the next start need 200 MB plus the headroom, the
/// refusal says it waits for memory with the numbers, and `budget` shows the measurement and how
/// many more fit; the start goes once free RAM covers it.
#[test]
fn studio_up_waits_for_memory_measured_from_running_studios() {
    let home = tmp("measured").join(".gate");
    let c = Copies::new(&home);
    let a = register(&c, "a", None);
    register(&c, "b", None);
    let report = home.join("a-report.txt");
    std::fs::write(format!("{}.fake-args", a.file.display()), format!("--alloc-mb\n200\n--report\n{}\n", report.display())).unwrap();
    let budget = Budget { launch_estimate_mb: 1, min_free_after_launch_mb: 1000, max_studios: 5, ..Budget::default() };
    let free = Arc::new(AtomicU64::new(64 * 1024));
    let st = in_process(&home, budget, free.clone());
    let (code, v) = st.up("a");
    assert_eq!(code, 200, "{v}");
    let t = Instant::now();
    while !std::fs::read_to_string(&report).is_ok_and(|r| r.contains("alloc=")) {
        assert!(t.elapsed() < Duration::from_secs(20).mul_f64(scale()), "the fake never allocated");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(std::fs::read_to_string(&report).unwrap().contains("alloc=ok"), "the allocation was refused");
    assert!(st.copy_began("a"));
    let b = st.budget();
    let per = b["perStudioMb"].as_u64().unwrap();
    assert!(per >= 200 && b["measuredMb"].as_u64() == Some(per), "measured from the running Studio: {b}");
    // free RAM for the headroom and half a Studio: wait for memory, with the numbers
    free.store(1000 + per / 2, Ordering::Relaxed);
    let b = st.budget();
    assert_eq!((b["fits"].as_u64(), b["fitsTests"].as_u64()), (Some(0), Some(0)), "{b}");
    let (code, v) = st.up("b");
    assert_eq!((code, v["retry"].as_bool(), v["waitingFor"].as_str()), (409, Some(true), Some("memory")), "{v}");
    let e = v["error"].as_str().unwrap();
    assert!(e.contains("not enough free RAM") && e.contains("biggest running Studio") && e.contains("--wait"), "{e}");
    assert_eq!(v["room"]["perStudioMb"].as_u64(), Some(per), "{v}");
    // room for one: it goes (`maxStudios` 5 is only the ceiling)
    free.store(1000 + per + per / 2, Ordering::Relaxed);
    assert_eq!(st.budget()["fits"].as_u64(), Some(1));
    let (code, v) = st.up("b");
    assert_eq!(code, 200, "{v}");
    drop(st);
    let _ = std::fs::remove_dir_all(home.parent().unwrap());
}

/// The 12-05 incident in small: every copy in use and two `gate test` Studios up while free RAM
/// falls. Below the soft floor nothing may go (and serve says so loudly, once a minute, not
/// every pass); below the hard floor the test Studios go, newest first, the copy in use never;
/// RAM back above the floor is said too.
#[test]
fn below_the_hard_floor_the_newest_test_studio_goes_and_serve_warns() {
    let home = tmp("hardfloor").join(".gate");
    let c = Copies::new(&home);
    register(&c, "busy", None);
    for id in ["test-1", "test-2"] {
        let e = register(&c, id, None);
        c.update(move |reg| {
            reg.copies.iter_mut().find(|x| x.id == e.id).unwrap().extra.insert("kind".into(), json!("test"));
            Ok(())
        })
        .unwrap();
    }
    let free = Arc::new(AtomicU64::new(64 * 1024));
    let budget = Budget { idle_after_secs: 3600, ..Budget::default() };
    let st = in_process(&home, budget, free.clone());
    let mut watch = std::collections::HashMap::new();
    for id in ["busy", "test-1", "test-2"] {
        let (code, v) = st.up(id);
        assert_eq!(code, 200, "{v}");
        assert!(st.copy_began(id));
        watch.insert(id, Watch::new(v["pid"].as_u64().unwrap() as u32));
    }
    assert_eq!((st.budget()["studios"].as_u64(), st.budget()["testStudios"].as_u64()), (Some(1), Some(2)));
    let warnings = |st: &Studios| st.events.since(0).0.into_iter().filter(|e| e.level == "warn" && e.text.contains("RAM")).map(|e| e.text).collect::<Vec<_>>();

    // below the soft floor (6 GB), above the hard one (4 GB): all in use, nothing stopped, a warning
    free.store(5000, Ordering::Relaxed);
    st.tick();
    st.tick();
    let w = warnings(&st);
    assert_eq!(w.len(), 1, "warned once, not every pass: {w:?}");
    assert!(w[0].contains("RAM LOW") && w[0].contains("gate studio down"), "{w:?}");
    // and where agents look: gate copy list / gate status carry it while it lasts
    let alarm = st.budget()["ramAlarm"].clone();
    assert_eq!((alarm["level"].as_str(), alarm["freeRamMb"].as_u64()), (Some("low"), Some(5000)), "{alarm}");
    assert!(alarm["message"].as_str().unwrap().starts_with("RAM LOW") && alarm["since"].is_string(), "{alarm}");
    free.store(4800, Ordering::Relaxed);
    st.tick();
    let a2 = st.list().1["budget"]["ramAlarm"].clone();
    assert_eq!((a2["freeRamMb"].as_u64(), &a2["since"]), (Some(4800), &alarm["since"]), "numbers follow, since stays: {a2}");
    assert_eq!(warnings(&st).len(), 1, "still said once");
    for id in ["busy", "test-1", "test-2"] {
        assert!(!watch[id].exited_within(Duration::from_millis(1)), "{id} was stopped above the hard floor");
    }

    // below the hard floor: the test Studios go, newest first; the copy in use stays
    free.store(1024, Ordering::Relaxed);
    st.tick();
    assert!(watch["test-2"].exited_within(Duration::from_secs(10).mul_f64(scale())), "the newest test Studio lives");
    assert!(watch["test-1"].exited_within(Duration::from_secs(10).mul_f64(scale())), "the older test Studio lives");
    assert!(!watch["busy"].exited_within(Duration::from_millis(200)), "a copy in use was stopped");
    let (_, list) = st.list();
    let stops: Vec<&str> = list["lastWatchdog"]["plan"]["stops"].as_array().unwrap().iter().map(|s| s["id"].as_str().unwrap()).collect();
    assert_eq!(stops, ["test-2", "test-1"], "{list}");
    assert_eq!(list["lastWatchdog"]["plan"]["critical"], true, "{list}");
    let t2 = list["copies"].as_array().unwrap().iter().find(|c| c["id"] == "test-2").unwrap().clone();
    assert!(t2["lastKill"].as_str().unwrap().contains("hard floor"), "{t2}");
    // nothing left to stop: still critical, so serve said so loudly (a new level, not the 60 s repeat)
    let w = warnings(&st);
    assert!(w.iter().any(|t| t.contains("RAM CRITICALLY LOW")), "{w:?}");
    assert_eq!(st.budget()["ramAlarm"]["level"], "critical");
    // hovering at the hard floor: the level follows, the warning doesn't repeat each dip
    free.store(5000, Ordering::Relaxed);
    st.tick();
    assert_eq!(st.budget()["ramAlarm"]["level"], "low");
    free.store(1024, Ordering::Relaxed);
    st.tick();
    assert_eq!(st.budget()["ramAlarm"]["level"], "critical");
    let critical = warnings(&st).iter().filter(|t| t.contains("RAM CRITICALLY LOW")).count();
    assert_eq!(critical, 1, "warned once more per dip: {:?}", warnings(&st));

    // RAM back: said once
    free.store(64 * 1024, Ordering::Relaxed);
    st.tick();
    let back = st.events.since(0).0.into_iter().filter(|e| e.text.contains("RAM back above")).count();
    assert_eq!(back, 1);
    assert!(st.budget()["ramAlarm"].is_null());
    drop(st);
    let _ = std::fs::remove_dir_all(home.parent().unwrap());
}

/// `gate studio up --wait` queues on memory, not just slots, and says so: with a headroom no PC
/// has, it prints what it waits for (memory, with the numbers) and gives up after --wait-secs
/// with the same reason; `gate copy list` shows the memory line (room for 0 more).
#[test]
fn studio_up_wait_says_it_waits_for_memory() {
    let home = tmp("waitmem");
    let dot = home.join(".gate");
    let c = Copies::new(&dot);
    register(&c, "m", None);
    std::fs::write(dot.join("budget.json"), r#"{"minFreeAfterLaunchMb": 1000000000}"#).unwrap();
    let serve = start_serve(&home);
    let gate = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_gate"))
            .args(args)
            .args(["--port", &serve.port.to_string()])
            .current_dir(&home)
            .env("USERPROFILE", &home)
            .env("HOME", &home)
            .env("GATE_TIME_SCALE", scale().to_string())
            .env_remove("ROBLOX_API_KEY")
            .output()
            .unwrap()
    };
    let t = Instant::now();
    let out = gate(&["studio", "up", "m", "--wait", "--wait-secs", "3"]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert!(t.elapsed() >= Duration::from_secs(3), "gave up before --wait-secs: {err}");
    assert_eq!(err.matches("waiting for memory: not enough free RAM").count(), 1, "said once: {err}");
    assert!(err.contains("1000000000 MB free"), "{err}");
    let out = gate(&["copy", "list"]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("of 3 copy Studios running (the ceiling)") && text.contains("room for 0 more copy Studios now"), "{text}");
    let (code, v) = serve.gate(&["copy", "list"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["budget"]["fits"].as_u64(), Some(0), "{v}");
    assert_eq!(v["budget"]["hardFloorMb"].as_u64(), Some(gate::runner::default_budget().hard_floor_mb), "{v}");
    drop(serve);
    let _ = std::fs::remove_dir_all(&home);
}

/// `gate studio up --wait` against an in-process serve whose free RAM the test sets: it waits
/// for the slot, says when the reason turns to memory, and starts once memory frees.
#[test]
fn studio_up_wait_starts_once_memory_frees() {
    use std::io::BufRead;
    let home = tmp("waitfree");
    let dot = home.join(".gate");
    let c = Copies::new(&dot);
    register(&c, "a", None);
    register(&c, "b", None);
    let free = Arc::new(AtomicU64::new(64 * 1024));
    // floors at 0: the watchdog stays out of it (an idle copy under a floor would go)
    let budget = Budget { max_studios: 1, launch_estimate_mb: 100, min_free_after_launch_mb: 1000, watchdog_floor_mb: 0, hard_floor_mb: 0, ..Budget::default() };
    let st = Arc::new(in_process(&dot, budget, free.clone()));
    gate::set_time_scale(scale());
    let mut g = gate::server::Gate::new(None, vec![], vec![], Duration::from_millis(100), false);
    g.studios = Some(st.clone());
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let port = server.server_addr().to_ip().unwrap().port();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let s2 = stop.clone();
    let serving = std::thread::spawn(move || gate::server::serve(server, Arc::new(std::sync::Mutex::new(g)), s2));

    let (code, v) = st.up("a");
    assert_eq!(code, 200, "{v}");
    free.store(500, Ordering::Relaxed);
    let mut child = Command::new(env!("CARGO_BIN_EXE_gate"))
        .args(["studio", "up", "b", "--wait", "--wait-secs", "600", "--port", &port.to_string()])
        .current_dir(&home)
        .env("USERPROFILE", &home)
        .env("HOME", &home)
        .env("GATE_TIME_SCALE", scale().to_string())
        .env_remove("ROBLOX_API_KEY")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let stderr = child.stderr.take().unwrap();
    std::thread::spawn(move || {
        for line in std::io::BufReader::new(stderr).lines().map_while(Result::ok) {
            let _ = tx.send(line);
        }
    });
    let patience = Duration::from_secs(30).mul_f64(scale());
    let line = rx.recv_timeout(patience).expect("never said what it waits for");
    assert!(line.starts_with("waiting for slot: no slot for another copy Studio"), "{line}");
    // the slot frees, memory is still short: it says the new reason
    let (code, v) = st.down("a");
    assert_eq!(code, 200, "{v}");
    let line = rx.recv_timeout(patience).expect("never said it waits for memory");
    assert!(line.starts_with("waiting for memory: not enough free RAM") && line.contains("500 MB free"), "{line}");
    // memory frees: it starts
    free.store(64 * 1024, Ordering::Relaxed);
    let t = Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait().unwrap() {
            break s;
        }
        assert!(t.elapsed() < patience, "--wait never started the Studio once memory freed");
        std::thread::sleep(Duration::from_millis(50));
    };
    let mut out = String::new();
    std::io::Read::read_to_string(&mut child.stdout.take().unwrap(), &mut out).unwrap();
    assert_eq!(status.code(), Some(0), "{out}");
    assert!(out.contains("Copy b's Studio started hidden"), "{out}");
    assert!(st.budget()["studios"] == 1, "{}", st.budget());
    stop.store(true, Ordering::SeqCst);
    serving.join().unwrap();
    drop(st);
    let _ = std::fs::remove_dir_all(&home);
}

/// A boot timeout kills the Studio and starts it once more in the same step (the first start of
/// a newly updated Studio can load plugins for longer than the timeout; the retry boots in
/// seconds, live W4a test 12-04): the copy never looks down in between, and a plugin that begins
/// then makes it up. A second timeout is final, with the log since the first launch.
#[test]
fn a_boot_timeout_retries_the_boot_once() {
    let home = tmp("bootretry").join(".gate");
    let logs = home.join("logs");
    std::fs::create_dir_all(&logs).unwrap();
    let c = Copies::new(&home);
    // Recovery leaves files alone if another test has a copy of the same name open.
    let slow = format!("slow-{}", std::process::id());
    register(&c, &slow, None);
    register(&c, "dead", None);
    let free_ram: gate::studios::FreeRam = Arc::new(|| Ok(64 * 1024));
    let mut cfg = Config::new(Budget::default(), free_ram);
    cfg.exe = Some(supervised_fake());
    cfg.desktop = TEST_DESKTOP.into();
    cfg.boot_timeout = Duration::from_millis(600);
    cfg.log_dir = Some(logs.clone());
    let saves = home.join("AutoSaves");
    std::fs::create_dir_all(&saves).unwrap();
    let mut copies = Copies::new(&home);
    copies.autosaves = Some(saves.clone());
    std::fs::copy(copies.file(&slow), saves.join(format!("gate-{slow}_AutoRecovery_0.rbxl"))).unwrap();
    let st = Studios::new(copies, cfg);
    let state = |id: &str| st.list().1["copies"].as_array().unwrap().iter().find(|c| c["id"] == id).unwrap().clone();

    // slow: times out once, is started again (new pid, still booting), then its plugin begins
    let (code, v) = st.up(&slow);
    assert_eq!(code, 200, "{v}");
    let first = Watch::new(v["pid"].as_u64().unwrap() as u32);
    let first_pid = v["pid"].as_u64().unwrap();
    std::fs::write(logs.join("studio_slow.log"), "loading plugins\n").unwrap();
    until("slow copy restarted", || {
        st.tick();
        state(&slow)["pid"].as_u64() != Some(first_pid)
    });
    assert!(first.exited_within(Duration::from_secs(10).mul_f64(scale())), "the first Studio wasn't killed");
    let s = state(&slow);
    assert_eq!(s["state"], "booting", "{s}");
    assert_ne!(s["pid"].as_u64(), Some(first_pid), "{s}");
    assert_eq!(st.hold(&slow), gate::studios::Hold::Booting);
    assert!(s["lastKill"].as_str().unwrap().starts_with("boot timeout:") && s["lastKill"].as_str().unwrap().contains("started Studio once more after this boot timeout: start 2"), "{s}");
    assert!(s["lastKill"].as_str().unwrap().contains(&home.join("recovery-moved").display().to_string()), "where the first Studio's auto-recovery files are: {s}");
    let second = Watch::new(s["pid"].as_u64().unwrap() as u32);
    assert!(st.copy_began(&slow));
    assert_eq!(state(&slow)["state"], "up");
    // up now: no more boot timeouts for it
    std::thread::sleep(Duration::from_millis(700));
    st.tick();
    assert!(!second.exited_within(Duration::from_millis(100)), "an up copy was killed");

    // dead: its plugin never begins, so the retry times out too and the copy goes down for good
    let (code, v) = st.up("dead");
    assert_eq!(code, 200, "{v}");
    std::fs::write(logs.join("studio_dead.log"), "sign-in dialog is up\n").unwrap();
    until("dead copy restarted", || {
        st.tick();
        state("dead")["pid"] != v["pid"]
    });
    let retry = state("dead");
    assert_eq!(retry["state"], "booting", "{retry}");
    let retry_w = Watch::new(retry["pid"].as_u64().unwrap() as u32);
    until("second timeout stopped the retry", || {
        st.tick();
        state("dead")["state"] == "down"
    });
    assert!(retry_w.exited_within(Duration::from_secs(10).mul_f64(scale())), "the retry wasn't killed");
    st.tick();
    let d = state("dead");
    assert_eq!(d["state"], "down", "{d}");
    let k = d["lastKill"].as_str().unwrap();
    // the log written before the retry started still reaches the message
    assert!(k.contains("boot timeout") && k.contains("twice") && k.contains("sign-in dialog is up"), "{k}");
    assert!(!k.contains("three times"), "a copy started from the normal folder gets the one retry: {k}");

    let (events, _) = st.events.since(0);
    let texts: Vec<&str> = events.iter().map(|e| e.text.as_str()).collect();
    // no own Studio folder in this serve: the one retry, said plainly which start it is
    for part in [
        format!("copy {slow}: boot timeout after 0.6 s (start 1); starting it once more (start 2)").as_str(),
        &format!("copy {slow}: Studio starting again (boot retry, start 2)"),
        "copy dead: boot timeout after 0.6 s (start 1); starting it once more (start 2)",
    ] {
        assert!(texts.iter().any(|t| t.contains(part)), "no event {part:?} in {texts:#?}");
    }
    assert_eq!(texts.iter().filter(|t| t.contains("copy dead: boot timeout after")).count(), 1, "{texts:#?}");
    st.stop_all();
    drop(st);
    let _ = std::fs::remove_dir_all(home.parent().unwrap());
}

/// Writes the log of a Studio started on `file` the way Studio does (made-up lines): its command
/// line, then `lines`.
#[cfg(windows)]
fn studio_log(logs: &Path, name: &str, file: &Path, lines: &[&str]) {
    let head = format!("terms\nCommand line:\nC:\\x\\RobloxStudioBeta.exe {}\n\n", file.display());
    let stamp = gate::auth::iso(gate::auth::now() + 1); // whole seconds: never before the launch
    let text: String = lines.iter().map(|l| format!("{stamp},1.0,aa,6,Info {l}\n")).collect();
    std::fs::write(logs.join(format!("{name}_Studio_x_last.log")), head + &text).unwrap();
}

#[cfg(windows)]
const STARTING: [&str; 2] = ["[FLog::StudioTimingLog] Authenticated : NO", "[FLog::LoginController] LoginController::login with category 'Local'"];
#[cfg(windows)]
const SIGN_IN_PAGE: &str = "[FLog::QuickSignInUtil] Starting awaitQuickSignIn via polling: code=MADEUP";
#[cfg(windows)]
const SIGNED_IN: &str = "[FLog::StudioKeyEvents] login [end][success]";

/// Two copies boot at once, one at the sign-in page: only that one is stopped, with no retry;
/// serve then starts no Studio and says why, until the person's own Studio shows a sign-in. The
/// other's slow boot is retried as ever after that.
#[cfg(windows)]
#[test]
fn a_signed_out_studio_is_stopped_once_and_remembered_until_a_sign_in() {
    let home = tmp("signedout").join(".gate");
    let logs = home.join("logs");
    std::fs::create_dir_all(&logs).unwrap();
    let c = Copies::new(&home);
    let [out, late, next] = ["out", "late", "next"].map(|id| register(&c, id, None).file);
    let free_ram: gate::studios::FreeRam = Arc::new(|| Ok(64 * 1024));
    let mut cfg = Config::new(Budget::default(), free_ram);
    cfg.exe = Some(supervised_fake());
    cfg.desktop = TEST_DESKTOP.into();
    cfg.boot_timeout = Duration::from_secs(8);
    cfg.log_dir = Some(logs.clone());
    let st = Studios::new(Copies::new(&home), cfg);
    let state = |id: &str| st.list().1["copies"].as_array().unwrap().iter().find(|c| c["id"] == id).unwrap().clone();

    let (code, v) = st.up("out");
    assert_eq!((code, &v["signIn"]), (200, &json!("checking")), "{v}");
    let w = Watch::new(v["pid"].as_u64().unwrap() as u32);
    let (code, v) = st.up("late");
    let late_began = Instant::now(); // its boot timeout counts from its own start
    assert_eq!(code, 200, "{v}");
    let late_pid = v["pid"].clone();
    // both starting: nothing to see yet
    studio_log(&logs, "1", &out, &STARTING);
    studio_log(&logs, "2", &late, &STARTING);
    st.tick();
    assert_eq!((&state("out")["state"], &state("late")["state"]), (&json!("booting"), &json!("booting")));
    studio_log(&logs, "1", &out, &[STARTING[0], STARTING[1], SIGN_IN_PAGE]);
    // the newest log is the other's
    studio_log(&logs, "2", &late, &STARTING);
    st.tick();
    assert!(w.exited_within(Duration::from_secs(10).mul_f64(scale())), "the signed-out Studio wasn't stopped");
    let o = state("out");
    assert_eq!(o["state"], "down", "{o}");
    let k = o["lastKill"].as_str().unwrap();
    assert!(k.starts_with("Studio is signed out: sign in to Roblox Studio on this PC") && !k.contains("MADEUP") && !k.contains("boot timeout"), "{k}");
    let s = state("late");
    assert_eq!((&s["state"], &s["pid"]), (&json!("booting"), &late_pid), "a Studio still booting was stopped for another's sign-in page: {s}");

    // remembered: no start, at once, and nothing to wait for
    let (code, v) = st.up("next");
    assert_eq!((code, &v["signedOut"]), (409, &json!(true)), "{v}");
    let e = v["error"].as_str().unwrap();
    assert!(e.starts_with(gate::studios::SIGNED_OUT) && e.contains("--force"), "{e}");
    assert!(v["retry"].is_null(), "{v}");
    let list = st.list().1;
    assert!(list["signedOut"]["message"].as_str().unwrap().starts_with(gate::studios::SIGNED_OUT) && list["signedOut"]["copy"] == "out", "{list}");

    // the person signs in, in a Studio of their own
    studio_log(&logs, "3", Path::new(""), &[STARTING[0], SIGN_IN_PAGE, SIGNED_IN]);
    let (code, v) = st.up("next");
    assert_eq!(code, 200, "{v}");
    assert!(st.list().1["signedOut"].is_null());
    let o = state("out");
    assert!(o["lastKill"].as_str().unwrap().contains("signed in now: start it again") && !o.to_string().contains(gate::studios::SIGNED_OUT), "{o}");
    studio_log(&logs, "4", &next, &[STARTING[0], STARTING[1], SIGNED_IN]);
    st.tick();
    assert_eq!(state("next")["signIn"], "signedIn");

    // late is only slow: killed at its boot timeout and started once more
    std::thread::sleep(Duration::from_secs(8).saturating_sub(late_began.elapsed()) + Duration::from_millis(200));
    st.copy_began("next");
    st.tick();
    let s = state("late");
    assert_eq!(s["state"], "booting", "{s}");
    assert_ne!(s["pid"], late_pid, "{s}");
    assert!(s["lastKill"].as_str().unwrap().contains("started Studio once more after this boot timeout: start 2"), "{s}");

    let (events, _) = st.events.since(0);
    let texts: Vec<&str> = events.iter().map(|e| e.text.as_str()).collect();
    assert_eq!(texts.iter().filter(|t| t.contains("copy out: Studio starting")).count(), 1, "{texts:#?}");
    assert!(texts.iter().any(|t| t.contains("signed in again")) && !texts.iter().any(|t| t.contains("MADEUP")), "{texts:#?}");
    st.stop_all();
    drop(st);
    let _ = std::fs::remove_dir_all(home.parent().unwrap());
}

/// With no sign-in to be seen in any log, gate still never refuses for good: `force` starts a
/// Studio at once, and after `sign_in_probe` one start is let through; a copy that then connects
/// ends it. A start that is signed out too isn't retried, nor is one that times out meanwhile.
#[cfg(windows)]
#[test]
fn a_signed_out_studio_never_blocks_starts_for_good() {
    let home = tmp("signedprobe").join(".gate");
    let logs = home.join("logs");
    std::fs::create_dir_all(&logs).unwrap();
    let c = Copies::new(&home);
    let [a, _b] = ["a", "b"].map(|id| register(&c, id, None).file);
    let free_ram: gate::studios::FreeRam = Arc::new(|| Ok(64 * 1024));
    let mut cfg = Config::new(Budget::default(), free_ram);
    cfg.exe = Some(supervised_fake());
    cfg.desktop = TEST_DESKTOP.into();
    cfg.boot_timeout = Duration::from_secs(3);
    cfg.sign_in_probe = Duration::from_secs(5);
    cfg.log_dir = Some(logs.clone());
    let st = Studios::new(Copies::new(&home), cfg);
    let state = |id: &str| st.list().1["copies"].as_array().unwrap().iter().find(|c| c["id"] == id).unwrap().clone();
    let sign_out = |n: &str| {
        studio_log(&logs, n, &a, &[STARTING[0], SIGN_IN_PAGE]);
        st.tick();
        assert_eq!(state("a")["state"], "down");
    };
    assert_eq!(st.up("a").0, 200);
    sign_out("1");
    assert_eq!(st.up("a").0, 409);
    // forced: started, its own log judged afresh (the first start's doesn't count)
    std::thread::sleep(Duration::from_millis(200)); // a real log is made a second and more after its start
    let (code, v) = st.up_with("a", false, true);
    assert_eq!(code, 200, "{v}");
    st.tick();
    assert_eq!(state("a")["state"], "booting");
    sign_out("2");
    let refused = st.up("b");
    assert_eq!(refused.0, 409, "{}", refused.1);

    // the spaced try: one start, the next waits its turn; no log says anything, so it times out
    std::thread::sleep(Duration::from_millis(5100));
    let (code, v) = st.up("b");
    assert_eq!(code, 200, "{v}");
    assert_eq!(st.up("a").0, 409, "one try at a time");
    std::thread::sleep(Duration::from_millis(3100));
    st.tick();
    let b = state("b");
    assert_eq!(b["state"], "down", "started again while signed out: {b}");
    let k = b["lastKill"].as_str().unwrap();
    assert!(k.starts_with(gate::studios::SIGNED_OUT) && k.contains("boot timeout"), "{k}");

    // the next try connects: Studio is signed in
    std::thread::sleep(Duration::from_millis(2100));
    let (code, v) = st.up("b");
    assert_eq!(code, 200, "{v}");
    assert!(st.copy_began("b"));
    assert!(st.list().1["signedOut"].is_null());
    assert_eq!(st.up("a").0, 200);
    st.stop_all();
    drop(st);
    let _ = std::fs::remove_dir_all(home.parent().unwrap());
}

/// What the person and the agents see of it: `gate studio up --wait` fails with the reason at the
/// first such boot, `gate push` and the next `up` at once, and `gate copy list`, `gate status` and
/// `gate doctor` say it once.
#[cfg(windows)]
#[test]
fn every_command_says_studio_is_signed_out() {
    let home = tmp("signedcli");
    let dot = home.join(".gate");
    let logs = home.join("logs");
    std::fs::create_dir_all(&logs).unwrap();
    let file = register(&Copies::new(&dot), "a", None).file;
    let free_ram: gate::studios::FreeRam = Arc::new(|| Ok(64 * 1024));
    let mut cfg = Config::new(Budget::default(), free_ram);
    cfg.exe = Some(supervised_fake());
    cfg.desktop = TEST_DESKTOP.into();
    cfg.watchdog_every = Duration::from_millis(100);
    cfg.log_dir = Some(logs.clone());
    let st = Arc::new(Studios::new(Copies::new(&dot), cfg));
    gate::set_time_scale(scale());
    let mut g = gate::server::Gate::new(None, vec![], vec![], Duration::from_millis(100), false);
    g.studios = Some(st.clone());
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let port = server.server_addr().to_ip().unwrap().port();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let s2 = stop.clone();
    let serving = std::thread::spawn(move || gate::server::serve(server, Arc::new(std::sync::Mutex::new(g)), s2));
    std::fs::write(home.join("default.project.json"), "{\"name\":\"x\",\"servePlaceIds\":[1],\"tree\":{\"$className\":\"DataModel\"}}").unwrap();
    let gate = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_gate"))
            .args(args)
            .args(["--port", &port.to_string()])
            .current_dir(&home)
            .env("USERPROFILE", &home)
            .env("HOME", &home)
            .env("GATE_STUDIO_LOGS", &logs)
            .env("GATE_TIME_SCALE", scale().to_string())
            .env_remove("ROBLOX_API_KEY")
            .output()
            .unwrap();
        (out.status.code(), String::from_utf8_lossy(&out.stdout).to_string(), String::from_utf8_lossy(&out.stderr).to_string())
    };
    let words = "Studio is signed out: sign in to Roblox Studio on this PC";

    let (st2, logs2) = (st.clone(), logs.clone());
    let page = std::thread::spawn(move || {
        let t = Instant::now();
        while st2.hold("a") != gate::studios::Hold::Booting {
            assert!(t.elapsed() < Duration::from_secs(30).mul_f64(scale()), "copy a never started");
            std::thread::sleep(Duration::from_millis(20));
        }
        std::thread::sleep(Duration::from_millis(300));
        studio_log(&logs2, "1", &file, &[STARTING[0], SIGN_IN_PAGE]);
    });
    let (code, out, err) = gate(&["studio", "up", "a", "--wait", "--json"]);
    page.join().unwrap();
    let v: Value = serde_json::from_str(out.trim()).unwrap_or_else(|_| panic!("{out:?} {err}"));
    assert_eq!(code, Some(1), "{v}");
    assert!(v["error"].as_str().unwrap().starts_with(words), "{v}");
    for args in [&["studio", "up", "a", "--wait", "--json"][..], &["push", "--copy", "a", "--json"]] {
        let (code, out, err) = gate(args);
        assert_eq!(code, Some(1), "{args:?}: {out} {err}");
        let v: Value = serde_json::from_str(out.trim()).unwrap_or_else(|_| panic!("{out:?} {err}"));
        assert!(v["error"].as_str().unwrap().contains(words), "{args:?}: {v}");
    }
    for args in [["copy", "list"], ["status", ""], ["doctor", ""]] {
        let args: Vec<&str> = args.into_iter().filter(|a| !a.is_empty()).collect();
        let (_, out, err) = gate(&args);
        assert_eq!(out.matches(words).count(), 1, "{args:?}: {out} {err}");
        let (_, out, _) = gate(&[&args[..], &["--json"]].concat());
        assert!(out.contains(words) && !out.contains("MADEUP"), "{args:?}: {out}");
    }
    let t = Instant::now();
    let (_, out, _) = gate(&["status", "--json"]);
    let v: Value = serde_json::from_str(out.trim()).unwrap();
    assert!(v["signedOut"]["message"].as_str().unwrap().starts_with(words), "{v}");
    assert!(t.elapsed() < Duration::from_secs(30).mul_f64(scale()));
    stop.store(true, Ordering::SeqCst);
    serving.join().unwrap();
    drop(st);
    let _ = std::fs::remove_dir_all(&home);
}

/// Studio's auto-recovery files of a copy move to `~/.gate/recovery-moved` when its Studio ends,
/// however it ends, and only then; nobody else's do, nor does a copy's while a Studio has, or may
/// have, a copy of that name open. What reports the end says where they are.
#[test]
fn a_copys_auto_recovery_files_move_when_its_studio_ends() {
    let root = tmp("recovery");
    let home = root.join(".gate");
    let saves = root.join("AutoSaves");
    std::fs::create_dir_all(&saves).unwrap();
    // ids of this run alone: the Studios of the whole computer are asked
    let id = format!("ar{}", std::process::id());
    let next = format!("{id}-2");
    let c = Copies::new(&home);
    let entry = register(&c, &id, None);
    register(&c, &next, None);
    let mut cfg = Config::new(Budget::default(), Arc::new(|| Ok(64 * 1024)));
    cfg.exe = Some(supervised_fake());
    cfg.desktop = TEST_DESKTOP.into();
    let mut copies = Copies::new(&home);
    copies.autosaves = Some(saves.clone());
    let st = Studios::new(copies, cfg);
    let template = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/assets/test-template.rbxl")).unwrap();
    let recovery = |id: &str, n: u32| saves.join(format!("gate-{id}_AutoRecovery_{n}.rbxl"));
    let save = |id: &str, n: u32| {
        let marker = gate::rbxl::Marker { id: id.into(), source_place: 1 };
        std::fs::write(recovery(id, n), gate::rbxl::set_marker(&template, &marker).unwrap()).unwrap();
    };
    // how many moved files there are called this
    let moved = |id: &str, n: u32| {
        let name = recovery(id, n).file_name().unwrap().to_owned();
        let dirs = std::fs::read_dir(home.join("recovery-moved")).into_iter().flatten();
        dirs.filter(|d| d.as_ref().unwrap().path().join(&name).exists()).count()
    };
    let row = |id: &str| st.list().1["copies"].as_array().unwrap().iter().find(|c| c["id"] == id).unwrap().clone();
    let pid_now = |id: &str| row(id)["pid"].as_u64().unwrap() as u32;
    let persons = saves.join("96587548194166_AutoRecovery_0.rbxl");
    std::fs::write(&persons, &template).unwrap();
    let up = |id: &str| {
        let (code, v) = st.up(id);
        assert_eq!(code, 200, "{v}");
        Watch::new(v["pid"].as_u64().unwrap() as u32)
    };

    // stopped: its files go; those of the copy whose id starts the same, which runs, stay
    let next_w = up(&next);
    up(&id);
    save(&id, 0);
    save(&id, 1);
    save(&next, 0);
    st.tick();
    assert!(recovery(&id, 0).exists(), "its Studio still runs");
    let down = st.down(&id).1;
    assert_eq!(down["stopped"], true);
    assert!(!recovery(&id, 0).exists() && !recovery(&id, 1).exists());
    assert_eq!((moved(&id, 0), moved(&id, 1)), (1, 1));
    let to = down["recoveryMoved"].as_str().unwrap().to_string();
    assert!(Path::new(&to).join(recovery(&id, 1).file_name().unwrap()).exists(), "{down}");
    assert!(recovery(&next, 0).exists() && persons.exists());
    let (events, _) = st.events.since(0);
    assert!(events.iter().any(|e| e.text.contains(&format!("copy {id}: Studio stopped")) && e.text.contains(&to)), "{events:?}");

    // another gate home's copy of the same id is open in a Studio: they may be its files
    let elsewhere = root.join("other").join(entry.studio_name());
    let mut other = stray(&elsewhere);
    up(&id);
    save(&id, 0);
    assert_eq!(st.down(&id).1["stopped"], true, "what can't go never fails the stop");
    assert!(recovery(&id, 0).exists());
    other.kill().unwrap();
    other.wait().unwrap();

    #[cfg(windows)]
    let lock_by = |pid: u32| {
        let host = gate::runner::computer_names().into_iter().next().unwrap();
        std::fs::write(entry.lock_file(), format!("{pid}\nRobloxStudioBeta\n{host}\n\n")).unwrap();
    };
    #[cfg(windows)]
    {
        // the person opened the file through File > Open: a running Studio that doesn't name it
        // wrote the lock
        up(&id);
        lock_by(pid_now(&next));
        assert_eq!(st.down(&id).1["recoveryMoved"], Value::Null);
        assert!(recovery(&id, 0).exists() && entry.lock_file().exists(), "both are that Studio's");
        std::fs::remove_file(entry.lock_file()).unwrap();

        // a lock gate can't read: another Studio may have the copy open
        up(&id);
        std::fs::write(entry.lock_file(), b"?").unwrap();
        let down = st.down(&id).1;
        assert_eq!((&down["stopped"], down["recoveryMoved"].is_null()), (&json!(true), true), "{down}");
        assert!(recovery(&id, 0).exists() && !entry.lock_file().exists());
    }
    assert_eq!(moved(&id, 0), 1);

    // it ends by itself: the next look sees it
    let w = up(&id);
    common::kill(pid_now(&id));
    assert!(w.exited_within(Duration::from_secs(10).mul_f64(scale())));
    let seen = st.events.since(0).1;
    st.tick();
    assert_eq!((recovery(&id, 0).exists(), moved(&id, 0)), (false, 2));
    let k = row(&id)["lastKill"].as_str().unwrap().to_string();
    let at = home.join("recovery-moved");
    assert!(k.starts_with("Studio exited by itself") && k.contains(&at.display().to_string()), "{k}");
    let (events, _) = st.events.since(seen);
    assert!(events.iter().any(|e| e.level == "warn" && e.text.contains(&format!("copy {id}: Studio stopped")) && e.text.contains(&at.display().to_string())), "{events:?}");

    // a lock its own dead Studio wrote is no doubt
    #[cfg(windows)]
    {
        up(&id);
        save(&id, 5);
        lock_by(pid_now(&id));
        assert_eq!(st.down(&id).1["stopped"], true);
        assert_eq!((recovery(&id, 5).exists(), moved(&id, 5), entry.lock_file().exists()), (false, 1, false));
    }

    // a copy removed without a Studio run: its leftovers move too
    save(&id, 4);
    st.copies.remove(&id).unwrap();
    assert_eq!((recovery(&id, 4).exists(), moved(&id, 4)), (false, 1));

    // serve stops
    assert!(!next_w.exited_within(Duration::ZERO) && recovery(&next, 0).exists());
    drop(st);
    assert!(!recovery(&next, 0).exists() && moved(&next, 0) == 1 && persons.exists());
    let _ = std::fs::remove_dir_all(&root);
}

/// A raw request to serve, as a plugin makes it.
fn call(port: u16, method: &str, path: &str, body: Value) -> (u16, Value) {
    let (code, bytes) = gate::http1::request(port, method, path, body.to_string().as_bytes(), Duration::from_secs(10).mul_f64(scale())).unwrap();
    (code, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

fn begin_place(port: u16, place: u64) -> (u16, Value) {
    call(port, "POST", "/gate/begin", json!({"protocol": gate::PROTOCOL, "placeId": place, "placeName": format!("P{place}"), "client": format!("c{place}")}))
}

#[test]
fn a_project_added_to_a_running_serve_is_served_at_once_and_kept() {
    let home = tmp("add");
    let project = |name: &str, places: &str| {
        let d = home.join(name);
        std::fs::create_dir_all(&d).unwrap();
        let f = d.join("default.project.json");
        std::fs::write(&f, format!(r#"{{"name": "{name}", "servePlaceIds": {places}, "tree": {{"$className": "DataModel"}}}}"#)).unwrap();
        f
    };
    let lobby = project("lobby", "[2]");
    let clash = project("clash", "[1, 3]");
    let none = project("none", "[]");
    let gone = project("gone", "[5]");
    let mut serve = start_serve(&home);
    let port = serve.port;

    // Place 2 isn't served yet; the refusal says how to fix it without a restart.
    let (code, v) = begin_place(port, 2);
    assert_eq!(code, 409, "{v}");
    assert!(v["error"].as_str().unwrap().contains("gate serve add"), "{v}");
    // A clash with a served place and a project without places are refused, nothing changes.
    let (code, v) = serve.gate(&["serve", "add", clash.to_str().unwrap()]);
    assert_eq!(code, 1, "{v}");
    assert!(v["error"].as_str().unwrap().contains("place 1 is in both"), "{v}");
    let (code, v) = serve.gate(&["serve", "add", none.to_str().unwrap()]);
    assert_eq!(code, 1, "{v}");
    assert!(v["error"].as_str().unwrap().contains("no servePlaceIds"), "{v}");

    // Added: served at once (a relative path is resolved where the CLI runs).
    let (code, v) = serve.gate(&["serve", "add", "lobby/default.project.json"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!((&v["added"]["places"], &v["again"]), (&json!([2]), &json!(false)), "{v}");
    let (code, v) = begin_place(port, 2);
    assert_eq!(code, 200, "{v}");
    let (_, st) = serve.gate(&["status"]);
    assert_eq!(st["projects"].as_array().unwrap().len(), 2, "{st}");
    // Adding it again re-reads its servePlaceIds; a --place pin is kept too.
    let (code, v) = serve.gate(&["serve", "add", lobby.to_str().unwrap(), "--place", "4"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!((&v["added"]["places"], &v["again"]), (&json!([2, 4]), &json!(true)), "{v}");
    // Re-added without --place (to re-read servePlaceIds): the pin stays.
    let (code, v) = serve.gate(&["serve", "add", lobby.to_str().unwrap()]);
    assert_eq!((code, &v["added"]["places"]), (0, &json!([2, 4])), "{v}");
    let (code, v) = serve.gate(&["serve", "add", gone.to_str().unwrap()]);
    assert_eq!(code, 0, "{v}");
    // A web page can't change what serve serves, nor stop it: a browser always sends Origin.
    for (path, body) in [("/gate/projects", json!({"remove": lobby})), ("/gate/serve/stop", json!({}))] {
        let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        let body = body.to_string();
        let head = format!(
            "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nOrigin: https://example.com\r\nConnection: close\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        std::io::Write::write_all(&mut s, head.as_bytes()).unwrap();
        let mut out = String::new();
        std::io::Read::read_to_string(&mut s, &mut out).unwrap();
        assert!(out.starts_with("HTTP/1.1 403"), "{path}: {out}");
    }
    let (_, st) = serve.gate(&["status"]);
    assert_eq!(st["projects"].as_array().unwrap().len(), 3, "a refused request changed nothing: {st}");
    // Saved for the next serve on this port.
    let saved_file = home.join(".gate").join(format!("serve-{port}.json"));
    let saved: Value = serde_json::from_slice(&std::fs::read(&saved_file).unwrap()).unwrap();
    let list = saved["projects"].as_array().unwrap();
    assert_eq!(list.len(), 3, "{saved}");
    assert!(list.iter().any(|p| p["project"].as_str().unwrap().to_lowercase().replace('\\', "/").ends_with("lobby/default.project.json") && p["places"] == json!([4])), "{saved}");

    // A plain restart on the same port (no --project; its folder's default.project.json and the
    // saved ones are served).
    // One saved project's file is gone meanwhile: skipped, never a failed start, and kept.
    serve.child.kill().unwrap();
    let _ = serve.child.wait();
    std::fs::remove_file(&gone).unwrap();
    let mut serve = start_serve_with(&home, port, &[]);
    let (_, st) = serve.gate(&["status"]);
    assert_eq!(st["projects"].as_array().map(Vec::len), Some(2), "the saved projects came back: {st}");
    let (code, v) = begin_place(port, 4);
    assert_eq!(code, 200, "the saved --place pin came back: {v}");
    let saved: Value = serde_json::from_slice(&std::fs::read(&saved_file).unwrap()).unwrap();
    assert_eq!(saved["projects"].as_array().unwrap().len(), 3, "the skipped project was forgotten: {saved}");
    // Spelled with forward slashes (Git Bash) after the file is gone: still found.
    let (code, v) = serve.gate(&["serve", "remove", &gone.to_str().unwrap().replace('\\', "/")]);
    assert_eq!(code, 0, "remove forgets a skipped one: {v}");

    // Removed: its places are refused again, and the next serve won't have it.
    let (code, v) = serve.gate(&["serve", "remove", lobby.to_str().unwrap()]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["removed"]["places"], json!([2, 4]), "{v}");
    let (code, v) = begin_place(port, 2);
    assert_eq!(code, 409, "{v}");
    let (code, v) = serve.gate(&["serve", "remove", lobby.to_str().unwrap()]);
    assert_eq!(code, 1, "{v}");
    assert!(v["error"].as_str().unwrap().contains("isn't served"), "{v}");
    let saved: Value = serde_json::from_slice(&std::fs::read(&saved_file).unwrap()).unwrap();
    assert_eq!(saved["projects"].as_array().unwrap().len(), 1, "{saved}");
    // The last project removed: no place is served (not "any place").
    let (code, v) = serve.gate(&["serve", "remove", "default.project.json"]);
    assert_eq!(code, 0, "{v}");
    let (code, v) = begin_place(port, 1);
    assert_eq!(code, 409, "{v}");

    // An ordinary stop through the CLI: serve exits by itself.
    let (code, v) = serve.gate(&["serve", "stop"]);
    assert_eq!((code, &v["handover"]), (0, &json!(false)), "{v}");
    assert!(serve.child.wait().unwrap().success());
    drop(serve);

    // A plain serve where default.project.json is (no --project): served, not saved.
    let mut serve = start_serve_with(&home, port, &[]);
    let (code, v) = begin_place(port, 1);
    assert_eq!(code, 200, "{v}");
    let saved: Value = serde_json::from_slice(&std::fs::read(&saved_file).unwrap()).unwrap();
    assert_eq!(saved["projects"].as_array().unwrap().len(), 0, "the implicit project was saved: {saved}");
    // Added by name (with a pin): saved, and the pin comes back with the implicit project.
    let (code, v) = serve.gate(&["serve", "add", "default.project.json", "--place", "9"]);
    assert_eq!(code, 0, "{v}");
    serve.child.kill().unwrap();
    let _ = serve.child.wait();
    drop(serve);
    let mut serve = start_serve_with(&home, port, &[]);
    let (code, v) = begin_place(port, 9);
    assert_eq!(code, 200, "the saved pin of the implicit project came back: {v}");
    serve.child.kill().unwrap();
    let _ = serve.child.wait();
    drop(serve);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn a_handover_lets_the_next_serve_adopt_copy_studios() {
    let home = tmp("handover");
    let dot = home.join(".gate");
    let c = Copies::new(&dot);
    std::fs::create_dir_all(&dot).unwrap();
    std::fs::write(dot.join("budget.json"), r#"{"maxStudios": 2, "minFreeAfterLaunchMb": 0, "launchEstimateMb": 0}"#).unwrap();
    // No worktree or project: its first push is `skipped`, which the handover must carry.
    let a = register(&c, "a", None);
    // A fake Studio that lives long enough, and has a child (a multiplayer test's server).
    let gc = home.join("gc.txt");
    std::fs::write(format!("{}.fake-args", a.file.display()), format!("--sleep-ms\n600000\n--grandchild\n{}\n", gc.display())).unwrap();
    let project = home.join("default.project.json");
    std::fs::write(&project, r#"{"name": "g", "servePlaceIds": [1], "tree": {"$className": "DataModel"}}"#).unwrap();
    let port = free_port();
    let mut first = start_serve_with(&home, port, &["--project", project.to_str().unwrap()]);
    // A gate test place. Its run lives in the old serve, so it isn't handed over. Made once serve
    // answers: it listens a moment before its start removes the test places of a dead serve.
    let (code, v) = first.gate(&["copy", "list"]);
    assert_eq!(code, 0, "{v}");
    let t = register(&c, "test-h", None);
    c.update(|reg| {
        reg.copies.iter_mut().find(|e| e.id == "test-h").unwrap().extra.insert("kind".into(), json!("test"));
        Ok(())
    })
    .unwrap();
    std::fs::write(format!("{}.fake-args", t.file.display()), "--sleep-ms\n600000\n").unwrap();

    let (code, v) = first.gate(&["studio", "up", "a"]);
    assert_eq!(code, 0, "{v}");
    let pid = v["pid"].as_u64().unwrap();
    let a_w = Watch::new(pid as u32);
    let (code, v) = first.gate(&["studio", "up", "test-h"]);
    assert_eq!(code, 0, "{v}");
    let t_w = Watch::new(v["pid"].as_u64().unwrap() as u32);
    let copy_begin = |port: u16, client: &str| {
        call(port, "POST", "/gate/begin", json!({"protocol": gate::PROTOCOL, "placeId": 0, "placeName": "a", "client": client, "copy": {"id": "a", "sourcePlace": 1}}))
    };
    let (code, v) = copy_begin(port, "plugin-a");
    assert_eq!(code, 200, "{v}");
    let (code, v) = call(port, "POST", "/gate/scripts", json!({"session": v["session"], "scripts": [], "initialDone": true}));
    assert_eq!(code, 200, "{v}");
    let start = Instant::now();
    let gc_pid: u32 = loop {
        if let Some(p) = std::fs::read_to_string(&gc).ok().and_then(|t| t.lines().find_map(|l| l.strip_prefix("pid=").and_then(|p| p.trim().parse().ok()))) {
            break p;
        }
        assert!(start.elapsed() < Duration::from_secs(20).mul_f64(scale()), "the fake's child never reported");
        std::thread::sleep(Duration::from_millis(50));
    };
    let gc_w = Watch::new(gc_pid);
    let (_, v) = first.gate(&["copy", "list"]);
    assert_eq!(
        (copy(&v, "a")["state"].as_str(), copy(&v, "a")["cpuWeight"].as_u64(), copy(&v, "a")["cpuCapPercent"].as_u64()),
        (Some("up"), cfg!(windows).then_some(1), None),
        "{v}"
    );
    assert_eq!(copy(&v, "a")["firstPush"]["state"], "skipped", "{v}");

    // Stop for an upgrade: serve exits by itself, the copy and its child live on.
    let (code, v) = first.gate(&["serve", "stop", "--handover"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!((&v["handedOver"], &v["killedTests"]), (&json!(["a"]), &json!(["test-h"])), "{v}");
    assert!(first.child.wait().unwrap().success(), "serve didn't exit by itself");
    assert!(t_w.exited_within(Duration::from_secs(10).mul_f64(scale())), "the gate test Studio outlived the handover");
    assert!(!a_w.exited_within(Duration::from_millis(1000)), "the copy Studio died with the old serve");
    assert!(!gc_w.exited_within(Duration::from_millis(10)), "the copy's child died with the old serve");
    assert!(dot.join("handover.json").is_file());

    // The next serve (same home and port) adopts it before its orphan sweep: same pid, up,
    // under the new serve's hard CPU cap (replacing the old job's weight), and its plugin's next
    // begin is welcome.
    std::fs::write(dot.join("budget.json"), r#"{"maxStudios": 2, "minFreeAfterLaunchMb": 0, "launchEstimateMb": 0, "cpuCapPercent": 30}"#).unwrap();
    let mut second = start_serve_with(&home, port, &["--project", project.to_str().unwrap()]);
    let (code, v) = second.gate(&["copy", "list"]);
    assert_eq!(code, 0, "{v}");
    assert!(!dot.join("handover.json").exists(), "the handover file was left for a later serve");
    let ca = copy(&v, "a");
    assert_eq!(
        (ca["state"].as_str(), ca["pid"].as_u64(), ca["adopted"].as_bool(), ca["cpuCapPercent"].as_u64(), ca["cpuWeight"].as_u64(), ca["processes"].as_u64()),
        (Some("up"), Some(pid), Some(true), cfg!(windows).then_some(30), None, Some(2)),
        "{v}"
    );
    assert_eq!(ca["firstPush"]["state"], "skipped", "the first push went across: {v}");
    assert!(!v["orphans"].as_array().into_iter().flatten().any(|o| o["pid"].as_u64() == Some(pid)), "the adopted Studio was swept: {v}");
    assert_eq!(c.get("a").unwrap().unwrap().state, CopyState::Up, "the registry kept it up");
    let (code, v) = copy_begin(port, "plugin-a");
    assert_eq!(code, 200, "{v}");
    let (code, v) = second.gate(&["studio", "up", "a"]);
    assert_eq!((code, v["alreadyUp"].as_bool(), v["pid"].as_u64()), (0, Some(true), Some(pid)), "{v}");
    assert!(!a_w.exited_within(Duration::from_millis(10)));

    // Kill-on-close is back: the new serve dying takes the copy and its child.
    second.child.kill().unwrap();
    let _ = second.child.wait();
    assert!(a_w.exited_within(Duration::from_secs(10).mul_f64(scale())), "the adopted copy outlived its new serve");
    assert!(gc_w.exited_within(Duration::from_secs(10).mul_f64(scale())), "the copy's child outlived its new serve");
    drop(second);
    drop(first);
    let _ = std::fs::remove_dir_all(&home);
}

/// A Studio lock file as Studio writes it, naming `pid` on this computer.
#[cfg(windows)]
fn studio_lock(file: &Path, pid: u32) -> PathBuf {
    let lock = gate::copies::lock_file(file);
    let host = gate::runner::computer_names().into_iter().next().unwrap();
    std::fs::write(&lock, format!("{pid}\nRobloxStudioBeta\n{host}\nd7bf6215-0000-4000-8000-000000000000\n\n")).unwrap();
    lock
}

/// The fake started outside gate naming no file (a Studio opened through File > Open).
#[cfg(windows)]
fn studio_naming_nothing(sleep_ms: &str) -> Child {
    use std::os::windows::process::CommandExt;
    Command::new(fake_studio())
        .args(["--sleep-ms", sleep_ms])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .spawn()
        .unwrap()
}

#[cfg(windows)]
#[test]
fn up_clears_a_dead_studios_lock_but_refuses_a_live_one() {
    let home = tmp("uplock");
    let dot = home.join(".gate");
    let c = Copies::new(&dot);
    std::fs::create_dir_all(&dot).unwrap();
    std::fs::write(dot.join("budget.json"), r#"{"maxStudios": 2, "minFreeAfterLaunchMb": 0, "launchEstimateMb": 0}"#).unwrap();
    let e = register(&c, "lk", Some(&home));
    let serve = start_serve(&home);
    // a live Studio whose pid the lock names, written after it started
    let mut other = studio_naming_nothing("60000");
    let other_w = Watch::new(other.id());
    let lock = studio_lock(&e.file, other.id());
    let (code, v) = serve.gate(&["studio", "up", "lk"]);
    assert_eq!(code, 1, "{v}");
    let err = v["error"].as_str().unwrap();
    assert!(err.contains("another Studio") && err.contains(&format!("pid {}", other.id())), "{v}");
    assert!(lock.exists(), "a live Studio's lock stays");
    // it dies without deleting its lock (killed): up clears the lock and starts the copy
    other.kill().unwrap();
    assert!(other_w.exited_within(Duration::from_secs(10).mul_f64(scale())));
    let _ = other.wait();
    drop(other);
    let (code, v) = serve.gate(&["studio", "up", "lk"]);
    assert_eq!(code, 0, "a dead Studio's lock blocked the copy: {v}");
    assert!(!lock.exists(), "the stale lock is gone");
    assert_eq!(serve.gate(&["studio", "down", "lk"]).0, 0);
    drop(serve);
    let _ = std::fs::remove_dir_all(&home);
}

#[cfg(windows)]
#[test]
fn serve_start_clears_locks_a_killed_serve_left() {
    let home = tmp("startlock");
    let dot = home.join(".gate");
    let c = Copies::new(&dot);
    // ids no other test uses: tests run at once, and a fake Studio of theirs naming gate-dead.rbxl
    // would rightly keep this lock
    let dead = register(&c, "killed-dead", Some(&home));
    let live = register(&c, "killed-live", Some(&home));
    // a Studio that died without a clean exit: its pid is gone
    let mut gone = studio_naming_nothing("0");
    let gone_pid = gone.id();
    gone.wait().unwrap();
    drop(gone);
    let dead_lock = studio_lock(&dead.file, gone_pid);
    // a live Studio (another serve's, or the person's) wrote this one
    let mut other = studio_naming_nothing("60000");
    let live_lock = studio_lock(&live.file, other.id());
    let serve = start_serve(&home);
    // serve answers requests only once its start (and so the pass) is done
    let (code, v) = serve.gate(&["copy", "list"]);
    assert_eq!(code, 0, "{v}");
    assert!(!dead_lock.exists(), "the lock of a dead Studio stayed");
    assert!(live_lock.exists(), "the lock of a live Studio was deleted");
    let _ = other.kill();
    let _ = other.wait();
    drop(serve);
    let _ = std::fs::remove_dir_all(&home);
}

/// A small place whose one part is named after the save it stands for, so a copy's file shows
/// which base it was made from. ServerStorage is there for the copy marker.
fn save(name: &str) -> Vec<u8> {
    use rbx_dom_weak::{InstanceBuilder, WeakDom};
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let root = dom.root_ref();
    let ws = dom.insert(root, InstanceBuilder::new("Workspace").with_name("Workspace"));
    dom.insert(ws, InstanceBuilder::new("Part").with_name(name));
    dom.insert(root, InstanceBuilder::new("ServerStorage").with_name("ServerStorage"));
    let mut out = vec![];
    rbx_binary::to_writer(&mut out, &dom, dom.root().children()).unwrap();
    out
}

/// What a copy's file holds: the part's name (which save) and its marker.
fn holds(file: &Path) -> (String, Option<gate::rbxl::Marker>) {
    let bytes = std::fs::read(file).unwrap();
    let dom = rbx_binary::from_reader(bytes.as_slice()).unwrap();
    let ws = dom.root().children().iter().map(|r| dom.get_by_ref(*r).unwrap()).find(|i| i.class == "Workspace").unwrap();
    let part = dom.get_by_ref(ws.children()[0]).unwrap().name.clone();
    (part, gate::rbxl::read_marker(&bytes).unwrap())
}

/// `version` of place `place` put in the base cache the way `gate copy new`/`refresh` do,
/// from `bytes` instead of a download.
fn cache_save(c: &Copies, place: u64, bytes: &[u8], version: u64) -> gate::copies::Base {
    let write = |_: Option<u64>, tmp: &Path| {
        std::fs::write(tmp, bytes).unwrap();
        Ok(Some(version))
    };
    c.ensure_base(place, None, &|| Some(version), &write).unwrap()
}

/// `gate copy refresh`, serve's side, on a newer fake base: refused while the copy plays (its
/// Studio, file and registry untouched); then the Studio is stopped, the file rewritten from
/// the newer save with the marker kept, and a new Studio started whose plugin gets the first
/// push again; the same save again changes nothing; a down copy is rewritten and stays down.
#[test]
fn copy_refresh_rebuilds_from_a_newer_base_and_restarts_for_the_first_push() {
    let home = tmp("refresh").join(".gate");
    let c = Copies::new(&home);
    let place = 1;
    let older = cache_save(&c, place, &save("Save7"), 7);
    let new = |id: &str| gate::copies::NewCopy { id: Some(id.into()), default_id: id.into(), place, worktree: None, commit: None, project: None, made_by: None };
    let up_copy = c.create(&new("refresh-up"), &older).unwrap();
    let down_copy = c.create(&new("refresh-down"), &older).unwrap();
    assert_eq!(holds(&up_copy.file).0, "Save7");
    let newer = cache_save(&c, place, &save("Save8"), 8);
    assert_ne!(newer.sha256, older.sha256);

    let free = Arc::new(AtomicU64::new(64 * 1024));
    let st = in_process(&home, Budget::default(), free);
    let (code, v) = st.up("refresh-up");
    assert_eq!(code, 200, "{v}");
    let first_pid = v["pid"].as_u64().unwrap();
    let first = Watch::new(first_pid as u32);
    assert!(st.copy_began("refresh-up"));
    assert!(st.take_first_push("refresh-up"), "the first upload pushes the branch");
    assert!(!st.take_first_push("refresh-up"), "only once per launch");

    // playing: refused, nothing changes
    let body = json!({"id": "refresh-up", "sha256": newer.sha256, "version": 8}).to_string();
    assert!(st.playing("refresh-up", gate::studios::PLAY_FROM_TEST_SERVER));
    let before = std::fs::read(&up_copy.file).unwrap();
    let (code, v) = st.handle("POST", "/gate/copy/refresh", body.as_bytes()).unwrap();
    assert_eq!((code, &v["inUse"]), (409, &json!(true)), "{v}");
    assert!(v["error"].as_str().unwrap().contains("play session"), "{v}");
    assert!(!first.exited_within(Duration::from_millis(200)), "a refused refresh stopped the Studio");
    assert_eq!(std::fs::read(&up_copy.file).unwrap(), before, "a refused refresh wrote the file");
    assert_eq!(c.get("refresh-up").unwrap().unwrap().base, older.sha256);
    st.play_ended("refresh-up");

    // the refresh: stopped, rewritten, started again
    let (code, v) = st.handle("POST", "/gate/copy/refresh", body.as_bytes()).unwrap();
    assert_eq!(code, 200, "{v}");
    assert_eq!((v["changed"].as_bool(), v["stopped"].as_bool(), v["restarted"].as_bool()), (Some(true), Some(true), Some(true)), "{v}");
    assert_eq!((v["previousBase"]["version"].as_u64(), v["base"]["version"].as_u64()), (Some(7), Some(8)), "{v}");
    assert!(v["warnings"][0].as_str().unwrap().contains("can be heard on this computer"), "a stand-in Studio has no mute, and the restart says so: {v}");
    let second_pid = v["pid"].as_u64().unwrap();
    assert_ne!(second_pid, first_pid, "{v}");
    assert!(first.exited_within(Duration::from_secs(10).mul_f64(scale())), "the old Studio still runs");
    let second = Watch::new(second_pid as u32);
    assert!(!second.exited_within(Duration::from_millis(200)), "the new Studio didn't stay up");
    assert_eq!(holds(&up_copy.file), ("Save8".to_string(), Some(gate::rbxl::Marker { id: "refresh-up".into(), source_place: place })));
    let e = c.get("refresh-up").unwrap().unwrap();
    assert_eq!((e.base.as_str(), e.version, e.refreshed.is_some()), (newer.sha256.as_str(), Some(8), true), "{e:?}");
    let listed = st.list().1;
    let row = listed["copies"].as_array().unwrap().iter().find(|c| c["id"] == "refresh-up").unwrap().clone();
    assert_eq!((row["state"].as_str(), row["pid"].as_u64(), &row["firstPush"]), (Some("booting"), Some(second_pid), &Value::Null), "{row}");
    // the new Studio's plugin connects: its first upload pushes the branch again
    assert!(st.copy_began("refresh-up"));
    assert!(st.take_first_push("refresh-up"), "no first push after the refresh");

    // the same save again: nothing stopped or written
    let (code, v) = st.refresh("refresh-up", &newer.sha256, Some(8));
    assert_eq!((code, v["changed"].as_bool(), v["stopped"].as_bool(), v["up"].as_bool()), (200, Some(false), Some(false), Some(true)), "{v}");
    assert!(!second.exited_within(Duration::from_millis(200)), "a refresh to the same save restarted the Studio");

    // a down copy: rewritten, stays down
    let (code, v) = st.refresh("refresh-down", &newer.sha256, Some(8));
    assert_eq!((code, v["changed"].as_bool(), v["stopped"].as_bool(), v["up"].as_bool()), (200, Some(true), Some(false), Some(false)), "{v}");
    assert_eq!(holds(&down_copy.file), ("Save8".to_string(), Some(gate::rbxl::Marker { id: "refresh-down".into(), source_place: place })));
    assert_eq!(st.list().1["copies"].as_array().unwrap().iter().find(|c| c["id"] == "refresh-down").unwrap()["state"], "down");

    // a base not in the cache, and no such copy
    let (code, v) = st.refresh("refresh-down", &"0".repeat(64), None);
    assert_eq!(code, 409, "{v}");
    let (code, v) = st.refresh("nope", &newer.sha256, None);
    assert_eq!(code, 404, "{v}");
    drop(st);
    assert!(second.exited_within(Duration::from_secs(10).mul_f64(scale())));
    let _ = std::fs::remove_dir_all(home.parent().unwrap());
}

/// Through a real serve: `POST /gate/copy/refresh` restarts the copy's Studio and ends its old
/// plugin session, so the new Studio's plugin may `begin` at once (else it would be refused as a
/// second Studio for the copy while the old session still looked live).
#[test]
fn a_refreshed_copys_new_studio_may_begin_at_once() {
    let home = tmp("refresh-serve");
    let dot = home.join(".gate");
    let c = Copies::new(&dot);
    std::fs::create_dir_all(&dot).unwrap();
    std::fs::write(dot.join("budget.json"), r#"{"maxStudios": 2, "minFreeAfterLaunchMb": 0, "launchEstimateMb": 0}"#).unwrap();
    let older = cache_save(&c, 1, &save("Save7"), 7);
    let id = "refresh-serve";
    let e = c.create(&gate::copies::NewCopy { id: Some(id.into()), default_id: id.into(), place: 1, worktree: None, commit: None, project: None, made_by: None }, &older).unwrap();
    let newer = cache_save(&c, 1, &save("Save8"), 8);
    let serve = start_serve(&home);
    let (code, v) = serve.gate(&["studio", "up", id]);
    assert_eq!(code, 0, "{v}");
    let first = Watch::new(v["pid"].as_u64().unwrap() as u32);
    let begin = |client: &str| {
        call(serve.port, "POST", "/gate/begin", json!({"protocol": gate::PROTOCOL, "placeId": 0, "placeName": "P", "client": client, "copy": {"id": id, "sourcePlace": 1}}))
    };
    let (code, v) = begin("old-studio");
    assert_eq!((code, v["held"].as_bool()), (200, Some(true)), "{v}");
    // while the old session is live a second Studio for the copy is refused
    let (code, v) = begin("intruder");
    assert_eq!(code, 409, "{v}");

    let (code, v) = call(serve.port, "POST", "/gate/copy/refresh", json!({"id": id, "sha256": newer.sha256, "version": 8}));
    assert_eq!(code, 200, "{v}");
    assert_eq!((v["stopped"].as_bool(), v["restarted"].as_bool()), (Some(true), Some(true)), "{v}");
    assert!(first.exited_within(Duration::from_secs(10).mul_f64(scale())), "the old Studio still runs");
    assert_eq!(holds(&e.file).0, "Save8");
    let (code, v) = begin("new-studio");
    assert_eq!((code, v["held"].as_bool()), (200, Some(true)), "the refreshed copy's new Studio was refused: {v}");
    let (code, v) = serve.gate(&["copy", "list"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!((copy(&v, id)["state"].as_str(), copy(&v, id)["version"].as_u64()), (Some("up"), Some(8)), "{v}");
    assert_eq!(serve.gate(&["studio", "down", id]).0, 0);
    drop(serve);
    let _ = std::fs::remove_dir_all(&home);
}

/// Through a real serve: a refresh is refused (409 `inUse`) while a world job waits in the
/// copy, with its Studio, file and registry untouched; the route thread checks it before the
/// supervisor stops anything.
#[test]
fn a_copy_refresh_is_refused_while_a_job_runs_in_the_copy() {
    let home = tmp("refresh-busy");
    let dot = home.join(".gate");
    let c = Copies::new(&dot);
    std::fs::create_dir_all(&dot).unwrap();
    std::fs::write(dot.join("budget.json"), r#"{"maxStudios": 2, "minFreeAfterLaunchMb": 0, "launchEstimateMb": 0}"#).unwrap();
    let older = cache_save(&c, 1, &save("Save7"), 7);
    let id = "refresh-busy";
    let e = c.create(&gate::copies::NewCopy { id: Some(id.into()), default_id: id.into(), place: 1, worktree: None, commit: None, project: None, made_by: None }, &older).unwrap();
    let newer = cache_save(&c, 1, &save("Save8"), 8);
    let serve = start_serve(&home);
    let (code, v) = serve.gate(&["studio", "up", id]);
    assert_eq!(code, 0, "{v}");
    let pid = v["pid"].as_u64().unwrap();
    let first = Watch::new(pid as u32);
    let begin = json!({"protocol": gate::PROTOCOL, "placeId": 0, "placeName": "P", "client": "studio", "copy": {"id": id, "sourcePlace": 1}, "features": ["world"]});
    let (code, v) = call(serve.port, "POST", "/gate/begin", begin);
    assert_eq!(code, 200, "{v}");
    let session = v["session"].as_str().unwrap().to_string();
    let (code, v) = call(serve.port, "POST", "/gate/scripts", json!({"session": session, "scripts": [], "initialDone": true}));
    assert_eq!(code, 200, "{v}");
    // a world job the plugin hasn't taken yet
    let (code, v) = call(serve.port, "POST", "/gate/world", json!({"copy": id, "kind": "read", "units": []}));
    assert_eq!(code, 200, "{v}");
    let job = v["job"].as_u64().unwrap_or_else(|| panic!("no job id: {v}"));

    let before = std::fs::read(&e.file).unwrap();
    let (code, v) = call(serve.port, "POST", "/gate/copy/refresh", json!({"id": id, "sha256": newer.sha256, "version": 8}));
    assert_eq!((code, &v["inUse"]), (409, &json!(true)), "{v}");
    let why = v["error"].as_str().unwrap();
    assert!(why.contains(&format!(" {job} is still running in it")) && why.contains(&format!("gate copy refresh {id} again")), "{v}");
    assert!(!first.exited_within(Duration::from_millis(300)), "a refused refresh stopped the Studio");
    assert_eq!(std::fs::read(&e.file).unwrap(), before, "a refused refresh wrote the file");
    let (code, v) = serve.gate(&["copy", "list"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!((copy(&v, id)["pid"].as_u64(), copy(&v, id)["version"].as_u64()), (Some(pid), Some(7)), "{v}");
    assert_eq!(serve.gate(&["studio", "down", id]).0, 0);
    drop(serve);
    let _ = std::fs::remove_dir_all(&home);
}

/// A refresh is refused (409 `inUse`) while a multiplayer test runs in the copy (more Studio
/// processes in its job), and nothing changes. Windows only: on a Mac gate doesn't track a
/// multiplayer test's Studios.
#[cfg(windows)]
#[test]
fn a_copy_refresh_is_refused_while_a_multiplayer_test_runs() {
    let home = tmp("refresh-mp").join(".gate");
    let c = Copies::new(&home);
    let older = cache_save(&c, 1, &save("Save7"), 7);
    let id = "refresh-mp";
    let e = c.create(&gate::copies::NewCopy { id: Some(id.into()), default_id: id.into(), place: 1, worktree: None, commit: None, project: None, made_by: None }, &older).unwrap();
    let newer = cache_save(&c, 1, &save("Save8"), 8);
    let gc_report = home.join("gc.txt");
    std::fs::write(PathBuf::from(format!("{}.fake-args", e.file.display())), format!("--grandchild\n{}\n", gc_report.display())).unwrap();
    let st = in_process(&home, Budget::default(), Arc::new(AtomicU64::new(64 * 1024)));
    let (code, v) = st.up(id);
    assert_eq!(code, 200, "{v}");
    let studio = Watch::new(v["pid"].as_u64().unwrap() as u32);
    assert!(st.copy_began(id));
    let start = Instant::now();
    while !gc_report.exists() {
        assert!(start.elapsed() < Duration::from_secs(20).mul_f64(scale()), "the copy's test process never started");
        std::thread::sleep(Duration::from_millis(50));
    }
    let before = std::fs::read(&e.file).unwrap();
    let (code, v) = st.refresh(id, &newer.sha256, Some(8));
    assert_eq!((code, &v["inUse"]), (409, &json!(true)), "{v}");
    assert!(v["error"].as_str().unwrap().contains("a multiplayer test runs in it"), "{v}");
    assert!(!studio.exited_within(Duration::from_millis(300)), "a refused refresh stopped the Studio");
    assert_eq!(std::fs::read(&e.file).unwrap(), before, "a refused refresh wrote the file");
    assert_eq!(c.get(id).unwrap().unwrap().base, older.sha256);
    drop(st);
    assert!(studio.exited_within(Duration::from_secs(10).mul_f64(scale())));
    let _ = std::fs::remove_dir_all(home.parent().unwrap());
}

/// A stand-in Studio version folder for gate's own Studio folder: the fake as the exe, a
/// settings file and a subfolder (what Studio's `Versions\version-*` holds). Returns the exe.
#[cfg(windows)]
fn fake_version(root: &Path) -> PathBuf {
    let v = root.join("Versions").join("version-test");
    std::fs::create_dir_all(v.join("content").join("sounds")).unwrap();
    let exe = v.join(fake_name());
    std::fs::copy(fake_studio(), &exe).unwrap();
    std::fs::write(v.join("AppSettings.xml"), b"<Settings/>").unwrap();
    std::fs::write(v.join("content").join("sounds").join("a.ogg"), b"ogg").unwrap();
    exe
}

/// A fake Windows session list (`gate::mute::Mixer`): never a real audio call. Records each
/// mute it is asked for, and fails the test on one outside gate's folder.
#[cfg(windows)]
#[derive(Default)]
struct FakeMixer {
    list: Vec<gate::mute::Session>,
    muted: Vec<u32>,
}

#[cfg(windows)]
impl gate::mute::Mixer for FakeMixer {
    fn sessions(&mut self) -> Result<Vec<gate::mute::Session>, String> {
        Ok(self.list.clone())
    }
    fn mute(&mut self, key: usize, folder: &gate::mute::Folder) -> Result<bool, String> {
        let s = &mut self.list[key];
        assert!(folder.holds_session(&s.id), "asked to mute {} outside gate's folder", s.id);
        s.muted = true;
        self.muted.push(s.pid);
        Ok(true)
    }
}

/// A session as Windows names it: the process's program in the kernel's form.
#[cfg(windows)]
fn session_of(key: usize, pid: u32) -> gate::mute::Session {
    let image = gate::runner::image_path(pid, true).unwrap();
    let id = format!("{{0.0.0.00000000}}.{{8b5a7d1e-0000-0000-0000-000000000001}}|{image}%b{{00000000-0000-0000-0000-000000000000}}");
    gate::mute::Session { key, pid, id, image: Some(image), muted: false }
}

#[cfg(windows)]
fn command_line(pid: u32) -> String {
    gate::runner::list_processes_named(&fake_name()).unwrap().into_iter().find(|(p, _)| *p == pid).map(|(_, l)| l).unwrap_or_default()
}

/// Copies start from gate's own Studio folder (links to Studio's version folder) and only their
/// sessions are muted; `--sound` starts from Studio's normal folder and is never muted.
#[cfg(windows)]
#[test]
fn copies_start_from_gates_own_studio_folder_and_only_their_sessions_are_muted() {
    let home = tmp("own-folder").join(".gate");
    let exe = fake_version(home.parent().unwrap());
    let c = Copies::new(&home);
    register(&c, "quiet", None);
    register(&c, "loud", None);
    let free_ram: gate::studios::FreeRam = Arc::new(|| Ok(64 * 1024));
    let mut cfg = Config::new(Budget::default(), free_ram);
    cfg.exe = Some(exe.clone());
    cfg.desktop = TEST_DESKTOP.into();
    cfg.studio_root = Some(gate::studio_dir::root(&home));
    let st = Studios::new(Copies::new(&home), cfg);
    let state = |id: &str| st.list().1["copies"].as_array().unwrap().iter().find(|c| c["id"] == id).unwrap().clone();

    let (code, v) = st.up("quiet");
    assert_eq!(code, 200, "{v}");
    assert_eq!(v["sound"], "pending", "{v}");
    let quiet = v["pid"].as_u64().unwrap() as u32;
    let own = gate::studio_dir::root(&home).join("version-test");
    let program = gate::runner::image_path(quiet, false).unwrap();
    assert!(gate::studio_dir::inside(Path::new(&program), &own), "{program} isn't in {}", own.display());
    assert!(command_line(quiet).contains("studio-win"), "{}", command_line(quiet));
    assert!(own.join("content").join("sounds").join("a.ogg").is_file(), "the subfolder's files are linked into a real folder");

    let (code, v) = st.up_with("loud", true, false);
    assert_eq!(code, 200, "{v}");
    assert_eq!(v["sound"], "on", "{v}");
    let loud = v["pid"].as_u64().unwrap() as u32;
    let program = gate::runner::image_path(loud, false).unwrap();
    assert!(gate::studio_dir::inside(Path::new(&program), exe.parent().unwrap()), "--sound starts from the normal folder: {program}");

    // no session yet: still pending
    let mut mixer = FakeMixer::default();
    st.mute_pass(Ok(&mut mixer), false);
    assert_eq!(state("quiet")["sound"], "pending");
    // both open audio (and the person's own Studio would too: the --sound one stands for a
    // program outside gate's folder); only the copy's is muted
    mixer.list = vec![session_of(0, quiet), session_of(1, loud)];
    st.mute_pass(Ok(&mut mixer), false);
    assert_eq!(mixer.muted, [quiet], "only the copy from gate's folder");
    let q = state("quiet");
    assert_eq!(q["sound"], "muted", "{q}");
    assert!(q["soundNote"].is_null(), "{q}");
    let l = state("loud");
    assert_eq!(l["sound"], "on", "{l}");
    assert!(l["soundNote"].as_str().unwrap().contains("--sound"), "{l}");
    // asking again for the other choice says it was left as it is
    let (_, v) = st.up_with("quiet", true, false);
    assert!(v["note"].as_str().unwrap().contains("--sound"), "{v}");
    assert_eq!(v["alreadyUp"], true);

    st.stop_all();
    drop(st);
    let (_, list) = Studios::new(Copies::new(&home), Config::new(Budget::default(), Arc::new(|| Ok(64 * 1024)))).list();
    assert!(list["copies"][0]["sound"].is_null(), "a copy with no Studio has no sound: {list}");
    let _ = std::fs::remove_dir_all(home.parent().unwrap());
}

/// A serve in this process whose Studios start from gate's own folder, made from a stand-in
/// version folder; `change` sets what else its test needs.
#[cfg(windows)]
fn muted_serve(home: &Path, ids: &[&str], change: impl FnOnce(&mut Config)) -> (Studios, PathBuf) {
    let exe = fake_version(home.parent().unwrap());
    let c = Copies::new(home);
    for id in ids {
        register(&c, id, None);
    }
    std::fs::create_dir_all(home.join("logs")).unwrap();
    let free_ram: gate::studios::FreeRam = Arc::new(|| Ok(64 * 1024));
    let mut cfg = Config::new(Budget::default(), free_ram);
    cfg.exe = Some(exe.clone());
    cfg.desktop = TEST_DESKTOP.into();
    cfg.boot_timeout = Duration::from_millis(600);
    cfg.log_dir = Some(home.join("logs"));
    cfg.studio_root = Some(gate::studio_dir::root(home));
    change(&mut cfg);
    (Studios::new(Copies::new(home), cfg), exe)
}

#[cfg(windows)]
fn state_of(st: &Studios, id: &str) -> Value {
    st.list().1["copies"].as_array().unwrap().iter().find(|c| c["id"] == id).unwrap().clone()
}

#[cfg(windows)]
fn pid_of(v: &Value) -> u32 {
    v["pid"].as_u64().unwrap_or_else(|| panic!("no pid: {v}")) as u32
}

/// The folder a Studio runs from.
#[cfg(windows)]
fn runs_in(pid: u32) -> PathBuf {
    Path::new(&gate::runner::image_path(pid, false).unwrap()).parent().unwrap().to_path_buf()
}

/// Lets the Studio held for `id` run into its boot timeout; returns the copy as it is then.
#[cfg(windows)]
fn time_out(st: &Studios, id: &str) -> Value {
    let w = Watch::new(pid_of(&state_of(st, id)));
    std::thread::sleep(Duration::from_millis(700));
    st.tick();
    assert!(w.exited_within(Duration::from_secs(10).mul_f64(scale())), "{id}'s Studio wasn't killed");
    state_of(st, id)
}

/// Muted starts that keep hanging never end in one with sound: each boot is two starts from gate's
/// own folder, then it fails and says so. However often that happens, the next start is muted again.
#[cfg(windows)]
#[test]
fn muted_starts_that_keep_failing_never_end_in_one_with_sound() {
    let home = tmp("own-never").join(".gate");
    let (st, _) = muted_serve(&home, &["a", "b", "c"], |_| ());
    let own = gate::studio_dir::root(&home).join("version-test");
    for id in ["a", "b", "c"] {
        let (code, v) = st.up(id);
        assert_eq!(code, 200, "{v}");
        assert_eq!((&v["sound"], &v["warnings"]), (&json!("pending"), &json!([])), "{v}");
        let first = pid_of(&v);
        assert_eq!(runs_in(first), own);
        let s = time_out(&st, id);
        assert_eq!((&s["state"], &s["sound"]), (&json!("booting"), &json!("pending")), "{s}");
        let second = pid_of(&s);
        assert_ne!(second, first);
        assert_eq!(runs_in(second), own, "nothing is wrong with the folder, so it stays");
        let mut mixer = FakeMixer { list: vec![session_of(0, second)], ..FakeMixer::default() };
        st.mute_pass(Ok(&mut mixer), false);
        assert_eq!(mixer.muted, [second], "the retry is muted");
        let s = time_out(&st, id);
        assert_eq!(s["state"], "down", "no third start: {s}");
        let k = s["lastKill"].as_str().unwrap();
        assert!(k.contains("twice") && k.contains("gate never starts it with sound by itself") && k.contains("gate doctor"), "{k}");
    }
    assert_eq!(st.list().1["audible"], json!([]));
    let (events, _) = st.events.since(0);
    let texts: Vec<&str> = events.iter().map(|e| e.text.as_str()).collect();
    for part in [
        "copy a: boot timeout after 0.6 s (start 1, from gate's own Studio folder, muted); starting it once more, from gate's own Studio folder again, so it stays muted (start 2)",
        "copy a: Studio starting again (boot retry, start 2, from gate's own Studio folder, muted)",
    ] {
        assert!(texts.iter().any(|t| t.contains(part)), "no event {part:?} in {texts:#?}");
    }
    assert!(!texts.iter().any(|t| t.contains("normal folder") || t.contains("start 3")), "{texts:#?}");
    st.stop_all();
    drop(st);
    let _ = std::fs::remove_dir_all(home.parent().unwrap());
}

/// A boot that hangs because gate's own Studio folder is broken (a file went missing, or Studio's
/// log says it doesn't find its files) is retried from a new folder, muted.
#[cfg(windows)]
#[test]
fn a_broken_studio_folder_is_made_again_and_the_retry_is_muted() {
    let home = tmp("own-mend").join(".gate");
    let load = Arc::new(AtomicU64::new(10));
    let l2 = load.clone();
    let (st, _) = muted_serve(&home, &["a", "b", "c"], move |c| {
        c.cpu_load = Arc::new(move || Some(l2.load(Ordering::Relaxed) as f64));
        c.boot_max = Duration::from_millis(1300);
    });
    let root = gate::studio_dir::root(&home);
    let sound = |dir: &str| root.join(dir).join("content").join("sounds").join("a.ogg");
    let (code, v) = st.up("a");
    assert_eq!(code, 200, "{v}");
    assert_eq!(runs_in(pid_of(&v)), root.join("version-test"));
    std::fs::remove_file(sound("version-test")).unwrap();
    let s = time_out(&st, "a");
    assert_eq!((&s["state"], &s["sound"]), (&json!("booting"), &json!("pending")), "{s}");
    // beside the old one, which the hanging Studio still ran from
    assert_eq!(runs_in(pid_of(&s)), root.join("version-test.2"));
    assert!(sound("version-test.2").is_file());
    let k = s["lastKill"].as_str().unwrap();
    assert!(k.contains("a.ogg is missing") && k.contains("made a new one") && k.contains("start 2, from gate's own Studio folder, muted"), "{k}");
    assert!(st.copy_began("a"));

    // the folder holds every file, but Studio says it doesn't find them: a full CPU doesn't hide it
    load.store(99, Ordering::Relaxed);
    let (code, v) = st.up("b");
    assert_eq!(code, 200, "{v}");
    let dir = runs_in(pid_of(&v));
    assert_eq!(dir, root.join("version-test.2"), "the new folder is the one in use");
    let gone = format!("[FLog::Error] Asset folder path {}/content doesn't exist", dir.display().to_string().replace('\\', "/"));
    studio_log(&home.join("logs"), "1", &Copies::new(&home).file("b"), &[STARTING[0], &gone]);
    // the log is seen, then nothing new comes
    st.tick();
    let s = time_out(&st, "b");
    assert_eq!(s["state"], "booting", "{s}");
    let now = runs_in(pid_of(&s));
    assert!(now != dir && gate::studio_dir::inside(&now, &root), "{}", now.display());
    assert!(s["lastKill"].as_str().unwrap().contains("didn't find its files"), "{s}");
    assert_eq!(state_of(&st, "a")["state"], "up", "a copy that runs from the old folder stays");
    assert!(st.copy_began("b"));

    // a file gone while the CPU is full, and Studio's log says nothing: no retry at the hard
    // limit, but the next start gets a whole folder
    let (code, v) = st.up("c");
    assert_eq!(code, 200, "{v}");
    let dir = runs_in(pid_of(&v));
    std::fs::remove_file(dir.join("content").join("sounds").join("a.ogg")).unwrap();
    std::thread::sleep(Duration::from_millis(700));
    st.tick();
    assert_eq!(state_of(&st, "c")["state"], "booting");
    let s = time_out(&st, "c");
    assert_eq!(s["state"], "down", "{s}");
    let k = s["lastKill"].as_str().unwrap();
    assert!(k.contains("slow rather than stuck") && k.contains("a.ogg is missing") && k.contains("made a new one"), "{k}");
    let (code, v) = st.up("c");
    assert_eq!((code, &v["sound"]), (200, &json!("pending")), "{v}");
    let now = runs_in(pid_of(&v));
    assert!(now != dir && now.join("content").join("sounds").join("a.ogg").is_file(), "{}", now.display());
    st.stop_all();
    drop(st);
    let _ = std::fs::remove_dir_all(home.parent().unwrap());
}

/// Two hang from a broken folder, and the second one's retry waits for the first one's sign-in: until
/// its turn no pass looks at the folder again, or says again that it was broken.
#[cfg(windows)]
#[test]
fn a_retry_that_waits_its_turn_leaves_the_studio_folder_alone() {
    const LOGIN: &str = "[FLog::StudioKeyEvents] login (automatic) [start]";
    let home = tmp("own-mend-turn").join(".gate");
    let minute = Duration::from_secs(60);
    let (st, _) = muted_serve(&home, &["a", "b"], |c| {
        c.start_turns = Some(gate::studios::StartTurns { limit: minute, settle: Duration::ZERO });
        c.sign_in_cap = minute;
    });
    let log = |name: &str, id: &str, pid: u32, lines: &[&str]| {
        let names = format!("[FLog::UIThreadNotifier] Constructing UIThreadNotifier for process '{pid}' with id 'x'");
        studio_log(&home.join("logs"), name, &Copies::new(&home).file(id), &[&[names.as_str(), LOGIN], lines].concat());
    };
    let pid = |id: &str| pid_of(&state_of(&st, id));
    let old = ["a", "b"].map(|id| {
        let (code, v) = st.up(id);
        assert_eq!(code, 200, "{v}");
        log(id, id, pid_of(&v), &[SIGNED_IN]);
        pid_of(&v)
    });
    let root = gate::studio_dir::root(&home);
    std::fs::remove_file(root.join("version-test").join("content").join("sounds").join("a.ogg")).unwrap();
    std::thread::sleep(Duration::from_millis(700));
    let warned = || st.events.json_since(0).to_string().matches("was broken (").count();
    let t = Instant::now();
    while pid("a") == old[0] {
        assert!(t.elapsed() < minute, "a never started again: {}", state_of(&st, "a"));
        st.tick();
    }
    let new = pid("a");
    log("a2", "a", new, &[]);
    let before = warned();
    assert!(before > 0, "{}", st.events.json_since(0));
    for _ in 0..3 {
        st.tick();
    }
    assert_eq!((pid("a"), pid("b")), (new, old[1]), "b waits");
    assert_eq!(warned(), before, "looked again: {}", st.events.json_since(0));
    log("a2", "a", new, &[SIGNED_IN]);
    let t = Instant::now();
    while pid("b") == old[1] {
        assert!(t.elapsed() < minute, "b never started again: {}", state_of(&st, "b"));
        st.tick();
    }
    assert_eq!(runs_in(pid("b")), root.join("version-test.2"));
    st.stop_all();
    drop(st);
    let _ = std::fs::remove_dir_all(home.parent().unwrap());
}

/// With no own Studio folder to be had a start fails, with the reason, and nothing runs; it works
/// again as soon as the cause is gone. Only `--sound` starts one with sound, and says so loudly.
#[cfg(windows)]
#[test]
fn a_start_that_cant_be_muted_fails_and_only_sound_asked_for_is_heard() {
    let home = tmp("own-none").join(".gate");
    let (st, exe) = muted_serve(&home, &["a", "loud"], |_| ());
    let root = gate::studio_dir::root(&home);
    std::fs::write(&root, b"in the way").unwrap();
    let (code, v) = st.up("a");
    assert_eq!(code, 500, "{v}");
    let e = v["error"].as_str().unwrap();
    assert!(e.contains("can't start this hidden Studio muted, so it started none") && e.contains("studio-win") && e.contains("moved away") && e.contains("--sound"), "{e}");
    assert_eq!((&state_of(&st, "a")["state"], &st.list().1["audible"]), (&json!("down"), &json!([])));

    let (code, v) = st.up_with("loud", true, false);
    assert_eq!(code, 200, "{v}");
    assert_eq!(runs_in(pid_of(&v)), exe.parent().unwrap());
    assert_eq!(v["sound"], "on", "{v}");
    assert!(v["warnings"][0].as_str().unwrap().contains("can be heard on this computer"), "{v}");
    let a = &st.list().1["audible"];
    assert_eq!((a.as_array().unwrap().len(), &a[0]["id"], &a[0]["sound"]), (1, &json!("loud"), &json!("on")), "{a}");
    let (events, _) = st.events.since(0);
    assert!(events.iter().any(|e| e.text.contains("copy loud's hidden Studio starts with sound")), "serve's log says so too");

    std::fs::remove_file(&root).unwrap();
    let (code, v) = st.up("a");
    assert_eq!((code, &v["sound"]), (200, &json!("pending")), "nothing is remembered: {v}");
    st.stop_all();
    drop(st);
    let _ = std::fs::remove_dir_all(home.parent().unwrap());
}

/// A boot past its timeout gets more time while the PC's CPU is full or its log says new things;
/// at the hard limit it ends, with no retry, and the next start is muted as ever. The person's
/// full CPU says nothing about gate's folder.
#[cfg(windows)]
#[test]
fn a_slow_boot_on_a_busy_pc_gets_more_time_up_to_a_hard_limit() {
    let home = tmp("own-busy").join(".gate");
    let load = Arc::new(AtomicU64::new(99));
    let (l2, dot) = (load.clone(), home.clone());
    let (st, _) = muted_serve(&home, &["a", "b"], move |c| {
        c.cpu_load = Arc::new(move || Some(l2.load(Ordering::Relaxed) as f64));
        c.boot_max = Duration::from_secs(3);
        c.sign_in_settle = Duration::ZERO; // its login just through puts no stop off here
        c.roblox_dir = None;
        c.log_dir = Some(dot.join("logs"));
    });
    // a: the CPU is full
    let (code, v) = st.up("a");
    let began = Instant::now(); // its boot began before this
    assert_eq!(code, 200, "{v}");
    let pid = v["pid"].clone();
    std::thread::sleep(Duration::from_millis(700));
    st.tick();
    let s = state_of(&st, "a");
    assert_eq!((&s["pid"], &s["state"]), (&pid, &json!("booting")), "{s}");
    let n = s["note"].as_str().unwrap();
    assert!(n.starts_with("still booting after 0.6 s") && n.contains("99% busy") && n.contains("up to 3 s"), "{n}");
    std::thread::sleep(Duration::from_millis(3100).saturating_sub(began.elapsed()));
    st.tick();
    let s = state_of(&st, "a");
    assert_eq!(s["state"], "down", "no retry at the hard limit: {s}");
    let k = s["lastKill"].as_str().unwrap();
    assert!(k.starts_with("boot timeout:") && k.contains("99% busy") && k.contains("slow rather than stuck") && k.contains("gate doctor") && k.contains("bootMaxSecs"), "{k}");
    assert!(!k.contains("sound") && !k.contains("was broken"), "{k}");

    // b: the CPU is free, its log goes on, then stops
    load.store(10, Ordering::Relaxed);
    let (code, v) = st.up("b");
    assert_eq!((code, &v["sound"]), (200, &json!("pending")), "{v}");
    let pid = v["pid"].clone();
    let file = Copies::new(&home).file("b");
    studio_log(&home.join("logs"), "1", &file, &STARTING);
    st.tick();
    std::thread::sleep(Duration::from_millis(700));
    studio_log(&home.join("logs"), "1", &file, &[STARTING[0], STARTING[1], SIGNED_IN]);
    st.tick();
    let s = state_of(&st, "b");
    assert_eq!((&s["pid"], &s["state"]), (&pid, &json!("booting")), "{s}");
    assert!(s["note"].as_str().unwrap().contains("log still showed new steps"), "{s}");
    let s = time_out(&st, "b");
    assert_eq!((&s["state"], &s["sound"]), (&json!("booting"), &json!("pending")), "stuck: started once more, muted: {s}");
    assert_ne!(s["pid"], pid);
    st.stop_all();
    drop(st);
    let _ = std::fs::remove_dir_all(home.parent().unwrap());
}

/// A slow first boot from gate's own Studio folder (the first start of a newly updated Studio,
/// say) is retried from gate's folder, so the copy boots muted: no start from the normal folder,
/// and nothing says it isn't muted.
#[cfg(windows)]
#[test]
fn a_slow_first_boot_from_gates_folder_retries_muted_and_boots_muted() {
    let home = tmp("own-slow").join(".gate");
    let exe = fake_version(home.parent().unwrap());
    let c = Copies::new(&home);
    register(&c, "lag", None);
    let free_ram: gate::studios::FreeRam = Arc::new(|| Ok(64 * 1024));
    let mut cfg = Config::new(Budget::default(), free_ram);
    cfg.exe = Some(exe.clone());
    cfg.desktop = TEST_DESKTOP.into();
    cfg.boot_timeout = Duration::from_millis(600);
    cfg.log_dir = Some(home.join("logs"));
    cfg.studio_root = Some(gate::studio_dir::root(&home));
    let st = Studios::new(Copies::new(&home), cfg);
    let state = |id: &str| st.list().1["copies"].as_array().unwrap().iter().find(|c| c["id"] == id).unwrap().clone();
    let normal = |pid: u32| gate::studio_dir::inside(Path::new(&gate::runner::image_path(pid, false).unwrap()), exe.parent().unwrap());

    let (code, v) = st.up("lag");
    assert_eq!(code, 200, "{v}");
    let first = v["pid"].as_u64().unwrap() as u32;
    assert!(!normal(first));
    let w = Watch::new(first);
    std::thread::sleep(Duration::from_millis(700));
    st.tick();
    assert!(w.exited_within(Duration::from_secs(10).mul_f64(scale())), "the first Studio wasn't killed");
    let s = state("lag");
    assert_eq!(s["state"], "booting", "{s}");
    assert_eq!(s["sound"], "pending", "{s}");
    assert!(!s["soundNote"].as_str().unwrap_or("").contains("normal folder"), "{s}");
    let retry = s["pid"].as_u64().unwrap() as u32;
    assert_ne!(retry, first);
    assert!(!normal(retry), "the retry starts from gate's own folder");
    assert!(s["lastKill"].as_str().unwrap().contains("(start 1, from gate's own Studio folder, muted)"), "{s}");
    assert!(s["lastKill"].as_str().unwrap().contains("start 2, from gate's own Studio folder, muted"), "{s}");
    let mut mixer = FakeMixer { list: vec![session_of(0, retry)], ..FakeMixer::default() };
    st.mute_pass(Ok(&mut mixer), false);
    assert_eq!(mixer.muted, [retry]);
    // the retry boots
    assert!(st.copy_began("lag"));
    let s = state("lag");
    assert_eq!(s["state"], "up", "{s}");
    assert_eq!(s["sound"], "muted", "{s}");
    let rw = Watch::new(retry);
    std::thread::sleep(Duration::from_millis(700));
    st.tick();
    assert!(!rw.exited_within(Duration::from_millis(100)), "an up copy was killed");
    let (events, _) = st.events.since(0);
    let texts: Vec<&str> = events.iter().map(|e| e.text.as_str()).collect();
    assert!(texts.iter().any(|t| t.contains("copy lag: Studio starting again (boot retry, start 2, from gate's own Studio folder, muted)")), "{texts:#?}");
    assert!(!texts.iter().any(|t| t.contains("normal folder")), "{texts:#?}");
    // the next start still goes to gate's folder
    st.down("lag");
    let (code, v) = st.up("lag");
    assert_eq!(code, 200, "{v}");
    assert_eq!(v["sound"], "pending", "{v}");
    assert!(!normal(v["pid"].as_u64().unwrap() as u32));
    st.stop_all();
    drop(st);
    let _ = std::fs::remove_dir_all(home.parent().unwrap());
}

/// A start under the Studios lock never makes gate's own Studio folder (seconds of linking): the
/// watchdog makes it before the retry, outside the lock. When it can't (Roblox is still putting
/// files into Studio's own folder), the retry is refused with the reason: never one with sound.
#[cfg(windows)]
#[test]
fn a_boot_retry_never_makes_gates_studio_folder_under_the_lock() {
    let home = tmp("own-retry-ready").join(".gate");
    let (st, exe) = muted_serve(&home, &["late"], |c| c.studio_quiet = Duration::from_secs(3600));
    let root = gate::studio_dir::root(&home);
    // made before Studio's folder changed
    gate::studio_dir::prepare(&exe, &root, Duration::ZERO).unwrap();
    let (code, v) = st.up("late");
    assert_eq!((code, &v["sound"]), (200, &json!("pending")), "{v}");
    std::fs::write(exe.parent().unwrap().join("added.dll"), b"dll").unwrap();
    let s = time_out(&st, "late");
    assert_eq!(s["state"], "down", "{s}");
    let k = s["lastKill"].as_str().unwrap();
    assert!(k.contains("couldn't start") && k.contains("muted, so it started none") && k.contains("may still be installing Studio"), "{k}");
    assert!(!root.join("version-test").join("added.dll").exists() && !root.join("version-test.2").exists(), "nothing was made");
    // the next start says the same, at once
    let (code, v) = st.up("late");
    assert_eq!((code, &v["retry"], &v["waitingFor"]), (409, &json!(true), &json!("install")), "{v}");
    assert!(v["error"].as_str().unwrap().contains("may still be installing Studio"), "{v}");
    st.stop_all();
    drop(st);
    let _ = std::fs::remove_dir_all(home.parent().unwrap());
}

/// The watchdog makes gate's own Studio folder for a boot retry when the Studio that is current then
/// has none that will do, though nothing is wrong with the one the hung Studio ran from: for a copy
/// adopted from a serve that had no such folder, and for one whose folder is whole but out of date.
#[cfg(windows)]
#[test]
fn a_boot_retry_gets_gates_studio_folder_made_when_there_is_none() {
    let home = tmp("own-retry-made").join(".gate");
    let (old, _) = muted_serve(&home, &["late", "old"], |c| c.studio_root = None);
    let (code, v) = old.up("late");
    assert_eq!(code, 200, "{v}");
    let first = pid_of(&v);
    old.hand_over().unwrap();
    drop(old);
    let (st, _) = {
        let free_ram: gate::studios::FreeRam = Arc::new(|| Ok(64 * 1024));
        let exe = runs_in(first).join(fake_name());
        let mut cfg = Config::new(Budget::default(), free_ram);
        cfg.exe = Some(exe.clone());
        cfg.desktop = TEST_DESKTOP.into();
        cfg.boot_timeout = Duration::from_millis(600);
        cfg.log_dir = Some(home.join("logs"));
        cfg.studio_root = Some(gate::studio_dir::root(&home));
        (Studios::new(Copies::new(&home), cfg), exe)
    };
    let root = gate::studio_dir::root(&home);
    let v = st.adopt_handover();
    assert_eq!((&v[0]["adopted"], &v[0]["state"]), (&json!(true), &json!("booting")), "{v:?}");
    assert!(!root.exists());
    let s = time_out(&st, "late");
    assert_eq!((&s["state"], &s["sound"]), (&json!("booting"), &json!("pending")), "{s}");
    assert_ne!(pid_of(&s), first);
    assert_eq!(runs_in(pid_of(&s)), root.join("version-test"));
    assert!(st.copy_began("late"));

    // every file of Studio's is there, so `studio_dir::check` finds nothing, but no start takes it
    let (code, v) = st.up("old");
    assert_eq!(code, 200, "{v}");
    assert_eq!(runs_in(pid_of(&v)), root.join("version-test"));
    std::fs::remove_file(root.join("version-test").join(gate::studio_dir::MADE)).unwrap();
    let s = time_out(&st, "old");
    assert_eq!((&s["state"], &s["sound"]), (&json!("booting"), &json!("pending")), "{s}");
    assert_eq!(runs_in(pid_of(&s)), root.join("version-test.2"));
    st.stop_all();
    drop(st);
    let _ = std::fs::remove_dir_all(home.parent().unwrap());
}

/// A Windows audio call that hangs never holds the Studios lock: while a mute pass waits on
/// the session list, the copy list answers and a copy stops; the pass then ends as usual.
#[cfg(windows)]
#[test]
fn a_hung_audio_call_never_holds_the_studios_lock() {
    struct Hung(std::sync::mpsc::Receiver<()>);
    impl gate::mute::Mixer for Hung {
        fn sessions(&mut self) -> Result<Vec<gate::mute::Session>, String> {
            let _ = self.0.recv();
            Ok(vec![])
        }
        fn mute(&mut self, _: usize, _: &gate::mute::Folder) -> Result<bool, String> {
            panic!("nothing to mute")
        }
    }
    let home = tmp("hung-mixer").join(".gate");
    let exe = fake_version(home.parent().unwrap());
    let c = Copies::new(&home);
    register(&c, "quiet", None);
    let free_ram: gate::studios::FreeRam = Arc::new(|| Ok(64 * 1024));
    let mut cfg = Config::new(Budget::default(), free_ram);
    cfg.exe = Some(exe);
    cfg.desktop = TEST_DESKTOP.into();
    cfg.studio_root = Some(gate::studio_dir::root(&home));
    let st = Arc::new(Studios::new(Copies::new(&home), cfg));
    let (code, v) = st.up("quiet");
    assert_eq!(code, 200, "{v}");
    let (release, rx) = std::sync::mpsc::channel();
    let pass = {
        let st = st.clone();
        std::thread::spawn(move || st.mute_pass(Ok(&mut Hung(rx)), false))
    };
    std::thread::sleep(Duration::from_millis(200));
    assert!(!pass.is_finished(), "the stand-in audio call is still hanging");
    let start = Instant::now();
    let (code, list) = st.list();
    assert_eq!(code, 200, "{list}");
    let (code, v) = st.down("quiet");
    assert_eq!(code, 200, "{v}");
    assert!(start.elapsed() < Duration::from_secs(10).mul_f64(scale()), "list and down waited on the audio call");
    drop(release);
    pass.join().unwrap();
    st.stop_all();
    drop(st);
    let _ = std::fs::remove_dir_all(home.parent().unwrap());
}

// ---------------------------------------------------------------------------------------------
// The queue and idle reclaim (design shared-studios.md, "Built: queue and idle reclaim")

/// In-process Studios with the queue's and reclaim's clocks in milliseconds: serve holds a
/// waiter at most `poll`, forgets an entry nobody renews after `keep`.
fn queued(home: &Path, budget: Budget, reclaim: gate::runner::ReclaimLimits, keep: Duration) -> Arc<Studios> {
    let free_ram: gate::studios::FreeRam = Arc::new(|| Ok(64 * 1024));
    let mut cfg = Config::new(budget, free_ram);
    cfg.exe = Some(supervised_fake());
    cfg.desktop = TEST_DESKTOP.into();
    cfg.reclaim = reclaim;
    cfg.queue_keep = keep;
    cfg.queue_poll = Duration::from_millis(300);
    // a waiter has waited a whole pass (reclaim's due) once in line this long
    cfg.watchdog_every = Duration::from_millis(300);
    Arc::new(Studios::new(Copies::new(home), cfg))
}

fn limits(linger: u64, play_idle: u64, world_quiet: u64) -> gate::runner::ReclaimLimits {
    gate::runner::ReclaimLimits { linger_ms: linger, play_idle_ms: play_idle, world_quiet_ms: world_quiet }
}

/// One slot, the watchdog's floors off.
fn one_slot(max: usize) -> Budget {
    Budget { max_studios: max, launch_estimate_mb: 100, min_free_after_launch_mb: 0, watchdog_floor_mb: 0, hard_floor_mb: 0, ..Budget::default() }
}

fn agent(name: &str) -> gate::requester::Requester {
    gate::requester::Requester { agent: Some(name.into()), ..Default::default() }
}

/// `gate studio up <id> --wait` as the CLI does it: asks again while serve answers with its
/// place in line.
fn waiter(st: &Arc<Studios>, id: &str, who: &str) -> std::thread::JoinHandle<(u16, Value)> {
    let (st, id, by) = (st.clone(), id.to_string(), agent(who));
    std::thread::spawn(move || loop {
        let r = st.up_wait(&id, false, false, Some(by.clone()));
        if r.0 == 409 && r.1["retry"] == true && r.1["queue"].is_object() {
            continue;
        }
        return r;
    })
}

fn queue_ids(st: &Studios) -> Vec<String> {
    st.list().1["queue"].as_array().unwrap().iter().map(|e| e["id"].as_str().unwrap().to_string()).collect()
}

fn until(what: &str, mut f: impl FnMut() -> bool) {
    let t = Instant::now();
    while !f() {
        assert!(t.elapsed() < Duration::from_secs(20).mul_f64(scale()), "never: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn up_began(st: &Studios, id: &str) -> Watch {
    let (code, v) = st.up(id);
    assert_eq!(code, 200, "{v}");
    assert!(st.copy_began(id));
    Watch::new(v["pid"].as_u64().unwrap() as u32)
}

fn copy_row(st: &Studios, id: &str) -> Value {
    st.list().1["copies"].as_array().unwrap().iter().find(|c| c["id"] == id).cloned().unwrap_or(Value::Null)
}

/// Runs one watchdog pass and one reclaim round, and waits for its stops.
fn reclaim_pass(st: &Arc<Studios>) -> bool {
    st.tick();
    match st.reclaim_round(Arc::new(gate::studios::NoGate)) {
        Some(h) => {
            h.join().unwrap();
            true
        }
        None => false,
    }
}

#[test]
fn studio_up_wait_queues_in_order_and_admits_when_a_slot_frees() {
    let home = tmp("q-order").join(".gate");
    let c = Copies::new(&home);
    for id in ["a", "b", "c"] {
        register(&c, id, None);
    }
    let st = queued(&home, one_slot(1), limits(0, 0, 0), Duration::from_secs(60));
    up_began(&st, "a");
    let b = waiter(&st, "b", "agent-b");
    until("b is in line", || queue_ids(&st) == ["b"]);
    let cw = waiter(&st, "c", "agent-c");
    until("c is in line behind b", || queue_ids(&st) == ["b", "c"]);
    let q = st.list().1["queue"].clone();
    assert_eq!((q[0]["position"].as_u64(), q[1]["position"].as_u64(), q[1]["waitingFor"].as_str(), q[1]["requester"]["label"].as_str()), (Some(1), Some(2), Some("slot"), Some("agent-c")), "{q}");
    assert_eq!(st.list().1["budget"]["queued"].as_u64(), Some(2));
    assert_eq!(st.down("a").0, 200);
    let (code, v) = b.join().unwrap();
    assert_eq!(code, 200, "the first in line gets the slot: {v}");
    assert!(v["waitedMs"].as_u64().is_some() && v["queuedAt"].is_string(), "{v}");
    until("c is first now", || queue_ids(&st) == ["c"]);
    assert_eq!(st.down("b").0, 200);
    let (code, v) = cw.join().unwrap();
    assert_eq!(code, 200, "{v}");
    assert!(queue_ids(&st).is_empty());
    drop(st);
    let _ = std::fs::remove_dir_all(home.parent().unwrap());
}

#[test]
fn a_waiting_studio_up_whose_cli_went_away_leaves_the_queue() {
    let home = tmp("q-gone").join(".gate");
    let c = Copies::new(&home);
    for id in ["a", "b", "c"] {
        register(&c, id, None);
    }
    let st = queued(&home, one_slot(1), limits(0, 0, 0), Duration::from_millis(300));
    up_began(&st, "a");
    // one ask, then the CLI is gone: nobody renews the place
    let (code, v) = st.up_wait("b", false, false, Some(agent("agent-b")));
    assert_eq!((code, v["queue"]["position"].as_u64()), (409, Some(1)), "{v}");
    assert_eq!(queue_ids(&st), ["b"]);
    until("the abandoned queue entry expires", || {
        st.tick();
        queue_ids(&st).is_empty()
    });
    // a gate test run whose CLI stopped polling: cancelled at once
    let (code, v) = st.up_in_line("c", false, false, Some(agent("agent-c")), &|| false, &|_| {});
    assert_eq!((code, &v["cancelled"]), (409, &json!(true)), "{v}");
    assert!(queue_ids(&st).is_empty());
    let (ev, _) = st.events.since(0);
    let texts: Vec<String> = ev.iter().map(|e| e.text.clone()).collect();
    assert!(texts.iter().any(|t| t.starts_with("cancelled copy b for agent-b")), "{texts:?}");
    assert!(texts.iter().any(|t| t.starts_with("cancelled copy c for agent-c") && t.contains("the CLI went away")), "{texts:?}");
    // the freed slot goes to whoever asks now
    assert_eq!(st.down("a").0, 200);
    assert_eq!(st.up("b").0, 200);
    drop(st);
    let _ = std::fs::remove_dir_all(home.parent().unwrap());
}

#[test]
fn an_old_cli_without_a_place_in_line_gets_409_retry_and_never_jumps_the_queue() {
    let home = tmp("q-old").join(".gate");
    let c = Copies::new(&home);
    for id in ["a", "b", "c"] {
        register(&c, id, None);
    }
    let st = queued(&home, one_slot(1), limits(0, 0, 0), Duration::from_secs(60));
    up_began(&st, "a");
    let (code, _) = st.up_wait("b", false, false, Some(agent("agent-b")));
    assert_eq!(code, 409);
    assert_eq!(st.down("a").0, 200);
    // a slot is free, but b is in line: an older CLI (no `wait`, no requester) waits behind it
    let (code, v) = st.up("c");
    assert_eq!((code, &v["retry"], v["waitingFor"].as_str()), (409, &json!(true), Some("slot")), "{v}");
    assert_eq!(v["queue"]["ahead"][0]["id"], "b", "{v}");
    assert!(v["error"].as_str().unwrap().contains("ahead"), "{v}");
    assert_eq!(queue_ids(&st), ["b"], "the older CLI takes no place");
    let (code, v) = st.up_wait("b", false, false, Some(agent("agent-b")));
    assert_eq!(code, 200, "{v}");
    drop(st);
    let _ = std::fs::remove_dir_all(home.parent().unwrap());
}

#[test]
fn a_waiting_request_reclaims_the_copy_idle_longest_and_its_owner_gets_it_back() {
    let home = tmp("q-reclaim").join(".gate");
    let c = Copies::new(&home);
    for id in ["a", "b", "c"] {
        register(&c, id, None);
    }
    let st = queued(&home, one_slot(2), limits(300, 60_000, 60_000), Duration::from_secs(60));
    let wa = up_began(&st, "a");
    let wb = up_began(&st, "b");
    std::thread::sleep(Duration::from_millis(400));
    st.touch("b", "push"); // b worked just now; a has been idle longest
    let cw = waiter(&st, "c", "agent-c");
    until("c waits for a slot", || queue_ids(&st) == ["c"]);
    // (a waiter has waited a whole pass after two ticks or `watchdog_every` in line)
    assert!(reclaim_pass(&st) || reclaim_pass(&st), "a round ran");
    assert!(wa.exited_within(Duration::from_secs(10).mul_f64(scale())), "the copy idle longest was stopped");
    assert!(!wb.exited_within(Duration::from_millis(100)), "the busy copy lives");
    let (code, v) = cw.join().unwrap();
    assert_eq!(code, 200, "the waiter got the freed slot: {v}");
    let a = copy_row(&st, "a");
    let kill = a["lastKill"].as_str().unwrap_or("");
    assert!(kill.starts_with("reclaimed for agent-c (waiting") && kill.contains("gate studio up a --wait"), "{a}");
    assert_eq!(copy_row(&st, "a")["state"], "down");
    // its owner brings it back: in line until a slot frees
    let back = waiter(&st, "a", "agent-a");
    until("a waits", || queue_ids(&st) == ["a"]);
    assert_eq!(st.down("b").0, 200);
    let (code, v) = back.join().unwrap();
    assert_eq!(code, 200, "{v}");
    drop(st);
    let _ = std::fs::remove_dir_all(home.parent().unwrap());
}

#[test]
fn reclaim_never_takes_a_playing_copy_until_the_play_is_stale() {
    let home = tmp("q-play").join(".gate");
    let c = Copies::new(&home);
    for id in ["a", "c"] {
        register(&c, id, None);
    }
    let st = queued(&home, one_slot(1), limits(200, 1500, 60_000), Duration::from_secs(60));
    let wa = up_began(&st, "a");
    let cw = waiter(&st, "c", "agent-c");
    until("c waits", || queue_ids(&st) == ["c"]);
    std::thread::sleep(Duration::from_millis(400));
    assert!(st.playing("a", gate::studios::PLAY_FROM_TEST_SERVER));
    assert!(!reclaim_pass(&st), "a fresh play is in use");
    assert!(!wa.exited_within(Duration::from_millis(100)));
    // the play goes on, nobody works in it: past the play limit it counts idle
    let t = Instant::now();
    while t.elapsed() < Duration::from_millis(1700) {
        assert!(st.playing("a", gate::studios::PLAY_FROM_TEST_SERVER));
        std::thread::sleep(Duration::from_millis(200));
    }
    assert!(reclaim_pass(&st), "a stale play is reclaimed");
    assert!(wa.exited_within(Duration::from_secs(10).mul_f64(scale())));
    assert_eq!(cw.join().unwrap().0, 200);
    drop(st);
    let _ = std::fs::remove_dir_all(home.parent().unwrap());
}

#[cfg(windows)]
#[test]
fn reclaim_never_takes_a_copy_with_a_multiplayer_test() {
    let home = tmp("q-multi").join(".gate");
    let c = Copies::new(&home);
    let a = register(&c, "a", None);
    register(&c, "c", None);
    let gc_report = home.join("gc.txt");
    std::fs::write(PathBuf::from(format!("{}.fake-args", a.file.display())), format!("--grandchild\n{}\n", gc_report.display())).unwrap();
    let st = queued(&home, one_slot(1), limits(200, 200, 200), Duration::from_secs(60));
    let wa = up_began(&st, "a");
    until("the multiplayer test's Studio started", || gc_report.exists());
    let (code, _) = st.up_wait("c", false, false, Some(agent("agent-c")));
    assert_eq!(code, 409);
    std::thread::sleep(Duration::from_millis(400));
    assert!(!reclaim_pass(&st), "a copy with a multiplayer test is in use");
    std::thread::sleep(Duration::from_millis(400));
    assert!(!reclaim_pass(&st));
    assert!(!wa.exited_within(Duration::from_millis(100)));
    assert_eq!(copy_row(&st, "a")["testProcesses"].as_u64(), Some(1));
    drop(st);
    let _ = std::fs::remove_dir_all(home.parent().unwrap());
}

#[test]
fn reclaim_never_takes_a_copy_with_recent_world_work_or_edits() {
    let home = tmp("q-world").join(".gate");
    let c = Copies::new(&home);
    for id in ["a", "c"] {
        register(&c, id, None);
    }
    let st = queued(&home, one_slot(1), limits(200, 60_000, 1500), Duration::from_secs(60));
    let wa = up_began(&st, "a");
    let cw = waiter(&st, "c", "agent-c");
    until("c waits", || queue_ids(&st) == ["c"]);
    st.touch("a", "world");
    std::thread::sleep(Duration::from_millis(400));
    assert!(!reclaim_pass(&st), "idle, but a world job came in lately");
    st.touch("a", "edit");
    std::thread::sleep(Duration::from_millis(400));
    assert!(!reclaim_pass(&st), "idle, but edited lately");
    assert!(!wa.exited_within(Duration::from_millis(50)));
    until("reclaimed after the quiet period", || reclaim_pass(&st));
    assert!(wa.exited_within(Duration::from_secs(10).mul_f64(scale())));
    assert_eq!(cw.join().unwrap().0, 200);
    drop(st);
    let _ = std::fs::remove_dir_all(home.parent().unwrap());
}

#[test]
fn an_mcp_touch_keeps_a_copy_from_being_reclaimed() {
    let home = tmp("q-touch").join(".gate");
    let c = Copies::new(&home);
    for id in ["a", "c"] {
        register(&c, id, None);
    }
    let st = queued(&home, one_slot(1), limits(600, 60_000, 60_000), Duration::from_secs(60));
    let wa = up_began(&st, "a");
    let cw = waiter(&st, "c", "agent-c");
    until("c waits", || queue_ids(&st) == ["c"]);
    let started = Instant::now();
    loop {
        let (code, v) = st.touch_request(&json!({"names": ["gate-a.rbxl"], "tool": "mcp__Roblox_Studio__execute_luau", "requester": {"agent": "agent-a"}}));
        assert_eq!((code, v["touched"][0].as_str()), (200, Some("a")), "{v}");
        if started.elapsed() >= Duration::from_secs(1) {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(!reclaim_pass(&st), "touched by MCP calls: in use");
    assert!(!wa.exited_within(Duration::from_millis(50)));
    assert_eq!(copy_row(&st, "a")["lastActivity"], "mcp");
    until("reclaimed once MCP touches stop", || reclaim_pass(&st));
    assert!(wa.exited_within(Duration::from_secs(10).mul_f64(scale())));
    assert_eq!(cw.join().unwrap().0, 200);
    drop(st);
    let _ = std::fs::remove_dir_all(home.parent().unwrap());
}

#[test]
fn the_queue_and_reclaims_show_in_the_copy_list_and_the_studio_log() {
    let home = tmp("q-log").join(".gate");
    let c = Copies::new(&home);
    for id in ["a", "c"] {
        register(&c, id, None);
    }
    let st = queued(&home, one_slot(1), limits(300, 60_000, 60_000), Duration::from_secs(60));
    st.events.log_to(&home);
    let wa = up_began(&st, "a");
    let cw = waiter(&st, "c", "agent-c");
    until("c waits", || queue_ids(&st) == ["c"]);
    let (_, list) = st.list();
    let e = &list["queue"][0];
    assert_eq!((e["id"].as_str(), e["kind"].as_str(), e["waitingFor"].as_str(), e["requester"]["agent"].as_str()), (Some("c"), Some("copy"), Some("slot"), Some("agent-c")), "{list}");
    assert_eq!(list["budget"]["queued"].as_u64(), Some(1), "{list}");
    assert_eq!(list["budget"]["reclaimLingerSecs"].as_u64(), Some(0), "{list}"); // 300 ms, in whole seconds
    std::thread::sleep(Duration::from_millis(400));
    assert!(reclaim_pass(&st));
    assert!(wa.exited_within(Duration::from_secs(10).mul_f64(scale())));
    assert_eq!(cw.join().unwrap().0, 200);
    assert!(st.list().1["queue"].as_array().unwrap().is_empty());
    let log = std::fs::read_to_string(home.join(gate::events::STUDIO_LOG)).unwrap();
    let lines: Vec<Value> = log.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    let of = |kind: &str| lines.iter().find(|l| l["event"] == kind).cloned().unwrap_or_else(|| panic!("no {kind} line in {log}"));
    assert_eq!(of("enqueue")["id"], "c", "{log}");
    let r = of("reclaim");
    assert!(r["victim"] == "a" && r["id"] == "c" && r["text"].as_str().unwrap().contains("agent-c"), "{r}");
    let a = of("admit");
    assert!(a["id"] == "c" && a["waitedMs"].is_u64(), "{a}");
    assert!(lines.iter().all(|l| l["at"].is_string()), "{log}");
    drop(st);
    let _ = std::fs::remove_dir_all(home.parent().unwrap());
}

/// A handover keeps reclaim's clocks: a copy edited before `gate serve stop --handover` isn't
/// reclaimable by the next serve until its world-quiet time is up; a handover file from an
/// older serve (no clocks) counts the copy as edited at adoption.
#[test]
fn a_handover_keeps_reclaims_clocks_and_an_older_file_counts_as_edited() {
    let home = tmp("q-handover").join(".gate");
    let c = Copies::new(&home);
    for id in ["a", "c"] {
        register(&c, id, None);
    }
    std::fs::write(format!("{}.fake-args", c.file("a").display()), "--sleep-ms\n600000\n").unwrap();
    let first = queued(&home, one_slot(1), limits(200, 60_000, 60_000), Duration::from_secs(60));
    let wa = up_began(&first, "a");
    first.touch("a", "edit");
    assert_eq!(first.hand_over().unwrap()["handedOver"], json!(["a"]));
    let file = gate::studios::handover_file(&home);
    let written: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    let a = &written["copies"][0];
    assert!(a["workedSecs"].is_u64() && a["worldSecs"].is_u64() && a["idleSecs"].is_u64(), "{a}");
    drop(first);
    // as written, then as an older serve writes it: no clocks (from the last handover's file,
    // whose job handle is the one in the Studio now)
    for older in [false, true] {
        let mut doc: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        if older {
            for k in ["workedSecs", "worldSecs", "idleSecs"] {
                doc["copies"][0].as_object_mut().unwrap().remove(k);
            }
        }
        std::fs::write(&file, serde_json::to_vec(&doc).unwrap()).unwrap();
        let st = queued(&home, one_slot(1), limits(200, 60_000, 60_000), Duration::from_secs(60));
        let adopted = st.adopt_handover();
        assert_eq!(adopted[0]["adopted"], true, "{adopted:?}");
        let cw = waiter(&st, "c", "agent-c");
        until("c waits", || queue_ids(&st) == ["c"]);
        std::thread::sleep(Duration::from_millis(600));
        assert!(!reclaim_pass(&st) && !reclaim_pass(&st), "edited before the handover: not reclaimable ({doc})");
        assert!(!wa.exited_within(Duration::from_millis(50)));
        // hand it on again for the next round (its process lives on)
        assert_eq!(st.hand_over().unwrap()["handedOver"], json!(["a"]));
        let next: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert!(next["copies"][0]["worldSecs"].is_u64(), "{next}");
        drop(st);
        let _ = cw.join();
    }
    // adopted once more and dropped: kill-on-close ends it
    let st = queued(&home, one_slot(1), limits(0, 0, 0), Duration::from_secs(60));
    assert_eq!(st.adopt_handover()[0]["adopted"], true);
    drop(st);
    assert!(wa.exited_within(Duration::from_secs(10).mul_f64(scale())));
    let _ = std::fs::remove_dir_all(home.parent().unwrap());
}

/// A waiter that panics while it waits (here its `on_wait`) still counts itself off its place,
/// so the place lapses at `queue_keep` instead of blocking the line for good.
#[test]
fn a_waiter_that_panics_leaves_no_place_held_for_ever() {
    let home = tmp("q-panic").join(".gate");
    let c = Copies::new(&home);
    for id in ["a", "c"] {
        register(&c, id, None);
    }
    let st = queued(&home, one_slot(1), limits(0, 0, 0), Duration::from_millis(300));
    up_began(&st, "a");
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| st.up_in_line("c", false, false, Some(agent("agent-c")), &|| true, &|_| panic!("on_wait panics"))));
    assert!(r.is_err());
    assert_eq!(queue_ids(&st), ["c"]);
    until("the abandoned queue entry expires", || {
        st.tick();
        queue_ids(&st).is_empty()
    });
    drop(st);
    let _ = std::fs::remove_dir_all(home.parent().unwrap());
}

/// The Gate half of a round whose `release` panics.
struct PanicRelease;

impl gate::studios::ReclaimGate for PanicRelease {
    fn claim(&self, candidates: &[String], pick: &mut dyn FnMut(&[String]) -> Vec<String>) -> Vec<String> {
        pick(candidates)
    }
    fn release(&self, _: &[String], _: &[String]) {
        panic!("release panics");
    }
    fn world_check(&self, _: &str, _: std::time::Duration) -> gate::studios::WorldCheck {
        gate::studios::WorldCheck::Clean
    }
}

/// A round's stop thread that panics still ends the round: the next waiter gets its reclaim.
#[test]
fn a_reclaim_round_that_panics_still_ends_and_the_next_one_runs() {
    let home = tmp("q-round-panic").join(".gate");
    let c = Copies::new(&home);
    for id in ["a", "b", "c", "d"] {
        register(&c, id, None);
    }
    let st = queued(&home, one_slot(2), limits(300, 60_000, 60_000), Duration::from_secs(60));
    let wa = up_began(&st, "a");
    let wb = up_began(&st, "b");
    std::thread::sleep(Duration::from_millis(400));
    st.touch("b", "push");
    let cw = waiter(&st, "c", "agent-c");
    until("c waits", || queue_ids(&st) == ["c"]);
    std::thread::sleep(Duration::from_millis(400));
    st.tick();
    let round = st.reclaim_round(Arc::new(PanicRelease)).expect("a round");
    assert!(round.join().is_err(), "its thread panicked");
    assert!(wa.exited_within(Duration::from_secs(10).mul_f64(scale())));
    assert_eq!(cw.join().unwrap().0, 200);
    std::thread::sleep(Duration::from_millis(400));
    let dw = waiter(&st, "d", "agent-d");
    until("d waits", || queue_ids(&st) == ["d"]);
    std::thread::sleep(Duration::from_millis(400));
    assert!(reclaim_pass(&st), "the panicked round ended: the next one runs");
    assert!(wb.exited_within(Duration::from_secs(10).mul_f64(scale())));
    assert_eq!(dw.join().unwrap().0, 200);
    drop(st);
    let _ = std::fs::remove_dir_all(home.parent().unwrap());
}

/// A place whose CLI went away (asked once, then nobody asks again) holds nothing from those
/// behind it until it lapses: the waiter behind it gets the reclaim and the slot.
#[test]
fn a_waiter_whose_cli_went_away_holds_back_nobody_behind_it() {
    let home = tmp("q-detached").join(".gate");
    let c = Copies::new(&home);
    for id in ["a", "b", "c"] {
        register(&c, id, None);
    }
    let st = queued(&home, one_slot(1), limits(200, 60_000, 60_000), Duration::from_secs(60));
    let wa = up_began(&st, "a");
    let (code, v) = st.up_wait("b", false, false, Some(agent("agent-b")));
    assert_eq!((code, v["queue"]["position"].as_u64()), (409, Some(1)), "{v}");
    std::thread::sleep(Duration::from_millis(2200));
    let cw = waiter(&st, "c", "agent-c");
    until("c waits behind b", || queue_ids(&st) == ["b", "c"]);
    std::thread::sleep(Duration::from_millis(400));
    assert!(reclaim_pass(&st), "reclaimed for c, the first waiter still asking");
    assert!(wa.exited_within(Duration::from_secs(10).mul_f64(scale())));
    let (code, v) = cw.join().unwrap();
    assert_eq!(code, 200, "{v}");
    assert_eq!(queue_ids(&st), ["b"], "b's place lapses later, at queue_keep");
    drop(st);
    let _ = std::fs::remove_dir_all(home.parent().unwrap());
}

/// A waiter is due a reclaim only once it has waited a whole watchdog pass: the tick right after
/// it joined counts as none (two ticks, or `watchdog_every` in line).
#[test]
fn a_waiter_that_just_joined_waits_a_whole_pass_before_a_reclaim() {
    let home = tmp("q-whole-pass").join(".gate");
    let c = Copies::new(&home);
    for id in ["a", "c"] {
        register(&c, id, None);
    }
    let free_ram: gate::studios::FreeRam = Arc::new(|| Ok(64 * 1024));
    let mut cfg = Config::new(one_slot(1), free_ram);
    cfg.exe = Some(supervised_fake());
    cfg.desktop = TEST_DESKTOP.into();
    cfg.reclaim = limits(200, 60_000, 60_000);
    cfg.queue_keep = Duration::from_secs(60);
    cfg.queue_poll = Duration::from_millis(300);
    cfg.watchdog_every = Duration::from_secs(600);
    let st = Arc::new(Studios::new(Copies::new(&home), cfg));
    let wa = up_began(&st, "a");
    std::thread::sleep(Duration::from_millis(400));
    let cw = waiter(&st, "c", "agent-c");
    until("c waits", || queue_ids(&st) == ["c"]);
    assert!(!reclaim_pass(&st), "one tick since it joined: no whole pass yet");
    assert!(!wa.exited_within(Duration::from_millis(50)));
    assert!(reclaim_pass(&st), "the second tick: reclaimed");
    assert!(wa.exited_within(Duration::from_secs(10).mul_f64(scale())));
    assert_eq!(cw.join().unwrap().0, 200);
    drop(st);
    let _ = std::fs::remove_dir_all(home.parent().unwrap());
}

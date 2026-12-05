//! Copy Studios through `gate serve`, end to end, with `examples/gate-fake-studio.rs` standing
//! in for Studio (`GATE_STUDIO_EXE`). Never starts Studio, never shows a window (the fake is a
//! windowless GUI-subsystem program, started on a private desktop), listens on 127.0.0.1 only,
//! and uses a temporary home, never ~/.gate.
#![cfg(windows)]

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

fn fake_studio() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    let profile = exe.parent().unwrap().parent().unwrap();
    let fake = profile.join("examples").join("gate-fake-studio.exe");
    assert!(
        fake.is_file(),
        "{} is missing: run plain `cargo test` (it builds examples), or `cargo build --example gate-fake-studio` first",
        fake.display()
    );
    fake
}

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("gate-it-studios-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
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

/// A handle to wait on, opened while the process surely lives.
struct Watch(windows::Win32::Foundation::HANDLE);

impl Watch {
    fn new(pid: u32) -> Watch {
        use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE};
        Watch(unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) }.expect("open process to watch"))
    }

    fn exited_within(&self, timeout: Duration) -> bool {
        use windows::Win32::Foundation::WAIT_OBJECT_0;
        use windows::Win32::System::Threading::WaitForSingleObject;
        unsafe { WaitForSingleObject(self.0, timeout.as_millis() as u32) == WAIT_OBJECT_0 }
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

/// The fake started outside gate (as an earlier serve's leftover would be), naming `file`.
fn stray(file: &Path) -> Child {
    use std::os::windows::process::CommandExt;
    Command::new(fake_studio())
        .arg(file)
        .args(["--sleep-ms", "60000"])
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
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
    let port = free_port();
    let child = Command::new(env!("CARGO_BIN_EXE_gate"))
        .args(["serve", "--project"])
        .arg(&project)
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
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let s = Serve { child, port, home: home.to_path_buf() };
    let start = Instant::now();
    while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
        assert!(start.elapsed() < Duration::from_secs(20).mul_f64(scale()), "gate serve didn't start");
        std::thread::sleep(Duration::from_millis(50));
    }
    s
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
    register(&c, "b", Some(&home.join("gone-worktree")));
    let ce = register(&c, "c", None);
    // a dead serve's state is reset at start
    c.set_state("c", CopyState::Up, Some(4)).unwrap();

    // leftovers: one of an earlier serve's copies (killed), one gate-*.rbxl elsewhere (left alone)
    let mut old = stray(&dot.join("copies").join("old").join("gate-old.rbxl"));
    let mut elsewhere = stray(&home.join("elsewhere").join("gate-stray.rbxl"));
    let old_w = Watch::new(old.id());
    let elsewhere_w = Watch::new(elsewhere.id());
    // let both fakes come up before serve looks for them
    std::thread::sleep(Duration::from_millis(500));

    let mut serve = start_serve(&home);
    assert!(old_w.exited_within(Duration::from_secs(10).mul_f64(scale())), "the orphan copy Studio was swept");
    assert!(!elsewhere_w.exited_within(Duration::from_millis(300)), "a gate-*.rbxl outside ~/.gate/copies is left alone");
    let _ = elsewhere.kill();
    let _ = elsewhere.wait();
    let _ = old.wait();

    let (code, v) = serve.gate(&["copy", "list"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["serve"], true);
    assert_eq!(copy(&v, "c")["state"], "down", "reset at serve start: {v}");
    assert_eq!(copy(&v, "b")["state"], "orphan", "its worktree is gone: {v}");
    assert!(v["orphans"].as_array().unwrap().iter().any(|o| o["killed"] == true && o["gateCopy"] == true), "{v}");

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
    let procs = gate::runner::list_processes_named("gate-fake-studio.exe").unwrap();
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
    let (code, v) = serve.gate(&["studio", "up", "b"]);
    assert_eq!(code, 0, "{v}");
    let b_w = Watch::new(v["pid"].as_u64().unwrap() as u32);
    let (code, v) = serve.gate(&["studio", "up", "c"]);
    assert_eq!(code, 1);
    assert!(v["error"].as_str().unwrap().contains("no slot"), "{v}");
    let t = Instant::now();
    let (code, v) = serve.gate(&["studio", "up", "c", "--wait", "--wait-secs", "2"]);
    assert_eq!(code, 1, "{v}");
    assert!(t.elapsed() >= Duration::from_secs(2));
    let (code, v) = serve.gate(&["studio", "up", "nope"]);
    assert_eq!(code, 1);
    assert!(v["error"].as_str().unwrap().contains("no copy nope"), "{v}");

    // down stops it and frees the slot; again is a no-op
    let (code, v) = serve.gate(&["studio", "down", "b"]);
    assert_eq!((code, &v["stopped"]), (0, &Value::Bool(true)), "{v}");
    assert!(b_w.exited_within(Duration::from_secs(10).mul_f64(scale())));
    let (code, v) = serve.gate(&["studio", "down", "b"]);
    assert_eq!((code, &v["stopped"]), (0, &Value::Bool(false)), "{v}");
    assert_eq!(c.get("b").unwrap().unwrap().state, CopyState::Down);
    // a Studio gate didn't start holding the file (its lock file) is refused
    let lock = gate::copies::lock_file(&c.file("b"));
    std::fs::write(&lock, b"").unwrap();
    let (code, v) = serve.gate(&["studio", "up", "b"]);
    assert_eq!(code, 1);
    assert!(v["error"].as_str().unwrap().contains("another Studio"), "{v}");
    std::fs::remove_file(&lock).unwrap();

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

fn in_process(home: &Path, budget: Budget, free: Arc<AtomicU64>) -> Studios {
    let free_ram: gate::studios::FreeRam = Arc::new(move || Ok(free.load(Ordering::Relaxed)));
    let mut cfg = Config::new(budget, free_ram);
    cfg.exe = Some(fake_studio());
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
    gate::runner::kill_pid(v["pid"].as_u64().unwrap() as u32).unwrap();
    assert!(w2.exited_within(Duration::from_secs(10).mul_f64(scale())));
    let (_, list) = st.list();
    assert_eq!(list["copies"][0]["state"], "down", "{list}");
    assert!(list["copies"][0]["lastKill"].as_str().unwrap().contains("exited by itself"), "{list}");
    assert_eq!(list["budget"]["studios"], 0);
    drop(st);
    let _ = std::fs::remove_dir_all(home.parent().unwrap());
}

/// Activity keeps a copy from idling: under low RAM the watchdog stops the copy nobody uses and
/// keeps one that is playing, one that was just edited, and one running a multiplayer test (a
/// second Studio process in its job), whose test processes go instead.
#[test]
fn watchdog_never_counts_a_playing_edited_or_testing_copy_as_idle() {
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
    for id in ["play", "idle", "test"] {
        let (code, v) = st.up(id);
        assert_eq!(code, 200, "{v}");
        let booting = st.list().1["copies"].as_array().unwrap().iter().find(|c| c["id"] == id).unwrap().clone();
        assert!(booting["cpuCapPercent"].is_null(), "Studio boots uncapped: {booting}");
        assert!(st.copy_began(id));
        watch.insert(id, Watch::new(v["pid"].as_u64().unwrap() as u32));
    }
    let start = Instant::now();
    while !gc_report.exists() {
        assert!(start.elapsed() < Duration::from_secs(20).mul_f64(scale()), "the test copy's child never started");
        std::thread::sleep(Duration::from_millis(50));
    }
    let gc_pid: u32 = std::fs::read_to_string(&gc_report).unwrap().lines().find_map(|l| l.strip_prefix("pid=")).unwrap().parse().unwrap();
    let gc = Watch::new(gc_pid);

    std::thread::sleep(Duration::from_millis(1300)); // everything is idle now...
    assert!(st.playing("play", gate::studios::PLAY_FROM_TEST_SERVER)); // ...but this one plays
    assert!(!st.playing("unknown", gate::studios::PLAY_FROM_TEST_SERVER));
    free.store(1024, Ordering::Relaxed);
    st.tick();
    assert!(watch["idle"].exited_within(Duration::from_secs(10).mul_f64(scale())), "the idle copy is stopped");
    assert!(gc.exited_within(Duration::from_secs(10).mul_f64(scale())), "the test's extra process is killed instead of its Studio");
    assert!(!watch["play"].exited_within(Duration::from_millis(200)), "the playing copy lives");
    assert!(!watch["test"].exited_within(Duration::from_millis(1)), "the testing copy's Studio lives");
    let (_, list) = st.list();
    let copy = |id: &str| list["copies"].as_array().unwrap().iter().find(|c| c["id"] == id).unwrap().clone();
    assert_eq!(copy("idle")["state"], "down", "{list}");
    let p = copy("play");
    assert_eq!((p["playing"].as_bool(), p["lastActivity"].as_str()), (Some(true), Some("play (test server)")), "{p}");
    assert_eq!(p["idleSecs"], 0, "{p}");
    let t = copy("test");
    assert_eq!((t["testProcesses"].as_u64(), t["lastActivity"].as_str()), (Some(1), Some("multiplayer test")), "{t}");
    assert_eq!(t["cpuCapPercent"], 12, "the default cap is on the job: {t}");
    assert!(t["cpuSecs"].is_number(), "{t}");
    st.play_ended("play");
    assert_eq!(st.list().1["copies"].as_array().unwrap().iter().find(|c| c["id"] == "play").unwrap()["playing"], false);

    // An edit counts the same: now the edited copy stays and the formerly playing one goes.
    free.store(64 * 1024, Ordering::Relaxed);
    st.down("test");
    std::thread::sleep(Duration::from_millis(1300));
    st.touch("idle", "edit"); // down: nothing to touch, no panic
    let (code, v) = st.up("idle");
    assert_eq!(code, 200, "{v}");
    let edited = Watch::new(v["pid"].as_u64().unwrap() as u32);
    assert!(st.copy_began("idle"));
    std::thread::sleep(Duration::from_millis(1300));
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
    cfg.exe = Some(fake_studio());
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
/// a second start waits (retry) while the first boots, and goes once it is up.
#[test]
fn a_booting_studio_holds_its_ram_for_admission() {
    let home = tmp("reserve").join(".gate");
    let c = Copies::new(&home);
    register(&c, "a", None);
    register(&c, "b", None);
    let budget = Budget::default();
    let free = Arc::new(AtomicU64::new(budget.min_free_after_launch_mb + budget.launch_estimate_mb));
    let st = in_process(&home, budget, free);
    let (code, v) = st.up("a");
    assert_eq!(code, 200, "{v}");
    let (code, v) = st.up("b");
    assert_eq!((code, v["retry"].as_bool()), (409, Some(true)), "{v}");
    assert!(v["error"].as_str().unwrap().contains("still booting"), "{v}");
    assert!(st.copy_began("a"));
    let (code, v) = st.up("b");
    assert_eq!(code, 200, "{v}");
    drop(st);
    let _ = std::fs::remove_dir_all(home.parent().unwrap());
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
    register(&c, "slow", None);
    register(&c, "dead", None);
    let free_ram: gate::studios::FreeRam = Arc::new(|| Ok(64 * 1024));
    let mut cfg = Config::new(Budget::default(), free_ram);
    cfg.exe = Some(fake_studio());
    cfg.desktop = TEST_DESKTOP.into();
    cfg.boot_timeout = Duration::from_millis(600);
    cfg.log_dir = Some(logs.clone());
    let st = Studios::new(Copies::new(&home), cfg);
    let state = |id: &str| st.list().1["copies"].as_array().unwrap().iter().find(|c| c["id"] == id).unwrap().clone();

    // slow: times out once, is started again (new pid, still booting), then its plugin begins
    let (code, v) = st.up("slow");
    assert_eq!(code, 200, "{v}");
    let first = Watch::new(v["pid"].as_u64().unwrap() as u32);
    let first_pid = v["pid"].as_u64().unwrap();
    std::fs::write(logs.join("studio_slow.log"), "loading plugins\n").unwrap();
    std::thread::sleep(Duration::from_millis(700));
    st.tick();
    assert!(first.exited_within(Duration::from_secs(10).mul_f64(scale())), "the first Studio wasn't killed");
    let s = state("slow");
    assert_eq!(s["state"], "booting", "{s}");
    assert_ne!(s["pid"].as_u64(), Some(first_pid), "{s}");
    assert_eq!(st.hold("slow"), gate::studios::Hold::Booting);
    assert!(s["lastKill"].as_str().unwrap().starts_with("boot timeout:") && s["lastKill"].as_str().unwrap().contains("started Studio once more"), "{s}");
    let second = Watch::new(s["pid"].as_u64().unwrap() as u32);
    assert!(st.copy_began("slow"));
    assert_eq!(state("slow")["state"], "up");
    // up now: no more boot timeouts for it
    std::thread::sleep(Duration::from_millis(700));
    st.tick();
    assert!(!second.exited_within(Duration::from_millis(100)), "an up copy was killed");

    // dead: its plugin never begins, so the retry times out too and the copy goes down for good
    let (code, v) = st.up("dead");
    assert_eq!(code, 200, "{v}");
    std::fs::write(logs.join("studio_dead.log"), "sign-in dialog is up\n").unwrap();
    std::thread::sleep(Duration::from_millis(700));
    st.tick();
    let retry = state("dead");
    assert_eq!(retry["state"], "booting", "{retry}");
    let retry_w = Watch::new(retry["pid"].as_u64().unwrap() as u32);
    std::thread::sleep(Duration::from_millis(700));
    st.tick();
    assert!(retry_w.exited_within(Duration::from_secs(10).mul_f64(scale())), "the retry wasn't killed");
    st.tick();
    let d = state("dead");
    assert_eq!(d["state"], "down", "{d}");
    let k = d["lastKill"].as_str().unwrap();
    // the log written before the retry started still reaches the message
    assert!(k.contains("boot timeout") && k.contains("twice") && k.contains("sign-in dialog is up"), "{k}");

    let (events, _) = st.events.since(0);
    let texts: Vec<&str> = events.iter().map(|e| e.text.as_str()).collect();
    for part in ["copy slow: boot timeout after 0.6 s; starting it once more", "copy slow: Studio starting again (boot retry)", "copy dead: boot timeout after 0.6 s; starting it once more"] {
        assert!(texts.iter().any(|t| t.contains(part)), "no event {part:?} in {texts:#?}");
    }
    assert_eq!(texts.iter().filter(|t| t.contains("copy dead: boot timeout after")).count(), 1, "{texts:#?}");
    st.stop_all();
    drop(st);
    let _ = std::fs::remove_dir_all(home.parent().unwrap());
}

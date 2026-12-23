//! What only a Mac has: each hidden Studio's holder process (`gate __hold`), its record, and the
//! sweep that goes by records (design `docs/design/mac-studios.md`). `gate serve` end to end with
//! `examples/gate-fake-studio.rs` standing in for Studio: never a real Studio, never a window,
//! 127.0.0.1 only, and a temporary home. Tests signal only processes they or their serve started.
//!
//! The supervision tests run under both launch routes (`GATE_HOLD_ROUTE`): `exec`, where the
//! holder is the Studio's parent, and `open`, where launchd is.
#![cfg(target_os = "macos")]

mod common;

use common::{fake_name, fake_studio, temp_folder};
use gate::copies::{Copies, CopyEntry};
use gate_mac::job;
use gate_mac::record::{self, Id, Record, Verdict};
use gate_mac::route::{Route, NOT_A_COPY};
use gate_mac::sys;
use gate_mac::wire::{Ask, Asked, Say, Start, WIRE};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const ROUTES: [&str; 2] = ["exec", "open"];

/// How much longer than on a quiet Mac this file may wait (upper bounds only).
fn patience(secs: u64) -> Duration {
    let scale = std::env::var("GATE_TIME_SCALE").ok().and_then(|v| v.parse::<f64>().ok()).filter(|v| v.is_finite()).unwrap_or(10.0).clamp(1.0, 1000.0);
    Duration::from_secs(secs).mul_f64(scale)
}

#[track_caller]
fn until(what: &str, secs: u64, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < patience(secs), "never: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn gone(id: Id) -> bool {
    sys::prove(id) == Verdict::Gone
}

#[track_caller]
fn assert_lives(id: Id, what: &str) {
    assert_eq!(sys::prove(id), Verdict::Ours, "{what} ({id:?}) should be running");
}

fn signal(what: &str, pid: i64) {
    assert!(Command::new("kill").args([what, "--", &pid.to_string()]).status().unwrap().success(), "kill {what} {pid}");
}

/// Signals a process that is proven to be the one meant.
#[track_caller]
fn signal_id(what: &str, id: Id) {
    assert_lives(id, "the process to signal");
    signal(what, id.pid as i64);
}

/// A port nobody listens on. A program that another test starts while this one opens its listener
/// can take the listener along (macOS can't open one closed to children in a single step) and
/// would hold the port against the serve that is to have it.
fn free_port() -> u16 {
    loop {
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        if TcpStream::connect(("127.0.0.1", port)).is_err() {
            return port;
        }
    }
}

/// Processes to end when the test does, however it does.
#[derive(Default)]
struct Tidy(Vec<Id>);

impl Drop for Tidy {
    fn drop(&mut self) {
        for id in &self.0 {
            sys::kill_proven(*id);
        }
    }
}

/// A temporary gate home with copies, and the settings of the serve to start there.
struct Home {
    dir: PathBuf,
    env: Vec<(String, String)>,
    port: u16,
}

impl Home {
    fn new(name: &str, route: &str) -> Home {
        let dir = temp_folder(&format!("gate-it-mac-{name}-{route}"));
        std::fs::create_dir_all(dir.join(".gate")).unwrap();
        let port = free_port();
        assert_ne!(port, gate::DEFAULT_PORT);
        let mut home = Home { dir, env: vec![], port };
        home.budget(json!({}));
        home.set("GATE_HOLD_ROUTE", route);
        home.set("GATE_STUDIO_EXE", fake_studio().to_str().unwrap());
        home
    }

    fn set(&mut self, key: &str, value: &str) {
        self.env.retain(|(k, _)| k != key);
        self.env.push((key.into(), value.into()));
    }

    /// No RAM rule, so nothing depends on this Mac's free memory.
    fn budget(&self, more: Value) {
        let mut b = json!({"maxStudios": 5, "minFreeAfterLaunchMb": 0, "launchEstimateMb": 0, "watchdogFloorMb": 0, "hardFloorMb": 0, "bootTimeoutSecs": 600});
        for (k, v) in more.as_object().unwrap() {
            b[k] = v.clone();
        }
        std::fs::write(self.dir.join(".gate").join("budget.json"), b.to_string()).unwrap();
    }

    fn copies(&self) -> Copies {
        Copies::new(&self.dir.join(".gate"))
    }

    fn records_dir(&self) -> PathBuf {
        gate::runner::record_dir(&self.dir.join(".gate"))
    }

    fn records(&self) -> Vec<Record> {
        record::all(&self.records_dir()).unwrap()
    }

    /// Nothing of any Studio is left in the record folder.
    fn recorded_nothing(&self) -> bool {
        record::keys(&self.records_dir()).unwrap().is_empty()
    }

    /// Registers copy `id`; its fake Studio gets `args`, one per line.
    fn copy(&self, id: &str, args: &str) -> PathBuf {
        let c = self.copies();
        let file = c.file(id);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, b"").unwrap();
        std::fs::write(format!("{}.fake-args", file.display()), args).unwrap();
        let e: CopyEntry = serde_json::from_value(json!({
            "id": id, "file": file, "sourcePlace": 1, "version": 7, "base": "00", "worktree": null,
            "commit": null, "created": "2026-12-06T00:00:00Z"
        }))
        .unwrap();
        c.update(move |reg| {
            reg.copies.push(e);
            Ok(())
        })
        .unwrap();
        file
    }

    /// A copy whose fake lives two minutes and has a child.
    fn family(&self, id: &str) -> PathBuf {
        self.copy(id, &format!("--sleep-ms\n120000\n--grandchild\n{}\n", self.dir.join(format!("{id}-child.txt")).display()))
    }

    /// A copy with a child of gate's and another Studio under it, which stands for the person's.
    fn mixed(&self, id: &str, mb: u32) -> PathBuf {
        let f = |n: &str| self.dir.join(format!("{id}-{n}.txt")).display().to_string();
        self.copy(id, &format!("--sleep-ms\n120000\n--grandchild\n{}\n--studio-child\n{}\n{mb}\n", f("child"), f("person")))
    }

    /// The person's Studio under copy `id`, and its child.
    fn person(&self, id: &str, t: &mut Tidy) -> Vec<Id> {
        let pid = |name: String| {
            let mut pid = None;
            until("the person's Studio reports", 20, || {
                let text = std::fs::read_to_string(self.dir.join(&name)).unwrap_or_default();
                pid = text.lines().find_map(|l| l.strip_prefix("pid=")?.parse::<u32>().ok());
                pid.is_some()
            });
            sys::id_of(pid.unwrap()).expect("the person's Studio runs")
        };
        let both = vec![pid(format!("{id}-person.txt")), pid(format!("{id}-person.txt.child"))];
        t.0.extend(&both);
        both
    }

    fn command(&self, program: &Path) -> Command {
        let mut cmd = Command::new(program);
        cmd.current_dir(&self.dir).env("USERPROFILE", &self.dir).env("HOME", &self.dir).env("GATE_TIME_SCALE", "10").env_remove("ROBLOX_API_KEY");
        for k in ["GATE_HOLD_SIGN_IN", "GATE_START_TURNS", "GATE_HOLD_STOP", "GATE_HOLD_HANDOVER_SECS", "GATE_FAKE_SCREEN"] {
            cmd.env_remove(k);
        }
        cmd.envs(self.env.iter().cloned());
        cmd
    }

    /// Starts serve and returns at once, so that no copy command sweeps before serve does.
    fn spawn_serve(&self) -> Serve {
        let project = self.dir.join("default.project.json");
        std::fs::write(&project, r#"{"name": "g", "servePlaceIds": [1], "tree": {"$className": "DataModel"}}"#).unwrap();
        let child = self
            .command(Path::new(env!("CARGO_BIN_EXE_gate")))
            .args(["serve", "--project", project.to_str().unwrap(), "--port", &self.port.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            // a group of its own, as a terminal gives it
            .process_group(0)
            .spawn()
            .unwrap();
        Serve(child)
    }

    fn serve(&self) -> Serve {
        let s = self.spawn_serve();
        until("gate serve answers", 20, || TcpStream::connect(("127.0.0.1", self.port)).is_ok());
        // it listens a moment before it has swept: the list waits for that
        until("gate serve runs copies", 20, || self.gate(&["copy", "list"]).1["serve"] == true);
        s
    }

    fn gate(&self, args: &[&str]) -> (i32, Value) {
        let out = self.command(Path::new(env!("CARGO_BIN_EXE_gate"))).args(args).args(["--port", &self.port.to_string(), "--json"]).output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        let v = serde_json::from_str(text.trim()).unwrap_or_else(|_| panic!("not one JSON object: {text:?} {}", String::from_utf8_lossy(&out.stderr)));
        (out.status.code().unwrap(), v)
    }

    /// Starts copy `id`'s Studio; its record, once it names `children` of them.
    #[track_caller]
    fn up(&self, id: &str, children: usize) -> Up {
        let (code, v) = self.gate(&["studio", "up", id]);
        assert_eq!(code, 0, "{v}");
        let mut found = None;
        until("the record names the Studio and its children", 20, || {
            found = self.records().into_iter().find(|r| r.copy.as_deref() == Some(id) && r.pid.is_some() && r.children.len() == children);
            found.is_some()
        });
        let rec = found.unwrap();
        let main = rec.main().unwrap();
        assert_eq!(v["pid"].as_u64(), Some(main.pid as u64), "{v}");
        let up = Up { all: [vec![main], rec.children.clone()].concat(), main, holder: rec.holder };
        up.assert_lives();
        assert_lives(up.holder, "the holder");
        up
    }

    fn state(&self, id: &str) -> Value {
        let (code, v) = self.gate(&["copy", "list"]);
        assert_eq!(code, 0, "{v}");
        v["copies"].as_array().unwrap().iter().find(|c| c["id"] == id).unwrap_or_else(|| panic!("no {id} in {v}")).clone()
    }

    /// This home's fake Studios and their helpers, by their command lines.
    fn fakes(&self) -> Vec<Id> {
        let root = self.dir.to_string_lossy().into_owned();
        let ours = |id: &Id| {
            let fake = sys::program(id.pid).is_some_and(|p| p.ends_with(&fake_name()) || p.ends_with(".helper"));
            fake && sys::args_of(id.pid).is_some_and(|a| a.args.join(" ").contains(&root))
        };
        sys::snapshot().unwrap().procs.into_iter().map(|p| p.id).filter(ours).collect()
    }

    fn done(self) {
        until("every record is gone", 10, || self.recorded_nothing());
        assert_eq!(self.fakes(), vec![], "fake Studios left running");
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

struct Serve(Child);

impl Serve {
    fn id(&self) -> Id {
        sys::id_of(self.0.id()).unwrap()
    }
    fn end(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Drop for Serve {
    fn drop(&mut self) {
        self.end();
    }
}

struct Up {
    main: Id,
    /// The Studio and its children.
    all: Vec<Id>,
    holder: Id,
}

impl Up {
    #[track_caller]
    fn assert_lives(&self) {
        for id in &self.all {
            assert_lives(*id, "the fake Studio or its child");
        }
    }
    #[track_caller]
    fn dies(&self, why: &str) {
        for id in &self.all {
            until(why, 10, || gone(*id));
        }
        until("its holder ends", 10, || gone(self.holder));
    }
    fn tidy(&self, t: &mut Tidy) {
        t.0.extend(self.all.iter().copied().chain([self.holder]));
    }
}

/// Kills serve and a holder so that neither can act on the other's death.
fn kill_both(serve: &mut Serve, up: &Up) {
    signal_id("-STOP", serve.id());
    signal_id("-KILL", up.holder);
    until("the holder is dead", 5, || gone(up.holder));
    serve.end();
    std::thread::sleep(Duration::from_millis(700));
    up.assert_lives(); // the gap of section 3.4, or the test checks nothing
}

/// The fake, started by hand.
#[allow(clippy::zombie_processes)] // a zombie counts as gone, and the test process ends soon
fn stray(file: &Path, t: &mut Tidy) -> Id {
    let child = Command::new(fake_studio()).arg(file).args(["--sleep-ms", "120000"]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    let id = sys::id_of(child.id()).unwrap();
    t.0.push(id);
    until("the stray shows in the process list", 5, || sys::list_named(&fake_name()).unwrap().iter().any(|(p, a)| *p == id.pid && a.len() > 1));
    id
}

// --- serve dies ---

#[test]
fn killing_serve_kills_every_copy_studio() {
    for route in ROUTES {
        let (home, mut t) = (Home::new("kill9", route), Tidy::default());
        home.family("a");
        home.family("b");
        let mut serve = home.serve();
        let (a, b) = (home.up("a", 1), home.up("b", 1));
        a.tidy(&mut t);
        b.tidy(&mut t);
        serve.end();
        a.dies("a's Studio dies with serve");
        b.dies("b's Studio dies with serve");
        home.done();
    }
}

#[test]
fn ctrl_c_hangup_and_terminate_kill_every_copy_studio() {
    for route in ROUTES {
        for sig in ["-INT", "-HUP", "-TERM"] {
            let (home, mut t) = (Home::new("signals", route), Tidy::default());
            home.family("a");
            let mut serve = home.serve();
            let a = home.up("a", 1);
            a.tidy(&mut t);
            // to the whole group, as a terminal does
            signal(sig, -(serve.0.id() as i64));
            until("serve ends", 10, || serve.0.try_wait().unwrap().is_some());
            a.dies(&format!("the Studio dies with serve ({sig})"));
            home.done();
        }
    }
}

/// End-of-file on the socket can be held back by a process that inherited serve's end: serve's
/// exit alone is enough. Here the test is that process, and a `sleep` stands for serve.
#[test]
fn a_child_holding_serves_socket_does_not_keep_the_studio_alive() {
    for route in [Route::Exec, Route::Open] {
        let (home, mut t) = (Home::new("socket", if route == Route::Exec { "exec" } else { "open" }), Tidy::default());
        let file = home.family("a");
        let mut serve = Command::new("/bin/sleep").arg("120").spawn().unwrap();
        let (ours, theirs) = UnixStream::pair().unwrap();
        let mut holder = home.command(Path::new(env!("CARGO_BIN_EXE_gate")))
            .arg("__hold")
            .stdin(Stdio::from(OwnedFd::from(theirs)))
            .spawn()
            .unwrap();
        let start = Start {
            v: WIRE,
            version: env!("CARGO_PKG_VERSION").into(),
            key: sys::random_hex(16),
            dir: home.records_dir(),
            copy: Some("a".into()),
            file: Some(file.clone()),
            exe: fake_studio(),
            args: vec![file.to_str().unwrap().into()],
            cwd: None,
            route,
            memory_cap_mb: None,
            serve: sys::id_of(serve.id()).unwrap(),
        };
        let mut line = serde_json::to_vec(&Asked { id: 1, ask: Ask::Start(Box::new(start)) }).unwrap();
        line.push(b'\n');
        (&ours).write_all(&line).unwrap();
        let mut answer = String::new();
        BufReader::new(ours.try_clone().unwrap()).read_line(&mut answer).unwrap();
        let Say::Started { studio, .. } = serde_json::from_str(&answer).unwrap() else { panic!("{answer}") };
        t.0.extend([studio, sys::id_of(holder.id()).unwrap()]);
        std::thread::sleep(Duration::from_millis(1200));
        assert_lives(studio, "the Studio, while serve lives");
        serve.kill().unwrap();
        serve.wait().unwrap();
        until("the Studio dies though the socket is open", 10, || gone(studio));
        holder.wait().unwrap();
        drop(ours);
        home.done();
    }
}

// --- the sign-in ---

/// Every kill gate chooses leaves a Studio the time to keep the person signed in. The fake has no
/// log, so that is until it is 10 s old.
#[test]
fn a_young_studio_is_not_killed_before_its_sign_in_is_safe() {
    for how in ["down", "serve dies", "serve stops", "holder dies"] {
        let (mut home, mut t) = (Home::new(&format!("signin-{}", how.replace(' ', "-")), "exec"), Tidy::default());
        home.set("GATE_HOLD_SIGN_IN", "1");
        home.family("a");
        home.family("b");
        let mut serve = home.serve();
        let (a, b) = (home.up("a", 1), home.up("b", 1));
        a.tidy(&mut t);
        b.tidy(&mut t);
        match how {
            "down" => assert_eq!(home.gate(&["studio", "down", "a"]).1["stopped"], true),
            "serve dies" => serve.end(),
            "serve stops" => assert_eq!(home.gate(&["serve", "stop"]).0, 0),
            _ => signal_id("-KILL", a.holder),
        }
        let mut lived = 0;
        until(how, 20, || {
            if gone(a.main) {
                return true;
            }
            lived = sys::now_us() - a.main.created;
            false
        });
        // "down" and "serve stops" answer only once it is gone, so there only the age now is known.
        let age = if matches!(how, "down" | "serve stops") { sys::now_us() - a.main.created } else { lived };
        assert!(age >= 9_500_000, "{how}: killed at {age} us");
        a.dies(how);
        match how {
            "down" | "holder dies" => {
                // Old enough by now: at once.
                b.assert_lives();
                let began = Instant::now();
                assert_eq!(home.gate(&["studio", "down", "b"]).1["stopped"], true);
                // Not `patience`: a full wait is 10 s.
                assert!(began.elapsed() < Duration::from_secs(8), "{how}: {:?}", began.elapsed());
            }
            _ => {}
        }
        b.dies(how);
        home.done();
    }
}

/// A copy whose fake has `log` open as Studio does, and the log.
fn with_log(home: &mut Home, id: &str) -> PathBuf {
    let dir = home.dir.join("Logs").join("Roblox");
    std::fs::create_dir_all(&dir).unwrap();
    let log = dir.join(format!("1_Studio_{id}_last.log"));
    std::fs::write(&log, "").unwrap();
    home.copy(id, &format!("--sleep-ms\n120000\n--hold-open\n{}\n", log.display()));
    let folder = home.dir.display().to_string();
    home.set("GATE_START_TURNS", &folder);
    log
}

/// Two Studios that sign in at once can sign the person out, so the second start waits, unasked.
#[test]
fn studios_start_one_at_a_time() {
    let (mut home, mut t) = (Home::new("turns", "exec"), Tidy::default());
    let log = with_log(&mut home, "a");
    with_log(&mut home, "b");
    let mut serve = home.serve();
    let a = home.up("a", 0);
    a.tidy(&mut t);
    std::thread::scope(|s| {
        let second = s.spawn(|| home.gate(&["studio", "up", "b"]));
        std::thread::sleep(Duration::from_secs(5));
        let early = home.records().iter().any(|r| r.copy.as_deref() == Some("b"));
        let alive = !gone(a.main);
        let age = sys::now_us() - a.main.created;
        std::fs::write(&log, "x [FLog::StudioTimingLog] Authenticated : YES\n").unwrap();
        let (code, v) = second.join().unwrap();
        assert!(alive && !early, "b started while a was signing in");
        assert!(age < 25_000_000, "too slow to tell: a was {age} us old");
        assert_eq!(code, 0, "{v}");
        // Long before the 30 s a start can hold up another.
        assert!(sys::now_us() - a.main.created < 29_000_000, "b waited for a's age, not its sign-in");
    });
    let b = home.up("b", 0); // already up
    b.tidy(&mut t);
    serve.end();
    a.dies("serve died");
    b.dies("serve died");
    home.done();
}

/// A Studio at its login dialog is stopped and not started again.
#[test]
fn a_signed_out_studio_is_stopped_and_not_retried() {
    let (mut home, mut t) = (Home::new("signedout", "exec"), Tidy::default());
    let log = with_log(&mut home, "a");
    let mut serve = home.serve();
    let a = home.up("a", 0);
    a.tidy(&mut t);
    std::fs::write(&log, "x falling back to className: RBX::Studio::LoginDialog\n").unwrap();
    until("the signed-out Studio is stopped", 30, || gone(a.main));
    until("gate says why", 10, || home.state("a")["lastKill"].as_str().is_some_and(|w| w.contains("signed out of Roblox")));
    std::thread::sleep(Duration::from_secs(6));
    assert!(home.recorded_nothing(), "it was started again");
    serve.end();
    home.done();
}

// --- the holder dies ---

#[test]
fn killing_the_holder_kills_its_studio() {
    for route in ROUTES {
        for sig in ["-KILL", "-TERM"] {
            let (home, mut t) = (Home::new("holder", route), Tidy::default());
            home.family("a");
            home.family("b");
            let _serve = home.serve();
            let (a, b) = (home.up("a", 1), home.up("b", 1));
            a.tidy(&mut t);
            b.tidy(&mut t);
            signal_id(sig, a.holder);
            a.dies(&format!("the Studio dies with its holder ({sig})"));
            let s = home.state("a");
            assert_eq!(s["state"], "down", "{s}");
            assert!(s["lastKill"].as_str().unwrap().contains("holder process"), "{s}");
            b.assert_lives();
            assert_eq!(home.gate(&["studio", "down", "b"]).1["stopped"], true);
            b.dies("b stops when asked");
            home.done();
        }
    }
}

#[test]
fn killing_both_leaves_it_to_the_next_sweep() {
    for route in ROUTES {
        let (home, mut t) = (Home::new("both", route), Tidy::default());
        home.family("a");
        let mut serve = home.serve();
        let a = home.up("a", 1);
        a.tidy(&mut t);
        kill_both(&mut serve, &a);
        let _serve = home.spawn_serve();
        a.dies("the next serve's sweep ends it");
        until("serve answers", 20, || home.gate(&["copy", "list"]).1["serve"] == true);
        let (_, v) = home.gate(&["copy", "list"]);
        let o = v["orphans"].as_array().unwrap_or_else(|| panic!("no orphans: {v}"));
        assert!(o.iter().any(|o| o["pid"].as_u64() == Some(a.main.pid as u64) && o["killed"] == true && o["file"] == "gate-a.rbxl"), "{v}");
        home.done();
    }
}

#[test]
fn a_copy_command_sweeps_a_dead_holders_studio() {
    for route in ROUTES {
        let (home, mut t) = (Home::new("cli", route), Tidy::default());
        home.family("a");
        let mut serve = home.serve();
        let a = home.up("a", 1);
        a.tidy(&mut t);
        // a live one is left alone
        home.gate(&["copy", "list"]);
        a.assert_lives();
        kill_both(&mut serve, &a);
        let lock = home.dir.join(".gate").join("copies-serve.lock");
        std::fs::remove_file(&lock).unwrap();
        let (code, v) = home.gate(&["copy", "list"]);
        assert_eq!((code, &v["serve"]), (0, &json!(false)), "{v}");
        a.dies("the copy command's sweep ends it");
        assert!(!lock.exists(), "a copy command touched copies-serve.lock");
        home.done();
    }
}

#[test]
fn the_next_serve_ends_a_stopped_holder() {
    for route in ROUTES {
        let (home, mut t) = (Home::new("stopped", route), Tidy::default());
        home.family("a");
        let mut serve = home.serve();
        let a = home.up("a", 1);
        a.tidy(&mut t);
        signal_id("-STOP", a.holder);
        serve.end();
        std::thread::sleep(Duration::from_millis(700));
        a.assert_lives();
        // a command may not end a live holder: only a serve that owns the copies may
        home.gate(&["copy", "list"]);
        a.assert_lives();
        let _serve = home.serve();
        a.dies("the next serve ends the stopped holder and its Studio");
        home.done();
    }
}

/// The record has no pid yet: the Studio is found by the key in its environment.
#[test]
fn a_holder_killed_before_the_pid_is_written_leaves_nothing() {
    for route in ROUTES {
        let (mut home, mut t) = (Home::new("nopid", route), Tidy::default());
        home.set("GATE_HOLD_STOP", "1");
        home.copy("a", "--sleep-ms\n120000\n");
        let _serve = home.serve();
        let (code, v) = home.gate(&["studio", "up", "a"]);
        assert_eq!(code, 1, "{v}");
        assert!(v["error"].as_str().unwrap().contains("holder"), "{v}");
        let rec = home.records().pop().expect("a record");
        assert_eq!(rec.main(), None, "the holder stopped too late: {rec:?}");
        t.0.push(rec.holder);
        let fakes = home.fakes();
        assert_eq!(fakes.len(), 1, "one Studio was started");
        t.0.extend(&fakes);
        assert_lives(fakes[0], "the Studio without a record of its pid");
        signal_id("-KILL", rec.holder);
        until("serve ends it by its key", 10, || gone(fakes[0]));
        home.done();
    }
}

// --- the sweep kills only what is proven ---

#[test]
fn the_sweep_never_kills_a_studio_it_has_no_record_of() {
    let (home, mut t) = (Home::new("norecord", "exec"), Tidy::default());
    let file = home.copy("a", "");
    let mine = stray(&file, &mut t);
    home.gate(&["copy", "list"]);
    let _serve = home.serve();
    let (_, v) = home.gate(&["copy", "list"]);
    let o = v["orphans"].as_array().unwrap_or_else(|| panic!("no orphans: {v}")).iter().find(|o| o["pid"].as_u64() == Some(mine.pid as u64)).unwrap_or_else(|| panic!("{v}")).clone();
    assert_eq!((o["killed"].as_bool(), o["gateCopy"].as_bool()), (Some(false), Some(true)), "{o}");
    assert!(o["note"].as_str().unwrap().contains("no record"), "{o}");
    assert_lives(mine, "the person's Studio");
    drop(t);
    until("the stray is gone", 5, || gone(mine));
    home.done();
}

#[test]
fn a_record_with_another_start_time_kills_nothing() {
    let (home, mut t) = (Home::new("reused", "exec"), Tidy::default());
    let file = home.copy("a", "");
    let mine = stray(&file, &mut t);
    let dead = {
        let mut c = Command::new("/usr/bin/true").spawn().unwrap();
        let pid = c.id();
        c.wait().unwrap();
        Id { pid, created: 1 }
    };
    let write = |wrong: Id| {
        std::fs::create_dir_all(home.records_dir()).unwrap();
        let rec = Record {
            v: record::VERSION,
            key: sys::random_hex(16),
            copy: Some("a".into()),
            file: Some(file.clone()),
            at: mine.created - 1,
            route: Route::Exec,
            exe: Some(fake_studio()),
            pid: Some(wrong.pid),
            created: Some(wrong.created),
            children: vec![wrong],
            holder: wrong,
            handover: None,
        };
        record::write(&home.records_dir(), &rec).unwrap();
    };
    // Dead holder, reused pid (a later start): the record goes, the process stays.
    write(Id { created: mine.created + 1, ..mine });
    home.gate(&["copy", "list"]);
    assert!(home.recorded_nothing(), "the command's sweep dropped the record");
    assert_lives(mine, "the process that has the pid now");
    write(Id { created: mine.created - 1, ..mine });
    write(dead);
    {
        let _serve = home.spawn_serve();
        until("the serve's own sweep drops the records", 20, || home.recorded_nothing());
        assert_lives(mine, "the process that has the pid now");
    }
    // and the same record with the right start time would have killed it
    write(mine);
    home.gate(&["copy", "list"]);
    until("a proven process is killed", 5, || gone(mine));
    home.done();
}

/// The proof isn't the program's path: an update that replaced Studio doesn't make it unkillable.
#[test]
fn a_moved_studio_can_still_be_killed() {
    for route in ROUTES {
        let (mut home, mut t) = (Home::new("moved", route), Tidy::default());
        let bin = home.dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let exe = bin.join(fake_name());
        std::fs::copy(fake_studio(), &exe).unwrap();
        // macOS checks a program it hasn't seen as it starts, and kills it if its file moves
        // meanwhile: that check is over once it has run.
        assert!(Command::new(&exe).args(["--sleep-ms", "0"]).status().unwrap().success());
        home.set("GATE_STUDIO_EXE", exe.to_str().unwrap());
        for id in ["a", "b"] {
            home.copy(id, "--sleep-ms\n120000\n");
        }
        let mut serve = home.serve();
        let (a, b) = (home.up("a", 0), home.up("b", 0));
        a.tidy(&mut t);
        b.tidy(&mut t);
        let moved = bin.join("elsewhere");
        std::fs::rename(&exe, &moved).unwrap();
        std::fs::remove_file(&moved).unwrap();
        assert_eq!(home.gate(&["studio", "down", "a"]).1["stopped"], true);
        a.dies("it stops when asked");
        kill_both(&mut serve, &b);
        home.gate(&["copy", "list"]);
        b.dies("the sweep ends it");
        home.done();
    }
}

// --- handover ---

#[test]
fn a_handed_over_studio_dies_when_no_serve_comes() {
    for route in ROUTES {
        let (mut home, mut t) = (Home::new("nobody", route), Tidy::default());
        home.set("GATE_HOLD_HANDOVER_SECS", "10");
        home.family("a");
        let mut serve = home.serve();
        let a = home.up("a", 1);
        a.tidy(&mut t);
        let (code, v) = home.gate(&["serve", "stop", "--handover"]);
        assert_eq!((code, &v["handedOver"]), (0, &json!(["a"])), "{v}");
        until("serve exits", 10, || serve.0.try_wait().unwrap().is_some());
        std::thread::sleep(Duration::from_millis(500));
        a.assert_lives();
        // the deadline is 10 s; `dies` waits longer
        a.dies("nobody took it over in time");
        home.done();
    }
}

// --- the launch ---

#[test]
fn studio_inherits_nothing_from_serve() {
    for route in ROUTES {
        let (home, mut t) = (Home::new("fds", route), Tidy::default());
        home.copy("a", "--sleep-ms\n120000\n");
        let _serve = home.serve();
        let a = home.up("a", 0);
        a.tidy(&mut t);
        std::thread::sleep(Duration::from_millis(300));
        let out = Command::new("/usr/sbin/lsof").args(["-n", "-P", "-p", &a.main.pid.to_string(), "-F", "fn"]).output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let lines: Vec<&str> = text.lines().collect();
        let mut open: Vec<(u32, String)> = lines
            .windows(2)
            .filter_map(|w| Some((w[0].strip_prefix('f')?.parse().ok()?, w[1].strip_prefix('n')?.to_string())))
            .collect();
        open.sort();
        let want: Vec<(u32, String)> = (0..3).map(|n| (n, "/dev/null".to_string())).collect();
        assert_eq!(open, want, "{text}");
        assert_eq!(home.gate(&["studio", "down", "a"]).0, 0);
        home.done();
    }
}

#[test]
fn a_launch_without_a_record_folder_is_refused() {
    gate::runner::set_holder_exe(env!("CARGO_BIN_EXE_gate"));
    let opts = gate::runner::LaunchOptions::new(fake_studio(), vec![]);
    let e = gate::runner::launch(&opts).unwrap_err();
    assert!(e.contains("folder to record it in"), "{e}");
}

/// A Studio runs only from gate's own copy of Studio's app (design section 21): a made-up `.app`
/// isn't Studio, so nothing is copied, and a program named like Studio outside any app is refused.
#[test]
fn a_studio_outside_gates_copy_is_refused() {
    for (name, path, why) in [
        ("app", "Fake.app/Contents/MacOS/gate-fake-studio", "isn't Roblox Studio"),
        ("name", "bin/RobloxStudio", NOT_A_COPY),
    ] {
        let mut home = Home::new(&format!("real-{name}"), "exec");
        // A fake .app triggers the sign-in guard. Only count this fixture's processes.
        let folder = home.dir.display().to_string();
        home.set("GATE_START_TURNS", &folder);
        let exe = home.dir.join(path);
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::copy(fake_studio(), &exe).unwrap();
        // a link with an innocent name is followed
        let link = home.dir.join("innocent");
        std::os::unix::fs::symlink(&exe, &link).unwrap();
        home.copy("a", "");
        for exe in [&exe, &link] {
            home.set("GATE_STUDIO_EXE", exe.to_str().unwrap());
            let mut serve = home.serve();
            let (code, v) = home.gate(&["studio", "up", "a"]);
            assert_eq!(code, 1, "{v}");
            assert!(v["error"].as_str().unwrap().contains(why), "{v}");
            assert!(home.recorded_nothing());
            // Refused before anything is copied.
            assert!(!home.dir.join(".gate").join(gate_mac::app_copy::DIR).exists());
            serve.end();
        }
        let _ = std::fs::remove_dir_all(&home.dir);
    }
}

// --- memory and windows ---

#[test]
fn the_memory_cap_stops_a_runaway_studio() {
    for route in ROUTES {
        let (home, mut t) = (Home::new("cap", route), Tidy::default());
        home.budget(json!({"processMemoryCapMb": 150}));
        home.copy("big", "--sleep-ms\n120000\n--alloc-mb\n300\n");
        home.copy("small", "--sleep-ms\n120000\n--alloc-mb\n50\n");
        let _serve = home.serve();
        let small = home.up("small", 0);
        small.tidy(&mut t);
        let (code, v) = home.gate(&["studio", "up", "big"]);
        assert_eq!(code, 0, "{v}");
        until("the big one is stopped", 10, || home.state("big")["state"] == "down");
        let s = home.state("big");
        assert!(s["lastKill"].as_str().unwrap().contains("more than 150 MB"), "{s}");
        small.assert_lives();
        assert_eq!(home.gate(&["studio", "down", "small"]).0, 0);
        home.done();
    }
}

/// The holder reads what it "sees" from a file (`GATE_FAKE_SCREEN`). No kill while it boots (20 s).
#[test]
fn a_studio_that_keeps_showing_is_stopped_and_the_next_start_refused() {
    let (mut home, mut t) = (Home::new("showing", "exec"), Tidy::default());
    let screen = home.dir.join("screen.txt");
    std::fs::write(&screen, "").unwrap();
    home.set("GATE_FAKE_SCREEN", screen.to_str().unwrap());
    for id in ["a", "b", "c"] {
        home.copy(id, "--sleep-ms\n300000\n");
    }
    let _serve = home.serve();
    const STARTING: &str = "while it started (once so far)";
    const LATER: &str = "after it had started";
    let warned = |id: &str, when: &str| {
        let (code, body) = gate::http1::request(home.port, "GET", "/gate/events?since=0", b"", patience(1)).unwrap();
        assert_eq!(code, 200);
        let v: Value = serde_json::from_slice(&body).unwrap();
        v["events"].as_array().unwrap().iter().any(|e| e["level"] == "warn" && e["text"].as_str().unwrap().starts_with(&format!("copy {id}: its Studio's window showed on the screen {when}")))
    };
    let a = home.up("a", 0);
    a.tidy(&mut t);
    // a short show while it boots: counted, hidden, never a kill
    std::thread::sleep(Duration::from_secs(1));
    assert!(!warned("a", ""));
    std::fs::write(&screen, "screen front").unwrap();
    std::thread::sleep(Duration::from_secs(3));
    std::fs::write(&screen, "").unwrap();
    until("the show is counted", 5, || home.state("a")["shown"] == 1);
    until("the show is warned of", 10, || warned("a", STARTING));
    assert_eq!(home.state("a")["shownStarting"], 1);
    a.assert_lives();
    // one that shows and is stopped before serve's next look at it still gets its warning
    let b = home.up("b", 0);
    b.tidy(&mut t);
    std::thread::sleep(Duration::from_secs(1));
    std::fs::write(&screen, "screen").unwrap();
    until("b's show is counted", 5, || home.state("b")["shown"] == 1);
    assert_eq!(home.gate(&["studio", "down", "b"]).1["stopped"], true);
    assert!(warned("b", STARTING));
    std::fs::write(&screen, "").unwrap();
    b.dies("b stops when asked");
    // booted: one that won't stay hidden is stopped; the first such stop refuses nothing yet
    for id in ["a", "b"] {
        let up = home.up(id, 0); // `a` is still up
        up.tidy(&mut t);
        std::thread::sleep(Duration::from_secs(27)); // boot settles
        up.assert_lives();
        assert!(!warned(id, LATER));
        if id == "a" {
            // a short show now is another kind
            std::fs::write(&screen, "screen").unwrap();
            // b's show above was a's too: they share the screen
            until("the later show is counted", 5, || home.state("a")["shown"] == 3);
            std::fs::write(&screen, "").unwrap();
            assert_eq!(home.state("a")["shownStarting"], 2);
            until("the later show is warned of", 10, || warned("a", LATER));
            up.assert_lives();
            std::thread::sleep(Duration::from_secs(2));
        }
        std::fs::write(&screen, "screen").unwrap();
        up.dies("a Studio that won't stay hidden is stopped");
        std::fs::write(&screen, "").unwrap();
        let s = home.state(id);
        assert!(s["lastKill"].as_str().unwrap().contains("wouldn't stay hidden"), "{s}");
    }
    let (code, v) = home.gate(&["studio", "up", "c"]);
    assert_eq!(code, 1, "{v}");
    assert!(v["error"].as_str().unwrap().contains("can't keep Studio hidden on this Mac"), "{v}");
    let (code, v) = home.gate(&["status"]);
    assert_eq!(code, 0, "{v}");
    home.done();
}

/// Studio's own box about a slow spec can't be hidden: it is stopped at once, booting or not, and that
/// is no reason to refuse the next start.
#[test]
fn a_studio_with_a_hung_spec_is_stopped_at_once_and_refuses_nothing() {
    let (mut home, mut t) = (Home::new("hung", "exec"), Tidy::default());
    let screen = home.dir.join("screen.txt");
    home.set("GATE_FAKE_SCREEN", screen.to_str().unwrap());
    let log = with_log(&mut home, "a");
    let mut serve = home.serve();
    for _ in 0..3 {
        std::fs::write(&log, "").unwrap();
        std::fs::write(&screen, "").unwrap();
        let a = home.up("a", 0);
        a.tidy(&mut t);
        std::fs::write(&log, "x [FLog::NativeDialogManagerLog] Showing native message box with title: user_Gate.lua is not responding, text: Would you like Studio to stop this plugin?\n").unwrap();
        std::thread::sleep(Duration::from_secs(1));
        a.assert_lives(); // nothing shows yet
        std::fs::write(&screen, "screen").unwrap();
        until("the Studio is stopped", 4, || gone(a.main));
        until("gate says why", 10, || home.state("a")["lastKill"].as_str().is_some_and(|w| w.contains("without yielding")));
    }
    serve.end();
    home.done();
}

// --- copies ---

#[test]
fn copy_rm_ignores_gates_studios_on_other_copies() {
    let (home, mut t) = (Home::new("rm", "exec"), Tidy::default());
    home.copy("a", "--sleep-ms\n120000\n");
    // a name of its own: which Studio has a file goes by the file's name
    let b = home.copy("rm-b", "");
    let _serve = home.serve();
    let a = home.up("a", 0);
    a.tidy(&mut t);
    let lock = gate::copies::lock_file(&b);
    std::fs::write(&lock, "").unwrap();
    // while the person has b's file open, it stays
    let person = stray(&b, &mut t);
    let (code, v) = home.gate(&["copy", "rm", "rm-b"]);
    assert_eq!(code, 1, "{v}");
    assert!(v["error"].as_str().unwrap().contains("still has"), "{v}");
    assert!(b.exists());
    // closed: the lock it left, and gate's Studio on a, don't hold it
    sys::kill_proven(person);
    until("the person's Studio is closed", 5, || gone(person));
    let (code, v) = home.gate(&["copy", "rm", "rm-b"]);
    assert_eq!((code, &v["removed"]), (0, &json!(true)), "{v}");
    a.assert_lives();
    assert_eq!(home.gate(&["studio", "down", "a"]).0, 0);
    home.done();
}

/// For a moment macOS shows a process that starts or ends without its arguments. Counted as "may
/// have any file open", another copy's Studio closing just then made `gate copy rm` refuse.
#[test]
fn a_studio_that_starts_or_ends_just_then_is_never_listed_without_its_arguments() {
    let stop = AtomicBool::new(false);
    let (bare, seen) = std::thread::scope(|s| {
        for _ in 0..3 {
            s.spawn(|| {
                while !stop.load(Ordering::Relaxed) {
                    let mut fake = Command::new(fake_studio())
                        .args(["/nowhere/gate-listed.rbxl", "--sleep-ms", "120000"])
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .spawn()
                        .unwrap();
                    std::thread::sleep(Duration::from_millis(3));
                    let _ = fake.kill();
                    let _ = fake.wait();
                }
            });
        }
        let (start, mut bare, mut seen) = (Instant::now(), 0, 0);
        while start.elapsed() < Duration::from_secs(2) {
            let listed = sys::list_named(&fake_name()).unwrap_or_default();
            bare += listed.iter().filter(|(_, args)| args.is_empty()).count();
            seen += listed.iter().filter(|(_, args)| args.iter().any(|a| a.ends_with("gate-listed.rbxl"))).count();
        }
        stop.store(true, Ordering::Relaxed);
        (bare, seen)
    });
    assert!(seen > 0, "the stand-ins never showed in the list");
    assert_eq!(bare, 0, "listed without arguments, beside {seen} with them");
}

// --- Studio's lock beside the copy's file ---

/// Writes the lock Studio makes (the fake makes none).
fn lock_beside(file: &Path) -> PathBuf {
    let lock = gate::copies::lock_file(file);
    std::fs::write(&lock, b"").unwrap();
    lock
}

#[test]
fn a_dead_studios_file_lock_goes_however_it_ended() {
    for route in ROUTES {
        let (home, mut t) = (Home::new("flock", route), Tidy::default());
        let files: Vec<PathBuf> = ["a", "b", "c"].iter().map(|id| home.family(id)).collect();
        let mut serve = home.serve();
        let ups: Vec<Up> = ["a", "b", "c"].iter().map(|id| home.up(id, 1)).collect();
        ups.iter().for_each(|u| u.tidy(&mut t));
        let locks: Vec<PathBuf> = files.iter().map(|f| lock_beside(f)).collect();
        // asked to stop: gone by the time the command returns
        assert_eq!(home.gate(&["studio", "down", "a"]).1["stopped"], true);
        assert!(!locks[0].exists());
        // serve and b's holder die: the next command's sweep. c's holder sees serve die.
        kill_both(&mut serve, &ups[1]);
        ups[2].dies("c's Studio dies with serve");
        assert!(!locks[2].exists(), "c's holder left the lock");
        assert!(locks[1].exists(), "b still runs");
        home.gate(&["copy", "list"]);
        ups[1].dies("a command sweeps b's Studio");
        assert!(!locks[1].exists(), "the sweep left the lock");
        home.done();
    }
}

#[test]
fn a_file_lock_something_holds_stays() {
    let (home, mut t) = (Home::new("flock-held", "exec"), Tidy::default());
    let opened = home.copy("flock-a", "--sleep-ms\n120000\n");
    let named = home.copy("flock-b", "--sleep-ms\n120000\n");
    let left = home.copy("flock-c", "--sleep-ms\n120000\n");
    let mut serve = home.serve();
    let (a, b) = (home.up("flock-a", 0), home.up("flock-b", 0));
    a.tidy(&mut t);
    b.tidy(&mut t);
    let (lock_a, lock_b) = (lock_beside(&opened), lock_beside(&named));
    // one process has a's lock open; another Studio names b's file
    let mut reader = Command::new("sleep").arg("120").stdin(std::fs::File::open(&lock_a).unwrap()).spawn().unwrap();
    t.0.push(sys::id_of(reader.id()).unwrap());
    let other = stray(&named, &mut t);
    assert_eq!(home.gate(&["studio", "down", "flock-a"]).1["stopped"], true);
    serve.end(); // b's is left to its holder
    a.dies("a stops when asked");
    b.dies("b dies with serve");
    assert!(lock_a.exists() && lock_b.exists());
    assert_lives(other, "the Studio gate didn't start");
    let _serve = home.serve();
    for id in ["flock-a", "flock-b"] {
        let (code, v) = home.gate(&["studio", "up", id]);
        assert_eq!(code, 1, "{v}");
        assert!(v["error"].as_str().unwrap().contains("another Studio has"), "{v}");
    }
    assert!(lock_a.exists() && lock_b.exists());
    // nothing holds it any more, or never did: the next start removes it
    reader.kill().unwrap();
    reader.wait().unwrap();
    let lock_c = lock_beside(&left);
    for (id, lock) in [("flock-a", &lock_a), ("flock-c", &lock_c)] {
        home.up(id, 0).tidy(&mut t);
        assert!(!lock.exists());
        assert_eq!(home.gate(&["studio", "down", id]).1["stopped"], true);
    }
    sys::kill_proven(other);
    until("the stray ends", 5, || gone(other));
    home.done();
}

// --- the person's Studio under a hidden one (section 19) ---

/// Both still run, some looks after gate's own are dead.
#[track_caller]
fn assert_spared(person: &[Id]) {
    std::thread::sleep(Duration::from_millis(1200));
    for id in person {
        assert_lives(*id, "the person's Studio or its child");
    }
}

fn end(person: &[Id]) {
    for id in person {
        sys::kill_proven(*id);
        until("the person's Studio is closed", 5, || gone(*id));
    }
}

#[test]
fn a_studio_under_a_copy_outlives_a_stop_a_crash_and_serves_end() {
    for route in ROUTES {
        for how in ["down", "crash", "serve", "serve-term", "handover", "nobody"] {
            let (mut home, mut t) = (Home::new(&format!("person-end-{how}"), route), Tidy::default());
            if how == "nobody" {
                home.set("GATE_HOLD_HANDOVER_SECS", "3");
            }
            home.mixed("a", 0);
            let mut serve = home.serve();
            let a = home.up("a", 1);
            a.tidy(&mut t);
            let person = home.person("a", &mut t);
            std::thread::sleep(Duration::from_millis(1200));
            assert_eq!(home.records()[0].children, a.all[1..], "{how}: only gate's own child");
            match how {
                "down" => assert_eq!(home.gate(&["studio", "down", "a"]).1["stopped"], true),
                "crash" => signal_id("-KILL", a.main),
                "serve" => serve.end(),
                "serve-term" => signal_id("-TERM", serve.id()),
                _ => {
                    let (code, v) = home.gate(&["serve", "stop", "--handover"]);
                    assert_eq!((code, &v["handedOver"]), (0, &json!(["a"])), "{v}");
                    until("serve exits", 10, || serve.0.try_wait().unwrap().is_some());
                    if how == "handover" {
                        serve = home.serve();
                        a.assert_lives();
                        assert_spared(&person);
                        assert_eq!(home.gate(&["studio", "down", "a"]).1["stopped"], true);
                    }
                }
            }
            a.dies(how);
            assert_spared(&person);
            end(&person);
            home.done();
        }
    }
}

#[test]
fn a_studio_under_a_copy_outlives_its_holder_and_every_sweep() {
    for route in ROUTES {
        // serve lives and ends what the holder left
        for sig in ["-KILL", "-TERM"] {
            let (home, mut t) = (Home::new("person-holder", route), Tidy::default());
            home.mixed("a", 0);
            let _serve = home.serve();
            let a = home.up("a", 1);
            a.tidy(&mut t);
            let person = home.person("a", &mut t);
            signal_id(sig, a.holder);
            a.dies(sig);
            assert_spared(&person);
            end(&person);
            home.done();
        }
        // both dead: a command's or a serve's sweep, whatever the record says
        for how in ["cli", "serve", "listed", "old", "nopid", "nomain"] {
            let (home, mut t) = (Home::new(&format!("person-sweep-{how}"), route), Tidy::default());
            home.mixed("a", 0);
            let mut serve = home.serve();
            let a = home.up("a", 1);
            a.tidy(&mut t);
            let person = home.person("a", &mut t);
            kill_both(&mut serve, &a);
            let mut rec = home.records().pop().unwrap();
            match how {
                "listed" => rec.children.push(person[0]),
                // an older gate's record: everything below, and no program
                "old" => {
                    rec.children.extend(&person);
                    rec.exe = None;
                }
                // the person's Studio inherited the key, too
                "nopid" => {
                    rec.set_main(None);
                    rec.children.clear();
                }
                // the hidden one is dead, so nothing shows whose child the other was
                "nomain" => {
                    signal_id("-KILL", a.main);
                    until("it is dead", 5, || gone(a.main));
                    rec.children.push(person[0]);
                }
                _ => {}
            }
            record::write(&home.records_dir(), &rec).unwrap();
            if how == "serve" {
                serve = home.serve();
            } else {
                home.gate(&["copy", "list"]);
            }
            a.dies(how);
            assert_spared(&person);
            serve.end();
            end(&person);
            home.done();
        }
    }
}

#[test]
fn a_studio_under_a_copy_is_warned_of_once_and_not_held_to_the_cap() {
    for route in ROUTES {
        let (home, mut t) = (Home::new("person-cap", route), Tidy::default());
        home.budget(json!({"processMemoryCapMb": 150}));
        home.mixed("a", 300);
        let _serve = home.serve();
        let a = home.up("a", 1);
        a.tidy(&mut t);
        let person = home.person("a", &mut t);
        let warnings = || {
            let (_, body) = gate::http1::request(home.port, "GET", "/gate/events?since=0", b"", patience(1)).unwrap();
            let v: Value = serde_json::from_slice(&body).unwrap();
            let one = format!("its Studio started another one (pid {})", person[0].pid);
            v["events"].as_array().unwrap().iter().filter(|e| e["level"] == "warn" && e["text"].as_str().unwrap().contains(&one)).count()
        };
        until("it is warned of", 20, || warnings() == 1);
        std::thread::sleep(Duration::from_secs(4));
        assert_eq!(warnings(), 1);
        a.assert_lives();
        assert_spared(&person);
        let s = home.state("a");
        assert!(s["ramMb"].as_u64().unwrap() < 150, "its memory isn't the copy's: {s}");
        assert_eq!(home.gate(&["studio", "down", "a"]).0, 0);
        a.dies("it stops when asked");
        assert_spared(&person);
        end(&person);
        home.done();
    }
}

/// The last check before a kill, whatever the tree said a moment ago.
#[test]
fn a_child_that_is_a_studio_is_never_killed() {
    let (home, mut t) = (Home::new("person-last", "exec"), Tidy::default());
    let id = stray(&home.copy("a", ""), &mut t);
    assert_eq!(sys::kill_child(id, &fake_name()), Verdict::Unknown);
    assert_spared(&[id]);
    assert_eq!(sys::kill_child(id, "another-program"), Verdict::Ours);
    until("a helper is killed", 5, || gone(id));
    home.done();
}

/// Serve's own kills: one process, and all of it when the holder hangs.
#[test]
fn serve_itself_never_kills_a_studio_under_a_copy() {
    for (name, route) in [("exec", Route::Exec), ("open", Route::Open)] {
        let (home, mut t) = (Home::new("person-job", name), Tidy::default());
        let file = home.mixed("a", 0);
        let job = job::launch(&job::Launch {
            exe: fake_studio(),
            args: vec![file.to_str().unwrap().into()],
            cwd: None,
            record_dir: Some(home.records_dir()),
            copy: Some("a".into()),
            file: Some(file),
            memory_cap_mb: None,
            route: Some(route),
            holder: env!("CARGO_BIN_EXE_gate").into(),
            version: env!("CARGO_PKG_VERSION").into(),
        })
        .unwrap();
        let person = home.person("a", &mut t);
        until("its own child is known", 10, || job.processes().len() == 2);
        until("the other Studio is known", 10, || job.another() == Some(person[0].pid));
        let rec = home.records().pop().unwrap();
        t.0.extend(rec.main().into_iter().chain(rec.children.clone()).chain([rec.holder]));
        for id in &person {
            assert!(job.kill_process(id.pid).unwrap_err().contains("isn't one of"));
        }
        signal_id("-STOP", rec.holder);
        job.kill().unwrap();
        assert!(gone(rec.main().unwrap()) && gone(rec.children[0]));
        assert_spared(&person);
        signal_id("-CONT", rec.holder);
        until("the holder ends", 10, || gone(rec.holder));
        assert_spared(&person);
        drop(job);
        end(&person);
        home.done();
    }
}

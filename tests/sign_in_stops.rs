//! gate never stops a hidden Studio in the middle of its sign-in, nor starts one while another signs
//! in (`studios`, "Signing in"): the fake Studio (`examples/gate-fake-studio.rs`) with scripted logs,
//! on a private desktop and a temporary home. Windows only: on a Mac both go by `mac/src/sign_in.rs`.
#![cfg(windows)]

mod common;

use common::{fake_studio, temp_folder, Watch};
use gate::copies::{Base, Copies, CopyEntry, NewCopy};
use gate::runner::Budget;
use gate::studios::{Config, Hold, StartTurns, Studios};
use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const STARTING: &str = "[FLog::StudioTimingLog] Authenticated : NO";
const LOGIN: &str = "[FLog::StudioKeyEvents] login (automatic) [start]";
const SIGNED_IN: &str = "[FLog::StudioKeyEvents] login [end][success]";
const REFUSED: &str = "[FLog::StudioKeyEvents] login [end][failure]";
const PAGE: &str = "[FLog::QuickSignInUtil] made up";

/// A wait for a sign-in that never comes to its end in a test: a stop that takes this long waited
/// where it shouldn't.
const LONG: Duration = Duration::from_secs(600);
/// How long a start waits at most where a thread stands in line for it: a test that fails still ends.
const A_MINUTE: Duration = Duration::from_secs(60);
/// Far more than any stop takes, far less than [`LONG`].
const AT_ONCE: Duration = Duration::from_secs(200);

/// One supervisor over copies of the fake Studio.
struct Rig {
    home: PathBuf,
    copies: Copies,
    cfg: Config,
    free: Arc<AtomicU64>,
}

impl Rig {
    /// `free`: free RAM in MB, 64 GB at first.
    fn new(name: &str) -> Rig {
        let home = temp_folder(&format!("gate-it-sign-in-{name}")).join(".gate");
        std::fs::create_dir_all(home.join("logs")).unwrap();
        let free = Arc::new(AtomicU64::new(64 * 1024));
        let f = free.clone();
        let mut cfg = Config::new(Budget::default(), Arc::new(move || Ok(f.load(Ordering::SeqCst))));
        cfg.exe = Some(fake_studio());
        cfg.desktop = "gate-sign-in-test".into();
        cfg.log_dir = Some(home.join("logs"));
        cfg.boot_timeout = LONG;
        cfg.sign_in_cap = LONG;
        cfg.sign_in_settle = Duration::from_millis(200);
        Rig { copies: Copies::new(&home), home, cfg, free }
    }

    fn copy(&self, id: &str, test: bool) -> CopyEntry {
        let file = self.copies.file(id);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, b"").unwrap();
        let e: CopyEntry = serde_json::from_value(json!({
            "id": id, "file": file, "sourcePlace": 1, "version": null, "base": "", "worktree": null,
            "commit": null, "created": "", "kind": if test { "test" } else { "copy" }
        }))
        .unwrap();
        let e2 = e.clone();
        self.copies.update(|reg| { reg.copies.push(e2); Ok(()) }).unwrap();
        e
    }

    fn start(&self) -> Studios {
        Studios::new(Copies::new(&self.home), self.cfg.clone())
    }

    /// A save of place 1.
    fn save(&self, name: &str, version: u64) -> Base {
        use rbx_dom_weak::{InstanceBuilder, WeakDom};
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        dom.insert(root, InstanceBuilder::new("Workspace").with_name(name));
        dom.insert(root, InstanceBuilder::new("ServerStorage").with_name("ServerStorage"));
        let mut bytes = vec![];
        rbx_binary::to_writer(&mut bytes, &dom, dom.root().children()).unwrap();
        let write = |_: Option<u64>, tmp: &Path| {
            std::fs::write(tmp, &bytes).unwrap();
            Ok(Some(version))
        };
        self.copies.ensure_base(1, None, &|| Some(version), &write).unwrap()
    }

    /// Copy `id` of that save, as `gate copy new` makes it.
    fn copy_of(&self, id: &str, base: &Base) -> CopyEntry {
        let new = NewCopy { id: Some(id.into()), default_id: id.into(), place: 1, worktree: None, commit: None, project: None, made_by: None };
        self.copies.create(&new, base).unwrap()
    }

    /// Studios take turns to start, as real ones do (`Config::load`).
    fn turns(&mut self, limit: Duration, settle: Duration) {
        self.cfg.start_turns = Some(StartTurns { limit, settle });
    }

    /// The log of a Studio on copy `id`: its command line, then `lines`.
    fn log(&self, id: &str, name: &str, lines: &[&str]) -> Log {
        let path = self.home.join("logs").join(format!("{name}_Studio_x_last.log"));
        std::fs::write(&path, format!("terms\nCommand line:\nC:\\x\\RobloxStudioBeta.exe {}\n\n", self.copies.file(id).display())).unwrap();
        let log = Log(path);
        lines.iter().for_each(|l| log.add(l));
        log
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(self.home.parent().unwrap());
    }
}

#[derive(Clone)]
struct Log(PathBuf);

impl Log {
    /// One more line, its process 0.1 s old.
    fn add(&self, line: &str) {
        self.add_at(0.1, line);
    }

    /// One more line, its process `age` seconds old.
    fn add_at(&self, age: f64, line: &str) {
        let line = format!("{},{age},aa,6,Info {line}\n", gate::auth::iso(gate::auth::now()));
        std::fs::File::options().append(true).open(&self.0).unwrap().write_all(line.as_bytes()).unwrap();
    }
}

fn row(st: &Studios, id: &str) -> Value {
    st.list().1["copies"].as_array().unwrap().iter().find(|c| c["id"] == id).unwrap().clone()
}

/// The line of its log in which a Studio names its process.
fn names(pid: u64) -> String {
    format!("[FLog::UIThreadNotifier] Constructing UIThreadNotifier for process '{pid}' with id 'x'")
}

/// Starts copy `id`: its Studio's process.
fn up_pid(st: &Studios, id: &str) -> u64 {
    let (code, v) = st.up(id);
    assert_eq!(code, 200, "{v}");
    v["pid"].as_u64().unwrap()
}

/// Stands in line for copy `id`'s Studio as the CLI does, asking again while serve answers with its
/// place there.
fn up_in_turn(st: &Studios, id: &str) -> (u16, Value) {
    loop {
        let r = st.up_wait(id, false, false, None);
        if r.0 != 409 || !r.1["queue"].is_object() {
            return r;
        }
    }
}

/// Until the first in line waits for another Studio's sign-in.
fn until_in_line(st: &Studios) {
    let t = Instant::now();
    while st.list().1["queue"][0]["waitingFor"] != "sign-in" {
        assert!(t.elapsed() < AT_ONCE, "nobody stood in line");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A start is refused for now, as Studio `pid` signs in, and nothing was started.
fn waits_for(st: &Studios, id: &str, pid: u64) {
    let (code, v) = st.up(id);
    assert_eq!((code, &v["retry"], &v["waitingFor"]), (409, &json!(true), &json!("sign-in")), "{v}");
    assert!(v["error"].as_str().unwrap().contains(&format!("(pid {pid}) is still signing in")), "{v}");
    assert_eq!(row(st, id)["state"], "down");
}

fn up(st: &Studios, id: &str) -> Watch {
    let (code, v) = st.up(id);
    assert_eq!(code, 200, "{v}");
    Watch::new(v["pid"].as_u64().unwrap() as u32)
}

/// Passes until `w`'s Studio is gone.
fn tick_until_gone(st: &Studios, w: &Watch) {
    let t = Instant::now();
    while !w.exited_within(Duration::from_millis(50)) {
        assert!(t.elapsed() < AT_ONCE, "never stopped");
        st.tick();
    }
}

const ALIVE: Duration = Duration::from_millis(500);
const GONE: Duration = Duration::from_secs(100);

#[test]
fn a_boot_timeout_due_during_a_sign_in_waits_and_then_happens() {
    let mut rig = Rig::new("timeout");
    rig.cfg.boot_timeout = Duration::from_millis(600);
    rig.copy("c", false);
    let st = rig.start();
    let w = up(&st, "c");
    let log = rig.log("c", "1", &[STARTING, LOGIN]);
    st.tick(); // its log was new: it moves
    std::thread::sleep(Duration::from_millis(1200));
    st.tick(); // due: nothing new since
    st.tick();
    assert!(!w.exited_within(ALIVE), "killed while it signed in");
    assert!(row(&st, "c")["lastKill"].is_null());
    log.add(SIGNED_IN);
    tick_until_gone(&st, &w);
    let c = row(&st, "c");
    assert!(c["lastKill"].as_str().unwrap().starts_with("boot timeout:"), "{c}");
    assert_eq!(c["state"], "booting", "started once more, as ever: {c}");
    let said = |t: &str| st.events.since(0).0.iter().filter(|e| e.text.contains(t)).count();
    assert_eq!(said("its Studio is signing in, so gate stops it only after that"), 1);
}

#[test]
fn a_login_that_never_ends_is_cut_off_at_the_cap() {
    let mut rig = Rig::new("cap");
    let cap = Duration::from_millis(2500);
    rig.cfg.sign_in_cap = cap;
    rig.cfg.boot_timeout = Duration::from_millis(100);
    rig.copy("asked", false);
    rig.copy("late", false);
    let st = rig.start();
    // asked for
    let w = up(&st, "asked");
    rig.log("asked", "1", &[LOGIN]);
    let t = Instant::now();
    assert_eq!(st.down("asked").1["stopped"], true);
    assert!(t.elapsed() >= cap && t.elapsed() < AT_ONCE, "{:?}", t.elapsed());
    assert!(w.exited_within(GONE));
    // the watchdog's: the pass that ends it comes on time, not only at the next regular one
    let mut cfg = rig.cfg.clone();
    cfg.watchdog_every = LONG;
    drop(st);
    let st = Studios::new(Copies::new(&rig.home), cfg);
    let w = up(&st, "late");
    rig.log("late", "2", &[LOGIN]);
    std::thread::sleep(Duration::from_millis(200));
    st.tick(); // its log was new: it moves
    std::thread::sleep(Duration::from_millis(300));
    let t = Instant::now();
    st.tick(); // due
    assert!(!st.pass_due(Instant::now()) || t.elapsed() >= cap);
    assert!(t.elapsed() >= cap || !w.exited_within(Duration::ZERO), "killed before the cap");
    while !st.pass_due(Instant::now()) {
        assert!(t.elapsed() < AT_ONCE, "no pass at the cap");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(t.elapsed() >= cap, "{:?}", t.elapsed());
    st.tick();
    assert!(w.exited_within(GONE));
    assert!(!st.pass_due(Instant::now()), "nothing is put off any more");
}

#[test]
fn down_waits_for_a_sign_in_without_the_studios_lock() {
    let rig = Rig::new("down");
    rig.copy("c", false);
    let st = rig.start();
    let w = up(&st, "c");
    let log = rig.log("c", "1", &[STARTING, LOGIN]);
    std::thread::scope(|s| {
        let down = s.spawn(|| st.down("c"));
        assert!(!w.exited_within(ALIVE), "killed while it signed in");
        // the copy list answers meanwhile
        let t = Instant::now();
        assert_eq!(row(&st, "c")["state"], "booting");
        assert!(t.elapsed() < AT_ONCE && !down.is_finished(), "{:?}", t.elapsed());
        log.add(SIGNED_IN);
        assert_eq!(down.join().unwrap().1["stopped"], true);
    });
    assert!(w.exited_within(GONE));
}

/// `gate studio up` while a `down` still waits for that copy's sign-in: it starts a new Studio once
/// the old one is stopped, and the `down` leaves the new one alone.
#[test]
fn an_up_during_a_waiting_down_starts_a_new_studio_after_it() {
    let rig = Rig::new("down-up");
    rig.copy("c", false);
    let st = rig.start();
    let old = up(&st, "c");
    let log = rig.log("c", "1", &[STARTING, LOGIN]);
    let (_, v) = std::thread::scope(|s| {
        let down = s.spawn(|| st.down("c"));
        assert!(!old.exited_within(ALIVE), "killed while it signed in");
        let again = s.spawn(|| st.up("c"));
        std::thread::sleep(ALIVE);
        assert!(!again.is_finished() && !down.is_finished(), "answered though the Studio is about to be stopped");
        log.add(SIGNED_IN);
        assert_eq!(down.join().unwrap().1["stopped"], true);
        again.join().unwrap()
    });
    assert_eq!(v["alreadyUp"], false, "{v}");
    assert!(old.exited_within(GONE));
    let new = Watch::new(v["pid"].as_u64().unwrap() as u32);
    assert!(!new.exited_within(ALIVE), "the down stopped the new Studio");
    assert_eq!(row(&st, "c")["pid"], v["pid"]);
}

/// The watchdog leaves a Studio someone stops to that stop: a boot timeout due meanwhile doesn't
/// start it once more, and a serve that stops refuses the `up` that waits for it.
#[test]
fn a_waiting_down_gets_no_boot_retry_and_a_stopping_serve_starts_nothing_after_it() {
    let mut rig = Rig::new("down-late");
    rig.cfg.boot_timeout = Duration::from_millis(100);
    rig.cfg.sign_in_cap = Duration::from_secs(6);
    rig.copy("c", false);
    let st = rig.start();
    let w = up(&st, "c");
    rig.log("c", "1", &[LOGIN]);
    std::thread::scope(|s| {
        let down = s.spawn(|| st.down("c"));
        while !down.is_finished() {
            st.tick();
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(down.join().unwrap().1["stopped"], true);
    });
    assert!(w.exited_within(GONE));
    let c = row(&st, "c");
    assert_eq!((&c["state"], &c["lastKill"]), (&json!("down"), &Value::Null), "{c}");

    up(&st, "c");
    rig.log("c", "2", &[LOGIN]);
    std::thread::scope(|s| {
        let down = s.spawn(|| st.down("c"));
        std::thread::sleep(ALIVE);
        let again = s.spawn(|| st.up("c"));
        std::thread::sleep(ALIVE);
        st.stop_all();
        let (code, v) = again.join().unwrap();
        assert_eq!((code, &v["waitingFor"]), (409, &json!("serve")), "{v}");
        down.join().unwrap();
    });
}

/// A copy someone stops isn't handed over, though that stop still waits.
#[test]
fn a_handover_stops_the_copy_a_waiting_down_is_for() {
    let rig = Rig::new("down-handover");
    rig.copy("c", false);
    let st = rig.start();
    let w = up(&st, "c");
    let log = rig.log("c", "1", &[LOGIN]);
    std::thread::scope(|s| {
        let down = s.spawn(|| st.down("c"));
        assert!(!w.exited_within(ALIVE), "killed while it signed in");
        let over = s.spawn(|| st.hand_over());
        std::thread::sleep(ALIVE);
        log.add(SIGNED_IN);
        assert_eq!(over.join().unwrap().unwrap()["handedOver"], json!([]));
        down.join().unwrap();
    });
    assert!(w.exited_within(GONE), "it lives on");
}

/// A login that has only just gone through gets `sign_in_settle` for its token to be saved, counted
/// by the age of the process.
#[test]
fn a_stop_waits_a_moment_after_the_login_went_through() {
    let mut rig = Rig::new("settle");
    rig.cfg.sign_in_settle = Duration::from_secs(4);
    rig.copy("c", false);
    let st = rig.start();
    let w = up(&st, "c");
    let started = Instant::now();
    std::thread::sleep(Duration::from_secs(1));
    let log = rig.log("c", "1", &[LOGIN]);
    let age = started.elapsed().as_secs_f64();
    log.add_at(age, SIGNED_IN);
    assert_eq!(st.down("c").1["stopped"], true);
    // (the process is a little older than `started`)
    let after = started.elapsed().as_secs_f64() - age;
    assert!(after > 2.5 && after < AT_ONCE.as_secs_f64(), "stopped {after} s after its login");
    assert!(w.exited_within(GONE));
}

/// Nothing in its log, no log at all, a log that can't be read, a login long over, up, or a stand-in
/// whose logs aren't read: no wait.
#[test]
fn a_studio_that_isnt_signing_in_is_stopped_at_once() {
    let mut rig = Rig::new("at-once");
    for id in ["starting", "nolog", "gone", "over", "up"] {
        rig.copy(id, false);
    }
    let st = rig.start();
    for id in ["starting", "nolog", "gone", "over", "up"] {
        let w = up(&st, id);
        match id {
            "starting" => drop(rig.log(id, "1", &[STARTING])),
            "over" => drop(rig.log(id, "2", &[STARTING, LOGIN, SIGNED_IN])),
            "gone" => {
                let log = rig.log(id, "3", &[LOGIN]);
                st.tick(); // knows it
                std::fs::remove_file(log.0).unwrap();
            }
            "up" => {
                assert!(st.copy_began(id));
                rig.log(id, "4", &[LOGIN]);
            }
            _ => {}
        }
        std::thread::sleep(Duration::from_millis(500)); // past the settling
        let t = Instant::now();
        assert_eq!(st.down(id).1["stopped"], true);
        assert!(t.elapsed() < AT_ONCE, "{id}: {:?}", t.elapsed());
        assert!(w.exited_within(GONE), "{id}");
    }
    drop(st);
    rig.cfg.log_dir = None;
    let st = rig.start();
    up(&st, "nolog");
    rig.log("nolog", "5", &[LOGIN]);
    let t = Instant::now();
    st.down("nolog");
    assert!(t.elapsed() < AT_ONCE, "{:?}", t.elapsed());
}

#[test]
fn serve_stopping_waits_only_for_the_studio_that_signs_in_and_starts_no_other() {
    let rig = Rig::new("stop-all");
    for id in ["signs", "boots", "later"] {
        rig.copy(id, false);
    }
    let st = rig.start();
    let (signs, boots) = (up(&st, "signs"), up(&st, "boots"));
    let log = rig.log("signs", "1", &[LOGIN]);
    std::thread::scope(|s| {
        let stop = s.spawn(|| st.stop_all());
        assert!(boots.exited_within(GONE), "the other one waited too");
        assert!(!signs.exited_within(ALIVE));
        let (code, v) = st.up("later");
        assert_eq!((code, &v["waitingFor"]), (409, &json!("serve")), "{v}");
        log.add(SIGNED_IN);
        stop.join().unwrap();
    });
    assert!(signs.exited_within(GONE));
}

/// Low RAM: the decision goes by the log as it is right then. Here the login begins after the pass
/// looked at the boots (the RAM is read after that).
#[test]
fn low_ram_leaves_a_studio_whose_sign_in_began_during_the_pass() {
    let mut rig = Rig::new("ram");
    rig.cfg.budget = Budget { idle_after_secs: 0, ..Budget::default() };
    rig.copy("boots", false);
    rig.copy("signs", false);
    let begins: Arc<Mutex<Option<Log>>> = Arc::default();
    let (free, b) = (rig.free.clone(), begins.clone());
    rig.cfg.free_ram = Arc::new(move || {
        if let Some(log) = b.lock().unwrap().take() {
            log.add(LOGIN);
        }
        Ok(free.load(Ordering::SeqCst))
    });
    let st = rig.start();
    let (boots, signs) = (up(&st, "boots"), up(&st, "signs"));
    rig.log("boots", "1", &[STARTING]);
    let log = rig.log("signs", "2", &[STARTING]);
    // below the soft floor, above the hard one
    rig.free.store(5 * 1024, Ordering::SeqCst);
    *begins.lock().unwrap() = Some(log.clone());
    st.tick();
    assert!(boots.exited_within(GONE), "{}", row(&st, "boots"));
    assert!(!signs.exited_within(ALIVE), "killed while it signed in");
    assert_eq!(st.list().1["lastWatchdog"]["putOff"], json!(["signs"]));
    log.add(SIGNED_IN);
    tick_until_gone(&st, &signs);
    assert!(row(&st, "signs")["lastKill"].as_str().unwrap().contains("low RAM"));
}

/// Below the hard floor a sign-in gets 5 s, whatever the usual cap.
#[test]
fn below_the_hard_floor_a_sign_in_gets_less_time() {
    let rig = Rig::new("hard");
    rig.copy("test-1", true);
    let st = rig.start();
    let w = up(&st, "test-1");
    rig.log("test-1", "1", &[LOGIN]);
    rig.free.store(1024, Ordering::SeqCst);
    let t = Instant::now();
    st.tick();
    assert!(t.elapsed() >= Duration::from_secs(5) || !w.exited_within(Duration::ZERO), "killed at once");
    while !st.pass_due(Instant::now()) {
        std::thread::sleep(Duration::from_millis(20));
    }
    st.tick();
    assert!(w.exited_within(GONE));
    assert!(t.elapsed() >= Duration::from_secs(5) && t.elapsed() < AT_ONCE, "{:?}", t.elapsed());
}

#[test]
fn a_refresh_waits_for_a_sign_in_before_it_restarts_the_studio() {
    let rig = Rig::new("refresh");
    let e = rig.copy_of("c", &rig.save("A", 7));
    let newer = rig.save("B", 8);
    let before = std::fs::read(&e.file).unwrap();
    let st = rig.start();
    let w = up(&st, "c");
    let log = rig.log("c", "1", &[LOGIN]);
    std::thread::scope(|s| {
        let refresh = s.spawn(|| st.refresh("c", &newer.sha256, Some(8)));
        assert!(!w.exited_within(ALIVE), "killed while it signed in");
        assert_eq!(st.hold("c"), Hold::Booting);
        assert_eq!(std::fs::read(&e.file).unwrap(), before, "the file was written under a running Studio");
        log.add(SIGNED_IN);
        let (code, v) = refresh.join().unwrap();
        assert_eq!((code, &v["restarted"]), (200, &json!(true)), "{v}");
    });
    assert!(w.exited_within(GONE));
}

/// A multiplayer test's server and clients log in too, in logs of their own: an up copy isn't
/// stopped under one. The log of a process that isn't there any more holds nothing up.
#[test]
fn a_multiplayer_tests_sign_in_holds_up_the_stop_of_its_copy() {
    let rig = Rig::new("children");
    let e = rig.copy("c", false);
    let report = rig.home.join("child.txt");
    std::fs::write(format!("{}.fake-args", e.file.display()), format!("--grandchild\n{}\n", report.display())).unwrap();
    let st = rig.start();
    let w = up(&st, "c");
    assert!(st.copy_began("c"));
    let t = Instant::now();
    let child: u32 = loop {
        if let Some(p) = std::fs::read_to_string(&report).ok().and_then(|t| t.lines().find_map(|l| l.strip_prefix("pid=")?.trim().parse().ok())) {
            break p;
        }
        assert!(t.elapsed() < AT_ONCE, "the fake's child never reported");
        std::thread::sleep(Duration::from_millis(50));
    };
    rig.log("c", "1", &[&names(4), LOGIN]);
    let log = rig.log("c", "2", &[&names(child.into()), LOGIN]);
    std::thread::scope(|s| {
        let down = s.spawn(|| st.down("c"));
        assert!(!w.exited_within(ALIVE), "killed while its test signed in");
        log.add(SIGNED_IN);
        assert_eq!(down.join().unwrap().1["stopped"], true);
    });
    assert!(w.exited_within(GONE));
}

/// A handover leaves copies alone, signing in or not, and waits only for the `gate test` Studio it
/// has to end.
#[test]
fn a_handover_waits_only_for_the_test_studio_it_ends() {
    let rig = Rig::new("handover");
    rig.copy("c", false);
    rig.copy("test-1", true);
    let st = rig.start();
    let (copy, test) = (up(&st, "c"), up(&st, "test-1"));
    let pid = row(&st, "c")["pid"].as_u64().unwrap() as u32;
    rig.log("c", "1", &[LOGIN]);
    let log = rig.log("test-1", "2", &[LOGIN]);
    std::thread::scope(|s| {
        let over = s.spawn(|| st.hand_over());
        assert!(!test.exited_within(ALIVE), "killed while it signed in");
        log.add(SIGNED_IN);
        let v = over.join().unwrap().unwrap();
        assert_eq!((&v["handedOver"], &v["killedTests"]), (&json!(["c"]), &json!(["test-1"])), "{v}");
    });
    assert!(test.exited_within(GONE) && !copy.exited_within(ALIVE));
    // adopted while it still boots: its log is found again, and a stop still waits for it
    drop(st);
    let st = rig.start();
    let v = st.adopt_handover();
    assert_eq!(v[0]["adopted"], true, "{v:?}");
    std::thread::scope(|s| {
        let down = s.spawn(|| st.down("c"));
        assert!(!copy.exited_within(ALIVE), "the adopted one was killed while it signed in");
        Log(rig.home.join("logs").join("1_Studio_x_last.log")).add(SIGNED_IN);
        down.join().unwrap();
    });
    assert!(copy.exited_within(GONE), "process {pid} lives on");
}

/// The orphan sweep at serve start: a leftover Studio on a copy's file may be signing in too.
#[test]
fn the_orphan_sweep_waits_for_a_sign_in() {
    let rig = Rig::new("sweep");
    let e = rig.copy("c", false);
    let mut child = Command::new(fake_studio()).arg(&e.file).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    let w = Watch::new(child.id());
    let log = rig.log("c", "1", &[LOGIN]);
    let st = rig.start();
    std::thread::scope(|s| {
        let sweep = s.spawn(|| st.sweep().unwrap());
        assert!(!w.exited_within(ALIVE), "killed while it signed in");
        log.add(SIGNED_IN);
        let found = sweep.join().unwrap();
        assert!(found.iter().any(|o| o["pid"] == child.id() && o["killed"] == true), "{found:?}");
    });
    assert!(w.exited_within(GONE));
    let _ = child.wait();
}

/// A reclaim (an idle copy stopped for a waiter) never stops a Studio while it signs in: the
/// round leaves it, and takes it once the sign-in is through.
#[test]
fn a_reclaim_never_stops_a_studio_that_signs_in() {
    let mut rig = Rig::new("reclaim");
    rig.cfg.budget = Budget { max_studios: 1, launch_estimate_mb: 100, min_free_after_launch_mb: 0, watchdog_floor_mb: 0, hard_floor_mb: 0, ..Budget::default() };
    rig.cfg.reclaim = gate::runner::ReclaimLimits { linger_ms: 200, play_idle_ms: 60_000, world_quiet_ms: 60_000 };
    rig.cfg.queue_keep = Duration::from_secs(600);
    // a Studio just up may still renew its sign-in (`may_sign_in`): long enough to be idle then
    rig.cfg.sign_in_settle = Duration::from_secs(3);
    rig.cfg.watchdog_every = Duration::from_millis(300);
    rig.copy("a", false);
    rig.copy("c", false);
    let st = Arc::new(rig.start());
    let w = up(&st, "a");
    assert!(st.copy_began("a"));
    let log = rig.log("a", "1", &[STARTING, LOGIN]);
    // c waits as the CLI does, asking again while serve answers with its place in line
    let st2 = st.clone();
    let waiter = std::thread::spawn(move || loop {
        let r = st2.up_wait("c", false, false, None);
        if r.0 == 409 && r.1["queue"].is_object() {
            continue;
        }
        return r;
    });
    let t = Instant::now();
    while st.list().1["queue"].as_array().unwrap().is_empty() {
        assert!(t.elapsed() < AT_ONCE, "c never queued");
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_millis(400));
    let round = |st: &Arc<Studios>| {
        st.tick();
        st.reclaim_round(Arc::new(gate::studios::NoGate)).map(|h| h.join().unwrap()).is_some()
    };
    assert!(!round(&st), "no round while it signs in");
    assert!(!round(&st));
    assert!(!w.exited_within(ALIVE), "reclaimed while it signed in");
    log.add(SIGNED_IN);
    std::thread::sleep(Duration::from_millis(3300));
    assert!(round(&st), "through the sign-in: reclaimed");
    assert!(w.exited_within(GONE));
    assert!(row(&st, "a")["lastKill"].as_str().unwrap_or("").starts_with("reclaimed for"), "{}", row(&st, "a"));
    let (code, v) = waiter.join().unwrap();
    assert_eq!(code, 200, "{v}");
}

/// A Rig for reclaim: one slot, copy `a` up and idle with a helper process in its job (Studio's
/// crash handler: not a Studio, so no multiplayer test, but `may_sign_in` looks at its logs),
/// and copy `c` waiting in line for the slot. Returns the Studios, `a`'s watch and the waiter.
fn reclaim_rig(rig: &mut Rig) -> (Arc<Studios>, Watch, std::thread::JoinHandle<(u16, Value)>) {
    rig.cfg.budget = Budget { max_studios: 1, launch_estimate_mb: 100, min_free_after_launch_mb: 0, watchdog_floor_mb: 0, hard_floor_mb: 0, ..Budget::default() };
    rig.cfg.reclaim = gate::runner::ReclaimLimits { linger_ms: 200, play_idle_ms: 60_000, world_quiet_ms: 60_000 };
    rig.cfg.queue_keep = Duration::from_secs(600);
    rig.cfg.watchdog_every = Duration::from_millis(300);
    let e = rig.copy("a", false);
    rig.copy("c", false);
    let helper = rig.home.join("crash-handler.exe");
    std::fs::write(format!("{}.fake-args", e.file.display()), format!("--helper\n{}\n", helper.display())).unwrap();
    let st = Arc::new(rig.start());
    let w = up(&st, "a");
    assert!(st.copy_began("a"));
    let t = Instant::now();
    while !rig.home.join("crash-handler.exe.txt").exists() {
        assert!(t.elapsed() < AT_ONCE, "the helper never started");
        std::thread::sleep(Duration::from_millis(20));
    }
    let st2 = st.clone();
    let waiter = std::thread::spawn(move || loop {
        let r = st2.up_wait("c", false, false, None);
        if r.0 == 409 && r.1["queue"].is_object() {
            continue;
        }
        return r;
    });
    let t = Instant::now();
    while st.list().1["queue"].as_array().unwrap().is_empty() {
        assert!(t.elapsed() < AT_ONCE, "c never queued");
        std::thread::sleep(Duration::from_millis(20));
    }
    // idle past the linger, the sign-in settle and a watchdog interval
    std::thread::sleep(Duration::from_millis(600));
    (st, w, waiter)
}

/// Real Studio's job holds its crash handler too, so serve can't tell from the process count
/// alone that no sign-in runs: the round reads the copy's logs before it marks, and reclaims an
/// idle copy whose logs show none (before, the round gave up on `Unknown` every time, silently).
#[test]
fn a_reclaim_takes_an_idle_copy_whose_job_holds_a_helper() {
    let mut rig = Rig::new("reclaim-helper");
    let (st, w, waiter) = reclaim_rig(&mut rig);
    st.tick();
    let ran = st.reclaim_round(Arc::new(gate::studios::NoGate)).map(|h| h.join().unwrap()).is_some();
    assert!(ran, "reclaimed: {}", st.events.json_since(0));
    assert!(w.exited_within(GONE));
    assert!(row(&st, "a")["lastKill"].as_str().unwrap_or("").starts_with("reclaimed for"), "{}", row(&st, "a"));
    assert_eq!(waiter.join().unwrap().0, 200);
}

/// The Gate half of a reclaim round whose world check takes longer than a log look holds.
struct SlowCheck;

impl gate::studios::ReclaimGate for SlowCheck {
    fn claim(&self, candidates: &[String], pick: &mut dyn FnMut(&[String]) -> Vec<String>) -> Vec<String> {
        pick(candidates)
    }
    fn release(&self, _: &[String], _: &[String]) {}
    fn world_check(&self, _: &str, _: std::time::Duration) -> gate::studios::WorldCheck {
        std::thread::sleep(Duration::from_millis(1500));
        gate::studios::WorldCheck::Clean
    }
}

/// A world check slower than a log look holds (a settled read per unit) still ends in a reclaim:
/// the round looks at the claimed copies' logs again after it, before the mark.
#[test]
fn a_reclaim_whose_world_check_is_slow_looks_at_the_logs_again() {
    let mut rig = Rig::new("reclaim-slow-check");
    let (st, w, waiter) = reclaim_rig(&mut rig);
    st.tick();
    let ran = st.reclaim_round(Arc::new(SlowCheck)).map(|h| h.join().unwrap()).is_some();
    assert!(ran, "reclaimed: {}", st.events.json_since(0));
    assert!(w.exited_within(GONE));
    assert_eq!(waiter.join().unwrap().0, 200);
}

/// The Gate half of a reclaim round that runs `then` once, just before it picks (a sign-in that
/// begins after the round looked at the logs and before its stop).
struct ThenPick(Mutex<Option<Box<dyn FnOnce() + Send>>>);

impl gate::studios::ReclaimGate for ThenPick {
    fn claim(&self, candidates: &[String], pick: &mut dyn FnMut(&[String]) -> Vec<String>) -> Vec<String> {
        if let Some(f) = self.0.lock().unwrap().take() {
            f();
        }
        pick(candidates)
    }
    fn release(&self, _: &[String], _: &[String]) {}
    fn world_check(&self, _: &str, _: std::time::Duration) -> gate::studios::WorldCheck {
        gate::studios::WorldCheck::Clean
    }
}

/// A reclaim is gate's own choice: a victim that begins to sign in after the mark is left
/// running when the sign-in wait runs out, never stopped mid-sign-in as an asked-for stop is.
#[test]
fn a_reclaim_leaves_a_studio_still_signing_in_at_the_cap() {
    let mut rig = Rig::new("reclaim-cap");
    rig.cfg.sign_in_cap = Duration::from_millis(1500);
    let (st, w, waiter) = reclaim_rig(&mut rig);
    st.tick();
    let (home, file) = (rig.home.clone(), rig.copies.file("a"));
    let begins = move || {
        let path = home.join("logs").join("1_Studio_x_last.log");
        std::fs::write(&path, format!("terms\nCommand line:\nC:\\x\\RobloxStudioBeta.exe {}\n\n", file.display())).unwrap();
        Log(path).add(LOGIN);
    };
    let gate = Arc::new(ThenPick(Mutex::new(Some(Box::new(begins)))));
    let round = st.reclaim_round(gate).expect("marked: no sign-in when it looked");
    round.join().unwrap();
    assert!(!w.exited_within(ALIVE), "stopped while it signed in");
    let a = row(&st, "a");
    assert_eq!(a["state"], "up", "{a}");
    assert!(a["lastKill"].is_null(), "{a}");
    let ev = st.events.json_since(0).to_string();
    assert!(ev.contains("left copy a running: its Studio was still signing in"), "{ev}");
    // open again: stopping it is allowed once more (asked for here), and the waiter gets the slot
    Log(rig.home.join("logs").join("1_Studio_x_last.log")).add(SIGNED_IN);
    assert_eq!(st.down("a").0, 200);
    assert!(w.exited_within(GONE));
    assert_eq!(waiter.join().unwrap().0, 200);
}

/// A `gate studio down` that waits for a sign-in frees its slot in a moment: no reclaim stops
/// someone's idle copy for a waiter meanwhile, and the waiter gets that slot.
#[test]
fn no_reclaim_while_a_studio_is_being_stopped() {
    let mut rig = Rig::new("reclaim-stopping");
    rig.cfg.budget = Budget { max_studios: 2, launch_estimate_mb: 100, min_free_after_launch_mb: 0, watchdog_floor_mb: 0, hard_floor_mb: 0, ..Budget::default() };
    rig.cfg.reclaim = gate::runner::ReclaimLimits { linger_ms: 200, play_idle_ms: 60_000, world_quiet_ms: 60_000 };
    rig.cfg.queue_keep = Duration::from_secs(600);
    rig.cfg.watchdog_every = Duration::from_millis(300);
    for id in ["a", "b", "c"] {
        rig.copy(id, false);
    }
    let st = Arc::new(rig.start());
    let wa = up(&st, "a");
    let wb = up(&st, "b");
    assert!(st.copy_began("b"));
    let log = rig.log("a", "1", &[STARTING, LOGIN]);
    let st2 = st.clone();
    let waiter = std::thread::spawn(move || loop {
        let r = st2.up_wait("c", false, false, None);
        if r.0 == 409 && r.1["queue"].is_object() {
            continue;
        }
        return r;
    });
    std::thread::scope(|s| {
        let down = s.spawn(|| st.down("a"));
        let t = Instant::now();
        while st.list().1["queue"].as_array().unwrap().is_empty() {
            assert!(t.elapsed() < AT_ONCE, "c never queued");
            std::thread::sleep(Duration::from_millis(20));
        }
        std::thread::sleep(Duration::from_millis(600));
        st.tick();
        let ran = st.reclaim_round(Arc::new(gate::studios::NoGate)).map(|h| h.join().unwrap()).is_some();
        assert!(!ran, "a slot is about to free: nothing reclaimed");
        assert!(!wb.exited_within(ALIVE), "the idle copy lives");
        assert!(!wa.exited_within(Duration::from_millis(50)), "killed while it signed in");
        log.add(SIGNED_IN);
        assert_eq!(down.join().unwrap().1["stopped"], true);
    });
    assert!(wa.exited_within(GONE));
    assert_eq!(waiter.join().unwrap().0, 200);
    assert!(!wb.exited_within(Duration::from_millis(50)));
}

/// Two Studios that renew the sign-in at once sign the person out. So a start waits until the last
/// one's log says that its login is through, and a moment more for its new token to be saved.
#[test]
fn a_start_waits_until_the_last_studios_sign_in_is_over() {
    let mut rig = Rig::new("turn");
    let settle = Duration::from_secs(4);
    rig.turns(LONG, settle);
    for id in ["a", "b", "c"] {
        rig.copy(id, false);
    }
    let st = rig.start();
    let a = up_pid(&st, "a");
    let started = Instant::now();
    waits_for(&st, "b", a); // no log yet
    let log = rig.log("a", "1", &[STARTING]);
    waits_for(&st, "b", a); // one that doesn't say whose it is
    log.add(&names(a));
    waits_for(&st, "b", a);
    log.add(LOGIN);
    waits_for(&st, "b", a);
    let age = started.elapsed().as_secs_f64();
    log.add_at(age, SIGNED_IN);
    waits_for(&st, "b", a);
    let t = Instant::now();
    while st.up("b").0 != 200 {
        assert!(t.elapsed() < AT_ONCE, "b never started");
        std::thread::sleep(Duration::from_millis(50));
    }
    // (the process is a little older than `started`)
    let after = started.elapsed().as_secs_f64() - age;
    assert!(after > settle.as_secs_f64() - 1.5, "b started {after} s after a's login");
    // and the third waits for the second
    let b = row(&st, "b")["pid"].as_u64().unwrap();
    waits_for(&st, "c", b);
}

/// A login that failed, or the sign-in page, saved nothing the next start could miss; and one whose
/// log never says how its login went holds nothing up past the limit.
#[test]
fn a_start_waits_no_longer_than_it_has_to() {
    let mut rig = Rig::new("turn-over");
    rig.turns(LONG, LONG);
    rig.cfg.budget.max_studios = 5;
    for id in ["failed", "page", "silent", "nolog", "last"] {
        rig.copy(id, false);
    }
    let st = rig.start();
    let pid = up_pid(&st, "failed");
    rig.log("failed", "1", &[&names(pid), STARTING, LOGIN, REFUSED]);
    let pid = up_pid(&st, "page");
    rig.log("page", "2", &[&names(pid), STARTING, PAGE]);
    let pid = up_pid(&st, "silent");
    rig.log("silent", "3", &[&names(pid), STARTING]);
    waits_for(&st, "nolog", pid);
    drop(st);

    rig.turns(Duration::from_secs(3), Duration::ZERO);
    let st = rig.start();
    let first = up_pid(&st, "nolog");
    let t = Instant::now();
    waits_for(&st, "last", first);
    while st.up("last").0 != 200 {
        assert!(t.elapsed() < AT_ONCE, "never started");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(t.elapsed() > Duration::from_secs(2), "started after {:?}", t.elapsed());
}

/// On a full CPU a login can begin late and still run when the limit is over: it holds up the next
/// start until it ends.
#[test]
fn a_start_waits_for_a_login_that_runs_past_the_limit() {
    let mut rig = Rig::new("turn-late");
    let limit = Duration::from_millis(500);
    rig.turns(limit, Duration::ZERO);
    rig.copy("a", false);
    rig.copy("b", false);
    let st = rig.start();
    let a = up_pid(&st, "a");
    let log = rig.log("a", "1", &[&names(a), STARTING, LOGIN]);
    std::thread::sleep(2 * limit);
    waits_for(&st, "b", a);
    log.add(SIGNED_IN);
    up(&st, "b");
}

/// The person's own Studio takes its turn too, though serve doesn't hold it: here one that somebody
/// started by hand (of stand-ins only those on this home's files count).
#[test]
fn a_start_waits_for_a_studio_that_gate_did_not_start() {
    let mut rig = Rig::new("turn-person");
    rig.turns(LONG, Duration::ZERO);
    rig.copy("c", false);
    let theirs = rig.home.join("theirs.rbxl");
    let mut child = Command::new(fake_studio()).arg(&theirs).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    let pid = u64::from(child.id());
    let st = rig.start();
    waits_for(&st, "c", pid);
    // its log names its own file, or none
    let path = rig.home.join("logs").join("1_Studio_x_last.log");
    std::fs::write(&path, "terms\nCommand line:\nC:\\x\\RobloxStudioBeta.exe\n\n").unwrap();
    let log = Log(path);
    log.add(&names(pid));
    log.add(LOGIN);
    waits_for(&st, "c", pid);
    log.add(SIGNED_IN);
    up(&st, "c");
    child.kill().unwrap();
    let _ = child.wait();
}

/// `--wait` stands in line for it and starts by itself, without the Studios lock meanwhile.
#[test]
fn a_waiter_starts_by_itself_once_the_sign_in_is_over() {
    let mut rig = Rig::new("turn-wait");
    rig.turns(A_MINUTE, Duration::from_millis(500));
    rig.cfg.queue_keep = LONG;
    rig.copy("a", false);
    rig.copy("b", false);
    let st = rig.start();
    let a = up_pid(&st, "a");
    let log = rig.log("a", "1", &[&names(a), STARTING, LOGIN]);
    std::thread::scope(|s| {
        let waiter = s.spawn(|| up_in_turn(&st, "b"));
        until_in_line(&st);
        std::thread::sleep(Duration::from_millis(1500));
        assert!(!waiter.is_finished() && row(&st, "b")["state"] == "down", "b started while a signed in");
        log.add(SIGNED_IN);
        let t = Instant::now();
        let (code, v) = waiter.join().unwrap();
        assert_eq!((code, &v["alreadyUp"]), (200, &json!(false)), "{v}");
        assert!(t.elapsed() < A_MINUTE / 2, "b waited for a's age, not its sign-in");
    });
}

/// The first in line starts next, not whoever asks first once the sign-in is over.
#[test]
fn a_waiter_starts_before_those_behind_it() {
    let mut rig = Rig::new("turn-order");
    rig.turns(A_MINUTE, Duration::ZERO);
    rig.cfg.queue_keep = LONG;
    for id in ["a", "b", "c"] {
        rig.copy(id, false);
    }
    let st = rig.start();
    let a = up_pid(&st, "a");
    let log = rig.log("a", "1", &[&names(a), STARTING, LOGIN]);
    std::thread::scope(|s| {
        let waiter = s.spawn(|| up_in_turn(&st, "b"));
        until_in_line(&st);
        log.add(SIGNED_IN);
        // b looks once a second, c right now
        let (code, v) = st.up("c");
        assert_eq!((code, &v["waitingFor"]), (409, &json!("sign-in")), "c went before b: {v}");
        let (code, v) = waiter.join().unwrap();
        assert_eq!((code, &v["alreadyUp"]), (200, &json!(false)), "{v}");
    });
    waits_for(&st, "c", row(&st, "b")["pid"].as_u64().unwrap());
}

/// Two `gate test` runs of the same moment: their Studios start one after the other.
#[test]
fn two_test_runs_of_one_moment_start_one_after_the_other() {
    let mut rig = Rig::new("turn-two");
    rig.turns(A_MINUTE, Duration::from_millis(500));
    rig.copy("t1", true);
    rig.copy("t2", true);
    let st = &rig.start();
    let pid = |id: &str| row(st, id)["pid"].as_u64();
    std::thread::scope(|s| {
        let runs = ["t1", "t2"].map(|id| s.spawn(move || st.up_in_line(id, false, false, None, &|| true, &|_| {})));
        let t = Instant::now();
        let first = loop {
            if let Some(id) = ["t1", "t2"].into_iter().find(|id| pid(id).is_some()) {
                break id;
            }
            assert!(t.elapsed() < AT_ONCE, "neither started");
            std::thread::sleep(Duration::from_millis(20));
        };
        let second = if first == "t1" { "t2" } else { "t1" };
        let log = rig.log(first, "1", &[&names(pid(first).unwrap()), STARTING, LOGIN]);
        std::thread::sleep(Duration::from_millis(1500));
        assert_eq!(pid(second), None, "both started at once");
        log.add(SIGNED_IN);
        let t = Instant::now();
        for r in runs {
            let (code, v) = r.join().unwrap();
            assert_eq!(code, 200, "{v}");
        }
        assert!(pid(second).is_some());
        assert!(t.elapsed() < A_MINUTE / 2, "{second} waited for {first}'s age, not its sign-in");
    });
}

/// The restart of a refresh is a start: it waits while another Studio signs in, `sign_in_cap` at
/// most, and never for the young Studio it is about to replace.
#[test]
fn a_refresh_waits_for_another_studios_sign_in() {
    let mut rig = Rig::new("turn-refresh");
    rig.turns(LONG, Duration::ZERO);
    let cap = Duration::from_millis(1500);
    rig.cfg.sign_in_cap = cap;
    let e = rig.copy_of("c", &rig.save("A", 7));
    rig.copy("other", false);
    let [newer, newest] = [("B", 8), ("C", 9)].map(|(name, version)| rig.save(name, version));
    let before = std::fs::read(&e.file).unwrap();
    let st = rig.start();
    let c = up_pid(&st, "c");
    rig.log("c", "1", &[&names(c), STARTING, LOGIN, SIGNED_IN]);
    let other = up_pid(&st, "other");
    let log = rig.log("other", "2", &[&names(other), STARTING, LOGIN]);
    let t = Instant::now();
    let (code, v) = st.refresh("c", &newer.sha256, Some(8));
    assert_eq!((code, &v["retry"], &v["waitingFor"]), (409, &json!(true), &json!("sign-in")), "{v}");
    assert!(t.elapsed() >= cap, "{:?}", t.elapsed());
    assert_eq!((row(&st, "c")["pid"].as_u64(), std::fs::read(&e.file).unwrap()), (Some(c), before), "nothing was changed");
    std::thread::scope(|s| {
        let refresh = s.spawn(|| st.refresh("c", &newer.sha256, Some(8)));
        std::thread::sleep(Duration::from_millis(300));
        log.add(SIGNED_IN);
        let (code, v) = refresh.join().unwrap();
        assert_eq!((code, &v["restarted"]), (200, &json!(true)), "{v}");
    });
    // c's own Studio is new and has no log yet
    let (code, v) = st.refresh("c", &newest.sha256, Some(9));
    assert_eq!((code, &v["restarted"]), (200, &json!(true)), "{v}");
}

/// The watchdog starts a Studio once more after a boot timeout. Of two that run out of time in the
/// same pass, the second waits for the first one's sign-in, on its old Studio.
#[test]
fn boot_retries_go_one_after_the_other() {
    let mut rig = Rig::new("turn-retry");
    rig.copy("a", false);
    rig.copy("b", false);
    rig.cfg.boot_timeout = Duration::from_millis(600);
    rig.cfg.sign_in_cap = A_MINUTE;
    rig.turns(LONG, Duration::ZERO);
    let st = rig.start();
    let old_a = up_pid(&st, "a");
    rig.log("a", "1", &[&names(old_a), STARTING, LOGIN, SIGNED_IN]);
    let old_b = up_pid(&st, "b");
    rig.log("b", "2", &[&names(old_b), STARTING, LOGIN, SIGNED_IN]);
    let b = Watch::new(old_b as u32);
    let pid = |id: &str| row(&st, id)["pid"].as_u64().unwrap();
    let t = Instant::now();
    while pid("a") == old_a {
        assert!(t.elapsed() < AT_ONCE, "a's boot never timed out: {}", row(&st, "a"));
        st.tick();
        std::thread::sleep(Duration::from_millis(50));
    }
    let new_a = pid("a");
    // (while it logs in its own time doesn't run out)
    let log = rig.log("a", "3", &[&names(new_a), STARTING, LOGIN]);
    for _ in 0..5 {
        st.tick();
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(pid("b"), old_b, "b started again while a signed in");
    assert!(!b.exited_within(ALIVE), "b was stopped though it can't start yet");
    log.add(SIGNED_IN);
    let t = Instant::now();
    while pid("b") == old_b {
        assert!(t.elapsed() < AT_ONCE, "b never started again: {}", row(&st, "b"));
        st.tick();
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(b.exited_within(GONE));
}

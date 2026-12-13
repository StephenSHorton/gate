//! The runner, end to end, with `examples/gate-fake-studio.rs` standing in for
//! Studio. Never starts Studio and never shows a window: the fake is a windowless GUI-subsystem
//! program on a private desktop.
//!
//! Runs on Windows and on a Mac, except the tests of what only Windows has (desktops, CPU caps,
//! commit caps). What only a Mac has is in `tests/mac_studios.rs`.
#![cfg(any(windows, target_os = "macos"))]
#![cfg_attr(not(windows), allow(dead_code, unused_imports))]

mod common;

use common::{fake_name, fake_studio, temp_folder, Watch};
use gate::runner::{self, LaunchOptions, StudioJob, BELOW_NORMAL_PRIORITY};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Not `gate-studio`, so a gate serve running on this PC and the tests don't share a desktop.
const TEST_DESKTOP: &str = "gate-runner-test";

/// How much longer than on a quiet PC this test file may wait (`GATE_TIME_SCALE`, default 10
/// here): upper bounds only, so a busy PC makes the tests slower, never failing.
fn scale() -> f64 {
    std::env::var("GATE_TIME_SCALE").ok().and_then(|v| v.parse::<f64>().ok()).filter(|v| v.is_finite()).unwrap_or(10.0).clamp(1.0, 1000.0)
}

fn scratch(name: &str) -> PathBuf {
    temp_folder(&format!("gate-runner-it-{name}"))
}

/// Where the Studios' records go on a Mac: never the real `~/.gate`.
fn records() -> PathBuf {
    std::env::temp_dir().join(format!("gate-runner-it-records-{}", std::process::id()))
}

/// `exe args` on the test desktop, recorded in [`records`].
fn options(exe: impl Into<PathBuf>, args: Vec<OsString>) -> LaunchOptions {
    #[cfg(target_os = "macos")]
    runner::set_holder_exe(env!("CARGO_BIN_EXE_gate"));
    let mut opts = LaunchOptions::new(exe, args);
    opts.desktop = TEST_DESKTOP.into();
    opts.record_dir = Some(records());
    opts
}

fn launch_fake(args: &[&str], cap_mb: Option<u64>) -> StudioJob {
    let mut opts = options(fake_studio(), args.iter().map(OsString::from).collect());
    opts.process_memory_cap_mb = cap_mb;
    runner::launch(&opts).expect("launch the fake Studio")
}

/// The fake's report as key=value pairs, once it has written it.
fn report(file: &Path) -> std::collections::HashMap<String, String> {
    let start = Instant::now();
    loop {
        if let Ok(text) = std::fs::read_to_string(file) {
            return text
                .lines()
                .filter_map(|l| l.split_once('=').map(|(k, v)| (k.to_string(), v.to_string())))
                .collect();
        }
        assert!(start.elapsed() < Duration::from_secs(20).mul_f64(scale()), "no report at {}", file.display());
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
#[cfg(windows)]
fn runs_hidden_below_normal_and_the_job_holds_the_grandchild_until_dropped() {
    let dir = scratch("tree");
    let (me, gc) = (dir.join("me.txt"), dir.join("gc.txt"));
    let job = launch_fake(
        &[
            r"C:\nowhere\gate-tree.rbxl",
            "--report",
            me.to_str().unwrap(),
            "--grandchild",
            gc.to_str().unwrap(),
        ],
        Some(512),
    );
    let mine = report(&me);
    let theirs = report(&gc);
    let gc_pid: u32 = mine["grandchild"].parse().expect("grandchild pid");
    assert_eq!(mine["pid"].parse::<u32>().unwrap(), job.pid());
    assert_eq!(theirs["pid"].parse::<u32>().unwrap(), gc_pid);

    // Both run on the private desktop, not the person's ("Default").
    assert_eq!(mine["desktop"], TEST_DESKTOP);
    assert_eq!(theirs["desktop"], TEST_DESKTOP);
    assert_eq!(job.desktop(), TEST_DESKTOP);

    // Below normal, the grandchild too (the job forces the class on every process).
    assert_eq!(runner::priority_class(job.pid()).unwrap(), BELOW_NORMAL_PRIORITY);
    assert_eq!(runner::priority_class(gc_pid).unwrap(), BELOW_NORMAL_PRIORITY);

    // The job lists both, and their memory.
    let mut pids = job.processes().unwrap();
    pids.sort();
    let mut want = vec![job.pid(), gc_pid];
    want.sort();
    assert_eq!(pids, want);
    let mem = job.memory().unwrap();
    assert_eq!(mem.len(), 2);
    assert!(mem.iter().all(|m| m.working_set_bytes > 0 && m.private_bytes > 0), "{mem:?}");
    assert!(job.is_alive());
    assert_eq!(job.exit_code(), None);

    // Dropping the handle kills the whole tree (KILL_ON_JOB_CLOSE).
    let (main, grand) = (Watch::new(job.pid()), Watch::new(gc_pid));
    assert!(!grand.exited_within(Duration::from_millis(100)));
    drop(job);
    assert!(main.exited_within(Duration::from_secs(10).mul_f64(scale())), "fake Studio outlived its job");
    assert!(grand.exited_within(Duration::from_secs(10).mul_f64(scale())), "grandchild {gc_pid} outlived the job");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[cfg(windows)]
fn the_per_process_memory_cap_refuses_a_big_commit() {
    let dir = scratch("cap");
    let file = dir.join("r.txt");
    let job = launch_fake(&["--report", file.to_str().unwrap(), "--alloc-mb", "256"], Some(64));
    assert_eq!(job.wait(Duration::from_secs(20).mul_f64(scale())), Some(3), "the fake should have been refused its 256 MB");
    assert_eq!(report(&file)["alloc"], "refused");
    assert!(!job.is_alive());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn under_the_cap_memory_is_committed_and_reported() {
    let dir = scratch("mem");
    let file = dir.join("r.txt");
    let job = launch_fake(&["--report", file.to_str().unwrap(), "--alloc-mb", "96"], Some(256));
    assert_eq!(report(&file)["alloc"], "ok");
    let m = runner::process_memory(job.pid()).unwrap();
    assert!(m.private_bytes >= 96 * 1024 * 1024, "{m:?}");
    assert!(m.working_set_bytes >= 96 * 1024 * 1024, "{m:?}");
    job.kill().unwrap();
    assert_eq!(job.wait(Duration::from_secs(10).mul_f64(scale())), Some(1));
}

#[test]
fn wait_and_exit_code() {
    let job = launch_fake(&["--sleep-ms", "100"], Some(256));
    assert_eq!(job.wait(Duration::from_secs(20).mul_f64(scale())), Some(0));
    assert_eq!(job.exit_code(), Some(0));
    // The job drops an exited process from its list a moment after the exit is signalled.
    let start = Instant::now();
    while !job.processes().unwrap().is_empty() {
        assert!(start.elapsed() < Duration::from_secs(10).mul_f64(scale()), "{:?} still listed", job.processes());
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The hard CPU cap holds a job that wants every core to its share of the whole machine.
#[test]
#[cfg(windows)]
fn the_cpu_cap_holds_a_busy_job_to_its_share() {
    let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
    let mut opts = options(fake_studio(), vec!["--spin-threads".into(), cores.to_string().into(), "--sleep-ms".into(), "5000".into()]);
    opts.process_memory_cap_mb = Some(256);
    opts.cpu_cap_percent = Some(10);
    let job = runner::launch(&opts).expect("launch the fake Studio");
    assert_eq!(job.cpu_cap_percent().unwrap(), Some(10));
    let start = Instant::now();
    std::thread::sleep(Duration::from_secs(3));
    let used = job.cpu_time().unwrap().as_secs_f64();
    let wall = start.elapsed().as_secs_f64() + 0.5; // the spin starts a moment before `launch` returns
    // Uncapped it would use about cores x wall; capped, 10% of that. Allow 2.5x for timing.
    let allowed = 0.10 * cores as f64 * wall * 2.5;
    eprintln!("cpu cap 10%: {used:.2} s CPU in {wall:.1} s on {cores} cores (uncapped would be ~{:.1})", cores as f64 * wall);
    assert!(used <= allowed, "{used:.2} s CPU in {wall:.1} s on {cores} cores, cap 10% allows ~{:.2}", allowed / 2.5);
    assert!(used > 0.05, "the fake never spun ({used:.3} s)");
    job.kill().unwrap();

    // No cap asked: Windows holds none.
    let mut opts = options(fake_studio(), vec!["--sleep-ms".into(), "100".into()]);
    opts.cpu_cap_percent = None;
    let job = runner::launch(&opts).unwrap();
    assert_eq!(job.cpu_cap_percent().unwrap(), None);
    assert_eq!(job.wait(Duration::from_secs(20).mul_f64(scale())), Some(0));
}

/// A running job takes a CPU weight and reads it back; a hard cap set later replaces it, and a
/// weight set after that replaces the cap (an adopted copy from an older serve), each reading
/// `None` while the other is on. `None` turns rate control off.
#[test]
#[cfg(windows)]
fn a_cpu_weight_reads_back_and_a_hard_cap_replaces_it() {
    let mut opts = options(fake_studio(), vec!["--sleep-ms".into(), "20000".into()]);
    opts.process_memory_cap_mb = Some(256);
    opts.cpu_cap_percent = None;
    let job = runner::launch(&opts).expect("launch the fake Studio");
    assert_eq!((job.cpu_weight().unwrap(), job.cpu_cap_percent().unwrap()), (None, None), "launched unrestricted");
    job.set_cpu_weight(1).unwrap();
    assert_eq!((job.cpu_weight().unwrap(), job.cpu_cap_percent().unwrap()), (Some(1), None));
    job.set_cpu_cap(12).unwrap();
    assert_eq!((job.cpu_weight().unwrap(), job.cpu_cap_percent().unwrap()), (None, Some(12)), "the hard cap replaced the weight");
    job.set_cpu_limit(Some(runner::CpuLimit::Weight(3))).unwrap();
    assert_eq!((job.cpu_weight().unwrap(), job.cpu_cap_percent().unwrap()), (Some(3), None), "a weight replaced the hard cap");
    job.set_cpu_limit(None).unwrap();
    assert_eq!((job.cpu_weight().unwrap(), job.cpu_cap_percent().unwrap()), (None, None), "rate control off");
    job.kill().unwrap();
}

#[test]
fn kill_process_only_touches_its_own_job() {
    let dir = scratch("killone");
    let (me, gc) = (dir.join("me.txt"), dir.join("gc.txt"));
    let job = launch_fake(&["--report", me.to_str().unwrap(), "--grandchild", gc.to_str().unwrap()], Some(256));
    let gc_pid: u32 = report(&me)["grandchild"].parse().unwrap();
    report(&gc);
    let other = launch_fake(&[], Some(256));
    let e = job.kill_process(other.pid()).unwrap_err();
    assert!(e.contains("isn't one of"), "{e}");
    assert!(other.is_alive());

    // The watchdog's move: kill the child, the main process lives on.
    let grand = Watch::new(gc_pid);
    job.kill_process(gc_pid).unwrap();
    assert!(grand.exited_within(Duration::from_secs(10).mul_f64(scale())));
    assert!(job.is_alive());
    let start = Instant::now();
    while job.processes().unwrap() != vec![job.pid()] {
        assert!(start.elapsed() < Duration::from_secs(10).mul_f64(scale()), "{:?}", job.processes());
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn orphan_sweep_reads_command_lines_and_skips_held_pids() {
    let dir = scratch("orphan");
    let file = dir.join("r.txt");
    let place = format!("{}gate-orphan-{}.rbxl", if cfg!(windows) { r"C:\nowhere\" } else { "/nowhere/" }, std::process::id());
    let job = launch_fake(&[&place, "--report", file.to_str().unwrap()], Some(256));
    report(&file);

    let all = runner::list_processes_named(&fake_name()).unwrap();
    let (_, line) = all.iter().find(|(p, _)| *p == job.pid()).expect("the fake in the process list");
    assert!(line.contains(&place), "{line}");

    let found = runner::sweep_orphans_named(&fake_name().to_ascii_uppercase(), &[]).unwrap();
    let o = found.iter().find(|o| o.pid == job.pid()).expect("an orphan candidate");
    assert_eq!(o.file, format!("gate-orphan-{}.rbxl", std::process::id()));

    let held = runner::sweep_orphans_named(&fake_name(), &[job.pid()]).unwrap();
    assert!(held.iter().all(|o| o.pid != job.pid()));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn free_ram_is_plausible() {
    let free = runner::free_ram_mb().unwrap();
    assert!(free > 0 && free < 16 * 1024 * 1024, "{free}");
}

#[test]
#[cfg(windows)]
fn launch_refuses_the_persons_desktop_and_a_missing_exe() {
    let mut opts = options(fake_studio(), vec![]);
    opts.desktop = "Default".into();
    assert!(runner::launch(&opts).unwrap_err().contains("isn't a private desktop"));
    let opts = options(r"C:\nowhere\RobloxStudioBeta.exe", vec![]);
    assert!(runner::launch(&opts).unwrap_err().contains("doesn't exist"));
}

#[test]
#[cfg(windows)]
fn window_check_sees_the_persons_screen_only() {
    // Explorer owns the taskbar on this desktop when tests run in a normal session.
    if runner::current_desktop_name().as_deref() == Ok("Default") {
        if let Some((pid, _)) = runner::list_processes_named("explorer.exe").unwrap().first() {
            assert!(runner::has_window_on_this_desktop(*pid), "explorer {pid} has no window here");
        }
    }
    assert!(!runner::has_window_on_this_desktop(std::process::id()), "the test process has no windows");
}

#[test]
fn a_handed_off_job_outlives_its_holder_and_is_adopted_whole() {
    let dir = scratch("handoff");
    let (me, gc) = (dir.join("me.txt"), dir.join("gc.txt"));
    let mut opts = options(
        fake_studio(),
        ["--report", me.to_str().unwrap(), "--grandchild", gc.to_str().unwrap(), "--sleep-ms", "120000"].iter().map(OsString::from).collect(),
    );
    opts.process_memory_cap_mb = Some(256);
    opts.cpu_cap_percent = Some(7);
    let job = runner::launch(&opts).expect("launch the fake Studio");
    let gc_pid: u32 = report(&me)["grandchild"].parse().unwrap();
    report(&gc);
    let (main_w, gc_w) = (Watch::new(job.pid()), Watch::new(gc_pid));

    // Handed off, the old holder's handles close and nothing dies.
    let h = job.hand_off().unwrap();
    assert_eq!((h.pid, h.desktop.as_str()), (job.pid(), TEST_DESKTOP));
    drop(job);
    assert!(!main_w.exited_within(Duration::from_millis(500)), "the Studio died with its old holder");
    assert!(!gc_w.exited_within(Duration::from_millis(50)), "its child died with the old holder");

    // A reused pid (another start time) is refused, and leaves the hand-off as it was.
    let e = runner::adopt_in(&runner::Handoff { created: h.created + 1, ..h.clone() }, &records()).unwrap_err();
    assert!(e.contains("pid was reused"), "{e}");

    // Adopted: the same job, limits and all; the new holder sees both processes and can kill one.
    let job = runner::adopt_in(&h, &records()).unwrap();
    assert_eq!(job.pid(), h.pid);
    assert!(job.is_alive());
    let mut pids = job.processes().unwrap();
    pids.sort();
    let mut want = vec![h.pid, gc_pid];
    want.sort();
    assert_eq!(pids, want);
    if cfg!(windows) {
        assert_eq!(job.cpu_cap_percent().unwrap(), Some(7), "the CPU cap went across");
        job.set_cpu_cap(9).unwrap();
        assert_eq!(job.cpu_cap_percent().unwrap(), Some(9));
        job.set_cpu_weight(2).unwrap();
        assert_eq!((job.cpu_weight().unwrap(), job.cpu_cap_percent().unwrap()), (Some(2), None), "an adopted job takes a weight");
        assert_eq!(runner::priority_class(gc_pid).unwrap(), BELOW_NORMAL_PRIORITY);
    }
    // The Studio's own handle is gone: adopting twice fails.
    assert!(runner::adopt_in(&h, &records()).is_err(), "the job handle was left inside the Studio");

    // Kill-on-close holds again: the new holder's drop kills both.
    drop(job);
    assert!(main_w.exited_within(Duration::from_secs(10).mul_f64(scale())), "the adopted Studio outlived its new holder");
    assert!(gc_w.exited_within(Duration::from_secs(10).mul_f64(scale())), "its child outlived the new holder");
    let _ = std::fs::remove_dir_all(&dir);
}

//! `gate view`: finds gate-view and runs it detached (window) or piped (everything else).
//! gate-view is `examples/gate-fake-view.rs` through `GATE_VIEW_EXE`: no window, no registry,
//! never the real viewer (`GATE_VIEW_EXE` wins over the gate-view.exe beside gate).

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

/// `cargo build --example gate-fake-view` puts it in target/<profile>/examples.
fn fake_view() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    let profile = exe.parent().unwrap().parent().unwrap();
    let fake = profile.join("examples").join(format!("gate-fake-view{}", std::env::consts::EXE_SUFFIX));
    assert!(fake.is_file(), "{} is missing: run `cargo build --example gate-fake-view` first (or plain `cargo test`, which builds examples)", fake.display());
    fake
}

fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("gate-view-it-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn gate(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> (i32, String, String, Duration) {
    let mut c = Command::new(env!("CARGO_BIN_EXE_gate"));
    c.args(args).current_dir(dir).env("GATE_VIEW_EXE", fake_view()).env("USERPROFILE", dir).env("HOME", dir);
    for (k, v) in env {
        c.env(k, v);
    }
    let t = Instant::now();
    let out = c.output().unwrap();
    (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).into(), String::from_utf8_lossy(&out.stderr).into(), t.elapsed())
}

#[test]
fn view_relays_output_and_exit_code() {
    let dir = scratch("relay");
    let (code, out, err, _) = gate(&dir, &["view", "m.rbxm", "--info", "--json"], &[("GATE_FAKE_VIEW_EXIT", "2")]);
    assert_eq!(code, 2, "exit code passed through; stderr: {err}");
    let v: Value = serde_json::from_str(out.trim()).unwrap_or_else(|e| panic!("{e}: {out}"));
    assert_eq!(v["args"], serde_json::json!(["m.rbxm", "--info", "--json"]), "arguments unchanged");
    assert!(err.contains("fake stderr"), "stderr relayed: {err}");

    // Timeout: gate-view is stopped, one JSON error on stdout, exit 1.
    let (code, out, _, took) = gate(&dir, &["view", "--status", "--json"], &[("GATE_FAKE_VIEW_SLEEP_MS", "30000"), ("GATE_VIEW_TIMEOUT_SECS", "1")]);
    assert_eq!(code, 1);
    let v: Value = serde_json::from_str(out.trim()).unwrap_or_else(|e| panic!("{e}: {out}"));
    assert!(v["error"].as_str().unwrap().contains("didn't finish"), "{v}");
    assert!(took < Duration::from_secs(25), "killed at the timeout, not after the fake's 30 s: {took:?}");

    // GATE_VIEW_EXE naming nothing: exit 1, says what to do.
    let mut c = Command::new(env!("CARGO_BIN_EXE_gate"));
    let out = c.args(["view", "m.rbxm", "--info", "--json"]).current_dir(&dir).env("GATE_VIEW_EXE", dir.join("nope.exe")).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(v["error"].as_str().unwrap().contains("GATE_VIEW_EXE"), "{v}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn view_window_mode_is_detached_with_null_handles() {
    let dir = scratch("detached");
    let file = dir.join("m.rbxm");
    std::fs::write(&file, b"<roblox!").unwrap();
    let mark = dir.join("mark.jsonl");
    let mark_s = mark.display().to_string();
    // The fake sleeps 10 s after marking: gate must return long before it ends.
    let (code, out, err, took) = gate(&dir, &["view", "m.rbxm", "--select", "Workspace.A"], &[("GATE_FAKE_VIEW_MARK", &mark_s), ("GATE_FAKE_VIEW_SLEEP_MS", "10000")]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("opened m.rbxm in gate-view"), "{out}");
    assert!(!out.contains("fake") && !err.contains("fake"), "the viewer's output isn't relayed: {out} {err}");
    assert!(took < Duration::from_secs(9), "gate waited for the viewer ({took:?})");
    // The fake ran with the arguments unchanged.
    let start = Instant::now();
    // The file is there a moment before its whole line is.
    let read = || std::fs::read_to_string(&mark).unwrap_or_default();
    while !read().ends_with('\n') && start.elapsed() < Duration::from_secs(60) {
        std::thread::sleep(Duration::from_millis(50));
    }
    let line = read();
    assert!(!line.is_empty(), "the fake ran");
    let v: Value = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(v["args"], serde_json::json!(["m.rbxm", "--select", "Workspace.A"]));

    // No arguments: gate's own usage error, gate-view never started (it would open its
    // "no file" window). A flag the window doesn't take: piped, so its error comes back.
    std::fs::remove_file(&mark).unwrap();
    let (code, _, err, _) = gate(&dir, &["view"], &[("GATE_FAKE_VIEW_MARK", &mark_s)]);
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("gate view needs a file"), "{err}");
    assert!(!mark.exists(), "gate-view was started with no arguments");
    let (code, out, _, _) = gate(&dir, &["view", "m.rbxm", "--frobnicate"], &[("GATE_FAKE_VIEW_EXIT", "2")]);
    assert_eq!(code, 2);
    assert!(out.contains("--frobnicate"), "relayed, not detached: {out}");

    // A missing file is gate's own error, before anything starts.
    let (code, _, err, _) = gate(&dir, &["view", "missing.rbxm"], &[("GATE_FAKE_VIEW_MARK", &mark_s)]);
    assert_eq!(code, 1);
    assert!(err.contains("isn't a file"), "{err}");

    // A folder that can't hold a world is too; a world folder goes to gate-view like a file.
    std::fs::create_dir_all(dir.join("world")).unwrap();
    let (code, _, err, _) = gate(&dir, &["view", "world"], &[("GATE_FAKE_VIEW_MARK", &mark_s)]);
    assert_eq!(code, 1);
    assert!(err.contains("isn't a gate world folder"), "{err}");
    assert!(!mark.exists());
    std::fs::write(dir.join("world/units.json"), "[]").unwrap();
    let (code, out, err, _) = gate(&dir, &["view", "world"], &[("GATE_FAKE_VIEW_MARK", &mark_s)]);
    assert!(code == 0 && out.contains("opened world"), "{out}{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

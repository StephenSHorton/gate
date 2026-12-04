//! A stand-in for Roblox Studio, launched by `tests/runner.rs` through the real runner so the
//! tests never start Studio. A GUI-subsystem program like Studio (so it never has a console
//! window, and `CREATE_NO_WINDOW` is ignored for it exactly as for Studio), and it never makes
//! a window.
//!
//! Arguments (anything else, such as a `gate-*.rbxl` path, is ignored like a place file):
//! - `--report <file>`: when set up, write `desktop=`, `pid=`, `alloc=` and `grandchild=`
//!   lines to `<file>` (written whole, then renamed into place).
//! - `--alloc-mb <n>`: commit and touch n MB first; `alloc=refused` and exit 3 if the job's
//!   memory cap says no.
//! - `--grandchild <file>`: start a copy of itself with `--report <file>` and the same sleep.
//! - `--sleep-ms <n>`: then sleep this long (default 60 s) and exit 0.
#![cfg_attr(windows, windows_subsystem = "windows")]

use std::path::PathBuf;
use std::time::Duration;

fn main() {
    let mut report: Option<PathBuf> = None;
    let mut grandchild: Option<PathBuf> = None;
    let mut alloc_mb = 0usize;
    let mut sleep_ms = 60_000u64;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--report" => report = args.next().map(PathBuf::from),
            "--grandchild" => grandchild = args.next().map(PathBuf::from),
            "--alloc-mb" => alloc_mb = args.next().and_then(|v| v.parse().ok()).unwrap_or(0),
            "--sleep-ms" => sleep_ms = args.next().and_then(|v| v.parse().ok()).unwrap_or(sleep_ms),
            _ => {}
        }
    }

    let mut lines = vec![format!("pid={}", std::process::id())];
    #[cfg(windows)]
    lines.push(format!("desktop={}", gate::runner::current_desktop_name().unwrap_or_else(|e| format!("error: {e}"))));

    // Held until exit so the memory stays committed while the test looks.
    let mut held: Vec<u8> = Vec::new();
    if alloc_mb > 0 {
        let bytes = alloc_mb * 1024 * 1024;
        if held.try_reserve_exact(bytes).is_err() {
            lines.push("alloc=refused".into());
            write_report(report.as_ref(), &lines);
            std::process::exit(3);
        }
        held.resize(bytes, 1); // touch every page
        lines.push("alloc=ok".into());
    }

    if let Some(file) = &grandchild {
        let exe = std::env::current_exe().expect("own path");
        let mut cmd = std::process::Command::new(exe);
        cmd.arg("--report").arg(file).arg("--sleep-ms").arg(sleep_ms.to_string());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW, belt and braces
        }
        match cmd.spawn() {
            Ok(child) => lines.push(format!("grandchild={}", child.id())),
            Err(e) => lines.push(format!("grandchild=error: {e}")),
        }
    }

    write_report(report.as_ref(), &lines);
    std::thread::sleep(Duration::from_millis(sleep_ms));
    std::hint::black_box(&held);
}

fn write_report(report: Option<&PathBuf>, lines: &[String]) {
    let Some(file) = report else { return };
    let tmp = file.with_extension("tmp");
    if std::fs::write(&tmp, lines.join("\n") + "\n").is_ok() {
        let _ = std::fs::rename(&tmp, file);
    }
}

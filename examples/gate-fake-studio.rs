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
//!   On a Mac the copy has another name (`<file>.helper`), since there a child with Studio's own
//!   program isn't gate's.
//! - `--studio-child <file> <mb>`: start itself under its own name, as the hidden Studio starts the
//!   person's on a Mac, with `--report <file>`, `--grandchild <file>.child` and `--alloc-mb <mb>`.
//! - `--helper <file>`: start a copy of itself under another program name (`<file>`, a path
//!   ending in `.exe` on Windows) with `--report <file>.txt` and the same sleep, as Studio starts
//!   its crash handler: a process in the job that isn't a Studio.
//! - `--sleep-ms <n>`: then sleep this long (default 60 s) and exit 0.
//! - `--spin-threads <n>`: keep n threads busy (pure CPU) for the whole sleep, so tests can see
//!   the job's CPU cap hold it back.
//! - `--write-on-exit <file> <text>`: write `<text>` to `<file>` just before exiting (as Studio
//!   rewrites its settings files when it closes).
//! - `--hold-open <file>`: keep `<file>` open until exit, as Studio does its log.
//! - A `<place>.rbxl` argument whose `<place>.rbxl.fake-args` exists: that file's lines are
//!   read as more arguments (serve launches a copy with the place file alone).
#![cfg_attr(windows, windows_subsystem = "windows")]

use std::path::PathBuf;
use std::time::Duration;

fn main() {
    let mut report: Option<PathBuf> = None;
    let mut grandchild: Option<PathBuf> = None;
    let mut studio_child: Option<(String, String)> = None;
    let mut helper: Option<PathBuf> = None;
    let mut alloc_mb = 0usize;
    let mut sleep_ms = 60_000u64;
    let mut spin_threads = 0usize;
    let mut write_on_exit: Option<(PathBuf, String)> = None;
    let mut all: Vec<String> = vec![];
    for a in std::env::args().skip(1) {
        let extra = std::path::Path::new(&format!("{a}.fake-args")).to_path_buf();
        all.push(a);
        if let Ok(text) = std::fs::read_to_string(&extra) {
            all.extend(text.lines().filter(|l| !l.is_empty()).map(String::from));
        }
    }
    let mut open: Vec<std::fs::File> = vec![];
    let mut args = all.into_iter();
    while let Some(a) = args.next() {
        match a.as_str() {
            "--write-on-exit" => {
                if let (Some(f), Some(t)) = (args.next(), args.next()) {
                    write_on_exit = Some((PathBuf::from(f), t));
                }
            }
            "--hold-open" => open.extend(args.next().and_then(|f| std::fs::File::open(f).ok())),
            "--report" => report = args.next().map(PathBuf::from),
            "--grandchild" => grandchild = args.next().map(PathBuf::from),
            "--studio-child" => studio_child = args.next().zip(args.next()),
            "--helper" => helper = args.next().map(PathBuf::from),
            "--alloc-mb" => alloc_mb = args.next().and_then(|v| v.parse().ok()).unwrap_or(0),
            "--spin-threads" => spin_threads = args.next().and_then(|v| v.parse().ok()).unwrap_or(0),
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
        let mut exe = std::env::current_exe().expect("own path");
        if cfg!(target_os = "macos") {
            let mut helper = file.clone().into_os_string();
            helper.push(".helper");
            std::fs::copy(&exe, &helper).expect("copy itself");
            exe = helper.into();
        }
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

    if let Some(file) = &helper {
        let exe = std::env::current_exe().expect("own path");
        let _ = std::fs::copy(&exe, file);
        let mut cmd = std::process::Command::new(file);
        cmd.arg("--report").arg(format!("{}.txt", file.display())).arg("--sleep-ms").arg(sleep_ms.to_string());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW, belt and braces
        }
        match cmd.spawn() {
            Ok(child) => lines.push(format!("helper={}", child.id())),
            Err(e) => lines.push(format!("helper=error: {e}")),
        }
    }

    if let Some((file, mb)) = &studio_child {
        let mut cmd = std::process::Command::new(std::env::current_exe().expect("own path"));
        cmd.args(["--report", file, "--grandchild", &format!("{file}.child"), "--alloc-mb", mb, "--sleep-ms", &sleep_ms.to_string()]);
        match cmd.spawn() {
            Ok(child) => lines.push(format!("studio-child={}", child.id())),
            Err(e) => lines.push(format!("studio-child=error: {e}")),
        }
    }

    let until = std::time::Instant::now() + Duration::from_millis(sleep_ms);
    for _ in 0..spin_threads {
        std::thread::spawn(move || {
            let mut x = 0u64;
            while std::time::Instant::now() < until {
                for _ in 0..10_000 {
                    x = std::hint::black_box(x.wrapping_mul(6364136223846793005).wrapping_add(1));
                }
            }
        });
    }
    write_report(report.as_ref(), &lines);
    std::thread::sleep(Duration::from_millis(sleep_ms));
    std::hint::black_box((&held, &open));
    if let Some((f, t)) = write_on_exit {
        let _ = std::fs::write(f, t);
    }
}

fn write_report(report: Option<&PathBuf>, lines: &[String]) {
    let Some(file) = report else { return };
    let tmp = file.with_extension("tmp");
    if std::fs::write(&tmp, lines.join("\n") + "\n").is_ok() {
        let _ = std::fs::rename(&tmp, file);
    }
}

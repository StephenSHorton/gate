//! Test helper for tests/view.rs: a stand-in for gate-view (`GATE_VIEW_EXE`). It opens no
//! window and touches nothing but `GATE_FAKE_VIEW_MARK`.
//!
//! - Appends one line `{"args": [...]}` to the file `GATE_FAKE_VIEW_MARK` (if set).
//! - Prints `{"fake": true, "args": [...], "exitCode": N}` on stdout and `fake stderr` on stderr.
//! - Then sleeps `GATE_FAKE_VIEW_SLEEP_MS`, prints, exits with `GATE_FAKE_VIEW_EXIT` (default 0).

use std::io::Write;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code: i32 = std::env::var("GATE_FAKE_VIEW_EXIT").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
    let line = serde_json::json!({"args": args});
    if let Some(mark) = std::env::var_os("GATE_FAKE_VIEW_MARK") {
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(mark).expect("mark file");
        writeln!(f, "{line}").expect("mark write");
    }
    if let Some(ms) = std::env::var("GATE_FAKE_VIEW_SLEEP_MS").ok().and_then(|v| v.parse::<u64>().ok()) {
        std::thread::sleep(std::time::Duration::from_millis(ms));
    }
    println!("{}", serde_json::json!({"fake": true, "args": args, "exitCode": code}));
    eprintln!("fake stderr");
    std::process::exit(code);
}

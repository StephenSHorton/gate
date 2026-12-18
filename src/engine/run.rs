//! Spawning r-engine: `--version` (cached), and one `run --batch -` per `gate test --tier
//! engine`, with the jobs on stdin, progress from stderr and the results line from stdout.
//! No console window, below-normal priority, gate's own state folder, never `--service` (no
//! daemon, no listener, nothing left running); r-engine's parent watch ends it if gate dies.

use serde_json::{json, Value};
use std::io::{BufRead, Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

fn command(exe: &Path) -> Command {
    let mut c = Command::new(exe);
    for k in super::SCRUBBED_ENV {
        c.env_remove(k);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS
        c.creation_flags(0x0800_0000 | 0x0000_4000);
    }
    c
}

/// `r-engine --version`'s output, cached in `<gate home>/engine/version.json` by path, size and
/// modified time (a process start is the expensive part on a busy PC).
pub fn version_text(exe: &Path, gate_home: &Path) -> Result<String, String> {
    let meta = std::fs::metadata(exe).map_err(|e| format!("{}: {e}", exe.display()))?;
    let mtime = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis() as u64).unwrap_or(0);
    let key = json!({"path": exe.to_string_lossy(), "size": meta.len(), "mtime": mtime});
    let cache = gate_home.join("engine").join("version.json");
    if let Some(v) = std::fs::read(&cache).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()) {
        if v["key"] == key {
            if let Some(t) = v["text"].as_str() {
                return Ok(t.to_string());
            }
        }
    }
    let out = command(exe).arg("--version").stdin(Stdio::null()).output().map_err(|e| format!("run {} --version: {e}", exe.display()))?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !out.status.success() {
        return Err(format!("{} --version failed ({}): {}", exe.display(), out.status, String::from_utf8_lossy(&out.stderr).trim()));
    }
    if super::parse_version(&text).is_some() {
        let _ = std::fs::create_dir_all(cache.parent().unwrap());
        let _ = std::fs::write(&cache, json!({"key": key, "text": text}).to_string());
    }
    Ok(text)
}

/// What a batch gave back.
pub struct Batch {
    /// `{"results": [...]}`.
    pub results: Value,
}

/// Why a batch failed as a whole, with the last stderr lines.
pub struct Failed {
    pub error: String,
    pub stderr_tail: Vec<String>,
}

/// Runs `r-engine run --batch -` with `batch` on stdin. `progress(done)` is called as each job
/// ends (r-engine's `r-engine: run ...` stderr lines). Past `backstop` gate kills the process,
/// which loses every result.
pub fn batch(exe: &Path, batch: &Value, state_dir: &Path, backstop: Duration, mut progress: impl FnMut(usize)) -> Result<Batch, Failed> {
    let fail = |error: String, tail: &[String]| Failed { error, stderr_tail: tail.to_vec() };
    let _ = std::fs::create_dir_all(state_dir);
    let mut child = command(exe)
        .args(["run", "--batch", "-"])
        .env("R_INTERFACE_STATE_DIR", state_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| fail(format!("couldn't start {}: {e}", exe.display()), &[]))?;
    let input = batch.to_string();
    let mut stdin = child.stdin.take().unwrap();
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(input.as_bytes());
        // dropped: stdin closes
    });
    let mut stdout = child.stdout.take().unwrap();
    let reader = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = stdout.read_to_string(&mut s);
        s
    });
    let stderr = child.stderr.take().unwrap();
    let (tx, rx) = mpsc::channel::<String>();
    let err_reader = std::thread::spawn(move || {
        for line in std::io::BufReader::new(stderr).lines() {
            let Ok(line) = line else { break };
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    let started = Instant::now();
    let mut tail: Vec<String> = vec![];
    let mut done = 0usize;
    let status = loop {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(line) => {
                if line.starts_with("r-engine: run ") {
                    done += 1;
                    progress(done);
                }
                tail.push(line);
                if tail.len() > 20 {
                    tail.remove(0);
                }
                continue;
            }
            Err(mpsc::RecvTimeoutError::Timeout) | Err(mpsc::RecvTimeoutError::Disconnected) => {}
        }
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) => {}
            Err(e) => return Err(fail(format!("couldn't wait for r-engine: {e}"), &tail)),
        }
        if started.elapsed() > backstop {
            let _ = child.kill();
            let _ = child.wait();
            return Err(fail(
                format!(
                    "r-engine ran past gate's backstop ({} s: every file's --file-timeout, a round of workers at a time, plus 120 s) and gate stopped it; its results are lost. r-engine itself may hang: run fewer files, or report it with the stderr tail",
                    backstop.as_secs()
                ),
                &tail,
            ));
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let _ = writer.join();
    let _ = err_reader.join();
    for line in rx.try_iter() {
        if line.starts_with("r-engine: run ") {
            done += 1;
            progress(done);
        }
        tail.push(line);
    }
    if tail.len() > 20 {
        tail.drain(..tail.len() - 20);
    }
    let out = reader.join().unwrap_or_default();
    let results = out.lines().rev().find_map(|l| serde_json::from_str::<Value>(l.trim()).ok().filter(|v| v["results"].is_array()));
    match results {
        Some(results) => Ok(Batch { results }),
        None => Err(fail(format!("r-engine ended ({status}) without its results line"), &tail)),
    }
}

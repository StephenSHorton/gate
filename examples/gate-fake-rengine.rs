//! A stand-in for r-engine in tests (`GATE_RENGINE` points at it): never the real one.
//!
//! - `--version` prints `r-engine $GATE_FAKE_RENGINE_VERSION` (default 0.32.0), or never ends
//!   with `GATE_FAKE_RENGINE_VERSION_HANG=1`.
//! - `run` writes `{"pid", "env": {R_* variables}}` to `$GATE_FAKE_RENGINE_SEEN` (when set)
//!   before anything else.
//! - `run --batch -` reads the batch from stdin, writes it to `$GATE_FAKE_RENGINE_LOG` (when
//!   set), runs the jobs on `workers` threads (each sleeps `$GATE_FAKE_RENGINE_SLEEP_MS`), writes
//!   the most that ran at once to `<log>.max`, one `r-engine: run ...` stderr line per job, then
//!   the `{"results": [...]}` line, as the real batch does.
//! - What a job answers comes from `$GATE_FAKE_RENGINE_PLAN`, a JSON map from the Jest file a
//!   job's `Pattern` names (`TS/a.spec`) to `{"kind": ..., "tests": [[name, status, message]]}`.
//!   Kinds: `pass` (default), `fail`, `blocked`, `hiddenUnemulated`, `code` (with `"code": n`),
//!   `noResult`, `suites2`, `jestError`, `loadError` (the suite failed to load, no tests), `hang`
//!   (sleeps until killed). `"frames": n` sets `summary.frames` (default 5, as most real jobs;
//!   a float stays a float, `"missing"` leaves it null). The
//!   result line carries the job's own nonce from `--context`, as gate's runner prints it.

use serde_json::{json, Value};
use std::io::Read;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--version") {
        if std::env::var("GATE_FAKE_RENGINE_VERSION_HANG").is_ok_and(|v| v == "1") {
            loop {
                std::thread::sleep(Duration::from_secs(1));
            }
        }
        println!("r-engine {}", std::env::var("GATE_FAKE_RENGINE_VERSION").unwrap_or("0.32.0".into()));
        return;
    }
    if args.iter().map(String::as_str).collect::<Vec<_>>() != ["run", "--batch", "-"] {
        eprintln!("fake r-engine: unexpected arguments {args:?}");
        std::process::exit(2);
    }
    if let Ok(seen) = std::env::var("GATE_FAKE_RENGINE_SEEN") {
        let env: serde_json::Map<String, Value> = std::env::vars().filter(|(k, _)| k.to_ascii_uppercase().starts_with("R_")).map(|(k, v)| (k, json!(v))).collect();
        std::fs::write(seen, json!({"pid": std::process::id(), "env": env}).to_string()).unwrap();
    }
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input).unwrap();
    let log = std::env::var("GATE_FAKE_RENGINE_LOG").ok();
    if let Some(l) = &log {
        std::fs::write(l, &input).unwrap();
    }
    let batch: Value = serde_json::from_str(&input).unwrap();
    let plan: Value = std::env::var("GATE_FAKE_RENGINE_PLAN").ok().and_then(|p| std::fs::read_to_string(p).ok()).and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(json!({}));
    let sleep = Duration::from_millis(std::env::var("GATE_FAKE_RENGINE_SLEEP_MS").ok().and_then(|s| s.parse().ok()).unwrap_or(0));
    let jobs: Vec<Value> = batch["jobs"].as_array().cloned().unwrap_or_default();
    let workers = batch["workers"].as_u64().unwrap_or(1).max(1) as usize;
    let next = Arc::new(AtomicUsize::new(0));
    let running = Arc::new(AtomicUsize::new(0));
    let most = Arc::new(AtomicUsize::new(0));
    let results = Arc::new(Mutex::new(vec![Value::Null; jobs.len()]));
    let jobs = Arc::new(jobs);
    let mut handles = vec![];
    for _ in 0..workers {
        let (jobs, next, running, most, results, plan) = (jobs.clone(), next.clone(), running.clone(), most.clone(), results.clone(), plan.clone());
        handles.push(std::thread::spawn(move || loop {
            let i = next.fetch_add(1, Ordering::SeqCst);
            if i >= jobs.len() {
                break;
            }
            let now = running.fetch_add(1, Ordering::SeqCst) + 1;
            most.fetch_max(now, Ordering::SeqCst);
            std::thread::sleep(sleep);
            let r = answer(&jobs[i], &plan);
            running.fetch_sub(1, Ordering::SeqCst);
            eprintln!("r-engine: run {}; fake", r["summary"]["status"].as_str().unwrap_or("error"));
            results.lock().unwrap()[i] = r;
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    if let Some(l) = &log {
        std::fs::write(format!("{l}.max"), most.load(Ordering::SeqCst).to_string()).unwrap();
    }
    println!("{}", json!({"results": *results.lock().unwrap()}));
}

fn answer(job: &Value, plan: &Value) -> Value {
    let args: Vec<&str> = job["args"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    let ctx: Value = args.iter().position(|a| *a == "--context").and_then(|i| serde_json::from_str(args[i + 1]).ok()).unwrap_or(json!({}));
    let pattern = ctx["Pattern"].as_str().unwrap_or("");
    let file = pattern.trim_start_matches("(^|/)").trim_end_matches('$').replace('\\', "");
    let nonce = ctx["Nonce"].as_str().unwrap_or("");
    let p = plan.get(&file).cloned().unwrap_or(json!({"kind": "pass"}));
    let kind = p["kind"].as_str().unwrap_or("pass");
    let id = job["id"].clone();
    let tests: Vec<(String, String, String)> = match p["tests"].as_array() {
        Some(a) => a.iter().map(|t| (t[0].as_str().unwrap().into(), t[1].as_str().unwrap().into(), t[2].as_str().unwrap_or("").into())).collect(),
        None => match kind {
            "fail" => vec![("it fails".into(), "failed".into(), "Expected: 1\nReceived: 2".into()), ("it passes".into(), "passed".into(), String::new())],
            "blocked" => vec![("it unions".into(), "failed".into(), "Error: [string \"x\"]:8: BasePart.UnionAsync is not emulated".into())],
            _ => vec![("it works".into(), "passed".into(), String::new())],
        },
    };
    let frames = match &p["frames"] {
        Value::Null => json!(5),
        Value::String(m) if m == "missing" => Value::Null,
        f => f.clone(),
    };
    let summary = |output: Vec<Value>, status: &str| json!({"status": status, "output": output, "errors": 0, "frames": frames, "fps": 60.0});
    let result = |suites: u64| {
        let failed = tests.iter().filter(|t| t.1 == "failed").count();
        json!({
            "numPassed": tests.iter().filter(|t| t.1 == "passed").count(), "numFailed": failed, "numPending": 0, "numTodo": 0,
            "numTotal": tests.len(), "numSuites": suites, "numFailedSuites": usize::from(failed > 0),
            "tests": tests.iter().map(|(n, s, m)| json!({"file": file, "name": n, "status": s, "failureMessages": if m.is_empty() { vec![] } else { vec![m.clone()] }, "durationMs": 3})).collect::<Vec<_>>(),
            "suites": [{"file": file}],
        })
    };
    let line = |r: &Value| json!({"kind": "print", "message": format!("@@GATE-RESULT-{nonce}@@{r}")});
    let done = json!({"kind": "print", "message": "@done"});
    match kind {
        "hang" => loop {
            std::thread::sleep(Duration::from_secs(1));
        },
        "code" => {
            let code = p["code"].as_i64().unwrap_or(1);
            json!({"id": id, "code": code, "wallSeconds": 0.1, "summary": {"status": "error", "failure": "the fake was told to fail", "output": []}})
        }
        "noResult" => json!({"id": id, "code": 0, "wallSeconds": 0.1, "summary": summary(vec![json!({"kind": "print", "message": "waiting"})], "yielded")}),
        "jestError" => json!({"id": id, "code": 0, "wallSeconds": 0.1, "summary": summary(vec![line(&json!({"error": "no Jest at that path"})), done], "ok")}),
        "loadError" => {
            let r = json!({"numPassed": 0, "numFailed": 0, "numPending": 0, "numTodo": 0, "numTotal": 0, "numSuites": 1, "numFailedSuites": 1, "tests": [],
                "suites": [{"file": file, "error": "ReplicatedStorage.x:3: attempt to index nil with 'Foo'"}]});
            json!({"id": id, "code": 0, "wallSeconds": 0.1, "summary": summary(vec![line(&r), done], "ok")})
        }
        "suites2" => json!({"id": id, "code": 0, "wallSeconds": 0.1, "summary": summary(vec![line(&result(2)), done], "ok")}),
        "blocked" => {
            let mut s = summary(vec![json!({"kind": "missing", "message": "BasePart.UnionAsync is not emulated"}), line(&result(1)), done], "ok");
            s["unemulated"] = json!([{"member": "BasePart.UnionAsync", "count": 1, "first": "x:8"}]);
            json!({"id": id, "code": 0, "wallSeconds": 0.1, "summary": s})
        }
        "hiddenUnemulated" => {
            let mut s = summary(vec![line(&result(1)), done], "ok");
            s["unemulated"] = json!([{"member": "UserInputService.GetImageForKeyCode", "count": 2, "first": "y:3"}]);
            json!({"id": id, "code": 0, "wallSeconds": 0.1, "summary": s})
        }
        _ => json!({"id": id, "code": 0, "wallSeconds": 0.1, "summary": summary(vec![line(&result(1)), done], "ok")}),
    }
}

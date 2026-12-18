//! `gate test --tier engine`: a project's Jest specs in r-engine, a separately installed local
//! Roblox engine emulator (GPL; gate never ships, links or vendors it, and only runs it as its
//! own program). One r-engine process per run, one batch job per spec file (a fresh DataModel
//! each), on parallel workers; no Studio and no `gate serve`. Design: docs/design/engine-tier.md.
//!
//! This module is pure (unit-tested): worker sizing, the job arguments and batch, reading each
//! job's result into a file outcome (trusted or routed to Studio), merging a Studio follow-up,
//! the lookup and version check, the `gate.test` config, and the install pins and unzip.
//! [`run`] spawns the process.

pub mod run;

use crate::testrun::Spec;
use serde_json::{json, Map, Value};
use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};

/// gate's own runner (MIT), given to each job as its harness text: no file is written.
pub const RUNNER: &str = include_str!("runner.luau");
/// The runner's result line starts with this, then the run's nonce, then `@@`, then the JSON.
pub const MARKER: &str = "@@GATE-RESULT-";
/// The r-engine version gate pins (`gate engine install`) and measured parity on.
pub const PINNED: &str = "0.32.0";
/// The oldest r-engine gate runs: the first with every flag gate passes.
pub const MIN_VERSION: (u32, u32, u32) = (0, 32, 0);
/// A path to the r-engine executable, before the install folder and PATH.
pub const ENV: &str = "GATE_RENGINE";
/// Test hook: the base URL `gate engine install` downloads from (a 127.0.0.1 server in tests).
pub const URL_ENV: &str = "GATE_RENGINE_URL";
/// The worker count when neither the flag nor the project sets one.
pub const WORKERS_ENV: &str = "GATE_ENGINE_WORKERS";
/// Real seconds one spec file may take (`--file-timeout`).
pub const DEFAULT_FILE_TIMEOUT_SECS: u64 = 120;
/// Virtual seconds a job may run (r-engine skips idle frames, so this costs little real time).
pub const VIRTUAL_SECONDS: u64 = 600;
/// What one worker takes, measured in the spike (285 MB peak).
pub const PER_WORKER_MB: u64 = 300;
/// The spike measured scaling only up to 4 workers.
pub const WORKER_CAP: u32 = 4;
pub const MAX_WORKERS: u32 = 16;
/// Why `tested` stays empty after an engine run.
pub const TESTED_NOTE: &str = "engine results are not recorded; run gate test (Studio) before landing";
/// The last line of every text-mode engine run.
pub const INNER_LOOP_LINE: &str = "gate: r-engine results are for the inner loop; run gate test (Studio) before landing";
/// Whether an inherited environment variable is taken out of r-engine's: every `R_ENGINE_*` and
/// `R_INTERFACE_*` (r-engine's own settings: none may change how gate's jobs run or end). gate
/// sets `R_INTERFACE_STATE_DIR` itself.
pub fn scrubbed(name: &str) -> bool {
    let n = name.to_ascii_uppercase();
    n.starts_with("R_ENGINE_") || n.starts_with("R_INTERFACE_")
}
/// r-engine worker slots on this PC, shared by every `gate test --tier engine` (lock files under
/// `~/.gate/engine/slots`). `GATE_ENGINE_SLOTS` changes it.
pub const MACHINE_SLOTS: u32 = 8;
pub const SLOTS_ENV: &str = "GATE_ENGINE_SLOTS";
/// How long a run waits for a free slot.
pub const SLOT_WAIT_SECS: u64 = 600;

/// The release the pins name.
pub const RELEASE_URL: &str = "https://github.com/Anime-Vanguards/r-engine/releases/download/v0.32.0";
/// `(target, file, sha256)` of r-engine 0.32.0's release zips, from its `SHA256SUMS` (checked
/// against the spike's download). Updating the pin is a code change with a parity re-check.
pub const ENGINE_PINS: [(&str, &str, &str); 3] = [
    ("windows-x86_64", "r-engine-0.32.0-windows-x86_64.zip", "965c9f2301c11a68306b6d02e71959919d401424d617076b6310e11fb901481f"),
    ("macos-aarch64", "r-engine-0.32.0-macos-aarch64.zip", "893d90f0253f489e66347f369bf4b2317bae7d4c3f18a08978913a4c60e1bca7"),
    ("linux-x86_64", "r-engine-0.32.0-linux-x86_64.zip", "2f93618ae6c8eaf705787c39332070ee2117935909b2337359d0395de352dd5d"),
];

/// The executable's file name here.
pub fn exe_name() -> String {
    format!("r-engine{}", std::env::consts::EXE_SUFFIX)
}

/// Where `gate engine install` puts the pinned version.
pub fn install_dir(gate_home: &Path) -> PathBuf {
    gate_home.join("engine").join(format!("r-engine-{PINNED}"))
}

/// What a missing r-engine says.
pub fn not_installed() -> String {
    let platform = pin_for(std::env::consts::OS, std::env::consts::ARCH).map(|p| p.0).unwrap_or("<platform>");
    format!(
        "r-engine isn't installed. gate test --tier engine runs specs in r-engine, a separate GPL program gate doesn't ship. Install the pinned version: gate engine install (or download r-engine-{PINNED}-{platform}.zip from https://github.com/Anime-Vanguards/r-engine/releases/tag/v{PINNED}, check its SHA-256, unzip it, and set {ENV} to the r-engine executable). Plain gate test runs in Studio"
    )
}

// ---------------------------------------------------------------------------------------------
// Finding r-engine

/// Finds r-engine: `GATE_RENGINE` (`env`), then the install folder under the gate home
/// (`install`), then `r-engine` on PATH (`path`). Err says how to install it.
pub fn find(env: Option<OsString>, gate_home: &Path, path_var: Option<OsString>) -> Result<(PathBuf, &'static str), String> {
    if let Some(e) = env.filter(|e| !e.is_empty()) {
        let p = PathBuf::from(e);
        if p.is_file() {
            return Ok((p, "env"));
        }
        return Err(format!("{ENV} is {} but no file is there: point it at the r-engine executable, or unset it. {}", p.display(), not_installed()));
    }
    let installed = install_dir(gate_home).join(exe_name());
    if installed.is_file() {
        return Ok((installed, "install"));
    }
    if let Some(path) = path_var {
        for dir in std::env::split_paths(&path) {
            let p = dir.join(exe_name());
            if p.is_file() {
                return Ok((p, "path"));
            }
        }
    }
    Err(not_installed())
}

/// `r-engine X.Y.Z` (the first line of `--version`) as numbers.
pub fn parse_version(out: &str) -> Option<(u32, u32, u32)> {
    let line = out.lines().next()?.trim();
    let v = line.strip_prefix("r-engine ")?.trim().trim_start_matches('v');
    let v = v.split(['-', '+', ' ']).next()?;
    let mut it = v.split('.').map(|n| n.parse::<u32>().ok());
    let t = (it.next()??, it.next()??, it.next()??);
    it.next().is_none().then_some(t)
}

/// The version check: Err for an unreadable or too old version, Ok(warning) for a newer one.
pub fn check_version(path: &Path, out: &str) -> Result<(String, Option<String>), String> {
    let Some(v) = parse_version(out) else {
        return Err(format!(
            "{} --version printed {:?}, not \"r-engine X.Y.Z\": is it r-engine? Install the pinned version with gate engine install",
            path.display(),
            out.lines().next().unwrap_or("").trim()
        ));
    };
    let text = format!("{}.{}.{}", v.0, v.1, v.2);
    if v < MIN_VERSION {
        return Err(format!(
            "{} is r-engine {text}, older than {}.{}.{}, the first with the flags gate passes. Install the pinned version: gate engine install",
            path.display(),
            MIN_VERSION.0,
            MIN_VERSION.1,
            MIN_VERSION.2
        ));
    }
    let warn = (text != PINNED).then(|| format!("r-engine {text} isn't the pinned {PINNED}: parity with Studio was measured on {PINNED}"));
    Ok((text, warn))
}

// ---------------------------------------------------------------------------------------------
// Config: `gate.test` in the project file

/// `"gate": {"test": {...}}` in the project file `gate test` loads.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TestConfig {
    /// Globs of spec files r-engine isn't trusted for (Jest path or instance path). A whole root
    /// stays on Studio with an instance-path glob (`ReplicatedStorage/common/**`).
    pub studio_only: Vec<String>,
    pub workers: Option<u32>,
    pub file_timeout_secs: Option<u64>,
    /// `gate.test.engine.trustRoots`, still read so older configs parse; it does nothing now that
    /// every root is trusted (whole-suite parity), and a run warns that it is set (a malformed
    /// value too: its JSON text is kept).
    pub trust_roots: Vec<String>,
    /// `gate.test.engine.maxFrames`: None = [`MAX_FRAMES`]; Some(None) = `false`, never route by
    /// frames; Some(Some(n)) = route files whose r-engine job ran more than n frames.
    pub max_frames: Option<Option<u64>>,
}

impl TestConfig {
    /// The frames threshold in force (None: off).
    pub fn frames_threshold(&self) -> Option<u64> {
        self.max_frames.unwrap_or(Some(MAX_FRAMES))
    }
}

/// Frames (at r-engine's 60 fps) past which a file's r-engine verdict isn't trusted: parity
/// (whole suite) found `summary.frames > 60` catches every physics and movement, virtual-time and
/// terrain spec it measured. Fitted on that sample; a missed one still fails over to Studio when
/// it fails in r-engine.
pub const MAX_FRAMES: u64 = 60;

/// A Studio suite error that comes from many spec files sharing one DataModel, not from the spec:
/// such a file is run again alone (lowercase, matched against the lowercased message). Blink
/// refuses a second instance of a remote scope (parity: 7 files, all 64 tests pass alone).
pub const SHARED_DATAMODEL_ERRORS: [&str; 1] = ["instance of blink is already running"];

/// The routing reasons that are an r-engine non-pass, not only distrust: with no Studio verdict
/// such a file counts as an unconfirmed failure (exit 2).
pub const FAILING: [&str; 3] = ["engineFail", "engineError", "noResult"];

/// At most this many files of one follow-up (one `gate test` run, across all its Studio groups)
/// are run again alone (each is one more Studio run).
pub const ALONE_CAP: usize = 10;

/// Reads `gate.test` from the project file's JSON. Absent: the defaults.
pub fn test_config(project: &Value, label: &str) -> Result<TestConfig, String> {
    let Some(t) = project.pointer("/gate/test").filter(|t| !t.is_null()) else { return Ok(TestConfig::default()) };
    let t = t.as_object().ok_or_else(|| format!("{label}: gate.test must be an object"))?;
    let mut cfg = TestConfig::default();
    if let Some(s) = t.get("studioOnly").filter(|s| !s.is_null()) {
        let a = s.as_array().ok_or_else(|| format!("{label}: gate.test.studioOnly must be a list of globs"))?;
        for g in a {
            let g = g.as_str().ok_or_else(|| format!("{label}: gate.test.studioOnly holds {g}, not a glob (a string)"))?;
            cfg.studio_only.push(g.to_string());
        }
    }
    if let Some(e) = t.get("engine").filter(|e| !e.is_null()) {
        let e = e.as_object().ok_or_else(|| format!("{label}: gate.test.engine must be an object"))?;
        if let Some(w) = e.get("workers").filter(|w| !w.is_null()) {
            let n = w.as_u64().filter(|n| (1..=MAX_WORKERS as u64).contains(n)).ok_or_else(|| format!("{label}: gate.test.engine.workers must be 1 to {MAX_WORKERS}"))?;
            cfg.workers = Some(n as u32);
        }
        if let Some(f) = e.get("fileTimeoutSecs").filter(|f| !f.is_null()) {
            let n = f.as_u64().filter(|n| *n >= 1).ok_or_else(|| format!("{label}: gate.test.engine.fileTimeoutSecs must be a whole number of seconds, at least 1"))?;
            cfg.file_timeout_secs = Some(n);
        }
        // a no-op now: any value, well formed or not, only warns
        if let Some(r) = e.get("trustRoots").filter(|r| !r.is_null()) {
            match r.as_array() {
                Some(a) => cfg.trust_roots.extend(a.iter().map(|g| g.as_str().map_or_else(|| g.to_string(), String::from))),
                None => cfg.trust_roots.push(r.to_string()),
            }
        }
        if let Some(m) = e.get("maxFrames").filter(|m| !m.is_null()) {
            cfg.max_frames = Some(match m {
                Value::Bool(false) => None,
                _ => Some(m.as_u64().filter(|n| *n >= 1).ok_or_else(|| format!("{label}: gate.test.engine.maxFrames must be a whole number of frames, at least 1, or false (never route by frames)"))?),
            });
        }
    }
    Ok(cfg)
}

/// The text after a `-- gate-test: studio-only` line in the first 40 lines of a compiled spec
/// (roblox-ts keeps a leading `// gate-test: studio-only ...` as `-- ...`). None: no tag.
pub fn studio_only_tag(source: &str) -> Option<String> {
    for line in source.lines().take(40) {
        let Some(rest) = line.trim_start().strip_prefix("--") else { continue };
        let Some(rest) = rest.trim_start().strip_prefix("gate-test:") else { continue };
        let Some(rest) = rest.trim_start().strip_prefix("studio-only") else { continue };
        if rest.chars().next().is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '-') {
            continue;
        }
        return Some(rest.trim().trim_start_matches('(').trim_end_matches(')').trim().to_string());
    }
    None
}

/// Why a file never reaches r-engine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreRoute {
    /// `studioOnly` or `tagged`.
    pub reason: &'static str,
    /// The glob, or the tag's text.
    pub detail: String,
}

fn glob(g: &str, what: &str) -> Result<globset::GlobMatcher, String> {
    Ok(globset::GlobBuilder::new(g)
        .literal_separator(true)
        .case_insensitive(false)
        .build()
        .map_err(|e| format!("{what} glob {g:?} can't be read: {e}"))?
        .compile_matcher())
}

/// The files routed before running: a `studioOnly` glob matches their Jest path or instance
/// path, or their compiled source carries the tag. Every root is trusted otherwise (whole-suite
/// parity). Also the `studioOnly` globs no spec matched (warnings). Err for a glob that can't be
/// read.
pub fn pre_route(specs: &[Spec], globs: &[String]) -> Result<(Vec<Option<PreRoute>>, Vec<String>), String> {
    let mut compiled = vec![];
    for g in globs {
        compiled.push((g, glob(g, "gate.test.studioOnly")?));
    }
    let mut used = vec![false; compiled.len()];
    let mut out = vec![];
    for s in specs {
        let mut route = None;
        for (i, (g, m)) in compiled.iter().enumerate() {
            if m.is_match(&s.file) || m.is_match(&s.instance) {
                used[i] = true;
                route.get_or_insert(PreRoute { reason: "studioOnly", detail: (*g).clone() });
            }
        }
        if route.is_none() {
            if let Some(t) = &s.tag {
                route = Some(PreRoute { reason: "tagged", detail: if t.is_empty() { "gate-test: studio-only".into() } else { t.clone() } });
            }
        }
        out.push(route);
    }
    // only judged against every spec: a run of some paths would call every glob unmatched
    let unmatched = compiled.iter().zip(&used).filter(|(_, u)| !**u).map(|((g, _), _)| (*g).clone()).collect();
    Ok((out, unmatched))
}

/// The warning for a config that still sets `trustRoots`.
pub const TRUST_ROOTS_IGNORED: &str = "trustRootsIgnored: gate.test.engine.trustRoots does nothing now: every root is trusted (whole-suite parity). Drop it; to keep a root on Studio, list it in gate.test.studioOnly as an instance path glob (ReplicatedStorage/common/**)";

// ---------------------------------------------------------------------------------------------
// Workers

/// How many r-engine workers to run, and why that many (`requested`, `cpu`, `ram`, `cap`,
/// `files`). `cores` and `cpu_busy` (0..1) or `free_ram_mb` None: that limit is skipped. A
/// requested count replaces the CPU limit and the cap, never the RAM one: serve's watchdog
/// stops Studios below `floor_mb`.
pub fn workers(requested: Option<u32>, cores: Option<u32>, cpu_busy: Option<f64>, free_ram_mb: Option<u64>, floor_mb: u64, files: usize) -> (u32, &'static str) {
    let files = files.clamp(1, u32::MAX as usize) as u32;
    let ram = free_ram_mb.map(|f| (f.saturating_sub(floor_mb) / PER_WORKER_MB).min(u32::MAX as u64) as u32);
    if let Some(r) = requested {
        let mut best = (r.clamp(1, MAX_WORKERS), "requested");
        if let Some(n) = ram.filter(|n| *n < best.0) {
            best = (n, "ram");
        }
        if files < best.0 {
            best = (files, "files");
        }
        return (best.0.max(1), best.1);
    }
    let mut best = (WORKER_CAP, "cap");
    let mut take = |n: u32, why: &'static str| {
        if n < best.0 {
            best = (n, why);
        }
    };
    if let (Some(c), Some(b)) = (cores, cpu_busy) {
        let idle = c as f64 * (1.0 - b.clamp(0.0, 1.0)) - 1.0;
        take(idle.max(0.0).floor() as u32, "cpu");
    }
    if let Some(n) = ram {
        take(n, "ram");
    }
    take(files, "files");
    (best.0.max(1), best.1)
}

// ---------------------------------------------------------------------------------------------
// The batch

/// What one job's runner gets in `--context`.
pub struct JobContext<'a> {
    pub root: &'a str,
    pub pattern: &'a str,
    pub name_pattern: Option<&'a str>,
    pub jest_path: &'a str,
    pub nonce: &'a str,
}

/// The arguments of one job: fixed flags (identity 5 so Jest can read `Source`, `loadstring`,
/// unemulated members raise, physics off, virtual and real time caps, no script timeout) and the
/// runner's context.
pub fn job_args(project: &Path, c: &JobContext, file_timeout_secs: u64) -> Vec<String> {
    let mut ctx = json!({
        "Root": c.root,
        "Pattern": c.pattern,
        "JestPath": c.jest_path,
        "Anchor": crate::testrun::RUNTIME_ANCHOR,
        "Patch": crate::testrun::RUNTIME_PATCH,
        "PatchedMark": crate::testrun::PATCHED_MARK,
        "JestConfig": crate::testrun::JEST_CONFIG_SOURCE,
        "Nonce": c.nonce,
    });
    if let Some(n) = c.name_pattern {
        ctx["NamePattern"] = json!(n);
    }
    [
        "--harness",
        "GateTest.luau",
        "--rojo",
        &project.to_string_lossy(),
        "--mode",
        "play",
        "--run-context",
        "server",
        "--identity",
        "5",
        "--load-string",
        "--unemulated",
        "error",
        "--physics",
        "off",
        "--seconds",
        &VIRTUAL_SECONDS.to_string(),
        "--max-wall-seconds",
        &file_timeout_secs.to_string(),
        "--script-timeout",
        "0",
        "--context",
        &ctx.to_string(),
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

/// The stdin of `r-engine run --batch -`: every job carries the runner as its harness text.
pub fn batch_json(workers: u32, jobs: Vec<(String, Vec<String>)>) -> Value {
    json!({
        "workers": workers,
        "jobs": jobs.into_iter().map(|(id, args)| json!({"id": id, "harness": RUNNER, "args": args})).collect::<Vec<_>>(),
    })
}

/// A fresh nonce for the result lines.
pub fn nonce() -> String {
    let mut b = [0u8; 12];
    getrandom::getrandom(&mut b).expect("the OS random number generator failed");
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// The backstop: gate kills r-engine only past this, since a kill loses every result.
pub fn backstop_secs(jobs: usize, workers: u32, file_timeout_secs: u64) -> u64 {
    let rounds = jobs.div_ceil(workers.max(1) as usize) as u64;
    rounds.max(1) * file_timeout_secs + 120
}

// ---------------------------------------------------------------------------------------------
// Reading a job's result

/// One file's engine outcome.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Outcome {
    /// Why its results aren't trusted (`engineFail`, `blocked`, `unemulated`, `virtualTime`,
    /// `engineError`, `noResult`, `suiteMismatch`, `noTests`); empty: trusted. An r-engine
    /// non-pass is never final: Studio decides.
    pub reasons: Vec<&'static str>,
    /// What the reasons found, for people.
    pub detail: Vec<String>,
    /// `files[].engine`.
    pub engine: Value,
    /// The runner's result (the plugin's shape) when it has one without `error`.
    pub result: Option<Value>,
    /// The runner's own `{error}` (Jest couldn't start).
    pub jest_error: Option<String>,
}

impl Outcome {
    pub fn trusted(&self) -> bool {
        self.reasons.is_empty() && self.result.is_some()
    }
}

/// The members a message says aren't emulated (`BasePart.UnionAsync is not emulated`).
fn blocked_members(msg: &str) -> Vec<String> {
    let mut out = vec![];
    let mut rest = msg;
    while let Some(at) = rest.find(" is not emulated") {
        let before = &rest[..at];
        let start = before.rfind(|c: char| !(c.is_alphanumeric() || c == '_' || c == '.')).map(|i| i + 1).unwrap_or(0);
        let m = &before[start..];
        if m.contains('.') && !out.iter().any(|x| x == m) {
            out.push(m.to_string());
        }
        rest = &rest[at + 1..];
    }
    out
}

/// Reads one batch job (`{id, code, wallSeconds, summary | error}`) into the file's outcome.
/// `name_given`: `-t` was given, so a file with no test selected is expected. `max_frames`: a job
/// whose `summary.frames` is past it is routed `virtualTime` (None: never).
pub fn read_job(job: &Value, nonce: &str, name_given: bool, max_frames: Option<u64>) -> Outcome {
    let code = job["code"].as_i64();
    let summary = &job["summary"];
    let mut o = Outcome::default();
    let mut engine = json!({
        "code": code, "status": summary["status"], "wallMs": job["wallSeconds"].as_f64().map(|s| (s * 1000.0).round() as u64),
    });
    if let Some(u) = summary["unemulated"].as_array().filter(|u| !u.is_empty()) {
        engine["unemulated"] = json!(u);
    }
    // a whole number, or a float one (61.0) from an r-engine that writes it so
    let frames = summary["frames"].as_u64().or_else(|| summary["frames"].as_f64().filter(|f| f.is_finite() && *f >= 0.0).map(|f| f.ceil() as u64));
    if let Some(f) = frames {
        engine["frames"] = json!(f);
    }
    // 1. the job itself failed
    if code != Some(0) || summary.is_null() {
        o.reasons.push("engineError");
        let why = job["error"].as_str().or(summary["failure"].as_str()).map(String::from);
        let what = match code {
            Some(124) => "it ran past --file-timeout (r-engine's wall-clock cap)".to_string(),
            Some(126) => "r-engine's script timeouts stopped it".to_string(),
            Some(125) => "r-engine stopped: its parent went away".to_string(),
            Some(101) => "r-engine panicked".to_string(),
            Some(c) => format!("r-engine job code {c}"),
            None => "r-engine gave no code".to_string(),
        };
        o.detail.push(match &why {
            Some(w) => format!("{what}: {w}"),
            None => what,
        });
        if let Some(w) = why {
            engine["error"] = json!(w);
        }
        o.engine = engine;
        return o;
    }
    // 2. the runner's result line: the last print that starts with this run's marker
    let mark = format!("{MARKER}{nonce}@@");
    let lines: Vec<&Value> = summary["output"].as_array().map(|a| a.iter().collect()).unwrap_or_default();
    let found = lines.iter().rev().filter(|l| l["kind"] == "print").filter_map(|l| l["message"].as_str()).find_map(|m| m.strip_prefix(&mark));
    let Some(text) = found else {
        o.reasons.push("noResult");
        o.detail.push(format!("no result line (status {}): it yielded past {VIRTUAL_SECONDS} virtual seconds, or Jest never finished", summary["status"].as_str().unwrap_or("?")));
        let tail: Vec<&str> = lines.iter().filter_map(|l| l["message"].as_str()).collect();
        engine["outputTail"] = json!(tail[tail.len().saturating_sub(5)..]);
        o.engine = engine;
        return o;
    };
    let result: Value = match serde_json::from_str(text) {
        Ok(v) => v,
        Err(e) => {
            o.reasons.push("engineError");
            o.detail.push(format!("the result line isn't JSON: {e}"));
            o.engine = engine;
            return o;
        }
    };
    // 3. Jest couldn't start
    if let Some(e) = result["error"].as_str() {
        o.reasons.push("engineError");
        o.detail.push(format!("Jest couldn't run: {e}"));
        o.jest_error = Some(e.to_string());
        engine["error"] = json!(e);
        o.engine = engine;
        return o;
    }
    let n = |k: &str| result[k].as_u64().unwrap_or(0);
    // 5. blocked: a failure or the suite error names an unemulated member
    let mut members: Vec<String> = vec![];
    let mut blocked_tests = 0u64;
    let mut tests = vec![];
    for t in result["tests"].as_array().into_iter().flatten() {
        let msgs: Vec<&str> = t["failureMessages"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        let found: Vec<String> = msgs.iter().flat_map(|m| blocked_members(m)).collect();
        let blocked = !found.is_empty();
        if blocked {
            blocked_tests += 1;
        }
        for m in found {
            if !members.contains(&m) {
                members.push(m);
            }
        }
        tests.push(json!({"name": t["name"], "status": t["status"], "blocked": blocked, "failureMessages": msgs.iter().map(|m| crate::testrun::strip_ansi(m)).collect::<Vec<_>>()}));
    }
    let mut load_errors = 0u64;
    let mut blocked_suites = 0u64;
    for s in result["suites"].as_array().into_iter().flatten() {
        let found = s["error"].as_str().filter(|e| !e.is_empty()).map(blocked_members);
        if found.as_ref().is_some_and(Vec::is_empty) {
            load_errors += 1;
        }
        if found.as_ref().is_some_and(|f| !f.is_empty()) {
            blocked_suites += 1;
        }
        for m in found.unwrap_or_default() {
            if !members.contains(&m) {
                members.push(m);
            }
        }
    }
    engine["passed"] = json!(n("numPassed"));
    engine["failed"] = json!(n("numFailed").saturating_sub(blocked_tests));
    engine["blocked"] = json!(blocked_tests);
    engine["skipped"] = json!(n("numPending") + n("numTodo"));
    // r-engine saw a real failure (not a Blocked one): never final, Studio decides. A failed
    // test is one by its count or by its status; a failed suite nothing Blocked explains (a hook
    // Jest counts at suite level with no error text) is one too
    let failed_listed = tests.iter().filter(|t| t["status"] == "failed" && t["blocked"] == false).count() as u64;
    let plain_failed = n("numFailed").saturating_sub(blocked_tests).max(failed_listed);
    let bare_suite_fail = n("numFailedSuites") > 0 && plain_failed == 0 && load_errors == 0 && blocked_tests == 0 && blocked_suites == 0;
    if plain_failed > 0 || load_errors > 0 || bare_suite_fail {
        o.reasons.push("engineFail");
        let mut what = vec![];
        if plain_failed > 0 {
            what.push(format!("{plain_failed} failed"));
        }
        if load_errors > 0 {
            what.push("the file failed to load".to_string());
        }
        if bare_suite_fail {
            what.push("Jest failed the file with no failed test or error text (a hook?)".to_string());
        }
        o.detail.push(format!("r-engine: {} (unconfirmed: most r-engine failures pass in Studio; Studio's verdict decides)", what.join(", ")));
    }
    // 4. one suite per job
    if n("numSuites") != 1 {
        o.reasons.push("suiteMismatch");
        o.detail.push(format!("Jest ran {} spec files for this one (gate's project loader and r-engine's --rojo disagree on where it is?)", n("numSuites")));
    }
    // 6. no test at all, no -t and nothing failed to load: whatever registers its tests saw
    // something else in r-engine
    let suite_error = result["suites"].as_array().into_iter().flatten().any(|s| s["error"].is_string());
    if !name_given && n("numTotal") == 0 && n("numFailedSuites") == 0 && !suite_error {
        o.reasons.push("noTests");
        o.detail.push("the file registered no test in r-engine (Studio may see tests r-engine doesn't)".to_string());
    }
    if !members.is_empty() {
        o.reasons.push("blocked");
        o.detail.push(format!("{} is not emulated", members.join(", ")));
    }
    if let Some(u) = summary["unemulated"].as_array().filter(|u| !u.is_empty()) {
        o.reasons.push("unemulated");
        let names: Vec<&str> = u.iter().filter_map(|x| x["member"].as_str()).filter(|m| !members.iter().any(|b| b == m)).collect();
        if !names.is_empty() {
            o.detail.push(format!("used unemulated {}", names.join(", ")));
        }
    }
    // 7. it ran past the frames threshold: waits, physics and movement aren't trusted. No frame
    // count with the rule on: the rule can't be applied, so the file isn't trusted either
    match (frames, max_frames) {
        (Some(f), Some(max)) if f > max => {
            o.reasons.push("virtualTime");
            o.detail.push(format!("ran {f} frames of virtual time, over gate.test.engine.maxFrames {max}: waits, physics and movement aren't trusted in r-engine"));
        }
        (None, Some(_)) => {
            o.reasons.push("virtualTime");
            o.detail.push("no frames in r-engine's summary, so gate.test.engine.maxFrames can't be applied (a newer r-engine?)".to_string());
            engine["framesMissing"] = json!(true);
        }
        _ => {}
    }
    if !o.reasons.is_empty() {
        engine["tests"] = json!(tests);
    }
    o.engine = engine;
    o.result = Some(result);
    o
}

// ---------------------------------------------------------------------------------------------
// The report

/// What a Studio follow-up did: its `gate test --json` values, or why it didn't run.
pub enum Studio {
    /// No follow-up was asked for.
    NotAsked,
    /// `--tier auto` with serve down: `{ran: false, reason}`.
    Skipped(String),
    /// It ran, one Studio run per group of roots ([`studio_groups`]). A run's value has `error`
    /// when it failed, or is `{ran: false, reason}` when `--tier auto` couldn't start it.
    Ran(Vec<StudioRun>),
}

/// One Studio run of a follow-up: the roots it had and its value.
pub struct StudioRun {
    pub roots: Vec<String>,
    pub value: Value,
}

impl StudioRun {
    /// A run with results (not failed, not skipped).
    fn counted(&self) -> bool {
        self.value["error"].is_null() && self.value["ran"] != false
    }
}

/// The Studio runs for the routed specs `routed` (indexes into `specs`): `(roots, patterns)`
/// each. One run for all when it would run exactly the routed files; else one run per root, so
/// two roots sharing a Jest path (roblox-ts names both `ReplicatedStorage/TS` and
/// `ServerScriptService/TS` "TS") never run or count each other's files.
pub fn studio_groups(specs: &[Spec], routed: &[usize]) -> Vec<(Vec<String>, Vec<String>)> {
    let group = |idx: &[usize]| -> (Vec<String>, Vec<String>) {
        let mut roots: Vec<String> = idx.iter().map(|&i| specs[i].root.clone()).collect();
        roots.sort();
        roots.dedup();
        let mut patterns: Vec<String> = idx.iter().map(|&i| specs[i].pattern.clone()).collect();
        patterns.sort();
        patterns.dedup();
        (roots, patterns)
    };
    // what a run of `roots` x `patterns` selects, as Jest would (None: a pattern Rust can't read)
    let selects = |roots: &[String], patterns: &[String]| -> Option<Vec<usize>> {
        let res: Vec<regex::Regex> = patterns.iter().map(|p| regex::Regex::new(p).ok()).collect::<Option<_>>()?;
        Some((0..specs.len()).filter(|&i| roots.contains(&specs[i].root) && res.iter().any(|r| r.is_match(&specs[i].file))).collect())
    };
    let mut want: Vec<usize> = routed.to_vec();
    want.sort();
    want.dedup();
    let all = group(&want);
    // the Studio results name only the Jest path: two routed files sharing one can't share a run
    let mut paths: Vec<&str> = want.iter().map(|&i| specs[i].file.as_str()).collect();
    paths.sort();
    let shared = paths.windows(2).any(|w| w[0] == w[1]);
    if !shared && selects(&all.0, &all.1).as_deref() == Some(&want[..]) {
        return vec![all];
    }
    let mut roots: Vec<&str> = want.iter().map(|&i| specs[i].root.as_str()).collect();
    roots.sort();
    roots.dedup();
    roots.into_iter().map(|r| group(&want.iter().copied().filter(|&i| specs[i].root == r).collect::<Vec<_>>())).collect()
}

/// Several Studio runs' values as one (counts summed, lists joined, the first `error`): what
/// a split follow-up records as `tested`, so a failing run is never hidden by a later pass.
pub fn combined(runs: &[Value]) -> Value {
    let mut v = json!({"numPassed": 0, "numFailed": 0, "numSkipped": 0, "numTotal": 0, "numSuites": 0, "numFailedSuites": 0, "tests": [], "failures": [], "suiteErrors": [], "error": null});
    for r in runs {
        for k in ["numPassed", "numFailed", "numSkipped", "numTotal", "numSuites", "numFailedSuites"] {
            v[k] = json!(v[k].as_u64().unwrap_or(0) + r[k].as_u64().unwrap_or(0));
        }
        for k in ["tests", "failures", "suiteErrors"] {
            let mut list = v[k].as_array().cloned().unwrap_or_default();
            list.extend(r[k].as_array().cloned().unwrap_or_default());
            v[k] = json!(list);
        }
        if v["error"].is_null() && r["error"].is_string() {
            v["error"] = r["error"].clone();
        }
    }
    v
}

/// Merges the engine outcomes (one per spec, None where it never reached r-engine) and a Studio
/// follow-up into `gate test --tier engine --json`'s shape. `exitCode`, `ms`, `engine`, `tier`
/// and `tested` are the caller's.
pub fn assemble(specs: &[Spec], pre: &[Option<PreRoute>], outcomes: &[Option<Outcome>], studio: &Studio) -> Value {
    let runs: &[StudioRun] = match studio {
        Studio::Ran(r) => r,
        _ => &[],
    };
    let mut tests = vec![];
    let mut failures = vec![];
    let mut suite_errors = vec![];
    let mut counts = [0u64; 6]; // passed, failed, skipped, total, suites, failedSuites
    let mut files = vec![];
    let mut routed = vec![];
    let mut not_run = 0usize;
    let mut unconfirmed = vec![];
    let mut unconfirmed_failed = 0u64;
    let mut ran_engine = 0usize;
    let mut jest_errors: Vec<&str> = vec![];
    for (i, s) in specs.iter().enumerate() {
        let o = outcomes.get(i).and_then(Option::as_ref);
        let p = pre.get(i).and_then(Option::as_ref);
        let mut row = json!({"file": s.file, "instance": s.instance, "source": s.source, "engine": o.map(|o| o.engine.clone())});
        if let Some(o) = o {
            ran_engine += 1;
            if let Some(e) = &o.jest_error {
                jest_errors.push(e);
            }
        }
        let trusted = p.is_none() && o.is_some_and(Outcome::trusted);
        if trusted {
            let r = crate::testrun::report(o.unwrap().result.as_ref().unwrap());
            let nn = |k: &str| r[k].as_u64().unwrap_or(0);
            for (k, key) in ["numPassed", "numFailed", "numSkipped", "numTotal", "numSuites", "numFailedSuites"].iter().enumerate() {
                counts[k] += nn(key);
            }
            for mut t in r["tests"].as_array().cloned().unwrap_or_default() {
                t["tier"] = json!("engine");
                tests.push(t);
            }
            for mut f in r["failures"].as_array().cloned().unwrap_or_default() {
                f["tier"] = json!("engine");
                failures.push(f);
            }
            for mut f in r["suiteErrors"].as_array().cloned().unwrap_or_default() {
                f["tier"] = json!("engine");
                suite_errors.push(f);
            }
            row["tier"] = json!("engine");
            row["routed"] = Value::Null;
        } else {
            let (reasons, detail): (Vec<&str>, Vec<String>) = match (p, o) {
                (Some(p), _) => (vec![p.reason], vec![p.detail.clone()]),
                (None, Some(o)) => (o.reasons.clone(), o.detail.clone()),
                (None, None) => (vec!["engineError"], vec!["r-engine gave no result for this job".into()]),
            };
            routed.push(json!(s.file));
            row["routed"] = json!({"reasons": reasons, "detail": detail.join("; ")});
            // only the run that had this file's root: another root may share its Jest path
            let status = match runs.iter().find(|r| r.roots.contains(&s.root)).filter(|r| r.counted()) {
                Some(r) => studio_status(&r.value, &s.file),
                None => "notRun",
            };
            row["studio"] = json!(status);
            row["tier"] = json!(if status == "notRun" { "none" } else { "studio" });
            if status == "notRun" {
                not_run += 1;
                // r-engine failed it, crashed, hung or gave no result, and Studio never said: its
                // engine results count, marked unconfirmed, so an engine-only run is never green
                // over it. Every such file fails at least its suite (a synthetic suite error when
                // nothing else of it failed). Blocked, unemulated, virtualTime, noTests and
                // suiteMismatch alone aren't failures: those files are only routed
                let failing = p.is_none() && o.is_none_or(|o| o.reasons.iter().any(|r| FAILING.contains(r)));
                if failing {
                    let mut r = match o.filter(|o| o.reasons.contains(&"engineFail")).and_then(|o| o.result.as_ref()) {
                        Some(r) => unblocked(&crate::testrun::report(r), &s.file),
                        None => json!({"numPassed": 0, "numFailed": 0, "numSkipped": 0, "numTotal": 0, "numSuites": 0, "numFailedSuites": 0, "tests": [], "failures": [], "suiteErrors": []}),
                    };
                    if r["numFailed"] == 0 && r["suiteErrors"].as_array().is_none_or(Vec::is_empty) {
                        r["suiteErrors"] = json!([{"file": s.file, "message": format!("r-engine: {}", detail.join("; "))}]);
                        r["numSuites"] = json!(1);
                        r["numFailedSuites"] = json!(1);
                    }
                    let nn = |k: &str| r[k].as_u64().unwrap_or(0);
                    for (k, key) in ["numPassed", "numFailed", "numSkipped", "numTotal", "numSuites", "numFailedSuites"].iter().enumerate() {
                        counts[k] += nn(key);
                    }
                    unconfirmed_failed += nn("numFailed") + r["suiteErrors"].as_array().map_or(0, |a| a.len() as u64);
                    for (list, key) in [(&mut tests, "tests"), (&mut failures, "failures"), (&mut suite_errors, "suiteErrors")] {
                        for mut t in r[key].as_array().cloned().unwrap_or_default() {
                            t["tier"] = json!("engine");
                            t["unconfirmed"] = json!(true);
                            list.push(t);
                        }
                    }
                    // the row keeps tier "none" (no verdict was trusted); its tests say "engine"
                    row["unconfirmed"] = json!(true);
                    unconfirmed.push(json!(s.file));
                }
            }
        }
        files.push(row);
    }
    for r in runs.iter().filter(|r| r.counted()) {
        let v = &r.value;
        let nn = |k: &str| v[k].as_u64().unwrap_or(0);
        for (k, key) in ["numPassed", "numFailed", "numSkipped", "numTotal", "numSuites", "numFailedSuites"].iter().enumerate() {
            counts[k] += nn(key);
        }
        for (list, key) in [(&mut tests, "tests"), (&mut failures, "failures"), (&mut suite_errors, "suiteErrors")] {
            for mut t in v[key].as_array().cloned().unwrap_or_default() {
                t["tier"] = json!("studio");
                list.push(t);
            }
        }
    }
    let mut error: Option<String> = runs.iter().find_map(|r| r.value["error"].as_str()).map(|e| format!("the Studio run of the routed files failed: {e}"));
    let counted = counts[3];
    if error.is_none() && ran_engine > 0 && jest_errors.len() == ran_engine && !runs.iter().any(StudioRun::counted) {
        error = Some(format!("Jest couldn't run in r-engine for any spec file: {}", jest_errors[0]));
    } else if error.is_none() && counted == 0 && counts[5] == 0 && not_run > 0 {
        let list: Vec<String> = files.iter().filter(|f| f["studio"] == "notRun").map(|f| format!("{} ({})", f["file"].as_str().unwrap_or(""), f["routed"]["reasons"].as_array().map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")).unwrap_or_default())).collect();
        error = Some(format!(
            "no test was counted: every selected spec file was routed to Studio and none ran there: {}. Run them in Studio: add --then-studio (or run plain gate test)",
            list.join(", ")
        ));
    }
    json!({
        "numPassed": counts[0], "numFailed": counts[1], "numSkipped": counts[2], "numTotal": counts[3],
        "numSuites": counts[4], "numFailedSuites": counts[5],
        "tests": tests, "failures": failures, "suiteErrors": suite_errors,
        "complete": not_run == 0,
        "routed": routed,
        "unconfirmed": unconfirmed,
        "numUnconfirmedFailed": unconfirmed_failed,
        "files": files,
        "studio": match studio {
            Studio::NotAsked => Value::Null,
            Studio::Skipped(reason) => json!({"ran": false, "reason": reason}),
            Studio::Ran(r) if r.len() == 1 => r[0].value.clone(),
            Studio::Ran(r) => json!({"runs": r.iter().map(|r| { let mut v = r.value.clone(); v["roots"] = json!(r.roots); v }).collect::<Vec<_>>()}),
        },
        "error": error,
    })
}

/// A one-file report without its Blocked tests and Blocked load errors (those say nothing about
/// the code) and without anything of another file (a job that ran two, `suiteMismatch`: that
/// file's own job counts it), counts recomputed: what an unconfirmed file counts.
fn unblocked(r: &Value, file: &str) -> Value {
    let is_blocked = |m: &str| !blocked_members(m).is_empty();
    // a job of one suite is all this file's (whatever form its Jest path takes there)
    let one = r["numSuites"].as_u64() == Some(1);
    let mine = |t: &Value| one || t["file"].as_str().is_none_or(|f| f == file);
    let tests: Vec<Value> = r["tests"].as_array().into_iter().flatten().filter(|t| mine(t) && !t["failureMessages"].as_array().into_iter().flatten().filter_map(Value::as_str).any(is_blocked)).cloned().collect();
    let failures: Vec<Value> = r["failures"].as_array().into_iter().flatten().filter(|f| mine(f) && !f["message"].as_str().is_some_and(is_blocked)).cloned().collect();
    let suite_errors: Vec<Value> = r["suiteErrors"].as_array().into_iter().flatten().filter(|f| mine(f) && !f["message"].as_str().is_some_and(is_blocked)).cloned().collect();
    let by = |st: &str| tests.iter().filter(|t| t["status"] == st).count() as u64;
    let (passed, failed) = (by("passed"), by("failed"));
    let total = tests.len() as u64;
    json!({
        "numPassed": passed, "numFailed": failed, "numSkipped": total - passed - failed, "numTotal": total,
        "numSuites": 1, "numFailedSuites": u64::from(failed > 0 || !suite_errors.is_empty()),
        "tests": tests, "failures": failures, "suiteErrors": suite_errors,
    })
}

/// The files of a Studio run whose load error comes from sharing one DataModel with other spec
/// files ([`SHARED_DATAMODEL_ERRORS`]): each wants a run of its own.
pub fn clashed(run: &Value) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for e in run["suiteErrors"].as_array().into_iter().flatten() {
        let m = e["message"].as_str().unwrap_or("").to_lowercase();
        if let Some(f) = e["file"].as_str().filter(|_| SHARED_DATAMODEL_ERRORS.iter().any(|p| m.contains(p))) {
            if !out.iter().any(|x| x == f) {
                out.push(f.to_string());
            }
        }
    }
    out
}

/// `run` with `file`'s results replaced by those of its run alone: its tests, failures and suite
/// errors taken out, counts lowered to match, then `alone`'s added (none when `alone` failed or
/// didn't start: the file is then `notRun`, never failed by the clash). `rerunAlone` lists it with
/// the run's id, or its error.
pub fn rerun_merged(run: &Value, file: &str, alone: &Value) -> Value {
    let mut v = run.clone();
    let counted = alone["error"].is_null() && alone["ran"] != false;
    let mut note = json!({"file": file, "id": alone["id"]});
    if !counted {
        note["error"] = alone["error"].as_str().or(alone["reason"].as_str()).map_or(Value::Null, |e| json!(e));
    }
    let mine = |t: &Value| t["file"] == file;
    let tests: Vec<&Value> = run["tests"].as_array().into_iter().flatten().filter(|t| mine(t)).collect();
    let by = |st: &str| tests.iter().filter(|t| t["status"] == st).count() as u64;
    let (passed, failed, total) = (by("passed"), by("failed"), tests.len() as u64);
    let errored = run["suiteErrors"].as_array().into_iter().flatten().any(mine);
    let sub = |v: &mut Value, k: &str, n: u64| v[k] = json!(v[k].as_u64().unwrap_or(0).saturating_sub(n));
    sub(&mut v, "numPassed", passed);
    sub(&mut v, "numFailed", failed);
    sub(&mut v, "numSkipped", total - passed - failed);
    sub(&mut v, "numTotal", total);
    sub(&mut v, "numSuites", 1);
    sub(&mut v, "numFailedSuites", u64::from(errored || failed > 0));
    let none = json!({});
    let add = if counted { alone } else { &none };
    for k in ["numPassed", "numFailed", "numSkipped", "numTotal", "numSuites", "numFailedSuites"] {
        v[k] = json!(v[k].as_u64().unwrap_or(0) + add[k].as_u64().unwrap_or(0));
    }
    for k in ["tests", "failures", "suiteErrors"] {
        let mut list: Vec<Value> = run[k].as_array().into_iter().flatten().filter(|t| !mine(t)).cloned().collect();
        list.extend(add[k].as_array().cloned().unwrap_or_default());
        v[k] = json!(list);
    }
    // the run's own exit code no longer says what it holds
    if !v["exitCode"].is_null() {
        v["exitCode"] = json!(crate::testrun::exit_code(&v));
    }
    let mut list = v["rerunAlone"].as_array().cloned().unwrap_or_default();
    list.push(note);
    v["rerunAlone"] = json!(list);
    v
}

/// A routed file's outcome in its Studio run: `passed`, `failed` or `notRun` (no result for it).
fn studio_status(v: &Value, file: &str) -> &'static str {
    let mine = |k: &str| v[k].as_array().into_iter().flatten().filter(|t| t["file"] == file).cloned().collect::<Vec<Value>>();
    let tests = mine("tests");
    let errs = mine("suiteErrors");
    if !errs.is_empty() || tests.iter().any(|t| t["status"] == "failed") {
        "failed"
    } else if tests.is_empty() {
        "notRun"
    } else {
        "passed"
    }
}

/// The words a text line opens with: an r-engine non-pass Studio never judged says so.
fn tag(t: &Value) -> String {
    let tier = t["tier"].as_str().unwrap_or("?");
    if t["unconfirmed"] == true {
        format!("{tier}, unconfirmed")
    } else {
        tier.to_string()
    }
}

/// What an engine-only run says when r-engine failed files Studio never ran.
pub const UNCONFIRMED_LINE: &str = "r-engine failures are unconfirmed until Studio runs them: in parity most r-engine test failures (124 of 129) passed in Studio, while a crash or hang (engineError, noResult) is more likely real. Confirm with --then-studio (or plain gate test) before fixing";

/// Text mode: the counted tests by tier, the routed files, counts, and the inner-loop line.
pub fn text(r: &Value, code: i32) -> String {
    let mut out = String::new();
    for t in r["tests"].as_array().into_iter().flatten() {
        let mark = match t["status"].as_str() {
            Some("passed") => "PASS",
            Some("failed") => "FAIL",
            _ => "SKIP",
        };
        out += &format!("[{}] {mark}  {}  {}\n", tag(t), t["file"].as_str().unwrap_or(""), t["name"].as_str().unwrap_or(""));
    }
    for f in r["failures"].as_array().into_iter().flatten() {
        out += &format!("\n--- [{}] {} > {}\n{}\n", tag(f), f["file"].as_str().unwrap_or(""), f["test"].as_str().unwrap_or(""), f["message"].as_str().unwrap_or(""));
    }
    for f in r["suiteErrors"].as_array().into_iter().flatten() {
        out += &format!("\n--- [{}] {} failed to run\n{}\n", tag(f), f["file"].as_str().unwrap_or(""), f["message"].as_str().unwrap_or(""));
    }
    let routed: Vec<&Value> = r["files"].as_array().into_iter().flatten().filter(|f| !f["routed"].is_null()).collect();
    if !routed.is_empty() {
        out += "\nROUTED (r-engine's results not trusted):\n";
        for f in &routed {
            let reasons = f["routed"]["reasons"].as_array().map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")).unwrap_or_default();
            out += &format!("  {}  [{reasons}] {}  studio: {}\n", f["file"].as_str().unwrap_or(""), f["routed"]["detail"].as_str().unwrap_or(""), f["studio"].as_str().unwrap_or("notRun"));
        }
    }
    let n = |k: &str| r[k].as_u64().unwrap_or(0);
    let files = r["files"].as_array().map(Vec::as_slice).unwrap_or_default();
    let by = |t: &str| files.iter().filter(|f| f["tier"] == t).count();
    out += &format!(
        "\nTests: {} failed, {} passed, {} skipped, {} total (spec files: {} failed of {})\nengine: {} files, studio: {}, routed not run: {}\n",
        n("numFailed"),
        n("numPassed"),
        n("numSkipped"),
        n("numTotal"),
        n("numFailedSuites"),
        n("numSuites"),
        by("engine"),
        by("studio"),
        by("none")
    );
    let unconfirmed = r["unconfirmed"].as_array().map_or(0, Vec::len);
    if let Some(e) = r["error"].as_str() {
        out += &format!("gate: {e}\n");
    } else if code == 1 {
        out += "gate: no test ran (check the paths and -t)\n";
    } else {
        if unconfirmed > 0 {
            out += &format!("gate: UNCONFIRMED: {} failures in {unconfirmed} files; {UNCONFIRMED_LINE}\n", n("numUnconfirmedFailed"));
        }
        if by("none") > 0 {
            out += "gate: some files were routed and not run: run them in Studio (--then-studio, or plain gate test)\n";
        }
    }
    out += INNER_LOOP_LINE;
    out.push('\n');
    out
}

// ---------------------------------------------------------------------------------------------
// gate engine install

/// The pin for this platform: `(target, file, sha256)`.
pub fn pin_for(os: &str, arch: &str) -> Option<(&'static str, &'static str, &'static str)> {
    let target = match (os, arch) {
        ("windows", "x86_64") => "windows-x86_64",
        ("macos", "aarch64") => "macos-aarch64",
        ("linux", "x86_64") => "linux-x86_64",
        _ => return None,
    };
    ENGINE_PINS.iter().find(|p| p.0 == target).copied()
}

/// SHA-256 of `bytes`, lowercase hex.
pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

fn u16_at(b: &[u8], at: usize) -> Result<u16, String> {
    b.get(at..at + 2).map(|s| u16::from_le_bytes([s[0], s[1]])).ok_or_else(|| "the zip is cut short".to_string())
}

fn u32_at(b: &[u8], at: usize) -> Result<u32, String> {
    b.get(at..at + 4).map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]])).ok_or_else(|| "the zip is cut short".to_string())
}

/// The files of a zip (stored or deflated, read through its central directory), checked against
/// their CRC. Names with folders, `..`, a drive or a leading slash are refused: the release is flat.
pub fn unzip(bytes: &[u8]) -> Result<Vec<(String, Vec<u8>)>, String> {
    let eocd = (0..bytes.len().saturating_sub(21)).rev().take(65_557).find(|&i| bytes[i..].starts_with(&[0x50, 0x4b, 0x05, 0x06])).ok_or("not a zip file (no end of central directory)")?;
    let count = u16_at(bytes, eocd + 10)? as usize;
    let mut at = u32_at(bytes, eocd + 16)? as usize;
    let mut out = vec![];
    for _ in 0..count {
        if u32_at(bytes, at)? != 0x0201_4b50 {
            return Err("the zip's central directory is damaged".into());
        }
        let method = u16_at(bytes, at + 10)?;
        let crc = u32_at(bytes, at + 16)?;
        let comp = u32_at(bytes, at + 20)? as usize;
        let size = u32_at(bytes, at + 24)? as usize;
        let name_len = u16_at(bytes, at + 28)? as usize;
        let extra_len = u16_at(bytes, at + 30)? as usize;
        let comment_len = u16_at(bytes, at + 32)? as usize;
        let local = u32_at(bytes, at + 42)? as usize;
        let name = String::from_utf8(bytes.get(at + 46..at + 46 + name_len).ok_or("the zip is cut short")?.to_vec()).map_err(|_| "a name in the zip isn't UTF-8")?;
        at += 46 + name_len + extra_len + comment_len;
        if name.ends_with('/') {
            continue;
        }
        if name.is_empty() || name.contains('/') || name.contains('\\') || name.contains(':') || name == ".." || name == "." {
            return Err(format!("the zip holds {name:?}: gate only unpacks plain file names"));
        }
        if u32_at(bytes, local)? != 0x0403_4b50 {
            return Err("the zip's file header is damaged".into());
        }
        let start = local + 30 + u16_at(bytes, local + 26)? as usize + u16_at(bytes, local + 28)? as usize;
        let data = bytes.get(start..start + comp).ok_or("the zip is cut short")?;
        let body = match method {
            0 => data.to_vec(),
            8 => {
                let mut v = Vec::with_capacity(size);
                flate2::read::DeflateDecoder::new(data).take(size as u64 + 1).read_to_end(&mut v).map_err(|e| format!("{name} in the zip can't be inflated: {e}"))?;
                v
            }
            m => return Err(format!("{name} in the zip uses compression method {m}, which gate doesn't read")),
        };
        let mut c = flate2::Crc::new();
        c.update(&body);
        if body.len() != size || c.sum() != crc {
            return Err(format!("{name} in the zip doesn't match its CRC"));
        }
        out.push((name, body));
    }
    Ok(out)
}

/// Whether `dir` already holds an install: the executable and its licence.
pub fn installed(dir: &Path) -> bool {
    dir.join(exe_name()).is_file() && dir.join("LICENSE").is_file()
}

/// Checks `bytes` against `sha256` (the compiled-in pin) and only then unpacks them into `dest`:
/// made in a sibling of its own (`<dest>.new-<random>`, so two installs never share one), the old
/// folder renamed aside first (refused whole while r-engine runs from it on Windows) and only
/// then removed. The files unpacked.
pub fn verify_and_unzip(bytes: &[u8], sha256: &str, dest: &Path) -> Result<Vec<String>, String> {
    let got = sha256_hex(bytes);
    if !got.eq_ignore_ascii_case(sha256) {
        return Err(format!("the download's SHA-256 is {got}, not the pinned {sha256}: nothing was installed. Try again; if it repeats, the release changed upstream"));
    }
    let files = unzip(bytes)?;
    if !files.iter().any(|(n, _)| *n == exe_name()) {
        return Err(format!("the release zip has no {}", exe_name()));
    }
    let name = dest.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "r-engine".into());
    let sibling = |what: &str| dest.with_file_name(format!("{name}.{what}-{}", nonce()));
    let tmp = sibling("new");
    let unpack = || -> Result<(), String> {
        std::fs::create_dir_all(&tmp).map_err(|e| format!("make {}: {e}", tmp.display()))?;
        for (name, body) in &files {
            let f = tmp.join(name);
            std::fs::write(&f, body).map_err(|e| format!("write {}: {e}", f.display()))?;
            #[cfg(unix)]
            if *name == exe_name() {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o755));
            }
        }
        Ok(())
    };
    if let Err(e) = unpack() {
        let _ = std::fs::remove_dir_all(&tmp);
        return Err(e);
    }
    let mut old = None;
    if dest.exists() {
        let aside = sibling("old");
        if let Err(e) = std::fs::rename(dest, &aside) {
            let _ = std::fs::remove_dir_all(&tmp);
            return Err(format!("replace {}: {e}. Is r-engine running from it (a gate test --tier engine)? Install again when it ends; the old install is untouched", dest.display()));
        }
        old = Some(aside);
    }
    if let Err(e) = std::fs::rename(&tmp, dest) {
        if let Some(a) = &old {
            let _ = std::fs::rename(a, dest);
        }
        let _ = std::fs::remove_dir_all(&tmp);
        return Err(format!("move {} to {}: {e}", tmp.display(), dest.display()));
    }
    if let Some(a) = old {
        let _ = std::fs::remove_dir_all(a);
    }
    Ok(files.into_iter().map(|(n, _)| n).collect())
}

/// Every string in `v`, for the tests' and callers' convenience.
pub fn reasons_of(file: &Value) -> Vec<String> {
    file["routed"]["reasons"].as_array().into_iter().flatten().filter_map(Value::as_str).map(String::from).collect()
}

/// The `engine` block of the JSON.
#[allow(clippy::too_many_arguments)]
pub fn engine_block(path: &Path, version: &str, source: &str, workers: (u32, &str), file_timeout: u64, ms: u64, files: usize, ran: usize) -> Value {
    let mut m = Map::new();
    m.insert("path".into(), json!(path.to_string_lossy()));
    m.insert("version".into(), json!(version));
    m.insert("pinned".into(), json!(PINNED));
    m.insert("source".into(), json!(source));
    m.insert("workers".into(), json!(workers.0));
    m.insert("workersWhy".into(), json!(workers.1));
    m.insert("fileTimeoutSecs".into(), json!(file_timeout));
    m.insert("ms".into(), json!(ms));
    m.insert("files".into(), json!(files));
    m.insert("ran".into(), json!(ran));
    Value::Object(m)
}

#[cfg(test)]
mod tests;

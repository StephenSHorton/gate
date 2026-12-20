//! `gate test`: runs a project's Jest specs in a fresh one-shot test place, in a hidden Studio
//! held by `gate serve`. Design: docs/design/place-copies.md section 6.
//!
//! How a run goes (serve, [`run`]):
//! 1. A test copy `test-<n>` is made from gate's blank template ([`TEMPLATE`]) with the copy
//!    marker (source place 0) and registered with `kind: "test"` and no worktree, so `gate push`
//!    never routes to it.
//! 2. Its hidden Studio starts like any copy (`Studios::up`); its Gate plugin `begin`s with
//!    `features: ["test"]`.
//! 3. Once the plugin's first upload is done, serve pushes the test project into the copy. That
//!    push alone gets the test changes ([`prepare`]): the roblox-ts#3011 RuntimeLib patch and a
//!    `jest.config` module under each test root. The project's files and every real place are
//!    never touched; no merge bases are kept for it.
//! 4. Serve sends the plugin a `test` outbox op; the plugin calls
//!    `StudioTestService:ExecuteRunModeAsync({gate = args})`. The Gate plugin in the run-mode
//!    DataModel runs Jest (`runCLI`) and posts a compact result to `POST /gate/test/result`,
//!    then calls `EndTest`; the edit-mode plugin posts what `ExecuteRunModeAsync` returned too
//!    (the first result wins).
//!    A run that never starts (the plugin never takes the op; or, with `testStart`, run mode
//!    never posts `POST /gate/test/started`, or ends itself `notStarted`) ends at once as
//!    `notStarted`, not at `--timeout`.
//! 5. Serve kills the Studio and removes the copy, on every path (pass, fail, timeout, error).
//!
//! Routes: `POST /gate/test` (start, returns `{id}`), `GET /gate/test?id=` (the run so far; the
//! CLI polls it), `POST /gate/test/result` (the plugin). `gate test --copy` runs in the agent's
//! own copy instead, with its own start route and thread: see `copytest`.

use crate::copies::{CopyEntry, CopyState, Copies};
use crate::project::{DInst, Desired};
use crate::server::Gate;
use crate::studios::Studios;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The blank place every test place starts from (`examples/gen-test-template.rs`).
pub const TEMPLATE: &[u8] = include_bytes!("../assets/test-template.rbxl");

/// The copy `kind` of a test place.
pub const KIND: &str = "test";

/// What a plugin that can run tests says in `begin`'s `features`.
pub const FEATURE: &str = "test";

/// What a plugin says in `begin` whose run mode posts `POST /gate/test/started` once it has its
/// args: serve then ends a run that never begins after `Config.test_start`, not at `--timeout`.
pub const FEATURE_START: &str = "testStart";

/// The line RuntimeLib's "multiple TS runtimes" check starts with (roblox-ts#3011).
pub const RUNTIME_ANCHOR: &str = "\t\tif _G[module] then\n";
/// What the test place gets instead.
pub const RUNTIME_PATCH: &str = "\t\tif false then -- roblox-ts#3011: Jest sandboxes re-register\n";
pub const PATCHED_MARK: &str = "if false then -- roblox-ts#3011";

/// Name of the config module Jest reads from each test root.
pub const JEST_CONFIG: &str = "jest.config";

/// The `jest.config` gate puts under a test root that has none.
pub const JEST_CONFIG_SOURCE: &str = "-- gate test: written into the test place only\nreturn {\n\ttestMatch = { \"**/*.spec\", \"**/*.test\" },\n\ttestPathIgnorePatterns = { \"/node_modules/\" },\n}\n";

/// Default run timeout (from the start of the run, after the push).
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(300);

/// How long the push of the test project may take to be applied.
const PUSH_WAIT: Duration = Duration::from_secs(300);

// ---------------------------------------------------------------------------------------------
// The project side (pure)

fn is_spec_name(name: &str) -> bool {
    name.ends_with(".spec") || name.ends_with(".test")
}

/// Paths inside packages, never test roots.
fn in_packages(path: &[String]) -> bool {
    path.iter().any(|s| s == "node_modules" || s == "rbxts_include" || s.starts_with('@'))
}

/// The spec modules of a project (`*.spec`/`*.test` ModuleScripts outside packages).
fn specs(d: &Desired) -> impl Iterator<Item = (&Vec<String>, &DInst)> {
    d.insts.iter().filter(|(p, i)| i.class == "ModuleScript" && p.last().is_some_and(|n| is_spec_name(n)) && !in_packages(p))
}

/// The mount a spec belongs to: the longest `$path` node above it.
fn root_of<'a>(d: &'a Desired, spec: &[String]) -> Option<&'a Vec<String>> {
    d.mounts.iter().filter(|m| m.len() < spec.len() && spec.starts_with(m)).max_by_key(|m| m.len())
}

/// The test roots: every mount holding a spec module. Err when the project has none.
pub fn roots(d: &Desired) -> Result<Vec<Vec<String>>, String> {
    let mut out: Vec<Vec<String>> = specs(d).filter_map(|(p, _)| root_of(d, p).cloned()).collect();
    out.sort();
    out.dedup();
    if out.is_empty() {
        return Err(format!(
            "{} has no spec modules (ModuleScripts named *.spec or *.test, outside node_modules), so there is nothing to test. Build first (the specs are compiled into the project's out folder)",
            d.name
        ));
    }
    Ok(out)
}

/// Patches every RuntimeLib under `rbxts_include` for Jest (roblox-ts#3011): Jest loads each
/// spec in its own sandbox, each runs RuntimeLib again, and its "multiple TS runtimes" check
/// then fails every spec file after the first. Already patched files (a project that points at
/// jest-roblox's patched copy) are left as they are. Returns how many it patched.
pub fn patch_runtime(d: &mut Desired) -> Result<usize, String> {
    let mut n = 0;
    for (path, inst) in d.insts.iter_mut() {
        if inst.class != "ModuleScript" || path.last().map(String::as_str) != Some("RuntimeLib") || !path.iter().any(|s| s == "rbxts_include") {
            continue;
        }
        let Some(src) = inst.source.as_mut() else { continue };
        if src.contains(PATCHED_MARK) {
            continue;
        }
        if !src.contains(RUNTIME_ANCHOR) {
            let file = inst.file.as_deref().map(|f| f.display().to_string()).unwrap_or_else(|| path.join("."));
            return Err(format!(
                "{file}: RuntimeLib changed, so gate test can't apply the roblox-ts#3011 patch (it looks for `if _G[module] then`). Re-check roblox-ts#3011 and update gate"
            ));
        }
        *src = src.replacen(RUNTIME_ANCHOR, RUNTIME_PATCH, 1);
        n += 1;
    }
    Ok(n)
}

/// Everything a test place gets that the project doesn't have: the RuntimeLib patch and a
/// `jest.config` under each test root that has none. Only ever applied to a test copy's push.
pub fn prepare(d: &mut Desired) -> Result<(), String> {
    let roots = roots(d)?;
    patch_runtime(d)?;
    for r in roots {
        let mut p = r.clone();
        p.push(JEST_CONFIG.into());
        d.insts.entry(p).or_insert(DInst { class: "ModuleScript".into(), source: Some(JEST_CONFIG_SOURCE.into()), file: None, ..Default::default() });
    }
    Ok(())
}

/// Where Jest is in the test place, as `Service/child/...`: the project's `jest.config.json`
/// `jestPath` when it has one, else `@rbxts/jest/src`, else a `Jest` module under `@rbxts-js`.
pub fn jest_path(d: &Desired) -> Result<String, String> {
    if let Ok(text) = std::fs::read_to_string(d.root.join("jest.config.json")) {
        if let Some(p) = serde_json::from_str::<Value>(&text).ok().and_then(|v| v.get("jestPath").and_then(Value::as_str).map(String::from)) {
            return Ok(p);
        }
    }
    let ends = |p: &Vec<String>, tail: &[&str]| p.len() >= tail.len() && p[p.len() - tail.len()..].iter().zip(tail).all(|(a, b)| a == b);
    let found = d
        .insts
        .iter()
        .find(|(p, i)| i.class == "ModuleScript" && ends(p, &["@rbxts", "jest", "src"]))
        .or_else(|| d.insts.iter().find(|(p, i)| i.class == "ModuleScript" && p.last().is_some_and(|n| n == "Jest") && p.iter().any(|s| s == "@rbxts-js")));
    match found {
        Some((p, _)) => Ok(p.join("/")),
        None => Err(format!(
            "{} has no Jest: add @rbxts/jest (and @rbxts/jest-globals) to the package's devDependencies and map node_modules/@rbxts and node_modules/@rbxts-js into rbxts_include, as test.project.json in roblox-ts-template does",
            d.name
        )),
    }
}

/// A regex matching `s` literally.
fn escape(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if "\\^$.|?*+()[]{}-".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// `a/b/../c` -> `a/c`, forward slashes, lowercase (Windows paths).
fn norm(p: &Path) -> String {
    let mut parts: Vec<String> = vec![];
    for c in p.components() {
        match c {
            std::path::Component::ParentDir => {
                parts.pop();
            }
            std::path::Component::CurDir => {}
            other => parts.push(other.as_os_str().to_string_lossy().trim_end_matches(['\\', '/']).to_string()),
        }
    }
    parts.join("/").replace('\\', "/").to_lowercase()
}

fn strip_ext(s: &str) -> &str {
    for ext in [".tsx", ".ts", ".luau", ".lua"] {
        if let Some(x) = s.strip_suffix(ext) {
            return x;
        }
    }
    s
}

/// The compiled path (normalized, extension stripped) roblox-ts writes for `abs` (normalized,
/// extension stripped) in the project folder `root`: from `tsconfig.build.json`, else
/// `tsconfig.json` (following `extends`), `outDir` joined with the file's path below `rootDir`,
/// or with `rootDirs` below the folder holding all of them (rbxtsc keeps each root's own path
/// there: `places/game/src` and `places/common/src` go to `out/game/src` and `out/common/src`).
fn ts_out(root: &Path, abs: &str) -> Option<String> {
    let (out_dir, root_dirs) = ts_layout(root)?;
    let base = match root_dirs.len() {
        0 => return None,
        1 => root_dirs[0].clone(),
        _ => {
            let split: Vec<Vec<&str>> = root_dirs.iter().map(|r| r.split('/').collect()).collect();
            let mut common = vec![];
            for (i, seg) in split[0].iter().enumerate() {
                if split.iter().all(|s| s.get(i) == Some(seg)) {
                    common.push(*seg);
                } else {
                    break;
                }
            }
            common.join("/")
        }
    };
    if !root_dirs.iter().any(|r| abs == r || abs.starts_with(&format!("{r}/"))) {
        return None;
    }
    let rest = abs.strip_prefix(&base)?;
    Some(format!("{out_dir}{rest}"))
}

/// `(outDir, [rootDir or each of rootDirs])`, normalized like `norm`.
fn ts_layout(root: &Path) -> Option<(String, Vec<String>)> {
    let first = ["tsconfig.build.json", "tsconfig.json"].iter().map(|f| root.join(f)).find(|f| f.is_file())?;
    let mut out_dir: Option<String> = None;
    let mut root_dirs: Option<Vec<String>> = None;
    let mut file = first;
    for _ in 0..8 {
        let dir = file.parent()?.to_path_buf();
        // an `extends` gate can't read (a package's config): keep what was found so far
        let Some(v) = read_jsonc(&file) else { break };
        let opts = v.get("compilerOptions");
        let at = |s: &str| norm(&std::path::absolute(dir.join(s)).unwrap_or(dir.join(s)));
        if out_dir.is_none() {
            out_dir = opts.and_then(|o| o.get("outDir")).and_then(|x| x.as_str()).map(at);
        }
        if root_dirs.is_none() {
            if let Some(rs) = opts.and_then(|o| o.get("rootDirs")).and_then(|x| x.as_array()) {
                root_dirs = Some(rs.iter().filter_map(|r| r.as_str()).map(at).collect());
            } else if let Some(r) = opts.and_then(|o| o.get("rootDir")).and_then(|x| x.as_str()) {
                root_dirs = Some(vec![at(r)]);
            }
        }
        match v.get("extends").and_then(|x| x.as_str()) {
            Some(e) if out_dir.is_none() || root_dirs.is_none() => {
                let mut next = dir.join(e);
                if next.extension().is_none() {
                    next.set_extension("json");
                }
                file = next;
            }
            _ => break,
        }
    }
    let root_n = norm(&std::path::absolute(root).unwrap_or(root.to_path_buf()));
    // roblox-ts's defaults: src -> out
    Some((out_dir.unwrap_or(format!("{root_n}/out")), root_dirs.unwrap_or(vec![format!("{root_n}/src")])))
}

/// A tsconfig: JSON with `//` and `/* */` comments and trailing commas allowed.
fn read_jsonc(file: &Path) -> Option<serde_json::Value> {
    let text = std::fs::read_to_string(file).ok()?;
    if let Ok(v) = serde_json::from_str(&text) {
        return Some(v);
    }
    // bytes, not chars: comments are ASCII, and non-ASCII text (a path) stays valid UTF-8
    let mut out: Vec<u8> = Vec::with_capacity(text.len());
    let b = text.as_bytes();
    let mut i = 0;
    let mut in_str = false;
    while i < b.len() {
        let c = b[i];
        if in_str {
            out.push(c);
            if c == b'\\' && i + 1 < b.len() {
                out.push(b[i + 1]);
                i += 1;
            } else if c == b'"' {
                in_str = false;
            }
        } else if c == b'"' {
            in_str = true;
            out.push(b'"');
        } else if c == b'/' && b.get(i + 1) == Some(&b'/') {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            continue;
        } else if c == b'/' && b.get(i + 1) == Some(&b'*') {
            i += 2;
            while i + 1 < b.len() && !(b[i] == b'*' && b[i + 1] == b'/') {
                i += 1;
            }
            i += 2;
            continue;
        } else {
            out.push(c);
        }
        i += 1;
    }
    // trailing commas
    let mut cleaned = String::with_capacity(out.len());
    let chars: Vec<char> = String::from_utf8(out).ok()?.chars().collect();
    for (k, &c) in chars.iter().enumerate() {
        if c == ',' {
            let next = chars[k + 1..].iter().find(|c| !c.is_whitespace());
            if matches!(next, Some('}') | Some(']')) {
                continue;
            }
        }
        cleaned.push(c);
    }
    serde_json::from_str(&cleaned).ok()
}

/// The error for a path on disk that holds no spec the test project delivers: names the
/// compiled spec files with the same name, which are the paths to give.
fn no_spec_for(d: &Desired, given: &str, on_disk: &Path) -> String {
    let name = on_disk.file_name().map(|n| strip_ext(&n.to_string_lossy().to_lowercase()).to_string()).unwrap_or_default();
    let mut same: Vec<String> = specs(d)
        .filter_map(|(_, i)| i.file.as_deref())
        .filter(|f| f.file_name().is_some_and(|n| strip_ext(&n.to_string_lossy().to_lowercase()) == name))
        .map(|f| f.strip_prefix(&d.root).unwrap_or(f).to_string_lossy().replace('\\', "/"))
        .collect();
    same.sort();
    let hint = if same.is_empty() {
        format!("give a spec's compiled path under the project's out folder (as {} maps it), or a Jest path regex", d.name)
    } else {
        format!("give the compiled path instead (from the project folder {}): {}", d.root.display(), same.join(", "))
    };
    format!(
        "{given} exists but maps to no spec module in {}: gate looked for its compiled file through the project's tsconfig (outDir, rootDir/rootDirs) and the out/<place>/src layout. Build first if it is new; else {hint}",
        d.name
    )
}

/// What the run is limited to.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Filter {
    /// Jest `testPathPattern`s (regexes, any of them matches).
    pub patterns: Vec<String>,
    /// The test roots to run (a subset of [`roots`] when every path named specs in some roots).
    pub roots: Vec<Vec<String>>,
}

/// The spec modules one path argument (relative to `cwd`) names: a spec file or a folder of
/// them, in `out/` or in the TypeScript `src/` it is compiled from. `root` is the project folder,
/// normalized. Empty when it names none.
fn named_specs<'a>(d: &'a Desired, root: &str, cwd: &Path, p: &str) -> Vec<(&'a Vec<String>, &'a Vec<String>)> {
    let abs = norm(&std::path::absolute(cwd.join(p)).unwrap_or(cwd.join(p)));
    let abs = strip_ext(&abs).to_string();
    let mut wants = vec![abs.clone()];
    if let Some(rest) = abs.strip_prefix(&format!("{root}/src")) {
        if rest.is_empty() || rest.starts_with('/') {
            wants.push(format!("{root}/out{rest}"));
        }
    }
    // where the project's tsconfig compiles it (outDir, rootDir or rootDirs)
    if let Some(out) = ts_out(&d.root, &abs) {
        wants.push(out);
    }
    // a multi-place repo compiles each `<name>/src` (its own and a shared one beside it,
    // `../common/src`) to `out/<name>/src`
    let segs: Vec<&str> = abs.split('/').collect();
    for i in 1..segs.len() {
        if segs[i] == "src" {
            wants.push(format!("{root}/out/{}/{}", segs[i - 1], segs[i..].join("/")));
        }
    }
    let mut out = vec![];
    for (path, inst) in specs(d) {
        let Some(f) = inst.file.as_deref() else { continue };
        // made absolute like the root and the given paths: a root such as `C:/p` is
        // relative on Unix, and the comparison must see both sides the same way
        let f = norm(&std::path::absolute(f).unwrap_or(f.to_path_buf()));
        let f = strip_ext(&f);
        if !wants.iter().any(|w| f == w || f.starts_with(&format!("{w}/"))) {
            continue;
        }
        let Some(r) = root_of(d, path) else { continue };
        out.push((path, r));
    }
    out
}

/// The exact Jest path pattern of the spec at `path` under the test root `r`: its instance
/// path from the root's own name (`(^|/)TS/ecs/spin\.spec$`), as Jest names a test.
fn exact_pattern(path: &[String], r: &[String]) -> String {
    let rel: Vec<String> = path[r.len() - 1..].iter().map(|s| escape(s)).collect();
    format!("(^|/){}$", rel.join("/"))
}

/// Turns `gate test` path arguments into Jest path patterns. A path (relative to `cwd`) that is
/// a spec file or a folder of them, in `out/` or in the TypeScript `src/` it is compiled from,
/// becomes a pattern for exactly those spec modules (Jest names a test by its instance path
/// below the root, `TS/ecs/spin.spec`), and the run only loads the roots holding them. Anything
/// else is passed to Jest as a regex as given, over every root.
pub fn filter(d: &Desired, cwd: &Path, paths: &[String]) -> Result<Filter, String> {
    let all = roots(d)?;
    if paths.is_empty() {
        return Ok(Filter { patterns: vec![], roots: all });
    }
    let root = norm(&std::path::absolute(&d.root).unwrap_or(d.root.clone()));
    let mut patterns = vec![];
    let mut used: Vec<Vec<String>> = vec![];
    let mut raw = false;
    for p in paths {
        let hits = named_specs(d, &root, cwd, p);
        for (path, r) in &hits {
            patterns.push(exact_pattern(path, r));
            if !used.contains(r) {
                used.push((*r).clone());
            }
        }
        if hits.is_empty() {
            // A file or folder that exists but holds no spec the project delivers: say which
            // compiled path to give instead of running a regex that matches nothing.
            let on_disk = cwd.join(p);
            if on_disk.exists() {
                return Err(no_spec_for(d, p, &on_disk));
            }
            raw = true;
            patterns.push(p.clone());
        }
    }
    patterns.sort();
    patterns.dedup();
    used.sort();
    Ok(Filter { patterns, roots: if raw { all } else { used } })
}

/// One spec module, as `gate test --tier engine` runs it: one r-engine job each.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Spec {
    /// Its instance path, `ServerScriptService/common/move/climb-start.spec`: unique, the key.
    pub instance: String,
    /// Its test root, `ServerScriptService/common`.
    pub root: String,
    /// Its Jest path, `common/move/climb-start.spec` (what the output shows; two roots can share one).
    pub file: String,
    /// The built file, relative to the project file's folder (`/` separators), when it has one.
    pub source: Option<String>,
    /// The exact Jest path pattern [`filter`] builds for it, relative to its root.
    pub pattern: String,
    /// The text after a `-- gate-test: studio-only` tag in its compiled source, when it has one
    /// (`Some("")` for a bare tag).
    pub tag: Option<String>,
}

/// The spec files `gate test --tier engine` runs: the same specs [`filter`] selects, one entry
/// each. A path argument that is a spec file or folder selects exactly those; any other is a
/// regex matched here against each spec's Jest path, as Jest matches `testPathPattern`.
pub fn spec_files(d: &Desired, cwd: &Path, paths: &[String]) -> Result<Vec<Spec>, String> {
    roots(d)?;
    let all: Vec<(&Vec<String>, &DInst, &Vec<String>)> = specs(d).filter_map(|(p, i)| root_of(d, p).map(|r| (p, i, r))).collect();
    let spec_of = |path: &Vec<String>, inst: &DInst, r: &Vec<String>| Spec {
        instance: path.join("/"),
        root: r.join("/"),
        file: path[r.len() - 1..].join("/"),
        source: inst.file.as_deref().map(|f| f.strip_prefix(&d.root).unwrap_or(f).to_string_lossy().replace('\\', "/")),
        pattern: exact_pattern(path, r),
        tag: inst.source.as_deref().and_then(crate::engine::studio_only_tag),
    };
    if paths.is_empty() {
        return Ok(all.iter().map(|(p, i, r)| spec_of(p, i, r)).collect());
    }
    let root = norm(&std::path::absolute(&d.root).unwrap_or(d.root.clone()));
    let mut picked: Vec<&Vec<String>> = vec![];
    for p in paths {
        let hits = named_specs(d, &root, cwd, p);
        if hits.is_empty() {
            let on_disk = cwd.join(p);
            if on_disk.exists() {
                return Err(no_spec_for(d, p, &on_disk));
            }
            let re = regex::Regex::new(p).map_err(|e| {
                format!("{p:?} is neither a spec path nor a regex gate can read ({}): give a spec path instead", e.to_string().lines().last().unwrap_or("bad regex").trim())
            })?;
            picked.extend(all.iter().filter(|(path, _, r)| re.is_match(&path[r.len() - 1..].join("/"))).map(|(path, _, _)| *path));
        } else {
            picked.extend(hits.into_iter().map(|(path, _)| path));
        }
    }
    Ok(all.iter().filter(|(p, _, _)| picked.contains(p)).map(|(p, i, r)| spec_of(p, i, r)).collect())
}

// ---------------------------------------------------------------------------------------------
// The result

/// The exit code a finished run means: 0 every test passed, 2 a test or a spec file failed,
/// 1 it couldn't run (an error, or no tests ran at all).
pub fn exit_code(run: &Value) -> i32 {
    if run["error"].is_string() {
        return 1;
    }
    let n = |k: &str| run[k].as_u64().unwrap_or(0);
    if n("numFailed") > 0 || n("numFailedSuites") > 0 {
        return 2;
    }
    if n("numTotal") == 0 {
        return 1;
    }
    0
}

/// HEAD of the git worktree `project` is in, and whether that worktree has changes git doesn't
/// have (so HEAD alone isn't what ran). Taken when a run starts. None outside git or before the
/// first commit.
pub fn head_of(project: &Path) -> Option<(String, bool)> {
    let (top, head) = crate::copies::worktree_of(project.parent().unwrap_or(project));
    let (top, head) = (top?, head?);
    let dirty = std::process::Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(&top)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .is_none_or(|o| !o.stdout.iter().all(u8::is_ascii_whitespace));
    Some((head, dirty))
}

/// After a run that ran specs (exit 0 or 2): records the commit it tested ([`head_of`], taken at
/// the start) on the copies it ran for, as `tested` in `copies.json`: `copy` (`gate test
/// --copy`), else every copy of this worktree made from a project in the project's folder
/// (`copytest::candidates`; none is fine). `partial`: only some specs ran (paths or `-t` given), so
/// the record says so and never takes a whole run's place for the same commit. Returns what `gate test --json` shows as `tested`;
/// None when nothing is recorded (no specs ran, or not in git).
pub fn record_tested(copies: &Copies, project: &Path, copy: Option<&str>, head: Option<(String, bool)>, partial: bool, run: &Value) -> Option<Value> {
    let code = exit_code(run);
    let (commit, dirty) = head.filter(|_| code != 1)?;
    let tested = crate::copies::Tested {
        commit: commit.clone(),
        dirty,
        passed: code == 0,
        at: crate::auth::iso(crate::auth::now()),
        ran_in: if copy.is_some() { "copy" } else { "place" }.into(),
        partial,
    };
    let ids = match copy {
        Some(c) => Ok(vec![c.to_string()]),
        None => copies.load().map(|reg| crate::copytest::candidates(&reg.copies, project, crate::copytest::worktree(project).as_deref())),
    };
    let mut v = json!({"commit": commit, "dirty": dirty, "copies": []});
    if partial {
        v["partial"] = json!(true);
    }
    match ids.and_then(|ids| if ids.is_empty() { Ok(ids) } else { copies.record_tested(&ids, &tested) }) {
        Ok(done) => v["copies"] = json!(done),
        Err(e) => v["error"] = json!(format!("couldn't record the tested commit in copies.json: {e}")),
    }
    Some(v)
}

/// Drops terminal colour codes (Jest's messages carry them).
pub fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\u{1b}' && it.peek() == Some(&'[') {
            it.next();
            for d in it.by_ref() {
                if d.is_ascii_alphabetic() {
                    break;
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

/// The plugin's result as `gate test --json` reports it: counts, every test, and the failures
/// (failed tests and spec files that failed to load) on their own.
pub fn report(result: &Value) -> Value {
    let n = |k: &str| result[k].as_u64().unwrap_or(0);
    let mut tests = vec![];
    let mut failures = vec![];
    let mut suite_errors = vec![];
    for t in result["tests"].as_array().into_iter().flatten() {
        let msgs: Vec<Value> = t["failureMessages"].as_array().into_iter().flatten().filter_map(Value::as_str).map(|m| json!(strip_ansi(m))).collect();
        if t["status"] == "failed" {
            let message = msgs.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("\n");
            failures.push(json!({"file": t["file"], "test": t["name"], "message": message}));
        }
        tests.push(json!({"file": t["file"], "name": t["name"], "status": t["status"], "failureMessages": msgs, "durationMs": t["durationMs"]}));
    }
    for s in result["suites"].as_array().into_iter().flatten() {
        if let Some(m) = s["error"].as_str().filter(|m| !m.is_empty()) {
            suite_errors.push(json!({"file": s["file"], "message": strip_ansi(m)}));
        }
    }
    json!({
        "numPassed": n("numPassed"), "numFailed": n("numFailed"),
        "numSkipped": n("numPending") + n("numTodo"), "numTotal": n("numTotal"),
        "numSuites": n("numSuites"), "numFailedSuites": n("numFailedSuites"),
        "tests": tests, "failures": failures, "suiteErrors": suite_errors,
    })
}

// ---------------------------------------------------------------------------------------------
// Serve: the runs

/// A test run serve holds.
#[derive(Clone, Debug)]
pub struct Run {
    pub id: String,
    /// The nonce the plugin's result must carry.
    pub nonce: String,
    pub state: &'static str,
    pub started: Instant,
    pub boot_ms: Option<u64>,
    pub push_ms: Option<u64>,
    pub run_ms: Option<u64>,
    pub run_started: Option<Instant>,
    /// The plugin's result, as it posted it.
    pub result: Option<Value>,
    pub error: Option<String>,
    pub project: PathBuf,
    pub push: Option<Value>,
    /// While `state` is `waiting`: what for (`memory`, ...) and serve's numbers.
    pub waiting: Option<String>,
    /// The agent's copy a `gate test --copy` run is in (see `copytest`); None: a test place,
    /// whose copy id is the run's own.
    pub copy: Option<String>,
    /// `--copy` only: the JSON body of `GET /gate/test/files`, dropped when the run ends.
    pub files: Option<Arc<String>>,
    /// The edit-mode plugin reported too: run mode has ended.
    pub edit_back: bool,
    /// Said with the result: what `--copy` left out, a test Studio that could be heard.
    pub warnings: Vec<String>,
    /// The last `GET /gate/test?id=` (every gate test CLI polls every 200 ms): a run waiting in
    /// the queue whose CLI stopped asking for `queue_keep` is cancelled.
    pub polled: Instant,
    /// While it waits in the queue: its place (`{position, of, waitingFor, since, ahead}`).
    pub queue: Option<Value>,
    /// Serve refused or gave up starting its Studio (no slot, no memory, others in line): it
    /// ended before any Studio ran (`refused: true` in its JSON, with `error` saying why).
    pub refused: bool,
    /// Run mode said it has its args and starts the tests (`POST /gate/test/started`).
    pub began: bool,
    /// The test Studio was up but the run never started (`notStarted: true` in its JSON): it
    /// couldn't run, which `--tier auto` takes as not run in Studio, never as a test failure.
    pub not_started: bool,
}

impl Run {
    /// A run about to start, with a fresh nonce.
    pub fn new(id: &str, project: &Path) -> Run {
        let mut nonce = [0u8; 12];
        let _ = getrandom::getrandom(&mut nonce);
        Run {
            id: id.to_string(),
            nonce: nonce.iter().map(|b| format!("{b:02x}")).collect(),
            state: "starting",
            started: Instant::now(),
            boot_ms: None,
            push_ms: None,
            run_ms: None,
            run_started: None,
            result: None,
            error: None,
            project: project.to_path_buf(),
            push: None,
            waiting: None,
            copy: None,
            files: None,
            edit_back: false,
            warnings: vec![],
            polled: Instant::now(),
            queue: None,
            refused: false,
            began: false,
            not_started: false,
        }
    }

    pub fn json(&self) -> Value {
        let place = self.copy.as_deref().unwrap_or(&self.id);
        let mut v = json!({
            "id": self.id, "studioName": crate::copies::studio_name(place), "target": format!("copy:{place}"),
            "state": self.state, "project": crate::copies::display_path(&self.project),
            "bootMs": self.boot_ms, "pushMs": self.push_ms, "runMs": self.run_ms,
            "ms": self.started.elapsed().as_millis() as u64, "error": self.error, "warnings": self.warnings,
        });
        if let Some(w) = &self.waiting {
            v["waiting"] = json!(w);
        }
        if let Some(q) = &self.queue {
            v["queue"] = q.clone();
        }
        if self.refused {
            v["refused"] = json!(true);
        }
        if self.not_started {
            v["notStarted"] = json!(true);
        }
        if self.copy.is_some() {
            v["copy"] = json!(self.copy);
        }
        if let Some(p) = &self.push {
            v["push"] = p.clone();
        }
        if let Some(r) = &self.result {
            if let (Some(o), Value::Object(rep)) = (v.as_object_mut(), report(r)) {
                o.extend(rep);
            }
        }
        v
    }
}

/// Every test run of this serve (finished ones stay readable).
#[derive(Default)]
pub struct Runs {
    runs: Mutex<BTreeMap<String, Run>>,
    /// The next test id number: ids are never reused within a serve, so a finished run stays
    /// readable under its own id.
    next: Mutex<u64>,
    /// The last `gate test --copy` run's number.
    copy_runs: std::sync::atomic::AtomicU64,
}

/// A request to start a run (`POST /gate/test`).
#[derive(Clone, Debug)]
pub struct Request {
    pub project: PathBuf,
    /// Test roots as `Service/child/...`.
    pub roots: Vec<String>,
    pub jest_path: String,
    pub patterns: Vec<String>,
    pub name_pattern: Option<String>,
    pub timeout: Duration,
    /// Wait for a Studio slot instead of failing at once.
    pub wait: bool,
    /// `gate test --sound`: the test Studio starts from Studio's normal folder, not muted.
    pub sound: bool,
    /// `gate test --force`: start the test Studio even while Studio is known to be signed out.
    pub force: bool,
    /// Who asked (`requester`; None from an older CLI).
    pub by: Option<crate::requester::Requester>,
}

impl Request {
    pub fn parse(body: &[u8]) -> Result<Request, String> {
        let v: Value = serde_json::from_slice(body).map_err(|e| format!("bad test request: {e}"))?;
        let strings = |k: &str| -> Vec<String> { v[k].as_array().into_iter().flatten().filter_map(Value::as_str).map(String::from).collect() };
        let project = v["project"].as_str().filter(|p| !p.is_empty()).ok_or("the test request names no project file")?;
        let roots = strings("roots");
        if roots.is_empty() {
            return Err("the test request names no test roots (update the gate CLI)".into());
        }
        Ok(Request {
            project: PathBuf::from(project),
            roots,
            jest_path: v["jestPath"].as_str().ok_or("the test request names no jestPath (update the gate CLI)")?.to_string(),
            patterns: strings("testPathPattern"),
            name_pattern: v["testNamePattern"].as_str().filter(|s| !s.is_empty()).map(String::from),
            timeout: Duration::from_secs(v["timeoutSecs"].as_u64().unwrap_or(DEFAULT_TIMEOUT.as_secs()).max(1)),
            wait: v["wait"].as_bool().unwrap_or(false),
            sound: v["sound"].as_bool().unwrap_or(false),
            force: v["force"].as_bool().unwrap_or(false),
            by: crate::requester::Requester::of(&v),
        })
    }
}

impl Runs {
    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Run>> {
        self.runs.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The run's JSON (`GET /gate/test?id=`), noting that its CLI still asks (`Run::polled`).
    pub fn get(&self, id: &str) -> Option<Value> {
        self.lock().get_mut(id).map(|r| {
            r.polled = Instant::now();
            r.json()
        })
    }

    /// How long ago the run's CLI last asked for it.
    pub fn since_polled(&self, id: &str) -> Option<Duration> {
        self.lock().get(id).map(|r| r.polled.elapsed())
    }

    /// Registers a run, dropping the oldest finished ones (their ids are never handed out again).
    pub(crate) fn insert(&self, run: Run) {
        let mut all = self.lock();
        all.insert(run.id.clone(), run);
        let mut done: Vec<(Instant, String)> = all.values().filter(|r| r.state == "done").map(|r| (r.started, r.id.clone())).collect();
        if done.len() > KEEP_RUNS {
            done.sort();
            for (_, old) in &done[..done.len() - KEEP_RUNS] {
                all.remove(old);
            }
        }
    }

    /// The id of the next `gate test --copy` run: `run-<n>`. It names the run, never a copy.
    pub(crate) fn next_copy_run(&self) -> String {
        format!("run-{}", self.copy_runs.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1)
    }

    /// `GET /gate/test/files?id=&nonce=`: the modules of a `--copy` run still waiting for its
    /// result, for the plugin whose op carried the nonce.
    pub fn files(&self, id: &str, nonce: &str) -> Result<Arc<String>, (u16, Value)> {
        match self.lock().get(id) {
            None => Err((404, json!({"error": format!("no test run {id}")}))),
            Some(r) if r.nonce != nonce => Err((409, json!({"error": "these files belong to another run"}))),
            Some(Run { result: None, files: Some(f), .. }) => Ok(f.clone()),
            Some(_) => Err((409, json!({"error": format!("test run {id} is over")}))),
        }
    }

    /// Whether run mode said it began the run.
    pub(crate) fn began(&self, id: &str) -> bool {
        self.lock().get(id).is_some_and(|r| r.began)
    }

    /// `POST /gate/test/started` from a run-mode plugin: `{id, nonce}`, it has its args.
    pub fn post_started(&self, body: &[u8]) -> (u16, Value) {
        let Ok(v) = serde_json::from_slice::<Value>(body) else { return (400, json!({"error": "bad request"})) };
        let id = v["id"].as_str().unwrap_or("");
        let mut runs = self.lock();
        let Some(r) = runs.get_mut(id) else { return (404, json!({"error": format!("no test run {id}")})) };
        if v["nonce"].as_str() != Some(r.nonce.as_str()) {
            return (409, json!({"error": "this run is another's"}));
        }
        r.began = true;
        (200, json!({"ok": true}))
    }

    /// Whether the edit-mode plugin said the run's run mode ended.
    pub(crate) fn edit_back(&self, id: &str) -> bool {
        self.lock().get(id).is_some_and(|r| r.edit_back)
    }

    /// Ends run `id` with what its thread came to; the event line, and whether it is a warning.
    pub(crate) fn finish(&self, id: &str, outcome: Result<(), String>) -> Option<(bool, String)> {
        let mut line = None;
        self.update(id, |r| {
            if let Err(e) = outcome {
                r.error.get_or_insert(e);
            }
            if r.result.is_none() && r.error.is_none() {
                r.error = Some("the test run ended without a result".into());
            }
            r.state = "done";
            r.files = None;
            line = Some(match (&r.error, &r.result) {
                (Some(e), _) => (true, format!("gate test {id}: {}", e.lines().next().unwrap_or(""))),
                (None, Some(res)) => {
                    let n = |k: &str| res[k].as_u64().unwrap_or(0);
                    let failed = n("numFailed") + n("numFailedSuites");
                    (failed > 0, format!("gate test {id}: {} passed, {} failed, {} suites", n("numPassed"), n("numFailed"), n("numSuites")))
                }
                (None, None) => (true, format!("gate test {id}: no result")),
            });
        });
        line
    }

    pub(crate) fn update(&self, id: &str, f: impl FnOnce(&mut Run)) {
        if let Some(r) = self.lock().get_mut(id) {
            f(r);
        }
    }

    pub(crate) fn result_of(&self, id: &str) -> Option<Value> {
        self.lock().get(id).and_then(|r| r.result.clone())
    }

    /// `POST /gate/test/result` from a plugin: `{id, nonce, result}`. The first result wins.
    pub fn post_result(&self, body: &[u8]) -> (u16, Value) {
        let Ok(v) = serde_json::from_slice::<Value>(body) else { return (400, json!({"error": "bad result"})) };
        let id = v["id"].as_str().unwrap_or("");
        let mut runs = self.lock();
        let Some(r) = runs.get_mut(id) else { return (404, json!({"error": format!("no test run {id}")})) };
        if v["nonce"].as_str() != Some(r.nonce.as_str()) {
            return (409, json!({"error": "this result belongs to another run"}));
        }
        if v["via"] == "edit" {
            r.edit_back = true;
        }
        // run mode posts a result only once it has its args: it began, even if its started post
        // (sent beside Jest) hasn't arrived yet
        if v["via"] == "run" && v["result"]["notStarted"] != true {
            r.began = true;
        }
        if r.result.is_some() || r.state == "done" {
            return (200, json!({"ok": true, "duplicate": true}));
        }
        r.result = Some(v["result"].clone());
        (200, json!({"ok": true}))
    }
}

/// `test-<n>`: the first free one from `from` on.
fn new_test_id(copies: &Copies, reg: &crate::copies::Registry, from: u64) -> String {
    (from.max(1)..).map(|n| format!("test-{n}")).find(|id| reg.get(id).is_none() && !copies.dir(id).exists()).unwrap()
}

/// The `n` of `test-<n>`.
fn id_number(id: &str) -> u64 {
    id.strip_prefix("test-").and_then(|n| n.parse().ok()).unwrap_or(0)
}

/// Makes and registers a test copy of the template, as `test-<n>` with `n >= from`.
pub fn create_copy(copies: &Copies, project: &Path, from: u64) -> Result<CopyEntry, String> {
    copies.update(|reg| {
        let id = new_test_id(copies, reg, from);
        let marked = crate::rbxl::set_marker(TEMPLATE, &crate::rbxl::Marker { id: id.clone(), source_place: 0 })?;
        let file = copies.file(&id);
        if let Err(e) = crate::copies::write_atomic(&file, &marked) {
            let _ = std::fs::remove_dir_all(copies.dir(&id));
            return Err(e);
        }
        let mut extra = Map::new();
        extra.insert("kind".into(), json!(KIND));
        let entry = CopyEntry {
            id,
            file,
            source_place: 0,
            version: None,
            base: "test-template".into(),
            worktree: None,
            commit: None,
            project: Some(project.to_path_buf()),
            created: crate::auth::iso(crate::auth::now()),
            refreshed: None,
            state: CopyState::Down,
            pid: None,
            tested: None,
            base_saved: None,
            studio: None,
            made_by: None,
            extra,
        };
        reg.copies.push(entry.clone());
        Ok(entry)
    })
}

/// Whether a registered copy is a one-shot test place.
pub fn is_test(c: &CopyEntry) -> bool {
    c.extra.get("kind").and_then(Value::as_str) == Some(KIND)
}

/// How often a run's end tries to delete its test place: a Studio just killed can hold the file
/// a moment longer (Windows refuses the delete while it does), 250 ms apart.
const REMOVE_TRIES: u32 = 40;

/// Deletes a test place whose Studio is stopped, with the lock file a killed Studio leaves,
/// trying again while Windows still holds the file. Never anything but a test place.
pub fn remove_test_copy(copies: &Copies, id: &str, tries: u32) -> Result<(), String> {
    if !crate::copies::is_test_id(id) {
        return Err(format!("{id} isn't a gate test place"));
    }
    let mut last = String::new();
    for i in 0..tries.max(1) {
        match copies.get(id) {
            Ok(Some(c)) if is_test(&c) => {
                let _ = std::fs::remove_file(c.lock_file());
            }
            Ok(Some(_)) => return Err(format!("{id} isn't a gate test place")),
            Ok(None) => return Ok(()),
            // the registry unreadable for a moment: the remove below says why if it stays so
            Err(_) => {}
        }
        match copies.remove(id) {
            Ok(_) | Err(crate::copies::RemoveError::NotFound(_)) => return Ok(()),
            Err(e) => last = e.to_string(),
        }
        if i + 1 < tries {
            std::thread::sleep(Duration::from_millis(250));
        }
    }
    Err(last)
}

/// Serve start (after the orphan sweep killed their Studios): test copies a dead serve left
/// behind are removed, with the lock file a killed Studio leaves.
pub fn remove_stale(copies: &Copies) -> Vec<String> {
    let Ok(reg) = copies.load() else { return vec![] };
    reg.copies.iter().filter(|c| is_test(c)).filter(|c| remove_test_copy(copies, &c.id, 4).is_ok()).map(|c| c.id.clone()).collect()
}

/// Finished runs kept readable.
const KEEP_RUNS: usize = 32;

/// `POST /gate/test`: makes the test copy, registers the run and starts it on its own thread.
pub fn start(gate: &Arc<Mutex<Gate>>, body: &[u8]) -> (u16, Value) {
    let req = match Request::parse(body) {
        Ok(r) => r,
        Err(e) => return (400, json!({"error": e})),
    };
    let (studios, runs, elsewhere) = {
        let g = gate.lock().unwrap();
        (g.studios.clone(), g.tests.clone(), g.copies_elsewhere.clone())
    };
    let Some(st) = studios else {
        let why = elsewhere.unwrap_or_else(|| "this gate serve runs no copies".into());
        return (409, json!({"error": format!("gate test needs the gate serve that runs copies: {why}")}));
    };
    if !req.project.is_file() {
        return (400, json!({"error": format!("project file {} doesn't exist", req.project.display())}));
    }
    // Ids are never reused within a serve: a finished run stays readable under its id.
    let entry = {
        let mut next = runs.next.lock().unwrap_or_else(|e| e.into_inner());
        match st.new_test_place(|| create_copy(&st.copies, &req.project, *next)) {
            Ok(e) => {
                *next = id_number(&e.id) + 1;
                e
            }
            Err(e) => return (500, json!({"error": format!("couldn't make the test place: {e}")})),
        }
    };
    let id = entry.id.clone();
    let run = Run::new(&id, &req.project);
    let reply = run.json();
    st.events.info(format!("gate test {id} started ({})", project_name(&req.project)));
    runs.insert(run);
    let gate = gate.clone();
    std::thread::spawn(move || {
        // A panic in the run still ends it (the Studio killed, the run `done`), never a run
        // that hangs until the CLI's own deadline with a Studio still held.
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drive(&gate, &st, &runs, &id, &req)))
            .unwrap_or_else(|_| Err("gate serve hit an internal error during the test run (see serve's output); run gate test again".into()));
        // Every path ends here: Studio killed, copy and session gone.
        say_audible(&st, &runs, &id);
        st.down(&id);
        if let Err(e) = remove_test_copy(&st.copies, &id, REMOVE_TRIES) {
            eprintln!("gate: test {id}: couldn't remove its copy: {e} (gate copy prune removes it later)");
        }
        gate.lock().unwrap_or_else(|e| e.into_inner()).forget_copy(&id);
        st.test_run(&id, false);
        match runs.finish(&id, outcome) {
            Some((true, l)) => st.events.warn(l),
            Some((false, l)) => st.events.info(l),
            None => {}
        }
    });
    (200, reply)
}

fn wait_for(timeout: Duration, mut f: impl FnMut() -> Option<Result<(), String>>) -> Option<Result<(), String>> {
    let t = Instant::now();
    loop {
        if let Some(r) = f() {
            return Some(r);
        }
        if t.elapsed() >= timeout {
            return None;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Why copy `id`'s Studio was last stopped, when serve knows.
pub(crate) fn last_kill(st: &Studios, id: &str) -> Option<String> {
    let (_, list) = st.list();
    list["copies"].as_array().into_iter().flatten().find(|c| c["id"] == id).and_then(|c| c["lastKill"].as_str().map(String::from))
}

/// `<folder>/<file>` of a project, for the event log.
pub(crate) fn project_name(p: &Path) -> String {
    match (p.parent().and_then(Path::file_name), p.file_name()) {
        (Some(d), Some(f)) => format!("{}/{}", d.to_string_lossy(), f.to_string_lossy()),
        _ => p.display().to_string(),
    }
}

/// The `test` outbox op of a run.
pub(crate) fn op(req: &Request, run: &Run) -> Value {
    json!({
        "id": run.id, "nonce": run.nonce, "roots": req.roots, "jestPath": req.jest_path,
        "testPathPattern": req.patterns, "testNamePattern": req.name_pattern,
        "timeoutSecs": req.timeout.as_secs(),
    })
}

/// Why a held test Studio went away, for the error.
fn gone(st: &Studios, id: &str) -> String {
    match last_kill(st, id) {
        Some(k) => format!("the test Studio stopped: {k}"),
        None => "the test Studio stopped before the run finished".into(),
    }
}

/// Puts into the run's warnings that its test Studio can be heard, while it can (`--sound`, or
/// Windows wouldn't mute it).
fn say_audible(st: &Studios, runs: &Runs, id: &str) {
    if let Some(w) = st.audible(id) {
        runs.update(id, |r| {
            if !r.warnings.contains(&w) {
                r.warnings.push(w);
            }
        });
    }
}

/// The longest `gate test --wait` waits in serve's queue (10 minutes, as before the queue).
const WAIT_LIMIT: Duration = Duration::from_secs(600);

/// One run, start to result. Err is what went wrong (exit 1).
fn drive(gate: &Arc<Mutex<Gate>>, st: &Studios, runs: &Runs, id: &str, req: &Request) -> Result<(), String> {
    // 1. Studio, waiting in serve's queue when asked (the CLI's polls keep its place: a CLI that
    //    stops asking for `queue_keep` cancels it), else judged behind everyone in line
    if req.wait {
        // at most WAIT_LIMIT in line, as before the queue
        let asked = Instant::now();
        let over = std::cell::Cell::new(false);
        let alive = || {
            if asked.elapsed() >= WAIT_LIMIT {
                over.set(true);
                return false;
            }
            runs.since_polled(id).is_none_or(|d| d < st.cfg.queue_keep)
        };
        let on_wait = |v: &Value| {
            let what = format!("waiting for {}: {}", v["waitingFor"].as_str().unwrap_or("memory"), v["error"].as_str().unwrap_or("?"));
            let place = v["queue"].clone();
            runs.update(id, |r| {
                r.state = "waiting";
                r.waiting = Some(what);
                r.queue = Some(place);
            });
        };
        let (code, v) = st.up_in_line(id, req.sound, req.force, req.by.clone(), &alive, &on_wait);
        runs.update(id, |r| {
            r.waiting = None;
            r.queue = None;
        });
        if code != 200 {
            runs.update(id, |r| r.refused = true);
            let msg = v["error"].as_str().unwrap_or("couldn't start the test Studio").to_string();
            if v["cancelled"] == true && over.get() {
                return Err(format!("waited {} s in line for {} and gave up; nothing ran. Run gate test --wait again later, or free a copy (gate studio down <id>)", WAIT_LIMIT.as_secs(), v["waitingFor"].as_str().unwrap_or("a Studio")));
            }
            if v["cancelled"] == true {
                return Err(format!("the gate test CLI stopped asking while the run waited for {}; nothing ran", v["waitingFor"].as_str().unwrap_or("a Studio")));
            }
            return Err(msg);
        }
        say_audible(st, runs, id);
    }
    let slot_wait = Instant::now();
    if !req.wait {
        loop {
            let (code, v) = st.up_as(id, req.sound, req.force, req.by.as_ref());
            if code == 200 {
                say_audible(st, runs, id);
                break;
            }
            let msg = v["error"].as_str().unwrap_or("couldn't start the test Studio").to_string();
            let turn = v["waitingFor"] == crate::runner::SIGN_IN && slot_wait.elapsed() < crate::runner::SIGN_IN_WAIT;
            if v["retry"] == true && turn {
                let what = format!("waiting for {}: {msg}", v["waitingFor"].as_str().unwrap_or("memory"));
                runs.update(id, |r| {
                    r.state = "waiting";
                    r.waiting = Some(what);
                });
                std::thread::sleep(Duration::from_secs(2));
                continue;
            }
            runs.update(id, |r| {
                r.waiting = None;
                r.refused = true;
            });
            return Err(msg);
        }
    }
    runs.update(id, |r| {
        r.state = "booting";
        r.waiting = None;
    });
    let booted = Instant::now();
    let target = crate::server::Target::Copy(id.to_string());
    // 2. the plugin begins and finishes its first upload (the watchdog's boot timeout kills a
    //    Studio whose plugin never begins: two starts at most, each up to the hard limit, and a new
    //    Studio folder of gate's own in between when that was broken)
    let boot_wait = st.cfg.boot_wait();
    let up = wait_for(boot_wait, || {
        if st.hold(id) == crate::studios::Hold::NotHeld {
            return Some(Err(gone(st, id)));
        }
        let g = gate.lock().unwrap();
        match g.sessions.get(&target) {
            Some(s) if s.initial_done => Some(if s.features.iter().any(|f| f == FEATURE) {
                Ok(())
            } else {
                Err("the Gate plugin in the test Studio can't run tests (it is older than this gate). Run gate plugin install; copy Studios load it at their next start".into())
            }),
            _ => None,
        }
    });
    match up {
        Some(r) => r?,
        None => return Err(format!("the test Studio's Gate plugin didn't connect within {} s", boot_wait.as_secs())),
    }
    runs.update(id, |r| {
        r.boot_ms = Some(booted.elapsed().as_millis() as u64);
        r.state = "pushing";
    });
    // 3. the project, with the test changes
    let pushed = Instant::now();
    let body = json!({"project": req.project.to_string_lossy(), "copy": id}).to_string();
    let report = loop {
        let (code, v) = crate::server::push(gate, body.as_bytes());
        if code == 409 && v["retry"] == true && pushed.elapsed() < Duration::from_secs(120) {
            std::thread::sleep(Duration::from_millis(250));
            continue;
        }
        if code != 200 {
            return Err(format!("couldn't push the project into the test place: {}", v["error"].as_str().unwrap_or("?")));
        }
        break v;
    };
    let job = report["job"].as_u64();
    let mut report = report;
    if let Some(job) = job {
        let done = wait_for(crate::patience(PUSH_WAIT), || {
            if st.hold(id) == crate::studios::Hold::NotHeld {
                return Some(Err(gone(st, id)));
            }
            let r = gate.lock().unwrap().job_report(job)?;
            match r["state"].as_str() {
                Some("done") | Some("failed") => {
                    report = r;
                    Some(Ok(()))
                }
                _ => None,
            }
        });
        match done {
            Some(r) => r?,
            None => return Err(format!("the test Studio didn't apply the push within {} s", crate::patience(PUSH_WAIT).as_secs())),
        }
    }
    let failed = report["failed"].as_array().map_or(0, Vec::len) + report["refused"].as_array().map_or(0, Vec::len);
    runs.update(id, |r| {
        r.push_ms = Some(pushed.elapsed().as_millis() as u64);
        r.push = Some(json!({"job": report["job"], "ops": report["ops"], "applied": report["applied"], "failed": report["failed"], "refused": report["refused"]}));
    });
    if let Some(e) = report["error"].as_str() {
        return Err(format!("the push into the test place failed: {e}"));
    }
    if failed > 0 {
        return Err(format!("{failed} scripts of the project didn't go into the test place (see push.failed / push.refused)"));
    }
    // 4. run
    let op = runs.lock().get(id).map(|r| op(req, r)).unwrap_or_default();
    // a plugin that says when run mode began must say so within the start limit
    let says_start = gate.lock().unwrap().sessions.get(&target).is_some_and(|s| s.features.iter().any(|f| f == FEATURE_START));
    gate.lock().unwrap().queue_test(id, op);
    let ran = Instant::now();
    runs.update(id, |r| {
        r.state = "running";
        r.run_started = Some(ran);
    });
    // the start: the plugin takes the op, run mode begins; past the limit (waiting while the CPU
    // is busy, as Studio is slow then, up to START_MAX limits) the run ends now rather than at
    // --timeout
    let limit = crate::patience(st.cfg.test_start);
    let mut taken: Option<Instant> = None;
    let out = wait_for(req.timeout, || {
        if runs.result_of(id).is_some() {
            return Some(Ok(()));
        }
        if st.hold(id) == crate::studios::Hold::NotHeld {
            return Some(Err(gone(st, id)));
        }
        if taken.is_none() && !gate.lock().unwrap().test_queued(id) {
            taken = Some(Instant::now());
        }
        let late = match taken {
            None if ran.elapsed() > limit => Some((ran.elapsed(), "its Gate plugin didn't take the test run")),
            Some(t) if says_start && t.elapsed() > limit && !runs.began(id) => Some((t.elapsed(), "run mode didn't begin")),
            _ => None,
        };
        match late {
            Some((waited, what)) if waited > limit * START_MAX || !st.cpu_busy() => Some(Err(not_started(runs, id, &format!("{what} in {} s", waited.as_secs())))),
            _ => None,
        }
    });
    runs.update(id, |r| r.run_ms = Some(ran.elapsed().as_millis() as u64));
    match out {
        Some(r) => r?,
        None => return Err(format!("the tests didn't finish within {} s (--timeout); gate stopped the test Studio", req.timeout.as_secs())),
    }
    let result = runs.result_of(id).unwrap_or_default();
    if let Some(e) = result["error"].as_str() {
        // run mode that never said it began didn't run Jest, whatever ended it; once it said so,
        // an error is Jest's, even one the edit side marks notStarted (ExecuteRunModeAsync failed)
        if !runs.began(id) && (result["notStarted"] == true || says_start) {
            return Err(not_started(runs, id, e));
        }
        return Err(format!("the test place couldn't run Jest: {e}"));
    }
    Ok(())
}

/// A busy CPU stretches the start limit (`Config.test_start`) at most this many times.
const START_MAX: u32 = 3;

/// Marks run `id` as not started (`notStarted`): the error that says so.
fn not_started(runs: &Runs, id: &str, why: &str) -> String {
    runs.update(id, |r| r.not_started = true);
    format!("the test Studio didn't start the run ({why}); nothing ran. Run gate test again: a busy PC can hold a Studio's start back (gate copy list shows what runs)")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_run_begins_on_started_or_a_run_mode_result() {
        let runs = Runs::default();
        for (id, route) in [("run-1", "started"), ("run-2", "result")] {
            let mut run = Run::new(id, Path::new("test.project.json"));
            run.copy = Some("a".into());
            let mut post = json!({"id": id, "nonce": run.nonce});
            runs.insert(run);
            assert!(!runs.began(id));
            let response = if route == "started" {
                runs.post_started(post.to_string().as_bytes())
            } else {
                post["via"] = json!("run");
                post["result"] = json!({"error": "Jest failed"});
                runs.post_result(post.to_string().as_bytes())
            };
            assert_eq!(response.0, 200, "{response:?}");
            assert!(runs.began(id), "{route}");
        }
    }

    fn desired(root: &Path, insts: &[(&str, &str, Option<&str>, Option<&str>)], mounts: &[&str]) -> Desired {
        let mut d = Desired { name: "t".into(), root: root.to_path_buf(), ..Default::default() };
        for (path, class, src, file) in insts {
            let p: Vec<String> = path.split('/').map(String::from).collect();
            d.insts.insert(p, DInst { class: (*class).into(), source: src.map(String::from), file: file.map(|f| root.join(f)), ..Default::default() });
        }
        d.mounts = mounts.iter().map(|m| m.split('/').map(String::from).collect()).collect();
        d
    }

    fn sample(root: &Path) -> Desired {
        desired(
            root,
            &[
                ("ReplicatedStorage/TS", "Folder", None, None),
                ("ReplicatedStorage/TS/ecs", "Folder", None, None),
                ("ReplicatedStorage/TS/ecs/spin.spec", "ModuleScript", Some("x"), Some("out/shared/ecs/spin.spec.luau")),
                ("ReplicatedStorage/TS/ecs/spin", "ModuleScript", Some("x"), Some("out/shared/ecs/spin.luau")),
                ("ServerScriptService/TS/data/utils.spec", "ModuleScript", Some("x"), Some("out/server/data/utils.spec.luau")),
                ("ReplicatedStorage/rbxts_include/RuntimeLib", "ModuleScript", Some("local x\n\t\tif _G[module] then\n\t\t\terror()\n"), Some("include/RuntimeLib.lua")),
                ("ReplicatedStorage/rbxts_include/node_modules/@rbxts/jest/src", "ModuleScript", Some("j"), None),
                ("ReplicatedStorage/rbxts_include/node_modules/@rbxts/x/a.spec", "ModuleScript", Some("j"), None),
            ],
            &["ReplicatedStorage/TS", "ServerScriptService/TS", "ReplicatedStorage/rbxts_include", "ReplicatedStorage/rbxts_include/node_modules/@rbxts"],
        )
    }

    fn v(s: &str) -> Vec<String> {
        s.split('/').map(String::from).collect()
    }

    #[test]
    fn roots_are_the_mounts_holding_specs_outside_packages() {
        let d = sample(Path::new("C:/p"));
        assert_eq!(roots(&d).unwrap(), vec![v("ReplicatedStorage/TS"), v("ServerScriptService/TS")]);
        let empty = desired(Path::new("C:/p"), &[("ReplicatedStorage/TS/a", "ModuleScript", Some("x"), None)], &["ReplicatedStorage/TS"]);
        assert!(roots(&empty).unwrap_err().contains("no spec modules"));
    }

    #[test]
    fn prepare_patches_runtime_and_adds_configs_once() {
        let mut d = sample(Path::new("C:/p"));
        d.insts.insert(v("ServerScriptService/TS/jest.config"), DInst { class: "ModuleScript".into(), source: Some("return {mine=true}".into()), file: None, ..Default::default() });
        prepare(&mut d).unwrap();
        let rt = d.insts[&v("ReplicatedStorage/rbxts_include/RuntimeLib")].source.clone().unwrap();
        assert_eq!(rt, "local x\n\t\tif false then -- roblox-ts#3011: Jest sandboxes re-register\n\t\t\terror()\n");
        assert_eq!(d.insts[&v("ReplicatedStorage/TS/jest.config")].source.as_deref(), Some(JEST_CONFIG_SOURCE));
        // a project's own config is kept
        assert_eq!(d.insts[&v("ServerScriptService/TS/jest.config")].source.as_deref(), Some("return {mine=true}"));
        // already patched (jest-roblox's .jest-roblox/include): left alone
        let before = d.insts.clone();
        prepare(&mut d).unwrap();
        assert_eq!(d.insts, before);
    }

    #[test]
    fn a_changed_runtime_lib_is_refused() {
        let mut d = sample(Path::new("C:/p"));
        d.insts.get_mut(&v("ReplicatedStorage/rbxts_include/RuntimeLib")).unwrap().source = Some("if _G[module] ~= nil then\n".into());
        let e = prepare(&mut d).unwrap_err();
        assert!(e.contains("RuntimeLib changed") && e.contains("roblox-ts#3011") && e.contains("RuntimeLib.lua"), "{e}");
        // a project without roblox-ts has nothing to patch
        let mut plain = desired(Path::new("C:/p"), &[("ReplicatedStorage/T/a.spec", "ModuleScript", Some("x"), None)], &["ReplicatedStorage/T"]);
        assert_eq!(patch_runtime(&mut plain).unwrap(), 0);
    }

    #[test]
    fn jest_is_found_in_the_packages() {
        let d = sample(Path::new("Z:/no/such/dir"));
        assert_eq!(jest_path(&d).unwrap(), "ReplicatedStorage/rbxts_include/node_modules/@rbxts/jest/src");
        let none = desired(Path::new("Z:/no/such/dir"), &[], &[]);
        assert!(jest_path(&none).unwrap_err().contains("@rbxts/jest"));
    }

    #[test]
    fn paths_become_patterns_for_their_specs() {
        let root = Path::new("C:/p");
        let d = sample(root);
        // a TypeScript source file, from the project folder
        let f = filter(&d, root, &["src/shared/ecs/spin.spec.ts".into()]).unwrap();
        assert_eq!(f, Filter { patterns: vec![r"(^|/)TS/ecs/spin\.spec$".into()], roots: vec![v("ReplicatedStorage/TS")] });
        // a folder, from a subfolder, and an out file
        let f = filter(&d, &root.join("src"), &["shared".into(), "../out/server/data/utils.spec.luau".into()]).unwrap();
        assert_eq!(f.roots, vec![v("ReplicatedStorage/TS"), v("ServerScriptService/TS")]);
        assert_eq!(f.patterns.len(), 2);
        // anything else is Jest's regex, over every root
        let f = filter(&d, root, &["spin".into()]).unwrap();
        assert_eq!(f, Filter { patterns: vec!["spin".into()], roots: vec![v("ReplicatedStorage/TS"), v("ServerScriptService/TS")] });
        assert_eq!(filter(&d, root, &[]).unwrap().patterns, Vec::<String>::new());
    }

    /// roblox-ts-multiplace-template: `places/game/src` compiles to `places/game/out/game/src`,
    /// the shared `places/common/src` to `places/game/out/common/src`; paths are given from the
    /// repo root.
    #[test]
    fn multi_place_src_paths_find_their_specs() {
        let root = Path::new("C:/r/places/game");
        let d = desired(
            root,
            &[
                ("ReplicatedStorage/TS/ecs/spin.spec", "ModuleScript", Some("x"), Some("out/game/src/shared/ecs/spin.spec.luau")),
                ("ReplicatedStorage/common/util.spec", "ModuleScript", Some("x"), Some("out/common/src/shared/util.spec.luau")),
            ],
            &["ReplicatedStorage/TS", "ReplicatedStorage/common"],
        );
        let repo = Path::new("C:/r");
        let f = filter(&d, repo, &["places/game/src/shared/ecs/spin.spec.ts".into()]).unwrap();
        assert_eq!(f, Filter { patterns: vec![r"(^|/)TS/ecs/spin\.spec$".into()], roots: vec![v("ReplicatedStorage/TS")] });
        let f = filter(&d, repo, &["places/common/src".into()]).unwrap();
        assert_eq!(f, Filter { patterns: vec![r"(^|/)common/util\.spec$".into()], roots: vec![v("ReplicatedStorage/common")] });
        // the compiled path still works
        let f = filter(&d, repo, &["places/game/out/game/src/shared/ecs/spin.spec.luau".into()]).unwrap();
        assert_eq!(f.roots, vec![v("ReplicatedStorage/TS")]);
    }

    /// The template layout on disk: tsconfig.build.json's rootDirs decide the out path, so a
    /// place whose folder isn't named like its out folder still maps; a path on disk that maps
    /// to no spec says which compiled path to give.
    #[test]
    fn tsconfig_maps_src_to_out_and_unmapped_paths_say_what_to_give() {
        let repo = std::env::temp_dir().join(format!("gate-tsmap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&repo);
        let game = repo.join("places/arena");
        for d in ["places/arena/src/shared/ecs", "places/common/src/shared", "places/arena/notes"] {
            std::fs::create_dir_all(repo.join(d)).unwrap();
        }
        std::fs::write(game.join("src/shared/ecs/spin.spec.ts"), "").unwrap();
        std::fs::write(repo.join("places/common/src/shared/util.spec.ts"), "").unwrap();
        std::fs::write(game.join("notes/spin.spec.ts"), "").unwrap();
        std::fs::write(game.join("tsconfig.json"), "{
 // comment
 \"compilerOptions\": {\"outDir\": \"build\",},
}
").unwrap();
        std::fs::write(game.join("tsconfig.build.json"), r#"{"extends": "./tsconfig.json", "compilerOptions": {"rootDirs": ["src", "../common/src"]}}"#).unwrap();
        let d = desired(
            &game,
            &[
                ("ReplicatedStorage/TS/ecs/spin.spec", "ModuleScript", Some("x"), Some("build/arena/src/shared/ecs/spin.spec.luau")),
                ("ReplicatedStorage/common/util.spec", "ModuleScript", Some("x"), Some("build/common/src/shared/util.spec.luau")),
            ],
            &["ReplicatedStorage/TS", "ReplicatedStorage/common"],
        );
        // from the place folder and from the repo root
        let f = filter(&d, &game, &["src/shared/ecs/spin.spec.ts".into()]).unwrap();
        assert_eq!(f, Filter { patterns: vec![r"(^|/)TS/ecs/spin\.spec$".into()], roots: vec![v("ReplicatedStorage/TS")] });
        let f = filter(&d, &repo, &["places/common/src/shared/util.spec.ts".into()]).unwrap();
        assert_eq!(f.roots, vec![v("ReplicatedStorage/common")]);
        // a file on disk that isn't compiled into the project: an error naming the path to give
        let e = filter(&d, &game, &["notes/spin.spec.ts".into()]).unwrap_err();
        assert!(e.contains("maps to no spec module") && e.contains("build/arena/src/shared/ecs/spin.spec.luau"), "{e}");
        // a regex is still a regex
        assert_eq!(filter(&d, &game, &["spin".into()]).unwrap().patterns, vec!["spin".to_string()]);
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn spec_files_lists_each_spec_for_paths_folders_and_regexes() {
        let root = Path::new("C:/p");
        let mut d = sample(root);
        d.insts.get_mut(&v("ServerScriptService/TS/data/utils.spec")).unwrap().source = Some("-- Compiled\n-- gate-test: studio-only (physics)\nreturn nil\n".into());
        let all = spec_files(&d, root, &[]).unwrap();
        assert_eq!(all.len(), 2, "{all:?}");
        let spin = &all[0];
        assert_eq!(spin.instance, "ReplicatedStorage/TS/ecs/spin.spec");
        assert_eq!(spin.root, "ReplicatedStorage/TS");
        assert_eq!(spin.file, "TS/ecs/spin.spec");
        assert_eq!(spin.source.as_deref(), Some("out/shared/ecs/spin.spec.luau"));
        assert_eq!(spin.pattern, r"(^|/)TS/ecs/spin\.spec$");
        assert_eq!(spin.tag, None);
        assert_eq!(all[1].tag.as_deref(), Some("physics"));
        // the same pattern filter builds for that path
        let f = filter(&d, root, &["src/shared/ecs/spin.spec.ts".into()]).unwrap();
        let one = spec_files(&d, root, &["src/shared/ecs/spin.spec.ts".into()]).unwrap();
        assert_eq!(vec![one[0].pattern.clone()], f.patterns);
        // a folder
        assert_eq!(spec_files(&d, &root.join("src"), &["../out/server".into()]).unwrap().len(), 1);
        // a regex over the Jest paths
        let r = spec_files(&d, root, &["data/".into()]).unwrap();
        assert_eq!(r.iter().map(|s| s.file.as_str()).collect::<Vec<_>>(), vec!["TS/data/utils.spec"]);
        assert!(spec_files(&d, root, &["nomatch".into()]).unwrap().is_empty());
        // two given paths naming the same spec list it once
        assert_eq!(spec_files(&d, root, &["spin".into(), "src/shared/ecs/spin.spec.ts".into()]).unwrap().len(), 1);
    }

    #[test]
    fn a_regex_rust_cant_compile_is_refused_with_a_hint() {
        let root = Path::new("C:/p");
        let d = sample(root);
        let e = spec_files(&d, root, &["spin(".into()]).unwrap_err();
        assert!(e.contains("spin(") && e.contains("give a spec path instead"), "{e}");
        // Jest's own regex dialect stays Studio's: filter passes it on
        assert_eq!(filter(&d, root, &["spin(".into()]).unwrap().patterns, vec!["spin(".to_string()]);
    }

    #[test]
    fn exit_codes_and_report() {
        let result = json!({
            "numPassed": 1, "numFailed": 1, "numPending": 1, "numTodo": 0, "numTotal": 3, "numSuites": 2, "numFailedSuites": 1,
            "tests": [
                {"file": "TS/a.spec", "name": "a works", "status": "passed", "failureMessages": [], "durationMs": 2},
                {"file": "TS/a.spec", "name": "a breaks", "status": "failed", "failureMessages": ["\u{1b}[31mexpected\u{1b}[39m 1"], "durationMs": 1},
            ],
            "suites": [{"file": "TS/b.spec", "error": "boom"}, {"file": "TS/a.spec"}],
        });
        let r = report(&result);
        assert_eq!((r["numPassed"].as_u64(), r["numFailed"].as_u64(), r["numSkipped"].as_u64()), (Some(1), Some(1), Some(1)));
        assert_eq!(r["failures"], json!([{"file": "TS/a.spec", "test": "a breaks", "message": "expected 1"}]));
        assert_eq!(r["suiteErrors"], json!([{"file": "TS/b.spec", "message": "boom"}]));
        assert_eq!(exit_code(&r), 2);
        assert_eq!(exit_code(&json!({"numPassed": 3, "numTotal": 3})), 0);
        assert_eq!(exit_code(&json!({"numTotal": 0})), 1, "no tests ran");
        assert_eq!(exit_code(&json!({"numTotal": 2, "numFailedSuites": 1})), 2, "a spec file failed to load");
        assert_eq!(exit_code(&json!({"error": "x", "numTotal": 2})), 1);
    }

    #[test]
    fn template_is_a_place_with_a_marker_slot() {
        let marked = crate::rbxl::set_marker(TEMPLATE, &crate::rbxl::Marker { id: "test-1".into(), source_place: 0 }).unwrap();
        assert_eq!(crate::rbxl::read_marker(&marked).unwrap(), Some(crate::rbxl::Marker { id: "test-1".into(), source_place: 0 }));
        let dom = rbx_binary::from_reader(TEMPLATE).unwrap();
        let svc = |name: &str| dom.root().children().iter().map(|r| dom.get_by_ref(*r).unwrap()).find(|i| i.class == name).unwrap_or_else(|| panic!("no {name}"));
        for s in ["Workspace", "ReplicatedStorage", "ServerStorage", "ReplicatedFirst", "StarterGui", "StarterPack"] {
            svc(s);
        }
        let sss = svc("ServerScriptService");
        assert_eq!(sss.properties.get(&rbx_dom_weak::ustr("LoadStringEnabled")), Some(&rbx_dom_weak::types::Variant::Bool(true)));
        let sp = svc("StarterPlayer");
        let kids: Vec<&str> = sp.children().iter().map(|r| dom.get_by_ref(*r).unwrap().class.as_str()).collect();
        assert!(kids.contains(&"StarterPlayerScripts") && kids.contains(&"StarterCharacterScripts"), "{kids:?}");
    }

    /// `gate test` records the commit it ran at on this worktree's copy of the project (and, with
    /// `--copy`, on that copy), says whether the worktree was dirty, and records nothing when no
    /// spec ran.
    #[test]
    fn record_tested_marks_the_worktrees_copies_when_specs_ran() {
        let root = std::env::temp_dir().join(format!("gate-record-tested-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let wt = root.join("wt");
        std::fs::create_dir_all(&wt).unwrap();
        let git = |args: &[&str]| assert!(std::process::Command::new("git").args(args).current_dir(&wt).output().unwrap().status.success(), "git {args:?}");
        git(&["init", "-q"]);
        git(&["config", "user.name", "test"]);
        git(&["config", "user.email", "test@localhost"]);
        std::fs::write(wt.join("default.project.json"), "{}").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "one"]);
        let project = crate::server::canonical(&wt.join("default.project.json")).unwrap();
        let (top, head) = crate::copies::worktree_of(&wt);
        let (top, head) = (top.unwrap(), head.unwrap());
        let copies = Copies::new(&root.join(".gate"));
        let entry = |id: &str, worktree: Option<&Path>| -> CopyEntry {
            serde_json::from_value(json!({"id": id, "file": root.join(id), "sourcePlace": 1, "version": null, "base": "00",
                "worktree": worktree, "commit": null, "created": "2026-12-12T00:00:00Z", "project": project})).unwrap()
        };
        let (mine, other) = (entry("mine", Some(&top)), entry("other", Some(&root)));
        copies.update(|reg| {
            reg.copies.extend([mine, other]);
            Ok(())
        })
        .unwrap();
        let passed = json!({"numTotal": 2, "numPassed": 2});
        let failed = json!({"numTotal": 2, "numPassed": 1, "numFailed": 1});

        assert_eq!(head_of(&project), Some((head.clone(), false)));
        let v = record_tested(&copies, &project, None, head_of(&project), false, &passed).unwrap();
        assert_eq!(v, json!({"commit": head, "dirty": false, "copies": ["mine"]}));
        let t = copies.get("mine").unwrap().unwrap().tested.unwrap();
        assert_eq!((t.commit.as_str(), t.passed, t.dirty, t.ran_in.as_str()), (head.as_str(), true, false, "place"));
        assert!(copies.get("other").unwrap().unwrap().tested.is_none(), "another worktree's copy is left alone");

        // only some specs: the whole run's record for this commit stays
        let v = record_tested(&copies, &project, None, head_of(&project), true, &passed).unwrap();
        assert_eq!(v, json!({"commit": head, "dirty": false, "partial": true, "copies": []}));
        assert!(!copies.get("mine").unwrap().unwrap().tested.unwrap().partial);

        // a dirty worktree and a failing run in the copy itself
        std::fs::write(wt.join("new.luau"), "return 1").unwrap();
        assert_eq!(head_of(&project), Some((head.clone(), true)));
        let v = record_tested(&copies, &project, Some("mine"), head_of(&project), false, &failed).unwrap();
        assert_eq!((v["dirty"].as_bool(), &v["copies"]), (Some(true), &json!(["mine"])));
        let t = copies.get("mine").unwrap().unwrap().tested.unwrap();
        assert_eq!((t.passed, t.dirty, t.ran_in.as_str()), (false, true, "copy"));

        // no spec ran, or Jest couldn't run: nothing recorded
        assert_eq!(record_tested(&copies, &project, None, head_of(&project), false, &json!({"numTotal": 0})), None);
        assert_eq!(record_tested(&copies, &project, None, head_of(&project), false, &json!({"error": "boot"})), None);
        assert_eq!(record_tested(&copies, &project, None, None, false, &passed), None, "outside git");
        assert!(!copies.get("mine").unwrap().unwrap().tested.unwrap().passed);
        let _ = std::fs::remove_dir_all(&root);
    }
}

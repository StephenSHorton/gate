//! Built units: which world units are out of date with the code they were built from (design
//! `docs/design/built-units.md`, stage B1).
//!
//! A place's project file declares, per unit a builder script makes, the builder and the repo
//! files it depends on (`"gate": {"builds": {...}}`, a sibling of `gate.world`). Named sets of
//! globs live in one repo-level file, `gate-inputs.json`. `gate world pull <unit>` and
//! `gate world add` write `world/units/<id>.built.json` (the record: the blob id of every input
//! at pull time), `gate world stale` compares the record with the worktree, and `gate land`
//! compares it with main's tree before writing anything.
//!
//! Git runs are a fixed number per command, whatever the number of units or places
//! (`docs/design/test-speed.md`): the worktree side lists with `ls-files -s` and
//! `status --porcelain=v2` and hashes only dirty inputs, all together, with one `git add` into a
//! scratch copy of the index and one `ls-files -s` of it ([`commit_blobs`]); the land side lists
//! main's tip with one `ls-tree` and reads every file it needs with one `cat-file --batch`.

use super::files::{parse_units, valid_unit_id, UnitDecl};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// The record format this gate writes and reads.
pub const RECORD_VERSION: u64 = 1;
/// The repo-level file of named input sets (design D2).
pub const INPUTS_FILE: &str = "gate-inputs.json";

#[cfg(test)]
thread_local! {
    /// git runs this thread started from here (the tests count them).
    static RUNS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// One git run (stdin when `input` is given), counted in tests.
fn git_run(dir: &Path, args: &[&str], input: Option<&[u8]>) -> Result<Vec<u8>, String> {
    #[cfg(test)]
    RUNS.with(|n| n.set(n.get() + 1));
    match input {
        None => crate::land::git_bytes(dir, args),
        Some(i) => crate::land::git_stdin(dir, args, i),
    }
}

/// One git run with the index at `index` (`GIT_INDEX_FILE`), counted in tests.
fn git_run_index(dir: &Path, args: &[&str], input: Option<&[u8]>, index: &Path) -> Result<Vec<u8>, String> {
    #[cfg(test)]
    RUNS.with(|n| n.set(n.get() + 1));
    crate::deliver::git_env(dir, args, input, &[("GIT_INDEX_FILE", index.as_os_str())])
}

/// The index file of the worktree at `top`: `GIT_INDEX_FILE` when set, else `index` in the
/// worktree's git dir (`.git`, or the folder a linked worktree's `.git` file names). No git run.
fn index_file(top: &Path) -> Result<PathBuf, String> {
    if let Some(i) = std::env::var_os("GIT_INDEX_FILE").filter(|i| !i.is_empty()) {
        return Ok(top.join(i));
    }
    let dot = top.join(".git");
    if dot.is_dir() {
        return Ok(dot.join("index"));
    }
    let text = std::fs::read_to_string(&dot).map_err(|e| format!("reading {}: {e}", dot.display()))?;
    let dir = text.lines().find_map(|l| l.strip_prefix("gitdir:")).map(str::trim).ok_or_else(|| format!("{} names no gitdir", dot.display()))?;
    Ok(top.join(dir).join("index"))
}

/// The blob ids a commit of the worktree files `paths` would store: `git add` of them into a
/// scratch copy of the index, then `ls-files -s` of that copy (two git runs, whatever the
/// number of paths; the real index is never written). `hash-object` won't do: it doesn't read
/// the index, so it misses git's rule that a file the index holds with CRLF keeps its CRLF under
/// `core.autocrlf`, and records a blob no commit would store.
fn commit_blobs(top: &Path, paths: &[String]) -> Result<BTreeMap<String, String>, String> {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let index = index_file(top)?;
    let name = format!("{}.gate-built-{}-{}", index.file_name().and_then(|n| n.to_str()).unwrap_or("index"), std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
    let scratch = index.with_file_name(name);
    struct Gone(PathBuf);
    impl Drop for Gone {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let _gone = Gone(scratch.clone());
    if index.is_file() {
        std::fs::copy(&index, &scratch).map_err(|e| format!("copying the git index {} to {}: {e}", index.display(), scratch.display()))?;
    }
    let input = paths.iter().map(|p| format!("{p}\0")).collect::<String>();
    git_run_index(top, &["--literal-pathspecs", "-c", "core.safecrlf=false", "add", "--pathspec-from-file=-", "--pathspec-file-nul"], Some(input.as_bytes()), &scratch)?;
    let ls = git_run_index(top, &["ls-files", "-s", "-z"], None, &scratch)?;
    let wanted: BTreeSet<&str> = paths.iter().map(String::as_str).collect();
    let mut out = BTreeMap::new();
    for rec in ls.split(|b| *b == 0).filter(|r| !r.is_empty()) {
        let rec = String::from_utf8_lossy(rec);
        let Some((meta, path)) = rec.split_once('\t') else { continue };
        let m: Vec<&str> = meta.split(' ').collect();
        if m.get(2) == Some(&"0") && wanted.contains(path) {
            out.insert(path.to_string(), m.get(1).copied().unwrap_or("").to_string());
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------------------------
// declarations

/// One builder run: a repo path and the globals it gets (B2; B1 only records them).
#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    pub builder: String,
    pub globals: BTreeMap<String, Value>,
}

impl Step {
    /// `{"builder", "globals"?}`, keys sorted.
    pub fn json(&self) -> Value {
        let mut o = serde_json::Map::new();
        o.insert("builder".into(), json!(self.builder));
        if !self.globals.is_empty() {
            let mut g = serde_json::Map::new();
            for (k, v) in &self.globals {
                g.insert(k.clone(), v.clone());
            }
            o.insert("globals".into(), Value::Object(g));
        }
        Value::Object(o)
    }

    /// The step in words: `tools/a.luau` or `tools/a.luau with {"ONLY":"lifts"}`.
    fn words(&self) -> String {
        if self.globals.is_empty() {
            self.builder.clone()
        } else {
            format!("{} with {}", self.builder, self.json()["globals"])
        }
    }
}

/// A unit's build declaration (`gate.builds.<id>`), in its one canonical form (D6).
#[derive(Clone, Debug, PartialEq)]
pub struct Build {
    pub steps: Vec<Step>,
    pub inputs: Vec<String>,
    pub sets: Vec<String>,
}

pub type Builds = BTreeMap<String, Build>;
pub type Sets = BTreeMap<String, Vec<String>>;

fn has_glob_meta(s: &str) -> bool {
    s.contains(['*', '?', '[', '{'])
}

/// A repo-relative path or glob: `/` separators, no leading `/`, no drive, no `.` or `..`.
fn check_rel(s: &str, what: &str) -> Result<(), String> {
    let bad = |why: &str| Err(format!("{what} {s:?} {why}: paths and globs are repo-relative, from the worktree's top, with / separators (e.g. tools/surface/People.luau)"));
    if s.is_empty() {
        return bad("is empty");
    }
    if s.contains('\\') {
        return bad("has a backslash");
    }
    if s.starts_with('/') || s.as_bytes().get(1) == Some(&b':') {
        return bad("is absolute");
    }
    if s.split('/').any(|p| p.is_empty() || p == "." || p == "..") {
        return bad("has an empty, . or .. part");
    }
    Ok(())
}

fn strings(v: Option<&Value>, what: &str) -> Result<Vec<String>, String> {
    match v {
        None | Some(Value::Null) => Ok(vec![]),
        Some(Value::Array(a)) => a.iter().map(|x| x.as_str().map(String::from).ok_or_else(|| format!("{what} must be a list of strings, and holds {x}"))).collect(),
        Some(other) => Err(format!("{what} must be a list of strings, not {other}")),
    }
}

fn builder_path(v: &Value, what: &str) -> Result<String, String> {
    let s = v.as_str().ok_or_else(|| format!("{what} must be a repo path (a string), not {v}"))?;
    check_rel(s, what)?;
    if has_glob_meta(s) {
        return Err(format!("{what} {s:?} is a glob: a builder is one file"));
    }
    Ok(s.to_string())
}

/// Reads `gate.builds` of a project file (`label` names it). None or null: no builds. Returns
/// the builds and warnings (unknown keys).
pub fn parse_builds(project: &Value, label: &str) -> Result<(Builds, Vec<String>), String> {
    let mut warnings = vec![];
    let Some(b) = project.pointer("/gate/builds").filter(|v| !v.is_null()) else { return Ok((Builds::new(), warnings)) };
    let obj = b.as_object().ok_or_else(|| format!("{label}: gate.builds must be an object of unit id -> {{\"builder\": \"<repo path>\", \"inputs\": [...]}}, not {b}"))?;
    let mut out = Builds::new();
    for (id, e) in obj {
        let at = format!("{label}: gate.builds.{id}");
        if !valid_unit_id(id) {
            return Err(format!("{at}: {id:?} can't be a unit id (1-40 of a-z, 0-9, _ and -, starting with a letter or digit)"));
        }
        let e = e.as_object().ok_or_else(|| format!("{at} must be an object ({{\"builder\": \"<repo path>\", \"inputs\": [...]}})"))?;
        for k in e.keys().filter(|k| !matches!(k.as_str(), "builder" | "steps" | "inputs" | "sets")) {
            warnings.push(format!("{at}.{k} isn't a key gate reads (builder, steps, inputs, sets); it is ignored"));
        }
        let steps = match (e.get("builder"), e.get("steps")) {
            (Some(_), Some(_)) => return Err(format!("{at} gives both builder and steps: give builder for one step, or steps for several (each with its builder)")),
            (None, None) => return Err(format!("{at} names no builder: give \"builder\": \"<repo path>\", or \"steps\": [{{\"builder\": ...}}]")),
            (Some(b), None) => vec![Step { builder: builder_path(b, &format!("{at}.builder"))?, globals: BTreeMap::new() }],
            (None, Some(s)) => {
                let list = s.as_array().filter(|l| !l.is_empty()).ok_or_else(|| format!("{at}.steps must be a non-empty list of {{\"builder\", \"globals\"?}}"))?;
                let mut steps = vec![];
                for (i, st) in list.iter().enumerate() {
                    let sat = format!("{at}.steps[{i}]");
                    let o = st.as_object().ok_or_else(|| format!("{sat} must be an object {{\"builder\", \"globals\"?}}"))?;
                    for k in o.keys().filter(|k| !matches!(k.as_str(), "builder" | "globals")) {
                        warnings.push(format!("{sat}.{k} isn't a key gate reads (builder, globals); it is ignored"));
                    }
                    let builder = builder_path(o.get("builder").ok_or_else(|| format!("{sat} names no builder"))?, &format!("{sat}.builder"))?;
                    let globals = match o.get("globals") {
                        None | Some(Value::Null) => BTreeMap::new(),
                        Some(Value::Object(g)) => g.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
                        Some(other) => return Err(format!("{sat}.globals must be an object (name -> value), not {other}")),
                    };
                    steps.push(Step { builder, globals });
                }
                steps
            }
        };
        let inputs = strings(e.get("inputs"), &format!("{at}.inputs"))?;
        for g in &inputs {
            check_rel(g, &format!("{at}.inputs entry"))?;
        }
        let sets = strings(e.get("sets"), &format!("{at}.sets"))?;
        out.insert(id.clone(), Build { steps, inputs, sets });
    }
    Ok((out, warnings))
}

/// Reads `gate-inputs.json` (`{"sets": {name: [glob, ...]}}`). Unknown top-level keys warn, so
/// later stages can add some.
pub fn parse_sets(text: &str, label: &str) -> Result<(Sets, Vec<String>), String> {
    let v: Value = serde_json::from_str(text).map_err(|e| format!("{label} isn't JSON ({e}): it holds {{\"sets\": {{\"<name>\": [\"<repo-relative glob>\", ...]}}}}"))?;
    let obj = v.as_object().ok_or_else(|| format!("{label} must be an object: {{\"sets\": {{...}}}}"))?;
    let mut warnings = vec![];
    for k in obj.keys().filter(|k| *k != "sets") {
        warnings.push(format!("{label}: {k} isn't a key this gate reads (sets); it is ignored"));
    }
    let mut sets = Sets::new();
    match obj.get("sets") {
        None | Some(Value::Null) => {}
        Some(Value::Object(m)) => {
            for (name, list) in m {
                let at = format!("{label}: sets.{name}");
                let globs = strings(Some(list), &at)?;
                for g in &globs {
                    check_rel(g, &format!("{at} entry"))?;
                }
                sets.insert(name.clone(), globs);
            }
        }
        Some(other) => return Err(format!("{label}: sets must be an object of name -> list of globs, not {other}")),
    }
    Ok((sets, warnings))
}

// ---------------------------------------------------------------------------------------------
// what git carries

/// The files git can carry (tracked, or untracked and not ignored) with their blob ids, from a
/// worktree or from a commit's tree.
#[derive(Clone)]
pub struct Listing {
    /// path -> blob id; `None`: the worktree file differs from the index (or is untracked), so
    /// it is hashed when an input needs it ([`Listing::fill`]).
    files: BTreeMap<String, Option<String>>,
    /// `HEAD` (worktree) or the tip (tree); None on an unborn branch.
    pub head: Option<String>,
    /// Paths that differ from `HEAD`: modified, staged, untracked, unmerged.
    dirty: BTreeSet<String>,
    /// The worktree top; None for a tree listing.
    top: Option<PathBuf>,
    /// The repo folder git runs in (worktree top, or any worktree for a tree listing).
    dir: PathBuf,
}

impl Listing {
    /// The worktree at `top`: `ls-files -s` and `status --porcelain=v2`, two git runs.
    pub fn worktree(top: &Path) -> Result<Listing, String> {
        let ls = git_run(top, &["ls-files", "-s", "-z"], None)?;
        let mut files = BTreeMap::new();
        let mut dirty = BTreeSet::new();
        for rec in ls.split(|b| *b == 0).filter(|r| !r.is_empty()) {
            let rec = String::from_utf8_lossy(rec);
            let Some((meta, path)) = rec.split_once('\t') else { continue };
            let mut m = meta.split(' ');
            let (mode, sha, stage) = (m.next().unwrap_or(""), m.next().unwrap_or(""), m.next().unwrap_or(""));
            if mode == "160000" {
                continue; // a submodule
            }
            if stage == "0" {
                files.insert(path.to_string(), Some(sha.to_string()));
            } else {
                files.insert(path.to_string(), None);
                dirty.insert(path.to_string());
            }
        }
        // no optional locks: other agents may work in this worktree; submodules aren't inputs
        let st = git_run(top, &["--no-optional-locks", "status", "--porcelain=v2", "-z", "--untracked-files=all", "--branch", "--ignore-submodules=all"], None)?;
        let st = String::from_utf8_lossy(&st).into_owned();
        let mut head = None;
        let mut toks = st.split('\0').filter(|t| !t.is_empty());
        while let Some(t) = toks.next() {
            if let Some(oid) = t.strip_prefix("# branch.oid ") {
                head = (oid != "(initial)").then(|| oid.to_string());
                continue;
            }
            let (xy, sub, path) = match t.as_bytes().first() {
                Some(b'1') => {
                    let f: Vec<&str> = t.splitn(9, ' ').collect();
                    (f.get(1).copied().unwrap_or(""), f.get(2).copied().unwrap_or(""), f.get(8).copied())
                }
                Some(b'2') => {
                    let f: Vec<&str> = t.splitn(10, ' ').collect();
                    toks.next(); // the path it was renamed from
                    (f.get(1).copied().unwrap_or(""), f.get(2).copied().unwrap_or(""), f.get(9).copied())
                }
                Some(b'u') => {
                    let f: Vec<&str> = t.splitn(11, ' ').collect();
                    ("UU", f.get(2).copied().unwrap_or(""), f.get(10).copied())
                }
                Some(b'?') => ("??", "N...", t.get(2..)),
                _ => continue,
            };
            let Some(path) = path else { continue };
            if sub.starts_with('S') {
                continue;
            }
            dirty.insert(path.to_string());
            let y = xy.as_bytes().get(1).copied().unwrap_or(b'.');
            if y == b'D' {
                files.remove(path);
            } else if y != b'.' {
                files.insert(path.to_string(), None);
            }
        }
        Ok(Listing { files, head, dirty, top: Some(top.to_path_buf()), dir: top.to_path_buf() })
    }

    /// The tree of commit `tip` (a full id): one `ls-tree`, run in `dir` (any worktree of the repo).
    pub fn at(dir: &Path, tip: &str) -> Result<Listing, String> {
        let out = git_run(dir, &["ls-tree", "-r", "-z", "--full-tree", tip], None)?;
        let mut files = BTreeMap::new();
        for rec in out.split(|b| *b == 0).filter(|r| !r.is_empty()) {
            let rec = String::from_utf8_lossy(rec);
            let Some((meta, path)) = rec.split_once('\t') else { continue };
            let m: Vec<&str> = meta.split(' ').collect();
            if m.get(1) == Some(&"blob") {
                files.insert(path.to_string(), Some(m.get(2).copied().unwrap_or("").to_string()));
            }
        }
        Ok(Listing { files, head: Some(tip.to_string()), dirty: BTreeSet::new(), top: None, dir: dir.to_path_buf() })
    }

    /// A listing made by hand (tests).
    #[cfg(test)]
    fn of(files: &[(&str, &str)]) -> Listing {
        Listing {
            files: files.iter().map(|(p, b)| (p.to_string(), Some(b.to_string()))).collect(),
            head: Some("c".repeat(40)),
            dirty: BTreeSet::new(),
            top: None,
            dir: PathBuf::from("."),
        }
    }

    pub fn paths(&self) -> impl Iterator<Item = &String> {
        self.files.keys()
    }

    pub fn has(&self, path: &str) -> bool {
        self.files.contains_key(path)
    }

    pub fn is_dirty(&self, path: &str) -> bool {
        self.dirty.contains(path)
    }

    /// The blob ids of `paths` (each in the listing). Worktree files that differ from the index,
    /// and those `rehash` names (files a pull just wrote), are hashed all together as a commit
    /// would store them ([`commit_blobs`], two git runs); none to hash, no run.
    pub fn fill(&self, paths: &BTreeSet<String>, rehash: &dyn Fn(&str) -> bool) -> Result<BTreeMap<String, String>, String> {
        let mut out = BTreeMap::new();
        let mut todo = vec![];
        for p in paths {
            match self.files.get(p) {
                Some(Some(b)) if !(self.top.is_some() && rehash(p)) => {
                    out.insert(p.clone(), b.clone());
                }
                Some(_) if self.top.is_some() => todo.push(p.clone()),
                _ => return Err(format!("{p} isn't a file git carries here")),
            }
        }
        if !todo.is_empty() {
            let mut got = commit_blobs(self.top.as_ref().unwrap(), &todo)?;
            for p in todo {
                let id = got.remove(&p).ok_or_else(|| format!("git add didn't stage {p} (is it ignored, or gone?)"))?;
                out.insert(p, id);
            }
        }
        Ok(out)
    }

    /// The index's blob id of `path` (worktree), when the listing had one.
    fn listed_blob(&self, path: &str) -> Option<&str> {
        self.files.get(path).and_then(|b| b.as_deref())
    }

    /// The bytes of `paths` that are in the listing: read from disk (worktree), or one
    /// `cat-file --batch` by blob id (tree). Paths not listed are left out.
    pub fn read_many(&self, paths: &BTreeSet<String>) -> Result<BTreeMap<String, Vec<u8>>, String> {
        let mut out = BTreeMap::new();
        if let Some(top) = &self.top {
            for p in paths.iter().filter(|p| self.has(p)) {
                if let Ok(b) = std::fs::read(top.join(p)) {
                    out.insert(p.clone(), b);
                }
            }
            return Ok(out);
        }
        let wanted: Vec<(&String, &String)> = paths.iter().filter_map(|p| self.files.get(p).and_then(|b| b.as_ref()).map(|b| (p, b))).collect();
        if wanted.is_empty() {
            return Ok(out);
        }
        let input = wanted.iter().map(|(_, b)| format!("{b}\n")).collect::<String>();
        let bytes = git_run(&self.dir, &["cat-file", "--batch"], Some(input.as_bytes()))?;
        let mut at = 0;
        for (p, _) in wanted {
            let nl = bytes[at..].iter().position(|b| *b == b'\n').ok_or("git cat-file --batch ended early")? + at;
            let header = String::from_utf8_lossy(&bytes[at..nl]).to_string();
            at = nl + 1;
            if header.ends_with(" missing") {
                continue;
            }
            let size: usize = header.rsplit(' ').next().and_then(|s| s.parse().ok()).ok_or_else(|| format!("git cat-file --batch said {header:?}"))?;
            let end = at + size;
            if end > bytes.len() {
                return Err("git cat-file --batch ended early".into());
            }
            out.insert(p.clone(), bytes[at..end].to_vec());
            at = end + 1;
        }
        Ok(out)
    }
}

// ---------------------------------------------------------------------------------------------
// globs

fn matcher(glob: &str) -> Result<globset::GlobMatcher, String> {
    matcher_case(glob, false)
}

fn matcher_case(glob: &str, any_case: bool) -> Result<globset::GlobMatcher, String> {
    globset::GlobBuilder::new(glob)
        .literal_separator(true)
        .case_insensitive(any_case)
        .backslash_escape(false)
        .build()
        .map(|g| g.compile_matcher())
        .map_err(|e| format!("{glob:?} isn't a glob gate reads ({e})"))
}

/// A unit's own files and every record never count as inputs (D5).
fn excluded(path: &str, world_rel: &str, id: &str) -> bool {
    if path.ends_with(".built.json") {
        return true;
    }
    let units = if world_rel.is_empty() { "units".to_string() } else { format!("{world_rel}/units") };
    [".rbxm", ".refs.json", ".joints.json"].iter().any(|ext| path == format!("{units}/{id}{ext}"))
}

/// A path git carries that `glob` matches only when case is ignored (paths in git are
/// case-sensitive, while Windows and macOS disks are not, so the file seems to be there).
fn case_match(listing: &Listing, glob: &str) -> Option<String> {
    let m = matcher_case(glob, true).ok()?;
    listing.paths().find(|p| m.is_match(p.as_str())).cloned()
}

/// A file on disk under `top` that `glob` matches (git ignores it, as the listing lacks it).
/// Walks only the glob's literal folder, and at most 50,000 entries.
fn ignored_match(top: &Path, glob: &str, m: &globset::GlobMatcher) -> Option<String> {
    let segs: Vec<&str> = glob.split('/').collect();
    let lit = segs.iter().take_while(|s| !has_glob_meta(s)).count();
    if lit == segs.len() {
        return top.join(glob).is_file().then(|| glob.to_string());
    }
    let start = segs[..lit].join("/");
    let mut stack = vec![top.join(&start)];
    let mut seen = 0usize;
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            seen += 1;
            if seen > 50_000 {
                return None;
            }
            let p = e.path();
            if e.file_name() == ".git" {
                continue;
            }
            let Ok(rel) = p.strip_prefix(top) else { continue };
            let rel = rel.to_string_lossy().replace('\\', "/");
            match e.file_type() {
                Ok(t) if t.is_dir() => stack.push(p),
                Ok(t) if t.is_file() && m.is_match(&rel) => return Some(rel),
                _ => {}
            }
        }
    }
    None
}

/// The input files of unit `id`'s build: its builders, plus every file its `inputs` and named
/// `sets` match in `listing`, without D5's exclusions. A builder git doesn't carry, an unknown
/// set or a glob matching nothing is an error naming it (`top`: the worktree, to say when a glob
/// matches only ignored files).
pub fn expand(id: &str, build: &Build, sets: &Sets, world_rel: &str, listing: &Listing, top: Option<&Path>) -> Result<BTreeSet<String>, String> {
    let mut out = BTreeSet::new();
    for s in &build.steps {
        if !listing.has(&s.builder) {
            let why = if let Some(c) = case_match(listing, &s.builder) {
                format!("differs only in case from {c}, which git carries (paths are case-sensitive): write it as {c}")
            } else if top.is_some_and(|t| t.join(&s.builder).is_file()) {
                "is ignored by git (compiled output?): name the source file git carries".to_string()
            } else {
                "isn't a file here".to_string()
            };
            return Err(format!("unit {id}: builder {} {why}", s.builder));
        }
        out.insert(s.builder.clone());
    }
    let mut globs: Vec<(String, String)> = build.inputs.iter().map(|g| (g.clone(), format!("unit {id}'s inputs"))).collect();
    for name in &build.sets {
        let Some(list) = sets.get(name) else {
            let have = if sets.is_empty() { format!("{INPUTS_FILE} defines none") } else { format!("it defines {}", sets.keys().cloned().collect::<Vec<_>>().join(", ")) };
            return Err(format!("unit {id} names the input set {name:?}, which {INPUTS_FILE} at the repo's top doesn't define ({have}): add it there or fix the name"));
        };
        globs.extend(list.iter().map(|g| (g.clone(), format!("set {name} ({INPUTS_FILE}), used by unit {id}"))));
    }
    for (g, from) in globs {
        let found: Vec<&String> = if has_glob_meta(&g) {
            let m = matcher(&g).map_err(|e| format!("{from}: {e}"))?;
            listing.paths().filter(|p| m.is_match(p.as_str()) && !excluded(p, world_rel, id)).collect()
        } else {
            listing.files.get_key_value(&g).map(|(k, _)| k).filter(|p| !excluded(p, world_rel, id)).into_iter().collect()
        };
        if found.is_empty() {
            if let Some(c) = case_match(listing, &g).filter(|c| !excluded(c, world_rel, id)) {
                return Err(format!("{from}: {g:?} matches no file git carries, but differs only in case from {c} (paths are case-sensitive): write it with git's case"));
            }
            let ignored = top.and_then(|t| matcher(&g).ok().and_then(|m| ignored_match(t, &g, &m)));
            return Err(match ignored {
                Some(f) => format!(
                    "{from}: {g:?} matches only files git ignores (like {f}), which main never holds: name the source they are built from instead (the .ts or .luau file git carries, e.g. places/base/src/shared/bodyLooks.ts, not out/.../bodyLooks.luau)"
                ),
                None => format!("{from}: {g:?} matches no file git carries here: fix the path or glob, or take it out"),
            });
        }
        out.extend(found.into_iter().cloned());
    }
    Ok(out)
}

// ---------------------------------------------------------------------------------------------
// the record

/// `world/units/<id>.built.json`: what a unit was built from.
#[derive(Clone, Debug, PartialEq)]
pub struct Record {
    pub version: u64,
    pub steps: Vec<Step>,
    /// B2's tracked requires; absent in B1.
    pub tracked: Option<Value>,
    pub inputs: BTreeMap<String, String>,
    pub commit: Option<String>,
    pub dirty: bool,
    /// Written by `gate world stamp` from `HEAD`'s blobs, not by a pull after a build: it vouches
    /// for a unit nobody rebuilt. Written only when true, last.
    pub stamped: bool,
}

/// The record's exact bytes (design 4.3): fixed key order, two-space indent, one step and one
/// input per line, inputs sorted, LF, one trailing newline.
pub fn record_bytes(r: &Record) -> Vec<u8> {
    let mut t = String::from("{\n");
    t.push_str(&format!("  \"version\": {},\n", r.version));
    let steps: Vec<String> = r.steps.iter().map(|s| format!("    {}", serde_json::to_string(&s.json()).unwrap())).collect();
    t.push_str(&format!("  \"steps\": [\n{}\n  ],\n", steps.join(",\n")));
    if let Some(tr) = &r.tracked {
        t.push_str(&format!("  \"tracked\": {},\n", serde_json::to_string(tr).unwrap()));
    }
    if r.inputs.is_empty() {
        t.push_str("  \"inputs\": {},\n");
    } else {
        let lines: Vec<String> = r.inputs.iter().map(|(p, b)| format!("    {}: {}", json!(p), json!(b))).collect();
        t.push_str(&format!("  \"inputs\": {{\n{}\n  }},\n", lines.join(",\n")));
    }
    t.push_str(&format!("  \"commit\": {},\n", json!(r.commit)));
    if r.stamped {
        t.push_str(&format!("  \"dirty\": {},\n", r.dirty));
        t.push_str("  \"stamped\": true\n");
    } else {
        t.push_str(&format!("  \"dirty\": {}\n", r.dirty));
    }
    t.push_str("}\n");
    t.into_bytes()
}

fn is_blob_id(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Reads a record; the error says why it doesn't read (merge markers, a newer gate's version).
pub fn parse_record(bytes: &[u8]) -> Result<Record, String> {
    let text = String::from_utf8_lossy(bytes);
    if text.lines().any(|l| l.starts_with("<<<<<<<") || l.starts_with(">>>>>>>") || l.trim_end() == "=======") {
        return Err("it holds git merge conflict markers".into());
    }
    let v: Value = serde_json::from_str(&text).map_err(|e| format!("it isn't JSON ({e})"))?;
    let version = v["version"].as_u64().ok_or("it has no version")?;
    if version > RECORD_VERSION {
        return Err(format!("it is version {version}, written by a newer gate: update gate (gate {} reads version {RECORD_VERSION})", env!("CARGO_PKG_VERSION")));
    }
    if version == 0 {
        return Err("its version is 0".into());
    }
    let steps = v["steps"]
        .as_array()
        .ok_or("it has no steps")?
        .iter()
        .map(|s| {
            let builder = s["builder"].as_str().ok_or("a step has no builder")?.to_string();
            let globals = match &s["globals"] {
                Value::Null => BTreeMap::new(),
                Value::Object(g) => g.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
                _ => return Err("a step's globals isn't an object"),
            };
            Ok(Step { builder, globals })
        })
        .collect::<Result<Vec<_>, &str>>()?;
    let mut inputs = BTreeMap::new();
    for (p, b) in v["inputs"].as_object().ok_or("it has no inputs")? {
        let b = b.as_str().filter(|b| is_blob_id(b)).ok_or_else(|| format!("input {p} has no blob id"))?;
        inputs.insert(p.clone(), b.to_lowercase());
    }
    let commit = match &v["commit"] {
        Value::Null => None,
        Value::String(c) => Some(c.clone()),
        _ => return Err("its commit isn't a string".into()),
    };
    let dirty = v["dirty"].as_bool().ok_or("its dirty isn't true or false")?;
    let tracked = v.get("tracked").filter(|t| !t.is_null()).cloned();
    let stamped = match &v["stamped"] {
        Value::Null => false,
        Value::Bool(b) => *b,
        _ => return Err("its stamped isn't true or false".into()),
    };
    Ok(Record { version, steps, tracked, inputs, commit, dirty, stamped })
}

// ---------------------------------------------------------------------------------------------
// staleness

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Fresh,
    Stale,
    NeverBuilt,
    BadRecord,
}

impl State {
    pub fn word(self) -> &'static str {
        match self {
            State::Fresh => "fresh",
            State::Stale => "stale",
            State::NeverBuilt => "neverBuilt",
            State::BadRecord => "badRecord",
        }
    }
}

/// One declared build compared with its record.
#[derive(Clone, Debug)]
pub struct UnitStale {
    pub id: String,
    pub state: State,
    pub steps: Vec<Step>,
    pub built_at: Option<String>,
    pub dirty: bool,
    /// The record was written by `gate world stamp`, not by a pull after a build.
    pub stamped: bool,
    pub steps_changed: bool,
    /// (path, was, now)
    pub changed: Vec<(String, String, String)>,
    /// (path, now)
    pub added: Vec<(String, String)>,
    /// (path, was)
    pub removed: Vec<(String, String)>,
    /// Why the record doesn't read (`badRecord`).
    pub error: Option<String>,
    /// The command line that brings it up to date (not fresh only).
    pub fix: Option<String>,
}

impl UnitStale {
    pub fn json(&self) -> Value {
        let mut v = json!({
            "id": self.id, "state": self.state.word(), "builtAt": self.built_at, "dirty": self.dirty,
            "steps": self.steps.iter().map(Step::json).collect::<Vec<_>>(), "stepsChanged": self.steps_changed,
            "changed": self.changed.iter().map(|(p, w, n)| json!({"path": p, "was": w, "now": n})).collect::<Vec<_>>(),
            "added": self.added.iter().map(|(p, n)| json!({"path": p, "now": n})).collect::<Vec<_>>(),
            "removed": self.removed.iter().map(|(p, w)| json!({"path": p, "was": w})).collect::<Vec<_>>(),
        });
        if self.stamped {
            v["stamped"] = json!(true);
        }
        if let Some(e) = &self.error {
            v["error"] = json!(e);
        }
        if let Some(f) = &self.fix {
            v["fix"] = json!(f);
        }
        v
    }

    /// One line, the first three changes, then the fix (text mode).
    pub fn text(&self, project: &str) -> String {
        let short = |s: &str| s[..s.len().min(7)].to_string();
        let mut t = format!("{} ({project}): {}", self.id, self.state.word());
        if let Some(c) = &self.built_at {
            let how = if self.stamped { "stamped" } else { "built" };
            t.push_str(&format!(", {how} at {}", short(c)));
        }
        if self.dirty {
            t.push_str(", built from uncommitted files");
        }
        t.push('\n');
        let mut what: Vec<String> = vec![];
        if self.steps_changed {
            what.push("the declared builder steps changed".into());
        }
        what.extend(self.changed.iter().map(|(p, w, n)| format!("changed {p} ({} -> {})", short(w), short(n))));
        what.extend(self.added.iter().map(|(p, _)| format!("added {p}")));
        what.extend(self.removed.iter().map(|(p, _)| format!("removed {p}")));
        for w in what.iter().take(3) {
            t.push_str(&format!("  {w}\n"));
        }
        if what.len() > 3 {
            t.push_str(&format!("  ... {} more\n", what.len() - 3));
        }
        if let Some(e) = &self.error {
            t.push_str(&format!("  {e}\n"));
        }
        if let Some(f) = &self.fix {
            t.push_str(&format!("  fix: {f}\n"));
        }
        t
    }
}

/// The fix for unit `id`: rebuild with its steps in the copy, then pull it by name
/// (`project`: `--project <file>` when the unit isn't the current project's).
fn fix_words(id: &str, steps: &[Step], project: Option<&str>, bad: Option<&str>) -> String {
    let run = steps.iter().map(Step::words).collect::<Vec<_>>().join(", then ");
    let p = project.map(|p| format!(" --project {p}")).unwrap_or_default();
    let mut f = format!("rebuild {id} in your copy (run {run} there), then gate world pull {id}{p}");
    if let Some(why) = bad {
        f = format!("the record doesn't read ({why}): rebuild and pull to write it again; {f}");
    }
    f
}

/// Compares `expected` (path -> blob now) with the unit's record (`None`: no record;
/// `Some(Err)`: it doesn't read) and the declared `steps`. `project`: the `--project` the fix names.
pub fn compare(id: &str, expected: &BTreeMap<String, String>, record: Option<Result<Record, String>>, steps: &[Step], project: Option<&str>) -> UnitStale {
    let mut u = UnitStale {
        id: id.to_string(),
        state: State::Fresh,
        steps: steps.to_vec(),
        built_at: None,
        dirty: false,
        stamped: false,
        steps_changed: false,
        changed: vec![],
        added: vec![],
        removed: vec![],
        error: None,
        fix: None,
    };
    match record {
        None => u.state = State::NeverBuilt,
        Some(Err(e)) => {
            u.state = State::BadRecord;
            u.error = Some(e);
        }
        Some(Ok(r)) => {
            u.built_at = r.commit.clone();
            u.dirty = r.dirty;
            u.stamped = r.stamped;
            u.steps_changed = r.steps != steps;
            for (p, now) in expected {
                match r.inputs.get(p) {
                    Some(was) if was != now => u.changed.push((p.clone(), was.clone(), now.clone())),
                    Some(_) => {}
                    None => u.added.push((p.clone(), now.clone())),
                }
            }
            for (p, was) in &r.inputs {
                if !expected.contains_key(p) {
                    u.removed.push((p.clone(), was.clone()));
                }
            }
            if u.steps_changed || !u.changed.is_empty() || !u.added.is_empty() || !u.removed.is_empty() {
                u.state = State::Stale;
            }
        }
    }
    if u.state != State::Fresh {
        u.fix = Some(fix_words(id, steps, project, u.error.as_deref()));
    }
    u
}

// ---------------------------------------------------------------------------------------------
// places

/// Joins a folder and a relative path, `/`-separated (`.` and `..` resolved).
fn join_rel(base: &str, rel: &str) -> String {
    let rel = rel.replace('\\', "/");
    let mut parts: Vec<&str> = base.split('/').filter(|p| !p.is_empty() && *p != ".").collect();
    for p in rel.split('/') {
        match p {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            p => parts.push(p),
        }
    }
    parts.join("/")
}

/// The world folder a project file names (`gate.world`), relative to the repo's top.
fn world_rel_of(project_rel: &str, v: &Value) -> Option<String> {
    let world = v.pointer("/gate/world").and_then(Value::as_str).filter(|s| !s.is_empty())?;
    let folder = project_rel.rsplit_once('/').map(|(a, _)| a).unwrap_or("");
    Some(join_rel(folder, world))
}

fn is_project_file(p: &str) -> bool {
    p.rsplit('/').next().is_some_and(|n| n.ends_with(".project.json")) && !p.split('/').any(|s| s == "node_modules")
}

/// A place whose project names a world folder.
pub struct Place {
    pub project_rel: String,
    pub world_rel: String,
    /// The project's `gate.builds`, or why it doesn't read.
    pub builds: Result<Builds, String>,
}

/// The places among `listing`'s project files (D16): `*.project.json` outside `node_modules`
/// whose `gate.world` names a folder, one per world folder (`default.project.json` first; another
/// project file of the same folder that declares builds is a warning, its builds ignored).
/// `own`: the project file being landed or checked, whatever its name; it counts, and owns its
/// world folder unless a `default.project.json` there does.
pub fn places_in(listing: &Listing, read: &dyn Fn(&str) -> Option<Vec<u8>>, own: Option<&str>) -> (Vec<Place>, Vec<String>) {
    let mut warnings = vec![];
    let mut by_world: BTreeMap<String, Vec<(String, Value)>> = BTreeMap::new();
    for p in listing.paths().filter(|p| is_project_file(p) || Some(p.as_str()) == own) {
        let Some(bytes) = read(p) else { continue };
        let Ok(v) = serde_json::from_slice::<Value>(&bytes) else {
            if String::from_utf8_lossy(&bytes).contains("\"builds\"") {
                warnings.push(format!("{p} isn't JSON, so its builds weren't checked"));
            }
            continue;
        };
        if let Some(w) = world_rel_of(p, &v) {
            by_world.entry(w).or_default().push((p.clone(), v));
        }
    }
    let mut places = vec![];
    for (world_rel, mut files) in by_world {
        // default.project.json owns its folder; the landed or checked file comes next
        files.sort_by_key(|(p, _)| (p.rsplit('/').next() != Some("default.project.json"), Some(p.as_str()) != own, p.clone()));
        let (project_rel, v) = files.remove(0);
        for (other, ov) in files {
            if ov.pointer("/gate/builds").is_some_and(|b| b.as_object().is_some_and(|o| !o.is_empty())) {
                warnings.push(format!("{other} declares builds (gate.builds) for the world folder {world_rel}, which {project_rel} owns here: declare them in {project_rel}; these are ignored"));
            }
        }
        let builds = parse_builds(&v, &project_rel).map(|(b, w)| {
            warnings.extend(w);
            b
        });
        places.push(Place { project_rel, world_rel, builds });
    }
    places.sort_by(|a, b| a.project_rel.cmp(&b.project_rel));
    (places, warnings)
}

/// A place's builds compared.
#[derive(Clone, Debug)]
pub struct PlaceReport {
    pub project_rel: String,
    pub world_rel: String,
    pub units: Vec<UnitStale>,
    /// Records with no build declared, or for a unit `units.json` lacks.
    pub orphans: Vec<String>,
    /// Builds for units `units.json` doesn't declare (yet).
    pub undeclared: Vec<String>,
    /// What stopped the check (a malformed declaration, an unknown set, a missing builder, a
    /// glob matching nothing): exit 1 for this place.
    pub errors: Vec<String>,
}

impl PlaceReport {
    pub fn not_fresh(&self) -> impl Iterator<Item = &UnitStale> {
        self.units.iter().filter(|u| u.state != State::Fresh)
    }

    pub fn json(&self) -> Value {
        let mut v = json!({
            "project": self.project_rel, "world": self.world_rel,
            "units": self.units.iter().map(UnitStale::json).collect::<Vec<_>>(),
            "orphans": self.orphans, "undeclared": self.undeclared,
        });
        if !self.errors.is_empty() {
            v["error"] = json!(self.errors.join("; "));
        }
        v
    }
}

/// `gate world stale` or the land check, over one or more places.
#[derive(Clone, Debug, Default)]
pub struct Report {
    pub places: Vec<PlaceReport>,
    pub warnings: Vec<String>,
}

impl Report {
    pub fn count(&self, s: State) -> usize {
        self.places.iter().flat_map(|p| &p.units).filter(|u| u.state == s).count()
    }

    /// 1 when a place couldn't be checked, 2 when a build isn't fresh, else 0.
    pub fn exit_code(&self) -> i32 {
        if self.places.iter().any(|p| !p.errors.is_empty()) {
            1
        } else if self.places.iter().any(|p| p.not_fresh().next().is_some()) {
            2
        } else {
            0
        }
    }

    /// Units whose record `gate world stamp` wrote (any state): (project, id).
    pub fn stamped(&self) -> Vec<(&str, &str)> {
        self.places.iter().flat_map(|p| p.units.iter().filter(|u| u.stamped).map(|u| (p.project_rel.as_str(), u.id.as_str()))).collect()
    }

    pub fn json(&self) -> Value {
        json!({
            "places": self.places.iter().map(PlaceReport::json).collect::<Vec<_>>(),
            "counts": {"fresh": self.count(State::Fresh), "stale": self.count(State::Stale), "neverBuilt": self.count(State::NeverBuilt), "badRecord": self.count(State::BadRecord)},
            "stamped": self.stamped().len(),
            "warnings": self.warnings,
            "exitCode": self.exit_code(),
        })
    }

    pub fn text(&self) -> String {
        let mut t = String::new();
        for p in &self.places {
            for e in &p.errors {
                t.push_str(&format!("{}: {e}\n", p.project_rel));
            }
            for u in p.not_fresh() {
                t.push_str(&u.text(&p.project_rel));
            }
        }
        let total: usize = self.places.iter().map(|p| p.units.len()).sum();
        let (stale, never, bad, fresh) = (self.count(State::Stale), self.count(State::NeverBuilt), self.count(State::BadRecord), self.count(State::Fresh));
        let errors = self.places.iter().any(|p| !p.errors.is_empty());
        if total == 0 && errors {
            // the errors above say why nothing was compared
        } else if total == 0 {
            t.push_str("no built units declared (gate.builds in the project file)\n");
        } else if stale + never + bad == 0 {
            t.push_str(&format!("all {total} built units are fresh\n"));
        } else {
            let bad = if bad > 0 { format!(", {bad} with a record that doesn't read") } else { String::new() };
            t.push_str(&format!("{stale} stale, {never} never built{bad}, {fresh} fresh\n"));
        }
        let stamped = self.stamped();
        if !stamped.is_empty() {
            // the same id can be in two places: name the place when there are several
            let many = self.places.len() > 1;
            let ids: Vec<String> = stamped.iter().map(|(p, id)| if many { format!("{id} ({p})") } else { id.to_string() }).collect();
            t.push_str(&format!("{} stamped (gate world stamp vouched for them; not rebuilt in Studio since): {}\n", ids.len(), ids.join(", ")));
        }
        for w in &self.warnings {
            t.push_str(&format!("WARNING: {w}\n"));
        }
        t
    }
}

/// The repo's input sets: `gate-inputs.json` at the top, if any.
fn sets_from(listing: &Listing, read: &dyn Fn(&str) -> Option<Vec<u8>>, warnings: &mut Vec<String>) -> Result<Sets, String> {
    if !listing.has(INPUTS_FILE) {
        return Ok(Sets::new());
    }
    let Some(b) = read(INPUTS_FILE) else { return Ok(Sets::new()) };
    let (s, w) = parse_sets(&String::from_utf8_lossy(&b), INPUTS_FILE)?;
    warnings.extend(w);
    Ok(s)
}

/// Checks `places` against `listing` (`read` gives file bytes). `current`: the project whose
/// fixes need no `--project`. One hashing at most ([`commit_blobs`]), for every place together.
fn check(places: &[Place], listing: &Listing, read: &dyn Fn(&str) -> Option<Vec<u8>>, current: Option<&str>, mut warnings: Vec<String>) -> Report {
    let sets = sets_from(listing, read, &mut warnings);
    struct Todo {
        place: usize,
        id: String,
        steps: Vec<Step>,
        paths: BTreeSet<String>,
    }
    let mut reports: Vec<PlaceReport> = vec![];
    let mut todo: Vec<Todo> = vec![];
    for (i, pl) in places.iter().enumerate() {
        let mut r = PlaceReport { project_rel: pl.project_rel.clone(), world_rel: pl.world_rel.clone(), units: vec![], orphans: vec![], undeclared: vec![], errors: vec![] };
        let units_path = join_rel(&pl.world_rel, "units.json");
        let builds = match &pl.builds {
            Ok(b) => b.clone(),
            Err(e) => {
                r.errors.push(e.clone());
                Builds::new()
            }
        };
        // records in the world's units folder
        let prefix = join_rel(&pl.world_rel, "units") + "/";
        let records: Vec<&String> = listing.paths().filter(|p| p.starts_with(&prefix) && p.ends_with(".built.json")).collect();
        // units.json matters only to a place with builds or records: a place without either
        // isn't held up by a units.json that doesn't read
        let decls: Vec<UnitDecl> = match read(&units_path).filter(|_| listing.has(&units_path) && (!builds.is_empty() || !records.is_empty())) {
            None => vec![],
            Some(b) => match parse_units(&String::from_utf8_lossy(&b), &units_path) {
                Ok(d) => d,
                Err(e) => {
                    r.errors.push(e);
                    vec![]
                }
            },
        };
        let declared: BTreeSet<&str> = decls.iter().map(|d| d.id.as_str()).collect();
        for p in records {
            let id = &p[prefix.len()..p.len() - ".built.json".len()];
            if !id.contains('/') && (!builds.contains_key(id) || !declared.contains(id)) {
                r.orphans.push(id.to_string());
                warnings.push(format!("{p} has no build declared (gate.builds in {}) or no unit in units.json: it is left alone; delete it if the unit isn't built any more", pl.project_rel));
            }
        }
        if !builds.is_empty() {
            if let Err(e) = &sets {
                r.errors.push(e.clone());
            }
        }
        let empty = Sets::new();
        let sets = sets.as_ref().unwrap_or(&empty);
        for (id, b) in &builds {
            if !declared.contains(id.as_str()) {
                r.undeclared.push(id.clone());
                warnings.push(format!("{}: gate.builds.{id} is for a unit {units_path} doesn't declare (yet): gate world add it, or take the build out", pl.project_rel));
                continue;
            }
            match expand(id, b, sets, &pl.world_rel, listing, listing.top.as_deref()) {
                Ok(paths) => todo.push(Todo { place: i, id: id.clone(), steps: b.steps.clone(), paths }),
                Err(e) => r.errors.push(e),
            }
        }
        reports.push(r);
    }
    let all: BTreeSet<String> = todo.iter().flat_map(|t| t.paths.iter().cloned()).collect();
    let blobs = match listing.fill(&all, &|_| false) {
        Ok(b) => b,
        Err(e) => {
            for r in reports.iter_mut().filter(|r| !r.errors.is_empty() || todo.iter().any(|t| places[t.place].project_rel == r.project_rel)) {
                r.errors.push(format!("hashing the inputs: {e}"));
            }
            return Report { places: reports, warnings };
        }
    };
    for t in todo {
        let pl = &places[t.place];
        let expected: BTreeMap<String, String> = t.paths.iter().filter_map(|p| blobs.get(p).map(|b| (p.clone(), b.clone()))).collect();
        let rec_path = format!("{}{}.built.json", join_rel(&pl.world_rel, "units") + "/", t.id);
        let record = if listing.has(&rec_path) { read(&rec_path).map(|b| parse_record(&b)) } else { None };
        let project = (Some(pl.project_rel.as_str()) != current).then_some(pl.project_rel.as_str());
        reports[t.place].units.push(compare(&t.id, &expected, record, &t.steps, project));
    }
    for r in &mut reports {
        r.units.sort_by(|a, b| a.id.cmp(&b.id));
        // a fresh record made from uncommitted files is right (D10): warn only when it isn't fresh
        for u in r.units.iter().filter(|u| u.dirty && u.state != State::Fresh) {
            warnings.push(format!("{}: unit {}'s record was made from uncommitted files: commit the inputs it lists, then rebuild and pull if they changed since", r.project_rel, u.id));
        }
    }
    Report { places: reports, warnings }
}

/// The top of the git worktree holding `dir` (one git run), canonical.
fn top_of(dir: &Path) -> Result<PathBuf, String> {
    let t = crate::land::git(dir, &["rev-parse", "--show-toplevel"]).map_err(|e| format!("{} isn't in a git worktree ({e}): built units are checked against git", dir.display()))?;
    let t = PathBuf::from(t.trim());
    Ok(crate::server::canonical(&t).unwrap_or(t))
}

/// `path` relative to `top`, `/`-separated.
fn rel_to(top: &Path, path: &Path) -> Result<String, String> {
    let p = crate::server::canonical(path).unwrap_or(path.to_path_buf());
    p.strip_prefix(top).map(|r| r.to_string_lossy().replace('\\', "/")).map_err(|_| format!("{} isn't inside the worktree {}", path.display(), top.display()))
}

/// `gate world stale [--all-places]`: the current project's builds (or every place's) against
/// the worktree's files. Git and files only: no copy, serve or Studio.
pub fn stale_worktree(project: &Path, cwd: &Path, all_places: bool) -> Result<Report, String> {
    let start = project.parent().filter(|p| !p.as_os_str().is_empty() && p.is_dir()).map(Path::to_path_buf).unwrap_or(cwd.to_path_buf());
    let top = top_of(&start)?;
    let listing = Listing::worktree(&top)?;
    let read = |p: &str| std::fs::read(top.join(p)).ok();
    let current = if project.is_file() { Some(rel_to(&top, project)?) } else { None };
    if all_places {
        let (places, warnings) = places_in(&listing, &read, current.as_deref());
        return Ok(check(&places, &listing, &read, current.as_deref(), warnings));
    }
    let Some(cur) = current else {
        return Err(format!("project file {} not found. Run in the project folder or pass --project <file> (or --all-places for every place in the repo)", project.display()));
    };
    let text = std::fs::read(project).map_err(|e| format!("{}: {e}", project.display()))?;
    let v: Value = serde_json::from_slice(&text).map_err(|e| format!("{} isn't JSON: {e}", project.display()))?;
    let Some(world_rel) = world_rel_of(&cur, &v) else {
        return Err(format!("{} has no world folder (gate.world), so it has no units to build; pass --project <file> of a place that has one, or --all-places", project.display()));
    };
    let mut warnings = vec![];
    let builds = parse_builds(&v, &cur).map(|(b, w)| {
        warnings.extend(w);
        b
    });
    let place = Place { project_rel: cur.clone(), world_rel, builds };
    Ok(check(&[place], &listing, &read, Some(&cur), warnings))
}

/// What `gate land` learns about built units at main's tip.
pub struct LandBuilt {
    /// The place being landed; None when its project names no world.
    pub this: Option<PlaceReport>,
    pub others: Vec<PlaceReport>,
    pub warnings: Vec<String>,
    /// Whether main declares any build in any place.
    pub any: bool,
}

/// The land check (D11): every place's builds at `tip` (one `ls-tree`, one `cat-file --batch`),
/// split into the place `landing_rel` (the project file being landed) and the others.
pub fn stale_at(dir: &Path, tip: &str, landing_rel: &str) -> Result<LandBuilt, String> {
    let listing = Listing::at(dir, tip)?;
    // the landed project file counts whatever its name (`gate land --project` takes any)
    let wanted: BTreeSet<String> = listing.paths().filter(|p| is_project_file(p) || *p == landing_rel || *p == INPUTS_FILE || p.ends_with("/units.json") || *p == "units.json" || p.ends_with(".built.json")).cloned().collect();
    let files = listing.read_many(&wanted)?;
    let read = |p: &str| files.get(p).cloned();
    let (places, warnings) = places_in(&listing, &read, Some(landing_rel));
    let any = places.iter().any(|p| p.builds.as_ref().map_or(true, |b| !b.is_empty()));
    let landing_world = read(landing_rel).and_then(|b| serde_json::from_slice::<Value>(&b).ok()).and_then(|v| world_rel_of(landing_rel, &v));
    let report = check(&places, &listing, &read, Some(landing_rel), warnings);
    let (mut this, mut others) = (None, vec![]);
    for p in report.places {
        if Some(&p.world_rel) == landing_world.as_ref() {
            this = Some(p);
        } else {
            others.push(p);
        }
    }
    Ok(LandBuilt { this, others, warnings: report.warnings, any })
}

// ---------------------------------------------------------------------------------------------
// gate world stamp

/// One record `gate world stamp` wrote.
#[derive(Clone, Debug)]
pub struct StampedUnit {
    pub project_rel: String,
    pub id: String,
    /// The record's path, repo-relative.
    pub file: String,
    pub inputs: usize,
    /// What was there before: `stamped` (an earlier stamp), `built` (a real record, `--force`),
    /// `unreadable` (`--force`), or None.
    pub replaced: Option<&'static str>,
}

/// A unit `gate world stamp --all` or `--all-places` left out, and why.
#[derive(Clone, Debug)]
pub struct SkippedUnit {
    pub project_rel: String,
    pub id: String,
    pub why: String,
}

/// What `gate world stamp` did.
#[derive(Clone, Debug)]
pub struct StampReport {
    pub commit: String,
    pub units: Vec<StampedUnit>,
    /// Units `--all`/`--all-places` left out (not declared in `units.json` at `HEAD`, or with a
    /// record a stamp mustn't replace); named units refuse instead.
    pub skipped: Vec<SkippedUnit>,
    pub warnings: Vec<String>,
}

impl StampReport {
    pub fn json(&self) -> Value {
        json!({
            "commit": self.commit,
            "stamped": self.units.iter().map(|u| json!({"project": u.project_rel, "id": u.id, "file": u.file, "inputs": u.inputs, "replaced": u.replaced})).collect::<Vec<_>>(),
            "skipped": self.skipped.iter().map(|s| json!({"project": s.project_rel, "id": s.id, "why": s.why})).collect::<Vec<_>>(),
            "warnings": self.warnings,
            "exitCode": 0,
        })
    }

    pub fn text(&self) -> String {
        let mut t = String::new();
        for u in &self.units {
            let was = match u.replaced {
                Some("built") => " (over a real build's record: --force)",
                Some("unreadable") => " (over a record that didn't read: --force)",
                Some(_) => " (stamped again)",
                None => "",
            };
            t.push_str(&format!("stamped {} ({}) from HEAD {}: {} inputs, {}{was}\n", u.id, u.project_rel, &self.commit[..self.commit.len().min(7)], u.inputs, u.file));
        }
        for s in &self.skipped {
            t.push_str(&format!("skipped {} ({}): {}\n", s.id, s.project_rel, s.why));
        }
        if !self.units.is_empty() {
            t.push_str("commit the records; gate world stale and gate land list these units as stamped until a real build and gate world pull <unit> replaces each\n");
        } else {
            t.push_str("nothing stamped\n");
        }
        for w in &self.warnings {
            t.push_str(&format!("WARNING: {w}\n"));
        }
        t
    }
}

/// What one unit's build reads (what [`expand`] would list, on any listing), its globs compiled
/// once: builders, and paths its inputs or sets match.
struct Reads<'a> {
    id: &'a str,
    world_rel: &'a str,
    builders: Vec<&'a str>,
    exact: Vec<&'a str>,
    /// An invalid glob matches nothing here; [`expand`] reports it.
    globs: Vec<globset::GlobMatcher>,
}

impl<'a> Reads<'a> {
    fn new(id: &'a str, build: &'a Build, sets: &'a Sets, world_rel: &'a str) -> Reads<'a> {
        let all = build.inputs.iter().chain(build.sets.iter().filter_map(|n| sets.get(n)).flatten());
        let (mut exact, mut globs) = (vec![], vec![]);
        for g in all {
            if has_glob_meta(g) {
                if let Ok(m) = matcher(g) {
                    globs.push(m);
                }
            } else {
                exact.push(g.as_str());
            }
        }
        Reads { id, world_rel, builders: build.steps.iter().map(|s| s.builder.as_str()).collect(), exact, globs }
    }

    fn has(&self, path: &str) -> bool {
        if self.builders.contains(&path) {
            return true;
        }
        !excluded(path, self.world_rel, self.id) && (self.exact.contains(&path) || self.globs.iter().any(|m| m.is_match(path)))
    }
}

/// A record already there, as `gate world stamp` sees it.
enum Existing {
    Stamped(Record),
    Built,
    /// Why it doesn't read.
    Unreadable(String),
    /// A newer gate's version: never replaced, `--force` or not.
    Newer(u64),
}

fn existing(bytes: &[u8]) -> Existing {
    let newer = serde_json::from_slice::<Value>(bytes).ok().and_then(|v| v["version"].as_u64()).filter(|v| *v > RECORD_VERSION);
    if let Some(v) = newer {
        return Existing::Newer(v);
    }
    match parse_record(bytes) {
        Ok(r) if r.stamped => Existing::Stamped(r),
        Ok(_) => Existing::Built,
        Err(e) => Existing::Unreadable(e),
    }
}

/// `gate world stamp`: writes a record for built units from `HEAD`'s tree (blobs from git, not
/// the worktree's files), commit = `HEAD`, `dirty: false`, `stamped: true`, for units audited
/// as current that nobody rebuilt. `ids` of the current project, or every build of it (`all`),
/// or of every place in the repo (`all_places`). Refuses (exit 2, nothing written) when anything
/// it reads has uncommitted changes (every input and builder, the unit's own files, the project
/// file, `units.json`, `gate-inputs.json`; with `all_places`, a project file only the worktree
/// has, or has changed, that declares builds), when a unit file isn't at `HEAD`, when
/// `units.json` at `HEAD` doesn't declare a unit, over a real build's record or one that doesn't
/// read (at `HEAD` or in the worktree) unless `force`, and over a newer gate's record whatever
/// `force` says. With `all`/`all_places`, units that aren't declared or have such a record are
/// skipped (listed, with a warning) instead. A declaration that doesn't read is exit 1, in the
/// words `gate world stale` uses. Every unit is checked before any record is written.
pub fn stamp(project: &Path, cwd: &Path, ids: &[String], all: bool, all_places: bool, force: bool) -> Result<StampReport, (i32, String)> {
    let e1 = |e: String| (1, e);
    if all && all_places {
        return Err((1, "give --all (this place's built units) or --all-places (every place's), not both".into()));
    }
    if all_places && !ids.is_empty() {
        return Err((1, "--all-places stamps every built unit of every place: give no unit ids with it (or drop it and name the units of one place, with --project <file>)".into()));
    }
    if all && !ids.is_empty() {
        return Err((1, "give unit ids or --all, not both".into()));
    }
    if !all && !all_places && ids.is_empty() {
        return Err((1, "name the built units to stamp (gate world stamp <unit>...), or --all for every built unit of this place, or --all-places for every place's".into()));
    }
    let bulk = all || all_places;
    let start = project.parent().filter(|p| !p.as_os_str().is_empty() && p.is_dir()).map(Path::to_path_buf).unwrap_or(cwd.to_path_buf());
    let top = top_of(&start).map_err(e1)?;
    let wt = Listing::worktree(&top).map_err(e1)?;
    let head = wt.head.clone().ok_or((1, "this branch has no commit yet: gate world stamp records HEAD's files, so commit first".to_string()))?;
    let tree = Listing::at(&top, &head).map_err(e1)?;
    let current = if project.is_file() { Some(rel_to(&top, project).map_err(e1)?) } else { None };
    let mut refusals: Vec<String> = vec![];
    let mut skipped: Vec<SkippedUnit> = vec![];
    // changed since HEAD: dirty in status, or HEAD's file isn't the index's (a staged rename's
    // origin is in neither the status records nor the index)
    let changed = |p: &str| wt.is_dirty(p) || tree.listed_blob(p).is_some_and(|b| wt.listed_blob(p) != Some(b));
    let dirty_of = |paths: &mut dyn Iterator<Item = &str>| -> Vec<String> { paths.filter(|p| changed(p)).map(String::from).collect() };
    // the declarations, from HEAD, once they are clean
    let mut decl_files: Vec<String> = vec![INPUTS_FILE.to_string()];
    if !all_places {
        let Some(cur) = &current else {
            return Err((1, format!("project file {} not found. Run in the project folder or pass --project <file> (or --all-places for every place in the repo)", project.display())));
        };
        decl_files.push(cur.clone());
    }
    let dirty_decl = dirty_of(&mut decl_files.iter().map(String::as_str));
    if !dirty_decl.is_empty() {
        return Err((2, format!("not stamped, nothing written: {} {} uncommitted changes (modified, staged or untracked), and a stamp reads the declarations from HEAD: commit them first", dirty_decl.join(", "), if dirty_decl.len() == 1 { "has" } else { "have" })));
    }
    let wanted: BTreeSet<String> = tree.paths().filter(|p| is_project_file(p) || Some(p.as_str()) == current.as_deref() || *p == INPUTS_FILE || p.ends_with("/units.json") || *p == "units.json").cloned().collect();
    let files = tree.read_many(&wanted).map_err(e1)?;
    let read = |p: &str| files.get(p).cloned();
    let mut warnings = vec![];
    let places: Vec<Place> = if all_places {
        let (places, w) = places_in(&tree, &read, current.as_deref());
        warnings.extend(w);
        let places: Vec<Place> = places.into_iter().filter(|p| p.builds.as_ref().map_or(true, |b| !b.is_empty())).collect();
        // their project files are read too; and a project file only the worktree has (or has
        // changed) that declares builds would be left out: both are uncommitted declarations
        let mut dirty = dirty_of(&mut places.iter().map(|p| p.project_rel.as_str()));
        let candidates: Vec<&String> = wt.paths().filter(|p| is_project_file(p) && changed(p) && !dirty.contains(*p)).collect();
        for p in candidates {
            let Ok(bytes) = std::fs::read(top.join(p)) else { continue };
            let builds = match serde_json::from_slice::<Value>(&bytes) {
                Ok(v) => world_rel_of(p, &v).is_some() && v.pointer("/gate/builds").is_some_and(|b| b.as_object().is_none_or(|o| !o.is_empty())),
                Err(_) => String::from_utf8_lossy(&bytes).contains("\"builds\""),
            };
            if builds {
                dirty.push(p.clone());
            }
        }
        if !dirty.is_empty() {
            return Err((2, format!("not stamped, nothing written: {} {} uncommitted changes, and a stamp reads the places and their declarations from HEAD: commit them first", dirty.join(", "), if dirty.len() == 1 { "has" } else { "have" })));
        }
        if places.is_empty() {
            return Err((1, format!("no place in HEAD {} declares built units (gate.builds in a project file that names a world folder): nothing to stamp", &head[..7.min(head.len())])));
        }
        places
    } else {
        let cur = current.clone().unwrap_or_default();
        let bytes = read(&cur).ok_or_else(|| (1, format!("{cur} isn't in HEAD: commit it first")))?;
        let v: Value = serde_json::from_slice(&bytes).map_err(|e| (1, format!("{cur} isn't JSON: {e}")))?;
        let Some(world_rel) = world_rel_of(&cur, &v) else {
            return Err((1, format!("{cur} has no world folder (gate.world), so it has no units to build; pass --project <file> of a place that has one, or --all-places")));
        };
        let builds = parse_builds(&v, &cur).map(|(b, w)| {
            warnings.extend(w);
            b
        });
        vec![Place { project_rel: cur, world_rel, builds }]
    };
    let sets = sets_from(&tree, &read, &mut warnings).map_err(e1)?;
    struct Todo {
        place: usize,
        id: String,
        record: Record,
        file: String,
        replaced: Option<&'static str>,
    }
    let mut todo: Vec<Todo> = vec![];
    for (i, pl) in places.iter().enumerate() {
        let builds = pl.builds.clone().map_err(e1)?;
        if builds.is_empty() {
            return Err((1, format!("{} declares no built units (gate.builds): nothing to stamp", pl.project_rel)));
        }
        if !bulk {
            if let Some(bad) = ids.iter().find(|id| !builds.contains_key(*id)) {
                let have = if builds.is_empty() { "none".to_string() } else { builds.keys().cloned().collect::<Vec<_>>().join(", ") };
                return Err((1, format!("{bad} isn't a built unit of {} (its builds: {have}): only units with a gate.builds entry have records", pl.project_rel)));
            }
        }
        let chosen: Vec<&String> = if bulk { builds.keys().collect() } else { builds.keys().filter(|k| ids.contains(k)).collect() };
        let units_path = join_rel(&pl.world_rel, "units.json");
        if changed(&units_path) {
            refusals.push(format!("{units_path} has uncommitted changes: commit it first"));
            continue;
        }
        let decls: Vec<UnitDecl> = match read(&units_path).filter(|_| tree.has(&units_path)) {
            None => vec![],
            Some(b) => parse_units(&String::from_utf8_lossy(&b), &units_path).map_err(e1)?,
        };
        let units_dir = join_rel(&pl.world_rel, "units");
        // the records HEAD holds, in one read: a record deleted or changed in the worktree
        // still stands at HEAD (record files are never inputs, so the dirty check misses them)
        let head_records = tree.read_many(&chosen.iter().map(|id| format!("{units_dir}/{id}.built.json")).filter(|f| tree.has(f)).collect()).map_err(e1)?;
        // --all/--all-places skip what a named unit refuses for
        macro_rules! skip_or_refuse {
            ($id:expr, $why:expr) => {{
                let (id, why): (&str, String) = ($id, $why);
                if bulk {
                    skipped.push(SkippedUnit { project_rel: pl.project_rel.clone(), id: id.to_string(), why });
                } else {
                    refusals.push(format!("unit {id} ({}): {why}", pl.project_rel));
                }
            }};
        }
        for id in chosen {
            let b = &builds[id];
            if !decls.iter().any(|d| &d.id == id) {
                skip_or_refuse!(id, format!("{units_path} at HEAD doesn't declare it: gate world add it in your copy and commit first"));
                continue;
            }
            // the record already there, at HEAD and in the worktree: either one counts
            let file = format!("{units_dir}/{id}.built.json");
            let mut there: Vec<(&str, Existing)> = vec![];
            if let Some(b) = head_records.get(&file) {
                there.push(("at HEAD", existing(b)));
            }
            match std::fs::read(top.join(&file)) {
                Ok(b) => there.push(("in the worktree", existing(&b))),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => there.push(("in the worktree", Existing::Unreadable(format!("it can't be read ({e})")))),
            }
            if let Some((at, v)) = there.iter().find_map(|(at, e)| if let Existing::Newer(v) = e { Some((at, v)) } else { None }) {
                skip_or_refuse!(id, format!("{file} {at} is version {v}, a newer gate's record: update gate (this gate {} writes version {RECORD_VERSION}); not replaced, --force or not", env!("CARGO_PKG_VERSION")));
                continue;
            }
            let built_at = there.iter().find(|(_, e)| matches!(e, Existing::Built)).map(|(at, _)| *at);
            let bad = there.iter().find_map(|(at, e)| if let Existing::Unreadable(why) = e { Some((*at, why.clone())) } else { None });
            if let (Some(at), false) = (built_at, force) {
                skip_or_refuse!(id, format!("{file} {at} is a real build's record (pulled after a build): a stamp would replace it with one nobody built; --force if that is what you want"));
                continue;
            }
            if let (Some((at, why)), false) = (&bad, force) {
                skip_or_refuse!(id, format!("{file} {at} doesn't read ({why}), so gate can't tell it isn't a real build's: --force replaces it"));
                continue;
            }
            // every changed file the unit reads, at HEAD or only in the worktree, and its own
            // files: before expanding HEAD's tree, so an input only the worktree has is named as
            // uncommitted, not as missing or ignored
            let own = [".rbxm", ".refs.json", ".joints.json"].map(|x| format!("{units_dir}/{id}{x}"));
            let r = Reads::new(id, b, &sets, &pl.world_rel);
            let wanted = |p: &String| own.contains(p) || r.has(p);
            let mut dirty: BTreeSet<String> = wt.dirty.iter().filter(|p| wanted(p)).cloned().collect();
            dirty.extend(tree.paths().filter(|p| changed(p) && wanted(p)).cloned());
            let dirty: Vec<String> = dirty.into_iter().collect();
            if !dirty.is_empty() {
                refusals.push(format!("unit {id} ({}) reads files with uncommitted changes (modified, staged, moved, deleted or untracked): {}: commit them (or put them back) first, since a stamp records HEAD's files", pl.project_rel, dirty.join(", ")));
                continue;
            }
            let paths = expand(id, b, &sets, &pl.world_rel, &tree, Some(&top)).map_err(e1)?;
            let rbxm = format!("{units_dir}/{id}.rbxm");
            if !tree.has(&rbxm) {
                refusals.push(format!("unit {id} ({}): {rbxm} isn't at HEAD, and a stamp vouches for a unit file that is: build it in your copy, gate world pull {id}, and commit (that writes a real record)", pl.project_rel));
                continue;
            }
            let inputs = tree.fill(&paths, &|_| false).map_err(e1)?;
            let record = Record { version: RECORD_VERSION, steps: b.steps.clone(), tracked: None, inputs, commit: Some(head.clone()), dirty: false, stamped: true };
            let replaced = if built_at.is_some() {
                Some("built")
            } else if bad.is_some() {
                Some("unreadable")
            } else if there.iter().any(|(_, e)| matches!(e, Existing::Stamped(_))) {
                Some("stamped")
            } else {
                None
            };
            if let Some((at, why)) = &bad {
                warnings.push(format!("{file} {at} didn't read ({why}); --force replaced it with a stamped record"));
            }
            // an earlier stamp that is stale now: this one vouches for changes nobody rebuilt
            let moved = there.iter().any(|(_, e)| matches!(e, Existing::Stamped(old) if old.inputs != record.inputs || old.steps != record.steps));
            if moved {
                warnings.push(format!("unit {id} ({}): its earlier stamp was stale against HEAD (its inputs or steps changed since), and this stamp vouches for those changes too, though nobody rebuilt it; a rebuild in a copy and gate world pull {id} is the real fix", pl.project_rel));
            }
            todo.push(Todo { place: i, id: id.clone(), record, file, replaced });
        }
    }
    if !refusals.is_empty() {
        return Err((2, format!("not stamped, nothing written: {}", refusals.join("; "))));
    }
    if !skipped.is_empty() {
        let names: Vec<String> = skipped.iter().map(|s| format!("{} ({})", s.id, s.project_rel)).collect();
        warnings.push(format!("{} built unit(s) skipped, not stamped: {} (each listed with why; name one to see its refusal)", skipped.len(), names.join(", ")));
    }
    let mut units = vec![];
    let mut worlds: BTreeSet<usize> = BTreeSet::new();
    for t in todo {
        let f = top.join(&t.file);
        std::fs::create_dir_all(f.parent().unwrap()).map_err(|e| (1, format!("create {}: {e}", f.parent().unwrap().display())))?;
        std::fs::write(&f, record_bytes(&t.record)).map_err(|e| (1, format!("write {}: {e}", f.display())))?;
        worlds.insert(t.place);
        units.push(StampedUnit { project_rel: places[t.place].project_rel.clone(), id: t.id, file: t.file, inputs: t.record.inputs.len(), replaced: t.replaced });
    }
    // records are -merge for git, as a pull marks them
    for i in worlds {
        let w = super::files::World { project: top.join(&places[i].project_rel), dir: top.join(&places[i].world_rel) };
        match w.ensure_git() {
            Ok(done) => warnings.extend(done.into_iter().map(|d| format!("git: {d}"))),
            Err(e) => warnings.push(format!("git: {e}")),
        }
    }
    Ok(StampReport { commit: head, units, skipped, warnings })
}

// ---------------------------------------------------------------------------------------------
// writing records at pull

/// Units a pull will record, checked before the copy job ([`record_for`]).
pub struct Prepared {
    listing: Listing,
    world_rel: String,
    units: Vec<PreparedUnit>,
}

struct PreparedUnit {
    id: String,
    steps: Vec<Step>,
    /// Its inputs before the pull.
    paths: BTreeSet<String>,
    /// Its globs and paths (`inputs` and its sets'), to match files the pull made.
    globs: Vec<String>,
}

/// The builds among `ids` that the project of `world` declares, validated and expanded before a
/// pull: an error stops the pull before any copy job. None when no named unit has a build (no
/// git run).
pub fn record_for(world: &super::files::World, ids: &[String]) -> Result<Option<Prepared>, String> {
    let label = world.project.display().to_string();
    let text = std::fs::read(&world.project).map_err(|e| format!("{label}: {e}"))?;
    let v: Value = serde_json::from_slice(&text).map_err(|e| format!("{label} isn't JSON: {e}"))?;
    let (builds, _) = parse_builds(&v, &label)?;
    let named: Vec<(&String, &Build)> = ids.iter().filter_map(|id| builds.get_key_value(id)).collect();
    if named.is_empty() {
        return Ok(None);
    }
    let top = top_of(world.project.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new(".")))?;
    let dir = crate::server::canonical(&world.dir).unwrap_or(world.dir.clone());
    let world_rel = dir.strip_prefix(&top).map(|r| r.to_string_lossy().replace('\\', "/")).map_err(|_| format!("the world folder {} isn't inside the worktree {}", world.dir.display(), top.display()))?;
    let listing = Listing::worktree(&top)?;
    let read = |p: &str| std::fs::read(top.join(p)).ok();
    let mut warnings = vec![];
    let sets = sets_from(&listing, &read, &mut warnings)?;
    let mut units = vec![];
    for (id, b) in named {
        let paths = expand(id, b, &sets, &world_rel, &listing, Some(&top)).map_err(|e| format!("{label}: {e}. Nothing was pulled"))?;
        let mut globs = b.inputs.clone();
        globs.extend(b.sets.iter().filter_map(|n| sets.get(n)).flatten().cloned());
        units.push(PreparedUnit { id: id.clone(), steps: b.steps.clone(), paths, globs });
    }
    Ok(Some(Prepared { listing, world_rel, units }))
}

impl Prepared {
    pub fn ids(&self) -> impl Iterator<Item = &String> {
        self.units.iter().map(|u| &u.id)
    }

    /// Writes the records of `pulled` (units the pull left `pulled` or `unchanged`), after the
    /// command wrote the world folder (`units.json` and the units folder). Those files are read
    /// again from disk: a file the command deleted (another unit's sidecar left with no refs or
    /// joints) is no input any more, one it made counts where the unit's globs match it, and
    /// each is hashed now. One hashing for all ([`commit_blobs`]). Returns, per unit written,
    /// (id, number of inputs, dirty).
    pub fn write(&self, world: &super::files::World, pulled: &[String]) -> Result<Vec<(String, usize, bool)>, String> {
        let mine: Vec<&PreparedUnit> = self.units.iter().filter(|u| pulled.contains(&u.id)).collect();
        if mine.is_empty() {
            return Ok(vec![]);
        }
        let top = self.listing.top.clone().ok_or("a build record needs the worktree's listing")?;
        let units_dir = join_rel(&self.world_rel, "units") + "/";
        let units_json = join_rel(&self.world_rel, "units.json");
        let written = |p: &str| p.starts_with(&units_dir) || p == units_json;
        // what the world folder holds now
        let mut now: BTreeSet<String> = BTreeSet::new();
        if let Ok(rd) = std::fs::read_dir(top.join(&units_dir)) {
            for e in rd.flatten() {
                if e.file_type().is_ok_and(|t| t.is_file()) {
                    if let Some(n) = e.file_name().to_str() {
                        now.insert(format!("{units_dir}{n}"));
                    }
                }
            }
        }
        if top.join(&units_json).is_file() {
            now.insert(units_json.clone());
        }
        let mut listing = self.listing.clone();
        let gone: Vec<String> = listing.paths().filter(|p| written(p) && !now.contains(*p)).cloned().collect();
        for p in &gone {
            listing.files.remove(p);
        }
        // only what the command writes: unit files and sidecars, units.json (never an ignored
        // `.DS_Store` or editor backup git won't add)
        let ours = |p: &str| p == units_json || [".rbxm", ".refs.json", ".joints.json"].iter().any(|x| p.ends_with(x));
        let made: Vec<&String> = now.iter().filter(|p| !self.listing.has(p) && ours(p)).collect();
        for p in &made {
            listing.files.insert((*p).clone(), None);
        }
        let mut inputs_of: Vec<BTreeSet<String>> = vec![];
        for u in &mine {
            let mut paths: BTreeSet<String> = u.paths.iter().filter(|p| !gone.contains(p)).cloned().collect();
            let ms: Vec<globset::GlobMatcher> = u.globs.iter().filter_map(|g| matcher(g).ok()).collect();
            for p in &made {
                if !excluded(p, &self.world_rel, &u.id) && ms.iter().any(|m| m.is_match(p.as_str())) {
                    paths.insert((*p).clone());
                }
            }
            inputs_of.push(paths);
        }
        let all: BTreeSet<String> = inputs_of.iter().flatten().cloned().collect();
        let blobs = listing.fill(&all, &written)?;
        let mut out = vec![];
        for (u, paths) in mine.into_iter().zip(inputs_of) {
            let inputs: BTreeMap<String, String> = paths.iter().filter_map(|p| blobs.get(p).map(|b| (p.clone(), b.clone()))).collect();
            let dirty = paths.iter().any(|p| self.listing.is_dirty(p) || (written(p) && self.listing.listed_blob(p) != blobs.get(p).map(String::as_str)));
            let rec = Record { version: RECORD_VERSION, steps: u.steps.clone(), tracked: None, inputs, commit: self.listing.head.clone(), dirty, stamped: false };
            let f = world.built_file(&u.id);
            std::fs::create_dir_all(f.parent().unwrap()).map_err(|e| format!("create {}: {e}", f.parent().unwrap().display()))?;
            std::fs::write(&f, record_bytes(&rec)).map_err(|e| format!("write {}: {e}", f.display()))?;
            out.push((u.id.clone(), rec.inputs.len(), dirty));
        }
        Ok(out)
    }
}

/// The builds a bare `gate world pull` skips (D7), from the project file; empty when it
/// declares none or doesn't read.
pub fn declared_builds(project: &Path) -> Vec<String> {
    let Ok(text) = std::fs::read(project) else { return vec![] };
    let Ok(v) = serde_json::from_slice::<Value>(&text) else { return vec![] };
    v.pointer("/gate/builds").and_then(Value::as_object).map(|o| o.keys().cloned().collect()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "1111111111111111111111111111111111111111";
    const B: &str = "2222222222222222222222222222222222222222";
    const C: &str = "3333333333333333333333333333333333333333";

    fn project(builds: Value) -> Value {
        json!({"name": "p", "gate": {"world": "world", "builds": builds}})
    }

    fn one(builder: &str) -> Vec<Step> {
        vec![Step { builder: builder.into(), globals: BTreeMap::new() }]
    }

    #[test]
    fn builds_read_builder_steps_inputs_and_sets() {
        let p = project(json!({
            "people": {"builder": "tools/surface/People.luau", "inputs": ["tools/surface/PeopleBodies.luau", "places/surface/src/**"], "sets": ["bodies"]},
            "lifts": {"steps": [{"builder": "tools/surface/Parts.luau", "globals": {"ONLY": "lifts", "A": 1}}, {"builder": "tools/surface/Welding.luau"}], "inputs": ["tools/generators/**"], "note": "x"}
        }));
        let (b, w) = parse_builds(&p, "p.json").unwrap();
        assert_eq!(b["people"].steps, one("tools/surface/People.luau"));
        assert_eq!(b["people"].inputs, vec!["tools/surface/PeopleBodies.luau", "places/surface/src/**"]);
        assert_eq!(b["people"].sets, vec!["bodies"]);
        assert_eq!(b["lifts"].steps.len(), 2);
        assert_eq!(b["lifts"].steps[0].globals["ONLY"], json!("lifts"));
        // canonical step JSON: keys sorted, globals only when there are some
        assert_eq!(serde_json::to_string(&b["lifts"].steps[0].json()).unwrap(), r#"{"builder":"tools/surface/Parts.luau","globals":{"A":1,"ONLY":"lifts"}}"#);
        assert_eq!(serde_json::to_string(&b["lifts"].steps[1].json()).unwrap(), r#"{"builder":"tools/surface/Welding.luau"}"#);
        assert!(w.len() == 1 && w[0].contains("gate.builds.lifts.note"), "{w:?}");
        // none: no builds
        assert!(parse_builds(&json!({"gate": {"world": "world"}}), "p").unwrap().0.is_empty());
        // bad paths, ids and types are errors naming the key
        for (bad, says) in [
            (json!({"x": {"builder": "/abs.luau"}}), "absolute"),
            (json!({"x": {"builder": "tools\\a.luau"}}), "backslash"),
            (json!({"x": {"builder": "tools/*.luau"}}), "is a glob"),
            (json!({"x": {"builder": "a.luau", "inputs": ["../up/**"]}}), ".."),
            (json!({"X": {"builder": "a.luau"}}), "can't be a unit id"),
            (json!({"x": {"builder": "a.luau", "inputs": "a"}}), "list of strings"),
            (json!({"x": {}}), "names no builder"),
            (json!({"x": {"steps": []}}), "non-empty"),
            (json!({"x": {"steps": [{"builder": "a.luau", "globals": 3}]}}), "globals must be an object"),
            (json!([]), "must be an object"),
        ] {
            let e = parse_builds(&project(bad.clone()), "p.json").unwrap_err();
            assert!(e.contains(says) && e.contains("p.json"), "{bad}: {e}");
        }
    }

    #[test]
    fn builder_and_steps_together_is_an_error() {
        let e = parse_builds(&project(json!({"x": {"builder": "a.luau", "steps": [{"builder": "b.luau"}]}})), "p.json").unwrap_err();
        assert!(e.contains("gate.builds.x gives both builder and steps"), "{e}");
    }

    fn listing() -> Listing {
        Listing::of(&[
            ("tools/surface/People.luau", A),
            ("tools/surface/PeopleBodies.luau", B),
            ("tools/gym/soldierbodies.luau", C),
            ("places/base/src/shared/bodyLooks.ts", A),
            ("places/surface/world/units/people.rbxm", A),
            ("places/surface/world/units/people.refs.json", A),
            ("places/surface/world/units/people.built.json", A),
            ("places/surface/world/units/yard.rbxm", B),
            ("places/surface/world/units/yard.built.json", B),
            ("gate-inputs.json", A),
        ])
    }

    fn build(inputs: &[&str], sets: &[&str]) -> Build {
        Build { steps: one("tools/surface/People.luau"), inputs: inputs.iter().map(|s| s.to_string()).collect(), sets: sets.iter().map(|s| s.to_string()).collect() }
    }

    #[test]
    fn a_glob_matching_nothing_is_an_error_naming_it_and_its_unit() {
        let l = listing();
        let e = expand("people", &build(&["tools/nowhere/**"], &[]), &Sets::new(), "places/surface/world", &l, None).unwrap_err();
        assert!(e.contains("unit people") && e.contains("\"tools/nowhere/**\"") && e.contains("matches no file"), "{e}");
        let sets = Sets::from([("bodies".to_string(), vec!["places/gone.ts".to_string()])]);
        let e = expand("people", &build(&[], &["bodies"]), &sets, "places/surface/world", &l, None).unwrap_err();
        assert!(e.contains("set bodies (gate-inputs.json), used by unit people") && e.contains("places/gone.ts"), "{e}");
        // a builder git doesn't carry
        let mut b = build(&[], &[]);
        b.steps = one("tools/surface/Gone.luau");
        assert!(expand("people", &b, &Sets::new(), "places/surface/world", &l, None).unwrap_err().contains("builder tools/surface/Gone.luau isn't a file here"));
        // `*` stays in one folder
        let e = expand("people", &build(&["tools/*.luau"], &[]), &Sets::new(), "places/surface/world", &l, None).unwrap_err();
        assert!(e.contains("matches no file"), "{e}");
    }

    #[test]
    fn a_glob_matching_only_ignored_files_says_to_name_the_source() {
        let d = std::env::temp_dir().join(format!("gate-built-ignored-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("places/surface/out/base")).unwrap();
        std::fs::write(d.join("places/surface/out/base/bodyLooks.luau"), "return {}").unwrap();
        let l = listing();
        let e = expand("people", &build(&["places/surface/out/**/*.luau"], &[]), &Sets::new(), "places/surface/world", &l, Some(&d)).unwrap_err();
        assert!(e.contains("matches only files git ignores") && e.contains("places/surface/out/base/bodyLooks.luau") && e.contains("name the source"), "{e}");
        // a plain path too
        let e = expand("people", &build(&["places/surface/out/base/bodyLooks.luau"], &[]), &Sets::new(), "places/surface/world", &l, Some(&d)).unwrap_err();
        assert!(e.contains("matches only files git ignores"), "{e}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn globs_skip_the_units_own_files_and_every_record() {
        let l = listing();
        let got = expand("people", &build(&["places/surface/world/units/**"], &[]), &Sets::new(), "places/surface/world", &l, None).unwrap();
        let want: BTreeSet<String> = ["tools/surface/People.luau", "places/surface/world/units/yard.rbxm"].iter().map(|s| s.to_string()).collect();
        assert_eq!(got, want, "its own rbxm, refs and every .built.json are out; another unit is in");
        // only its own files: nothing left, which is an error
        let e = expand("people", &build(&["places/surface/world/units/people.*"], &[]), &Sets::new(), "places/surface/world", &l, None).unwrap_err();
        assert!(e.contains("matches no file"), "{e}");
    }

    #[test]
    fn an_unknown_set_is_an_error_and_sets_come_from_the_repo_file() {
        let (sets, w) = parse_sets(r#"{"sets": {"bodies": ["tools/gym/soldierbodies.luau", "places/base/src/shared/*.ts"]}, "generated": {}}"#, "gate-inputs.json").unwrap();
        assert!(w.len() == 1 && w[0].contains("generated"), "{w:?}");
        let got = expand("people", &build(&["tools/surface/PeopleBodies.luau"], &["bodies"]), &sets, "places/surface/world", &listing(), None).unwrap();
        assert_eq!(got.len(), 4, "{got:?}");
        assert!(got.contains("places/base/src/shared/bodyLooks.ts") && got.contains("tools/gym/soldierbodies.luau"));
        let e = expand("people", &build(&[], &["bodys"]), &sets, "places/surface/world", &listing(), None).unwrap_err();
        assert!(e.contains("\"bodys\"") && e.contains("it defines bodies"), "{e}");
        assert!(parse_sets("[1]", "gate-inputs.json").unwrap_err().contains("must be an object"));
        assert!(parse_sets(r#"{"sets": {"a": ["/x"]}}"#, "gate-inputs.json").unwrap_err().contains("absolute"));
        // read through a listing: the file at the repo's top
        let read = |p: &str| (p == INPUTS_FILE).then(|| br#"{"sets": {"bodies": ["tools/gym/soldierbodies.luau"]}}"#.to_vec());
        let mut w = vec![];
        assert_eq!(sets_from(&listing(), &read, &mut w).unwrap()["bodies"], vec!["tools/gym/soldierbodies.luau"]);
    }

    fn record(inputs: &[(&str, &str)]) -> Record {
        Record { version: 1, steps: one("tools/surface/People.luau"), tracked: None, inputs: inputs.iter().map(|(p, b)| (p.to_string(), b.to_string())).collect(), commit: Some(C.into()), dirty: false, stamped: false }
    }

    #[test]
    fn record_bytes_are_exact_and_sorted() {
        let r = record(&[("tools/z.luau", B), ("places/a.ts", A)]);
        let want = format!(
            "{{\n  \"version\": 1,\n  \"steps\": [\n    {{\"builder\":\"tools/surface/People.luau\"}}\n  ],\n  \"inputs\": {{\n    \"places/a.ts\": \"{A}\",\n    \"tools/z.luau\": \"{B}\"\n  }},\n  \"commit\": \"{C}\",\n  \"dirty\": false\n}}\n"
        );
        assert_eq!(String::from_utf8(record_bytes(&r)).unwrap(), want);
        // two steps with globals, no inputs, no commit
        let mut r = record(&[]);
        r.steps.push(Step { builder: "tools/w.luau".into(), globals: BTreeMap::from([("Z".to_string(), json!(1)), ("A".to_string(), json!("x"))]) });
        r.commit = None;
        r.dirty = true;
        let t = String::from_utf8(record_bytes(&r)).unwrap();
        assert!(t.contains("    {\"builder\":\"tools/surface/People.luau\"},\n    {\"builder\":\"tools/w.luau\",\"globals\":{\"A\":\"x\",\"Z\":1}}\n  ],"), "{t}");
        assert!(t.contains("  \"inputs\": {},\n  \"commit\": null,\n  \"dirty\": true\n}\n"), "{t}");
        assert!(!t.contains('\r'));
    }

    #[test]
    fn records_round_trip_and_a_newer_version_is_a_bad_record() {
        let r = record(&[("a.ts", A), ("b.luau", B)]);
        let bytes = record_bytes(&r);
        assert_eq!(parse_record(&bytes).unwrap(), r);
        // a CRLF checkout reads the same
        let crlf = String::from_utf8(bytes.clone()).unwrap().replace('\n', "\r\n");
        assert_eq!(parse_record(crlf.as_bytes()).unwrap(), r);
        let newer = String::from_utf8(bytes.clone()).unwrap().replace("\"version\": 1", "\"version\": 2");
        assert!(parse_record(newer.as_bytes()).unwrap_err().contains("newer gate: update gate"));
        let conflicted = format!("<<<<<<< HEAD\n{}=======\n{}>>>>>>> b\n", String::from_utf8_lossy(&bytes), String::from_utf8_lossy(&bytes));
        assert!(parse_record(conflicted.as_bytes()).unwrap_err().contains("merge conflict markers"));
        assert!(parse_record(b"{").unwrap_err().contains("isn't JSON"));
        let short = String::from_utf8(bytes).unwrap().replace(A, "123");
        assert!(parse_record(short.as_bytes()).unwrap_err().contains("a.ts has no blob id"));
    }

    #[test]
    fn stale_lists_changed_added_removed_and_steps_changed() {
        let expected = BTreeMap::from([("a.ts".to_string(), B.to_string()), ("new.ts".to_string(), C.to_string())]);
        let rec = record(&[("a.ts", A), ("gone.ts", A)]);
        let u = compare("people", &expected, Some(Ok(rec.clone())), &one("tools/surface/People.luau"), None);
        assert_eq!(u.state, State::Stale);
        assert_eq!(u.changed, vec![("a.ts".to_string(), A.to_string(), B.to_string())]);
        assert_eq!(u.added, vec![("new.ts".to_string(), C.to_string())]);
        assert_eq!(u.removed, vec![("gone.ts".to_string(), A.to_string())]);
        assert!(!u.steps_changed);
        assert_eq!(u.fix.as_deref(), Some("rebuild people in your copy (run tools/surface/People.luau there), then gate world pull people"));
        assert_eq!(u.built_at.as_deref(), Some(C));
        let v = u.json();
        assert_eq!(v["changed"][0], json!({"path": "a.ts", "was": A, "now": B}));
        assert_eq!((v["state"].as_str(), v["stepsChanged"].as_bool()), (Some("stale"), Some(false)));
        // the same inputs, other steps: stale; the fix names every step and the project
        let same = BTreeMap::from([("a.ts".to_string(), A.to_string()), ("gone.ts".to_string(), A.to_string())]);
        let steps = vec![Step { builder: "tools/a.luau".into(), globals: BTreeMap::from([("ONLY".to_string(), json!("lifts"))]) }, Step { builder: "tools/b.luau".into(), globals: BTreeMap::new() }];
        let u = compare("lifts", &same, Some(Ok(rec.clone())), &steps, Some("places/surface/default.project.json"));
        assert!(u.steps_changed && u.state == State::Stale && u.changed.is_empty());
        assert_eq!(
            u.fix.as_deref(),
            Some(r#"rebuild lifts in your copy (run tools/a.luau with {"ONLY":"lifts"}, then tools/b.luau there), then gate world pull lifts --project places/surface/default.project.json"#)
        );
        // equal: fresh, no fix
        let u = compare("people", &same, Some(Ok(rec)), &one("tools/surface/People.luau"), None);
        assert!(u.state == State::Fresh && u.fix.is_none() && u.json().get("fix").is_none());
    }

    #[test]
    fn never_built_bad_record_and_orphans() {
        let e = BTreeMap::new();
        let u = compare("people", &e, None, &one("p.luau"), None);
        assert_eq!((u.state, u.built_at.clone()), (State::NeverBuilt, None));
        assert!(u.fix.unwrap().starts_with("rebuild people"));
        let u = compare("people", &e, Some(Err("it isn't JSON".into())), &one("p.luau"), None);
        assert_eq!(u.state, State::BadRecord);
        assert_eq!(u.json()["error"], "it isn't JSON");
        assert!(u.fix.unwrap().starts_with("the record doesn't read (it isn't JSON): rebuild and pull"));
        // a place: one fresh build, one never built, a record nobody declares, a build for a unit
        // units.json lacks
        let l = Listing::of(&[
            ("p.luau", A),
            ("world/units.json", A),
            ("world/units/a.rbxm", A),
            ("world/units/a.built.json", A),
            ("world/units/b.rbxm", A),
            ("world/units/old.built.json", A),
            ("default.project.json", A),
        ]);
        let rec_a = String::from_utf8(record_bytes(&Record { version: 1, steps: one("p.luau"), tracked: None, inputs: BTreeMap::from([("p.luau".to_string(), A.to_string())]), commit: None, dirty: false, stamped: false })).unwrap();
        let files: BTreeMap<&str, String> = BTreeMap::from([
            ("world/units.json", r#"[{"id":"a","path":"Workspace.A","class":"Model"},{"id":"b","path":"Workspace.B","class":"Model"}]"#.to_string()),
            ("world/units/a.built.json", rec_a),
            ("world/units/old.built.json", "{}".to_string()),
        ]);
        let read = |p: &str| files.get(p).map(|s| s.as_bytes().to_vec());
        let builds = parse_builds(&project(json!({"a": {"builder": "p.luau"}, "b": {"builder": "p.luau"}, "c": {"builder": "p.luau"}})), "default.project.json").unwrap().0;
        let place = Place { project_rel: "default.project.json".into(), world_rel: "world".into(), builds: Ok(builds) };
        let r = check(&[place], &l, &read, Some("default.project.json"), vec![]);
        let p = &r.places[0];
        let st: Vec<(&str, State)> = p.units.iter().map(|u| (u.id.as_str(), u.state)).collect();
        assert_eq!(st, vec![("a", State::Fresh), ("b", State::NeverBuilt)]);
        assert_eq!((p.orphans.clone(), p.undeclared.clone()), (vec!["old".to_string()], vec!["c".to_string()]));
        assert_eq!(r.exit_code(), 2);
        assert!(r.warnings.iter().any(|w| w.contains("old.built.json has no build declared")), "{:?}", r.warnings);
        assert_eq!(r.json()["counts"], json!({"fresh": 1, "stale": 0, "neverBuilt": 1, "badRecord": 0}));
    }

    #[test]
    fn a_dirty_record_is_listed_but_not_stale() {
        let expected = BTreeMap::from([("a.ts".to_string(), A.to_string())]);
        let mut rec = record(&[("a.ts", A)]);
        rec.dirty = true;
        let u = compare("people", &expected, Some(Ok(rec)), &one("tools/surface/People.luau"), None);
        assert_eq!((u.state, u.dirty), (State::Fresh, true));
        assert_eq!(u.json()["dirty"], true);
    }

    #[test]
    fn places_come_from_one_listing_and_dedupe_by_world_folder() {
        let l = Listing::of(&[
            ("places/base/default.project.json", A),
            ("places/base/test.project.json", A),
            ("places/base/other.project.json", A),
            ("places/surface/default.project.json", A),
            ("places/surface/node_modules/x/default.project.json", A),
            ("places/common/default.project.json", A),
            ("README.md", A),
        ]);
        let files: BTreeMap<&str, &str> = BTreeMap::from([
            ("places/base/default.project.json", r#"{"gate":{"world":"world","builds":{"a":{"builder":"x.luau"}}}}"#),
            ("places/base/test.project.json", r#"{"gate":{}}"#),
            ("places/base/other.project.json", r#"{"gate":{"world":"world","builds":{"b":{"builder":"y.luau"}}}}"#),
            ("places/surface/default.project.json", r#"{"gate":{"world":"./world"}}"#),
            ("places/surface/node_modules/x/default.project.json", r#"{"gate":{"world":"world"}}"#),
            ("places/common/default.project.json", r#"{"name":"common"}"#),
        ]);
        let read = |p: &str| files.get(p).map(|s| s.as_bytes().to_vec());
        let (places, warnings) = places_in(&l, &read, None);
        let got: Vec<(&str, &str)> = places.iter().map(|p| (p.project_rel.as_str(), p.world_rel.as_str())).collect();
        assert_eq!(got, vec![("places/base/default.project.json", "places/base/world"), ("places/surface/default.project.json", "places/surface/world")]);
        assert!(places[0].builds.as_ref().unwrap().contains_key("a"));
        assert!(warnings.len() == 1 && warnings[0].contains("places/base/other.project.json declares builds") && warnings[0].contains("ignored"), "{warnings:?}");
    }

    fn scratch_repo(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("gate-built-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        crate::land::git(&d, &["init", "-q", "-b", "main"]).unwrap();
        crate::server::canonical(&d).unwrap()
    }

    #[test]
    fn worktree_listing_takes_a_fixed_number_of_git_runs_whatever_the_unit_count() {
        let d = scratch_repo("runs");
        // a CRLF file committed as such, with autocrlf on: it must read clean, by its index id
        crate::land::git(&d, &["config", "core.autocrlf", "true"]).unwrap();
        std::fs::create_dir_all(d.join("tools")).unwrap();
        std::fs::create_dir_all(d.join("world/units")).unwrap();
        std::fs::write(d.join("tools/crlf.luau"), "return 1\r\n").unwrap();
        let mut builds = serde_json::Map::new();
        let mut units = vec![];
        for i in 0..12 {
            std::fs::write(d.join(format!("tools/b{i}.luau")), format!("return {i}\n")).unwrap();
            builds.insert(format!("u{i}"), json!({"builder": format!("tools/b{i}.luau"), "inputs": ["tools/crlf.luau", "tools/*.luau"]}));
            units.push(json!({"id": format!("u{i}"), "path": format!("Workspace.U{i}"), "class": "Model"}));
        }
        std::fs::write(d.join("default.project.json"), json!({"name": "p", "gate": {"world": "world", "builds": builds}}).to_string()).unwrap();
        std::fs::write(d.join("world/units.json"), serde_json::to_string(&units).unwrap()).unwrap();
        crate::land::git(&d, &["add", "-A"]).unwrap();
        crate::land::git(&d, &["-c", "user.name=t", "-c", "user.email=t@localhost", "-c", "core.safecrlf=false", "commit", "-q", "-m", "a"]).unwrap();
        let runs = || RUNS.with(|n| n.get());
        // clean: two listing runs, no hashing (stale_worktree adds one rev-parse, not counted here)
        let n = runs();
        let r = stale_worktree(&d.join("default.project.json"), &d, false).unwrap();
        assert_eq!(runs() - n, 2, "clean inputs take their index ids");
        assert_eq!(r.count(State::NeverBuilt), 12, "{:?}", r.places[0].errors);
        // a record of every unit, made from the clean tree: all fresh, the CRLF file too
        let world = super::super::files::World { project: d.join("default.project.json"), dir: d.join("world") };
        let ids: Vec<String> = (0..12).map(|i| format!("u{i}")).collect();
        let prep = record_for(&world, &ids).unwrap().unwrap();
        let n = runs();
        let wrote = prep.write(&world, &ids).unwrap();
        assert_eq!(runs(), n, "nothing to hash: every input is clean");
        assert!(wrote.iter().all(|(_, n, dirty)| *n == 13 && !dirty), "{wrote:?}");
        let r = stale_worktree(&d.join("default.project.json"), &d, false).unwrap();
        assert_eq!((r.count(State::Fresh), r.exit_code()), (12, 0), "{}", r.text());
        // edits: four runs (one add and one ls-files of a scratch index for every dirty input),
        // all twelve stale
        std::fs::write(d.join("tools/crlf.luau"), "return 2\r\n").unwrap();
        std::fs::write(d.join("tools/new.luau"), "return 'n'\n").unwrap();
        let n = runs();
        let r = stale_worktree(&d.join("default.project.json"), &d, false).unwrap();
        assert_eq!(runs() - n, 4);
        assert_eq!(r.count(State::Stale), 12);
        let u = &r.places[0].units[0];
        assert_eq!((u.changed.len(), u.added.len(), u.changed[0].0.as_str(), u.added[0].0.as_str()), (1, 1, "tools/crlf.luau", "tools/new.luau"));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The status records a listing must read past: a staged rename (two paths), a deleted
    /// input, an untracked one after them; and a pull's own write of another unit, re-hashed.
    #[test]
    fn worktree_listing_reads_renames_deletes_and_rehashes_what_a_pull_wrote() {
        let d = scratch_repo("status");
        std::fs::create_dir_all(d.join("tools")).unwrap();
        std::fs::create_dir_all(d.join("world/units")).unwrap();
        for f in ["a", "b", "d"] {
            std::fs::write(d.join(format!("tools/{f}.luau")), format!("return '{f}'\n")).unwrap();
        }
        std::fs::write(d.join("world/units/yard.rbxm"), "yard 1").unwrap();
        let builds = json!({"people": {"builder": "tools/a.luau", "inputs": ["tools/*.luau", "world/units/yard.rbxm"]}});
        std::fs::write(d.join("default.project.json"), json!({"gate": {"world": "world", "builds": builds}}).to_string()).unwrap();
        std::fs::write(d.join("world/units.json"), r#"[{"id":"people","path":"Workspace.People","class":"Model"}]"#).unwrap();
        crate::land::git(&d, &["add", "-A"]).unwrap();
        crate::land::git(&d, &["-c", "user.name=t", "-c", "user.email=t@localhost", "commit", "-q", "-m", "a"]).unwrap();
        crate::land::git(&d, &["mv", "tools/b.luau", "tools/c.luau"]).unwrap();
        std::fs::remove_file(d.join("tools/d.luau")).unwrap();
        std::fs::write(d.join("tools/e.luau"), "return 'e'\n").unwrap();
        let l = Listing::worktree(&d).unwrap();
        assert!(l.has("tools/c.luau") && !l.has("tools/b.luau") && !l.has("tools/d.luau") && l.has("tools/e.luau"));
        assert!(l.is_dirty("tools/c.luau") && l.is_dirty("tools/e.luau") && !l.is_dirty("tools/a.luau"));
        let world = super::super::files::World { project: d.join("default.project.json"), dir: d.join("world") };
        let prep = record_for(&world, &["people".to_string()]).unwrap().unwrap();
        // the pull writes another unit the build reads: its new bytes are what is recorded
        std::fs::write(d.join("world/units/yard.rbxm"), "yard 2").unwrap();
        let n = RUNS.with(|n| n.get());
        let wrote = prep.write(&world, &["people".to_string()]).unwrap();
        assert_eq!(RUNS.with(|n| n.get()) - n, 2, "one hashing (add + ls-files) for the untracked file and the rewritten unit");
        assert_eq!(wrote, vec![("people".to_string(), 4, true)]);
        let rec = parse_record(&std::fs::read(world.built_file("people")).unwrap()).unwrap();
        let yard = crate::land::git(&d, &["hash-object", "world/units/yard.rbxm"]).unwrap();
        assert_eq!(rec.inputs["world/units/yard.rbxm"], yard);
        let keys: Vec<&str> = rec.inputs.keys().map(String::as_str).collect();
        assert_eq!(keys, vec!["tools/a.luau", "tools/c.luau", "tools/e.luau", "world/units/yard.rbxm"]);
        let r = stale_worktree(&d.join("default.project.json"), &d, false).unwrap();
        assert_eq!((r.count(State::Fresh), r.places[0].units[0].dirty), (1, true), "{}", r.text());
        let _ = std::fs::remove_dir_all(&d);
    }
    fn commit_all(d: &Path) {
        crate::land::git(d, &["add", "-A"]).unwrap();
        crate::land::git(d, &["-c", "user.name=t", "-c", "user.email=t@localhost", "-c", "core.safecrlf=false", "commit", "-q", "-m", "c"]).unwrap();
    }

    /// Review finding 1: a file the index holds with CRLF keeps its CRLF under autocrlf when it
    /// is added again, which `hash-object` misses. The record must hold what a commit stores.
    #[test]
    fn a_dirty_input_committed_with_crlf_hashes_as_a_commit_stores_it() {
        let d = scratch_repo("crlf-index");
        crate::land::git(&d, &["config", "core.autocrlf", "false"]).unwrap();
        std::fs::create_dir_all(d.join("tools")).unwrap();
        std::fs::write(d.join("tools/a.luau"), "return 1\r\n").unwrap();
        commit_all(&d);
        crate::land::git(&d, &["config", "core.autocrlf", "true"]).unwrap();
        std::fs::write(d.join("tools/a.luau"), "return 2\r\n").unwrap();
        let l = Listing::worktree(&d).unwrap();
        assert!(l.is_dirty("tools/a.luau"));
        let got = l.fill(&BTreeSet::from(["tools/a.luau".to_string()]), &|_| false).unwrap();
        let naive = crate::land::git(&d, &["hash-object", "tools/a.luau"]).unwrap();
        // what the commit stores
        commit_all(&d);
        let stored = crate::land::git(&d, &["rev-parse", "HEAD:tools/a.luau"]).unwrap();
        assert_eq!(got["tools/a.luau"], stored);
        assert_ne!(naive, stored, "hash-object converts the CRLF, a commit keeps it");
        // the real index is untouched, and no scratch index is left behind
        let left: Vec<String> = std::fs::read_dir(d.join(".git")).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.contains("gate-built")).collect();
        assert!(left.is_empty(), "{left:?}");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Review findings 2 and 3: a pull that deletes another unit's sidecar and makes a new one,
    /// with units.json rewritten, under an input glob over the world folder.
    #[test]
    fn a_pulls_deletes_and_new_files_in_the_world_folder_are_read_again() {
        let d = scratch_repo("world-glob");
        crate::land::git(&d, &["config", "core.autocrlf", "false"]).unwrap();
        std::fs::create_dir_all(d.join("tools")).unwrap();
        std::fs::create_dir_all(d.join("world/units")).unwrap();
        std::fs::write(d.join("tools/p.luau"), "return 1\n").unwrap();
        std::fs::write(d.join("world/units/yard.rbxm"), "yard").unwrap();
        std::fs::write(d.join("world/units/yard.refs.json"), "[1]").unwrap();
        // an ignored file in the units folder is never an input
        std::fs::write(d.join(".gitignore"), ".DS_Store\n").unwrap();
        std::fs::write(d.join("world/units/.DS_Store"), "x").unwrap();
        let builds = json!({"people": {"builder": "tools/p.luau", "inputs": ["world/**"]}});
        std::fs::write(d.join("default.project.json"), json!({"gate": {"world": "world", "builds": builds}}).to_string()).unwrap();
        std::fs::write(d.join("world/units.json"), r#"[{"id":"people","path":"Workspace.People","class":"Model"},{"id":"yard","path":"Workspace.Yard","class":"Model"}]"#).unwrap();
        commit_all(&d);
        let world = super::super::files::World { project: d.join("default.project.json"), dir: d.join("world") };
        let prep = record_for(&world, &["people".to_string()]).unwrap().unwrap();
        // the pull: yard's refs go, yard gets joints, people's own file and units.json change
        std::fs::remove_file(d.join("world/units/yard.refs.json")).unwrap();
        std::fs::write(d.join("world/units/yard.joints.json"), "[2]").unwrap();
        std::fs::write(d.join("world/units/people.rbxm"), "people").unwrap();
        std::fs::write(d.join("world/units.json"), r#"[{"id":"people","path":"Workspace.People2","class":"Model"},{"id":"yard","path":"Workspace.Yard","class":"Model"}]"#).unwrap();
        let wrote = prep.write(&world, &["people".to_string()]).unwrap();
        assert_eq!(wrote, vec![("people".to_string(), 4, true)]);
        let rec = parse_record(&std::fs::read(world.built_file("people")).unwrap()).unwrap();
        let keys: Vec<&str> = rec.inputs.keys().map(String::as_str).collect();
        assert_eq!(keys, vec!["tools/p.luau", "world/units.json", "world/units/yard.joints.json", "world/units/yard.rbxm"]);
        assert_eq!(rec.inputs["world/units.json"], crate::land::git(&d, &["hash-object", "world/units.json"]).unwrap());
        // committed, it reads fresh at once
        commit_all(&d);
        let r = stale_worktree(&d.join("default.project.json"), &d, false).unwrap();
        assert_eq!((r.count(State::Fresh), r.exit_code()), (1, 0), "{}", r.text());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Review finding 6: a builder or input with the wrong case reads as there on a Windows
    /// disk; the error names git's path, not "ignored".
    #[test]
    fn a_path_differing_only_in_case_says_so() {
        let d = std::env::temp_dir().join(format!("gate-built-case-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("tools/surface")).unwrap();
        std::fs::write(d.join("tools/surface/People.luau"), "x").unwrap();
        std::fs::write(d.join("tools/surface/PeopleBodies.luau"), "x").unwrap();
        let l = listing();
        let mut b = build(&[], &[]);
        b.steps = one("Tools/surface/people.luau");
        let e = expand("people", &b, &Sets::new(), "places/surface/world", &l, Some(&d)).unwrap_err();
        assert!(e.contains("differs only in case from tools/surface/People.luau") && !e.contains("ignored"), "{e}");
        let e = expand("people", &build(&["tools/surface/peoplebodies.luau"], &[]), &Sets::new(), "places/surface/world", &l, Some(&d)).unwrap_err();
        assert!(e.contains("differs only in case from tools/surface/PeopleBodies.luau") && !e.contains("ignores"), "{e}");
        let e = expand("people", &build(&["TOOLS/gym/*.luau"], &[]), &Sets::new(), "places/surface/world", &l, Some(&d)).unwrap_err();
        assert!(e.contains("differs only in case from tools/gym/soldierbodies.luau"), "{e}");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Review findings 8, 11 and 12: a place with no builds isn't held up by its units.json; a
    /// fresh dirty record doesn't warn; text with errors doesn't also say "none declared".
    #[test]
    fn places_without_builds_skip_units_json_and_fresh_dirty_records_stay_quiet() {
        let l = Listing::of(&[("p.luau", A), ("world/units.json", A), ("a/default.project.json", A), ("a/world/units.json", A), ("a/world/units/x.built.json", A)]);
        let files: BTreeMap<&str, &str> = BTreeMap::from([("world/units.json", "not json"), ("a/world/units.json", "not json either")]);
        let read = |p: &str| files.get(p).map(|s| s.as_bytes().to_vec());
        let none = Place { project_rel: "default.project.json".into(), world_rel: "world".into(), builds: Ok(Builds::new()) };
        let r = check(&[none], &l, &read, None, vec![]);
        assert_eq!((r.exit_code(), r.places[0].errors.len()), (0, 0), "{:?}", r.places[0].errors);
        // a place with a record still reads it, and says so
        let rec = Place { project_rel: "a/default.project.json".into(), world_rel: "a/world".into(), builds: Ok(Builds::new()) };
        let r = check(&[rec], &l, &read, None, vec![]);
        assert_eq!(r.exit_code(), 1);
        assert!(!r.text().contains("no built units declared"), "{}", r.text());
        // a dirty record that is fresh: no warning
        let l = Listing::of(&[("p.luau", A), ("world/units.json", A), ("world/units/a.built.json", A)]);
        let mut rec_a = record(&[("p.luau", A)]);
        rec_a.steps = one("p.luau");
        rec_a.dirty = true;
        let rec_a = String::from_utf8(record_bytes(&rec_a)).unwrap();
        let files: BTreeMap<&str, String> = BTreeMap::from([("world/units.json", r#"[{"id":"a","path":"Workspace.A","class":"Model"}]"#.to_string()), ("world/units/a.built.json", rec_a)]);
        let read = |p: &str| files.get(p).map(|s| s.as_bytes().to_vec());
        let builds = parse_builds(&project(json!({"a": {"builder": "p.luau"}})), "default.project.json").unwrap().0;
        let r = check(&[Place { project_rel: "default.project.json".into(), world_rel: "world".into(), builds: Ok(builds) }], &l, &read, None, vec![]);
        assert_eq!((r.count(State::Fresh), r.places[0].units[0].dirty), (1, true));
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
    }

    /// Review finding 4: `gate land --project` takes any file name; its builds are checked.
    #[test]
    fn the_land_check_reads_a_landed_project_file_of_any_name() {
        let d = scratch_repo("any-name");
        crate::land::git(&d, &["config", "core.autocrlf", "false"]).unwrap();
        std::fs::create_dir_all(d.join("places/x/world")).unwrap();
        std::fs::create_dir_all(d.join("tools")).unwrap();
        std::fs::write(d.join("tools/p.luau"), "return 1\n").unwrap();
        std::fs::write(d.join("places/x/surface.json"), json!({"gate": {"world": "world", "builds": {"people": {"builder": "tools/p.luau"}}}}).to_string()).unwrap();
        std::fs::write(d.join("places/x/world/units.json"), r#"[{"id":"people","path":"Workspace.People","class":"Model"}]"#).unwrap();
        commit_all(&d);
        let tip = crate::land::git(&d, &["rev-parse", "HEAD"]).unwrap();
        let b = stale_at(&d, &tip, "places/x/surface.json").unwrap();
        let this = b.this.expect("the landed place is found");
        assert!(b.any);
        assert_eq!(this.units.iter().map(|u| (u.id.as_str(), u.state)).collect::<Vec<_>>(), vec![("people", State::NeverBuilt)]);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A landed project that shares its world folder with `default.project.json`: default's
    /// builds are checked, not the landed file's (none).
    #[test]
    fn the_land_check_keeps_default_project_json_as_owner_of_its_world_folder() {
        let l = Listing::of(&[("p/default.project.json", A), ("p/other.project.json", A)]);
        let files: BTreeMap<&str, &str> = BTreeMap::from([
            ("p/default.project.json", r#"{"gate":{"world":"world","builds":{"a":{"builder":"x.luau"}}}}"#),
            ("p/other.project.json", r#"{"gate":{"world":"world"}}"#),
        ]);
        let read = |p: &str| files.get(p).map(|s| s.as_bytes().to_vec());
        let (places, _) = places_in(&l, &read, Some("p/other.project.json"));
        assert_eq!(places.len(), 1);
        assert_eq!(places[0].project_rel, "p/default.project.json");
        assert!(places[0].builds.as_ref().unwrap().contains_key("a"));
    }

    #[test]
    fn a_stamped_record_writes_stamped_last_and_reads_back() {
        let mut r = record(&[("a.ts", A)]);
        r.stamped = true;
        let t = String::from_utf8(record_bytes(&r)).unwrap();
        assert!(t.ends_with(&format!("  \"commit\": \"{C}\",\n  \"dirty\": false,\n  \"stamped\": true\n}}\n")), "{t}");
        assert_eq!(parse_record(t.as_bytes()).unwrap(), r);
        // a real record has no stamped key at all, and reads as not stamped
        r.stamped = false;
        assert!(!String::from_utf8(record_bytes(&r)).unwrap().contains("stamped"));
        assert!(!parse_record(&record_bytes(&r)).unwrap().stamped);
        assert!(parse_record(t.replace("true\n}", "\"yes\"\n}").as_bytes()).unwrap_err().contains("stamped isn't true or false"));
        // fresh, and said so
        r.stamped = true;
        let u = compare("people", &BTreeMap::from([("a.ts".to_string(), A.to_string())]), Some(Ok(r)), &one("tools/surface/People.luau"), None);
        assert_eq!((u.state, u.stamped, u.json()["stamped"].as_bool()), (State::Fresh, true, Some(true)));
        let rep = Report { places: vec![PlaceReport { project_rel: "p.json".into(), world_rel: "world".into(), units: vec![u], orphans: vec![], undeclared: vec![], errors: vec![] }], warnings: vec![] };
        assert_eq!((rep.json()["stamped"].as_u64(), rep.exit_code()), (Some(1), 0));
        assert!(rep.text().contains("1 stamped (gate world stamp vouched for them; not rebuilt in Studio since): people"), "{}", rep.text());
        // a real record isn't
        let u = compare("people", &BTreeMap::new(), Some(Ok(record(&[]))), &one("tools/surface/People.luau"), None);
        assert!(!u.stamped && u.json().get("stamped").is_none());
    }

    /// A repo with units `people` (built by tools/p.luau from tools/*.luau) and `hall`, both
    /// with unit files, committed; autocrlf true and the inputs checked out with CRLF.
    fn stamp_repo(name: &str) -> PathBuf {
        let d = scratch_repo(name);
        crate::land::git(&d, &["config", "core.autocrlf", "false"]).unwrap();
        std::fs::create_dir_all(d.join("tools")).unwrap();
        std::fs::create_dir_all(d.join("world/units")).unwrap();
        std::fs::write(d.join("tools/p.luau"), "return 1\n").unwrap();
        std::fs::write(d.join("tools/q.luau"), "return 2\n").unwrap();
        std::fs::write(d.join("world/units/people.rbxm"), "people").unwrap();
        std::fs::write(d.join("world/units/hall.rbxm"), "hall").unwrap();
        let builds = json!({"people": {"builder": "tools/p.luau", "inputs": ["tools/*.luau"]}, "hall": {"builder": "tools/q.luau"}});
        std::fs::write(d.join("default.project.json"), json!({"gate": {"world": "world", "builds": builds}}).to_string()).unwrap();
        std::fs::write(d.join("world/units.json"), r#"[{"id":"people","path":"Workspace.People","class":"Model"},{"id":"hall","path":"Workspace.Hall","class":"Model"}]"#).unwrap();
        commit_all(&d);
        // a CRLF checkout git made itself: the worktree's bytes differ from HEAD's blobs, yet
        // git calls them clean
        crate::land::git(&d, &["config", "core.autocrlf", "true"]).unwrap();
        for f in ["tools/p.luau", "tools/q.luau"] {
            std::fs::remove_file(d.join(f)).unwrap();
        }
        crate::land::git(&d, &["checkout", "--", "tools"]).unwrap();
        assert!(std::fs::read_to_string(d.join("tools/p.luau")).unwrap().contains('\r'));
        d
    }

    #[test]
    fn stamp_records_heads_blobs_and_reads_fresh() {
        let d = stamp_repo("stamp-head");
        let project = d.join("default.project.json");
        assert!(!Listing::worktree(&d).unwrap().is_dirty("tools/p.luau"), "the CRLF checkout is clean");
        let r = stamp(&project, &d, &["people".to_string()], false, false, false).unwrap();
        let head = crate::land::git(&d, &["rev-parse", "HEAD"]).unwrap();
        assert_eq!((r.units.len(), r.units[0].inputs, r.units[0].replaced, r.commit.as_str()), (1, 2, None, head.as_str()));
        let bytes = std::fs::read(d.join("world/units/people.built.json")).unwrap();
        let rec = parse_record(&bytes).unwrap();
        let p = crate::land::git(&d, &["rev-parse", "HEAD:tools/p.luau"]).unwrap();
        let q = crate::land::git(&d, &["rev-parse", "HEAD:tools/q.luau"]).unwrap();
        let want = Record { version: 1, steps: one("tools/p.luau"), tracked: None, inputs: BTreeMap::from([("tools/p.luau".to_string(), p), ("tools/q.luau".to_string(), q)]), commit: Some(head), dirty: false, stamped: true };
        assert_eq!(bytes, record_bytes(&want), "exact bytes, HEAD's blobs");
        assert_ne!(rec.inputs["tools/p.luau"], crate::land::git(&d, &["hash-object", "--no-filters", "tools/p.luau"]).unwrap(), "not the worktree's bytes");
        // the record is -merge for git, as after a pull
        assert!(std::fs::read_to_string(d.join(".gitattributes")).unwrap().contains("world/units/*.built.json -merge"));
        let st = stale_worktree(&project, &d, false).unwrap();
        let people = st.places[0].units.iter().find(|u| u.id == "people").unwrap();
        assert_eq!((people.state, people.stamped), (State::Fresh, true));
        // stamping again is fine; --all takes hall too
        let r = stamp(&project, &d, &[], true, false, false).unwrap();
        let got: Vec<(&str, Option<&str>)> = r.units.iter().map(|u| (u.id.as_str(), u.replaced)).collect();
        assert_eq!(got, vec![("hall", None), ("people", Some("stamped"))]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn stamp_refuses_dirty_or_missing_files_and_real_records_and_writes_nothing() {
        let d = stamp_repo("stamp-refuse");
        let project = d.join("default.project.json");
        let rec = d.join("world/units/people.built.json");
        let people = || vec!["people".to_string()];
        // a modified input
        std::fs::write(d.join("tools/q.luau"), "return 3\n").unwrap();
        let (code, e) = stamp(&project, &d, &people(), false, false, false).unwrap_err();
        assert!(code == 2 && e.contains("unit people") && e.contains("tools/q.luau") && e.contains("nothing written"), "{e}");
        assert!(!rec.exists());
        // hall reads only q: --all refuses whole
        let (code, e) = stamp(&project, &d, &[], true, false, false).unwrap_err();
        assert!(code == 2 && e.contains("unit hall") && e.contains("unit people"), "{e}");
        assert!(!d.join("world/units/hall.built.json").exists());
        crate::land::git(&d, &["checkout", "--", "tools/q.luau"]).unwrap();
        // an untracked file the glob matches: an input the worktree would add
        std::fs::write(d.join("tools/new.luau"), "x").unwrap();
        let (code, e) = stamp(&project, &d, &people(), false, false, false).unwrap_err();
        assert!(code == 2 && e.contains("tools/new.luau"), "{e}");
        std::fs::remove_file(d.join("tools/new.luau")).unwrap();
        // the unit's own file, and the project file
        std::fs::write(d.join("world/units/people.rbxm"), "edited").unwrap();
        let (code, e) = stamp(&project, &d, &people(), false, false, false).unwrap_err();
        assert!(code == 2 && e.contains("world/units/people.rbxm"), "{e}");
        crate::land::git(&d, &["checkout", "--", "world/units/people.rbxm"]).unwrap();
        let text = std::fs::read_to_string(&project).unwrap();
        std::fs::write(&project, format!("{text}\n")).unwrap();
        let (code, e) = stamp(&project, &d, &people(), false, false, false).unwrap_err();
        assert!(code == 2 && e.contains("default.project.json has uncommitted changes"), "{e}");
        std::fs::write(&project, text).unwrap();
        // a unit file not at HEAD
        crate::land::git(&d, &["rm", "-q", "world/units/hall.rbxm"]).unwrap();
        commit_all(&d);
        let (code, e) = stamp(&project, &d, &["hall".to_string()], false, false, false).unwrap_err();
        assert!(code == 2 && e.contains("world/units/hall.rbxm isn't at HEAD"), "{e}");
        // over a real build's record: refused without --force, replaced with it
        let real = Record { version: 1, steps: one("tools/p.luau"), tracked: None, inputs: BTreeMap::new(), commit: None, dirty: false, stamped: false };
        std::fs::write(&rec, record_bytes(&real)).unwrap();
        commit_all(&d);
        let (code, e) = stamp(&project, &d, &people(), false, false, false).unwrap_err();
        assert!(code == 2 && e.contains("real build's record") && e.contains("--force"), "{e}");
        assert_eq!(parse_record(&std::fs::read(&rec).unwrap()).unwrap(), real);
        let r = stamp(&project, &d, &people(), false, false, true).unwrap();
        assert_eq!(r.units[0].replaced, Some("built"));
        assert!(parse_record(&std::fs::read(&rec).unwrap()).unwrap().stamped);
        // an input glob matching only a file the worktree has: named as uncommitted (exit 2),
        // not as missing or ignored
        let text = std::fs::read_to_string(&project).unwrap();
        std::fs::write(&project, json!({"gate": {"world": "world", "builds": {"people": {"builder": "tools/p.luau"}, "hall": {"builder": "tools/q.luau", "inputs": ["extra/*.luau"]}}}}).to_string()).unwrap();
        std::fs::write(d.join("world/units/hall.rbxm"), "hall").unwrap();
        commit_all(&d);
        std::fs::create_dir_all(d.join("extra")).unwrap();
        std::fs::write(d.join("extra/x.luau"), "x").unwrap();
        let (code, e) = stamp(&project, &d, &["hall".to_string()], false, false, true).unwrap_err();
        assert!(code == 2 && e.contains("extra/x.luau") && e.contains("uncommitted") && !e.contains("ignore"), "{e}");
        std::fs::remove_file(d.join("extra/x.luau")).unwrap();
        std::fs::write(&project, &text).unwrap();
        commit_all(&d);
        // a staged move of a builder: HEAD's file is gone from the index, so it is changed
        std::fs::create_dir_all(d.join("moved")).unwrap();
        crate::land::git(&d, &["mv", "tools/q.luau", "moved/q.luau"]).unwrap();
        let (code, e) = stamp(&project, &d, &["hall".to_string()], false, false, true).unwrap_err();
        assert!(code == 2 && e.contains("tools/q.luau"), "{e}");
        crate::land::git(&d, &["mv", "moved/q.luau", "tools/q.luau"]).unwrap();
        // declaration errors are exit 1, in stale's words
        let (code, e) = stamp(&project, &d, &["nobody".to_string()], false, false, false).unwrap_err();
        assert!(code == 1 && e.contains("nobody isn't a built unit") && e.contains("hall, people"), "{e}");
        std::fs::write(&project, json!({"gate": {"world": "world", "builds": {"people": {"builder": "tools/p.luau", "inputs": ["tools/none/**"]}}}}).to_string()).unwrap();
        commit_all(&d);
        let (code, e) = stamp(&project, &d, &people(), false, false, true).unwrap_err();
        assert!(code == 1 && e.contains("\"tools/none/**\" matches no file git carries"), "{e}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn stamp_all_places_takes_every_place_with_builds() {
        let d = stamp_repo("stamp-all");
        std::fs::create_dir_all(d.join("b/world/units")).unwrap();
        std::fs::write(d.join("b/default.project.json"), json!({"gate": {"world": "world", "builds": {"yard": {"builder": "tools/q.luau"}}}}).to_string()).unwrap();
        std::fs::write(d.join("b/world/units.json"), r#"[{"id":"yard","path":"Workspace.Yard","class":"Model"}]"#).unwrap();
        std::fs::write(d.join("b/world/units/yard.rbxm"), "yard").unwrap();
        std::fs::write(d.join("c.project.json"), json!({"gate": {"world": "cworld"}}).to_string()).unwrap();
        commit_all(&d);
        let r = stamp(&d.join("none.project.json"), &d, &[], false, true, false).unwrap();
        let got: Vec<(&str, &str)> = r.units.iter().map(|u| (u.project_rel.as_str(), u.id.as_str())).collect();
        assert_eq!(got, vec![("b/default.project.json", "yard"), ("default.project.json", "hall"), ("default.project.json", "people")]);
        assert_eq!(r.json()["stamped"][0]["file"], "b/world/units/yard.built.json");
        let st = stale_worktree(&d.join("none.project.json"), &d, true).unwrap();
        assert_eq!((st.count(State::Fresh), st.stamped().len()), (3, 3), "{}", st.text());
        assert!(st.text().contains("yard (b/default.project.json)"), "{}", st.text());
        assert!(stamp(&d.join("none.project.json"), &d, &["yard".to_string()], false, true, false).unwrap_err().1.contains("give no unit ids"));
        let (code, e) = stamp(&d.join("default.project.json"), &d, &[], true, true, false).unwrap_err();
        assert!(code == 1 && e.contains("not both"), "{e}");
        // a place only the worktree has, with builds: refused, as it would be left out
        commit_all(&d);
        std::fs::create_dir_all(d.join("e")).unwrap();
        std::fs::write(d.join("e/default.project.json"), json!({"gate": {"world": "world", "builds": {"lot": {"builder": "tools/q.luau"}}}}).to_string()).unwrap();
        let (code, e) = stamp(&d.join("none.project.json"), &d, &[], false, true, false).unwrap_err();
        assert!(code == 2 && e.contains("e/default.project.json") && e.contains("uncommitted"), "{e}");
        // one without builds is no reason to refuse
        std::fs::write(d.join("e/default.project.json"), json!({"gate": {"world": "world"}}).to_string()).unwrap();
        stamp(&d.join("none.project.json"), &d, &[], false, true, false).unwrap();
        std::fs::remove_dir_all(d.join("e")).unwrap();
        // another place's committed project file, modified and not committed: refused, named
        commit_all(&d);
        let b_project = d.join("b/default.project.json");
        let text = std::fs::read_to_string(&b_project).unwrap();
        std::fs::write(&b_project, format!("{text}\n")).unwrap();
        let (code, e) = stamp(&d.join("none.project.json"), &d, &[], false, true, false).unwrap_err();
        assert!(code == 2 && e.contains("b/default.project.json") && e.contains("uncommitted"), "{e}");
        std::fs::write(&b_project, text).unwrap();
        // every unit skipped: exit 0, nothing written, said so
        let real = Record { version: 1, steps: one("tools/q.luau"), tracked: None, inputs: BTreeMap::new(), commit: None, dirty: false, stamped: false };
        let yard = d.join("b/world/units/yard.built.json");
        std::fs::write(&yard, record_bytes(&real)).unwrap();
        commit_all(&d);
        let r = stamp(&b_project, &d, &[], true, false, false).unwrap();
        assert!(r.units.is_empty() && r.skipped.len() == 1 && r.text().contains("nothing stamped"), "{}", r.text());
        assert_eq!(parse_record(&std::fs::read(&yard).unwrap()).unwrap(), real);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The spec's point: on a CRLF checkout, a stamp's inputs and steps are what a real pull of
    /// the same, unchanged inputs records (HEAD's blobs = the index's for clean files).
    #[test]
    fn stamp_records_what_a_later_pull_of_unchanged_inputs_records() {
        let d = stamp_repo("stamp-vs-pull");
        let project = d.join("default.project.json");
        stamp(&project, &d, &["people".to_string()], false, false, false).unwrap();
        commit_all(&d);
        let rec = d.join("world/units/people.built.json");
        let stamped = parse_record(&std::fs::read(&rec).unwrap()).unwrap();
        let world = super::super::files::World { project: project.clone(), dir: d.join("world") };
        let prepared = record_for(&world, &["people".to_string()]).unwrap().unwrap();
        prepared.write(&world, &["people".to_string()]).unwrap();
        let pulled = parse_record(&std::fs::read(&rec).unwrap()).unwrap();
        assert!(stamped.stamped && !pulled.stamped && !pulled.dirty);
        assert_eq!((&stamped.inputs, &stamped.steps), (&pulled.inputs, &pulled.steps));
        assert_eq!(stamped.inputs.len(), 2);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn stamp_refuses_a_staged_change_and_a_real_record_at_head_and_reads_newer_ones_as_untouchable() {
        let d = stamp_repo("stamp-head-rec");
        let project = d.join("default.project.json");
        let rec = d.join("world/units/people.built.json");
        let people = || vec!["people".to_string()];
        // an input edited and staged only (the worktree's bytes as the index's)
        std::fs::write(d.join("tools/q.luau"), "return 3\n").unwrap();
        crate::land::git(&d, &["add", "tools/q.luau"]).unwrap();
        let (code, e) = stamp(&project, &d, &people(), false, false, false).unwrap_err();
        assert!(code == 2 && e.contains("tools/q.luau") && e.contains("uncommitted"), "{e}");
        crate::land::git(&d, &["reset", "-q", "--", "tools/q.luau"]).unwrap();
        crate::land::git(&d, &["checkout", "--", "tools/q.luau"]).unwrap();
        // a real record committed at HEAD and deleted in the worktree still counts
        let real = Record { version: 1, steps: one("tools/p.luau"), tracked: None, inputs: BTreeMap::new(), commit: None, dirty: false, stamped: false };
        std::fs::write(&rec, record_bytes(&real)).unwrap();
        commit_all(&d);
        std::fs::remove_file(&rec).unwrap();
        let (code, e) = stamp(&project, &d, &people(), false, false, false).unwrap_err();
        assert!(code == 2 && e.contains("at HEAD is a real build's record"), "{e}");
        assert!(!rec.exists(), "nothing written");
        let r = stamp(&project, &d, &people(), false, false, true).unwrap();
        assert_eq!(r.units[0].replaced, Some("built"));
        // a record that doesn't read: refused, and --force replaces it saying why it didn't read
        std::fs::write(&rec, "<<<<<<< ours\n").unwrap();
        commit_all(&d);
        let (code, e) = stamp(&project, &d, &people(), false, false, false).unwrap_err();
        assert!(code == 2 && e.contains("doesn't read") && e.contains("merge conflict markers"), "{e}");
        let r = stamp(&project, &d, &people(), false, false, true).unwrap();
        assert_eq!(r.units[0].replaced, Some("unreadable"));
        assert!(r.warnings.iter().any(|w| w.contains("didn't read") && w.contains("merge conflict markers")), "{:?}", r.warnings);
        assert!(parse_record(&std::fs::read(&rec).unwrap()).unwrap().stamped);
        // a newer gate's record: never replaced, --force or not
        let newer = "{\"version\": 9, \"steps\": [], \"inputs\": {}, \"commit\": null, \"dirty\": false}\n";
        std::fs::write(&rec, newer).unwrap();
        commit_all(&d);
        let (code, e) = stamp(&project, &d, &people(), false, false, true).unwrap_err();
        assert!(code == 2 && e.contains("version 9") && e.contains("update gate"), "{e}");
        assert_eq!(std::fs::read_to_string(&rec).unwrap(), newer);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn stamp_all_skips_undeclared_units_and_real_records_that_named_ones_refuse() {
        let d = stamp_repo("stamp-skip");
        let project = d.join("default.project.json");
        let builds = json!({"people": {"builder": "tools/p.luau", "inputs": ["tools/*.luau"]}, "hall": {"builder": "tools/q.luau"}, "ghost": {"builder": "tools/q.luau"}});
        std::fs::write(&project, json!({"gate": {"world": "world", "builds": builds}}).to_string()).unwrap();
        let real = Record { version: 1, steps: one("tools/q.luau"), tracked: None, inputs: BTreeMap::new(), commit: None, dirty: false, stamped: false };
        std::fs::write(d.join("world/units/hall.built.json"), record_bytes(&real)).unwrap();
        commit_all(&d);
        let r = stamp(&project, &d, &[], true, false, false).unwrap();
        assert_eq!(r.units.iter().map(|u| u.id.as_str()).collect::<Vec<_>>(), vec!["people"]);
        let skipped: Vec<&str> = r.skipped.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(skipped, vec!["ghost", "hall"]);
        assert!(r.skipped[0].why.contains("doesn't declare it") && r.skipped[1].why.contains("real build's record"), "{:?}", r.skipped);
        assert!(r.warnings.iter().any(|w| w.contains("2 built unit(s) skipped")), "{:?}", r.warnings);
        assert_eq!(r.json()["skipped"][1]["id"], "hall");
        assert_eq!(parse_record(&std::fs::read(d.join("world/units/hall.built.json")).unwrap()).unwrap(), real, "the real record stays");
        // named, each still refuses
        let (code, e) = stamp(&project, &d, &["ghost".to_string()], false, false, false).unwrap_err();
        assert!(code == 2 && e.contains("doesn't declare it"), "{e}");
        let (code, e) = stamp(&project, &d, &["hall".to_string()], false, false, false).unwrap_err();
        assert!(code == 2 && e.contains("real build's record"), "{e}");
        // --force with --all replaces the real record, still skips the undeclared unit
        let r = stamp(&project, &d, &[], true, false, true).unwrap();
        assert_eq!(r.units.iter().map(|u| (u.id.as_str(), u.replaced)).collect::<Vec<_>>(), vec![("hall", Some("built")), ("people", Some("stamped"))]);
        assert_eq!(r.skipped.len(), 1);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn restamping_a_stale_stamp_warns() {
        let d = stamp_repo("stamp-again");
        let project = d.join("default.project.json");
        let people = || vec!["people".to_string()];
        stamp(&project, &d, &people(), false, false, false).unwrap();
        commit_all(&d);
        // fresh: no warning
        let r = stamp(&project, &d, &people(), false, false, false).unwrap();
        assert!(!r.warnings.iter().any(|w| w.contains("earlier stamp was stale")), "{:?}", r.warnings);
        // an input changed and committed since: stamping again vouches for it, and says so
        std::fs::write(d.join("tools/q.luau"), "return 3\n").unwrap();
        commit_all(&d);
        let r = stamp(&project, &d, &people(), false, false, false).unwrap();
        assert_eq!(r.units[0].replaced, Some("stamped"));
        assert!(r.warnings.iter().any(|w| w.contains("earlier stamp was stale") && w.contains("nobody rebuilt")), "{:?}", r.warnings);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Agents work in linked worktrees (`.git` is a file): the scratch index comes from that
    /// worktree's own index, and none is left behind.
    #[test]
    fn dirty_inputs_hash_in_a_linked_worktree() {
        let d = scratch_repo("linked");
        crate::land::git(&d, &["config", "core.autocrlf", "false"]).unwrap();
        std::fs::write(d.join("a.luau"), "return 1\n").unwrap();
        commit_all(&d);
        let wt = d.with_file_name(format!("{}-wt", d.file_name().unwrap().to_string_lossy()));
        let _ = std::fs::remove_dir_all(&wt);
        crate::land::git(&d, &["worktree", "add", "-q", "-b", "side", &wt.to_string_lossy()]).unwrap();
        let wt = crate::server::canonical(&wt).unwrap();
        assert!(wt.join(".git").is_file());
        std::fs::write(wt.join("a.luau"), "return 2\n").unwrap();
        std::fs::write(wt.join("b.luau"), "return 3\n").unwrap();
        let l = Listing::worktree(&wt).unwrap();
        let got = l.fill(&BTreeSet::from(["a.luau".to_string(), "b.luau".to_string()]), &|_| false).unwrap();
        assert_eq!(got["a.luau"], crate::land::git(&wt, &["hash-object", "a.luau"]).unwrap());
        assert_eq!(got["b.luau"], crate::land::git(&wt, &["hash-object", "b.luau"]).unwrap());
        // the real index of the worktree is untouched: b.luau still untracked
        assert_eq!(crate::land::git(&wt, &["ls-files", "b.luau"]).unwrap(), "");
        let gitdir = d.join(".git/worktrees");
        let left: Vec<String> = std::fs::read_dir(gitdir.join(wt.file_name().unwrap())).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.contains("gate-built")).collect();
        assert!(left.is_empty(), "{left:?}");
        let _ = crate::land::git(&d, &["worktree", "remove", "--force", &wt.to_string_lossy()]);
        let _ = std::fs::remove_dir_all(&wt);
        let _ = std::fs::remove_dir_all(&d);
    }
}

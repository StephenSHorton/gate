//! Works out what a push does to Studio, script by script, without ever writing over text
//! gate hasn't seen.
//!
//! Every script gate writes carries a `GateHash` attribute: the git blob id of the project text
//! it delivered (the base). The base itself is kept in the project's git repo (reachable from
//! `refs/gate/bases`), so every worktree of the repo can merge against it, and other machines
//! can fetch it; `.gate/objects` in the project folder is a local cache. The mirror reports each script's live text and that stamp, so:
//! - live hash == stamp: nobody edited it in Studio, so the new text simply replaces it
//! - live hash != stamp: someone did. Gate 3-way merges (base, Studio's text, the project's
//!   text) and writes the merge, still stamped with the project's hash, so the next push merges
//!   again and Studio's edit survives until it reaches the project. A clash refuses that script.
//! - no stamp: gate didn't write it, so it's refused unless the push says `--adopt`.
//!
//! Each op also carries `expect`, the exact text gate saw. The plugin checks it right before
//! writing, so an edit that lands between the plan and the write refuses instead of being lost.
//!
//! Folders: every container gate creates carries a `GateFolder` attribute, and the mirror
//! reports those (and the ones a `dir` op found already there) even when they hold no scripts.
//! So a `dir` op is planned only for a container the plugin hasn't reported, and a gate folder
//! the project no longer has is deleted (`rmdir`, deepest first) once nothing but other such
//! folders and scripts this same push deletes is in it. A folder holding or carrying anything
//! gate didn't write (`foreign`) stays. A `dir` op that finds an unmarked container of the
//! right class marks it when everything in it is gate's (stamped scripts, plain folders):
//! that adopts the folders gate 0.2.x created before folders were marked.
//!
//! Swaps: an index file appearing (`init.luau`, roblox-ts `index.ts`) turns a folder into a
//! script, one going turns a script into a folder, and a renamed `foo.server` -> `foo.client`
//! changes a script's class. A `swap` op replaces the instance and moves its children into the
//! new one (they keep their identity, so their stamps and anyone else's content survive). Only
//! gate's own instances are swapped: a gate Folder with no attributes or tags of its own (what
//! it holds doesn't matter), or a script under the same rules as a write (stamped and not
//! edited since, or Studio already holds the project's text; `--force` drops an edit, `--adopt`
//! takes over an unstamped script). The plugin checks the rest (open in an editor, attributes
//! or tags on the script). The swap is ordered like a create, so it lands before anything the
//! push writes inside it.

use crate::layout::{FolderMsg, Place, ScriptMsg};
use crate::project::Desired;
use serde::Serialize;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(tag = "op", rename_all = "camelCase")]
pub enum Op {
    /// Make sure a container exists: created as `class` (marked `GateFolder`) if missing; if
    /// present, adopted (marked) when it holds only gate's things, else left alone.
    Dir { path: Vec<String>, class: String },
    /// Create (expect None: must not exist) or replace (Source must equal expect) a script.
    Put { path: Vec<String>, class: String, source: String, stamp: String, expect: Option<String> },
    /// Delete a gate-written script whose Source still equals expect.
    Del { path: Vec<String>, expect: String },
    /// Delete a Folder gate created (`GateFolder`) that is empty and carries nothing else.
    Rmdir { path: Vec<String> },
    /// Replace the instance at `path` (of class `from`) with a new one of class `class`, moving
    /// every child of the old one into the new one (they keep their identity), then destroying
    /// the old one. `from` "Folder": a marked Folder with no attributes or tags of its own
    /// becomes a script (`source`, `stamp`). `class` "Folder": a script whose Source equals
    /// `expect`, not open in an editor and carrying nothing but `GateHash`, becomes a marked
    /// Folder. Otherwise a script changes class (`source`, `stamp`, `expect`).
    Swap {
        path: Vec<String>,
        from: String,
        class: String,
        source: Option<String>,
        stamp: Option<String>,
        expect: Option<String>,
    },
}

impl Op {
    pub fn path(&self) -> &[String] {
        match self {
            Op::Dir { path, .. }
            | Op::Put { path, .. }
            | Op::Del { path, .. }
            | Op::Rmdir { path }
            | Op::Swap { path, .. } => path,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Refusal {
    pub path: String,
    pub reason: String,
    /// A script edited in Studio and in the project on the same lines: each clash, so the person
    /// sees both edits without reading Studio and git (at most `MAX_CONFLICTS`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub conflicts: Vec<Conflict>,
    /// Clashes past `MAX_CONFLICTS`, not listed.
    #[serde(skip_serializing_if = "is_zero")]
    pub more_conflicts: usize,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// One clash of a three-way merge: what each side holds where Studio and the project both
/// changed the base, from `git merge-file --diff3`. Each side is its lines, each ending in a
/// newline (git adds one to a file's last line), cut to `MAX_SIDE_LINES` lines of at most
/// `MAX_LINE_CHARS` characters (`trimmed` says so).
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Conflict {
    /// 1-based line in Studio's text where the clash starts (for a side Studio deleted, the line
    /// that now follows the deletion).
    pub line: usize,
    pub base: String,
    pub studio: String,
    /// The project's text (what git holds, built).
    pub git: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub trimmed: bool,
}

/// Clashes listed per refused script; the rest are counted in `more_conflicts`.
pub const MAX_CONFLICTS: usize = 10;
/// Lines kept of each side of a clash.
pub const MAX_SIDE_LINES: usize = 12;
/// Characters kept of each line of a clash.
pub const MAX_LINE_CHARS: usize = 200;

#[derive(Debug, Default, Serialize)]
pub struct PlanOut {
    pub ops: Vec<Op>,
    pub refused: Vec<Refusal>,
    pub unchanged: usize,
    pub merged: Vec<String>,
    /// Every base a script in the place may carry after this push: keep them reachable.
    #[serde(skip)]
    pub keep: BTreeSet<String>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct PushOpts {
    /// Replace scripts gate didn't write (first push into a place another tool synced).
    pub adopt: bool,
    /// Replace Studio edits instead of merging or refusing.
    pub force: bool,
}

/// The stamp: the git blob id of the text (what `git hash-object` prints).
pub fn hash(text: &str) -> String {
    use sha1::{Digest, Sha1};
    let mut h = Sha1::new();
    h.update(format!("blob {}\0", text.len()).as_bytes());
    h.update(text.as_bytes());
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// Whether `stamp` is the stamp of `text`. Also reads the 16-digit SHA-256 stamps gate wrote
/// before stamps were git blob ids. Those hashed the raw file, CRLF on Windows, while Studio
/// (and gate since) holds LF, so a 16-digit stamp also matches the CRLF form of `text`.
pub fn stamp_matches(stamp: &str, text: &str) -> bool {
    if stamp.len() == LEGACY_STAMP_LEN {
        use sha2::{Digest, Sha256};
        let legacy = |t: &str| {
            let d = Sha256::digest(t.as_bytes());
            d.iter().take(8).map(|b| format!("{b:02x}")).collect::<String>() == stamp
        };
        return legacy(text) || legacy(&text.replace("\r\n", "\n").replace('\n', "\r\n"));
    }
    stamp == hash(text)
}

/// Length of the SHA-256 stamps gate wrote before stamps were git blob ids.
const LEGACY_STAMP_LEN: usize = 16;

/// Refusals for paths the project reader found clashing (two files wanting one instance):
/// `(path, description)` pairs, as in `Desired::clashes`. The caller adds them to
/// `PlanOut::refused` (and keeps those paths out of `desired.insts`, so nothing is sent for
/// them).
pub fn clash_refusals(clashes: &[(Vec<String>, String)]) -> Vec<Refusal> {
    clashes.iter().map(|(path, why)| Refusal { path: path.join("."), reason: why.clone(), ..Default::default() }).collect()
}

const BASES_REF: &str = "refs/gate/bases";
/// Where a fetch of origin's `refs/gate/bases` lands. Never fetched straight into
/// `BASES_REF`, so a fetch can't drop local bases; `keep` unions it in.
const REMOTE_REF: &str = "refs/gate/bases-remote";
/// `update-ref`'s "must not exist yet" old value.
const NO_REF: &str = "0000000000000000000000000000000000000000";
/// Longest a fetch or push of the bases may take before gate stops it.
const NET_TIMEOUT: Duration = Duration::from_secs(20);
/// After a fetch attempt, a missing base waits this long before gate fetches again.
const FETCH_EVERY: Duration = Duration::from_secs(30);
/// Tries at moving `refs/gate/bases` (or pushing it) when someone else moved it first.
const TRIES: usize = 3;

/// Every text gate has delivered, by stamp, so a later push can merge against it: a cache in
/// `dir`, and the project's git repo (`repo`) as the store worktrees and machines share.
pub struct Objects {
    pub dir: PathBuf,
    pub repo: Option<PathBuf>,
    /// Push `refs/gate/bases` to origin after each push, for other machines.
    pub share: bool,
    /// When `get` last tried fetching origin's bases.
    last_fetch: Mutex<Option<Instant>>,
}

fn git(repo: &Path, args: &[&str], input: Option<&[u8]>) -> Result<Vec<u8>, String> {
    use std::io::Write;
    let mut child = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "never")
        .stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("git: {e}"))?;
    if let Some(bytes) = input {
        let mut stdin = child.stdin.take().ok_or("git: no stdin")?;
        stdin.write_all(bytes).map_err(|e| format!("git: {e}"))?;
    }
    let out = child.wait_with_output().map_err(|e| format!("git: {e}"))?;
    if out.status.success() {
        Ok(out.stdout)
    } else {
        Err(format!("git {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim()))
    }
}

/// A git command that talks to a remote (fetch, push): no prompts, and stopped after `limit`.
fn git_net(repo: &Path, args: &[&str], limit: Duration) -> Result<(), String> {
    use std::io::Read;
    let mut child = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "never")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("git: {e}"))?;
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait().map_err(|e| format!("git: {e}"))? {
            if status.success() {
                return Ok(());
            }
            let mut err = String::new();
            if let Some(mut e) = child.stderr.take() {
                let _ = e.read_to_string(&mut err);
            }
            return Err(format!("git {}: {}", args.join(" "), err.trim()));
        }
        if started.elapsed() > limit {
            // Don't read the pipes: a helper git started (remote-https, a credential helper)
            // may still hold them open.
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("git {} took over {} ms and was stopped", args.join(" "), limit.as_millis()));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn is_blob_id(h: &str) -> bool {
    h.len() == 40 && h.chars().all(|c| c.is_ascii_hexdigit())
}

/// The commit a ref points at, if it exists.
fn tip(repo: &Path, r: &str) -> Option<String> {
    git(repo, &["rev-parse", "--verify", "--quiet", &format!("{r}^{{commit}}")], None)
        .ok()
        .map(|o| String::from_utf8_lossy(&o).trim().to_string())
        .filter(|s| !s.is_empty())
}

/// The base ids a bases commit lists.
fn listed(repo: &Path, commit: Option<&str>) -> Result<BTreeSet<String>, String> {
    let Some(c) = commit else { return Ok(BTreeSet::new()) };
    let out = git(repo, &["ls-tree", "--name-only", c], None)?;
    Ok(String::from_utf8_lossy(&out).lines().map(String::from).collect())
}

/// Fetches origin's bases into `REMOTE_REF`. Origin not having any yet is not an error.
fn fetch_bases(repo: &Path, limit: Duration) -> Result<(), String> {
    // `+` only on the side ref: older gates force-pushed parentless commits.
    match git_net(repo, &["fetch", "--quiet", "--no-tags", "origin", &format!("+{BASES_REF}:{REMOTE_REF}")], limit) {
        Err(e) if e.contains("couldn't find remote ref") => Ok(()),
        r => r,
    }
}

/// Moves `refs/gate/bases` to a commit listing everything it already lists, everything
/// `refs/gate/bases-remote` lists, and each id in `ids` this repo has or `get` can supply.
/// Never drops an id. Leaves the ref alone when that adds nothing (and the remote tip is
/// already in its history). Compare-and-swap: retried when someone else moved the ref.
fn union_bases(repo: &Path, ids: &[&str], get: &dyn Fn(&str) -> Option<String>) -> Result<(), String> {
    for _ in 0..TRIES {
        let local = tip(repo, BASES_REF);
        let remote = tip(repo, REMOTE_REF);
        let had = listed(repo, local.as_deref())?;
        let mut names = had.clone();
        names.extend(listed(repo, remote.as_deref())?);
        // the remote tip needs to be a parent unless the local tip already has it in its history
        let remote_parent = match (&remote, &local) {
            (Some(r), Some(l)) if r == l => None,
            (Some(r), Some(l)) => {
                let merged = git(repo, &["merge-base", "--is-ancestor", r, l], None).is_ok();
                (!merged).then(|| r.clone())
            }
            (r, _) => r.clone(),
        };
        let new: Vec<&str> = ids.iter().copied().filter(|h| is_blob_id(h) && !names.contains(*h)).collect();
        if !new.is_empty() {
            // One git process answers which of them git already has.
            let query: String = new.iter().map(|h| format!("{h}\n")).collect();
            let answer = git(repo, &["cat-file", "--batch-check=%(objectname)"], Some(query.as_bytes()))?;
            let have: HashSet<String> =
                String::from_utf8_lossy(&answer).lines().filter(|l| !l.ends_with("missing")).map(String::from).collect();
            for h in new {
                if !have.contains(h) {
                    // Not in git and not in the cache: another machine's base this one never saw.
                    // It stays listed wherever it already is; this commit can't hold it.
                    let Some(text) = get(h) else { continue };
                    let id = git(repo, &["hash-object", "-w", "--stdin"], Some(text.as_bytes()))?;
                    if String::from_utf8_lossy(&id).trim() != h {
                        return Err(format!("git stored {h} under another id"));
                    }
                }
                names.insert(h.to_string());
            }
        }
        if (names == had && remote_parent.is_none()) || names.is_empty() {
            return Ok(());
        }
        let tree: String = names.iter().map(|h| format!("100644 blob {h}\t{h}\n")).collect();
        let tree_id = git(repo, &["mktree"], Some(tree.as_bytes()))?;
        let tree_id = String::from_utf8_lossy(&tree_id).trim().to_string();
        let mut args: Vec<&str> = vec!["-c", "user.name=gate", "-c", "user.email=gate@localhost", "commit-tree", &tree_id];
        for p in local.iter().chain(remote_parent.iter()) {
            args.extend(["-p", p.as_str()]);
        }
        args.extend(["-m", "gate: bases in use"]);
        let commit = git(repo, &args, None)?;
        let commit = String::from_utf8_lossy(&commit).trim().to_string();
        if git(repo, &["update-ref", BASES_REF, &commit, local.as_deref().unwrap_or(NO_REF)], None).is_ok() {
            return Ok(());
        }
        // someone else moved the ref meanwhile: union again on top of theirs
    }
    Err(format!("{BASES_REF} kept changing while gate updated it"))
}

/// Fetches origin's bases, unions them in, and pushes the result (never forced). A rejected
/// push means someone else pushed first: fetch, union and push again.
fn share_bases(repo: &Path, limit: Duration) -> Result<(), String> {
    let mut last = String::new();
    for _ in 0..TRIES {
        fetch_bases(repo, limit)?;
        union_bases(repo, &[], &|_| None)?;
        if tip(repo, BASES_REF).is_none() {
            return Ok(());
        }
        match git_net(repo, &["push", "--quiet", "origin", &format!("{BASES_REF}:{BASES_REF}")], limit) {
            Ok(()) => return Ok(()),
            Err(e) => last = e,
        }
    }
    Err(last)
}

impl Objects {
    /// The store for a project file: its folder's `.gate/objects`, plus the git repo it's in.
    pub fn for_project(project_file: &Path, share: bool) -> Self {
        let folder = project_file.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        let repo = git(folder, &["rev-parse", "--show-toplevel"], None)
            .ok()
            .map(|o| PathBuf::from(String::from_utf8_lossy(&o).trim()));
        Self::new(folder.join(".gate").join("objects"), repo, share)
    }

    pub fn new(dir: PathBuf, repo: Option<PathBuf>, share: bool) -> Self {
        Self { dir, repo, share, last_fetch: Mutex::new(None) }
    }

    pub fn put(&self, text: &str) -> Result<String, String> {
        let h = hash(text);
        let p = self.dir.join(&h);
        if !p.exists() {
            fs::create_dir_all(&self.dir).map_err(|e| e.to_string())?;
            fs::write(&p, text).map_err(|e| format!("write {}: {e}", p.display()))?;
        }
        Ok(h)
    }

    pub fn get(&self, h: &str) -> Option<String> {
        if h.is_empty() || !h.chars().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        if let Ok(t) = fs::read_to_string(self.dir.join(h)) {
            return Some(t);
        }
        // Only git blob ids can be in git; the old 16-digit stamps live in the cache alone.
        if !is_blob_id(h) {
            return None;
        }
        let repo = self.repo.as_ref()?;
        let read = || git(repo, &["cat-file", "blob", h], None).ok().and_then(|b| String::from_utf8(b).ok());
        if let Some(t) = read() {
            return Some(t);
        }
        // Another machine may have shared it since: fetch, but at most once every FETCH_EVERY
        // (counted from the attempt, so an unreachable origin doesn't stall every plan).
        let due = {
            let mut last = self.last_fetch.lock().unwrap_or_else(|e| e.into_inner());
            match *last {
                Some(t) if t.elapsed() < FETCH_EVERY => false,
                _ => {
                    *last = Some(Instant::now());
                    true
                }
            }
        };
        if due && fetch_bases(repo, NET_TIMEOUT).is_ok() {
            // cat-file reads any object present, so the fetched side ref is enough
            return read();
        }
        None
    }

    /// Makes every base in `stamps` reachable from `refs/gate/bases` (so git never collects it),
    /// adding to what the ref already lists (and what origin's copy listed when last fetched),
    /// never replacing it. When sharing, a background thread then fetches origin's bases,
    /// unions them in and pushes (never forced). Stamps that aren't git blob ids are skipped.
    pub fn keep(&self, stamps: &BTreeSet<String>) -> Result<(), String> {
        self.keep_with(stamps, true)
    }

    fn keep_with(&self, stamps: &BTreeSet<String>, background: bool) -> Result<(), String> {
        let Some(repo) = &self.repo else { return Ok(()) };
        let ids: Vec<&str> = stamps.iter().map(String::as_str).filter(|h| is_blob_id(h)).collect();
        union_bases(repo, &ids, &|h| self.get(h))?;
        if self.share {
            if background {
                let repo = repo.clone();
                std::thread::spawn(move || {
                    if let Err(e) = share_bases(&repo, NET_TIMEOUT) {
                        eprintln!("gate: couldn't share bases: {e}");
                    }
                });
            } else {
                share_bases(repo, NET_TIMEOUT)?;
            }
        }
        Ok(())
    }
}

/// `git merge-file`: Ok(merged) or Err(number of conflicting hunks, or an error).
pub fn merge3(tmp: &std::path::Path, base: &str, studio: &str, project: &str) -> Result<String, String> {
    merge3_clashes(tmp, base, studio, project).map_err(|c| c.why)
}

/// Why a three-way merge failed: `why` ("N conflicting changes", or an error running git), and
/// for clashes each one (`conflicts`, the first `MAX_CONFLICTS`; `more` counts the rest).
#[derive(Debug, Default)]
pub struct MergeClash {
    pub why: String,
    pub conflicts: Vec<Conflict>,
    pub more: usize,
}

/// Long conflict markers, so a script line like `=======` never reads as one.
const MARKER: usize = 41;

/// `git merge-file`: Ok(merged) or Err with every clash, each side's text from git's own
/// `--diff3` conflict markers (and the Studio line it starts at).
pub fn merge3_clashes(tmp: &std::path::Path, base: &str, studio: &str, project: &str) -> Result<String, MergeClash> {
    let fail = |why: String| MergeClash { why, ..Default::default() };
    fs::create_dir_all(tmp).map_err(|e| fail(e.to_string()))?;
    // unique per call: plans (and tests) may merge at the same time in one process
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = format!("{}-{}", std::process::id(), NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
    let files = [("studio", studio), ("base", base), ("project", project)].map(|(k, t)| {
        let p = tmp.join(format!("merge-{n}-{k}"));
        (p, t)
    });
    for (p, t) in &files {
        fs::write(p, t).map_err(|e| fail(e.to_string()))?;
    }
    let merge = |extra: &[&str]| {
        Command::new("git")
            .args(["merge-file", "-p"])
            .args(extra)
            .args(["-L", "studio", "-L", "base", "-L", "project"])
            .args(files.iter().map(|(p, _)| p))
            .output()
            .map_err(|e| format!("could not run git merge-file: {e}"))
    };
    // The merge itself, as always. Only a clash runs it again with --diff3 to show the clashes:
    // --diff3 merges less finely, so it never decides what gets merged.
    let result = match merge(&[]) {
        Err(e) => Err(fail(e)),
        Ok(out) => match out.status.code() {
            Some(0) => Ok(String::from_utf8_lossy(&out.stdout).into_owned()),
            Some(c) if c > 0 => {
                let text = merge(&["--diff3", &format!("--marker-size={MARKER}")])
                    .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                    .unwrap_or_default();
                let (hunks, ours) = diff3_hunks(&text);
                // git's exit code is capped (at 127); the markers aren't
                let count = (c as usize).max(hunks.len());
                let lines = studio_lines(&files[0].0, &ours, &hunks);
                let mut conflicts: Vec<Conflict> =
                    hunks.iter().zip(lines).map(|(h, line)| h.conflict(line)).collect();
                let more = conflicts.len().saturating_sub(MAX_CONFLICTS);
                conflicts.truncate(MAX_CONFLICTS);
                Err(MergeClash {
                    why: format!("{count} conflicting change{}", if count == 1 { "" } else { "s" }),
                    conflicts,
                    more,
                })
            }
            _ => Err(fail(format!("git merge-file failed: {}", String::from_utf8_lossy(&out.stderr).trim()))),
        },
    };
    for (p, _) in &files {
        let _ = fs::remove_file(p);
    }
    result
}

/// One clash read from `--diff3` output: each side's lines (with their newlines), and where it
/// starts in the output with every clash taken as Studio's side (1-based).
#[derive(Debug)]
struct Hunk {
    at: usize,
    studio: Vec<String>,
    base: Vec<String>,
    project: Vec<String>,
}

impl Hunk {
    fn conflict(&self, line: usize) -> Conflict {
        let mut trimmed = false;
        let mut side = |lines: &[String]| {
            let mut t = String::new();
            for (i, l) in lines.iter().enumerate() {
                if i == MAX_SIDE_LINES {
                    trimmed = true;
                    break;
                }
                let body = l.strip_suffix('\n').unwrap_or(l);
                if body.chars().count() > MAX_LINE_CHARS {
                    trimmed = true;
                    t.extend(body.chars().take(MAX_LINE_CHARS));
                    t.push_str(&l[body.len()..]);
                } else {
                    t.push_str(l);
                }
            }
            t
        };
        let (base, studio, git) = (side(&self.base), side(&self.studio), side(&self.project));
        Conflict { line, base, studio, git, trimmed }
    }
}

/// The clashes in `git merge-file --diff3 --marker-size=MARKER` output, in order. git puts
/// every marker on a line of its own (it ends a side's last line with a newline if the file
/// didn't), and a marker is exactly MARKER marker characters then, for all but `=`, a space and
/// the label, so script text can't pose as one. Also returns the output with every clash taken
/// as Studio's side.
fn diff3_hunks(text: &str) -> (Vec<Hunk>, String) {
    let markers = [
        format!("{} studio", "<".repeat(MARKER)),
        format!("{} base", "|".repeat(MARKER)),
        "=".repeat(MARKER),
        format!("{} project", ">".repeat(MARKER)),
    ];
    let mut hunks = vec![];
    // 0 outside a clash, 1 Studio's side, 2 base, 3 the project's
    let mut state = 0;
    let mut cur = Hunk { at: 0, studio: vec![], base: vec![], project: vec![] };
    // the output with every clash taken as Studio's side, and its lines so far
    let mut ours_text = String::new();
    let mut ours = 0usize;
    for line in text.split_inclusive('\n') {
        let body = line.strip_suffix('\n').unwrap_or(line);
        let body = body.strip_suffix('\r').unwrap_or(body);
        if body != markers[state] {
            match state {
                0 => {
                    ours += 1;
                    ours_text.push_str(line);
                }
                1 => cur.studio.push(line.to_string()),
                2 => cur.base.push(line.to_string()),
                _ => cur.project.push(line.to_string()),
            }
            continue;
        }
        state = (state + 1) % 4;
        match state {
            1 => cur.at = ours + 1,
            0 => {
                ours += cur.studio.len();
                ours_text.extend(cur.studio.iter().map(String::as_str));
                let next = Hunk { at: 0, studio: vec![], base: vec![], project: vec![] };
                hunks.push(std::mem::replace(&mut cur, next));
            }
            _ => {}
        }
    }
    (hunks, ours_text)
}

/// Each hunk's first line in Studio's text (`studio_file`). The merge's text around the clashes
/// also carries the project's changes that merged cleanly, which can add or drop lines, so the
/// output's line is mapped back to Studio's through `git diff` of Studio's text against the
/// output with every clash taken as Studio's side. Falls back to the output's line if git can't.
fn studio_lines(studio_file: &Path, ours: &str, hunks: &[Hunk]) -> Vec<usize> {
    let fallback = || hunks.iter().map(|h| h.at).collect();
    if hunks.is_empty() {
        return vec![];
    }
    let p = studio_file.with_extension("ours");
    if fs::write(&p, ours).is_err() {
        return fallback();
    }
    let out = Command::new("git")
        .args(["diff", "--no-index", "-U0", "--no-color", "--no-ext-diff", "--no-textconv", "--"])
        .args([studio_file, &p])
        .output();
    let _ = fs::remove_file(&p);
    let Ok(out) = out else { return fallback() };
    // exit 1: they differ (the usual case: the project's clean changes); 0: the same
    if !matches!(out.status.code(), Some(0 | 1)) {
        return fallback();
    }
    let ranges = diff_ranges(&String::from_utf8_lossy(&out.stdout));
    hunks.iter().map(|h| old_line(&ranges, h.at)).collect()
}

/// `@@ -a,b +c,d @@` headers of a `-U0` diff: (a, b, c, d).
fn diff_ranges(diff: &str) -> Vec<(usize, usize, usize, usize)> {
    let range = |r: &str| -> Option<(usize, usize)> {
        let mut it = r.splitn(2, ',');
        let start = it.next()?.parse().ok()?;
        let len = it.next().map_or(Some(1), |n| n.parse().ok())?;
        Some((start, len))
    };
    diff.lines()
        .filter_map(|l| {
            let rest = l.strip_prefix("@@ -")?;
            let (old, rest) = rest.split_once(" +")?;
            let new = rest.split(' ').next()?;
            let ((a, b), (c, d)) = (range(old)?, range(new)?);
            Some((a, b, c, d))
        })
        .collect()
}

/// The old file's line for line `q` of the new one, given a `-U0` diff's ranges.
fn old_line(ranges: &[(usize, usize, usize, usize)], q: usize) -> usize {
    let mut shift: isize = 0;
    for &(a, b, c, d) in ranges {
        if d > 0 && (c..c + d).contains(&q) {
            // inside a changed run (the diff lined things up differently): its start
            return if b == 0 { a + 1 } else { a };
        }
        let before = if d == 0 { c < q } else { c + d <= q };
        if before {
            shift += d as isize - b as isize;
        }
    }
    (q as isize - shift).max(1) as usize
}

/// Why the live script `l` may not be replaced by an instance of class `want` (a Folder, or a
/// script of another class whose text is `desired`), or None when it may: gate wrote it and
/// nobody edited it since, or Studio already holds the project's text. Like a put, `--force`
/// drops a Studio edit and `--adopt` (or `--force`) takes over a script gate didn't write.
fn swap_refusal(l: &ScriptMsg, want: &str, desired: Option<&str>, opts: PushOpts) -> Option<String> {
    let same = desired == Some(l.source.as_str());
    match &l.stamp {
        Some(s) if stamp_matches(s, &l.source) || same || opts.force => None,
        Some(_) => Some(format!(
            "is a {} in Studio but the project wants a {want}, and it was edited in Studio since gate \
             wrote it; bring the edit into the project and push again (--force replaces it and loses the edit)",
            l.class()
        )),
        None if same || opts.adopt || opts.force => None,
        None => Some(format!(
            "is a {} in Studio but the project wants a {want}, and gate didn't write it \
             (gate push --adopt replaces it)",
            l.class()
        )),
    }
}

fn names(s: &ScriptMsg) -> Vec<String> {
    s.chain.iter().map(|l| l.name.clone()).collect()
}

/// The plan for one push. `live` is the mirror's view of the place.
pub fn plan(desired: &Desired, live: &Place, objects: &Objects, opts: PushOpts) -> PlanOut {
    let mut out = PlanOut::default();
    // live scripts by path; prefer the stamped one when names repeat
    let mut by_path: HashMap<Vec<String>, &ScriptMsg> = HashMap::new();
    for s in live.scripts.values() {
        let p = names(s);
        let keep = match by_path.get(&p) {
            Some(old) => old.stamp.is_none() && s.stamp.is_some(),
            None => true,
        };
        if keep {
            by_path.insert(p, s);
        }
    }
    out.keep.extend(live.scripts.values().filter_map(|s| s.stamp.clone()));
    // containers known to exist: every ancestor of a live script, and every reported folder
    // with its ancestors
    let mut known: BTreeSet<Vec<String>> = BTreeSet::new();
    // the class a script's chain gives each container
    let mut chain_class: HashMap<Vec<String>, &str> = HashMap::new();
    for s in live.scripts.values() {
        let p = names(s);
        for i in 1..p.len() {
            known.insert(p[..i].to_vec());
            chain_class.insert(p[..i].to_vec(), s.chain[i - 1].class.as_str());
        }
    }
    // reported folders by path; prefer gate's when names repeat
    let mut folders: HashMap<Vec<String>, &FolderMsg> = HashMap::new();
    for f in live.folders.values() {
        let p = f.path();
        for i in 1..=p.len() {
            known.insert(p[..i].to_vec());
        }
        if folders.get(&p).is_none_or(|old| !old.gate && f.gate) {
            folders.insert(p, f);
        }
    }
    let in_mount = |path: &Vec<String>| desired.mounts.iter().any(|m| path.starts_with(m) && path != m);

    let mut puts = vec![];
    // Containers the project wants where Studio has a script: (path, why). Nothing is sent
    // for them or for anything the project has inside them.
    let mut blocked: Vec<(Vec<String>, String)> = vec![];
    for (path, want) in &desired.insts {
        let dotted = path.join(".");
        // insts is sorted, so a blocked container comes before everything inside it
        if let Some((outer, why)) = blocked.iter().find(|(b, _)| path.starts_with(b)) {
            out.refused.push(Refusal { path: dotted, reason: format!("is inside {}, which {why}", outer.join(".")), ..Default::default() });
            continue;
        }
        let Some(source) = &want.source else {
            if let Some(l) = by_path.get(path) {
                // An index file went (init.luau, index.ts): the script becomes a Folder, its
                // children moved into it, when gate wrote it and nobody edited it since.
                let refusal = if want.class != "Folder" {
                    Some(format!("is a {} script in Studio but the project wants a {}", l.class(), want.class))
                } else {
                    swap_refusal(l, &want.class, None, opts)
                };
                match refusal {
                    None => out.ops.push(Op::Swap {
                        path: path.clone(),
                        from: l.class().to_string(),
                        class: want.class.clone(),
                        source: None,
                        stamp: None,
                        expect: Some(l.source.clone()),
                    }),
                    Some(why) => {
                        out.refused.push(Refusal { path: dotted, reason: why.clone(), ..Default::default() });
                        blocked.push((path.clone(), why));
                    }
                }
            } else if let Some(f) = folders.get(path).filter(|f| f.class() != want.class) {
                // a class change gate doesn't make (it would mean deleting the old container)
                out.refused.push(Refusal {
                    path: dotted,
                    reason: format!("is a {} in Studio but the project wants a {}", f.class(), want.class),
                    ..Default::default()
                });
            } else if !folders.contains_key(path) && chain_class.get(path).is_none_or(|c| *c == want.class) {
                // Missing, or known only as a link on a script's chain (made by hand or by gate
                // 0.2.x, unmarked): the op creates it, or finds it and adopts it when it holds
                // nothing but gate's. Either way the plugin reports it from then on. (A container
                // of another class is left alone, as before: the op could only fail.)
                out.ops.push(Op::Dir { path: path.clone(), class: want.class.clone() });
            }
            continue;
        };
        // A gate Folder where the project now has a script (an index file appeared: init.luau,
        // index.ts): swapped for the script, its children moved into it.
        let swap_folder = !by_path.contains_key(path)
            && folders.get(path).is_some_and(|f| f.gate && f.class() == "Folder" && !f.extras);
        if !by_path.contains_key(path) && known.contains(path) && !swap_folder {
            // a container gate didn't make (or one carrying attributes or tags): a Put (expect
            // None) could only fail
            let why = match folders.get(path) {
                Some(f) if f.gate && f.class() == "Folder" => "carries attributes or tags gate didn't set; move them off it in Studio, then push again",
                _ => "only a Folder gate created becomes a script; ask the person to delete or replace it in Studio, then push again",
            };
            out.refused.push(Refusal {
                path: dotted,
                reason: format!("is a container in Studio but the project wants a {} ({why})", want.class),
                ..Default::default()
            });
            continue;
        }
        let stamp = match objects.put(source) {
            Ok(h) => {
                out.keep.insert(h.clone());
                h
            }
            Err(e) => {
                out.refused.push(Refusal { path: dotted, reason: format!("couldn't keep a copy to merge with later: {e}"), ..Default::default() });
                continue;
            }
        };
        let put = |text: String, expect: Option<String>| Op::Put {
            path: path.clone(),
            class: want.class.clone(),
            source: text,
            stamp: stamp.clone(),
            expect,
        };
        if swap_folder {
            puts.push(Op::Swap {
                path: path.clone(),
                from: "Folder".into(),
                class: want.class.clone(),
                source: Some(source.clone()),
                stamp: Some(stamp.clone()),
                expect: None,
            });
            continue;
        }
        let Some(l) = by_path.get(path) else {
            puts.push(put(source.clone(), None));
            continue;
        };
        if l.class() != want.class {
            // Script <-> LocalScript <-> ModuleScript (foo.server.ts became foo.client.ts, say):
            // a new script of the new class takes the old one's place and children.
            match swap_refusal(l, &want.class, Some(source), opts) {
                None => puts.push(Op::Swap {
                    path: path.clone(),
                    from: l.class().to_string(),
                    class: want.class.clone(),
                    source: Some(source.clone()),
                    stamp: Some(stamp.clone()),
                    expect: Some(l.source.clone()),
                }),
                Some(why) => out.refused.push(Refusal { path: dotted, reason: why, ..Default::default() }),
            }
            continue;
        }
        let expect = Some(l.source.clone());
        match &l.stamp {
            Some(s) if stamp_matches(s, &l.source) => {
                // untouched in Studio since gate wrote it
                if *s == stamp {
                    out.unchanged += 1;
                } else {
                    puts.push(put(source.clone(), expect));
                }
            }
            Some(s) => {
                // edited in Studio since gate wrote it
                if l.source == *source || opts.force {
                    puts.push(put(source.clone(), expect));
                } else if *s == stamp {
                    // the project didn't change; keep Studio's edit as it is
                    out.unchanged += 1;
                } else {
                    // Legacy bases were stored as the raw file, CRLF on Windows; Studio holds LF.
                    let base = objects
                        .get(s)
                        .map(|b| if s.len() == LEGACY_STAMP_LEN { b.replace("\r\n", "\n") } else { b });
                    match base {
                        // only the line endings differ: untouched, like the first arm
                        Some(base) if base == l.source => puts.push(put(source.clone(), expect)),
                        Some(base) => match merge3_clashes(&objects.dir.join("tmp"), &base, &l.source, source) {
                            Ok(m) => {
                                out.merged.push(dotted);
                                puts.push(put(m, expect));
                            }
                            Err(c) => out.refused.push(Refusal {
                                path: dotted,
                                reason: format!("edited in Studio and in the project: {}", c.why),
                                conflicts: c.conflicts,
                                more_conflicts: c.more,
                            }),
                        },
                        None => out.refused.push(Refusal {
                            path: dotted,
                            reason: "edited in Studio, and this computer has no copy of what gate wrote to merge with"
                                .into(),
                            ..Default::default()
                        }),
                    }
                }
            }
            None => {
                if l.source == *source || opts.adopt || opts.force {
                    puts.push(put(source.clone(), expect));
                } else {
                    out.refused.push(Refusal {
                        path: dotted,
                        reason: "already in Studio and gate didn't write it (gate push --adopt replaces it)".into(),
                        ..Default::default()
                    });
                }
            }
        }
    }

    // deletions: only stamped scripts inside a $path mount that the project no longer has
    let mut dels = vec![];
    // ids of the scripts this push deletes
    let mut going: HashSet<u64> = HashSet::new();
    for (path, l) in &by_path {
        if desired.insts.contains_key(path) || !in_mount(path) {
            continue;
        }
        let Some(s) = &l.stamp else { continue };
        if stamp_matches(s, &l.source) || opts.force {
            going.insert(l.id);
            dels.push(Op::Del { path: path.clone(), expect: l.source.clone() });
        } else {
            out.refused.push(Refusal {
                path: path.join("."),
                reason: "removed from the project but edited in Studio; left in place".into(),
                ..Default::default()
            });
        }
    }

    // folders gate created that the project no longer has: deepest first, so a folder goes
    // only when everything in it goes too (its scripts deleted above, its folders here)
    let mut by_depth: Vec<&FolderMsg> = live.folders.values().collect();
    by_depth.sort_by(|a, b| b.chain.len().cmp(&a.chain.len()).then(a.id.cmp(&b.id)));
    let mut gone: HashSet<u64> = HashSet::new();
    for f in by_depth {
        let p = f.path();
        if !f.gate || f.class() != "Folder" || desired.insts.contains_key(&p) || !in_mount(&p) {
            continue;
        }
        // a same-named sibling: the plugin resolves the path to the one reported here
        if folders.get(&p).map(|r| r.id) != Some(f.id) {
            continue;
        }
        if f.foreign {
            out.refused.push(Refusal {
                path: p.join("."),
                reason: "removed from the project but holds or carries things gate didn't write; left in place".into(),
                ..Default::default()
            });
            continue;
        }
        let under = |q: &[String]| q.len() > p.len() && q.starts_with(&p);
        // Scripts or folders that stay keep it. Those are reported where they stand (refused
        // scripts) or are someone else's, so the folder itself isn't reported.
        let stays = live.scripts.values().any(|s| !going.contains(&s.id) && under(&names(s)))
            || live.folders.values().any(|g| !gone.contains(&g.id) && under(&g.path()));
        if stays {
            continue;
        }
        gone.insert(f.id);
        dels.push(Op::Rmdir { path: p });
    }

    // containers first (shallow to deep), then scripts (shallow to deep), deletions deepest first
    let depth = |op: &Op| op.path().len();
    let key = |op: &Op| op.path().to_vec();
    // a container and a script both live in one shallow-to-deep order, since a script with
    // children (init) must exist before its children
    let mut creates: Vec<Op> = out.ops.drain(..).chain(puts).collect();
    creates.sort_by(|a, b| depth(a).cmp(&depth(b)).then(key(a).cmp(&key(b))));
    dels.sort_by(|a, b| depth(b).cmp(&depth(a)).then(key(a).cmp(&key(b))));
    out.ops = creates.into_iter().chain(dels).collect();
    out.refused.extend(clash_refusals(&desired.clashes));
    out.refused.sort_by(|a, b| a.path.cmp(&b.path));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::{FolderMsg, Link, ScriptMsg};
    use crate::project::DInst;

    fn objects() -> Objects {
        let d = std::env::temp_dir().join(format!("gate-objects-{}-{:?}", std::process::id(), std::thread::current().id()));
        let _ = fs::remove_dir_all(&d);
        Objects::new(d, None, false)
    }

    fn desired(items: &[(&str, &str, Option<&str>)]) -> Desired {
        let mut d = Desired::default();
        d.mounts.push(vec!["ReplicatedStorage".into(), "TS".into()]);
        for (p, class, src) in items {
            d.insts.insert(
                p.split('.').map(String::from).collect(),
                DInst { class: class.to_string(), source: src.map(String::from), file: None },
            );
        }
        d
    }

    fn live(items: &[(u64, &str, &str, &str, Option<String>)]) -> Place {
        let mut place = Place::default();
        for (id, p, class, src, stamp) in items {
            let parts: Vec<&str> = p.split('.').collect();
            let chain = parts
                .iter()
                .enumerate()
                .map(|(i, n)| Link {
                    id: if i + 1 == parts.len() { *id } else { 1000 + i as u64 },
                    name: n.to_string(),
                    class: if i + 1 == parts.len() { class.to_string() } else { "Folder".into() },
                })
                .collect();
            place
                .upsert(ScriptMsg { id: *id, chain, run_context: None, stamp: stamp.clone(), source: src.to_string() })
                .unwrap();
        }
        place
    }

    fn kinds(p: &PlanOut) -> Vec<String> {
        p.ops
            .iter()
            .map(|o| {
                let k = match o {
                    Op::Dir { .. } => "dir",
                    Op::Put { .. } => "put",
                    Op::Del { .. } => "del",
                    Op::Rmdir { .. } => "rmdir",
                    Op::Swap { from, class, .. } => return format!("swap {from}->{class} {}", o.path().join(".")),
                };
                format!("{k} {}", o.path().join("."))
            })
            .collect()
    }

    /// Adds reported folders: (id, dotted path, gate, foreign). Ancestor links get ids from the
    /// same scheme as `live`, so a folder and a script under it agree.
    fn with_folders(place: Place, items: &[(u64, &str, bool, bool)]) -> Place {
        let items: Vec<(u64, &str, bool, bool, bool)> = items.iter().map(|&(i, p, g, f)| (i, p, g, f, f)).collect();
        with_folders_x(place, &items)
    }

    /// `with_folders` with `extras` given apart from `foreign`: (id, dotted path, gate,
    /// foreign, extras).
    fn with_folders_x(mut place: Place, items: &[(u64, &str, bool, bool, bool)]) -> Place {
        for (id, p, gate, foreign, extras) in items {
            let parts: Vec<&str> = p.split('.').collect();
            let chain = parts
                .iter()
                .enumerate()
                .map(|(i, n)| Link {
                    id: if i + 1 == parts.len() { *id } else { 1000 + i as u64 },
                    name: n.to_string(),
                    class: if i == 0 { n.to_string() } else { "Folder".into() },
                })
                .collect();
            place.upsert_folder(FolderMsg { id: *id, chain, gate: *gate, foreign: *foreign, extras: *extras }).unwrap();
        }
        place
    }

    #[test]
    fn reported_folders_need_no_dir_op() {
        let o = objects();
        let d = desired(&[
            ("ReplicatedStorage.TS", "Folder", None),
            ("ReplicatedStorage.TS.include", "Folder", None),
            ("ReplicatedStorage.TS.include.generated", "Folder", None),
            ("ReplicatedStorage.TS.rules", "Folder", None),
        ]);
        // generated holds no scripts; TS and include are reported too (gate's or found by a dir op)
        let l = with_folders(
            Place::default(),
            &[
                (1, "ReplicatedStorage.TS", true, false),
                (2, "ReplicatedStorage.TS.include", false, false),
                (3, "ReplicatedStorage.TS.include.generated", true, false),
            ],
        );
        let p = plan(&d, &l, &o, PushOpts::default());
        assert_eq!(kinds(&p), vec!["dir ReplicatedStorage.TS.rules"]);
        assert!(p.refused.is_empty(), "{:?}", p.refused);
        // a reported folder of another class than the project wants is refused, not re-created
        let d = desired(&[("ReplicatedStorage.TS", "Configuration", None)]);
        let p = plan(&d, &l, &o, PushOpts::default());
        assert!(!kinds(&p).iter().any(|k| k.starts_with("dir")), "{:?}", p.ops);
        assert!(p.refused[0].reason.contains("is a Folder in Studio but the project wants a Configuration"), "{:?}", p.refused);
    }

    #[test]
    fn container_of_another_class_on_a_chain_gets_no_dir_op() {
        let o = objects();
        let s = Some(o.put("x").unwrap());
        let d = desired(&[("ReplicatedStorage.TS", "Folder", None), ("ReplicatedStorage.TS.A", "ModuleScript", Some("x"))]);
        let mut l = live(&[(1, "ReplicatedStorage.TS.A", "ModuleScript", "x", s)]);
        l.scripts.get_mut(&1).unwrap().chain[1].class = "Configuration".into();
        let p = plan(&d, &l, &o, PushOpts::default());
        assert!(p.ops.is_empty(), "{:?}", p.ops);
    }

    #[test]
    fn removed_package_deletes_its_scripts_then_its_gate_folders() {
        let o = objects();
        let s = Some(o.put("x").unwrap());
        let d = desired(&[("ReplicatedStorage.TS", "Folder", None)]);
        let l = live(&[
            (10, "ReplicatedStorage.TS.pkg.src.A", "ModuleScript", "x", s.clone()),
            (11, "ReplicatedStorage.TS.pkg.B", "ModuleScript", "x", s.clone()),
        ]);
        let l = with_folders(
            l,
            &[
                (1, "ReplicatedStorage.TS", true, false),
                (2, "ReplicatedStorage.TS.pkg", true, false),
                (3, "ReplicatedStorage.TS.pkg.src", true, false),
                (4, "ReplicatedStorage.TS.pkg.empty", true, false),
                (5, "ReplicatedStorage.TS.pkg.empty.deeper", true, false),
            ],
        );
        let p = plan(&d, &l, &o, PushOpts::default());
        assert!(p.refused.is_empty(), "{:?}", p.refused);
        assert_eq!(
            kinds(&p),
            vec![
                "rmdir ReplicatedStorage.TS.pkg.empty.deeper",
                "del ReplicatedStorage.TS.pkg.src.A",
                "del ReplicatedStorage.TS.pkg.B",
                "rmdir ReplicatedStorage.TS.pkg.empty",
                "rmdir ReplicatedStorage.TS.pkg.src",
                "rmdir ReplicatedStorage.TS.pkg",
            ]
        );
    }

    #[test]
    fn folders_gate_did_not_make_or_that_hold_others_things_stay() {
        let o = objects();
        let s = Some(o.put("x").unwrap());
        let d = desired(&[("ReplicatedStorage.TS", "Folder", None)]);
        let l = live(&[
            // edited in Studio: refused, and keeps its folder without a second refusal
            (10, "ReplicatedStorage.TS.edited.A", "ModuleScript", "x edited", s.clone()),
            // someone else's script: stays silently, and keeps its folder
            (11, "ReplicatedStorage.TS.theirs.B", "ModuleScript", "mine", None),
        ]);
        let l = with_folders(
            l,
            &[
                (7, "ReplicatedStorage.TS", true, false),
                (1, "ReplicatedStorage.TS.edited", true, false),
                (2, "ReplicatedStorage.TS.theirs", true, false),
                // a Part (or an attribute) in it: refused, and its parent stays
                (3, "ReplicatedStorage.TS.outer", true, false),
                (4, "ReplicatedStorage.TS.outer.parts", true, true),
                // never marked (by hand, or gate 0.2.x)
                (5, "ReplicatedStorage.TS.handmade", false, false),
                // outside every $path mount
                (6, "ReplicatedStorage.Elsewhere", true, false),
            ],
        );
        let p = plan(&d, &l, &o, PushOpts::default());
        assert!(p.ops.is_empty(), "{:?}", p.ops);
        let refused: Vec<&str> = p.refused.iter().map(|r| r.path.as_str()).collect();
        assert_eq!(refused, vec!["ReplicatedStorage.TS.edited.A", "ReplicatedStorage.TS.outer.parts"]);
        assert!(p.refused[1].reason.contains("didn't write"), "{:?}", p.refused);
        // --force deletes the edited script, and then its folder can go
        let p = plan(&d, &l, &o, PushOpts { adopt: false, force: true });
        assert_eq!(kinds(&p), vec!["del ReplicatedStorage.TS.edited.A", "rmdir ReplicatedStorage.TS.edited"]);
    }

    #[test]
    fn a_gate_folder_inside_a_script_that_goes_goes_first() {
        let o = objects();
        let s = Some(o.put("x").unwrap());
        let d = desired(&[("ReplicatedStorage.TS", "Folder", None)]);
        let l = live(&[(10, "ReplicatedStorage.TS.mod", "ModuleScript", "x", s)]);
        let l = with_folders(l, &[(1, "ReplicatedStorage.TS", true, false), (2, "ReplicatedStorage.TS.mod.sub", true, false)]);
        let p = plan(&d, &l, &o, PushOpts::default());
        assert_eq!(kinds(&p), vec!["rmdir ReplicatedStorage.TS.mod.sub", "del ReplicatedStorage.TS.mod"]);
    }

    #[test]
    fn same_named_gate_folders_go_one_per_push_and_a_script_in_either_keeps_them() {
        let o = objects();
        let d = desired(&[("ReplicatedStorage.TS", "Folder", None)]);
        let dup = &[
            (3, "ReplicatedStorage.TS", true, false),
            (1, "ReplicatedStorage.TS.dup", true, false),
            (2, "ReplicatedStorage.TS.dup", true, false),
        ];
        let p = plan(&d, &with_folders(Place::default(), dup), &o, PushOpts::default());
        assert_eq!(kinds(&p), vec!["rmdir ReplicatedStorage.TS.dup"]);
        // someone else's script in one of them: the plugin may resolve the path to either, so both stay
        let l = with_folders(live(&[(10, "ReplicatedStorage.TS.dup.Theirs", "ModuleScript", "m", None)]), dup);
        let p = plan(&d, &l, &o, PushOpts::default());
        assert!(p.ops.is_empty() && p.refused.is_empty(), "{:?} {:?}", p.ops, p.refused);
    }

    #[test]
    fn a_folder_the_project_still_has_stays_and_one_it_wants_as_a_script_is_swapped() {
        let o = objects();
        let d = desired(&[("ReplicatedStorage.TS.keep", "Folder", None), ("ReplicatedStorage.TS.now", "ModuleScript", Some("m"))]);
        let l = with_folders(
            Place::default(),
            &[(1, "ReplicatedStorage.TS.keep", true, false), (2, "ReplicatedStorage.TS.now", true, false)],
        );
        let p = plan(&d, &l, &o, PushOpts::default());
        assert!(p.refused.is_empty(), "{:?}", p.refused);
        assert_eq!(kinds(&p), vec!["swap Folder->ModuleScript ReplicatedStorage.TS.now"]);
    }

    #[test]
    fn marked_folder_becomes_a_module_before_its_children_are_written() {
        let o = objects();
        let s = Some(o.put("a").unwrap());
        // index.ts appeared in out/: TS (the $path mount itself) is now a ModuleScript
        let d = desired(&[
            ("ReplicatedStorage.TS", "ModuleScript", Some("return 'index'\n")),
            ("ReplicatedStorage.TS.A", "ModuleScript", Some("a2")),
            ("ReplicatedStorage.TS.sub", "Folder", None),
        ]);
        let l = live(&[(10, "ReplicatedStorage.TS.A", "ModuleScript", "a", s)]);
        // a Part in it (foreign) is fine: children move, they don't die
        let l = with_folders_x(
            l,
            &[(1, "ReplicatedStorage.TS", true, true, false), (2, "ReplicatedStorage.TS.sub", true, false, false)],
        );
        let p = plan(&d, &l, &o, PushOpts::default());
        assert!(p.refused.is_empty(), "{:?}", p.refused);
        assert_eq!(kinds(&p), vec!["swap Folder->ModuleScript ReplicatedStorage.TS", "put ReplicatedStorage.TS.A"]);
        match &p.ops[0] {
            Op::Swap { source, stamp, expect, .. } => {
                assert_eq!(source.as_deref(), Some("return 'index'\n"));
                assert_eq!(stamp.as_deref(), Some(hash("return 'index'\n").as_str()));
                assert_eq!(*expect, None);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn unmarked_or_decorated_folders_are_not_swapped() {
        let o = objects();
        let d = desired(&[
            ("ReplicatedStorage.TS.attrs", "ModuleScript", Some("m")),
            ("ReplicatedStorage.TS.hand", "ModuleScript", Some("m")),
            ("ReplicatedStorage.TS.chain", "ModuleScript", Some("m")),
            ("ReplicatedStorage.TS.model", "ModuleScript", Some("m")),
        ]);
        // chain: known only as the parent of a script (never reported, so not gate's)
        let l = live(&[(10, "ReplicatedStorage.TS.chain.A", "ModuleScript", "a", None)]);
        let mut l = with_folders_x(
            l,
            &[
                (1, "ReplicatedStorage.TS.attrs", true, false, true),
                (2, "ReplicatedStorage.TS.hand", false, false, false),
                (3, "ReplicatedStorage.TS.model", true, false, false),
            ],
        );
        l.folders.get_mut(&3).unwrap().chain[2].class = "Model".into();
        let p = plan(&d, &l, &o, PushOpts { adopt: true, force: true });
        assert!(p.ops.is_empty(), "{:?}", p.ops);
        let refused: Vec<(&str, &str)> = p.refused.iter().map(|r| (r.path.as_str(), r.reason.as_str())).collect();
        assert_eq!(refused.len(), 4, "{refused:?}");
        assert!(refused[0].1.contains("attributes or tags"), "{refused:?}");
        for (_, why) in &refused[1..] {
            assert!(why.contains("is a container in Studio but the project wants a ModuleScript (only a Folder gate created"), "{why}");
        }
    }

    #[test]
    fn clean_script_becomes_a_folder_and_an_edited_one_needs_force() {
        let o = objects();
        let s = Some(o.put("return {}\n").unwrap());
        // init.luau removed: the project wants a Folder where gate put a ModuleScript
        let d = desired(&[
            ("ReplicatedStorage.TS.Lib", "Folder", None),
            ("ReplicatedStorage.TS.Lib.Util", "ModuleScript", Some("util")),
        ]);
        let l = live(&[(1, "ReplicatedStorage.TS.Lib", "ModuleScript", "return {}\n", s.clone())]);
        let p = plan(&d, &l, &o, PushOpts::default());
        assert!(p.refused.is_empty(), "{:?}", p.refused);
        assert_eq!(kinds(&p), vec!["swap ModuleScript->Folder ReplicatedStorage.TS.Lib", "put ReplicatedStorage.TS.Lib.Util"]);
        assert!(matches!(&p.ops[0], Op::Swap { source: None, stamp: None, expect: Some(e), .. } if e == "return {}\n"));
        // edited in Studio: refused (with what's inside), unless --force
        let l = live(&[(1, "ReplicatedStorage.TS.Lib", "ModuleScript", "return { edited = true }\n", s)]);
        let p = plan(&d, &l, &o, PushOpts::default());
        assert!(p.ops.is_empty(), "{:?}", p.ops);
        assert_eq!(p.refused.len(), 2);
        assert!(p.refused[0].reason.contains("edited in Studio") && p.refused[0].reason.contains("--force"), "{:?}", p.refused);
        let p = plan(&d, &l, &o, PushOpts { adopt: false, force: true });
        assert_eq!(kinds(&p), vec!["swap ModuleScript->Folder ReplicatedStorage.TS.Lib", "put ReplicatedStorage.TS.Lib.Util"]);
        assert!(matches!(&p.ops[0], Op::Swap { expect: Some(e), .. } if e == "return { edited = true }\n"));
    }

    #[test]
    fn script_class_change_swaps_when_clean() {
        let o = objects();
        let old = "print('x')\n";
        let s = Some(o.put(old).unwrap());
        // foo.server.luau became foo.client.luau (Script -> LocalScript), same text
        let d = desired(&[("ReplicatedStorage.TS.foo", "LocalScript", Some(old)), ("ReplicatedStorage.TS.foo.Child", "ModuleScript", Some("c"))]);
        let cs = Some(o.put("c").unwrap());
        let l = live(&[(1, "ReplicatedStorage.TS.foo", "Script", old, s.clone()), (2, "ReplicatedStorage.TS.foo.Child", "ModuleScript", "c", cs)]);
        let p = plan(&d, &l, &o, PushOpts::default());
        assert!(p.refused.is_empty(), "{:?}", p.refused);
        assert_eq!(kinds(&p), vec!["swap Script->LocalScript ReplicatedStorage.TS.foo"]);
        assert_eq!(p.unchanged, 1);
        assert!(
            matches!(&p.ops[0], Op::Swap { source: Some(t), stamp: Some(h), expect: Some(e), .. } if t == old && e == old && *h == hash(old))
        );
        // edited in Studio, project text differs: refused unless --force
        let d = desired(&[("ReplicatedStorage.TS.foo", "ModuleScript", Some("return 1\n"))]);
        let l = live(&[(1, "ReplicatedStorage.TS.foo", "Script", "print('edited')\n", s.clone())]);
        let p = plan(&d, &l, &o, PushOpts::default());
        assert!(p.ops.is_empty(), "{:?}", p.ops);
        assert!(p.refused[0].reason.contains("is a Script in Studio but the project wants a ModuleScript, and it was edited"), "{:?}", p.refused);
        let p = plan(&d, &l, &o, PushOpts { adopt: false, force: true });
        assert_eq!(kinds(&p), vec!["swap Script->ModuleScript ReplicatedStorage.TS.foo"]);
        // edited in Studio to exactly the project's text: swapped
        let l = live(&[(1, "ReplicatedStorage.TS.foo", "Script", "return 1\n", s)]);
        let p = plan(&d, &l, &o, PushOpts::default());
        assert_eq!(kinds(&p), vec!["swap Script->ModuleScript ReplicatedStorage.TS.foo"]);
    }

    #[test]
    fn creates_containers_then_scripts() {
        let d = desired(&[
            ("ReplicatedStorage.TS", "Folder", None),
            ("ReplicatedStorage.TS.Lib", "ModuleScript", Some("lib")),
            ("ReplicatedStorage.TS.Lib.Util", "ModuleScript", Some("util")),
        ]);
        let p = plan(&d, &Place::default(), &objects(), PushOpts::default());
        let kinds: Vec<String> = p
            .ops
            .iter()
            .map(|o| match o {
                Op::Dir { path, .. } => format!("dir {}", path.join(".")),
                Op::Put { path, expect, .. } => format!("put {} {}", path.join("."), expect.is_none()),
                Op::Del { path, .. } | Op::Rmdir { path } | Op::Swap { path, .. } => format!("del {}", path.join(".")),
            })
            .collect();
        assert_eq!(
            kinds,
            vec!["dir ReplicatedStorage.TS", "put ReplicatedStorage.TS.Lib true", "put ReplicatedStorage.TS.Lib.Util true"]
        );
    }

    #[test]
    fn clean_update_unchanged_and_delete() {
        let o = objects();
        let old = "return 1\n";
        let s = Some(o.put(old).unwrap());
        let d = desired(&[("ReplicatedStorage.TS.A", "ModuleScript", Some("return 2\n")), ("ReplicatedStorage.TS.B", "ModuleScript", Some(old))]);
        let l = live(&[
            (1, "ReplicatedStorage.TS.A", "ModuleScript", old, s.clone()),
            (2, "ReplicatedStorage.TS.B", "ModuleScript", old, s.clone()),
            (3, "ReplicatedStorage.TS.Gone", "ModuleScript", old, s.clone()),
            (4, "ReplicatedStorage.TS.Theirs", "ModuleScript", "mine", None),
            (5, "ReplicatedStorage.Outside", "ModuleScript", old, s.clone()),
        ]);
        let p = plan(&d, &l, &o, PushOpts::default());
        assert_eq!(p.unchanged, 1);
        assert!(p.refused.is_empty(), "{:?}", p.refused);
        assert_eq!(p.ops.len(), 2, "{:?}", p.ops);
        assert!(matches!(&p.ops[0], Op::Put { path, expect: Some(e), source, .. } if path[2] == "A" && e == old && source == "return 2\n"));
        assert!(matches!(&p.ops[1], Op::Del { path, .. } if path[2] == "Gone"));
    }

    #[test]
    fn studio_edit_is_merged_or_refused() {
        let o = objects();
        let base = "local a = 1\nlocal b = 2\nlocal c = 3\nreturn a + b + c\n";
        let s = Some(o.put(base).unwrap());
        let studio = "local a = 10\nlocal b = 2\nlocal c = 3\nreturn a + b + c\n";
        // project changes a different line: merge keeps both
        let d = desired(&[("ReplicatedStorage.TS.A", "ModuleScript", Some("local a = 1\nlocal b = 2\nlocal c = 30\nreturn a + b + c\n"))]);
        let l = live(&[(1, "ReplicatedStorage.TS.A", "ModuleScript", studio, s.clone())]);
        let p = plan(&d, &l, &o, PushOpts::default());
        assert_eq!(p.merged, vec!["ReplicatedStorage.TS.A"]);
        match &p.ops[0] {
            Op::Put { source, stamp, expect, .. } => {
                assert_eq!(source, "local a = 10\nlocal b = 2\nlocal c = 30\nreturn a + b + c\n");
                assert_eq!(*stamp, hash("local a = 1\nlocal b = 2\nlocal c = 30\nreturn a + b + c\n"));
                assert_eq!(expect.as_deref(), Some(studio));
            }
            other => panic!("{other:?}"),
        }
        // project changes the same line: refused, nothing sent
        let d = desired(&[("ReplicatedStorage.TS.A", "ModuleScript", Some("local a = 5\nlocal b = 2\nlocal c = 3\nreturn a + b + c\n"))]);
        let p = plan(&d, &l, &o, PushOpts::default());
        assert!(p.ops.is_empty());
        assert!(p.refused[0].reason.contains("1 conflicting change"), "{:?}", p.refused);
        assert_eq!(
            p.refused[0].conflicts,
            vec![Conflict {
                line: 1,
                base: "local a = 1\n".into(),
                studio: "local a = 10\n".into(),
                git: "local a = 5\n".into(),
                trimmed: false
            }]
        );
        assert_eq!(p.refused[0].more_conflicts, 0);
        // in JSON, with the empty extras left out
        let j = serde_json::to_value(&p.refused[0]).unwrap();
        assert_eq!(j["conflicts"][0]["studio"], "local a = 10\n", "{j}");
        assert!(j.get("moreConflicts").is_none() && j["conflicts"][0].get("trimmed").is_none(), "{j}");
        // project unchanged: Studio's edit stays
        let d = desired(&[("ReplicatedStorage.TS.A", "ModuleScript", Some(base))]);
        let p = plan(&d, &l, &o, PushOpts::default());
        assert!(p.ops.is_empty() && p.refused.is_empty());
        assert_eq!(p.unchanged, 1);
    }

    fn clash(base: &str, studio: &str, project: &str) -> MergeClash {
        let tmp = std::env::temp_dir().join(format!("gate-clash-{}", std::process::id()));
        merge3_clashes(&tmp, base, studio, project).expect_err("a clash")
    }

    #[test]
    fn clash_lines_are_studios_even_when_the_project_adds_lines_above() {
        let base = "a\nb\nc\nd\ne\nf\n";
        // the project adds two lines at the top (merges cleanly) and changes e; Studio drops b
        // and changes e: the clash is Studio's line 4
        let c = clash(base, "a\nc\nd\nE studio\nf\n", "new 1\nnew 2\na\nb\nc\nd\nE git\nf\n");
        assert_eq!(c.why, "1 conflicting change");
        assert_eq!(c.conflicts.len(), 1, "{c:?}");
        let k = &c.conflicts[0];
        assert_eq!((k.line, k.base.as_str(), k.studio.as_str(), k.git.as_str()), (4, "e\n", "E studio\n", "E git\n"));
        // two clashes, the second after a clean project change that adds lines
        let base = "1\n2\n3\n4\n5\n6\n7\n8\n";
        let c = clash(base, "1s\n2\n3\n4\n5\n6\n7\n8s\n", "1g\n2\n3\n4 more\n4 more\n5\n6\n7\n8g\n");
        let at: Vec<usize> = c.conflicts.iter().map(|k| k.line).collect();
        assert_eq!(at, vec![1, 8], "{c:?}");
        assert_eq!(c.why, "2 conflicting changes");
    }

    #[test]
    fn clash_sides_may_be_empty_lack_a_newline_or_look_like_markers() {
        // Studio deleted the line the project changed
        let c = clash("a\nb\nc\n", "a\nc\n", "a\nB\nc\n");
        let k = &c.conflicts[0];
        assert_eq!((k.line, k.base.as_str(), k.studio.as_str(), k.git.as_str()), (2, "b\n", "", "B\n"));
        // the last line, no newline at the end
        let c = clash("x\nlast", "x\nlast studio", "x\nlast git");
        let k = &c.conflicts[0];
        assert_eq!((k.line, k.base.as_str(), k.studio.as_str(), k.git.as_str()), (2, "last\n", "last studio\n", "last git\n"), "{c:?}");
        // script text that looks like git's usual markers is just text
        let c = clash("a\n=======\nb\n", "a\n=======\nb studio\n", "a\n=======\nb git\n");
        assert_eq!(c.conflicts.len(), 1, "{c:?}");
        assert_eq!(c.conflicts[0].studio, "b studio\n");
        let c = clash("a\nb\n", "a\n=======\n>>>>>>> project\n", "a\nc\n");
        assert_eq!(c.conflicts[0].studio, "=======\n>>>>>>> project\n", "{c:?}");
        // a line ending in as many `=` as gate's own markers is text too
        let eq = "=".repeat(MARKER);
        let c = clash("a\nb\n", &format!("a\n--{eq}\n"), "a\nc\n");
        assert_eq!(c.conflicts[0].studio, format!("--{eq}\n"), "{c:?}");
    }

    #[test]
    fn clashes_are_bounded() {
        // long sides and long lines are cut
        let long = "x".repeat(MAX_LINE_CHARS + 50);
        let studio: String = (0..30).map(|i| format!("s{i} {long}\n")).collect();
        let c = clash("a\nb\nc\n", &format!("a\n{studio}c\n"), "a\ngit\nc\n");
        let k = &c.conflicts[0];
        assert!(k.trimmed);
        assert_eq!(k.studio.lines().count(), MAX_SIDE_LINES);
        assert!(k.studio.lines().all(|l| l.chars().count() == MAX_LINE_CHARS), "{k:?}");
        assert!(!k.git.is_empty() && k.base == "b\n");
        // more clashes than listed: counted
        let n = MAX_CONFLICTS + 3;
        let base: String = (0..n).map(|i| format!("{i}\nkeep\nkeep\nkeep\n")).collect();
        let studio: String = (0..n).map(|i| format!("{i}s\nkeep\nkeep\nkeep\n")).collect();
        let git: String = (0..n).map(|i| format!("{i}g\nkeep\nkeep\nkeep\n")).collect();
        let c = clash(&base, &studio, &git);
        assert_eq!(c.why, format!("{n} conflicting changes"));
        assert_eq!((c.conflicts.len(), c.more), (MAX_CONFLICTS, 3));
        assert_eq!(c.conflicts[MAX_CONFLICTS - 1].line, (MAX_CONFLICTS - 1) * 4 + 1);
    }

    #[test]
    fn unstamped_needs_adopt_even_for_a_class_change() {
        let o = objects();
        let d = desired(&[("ReplicatedStorage.TS.A", "ModuleScript", Some("new")), ("ReplicatedStorage.TS.B", "Script", Some("b"))]);
        let l = live(&[(1, "ReplicatedStorage.TS.A", "ModuleScript", "old", None), (2, "ReplicatedStorage.TS.B", "ModuleScript", "old b", None)]);
        let p = plan(&d, &l, &o, PushOpts::default());
        assert!(p.ops.is_empty());
        assert_eq!(p.refused.len(), 2);
        assert!(p.refused[1].reason.contains("wants a Script, and gate didn't write it (gate push --adopt"), "{:?}", p.refused);
        // --adopt takes over both, the wrong class through a swap
        let p = plan(&d, &l, &o, PushOpts { adopt: true, force: false });
        assert!(p.refused.is_empty(), "{:?}", p.refused);
        assert_eq!(kinds(&p), vec!["put ReplicatedStorage.TS.A", "swap ModuleScript->Script ReplicatedStorage.TS.B"]);
    }

    #[test]
    fn edited_then_deleted_from_project_is_kept() {
        let o = objects();
        let s = Some(o.put("x").unwrap());
        let d = desired(&[]);
        let l = live(&[(1, "ReplicatedStorage.TS.A", "ModuleScript", "x edited", s)]);
        let p = plan(&d, &l, &o, PushOpts::default());
        assert!(p.ops.is_empty());
        assert!(p.refused[0].reason.contains("removed from the project"));
    }

    #[test]
    fn container_where_studio_has_a_script_refuses_it_and_its_insides() {
        let o = objects();
        let s = Some(o.put("return {}\n").unwrap());
        // init.luau removed: the project wants a Folder where gate put a ModuleScript
        let d = desired(&[
            ("ReplicatedStorage.TS", "Folder", None),
            ("ReplicatedStorage.TS.Lib", "Folder", None),
            ("ReplicatedStorage.TS.Lib.Deep", "Folder", None),
            ("ReplicatedStorage.TS.Lib.Util", "ModuleScript", Some("util")),
            ("ReplicatedStorage.TS.Other", "ModuleScript", Some("other")),
        ]);
        // edited in Studio since gate wrote it (a clean one is swapped instead)
        let l = live(&[(1, "ReplicatedStorage.TS.Lib", "ModuleScript", "return { edited = true }\n", s)]);
        let p = plan(&d, &l, &o, PushOpts::default());
        let paths: Vec<&str> = p.refused.iter().map(|r| r.path.as_str()).collect();
        assert_eq!(paths, vec!["ReplicatedStorage.TS.Lib", "ReplicatedStorage.TS.Lib.Deep", "ReplicatedStorage.TS.Lib.Util"]);
        assert!(p.refused[0].reason.contains("is a ModuleScript in Studio but the project wants a Folder"), "{:?}", p.refused);
        assert!(p.refused[2].reason.contains("inside ReplicatedStorage.TS.Lib"), "{:?}", p.refused);
        // only the unrelated script goes out, after a dir op for TS: Studio has it (Lib's
        // parent) but hasn't reported it as a folder, so the op finds it and may adopt it
        assert_eq!(kinds(&p), vec!["dir ReplicatedStorage.TS", "put ReplicatedStorage.TS.Other"]);
    }

    #[test]
    fn script_where_studio_has_a_container_refuses() {
        let o = objects();
        let s = Some(o.put("util").unwrap());
        // Studio has a Folder Lib holding Util; the project now has Lib/init.luau
        let d = desired(&[
            ("ReplicatedStorage.TS.Lib", "ModuleScript", Some("lib")),
            ("ReplicatedStorage.TS.Lib.Util", "ModuleScript", Some("util")),
        ]);
        let l = live(&[(1, "ReplicatedStorage.TS.Lib.Util", "ModuleScript", "util", s)]);
        let p = plan(&d, &l, &o, PushOpts::default());
        assert!(p.ops.is_empty(), "{:?}", p.ops);
        assert_eq!(p.unchanged, 1);
        assert_eq!(p.refused.len(), 1);
        assert_eq!(p.refused[0].path, "ReplicatedStorage.TS.Lib");
        assert!(p.refused[0].reason.contains("is a container in Studio but the project wants a ModuleScript"));
    }

    fn legacy_stamp(text: &str) -> String {
        use sha2::{Digest, Sha256};
        Sha256::digest(text.as_bytes()).iter().take(8).map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn legacy_crlf_base_is_clean_or_merges() {
        let o = objects();
        let base_crlf = "local a = 1\r\nlocal b = 2\r\nlocal c = 3\r\nreturn a + b + c\r\n";
        let base_lf = base_crlf.replace("\r\n", "\n");
        // old gate: 16-digit stamp of the raw (CRLF) file, cached under that name
        let old = legacy_stamp(base_crlf);
        fs::create_dir_all(&o.dir).unwrap();
        fs::write(o.dir.join(&old), base_crlf).unwrap();
        assert!(stamp_matches(&old, base_crlf));
        assert!(stamp_matches(&old, &base_lf), "Studio's LF copy of a CRLF delivery is untouched");
        assert!(!stamp_matches(&old, "something else\n"));

        let project = "local a = 1\nlocal b = 2\nlocal c = 3\nreturn a * b * c\n";
        let d = desired(&[("ReplicatedStorage.TS.A", "ModuleScript", Some(project))]);
        // untouched (the editor only changed line endings): replaced, not merged or refused
        let l = live(&[(1, "ReplicatedStorage.TS.A", "ModuleScript", &base_lf, Some(old.clone()))]);
        let p = plan(&d, &l, &o, PushOpts::default());
        assert!(p.refused.is_empty() && p.merged.is_empty(), "{:?}", p.refused);
        assert!(matches!(&p.ops[0], Op::Put { source, .. } if source == project));
        // a real Studio edit on another line merges against the LF form of the base
        let studio = "local a = 10\nlocal b = 2\nlocal c = 3\nreturn a + b + c\n";
        let l = live(&[(1, "ReplicatedStorage.TS.A", "ModuleScript", studio, Some(old.clone()))]);
        let p = plan(&d, &l, &o, PushOpts::default());
        assert!(p.refused.is_empty(), "{:?}", p.refused);
        assert_eq!(p.merged, vec!["ReplicatedStorage.TS.A"]);
        assert!(matches!(&p.ops[0], Op::Put { source, .. } if source == "local a = 10\nlocal b = 2\nlocal c = 3\nreturn a * b * c\n"));
    }

    #[test]
    fn clashes_become_refusals() {
        let r = clash_refusals(&[(vec!["ReplicatedStorage".into(), "Foo".into()], "two files want it: Foo/, Foo.luau".into())]);
        assert_eq!(r, vec![Refusal { path: "ReplicatedStorage.Foo".into(), reason: "two files want it: Foo/, Foo.luau".into(), ..Default::default() }]);
    }
}

#[cfg(test)]
mod store_tests {
    use super::*;

    #[test]
    fn stamp_is_the_git_blob_id() {
        // `printf 'hello\n' | git hash-object --stdin`
        assert_eq!(hash("hello\n"), "ce013625030ba8dba906f756967f9e9ca394464a");
        assert!(stamp_matches(&hash("x"), "x"));
        assert!(!stamp_matches(&hash("x"), "y"));
    }

    #[test]
    fn bases_live_in_git_and_another_folder_finds_them() {
        let root = std::env::temp_dir().join(format!("gate-store-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("a")).unwrap();
        fs::create_dir_all(root.join("b")).unwrap();
        assert!(Command::new("git").args(["init", "-q"]).current_dir(&root).status().unwrap().success());
        let a = Objects::for_project(&root.join("a/default.project.json"), false);
        assert!(a.repo.is_some());
        let h = a.put("return 'base'\n").unwrap();
        a.keep(&[h.clone()].into_iter().collect()).unwrap();
        // a different folder (think: another worktree) has no cache but finds it through git
        let b = Objects::for_project(&root.join("b/default.project.json"), false);
        assert_eq!(b.get(&h).as_deref(), Some("return 'base'\n"));
        let tree = git(&root, &["ls-tree", "--name-only", BASES_REF], None).unwrap();
        assert_eq!(String::from_utf8_lossy(&tree).trim(), h);
        let _ = fs::remove_dir_all(&root);
    }

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("gate-store-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn run(dir: &Path, args: &[&str]) -> String {
        String::from_utf8(git(dir, args, None).unwrap()).unwrap().trim().to_string()
    }

    /// A repo at `root/name` whose origin is `origin` (a bare repo on disk: no network).
    fn machine(root: &Path, name: &str, origin: &Path, share: bool) -> Objects {
        let dir = root.join(name);
        fs::create_dir_all(&dir).unwrap();
        run(&dir, &["init", "-q"]);
        run(&dir, &["remote", "add", "origin", &origin.to_string_lossy()]);
        Objects::new(dir.join(".gate/objects"), Some(dir), share)
    }

    fn bases(repo: &Path, r: &str) -> BTreeSet<String> {
        listed(repo, tip(repo, r).as_deref()).unwrap()
    }

    fn set(ids: &[&String]) -> BTreeSet<String> {
        ids.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn keep_adds_and_never_replaces() {
        let root = scratch("additive");
        let o = machine(&root, "a", &root.join("none"), false);
        let repo = o.repo.clone().unwrap();
        let h1 = o.put("one\n").unwrap();
        let h2 = o.put("two\n").unwrap();
        o.keep(&set(&[&h1])).unwrap();
        // another place (or worktree) pushes with only its own stamps
        o.keep(&set(&[&h2])).unwrap();
        assert_eq!(bases(&repo, BASES_REF), set(&[&h1, &h2]));
        let first = tip(&repo, BASES_REF).unwrap();
        // nothing new, or only ids nobody here has: the ref doesn't move
        let unknown = "ab".repeat(20);
        o.keep(&set(&[&h1, &unknown, &"0123456789abcdef".to_string()])).unwrap();
        assert_eq!(tip(&repo, BASES_REF).unwrap(), first);
        // and the history is kept: the second commit has the first as parent
        assert_eq!(run(&repo, &["rev-list", "--count", BASES_REF]), "2");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn concurrent_keeps_all_land() {
        let root = scratch("cas");
        let o = machine(&root, "a", &root.join("none"), false);
        let repo = o.repo.clone().unwrap();
        let ids: Vec<String> = (0..3).map(|i| o.put(&format!("text {i}\n")).unwrap()).collect();
        std::thread::scope(|s| {
            for h in &ids {
                let o = Objects::new(o.dir.clone(), Some(repo.clone()), false);
                s.spawn(move || o.keep(&set(&[h])).unwrap());
            }
        });
        assert_eq!(bases(&repo, BASES_REF), ids.iter().cloned().collect());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn shared_bases_are_a_union_across_machines() {
        let root = scratch("share");
        let origin = root.join("origin.git");
        run(&root, &["init", "-q", "--bare", &origin.to_string_lossy()]);
        let a = machine(&root, "a", &origin, true);
        let b = machine(&root, "b", &origin, true);
        let (ra, rb) = (a.repo.clone().unwrap(), b.repo.clone().unwrap());
        let ha = a.put("from a\n").unwrap();
        a.keep_with(&set(&[&ha]), false).unwrap();
        assert_eq!(bases(&origin, BASES_REF), set(&[&ha]));
        // b's place carries a's stamp too, plus one nobody can read
        let hb = b.put("from b\n").unwrap();
        let ghost = "cd".repeat(20);
        b.keep_with(&set(&[&ha, &hb, &ghost]), false).unwrap();
        assert_eq!(bases(&origin, BASES_REF), set(&[&ha, &hb]));
        assert_eq!(b.get(&ha).as_deref(), Some("from a\n"));
        // a pushes again knowing only its own stamp: b's base stays, on origin and on a
        let ha2 = a.put("from a, again\n").unwrap();
        a.keep_with(&set(&[&ha2]), false).unwrap();
        assert_eq!(bases(&origin, BASES_REF), set(&[&ha, &hb, &ha2]));
        assert_eq!(bases(&ra, BASES_REF), set(&[&ha, &hb, &ha2]));
        // b catches up without a force
        b.keep_with(&BTreeSet::new(), false).unwrap();
        assert_eq!(bases(&rb, BASES_REF), set(&[&ha, &hb, &ha2]));
        assert_eq!(tip(&rb, BASES_REF), tip(&origin, BASES_REF));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn unrelated_history_on_origin_is_merged_not_overwritten() {
        let root = scratch("unrelated");
        let origin = root.join("origin.git");
        run(&root, &["init", "-q", "--bare", &origin.to_string_lossy()]);
        let a = machine(&root, "a", &origin, false);
        let b = machine(&root, "b", &origin, true);
        let rb = b.repo.clone().unwrap();
        // an older gate on a force-pushed its own parentless commit
        let ha = a.put("old a\n").unwrap();
        a.keep(&set(&[&ha])).unwrap();
        run(a.repo.as_ref().unwrap(), &["push", "-q", "origin", &format!("+{BASES_REF}:{BASES_REF}")]);
        // b already has its own history
        let hb = b.put("b\n").unwrap();
        b.keep_with(&set(&[&hb]), false).unwrap();
        assert_eq!(bases(&origin, BASES_REF), set(&[&ha, &hb]));
        assert_eq!(bases(&rb, BASES_REF), set(&[&ha, &hb]));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn get_refetches_a_missing_base_but_not_constantly() {
        let root = scratch("refetch");
        let origin = root.join("origin.git");
        run(&root, &["init", "-q", "--bare", &origin.to_string_lossy()]);
        let a = machine(&root, "a", &origin, true);
        let b = machine(&root, "b", &origin, false);
        let rb = b.repo.clone().unwrap();
        let h = hash("later\n");
        // 16-digit stamps are never fetched for
        assert_eq!(b.get("0123456789abcdef"), None);
        assert!(b.last_fetch.lock().unwrap().is_none());
        // b looks before a has shared it
        assert_eq!(b.get(&h), None);
        assert_eq!(a.put("later\n").unwrap(), h);
        a.keep_with(&set(&[&h]), false).unwrap();
        // too soon to fetch again
        assert_eq!(b.get(&h), None);
        *b.last_fetch.lock().unwrap() = Instant::now().checked_sub(FETCH_EVERY + Duration::from_secs(1));
        assert_eq!(b.get(&h).as_deref(), Some("later\n"));
        // the fetch landed in the side ref; b's own ref picks it up on its next keep
        assert!(tip(&rb, BASES_REF).is_none());
        b.keep(&BTreeSet::new()).unwrap();
        assert_eq!(bases(&rb, BASES_REF), set(&[&h]));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn network_git_is_stopped_after_its_limit() {
        let root = scratch("timeout");
        run(&root, &["init", "-q"]);
        let started = Instant::now();
        let r = git_net(&root, &["-c", "alias.z=!sleep 5", "z"], Duration::from_millis(300));
        assert!(r.as_ref().is_err_and(|e| e.contains("stopped")), "{r:?}");
        assert!(started.elapsed() < Duration::from_secs(4));
    }
}

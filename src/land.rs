//! `gate land`: deliver `main`'s tip into the shared place, guarded so one land can't revert
//! another (design `docs/design/place-copies.md` section 5, step 5).
//!
//! - The place itself records the commit last landed from each repo (`ServerStorage`
//!   `GateLanded_<repoId>`, see `record`), so lands from every PC check against one record.
//!   `refs/gate/landed/<placeId>` (in the project repo, shared by every worktree) is this repo's
//!   cache of it, and the fallback when the place has no record yet.
//! - A land builds `main`'s tip in a dedicated worktree, `<main worktree>/.gate/land-<placeId>`, and
//!   refuses when that tip doesn't descend from the landed commit: some other land put code into
//!   the place that this `main` lacks, and pushing it would delete or revert that code. A landed
//!   commit this clone doesn't have (landed from another clone) is refused too: fetch it.
//! - The first land of a place has no record and no ref; `--init` records what the place holds
//!   now as landed.
//! - Between PCs, lands take turns through the place's lease (`GateLandLease_<repoId>`).
//! - Lands share the repo lock (exclusive for older gates and shared world edits). Each
//!   holds its own `gate/land-<placeId>.lock` across checkout, build, push and the ref move.
//!   Both locks and the lease share one `--wait` budget. The ref moves by compare-and-swap too.
//! - With a remote (`origin`, or the only one), a land that recorded shares `landed_ref` there
//!   (`share_landed`), never publishing a commit nobody pushed: only when a remote-tracking ref
//!   already contains the landed commit, then one `ls-remote` of the ref and of those branches
//!   (one of them must still hold the commit, as far as this clone knows after fetching just
//!   the branches that moved: a tracking ref can be stale) and a push with `--force-with-lease` against what it read, and only over a value the record supersedes
//!   (none, the commit the land replaced, or an ancestor), so it never moves backwards or over a
//!   racing update. Otherwise it skips with a note; the next land retries. An already-landed run
//!   goes to the network only when `seen_ref` says the remote is behind; refused lands never.
//!   The place's record stays what counts; the ref is a log.
//!
//! This module is the git side; the CLI (`src/main.rs`) runs the push through `gate serve`.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// The ref recording the commit last landed into `place`.
pub fn landed_ref(place: u64) -> String {
    format!("refs/gate/landed/{place}")
}

/// What a direct `gate push` into a landed place prints.
pub const DIRECT_PUSH_WARNING: &str = "this place is landed from main through gate land; scripts this push changes that main lacks will be overwritten by the next land of a new main (or gate land --again). Merge them into main and run gate land instead";

/// Runs git in `dir`; stdout on success, else an error naming the command.
pub fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    git_bytes(dir, args).map(|b| String::from_utf8_lossy(&b).trim_end().to_string())
}

/// One git run in `dir` (never prompts), traced and, in unit tests, counted.
fn spawn(dir: &Path, args: &[&str]) -> Result<std::process::Output, String> {
    spawn_with(dir, args, &[])
}

/// [`spawn`] with environment variables of its own.
fn spawn_with(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> Result<std::process::Output, String> {
    #[cfg(test)]
    SPAWNS.with(|n| n.set(n.get() + 1));
    let t = Instant::now();
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "never")
        .envs(env.iter().copied())
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("git: {e}"))?;
    crate::trace::took(t, || format!("git {}", args.join(" ")));
    Ok(out)
}

#[cfg(test)]
thread_local! {
    /// git runs this thread started (unit tests check the memo with it).
    static SPAWNS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Runs git in `dir`; stdout's bytes untouched (blobs).
pub fn git_bytes(dir: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let key = pure(args).then(|| memo_key("out", dir, args));
    if let Some(hit) = key.as_ref().and_then(|k| MEMO.lock().ok()?.get(k).cloned()) {
        return hit;
    }
    let out = spawn(dir, args)?;
    let res = if out.status.success() {
        Ok(out.stdout)
    } else {
        Err(format!("git {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim()))
    };
    // a path the commit lacks stays lacking; any other failure (a missing commit) may not
    let keep = match &res {
        Ok(_) => true,
        Err(e) => args[0] == "show" && (e.contains("does not exist in") || e.contains("exists on disk, but not in")),
    };
    if let Some(k) = key.filter(|_| keep) {
        remember(k, res.clone());
    }
    res
}

/// The blob `blob` as this clone holds it: no replacement object, and nothing fetched for it. The
/// second goes by environment: git before 2.45 (Apple's, say) refuses the option it doesn't know,
/// and only ignores the variable.
pub fn git_own_blob(dir: &Path, blob: &str) -> Option<Vec<u8>> {
    let out = spawn_with(dir, &["--no-replace-objects", "cat-file", "blob", blob], &[("GIT_NO_LAZY_FETCH", "1")]).ok()?;
    out.status.success().then_some(out.stdout)
}

/// Runs git in `dir` with `input` on stdin (`hash-object --stdin-paths`, `cat-file --batch`);
/// stdout's bytes. One place for git with stdin, traced like the others.
pub fn git_stdin(dir: &Path, args: &[&str], input: &[u8]) -> Result<Vec<u8>, String> {
    crate::deliver::git(dir, args, Some(input))
}

/// `git <args>` that answers yes (exit 0) or no (exit 1); anything else is an error.
fn git_yes(dir: &Path, args: &[&str]) -> Result<bool, String> {
    let key = pure(args).then(|| memo_key("yes", dir, args));
    if let Some(hit) = key.as_ref().and_then(|k| MEMO.lock().ok()?.get(k).cloned()) {
        return hit.map(|b| b == b"yes");
    }
    let out = spawn(dir, args)?;
    let res = match out.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(format!("git {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim())),
    };
    // `cat-file -e` may turn yes after a fetch: only its yes is kept
    let keep = match res {
        Ok(yes) => yes || args[0] != "cat-file",
        Err(_) => false,
    };
    if let Some(k) = key.filter(|_| keep) {
        remember(k, Ok(if res == Ok(true) { b"yes".to_vec() } else { b"no".to_vec() }));
    }
    res
}

/// (which function asked: stdout or yes/no, the folder, the arguments)
type MemoKey = (&'static str, PathBuf, Vec<String>);

type Memo = std::collections::HashMap<MemoKey, Result<Vec<u8>, String>>;

/// Answers of git queries that can't change, kept for the life of the process: each spawn can
/// cost half a second on a busy Windows PC (`docs/design/test-speed.md`), and one land asks the
/// same ones many times. Never refs, never a commit's absence.
static MEMO: std::sync::LazyLock<std::sync::Mutex<Memo>> = std::sync::LazyLock::new(Default::default);

/// Longest answer the memo keeps (project files, small queries); bigger ones are asked again.
const MEMO_MAX_BYTES: usize = 64 * 1024;

/// Keeps an answer up to `MEMO_MAX_BYTES`; a long-lived serve starts over past a few thousand.
fn remember(k: MemoKey, v: Result<Vec<u8>, String>) {
    if v.as_ref().is_ok_and(|b| b.len() > MEMO_MAX_BYTES) {
        return;
    }
    if let Ok(mut m) = MEMO.lock() {
        if m.len() >= 4096 {
            m.clear();
        }
        m.insert(k, v);
    }
}

fn memo_key(kind: &'static str, dir: &Path, args: &[&str]) -> MemoKey {
    (kind, dir.to_path_buf(), args.iter().map(|a| a.to_string()).collect())
}

/// Whether `args` asks only about objects named by full ids, so its answer never changes:
/// `show <sha>:<path>`, `rev-parse --verify --quiet <sha>:<path>`,
/// `cat-file -e <sha>^{commit}`, `merge-base --is-ancestor <sha> <sha>`,
/// `rev-list --first-parent --max-parents=0 <sha>`, `ls-tree -r -z --full-tree <sha>`.
fn pure(args: &[&str]) -> bool {
    let full = |s: &str| s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit());
    let at_path = |s: &str| s.split_once(':').is_some_and(|(c, p)| full(c) && !p.is_empty());
    match args {
        ["show", x] => at_path(x),
        ["rev-parse", "--verify", "--quiet", x] => at_path(x),
        ["cat-file", "-e", x] => x.strip_suffix("^{commit}").is_some_and(full),
        ["merge-base", "--is-ancestor", a, b] => full(a) && full(b),
        ["rev-list", "--first-parent", "--max-parents=0", x] => full(x),
        ["ls-tree", "-r", "-z", "--full-tree", x] => full(x),
        _ => false,
    }
}

/// Whether a git config file sets `bare` to anything but false (git's `true`/`yes`/`on`/`1`, or
/// the key alone) or sets `worktree`: either way `Repo::find` asks `git worktree list`.
/// Any section counts, which only ever costs that one git run.
fn config_says_bare_or_worktree(config: &str) -> bool {
    config.lines().any(|l| {
        let l = l.trim();
        let (k, v) = l.split_once('=').map_or((l, ""), |(k, v)| (k.trim(), v.trim()));
        match k.to_ascii_lowercase().as_str() {
            "bare" => !matches!(v.to_ascii_lowercase().as_str(), "false" | "no" | "off" | "0"),
            "worktree" => true,
            _ => false,
        }
    })
}

fn clean_path(p: PathBuf) -> PathBuf {
    crate::server::canonical(&p).unwrap_or(p)
}

/// The repo a land works in: found from any worktree of it.
#[derive(Clone, Debug)]
pub struct Repo {
    /// The git dir every worktree shares (refs live here).
    pub common: PathBuf,
    /// The top of the worktree the command ran in.
    pub here: PathBuf,
    /// The main worktree's top (where `.gate/land-<placeId>` goes).
    pub main_worktree: PathBuf,
}

impl Repo {
    /// The repo holding `dir`, or an error saying land needs one.
    pub fn find(dir: &Path) -> Result<Repo, String> {
        let not_git = |e: String| format!("{} isn't in a git repo ({e}). gate land builds main from git: run it in the project's repo", dir.display());
        // one spawn for both (each can cost half a second on a busy PC)
        let both = git(dir, &["rev-parse", "--path-format=absolute", "--show-toplevel", "--git-common-dir"]).map_err(not_git)?;
        let mut lines = both.lines();
        let (Some(top), Some(common)) = (lines.next(), lines.next()) else {
            return Err(not_git(format!("git rev-parse said {both:?}")));
        };
        let here = clean_path(PathBuf::from(top));
        let common = clean_path(PathBuf::from(common));
        // The usual layout (`<main>/.git`, not bare, no core.worktree) needs no third git run;
        // anything else asks.
        let config = std::fs::read_to_string(common.join("config")).unwrap_or_default();
        let plain = common.file_name().is_some_and(|n| n == ".git") && !config_says_bare_or_worktree(&config);
        let main_worktree = match common.parent().filter(|_| plain) {
            Some(p) => clean_path(p.to_path_buf()),
            None => {
                let list = git(dir, &["worktree", "list", "--porcelain"])?;
                let first = list.lines().find_map(|l| l.strip_prefix("worktree ")).map(PathBuf::from);
                let bare = list.lines().take_while(|l| !l.is_empty()).any(|l| l == "bare");
                match first {
                    Some(p) if !bare => clean_path(p),
                    _ => common.clone(),
                }
            }
        };
        Ok(Repo { common, here, main_worktree })
    }

    /// Where `gate land` builds: `<main worktree>/.gate/land-<placeId>`.
    pub fn land_dir(&self, place: u64) -> PathBuf {
        self.main_worktree.join(".gate").join(format!("land-{place}"))
    }

    /// The commit `branch` points at.
    pub fn tip(&self, branch: &str) -> Result<String, String> {
        let spec = format!("refs/heads/{branch}^{{commit}}");
        git(&self.here, &["rev-parse", "--verify", "--quiet", &spec])
            .map_err(|_| format!("there is no branch {branch} in this repo. gate land builds the branch every land comes from (--branch <name> if it isn't main)"))
    }

    /// `servePlaceIds` of the project file at `rel` (relative to the worktree top) in `commit`,
    /// read from git without checking anything out.
    pub fn serve_place_ids_at(&self, commit: &str, rel: &Path) -> Result<Vec<u64>, String> {
        self.delivery_at(commit, rel).map(|(ids, _)| ids)
    }

    /// Read both settings from the exact commit before any build or lease.
    pub fn delivery_at(&self, commit: &str, rel: &Path) -> Result<(Vec<u64>, crate::project::DeliveryPolicy), String> {
        let rel = rel.to_string_lossy().replace('\\', "/");
        let text = git(&self.here, &["show", &format!("{commit}:{rel}")])
            .map_err(|_| format!("{} has no {rel}: commit the project file there (or pass --project with one it has)", &commit[..commit.len().min(7)]))?;
        let v: serde_json::Value = serde_json::from_str(&text).map_err(|e| format!("{rel} in {}: {e}", &commit[..commit.len().min(7)]))?;
        let policy = crate::project::DeliveryPolicy::parse(&v)?;
        let ids = v.get("servePlaceIds").and_then(serde_json::Value::as_array).map(|a| a.iter().filter_map(serde_json::Value::as_u64).collect()).unwrap_or_default();
        Ok((ids, policy))
    }

    /// The commit last landed into `place`, if any.
    pub fn landed(&self, place: u64) -> Result<Option<String>, String> {
        let spec = format!("{}^{{commit}}", landed_ref(place));
        let args = ["rev-parse", "--verify", "--quiet", &spec];
        // one spawn: `--verify --quiet` exits 1 when the ref is missing (whatever it warns)
        let out = spawn(&self.here, &args)?;
        match out.status.code() {
            Some(0) => Ok(Some(String::from_utf8_lossy(&out.stdout).trim_end().to_string())),
            Some(1) => Ok(None),
            _ => Err(format!("git {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim())),
        }
    }

    /// Whether `descendant` has `ancestor` in its history (equal counts).
    pub fn descends(&self, ancestor: &str, descendant: &str) -> Result<bool, String> {
        git_yes(&self.here, &["merge-base", "--is-ancestor", ancestor, descendant])
    }

    /// Moves the landed ref from `old` (None: it must not exist yet) to `new`. Fails if it
    /// moved meanwhile. The ref is a cache of the place's record (`record`).
    pub fn set_landed(&self, place: u64, new: &str, old: Option<&str>) -> Result<(), String> {
        git(&self.here, &["update-ref", &landed_ref(place), new, old.unwrap_or("")]).map(|_| ())
    }

    /// Checks `commit` out, detached, in `.gate/land-<placeId>`, adding the worktree when needed (with
    /// `core.autocrlf=false`: the commit's bytes, the same on every PC, as the mirror does), and
    /// removes everything else from it except `node_modules` and `.gate` (so stale build output
    /// from an earlier land can't be pushed). Returns the worktree's folder.
    pub fn prepare_worktree(&self, place: u64, commit: &str, wait: Duration) -> Result<PathBuf, LockErr> {
        let dir = self.land_dir(place);
        let registered = dir.join(".git").exists() && git(&dir, &["rev-parse", "--show-toplevel"]).map(|t| clean_path(PathBuf::from(t)) == clean_path(dir.clone())).unwrap_or(false);
        // Serialize only first-time registration (info/exclude, legacy move and prune).
        // Never put a new checkout inside the old one: an old git clean could erase it.
        if !registered {
            let _guard = self.lock_file("land-setup.lock", false, wait, &|| eprintln!("waiting: another gate land is preparing its worktree"))?;
            self.exclude_gate_dir();
            let old = self.main_worktree.join(".gate/land");
            // Keep installed dependencies if Git can move the old checkout. Otherwise
            // leave it alone and create a new worktree.
            let moved = !dir.exists() && old.join(".git").is_file()
                && git(&self.here, &["worktree", "move", &old.to_string_lossy(), &dir.to_string_lossy()]).is_ok();
            self.checkout_land(&dir, commit, moved).map_err(LockErr::Failed)?;
        } else {
            self.checkout_land(&dir, commit, true).map_err(LockErr::Failed)?;
        }
        git(&dir, &["clean", "-ffdxq", "-e", "node_modules", "-e", ".gate"]).map_err(LockErr::Failed)?;
        Ok(clean_path(dir))
    }

    fn checkout_land(&self, dir: &Path, commit: &str, registered: bool) -> Result<(), String> {
        if registered {
            git(dir, &["-c", "core.autocrlf=false", "checkout", "--quiet", "--detach", "--force", commit])?;
        } else {
            let _ = git(&self.here, &["worktree", "prune"]);
            if dir.exists() {
                std::fs::remove_dir_all(dir).map_err(|e| format!("{} is in the way and can't be removed ({e}); delete it and land again", dir.display()))?;
            }
            std::fs::create_dir_all(dir.parent().unwrap()).map_err(|e| format!("create {}: {e}", dir.display()))?;
            let d = dir.to_string_lossy().to_string();
            git(&self.here, &["-c", "core.autocrlf=false", "worktree", "add", "--quiet", "--force", "--detach", &d, commit])?;
        }
        Ok(())
    }

    /// Keeps `.gate/` out of `git status` in the main worktree (`info/exclude`, never a
    /// tracked file). Best effort.
    fn exclude_gate_dir(&self) {
        let f = self.common.join("info").join("exclude");
        let text = std::fs::read_to_string(&f).unwrap_or_default();
        if text.lines().any(|l| l.trim() == "/.gate/") {
            return;
        }
        let _ = std::fs::create_dir_all(self.common.join("info"));
        let sep = if text.is_empty() || text.ends_with('\n') { "" } else { "\n" };
        let _ = std::fs::write(&f, format!("{text}{sep}/.gate/\n"));
    }

    /// Takes the land lock, waiting up to `limit` (the command's `--wait`); `waiting` is called
    /// once if it has to wait.
    pub fn lock(&self, limit: Duration, waiting: &dyn Fn()) -> Result<LandLock, LockErr> {
        self.lock_file("land.lock", false, limit, waiting)
    }

    pub fn shared_lock(&self, limit: Duration, waiting: &dyn Fn()) -> Result<LandLock, LockErr> {
        self.lock_file("land.lock", true, limit, waiting)
    }

    pub fn place_lock(&self, place: u64, limit: Duration, waiting: &dyn Fn()) -> Result<LandLock, LockErr> {
        self.lock_file(&format!("land-{place}.lock"), false, limit, waiting)
    }

    fn lock_file(&self, name: &str, shared: bool, limit: Duration, waiting: &dyn Fn()) -> Result<LandLock, LockErr> {
        let dir = self.common.join("gate");
        std::fs::create_dir_all(&dir).map_err(|e| LockErr::Failed(format!("create {}: {e}", dir.display())))?;
        let path = dir.join(name);
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&path)
            .map_err(|e| LockErr::Failed(format!("open {}: {e}", path.display())))?;
        let started = Instant::now();
        let mut said = false;
        loop {
            match if shared { file.try_lock_shared() } else { file.try_lock() } {
                Ok(()) => return Ok(LandLock { _file: file, waited: said }),
                Err(std::fs::TryLockError::WouldBlock) => {
                    if !said {
                        waiting();
                        said = true;
                    }
                    if started.elapsed() > limit {
                        return Err(LockErr::TimedOut(format!(
                            "gave up after waiting {} s for another gate land in this repo to finish (it holds {}); nothing was changed. Run it again once that land is done, or with a longer --wait <seconds>",
                            limit.as_secs(),
                            path.display()
                        )));
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
                Err(std::fs::TryLockError::Error(e)) => return Err(LockErr::Failed(format!("lock {}: {e}", path.display()))),
            }
        }
    }
}

/// Why locking or preparing the land worktree failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LockErr {
    /// Another land held it past the wait: nothing was done (exit 2, like a held lease).
    TimedOut(String),
    /// The lock or checkout failed (exit 1).
    Failed(String),
}

impl LockErr {
    pub fn code(&self) -> i32 {
        match self {
            LockErr::TimedOut(_) => 2,
            LockErr::Failed(_) => 1,
        }
    }

    pub fn text(self) -> String {
        match self {
            LockErr::TimedOut(t) | LockErr::Failed(t) => t,
        }
    }
}

/// Held while a land runs; dropping it (or the process ending) lets the next one in.
pub struct LandLock {
    _file: File,
    pub waited: bool,
}

/// The guard's answer for one land.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// `main` is the landed commit or descends from it.
    FastForward,
    /// No ref yet and `--init`: what the place holds now counts as landed.
    Init,
    /// The ancestry check was skipped (`--force`).
    Forced,
    /// Refused (exit 2), with what to do.
    Refused(String),
}

impl Verdict {
    pub fn word(&self) -> &'static str {
        match self {
            Verdict::FastForward => "fastForward",
            Verdict::Init => "init",
            Verdict::Forced => "forced",
            Verdict::Refused(_) => "refused",
        }
    }
}

/// The commit a land goes on top of, and where gate read it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Previous {
    pub sha: String,
    /// The place's record (`GateLanded_<repoId>`), or only this repo's local ref (the place
    /// has no record yet).
    pub from: PreviousFrom,
    /// "landed by Roblox user 7 on PC-B at ..." when it came from the place.
    pub who: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviousFrom {
    Place,
    LocalRef,
}

impl PreviousFrom {
    pub fn word(self) -> &'static str {
        match self {
            PreviousFrom::Place => "place",
            PreviousFrom::LocalRef => "localRef",
        }
    }
}

/// Whether `sha` is a full commit id (anyone can edit the attribute holding it).
pub fn is_sha(sha: &str) -> bool {
    sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit())
}

impl Repo {
    /// Whether this clone has commit `sha`.
    pub fn has_commit(&self, sha: &str) -> bool {
        is_sha(sha) && git_yes(&self.here, &["cat-file", "-e", &format!("{sha}^{{commit}}")]).unwrap_or(false)
    }
}

/// Longest `fetch_remotes` may take before gate stops it.
pub const FETCH_LIMIT: Duration = Duration::from_secs(20);

/// `git fetch` of every configured remote, into its remote-tracking refs only (no tags, nothing
/// pruned, no branch moved), so a landed commit made in another clone can be found before a land
/// decides against it. Ok(false) when the repo has no remote (nothing to fetch).
pub fn fetch_remotes(dir: &Path) -> Result<bool, String> {
    if git(dir, &["remote"])?.trim().is_empty() {
        return Ok(false);
    }
    crate::deliver::git_net(dir, &["fetch", "--quiet", "--all", "--no-tags"], FETCH_LIMIT)?;
    Ok(true)
}

/// The remote a land shares `landed_ref` with: `origin`, else the repo's only remote. None when
/// the repo has no remote (or several and none is `origin`): then a land stays off the network.
/// Always asks `git remote`: a remote may come from the global, system or worktree config, not
/// only the repo's own `config`.
pub fn ref_remote(repo: &Repo) -> Result<Option<String>, String> {
    let list = git(&repo.here, &["remote"])?;
    let names: Vec<&str> = list.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    Ok(match names.as_slice() {
        [one] => Some(one.to_string()),
        many => many.iter().find(|n| **n == "origin").map(|n| n.to_string()),
    })
}

/// What `remote` holds at `landed_ref(place)` now: Ok(None) when it has no such ref. One
/// `ls-remote` of that one ref.
pub fn remote_landed(dir: &Path, remote: &str, place: u64) -> Result<Option<String>, String> {
    let r = landed_ref(place);
    Ok(remote_refs(dir, remote, std::slice::from_ref(&r))?.remove(&r))
}

/// What `remote` holds at each of `names` (full ref names) now, in one `ls-remote`; a name the
/// remote lacks is missing from the map. Names match exactly (`ls-remote` patterns match tails).
pub fn remote_refs(dir: &Path, remote: &str, names: &[String]) -> Result<std::collections::HashMap<String, String>, String> {
    let mut args = vec!["ls-remote", "--refs", remote];
    args.extend(names.iter().map(String::as_str));
    let out = crate::deliver::git_net_out(dir, &args, FETCH_LIMIT)?;
    let mut found = std::collections::HashMap::new();
    for line in out.lines() {
        let mut parts = line.split_whitespace();
        if let (Some(sha), Some(name)) = (parts.next(), parts.next()) {
            if names.iter().any(|n| n == name) {
                if !is_sha(sha) {
                    return Err(format!("{remote} answered {line:?} for {name}"));
                }
                found.insert(name.to_string(), sha.to_lowercase());
            }
        }
    }
    Ok(found)
}

/// Where this clone notes what the remote's `landed_ref(place)` held when it last looked (an
/// `ls-remote`, or a push that went through), so an already-landed run stays off the network
/// while the remote is known to be in step. Outside `refs/remotes/`: a prune never drops it, and
/// it never counts as proof that a commit is on the remote.
pub fn seen_ref(place: u64) -> String {
    format!("refs/gate/landed-remote/{place}")
}

/// The branches of `remote` (`refs/heads/<name>`) that, as far as this clone knows without the
/// network, contain commit `sha`: its remote-tracking refs (moved by a fetch or a push) that do,
/// newest first, at most 8 (`<remote>/HEAD` left out). Empty: `sha` isn't on the remote. A
/// tracking ref can be stale (the branch force-pushed away since), so `share_landed` checks what
/// the remote holds at those branches in the same `ls-remote` that reads `landed_ref`.
pub fn on_remote(dir: &Path, remote: &str, sha: &str) -> Result<Vec<String>, String> {
    let prefix = format!("refs/remotes/{remote}/");
    let out = git(dir, &["for-each-ref", "--count=9", "--sort=-committerdate", "--format=%(refname)", "--contains", sha, &prefix])?;
    Ok(out
        .lines()
        .filter_map(|l| l.trim().strip_prefix(&prefix))
        .filter(|b| !b.is_empty() && *b != "HEAD")
        .take(8)
        .map(|b| format!("refs/heads/{b}"))
        .collect())
}

/// How sharing `landed_ref` with the remote went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefPush {
    /// The remote already holds the record's commit there.
    InStep,
    Pushed,
    /// No remote-tracking ref contains the landed commit (no network call was made), or the
    /// remote's branches those refs name no longer hold it as far as this clone knows (they
    /// moved since its last fetch: `Shared::moved`): pushing the ref could publish it. Left for
    /// a land after the branch is pushed (or fetched).
    NotOnRemote,
    /// The remote holds a commit the record doesn't supersede (a later land, or one this clone
    /// lacks): left as it is.
    LeftAsIs(String),
    /// The remote's ref moved between the read and the push, twice: left as it is.
    Refused(String),
    Failed(String),
}

impl RefPush {
    pub fn word(&self) -> &'static str {
        match self {
            RefPush::InStep => "inStep",
            RefPush::Pushed => "pushed",
            RefPush::NotOnRemote => "notOnRemote",
            RefPush::LeftAsIs(_) => "leftAsIs",
            RefPush::Refused(_) => "refused",
            RefPush::Failed(_) => "failed",
        }
    }
}

/// What `share_landed` did: `before` is the last value it read from the remote (None when it
/// read nothing or the remote had no ref), `retried` when a refused push was tried once more,
/// `moved` when it is `NotOnRemote` because the remote's branches moved since the last fetch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shared {
    pub state: RefPush,
    pub before: Option<String>,
    pub retried: bool,
    pub moved: bool,
}

/// Pushes `new` to `remote`'s `landed_ref(place)` with `--force-with-lease` against `expected`
/// (None = the ref must not exist yet), so a racing update of the remote's ref is refused, never
/// overwritten. Forced past that lease, because a `--force` land may move the ref off its line.
pub fn push_landed(dir: &Path, remote: &str, place: u64, new: &str, expected: Option<&str>) -> RefPush {
    let r = landed_ref(place);
    let lease = format!("--force-with-lease={r}:{}", expected.unwrap_or(""));
    let spec = format!("{new}:{r}");
    match crate::deliver::git_net(dir, &["push", "--quiet", &lease, remote, &spec], FETCH_LIMIT) {
        Ok(()) => RefPush::Pushed,
        Err(e) if e.contains("stale info") => RefPush::Refused(e),
        Err(e) => RefPush::Failed(e),
    }
}

/// Brings `remote`'s `landed_ref(place)` to `record` (the commit the place's record names now)
/// when that's safe, as a log of lands; never publishes a commit nobody pushed.
/// - `already` (the land found the place already landed): when `seen_ref` says the remote holds
///   `record`, `InStep` with no network call.
/// - `record` on no remote-tracking ref of `remote`: `NotOnRemote`, no network call.
/// - Else one `ls-remote` of the ref (value R) and of the branches those tracking refs name. R =
///   `record`: in step. None of those branches holds `record` or a commit this clone has that
///   contains it (after fetching just the branches that moved to commits it lacks, once): a
///   stale tracking ref, `NotOnRemote`, `moved`. R absent, R = `replaced`
///   (the commit this land's record replaced; covers `--force`) or an ancestor of `record`:
///   pushed with a lease against R (refused once: read and tried again). Anything else (a later
///   land, a commit this clone lacks) is left as it is.
pub fn share_landed(repo: &Repo, remote: &str, place: u64, record: &str, replaced: Option<&str>, already: bool) -> Shared {
    let dir = &repo.here;
    let seen = seen_ref(place);
    let note_seen = |sha: &str| {
        let _ = git(dir, &["update-ref", &seen, sha]);
    };
    let mut out = Shared { state: RefPush::NotOnRemote, before: None, retried: false, moved: false };
    if already && git(dir, &["rev-parse", "--verify", "--quiet", &seen]).ok().as_deref() == Some(record) {
        out.state = RefPush::InStep;
        return out;
    }
    let heads = match on_remote(dir, remote, record) {
        Ok(h) if h.is_empty() => return out,
        Ok(h) => h,
        Err(e) => {
            out.state = RefPush::Failed(e);
            return out;
        }
    };
    let r_name = landed_ref(place);
    let mut names = vec![r_name.clone()];
    names.extend(heads.iter().cloned());
    let holds = |v: &str| v == record || (repo.has_commit(v) && repo.descends(record, v).unwrap_or(false));
    let mut fetched = false;
    for attempt in 0..2 {
        let mut read = match remote_refs(dir, remote, &names) {
            Ok(v) => v,
            Err(e) => {
                out.state = RefPush::Failed(e);
                return out;
            }
        };
        let now = read.remove(&r_name);
        out.before = now.clone();
        if now.as_deref() == Some(record) {
            note_seen(record);
            out.state = RefPush::InStep;
            return out;
        }
        // the branches still hold it: a tracking ref may be stale (force-pushed away upstream)
        let mut held = heads.iter().any(|h| read.get(h).is_some_and(|v| holds(v)));
        // a branch moved on to commits this clone lacks (someone pushed on top, or forced it
        // away): fetch just those branches, then look again
        let unknown: Vec<&str> = heads.iter().filter(|h| read.get(*h).is_some_and(|v| !repo.has_commit(v))).map(String::as_str).collect();
        if !held && !fetched && !unknown.is_empty() {
            fetched = true;
            let mut args = vec!["fetch", "--quiet", "--no-tags", remote];
            args.extend(unknown);
            if crate::deliver::git_net(dir, &args, FETCH_LIMIT).is_ok() {
                held = heads.iter().any(|h| read.get(h).is_some_and(|v| holds(v)));
            }
        }
        if !held {
            if let Some(r) = now.as_deref() {
                note_seen(r);
            }
            out.state = RefPush::NotOnRemote;
            out.moved = true;
            return out;
        }
        let Some(r) = now.as_deref() else {
            out.state = push_landed(dir, remote, place, record, None);
            if out.state == RefPush::Pushed {
                note_seen(record);
            }
            if matches!(out.state, RefPush::Refused(_)) && attempt == 0 {
                out.retried = true;
                continue;
            }
            return out;
        };
        let behind = replaced == Some(r) || (repo.has_commit(r) && repo.descends(r, record).unwrap_or(false));
        if !behind {
            note_seen(r);
            out.state = RefPush::LeftAsIs(r.to_string());
            return out;
        }
        out.state = push_landed(dir, remote, place, record, Some(r));
        match &out.state {
            RefPush::Pushed => {
                note_seen(record);
                return out;
            }
            RefPush::Refused(_) if attempt == 0 => out.retried = true,
            _ => return out,
        }
    }
    out
}

/// Decides whether `main` may land on top of `landed`. `fetched`: the remotes were fetched
/// for a missing landed commit already (the refusal then says so).
#[allow(clippy::too_many_arguments)]
pub fn guard(repo: &Repo, place: u64, branch: &str, main: &str, landed: Option<&Previous>, init: bool, force: bool, fetched: bool) -> Result<Verdict, String> {
    let short = |c: &str| c.chars().take(7).collect::<String>();
    let whose = |p: &Previous| match (&p.from, &p.who) {
        (PreviousFrom::Place, Some(w)) => format!("the place's landed record (landed by {w})"),
        (PreviousFrom::Place, None) => "the place's landed record".to_string(),
        (PreviousFrom::LocalRef, _) => landed_ref(place),
    };
    match landed {
        None if init => Ok(Verdict::Init),
        None if force => Ok(Verdict::Forced),
        None => Ok(Verdict::Refused(format!(
            "place {place} has never been landed from this repo (the place has no landed record and there is no {}). Run `gate land --init` once: it treats what the place holds now as landed and lands {branch} {}",
            landed_ref(place),
            short(main)
        ))),
        Some(prev) if init => Ok(Verdict::Refused(format!(
            "place {place} is already landed ({branch} {} is recorded in {}); run gate land without --init",
            short(&prev.sha),
            whose(prev)
        ))),
        Some(prev) if !repo.has_commit(&prev.sha) => {
            if force {
                return Ok(Verdict::Forced);
            }
            let fetch = if fetched {
                "gate fetched this clone's remotes and still didn't find it: get it from where they push (git fetch <their remote>, or ask them to push their branch)"
            } else {
                "Run `git fetch` (or pull from where they push)"
            };
            Ok(Verdict::Refused(format!(
                "{} says {} was landed into place {place}, and this clone doesn't have that commit: someone landed from another clone. {fetch}, merge their {branch} into yours, re-test, fast-forward {branch}, land again",
                whose(prev),
                short(&prev.sha)
            )))
        }
        Some(prev) => {
            if repo.descends(&prev.sha, main)? {
                Ok(Verdict::FastForward)
            } else if force {
                Ok(Verdict::Forced)
            } else {
                Ok(Verdict::Refused(format!(
                    "{branch} moved since the last land: {branch} {} doesn't contain {}, the commit last landed into place {place} ({}), so landing it would revert what that land delivered. Merge {branch} into your branch, re-test, fast-forward {branch}, land again",
                    short(main),
                    short(&prev.sha),
                    whose(prev)
                )))
            }
        }
    }
}

/// Layer 3 for a land of `tip` (on `branch`) from repo `repo_id`, decided in `dir` (any
/// worktree of the repo): of the `GateLand` values found on live scripts (`values`), the ones
/// that aren't this branch's own history, each with words for its refusal. `who(repoId, sha)`
/// names the land from the place's records when one of them is that land. When a value names a
/// commit of this repo the clone lacks, the remotes are fetched once (`fetch_remotes`) before
/// deciding. A value this gate didn't write (edited by hand) refuses too: it can't be trusted.
pub fn provenance(
    dir: &Path,
    repo_id: &str,
    branch: &str,
    tip: &str,
    values: &std::collections::BTreeSet<String>,
    who: &dyn Fn(&str, &str) -> Option<String>,
) -> crate::deliver::Provenance {
    use crate::deliver::{land_stamp, parse_land_stamp, Provenance};
    let short = |c: &str| c.chars().take(7).collect::<String>();
    let has = |sha: &str| git_yes(dir, &["cat-file", "-e", &format!("{sha}^{{commit}}")]).unwrap_or(false);
    let mut out = Provenance { stamp: land_stamp(repo_id, tip), foreign: Default::default(), prev_roots: vec![], prev_mounts: vec![] };
    let mut fetched: Option<Result<bool, String>> = None;
    for v in values {
        let Some((id, sha)) = parse_land_stamp(v) else {
            out.foreign.insert(
                v.clone(),
                format!("carries GateLand {v:?}, which isn't a stamp gate land writes (<repoId>:<commit>), so gate can't tell whose land it is. Ask who edited it; remove that attribute in Studio once it's clear the script may be replaced, then land again"),
            );
            continue;
        };
        let sha = sha.to_lowercase();
        let by = who(id, &sha).map(|w| format!(" by {w}")).unwrap_or_default();
        if id != repo_id {
            out.foreign.insert(
                v.clone(),
                format!("was landed{by} from another repo (GateLand {id}:{}; this repo is {repo_id}), which shares no history with this one, so gate can't merge it. Two repos land the same script: take it out of one project, or (with the person's yes) remove its GateLand attribute in Studio and land again", short(&sha)),
            );
            continue;
        }
        if sha == tip {
            continue;
        }
        // at most one fetch per land, and only for a commit of this repo the clone lacks
        if fetched.is_none() && !has(&sha) {
            fetched = Some(fetch_remotes(dir));
        }
        if !has(&sha) {
            let fetch = match &fetched {
                Some(Ok(true)) => "even after fetching its remotes".to_string(),
                Some(Err(e)) => format!("(fetching its remotes failed: {e})"),
                _ => "(it has no remote to fetch from)".to_string(),
            };
            out.foreign.insert(
                v.clone(),
                format!("was landed{by} from {}, a commit this clone doesn't have {fetch}: someone landed from another clone. Get that commit from where they push, merge it into {branch}, re-test, land again", short(&sha)),
            );
            continue;
        }
        if !git_yes(dir, &["merge-base", "--is-ancestor", &sha, tip]).unwrap_or(false) {
            out.foreign.insert(
                v.clone(),
                format!("was landed{by} from {}, which {branch} {} doesn't contain (a land this one didn't know about: it went in while this one held a stale view of the place, or was forced). Merge it into {branch}, re-test, land again", short(&sha), short(tip)),
            );
        }
    }
    out
}

/// The build command for a land, and where it came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Build {
    /// None: nothing to build (a Luau project whose files are the build).
    pub command: Option<String>,
    /// `flag`, `project` (`gate.land.build` in the project file), `package.json`, or `none`.
    pub source: &'static str,
    /// Where it runs: the folder of the package.json it came from, else None (the project
    /// file's folder).
    pub dir: Option<std::path::PathBuf>,
}

/// Picks the build command: `--build` first (empty means none), then the project file's
/// `gate.land.build`, then the `build` script of the nearest package.json from the project
/// file's folder up to `root` (a multi-place repo keeps it at the root; the build then runs
/// there, with an install first), else none.
pub fn build_command(project_file: &Path, flag: Option<&str>, root: &Path) -> Result<Build, String> {
    let some = |s: &str| (!s.trim().is_empty()).then(|| s.to_string());
    if let Some(f) = flag {
        return Ok(Build { command: some(f), source: "flag", dir: None });
    }
    let text = std::fs::read_to_string(project_file).map_err(|e| format!("read {}: {e}", project_file.display()))?;
    let v: serde_json::Value = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", project_file.display()))?;
    if let Some(b) = v.pointer("/gate/land/build") {
        let s = b.as_str().ok_or_else(|| format!("{}: gate.land.build must be a string (a shell command, or \"\" for none)", project_file.display()))?;
        return Ok(Build { command: some(s), source: "project", dir: None });
    }
    let mut folder = project_file.parent().unwrap_or(Path::new(".")).to_path_buf();
    loop {
        let pkg = folder.join("package.json");
        if let Ok(text) = std::fs::read_to_string(&pkg) {
            let v: serde_json::Value = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", pkg.display()))?;
            if v.pointer("/scripts/build").is_some() {
                let bun = folder.join("bun.lock").exists() || folder.join("bun.lockb").exists();
                let cmd = if bun { "bun install && bun run build" } else { "npm install && npm run build" };
                return Ok(Build { command: Some(cmd.into()), source: "package.json", dir: Some(folder) });
            }
            // the nearest package.json decides, even without a build script
            break;
        }
        if folder == root || !folder.pop() || !folder.starts_with(root) {
            break;
        }
    }
    Ok(Build { command: None, source: "none", dir: None })
}

/// Runs `command` through the shell in `dir`. Its output goes to stderr (stdout stays one JSON
/// object in `--json` mode).
pub fn run_build(command: &str, dir: &Path) -> Result<(), String> {
    let mut c = shell(command);
    c.current_dir(dir).stdin(Stdio::null()).stdout(Stdio::from(std::io::stderr())).stderr(Stdio::inherit());
    let status = c.status().map_err(|e| format!("couldn't run the build `{command}`: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!(
            "the build `{command}` failed in {} ({status}); its output is above. Fix main's build (or set the command with --build or gate.land.build in the project file) and land again",
            dir.display()
        ))
    }
}

#[cfg(windows)]
fn shell(command: &str) -> Command {
    use std::os::windows::process::CommandExt;
    let mut c = Command::new("cmd");
    c.raw_arg(format!("/D /S /C \"{command}\""));
    c
}

#[cfg(not(windows))]
fn shell(command: &str) -> Command {
    let mut c = Command::new("sh");
    c.arg("-c").arg(command);
    c
}

/// The commit last landed into `place` from the repo holding `project_file`, if any. For the
/// direct-push warning; any git trouble reads as "not landed".
pub fn landed_for_project(project_file: &Path, place: u64) -> Option<String> {
    let folder = project_file.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let spec = format!("{}^{{commit}}", landed_ref(place));
    git(folder, &["rev-parse", "--verify", "--quiet", &spec]).ok().filter(|s| !s.is_empty())
}

/// `project` (in the worktree at `here`) relative to the worktree's top.
pub fn project_rel(here: &Path, project: &Path) -> Result<PathBuf, String> {
    project.strip_prefix(here).map(Path::to_path_buf).map_err(|_| {
        format!("{} isn't inside this worktree ({}); pass --project with a project file in the repo", project.display(), here.display())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_queries_named_by_full_ids_are_memoized() {
        let c = "0123456789abcdef0123456789abcdef01234567";
        let at = format!("{c}:default.project.json");
        let commit = format!("{c}^{{commit}}");
        assert!(pure(&["show", &at]));
        assert!(pure(&["rev-parse", "--verify", "--quiet", &at]));
        assert!(pure(&["cat-file", "-e", &commit]));
        assert!(pure(&["merge-base", "--is-ancestor", c, c]));
        assert!(pure(&["rev-list", "--first-parent", "--max-parents=0", c]));
        // refs, short ids and anything that writes are asked every time
        assert!(!pure(&["show", "main:default.project.json"]));
        assert!(!pure(&["show", "0123456:default.project.json"]));
        assert!(!pure(&["rev-parse", "--verify", "--quiet", "refs/gate/landed/3^{commit}"]));
        assert!(!pure(&["merge-base", "--is-ancestor", c, "main"]));
        assert!(!pure(&["update-ref", "refs/gate/landed/3", c]));
        assert!(!pure(&["rev-parse", "--is-shallow-repository"]));
        // blobs (world units, up to MBs) are read about once per land: not kept
        assert!(!pure(&["cat-file", "blob", c]));
    }

    #[test]
    fn a_config_that_says_bare_or_worktree_in_any_spelling_asks_git() {
        assert!(!config_says_bare_or_worktree("[core]\n\trepositoryformatversion = 0\n\tbare = false\n\tlogallrefupdates = true\n"));
        assert!(!config_says_bare_or_worktree("[core]\n\tbare=0\n\tbare = Off\n\tbare = no\n"));
        for yes in ["bare = true", "bare=yes", "Bare = on", "bare = 1", "bare", "worktree = ../w", "worktree=C:/w"] {
            assert!(config_says_bare_or_worktree(&format!("[core]\n\t{yes}\n")), "{yes}");
        }
    }

    /// A land waiting on another land in the repo gives up at its own limit (the command's
    /// `--wait`), exit 2, saying what it waited for and that nothing changed; once the lock is
    /// free it is taken.
    #[test]
    fn the_land_lock_gives_up_at_its_limit_and_says_nothing_changed() {
        let d = scratch("lockwait");
        git(&d, &["init", "-q", "-b", "main"]).unwrap();
        let r = Repo::find(&d).unwrap();
        let held = r.lock(Duration::from_secs(5), &|| panic!("free lock waited")).unwrap();
        let said = std::cell::Cell::new(0);
        let t = Instant::now();
        let e = r.lock(Duration::from_millis(300), &|| said.set(said.get() + 1)).err().expect("took a held lock");
        assert!(t.elapsed() < Duration::from_secs(5), "waited past its limit: {:?}", t.elapsed());
        assert_eq!((said.get(), e.code()), (1, 2));
        let text = e.text();
        assert!(text.contains("another gate land in this repo") && text.contains("nothing was changed") && text.contains("--wait"), "{text}");
        drop(held);
        assert!(r.lock(Duration::from_millis(300), &|| {}).is_ok());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// `find` without `git worktree list` for the usual layout, with it for a bare repo's
    /// worktree; a shallow clone is still refused a root repoId (told by the `shallow` file).
    #[test]
    fn find_names_the_main_worktree_and_shallow_clones_have_no_root_id() {
        let d = scratch("find");
        let main = d.join("main");
        std::fs::create_dir_all(&main).unwrap();
        git(&main, &["init", "-q", "-b", "main"]).unwrap();
        std::fs::write(main.join("a.txt"), "a\n").unwrap();
        git(&main, &["add", "-A"]).unwrap();
        git(&main, &["-c", "user.name=t", "-c", "user.email=t@localhost", "commit", "-q", "-m", "a"]).unwrap();
        let tip = git(&main, &["rev-parse", "HEAD"]).unwrap();
        let canon = |p: &Path| clean_path(p.to_path_buf());
        let r = Repo::find(&main).unwrap();
        assert_eq!((r.here.clone(), r.main_worktree.clone()), (canon(&main), canon(&main)));
        let linked = d.join("linked");
        git(&main, &["worktree", "add", "-q", "--detach", &linked.to_string_lossy()]).unwrap();
        let r = Repo::find(&linked).unwrap();
        assert_eq!((r.here.clone(), r.main_worktree.clone()), (canon(&linked), canon(&main)));
        assert_eq!(crate::record::repo_id(&r, &tip, Path::new("x.json")).unwrap(), (tip[..12].to_string(), "root"));
        // a bare repo's worktree: the bare repo stands in for the main worktree
        let bare = d.join("bare.git");
        git(&d, &["clone", "-q", "--bare", &main.to_string_lossy(), &bare.to_string_lossy()]).unwrap();
        let wt = d.join("wt");
        git(&bare, &["worktree", "add", "-q", "--detach", &wt.to_string_lossy(), &tip]).unwrap();
        assert_eq!(Repo::find(&wt).unwrap().main_worktree, canon(&bare));
        // a bare repo in a folder named `.git` (`bare = yes`): the quick path must not take
        // its parent for the main worktree
        let dotgit = d.join("dotgit").join(".git");
        git(&d, &["clone", "-q", "--bare", &main.to_string_lossy(), &dotgit.to_string_lossy()]).unwrap();
        let cfg = dotgit.join("config");
        let text = std::fs::read_to_string(&cfg).unwrap();
        assert!(text.contains("bare = true"), "{text}");
        std::fs::write(&cfg, text.replace("bare = true", "bare = yes")).unwrap();
        let wt2 = d.join("wt2");
        git(&dotgit, &["worktree", "add", "-q", "--detach", &wt2.to_string_lossy(), &tip]).unwrap();
        assert_eq!(Repo::find(&wt2).unwrap().main_worktree, canon(&dotgit));
        // a shallow clone
        let shallow = d.join("shallow");
        let url = format!("file://{}", main.to_string_lossy().replace('\\', "/"));
        git(&d, &["clone", "-q", "--depth", "1", &url, &shallow.to_string_lossy()]).unwrap();
        let r = Repo::find(&shallow).unwrap();
        assert!(crate::record::repo_id(&r, &tip, Path::new("x.json")).unwrap_err().contains("shallow"));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A memoized answer comes back without a git run; a commit's absence and a ref are asked
    /// every time (a fetch or update-ref changes them).
    #[test]
    fn memoized_answers_hold_and_absence_is_asked_again() {
        let spawns = || SPAWNS.with(|n| n.get());
        let commit = |dir: &Path, file: &str| {
            std::fs::write(dir.join(file), "a\n").unwrap();
            git(dir, &["add", "-A"]).unwrap();
            git(dir, &["-c", "user.name=t", "-c", "user.email=t@localhost", "commit", "-q", "-m", file]).unwrap();
            git(dir, &["rev-parse", "HEAD"]).unwrap()
        };
        let base = scratch("memo");
        let d = base.join("a");
        std::fs::create_dir_all(&d).unwrap();
        git(&d, &["init", "-q", "-b", "main"]).unwrap();
        let c = commit(&d, "a.txt");
        let at = format!("{c}:a.txt");
        assert_eq!(git(&d, &["show", &at]).unwrap(), "a");
        let n = spawns();
        assert_eq!(git(&d, &["show", &at]).unwrap(), "a");
        assert_eq!(spawns(), n, "the repeat came from the memo");
        let missing = format!("{c}:b.txt");
        assert!(git(&d, &["show", &missing]).is_err());
        let n = spawns();
        assert!(git(&d, &["show", &missing]).is_err(), "a path the commit lacks stays lacking");
        assert_eq!(spawns(), n, "and that is remembered too");
        let r = Repo { here: d.clone(), common: d.join(".git"), main_worktree: d.clone() };
        assert!(r.has_commit(&c));
        let n = spawns();
        assert!(r.has_commit(&c));
        assert_eq!(spawns(), n, "a yes is kept");

        // a commit made in another clone: no (asked each time), then fetched in: yes
        let other = base.join("b");
        git(&base, &["clone", "-q", &d.to_string_lossy(), &other.to_string_lossy()]).unwrap();
        let x = commit(&other, "b.txt");
        assert!(!r.has_commit(&x));
        let n = spawns();
        assert!(!r.has_commit(&x));
        assert_eq!(spawns(), n + 1, "a no is asked again");
        git(&d, &["fetch", "-q", &other.to_string_lossy(), "main"]).unwrap();
        assert!(r.has_commit(&x), "a cached no would hide the fetched commit");

        // refs are read every time
        assert_eq!(r.landed(3).unwrap(), None);
        r.set_landed(3, &c, None).unwrap();
        assert_eq!(r.landed(3).unwrap().as_deref(), Some(c.as_str()));
        r.set_landed(3, &x, Some(&c)).unwrap();
        assert_eq!(r.landed(3).unwrap().as_deref(), Some(x.as_str()));
        let _ = std::fs::remove_dir_all(&base);
    }

    /// `gate land`'s built-units check lists main's tip once; the listing of a full commit id
    /// is an answer that can't change, so a repeat costs no git run (small trees; past the
    /// memo's size limit it is asked again, which is why the land passes its listing around).
    #[test]
    fn ls_tree_of_a_full_id_is_memoized() {
        let spawns = || SPAWNS.with(|n| n.get());
        let d = scratch("lstree");
        git(&d, &["init", "-q", "-b", "main"]).unwrap();
        std::fs::write(d.join("a.txt"), "a\n").unwrap();
        git(&d, &["add", "-A"]).unwrap();
        git(&d, &["-c", "user.name=t", "-c", "user.email=t@localhost", "commit", "-q", "-m", "a"]).unwrap();
        let c = git(&d, &["rev-parse", "HEAD"]).unwrap();
        assert!(pure(&["ls-tree", "-r", "-z", "--full-tree", &c]));
        assert!(!pure(&["ls-tree", "-r", "-z", "--full-tree", "main"]), "a ref moves");
        let first = git_bytes(&d, &["ls-tree", "-r", "-z", "--full-tree", &c]).unwrap();
        assert!(String::from_utf8_lossy(&first).contains("\ta.txt"));
        let n = spawns();
        assert_eq!(git_bytes(&d, &["ls-tree", "-r", "-z", "--full-tree", &c]).unwrap(), first);
        assert_eq!(spawns(), n, "the repeat came from the memo");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn git_own_blob_reads_the_object_itself() {
        let d = scratch("own-blob");
        git(&d, &["init", "-q"]).unwrap();
        let blob = |text: &str| {
            std::fs::write(d.join("f"), text).unwrap();
            git(&d, &["hash-object", "-w", "f"]).unwrap()
        };
        let (landed, other) = (blob("landed"), blob("other"));
        git(&d, &["replace", &landed, &other]).unwrap();
        assert_eq!(git_bytes(&d, &["cat-file", "blob", &landed]).unwrap(), b"other");
        assert_eq!(git_own_blob(&d, &landed).as_deref(), Some(&b"landed"[..]));
        assert_eq!(git_own_blob(&d, &"0".repeat(40)), None);
        let _ = std::fs::remove_dir_all(&d);
    }

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("gate-land-unit-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn build_command_order() {
        let d = scratch("build");
        let pf = d.join("default.project.json");
        std::fs::write(&pf, r#"{"name":"t","tree":{}}"#).unwrap();
        // nothing to build in a Luau project
        assert_eq!(build_command(&pf, None, &d).unwrap(), Build { command: None, source: "none", dir: None });
        // package.json with a build script: npm, or bun when bun's lockfile is there
        std::fs::write(d.join("package.json"), r#"{"scripts":{"build":"rbxtsc"}}"#).unwrap();
        assert_eq!(build_command(&pf, None, &d).unwrap().command.as_deref(), Some("npm install && npm run build"));
        std::fs::write(d.join("bun.lock"), "").unwrap();
        assert_eq!(build_command(&pf, None, &d).unwrap(), Build { command: Some("bun install && bun run build".into()), source: "package.json", dir: Some(d.clone()) });
        // the project file's gate.land.build wins, "" meaning none
        std::fs::write(&pf, r#"{"name":"t","gate":{"land":{"build":"make out"}},"tree":{}}"#).unwrap();
        assert_eq!(build_command(&pf, None, &d).unwrap(), Build { command: Some("make out".into()), source: "project", dir: None });
        std::fs::write(&pf, r#"{"name":"t","gate":{"land":{"build":""}},"tree":{}}"#).unwrap();
        assert_eq!(build_command(&pf, None, &d).unwrap(), Build { command: None, source: "project", dir: None });
        std::fs::write(&pf, r#"{"name":"t","gate":{"land":{"build":3}},"tree":{}}"#).unwrap();
        assert!(build_command(&pf, None, &d).unwrap_err().contains("must be a string"));
        // and --build wins over everything
        assert_eq!(build_command(&pf, Some("x"), &d).unwrap(), Build { command: Some("x".into()), source: "flag", dir: None });
        assert_eq!(build_command(&pf, Some(" "), &d).unwrap(), Build { command: None, source: "flag", dir: None });
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn build_command_walks_up_to_the_repo_root() {
        // a multi-place repo: places/gym/default.project.json, package.json at the root
        let d = scratch("build-up");
        let gym = d.join("places").join("gym");
        std::fs::create_dir_all(&gym).unwrap();
        let pf = gym.join("default.project.json");
        std::fs::write(&pf, r#"{"name":"t","tree":{}}"#).unwrap();
        std::fs::write(d.join("package.json"), r#"{"scripts":{"build":"rbxtsc"}}"#).unwrap();
        std::fs::write(d.join("bun.lock"), "").unwrap();
        let b = build_command(&pf, None, &d).unwrap();
        assert_eq!(b, Build { command: Some("bun install && bun run build".into()), source: "package.json", dir: Some(d.clone()) });
        // never above the root it is given
        assert_eq!(build_command(&pf, None, &gym).unwrap(), Build { command: None, source: "none", dir: None });
        // the nearest package.json decides, even with no build script
        std::fs::write(gym.join("package.json"), r#"{"name":"x"}"#).unwrap();
        assert_eq!(build_command(&pf, None, &d).unwrap(), Build { command: None, source: "none", dir: None });
        let _ = std::fs::remove_dir_all(&d);
    }
}

//! The mirror: a git repository on disk that holds what Studio has, one commit per quiet spell.

use crate::layout::Plan;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

pub struct Mirror {
    pub dir: PathBuf,
    /// Whether git config sets `user.name` and `user.email`, read once (one git run) at the
    /// first commit instead of twice per commit. Read again after a failed commit, so a
    /// person fixing their config mid-serve is picked up.
    identity: Mutex<Option<(bool, bool)>>,
    /// The index may hold a spelling of a `src` path that's gone from disk (a case-only
    /// rename), so the next commit re-stages `src` from scratch. Set at start, on a branch
    /// switch and when `write_plan` deletes a file; cleared once a commit has re-staged.
    restage: AtomicBool,
    /// The textconv driver is set in the repo's config (once per serve, at the first world write).
    textconv_set: AtomicBool,
    /// World unit files written since the last commit (repo paths): the next commit stages
    /// exactly these under `world/`. Kept in [`WRITTEN`] too, for a serve stopped before it.
    world_written: Mutex<BTreeSet<String>>,
    /// Whether what an earlier serve left in [`WRITTEN`] was put back ([`Mirror::put_back`]).
    checked_written: AtomicBool,
}

/// The file in the mirror's git folder that lists `world_written` (one path per line; none when
/// it is empty).
const WRITTEN: &str = "gate-world-written";

#[cfg(test)]
thread_local! {
    /// git runs this thread started for a mirror (unit tests count them).
    static SPAWNS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn spawned() {
    SPAWNS.with(|n| n.set(n.get() + 1));
}
#[cfg(not(test))]
fn spawned() {}

/// Files gate owns in the mirror. Anything else in the repository is left alone. In `world/` only
/// the unit files the world mirror itself wrote are gate's ([`Mirror::write_world`],
/// `crate::world::mirror`): a commit stages those and no other file there.
const OWNED: [&str; 4] = ["src", "gate-tree.json", "gate-place.json", ".gitattributes"];

/// The `.gitattributes` line that diffs the world mirror's unit files in words (as a project's
/// own `world/` does, `crate::world::files::World::ensure_git`).
const WORLD_ATTRIBUTES: &str = "world/**/*.rbxm -text diff=gate-world -merge";

impl Mirror {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into(), identity: Mutex::new(None), restage: AtomicBool::new(true), textconv_set: AtomicBool::new(false), world_written: Mutex::default(), checked_written: AtomicBool::new(false) }
    }

    fn run(&self, args: &[&str]) -> Result<(bool, String), String> {
        spawned();
        let t = std::time::Instant::now();
        let out = Command::new("git")
            .arg("-C")
            .arg(&self.dir)
            .args(["-c", "core.autocrlf=false", "-c", "core.longpaths=true", "-c", "core.quotepath=false"])
            .args(args)
            .output()
            .map_err(|e| format!("could not run git: {e}"))?;
        crate::trace::took(t, || format!("git(mirror) {}", args.join(" ")));
        let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Ok((out.status.success(), if out.status.success() { text } else { err }))
    }

    pub fn git(&self, args: &[&str]) -> Result<String, String> {
        match self.run(args)? {
            (true, out) => Ok(out),
            (false, err) => Err(format!("git {}: {err}", args.join(" "))),
        }
    }

    /// Creates the directory and repository if they are missing.
    pub fn ensure_repo(&self) -> Result<(), String> {
        fs::create_dir_all(&self.dir).map_err(|e| format!("create {}: {e}", self.dir.display()))?;
        if !self.dir.join(".git").exists() {
            self.git(&["init", "-q"])?;
        }
        Ok(())
    }

    /// Keep Studio's bytes exactly: no line-ending conversion in either direction. Written
    /// after the branch switch (never before, or the untracked file would block the switch),
    /// and added to an existing .gitattributes instead of replacing it.
    fn ensure_attributes(&self) -> Result<(), String> {
        let attrs = self.dir.join(".gitattributes");
        let now = fs::read_to_string(&attrs).unwrap_or_default();
        if !now.lines().any(|l| l.trim() == "* -text") {
            let sep = if now.is_empty() || now.ends_with('\n') { "" } else { "\n" };
            fs::write(&attrs, format!("{now}{sep}* -text\n")).map_err(|e| format!("write .gitattributes: {e}"))?;
        }
        Ok(())
    }

    fn has_commits(&self) -> bool {
        matches!(self.run(&["rev-parse", "--verify", "-q", "HEAD"]), Ok((true, _)))
    }

    pub fn current_branch(&self) -> Result<String, String> {
        if let Some(head) = self.head_file() {
            return match head.strip_prefix("ref: refs/heads/") {
                Some(b) if !b.is_empty() => Ok(b.to_string()),
                _ => Err(format!("git symbolic-ref --short HEAD: HEAD is not on a branch ({head})")),
            };
        }
        self.git(&["symbolic-ref", "--short", "HEAD"])
    }

    /// The usual `.git` folder, when refs are plain files there (not a worktree's `.git` file,
    /// not reftable): then HEAD and a branch's tip can be read without starting git.
    fn files_git_dir(&self) -> Option<PathBuf> {
        let g = self.dir.join(".git");
        (g.is_dir() && !g.join("reftable").exists()).then_some(g)
    }

    /// [`WRITTEN`]'s path (in the folder a worktree's `.git` file names, when it is one).
    fn written_file(&self) -> Option<PathBuf> {
        let g = self.dir.join(".git");
        if g.is_dir() {
            return Some(g.join(WRITTEN));
        }
        let text = fs::read_to_string(&g).ok()?;
        Some(self.dir.join(text.trim().strip_prefix("gitdir:")?.trim()).join(WRITTEN))
    }

    /// Changes `world_written` and its file with it.
    fn set_written(&self, f: impl FnOnce(&mut BTreeSet<String>)) -> Result<(), String> {
        let mut set = self.world_written.lock().unwrap_or_else(|e| e.into_inner());
        let before = set.len();
        f(&mut set);
        let Some(file) = self.written_file().filter(|_| set.len() != before) else { return Ok(()) };
        let done = if set.is_empty() { fs::remove_file(&file) } else { fs::write(&file, set.iter().map(|p| format!("{p}
")).collect::<String>()) };
        done.or_else(|e| if e.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(e) }).map_err(|e| format!("write {}: {e}", file.display()))
    }

    /// Once per serve: the unit files an earlier one wrote and never committed (it was stopped in
    /// between) go back to what the checked-out branch has, on disk and in the index. Left there,
    /// a staged one would refuse every commit and a changed one every branch switch, and the
    /// unit's next read would find its bytes on disk and commit nothing. Serve reads every unit
    /// once per session, so the edit is committed then.
    fn put_back(&self) -> Result<(), String> {
        if self.checked_written.load(Ordering::Relaxed) {
            return Ok(());
        }
        let list = match self.written_file().map(fs::read_to_string) {
            Some(Ok(t)) => t,
            Some(Err(e)) if e.kind() != std::io::ErrorKind::NotFound => return Err(format!("read the mirror's {WRITTEN}: {e}")),
            _ => String::new(),
        };
        let ours = |p: &&str| *p == ".gitattributes" || (p.starts_with("world/units/") && p.ends_with(".rbxm") && !p.contains(".."));
        let paths: Vec<&str> = list.lines().filter(ours).collect();
        if !paths.is_empty() {
            let (has_head, _) = self.run(&["rev-parse", "--verify", "-q", "HEAD"])?;
            let held = if has_head { self.git(&[&["ls-tree", "-r", "--name-only", "HEAD", "--"], &paths[..]].concat())? } else { String::new() };
            let (held, new): (Vec<&str>, Vec<&str>) = paths.iter().partition(|p| held.lines().any(|h| h == **p));
            if !new.is_empty() {
                self.git(&[&["rm", "-q", "--cached", "--ignore-unmatch", "--"], &new[..]].concat())?;
            }
            for p in new {
                if let Err(e) = fs::remove_file(self.dir.join(p)) {
                    if e.kind() != std::io::ErrorKind::NotFound {
                        return Err(format!("remove {p}: {e}"));
                    }
                }
            }
            if !held.is_empty() {
                self.git(&[&["checkout", "-q", "HEAD", "--"], &held[..]].concat())?;
            }
        }
        if let Some(f) = self.written_file().filter(|f| f.exists()) {
            fs::remove_file(&f).map_err(|e| format!("remove {}: {e}", f.display()))?;
        }
        self.checked_written.store(true, Ordering::Relaxed);
        Ok(())
    }

    /// `.git/HEAD`, trimmed.
    fn head_file(&self) -> Option<String> {
        let head = fs::read_to_string(self.files_git_dir()?.join("HEAD")).ok()?;
        let head = head.trim();
        (!head.is_empty()).then(|| head.to_string())
    }

    /// HEAD's commit id from the files git just wrote (a commit always writes the branch's
    /// loose ref), without a `rev-parse`; None when that can't be read safely.
    fn head_id_from_files(&self) -> Option<String> {
        let head = self.head_file()?;
        let id = match head.strip_prefix("ref: ") {
            Some(r) if r.starts_with("refs/heads/") && !r.contains("..") => {
                fs::read_to_string(self.files_git_dir()?.join(r)).ok()?.trim().to_string()
            }
            Some(_) => return None,
            None => head,
        };
        ((id.len() == 40 || id.len() == 64) && id.chars().all(|c| c.is_ascii_hexdigit())).then_some(id)
    }

    /// Whether git config sets `user.name` and `user.email` (one run, then remembered).
    fn identity(&self) -> (bool, bool) {
        let mut cached = self.identity.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(v) = *cached {
            return v;
        }
        // exit 1 = neither is set; a spawn failure isn't remembered
        let Ok((ok, out)) = self.run(&["config", "--get-regexp", r"^user\.(name|email)$"]) else { return (false, false) };
        // `--get-regexp` lists every level (system, global, local) in that order and git uses
        // the last one, so an empty name in the repo's own config wins over a global one.
        let set = |key: &str| {
            ok && out
                .lines()
                .rev()
                .find_map(|l| {
                    let (k, v) = l.split_once(' ').unwrap_or((l, ""));
                    (k == key).then_some(v)
                })
                .is_some_and(|v| !v.trim().is_empty())
        };
        let v = (set("user.name"), set("user.email"));
        *cached = Some(v);
        v
    }

    /// Puts the mirror on `branch`, creating it if needed. Refuses if gate's own files have
    /// uncommitted changes, because switching would carry or lose them.
    pub fn ensure_branch(&self, branch: &str) -> Result<(), String> {
        self.put_back()?;
        if self.current_branch().ok().as_deref() == Some(branch) {
            return Ok(());
        }
        self.restage.store(true, Ordering::Relaxed);
        if !self.has_commits() {
            self.git(&["symbolic-ref", "HEAD", &format!("refs/heads/{branch}")])?;
            return Ok(());
        }
        let mut args = vec!["status", "--porcelain", "--"];
        args.extend(OWNED);
        args.push("world");
        // (a person's own untracked files under world/ stay where they are)
        let dirty = self.git(&args)?;
        let dirty = dirty.lines().filter(|l| !l.starts_with("?? world/")).collect::<Vec<_>>().join("\n");
        if !dirty.is_empty() {
            return Err(format!("the mirror has uncommitted changes, so it can't switch to {branch}:\n{dirty}"));
        }
        let exists = matches!(self.run(&["rev-parse", "--verify", "-q", &format!("refs/heads/{branch}")]), Ok((true, _)));
        if exists {
            self.git(&["checkout", "-q", branch])?;
            return Ok(());
        }
        // A new place's branch must not carry another place's history: start it from the
        // repo's own branch, or with no history at all.
        match self.start_point() {
            Some(from) => {
                self.git(&["checkout", "-q", "-b", branch, &from])?;
            }
            None => {
                self.git(&["checkout", "-q", "--orphan", branch])?;
                // the other place's unit files go from disk too (they are committed there);
                // write_plan cleans src/ itself
                self.git(&["rm", "-r", "-q", "-f", "--ignore-unmatch", "--", "world"])?;
                self.git(&["rm", "-r", "-q", "--cached", "--ignore-unmatch", "--", "."])?;
            }
        }
        Ok(())
    }

    /// Where a new `studio/` branch starts: the checked-out branch when it isn't another
    /// place's, else `main` or `master`, else nowhere (an orphan branch).
    fn start_point(&self) -> Option<String> {
        if let Ok(cur) = self.current_branch() {
            if !cur.starts_with("studio/") {
                return Some(cur);
            }
        }
        ["main", "master"]
            .into_iter()
            .find(|b| matches!(self.run(&["rev-parse", "--verify", "-q", &format!("refs/heads/{b}")]), Ok((true, _))))
            .map(String::from)
    }

    /// What the checked-out branch holds for unit `id` (the working tree's file).
    pub fn world_file(&self, id: &str) -> Option<Vec<u8>> {
        fs::read(self.dir.join(crate::world::mirror::unit_file(id))).ok()
    }

    /// Puts unit `id`'s file back as it was (`None`: there was none) after a failed commit. Best
    /// effort: the next commit stages whatever is there.
    pub fn restore_world_file(&self, id: &str, old: Option<&[u8]>) {
        let path = self.dir.join(crate::world::mirror::unit_file(id));
        let _ = match old {
            Some(b) => fs::write(&path, b),
            None => fs::remove_file(&path),
        };
    }

    /// Writes world unit files exactly as given (`world/units/<id>.rbxm`), after the
    /// `.gitattributes` line and textconv driver that make `git log -p` read them in words.
    /// Run on the place's branch, then [`Mirror::commit`].
    pub fn write_world(&self, units: &[(String, Vec<u8>)]) -> Result<(), String> {
        self.ensure_attributes()?;
        let attrs = self.dir.join(".gitattributes");
        let now = fs::read_to_string(&attrs).unwrap_or_default();
        let line = !now.lines().any(|l| l.trim() == WORLD_ATTRIBUTES);
        // listed before anything is written, for a serve stopped before the commit
        self.set_written(|w| {
            w.extend(units.iter().map(|(id, _)| crate::world::mirror::unit_file(id)));
            w.extend(line.then(|| ".gitattributes".to_string()));
        })?;
        if line {
            let sep = if now.is_empty() || now.ends_with('\n') { "" } else { "\n" };
            fs::write(&attrs, format!("{now}{sep}{WORLD_ATTRIBUTES}\n")).map_err(|e| format!("write .gitattributes: {e}"))?;
        }
        if !self.textconv_set.load(Ordering::Relaxed) {
            let key = format!("diff.{}.textconv", crate::world::files::ATTR_DRIVER);
            self.git(&["config", &key, &crate::world::files::textconv_command()])?;
            self.textconv_set.store(true, Ordering::Relaxed);
        }
        for (id, bytes) in units {
            let rel = crate::world::mirror::unit_file(id);
            let path = self.dir.join(&rel);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
            }
            fs::write(&path, bytes).map_err(|e| format!("write {rel}: {e}"))?;
        }
        Ok(())
    }

    /// Makes `src/` match the plan exactly and writes the two index files. `world/` is left as
    /// it is: the world mirror writes it (`write_world`).
    pub fn write_plan(&self, plan: &Plan, place_json: &str) -> Result<(), String> {
        self.ensure_attributes()?;
        let src = self.dir.join("src");
        let mut existing = BTreeSet::new();
        if src.exists() {
            walk(&src, &mut |p| {
                let rel = p.strip_prefix(&self.dir).unwrap().to_string_lossy().replace('\\', "/");
                existing.insert(rel);
            })
            .map_err(|e| format!("read {}: {e}", src.display()))?;
        }
        // Delete first, then prune empty folders, then write, so a case-only rename on Windows
        // ends with the new spelling on disk.
        for rel in &existing {
            if !plan.files.contains_key(rel) {
                // set first: a failed removal may still have changed what's on disk
                self.restage.store(true, Ordering::Relaxed);
                fs::remove_file(self.dir.join(rel)).map_err(|e| format!("remove {rel}: {e}"))?;
            }
        }
        if src.exists() {
            prune_empty(&src).map_err(|e| format!("prune: {e}"))?;
        }
        for (rel, text) in &plan.files {
            let path = self.dir.join(rel);
            if existing.contains(rel) && fs::read(&path).map(|b| b == text.as_bytes()).unwrap_or(false) {
                continue;
            }
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
            }
            fs::write(&path, text).map_err(|e| format!("write {rel}: {e}"))?;
        }
        let tree = serde_json::to_string_pretty(&plan.tree).unwrap() + "\n";
        fs::write(self.dir.join("gate-tree.json"), tree).map_err(|e| format!("write gate-tree.json: {e}"))?;
        fs::write(self.dir.join("gate-place.json"), place_json).map_err(|e| format!("write gate-place.json: {e}"))?;
        Ok(())
    }

    /// Stages gate's files and commits them. Returns the new commit id (short), or None when
    /// nothing changed. Three git runs for a change (add, one diff, commit), four after a file
    /// was deleted (`rm --cached` first); nothing else starts git (`docs/design/test-speed.md`).
    pub fn commit(&self, message: &str) -> Result<Option<String>, String> {
        let present: Vec<&str> = OWNED.iter().copied().filter(|p| self.dir.join(p).exists()).collect();
        // Re-stage src from scratch so a case-only rename (Foo -> foo) reaches git on
        // case-insensitive file systems, where `git add` alone keeps the old spelling. Only
        // a deletion can leave such a spelling behind (`restage`).
        if self.restage.load(Ordering::Relaxed) {
            self.git(&["rm", "-r", "-q", "--cached", "--ignore-unmatch", "--", "src"])?;
        }
        let world: Vec<String> = self.world_written.lock().unwrap_or_else(|e| e.into_inner()).iter().cloned().collect();
        // (one a failed commit took back is gone from disk, and maybe still staged)
        let (here, gone): (Vec<&str>, Vec<&str>) = world.iter().map(String::as_str).partition(|p| self.dir.join(p).exists());
        if !gone.is_empty() {
            let mut rm = vec!["rm", "-q", "--cached", "--ignore-unmatch", "--"];
            rm.extend(&gone);
            self.git(&rm)?;
        }
        if !present.is_empty() || !here.is_empty() {
            let mut add = vec!["add", "-A", "--"];
            add.extend(&present);
            add.extend(&here);
            self.git(&add)?;
        }
        self.restage.store(false, Ordering::Relaxed);
        // One diff answers both "anything to commit?" and "anyone else's work staged?".
        let staged = self.git(&["diff", "--cached", "--name-only"])?;
        let owned = |p: &str| OWNED.iter().any(|o| p == *o || p.starts_with(&format!("{o}/"))) || world.iter().any(|w| w == p);
        let foreign: Vec<&str> = staged.lines().filter(|p| !owned(p)).collect();
        if !foreign.is_empty() {
            // Someone else's staged work would ride along in gate's commit: refuse, and unstage
            // gate's own files again so the person's next commit doesn't take them along.
            let mut reset = vec!["reset", "-q", "--"];
            reset.extend(OWNED);
            reset.extend(world.iter().map(String::as_str));
            let _ = self.run(&reset);
            self.restage.store(true, Ordering::Relaxed);
            return Err(format!("the mirror has other staged changes; commit or unstage them: {}", foreign.join(", ")));
        }
        if staged.is_empty() {
            self.set_written(BTreeSet::clear)?;
            return Ok(None);
        }
        let mut args: Vec<&str> = vec![];
        let (name, email) = self.identity();
        if !name {
            args.extend(["-c", "user.name=gate"]);
        }
        if !email {
            args.extend(["-c", "user.email=gate@localhost"]);
        }
        args.extend(["commit", "-q", "--no-verify", "-F", "-"]);
        spawned();
        let t = std::time::Instant::now();
        let mut child = Command::new("git")
            .arg("-C")
            .arg(&self.dir)
            .args(["-c", "core.autocrlf=false", "-c", "core.longpaths=true"])
            .args(&args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .map_err(|e| format!("could not run git: {e}"))?;
        {
            use std::io::Write;
            child.stdin.take().unwrap().write_all(message.as_bytes()).map_err(|e| e.to_string())?;
        }
        let out = child.wait_with_output().map_err(|e| e.to_string())?;
        crate::trace::took(t, || "git(mirror) commit -q --no-verify -F -".to_string());
        if !out.status.success() {
            // the config may have changed (a person setting or unsetting their name): ask again
            *self.identity.lock().unwrap_or_else(|e| e.into_inner()) = None;
            return Err(format!("git commit: {}", String::from_utf8_lossy(&out.stderr).trim()));
        }
        // (a list that can't be removed only lists files the branch holds now)
        let _ = self.set_written(BTreeSet::clear);
        let id = match self.head_id_from_files() {
            Some(id) => id[..7].to_string(),
            None => self.git(&["rev-parse", "--short", "HEAD"])?,
        };
        Ok(Some(id))
    }
}

fn walk(dir: &Path, f: &mut dyn FnMut(&Path)) -> std::io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            walk(&path, f)?;
        } else {
            f(&path);
        }
    }
    Ok(())
}

/// Removes empty folders below `dir` (and `dir` itself if it ends up empty).
fn prune_empty(dir: &Path) -> std::io::Result<bool> {
    let mut empty = true;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            if !prune_empty(&entry.path())? {
                empty = false;
            }
        } else {
            empty = false;
        }
    }
    if empty {
        fs::remove_dir(dir)?;
    }
    Ok(empty)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn runs() -> usize {
        SPAWNS.with(|n| n.get())
    }

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("gate-mirror-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        d
    }

    fn plan(files: &[(&str, &str)]) -> Plan {
        Plan { files: files.iter().map(|(p, t)| (p.to_string(), t.to_string())).collect::<BTreeMap<_, _>>(), tree: vec![] }
    }

    /// What serve does per commit: branch, files, commit. Returns (commit, git runs it took).
    fn step(m: &Mirror, files: &[(&str, &str)]) -> (Option<String>, usize) {
        let before = runs();
        m.ensure_branch("studio/1").unwrap();
        m.write_plan(&plan(files), "{}\n").unwrap();
        let c = m.commit("change").unwrap();
        (c, runs() - before)
    }

    #[test]
    fn a_commit_costs_three_git_runs_and_identity_is_read_once() {
        let dir = scratch("count");
        let m = Mirror::new(&dir);
        m.ensure_repo().unwrap();
        // first commit: branch (2), rm --cached (fresh mirror), add, diff, identity, commit
        let (first, n) = step(&m, &[("src/A.luau", "a")]);
        assert!(first.is_some());
        assert_eq!(n, 7, "first commit");
        // a change: add, diff, commit; branch and commit id are read from files
        let (second, n) = step(&m, &[("src/A.luau", "a2")]);
        assert_eq!(n, 3, "a changed commit");
        let head = m.git(&["rev-parse", "HEAD"]).unwrap();
        assert_eq!(second.as_deref(), Some(&head[..7]));
        // nothing changed: add, diff
        let (none, n) = step(&m, &[("src/A.luau", "a2")]);
        assert_eq!((none, n), (None, 2), "an unchanged commit");
        // a deletion re-stages src first
        let (third, n) = step(&m, &[("src/B.luau", "b")]);
        assert!(third.is_some());
        assert_eq!(n, 4, "a commit after a deletion");
        assert_eq!(m.git(&["ls-files", "src"]).unwrap(), "src/B.luau");
        assert_eq!(m.git(&["log", "--format=%s"]).unwrap().lines().count(), 3);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_empty_name_in_the_repos_own_config_wins_over_an_earlier_one() {
        let dir = scratch("ident");
        let m = Mirror::new(&dir);
        m.ensure_repo().unwrap();
        // two values at one level: git uses the last, which is empty, like a local `name =`
        // under a global name; gate has to supply its own or the commit fails
        for key in ["user.name", "user.email"] {
            m.git(&["config", "--add", key, "Someone"]).unwrap();
            m.git(&["config", "--add", key, ""]).unwrap();
        }
        assert_eq!(m.identity(), (false, false));
        let (c, _) = step(&m, &[("src/A.luau", "a")]);
        assert!(c.is_some());
        assert_eq!(m.git(&["log", "-1", "--format=%an <%ae>"]).unwrap(), "gate <gate@localhost>");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_case_only_rename_and_foreign_staged_files_with_fewer_runs() {
        let dir = scratch("case");
        let m = Mirror::new(&dir);
        m.ensure_repo().unwrap();
        step(&m, &[("src/Foo.luau", "f")]);
        // the rename deletes Foo first, so src is re-staged: rm --cached, add, diff, commit
        let (renamed, n) = step(&m, &[("src/foo.luau", "f")]);
        assert!(renamed.is_some());
        assert_eq!(n, 4, "a case-only rename");
        assert_eq!(m.git(&["ls-files", "src"]).unwrap(), "src/foo.luau");
        // someone else's staged file: refused, and gate's own change isn't left staged
        fs::write(dir.join("mine.txt"), "x").unwrap();
        m.git(&["add", "mine.txt"]).unwrap();
        m.write_plan(&plan(&[("src/foo.luau", "f2")]), "{}\n").unwrap();
        let before = runs();
        let e = m.commit("change").unwrap_err();
        // add, diff, reset of gate's files; no commit
        assert_eq!(runs() - before, 3, "a refused commit");
        assert!(e.contains("mine.txt"), "{e}");
        assert_eq!(m.git(&["diff", "--cached", "--name-only"]).unwrap(), "mine.txt");
        // unstaged, the next commit goes through without it; the refusal re-stages src:
        // rm --cached, add, diff, commit
        m.git(&["reset", "-q", "--", "mine.txt"]).unwrap();
        let before = runs();
        assert!(m.commit("change").unwrap().is_some());
        assert_eq!(runs() - before, 4, "the commit after a refusal");
        assert_eq!(m.git(&["show", "HEAD:src/foo.luau"]).unwrap(), "f2");
        assert!(!m.git(&["ls-files"]).unwrap().contains("mine.txt"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_plan_leaves_world_alone_and_a_commit_takes_it() {
        let dir = scratch("world");
        let m = Mirror::new(&dir);
        m.ensure_repo().unwrap();
        step(&m, &[("src/A.luau", "a")]);
        let bytes: Vec<u8> = vec![0x3c, 0x72, 0x6f, 0x62, 0x6c, 0x6f, 0x78, 0x21, 0x0d, 0x0a, 0x00, 0xff];
        m.write_world(&[("shelf".into(), bytes.clone())]).unwrap();
        assert!(m.commit("world").unwrap().is_some());
        assert_eq!(m.git(&["ls-tree", "--name-only", "studio/1", "world/units/"]).unwrap(), "world/units/shelf.rbxm");
        // a scripts commit rewrites src and the index files, never world/
        let (c, _) = step(&m, &[("src/A.luau", "a2")]);
        assert!(c.is_some());
        assert_eq!(m.world_file("shelf").as_deref(), Some(&bytes[..]));
        assert_eq!(m.git(&["ls-files", "world"]).unwrap(), "world/units/shelf.rbxm");
        let attrs = fs::read_to_string(dir.join(".gitattributes")).unwrap();
        assert!(attrs.contains(WORLD_ATTRIBUTES) && attrs.contains("* -text"), "{attrs}");
        assert!(m.git(&["config", "--get", "diff.gate-world.textconv"]).unwrap().contains("world textconv"));
        let _ = fs::remove_dir_all(&dir);
    }

    /// Serve stopped between writing a unit file and its commit (staged or not): the next serve
    /// puts back what the branch has, so commits, branch switches and the unit's next read work.
    #[test]
    fn a_unit_file_a_stopped_serve_never_committed_is_put_back() {
        let dir = scratch("world-stopped");
        let m = Mirror::new(&dir);
        m.ensure_repo().unwrap();
        step(&m, &[("src/A.luau", "a")]);
        fs::create_dir_all(dir.join("world/units")).unwrap();
        fs::write(dir.join("world/units/mine.rbxm"), "x").unwrap();
        let has = |m: &Mirror, id: &str, want: Option<&[u8]>| assert_eq!(m.world_file(id).as_deref(), want, "{id}");
        // (the first write adds the attributes line too)
        m.write_world(&[("crane".into(), b"new".to_vec())]).unwrap();
        drop(m);
        let m = Mirror::new(&dir);
        m.ensure_branch("studio/2").unwrap();
        m.write_plan(&plan(&[("src/B.luau", "b")]), "{}
").unwrap();
        assert!(m.commit("two").unwrap().is_some());
        m.ensure_branch("studio/1").unwrap();
        m.write_world(&[("shelf".into(), b"one".to_vec())]).unwrap();
        assert!(m.commit("world").unwrap().is_some());
        drop(m);
        for staged in [false, true] {
            let m = Mirror::new(&dir);
            m.ensure_branch("studio/1").unwrap();
            m.write_world(&[("shelf".into(), b"two".to_vec()), ("crane".into(), b"new".to_vec())]).unwrap();
            if staged {
                m.git(&["add", "--", "world/units/shelf.rbxm", "world/units/crane.rbxm"]).unwrap();
            }
            let m = Mirror::new(&dir);
            m.ensure_branch("studio/1").unwrap();
            has(&m, "shelf", Some(b"one"));
            has(&m, "crane", None);
            assert!(step(&m, &[("src/A.luau", if staged { "a3" } else { "a2" })]).0.is_some(), "a scripts commit after it");
            m.ensure_branch("studio/2").unwrap();
            m.ensure_branch("studio/1").unwrap();
        }
        // what was committed stays, and a person's own file was never touched
        let m = Mirror::new(&dir);
        m.ensure_branch("studio/1").unwrap();
        m.write_world(&[("shelf".into(), b"two".to_vec())]).unwrap();
        assert!(m.commit("world").unwrap().is_some());
        let m = Mirror::new(&dir);
        m.ensure_branch("studio/1").unwrap();
        has(&m, "shelf", Some(b"two"));
        has(&m, "mine", Some(b"x"));
        assert_eq!(m.git(&["ls-files", "world"]).unwrap(), "world/units/shelf.rbxm");
        let _ = fs::remove_dir_all(&dir);
    }

    /// No main or master (the usual mirror gate made itself): another place's branch starts with
    /// nothing of the first one's world, and a person's own file under world/ is never taken.
    #[test]
    fn a_new_places_branch_takes_no_other_places_world_files() {
        let dir = scratch("world-two");
        let m = Mirror::new(&dir);
        m.ensure_repo().unwrap();
        step(&m, &[("src/A.luau", "a")]);
        m.write_world(&[("shelf".into(), b"one".to_vec())]).unwrap();
        assert!(m.commit("world").unwrap().is_some());
        fs::write(dir.join("world/mine.txt"), "x").unwrap();
        m.ensure_branch("studio/2").unwrap();
        m.write_plan(&plan(&[("src/B.luau", "b")]), "{}\n").unwrap();
        assert!(m.commit("two").unwrap().is_some());
        assert_eq!(m.git(&["ls-tree", "-r", "--name-only", "studio/2", "--", "world"]).unwrap(), "");
        assert!(m.world_file("shelf").is_none() && dir.join("world/mine.txt").exists());
        // back on the first place's branch its unit is there again
        m.ensure_branch("studio/1").unwrap();
        assert_eq!(m.world_file("shelf").as_deref(), Some(&b"one"[..]));
        // a commit that failed takes its file back: the next commit goes through without it
        m.write_world(&[("crane".into(), b"two".to_vec())]).unwrap();
        m.git(&["add", "--", "world/units/crane.rbxm"]).unwrap();
        m.restore_world_file("crane", None);
        m.write_plan(&plan(&[("src/A.luau", "a2")]), "{}\n").unwrap();
        assert!(m.commit("change").unwrap().is_some());
        assert_eq!(m.git(&["ls-files", "world"]).unwrap(), "world/units/shelf.rbxm");
        let _ = fs::remove_dir_all(&dir);
    }
}

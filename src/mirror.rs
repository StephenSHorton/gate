//! The mirror: a git repository on disk that holds what Studio has, one commit per quiet spell.

use crate::layout::Plan;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

pub struct Mirror {
    pub dir: PathBuf,
}

/// Files gate owns in the mirror. Anything else in the repository is left alone.
const OWNED: [&str; 4] = ["src", "gate-tree.json", "gate-place.json", ".gitattributes"];

impl Mirror {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    fn run(&self, args: &[&str]) -> Result<(bool, String), String> {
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

    /// The OWNED paths that exist on disk or in the index; a pathspec that matches nothing
    /// makes git add and git commit fail.
    fn owned_present(&self) -> Result<Vec<&'static str>, String> {
        let mut out = vec![];
        for p in OWNED {
            if self.dir.join(p).exists() || !self.git(&["ls-files", "--", p])?.is_empty() {
                out.push(p);
            }
        }
        Ok(out)
    }

    fn has_commits(&self) -> bool {
        matches!(self.run(&["rev-parse", "--verify", "-q", "HEAD"]), Ok((true, _)))
    }

    pub fn current_branch(&self) -> Result<String, String> {
        self.git(&["symbolic-ref", "--short", "HEAD"])
    }

    /// Puts the mirror on `branch`, creating it if needed. Refuses if gate's own files have
    /// uncommitted changes, because switching would carry or lose them.
    pub fn ensure_branch(&self, branch: &str) -> Result<(), String> {
        if self.current_branch().ok().as_deref() == Some(branch) {
            return Ok(());
        }
        if !self.has_commits() {
            self.git(&["symbolic-ref", "HEAD", &format!("refs/heads/{branch}")])?;
            return Ok(());
        }
        let mut args = vec!["status", "--porcelain", "--"];
        args.extend(OWNED);
        let dirty = self.git(&args)?;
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

    /// Makes `src/` match the plan exactly and writes the two index files.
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

    /// Stages gate's files and commits them. Returns the new commit id, or None when nothing changed.
    pub fn commit(&self, message: &str) -> Result<Option<String>, String> {
        // Someone else's staged work would ride along in gate's commit: refuse instead.
        let staged = self.git(&["diff", "--cached", "--name-only"])?;
        let foreign: Vec<&str> = staged
            .lines()
            .filter(|p| !OWNED.iter().any(|o| *p == *o || p.starts_with(&format!("{o}/"))))
            .collect();
        if !foreign.is_empty() {
            return Err(format!("the mirror has other staged changes; commit or unstage them: {}", foreign.join(", ")));
        }
        let owned = self.owned_present()?;
        if owned.is_empty() {
            return Ok(None);
        }
        // Re-stage src from scratch so a case-only rename (Foo -> foo) reaches git on
        // case-insensitive file systems, where `git add` alone keeps the old spelling.
        if owned.contains(&"src") {
            self.git(&["rm", "-r", "-q", "--cached", "--ignore-unmatch", "--", "src"])?;
        }
        let mut add = vec!["add", "-A", "--"];
        add.extend(owned.iter().filter(|p| self.dir.join(p).exists()));
        if add.len() > 3 {
            self.git(&add)?;
        }
        let (same, _) = self.run(&["diff", "--cached", "--quiet"])?;
        if same {
            return Ok(None);
        }
        let mut args: Vec<&str> = vec![];
        let set = |key: &str| self.run(&["config", key]).map(|(ok, v)| ok && !v.is_empty()).unwrap_or(false);
        if !set("user.name") {
            args.extend(["-c", "user.name=gate"]);
        }
        if !set("user.email") {
            args.extend(["-c", "user.email=gate@localhost"]);
        }
        args.extend(["commit", "-q", "--no-verify", "-F", "-"]);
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
        if !out.status.success() {
            return Err(format!("git commit: {}", String::from_utf8_lossy(&out.stderr).trim()));
        }
        Ok(Some(self.git(&["rev-parse", "--short", "HEAD"])?))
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

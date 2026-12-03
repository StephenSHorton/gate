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

use crate::layout::{Place, ScriptMsg};
use crate::project::Desired;
use serde::Serialize;
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::PathBuf;
use std::process::Command;

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(tag = "op", rename_all = "camelCase")]
pub enum Op {
    /// Make sure a container exists (created as `class` if missing, left alone if present).
    Dir { path: Vec<String>, class: String },
    /// Create (expect None: must not exist) or replace (Source must equal expect) a script.
    Put { path: Vec<String>, class: String, source: String, stamp: String, expect: Option<String> },
    /// Delete a gate-written script whose Source still equals expect.
    Del { path: Vec<String>, expect: String },
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Refusal {
    pub path: String,
    pub reason: String,
}

#[derive(Debug, Default, Serialize)]
pub struct PlanOut {
    pub ops: Vec<Op>,
    pub refused: Vec<Refusal>,
    pub unchanged: usize,
    pub merged: Vec<String>,
    /// Every base a script in the place may carry after this push: keep them reachable.
    #[serde(skip)]
    pub keep: std::collections::BTreeSet<String>,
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
/// before stamps were git blob ids.
pub fn stamp_matches(stamp: &str, text: &str) -> bool {
    if stamp.len() == 16 {
        use sha2::{Digest, Sha256};
        let d = Sha256::digest(text.as_bytes());
        return d.iter().take(8).map(|b| format!("{b:02x}")).collect::<String>() == stamp;
    }
    stamp == hash(text)
}

const BASES_REF: &str = "refs/gate/bases";

/// Every text gate has delivered, by stamp, so a later push can merge against it: a cache in
/// `dir`, and the project's git repo (`repo`) as the store worktrees and machines share.
pub struct Objects {
    pub dir: PathBuf,
    pub repo: Option<PathBuf>,
    /// Push `refs/gate/bases` to origin after each push, for other machines.
    pub share: bool,
    fetched: std::sync::atomic::AtomicBool,
}

fn git(repo: &std::path::Path, args: &[&str], input: Option<&[u8]>) -> Result<Vec<u8>, String> {
    use std::io::Write;
    use std::process::Stdio;
    let mut child = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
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

impl Objects {
    /// The store for a project file: its folder's `.gate/objects`, plus the git repo it's in.
    pub fn for_project(project_file: &std::path::Path, share: bool) -> Self {
        let folder = project_file.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(std::path::Path::new("."));
        let repo = git(folder, &["rev-parse", "--show-toplevel"], None)
            .ok()
            .map(|o| PathBuf::from(String::from_utf8_lossy(&o).trim()));
        Self::new(folder.join(".gate").join("objects"), repo, share)
    }

    pub fn new(dir: PathBuf, repo: Option<PathBuf>, share: bool) -> Self {
        Self { dir, repo, share, fetched: false.into() }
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
        let repo = self.repo.as_ref()?;
        let read = || git(repo, &["cat-file", "blob", h], None).ok().and_then(|b| String::from_utf8(b).ok());
        if let Some(t) = read() {
            return Some(t);
        }
        // Another machine may have pushed it: fetch the shared bases once per serve.
        if !self.fetched.swap(true, std::sync::atomic::Ordering::SeqCst)
            && git(repo, &["fetch", "--quiet", "origin", &format!("+{BASES_REF}:{BASES_REF}")], None).is_ok()
        {
            return read();
        }
        None
    }

    /// Makes every base in `stamps` reachable from `refs/gate/bases` (so git never collects it),
    /// and pushes that ref to origin when sharing. Stamps that aren't git blob ids are skipped.
    pub fn keep(&self, stamps: &std::collections::BTreeSet<String>) -> Result<(), String> {
        let Some(repo) = &self.repo else { return Ok(()) };
        let ids: Vec<&String> = stamps.iter().filter(|h| h.len() == 40).collect();
        if ids.is_empty() {
            return Ok(());
        }
        // One git process answers which bases git already has.
        let query: String = ids.iter().map(|h| format!("{h}
")).collect();
        let answer = git(repo, &["cat-file", "--batch-check=%(objectname)"], Some(query.as_bytes()))?;
        let have: std::collections::HashSet<String> =
            String::from_utf8_lossy(&answer).lines().filter(|l| !l.ends_with("missing")).map(String::from).collect();
        if let Ok(cur) = git(repo, &["rev-parse", "--verify", "--quiet", &format!("{BASES_REF}^{{tree}}")], None) {
            // Nothing new to keep: leave the ref alone.
            let listed = git(repo, &["ls-tree", "--name-only", String::from_utf8_lossy(&cur).trim()], None).unwrap_or_default();
            let listed: std::collections::BTreeSet<String> = String::from_utf8_lossy(&listed).lines().map(String::from).collect();
            if ids.iter().all(|h| listed.contains(*h)) && listed.len() == ids.len() {
                return Ok(());
            }
        }
        let mut tree = String::new();
        for h in ids {
            if !have.contains(h) {
                let Some(text) = self.get(h) else { continue };
                let id = git(repo, &["hash-object", "-w", "--stdin"], Some(text.as_bytes()))?;
                if String::from_utf8_lossy(&id).trim() != h {
                    return Err(format!("git stored {h} under another id"));
                }
            }
            tree.push_str(&format!("100644 blob {h}\t{h}\n"));
        }
        if tree.is_empty() {
            return Ok(());
        }
        let tree_id = git(repo, &["mktree"], Some(tree.as_bytes()))?;
        let tree_id = String::from_utf8_lossy(&tree_id).trim().to_string();
        let commit = git(
            repo,
            &["-c", "user.name=gate", "-c", "user.email=gate@localhost", "commit-tree", &tree_id, "-m", "gate: bases in use"],
            None,
        )?;
        let commit = String::from_utf8_lossy(&commit).trim().to_string();
        git(repo, &["update-ref", BASES_REF, &commit], None)?;
        if self.share {
            let repo = repo.clone();
            std::thread::spawn(move || {
                if let Err(e) = git(&repo, &["push", "--quiet", "origin", &format!("+{BASES_REF}:{BASES_REF}")], None) {
                    eprintln!("gate: couldn't share bases: {e}");
                }
            });
        }
        Ok(())
    }
}

/// `git merge-file`: Ok(merged) or Err(number of conflicting hunks, or an error).
pub fn merge3(tmp: &std::path::Path, base: &str, studio: &str, project: &str) -> Result<String, String> {
    fs::create_dir_all(tmp).map_err(|e| e.to_string())?;
    let n = std::process::id();
    let files = [("studio", studio), ("base", base), ("project", project)].map(|(k, t)| {
        let p = tmp.join(format!("merge-{n}-{k}"));
        (p, t)
    });
    for (p, t) in &files {
        fs::write(p, t).map_err(|e| e.to_string())?;
    }
    let out = Command::new("git")
        .args(["merge-file", "-p", "-L", "studio", "-L", "base", "-L", "project"])
        .args(files.iter().map(|(p, _)| p))
        .output()
        .map_err(|e| format!("could not run git merge-file: {e}"));
    for (p, _) in &files {
        let _ = fs::remove_file(p);
    }
    let out = out?;
    match out.status.code() {
        Some(0) => Ok(String::from_utf8_lossy(&out.stdout).into_owned()),
        Some(c) if c > 0 => Err(format!("{c} conflicting change{}", if c == 1 { "" } else { "s" })),
        _ => Err(format!("git merge-file failed: {}", String::from_utf8_lossy(&out.stderr).trim())),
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
    // containers known to exist: every ancestor of a live script
    let mut known: BTreeSet<Vec<String>> = BTreeSet::new();
    for s in live.scripts.values() {
        let p = names(s);
        for i in 1..p.len() {
            known.insert(p[..i].to_vec());
        }
    }

    let mut puts = vec![];
    for (path, want) in &desired.insts {
        let dotted = path.join(".");
        let Some(source) = &want.source else {
            if !known.contains(path) && !by_path.contains_key(path) {
                out.ops.push(Op::Dir { path: path.clone(), class: want.class.clone() });
            }
            continue;
        };
        let stamp = match objects.put(source) {
            Ok(h) => {
                out.keep.insert(h.clone());
                h
            }
            Err(e) => {
                out.refused.push(Refusal { path: dotted, reason: format!("couldn't keep a copy to merge with later: {e}") });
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
        let Some(l) = by_path.get(path) else {
            puts.push(put(source.clone(), None));
            continue;
        };
        if l.class() != want.class {
            out.refused.push(Refusal {
                path: dotted,
                reason: format!("is a {} in Studio but the project wants a {}", l.class(), want.class),
            });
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
                    match objects.get(s) {
                        Some(base) => match merge3(&objects.dir.join("tmp"), &base, &l.source, source) {
                            Ok(m) => {
                                out.merged.push(dotted);
                                puts.push(put(m, expect));
                            }
                            Err(why) => out.refused.push(Refusal {
                                path: dotted,
                                reason: format!("edited in Studio and in the project: {why}"),
                            }),
                        },
                        None => out.refused.push(Refusal {
                            path: dotted,
                            reason: "edited in Studio, and this computer has no copy of what gate wrote to merge with"
                                .into(),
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
                    });
                }
            }
        }
    }

    // deletions: only stamped scripts inside a $path mount that the project no longer has
    let mut dels = vec![];
    for (path, l) in &by_path {
        if desired.insts.contains_key(path) || !desired.mounts.iter().any(|m| path.starts_with(m) && path != m) {
            continue;
        }
        let Some(s) = &l.stamp else { continue };
        if stamp_matches(s, &l.source) || opts.force {
            dels.push(Op::Del { path: path.clone(), expect: l.source.clone() });
        } else {
            out.refused.push(Refusal {
                path: path.join("."),
                reason: "removed from the project but edited in Studio; left in place".into(),
            });
        }
    }

    // containers first (shallow to deep), then scripts (shallow to deep), deletions deepest first
    let depth = |op: &Op| match op {
        Op::Dir { path, .. } | Op::Put { path, .. } | Op::Del { path, .. } => path.len(),
    };
    let key = |op: &Op| match op {
        Op::Dir { path, .. } | Op::Put { path, .. } | Op::Del { path, .. } => path.clone(),
    };
    // a container and a script both live in one shallow-to-deep order, since a script with
    // children (init) must exist before its children
    let mut creates: Vec<Op> = out.ops.drain(..).chain(puts).collect();
    creates.sort_by(|a, b| depth(a).cmp(&depth(b)).then(key(a).cmp(&key(b))));
    dels.sort_by(|a, b| depth(b).cmp(&depth(a)).then(key(a).cmp(&key(b))));
    out.ops = creates.into_iter().chain(dels).collect();
    out.refused.sort_by(|a, b| a.path.cmp(&b.path));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::{Link, ScriptMsg};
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
                Op::Del { path, .. } => format!("del {}", path.join(".")),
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
        assert!(p.refused[0].reason.contains("conflicting"), "{:?}", p.refused);
        // project unchanged: Studio's edit stays
        let d = desired(&[("ReplicatedStorage.TS.A", "ModuleScript", Some(base))]);
        let p = plan(&d, &l, &o, PushOpts::default());
        assert!(p.ops.is_empty() && p.refused.is_empty());
        assert_eq!(p.unchanged, 1);
    }

    #[test]
    fn unstamped_needs_adopt_and_wrong_class_refuses() {
        let o = objects();
        let d = desired(&[("ReplicatedStorage.TS.A", "ModuleScript", Some("new")), ("ReplicatedStorage.TS.B", "Script", Some("b"))]);
        let l = live(&[(1, "ReplicatedStorage.TS.A", "ModuleScript", "old", None), (2, "ReplicatedStorage.TS.B", "ModuleScript", "b", None)]);
        let p = plan(&d, &l, &o, PushOpts::default());
        assert!(p.ops.is_empty());
        assert_eq!(p.refused.len(), 2);
        let p = plan(&d, &l, &o, PushOpts { adopt: true, force: false });
        assert_eq!(p.ops.len(), 1);
        assert_eq!(p.refused.len(), 1);
        assert!(p.refused[0].reason.contains("wants a Script"));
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
}

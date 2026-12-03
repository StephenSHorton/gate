//! Works out what a push does to Studio, script by script, without ever writing over text
//! gate hasn't seen.
//!
//! Every script gate writes carries a `GateHash` attribute: the hash of the project text it
//! delivered (the base). The mirror reports each script's live text and that stamp, so:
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
}

#[derive(Clone, Copy, Debug, Default)]
pub struct PushOpts {
    /// Replace scripts gate didn't write (first push into a place another tool synced).
    pub adopt: bool,
    /// Replace Studio edits instead of merging or refusing.
    pub force: bool,
}

/// First 16 hex digits of SHA-256: the stamp.
pub fn hash(text: &str) -> String {
    use sha2::{Digest, Sha256};
    let d = Sha256::digest(text.as_bytes());
    d.iter().take(8).map(|b| format!("{b:02x}")).collect()
}

/// Every text gate has delivered, by stamp, so a later push can merge against it.
pub struct Objects {
    pub dir: PathBuf,
}

impl Objects {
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
        if !h.chars().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        fs::read_to_string(self.dir.join(h)).ok()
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
            Ok(h) => h,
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
        let live_hash = hash(&l.source);
        let expect = Some(l.source.clone());
        match &l.stamp {
            Some(s) if *s == live_hash => {
                // untouched in Studio since gate wrote it
                if *s == stamp {
                    out.unchanged += 1;
                } else {
                    puts.push(put(source.clone(), expect));
                }
            }
            Some(s) => {
                // edited in Studio since gate wrote it
                if live_hash == stamp || opts.force {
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
                if live_hash == stamp || opts.adopt || opts.force {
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
        if *s == hash(&l.source) || opts.force {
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
        Objects { dir: d }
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

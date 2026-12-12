//! `gate world status --shared` (W5-stale-copy, roadmap decision D5 (b)): per copy of the
//! project's place, the commit `gate test` last tested for its worktree, how far that commit is
//! from `main` and from the landed commit, how old the copy's base is (`behindSecs`), and the
//! Studio version its Studio last reported against the shared Studio's. Read-only: no Studio is
//! asked for anything, and nothing here goes into `gate land` (design: docs/design/world.md
//! section 9, "Built (W5-stale-copy)").
//!
//! Where the facts come from: `tested`, `baseSaved` and `studio` in `~/.gate/copies.json`
//! ([`crate::copies::CopyEntry`]), `main` and `refs/gate/landed/<placeId>` (the landed cache)
//! in the project's git repo, and the shared place's session in a running serve's `gate status`
//! (`studioVersion`; plugin feature `studioVersion`). Each one that is missing is said in words
//! (`notes`), never left blank.

use super::cli::{Ctx, Out};
use crate::copies::{CopyEntry, STUDIO_VERSION_FEATURE};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// The branch lands come from (`gate land --branch`'s default).
const MAIN: &str = "main";

/// The shared Studio's version as serve knows it, or why it is unknown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SharedStudio {
    pub version: Option<String>,
    pub note: Option<String>,
}

/// What git says about one commit against a tip: `behind` = commits the tip has that it lacks,
/// `ahead` = the other way. Err: why it can't tell.
pub type Distance = Result<(u64, u64), String>;

/// The repo facts the report needs; [`git_facts`] in real runs, made up in unit tests.
pub trait Repo {
    /// `main`'s commit, and the landed commit of `place` (the local cache).
    fn tips(&self, place: u64) -> (Option<String>, Option<String>);
    fn distance(&self, commit: &str, tip: &str) -> Distance;
}

/// The project's git worktree.
pub struct GitRepo(pub PathBuf);

impl Repo for GitRepo {
    fn tips(&self, place: u64) -> (Option<String>, Option<String>) {
        let sha = |r: &str| crate::land::git(&self.0, &["rev-parse", "--verify", "--quiet", &format!("{r}^{{commit}}")]).ok().filter(|s| !s.is_empty());
        (sha(&format!("refs/heads/{MAIN}")), sha(&format!("refs/gate/landed/{place}")))
    }

    fn distance(&self, commit: &str, tip: &str) -> Distance {
        if commit == tip {
            return Ok((0, 0));
        }
        let out = crate::land::git(&self.0, &["rev-list", "--left-right", "--count", &format!("{tip}...{commit}")])
            .map_err(|_| format!("{} isn't in this clone (git fetch, then look again)", short(commit)))?;
        let mut n = out.split_whitespace().map(|x| x.parse::<u64>().unwrap_or(0));
        Ok((n.next().unwrap_or(0), n.next().unwrap_or(0)))
    }
}

/// The git worktree `project` is in, or None outside git.
pub fn git_facts(project: &Path) -> Option<GitRepo> {
    crate::copies::worktree_of(project.parent().unwrap_or(project)).0.map(GitRepo)
}

fn short(sha: &str) -> &str {
    &sha[..sha.len().min(10)]
}

/// The shared place's Studio version from serve's `gate status` body (`places[].studioVersion`).
pub fn shared_studio(status: Result<Value, String>, place: u64) -> SharedStudio {
    let unknown = |note: String| SharedStudio { version: None, note: Some(note) };
    let v = match status {
        Ok(v) => v,
        Err(e) => return unknown(format!("unknown: no gate serve to ask ({e})")),
    };
    let Some(p) = v["places"].as_array().into_iter().flatten().find(|p| p["placeId"].as_u64() == Some(place)) else {
        return unknown(format!("unknown: place {place} isn't connected to this gate serve"));
    };
    if p["connected"] != true {
        return unknown(format!("unknown: place {place}'s Studio isn't connected to this gate serve now"));
    }
    match p["studioVersion"].as_str() {
        Some(s) => SharedStudio { version: Some(s.to_string()), note: None },
        None => unknown(format!(
            "unknown: the shared Studio's Gate plugin doesn't report its version (no {STUDIO_VERSION_FEATURE:?} feature: it is older than this gate). Run gate plugin install there; Studio loads it on its next start"
        )),
    }
}

/// The report for the copies of `place` (test places left out), `now` in Unix seconds. Pure.
pub fn report(place: u64, copies: &[CopyEntry], repo: Option<&dyn Repo>, shared: &SharedStudio, now: u64) -> Out {
    let (main, landed) = repo.map(|r| r.tips(place)).unwrap_or((None, None));
    let mut rows = vec![];
    let mut text = format!(
        "place {place}: {MAIN} {}, landed {}, shared Studio {}\n",
        main.as_deref().map(short).unwrap_or("?"),
        landed.as_deref().map(short).unwrap_or("none here"),
        shared.version.as_deref().unwrap_or("unknown")
    );
    if let Some(n) = &shared.note {
        text.push_str(&format!("  {n}\n"));
    }
    let mine: Vec<&CopyEntry> = copies.iter().filter(|c| c.source_place == place && !crate::testrun::is_test(c)).collect();
    if mine.is_empty() {
        text.push_str("no copies of this place (gate copy new)\n");
    }
    for c in mine {
        let mut notes: Vec<String> = vec![];
        let tested = c.tested.as_ref();
        let against = |tip: &Option<String>, what: &str, notes: &mut Vec<String>| -> Value {
            let (Some(t), Some(tip), Some(repo)) = (tested, tip, repo) else { return Value::Null };
            match repo.distance(&t.commit, tip) {
                Ok((behind, ahead)) => json!({"behind": behind, "ahead": ahead}),
                Err(e) => {
                    notes.push(format!("can't compare with {what}: {e}"));
                    Value::Null
                }
            }
        };
        let vs_main = against(&main, MAIN, &mut notes);
        let vs_landed = against(&landed, "the landed commit", &mut notes);
        if tested.is_none() {
            notes.push("never tested here: gate test records the commit it ran at".into());
        }
        if repo.is_none() {
            notes.push("not in a git repo: can't compare with main or the landed commit".into());
        }
        let behind_secs = c.behind_secs(now);
        if behind_secs.is_none() {
            notes.push("base age unknown: the copy's base save time wasn't recorded (made with an older gate, from an older --version, or Roblox didn't list versions); gate copy refresh records it".into());
        }
        let studio = c.studio.as_ref().map(|s| s.version.clone());
        let differs = match (&studio, &shared.version) {
            (Some(a), Some(b)) => Some(a != b),
            _ => None,
        };
        if studio.is_none() {
            notes.push(format!(
                "Studio version unknown: its Gate plugin hasn't reported one (no {STUDIO_VERSION_FEATURE:?} feature: older than this gate, or the copy hasn't started since). gate plugin install, then restart the copy (gate studio down/up)"
            ));
        }
        if differs == Some(true) {
            notes.push("its Studio version differs from the shared Studio's: bytes may differ, so units take the merge path at land (correct, slower)".into());
        }

        let tested_text = match tested {
            None => "never tested".to_string(),
            Some(t) => {
                let mut s = format!("tested {} ({}{}, {})", short(&t.commit), match (t.passed, t.partial) {
                    (true, false) => "passed",
                    (true, true) => "only some specs ran, passed",
                    (false, false) => "failed",
                    (false, true) => "only some specs ran, failed",
                }, if t.dirty { ", worktree dirty" } else { "" }, t.at);
                let dist = |v: &Value, what: &str| match (v["behind"].as_u64(), v["ahead"].as_u64()) {
                    (Some(0), Some(0)) => format!(", is {what}"),
                    (Some(b), Some(a)) => format!(", {b} behind {what}{}", if a > 0 { format!(" and {a} ahead") } else { String::new() }),
                    _ => String::new(),
                };
                s.push_str(&dist(&vs_main, MAIN));
                s.push_str(&dist(&vs_landed, "landed"));
                s
            }
        };
        let age = behind_secs.map(|s| format!("base {} old", ago(s))).unwrap_or_else(|| "base age unknown".into());
        text.push_str(&format!("{}: {tested_text}; {age}; Studio {}\n", c.id, studio.as_deref().unwrap_or("unknown")));
        for n in &notes {
            text.push_str(&format!("  {n}\n"));
        }
        rows.push(json!({
            "id": c.id,
            "worktree": c.worktree.as_deref().map(crate::copies::display_path),
            "made": c.commit,
            "tested": c.tested,
            "main": vs_main,
            "landed": vs_landed,
            "version": c.version,
            "base": c.base,
            "behindSecs": behind_secs,
            "studioVersion": studio,
            "studioSeen": c.studio.as_ref().map(|s| s.at.clone()),
            "studioDiffers": differs,
            "notes": notes,
        }));
    }
    let v = json!({
        "place": place,
        "main": main,
        "landed": landed,
        "sharedStudio": {"version": shared.version, "note": shared.note},
        "copies": rows,
        "exitCode": 0,
    });
    Out { code: 0, v, text }
}

fn ago(secs: u64) -> String {
    match secs {
        s if s < 120 => format!("{s} s"),
        s if s < 7200 => format!("{} min", s / 60),
        s if s < 172_800 => format!("{} h", s / 3600),
        s => format!("{} days", s / 86400),
    }
}

/// `gate world status --shared`.
pub fn status_shared(ctx: &Ctx) -> Out {
    let run = || -> Result<Out, String> {
        let place = match crate::project::serve_place_ids(&ctx.project)?.as_slice() {
            [one] => *one,
            [] => return Err(format!("{} has no servePlaceIds, so gate can't tell which place's copies to show", ctx.project.display())),
            many => return Err(format!("{} lists several places {many:?}; gate world status --shared shows one place's copies", ctx.project.display())),
        };
        let reg = crate::copies::Copies::open()?.load()?;
        let repo = git_facts(&ctx.cwd.join(&ctx.project));
        let status = super::cli::http(ctx.port, "GET", "/gate/status", b"").and_then(|(code, body)| {
            if code == 200 {
                serde_json::from_slice(&body).map_err(|e| e.to_string())
            } else {
                Err(format!("gate serve answered {code}"))
            }
        });
        let shared = shared_studio(status, place);
        Ok(report(place, &reg.copies, repo.as_ref().map(|r| r as &dyn Repo), &shared, crate::auth::now()))
    };
    run().unwrap_or_else(|e| Out::err(1, e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    struct Fake {
        main: Option<String>,
        landed: Option<String>,
        dist: BTreeMap<(String, String), (u64, u64)>,
    }

    impl Repo for Fake {
        fn tips(&self, _: u64) -> (Option<String>, Option<String>) {
            (self.main.clone(), self.landed.clone())
        }
        fn distance(&self, commit: &str, tip: &str) -> Distance {
            if commit == tip {
                return Ok((0, 0));
            }
            self.dist.get(&(commit.to_string(), tip.to_string())).copied().ok_or_else(|| format!("{commit} isn't in this clone"))
        }
    }

    fn copy(v: Value) -> CopyEntry {
        let mut base = json!({"id": "a", "file": "f", "sourcePlace": 5, "version": 18, "base": "s1", "worktree": "C:/wt/a",
            "commit": "made0", "created": "2026-12-01T00:00:00Z"});
        for (k, x) in v.as_object().unwrap() {
            base[k] = x.clone();
        }
        serde_json::from_value(base).unwrap()
    }

    #[test]
    fn copies_show_tested_commit_distance_base_age_and_studio_version() {
        let now = crate::auth::parse_iso("2026-12-01T03:00:00Z").unwrap();
        let copies = vec![
            copy(json!({"id": "fresh", "tested": {"commit": "m1", "dirty": false, "passed": true, "at": "2026-12-01T02:00:00Z", "in": "copy"},
                "baseSaved": {"base": "s1", "at": "2026-12-01T00:00:00Z"}, "studio": {"version": "0.700", "at": "2026-12-01T02:00:00Z"}})),
            copy(json!({"id": "stale", "tested": {"commit": "old", "dirty": true, "passed": false, "at": "2026-11-30T00:00:00Z", "in": "place"},
                "studio": {"version": "0.699", "at": "2026-11-30T00:00:00Z"}})),
            copy(json!({"id": "never"})),
            copy(json!({"id": "gone", "tested": {"commit": "lost", "dirty": false, "passed": true, "partial": true, "at": "2026-11-30T00:00:00Z", "in": "copy"}})),
            copy(json!({"id": "other-place", "sourcePlace": 6})),
            copy(json!({"id": "test-1", "kind": "test"})),
        ];
        let fake = Fake {
            main: Some("m1".into()),
            landed: Some("l0".into()),
            dist: BTreeMap::from([
                (("m1".into(), "l0".into()), (0, 2)),
                (("old".into(), "m1".into()), (3, 1)),
                (("old".into(), "l0".into()), (1, 1)),
            ]),
        };
        let shared = SharedStudio { version: Some("0.700".into()), note: None };
        let out = report(5, &copies, Some(&fake), &shared, now);
        assert_eq!(out.code, 0);
        let rows = out.v["copies"].as_array().unwrap();
        let ids: Vec<&str> = rows.iter().map(|r| r["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["fresh", "stale", "never", "gone"], "other places and test places are left out");
        let row = |id: &str| rows.iter().find(|r| r["id"] == id).unwrap().clone();

        let f = row("fresh");
        assert_eq!((&f["main"], &f["landed"]), (&json!({"behind": 0, "ahead": 0}), &json!({"behind": 0, "ahead": 2})));
        assert_eq!((f["behindSecs"].as_u64(), f["studioDiffers"].as_bool()), (Some(3 * 3600), Some(false)));
        assert_eq!(f["notes"], json!([]));

        let s = row("stale");
        assert_eq!((&s["main"], &s["landed"]), (&json!({"behind": 3, "ahead": 1}), &json!({"behind": 1, "ahead": 1})));
        assert_eq!((s["behindSecs"].is_null(), s["studioDiffers"].as_bool()), (true, Some(true)));
        let notes = s["notes"].to_string();
        assert!(notes.contains("base age unknown") && notes.contains("merge path"), "{notes}");

        assert!(out.text.contains("gone: tested lost (only some specs ran, passed") && row("gone")["tested"]["partial"] == true, "{}", out.text);
        let n = row("never");
        assert!(n["tested"].is_null() && n["main"].is_null() && n["studioVersion"].is_null() && n["studioDiffers"].is_null());
        let notes = n["notes"].to_string();
        assert!(notes.contains("never tested") && notes.contains("Studio version unknown") && notes.contains("gate plugin install"), "{notes}");

        let g = row("gone");
        assert!(g["main"].is_null() && g["notes"].to_string().contains("lost isn't in this clone"), "{g}");

        assert!(out.text.contains("fresh: tested m1 (passed, 2026-12-01T02:00:00Z), is main, 0 behind landed and 2 ahead; base 3 h old; Studio 0.700"), "{}", out.text);
        assert!(out.text.contains("stale: tested old (failed, worktree dirty, 2026-11-30T00:00:00Z), 3 behind main and 1 ahead, 1 behind landed and 1 ahead; base age unknown; Studio 0.699"), "{}", out.text);
        assert!(out.text.contains("never: never tested;"), "{}", out.text);

        // outside git and with no serve: every comparison says why it is missing
        let shared = shared_studio(Err("refused".into()), 5);
        let out = report(5, &copies[..1], None, &shared, now);
        let f = &out.v["copies"][0];
        assert!(f["main"].is_null() && f["studioDiffers"].is_null() && f["notes"].to_string().contains("not in a git repo"), "{f}");
        assert!(out.v["sharedStudio"]["note"].as_str().unwrap().contains("no gate serve"), "{}", out.v);
    }

    #[test]
    fn the_shared_studio_version_comes_from_serves_status_or_says_why_not() {
        let status = |p: Value| Ok(json!({"places": [p]}));
        assert_eq!(shared_studio(status(json!({"placeId": 5, "connected": true, "studioVersion": "0.700"})), 5).version.as_deref(), Some("0.700"));
        let older = shared_studio(status(json!({"placeId": 5, "connected": true, "studioVersion": null})), 5);
        assert!(older.version.is_none() && older.note.unwrap().contains("gate plugin install"));
        assert!(shared_studio(status(json!({"placeId": 5, "connected": false})), 5).note.unwrap().contains("isn't connected"));
        assert!(shared_studio(status(json!({"placeId": 6, "connected": true})), 5).note.unwrap().contains("isn't connected"));
    }
}

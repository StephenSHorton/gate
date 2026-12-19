//! `gate test --copy`: the project's specs run inside the agent's own running copy, instead of a
//! second Studio. Design: docs/design/place-copies.md section 6, "In the agent's copy".
//!
//! How a run goes ([`start`]):
//! 1. Serve checks the copy: up, held by this serve, its plugin says [`FEATURE`], made for the
//!    git worktree the test project is in and from a project in the same folder, not playing, no
//!    other run in it, no job in its slot. Then it marks the copy as running a test
//!    ([`Gate::begin_copy_test`], the check and the mark in one hold of the Gate lock): pushes,
//!    world jobs and refreshes get the usual `retry` refusal until the run is over.
//! 2. The copy's session gets a `test` outbox op naming the copy; its edit plugin calls
//!    `StudioTestService:ExecuteRunModeAsync`. No job is queued: the copy's edit DataModel and
//!    its file are never written.
//! 3. In the run-mode DataModel (a throwaway clone) the plugin reads the test project's modules
//!    from `GET /gate/test/files` ([`modules`]: specs, Jest, the RuntimeLib#3011 patch and the
//!    `jest.config` stubs), puts what differs there, takes out modules gate delivered that the
//!    build no longer has, runs Jest and posts the result.
//! 4. The run is `done` once the edit plugin says run mode ended. Serve never stops or kills
//!    the copy, whatever happened: at `--timeout` the run-mode side ends itself.
//!
//! Routes: `POST /gate/test/copy` (start; a route of its own, so a serve older than it says "no
//! route" instead of starting a one-shot run), `GET /gate/test/files?id=&nonce=` (the plugin).

use crate::copies::CopyEntry;
use crate::project::Desired;
use crate::server::{same_file, Gate, Target};
use crate::studios::{Hold, Studios};
use crate::testrun::{self, Request, Run, Runs};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// What a plugin that can run tests in an agent's copy says in `begin`'s `features`.
pub const FEATURE: &str = "copyTest";

/// How long after `--timeout` serve still waits for the run-mode side, which ends itself then.
const GRACE: Duration = Duration::from_secs(20);

/// How long serve waits for the copy to be back in edit mode once it has the result.
const BACK_WAIT: Duration = Duration::from_secs(30);

/// What the run-mode DataModel must hold for the tests: every ModuleScript of the prepared test
/// project (`testrun::prepare`), parents first. Scripts are left out: the copy's own run already.
/// And what it must not: under `mounts` (the `$path`s of both projects) the plugin takes out every
/// module gate delivered (stamped) that is neither in `files` nor in `also`, the modules only the
/// copy's project has. So code deleted on disk but not pushed yet fails as in plain `gate test`.
pub fn modules(d: &Desired, copy: Option<&Desired>) -> Value {
    let list: Vec<Value> = d
        .insts
        .iter()
        .filter(|(_, i)| i.class == "ModuleScript")
        .filter_map(|(p, i)| Some(json!({"path": p, "source": i.source.as_ref()?})))
        .collect();
    let also: Vec<&Vec<String>> = copy
        .iter()
        .flat_map(|c| &c.insts)
        .filter(|(p, i)| i.class == "ModuleScript" && !d.insts.contains_key(*p))
        .map(|(p, _)| p)
        .collect();
    let mounts: BTreeSet<&Vec<String>> = d.mounts.iter().chain(copy.iter().flat_map(|c| &c.mounts)).collect();
    json!({"files": list, "also": also, "mounts": mounts})
}

/// What the test project delivers besides ModuleScripts that the copy's project doesn't: those
/// aren't put into the run, so a spec that needs one fails there and passes in plain `gate test`.
fn left_out(test: &Desired, copy: &Desired) -> Option<String> {
    let names: Vec<String> = test
        .insts
        .iter()
        .filter(|(p, i)| i.class != "ModuleScript" && i.class != "Folder" && !copy.insts.contains_key(*p))
        .map(|(p, _)| p.join("/"))
        .collect();
    (!names.is_empty()).then(|| {
        let more = if names.len() > 3 { format!(" and {} more", names.len() - 3) } else { String::new() };
        format!(
            "only ModuleScripts of the test project go into a run in a copy; left out: {}{more}. If a spec needs one, run gate test without --copy",
            names[..names.len().min(3)].join(", ")
        )
    })
}

fn folder(p: &Path) -> &Path {
    p.parent().unwrap_or(p)
}

/// Why copy `c` isn't the one to test `project` in: it must be the copy of the git worktree
/// (`top`) the project is in, made from a project file in the same folder. Pure.
pub fn ownership(c: &CopyEntry, project: &Path, top: Option<&Path>) -> Result<(), String> {
    let id = &c.id;
    let Some(mine) = c.worktree.as_deref() else {
        return Err(format!("copy {id} belongs to no git worktree, so gate runs no tests in it. Make one from this worktree (gate copy new --tests), or run gate test without --copy"));
    };
    if !top.is_some_and(|t| same_file(t, mine)) {
        return Err(format!(
            "copy {id} belongs to the worktree {}, not to the one {} is in. Tests run only in your own copy (gate copy list); without --copy they get their own test place",
            mine.display(),
            project.display()
        ));
    }
    let Some(made) = c.project.as_deref() else {
        return Err(format!("copy {id} was made without a project file, so gate can't tell what it holds. Make it again from the project's folder (gate copy new --tests), or run gate test without --copy"));
    };
    if !same_file(folder(made), folder(project)) {
        return Err(format!(
            "copy {id} was made from {}, but {} is another project (not in the same folder). Give the copy of this project (--copy <id>), or run gate test without --copy",
            made.display(),
            project.display()
        ));
    }
    Ok(())
}

/// Takes the run's mark off its copy, however the run ends (a panic too).
struct Mark {
    gate: Arc<Mutex<Gate>>,
    copy: String,
}

impl Drop for Mark {
    fn drop(&mut self) {
        self.gate.lock().unwrap_or_else(|e| e.into_inner()).end_copy_test(&self.copy);
    }
}

fn no(code: u16, why: impl Into<String>) -> (u16, Value) {
    (code, json!({"error": why.into()}))
}

/// `POST /gate/test/copy`: `POST /gate/test`'s body plus `copy`. Runs git and reads the project,
/// so never call it with the Gate lock held, or on serve's request loop.
pub fn start(gate: &Arc<Mutex<Gate>>, body: &[u8]) -> (u16, Value) {
    let req = match Request::parse(body) {
        Ok(r) => r,
        Err(e) => return no(400, e),
    };
    let copy = serde_json::from_slice::<Value>(body).ok().and_then(|v| v["copy"].as_str().map(String::from)).unwrap_or_default();
    if copy.is_empty() {
        return no(400, "the test request names no copy");
    }
    let (studios, runs, elsewhere) = {
        let g = gate.lock().unwrap();
        (g.studios.clone(), g.tests.clone(), g.copies_elsewhere.clone())
    };
    let Some(st) = studios else {
        let why = elsewhere.unwrap_or_else(|| "this gate serve runs no copies".into());
        return no(409, format!("gate test --copy needs the gate serve that runs copies: {why}"));
    };
    let entry = match st.copies.get(&copy) {
        Ok(Some(e)) if testrun::is_test(&e) => return no(409, format!("{copy} is another run's gate test place; --copy is for your own copy (gate copy new --tests)")),
        Ok(Some(e)) => e,
        Ok(None) => return no(404, format!("no copy {copy} (gate copy list shows them). Spec paths go before --copy")),
        Err(e) => return no(500, e),
    };
    if !req.project.is_file() {
        return no(400, format!("project file {} doesn't exist", req.project.display()));
    }
    if let Err(e) = ownership(&entry, &req.project, worktree(&req.project).as_deref()) {
        return no(409, e);
    }
    if st.hold(&copy) == Hold::NotHeld {
        return no(409, format!("copy {copy} is down: start it with gate studio up {copy} --wait, or run gate test without --copy"));
    }
    let loaded = crate::project::load(&req.project).and_then(|mut d| testrun::prepare(&mut d).map(|()| d));
    let desired = match loaded {
        Ok(d) => d,
        Err(e) => return no(400, e),
    };
    let copys = entry.project.as_deref().and_then(|p| crate::project::load(p).ok());
    let warnings: Vec<String> = copys.as_ref().and_then(|c| left_out(&desired, c)).into_iter().collect();

    let id = runs.next_copy_run();
    let mut run = Run::new(&id, &req.project);
    run.copy = Some(copy.clone());
    run.warnings = warnings;
    run.files = Some(Arc::new(modules(&desired, copys.as_ref()).to_string()));
    run.state = "running";
    let mut op = testrun::op(&req, &run);
    op["copy"] = json!(copy);
    let reply = run.json();
    let mark = {
        let mut g = gate.lock().unwrap();
        if let Err(r) = g.begin_copy_test(&copy, &id) {
            return r;
        }
        // registered before the plugin can ask for its files
        runs.insert(run);
        g.queue_test(&copy, op);
        Mark { gate: gate.clone(), copy: copy.clone() }
    };
    st.events.info(format!("gate test {id} started in copy {copy} ({})", testrun::project_name(&req.project)));
    let gate = gate.clone();
    std::thread::spawn(move || {
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drive(&gate, &st, &runs, &id, &copy, req.timeout)))
            .unwrap_or_else(|_| Err("gate serve hit an internal error during the test run (see serve's output); run gate test again".into()));
        // The copy stays up, whatever happened; only the mark goes, before the run reads `done`,
        // so a push right after the command finds the copy free.
        drop(mark);
        match runs.finish(&id, outcome) {
            Some((true, l)) => st.events.warn(l),
            Some((false, l)) => st.events.info(l),
            None => {}
        }
    });
    (200, reply)
}

/// One run in copy `copy`, from the queued op to the copy back in edit mode.
fn drive(gate: &Arc<Mutex<Gate>>, st: &Studios, runs: &Runs, id: &str, copy: &str, timeout: Duration) -> Result<(), String> {
    let ran = Instant::now();
    runs.update(id, |r| r.run_started = Some(ran));
    let mut touched: Option<Instant> = None;
    // Ok(true): `done` came true; Ok(false): it didn't within `limit`; Err: the Studio is gone
    let mut wait = |limit: Duration, done: &dyn Fn() -> bool| -> Result<bool, String> {
        let t = Instant::now();
        loop {
            if done() {
                return Ok(true);
            }
            if st.hold(copy) == Hold::NotHeld {
                return Err(format!("copy {copy} stopped before the run finished{}", testrun::last_kill(st, copy).map(|k| format!(": {k}")).unwrap_or_default()));
            }
            if t.elapsed() >= limit {
                return Ok(false);
            }
            // in use for the whole run: the low-RAM watchdog stops idle copies first
            if touched.is_none_or(|t| t.elapsed() >= Duration::from_secs(1)) {
                st.touch(copy, "gate test");
                touched = Some(Instant::now());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    let got = wait(timeout + GRACE, &|| runs.result_of(id).is_some());
    runs.update(id, |r| r.run_ms = Some(ran.elapsed().as_millis() as u64));
    if !matches!(got, Ok(true)) {
        // an op the plugin never took must not start a run later
        gate.lock().unwrap_or_else(|e| e.into_inner()).take_test(&Target::Copy(copy.into()));
    }
    let free = format!("If gate copy list still shows it playing or stuck, restart it: gate studio down {copy}, then gate studio up {copy}");
    if !got? {
        return Err(format!("the tests didn't finish within {} s (--timeout), and copy {copy} didn't say that run mode ended. gate left the copy running. {free}", timeout.as_secs()));
    }
    // The result comes from run mode; the copy is free once its edit plugin reports as well.
    match wait(BACK_WAIT, &|| runs.edit_back(id)) {
        Ok(true) => st.play_ended(copy),
        Ok(false) => runs.update(id, |r| r.warnings.push(format!("copy {copy} hasn't said it is back in edit mode. {free}"))),
        Err(_) => {} // it stopped after the result came: the result stands
    }
    let result = runs.result_of(id).unwrap_or_default();
    match result["error"].as_str() {
        Some(_) if result["timedOut"] == true => {
            Err(format!("the tests didn't finish within {} s (--timeout); run mode in copy {copy} was ended and the copy is still up", timeout.as_secs()))
        }
        // notStarted only while run mode never said it began: after that the error is Jest's
        Some(e) if result["notStarted"] == true && !runs.began(id) => {
            runs.update(id, |r| r.not_started = true);
            Err(format!("copy {copy} didn't start the run: {e}"))
        }
        Some(e) => Err(format!("copy {copy} couldn't run Jest: {e}")),
        None => Ok(()),
    }
}

/// The registered copies `gate test --copy` (no id) may mean for `project`: those of its
/// worktree made from a project in the same folder.
pub fn candidates(copies: &[CopyEntry], project: &Path, top: Option<&Path>) -> Vec<String> {
    copies.iter().filter(|c| !testrun::is_test(c) && ownership(c, project, top).is_ok()).map(|c| c.id.clone()).collect()
}

/// `project`'s git worktree, as [`ownership`] wants it.
pub fn worktree(project: &Path) -> Option<PathBuf> {
    crate::copies::worktree_of(folder(project)).0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::DInst;

    fn copy(worktree: Option<&str>, project: Option<&str>) -> CopyEntry {
        serde_json::from_value(json!({
            "id": "a", "file": "C:/h/gate-a.rbxl", "sourcePlace": 1, "version": null, "base": "00", "worktree": worktree,
            "commit": null, "created": "2026-12-11T00:00:00Z", "project": project,
        }))
        .unwrap()
    }

    #[test]
    fn only_the_worktrees_own_copy_of_the_same_folder_runs_its_tests() {
        let c = copy(Some("C:/wt"), Some("C:/wt/places/gym/default.project.json"));
        let t = Path::new("C:/wt/places/gym/test.project.json");
        let top = Some(Path::new("C:/wt"));
        ownership(&c, t, top).unwrap();
        assert_eq!(candidates(std::slice::from_ref(&c), t, top), vec!["a".to_string()]);
        // another place of the same repo, another worktree, no git
        let e = ownership(&c, Path::new("C:/wt/places/lobby/test.project.json"), top).unwrap_err();
        assert!(e.contains("another project"), "{e}");
        for other in [Some(Path::new("C:/wt/places")), None] {
            let e = ownership(&c, t, other).unwrap_err();
            assert!(e.contains("belongs to the worktree"), "{e}");
        }
        assert!(ownership(&copy(None, None), t, top).unwrap_err().contains("no git worktree"));
        assert!(ownership(&copy(Some("C:/wt"), None), t, top).unwrap_err().contains("without a project file"));
    }

    #[test]
    fn the_run_gets_modules_only_and_says_what_it_left_out() {
        let put = |d: &mut Desired, path: &str, class: &str, src: Option<&str>| {
            d.insts.insert(path.split('/').map(String::from).collect(), DInst { class: class.into(), source: src.map(String::from), ..Default::default() });
        };
        let (mut t, mut c) = (Desired::default(), Desired::default());
        for d in [&mut t, &mut c] {
            put(d, "ReplicatedStorage/TS", "Folder", None);
            put(d, "ServerScriptService/main", "Script", Some("run()"));
            put(d, "ReplicatedStorage/TS/a", "ModuleScript", Some("return 1"));
        }
        assert_eq!(left_out(&t, &c), None);
        put(&mut t, "ReplicatedStorage/TS/a.spec", "ModuleScript", Some("spec"));
        put(&mut t, "ReplicatedStorage/TS/sample", "StringValue", None);
        // a module only the copy's project maps stays; one that is something else in the test
        // project now doesn't
        put(&mut c, "ServerStorage/Tools/t", "ModuleScript", Some("t"));
        put(&mut c, "ReplicatedStorage/TS/split", "ModuleScript", Some("old"));
        put(&mut t, "ReplicatedStorage/TS/split", "Folder", None);
        t.mounts = vec![vec!["ReplicatedStorage".into(), "TS".into()]];
        c.mounts = vec![vec!["ReplicatedStorage".into(), "TS".into()], vec!["ServerStorage".into(), "Tools".into()]];
        let files = json!([{"path": ["ReplicatedStorage", "TS", "a"], "source": "return 1"}, {"path": ["ReplicatedStorage", "TS", "a.spec"], "source": "spec"}]);
        assert_eq!(modules(&t, Some(&c)), json!({"files": files, "also": [["ServerStorage", "Tools", "t"]], "mounts": [["ReplicatedStorage", "TS"], ["ServerStorage", "Tools"]]}));
        assert_eq!(modules(&t, None), json!({"files": files, "also": [], "mounts": [["ReplicatedStorage", "TS"]]}));
        assert!(left_out(&t, &c).unwrap().contains("ReplicatedStorage/TS/sample"));
    }
}

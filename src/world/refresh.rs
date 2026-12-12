//! `gate copy refresh <id> --paths a,b`: swap named units or subtrees from the **live** shared
//! place into a running copy (place-copies step 9, roadmap item copy-refresh, decision D18).
//! The rest of the copy is left as it is; its Studio isn't restarted.
//!
//! 1. **The names.** Each item is a unit id declared in the project's `world/units.json`, or a
//!    dot path from the service down (`Workspace.Map.Harbor`). A path that is a declared unit's
//!    path counts as that unit. Refused before anything runs (exit 2): a path inside or above a
//!    declared unit (units swap whole: name the unit), two items that overlap, and a path at,
//!    inside or above code the project delivers (a script or a `$path` mount: code reaches the
//!    copy through `gate push`, never from the shared place).
//! 2. **The copy first.** One copy `read` job carrying `refresh` (serve refuses it when the
//!    copy's plugin lacks [`REFRESH_PATHS_FEATURE`], or while the copy plays, as plain refresh
//!    does) reads the declared units: a unit edited in the copy since its last pull or push
//!    (its fingerprint isn't its stamp) is refused unless `--force`, as `gate world push`
//!    refuses; one with no stamp (never pulled or pushed in this copy) counts as edited when it
//!    isn't the worktree's file. One holding meshes or images made in the copy and never uploaded
//!    counts as edited too, and one whose reference or joint to outside it is neither the shared
//!    place's nor the worktree's (the bytes hold neither). A unit this copy holds unmarked (made before the shared place
//!    adopted it) is read by its path (`byPath`) and counts as edited when it is neither the
//!    worktree's file nor what the shared place holds, gate's marks aside. A subtree that isn't a
//!    unit has no file to compare with: hand edits there are replaced. Serve must echo `refresh`
//!    on this first job (an older serve ignores it): else refused before the shared read.
//! 3. **The source** is the shared place as its Studio holds it now ([`super::live::read_shared`],
//!    one small read per item, every item `byPath`, under [`super::live::BUDGET`]: the person's
//!    Studio serializes it unasked). No shared Studio connected (or one whose plugin lacks
//!    `liveRead`) refuses the whole command with serve's words. There is no fallback to the
//!    cloud base: nothing in gate cuts a subtree out of an `.rbxl`, and plain `gate copy refresh`
//!    already takes the whole newest save. An item the shared place doesn't hold is refused,
//!    never deleted from the copy; one over the budget is refused. Items are read by path, so a
//!    unit the shared place moved or renamed reads as missing there. `Workspace.Terrain` is
//!    refused up front (one instance that would serialize whole). An item holding meshes or
//!    images made in the shared Studio and never uploaded (`unuploaded`: they serialize as None)
//!    is refused before the copy is touched, whatever `--force`.
//! 4. **The swap.** One copy `apply` job: per item `{refresh, byPath?, expectFp?, refs, joints}`
//!    plus the shared bytes. The plugin replaces the marked unit (or, `byPath`, the instance at
//!    the path, marked or not) whole, or inserts it at the path, points its joints and outside
//!    references again by path, and stamps units (not plain subtrees, `noStamp`). The copy's
//!    other declared units whose sidecar references point into a swapped path ride along as
//!    `refsOnly` (pointed again where broken); references from anything else into a swapped
//!    subtree are not. The CLI then compares what the copy serializes with the shared bytes.
//!
//! The worktree's files aren't touched: after a refreshed unit the copy is ahead of its file
//! (`gate world pull <unit>` takes it into the worktree; a `gate world push` puts the file back).

use super::cli::{apply_job, exit_of, fetch_blob, result_for, results, run_job_marked, same_unit, sidecar_changes, texts, units_text, unuploaded_list, unuploaded_of, Out, Work, SCRIPT_CLASSES};
use super::diff::changes;
use super::files::{overlapping, split_path, Joint, OutRef, UnitDecl, World};
use super::live::{read_shared, LiveSpec, LiveUnit, BUDGET};
use super::tree::Tree;
use serde_json::{json, Value};
use std::path::PathBuf;

/// What a plugin that takes `gate copy refresh --paths`'s swap says in `begin`'s features.
pub const REFRESH_PATHS_FEATURE: &str = "refreshPaths";

/// One `gate copy refresh --paths` run.
pub struct Ask<'a> {
    pub port: u16,
    pub copy: &'a str,
    /// The shared place the copy was made from.
    pub place: u64,
    /// The project whose world declares the units (`None`: none found; every item is a path).
    pub project: Option<PathBuf>,
    /// `--paths`, as given (commas split here too).
    pub items: &'a [String],
    pub force: bool,
}

/// One thing to swap.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Item {
    /// The job key: the unit id, or `path~<n>` for a subtree that isn't a unit (never a valid
    /// unit id, so never stamped or confused with one).
    key: String,
    path: String,
    unit: bool,
}

fn under(a: &str, b: &str) -> bool {
    a == b || a.starts_with(&format!("{b}."))
}

/// The items `raw` names, or why the command refuses (exit code, words).
fn items(raw: &[String], decls: &[UnitDecl], code: Option<&crate::project::Desired>, units_file: &str) -> Result<Vec<Item>, (i32, String)> {
    let mut out: Vec<Item> = vec![];
    let names: Vec<&str> = raw.iter().flat_map(|s| s.split(',')).map(str::trim).filter(|s| !s.is_empty()).collect();
    if names.is_empty() {
        return Err((1, "--paths names nothing: give unit ids or instance paths, comma-separated (e.g. --paths shelf,Workspace.Map.Dock)".into()));
    }
    for (n, name) in names.iter().enumerate() {
        let item = if !name.contains('.') {
            let Some(d) = decls.iter().find(|d| d.id == *name) else {
                return Err((1, format!("{name}: no unit {name} is declared in {units_file}, and it isn't an instance path (the service and the names down, dot-separated, e.g. Workspace.Map.Harbor)")));
            };
            Item { key: d.id.clone(), path: d.path.clone(), unit: true }
        } else {
            split_path(name).map_err(|e| (1, e))?;
            if under(name, "Workspace.Terrain") {
                return Err((2, format!("{name}: terrain isn't refreshed by path (serializing it would freeze the shared Studio, and terrain moves in 128-stud boxes): after the next autosave plain gate copy refresh takes it; nothing was changed")));
            }
            if let Some(d) = decls.iter().find(|d| d.path == *name) {
                Item { key: d.id.clone(), path: d.path.clone(), unit: true }
            } else if let Some(d) = overlapping(decls, name, None) {
                let (rel, what) = if under(name, &d.path) { ("inside", "the whole unit") } else { ("above", "each unit by itself") };
                return Err((2, format!("{name} is {rel} unit {} ({}): a refresh swaps units whole, so name {what} instead (--paths {}); nothing was changed", d.id, d.path, d.id)));
            } else {
                Item { key: format!("path~{}", n + 1), path: name.to_string(), unit: false }
            }
        };
        if out.iter().any(|o| o.path == item.path) {
            continue;
        }
        if let Some(o) = out.iter().find(|o| under(&o.path, &item.path) || under(&item.path, &o.path)) {
            return Err((2, format!("{} and {} overlap: name one of them; nothing was changed", o.path, item.path)));
        }
        if let Some(code) = code {
            let delivered = code
                .insts
                .iter()
                .filter(|(_, d)| SCRIPT_CLASSES.contains(&d.class.as_str()))
                .map(|(k, d)| (k.join("."), super::cli::source_name(code, d)))
                .chain(code.mounts.iter().map(|m| (m.join("."), "a $path mount".to_string())))
                .find(|(k, _)| under(k, &item.path) || under(&item.path, k));
            if let Some((k, from)) = delivered {
                return Err((2, format!("{}: the project delivers code at {k} ({from}), so it holds code or sits in code: code reaches your copy through gate push, never from the shared place. Name a path that holds no project code; nothing was changed", item.path)));
            }
        }
        out.push(item);
    }
    Ok(out)
}

/// What the copy holds for a unit, from the refresh's copy read.
struct InCopy {
    found: bool,
    bytes: Option<Vec<u8>>,
    fp: Option<String>,
    stamp: Option<String>,
    why: Option<String>,
    /// At the unit's path, but this copy never marked it.
    unmarked: bool,
    /// Content made in the copy and never uploaded (its fingerprint can't show it).
    unuploaded: Vec<Value>,
    /// Its references and joints to outside it (None: the plugin didn't say).
    side: Option<(Vec<OutRef>, Vec<Joint>)>,
    /// The recorded ones the copy can't hold: their target (outside part) isn't in it.
    kept: (Vec<OutRef>, Vec<Joint>),
}

/// Whether the copy holds a reference or joint of its own: one that is neither the shared place's
/// nor the worktree's (`file`). An empty one isn't: its target may just not be in the copy.
fn own_sidecars(copy: (&[OutRef], &[Joint]), shared: (&[OutRef], &[Joint]), file: (&[OutRef], &[Joint])) -> bool {
    copy.0.iter().any(|r| !shared.0.contains(r) && !file.0.contains(r)) || copy.1.iter().any(|j| !shared.1.contains(j) && !file.1.contains(j))
}

/// The copy read: the declared units (none: only the feature and play checks run), with the
/// sidecars the worktree records for each (`recorded`: the plugin lists what of them this copy
/// can't hold).
fn read_copy(port: u16, copy: &str, units: &[&Item], recorded: &[(Vec<OutRef>, Vec<Joint>)]) -> Result<Vec<InCopy>, String> {
    let spec: Vec<Value> = units.iter().zip(recorded).map(|(u, (refs, joints))| json!({"id": u.key, "path": u.path, "byPath": true, "oldRefs": refs, "oldJoints": joints})).collect();
    let older = format!("the gate serve on 127.0.0.1:{port} is older than this gate and can't refresh copies by path: stop it and start gate serve again with this gate (then gate plugin install, and restart the copy's Studio); nothing was changed");
    let report = run_job_marked(port, &json!({"copy": copy, "refresh": true, "kind": "read", "units": spec}), "refresh", &older)?;
    let job = report["job"].as_u64().unwrap_or(0);
    let rs = results(&report);
    let mut out = vec![];
    for u in units {
        let r = result_for(&rs, &u.key).cloned().unwrap_or(Value::Null);
        if let Some(e) = r["error"].as_str() {
            return Err(format!("reading unit {} in copy {copy}: {e}", u.key));
        }
        let found = r["found"] == true;
        let bytes = if found { Some(fetch_blob(port, job, &u.key)?) } else { None };
        let list = |k: &str| r.get(k).cloned();
        let side = match (list("refs").map(serde_json::from_value), list("joints").map(serde_json::from_value)) {
            (Some(Ok(refs)), Some(Ok(joints))) => Some((refs, joints)),
            _ => None,
        };
        let kept = (
            list("keptRefs").and_then(|l| serde_json::from_value(l).ok()).unwrap_or_default(),
            list("keptJoints").and_then(|l| serde_json::from_value(l).ok()).unwrap_or_default(),
        );
        out.push(InCopy { side, kept, found, bytes, fp: r["fp"].as_str().map(String::from), stamp: r["stamp"].as_str().map(String::from), why: r["why"].as_str().map(String::from), unmarked: r["unmarked"] == true, unuploaded: unuploaded_of(&r) });
    }
    Ok(out)
}

/// `gate copy refresh <copy> --paths ...`. The JSON: `{id, paths: true, placeId, from:
/// "shared", units: [{id, path, unit, state, error?, changes?}], warnings, exitCode}`; states
/// `refreshed`, `unchanged` (the copy already holds what the shared place has, references and
/// joints to outside the unit too), `refused`,
/// `missing` (not in the shared place), `drift` (swapped, but the copy serializes otherwise),
/// `failed`.
pub fn refresh_paths(a: &Ask) -> Out {
    let run = || -> Result<Out, (i32, String)> {
        let mut warnings: Vec<String> = vec![];
        let world = a.project.as_deref().map(World::find);
        let decls = match &world {
            Some(Ok(w)) => w.load_units().map_err(|e| (1, e))?,
            _ => vec![],
        };
        let code = match a.project.as_deref().map(crate::project::load) {
            Some(Ok(d)) => Some(d),
            Some(Err(e)) => return Err((1, format!("the project didn't read ({e}), so the paths can't be checked against the code it delivers; fix it and run again"))),
            None => {
                warnings.push(format!("no project file was found for copy {} (its registry entry names none and its worktree has no default.project.json), so no item counts as a unit and none was checked against project code", a.copy));
                None
            }
        };
        let units_file = match &world {
            Some(Ok(w)) => w.units_file().display().to_string(),
            _ => "the project's world (world/units.json)".to_string(),
        };
        let items = items(a.items, &decls, code.as_ref(), &units_file)?;

        // the copy first: the plugin can take it, nobody plays in it, its units' own edits
        let declared: Vec<&Item> = items.iter().filter(|i| i.unit).collect();
        let mut recorded = vec![];
        for i in &declared {
            recorded.push(match &world {
                Some(Ok(w)) => (w.load_refs(&i.key).map_err(|e| (1, e))?, w.load_joints(&i.key).map_err(|e| (1, e))?),
                _ => (vec![], vec![]),
            });
        }
        let in_copy = read_copy(a.port, a.copy, &declared, &recorded).map_err(|e| (1, e))?;

        // the shared place as its Studio holds it now
        let specs: Vec<LiveSpec> = items.iter().map(|i| LiveSpec { id: i.key.clone(), path: i.path.clone(), by_path: true }).collect();
        let live = read_shared(a.port, a.place, &specs, Some(BUDGET)).map_err(|e| {
            (
                1,
                format!(
                    "can't read place {} live, which gate copy refresh --paths takes the units from ({e}). Its source is the shared place as a connected Studio holds it (no cloud fallback); nothing in copy {} was changed. Open the place in Studio with Gate on (on a PC whose gate serve this is), or after the next autosave run plain gate copy refresh {}",
                    a.place, a.copy, a.copy
                ),
            )
        })?;

        let mut units: Vec<Value> = vec![];
        let mut work: Vec<Work> = vec![];
        for (item, got) in items.iter().zip(live) {
            let label = if item.unit { item.key.clone() } else { item.path.clone() };
            let mut u = json!({"id": label, "path": item.path, "unit": item.unit});
            let found = match got {
                LiveUnit::Found(f) => f,
                LiveUnit::Missing { why, .. } => {
                    u["state"] = json!("missing");
                    u["error"] = json!(format!(
                        "nothing at {} in the shared place{}: a refresh never deletes from the copy, so it was left as it is",
                        item.path,
                        why.map(|w| format!(" ({w})")).unwrap_or_default()
                    ));
                    units.push(u);
                    continue;
                }
                LiveUnit::OverBudget { what, count, limit, .. } => {
                    u["state"] = json!("refused");
                    u["error"] = json!(format!(
                        "{} is too big to read from the shared Studio unasked ({count} {what}, the freeze budget is {limit}): serializing it would freeze the person's Studio. After the next autosave, plain gate copy refresh {} takes the whole newest save",
                        item.path, a.copy
                    ));
                    units.push(u);
                    continue;
                }
                LiveUnit::Failed { error, .. } => {
                    u["state"] = json!("failed");
                    u["error"] = json!(format!("reading {} in the shared place: {error}", item.path));
                    units.push(u);
                    continue;
                }
            };
            for w in found.raw["warnings"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                warnings.push(format!("{label}: {w}"));
            }
            if !found.unuploaded.is_empty() {
                u["state"] = json!("refused");
                u["error"] = json!(format!(
                    "{label} holds meshes or images made in the shared place's Studio that aren't uploaded ({}): they would reach the copy empty. Ask who made them to upload them as assets there, then refresh again; the copy was left as it is",
                    unuploaded_list(&found.unuploaded)
                ));
                u["unuploaded"] = json!(found.unuploaded);
                units.push(u);
                continue;
            }
            let mut spec = json!({"id": item.key, "path": item.path, "refresh": true, "refs": found.refs, "joints": found.joints});
            if item.unit {
                let k = declared.iter().position(|d| d.key == item.key).unwrap_or(0);
                let c = &in_copy[k];
                if c.found {
                    let now = c.bytes.clone().unwrap_or_default();
                    let theirs = (&found.refs[..], &found.joints[..]);
                    // (one the copy never marked has no ids to compare them by; the bytes differ)
                    // and what this copy can't hold of the shared place's is no difference
                    let mine = c.side.clone().filter(|_| !c.unmarked).map(|(mut refs, mut joints)| {
                        refs.extend(c.kept.0.iter().filter(|r| found.refs.contains(r)).cloned());
                        joints.extend(c.kept.1.iter().filter(|j| found.joints.contains(j)).cloned());
                        (refs, joints)
                    });
                    let side = mine.as_ref().map(|(r, j)| (&r[..], &j[..]));
                    let same_bytes = same_unit(&now, &found.bytes);
                    if same_bytes && side.is_none_or(|mine| sidecar_changes(theirs, mine).is_empty()) {
                        u["state"] = json!("unchanged");
                        units.push(u);
                        continue;
                    }
                    if !c.unuploaded.is_empty() && !a.force {
                        u["state"] = json!("refused");
                        u["error"] = json!(format!(
                            "{label} in copy {} holds meshes or images made there that aren't uploaded ({}); the refresh would replace them. Keep them first (gate world assets {label} uploads them and pulls the unit), or --force to replace them",
                            a.copy,
                            unuploaded_list(&c.unuploaded)
                        ));
                        u["unuploaded"] = json!(c.unuploaded);
                        units.push(u);
                        continue;
                    }
                    // edited in the copy: its fingerprint isn't its stamp, or (never pulled or pushed
                    // in this copy, so no stamp) it isn't the worktree's file
                    let edited = match (&c.fp, &c.stamp) {
                        _ if same_bytes => false,
                        _ if c.unmarked => {
                            let file = match &world {
                                Some(Ok(w)) => std::fs::read(w.unit_file(&item.key)).ok(),
                                _ => None,
                            };
                            let bare = |b: &[u8]| Tree::read(b).ok().map(|t| t.unmarked());
                            let same = |b: &[u8]| matches!((bare(&now), bare(b)), (Some(x), Some(y)) if x.same_content(&y));
                            !same(&found.bytes) && !file.is_some_and(|f| same(&f))
                        }
                        (Some(fp), Some(stamp)) => fp != stamp,
                        _ => match &world {
                            Some(Ok(w)) => std::fs::read(w.unit_file(&item.key)).is_ok_and(|file| !same_unit(&now, &file)),
                            _ => false,
                        },
                    };
                    if edited && !a.force {
                        if let (Ok(lt), Ok(st)) = (Tree::read(&now), Tree::read(&found.bytes)) {
                            u["changes"] = json!(texts(&changes(&st.pruned(), &lt.pruned())));
                        }
                        u["state"] = json!("refused");
                        u["error"] = json!(format!(
                            "{label} was edited in copy {} since its last pull or push (or, never pulled there, isn't your worktree's file); the refresh would replace those edits. Pull them first (gate world pull {label}), or --force to replace them",
                            a.copy
                        ));
                        units.push(u);
                        continue;
                    }
                    let file = (&recorded[k].0[..], &recorded[k].1[..]);
                    let has_file = matches!(&world, Some(Ok(w)) if w.unit_file(&item.key).exists());
                    if let Some(mine) = side.filter(|mine| has_file && !a.force && own_sidecars(*mine, theirs, file)) {
                        u["changes"] = json!(sidecar_changes(theirs, mine));
                        u["state"] = json!("refused");
                        u["error"] = json!(format!(
                            "{label} in copy {} has a reference or joint to outside it that is neither the shared place's nor your worktree's (under changes: one changed in the copy, or by an earlier refresh and not pulled yet); the refresh would replace it. Pull it first (gate world pull {label}), or --force to replace it",
                            a.copy
                        ));
                        units.push(u);
                        continue;
                    }
                    spec["expectFp"] = json!(c.fp);
                    if c.unmarked {
                        // the instance at its path takes the shared one's marks and ids
                        spec["byPath"] = json!(true);
                    }
                } else {
                    match c.why.as_deref() {
                        Some(w) => {
                            u["state"] = json!("refused");
                            u["error"] = json!(format!("{label} in copy {}: {w}", a.copy));
                            units.push(u);
                            continue;
                        }
                        // not in the copy: inserted at its path
                        None => spec["byPath"] = json!(true),
                    }
                }
            } else {
                spec["byPath"] = json!(true);
                spec["noStamp"] = json!(true);
            }
            u["state"] = json!("planned");
            units.push(u);
            work.push(Work { spec, blob: true, ours: found.bytes.clone() });
        }

        if !work.is_empty() {
            // the copy's other units whose references point into what is swapped: pointed again
            // by path afterwards (their worktree sidecars say where), as a land's refsOnly units
            let swapped: Vec<String> = work.iter().filter_map(|w| w.spec["path"].as_str().map(String::from)).collect();
            let mut others: Vec<Work> = vec![];
            if let Some(Ok(w)) = &world {
                // (a named unit that isn't swapped, unchanged or refused, is one of them)
                for d in decls.iter().filter(|d| !work.iter().any(|w| w.spec["id"] == d.id.as_str())) {
                    let held = declared.iter().position(|i| i.key == d.id).and_then(|k| in_copy[k].side.as_ref()).map(|(refs, _)| refs.clone());
                    // where the copy points them now, else (empty, or not read) where the file says
                    let mut refs: Vec<OutRef> = held.unwrap_or_default();
                    for r in w.load_refs(&d.id).map_err(|e| (1, e))? {
                        if !refs.iter().any(|h| h.instance == r.instance && h.property == r.property) {
                            refs.push(r);
                        }
                    }
                    let refs: Vec<_> = refs.into_iter().filter(|r| swapped.iter().any(|p| under(&r.target, p))).collect();
                    if !refs.is_empty() {
                        others.push(Work { spec: json!({"id": d.id, "path": d.path, "refsOnly": true, "refs": refs}), blob: false, ours: vec![] });
                    }
                }
            }
            let planned = work.len();
            work.extend(others);
            let done = apply_job(a.port, &json!({"copy": a.copy, "refresh": true}), "apply", &work).map_err(|e| (1, e.error))?;
            for w in &work[planned..] {
                let key = w.spec["id"].as_str().unwrap_or("");
                for x in done.get(key).map(|r| r.ref_warnings.clone()).unwrap_or_default() {
                    warnings.push(format!("{key}: {x}"));
                }
            }
            for (u, w) in units.iter_mut().filter(|u| u["state"] == "planned").zip(&work[..planned]) {
                let key = w.spec["id"].as_str().unwrap_or("");
                let Some(r) = done.get(key) else {
                    u["state"] = json!("failed");
                    u["error"] = json!("the plugin didn't report it");
                    continue;
                };
                for x in &r.ref_warnings {
                    warnings.push(format!("{}: {x}", u["id"].as_str().unwrap_or(key)));
                }
                if let Some(e) = &r.error {
                    u["state"] = json!("failed");
                    u["error"] = json!(e);
                    continue;
                }
                let exact = r.after.as_deref().is_some_and(|b| same_unit(b, &w.ours));
                u["state"] = json!(if exact { "refreshed" } else { "drift" });
                if !exact {
                    if let (Some(b), Ok(st)) = (r.after.as_deref(), Tree::read(&w.ours)) {
                        if let Ok(at) = Tree::read(b) {
                            u["changes"] = json!(texts(&changes(&st.pruned(), &at.pruned())));
                        }
                    }
                    u["error"] = json!("after the swap the copy serializes it differently from the shared place (shown under changes)");
                }
            }
        }
        let refreshed: Vec<String> = units.iter().filter(|u| u["state"] == "refreshed" && u["unit"] == true).filter_map(|u| u["id"].as_str().map(String::from)).collect();
        if !refreshed.is_empty() {
            warnings.push(format!(
                "the copy now holds the shared place's {} and your worktree's file(s) don't: gate world pull {} takes them into the worktree; a gate world push would put your files back over them",
                refreshed.join(", "),
                refreshed.join(" ")
            ));
        }
        let code = exit_of(&units);
        let mut text = format!("copy {} from the live shared place {}:\n", a.copy, a.place);
        text.push_str(&units_text("refresh", &units, &warnings));
        Ok(Out { code, v: json!({"id": a.copy, "paths": true, "placeId": a.place, "from": "shared", "units": units, "warnings": warnings, "exitCode": code}), text })
    };
    run().unwrap_or_else(|(code, e)| Out::err(code, e))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decl(id: &str, path: &str) -> UnitDecl {
        UnitDecl { id: id.into(), path: path.into(), class: "Model".into(), owned: false, note: None }
    }

    #[test]
    fn items_take_units_and_paths_and_refuse_overlaps() {
        let decls = [decl("shelf", "Workspace.Shelf")];
        let got = items(&["shelf, Workspace.Dock".into(), "Workspace.Shelf".into()], &decls, None, "units.json").unwrap();
        assert_eq!(
            got,
            vec![Item { key: "shelf".into(), path: "Workspace.Shelf".into(), unit: true }, Item { key: "path~2".into(), path: "Workspace.Dock".into(), unit: false }]
        );
        let e = items(&["Workspace.Shelf.Sign".into()], &decls, None, "units.json").unwrap_err();
        assert!(e.0 == 2 && e.1.contains("inside unit shelf"), "{e:?}");
        let e = items(&["Workspace".into()], &decls, None, "units.json").unwrap_err();
        assert_eq!(e.0, 1, "{e:?}");
        let e = items(&["nope".into()], &decls, None, "units.json").unwrap_err();
        assert!(e.0 == 1 && e.1.contains("no unit nope"), "{e:?}");
        let e = items(&["Workspace.Dock,Workspace.Dock.Crate".into()], &decls, None, "units.json").unwrap_err();
        assert!(e.0 == 2 && e.1.contains("overlap"), "{e:?}");
        assert_eq!(items(&[",".into()], &decls, None, "units.json").unwrap_err().0, 1);
        let e = items(&["Workspace.Terrain".into()], &decls, None, "units.json").unwrap_err();
        assert!(e.0 == 2 && e.1.contains("terrain"), "{e:?}");
    }
}

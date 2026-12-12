//! `gate world merge <unit>`: resolves a git conflict on a unit file (design `world.md` 4.4).
//!
//! git can't merge a unit's bytes (`.gitattributes` says `-merge`) and gate never writes an rbxm
//! from Rust, so the merge runs in the worktree's own copy (decision D1 (a)):
//!
//! 1. The three sides come from git, never from the worktree's file: the rbxm from the index's
//!    stages (`:1:` base, `:2:` ours = the branch being merged into, `:3:` theirs), the
//!    `refs.json`/`joints.json` sidecars from the merge base, `HEAD` and `MERGE_HEAD` (git may
//!    have merged them as text, or left markers in them).
//! 2. The plan is [`merge_exact`] with theirs in the writer's role and ours in the held role
//!    (the copy holds ours; the ops write what theirs changed since base, each a compare-and-swap
//!    expecting ours' value). All three are git files, so every compare is exact: a deliberate
//!    move under Studio's settle tolerance on either branch counts.
//! 3. A property both branches changed differently is a clash (decision D2 (a)): the command
//!    refuses, writing nothing, until each is named: `--take <GateId>.<prop>=ours|theirs`
//!    (`<GateId>=side` for every clash of that instance), or `--ours`/`--theirs` for all.
//! 4. The copy must not hold unpulled edits of the unit (`editedInCopy`): it gets ours whole
//!    first (one apply job, skipped when it already holds ours), then the ops (a second job).
//! 5. Then the unit is pulled (Studio's bytes into `units/<id>.rbxm`, the sidecars from what the
//!    copy reports) and the three files are `git add`ed. Committing is the agent's.
//!
//! `--dry-run` plans from git alone and touches neither the copy nor the worktree.

use super::cli::{apply_job, copy_for, op_words, pick, pull_units_with_order, read_live, same_unit, texts, Ctx, Live, Out, Work};
use super::files::{parse_joints, parse_refs, Joint, OutRef, UnitDecl, World};
use super::land::{hold_removals, merge_refs};
use super::merge::{merge_exact, Conflict};
use super::tree::Tree;
use serde_json::{json, Value};
use std::collections::HashSet;

/// Which branch a clash takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Ours,
    Theirs,
}

impl Side {
    fn word(self) -> &'static str {
        match self {
            Side::Ours => "ours",
            Side::Theirs => "theirs",
        }
    }
}

/// One `--take`: `(GateId, key, side)`, key `*` for every clash of the instance.
pub type TakeEntry = (String, String, Side);

/// Parses `--take` entries: `<GateId>.<prop>=ours|theirs` (`.@<attr>` for an attribute, `.Tags`,
/// `.Name`, `.Parent`, or a reference out of the unit by its property) or `<GateId>=side`.
pub fn parse_takes(list: &[String]) -> Result<Vec<TakeEntry>, String> {
    let mut out = vec![];
    for t in list {
        let bad = || format!("--take {t:?}: give <GateId>.<property>=ours or =theirs (or <GateId>=ours|theirs for every clash of that instance), as the refusal's conflicts name them under `take`");
        let (what, side) = t.rsplit_once('=').ok_or_else(bad)?;
        let side = match side {
            "ours" => Side::Ours,
            "theirs" => Side::Theirs,
            _ => return Err(bad()),
        };
        let (g, key) = match what.split_once('.') {
            Some((g, k)) if !k.is_empty() => (g, k),
            Some(_) => return Err(bad()),
            None => (what, "*"),
        };
        if g.is_empty() {
            return Err(bad());
        }
        out.push((g.to_string(), key.to_string(), side));
    }
    Ok(out)
}

/// The side a clash on `(gid, key)` takes: the most specific `--take` first (the property, then
/// the whole instance), then `--ours`/`--theirs`. `key` None: a clash over the instance as a
/// whole, which only `<GateId>=side` or the blanket flag names.
fn side_for(takes: &[TakeEntry], all: Option<Side>, gid: &str, key: Option<&str>) -> Option<Side> {
    let exact = key.and_then(|k| takes.iter().find(|(g, tk, _)| g == gid && tk == k));
    let whole = takes.iter().find(|(g, tk, _)| g == gid && tk == "*");
    exact.or(whole).map(|t| t.2).or(all)
}

/// Whether a clash is about the unit as a whole (another root, ids duplicated): no side settles it.
fn whole_unit(c: &Conflict) -> bool {
    c.gid.is_empty() || (c.base.is_empty() && c.ours.is_empty() && c.live.is_empty())
}

/// Land's words, said for a merge of two branches.
fn git_words(s: &str) -> String {
    s.replace("(as the last land left it)", "(as the merge base has it)")
        .replace("deleted in the shared place since the last land; gate never brings it back (put it back in Studio with the person's yes, or drop the change)", "deleted on ours")
        .replace("that parent was deleted in the shared place since the last land", "that parent was deleted on ours")
        .replace("added in the shared place", "added on ours")
        .replace("in the shared place", "on ours")
        .replace("since the last land", "since the merge base")
        .replace("(new in main: ", "(new on theirs: ")
}

/// A clash as JSON, in git's terms. [`merge_exact`] ran with theirs as its `ours` and ours as
/// its `live`, so those two swap here.
fn conflict_json(c: &Conflict) -> Value {
    if whole_unit(c) {
        return json!({"gid": c.gid, "path": c.path, "text": git_words(&c.text), "needsReplace": c.needs_replace});
    }
    let (base, ours, theirs) = (git_words(&c.base), git_words(&c.live), git_words(&c.ours));
    let prop = c.prop.as_deref().map(|p| format!(" {p}")).unwrap_or_default();
    let take = match &c.prop {
        Some(p) => format!("{}.{p}", c.gid),
        None => c.gid.clone(),
    };
    let mut v = json!({
        "gid": c.gid, "path": c.path, "prop": c.prop, "base": base, "ours": ours, "theirs": theirs,
        "text": format!("{} ({}){prop}: base {base} / ours {ours} / theirs {theirs}", c.path, c.gid),
        "take": take,
    });
    if c.needs_replace {
        v["needsReplace"] = json!(true);
    }
    v
}

/// The index's stages of `rel` (relative to `dir`): `[_, base, ours, theirs]` blob ids.
fn stages(dir: &std::path::Path, rel: &str) -> Result<[Option<String>; 4], String> {
    let ls = crate::land::git(dir, &["ls-files", "-u", "--", rel])?;
    let mut out: [Option<String>; 4] = Default::default();
    for line in ls.lines() {
        let Some((meta, _)) = line.split_once('\t') else { continue };
        let parts: Vec<&str> = meta.split_whitespace().collect();
        if let (Some(sha), Some(Ok(n))) = (parts.get(1), parts.get(2).map(|n| n.parse::<usize>())) {
            if n < 4 {
                out[n] = Some(sha.to_string());
            }
        }
    }
    Ok(out)
}

/// `rel` (relative to `dir`) at commit `sha`, as text; None where the commit lacks it.
fn text_at(dir: &std::path::Path, sha: &str, rel: &str) -> Option<String> {
    crate::land::git_bytes(dir, &["cat-file", "blob", &format!("{sha}:./{rel}")]).ok().map(|b| String::from_utf8_lossy(&b).to_string())
}

fn refs_at(dir: &std::path::Path, sha: &str, rel: &str) -> Result<Vec<OutRef>, String> {
    match text_at(dir, sha, rel) {
        Some(t) => parse_refs(&t, &format!("{rel} at {}", &sha[..sha.len().min(7)])),
        None => Ok(vec![]),
    }
}

fn joints_at(dir: &std::path::Path, sha: &str, rel: &str) -> Result<Vec<Joint>, String> {
    match text_at(dir, sha, rel) {
        Some(t) => parse_joints(&t, &format!("{rel} at {}", &sha[..sha.len().min(7)])),
        None => Ok(vec![]),
    }
}

/// `ours` with what the `point` list of [`merge_refs`] sets or clears.
fn refs_after(ours: &[OutRef], point: &[Value]) -> Vec<OutRef> {
    let mut out: Vec<OutRef> = ours.to_vec();
    for p in point {
        let (Some(inst), Some(prop)) = (p["instance"].as_str(), p["property"].as_str()) else { continue };
        out.retain(|r| !(r.instance == inst && r.property == prop));
        if let Some(t) = p["target"].as_str() {
            out.push(OutRef { instance: inst.into(), property: prop.into(), target: t.into() });
        }
    }
    out.sort();
    out.dedup();
    out
}

/// What the plan of one merge holds.
struct Planned {
    ops: Vec<Value>,
    needs_blob: bool,
    point: Vec<Value>,
    joints: Vec<Joint>,
    refs: Vec<OutRef>,
    conflicts: Vec<Value>,
    resolved: Vec<Value>,
    warnings: Vec<String>,
}

/// One pass of the merge with `take` (true: theirs' value): theirs' ops over ours, the clashes
/// (references' too), the references to point, and the instances the ops make fresh.
struct Pass {
    m: super::merge::Merge,
    point: Vec<Value>,
    inserted: HashSet<String>,
    replaced: HashSet<String>,
}

fn pass(bp: &Tree, op: &Tree, tp: &Tree, refs: [&[OutRef]; 3], take: &dyn Fn(&str, &str) -> bool) -> Pass {
    let [base_refs, ours_refs, theirs_refs] = refs;
    // theirs writes over ours (the copy holds ours)
    let mut m = merge_exact(bp, tp, op, take);
    let tg = tp.by_gid();
    let mut inserted: HashSet<String> = HashSet::new();
    let mut replaced: HashSet<String> = HashSet::new();
    for o in &m.ops {
        if o["op"] == "insert" {
            if let Some(&i) = o["gid"].as_str().and_then(|g| tg.get(g)) {
                let mut stack = vec![i];
                while let Some(x) = stack.pop() {
                    if let Some(g) = &tp.nodes[x].gid {
                        inserted.insert(g.clone());
                    }
                    stack.extend(tp.nodes[x].children.iter().copied());
                }
            }
        } else if o["op"] == "replace" {
            replaced.insert(o["gid"].as_str().unwrap_or("").to_string());
        }
    }
    let (point, clashes) = merge_refs(base_refs, theirs_refs, ours_refs, &inserted, &replaced, take);
    for (inst, prop, b, t, o) in clashes {
        let w = |x: &Option<String>| x.clone().unwrap_or_else(|| "(empty)".into());
        let path = tg.get(inst.as_str()).map(|i| tp.path(*i)).unwrap_or_else(|| inst.clone());
        let text = format!("{path} ({inst}) {prop}: a reference out of the unit");
        m.conflicts.push(Conflict { gid: inst, path, prop: Some(prop), base: w(&b), ours: w(&t), live: w(&o), text, needs_replace: false });
    }
    Pass { m, point, inserted, replaced }
}

/// A clash about structure no side settles per property: theirs moved an instance into one new
/// on theirs (the insert of the new one brings it along, so keeping ours' would put it in the
/// copy twice). Take one side's files instead.
fn structural(c: &Conflict) -> bool {
    c.prop.as_deref() == Some("Parent") && c.ours.contains("(new in main: ")
}

const TAKE_FILES: &str = "take one side's files with git (git checkout --ours or --theirs on world/units/<unit>.rbxm and its sidecars, git add them, gate world push <unit>), then redo the other side's change";

/// The merge of one unit's three sides (`take`s and `all` applied).
fn plan(base: &Tree, ours: &Tree, theirs: &Tree, refs: [&[OutRef]; 3], joints: [&[Joint]; 3], takes: &[TakeEntry], all: Option<Side>) -> Planned {
    let [_, ours_refs, _] = refs;
    let [base_joints, _, theirs_joints] = joints;
    let (bp, op, tp) = (base.pruned(), ours.pruned(), theirs.pruned());
    let same = |a: &Conflict, b: &Conflict| a.gid == b.gid && a.prop == b.prop;
    // every clash, with no side taken: what the takes are checked against
    let raw = pass(&bp, &op, &tp, refs, &|_, _| false);
    let take_theirs = |g: &str, k: &str| side_for(takes, all, g, (k != "*").then_some(k)) == Some(Side::Theirs);
    let Pass { mut m, point, inserted, replaced } = pass(&bp, &op, &tp, refs, &take_theirs);
    // what a side settles: ours = leave what the copy holds (no op was planned for it); theirs
    // was taken in the plan, so one still here is one theirs can't settle
    let mut conflicts = vec![];
    let mut resolved = vec![];
    for c in &m.conflicts {
        let side = if whole_unit(c) { None } else { side_for(takes, all, &c.gid, c.prop.as_deref()) };
        let mut v = conflict_json(c);
        if structural(c) {
            v["error"] = json!(format!("theirs moved this into an instance new on theirs, which a merge can't settle per property: {TAKE_FILES}"));
            conflicts.push(v);
            continue;
        }
        match side {
            Some(Side::Ours) => {
                v["took"] = json!("ours");
                resolved.push(v);
            }
            Some(Side::Theirs) => {
                v["error"] = json!(if c.needs_replace {
                    "theirs changed what gate can't write into the unit in place (its root): take ours here, or take theirs' whole file (git checkout --theirs on the unit's files, git add, gate world push --force) and redo ours' edits"
                } else {
                    "theirs can't be taken here (it would bring back what ours deleted, or delete what ours changed): take ours, or rebuild it on your branch"
                });
                conflicts.push(v);
            }
            None => conflicts.push(v),
        }
    }
    for c in raw.m.conflicts.iter().filter(|c| !whole_unit(c) && !m.conflicts.iter().any(|f| same(c, f))) {
        let mut v = conflict_json(c);
        v["took"] = json!("theirs");
        resolved.push(v);
    }
    let mut warnings = vec![];
    for (g, k, s) in takes {
        let used = raw.m.conflicts.iter().any(|c| c.gid == *g && (k == "*" || c.prop.as_deref() == Some(k.as_str())));
        if !used {
            warnings.push(format!("--take {g}{}={}: no clash there (the merge didn't need it)", if k == "*" { String::new() } else { format!(".{k}") }, s.word()));
        }
    }
    // never an insert that brings along an instance ours already has (it would be there twice)
    let og = op.by_gid();
    let twice: Vec<&String> = inserted.iter().filter(|g| og.contains_key(g.as_str())).collect();
    if !twice.is_empty() && conflicts.is_empty() {
        let mut list: Vec<String> = twice.iter().map(|g| format!("{} ({g})", op.path(og[g.as_str()]))).collect();
        list.sort();
        conflicts.push(json!({"gid": "", "path": op.path(0), "text": format!("theirs inserts instances that hold {}, which ours has elsewhere: {TAKE_FILES}", list.join(", "))}));
    }
    // joints: a fresh instance's, and the ones theirs added since base (made only where missing)
    let fresh = |g: &str| inserted.contains(g) || replaced.contains(g);
    let joints: Vec<Joint> = theirs_joints.iter().filter(|j| fresh(&j.parent) || !base_joints.contains(j)).cloned().collect();
    hold_removals(&mut m.ops, &point, ours_refs);
    let refs = refs_after(ours_refs, &point);
    let needs_blob = m.needs_blob();
    Planned { ops: m.ops, needs_blob, point, joints, refs, conflicts, resolved, warnings }
}

/// Puts ours whole into the copy over what `live` read there (a missing unit is inserted). The
/// apply stamps the copy's unit, so the next merge finds it holding ours. Returns its fingerprint.
fn put_ours(port: u16, copy: &str, decl: &UnitDecl, live: &Live, ours: &[u8], refs: &[OutRef], joints: &[Joint]) -> Result<Option<String>, String> {
    let id = &decl.id;
    let spec = if live.found {
        json!({"id": id, "path": decl.path, "whole": true, "ops": [], "expectFp": live.fp, "refs": refs, "joints": joints})
    } else {
        json!({"id": id, "path": decl.path, "insertUnit": true, "ops": [], "refs": refs, "joints": joints})
    };
    let done = apply_job(port, &json!({"copy": copy}), "apply", &[Work { spec, blob: true, ours: ours.to_vec() }])?;
    let a = done.get(id.as_str()).ok_or("the copy didn't report the unit")?;
    match &a.error {
        Some(e) => Err(e.clone()),
        None => Ok(a.fp.clone()),
    }
}

/// After an apply job failed with something of the unit written: the plugin skipped the stamp,
/// so the copy's unit reads as edited in the copy and a plain rerun would refuse it. Puts ours
/// back (read again, then whole) and says what to run next.
fn after_partial_write(port: u16, copy: &str, decl: &UnitDecl, ours: &[u8], refs: &[OutRef], joints: &[Joint], sidecars: &str) -> String {
    let id = &decl.id;
    let back = read_live(port, copy, std::slice::from_ref(decl)).and_then(|l| match &l[0].1.why {
        Some(why) => Err(why.clone()),
        None => put_ours(port, copy, decl, &l[0].1, ours, refs, joints),
    });
    match back {
        Ok(_) => format!("gate put ours back in copy {copy}: run gate world merge {id} again"),
        Err(e) => format!(
            "putting ours back in copy {copy} failed too ({e}), so the copy's unit is half written and a rerun refuses it as editedInCopy. Put ours there: `git checkout HEAD -- {sidecars}` if git left markers in them, then `gate world push --force {id}` (the worktree holds ours during the merge), then gate world merge {id}"
        ),
    }
}

/// The JSON and text a merge ends with.
fn finish(code: i32, mut v: Value, warnings: Vec<String>) -> Out {
    v["warnings"] = json!(warnings);
    v["exitCode"] = json!(code);
    let mut t = format!("{}: {}\n", v["unit"].as_str().unwrap_or("?"), v["state"].as_str().unwrap_or("?"));
    if let Some(e) = v["error"].as_str() {
        t.push_str(&format!("  {e}\n"));
    }
    for c in v["conflicts"].as_array().into_iter().flatten() {
        t.push_str(&format!("  clash: {}", c["text"].as_str().unwrap_or("")));
        if let Some(k) = c["take"].as_str() {
            t.push_str(&format!("  (--take {k}=ours|theirs)"));
        }
        if let Some(e) = c["error"].as_str() {
            t.push_str(&format!(": {e}"));
        }
        t.push('\n');
    }
    for c in v["resolved"].as_array().into_iter().flatten() {
        t.push_str(&format!("  took {}: {}\n", c["took"].as_str().unwrap_or("?"), c["text"].as_str().unwrap_or("")));
    }
    for o in v["ops"].as_array().into_iter().flatten().take(40) {
        t.push_str(&format!("  {}\n", o.as_str().unwrap_or("")));
    }
    for c in v["changes"].as_array().into_iter().flatten().take(40) {
        t.push_str(&format!("  {}\n", c.as_str().unwrap_or("")));
    }
    for f in v["failed"].as_array().into_iter().flatten() {
        t.push_str(&format!("  not applied: {} {}: {}\n", f["op"].as_str().unwrap_or(""), f["path"].as_str().unwrap_or(""), f["reason"].as_str().unwrap_or("")));
    }
    if let Some(s) = v["staged"].as_array().filter(|s| !s.is_empty()) {
        t.push_str(&format!("  staged: {}\n", s.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")));
    }
    let warnings: Vec<String> = v["warnings"].as_array().into_iter().flatten().filter_map(Value::as_str).map(String::from).collect();
    for w in &warnings {
        t.push_str(&format!("WARNING: {w}\n"));
    }
    Out { code, v, text: t }
}

/// `gate world merge <unit> [--ours|--theirs] [--take <GateId>.<prop>=ours|theirs] [--dry-run]`.
pub fn merge(ctx: &Ctx, id: &str, all: Option<Side>, takes: &[String], dry_run: bool) -> Out {
    let run = || -> Result<Out, String> {
        let takes = match parse_takes(takes) {
            Ok(t) => t,
            Err(e) => return Ok(Out::err(1, e)),
        };
        let world = World::find(&ctx.project)?;
        let decls = world.load_units().map_err(|e| format!("{e}. If world/units.json is in conflict, resolve it as text first (keep both branches' units), git add it, then run gate world merge again"))?;
        // the terrain selectors pull, push and status take (a unit may be called `terrain`)
        if id.starts_with("terrain:") || (id == super::terrain::PREFIX && !decls.iter().any(|d| d.id == id)) {
            return Ok(Out::err(2, "gate world merge resolves unit files, not terrain boxes: a box is taken whole. For each box in conflict pick one side for both its files (git checkout --ours or --theirs on world/terrain/<box>.vox and <box>.rbxm), resolve slots.json and terrain.json as text, git add them, then gate world push terrain and redo the other side's change"));
        }
        let decl = pick(&decls, &[id.to_string()])?.remove(0);
        let dir = &world.dir;
        let (rbxm, refs_rel, joints_rel) = (format!("units/{id}.rbxm"), format!("units/{id}.refs.json"), format!("units/{id}.joints.json"));
        let sidecars = format!("world/{refs_rel} world/{joints_rel}");
        let mut v = json!({"unit": id, "dryRun": dry_run});
        let refuse = |v: &mut Value, state: &str, e: String| {
            v["state"] = json!(state);
            v["error"] = json!(e);
        };
        let Ok(merge_head) = crate::land::git(dir, &["rev-parse", "-q", "--verify", "MERGE_HEAD"]) else {
            refuse(&mut v, "refused", format!("no merge in progress here (no MERGE_HEAD): gate world merge resolves a unit file that `git merge` left in conflict. Run git merge first; in a rebase or cherry-pick, abort it and merge instead, then run gate world merge {id}"));
            return Ok(finish(2, v, vec![]));
        };
        let head = crate::land::git(dir, &["rev-parse", "HEAD"])?;
        let st = stages(dir, &rbxm)?;
        if st.iter().all(Option::is_none) {
            refuse(&mut v, "refused", format!("{rbxm} isn't in conflict in this merge (git merged it, only one branch changed it, or it is resolved already): nothing to merge. `gate world push {id}` puts the worktree's file into your copy"));
            return Ok(finish(2, v, vec![]));
        }
        let (Some(b1), Some(b2), Some(b3)) = (&st[1], &st[2], &st[3]) else {
            let what = match (&st[1], &st[2], &st[3]) {
                (None, _, _) => "both branches added it with no common base",
                (_, None, _) => "ours deleted it and theirs changed it",
                _ => "theirs deleted it and ours changed it",
            };
            refuse(&mut v, "refused", format!(
                "{rbxm}: {what}, so there is nothing to merge per property. Pick one side: `git checkout --ours` (or `--theirs`) on world/{rbxm} and its .refs.json/.joints.json (or `git rm` them), `git add` them, then `gate world push {id}` and redo the other side's change"
            ));
            return Ok(finish(2, v, vec![]));
        };
        let read = |sha: &str, side: &str| -> Result<(Vec<u8>, Tree), String> {
            let b = crate::land::git_bytes(dir, &["cat-file", "blob", sha])?;
            let t = Tree::read(&b).map_err(|e| format!("{side}'s {rbxm} isn't a unit gate can read ({e}); take the other side's file (git checkout --ours/--theirs), git add it and redo the change"))?;
            Ok((b, t))
        };
        let (_, base) = read(b1, "the merge base")?;
        let (ours_bytes, ours) = read(b2, "ours")?;
        let (theirs_bytes, theirs) = read(b3, "theirs")?;
        let mb = crate::land::git(dir, &["merge-base", "HEAD", &merge_head])?;
        let mb = mb.lines().next().unwrap_or("").to_string();
        let refs = [refs_at(dir, &mb, &refs_rel)?, refs_at(dir, &head, &refs_rel)?, refs_at(dir, &merge_head, &refs_rel)?];
        let joints = [joints_at(dir, &mb, &joints_rel)?, joints_at(dir, &head, &joints_rel)?, joints_at(dir, &merge_head, &joints_rel)?];
        let p = plan(&base, &ours, &theirs, [&refs[0], &refs[1], &refs[2]], [&joints[0], &joints[1], &joints[2]], &takes, all);
        let mut warnings = p.warnings.clone();
        v["base"] = json!(mb);
        v["ours"] = json!(head);
        v["theirs"] = json!(merge_head);
        v["ops"] = json!(p.ops.iter().map(op_words).collect::<Vec<_>>());
        if !p.resolved.is_empty() {
            v["resolved"] = json!(p.resolved);
        }
        if !p.conflicts.is_empty() {
            v["conflicts"] = json!(p.conflicts);
            refuse(&mut v, "refused", format!(
                "{id}: both branches changed {} thing(s) differently (under conflicts: base, ours and theirs). Nothing was written. Name a side for each: --take <take>=ours|theirs (repeatable), or --ours / --theirs for all; or rebuild that bit on your branch",
                p.conflicts.len()
            ));
            return Ok(finish(2, v, warnings));
        }
        if dry_run {
            v["state"] = json!("planned");
            return Ok(finish(0, v, warnings));
        }
        // the copy: ours first, never over its unpulled edits
        let copy = copy_for(ctx)?;
        v["copy"] = json!(copy);
        let lives = read_live(ctx.port, &copy, std::slice::from_ref(&decl))?;
        let live = &lives[0].1;
        let mut expect_fp = live.fp.clone();
        let holds_ours = live.found && live.bytes.as_deref().is_some_and(|b| same_unit(b, &ours_bytes));
        if !holds_ours {
            if let Some(why) = &live.why {
                refuse(&mut v, "refused", format!("{why}; nothing was written"));
                return Ok(finish(2, v, warnings));
            }
            if let (true, Some(fp), Some(stamp)) = (live.found, &live.fp, &live.stamp) {
                if fp != stamp {
                    let edits = match live.bytes.as_deref().map(Tree::read) {
                        Some(Ok(lt)) => texts(&super::diff::changes(&ours.pruned(), &lt.pruned())),
                        _ => vec![],
                    };
                    v["changes"] = json!(edits);
                    refuse(&mut v, "editedInCopy", format!(
                        "{id} was edited in copy {copy} since its last pull or push, and the merge replaces the copy's unit with ours first, which would lose those edits. Nothing was written. Keep them: `git merge --abort`, `gate world pull {id}`, commit, merge again. Drop them: `gate world push --force {id}` (the worktree holds ours during the merge), then gate world merge {id}"
                    ));
                    return Ok(finish(2, v, warnings));
                }
            }
            let spec = if live.found {
                json!({"id": id, "path": decl.path, "whole": true, "ops": [], "expectFp": live.fp, "refs": refs[1], "joints": joints[1]})
            } else {
                json!({"id": id, "path": decl.path, "insertUnit": true, "ops": [], "refs": refs[1], "joints": joints[1]})
            };
            let first = apply_job(ctx.port, &json!({"copy": copy}), "apply", &[Work { spec, blob: true, ours: ours_bytes.clone() }])?;
            let a = first.get(id).ok_or("the copy didn't report the unit")?;
            if let Some(e) = &a.error {
                // written in part: unstamped, so a plain rerun would refuse it as editedInCopy
                let next = if a.written { after_partial_write(ctx.port, &copy, &decl, &ours_bytes, &refs[1], &joints[1], &sidecars) } else { format!("Run gate world merge {id} again") };
                refuse(&mut v, "failed", format!("putting ours into copy {copy} failed: {e}. {next}"));
                return Ok(finish(1, v, warnings));
            }
            expect_fp = a.fp.clone();
            v["pushedOurs"] = json!(true);
        }
        // theirs' changes, as compare-and-swaps over ours
        if !p.ops.is_empty() || !p.point.is_empty() || !p.joints.is_empty() {
            let spec = json!({"id": id, "path": decl.path, "ops": p.ops, "expectFp": expect_fp, "refs": p.point, "joints": p.joints});
            let work = Work { spec, blob: p.needs_blob, ours: if p.needs_blob { theirs_bytes.clone() } else { vec![] } };
            let done = apply_job(ctx.port, &json!({"copy": copy}), "apply", &[work])?;
            let a = done.get(id).ok_or("the copy didn't report the unit")?;
            v["applied"] = json!(a.applied);
            warnings.extend(a.skipped.iter().map(|s| format!("{id}: {s}")));
            warnings.extend(a.ref_warnings.iter().map(|s| format!("{id}: {s}")));
            let again = format!("Run gate world merge {id} again: the copy's unit is gate's own write, so it puts ours back first");
            if let Some(e) = &a.error {
                // written in part: the plugin skipped the stamp, so gate puts ours back itself
                let next = if a.written { after_partial_write(ctx.port, &copy, &decl, &ours_bytes, &refs[1], &joints[1], &sidecars) } else { format!("Run gate world merge {id} again") };
                refuse(&mut v, if a.written { "notApplied" } else { "failed" }, format!("applying theirs in copy {copy} failed: {e}. {next}"));
                return Ok(finish(if a.written { 2 } else { 1 }, v, warnings));
            }
            if !a.failed.is_empty() || !a.ref_contended.is_empty() {
                v["failed"] = json!(a.failed);
                if !a.ref_contended.is_empty() {
                    v["refsContended"] = json!(a.ref_contended);
                }
                refuse(&mut v, "notApplied", format!("some of theirs' changes weren't applied in copy {copy} (under failed), so the merge isn't staged. {again}"));
                return Ok(finish(2, v, warnings));
            }
        }
        // Studio's bytes into the worktree: ours' file and the merged sidecars first, so the pull
        // reads them (not git's conflict-marked text) and words what theirs brought
        world.write_unit(id, &ours_bytes)?;
        world.save_refs(id, &p.refs)?;
        let mut js = joints[1].clone();
        for j in &p.joints {
            if !js.contains(j) {
                js.push(j.clone());
            }
        }
        world.save_joints(id, &js)?;
        let mut decls_now = decls.clone();
        // theirs' order ops put children in theirs' order on purpose: the pull writes it, where a
        // plain pull keeps the file's order (a land's inserts put children last)
        let (pulled, w) = pull_units_with_order(ctx.port, &copy, &world, &mut decls_now, std::slice::from_ref(&decl))?;
        warnings.extend(w);
        let u = pulled.into_iter().next().unwrap_or(Value::Null);
        v["changes"] = u["changes"].clone();
        v["bytes"] = u["bytes"].clone();
        v["hash"] = u["hash"].clone();
        if !matches!(u["state"].as_str(), Some("pulled" | "unchanged")) {
            // the merge brought a script the project delivers too (or ids held twice): named
            if u["refused"].is_array() {
                v["refused"] = u["refused"].clone();
            }
            refuse(&mut v, "failed", format!("the merge applied in copy {copy}, but pulling it failed: {}. Run gate world pull {id}, then git add world/{rbxm} and its sidecars", u["error"].as_str().unwrap_or("?")));
            return Ok(finish(1, v, warnings));
        }
        // staged: the unit and the sidecars that exist (on disk or in the index)
        let mut staged = vec![];
        for rel in [&rbxm, &refs_rel, &joints_rel] {
            let on_disk = dir.join(rel).exists();
            let indexed = !crate::land::git(dir, &["ls-files", "-s", "--", rel])?.trim().is_empty();
            if on_disk || indexed {
                staged.push(rel.clone());
            }
        }
        let mut args = vec!["add", "-A", "--"];
        args.extend(staged.iter().map(String::as_str));
        crate::land::git(dir, &args)?;
        v["staged"] = json!(staged);
        v["state"] = json!("merged");
        Ok(finish(0, v, warnings))
    };
    run().unwrap_or_else(|e| Out::err(1, e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_parse_and_pick_the_most_specific_side() {
        let t = parse_takes(&["a1.Color=theirs".into(), "a1=ours".into(), "b2.@label=ours".into()]).unwrap();
        assert_eq!(t[0], ("a1".to_string(), "Color".to_string(), Side::Theirs));
        assert_eq!(t[1], ("a1".to_string(), "*".to_string(), Side::Ours));
        assert_eq!(side_for(&t, None, "a1", Some("Color")), Some(Side::Theirs));
        assert_eq!(side_for(&t, None, "a1", Some("CFrame")), Some(Side::Ours));
        assert_eq!(side_for(&t, None, "a1", None), Some(Side::Ours));
        assert_eq!(side_for(&t, Some(Side::Theirs), "b2", Some("@label")), Some(Side::Ours));
        assert_eq!(side_for(&t, Some(Side::Theirs), "c3", Some("Name")), Some(Side::Theirs));
        assert_eq!(side_for(&t, None, "c3", Some("Name")), None);
        for bad in ["a1.Color", "a1.Color=mine", "=ours", "a1.=ours"] {
            assert!(parse_takes(&[bad.into()]).is_err(), "{bad}");
        }
    }

    /// A model `M` (gid `m`) with instances `(name, gid, class, parent index or None for M,
    /// color)`; parents before children.
    fn nested(parts: &[(&str, &str, &str, Option<usize>, u8)]) -> Tree {
        use rbx_dom_weak::types::{Attributes, CFrame, Color3uint8, Matrix3, Vector3};
        use rbx_dom_weak::{InstanceBuilder, WeakDom};
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        let m = dom.insert(root, InstanceBuilder::new("Model").with_name("M").with_property("Attributes", Attributes::new().with(crate::world::GATE_ID, "m")));
        let mut refs = vec![];
        for (name, g, class, parent, c) in parts {
            let b = InstanceBuilder::new(*class)
                .with_name(*name)
                .with_property("Color", Color3uint8::new(*c, 0, 0))
                .with_property("CFrame", CFrame::new(Vector3::new(0.0, 0.0, 0.0), Matrix3::identity()))
                .with_property("Attributes", Attributes::new().with(crate::world::GATE_ID, *g));
            refs.push(dom.insert(parent.map(|p| refs[p]).unwrap_or(m), b));
        }
        let mut out = vec![];
        rbx_binary::to_writer(&mut out, &dom, &[m]).unwrap();
        Tree::read(&out).unwrap()
    }

    #[test]
    fn grouping_into_a_new_model_on_theirs_no_side_settles() {
        // theirs put part P under a new instance F (grouping); ours recoloured P
        let base = nested(&[("P", "p", "Part", None, 1)]);
        let ours = nested(&[("P", "p", "Part", None, 2)]);
        let theirs = nested(&[("F", "f", "Part", None, 0), ("P", "p", "Part", Some(0), 1)]);
        for all in [None, Some(Side::Ours), Some(Side::Theirs)] {
            let p = plan(&base, &ours, &theirs, [&[], &[], &[]], [&[], &[], &[]], &[], all);
            assert!(!p.conflicts.is_empty(), "{all:?}: {:?}", p.ops);
            assert!(p.conflicts.iter().any(|c| c["error"].as_str().is_some_and(|e| e.contains("one side's files"))), "{all:?}: {:?}", p.conflicts);
        }
    }

    #[test]
    fn a_take_of_theirs_is_listed_as_resolved_and_not_warned() {
        let base = nested(&[("P", "p", "Part", None, 1)]);
        let ours = nested(&[("P", "p", "Part", None, 2)]);
        let theirs = nested(&[("P", "p", "Part", None, 3)]);
        let p = plan(&base, &ours, &theirs, [&[], &[], &[]], [&[], &[], &[]], &parse_takes(&["p.Color=theirs".into()]).unwrap(), None);
        assert!(p.conflicts.is_empty() && p.warnings.is_empty(), "{:?} {:?}", p.conflicts, p.warnings);
        assert_eq!((p.resolved.len(), p.resolved[0]["took"].as_str()), (1, Some("theirs")), "{:?}", p.resolved);
        assert_eq!(p.ops.len(), 1, "{:?}", p.ops);
        // --ours: no op, resolved as ours; an unused take warns
        let p = plan(&base, &ours, &theirs, [&[], &[], &[]], [&[], &[], &[]], &parse_takes(&["q.Color=ours".into()]).unwrap(), Some(Side::Ours));
        assert!(p.conflicts.is_empty() && p.ops.is_empty(), "{:?} {:?}", p.conflicts, p.ops);
        assert_eq!(p.resolved[0]["took"].as_str(), Some("ours"));
        assert_eq!(p.warnings.len(), 1, "{:?}", p.warnings);
    }

    #[test]
    fn a_clash_reads_in_git_terms() {
        let c = Conflict { gid: "g".into(), path: "Plinth.Base".into(), prop: Some("Color".into()), base: "1".into(), ours: "3".into(), live: "2".into(), text: String::new(), needs_replace: false };
        let v = conflict_json(&c);
        assert_eq!((v["base"].as_str(), v["ours"].as_str(), v["theirs"].as_str(), v["take"].as_str()), (Some("1"), Some("2"), Some("3"), Some("g.Color")));
        assert_eq!(v["text"], "Plinth.Base (g) Color: base 1 / ours 2 / theirs 3");
    }
}

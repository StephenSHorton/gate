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
//!
//! Properties (protocol 8, design `docs/design/models.md`): an instance the project gives
//! properties, attributes or tags carries `GateProps`, the values gate last delivered (the base).
//! The plugin reports which of them Studio holds differently (`edited`), and the plan works per
//! key: unedited takes the project's value, edited where the project didn't change stays, edited
//! where the project changed refuses the instance (`--force` sets it). A key with no base is set
//! only if Studio holds the project's value or the class default (`new`, checked by the plugin;
//! `--adopt` sets it anyway). One `props` op per instance, after every create and swap.
//! Services too (`desired.services`, plugin feature `serviceProps`): the op goes on the service
//! itself, and a property key with no base is taken over (`any`, [`plan_service_props`]).
//! `Workspace.Terrain` ([`SINGLETONS`]) is planned the same way on its own path: it always
//! exists and the plugin can't make a fresh one for a default.
//!
//! Model files and tables (protocol 11, design section 4): a model file (`.rbxm`/`.rbxmx`) is
//! delivered whole by a `model` op (the plugin deserializes the file's bytes) and stamped
//! `GateModel {blob, fp}`; a model is opaque (nothing is planned into it). Serve reads the live
//! fingerprint of every model that may change before it plans ([`model_reads`], [`ModelReads`]):
//! unchanged file -> nothing; changed and unedited -> replace; changed and edited -> refused
//! (`--force` replaces); dropped and unedited -> `modelDel`; dropped and edited -> left. A `.csv`
//! is a `LocalizationTable` (`dir`, `rmdir`) whose entries a `table` op sets whole, by the same
//! table against its `GateTable` stamp and the plugin's `edited`.

use crate::layout::{FolderMsg, Place, PropsMsg, ScriptMsg};
use crate::models;
use crate::project::{DInst, Desired};
use crate::props::{self, Props};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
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
    /// `land` (only from `gate land`): the `GateLand` provenance stamp `<repoId>:<sha>` the
    /// plugin sets beside `GateHash` (world design section 8, Layer 3).
    Put {
        path: Vec<String>,
        class: String,
        source: String,
        stamp: String,
        expect: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        land: Option<String>,
    },
    /// Delete a gate-written script whose Source still equals expect, whose delivered values
    /// Studio still holds (but the keys in `drop_edited`, edits `--force` drops), and with
    /// nothing under it but plain Folders (no attributes or tags).
    Del {
        path: Vec<String>,
        expect: String,
        #[serde(rename = "dropEdited", skip_serializing_if = "Vec::is_empty")]
        drop_edited: Vec<String>,
    },
    /// Delete a container gate created (`GateFolder`, of class `class`) that is empty, carries
    /// nothing else, and whose delivered properties Studio still holds.
    Rmdir { path: Vec<String>, class: String },
    /// Replace the instance at `path` (of class `from`) with a new one of class `class`, moving
    /// every child of the old one into the new one (they keep their identity), then destroying
    /// the old one. `from` "Folder": a marked Folder with no attributes or tags of its own
    /// becomes a script (`source`, `stamp`). `class` "Folder": a script whose Source equals
    /// `expect`, not open in an editor and carrying nothing but `GateHash`, becomes a marked
    /// Folder. Otherwise a script changes class (`source`, `stamp`, `expect`). Either way the
    /// old one's delivered values must be what Studio holds, but the keys in `drop_edited`
    /// (edits serve saw and `--force` drops; one made since still refuses).
    Swap {
        path: Vec<String>,
        from: String,
        class: String,
        source: Option<String>,
        stamp: Option<String>,
        expect: Option<String>,
        #[serde(rename = "dropEdited", skip_serializing_if = "Vec::is_empty")]
        drop_edited: Vec<String>,
        /// As on `Put`: set on the new script (never on a Folder).
        #[serde(skip_serializing_if = "Option::is_none")]
        land: Option<String>,
    },
    /// Set properties, attributes and tags of the instance at `path` (of class `class`): every
    /// `expect` is checked first (a tagged value Studio must hold, `{"t":"new"}`: Studio holds
    /// `value` or the class default, unless `adopt`; `{"t":"any"}`: `--force`), then every key is
    /// written with no yield between, then `GateProps` is set to `stamp` (removed when `{}`).
    /// `unset` removes attributes the project no longer has. `takeable` (never sent): the
    /// instance may already exist and isn't a script or a file's (a `.txt` StringValue, a csv's
    /// table, a model), so `take_values` would take its property keys gate never set over; serve
    /// names the flag only in such an op's failure.
    Props {
        path: Vec<String>,
        class: String,
        set: Vec<PropSet>,
        unset: Vec<PropUnset>,
        stamp: String,
        adopt: bool,
        #[serde(skip)]
        takeable: bool,
    },
    /// Deliver a model file whole (protocol 11): the plugin fetches the file (the push job's
    /// `key`), deserializes its one root, names it, stamps it `GateModel {blob, fp}` and puts it
    /// at `path`. `expect` null: nothing may be there; `{"fp": <fnv>}`: the instance there must
    /// still serialize to that (and carry `GateModel`, or `adopt`), and is replaced.
    Model { path: Vec<String>, class: String, key: String, blob: String, expect: Option<serde_json::Value>, adopt: bool },
    /// Delete a delivered model whose `GateModel` blob is `blob` and that still serializes to
    /// `expect.fp`.
    #[serde(rename = "modelDel")]
    ModelDel { path: Vec<String>, blob: String, expect: serde_json::Value },
    /// Set a `LocalizationTable`'s entries whole and stamp it `GateTable`. `expect`: `{"fp"}` (its
    /// entries are still what gate set), `{"t": "new"}` (no entries, or already these, unless
    /// `adopt`) or `{"t": "any"}` (`--force`).
    Table { path: Vec<String>, entries: serde_json::Value, blob: String, expect: serde_json::Value, adopt: bool },
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct PropSet {
    pub key: String,
    pub value: serde_json::Value,
    pub expect: serde_json::Value,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct PropUnset {
    pub key: String,
    pub expect: serde_json::Value,
}

impl Op {
    pub fn path(&self) -> &[String] {
        match self {
            Op::Dir { path, .. }
            | Op::Put { path, .. }
            | Op::Del { path, .. }
            | Op::Rmdir { path, .. }
            | Op::Swap { path, .. }
            | Op::Props { path, .. }
            | Op::Model { path, .. }
            | Op::ModelDel { path, .. }
            | Op::Table { path, .. } => path,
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
    /// Project files gate didn't deliver (relative to the project folder, `/`), and services
    /// whose `$properties` it didn't.
    pub skipped: Vec<String>,
    /// Property keys gate never set that this push takes over whatever Studio holds
    /// (`take_values`): `<path> ($properties <keys>: ...)`, one line per instance.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub taken: Vec<String>,
    /// How many of `refused` are Layer 3 refusals: scripts another land wrote from history this
    /// land lacks (`Provenance::foreign`).
    #[serde(skip)]
    pub provenance: usize,
    /// How many of `refused` are things the push wanted to write and couldn't (a clash, an
    /// edit, something gate didn't write): a land refuses whole on any of them unless
    /// `--partial`. Deletions left in place aren't counted.
    #[serde(skip)]
    pub blocking: usize,
    /// What the project dropped that stays in the place, each with why (edited in Studio,
    /// holds something that isn't gate's, kept with a sibling): reported, never a failure.
    pub kept: Vec<Refusal>,
    /// Previous roots the project dropped that still have something in the place after this
    /// push (`pendingRoots`): the land keeps them in its record so a later land finishes them.
    #[serde(rename = "pendingRoots", skip_serializing_if = "Vec::is_empty")]
    pub pending_roots: Vec<Vec<String>>,
    /// Every base a script in the place may carry after this push: keep them reachable.
    #[serde(skip)]
    pub keep: BTreeSet<String>,
    /// The model files the push's `model` ops deliver, by op `key` (the push job carries them).
    #[serde(skip)]
    pub files: BTreeMap<String, Vec<u8>>,
    /// The project file (relative to the project folder) of each model and table op's path, for
    /// the dry run's report.
    #[serde(skip)]
    pub op_files: BTreeMap<Vec<String>, String>,
    /// How many models serve read in Studio to plan this push (`modelReads`).
    #[serde(skip)]
    pub model_reads: usize,
}

/// What serve learned of a live model at plan time (design 4.4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelRead {
    /// Something is at the path.
    pub found: bool,
    /// The raw `GateModel` on it; None: it carries none.
    pub stamp: Option<String>,
    pub class: String,
    /// The plugin's FNV of its settled serialization: a `model`/`modelDel` op's `expect`.
    pub fnv: String,
    /// [`models::fingerprint`] of the uploaded serialization: compared with the stamp's `fp`.
    pub fp: Result<String, String>,
    /// The plugin couldn't read it.
    pub error: Option<String>,
}

/// Reads by model path.
pub type ModelReads = BTreeMap<Vec<String>, ModelRead>;

/// The live models (reported roots carrying `GateModel`), by path.
fn live_models(live: &Place) -> BTreeMap<Vec<String>, &FolderMsg> {
    live.folders.values().filter(|f| f.model.is_some()).map(|f| (f.path(), f)).collect()
}

/// The models serve must read in Studio before it plans (design 4.4): where the project wants a
/// model and no reported model root is; a reported root whose stamp's blob isn't the project's
/// file or doesn't parse (every stamped one with `--force`); a reported root inside a `$path`
/// the project no longer has. An unchanged model is never read.
pub fn model_reads(desired: &Desired, live: &Place, opts: PushOpts) -> Vec<Vec<String>> {
    let roots = live_models(live);
    let mut out: BTreeSet<Vec<String>> = BTreeSet::new();
    for (path, want) in &desired.insts {
        let Some(m) = &want.model else { continue };
        match roots.get(path).and_then(|f| f.model.as_deref()) {
            None => {
                out.insert(path.clone());
            }
            Some(raw) => {
                if opts.force || models::parse_stamp(raw).is_none_or(|st| st.blob != m.blob) {
                    out.insert(path.clone());
                }
            }
        }
    }
    let in_mount = |path: &Vec<String>| desired.mounts.iter().any(|m| path.starts_with(m) && path != m);
    for (path, f) in &roots {
        let readable = f.model.as_deref().and_then(models::parse_stamp).is_some();
        if !desired.insts.contains_key(path) && in_mount(path) && readable {
            out.insert(path.clone());
        }
    }
    out.into_iter().collect()
}

/// `gate couldn't read it in Studio (<why>); push again`.
fn unread(why: &str) -> String {
    format!("gate couldn't read it in Studio ({why}); push again")
}

/// The plan for a model the project wants at `path` (outside every live model): Ok(None)
/// unchanged, Ok(Some(op)) a write (its `key` filled in later), Err(why) refused. `below`:
/// something gate tracks (a stamped script, a reported folder) inside what Studio has there.
#[allow(clippy::too_many_arguments)]
fn plan_model(
    path: &[String],
    want: &DInst,
    file: &str,
    script: Option<&ScriptMsg>,
    container: Option<&FolderMsg>,
    reported: Option<&str>,
    below: Option<&str>,
    reads: &ModelReads,
    opts: PushOpts,
) -> Result<Option<Op>, String> {
    let m = want.model.as_ref().expect("a model");
    let dotted = path.join(".");
    if let Some(l) = script {
        return Err(format!(
            "is a {} script in Studio but the project wants the model from {file}; ask the person to delete or move the script in Studio, then push again",
            l.class()
        ));
    }
    // a container gate made, or a person's that gate set values or entries on (design 4.5);
    // any other reported container (a model root whose stamp a person deleted) is read below
    if let (Some(f), None) = (container, reported) {
        if f.gate {
            return Err(format!(
                "Studio has a {} gate made from the project at {dotted}, and the project now wants the model from {file} there; push once without anything at {dotted} (gate deletes it if unedited), then push the model",
                f.class()
            ));
        }
        if f.props.is_some() || f.table.is_some() {
            return Err(format!(
                "Studio has a person's {} at {dotted} that gate set values on from the project, and the project now wants the model from {file} there; gate never replaces it: ask the person to delete or move it in Studio, then push again",
                f.class()
            ));
        }
    }
    let stamp = reported.map(models::parse_stamp);
    if let Some(Some(st)) = &stamp {
        if st.blob == m.blob && !opts.force {
            return Ok(None);
        }
    }
    let op = |expect: Option<serde_json::Value>, adopt: bool| {
        Ok(Some(Op::Model { path: path.to_vec(), class: want.class.clone(), key: String::new(), blob: m.blob.clone(), expect, adopt }))
    };
    let Some(r) = reads.get(path) else { return Err(unread("Studio didn't answer gate's read")) };
    if let Some(e) = &r.error {
        return Err(unread(e));
    }
    if !r.found {
        if reported.is_some() {
            return Err(unread("it wasn't there when gate looked"));
        }
        return op(None, false);
    }
    // the model replaces what is there whole: never over gate's own things inside it (a
    // person's edit of one would go with it, unseen)
    if let Some(b) = below {
        return Err(format!(
            "Studio has {b}, which gate tracks, inside the {} at {dotted}; replacing it with the model from {file} would destroy that too. A push deletes what gate wrote there that nobody edited (inside a $path; a land does with --partial, or once main is without the model file), then push the model again. Whatever stays is listed under kept: ask the person to delete it or move it out in Studio",
            r.class
        ));
    }
    let fnv = Some(serde_json::json!({"fp": r.fnv}));
    let raw = reported.map(String::from).or_else(|| r.stamp.clone());
    let Some(raw) = raw else {
        // something gate didn't put there (a Rojo-synced or hand-made instance)
        if opts.adopt || opts.force {
            return op(fnv, true);
        }
        return Err("already in Studio and gate didn't put it there (gate push --adopt replaces it whole)".into());
    };
    let live_fp = r.fp.as_ref().map_err(|e| unread(e))?;
    let st = models::parse_stamp(&raw);
    let unedited = st.as_ref().is_some_and(|st| !st.fp.is_empty() && st.fp == *live_fp);
    let same_blob = st.as_ref().is_some_and(|st| st.blob == m.blob);
    if same_blob {
        // only with --force: restore the file over an edit, nothing when unedited
        return if unedited { Ok(None) } else { op(fnv, false) };
    }
    if unedited || opts.force {
        return op(fnv, false);
    }
    Err(format!("edited in Studio and changed in the project (gate push --force replaces it with {file}, losing the edit)"))
}

/// The plan for a table's entries at `path`: Ok(None) nothing, Err(why) refused.
fn plan_table(path: &[String], want: &DInst, live: Option<&crate::layout::TableMsg>, fresh: bool, opts: PushOpts) -> Result<Option<Op>, String> {
    use serde_json::json;
    let t = want.table.as_ref().expect("a table");
    let op = |expect: serde_json::Value| {
        Ok(Some(Op::Table { path: path.to_vec(), entries: t.entries.clone(), blob: t.blob.clone(), expect, adopt: opts.adopt || opts.force }))
    };
    let Some(l) = live.filter(|_| !fresh) else { return op(json!({"t": "new"})) };
    let st = models::parse_stamp(&l.stamp);
    let edited = l.edited || st.is_none();
    match st {
        Some(st) if st.blob == t.blob => {
            if edited && opts.force {
                op(json!({"t": "any"}))
            } else {
                // unchanged, or a person's edit of entries the project didn't change: they stay
                Ok(None)
            }
        }
        Some(st) if !edited => op(json!({"fp": st.fp})),
        _ if opts.force => op(json!({"t": "any"})),
        _ => Err("entries edited in Studio and changed in the project (gate push --force sets the csv's)".into()),
    }
}

/// Containers Roblox itself makes (by name and class): a land never deletes one, even one gate
/// marked when it adopted it empty.
const ROBLOX_MADE: &[&str] = &["StarterPlayerScripts", "StarterCharacterScripts", "Terrain", "Camera", "PlayerScripts", "PlayerGui", "Backpack", "StarterGear"];

/// The paths a land may later delete under once the project drops them, kept in its record as
/// `roots`: every `$path` below a service and every project node outside one.
pub fn roots(desired: &Desired) -> Vec<Vec<String>> {
    let inside = |p: &Vec<String>| desired.mounts.iter().any(|m| p.starts_with(m) && p != m);
    let mut out: BTreeSet<Vec<String>> = desired.mounts.iter().filter(|m| m.len() > 1).cloned().collect();
    out.extend(desired.insts.keys().filter(|p| p.len() > 1 && !inside(p)).cloned());
    out.into_iter().collect()
}

/// The `$path` mounts among `roots` (record `rootMounts`).
pub fn root_mounts(desired: &Desired) -> Vec<Vec<String>> {
    desired.mounts.iter().filter(|m| m.len() > 1).cloned().collect()
}

impl PlanOut {
    /// Whether a land (not `--partial`) refuses this plan whole: something it wanted to write was
    /// refused, or a script another land wrote from history it lacks stands in the way.
    pub fn refuses_land(&self) -> bool {
        self.provenance > 0 || self.blocking > 0
    }
}

/// Layer 3 of the landed record for one `gate land` (world design section 8): the provenance
/// stamp the land writes on every script it writes, and which `GateLand` values already on live
/// scripts name work the landing branch lacks. A script carrying one of those is treated like a
/// Studio edit with no base to merge against: refused unless Studio already holds the land's
/// text, never overwritten, swapped or deleted. (Its `GateHash` base is the other land's text,
/// so a three-way merge against it would hand back this land's text: a silent revert.)
#[derive(Clone, Debug, Default)]
pub struct Provenance {
    /// `<repoId>:<sha>`, set as `GateLand` on what the land writes.
    pub stamp: String,
    /// `GateLand` value -> who landed it and why this land may not replace it. A value not
    /// listed is this branch's own history (its sha is an ancestor of the tip).
    pub foreign: HashMap<String, String>,
    /// The paths the previous land delivered (its record's `roots`): those the project dropped
    /// that still stand in the place are reported under `kept` (never deleted).
    pub prev_roots: Vec<Vec<String>>,
    /// Which of them were `$path` mounts (record `rootMounts`): one that is a plain node now is
    /// reported the same way.
    pub prev_mounts: Vec<Vec<String>>,
}

impl Provenance {
    /// Why `l` may not be replaced or deleted by this land, if it may not.
    fn blocks(&self, l: &ScriptMsg) -> Option<&str> {
        l.land.as_ref().and_then(|v| self.foreign.get(v)).map(String::as_str)
    }
}

/// The `GateLand` stamp a land writes: `<repoId>:<sha>`.
pub fn land_stamp(repo_id: &str, sha: &str) -> String {
    format!("{repo_id}:{sha}")
}

/// Splits a `GateLand` value into `(repoId, sha)` when it is one gate writes: a valid repoId
/// and a full lowercase-or-uppercase hex commit id. Anyone can edit the attribute, so nothing
/// else ever reaches git.
pub fn parse_land_stamp(v: &str) -> Option<(&str, &str)> {
    let (id, sha) = v.rsplit_once(':')?;
    (crate::record::valid_repo_id(id) && crate::land::is_sha(sha)).then_some((id, sha))
}

#[derive(Clone, Copy, Debug, Default)]
pub struct PushOpts {
    /// Replace scripts gate didn't write (first push into a place another tool synced).
    pub adopt: bool,
    /// Replace Studio edits instead of merging or refusing.
    pub force: bool,
    /// Take over a property key gate has no base for yet (`expect any`), whatever Studio holds,
    /// on an instance that may already exist: a service, `Workspace.Terrain` ([`SINGLETONS`]),
    /// or any other non-script instance this push doesn't put or swap (`Lighting.Atmosphere`,
    /// which the place template made; serve can't tell it from one the push's `dir` makes, which
    /// then just gets the project's values). Never attributes or tags, never a script's text or a model.
    /// Serve sets it for copies, and for a real place on `gate push --adopt` or `gate land
    /// --take-values`. Without it a service's (or singleton's) key is left alone and listed in
    /// `skipped`; another instance's keeps `new`.
    pub take_values: bool,
    /// [`take_values`](Self::take_values) for services' (and singletons') keys alone: what a
    /// 1.9.0 `gate land --take-service-values` asked for (wire `takeServiceValues` without
    /// `takeValues`), so a yes given for services never takes over a template instance.
    pub take_service_values: bool,
}

/// The stamp: the git blob id of the text (what `git hash-object` prints).
pub fn hash(text: &str) -> String {
    hash_bytes(text.as_bytes())
}

/// The git blob id of raw bytes: what `git hash-object` prints.
pub fn hash_bytes(bytes: &[u8]) -> String {
    use sha1::{Digest, Sha1};
    let mut h = Sha1::new();
    h.update(format!("blob {}\0", bytes.len()).as_bytes());
    h.update(bytes);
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

#[cfg(test)]
thread_local! {
    /// git runs this thread started here (unit tests count them).
    static SPAWNS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(crate) fn git(repo: &Path, args: &[&str], input: Option<&[u8]>) -> Result<Vec<u8>, String> {
    git_env(repo, args, input, &[])
}

/// [`git`] with extra environment variables (`GIT_INDEX_FILE` for a scratch index).
pub(crate) fn git_env(repo: &Path, args: &[&str], input: Option<&[u8]>, env: &[(&str, &std::ffi::OsStr)]) -> Result<Vec<u8>, String> {
    use std::io::Write;
    #[cfg(test)]
    SPAWNS.with(|n| n.set(n.get() + 1));
    let t = Instant::now();
    let mut child = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .envs(env.iter().copied())
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "never")
        .stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("git: {e}"))?;
    // Write stdin on its own thread while stdout is read: `cat-file --batch-check` answers as
    // it reads, and a big question would fill both pipes and hang with one thread.
    let out = std::thread::scope(|s| {
        let writer = input.map(|bytes| {
            let stdin = child.stdin.take();
            s.spawn(move || stdin.ok_or("git: no stdin".to_string())?.write_all(bytes).map_err(|e| format!("git: {e}")))
        });
        let out = child.wait_with_output().map_err(|e| format!("git: {e}"));
        match writer.map(|w| w.join()) {
            Some(Ok(Err(e))) if out.as_ref().is_ok_and(|o| o.status.success()) => Err(e),
            Some(Err(_)) => Err("git: stdin writer panicked".to_string()),
            _ => out,
        }
    })?;
    crate::trace::took(t, || format!("git {}", args.join(" ")));
    if out.status.success() {
        Ok(out.stdout)
    } else {
        Err(format!("git {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim()))
    }
}

/// A git command that talks to a remote (fetch, push): no prompts, and stopped after `limit`.
pub(crate) fn git_net(repo: &Path, args: &[&str], limit: Duration) -> Result<(), String> {
    run_net(repo, args, limit, false).map(|_| ())
}

/// `git_net` that also returns what git printed on stdout. Only for commands with small output
/// (`ls-remote` of one ref): stdout is read after git exits, so a full pipe would stall it.
pub(crate) fn git_net_out(repo: &Path, args: &[&str], limit: Duration) -> Result<String, String> {
    run_net(repo, args, limit, true)
}

fn run_net(repo: &Path, args: &[&str], limit: Duration, capture: bool) -> Result<String, String> {
    use std::io::Read;
    let mut child = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "never")
        .stdin(Stdio::null())
        .stdout(if capture { Stdio::piped() } else { Stdio::null() })
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("git: {e}"))?;
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait().map_err(|e| format!("git: {e}"))? {
            if status.success() {
                let mut out = String::new();
                if let Some(mut o) = child.stdout.take() {
                    let _ = o.read_to_string(&mut out);
                }
                return Ok(out);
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
#[cfg(test)]
fn tip(repo: &Path, r: &str) -> Option<String> {
    git(repo, &["rev-parse", "--verify", "--quiet", &format!("{r}^{{commit}}")], None)
        .ok()
        .map(|o| String::from_utf8_lossy(&o).trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Answers about bases commits, which never change because each is named by its full id: what
/// a commit lists, and "is this commit an ancestor of that one" (only yes is kept, though no
/// could be too). Never a ref. Process-wide, since `Objects` is made anew for every push;
/// cleared past `MEMO_MAX` entries.
#[derive(Default)]
struct Memo {
    listed: HashMap<String, std::sync::Arc<BTreeSet<String>>>,
    ancestors: HashSet<(String, String)>,
    toplevel: HashMap<PathBuf, PathBuf>,
}

#[cfg(not(test))]
static MEMO: std::sync::LazyLock<Mutex<Memo>> = std::sync::LazyLock::new(Default::default);
const MEMO_MAX: usize = 64;

#[cfg(not(test))]
fn memo() -> std::sync::MutexGuard<'static, Memo> {
    MEMO.lock().unwrap_or_else(|e| e.into_inner())
}

// Unit tests count git runs per thread, so each test thread gets its own memo: another test
// filling it past `MEMO_MAX` (and clearing it) can't add runs to the one being counted. The
// memo only saves runs, so sharing it or not never changes an answer. One small leak per thread.
#[cfg(test)]
thread_local! {
    static MEMO: &'static Mutex<Memo> = Box::leak(Box::default());
}

#[cfg(test)]
fn memo() -> std::sync::MutexGuard<'static, Memo> {
    MEMO.with(|m| *m).lock().unwrap_or_else(|e| e.into_inner())
}

/// The base ids a bases commit (a full id) lists.
fn listed(repo: &Path, commit: Option<&str>) -> Result<std::sync::Arc<BTreeSet<String>>, String> {
    let Some(c) = commit else { return Ok(Default::default()) };
    if let Some(hit) = memo().listed.get(c) {
        return Ok(hit.clone());
    }
    let out = git(repo, &["ls-tree", "--name-only", c], None)?;
    let names: BTreeSet<String> = String::from_utf8_lossy(&out).lines().map(String::from).collect();
    Ok(remember_listed(c, names))
}

fn remember_listed(commit: &str, names: BTreeSet<String>) -> std::sync::Arc<BTreeSet<String>> {
    let names = std::sync::Arc::new(names);
    if is_blob_id(commit) {
        let mut m = memo();
        if m.listed.len() >= MEMO_MAX {
            m.listed.clear();
        }
        m.listed.insert(commit.to_string(), names.clone());
    }
    names
}

/// Whether commit `a` is in `b`'s history (full ids).
fn is_ancestor(repo: &Path, a: &str, b: &str) -> bool {
    let key = (a.to_string(), b.to_string());
    if memo().ancestors.contains(&key) {
        return true;
    }
    let yes = git(repo, &["merge-base", "--is-ancestor", a, b], None).is_ok();
    if yes && is_blob_id(a) && is_blob_id(b) {
        let mut m = memo();
        if m.ancestors.len() >= MEMO_MAX {
            m.ancestors.clear();
        }
        m.ancestors.insert(key);
    }
    yes
}

/// The git repo a folder is in (a success is kept: a folder doesn't move between repos while
/// serve runs; a failure is asked again, since `git init` may come later).
fn toplevel(folder: &Path) -> Option<PathBuf> {
    if let Some(hit) = memo().toplevel.get(folder) {
        return Some(hit.clone());
    }
    let repo = git(folder, &["rev-parse", "--show-toplevel"], None).ok().map(|o| PathBuf::from(String::from_utf8_lossy(&o).trim()))?;
    let mut m = memo();
    if m.toplevel.len() >= MEMO_MAX {
        m.toplevel.clear();
    }
    m.toplevel.insert(folder.to_path_buf(), repo.clone());
    Some(repo)
}

/// (`BASES_REF`'s commit, `REMOTE_REF`'s commit, the ids git has)
type BasesNow = (Option<String>, Option<String>, HashSet<String>);

/// One git run: the commits `BASES_REF` and `REMOTE_REF` point at now (None: no ref, or not a
/// commit) and which of `ids` git already has. Read fresh on every try: refs are never kept.
fn read_bases(repo: &Path, ids: &[&str]) -> Result<BasesNow, String> {
    let query: String = [BASES_REF, REMOTE_REF].iter().chain(ids).map(|q| format!("{q}\n")).collect();
    let answer = git(repo, &["cat-file", "--batch-check=%(objectname) %(objecttype)"], Some(query.as_bytes()))?;
    let answer = String::from_utf8_lossy(&answer);
    let lines: Vec<&str> = answer.lines().collect();
    if lines.len() != ids.len() + 2 {
        return Err(format!("git cat-file --batch-check: {} answers for {} questions", lines.len(), ids.len() + 2));
    }
    let commit = |l: &str| match l.split_once(' ') {
        Some((id, "commit")) if is_blob_id(id) => Some(id.to_string()),
        _ => None,
    };
    let have = ids.iter().zip(&lines[2..]).filter(|(_, l)| !l.ends_with(" missing")).map(|(h, _)| h.to_string()).collect();
    Ok((commit(lines[0]), commit(lines[1]), have))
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
/// Steady state (nothing new) is one git run; the lists of bases commits come from `Memo`.
fn union_bases(repo: &Path, ids: &[&str], get: &dyn Fn(&str) -> Option<String>) -> Result<(), String> {
    let ids: Vec<&str> = ids.iter().copied().filter(|h| is_blob_id(h)).collect();
    for _ in 0..TRIES {
        // One git process reads both refs and answers which ids git already has.
        let (local, remote, have) = read_bases(repo, &ids)?;
        let had = listed(repo, local.as_deref())?;
        let mut names: BTreeSet<String> = (*had).clone();
        if remote != local {
            names.extend(listed(repo, remote.as_deref())?.iter().cloned());
        }
        // the remote tip needs to be a parent unless the local tip already has it in its history
        let remote_parent = match (&remote, &local) {
            (Some(r), Some(l)) if r == l => None,
            (Some(r), Some(l)) => (!is_ancestor(repo, r, l)).then(|| r.clone()),
            (r, _) => r.clone(),
        };
        let new: Vec<&str> = ids.iter().copied().filter(|h| !names.contains(*h)).collect();
        if !new.is_empty() {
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
        if (names == *had && remote_parent.is_none()) || names.is_empty() {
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
            remember_listed(&commit, names);
            if let Some(r) = &remote {
                // the remote tip is now in the new commit's history: the next push needn't ask
                let mut m = memo();
                if m.ancestors.len() >= MEMO_MAX {
                    m.ancestors.clear();
                }
                m.ancestors.insert((r.clone(), commit.clone()));
            }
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
        if read_bases(repo, &[])?.0.is_none() {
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
        let repo = toplevel(folder);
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
/// script of another class whose text is `desired`) as Err, or Ok when it may: gate wrote it and
/// nobody edited it since, or Studio already holds the project's text. Like a put, `--force`
/// drops a Studio edit and `--adopt` (or `--force`) takes over a script gate didn't write.
/// Ok carries the edited values a forced swap drops (the op's `drop_edited`).
fn swap_refusal(l: &ScriptMsg, want: &str, desired: Option<&str>, opts: PushOpts) -> Result<Vec<String>, String> {
    // a swap makes a new instance: values a person changed on the old one would go with it
    let drop = edited_keys(l.props.as_ref()).unwrap_or_default();
    if !drop.is_empty() && !opts.force {
        return Err(format!("{} edited in Studio on the {}; a swap to a {want} would drop that (gate push --force drops it)", drop.join(", "), l.class()));
    }
    let same = desired == Some(l.source.as_str());
    match &l.stamp {
        Some(s) if stamp_matches(s, &l.source) || same || opts.force => Ok(drop),
        Some(_) => Err(format!(
            "is a {} in Studio but the project wants a {want}, and it was edited in Studio since gate \
             wrote it; bring the edit into the project and push again (--force replaces it and loses the edit)",
            l.class()
        )),
        None if same || opts.adopt || opts.force => Ok(drop),
        None => Err(format!(
            "is a {} in Studio but the project wants a {want}, and gate didn't write it \
             (gate push --adopt replaces it)",
            l.class()
        )),
    }
}

/// Takes the delete of every script strictly above `path` out of `script_dels`: the thing at
/// `path` stays, so they stay too, each with a refusal.
fn keep_scripts_above(path: &[String], script_dels: &mut BTreeMap<Vec<String>, (u64, Op)>, refused: &mut Vec<Refusal>) {
    let above: Vec<Vec<String>> = script_dels.keys().filter(|k| k.len() < path.len() && path.starts_with(k)).cloned().collect();
    for k in above {
        script_dels.remove(&k);
        refused.push(Refusal {
            path: k.join("."),
            reason: format!("removed from the project but {} under it stays; left in place", path.join(".")), ..Default::default()
        });
    }
}

/// Keys Studio holds differently from what gate last delivered: the ones the plugin reports, and
/// long strings (stamped by hash) whose live text hashes otherwise or wasn't sent. None: no stamp.
fn edited_keys(live: Option<&PropsMsg>) -> Option<Vec<String>> {
    let l = live?;
    let base = props::parse_stamp(&l.stamp).unwrap_or_default();
    let mut out: BTreeSet<String> = l.edited.iter().cloned().collect();
    for (k, b) in &base {
        if b["t"] == "hash" && l.texts.get(k).map(|t| hash(t)).as_deref() != b["v"].as_str() {
            out.insert(k.clone());
        }
    }
    Some(out.into_iter().collect())
}

/// What a key's compare-and-swap expects Studio to hold: the base, or for a long string stamped
/// by hash, the text the plugin reported.
fn expect_of(key: &str, base: &serde_json::Value, live: &PropsMsg) -> serde_json::Value {
    if base["t"] == "hash" {
        serde_json::json!({"t": "str", "v": live.texts.get(key)})
    } else {
        base.clone()
    }
}

/// Whether Studio already holds the tagged `want` for `key`: a long string by its reported
/// text, a string, bool or number by its reported value.
fn studio_holds(key: &str, want: &serde_json::Value, live: &PropsMsg) -> bool {
    let v = &want["v"];
    if want["t"] == "str" {
        if let (Some(w), Some(t)) = (v.as_str(), live.texts.get(key)) {
            return w == t;
        }
    }
    let Some(cur) = live.values.get(key) else { return false };
    match want["t"].as_str() {
        Some("str") => v.as_str().is_some_and(|w| cur.as_str() == Some(w)),
        Some("bool") => v.as_bool().is_some_and(|w| cur.as_bool() == Some(w)),
        Some("int") | Some("num") => {
            let w = v.as_f64().or_else(|| v.as_str().and_then(|s| s.parse::<f64>().ok()));
            w.is_some_and(|w| cur.as_f64() == Some(w))
        }
        _ => false,
    }
}

/// The `props` op for the instance at `path`, None when nothing changes, Err(why) when Studio
/// edited a key the project changed too. `live`: its reported stamp (None for an instance this
/// push creates or swaps, or one that has none).
fn plan_props(path: &[String], want: &DInst, live: Option<&PropsMsg>, opts: PushOpts) -> Result<Option<Op>, String> {
    use serde_json::json;
    let base: Props = match live {
        Some(l) => props::parse_stamp(&l.stamp)
            .ok_or("its GateProps attribute isn't what gate wrote; delete the attribute in Studio, then push again")?,
        None => Props::new(),
    };
    let edited: BTreeSet<String> = edited_keys(live).unwrap_or_default().into_iter().collect();
    let none = PropsMsg::default();
    let l = live.unwrap_or(&none);
    let (mut stamp, mut set, mut unset, mut clash) = (Props::new(), vec![], vec![], vec![]);
    let force = || json!({"t": "any"});
    for (k, v) in &want.props {
        let s = props::stamp_form(v);
        let put = |expect| PropSet { key: k.clone(), value: v.clone(), expect };
        match base.get(k) {
            None => set.push(put(json!({"t": "new"}))),
            Some(b) if props::same(b, &s) => {
                if edited.contains(k) && opts.force {
                    set.push(put(force()));
                } else {
                    // unchanged, or Studio's edit of a value the project didn't change: it stays
                    stamp.insert(k.clone(), b.clone());
                    continue;
                }
            }
            Some(b) if !edited.contains(k) => set.push(put(expect_of(k, b, l))),
            Some(_) if opts.force => set.push(put(force())),
            // edited in Studio to exactly what the project now wants: nothing clashes, nothing
            // to write; the new value becomes the base
            Some(_) if studio_holds(k, v, l) => {}
            Some(_) => {
                clash.push(k.clone());
                continue;
            }
        }
        stamp.insert(k.clone(), s);
    }
    if !clash.is_empty() {
        return Err(format!(
            "{} edited in Studio and changed in the project (gate push --force sets the project's)",
            clash.join(", ")
        ));
    }
    // keys the project dropped: gate's attributes go when Studio still holds gate's value; the
    // rest (properties, tags, edited attributes) only leave the stamp
    for (k, b) in &base {
        if !want.props.contains_key(k) && k.starts_with('@') && !edited.contains(k) {
            unset.push(PropUnset { key: k.clone(), expect: expect_of(k, b, l) });
        }
    }
    let same_stamp = stamp.len() == base.len() && stamp.iter().all(|(k, v)| base.get(k).is_some_and(|b| props::same(b, v)));
    if set.is_empty() && unset.is_empty() && same_stamp {
        return Ok(None);
    }
    Ok(Some(Op::Props {
        path: path.to_vec(),
        class: want.class.clone(),
        set,
        unset,
        stamp: serde_json::to_string(&stamp).expect("tagged values serialize"),
        adopt: opts.adopt || opts.force,
        takeable: false,
    }))
}

/// [`plan_service_props`]' answer: the op, the keys held back, the keys taken over.
type ServicePlan = (Option<Op>, Vec<String>, Vec<String>);

/// [`plan_props`] for a service (owned service values, world design section 7, W6 path A). A
/// service always exists and every property already holds something (the place template's
/// value, a person's), and the plugin can't make a fresh service to read a class default, so a
/// property key gate has no base for yet can't be checked as `new`. It is taken over (`{"t":
/// "any"}`) only with `opts.take_values` (copies; a real place with `gate push --adopt` or
/// `gate land --take-values`); otherwise the key is held back (the second value) and the
/// rest of the service goes on: nothing in a shared place is overwritten unasked, and a project
/// that always named such values (the roblox-ts template's `FilteringEnabled`) still lands. From then on it is per key like any
/// delivered value: an unedited key takes the project's, a Studio edit the project didn't change
/// stays, one it changed too refuses. Attributes and tags without a base keep `new` (an attribute
/// a person set is theirs). Answers the op, the keys held back and the keys taken over.
fn plan_service_props(path: &[String], want: &DInst, live: Option<&PropsMsg>, opts: PushOpts) -> Result<ServicePlan, String> {
    let base = live.and_then(|l| props::parse_stamp(&l.stamp)).unwrap_or_default();
    let fresh = |k: &str| !base.contains_key(k) && is_property_key(k);
    let held: Vec<String> = if opts.take_values || opts.take_service_values { vec![] } else { want.props.keys().filter(|k| fresh(k)).cloned().collect() };
    let mut want = want.clone();
    want.props.retain(|k, _| !held.contains(k));
    let mut op = plan_props(path, &want, live, opts)?;
    let taken = take_new_keys(&mut op);
    set_takeable(&mut op, true);
    Ok((op, held, taken))
}

/// A `$properties` key (not an `@` attribute, not `Tags`).
fn is_property_key(k: &str) -> bool {
    !k.starts_with('@') && k != "Tags"
}

/// Turns every property key of a props op that gate has no base for (`new`) into a take-over
/// (`any`) and returns those keys. Only for instances that may already exist and with
/// `take_values` (the callers decide); attributes and tags keep `new`, keys with a base keep
/// their compare-and-swap.
fn take_new_keys(op: &mut Option<Op>) -> Vec<String> {
    let mut taken = vec![];
    if let Some(Op::Props { set, .. }) = op {
        for s in set.iter_mut().filter(|s| s.expect["t"] == "new" && is_property_key(&s.key)) {
            s.expect = serde_json::json!({"t": "any"});
            taken.push(s.key.clone());
        }
    }
    taken
}

/// Marks a props op [`Op::Props`] `takeable`.
fn set_takeable(op: &mut Option<Op>, yes: bool) {
    if let Some(Op::Props { takeable, .. }) = op {
        *takeable = yes;
    }
}

/// The `taken` line for property keys a push takes over on `what` ([`take_new_keys`]).
fn taken_words(what: &str, keys: &[String]) -> String {
    format!(
        "{what} ($properties {}: gate never set {} here; the project's value replaces whatever the place holds there, if it has the instance)",
        keys.join(", "),
        if keys.len() == 1 { "it" } else { "them" }
    )
}

/// The `skipped` line for property keys [`plan_service_props`] held back on `what` (a service's
/// name, or a singleton's dotted path).
fn held_words(what: &str, held: &[String]) -> String {
    format!(
        "{what} ($properties {}: gate never set {} here, so this place's own value stays. Check it in Studio and ask the person; with their yes, gate push --adopt (a land: gate land --again --take-values) takes it over)",
        held.join(", "),
        if held.len() == 1 { "it" } else { "them" }
    )
}

/// Instances below a service that always exist, like a service: Studio makes them with the place
/// and `Instance.new` can't make another, so the plugin has no fresh one to read a property's
/// default from, and a key gate has no base for there can't be checked as `new` (it would always
/// refuse as "already set"). Their `$properties` go per key like a service's
/// ([`plan_service_props`]): taken over with `take_values`, otherwise held back and listed
/// under `skipped`. Only `Workspace.Terrain`: `Workspace.Camera` is the edit camera, not a value
/// a project owns.
const SINGLETONS: &[(&str, &str)] = &[("Workspace.Terrain", "Terrain")];

/// Whether the project instance at `path` of `class` is one of the [`SINGLETONS`].
fn singleton(path: &[String], class: &str) -> bool {
    SINGLETONS.iter().any(|(p, c)| *c == class && p.split('.').eq(path.iter().map(String::as_str)))
}

fn names(s: &ScriptMsg) -> Vec<String> {
    s.chain.iter().map(|l| l.name.clone()).collect()
}

/// The plan for one push. `live` is the mirror's view of the place.
pub fn plan(desired: &Desired, live: &Place, objects: &Objects, opts: PushOpts) -> PlanOut {
    plan_with(desired, live, objects, opts, None, &ModelReads::new())
}

/// The plan for one push; `prov` (a `gate land` only) stamps what it writes and keeps it off
/// scripts other lands wrote from history it lacks; `reads` are the live models serve read for
/// it ([`model_reads`]).
pub fn plan_with(desired: &Desired, live: &Place, objects: &Objects, opts: PushOpts, prov: Option<&Provenance>, reads: &ModelReads) -> PlanOut {
    let mut out = PlanOut { model_reads: reads.len(), ..Default::default() };
    let rel = |f: &Path| f.strip_prefix(&desired.root).unwrap_or(f).to_string_lossy().replace('\\', "/");
    let land = prov.map(|p| p.stamp.clone());
    let foreign = |l: &ScriptMsg| prov.and_then(|p| p.blocks(l)).map(|why| format!("{why}; landing would revert it"));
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
    // reported folders by path; prefer a delivered model, then gate's, when names repeat
    let mut folders: HashMap<Vec<String>, &FolderMsg> = HashMap::new();
    let rank = |f: &FolderMsg| (f.model.is_some(), f.gate);
    for f in live.folders.values() {
        let p = f.path();
        for i in 1..=p.len() {
            known.insert(p[..i].to_vec());
        }
        if folders.get(&p).is_none_or(|old| rank(old) < rank(f)) {
            folders.insert(p, f);
        }
    }
    // delivered models (opaque: nothing is planned into one) by path
    let models_live = live_models(live);
    // where gate may delete what the project no longer has: only inside a `$path` (as in 0.5.0).
    // What a previous land delivered outside one and the project dropped is reported (kept),
    // never deleted: telling gate's own instances from ones gate 0.5.0 adopted needs a creation
    // mark first (0.6.1).
    let prev_roots: &[Vec<String>] = prov.map_or(&[], |p| &p.prev_roots);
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
        // at or inside a model gate delivered: never written into or over (design 4.5)
        if let Some(at) = (1..=path.len()).map(|n| &path[..n]).find(|a| models_live.contains_key(*a)) {
            if at.len() < path.len() || want.model.is_none() {
                let p = at.join(".");
                let then = format!("Push once without anything at {p} (gate deletes the model if nobody edited it), then add it; or, with the person's yes, delete the model in Studio");
                let reason = if at.len() == path.len() {
                    format!("is at {p}, where Studio has the model gate delivered from a file; the project now wants a {} there. {then}", want.class)
                } else {
                    format!("is inside {p}, where Studio has the model gate delivered from a file; nothing is written into a model. {then}")
                };
                out.refused.push(Refusal { path: dotted, reason, ..Default::default() });
                continue;
            }
        }
        if want.model.is_some() {
            let file = want.file.as_deref().map(rel).unwrap_or_default();
            let reported = models_live.get(path).and_then(|f| f.model.as_deref());
            let container = folders.get(path).copied();
            let inside = |q: &Vec<String>| q.len() > path.len() && q.starts_with(path);
            let below = by_path
                .iter()
                .filter(|(q, s)| s.stamp.is_some() && inside(q))
                .map(|(q, _)| q)
                .chain(folders.keys().filter(|q| inside(q)))
                .min()
                .map(|q| q.join("."));
            match plan_model(path, want, &file, by_path.get(path).copied(), container, reported, below.as_deref(), reads, opts) {
                Ok(Some(op)) => {
                    out.op_files.insert(path.clone(), file);
                    puts.push(op);
                }
                Ok(None) => out.unchanged += 1,
                Err(why) => {
                    out.refused.push(Refusal { path: dotted, reason: why.clone(), ..Default::default() });
                    blocked.push((path.clone(), why));
                }
            }
            continue;
        }
        let Some(source) = &want.source else {
            if let Some(l) = by_path.get(path) {
                // An index file went (init.luau, index.ts): the script becomes a Folder, its
                // children moved into it, when gate wrote it and nobody edited it since.
                let refusal = if want.class != "Folder" {
                    Err(format!("is a {} script in Studio but the project wants a {}", l.class(), want.class))
                } else if let Some(why) = foreign(l) {
                    out.provenance += 1;
                    Err(why)
                } else {
                    swap_refusal(l, &want.class, None, opts)
                };
                match refusal {
                    Ok(drop_edited) => out.ops.push(Op::Swap {
                        path: path.clone(),
                        from: l.class().to_string(),
                        class: want.class.clone(),
                        source: None,
                        stamp: None,
                        expect: Some(l.source.clone()),
                        drop_edited,
                        land: None,
                    }),
                    Err(why) => {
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
            && folders.get(path).is_some_and(|f| {
                f.gate && f.class() == "Folder" && !f.extras && edited_keys(f.props.as_ref()).is_none_or(|k| k.is_empty() || opts.force)
            });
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
            land: land.clone(),
        };
        if swap_folder {
            puts.push(Op::Swap {
                path: path.clone(),
                from: "Folder".into(),
                class: want.class.clone(),
                source: Some(source.clone()),
                stamp: Some(stamp.clone()),
                expect: None,
                drop_edited: folders.get(path).and_then(|f| edited_keys(f.props.as_ref())).unwrap_or_default(),
                land: land.clone(),
            });
            continue;
        }
        let Some(l) = by_path.get(path) else {
            puts.push(put(source.clone(), None));
            continue;
        };
        // Layer 3: another land wrote it from history this land lacks. Studio holding another
        // text: refused, whatever its stamp says. The same text: restamped as this land's (same
        // text, new stamps), so a later change to it isn't refused for that land.
        if let Some(why) = foreign(l) {
            if l.source != *source {
                out.provenance += 1;
                out.refused.push(Refusal { path: dotted, reason: why, ..Default::default() });
                continue;
            }
            if l.class() == want.class {
                puts.push(put(source.clone(), Some(l.source.clone())));
                continue;
            }
        }
        if l.class() != want.class {
            // Script <-> LocalScript <-> ModuleScript (foo.server.ts became foo.client.ts, say):
            // a new script of the new class takes the old one's place and children.
            match swap_refusal(l, &want.class, Some(source), opts) {
                Ok(drop_edited) => puts.push(Op::Swap {
                    path: path.clone(),
                    from: l.class().to_string(),
                    class: want.class.clone(),
                    source: Some(source.clone()),
                    stamp: Some(stamp.clone()),
                    expect: Some(l.source.clone()),
                    drop_edited,
                    land: land.clone(),
                }),
                Err(why) => out.refused.push(Refusal { path: dotted, reason: why, ..Default::default() }),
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
                                more_conflicts: c.more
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

    // properties, attributes and tags: after every create and swap, before the deletes
    let refused_now: HashSet<String> = out.refused.iter().map(|r| r.path.clone()).collect();
    let fresh: HashSet<&Vec<String>> = puts
        .iter()
        .chain(out.ops.iter())
        .filter_map(|op| match op {
            Op::Put { expect: None, path, .. } | Op::Swap { path, .. } => Some(path),
            _ => None,
        })
        .collect();
    let mut prop_ops = vec![];
    // service (and singleton) property keys held back: listed under `skipped`
    let mut held_back: Vec<String> = vec![];
    for (path, want) in &desired.insts {
        let dotted = path.join(".");
        if refused_now.contains(&dotted) {
            continue;
        }
        if want.model.is_some() {
            continue;
        }
        let live = if fresh.contains(path) {
            None
        } else {
            // Studio's instance there, when it has the class the project wants (another class
            // is refused above, or left alone)
            let class = by_path
                .get(path)
                .map(|s| s.class())
                .or_else(|| folders.get(path).map(|f| f.class()))
                .or_else(|| chain_class.get(path).copied());
            if class.is_some_and(|c| c != want.class) {
                continue;
            }
            by_path.get(path).and_then(|s| s.props.as_ref()).or_else(|| folders.get(path).and_then(|f| f.props.as_ref()))
        };
        if !want.props.is_empty() || live.is_some() {
            let planned = if singleton(path, &want.class) {
                plan_service_props(path, want, live, opts).map(|(op, held, taken)| {
                    if !held.is_empty() {
                        held_back.push(held_words(&dotted, &held));
                    }
                    if !taken.is_empty() {
                        out.taken.push(taken_words(&dotted, &taken));
                    }
                    op
                })
            } else {
                // `take_values`: a property key gate has no base for on an instance this push
                // doesn't create (one the place template made: Lighting.Atmosphere) takes over
                // Studio's value; a script's (its text, its values) and a file's (a `.txt`
                // StringValue's text, a csv table's values: data files keep --adopt) keep the
                // normal rules
                let takeable = !fresh.contains(path) && !crate::world::cli::SCRIPT_CLASSES.contains(&want.class.as_str()) && want.file.is_none();
                plan_props(path, want, live, opts).map(|mut op| {
                    set_takeable(&mut op, takeable);
                    if opts.take_values && takeable {
                        let taken = take_new_keys(&mut op);
                        if !taken.is_empty() {
                            out.taken.push(taken_words(&dotted, &taken));
                        }
                    }
                    op
                })
            };
            match planned {
                Ok(Some(op)) => prop_ops.push(op),
                Ok(None) => {}
                Err(why) => {
                    out.refused.push(Refusal { path: dotted, reason: why, ..Default::default() });
                    continue;
                }
            }
        }
        // a csv's entries, with the props ops (after the dir that makes the table)
        if want.table.is_some() {
            let made = out.ops.iter().any(|o| matches!(o, Op::Dir { path: p, .. } if p == path));
            let class = folders.get(path).map(|f| f.class()).or_else(|| chain_class.get(path).copied());
            if !made && class.is_some_and(|c| c != want.class) {
                continue; // another class is there: refused above, or left alone
            }
            let reported = folders.get(path).and_then(|f| f.table.as_ref());
            match plan_table(path, want, reported, made, opts) {
                Ok(Some(op)) => {
                    out.op_files.insert(path.clone(), want.file.as_deref().map(rel).unwrap_or_default());
                    prop_ops.push(op);
                }
                Ok(None) => {}
                Err(why) => out.refused.push(Refusal { path: dotted, reason: why, ..Default::default() }),
            }
        }
    }

    // owned service values (plugin feature `serviceProps`): one props op on the service itself
    for (name, want) in &desired.services {
        let path = vec![name.clone()];
        let reported = live.services.get(name);
        if let Some(r) = reported.filter(|r| !r.class.is_empty() && r.class != want.class) {
            out.refused.push(Refusal { path: name.clone(), reason: format!("is a {} in Studio but the project says {}", r.class, want.class), ..Default::default() });
            continue;
        }
        match plan_service_props(&path, want, reported.and_then(|r| r.props.as_ref()), opts) {
            Ok((op, held, taken)) => {
                prop_ops.extend(op);
                if !held.is_empty() {
                    held_back.push(held_words(name, &held));
                }
                if !taken.is_empty() {
                    out.taken.push(taken_words(name, &taken));
                }
            }
            Err(why) => out.refused.push(Refusal { path: name.clone(), reason: why, ..Default::default() }),
        }
    }
    // a service carrying GateProps whose values the project dropped: still named, gate takes
    // its own attributes and the stamp off (properties keep their values, as for any instance);
    // not named at all (another project's, or the node went), it's left alone and said so
    for (name, r) in live.services.iter().filter(|(n, _)| !desired.services.contains_key(*n)) {
        if !desired.service_nodes.contains(name) {
            out.kept.push(Refusal {
                path: name.clone(),
                reason: format!(
                    "carries GateProps but the project doesn't name {name}; gate leaves its values and stamp. Name it in the project (\"{name}\": {{\"$className\": \"{}\"}}) and push to have gate take its attributes and stamp off, or ask the person to delete the GateProps attribute in Studio",
                    if r.class.is_empty() { name.as_str() } else { r.class.as_str() }
                ),
                ..Default::default()
            });
            continue;
        }
        let want = DInst { class: if r.class.is_empty() { name.clone() } else { r.class.clone() }, ..Default::default() };
        match plan_service_props(std::slice::from_ref(name), &want, r.props.as_ref(), opts) {
            Ok((op, _, _)) => prop_ops.extend(op),
            Err(why) => out.refused.push(Refusal { path: name.clone(), reason: why, ..Default::default() }),
        }
    }

    // two project files wanting one path: the loser isn't written
    out.refused.extend(clash_refusals(&desired.clashes));
    // everything refused so far is a write the push wanted (a land refuses whole on it);
    // deletions that can't happen go to `kept` from here on
    out.blocking = out.refused.len();

    // deletions: only stamped scripts inside a $path mount that the project no longer has
    let mut dels = vec![];
    // the scripts this push deletes: path -> (id, Del op)
    let mut script_dels: BTreeMap<Vec<String>, (u64, Op)> = BTreeMap::new();
    for (path, l) in &by_path {
        if desired.insts.contains_key(path) || !in_mount(path) {
            continue;
        }
        let Some(s) = &l.stamp else { continue };
        if let Some(why) = foreign(l) {
            out.provenance += 1;
            out.refused.push(Refusal { path: path.join("."), reason: format!("removed from the project, but {why}; left in place"), ..Default::default() });
            continue;
        }
        let edited = edited_keys(l.props.as_ref()).unwrap_or_default();
        if !edited.is_empty() && !opts.force {
            out.kept.push(Refusal {
                path: path.join("."),
                reason: format!("removed from the project but {} edited in Studio; left in place (gate push --force deletes it)", edited.join(", ")), ..Default::default()
            });
        } else if stamp_matches(s, &l.source) || opts.force {
            script_dels.insert(path.clone(), (l.id, Op::Del { path: path.clone(), expect: l.source.clone(), drop_edited: edited }));
        } else {
            out.kept.push(Refusal {
                path: path.join("."),
                reason: "removed from the project but edited in Studio; left in place".into(),
                ..Default::default()
            });
        }
    }
    // A script goes only with everything under it: a script that stays (refused, or not
    // gate's) keeps every script above it.
    let going: HashSet<u64> = script_dels.values().map(|(g, _)| *g).collect();
    for l in live.scripts.values() {
        if !going.contains(&l.id) {
            keep_scripts_above(&names(l), &mut script_dels, &mut out.kept);
        }
    }

    // folders gate created that the project no longer has: deepest first, so a folder goes
    // only when everything in it goes too (its scripts deleted above, its folders here). A
    // container that stays (any reported one not going) keeps every script above it, before
    // anything shallower is looked at.
    let mut by_depth: Vec<&FolderMsg> = live.folders.values().collect();
    by_depth.sort_by(|a, b| b.chain.len().cmp(&a.chain.len()).then(a.id.cmp(&b.id)));
    let mut gone: HashSet<u64> = HashSet::new();
    // delivered models the project dropped (inside a $path): one goes when nobody edited it, so
    // its folder can go in the same push; one that stays keeps what is above it (below)
    for (p, f) in &models_live {
        if desired.insts.contains_key(p) || !in_mount(p) || folders.get(p).map(|r| r.id) != Some(f.id) {
            continue;
        }
        let Some(st) = f.model.as_deref().and_then(models::parse_stamp) else {
            out.kept.push(Refusal {
                path: p.join("."),
                reason: "removed from the project but edited in Studio; left in place (if the edit isn't wanted, delete it in Studio, asking the person first)".into(),
                ..Default::default()
            });
            continue;
        };
        let read = reads.get(p);
        let reason = match read {
            None => Some(format!("removed from the project, but {}", unread("Studio didn't answer gate's read"))),
            Some(r) if r.error.is_some() || !r.found => Some(format!("removed from the project, but {}", unread(r.error.as_deref().unwrap_or("it wasn't there when gate looked")))),
            Some(r) => match &r.fp {
                Err(e) => Some(format!("removed from the project, but {}", unread(e))),
                Ok(fp) if st.fp.is_empty() || *fp != st.fp => {
                    Some("removed from the project but edited in Studio; left in place (if the edit isn't wanted, delete it in Studio, asking the person first)".into())
                }
                Ok(_) => None,
            },
        };
        match (reason, read) {
            (None, Some(r)) => {
                gone.insert(f.id);
                dels.push(Op::ModelDel { path: p.clone(), blob: st.blob.clone(), expect: serde_json::json!({"fp": r.fnv}) });
            }
            (why, _) => out.kept.push(Refusal { path: p.join("."), reason: why.unwrap_or_default(), ..Default::default() }),
        }
    }
    for f in by_depth {
        let p = f.path();
        if f.model.is_some() && gone.contains(&f.id) {
            continue;
        }
        let goes = 'goes: {
            if !f.gate || desired.insts.contains_key(&p) || !in_mount(&p) || (p.last().map(String::as_str) == Some(f.class()) && ROBLOX_MADE.contains(&f.class())) {
                break 'goes false;
            }
            // a same-named sibling: the plugin resolves the path to the one reported here
            if folders.get(&p).map(|r| r.id) != Some(f.id) {
                break 'goes false;
            }
            if f.foreign {
                out.kept.push(Refusal {
                    path: p.join("."),
                    reason: "removed from the project but holds or carries things gate didn't write; left in place".into(), ..Default::default()
                });
                break 'goes false;
            }
            let under = |q: &[String]| q.len() > p.len() && q.starts_with(&p);
            // Scripts or folders that stay keep it. Those are reported where they stand (refused
            // scripts) or are someone else's, so the folder itself isn't reported.
            let going: HashSet<u64> = script_dels.values().map(|(g, _)| *g).collect();
            let stays = live.scripts.values().any(|s| !going.contains(&s.id) && under(&names(s)))
                || live.folders.values().any(|g| !gone.contains(&g.id) && under(&g.path()));
            if stays {
                break 'goes false;
            }
            if let Some(keys) = edited_keys(f.props.as_ref()).filter(|k| !k.is_empty()) {
                out.kept.push(Refusal {
                    path: p.join("."),
                    reason: format!("removed from the project but {} edited in Studio; left in place", keys.join(", ")), ..Default::default()
                });
                break 'goes false;
            }
            if f.unstamped_entries {
                out.kept.push(Refusal {
                    path: p.join("."),
                    reason: "removed from the project but holds entries gate didn't set; left in place (if they aren't wanted, delete it in Studio, asking the person first)".into(),
                    ..Default::default()
                });
                break 'goes false;
            }
            if f.table.as_ref().is_some_and(|t| t.edited || models::parse_stamp(&t.stamp).is_none()) {
                out.kept.push(Refusal {
                    path: p.join("."),
                    reason: "removed from the project but its entries were edited in Studio; left in place (if the edit isn't wanted, delete it in Studio, asking the person first)".into(),
                    ..Default::default()
                });
                break 'goes false;
            }
            true
        };
        if goes {
            gone.insert(f.id);
            dels.push(Op::Rmdir { path: p, class: f.class().to_string() });
        } else {
            keep_scripts_above(&p, &mut script_dels, &mut out.kept);
        }
    }
    dels.extend(script_dels.into_values().map(|(_, op)| op));

    // A dropped thing goes whole or not at all (Stephen, 12-05): while anything under it stays
    // (left in place, edited, a person's own, not gate's), nothing else under it is deleted
    // either. Its "group" is its shallowest dropped ancestor (deletable zone, not in the project).
    let group_of = |path: &[String]| -> Vec<String> {
        (1..=path.len())
            .map(|i| path[..i].to_vec())
            .find(|a| in_mount(a) && !desired.insts.contains_key(a))
            .unwrap_or_else(|| path.to_vec())
    };
    let going: HashSet<Vec<String>> = dels.iter().map(|op| op.path().to_vec()).collect();
    // per group, the deepest thing that stays (the real reason; its folders stay for it)
    let mut staying: BTreeMap<Vec<String>, Vec<String>> = BTreeMap::new();
    for p in live.scripts.values().map(names).chain(live.folders.values().map(|f| f.path())) {
        if in_mount(&p) && !desired.insts.contains_key(&p) && !going.contains(&p) {
            let e = staying.entry(group_of(&p)).or_default();
            if p.len() > e.len() || (p.len() == e.len() && p < *e) {
                *e = p;
            }
        }
    }
    dels.retain(|op| {
        let p = op.path();
        match staying.iter().find(|(g, _)| p.starts_with(g)) {
            Some((_, stays)) => {
                out.kept.push(Refusal {
                    path: p.join("."),
                    reason: format!("removed from the project, but kept with {}, which stays; a dropped folder goes whole or not at all", stays.join(".")),
                    ..Default::default()
                });
                false
            }
            None => true,
        }
    });

    // What earlier lands delivered outside every current $path and the project dropped: a
    // dropped root, or a former $path that is a plain node now. Gate's own things still there
    // (stamped scripts, gate-made folders and values; never a Roblox-made container, never a
    // person's instance gate only set values on) are listed under kept for a person to delete,
    // and their zone stays pending in the land record until none is left.
    let prev_mounts: &[Vec<String>] = prov.map_or(&[], |p| &p.prev_mounts);
    let zones: Vec<&Vec<String>> = prev_roots
        .iter()
        .filter(|r| !in_mount(r) && (!desired.insts.contains_key(*r) || (prev_mounts.contains(*r) && !desired.mounts.contains(*r))))
        .collect();
    let gates: Vec<Vec<String>> = live
        .scripts
        .values()
        .filter(|s| s.stamp.is_some())
        .map(names)
        .chain(
            live.folders
                .values()
                .filter(|f| f.model.is_some() || (f.gate && !(f.path().last().map(String::as_str) == Some(f.class()) && ROBLOX_MADE.contains(&f.class()))))
                .map(|f| f.path()),
        )
        .filter(|p| !desired.insts.contains_key(p) && !in_mount(p) && zones.iter().any(|z| p.starts_with(z)))
        .collect();
    out.pending_roots = zones.iter().filter(|z| gates.iter().any(|g| g.starts_with(z))).map(|z| (*z).clone()).collect();
    let mut named: BTreeSet<Vec<String>> = BTreeSet::new();
    for g in &gates {
        // the shallowest of gate's own only
        if !gates.iter().any(|a| a.len() < g.len() && g.starts_with(a)) {
            named.insert(g.clone());
        }
    }
    for g in named {
        out.kept.push(Refusal {
            path: g.join("."),
            reason: "removed from the project; gate deletes only inside a $path, so delete it in Studio (ask the person first)".into(),
            ..Default::default()
        });
    }

    // containers first (shallow to deep), then scripts (shallow to deep), deletions deepest first
    let depth = |op: &Op| op.path().len();
    let key = |op: &Op| op.path().to_vec();
    // a container and a script both live in one shallow-to-deep order, since a script with
    // children (init) must exist before its children
    let mut creates: Vec<Op> = out.ops.drain(..).chain(puts).collect();
    creates.sort_by(|a, b| depth(a).cmp(&depth(b)).then(key(a).cmp(&key(b))));
    dels.sort_by(|a, b| depth(b).cmp(&depth(a)).then(key(a).cmp(&key(b))));
    out.ops = creates.into_iter().chain(prop_ops).chain(dels).collect();
    // each model op names its file in the push job by key
    let mut n = 0;
    for op in &mut out.ops {
        if let Op::Model { path, key, .. } = op {
            *key = format!("m{n}");
            n += 1;
            if let Some(m) = desired.insts.get(path).and_then(|i| i.model.as_ref()) {
                out.files.insert(key.clone(), m.bytes.clone());
            }
        }
    }
    // files in node_modules (READMEs, typings, licences) aren't worth listing
    out.skipped = desired
        .skipped
        .iter()
        .filter(|f| !f.components().any(|c| c.as_os_str() == "node_modules"))
        .map(|f| f.strip_prefix(&desired.root).unwrap_or(f).to_string_lossy().replace('\\', "/"))
        .chain(held_back)
        .collect();
    out.refused.sort_by(|a, b| a.path.cmp(&b.path));
    out.kept.sort_by(|a, b| a.path.cmp(&b.path));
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
                DInst { class: class.to_string(), source: src.map(String::from), ..Default::default() },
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
                .upsert(ScriptMsg { id: *id, chain, run_context: None, stamp: stamp.clone(), land: None, source: src.to_string(), props: None })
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
                    Op::Props { .. } => "props",
                    Op::Model { .. } => "model",
                    Op::ModelDel { .. } => "modelDel",
                    Op::Table { .. } => "table",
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
            place.upsert_folder(FolderMsg { id: *id, chain, gate: *gate, foreign: *foreign, extras: *extras, props: None, model: None, table: None, unstamped_entries: false }).unwrap();
        }
        place
    }

    fn v(x: &str) -> Vec<String> {
        x.split('.').map(String::from).collect()
    }

    /// A desired instance with properties: (key, tagged value).
    fn with_props(d: &mut Desired, path: &str, class: &str, props: &[(&str, serde_json::Value)]) {
        let i = d.insts.entry(v(path)).or_insert_with(|| DInst { class: class.into(), ..Default::default() });
        i.class = class.into();
        for (k, tv) in props {
            i.props.insert(k.to_string(), tv.clone());
        }
    }

    fn stamped(place: &mut Place, id: u64, class: &str, stamp: &Props, edited: &[&str], texts: &[(&str, &str)]) {
        let f = place.folders.get_mut(&id).unwrap();
        f.chain.last_mut().unwrap().class = class.into();
        f.props = Some(PropsMsg {
            stamp: serde_json::to_string(stamp).unwrap(),
            edited: edited.iter().map(|s| s.to_string()).collect(),
            texts: texts.iter().map(|(k, t)| (k.to_string(), t.to_string())).collect(),
            ..Default::default()
        });
    }

    fn props_op(p: &PlanOut) -> (&Vec<PropSet>, &Vec<PropUnset>, Props) {
        let op = p.ops.iter().find(|o| matches!(o, Op::Props { .. })).expect("a props op");
        let Op::Props { set, unset, stamp, .. } = op else { unreachable!() };
        (set, unset, serde_json::from_str(stamp).unwrap())
    }

    fn s(x: &str) -> serde_json::Value {
        serde_json::json!({"t": "str", "v": x})
    }

    fn n(x: f64) -> serde_json::Value {
        serde_json::json!({"t": "num", "v": x})
    }

    /// The project owning Lighting's `props`.
    fn lighting(d: &mut Desired, props: &[(&str, serde_json::Value)]) {
        d.service_nodes.insert("Lighting".into());
        let l = d.services.entry("Lighting".into()).or_insert_with(|| DInst { class: "Lighting".into(), ..Default::default() });
        for (k, tv) in props {
            l.props.insert(k.to_string(), tv.clone());
        }
    }

    /// Studio's report of Lighting carrying `stamp`, `edited` keys holding `values`.
    fn lighting_live(stamp: &Props, edited: &[(&str, serde_json::Value)]) -> Place {
        let mut l = Place::default();
        l.upsert_service(crate::layout::ServiceMsg {
            name: "Lighting".into(),
            class: "Lighting".into(),
            props: Some(PropsMsg {
                stamp: serde_json::to_string(stamp).unwrap(),
                edited: edited.iter().map(|(k, _)| k.to_string()).collect(),
                values: edited.iter().map(|(k, v)| (k.to_string(), v.clone())).collect(),
                ..Default::default()
            }),
        });
        l
    }

    #[test]
    fn service_props_take_named_keys_then_merge_per_key() {
        let o = objects();
        // first push: no stamp on Lighting. A real place without --adopt leaves the property
        // key gate has no base for alone (the place holds its own value there), naming it; the
        // attribute, checked as `new`, goes
        let mut d = desired(&[]);
        lighting(&mut d, &[("ClockTime", n(12.0)), ("@Mood", s("dusk"))]);
        let p = plan(&d, &Place::default(), &o, PushOpts::default());
        assert!(p.refused.is_empty(), "{:?}", p.refused);
        let (set, _, stamp) = props_op(&p);
        assert_eq!(set.iter().map(|s| s.key.as_str()).collect::<Vec<_>>(), vec!["@Mood"]);
        assert!(!stamp.contains_key("ClockTime"), "a key held back isn't gate's: {stamp:?}");
        assert!(p.skipped[0].starts_with("Lighting ($properties ClockTime: gate never set it here") && p.skipped[0].contains("--take-values"), "{:?}", p.skipped);
        // taken over (a copy, --adopt, --take-values): every property of a service
        // already holds something; an attribute keeps `new`
        let take = PushOpts { take_values: true, ..Default::default() };
        let p = plan(&d, &Place::default(), &o, take);
        assert_eq!(kinds(&p), vec!["props Lighting"]);
        let (set, unset, stamp) = props_op(&p);
        let expect = |k: &str| set.iter().find(|x| x.key == k).unwrap().expect.clone();
        assert_eq!(expect("ClockTime"), serde_json::json!({"t": "any"}));
        assert_eq!(expect("@Mood"), serde_json::json!({"t": "new"}));
        assert!(unset.is_empty());
        assert_eq!(stamp["ClockTime"], n(12.0));
        assert!(matches!(&p.ops[0], Op::Props { class, path, adopt: false, .. } if class == "Lighting" && path == &v("Lighting")));
        // a 1.9.0 `--take-service-values` (services only) takes a service's keys the same way
        let services = PushOpts { take_service_values: true, ..Default::default() };
        assert_eq!(props_op(&plan(&d, &Place::default(), &o, services)).0, set);

        // stamped and unedited: nothing to do
        let base: Props = [("ClockTime".to_string(), n(12.0)), ("@Mood".to_string(), s("dusk"))].into();
        let p = plan(&d, &lighting_live(&base, &[]), &o, PushOpts::default());
        assert!(p.ops.is_empty() && p.refused.is_empty(), "{:?}", p.ops);

        // the project changes ClockTime, Studio didn't: compare-and-swap against gate's 12
        let mut d2 = desired(&[]);
        lighting(&mut d2, &[("ClockTime", n(18.0)), ("@Mood", s("dusk"))]);
        let p = plan(&d2, &lighting_live(&base, &[]), &o, PushOpts::default());
        let (set, _, _) = props_op(&p);
        assert_eq!(set.len(), 1);
        assert_eq!((set[0].key.as_str(), &set[0].expect), ("ClockTime", &n(12.0)));

        // a person changed it in Studio and the project didn't: their value stays
        let p = plan(&d, &lighting_live(&base, &[("ClockTime", serde_json::json!(9.0))]), &o, PushOpts::default());
        assert!(p.ops.is_empty() && p.refused.is_empty(), "{:?} {:?}", p.ops, p.refused);
        // both changed it: Lighting is refused, nothing written; --force sets the project's
        let p = plan(&d2, &lighting_live(&base, &[("ClockTime", serde_json::json!(9.0))]), &o, PushOpts::default());
        assert!(p.ops.is_empty(), "{:?}", p.ops);
        assert_eq!(p.refused[0].path, "Lighting");
        assert!(p.refused[0].reason.contains("ClockTime edited in Studio and changed in the project"), "{}", p.refused[0].reason);
        let p = plan(&d2, &lighting_live(&base, &[("ClockTime", serde_json::json!(9.0))]), &o, PushOpts { force: true, adopt: false, ..Default::default() });
        let (set, _, _) = props_op(&p);
        assert_eq!(set[0].expect, serde_json::json!({"t": "any"}));
        // a key added later, on a stamped service, is held back the same way until taken over
        let mut d4 = desired(&[]);
        lighting(&mut d4, &[("ClockTime", n(12.0)), ("@Mood", s("dusk")), ("FogEnd", n(500.0))]);
        let p = plan(&d4, &lighting_live(&base, &[]), &o, PushOpts::default());
        assert!(p.ops.is_empty() && p.refused.is_empty() && p.skipped[0].starts_with("Lighting ($properties FogEnd: "), "{:?} {:?} {:?}", p.ops, p.refused, p.skipped);
        let p = plan(&d4, &lighting_live(&base, &[]), &o, take);
        let (set, _, _) = props_op(&p);
        assert_eq!((set.len(), set[0].key.as_str(), &set[0].expect), (1, "FogEnd", &serde_json::json!({"t": "any"})));

        // a key the project drops: a property only leaves the stamp, gate's attribute goes
        let mut d3 = desired(&[]);
        lighting(&mut d3, &[("ClockTime", n(12.0))]);
        let p = plan(&d3, &lighting_live(&base, &[]), &o, PushOpts::default());
        let (set, unset, stamp) = props_op(&p);
        assert!(set.is_empty());
        assert_eq!(unset[0].key, "@Mood");
        assert_eq!(stamp.keys().collect::<Vec<_>>(), vec!["ClockTime"]);
        // Studio reports another class under that name: refused, nothing planned
        let mut l = Place::default();
        l.upsert_service(crate::layout::ServiceMsg { name: "Lighting".into(), class: "Folder".into(), props: Some(PropsMsg { stamp: "{}".into(), ..Default::default() }) });
        let p = plan(&d, &l, &o, PushOpts::default());
        assert!(p.ops.is_empty() && p.refused[0].reason.contains("is a Folder in Studio but the project says Lighting"), "{:?}", p.refused);
    }

    #[test]
    fn service_values_dropped_take_the_stamp_off_only_while_named() {
        let o = objects();
        let base: Props = [("ClockTime".to_string(), n(12.0)), ("@Mood".to_string(), s("dusk")), ("@Fog".to_string(), s("thin"))].into();
        // the project still names Lighting but gives it no values: gate's unedited attribute
        // goes, the person's edit of @Fog stays, the property keeps its value, the stamp empties
        let mut d = desired(&[]);
        d.service_nodes.insert("Lighting".into());
        let p = plan(&d, &lighting_live(&base, &[("@Fog", s("thick"))]), &o, PushOpts::default());
        assert!(p.refused.is_empty(), "{:?}", p.refused);
        assert_eq!(kinds(&p), vec!["props Lighting"]);
        let (set, unset, stamp) = props_op(&p);
        assert!(set.is_empty());
        assert_eq!(unset.iter().map(|u| u.key.as_str()).collect::<Vec<_>>(), vec!["@Mood"]);
        assert!(stamp.is_empty(), "{stamp:?}");
        // once the stamp is gone the plugin stops reporting Lighting: nothing more to do
        assert!(plan(&d, &Place::default(), &o, PushOpts::default()).ops.is_empty());
        // the project doesn't name Lighting at all: left alone, and said so
        let p = plan(&desired(&[]), &lighting_live(&base, &[]), &o, PushOpts::default());
        assert!(p.ops.is_empty() && p.refused.is_empty(), "{:?} {:?}", p.ops, p.refused);
        assert_eq!(p.kept[0].path, "Lighting");
        assert!(p.kept[0].reason.starts_with("carries GateProps but the project doesn't name Lighting"), "{}", p.kept[0].reason);
    }

    #[test]
    fn new_instance_gets_its_properties_after_it_is_made() {
        let o = objects();
        let mut d = desired(&[("ReplicatedStorage.TS", "Folder", None)]);
        with_props(&mut d, "ReplicatedStorage.TS.Note", "StringValue", &[("Value", s("hi")), ("@Kind", s("note"))]);
        let p = plan(&d, &Place::default(), &o, PushOpts::default());
        assert_eq!(kinds(&p), vec!["dir ReplicatedStorage.TS", "dir ReplicatedStorage.TS.Note", "props ReplicatedStorage.TS.Note"]);
        let (set, unset, stamp) = props_op(&p);
        assert!(set.iter().all(|x| x.expect == serde_json::json!({"t": "new"})), "{set:?}");
        assert!(unset.is_empty());
        assert_eq!(stamp["Value"], s("hi"));
        assert!(matches!(&p.ops[2], Op::Props { class, adopt: false, .. } if class == "StringValue"));
    }

    /// Workspace.Terrain always exists like a service (and the plugin can't make a fresh one for a
    /// default), so a `$properties` key gate has no base for there is held back in a real place
    /// and taken over with `take_values`, never planned as `new` (which always refused).
    #[test]
    fn terrain_props_are_held_or_taken_like_a_services() {
        let o = objects();
        let c3 = |r: f64, g: f64, b: f64| serde_json::json!({"t": "C3", "v": [r, g, b]});
        let mut d = desired(&[]);
        with_props(&mut d, "Workspace.Terrain", "Terrain", &[("WaterColor", c3(0.047, 0.329, 0.361)), ("WaterWaveSize", n(0.15)), ("@Sea", s("calm"))]);
        let live = |stamp: Option<&Props>| {
            // as the plugin reports it: a folder that isn't gate's (no GateFolder), carrying GateProps
            let mut l = with_folders(Place::default(), &[(2, "Workspace.Terrain", false, false)]);
            match stamp {
                Some(b) => stamped(&mut l, 2, "Terrain", b, &[], &[]),
                None => l.folders.get_mut(&2).unwrap().chain.last_mut().unwrap().class = "Terrain".into(),
            }
            l
        };

        // a real place, no flag: the properties stay the place's and are named under skipped;
        // the attribute is checked as `new` like anywhere; nothing is refused
        let p = plan(&d, &live(None), &o, PushOpts::default());
        assert!(p.refused.is_empty(), "{:?}", p.refused);
        assert_eq!(kinds(&p), vec!["props Workspace.Terrain"]);
        let (set, _, stamp) = props_op(&p);
        assert_eq!(set.iter().map(|s| (s.key.as_str(), s.expect.clone())).collect::<Vec<_>>(), vec![("@Sea", serde_json::json!({"t": "new"}))]);
        assert!(!stamp.contains_key("WaterColor"), "a held key isn't gate's: {stamp:?}");
        assert_eq!(p.skipped.len(), 1, "{:?}", p.skipped);
        assert!(
            p.skipped[0].starts_with("Workspace.Terrain ($properties WaterColor, WaterWaveSize: gate never set them here") && p.skipped[0].contains("gate land --again --take-values"),
            "{:?}",
            p.skipped
        );
        // not reported yet (the first land made it a gate folder): the same, after the dir op
        let p = plan(&d, &Place::default(), &o, PushOpts::default());
        assert!(p.refused.is_empty() && p.skipped.len() == 1, "{:?} {:?}", p.refused, p.skipped);

        // taken over (a copy, push --adopt, land --take-values): `any`, stamped
        let take = PushOpts { take_values: true, ..Default::default() };
        let p = plan(&d, &live(None), &o, take);
        assert!(p.refused.is_empty() && p.skipped.is_empty(), "{:?} {:?}", p.refused, p.skipped);
        let (set, _, stamp) = props_op(&p);
        let expect = |k: &str| set.iter().find(|x| x.key == k).unwrap().expect.clone();
        assert_eq!(expect("WaterColor"), serde_json::json!({"t": "any"}));
        assert_eq!(expect("WaterWaveSize"), serde_json::json!({"t": "any"}));
        assert_eq!(expect("@Sea"), serde_json::json!({"t": "new"}));
        assert_eq!(stamp["WaterColor"], c3(0.047, 0.329, 0.361));

        // from then on per key: unedited and unchanged is nothing; a project change is a
        // compare-and-swap against gate's value
        let base: Props = [("WaterColor".to_string(), c3(0.047, 0.329, 0.361)), ("WaterWaveSize".to_string(), n(0.15)), ("@Sea".to_string(), s("calm"))].into();
        let p = plan(&d, &live(Some(&base)), &o, PushOpts::default());
        assert!(p.ops.is_empty() && p.refused.is_empty() && p.skipped.is_empty(), "{:?} {:?} {:?}", p.ops, p.refused, p.skipped);
        let mut d2 = desired(&[]);
        with_props(&mut d2, "Workspace.Terrain", "Terrain", &[("WaterColor", c3(0.1, 0.329, 0.361)), ("WaterWaveSize", n(0.15)), ("@Sea", s("calm"))]);
        let p = plan(&d2, &live(Some(&base)), &o, PushOpts::default());
        let (set, _, _) = props_op(&p);
        assert_eq!(set.len(), 1);
        assert_eq!((set[0].key.as_str(), &set[0].expect), ("WaterColor", &c3(0.047, 0.329, 0.361)));

        // only Workspace.Terrain: a Terrain-class node elsewhere, or another class there, plans as
        // any instance (`new`)
        let mut d3 = desired(&[]);
        with_props(&mut d3, "Workspace.Map.Terrain", "Terrain", &[("WaterWaveSize", n(0.15))]);
        assert!(!singleton(&v("Workspace.Map.Terrain"), "Terrain") && !singleton(&v("Workspace.Terrain"), "Folder") && singleton(&v("Workspace.Terrain"), "Terrain"));
        let p = plan(&d3, &Place::default(), &o, PushOpts::default());
        let (set, _, _) = props_op(&p);
        assert_eq!(set[0].expect, serde_json::json!({"t": "new"}));
    }

    /// A Lighting child the place template made (Atmosphere, holding stock values that are
    /// neither the class default nor the project's): a property key gate never set goes as
    /// `new` (the plugin refuses it while Studio holds another value) until `take_values`, which
    /// takes it over (`any`, listed under `taken`, never `adopt`). Attributes keep `new`, a key
    /// gate already set keeps its compare-and-swap and its clash, a script under it isn't adopted,
    /// and a script this push creates keeps `new` for its values.
    #[test]
    fn take_values_takes_a_template_childs_properties_never_scripts_or_attributes() {
        let o = objects();
        let mut d = desired(&[("Lighting.Atmosphere.Fx", "ModuleScript", Some("return 1")), ("ServerScriptService.Main", "Script", Some("print(1)"))]);
        with_props(&mut d, "Lighting.Atmosphere", "Atmosphere", &[("Density", n(0.25)), ("Haze", n(1.0)), ("@Look", s("gate"))]);
        with_props(&mut d, "ServerScriptService.Main", "Script", &[("Disabled", serde_json::json!({"t": "bool", "v": true}))]);
        // a `.txt` file's StringValue: a data file, its text is never taken over (a person's
        // StringValue there keeps its text until --adopt)
        with_props(&mut d, "ReplicatedStorage.Note", "StringValue", &[("Value", s("from the file"))]);
        d.insts.get_mut(&v("ReplicatedStorage.Note")).unwrap().file = Some(PathBuf::from("src/Note.txt"));
        // Studio: Lighting.Atmosphere (no GateProps, so not reported as a folder) with a script
        // under it that gate didn't write
        let mut place = live(&[(7, "Lighting.Atmosphere.Fx", "ModuleScript", "return 'theirs'", None)]);
        let chain = &mut place.scripts.get_mut(&7).unwrap().chain;
        chain[0].class = "Lighting".into();
        chain[1].class = "Atmosphere".into();
        let expects = |p: &PlanOut, path: &str| -> Vec<(String, serde_json::Value)> {
            let op = p.ops.iter().find(|o| matches!(o, Op::Props { .. }) && o.path().join(".") == path).expect("a props op");
            let Op::Props { set, adopt, .. } = op else { unreachable!() };
            assert!(!adopt, "a take-over never adopts");
            set.iter().map(|s| (s.key.clone(), s.expect.clone())).collect()
        };
        let new = serde_json::json!({"t": "new"});
        let any = serde_json::json!({"t": "any"});
        let script_refused = |p: &PlanOut| p.refused.iter().any(|r| r.path == "Lighting.Atmosphere.Fx" && r.reason.contains("gate didn't write it (gate push --adopt replaces it)"));

        // a real place, no flag: today's `new` (the plugin names the keys Studio holds otherwise)
        let p = plan(&d, &place, &o, PushOpts::default());
        assert_eq!(expects(&p, "Lighting.Atmosphere"), vec![("@Look".into(), new.clone()), ("Density".into(), new.clone()), ("Haze".into(), new.clone())]);
        assert!(p.taken.is_empty() && p.skipped.is_empty(), "{:?} {:?}", p.taken, p.skipped);
        assert!(script_refused(&p), "{:?}", p.refused);

        // --take-values: the properties are taken over, the attribute and the script are not
        let take = PushOpts { take_values: true, ..Default::default() };
        let p = plan(&d, &place, &o, take);
        assert_eq!(expects(&p, "Lighting.Atmosphere"), vec![("@Look".into(), new.clone()), ("Density".into(), any.clone()), ("Haze".into(), any.clone())]);
        assert_eq!(p.taken, vec!["Lighting.Atmosphere ($properties Density, Haze: gate never set them here; the project's value replaces whatever the place holds there, if it has the instance)".to_string()]);
        assert!(script_refused(&p), "the script under it isn't adopted: {:?}", p.refused);
        assert_eq!(expects(&p, "ServerScriptService.Main"), vec![("Disabled".into(), new.clone())], "a script's values keep `new`");
        assert_eq!(expects(&p, "ReplicatedStorage.Note"), vec![("Value".into(), new.clone())], "a .txt file's text keeps `new`");
        let takeable = |p: &PlanOut, path: &str| p.ops.iter().any(|o| matches!(o, Op::Props { takeable: true, .. }) && o.path().join(".") == path);
        assert!(takeable(&p, "Lighting.Atmosphere") && !takeable(&p, "ReplicatedStorage.Note") && !takeable(&p, "ServerScriptService.Main"));
        assert!(p.ops.iter().any(|o| matches!(o, Op::Put { expect: None, path, .. } if path == &v("ServerScriptService.Main"))));

        // a 1.9.0 `--take-service-values` (wire `takeServiceValues` alone): services only, so a
        // template instance's keys keep `new` and nothing is taken
        let services = PushOpts { take_service_values: true, ..Default::default() };
        let p = plan(&d, &place, &o, services);
        assert_eq!(expects(&p, "Lighting.Atmosphere"), vec![("@Look".into(), new.clone()), ("Density".into(), new.clone()), ("Haze".into(), new.clone())]);
        assert!(p.taken.is_empty(), "{:?}", p.taken);

        // once stamped, per key under the flag too: a key gate set keeps its compare-and-swap
        // (a person's edit the project changed still clashes); only a key added later is taken
        let mut d2 = desired(&[]);
        with_props(&mut d2, "Lighting.Atmosphere", "Atmosphere", &[("Density", n(0.5)), ("Haze", n(1.0)), ("Offset", n(0.2))]);
        let base: Props = [("Density".to_string(), n(0.25)), ("Haze".to_string(), n(1.0))].into();
        let mut stamped_place = with_folders(Place::default(), &[(3, "Lighting.Atmosphere", false, false)]);
        stamped(&mut stamped_place, 3, "Atmosphere", &base, &[], &[]);
        let p = plan(&d2, &stamped_place, &o, take);
        assert_eq!(expects(&p, "Lighting.Atmosphere"), vec![("Density".into(), n(0.25)), ("Offset".into(), any.clone())]);
        assert_eq!(p.taken, vec!["Lighting.Atmosphere ($properties Offset: gate never set it here; the project's value replaces whatever the place holds there, if it has the instance)".to_string()]);
        stamped(&mut stamped_place, 3, "Atmosphere", &base, &["Density"], &[]);
        let p = plan(&d2, &stamped_place, &o, take);
        assert!(p.ops.is_empty() && p.taken.is_empty(), "{:?}", p.ops);
        assert!(p.refused[0].path == "Lighting.Atmosphere" && p.refused[0].reason.contains("Density edited in Studio and changed in the project"), "{:?}", p.refused);
    }

    #[test]
    fn properties_merge_per_key_like_scripts() {
        let o = objects();
        let base: Props = [("Value".to_string(), s("a")), ("@N".to_string(), s("x"))].into();
        let live = |edited: &[&str]| {
            let mut l = with_folders(Place::default(), &[(1, "ReplicatedStorage.TS", true, false), (2, "ReplicatedStorage.TS.Note", true, false)]);
            stamped(&mut l, 2, "StringValue", &base, edited, &[]);
            l
        };
        let want = |value: &str| {
            let mut d = desired(&[("ReplicatedStorage.TS", "Folder", None)]);
            with_props(&mut d, "ReplicatedStorage.TS.Note", "StringValue", &[("Value", s(value)), ("@N", s("x"))]);
            d
        };
        // nothing changed anywhere
        assert!(plan(&want("a"), &live(&[]), &o, PushOpts::default()).ops.is_empty());
        // the project changed, Studio didn't: set, expecting the base
        let p = plan(&want("b"), &live(&[]), &o, PushOpts::default());
        let (set, _, stamp) = props_op(&p);
        assert_eq!(set.len(), 1);
        assert_eq!((set[0].key.as_str(), &set[0].value, &set[0].expect), ("Value", &s("b"), &s("a")));
        assert_eq!(stamp, [("Value".to_string(), s("b")), ("@N".to_string(), s("x"))].into());
        // Studio changed it, the project didn't: Studio's value stays
        let p = plan(&want("a"), &live(&["Value"]), &o, PushOpts::default());
        assert!(p.ops.is_empty() && p.refused.is_empty(), "{:?} {:?}", p.ops, p.refused);
        // both changed: the instance is refused, before anything is written
        let p = plan(&want("b"), &live(&["Value"]), &o, PushOpts::default());
        assert!(p.ops.is_empty());
        assert_eq!(p.refused[0].path, "ReplicatedStorage.TS.Note");
        assert!(p.refused[0].reason.contains("Value edited in Studio and changed in the project"), "{:?}", p.refused);
        // --force takes the project's, whatever Studio holds
        let p = plan(&want("b"), &live(&["Value"]), &o, PushOpts { force: true, adopt: false, ..Default::default() });
        let (set, _, _) = props_op(&p);
        assert_eq!(set[0].expect, serde_json::json!({"t": "any"}));
    }

    #[test]
    fn dropped_keys_unset_gates_attributes_and_forget_the_rest() {
        let o = objects();
        let base: Props = [("Value".to_string(), s("a")), ("@N".to_string(), s("x")), ("@M".to_string(), s("y"))].into();
        let mut l = with_folders(Place::default(), &[(1, "ReplicatedStorage.TS", true, false), (2, "ReplicatedStorage.TS.Note", true, false)]);
        stamped(&mut l, 2, "StringValue", &base, &["@M"], &[]);
        let mut d = desired(&[("ReplicatedStorage.TS", "Folder", None)]);
        with_props(&mut d, "ReplicatedStorage.TS.Note", "StringValue", &[]);
        let p = plan(&d, &l, &o, PushOpts::default());
        let (set, unset, stamp) = props_op(&p);
        assert!(set.is_empty());
        // @N unedited goes; @M (a person's value now) and Value just leave the stamp
        assert_eq!(unset.iter().map(|u| u.key.as_str()).collect::<Vec<_>>(), vec!["@N"]);
        assert_eq!(unset[0].expect, s("x"));
        assert!(stamp.is_empty());
    }

    #[test]
    fn long_strings_compare_by_hash_of_the_reported_text() {
        let o = objects();
        let long = "x".repeat(props::LONG_STRING + 5);
        let base: Props = [("Value".to_string(), props::stamp_form(&s(&long)))].into();
        let mut d = desired(&[("ReplicatedStorage.TS", "Folder", None)]);
        with_props(&mut d, "ReplicatedStorage.TS.Note", "StringValue", &[("Value", s("short now"))]);
        let at = |text: &str| {
            let mut l = with_folders(Place::default(), &[(1, "ReplicatedStorage.TS", true, false), (2, "ReplicatedStorage.TS.Note", true, false)]);
            stamped(&mut l, 2, "StringValue", &base, &[], &[("Value", text)]);
            l
        };
        let p = plan(&d, &at(&long), &o, PushOpts::default());
        let (set, _, _) = props_op(&p);
        assert_eq!(set[0].expect, s(&long));
        let p = plan(&d, &at("edited"), &o, PushOpts::default());
        assert!(p.refused[0].reason.contains("edited in Studio"), "{:?}", p.refused);
    }

    #[test]
    fn gate_made_instances_of_any_class_go_when_unedited() {
        let o = objects();
        let base: Props = [("@Rate".to_string(), s("2"))].into();
        let d = desired(&[("ReplicatedStorage.TS", "Folder", None)]);
        let mk = |edited: &[&str]| {
            let mut l = with_folders(Place::default(), &[(1, "ReplicatedStorage.TS", true, false), (2, "ReplicatedStorage.TS.Remote", true, false)]);
            stamped(&mut l, 2, "RemoteEvent", &base, edited, &[]);
            l
        };
        let p = plan(&d, &mk(&[]), &o, PushOpts::default());
        assert_eq!(p.ops, vec![Op::Rmdir { path: v("ReplicatedStorage.TS.Remote"), class: "RemoteEvent".into() }]);
        let p = plan(&d, &mk(&["@Rate"]), &o, PushOpts::default());
        assert!(p.ops.is_empty());
        assert!(p.kept[0].reason.contains("@Rate edited in Studio; left in place"), "{:?}", p.kept);
    }

    #[test]
    fn a_swapped_script_gets_its_properties_fresh() {
        let o = objects();
        let old = "print('x')\n";
        let st = Some(o.put(old).unwrap());
        let mut d = desired(&[("ReplicatedStorage.TS.foo", "LocalScript", Some(old))]);
        with_props(&mut d, "ReplicatedStorage.TS.foo", "LocalScript", &[("Disabled", serde_json::json!({"t": "bool", "v": true}))]);
        let mut l = live(&[(1, "ReplicatedStorage.TS.foo", "Script", old, st)]);
        let stamp: Props = [("Disabled".to_string(), serde_json::json!({"t": "bool", "v": true}))].into();
        l.scripts.get_mut(&1).unwrap().props = Some(PropsMsg { stamp: serde_json::to_string(&stamp).unwrap(), ..Default::default() });
        let p = plan(&d, &l, &o, PushOpts::default());
        assert_eq!(kinds(&p), vec!["swap Script->LocalScript ReplicatedStorage.TS.foo", "props ReplicatedStorage.TS.foo"]);
        let (set, _, _) = props_op(&p);
        assert_eq!(set[0].expect, serde_json::json!({"t": "new"}));
    }

    #[test]
    fn a_swap_never_drops_a_studio_edit_of_a_delivered_value() {
        let o = objects();
        let old = "print('x')\n";
        let st = Some(o.put(old).unwrap());
        let d = desired(&[("ReplicatedStorage.TS.foo", "LocalScript", Some(old))]);
        let mut l = live(&[(1, "ReplicatedStorage.TS.foo", "Script", old, st)]);
        let stamp: Props = [("Disabled".to_string(), serde_json::json!({"t": "bool", "v": true}))].into();
        l.scripts.get_mut(&1).unwrap().props =
            Some(PropsMsg { stamp: serde_json::to_string(&stamp).unwrap(), edited: vec!["Disabled".into()], ..Default::default() });
        let p = plan(&d, &l, &o, PushOpts::default());
        assert!(p.ops.is_empty(), "{:?}", p.ops);
        assert!(p.refused[0].reason.contains("Disabled edited in Studio on the Script"), "{:?}", p.refused);
        let p = plan(&d, &l, &o, PushOpts { force: true, adopt: false, ..Default::default() });
        assert_eq!(kinds(&p), vec!["swap Script->LocalScript ReplicatedStorage.TS.foo"]);
        // the plugin checks the edit again: the forced op names what it may drop
        assert!(matches!(&p.ops[0], Op::Swap { drop_edited, .. } if *drop_edited == vec!["Disabled".to_string()]), "{:?}", p.ops);
        let wire = serde_json::to_value(&p.ops[0]).unwrap();
        assert_eq!(wire["dropEdited"], serde_json::json!(["Disabled"]));
    }

    /// A props report with a one-key stamp, `edited` when Studio changed it.
    fn edited_props(key: &str, edited: bool) -> Option<PropsMsg> {
        let stamp: Props = [(key.to_string(), serde_json::json!({"t": "str", "v": "x"}))].into();
        let edited = if edited { vec![key.to_string()] } else { vec![] };
        Some(PropsMsg { stamp: serde_json::to_string(&stamp).unwrap(), edited, ..Default::default() })
    }

    #[test]
    fn a_forced_folder_swap_names_the_edits_it_drops() {
        let o = objects();
        let d = desired(&[("ReplicatedStorage.TS.Lib", "ModuleScript", Some("return 1\n"))]);
        let mut l = with_folders(Place::default(), &[(1, "ReplicatedStorage.TS.Lib", true, false)]);
        let mut f = l.folders[&1].clone();
        f.props = edited_props("@Kind", true);
        l.upsert_folder(f).unwrap();
        let p = plan(&d, &l, &o, PushOpts::default());
        assert!(!kinds(&p).iter().any(|k| k.starts_with("swap")), "{:?}", kinds(&p));
        let p = plan(&d, &l, &o, PushOpts { force: true, adopt: false, ..Default::default() });
        assert!(
            p.ops.iter().any(|op| matches!(op, Op::Swap { from, drop_edited, .. } if from == "Folder" && *drop_edited == vec!["@Kind".to_string()])),
            "{:?}",
            p.ops
        );
    }

    #[test]
    fn deleting_a_script_keeps_studio_edits_of_its_values() {
        let o = objects();
        let src = "print('x')
";
        let d = desired(&[]);
        let mut l = live(&[(1, "ReplicatedStorage.TS.foo", "Script", src, Some(o.put(src).unwrap()))]);
        l.scripts.get_mut(&1).unwrap().props = edited_props("@Speed", true);
        let p = plan(&d, &l, &o, PushOpts::default());
        assert!(p.ops.is_empty(), "{:?}", p.ops);
        assert!(p.kept[0].reason.contains("@Speed edited in Studio; left in place"), "{:?}", p.kept);
        let p = plan(&d, &l, &o, PushOpts { force: true, adopt: false, ..Default::default() });
        assert!(matches!(&p.ops[..], [Op::Del { drop_edited, .. }] if *drop_edited == vec!["@Speed".to_string()]), "{:?}", p.ops);
        // unedited values don't hold it back, and the op drops nothing
        l.scripts.get_mut(&1).unwrap().props = edited_props("@Speed", false);
        let p = plan(&d, &l, &o, PushOpts::default());
        assert!(matches!(&p.ops[..], [Op::Del { drop_edited, .. }] if drop_edited.is_empty()), "{:?}", p.ops);
        assert!(serde_json::to_value(&p.ops[0]).unwrap().get("dropEdited").is_none());
    }

    #[test]
    fn a_container_that_stays_keeps_everything_above_it() {
        let o = objects();
        let src = "return {}
";
        let d = desired(&[]);
        // TS.Outer (gate Folder) > Pkg (gate's script) > Assets (gate Folder, @Kind edited)
        let mut l = live(&[(1, "ReplicatedStorage.TS.Outer.Pkg", "ModuleScript", src, Some(o.put(src).unwrap()))]);
        l = with_folders(l, &[(3, "ReplicatedStorage.TS.Outer", true, false)]);
        let mut chain = l.scripts[&1].chain.clone();
        chain.push(Link { id: 2, name: "Assets".into(), class: "Folder".into() });
        l.upsert_folder(FolderMsg { id: 2, chain, gate: true, foreign: false, extras: false, props: edited_props("@Kind", true), model: None, table: None, unstamped_entries: false }).unwrap();
        let p = plan(&d, &l, &o, PushOpts::default());
        assert!(p.ops.is_empty(), "{:?}", kinds(&p));
        let refused: Vec<(&str, &str)> = p.kept.iter().map(|r| (r.path.as_str(), r.reason.as_str())).collect();
        assert_eq!(
            refused,
            vec![
                ("ReplicatedStorage.TS.Outer.Pkg", "removed from the project but ReplicatedStorage.TS.Outer.Pkg.Assets under it stays; left in place"),
                ("ReplicatedStorage.TS.Outer.Pkg.Assets", "removed from the project but @Kind edited in Studio; left in place"),
            ]
        );
        // unedited: all three go, deepest first
        let mut f = l.folders[&2].clone();
        f.props = edited_props("@Kind", false);
        l.upsert_folder(f).unwrap();
        let p = plan(&d, &l, &o, PushOpts::default());
        assert_eq!(kinds(&p), vec!["rmdir ReplicatedStorage.TS.Outer.Pkg.Assets", "del ReplicatedStorage.TS.Outer.Pkg", "rmdir ReplicatedStorage.TS.Outer"]);
        assert!(p.kept.is_empty(), "{:?}", p.kept);
    }

    #[test]
    fn a_folder_refused_for_an_edit_keeps_its_parent() {
        let o = objects();
        let d = desired(&[]);
        let mut l = with_folders(Place::default(), &[(1, "ReplicatedStorage.TS.Outer", true, false), (2, "ReplicatedStorage.TS.Outer.Note", true, false)]);
        let mut f = l.folders[&2].clone();
        f.props = edited_props("Value", true);
        l.upsert_folder(f).unwrap();
        let p = plan(&d, &l, &o, PushOpts::default());
        assert!(p.ops.is_empty(), "{:?}", kinds(&p));
        assert_eq!(p.kept.len(), 1, "{:?}", p.kept);
        assert!(p.kept[0].reason.contains("Value edited in Studio; left in place"), "{:?}", p.kept);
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
        let refused: Vec<&str> = p.kept.iter().map(|r| r.path.as_str()).collect();
        assert_eq!(refused, vec!["ReplicatedStorage.TS.edited.A", "ReplicatedStorage.TS.outer.parts"]);
        assert!(p.kept[1].reason.contains("didn't write"), "{:?}", p.kept);
        // --force deletes the edited script, and then its folder can go
        let p = plan(&d, &l, &o, PushOpts { adopt: false, force: true, ..Default::default() });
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
        let p = plan(&d, &l, &o, PushOpts { adopt: true, force: true, ..Default::default() });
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
        let p = plan(&d, &l, &o, PushOpts { adopt: false, force: true, ..Default::default() });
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
        let p = plan(&d, &l, &o, PushOpts { adopt: false, force: true, ..Default::default() });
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
                other => format!("del {}", other.path().join(".")),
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
    fn land_stamps_parse_strictly() {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        assert_eq!(parse_land_stamp(&land_stamp("abc123", sha)), Some(("abc123", sha)));
        assert_eq!(parse_land_stamp("abc123:0123"), None, "short sha");
        assert_eq!(parse_land_stamp(&format!("a-b:{sha}")), None, "not a repoId");
        assert_eq!(parse_land_stamp(&format!("abc:--upload-pack={sha}")), None);
        assert_eq!(parse_land_stamp(sha), None);
    }

    #[test]
    fn a_land_stamps_what_it_writes_and_keeps_off_other_lands_scripts() {
        let o = objects();
        let theirs = "return 'theirs'
";
        let s = Some(o.put(theirs).unwrap());
        let d = desired(&[
            ("ReplicatedStorage.TS.Changed", "ModuleScript", Some("return 'ours'
")),
            ("ReplicatedStorage.TS.Same", "ModuleScript", Some(theirs)),
            ("ReplicatedStorage.TS.Ours", "ModuleScript", Some("return 'new'
")),
            ("ReplicatedStorage.TS.Mine", "ModuleScript", Some("return 'mine 2'
")),
        ]);
        let mut l = live(&[
            (1, "ReplicatedStorage.TS.Changed", "ModuleScript", theirs, s.clone()),
            (2, "ReplicatedStorage.TS.Same", "ModuleScript", theirs, s.clone()),
            (3, "ReplicatedStorage.TS.Gone", "ModuleScript", theirs, s.clone()),
            (4, "ReplicatedStorage.TS.Mine", "ModuleScript", theirs, s.clone()),
        ]);
        for id in [1, 2, 3] {
            l.scripts.get_mut(&id).unwrap().land = Some("r:other".into());
        }
        l.scripts.get_mut(&4).unwrap().land = Some("r:old".into());
        let prov = Provenance { stamp: "r:tip".into(), foreign: [("r:other".to_string(), "was landed by PC-B".to_string())].into(), prev_roots: vec![], prev_mounts: vec![] };
        let p = plan_with(&d, &l, &o, PushOpts::default(), Some(&prov), &ModelReads::new());
        // another land's script with other text is refused, also for a delete; same text is fine
        let refused: Vec<&str> = p.refused.iter().map(|r| r.path.as_str()).collect();
        assert_eq!(refused, ["ReplicatedStorage.TS.Changed", "ReplicatedStorage.TS.Gone"], "{:?}", p.refused);
        assert!(p.refused[0].reason.contains("was landed by PC-B; landing would revert it"), "{:?}", p.refused);
        assert!(p.refused[1].reason.starts_with("removed from the project, but was landed by PC-B"), "{:?}", p.refused);
        assert_eq!(p.provenance, 2);
        assert_eq!(p.unchanged, 0);
        // this branch's own history (not in foreign) is written as before, every write stamped;
        // another land's script holding this land's text is restamped as this land's
        assert_eq!(kinds(&p), ["put ReplicatedStorage.TS.Mine", "put ReplicatedStorage.TS.Ours", "put ReplicatedStorage.TS.Same"]);
        assert!(matches!(&p.ops[2], Op::Put { source, expect: Some(e), .. } if source == theirs && e == theirs));
        assert!(p.ops.iter().all(|op| matches!(op, Op::Put { land: Some(x), .. } if x == "r:tip")));
        // --force (no foreign list) and plain pushes don't refuse; plain pushes don't stamp
        let p = plan(&d, &l, &o, PushOpts::default());
        assert!(p.refused.is_empty() && p.provenance == 0);
        assert!(p.ops.iter().all(|op| matches!(op, Op::Put { land: None, .. } | Op::Del { .. })));
        let wire = serde_json::to_value(&p.ops[0]).unwrap();
        assert!(wire.get("land").is_none(), "{wire}");
    }

    #[test]
    fn a_land_never_swaps_another_lands_script() {
        let o = objects();
        let theirs = "return {}
";
        let s = Some(o.put(theirs).unwrap());
        let d = desired(&[("ReplicatedStorage.TS.A", "Folder", None), ("ReplicatedStorage.TS.B", "Script", Some("print(1)
"))]);
        let mut l = live(&[(1, "ReplicatedStorage.TS.A", "ModuleScript", theirs, s.clone()), (2, "ReplicatedStorage.TS.B", "ModuleScript", theirs, s.clone())]);
        for id in [1, 2] {
            l.scripts.get_mut(&id).unwrap().land = Some("x:1".into());
        }
        let prov = Provenance { stamp: "r:tip".into(), foreign: [("x:1".to_string(), "was landed from another repo".to_string())].into(), prev_roots: vec![], prev_mounts: vec![] };
        let p = plan_with(&d, &l, &o, PushOpts::default(), Some(&prov), &ModelReads::new());
        assert!(p.ops.is_empty(), "{:?}", p.ops);
        assert_eq!(p.provenance, 2);
        // without the land's check both swap, and the script swap carries the stamp
        let p = plan_with(&d, &l, &o, PushOpts::default(), Some(&Provenance { stamp: "r:tip".into(), foreign: Default::default(), prev_roots: vec![], prev_mounts: vec![] }), &ModelReads::new());
        assert_eq!(kinds(&p), ["swap ModuleScript->Folder ReplicatedStorage.TS.A", "swap ModuleScript->Script ReplicatedStorage.TS.B"]);
        assert!(matches!(&p.ops[0], Op::Swap { land: None, .. }));
        assert!(matches!(&p.ops[1], Op::Swap { land: Some(x), .. } if x == "r:tip"));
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
        let p = plan(&d, &l, &o, PushOpts { adopt: true, force: false, ..Default::default() });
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
        assert!(p.kept[0].reason.contains("removed from the project"));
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
    #[test]
    fn studio_already_holding_the_projects_new_value_is_no_clash() {
        let o = objects();
        let base: Props = [("Value".to_string(), s("a"))].into();
        let mut l = with_folders(Place::default(), &[(1, "ReplicatedStorage.TS", true, false), (2, "ReplicatedStorage.TS.Note", true, false)]);
        stamped(&mut l, 2, "StringValue", &base, &["Value"], &[]);
        let mut d = desired(&[("ReplicatedStorage.TS", "Folder", None)]);
        with_props(&mut d, "ReplicatedStorage.TS.Note", "StringValue", &[("Value", s("person"))]);
        // the plugin reports Studio's value: the project now holds the same
        l.folders.get_mut(&2).unwrap().props.as_mut().unwrap().values.insert("Value".into(), serde_json::json!("person"));
        let p = plan(&d, &l, &o, PushOpts::default());
        assert!(p.refused.is_empty(), "{:?}", p.refused);
        let (set, _, stamp) = props_op(&p);
        assert!(set.is_empty(), "{set:?}");
        assert_eq!(stamp["Value"], s("person"));
        // another value in Studio still clashes, and blocks a land
        l.folders.get_mut(&2).unwrap().props.as_mut().unwrap().values.insert("Value".into(), serde_json::json!("other"));
        let p = plan(&d, &l, &o, PushOpts::default());
        assert_eq!(p.refused.len(), 1);
        assert_eq!(p.blocking, 1);
        assert!(p.refuses_land());
        // numbers compare as numbers
        let base: Props = [("Value".to_string(), serde_json::json!({"t": "int", "v": 1}))].into();
        stamped(&mut l, 2, "IntValue", &base, &["Value"], &[]);
        l.folders.get_mut(&2).unwrap().props.as_mut().unwrap().values.insert("Value".into(), serde_json::json!(5.0));
        let mut d = desired(&[("ReplicatedStorage.TS", "Folder", None)]);
        with_props(&mut d, "ReplicatedStorage.TS.Note", "IntValue", &[("Value", serde_json::json!({"t": "int", "v": 5}))]);
        assert!(plan(&d, &l, &o, PushOpts::default()).refused.is_empty());
    }

    #[test]
    fn a_deletion_left_in_place_does_not_block_a_land() {
        let o = objects();
        let base: Props = [("Value".to_string(), s("a"))].into();
        let mut l = with_folders(Place::default(), &[(1, "ReplicatedStorage.TS", true, false), (2, "ReplicatedStorage.TS.Old", true, false)]);
        stamped(&mut l, 2, "StringValue", &base, &["Value"], &[]);
        let d = desired(&[("ReplicatedStorage.TS", "Folder", None)]);
        let p = plan(&d, &l, &o, PushOpts::default());
        assert_eq!(p.kept.len(), 1, "{:?}", p.kept);
        assert!(p.kept[0].reason.contains("left in place"));
        assert_eq!(p.blocking, 0);
        assert!(!p.refuses_land());
    }

    #[test]
    fn a_dropped_folder_goes_whole_or_not_at_all() {
        let o = objects();
        let src = "return 1
";
        let base: Props = [("Value".to_string(), s("a"))].into();
        let place = |edited: &[&str]| {
            let l = live(&[(1, "ReplicatedStorage.TS.Data.config", "ModuleScript", src, Some(o.put(src).unwrap()))]);
            let mut l = with_folders(l, &[(2, "ReplicatedStorage.TS.Data", true, false), (3, "ReplicatedStorage.TS.Data.motd", true, false)]);
            stamped(&mut l, 3, "StringValue", &base, edited, &[]);
            l
        };
        let d = desired(&[("ReplicatedStorage.TS", "Folder", None)]);
        let dels = |p: &PlanOut| p.ops.iter().filter(|o| matches!(o, Op::Del { .. } | Op::Rmdir { .. })).map(|o| o.path().join(".")).collect::<Vec<_>>();
        // motd edited in Studio: it stays, and so does everything else in Data
        let p = plan(&d, &place(&["Value"]), &o, PushOpts::default());
        assert!(dels(&p).is_empty(), "{:?}", p.ops);
        assert!(p.kept.iter().any(|r| r.path == "ReplicatedStorage.TS.Data.config" && r.reason.contains("goes whole")), "{:?}", p.kept);
        assert!(!p.refuses_land(), "a removal left in place doesn't block the land");
        // nobody edited it: all of it goes
        let p = plan(&d, &place(&[]), &o, PushOpts::default());
        assert_eq!(dels(&p), vec!["ReplicatedStorage.TS.Data.config", "ReplicatedStorage.TS.Data.motd", "ReplicatedStorage.TS.Data"]);
        assert!(p.kept.is_empty(), "{:?}", p.kept);
    }

    #[test]
    fn whole_or_nothing_follows_real_names_and_anything_that_stays() {
        let o = objects();
        let src = "return 1
";
        let base: Props = [("Value".to_string(), s("a"))].into();
        let d = desired(&[("ReplicatedStorage.TS", "Folder", None)]);
        let dels = |p: &PlanOut| p.ops.iter().filter(|o| matches!(o, Op::Del { .. } | Op::Rmdir { .. })).map(|o| o.path().join(".")).collect::<Vec<_>>();
        // a dropped folder named "Data.v2" (a dot in the name) holding an edited value
        let l = live(&[(1, "ReplicatedStorage.TS.Data.config", "ModuleScript", src, Some(o.put(src).unwrap()))]);
        let mut l = with_folders(l, &[(2, "ReplicatedStorage.TS.Data", true, false), (3, "ReplicatedStorage.TS.Data.motd", true, false)]);
        stamped(&mut l, 3, "StringValue", &base, &["Value"], &[]);
        for f in l.folders.values_mut() {
            if f.chain.len() > 2 {
                f.chain[2].name = "Data.v2".into();
            }
        }
        l.scripts.get_mut(&1).unwrap().chain[2].name = "Data.v2".into();
        let p = plan(&d, &l, &o, PushOpts::default());
        assert!(dels(&p).is_empty(), "{:?}", p.ops);
        // a person's own (unstamped) script in a dropped gate folder keeps its gate siblings
        let l = live(&[(1, "ReplicatedStorage.TS.Data.config", "ModuleScript", src, Some(o.put(src).unwrap())), (4, "ReplicatedStorage.TS.Data.Helper", "ModuleScript", "return 2
", None)]);
        let l = with_folders(l, &[(2, "ReplicatedStorage.TS.Data", true, false)]);
        let p = plan(&d, &l, &o, PushOpts::default());
        assert!(dels(&p).is_empty(), "{:?}", p.ops);
        assert!(p.kept.iter().any(|k| k.path == "ReplicatedStorage.TS.Data.config" && k.reason.contains("ReplicatedStorage.TS.Data.Helper")), "{:?}", p.kept);
        assert!(!p.refuses_land());
    }

    #[test]
    fn a_previous_root_the_project_still_has_deletes_nothing_under_it() {
        let o = objects();
        let src = "return 1
";
        // Templates is still a (leaf) node; a person duplicated a gate script into it
        let mut d = desired(&[("ReplicatedStorage.TS", "Folder", None)]);
        d.insts.insert(v("ServerStorage.Templates"), DInst { class: "Folder".into(), ..Default::default() });
        let l = live(&[(1, "ServerStorage.Templates.Copy", "ModuleScript", src, Some(o.put(src).unwrap()))]);
        let l = with_folders(l, &[(2, "ServerStorage.Templates", true, false)]);
        let prov = Provenance { stamp: "r:tip".into(), foreign: Default::default(), prev_roots: vec![v("ServerStorage.Templates")], prev_mounts: vec![] };
        let p = plan_with(&d, &l, &o, PushOpts::default(), Some(&prov), &ModelReads::new());
        assert!(!p.ops.iter().any(|o| matches!(o, Op::Del { .. } | Op::Rmdir { .. })), "{:?}", p.ops);
        assert!(p.kept.is_empty() && p.pending_roots.is_empty(), "{:?}", p.kept);
    }

    #[test]
    fn a_project_clash_blocks_a_land_and_roots_skip_roblox_containers() {
        let o = objects();
        let mut d = desired(&[("ReplicatedStorage.TS", "Folder", None)]);
        d.clashes.push((v("ReplicatedStorage.TS.Foo"), "two files want it: Foo/, Foo.luau".into()));
        let p = plan(&d, &Place::default(), &o, PushOpts::default());
        assert_eq!(p.blocking, 1);
        assert!(p.refuses_land());
        // an intermediate project Folder is a root; StarterPlayerScripts (named as its class) isn't
        let mut d = desired(&[("ReplicatedStorage.Remotes", "Folder", None), ("ReplicatedStorage.Remotes.Hit", "RemoteEvent", None), ("StarterPlayer.StarterPlayerScripts", "StarterPlayerScripts", None)]);
        d.mounts.clear();
        assert_eq!(roots(&d), vec![v("ReplicatedStorage.Remotes"), v("ReplicatedStorage.Remotes.Hit"), v("StarterPlayer.StarterPlayerScripts")]);
        // a leaf named as its class (a gate-made Sky) is a root
        let mut d = desired(&[("Lighting.Sky", "Sky", None)]);
        d.mounts.clear();
        assert_eq!(roots(&d), vec![v("Lighting.Sky")]);
    }

    #[test]
    fn dropped_roots_are_reported_never_deleted_and_stay_pending_while_they_stand() {
        let o = objects();
        let d = desired(&[("ReplicatedStorage.TS", "Folder", None)]);
        let prov = |roots: &[&str]| Provenance { stamp: "r:tip".into(), foreign: Default::default(), prev_roots: roots.iter().map(|r| v(r)).collect(), prev_mounts: vec![] };
        let dels = |p: &PlanOut| p.ops.iter().filter(|o| matches!(o, Op::Del { .. } | Op::Rmdir { .. })).count();
        // a dropped gate folder (and a gate-marked Sky 0.5.0 may have adopted): reported, kept
        let src = "return 1
";
        let l = live(&[(3, "ReplicatedStorage.Remotes.Mod", "ModuleScript", src, Some(o.put(src).unwrap()))]);
        let mut l = with_folders(l, &[(4, "ReplicatedStorage.Remotes", true, false), (5, "Lighting.Sky", true, false)]);
        l.folders.get_mut(&5).unwrap().chain[1].class = "Sky".into();
        let p = plan_with(&d, &l, &o, PushOpts::default(), Some(&prov(&["ReplicatedStorage.Remotes", "ReplicatedStorage.Remotes.Mod", "Lighting.Sky"])), &ModelReads::new());
        assert_eq!(dels(&p), 0, "{:?}", p.ops);
        assert_eq!(p.pending_roots, vec![v("ReplicatedStorage.Remotes"), v("ReplicatedStorage.Remotes.Mod"), v("Lighting.Sky")]);
        assert_eq!(p.kept.iter().map(|k| k.path.as_str()).collect::<Vec<_>>(), vec!["Lighting.Sky", "ReplicatedStorage.Remotes"]);
        assert!(p.kept[0].reason.contains("delete it in Studio"));
        assert!(!p.refuses_land());
        // once a person deleted them, nothing is pending
        let p = plan_with(&d, &Place::default(), &o, PushOpts::default(), Some(&prov(&["ReplicatedStorage.Remotes", "Lighting.Sky"])), &ModelReads::new());
        assert!(p.pending_roots.is_empty() && p.kept.is_empty());
        // a Roblox container and a person's instance gate only set values on: never listed
        let mut l = with_folders(Place::default(), &[(6, "StarterPlayer.StarterPlayerScripts", true, false), (7, "Workspace.SpawnLocation", false, false)]);
        l.folders.get_mut(&6).unwrap().chain[1].class = "StarterPlayerScripts".into();
        let p = plan_with(&d, &l, &o, PushOpts::default(), Some(&prov(&["StarterPlayer.StarterPlayerScripts", "Workspace.SpawnLocation"])), &ModelReads::new());
        assert!(p.kept.is_empty() && p.pending_roots.is_empty(), "{:?}", p.kept);
        // a former $path that is a plain node now: what it delivered is listed and stays pending
        let mut d2 = desired(&[("ReplicatedStorage.TS", "Folder", None)]);
        d2.mounts = vec![v("ReplicatedStorage.TS.Shared")];
        let l = live(&[(8, "ReplicatedStorage.TS.Client.Foo", "LocalScript", src, Some(o.put(src).unwrap()))]);
        let pm = Provenance { prev_mounts: vec![v("ReplicatedStorage.TS")], ..prov(&["ReplicatedStorage.TS"]) };
        let p = plan_with(&d2, &l, &o, PushOpts::default(), Some(&pm), &ModelReads::new());
        assert_eq!(dels(&p), 0);
        assert_eq!(p.kept.iter().map(|k| k.path.as_str()).collect::<Vec<_>>(), vec!["ReplicatedStorage.TS.Client.Foo"]);
        assert_eq!(p.pending_roots, vec![v("ReplicatedStorage.TS")]);
    }

    #[test]
    fn roots_are_every_path_and_node_outside_one() {
        let d = desired(&[("ReplicatedStorage.TS", "Folder", None)]);
        assert_eq!(roots(&d), vec![v("ReplicatedStorage.TS")]);
        let mut d = desired(&[("StarterPlayer.StarterPlayerScripts", "StarterPlayerScripts", None), ("StarterPlayer.StarterPlayerScripts.TS", "Folder", None)]);
        d.mounts = vec![v("StarterPlayer.StarterPlayerScripts.TS")];
        with_props(&mut d, "ReplicatedStorage.Note", "StringValue", &[("Value", s("x"))]);
        assert_eq!(roots(&d), vec![v("ReplicatedStorage.Note"), v("StarterPlayer.StarterPlayerScripts"), v("StarterPlayer.StarterPlayerScripts.TS")]);
    }

    // ---- model files and tables (protocol 11) ----

    const B1: &str = "1111111111111111111111111111111111111111";
    const B2: &str = "2222222222222222222222222222222222222222";

    /// The project wants the model file `blob` at `path` (class Model).
    fn want_model(d: &mut Desired, path: &str, blob: &str) {
        let file = PathBuf::from(format!("src/{}.rbxm", path.rsplit('.').next().unwrap()));
        let model = crate::project::ModelFile { blob: blob.into(), bytes: blob.as_bytes().to_vec(), xml: false };
        d.insts.insert(v(path), DInst { class: "Model".into(), file: Some(file), model: Some(model), ..Default::default() });
    }

    /// A reported model root at `path` carrying `stamp` (raw `GateModel`).
    fn live_model(mut place: Place, id: u64, path: &str, stamp: &str) -> Place {
        place = with_folders(place, &[(id, path, false, false)]);
        let f = place.folders.get_mut(&id).unwrap();
        f.chain.last_mut().unwrap().class = "Model".into();
        f.model = Some(stamp.into());
        place
    }

    fn st(blob: &str, fp: &str) -> String {
        models::stamp_text(blob, fp)
    }

    /// A read: found with `stamp`, the plugin's FNV `fnv`, Rust's fingerprint `fp`.
    fn read(stamp: Option<&str>, fnv: &str, fp: &str) -> ModelRead {
        ModelRead { found: true, stamp: stamp.map(String::from), class: "Model".into(), fnv: fnv.into(), fp: Ok(fp.into()), error: None }
    }

    fn reads(items: &[(&str, ModelRead)]) -> ModelReads {
        items.iter().map(|(p, r)| (v(p), r.clone())).collect()
    }

    fn plan_r(d: &Desired, l: &Place, o: &Objects, opts: PushOpts, r: &ModelReads) -> PlanOut {
        plan_with(d, l, o, opts, None, r)
    }

    const FORCE: PushOpts = PushOpts { force: true, adopt: false, take_values: false, take_service_values: false };
    const ADOPT: PushOpts = PushOpts { force: false, adopt: true, take_values: false, take_service_values: false };

    #[test]
    fn model_reads_are_only_the_models_that_may_change() {
        let mut d = desired(&[("ReplicatedStorage.TS", "Folder", None)]);
        want_model(&mut d, "ReplicatedStorage.TS.New", B1);
        want_model(&mut d, "ReplicatedStorage.TS.Changed", B2);
        want_model(&mut d, "ReplicatedStorage.TS.Bad", B1);
        want_model(&mut d, "ReplicatedStorage.TS.Same", B1);
        let mut l = with_folders(Place::default(), &[(1, "ReplicatedStorage.TS", true, false)]);
        l = live_model(l, 2, "ReplicatedStorage.TS.Changed", &st(B1, "f"));
        l = live_model(l, 3, "ReplicatedStorage.TS.Bad", "garbage");
        l = live_model(l, 4, "ReplicatedStorage.TS.Same", &st(B1, "f"));
        l = live_model(l, 5, "ReplicatedStorage.TS.Dropped", &st(B1, "f"));
        l = live_model(l, 6, "ServerStorage.Outside", &st(B1, "f"));
        let names = |r: Vec<Vec<String>>| r.iter().map(|p| p.join(".")).collect::<Vec<_>>();
        assert_eq!(
            names(model_reads(&d, &l, PushOpts::default())),
            vec!["ReplicatedStorage.TS.Bad", "ReplicatedStorage.TS.Changed", "ReplicatedStorage.TS.Dropped", "ReplicatedStorage.TS.New"]
        );
        assert_eq!(
            names(model_reads(&d, &l, FORCE)),
            vec!["ReplicatedStorage.TS.Bad", "ReplicatedStorage.TS.Changed", "ReplicatedStorage.TS.Dropped", "ReplicatedStorage.TS.New", "ReplicatedStorage.TS.Same"]
        );
        // a push without models reads nothing
        assert!(model_reads(&desired(&[("ReplicatedStorage.TS", "Folder", None)]), &Place::default(), FORCE).is_empty());
    }

    #[test]
    fn a_new_model_is_created_and_one_gate_did_not_put_there_needs_adopt() {
        let o = objects();
        let mut d = desired(&[("ReplicatedStorage.TS", "Folder", None)]);
        want_model(&mut d, "ReplicatedStorage.TS.Shelf", B1);
        let l = with_folders(Place::default(), &[(1, "ReplicatedStorage.TS", true, false)]);
        let gone = ModelRead { found: false, stamp: None, class: String::new(), fnv: String::new(), fp: Err("none".into()), error: None };
        let p = plan_r(&d, &l, &o, PushOpts::default(), &reads(&[("ReplicatedStorage.TS.Shelf", gone)]));
        assert_eq!(
            p.ops,
            vec![Op::Model { path: v("ReplicatedStorage.TS.Shelf"), class: "Model".into(), key: "m0".into(), blob: B1.into(), expect: None, adopt: false }]
        );
        assert_eq!(p.files["m0"], B1.as_bytes());
        assert_eq!(p.model_reads, 1);
        // serialized: expect is null, never left out
        let j = serde_json::to_value(&p.ops[0]).unwrap();
        assert_eq!(j, serde_json::json!({"op": "model", "path": ["ReplicatedStorage", "TS", "Shelf"], "class": "Model", "key": "m0", "blob": B1, "expect": null, "adopt": false}));
        // something gate didn't put there (Rojo synced it, or a person made it)
        let theirs = reads(&[("ReplicatedStorage.TS.Shelf", read(None, "fnv1", "fp1"))]);
        let p = plan_r(&d, &l, &o, PushOpts::default(), &theirs);
        assert!(p.ops.is_empty());
        assert_eq!(p.refused[0].reason, "already in Studio and gate didn't put it there (gate push --adopt replaces it whole)");
        assert!(p.refuses_land());
        let p = plan_r(&d, &l, &o, ADOPT, &theirs);
        assert!(matches!(&p.ops[..], [Op::Model { expect: Some(e), adopt: true, .. }] if *e == serde_json::json!({"fp": "fnv1"})), "{:?}", p.ops);
    }

    #[test]
    fn a_model_never_replaces_a_container_holding_gates_own_things() {
        let o = objects();
        let mut d = desired(&[("ReplicatedStorage.TS", "Folder", None)]);
        want_model(&mut d, "ReplicatedStorage.TS.Shelf", B1);
        // an unmarked Folder (Rojo-migrated, gate 0.2.x): known only from its scripts' chains
        let (clean, edited) = ("return 1\n", "return 2\n");
        let l = live(&[
            (7, "ReplicatedStorage.TS.Shelf.Other", "ModuleScript", clean, Some(o.put(clean).unwrap())),
            (8, "ReplicatedStorage.TS.Shelf.Spin", "ModuleScript", edited, Some(o.put("return 0\n").unwrap())),
        ]);
        let l = with_folders(l, &[(1, "ReplicatedStorage.TS", true, false)]);
        assert_eq!(model_reads(&d, &l, PushOpts::default()), vec![v("ReplicatedStorage.TS.Shelf")]);
        let r = reads(&[("ReplicatedStorage.TS.Shelf", ModelRead { class: "Folder".into(), ..read(None, "fnv1", "fp1") })]);
        let want = "Studio has ReplicatedStorage.TS.Shelf.Other, which gate tracks, inside the Folder at ReplicatedStorage.TS.Shelf; replacing it with the model from src/Shelf.rbxm would destroy that too. A push deletes what gate wrote there that nobody edited (inside a $path; a land does with --partial, or once main is without the model file), then push the model again. Whatever stays is listed under kept: ask the person to delete it or move it out in Studio";
        for opts in [PushOpts::default(), ADOPT, FORCE] {
            let p = plan_r(&d, &l, &o, opts, &r);
            assert!(!p.ops.iter().any(|op| matches!(op, Op::Model { .. })), "{:?}", p.ops);
            assert_eq!(p.refused.iter().map(|x| (x.path.as_str(), x.reason.as_str())).collect::<Vec<_>>(), vec![("ReplicatedStorage.TS.Shelf", want)]);
            assert!(p.refuses_land());
            if !opts.force {
                // the deletion pass does what the text says: the unedited script goes, the edit stays
                assert_eq!(kinds(&p), vec!["del ReplicatedStorage.TS.Shelf.Other"]);
                assert!(p.kept.iter().any(|k| k.path == "ReplicatedStorage.TS.Shelf.Spin"), "{:?}", p.kept);
            }
        }
        // a gate folder inside counts too
        let l = with_folders(Place::default(), &[(1, "ReplicatedStorage.TS", true, false), (2, "ReplicatedStorage.TS.Shelf.Bits", true, false)]);
        let p = plan_r(&d, &l, &o, ADOPT, &r);
        assert!(p.refused[0].reason.starts_with("Studio has ReplicatedStorage.TS.Shelf.Bits, which gate tracks"), "{:?}", p.refused);
        // a person's unstamped script inside is theirs to lose with --adopt (replaced whole)
        let l = with_folders(live(&[(7, "ReplicatedStorage.TS.Shelf.Mine", "Script", clean, None)]), &[(1, "ReplicatedStorage.TS", true, false)]);
        let p = plan_r(&d, &l, &o, ADOPT, &r);
        assert!(matches!(&p.ops[..], [Op::Model { adopt: true, .. }]), "{:?} {:?}", p.ops, p.refused);
    }

    #[test]
    fn a_reported_container_gate_did_not_make_at_a_model_path_is_read() {
        let o = objects();
        let mut d = desired(&[("ReplicatedStorage.TS", "Folder", None)]);
        want_model(&mut d, "ReplicatedStorage.TS.Shelf", B1);
        // a delivered Model whose GateModel a person deleted (still reported until Studio restarts)
        let mut l = with_folders(Place::default(), &[(1, "ReplicatedStorage.TS", true, false), (3, "ReplicatedStorage.TS.Shelf", false, false)]);
        l.folders.get_mut(&3).unwrap().chain.last_mut().unwrap().class = "Model".into();
        assert_eq!(model_reads(&d, &l, PushOpts::default()), vec![v("ReplicatedStorage.TS.Shelf")]);
        let r = reads(&[("ReplicatedStorage.TS.Shelf", read(None, "fnv1", "fp1"))]);
        let p = plan_r(&d, &l, &o, PushOpts::default(), &r);
        assert_eq!(p.refused[0].reason, "already in Studio and gate didn't put it there (gate push --adopt replaces it whole)");
        let p = plan_r(&d, &l, &o, ADOPT, &r);
        assert!(matches!(&p.ops[..], [Op::Model { adopt: true, expect: Some(_), .. }]), "{:?} {:?}", p.ops, p.refused);
        // a person's container gate set values on: never replaced, by any flag
        l.folders.get_mut(&3).unwrap().props = Some(crate::layout::PropsMsg { stamp: "{}".into(), ..Default::default() });
        for opts in [PushOpts::default(), ADOPT, FORCE] {
            let p = plan_r(&d, &l, &o, opts, &r);
            assert!(p.ops.is_empty(), "{:?}", p.ops);
            assert_eq!(p.refused[0].reason, "Studio has a person's Model at ReplicatedStorage.TS.Shelf that gate set values on from the project, and the project now wants the model from src/Shelf.rbxm there; gate never replaces it: ask the person to delete or move it in Studio, then push again");
        }
    }

    #[test]
    fn a_changed_model_replaces_whole_unless_edited_in_studio() {
        let o = objects();
        let mut d = desired(&[("ReplicatedStorage.TS", "Folder", None)]);
        want_model(&mut d, "ReplicatedStorage.TS.Shelf", B2);
        let at = |stamp: &str| live_model(with_folders(Place::default(), &[(1, "ReplicatedStorage.TS", true, false)]), 2, "ReplicatedStorage.TS.Shelf", stamp);
        let r = |fp: &str| reads(&[("ReplicatedStorage.TS.Shelf", read(Some(&st(B1, "fpA")), "fnvX", fp))]);
        // unedited: replaced, expecting what the plugin read
        let p = plan_r(&d, &at(&st(B1, "fpA")), &o, PushOpts::default(), &r("fpA"));
        assert!(matches!(&p.ops[..], [Op::Model { expect: Some(e), adopt: false, blob, .. }] if *e == serde_json::json!({"fp": "fnvX"}) && blob == B2), "{:?}", p.ops);
        // edited in Studio: refused, before anything is written
        let p = plan_r(&d, &at(&st(B1, "fpA")), &o, PushOpts::default(), &r("fpEdited"));
        assert!(p.ops.is_empty());
        assert_eq!(p.refused[0].path, "ReplicatedStorage.TS.Shelf");
        assert!(p.refused[0].reason.starts_with("edited in Studio and changed in the project (gate push --force replaces it with src/Shelf.rbxm"), "{:?}", p.refused);
        assert!(p.refuses_land());
        // written but never fingerprinted: refused the same way
        let p = plan_r(&d, &at(&st(B1, "")), &o, PushOpts::default(), &r(""));
        assert!(p.ops.is_empty() && p.refused[0].reason.starts_with("edited in Studio and changed"), "{:?}", p.refused);
        // an unreadable stamp counts as edited
        let p = plan_r(&d, &at(r#"{"blob":"x"}"#), &o, PushOpts::default(), &r("fpA"));
        assert!(p.ops.is_empty() && p.refused[0].reason.starts_with("edited in Studio and changed"), "{:?}", p.refused);
        // --force replaces the edit
        let p = plan_r(&d, &at(&st(B1, "fpA")), &o, FORCE, &r("fpEdited"));
        assert!(matches!(&p.ops[..], [Op::Model { expect: Some(_), .. }]), "{:?}", p.ops);
    }

    #[test]
    fn an_unchanged_model_is_never_written_and_force_restores_an_edit() {
        let o = objects();
        let mut d = desired(&[("ReplicatedStorage.TS", "Folder", None)]);
        want_model(&mut d, "ReplicatedStorage.TS.Shelf", B1);
        let l = live_model(with_folders(Place::default(), &[(1, "ReplicatedStorage.TS", true, false)]), 2, "ReplicatedStorage.TS.Shelf", &st(B1, "fpA"));
        // same file: nothing, and no read was needed
        let p = plan(&d, &l, &o, PushOpts::default());
        assert!(p.ops.is_empty() && p.refused.is_empty(), "{:?} {:?}", p.ops, p.refused);
        assert_eq!(p.unchanged, 1);
        // --force restores the file over an edit
        let edited = reads(&[("ReplicatedStorage.TS.Shelf", read(Some(&st(B1, "fpA")), "fnvE", "fpEdited"))]);
        let p = plan_r(&d, &l, &o, FORCE, &edited);
        assert!(matches!(&p.ops[..], [Op::Model { expect: Some(e), .. }] if *e == serde_json::json!({"fp": "fnvE"})), "{:?}", p.ops);
        // --force with nothing edited: nothing
        let clean = reads(&[("ReplicatedStorage.TS.Shelf", read(Some(&st(B1, "fpA")), "fnvA", "fpA"))]);
        let p = plan_r(&d, &l, &o, FORCE, &clean);
        assert!(p.ops.is_empty() && p.refused.is_empty(), "{:?} {:?}", p.ops, p.refused);
    }

    #[test]
    fn a_dropped_model_goes_unless_edited_and_takes_its_folder_along() {
        let o = objects();
        let src = "return 1\n";
        let d = desired(&[("ReplicatedStorage.TS", "Folder", None)]);
        let place = || {
            let l = live(&[(9, "ReplicatedStorage.TS.Props.Helper", "ModuleScript", src, Some(o.put(src).unwrap()))]);
            let l = with_folders(l, &[(1, "ReplicatedStorage.TS", true, false), (2, "ReplicatedStorage.TS.Props", true, false)]);
            live_model(l, 3, "ReplicatedStorage.TS.Props.Shelf", &st(B1, "fpA"))
        };
        let r = |fp: &str| reads(&[("ReplicatedStorage.TS.Props.Shelf", read(Some(&st(B1, "fpA")), "fnvA", fp))]);
        let p = plan_r(&d, &place(), &o, PushOpts::default(), &r("fpA"));
        assert_eq!(kinds(&p), vec!["del ReplicatedStorage.TS.Props.Helper", "modelDel ReplicatedStorage.TS.Props.Shelf", "rmdir ReplicatedStorage.TS.Props"]);
        assert!(p.ops.contains(&Op::ModelDel { path: v("ReplicatedStorage.TS.Props.Shelf"), blob: B1.into(), expect: serde_json::json!({"fp": "fnvA"}) }));
        // edited: left, and with it its folder and the rest of the dropped group
        let p = plan_r(&d, &place(), &o, PushOpts::default(), &r("fpEdited"));
        assert!(p.ops.is_empty(), "{:?}", p.ops);
        let kept = |path: &str| p.kept.iter().find(|k| k.path == path).map(|k| k.reason.clone()).unwrap_or_default();
        assert_eq!(kept("ReplicatedStorage.TS.Props.Shelf"), "removed from the project but edited in Studio; left in place (if the edit isn't wanted, delete it in Studio, asking the person first)");
        assert!(kept("ReplicatedStorage.TS.Props.Helper").contains("goes whole"), "{:?}", p.kept);
        assert!(!p.refuses_land());
        // a model in a dropped script keeps the script
        let l = live(&[(9, "ReplicatedStorage.TS.Pkg", "ModuleScript", src, Some(o.put(src).unwrap()))]);
        let l = live_model(with_folders(l, &[(1, "ReplicatedStorage.TS", true, false)]), 3, "ReplicatedStorage.TS.Pkg.Shelf", &st(B1, "fpA"));
        let p = plan_r(&d, &l, &o, PushOpts::default(), &reads(&[("ReplicatedStorage.TS.Pkg.Shelf", read(Some(&st(B1, "fpA")), "fnvA", "fpEdited"))]));
        assert!(p.ops.is_empty(), "{:?}", p.ops);
        assert!(p.kept.iter().any(|k| k.path == "ReplicatedStorage.TS.Pkg"), "{:?}", p.kept);
    }

    #[test]
    fn a_model_gate_could_not_read_is_refused_and_blocks_a_land() {
        let o = objects();
        let mut d = desired(&[("ReplicatedStorage.TS", "Folder", None)]);
        want_model(&mut d, "ReplicatedStorage.TS.Shelf", B1);
        let l = with_folders(Place::default(), &[(1, "ReplicatedStorage.TS", true, false)]);
        let p = plan(&d, &l, &o, PushOpts::default());
        assert!(p.ops.is_empty());
        assert_eq!(p.refused[0].reason, "gate couldn't read it in Studio (Studio didn't answer gate's read); push again");
        assert!(p.refuses_land());
        let failed = ModelRead { error: Some("SerializeInstancesAsync failed".into()), ..read(None, "", "") };
        let p = plan_r(&d, &l, &o, PushOpts::default(), &reads(&[("ReplicatedStorage.TS.Shelf", failed)]));
        assert_eq!(p.refused[0].reason, "gate couldn't read it in Studio (SerializeInstancesAsync failed); push again");
        assert!(p.refuses_land());
        // a stamped one whose upload didn't fingerprint
        let l = live_model(l, 2, "ReplicatedStorage.TS.Shelf", &st(B2, "fpA"));
        let bad = ModelRead { fp: Err("the rbxm didn't decode".into()), ..read(Some(&st(B2, "fpA")), "fnv", "") };
        let p = plan_r(&d, &l, &o, FORCE, &reads(&[("ReplicatedStorage.TS.Shelf", bad)]));
        assert!(p.refused[0].reason.contains("didn't decode"), "{:?}", p.refused);
        assert!(p.refuses_land());
    }

    #[test]
    fn nothing_is_planned_into_or_over_a_delivered_model() {
        let o = objects();
        let src = "return 1\n";
        let mut d = desired(&[("ReplicatedStorage.TS", "Folder", None), ("ReplicatedStorage.TS.Shelf", "Folder", None), ("ReplicatedStorage.TS.Shelf.A", "ModuleScript", Some(src))]);
        want_model(&mut d, "ReplicatedStorage.TS.Gf", B1);
        want_model(&mut d, "ReplicatedStorage.TS.Code", B1);
        let l = live(&[(7, "ReplicatedStorage.TS.Code", "ModuleScript", src, Some(o.put(src).unwrap()))]);
        let l = with_folders(l, &[(1, "ReplicatedStorage.TS", true, false), (2, "ReplicatedStorage.TS.Gf", true, false)]);
        let l = live_model(l, 3, "ReplicatedStorage.TS.Shelf", &st(B1, "fpA"));
        let r = reads(&[("ReplicatedStorage.TS.Gf", read(None, "x", "x")), ("ReplicatedStorage.TS.Code", read(None, "x", "x"))]);
        let p = plan_r(&d, &l, &o, FORCE, &r);
        assert!(p.ops.iter().all(|op| !op.path().starts_with(&v("ReplicatedStorage.TS.Shelf")) && !matches!(op, Op::Model { .. })), "{:?}", p.ops);
        let why = |path: &str| p.refused.iter().find(|x| x.path == path).map(|x| x.reason.clone()).unwrap_or_else(|| panic!("{path} not refused: {:?}", p.refused));
        assert!(why("ReplicatedStorage.TS.Shelf").starts_with("is at ReplicatedStorage.TS.Shelf, where Studio has the model gate delivered from a file; the project now wants a Folder there. Push once without anything at ReplicatedStorage.TS.Shelf"));
        assert!(why("ReplicatedStorage.TS.Shelf.A").starts_with("is inside ReplicatedStorage.TS.Shelf, where Studio has the model gate delivered from a file"));
        assert!(why("ReplicatedStorage.TS.Gf").starts_with("Studio has a Folder gate made from the project at ReplicatedStorage.TS.Gf, and the project now wants the model from src/Gf.rbxm there; push once without anything at ReplicatedStorage.TS.Gf"));
        assert!(why("ReplicatedStorage.TS.Code").starts_with("is a ModuleScript script in Studio but the project wants the model from src/Code.rbxm"));
        assert!(p.refuses_land());
    }

    /// A reported table at `path` (gate made it) with `GateTable` `stamp` and `edited`.
    fn live_table(place: Place, id: u64, path: &str, stamp: &str, edited: bool) -> Place {
        let mut place = with_folders(place, &[(id, path, true, false)]);
        let f = place.folders.get_mut(&id).unwrap();
        f.chain.last_mut().unwrap().class = "LocalizationTable".into();
        f.table = Some(crate::layout::TableMsg { stamp: stamp.into(), edited });
        place
    }

    fn want_table(d: &mut Desired, path: &str, blob: &str) {
        let table = crate::project::TableFile { blob: blob.into(), entries: serde_json::json!([{"Key": "hi", "Source": "", "Context": "", "Example": "", "Values": {"es": "Hola"}}]) };
        d.insts.insert(v(path), DInst { class: "LocalizationTable".into(), file: Some(PathBuf::from("src/Loc.csv")), table: Some(table), ..Default::default() });
    }

    fn table_expect(p: &PlanOut) -> Option<serde_json::Value> {
        p.ops.iter().find_map(|o| if let Op::Table { expect, .. } = o { Some(expect.clone()) } else { None })
    }

    #[test]
    fn tables_follow_the_models_plan_table() {
        use serde_json::json;
        let o = objects();
        let mut d = desired(&[("ReplicatedStorage.TS", "Folder", None)]);
        want_table(&mut d, "ReplicatedStorage.TS.Loc", B2);
        let base = || with_folders(Place::default(), &[(1, "ReplicatedStorage.TS", true, false)]);
        // new: made by dir, entries set expecting none gate didn't set
        let p = plan(&d, &base(), &o, PushOpts::default());
        assert_eq!(kinds(&p), vec!["dir ReplicatedStorage.TS.Loc", "table ReplicatedStorage.TS.Loc"]);
        assert_eq!(table_expect(&p), Some(json!({"t": "new"})));
        // unchanged
        let p = plan(&d, &live_table(base(), 2, "ReplicatedStorage.TS.Loc", &st(B2, "fp1"), false), &o, PushOpts::default());
        assert!(p.ops.is_empty() && p.refused.is_empty(), "{:?}", p.ops);
        // same blob, edited in Studio: the person's entries stay; --force sets the csv's
        let ed = live_table(base(), 2, "ReplicatedStorage.TS.Loc", &st(B2, "fp1"), true);
        assert!(plan(&d, &ed, &o, PushOpts::default()).ops.is_empty());
        assert_eq!(table_expect(&plan(&d, &ed, &o, FORCE)), Some(json!({"t": "any"})));
        // changed, unedited: set, expecting the stamp's fingerprint
        let p = plan(&d, &live_table(base(), 2, "ReplicatedStorage.TS.Loc", &st(B1, "fp1"), false), &o, PushOpts::default());
        assert_eq!(table_expect(&p), Some(json!({"fp": "fp1"})));
        // changed and edited (or an unreadable stamp): refused; --force sets it
        for l in [live_table(base(), 2, "ReplicatedStorage.TS.Loc", &st(B1, "fp1"), true), live_table(base(), 2, "ReplicatedStorage.TS.Loc", "nope", false)] {
            let p = plan(&d, &l, &o, PushOpts::default());
            assert!(p.ops.is_empty());
            assert_eq!(p.refused[0].reason, "entries edited in Studio and changed in the project (gate push --force sets the csv's)");
            assert!(p.refuses_land());
            assert_eq!(table_expect(&plan(&d, &l, &o, FORCE)), Some(json!({"t": "any"})));
        }
        // a person's table the project now names: entries set only if they are none or the same
        let mut theirs = with_folders(base(), &[(2, "ReplicatedStorage.TS.Loc", false, false)]);
        theirs.folders.get_mut(&2).unwrap().chain[2].class = "LocalizationTable".into();
        let p = plan(&d, &theirs, &o, ADOPT);
        assert!(matches!(&p.ops[..], [Op::Table { adopt: true, expect, .. }] if *expect == json!({"t": "new"})), "{:?}", p.ops);
    }

    #[test]
    fn a_dropped_table_goes_by_rmdir_unless_edited() {
        let o = objects();
        let d = desired(&[("ReplicatedStorage.TS", "Folder", None)]);
        let base = || with_folders(Place::default(), &[(1, "ReplicatedStorage.TS", true, false)]);
        let p = plan(&d, &live_table(base(), 2, "ReplicatedStorage.TS.Loc", &st(B1, "fp1"), false), &o, PushOpts::default());
        assert_eq!(p.ops, vec![Op::Rmdir { path: v("ReplicatedStorage.TS.Loc"), class: "LocalizationTable".into() }]);
        for l in [live_table(base(), 2, "ReplicatedStorage.TS.Loc", &st(B1, "fp1"), true), live_table(base(), 2, "ReplicatedStorage.TS.Loc", "x", false)] {
            let p = plan(&d, &l, &o, FORCE);
            assert!(p.ops.is_empty(), "{:?}", p.ops);
            assert_eq!(p.kept[0].reason, "removed from the project but its entries were edited in Studio; left in place (if the edit isn't wanted, delete it in Studio, asking the person first)");
            assert!(!p.refuses_land());
        }
        // made by dir but never stamped (Studio refused the entries), then filled in by a person
        let mut l = with_folders(base(), &[(2, "ReplicatedStorage.TS.Loc", true, false)]);
        l.folders.get_mut(&2).unwrap().chain.last_mut().unwrap().class = "LocalizationTable".into();
        let p = plan(&d, &l, &o, PushOpts::default());
        assert_eq!(p.ops, vec![Op::Rmdir { path: v("ReplicatedStorage.TS.Loc"), class: "LocalizationTable".into() }]);
        l.folders.get_mut(&2).unwrap().unstamped_entries = true;
        let p = plan(&d, &l, &o, FORCE);
        assert!(p.ops.is_empty(), "{:?}", p.ops);
        assert_eq!(p.kept[0].reason, "removed from the project but holds entries gate didn't set; left in place (if they aren't wanted, delete it in Studio, asking the person first)");
        // still wanted: the table op keeps expecting none gate didn't set (the plugin decides)
        let mut d2 = desired(&[("ReplicatedStorage.TS", "Folder", None)]);
        want_table(&mut d2, "ReplicatedStorage.TS.Loc", B2);
        assert_eq!(table_expect(&plan(&d2, &l, &o, PushOpts::default())), Some(serde_json::json!({"t": "new"})));
    }

    #[test]
    fn model_and_table_ops_take_their_place_in_the_push() {
        let o = objects();
        let mut d = desired(&[("ReplicatedStorage.TS", "Folder", None), ("ReplicatedStorage.TS.New", "Folder", None)]);
        want_model(&mut d, "ReplicatedStorage.TS.New.Shelf", B1);
        want_model(&mut d, "ReplicatedStorage.TS.Top", B2);
        want_table(&mut d, "ReplicatedStorage.TS.Loc", B1);
        with_props(&mut d, "ReplicatedStorage.TS.Note", "StringValue", &[("Value", s("x"))]);
        let l = with_folders(Place::default(), &[(1, "ReplicatedStorage.TS", true, false), (2, "ReplicatedStorage.TS.OldDir", true, false)]);
        let l = live_model(l, 3, "ReplicatedStorage.TS.OldDir.Old", &st(B1, "fpA"));
        let none = || ModelRead { found: false, stamp: None, class: String::new(), fnv: String::new(), fp: Err("none".into()), error: None };
        let r = reads(&[
            ("ReplicatedStorage.TS.New.Shelf", none()),
            ("ReplicatedStorage.TS.Top", none()),
            ("ReplicatedStorage.TS.OldDir.Old", read(Some(&st(B1, "fpA")), "fnvA", "fpA")),
        ]);
        let p = plan_r(&d, &l, &o, PushOpts::default(), &r);
        assert_eq!(
            kinds(&p),
            vec![
                "dir ReplicatedStorage.TS.Loc",
                "dir ReplicatedStorage.TS.New",
                "dir ReplicatedStorage.TS.Note",
                "model ReplicatedStorage.TS.Top",
                "model ReplicatedStorage.TS.New.Shelf",
                "table ReplicatedStorage.TS.Loc",
                "props ReplicatedStorage.TS.Note",
                "modelDel ReplicatedStorage.TS.OldDir.Old",
                "rmdir ReplicatedStorage.TS.OldDir",
            ]
        );
        // keys in op order, each with its file
        let keys: Vec<(String, String)> = p.ops.iter().filter_map(|o| if let Op::Model { key, blob, .. } = o { Some((key.clone(), blob.clone())) } else { None }).collect();
        assert_eq!(keys, vec![("m0".to_string(), B2.to_string()), ("m1".to_string(), B1.to_string())]);
        assert_eq!(p.files["m0"], B2.as_bytes());
        assert_eq!(p.files["m1"], B1.as_bytes());
        assert_eq!(p.op_files[&v("ReplicatedStorage.TS.Loc")], "src/Loc.csv");
    }

    #[test]
    fn stamped_models_outside_every_path_are_listed_for_a_person() {
        let o = objects();
        let d = desired(&[("ReplicatedStorage.TS", "Folder", None)]);
        let l = live_model(Place::default(), 3, "ReplicatedStorage.Remotes.Shelf", &st(B1, "fpA"));
        let prov = Provenance { stamp: "r:tip".into(), foreign: Default::default(), prev_roots: vec![v("ReplicatedStorage.Remotes")], prev_mounts: vec![] };
        let p = plan_with(&d, &l, &o, PushOpts::default(), Some(&prov), &ModelReads::new());
        assert_eq!(kinds(&p), vec!["dir ReplicatedStorage.TS"]);
        assert_eq!(p.kept.len(), 1, "{:?}", p.kept);
        assert_eq!(p.kept[0].path, "ReplicatedStorage.Remotes.Shelf");
        assert!(p.kept[0].reason.contains("gate deletes only inside a $path, so delete it in Studio"));
        assert_eq!(p.pending_roots, vec![v("ReplicatedStorage.Remotes")]);
        assert!(!p.refuses_land());
    }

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
        // asked of git, never the memo: the tests check what git holds
        let Some(c) = tip(repo, r) else { return BTreeSet::new() };
        String::from_utf8_lossy(&git(repo, &["ls-tree", "--name-only", &c], None).unwrap()).lines().map(String::from).collect()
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

    fn runs() -> usize {
        SPAWNS.with(|n| n.get())
    }

    #[test]
    fn keeping_bases_costs_one_git_run_when_nothing_is_new() {
        let root = scratch("count");
        let o = machine(&root, "a", &root.join("none"), false);
        let repo = o.repo.clone().unwrap();
        let h1 = o.put("one\n").unwrap();
        // h1 is only in the cache: read refs + ids, hash-object, mktree, commit-tree, update-ref
        let n = runs();
        o.keep(&set(&[&h1])).unwrap();
        assert_eq!(runs() - n, 5, "first keep");
        // nothing new: the one read, and the ref stays
        let first = tip(&repo, BASES_REF).unwrap();
        let n = runs();
        o.keep(&set(&[&h1])).unwrap();
        o.keep(&BTreeSet::new()).unwrap();
        assert_eq!(runs() - n, 2, "two keeps with nothing new");
        assert_eq!(tip(&repo, BASES_REF).unwrap(), first);
        // a new id git already has (a committed file): no hash-object
        let h2 = String::from_utf8(git(&repo, &["hash-object", "-w", "--stdin"], Some(b"two\n")).unwrap()).unwrap().trim().to_string();
        let n = runs();
        o.keep(&set(&[&h1, &h2])).unwrap();
        assert_eq!(runs() - n, 4, "keep of a base git has");
        assert_eq!(bases(&repo, BASES_REF), set(&[&h1, &h2]));
        // a ref moved behind serve's back (another worktree's gate) is read again, never cached
        let other = Objects::new(o.dir.clone(), Some(repo.clone()), false);
        let h3 = other.put("three\n").unwrap();
        other.keep(&set(&[&h3])).unwrap();
        o.keep(&set(&[&h1])).unwrap();
        assert_eq!(bases(&repo, BASES_REF), set(&[&h1, &h2, &h3]));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn reading_bases_for_many_ids_does_not_hang_on_full_pipes() {
        let root = scratch("many");
        run(&root, &["init", "-q"]);
        let ids: Vec<String> = (0..20_000u32).map(|i| format!("{i:040x}")).collect();
        let (tx, rx) = std::sync::mpsc::channel();
        let repo = root.clone();
        std::thread::spawn(move || {
            let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
            let _ = tx.send(read_bases(&repo, &refs).map(|(l, r, have)| (l, r, have.len())));
        });
        let got = rx.recv_timeout(Duration::from_secs(120)).expect("read_bases hung");
        assert_eq!(got, Ok((None, None, 0)));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_ref_moved_during_a_keep_is_compared_and_swapped_not_overwritten() {
        let root = scratch("cas-mid");
        let o = machine(&root, "a", &root.join("none"), false);
        let repo = o.repo.clone().unwrap();
        let h0 = o.put("zero\n").unwrap();
        o.keep(&set(&[&h0])).unwrap();
        let hx = hash("x\n");
        let hy = o.put("y\n").unwrap();
        // while this keep fetches hx's text (after it read the ref), another keep moves the ref
        let moved = std::cell::Cell::new(false);
        let get = |h: &str| {
            if !moved.replace(true) {
                let other = Objects::new(o.dir.clone(), Some(repo.clone()), false);
                other.keep(&set(&[&hy])).unwrap();
            }
            (h == hx).then(|| "x\n".to_string())
        };
        union_bases(&repo, &[hx.as_str()], &get).unwrap();
        assert!(moved.get());
        assert_eq!(bases(&repo, BASES_REF), set(&[&h0, &hx, &hy]));
        // three commits, each on the one before: nothing was overwritten
        assert_eq!(run(&repo, &["rev-list", "--count", BASES_REF]), "3");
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
        // too soon to fetch again (the time is set here: a loaded PC can spend FETCH_EVERY on
        // the git work above, and then b rightly fetches)
        *b.last_fetch.lock().unwrap() = Some(Instant::now());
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
        // a 30 s command stopped at 300 ms: well under 30 s even on a loaded PC
        let r = git_net(&root, &["-c", "alias.z=!sleep 30", "z"], Duration::from_millis(300));
        assert!(r.as_ref().is_err_and(|e| e.contains("stopped")), "{r:?}");
        assert!(started.elapsed() < Duration::from_secs(15), "{:?}", started.elapsed());
    }
}

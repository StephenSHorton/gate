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
//! The creation mark (0.6.1, design `docs/design/made-mark.md`): in a place whose `GateMinGate` is
//! 0.6.1 or newer (`PushOpts::mark`), every container and script a push creates carries
//! `GateMade = true` (a swap's new instance inherits the old one's; adopted ones never get it),
//! and those a land creates carry `GateLand` too. That is what lets a land delete outside a
//! `$path`: a dropped group a previous land of the same project delivered there goes whole
//! (`dropGroup`) only when every member is gate-made, landed by this repo, of a class with no
//! state gate can't see, and untouched; anything else is reported under `kept`.
//!
//! Properties (protocol 8, design `docs/design/models.md`): an instance the project gives
//! properties, attributes or tags carries `GateProps`, the values gate last delivered (the base).
//! The plugin reports which of them Studio holds differently (`edited`), and the plan works per
//! key: unedited takes the project's value, edited where the project didn't change stays, edited
//! where the project changed refuses the instance (`--force` sets it). A key with no base is set
//! only if Studio holds the project's value or the class default (`new`, checked by the plugin;
//! `--adopt` sets it anyway). One `props` op per instance, after every create and swap.

use crate::layout::{FolderMsg, Place, PropsMsg, ScriptMsg};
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
    /// Make sure a container exists: created as `class` (marked `GateFolder`, plus `GateMade`
    /// when `made`, and `GateLand` = `land`) if missing; if present, adopted (marked
    /// `GateFolder`, never `GateMade`) when it holds only gate's things, else left alone.
    Dir {
        path: Vec<String>,
        class: String,
        #[serde(skip_serializing_if = "is_false")]
        made: bool,
        /// Only from a land into a marking place.
        #[serde(skip_serializing_if = "Option::is_none")]
        land: Option<String>,
    },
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
        /// A create (`expect` None) in a marking place: the new script gets `GateMade = true`.
        #[serde(skip_serializing_if = "is_false")]
        made: bool,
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
    /// nothing else (gate's own `GateMade` and `GateLand` aside), and whose delivered properties
    /// Studio still holds.
    Rmdir { path: Vec<String>, class: String },
    /// Replace the instance at `path` (of class `from`) with a new one of class `class`, moving
    /// every child of the old one into the new one (they keep their identity), then destroying
    /// the old one. `from` "Folder": a marked Folder with no attributes or tags of its own
    /// becomes a script (`source`, `stamp`). `class` "Folder": a script whose Source equals
    /// `expect`, not open in an editor and carrying nothing but `GateHash` (and gate's own
    /// `GateLand`, `GateMade`), becomes a marked Folder. The new instance inherits the old one's
    /// `GateMade`, never one from the op. Otherwise a script changes class (`source`, `stamp`, `expect`). Either way the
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
        /// As on `Put`: set on the new script; on a new Folder only from a land into a marking
        /// place (as `Dir`).
        #[serde(skip_serializing_if = "Option::is_none")]
        land: Option<String>,
    },
    /// Set properties, attributes and tags of the instance at `path` (of class `class`): every
    /// `expect` is checked first (a tagged value Studio must hold, `{"t":"new"}`: Studio holds
    /// `value` or the class default, unless `adopt`; `{"t":"any"}`: `--force`), then every key is
    /// written with no yield between, then `GateProps` is set to `stamp` (removed when `{}`).
    /// `unset` removes attributes the project no longer has.
    Props { path: Vec<String>, class: String, set: Vec<PropSet>, unset: Vec<PropUnset>, stamp: String, adopt: bool },
    /// Delete a dropped group outside every `$path` (only from `gate land`, only to a plugin
    /// with `madeMark`): `path` is the group's root, `members` everything gate saw in it (root
    /// included, shallow to deep), each with what the plugin must find. The plugin deletes the
    /// root (and so all of it) only if every descendant is a listed member and every member
    /// passes; otherwise nothing, answering `kept`. A 0.6.0 plugin answers "unknown op".
    DropGroup { path: Vec<String>, members: Vec<Member> },
}

/// One instance of a `DropGroup`, as serve saw it.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Member {
    /// A gate script: of class `class`, Source equal to `expect`, `GateLand` equal to `land`.
    Script {
        path: Vec<String>,
        class: String,
        expect: String,
        land: String,
        /// The live text of each `GateProps` key stamped by hash, as serve saw it.
        #[serde(skip_serializing_if = "BTreeMap::is_empty")]
        texts: BTreeMap<String, String>,
    },
    /// A gate container (`GateFolder`) of class `class`, `GateLand` equal to `land`.
    Folder {
        path: Vec<String>,
        class: String,
        land: String,
        #[serde(skip_serializing_if = "BTreeMap::is_empty")]
        texts: BTreeMap<String, String>,
    },
}

fn is_false(b: &bool) -> bool {
    !*b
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
            | Op::DropGroup { path, .. } => path,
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
}

/// Containers Roblox itself makes (by name and class): a land never deletes one, even one gate
/// marked when it adopted it empty. The plugin keeps the same list (a `lib.rs` test checks).
pub(crate) const ROBLOX_MADE: &[&str] = &["StarterPlayerScripts", "StarterCharacterScripts", "Terrain", "Camera", "PlayerScripts", "PlayerGui", "Backpack", "StarterGear"];

/// The classes a `DropGroup` may delete outside a `$path`: ones with no state gate can't see
/// (every edit check compares only what `GateProps` lists, so a moved Part would pass). A
/// `DROP_VALUE_CLASSES` instance counts only when its `GateProps` lists `Value`. The plugin keeps
/// the same lists (a `lib.rs` test checks).
pub(crate) const DROP_CLASSES: &[&str] = &[
    "Folder", "Script", "LocalScript", "ModuleScript", "RemoteEvent", "UnreliableRemoteEvent", "RemoteFunction", "BindableEvent", "BindableFunction", "Configuration",
];
pub(crate) const DROP_VALUE_CLASSES: &[&str] = &["StringValue", "IntValue", "NumberValue", "BoolValue", "Vector3Value", "CFrameValue", "Color3Value", "BrickColorValue", "RayValue"];

/// Why an instance of `class` (with `props`) may not be deleted outside a `$path`, if it may not.
fn drop_class_refusal(class: &str, props: Option<&PropsMsg>) -> Option<String> {
    if DROP_CLASSES.contains(&class) {
        return None;
    }
    let value = props.and_then(|p| props::parse_stamp(&p.stamp)).is_some_and(|s| s.contains_key("Value"));
    if DROP_VALUE_CLASSES.contains(&class) && value {
        return None;
    }
    Some(format!("is a {class}, which may hold Studio edits gate can't see"))
}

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
    /// The paths the previous land delivered (its record's `roots`): what the project dropped
    /// that still stands in the place is deleted when `drop_outside` allows it (`DropGroup`),
    /// else reported under `kept`.
    pub prev_roots: Vec<Vec<String>>,
    /// Which of them were `$path` mounts (record `rootMounts`): one that is a plain node now is
    /// treated the same way.
    pub prev_mounts: Vec<Vec<String>>,
    /// Delete dropped groups outside a `$path` (0.6.1): a land without `--force` of the project
    /// the record was written for, into a place that marks (`PushOpts::mark`), with a plugin
    /// that knows `dropGroup`. Serve decides; false keeps 0.6.0's reporting.
    pub drop_outside: bool,
    /// Every other repo's record roots in the place, `(repoId, root)`: a dropped group that
    /// overlaps one is never deleted.
    pub other_roots: Vec<(String, Vec<String>)>,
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
    /// Mark what this push creates (`GateMade`): the place's `GateMinGate` is
    /// [`crate::MADE_MIN_GATE`] or newer and the plugin knows the mark. Serve decides.
    pub mark: bool,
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

fn git(repo: &Path, args: &[&str], input: Option<&[u8]>) -> Result<Vec<u8>, String> {
    use std::io::Write;
    let mut child = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "never")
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

/// A git command that talks to a remote (fetch, push): no prompts, and stopped after `limit`.
pub(crate) fn git_net(repo: &Path, args: &[&str], limit: Duration) -> Result<(), String> {
    use std::io::Read;
    let mut child = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "never")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("git: {e}"))?;
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait().map_err(|e| format!("git: {e}"))? {
            if status.success() {
                return Ok(());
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
fn tip(repo: &Path, r: &str) -> Option<String> {
    git(repo, &["rev-parse", "--verify", "--quiet", &format!("{r}^{{commit}}")], None)
        .ok()
        .map(|o| String::from_utf8_lossy(&o).trim().to_string())
        .filter(|s| !s.is_empty())
}

/// The base ids a bases commit lists.
fn listed(repo: &Path, commit: Option<&str>) -> Result<BTreeSet<String>, String> {
    let Some(c) = commit else { return Ok(BTreeSet::new()) };
    let out = git(repo, &["ls-tree", "--name-only", c], None)?;
    Ok(String::from_utf8_lossy(&out).lines().map(String::from).collect())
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
fn union_bases(repo: &Path, ids: &[&str], get: &dyn Fn(&str) -> Option<String>) -> Result<(), String> {
    for _ in 0..TRIES {
        let local = tip(repo, BASES_REF);
        let remote = tip(repo, REMOTE_REF);
        let had = listed(repo, local.as_deref())?;
        let mut names = had.clone();
        names.extend(listed(repo, remote.as_deref())?);
        // the remote tip needs to be a parent unless the local tip already has it in its history
        let remote_parent = match (&remote, &local) {
            (Some(r), Some(l)) if r == l => None,
            (Some(r), Some(l)) => {
                let merged = git(repo, &["merge-base", "--is-ancestor", r, l], None).is_ok();
                (!merged).then(|| r.clone())
            }
            (r, _) => r.clone(),
        };
        let new: Vec<&str> = ids.iter().copied().filter(|h| is_blob_id(h) && !names.contains(*h)).collect();
        if !new.is_empty() {
            // One git process answers which of them git already has.
            let query: String = new.iter().map(|h| format!("{h}\n")).collect();
            let answer = git(repo, &["cat-file", "--batch-check=%(objectname)"], Some(query.as_bytes()))?;
            let have: HashSet<String> =
                String::from_utf8_lossy(&answer).lines().filter(|l| !l.ends_with("missing")).map(String::from).collect();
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
        if (names == had && remote_parent.is_none()) || names.is_empty() {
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
        if tip(repo, BASES_REF).is_none() {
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
        let repo = git(folder, &["rev-parse", "--show-toplevel"], None)
            .ok()
            .map(|o| PathBuf::from(String::from_utf8_lossy(&o).trim()));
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
    }))
}

/// The paths in `paths` with none of the others above them.
fn shallowest(paths: &[Vec<String>]) -> BTreeSet<Vec<String>> {
    paths.iter().filter(|g| !paths.iter().any(|a| a.len() < g.len() && g.starts_with(a))).cloned().collect()
}

/// What planning knows about the place, for `plan_drops`.
struct LiveView<'a> {
    desired: &'a Desired,
    live: &'a Place,
    by_path: &'a HashMap<Vec<String>, &'a ScriptMsg>,
    folders: &'a HashMap<Vec<String>, &'a FolderMsg>,
    chain_class: &'a HashMap<Vec<String>, &'a str>,
}

/// One reported instance in a dropped group.
enum Item<'a> {
    Script(&'a ScriptMsg),
    Folder(&'a FolderMsg),
}

/// The deletes outside a `$path` (design `docs/design/made-mark.md` section 5): groups in
/// `zones` the project dropped, each deleted whole (`DropGroup`, into `dels`) when every member
/// is gate-made, landed by this repo, of a class gate sees all of, untouched and nobody else's;
/// otherwise reported under `kept` at the shallowest of gate's own things in it (`gates`), with
/// the first member that keeps it.
fn plan_drops(v: &LiveView, zones: &[&Vec<String>], gates: &[Vec<String>], p: &Provenance, kept: &mut Vec<Refusal>, dels: &mut Vec<Op>) {
    let in_mount = |path: &Vec<String>| v.desired.mounts.iter().any(|m| path.starts_with(m) && path != m);
    let in_zone = |a: &Vec<String>| zones.iter().any(|z| a.starts_with(z));
    let class_at = |a: &Vec<String>| -> Option<&str> {
        v.folders.get(a).map(|f| f.class()).or_else(|| v.by_path.get(a).map(|s| s.class())).or_else(|| v.chain_class.get(a).copied())
    };
    let roblox_made = |a: &Vec<String>| class_at(a).is_some_and(|c| a.last().map(String::as_str) == Some(c) && ROBLOX_MADE.contains(&c));
    // a group's root is one of gate's own things (`gates`), never a person's instance gate only
    // set values on or delivered into: such an instance is never named as the thing to delete
    let gate_at: HashSet<&Vec<String>> = gates.iter().collect();
    let droppable = |a: &Vec<String>| gate_at.contains(a) && in_zone(a) && !v.desired.insts.contains_key(a) && !in_mount(a) && !roblox_made(a);
    let items: Vec<(Vec<String>, Item)> =
        v.live.scripts.values().map(|s| (names(s), Item::Script(s))).chain(v.live.folders.values().map(|f| (f.path(), Item::Folder(f)))).collect();
    // how many reported instances stand at each path
    let mut at: HashMap<&Vec<String>, usize> = HashMap::new();
    for (q, _) in &items {
        *at.entry(q).or_default() += 1;
    }
    let mut groups: BTreeMap<Vec<String>, Vec<(&Vec<String>, &Item)>> = BTreeMap::new();
    for (q, it) in &items {
        if !in_zone(q) || v.desired.insts.contains_key(q) || in_mount(q) {
            continue;
        }
        if let Some(g) = (1..=q.len()).map(|i| q[..i].to_vec()).find(|a| droppable(a)) {
            groups.entry(g).or_default().push((q, it));
        }
    }
    let repo = parse_land_stamp(&p.stamp).map(|(id, _)| id);
    for (g, mut members) in groups {
        members.sort_by(|a, b| a.0.len().cmp(&b.0.len()).then(a.0.cmp(b.0)));
        let gdot = g.join(".");
        let mut list: Vec<Member> = vec![];
        let why: Option<String> = 'why: {
            if !members.iter().any(|(q, _)| **q == g) {
                break 'why Some(format!("removed from the project, but {gdot} isn't gate's; delete it in Studio (ask the person first)"));
            }
            if let Some((id, r)) = p.other_roots.iter().find(|(_, r)| r.starts_with(&g) || g.starts_with(r)) {
                break 'why Some(format!("removed from the project, but another repo's land ({id}) delivers {}; left in place", r.join(".")));
            }
            let paths: HashSet<&Vec<String>> = members.iter().map(|(q, _)| *q).collect();
            for (q, it) in &members {
                let who = if **q == g { "it".to_string() } else { q.join(".") };
                if at[q] > 1 {
                    break 'why Some(format!("removed from the project, but two instances are at {} (duplicated?); delete one in Studio", q.join(".")));
                }
                if let Some(link) = (g.len() + 1..q.len()).map(|i| q[..i].to_vec()).find(|l| !paths.contains(l)) {
                    break 'why Some(format!("removed from the project, but {} isn't gate's; delete {gdot} in Studio (ask the person first)", link.join(".")));
                }
                let (made, gate, class, land, props) = match it {
                    Item::Script(s) => (s.made, s.stamp.is_some(), s.class(), s.land.as_deref(), s.props.as_ref()),
                    Item::Folder(f) => (f.made, f.gate, f.class(), f.land.as_deref(), f.props.as_ref()),
                };
                if !gate {
                    break 'why Some(format!("removed from the project, but {} isn't gate's; delete {gdot} in Studio (ask the person first)", q.join(".")));
                }
                if !made {
                    break 'why Some(format!(
                        "removed from the project; {who} was made before this place's GateMinGate reached {} (or adopted), so gate can't tell it is its own: delete {gdot} in Studio (ask the person first)",
                        crate::MADE_MIN_GATE
                    ));
                }
                if let Some(why) = drop_class_refusal(class, props) {
                    break 'why Some(format!("removed from the project, but {} {why}; delete {gdot} in Studio (ask the person first)", q.join(".")));
                }
                let Some(land) = land.filter(|l| repo.is_some() && parse_land_stamp(l).map(|(id, _)| id) == repo) else {
                    break 'why Some(format!(
                        "removed from the project, but {} wasn't delivered by a land of this repo (a plain push, or another repo); delete {gdot} in Studio (ask the person first)",
                        q.join(".")
                    ));
                };
                if let Some(why) = p.foreign.get(land) {
                    break 'why Some(format!("removed from the project, but {}: {why}; left in place", q.join(".")));
                }
                if let Item::Folder(f) = it {
                    if f.foreign {
                        break 'why Some(format!("removed from the project, but {} holds or carries things gate didn't write; left in place", q.join(".")));
                    }
                }
                let edited = edited_keys(props).unwrap_or_default();
                let script_edited = matches!(it, Item::Script(s) if !s.stamp.as_deref().is_some_and(|st| stamp_matches(st, &s.source)));
                if !edited.is_empty() || script_edited {
                    let what = if edited.is_empty() { "its text".to_string() } else { edited.join(", ") };
                    break 'why Some(format!("removed from the project, but {}: {what} edited in Studio; left in place", q.join(".")));
                }
                // the live text of every key stamped by hash, for the plugin to compare again
                let texts: BTreeMap<String, String> = props
                    .map(|pm| {
                        let base = props::parse_stamp(&pm.stamp).unwrap_or_default();
                        base.iter().filter(|(_, b)| b["t"] == "hash").filter_map(|(k, _)| pm.texts.get(k).map(|t| (k.clone(), t.clone()))).collect()
                    })
                    .unwrap_or_default();
                list.push(match it {
                    Item::Script(s) => Member::Script { path: q.to_vec(), class: class.into(), expect: s.source.clone(), land: land.into(), texts },
                    Item::Folder(_) => Member::Folder { path: q.to_vec(), class: class.into(), land: land.into(), texts },
                });
            }
            None
        };
        match why {
            None => dels.push(Op::DropGroup { path: g, members: list }),
            Some(why) => {
                let mine: Vec<Vec<String>> = gates.iter().filter(|q| q.starts_with(&g)).cloned().collect();
                for q in shallowest(&mine) {
                    kept.push(Refusal { path: q.join("."), reason: why.clone(), ..Default::default() });
                }
            }
        }
    }
}

fn names(s: &ScriptMsg) -> Vec<String> {
    s.chain.iter().map(|l| l.name.clone()).collect()
}

/// The plan for one push. `live` is the mirror's view of the place.
pub fn plan(desired: &Desired, live: &Place, objects: &Objects, opts: PushOpts) -> PlanOut {
    plan_with(desired, live, objects, opts, None)
}

/// The plan for one push; `prov` (a `gate land` only) stamps what it writes and keeps it off
/// scripts other lands wrote from history it lacks.
pub fn plan_with(desired: &Desired, live: &Place, objects: &Objects, opts: PushOpts, prov: Option<&Provenance>) -> PlanOut {
    let mut out = PlanOut::default();
    let land = prov.map(|p| p.stamp.clone());
    // GateLand on containers only while marking (a place below 0.6.1 may hold gates that don't
    // know it on a folder)
    let mark_land = land.clone().filter(|_| opts.mark);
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
    // reported folders by path; prefer gate's when names repeat
    let mut folders: HashMap<Vec<String>, &FolderMsg> = HashMap::new();
    for f in live.folders.values() {
        let p = f.path();
        for i in 1..=p.len() {
            known.insert(p[..i].to_vec());
        }
        if folders.get(&p).is_none_or(|old| !old.gate && f.gate) {
            folders.insert(p, f);
        }
    }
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
                        land: mark_land.clone(),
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
                out.ops.push(Op::Dir { path: path.clone(), class: want.class.clone(), made: opts.mark, land: mark_land.clone() });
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
            made: opts.mark && expect.is_none(),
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
    for (path, want) in &desired.insts {
        let dotted = path.join(".");
        if refused_now.contains(&dotted) {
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
        if want.props.is_empty() && live.is_none() {
            continue;
        }
        match plan_props(path, want, live, opts) {
            Ok(Some(op)) => prop_ops.push(op),
            Ok(None) => {}
            Err(why) => out.refused.push(Refusal { path: dotted, reason: why, ..Default::default() }),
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
    for f in by_depth {
        let p = f.path();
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
                .filter(|f| f.gate && !(f.path().last().map(String::as_str) == Some(f.class()) && ROBLOX_MADE.contains(&f.class())))
                .map(|f| f.path()),
        )
        .filter(|p| !desired.insts.contains_key(p) && !in_mount(p) && zones.iter().any(|z| p.starts_with(z)))
        .collect();
    out.pending_roots = zones.iter().filter(|z| gates.iter().any(|g| g.starts_with(z))).map(|z| (*z).clone()).collect();
    match prov.filter(|p| p.drop_outside) {
        // 0.6.1: gate-made groups go whole; the rest is reported with what keeps it
        Some(p) => {
            let view = LiveView { desired, live, by_path: &by_path, folders: &folders, chain_class: &chain_class };
            plan_drops(&view, &zones, &gates, p, &mut out.kept, &mut dels);
        }
        None => {
            for g in shallowest(&gates) {
                out.kept.push(Refusal {
                    path: g.join("."),
                    reason: "removed from the project; gate deletes only inside a $path, so delete it in Studio (ask the person first)".into(),
                    ..Default::default()
                });
            }
        }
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
    // files in node_modules (READMEs, typings, licences) aren't worth listing
    out.skipped = desired
        .skipped
        .iter()
        .filter(|f| !f.components().any(|c| c.as_os_str() == "node_modules"))
        .map(|f| f.strip_prefix(&desired.root).unwrap_or(f).to_string_lossy().replace('\\', "/"))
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
                .upsert(ScriptMsg { id: *id, chain, run_context: None, stamp: stamp.clone(), land: None, source: src.to_string(), props: None, made: false })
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
                    Op::Swap { from, class, .. } => return format!("swap {from}->{class} {}", o.path().join(".")),
                    Op::DropGroup { .. } => "dropGroup",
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
            place.upsert_folder(FolderMsg { id: *id, chain, gate: *gate, foreign: *foreign, extras: *extras, props: None, made: false, land: None }).unwrap();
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
        let p = plan(&want("b"), &live(&["Value"]), &o, PushOpts { force: true, adopt: false, mark: false });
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
        let p = plan(&d, &l, &o, PushOpts { force: true, adopt: false, mark: false });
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
        let p = plan(&d, &l, &o, PushOpts { force: true, adopt: false, mark: false });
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
        let p = plan(&d, &l, &o, PushOpts { force: true, adopt: false, mark: false });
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
        l.upsert_folder(FolderMsg { id: 2, chain, gate: true, foreign: false, extras: false, props: edited_props("@Kind", true), made: false, land: None }).unwrap();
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
        let p = plan(&d, &l, &o, PushOpts { adopt: false, force: true, mark: false });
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
        let p = plan(&d, &l, &o, PushOpts { adopt: true, force: true, mark: false });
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
        let p = plan(&d, &l, &o, PushOpts { adopt: false, force: true, mark: false });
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
        let p = plan(&d, &l, &o, PushOpts { adopt: false, force: true, mark: false });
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
                Op::Del { path, .. } | Op::Rmdir { path, .. } | Op::Swap { path, .. } | Op::Props { path, .. } | Op::DropGroup { path, .. } => format!("del {}", path.join(".")),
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
        let prov = Provenance { stamp: "r:tip".into(), foreign: [("r:other".to_string(), "was landed by PC-B".to_string())].into(), prev_roots: vec![], prev_mounts: vec![], ..Default::default() };
        let p = plan_with(&d, &l, &o, PushOpts::default(), Some(&prov));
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
        let prov = Provenance { stamp: "r:tip".into(), foreign: [("x:1".to_string(), "was landed from another repo".to_string())].into(), prev_roots: vec![], prev_mounts: vec![], ..Default::default() };
        let p = plan_with(&d, &l, &o, PushOpts::default(), Some(&prov));
        assert!(p.ops.is_empty(), "{:?}", p.ops);
        assert_eq!(p.provenance, 2);
        // without the land's check both swap, and the script swap carries the stamp
        let p = plan_with(&d, &l, &o, PushOpts::default(), Some(&Provenance { stamp: "r:tip".into(), foreign: Default::default(), prev_roots: vec![], prev_mounts: vec![], ..Default::default() }));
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
        let p = plan(&d, &l, &o, PushOpts { adopt: true, force: false, mark: false });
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
        let prov = Provenance { stamp: "r:tip".into(), foreign: Default::default(), prev_roots: vec![v("ServerStorage.Templates")], prev_mounts: vec![], ..Default::default() };
        let p = plan_with(&d, &l, &o, PushOpts::default(), Some(&prov));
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
        let prov = |roots: &[&str]| Provenance { stamp: "r:tip".into(), foreign: Default::default(), prev_roots: roots.iter().map(|r| v(r)).collect(), prev_mounts: vec![], ..Default::default() };
        let dels = |p: &PlanOut| p.ops.iter().filter(|o| matches!(o, Op::Del { .. } | Op::Rmdir { .. })).count();
        // a dropped gate folder (and a gate-marked Sky 0.5.0 may have adopted): reported, kept
        let src = "return 1
";
        let l = live(&[(3, "ReplicatedStorage.Remotes.Mod", "ModuleScript", src, Some(o.put(src).unwrap()))]);
        let mut l = with_folders(l, &[(4, "ReplicatedStorage.Remotes", true, false), (5, "Lighting.Sky", true, false)]);
        l.folders.get_mut(&5).unwrap().chain[1].class = "Sky".into();
        let p = plan_with(&d, &l, &o, PushOpts::default(), Some(&prov(&["ReplicatedStorage.Remotes", "ReplicatedStorage.Remotes.Mod", "Lighting.Sky"])));
        assert_eq!(dels(&p), 0, "{:?}", p.ops);
        assert_eq!(p.pending_roots, vec![v("ReplicatedStorage.Remotes"), v("ReplicatedStorage.Remotes.Mod"), v("Lighting.Sky")]);
        assert_eq!(p.kept.iter().map(|k| k.path.as_str()).collect::<Vec<_>>(), vec!["Lighting.Sky", "ReplicatedStorage.Remotes"]);
        assert!(p.kept[0].reason.contains("delete it in Studio"));
        assert!(!p.refuses_land());
        // once a person deleted them, nothing is pending
        let p = plan_with(&d, &Place::default(), &o, PushOpts::default(), Some(&prov(&["ReplicatedStorage.Remotes", "Lighting.Sky"])));
        assert!(p.pending_roots.is_empty() && p.kept.is_empty());
        // a Roblox container and a person's instance gate only set values on: never listed
        let mut l = with_folders(Place::default(), &[(6, "StarterPlayer.StarterPlayerScripts", true, false), (7, "Workspace.SpawnLocation", false, false)]);
        l.folders.get_mut(&6).unwrap().chain[1].class = "StarterPlayerScripts".into();
        let p = plan_with(&d, &l, &o, PushOpts::default(), Some(&prov(&["StarterPlayer.StarterPlayerScripts", "Workspace.SpawnLocation"])));
        assert!(p.kept.is_empty() && p.pending_roots.is_empty(), "{:?}", p.kept);
        // a former $path that is a plain node now: what it delivered is listed and stays pending
        let mut d2 = desired(&[("ReplicatedStorage.TS", "Folder", None)]);
        d2.mounts = vec![v("ReplicatedStorage.TS.Shared")];
        let l = live(&[(8, "ReplicatedStorage.TS.Client.Foo", "LocalScript", src, Some(o.put(src).unwrap()))]);
        let pm = Provenance { prev_mounts: vec![v("ReplicatedStorage.TS")], ..prov(&["ReplicatedStorage.TS"]) };
        let p = plan_with(&d2, &l, &o, PushOpts::default(), Some(&pm));
        assert_eq!(dels(&p), 0);
        assert_eq!(p.kept.iter().map(|k| k.path.as_str()).collect::<Vec<_>>(), vec!["ReplicatedStorage.TS.Client.Foo"]);
        assert_eq!(p.pending_roots, vec![v("ReplicatedStorage.TS")]);
    }

    // ---- 0.6.1: deletes outside a $path (design docs/design/made-mark.md) ----

    /// This repo's land stamp, and another repo's.
    const MINE: &str = "abc123:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const THEIRS: &str = "zzz999:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn chain_to(p: &str, id: u64, class: &str) -> Vec<Link> {
        let parts: Vec<&str> = p.split('.').collect();
        parts
            .iter()
            .enumerate()
            .map(|(i, n)| Link {
                id: if i + 1 == parts.len() { id } else { 1000 + i as u64 },
                name: n.to_string(),
                class: if i + 1 == parts.len() { class.to_string() } else if i == 0 { n.to_string() } else { "Folder".into() },
            })
            .collect()
    }

    /// A stamped, clean script gate made (`made`) and a land wrote (`land`).
    fn m_script(place: &mut Place, o: &Objects, id: u64, p: &str, src: &str, made: bool, land: Option<&str>) {
        let s = ScriptMsg {
            id,
            chain: chain_to(p, id, "ModuleScript"),
            run_context: None,
            stamp: Some(o.put(src).unwrap()),
            land: land.map(String::from),
            source: src.into(),
            props: None,
            made,
        };
        place.upsert(s).unwrap();
    }

    /// A reported gate container of `class`.
    fn m_folder(place: &mut Place, id: u64, p: &str, class: &str, made: bool, land: Option<&str>) {
        let f = FolderMsg { id, chain: chain_to(p, id, class), gate: true, foreign: false, extras: false, props: None, made, land: land.map(String::from) };
        place.upsert_folder(f).unwrap();
    }

    fn drop_prov(roots: &[&str]) -> Provenance {
        Provenance { stamp: MINE.into(), prev_roots: roots.iter().map(|r| v(r)).collect(), drop_outside: true, ..Default::default() }
    }

    /// (root, member paths) of every DropGroup.
    fn drops(p: &PlanOut) -> Vec<(String, Vec<String>)> {
        p.ops
            .iter()
            .filter_map(|o| match o {
                Op::DropGroup { path, members } => Some((
                    path.join("."),
                    members
                        .iter()
                        .map(|m| match m {
                            Member::Script { path, .. } | Member::Folder { path, .. } => path.join("."),
                        })
                        .collect(),
                )),
                _ => None,
            })
            .collect()
    }

    /// `ReplicatedStorage.Old` (a Folder) holding a RemoteEvent `Net` and a script `Client`,
    /// all gate-made and landed by this repo.
    fn old_group(o: &Objects) -> Place {
        let mut l = Place::default();
        m_folder(&mut l, 1, "ReplicatedStorage.Old", "Folder", true, Some(MINE));
        m_folder(&mut l, 2, "ReplicatedStorage.Old.Net", "RemoteEvent", true, Some(MINE));
        m_script(&mut l, o, 3, "ReplicatedStorage.Old.Client", "return {}\n", true, Some(MINE));
        l
    }

    #[test]
    fn made_groups_outside_a_path_drop_whole() {
        let o = objects();
        let d = desired(&[]);
        let p = plan_with(&d, &old_group(&o), &o, PushOpts::default(), Some(&drop_prov(&["ReplicatedStorage.Old"])));
        assert_eq!(drops(&p), vec![("ReplicatedStorage.Old".to_string(), vec!["ReplicatedStorage.Old".to_string(), "ReplicatedStorage.Old.Client".into(), "ReplicatedStorage.Old.Net".into()])]);
        assert_eq!(p.ops.len(), 1, "{:?}", p.ops);
        let Op::DropGroup { members, .. } = &p.ops[0] else { unreachable!() };
        assert!(matches!(&members[1], Member::Script { expect, land, class, .. } if expect == "return {}\n" && land == MINE && class == "ModuleScript"));
        assert!(matches!(&members[2], Member::Folder { class, .. } if class == "RemoteEvent"));
        assert!(p.kept.is_empty(), "{:?}", p.kept);
        // pending until a land sees the zone empty
        assert_eq!(p.pending_roots, vec![v("ReplicatedStorage.Old")]);
        assert!(!p.refuses_land());
        let p = plan_with(&d, &Place::default(), &o, PushOpts::default(), Some(&drop_prov(&["ReplicatedStorage.Old"])));
        assert!(p.ops.is_empty() && p.pending_roots.is_empty() && p.kept.is_empty());
        // the op's wire shape
        let j = serde_json::to_value(&plan_with(&d, &old_group(&o), &o, PushOpts::default(), Some(&drop_prov(&["ReplicatedStorage.Old"]))).ops[0]).unwrap();
        assert_eq!(j["op"], "dropGroup");
        assert_eq!(j["members"][0], serde_json::json!({"kind": "folder", "path": ["ReplicatedStorage", "Old"], "class": "Folder", "land": MINE}));
        assert_eq!(j["members"][1]["kind"], "script");
    }

    #[test]
    fn one_unmarked_member_keeps_the_group() {
        let o = objects();
        let d = desired(&[]);
        let mut l = old_group(&o);
        l.scripts.get_mut(&3).unwrap().made = false;
        let p = plan_with(&d, &l, &o, PushOpts::default(), Some(&drop_prov(&["ReplicatedStorage.Old"])));
        assert!(p.ops.is_empty(), "{:?}", p.ops);
        assert_eq!(p.kept.len(), 1);
        assert_eq!(p.kept[0].path, "ReplicatedStorage.Old");
        assert!(p.kept[0].reason.contains("ReplicatedStorage.Old.Client was made before this place's GateMinGate reached 0.6.1"), "{}", p.kept[0].reason);
        assert_eq!(p.pending_roots, vec![v("ReplicatedStorage.Old")]);
        assert!(!p.refuses_land());
    }

    #[test]
    fn an_adopted_sky_is_never_dropped() {
        let o = objects();
        let d = desired(&[]);
        let mut l = Place::default();
        m_folder(&mut l, 5, "Lighting.Sky", "Sky", false, None);
        let p = plan_with(&d, &l, &o, PushOpts::default(), Some(&drop_prov(&["Lighting.Sky"])));
        assert!(p.ops.is_empty());
        assert_eq!(p.kept.len(), 1);
        assert!(p.kept[0].path == "Lighting.Sky" && p.kept[0].reason.contains("it was made before"), "{:?}", p.kept);
        // marked or not, a Sky is a class gate can't see all of
        l.folders.get_mut(&5).unwrap().made = true;
        l.folders.get_mut(&5).unwrap().land = Some(MINE.into());
        let p = plan_with(&d, &l, &o, PushOpts::default(), Some(&drop_prov(&["Lighting.Sky"])));
        assert!(p.ops.is_empty() && p.kept[0].reason.contains("is a Sky, which may hold Studio edits gate can't see"), "{:?}", p.kept);
    }

    #[test]
    fn outside_groups_keep_for_every_reason() {
        let o = objects();
        let d = desired(&[]);
        type Case = (&'static str, &'static str, fn(&mut Place, &Objects, &mut Provenance));
        let cases: Vec<Case> = vec![
            ("edited script", "Client: its text edited in Studio", |l, _, _| l.scripts.get_mut(&3).unwrap().source = "return 1\n".into()),
            ("edited folder value", "Net: @Kind edited in Studio", |l, _, _| {
                l.folders.get_mut(&2).unwrap().props = Some(PropsMsg { stamp: r#"{"@Kind":{"t":"str","v":"x"}}"#.into(), edited: vec!["@Kind".into()], ..Default::default() });
            }),
            ("long text not reported", "Note: Value edited in Studio", |l, _, _| {
                m_folder(l, 4, "ReplicatedStorage.Old.Note", "StringValue", true, Some(MINE));
                l.folders.get_mut(&4).unwrap().props = Some(PropsMsg { stamp: format!(r#"{{"Value":{{"t":"hash","v":"{}"}}}}"#, hash("long")), ..Default::default() });
            }),
            ("foreign folder", "Net holds or carries things gate didn't write", |l, _, _| l.folders.get_mut(&2).unwrap().foreign = true),
            ("props-only instance", "Old.Lamp isn't gate's", |l, _, _| {
                m_folder(l, 4, "ReplicatedStorage.Old.Lamp", "Configuration", false, None);
                l.folders.get_mut(&4).unwrap().gate = false;
            }),
            ("duplicate", "two instances are at ReplicatedStorage.Old.Client", |l, o, _| m_script(l, o, 4, "ReplicatedStorage.Old.Client", "return {}\n", true, Some(MINE))),
            ("unreported link", "ReplicatedStorage.Old.Mid isn't gate's", |l, o, _| m_script(l, o, 4, "ReplicatedStorage.Old.Mid.Deep", "return {}\n", true, Some(MINE))),
            ("a Part", "Pad is a Part, which may hold Studio edits", |l, _, _| m_folder(l, 4, "ReplicatedStorage.Old.Pad", "Part", true, Some(MINE))),
            ("a value without Value", "Note is a StringValue", |l, _, _| m_folder(l, 4, "ReplicatedStorage.Old.Note", "StringValue", true, Some(MINE))),
            ("plain push", "Client wasn't delivered by a land of this repo", |l, _, _| l.scripts.get_mut(&3).unwrap().land = None),
            ("another repo's", "Net wasn't delivered by a land of this repo", |l, _, _| l.folders.get_mut(&2).unwrap().land = Some(THEIRS.into())),
            ("another repo's root", "another repo's land (zzz999) delivers ReplicatedStorage.Old.Net", |_, _, p| p.other_roots = vec![("zzz999".into(), v("ReplicatedStorage.Old.Net"))]),
        ];
        for (name, want, setup) in cases {
            let mut l = old_group(&o);
            let mut prov = drop_prov(&["ReplicatedStorage.Old"]);
            setup(&mut l, &o, &mut prov);
            let p = plan_with(&d, &l, &o, PushOpts::default(), Some(&prov));
            assert!(drops(&p).is_empty(), "{name}: {:?}", p.ops);
            assert!(p.kept.iter().any(|k| k.reason.contains(want)), "{name}: wanted {want:?} in {:?}", p.kept);
            assert!(!p.refuses_land(), "{name}");
            assert_eq!(p.pending_roots, vec![v("ReplicatedStorage.Old")], "{name}");
        }
        // a value whose Value gate delivered goes with the group
        let mut l = old_group(&o);
        m_folder(&mut l, 4, "ReplicatedStorage.Old.Note", "StringValue", true, Some(MINE));
        l.folders.get_mut(&4).unwrap().props = Some(PropsMsg { stamp: r#"{"Value":{"t":"str","v":"x"}}"#.into(), ..Default::default() });
        let p = plan_with(&d, &l, &o, PushOpts::default(), Some(&drop_prov(&["ReplicatedStorage.Old"])));
        assert_eq!(drops(&p).len(), 1, "{:?}", p.kept);
        // a long one, with the text serve saw for the plugin to compare again
        l.folders.get_mut(&4).unwrap().props = Some(PropsMsg {
            stamp: format!(r#"{{"Value":{{"t":"hash","v":"{}"}}}}"#, hash("long")),
            texts: [("Value".to_string(), "long".to_string())].into(),
            ..Default::default()
        });
        let p = plan_with(&d, &l, &o, PushOpts::default(), Some(&drop_prov(&["ReplicatedStorage.Old"])));
        let Some(Op::DropGroup { members, .. }) = p.ops.first() else { panic!("{:?}", p.kept) };
        assert!(members.iter().any(|m| matches!(m, Member::Folder { texts, .. } if texts.get("Value").map(String::as_str) == Some("long"))));
    }

    #[test]
    fn outside_force_changes_nothing() {
        let o = objects();
        let d = desired(&[]);
        let mut l = old_group(&o);
        l.scripts.get_mut(&3).unwrap().source = "return 1\n".into();
        let p = plan_with(&d, &l, &o, PushOpts { force: true, adopt: true, mark: true }, Some(&drop_prov(&["ReplicatedStorage.Old"])));
        assert!(drops(&p).is_empty() && p.kept[0].reason.contains("edited in Studio"), "{:?}", p.kept);
    }

    #[test]
    fn another_lands_script_in_a_dropped_group_keeps_it() {
        let o = objects();
        let d = desired(&[]);
        let stale = "abc123:cccccccccccccccccccccccccccccccccccccccc";
        let mut l = old_group(&o);
        l.scripts.get_mut(&3).unwrap().land = Some(stale.into());
        let mut prov = drop_prov(&["ReplicatedStorage.Old"]);
        prov.foreign.insert(stale.into(), "was landed by PC-B from a commit main doesn't contain".into());
        let p = plan_with(&d, &l, &o, PushOpts::default(), Some(&prov));
        assert!(p.ops.is_empty());
        assert!(p.kept[0].reason.contains("was landed by PC-B"), "{:?}", p.kept);
        assert_eq!((p.provenance, p.refuses_land()), (0, false));
    }

    #[test]
    fn a_persons_instance_at_a_dropped_node_is_never_the_group() {
        let o = objects();
        let d = desired(&[]);
        // a person's Part gate only set values on (props-only, gate=false), holding a script a
        // land made; and an unreported Model of a person's holding another
        let mut l = Place::default();
        m_folder(&mut l, 1, "Workspace.Baseplate", "Part", false, None);
        l.folders.get_mut(&1).unwrap().gate = false;
        m_script(&mut l, &o, 2, "Workspace.Baseplate.Spin", "return 1
", true, Some(MINE));
        l.scripts.get_mut(&2).unwrap().chain[1].class = "Part".into();
        m_script(&mut l, &o, 3, "Workspace.Map.Run", "return 2
", true, Some(MINE));
        l.scripts.get_mut(&3).unwrap().chain[1].class = "Model".into();
        let prov = drop_prov(&["Workspace.Baseplate", "Workspace.Map"]);
        let p = plan_with(&d, &l, &o, PushOpts::default(), Some(&prov));
        // gate's own scripts go; the person's Part and Model are never named
        assert_eq!(drops(&p), vec![("Workspace.Baseplate.Spin".to_string(), vec!["Workspace.Baseplate.Spin".to_string()]), ("Workspace.Map.Run".into(), vec!["Workspace.Map.Run".into()])]);
        assert!(p.kept.is_empty(), "{:?}", p.kept);
        // kept, only gate's own script is named, never the person's instance it is in
        l.scripts.get_mut(&2).unwrap().source = "return 9
".into();
        l.scripts.get_mut(&3).unwrap().made = false;
        let p = plan_with(&d, &l, &o, PushOpts::default(), Some(&prov));
        assert!(drops(&p).is_empty(), "{:?}", p.ops);
        assert_eq!(p.kept.iter().map(|k| k.path.as_str()).collect::<Vec<_>>(), vec!["Workspace.Baseplate.Spin", "Workspace.Map.Run"]);
        for k in &p.kept {
            assert!(!k.reason.contains("delete Workspace.Baseplate ") && !k.reason.contains("delete Workspace.Baseplate in") && !k.reason.contains("delete Workspace.Map ") && !k.reason.contains("delete Workspace.Map in"), "{:?}", k);
            assert!(!k.reason.contains("isn't gate's"), "{:?}", k);
        }
        assert!(p.kept[0].reason.contains("edited in Studio"), "{:?}", p.kept);
        assert!(p.kept[1].reason.contains("delete Workspace.Map.Run in Studio"), "{:?}", p.kept);
    }

    #[test]
    fn roblox_containers_are_never_a_group() {
        let o = objects();
        let d = desired(&[]);
        let mut l = Place::default();
        m_folder(&mut l, 1, "StarterPlayer.StarterPlayerScripts", "StarterPlayerScripts", false, None);
        m_script(&mut l, &o, 2, "StarterPlayer.StarterPlayerScripts.A", "return 1\n", true, Some(MINE));
        m_script(&mut l, &o, 3, "StarterPlayer.StarterPlayerScripts.B", "return 2\n", true, Some(MINE));
        l.scripts.get_mut(&2).unwrap().chain[1].class = "StarterPlayerScripts".into();
        l.scripts.get_mut(&3).unwrap().chain[1].class = "StarterPlayerScripts".into();
        let p = plan_with(&d, &l, &o, PushOpts::default(), Some(&drop_prov(&["StarterPlayer.StarterPlayerScripts"])));
        let roots: Vec<String> = drops(&p).into_iter().map(|(r, _)| r).collect();
        assert_eq!(roots, vec!["StarterPlayer.StarterPlayerScripts.A", "StarterPlayer.StarterPlayerScripts.B"]);
        assert!(p.kept.is_empty(), "{:?}", p.kept);
    }

    #[test]
    fn former_mount_now_a_node_drops_its_children() {
        let o = objects();
        let mut d = desired(&[("ReplicatedStorage.TS", "Folder", None)]);
        d.mounts = vec![v("ReplicatedStorage.TS.Shared")];
        let mut l = Place::default();
        m_folder(&mut l, 1, "ReplicatedStorage.TS", "Folder", true, Some(MINE));
        m_folder(&mut l, 2, "ReplicatedStorage.TS.Client", "Folder", true, Some(MINE));
        m_script(&mut l, &o, 3, "ReplicatedStorage.TS.Client.Foo", "return 1\n", true, Some(MINE));
        let prov = Provenance { prev_mounts: vec![v("ReplicatedStorage.TS")], ..drop_prov(&["ReplicatedStorage.TS"]) };
        let p = plan_with(&d, &l, &o, PushOpts::default(), Some(&prov));
        assert_eq!(drops(&p), vec![("ReplicatedStorage.TS.Client".to_string(), vec!["ReplicatedStorage.TS.Client".to_string(), "ReplicatedStorage.TS.Client.Foo".into()])]);
        assert!(!p.ops.iter().any(|o| o.path() == v("ReplicatedStorage.TS").as_slice()), "{:?}", p.ops);
    }

    #[test]
    fn no_drop_without_drop_outside() {
        let o = objects();
        let d = desired(&[]);
        let l = old_group(&o);
        let off = Provenance { drop_outside: false, ..drop_prov(&["ReplicatedStorage.Old"]) };
        let p = plan_with(&d, &l, &o, PushOpts::default(), Some(&off));
        assert!(p.ops.is_empty(), "{:?}", p.ops);
        assert_eq!(p.kept.len(), 1);
        assert_eq!(p.kept[0].reason, "removed from the project; gate deletes only inside a $path, so delete it in Studio (ask the person first)");
        // a plain push has no zones at all
        let p = plan(&d, &l, &o, PushOpts { mark: true, ..Default::default() });
        assert!(p.ops.is_empty() && p.kept.is_empty() && p.pending_roots.is_empty(), "{:?}", p.ops);
    }

    #[test]
    fn creates_carry_made_only_when_marking() {
        let o = objects();
        let d = desired(&[("ReplicatedStorage.TS", "Folder", None), ("ReplicatedStorage.TS.A", "ModuleScript", Some("new a")), ("ReplicatedStorage.TS.B", "ModuleScript", Some("new b"))]);
        let l = live(&[(1, "ReplicatedStorage.TS.B", "ModuleScript", "old b", Some(o.put("old b").unwrap()))]);
        let land = Provenance { stamp: MINE.into(), ..Default::default() };
        let summary = |p: &PlanOut| -> Vec<String> {
            p.ops
                .iter()
                .map(|op| match op {
                    Op::Dir { path, made, land, .. } => format!("dir {} {made} {:?}", path.join("."), land.is_some()),
                    Op::Put { path, made, expect, .. } => format!("put {} {made} {}", path.join("."), expect.is_none()),
                    other => format!("{other:?}"),
                })
                .collect()
        };
        // ReplicatedStorage.TS is known only through B's chain: a dir finds and reports it
        let p = plan_with(&d, &l, &o, PushOpts { mark: true, ..Default::default() }, Some(&land));
        assert_eq!(summary(&p), vec!["dir ReplicatedStorage.TS true true", "put ReplicatedStorage.TS.A true true", "put ReplicatedStorage.TS.B false false"]);
        let p = plan(&d, &l, &o, PushOpts { mark: true, ..Default::default() });
        assert_eq!(summary(&p), vec!["dir ReplicatedStorage.TS true false", "put ReplicatedStorage.TS.A true true", "put ReplicatedStorage.TS.B false false"]);
        let p = plan_with(&d, &l, &o, PushOpts::default(), Some(&land));
        assert_eq!(summary(&p), vec!["dir ReplicatedStorage.TS false false", "put ReplicatedStorage.TS.A false true", "put ReplicatedStorage.TS.B false false"]);
        // on the wire: absent when false
        let j = serde_json::to_string(&p.ops).unwrap();
        assert!(!j.contains("made"), "{j}");
    }

    #[test]
    fn a_made_folder_inside_a_mount_is_rmdired_as_before() {
        let o = objects();
        let d = desired(&[]);
        let mut l = Place::default();
        m_folder(&mut l, 1, "ReplicatedStorage.TS.Old", "Folder", true, Some(MINE));
        let p = plan_with(&d, &l, &o, PushOpts::default(), Some(&drop_prov(&[])));
        assert_eq!(kinds(&p), vec!["rmdir ReplicatedStorage.TS.Old"]);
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
        listed(repo, tip(repo, r).as_deref()).unwrap()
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

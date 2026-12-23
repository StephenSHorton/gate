//! The three-way merge `gate land` plans for a unit in the shared place (design `world.md` 5.2,
//! W4): **base** is the file the last land delivered (git has it: the stamp names its blob),
//! **ours** is main's file, **live** the shared place's serialization now. All three are read
//! pruned (derived subtrees left out) and keyed by `GateId`.
//!
//! Only what ours changed against base is written, each op a compare-and-swap expecting the
//! value live holds now; what live changed and ours didn't is kept (a person's edit). A property
//! (or attribute, the tag set, the name, the parent) that both changed to different values is a
//! **conflict**: the land refuses it with three values, before anything is written.
//!
//! - **Engine settle noise:** every compare that reads live (base against live, ours against
//!   live, a replace's or delete's look for live edits, the read-back) takes an assembly CFrame
//!   (`tree::SETTLED_CFRAMES`) within `tree::SETTLE_POSITION` studs and `tree::SETTLE_ROTATION`
//!   per rotation entry as the same value: Studio re-solves a welded unanchored part when a joint
//!   is toggled, and `PivotTo` leaves ulps, and neither is a person's edit. Base against ours
//!   stays exact (a small edit in main still lands), and so do fingerprints. The cost: a person's
//!   live edit under that tolerance, on a part this land moves, is overwritten without a clash.
//!   [`merge_exact`] (`gate world merge`, where live is a git file too) turns the tolerance off.
//! - **New in ours, new in live** (a person's hand-added part that reached the copy): an
//!   instance new in ours and one without a `GateId` in live, under the same parent, with the
//!   same `Name` and `ClassName`, unique on both sides, are the same instance added twice
//!   (`pair`): equal properties merge, different ones conflict (no base), and the live one takes
//!   ours' id. Without this the land would insert it a second time.
//! - **Deleted in ours:** deleted only when the live instance and everything under it is as base
//!   left it (no person's edit, no instance a person added under it); else refused. Attributes a
//!   `ProceduralModel`'s generator added or dropped since base ([`Made`]) are no one's edit, here,
//!   where a `replace` looks for edits it would lose, and against main's own value for that
//!   attribute (main's goes, a compare-and-swap over the generator's).
//! - **Changed in ours, deleted live:** refused, never resurrected.
//! - **A moved model:** `WorldPivotData` is how a `Model`'s scriptable `WorldPivot` serializes, so
//!   it lands as a `set` of `WorldPivot` (which moves nothing: the parts' `CFrame`s are their own
//!   ops). On a `ProceduralModel` it lands as a `pivot` op, which moves what the model generated
//!   too. The engine's caches (`tree::CACHES`) are never compared.
//! - **A property a plugin can't set** (or one in a chunk gate can't decode, compared by its
//!   bytes): delivered by `replace` (ours' instance, the live children moved across), only when
//!   the live instance equals base's in everything. Never the unit's root: that refuses, and only
//!   `--replace` lands it.
//! - **Duplicate ids in live** (Ctrl+D, copy-paste): refused by path, never guessed (the plugin
//!   finds instances by id, so an op on a duplicated id could land on the copy).
//! - **Child order** ([`plan_order`]): the plugin puts a replaced or inserted instance last
//!   among its siblings, so after the other ops an `order` op puts main's order back, three-way
//!   on the ids base, main and live share under that parent: live as base left it, main's order
//!   goes; live reordered (a person), live's order stays, and when main reordered too a `kept`
//!   note says so. Never a clash. A child an earlier land's replace left last isn't a person's
//!   reorder.
//!
//! `take` (`--take-ours <unit>/<gid>.<prop>`) resolves one conflict in ours' favour: the op then
//! expects the live value the plan read. `<unit>/<gid>` takes every conflict of that instance,
//! deleting over a live edit and replacing over one included. Nothing brings back an instance
//! deleted live.

use super::text::{enum_of, words};
use super::tree::{is_cache, same_value, same_value_settled, Tree, DERIVED};
use super::value::{encode, settable};
use rbx_dom_weak::types::Variant;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// One clash: the instance, the property (`Color`, `@label` for an attribute, `Tags`, `Name`,
/// `Parent`; None for the instance as a whole) and its three values in words.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Conflict {
    pub gid: String,
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prop: Option<String>,
    pub base: String,
    pub ours: String,
    pub live: String,
    pub text: String,
    /// Not a clash over a value: gate can't write this to the instance in place, so only
    /// `--replace <unit>` lands it (`--take-ours` doesn't).
    #[serde(rename = "needsReplace", skip_serializing_if = "std::ops::Not::not")]
    pub needs_replace: bool,
}

/// How a `Model`'s `WorldPivot` is named in its serialization (an `OptionalCFrame`: none while
/// nothing ever set it).
const PIVOT: &str = "WorldPivotData";

/// What a land does to one unit.
#[derive(Debug, Default)]
pub struct Merge {
    /// In the order the plugin applies them: `pair`, `insert`, `move`, `replace`, `set` /
    /// `pivot` / `attr` / `tags`, `delete`, `order` (the plugin writes a unit's assembly sets
    /// together).
    pub ops: Vec<Value>,
    pub conflicts: Vec<Conflict>,
    /// Live edits the merge keeps, in words (a combination nobody tested in a copy).
    pub kept: Vec<String>,
    /// `(gid, key)` of every value a `set`, `pivot`, `attr` or `tags` op writes: read back after the
    /// settle wait (`contended`).
    pub written: Vec<(String, String)>,
    /// Instances `delete` or `replace` takes away: the plugin scans the place for references
    /// into them (inbound refs) before the land writes.
    pub removes: Vec<String>,
    /// Holders destroyed by deletes, including descendants but excluding moves out and replacements.
    pub(crate) deleted: HashSet<String>,
    /// Instances whose replace live already holds (an earlier land wrote it, then kept its old
    /// stamp): the land sends their joints again, in case that land never got to restore them.
    pub already_replaced: Vec<String>,
}

impl Merge {
    /// Whether the plugin needs ours' rbxm (inserts and replaces take instances from it).
    pub fn needs_blob(&self) -> bool {
        self.ops.iter().any(|o| matches!(o["op"].as_str(), Some("insert" | "replace")))
    }
}

/// Whether `--take-ours` names `(gid, key)`; `key` `*` asks for the instance as a whole.
pub type Take<'a> = &'a dyn Fn(&str, &str) -> bool;

/// Whether a `ProceduralModel`'s generator, not a person, made its attribute come or go since base:
/// the model's `GateId`, the attribute, and its value live (None: gone). Studio gives the model
/// the attributes its generator declares, and takes back those a changed generator no longer
/// does. A switch to another module takes none back (`land::hold_removals`).
pub type Made<'a> = &'a dyn Fn(&str, &str, Option<&Variant>) -> bool;

fn gid(t: &Tree, i: usize) -> &str {
    t.nodes[i].gid.as_deref().unwrap_or("")
}

/// A value of one key of node `i` (`Name`, `@attr`, `Tags`, else a property), comparable across
/// trees with [`same_key`].
enum KeyVal<'a> {
    Prop(Option<&'a Variant>),
    Text(String),
    Tags(&'a [String]),
}

fn key_val<'a>(t: &'a Tree, i: usize, key: &str) -> KeyVal<'a> {
    let n = &t.nodes[i];
    if key == "Name" {
        KeyVal::Text(n.name.clone())
    } else if key == "Tags" {
        KeyVal::Tags(&n.tags)
    } else if let Some(a) = key.strip_prefix('@') {
        KeyVal::Prop(n.attrs.get(a))
    } else {
        KeyVal::Prop(n.props.get(key))
    }
}

/// Whether key `key` of node `ai` of `a` and node `bi` of `b` hold the same, exactly. For git's
/// files against each other (base against ours).
fn same_key(a: &Tree, ai: usize, b: &Tree, bi: usize, key: &str) -> bool {
    match (key_val(a, ai, key), key_val(b, bi, key)) {
        (KeyVal::Prop(x), KeyVal::Prop(y)) => same_value(x, a, y, b),
        (KeyVal::Text(x), KeyVal::Text(y)) => x == y,
        (KeyVal::Tags(x), KeyVal::Tags(y)) => x == y,
        _ => false,
    }
}

/// [`same_key`] for a compare against what Studio holds (`b` is the shared place's tree, live or
/// read back): an assembly CFrame Studio settled a hair away counts as the same
/// ([`same_value_settled`]). Everything else exactly.
fn same_key_live(a: &Tree, ai: usize, b: &Tree, bi: usize, key: &str) -> bool {
    match (key_val(a, ai, key), key_val(b, bi, key)) {
        (KeyVal::Prop(x), KeyVal::Prop(y)) => same_value_settled(key, x, a, y, b),
        _ => same_key(a, ai, b, bi, key),
    }
}

fn key_words(t: &Tree, i: usize, key: &str) -> String {
    let n = &t.nodes[i];
    match key_val(t, i, key) {
        KeyVal::Prop(Some(v)) => words(v, t, &n.class, key.trim_start_matches('@')),
        KeyVal::Prop(None) => "(none)".into(),
        KeyVal::Text(s) => format!("{s:?}"),
        KeyVal::Tags(tags) => format!("[{}]", tags.join(", ")),
    }
}

/// Every key two nodes carry between them: `Name`, the properties (the engine's caches aside),
/// `@attributes`, `Tags`.
fn keys(a: &Tree, ai: usize, b: &Tree, bi: usize, c: Option<(&Tree, usize)>) -> Vec<String> {
    let mut k: BTreeSet<String> = BTreeSet::new();
    k.insert("Name".into());
    k.insert("Tags".into());
    for (t, i) in [(a, ai), (b, bi)].into_iter().chain(c) {
        let n = &t.nodes[i];
        k.extend(n.props.keys().filter(|k| !is_cache(k)).cloned());
        k.extend(n.attrs.keys().map(|a| format!("@{a}")));
    }
    k.into_iter().collect()
}

/// What differs between node `ai` of `a` and node `bi` of `b` (parents by `GateId`), in words.
/// `skip`: keys that don't count. `live`: `b` is the shared place's tree ([`same_key_live`]).
fn node_diff(a: &Tree, ai: usize, b: &Tree, bi: usize, live: bool, opaque: &HashSet<String>, skip: &dyn Fn(&str) -> bool) -> Vec<String> {
    let (x, y) = (&a.nodes[ai], &b.nodes[bi]);
    let path = b.path(bi);
    let mut out = vec![];
    if x.class != y.class {
        out.push(format!("{path}: ClassName {} -> {}", x.class, y.class));
    }
    let pa = x.parent.map(|p| gid(a, p).to_string());
    let pb = y.parent.map(|p| gid(b, p).to_string());
    if pa != pb {
        out.push(format!("{path}: moved from {}", x.parent.map(|p| a.path(p)).unwrap_or_default()));
    }
    for k in keys(a, ai, b, bi, None) {
        let same = if live { same_key_live(a, ai, b, bi, &k) } else { same_key(a, ai, b, bi, &k) };
        if !same && !skip(&k) {
            out.push(format!("{path}: {k} {} -> {}", key_words(a, ai, &k), key_words(b, bi, &k)));
        }
    }
    if opaque.contains(&y.class) {
        out.push(format!("{path}: a property gate can't read changed ({} instances, compared by its bytes)", y.class));
    }
    out
}

/// Classes whose opaque chunk differs between two trees (the engine's caches aside).
fn opaque_changed(a: &Tree, b: &Tree) -> HashSet<String> {
    let ka: HashMap<(&str, &str), &str> = a.opaque.iter().map(|o| ((o.class.as_str(), o.prop.as_str()), o.sha.as_str())).collect();
    let kb: HashMap<(&str, &str), &str> = b.opaque.iter().map(|o| ((o.class.as_str(), o.prop.as_str()), o.sha.as_str())).collect();
    ka.keys().chain(kb.keys()).filter(|k| !is_cache(k.1) && ka.get(*k) != kb.get(*k)).map(|k| k.0.to_string()).collect()
}

struct Cx<'a> {
    base: &'a Tree,
    ours: &'a Tree,
    live: &'a Tree,
    take: Take<'a>,
    made: Made<'a>,
    /// live node -> the `GateId` it counts as (unique ids, and paired ones)
    lgid: Vec<Option<String>>,
    /// `GateId` -> live node
    lof: HashMap<String, usize>,
    bb: HashMap<&'a str, usize>,
    ob: HashMap<&'a str, usize>,
    opaque_ours: HashSet<String>,
    opaque_live: HashSet<String>,
    /// Classes whose opaque chunk differs between ours and live.
    opaque_ours_live: HashSet<String>,
    /// `live` is a git file too ([`merge_exact`]): every compare is exact.
    exact: bool,
}

impl Cx<'_> {
    /// A compare against `live`: [`same_key_live`] against what Studio holds, [`same_key`] in
    /// exact mode (three git files).
    fn same_live(&self, a: &Tree, ai: usize, b: &Tree, bi: usize, key: &str) -> bool {
        if self.exact {
            same_key(a, ai, b, bi, key)
        } else {
            same_key_live(a, ai, b, bi, key)
        }
    }

    /// Whether key `k` differs between base node `b` and live node `l` only by the generator's doing
    /// ([`Made`]); an attribute on both sides with another value is a person's.
    fn made_by_generator(&self, b: usize, l: usize, k: &str) -> bool {
        let (bn, ln) = (&self.base.nodes[b], &self.live.nodes[l]);
        let Some(a) = k.strip_prefix('@') else { return false };
        let generates = |c: &str| DERIVED.iter().any(|(p, _)| *p == c);
        generates(&bn.class)
            && bn.class == ln.class
            && bn.attrs.contains_key(a) != ln.attrs.contains_key(a)
            && (self.made)(gid(self.base, b), a, ln.attrs.get(a))
    }

    fn live_parent(&self, l: usize) -> Option<String> {
        self.live.nodes[l].parent.and_then(|p| self.lgid[p].clone())
    }

    fn conflict(&self, m: &mut Merge, i: usize, prop: Option<&str>, base: String, ours: String, live: String) {
        let path = self.ours.path(i);
        let g = gid(self.ours, i).to_string();
        let what = prop.map(|p| format!(" {p}")).unwrap_or_default();
        let text = format!("{path} ({g}){what}: base {base} / main {ours} / live {live}");
        m.conflicts.push(Conflict { gid: g, path, prop: prop.map(String::from), base, ours, live, text, needs_replace: false });
    }

    /// Ours' node `i` against live node `l` (and base node `b`, when base has it).
    /// (`out`: the sets, moves and replaces lists it adds to.)
    fn three_way(&self, m: &mut Merge, i: usize, b: Option<usize>, l: usize, out: (&mut Vec<Value>, &mut Vec<Value>, &mut Vec<Value>)) {
        let (sets, moves, replaces) = out;
        let (base, ours, live) = (self.base, self.ours, self.live);
        let n = &ours.nodes[i];
        let ln = &live.nodes[l];
        let g = gid(ours, i).to_string();
        let path = ours.path(i);
        // the parent
        if let Some(p) = n.parent {
            let op = gid(ours, p).to_string();
            let lp = self.live_parent(l);
            let bp = b.and_then(|b| base.nodes[b].parent).map(|p| gid(base, p).to_string());
            let ours_moved = b.is_none() || Some(&op) != bp.as_ref();
            let live_moved = b.is_none() || lp != bp;
            if ours_moved && lp.as_deref() != Some(op.as_str()) {
                let lpw = live.nodes[l].parent.map(|p| live.path(p)).unwrap_or_default();
                let bpw = b.and_then(|b| base.nodes[b].parent).map(|p| base.path(p)).unwrap_or_else(|| "(none: added on both sides)".into());
                if live_moved && !(self.take)(&g, "Parent") {
                    self.conflict(m, i, Some("Parent"), bpw, ours.path(p), lpw);
                } else if !self.lof.contains_key(&op) {
                    self.conflict(m, i, Some("Parent"), bpw, format!("{} (new in main: moving an instance into a new one doesn't land per property yet)", ours.path(p)), lpw);
                } else if let Some(lp) = lp {
                    moves.push(json!({"op": "move", "gid": g, "parent": op, "expect": lp, "path": path}));
                } else {
                    self.conflict(m, i, Some("Parent"), bpw, ours.path(p), format!("{lpw} (no GateId)"));
                }
            }
        }
        // what a plugin can't set goes by replace (not when live already holds it: an earlier
        // land wrote it and kept its old stamp, contended or unstamped, so this land plans from
        // the same base again)
        let mut why_replace: Vec<String> = vec![];
        if let Some(b) = b {
            let class_there = n.class != base.nodes[b].class && n.class == ln.class;
            let opaque_there = self.opaque_ours.contains(&n.class) && !self.opaque_ours_live.contains(&n.class);
            if class_there || opaque_there {
                m.already_replaced.push(g.clone());
            }
            if n.class != base.nodes[b].class && n.class != ln.class {
                why_replace.push(format!("ClassName {} -> {}", base.nodes[b].class, n.class));
            }
            if self.opaque_ours.contains(&n.class) && self.opaque_ours_live.contains(&n.class) {
                why_replace.push(format!("a property gate can't read ({} instances, compared by its bytes)", n.class));
            }
        } else if n.class != ln.class {
            self.conflict(m, i, Some("ClassName"), "(none: added on both sides)".into(), n.class.clone(), ln.class.clone());
            return;
        }
        let mut ops: Vec<Value> = vec![];
        let mut written: Vec<(String, String)> = vec![];
        for k in keys(ours, i, live, l, b.map(|b| (base, b))) {
            // against live, an assembly CFrame Studio settled a hair away is no one's edit
            // (same_key_live); base against ours stays exact, so a small edit in main still lands
            let ours_live_near = self.same_live(ours, i, live, l, &k);
            let (ours_ch, live_ch) = match b {
                // what the generator added or dropped live is no one's edit: main's value goes
                Some(b) => (!same_key(base, b, ours, i, &k), !self.same_live(base, b, live, l, &k) && !self.made_by_generator(b, l, &k)),
                None => (!ours_live_near, !ours_live_near),
            };
            // live holds ours: exactly, or near it after live changed (an earlier land wrote it
            // and Studio settled it). Near it with live as base left it is main's small edit:
            // it lands
            let ours_live = ours_live_near && (live_ch || same_key(ours, i, live, l, &k));
            if !ours_ch {
                if live_ch {
                    let bw = b.map(|b| key_words(base, b, &k)).unwrap_or_default();
                    m.kept.push(format!("{}: {k} {bw} -> {} (changed in the shared place, kept)", live.path(l), key_words(live, l, &k)));
                }
                continue;
            }
            if ours_live {
                continue;
            }
            if live_ch && !(self.take)(&g, &k) {
                let bw = b.map(|b| key_words(base, b, &k)).unwrap_or_else(|| "(none: added on both sides)".into());
                self.conflict(m, i, Some(&k), bw, key_words(ours, i, &k), key_words(live, l, &k));
                continue;
            }
            match self.op_for(i, l, &k) {
                Some(op) => {
                    written.push((g.clone(), k.clone()));
                    ops.push(op);
                }
                None => why_replace.push(format!("{k} {}", key_words(ours, i, &k))),
            }
        }
        if why_replace.is_empty() {
            sets.extend(ops);
            m.written.extend(written);
            return;
        }
        // replace: ours' instance whole, only over a live instance base left as it was
        if i == 0 {
            let why = why_replace.join(", ");
            let edits = b.map(|b| self.lost_edits(i, b, l)).unwrap_or_default();
            let as_left = "(as the last land left it)".to_string();
            let live = if edits.is_empty() { as_left.clone() } else { format!("changed since ({})", edits.join("; ")) };
            let text = format!("{path} ({g}): main changed {why}, which gate can't write to the unit's root in place; live {live}");
            m.conflicts.push(Conflict { gid: g, path, prop: None, base: as_left, ours: why, live, text, needs_replace: true });
            return;
        }
        let live_edits = match b {
            Some(b) => self.lost_edits(i, b, l),
            None => vec!["added on both sides".into()],
        };
        if !live_edits.is_empty() && !(self.take)(&g, "*") {
            self.conflict(
                m,
                i,
                None,
                "(as the last land left it)".into(),
                format!("needs a replace of the instance ({})", why_replace.join(", ")),
                format!("changed since ({})", live_edits.join("; ")),
            );
            return;
        }
        m.removes.push(g.clone());
        replaces.push(json!({"op": "replace", "gid": g, "class": n.class, "path": path, "why": why_replace.join(", ")}));
    }

    /// What a replace of live node `l` by ours' node `i` would lose: what live changed since base
    /// (node `b`) to something other than ours' value. A value live shares with ours (an earlier
    /// land wrote it) isn't a person's edit.
    fn lost_edits(&self, i: usize, b: usize, l: usize) -> Vec<String> {
        let (base, ours, live) = (self.base, self.ours, self.live);
        let (bn, n, ln) = (&base.nodes[b], &ours.nodes[i], &live.nodes[l]);
        let path = live.path(l);
        let mut out = vec![];
        if ln.class != bn.class && ln.class != n.class {
            out.push(format!("{path}: ClassName {} -> {}", bn.class, ln.class));
        }
        let bp = bn.parent.map(|p| gid(base, p).to_string());
        let lp = self.live_parent(l);
        let op = n.parent.map(|p| gid(ours, p).to_string());
        if lp != bp && lp != op {
            out.push(format!("{path}: moved from {}", bn.parent.map(|p| base.path(p)).unwrap_or_default()));
        }
        for k in keys(base, b, live, l, Some((ours, i))) {
            if !self.same_live(base, b, live, l, &k) && !self.same_live(ours, i, live, l, &k) && !self.made_by_generator(b, l, &k) {
                out.push(format!("{path}: {k} {} -> {}", key_words(base, b, &k), key_words(live, l, &k)));
            }
        }
        if self.opaque_live.contains(&ln.class) && self.opaque_ours_live.contains(&ln.class) {
            out.push(format!("{path}: a property gate can't read changed ({} instances, compared by its bytes)", ln.class));
        }
        out
    }

    /// The op that writes key `k` of ours' node `i` over live node `l`, expecting live's value;
    /// None when a plugin can't set or compare it.
    fn op_for(&self, i: usize, l: usize, k: &str) -> Option<Value> {
        let (ours, live) = (self.ours, self.live);
        let n = &ours.nodes[i];
        let g = gid(ours, i);
        if k == "Name" {
            return Some(json!({"op": "set", "gid": g, "prop": "Name", "value": {"t": "str", "v": n.name}, "expect": {"t": "str", "v": live.nodes[l].name}, "path": ours.path(i)}));
        }
        if k == "Tags" {
            return Some(json!({"op": "tags", "gid": g, "value": n.tags, "expect": live.nodes[l].tags, "path": ours.path(i)}));
        }
        if let Some(a) = k.strip_prefix('@') {
            let enc = |v: Option<&Variant>, t: &Tree| match v {
                None => Some(Value::Null),
                Some(v) => encode(v, t, None),
            };
            let value = enc(n.attrs.get(a), ours)?;
            let expect = enc(live.nodes[l].attrs.get(a), live)?;
            return Some(json!({"op": "attr", "gid": g, "name": a, "value": value, "expect": expect, "path": ours.path(i)}));
        }
        if k == PIVOT {
            // set through WorldPivot; nothing sets it back to none
            let Some(Variant::OptionalCFrame(Some(to))) = n.props.get(k) else { return None };
            let generates = DERIVED.iter().any(|(p, _)| *p == n.class);
            let expect = match live.nodes[l].props.get(k) {
                Some(Variant::OptionalCFrame(Some(c))) => encode(&Variant::CFrame(*c), live, None)?,
                // (unproven where what it generated is then)
                _ if generates => return None,
                // unset, it reads as the middle of the parts: the unit's expectFp guards it
                _ => json!({"t": "any"}),
            };
            let op = if generates { "pivot" } else { "set" };
            return Some(json!({"op": op, "gid": g, "prop": "WorldPivot", "value": encode(&Variant::CFrame(*to), ours, None)?, "expect": expect, "path": ours.path(i)}));
        }
        let e = settable(&n.class, k)?.or_else(|| enum_of(&n.class, k));
        let value = encode(n.props.get(k)?, ours, e)?;
        let expect = match live.nodes[l].props.get(k) {
            Some(lv) => encode(lv, live, e)?,
            None => json!({"t": "any"}),
        };
        Some(json!({"op": "set", "gid": g, "prop": k, "value": value, "expect": expect, "path": ours.path(i)}))
    }
}

/// The merge of one unit (see the module doc). `base`, `ours` and `live` are pruned trees.
pub fn merge(base: &Tree, ours: &Tree, live: &Tree, take: Take) -> Merge {
    merge_made(base, ours, live, take, &|_, _, _| false)
}

/// [`merge`], told what the generators did.
pub fn merge_made<'a>(base: &'a Tree, ours: &'a Tree, live: &'a Tree, take: Take<'a>, made: Made<'a>) -> Merge {
    merge_with(base, ours, live, take, made, false)
}

/// [`merge`] of three git files (`gate world merge`, design 4.4): `live` is a file too, not what
/// Studio holds, so no compare takes Studio's settle noise as the same value. A deliberate edit
/// under the settle tolerance on either side counts (as base against ours always does), so a
/// small move on the branch the copy holds clashes with the other branch's move of the same
/// property instead of being overwritten.
pub fn merge_exact(base: &Tree, ours: &Tree, live: &Tree, take: Take) -> Merge {
    merge_with(base, ours, live, take, &|_, _, _| false, true)
}

/// How many of the instances people added live a merge names; the rest are counted.
const ADDED_LISTED: usize = 50;

fn merge_with<'a>(base: &'a Tree, ours: &'a Tree, live: &'a Tree, take: Take<'a>, made: Made<'a>, exact: bool) -> Merge {
    let mut m = Merge::default();
    let whole = |m: &mut Merge, text: String| {
        m.conflicts.push(Conflict { gid: String::new(), path: ours.path(0), prop: None, base: String::new(), ours: String::new(), live: String::new(), text, needs_replace: false })
    };
    if !ours.without_gid().is_empty() || !ours.duplicate_gids().is_empty() {
        whole(&mut m, format!("{}: main's file has instances without a GateId or with a duplicated one; pull the unit again in a copy and commit it", ours.path(0)));
        return m;
    }
    if !base.without_gid().is_empty() || !base.duplicate_gids().is_empty() {
        whole(&mut m, format!("{}: the file the last land delivered has instances without a GateId or with a duplicated one, so it can't be the merge base", ours.path(0)));
        return m;
    }
    if base.nodes[0].gid != ours.nodes[0].gid || live.nodes[0].gid != ours.nodes[0].gid || live.nodes[0].class != ours.nodes[0].class {
        whole(&mut m, format!("{}: the unit's root isn't the same instance in main, the last land and the shared place (another GateId or class)", ours.path(0)));
        for c in &mut m.conflicts {
            let w = |t: &Tree| format!("{} ({})", t.nodes[0].class, t.nodes[0].gid.as_deref().unwrap_or("no GateId"));
            (c.base, c.ours, c.live, c.needs_replace) = (w(base), w(ours), w(live), true);
        }
        return m;
    }
    let dups: HashSet<String> = live.duplicate_gids().into_iter().collect();
    for d in &dups {
        let paths: Vec<String> = (0..live.nodes.len()).filter(|i| live.nodes[*i].gid.as_deref() == Some(d.as_str())).map(|i| live.path(i)).collect();
        m.conflicts.push(Conflict {
            gid: d.clone(),
            path: paths.join(", "),
            prop: None,
            base: String::new(),
            ours: String::new(),
            live: String::new(),
            text: format!(
                "{} instances in the shared place hold GateId {d} ({}): a copy-paste or Ctrl+D copied it. Delete the extra copy, or clear its GateId attribute in Studio, then land again",
                paths.len(),
                paths.join(", ")
            ),
            needs_replace: false,
        });
    }
    let lb = live.by_gid();
    let mut cx = Cx {
        base,
        ours,
        live,
        take,
        made,
        lgid: live.nodes.iter().map(|n| n.gid.clone().filter(|g| !dups.contains(g))).collect(),
        lof: lb.iter().map(|(g, i)| (g.to_string(), *i)).collect(),
        bb: base.by_gid(),
        ob: ours.by_gid(),
        opaque_ours: opaque_changed(base, ours),
        opaque_live: opaque_changed(base, live),
        opaque_ours_live: opaque_changed(ours, live),
        exact,
    };
    // pairing: new in ours, new (no GateId) in live, same parent, name and class, unique on both
    let mut pairs = vec![];
    let mut paired: HashSet<usize> = HashSet::new();
    for (i, n) in ours.nodes.iter().enumerate() {
        let g = gid(ours, i);
        let Some(p) = n.parent else { continue };
        if cx.bb.contains_key(g) || cx.lof.contains_key(g) {
            continue;
        }
        let Some(&lp) = cx.lof.get(gid(ours, p)) else { continue };
        let alike = |name: &str, class: &str| name == n.name && class == n.class;
        let cands: Vec<usize> = live.nodes[lp].children.iter().copied().filter(|c| live.nodes[*c].gid.is_none() && !paired.contains(c) && alike(&live.nodes[*c].name, &live.nodes[*c].class)).collect();
        let siblings = ours.nodes[p]
            .children
            .iter()
            .filter(|c| {
                let x = &ours.nodes[**c];
                let xg = gid(ours, **c);
                alike(&x.name, &x.class) && !cx.bb.contains_key(xg) && !lb.contains_key(xg)
            })
            .count();
        if cands.len() == 1 && siblings == 1 {
            let l = cands[0];
            paired.insert(l);
            cx.lof.insert(g.to_string(), l);
            cx.lgid[l] = Some(g.to_string());
            pairs.push(json!({"op": "pair", "gid": g, "parent": gid(ours, p), "name": n.name, "class": n.class, "path": ours.path(i)}));
        }
    }
    let (mut inserts, mut moves, mut replaces, mut sets, mut deletes) = (vec![], vec![], vec![], vec![], vec![]);
    let present = |cx: &Cx, i: usize| cx.lof.contains_key(gid(ours, i));
    for (i, n) in ours.nodes.iter().enumerate() {
        let g = gid(ours, i);
        if dups.contains(g) {
            continue;
        }
        let b = cx.bb.get(g).copied();
        match (b, cx.lof.get(g).copied()) {
            (None, None) => {
                let Some(p) = n.parent else { continue };
                let parent_new = !cx.bb.contains_key(gid(ours, p)) && !present(&cx, p);
                if parent_new {
                    continue; // inserted with its parent
                }
                if !present(&cx, p) {
                    cx.conflict(&mut m, i, None, "(none)".into(), format!("added under {}", ours.path(p)), "that parent was deleted in the shared place since the last land".into());
                    continue;
                }
                inserts.push(json!({"op": "insert", "gid": g, "parent": gid(ours, p), "class": n.class, "path": ours.path(i)}));
            }
            (Some(b), None) => {
                // deleted live: fine unless ours changed it
                let changed = node_diff(base, b, ours, i, false, &cx.opaque_ours, &|_| false);
                if !changed.is_empty() {
                    cx.conflict(
                        &mut m,
                        i,
                        None,
                        "(as the last land left it)".into(),
                        format!("changed ({})", changed.join("; ")),
                        "deleted in the shared place since the last land; gate never brings it back (put it back in Studio with the person's yes, or drop the change)".into(),
                    );
                }
            }
            (b, Some(l)) => cx.three_way(&mut m, i, b, l, (&mut sets, &mut moves, &mut replaces)),
        }
    }
    // deleted in ours (the top of each deleted subtree)
    let moved_out: HashSet<String> = moves.iter().filter_map(|o| o["gid"].as_str().map(String::from)).collect();
    for (bi, bn) in base.nodes.iter().enumerate() {
        let g = gid(base, bi);
        if cx.ob.contains_key(g) || bn.parent.is_some_and(|p| !cx.ob.contains_key(gid(base, p))) {
            continue;
        }
        let Some(&l) = cx.lof.get(g) else { continue };
        // the live subtree as base left it? (instances kept in ours that this land moves out
        // first don't count; one kept in ours with no move planned, a person moved it in, would
        // go with the delete: never taken, whatever --take-ours says)
        let mut edits = vec![];
        let mut kept_inside = vec![];
        let mut keep = vec![];
        let mut destroyed: Vec<&String> = vec![];
        let mut stack = vec![l];
        while let Some(x) = stack.pop() {
            match cx.lgid[x].as_deref() {
                None => edits.push(format!("{}: added in the shared place", live.path(x))),
                Some(xg) if cx.ob.contains_key(xg) && x != l => {
                    if moved_out.contains(xg) {
                        keep.push(xg.to_string());
                    } else {
                        kept_inside.push((xg.to_string(), x));
                    }
                    continue;
                }
                Some(xg) => match cx.bb.get(xg) {
                    None => edits.push(format!("{}: added in the shared place", live.path(x))),
                    Some(&xb) => edits.extend(node_diff(base, xb, live, x, !cx.exact, &cx.opaque_live, &|k| cx.made_by_generator(xb, x, k))),
                },
            }
            destroyed.extend(cx.lgid[x].as_ref());
            stack.extend(live.nodes[x].children.iter().copied());
        }
        if !kept_inside.is_empty() {
            for (xg, x) in kept_inside {
                let (Some(&xi), xb) = (cx.ob.get(xg.as_str()), cx.bb.get(xg.as_str()).copied()) else { continue };
                let parent_words = |t: &Tree, n: usize| t.nodes[n].parent.map(|p| t.path(p)).unwrap_or_default();
                let bw = xb.map(|xb| parent_words(base, xb)).unwrap_or_else(|| "(none)".into());
                let ow = parent_words(ours, xi);
                let lw = parent_words(live, x);
                let path = ours.path(xi);
                let text = format!(
                    "{path} ({xg}) Parent: base {bw} / main {ow} / live {lw}: main deletes {} ({g}) but keeps this instance, which was moved into it in the shared place since the last land; deleting would take it along. Move it out in Studio (with the person's yes) or delete it in main too, then land again",
                    base.path(bi)
                );
                m.conflicts.push(Conflict { gid: xg, path, prop: Some("Parent".into()), base: bw, ours: ow, live: lw, text, needs_replace: false });
            }
            continue;
        }
        if !edits.is_empty() && !take(g, "*") {
            let path = base.path(bi);
            let text = format!("{path} ({g}): deleted in main, changed in the shared place since the last land ({})", edits.join("; "));
            m.conflicts.push(Conflict { gid: g.into(), path, prop: None, base: "(as the last land left it)".into(), ours: "deleted".into(), live: format!("changed ({})", edits.join("; ")), text, needs_replace: false });
            continue;
        }
        m.deleted.extend(destroyed.into_iter().cloned());
        m.removes.push(g.to_string());
        let ln = &live.nodes[l];
        // `keep`: what this land moves out first; the plugin refuses the delete while one of them
        // is still inside (its move failed)
        deletes.push(json!({"op": "delete", "gid": g, "class": ln.class, "name": ln.name, "parent": cx.live_parent(l), "path": live.path(l), "keep": keep}));
    }
    // what a person built into the unit live stays too: named once per whole subtree (its ids are
    // no one's, so nothing above compares it)
    if !exact {
        let added = |l: usize| match live.nodes[l].gid.as_deref() {
            None => cx.lgid[l].is_none(),
            Some(g) => !dups.contains(g) && !cx.bb.contains_key(g) && !cx.ob.contains_key(g),
        };
        let new: Vec<usize> = (0..live.nodes.len()).filter(|l| !live.nodes[*l].derived && live.nodes[*l].parent.is_some_and(|p| !added(p)) && added(*l)).collect();
        m.kept.extend(new.iter().take(ADDED_LISTED).map(|l| format!("{} [{}]: added in the shared place, kept", live.path(*l), live.nodes[*l].class)));
        if new.len() > ADDED_LISTED {
            m.kept.push(format!("{} more added in the shared place, kept", new.len() - ADDED_LISTED));
        }
    }
    m.ops = pairs;
    m.ops.extend(inserts);
    m.ops.extend(moves);
    m.ops.extend(replaces);
    m.ops.extend(sets);
    m.ops.extend(deletes);
    #[cfg(test)]
    let orders = if SIMPLE_ORDER.with(|s| s.get()) { plan_order_simple(&cx, &mut m) } else { plan_order(&cx, &mut m) };
    #[cfg(not(test))]
    let orders = plan_order(&cx, &mut m);
    m.ops.extend(orders);
    m
}

/// `base`, with the `by` entries `extra` says belong in it, each right after the nearest one
/// before it in `by` that the result holds (first when none does). One pass over `by`.
fn interleave<'a>(base: Vec<&'a str>, by: &[&'a str], anchor: impl Fn(&str) -> bool, extra: impl Fn(&str) -> bool) -> Vec<&'a str> {
    let mut head = vec![];
    let mut groups: HashMap<&str, Vec<&str>> = HashMap::new();
    let mut at: Option<&str> = None;
    for &g in by {
        if anchor(g) {
            at = Some(g);
        } else if extra(g) {
            // the nearest one before it is the anchor or the extras already after it
            match at {
                Some(a) => groups.entry(a).or_default().push(g),
                None => head.push(g),
            }
        }
    }
    let mut out = head;
    for g in base {
        out.push(g);
        if let Some(more) = groups.remove(g) {
            out.extend(more);
        }
    }
    out
}

/// The ids of node `x`'s children.
fn child_gids(t: &Tree, x: usize) -> Vec<&str> {
    t.nodes[x].children.iter().map(|c| gid(t, *c)).collect()
}

/// The ids at the end of live's children (`before`) that an earlier land's replace put there
/// (`replaced`: [`Merge::already_replaced`]), with nothing after them but more of those or ids
/// base and ours don't share, and in ours' order among themselves (gate replaces in ours' order:
/// any other order is a person's). They read as gate's doing, not a person's reorder.
fn gate_put_last<'a>(before: &[&'a str], ours: &[&str], in_base: &dyn Fn(&str) -> bool, in_ours: &dyn Fn(&str) -> bool, replaced: &HashSet<&str>) -> HashSet<&'a str> {
    let mut tail = vec![];
    for &g in before.iter().rev() {
        if replaced.contains(g) {
            tail.push(g);
        } else if in_base(g) && in_ours(g) {
            break;
        }
    }
    tail.reverse();
    let out: HashSet<&'a str> = tail.iter().copied().collect();
    let in_ours_order: Vec<&str> = ours.iter().copied().filter(|g| out.contains(g)).collect();
    if in_ours_order != tail {
        return HashSet::new();
    }
    out
}

/// The `order` ops of a plan (applied last): per parent live holds, the children's ids as the
/// plugin will hold them after the plan's other ops (`expect`: a replace, insert or move in puts
/// the instance last, a move out or delete takes it away), and the order they should end in
/// (`children`, the same ids). Three-way on the ids base, ours and live share under the parent:
/// - live's order as base's (or as ours'): ours' order; what live holds there that ours doesn't
///   (a person's) keeps its place after the same sibling;
/// - live reordered (a person): live's order, ours' new instances after their sibling in ours;
///   when ours reordered too, a `kept` note says live's order stayed.
///
/// A child an earlier land's replace left last ([`gate_put_last`]) isn't compared: main's order
/// puts it back. A parent base doesn't have (paired, or added on both sides) keeps live's order:
/// no op. Only where `expect` differs from `children`. A parent whose children are the same ids
/// in the same order in base, ours and live, and that no op moves into or out of, is skipped.
fn plan_order(cx: &Cx, m: &mut Merge) -> Vec<Value> {
    let (base, ours, live) = (cx.base, cx.ours, cx.live);
    let mut out = vec![];
    // the ops that move children, in the plugin's order: (op, gid, parent)
    let moving: Vec<(String, String, String)> = m
        .ops
        .iter()
        .filter(|o| matches!(o["op"].as_str(), Some("insert" | "move" | "replace" | "delete")))
        .map(|o| [&o["op"], &o["gid"], &o["parent"]].map(|v| v.as_str().unwrap_or("").to_string()).into())
        .collect();
    // each op by the parent it puts a child into, and by its id
    let mut into_parent: HashMap<&str, Vec<usize>> = HashMap::new();
    let mut of_gid: HashMap<&str, Vec<usize>> = HashMap::new();
    for (k, (op, g, parent)) in moving.iter().enumerate() {
        if op == "insert" || op == "move" {
            into_parent.entry(parent.as_str()).or_default().push(k);
        }
        of_gid.entry(g.as_str()).or_default().push(k);
    }
    let replaced: HashSet<&str> = m.already_replaced.iter().map(String::as_str).collect();
    let mut kept = vec![];
    for i in 0..ours.nodes.len() {
        let pg = gid(ours, i);
        let (Some(&l), Some(&b)) = (cx.lof.get(pg), cx.bb.get(pg)) else { continue };
        if ours.nodes[i].children.is_empty() && live.nodes[l].children.is_empty() {
            continue;
        }
        // live's children (by the id they count as) before the land
        let before: Vec<&str> = live.nodes[l].children.iter().filter_map(|c| cx.lgid[*c].as_deref()).collect();
        let (bk, ok) = (child_gids(base, b), child_gids(ours, i));
        // the ops that may touch this parent: into it, or of an id that is (or comes) under it
        let mut ks: Vec<usize> = into_parent.get(pg).cloned().unwrap_or_default();
        let came: Vec<&str> = ks.iter().map(|k| moving[*k].1.as_str()).collect();
        for g in before.iter().chain(&came) {
            ks.extend(of_gid.get(g).into_iter().flatten());
        }
        if ks.is_empty() && bk == ok && ok == before {
            continue;
        }
        ks.sort_unstable();
        ks.dedup();
        // ... and after the plan's other ops
        let mut slot: HashMap<&str, usize> = HashMap::new();
        let mut held: BTreeMap<usize, &str> = BTreeMap::new();
        for (n, g) in before.iter().enumerate() {
            slot.insert(g, n);
            held.insert(n, g);
        }
        let mut next = before.len();
        let take = |slot: &mut HashMap<&str, usize>, held: &mut BTreeMap<usize, &str>, g: &str| -> bool {
            match slot.remove(g) {
                Some(n) => {
                    held.remove(&n);
                    true
                }
                None => false,
            }
        };
        for k in ks {
            let (op, g, parent) = &moving[k];
            let (g, here) = (g.as_str(), parent == pg);
            let put = match op.as_str() {
                "insert" => here,
                "move" => {
                    take(&mut slot, &mut held, g);
                    here
                }
                "replace" => take(&mut slot, &mut held, g),
                "delete" => {
                    take(&mut slot, &mut held, g);
                    false
                }
                _ => false,
            };
            if put {
                take(&mut slot, &mut held, g);
                slot.insert(g, next);
                held.insert(next, g);
                next += 1;
            }
        }
        let after: Vec<&str> = held.into_values().collect();
        let in_after: HashSet<&str> = after.iter().copied().collect();
        let (in_bk, in_ok, in_before): (HashSet<&str>, HashSet<&str>, HashSet<&str>) =
            (bk.iter().copied().collect(), ok.iter().copied().collect(), before.iter().copied().collect());
        let gates = gate_put_last(&before, &ok, &|g| in_bk.contains(g), &|g| in_ok.contains(g), &replaced);
        let shared = |v: &[&str]| -> Vec<String> { v.iter().filter(|g| in_bk.contains(*g) && in_ok.contains(*g) && in_before.contains(*g) && !gates.contains(*g)).map(|g| g.to_string()).collect() };
        let (bs, os, ls) = (shared(&bk), shared(&ok), shared(&before));
        let kids: Vec<&str> = ok.iter().copied().filter(|g| in_after.contains(g)).collect();
        let in_kids: HashSet<&str> = kids.iter().copied().collect();
        let target = if ls == bs || ls == os {
            interleave(kids.clone(), &before, |g| in_kids.contains(g), |g| in_after.contains(g))
        } else {
            if os != bs {
                kept.push(format!("kept live's child order under {} (main reordered them too)", live.path(l)));
            }
            let t: Vec<&str> = before.iter().copied().filter(|g| in_after.contains(g)).collect();
            interleave(t, &kids, |g| in_before.contains(g), |_| true)
        };
        // (never anything but the same ids in another order)
        if target != after {
            let mut same = (target.clone(), after.clone());
            same.0.sort_unstable();
            same.1.sort_unstable();
            if same.0 == same.1 {
                out.push(json!({"op": "order", "gid": pg, "children": target, "expect": after, "path": ours.path(i)}));
            }
        }
    }
    m.kept.extend(kept);
    out
}

#[cfg(test)]
thread_local! {
    /// Tests: plan child order with [`plan_order_simple`] instead.
    static SIMPLE_ORDER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Puts `g` into `into` right after the nearest one before it in `by` that `into` holds (first
/// when none does).
#[cfg(test)]
fn place_after(into: &mut Vec<String>, g: &str, by: &[String]) {
    let k = by.iter().position(|x| x == g).unwrap_or(by.len());
    let at = by[..k].iter().rev().find_map(|p| into.iter().position(|x| x == p)).map_or(0, |j| j + 1);
    into.insert(at, g.to_string());
}

/// [`plan_order`] the slow, plain way (every op per parent, lists searched): what it must equal.
#[cfg(test)]
fn plan_order_simple(cx: &Cx, m: &mut Merge) -> Vec<Value> {
    let (base, ours, live) = (cx.base, cx.ours, cx.live);
    let mut out = vec![];
    let moving: Vec<(String, String, String)> = m
        .ops
        .iter()
        .filter(|o| matches!(o["op"].as_str(), Some("insert" | "move" | "replace" | "delete")))
        .map(|o| [&o["op"], &o["gid"], &o["parent"]].map(|v| v.as_str().unwrap_or("").to_string()).into())
        .collect();
    let replaced: HashSet<&str> = m.already_replaced.iter().map(String::as_str).collect();
    let mut kept = vec![];
    for i in 0..ours.nodes.len() {
        let pg = gid(ours, i);
        let (Some(&l), Some(&b)) = (cx.lof.get(pg), cx.bb.get(pg)) else { continue };
        if ours.nodes[i].children.is_empty() && live.nodes[l].children.is_empty() {
            continue;
        }
        let before: Vec<String> = live.nodes[l].children.iter().filter_map(|c| cx.lgid[*c].clone()).collect();
        let mut after = before.clone();
        for (op, g, parent) in &moving {
            let g = g.as_str();
            match op.as_str() {
                "insert" if parent == pg => after.push(g.to_string()),
                "move" => {
                    after.retain(|x| x != g);
                    if parent == pg {
                        after.push(g.to_string());
                    }
                }
                "replace" if after.iter().any(|x| x == g) => {
                    after.retain(|x| x != g);
                    after.push(g.to_string());
                }
                "delete" => after.retain(|x| x != g),
                _ => {}
            }
        }
        let kids_of = |t: &Tree, x: usize| -> Vec<String> { t.nodes[x].children.iter().map(|c| gid(t, *c).to_string()).collect() };
        let (bk, ok) = (kids_of(base, b), kids_of(ours, i));
        let before_s: Vec<&str> = before.iter().map(String::as_str).collect();
        let ok_s: Vec<&str> = ok.iter().map(String::as_str).collect();
        let gates = gate_put_last(&before_s, &ok_s, &|g| bk.iter().any(|x| x == g), &|g| ok.iter().any(|x| x == g), &replaced);
        let shared = |v: &[String]| -> Vec<String> { v.iter().filter(|g| bk.contains(g) && ok.contains(g) && before.contains(g) && !gates.contains(g.as_str())).cloned().collect() };
        let (bs, os, ls) = (shared(&bk), shared(&ok), shared(&before));
        let kids: Vec<String> = ok.iter().filter(|g| after.contains(g)).cloned().collect();
        let target = if ls == bs || ls == os {
            let mut t = kids.clone();
            for g in before.iter().filter(|g| after.contains(g) && !kids.contains(g)) {
                place_after(&mut t, g, &before);
            }
            t
        } else {
            if os != bs {
                kept.push(format!("kept live's child order under {} (main reordered them too)", live.path(l)));
            }
            let mut t: Vec<String> = before.iter().filter(|g| after.contains(g)).cloned().collect();
            for g in kids.iter().filter(|g| !before.contains(g)) {
                place_after(&mut t, g, &kids);
            }
            t
        };
        let mut same = (target.clone(), after.clone());
        same.0.sort();
        same.1.sort();
        if target != after && same.0 == same.1 {
            out.push(json!({"op": "order", "gid": pg, "children": target, "expect": after, "path": ours.path(i)}));
        }
    }
    m.kept.extend(kept);
    out
}

/// Values a land wrote that read back otherwise after the settle wait (someone else's write
/// won): `(gid, key, path, ours, now)`. `now` is the settled serialization; an assembly CFrame
/// Studio settled a hair away from what was written reads back as written ([`same_key_live`]).
pub fn read_back(ours: &Tree, now: &Tree, written: &[(String, String)]) -> Vec<(String, String, String, String, String)> {
    let (ob, nb) = (ours.by_gid(), now.by_gid());
    let mut out = vec![];
    for (g, k) in written {
        let Some(&i) = ob.get(g.as_str()) else { continue };
        match nb.get(g.as_str()) {
            Some(&j) if same_key_live(ours, i, now, j, k) => {}
            Some(&j) => out.push((g.clone(), k.clone(), now.path(j), key_words(ours, i, k), key_words(now, j, k))),
            None => out.push((g.clone(), k.clone(), ours.path(i), key_words(ours, i, k), "(the instance is gone)".into())),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::GATE_ID;
    use rbx_dom_weak::types::{Attributes, CFrame, Color3uint8, Matrix3, Vector3};
    use rbx_dom_weak::{InstanceBuilder, WeakDom};

    /// A model `M` with parts `(name, gid, color)`; a gid of "" leaves the part without one.
    fn unit(parts: &[(&str, &str, u8)]) -> Tree {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        let m = dom.insert(root, InstanceBuilder::new("Model").with_name("M").with_property("Attributes", Attributes::new().with(GATE_ID, "m")));
        for (name, g, c) in parts {
            let mut b = InstanceBuilder::new("Part")
                .with_name(*name)
                .with_property("Color", Color3uint8::new(*c, 0, 0))
                .with_property("CFrame", CFrame::new(Vector3::new(0.0, 0.0, 0.0), Matrix3::identity()));
            if !g.is_empty() {
                b = b.with_property("Attributes", Attributes::new().with(GATE_ID, *g));
            }
            dom.insert(m, b);
        }
        let mut out = vec![];
        rbx_binary::to_writer(&mut out, &dom, &[m]).unwrap();
        Tree::read(&out).unwrap().pruned()
    }

    /// A model `M` (gid `m`) with instances `(name, gid, class, parent index or None for M,
    /// color)`; parents come before their children.
    fn nested(parts: &[(&str, &str, &str, Option<usize>, u8)]) -> Tree {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        let m = dom.insert(root, InstanceBuilder::new("Model").with_name("M").with_property("Attributes", Attributes::new().with(GATE_ID, "m")));
        let mut refs = vec![];
        for (name, g, class, parent, c) in parts {
            let b = InstanceBuilder::new(*class)
                .with_name(*name)
                .with_property("Color", Color3uint8::new(*c, 0, 0))
                .with_property("CFrame", CFrame::new(Vector3::new(0.0, 0.0, 0.0), Matrix3::identity()))
                .with_property("Attributes", Attributes::new().with(GATE_ID, *g));
            refs.push(dom.insert(parent.map(|p| refs[p]).unwrap_or(m), b));
        }
        let mut out = vec![];
        rbx_binary::to_writer(&mut out, &dom, &[m]).unwrap();
        Tree::read(&out).unwrap().pruned()
    }

    fn none(_: &str, _: &str) -> bool {
        false
    }

    #[test]
    fn a_delete_never_takes_an_instance_main_keeps_that_a_person_moved_into_it() {
        // base and main: M > Crate, Shed; main deletes Shed; live: a person dragged Crate into Shed
        let base = nested(&[("Crate", "c", "Part", None, 1), ("Shed", "s", "Part", None, 2)]);
        let ours = nested(&[("Crate", "c", "Part", None, 1)]);
        let live = nested(&[("Shed", "s", "Part", None, 2), ("Crate", "c", "Part", Some(0), 1)]);
        let all = |_: &str, _: &str| true;
        for take in [&none as Take, &all as Take] {
            let m = merge(&base, &ours, &live, take);
            assert!(!m.ops.iter().any(|o| o["op"] == "delete"), "{:?}", m.ops);
            assert_eq!(m.conflicts.len(), 1, "{:?}", m.conflicts);
            let c = &m.conflicts[0];
            assert_eq!((c.gid.as_str(), c.prop.as_deref(), c.base.as_str(), c.ours.as_str(), c.live.as_str()), ("c", Some("Parent"), "M", "M", "M.Shed"), "{}", c.text);
        }
        // main moved Crate out of Shed itself: a move first, then the delete, which names it in keep
        let base = nested(&[("Shed", "s", "Part", None, 2), ("Crate", "c", "Part", Some(0), 1)]);
        let m = merge(&base, &ours, &base, &none);
        assert!(m.conflicts.is_empty(), "{:?}", m.conflicts);
        let kinds: Vec<&str> = m.ops.iter().filter_map(|o| o["op"].as_str()).collect();
        assert_eq!(kinds, vec!["move", "delete"], "{:?}", m.ops);
        assert_eq!(m.ops[1]["keep"], json!(["c"]));
    }

    /// Studio gives a script a new ScriptGuid whenever it is put in the place: by a land that
    /// inserts or replaces it, too.
    #[test]
    fn a_scripts_new_guid_is_no_live_edit() {
        let unit = |script: Option<(&str, &str)>| {
            let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
            let root = dom.root_ref();
            let m = dom.insert(root, InstanceBuilder::new("Model").with_name("M").with_property("Attributes", Attributes::new().with(GATE_ID, "m")));
            if let Some((source, guid)) = script {
                let s = InstanceBuilder::new("Script").with_name("Opener").with_property("Source", source).with_property("ScriptGuid", guid);
                dom.insert(m, s.with_property("Attributes", Attributes::new().with(GATE_ID, "s")));
            }
            let mut out = vec![];
            rbx_binary::to_writer(&mut out, &dom, &[m]).unwrap();
            Tree::read(&out).unwrap().pruned()
        };
        let base = unit(Some(("print(1)", "{A}")));
        assert!(base.nodes[1].props.contains_key("ScriptGuid"), "the file really holds one");
        let kinds = |m: &Merge| m.ops.iter().filter_map(|o| o["op"].as_str().map(str::to_string)).collect::<Vec<_>>();
        // the place's own script has the guid Studio gave it when an earlier land put it in
        let live = unit(Some(("print(1)", "{B}")));
        for (ours, want) in [(unit(Some(("print(2)", "{A}"))), "replace"), (unit(None), "delete")] {
            let m = merge(&base, &ours, &live, &none);
            assert!(m.conflicts.is_empty() && m.kept.is_empty(), "{:?} {:?}", m.conflicts, m.kept);
            assert_eq!(kinds(&m), vec![want], "{:?}", m.ops);
            // a person's edit to it still refuses
            let m = merge(&base, &ours, &unit(Some(("print(3)", "{B}"))), &none);
            assert_eq!((m.conflicts.len(), kinds(&m).len()), (1, 0), "{:?} {:?}", m.conflicts, m.ops);
            assert!(m.conflicts[0].text.contains("Source") && !m.conflicts[0].text.contains("ScriptGuid"), "{:?}", m.conflicts);
        }
        // main built the same script again: nothing to land
        let m = merge(&base, &unit(Some(("print(1)", "{C}"))), &live, &none);
        assert!(m.ops.is_empty() && m.conflicts.is_empty() && m.kept.is_empty(), "{:?} {:?} {:?}", m.ops, m.conflicts, m.kept);
        assert!(base.same_content(&live) && !base.same_content(&unit(Some(("print(2)", "{A}")))));
    }

    #[test]
    fn a_replace_live_already_holds_is_not_planned_again() {
        // main changes Sign's class (a replace) and Lamp's colour; an earlier land wrote the
        // replace but kept its old stamp (contended): live has ours' Sign, a person's Lamp edit
        let base = nested(&[("Sign", "s", "Part", None, 1), ("Lamp", "l", "Part", None, 2), ("Box", "b", "Part", None, 3)]);
        let ours = nested(&[("Sign", "s", "WedgePart", None, 1), ("Lamp", "l", "Part", None, 9), ("Box", "b", "Part", None, 3)]);
        let live = nested(&[("Sign", "s", "WedgePart", None, 1), ("Lamp", "l", "Part", None, 2), ("Box", "b", "Part", None, 7)]);
        let m = merge(&base, &ours, &live, &none);
        assert!(m.conflicts.is_empty(), "{:?}", m.conflicts);
        assert!(!m.ops.iter().any(|o| o["op"] == "replace"), "{:?}", m.ops);
        assert_eq!((m.ops.len(), m.ops[0]["gid"].as_str()), (1, Some("l")), "{:?}", m.ops);
        assert_eq!(m.already_replaced, vec!["s".to_string()]);
        // still Part live: a replace, base left it as it was
        let live = nested(&[("Sign", "s", "Part", None, 1), ("Lamp", "l", "Part", None, 2), ("Box", "b", "Part", None, 7)]);
        let m = merge(&base, &ours, &live, &none);
        assert!(m.conflicts.is_empty(), "{:?}", m.conflicts);
        assert!(m.ops.iter().any(|o| o["op"] == "replace" && o["gid"] == "s"), "{:?}", m.ops);
        // ... but not over a person's edit to it
        let live = nested(&[("Sign", "s", "Part", None, 5), ("Lamp", "l", "Part", None, 2), ("Box", "b", "Part", None, 7)]);
        let m = merge(&base, &ours, &live, &none);
        assert_eq!(m.conflicts.len(), 1, "{:?}", m.conflicts);
        assert!(m.conflicts[0].live.contains("Color"), "{:?}", m.conflicts);
    }

    #[test]
    fn a_generators_own_attributes_are_no_edit_to_what_main_deletes() {
        // M > Wall, with these attributes
        let wall = |class: &str, attrs: &[(&str, f64)]| {
            let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
            let root = dom.root_ref();
            let m = dom.insert(root, InstanceBuilder::new("Model").with_name("M").with_property("Attributes", Attributes::new().with(GATE_ID, "m")));
            if !class.is_empty() {
                let a = attrs.iter().fold(Attributes::new().with(GATE_ID, "w"), |a, (k, v)| a.with(*k, *v));
                dom.insert(m, InstanceBuilder::new(class).with_name("Wall").with_property("Attributes", a));
            }
            let mut out = vec![];
            rbx_binary::to_writer(&mut out, &dom, &[m]).unwrap();
            Tree::read(&out).unwrap().pruned()
        };
        let made = |g: &str, a: &str, now: Option<&Variant>| match a {
            "RibPitch" => g == "w" && now.is_none(),
            "PanelWidth" => g == "w" && now == Some(&Variant::Float64(2.6)),
            _ => a == "Height",
        };
        let pm = "ProceduralModel";
        let base = wall(pm, &[("RibPitch", 1.0), ("Height", 8.0)]);
        let ours = wall("", &[]);
        let of = |base: &Tree, live: &Tree| merge_made(base, &ours, live, &none, &made);
        let live = wall(pm, &[("PanelWidth", 2.6), ("Height", 8.0)]);
        let m = of(&base, &live);
        assert!(m.conflicts.is_empty() && m.ops.len() == 1 && m.ops[0]["op"] == "delete", "{:?} {:?}", m.conflicts, m.ops);
        // nobody says the generator did it
        assert_eq!(merge(&base, &ours, &live, &none).conflicts.len(), 1);
        // a person's: a value changed, a tuned new one, a note
        for live in [
            wall(pm, &[("PanelWidth", 2.6), ("Height", 9.0)]),
            wall(pm, &[("PanelWidth", 3.0), ("Height", 8.0)]),
            wall(pm, &[("PanelWidth", 2.6), ("Height", 8.0), ("Note", 1.0)]),
        ] {
            let m = of(&base, &live);
            assert!(m.ops.is_empty() && m.conflicts.len() == 1 && !m.conflicts[0].text.contains("RibPitch"), "{:?}", m.conflicts);
        }
        // not a ProceduralModel
        let m = of(&wall("Model", &[("RibPitch", 1.0)]), &wall("Model", &[]));
        assert_eq!(m.conflicts.len(), 1, "{:?}", m.conflicts);
    }

    #[test]
    fn main_sets_an_attribute_over_the_generators_own() {
        // M > Wall (a ProceduralModel), with these attributes
        let wall = |attrs: &[(&str, f64)]| {
            let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
            let root = dom.root_ref();
            let m = dom.insert(root, InstanceBuilder::new("Model").with_name("M").with_property("Attributes", Attributes::new().with(GATE_ID, "m")));
            let a = attrs.iter().fold(Attributes::new().with(GATE_ID, "w"), |a, (k, v)| a.with(*k, *v));
            dom.insert(m, InstanceBuilder::new("ProceduralModel").with_name("Wall").with_property("Attributes", a));
            let mut out = vec![];
            rbx_binary::to_writer(&mut out, &dom, &[m]).unwrap();
            Tree::read(&out).unwrap().pruned()
        };
        // the generator added PanelWidth = 2.6 and dropped RibPitch
        let made = |g: &str, a: &str, now: Option<&Variant>| {
            g == "w" && ((a == "PanelWidth" && now == Some(&Variant::Float64(2.6))) || (a == "RibPitch" && now.is_none()))
        };
        let base = wall(&[("RibPitch", 1.0), ("Height", 8.0)]);
        let live = wall(&[("PanelWidth", 2.6), ("Height", 8.0)]);
        // main sets the new one: a set over the generator's value, no clash
        let ours = wall(&[("PanelWidth", 6.0), ("Height", 8.0)]);
        let m = merge_made(&base, &ours, &live, &none, &made);
        assert!(m.conflicts.is_empty(), "{:?}", m.conflicts);
        assert_eq!(m.ops.len(), 1, "{:?}", m.ops);
        assert_eq!((m.ops[0]["op"].as_str(), m.ops[0]["name"].as_str()), (Some("attr"), Some("PanelWidth")), "{:?}", m.ops);
        // main sets the dropped one again: written back
        let ours = wall(&[("RibPitch", 2.0), ("Height", 8.0)]);
        let m = merge_made(&base, &ours, &live, &none, &made);
        assert!(m.conflicts.is_empty() && m.ops.len() == 1 && m.ops[0]["name"] == "RibPitch", "{:?} {:?}", m.conflicts, m.ops);
        // main leaves both: live keeps the generator's, nothing written, nothing reported kept
        let m = merge_made(&base, &base, &live, &none, &made);
        assert!(m.conflicts.is_empty() && m.ops.is_empty() && m.kept.is_empty(), "{:?} {:?} {:?}", m.conflicts, m.ops, m.kept);
        // nobody says the generator did it, or a person tuned it: still a clash
        let ours = wall(&[("PanelWidth", 6.0), ("Height", 8.0)]);
        assert_eq!(merge(&base, &ours, &live, &none).conflicts.len(), 1);
        let tuned = wall(&[("PanelWidth", 3.0), ("Height", 8.0)]);
        assert_eq!(merge_made(&base, &ours, &tuned, &none, &made).conflicts.len(), 1);
        // a value changed on both sides is a person's, whatever the generator did
        let ours = wall(&[("PanelWidth", 6.0), ("Height", 9.0)]);
        let live = wall(&[("PanelWidth", 2.6), ("Height", 7.0)]);
        let m = merge_made(&base, &ours, &live, &none, &made);
        assert!(m.conflicts.len() == 1 && m.conflicts[0].prop.as_deref() == Some("@Height"), "{:?}", m.conflicts);
    }

    /// A unit moved by `PivotTo` in a copy, as Studio serialized it.
    fn fixture(name: &str) -> Tree {
        Tree::read(&std::fs::read(format!("{}/tests/fixtures/pivot/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()).unwrap().pruned()
    }

    fn pivot(x: f32) -> Variant {
        Variant::OptionalCFrame(Some(CFrame::new(Vector3::new(x, 0.0, 0.0), Matrix3::identity())))
    }

    #[test]
    fn a_moved_procedural_model_lands_as_one_pivot_op() {
        let (base, ours) = (fixture("root0.rbxm"), fixture("root1.rbxm"));
        let g = gid(&base, 0).to_string();
        let with = |t: &Tree, k: &str, v: Variant| {
            let mut t = t.clone();
            t.nodes[0].props.insert(k.into(), v);
            t
        };
        let mesh = Variant::CFrame(CFrame::new(Vector3::new(1.0, 2.0, 3.0), Matrix3::identity()));
        // live as the last land left it, or with a mesh cache of its own (an earlier move landed)
        for live in [base.clone(), with(&base, "ModelMeshCFrame", mesh.clone())] {
            let m = merge(&base, &ours, &live, &none);
            assert!(m.conflicts.is_empty() && m.kept.is_empty() && m.removes.is_empty(), "{m:?}");
            assert_eq!(m.ops.len(), 1, "{:?}", m.ops);
            let o = &m.ops[0];
            assert_eq!((o["op"].as_str(), o["prop"].as_str(), o["gid"].as_str()), (Some("pivot"), Some("WorldPivot"), Some(g.as_str())));
            assert_eq!((&o["value"]["t"], &o["value"]["v"][2], &o["expect"]["v"][2]), (&json!("CF"), &json!("6.5e1"), &json!("4e1")), "{o}");
            assert_eq!(m.written, vec![(g.clone(), "WorldPivotData".to_string())]);
            assert!(!m.needs_blob());
            // what it wrote reads back, the mesh cache it couldn't write aside
            let landed = with(&live, "WorldPivotData", ours.nodes[0].props["WorldPivotData"].clone());
            assert!(read_back(&ours, &landed, &m.written).is_empty());
            assert_eq!(read_back(&ours, &live, &m.written).len(), 1);
            let m = merge(&ours, &ours, &landed, &none);
            assert!(m.ops.is_empty() && m.conflicts.is_empty() && m.kept.is_empty(), "{m:?}");
        }
        // a person's edit to another property is kept
        let mut live = base.clone();
        live.nodes[0].attrs.insert("CapHeight".into(), Variant::Float64(9.0));
        let m = merge(&base, &ours, &live, &none);
        assert!(m.conflicts.is_empty(), "{:?}", m.conflicts);
        assert_eq!((m.ops.len(), m.kept.len()), (1, 1), "{m:?}");
        // only a person moved it: kept
        let live = with(&with(&base, "WorldPivotData", pivot(5.0)), "ModelMeshCFrame", mesh);
        let m = merge(&base, &base, &live, &none);
        assert!(m.ops.is_empty() && m.conflicts.is_empty(), "{m:?}");
        assert_eq!(m.kept.len(), 1, "{:?}", m.kept);
        // both moved it: a clash with three values, which --take-ours settles
        let m = merge(&base, &ours, &live, &none);
        assert!(m.ops.is_empty() && m.conflicts.len() == 1, "{m:?}");
        let c = &m.conflicts[0];
        assert_eq!((c.prop.as_deref(), c.needs_replace), (Some("WorldPivotData"), false));
        assert!(c.base.contains("(140, 2, 40)") && c.ours.contains("(140, 2, 65)") && c.live.contains("(5, 0, 0)"), "{c:?}");
        let m = merge(&base, &ours, &live, &|x: &str, k: &str| x == g && k == "WorldPivotData");
        assert_eq!((m.conflicts.len(), &m.ops[0]["expect"]["v"][0]), (0, &json!("5e0")), "{m:?}");
        // where a live one's content is without a pivot isn't known, and nothing unsets one: refused,
        // saying what and that it isn't a clash
        let unset = with(&base, "WorldPivotData", Variant::OptionalCFrame(None));
        for (b, o, l) in [(&unset, &ours, &unset), (&base, &unset, &base)] {
            let m = merge(b, o, l, &|_: &str, _: &str| true);
            assert!(m.ops.is_empty() && m.conflicts.len() == 1, "{m:?}");
            let c = &m.conflicts[0];
            assert!(c.needs_replace && c.ours.contains("WorldPivotData"), "{c:?}");
            assert_eq!((c.base.as_str(), c.live.as_str()), ("(as the last land left it)", "(as the last land left it)"));
        }
    }

    #[test]
    fn moved_models_inside_a_unit_need_no_replace() {
        let (base, ours) = (fixture("nested0.rbxm"), fixture("nested1.rbxm"));
        // a person recoloured a part of a model main moved
        let mut live = base.clone();
        let part = (0..live.nodes.len()).find(|i| live.nodes[*i].class == "Part" && live.path(*i).starts_with("Probe.A.")).unwrap();
        live.nodes[part].props.insert("Color".into(), Variant::Color3uint8(Color3uint8::new(1, 2, 3)));
        let m = merge(&base, &ours, &live, &none);
        assert!(m.conflicts.is_empty() && m.removes.is_empty(), "{m:?}");
        assert!(m.kept.len() == 1 && m.kept[0].contains("Color"), "{:?}", m.kept);
        let class = |o: &Value| ours.nodes[ours.by_gid()[o["gid"].as_str().unwrap()]].class.clone();
        let (mut plain, mut unset, mut pivots) = (0, 0, 0);
        for o in &m.ops {
            match (o["op"].as_str().unwrap(), o["prop"].as_str().unwrap()) {
                ("set", "CFrame") => {}
                ("set", "WorldPivot") => {
                    assert_eq!(class(o), "Model", "{o}");
                    *(if o["expect"]["t"] == "any" { &mut unset } else { &mut plain }) += 1;
                }
                ("pivot", "WorldPivot") => {
                    assert_eq!((class(o).as_str(), &o["expect"]["t"]), ("ProceduralModel", &json!("CF")), "{o}");
                    pivots += 1;
                }
                _ => panic!("{o}"),
            }
        }
        // A3, B3 had a pivot; A, B, D, D.N, D.NB had none; P, D.NP, D.NP_ generate
        assert_eq!((plain, unset, pivots), (2, 5, 3), "{:?}", m.ops);
    }

    /// The two-account test (2026-12-12): a crate the other account put in a landed hut stayed, but
    /// the land never said so.
    #[test]
    fn what_a_person_added_live_is_named_as_kept() {
        let (base, ours) = (unit(&[("A", "a", 1)]), unit(&[("A", "a", 9)]));
        let mut live = unit(&[("A", "a", 1), ("Crate", "c", 2)]);
        let c = live.by_gid()["c"];
        live.nodes[c].gid = None;
        let m = merge(&base, &ours, &live, &none);
        assert!(m.conflicts.is_empty() && m.ops.len() == 1, "{m:?}");
        assert!(m.kept.len() == 1 && m.kept[0].contains("Crate [Part]: added in the shared place, kept"), "{:?}", m.kept);
        // main has it too (it reached a copy): paired, main's own
        let ours = unit(&[("A", "a", 1), ("Crate", "c", 2)]);
        let m = merge(&base, &ours, &live, &none);
        assert!(m.kept.is_empty() && m.ops[0]["op"] == "pair", "{m:?}");
    }

    #[test]
    fn ours_and_live_merge_per_property_and_clash_on_the_same_one() {
        let base = unit(&[("A", "a", 1), ("B", "b", 2)]);
        let ours = unit(&[("A", "a", 9), ("B", "b", 2)]);
        // live changed B: kept, A set expecting base's value
        let live = unit(&[("A", "a", 1), ("B", "b", 7)]);
        let m = merge(&base, &ours, &live, &none);
        assert!(m.conflicts.is_empty(), "{:?}", m.conflicts);
        assert_eq!(m.ops.len(), 1, "{:?}", m.ops);
        assert_eq!((m.ops[0]["op"].as_str(), m.ops[0]["gid"].as_str(), m.ops[0]["prop"].as_str()), (Some("set"), Some("a"), Some("Color")));
        assert_eq!(m.ops[0]["expect"]["v"], json!([1, 0, 0]));
        assert_eq!(m.kept.len(), 1, "{:?}", m.kept);
        // live changed A too, otherwise: one conflict with three values
        let live = unit(&[("A", "a", 5), ("B", "b", 2)]);
        let m = merge(&base, &ours, &live, &none);
        assert!(m.ops.is_empty(), "{:?}", m.ops);
        assert_eq!(m.conflicts.len(), 1);
        let c = &m.conflicts[0];
        assert_eq!((c.prop.as_deref(), c.base.as_str(), c.ours.as_str(), c.live.as_str()), (Some("Color"), "RGB(1, 0, 0)", "RGB(9, 0, 0)", "RGB(5, 0, 0)"));
        // --take-ours: set, expecting live's value
        let take = |g: &str, k: &str| g == "a" && k == "Color";
        let m = merge(&base, &ours, &live, &take);
        assert!(m.conflicts.is_empty());
        assert_eq!(m.ops[0]["expect"]["v"], json!([5, 0, 0]));
        // the same value on both sides: nothing to do
        let m = merge(&base, &ours, &ours, &none);
        assert!(m.ops.is_empty() && m.conflicts.is_empty());
    }

    #[test]
    fn deletes_refuse_over_live_edits_and_new_instances_pair() {
        let base = unit(&[("A", "a", 1), ("B", "b", 2)]);
        let ours = unit(&[("A", "a", 1)]);
        let m = merge(&base, &ours, &base, &none);
        assert_eq!((m.ops.len(), m.ops[0]["op"].as_str(), m.removes.clone()), (1, Some("delete"), vec!["b".to_string()]));
        let live = unit(&[("A", "a", 1), ("B", "b", 3)]);
        let m = merge(&base, &ours, &live, &none);
        assert!(m.ops.is_empty() && m.conflicts.len() == 1, "{:?}", m.conflicts);
        assert!(m.conflicts[0].text.contains("deleted in main, changed in the shared place"), "{}", m.conflicts[0].text);
        // a part added by hand (no id) that the copy picked up and pull named "c": paired
        let ours = unit(&[("A", "a", 1), ("B", "b", 2), ("C", "c", 4)]);
        let live = unit(&[("A", "a", 1), ("B", "b", 2), ("C", "", 4)]);
        let m = merge(&base, &ours, &live, &none);
        assert!(m.conflicts.is_empty(), "{:?}", m.conflicts);
        assert_eq!(m.ops.len(), 1, "{:?}", m.ops);
        assert_eq!((m.ops[0]["op"].as_str(), m.ops[0]["gid"].as_str()), (Some("pair"), Some("c")));
        // ... with another colour live: paired and a conflict without a base
        let live = unit(&[("A", "a", 1), ("B", "b", 2), ("C", "", 6)]);
        let m = merge(&base, &ours, &live, &none);
        assert_eq!(m.conflicts.len(), 1, "{:?}", m.conflicts);
        assert!(m.conflicts[0].base.contains("added on both sides"));
        // nothing live to pair with: an insert
        let m = merge(&base, &ours, &base, &none);
        assert_eq!(m.ops[0]["op"].as_str(), Some("insert"));
        // duplicated ids live refuse by path
        let live = unit(&[("A", "a", 1), ("B", "b", 2), ("B", "b", 2)]);
        let m = merge(&base, &base, &live, &none);
        assert!(m.conflicts.iter().any(|c| c.text.contains("hold GateId b")), "{:?}", m.conflicts);
    }

    /// M's parts `(name, gid, class)`, in this order.
    fn kids(parts: &[(&str, &str, &str)]) -> Tree {
        let all: Vec<(&str, &str, &str, Option<usize>, u8)> = parts.iter().map(|(n, g, c)| (*n, *g, *c, None, 1)).collect();
        nested(&all)
    }

    /// The plan's `order` ops as `(parent, children, expect)`.
    fn orders(m: &Merge) -> Vec<(String, Value, Value)> {
        m.ops.iter().filter(|o| o["op"] == "order").map(|o| (o["gid"].as_str().unwrap().to_string(), o["children"].clone(), o["expect"].clone())).collect()
    }

    #[test]
    fn a_replace_plans_mains_child_order_back() {
        let base = kids(&[("A", "a", "Part"), ("B", "b", "Part"), ("C", "c", "Part"), ("D", "d", "Part")]);
        // a class change: only a replace delivers it, and the plugin puts B last
        let ours = kids(&[("A", "a", "Part"), ("B", "b", "WedgePart"), ("C", "c", "Part"), ("D", "d", "Part")]);
        let m = merge(&base, &ours, &base, &none);
        assert!(m.conflicts.is_empty() && m.kept.is_empty(), "{m:?}");
        let kinds: Vec<&str> = m.ops.iter().filter_map(|o| o["op"].as_str()).collect();
        assert_eq!(kinds, vec!["replace", "order"], "{:?}", m.ops);
        assert_eq!(orders(&m), vec![("m".to_string(), json!(["a", "b", "c", "d"]), json!(["a", "c", "d", "b"]))]);
        assert_eq!(crate::world::cli::op_words(&m.ops[1]), "put M's children back in order");
    }

    #[test]
    fn an_insert_in_the_middle_plans_an_order_op() {
        let base = kids(&[("A", "a", "Part"), ("B", "b", "Part"), ("C", "c", "Part")]);
        let ours = kids(&[("A", "a", "Part"), ("B", "b", "Part"), ("X", "x", "Part"), ("C", "c", "Part")]);
        let m = merge(&base, &ours, &base, &none);
        assert!(m.conflicts.is_empty(), "{:?}", m.conflicts);
        let kinds: Vec<&str> = m.ops.iter().filter_map(|o| o["op"].as_str()).collect();
        assert_eq!(kinds, vec!["insert", "order"], "{:?}", m.ops);
        assert_eq!(orders(&m), vec![("m".to_string(), json!(["a", "b", "x", "c"]), json!(["a", "b", "c", "x"]))]);
        // last in main too: nothing to put back
        let ours = kids(&[("A", "a", "Part"), ("B", "b", "Part"), ("C", "c", "Part"), ("X", "x", "Part")]);
        assert!(orders(&merge(&base, &ours, &base, &none)).is_empty());
    }

    #[test]
    fn a_persons_live_reorder_is_kept() {
        let base = kids(&[("A", "a", "Part"), ("B", "b", "Part"), ("C", "c", "Part")]);
        let ours = kids(&[("A", "a", "WedgePart"), ("B", "b", "Part"), ("C", "c", "Part")]);
        let live = kids(&[("C", "c", "Part"), ("A", "a", "Part"), ("B", "b", "Part")]);
        let m = merge(&base, &ours, &live, &none);
        assert!(m.conflicts.is_empty() && m.kept.is_empty(), "{m:?}");
        assert!(m.ops.iter().any(|o| o["op"] == "replace" && o["gid"] == "a"), "{:?}", m.ops);
        // live's order, A back in its live slot (not main's [a, b, c])
        assert_eq!(orders(&m), vec![("m".to_string(), json!(["c", "a", "b"]), json!(["c", "b", "a"]))]);
        // nothing else to do: live's order stays as it is
        let m = merge(&base, &base, &live, &none);
        assert!(m.ops.is_empty() && m.conflicts.is_empty(), "{m:?}");
        // a new instance of main's goes after its sibling in main
        let ours = kids(&[("A", "a", "Part"), ("X", "x", "Part"), ("B", "b", "Part"), ("C", "c", "Part")]);
        let m = merge(&base, &ours, &live, &none);
        assert_eq!(orders(&m), vec![("m".to_string(), json!(["c", "a", "x", "b"]), json!(["c", "a", "b", "x"]))]);
    }

    #[test]
    fn both_reordered_keeps_live_and_notes_it() {
        let base = kids(&[("A", "a", "Part"), ("B", "b", "Part"), ("C", "c", "Part")]);
        let ours = kids(&[("B", "b", "Part"), ("A", "a", "Part"), ("C", "c", "Part")]);
        let live = kids(&[("A", "a", "Part"), ("C", "c", "Part"), ("B", "b", "Part")]);
        let m = merge(&base, &ours, &live, &none);
        assert!(m.conflicts.is_empty() && m.ops.is_empty(), "{m:?}");
        assert!(m.kept.len() == 1 && m.kept[0].contains("kept live's child order under M"), "{:?}", m.kept);
        // with a replace: live's order still, the replaced one back in its live slot
        let ours = kids(&[("B", "b", "Part"), ("A", "a", "WedgePart"), ("C", "c", "Part")]);
        let m = merge(&base, &ours, &live, &none);
        assert!(m.conflicts.is_empty() && m.kept.len() == 1, "{m:?}");
        assert_eq!(orders(&m), vec![("m".to_string(), json!(["a", "c", "b"]), json!(["c", "b", "a"]))]);
        // both reordered the same way: nothing to keep or note
        let m = merge(&base, &ours, &kids(&[("B", "b", "Part"), ("A", "a", "Part"), ("C", "c", "Part")]), &none);
        assert!(m.conflicts.is_empty() && m.kept.is_empty(), "{m:?}");
        assert_eq!(orders(&m), vec![("m".to_string(), json!(["b", "a", "c"]), json!(["b", "c", "a"]))]);
    }

    #[test]
    fn a_persons_live_child_stays_after_the_ordered_ones() {
        // main changes B's class (a replace)
        let ours = kids(&[("A", "a", "Part"), ("B", "b", "WedgePart"), ("C", "c", "Part")]);
        let base_k = kids(&[("A", "a", "Part"), ("B", "b", "Part"), ("C", "c", "Part")]);
        // live: a person's part without an id, last
        let live = nested(&[("A", "a", "Part", None, 1), ("B", "b", "Part", None, 1), ("C", "c", "Part", None, 1)]);
        let mut with_p = live.clone();
        let p = with_p.nodes.len();
        let mut node = with_p.nodes[1].clone();
        (node.gid, node.name, node.children) = (None, "P".into(), vec![]);
        with_p.nodes.push(node);
        with_p.nodes[0].children.push(p);
        let m = merge(&base_k, &ours, &with_p, &none);
        assert!(m.conflicts.is_empty(), "{:?}", m.conflicts);
        // only ids, P never named (the plugin leaves it in its slot)
        assert_eq!(orders(&m), vec![("m".to_string(), json!(["a", "b", "c"]), json!(["a", "c", "b"]))]);
        // a person's part with an id of its own (moved in from elsewhere) keeps its place after A
        let mut with_q = live.clone();
        let mut node = with_q.nodes[1].clone();
        (node.gid, node.name, node.children) = (Some("q".into()), "Q".into(), vec![]);
        with_q.nodes.insert(2, node);
        for n in &mut with_q.nodes {
            n.children = vec![];
        }
        with_q.nodes[0].children = vec![1, 2, 3, 4];
        let m = merge(&base_k, &ours, &with_q, &none);
        assert!(m.conflicts.is_empty(), "{:?}", m.conflicts);
        assert_eq!(orders(&m), vec![("m".to_string(), json!(["a", "q", "b", "c"]), json!(["a", "q", "c", "b"]))]);
        // ... also when main replaces the one before it (which the plugin puts last)
        let ours = kids(&[("A", "a", "WedgePart"), ("B", "b", "Part"), ("C", "c", "Part")]);
        let m = merge(&base_k, &ours, &with_q, &none);
        assert!(m.conflicts.is_empty(), "{:?}", m.conflicts);
        assert_eq!(orders(&m), vec![("m".to_string(), json!(["a", "q", "b", "c"]), json!(["q", "b", "c", "a"]))]);
    }

    #[test]
    fn gates_own_earlier_replace_is_not_a_persons_reorder() {
        // main changes B's class; an earlier land replaced it (live holds main's class, B last)
        // but never got to its order op and kept the old stamp
        let base = kids(&[("A", "a", "Part"), ("B", "b", "Part"), ("C", "c", "Part"), ("D", "d", "Part")]);
        let ours = kids(&[("A", "a", "Part"), ("B", "b", "WedgePart"), ("C", "c", "Part"), ("D", "d", "Part")]);
        let live = kids(&[("A", "a", "Part"), ("C", "c", "Part"), ("D", "d", "Part"), ("B", "b", "WedgePart")]);
        let m = merge(&base, &ours, &live, &none);
        assert!(m.conflicts.is_empty() && m.kept.is_empty(), "{m:?}");
        assert_eq!(m.already_replaced, vec!["b".to_string()]);
        // main's order comes back, no replace again
        let kinds: Vec<&str> = m.ops.iter().filter_map(|o| o["op"].as_str()).collect();
        assert_eq!(kinds, vec!["order"], "{:?}", m.ops);
        assert_eq!(orders(&m), vec![("m".to_string(), json!(["a", "b", "c", "d"]), json!(["a", "c", "d", "b"]))]);
        // a person's id-less part after it doesn't change that
        let live = nested(&[("A", "a", "Part", None, 1), ("C", "c", "Part", None, 1), ("D", "d", "Part", None, 1), ("B", "b", "WedgePart", None, 1), ("Q", "q", "Part", None, 1)]);
        let m = merge(&base, &ours, &live, &none);
        assert_eq!(orders(&m), vec![("m".to_string(), json!(["a", "b", "q", "c", "d"]), json!(["a", "c", "d", "b", "q"]))]);
        // not last: a person put it there, and live's order stays
        let live = kids(&[("B", "b", "WedgePart"), ("A", "a", "Part"), ("C", "c", "Part"), ("D", "d", "Part")]);
        let m = merge(&base, &ours, &live, &none);
        assert!(m.conflicts.is_empty() && m.ops.is_empty() && m.kept.is_empty(), "{m:?}");
        // last, but a person also reordered the others: live's order stays
        let live = kids(&[("C", "c", "Part"), ("A", "a", "Part"), ("D", "d", "Part"), ("B", "b", "WedgePart")]);
        let m = merge(&base, &ours, &live, &none);
        assert!(m.conflicts.is_empty() && m.ops.is_empty(), "{m:?}");
        // two replaced, last in main's order: main's order back
        let ours = kids(&[("A", "a", "WedgePart"), ("B", "b", "WedgePart"), ("C", "c", "Part"), ("D", "d", "Part")]);
        let live = kids(&[("C", "c", "Part"), ("D", "d", "Part"), ("A", "a", "WedgePart"), ("B", "b", "WedgePart")]);
        let m = merge(&base, &ours, &live, &none);
        assert!(m.conflicts.is_empty() && m.kept.is_empty(), "{m:?}");
        assert_eq!(orders(&m), vec![("m".to_string(), json!(["a", "b", "c", "d"]), json!(["c", "d", "a", "b"]))]);
        // ... swapped: a person's doing, live's order stays
        let live = kids(&[("C", "c", "Part"), ("D", "d", "Part"), ("B", "b", "WedgePart"), ("A", "a", "WedgePart")]);
        let m = merge(&base, &ours, &live, &none);
        assert!(m.conflicts.is_empty() && m.ops.is_empty(), "{m:?}");
    }

    /// `n` parts under M with these ids, in this order (the first part's values copied).
    fn flat(ids: &[String], wedge: &[&str]) -> Tree {
        let mut t = kids(&[("P", "p", "Part")]);
        let proto = t.nodes[1].clone();
        t.nodes.truncate(1);
        t.nodes[0].children.clear();
        for g in ids {
            let mut n = proto.clone();
            (n.gid, n.name, n.parent) = (Some(g.clone()), g.to_uppercase(), Some(0));
            if wedge.contains(&g.as_str()) {
                n.class = "WedgePart".into();
            }
            let at = t.nodes.len();
            t.nodes[0].children.push(at);
            t.nodes.push(n);
        }
        t
    }

    #[test]
    fn plan_order_on_a_large_flat_parent_is_fast() {
        let n = 20000;
        let c = |j: usize| format!("c{j}");
        let base_ids: Vec<String> = (0..n).map(c).collect();
        // main: C0 moved last, C5 a WedgePart (a replace puts it last live)
        let mut ours_ids: Vec<String> = (1..n).map(c).collect();
        ours_ids.push(c(0));
        // live: base's order with a person's part (its own id) after every fourth
        let mut live_ids = vec![];
        for j in 0..n {
            live_ids.push(c(j));
            if j % 4 == 3 {
                live_ids.push(format!("q{j}"));
            }
        }
        let (base, ours, live) = (flat(&base_ids, &[]), flat(&ours_ids, &["c5"]), flat(&live_ids, &[]));
        let m = merge(&base, &ours, &live, &none);
        assert!(m.conflicts.is_empty(), "{:?}", m.conflicts.first());
        // the person's 5000 parts: the first ones named, the rest counted
        assert!(m.kept.len() == ADDED_LISTED + 1 && m.kept[ADDED_LISTED] == "4950 more added in the shared place, kept", "{:?}", m.kept.last());
        let mut want = vec![];
        for g in &ours_ids {
            want.push(g.clone());
            let j: usize = g[1..].parse().unwrap();
            if j % 4 == 3 {
                want.push(format!("q{j}"));
            }
        }
        let mut expect: Vec<String> = live_ids.iter().filter(|g| *g != "c5").cloned().collect();
        expect.push(c(5));
        let o = orders(&m);
        assert_eq!(o.len(), 1);
        assert_eq!((o[0].0.as_str(), &o[0].1, &o[0].2), ("m", &json!(want), &json!(expect)));
        // nothing reordered in main: no order op
        let m = merge(&base, &base, &live, &none);
        assert!(m.ops.is_empty() && m.conflicts.is_empty(), "{:?}", m.ops.first());
    }

    #[test]
    fn plan_order_matches_the_simple_version() {
        // small random three-way cases under two parents, X and Y: the plan with the fast child
        // order must equal the plan with the simple one, ops and notes
        let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut rnd = |k: u64| -> u64 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) % k
        };
        // per parent (0 = X, 1 = Y): its children's (gid, class), in order
        type Side = [Vec<(String, &'static str)>; 2];
        fn build(side: &Side) -> Tree {
            let mut parts: Vec<(&str, &str, &str, Option<usize>, u8)> = vec![("X", "x", "Part", None, 1), ("Y", "y", "Part", None, 1)];
            let names: Vec<String> = side.iter().flatten().map(|(g, _)| g.to_uppercase()).collect();
            let mut k = 0;
            for (p, list) in side.iter().enumerate() {
                for (g, class) in list {
                    parts.push((names[k].as_str(), g.as_str(), class, Some(p), 1));
                    k += 1;
                }
            }
            nested(&parts)
        }
        let mut ops_seen = HashSet::new();
        for _ in 0..300 {
            let mut base: Side = [vec![], vec![]];
            for g in ["a", "b", "c", "d", "e", "f"] {
                if rnd(5) > 0 {
                    base[rnd(2) as usize].push((g.to_string(), "Part"));
                }
            }
            // ours: drops, class changes, moves, new ones, reorders
            let mut ours: Side = [vec![], vec![]];
            for (p, list) in base.iter().enumerate() {
                for (g, _) in list {
                    if rnd(7) == 0 {
                        continue;
                    }
                    let class = if rnd(4) == 0 { "WedgePart" } else { "Part" };
                    let to = if rnd(6) == 0 { 1 - p } else { p };
                    ours[to].push((g.clone(), class));
                }
            }
            for g in ["n1", "n2"] {
                if rnd(3) == 0 {
                    let p = rnd(2) as usize;
                    let at = rnd(ours[p].len() as u64 + 1) as usize;
                    ours[p].insert(at, (g.to_string(), "Part"));
                }
            }
            for list in &mut ours {
                if rnd(3) == 0 && list.len() > 1 {
                    let (i, j) = (rnd(list.len() as u64) as usize, rnd(list.len() as u64) as usize);
                    list.swap(i, j);
                }
            }
            // live: drops, an earlier replace put last, a person's parts and reorders
            let class_in_ours = |g: &str| ours.iter().flatten().find(|(x, _)| x == g).map(|(_, c)| *c);
            let mut live: Side = [vec![], vec![]];
            for (p, list) in base.iter().enumerate() {
                for (g, _) in list {
                    if rnd(9) == 0 {
                        continue;
                    }
                    let to = if rnd(9) == 0 { 1 - p } else { p };
                    live[to].push((g.clone(), "Part"));
                }
            }
            for list in &mut live {
                for k in 0..list.len() {
                    if class_in_ours(&list[k].0) == Some("WedgePart") && rnd(2) == 0 {
                        let mut x = list.remove(k);
                        x.1 = "WedgePart";
                        list.push(x);
                    }
                }
                if rnd(4) == 0 && list.len() > 1 {
                    let (i, j) = (rnd(list.len() as u64) as usize, rnd(list.len() as u64) as usize);
                    list.swap(i, j);
                }
            }
            for g in ["p1", "p2"] {
                if rnd(3) == 0 {
                    let p = rnd(2) as usize;
                    let at = rnd(live[p].len() as u64 + 1) as usize;
                    live[p].insert(at, (g.to_string(), "Part"));
                }
            }
            let (bt, ot, lt) = (build(&base), build(&ours), build(&live));
            let fast = merge(&bt, &ot, &lt, &none);
            SIMPLE_ORDER.with(|s| s.set(true));
            let simple = merge(&bt, &ot, &lt, &none);
            SIMPLE_ORDER.with(|s| s.set(false));
            assert_eq!((&fast.ops, &fast.kept), (&simple.ops, &simple.kept), "base {base:?} ours {ours:?} live {live:?}");
            ops_seen.extend(fast.ops.iter().filter_map(|o| o["op"].as_str().map(String::from)));
            if !fast.kept.is_empty() {
                ops_seen.insert("kept".into());
            }
        }
        // the cases reached every kind of op that moves children, and a kept order
        for k in ["insert", "move", "replace", "delete", "order", "kept"] {
            assert!(ops_seen.contains(k), "no {k} in {ops_seen:?}");
        }
    }

    #[test]
    fn no_order_op_when_live_already_matches() {
        let base = kids(&[("A", "a", "Part"), ("B", "b", "Part"), ("C", "c", "Part"), ("D", "d", "Part")]);
        // the last one replaced: it ends where it was
        let ours = kids(&[("A", "a", "Part"), ("B", "b", "Part"), ("C", "c", "Part"), ("D", "d", "WedgePart")]);
        let m = merge(&base, &ours, &base, &none);
        assert!(m.conflicts.is_empty() && orders(&m).is_empty(), "{m:?}");
        assert_eq!(m.ops.len(), 1, "{:?}", m.ops);
        // nothing changed anywhere
        let m = merge(&base, &base, &base, &none);
        assert!(m.ops.is_empty() && m.conflicts.is_empty() && m.kept.is_empty(), "{m:?}");
        // main's own reorder, live as base left it: an order op with no other op
        let ours = kids(&[("B", "b", "Part"), ("A", "a", "Part"), ("C", "c", "Part"), ("D", "d", "Part")]);
        let m = merge(&base, &ours, &base, &none);
        assert_eq!(orders(&m), vec![("m".to_string(), json!(["b", "a", "c", "d"]), json!(["a", "b", "c", "d"]))]);
        // ... and live already in main's order: none
        assert!(merge(&base, &ours, &ours, &none).ops.is_empty());
    }

    /// `t` with part `g`'s CFrame moved `dx` studs along x (and its first rotation row's y entry
    /// set to `r`).
    fn moved(t: &Tree, g: &str, dx: f32, r: f32) -> Tree {
        let mut t = t.clone();
        let i = t.by_gid()[g];
        let Some(Variant::CFrame(c)) = t.nodes[i].props.get("CFrame").cloned() else { panic!("{g} has no CFrame") };
        let mut m = c.orientation;
        m.x.y = r;
        t.nodes[i].props.insert("CFrame".into(), Variant::CFrame(CFrame::new(Vector3::new(c.position.x + dx, c.position.y, c.position.z), m)));
        t
    }

    fn sets_of(m: &Merge) -> Vec<(String, String)> {
        m.ops.iter().filter(|o| o["op"] == "set").map(|o| (o["gid"].as_str().unwrap_or("").to_string(), o["prop"].as_str().unwrap_or("").to_string())).collect()
    }

    #[test]
    fn read_back_ignores_weld_drift() {
        let ours = unit(&[("A", "a", 1), ("B", "b", 2)]);
        let written = vec![("a".to_string(), "CFrame".to_string())];
        // Studio settled the written CFrame 2.5e-4 studs (and a rotation ulp) away: as written
        let now = moved(&ours, "a", 2.5e-4, 1e-6);
        assert!(read_back(&ours, &now, &written).is_empty(), "{:?}", read_back(&ours, &now, &written));
        // someone else's write (0.01 studs) is still contended
        let now = moved(&ours, "a", 0.01, 0.0);
        let lost = read_back(&ours, &now, &written);
        assert_eq!(lost.len(), 1, "{lost:?}");
        assert_eq!((lost[0].0.as_str(), lost[0].1.as_str()), ("a", "CFrame"));
        // other keys read back exactly
        let mut now = ours.clone();
        let j = now.by_gid()["b"];
        now.nodes[j].props.insert("Color".into(), Variant::Color3uint8(Color3uint8::new(3, 0, 0)));
        assert_eq!(read_back(&ours, &now, &[("b".to_string(), "Color".to_string())]).len(), 1);
    }

    #[test]
    fn merge_drifted_live_is_not_kept_or_clash() {
        let base = unit(&[("A", "a", 1), ("B", "b", 2)]);
        let live = moved(&base, "a", 2.5e-4, 1e-6);
        // main left A alone: nothing to write, and the drift isn't a person's edit to keep
        let m = merge(&base, &base, &live, &none);
        assert!(m.ops.is_empty() && m.kept.is_empty() && m.conflicts.is_empty(), "{:?} {:?} {:?}", m.ops, m.kept, m.conflicts);
        // main moved A 5 studs: one set, expecting live's drifted value, no clash
        let ours = moved(&base, "a", 5.0, 0.0);
        let m = merge(&base, &ours, &live, &none);
        assert!(m.conflicts.is_empty() && m.kept.is_empty(), "{:?} {:?}", m.conflicts, m.kept);
        assert_eq!(sets_of(&m), vec![("a".to_string(), "CFrame".to_string())], "{:?}", m.ops);
        assert_eq!(m.written, vec![("a".to_string(), "CFrame".to_string())]);
        let la = live.by_gid()["a"];
        assert_eq!(m.ops[0]["expect"], encode(&live.nodes[la].props["CFrame"], &live, None).unwrap());
        // an earlier land wrote main's move and Studio settled it (its old stamp kept): live
        // holds main's value, no op and no clash
        let live = moved(&ours, "a", 2.5e-4, 1e-6);
        let m = merge(&base, &ours, &live, &none);
        assert!(m.ops.is_empty() && m.conflicts.is_empty(), "{:?} {:?}", m.ops, m.conflicts);
        // a person's real move (0.01 studs) is still kept, and clashes with main's
        let live = moved(&base, "a", 0.01, 0.0);
        assert_eq!(merge(&base, &base, &live, &none).kept.len(), 1);
        let m = merge(&base, &ours, &live, &none);
        assert_eq!(m.conflicts.len(), 1, "{:?}", m.conflicts);
        assert_eq!(m.conflicts[0].prop.as_deref(), Some("CFrame"));
        // main deletes a drifted part: deleted, not refused as edited live
        let ours = unit(&[("B", "b", 2)]);
        let live = moved(&base, "a", 2.5e-4, 1e-6);
        let m = merge(&base, &ours, &live, &none);
        assert!(m.conflicts.is_empty(), "{:?}", m.conflicts);
        assert!(m.ops.iter().any(|o| o["op"] == "delete" && o["gid"] == "a"), "{:?}", m.ops);
    }

    #[test]
    fn merge_tiny_ours_edit_still_lands() {
        let base = unit(&[("A", "a", 1)]);
        // main nudged A 5e-4 studs (under the settle tolerance): base against main is exact
        let ours = moved(&base, "a", 5e-4, 0.0);
        let m = merge(&base, &ours, &base, &none);
        assert!(m.conflicts.is_empty(), "{:?}", m.conflicts);
        assert_eq!(sets_of(&m), vec![("a".to_string(), "CFrame".to_string())], "{:?}", m.ops);
        // ... also over a live that drifted toward it
        let live = moved(&base, "a", 2.5e-4, 0.0);
        let m = merge(&base, &ours, &live, &none);
        assert!(m.conflicts.is_empty(), "{:?}", m.conflicts);
        assert_eq!(sets_of(&m), vec![("a".to_string(), "CFrame".to_string())], "{:?}", m.ops);
        // ... but not when live holds it exactly
        assert!(merge(&base, &ours, &ours, &none).ops.is_empty());
    }

    #[test]
    fn exact_mode_clashes_on_a_sub_tolerance_edit_the_copy_holds() {
        // `gate world merge`: base, theirs (written) and ours (held in the copy) are all git
        // files. Ours nudged A 5e-4 studs, theirs moved it 5 studs
        let base = unit(&[("A", "a", 1), ("B", "b", 2)]);
        let ours = moved(&base, "a", 5e-4, 0.0);
        let theirs = moved(&base, "a", 5.0, 0.0);
        // settled (land): the nudge reads as Studio's noise and theirs overwrites it, no clash
        let m = merge(&base, &theirs, &ours, &none);
        assert!(m.conflicts.is_empty(), "{:?}", m.conflicts);
        assert_eq!(sets_of(&m), vec![("a".to_string(), "CFrame".to_string())]);
        // exact: a clash on A.CFrame, nothing written
        let m = merge_exact(&base, &theirs, &ours, &none);
        assert_eq!(m.conflicts.len(), 1, "{:?}", m.conflicts);
        assert_eq!((m.conflicts[0].gid.as_str(), m.conflicts[0].prop.as_deref()), ("a", Some("CFrame")));
        assert!(sets_of(&m).is_empty(), "{:?}", m.ops);
        // taking theirs writes it, expecting ours' exact value
        let m = merge_exact(&base, &theirs, &ours, &|g, k| g == "a" && k == "CFrame");
        assert!(m.conflicts.is_empty(), "{:?}", m.conflicts);
        let la = ours.by_gid()["a"];
        assert_eq!(m.ops[0]["expect"], encode(&ours.nodes[la].props["CFrame"], &ours, None).unwrap());
    }

    #[test]
    fn exact_mode_keeps_a_sub_tolerance_edit_and_merges_the_rest() {
        let base = unit(&[("A", "a", 1), ("B", "b", 2)]);
        // ours nudged A, theirs recoloured B: theirs' colour is the one op; A stays ours'
        let ours = moved(&base, "a", 5e-4, 0.0);
        let mut theirs = base.clone();
        let j = theirs.by_gid()["b"];
        theirs.nodes[j].props.insert("Color".into(), Variant::Color3uint8(Color3uint8::new(9, 9, 9)));
        let m = merge_exact(&base, &theirs, &ours, &none);
        assert!(m.conflicts.is_empty(), "{:?}", m.conflicts);
        assert_eq!(sets_of(&m), vec![("b".to_string(), "Color".to_string())], "{:?}", m.ops);
        // ours deleted nothing, theirs deletes A, which ours nudged: exact sees the edit and
        // refuses the delete (settled mode would delete it)
        let theirs = unit(&[("B", "b", 2)]);
        assert!(merge(&base, &theirs, &ours, &none).conflicts.is_empty());
        let m = merge_exact(&base, &theirs, &ours, &none);
        assert_eq!(m.conflicts.len(), 1, "{:?}", m.conflicts);
        assert!(!m.ops.iter().any(|o| o["op"] == "delete"), "{:?}", m.ops);
    }
}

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
//! - **New in ours, new in live** (a person's hand-added part that reached the copy): an
//!   instance new in ours and one without a `GateId` in live, under the same parent, with the
//!   same `Name` and `ClassName`, unique on both sides, are the same instance added twice
//!   (`pair`): equal properties merge, different ones conflict (no base), and the live one takes
//!   ours' id. Without this the land would insert it a second time.
//! - **Deleted in ours:** deleted only when the live instance and everything under it is as base
//!   left it (no person's edit, no instance a person added under it); else refused.
//! - **Changed in ours, deleted live:** refused, never resurrected.
//! - **A property a plugin can't set** (or one in a chunk gate can't decode, compared by its
//!   bytes): delivered by `replace` (ours' instance, the live children moved across), only when
//!   the live instance equals base's in everything.
//! - **Duplicate ids in live** (Ctrl+D, copy-paste): refused by path, never guessed (the plugin
//!   finds instances by id, so an op on a duplicated id could land on the copy).
//!
//! `take` (`--take-ours <unit>/<gid>.<prop>`) resolves one conflict in ours' favour: the op then
//! expects the live value the plan read. `<unit>/<gid>` takes every conflict of that instance,
//! deleting over a live edit and replacing over one included. Nothing brings back an instance
//! deleted live.

use super::text::{enum_of, words};
use super::tree::{same_value, Tree};
use super::value::{encode, settable};
use rbx_dom_weak::types::Variant;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap, HashSet};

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
}

/// What a land does to one unit.
#[derive(Debug, Default)]
pub struct Merge {
    /// In the order the plugin applies them: `pair`, `insert`, `move`, `replace`, `set` /
    /// `attr` / `tags`, `delete` (the plugin writes a unit's assembly sets together).
    pub ops: Vec<Value>,
    pub conflicts: Vec<Conflict>,
    /// Live edits the merge keeps, in words (a combination nobody tested in a copy).
    pub kept: Vec<String>,
    /// `(gid, key)` of every value a `set`, `attr` or `tags` op writes: read back after the
    /// settle wait (`contended`).
    pub written: Vec<(String, String)>,
    /// Instances `delete` or `replace` takes away: the plugin scans the place for references
    /// into them (inbound refs) before the land writes.
    pub removes: Vec<String>,
}

impl Merge {
    /// Whether the plugin needs ours' rbxm (inserts and replaces take instances from it).
    pub fn needs_blob(&self) -> bool {
        self.ops.iter().any(|o| matches!(o["op"].as_str(), Some("insert" | "replace")))
    }
}

/// Whether `--take-ours` names `(gid, key)`; `key` `*` asks for the instance as a whole.
pub type Take<'a> = &'a dyn Fn(&str, &str) -> bool;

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

fn same_key(a: &Tree, ai: usize, b: &Tree, bi: usize, key: &str) -> bool {
    match (key_val(a, ai, key), key_val(b, bi, key)) {
        (KeyVal::Prop(x), KeyVal::Prop(y)) => same_value(x, a, y, b),
        (KeyVal::Text(x), KeyVal::Text(y)) => x == y,
        (KeyVal::Tags(x), KeyVal::Tags(y)) => x == y,
        _ => false,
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

/// Every key two nodes carry between them: `Name`, the properties, `@attributes`, `Tags`.
fn keys(a: &Tree, ai: usize, b: &Tree, bi: usize, c: Option<(&Tree, usize)>) -> Vec<String> {
    let mut k: BTreeSet<String> = BTreeSet::new();
    k.insert("Name".into());
    k.insert("Tags".into());
    for (t, i) in [(a, ai), (b, bi)].into_iter().chain(c) {
        let n = &t.nodes[i];
        k.extend(n.props.keys().cloned());
        k.extend(n.attrs.keys().map(|a| format!("@{a}")));
    }
    k.into_iter().collect()
}

/// What differs between node `ai` of `a` and node `bi` of `b` (parents by `GateId`), in words.
fn node_diff(a: &Tree, ai: usize, b: &Tree, bi: usize, opaque: &HashSet<String>) -> Vec<String> {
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
        if !same_key(a, ai, b, bi, &k) {
            out.push(format!("{path}: {k} {} -> {}", key_words(a, ai, &k), key_words(b, bi, &k)));
        }
    }
    if opaque.contains(&y.class) {
        out.push(format!("{path}: a property gate can't read changed ({} instances, compared by its bytes)", y.class));
    }
    out
}

/// Classes whose opaque chunk differs between two trees.
fn opaque_changed(a: &Tree, b: &Tree) -> HashSet<String> {
    let ka: HashMap<(&str, &str), &str> = a.opaque.iter().map(|o| ((o.class.as_str(), o.prop.as_str()), o.sha.as_str())).collect();
    let kb: HashMap<(&str, &str), &str> = b.opaque.iter().map(|o| ((o.class.as_str(), o.prop.as_str()), o.sha.as_str())).collect();
    ka.keys().chain(kb.keys()).filter(|k| ka.get(*k) != kb.get(*k)).map(|k| k.0.to_string()).collect()
}

struct Cx<'a> {
    base: &'a Tree,
    ours: &'a Tree,
    live: &'a Tree,
    take: Take<'a>,
    /// live node -> the `GateId` it counts as (unique ids, and paired ones)
    lgid: Vec<Option<String>>,
    /// `GateId` -> live node
    lof: HashMap<String, usize>,
    bb: HashMap<&'a str, usize>,
    ob: HashMap<&'a str, usize>,
    opaque_ours: HashSet<String>,
    opaque_live: HashSet<String>,
}

impl Cx<'_> {
    fn live_parent(&self, l: usize) -> Option<String> {
        self.live.nodes[l].parent.and_then(|p| self.lgid[p].clone())
    }

    fn conflict(&self, m: &mut Merge, i: usize, prop: Option<&str>, base: String, ours: String, live: String) {
        let path = self.ours.path(i);
        let g = gid(self.ours, i).to_string();
        let what = prop.map(|p| format!(" {p}")).unwrap_or_default();
        let text = format!("{path} ({g}){what}: base {base} / main {ours} / live {live}");
        m.conflicts.push(Conflict { gid: g, path, prop: prop.map(String::from), base, ours, live, text });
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
        // what a plugin can't set goes by replace
        let mut why_replace: Vec<String> = vec![];
        if let Some(b) = b {
            if n.class != base.nodes[b].class {
                why_replace.push(format!("ClassName {} -> {}", base.nodes[b].class, n.class));
            }
            if self.opaque_ours.contains(&n.class) {
                why_replace.push(format!("a property gate can't read ({} instances, compared by its bytes)", n.class));
            }
        } else if n.class != ln.class {
            self.conflict(m, i, Some("ClassName"), "(none: added on both sides)".into(), n.class.clone(), ln.class.clone());
            return;
        }
        let mut ops: Vec<Value> = vec![];
        let mut written: Vec<(String, String)> = vec![];
        for k in keys(ours, i, live, l, b.map(|b| (base, b))) {
            let ours_live = same_key(ours, i, live, l, &k);
            let (ours_ch, live_ch) = match b {
                Some(b) => (!same_key(base, b, ours, i, &k), !same_key(base, b, live, l, &k)),
                None => (!ours_live, !ours_live),
            };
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
            self.conflict(
                m,
                i,
                None,
                String::new(),
                format!("{} (the unit's root itself can't be replaced per instance; `gate land --replace <unit>` lands the unit whole, with the person's yes)", why_replace.join(", ")),
                String::new(),
            );
            return;
        }
        let live_edits = match b {
            Some(b) => node_diff(base, b, live, l, &self.opaque_live),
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
    let mut m = Merge::default();
    let whole = |m: &mut Merge, text: String| {
        m.conflicts.push(Conflict { gid: String::new(), path: ours.path(0), prop: None, base: String::new(), ours: String::new(), live: String::new(), text })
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
        whole(&mut m, format!("{}: the unit's root isn't the same instance in main, the last land and the shared place (another GateId or class); `gate land --replace <unit>` lands it whole, with the person's yes", ours.path(0)));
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
        });
    }
    let lb = live.by_gid();
    let mut cx = Cx {
        base,
        ours,
        live,
        take,
        lgid: live.nodes.iter().map(|n| n.gid.clone().filter(|g| !dups.contains(g))).collect(),
        lof: lb.iter().map(|(g, i)| (g.to_string(), *i)).collect(),
        bb: base.by_gid(),
        ob: ours.by_gid(),
        opaque_ours: opaque_changed(base, ours),
        opaque_live: opaque_changed(base, live),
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
                let changed = node_diff(base, b, ours, i, &cx.opaque_ours);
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
    for (bi, bn) in base.nodes.iter().enumerate() {
        let g = gid(base, bi);
        if cx.ob.contains_key(g) || bn.parent.is_some_and(|p| !cx.ob.contains_key(gid(base, p))) {
            continue;
        }
        let Some(&l) = cx.lof.get(g) else { continue };
        // the live subtree as base left it? (instances kept in ours were moved out first)
        let mut edits = vec![];
        let mut stack = vec![l];
        while let Some(x) = stack.pop() {
            match cx.lgid[x].as_deref() {
                None => edits.push(format!("{}: added in the shared place", live.path(x))),
                Some(xg) if cx.ob.contains_key(xg) && x != l => continue,
                Some(xg) => match cx.bb.get(xg) {
                    None => edits.push(format!("{}: added in the shared place", live.path(x))),
                    Some(&xb) => edits.extend(node_diff(base, xb, live, x, &cx.opaque_live)),
                },
            }
            stack.extend(live.nodes[x].children.iter().copied());
        }
        if !edits.is_empty() && !take(g, "*") {
            let path = base.path(bi);
            let text = format!("{path} ({g}): deleted in main, changed in the shared place since the last land ({})", edits.join("; "));
            m.conflicts.push(Conflict { gid: g.into(), path, prop: None, base: "(as the last land left it)".into(), ours: "deleted".into(), live: format!("changed ({})", edits.join("; ")), text });
            continue;
        }
        m.removes.push(g.to_string());
        let ln = &live.nodes[l];
        deletes.push(json!({"op": "delete", "gid": g, "class": ln.class, "name": ln.name, "parent": cx.live_parent(l), "path": live.path(l)}));
    }
    m.ops = pairs;
    m.ops.extend(inserts);
    m.ops.extend(moves);
    m.ops.extend(replaces);
    m.ops.extend(sets);
    m.ops.extend(deletes);
    m
}

/// Values a land wrote that read back otherwise after the settle wait (someone else's write
/// won): `(gid, key, path, ours, now)`. `now` is the settled serialization.
pub fn read_back(ours: &Tree, now: &Tree, written: &[(String, String)]) -> Vec<(String, String, String, String, String)> {
    let (ob, nb) = (ours.by_gid(), now.by_gid());
    let mut out = vec![];
    for (g, k) in written {
        let Some(&i) = ob.get(g.as_str()) else { continue };
        match nb.get(g.as_str()) {
            Some(&j) if same_key(ours, i, now, j, k) => {}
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

    fn none(_: &str, _: &str) -> bool {
        false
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
}

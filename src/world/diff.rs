//! What changed between two versions of a unit, keyed by `GateId` (read-only, in words), and
//! the op plan that makes a copy's unit match a file (`gate world push`, design 5.3).
//!
//! Known types compare by value; an opaque chunk (a type gate doesn't decode) compares by its
//! bytes, and when it differs every instance of that class counts as changed on it (4.1).

use super::text::{change_words, enum_of};
use super::tree::{is_cache, same_value, same_value_settled, Node, Tree};
use super::value::{encode, settable};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// Properties an assembly op group writes together, with the joints disabled (W-S2 step 3).
pub const ASSEMBLY_PROPS: &[&str] = &["CFrame", "C0", "C1", "PivotOffset"];

fn gid_of(n: &Node) -> &str {
    n.gid.as_deref().unwrap_or("")
}

/// The changes from `old` to `new`, one JSON object each: `{kind, path, gid, prop?, text}` with
/// `kind` one of `added`, `removed`, `moved`, `prop`, `attr`, `tags`, `opaque`, `order`, `noId`.
/// The engine's own caches (`tree::CACHES`) are no change.
pub fn changes(old: &Tree, new: &Tree) -> Vec<Value> {
    let mut out = vec![];
    let (ob, nb) = (old.by_gid(), new.by_gid());
    let line = |kind: &str, path: String, gid: &str, prop: Option<&str>, text: String| json!({"kind": kind, "path": path, "gid": gid, "prop": prop, "text": text});
    for (i, n) in new.nodes.iter().enumerate() {
        let path = new.path(i);
        let Some(g) = n.gid.as_deref() else {
            out.push(line("noId", path.clone(), "", None, format!("{path} [{}]: new, without a GateId yet (pull gives it one)", n.class)));
            continue;
        };
        let Some(&oi) = ob.get(g) else {
            out.push(line("added", path.clone(), g, None, format!("{path} [{}]: added", n.class)));
            continue;
        };
        let o = &old.nodes[oi];
        let opath = old.path(oi);
        let (op, np) = (o.parent.map(|p| gid_of(&old.nodes[p]).to_string()), n.parent.map(|p| gid_of(&new.nodes[p]).to_string()));
        if op != np {
            out.push(line("moved", path.clone(), g, None, format!("{path}: moved from {}", old.path(o.parent.unwrap_or(0)))));
        }
        if o.class != n.class {
            out.push(line("prop", path.clone(), g, Some("ClassName"), format!("{path}: ClassName {} -> {}", o.class, n.class)));
        }
        if o.name != n.name {
            out.push(line("prop", path.clone(), g, Some("Name"), format!("{path}: renamed from {opath}")));
        }
        let keys: BTreeSet<&String> = o.props.keys().chain(n.props.keys()).filter(|k| !is_cache(k)).collect();
        for k in keys {
            let (a, b) = (o.props.get(k), n.props.get(k));
            if !same_value(a, old, b, new) {
                out.push(line("prop", path.clone(), g, Some(k), format!("{path}: {k} {}", change_words(a, b, old, new, &n.class, k))));
            }
        }
        let keys: BTreeSet<&String> = o.attrs.keys().chain(n.attrs.keys()).collect();
        for k in keys {
            let (a, b) = (o.attrs.get(k), n.attrs.get(k));
            if a != b {
                out.push(line("attr", path.clone(), g, Some(k), format!("{path}: @{k} {}", change_words(a, b, old, new, &n.class, k))));
            }
        }
        if o.tags != n.tags {
            out.push(line("tags", path.clone(), g, None, format!("{path}: tags [{}] -> [{}]", o.tags.join(", "), n.tags.join(", "))));
        }
        let kids = |t: &Tree, x: &Node, other: &HashMap<&str, usize>| x.children.iter().filter_map(|c| t.nodes[*c].gid.as_deref()).filter(|g| other.contains_key(g)).map(String::from).collect::<Vec<_>>();
        if kids(old, o, &nb) != kids(new, n, &ob) {
            out.push(line("order", path.clone(), g, None, format!("{path}: children in another order")));
        }
    }
    for (i, o) in old.nodes.iter().enumerate() {
        match o.gid.as_deref() {
            Some(g) if nb.contains_key(g) => {}
            Some(g) => out.push(line("removed", old.path(i), g, None, format!("{} [{}]: removed", old.path(i), o.class))),
            None => {}
        }
    }
    let ok: BTreeMap<(&str, &str), &str> = old.opaque.iter().map(|o| ((o.class.as_str(), o.prop.as_str()), o.sha.as_str())).collect();
    let nk: BTreeMap<(&str, &str), &str> = new.opaque.iter().map(|o| ((o.class.as_str(), o.prop.as_str()), o.sha.as_str())).collect();
    for k in ok.keys().chain(nk.keys()).filter(|k| !is_cache(k.1)).collect::<BTreeSet<_>>() {
        if ok.get(k) != nk.get(k) {
            out.push(line("opaque", String::new(), "", Some(k.1), format!("{}.{}: changed (a property gate can't read: compared by its bytes)", k.0, k.1)));
        }
    }
    out
}

/// The changes from `old` to `new` as short keys (`<GateId>.<property>`, `<GateId>.@<attribute>`,
/// `<GateId>.added`, `noId:<path>`, ...), an assembly CFrame Studio settled a hair away left out
/// ([`same_value_settled`]). An instance without a `GateId` goes by its path: a key when `old` and
/// `new` don't hold the same there ([`bare_changes`]). What a land's stamp and the world mirror
/// compare to tell a person's edit from a land's.
pub fn change_keys(old: &Tree, new: &Tree) -> BTreeSet<String> {
    let (old, new) = (old.pruned(), new.pruned());
    let (ob, nb) = (old.by_gid(), new.by_gid());
    changes(&old, &new)
        .iter()
        .filter_map(|c| {
            let (kind, gid) = (c["kind"].as_str()?, c["gid"].as_str()?);
            let prop = c["prop"].as_str();
            if let ("prop", Some(k), Some(&a), Some(&b)) = (kind, prop, ob.get(gid), nb.get(gid)) {
                if k != "ClassName" && k != "Name" && same_value_settled(k, old.nodes[a].props.get(k), &old, new.nodes[b].props.get(k), &new) {
                    return None;
                }
            }
            match (kind, prop) {
                ("noId", _) => None,
                ("attr", Some(k)) => Some(format!("{gid}.@{k}")),
                ("opaque", Some(_)) => Some(c["text"].as_str()?.split(':').next()?.to_string()),
                (_, Some(k)) => Some(format!("{gid}.{k}")),
                (kind, None) => Some(format!("{gid}.{kind}")),
            }
        })
        .chain(bare_changes(&old, &new).into_iter().map(|path| format!("noId:{path}")))
        .collect()
}

/// The paths where `old` and `new` don't hold the same instances without a `GateId`: one more or
/// less there, or one that changed (a settled CFrame and the engine's caches aside).
fn bare_changes(old: &Tree, new: &Tree) -> Vec<String> {
    let by_path = |t: &Tree| {
        let mut m: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        for i in t.without_gid() {
            m.entry(t.path(i)).or_default().push(i);
        }
        m
    };
    let same = |a: &Node, b: &Node| {
        let keys: BTreeSet<&String> = a.props.keys().chain(b.props.keys()).filter(|k| !is_cache(k)).collect();
        a.class == b.class && a.attrs == b.attrs && a.tags == b.tags && keys.iter().all(|k| same_value_settled(k, a.props.get(*k), old, b.props.get(*k), new))
    };
    let (was, mut now) = (by_path(old), by_path(new));
    let mut out: Vec<String> = vec![];
    for (path, list) in was {
        let mut left = now.remove(&path).unwrap_or_default();
        let found = list.iter().all(|&a| left.iter().position(|&b| same(&old.nodes[a], &new.nodes[b])).map(|k| left.remove(k)).is_some());
        if !found || !left.is_empty() {
            out.push(path);
        }
    }
    out.extend(now.into_keys());
    out
}

/// What `gate world push` sends the plugin for one unit already in the copy.
#[derive(Debug, Default, PartialEq)]
pub struct Plan {
    pub ops: Vec<Value>,
    /// Set when the plan is "replace the whole unit" instead (why).
    pub whole: Option<String>,
}

impl Plan {
    /// Whether the plugin needs ours' rbxm (inserts and replaces take instances from it).
    pub fn needs_blob(&self) -> bool {
        self.whole.is_some() || self.ops.iter().any(|o| matches!(o["op"].as_str(), Some("insert" | "replace")))
    }

    fn whole(why: impl Into<String>) -> Plan {
        Plan { ops: vec![], whole: Some(why.into()) }
    }
}

/// Ops that turn the unit `live` (the copy's serialization) into `ours` (the file), each with
/// what it expects to find (compare-and-swap). Equal hashes plan nothing. A difference ops
/// can't express (instances without ids, duplicate ids, the root itself, something moved into
/// a new instance) plans a whole-unit replace, which a copy can always take.
pub fn plan(live: &Tree, ours: &Tree) -> Plan {
    if live.hash == ours.hash {
        return Plan::default();
    }
    if !live.without_gid().is_empty() {
        return Plan::whole(format!("{} instance(s) in the copy have no GateId (added since the last pull)", live.without_gid().len()));
    }
    if !live.duplicate_gids().is_empty() || !ours.duplicate_gids().is_empty() || !ours.without_gid().is_empty() {
        return Plan::whole("duplicate or missing GateIds");
    }
    let (lb, ob) = (live.by_gid(), ours.by_gid());
    if live.nodes[0].gid != ours.nodes[0].gid || live.nodes[0].class != ours.nodes[0].class {
        return Plan::whole("the unit's root itself differs");
    }
    let mut inserts = vec![];
    let mut moves = vec![];
    let mut replaces = vec![];
    let mut sets = vec![];
    let mut deletes = vec![];
    // instances to replace whole: a property ops can't set differs
    let mut replace: BTreeSet<usize> = BTreeSet::new();
    let opaque_changed: HashSet<&str> = {
        let lk: HashMap<(&str, &str), &str> = live.opaque.iter().map(|o| ((o.class.as_str(), o.prop.as_str()), o.sha.as_str())).collect();
        let ok: HashMap<(&str, &str), &str> = ours.opaque.iter().map(|o| ((o.class.as_str(), o.prop.as_str()), o.sha.as_str())).collect();
        lk.keys().chain(ok.keys()).filter(|k| !is_cache(k.1) && lk.get(*k) != ok.get(*k)).map(|k| k.0).collect()
    };
    let is_new = |i: usize| !lb.contains_key(ours.nodes[i].gid.as_deref().unwrap_or(""));
    for (i, n) in ours.nodes.iter().enumerate() {
        let g = gid_of(n);
        if is_new(i) {
            let parent_new = n.parent.is_some_and(is_new);
            if !parent_new {
                inserts.push(json!({"op": "insert", "gid": g, "parent": gid_of(&ours.nodes[n.parent.unwrap_or(0)]), "class": n.class, "path": ours.path(i)}));
            }
            continue;
        }
        let li = lb[g];
        let l = &live.nodes[li];
        if n.parent.map(|p| gid_of(&ours.nodes[p])) != l.parent.map(|p| gid_of(&live.nodes[p])) {
            // a live instance moving into a new one: the insert would bring a second copy
            if n.parent.is_some_and(is_new) {
                return Plan::whole(format!("{} moved into an instance new in the file", ours.path(i)));
            }
            moves.push(json!({"op": "move", "gid": g, "parent": gid_of(&ours.nodes[n.parent.unwrap_or(0)]), "expect": gid_of(&live.nodes[l.parent.unwrap_or(0)]), "path": ours.path(i)}));
        }
        if l.class != n.class || opaque_changed.contains(n.class.as_str()) {
            replace.insert(i);
            continue;
        }
        let mut ops = vec![];
        let mut can = true;
        if l.name != n.name {
            ops.push(json!({"op": "set", "gid": g, "prop": "Name", "value": {"t": "str", "v": n.name}, "expect": {"t": "str", "v": l.name}}));
        }
        let keys: BTreeSet<&String> = l.props.keys().chain(n.props.keys()).filter(|k| !is_cache(k)).collect();
        for k in keys {
            let (lv, ov) = (l.props.get(k), n.props.get(k));
            if same_value(lv, live, ov, ours) {
                continue;
            }
            let Some(e) = settable(&n.class, k) else {
                can = false;
                break;
            };
            let e = e.or_else(|| enum_of(&n.class, k));
            let Some(value) = ov.and_then(|v| encode(v, ours, e)) else {
                can = false;
                break;
            };
            let expect = match lv {
                Some(lv) => match encode(lv, live, e) {
                    Some(x) => x,
                    None => {
                        can = false;
                        break;
                    }
                },
                None => json!({"t": "any"}),
            };
            ops.push(json!({"op": "set", "gid": g, "prop": k, "value": value, "expect": expect}));
        }
        if can {
            let keys: BTreeSet<&String> = l.attrs.keys().chain(n.attrs.keys()).collect();
            for k in keys {
                let (lv, ov) = (l.attrs.get(k), n.attrs.get(k));
                if lv == ov {
                    continue;
                }
                let enc = |v: Option<&rbx_dom_weak::types::Variant>, t: &Tree| match v {
                    None => Some(Value::Null),
                    Some(v) => encode(v, t, None),
                };
                match (enc(ov, ours), enc(lv, live)) {
                    (Some(value), Some(expect)) => ops.push(json!({"op": "attr", "gid": g, "name": k, "value": value, "expect": expect})),
                    _ => {
                        can = false;
                        break;
                    }
                }
            }
        }
        if can && l.tags != n.tags {
            ops.push(json!({"op": "tags", "gid": g, "value": n.tags, "expect": l.tags}));
        }
        if can {
            sets.extend(ops);
        } else {
            replace.insert(i);
        }
    }
    if replace.contains(&0) {
        return Plan::whole(format!("the root {} has a property ops can't set", ours.path(0)));
    }
    for i in &replace {
        replaces.push(json!({"op": "replace", "gid": gid_of(&ours.nodes[*i]), "class": ours.nodes[*i].class, "path": ours.path(*i)}));
    }
    for (i, l) in live.nodes.iter().enumerate() {
        let g = gid_of(l);
        if ob.contains_key(g) {
            continue;
        }
        if l.parent.is_some_and(|p| !ob.contains_key(gid_of(&live.nodes[p]))) {
            continue; // goes with its deleted parent
        }
        deletes.push(json!({"op": "delete", "gid": g, "class": l.class, "name": l.name, "parent": gid_of(&live.nodes[l.parent.unwrap_or(0)]), "path": live.path(i)}));
    }
    let mut ops = inserts;
    ops.extend(moves);
    ops.extend(replaces);
    ops.extend(sets);
    ops.extend(deletes);
    Plan { ops, whole: None }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> Tree {
        Tree::read(&std::fs::read(format!("{}/tests/fixtures/world/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()).unwrap()
    }

    #[test]
    fn equal_units_plan_nothing_and_a_unit_without_ids_plans_whole() {
        let a = fixture("s18_base.rbxm");
        assert_eq!(plan(&a, &a), Plan::default());
        assert!(changes(&a, &a).is_empty());
        let b2 = fixture("b2.rbxm");
        assert!(plan(&b2, &a).whole.as_deref().unwrap().contains("no GateId"));
    }
}

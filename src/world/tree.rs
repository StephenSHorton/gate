//! A unit's rbxm read for diffing: one node per instance, keyed by `GateId`.
//!
//! Values come from `rbx_binary`'s decoded tree (canonical property names, `Attributes` and
//! `Tags` decoded). `rbx_binary` silently skips property types it doesn't know (S2: `0x23`) and
//! properties its database says don't serialize, and a property the diff can't see is one whose
//! edit a push or land would overwrite unseen. So every `PROP` chunk of the file is accounted
//! for: either some instance of its class carries the property (under its serialized or
//! canonical name), or the chunk is kept in `opaque` and compared by its bytes (design 4.1).

use super::rbxm::{self, PropChunk};
use super::{GATE_ID, GATE_UNIT};
use rbx_dom_weak::types::{Ref, Variant};
use rbx_reflection::{PropertyKind, PropertySerialization, ReflectionDatabase};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// One instance of a unit.
#[derive(Clone, Debug)]
pub struct Node {
    /// Its `GateId` attribute (None: it has none yet).
    pub gid: Option<String>,
    pub name: String,
    pub class: String,
    pub parent: Option<usize>,
    pub children: Vec<usize>,
    /// Every decoded property but `Name`, `Attributes` and `Tags`, by canonical name.
    pub props: BTreeMap<String, Variant>,
    /// Attributes, without `GateId`.
    pub attrs: BTreeMap<String, Variant>,
    /// Tags, sorted.
    pub tags: Vec<String>,
}

/// A `PROP` chunk no decoded property accounts for: compared by its bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Opaque {
    pub class: String,
    pub prop: String,
    pub ty: u8,
    pub sha: String,
}

/// A unit file read for diffing. `nodes[0]` is the root; nodes are in depth-first order, each
/// parent before its children, children in the file's (Studio's `GetChildren()`) order.
#[derive(Clone, Debug)]
pub struct Tree {
    pub nodes: Vec<Node>,
    pub opaque: Vec<Opaque>,
    /// The unit hash (`rbxm` module doc).
    pub hash: String,
    pub bytes: usize,
    refs: HashMap<Ref, usize>,
}

pub fn db() -> &'static ReflectionDatabase<'static> {
    rbx_reflection_database::get().expect("the built-in reflection database loads")
}

/// The canonical names a serialized property name `prop` of `class` may be decoded under.
pub fn canonical_names(class: &str, prop: &str) -> Vec<String> {
    let mut out = vec![prop.to_string()];
    let d = db();
    let Some(c) = d.classes.get(class) else { return out };
    for cls in d.superclasses_iter(c) {
        if let Some(p) = cls.properties.get(prop) {
            if let PropertyKind::Alias { alias_for } = &p.kind {
                out.push(alias_for.to_string());
            }
        }
        for p in cls.properties.values() {
            if let PropertyKind::Canonical { serialization } = &p.kind {
                match serialization {
                    PropertySerialization::SerializesAs(s) if *s == prop => out.push(p.name.to_string()),
                    PropertySerialization::Migrate(m) if p.name == prop => out.extend(m.new_property_names().iter().map(|n| n.to_string())),
                    _ => {}
                }
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

impl Tree {
    /// Reads a unit file: exactly one top-level instance.
    pub fn read(b: &[u8]) -> Result<Tree, String> {
        let chunks = rbxm::read(b)?;
        let hash = chunks.hash();
        let prop_chunks = chunks.props()?;
        let dom = rbx_binary::from_reader(b).map_err(|e| format!("the rbxm didn't decode: {e}"))?;
        let tops = dom.root().children().to_vec();
        if tops.len() != 1 {
            return Err(format!("a unit file holds exactly one instance at the top (its root); this one holds {}", tops.len()));
        }
        let mut nodes: Vec<Node> = vec![];
        let mut refs = HashMap::new();
        let mut keys: HashMap<String, BTreeSet<String>> = HashMap::new();
        // depth-first, parents before children, children in order
        let mut stack: Vec<(Ref, Option<usize>)> = vec![(tops[0], None)];
        while let Some((r, parent)) = stack.pop() {
            let inst = dom.get_by_ref(r).ok_or("the rbxm names an instance it doesn't hold")?;
            let i = nodes.len();
            refs.insert(r, i);
            let class = inst.class.to_string();
            let k = keys.entry(class.clone()).or_default();
            let mut node = Node { gid: None, name: inst.name.clone(), class, parent, children: vec![], props: BTreeMap::new(), attrs: BTreeMap::new(), tags: vec![] };
            for (key, v) in &inst.properties {
                k.insert(key.to_string());
                match (key.as_str(), v) {
                    ("Attributes", Variant::Attributes(a)) => {
                        for (name, value) in a.iter() {
                            if name == GATE_ID {
                                node.gid = match value {
                                    Variant::String(s) => Some(s.clone()),
                                    Variant::BinaryString(s) => Some(String::from_utf8_lossy(s.as_ref()).into_owned()),
                                    _ => None,
                                };
                            } else {
                                node.attrs.insert(name.clone(), value.clone());
                            }
                        }
                    }
                    ("Tags", Variant::Tags(t)) => {
                        node.tags = t.iter().map(String::from).collect();
                        node.tags.sort();
                    }
                    _ => {
                        node.props.insert(key.to_string(), v.clone());
                    }
                }
            }
            if let Some(p) = parent {
                nodes[p].children.push(i);
            }
            nodes.push(node);
            for c in inst.children().iter().rev() {
                stack.push((*c, Some(i)));
            }
        }
        let opaque = prop_chunks
            .into_iter()
            .filter(|PropChunk { class, prop, .. }| {
                if prop == "Name" {
                    return false;
                }
                let have = keys.get(class);
                !canonical_names(class, prop).iter().any(|n| have.is_some_and(|k| k.contains(n)))
            })
            .map(|c| Opaque { class: c.class, prop: c.prop, ty: c.ty, sha: c.sha })
            .collect();
        Ok(Tree { nodes, opaque, hash, bytes: b.len(), refs })
    }

    /// The node a decoded `Ref` value points at, if it is in this unit.
    pub fn node_of_ref(&self, r: &Ref) -> Option<usize> {
        self.refs.get(r).copied()
    }

    /// What a reference points at, comparable across trees: the target's `GateId` (its path
    /// when it has none), `""` for nil, `None` outside the unit.
    pub fn ref_key(&self, r: &Ref) -> Option<String> {
        if r.is_none() {
            return Some(String::new());
        }
        let i = self.node_of_ref(r)?;
        Some(self.nodes[i].gid.clone().unwrap_or_else(|| format!("path:{}", self.path(i))))
    }

    /// `GateId` -> node, for ids held by exactly one node.
    pub fn by_gid(&self) -> HashMap<&str, usize> {
        let mut count: HashMap<&str, usize> = HashMap::new();
        for n in &self.nodes {
            if let Some(g) = &n.gid {
                *count.entry(g).or_default() += 1;
            }
        }
        self.nodes.iter().enumerate().filter_map(|(i, n)| n.gid.as_deref().filter(|g| count[g] == 1).map(|g| (g, i))).collect()
    }

    /// Ids held by more than one node.
    pub fn duplicate_gids(&self) -> Vec<String> {
        let mut count: BTreeMap<&str, usize> = BTreeMap::new();
        for n in &self.nodes {
            if let Some(g) = &n.gid {
                *count.entry(g).or_default() += 1;
            }
        }
        count.into_iter().filter(|(_, c)| *c > 1).map(|(g, _)| g.to_string()).collect()
    }

    /// Nodes without a `GateId`.
    pub fn without_gid(&self) -> Vec<usize> {
        (0..self.nodes.len()).filter(|i| self.nodes[*i].gid.is_none()).collect()
    }

    /// `Root.Child.Grandchild` (names from the root down).
    pub fn path(&self, i: usize) -> String {
        let mut parts = vec![];
        let mut at = Some(i);
        while let Some(n) = at {
            parts.push(self.nodes[n].name.as_str());
            at = self.nodes[n].parent;
        }
        parts.reverse();
        parts.join(".")
    }

    /// The root's `GateUnit` attribute.
    pub fn unit_id(&self) -> Option<String> {
        match self.nodes.first()?.attrs.get(GATE_UNIT)? {
            Variant::String(s) => Some(s.clone()),
            Variant::BinaryString(b) => std::str::from_utf8(b.as_ref()).ok().map(String::from),
            _ => None,
        }
    }
}

/// Whether two values (of `ta` and `tb`) are the same: exactly, references by their target.
pub fn same_value(a: Option<&Variant>, ta: &Tree, b: Option<&Variant>, tb: &Tree) -> bool {
    match (a, b) {
        (Some(Variant::Ref(x)), Some(Variant::Ref(y))) => ta.ref_key(x) == tb.ref_key(y),
        // the cached face is the engine's (filled in when the font loads), not an edit
        (Some(Variant::Font(x)), Some(Variant::Font(y))) => (&x.family, x.weight, x.style) == (&y.family, y.weight, y.style),
        _ => a == b,
    }
}

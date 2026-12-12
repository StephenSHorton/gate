//! Ids given out at pull (design 3.2): the copy's plugin reports a unit's instances, serve
//! answers which `GateId` each one gets, and the plugin sets them before serializing.
//!
//! - **Duplicates** (`Clone()`, Ctrl+D, copy-paste copy attributes): of the instances holding
//!   one id, the one whose parent's id and `Name` match base's record of that id keeps it; the
//!   rest count as new. When that leaves more than one candidate, those instances are refused
//!   by path (the pull of that unit fails); when it leaves none, they all count as new.
//! - **Inheritance by ordinal** (W-S1 step 8): an instance without an id takes, under the same
//!   parent id, the id of base's k-th child with its `Name` + `ClassName` when it is the k-th
//!   such child itself, unless something in the unit already holds that id; else a fresh one.
//!   Parents go first, so a rebuilt subtree inherits all the way down (54 of 54 in W0, where
//!   "exactly one match" inherited 1).

use super::tree::Tree;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

/// One instance as the plugin reports it, in depth-first order (root first, each parent before
/// its children, children in `GetChildren()` order). `parent` is an index into the list, -1 for
/// the root.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ScanNode {
    pub name: String,
    pub class: String,
    #[serde(default)]
    pub gid: Option<String>,
    pub parent: i64,
}

/// One instance of base (the unit's file before this pull).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct BaseNode {
    pub gid: String,
    #[serde(default)]
    pub parent: Option<String>,
    pub name: String,
    pub class: String,
}

/// What a pull sets: `(index, id)` for every instance whose id changes (stripped duplicates
/// included), and `(index, why)` for instances refused.
#[derive(Clone, Debug, Default, Serialize, PartialEq)]
pub struct Assignment {
    pub set: Vec<(usize, String)>,
    pub refused: Vec<(usize, String)>,
}

/// Base's instances that have an id, in file order.
pub fn base_nodes(tree: &Tree) -> Vec<BaseNode> {
    tree.nodes
        .iter()
        .filter(|n| !n.derived)
        .filter_map(|n| {
            Some(BaseNode { gid: n.gid.clone()?, parent: n.parent.and_then(|p| tree.nodes[p].gid.clone()), name: n.name.clone(), class: n.class.clone() })
        })
        .collect()
}

/// A fresh 12-character id (`0-9a-z`).
pub fn fresh_id() -> String {
    const ABC: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut bytes = [0u8; 12];
    getrandom::getrandom(&mut bytes).expect("the OS gives random bytes");
    bytes.iter().map(|b| ABC[(*b as usize) % ABC.len()] as char).collect()
}

/// Duplicate ids, resolved from the root down: a holder is a candidate for its id when its
/// `Name` and its parent's id *after resolution* match base's record (so the children of a
/// duplicated subtree whose root lost the id don't count as the original's).
struct Dups<'a> {
    scan: &'a [ScanNode],
    base: &'a HashMap<&'a str, &'a BaseNode>,
    holders: HashMap<&'a str, Vec<usize>>,
    /// Per id: None while being decided (a copy pasted inside itself), then its candidates.
    decided: HashMap<&'a str, Option<Vec<usize>>>,
}

impl<'a> Dups<'a> {
    fn candidates(&mut self, g: &'a str) -> Vec<usize> {
        if let Some(c) = self.decided.get(g) {
            return c.clone().unwrap_or_default();
        }
        self.decided.insert(g, None);
        let mut out = vec![];
        if let Some(b) = self.base.get(g).copied() {
            for i in self.holders[g].clone() {
                if self.scan[i].name != b.name {
                    continue;
                }
                let parent = usize::try_from(self.scan[i].parent).ok().filter(|p| *p < i);
                if parent.and_then(|p| self.effective(p)).as_deref() == b.parent.as_deref() {
                    out.push(i);
                }
            }
        }
        self.decided.insert(g, Some(out.clone()));
        out
    }

    /// The id instance `i` holds after duplicates are resolved (a refused one keeps its own).
    fn effective(&mut self, i: usize) -> Option<String> {
        let g: &'a str = self.scan[i].gid.as_deref().filter(|g| !g.is_empty())?;
        if !self.holders.contains_key(g) {
            return Some(g.to_string());
        }
        if self.decided.get(g).is_some_and(Option::is_none) {
            return None;
        }
        self.candidates(g).contains(&i).then(|| g.to_string())
    }
}

/// Every instance holding a `GateId` another instance of the unit holds too, with why: what a
/// pull from the shared place refuses (a land refuses them too; only a copy's pull resolves
/// them). Derived subtrees aren't in `scan`. Empty when every id is held once.
pub fn duplicates(scan: &[ScanNode]) -> Vec<(usize, String)> {
    let mut holders: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, n) in scan.iter().enumerate() {
        if let Some(g) = n.gid.as_deref().filter(|g| !g.is_empty()) {
            holders.entry(g).or_default().push(i);
        }
    }
    let mut out: Vec<(usize, String)> = holders
        .into_iter()
        .filter(|(_, l)| l.len() > 1)
        .flat_map(|(g, l)| {
            let n = l.len();
            l.into_iter().map(move |i| (i, format!("holds GateId {g} like {} other instance(s) in the shared place (duplicated with Ctrl+D or copy-paste?); nothing of the unit was written or pulled: ask the person to delete the copy or clear its GateId attribute, then pull again", n - 1)))
        })
        .collect();
    out.sort_by_key(|r| r.0);
    out
}

/// Ids for a pull (see the module doc). `fresh` makes new ids (tests pass a counter).
pub fn assign(scan: &[ScanNode], base: &[BaseNode], fresh: &mut dyn FnMut() -> String) -> Assignment {
    let parent = |i: usize| usize::try_from(scan[i].parent).ok().filter(|p| *p < i);
    let base_by_gid: HashMap<&str, &BaseNode> = base.iter().map(|b| (b.gid.as_str(), b)).collect();
    // base's children per parent id, per (Name, ClassName), in order; the root under None
    let mut base_kids: HashMap<(Option<&str>, &str, &str), Vec<&str>> = HashMap::new();
    for b in base {
        base_kids.entry((b.parent.as_deref(), b.name.as_str(), b.class.as_str())).or_default().push(&b.gid);
    }
    let mut out = Assignment::default();
    // 1. duplicates
    let mut holders: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, n) in scan.iter().enumerate() {
        if let Some(g) = n.gid.as_deref().filter(|g| !g.is_empty()) {
            holders.entry(g).or_default().push(i);
        }
    }
    let mut keep: Vec<Option<String>> = scan.iter().map(|n| n.gid.clone().filter(|g| !g.is_empty())).collect();
    let mut refused: HashSet<usize> = HashSet::new();
    let mut dups = Dups { scan, base: &base_by_gid, holders: holders.into_iter().filter(|(_, l)| l.len() > 1).collect(), decided: HashMap::new() };
    let mut groups: Vec<&str> = dups.holders.keys().copied().collect();
    groups.sort_unstable();
    for g in groups {
        let candidates = dups.candidates(g);
        let list = dups.holders[g].clone();
        for i in &list {
            keep[*i] = None;
        }
        match candidates.as_slice() {
            [one] => keep[*one] = Some(g.to_string()),
            [] => {}
            many => {
                for i in many {
                    refused.insert(*i);
                    out.refused.push((*i, format!("holds GateId {g} like {} other instance(s) that also match its parent and name (duplicated with Ctrl+D or copy-paste?); rename or delete the copies, then pull again", many.len() - 1)));
                }
            }
        }
    }
    out.refused.sort_by_key(|r| r.0);
    // 2. inheritance and fresh ids, parents first
    // refused instances keep their id for now: nobody else may inherit it
    let mut held: HashSet<String> = keep.iter().flatten().cloned().chain(refused.iter().filter_map(|i| scan[*i].gid.clone())).collect();
    let mut final_gid: Vec<Option<String>> = vec![None; scan.len()];
    for i in 0..scan.len() {
        if refused.contains(&i) {
            final_gid[i] = scan[i].gid.clone();
            continue;
        }
        let gid = match keep[i].clone() {
            Some(g) => g,
            None => {
                let p = parent(i);
                let p_gid = p.and_then(|p| final_gid[p].as_deref());
                // the k-th child of the parent with this Name + ClassName
                let k = (0..i).filter(|j| parent(*j) == p && scan[*j].name == scan[i].name && scan[*j].class == scan[i].class).count();
                let inherited = if p.is_some() && p_gid.is_none() {
                    None
                } else {
                    base_kids.get(&(p_gid, scan[i].name.as_str(), scan[i].class.as_str())).and_then(|l| l.get(k)).filter(|g| !held.contains(**g)).map(|g| g.to_string())
                };
                let g = inherited.unwrap_or_else(|| loop {
                    let g = fresh();
                    if !held.contains(&g) && !base_by_gid.contains_key(g.as_str()) {
                        break g;
                    }
                });
                held.insert(g.clone());
                g
            }
        };
        if scan[i].gid.as_deref() != Some(gid.as_str()) {
            out.set.push((i, gid.clone()));
        }
        final_gid[i] = Some(gid);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(name: &str, class: &str, gid: Option<&str>, parent: i64) -> ScanNode {
        ScanNode { name: name.into(), class: class.into(), gid: gid.map(String::from), parent }
    }
    fn b(gid: &str, parent: Option<&str>, name: &str, class: &str) -> BaseNode {
        BaseNode { gid: gid.into(), parent: parent.map(String::from), name: name.into(), class: class.into() }
    }

    #[test]
    fn duplicates_lists_every_holder_of_a_shared_id() {
        let scan = [n("M", "Model", Some("m"), -1), n("P", "Part", Some("p"), 0), n("P", "Part", Some("p"), 0), n("Q", "Part", None, 0)];
        let d = duplicates(&scan);
        assert_eq!(d.iter().map(|x| x.0).collect::<Vec<_>>(), [1, 2]);
        assert!(d[0].1.contains("GateId p") && d[0].1.contains("1 other"), "{d:?}");
        assert!(duplicates(&scan[..2]).is_empty());
    }
    fn counter() -> impl FnMut() -> String {
        let mut k = 0;
        move || {
            k += 1;
            format!("new{k}")
        }
    }

    #[test]
    fn a_rebuilt_model_inherits_every_id_by_ordinal() {
        // base: Model m with P, P, Q and P's child W; a builder script rebuilt it: no ids left
        let base = vec![b("m", None, "M", "Model"), b("p1", Some("m"), "P", "Part"), b("w", Some("p1"), "W", "Weld"), b("p2", Some("m"), "P", "Part"), b("q", Some("m"), "Q", "Part")];
        let scan = vec![n("M", "Model", None, -1), n("P", "Part", None, 0), n("W", "Weld", None, 1), n("P", "Part", None, 0), n("Q", "Part", None, 0)];
        let a = assign(&scan, &base, &mut counter());
        assert_eq!(a.set, vec![(0, "m".into()), (1, "p1".into()), (2, "w".into()), (3, "p2".into()), (4, "q".into())]);
        assert!(a.refused.is_empty());
    }

    #[test]
    fn new_instances_get_fresh_ids_and_held_ids_are_not_taken_twice() {
        let base = vec![b("m", None, "M", "Model"), b("p1", Some("m"), "P", "Part")];
        // p1 still holds its id; a second P is new; it would inherit nothing (base has one P)
        let scan = vec![n("M", "Model", Some("m"), -1), n("P", "Part", None, 0), n("P", "Part", Some("p1"), 0)];
        let a = assign(&scan, &base, &mut counter());
        assert_eq!(a.set, vec![(1, "new1".into())]);
    }

    #[test]
    fn a_duplicate_keeps_the_id_where_parent_and_name_match_base() {
        let base = vec![b("m", None, "M", "Model"), b("f", Some("m"), "F", "Folder"), b("p", Some("m"), "P", "Part")];
        // P was copied into folder F: the copy's parent doesn't match base's record
        let scan = vec![n("M", "Model", Some("m"), -1), n("F", "Folder", Some("f"), 0), n("P", "Part", Some("p"), 1), n("P", "Part", Some("p"), 0)];
        let a = assign(&scan, &base, &mut counter());
        assert_eq!(a.set, vec![(2, "new1".into())]);
        assert!(a.refused.is_empty());
        // Ctrl+D beside it: same parent, same name: both refused
        let scan = vec![n("M", "Model", Some("m"), -1), n("P", "Part", Some("p"), 0), n("P", "Part", Some("p"), 0)];
        let a = assign(&scan, &base, &mut counter());
        assert_eq!(a.refused.iter().map(|r| r.0).collect::<Vec<_>>(), vec![1, 2]);
        assert!(a.refused[0].1.contains("Ctrl+D"));
    }

    #[test]
    fn a_duplicated_model_renamed_as_told_keeps_the_original_subtree() {
        // Model M (with child P) was Ctrl+D'd under the root R, and the copy renamed to M2 as the
        // refusal says: the copy's subtree counts as new, the original keeps every id
        let base = vec![b("r", None, "R", "Model"), b("m", Some("r"), "M", "Model"), b("p", Some("m"), "P", "Part")];
        let scan = vec![n("R", "Model", Some("r"), -1), n("M", "Model", Some("m"), 0), n("P", "Part", Some("p"), 1), n("M2", "Model", Some("m"), 0), n("P", "Part", Some("p"), 3)];
        let a = assign(&scan, &base, &mut counter());
        assert!(a.refused.is_empty(), "{a:?}");
        assert_eq!(a.set, vec![(3, "new1".into()), (4, "new2".into())]);
        // not renamed: both models refused, and their children with them (rename, pull again)
        let scan = vec![n("R", "Model", Some("r"), -1), n("M", "Model", Some("m"), 0), n("P", "Part", Some("p"), 1), n("M", "Model", Some("m"), 0), n("P", "Part", Some("p"), 3)];
        let a = assign(&scan, &base, &mut counter());
        assert_eq!(a.refused.iter().map(|r| r.0).collect::<Vec<_>>(), vec![1, 2, 3, 4]);
        // a copy pasted inside itself: the outer one keeps the id
        let scan = vec![n("R", "Model", Some("r"), -1), n("M", "Model", Some("m"), 0), n("P", "Part", Some("p"), 1), n("M", "Model", Some("m"), 1), n("P", "Part", Some("p"), 3)];
        let a = assign(&scan, &base, &mut counter());
        assert!(a.refused.is_empty(), "{a:?}");
        assert_eq!(a.set, vec![(3, "new1".into()), (4, "new2".into())]);
    }

    #[test]
    fn a_refused_id_is_not_handed_to_a_sibling_by_ordinal() {
        let base = vec![b("m", None, "M", "Model"), b("p", Some("m"), "P", "Part")];
        let scan = vec![n("M", "Model", Some("m"), -1), n("P", "Part", None, 0), n("P", "Part", Some("p"), 0), n("P", "Part", Some("p"), 0)];
        let a = assign(&scan, &base, &mut counter());
        assert_eq!(a.refused.iter().map(|r| r.0).collect::<Vec<_>>(), vec![2, 3]);
        assert_eq!(a.set, vec![(1, "new1".into())]);
    }

    #[test]
    fn a_first_pull_gives_every_instance_a_fresh_id() {
        let scan = vec![n("M", "Model", None, -1), n("P", "Part", None, 0)];
        let a = assign(&scan, &[], &mut counter());
        assert_eq!(a.set, vec![(0, "new1".into()), (1, "new2".into())]);
        let id = fresh_id();
        assert_eq!(id.len(), 12);
        assert!(id.bytes().all(|c| c.is_ascii_digit() || c.is_ascii_lowercase()));
    }
}

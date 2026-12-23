//! Studio attaching an accessory by itself. An `Accessory` written into a model that has a
//! `Humanoid` is attached by the engine after the write (live 2026-12-18, a starter character's
//! hair on insert): the `Handle` moves so its attachment sits on the body part's attachment of the
//! same name, and the joint under the `Handle` (`AccessoryRigidConstraint`, or the older
//! `AccessoryWeld`) is made or re-pointed, a fresh one without a `GateId`. A land's read-back must
//! not call that a person's edit. Only those values are forgiven, and only where the read-back
//! shows the attachment really holds; anything else on the same model still compares exactly.

use super::tree::Tree;
use rbx_dom_weak::types::{CFrame, Matrix3, Variant, Vector3};
use std::collections::BTreeSet;

/// Classes an accessory's `Handle` sits under (`Hat` is an `Accoutrement`).
const ACCESSORIES: &[&str] = &["Accessory", "Accoutrement", "Hat"];

/// The joints Studio makes under a `Handle` when it attaches one: `(class, name, the join
/// properties it sets)`.
const JOINTS: &[(&str, &str, &[&str])] = &[("RigidConstraint", "AccessoryRigidConstraint", &["Attachment0", "Attachment1"]), ("Weld", "AccessoryWeld", &["Part0", "Part1", "C0", "C1"])];

/// How far the attached `Handle`'s attachment may sit from the body's and still be Studio's
/// attach: studs, and per rotation-matrix entry (the engine composes two CFrames in f32).
const ATTACH_POSITION: f32 = 1e-3;
const ATTACH_ROTATION: f32 = 1e-4;

/// What Studio's attach changed between `now` (serialized right after the write) and `after`
/// (read back after the settle wait): `GateId`s of `Handle`s whose `CFrame` it set, and of joints
/// whose join properties it set.
#[derive(Debug, Default, PartialEq)]
pub struct Attached {
    pub handles: BTreeSet<String>,
    pub joints: BTreeSet<String>,
}

impl Attached {
    /// Whether a value gate wrote (`gid`, `prop`) that reads otherwise is Studio's attach.
    pub fn forgives(&self, gid: &str, prop: &str) -> bool {
        (prop == "CFrame" && self.handles.contains(gid)) || (self.joints.contains(gid) && JOINTS.iter().any(|(_, _, keys)| keys.contains(&prop)))
    }
}

/// `now` against `after` as [`Tree::same_content_settled`], Studio's attach of an accessory
/// (see the module doc) being no difference.
pub fn same_but_attached(now: &Tree, after: &Tree) -> bool {
    now.same_content_settled(after) || normalized(now, after).is_some_and(|(n, a, _)| n.same_content_settled(&a))
}

/// The mirror also ignores the order Studio reopened siblings in, even during an attach.
pub(super) fn same_but_attached_any_order(old: &Tree, live: &Tree) -> bool {
    old.same_content_any_order(live) || normalized(old, live).is_some_and(|(a, b, _)| a.same_content_any_order(&b))
}

/// What Studio's attach changed (empty when it attached nothing).
pub fn attached(now: &Tree, after: &Tree) -> Attached {
    normalized(now, after).map(|(_, _, x)| x).unwrap_or_default()
}

/// `now` and `after` with what Studio's attach set made alike: the `Handle`'s `CFrame` taken from
/// `after`, a joint both hold without its join properties, a joint Studio made fresh (no
/// `GateId`) left out, and with it one it replaced. None when no accessory was attached.
pub(super) fn normalized(now: &Tree, after: &Tree) -> Option<(Tree, Tree, Attached)> {
    // Most differing units have no accessory. Avoid cloning both trees for those.
    if !after.nodes.iter().any(|node| node.name == "Handle") {
        return None;
    }
    let (nb, ab) = (now.by_gid(), after.by_gid());
    let (mut n, mut a) = (now.clone(), after.clone());
    let mut out = Attached::default();
    for h in (0..after.nodes.len()).filter(|&h| is_handle(after, h)) {
        let Some(g) = after.nodes[h].gid.as_deref() else { continue };
        let Some(&nh) = nb.get(g) else { continue };
        if !is_handle(now, nh) {
            continue;
        }
        let made: Vec<usize> = after.nodes[h].children.iter().copied().filter(|&j| attach_joint(after, j).is_some() && holds(after, h, j)).collect();
        if made.is_empty() {
            continue;
        }
        let Some(Variant::CFrame(cf)) = after.nodes[h].props.get("CFrame") else { continue };
        n.nodes[nh].props.insert("CFrame".into(), Variant::CFrame(*cf));
        out.handles.insert(g.to_string());
        let mut paired = BTreeSet::new();
        let mut fresh = false;
        for j in made {
            let keys = attach_joint(after, j).unwrap();
            match after.nodes[j].gid.as_deref() {
                // one gate wrote (main's file holds it): Studio re-pointed it
                Some(jg) => {
                    let Some(&nj) = nb.get(jg).filter(|&&nj| now.nodes[nj].parent == Some(nh)) else { continue };
                    for k in keys {
                        n.nodes[nj].props.remove(*k);
                        a.nodes[j].props.remove(*k);
                    }
                    paired.insert(jg.to_string());
                    out.joints.insert(jg.to_string());
                }
                None => {
                    leave_out(&mut a, j);
                    fresh = true;
                }
            }
        }
        // a fresh joint takes the place of the one gate wrote, if Studio dropped that
        if fresh {
            for &nj in &now.nodes[nh].children {
                let gone = now.nodes[nj].gid.as_deref().is_none_or(|jg| !paired.contains(jg) && !ab.contains_key(jg));
                if attach_joint(now, nj).is_some() && gone {
                    leave_out(&mut n, nj);
                }
            }
        }
    }
    (!out.handles.is_empty()).then_some((n, a, out))
}

/// Whether node `h` is an accessory's `Handle` on a model with a `Humanoid`: a part named
/// `Handle` directly under an accessory whose parent holds a `Humanoid`.
fn is_handle(t: &Tree, h: usize) -> bool {
    let node = &t.nodes[h];
    if node.derived || node.name != "Handle" || !matches!(node.props.get("CFrame"), Some(Variant::CFrame(_))) {
        return false;
    }
    let Some(acc) = node.parent.filter(|&p| ACCESSORIES.contains(&t.nodes[p].class.as_str())) else { return false };
    t.nodes[acc].parent.is_some_and(|m| t.nodes[m].children.iter().any(|&c| t.nodes[c].class == "Humanoid"))
}

/// The join properties of node `j` if it is a joint Studio makes when it attaches an accessory.
fn attach_joint(t: &Tree, j: usize) -> Option<&'static [&'static str]> {
    let node = &t.nodes[j];
    JOINTS.iter().find(|(class, name, _)| node.class == *class && node.name == *name).map(|(_, _, keys)| *keys)
}

/// Whether joint `j` under `Handle` `h` attaches it as Studio does: it joins the `Handle` to a
/// part of the unit, through an attachment of the `Handle` and the part's attachment of the same
/// name, and the `Handle` sits where those attachments meet.
fn holds(t: &Tree, h: usize, j: usize) -> bool {
    let node = &t.nodes[j];
    let target = |k: &str| match node.props.get(k) {
        Some(Variant::Ref(r)) => t.node_of_ref(r),
        _ => None,
    };
    let cframe = |i: usize| match t.nodes[i].props.get("CFrame") {
        Some(Variant::CFrame(c)) => Some(*c),
        _ => None,
    };
    let Some(hc) = cframe(h) else { return false };
    // (handle attachment, body attachment, body part)
    let pair = |ha: usize, ba: usize| -> Option<(usize, usize, usize)> {
        let p = t.nodes[ba].parent?;
        (t.nodes[ha].class == "Attachment" && t.nodes[ba].class == "Attachment" && t.nodes[ha].parent == Some(h) && p != h && t.nodes[ha].name == t.nodes[ba].name).then_some((ha, ba, p))
    };
    if node.class == "RigidConstraint" {
        let (Some(a0), Some(a1)) = (target("Attachment0"), target("Attachment1")) else { return false };
        let Some((ha, ba, p)) = pair(a0, a1).or_else(|| pair(a1, a0)) else { return false };
        let (Some(hac), Some(bac), Some(pc)) = (cframe(ha), cframe(ba), cframe(p)) else { return false };
        return near(&mul(&hc, &hac), &mul(&pc, &bac));
    }
    // a Weld: Part0.CFrame * C0 == Part1.CFrame * C1, C0 and C1 the attachments'
    let (Some(p0), Some(p1)) = (target("Part0"), target("Part1")) else { return false };
    let c = |k: &str| match node.props.get(k) {
        Some(Variant::CFrame(c)) => Some(*c),
        _ => None,
    };
    let (Some(c0), Some(c1)) = (c("C0"), c("C1")) else { return false };
    let (p, ch, cp) = match (p0 == h, p1 == h) {
        (true, false) => (p1, c0, c1),
        (false, true) => (p0, c1, c0),
        _ => return false,
    };
    let Some(pc) = cframe(p) else { return false };
    // a Handle attachment and the part's of the same name at C0 and C1
    let matches = t.nodes[h].children.iter().any(|&ha| {
        t.nodes[p].children.iter().any(|&ba| pair(ha, ba).is_some() && cframe(ha).is_some_and(|x| near(&x, &ch)) && cframe(ba).is_some_and(|x| near(&x, &cp)))
    });
    matches && near(&mul(&hc, &ch), &mul(&pc, &cp))
}

/// Takes node `i` and everything under it out of every compare (as a derived subtree is).
fn leave_out(t: &mut Tree, i: usize) {
    let mut stack = vec![i];
    while let Some(k) = stack.pop() {
        t.nodes[k].derived = true;
        stack.extend(t.nodes[k].children.iter().copied());
    }
}

fn near(a: &CFrame, b: &CFrame) -> bool {
    let v = |x: &Vector3, y: &Vector3, tol: f32| (x.x - y.x).abs() <= tol && (x.y - y.y).abs() <= tol && (x.z - y.z).abs() <= tol;
    let (oa, ob) = (&a.orientation, &b.orientation);
    v(&a.position, &b.position, ATTACH_POSITION) && v(&oa.x, &ob.x, ATTACH_ROTATION) && v(&oa.y, &ob.y, ATTACH_ROTATION) && v(&oa.z, &ob.z, ATTACH_ROTATION)
}

/// `a * b` (`Matrix3` holds rows).
fn mul(a: &CFrame, b: &CFrame) -> CFrame {
    let m = &a.orientation;
    let row = |r: &Vector3, v: &Vector3| r.x * v.x + r.y * v.y + r.z * v.z;
    let apply = |v: &Vector3| Vector3::new(row(&m.x, v), row(&m.y, v), row(&m.z, v));
    let bt = b.orientation.transpose();
    let rows = |r: &Vector3| Vector3::new(row(r, &bt.x), row(r, &bt.y), row(r, &bt.z));
    let p = apply(&b.position);
    CFrame::new(Vector3::new(a.position.x + p.x, a.position.y + p.y, a.position.z + p.z), Matrix3::new(rows(&m.x), rows(&m.y), rows(&m.z)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::GATE_ID;
    use rbx_dom_weak::types::{Attributes, Color3uint8, Ref};
    use rbx_dom_weak::{InstanceBuilder, WeakDom};

    /// How the character reads: `attach` = how Studio's attach shows (`None`: not attached).
    #[derive(Clone, Copy, PartialEq)]
    enum Joint {
        None,
        /// A fresh `AccessoryRigidConstraint` without a `GateId`.
        Rigid,
        /// An `AccessoryWeld` carrying `GateId` `w`, its join set by Studio when `set`.
        Weld { set: bool },
    }

    struct Char {
        joint: Joint,
        /// Where the Handle is: Studio's attach puts it on the head when true.
        on_head: bool,
        humanoid: bool,
        head_at: Vector3,
        handle_color: u8,
        handle_transparency: f32,
        handle_nudge: f32,
    }

    const PLAIN: Char = Char { joint: Joint::None, on_head: false, humanoid: true, head_at: Vector3::new(10.0, 5.0, -3.0), handle_color: 9, handle_transparency: 0.0, handle_nudge: 0.0 };

    fn turned() -> Matrix3 {
        // a quarter turn about y, as a catalog hair's attachment often has
        Matrix3::new(Vector3::new(0.0, 0.0, 1.0), Vector3::new(0.0, 1.0, 0.0), Vector3::new(-1.0, 0.0, 0.0))
    }

    fn inverse(c: &CFrame) -> CFrame {
        let r = c.orientation.transpose();
        let back = mul(&CFrame::new(Vector3::new(0.0, 0.0, 0.0), r), &CFrame::new(c.position, Matrix3::identity())).position;
        CFrame::new(Vector3::new(-back.x, -back.y, -back.z), r)
    }

    /// A character unit: Humanoid, Head with a HairAttachment, and a hair Accessory whose Handle
    /// has a HairAttachment of its own.
    fn character(c: &Char) -> Tree {
        let id = |g: &str| Attributes::new().with(GATE_ID, g);
        let head_cf = CFrame::new(c.head_at, Matrix3::identity());
        let head_att = CFrame::new(Vector3::new(0.0, 0.6, 0.0), Matrix3::identity());
        let handle_att = CFrame::new(Vector3::new(0.0, 0.3, 0.01), turned());
        let mut handle_cf = if c.on_head { mul(&mul(&head_cf, &head_att), &inverse(&handle_att)) } else { CFrame::new(Vector3::new(-23.5, 7.8, 470.9), Matrix3::identity()) };
        handle_cf.position.x += c.handle_nudge;
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let m = dom.insert(dom.root_ref(), InstanceBuilder::new("Model").with_name("StarterCharacter").with_property("Attributes", id("m")));
        if c.humanoid {
            dom.insert(m, InstanceBuilder::new("Humanoid").with_name("Humanoid").with_property("Attributes", id("hum")));
        }
        let head = dom.insert(m, InstanceBuilder::new("Part").with_name("Head").with_property("Attributes", id("head")).with_property("CFrame", head_cf));
        let ha = dom.insert(head, InstanceBuilder::new("Attachment").with_name("HairAttachment").with_property("Attributes", id("headHair")).with_property("CFrame", head_att));
        let acc = dom.insert(m, InstanceBuilder::new("Accessory").with_name("Hair").with_property("Attributes", id("acc")));
        let handle = dom.insert(
            acc,
            InstanceBuilder::new("Part")
                .with_name("Handle")
                .with_property("Attributes", id("handle"))
                .with_property("CFrame", handle_cf)
                .with_property("Color", Color3uint8::new(c.handle_color, 0, 0))
                .with_property("Transparency", c.handle_transparency),
        );
        let hh = dom.insert(handle, InstanceBuilder::new("Attachment").with_name("HairAttachment").with_property("Attributes", id("handleHair")).with_property("CFrame", handle_att));
        match c.joint {
            Joint::None => {}
            Joint::Rigid => {
                dom.insert(handle, InstanceBuilder::new("RigidConstraint").with_name("AccessoryRigidConstraint").with_property("Attachment0", hh).with_property("Attachment1", ha));
            }
            Joint::Weld { set } => {
                let (p1, c0, c1) = if set { (head, handle_att, head_att) } else { (Ref::none(), CFrame::identity(), CFrame::identity()) };
                dom.insert(
                    handle,
                    InstanceBuilder::new("Weld").with_name("AccessoryWeld").with_property("Attributes", id("w")).with_property("Part0", handle).with_property("Part1", p1).with_property("C0", c0).with_property("C1", c1),
                );
            }
        }
        let mut out = vec![];
        rbx_binary::to_writer(&mut out, &dom, &[m]).unwrap();
        Tree::read(&out).unwrap()
    }

    #[test]
    fn accessory_weld_settles_in_the_mirror_but_file_diffs_stay_exact() {
        let before = character(&Char { joint: Joint::Weld { set: false }, ..PLAIN });
        let attached = Char { joint: Joint::Weld { set: true }, on_head: true, ..PLAIN };
        let live = character(&attached);
        let nudged = character(&Char { handle_nudge: 2.5e-4, ..attached });
        assert!(same_but_attached_any_order(&before, &nudged));
        assert!(!same_but_attached_any_order(&before, &character(&Char { handle_color: 200, ..attached })));
        assert!(crate::world::diff::changes(&live, &nudged).iter().any(|c| c["gid"] == "handle" && c["prop"] == "CFrame"));
    }

    #[test]
    fn studio_attaching_an_accessory_is_no_edit() {
        // live 2026-12-18: inserted, then Studio moved the Handle onto the head and made an
        // AccessoryRigidConstraint without a GateId
        let now = character(&PLAIN);
        let after = character(&Char { joint: Joint::Rigid, on_head: true, ..PLAIN });
        assert!(!now.same_content_settled(&after), "the plain compare calls it an edit");
        assert!(same_but_attached(&now, &after));
        let x = attached(&now, &after);
        assert_eq!(x.handles, BTreeSet::from(["handle".to_string()]));
        assert!(x.forgives("handle", "CFrame") && !x.forgives("handle", "Color") && !x.forgives("head", "CFrame"));
        // the older AccessoryWeld, one main's file holds (with its GateId), joined by Studio
        let now = character(&Char { joint: Joint::Weld { set: false }, ..PLAIN });
        let after = character(&Char { joint: Joint::Weld { set: true }, on_head: true, ..PLAIN });
        assert!(same_but_attached(&now, &after));
        assert!(attached(&now, &after).forgives("w", "C0") && attached(&now, &after).forgives("w", "Part1"));
        // nothing attached, nothing changed: the same as before
        assert!(same_but_attached(&now, &now.clone()) && attached(&now, &now.clone()) == Attached::default());
    }

    #[test]
    fn a_real_edit_to_an_attached_accessory_is_still_reported() {
        let now = character(&PLAIN);
        let attach = Char { joint: Joint::Rigid, on_head: true, ..PLAIN };
        assert!(same_but_attached(&now, &character(&attach)));
        // someone recoloured or hid the Handle as Studio attached it
        assert!(!same_but_attached(&now, &character(&Char { handle_color: 200, ..attach })));
        assert!(!same_but_attached(&now, &character(&Char { handle_transparency: 0.5, ..attach })));
        // the Handle sits off the head's attachment: not where Studio's attach puts it
        assert!(!same_but_attached(&now, &character(&Char { handle_nudge: 0.05, ..attach })));
        // the whole character moved: the head is a person's edit, attach or not
        assert!(!same_but_attached(&now, &character(&Char { head_at: Vector3::new(14.0, 5.0, -3.0), ..attach })));
        // without a Humanoid Studio attaches nothing, so it is someone's edit
        let bare = Char { humanoid: false, ..PLAIN };
        assert!(!same_but_attached(&character(&bare), &character(&Char { joint: Joint::Rigid, on_head: true, ..bare })));
        // the Handle moved onto the head with no joint made: a person's drag
        assert!(!same_but_attached(&now, &character(&Char { on_head: true, ..PLAIN })));
        // and in a merge's read-back only the Handle's CFrame is Studio's
        let x = attached(&now, &character(&Char { handle_color: 200, ..attach }));
        assert!(x.forgives("handle", "CFrame") && !x.forgives("handle", "Color"));
    }
}

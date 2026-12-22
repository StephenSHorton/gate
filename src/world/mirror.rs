//! The world mirror (roadmap W9, decision D13): people's live edits to landed units in the shared
//! place, committed to the mirror repo's `studio/<placeId>` branch as `world/units/<id>.rbxm`
//! (Studio's bytes, verbatim), beside the scripts serve already mirrors there.
//!
//! **Off by default.** A place is mirrored only when a project serve has bound to it says so in
//! its project file, beside the world folder: `"gate": {"world": "world", "worldMirror": true}`
//! ([`switched_on`]), and serve runs with `--mirror <repo>`. Serve reads the switch when the
//! place's Studio connects. With it off serve hands the plugin no units, so the plugin connects
//! nothing and tracks nothing, and serve never queues a mirror read in that Studio.
//!
//! **Which units:** only units some land stamped (D13): every `world.units.<id>` stamp in every
//! `GateLanded_<repoId>` record the place holds ([`units_of`]), so several repos landing into one
//! place all mirror. One id stamped by two repos at different paths is left out (a note in
//! `gate status`): both would be the same file.
//!
//! **When:** the plugin marks a unit dirty cheaply (signals on the unit's instances, nothing
//! serialized on the hot path) and lists dirty ids in its next `scripts` post (`worldDirty`).
//! Serve queues one read job for the units that have been quiet for `Gate::world_quiet`, only
//! while no land lease is held ([`lease_held`]) and the place's push slot is free, through the
//! live read ([`super::live`], always with [`super::live::BUDGET`]: a unit over its instance
//! count isn't serialized, one over its bytes isn't uploaded and isn't read again in that
//! session). The plugin refuses a mirror read itself while a lease is live (`leased`), and serve
//! drops an answer when the place's record or leases changed while the read ran.
//!
//! **Each session** reads every unit once, whatever the plugin reports (after the quiet spell, at
//! most `server::MIRROR_BATCH` units per job): an edit made while serve or that Studio was down
//! fired no signal here. A unit that reads as the branch has it ([`same`]) makes no commit.
//!
//! **Content that isn't uploaded** (a mesh or image made in that Studio; the read lists it as
//! `unuploaded`) is empty in the bytes, so such a unit is held, never committed: the branch keeps
//! the file it has, the event log and `gate status` name the parts, and the unit is read again
//! once it changes (uploading it swaps the asset id in).
//!
//! **Lands:** a read that is what a record stamped for that unit (as written, or as Studio settled
//! it) is gate's own write ([`landed_as`]): committed with a `Gate-Land:` trailer, no live-changed
//! event. Anything else is a person's edit: committed with `Gate-Live-Changed:` and a
//! `live-changed` line in serve's event log (gate stays Hearth-free: whoever wants a card watches
//! the branch). A land that merged over a person's edit this branch doesn't have yet
//! ([`kept_edit`]) gets both. The first read of a unit an older gate landed, with no file on the
//! branch, that isn't byte for byte what it stamped, is committed with neither
//! ([`knows_lands`]): it may be only Studio's order of siblings.

use super::tree::Tree;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;

/// Where the switch sits in a project file.
pub const SWITCH: &str = "/gate/worldMirror";

/// Whether `project_file` switches the world mirror on (`gate.worldMirror: true`). An unreadable
/// file, or any other value, is off.
pub fn switched_on(project_file: &Path) -> bool {
    std::fs::read_to_string(project_file).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).is_some_and(|v| v.pointer(SWITCH) == Some(&Value::Bool(true)))
}

/// One landed unit the mirror watches.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MirrorUnit {
    pub id: String,
    /// Where the land put it (`Workspace.Map.Harbor`).
    pub path: String,
    /// The repos whose records stamp it, with the fingerprint and commit of each stamp.
    pub stamps: Vec<LandStamp>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LandStamp {
    pub repo: String,
    pub fp: String,
    /// What the unit reads as once settled, and the kept live edits in it
    /// ([`super::land::Stamp`]).
    pub settled: Option<String>,
    pub live: Vec<String>,
    pub sha: String,
}

/// The units the place's records stamp, by id, and a note per id left out.
pub fn units_of(attrs: &BTreeMap<String, String>) -> (Vec<MirrorUnit>, Vec<String>) {
    let mut by_id: BTreeMap<String, MirrorUnit> = BTreeMap::new();
    let mut clash: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (name, text) in attrs {
        let Some(repo) = name.strip_prefix(crate::record::LANDED_PREFIX) else { continue };
        for (id, st) in super::land::stamps_of(Some(text)) {
            if !super::files::valid_unit_id(&id) || super::files::split_path(&st.path).is_err() {
                continue;
            }
            let stamp = LandStamp { repo: repo.to_string(), fp: st.fp.clone(), settled: st.settled.clone(), live: st.live.clone(), sha: st.sha.clone() };
            match by_id.get_mut(&id) {
                Some(u) if u.path == st.path => u.stamps.push(stamp),
                Some(u) => clash.entry(id.clone()).or_insert_with(|| vec![format!("{} at {}", u.stamps[0].repo, u.path)]).push(format!("{repo} at {}", st.path)),
                None => {
                    by_id.insert(id.clone(), MirrorUnit { id, path: st.path, stamps: vec![stamp] });
                }
            }
        }
    }
    let notes = clash
        .into_iter()
        .map(|(id, who)| {
            by_id.remove(&id);
            format!("unit {id} is stamped by more than one repo at different paths ({}), so the mirror leaves it out: give one of them another id", who.join(", "))
        })
        .collect();
    (by_id.into_values().collect(), notes)
}

/// Whether a land lease in `attrs` holds at `now` (Unix seconds; server time, as leases are
/// written). One that can't be read counts as held: the mirror never reads beside a land.
pub fn lease_held(attrs: &BTreeMap<String, String>, now: f64) -> bool {
    attrs.iter().filter(|(k, _)| k.starts_with(crate::record::LEASE_PREFIX)).any(|(_, v)| match crate::record::parse_lease(Some(v)) {
        Some(l) => l.until > now,
        None => !v.trim().is_empty(),
    })
}

/// The stamps that say `read` is what a land left in the place for `unit`: as it wrote it
/// (`Stamp::fp`), or as Studio settled that a moment later (`Stamp::settled`: an assembly CFrame
/// moves a hair, a cache is filled in, siblings come in another order). Gate's own write, but for the live edits a merge kept
/// ([`kept_edit`]).
pub fn landed_as<'a>(unit: &'a MirrorUnit, read: &Tree) -> Vec<&'a LandStamp> {
    let (fp, content) = (read.fingerprint(), read.content_fp());
    unit.stamps.iter().filter(|s| s.fp == fp || s.settled.as_ref() == Some(&content)).collect()
}

/// Whether a read that matches none of `unit`'s stamps is surely somebody's edit even when the
/// branch has no file to compare with: every stamp says what it settled to. One from a land before
/// gate 1.8.0 doesn't, so the first read of such a unit may be only Studio's own order or settling.
pub fn knows_lands(unit: &MirrorUnit) -> bool {
    unit.stamps.iter().all(|s| s.settled.is_some())
}

/// Whether going from the branch's file (`old`; none yet) to `new`, which a land wrote, brings in
/// a person's live edit the land's merge kept (`live`: its stamp's keys), or a later change to an
/// instance they added. One the branch already has isn't brought in again.
pub fn kept_edit(live: &[String], old: Option<&[u8]>, new: &[u8]) -> bool {
    if live.is_empty() {
        return false;
    }
    let (Some(Ok(ot)), Ok(nt)) = (old.map(Tree::read), Tree::read(new)) else { return true };
    let keys = super::diff::change_keys(&ot, &nt);
    live.iter().any(|k| match k.strip_suffix(".added") {
        _ if k == "*" => !keys.is_empty(),
        // an instance a person added: main's file has none of it, so any change to it is theirs
        Some(gid) => keys.iter().any(|c| c.strip_prefix(gid).is_some_and(|c| c.starts_with('.'))),
        None => keys.contains(k),
    })
}

/// Whether the branch's file `old` already holds the unit `new` reads as: the same bytes, or only
/// what Studio itself moved (an accessory attach, a settled CFrame, its caches, the order of siblings after the place
/// was opened again) differs, which is nobody's edit.
pub fn same(old: &[u8], new: &[u8]) -> bool {
    old == new || matches!((Tree::read(old), Tree::read(new)), (Ok(a), Ok(b)) if super::accessory::same_but_attached_any_order(&a, &b))
}

/// The unit's file in the mirror repo.
pub fn unit_file(id: &str) -> String {
    format!("world/units/{id}.rbxm")
}

/// One unit's line in a mirror commit: what changed in words (from the file the branch had to
/// the bytes read), at most `max` lines of them.
pub fn change_lines(id: &str, old: Option<&[u8]>, new: &[u8], max: usize) -> Vec<String> {
    let file = unit_file(id);
    let new_tree = Tree::read(new);
    let head = match (&old, &new_tree) {
        (None, Ok(t)) => format!("A {file} ({} instances)", t.nodes.len()),
        (None, Err(_)) => format!("A {file}"),
        (Some(_), Ok(t)) => format!("M {file} ({} instances)", t.nodes.len()),
        (Some(_), Err(_)) => format!("M {file}"),
    };
    let mut out = vec![head];
    if let (Some(old), Ok(nt)) = (old, &new_tree) {
        if let Ok(ot) = Tree::read(old) {
            let all = super::diff::changes(&ot.pruned(), &nt.pruned());
            for c in all.iter().take(max) {
                if let Some(t) = c["text"].as_str() {
                    out.push(format!("  {t}"));
                }
            }
            if all.len() > max {
                out.push(format!("  ...and {} more", all.len() - max));
            }
        }
    }
    out
}

/// A mirror commit's message: a person's edits (`land` empty), or what a land wrote (`land`: the
/// stamps that match, `<repoId> <sha>` each). `edited`: the units of it that bring in a person's
/// edit; none of them and no land: units read for the first time ([`knows_lands`]).
pub fn message(place_label: &str, place_id: u64, units: &[String], edited: &[String], land: &[String], lines: &[String]) -> String {
    let plural = |n: usize| if n == 1 { "" } else { "s" };
    let (n, e) = (units.len(), edited.len());
    let what = match (land.is_empty(), e) {
        (false, _) => format!("{n} unit{} as gate land wrote them", plural(n)),
        (true, 0) => format!("{n} unit{} as first read", plural(n)),
        (true, e) if e < n => format!("{e} unit{} changed live, {} as first read", plural(e), n - e),
        (true, _) => format!("{n} unit{} changed live", plural(n)),
    };
    let mut msg = format!("World: {what} in {place_label}\n\n");
    for l in lines {
        msg.push_str(l);
        msg.push('\n');
    }
    msg.push('\n');
    if !edited.is_empty() {
        msg.push_str(&format!("Gate-Live-Changed: {}\n", edited.join(" ")));
    }
    for l in land {
        msg.push_str(&format!("Gate-Land: {l}\n"));
    }
    msg.push_str(&format!("Gate-Place: {place_id}\n"));
    msg
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(units: &[(&str, &str, &str)]) -> String {
        let mut u = serde_json::Map::new();
        for (id, path, fp) in units {
            u.insert(id.to_string(), serde_json::json!({"path": path, "blob": "b", "fp": fp, "sha": "s1"}));
        }
        serde_json::json!({"sha": "s1", "world": {"units": u}}).to_string()
    }

    #[test]
    fn units_come_from_every_record_and_a_clashing_id_is_left_out() {
        let mut a = BTreeMap::new();
        a.insert("GateLanded_one".to_string(), record(&[("shelf", "Workspace.Shelf", "f1"), ("dock", "Workspace.Dock", "f2")]));
        a.insert("GateLanded_two".to_string(), record(&[("crane", "Workspace.Crane", "f3"), ("dock", "Workspace.Harbor.Dock", "f4"), ("shelf", "Workspace.Shelf", "f5")]));
        a.insert("GateMinGate".to_string(), "1.0.0".into());
        let (units, notes) = units_of(&a);
        let ids: Vec<&str> = units.iter().map(|u| u.id.as_str()).collect();
        assert_eq!(ids, ["crane", "shelf"]);
        assert_eq!(units[1].stamps.len(), 2, "one path in two records is one unit with both stamps");
        assert_eq!(notes.len(), 1);
        assert!(notes[0].contains("dock") && notes[0].contains("one at Workspace.Dock") && notes[0].contains("two at Workspace.Harbor.Dock"), "{notes:?}");
    }

    /// A Model with one Part, `x` studs along, coloured `c`.
    fn model(x: f32, c: u8) -> Vec<u8> {
        use rbx_dom_weak::types::{Attributes, CFrame, Color3uint8, Matrix3, Variant, Vector3};
        use rbx_dom_weak::{InstanceBuilder, WeakDom};
        let id = |g: &str| Variant::Attributes(Attributes::new().with("GateId", Variant::String(g.into())));
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = dom.insert(dom.root_ref(), InstanceBuilder::new("Model").with_name("Shelf").with_property("Attributes", id("r")));
        let at = CFrame::new(Vector3::new(x, 0.0, 0.0), Matrix3::identity());
        dom.insert(root, InstanceBuilder::new("Part").with_name("Sign").with_property("Attributes", id("s")).with_property("CFrame", at).with_property("Color", Color3uint8::new(c, c, c)));
        let mut out = vec![];
        rbx_binary::to_writer(&mut out, &dom, &[root]).unwrap();
        out
    }

    #[test]
    fn a_settled_land_is_the_lands_and_a_kept_edit_counts_once() {
        let t = |b: &[u8]| Tree::read(b).unwrap();
        let (wrote, settled, moved) = (model(1.0, 1), model(1.0002, 1), model(1.5, 1));
        let unit = |fp: String, settled: Option<String>| MirrorUnit { id: "shelf".into(), path: "Workspace.Shelf".into(), stamps: vec![LandStamp { repo: "one".into(), fp, settled, live: vec![], sha: "s".into() }] };
        let u = unit(t(&wrote).fingerprint(), Some(t(&settled).content_fp()));
        assert_eq!((landed_as(&u, &t(&wrote)).len(), landed_as(&u, &t(&settled)).len(), landed_as(&u, &t(&moved)).len()), (1, 1, 0));
        assert!(landed_as(&unit(String::new(), None), &t(&wrote)).is_empty());
        assert!(same(&wrote, &settled) && !same(&wrote, &moved));
        // a person's colour a land kept: new to the branch once, then no more
        let live = vec!["s.Color".to_string()];
        let (before, kept, later) = (model(1.0, 1), model(1.5, 9), model(2.5, 9));
        assert!(kept_edit(&live, Some(&before), &kept) && kept_edit(&live, None, &kept) && kept_edit(&["*".into()], Some(&before), &kept));
        assert!(!kept_edit(&live, Some(&kept), &later) && !kept_edit(&[], Some(&before), &kept));
    }

    /// W4aSign from Test Gate as landed, and as Studio listed it once the place was opened again
    /// (2026-12-12, live): the same two parts in another order, nobody's edit.
    #[test]
    fn siblings_in_another_order_are_no_edit() {
        let (landed, reopened) = (include_bytes!("../../tests/fixtures/world/mirror/sign-landed.rbxm"), include_bytes!("../../tests/fixtures/world/mirror/sign-reopened.rbxm"));
        let (l, r) = (Tree::read(landed).unwrap(), Tree::read(reopened).unwrap());
        assert_eq!(l.fingerprint(), "7c55fcf3e8622df797da4f4668acb64d376c8cd226cc09f75597ea7e16af5331", "what gate 1.6.0 stamped: fingerprints in records must stay readable");
        assert_ne!(l.fingerprint(), r.fingerprint());
        assert_eq!(l.content_fp(), r.content_fp());
        assert!(!l.same_content_settled(&r) && same(landed, reopened) && same(reopened, landed));
        let unit = |settled| MirrorUnit { id: "sign".into(), path: "Workspace.W4aSign".into(), stamps: vec![LandStamp { repo: "one".into(), fp: l.fingerprint(), settled, live: vec![], sha: "s".into() }] };
        let (new, old) = (unit(Some(l.content_fp())), unit(None));
        assert_eq!((landed_as(&new, &r).len(), knows_lands(&new)), (1, true));
        assert_eq!((landed_as(&old, &r).len(), knows_lands(&old)), (0, false));
        // a part that changed, or went under another parent, still is one
        let last = r.nodes.len() - 1;
        let (mut moved, mut faded) = (r.clone(), r.clone());
        moved.nodes[last].parent = Some(last - 1);
        faded.nodes[last].props.insert("Transparency".into(), rbx_dom_weak::types::Variant::Float32(0.5));
        for t in [moved, faded] {
            assert!(!t.same_content_any_order(&l) && t.content_fp() != l.content_fp());
        }
    }

    /// A part a person added by hand (no GateId, or one a pull gave it) and a land kept: their
    /// later edits to it are theirs, though the stamp only names the part itself.
    #[test]
    fn a_later_edit_to_an_instance_a_person_added_is_theirs() {
        use rbx_dom_weak::types::{Attributes, CFrame, Color3uint8, Matrix3, Variant, Vector3};
        use rbx_dom_weak::{InstanceBuilder, WeakDom};
        // a Model with main's Sign (coloured `sign`) and the person's Lamps, `(x, colour)` each
        let shelf = |lamp: Option<&str>, sign: u8, lamps: &[(f32, u8)]| {
            let id = |g: &str| Variant::Attributes(Attributes::new().with("GateId", Variant::String(g.into())));
            let part = |name: &str, c: u8, x: f32| InstanceBuilder::new("Part").with_name(name).with_property("Color", Color3uint8::new(c, c, c)).with_property("CFrame", CFrame::new(Vector3::new(x, 0.0, 0.0), Matrix3::identity()));
            let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
            let root = dom.insert(dom.root_ref(), InstanceBuilder::new("Model").with_name("Shelf").with_property("Attributes", id("r")));
            dom.insert(root, part("Sign", sign, 0.0).with_property("Attributes", id("s")));
            for (x, c) in lamps {
                let l = part("Lamp", *c, *x);
                dom.insert(root, if let Some(g) = lamp { l.with_property("Attributes", id(g)) } else { l });
            }
            let mut out = vec![];
            rbx_binary::to_writer(&mut out, &dom, &[root]).unwrap();
            out
        };
        for (gid, live) in [(None, "noId:Shelf.Lamp"), (Some("l"), "l.added")] {
            let live = vec![live.to_string()];
            let was = shelf(gid, 1, &[(1.0, 1)]);
            assert_eq!(super::super::diff::change_keys(&Tree::read(&shelf(gid, 1, &[])).unwrap(), &Tree::read(&was).unwrap()).into_iter().collect::<Vec<_>>(), live);
            for (lamp, theirs) in [((1.0, 9), true), ((4.0, 1), true), ((1.0, 1), false), ((1.0002, 1), false)] {
                // (the land's own change to the Sign in each)
                assert_eq!(kept_edit(&live, Some(&was), &shelf(gid, 9, &[lamp])), theirs, "{gid:?} {lamp:?}");
            }
        }
        // same-named ones: the same two in another order are no edit, one of them changed is
        let (live, two) = (vec!["noId:Shelf.Lamp".to_string()], shelf(None, 1, &[(1.0, 1), (2.0, 2)]));
        assert!(!kept_edit(&live, Some(&two), &shelf(None, 9, &[(2.0, 2), (1.0, 1)])));
        assert!(kept_edit(&live, Some(&two), &shelf(None, 9, &[(1.0, 1), (2.0, 3)])) && kept_edit(&live, Some(&two), &shelf(None, 9, &[(1.0, 1)])));
        assert!(kept_edit(&["*".into()], Some(&two), &shelf(None, 1, &[(1.0, 1), (2.0, 3)])));
    }

    #[test]
    fn a_lease_holds_until_it_runs_out_and_an_unreadable_one_holds() {
        let mut a = BTreeMap::new();
        assert!(!lease_held(&a, 100.0));
        a.insert("GateLandLease_one".to_string(), r#"{"holder":"pc","landId":"x","until":150}"#.to_string());
        assert!(lease_held(&a, 100.0) && !lease_held(&a, 200.0));
        a.insert("GateLandLease_two".to_string(), "not json".to_string());
        assert!(lease_held(&a, 200.0));
    }

    #[test]
    fn the_switch_is_gate_world_mirror_true_only() {
        let d = std::env::temp_dir().join(format!("gate-mirror-switch-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let f = d.join("p.project.json");
        for (text, on) in [(r#"{"gate":{"worldMirror":true}}"#, true), (r#"{"gate":{"worldMirror":"yes"}}"#, false), (r#"{"gate":{"world":"world"}}"#, false), ("{", false)] {
            std::fs::write(&f, text).unwrap();
            assert_eq!(switched_on(&f), on, "{text}");
        }
        assert!(!switched_on(&d.join("gone.json")));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn messages_say_live_or_land() {
        let m = message("Shared (1)", 1, &["shelf".into()], &["shelf".into()], &[], &["M world/units/shelf.rbxm".into()]);
        assert!(m.starts_with("World: 1 unit changed live in Shared (1)") && m.contains("Gate-Live-Changed: shelf") && !m.contains("Gate-Land"), "{m}");
        let m = message("Shared (1)", 1, &["a".into(), "b".into()], &[], &["one s1".into()], &[]);
        let first = message("Shared (1)", 1, &["a".into()], &[], &[], &[]);
        let both = message("Shared (1)", 1, &["a".into(), "b".into()], &["b".into()], &[], &[]);
        assert!(both.starts_with("World: 1 unit changed live, 1 as first read in Shared (1)") && both.contains("Gate-Live-Changed: b\n"), "{both}");
        assert!(first.starts_with("World: 1 unit as first read in Shared (1)") && !first.contains("Gate-Land") && !first.contains("Live-Changed"), "{first}");
        assert!(m.starts_with("World: 2 units as gate land wrote them") && m.contains("Gate-Land: one s1") && !m.contains("Live-Changed"), "{m}");
    }
}

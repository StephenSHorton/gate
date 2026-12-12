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
//! **Lands:** a read whose fingerprint is the one a record stamped for that unit is gate's own
//! write ([`landed_as`]): committed with a `Gate-Land:` trailer, no live-changed event. Anything
//! else is a person's edit: committed with `Gate-Live-Changed:` and a `live-changed` line in
//! serve's event log (gate stays Hearth-free: whoever wants a card watches the branch).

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
            let stamp = LandStamp { repo: repo.to_string(), fp: st.fp.clone(), sha: st.sha.clone() };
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

/// The stamps that say `fp` (the read's `Tree::fingerprint`, as `land::Stamp::fp` holds it) is
/// what a land wrote for `unit`: gate's own write, not a person's.
pub fn landed_as<'a>(unit: &'a MirrorUnit, fp: &str) -> Vec<&'a LandStamp> {
    unit.stamps.iter().filter(|s| !fp.is_empty() && s.fp == fp).collect()
}

/// The unit's file in the mirror repo.
pub fn unit_file(id: &str) -> String {
    format!("world/units/{id}.rbxm")
}

/// One unit's line in a mirror commit: what changed in words (from the file the branch had to
/// the bytes read), at most `max` lines of them.
pub fn change_lines(id: &str, old: Option<&[u8]>, new: &[u8], max: usize) -> Vec<String> {
    let file = unit_file(id);
    let new_tree = super::tree::Tree::read(new);
    let head = match (&old, &new_tree) {
        (None, Ok(t)) => format!("A {file} ({} instances)", t.nodes.len()),
        (None, Err(_)) => format!("A {file}"),
        (Some(_), Ok(t)) => format!("M {file} ({} instances)", t.nodes.len()),
        (Some(_), Err(_)) => format!("M {file}"),
    };
    let mut out = vec![head];
    if let (Some(old), Ok(nt)) = (old, &new_tree) {
        if let Ok(ot) = super::tree::Tree::read(old) {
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
/// stamps that match, `<repoId> <sha>` each).
pub fn message(place_label: &str, place_id: u64, units: &[String], land: &[String], lines: &[String]) -> String {
    let n = units.len();
    let s = if n == 1 { "" } else { "s" };
    let mut msg = if land.is_empty() { format!("World: {n} unit{s} changed live in {place_label}\n\n") } else { format!("World: {n} unit{s} as gate land wrote them in {place_label}\n\n") };
    for l in lines {
        msg.push_str(l);
        msg.push('\n');
    }
    msg.push('\n');
    if land.is_empty() {
        msg.push_str(&format!("Gate-Live-Changed: {}\n", units.join(" ")));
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
        assert_eq!(landed_as(&units[1], "f5").len(), 1);
        assert!(landed_as(&units[1], "other").is_empty() && landed_as(&units[1], "").is_empty());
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
        let m = message("Shared (1)", 1, &["shelf".into()], &[], &["M world/units/shelf.rbxm".into()]);
        assert!(m.starts_with("World: 1 unit changed live in Shared (1)") && m.contains("Gate-Live-Changed: shelf") && !m.contains("Gate-Land"), "{m}");
        let m = message("Shared (1)", 1, &["a".into(), "b".into()], &["one s1".into()], &[]);
        assert!(m.starts_with("World: 2 units as gate land wrote them") && m.contains("Gate-Land: one s1") && !m.contains("Live-Changed"), "{m}");
    }
}

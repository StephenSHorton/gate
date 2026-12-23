//! Omission requests a review. Only a verified outcome releases the old stamp.
use super::accessory::{normalized, same_but_attached_any_order};
use super::cli::{fetch_blob, result_for, results, run_job};
use super::diff::{change_keys, changes};
use super::files::{split_path, valid_unit_id, OutRef};
use super::land::{generator_made, landed_refs, ref_changes, LandUnit, Stamp, Stamps};
use super::tree::{same_value_settled, Tree, SETTLED_CFRAMES};
use crate::land::{git_own_blob, is_sha, Repo};
use serde::Serialize;
use serde_json::{json, Value};

#[derive(Serialize)]
pub struct Retirement {
    pub unit: String,
    pub path: String,
    pub status: &'static str,
    pub decision: Option<&'static str>,
    pub outcome: &'static str,
    pub reason: Option<String>,
    #[serde(skip)]
    identity: String,
}

/// What StarterGui points at a StyleSheet with, and no plugin may read (RobloxScriptSecurity in
/// Roblox's API dump). Every place has a StarterGui, so asking for these blocks every removal.
/// They can hold nothing but a StyleSheet: a unit without one can't be what they point at.
const UNREADABLE: [&str; 2] = [
    "StudioDefaultStyleSheet",
    "StudioInsertWidgetLayerCollectorAutoLinkStyleSheet",
];

/// What a plugin that can be asked to remove a unit says in `features` of a shared read's answer
/// (as `land::PIVOT_FEATURE`). Before 1.13.1 it refused every unit with something a
/// `ProceduralModel` built, and could forget between two reads which instance it had read.
const REMOVE_FEATURE: &str = "removeUnits";

fn too_old(to: &str) -> String {
    format!("the Gate plugin running in the shared Studio is too old to {to}. Run `gate plugin install` on that PC and restart its Studio, then land again")
}

/// What is wrong with a landed record gate can't use, and who can put it right.
pub const RECORD_FIX: &str = "A newer gate may have written it: update this one. If not, it was edited by hand: repair that entry there (with the person's yes)";

/// What someone changed in the live unit since the file landed, in words: what
/// `same_but_attached_any_order` minds, and not what it forgives (the order of siblings, a CFrame
/// Studio settled, an accessory it attached).
fn edits(file: &Tree, live: &Tree) -> Vec<String> {
    let attached = normalized(file, live);
    let (file, live) = attached.as_ref().map_or((file, live), |(f, l, _)| (f, l));
    let (was, now, twice) = (file.by_gid(), live.by_gid(), live.duplicate_gids());
    let settled = |gid: &str, key: &str| match (was.get(gid), now.get(gid)) {
        (Some(&a), Some(&b)) => same_value_settled(key, file.nodes[a].props.get(key), file, live.nodes[b].props.get(key), live),
        _ => false,
    };
    let mut out: Vec<String> = vec![];
    for c in &changes(file, live) {
        let (gid, text) = (c["gid"].as_str().unwrap_or(""), c["text"].as_str().unwrap_or(""));
        match (c["kind"].as_str().unwrap_or(""), c["prop"].as_str()) {
            ("order", _) => {}
            ("prop", Some(key)) if SETTLED_CFRAMES.contains(&key) && settled(gid, key) => {}
            // (no pull takes in a unit main dropped)
            ("noId", _) => out.push(text.replace(" yet (pull gives it one)", ", so Git doesn't have it")),
            // (`by_gid` knows no id two of them hold; said first, as it explains the rest)
            ("removed", _) if twice.iter().any(|t| t == gid) => out.insert(0, text.replace("]: removed", "]: there more than once")),
            _ => out.push(text.to_string()),
        }
    }
    out
}

pub struct Place<'a> {
    pub repo: &'a Repo,
    pub port: u16,
    pub place: u64,
    /// The project file that lands, relative to the repo's top.
    pub project: &'a str,
    /// The attribute of ServerStorage that holds this repo's landed record.
    pub record: &'a str,
    /// The commits whose code the place may hold: the last land's, and the one landing now.
    pub code: Vec<&'a str>,
}

/// One look at an omitted unit in the shared place.
struct Seen {
    /// `missing`, `unverifiable`, `edited` or `unchanged`.
    status: &'static str,
    identity: String,
    /// Nothing outside is tied to it, and nothing in it is unknown to Git.
    isolated: bool,
    /// Why it may not be removed, when it may not.
    why: Option<String>,
    fp: Option<String>,
}

impl Place<'_> {
    // The live stamp describes the merge result, which may include Studio edits.
    // Read the original object locally on both checks, even without mirror metadata.
    fn git_file(&self, id: &str, stamp: &Stamp) -> Option<Tree> {
        if !is_sha(&stamp.blob) {
            return None;
        }
        let original = Tree::read(&git_own_blob(&self.repo.here, &stamp.blob)?).ok()?;
        (original.unit_id().as_deref() == Some(id)).then_some(original)
    }

    fn job(&self, kind: &str, unit: Value, lease: &Value) -> Result<(u64, Value), String> {
        let mut body = json!({"place":self.place,"shared":true,"gate":env!("CARGO_PKG_VERSION"),
            "kind":kind,"units":[unit]});
        if kind == "read" {
            body["live"] = json!({});
        } else {
            body["lease"] = lease.clone();
        }
        let report = run_job(self.port, &body).map_err(String::from)?;
        let rs = results(&report);
        let id = unit["id"].as_str().unwrap();
        let r = result_for(&rs, id).ok_or("no retirement result")?;
        if let Some(e) = r["error"].as_str() {
            // 1.13.0's plugin says this whatever the choice, `--preserve-unit` too
            let moved = e.contains("ambiguous or moved retirement root");
            return Err(if moved && unit["checkRemoval"] == true {
                too_old("remove units")
            } else if moved {
                format!("it isn't the one thing at {} any more (moved, renamed, or another of that name beside it). Put it back or rename the other, then land again. With a newer plugin --preserve-unit {id} works as it stands: run `gate plugin install` on that PC and restart its Studio", unit["path"].as_str().unwrap_or_default())
            } else {
                e.into()
            });
        }
        Ok((report["job"].as_u64().ok_or("no job id")?, r.clone()))
    }

    /// The Git file and the live unit without what is nobody's edit: what Studio generated, and
    /// the attributes the unit's own generators gave or took (as a land's merge, `land::decide`).
    fn comparable(&self, stamp: &Stamp, refs: &[OutRef], file: &Tree, live: &Tree) -> (Tree, Tree) {
        let (mut file, mut live) = (file.pruned(), live.pruned());
        let mut made = vec![];
        {
            let (in_file, in_live) = (file.by_gid(), live.by_gid());
            for key in change_keys(&file, &live) {
                let Some((gid, attr)) = key.split_once(".@") else {
                    continue;
                };
                let generator = refs
                    .iter()
                    .find(|r| r.instance == gid && r.property == "Generator");
                let (Some(&a), Some(&b), Some(generator)) =
                    (in_file.get(gid), in_live.get(gid), generator)
                else {
                    continue;
                };
                let was = file.nodes[a].attrs.get(attr);
                let now = live.nodes[b].attrs.get(attr);
                // (a value that only changed is a person's)
                if was.is_some() != now.is_some()
                    && generator_made(self.repo, &stamp.sha, &self.code, &generator.target, attr, now)
                {
                    made.push((a, b, attr.to_string()));
                }
            }
        }
        for (a, b, attr) in made {
            file.nodes[a].attrs.remove(&attr);
            live.nodes[b].attrs.remove(&attr);
        }
        (file, live)
    }

    /// One look at the unit. An error is a look that failed; what keeps the unit from being
    /// removed is in `why`, as only a removal needs it.
    fn inspect(&self, id: &str, stamp: &Stamp, removing: bool) -> Result<Seen, String> {
        let original = self.git_file(id, stamp);
        let base = landed_refs(self.repo, self.project, id, stamp);
        // `oldRefs`: a script a model names may be gone already, deleted by this very land; and a
        // model without a script, here and there, holds parts nothing makes again.
        let mut unit = json!({"id":id,"path":stamp.path,"retirement":true,"checkRemoval":removing,
            "oldRefs":base.as_deref().unwrap_or_default()});
        if removing {
            // Only live content equal to the Git file is removed, so the file says what is in it.
            let style_sheets = original
                .as_ref()
                .is_none_or(|t| t.nodes.iter().any(|n| n.class == "StyleSheet"));
            unit["referenceProperties"] = json!(reference_properties(style_sheets));
            unit["record"] = json!(self.record);
        }
        let (job, r) = self.job("read", unit, &Value::Null)?;
        if r["retirement"] != true {
            return Err(too_old("look for a unit main dropped"));
        }
        if r["found"] == false {
            let mut why = r["why"].as_str().map(String::from);
            // (two roots with its mark: it is there, but which one is it? With none, whatever
            // stands at the path is something else, unless it holds GateIds)
            let several = why
                .as_ref()
                .is_some_and(|w| w.starts_with("several instances are marked"));
            let lost_mark = !several && r["lostMark"] == true;
            if several {
                why = why.map(|w| format!("{w} and land again, or keep them all with --preserve-unit {id}"));
            } else if lost_mark {
                why = Some(format!("what stands at {} looks like it, but has lost the mark that says so (the GateUnit tag and attribute of its root), so gate won't touch it. If that was an accident, put both back (the attribute holds {id}) and land again. Else delete it by hand in the shared Studio (with the person's yes) and land again, or keep it with --preserve-unit {id}", stamp.path));
            }
            return Ok(Seen {
                status: if several || lost_mark { "unverifiable" } else { "missing" },
                identity: String::new(),
                isolated: false,
                why,
                fp: None,
            });
        }
        if r["found"] != true {
            return Err("the Gate plugin didn't say whether it is there: land again".into());
        }
        let tree = Tree::read(&fetch_blob(self.port, job, id)?)?;
        if tree.unit_id().as_deref() != Some(id) {
            return Err("its mark changed while gate read it: land again".into());
        }
        let mut refs: Vec<OutRef> =
            serde_json::from_value(r["refs"].clone()).map_err(|_| "unreadable references")?;
        refs.sort();
        refs.dedup();
        let now_at = r["path"].as_str().unwrap_or_default();
        let moved = now_at != stamp.path;
        let compared = match (original, &base) {
            (Some(file), Some(base)) => Some((self.comparable(stamp, base, &file, &tree), base)),
            _ => None,
        };
        let status = match &compared {
            None => "unverifiable",
            Some(((file, live), base))
                if !moved && refs == **base && same_but_attached_any_order(file, live) =>
            {
                "unchanged"
            }
            Some(_) => "edited",
        };
        let able = r["features"]
            .as_array()
            .is_some_and(|f| f.iter().any(|x| x == REMOVE_FEATURE));
        let identity = r["identity"].as_str().unwrap_or_default().to_owned();
        // (the plugin looks at all of this itself, and says it better)
        let apart = r["joints"].as_array().is_some_and(Vec::is_empty)
            && r["warnings"].as_array().is_some_and(Vec::is_empty)
            && r["unuploaded"].is_null();
        let warning = r["warnings"][0].as_str().map(String::from);
        // (an old plugin first: what it reads differs from Git though nobody changed anything)
        let why = if !able {
            Some(too_old("remove units"))
        } else {
            match &compared {
                None => Some(format!("gate can't read from this clone how it landed (commit {}), so it can't tell whether someone changed it. Run `git fetch` (in a shallow clone `git fetch --unshallow`, in a partial one `git cat-file -e {}`) and land again, or keep it with --preserve-unit {id}", stamp.sha.chars().take(7).collect::<String>(), stamp.blob)),
                Some(((file, live), base)) if status == "edited" => {
                    let named = |x: &str| {
                        let path = |t: &Tree| t.by_gid().get(x).map(|&i| t.path(i));
                        path(live).or_else(|| path(file)).unwrap_or_else(|| x.strip_prefix("path:").unwrap_or(x).into())
                    };
                    // where it stands now, what else keeps it (a stray is among the edits, and
                    // one that moved isn't at its path), then what changed
                    let mut list: Vec<String> = if moved {
                        vec![format!("it stands at {now_at} now, not at {}", stamp.path)]
                    } else {
                        let stray = |w: &&str| w.ends_with("so Git doesn't have it") || w.ends_with("so Git has only one of them");
                        r["blocked"].as_str().filter(|w| !stray(w)).map(String::from).into_iter().collect()
                    };
                    // (a reference no path names alone isn't in `refs`: the warning says which)
                    list.extend(warning);
                    list.extend(ref_changes(base, &refs, named));
                    list.extend(edits(file, live));
                    list.dedup();
                    let more = list.len().saturating_sub(3);
                    list.truncate(3);
                    if more > 0 {
                        list.push(format!("and {more} more"));
                    }
                    let said = if list.is_empty() { String::new() } else { format!(": {}", list.join("; ")) };
                    Some(format!("it differs from what landed{said}"))
                }
                Some(_) => r["blocked"].as_str().map(String::from).or_else(|| {
                    (!apart).then(|| warning.unwrap_or_else(|| "a joint ties it to a part outside the unit, or it holds content that isn't uploaded".into()))
                }),
            }
        };
        Ok(Seen {
            status,
            isolated: able && apart && !identity.is_empty() && r["isolated"] == true,
            identity,
            why,
            fp: r["fp"].as_str().map(String::from),
        })
    }

    pub fn plan(
        &self,
        stamps: &Stamps,
        units: &[LandUnit],
        preserve: &[String],
        remove: &[String],
    ) -> Result<Vec<Retirement>, String> {
        let declared = |id: &str| units.iter().any(|u| u.decl.id == id);
        let omitted = |id: &str| stamps.contains_key(id) && !declared(id);
        let mut choices = std::collections::BTreeMap::new();
        for (ids, action) in [(preserve, "preserve"), (remove, "remove")] {
            for id in ids {
                let wrong = if declared(id) {
                    "main's world/units.json still has it: take it out there first".to_string()
                } else if !omitted(id) {
                    let waiting: Vec<&str> = stamps
                        .keys()
                        .map(String::as_str)
                        .filter(|id| omitted(id))
                        .collect();
                    format!("no landed unit of that name waits here (waiting: {}). One that was settled needs no flag any more: land without it. If it still stands in the shared Studio, it isn't gate's now: delete it there by hand", if waiting.is_empty() { "none".into() } else { waiting.join(", ") })
                } else if choices.insert(id, action).is_some() {
                    "named more than once: choose one flag for it".to_string()
                } else {
                    continue;
                };
                return Err(format!("--{action}-unit {id}: {wrong}. Nothing was written"));
            }
        }
        let mut rows = vec![];
        for (id, s) in stamps.iter().filter(|(id, _)| omitted(id)) {
            let decision = choices.get(id).copied();
            let removing = decision == Some("remove");
            let mut row = Retirement {
                unit: id.clone(),
                path: s.path.clone(),
                status: "unverifiable",
                decision,
                outcome: "unresolved",
                reason: None,
                identity: String::new(),
            };
            if !valid_unit_id(id) || split_path(&s.path).is_err() || s.fp.is_empty() {
                row.reason = Some(format!("the place's landed record (ServerStorage's attribute {}) has no usable path or fingerprint for it under world.units.{id}, so gate can't look for it. {RECORD_FIX}, or take it out to let go of the unit", self.record));
                rows.push(row);
                continue;
            }
            // Until the old root is gone, a unit of main can't land at, above or under it.
            let overlap = units.iter().find(|u| {
                u.decl.path == s.path
                    || u.decl.path.starts_with(&format!("{}.", s.path))
                    || s.path.starts_with(&format!("{}.", u.decl.path))
            });
            row.reason = match self.inspect(id, s, removing && overlap.is_none()) {
                Err(e) => Some(e),
                Ok(seen) => {
                    row.status = seen.status;
                    row.identity = seen.identity;
                    if seen.status == "missing" {
                        (removing && seen.why.is_some()).then(|| format!("nothing in the place carries this unit's mark any more, so gate has nothing to remove. Something without it stands at {}: delete that by hand if it should go. Land without --remove-unit {id} and gate lets go of the unit", s.path))
                    } else if let Some(u) = overlap {
                        Some(format!("main has unit {} at {}: at, above or under this one's path. Delete this one by hand in the shared Studio (with the person's yes) and land again; or land once without {} in world/units.json and with --remove-unit {id}, then add it again", u.decl.id, u.decl.path, u.decl.id))
                    } else if removing {
                        (seen.status != "unchanged" || !seen.isolated).then(|| {
                            seen.why
                                .unwrap_or_else(|| "gate can't tell that nothing uses it".into())
                        })
                    } else {
                        // (where no flag removes it as it stands, say so at once)
                        let told = seen.why.filter(|w| seen.status == "unverifiable" && w.contains("--preserve-unit"));
                        decision.is_none().then(|| {
                            told.unwrap_or_else(|| format!("choose --preserve-unit {id} or --remove-unit {id}"))
                        })
                    }
                }
            };
            if row.reason.is_none() {
                row.outcome = "planned";
            }
            rows.push(row);
        }
        Ok(rows)
    }

    pub fn finish(&self, row: &mut Retirement, stamp: &Stamp, lease: &Value) -> Result<(), String> {
        let removing = row.decision == Some("remove") && row.status != "missing";
        let seen = self.inspect(&row.unit, stamp, removing)?;
        // (which instance stands there matters only for one that goes)
        if (row.status == "missing") != (seen.status == "missing")
            || (removing && row.identity != seen.identity)
        {
            return Err("another instance stands there now than when this land began: land again".into());
        }
        if removing {
            if seen.status != "unchanged" || !seen.isolated || seen.fp.is_none() {
                return Err(format!(
                    "it changed during this land, so it stays: {}",
                    seen.why.as_deref().unwrap_or(seen.status)
                ));
            }
            let (_, result) = self.job(
                "apply",
                json!({"id":row.unit,"path":row.path,"retire":true,
                "identity":seen.identity,"expectFp":seen.fp}),
                lease,
            )?;
            if result["removed"] != true || self.inspect(&row.unit, stamp, false)?.status != "missing" {
                return Err("gate couldn't confirm that it is gone: land again".into());
            }
            row.outcome = "removed";
        } else {
            row.outcome = if seen.status == "missing" {
                "missing"
            } else {
                "preserved"
            };
        }
        Ok(())
    }
}

/// Reference properties declared on each known class, including inherited ones.
/// Empty lists distinguish known classes without references from unknown classes.
/// `style_sheets`: the unit holds one, so what no plugin may read (`UNREADABLE`) is asked for all
/// the same, and the failed read refuses the removal.
pub fn reference_properties(
    style_sheets: bool,
) -> std::collections::BTreeMap<&'static str, Vec<&'static str>> {
    use rbx_dom_weak::types::VariantType;
    use rbx_reflection::{DataType, PropertyKind, PropertySerialization, Scriptability};
    let db = super::tree::db();
    db.classes
        .values()
        .map(|class| {
            let mut props = Vec::new();
            for parent in db.superclasses_iter(class) {
                for prop in parent.properties.values() {
                    if matches!(prop.data_type, DataType::Value(VariantType::Ref))
                        && matches!(prop.kind, PropertyKind::Canonical { .. })
                        && !(matches!(
                            prop.kind,
                            PropertyKind::Canonical {
                                serialization: PropertySerialization::DoesNotSerialize
                            }
                        ) && matches!(prop.scriptability, Scriptability::None))
                        && prop.name != "Parent"
                        && (style_sheets || !UNREADABLE.contains(&prop.name))
                    {
                        props.push(prop.name);
                    }
                }
            }
            props.sort_unstable();
            props.dedup();
            (class.name, props)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{edits, reference_properties, Tree, UNREADABLE};
    use rbx_dom_weak::types::{Attributes, CFrame, Matrix3, VariantType, Vector3};
    use rbx_dom_weak::{InstanceBuilder, WeakDom};
    use rbx_reflection::{DataType, PropertyKind, PropertySerialization, Scriptability};

    /// The reason lists a person's changes, not what Studio did beside them.
    #[test]
    fn edits_leave_out_what_studio_settled_and_the_order_of_siblings() {
        // (each part: its name, its GateId and its height)
        let unit = |parts: &[(&str, Option<&str>, f32)]| {
            let id = |g: &str| Attributes::new().with("GateId", g);
            let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
            let root = dom.insert(dom.root_ref(), InstanceBuilder::new("Folder").with_name("Hut").with_property("Attributes", id("hut")));
            for (name, gid, y) in parts {
                let part = InstanceBuilder::new("Part").with_name(*name).with_property("CFrame", CFrame::new(Vector3::new(0.0, *y, 0.0), Matrix3::identity()));
                dom.insert(root, if let Some(g) = gid { part.with_property("Attributes", id(g)) } else { part });
            }
            let mut bytes = vec![];
            rbx_binary::to_writer(&mut bytes, &dom, &[root]).unwrap();
            Tree::read(&bytes).unwrap()
        };
        let file = unit(&[("Wall", Some("wall"), 1.0), ("Roof", Some("roof"), 9.0)]);
        assert!(edits(&file, &unit(&[("Roof", Some("roof"), 9.0), ("Wall", Some("wall"), 1.0005)])).is_empty());
        assert_eq!(edits(&file, &unit(&[("Roof", Some("roof"), 9.0005), ("Wall", Some("wall"), 1.0), ("Wall", Some("wall"), 1.0), ("Mat", None, 0.0)])), [
            "Hut.Wall [Part]: there more than once",
            "Hut.Mat [Part]: new, without a GateId, so Git doesn't have it",
        ]);
        let moved = edits(&file, &unit(&[("Wall", Some("wall"), 3.0)]));
        assert!(moved.len() == 2 && moved[0].starts_with("Hut.Wall: CFrame ") && moved[1] == "Hut.Roof [Part]: removed", "{moved:?}");
    }

    #[test]
    fn a_models_generator_is_asked_for_and_only_what_no_plugin_may_read_is_left_out() {
        let (asked, all) = (reference_properties(false), reference_properties(true));
        assert!(asked["ProceduralModel"].contains(&"Generator"));
        // (the plugin refuses a class this list doesn't know: what holds the generated parts too)
        assert!(asked.contains_key("GeneratedFolder"));
        let left_out: Vec<String> = all
            .iter()
            .flat_map(|(class, props)| props.iter().map(move |p| (class, p)))
            .filter(|(class, p)| !asked[*class].contains(p))
            .map(|(class, p)| format!("{class}.{p}"))
            .collect();
        assert_eq!(left_out, UNREADABLE.map(|p| format!("StarterGui.{p}")));
    }

    /// Saved references no script may read, by the database's word. Asking a plugin for one Studio
    /// really closes blocks every removal in a place that holds the class (1.13.0). A new one here:
    /// try it from a plugin in Studio, then list it, and in `UNREADABLE` too when the read fails and
    /// every place has the class.
    #[test]
    fn saved_references_closed_to_scripts_are_known() {
        let mut closed: Vec<String> = crate::world::tree::db()
            .classes
            .values()
            .flat_map(|c| c.properties.values().map(move |p| (c.name, p)))
            .filter(|(_, p)| {
                matches!(p.data_type, DataType::Value(VariantType::Ref))
                    && matches!(p.scriptability, Scriptability::None)
                    && matches!(&p.kind, PropertyKind::Canonical { serialization } if !matches!(serialization, PropertySerialization::DoesNotSerialize))
            })
            .map(|(class, p)| format!("{class}.{}", p.name))
            .collect();
        closed.sort();
        assert_eq!(
            closed,
            [
                // the engine's own class, not seen in a place: one there keeps every unit
                "AuroraScriptObject.BehaviorWeak",
                "AuroraScriptObject.BoundInstanceWeak",
                // not a service the plugin looks through
                "CoreGui.SelectionImageObject",
                "StarterGui.StudioDefaultStyleSheet",
                "StarterGui.StudioInsertWidgetLayerCollectorAutoLinkStyleSheet",
                // Studio lets a plugin read this one
                "StarterPlayer.PlaceAvatarRules",
            ]
        );
    }
}

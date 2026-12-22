//! Omission requests a review. Only a verified outcome releases the old stamp.
use super::cli::{fetch_blob, result_for, results, run_job};
use super::files::{split_path, valid_unit_id, OutRef};
use super::land::{LandUnit, Stamp, Stamps};
use super::tree::Tree;
use crate::land::{git_bytes, is_sha, Repo};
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

pub struct Place<'a> {
    pub repo: &'a Repo,
    pub port: u16,
    pub place: u64,
}

impl Place<'_> {
    // The live stamp describes the merge result, which may include Studio edits.
    // Read the original object locally on both checks, even without mirror metadata.
    fn git_file(&self, id: &str, stamp: &Stamp) -> Option<Tree> {
        if !is_sha(&stamp.blob) {
            return None;
        }
        let bytes = git_bytes(
            &self.repo.here,
            &[
                "--no-replace-objects",
                "--no-lazy-fetch",
                "cat-file",
                "blob",
                &stamp.blob,
            ],
        )
        .ok()?;
        let original = Tree::read(&bytes).ok()?;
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
        let r = result_for(&rs, unit["id"].as_str().unwrap()).ok_or("no retirement result")?;
        if let Some(e) = r["error"].as_str().or(r["why"].as_str()) {
            return Err(e.into());
        }
        Ok((report["job"].as_u64().ok_or("no job id")?, r.clone()))
    }

    fn inspect(
        &self,
        id: &str,
        stamp: &Stamp,
        removing: bool,
    ) -> Result<(&'static str, String, Value), String> {
        let original = self.git_file(id, stamp);
        let mut unit = json!({"id":id,"path":stamp.path,"retirement":true,"checkRemoval":removing});
        if removing {
            // Only live content equal to the Git file is removed, so the file says what is in it.
            let style_sheets = original
                .as_ref()
                .is_none_or(|t| t.nodes.iter().any(|n| n.class == "StyleSheet"));
            unit["referenceProperties"] = json!(reference_properties(style_sheets));
        }
        let (job, r) = self.job("read", unit, &Value::Null)?;
        if r["retirement"] != true {
            return Err("update the Gate plugin to verify retirements".into());
        }
        if r["found"] == false {
            return Ok(("missing", String::new(), r));
        }
        if r["found"] != true
            || r["path"] != stamp.path
            || !r["unuploaded"].is_null()
            || !r["warnings"].as_array().is_some_and(Vec::is_empty)
        {
            return Err("cannot confirm the original path or all live content".into());
        }
        let identity = r["identity"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or("no root identity")?
            .to_owned();
        let tree = Tree::read(&fetch_blob(self.port, job, id)?)?;
        if tree.unit_id().as_deref() != Some(id) {
            return Err("serialized root has no matching unit mark".into());
        }
        let mut refs: Vec<OutRef> =
            serde_json::from_value(r["refs"].clone()).map_err(|_| "unreadable references")?;
        refs.sort();
        let base = stamp.refs.as_ref().ok_or("no landed reference baseline")?;
        let joints = r["joints"].as_array().ok_or("no joint inventory")?;
        if !joints.is_empty() {
            return Err("cannot verify joints crossing the unit boundary".into());
        }
        let live = tree.fingerprint();
        let status = match original.map(|t| t.fingerprint()) {
            None => "unverifiable",
            Some(original)
                if live == original
                    && live == stamp.fp
                    && &refs == base
                    && stamp.live.is_empty() =>
            {
                "unchanged"
            }
            Some(_) => "edited",
        };
        Ok((status, identity, r))
    }

    pub fn plan(
        &self,
        stamps: &Stamps,
        units: &[LandUnit],
        preserve: &[String],
        remove: &[String],
    ) -> Result<Vec<Retirement>, String> {
        let omitted = |id: &str| stamps.contains_key(id) && !units.iter().any(|u| u.decl.id == id);
        let mut choices = std::collections::BTreeMap::new();
        for (ids, action) in [(preserve, "preserve"), (remove, "remove")] {
            for id in ids {
                if !omitted(id) || choices.insert(id, action).is_some() {
                    return Err(format!("choose once per omitted landed unit only: {id}"));
                }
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
            let overlaps = units.iter().any(|u| {
                u.decl.path == s.path
                    || u.decl.path.starts_with(&format!("{}.", s.path))
                    || s.path.starts_with(&format!("{}.", u.decl.path))
            });
            if !valid_unit_id(id) || split_path(&s.path).is_err() || s.fp.is_empty() || overlaps {
                row.reason = Some("invalid landed stamp or overlap with an incoming unit".into());
            } else {
                match self.inspect(id, s, removing) {
                    Err(e) => row.reason = Some(e),
                    Ok((status, identity, r)) => {
                        row.status = status;
                        row.identity = identity;
                        let safe = status == "unchanged" && r["isolated"] == true;
                        if status == "missing" || decision == Some("preserve") || (removing && safe)
                        {
                            row.outcome = "planned";
                        } else {
                            row.reason = Some(if status == "unverifiable" {
                                format!("cannot verify the stamped Git file; use --preserve-unit {id} to keep the root")
                            } else if removing && status == "edited" {
                                "live content differs from the stamped Git file or landed state"
                                    .into()
                            } else if removing {
                                r["blocked"]
                                    .as_str()
                                    .unwrap_or("edited or unsafe to remove")
                                    .into()
                            } else {
                                format!("choose --preserve-unit {id} or --remove-unit {id}")
                            });
                        }
                    }
                }
            }
            rows.push(row);
        }
        Ok(rows)
    }

    pub fn finish(&self, row: &mut Retirement, stamp: &Stamp, lease: &Value) -> Result<(), String> {
        let removing = row.decision == Some("remove") && row.status != "missing";
        let (status, identity, r) = self.inspect(&row.unit, stamp, removing)?;
        if row.identity != identity || (row.status == "missing") != (status == "missing") {
            return Err("root identity changed during land".into());
        }
        if removing {
            if status != "unchanged" || r["isolated"] != true || !r["fp"].is_string() {
                return Err("root changed or removal is no longer safe".into());
            }
            let (_, result) = self.job(
                "apply",
                json!({"id":row.unit,"path":row.path,"retire":true,
                "identity":identity,"expectFp":r["fp"]}),
                lease,
            )?;
            if result["removed"] != true || self.inspect(&row.unit, stamp, false)?.0 != "missing" {
                return Err("removal was not verified".into());
            }
            row.outcome = "removed";
        } else {
            row.outcome = if status == "missing" {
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

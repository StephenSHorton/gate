//! Omission requests a review. Only a verified outcome releases the old stamp.
use super::cli::{fetch_blob, result_for, results, run_job};
use super::files::{split_path, valid_unit_id, OutRef};
use super::land::{LandUnit, Stamp, Stamps};
use super::tree::Tree;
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

pub struct Place {
    pub port: u16,
    pub place: u64,
}

impl Place {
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
        let (job, r) = self.job(
            "read",
            json!({"id":id,"path":stamp.path,"retirement":true,"checkRemoval":removing}),
            &Value::Null,
        )?;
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
        let mut refs: Vec<OutRef> =
            serde_json::from_value(r["refs"].clone()).map_err(|_| "unreadable references")?;
        refs.sort();
        let base = stamp.refs.as_ref().ok_or("no landed reference baseline")?;
        let joints = r["joints"].as_array().ok_or("no joint inventory")?;
        if !joints.is_empty() {
            return Err("cannot verify joints crossing the unit boundary".into());
        }
        let status = if tree.fingerprint() == stamp.fp && &refs == base {
            "unchanged"
        } else {
            "edited"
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
                        if status == "missing" || decision == Some("preserve") {
                            row.outcome = "planned";
                        } else if removing
                            && status == "unchanged"
                            && s.live.is_empty()
                            && r["safe"] == true
                        {
                            row.outcome = "planned";
                        } else {
                            row.reason = Some(if removing {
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
            if status != "unchanged" || r["safe"] != true || !r["fp"].is_string() {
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

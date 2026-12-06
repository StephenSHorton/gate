//! The shared landed record (design `docs/design/world.md` section 8, step W1, code only).
//!
//! `refs/gate/landed/<placeId>` lives in one clone on one PC, so a land from another PC (another
//! clone of the same history) could revert what this one landed. The record therefore lives in
//! the place itself, as `ServerStorage` attributes that Team Create carries to every PC:
//!
//! - `GateLanded_<repoId>` = JSON `{sha, prev, branch, by: {userId, machine}, at, gate, landId}`:
//!   the commit last landed from that repo. `at` is `workspace:GetServerTimeNow()`, filled in by
//!   the plugin (PC clocks drift from server time).
//! - `GateLandLease_<repoId>` = JSON `{holder, landId, until}`: who is landing now. Taken only
//!   when absent, expired (`until` <= server time) or already ours; `until` is server time too.
//! - `GateMinGate` = the lowest gate version allowed to push into the place. A gate older than it
//!   refuses to push or land ("update gate"). A person (or `gate land --min-gate <version>`) sets it.
//!
//! Every write is a compare-and-swap the plugin runs in one step (no yield between the check and
//! the write), through the existing outbox/job path (`POST /gate/record`). The local ref stays,
//! as a cache of the record (the direct-push warning reads it; a place without a record falls
//! back to it once and then gets one).
//!
//! **repoId** is the first 12 hex of the root commit reached from the landing branch's tip by
//! first parents, unless the project file (at that tip) sets `gate.repoId`. Every clone of one
//! history computes the same id with nothing committed, it never changes as `main` moves (merges
//! into `main` keep `main` as first parent), and repos with unrelated histories get different
//! ids, so their records never mix. `gate.repoId` is for a history that was rewritten (a new
//! root) but should keep its record, or for a team that wants a readable name.

use crate::land::{git, Repo};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;

/// `ServerStorage` attribute holding the minimum gate version allowed to push.
pub const MIN_GATE_ATTR: &str = "GateMinGate";
/// Prefix of the landed record attribute (`GateLanded_<repoId>`).
pub const LANDED_PREFIX: &str = "GateLanded_";
/// Prefix of the land lease attribute (`GateLandLease_<repoId>`).
pub const LEASE_PREFIX: &str = "GateLandLease_";
/// How long a lease holds without renewal, in server seconds. A land renews it before the push
/// and checks it once more in the same step that writes the record.
pub const LEASE_SECS: f64 = 300.0;

pub fn landed_attr(repo_id: &str) -> String {
    format!("{LANDED_PREFIX}{repo_id}")
}

pub fn lease_attr(repo_id: &str) -> String {
    format!("{LEASE_PREFIX}{repo_id}")
}

/// Whether `name` is one of the attributes a record op may touch.
pub fn is_record_attr(name: &str) -> bool {
    name == MIN_GATE_ATTR
        || [LANDED_PREFIX, LEASE_PREFIX].iter().any(|p| name.strip_prefix(p).is_some_and(valid_repo_id))
}

/// A repoId becomes part of an attribute name: letters, digits and `_`, 1 to 40 of them.
pub fn valid_repo_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 40 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// The repo's id for the record, read at `tip` (see the module doc), and where it came from
/// (`project` or `root`).
pub fn repo_id(repo: &Repo, tip: &str, rel: &Path) -> Result<(String, &'static str), String> {
    let rel_s = rel.to_string_lossy().replace('\\', "/");
    if let Ok(text) = git(&repo.here, &["show", &format!("{tip}:{rel_s}")]) {
        if let Ok(v) = serde_json::from_str::<Value>(&text) {
            if let Some(id) = v.pointer("/gate/repoId") {
                let id = id.as_str().unwrap_or("");
                if !valid_repo_id(id) {
                    return Err(format!("{rel_s}: gate.repoId must be 1-40 letters, digits or _ (it names a ServerStorage attribute), not {id:?}"));
                }
                return Ok((id.to_string(), "project"));
            }
        }
    }
    // git marks a shallow clone with `<git dir>/shallow`: no git run to ask
    if repo.common.join("shallow").exists() {
        return Err(SHALLOW.into());
    }
    roots_of(&repo.here, tip).map(|id| (id, "root"))
}

const SHALLOW: &str = "this clone is shallow, so gate can't find the root commit that names the repo's landed record. Run `git fetch --unshallow` (or set gate.repoId in the project file) and land again";

/// First 12 hex of the root commit reached from `tip` by first parents.
fn root_id(dir: &Path, tip: &str) -> Result<String, String> {
    if git(dir, &["rev-parse", "--is-shallow-repository"]).as_deref() == Ok("true") {
        return Err(SHALLOW.into());
    }
    roots_of(dir, tip)
}

/// `root_id` once the clone is known not to be shallow.
fn roots_of(dir: &Path, tip: &str) -> Result<String, String> {
    let roots = git(dir, &["rev-list", "--first-parent", "--max-parents=0", tip])?;
    let root = roots.lines().next().filter(|l| l.len() >= 12).ok_or_else(|| format!("found no root commit under {tip}"))?;
    Ok(root[..12].to_string())
}

/// The repoId for a direct push of `project_file` (from the file on disk and `main`, else
/// HEAD). None when it can't be told; the push then only checks the local ref.
pub fn repo_id_for_project(project_file: &Path) -> Option<String> {
    let text = std::fs::read_to_string(project_file).ok()?;
    if let Some(id) = serde_json::from_str::<Value>(&text).ok()?.pointer("/gate/repoId").and_then(Value::as_str) {
        return valid_repo_id(id).then(|| id.to_string());
    }
    let folder = project_file.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let tip = git(folder, &["rev-parse", "--verify", "--quiet", "refs/heads/main^{commit}"])
        .or_else(|_| git(folder, &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"]))
        .ok()?;
    root_id(folder, &tip).ok()
}

/// `major.minor.patch` (a missing part is 0; anything after `-` or `+` is ignored).
pub fn parse_version(s: &str) -> Option<(u64, u64, u64)> {
    let core = s.trim().trim_start_matches('v').split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let mut n = || -> Option<u64> {
        match parts.next() {
            None => Some(0),
            Some(p) => p.parse().ok(),
        }
    };
    let v = (n()?, n()?, n()?);
    if parts.next().is_some() {
        return None;
    }
    Some(v)
}

/// Why a gate of version `mine` may not push into a place whose `GateMinGate` is `min`, if it
/// may not. An unreadable `GateMinGate` refuses too: whoever set it meant to keep gates out.
pub fn min_gate_refusal(min: Option<&str>, mine: &str) -> Option<String> {
    let min = min?.trim();
    if min.is_empty() {
        return None;
    }
    let update = "update gate (install the newer gate, run `gate plugin install`, restart Studio and gate serve) and try again";
    match (parse_version(min), parse_version(mine)) {
        (Some(m), Some(me)) if me >= m => None,
        (Some(_), _) => Some(format!("this place needs gate {min} or newer to push (ServerStorage.{MIN_GATE_ATTR}); this is gate {mine}: {update}")),
        (None, _) => Some(format!("this place's ServerStorage.{MIN_GATE_ATTR} is {min:?}, not a version gate can read, so it refuses to push there. Fix the attribute (e.g. \"0.4.0\") in Studio, or {update}")),
    }
}

/// Who did a land: the Roblox user of the landing Studio and the machine.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct By {
    #[serde(default)]
    pub user_id: Option<u64>,
    #[serde(default)]
    pub machine: String,
}

/// `GateLanded_<repoId>`.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Record {
    pub sha: String,
    #[serde(default)]
    pub prev: Option<String>,
    #[serde(default)]
    pub branch: String,
    #[serde(default)]
    pub by: By,
    /// Server time (seconds) of the write; the plugin fills it in.
    #[serde(default)]
    pub at: f64,
    #[serde(default)]
    pub gate: String,
    #[serde(default)]
    pub land_id: String,
    /// The project file the land built (relative to the repo, `/`-separated). Absent in records
    /// from before `alreadyLanded`, which a land then never counts as already landed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
}

impl Record {
    /// "landed by user 7 on PC-A at <time>" for messages.
    pub fn who(&self) -> String {
        let user = self.by.user_id.map(|u| format!("Roblox user {u}")).unwrap_or_else(|| "someone".into());
        let machine = if self.by.machine.is_empty() { String::new() } else { format!(" on {}", self.by.machine) };
        format!("{user}{machine} at server time {}", server_time_words(self.at))
    }
}

/// `GateLandLease_<repoId>`.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Lease {
    #[serde(default)]
    pub holder: String,
    #[serde(default)]
    pub land_id: String,
    #[serde(default, rename = "until")]
    pub until: f64,
}

/// Parses a record attribute; None for absent, Err for something that isn't one.
pub fn parse_record(raw: Option<&str>) -> Result<Option<Record>, String> {
    match raw {
        None => Ok(None),
        Some(r) => serde_json::from_str::<Record>(r)
            .ok()
            .filter(|rec| !rec.sha.is_empty())
            .map(Some)
            .ok_or_else(|| format!("the place's landed record isn't one gate wrote: {r:?}")),
    }
}

pub fn parse_lease(raw: Option<&str>) -> Option<Lease> {
    raw.and_then(|r| serde_json::from_str::<Lease>(r).ok())
}

/// Unix seconds as `YYYY-MM-DD HH:MM:SS UTC` (server time is Unix time).
pub fn server_time_words(t: f64) -> String {
    if !(t.is_finite() && t > 0.0) {
        return "unknown".into();
    }
    let secs = t as i64;
    let (days, rem) = (secs.div_euclid(86400), secs.rem_euclid(86400));
    // civil-from-days (Howard Hinnant)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02} UTC", rem / 3600, rem % 3600 / 60, rem % 60)
}

/// This machine's name, for `by.machine` and the lease holder.
pub fn machine() -> String {
    std::env::var("GATE_MACHINE")
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .filter(|n| !n.trim().is_empty())
        .or_else(host_command)
        .unwrap_or_else(|| "unknown".into())
}

/// `hostname`'s answer: macOS exports neither COMPUTERNAME nor HOSTNAME to child processes.
fn host_command() -> Option<String> {
    let out = std::process::Command::new("hostname").output().ok().filter(|o| o.status.success())?;
    let name = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!name.is_empty()).then_some(name)
}

/// A fresh id for one land (the lease's identity: user and machine can repeat).
pub fn new_land_id() -> String {
    let mut b = [0u8; 8];
    if getrandom::getrandom(&mut b).is_err() {
        let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        b = (n as u64 ^ std::process::id() as u64).to_le_bytes();
    }
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// One op of a record job. The plugin runs a record job's ops in order without yielding, and
/// stops at the first one that fails (the rest answer "skipped"). Every op answers
/// `{ok, value?, values?, now, reason?}`: `value` is the attribute's raw text after the op (or
/// what blocked it), `now` the server time.
#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(tag = "op", rename_all = "camelCase")]
pub enum RecordOp {
    /// Read attributes (any `Gate*` name): `values: {name: text}` (absent ones left out).
    #[serde(rename_all = "camelCase")]
    LandRead { names: Vec<String> },
    /// Take or renew the lease `name`: only when absent, unreadable, expired, or already
    /// `landId`'s. Writes `{holder, landId, until: now + ttl}`.
    #[serde(rename_all = "camelCase")]
    LandLease { name: String, holder: String, land_id: String, ttl: f64 },
    /// Clear the lease `name` if it is `landId`'s (ok when it is already gone).
    #[serde(rename_all = "camelCase")]
    LandRelease { name: String, land_id: String },
    /// Write the record `name` = `value` with `at` = now, only if the lease `lease` is still
    /// `landId`'s and the record's raw text still equals `expect` (None: absent).
    #[serde(rename_all = "camelCase")]
    LandRecord { name: String, expect: Option<String>, value: Value, lease: String, land_id: String },
    /// Set `GateMinGate` to `value` if it still equals `expect`.
    #[serde(rename_all = "camelCase")]
    LandMinGate { expect: Option<String>, value: String },
}

impl RecordOp {
    /// The attribute names the op touches, for the serve's check.
    pub fn names(&self) -> Vec<&str> {
        match self {
            RecordOp::LandRead { names } => names.iter().map(String::as_str).collect(),
            RecordOp::LandLease { name, .. } | RecordOp::LandRelease { name, .. } => vec![name],
            RecordOp::LandRecord { name, lease, .. } => vec![name, lease],
            RecordOp::LandMinGate { .. } => vec![MIN_GATE_ATTR],
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            RecordOp::LandRead { .. } => "landRead",
            RecordOp::LandLease { .. } => "landLease",
            RecordOp::LandRelease { .. } => "landRelease",
            RecordOp::LandRecord { .. } => "landRecord",
            RecordOp::LandMinGate { .. } => "landMinGate",
        }
    }
}

/// Parses `POST /gate/record`'s `ops`, checking every attribute name.
pub fn parse_ops(v: &Value) -> Result<Vec<RecordOp>, String> {
    let arr = v.as_array().ok_or("ops must be a list")?;
    let s = |o: &Value, k: &str| o.get(k).and_then(Value::as_str).map(String::from).ok_or_else(|| format!("op needs {k}"));
    let mut out = vec![];
    for o in arr {
        let op = match o.get("op").and_then(Value::as_str).unwrap_or("") {
            "landRead" => RecordOp::LandRead {
                names: o.get("names").and_then(Value::as_array).ok_or("landRead needs names")?.iter().filter_map(Value::as_str).map(String::from).collect(),
            },
            "landLease" => RecordOp::LandLease {
                name: s(o, "name")?,
                holder: s(o, "holder")?,
                land_id: s(o, "landId")?,
                ttl: o.get("ttl").and_then(Value::as_f64).filter(|t| *t > 0.0 && *t <= 3600.0).ok_or("landLease needs ttl (1-3600 s)")?,
            },
            "landRelease" => RecordOp::LandRelease { name: s(o, "name")?, land_id: s(o, "landId")? },
            "landRecord" => RecordOp::LandRecord {
                name: s(o, "name")?,
                expect: o.get("expect").and_then(Value::as_str).map(String::from),
                value: o.get("value").filter(|v| v.is_object()).cloned().ok_or("landRecord needs a value object")?,
                lease: s(o, "lease")?,
                land_id: s(o, "landId")?,
            },
            "landMinGate" => {
                let value = s(o, "value")?;
                if parse_version(&value).is_none() {
                    return Err(format!("landMinGate value {value:?} isn't a version"));
                }
                RecordOp::LandMinGate { expect: o.get("expect").and_then(Value::as_str).map(String::from), value }
            }
            other => return Err(format!("unknown record op {other:?}")),
        };
        if let Some(bad) = op.names().into_iter().find(|n| !is_record_attr(n)) {
            return Err(format!("{} may not touch attribute {bad:?}", op.kind()));
        }
        if let RecordOp::LandLease { name, .. } | RecordOp::LandRelease { name, .. } = &op {
            if !name.starts_with(LEASE_PREFIX) {
                return Err(format!("{} names {name:?}, not a lease", op.kind()));
            }
        }
        if let RecordOp::LandRecord { name, lease, .. } = &op {
            if !name.starts_with(LANDED_PREFIX) || !lease.starts_with(LEASE_PREFIX) {
                return Err("landRecord needs a GateLanded_ name and a GateLandLease_ lease".into());
            }
        }
        out.push(op);
    }
    if out.is_empty() {
        return Err("no ops".into());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hostname_command_names_this_machine() {
        let name = host_command().expect("hostname answers");
        assert!(!name.is_empty() && !name.contains('\n'));
    }

    #[test]
    fn versions_compare_by_number() {
        assert_eq!(parse_version("0.10.0"), Some((0, 10, 0)));
        assert_eq!(parse_version("v1.2"), Some((1, 2, 0)));
        assert_eq!(parse_version("0.4.0-beta+x"), Some((0, 4, 0)));
        assert_eq!(parse_version("1.2.3.4"), None);
        assert_eq!(parse_version("x"), None);
        assert!(min_gate_refusal(Some("0.10.0"), "0.9.9").unwrap().contains("update gate"));
        assert_eq!(min_gate_refusal(Some("0.4.0"), "0.10.0"), None);
        assert_eq!(min_gate_refusal(Some("0.4.0"), "0.4.0"), None);
        assert_eq!(min_gate_refusal(None, "0.4.0"), None);
        assert_eq!(min_gate_refusal(Some(" "), "0.4.0"), None);
        assert!(min_gate_refusal(Some("soon"), "0.4.0").unwrap().contains("not a version"));
    }

    #[test]
    fn names_are_checked() {
        assert!(is_record_attr("GateLanded_abc123"));
        assert!(is_record_attr("GateLandLease_abc_1"));
        assert!(is_record_attr("GateMinGate"));
        assert!(!is_record_attr("GateLanded_"));
        assert!(!is_record_attr("GateLanded_a-b"));
        assert!(!is_record_attr("GateCopy"));
        assert!(!is_record_attr("GateHash"));
        let ok = serde_json::json!([{"op": "landRead", "names": ["GateLanded_x", "GateMinGate"]}]);
        assert_eq!(parse_ops(&ok).unwrap().len(), 1);
        let bad = serde_json::json!([{"op": "landRead", "names": ["GateCopy"]}]);
        assert!(parse_ops(&bad).unwrap_err().contains("GateCopy"));
        let bad = serde_json::json!([{"op": "landLease", "name": "GateLanded_x", "holder": "h", "landId": "l", "ttl": 5}]);
        assert!(parse_ops(&bad).unwrap_err().contains("not a lease"));
        let bad = serde_json::json!([{"op": "landMinGate", "value": "soon"}]);
        assert!(parse_ops(&bad).is_err());
        let rec = serde_json::json!([{"op": "landRecord", "name": "GateLanded_x", "value": {"sha": "a"}, "lease": "GateLandLease_x", "landId": "l"}]);
        let ops = parse_ops(&rec).unwrap();
        // serialized the way the plugin reads it
        let wire = serde_json::to_value(&ops[0]).unwrap();
        assert_eq!(wire["op"], "landRecord");
        assert_eq!(wire["landId"], "l");
        assert_eq!(wire["expect"], Value::Null);
    }

    #[test]
    fn records_parse_and_read_in_words() {
        assert_eq!(parse_record(None).unwrap(), None);
        assert!(parse_record(Some("nope")).is_err());
        assert!(parse_record(Some("{}")).is_err());
        let r = parse_record(Some(r#"{"sha":"abc","by":{"userId":7,"machine":"PC-B"},"at":86400}"#)).unwrap().unwrap();
        assert_eq!(r.who(), "Roblox user 7 on PC-B at server time 1970-01-02 00:00:00 UTC");
        assert_eq!(server_time_words(1_764_806_400.0), "2025-12-04 00:00:00 UTC");
        let l = parse_lease(Some(r#"{"holder":"h","landId":"x","until":5.5}"#)).unwrap();
        assert_eq!(l.until, 5.5);
        assert_eq!(parse_lease(Some("junk")), None);
    }
}
